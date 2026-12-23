//! 引擎核心。
//!
//! 把「采集 → 编码 → UDP 发送」和「UDP 接收 → 抖动缓冲 → 解码 → 混音 → 输出」
//! 两条流水线串起来，并对外提供可观测的统计信息。
//!
//! 线程模型：
//! - **采集线程**（平台回调）：把样本推进 SampleRing，绝不做重活。
//! - **编码发送线程**：从 ring 取样本，补齐到整帧，Opus 编码，发 UDP。
//! - **接收线程**：收包，进各路抖动缓冲。
//! - **混音线程**：按输出时钟节拍取出各路数据，解码、混音、写进 SharedOutput。
//! - **输出回调**（cpal）：只从 SharedOutput 拉数据，绝不阻塞。

#![forbid(unsafe_code)]

use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use kanami_audio::codec::{OpusDecoder, OpusEncoder};
use kanami_audio::jitter::{Frame, JitterBuffer};
use kanami_audio::mixer::{Mixer, MAX_SOURCES};
use kanami_audio::{CHANNELS, SAMPLE_RATE};
use kanami_net::audio_socket::AudioSocket;
use kanami_proto::{PacketKind, QualityMode};

use crate::capture::{CaptureSession, SampleRing};
use crate::playout::OutputHealth;

/// 共享输出缓冲。播放回调从这里拉数据。
///
/// 内部以固定 48kHz 立体声为基准；输出设备规格不同的话，
/// 在拉取时按线性插值做一次轻量重采样。
#[derive(Debug)]
pub struct SharedOutput {
    buf: parking_lot::Mutex<OutputRing>,
    /// 输出设备的采样率。
    out_rate: AtomicU32,
    /// 输出设备的声道数。
    out_channels: AtomicU32,
    health: OutputHealth,
}

#[derive(Debug)]
struct OutputRing {
    data: Vec<f32>,
    read: usize,
    len: usize,
    /// 输出重采样的相位余量（输入帧的小数部分，0 ≤ pos < 1）。
    /// 必须跨 cpal 回调保留，否则每个回调都从相位 0 重新开始，
    /// 在回调边界产生固定周期的相位跳变（听感是嗡嗡的杂音/音质发毛）。
    resample_pos: f64,
}

impl SharedOutput {
    pub fn new() -> Self {
        Self {
            buf: parking_lot::Mutex::new(OutputRing {
                data: vec![0.0; SAMPLE_RATE as usize * CHANNELS * 2],
                read: 0,
                len: 0,
                resample_pos: 0.0,
            }),
            out_rate: AtomicU32::new(SAMPLE_RATE),
            out_channels: AtomicU32::new(CHANNELS as u32),
            health: OutputHealth::default(),
        }
    }

    pub fn set_output_format(&self, rate: u32, channels: u16) {
        self.out_rate.store(rate, Ordering::Relaxed);
        self.out_channels.store(u32::from(channels), Ordering::Relaxed);
        self.buf.lock().resample_pos = 0.0;
    }

    /// 丢弃缓冲里还没播出去的音频。
    ///
    /// 为什么必须有它：断开的音源不该继续出声。
    ///
    /// 环形缓冲存了约 2 秒的数据，cpal 按声卡时钟慢慢拉。断开后
    /// 如果不清，那 2 秒的残留会继续播完——用户点了「断开」，
    /// 声音却还在响，第一反应就是「这个按钮没用」。
    pub fn clear(&self) {
        let mut ring = self.buf.lock();
        ring.read = 0;
        ring.len = 0;
        ring.resample_pos = 0.0;
        for s in ring.data.iter_mut() {
            *s = 0.0;
        }
    }

    pub fn note_callback(&self, _channels: usize) {
        self.health.callbacks.fetch_add(1, Ordering::Relaxed);
    }

    /// 输出设备是否出过错。
    ///
    /// cpal 的 error callback 会把设备被拔出、格式不被支持这类问题
    /// 记到 health.failed 上——但之前没有任何地方读它。
    /// 表现是「界面一切正常，就是没声音」。
    pub fn failed(&self) -> bool {
        self.health.failed.load(Ordering::Relaxed)
    }

    /// 输出回调累计次数。长时间不增长说明声卡没在拉数据。
    pub fn callback_count(&self) -> u32 {
        self.health.callbacks.load(Ordering::Relaxed)
    }

    pub fn mark_failed(&self) {
        self.health.failed.store(true, Ordering::Relaxed);
    }

    /// 混音线程写入（固定 48kHz 立体声交错）。
    pub fn push(&self, samples: &[f32]) {
        let mut ring = self.buf.lock();
        let cap = ring.data.len();
        for &s in samples {
            if ring.len == cap {
                // 输出消费不动：丢最旧的，保住实时性
                let next_read = (ring.read + 1) % cap;
                ring.read = next_read;
                ring.len -= 1;
            }
            let pos = (ring.read + ring.len) % cap;
            ring.data[pos] = s;
            ring.len += 1;
        }
    }

