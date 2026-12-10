use std::sync::Arc;

use craft_encode::{
    Caps, Determinism, EncodeError, EncodeRequest, Engine, EngineFactory, EngineId, EngineParams, FrameHints, HwPreference, InputFrame, Intent,
    Packet, Probe, RateKind, RateMode, Registry, Resolved, Reuse,
};
use craft_media::{CodecId, CodecParams};

/// A fake engine factory whose behaviour each test sets.
struct Fake {
    caps: Caps,
    probe: Probe,
    decline: Option<&'static str>,
    open_fails: bool,
}

fn fake(id: &str, codec: CodecId) -> Fake {
    let mut caps = Caps::new(EngineId::new(id), codec, "1");
    caps.rates = vec![RateKind::Crf, RateKind::Vbr];
    caps.determinism = Determinism::Bytes;
    caps.chunk_invariant = true;
    caps.max_size = [4096, 4096];
    Fake { caps, probe: Probe::Ready, decline: None, open_fails: false }
}

/// Opened for the request's size, which an external factory reads from `Resolved::request`.
struct Null([u32; 2]);

impl Engine for Null {
    fn submit(&mut self, _: InputFrame<'_>, _: i64, _: &FrameHints) -> Result<(), EncodeError> {
        Ok(())
    }
    fn receive(&mut self) -> Result<Option<Packet>, EncodeError> {
        Ok(None)
    }
    fn finish(&mut self) -> Result<Vec<Packet>, EncodeError> {
        Ok(Vec::new())
    }
    fn codec_params(&self) -> CodecParams {
        CodecParams::new(CodecId::H264).with_size(self.0[0], self.0[1])
    }
}

impl EngineFactory for Fake {
    fn caps(&self) -> &Caps {
        &self.caps
    }
    fn probe(&self) -> Probe {
        self.probe.clone()
    }
    fn params(&self, _: &EncodeRequest) -> Result<EngineParams, String> {
        self.decline.map_or(Ok(EngineParams::Request), |why| Err(why.into()))
    }
    fn open(&self, r: &Resolved) -> Result<Box<dyn Engine>, EncodeError> {
        if self.open_fails {
            return Err(EncodeError::Engine { engine: r.engine.clone(), message: "no session".into() });
        }
        Ok(Box::new(Null(r.request.size)))
    }
}

fn registry(factories: Vec<Fake>) -> Registry {
    let mut r = Registry::new();
    for f in factories {
        r.register(Arc::new(f));
    }
    r
}

fn request() -> EncodeRequest {
    EncodeRequest::new(CodecId::H264, 1920, 1080, (30, 1), RateMode::Crf(23.0))
}

fn declined_ids(declined: &[craft_encode::Declined]) -> Vec<&str> {
    declined.iter().map(|d| d.engine.as_str()).collect()
}

#[test]
fn engines_for_another_codec_are_skipped_without_a_reason() {
    let r = registry(vec![fake("hevc", CodecId::Hevc), fake("h264", CodecId::H264)]);
    let resolved = r.resolve(&request()).unwrap();
    assert_eq!(resolved.engine.as_str(), "h264");
    assert!(resolved.declined.is_empty());
}

#[test]
fn every_engine_passed_over_is_declined_with_its_reason() {
    let mut deep = fake("deep-only", CodecId::H264);
    deep.caps.bit_depths = vec![10];
    let mut away = fake("away", CodecId::H264);
    away.probe = Probe::Unavailable("no device".into());
    let mut picky = fake("picky", CodecId::H264);
    picky.decline = Some("odd size");
    let r = registry(vec![deep, away, picky, fake("last", CodecId::H264)]);

    let resolved = r.resolve(&request()).unwrap();
    assert_eq!(resolved.engine.as_str(), "last");
    assert_eq!(declined_ids(&resolved.declined), ["deep-only", "away", "picky"]);
    assert!(resolved.declined[1].reason.contains("no device"));
    assert!(resolved.declined[2].reason.contains("odd size"));
}

