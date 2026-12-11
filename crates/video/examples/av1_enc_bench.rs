//! Encode raw 8-bit YUV420p at 30 fps to AV1 in IVF.
//! Usage: `av1_enc_bench IN.yuv WIDTH HEIGHT FRAMES OUT.ivf [native|rav1e]`.
//! The rav1e backend requires the `av1-large-encode` feature.

mod encode_bench;
#[path = "encode_bench/ivf.rs"]
mod ivf;

use craft_video::av1::{Encoder, EncoderConfig, Frame};
use encode_bench::{FPS, Input, Result};
use ivf::Ivf;
use std::time::Instant;

const TEMPORAL_DELIMITER: [u8; 2] = [0x12, 0];

fn run() -> Result<()> {
    let (mut input, backend) = Input::open(" [native|rav1e]")?;
    let cfg = EncoderConfig::new(input.width.into(), input.height.into(), FPS, 1);
    let mut output = Ivf::new(&input, b"AV01")?;
    let mut samples = Vec::new();
    let width = usize::from(input.width);
    let start = Instant::now();
    match backend.as_deref().unwrap_or("native") {
        "native" => {
            let mut encoder = Encoder::new(cfg)?;
            for index in 0..input.count {
                let packet = encoder.encode(&read_frame(&mut input, &mut samples, width)?)?;
                output.packet(index.into(), &TEMPORAL_DELIMITER, &packet.data)?;
            }
        }
        #[cfg(all(feature = "av1-large-encode", not(target_arch = "wasm32")))]
        "rav1e" => {
            let mut encoder = craft_video::av1::LargeEncoder::new(&cfg)?;
            let mut count = 0;
            for _ in 0..input.count {
                for frame in encoder.push(&read_frame(&mut input, &mut samples, width)?, false)? {
                    output.packet(frame.input_frame_number, &TEMPORAL_DELIMITER, &frame.packet.data)?;
                    count += 1;
                }
            }
            for frame in encoder.finish()? {
                output.packet(frame.input_frame_number, &TEMPORAL_DELIMITER, &frame.packet.data)?;
                count += 1;
            }
            if count != input.count {
                return Err(format!("rav1e emitted {count} packets for {} frames", input.count).into());
            }
        }
        _ => return Err(format!("unavailable AV1 backend: {}", backend.as_deref().unwrap_or_default()).into()),
    }
    output.finish()?;
    input.report(start)
}

fn read_frame<'a>(input: &mut Input, samples: &'a mut Vec<u16>, width: usize) -> Result<Frame<'a>> {
    let (y, u, v) = input.read()?;
    samples.clear();
    samples.extend(y.iter().chain(u).chain(v).copied().map(u16::from));
    let (y, chroma) = samples.split_at(y.len());
    let (u, v) = chroma.split_at(u.len());
    Ok(Frame { y, u, v, y_stride: width, uv_stride: width / 2 })
}

fn main() {
    Input::run(run);
}
