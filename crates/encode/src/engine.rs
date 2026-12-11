//! The engine traits: a factory opens an engine; an engine takes pictures (or audio) and gives
//! packets.

use craft_media::CodecParams;

use crate::caps::{Caps, EngineId};
use crate::registry::{EncodeRequest, Resolved};

/// Errors from resolving, opening or running an engine.
#[derive(Debug, thiserror::Error)]
pub enum EncodeError {
    /// No registered engine takes the request; `declined` says why each one was passed over.
    #[error("no engine can encode {codec:?}: {}", reasons(.declined))]
    NoEngine { codec: craft_media::CodecId, declined: Vec<Declined> },
    /// The engine failed.
    #[error("{engine}: {message}")]
    Engine { engine: EngineId, message: String },
    /// A picture that does not fit the request (size, layout or bit depth).
    #[error("invalid frame: {0}")]
    InvalidFrame(String),
    /// A picture or samples after [`Engine::finish`] or [`AudioEngine::finish`].
    #[error("the engine has finished")]
    Finished,
}

fn reasons(declined: &[Declined]) -> String {
    if declined.is_empty() {
        return "none registered".into();
    }
    declined.iter().map(|d| format!("{}: {}", d.engine, d.reason)).collect::<Vec<_>>().join("; ")
}

/// An engine the registry passed over, and why.
#[derive(Clone, Debug, PartialEq)]
pub struct Declined {
    pub engine: EngineId,
    pub reason: String,
}

/// A factory's own answer to "can you run here now?" (cached by the factory).
#[derive(Clone, Debug, PartialEq)]
pub enum Probe {
    Ready,
    Unavailable(String),
}

/// One picture, planar 4:2:0, `width` x `height` luma and half-size chroma (rounded up).
/// `I420` feeds 8-bit sessions; a session above 8 bits takes `I420P16` at its own bit depth.
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub enum InputFrame<'a> {
    I420 { y: &'a [u8], u: &'a [u8], v: &'a [u8], y_stride: usize, uv_stride: usize },
    I420P16 { y: &'a [u16], u: &'a [u16], v: &'a [u16], y_stride: usize, uv_stride: usize },
}

/// Per-picture requests to the engine.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FrameHints {
    /// Make this picture a keyframe (only for engines with [`Caps::force_key`]).
    pub force_key: bool,
}

/// One coded picture. `pts` and `dts` are in the caller's time base: the `pts` given to
/// [`Engine::submit`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Packet {
    pub data: Vec<u8>,
    pub pts: i64,
    pub dts: i64,
    pub keyframe: bool,
}

/// The engine-specific settings a request maps to. Public so an app can set a native field the
/// request has no word for before opening (the strangler path: same settings, same bytes).
#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum EngineParams {
    /// The config and the motion-search starts the encoder is constructed with
    /// (`Extended` is what `Encoder::new` picks).
    #[cfg(feature = "h264")]
    H264(craft_video::h264::EncoderConfig, craft_video::h264::MotionSearchStarts),
    #[cfg(feature = "hevc")]
    Hevc(craft_video::hevc::EncoderConfig),
    #[cfg(feature = "av1")]
    Av1(craft_video::av1::EncoderConfig),
    #[cfg(feature = "vp9")]
    Vp9(craft_video::vp9::EncoderConfig),
    /// For engines outside this crate, which read [`Resolved::request`] when they open.
    Request,
}

/// A video engine: submit pictures, receive packets, finish to drain.
pub trait Engine: Send {
    /// Takes one picture with its presentation time.
    fn submit(&mut self, frame: InputFrame<'_>, pts: i64, hints: &FrameHints) -> Result<(), EncodeError>;
    /// The next packet ready, in decode order; `None` until more pictures arrive or
    /// [`Engine::finish`].
    fn receive(&mut self) -> Result<Option<Packet>, EncodeError>;
    /// End of stream: every packet still held, in decode order. Later submits fail with
    /// [`EncodeError::Finished`].
    fn finish(&mut self) -> Result<Vec<Packet>, EncodeError>;
    /// Track description for muxers (sample entry tag, size, decoder configuration).
    fn codec_params(&self) -> CodecParams;
    /// Pictures the engine holds before its first packet (B-frame reorder).
    fn delay(&self) -> u32 {
        0
    }
    /// How far the first packet's decode time lies before the first PTS (B-frame reorder), as a positive
    /// number of time-base ticks for an edit list; `None` until the first packet or without reorder.
    fn media_start(&self) -> Option<i64> {
        None
    }
}

/// Opens one kind of engine.
pub trait EngineFactory: Send + Sync {
    fn caps(&self) -> &Caps;
    fn probe(&self) -> Probe {
        Probe::Ready
    }
    /// Maps a request the caps admit to this engine's settings, or declines it with a reason.
    fn params(&self, request: &EncodeRequest) -> Result<EngineParams, String>;
    fn open(&self, resolved: &Resolved) -> Result<Box<dyn Engine>, EncodeError>;
}

/// An audio encode request.
#[derive(Clone, Debug, PartialEq)]
pub struct AudioRequest {
    pub codec: craft_media::CodecId,
    pub sample_rate: u32,
    pub channels: u32,
    /// Total bitrate in bit/s for lossy codecs.
    pub bitrate_bps: u32,
}

/// One coded audio frame and the samples per channel it covers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioPacket {
    pub data: Vec<u8>,
    pub samples: u32,
}

/// An audio engine: planar float samples in, coded frames out.
pub trait AudioEngine: Send {
    /// Takes planar samples (one slice per channel, equal lengths) and returns the frames completed.
    fn encode(&mut self, planar: &[&[f32]]) -> Result<Vec<AudioPacket>, EncodeError>;
    /// End of stream: the remaining frames. Later calls fail with [`EncodeError::Finished`].
    fn finish(&mut self) -> Result<Vec<AudioPacket>, EncodeError>;
    fn codec_params(&self) -> CodecParams;
    /// Samples per channel of encoder delay at the start of the stream.
    fn priming(&self) -> u32;
    /// Samples per channel in one frame.
    fn frame_size(&self) -> u32;
}

/// Opens one kind of audio engine.
pub trait AudioFactory: Send + Sync {
    fn engine(&self) -> &EngineId;
    fn codec(&self) -> craft_media::CodecId;
    fn open(&self, request: &AudioRequest) -> Result<Box<dyn AudioEngine>, EncodeError>;
}
