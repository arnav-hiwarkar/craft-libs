//! Safe AV1 encoding with the vendored SVT-AV1 encoder.
//!
//! ```no_run
//! use craft_svt_av1::{Config, Encoder, Frame, Planes};
//! # fn main() -> Result<(), craft_svt_av1::SvtError> {
//! let config = Config::new(1920, 1080, (30, 1));
//! let mut encoder = Encoder::open(&config)?;
//! let (y, u, v) = (vec![16u8; 1920 * 1080], vec![128u8; 960 * 540], vec![128u8; 960 * 540]);
//! let frame = Frame { planes: Planes::Eight([&y, &u, &v]), strides: [1920, 960, 960], pts: 0 };
//! encoder.send(&frame, false)?;
//! encoder.flush()?;
//! while let Some(packet) = encoder.receive()? {
//!     // write packet.data (AV1 OBUs, low-overhead format, with temporal delimiters)
//!     # let _ = packet;
//! }
//! # Ok(())
//! # }
//! ```
//!
//! Input is 4:2:0 only (the encoder's only layout), 8-bit or 10-bit. All FFI is in `raw`.
//!
//! One encoder may be open per process at a time: [`Encoder::open`] returns [`SvtError::Busy`]
//! while another exists. SVT-AV1's init rewrites process-wide CPU dispatch tables, without
//! atomics, that a running encoder's workers read (an upstream issue), so encoders cannot overlap.
#![cfg(not(target_arch = "wasm32"))]

mod raw;

/// Errors from configuring or driving the encoder.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum SvtError {
    /// A configuration value the encoder does not accept.
    #[error("invalid SVT-AV1 configuration: {0}")]
    InvalidConfig(String),
    /// A picture that does not match the configuration.
    #[error("invalid picture: {0}")]
    InvalidFrame(String),
    /// A call made in the wrong state, such as `send` after `flush`.
    #[error("encoder state: {0}")]
    State(&'static str),
    /// Another encoder is open in this process; drop it first.
    #[error("another SVT-AV1 encoder is open in this process")]
    Busy,
    /// The library returned an error code.
    #[error("{call} failed with SVT-AV1 error {code:#x}")]
    Library { call: &'static str, code: i64 },
}

/// Sample depth of the input pictures (and of the stream).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum BitDepth {
    Eight,
    /// 10-bit samples in the low bits of `u16`.
    Ten,
}

/// How the encoder spends bits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum RateControl {
    /// Constant quality; lower is better (0..=63).
    Crf(u8),
    /// Variable bitrate around a target, in kbit/s.
    Vbr { kbps: u32 },
}

/// Colour description written into the sequence header (ITU-T H.273 code points).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Colour {
    pub primaries: u8,
    pub transfer: u8,
    pub matrix: u8,
    pub full_range: bool,
}

impl Default for Colour {
    /// BT.709, limited range.
    fn default() -> Colour {
        Colour { primaries: 1, transfer: 1, matrix: 1, full_range: false }
    }
}

/// Encoder settings. Start from [`Config::new`] and change the fields you need.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Config {
    pub width: u32,
    pub height: u32,
    /// Frame rate as numerator / denominator.
    pub rate: (u32, u32),
    pub bit_depth: BitDepth,
    /// Speed preset, 0 (slowest, best) ..= 13 (fastest).
    pub preset: u8,
    pub rate_control: RateControl,
    /// Distance between key frames in frames; 0 lets the encoder choose.
    pub keyint: u32,
    /// Worker threads (the encoder's level of parallelism); 0 lets the encoder choose.
    pub threads: u32,
    /// Lets [`Encoder::send`] force a key frame. Needs [`RateControl::Crf`].
    pub force_keys: bool,
    pub colour: Colour,
}

/// The largest frame side the encoder accepts.
const MAX_SIDE: u32 = 16384;
/// The encoder's own frame-rate and bitrate ceilings (checked here, before its arithmetic can overflow).
const MAX_FPS: u64 = 240;
const MAX_KBPS: u32 = 100_000;

impl Config {
    /// 8-bit, preset 8, CRF 35, encoder-chosen key frames and threads, BT.709 limited range.
    pub fn new(width: u32, height: u32, rate: (u32, u32)) -> Config {
        Config {
            width,
            height,
            rate,
            bit_depth: BitDepth::Eight,
            preset: 8,
            rate_control: RateControl::Crf(35),
            keyint: 0,
            threads: 0,
            force_keys: false,
            colour: Colour::default(),
        }
    }

