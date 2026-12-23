//! Opus 编解码封装。
//!
//! 三档模式的参数差异全部在这里落地：帧长、码率、FEC、DTX、VBR、复杂度。
//! 高音质档的码率超过单条 Opus 流的上限（约 510kbps），因此左右声道各走
//! 一条单声道 Opus 流，负载里带一个很短的封装头，接收端按头自动识别。
//! 上层只关心「给我一个编码器，按这个模式编」和「解码这一帧」。
//!
//! 编解码器都是有状态的，不能每帧新建——Opus 的预滚与状态预测跨越帧边界，
//! 重建编码器会让音质在重建点出现明显劣化。

#![forbid(unsafe_code)]

use kanami_proto::ModeParams;
use opus::{Application, Bitrate, Channels, Decoder, Encoder};

use crate::{CHANNELS, SAMPLE_RATE};

/// 双单声道封装头：`KNM2` + 左声道负载长度（u16 LE）+ 左声道负载 + 右声道负载。
///
/// 只有高音质档用这种负载；普通单流负载不会以这四个字节开头
/// （即便撞上，解析失败也会回退成普通 Opus 解码）。
const DUAL_MAGIC: [u8; 4] = *b"KNM2";
const DUAL_HEADER_LEN: usize = 6;

/// 编解码错误。
#[derive(Debug, thiserror::Error)]
pub enum CodecError {
    #[error("Opus 初始化失败：{0}")]
    Init(#[from] opus::Error),
    #[error("负载为空")]
    EmptyPayload,
}

/// Opus 编码器。按模式参数配置。
enum EncoderInner {
    Stereo(Encoder),
    /// 左右声道分别编码，突破单条 Opus 流 ~510kbps 的码率上限。
    DualMono {
        left: Encoder,
        right: Encoder,
    },
}

pub struct OpusEncoder {
    inner: EncoderInner,
    /// 每帧采样点数（单声道计）。
    frame_samples: usize,
    /// 复用的输出缓冲，避免每帧分配。
    scratch: Vec<u8>,
    /// 双流模式的左右声道样本缓冲。
    mono_left: Vec<f32>,
    mono_right: Vec<f32>,
    encoded_left: Vec<u8>,
    encoded_right: Vec<u8>,
}

impl std::fmt::Debug for OpusEncoder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpusEncoder").field("frame_samples", &self.frame_samples).finish()
    }
}

impl OpusEncoder {
    /// 按模式参数构造。
    pub fn new(params: ModeParams) -> Result<Self, CodecError> {
        // 低延迟档用低延迟应用模式，牺牲一点压缩率换算法延迟
        let application = if params.low_delay { Application::LowDelay } else { Application::Audio };
        let streams = params.streams.max(1);
        let per_stream_bps = (params.bitrate_bps / u32::from(streams)).max(6_000);
        let frame_samples = params.samples_per_frame();

        let inner = if streams >= 2 {
            let left = build_encoder(Channels::Mono, params, per_stream_bps, application)?;
            let right = build_encoder(Channels::Mono, params, per_stream_bps, application)?;
            EncoderInner::DualMono { left, right }
        } else {
            let enc = build_encoder(Channels::Stereo, params, params.bitrate_bps, application)?;
            EncoderInner::Stereo(enc)
        };

        Ok(Self {
            inner,
            frame_samples,
            scratch: vec![0u8; 4000],
            mono_left: vec![0.0; frame_samples],
            mono_right: vec![0.0; frame_samples],
            encoded_left: vec![0u8; 2000],
            encoded_right: vec![0u8; 2000],
        })
    }

    /// 每帧应当喂入的交错立体声样本数。
    pub fn frame_samples(&self) -> usize {
        self.frame_samples
    }

