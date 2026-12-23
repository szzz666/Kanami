//! 前端可调用的命令。
//!
//! 每个命令都保持薄：参数校验 + 调引擎 + 返回可序列化结果。
//! 业务逻辑不在这一层。

#![forbid(unsafe_code)]

use std::net::SocketAddr;
use std::sync::atomic::Ordering;

use kanami_audio::mixer::MAX_SOURCES;
use kanami_engine::engine::{IncomingSource, Outgoing};
use kanami_engine::platform;
use kanami_net::audio_socket::AudioSocket;
use kanami_net::crypto::{derive_key, SecureChannel};
use kanami_net::discovery::{DiscoveredVia, PeerDevice};
use kanami_net::signaling::{self, decode_pong, encode_ping, Accept, Signal, SignalKind};
use kanami_proto::{Hello, QualityMode, Role};
use serde::Serialize;
use tauri::State;

use crate::state::{AppState, PendingRequest};

/// 平台信息。
#[derive(Debug, Serialize)]
pub struct PlatformInfo {
    pub platform: String,
    pub system_audio_capture: bool,
    pub process_exclusion: bool,
    pub background_playback: bool,
    pub notes: Vec<String>,
    pub version: String,
}

/// 本机 PIN 配对信息。
#[derive(Debug, Serialize)]
pub struct PairingInfo {
    pub enabled: bool,
    pub pin: String,
}

fn pairing_info(state: &AppState) -> PairingInfo {
    let cfg = state.pairing.lock();
    PairingInfo { enabled: cfg.enabled, pin: cfg.pin.clone() }
}

/// 把当前配对配置应用到发送侧加密状态。
///
/// 发送中切换 PIN 会立即换密钥：已经连着的播放端会解不开，需要重新连接。
fn apply_pairing_to_outgoing(state: &AppState) {
    let cfg = state.pairing.lock().clone();
    if let Some(out) = state.engine.outgoing.lock().as_mut() {
        if cfg.enabled {
            match derive_key(&cfg.pin, &cfg.salt) {
                Ok(key) => out.enable_encryption(SecureChannel::new(key)),
                Err(e) => log::error!("派生加密密钥失败：{e}"),
            }
        } else {
            out.disable_encryption();
        }
    }
}

#[tauri::command]
pub fn get_pairing_info(state: State<'_, AppState>) -> PairingInfo {
    pairing_info(&state)
}

/// 开启/关闭 PIN 配对加密，可选同时设置新的 PIN。
#[tauri::command]
pub fn set_pairing(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    enabled: bool,
    pin: Option<String>,
) -> Result<PairingInfo, String> {
    if let Some(p) = &pin {
        if !crate::persist::PairingConfig::valid_pin(p) {
            return Err("PIN 必须是 4 位数字".into());
        }
    }
    {
        let mut cfg = state.pairing.lock();
        cfg.enabled = enabled;
        if let Some(p) = pin {
            cfg.pin = p;
        }
    }
    let snapshot = state.pairing.lock().clone();
    crate::persist::save_pairing(&app, &snapshot);
    apply_pairing_to_outgoing(&state);
    log::info!("PIN 配对加密已{}（PIN={}）", if enabled { "开启" } else { "关闭" }, snapshot.pin);
    Ok(pairing_info(&state))
}

/// 换一个 PIN 与盐。已连接的播放端需要重新输入新 PIN。
#[tauri::command]
pub fn rotate_pairing_pin(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
) -> Result<PairingInfo, String> {
    let fresh = crate::persist::PairingConfig::generate();
    {
        let mut cfg = state.pairing.lock();
        cfg.pin = fresh.pin;
        cfg.salt = fresh.salt;
    }
    let snapshot = state.pairing.lock().clone();
    crate::persist::save_pairing(&app, &snapshot);
    apply_pairing_to_outgoing(&state);
    log::info!("已轮换 PIN 配对码与盐");
    Ok(pairing_info(&state))
}

#[tauri::command]
pub fn get_platform_info() -> PlatformInfo {
    let caps = platform::caps();
    PlatformInfo {
        platform: caps.platform,
        system_audio_capture: caps.system_audio_capture,
        process_exclusion: caps.process_exclusion,
        background_playback: caps.background_playback,
        notes: caps.notes,
        version: env!("CARGO_PKG_VERSION").to_string(),
    }
}

