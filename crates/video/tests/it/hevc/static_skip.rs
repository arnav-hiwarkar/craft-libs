//! Static-block reuse in the HEVC encoder: a block whose source equals the previous picture's is
//! coded as a zero-motion skip. Checked against craft-video's own HEVC decoder.

use craft_video::hevc::decode::Decoder;
use craft_video::hevc::{Encoder, EncoderConfig, Frame, RateControl};

const W: usize = 128;
const H: usize = 128;

/// One 8-bit 4:2:0 picture, `[Y, Cb, Cr]` with strides `W` and `W / 2`.
type Planes = [Vec<u16>; 3];

struct Run {
    packets: Vec<Vec<u8>>,
    recons: Vec<Planes>,
    /// Luma samples reused after each picture (cumulative).
    skipped: Vec<u64>,
    hvcc: Vec<u8>,
}

fn encode(cfg: EncoderConfig, pics: &[Planes]) -> Run {
    encode_with(cfg, true, pics)
}

fn encode_with(cfg: EncoderConfig, static_skip: bool, pics: &[Planes]) -> Run {
    let mut enc = Encoder::new(cfg).unwrap();
    enc.set_static_skip(static_skip);
    let mut run = Run { packets: Vec::new(), recons: Vec::new(), skipped: Vec::new(), hvcc: enc.hvcc() };
    for p in pics {
        let packet = enc.encode(&Frame { y: &p[0], u: &p[1], v: &p[2], y_stride: W, uv_stride: W / 2 }).unwrap();
        run.packets.push(packet.data);
        run.recons.push(enc.last_reconstruction().unwrap().clone());
        run.skipped.push(enc.static_skipped_samples());
    }
    run
}

fn cfg(rate: RateControl) -> EncoderConfig {
    let mut c = EncoderConfig::new(W as u32, H as u32, 30, 1);
    c.rate = rate;
    c
}

/// Decodes the run and asserts every picture equals the encoder's reconstruction; returns the
/// decoded pictures.
fn decode_matches_reconstruction(run: &Run) -> Vec<Planes> {
    let mut dec = Decoder::from_hvcc(&run.hvcc).unwrap();
    let mut pics = Vec::new();
    for (i, p) in run.packets.iter().enumerate() {
        pics.extend(dec.decode(p, i as i64).unwrap());
    }
    pics.extend(dec.flush());
    assert_eq!(pics.len(), run.packets.len(), "decoded picture count");
    let mut out = Vec::new();
    for (i, pic) in pics.iter().enumerate() {
        assert_eq!(pic.pts, i as i64);
        let mut planes: Planes = Default::default();
        for (c, plane) in [&pic.y, &pic.u, &pic.v].into_iter().enumerate() {
            let (pw, ph, stride) = if c == 0 { (W, H, pic.y_stride) } else { (W / 2, H / 2, pic.uv_stride) };
            planes[c] = (0..ph).flat_map(|y| (0..pw).map(move |x| plane.get(y * stride + x))).collect();
        }
        assert!(planes == run.recons[i], "picture {i} decodes to something other than the encoder's reconstruction");
        out.push(planes);
    }
    out
}

/// Textured background with a 32x32 textured square whose top-left corner is at (sx, sy).
fn scene(sx: usize, sy: usize) -> Planes {
    let mut p: Planes = [vec![0; W * H], vec![0; W * H / 4], vec![0; W * H / 4]];
    for y in 0..H {
        for x in 0..W {
            let inside = (sx..sx + 32).contains(&x) && (sy..sy + 32).contains(&y);
            p[0][y * W + x] = if inside { 200 + ((x - sx) * 3 + (y - sy) * 5) as u16 % 40 } else { 40 + ((x * 7 + y * 13) ^ (x * y)) as u16 % 120 };
        }
    }
    for y in 0..H / 2 {
        for x in 0..W / 2 {
            let inside = (sx / 2..sx / 2 + 16).contains(&x) && (sy / 2..sy / 2 + 16).contains(&y);
            p[1][y * W / 2 + x] = if inside { 90 } else { 110 + ((x + y) % 16) as u16 };
            p[2][y * W / 2 + x] = if inside { 170 } else { 130 + ((x * 3 + y) % 16) as u16 };
        }
    }
    p
}

