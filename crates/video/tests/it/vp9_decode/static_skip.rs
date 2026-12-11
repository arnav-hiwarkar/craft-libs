//! Static-block skip in the VP9 encoder: blocks whose source is unchanged since the reference
//! frame are copied from it. Every clip is decoded by our own VP9 decoder and compared with the
//! encoder's reconstruction; clips are generated here.

use craft_video::vp9::{EncoderConfig, Vp9Encoder, decode::Decoder};

const W: usize = 192;
const H: usize = 128;
const LUMA: u64 = (W * H) as u64;
const SQUARE: usize = 32;
/// Square positions (luma, 16-aligned so each square covers whole 16×16 blocks).
const A: (usize, usize) = (32, 32);
const B: (usize, usize) = (128, 64);

fn encoder(w: usize, h: usize) -> Vp9Encoder {
    Vp9Encoder::new(EncoderConfig { width: w as u32, height: h as u32, ..Default::default() })
}

/// A textured background with a bright square at `at` (luma), and a tinted square in chroma.
fn square_frame(at: (usize, usize)) -> [Vec<u8>; 3] {
    let inside = |x: usize, y: usize, s: usize| x >= at.0 / s && x < (at.0 + SQUARE) / s && y >= at.1 / s && y < (at.1 + SQUARE) / s;
    let y = (0..W * H)
        .map(|i| {
            let (x, y) = (i % W, i / W);
            if inside(x, y, 1) { 200 + (x % 8) as u8 * 6 } else { 40 + ((x + y) / 4) as u8 + ((x / 4 + y / 4) % 2) as u8 * 6 }
        })
        .collect();
    let chroma = |tint: u8| (0..(W / 2) * (H / 2)).map(|i| if inside(i % (W / 2), i / (W / 2), 2) { tint } else { 128 }).collect();
    [y, chroma(90), chroma(170)]
}

/// Deterministic xorshift noise: every sample changes between seeds, like sensor noise.
fn noise(len: usize, seed: u64) -> Vec<u8> {
    let mut s = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
    (0..len)
        .map(|_| {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            (s >> 24) as u8
        })
        .collect()
}

fn noise_frame(w: usize, h: usize, seed: u64) -> [Vec<u8>; 3] {
    let c = w.div_ceil(2) * h.div_ceil(2);
    [noise(w * h, seed), noise(c, seed + 1000), noise(c, seed + 2000)]
}

/// The left `held_w` luma columns (and the matching chroma) from `held`, the rest from `moving`.
fn splice(held: &[Vec<u8>; 3], moving: &[Vec<u8>; 3], w: usize, held_w: usize) -> [Vec<u8>; 3] {
    std::array::from_fn(|p| {
        let (pw, hw) = if p == 0 { (w, held_w) } else { (w.div_ceil(2), held_w / 2) };
        held[p].iter().zip(&moving[p]).enumerate().map(|(i, (a, b))| if i % pw < hw { *a } else { *b }).collect()
    })
}

/// Encodes one frame, checks that the decoder reproduces the encoder's reconstruction exactly,
/// and returns the decoded planes and the luma samples coded as static skips in this frame.
fn code_and_check(enc: &mut Vp9Encoder, dec: &mut Decoder, frame: &[Vec<u8>; 3], i: usize) -> ([Vec<u8>; 3], u64, Vec<u8>) {
    let before = enc.static_skipped_samples();
    let coded = enc.encode_frame(&frame[0], &frame[1], &frame[2], false);
    assert!(!coded.is_empty(), "frame {i} coded");
    let pictures = dec.decode(&coded.data, i as i64).expect("decode");
    let [picture] = pictures.as_slice() else { panic!("one picture per frame, got {} at frame {i}", pictures.len()) };
    let recon = enc.reconstruction().expect("reconstruction");
    let decoded: [Vec<u8>; 3] = std::array::from_fn(|p| [&picture.y, &picture.u, &picture.v][p].as_u8().expect("8-bit").to_vec());
    for (p, (got, want)) in decoded.iter().zip(&recon).enumerate() {
        assert_eq!(got.len(), want.len(), "frame {i} plane {p}");
        assert_eq!(got.iter().zip(want).position(|(a, b)| a != b), None, "first mismatch at frame {i} plane {p}");
    }
    (decoded, enc.static_skipped_samples() - before, coded.data)
}

