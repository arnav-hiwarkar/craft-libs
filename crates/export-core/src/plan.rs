//! Splits an export range into chunks on a fixed time grid.
//!
//! The grid starts at frame 0 and restarts at every cut, so a trimmed export lands on the
//! same chunk boundaries as the full one. Each chunk starts with a forced keyframe. With the
//! chunk store off, every chunk renders.

use std::fmt;

use crate::source::{ExportSource, Span};

/// Chunk length on the grid, in seconds.
pub const CHUNK_SECONDS: u32 = 2;

/// Frames per second as an exact ratio, such as 30000/1001.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FrameRate {
    num: u32,
    den: u32,
}

impl FrameRate {
    /// `num / den` frames per second; `None` when either is zero.
    pub const fn new(num: u32, den: u32) -> Option<Self> {
        if num == 0 || den == 0 { None } else { Some(Self { num, den }) }
    }

    /// The first grid boundary after `offset` frames from a grid origin. Boundary `k` lies at
    /// `floor(k * CHUNK_SECONDS * fps)`; below one frame per chunk several share a frame, so
    /// this jumps straight to the first `k` that passes `offset` instead of walking them.
    fn next_boundary(self, offset: u64) -> u128 {
        let per_chunk = u128::from(CHUNK_SECONDS) * u128::from(self.num);
        let k = ((u128::from(offset) + 1) * u128::from(self.den)).div_ceil(per_chunk);
        k * per_chunk / u128::from(self.den)
    }
}

/// One chunk of the plan.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct Chunk {
    /// Frames in the chunk; the first is a forced keyframe.
    pub frames: Span,
    /// Whether the source gave a key for every frame, which a chunk store needs to reuse it.
    pub keyed: bool,
}

/// The chunks of one export range, in order, covering it without gaps.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Plan {
    chunks: Vec<Chunk>,
}

impl Plan {
    /// The chunks in timeline order.
    pub fn chunks(&self) -> &[Chunk] {
        &self.chunks
    }

    /// The spans the source must render, with adjacent chunks merged.
    pub fn spans(&self) -> Vec<Span> {
        let mut spans: Vec<Span> = Vec::new();
        for chunk in &self.chunks {
            match spans.last_mut() {
                Some(last) if last.end == chunk.frames.start => last.end = chunk.frames.end,
                _ => spans.push(chunk.frames),
            }
        }
        spans
    }
}

/// Why no plan could be made.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum PlanError {
    /// The export range holds no frame.
    EmptyRange(Span),
}

impl fmt::Display for PlanError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyRange(range) => write!(f, "export range {}..{} holds no frame", range.start, range.end),
        }
    }
}

impl std::error::Error for PlanError {}

/// Plans `range` of `source` at `rate`: the grid chunks it overlaps, clipped to the range.
/// Cuts outside the range only move the grid; duplicate and unsorted cuts are accepted.
pub fn plan_chunks<S: ExportSource + ?Sized>(source: &S, rate: FrameRate, range: Span) -> Result<Plan, PlanError> {
    if range.is_empty() {
        return Err(PlanError::EmptyRange(range));
    }
    let mut origins: Vec<u64> = source.cuts().into_iter().filter(|&cut| cut > 0 && cut < range.end).collect();
    origins.push(0);
    origins.sort_unstable();
    origins.dedup();

    let mut chunks = Vec::new();
    for (i, &origin) in origins.iter().enumerate() {
        let segment_end = origins.get(i + 1).copied().unwrap_or(range.end);
        if segment_end <= range.start {
            continue;
        }
        let mut start = range.start.max(origin);
        while start < segment_end {
            let next = u128::from(origin) + rate.next_boundary(start - origin);
            let end = u64::try_from(next).map_or(segment_end, |next| next.min(segment_end));
            let frames = Span::new(start, end);
            let keyed = (frames.start..frames.end).all(|index| source.frame_key(index).is_some());
            chunks.push(Chunk { frames, keyed });
            start = end;
        }
    }
    Ok(Plan { chunks })
}

#[cfg(test)]
mod tests {
    use super::{CHUNK_SECONDS, FrameRate, Plan, PlanError, plan_chunks};
    use crate::source::{ExportSource, FrameKey, FrameSink, SinkError, Span};

    struct Timeline {
        cuts: Vec<u64>,
        unknown: Span,
    }

    impl ExportSource for Timeline {
        type Frame = ();
        type Error = SinkError;

        fn cuts(&self) -> Vec<u64> {
            self.cuts.clone()
        }

