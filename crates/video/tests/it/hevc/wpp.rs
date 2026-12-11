//! Wavefront parallel processing in the HEVC encoder: one CABAC substream per CTU row, rows coded
//! at once with the `threads` feature. Checked against craft-video's own HEVC decoder and, when it
//! is installed, ffmpeg.

use std::process::Command;

use craft_video::hevc::decode::Decoder;
use craft_video::hevc::{Encoder, EncoderConfig, Frame, Profile, RateControl};

/// One 4:2:0 picture, `[Y, Cb, Cr]` with strides `w` and `w / 2`.
type Planes = [Vec<u16>; 3];

/// Sizes with several CTU rows: cropped (200x136), one CTU wide (64x200), wider and taller (448x264).
const SIZES: [(usize, usize); 3] = [(200, 136), (64, 200), (448, 264)];

/// Picture `t` of a clip: a left third that is static in all three planes (reused by static-block
/// skip in P pictures) and a textured right part that pans two samples per picture, at bit depth `bd`.
fn picture(w: usize, h: usize, t: usize, bd: u32) -> Planes {
    let up = bd - 8;
    let mut p: Planes = [vec![0; w * h], vec![0; w * h / 4], vec![0; w * h / 4]];
    for y in 0..h {
        for x in 0..w {
            let u = x + 2 * t;
            let v = if x < w / 3 { 96 + (x * 5 + y * 3) % 64 } else { 30 + ((u * 7 + y * 13) ^ (u * y)) % 180 };
            p[0][y * w + x] = (v as u16) << up;
        }
    }
    for y in 0..h / 2 {
        for x in 0..w / 2 {
            let u = if x < w / 6 { x } else { x + t };
            p[1][y * w / 2 + x] = ((100 + (u + y) % 40) as u16) << up;
            p[2][y * w / 2 + x] = ((120 + (u * 3 + y) % 32) as u16) << up;
        }
    }
    p
}

fn clip(w: usize, h: usize, bd: u32) -> Vec<Planes> {
    (0..4).map(|t| picture(w, h, t, bd)).collect()
}

/// Constant QP, IDR every third picture (I P P I), static-block skip on.
fn config(w: usize, h: usize, bd: u32, wavefront: bool, threads: usize) -> EncoderConfig {
    let mut c = EncoderConfig::new(w as u32, h as u32, 30, 1);
    c.profile = if bd == 10 { Profile::Main10 } else { Profile::Main };
    c.rate = RateControl::ConstantQp(30);
    c.keyint = 3;
    c.wavefront = wavefront;
    c.threads = threads;
    c
}

struct Run {
    w: usize,
    h: usize,
    packets: Vec<Vec<u8>>,
    recons: Vec<Planes>,
    hvcc: Vec<u8>,
    sets: [Vec<u8>; 3],
    /// Luma samples coded by static-block reuse over the run.
    skipped: u64,
}

fn encode(cfg: EncoderConfig, pics: &[Planes]) -> Run {
    let (w, h) = (cfg.width as usize, cfg.height as usize);
    let mut enc = Encoder::new(cfg).unwrap();
    let mut run = Run { w, h, packets: Vec::new(), recons: Vec::new(), hvcc: enc.hvcc(), sets: enc.parameter_sets(), skipped: 0 };
    for p in pics {
        let packet = enc.encode(&Frame { y: &p[0], u: &p[1], v: &p[2], y_stride: w, uv_stride: w / 2 }).unwrap();
        run.packets.push(packet.data);
        run.recons.push(enc.last_reconstruction().unwrap().clone());
    }
    run.skipped = enc.static_skipped_samples();
    run
}

/// Decodes the run with craft-video's decoder, asserts every picture equals the encoder's
/// reconstruction, and returns how many pictures the decoder saw coded with wavefront rows.
fn decode(run: &Run, what: &str) -> u64 {
    let mut dec = Decoder::from_hvcc(&run.hvcc).unwrap();
    let mut pics = Vec::new();
    for (i, p) in run.packets.iter().enumerate() {
        pics.extend(dec.decode(p, i as i64).unwrap());
    }
    pics.extend(dec.flush());
    assert_eq!(pics.len(), run.packets.len(), "{what}: decoded picture count");
    for (i, pic) in pics.iter().enumerate() {
        let mut planes: Planes = Default::default();
        for (c, plane) in [&pic.y, &pic.u, &pic.v].into_iter().enumerate() {
            let (pw, ph, stride) = if c == 0 { (run.w, run.h, pic.y_stride) } else { (run.w / 2, run.h / 2, pic.uv_stride) };
            planes[c] = (0..ph).flat_map(|y| (0..pw).map(move |x| plane.get(y * stride + x))).collect();
        }
        assert!(planes == run.recons[i], "{what}: picture {i} decodes to something other than the encoder's reconstruction");
    }
    dec.stats().wpp_pictures
}

/// With `wavefront` off the stream is one substream per picture and decodes to the reconstruction.
#[test]
fn without_wavefront_a_picture_is_one_substream() {
    let pics = clip(200, 136, 8);
    let run = encode(config(200, 136, 8, false, 0), &pics);
    assert_eq!(decode(&run, "wavefront off"), 0, "a picture was coded with wavefront rows");
}

