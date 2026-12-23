//! 一个可以自动批准的测试音源端，用来验证「手机作为播放端」这条路径。
//!
//! 为什么要单独写：真实应用当音源需要 macOS 的音频录制授权（TCC），
//! 而那个授权必须用户手动点，无法脚本化。但这个测试要验的不是采集，
//! 是**跨设备的信令与音频通道**——用程序生成的正弦波完全够用，
//! 而且还能精确知道发出去的信号长什么样。
//!
//! 用法：
//!   cargo run -p kanami-engine --example test_source
//!
//! 输出里会打印信令端口，把它填进手机端的「手动添加设备」。

use std::net::SocketAddr;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use kanami_engine::engine::Outgoing;
use kanami_net::audio_socket::AudioSocket;
use kanami_net::crypto::{derive_key, SecureChannel};
use kanami_net::discovery::{Broadcaster, DiscoveredVia, PeerDevice, PeerTable};
use kanami_net::signaling::{
    decode_ping, encode_pong, Accept, RejectReason, Signal, SignalKind, SignalListener,
};
use kanami_proto::{Hello, QualityMode, Role};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    env_logger::init();

    // 每个实例用唯一 ID 与名字：设备表按 device_id 去重，
    // 全都叫 test-source-001 的话，开三个实例只会看到一台，
    // 根本没法测「一播放端多音源」。
    let uid = format!("{:04x}", std::process::id() & 0xffff);
    let self_id = format!("test-source-{uid}");
    let self_name = format!("Mac 音源 {uid}");

    // 可选 PIN：设置 KANAMI_PIN=4位数字 后，接入必须提供配对码且音频加密
    let pin = std::env::var("KANAMI_PIN").ok().filter(|p| p.len() == 4);
    let salt = [0x42u8; 16];
    let epoch = Instant::now();

    // 可选模式：KANAMI_MODE=standard|low|high 用于验证三档码率/延迟。
    let initial_mode = match std::env::var("KANAMI_MODE").unwrap_or_default().as_str() {
        "low" | "lowlatency" | "低延迟" => QualityMode::LowLatency,
        "high" | "highquality" | "高音质" => QualityMode::HighQuality,
        _ => QualityMode::Standard,
    };

    // 音源端的发送通道。端口要先定下来，Accept 里要通告它。
    let mut outgoing = Outgoing::new(AudioSocket::bind(0, 1)?, initial_mode)?;
    if let Some(p) = &pin {
        let key = derive_key(p, &salt)?;
        outgoing.enable_encryption(SecureChannel::new(key));
        println!("PIN 配对加密已开启，配对码 {p}");
    }
    let audio_port = outgoing.socket.local_addr()?.port();

    let listener = SignalListener::bind(0)?;
    let signal_port = listener.local_port()?;

    let lan = kanami_net::audio_socket::local_ipv4_addrs();
    println!("=== Kanami 测试音源 ===");
    println!("信令端口 {signal_port}  音频端口 {audio_port}");
    for ip in &lan {
        println!("  在手机上填：{ip}:{signal_port}");
    }
    println!("等待播放端接入…（Ctrl-C 退出）");
    println!();

    // 广播出去，让手机能在「设备」列表里直接看到，不用手填 IP
    let table = Arc::new(PeerTable::new());
    let broadcaster = Broadcaster::start(Arc::clone(&table), self_id.clone())?;
    match &broadcaster {
        Some(_) => println!("✓ 广播已启动（每 2 秒一次）"),
        None => println!("⚠ 发现端口被占用，广播不可用——只能手动填 IP"),
    }

    let mode = Arc::new(parking_lot::Mutex::new(initial_mode));
    let frames = Arc::new(AtomicU32::new(0));
    let f = Arc::clone(&frames);

    // 发送线程：一旦学到对端就一直发正弦
    //
    // 只把广播要用的 id/name 的**副本** move 进线程，原件留给信令循环。
    let bcast_id = self_id.clone();
    let bcast_name = self_name.clone();
    let sender = std::thread::spawn(move || {
        let mut seq = 0u32;
        let mut slice_index = 0u64;
        let sender_start = Instant::now();
        let mut last_log = Instant::now();
        let mut last_announce = Instant::now() - Duration::from_secs(5);
        let mut sent_at_last = 0u32;

        loop {
            // 用绝对截止时间对齐 5ms 节拍。sleep(5ms) 的实际周期会偏大，
            // 累计下来音源就比实时慢，抖动缓冲永远攒不满，延迟/码率测量都会失真。
            let deadline = sender_start + Duration::from_millis(slice_index * 5);
            let now = Instant::now();
            if deadline > now {
                std::thread::sleep(deadline - now);
            }

            // 关键：音源端必须在发送 socket 上收包，否则永远学不到播放端地址
            while let Ok(Some((header, _, from))) = outgoing.socket.try_recv() {
                log::info!("收到 {:?} 来自 {from}", header.kind);
            }

            // 每 5ms 只产 5ms 音频，保证按真实时间发送。
            // 之前每 5ms 产 20ms，导致码率/延迟测量被放大，无法验证三档标准。
            const SLICE_FRAMES: usize = 48_000 / 200; // 5ms
            let mut pcm = vec![0.0f32; SLICE_FRAMES * 2];
            for i in 0..SLICE_FRAMES {
                let t = ((slice_index as usize * SLICE_FRAMES) + i) as f32 / 48000.0;
                // 440Hz 正弦，幅度 0.5：接收端量峰值应该看到 ~0.5
                let v = (t * 440.0 * std::f32::consts::TAU).sin() * 0.5;
                pcm[i * 2] = v;
                pcm[i * 2 + 1] = v;
            }
            outgoing.feed(&pcm, epoch.elapsed().as_millis() as u32);
            seq = seq.wrapping_add(1);
            slice_index += 1;
            f.store(seq, Ordering::Relaxed);

            // 每 2 秒广播一次，顺带收别人的广播
            if last_announce.elapsed() >= Duration::from_secs(2) {
                last_announce = Instant::now();
                if let Some(b) = broadcaster.as_ref() {
                    log::info!("广播一次（音源 {} 信令 {}）", audio_port, signal_port);
                    b.tick(&PeerDevice {
                        device_id: bcast_id.clone(),
                        name: bcast_name.clone(),
                        role: Role::Source,
                        audio_port,
                        signal_port,
                        mode: initial_mode,
                        addr: SocketAddr::from(([0, 0, 0, 0], audio_port)),
                        via: DiscoveredVia::Broadcast,
                        last_seen: Instant::now(),
                    });
                }
            }

            if last_log.elapsed() >= Duration::from_secs(5) {
                let cur = f.load(Ordering::Relaxed);
                log::info!(
                    "已发 {} 帧（近 5 秒 {} 帧），对端={:?}",
                    cur,
                    cur - sent_at_last,
                    outgoing.socket.peer()
                );
                sent_at_last = cur;
                last_log = Instant::now();
            }
        }
    });

    // 信令线程：自动批准所有接入请求
    let _ = sender;
    loop {
        if let Ok(Some((mut stream, addr))) = listener.try_accept() {
            let _ = stream.set_nonblocking(false);
            let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
            let _ = stream.set_nodelay(true);
            println!("接收入站连接 {addr}");

            match Signal::read_from(&mut stream) {
                Ok(signal) => match signal.kind {
                    SignalKind::Join => match Hello::decode(&signal.payload) {
                        Ok(hello) => {
                            println!("  Join：{} [{}]", hello.device_name, hello.device_id);
                            if let Some(p) = &pin {
                                match hello.pin.as_deref() {
                                    None => {
                                        let _ = Signal::new(
                                            SignalKind::Reject,
                                            RejectReason::PinRequired.code().as_bytes().to_vec(),
                                        )
                                        .write_to(&mut stream);
                                        println!("  ✗ 回绝：需要 PIN 配对码");
                                        continue;
                                    }
                                    Some(got) if got != p => {
                                        let _ = Signal::new(
                                            SignalKind::Reject,
                                            RejectReason::BadPin.code().as_bytes().to_vec(),
                                        )
                                        .write_to(&mut stream);
                                        println!("  ✗ 回绝：PIN 配对码不正确");
                                        continue;
                                    }
                                    Some(_) => {}
                                }
                            }
                            let m = *mode.lock();
                            let accept = Accept {
                                mode: m,
                                audio_port,
                                device_name: self_name.clone(),
                                device_id: self_id.clone(),
                                encrypted: pin.is_some(),
                                salt: pin.is_some().then_some(salt),
                            };
                            match Signal::new(SignalKind::Accept, accept.encode())
                                .write_to(&mut stream)
                            {
                                Ok(()) => {
                                    println!("  ✓ 已接受，通告音频端口 {audio_port}");
                                    // 保持连接回答时钟同步 Ping
                                    let _ = std::thread::spawn(move || {
                                        let _ =
                                            stream.set_read_timeout(Some(Duration::from_secs(2)));
                                        loop {
                                            match Signal::read_from(&mut stream) {
                                                Ok(sig) => match sig.kind {
                                                    SignalKind::Ping => {
                                                        if let Some(t1) = decode_ping(&sig.payload)
                                                        {
                                                            let t2 =
                                                                epoch.elapsed().as_millis() as i64;
                                                            let t3 =
                                                                epoch.elapsed().as_millis() as i64;
                                                            let _ = Signal::new(
                                                                SignalKind::Pong,
                                                                encode_pong(t1, t2, t3),
                                                            )
                                                            .write_to(&mut stream);
                                                        }
                                                    }
                                                    SignalKind::Leave => break,
                                                    _ => {}
                                                },
                                                Err(e)
                                                    if e.kind()
                                                        == std::io::ErrorKind::WouldBlock
                                                        || e.kind()
                                                            == std::io::ErrorKind::TimedOut => {}
                                                Err(_) => break,
                                            }
                                        }
                                    });
                                }
                                Err(e) => println!("  ✗ 应答失败：{e}"),
                            }
                        }
                        Err(e) => println!("  ✗ Hello 解析失败：{e}"),
                    },
                    other => {
                        println!("  信令 {other:?}");
                        let _ = Signal::new(
                            SignalKind::Reject,
                            RejectReason::UnsupportedMode.code().as_bytes().to_vec(),
                        )
                        .write_to(&mut stream);
                    }
                },
                Err(e) => println!("  ✗ 读取失败：{e}"),
            }
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}
