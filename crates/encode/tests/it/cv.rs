use craft_encode::{EncodeError, EncodeRequest, Engine, EngineParams, FrameHints, InputFrame, Packet, RateMode, Registry, Reuse, register_software};
use craft_media::CodecId;

const W: usize = 64;
const H: usize = 48;
const FRAMES: usize = 8;
/// Presentation times in 1/30000 s ticks (29.97 fps), so a pts the engine made up would show.
const TICK: i64 = 1001;

/// Moving 8-bit gradients, tightly packed: luma, then the two chroma planes.
fn picture(i: usize) -> [Vec<u8>; 3] {
    let plane = |w: usize, h: usize, k: usize| -> Vec<u8> { (0..w * h).map(|p| ((p % w) * 3 + (p / w) * 2 + i * k) as u8).collect() };
    [plane(W, H, 5), plane(W / 2, H / 2, 3), plane(W / 2, H / 2, 7)]
}

fn input(p: &[Vec<u8>; 3]) -> InputFrame<'_> {
    InputFrame::I420 { y: &p[0], u: &p[1], v: &p[2], y_stride: W, uv_stride: W / 2 }
}

fn widen(p: &[u8]) -> Vec<u16> {
    p.iter().map(|&s| u16::from(s)).collect()
}

fn registry() -> Registry {
    let mut r = Registry::new();
    register_software(&mut r);
    r
}

fn request(codec: CodecId, rate: RateMode) -> EncodeRequest {
    EncodeRequest::new(codec, W as u32, H as u32, (30_000, 1001), rate)
}

/// Submits every picture, collecting packets as they become ready, then finishes.
fn run(engine: &mut dyn Engine) -> Vec<Packet> {
    let mut out = Vec::new();
    for i in 0..FRAMES {
        let p = picture(i);
        engine.submit(input(&p), i as i64 * TICK, &FrameHints::default()).unwrap();
        while let Some(packet) = engine.receive().unwrap() {
            out.push(packet);
        }
    }
    out.extend(engine.finish().unwrap());
    out
}

#[test]
fn h264_through_the_registry_matches_a_direct_call() {
    // EffectCraft's MP4 settings today: VBR with a 1.5x cap, a keyframe every two seconds.
    let mut req = request(CodecId::H264, RateMode::Vbr { target_kbps: 800, max_kbps: 1200 });
    req.keyint = 60;
    let opened = registry().open(&req).unwrap();
    assert_eq!(opened.resolved.engine.as_str(), "cv.h264");
    let mut engine = opened.engine;

    use craft_video::h264;
    let mut cfg = h264::EncoderConfig::new(W as u32, H as u32, 30_000, 1001);
    cfg.format = h264::PacketFormat::LengthPrefixed;
    cfg.aud = false;
    cfg.keyint = 60;
    cfg.rate = h264::RateControl::Vbr { target_kbps: 800, max_kbps: 1200 };
    cfg.color = h264::ColorConfig { primaries: 1, transfer: 1, matrix: 1, full_range: false };
    let mut direct = h264::Encoder::new(cfg).unwrap();
    let mut expected = Vec::new();
    for i in 0..FRAMES {
        let p = picture(i);
        let f = h264::YuvFrame { y: &p[0], u: &p[1], v: &p[2], y_stride: W, uv_stride: W / 2 };
        expected.extend(direct.encode(&f, i as i64 * TICK).unwrap());
    }
    expected.extend(direct.flush());

    let got = run(engine.as_mut());
    let expected: Vec<_> = expected.into_iter().map(|p| Packet { data: p.data, pts: p.pts, dts: p.dts, keyframe: p.keyframe }).collect();
    assert_eq!(got, expected);
    assert_eq!(engine.codec_params(), direct.codec_params());
    assert_eq!(engine.delay() as usize, direct.delay());
}