/// 可采集的音源。
#[derive(Debug, Serialize)]
pub struct CaptureSourceDto {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub sample_rate: u32,
    pub channels: u16,
    pub is_default: bool,
}

#[tauri::command]
pub fn list_capture_sources() -> Vec<CaptureSourceDto> {
    platform::capture_backend()
        .list_sources()
        .into_iter()
        .map(|s| CaptureSourceDto {
            id: s.id,
            name: s.name,
            kind: s.kind.label().to_string(),
            sample_rate: s.sample_rate,
            channels: s.channels,
            is_default: s.is_default,
        })
        .collect()
}

/// 输出设备。
#[derive(Debug, Serialize)]
pub struct OutputDeviceDto {
    pub id: String,
    pub name: String,
    pub is_default: bool,
    pub sample_rate: u32,
    pub channels: u16,
}

#[tauri::command]
pub fn list_output_devices() -> Vec<OutputDeviceDto> {
    kanami_engine::playout::list_output_devices()
        .into_iter()
        .map(|d| OutputDeviceDto {
            id: d.id,
            name: d.name,
            is_default: d.is_default,
            sample_rate: d.sample_rate,
            channels: d.channels,
        })
        .collect()
}

/// 开始发送：绑定端口、启动采集、开始编码。
#[tauri::command]
pub fn start_sending(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    source_id: String,
) -> Result<(), String> {
    let engine = &state.engine;

    // 已在发送就不重复启动
    if engine.outgoing.lock().is_some() {
        return Err("已经在发送中".into());
    }

    let mode = *state.mode.lock();
    let socket = AudioSocket::bind(0, 1).map_err(|e| format!("音频端口绑定失败：{e}"))?;
    let port = socket.local_addr().map_err(|e| e.to_string())?.port();
    state.audio_port.store(u32::from(port), Ordering::Relaxed);

    let outgoing = Outgoing::new(socket, mode).map_err(|e| format!("编码器初始化失败：{e}"))?;
    *engine.outgoing.lock() = Some(outgoing);
    // 如果本机开启了 PIN 配对，发送侧从一开始就用派生密钥加密负载
    apply_pairing_to_outgoing(&state);

    // 启动采集
    let backend = platform::capture_backend();
    let source = backend
        .list_sources()
        .into_iter()
        .find(|s| s.id == source_id)
        .or_else(|| backend.list_sources().into_iter().next())
        .ok_or_else(|| "没有可用的音源".to_string())?;

    let ring = std::sync::Arc::clone(&engine.capture_ring);
    let stats = std::sync::Arc::new(kanami_engine::capture::CaptureStats::default());
    let session = backend
        .start(
            &source,
            Box::new(move |samples| {
                ring.lock().push(samples);
            }),
            stats,
        )
        .map_err(|e| format!("采集启动失败：{e}"))?;

    *engine.capture.lock() = Some(session);
    engine.running.store(true, Ordering::Relaxed);
    log::info!("开始发送，音源={} 端口={}", source.name, port);

    // 记住「正在发送」。进程被系统回收后能自动恢复，
    // 用户不用重新打开应用去点按钮（他可能根本看不到屏幕）。
    crate::persist::save_session(
        &app,
        &crate::persist::SessionState { sending: true, source: source.id.clone() },
    );
    Ok(())
}

#[tauri::command]
pub fn stop_sending(app: tauri::AppHandle, state: State<'_, AppState>) -> Result<(), String> {
    if let Some(session) = state.engine.capture.lock().take() {
        session.stop();
    }
    *state.engine.outgoing.lock() = None;
    state.engine.running.store(false, Ordering::Relaxed);
    state.audio_port.store(0, Ordering::Relaxed);
    // 用户主动停止，记住这个意图：下次启动不要自作主张恢复
    crate::persist::save_session(&app, &crate::persist::SessionState::default());
    Ok(())
}