#[test]
fn hardware_preference_and_pinned_intent_filter_engines() {
    let mut hw = fake("hw", CodecId::H264);
    hw.caps.hardware = true;
    let r = registry(vec![hw, fake("sw", CodecId::H264)]);

    assert_eq!(r.resolve(&request()).unwrap().engine.as_str(), "hw");
    let mut off = request();
    off.hardware = HwPreference::Off;
    assert_eq!(r.resolve(&off).unwrap().engine.as_str(), "sw");
    let mut pinned = request();
    pinned.intent = Intent::Pinned;
    assert_eq!(r.resolve(&pinned).unwrap().engine.as_str(), "sw");
    let mut require = request();
    require.hardware = HwPreference::Require;
    assert_eq!(r.resolve(&require).unwrap().engine.as_str(), "hw");
}

#[test]
fn a_request_no_engine_takes_lists_every_refusal() {
    let mut small = fake("small", CodecId::H264);
    small.caps.max_size = [1280, 720];
    let err = registry(vec![small, fake("hevc", CodecId::Hevc)]).resolve(&request()).unwrap_err();
    match err {
        EncodeError::NoEngine { codec, declined } => {
            assert_eq!(codec, CodecId::H264);
            assert_eq!(declined_ids(&declined), ["small"]);
        }
        other => panic!("expected NoEngine, got {other:?}"),
    }
    let rate = registry(vec![fake("h264", CodecId::H264)]).resolve(&EncodeRequest::new(CodecId::H264, 64, 64, (30, 1), RateMode::Qp(20)));
    assert!(matches!(rate, Err(EncodeError::NoEngine { .. })));
}

#[test]
fn an_engine_that_fails_to_open_is_declined_and_the_walk_goes_on() {
    let mut broken = fake("broken", CodecId::H264);
    broken.open_fails = true;
    let opened = registry(vec![broken, fake("works", CodecId::H264)]).open(&request()).unwrap();
    assert_eq!(opened.resolved.engine.as_str(), "works");
    assert_eq!(declined_ids(&opened.resolved.declined), ["broken"]);
    assert!(opened.resolved.declined[0].reason.contains("no session"));
}

#[test]
fn when_no_engine_opens_the_first_failure_is_returned() {
    let mut first = fake("first", CodecId::H264);
    first.open_fails = true;
    let mut second = fake("second", CodecId::H264);
    second.open_fails = true;
    let err = registry(vec![first, second]).open(&request()).err().unwrap();
    assert!(matches!(err, EncodeError::Engine { ref engine, .. } if engine.as_str() == "first"));
}

#[test]
fn only_uncapped_quality_on_an_invariant_engine_is_reusable() {
    let r = registry(vec![fake("h264", CodecId::H264)]);
    assert_eq!(r.resolve(&request()).unwrap().reuse, Reuse::Yes);
    let vbr = EncodeRequest::new(CodecId::H264, 64, 64, (30, 1), RateMode::Vbr { target_kbps: 8000, max_kbps: 12000 });
    assert_eq!(r.resolve(&vbr).unwrap().reuse, Reuse::No);

    let mut variant = fake("variant", CodecId::H264);
    variant.caps.chunk_invariant = false;
    assert_eq!(registry(vec![variant]).resolve(&request()).unwrap().reuse, Reuse::No);
}

#[test]
fn an_external_factory_opens_each_engine_for_its_own_request() {
    let r = registry(vec![fake("h264", CodecId::H264)]);
    let hd = r.open(&request()).unwrap();
    let uhd = r.open(&EncodeRequest::new(CodecId::H264, 3840, 2160, (30, 1), RateMode::Crf(23.0))).unwrap();
    assert_eq!(hd.engine.codec_params().width, Some(1920));
    assert_eq!(uhd.engine.codec_params().width, Some(3840));
}