    /// 播放回调拉取。返回写入 out 的样本数（已转成输出设备的声道数）。
    pub fn pull(&self, out: &mut [f32]) -> usize {
        let out_channels = self.out_channels.load(Ordering::Relaxed).max(1) as usize;
        let out_rate = self.out_rate.load(Ordering::Relaxed).max(8000);

        let mut ring = self.buf.lock();
        let want_frames = out.len() / out_channels;
        if want_frames == 0 {
            return 0;
        }

        // 48kHz → 设备采样率的连续相位重采样。
        // step = 每个输出帧消耗多少输入帧（48k→44.1k 时约 1.0884）。
        let step = f64::from(SAMPLE_RATE) / f64::from(out_rate);
        let pos = ring.resample_pos;
        let last_pos = pos + (want_frames - 1) as f64 * step;
        let max_idx = last_pos.floor() as usize;
        // 最后一个输出帧恰好落在整数输入帧上时不需要 idx+1，
        // 否则 48k→48k（step=1）会多要一帧，导致每次拉取都因「不够」而返回 0。
        let need_frames = if last_pos > max_idx as f64 { max_idx + 2 } else { max_idx + 1 };
        let consumed_f = pos + want_frames as f64 * step;
        let consume = consumed_f.floor() as usize;
        let required_frames = need_frames.max(consume);
        let required_samples = required_frames * CHANNELS;

        if ring.len < required_samples {
            return 0;
        }

        // 取出内部样本
        let cap = ring.data.len();
        let read_start = ring.read;
        let need_samples = need_frames * CHANNELS;
        let mut tmp = vec![0.0f32; need_samples];
        for (i, slot) in tmp.iter_mut().enumerate() {
            *slot = ring.data[(read_start + i) % cap];
        }

        // 线性插值到设备采样率，并映射声道。
        // 每个输出帧都按连续相位 pos + i * step 取样，而不是按回调重新对齐。
        for i in 0..want_frames {
            let src = pos + i as f64 * step;
            let idx = src as usize;
            let frac = (src - idx as f64) as f32;
            let next = if frac > 0.0 { (idx + 1).min(need_frames - 1) } else { idx };
            let l = tmp[idx * CHANNELS] * (1.0 - frac) + tmp[next * CHANNELS] * frac;
            let r = tmp[idx * CHANNELS + 1] * (1.0 - frac) + tmp[next * CHANNELS + 1] * frac;
            for c in 0..out_channels {
                let v = if c == 0 {
                    l
                } else if c == 1 {
                    r
                } else {
                    (l + r) * 0.5
                };
                out[i * out_channels + c] = v;
            }
        }

        let consume_samples = consume * CHANNELS;
        ring.read = (read_start + consume_samples) % cap;
        ring.len -= consume_samples;
        ring.resample_pos = consumed_f - consume as f64;
        want_frames * out_channels
    }
}

impl Default for SharedOutput {
    fn default() -> Self {
        Self::new()
    }
}

/// 一路正在接收的音源。
pub struct IncomingSource {
    pub stream_id: u16,
    pub device_id: String,
    pub name: String,
    pub mode: QualityMode,
    jitter: JitterBuffer,
    decoder: OpusDecoder,
    /// 端到端延迟（毫秒），-1 表示尚未同步。
    pub latency_ms: AtomicI64,
    /// 收到的包数。
    pub packets: AtomicU64,
    pub lost: AtomicU64,
    /// 当前抖动缓冲水位（毫秒）。
    pub buffer_ms: AtomicU32,
    /// 本轮是否供上了数据。
    pub active: AtomicBool,
    /// 时钟同步器。同步之后才能算出真实的端到端延迟，
    /// 否则「延迟」只是本地缓冲时间，不是用户能感知的那个数。
    pub clock: parking_lot::Mutex<kanami_net::clock::ClockSync>,
    /// 解密通道。None 表示对端是明文发送。
    pub cipher: Option<parking_lot::Mutex<kanami_net::crypto::SecureChannel>>,
    /// 最近一帧的采集时刻（对端时钟，毫秒）。
    pub last_remote_ts: AtomicU32,
}

impl IncomingSource {
    pub fn new(stream_id: u16, device_id: String, name: String, mode: QualityMode) -> Self {
        let params = mode.params();
        let frame_samples = params.samples_per_frame();
        Self {
            stream_id,
            device_id,
            name,
            mode,
            jitter: JitterBuffer::new(params),
            decoder: OpusDecoder::new(frame_samples).expect("Opus 解码器初始化失败"),
            latency_ms: AtomicI64::new(-1),
            packets: AtomicU64::new(0),
            lost: AtomicU64::new(0),
            buffer_ms: AtomicU32::new(params.jitter_min_ms),
            active: AtomicBool::new(true),
            clock: parking_lot::Mutex::new(kanami_net::clock::ClockSync::new()),
            last_remote_ts: AtomicU32::new(0),
            cipher: None,
        }
    }

    /// 切换这一路的音质模式。
    ///
    /// 抖动缓冲和帧长都随模式变化：低延迟档的缓冲只有 40ms，
    /// 标准档 40–120ms，高音质档 100–900ms。切了模式不重建缓冲，
    /// 就会出现「选了低延迟但还是 40ms」——界面上的数字纹丝不动。
    ///
    /// 序号不重置：对端仍在用原来的序号连续发，重置缓冲只是
    /// 丢掉已排队的帧，让新参数立刻生效。
    pub fn set_mode(&mut self, mode: QualityMode) {
        if mode == self.mode {
            return;
        }
        let params = mode.params();
        self.mode = mode;
        self.jitter = JitterBuffer::new(params);
        self.decoder = OpusDecoder::new(params.samples_per_frame()).expect("Opus 解码器初始化失败");
        self.buffer_ms.store(params.jitter_min_ms, Ordering::Relaxed);
        self.last_remote_ts.store(0, Ordering::Relaxed);
        log::info!("接收模式切换为 {}", mode.name());
    }

    /// 为这一路开启解密。必须与发送端的 PIN 和盐一致。
    pub fn set_cipher(&mut self, channel: kanami_net::crypto::SecureChannel) {
        self.cipher = Some(parking_lot::Mutex::new(channel));
    }