#[test]
fn hevc_through_the_registry_matches_a_direct_call() {
    let mut req = request(CodecId::Hevc, RateMode::Qp(30));
    req.keyint = 4;
    let mut engine = registry().open(&req).unwrap().engine;

    use craft_video::hevc;
    let mut cfg = hevc::EncoderConfig::new(W as u32, H as u32, 30_000, 1001);
    cfg.rate = hevc::RateControl::ConstantQp(30);
    cfg.keyint = 4;
    let mut direct = hevc::Encoder::new(cfg).unwrap();
    let expected: Vec<_> = (0..FRAMES)
        .map(|i| {
            let [y, u, v] = picture(i).map(|p| widen(&p));
            let p = direct.encode_at(&hevc::Frame { y: &y, u: &u, v: &v, y_stride: W, uv_stride: W / 2 }, i as i64 * TICK).unwrap();
            Packet { data: p.data, pts: p.pts, dts: p.dts, keyframe: p.keyframe }
        })
        .collect();

    assert_eq!(run(engine.as_mut()), expected);
    assert_eq!(engine.codec_params(), direct.codec_params());
}

#[test]
fn av1_through_the_registry_matches_a_direct_call() {
    let mut req = request(CodecId::Av1, RateMode::Abr { kbps: 400 });
    req.keyint = 4;
    let mut engine = registry().open(&req).unwrap().engine;

    use craft_video::av1;
    let mut cfg = av1::EncoderConfig::new(W as u32, H as u32, 30_000, 1001);
    cfg.rate = av1::RateControl::Bitrate { kbps: 400 };
    cfg.keyint = 4;
    let mut direct = av1::Encoder::new(cfg).unwrap();
    let expected: Vec<_> = (0..FRAMES)
        .map(|i| {
            let [y, u, v] = picture(i).map(|p| widen(&p));
            let p = direct.encode(&av1::Frame { y: &y, u: &u, v: &v, y_stride: W, uv_stride: W / 2 }).unwrap();
            let pts = i as i64 * TICK;
            Packet { data: p.data, pts, dts: pts, keyframe: p.keyframe }
        })
        .collect();

    assert_eq!(run(engine.as_mut()), expected);
    assert_eq!(engine.codec_params(), direct.codec_params());
}

#[test]
fn vp9_through_the_registry_matches_a_direct_call() {
    let mut req = request(CodecId::Vp9, RateMode::Cq(70.0));
    req.keyint = 4;
    let mut engine = registry().open(&req).unwrap().engine;

    let cfg = craft_video::vp9::EncoderConfig {
        width: W as u32,
        height: H as u32,
        quality: 70,
        keyframe_interval: 4,
        frame_rate: 30_000.0 / 1001.0,
        ..Default::default()
    };
    let mut direct = craft_video::vp9::Vp9Encoder::new(cfg);
    let expected: Vec<_> = (0..FRAMES)
        .map(|i| {
            let [y, u, v] = picture(i);
            let f = direct.encode_frame(&y, &u, &v, false);
            let pts = i as i64 * TICK;
            Packet { data: f.data, pts, dts: pts, keyframe: f.key }
        })
        .collect();

    assert_eq!(run(engine.as_mut()), expected);
    assert_eq!(engine.codec_params(), direct.codec_params());
}

#[test]
fn padded_rows_give_the_same_vp9_stream_as_packed_rows() {
    let req = request(CodecId::Vp9, RateMode::Cq(70.0));
    let mut packed = registry().open(&req).unwrap().engine;
    let mut padded = registry().open(&req).unwrap().engine;
    let pad = |p: &[u8], w: usize, stride: usize| {
        p.chunks(w).flat_map(|row| row.iter().copied().chain(std::iter::repeat_n(0xAA, stride - w))).collect::<Vec<u8>>()
    };
    for i in 0..3 {
        let p = picture(i);
        let (y, u, v) = (pad(&p[0], W, W + 16), pad(&p[1], W / 2, W / 2 + 8), pad(&p[2], W / 2, W / 2 + 8));
        packed.submit(input(&p), i as i64, &FrameHints::default()).unwrap();
        padded.submit(InputFrame::I420 { y: &y, u: &u, v: &v, y_stride: W + 16, uv_stride: W / 2 + 8 }, i as i64, &FrameHints::default()).unwrap();
    }
    assert_eq!(packed.finish().unwrap(), padded.finish().unwrap());
}

