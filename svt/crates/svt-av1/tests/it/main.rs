//! Encodes synthetic clips with SVT-AV1 and decodes them with craft-video's AV1 decoder.

use craft_svt_av1::{BitDepth, Config, Encoder, Frame, Packet, Planes, RateControl, SvtError};
use craft_video::av1::decode::{Decoder, Picture};
use std::sync::{Mutex, MutexGuard};

const W: u32 = 128;
const H: u32 = 96;
const FRAMES: usize = 8;

/// Only one encoder may be open per process, and the tests share one process: each test that
/// opens one holds this first.
fn one_encoder() -> MutexGuard<'static, ()> {
    static ONE: Mutex<()> = Mutex::new(());
    ONE.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// A moving diagonal gradient with `max` as the largest sample value.
fn plane(w: u32, h: u32, t: usize, max: u16) -> Vec<u16> {
    let span = u32::from(max);
    (0..h).flat_map(|y| (0..w).map(move |x| ((x * 2 + y + t as u32 * 3) % (span / 2) + span / 4) as u16)).collect()
}

/// Tightly packed Y, U, V planes of a `w`x`h` 4:2:0 clip.
fn clip(w: u32, h: u32, max: u16) -> Vec<[Vec<u16>; 3]> {
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    (0..FRAMES).map(|t| [plane(w, h, t, max), plane(cw, ch, t + 7, max), plane(cw, ch, t + 13, max)]).collect()
}

/// `tight` rows of `w` samples re-laid with `pad` extra samples per row; the last row stops at its
/// last sample, as a cropped view of a bigger buffer would.
fn with_stride(tight: &[u16], w: u32, pad: u32) -> Vec<u16> {
    let mut out: Vec<u16> = tight.chunks(w as usize).flat_map(|row| row.iter().copied().chain(std::iter::repeat_n(0, pad as usize))).collect();
    out.truncate(out.len() - pad as usize);
    out
}