/// 切换模式。发送中会重建编码器，接收中会重建抖动缓冲。
#[tauri::command]
pub fn set_mode(state: State<'_, AppState>, mode: String) -> Result<(), String> {
    let parsed = match mode.as_str() {
        "标准" | "standard" | "Standard" => QualityMode::Standard,
        "低延迟" | "low" | "LowLatency" => QualityMode::LowLatency,
        "高音质" | "high" | "HighQuality" => QualityMode::HighQuality,
        other => return Err(format!("未知模式：{other}")),
    };

    // 本机立即切：发送端重建编码器，接收端重建抖动缓冲/解码器；
    // 同时把模式变更通知给已连接的音源端和播放端，避免两边帧长不一致
    // 造成持续欠载（表现是「切了模式后突然听不清/一直断续」）。
    crate::state::change_mode(
        state.engine.as_ref(),
        &state.mode,
        &state.player_writers,
        &state.source_writers,
        None,
        None,
        parsed,
    )?;
    log::info!("模式切换为 {}", parsed.name());
    Ok(())
}

#[tauri::command]
pub fn get_status(state: State<'_, AppState>) -> serde_json::Value {
    state.status_snapshot()
}

/// 对端设备。
#[derive(Debug, Serialize)]
pub struct PeerDto {
    pub device_id: String,
    pub name: String,
    pub role: String,
    pub addr: String,
    pub audio_port: u16,
    pub signal_port: u16,
    pub mode: String,
    pub via: String,
    pub age_secs: u64,
}

#[tauri::command]
pub fn list_peers(state: State<'_, AppState>) -> Vec<PeerDto> {
    state
        .peers
        .list()
        .into_iter()
        .map(|p| PeerDto {
            device_id: p.device_id,
            name: p.name,
            role: format!("{:?}", p.role),
            addr: p.addr.to_string(),
            audio_port: p.audio_port,
            signal_port: p.signal_port,
            mode: p.mode.name().to_string(),
            via: p.via.label().to_string(),
            age_secs: p.last_seen.elapsed().as_secs(),
        })
        .collect()
}

/// 立刻扫一轮。
#[tauri::command]
pub fn scan_peers(state: State<'_, AppState>) -> Vec<PeerDto> {
    let me = PeerDevice {
        device_id: state.self_id.clone(),
        name: state.self_name.clone(),
        role: Role::Both,
        audio_port: state.audio_port.load(Ordering::Relaxed) as u16,
        signal_port: state.signal_port.load(Ordering::Relaxed) as u16,
        mode: *state.mode.lock(),
        addr: SocketAddr::from(([127, 0, 0, 1], 0)),
        via: DiscoveredVia::Broadcast,
        last_seen: std::time::Instant::now(),
    };
    if let Some(b) = state.broadcaster.lock().as_ref() {
        b.tick(&me);
    }
    list_peers(state)
}

/// 手动添加设备。广播被拦截时这是唯一能用的方式。
#[tauri::command]
pub fn add_peer_manual(state: State<'_, AppState>, addr: String) -> Result<PeerDto, String> {
    let parsed =
        crate::addr::parse_manual_addr(&addr).map_err(|e| format!("{e}（收到的是「{addr}」）"))?;

    let device = PeerDevice {
        device_id: format!("manual:{}", parsed),
        name: format!("手动设备 {}", parsed),
        role: Role::Both,
        audio_port: parsed.port(),
        signal_port: parsed.port(),
        mode: QualityMode::Standard,
        addr: parsed,
        via: DiscoveredVia::Manual,
        last_seen: std::time::Instant::now(),
    };
    state.peers.upsert(device.clone());
    state.manual_peers.lock().insert(device.device_id.clone(), parsed);

    Ok(PeerDto {
        device_id: device.device_id,
        name: device.name,
        role: format!("{:?}", device.role),
        addr: device.addr.to_string(),
        audio_port: device.audio_port,
        signal_port: device.signal_port,
        mode: device.mode.name().to_string(),
        via: device.via.label().to_string(),
        age_secs: 0,
    })
}

#[tauri::command]
pub fn remove_peer(state: State<'_, AppState>, device_id: String) -> bool {
    state.manual_peers.lock().remove(&device_id);
    state.peers.remove(&device_id)
}