#[test]
fn reordering_engine_holds_packets_until_finish_drains_them() {
    let req = request(CodecId::H264, RateMode::Crf(23.0));
    let mut engine = registry().open(&req).unwrap().engine;
    assert!(engine.delay() > 0, "the default H.264 settings use B-frames");

    let first_pts = 9 * TICK;
    let mut packets = Vec::new();
    for i in 0..FRAMES {
        let p = picture(i);
        engine.submit(input(&p), first_pts + i as i64 * TICK, &FrameHints::default()).unwrap();
        while let Some(packet) = engine.receive().unwrap() {
            packets.push(packet);
        }
    }
    let held = engine.finish().unwrap();
    assert!(!held.is_empty(), "B-frames still waiting for their anchor come out at the end");
    packets.extend(held);

    assert_eq!(packets.len(), FRAMES);
    let mut pts: Vec<i64> = packets.iter().map(|p| p.pts).collect();
    pts.sort_unstable();
    assert_eq!(pts, (0..FRAMES as i64).map(|i| first_pts + i * TICK).collect::<Vec<_>>());
    assert!(packets.windows(2).all(|w| w[0].dts < w[1].dts), "decode order");
    assert!(packets[0].keyframe);
    assert_eq!(packets[0].dts, first_pts - TICK);
    assert_eq!(engine.media_start(), Some(TICK));

    let p = picture(0);
    assert!(matches!(engine.submit(input(&p), first_pts + FRAMES as i64 * TICK, &FrameHints::default()), Err(EncodeError::Finished)));
    assert!(matches!(engine.finish(), Err(EncodeError::Finished)));
}

#[test]
fn hevc_decodes_a_forced_key_at_the_requested_pts() {
    use craft_video::hevc::decode::Decoder;

    let mut req = request(CodecId::Hevc, RateMode::Qp(30));
    req.keyint = 100;
    let opened = registry().open(&req).unwrap();
    assert!(opened.resolved.factory.caps().force_key);
    let mut engine = opened.engine;
    let mut decoder = Decoder::from_hvcc(&engine.codec_params().extradata).unwrap();

    for i in 0..4 {
        let p = picture(i);
        engine.submit(input(&p), i as i64 * TICK, &FrameHints { force_key: i == 2 }).unwrap();
    }
    let mut decoded = Vec::new();
    for packet in engine.finish().unwrap() {
        assert_eq!(packet.keyframe, packet.pts == 0 || packet.pts == 2 * TICK);
        decoded.extend(decoder.decode(&packet.data, packet.pts).unwrap());
    }
    decoded.extend(decoder.flush());
    let frames: Vec<_> = decoded.iter().map(|p| (p.pts, p.key)).collect();
    assert_eq!(frames, [(0, true), (TICK, false), (2 * TICK, true), (3 * TICK, false)]);
}

#[test]
fn a_forced_keyframe_is_refused_by_an_engine_that_cannot_force_one() {
    let mut engine = registry().open(&request(CodecId::H264, RateMode::Crf(23.0))).unwrap().engine;
    let p = picture(0);
    let err = engine.submit(input(&p), 0, &FrameHints { force_key: true }).unwrap_err();
    assert!(matches!(err, EncodeError::InvalidFrame(_)));

    let mut av1 = registry().open(&request(CodecId::Av1, RateMode::Cq(120.0))).unwrap().engine;
    for i in 0..3 {
        let p = picture(i);
        av1.submit(input(&p), i as i64, &FrameHints { force_key: i == 2 }).unwrap();
    }
    let keys: Vec<bool> = av1.finish().unwrap().iter().map(|p| p.keyframe).collect();
    assert_eq!(keys, [true, false, true]);
}

#[test]
fn a_rate_mode_an_engine_lacks_is_declined() {
    let err = registry().resolve(&request(CodecId::Hevc, RateMode::Crf(23.0))).unwrap_err();
    match err {
        EncodeError::NoEngine { declined, .. } => assert_eq!(declined[0].engine.as_str(), "cv.hevc"),
        other => panic!("expected NoEngine, got {other:?}"),
    }
}

