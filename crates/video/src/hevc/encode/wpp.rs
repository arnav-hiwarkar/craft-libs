//! Wavefront parallel processing (H.265 7.3.8.1, 9.3.1, 9.3.2.4): every CTU row is its own CABAC
//! substream, which starts from the contexts stored after the second CTU of the row above (fresh
//! contexts in a picture one CTU wide). A CTU reads only the row above it up to one CTU to the
//! right and the CTUs to its left, so with the `threads` feature several rows are coded at once,
//! each at least two CTUs behind the row above. The bytes do not depend on the number of workers:
//! the serial path below is the oracle.

use crate::hevc::encode::cabac::{CabacEncoder, Contexts, Sink};
#[cfg(feature = "threads")]
use crate::hevc::encode::frame::CtuEdge;
use crate::hevc::encode::frame::FrameCoder;
use craft_media::bitstream::BitWriter;
#[cfg(feature = "threads")]
use std::sync::atomic::{AtomicUsize, Ordering};
#[cfg(feature = "threads")]
use std::sync::{Mutex, OnceLock, PoisonError};

/// Codes the picture in `fc` as one substream per CTU row, starting from the slice's initial
/// contexts `init`, with up to `workers` rows at once (`threads` feature). Returns each row's
/// substream as RBSP bytes (no emulation prevention; each ends with its byte alignment) and the
/// luma samples coded by static-block reuse. `fc` holds the reconstruction before deblocking.
pub fn encode_rows(fc: &mut FrameCoder, init: Contexts, workers: usize) -> (Vec<Vec<u8>>, u64) {
    #[cfg(feature = "threads")]
    {
        if workers > 1 && fc.ctus().1 > 1 {
            return parallel(fc, init, workers);
        }
    }
    #[cfg(not(feature = "threads"))]
    let _ = workers;
    serial(fc, init)
}

/// Contexts at the start of CTU row `cy`: the slice's initial contexts in the first row and in a
/// picture one CTU wide (the CTU above and to the right is outside it), otherwise `above()`, the
/// contexts stored after CTU 1 of the row above.
fn row_contexts(init: Contexts, wctb: usize, cy: usize, above: impl FnOnce() -> Contexts) -> Contexts {
    if cy == 0 || wctb == 1 { init } else { above() }
}

