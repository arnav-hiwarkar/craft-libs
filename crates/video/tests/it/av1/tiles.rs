//! Tiled encoding through the public encoder: pictures past the single-tile limits encode, every
//! frame decodes (crate decoder, and ffmpeg when installed) to the encoder's reconstruction, the
//! tile count reaches the stream, and the bytes do not depend on the number of threads.

use std::process::Command;

use craft_video::av1::decode::Decoder;
use craft_video::av1::{Encoder, EncoderConfig, Frame, RateControl};

/// A synthetic 4:2:0 clip: a smooth background and a textured square that moves `step` samples
/// right and down per frame, its texture moving with it (so no block of it is static), crossing
/// tile edges.
struct Clip {
    w: usize,
    h: usize,
    bit_depth: u8,
    frames: Vec<[Vec<u16>; 3]>,
}

fn clip(w: usize, h: usize, bit_depth: u8, frames: usize, square: usize, step: usize) -> Clip {
    let shift = bit_depth - 8;
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    // the square starts left of and above the middle, so it moves across the central tile edges
    let (x0, y0) = ((w / 2).saturating_sub(square / 2 + step), (h / 2).saturating_sub(square / 2 + step));
    let frames = (0..frames)
        .map(|i| {
            let (sx, sy) = (x0 + i * step, y0 + i * step);
            let mut y = vec![0u16; w * h];
            for r in 0..h {
                for c in 0..w {
                    let inside = (sx..sx + square).contains(&c) && (sy..sy + square).contains(&r);
                    let v =
                        if inside { 60 + (((r - sy) * 7 + (c - sx) * 13) % 29) as u16 * 5 } else { 40 + ((r + 2 * c) * 160 / (h + 2 * w)) as u16 };
                    y[r * w + c] = v << shift;
                }
            }
            let u = (0..cw * ch).map(|k| (100 + ((k % cw) * 40 / cw) as u16) << shift).collect();
            let v = (0..cw * ch).map(|k| (150 - ((k / cw) * 30 / ch) as u16) << shift).collect();
            [y, u, v]
        })
        .collect();
    Clip { w, h, bit_depth, frames }
}

fn config(c: &Clip, q: u8) -> EncoderConfig {
    let mut cfg = EncoderConfig::new(c.w as u32, c.h as u32, 30, 1);
    cfg.bit_depth = c.bit_depth;
    cfg.rate = RateControl::ConstantQ(q);
    cfg
}

/// Packets and the reconstruction after each frame.
type Run = (Vec<Vec<u8>>, Vec<[Vec<u16>; 3]>);

/// Encodes the clip.
fn encode(c: &Clip, q: u8) -> Run {
    let mut enc = Encoder::new(config(c, q)).unwrap();
    let (mut packets, mut recs) = (Vec::new(), Vec::new());
    for [y, u, v] in &c.frames {
        let frame = Frame { y, u, v, y_stride: c.w, uv_stride: c.w.div_ceil(2) };
        packets.push(enc.encode(&frame).unwrap().data);
        recs.push(enc.last_reconstruction().unwrap());
    }
    (packets, recs)
}

/// Decodes the packets with the crate's decoder, checks every picture equals the encoder's
/// reconstruction, and returns the number of tiles per frame the decoder parsed.
fn decode_matches_reconstruction(packets: &[Vec<u8>], recs: &[[Vec<u16>; 3]]) -> u64 {
    let mut dec = Decoder::with_threads(1);
    let mut pics = Vec::new();
    for p in packets {
        let tu: Vec<u8> = [0x12, 0x00].iter().chain(p).copied().collect();
        pics.extend(dec.decode(&tu).unwrap());
    }
    pics.extend(dec.flush_result().unwrap());
    assert_eq!(pics.len(), recs.len());
    for (i, (pic, rec)) in pics.iter().zip(recs).enumerate() {
        for (p, (decoded, expected)) in pic.planes.iter().zip(rec).enumerate() {
            assert!(decoded == expected, "frame {i} plane {p}: decoded picture differs from the encoder reconstruction");
        }
    }
    let stats = dec.stats();
    assert_eq!(stats.frames, packets.len() as u64);
    stats.tiles / stats.frames
}

/// IVF with one temporal unit (temporal delimiter and the packet) per packet.
fn ivf(w: usize, h: usize, packets: &[Vec<u8>]) -> Vec<u8> {
    let mut v = Vec::new();
    v.extend_from_slice(b"DKIF");
    v.extend_from_slice(&0u16.to_le_bytes());
    v.extend_from_slice(&32u16.to_le_bytes());
    v.extend_from_slice(b"AV01");
    v.extend_from_slice(&(w as u16).to_le_bytes());
    v.extend_from_slice(&(h as u16).to_le_bytes());
    v.extend_from_slice(&30u32.to_le_bytes());
    v.extend_from_slice(&1u32.to_le_bytes());
    v.extend_from_slice(&(packets.len() as u32).to_le_bytes());
    v.extend_from_slice(&0u32.to_le_bytes());
    for (i, p) in packets.iter().enumerate() {
        v.extend_from_slice(&((p.len() + 2) as u32).to_le_bytes());
        v.extend_from_slice(&(i as u64).to_le_bytes());
        v.extend_from_slice(&[0x12, 0x00]);
        v.extend_from_slice(p);
    }
    v
}

