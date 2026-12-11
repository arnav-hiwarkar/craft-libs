//! Streams a plan's frames from the app's renderer to the encoder through a bounded queue,
//! so the encoder sets the pace and a cancelled export stops admitting frames.

use std::collections::VecDeque;
use std::num::NonZeroUsize;
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};

use crate::plan::Plan;
use crate::source::{ExportSource, FrameSink, SinkError, Span};

/// How much rendered work the app may hold ahead of the encoder.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct RenderBudget {
    /// Frames pushed but not yet taken by the encoder.
    pub frames_in_flight: NonZeroUsize,
}

impl RenderBudget {
    /// A budget of `frames_in_flight` queued frames.
    pub const fn new(frames_in_flight: NonZeroUsize) -> Self {
        Self { frames_in_flight }
    }
}

struct State<F> {
    frames: VecDeque<(u64, F)>,
    done: bool,
    cancelled: bool,
}

/// A bounded, cancellable queue of rendered frames between one renderer and one encoder,
/// for one export job: once [`render_plan`] finishes or cancels it, it admits no more frames.
pub struct FrameQueue<F> {
    capacity: usize,
    state: Mutex<State<F>>,
    changed: Condvar,
}

impl<F> FrameQueue<F> {
    /// An empty queue holding at most `budget.frames_in_flight` frames.
    pub fn new(budget: RenderBudget) -> Self {
        let state = State { frames: VecDeque::new(), done: false, cancelled: false };
        Self { capacity: budget.frames_in_flight.get(), state: Mutex::new(state), changed: Condvar::new() }
    }

    fn lock(&self) -> MutexGuard<'_, State<F>> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn wait<'a>(&self, guard: MutexGuard<'a, State<F>>) -> MutexGuard<'a, State<F>> {
        self.changed.wait(guard).unwrap_or_else(PoisonError::into_inner)
    }

    /// Stops admissions, drops queued frames and wakes both sides. Either side may call it.
    pub fn cancel(&self) {
        let dropped = {
            let mut state = self.lock();
            state.cancelled = true;
            std::mem::take(&mut state.frames)
        };
        self.changed.notify_all();
        // Frames may own app resources whose cleanup touches this queue: drop them unlocked.
        drop(dropped);
    }

    /// Whether [`cancel`](Self::cancel) was called.
    pub fn is_cancelled(&self) -> bool {
        self.lock().cancelled
    }

    /// The next frame in plan order, blocking until one arrives. `None` once the renderer
    /// finished and the queue drained, or the export was cancelled.
    pub fn pop(&self) -> Option<(u64, F)> {
        let mut state = self.lock();
        loop {
            if state.cancelled {
                return None;
            }
            if let Some(frame) = state.frames.pop_front() {
                self.changed.notify_all();
                return Some(frame);
            }
            if state.done {
                return None;
            }
            state = self.wait(state);
        }
    }

    fn push(&self, index: u64, frame: F) -> Result<(), SinkError> {
        let mut state = self.lock();
        while !state.cancelled && !state.done && state.frames.len() >= self.capacity {
            state = self.wait(state);
        }
        if state.cancelled || state.done {
            return Err(SinkError::Cancelled);
        }
        state.frames.push_back((index, frame));
        self.changed.notify_all();
        Ok(())
    }

    fn finish(&self) {
        self.lock().done = true;
        self.changed.notify_all();
    }
}

/// Admits exactly the plan's frames, in order, into a [`FrameQueue`].
struct PlanSink<'a, F> {
    queue: &'a FrameQueue<F>,
    spans: &'a [Span],
    next: Option<u64>,
    span: usize,
}

impl<F> PlanSink<'_, F> {
    fn advance(&mut self, index: u64) {
        self.next = match self.spans.get(self.span) {
            Some(span) if index + 1 < span.end => Some(index + 1),
            _ => {
                self.span += 1;
                self.spans.get(self.span).map(|span| span.start)
            }
        };
    }
}

impl<F> FrameSink<F> for PlanSink<'_, F> {
    fn push(&mut self, index: u64, frame: F) -> Result<(), SinkError> {
        if self.next != Some(index) {
            return Err(SinkError::Unexpected { index, expected: self.next });
        }
        self.queue.push(index, frame)?;
        self.advance(index);
        Ok(())
    }
}

