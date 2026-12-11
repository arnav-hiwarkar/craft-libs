//! One interface for the Craft encoders.
//!
//! An app builds an [`EncodeRequest`] (codec, size, rate mode, content class, intent) and asks a
//! [`Registry`] for an engine. The registry walks its factories in the order they were registered,
//! declines each one whose [`Caps`] or probe miss the request (keeping the reason for the export
//! report), and maps the request to the chosen engine's [`EngineParams`]. The settings are public,
//! so an app can set a native field before [`Resolved::open`].
//!
//! The craft-video and craft-audio encoders are registered by [`register_software`], one feature
//! per codec. Through the registry they write the same bytes as calling them directly with the
//! same settings.

#![forbid(unsafe_code)]

mod caps;
mod engine;
mod rate;
mod registry;

#[cfg(feature = "aac")]
mod audio;
#[cfg(any(feature = "h264", feature = "hevc", feature = "av1", feature = "vp9"))]
mod cv;

pub use caps::{Caps, Determinism, EngineId, PixelFormat};
pub use engine::{
    AudioEngine, AudioFactory, AudioPacket, AudioRequest, Declined, EncodeError, Engine, EngineFactory, EngineParams, FrameHints, InputFrame, Packet,
    Probe,
};
pub use rate::{RateKind, RateMode, Reuse};
pub use registry::{Colour, ContentClass, EncodeRequest, HwPreference, Intent, Opened, Registry, Resolved};

/// Registers the software encoders of every enabled codec feature, in today's order of preference.
pub fn register_software(registry: &mut Registry) {
    #[cfg(any(feature = "h264", feature = "hevc", feature = "av1", feature = "vp9"))]
    cv::register(registry);
    #[cfg(feature = "aac")]
    audio::register(registry);
    let _ = registry;
}
