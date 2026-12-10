//! The registry: picks an engine for a request, walking the registered factories in order.

use std::sync::Arc;

use craft_media::CodecId;

use crate::caps::{Caps, EngineId};
use crate::engine::{AudioEngine, AudioFactory, AudioRequest, Declined, EncodeError, Engine, EngineFactory, EngineParams, Probe};
use crate::rate::{RateMode, Reuse};

/// What the output shows; engines may tune for it. One class per output.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ContentClass {
    #[default]
    Footage,
    MotionGraphics,
    ScreenUi,
}

/// Why the output is made.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Intent {
    /// A quick preview: speed first.
    Draft,
    #[default]
    Final,
    /// Output that must be byte-for-byte reproducible: software engines with byte determinism only.
    Pinned,
}

/// Whether a hardware engine may be used.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum HwPreference {
    #[default]
    Auto,
    Off,
    Require,
}

/// The colour description signalled in the stream (ITU-T H.273 code points).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Colour {
    pub primaries: u8,
    pub transfer: u8,
    pub matrix: u8,
    pub full_range: bool,
}

impl Default for Colour {
    /// BT.709, limited range.
    fn default() -> Colour {
        Colour { primaries: 1, transfer: 1, matrix: 1, full_range: false }
    }
}

/// A video encode request.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct EncodeRequest {
    pub codec: CodecId,
    pub size: [u32; 2],
    /// Frame rate numerator and denominator.
    pub fps: (u32, u32),
    pub bit_depth: u8,
    pub rate: RateMode,
    /// Frames between keyframes; 0 = the engine's default.
    pub keyint: u32,
    pub colour: Colour,
    pub class: ContentClass,
    pub intent: Intent,
    pub hardware: HwPreference,
    /// Worker threads the engine may use; 0 = the engine's default.
    pub threads: usize,
}

impl EncodeRequest {
    /// An 8-bit BT.709 request with the engine's default keyframe interval and threads.
    pub fn new(codec: CodecId, width: u32, height: u32, fps: (u32, u32), rate: RateMode) -> EncodeRequest {
        EncodeRequest {
            codec,
            size: [width, height],
            fps,
            bit_depth: 8,
            rate,
            keyint: 0,
            colour: Colour::default(),
            class: ContentClass::default(),
            intent: Intent::default(),
            hardware: HwPreference::default(),
            threads: 0,
        }
    }
}

/// The engine chosen for a request, its settings, and every engine passed over before it.
#[derive(Clone)]
pub struct Resolved {
    pub factory: Arc<dyn EngineFactory>,
    pub engine: EngineId,
    /// The request as resolved.
    pub request: EncodeRequest,
    pub params: EngineParams,
    pub reuse: Reuse,
    /// Why this engine was chosen, for the export report.
    pub reason: String,
    pub declined: Vec<Declined>,
}

impl std::fmt::Debug for Resolved {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Resolved")
            .field("engine", &self.engine)
            .field("request", &self.request)
            .field("params", &self.params)
            .field("reuse", &self.reuse)
            .field("reason", &self.reason)
            .field("declined", &self.declined)
            .finish()
    }
}

impl Resolved {
    /// Opens the chosen engine with [`Resolved::params`].
    pub fn open(&self) -> Result<Box<dyn Engine>, EncodeError> {
        self.factory.open(self)
    }
}

/// An engine opened by [`Registry::open`], with how it was chosen.
pub struct Opened {
    pub engine: Box<dyn Engine>,
    pub resolved: Resolved,
}

impl std::fmt::Debug for Opened {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Opened").field("resolved", &self.resolved).finish_non_exhaustive()
    }
}

/// The registered engines. The order of registration is the order of preference.
#[derive(Clone, Default)]
pub struct Registry {
    video: Vec<Arc<dyn EngineFactory>>,
    audio: Vec<Arc<dyn AudioFactory>>,
}

impl Registry {
    pub fn new() -> Registry {
        Registry::default()
    }

    pub fn register(&mut self, factory: Arc<dyn EngineFactory>) -> &mut Registry {
        self.video.push(factory);
        self
    }

    pub fn register_audio(&mut self, factory: Arc<dyn AudioFactory>) -> &mut Registry {
        self.audio.push(factory);
        self
    }