/// ffmpeg (the external oracle) decodes the stream to the encoder's reconstructions. Skipped
/// without ffmpeg unless oracles are required.
fn ffmpeg_decodes_to_reconstruction(name: &str, c: &Clip, packets: &[Vec<u8>], recs: &[[Vec<u16>; 3]]) {
    let Some(ff) = craft_media_testkit::ffmpeg() else { return };
    let path = craft_media_testkit::fixture_subdir("av1").join(format!("tiles-{name}-{}.ivf", std::process::id()));
    std::fs::write(&path, ivf(c.w, c.h, packets)).unwrap();
    let pix = if c.bit_depth > 8 { "yuv420p10le" } else { "yuv420p" };
    let out = Command::new(&ff)
        .args(["-hide_banner", "-v", "error", "-xerror", "-i"])
        .arg(&path)
        .args(["-f", "rawvideo", "-pix_fmt", pix, "-"])
        .output()
        .unwrap();
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success(), "ffmpeg failed: {}", String::from_utf8_lossy(&out.stderr));
    let samples: Vec<u16> = if c.bit_depth > 8 {
        out.stdout.as_chunks::<2>().0.iter().map(|b| u16::from_le_bytes(*b)).collect()
    } else {
        out.stdout.iter().map(|&b| b as u16).collect()
    };
    let frame_len: usize = recs[0].iter().map(Vec::len).sum();
    assert_eq!(samples.len(), frame_len * recs.len(), "ffmpeg output size");
    for (i, (got, rec)) in samples.chunks_exact(frame_len).zip(recs).enumerate() {
        let mut at = 0;
        for (p, plane) in rec.iter().enumerate() {
            assert!(got[at..at + plane.len()] == plane[..], "frame {i} plane {p}: ffmpeg's picture differs from the encoder reconstruction");
            at += plane.len();
        }
    }
}

/// 8K UHD, rejected while the encoder had one tile, encodes through the plain encoder in at least
/// four tiles; a key and an inter frame decode to the reconstruction.
#[test]
fn eight_k_encodes_in_tiles_and_decodes_to_the_reconstruction() {
    let c = clip(7680, 4320, 8, 2, 512, 48);
    let (packets, recs) = encode(&c, 180);
    let tiles = decode_matches_reconstruction(&packets, &recs);
    assert!(tiles >= 4, "8K frames carry at least four tiles, got {tiles}");
    ffmpeg_decodes_to_reconstruction("8k", &c, &packets, &recs);
}

/// A frame just over the 4096-sample tile width needs two tile columns even though it is small.
#[test]
fn a_frame_wider_than_one_tile_splits_into_columns() {
    let c = clip(4160, 64, 8, 2, 48, 8);
    let (packets, recs) = encode(&c, 120);
    let tiles = decode_matches_reconstruction(&packets, &recs);
    assert!(tiles >= 2, "a 4160-sample-wide frame needs two tile columns, got {tiles}");
    ffmpeg_decodes_to_reconstruction("wide", &c, &packets, &recs);
}

/// Uneven tiles (the frame is not a whole number of superblocks, and the last tile column and
/// row are narrower) with motion across the tile edges, at 8 and 10 bits: every frame decodes
/// to the reconstruction, and a picture this size is coded in at least four tiles.
#[test]
fn uneven_tiles_with_motion_across_their_edges_round_trip() {
    for bit_depth in [8, 10] {
        let c = clip(1928, 1096, bit_depth, 3, 160, 20);
        let (packets, recs) = encode(&c, 110);
        let tiles = decode_matches_reconstruction(&packets, &recs);
        assert!(tiles >= 4, "{bit_depth}-bit: at least four tiles from 1080p up, got {tiles}");
        ffmpeg_decodes_to_reconstruction(&format!("uneven-{bit_depth}"), &c, &packets, &recs);
    }
}

/// The tiles are coded on rayon's pool; one worker runs them one after the other. The bytes are
/// the same on 1, 2 and 4 workers.
#[cfg(all(feature = "threads", not(target_arch = "wasm32")))]
#[test]
fn tile_bytes_do_not_depend_on_the_thread_count() {
    let c = clip(1928, 1096, 8, 2, 160, 20);
    let run = |n: usize| rayon::ThreadPoolBuilder::new().num_threads(n).build().unwrap().install(|| encode(&c, 110).0);
    let one = run(1);
    for n in [2, 4] {
        assert!(run(n) == one, "{n} workers changed the bytes");
    }
}
