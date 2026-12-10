//! Encodes synthetic clips with SVT-AV1 and decodes them with craft-video's AV1 decoder.

use craft_svt_av1::{BitDepth, Config, Encoder, Frame, Packet, Planes, RateControl, SvtError};
use craft_video::av1::decode::{Decoder, Picture};

const W: u32 = 128;
const H: u32 = 96;
const FRAMES: usize = 8;

/// A moving diagonal gradient with `max` as the largest sample value.
fn plane(w: u32, h: u32, t: usize, max: u16) -> Vec<u16> {
    let span = u32::from(max);
    (0..h).flat_map(|y| (0..w).map(move |x| ((x * 2 + y + t as u32 * 3) % (span / 2) + span / 4) as u16)).collect()
}

fn clip(max: u16) -> Vec<[Vec<u16>; 3]> {
    (0..FRAMES).map(|t| [plane(W, H, t, max), plane(W / 2, H / 2, t + 7, max), plane(W / 2, H / 2, t + 13, max)]).collect()
}

fn encode(config: &Config, frames: &[[Vec<u16>; 3]]) -> (Vec<u8>, Vec<Packet>) {
    let mut encoder = Encoder::open(config).expect("open");
    let mut packets = Vec::new();
    for (t, f) in frames.iter().enumerate() {
        let eight: Vec<Vec<u8>> = f.iter().map(|p| p.iter().map(|&s| s as u8).collect()).collect();
        let planes = match config.bit_depth {
            BitDepth::Ten => Planes::Ten([&f[0], &f[1], &f[2]]),
            _ => Planes::Eight([&eight[0], &eight[1], &eight[2]]),
        };
        let frame = Frame { planes, strides: [W, W / 2, W / 2], pts: t as i64 };
        encoder.send(&frame, false).expect("send");
        while let Some(p) = encoder.receive().expect("receive") {
            packets.push(p);
        }
    }
    encoder.flush().expect("flush");
    while let Some(p) = encoder.receive().expect("receive after flush") {
        packets.push(p);
    }
    (encoder.sequence_header().to_vec(), packets)
}

fn decode(header: &[u8], packets: &[Packet]) -> Vec<Picture> {
    let mut decoder = Decoder::new();
    let mut pictures = decoder.decode(header).expect("sequence header");
    for p in packets {
        pictures.extend(decoder.decode_pts(&p.data, p.pts).expect("decode"));
    }
    pictures.extend(decoder.flush_result().expect("flush"));
    pictures
}

fn psnr(a: &[u16], b: &[u16], max: u16) -> f64 {
    let mse = a.iter().zip(b).map(|(&x, &y)| (f64::from(x) - f64::from(y)).powi(2)).sum::<f64>() / a.len() as f64;
    10.0 * (f64::from(max).powi(2) / mse.max(1e-9)).log10()
}

fn round_trip(bit_depth: BitDepth, max: u16) {
    let mut config = Config::new(W, H, (25, 1));
    config.bit_depth = bit_depth;
    config.preset = 12;
    config.rate_control = RateControl::Crf(20);
    let frames = clip(max);
    let (header, packets) = encode(&config, &frames);
    assert!(!header.is_empty(), "the encoder gives a sequence header");
    assert!(packets.first().is_some_and(|p| p.key), "the first packet is a key frame");

    let pictures = decode(&header, &packets);
    assert_eq!(pictures.len(), FRAMES, "every sent picture comes back");
    for (t, picture) in pictures.iter().enumerate() {
        assert_eq!((picture.width, picture.height), (W, H));
        assert_eq!(u16::from(picture.bit_depth), if max > 255 { 10 } else { 8 });
        let quality = psnr(&picture.planes[0], &frames[t][0], max);
        assert!(quality > 30.0, "frame {t} luma PSNR {quality:.1} dB is too low");
    }
}

#[test]
fn eight_bit_clip_decodes_back() {
    round_trip(BitDepth::Eight, 255);
}

#[test]
fn ten_bit_clip_decodes_back() {
    round_trip(BitDepth::Ten, 1023);
}

#[test]
fn forced_key_frame_lands_where_asked() {
    let mut config = Config::new(W, H, (25, 1));
    config.preset = 12;
    config.force_keys = true;
    let mut encoder = Encoder::open(&config).expect("open");
    let frames = clip(255);
    let mut packets = Vec::new();
    for (t, f) in frames.iter().enumerate() {
        let eight: Vec<Vec<u8>> = f.iter().map(|p| p.iter().map(|&s| s as u8).collect()).collect();
        let frame = Frame { planes: Planes::Eight([&eight[0], &eight[1], &eight[2]]), strides: [W, W / 2, W / 2], pts: t as i64 };
        encoder.send(&frame, t == 5).expect("send");
    }
    encoder.flush().expect("flush");
    while let Some(p) = encoder.receive().expect("receive") {
        packets.push(p);
    }
    assert!(packets.iter().any(|p| p.pts == 5 && p.key), "picture 5 is a key frame");
}

#[test]
fn bad_input_is_refused_before_the_library_sees_it() {
    let config = Config::new(W, H, (25, 1));
    let mut encoder = Encoder::open(&config).expect("open");
    let y = vec![0u8; (W * H) as usize - 1];
    let c = vec![128u8; (W * H / 4) as usize];
    let short = Frame { planes: Planes::Eight([&y, &c, &c]), strides: [W, W / 2, W / 2], pts: 0 };
    assert!(matches!(encoder.send(&short, false), Err(SvtError::InvalidFrame(_))));

    let full = vec![0u8; (W * H) as usize];
    let narrow = Frame { planes: Planes::Eight([&full, &c, &c]), strides: [W - 1, W / 2, W / 2], pts: 0 };
    assert!(matches!(encoder.send(&narrow, false), Err(SvtError::InvalidFrame(_))));

    let ten = vec![0u16; (W * H) as usize];
    let wrong_depth = Frame { planes: Planes::Ten([&ten, &ten, &ten]), strides: [W, W / 2, W / 2], pts: 0 };
    assert!(matches!(encoder.send(&wrong_depth, false), Err(SvtError::InvalidFrame(_))));

    let ok = Frame { planes: Planes::Eight([&full, &c, &c]), strides: [W, W / 2, W / 2], pts: 0 };
    assert!(matches!(encoder.send(&ok, true), Err(SvtError::InvalidFrame(_))), "force_key without force_keys");
    encoder.send(&ok, false).expect("a valid picture is still accepted");
    encoder.flush().expect("flush");
    while encoder.receive().expect("receive").is_some() {}
    assert!(matches!(encoder.send(&ok, false), Err(SvtError::State(_))), "send after flush");
}

#[test]
fn invalid_configs_are_refused() {
    let base = Config::new(W, H, (25, 1));
    let mut cases = Vec::new();
    let mut c = base.clone();
    c.width = 0;
    cases.push(c);
    let mut c = base.clone();
    c.rate = (25, 0);
    cases.push(c);
    let mut c = base.clone();
    c.preset = 14;
    cases.push(c);
    let mut c = base.clone();
    c.rate_control = RateControl::Crf(64);
    cases.push(c);
    let mut c = base.clone();
    c.rate_control = RateControl::Vbr { kbps: 500 };
    c.force_keys = true;
    cases.push(c);
    for c in cases {
        assert!(matches!(Encoder::open(&c), Err(SvtError::InvalidConfig(_))), "{c:?}");
    }
}
