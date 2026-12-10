//! What an engine can do, as data the registry filters on.

use craft_media::CodecId;

use crate::rate::RateKind;

/// A stable engine name, such as `cv.h264`: part of reports and of reuse keys.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct EngineId(pub String);

impl EngineId {
    pub fn new(id: impl Into<String>) -> EngineId {
        EngineId(id.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for EngineId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// Picture layouts an engine accepts (see [`crate::InputFrame`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum PixelFormat {
    /// 8-bit planar 4:2:0.
    I420,
    /// Planar 4:2:0 with 16-bit samples holding the request's bit depth.
    I420P16,
}

/// How far two runs with the same input and settings agree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Determinism {
    /// The same bytes.
    Bytes,
    /// The same decoded pictures, not always the same bytes.
    DecodedFrames,
    /// Neither.
    None,
}

/// An engine's capabilities. The registry declines an engine whose caps miss the request.
/// Build one with [`Caps::new`] and set the fields that differ.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct Caps {
    pub engine: EngineId,
    pub codec: CodecId,
    pub bit_depths: Vec<u8>,
    pub inputs: Vec<PixelFormat>,
    pub rates: Vec<RateKind>,
    /// Takes [`crate::FrameHints::force_key`].
    pub force_key: bool,
    pub determinism: Determinism,
    /// Chunks encoded apart equal one run (see [`crate::RateMode::reuse`]).
    pub chunk_invariant: bool,
    /// Pictures submitted before the first packet comes out, at most.
    pub latency: u32,
    pub hardware: bool,
    /// Largest width and height.
    pub max_size: [u32; 2],
    /// The engine's version: part of reuse keys, so a new encoder never reuses old chunks.
    pub version: String,
}

impl Caps {
    /// A software engine for `codec` taking 8-bit I420 with no rate modes yet: no keyframe forcing,
    /// no determinism or chunk invariance claimed, no latency, no size limit.
    pub fn new(engine: EngineId, codec: CodecId, version: impl Into<String>) -> Caps {
        Caps {
            engine,
            codec,
            bit_depths: vec![8],
            inputs: vec![PixelFormat::I420],
            rates: Vec::new(),
            force_key: false,
            determinism: Determinism::None,
            chunk_invariant: false,
            latency: 0,
            hardware: false,
            max_size: [u32::MAX, u32::MAX],
            version: version.into(),
        }
    }
}
