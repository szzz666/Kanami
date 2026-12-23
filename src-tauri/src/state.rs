//! 应用运行时状态。
//!
//! 把引擎、发现、授权、连接管理放在一起，供命令层调用。

#![forbid(unsafe_code)]

use std::collections::{HashMap, HashSet};
use std::net::{SocketAddr, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use kanami_engine::engine::Engine;
use kanami_net::discovery::{Broadcaster, DiscoveredVia, PeerDevice, PeerTable};
use kanami_net::signaling::{
    decode_ping, encode_pong, Accept, RejectReason, Signal, SignalKind, SignalListener,
};
use kanami_proto::{Hello, QualityMode, Role};
use parking_lot::Mutex;
#[cfg(target_os = "android")]
use tauri::Manager;
use tauri::{AppHandle, Emitter};

/// 读一条信令的最大等待时间。
///
/// 信令帧很小，正常情况下一毫秒内就到齐了。给 2 秒是留足 Wi-Fi 抖动的余量，
/// 同时保证一个哑巴客户端最多把主循环拖住 2 秒，而不是无限期。
const SIGNAL_READ_TIMEOUT: Duration = Duration::from_secs(2);

/// 信令连接的可写句柄表。
///
/// 读和写分在不同线程（时钟线程读 Pong、切模式线程写 Reconfigure），
/// 用同一把锁串行化写操作，避免两个线程往同一条 TCP 流里交错写帧。
pub(crate) type SignalWriters = Arc<Mutex<HashMap<String, Arc<Mutex<TcpStream>>>>>;

/// 播放端等待音源端确认的请求。
#[derive(Debug, Clone, serde::Serialize)]
pub struct PendingRequest {
    pub device_id: String,
    pub name: String,
    pub addr: String,
}

/// 混音台里一路音源的元数据快照。
///
/// 抽成结构体而不是长元组，是为了让「先取快照、再取另一把锁」
/// 这个约束更清晰：数据先拷出来，锁就该放掉。
struct SourceMeta {
    stream_id: u16,
    device_id: String,
    name: String,
    mode: String,
    packets: u64,
    lost: u64,
    underruns: u64,
    late: u64,
    buffer_ms: u32,
    latency_ms: i64,
    active: bool,
}

/// 应用全局状态。
pub struct AppState {
    pub engine: Arc<Engine>,
    pub peers: Arc<PeerTable>,
    pub broadcaster: Mutex<Option<Broadcaster>>,
    /// 本机设备标识。
    pub self_id: String,
    pub self_name: String,
    /// 本机音频端口。
    pub audio_port: AtomicU32,
    /// 本机信令端口。
    pub signal_port: AtomicU32,
    /// 信令监听器（作为音源端）。
    pub listener: Mutex<Option<SignalListener>>,
    /// 已授权可接入的播放端。
    ///
    /// 用 Arc 包着是为了能交给信令线程：处理接入请求不能占用主循环，
    /// 而线程需要 'static 的句柄。
    pub trusted: Arc<Mutex<HashSet<String>>>,
    /// PIN 配对与音频加密配置。
    pub pairing: Arc<Mutex<crate::persist::PairingConfig>>,
    /// 等待用户确认的接入请求。
    pub pending: Arc<Mutex<Vec<PendingRequest>>>,
    /// 当前模式。共享给信令/时钟线程，模式变化时它们也要更新本机状态。
    pub mode: Arc<Mutex<QualityMode>>,
    /// 本机作为音源端已接受的播放端信令写端（key 为对端 addr 字符串）。
    pub player_writers: SignalWriters,
    /// 本机作为播放端已连接的音源信令写端（key 为 device_id）。
    pub source_writers: SignalWriters,
    /// 已连接的对端（播放端视角）。
    pub connections: Mutex<HashMap<String, SocketAddr>>,
    /// 下一个可用的 stream_id。
    ///
    /// 每接一路音源分配一个新号：混音台靠它区分来源，
    /// 复用同一个号会让后接的那路盖掉前面的数据。
    next_stream: AtomicU32,
    /// 手动添加的设备。
    pub manual_peers: Mutex<HashMap<String, SocketAddr>>,
    /// 上次广播时刻。
    last_announce: Mutex<Option<Instant>>,
    /// 统计。
    pub started_at: Instant,
    pub tick_count: AtomicU64,
    /// 播放器线程是否已启动。
    ///
    /// 播放器本身（cpal Stream）不能放进这里：它是 !Send，
    /// 而 Tauri 的 managed state 要求 Send + Sync。
    /// 所以播放器活在自己的线程里，这里只留一个标志。
    pub player_started: AtomicBool,
}

impl AppState {
    pub fn new(app: &AppHandle) -> anyhow::Result<Self> {
        let peers = Arc::new(PeerTable::new());
        let self_id = device_identity(app);
        let self_name = hostname();

        // 广播器失败不能静默吞掉：这是「局域网自动发现」的唯一出口，
        // 它挂了的表现是「设备列表永远空着」，而其它一切（手动 IP、
        // 信令、音频）都正常——最难查的那类故障。
        let broadcaster = match Broadcaster::start(Arc::clone(&peers), self_id.clone()) {
            Ok(Some(b)) => {
                log::info!("发现广播已启动（{}）", b.local_addr_label());
                Some(b)
            }
            Ok(None) => {
                log::warn!("发现端口被占用，自动发现不可用；仍可用手动 IP 连接");
                None
            }
            Err(e) => {
                log::error!("发现广播启动失败：{e}；自动发现不可用");
                None
            }
        };

        // 音源端信令监听：绑定 0 端口让系统分配。
        //
        // 绑完必须把实际端口记下来，否则广播出去的是 0，
        // 别的设备发现得到但你永远连不上——实测就是这个问题：
        // 诊断探针看到「Android SM-G998B 音频端口=0 信令端口=0」。
        // 绑定失败必须记日志，不能 .ok() 一吞了之——
        // 那样信令端口会静默变成 0，广播出去后别人永远连不上，
        // 而界面上看不出任何异常。
        let listener = match SignalListener::bind(0) {
            Ok(l) => Some(l),
            Err(e) => {
                log::error!("信令监听绑定失败：{e}（其他设备将无法连接本机）");
                None
            }
        };
        let signal_port = listener
            .as_ref()
            .and_then(|l| match l.local_port() {
                Ok(p) => Some(p),
                Err(e) => {
                    log::error!("取信令端口失败：{e}");
                    None
                }
            })
            .unwrap_or(0);

        if signal_port == 0 {
            log::error!("信令端口为 0，本机将无法被其他设备连接");
        } else {
            log::info!("信令监听端口 {signal_port}");
        }

        Ok(Self {
            engine: Arc::new(Engine::new()),
            peers,
            broadcaster: Mutex::new(broadcaster),
            self_id,
            self_name,
            audio_port: AtomicU32::new(0),
            signal_port: AtomicU32::new(u32::from(signal_port)),
            listener: Mutex::new(listener),
            trusted: Arc::new(Mutex::new(crate::persist::load_trusted(app))),
            pairing: Arc::new(Mutex::new(crate::persist::load_pairing(app))),
            pending: Arc::new(Mutex::new(Vec::new())),
            mode: Arc::new(Mutex::new(QualityMode::Standard)),
            player_writers: Arc::new(Mutex::new(HashMap::new())),
            source_writers: Arc::new(Mutex::new(HashMap::new())),
            connections: Mutex::new(HashMap::new()),
            next_stream: AtomicU32::new(1),
            manual_peers: Mutex::new(HashMap::new()),
            last_announce: Mutex::new(None),
            started_at: Instant::now(),
            tick_count: AtomicU64::new(0),
            player_started: AtomicBool::new(false),
        })
    }

    /// 分配一个新的 stream_id。从 1 开始，0 保留给控制消息。
    pub fn next_stream_id(&self) -> u16 {
        let id = self.next_stream.fetch_add(1, Ordering::Relaxed);
        // u16 用满后回绕到 1，跳过 0
        if id == 0 || id > u16::MAX as u32 {
            self.next_stream.store(2, Ordering::Relaxed);
            return 1;
        }
        id as u16
    }

    /// 周期性维护。
    pub fn tick(&self, app: &AppHandle) -> anyhow::Result<()> {
        self.tick_count.fetch_add(1, Ordering::Relaxed);

        // 每 2 秒广播一次，顺带收别人的广播
        let should_announce = {
            let last = self.last_announce.lock();
            last.map(|t| t.elapsed() >= Duration::from_secs(2)).unwrap_or(true)
        };

        if should_announce {
            *self.last_announce.lock() = Some(Instant::now());
            let me = PeerDevice {
                device_id: self.self_id.clone(),
                name: self.self_name.clone(),
                role: Role::Both,
                audio_port: self.audio_port.load(Ordering::Relaxed) as u16,
                signal_port: self.signal_port.load(Ordering::Relaxed) as u16,
                mode: *self.mode.lock(),
                addr: SocketAddr::from(([127, 0, 0, 1], 0)),
                via: DiscoveredVia::Broadcast,
                last_seen: Instant::now(),
            };
            if let Some(b) = self.broadcaster.lock().as_ref() {
                b.tick(&me);
            }
        }

        // 信令接入（只做非阻塞 accept，真正的读包交给独立线程）
        self.accept_signals(app);

        // 发送泵：把采集到的样本喂给编码器并发 UDP。
        // 不调这一步的话采集回调拿到的数据只是躺在环形缓冲里，
        // 一个包都不会发出去——整条发送链路等于没接通。
        if self.engine.outgoing.lock().is_some() {
            let now_ms = self.started_at.elapsed().as_millis() as u32;
            crate::pump_capture(self.engine.as_ref(), now_ms);
        }

        // 混音节拍：主循环 20ms 一轮，正好是标准档一帧。
        // 真正的出声时刻由 cpal 按设备时钟拉取，这里只负责把解码结果
        // 推进输出缓冲，两者速度不匹配时由环形缓冲吸收。
        self.engine.mix_once();

        // 在发送 socket 上收一轮包。
        //
        // 这一步看着多余（音源端不是只管发吗），实际是整条链路的前提：
        // AudioSocket::send 在 peer 为 None 时静默返回 Ok(false)，
        // 而 peer 只能靠「从收到的包里学」——播放端连上来后会先发一个
        // Hello 到这个端口。不在这里收，音源端永远学不到播放端地址，
        // 编码照跑、序号照加，包却一个都没出去。
        if let Some(out) = self.engine.outgoing.lock().as_ref() {
            while let Ok(Some(_)) = out.socket.try_recv() {}
        }

        // 保活
        if let Some(out) = self.engine.outgoing.lock().as_ref() {
            out.socket.maybe_keepalive();
        }

        // 推状态给前端
        // 状态推送失败要能看见：前端完全依赖这个事件更新界面，
        // 它静默失败的表现是「后端一切正常，界面数字永远不动」。
        if let Err(e) = app.emit("kanami://status", self.status_snapshot()) {
            log::warn!("状态推送失败：{e}");
        }
        Ok(())
    }

    /// 接受音源端的接入请求。
    ///
    /// 这里**只做非阻塞的 accept**，读包回包都丢给独立线程。
    ///
    /// 原因是实测出来的一个死锁：这个函数原来串在主循环里（20ms 一轮），
    /// 而读信令是阻塞的。只要有一个客户端连上却不发数据——浏览器探活、
    /// 端口扫描、或者对端在写之前就崩了——整个主循环就停在那里：
    /// 不再广播（别的设备看不到本机）、不再收音频、不再推状态。
    /// 表现出来就是「应用还在，但谁都连不上，界面数字全冻住」。
    fn accept_signals(&self, _app: &AppHandle) {
        let guard = self.listener.lock();
        let Some(listener) = guard.as_ref() else { return };

        while let Ok(Some((stream, addr))) = listener.try_accept() {
            // 线程里要用到的状态先克隆出来。都是 Arc 或小字符串，
            // 克隆很便宜，而且能避免把 &self 借进 'static 线程。
            let info = SignalContext {
                self_id: self.self_id.clone(),
                self_name: self.self_name.clone(),
                audio_port: self.audio_port.load(Ordering::Relaxed) as u16,
                mode: Arc::clone(&self.mode),
                engine: Arc::clone(&self.engine),
                player_writers: Arc::clone(&self.player_writers),
                source_writers: Arc::clone(&self.source_writers),
                trusted: Arc::clone(&self.trusted),
                pairing: Arc::clone(&self.pairing),
                pending: Arc::clone(&self.pending),
                epoch: self.started_at,
            };

            let spawned = std::thread::Builder::new()
                .name("kanami-signal".into())
                .spawn(move || handle_signal(stream, addr, &info));
            if let Err(e) = spawned {
                log::error!("信令线程启动失败：{e}");
            }
        }
    }

    /// 当前状态快照，推给前端。
    pub fn status_snapshot(&self) -> serde_json::Value {
        let engine_status = self.engine.status();
        // 档位以用户选择为准。没有收发流时 engine.status() 只能回落到默认档，
        // 之前会导致空载时选「高音质」下一帧又被状态轮询改回「标准」。
        let current_mode = *self.mode.lock();
        let now_local = self.started_at.elapsed().as_millis() as i64;

        // 混音台的每路控制状态（音量/静音/独奏）也要回传。
        //
        // 不回传的话前端只能写死：之前桌面端的「独奏」按钮永远传 true，
        // 点了就取消不掉，因为界面根本不知道自己当前是什么状态。
        // 移动端更是干脆没做独奏——没有可读状态，做出来也没法正确显示。
        // 先把每路源的元数据克隆出来，**放掉 incoming 锁**，
        // 再单独取 mixer 读控制状态。两把锁绝不重叠。
        //
        // 原来是「持 mixer 时取 incoming」，而 add_source 是
        // 「持 incoming 时取 mixer」——又一处锁序反转，会 ABBA 死锁。
        let snapshot: Vec<SourceMeta> = {
            let list = self.engine.incoming.lock();
            list.iter()
                .map(|s| {
                    let latency = s.latency_ms(now_local).unwrap_or(-1);
                    SourceMeta {
                        stream_id: s.stream_id,
                        device_id: s.device_id.clone(),
                        name: s.name.clone(),
                        mode: s.mode.name().to_string(),
                        packets: s.packets.load(Ordering::Relaxed),
                        lost: s.lost_count(),
                        underruns: s.underrun_count(),
                        late: s.late_count(),
                        buffer_ms: s.buffer_ms.load(Ordering::Relaxed),
                        latency_ms: latency,
                        active: s.active.load(Ordering::Relaxed),
                    }
                })
                .collect()
        };

        let mixer = self.engine.mixer.lock();
        let sources: Vec<serde_json::Value> = snapshot
            .iter()
            .map(|m| {
                let ctl = mixer.source(m.stream_id);
                serde_json::json!({
                    "stream_id": m.stream_id,
                    "device_id": m.device_id,
                    "name": m.name,
                    "mode": m.mode,
                    "packets": m.packets,
                    "lost": m.lost,
                    "underruns": m.underruns,
                    "late": m.late,
                    "buffer_ms": m.buffer_ms,
                    "latency_ms": m.latency_ms,
                    "synced": m.latency_ms >= 0,
                    "active": m.active,
                    "gain": ctl.map(|c| c.gain).unwrap_or(1.0),
                    "muted": ctl.map(|c| c.muted).unwrap_or(false),
                    "solo": ctl.map(|c| c.solo).unwrap_or(false),
                })
            })
            .collect();
        drop(mixer);

        // 每 50 次 tick 打一次状态摘要。
        // 排查「后端连上了但界面没反应」这类问题时，
        // 需要能确认快照里到底有没有音源，而不是靠猜。
        let tick = self.tick_count.load(Ordering::Relaxed);
        if tick % 50 == 0 {
            log::info!(
                "状态快照：音源 {} 路，接收={}，包数={:?}",
                sources.len(),
                engine_status.receiving,
                sources.iter().map(|s| s["packets"].clone()).collect::<Vec<_>>()
            );
        }

        serde_json::json!({
            "sending": engine_status.sending,
            // 采集健康状态。
            //
            // 之前完全没暴露：CaptureStats.failed 被 13 处代码设置、
            // 从来没被读过。设备被占用、权限不足、采集助手崩溃时，
            // 用户看到的是「正在发送」+ 一片静音，无从判断原因。
            "capture_failed": engine_status.capture_failed,
            "capture_frames": engine_status.capture_frames,
            // 播放侧健康。同构问题：OutputHealth.failed 会被 cpal 的
            // error callback 设置，但从来没人读，表现是「界面正常但没声音」。
            "playback_failed": engine_status.playback_failed,
            "playback_callbacks": engine_status.playback_callbacks,
            // 实际发出的包数。与 outgoing_frames 对比能看出
            // 「编码了但没发出去」——AudioSocket 没学到对端地址时
            // send 返回 Ok(false) 且不计数。
            "packets_sent": engine_status.packets_sent,
            "bytes_sent": engine_status.bytes_sent,
            "receiving": engine_status.receiving,
            "source_count": engine_status.source_count,
            "outgoing_frames": engine_status.outgoing_frames,
            "mode": current_mode.name(),
            "sources": sources,
            "self_id": self.self_id,
            "self_name": self.self_name,
            "audio_port": self.audio_port.load(Ordering::Relaxed),
            "signal_port": self.signal_port.load(Ordering::Relaxed),
            "uptime_secs": self.started_at.elapsed().as_secs(),
        })
    }
}

/// 生成稳定的设备标识。
///
/// 存到应用配置目录，第一次生成后一直复用——
/// 「首次接入需确认」的白名单靠它认设备。
fn device_identity(app: &AppHandle) -> String {
    let dir = dirs_config_dir(app);
    let path = dir.join("device_id");
    if let Ok(existing) = std::fs::read_to_string(&path) {
        let trimmed = existing.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    let id = uuid::Uuid::new_v4().to_string();
    let _ = std::fs::create_dir_all(&dir);
    let _ = std::fs::write(&path, &id);
    id
}

fn dirs_config_dir(app: &AppHandle) -> std::path::PathBuf {
    let _ = app; // 桌面端不使用 AppHandle，这里显式消费掉避免未使用警告
                 // Android 上进程工作目录是 /，之前落到 ./kanami-data 时根本写不进去，
                 // 每次启动都会生成新的 device_id，导致「授权一次」形同虚设、
                 // 每次重开都要重新确认。改用 Tauri 的应用数据目录，跨重启保留。
    #[cfg(target_os = "android")]
    {
        if let Ok(dir) = app.path().app_data_dir() {
            return dir;
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Some(home) = std::env::var_os("HOME") {
            return std::path::PathBuf::from(home).join("Library/Application Support/Kanami");
        }
    }
    #[cfg(target_os = "windows")]
    {
        if let Some(appdata) = std::env::var_os("APPDATA") {
            return std::path::PathBuf::from(appdata).join("Kanami");
        }
    }
    #[cfg(target_os = "linux")]
    {
        if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME") {
            return std::path::PathBuf::from(xdg).join("kanami");
        }
        if let Some(home) = std::env::var_os("HOME") {
            return std::path::PathBuf::from(home).join(".config/kanami");
        }
    }
    std::path::PathBuf::from("./kanami-data")
}

/// 取一个能让人认出来的设备名。
///
/// Android 上没有 hostname 可执行文件，直接调会失败并回退成
/// 毫无辨识度的占位名（实测显示成了 "localhost"）。
/// 移动端改用系统属性里的机型，桌面端仍然优先用主机名。
fn hostname() -> String {
    #[cfg(target_os = "android")]
    {
        // ro.product.model 通常是 "SM-G998B" 这类机型名，比主机名更有辨识度
        for prop in ["ro.product.model", "ro.product.device", "ro.product.name"] {
            if let Ok(output) = std::process::Command::new("getprop").arg(prop).output() {
                if let Ok(text) = String::from_utf8(output.stdout) {
                    let trimmed = text.trim();
                    if !trimmed.is_empty() {
                        return format!("Android {trimmed}");
                    }
                }
            }
        }
        return "Android 设备".into();
    }

    #[cfg(not(target_os = "android"))]
    {
        for cmd in ["hostname", "uname"] {
            let mut command = std::process::Command::new(cmd);
            if cmd == "uname" {
                command.arg("-n");
            }
            if let Ok(output) = command.output() {
                if let Ok(text) = String::from_utf8(output.stdout) {
                    let trimmed = text.trim();
                    // "localhost" 这种名字没有任何辨识度，等于没有
                    if !trimmed.is_empty() && trimmed != "localhost" {
                        return trimmed.to_string();
                    }
                }
            }
        }
        "Kanami 设备".into()
    }
}
/// 切换本机引擎的档位：发送端重建编码器，接收端重建抖动缓冲/解码器。
///
/// 不广播。广播由 [`change_mode`] 统一处理，避免在信号处理里
/// 因为跳过自己/回送通知这类细节写出两套逻辑。
pub(crate) fn switch_mode(engine: &Engine, mode: QualityMode) -> Result<(), String> {
    if let Some(outgoing) = engine.outgoing.lock().as_mut() {
        outgoing.set_mode(mode).map_err(|e| format!("切换失败：{e}"))?;
    }
    engine.set_receive_mode(mode);
    Ok(())
}

/// 通过已保存的写端向对端发送 Reconfigure。
///
/// 写失败就移除该写端：对端已经断开，留着只会在下次切换时反复报错。
pub(crate) fn broadcast_reconfigure(
    writers: &SignalWriters,
    mode: QualityMode,
    skip: Option<&str>,
) {
    let entries: Vec<(String, Arc<Mutex<TcpStream>>)> = writers
        .lock()
        .iter()
        .filter(|(key, _)| skip != Some(key.as_str()))
        .map(|(key, writer)| (key.clone(), Arc::clone(writer)))
        .collect();
    let signal = Signal::new(SignalKind::Reconfigure, vec![mode as u8]);
    for (key, writer) in entries {
        let mut stream = writer.lock();
        if let Err(e) = signal.write_to(&mut stream) {
            log::warn!("通知 {key} 切换模式失败：{e}");
            writers.lock().remove(&key);
        }
    }
}

/// 全局切档：本机立刻生效，并通知所有对端。
///
/// `skip_player` / `skip_source` 用于「消息来源」——对端主动要求切档时
/// 不用再把同一条 Reconfigure 发回去，否则源-播放端之间会互相回声。
pub(crate) fn change_mode(
    engine: &Engine,
    mode_cell: &Arc<Mutex<QualityMode>>,
    player_writers: &SignalWriters,
    source_writers: &SignalWriters,
    skip_player: Option<&str>,
    skip_source: Option<&str>,
    mode: QualityMode,
) -> Result<(), String> {
    if *mode_cell.lock() == mode {
        return Ok(());
    }
    switch_mode(engine, mode)?;
    *mode_cell.lock() = mode;
    broadcast_reconfigure(player_writers, mode, skip_player);
    broadcast_reconfigure(source_writers, mode, skip_source);
    Ok(())
}

/// 处理一条接入请求所需的全部状态。
///
/// 单独打包是因为信令处理已经挪到独立线程：线程拿不到 &AppState
/// （生命周期不够长），只能带一份克隆出来、'static 的上下文。
struct SignalContext {
    self_id: String,
    self_name: String,
    audio_port: u16,
    mode: Arc<Mutex<QualityMode>>,
    engine: Arc<Engine>,
    player_writers: SignalWriters,
    source_writers: SignalWriters,
    trusted: Arc<Mutex<HashSet<String>>>,
    pairing: Arc<Mutex<crate::persist::PairingConfig>>,
    pending: Arc<Mutex<Vec<PendingRequest>>>,
    /// 本机单调时钟起点，与音频包时间戳同源，用于 Ping/Pong 时钟同步。
    epoch: Instant,
}

/// 在一个独立线程里读完一条信令并作出应答。
///
/// 独立线程的意义不只是并发——是**隔离**。读 TCP 是阻塞的，
/// 放在主循环里等于把一个饿死的客户端变成整个应用的停机。
fn handle_signal(mut stream: std::net::TcpStream, addr: SocketAddr, ctx: &SignalContext) {
    let _ = stream.set_read_timeout(Some(SIGNAL_READ_TIMEOUT));
    let _ = stream.set_write_timeout(Some(SIGNAL_READ_TIMEOUT));

    let signal = match Signal::read_from(&mut stream) {
        Ok(s) => s,
        Err(e) => {
            log::warn!("来自 {addr} 的信令读取失败：{e}");
            return;
        }
    };
    log::info!("收到来自 {addr} 的信令：{:?}", signal.kind);

    match signal.kind {
        SignalKind::Join => {
            let Ok(hello) = Hello::decode(&signal.payload) else {
                log::warn!("来自 {addr} 的 Hello 解析失败");
                return;
            };
            log::info!("播放端请求接入：{} [{}]", hello.device_name, hello.device_id);

            // PIN 配对：音源端开启后，播放端必须提供正确的 4 位配对码。
            // 校验放在授权之前：猜错 PIN 的请求连「待确认」都不该产生。
            let pairing = ctx.pairing.lock().clone();
            if pairing.enabled {
                match hello.pin.as_deref() {
                    None => {
                        let reason = RejectReason::PinRequired;
                        let _ = Signal::new(SignalKind::Reject, reason.code().as_bytes().to_vec())
                            .write_to(&mut stream);
                        log::info!("回绝 {addr}：本机开启了 PIN 配对，对方未提供配对码");
                        return;
                    }
                    Some(pin) if pin != pairing.pin => {
                        let reason = RejectReason::BadPin;
                        let _ = Signal::new(SignalKind::Reject, reason.code().as_bytes().to_vec())
                            .write_to(&mut stream);
                        log::info!("回绝 {addr}：PIN 配对码不正确");
                        return;
                    }
                    Some(_) => {}
                }
            }

            // 未授权：挂起等待用户确认
            if !ctx.trusted.lock().contains(&hello.device_id) {
                let mut pending = ctx.pending.lock();
                // 同一个设备重试多次时不重复堆积
                if !pending.iter().any(|p| p.device_id == hello.device_id) {
                    pending.push(PendingRequest {
                        device_id: hello.device_id.clone(),
                        name: hello.device_name.clone(),
                        addr: addr.to_string(),
                    });
                }
                drop(pending);

                let reason = RejectReason::NotTrusted;
                let _ = Signal::new(SignalKind::Reject, reason.code().as_bytes().to_vec())
                    .write_to(&mut stream);
                log::info!("回绝 {addr}：尚未在本机确认");
                return;
            }

            // 还没开始发送就别答应。
            //
            // audio_port 是 start_sending 时绑定出来的，没点「开始发送」
            // 它就是 0。这时回 Accept 会让播放端拿到「音频端口 0」，
            // 握手成功却发不出包——对方看到的是「连上了但没声音」，
            // 完全不知道是音源端根本没在发送。
            //
            // 明确回一个 ResourceBusy，让播放端能给出准确提示。
            if ctx.audio_port == 0 {
                let reason = RejectReason::ResourceBusy;
                let _ = Signal::new(SignalKind::Reject, reason.code().as_bytes().to_vec())
                    .write_to(&mut stream);
                log::info!("回绝 {addr}：本机还没有开始发送（音频端口未就绪）");
                return;
            }

            // 播放端决定档位：连上来时请求什么档，音源端就按什么档编码。
            // 已有其他播放端时广播 Reconfigure，让它们同步重建缓冲——
            // 否则音源切成 20ms 帧、播放端还按 10ms 解，会持续欠载。
            let mut effective_mode = *ctx.mode.lock();
            if hello.mode != effective_mode {
                match change_mode(
                    &ctx.engine,
                    &ctx.mode,
                    &ctx.player_writers,
                    &ctx.source_writers,
                    Some(&addr.to_string()),
                    None,
                    hello.mode,
                ) {
                    Ok(()) => {
                        effective_mode = hello.mode;
                        log::info!("按播放端要求切换为 {} 档", effective_mode.name());
                    }
                    Err(e) => log::warn!(
                        "按播放端要求切换为 {} 失败（{e}），沿用 {} 档",
                        hello.mode.name(),
                        effective_mode.name()
                    ),
                }
            }

            let accept = Accept {
                mode: effective_mode,
                audio_port: ctx.audio_port,
                device_name: ctx.self_name.clone(),
                device_id: ctx.self_id.clone(),
                encrypted: pairing.enabled,
                salt: pairing.enabled.then_some(pairing.salt),
            };
            match Signal::new(SignalKind::Accept, accept.encode()).write_to(&mut stream) {
                Ok(()) => log::info!(
                    "已接受 {addr}，通告音频端口 {}（加密={}，模式={}）",
                    ctx.audio_port,
                    pairing.enabled,
                    effective_mode.name()
                ),
                Err(e) => {
                    log::warn!("应答 {addr} 失败：{e}");
                    return;
                }
            }

            // 保存一个可写句柄，供「音源端换模式」时广播 Reconfigure。
            // 读仍走原始 stream，写统一通过这把 Mutex 串行化。
            let writer = match stream.try_clone() {
                Ok(cloned) => {
                    let w = Arc::new(Mutex::new(cloned));
                    ctx.player_writers.lock().insert(addr.to_string(), Arc::clone(&w));
                    Some(w)
                }
                Err(e) => {
                    log::warn!("克隆播放端信令写端失败：{e}");
                    None
                }
            };

            // 握手成功后保持连接，回答播放端的 Ping 以完成时钟同步。
            // 播放端断开（EOF）或长时间没有请求就退出线程。
            loop {
                match Signal::read_from(&mut stream) {
                    Ok(sig) => match sig.kind {
                        SignalKind::Ping => {
                            if let Some(t1) = decode_ping(&sig.payload) {
                                let t2 = ctx.epoch.elapsed().as_millis() as i64;
                                let t3 = ctx.epoch.elapsed().as_millis() as i64;
                                let pong = Signal::new(SignalKind::Pong, encode_pong(t1, t2, t3));
                                let written = match &writer {
                                    Some(w) => pong.write_to(&mut w.lock()),
                                    None => pong.write_to(&mut stream),
                                };
                                if let Err(e) = written {
                                    log::debug!("回复 Pong 失败，结束信令连接 {addr}：{e}");
                                    break;
                                }
                            }
                        }
                        SignalKind::Reconfigure => {
                            let Some(mode) =
                                sig.payload.first().and_then(|b| QualityMode::from_u8(*b))
                            else {
                                log::warn!("播放端 {addr} 发来无法识别的模式");
                                continue;
                            };
                            match change_mode(
                                &ctx.engine,
                                &ctx.mode,
                                &ctx.player_writers,
                                &ctx.source_writers,
                                Some(&addr.to_string()),
                                None,
                                mode,
                            ) {
                                Ok(()) => log::info!("播放端 {addr} 切换模式为 {}", mode.name()),
                                Err(e) => log::warn!("切换模式为 {} 失败：{e}", mode.name()),
                            }
                        }
                        SignalKind::Leave => {
                            log::info!("播放端 {addr} 断开");
                            break;
                        }
                        other => log::debug!("忽略信令 {other:?}"),
                    },
                    Err(e)
                        if e.kind() == std::io::ErrorKind::WouldBlock
                            || e.kind() == std::io::ErrorKind::TimedOut =>
                    {
                        // 播放端可能还在，只是暂时没有 Ping；继续等
                        continue;
                    }
                    Err(_) => break,
                }
            }
            if writer.is_some() {
                ctx.player_writers.lock().remove(&addr.to_string());
            }
        }
        SignalKind::Leave => {
            log::info!("播放端 {addr} 断开");
        }
        other => log::debug!("忽略信令 {other:?}"),
    }
}

#[cfg(test)]
mod stream_id_tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    use kanami_engine::engine::{IncomingSource, Outgoing};
    use kanami_net::audio_socket::AudioSocket;

    /// 切档必须同时重建发送编码器和接收缓冲。
    ///
    /// 只改一半时，音源端换成 20ms/10ms 帧而播放端还在按旧帧长解，
    /// 表现就是切档后持续欠载、声音断续。
    #[test]
    fn 切档同时更新发送与接收() {
        let engine = kanami_engine::engine::Engine::new();
        let mut outgoing =
            Outgoing::new(AudioSocket::bind(0, 1).unwrap(), QualityMode::Standard).unwrap();
        outgoing.set_mode(QualityMode::Standard).unwrap();
        *engine.outgoing.lock() = Some(outgoing);
        engine.add_source(IncomingSource::new(
            1,
            "dev".into(),
            "设备".into(),
            QualityMode::Standard,
        ));

        let mode = Arc::new(Mutex::new(QualityMode::Standard));
        let players: SignalWriters = Arc::new(Mutex::new(HashMap::new()));
        let sources: SignalWriters = Arc::new(Mutex::new(HashMap::new()));
        change_mode(&engine, &mode, &players, &sources, None, None, QualityMode::HighQuality)
            .expect("切档应当成功");

        assert_eq!(*mode.lock(), QualityMode::HighQuality);
        assert_eq!(engine.outgoing.lock().as_ref().unwrap().mode, QualityMode::HighQuality);
        let list = engine.incoming.lock();
        assert_eq!(list[0].mode, QualityMode::HighQuality);
        assert_eq!(
            list[0].buffer_ms.load(Ordering::Relaxed),
            QualityMode::HighQuality.params().jitter_min_ms
        );
    }

    /// 同一档位重复切换是无害的空操作。
    #[test]
    fn 重复切同一档不报错() {
        let engine = kanami_engine::engine::Engine::new();
        let mode = Arc::new(Mutex::new(QualityMode::LowLatency));
        let players: SignalWriters = Arc::new(Mutex::new(HashMap::new()));
        let sources: SignalWriters = Arc::new(Mutex::new(HashMap::new()));
        change_mode(&engine, &mode, &players, &sources, None, None, QualityMode::LowLatency)
            .unwrap();
        assert!(engine.outgoing.lock().is_none());
        assert_eq!(*mode.lock(), QualityMode::LowLatency);
    }

    /// 复刻 next_stream_id 的逻辑，验证边界。
    ///
    /// 单独抽出来是因为 AppState 需要 AppHandle 才能构造，
    /// 而这段逻辑本身只依赖一个 AtomicU32。
    fn next(counter: &AtomicU32) -> u16 {
        let id = counter.fetch_add(1, Ordering::Relaxed);
        if id == 0 || id > u16::MAX as u32 {
            counter.store(2, Ordering::Relaxed);
            return 1;
        }
        id as u16
    }

    /// 正常序列从 1 开始，且不出现 0。
    ///
    /// stream_id = 0 在协议里保留给控制消息，音频流用到 0 会与它冲突。
    #[test]
    fn 序列从1开始且不出现0() {
        let c = AtomicU32::new(1);
        let ids: Vec<u16> = (0..10).map(|_| next(&c)).collect();
        assert_eq!(ids[0], 1);
        assert_eq!(ids[9], 10);
        assert!(!ids.contains(&0), "0 保留给控制消息，绝不能分配给音频流");
    }

    /// 越过 u16 上限后要回绕到 1，而不是截断或 panic。
    #[test]
    fn 越过上限后回绕到1() {
        // 从 65534 开始：65534、65535、然后回绕
        let c = AtomicU32::new(65534);
        assert_eq!(next(&c), 65534);
        assert_eq!(next(&c), 65535);
        let wrapped = next(&c);
        assert_eq!(wrapped, 1, "用满 u16 后必须回到 1");
        // 回绕后继续正常递增
        assert_eq!(next(&c), 2);
    }

    /// 计数器被意外置 0 时也不能返回 0。
    #[test]
    fn 计数器为0时不返回0() {
        let c = AtomicU32::new(0);
        let id = next(&c);
        assert_ne!(id, 0, "即使计数器是 0 也不能分配 0 号流");
        assert_eq!(id, 1);
    }
}