/// 播放端：连接一台音源设备并开始接收。
#[tauri::command]
pub fn connect_to_peer(
    state: State<'_, AppState>,
    device_id: String,
    pin: Option<String>,
) -> Result<(), String> {
    // 命令入口就打日志：如果连这行都看不到，说明前端根本没调到这里，
    // 排查方向就完全不同了。这一行是区分「UI 事件没触发」与
    // 「后端逻辑失败」的分水岭。
    let pin = pin.and_then(|p| {
        let trimmed = p.trim().to_string();
        (!trimmed.is_empty()).then_some(trimmed)
    });
    if let Some(p) = &pin {
        if !crate::persist::PairingConfig::valid_pin(p) {
            return Err("PIN 必须是 4 位数字".into());
        }
    }
    log::info!("收到连接请求：device_id={device_id}（携带 PIN={}）", pin.is_some());

    // 幂等：已经在收这台设备就不重复连。
    //
    // 光看 connections 不够——断开时若没清干净（比如接收线程还在、
    // 或者前端状态没及时刷新导致用户又点了一次「连接」），
    // 会出现同一台设备占了两个 stream_id 的情况：
    // 混音台显示 2 路，实际是同一个音源被重复接收。
    // 所以这里同时看 incoming 里有没有这个 device_id。
    {
        let already = state.engine.incoming.lock().iter().any(|s| s.device_id == device_id);
        if already || state.connections.lock().contains_key(&device_id) {
            log::info!("{device_id} 已在接收中，忽略重复连接请求");
            return Err("已经连接到这台设备了".into());
        }
    }

    let peer = match state.peers.get(&device_id) {
        Some(p) => p,
        None => {
            log::warn!("设备 {device_id} 不在列表里（可能是列表刷新的时机问题）");
            return Err("设备不在列表里".into());
        }
    };
    let mode = *state.mode.lock();
    log::info!("准备连接 {} → {}:{}", peer.name, peer.addr.ip(), peer.signal_port);

    // 先检查上限，再分配 stream_id。
    //
    // 顺序反了的话，每次「已满时尝试连接」都会白白消耗一个 stream_id。
    // u16 只有 65535 个，反复触发会造成不必要的提前回绕。
    if state.engine.incoming.lock().len() >= MAX_SOURCES {
        return Err(format!("同时接入的音源已达上限 {MAX_SOURCES} 路"));
    }

    // 分配一个独立的 stream_id。
    //
    // 这个号必须每路不同：混音台按 stream_id 区分音源，
    // 写死成 1 的话第二路会盖掉第一路的数据。
    let stream_id = state.next_stream_id();

    // 信令连接：播放端主动发起
    let signal_addr = SocketAddr::new(peer.addr.ip(), peer.signal_port);
    let hello = Hello {
        role: Role::Player,
        mode,
        device_name: state.self_name.clone(),
        device_id: state.self_id.clone(),
        pin: pin.clone(),
    };

    let joined =
        signaling::join_source_stream(signal_addr, &hello, std::time::Duration::from_secs(5))
            .map_err(|e| format!("连接失败：{e}"))?;
    let accept: Accept = joined.accept;
    let signal_stream = joined.stream;
    // 音源端可能降级：以应答里的实际档位为准，别让界面继续显示请求档位。
    {
        let mut current = state.mode.lock();
        if *current != accept.mode {
            log::info!("音源端实际采用 {} 档（本机请求 {}）", accept.mode.name(), current.name());
            *current = accept.mode;
        }
    }
    // 时钟线程要读 Pong，切模式还要往同一条流里写 Reconfigure。
    // 读写可分开，但写操作必须共用一把锁，否则两个线程会把帧写花。
    let signal_writer = std::sync::Arc::new(parking_lot::Mutex::new(
        signal_stream.try_clone().map_err(|e| format!("信令连接不可写：{e}"))?,
    ));

    // 建立接收通道，绑定这个流自己的 stream_id
    let socket = AudioSocket::bind(0, stream_id).map_err(|e| e.to_string())?;
    let audio_addr = SocketAddr::new(peer.addr.ip(), accept.audio_port);
    socket.set_peer(audio_addr);

    // 播放端先发一个 hello 包，让音源端学到我们的地址
    // 这是实测环境里唯一能打通的顺序：客体先发，宿主才能回
    socket
        .send(kanami_proto::PacketKind::Hello, 0, 0, &[])
        .map_err(|e| format!("握手失败：{e}"))?;

    let source = IncomingSource::new(
        stream_id,
        accept.device_id.clone(),
        accept.device_name.clone(),
        accept.mode,
    );
    let mut source = source;
    // 对端开启了加密：用同一个 PIN 与应答里的盐派生密钥，解密音频负载。
    // 没填 PIN 或格式不对时不可能通过音源端的校验，这里再做一次防御。
    if accept.encrypted {
        let Some(salt) = accept.salt else {
            return Err("对端启用了加密但没有提供配对盐".into());
        };
        let Some(p) = pin.as_deref() else {
            return Err("对端启用了 PIN 加密，请填写 4 位配对码后重试".into());
        };
        let key = derive_key(p, &salt).map_err(|e| format!("配对码无效：{e}"))?;
        source.set_cipher(SecureChannel::new(key));
        log::info!("已启用音频解密（PIN 配对）");
    }
    if !state.engine.add_source(source) {
        log::error!("加入混音台失败（可能已达 {MAX_SOURCES} 路）");
        return Err("加入混音台失败".into());
    }
    state.connections.lock().insert(device_id.clone(), audio_addr);
    state.source_writers.lock().insert(device_id.clone(), std::sync::Arc::clone(&signal_writer));
    log::info!(
        "混音台现在有 {} 路音源（stream_id={stream_id}）",
        state.engine.incoming.lock().len()
    );

    // 接收线程：按 stream_id 精确投递到对应那一路，
    // 不能写 first_mut()——那样所有音源的数据会挤进同一路。
    //
    // **必须能退出**。原来的循环只在 try_recv 返回 Err 时 break，
    // 而断开连接时 socket 本身不会出错——它只是再也收不到包。
    // 于是线程会永远空转（每 1ms 一次），socket 也一直不释放。
    // 每连一次漏一个线程 + 一个 socket，长跑必然耗尽资源。
    //
    // 现在每轮检查这一路是否还在混音台里：被 remove_source 之后就退出。
    let engine = std::sync::Arc::clone(&state.engine);
    std::thread::Builder::new()
        .name(format!("kanami-rx-{stream_id}"))
        .spawn(move || loop {
            // 这一路被移除了就退出，顺带释放 socket
            if !engine.incoming.lock().iter().any(|s| s.stream_id == stream_id) {
                log::debug!("接收线程退出：stream_id={stream_id} 已从混音台移除");
                break;
            }
            match socket.try_recv() {
                Ok(Some((header, payload, _))) => {
                    if header.kind.is_audio() {
                        let mut list = engine.incoming.lock();
                        if let Some(s) = list.iter_mut().find(|s| s.stream_id == stream_id) {
                            s.on_packet(header.seq, header.timestamp_ms, payload);
                        }
                    }
                }
                Ok(None) => std::thread::sleep(std::time::Duration::from_millis(1)),
                Err(_) => break,
            }
        })
        .map_err(|e| e.to_string())?;

    // 时钟同步线程：在保持打开的信令连接上周期性地 Ping/Pong，
    // 用四次时间戳估算两端时钟偏移，供端到端延迟显示使用。
    let engine_clock = std::sync::Arc::clone(&state.engine);
    let epoch = state.started_at;
    let mode_cell = std::sync::Arc::clone(&state.mode);
    let source_writers = std::sync::Arc::clone(&state.source_writers);
    let player_writers = std::sync::Arc::clone(&state.player_writers);
    let clock_device_id = device_id.clone();
    std::thread::Builder::new()
        .name(format!("kanami-clock-{stream_id}"))
        .spawn(move || {
            let mut stream = signal_stream;
            let writer = signal_writer;
            let _ = stream.set_read_timeout(Some(std::time::Duration::from_millis(1200)));
            let _ = stream.set_write_timeout(Some(std::time::Duration::from_secs(1)));
            loop {
                if !engine_clock.incoming.lock().iter().any(|s| s.stream_id == stream_id) {
                    break;
                }
                let t1 = epoch.elapsed().as_millis() as i64;
                let ping = Signal::new(SignalKind::Ping, encode_ping(t1));
                let wrote = {
                    let mut w = writer.lock();
                    ping.write_to(&mut w).is_ok()
                };
                if !wrote {
                    break;
                }
                match Signal::read_from(&mut stream) {
                    Ok(sig) if sig.kind == SignalKind::Pong => {
                        if let Some((rt1, t2, t3)) = decode_pong(&sig.payload) {
                            if rt1 == t1 {
                                let t4 = epoch.elapsed().as_millis() as i64;
                                let list = engine_clock.incoming.lock();
                                if let Some(s) = list.iter().find(|s| s.stream_id == stream_id) {
                                    s.update_clock(t1, t2, t3, t4);
                                }
                            }
                        }
                    }
                    Ok(sig) if sig.kind == SignalKind::Reconfigure => {
                        // 音源端自己切了档位：本机也要重建缓冲，否则帧长/编码
                        // 方式对不上，表现就是突然持续断续或电流声。
                        if let Some(mode) =
                            sig.payload.first().and_then(|b| QualityMode::from_u8(*b))
                        {
                            let skip = clock_device_id.clone();
                            match crate::state::change_mode(
                                engine_clock.as_ref(),
                                &mode_cell,
                                &player_writers,
                                &source_writers,
                                None,
                                Some(&skip),
                                mode,
                            ) {
                                Ok(()) => log::info!("音源端要求切换为 {} 档", mode.name()),
                                Err(e) => log::warn!("按音源端要求切换模式失败：{e}"),
                            }
                        } else {
                            log::warn!("音源端发来无法识别的模式");
                        }
                    }
                    Ok(_) => {}
                    Err(e)
                        if e.kind() == std::io::ErrorKind::WouldBlock
                            || e.kind() == std::io::ErrorKind::TimedOut => {}
                    Err(_) => break,
                }
                std::thread::sleep(std::time::Duration::from_millis(1000));
            }
            // 连接结束（主动断开或音源消失）：清理写端，并尽量告诉音源端。
            // 如果 disconnect_peer 已经先处理过，这里就不要重复发 Leave。
            let still_registered = source_writers.lock().remove(&clock_device_id).is_some();
            if still_registered {
                let mut w = writer.lock();
                let _ = Signal::new(SignalKind::Leave, b"bye".to_vec()).write_to(&mut w);
            }
            log::debug!("时钟同步线程退出：stream_id={stream_id}");
        })
        .map_err(|e| e.to_string())?;

    log::info!("已连接 {device_id}，stream_id={stream_id}");

    // Android：开前台服务，否则锁屏后音频线程会被系统冻结
    #[cfg(target_os = "android")]
    crate::playback_service::start(&format!("正在接收 {}", accept.device_name));

    Ok(())
}