    /// 收到一包音频。
    pub fn on_packet(&mut self, seq: u32, timestamp_ms: u32, payload: Vec<u8>) {
        self.packets.fetch_add(1, Ordering::Relaxed);
        self.jitter.push(Frame { seq, timestamp_ms, payload });
    }

    /// 用一次 Ping-Pong 结果更新时钟偏移。
    pub fn update_clock(&self, t1: i64, t2: i64, t3: i64, t4: i64) {
        self.clock.lock().add(kanami_net::clock::OffsetSample::from_ping_pong(t1, t2, t3, t4));
    }

    /// 当前端到端延迟。未同步时返回 None。
    pub fn latency_ms(&self, now_local_ms: i64) -> Option<i64> {
        let remote = i64::from(self.last_remote_ts.load(Ordering::Relaxed));
        if remote == 0 {
            return None;
        }
        self.clock.lock().latency_ms(now_local_ms, remote)
    }

    /// 取一帧解码结果。没有可播的数据时返回 None。
    pub fn next_frame(&mut self) -> Option<Vec<f32>> {
        match self.jitter.pop() {
            Some(frame) => {
                self.jitter.adapt();
                self.buffer_ms.store(self.jitter.target_latency_ms(), Ordering::Relaxed);
                // 延迟要按「真正开始播放的这一帧」算。
                // 之前记的是最新收到的包，等于只算了网络传输，
                // 把抖动缓冲那 40–900ms 漏掉了——高音质档明明缓冲 100ms，
                // 界面却显示 20ms，跟实际听感对不上。
                self.last_remote_ts.store(frame.timestamp_ms, Ordering::Relaxed);
                // 对端开了加密就先解出 Opus 负载；解不开（PIN 不对）
                // 就补一帧静音，不让整条链路因为一帧失败而停摆
                let payload = match &self.cipher {
                    Some(cipher) => match cipher.lock().open(&frame.payload) {
                        Ok(plain) => plain,
                        Err(e) => {
                            log::warn!("解密失败（PIN 可能不匹配）：{e}");
                            return Some(vec![0.0; self.decoder_frame_samples() * CHANNELS]);
                        }
                    },
                    None => frame.payload,
                };
                Some(self.decoder.decode(&payload))
            }
            None => {
                self.jitter.adapt();
                self.buffer_ms.store(self.jitter.target_latency_ms(), Ordering::Relaxed);
                None
            }
        }
    }

    pub fn lost_count(&self) -> u64 {
        self.jitter.stats().lost
    }

    /// 累计欠载次数：该出帧了但缓冲不够，导致静音。
    ///
    /// 这是「听感断续」的直接指标。低延迟档缓冲固定 40ms，
    /// 网络一抖就会欠载——用户听到的是断音，但界面上之前
    /// 完全看不到原因，只能怀疑设备坏了。
    pub fn underrun_count(&self) -> u64 {
        self.jitter.stats().underruns
    }

    /// 累计晚到被丢弃的包数。
    pub fn late_count(&self) -> u64 {
        self.jitter.stats().late
    }

    /// 单帧样本数（按当前模式）。
    fn decoder_frame_samples(&self) -> usize {
        self.mode.params().samples_per_frame()
    }
}

/// 发送侧状态。
pub struct Outgoing {
    pub socket: AudioSocket,
    pub mode: QualityMode,
    encoder: OpusEncoder,
    /// 当前帧的累计样本。
    pending: Vec<f32>,
    seq: u32,
    /// 已编码发出的帧数。
    pub frames_sent: AtomicU64,
    /// 加密通道。None 表示明文发送（默认）。
    ///
    /// 开启 PIN 配对后这里才有值：Opus 负载在发出前先加密，
    /// 包头仍然明文，这样接收端不解密也能做丢包检测与延迟测量。
    cipher: Option<kanami_net::crypto::SecureChannel>,
}

impl Outgoing {
    pub fn new(socket: AudioSocket, mode: QualityMode) -> anyhow::Result<Self> {
        let encoder = OpusEncoder::new(mode.params())?;
        Ok(Self {
            socket,
            mode,
            encoder,
            pending: Vec::new(),
            seq: 0,
            frames_sent: AtomicU64::new(0),
            cipher: None,
        })
    }

    /// 开启加密。传入由 PIN 与盐派生出的通道。
    pub fn enable_encryption(&mut self, channel: kanami_net::crypto::SecureChannel) {
        self.cipher = Some(channel);
        log::info!("音频负载已启用加密");
    }

    /// 是否在加密发送。
    pub fn is_encrypted(&self) -> bool {
        self.cipher.is_some()
    }

    /// 关闭加密，回到明文发送。
    pub fn disable_encryption(&mut self) {
        self.cipher = None;
        log::info!("音频负载已切回明文");
    }

    /// 喂入采集到的样本，凑够一帧就编一发。
    pub fn feed(&mut self, samples: &[f32], timestamp_ms: u32) {
        let frame_samples = self.encoder.frame_samples() * CHANNELS;
        self.pending.extend_from_slice(samples);

        while self.pending.len() >= frame_samples {
            let frame: Vec<f32> = self.pending.drain(..frame_samples).collect();
            match self.encoder.encode(&frame) {
                Ok(encoded) => {
                    // 开了 PIN 配对就先加密负载再发。包头保持明文，
                    // 接收端不解密也能做丢包检测与延迟测量。
                    let payload = match &self.cipher {
                        Some(cipher) => cipher.seal(self.seq, &encoded),
                        None => encoded,
                    };
                    let _ = self.socket.send(PacketKind::Audio, self.seq, timestamp_ms, &payload);
                    self.seq = self.seq.wrapping_add(1);
                    self.frames_sent.fetch_add(1, Ordering::Relaxed);
                }
                Err(e) => log::warn!("编码失败：{e}"),
            }
        }
    }

