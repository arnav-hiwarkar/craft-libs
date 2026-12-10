//! Static skipping: blocks whose source is unchanged since the previous frame are copied from the
//! reference. Every frame must still decode to the encoder's reconstruction, a change must be
//! coded again, and a clip where every block changes must not be touched by the shortcut.

use craft_video::av1::decode::Decoder;
use craft_video::av1::{Encoder, EncoderConfig, Frame, RateControl};

const W: usize = 128;
const H: usize = 128;

/// An 8-bit 4:2:0 picture: a textured background and a bright 32x32 square at (`sx`, `sy`),
/// with `offset` added to every luma sample.
struct Pic {
    y: Vec<u16>,
    u: Vec<u16>,
    v: Vec<u16>,
}

fn pic(sx: usize, sy: usize, offset: u16) -> Pic {
    let mut y = vec![0u16; W * H];
    for r in 0..H {
        for c in 0..W {
            let texture = ((r * 7 + c * 13) % 23) as u16 * 3 + ((r / 8 + c / 8) % 2) as u16 * 20;
            let inside = (sx..sx + 32).contains(&c) && (sy..sy + 32).contains(&r);
            y[r * W + c] = if inside { 200 + ((r + c) % 5) as u16 } else { 40 + texture } + offset;
        }
    }
    let u = (0..W * H / 4).map(|i| 110 + (i % 9) as u16 + offset / 2).collect();
    let v = (0..W * H / 4).map(|i| 140 - (i % 7) as u16).collect();
    Pic { y, u, v }
}

fn frame(p: &Pic) -> Frame<'_> {
    Frame { y: &p.y, u: &p.u, v: &p.v, y_stride: W, uv_stride: W / 2 }
}

fn config() -> EncoderConfig {
    let mut cfg = EncoderConfig::new(W as u32, H as u32, 30, 1);
    cfg.rate = RateControl::ConstantQ(100);
    cfg
}

/// Packets, the reconstruction after each frame and the static luma samples each frame skipped.
type Run = (Vec<Vec<u8>>, Vec<[Vec<u16>; 3]>, Vec<u64>);

/// Encodes `pics` with static skipping on or off.
fn encode(static_skip: bool, pics: &[Pic]) -> Run {
    let mut enc = Encoder::new(config()).unwrap();
    enc.set_static_skip(static_skip);
    let (mut packets, mut recs, mut skipped) = (Vec::new(), Vec::new(), Vec::new());
    for p in pics {
        let before = enc.static_skipped_samples();
        packets.push(enc.encode(&frame(p)).unwrap().data);
        recs.push(enc.last_reconstruction().unwrap());
        skipped.push(enc.static_skipped_samples() - before);
    }
    (packets, recs, skipped)
}

/// Decodes every packet with the crate's decoder and checks each picture equals the encoder's
/// reconstruction of that frame.
fn assert_decodes_to_reconstruction(packets: &[Vec<u8>], recs: &[[Vec<u16>; 3]]) {
    let mut dec = Decoder::with_threads(1);
    let mut pics = Vec::new();
    for p in packets {
        // a temporal delimiter starts each temporal unit, as in a raw OBU stream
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
}

/// Mean absolute difference of the 32x32 luma area at (x, y) between a reconstruction and a source.
fn mad(rec: &[u16], src: &[u16], x: usize, y: usize) -> f64 {
    let mut s = 0u64;
    for r in y..y + 32 {
        for c in x..x + 32 {
            s += (rec[r * W + c] as i64 - src[r * W + c] as i64).unsigned_abs();
        }
    }
    s as f64 / 1024.0
}

/// Held frames, a frame where the square moves, then held again: the moved square is coded
/// again (both its old and its new place show the new picture), the reference follows the change,
/// and every frame decodes to the reconstruction.
#[test]
fn a_change_is_coded_again_and_the_reference_follows_it() {
    let (a, b) = ((16, 16), (80, 64));
    let pics: Vec<Pic> = [a, a, a, b, b, b].iter().map(|&(x, y)| pic(x, y, 0)).collect();
    let (packets, recs, skipped) = encode(true, &pics);
    assert_decodes_to_reconstruction(&packets, &recs);
    let full = (W * H) as u64;
    assert_eq!(skipped[0], 0, "a key frame has no reference to copy");
    assert!(skipped[1] > 0 && skipped[2] > 0, "held frames copy static blocks: {skipped:?}");
    // the frame with the move skips less than a held one, at most everything but the two squares
    assert!(skipped[3] < skipped[2] && skipped[3] <= full - 2 * 32 * 32, "the moved square is coded again: {skipped:?}");
    assert!(skipped[4] > skipped[3], "after the change the new picture is the static one: {skipped:?}");
    for i in 3..6 {
        let (rec, src) = (&recs[i][0], &pics[i].y);
        let (old, new) = (mad(rec, src, a.0, a.1), mad(rec, src, b.0, b.1));
        // what the held reconstruction would show there
        let (stale_old, stale_new) = (mad(&recs[2][0], src, a.0, a.1), mad(&recs[2][0], src, b.0, b.1));
        assert!(new < stale_new / 4.0, "frame {i}: the new square is shown (MAD {new:.1}, stale {stale_new:.1})");
        assert!(old < stale_old / 4.0, "frame {i}: the old square is gone (MAD {old:.1}, stale {stale_old:.1})");
    }
}

/// A held picture followed by global motion (every sample changes): the seam decodes, held
/// frames skip, and a frame where everything changed skips nothing.
#[test]
fn held_to_motion_seam_decodes_and_skips_only_held_frames() {
    let pics: Vec<Pic> = (0usize..6).map(|i| pic(16 + 8 * i.saturating_sub(2), 16, i.saturating_sub(2) as u16)).collect();
    let (packets, recs, skipped) = encode(true, &pics);
    assert_decodes_to_reconstruction(&packets, &recs);
    assert!(skipped[1] > 0, "the held frame copies static blocks: {skipped:?}");
    assert!(skipped[3..].iter().all(|&s| s == 0), "frames where every sample changed skip nothing: {skipped:?}");
}

/// With every block changing in every frame the shortcut never applies: the bytes are those of
/// an encoder with static skipping off.
#[test]
fn a_clip_where_every_block_changes_codes_the_same_bytes_either_way() {
    let pics: Vec<Pic> = (0..5).map(|i| pic(16 + 4 * i, 16 + 2 * i, i as u16)).collect();
    let (on, _, skipped) = encode(true, &pics);
    let (off, _, _) = encode(false, &pics);
    assert!(skipped.iter().all(|&s| s == 0), "nothing is static: {skipped:?}");
    assert!(on == off, "static skipping changed the bytes of a clip with no static block");
}