    fn validate(&self) -> Result<(), SvtError> {
        let bad = |what: String| Err(SvtError::InvalidConfig(what));
        if !(1..=MAX_SIDE).contains(&self.width) || !(1..=MAX_SIDE).contains(&self.height) {
            return bad(format!("size {}x{} outside 1..={MAX_SIDE}", self.width, self.height));
        }
        let (num, den) = (u64::from(self.rate.0), u64::from(self.rate.1));
        if num == 0 || den == 0 || num > MAX_FPS * den || den > num * 1000 {
            return bad(format!("frame rate {num}/{den} outside 1/1000 ..= {MAX_FPS} fps"));
        }
        // The encoder's Arm input copy handles planes 4, 8 or 16 bytes wide two rows at a time:
        // with an odd row count it drops the last row, and with one row it reads past the plane.
        // Refused on every target so a picture size behaves the same everywhere.
        let bytes = if self.bit_depth == BitDepth::Ten { 2 } else { 1 };
        let (cw, ch) = self.chroma();
        for (w, h) in [(self.width, self.height), (cw, ch)] {
            if matches!(w * bytes, 4 | 8 | 16) && h % 2 == 1 {
                return bad(format!("a {w}x{h} plane (narrow and odd height) is not supported"));
            }
        }
        if self.preset > 13 {
            return bad(format!("preset {} outside 0..=13", self.preset));
        }
        match self.rate_control {
            RateControl::Crf(q) if q > 63 => return bad(format!("crf {q} outside 0..=63")),
            RateControl::Vbr { kbps } if kbps == 0 || kbps > MAX_KBPS => {
                return bad(format!("vbr target {kbps} kbit/s outside 1..={MAX_KBPS}"));
            }
            RateControl::Vbr { .. } if self.force_keys => {
                return bad("forced key frames need crf rate control".into());
            }
            _ => {}
        }
        Ok(())
    }

    /// Chroma plane size of a 4:2:0 picture.
    fn chroma(&self) -> (u32, u32) {
        (self.width.div_ceil(2), self.height.div_ceil(2))
    }
}