/// Mean absolute luma difference over the 32x32 block at (x0, y0).
fn block_mad(a: &[u16], b: &[u16], x0: usize, y0: usize) -> f64 {
    let sum: u64 = (y0..y0 + 32).flat_map(|y| (x0..x0 + 32).map(move |x| y * W + x)).map(|i| (a[i] as i64 - b[i] as i64).unsigned_abs()).sum();
    sum as f64 / (32.0 * 32.0)
}

/// A block whose content changes between pictures is coded from its new source, not reused,
/// while the unchanged rest of the picture is.
#[test]
fn a_changed_block_is_coded_again_and_the_rest_is_reused() {
    // The square moves from (16, 16) to (80, 80): both places change, the rest does not.
    let pics = [scene(16, 16), scene(80, 80), scene(80, 80)];
    let run = encode(cfg(RateControl::ConstantQp(22)), &pics);
    let decoded = decode_matches_reconstruction(&run);
    let total = (W * H) as u64;
    let second = run.skipped[1] - run.skipped[0];
    assert_eq!(run.skipped[0], 0, "an IDR picture reuses nothing");
    assert!(second > 0, "the unchanged background was not reused");
    assert!(second <= total - 2 * 32 * 32, "a changed block was reused ({second} of {total} samples)");
    // Where the square arrived and where it left, the picture shows the new content.
    for (x, y) in [(80, 80), (16, 16)] {
        let to_new = block_mad(&decoded[1][0], &pics[1][0], x, y);
        let to_old = block_mad(&decoded[1][0], &pics[0][0], x, y);
        assert!(to_new < 10.0 && to_new < to_old / 4.0, "block at ({x}, {y}): {to_new:.2} from the new content, {to_old:.2} from the old");
    }
    // An unchanged picture after the move is reused whole.
    assert_eq!(run.skipped[2] - run.skipped[1], total, "an unchanged picture was not reused whole");
}

/// A clip with a static left half and a right half that changes everywhere every picture decodes,
/// picture by picture, to exactly what the encoder reconstructed, under constant QP and bitrate
/// rate control.
#[test]
fn a_half_static_clip_decodes_to_the_reconstruction() {
    let pics: Vec<Planes> = (0..8)
        .map(|i| {
            let mut p = scene(16, 48);
            for y in 0..H {
                for x in W / 2..W {
                    let (u, v) = (x + 3 * i, y + i);
                    p[0][y * W + x] = 40 + ((u * 7 + v * 13) ^ (u * v)) as u16 % 120;
                }
            }
            for y in 0..H / 2 {
                for x in W / 4..W / 2 {
                    p[1][y * W / 2 + x] = 110 + ((x + y + i) % 16) as u16;
                    p[2][y * W / 2 + x] = 130 + ((x * 3 + y + i) % 16) as u16;
                }
            }
            p
        })
        .collect();
    let half = (W * H / 2) as u64;
    for rate in [RateControl::ConstantQp(28), RateControl::Bitrate { kbps: 300 }] {
        let run = encode(cfg(rate), &pics);
        decode_matches_reconstruction(&run);
        let skipped = run.skipped[pics.len() - 1];
        assert!(skipped > 0, "{rate:?}: the static half was never reused");
        assert!(skipped <= half * (pics.len() as u64 - 1), "{rate:?}: blocks of the changing half were reused");
    }
}

/// Footage-like input where every block changes every picture codes to the same bytes with and
/// without static-block reuse.
#[test]
fn noisy_input_codes_the_same_bytes_without_reuse() {
    let mut state = 0x2545_f491_4f6c_dd1du64;
    let mut noise = |len: usize| -> Vec<u16> {
        (0..len)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                16 + (state % 220) as u16
            })
            .collect()
    };
    let mut pics: Vec<Planes> = Vec::new();
    for _ in 0..4 {
        pics.push([noise(W * H), noise(W * H / 4), noise(W * H / 4)]);
    }
    let on = encode(cfg(RateControl::ConstantQp(28)), &pics);
    let off = encode_with(cfg(RateControl::ConstantQp(28)), false, &pics);
    assert_eq!(on.skipped.last(), Some(&0), "noise was reused");
    assert!(on.packets == off.packets, "static-block reuse changed the bytes of input with no unchanged block");
}
