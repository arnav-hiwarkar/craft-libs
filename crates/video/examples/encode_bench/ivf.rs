use crate::encode_bench::{FPS, Input, Result};
use std::fs::File;
use std::io::{BufWriter, Write};

pub struct Ivf(BufWriter<File>);

impl Ivf {
    pub fn new(input: &Input, fourcc: &[u8; 4]) -> Result<Self> {
        let mut output = BufWriter::new(File::create(&input.output)?);
        output.write_all(b"DKIF\x00\x00\x20\x00")?;
        output.write_all(fourcc)?;
        output.write_all(&input.width.to_le_bytes())?;
        output.write_all(&input.height.to_le_bytes())?;
        output.write_all(&FPS.to_le_bytes())?;
        output.write_all(&1u32.to_le_bytes())?;
        output.write_all(&input.count.to_le_bytes())?;
        output.write_all(&0u32.to_le_bytes())?;
        Ok(Self(output))
    }

    pub fn packet(&mut self, index: u64, prefix: &[u8], data: &[u8]) -> Result<()> {
        if data.is_empty() {
            return Err(format!("encoder emitted an empty packet for frame {index}").into());
        }
        self.0.write_all(&u32::try_from(prefix.len() + data.len())?.to_le_bytes())?;
        self.0.write_all(&index.to_le_bytes())?;
        self.0.write_all(prefix)?;
        self.0.write_all(data)?;
        Ok(())
    }

    pub fn finish(mut self) -> Result<()> {
        Ok(self.0.flush()?)
    }
}