    /// The first engine that takes the request, without opening it.
    pub fn resolve(&self, request: &EncodeRequest) -> Result<Resolved, EncodeError> {
        let mut declined = Vec::new();
        for factory in &self.video {
            if let Some(resolved) = self.consider(factory, request, &mut declined) {
                return Ok(resolved);
            }
        }
        Err(EncodeError::NoEngine { codec: request.codec, declined })
    }

    /// Opens the first engine that takes the request. An engine that fails to open is declined
    /// and the walk goes on; when none opens, the first open failure is returned.
    pub fn open(&self, request: &EncodeRequest) -> Result<Opened, EncodeError> {
        let mut declined = Vec::new();
        let mut first_error = None;
        for factory in &self.video {
            let Some(mut resolved) = self.consider(factory, request, &mut declined) else { continue };
            match resolved.open() {
                Ok(engine) => {
                    resolved.declined = declined;
                    return Ok(Opened { engine, resolved });
                }
                Err(e) => {
                    declined.push(Declined { engine: resolved.engine, reason: format!("open failed: {e}") });
                    first_error = first_error.or(Some(e));
                }
            }
        }
        Err(first_error.unwrap_or_else(|| EncodeError::NoEngine { codec: request.codec, declined }))
    }

    /// Opens the first audio engine registered for the request's codec.
    pub fn open_audio(&self, request: &AudioRequest) -> Result<Box<dyn AudioEngine>, EncodeError> {
        let mut first_error = None;
        for factory in self.audio.iter().filter(|f| f.codec() == request.codec) {
            match factory.open(request) {
                Ok(engine) => return Ok(engine),
                Err(e) => {
                    first_error = first_error.or(Some(e));
                }
            }
        }
        Err(first_error.unwrap_or_else(|| EncodeError::NoEngine { codec: request.codec, declined: Vec::new() }))
    }

    /// `Some` when `factory` takes the request; otherwise records why not in `declined`. Engines
    /// for another codec are skipped silently.
    fn consider(&self, factory: &Arc<dyn EngineFactory>, request: &EncodeRequest, declined: &mut Vec<Declined>) -> Option<Resolved> {
        let caps = factory.caps();
        if caps.codec != request.codec {
            return None;
        }
        let refusal = caps_refusal(caps, request).or_else(|| match factory.probe() {
            Probe::Ready => None,
            Probe::Unavailable(why) => Some(format!("unavailable: {why}")),
        });
        let params = match refusal {
            Some(reason) => Err(reason),
            None => factory.params(request),
        };
        match params {
            Ok(params) => Some(Resolved {
                factory: Arc::clone(factory),
                engine: caps.engine.clone(),
                request: request.clone(),
                params,
                reuse: request.rate.reuse(caps),
                reason: format!("first registered engine for {:?} that takes the request", request.codec),
                declined: declined.clone(),
            }),
            Err(reason) => {
                declined.push(Declined { engine: caps.engine.clone(), reason });
                None
            }
        }
    }
}

/// Why `caps` cannot take `request`, if it cannot.
fn caps_refusal(caps: &Caps, request: &EncodeRequest) -> Option<String> {
    let [w, h] = request.size;
    let [max_w, max_h] = caps.max_size;
    if caps.hardware && matches!(request.hardware, HwPreference::Off) {
        return Some("hardware engines are off".into());
    }
    if !caps.hardware && matches!(request.hardware, HwPreference::Require) {
        return Some("a hardware engine is required".into());
    }
    if matches!(request.intent, Intent::Pinned) && (caps.hardware || caps.determinism != crate::caps::Determinism::Bytes) {
        return Some("pinned output needs a byte-deterministic software engine".into());
    }
    if !caps.bit_depths.contains(&request.bit_depth) {
        return Some(format!("{}-bit is not supported", request.bit_depth));
    }
    if w > max_w || h > max_h {
        return Some(format!("{w}x{h} is larger than {max_w}x{max_h}"));
    }
    if !caps.rates.contains(&request.rate.kind()) {
        return Some(format!("rate mode {:?} is not supported", request.rate.kind()));
    }
    None
}