/// Has `source` render the plan's spans into `queue`, then marks the queue finished.
/// A render error, a refused frame or a short render cancels the queue so the encoder stops.
/// A queue serves one job: a second render into it is refused as [`SinkError::Cancelled`].
pub fn render_plan<S: ExportSource + ?Sized>(source: &mut S, plan: &Plan, queue: &FrameQueue<S::Frame>) -> Result<(), S::Error> {
    let spans = plan.spans();
    let mut sink = PlanSink { queue, spans: &spans, next: spans.first().map(|span| span.start), span: 0 };
    let result = source.render_spans(&spans, &mut sink).and_then(|()| match sink.next {
        Some(next) => Err(SinkError::Missing { next }.into()),
        None => Ok(()),
    });
    if result.is_ok() {
        queue.finish()
    } else {
        queue.cancel()
    }
    result
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroUsize;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::thread;

    use super::{FrameQueue, RenderBudget, render_plan};
    use crate::plan::{FrameRate, Plan, plan_chunks};
    use crate::source::{ExportSource, FrameSink, SinkError, Span};

    /// A fake app: renders whatever spans it is asked for, counting each frame it pushes.
    #[derive(Default)]
    struct FakeApp {
        asked: Vec<Span>,
        rendered: Arc<AtomicU64>,
        extra: Option<u64>,
        stop_after: Option<u64>,
    }

    impl ExportSource for FakeApp {
        type Frame = u64;
        type Error = SinkError;

        fn cuts(&self) -> Vec<u64> {
            vec![100]
        }

        fn render_spans(&mut self, spans: &[Span], sink: &mut dyn FrameSink<u64>) -> Result<(), SinkError> {
            self.asked.extend_from_slice(spans);
            if let Some(extra) = self.extra {
                sink.push(extra, extra)?;
            }
            for index in spans.iter().flat_map(|span| span.start..span.end) {
                if self.stop_after.is_some_and(|stop| index >= stop) {
                    return Ok(());
                }
                sink.push(index, index)?;
                self.rendered.fetch_add(1, Ordering::SeqCst);
            }
            Ok(())
        }
    }

    fn plan(range: Span) -> Result<Plan, Box<dyn std::error::Error>> {
        let rate = FrameRate::new(30000, 1001).ok_or("rate")?;
        Ok(plan_chunks(&FakeApp::default(), rate, range)?)
    }

    fn bounded(frames: usize) -> FrameQueue<u64> {
        FrameQueue::new(RenderBudget::new(NonZeroUsize::MIN.saturating_add(frames - 1)))
    }

    #[test]
    fn the_app_renders_only_the_requested_range_within_the_budget() -> Result<(), Box<dyn std::error::Error>> {
        let range = Span::new(37, 260);
        let plan = plan(range)?;
        let queue = bounded(3);
        let mut app = FakeApp::default();
        let rendered = Arc::clone(&app.rendered);
        let mut received = Vec::new();
        let result = thread::scope(|scope| {
            let render = scope.spawn(|| render_plan(&mut app, &plan, &queue));
            while let Some((index, frame)) = queue.pop() {
                received.push((index, frame, rendered.load(Ordering::SeqCst)));
            }
            render.join()
        });
        assert_eq!(result.map_err(|_| "render thread panicked")?, Ok(()));
        assert_eq!(app.asked, vec![range]);
        let indices: Vec<u64> = received.iter().map(|&(index, _, _)| index).collect();
        assert_eq!(indices, (range.start..range.end).collect::<Vec<_>>());
        assert!(received.iter().all(|&(index, frame, _)| index == frame));
        // Frames admitted by each pop are at most the ones taken so far plus the budget.
        let taken = 1..;
        assert!(received.iter().zip(taken).all(|(&(_, _, admitted), taken)| admitted <= taken + 3), "ran past the budget");
        Ok(())
    }

    #[test]
    fn cancelling_stops_admissions() -> Result<(), Box<dyn std::error::Error>> {
        let plan = plan(Span::new(0, 300))?;
        let queue = bounded(2);
        let mut app = FakeApp::default();
        let result = thread::scope(|scope| {
            let render = scope.spawn(|| render_plan(&mut app, &plan, &queue));
            for _ in 0..5 {
                queue.pop();
            }
            queue.cancel();
            render.join()
        });
        assert_eq!(result.map_err(|_| "render thread panicked")?, Err(SinkError::Cancelled));
        assert!(app.rendered.load(Ordering::SeqCst) <= 5 + 2, "frames were admitted after the cancel");
        assert_eq!(queue.pop(), None);
        Ok(())
    }

    #[test]
    fn unrequested_and_missing_frames_fail_the_render() -> Result<(), Box<dyn std::error::Error>> {
        let plan = plan(Span::new(10, 20))?;
        let mut stray = FakeApp { extra: Some(25), ..FakeApp::default() };
        let queue = bounded(64);
        assert_eq!(render_plan(&mut stray, &plan, &queue), Err(SinkError::Unexpected { index: 25, expected: Some(10) }));
        assert!(queue.is_cancelled());

        let mut short = FakeApp { stop_after: Some(15), ..FakeApp::default() };
        let queue = bounded(64);
        assert_eq!(render_plan(&mut short, &plan, &queue), Err(SinkError::Missing { next: 15 }));
        assert_eq!(queue.pop(), None);

        let queue = bounded(64);
        assert_eq!(render_plan(&mut FakeApp::default(), &plan, &queue), Ok(()));
        assert_eq!(render_plan(&mut FakeApp::default(), &plan, &queue), Err(SinkError::Cancelled), "one job per queue");
        Ok(())
    }
}
