//! What an app implements to export through the planner: its cuts, frame keys and a
//! renderer that pushes requested frames into a [`FrameSink`].

use std::fmt;

/// A half-open range `start..end` of frame indices on the source timeline.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
#[non_exhaustive]
pub struct Span {
    /// First frame in the span.
    pub start: u64,
    /// One past the last frame in the span.
    pub end: u64,
}

impl Span {
    /// The frames `start..end`.
    pub const fn new(start: u64, end: u64) -> Self {
        Self { start, end }
    }

    /// Number of frames in the span (zero when `end <= start`).
    pub const fn len(&self) -> u64 {
        self.end.saturating_sub(self.start)
    }

    /// Whether the span holds no frame.
    pub const fn is_empty(&self) -> bool {
        self.end <= self.start
    }

    /// Whether `index` lies in the span.
    pub const fn contains(&self, index: u64) -> bool {
        self.start <= index && index < self.end
    }
}

/// App-supplied identity of one frame's rendered content: equal keys promise equal pixels.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct FrameKey([u8; 32]);

impl FrameKey {
    /// A key from the app's 32-byte content digest.
    pub const fn new(digest: [u8; 32]) -> Self {
        Self(digest)
    }

    /// The digest bytes.
    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

/// Why the exporter refused a frame. The source stops rendering at the first refusal.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum SinkError {
    /// The export was cancelled; no further frames are admitted.
    Cancelled,
    /// The frame is not the next one the plan asked for (`None`: the plan wants no more).
    Unexpected { index: u64, expected: Option<u64> },
    /// The source finished without rendering every requested frame; `next` is the first missing one.
    Missing { next: u64 },
}

impl fmt::Display for SinkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cancelled => f.write_str("export cancelled"),
            Self::Unexpected { index, expected: Some(expected) } => {
                write!(f, "frame {index} was not requested; expected frame {expected}")
            }
            Self::Unexpected { index, expected: None } => write!(f, "frame {index} was not requested; the plan is complete"),
            Self::Missing { next } => write!(f, "the source stopped before frame {next}"),
        }
    }
}

impl std::error::Error for SinkError {}

/// Receives rendered frames in plan order.
pub trait FrameSink<F> {
    /// Hands frame `index` to the exporter, blocking while the render budget is full.
    fn push(&mut self, index: u64, frame: F) -> Result<(), SinkError>;
}

/// An app's timeline as the exporter sees it.
pub trait ExportSource {
    /// A rendered frame, in whatever form the app produces it.
    type Frame;
    /// The app's render error; sink refusals convert into it.
    type Error: From<SinkError>;

    /// Frames where content changes discontinuously. Chunks restart at each cut.
    fn cuts(&self) -> Vec<u64> {
        Vec::new()
    }

    /// Content key of frame `index`, or `None` when the app cannot vouch for it.
    fn frame_key(&self, _index: u64) -> Option<FrameKey> {
        None
    }

    /// Renders every frame of `spans`, in order, into `sink`, and returns the first sink error.
    fn render_spans(&mut self, spans: &[Span], sink: &mut dyn FrameSink<Self::Frame>) -> Result<(), Self::Error>;
}
