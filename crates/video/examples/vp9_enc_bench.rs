//! Encode raw 8-bit YUV420p at 30 fps to VP9 in IVF.
//! Usage: `vp9_enc_bench IN.yuv WIDTH HEIGHT FRAMES OUT.ivf`.

mod encode_bench;
#[path = "encode_bench/ivf.rs"]
mod ivf;

use craft_video::vp9::{EncoderConfig, Vp9Encoder};
use encode_bench::{Input, Result};
use ivf::Ivf;
use std::time::Instant;

fn run() -> Result<()> {
    let (mut input, _) = Input::open("")?;
    let mut encoder = Vp9Encoder::new(EncoderConfig { width: input.width.into(), height: input.height.into(), ..Default::default() });
    let mut output = Ivf::new(&input, b"VP90")?;
    let start = Instant::now();
    for index in 0..input.count {
        let (y, u, v) = input.read()?;
        output.packet(index.into(), &[], &encoder.encode_frame(y, u, v, false).data)?;
    }
    output.finish()?;
    input.report(start)
}

fn main() {
    Input::run(run);
}