/// Codes CTU row `cy` of `fc` into a new substream that starts from `ctx`. `before(fc, cx)` runs
/// before CTU `cx` is coded, `after(fc, cx, ctx)` after it with the contexts at its end. Returns
/// the substream and the luma samples coded by static-block reuse.
fn code_row<'a>(
    fc: &mut FrameCoder<'a>,
    cy: usize,
    ctx: Contexts,
    mut before: impl FnMut(&mut FrameCoder<'a>, usize),
    mut after: impl FnMut(&FrameCoder<'a>, usize, &Contexts),
) -> (Vec<u8>, u64) {
    let (wctb, hctb) = fc.ctus();
    let last_row = cy + 1 == hctb;
    let mut enc = CabacEncoder::new(BitWriter::new(), ctx);
    let mut reused = 0;
    for cx in 0..wctb {
        before(fc, cx);
        reused += fc.encode_ctu(cx, cy, &mut enc);
        enc.terminate((last_row && cx + 1 == wctb) as u32); // end_of_slice_segment_flag
        after(fc, cx, &enc.ctx);
    }
    if !last_row {
        // end_of_subset_one_bit; finish() flushes and writes the byte_alignment().
        enc.terminate(1);
    }
    (enc.finish().finish(), reused)
}

/// All rows in order on the full-picture coder.
fn serial(fc: &mut FrameCoder, init: Contexts) -> (Vec<Vec<u8>>, u64) {
    let (wctb, hctb) = fc.ctus();
    let mut subs = Vec::with_capacity(hctb);
    let mut reused = 0;
    let mut stored = init;
    for cy in 0..hctb {
        let ctx = row_contexts(init, wctb, cy, || stored);
        let (sub, r) = code_row(
            fc,
            cy,
            ctx,
            |_, _| {},
            |_, cx, ctx| {
                if cx == 1 {
                    stored = *ctx;
                }
            },
        );
        subs.push(sub);
        reused += r;
    }
    (subs, reused)
}

/// Rows on `min(workers, rows)` rayon tasks, each with its own band coder ([`Wave::task`]).
/// Memory: one band per task, not one picture, plus the four-line edges of the CTU rows above the
/// last (a sixteenth of the picture's samples), kept until the picture is coded.
#[cfg(feature = "threads")]
fn parallel(fc: &mut FrameCoder, init: Contexts, workers: usize) -> (Vec<Vec<u8>>, u64) {
    let (wctb, hctb) = fc.ctus();
    let bands: Vec<FrameCoder> = (0..workers.min(hctb)).map(|_| fc.band()).collect();
    let wave = Wave {
        wctb,
        hctb,
        init,
        next: AtomicUsize::new(0),
        edges: (0..wctb * (hctb - 1)).map(|_| OnceLock::new()).collect(),
        sync: (0..hctb).map(|_| OnceLock::new()).collect(),
        done: Mutex::new(Done { fc, subs: vec![Vec::new(); hctb], reused: 0 }),
    };
    let w = &wave;
    rayon::scope(|s| {
        for band in bands {
            s.spawn(move |_| w.task(band));
        }
    });
    let mut d = wave.done.lock().unwrap_or_else(PoisonError::into_inner);
    (std::mem::take(&mut d.subs), d.reused)
}

/// What the row tasks hand back: rows written into the full-picture coder, substreams by row.
#[cfg(feature = "threads")]
struct Done<'f, 'a> {
    fc: &'f mut FrameCoder<'a>,
    subs: Vec<Vec<u8>>,
    reused: u64,
}

/// State the row tasks share.
#[cfg(feature = "threads")]
struct Wave<'f, 'a> {
    wctb: usize,
    hctb: usize,
    init: Contexts,
    /// The next row to code.
    next: AtomicUsize,
    /// [`FrameCoder::edge`] of every CTU above the last row, set once it is coded.
    edges: Vec<OnceLock<CtuEdge>>,
    /// Contexts after CTU 1 of each row (pictures at least two CTUs wide).
    sync: Vec<OnceLock<Contexts>>,
    done: Mutex<Done<'f, 'a>>,
}

#[cfg(feature = "threads")]
impl<'a> Wave<'_, 'a> {
    /// One task: takes the next row from the shared counter until none is left. Rows are taken in
    /// increasing order, so the lowest row in flight never waits (a fixed split of rows over tasks
    /// could wait on a row whose task the pool has not started).
    fn task(&self, mut band: FrameCoder<'a>) {
        let _unblock = Unblock(self);
        loop {
            let cy = self.next.fetch_add(1, Ordering::Relaxed);
            if cy >= self.hctb {
                break;
            }
            self.row(&mut band, cy);
        }
    }

    /// Codes row `cy` in `band`: at the start it waits for the contexts stored after CTU 1 of the
    /// row above; before CTU `cx` it waits for CTU `min(cx + 1, W - 1)` of the row above.
    fn row(&self, band: &mut FrameCoder<'a>, cy: usize) {
        band.start_row(cy);
        let ctx = row_contexts(self.init, self.wctb, cy, || *self.sync[cy - 1].wait());
        // Edges of the row above already copied into the band.
        let mut copied = 0;
        let (sub, reused) = code_row(band, cy, ctx, |b, cx| self.take_edges(b, cy, cx, &mut copied), |b, cx, ctx| self.publish(b, cy, cx, ctx));
        let mut d = self.done.lock().unwrap_or_else(PoisonError::into_inner);
        band.write_back(&mut *d.fc, cy);
        d.subs[cy] = sub;
        d.reused += reused;
    }

    /// Copies into `band` the edges of row `cy - 1` up to CTU `min(cx + 1, W - 1)`, from `*copied` on.
    fn take_edges(&self, band: &mut FrameCoder<'a>, cy: usize, cx: usize, copied: &mut usize) {
        if cy == 0 {
            return;
        }
        while *copied <= (cx + 1).min(self.wctb - 1) {
            band.put_edge(*copied, cy - 1, self.edges[(cy - 1) * self.wctb + *copied].wait());
            *copied += 1;
        }
    }

    /// After CTU (`cx`, `cy`): stores the row's sync contexts after CTU 1 and the CTU's edge for the
    /// row below.
    fn publish(&self, band: &FrameCoder<'a>, cy: usize, cx: usize, ctx: &Contexts) {
        if cx == 1 {
            let _ = self.sync[cy].set(*ctx);
        }
        if cy + 1 < self.hctb {
            let _ = self.edges[cy * self.wctb + cx].set(band.edge(cx, cy));
        }
    }
}

/// If a task panics, fills every slot it may have left empty, so the tasks waiting on it end (with
/// a panic of their own) and the scope returns the panic instead of hanging.
#[cfg(feature = "threads")]
struct Unblock<'w, 'f, 'a>(&'w Wave<'f, 'a>);

#[cfg(feature = "threads")]
impl Drop for Unblock<'_, '_, '_> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            for e in &self.0.edges {
                let _ = e.set(CtuEdge::default());
            }
            for s in &self.0.sync {
                let _ = s.set(self.0.init);
            }
        }
    }
}