/// Wavefront pictures decode to exactly what the encoder reconstructed, at both bit depths, in
/// IDR and P pictures; a picture with one CTU row is coded without wavefront rows.
#[test]
fn wavefront_rows_decode_to_the_reconstruction() {
    for bd in [8, 10] {
        for (w, h) in SIZES {
            let what = format!("{w}x{h} {bd}-bit");
            let pics = clip(w, h, bd);
            let run = encode(config(w, h, bd, true, 1), &pics);
            assert_eq!(decode(&run, &what), pics.len() as u64, "{what}: not every picture was coded with wavefront rows");
        }
    }
    let pics = clip(256, 64, 8);
    let run = encode(config(256, 64, 8, true, 0), &pics);
    assert_eq!(decode(&run, "256x64"), 0, "a picture with one CTU row was coded with wavefront rows");
}

/// Rows coded at once give the same bytes as rows coded one at a time (the serial oracle). Each
/// worker count runs in a rayon pool of exactly that size: the encoder caps its workers at the
/// pool it runs in, so on a smaller shared pool the 4-worker case would code with fewer.
#[cfg(feature = "threads")]
#[test]
fn the_number_of_workers_does_not_change_the_bytes() {
    let pool = |n| rayon::ThreadPoolBuilder::new().num_threads(n).build().unwrap();
    for bd in [8, 10] {
        for (w, h) in SIZES {
            let pics = clip(w, h, bd);
            let serial = encode(config(w, h, bd, true, 1), &pics);
            assert!(serial.skipped > 0, "{w}x{h} {bd}-bit: the static region was not reused");
            let synced = decode(&serial, &format!("{w}x{h} {bd}-bit"));
            assert_eq!(synced, pics.len() as u64, "{w}x{h} {bd}-bit: a picture does not signal entropy_coding_sync");
            for threads in [2, 4] {
                let par = pool(threads).install(|| encode(config(w, h, bd, true, threads), &pics));
                assert!(par.packets == serial.packets, "{w}x{h} {bd}-bit: {threads} workers code other bytes than one");
                assert!(par.recons == serial.recons, "{w}x{h} {bd}-bit: {threads} workers reconstruct another picture than one");
                assert_eq!(par.skipped, serial.skipped, "{w}x{h} {bd}-bit: {threads} workers reuse other blocks than one");
            }
        }
    }
}

/// Restarting the contexts at every row costs little: the stream grows by a few percent at most.
#[test]
fn wavefront_rows_cost_few_bytes() {
    let pics = clip(448, 264, 8);
    let bytes = |wavefront| encode(config(448, 264, 8, wavefront, 0), &pics).packets.iter().map(Vec::len).sum::<usize>();
    let (off, on) = (bytes(false), bytes(true));
    assert!(on as f64 <= off as f64 * 1.03, "wavefront rows grew the stream from {off} to {on} bytes");
}

/// ffmpeg decodes a wavefront stream to the encoder's reconstruction.
#[test]
fn ffmpeg_decodes_wavefront_rows_to_the_reconstruction() {
    let Some(ff) = craft_media_testkit::ffmpeg() else { return };
    let dir = craft_media_testkit::fixture_subdir("hevc");
    for bd in [8, 10] {
        let (w, h) = (448, 264);
        let run = encode(config(w, h, bd, true, 0), &clip(w, h, bd));
        // Annex B: the parameter sets, then each picture's length-prefixed NAL units.
        let mut stream = Vec::new();
        for set in &run.sets {
            stream.extend_from_slice(&[0, 0, 0, 1]);
            stream.extend_from_slice(set);
        }
        for packet in &run.packets {
            let mut rest = packet.as_slice();
            while let Some((len, tail)) = rest.split_first_chunk::<4>() {
                let (nal, tail) = tail.split_at(u32::from_be_bytes(*len) as usize);
                stream.extend_from_slice(&[0, 0, 0, 1]);
                stream.extend_from_slice(nal);
                rest = tail;
            }
        }
        let path = dir.join(format!("wpp-{}-{bd}.hevc", std::process::id()));
        std::fs::write(&path, stream).unwrap();
        let pix_fmt = if bd == 8 { "yuv420p" } else { "yuv420p10le" };
        let out =
            Command::new(&ff).args(["-v", "error", "-nostdin", "-i"]).arg(&path).args(["-f", "rawvideo", "-pix_fmt", pix_fmt, "-"]).output().unwrap();
        let _ = std::fs::remove_file(&path);
        assert!(out.status.success(), "ffmpeg {bd}-bit: {}", String::from_utf8_lossy(&out.stderr));
        let want: Vec<u8> = run
            .recons
            .iter()
            .flat_map(|p| p.iter().flatten())
            .flat_map(|&v| if bd == 8 { vec![v as u8] } else { v.to_le_bytes().to_vec() })
            .collect();
        assert!(out.stdout == want, "{bd}-bit: ffmpeg decodes the wavefront stream to other pixels than the reconstruction");
    }
}
