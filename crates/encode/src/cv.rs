//! The craft-video encoders as engine factories: `cv.h264`, `cv.hevc`, `cv.av1` and `cv.vp9`.
//!
//! Each factory maps a request to the encoder's own `EncoderConfig`, starting from that config's
//! defaults, and each engine makes the same calls an app makes today, so the bytes are the same as a
//! direct call with that config. Packets come out in MP4 sample form (length-prefixed NAL units for
//! H.264 and HEVC).

use std::collections::VecDeque;
use std::sync::Arc;

use craft_media::{CodecId, CodecParams};

use crate::caps::{Caps, Determinism, EngineId, PixelFormat};
use crate::engine::{EncodeError, Engine, EngineFactory, EngineParams, FrameHints, InputFrame, Packet};
use crate::rate::{RateKind, RateMode};
use crate::registry::{EncodeRequest, Intent, Registry, Resolved};

pub(crate) fn register(registry: &mut Registry) {
    #[cfg(feature = "h264")]
    registry.register(Arc::new(Cv::new(
        "cv.h264",
        CodecId::H264,
        &[8, 10],
        &[RateKind::Crf, RateKind::Qp, RateKind::Cbr, RateKind::Vbr, RateKind::Intra],
        false,
        3,
    )));
    #[cfg(feature = "hevc")]
    registry.register(Arc::new(Cv::new("cv.hevc", CodecId::Hevc, &[8, 10], &[RateKind::Qp, RateKind::Abr, RateKind::Intra], false, 0)));
    #[cfg(feature = "av1")]
    registry.register(Arc::new(Cv::new("cv.av1", CodecId::Av1, &[8, 10], &[RateKind::Cq, RateKind::Abr, RateKind::Intra], true, 0)));
    #[cfg(feature = "vp9")]
    registry.register(Arc::new(Cv::new("cv.vp9", CodecId::Vp9, &[8], &[RateKind::Cq, RateKind::Abr, RateKind::Intra], true, 0)));
    let _ = registry;
}

/// One craft-video encoder's factory.
struct Cv {
    caps: Caps,
}

impl Cv {
    fn new(id: &str, codec: CodecId, bit_depths: &[u8], rates: &[RateKind], force_key: bool, latency: u32) -> Cv {
        let inputs = if bit_depths.iter().any(|&d| d > 8) { vec![PixelFormat::I420, PixelFormat::I420P16] } else { vec![PixelFormat::I420] };
        Cv {
            caps: Caps {
                engine: EngineId::new(id),
                codec,
                bit_depths: bit_depths.to_vec(),
                inputs,
                rates: rates.to_vec(),
                force_key,
                determinism: Determinism::Bytes,
                // Not yet: a fresh session per chunk writes its own identification SEI and turns the
                // chunk's first picture into a keyframe, so split output differs from one run.
                chunk_invariant: false,
                latency,
                hardware: false,
                // The encoder checks the size (and its level limits) when it opens.
                max_size: [u32::MAX, u32::MAX],
                version: env!("CARGO_PKG_VERSION").into(),
            },
        }
    }

    fn engine_error(&self, e: impl std::fmt::Display) -> EncodeError {
        EncodeError::Engine { engine: self.caps.engine.clone(), message: e.to_string() }
    }
}

fn unsupported(rate: &RateMode) -> String {
    format!("rate mode {:?} is not supported", rate.kind())
}

impl EngineFactory for Cv {
    fn caps(&self) -> &Caps {
        &self.caps
    }

    fn params(&self, request: &EncodeRequest) -> Result<EngineParams, String> {
        match self.caps.codec {
            #[cfg(feature = "h264")]
            CodecId::H264 => h264_params(request).map(|cfg| EngineParams::H264(cfg, craft_video::h264::MotionSearchStarts::Extended)),
            #[cfg(feature = "hevc")]
            CodecId::Hevc => hevc_params(request).map(EngineParams::Hevc),
            #[cfg(feature = "av1")]
            CodecId::Av1 => av1_params(request).map(EngineParams::Av1),
            #[cfg(feature = "vp9")]
            CodecId::Vp9 => vp9_params(request).map(EngineParams::Vp9),
            other => Err(format!("{other:?} has no craft-video engine")),
        }
    }