#[test]
fn filmcraft_motion_search_through_the_registry_matches_a_direct_call() {
    use craft_video::h264;
    let req = request(CodecId::H264, RateMode::Cbr { kbps: 600 });
    let mut resolved = registry().resolve(&req).unwrap();
    let EngineParams::H264(cfg, starts) = &mut resolved.params else { panic!("cv.h264 params") };
    cfg.writer = "filmcraft-h264enc test".into();
    *starts = h264::MotionSearchStarts::SeedAndNeighbour;
    let cfg = cfg.clone();
    let mut engine = resolved.open().unwrap();

    let mut direct = h264::Encoder::new_with_motion_search_starts(cfg, h264::MotionSearchStarts::SeedAndNeighbour).unwrap();
    let mut expected = Vec::new();
    for i in 0..FRAMES {
        let p = picture(i);
        let f = h264::YuvFrame { y: &p[0], u: &p[1], v: &p[2], y_stride: W, uv_stride: W / 2 };
        expected.extend(direct.encode(&f, i as i64 * TICK).unwrap());
    }
    expected.extend(direct.flush());
    let expected: Vec<_> = expected.into_iter().map(|p| Packet { data: p.data, pts: p.pts, dts: p.dts, keyframe: p.keyframe }).collect();
    assert_eq!(run(engine.as_mut()), expected);
}

#[test]
fn software_engines_do_not_offer_chunk_reuse_yet() {
    for codec in [CodecId::H264, CodecId::Hevc] {
        let rate = if codec == CodecId::H264 { RateMode::Crf(23.0) } else { RateMode::Qp(30) };
        assert_eq!(registry().resolve(&request(codec, rate)).unwrap().reuse, Reuse::No);
    }
}

#[test]
fn a_ten_bit_session_refuses_eight_bit_pictures() {
    let mut req = request(CodecId::Hevc, RateMode::Qp(30));
    req.bit_depth = 10;
    let mut engine = registry().open(&req).unwrap().engine;
    let p = picture(0);
    assert!(matches!(engine.submit(input(&p), 0, &FrameHints::default()), Err(EncodeError::InvalidFrame(_))));
    let [y, u, v] = picture(0).map(|p| p.iter().map(|&s| u16::from(s) << 2).collect::<Vec<u16>>());
    engine.submit(InputFrame::I420P16 { y: &y, u: &u, v: &v, y_stride: W, uv_stride: W / 2 }, 0, &FrameHints::default()).unwrap();
}

#[test]
fn a_bad_vp9_stride_is_an_invalid_frame() {
    let mut engine = registry().open(&request(CodecId::Vp9, RateMode::Cq(70.0))).unwrap().engine;
    let p = picture(0);
    for y_stride in [usize::MAX, 0] {
        let frame = InputFrame::I420 { y: &p[0], u: &p[1], v: &p[2], y_stride, uv_stride: W / 2 };
        assert!(matches!(engine.submit(frame, 0, &FrameHints::default()), Err(EncodeError::InvalidFrame(_))));
    }
}

#[test]
fn a_huge_vp9_session_refuses_a_short_plane_before_allocating() {
    let mut engine = registry().open(&EncodeRequest::new(CodecId::Vp9, 65_536, 65_536, (30, 1), RateMode::Cq(70.0))).unwrap().engine;
    let frame = InputFrame::I420 { y: &[], u: &[], v: &[], y_stride: 65_536, uv_stride: 32_768 };
    assert!(matches!(engine.submit(frame, 0, &FrameHints::default()), Err(EncodeError::InvalidFrame(_))));
}

#[test]
fn an_engine_without_reorder_reports_no_media_start_for_negative_times() {
    let mut engine = registry().open(&request(CodecId::Av1, RateMode::Cq(120.0))).unwrap().engine;
    for (i, pts) in [i64::MIN, i64::MIN + 1].into_iter().enumerate() {
        let p = picture(i);
        engine.submit(input(&p), pts, &FrameHints::default()).unwrap();
    }
    engine.finish().unwrap();
    assert_eq!(engine.media_start(), None);
}