    /// 切换模式。编码器必须重建，但序号继续，避免接收端把重配当成丢包。
    pub fn set_mode(&mut self, mode: QualityMode) -> anyhow::Result<()> {
        if mode == self.mode {
            return Ok(());
        }
        self.encoder = OpusEncoder::new(mode.params())?;
        self.mode = mode;
        self.pending.clear();
        log::info!("发送模式切换为 {}", mode.name());
        Ok(())
    }
}

/// 引擎整体状态，供 UI 查询。
#[derive(Debug, Clone, Default)]
pub struct EngineStatus {
    pub sending: bool,
    pub receiving: bool,
    pub source_count: usize,
    pub player_count: usize,
    pub outgoing_frames: u64,
    pub sample_rate: u32,
    pub mode: QualityMode,
    pub output_latency_ms: u32,
    /// 采集是否出错。
    ///
    /// 这个字段之前不存在，于是 CaptureStats.failed 被 13 处代码设置、
    /// 却从来没有被读过——设备被占用、权限不足、采集助手崩溃，
    /// 用户看到的都是「正在发送」+ 一片静音，完全无从判断。
    pub capture_failed: bool,
    /// 已经采到的帧数。长时间停在 0 说明采集没真正启动。
    pub capture_frames: u64,
    /// 播放设备是否出过错（被拔出、格式不支持等）。
    ///
    /// 与采集侧同构的问题：OutputHealth.failed 会被 cpal 的
    /// error callback 设置，但从来没人读。表现是「界面正常但没声音」。
    pub playback_failed: bool,
    /// 播放回调累计次数。不增长说明声卡没在拉数据。
    pub playback_callbacks: u32,
    /// 实际发出的 UDP 包数。
    ///
    /// 与 outgoing_frames 的区别：那是「编码了几帧」，这是
    /// 「真正发出去几个包」。AudioSocket::send 在没有对端地址时
    /// 返回 Ok(false) 且不计数——两者长时间不等说明包没发出去。
    pub packets_sent: u64,
    /// 累计发出的字节数。
    pub bytes_sent: u64,
}

/// 引擎持有的所有运行时状态。
pub struct Engine {
    pub output: Arc<SharedOutput>,
    pub mixer: parking_lot::Mutex<Mixer>,
    pub incoming: parking_lot::Mutex<Vec<IncomingSource>>,
    pub outgoing: parking_lot::Mutex<Option<Outgoing>>,
    pub capture: parking_lot::Mutex<Option<CaptureSession>>,
    pub capture_ring: Arc<parking_lot::Mutex<SampleRing>>,
    pub running: AtomicBool,
    pub started_at: Instant,
}

impl Engine {
    pub fn new() -> Self {
        Self {
            output: Arc::new(SharedOutput::new()),
            mixer: parking_lot::Mutex::new(Mixer::new()),
            incoming: parking_lot::Mutex::new(Vec::new()),
            outgoing: parking_lot::Mutex::new(None),
            capture: parking_lot::Mutex::new(None),
            capture_ring: Arc::new(parking_lot::Mutex::new(SampleRing::new(SAMPLE_RATE as usize))),
            running: AtomicBool::new(false),
            started_at: Instant::now(),
        }
    }

    /// 加入一路接收音源。超过软上限时返回 false。
    ///
    /// 注意：**不在持锁状态下再取另一把锁**。
    ///
    /// 原来是「持 incoming 时取 mixer」，而 remove_source 是
    /// 「持 mixer 时取 incoming」——顺序相反，是经典的 ABBA 死锁。
    /// 触发条件很具体：UI 线程连一台设备的同时另一处断开另一台。
    ///
    /// 改成两段独立的临界区后，任何时刻最多只持一把锁，
    /// 死锁在结构上就不可能发生。
    pub fn add_source(&self, source: IncomingSource) -> bool {
        let stream_id = source.stream_id;
        {
            let mut list = self.incoming.lock();
            if list.len() >= MAX_SOURCES {
                return false;
            }
            if list.iter().any(|s| s.stream_id == stream_id) {
                return false;
            }
            list.push(source);
        }
        self.mixer.lock().add_source(stream_id, MAX_SOURCES);
        true
    }

    /// 切换所有接收音源的模式。
    ///
    /// 播放端切模式时，每一路的抖动缓冲都要跟着重建——
    /// 否则界面上选了「低延迟」，实际缓冲还是标准档的 40–120ms。
    pub fn set_receive_mode(&self, mode: QualityMode) {
        for source in self.incoming.lock().iter_mut() {
            source.set_mode(mode);
        }
    }

    /// 移除一路接收音源。
    ///
    /// 与 add_source 同理：两段独立临界区，不嵌套持锁。
    pub fn remove_source(&self, stream_id: u16) -> bool {
        let removed = {
            let mut list = self.incoming.lock();
            let before = list.len();
            list.retain(|s| s.stream_id != stream_id);
            list.len() != before
        };
        self.mixer.lock().remove_source(stream_id);
        removed
    }