/// The planes of one picture: Y, U, V.
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub enum Planes<'a> {
    Eight([&'a [u8]; 3]),
    /// 10-bit samples, one per `u16`.
    Ten([&'a [u16]; 3]),
}

/// One 4:2:0 input picture. The encoder copies it during [`Encoder::send`].
#[derive(Clone, Copy, Debug)]
pub struct Frame<'a> {
    pub planes: Planes<'a>,
    /// Row strides of Y, U, V in samples (not bytes).
    pub strides: [u32; 3],
    /// Presentation time stamp, returned with the packet that holds this picture.
    pub pts: i64,
}

/// One encoded temporal unit.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Packet {
    /// AV1 OBUs in the low-overhead format, starting with a temporal delimiter.
    pub data: Vec<u8>,
    pub pts: i64,
    pub key: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Open,
    Flushing,
    Done,
}

/// An SVT-AV1 encoder. Send pictures, then [`flush`](Encoder::flush), and drain with
/// [`receive`](Encoder::receive) at any time; it returns `None` when nothing is ready.
pub struct Encoder {
    handle: raw::Handle,
    config: Config,
    header: Vec<u8>,
    state: State,
}

impl Encoder {
    /// Validates `config` and starts an encoder; [`SvtError::Busy`] if another is open in this process.
    pub fn open(config: &Config) -> Result<Encoder, SvtError> {
        config.validate()?;
        let mut handle = raw::Handle::new()?;
        let depth = match config.bit_depth {
            BitDepth::Eight => "8",
            BitDepth::Ten => "10",
        };
        let mut settings: Vec<(&'static str, String)> = vec![
            ("width", config.width.to_string()),
            ("height", config.height.to_string()),
            ("fps-num", config.rate.0.to_string()),
            ("fps-denom", config.rate.1.to_string()),
            ("input-depth", depth.to_owned()),
            ("preset", config.preset.to_string()),
            ("color-primaries", config.colour.primaries.to_string()),
            ("transfer-characteristics", config.colour.transfer.to_string()),
            ("matrix-coefficients", config.colour.matrix.to_string()),
            ("color-range", u8::from(config.colour.full_range).to_string()),
        ];
        match config.rate_control {
            RateControl::Crf(q) => settings.push(("crf", q.to_string())),
            RateControl::Vbr { kbps } => {
                settings.push(("rc", "vbr".to_owned()));
                settings.push(("tbr", format!("{kbps}k")));
            }
        }
        if config.keyint > 0 {
            settings.push(("keyint", config.keyint.to_string()));
        }
        if config.threads > 0 {
            settings.push(("lp", config.threads.to_string()));
        }
        for (name, value) in settings {
            handle.set(name, &value)?;
        }
        handle.set_force_key_frames(config.force_keys);
        handle.init()?;
        let header = handle.stream_header()?;
        Ok(Encoder { handle, config: config.clone(), header, state: State::Open })
    }

    /// The sequence header OBU, for an `av1C` box or a Matroska `CodecPrivate`.
    pub fn sequence_header(&self) -> &[u8] {
        &self.header
    }

    /// Sends one picture. `force_key` makes it a key frame; it needs `Config::force_keys`.
    pub fn send(&mut self, frame: &Frame<'_>, force_key: bool) -> Result<(), SvtError> {
        if self.state != State::Open {
            return Err(SvtError::State("send after flush"));
        }
        if force_key && !self.config.force_keys {
            return Err(SvtError::InvalidFrame("force_key needs Config::force_keys".into()));
        }
        let rows = self.plane_rows();
        let full: [usize; 3] = std::array::from_fn(|i| frame.strides[i] as usize * rows[i] as usize);
        match (frame.planes, self.config.bit_depth) {
            (Planes::Eight(p), BitDepth::Eight) => {
                let lens = [p[0].len(), p[1].len(), p[2].len()];
                self.check_planes(lens, frame.strides)?;
                check_total(lens, full, 1)?;
                let owned: [Option<Vec<u8>>; 3] = std::array::from_fn(|i| padded(p[i], full[i]));
                let planes: [&[u8]; 3] = std::array::from_fn(|i| owned[i].as_deref().unwrap_or(p[i]));
                self.handle.send(planes, frame.strides, frame.pts, force_key)
            }
            (Planes::Ten(p), BitDepth::Ten) => {
                let lens = [p[0].len(), p[1].len(), p[2].len()];
                self.check_planes(lens, frame.strides)?;
                check_total(lens, full, 2)?;
                // Padded as `u16`, so the copy keeps the alignment the encoder's `uint16_t` reads need.
                let owned: [Option<Vec<u16>>; 3] = std::array::from_fn(|i| padded(p[i], full[i]));
                let planes: [&[u8]; 3] = std::array::from_fn(|i| bytes_of(owned[i].as_deref().unwrap_or(p[i])));
                self.handle.send(planes, frame.strides, frame.pts, force_key)
            }
            _ => Err(SvtError::InvalidFrame("plane depth differs from Config::bit_depth".into())),
        }
    }

    /// Rows of Y, U and V.
    fn plane_rows(&self) -> [u32; 3] {
        let (_, ch) = self.config.chroma();
        [self.config.height, ch, ch]
    }

    /// Checks each plane holds `stride * (rows - 1) + width` samples and each stride covers a row.
    fn check_planes(&self, lens: [usize; 3], strides: [u32; 3]) -> Result<(), SvtError> {
        let (cw, ch) = self.config.chroma();
        let sizes = [(self.config.width, self.config.height), (cw, ch), (cw, ch)];
        for (i, ((&len, &stride), (w, h))) in lens.iter().zip(&strides).zip(sizes).enumerate() {
            if stride < w {
                return Err(SvtError::InvalidFrame(format!("plane {i} stride {stride} < width {w}")));
            }
            let need = u64::from(stride) * u64::from(h - 1) + u64::from(w);
            if (len as u64) < need {
                return Err(SvtError::InvalidFrame(format!("plane {i} has {len} samples, needs {need}")));
            }
        }
        Ok(())
    }

    /// Ends the input; [`receive`](Encoder::receive) then returns the remaining packets and `None` at the end.
    pub fn flush(&mut self) -> Result<(), SvtError> {
        if self.state == State::Open {
            self.handle.send_eos()?;
            self.state = State::Flushing;
        }
        Ok(())
    }

    /// The next packet, or `None` if none is ready (before [`flush`](Encoder::flush)) or the
    /// stream has ended (after it).
    pub fn receive(&mut self) -> Result<Option<Packet>, SvtError> {
        loop {
            if self.state == State::Done {
                return Ok(None);
            }
            let Some(raw) = self.handle.packet(self.state == State::Flushing)? else {
                return Ok(None);
            };
            if raw.eos {
                self.state = State::Done;
            }
            if !raw.data.is_empty() {
                return Ok(Some(Packet { data: raw.data, pts: raw.pts, key: raw.key }));
            }
        }
    }
}

/// Refuses a picture whose planes, once padded to `full` samples, exceed the 4 GiB the library's
/// buffer header can describe, before any padding is allocated.
fn check_total(lens: [usize; 3], full: [usize; 3], sample: usize) -> Result<(), SvtError> {
    let samples = lens.iter().zip(full).try_fold(0usize, |sum, (&len, f)| sum.checked_add(len.max(f)));
    match samples.and_then(|n| n.checked_mul(sample)) {
        Some(bytes) if u32::try_from(bytes).is_ok() => Ok(()),
        _ => Err(SvtError::InvalidFrame("picture larger than 4 GiB".into())),
    }
}

/// A copy of `plane` zero-padded to `full` samples, or `None` if it already holds them.
///
/// The encoder's Arm copy steps its source one full stride past each row it reads, so a plane
/// whose last row stops short of the stride is copied into a full-stride buffer.
fn padded<T: Copy + Default>(plane: &[T], full: usize) -> Option<Vec<T>> {
    (plane.len() < full).then(|| {
        let mut out = plane.to_vec();
        out.resize(full, T::default());
        out
    })
}

/// The bytes of 10-bit samples in native order, which the encoder reads as little-endian `u16`.
fn bytes_of(samples: &[u16]) -> &[u8] {
    bytemuck::cast_slice(samples)
}
