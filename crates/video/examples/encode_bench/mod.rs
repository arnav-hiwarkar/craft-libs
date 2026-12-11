use std::error::Error;
use std::fs::File;
use std::io::{BufReader, Read};
use std::path::PathBuf;
use std::time::Instant;

pub type Result<T> = std::result::Result<T, Box<dyn Error>>;
pub const FPS: u32 = 30;

pub struct Input {
    pub width: u16,
    pub height: u16,
    pub count: u32,
    pub output: PathBuf,
    pub(super) source: BufReader<File>,
    frame: Vec<u8>,
}

impl Input {
    pub fn open(backend_help: &str) -> Result<(Self, Option<String>)> {
        let args = std::env::args_os().skip(1).collect::<Vec<_>>();
        if args.len() != 5 && (args.len() != 6 || backend_help.is_empty()) {
            return Err(format!("usage: IN.yuv WIDTH HEIGHT FRAMES OUTPUT{backend_help}").into());
        }
        let width: u16 = args[1].to_str().ok_or("invalid width")?.parse()?;
        let height: u16 = args[2].to_str().ok_or("invalid height")?.parse()?;
        let count: u32 = args[3].to_str().ok_or("invalid frame count")?.parse()?;
        if width == 0 || height == 0 || width > 8192 || height > 8192 || !width.is_multiple_of(2) || !height.is_multiple_of(2) || count == 0 {
            return Err("dimensions must be positive, even and at most 8192, with a positive frame count".into());
        }
        let luma = usize::from(width) * usize::from(height);
        let size = luma + luma / 2;
        let file = File::open(&args[0])?;
        if file.metadata()?.len() < size as u64 * u64::from(count) {
            return Err("input is shorter than the requested frame count".into());
        }
        let backend = args.get(5).map(|arg| arg.to_str().ok_or("invalid backend").map(str::to_owned)).transpose()?;
        Ok((Self { width, height, count, output: PathBuf::from(&args[4]), source: BufReader::new(file), frame: vec![0; size] }, backend))
    }

    pub fn read(&mut self) -> Result<(&[u8], &[u8], &[u8])> {
        self.source.read_exact(&mut self.frame)?;
        let luma = usize::from(self.width) * usize::from(self.height);
        let (y, chroma) = self.frame.split_at(luma);
        let (u, v) = chroma.split_at(luma / 4);
        Ok((y, u, v))
    }

    pub fn run(run: impl FnOnce() -> Result<()>) {
        if let Err(error) = run() {
            eprintln!("{error}");
            std::process::exit(2);
        }
    }

    pub fn report(&self, start: Instant) -> Result<()> {
        let wall = start.elapsed().as_secs_f64();
        let bytes = self.output.metadata()?.len();
        let threads = std::env::var("RAYON_NUM_THREADS").unwrap_or_else(|_| "auto".to_owned());
        println!("frames={} wall={wall:.3}s fps={:.2} bytes={bytes} rayon_threads={threads}", self.count, f64::from(self.count) / wall);
        Ok(())
    }
}