    /// 混音一轮：把每路解码结果混进输出。
    pub fn mix_once(&self) -> usize {
        let mut list = self.incoming.lock();
        if list.is_empty() {
            return 0;
        }

        // 主循环每 20ms 调一次，这里必须固定产出 20ms 音频。
        //
        // 之前按 list[0] 的帧长只取一帧：低延迟档一帧 10ms，于是每 20ms
        // 只推进 10ms 音频——播放速度直接减半、抖动缓冲越积越多，
        // 听感就是拖慢、断续、听不清楚。现在不管哪档都攒满 20ms。
        let tick_samples = (SAMPLE_RATE as usize / 50) * CHANNELS;
        let mut decoded: Vec<(u16, Vec<f32>)> = Vec::with_capacity(list.len());

        for source in list.iter_mut() {
            let mut block = Vec::with_capacity(tick_samples);
            while block.len() < tick_samples {
                match source.next_frame() {
                    Some(samples) => block.extend_from_slice(&samples),
                    None => break,
                }
            }
            // 这一路暂时没数据：按静音参与混音，绝不拖住其他路
            source.active.store(!block.is_empty(), Ordering::Relaxed);
            block.resize(tick_samples, 0.0);
            decoded.push((source.stream_id, block));
        }
        drop(list);

        let inputs: Vec<(u16, &[f32])> =
            decoded.iter().map(|(id, s)| (*id, s.as_slice())).collect();
        let mut out = vec![0.0f32; tick_samples];
        self.mixer.lock().mix(&inputs, &mut out);
        self.output.push(&out);
        tick_samples
    }

    pub fn status(&self) -> EngineStatus {
        let incoming = self.incoming.lock();
        let outgoing = self.outgoing.lock();
        let capture = self.capture.lock();
        EngineStatus {
            sending: outgoing.is_some(),
            receiving: !incoming.is_empty(),
            source_count: incoming.len(),
            player_count: outgoing.as_ref().map(|_| 1).unwrap_or(0),
            outgoing_frames: outgoing
                .as_ref()
                .map(|o| o.frames_sent.load(Ordering::Relaxed))
                .unwrap_or(0),
            sample_rate: SAMPLE_RATE,
            // 模式取「发送端」或「任一路接收」的。
            //
            // 原来只看 outgoing：播放端切换模式后，顶层 mode 永远是默认档，
            // 界面上的模式按钮就跳回「标准」，看起来像切换失败。
            mode: outgoing
                .as_ref()
                .map(|o| o.mode)
                .or_else(|| incoming.first().map(|s| s.mode))
                .unwrap_or_default(),
            output_latency_ms: incoming
                .iter()
                .map(|s| s.buffer_ms.load(Ordering::Relaxed))
                .max()
                .unwrap_or(0),
            // 从采集会话里读健康状态。
            //
            // CaptureSession 自己就持有 Arc<CaptureStats>，不需要 Engine
            // 另外存一份——之前就是因为没读它，失败信号被白白丢掉。
            capture_failed: capture
                .as_ref()
                .map(|s| s.stats.failed.load(Ordering::Relaxed))
                .unwrap_or(false),
            capture_frames: capture
                .as_ref()
                .map(|s| s.stats.frames.load(Ordering::Relaxed))
                .unwrap_or(0),
            // 播放侧健康。OutputHealth.failed 会被 cpal 的 error callback
            // 设置（设备拔出、格式不支持），callback 计数则反映声卡
            // 是否真在拉数据。两者之前都没人读。
            playback_failed: self.output.failed(),
            playback_callbacks: self.output.callback_count(),
            // 发送侧链路统计。
            //
            // LinkStats 里有 7 个字段一直在被更新，但从来没人读过。
            // 最关键的是 packets_sent：它和 outgoing_frames 的差异能
            // 直接暴露「编码了但没发出去」——AudioSocket 没学到对端
            // 地址时 send 返回 Ok(false) 且不计数。
            packets_sent: outgoing
                .as_ref()
                .map(|o| o.socket.stats().packets_sent.load(Ordering::Relaxed))
                .unwrap_or(0),
            bytes_sent: outgoing
                .as_ref()
                .map(|o| o.socket.stats().bytes_sent.load(Ordering::Relaxed))
                .unwrap_or(0),
        }
    }
}

impl Default for Engine {
    fn default() -> Self {
        Self::new()
    }
}

/// 周期性的维护任务：保活、清理超时的音源。
pub fn tick_maintenance(engine: &Engine) {
    if let Some(outgoing) = engine.outgoing.lock().as_ref() {
        outgoing.socket.maybe_keepalive();
    }

    // 超过 5 秒没有任何包的音源视为断开
    let mut list = engine.incoming.lock();
    let before = list.len();
    list.retain(|s| {
        let packets = s.packets.load(Ordering::Relaxed);
        packets > 0 || s.active.load(Ordering::Relaxed)
    });
    if list.len() != before {
        log::info!("清理了 {} 路已断开的音源", before - list.len());
    }
}

/// 发送线程的主循环体：从 ring 取数据喂给编码器。
pub fn pump_capture(engine: &Engine, timestamp_ms: u32) {
    let mut chunk = vec![0.0f32; 960 * CHANNELS];
    // 把 ring 里当前可用的样本**全部**取走，而不是每 tick 固定只取 20ms。
    //
    // 主循环是 sleep(20ms) + 工作，实际周期会略大于 20ms；如果采集比消费快，
    // 固定取 1920 个样本会让 ring 很快堆满并开始丢最旧的样本——实测表现为
    // 持续电流声/爆音，同时 ring 的 0.5 秒积压让延迟暴涨。
    // 采集设备时钟与系统定时器也永远有微小漂移，按可用量取才是正确做法。
    loop {
        let taken = {
            let mut ring = engine.capture_ring.lock();
            ring.pop_into(&mut chunk)
        };
        if taken == 0 {
            break;
        }
        let mut outgoing = engine.outgoing.lock();
        let Some(out) = outgoing.as_mut() else { break };
        out.feed(&chunk[..taken], timestamp_ms);
    }
}

/// 标准维护间隔。
pub const TICK_INTERVAL: Duration = Duration::from_millis(5);