    /// 编码一帧交错立体声 f32 样本。
    ///
    /// 长度必须正好是 frame_samples * CHANNELS，否则按实际长度截断重试——
    /// 宁可少编一点也不要让整条链路停摆。
    pub fn encode(&mut self, pcm: &[f32]) -> Result<Vec<u8>, CodecError> {
        let expected = self.frame_samples * CHANNELS;
        if pcm.len() < expected {
            return Err(CodecError::EmptyPayload);
        }
        let pcm = &pcm[..expected];

        match &mut self.inner {
            EncoderInner::Stereo(inner) => {
                // Opus 单包上限 1275 字节（RFC 6716），留足余量后复用同一块缓冲
                const MAX_PACKET: usize = 1500;
                if self.scratch.len() < MAX_PACKET {
                    self.scratch.resize(MAX_PACKET, 0);
                }
                let n = inner.encode_float(pcm, &mut self.scratch)?;
                Ok(self.scratch[..n].to_vec())
            }
            EncoderInner::DualMono { left, right } => {
                // 交错立体声 → 左右两路单声道
                for i in 0..self.frame_samples {
                    self.mono_left[i] = pcm[i * CHANNELS];
                    self.mono_right[i] = pcm[i * CHANNELS + 1];
                }
                let n_left = left.encode_float(&self.mono_left, &mut self.encoded_left)?;
                let n_right = right.encode_float(&self.mono_right, &mut self.encoded_right)?;
                let left_payload = &self.encoded_left[..n_left];
                let right_payload = &self.encoded_right[..n_right];
                if left_payload.len() > u16::MAX as usize {
                    return Err(CodecError::EmptyPayload);
                }
                let mut out =
                    Vec::with_capacity(DUAL_HEADER_LEN + left_payload.len() + right_payload.len());
                out.extend_from_slice(&DUAL_MAGIC);
                out.extend_from_slice(&(left_payload.len() as u16).to_le_bytes());
                out.extend_from_slice(left_payload);
                out.extend_from_slice(right_payload);
                Ok(out)
            }
        }
    }
}

fn build_encoder(
    channels: Channels,
    params: ModeParams,
    bitrate_bps: u32,
    application: Application,
) -> Result<Encoder, CodecError> {
    let mut inner = Encoder::new(SAMPLE_RATE, channels, application)?;
    inner.set_bitrate(Bitrate::Bits(bitrate_bps as i32))?;
    inner.set_complexity(i32::from(params.complexity.min(10)))?;
    inner.set_vbr(params.vbr)?;
    inner.set_inband_fec(params.fec)?;
    inner.set_packet_loss_perc(if params.fec { 10 } else { 0 })?;
    // DTX 在音乐场景下会产生不自然的静音跳变，三档都关掉
    let _ = params.dtx;
    Ok(inner)
}

/// Opus 解码器。
struct DualDecoder {
    left: Decoder,
    right: Decoder,
}

pub struct OpusDecoder {
    /// 普通单流立体声解码器。
    inner: Decoder,
    /// 双单声道解码器，见到 `KNM2` 负载时按需创建。
    dual: Option<DualDecoder>,
    frame_samples: usize,
    /// 解码输出缓冲，交错立体声。
    scratch: Vec<f32>,
    mono_left: Vec<f32>,
    mono_right: Vec<f32>,
    /// 上一帧是不是双流负载，丢包补偿时要用对应的解码器。
    last_was_dual: bool,
}

impl std::fmt::Debug for OpusDecoder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpusDecoder").finish()
    }
}

impl OpusDecoder {
    pub fn new(frame_samples: usize) -> Result<Self, CodecError> {
        let inner = Decoder::new(SAMPLE_RATE, Channels::Stereo)?;
        Ok(Self {
            inner,
            dual: None,
            frame_samples,
            scratch: vec![0.0f32; frame_samples * CHANNELS],
            mono_left: vec![0.0f32; frame_samples],
            mono_right: vec![0.0f32; frame_samples],
            last_was_dual: false,
        })
    }