/// Mean absolute luma difference over the square at `at`.
fn mad(a: &[u8], b: &[u8], at: (usize, usize)) -> f64 {
    let mut s = 0u64;
    for y in at.1..at.1 + SQUARE {
        for x in at.0..at.0 + SQUARE {
            s += a[y * W + x].abs_diff(b[y * W + x]) as u64;
        }
    }
    s as f64 / (SQUARE * SQUARE) as f64
}

#[test]
fn a_changed_block_is_coded_again_and_a_stale_frame_is_never_reused() {
    let (fa, fb) = (square_frame(A), square_frame(B));
    // Held, changed, held again, changed back: the last frame must not reuse frame 1's source.
    let clip = [&fa, &fa, &fb, &fb, &fa];
    let mut enc = encoder(W, H);
    let mut dec = Decoder::with_threads(1);
    for (i, frame) in clip.into_iter().enumerate() {
        let (decoded, reused, _) = code_and_check(&mut enc, &mut dec, frame, i);
        let changed = i > 0 && !std::ptr::eq(frame, clip[i - 1]);
        match i {
            0 => assert_eq!(reused, 0, "a key frame reuses nothing"),
            _ if changed => {
                assert!(reused > 0, "frame {i}: the background is unchanged");
                assert!(reused <= LUMA - 2 * (SQUARE * SQUARE) as u64, "frame {i}: both squares changed, reused {reused}");
            }
            _ => assert_eq!(reused, LUMA, "frame {i}: an identical frame is reused whole"),
        }
        let other = if std::ptr::eq(frame, &fa) { &fb } else { &fa };
        for at in [A, B] {
            let err = mad(&decoded[0], &frame[0], at);
            let stale = mad(&frame[0], &other[0], at);
            assert!(err * 4.0 < stale, "frame {i} square {at:?}: error {err} against stale content {stale}");
        }
    }
}

#[test]
fn a_clip_where_every_block_changes_codes_the_same_bytes_either_way() {
    let frames: Vec<_> = (0..4).map(|s| noise_frame(W, H, s)).collect();
    let mut on = encoder(W, H);
    let mut off = encoder(W, H);
    off.set_static_skip(false);
    let mut dec = Decoder::with_threads(1);
    for (i, frame) in frames.iter().enumerate() {
        let (_, reused, bytes) = code_and_check(&mut on, &mut dec, frame, i);
        assert_eq!(reused, 0, "frame {i}: nothing is static");
        let plain = off.encode_frame(&frame[0], &frame[1], &frame[2], false);
        assert!(bytes == plain.data, "frame {i} changed with static skip on");
    }
    assert_eq!(off.static_skipped_samples(), 0);
}

#[test]
fn a_half_static_noisy_clip_decodes_to_the_reconstruction() {
    let held = noise_frame(W, H, 7);
    for target_kbps in [None, Some(400)] {
        let mut enc = Vp9Encoder::new(EncoderConfig { width: W as u32, height: H as u32, target_kbps, ..Default::default() });
        let mut dec = Decoder::with_threads(1);
        for i in 0..5 {
            let frame = splice(&held, &noise_frame(W, H, 100 + i as u64), W, W / 2);
            let (_, reused, _) = code_and_check(&mut enc, &mut dec, &frame, i);
            if i == 0 {
                assert_eq!(reused, 0);
            } else {
                assert!(reused > 0 && reused <= LUMA / 2, "{target_kbps:?} frame {i}: reused {reused} of the held half {}", LUMA / 2);
            }
        }
    }
}

#[cfg(feature = "threads")]
#[test]
fn static_skip_bytes_are_independent_of_worker_count() {
    // 512 samples wide: two tile columns.
    let (w, h) = (512, 64);
    let held = noise_frame(w, h, 3);
    let clip = [held.clone(), held.clone(), splice(&held, &noise_frame(w, h, 4), w, 256), noise_frame(w, h, 5)];
    let encode = |workers| {
        let pool = rayon::ThreadPoolBuilder::new().num_threads(workers).build().expect("VP9 test pool");
        pool.install(|| {
            let mut enc = encoder(w, h);
            let bytes: Vec<_> = clip.iter().map(|f| enc.encode_frame(&f[0], &f[1], &f[2], false).data).collect();
            (bytes, enc.static_skipped_samples())
        })
    };
    let (single, reused) = encode(1);
    assert!(reused > 0, "held frames reuse blocks");
    for workers in [2, 8] {
        let (bytes, n) = encode(workers);
        assert_eq!(n, reused, "{workers} workers");
        for (i, (a, b)) in single.iter().zip(&bytes).enumerate() {
            assert!(a == b, "frame {i} changed with {workers} workers");
        }
    }
}