/// Encodes `frames` with every row padded by `pad` samples.
fn encode(config: &Config, frames: &[[Vec<u16>; 3]], pad: u32) -> (Vec<u8>, Vec<Packet>) {
    let (w, cw) = (config.width, config.width.div_ceil(2));
    let mut encoder = Encoder::open(config).expect("open");
    let mut packets = Vec::new();
    for (t, f) in frames.iter().enumerate() {
        let wide = [with_stride(&f[0], w, pad), with_stride(&f[1], cw, pad), with_stride(&f[2], cw, pad)];
        let eight: Vec<Vec<u8>> = wide.iter().map(|p| p.iter().map(|&s| s as u8).collect()).collect();
        let planes = match config.bit_depth {
            BitDepth::Ten => Planes::Ten([&wide[0], &wide[1], &wide[2]]),
            _ => Planes::Eight([&eight[0], &eight[1], &eight[2]]),
        };
        let frame = Frame { planes, strides: [w + pad, cw + pad, cw + pad], pts: t as i64 };
        encoder.send(&frame, false).expect("send");
        while let Some(p) = encoder.receive().expect("receive") {
            packets.push(p);
        }
    }
    encoder.flush().expect("flush");
    encoder.flush().expect("a second flush is harmless");
    while let Some(p) = encoder.receive().expect("receive after flush") {
        packets.push(p);
    }
    assert!(encoder.receive().expect("receive at end").is_none(), "the end of the stream stays ended");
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

fn round_trip(config: &Config, pad: u32) {
    let _one = one_encoder();
    let max = if config.bit_depth == BitDepth::Ten { 1023 } else { 255 };
    let frames = clip(config.width, config.height, max);
    let (header, packets) = encode(config, &frames, pad);
    assert!(!header.is_empty(), "the encoder gives a sequence header");
    assert!(packets.first().is_some_and(|p| p.key), "the first packet is a key frame");

    let pictures = decode(&header, &packets);
    assert_eq!(pictures.len(), FRAMES, "every sent picture comes back");
    for (t, picture) in pictures.iter().enumerate() {
        assert_eq!((picture.width, picture.height), (config.width, config.height));
        assert_eq!(u16::from(picture.bit_depth), if max > 255 { 10 } else { 8 });
        let quality = psnr(&picture.planes[0], &frames[t][0], max);
        assert!(quality > 30.0, "frame {t} luma PSNR {quality:.1} dB is too low");
    }
}

fn fast(width: u32, height: u32, bit_depth: BitDepth) -> Config {
    let mut config = Config::new(width, height, (25, 1));
    config.bit_depth = bit_depth;
    config.preset = 12;
    config.rate_control = RateControl::Crf(20);
    config
}

#[test]
fn eight_bit_clip_decodes_back() {
    round_trip(&fast(W, H, BitDepth::Eight), 0);
}

#[test]
fn odd_size_with_padded_rows_decodes_back() {
    round_trip(&fast(66, 34, BitDepth::Eight), 5);
}

#[test]
fn wide_chroma_with_odd_rows_and_padded_rows_decodes_back() {
    // 64-wide luma and 32-wide chroma with 33 rows: the stride-advance copy kernels step one stride
    // past the last row.
    round_trip(&fast(64, 66, BitDepth::Eight), 7);
}

#[test]
fn vbr_clip_decodes_back() {
    let mut config = fast(W, H, BitDepth::Eight);
    config.rate_control = RateControl::Vbr { kbps: 2000 };
    round_trip(&config, 0);
}

#[test]
fn ten_bit_clip_decodes_back() {
    round_trip(&fast(W, H, BitDepth::Ten), 3);
}

#[test]
fn a_second_encoder_opens_only_after_the_first_is_dropped() {
    let _one = one_encoder();
    for _ in 0..3 {
        let a = Encoder::open(&fast(W, H, BitDepth::Eight)).expect("open");
        // A config the library would refuse: `Busy` proves the open stopped before any native call.
        let competing = std::thread::spawn(|| Encoder::open(&refused())).join().expect("thread");
        assert!(matches!(competing, Err(SvtError::Busy)), "a second open on another thread while one exists");
        drop(a);
        drop(Encoder::open(&fast(W, H, BitDepth::Ten)).expect("open once the first is dropped"));
    }
}

/// Passes this crate's checks; the library refuses it in `svt_av1_enc_set_parameter`, since the
/// identity matrix needs 4:4:4.
fn refused() -> Config {
    let mut config = fast(W, H, BitDepth::Eight);
    config.colour.matrix = 0;
    config
}

#[test]
fn a_failed_native_setup_leaves_the_slot_free() {
    let _one = one_encoder();
    let err = Encoder::open(&refused()).err().expect("the library refuses identity-matrix 4:2:0");
    assert!(matches!(err, SvtError::Library { call: "svt_av1_enc_set_parameter", .. }), "{err:?}");
    drop(Encoder::open(&fast(W, H, BitDepth::Eight)).expect("open after a refused open"));
}

/// The panic payload that marks an unwind after the picture was sent.
struct QueuedPicture;

#[test]
fn an_encoder_dropped_by_a_panic_leaves_the_slot_free() {
    let _one = one_encoder();
    let unwound = std::panic::catch_unwind(|| {
        let mut encoder = Encoder::open(&fast(W, H, BitDepth::Eight)).expect("open");
        let eight: Vec<Vec<u8>> = clip(W, H, 255)[0].iter().map(|p| p.iter().map(|&s| s as u8).collect()).collect();
        let frame = Frame { planes: Planes::Eight([&eight[0], &eight[1], &eight[2]]), strides: [W, W / 2, W / 2], pts: 0 };
        encoder.send(&frame, false).expect("send");
        std::panic::panic_any(QueuedPicture);
    });
    let payload = unwound.err().expect("the closure unwinds");
    assert!(payload.is::<QueuedPicture>(), "unwound from the deliberate panic, after the picture was sent");
    drop(Encoder::open(&fast(W, H, BitDepth::Eight)).expect("open after the panic"));
}

#[test]
fn forced_key_frame_lands_where_asked() {
    let mut config = Config::new(W, H, (25, 1));
    config.preset = 12;
    config.force_keys = true;
    let _one = one_encoder();
    let mut encoder = Encoder::open(&config).expect("open");
    let frames = clip(W, H, 255);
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
    let _one = one_encoder();
    let mut encoder = Encoder::open(&config).expect("open");
    let y = vec![0u8; (W * H) as usize - 1];
    let c = vec![128u8; (W * H / 4) as usize];
    let short = Frame { planes: Planes::Eight([&y, &c, &c]), strides: [W, W / 2, W / 2], pts: 0 };
    assert!(matches!(encoder.send(&short, false), Err(SvtError::InvalidFrame(_))));

    let full = vec![0u8; (W * H) as usize];
    let narrow = Frame { planes: Planes::Eight([&full, &c, &c]), strides: [W - 1, W / 2, W / 2], pts: 0 };
    assert!(matches!(encoder.send(&narrow, false), Err(SvtError::InvalidFrame(_))));

    let short_chroma = vec![128u8; (W * H / 4) as usize - 1];
    let frame = Frame { planes: Planes::Eight([&full, &c, &short_chroma]), strides: [W, W / 2, W / 2], pts: 0 };
    assert!(matches!(encoder.send(&frame, false), Err(SvtError::InvalidFrame(_))), "short chroma plane");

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
    let mut c = base.clone();
    c.rate_control = RateControl::Vbr { kbps: u32::MAX };
    cases.push(c);
    let mut c = base.clone();
    c.rate = (u32::MAX, 1);
    cases.push(c);
    let mut c = base.clone();
    c.rate = (1, u32::MAX);
    cases.push(c);
    // 16-wide chroma with an odd row count (see Config::validate).
    let mut c = base.clone();
    (c.width, c.height) = (32, 66);
    cases.push(c);
    for c in cases {
        assert!(matches!(Encoder::open(&c), Err(SvtError::InvalidConfig(_))), "{c:?}");
    }
}