    fn open(&self, resolved: &Resolved) -> Result<Box<dyn Engine>, EncodeError> {
        let kind = match &resolved.params {
            #[cfg(feature = "h264")]
            EngineParams::H264(cfg, starts) => {
                Kind::H264(craft_video::h264::Encoder::new_with_motion_search_starts(cfg.clone(), *starts).map_err(|e| self.engine_error(e))?)
            }
            #[cfg(feature = "hevc")]
            EngineParams::Hevc(cfg) => Kind::Hevc(craft_video::hevc::Encoder::new(cfg.clone()).map_err(|e| self.engine_error(e))?),
            #[cfg(feature = "av1")]
            EngineParams::Av1(cfg) => Kind::Av1(craft_video::av1::Encoder::new(cfg.clone()).map_err(|e| self.engine_error(e))?),
            #[cfg(feature = "vp9")]
            EngineParams::Vp9(cfg) => Kind::Vp9(craft_video::vp9::Vp9Encoder::new(cfg.clone())),
            other => return Err(self.engine_error(format!("cannot open with {other:?}"))),
        };
        Ok(Box::new(CvEngine {
            id: self.caps.engine.clone(),
            kind,
            queue: VecDeque::new(),
            finished: false,
            first_pts: None,
            first_dts: None,
            #[cfg(any(feature = "hevc", feature = "av1"))]
            wide: Vec::new(),
        }))
    }
}

#[cfg(feature = "h264")]
fn h264_params(r: &EncodeRequest) -> Result<craft_video::h264::EncoderConfig, String> {
    use craft_video::h264::{ColorConfig, EncoderConfig, PacketFormat, Profile, RateControl};
    let mut cfg = EncoderConfig::new(r.size[0], r.size[1], r.fps.0, r.fps.1);
    cfg.format = PacketFormat::LengthPrefixed;
    cfg.aud = false;
    cfg.color = ColorConfig { primaries: r.colour.primaries, transfer: r.colour.transfer, matrix: r.colour.matrix, full_range: r.colour.full_range };
    cfg.threads = r.threads;
    if r.keyint > 0 {
        cfg.keyint = r.keyint;
    }
    if r.bit_depth > 8 {
        (cfg.profile, cfg.bit_depth) = (Profile::High10, r.bit_depth);
    }
    match r.rate {
        RateMode::Crf(q) => cfg.rate = RateControl::Crf(q),
        RateMode::Qp(q) => cfg.rate = RateControl::Qp(q),
        RateMode::Cbr { kbps } => cfg.rate = RateControl::Cbr { kbps },
        RateMode::Vbr { target_kbps, max_kbps } => cfg.rate = RateControl::Vbr { target_kbps, max_kbps },
        RateMode::Intra => cfg.intra_only = true,
        other => return Err(unsupported(&other)),
    }
    if r.intent == Intent::Pinned {
        // By default the slice count follows the core count; one slice per four macroblock rows
        // makes the stream the same on every machine.
        cfg.slices = r.size[1].div_ceil(16).div_ceil(4).max(1) as usize;
    }
    Ok(cfg)
}

#[cfg(feature = "hevc")]
fn hevc_params(r: &EncodeRequest) -> Result<craft_video::hevc::EncoderConfig, String> {
    use craft_video::hevc::{EncoderConfig, Profile, RateControl};
    let mut cfg = EncoderConfig::new(r.size[0], r.size[1], r.fps.0, r.fps.1);
    (cfg.colour_primaries, cfg.transfer_characteristics, cfg.matrix_coeffs, cfg.full_range) =
        (r.colour.primaries, r.colour.transfer, r.colour.matrix, r.colour.full_range);
    if r.keyint > 0 {
        cfg.keyint = r.keyint;
    }
    if r.bit_depth > 8 {
        cfg.profile = Profile::Main10;
    }
    match r.rate {
        RateMode::Qp(q) => cfg.rate = RateControl::ConstantQp(q),
        RateMode::Abr { kbps } => cfg.rate = RateControl::Bitrate { kbps },
        RateMode::Intra => cfg.keyint = 1,
        other => return Err(unsupported(&other)),
    }
    Ok(cfg)
}

#[cfg(feature = "av1")]
fn av1_params(r: &EncodeRequest) -> Result<craft_video::av1::EncoderConfig, String> {
    use craft_video::av1::{EncoderConfig, RateControl};
    let mut cfg = EncoderConfig::new(r.size[0], r.size[1], r.fps.0, r.fps.1);
    (cfg.color_primaries, cfg.transfer_characteristics, cfg.matrix_coefficients, cfg.full_range) =
        (r.colour.primaries, r.colour.transfer, r.colour.matrix, r.colour.full_range);
    cfg.bit_depth = r.bit_depth;
    if r.keyint > 0 {
        cfg.keyint = r.keyint;
    }
    match r.rate {
        RateMode::Cq(q) => cfg.rate = RateControl::ConstantQ(q.round().clamp(1.0, 255.0) as u8),
        RateMode::Abr { kbps } => cfg.rate = RateControl::Bitrate { kbps },
        RateMode::Intra => cfg.keyint = 1,
        other => return Err(unsupported(&other)),
    }
    Ok(cfg)
}

