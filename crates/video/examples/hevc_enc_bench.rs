//! Encode raw 8-bit YUV420p at 30 fps to an Annex B HEVC stream.
//! Usage: `hevc_enc_bench IN.yuv WIDTH HEIGHT FRAMES OUT.hevc`.

mod encode_bench;

use craft_video::hevc::{Encoder, EncoderConfig, Frame};
use encode_bench::{FPS, Input, Result};
use std::fs::File;
use std::io::{BufWriter, Write};
use std::time::Instant;

fn run() -> Result<()> {
    let (mut input, _) = Input::open("")?;
    let mut encoder = Encoder::new(EncoderConfig::new(input.width.into(), input.height.into(), FPS, 1))?;
    let mut output = BufWriter::new(File::create(&input.output)?);
    let width = usize::from(input.width);
    let mut samples = Vec::new();
    let start = Instant::now();
    let start_code = [0, 0, 0, 1];
    for nal in encoder.parameter_sets() {
        output.write_all(&start_code)?;
        output.write_all(&nal)?;
    }
    for _ in 0..input.count {
        let (y, u, v) = input.read()?;
        samples.clear();
        samples.extend(y.iter().chain(u).chain(v).copied().map(u16::from));
        let (y, chroma) = samples.split_at(y.len());
        let (u, v) = chroma.split_at(u.len());
        let packet = encoder.encode(&Frame { y, u, v, y_stride: width, uv_stride: width / 2 })?;
        let mut rest = packet.data.as_slice();
        while !rest.is_empty() {
            let (size, payload) = rest.split_first_chunk::<4>().ok_or("truncated HEVC NAL length")?;
            let (nal, tail) = payload.split_at_checked(u32::from_be_bytes(*size) as usize).ok_or("truncated HEVC NAL")?;
            output.write_all(&start_code)?;
            output.write_all(nal)?;
            rest = tail;
        }
    }
    output.flush()?;
    input.report(start)
}

fn main() {
    Input::run(run);
}