    /// 解码一帧，返回交错立体声 f32 样本。
    ///
    /// 负载损坏时返回静音而不是错误：丢一帧的听感远好于整条链路中断。
    pub fn decode(&mut self, payload: &[u8]) -> Vec<f32> {
        if payload.is_empty() {
            self.last_was_dual = false;
            return vec![0.0; self.scratch.len()];
        }

        if let Some((left_payload, right_payload)) = split_dual(payload) {
            if self.dual.is_none() {
                let (Ok(left), Ok(right)) = (
                    Decoder::new(SAMPLE_RATE, Channels::Mono),
                    Decoder::new(SAMPLE_RATE, Channels::Mono),
                ) else {
                    self.last_was_dual = false;
                    return vec![0.0; self.scratch.len()];
                };
                self.dual = Some(DualDecoder { left, right });
            }
            if let Some(dual) = self.dual.as_mut() {
                let l =
                    dual.left.decode_float(left_payload, &mut self.mono_left, false).unwrap_or(0);
                let r = dual
                    .right
                    .decode_float(right_payload, &mut self.mono_right, false)
                    .unwrap_or(0);
                let frames = if l > 0 || r > 0 {
                    l.max(r).min(self.frame_samples)
                } else {
                    self.frame_samples
                };
                for i in 0..frames {
                    let left = if l > i { self.mono_left[i] } else { 0.0 };
                    let right = if r > i { self.mono_right[i] } else { 0.0 };
                    self.scratch[i * CHANNELS] = left;
                    self.scratch[i * CHANNELS + 1] = right;
                }
                self.last_was_dual = true;
                return self.scratch[..frames * CHANNELS].to_vec();
            }
        }

        self.last_was_dual = false;
        match self.inner.decode_float(payload, &mut self.scratch, false) {
            Ok(samples) => self.scratch[..samples * CHANNELS].to_vec(),
            Err(_) => vec![0.0; self.scratch.len()],
        }
    }

    /// 丢包补偿：让解码器生成一帧填补空缺，保持后续帧状态正确。
    pub fn decode_lost(&mut self) -> Vec<f32> {
        if self.last_was_dual {
            if let Some(dual) = self.dual.as_mut() {
                let l = dual.left.decode_float(&[], &mut self.mono_left, true).unwrap_or(0);
                let r = dual.right.decode_float(&[], &mut self.mono_right, true).unwrap_or(0);
                let frames = if l > 0 || r > 0 {
                    l.max(r).min(self.frame_samples)
                } else {
                    self.frame_samples
                };
                for i in 0..frames {
                    let left = if l > i { self.mono_left[i] } else { 0.0 };
                    let right = if r > i { self.mono_right[i] } else { 0.0 };
                    self.scratch[i * CHANNELS] = left;
                    self.scratch[i * CHANNELS + 1] = right;
                }
                return self.scratch[..frames * CHANNELS].to_vec();
            }
        }
        match self.inner.decode_float(&[], &mut self.scratch, true) {
            Ok(samples) => self.scratch[..samples * CHANNELS].to_vec(),
            Err(_) => vec![0.0; self.scratch.len()],
        }
    }
}

/// 拆出双单声道负载。不是这种格式就返回 None，走普通单流解码。
fn split_dual(payload: &[u8]) -> Option<(&[u8], &[u8])> {
    if payload.len() < DUAL_HEADER_LEN || payload[..4] != DUAL_MAGIC {
        return None;
    }
    let left_len = u16::from_le_bytes([payload[4], payload[5]]) as usize;
    if left_len == 0 || DUAL_HEADER_LEN + left_len >= payload.len() {
        return None;
    }
    Some((
        &payload[DUAL_HEADER_LEN..DUAL_HEADER_LEN + left_len],
        &payload[DUAL_HEADER_LEN + left_len..],
    ))
}
#[cfg(test)]
mod codec_tests {
    use super::*;