#[tauri::command]
pub fn disconnect_peer(state: State<'_, AppState>, device_id: String) -> bool {
    // 入口就打日志：如果连这行都看不到，说明前端根本没调到这里，
    // 排查方向就完全不同（UI 事件没触发 vs 后端失败）。
    log::info!("收到断开请求：device_id={device_id}");

    // 注意：**不能因为 connections 里没有就直接返回**。
    //
    // 两个表是分开维护的：connections 记「这次连接用的对端地址」，
    // incoming 记「混音台上那一路音源」。理论上同步增删，
    // 但接收线程异常退出、或某次 add 成功而 insert 失败时，
    // 可能出现「incoming 有、connections 没有」的残留。
    //
    // 原来的写法在这种情况下会提前 return false，
    // 残留的音源就永远占了混音台一个槽位——用户重连时会发现
    // 明明断了却显示「2 路」，而且接不了新设备（到上限）。
    let had_conn = state.connections.lock().remove(&device_id).is_some();

    // 通知音源端断开并丢弃写端副本。时钟线程随后检测到这一路已移除，
    // 自己退出；写端已被移走时它就不会再重复发 Leave。
    if let Some(writer) = state.source_writers.lock().remove(&device_id) {
        let mut stream = writer.lock();
        let _ = Signal::new(SignalKind::Leave, b"bye".to_vec()).write_to(&mut stream);
    }

    // 按 device_id 找到对应那一路并移除，而不是盲目移除第一路
    let stream_id =
        state.engine.incoming.lock().iter().find(|s| s.device_id == device_id).map(|s| s.stream_id);

    let mut removed_source = false;
    if let Some(id) = stream_id {
        state.engine.remove_source(id);
        // 清掉输出缓冲里还没播出去的音频。
        //
        // 不清的话，断开后声音还会继续响将近两秒（环形缓冲约 2 秒），
        // 用户会以为「断开」没生效——实测就是这个现象。
        state.engine.output.clear();
        removed_source = true;
    }

    if !had_conn && !removed_source {
        log::warn!("断开 {device_id}：连接表和混音台里都没有它");
        return false;
    }
    if !had_conn {
        log::warn!("断开 {device_id}：连接表里没有，但混音台残留了一路，已清理");
    }

    // 没有任何音源了就把前台服务停掉，别让通知栏一直挂着
    #[cfg(target_os = "android")]
    if state.engine.incoming.lock().is_empty() {
        crate::playback_service::stop();
    }

    true
}