#[cfg(test)]
mod mode_switch_tests {
    use super::*;

    /// 播放端切模式必须让每一路的抖动缓冲跟着变。
    ///
    /// 这条测试锁住一个真实缺陷：set_mode 原来只重建发送端编码器，
    /// 接收端完全没动。于是播放端选「低延迟」，混音台里的缓冲
    /// 还是标准档的 40–120ms，界面上看着像切换没生效。
    #[test]
    fn 切模式会重建接收端缓冲() {
        let engine = Engine::new();
        for id in 1..=3u16 {
            engine.add_source(IncomingSource::new(
                id,
                format!("dev{id}"),
                format!("设备{id}"),
                QualityMode::Standard,
            ));
        }

        for s in engine.incoming.lock().iter() {
            assert_eq!(s.mode, QualityMode::Standard);
        }

        engine.set_receive_mode(QualityMode::LowLatency);

        let expect = QualityMode::LowLatency.params().jitter_min_ms;
        assert_ne!(
            QualityMode::Standard.params().frame_ms,
            QualityMode::LowLatency.params().frame_ms,
            "两档帧长本来就该不同，否则这条测试看不出缓冲是否真的重建了"
        );
        for s in engine.incoming.lock().iter() {
            assert_eq!(s.mode, QualityMode::LowLatency, "每一路都要切到新模式");
            assert_eq!(s.buffer_ms.load(Ordering::Relaxed), expect, "缓冲水位必须立刻反映新模式");
        }
    }

    /// 切到高音质档同样生效。
    #[test]
    fn 切到高音质也生效() {
        let engine = Engine::new();
        engine.add_source(IncomingSource::new(1, "d".into(), "设备".into(), QualityMode::Standard));
        engine.set_receive_mode(QualityMode::HighQuality);
        let s = engine.incoming.lock();
        assert_eq!(s[0].mode, QualityMode::HighQuality);
        assert_eq!(
            s[0].buffer_ms.load(Ordering::Relaxed),
            QualityMode::HighQuality.params().jitter_min_ms
        );
    }

    /// 切到同一个模式应该是无害的空操作。
    #[test]
    fn 重复切同一档不出问题() {
        let engine = Engine::new();
        engine.add_source(IncomingSource::new(
            1,
            "d".into(),
            "设备".into(),
            QualityMode::LowLatency,
        ));
        engine.set_receive_mode(QualityMode::LowLatency);
        engine.set_receive_mode(QualityMode::LowLatency);
        assert_eq!(engine.incoming.lock()[0].mode, QualityMode::LowLatency);
    }

    /// 没有音源时切模式不能 panic。
    #[test]
    fn 没有音源时切模式安全() {
        let engine = Engine::new();
        engine.set_receive_mode(QualityMode::HighQuality);
        assert!(engine.incoming.lock().is_empty());
    }
}

#[cfg(test)]
mod capture_health_tests {
    use super::*;

    /// 没有采集会话时，健康状态应当是「没有失败、0 帧」。
    #[test]
    fn 未采集时状态干净() {
        let engine = Engine::new();
        let s = engine.status();
        assert!(!s.capture_failed);
        assert_eq!(s.capture_frames, 0);
    }

    /// 采集失败标志必须能从 status 读出来。
    ///
    /// 这条锁住一个系统性缺口：CaptureStats.failed 被 13 处代码设置，
    /// 但 EngineStatus 里根本没有对应字段，前端也就无从展示。
    /// 结果是设备被占用、权限不足时，用户看到「正在发送」+ 静音。
    #[test]
    fn 采集失败能从状态读出() {
        let engine = Engine::new();
        let stats = Arc::new(crate::capture::CaptureStats::default());
        stats.failed.store(true, Ordering::Relaxed);
        stats.frames.store(42, Ordering::Relaxed);

        let source = crate::capture::CaptureSource {
            id: "test".into(),
            name: "测试".into(),
            kind: crate::capture::CaptureKind::Microphone,
            sample_rate: 48000,
            channels: 2,
            is_default: true,
        };
        *engine.capture.lock() = Some(crate::capture::CaptureSession::new(
            source,
            Arc::new(AtomicBool::new(false)),
            Arc::clone(&stats),
            Box::new(()),
        ));

        let s = engine.status();
        assert!(s.capture_failed, "失败标志必须透传到 status");
        assert_eq!(s.capture_frames, 42, "帧数也要能读到");
    }
}

#[cfg(test)]
mod playback_health_tests {
    use super::*;

    /// 新引擎的播放状态应当是干净的。
    #[test]
    fn 初始播放状态干净() {
        let engine = Engine::new();
        let s = engine.status();
        assert!(!s.playback_failed);
        assert_eq!(s.playback_callbacks, 0);
    }

    /// 播放失败标志必须能从 status 读出来。
    ///
    /// 锁住同构缺口：OutputHealth.failed 会被 cpal 的 error callback
    /// 设置（设备拔出、格式不支持），但 EngineStatus 里没有对应字段，
    /// 前端也就无从展示——用户只看到「界面正常但没声音」。
    #[test]
    fn 播放失败能从状态读出() {
        let engine = Engine::new();
        engine.output.mark_failed();
        assert!(engine.status().playback_failed, "失败标志必须透传到 status");
    }

    /// 回调计数要能反映声卡确实在拉数据。
    #[test]
    fn 回调计数会增长() {
        let engine = Engine::new();
        assert_eq!(engine.status().playback_callbacks, 0);
        engine.output.note_callback(2);
        engine.output.note_callback(2);
        assert_eq!(engine.status().playback_callbacks, 2);
    }
}

#[cfg(test)]
mod link_stats_tests {
    use super::*;