#[cfg(feature = "vp9")]
fn vp9_params(r: &EncodeRequest) -> Result<craft_video::vp9::EncoderConfig, String> {
    let mut cfg = craft_video::vp9::EncoderConfig {
        width: r.size[0],
        height: r.size[1],
        full_range: r.colour.full_range,
        frame_rate: f64::from(r.fps.0) / f64::from(r.fps.1.max(1)),
        ..Default::default()
    };
    if r.keyint > 0 {
        cfg.keyframe_interval = r.keyint;
    }
    match r.rate {
        RateMode::Cq(q) => cfg.quality = q.round().clamp(1.0, 100.0) as u8,
        RateMode::Abr { kbps } => cfg.target_kbps = Some(kbps),
        RateMode::Intra => cfg.keyframe_interval = 1,
        other => return Err(unsupported(&other)),
    }
    Ok(cfg)
}

enum Kind {
    #[cfg(feature = "h264")]
    H264(craft_video::h264::Encoder),
    #[cfg(feature = "hevc")]
    Hevc(craft_video::hevc::Encoder),
    #[cfg(feature = "av1")]
    Av1(craft_video::av1::Encoder),
    #[cfg(feature = "vp9")]
    Vp9(craft_video::vp9::Vp9Encoder),
}

struct CvEngine {
    id: EngineId,
    kind: Kind,
    queue: VecDeque<Packet>,
    finished: bool,
    /// The decode time of the first packet out.
    first_dts: Option<i64>,
    /// The presentation time of the first picture in.
    first_pts: Option<i64>,
    /// 8-bit input widened for the 16-bit encoders.
    #[cfg(any(feature = "hevc", feature = "av1"))]
    wide: Vec<u16>,
}

/// Planes with 16-bit samples, at the strides given. 8-bit input is widened into `buf`, and only
/// for an 8-bit session: the encoder reads samples at its own bit depth.
#[cfg(any(feature = "hevc", feature = "av1"))]
fn planes16<'a>(frame: &InputFrame<'a>, bit_depth: u8, buf: &'a mut Vec<u16>) -> Result<([&'a [u16]; 3], usize, usize), EncodeError> {
    Ok(match *frame {
        InputFrame::I420P16 { y, u, v, y_stride, uv_stride } => ([y, u, v], y_stride, uv_stride),
        InputFrame::I420 { .. } if bit_depth > 8 => {
            return Err(EncodeError::InvalidFrame(format!("a {bit_depth}-bit session takes I420P16 pictures")));
        }
        InputFrame::I420 { y, u, v, y_stride, uv_stride } => {
            buf.clear();
            buf.extend(y.iter().chain(u).chain(v).map(|&s| u16::from(s)));
            let buf: &'a Vec<u16> = buf;
            let (wy, rest) = buf.split_at(y.len());
            let (wu, wv) = rest.split_at(u.len());
            ([wy, wu, wv], y_stride, uv_stride)
        }
    })
}

/// One plane of `w` x `h` samples copied without row padding.
#[cfg(feature = "vp9")]
fn packed(plane: &[u8], stride: usize, w: usize, h: usize) -> Result<Vec<u8>, EncodeError> {
    let short = || EncodeError::InvalidFrame("a plane is shorter than its stride and size".into());
    if w == 0 {
        return Ok(Vec::new());
    }
    if stride < w {
        return Err(EncodeError::InvalidFrame(format!("stride {stride} is below the width {w}")));
    }
    // The last row must end inside the plane before anything is allocated.
    let end = h.checked_sub(1).map_or(Some(0), |last| last.checked_mul(stride).and_then(|start| start.checked_add(w)));
    if end.is_none_or(|end| end > plane.len()) {
        return Err(short());
    }
    let mut out = Vec::with_capacity(w * h);
    for row in plane.chunks(stride).take(h) {
        out.extend_from_slice(&row[..w]);
    }
    Ok(out)
}

impl CvEngine {
    fn note_first_dts(&mut self) {
        if self.first_dts.is_none() {
            self.first_dts = self.queue.front().map(|p| p.dts);
        }
    }
}