/// 本机信息：给用户看「让别人连我该填什么」。
#[derive(Debug, Serialize)]
pub struct LocalInfo {
    pub device_id: String,
    pub name: String,
    pub addresses: Vec<String>,
    pub audio_port: u16,
    pub signal_port: u16,
    pub platform: String,
}

#[tauri::command]
pub fn get_local_info(state: State<'_, AppState>) -> LocalInfo {
    let addrs =
        kanami_net::audio_socket::local_ipv4_addrs().into_iter().map(|ip| ip.to_string()).collect();
    LocalInfo {
        device_id: state.self_id.clone(),
        name: state.self_name.clone(),
        addresses: addrs,
        audio_port: state.audio_port.load(Ordering::Relaxed) as u16,
        signal_port: state.signal_port.load(Ordering::Relaxed) as u16,
        platform: platform::caps().platform,
    }
}

#[tauri::command]
pub fn set_source_volume(state: State<'_, AppState>, stream_id: u16, gain: f32) -> bool {
    let mut mixer = state.engine.mixer.lock();
    if let Some(s) = mixer.source_mut(stream_id) {
        s.gain = gain.clamp(0.0, 4.0);
        true
    } else {
        false
    }
}

#[tauri::command]
pub fn set_source_muted(state: State<'_, AppState>, stream_id: u16, muted: bool) -> bool {
    let mut mixer = state.engine.mixer.lock();
    if let Some(s) = mixer.source_mut(stream_id) {
        s.muted = muted;
        true
    } else {
        false
    }
}

