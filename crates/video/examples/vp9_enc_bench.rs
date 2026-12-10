//! Encode raw 8-bit YUV420p at 30 fps to VP9 in IVF.
//! Usage: `vp9_enc_bench IN.yuv WIDTH HEIGHT FRAMES OUT.ivf`.

mod encode_bench;

#[path = "encode_bench/ivf.rs"]
mod ivf;

use craft_video::vp9::{EncoderConfig, Vp9Encoder};
use encode_bench::{Input, Result};
use ivf::Ivf;
use std::time::Instant;

use std::io::{Seek, SeekFrom};

impl Input {
    fn revisit_last_frames(&mut self, count: u32) -> Result<()> {
        let frame_bytes = u64::from(self.width) * u64::from(self.height) * 3 / 2;
        self.source.seek(SeekFrom::Start(frame_bytes * u64::from(self.count - count)))?;
        Ok(())
    }
}

fn run() -> Result<()> {
    let (mut input, _) = Input::open("")?;
    let mut encoder = Vp9Encoder::new(EncoderConfig { width: input.width.into(), height: input.height.into(), ..Default::default() });
    let mut output = Ivf::new(&input, b"VP90")?;
    let start = Instant::now();
    for index in 0..input.count {
        let (y, u, v) = input.read()?;
        output.packet(index.into(), &[], &encoder.encode_frame(y, u, v, false).data)?;
    }
    // The fork gate can seed extra encode work without changing the scored output.
    if std::env::var_os("CRAFT_VP9_BENCH_CPU_SEED").is_some() {
        let extra = input.count.div_ceil(20);
        input.revisit_last_frames(extra)?;
        for _ in 0..extra {
            let (y, u, v) = input.read()?;
            std::hint::black_box(encoder.encode_frame(y, u, v, false));
        }
    }
    output.finish()?;
    input.report(start)
}

fn main() {
    Input::run(run);
}