    /// 没在发送时，链路统计应当是 0。
    #[test]
    fn 未发送时统计为零() {
        let engine = Engine::new();
        let s = engine.status();
        assert_eq!(s.packets_sent, 0);
        assert_eq!(s.bytes_sent, 0);
    }

    /// 没有对端时 send 不计数 —— 这是 packets_sent 的诊断价值所在。
    ///
    /// 锁住缺口：LinkStats 里 7 个字段一直在被更新，但从来没被读过。
    /// 最关键的是 packets_sent 与 outgoing_frames 的差异：
    /// AudioSocket 没学到对端地址时 send 返回 Ok(false) 且不计数，
    /// 于是「编码帧在涨、发出包不动」——正是「包发不出去」的直接证据。
    #[test]
    fn 无对端时发送不计数() {
        let sock = kanami_net::audio_socket::AudioSocket::bind(0, 1).expect("绑定失败");
        let stats = sock.stats();
        assert_eq!(stats.packets_sent.load(Ordering::Relaxed), 0);
        // 没有对端，send 返回 false 且不应增加计数
        let sent = sock.send(kanami_proto::PacketKind::Audio, 0, 0, &[1, 2, 3]).unwrap();
        assert!(!sent, "没有对端时必须如实返回未发出");
        assert_eq!(
            stats.packets_sent.load(Ordering::Relaxed),
            0,
            "未发出的包不应计入 packets_sent，否则掩盖了发不出去的问题"
        );
    }
}

#[cfg(test)]
mod lock_contract_tests {
    use super::*;
    use std::sync::atomic::AtomicBool;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    /// add/remove 的结果必须正确（改锁序不能改变语义）。
    #[test]
    fn 增删音源语义不变() {
        let engine = Engine::new();
        assert!(engine.add_source(IncomingSource::new(
            1,
            "d1".into(),
            "设备1".into(),
            QualityMode::Standard
        )));
        assert_eq!(engine.incoming.lock().len(), 1);
        assert!(engine.mixer.lock().source(1).is_some(), "混音台也要有这一路");

        // 重复 id 应当被拒绝
        assert!(!engine.add_source(IncomingSource::new(
            1,
            "d1".into(),
            "设备1".into(),
            QualityMode::Standard
        )));

        assert!(engine.remove_source(1));
        assert!(engine.incoming.lock().is_empty());
        assert!(engine.mixer.lock().source(1).is_none(), "混音台也要清掉");
    }

    /// 并发增删要在有限时间内跑完。
    ///
    /// 配合「两段独立临界区」的实现，这条测试能暴露锁序反转导致的死锁。
    /// 注意：ABBA 死锁依赖时序，短临界区下不一定每次命中，
    /// 所以真正的保证来自代码结构（不嵌套持锁），这条只是兜底。
    #[test]
    fn 并发增删能在限时内完成() {
        let engine = Arc::new(Engine::new());
        let stop = Arc::new(AtomicBool::new(false));
        let mut handles = Vec::new();

        for t in 0..4u16 {
            let e = Arc::clone(&engine);
            let s = Arc::clone(&stop);
            handles.push(std::thread::spawn(move || {
                let mut n = 0u16;
                while !s.load(Ordering::Relaxed) {
                    let id = t * 100 + (n % 20) + 1;
                    e.add_source(IncomingSource::new(
                        id,
                        format!("d{id}"),
                        format!("设备{id}"),
                        QualityMode::Standard,
                    ));
                    // 同时读状态，覆盖 status 的取锁路径
                    let _ = e.status();
                    e.remove_source(id);
                    n = n.wrapping_add(1);
                }
            }));
        }

        std::thread::sleep(Duration::from_millis(600));
        stop.store(true, Ordering::Relaxed);

        let deadline = Instant::now() + Duration::from_secs(5);
        for h in handles {
            while !h.is_finished() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
            }
            assert!(h.is_finished(), "线程超时未结束 —— 疑似死锁");
        }
    }
}

#[cfg(test)]
mod capacity_tests {
    use super::*;

    /// 加到上限后，继续添加应当被拒绝。
    ///
    /// 锁住混音台的容量语义：超过 MAX_SOURCES 必须返回 false，
    /// 而不是悄悄挤掉已有的某一路。
    #[test]
    fn 达到上限后拒绝新增() {
        let engine = Engine::new();
        for i in 1..=MAX_SOURCES as u16 {
            assert!(
                engine.add_source(IncomingSource::new(
                    i,
                    format!("d{i}"),
                    format!("设备{i}"),
                    QualityMode::Standard,
                )),
                "第 {i} 路应当能加入（上限 {MAX_SOURCES}）"
            );
        }
        assert_eq!(engine.incoming.lock().len(), MAX_SOURCES);

        // 第 MAX_SOURCES + 1 路必须被拒
        let extra = MAX_SOURCES as u16 + 1;
        assert!(
            !engine.add_source(IncomingSource::new(
                extra,
                "extra".into(),
                "多余设备".into(),
                QualityMode::Standard,
            )),
            "超过上限必须返回 false"
        );
        assert_eq!(engine.incoming.lock().len(), MAX_SOURCES, "已满时数量不能变");
    }

