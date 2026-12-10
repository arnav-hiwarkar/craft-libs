use craft_video::hevc::{Encoder, EncoderConfig, Frame};

const SIDE: usize = 64;
const Y: [u16; SIDE * SIDE] = [100; SIDE * SIDE];
const C: [u16; SIDE * SIDE / 4] = [128; SIDE * SIDE / 4];
const FRAME: Frame<'static> = Frame { y: &Y, u: &C, v: &C, y_stride: SIDE, uv_stride: SIDE / 2 };

#[test]
fn no_force_keeps_the_configured_idr_cadence() {
    for keyint in [0u32, 1, 4] {
        let mut cfg = EncoderConfig::new(SIDE as u32, SIDE as u32, 30, 1);
        cfg.keyint = keyint;
        let mut implicit = Encoder::new(cfg.clone()).unwrap();
        let mut timestamped = Encoder::new(cfg).unwrap();
        for index in 0..10u32 {
            let packet = implicit.encode(&FRAME).unwrap();
            assert_eq!(packet, timestamped.encode_at_with_key(&FRAME, i64::from(index), false).unwrap());
            let expect_idr = index == 0 || (keyint != 0 && index.is_multiple_of(keyint));
            assert_eq!(packet.keyframe, expect_idr, "frame {index}, keyint {keyint}");
        }
    }
}

#[cfg(feature = "hevc-decode")]
#[test]
fn forced_idr_starts_an_independent_decode_and_restarts_cadence() {
    use craft_video::hevc::RateControl;
    use craft_video::hevc::decode::Decoder;
    use craft_video::hevc::decode::slice::NalHeader;

    let mut cfg = EncoderConfig::new(SIDE as u32, SIDE as u32, 30, 1);
    let keyint = 4;
    let cut = keyint - 1;
    let next_idr = cut + keyint;
    cfg.keyint = keyint;
    cfg.rate = RateControl::Bitrate { kbps: 60 };
    let mut enc = Encoder::new(cfg).unwrap();
    let mut dec = Decoder::from_hvcc(&enc.hvcc()).unwrap();
    let mut expected = Vec::new();
    let mut decoded = Vec::new();
    for index in 0..=next_idr {
        let pts = i64::from(index) * 3003 - 6006;
        let before = enc.static_skipped_samples();
        let packet = if index == cut { enc.encode_at_with_key(&FRAME, pts, true) } else { enc.encode_at(&FRAME, pts) }.unwrap();
        let expect_idr = index == 0 || index == cut || index == next_idr;
        assert_eq!(packet.keyframe, expect_idr, "frame {index}");
        assert_eq!((packet.pts, packet.dts), (pts, pts));
        if index == cut {
            assert!(NalHeader::parse(&packet.data[4..]).unwrap().is_idr());
            assert_eq!(enc.static_skipped_samples(), before, "the forced IDR reused its predecessor");
        }
        if index >= cut {
            expected.push((pts, enc.last_reconstruction().unwrap()[0].clone()));
            decoded.extend(dec.decode(&packet.data, packet.pts).unwrap());
        }
    }
    decoded.extend(dec.flush());
    assert_eq!(decoded.len(), expected.len());
    for (picture, (pts, luma)) in decoded.iter().zip(expected) {
        assert_eq!(picture.pts, pts);
        let samples = (0..SIDE).flat_map(|y| (0..SIDE).map(move |x| picture.y.get(y * picture.y_stride + x)));
        assert!(samples.eq(luma), "decoded luma differs from the reconstruction at pts {pts}");
    }
}
