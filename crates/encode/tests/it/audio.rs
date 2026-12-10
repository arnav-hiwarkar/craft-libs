use craft_encode::{AudioRequest, Registry, register_software};
use craft_media::CodecId;

/// A two-channel tone with a different pitch per channel, long enough for several AAC frames.
fn tone(len: usize) -> [Vec<f32>; 2] {
    let wave = |hz: f32| -> Vec<f32> { (0..len).map(|i| (i as f32 * hz * std::f32::consts::TAU / 48_000.0).sin() * 0.5).collect() };
    [wave(440.0), wave(660.0)]
}

#[test]
fn aac_through_the_registry_writes_the_same_bytes_as_a_direct_call() {
    let [l, r] = tone(48_000 / 3);
    let mut registry = Registry::new();
    register_software(&mut registry);
    let request = AudioRequest { codec: CodecId::Aac, sample_rate: 48_000, channels: 2, bitrate_bps: 320_000 };
    let mut engine = registry.open_audio(&request).unwrap();
    let mut direct = craft_audio::aac::Encoder::new(craft_audio::aac::EncoderConfig::cbr(48_000, 2, 320_000)).unwrap();

    // Uneven chunks, so buffering across calls is part of what must match.
    let mut via_registry = Vec::new();
    let mut via_direct = Vec::new();
    for range in [0..1000, 1000..5000, 5000..l.len()] {
        let planar = [&l[range.clone()], &r[range]];
        via_registry.extend(engine.encode(&planar).unwrap().into_iter().map(|p| p.data));
        via_direct.extend(direct.encode(&planar));
    }
    via_registry.extend(engine.finish().unwrap().into_iter().map(|p| p.data));
    via_direct.extend(direct.flush());

    assert!(via_direct.len() > 2);
    assert_eq!(via_registry, via_direct);
    assert_eq!(engine.codec_params().extradata, direct.audio_specific_config());
    assert_eq!(engine.priming(), direct.priming_samples());
    assert!(matches!(engine.encode(&[&l[..10], &r[..10]]), Err(craft_encode::EncodeError::Finished)));
}

#[test]
fn an_audio_codec_without_an_engine_is_an_error() {
    let mut registry = Registry::new();
    register_software(&mut registry);
    let request = AudioRequest { codec: CodecId::Opus, sample_rate: 48_000, channels: 2, bitrate_bps: 128_000 };
    assert!(matches!(registry.open_audio(&request), Err(craft_encode::EncodeError::NoEngine { .. })));
}