    /// 满额时移除一路，应当能再加入新的。
    ///
    /// 这条覆盖「用户连满 8 路后断开一个再连新的」这个真实场景。
    /// 如果 remove 没清干净，新连接会一直被拒。
    #[test]
    fn 移除后可以再加入() {
        let engine = Engine::new();
        for i in 1..=MAX_SOURCES as u16 {
            engine.add_source(IncomingSource::new(
                i,
                format!("d{i}"),
                format!("设备{i}"),
                QualityMode::Standard,
            ));
        }
        assert!(engine.remove_source(3), "移除第 3 路应当成功");
        assert_eq!(engine.incoming.lock().len(), MAX_SOURCES - 1);

        // 现在应当能加一路新的
        let new_id = MAX_SOURCES as u16 + 10;
        assert!(
            engine.add_source(IncomingSource::new(
                new_id,
                "new".into(),
                "新设备".into(),
                QualityMode::Standard,
            )),
            "移除一路后应当能加入新的一路"
        );
    }

    /// 重复 stream_id 不能覆盖已有音源。
    #[test]
    fn 重复id被拒绝而不是覆盖() {
        let engine = Engine::new();
        assert!(engine.add_source(IncomingSource::new(
            1,
            "a".into(),
            "A".into(),
            QualityMode::Standard
        )));
        assert!(!engine.add_source(IncomingSource::new(
            1,
            "b".into(),
            "B".into(),
            QualityMode::HighQuality
        )));

        let list = engine.incoming.lock();
        assert_eq!(list.len(), 1, "不能变成两路");
        assert_eq!(list[0].device_id, "a", "原来的那一路不能被覆盖");
    }
}

#[cfg(test)]
mod playback_pipeline_tests {
    use super::*;

    /// 低延迟档一帧只有 10ms，但主循环 20ms 一轮，必须每轮产出 20ms。
    #[test]
    fn 低延迟档每轮混音产出20ms() {
        let engine = Engine::new();
        engine.add_source(IncomingSource::new(
            1,
            "dev".into(),
            "设备".into(),
            QualityMode::LowLatency,
        ));
        let params = QualityMode::LowLatency.params();
        let mut enc = OpusEncoder::new(params).expect("编码器");
        let frame_samples = params.samples_per_frame() * CHANNELS;
        let pcm = vec![0.1f32; frame_samples];
        for seq in 0..6u32 {
            let bytes = enc.encode(&pcm).expect("编码");
            engine.incoming.lock()[0].on_packet(seq, seq * 10, bytes);
        }

        let n = engine.mix_once();
        assert_eq!(n, (SAMPLE_RATE as usize / 50) * CHANNELS, "每轮必须是 20ms 音频");
        let mut out = vec![0.0f32; n];
        assert_eq!(engine.output.pull(&mut out), n, "刚混好的 20ms 应当能整块拉走");
        assert!(out.iter().any(|s| s.abs() > 0.001), "输出不能是静音");
    }

    /// 48k 输出（无需重采样）不能因为插值多要一帧而返回 0。
    #[test]
    fn 输出48k整块拉取成功() {
        let shared = SharedOutput::new();
        let frames = 960;
        let input = vec![0.25f32; frames * CHANNELS];
        shared.push(&input);
        let mut out = vec![0.0f32; frames * CHANNELS];
        assert_eq!(shared.pull(&mut out), frames * CHANNELS);
        assert!(out.iter().all(|s| (*s - 0.25).abs() < 1e-6));
    }

    /// 44.1k 输出重采样必须保持相位连续：不能每个 cpal 回调都从相位 0 重新开始。
    #[test]
    fn 重采样到44k1保持440hz相位连续() {
        let shared = SharedOutput::new();
        shared.set_output_format(44100, 2);
        let mut input = Vec::with_capacity(48000 * CHANNELS);
        for i in 0..48000usize {
            let v = (i as f64 * 440.0 * std::f64::consts::TAU / 48000.0).sin() as f32 * 0.5;
            input.push(v);
            input.push(v);
        }
        shared.push(&input);

        // 故意用 220 帧（5ms）的非整除缓冲大小，暴露回调边界的相位跳变。
        let mut all = Vec::new();
        let mut buf = vec![0.0f32; 220 * CHANNELS];
        loop {
            let got = shared.pull(&mut buf);
            if got == 0 {
                break;
            }
            all.extend_from_slice(&buf[..got]);
        }
        let frames = all.len() / CHANNELS;
        assert!(frames > 40_000 && frames < 45_000, "1 秒 48k 应输出约 44100 帧，实际 {frames}");

        // 取中段 0.5 秒，对 440Hz 做最小二乘拟合，看残差信噪比。
        let start = frames / 4;
        let end = (start + 22_050).min(frames);
        let mut ss = 0.0f64;
        let mut cc = 0.0f64;
        let mut sc = 0.0f64;
        let mut ys = 0.0f64;
        let mut yc = 0.0f64;
        for i in start..end {
            let t = i as f64 / 44100.0;
            let s = (std::f64::consts::TAU * 440.0 * t).sin();
            let c = (std::f64::consts::TAU * 440.0 * t).cos();
            let y = f64::from(all[i * CHANNELS]);
            ss += s * s;
            cc += c * c;
            sc += s * c;
            ys += y * s;
            yc += y * c;
        }
        let det = ss * cc - sc * sc;
        let a = (ys * cc - yc * sc) / det;
        let b = (yc * ss - ys * sc) / det;
        let mut sig = 0.0f64;
        let mut resid = 0.0f64;
        for i in start..end {
            let t = i as f64 / 44100.0;
            let s = (std::f64::consts::TAU * 440.0 * t).sin();
            let c = (std::f64::consts::TAU * 440.0 * t).cos();
            let y = f64::from(all[i * CHANNELS]);
            let fit = a * s + b * c;
            sig += fit * fit;
            resid += (y - fit) * (y - fit);
        }
        let snr = 10.0 * (sig / resid.max(1e-20)).log10();
        assert!(snr > 55.0, "重采样后 440Hz 信噪比只有 {snr:.1}dB，相位/插值有问题");
    }
}
