//! VP9 bitrate mode: key frames stay within a few frame budgets and inter frames are not starved
//! after them (B58). The budgets are set from the size of a constant-quality first frame, so the
//! relations hold whatever the clip costs.
use craft_video::vp9::{EncodedFrame, EncoderConfig, Vp9Encoder, decode::Decoder};

const WIDTH: usize = 192;
const HEIGHT: usize = 128;
const FPS: f64 = 30.0;
/// The most a key frame may take: the encoder's cap (4 frame budgets) times the top of the band
/// it re-codes into (1.5).
const KEY_LIMIT: f64 = 6.0;

fn hash(mut v: u32) -> u32 {
    v ^= v >> 16;
    v = v.wrapping_mul(0x7feb_352d);
    v ^= v >> 15;
    v = v.wrapping_mul(0x846c_a68b);
    v ^ (v >> 16)
}

// Original synthetic 4:2:0 clip: a texture moving 2 samples per frame plus fresh grain in every
// frame, so inter frames have residual to spend bits on.
fn source(frame: usize) -> [Vec<u8>; 3] {
    std::array::from_fn(|plane| {
        let (w, h) = if plane == 0 { (WIDTH, HEIGHT) } else { (WIDTH / 2, HEIGHT / 2) };
        (0..w * h)
            .map(|i| {
                let (x, y) = (i % w + frame * 2, i / w);
                let texture = (x * 5 + y * 3 + ((x / 7) ^ (y / 5)) * 29 + plane * 61) as u32;
                let grain = hash(i as u32 ^ (frame as u32 + 1).wrapping_mul(0x9e37_79b9)) % 24;
                (texture + grain) as u8
            })
            .collect()
    })
}

fn config(keyframe_interval: u32, target_kbps: Option<u32>, frame_rate: f64) -> EncoderConfig {
    EncoderConfig { width: WIDTH as u32, height: HEIGHT as u32, keyframe_interval, target_kbps, frame_rate, ..Default::default() }
}

fn encode(cfg: EncoderConfig, frames: usize) -> Vec<EncodedFrame> {
    let mut encoder = Vp9Encoder::new(cfg);
    let mut decoder = Decoder::with_threads(1);
    (0..frames)
        .map(|i| {
            let [y, u, v] = source(i);
            let frame = encoder.encode_frame(&y, &u, &v, false);
            assert!(!frame.is_empty(), "frame {i} coded nothing");
            // A re-coded key frame must leave the encoder on the trial it emitted.
            let pictures = decoder.decode(&frame.data, i as i64).expect("decode");
            let [picture] = pictures.as_slice() else { panic!("frame {i}: {} pictures", pictures.len()) };
            let recon = encoder.reconstruction().expect("reconstruction");
            for (plane, (decoded, expected)) in [&picture.y, &picture.u, &picture.v].into_iter().zip(&recon).enumerate() {
                assert!(decoded.as_u8().expect("8-bit") == expected.as_slice(), "frame {i}, plane {plane}: decoder and encoder differ");
            }
            frame
        })
        .collect()
}

fn bits(frame: &EncodedFrame) -> f64 {
    frame.data.len() as f64 * 8.0
}

/// A bitrate whose mean frame budget is `1 / parts` of the constant-quality first frame, and that
/// budget in bits.
fn budget(parts: f64) -> (u32, f64) {
    let first = bits(&encode(config(60, None, FPS), 1)[0]);
    let kbps = (first / parts * FPS / 1000.0).round().max(1.0) as u32;
    (kbps, kbps as f64 * 1000.0 / FPS)
}

/// Uncapped, the first frame is coded at the quality's q index whatever the budget: here 12
/// frame budgets, twice the limit.
#[test]
fn vp9_bitrate_first_key_frame_stays_within_its_cap() {
    let (kbps, per_frame) = budget(12.0);
    let frames = encode(config(60, Some(kbps), FPS), 30);
    let sizes: Vec<f64> = frames.iter().map(bits).collect();
    assert!(frames[0].key && frames[1..].iter().all(|f| !f.key));
    assert!(sizes[0] <= KEY_LIMIT * per_frame, "key frame {} bits, frame budget {per_frame}: {sizes:?}", sizes[0]);
    let inter_mean = sizes[1..].iter().sum::<f64>() / (sizes.len() - 1) as f64;
    assert!(inter_mean >= 0.5 * per_frame, "inter frames starved: mean {inter_mean} bits, budget {per_frame}: {sizes:?}");
    let total = sizes.iter().sum::<f64>() / (per_frame * sizes.len() as f64);
    assert!((0.5..=1.5).contains(&total), "{total:.2} x the budget: {sizes:?}");
}

/// A key frame every 2 frames (the first frame of every short segment): every key frame stays
/// within the cap, inter frames keep a share, and the total stays near the target.
#[test]
fn vp9_bitrate_keyint_2_keeps_key_and_inter_in_band() {
    let (kbps, per_frame) = budget(8.0);
    let frames = encode(config(2, Some(kbps), FPS), 24);
    let sizes: Vec<f64> = frames.iter().map(bits).collect();
    let (keys, inters): (Vec<_>, Vec<_>) = frames.iter().partition(|f| f.key);
    assert_eq!((keys.len(), inters.len()), (12, 12));
    for key in &keys {
        assert!(bits(key) <= KEY_LIMIT * per_frame, "key frame {} bits, frame budget {per_frame}: {sizes:?}", bits(key));
    }
    let inter_mean = inters.iter().map(|f| f.data.len() as f64 * 8.0).sum::<f64>() / inters.len() as f64;
    assert!(inter_mean >= 0.25 * per_frame, "inter frames starved: mean {inter_mean} bits, budget {per_frame}: {sizes:?}");
    let total = sizes.iter().sum::<f64>() / (per_frame * sizes.len() as f64);
    assert!((0.5..=1.5).contains(&total), "{total:.2} x the budget: {sizes:?}");
}

/// Constant quality uses no rate control: the frame rate (a rate control input) changes nothing
/// and every frame keeps the quality's q index.
#[test]
fn vp9_constant_quality_ignores_rate_control() {
    let a = encode(config(3, None, FPS), 4);
    let b = encode(config(3, None, 7.0), 4);
    for (i, (a, b)) in a.iter().zip(&b).enumerate() {
        assert!(a.data == b.data, "frame {i} changed with the frame rate");
        assert_eq!(a.key, i % 3 == 0, "frame {i}");
    }
    assert!(a.iter().all(|f| f.q_idx == a[0].q_idx));
}
