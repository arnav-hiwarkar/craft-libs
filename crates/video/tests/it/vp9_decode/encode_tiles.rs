use craft_video::vp9::{EncoderConfig, Vp9Encoder, decode::Decoder};

const WIDTH: usize = 1909;
const HEIGHT: usize = 73;
const FRAMES: usize = 3;

// Original synthetic 4:2:0 clip. The texture translates across tile edges between frames.
// The width yields at least four tile columns and leaves a partial superblock at the right.
fn source(frame: usize) -> [Vec<u8>; 3] {
    std::array::from_fn(|plane| {
        let (w, h) = if plane == 0 { (WIDTH, HEIGHT) } else { (WIDTH.div_ceil(2), HEIGHT.div_ceil(2)) };
        (0..w * h)
            .map(|i| {
                let x = (i % w + frame * if plane == 0 { 6 } else { 3 }) % w;
                let y = i / w;
                (x * 3 + y * 7 + (x / 11 + y / 9) * 23 + plane * 53) as u8
            })
            .collect()
    })
}

fn encoder() -> Vp9Encoder {
    Vp9Encoder::new(EncoderConfig { width: WIDTH as u32, height: HEIGHT as u32, ..Default::default() })
}

#[test]
fn tiled_vp9_reconstructs_decoded_key_and_inter_frames() {
    let mut encoder = encoder();
    let mut decoder = Decoder::with_threads(1);
    for i in 0..FRAMES {
        let [y, u, v] = source(i);
        let encoded = encoder.encode_frame(&y, &u, &v, false);
        let pictures = decoder.decode(&encoded.data, i as i64).expect("decode tiled frame");
        let [picture] = pictures.as_slice() else {
            panic!("expected one decoded picture at frame {i}, got {}", pictures.len());
        };
        assert_eq!(picture.key, i == 0);
        assert!(decoder.stats().max_tile_cols >= 4, "clip must exercise multiple tile boundaries");

        let recon = encoder.reconstruction().expect("encoder reconstruction");
        for (plane, (decoded, expected)) in [&picture.y, &picture.u, &picture.v].into_iter().zip(&recon).enumerate() {
            let decoded = decoded.as_u8().expect("profile 0 samples");
            assert_eq!(decoded.len(), expected.len(), "frame {i}, plane {plane}");
            let mismatch = decoded.iter().zip(expected).position(|(a, b)| a != b);
            assert_eq!(mismatch, None, "first mismatched sample at frame {i}, plane {plane}");
        }
    }
}

#[cfg(feature = "threads")]
#[test]
fn tiled_vp9_bytes_are_independent_of_worker_count() {
    let encode = |workers| {
        let pool = rayon::ThreadPoolBuilder::new().num_threads(workers).build().expect("VP9 test pool");
        pool.install(|| {
            let mut encoder = encoder();
            (0..FRAMES)
                .map(|i| {
                    let [y, u, v] = source(i);
                    let frame = encoder.encode_frame(&y, &u, &v, false);
                    assert!(!frame.is_empty());
                    frame.data
                })
                .collect::<Vec<_>>()
        })
    };
    let single = encode(1);
    for workers in [2, 8] {
        for (i, (a, b)) in single.iter().zip(encode(workers)).enumerate() {
            assert!(a == &b, "frame {i} changed with {workers} workers");
        }
    }
}