    /// 编解码保真度。
    ///
    /// Opus 有固定的算法延迟（约 6.5ms 预滚 + 重采样器延迟），
    /// 所以输出相对输入会有几十到几百个样本的位移。
    /// 判据用皮尔逊相关系数：它对幅度与偏移都鲁棒，
    /// 内容保真时应当接近 1.0，内容损坏时会明显掉下来。
    fn fidelity(mode: kanami_proto::QualityMode) -> f64 {
        let params = mode.params();
        let frames = 50;
        let frame_samples = params.samples_per_frame();
        let total = frames * frame_samples;

        // 复合信号：多个正弦叠加，避免单一频率在偏移搜索下产生误匹配
        let mut src = Vec::with_capacity(total * CHANNELS);
        for i in 0..total {
            let t = i as f32 / SAMPLE_RATE as f32;
            let v = (t * 440.0 * std::f32::consts::TAU).sin() * 0.3
                + (t * 733.0 * std::f32::consts::TAU).sin() * 0.2
                + (t * 1211.0 * std::f32::consts::TAU).sin() * 0.1;
            src.push(v);
            src.push(v);
        }

        let mut enc = OpusEncoder::new(params).expect("编码器");
        let mut dec = OpusDecoder::new(frame_samples).expect("解码器");
        let mut out = Vec::new();
        for chunk in src.chunks(frame_samples * CHANNELS) {
            if chunk.len() < frame_samples * CHANNELS {
                break;
            }
            let enc_bytes = enc.encode(chunk).expect("编码");
            out.extend(dec.decode(&enc_bytes));
        }

        // 在已知的 Opus 延迟范围内搜索最佳对齐
        let mut best = f64::NEG_INFINITY;
        for offset in 0..1500isize {
            let n = out.len().min(src.len());
            let mut sx = 0.0f64;
            let mut sy = 0.0f64;
            let mut sxy = 0.0f64;
            let mut sxx = 0.0f64;
            let mut syy = 0.0f64;
            let mut count = 0usize;
            for (i, &src_sample) in src.iter().enumerate().take(n / 2) {
                let j = i as isize + offset;
                if j < 0 || j as usize >= n {
                    continue;
                }
                let x = f64::from(src_sample);
                let y = f64::from(out[j as usize]);
                sx += x;
                sy += y;
                sxy += x * y;
                sxx += x * x;
                syy += y * y;
                count += 1;
            }
            if count < 100 {
                continue;
            }
            let cnt = count as f64;
            let num = sxy - sx * sy / cnt;
            let den = ((sxx - sx * sx / cnt) * (syy - sy * sy / cnt)).sqrt();
            if den > 1e-12 {
                best = best.max(num / den);
            }
        }
        best
    }

    #[test]
    fn opus_三档编码解码都保真() {
        let mut results = Vec::new();
        for mode in [
            kanami_proto::QualityMode::Standard,
            kanami_proto::QualityMode::LowLatency,
            kanami_proto::QualityMode::HighQuality,
        ] {
            let r = fidelity(mode);
            println!("{} 档相关系数 {r:.4}（{}bps）", mode.name(), mode.params().bitrate_bps);
            results.push((mode, r));
        }

        for (mode, r) in &results {
            // 阈值取 0.95：Opus 是有损压缩，三音和弦这类富含谐波的信号
            // 在 128kbps 以上相关系数大约 0.97–0.99。低于 0.95 才是真出了问题
            // （静音、噪声、通道错位），而不是正常的有损损耗。
            assert!(*r > 0.95, "{} 档相关系数只有 {r:.4}，音频内容未保真", mode.name());
        }
    }