#[tauri::command]
pub fn set_source_solo(state: State<'_, AppState>, stream_id: u16, solo: bool) -> bool {
    let mut mixer = state.engine.mixer.lock();
    if let Some(s) = mixer.source_mut(stream_id) {
        s.solo = solo;
        true
    } else {
        false
    }
}

/// 音源端：批准一个播放端接入。
#[tauri::command]
pub fn approve_peer(app: tauri::AppHandle, state: State<'_, AppState>, device_id: String) -> bool {
    state.trusted.lock().insert(device_id.clone());
    state.pending.lock().retain(|p| p.device_id != device_id);
    // 立刻落盘。
    //
    // 不保存的话，应用重启后白名单回到空集，同一台播放端又会被拒——
    // 用户看到的是「以前授权过，怎么又要授权」，很容易以为连接坏了。
    crate::persist::save_trusted(&app, &state.trusted.lock());
    log::info!("已授权 {device_id} 并保存");
    true
}

#[tauri::command]
pub fn reject_peer(state: State<'_, AppState>, device_id: String) -> bool {
    state.pending.lock().retain(|p| p.device_id != device_id);
    true
}

/// 撤销对某台播放端的授权。
///
/// 之前只有 approve 没有 revoke：一旦允许过，那台设备就永久有访问权。
/// 这是个真实的隐私缺口——用户没有反悔的途径，
/// 只能靠「卸载应用」或「手动删配置文件」。
///
/// 撤销后如果它正在连着，一并断开：授权没了，连接也不该继续。
#[tauri::command]
pub fn revoke_peer(app: tauri::AppHandle, state: State<'_, AppState>, device_id: String) -> bool {
    // 一次取锁完成两件事：移除 + 拿快照。避免二次取锁期间被其它线程改动。
    let removed = {
        let mut trusted = state.trusted.lock();
        crate::persist::remove_trusted(&mut trusted, &device_id)
    };
    if removed {
        crate::persist::save_trusted(&app, &state.trusted.lock());
        log::info!("已撤销 {device_id} 的授权");
    } else {
        log::info!("撤销 {device_id}：本来就没授权过");
    }

    // 授权撤销后，正在进行的连接也要断掉。
    // 否则用户点了「撤销」，对方还在出声，看起来像没生效。
    if state.connections.lock().contains_key(&device_id) {
        let _ = disconnect_peer(state, device_id);
    }
    removed
}

/// 当前已授权（永久允许接入）的设备列表。
#[tauri::command]
pub fn list_trusted(state: State<'_, AppState>) -> Vec<String> {
    let mut out: Vec<String> = state.trusted.lock().iter().cloned().collect();
    out.sort();
    out
}

#[tauri::command]
pub fn list_pending_requests(state: State<'_, AppState>) -> Vec<PendingRequest> {
    state.pending.lock().clone()
}
