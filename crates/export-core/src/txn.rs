//! One-shot transactions for native file output and in-memory exports.

use std::io::{self, Cursor, Seek, Write};
#[cfg(not(target_arch = "wasm32"))]
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

/// Seekable encoder output. Muxers can patch headers before the transaction commits.
pub trait OutputWriter: Write + Seek {}
impl<T: Write + Seek> OutputWriter for T {}

/// Where one completed export will be published.
pub struct OutputTxn {
    destination: Destination,
}

enum Destination {
    #[cfg(not(target_arch = "wasm32"))]
    File {
        path: PathBuf,
        estimated_bytes: Option<u64>,
    },
    Memory,
}

/// Data returned by a successful transaction.
#[derive(Debug)]
pub struct Committed<T> {
    /// The encoder callback's result.
    pub value: T,
    /// The complete bytes for a memory destination.
    pub memory_bytes: Option<Vec<u8>>,
}

impl OutputTxn {
    /// Stage output beside `path` and atomically replace the destination on success.
    /// The optional estimate is the full size of the staging file in bytes.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn file(path: impl Into<PathBuf>, estimated_bytes: Option<u64>) -> Self {
        Self { destination: Destination::File { path: path.into(), estimated_bytes } }
    }

    /// Keep output in memory and hand it to the caller on success.
    pub fn memory() -> Self {
        Self { destination: Destination::Memory }
    }

    /// Run the writer and publish its completed output.
    ///
    /// File pre-flight and stage creation run before `encode`. Cancellation observed
    /// before publication returns `Interrupted`. A long encoder callback should also
    /// check the flag at its normal cancellation points. File publication is the rename
    /// and cancellation observed after it cannot undo it.
    ///
    /// A writer error or panic discards the stage, preserving the destination.
    /// Abrupt process exit preserves the destination and can leave an orphan stage.
    /// A caller that owns the output directory can recover it with
    /// `craft_atomic::sweep_temp_files` after the workers stop or with an appropriate
    /// minimum age. A rename followed by failed directory flush is identifiable with
    /// `craft_atomic::written_but_not_flushed`.
    pub fn write<T>(self, cancelled: &AtomicBool, encode: impl FnOnce(&mut dyn OutputWriter) -> io::Result<T>) -> io::Result<Committed<T>> {
        check_cancelled(cancelled)?;
        match self.destination {
            #[cfg(not(target_arch = "wasm32"))]
            Destination::File { path, estimated_bytes } => write_file(path, estimated_bytes, cancelled, encode),
            Destination::Memory => {
                let mut buffer = Cursor::new(Vec::new());
                let value = encode(&mut buffer)?;
                check_cancelled(cancelled)?;
                Ok(Committed { value, memory_bytes: Some(buffer.into_inner()) })
            }
        }
    }
}

fn check_cancelled(cancelled: &AtomicBool) -> io::Result<()> {
    if cancelled.load(Ordering::Relaxed) {
        return Err(io::Error::new(io::ErrorKind::Interrupted, "export cancelled"));
    }
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
fn write_file<T>(
    path: PathBuf,
    estimated_bytes: Option<u64>,
    cancelled: &AtomicBool,
    encode: impl FnOnce(&mut dyn OutputWriter) -> io::Result<T>,
) -> io::Result<Committed<T>> {
    use std::cell::Cell;
    use std::io::BufWriter;
    use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};

    let estimate = Cell::new(estimated_bytes);
    let mut value = None;
    let mut panic = None;
    let write = craft_atomic::atomic_write_checked(
        &path,
        |file| match catch_unwind(AssertUnwindSafe(|| {
            check_cancelled(cancelled)?;
            let mut writer = BufWriter::new(file);
            let result = encode(&mut writer).and_then(|value| {
                check_cancelled(cancelled)?;
                writer.flush()?;
                Ok(value)
            });
            // On failure the encoder may have left buffered bytes. Discard them before cleanup.
            let _ = writer.into_parts();
            result
        })) {
            Ok(result) => {
                value = Some(result?);
                Ok(())
            }
            Err(payload) => {
                // Return through atomic's normal error path to remove the stage, then unwind.
                panic = Some(payload);
                Err(io::Error::other("export writer panicked"))
            }
        },
        |resolved| {
            check_cancelled(cancelled)?;
            // Recheck access at commit. The space estimate only applies before staging.
            craft_platform::output_probe::check_output(resolved, estimate.take())?;
            check_cancelled(cancelled)
        },
    );
    if let Some(payload) = panic {
        resume_unwind(payload);
    }
    write?;
    let value = value.ok_or_else(|| io::Error::other("output committed without an encoder result"))?;
    Ok(Committed { value, memory_bytes: None })
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "txn_tests.rs"]
mod tests;