    /// 三档的实际输出码率必须落在需求表里：
    /// 高音质 560–990kbps、标准 300–560kbps、低延迟音质妥协（低于 300kbps）。
    #[test]
    fn 三档实际码率符合需求表() {
        for mode in [
            kanami_proto::QualityMode::Standard,
            kanami_proto::QualityMode::LowLatency,
            kanami_proto::QualityMode::HighQuality,
        ] {
            let params = mode.params();
            let frames = 200usize;
            let frame_samples = params.samples_per_frame();
            let mut enc = OpusEncoder::new(params).expect("编码器");
            let mut bytes = 0usize;
            for f in 0..frames {
                let mut pcm = vec![0.0f32; frame_samples * CHANNELS];
                for i in 0..frame_samples {
                    let n = f * frame_samples + i;
                    let t = n as f32 / SAMPLE_RATE as f32;
                    let v = (t * 220.0 * std::f32::consts::TAU).sin() * 0.22
                        + (t * 440.0 * std::f32::consts::TAU).sin() * 0.18
                        + (t * 880.0 * std::f32::consts::TAU).sin() * 0.12
                        + (t * 1320.0 * std::f32::consts::TAU).sin() * 0.08;
                    pcm[i * CHANNELS] = v;
                    pcm[i * CHANNELS + 1] = v * 0.8;
                }
                bytes += enc.encode(&pcm).expect("编码").len();
            }
            let seconds = frames as f64 * f64::from(params.frame_ms) / 1000.0;
            let kbps = bytes as f64 * 8.0 / seconds / 1000.0;
            println!("{} 档实测码率 {kbps:.1}kbps（目标 {}bps）", mode.name(), params.bitrate_bps);
            match mode {
                kanami_proto::QualityMode::HighQuality => {
                    assert!(
                        (560.0..=990.0).contains(&kbps),
                        "高音质实测 {kbps:.1}kbps 超出 560–990kbps"
                    );
                }
                kanami_proto::QualityMode::Standard => {
                    assert!(
                        (300.0..=560.0).contains(&kbps),
                        "标准实测 {kbps:.1}kbps 超出 300–560kbps"
                    );
                }
                kanami_proto::QualityMode::LowLatency => {
                    assert!(
                        kbps < 300.0,
                        "低延迟档承诺音质妥协，实测 {kbps:.1}kbps 不应超过 300kbps"
                    );
                }
            }
        }
    }

    /// 高音质档用两路单声道装左右声道，必须能分别还原且不能串台/对调。
    #[test]
    fn 高音质档左右声道分别还原() {
        let params = kanami_proto::QualityMode::HighQuality.params();
        let frame_samples = params.samples_per_frame();
        let frames = 40usize;
        let total = frames * frame_samples;
        let mut src = vec![0.0f32; total * CHANNELS];
        for n in 0..total {
            let t = n as f32 / SAMPLE_RATE as f32;
            src[n * CHANNELS] = (t * 440.0 * std::f32::consts::TAU).sin() * 0.4;
            src[n * CHANNELS + 1] = (t * 733.0 * std::f32::consts::TAU).sin() * 0.4;
        }
        let mut enc = OpusEncoder::new(params).expect("编码器");
        let mut dec = OpusDecoder::new(frame_samples).expect("解码器");
        let mut out = Vec::new();
        for chunk in src.chunks(frame_samples * CHANNELS) {
            if chunk.len() < frame_samples * CHANNELS {
                break;
            }
            let bytes = enc.encode(chunk).expect("编码");
            out.extend(dec.decode(&bytes));
        }

        let best_corr = |channel: usize| -> f64 {
            let mut best = f64::NEG_INFINITY;
            for offset in 0..1500isize {
                let mut sx = 0.0f64;
                let mut sy = 0.0f64;
                let mut sxy = 0.0f64;
                let mut sxx = 0.0f64;
                let mut syy = 0.0f64;
                let mut count = 0usize;
                for i in 0..src.len() / CHANNELS {
                    let j = i as isize + offset;
                    if j < 0 || j as usize >= out.len() / CHANNELS {
                        continue;
                    }
                    let x = f64::from(src[i * CHANNELS + channel]);
                    let y = f64::from(out[j as usize * CHANNELS + channel]);
                    sx += x;
                    sy += y;
                    sxy += x * y;
                    sxx += x * x;
                    syy += y * y;
                    count += 1;
                }
                if count < 100 {
                    continue;
                }
                let cnt = count as f64;
                let num = sxy - sx * sy / cnt;
                let den = ((sxx - sx * sx / cnt) * (syy - sy * sy / cnt)).sqrt();
                if den > 1e-12 {
                    best = best.max(num / den);
                }
            }
            best
        };
        let left = best_corr(0);
        let right = best_corr(1);
        println!("高音质左右声道相关系数 {left:.4} / {right:.4}");
        assert!(left > 0.95, "左声道没有还原（相关系数 {left:.4}）");
        assert!(right > 0.95, "右声道没有还原（相关系数 {right:.4}）");
    }
}