        fn frame_key(&self, index: u64) -> Option<FrameKey> {
            (!self.unknown.contains(index)).then_some(FrameKey::new([0; 32]))
        }

        fn render_spans(&mut self, _: &[Span], _: &mut dyn FrameSink<()>) -> Result<(), SinkError> {
            Ok(())
        }
    }

    fn timeline(cuts: &[u64]) -> Timeline {
        Timeline { cuts: cuts.to_vec(), unknown: Span::new(0, 0) }
    }

    fn starts(plan: &Plan) -> Vec<u64> {
        plan.chunks().iter().map(|chunk| chunk.frames.start).collect()
    }

    fn assert_tiles(plan: &Plan, range: Span) {
        let chunks = plan.chunks();
        assert_eq!(chunks.first().map(|c| c.frames.start), Some(range.start));
        assert_eq!(chunks.last().map(|c| c.frames.end), Some(range.end));
        assert!(chunks.windows(2).all(|w| w[0].frames.end == w[1].frames.start));
        assert!(chunks.iter().all(|c| !c.frames.is_empty()));
    }

    #[test]
    fn fractional_rate_grid_does_not_drift() -> Result<(), PlanError> {
        let rate = FrameRate::new(30000, 1001).ok_or(PlanError::EmptyRange(Span::new(0, 0)))?;
        let hour = Span::new(0, 107_892);
        let plan = plan_chunks(&timeline(&[]), rate, hour)?;
        assert_tiles(&plan, hour);
        let exact = |k: u64| k as f64 * f64::from(CHUNK_SECONDS) * 30000.0 / 1001.0;
        for (k, chunk) in plan.chunks().iter().enumerate() {
            assert!((chunk.frames.start as f64 - exact(k as u64)).abs() < 1.0, "chunk {k} drifted");
        }
        Ok(())
    }

    #[test]
    fn trims_keep_the_full_grid_and_cuts_restart_it() -> Result<(), PlanError> {
        let rate = FrameRate::new(25, 1).ok_or(PlanError::EmptyRange(Span::new(0, 0)))?;
        let source = timeline(&[130, 130, 9_999, 0]);
        let full = plan_chunks(&source, rate, Span::new(0, 400))?;
        assert!(starts(&full).contains(&130));
        assert!(starts(&full).contains(&(130 + 50)), "the grid restarts at the cut");
        assert!(!starts(&full).contains(&150), "the old grid stops at the cut");

        let trim = Span::new(77, 311);
        let trimmed = plan_chunks(&source, rate, trim)?;
        assert_tiles(&trimmed, trim);
        assert!(starts(&trimmed)[1..].iter().all(|start| starts(&full).contains(start)));
        assert_eq!(trimmed.spans(), vec![trim]);
        Ok(())
    }

    #[test]
    fn a_chunk_with_any_unknown_key_is_not_keyed() -> Result<(), PlanError> {
        let rate = FrameRate::new(30, 1).ok_or(PlanError::EmptyRange(Span::new(0, 0)))?;
        let source = Timeline { cuts: Vec::new(), unknown: Span::new(61, 62) };
        let plan = plan_chunks(&source, rate, Span::new(0, 180))?;
        let keyed: Vec<bool> = plan.chunks().iter().map(|chunk| chunk.keyed).collect();
        assert_eq!(keyed, [true, false, true]);
        Ok(())
    }

    #[test]
    fn slow_rates_and_bad_input() -> Result<(), PlanError> {
        assert_eq!(FrameRate::new(30, 0), None);
        let quarter = FrameRate::new(1, 4).ok_or(PlanError::EmptyRange(Span::new(0, 0)))?;
        let range = Span::new(0, 5);
        assert_tiles(&plan_chunks(&timeline(&[]), quarter, range)?, range);
        assert_eq!(plan_chunks(&timeline(&[]), quarter, Span::new(5, 5)), Err(PlanError::EmptyRange(Span::new(5, 5))));

        // Far trims cost one step per chunk, not per grid boundary before them.
        let slowest = FrameRate::new(1, u32::MAX).ok_or(PlanError::EmptyRange(Span::new(0, 0)))?;
        let one = Span::new(0, 1);
        assert_tiles(&plan_chunks(&timeline(&[]), slowest, one)?, one);
        let far = Span::new(u64::MAX - 3, u64::MAX);
        assert_tiles(&plan_chunks(&timeline(&[]), quarter, far)?, far);
        Ok(())
    }
}