impl Engine for CvEngine {
    fn submit(&mut self, frame: InputFrame<'_>, pts: i64, hints: &FrameHints) -> Result<(), EncodeError> {
        if self.finished {
            return Err(EncodeError::Finished);
        }
        match &mut self.kind {
            #[cfg(feature = "h264")]
            Kind::H264(enc) => {
                if hints.force_key {
                    return Err(EncodeError::InvalidFrame(format!("{} cannot force a keyframe", self.id)));
                }
                let out = match frame {
                    InputFrame::I420 { y, u, v, y_stride, uv_stride } => {
                        enc.encode(&craft_video::h264::YuvFrame { y, u, v, y_stride, uv_stride }, pts)
                    }
                    InputFrame::I420P16 { y, u, v, y_stride, uv_stride } => {
                        enc.encode16(&craft_video::h264::YuvFrame16 { y, u, v, y_stride, uv_stride }, pts)
                    }
                };
                let packets = out.map_err(|e| EncodeError::Engine { engine: self.id.clone(), message: e.to_string() })?;
                self.queue.extend(packets.into_iter().map(|p| Packet { data: p.data, pts: p.pts, dts: p.dts, keyframe: p.keyframe }));
            }
            #[cfg(feature = "hevc")]
            Kind::Hevc(enc) => {
                if hints.force_key {
                    return Err(EncodeError::InvalidFrame(format!("{} cannot force a keyframe", self.id)));
                }
                let ([y, u, v], y_stride, uv_stride) = planes16(&frame, enc.config().profile.bit_depth(), &mut self.wide)?;
                let p = enc
                    .encode_at(&craft_video::hevc::Frame { y, u, v, y_stride, uv_stride }, pts)
                    .map_err(|e| EncodeError::Engine { engine: self.id.clone(), message: e.to_string() })?;
                self.queue.push_back(Packet { data: p.data, pts: p.pts, dts: p.dts, keyframe: p.keyframe });
            }
            #[cfg(feature = "av1")]
            Kind::Av1(enc) => {
                let ([y, u, v], y_stride, uv_stride) = planes16(&frame, enc.config().bit_depth, &mut self.wide)?;
                let p = enc
                    .encode_with_key(&craft_video::av1::Frame { y, u, v, y_stride, uv_stride }, hints.force_key)
                    .map_err(|e| EncodeError::Engine { engine: self.id.clone(), message: e.to_string() })?;
                self.queue.push_back(Packet { data: p.data, pts, dts: pts, keyframe: p.keyframe });
            }
            #[cfg(feature = "vp9")]
            Kind::Vp9(enc) => {
                let InputFrame::I420 { y, u, v, y_stride, uv_stride } = frame else {
                    return Err(EncodeError::InvalidFrame(format!("{} takes 8-bit pictures", self.id)));
                };
                let (w, h) = (enc.config().width as usize, enc.config().height as usize);
                let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
                let (y, u, v) = (packed(y, y_stride, w, h)?, packed(u, uv_stride, cw, ch)?, packed(v, uv_stride, cw, ch)?);
                let f = enc.encode_frame(&y, &u, &v, hints.force_key);
                if f.is_empty() {
                    return Err(EncodeError::InvalidFrame("a plane is shorter than the picture".into()));
                }
                self.queue.push_back(Packet { data: f.data, pts, dts: pts, keyframe: f.key });
            }
        }
        if self.first_pts.is_none() {
            self.first_pts = Some(pts);
        }
        self.note_first_dts();
        Ok(())
    }

    fn receive(&mut self) -> Result<Option<Packet>, EncodeError> {
        Ok(self.queue.pop_front())
    }

    fn finish(&mut self) -> Result<Vec<Packet>, EncodeError> {
        if self.finished {
            return Err(EncodeError::Finished);
        }
        self.finished = true;
        match &mut self.kind {
            #[cfg(feature = "h264")]
            Kind::H264(enc) => {
                let rest = enc.flush();
                self.queue.extend(rest.into_iter().map(|p| Packet { data: p.data, pts: p.pts, dts: p.dts, keyframe: p.keyframe }));
            }
            #[cfg(any(feature = "hevc", feature = "av1", feature = "vp9"))]
            _ => {}
        }
        self.note_first_dts();
        Ok(self.queue.drain(..).collect())
    }

    fn codec_params(&self) -> CodecParams {
        match &self.kind {
            #[cfg(feature = "h264")]
            Kind::H264(enc) => enc.codec_params(),
            #[cfg(feature = "hevc")]
            Kind::Hevc(enc) => enc.codec_params(),
            #[cfg(feature = "av1")]
            Kind::Av1(enc) => enc.codec_params(),
            #[cfg(feature = "vp9")]
            Kind::Vp9(enc) => enc.codec_params(),
        }
    }

    fn delay(&self) -> u32 {
        match &self.kind {
            #[cfg(feature = "h264")]
            Kind::H264(enc) => enc.delay() as u32,
            #[cfg(any(feature = "hevc", feature = "av1", feature = "vp9"))]
            _ => 0,
        }
    }

    fn media_start(&self) -> Option<i64> {
        // Only reorder moves decode times before presentation times.
        if self.delay() == 0 {
            return None;
        }
        self.first_pts.zip(self.first_dts).and_then(|(pts, dts)| pts.checked_sub(dts)).filter(|&offset| offset > 0)
    }
}
