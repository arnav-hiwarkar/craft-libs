//! Rate modes, and whether a rate mode lets encoded chunks be reused.

use crate::caps::Caps;

/// How an engine spends bits. Quality values are on the engine's own scale (H.264 CRF, HEVC QP,
/// AV1 quantizer index, VP9 quality 1–100).
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub enum RateMode {
    /// Constant quality on the engine's own scale.
    Cq(f32),
    /// Constant rate factor (H.264-style).
    Crf(f32),
    /// Constant quantizer.
    Qp(u8),
    /// Every picture is a keyframe at the engine's intra quality.
    Intra,
    /// Average bitrate with a peak cap, in kbit/s.
    Vbr { target_kbps: u32, max_kbps: u32 },
    /// Constant bitrate in kbit/s.
    Cbr { kbps: u32 },
    /// Average bitrate in kbit/s with no peak cap.
    Abr { kbps: u32 },
    /// Average bitrate from a first analysis pass, in kbit/s.
    TwoPass { target_kbps: u32 },
    /// Constant quality limited by a peak bitrate in kbit/s.
    CqCapped { q: f32, max_kbps: u32 },
}

/// The kind of a [`RateMode`], without its numbers: what [`Caps::rates`] lists.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum RateKind {
    Cq,
    Crf,
    Qp,
    Intra,
    Vbr,
    Cbr,
    Abr,
    TwoPass,
    CqCapped,
}

/// Whether output encoded in independent chunks equals output encoded in one run, so a chunk
/// encoded earlier may be reused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reuse {
    Yes,
    No,
}

impl RateMode {
    pub fn kind(&self) -> RateKind {
        match self {
            RateMode::Cq(_) => RateKind::Cq,
            RateMode::Crf(_) => RateKind::Crf,
            RateMode::Qp(_) => RateKind::Qp,
            RateMode::Intra => RateKind::Intra,
            RateMode::Vbr { .. } => RateKind::Vbr,
            RateMode::Cbr { .. } => RateKind::Cbr,
            RateMode::Abr { .. } => RateKind::Abr,
            RateMode::TwoPass { .. } => RateKind::TwoPass,
            RateMode::CqCapped { .. } => RateKind::CqCapped,
        }
    }

    /// `Yes` only for an uncapped quality mode (or intra) on an engine whose chunks are invariant:
    /// a bitrate target or cap makes each picture depend on the bits spent before it.
    pub fn reuse(&self, caps: &Caps) -> Reuse {
        let uncapped = matches!(self.kind(), RateKind::Cq | RateKind::Crf | RateKind::Qp | RateKind::Intra);
        if uncapped && caps.chunk_invariant { Reuse::Yes } else { Reuse::No }
    }
}
