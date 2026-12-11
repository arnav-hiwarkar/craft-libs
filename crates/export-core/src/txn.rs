//! Transactions for native file output and in-memory exports.

#[cfg(not(target_arch = "wasm32"))]
use std::fs::{self, File};
#[cfg(not(target_arch = "wasm32"))]
use std::io::BufWriter;
use std::io::{self, Cursor, Read, Seek, SeekFrom, Write};
#[cfg(not(target_arch = "wasm32"))]
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// Seekable encoder output. Muxers can patch headers before the transaction commits.
pub trait OutputWriter: Write + Seek {}
impl<T: Write + Seek> OutputWriter for T {}

/// The stream interface exposed by members of a transaction group.
pub trait OutputStream: Read + OutputWriter {}
impl<T: Read + OutputWriter> OutputStream for T {}

/// Cancellation flag for a staged output. A stepped job can own its flag through an `Arc`.
#[derive(Clone)]
pub struct Cancellation<'a>(CancellationFlag<'a>);

#[derive(Clone)]
enum CancellationFlag<'a> {
    Borrowed(&'a AtomicBool),
    Owned(Arc<AtomicBool>),
}

impl<'a> From<&'a AtomicBool> for Cancellation<'a> {
    fn from(flag: &'a AtomicBool) -> Self {
        Self(CancellationFlag::Borrowed(flag))
    }
}

impl From<Arc<AtomicBool>> for Cancellation<'_> {
    fn from(flag: Arc<AtomicBool>) -> Self {
        Self(CancellationFlag::Owned(flag))
    }
}

impl Cancellation<'_> {
    fn check(&self) -> io::Result<()> {
        let flag = match &self.0 {
            CancellationFlag::Borrowed(flag) => *flag,
            CancellationFlag::Owned(flag) => flag.as_ref(),
        };
        check_cancelled(flag)
    }
}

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
    #[cfg(not(target_arch = "wasm32"))]
    Reserved {
        file: File,
        path: PathBuf,
        estimated_bytes: Option<u64>,
    },
    Memory,
}

/// Data returned by a successful transaction.
#[derive(Debug)]
pub struct Committed<T> {
    /// The encoder callback's result, or unit for a staged commit.
    pub value: T,
    /// The complete bytes for a memory destination.
    pub memory_bytes: Option<Vec<u8>>,
}

impl OutputTxn {
    /// Stage output beside `path` and atomically replace the destination on success.
    /// The optional estimate is the full size of the export in bytes. `write` needs one
    /// stage of that size. `begin` also needs space for the checked publication copy.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn file(path: impl Into<PathBuf>, estimated_bytes: Option<u64>) -> Self {
        Self { destination: Destination::File { path: path.into(), estimated_bytes } }
    }

    /// Publish into a freshly reserved, empty file opened for writing without append mode.
    ///
    /// The reservation and its path must be under the caller's exclusive control. Commit
    /// copies into this handle in place. The path remains an empty placeholder until commit,
    /// and a crash during the copy can leave a partial file.
    /// On supported Unix platforms a replaced path is detected before and after publication.
    /// The caller owns the reservation and may remove the empty placeholder on failure.
    /// If the surrounding folder refuses stage creation, the system temp directory is used.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn reserved(file: File, path: impl Into<PathBuf>) -> Self {
        Self::reserved_with_estimate(file, path, None)
    }

    /// Reserve a file as in [`Self::reserved`], with the estimated export size in bytes.
    ///
    /// Preflight checks room for both the stage and the copy into the reservation.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn reserved_with_estimate(file: File, path: impl Into<PathBuf>, estimated_bytes: Option<u64>) -> Self {
        Self { destination: Destination::Reserved { file, path: path.into(), estimated_bytes } }
    }

    /// Keep output in memory and hand it to the caller on success.
    pub fn memory() -> Self {
        Self { destination: Destination::Memory }
    }

    /// Check the destination and open a stage before rendering starts.
    ///
    /// The returned stream can be read, written and sought between rendering steps.
    /// Ordinary files are copied from the stage into checked atomic publication at commit.
    /// Dropping the stream discards the stage. Abrupt process exit can leave a temporary file
    /// recoverable via `craft_atomic::sweep_temp_files` once the workers stop.
    pub fn begin<'a>(self, cancelled: impl Into<Cancellation<'a>>) -> io::Result<Stage<'a>> {
        let cancelled = cancelled.into();
        cancelled.check()?;
        let storage = match self.destination {
            #[cfg(not(target_arch = "wasm32"))]
            Destination::File { path, estimated_bytes } => {
                let target = FileTarget::resolve(path, |resolved| check_staged_output(resolved, estimated_bytes))?;
                Storage::File(FileStage::new(FileDestination::Replace(target))?)
            }
            #[cfg(not(target_arch = "wasm32"))]
            Destination::Reserved { file, path, estimated_bytes } => {
                let target = FileTarget::resolve(path, |resolved| {
                    check_reservation(resolved, &file)?;
                    check_staged_output(resolved, estimated_bytes)
                })?;
                Storage::File(FileStage::new(FileDestination::Reserved { target, file })?)
            }
            Destination::Memory => Storage::Memory(Cursor::new(Vec::new())),
        };
        cancelled.check()?;
        Ok(Stage { storage, cancelled })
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
            #[cfg(not(target_arch = "wasm32"))]
            destination @ Destination::Reserved { .. } => {
                let mut stage = Self { destination }.begin(cancelled)?;
                let value = encode(&mut stage)?;
                let committed = stage.commit()?;
                Ok(Committed { value, memory_bytes: committed.memory_bytes })
            }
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

enum Storage {
    #[cfg(not(target_arch = "wasm32"))]
    File(FileStage),
    Memory(Cursor<Vec<u8>>),
}

/// An unpublished stream. Commit consumes it. Drop discards its temporary storage.
pub struct Stage<'a> {
    storage: Storage,
    cancelled: Cancellation<'a>,
}

impl Stage<'_> {
    /// Publish the contents or return them for a memory destination.
    ///
    /// A file replacement becomes visible at rename. If the following directory flush
    /// fails, `craft_atomic::written_but_not_flushed` identifies that failure.
    /// A reserved file is populated in place. Cancellation during the copy empties it again.
    pub fn commit(self) -> io::Result<Committed<()>> {
        let mut stage = self;
        stage.publish()?;
        Ok(stage.into_committed())
    }

    fn publish(&mut self) -> io::Result<()> {
        self.cancelled.check()?;
        #[cfg(not(target_arch = "wasm32"))]
        if let Storage::File(stage) = &mut self.storage {
            stage.publish(&self.cancelled)?;
        }
        Ok(())
    }

    fn into_committed(self) -> Committed<()> {
        let memory_bytes = match self.storage {
            #[cfg(not(target_arch = "wasm32"))]
            Storage::File(_) => None,
            Storage::Memory(bytes) => Some(bytes.into_inner()),
        };
        Committed { value: (), memory_bytes }
    }
}

impl Read for Stage<'_> {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        match &mut self.storage {
            #[cfg(not(target_arch = "wasm32"))]
            Storage::File(stage) => {
                stage.writer.flush()?;
                stage.writer.get_ref().read(bytes)
            }
            Storage::Memory(cursor) => cursor.read(bytes),
        }
    }
}

impl Write for Stage<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        match &mut self.storage {
            #[cfg(not(target_arch = "wasm32"))]
            Storage::File(stage) => stage.writer.write(bytes),
            Storage::Memory(cursor) => cursor.write(bytes),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match &mut self.storage {
            #[cfg(not(target_arch = "wasm32"))]
            Storage::File(stage) => stage.writer.flush(),
            Storage::Memory(cursor) => cursor.flush(),
        }
    }
}

impl Seek for Stage<'_> {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        match &mut self.storage {
            #[cfg(not(target_arch = "wasm32"))]
            Storage::File(stage) => stage.writer.seek(position),
            Storage::Memory(cursor) => cursor.seek(position),
        }
    }
}

/// Outputs preflighted and written as one export, such as an OP-Atom picture and its audio files.
///
/// Commit prepares all backups before publishing in input order. Readers can see individual
/// files change before the whole group finishes. If one publication fails, earlier members
/// are restored in reverse order. This requires exclusive control of the destination names
/// during commit. Replacing existing files in a group requires hard-link support so the
/// original files can be restored with their metadata intact. A process crash can leave a
/// partial group and hidden `.old` backups. Rollback I/O errors report any retained backup path.
pub struct TxnGroup<'a> {
    stages: Vec<Stage<'a>>,
}

impl<'a> TxnGroup<'a> {
    /// Open every stage before handing the group to the renderer.
    pub fn begin(outputs: impl IntoIterator<Item = OutputTxn>, cancelled: impl Into<Cancellation<'a>>) -> io::Result<Self> {
        let cancelled = cancelled.into();
        cancelled.check()?;
        let stages = outputs.into_iter().map(|output| output.begin(cancelled.clone())).collect::<io::Result<Vec<_>>>()?;
        Self::from_stages(stages)
    }

    /// Collect stages returned by muxers that owned their output streams.
    ///
    /// Existing replacement destinations are checked for hard-link support as the group forms.
    /// Use [`Self::begin`] to run that check before rendering.
    pub fn from_stages(stages: impl IntoIterator<Item = Stage<'a>>) -> io::Result<Self> {
        let stages: Vec<_> = stages.into_iter().collect();
        #[cfg(not(target_arch = "wasm32"))]
        {
            let mut paths = std::collections::HashSet::new();
            for stage in &stages {
                if let Storage::File(file) = &stage.storage {
                    let resolved = &file.destination.target().resolved;
                    let normalized = fs::canonicalize(resolved).unwrap_or_else(|_| resolved.clone());
                    if !paths.insert(normalized) {
                        return Err(io::Error::new(io::ErrorKind::InvalidInput, "duplicate export destination"));
                    }
                }
                if let Backup::Previous(mut probe) = Backup::prepare(stage)? {
                    probe.remove_owned()?;
                }
            }
        }
        Ok(Self { stages })
    }

    /// Stages in the same order as the output specifications.
    ///
    /// Members can be written independently, but only the group owns publication.
    pub fn stages_mut(&mut self) -> impl ExactSizeIterator<Item = &mut dyn OutputStream> {
        self.stages.iter_mut().map(|stage| stage as &mut dyn OutputStream)
    }

    /// Publish each stage, returning results in the same order.
    pub fn commit(mut self) -> io::Result<Vec<Committed<()>>> {
        for stage in &self.stages {
            stage.cancelled.check()?;
        }
        #[cfg(not(target_arch = "wasm32"))]
        let mut backups = self.stages.iter().map(Backup::prepare).collect::<io::Result<Vec<_>>>()?;
        for (_index, stage) in self.stages.iter_mut().enumerate() {
            #[cfg(not(target_arch = "wasm32"))]
            let result = backups[_index].verify_unchanged(stage).and_then(|()| stage.publish());
            #[cfg(target_arch = "wasm32")]
            let result = stage.publish();
            if let Err(error) = result {
                #[cfg(not(target_arch = "wasm32"))]
                return Err(rollback_group(&mut self.stages, &mut backups, _index, error));
                #[cfg(target_arch = "wasm32")]
                return Err(error);
            }
        }
        Ok(self.stages.into_iter().map(Stage::into_committed).collect())
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn rollback_group(stages: &mut [Stage<'_>], backups: &mut [Backup], failed: usize, error: io::Error) -> io::Error {
    let published = failed + usize::from(craft_atomic::written_but_not_flushed(&error));
    let failures: Vec<_> = stages[..published]
        .iter_mut()
        .zip(backups)
        .rev()
        .filter_map(|(stage, backup)| backup.restore(stage).err().map(|error| error.to_string()))
        .collect();
    if failures.is_empty() {
        return error;
    }
    io::Error::new(error.kind(), format!("{error}; group rollback failed: {}", failures.join("; ")))
}

#[cfg(not(target_arch = "wasm32"))]
struct FileStage {
    writer: BufWriter<File>,
    _temporary: TemporaryPath,
    destination: FileDestination,
}

#[cfg(not(target_arch = "wasm32"))]
impl FileStage {
    fn new(destination: FileDestination) -> io::Result<Self> {
        let target = &destination.target().resolved;
        let (temporary, file) = match TemporaryPath::create(target) {
            Err(error)
                if matches!(destination, FileDestination::Reserved { .. })
                    && matches!(error.kind(), io::ErrorKind::PermissionDenied | io::ErrorKind::ReadOnlyFilesystem) =>
            {
                // A caller can have access to the reserved file without access to its folder.
                TemporaryPath::create(&std::env::temp_dir().join("export"))?
            }
            result => result?,
        };
        Ok(Self { writer: BufWriter::new(file), _temporary: temporary, destination })
    }

    fn publish(&mut self, cancelled: &Cancellation<'_>) -> io::Result<()> {
        self.writer.rewind()?;
        let mut source = self.writer.get_ref();
        match &mut self.destination {
            FileDestination::Replace(target) => craft_atomic::atomic_write_checked(
                &target.requested,
                |output| io::copy(&mut source, output).map(|_| ()),
                |resolved| {
                    cancelled.check()?;
                    target.verify(resolved)?;
                    craft_platform::output_probe::check_output(resolved, None)?;
                    cancelled.check()
                },
            ),
            FileDestination::Reserved { target, file } => {
                check_reservation(&target.requested, file)?;
                file.rewind()?;
                cancelled.check()?;
                let copied = io::copy(&mut source, file)
                    .and_then(|_| craft_atomic::sync_file(file))
                    .and_then(|()| verify_reservation(&target.requested, file))
                    .and_then(|()| cancelled.check());
                if let Err(error) = copied {
                    if let Err(rollback) = clear_reservation(file) {
                        return Err(io::Error::new(error.kind(), format!("{error}; could not empty reserved output: {rollback}")));
                    }
                    return Err(error);
                }
                Ok(())
            }
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
enum FileDestination {
    Replace(FileTarget),
    Reserved { target: FileTarget, file: File },
}

#[cfg(not(target_arch = "wasm32"))]
impl FileDestination {
    fn target(&self) -> &FileTarget {
        match self {
            Self::Replace(target) | Self::Reserved { target, .. } => target,
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
struct FileTarget {
    requested: PathBuf,
    resolved: PathBuf,
    #[cfg(unix)]
    folder: (u64, u64),
}

#[cfg(not(target_arch = "wasm32"))]
impl FileTarget {
    fn resolve(requested: PathBuf, check: impl FnOnce(&Path) -> io::Result<()>) -> io::Result<Self> {
        let resolved = std::cell::OnceCell::new();
        // Use atomic's checked path resolution, including dangling links and folder spelling.
        // Its first callback is before it creates a stage. Refuse publication at that point.
        let probe = craft_atomic::atomic_write_checked(
            &requested,
            |_| Err(io::Error::other("output probe cannot write")),
            |path| {
                let _ = resolved.set(path.to_path_buf());
                Err(io::Error::other("output probe complete"))
            },
        );
        let Some(resolved) = resolved.into_inner() else {
            return probe.and(Err(io::Error::other("output probe did not resolve a path")));
        };
        check(&resolved)?;
        Ok(Self {
            requested,
            #[cfg(unix)]
            folder: identity(&fs::metadata(output_parent(&resolved))?),
            resolved,
        })
    }

    fn verify(&self, path: &Path) -> io::Result<()> {
        if path != self.resolved {
            return Err(io::Error::other("export destination moved after staging"));
        }
        #[cfg(unix)]
        if identity(&fs::metadata(output_parent(path))?) != self.folder {
            return Err(io::Error::other("export directory was replaced after staging"));
        }
        Ok(())
    }
}

#[cfg(all(unix, not(target_arch = "wasm32")))]
fn identity(metadata: &fs::Metadata) -> (u64, u64) {
    use std::os::unix::fs::MetadataExt as _;
    (metadata.dev(), metadata.ino())
}

#[cfg(not(target_arch = "wasm32"))]
fn output_parent(path: &Path) -> &Path {
    path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."))
}

#[cfg(not(target_arch = "wasm32"))]
fn check_staged_output(path: &Path, estimated_bytes: Option<u64>) -> io::Result<()> {
    // The stage coexists with its publication copy.
    craft_platform::output_probe::check_output(path, estimated_bytes.map(|bytes| bytes.saturating_mul(2)))
}

#[cfg(not(target_arch = "wasm32"))]
fn check_reservation(path: &Path, file: &File) -> io::Result<()> {
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.len() != 0 {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "reserved output must be an empty regular file"));
    }
    verify_reservation(path, file)
}

#[cfg(not(target_arch = "wasm32"))]
fn verify_reservation(path: &Path, _file: &File) -> io::Result<()> {
    let named = fs::metadata(path)?;
    if !named.is_file() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "reserved output path changed"));
    }
    #[cfg(unix)]
    if identity(&named) != identity(&_file.metadata()?) {
        return Err(io::Error::other("reserved output path was replaced"));
    }
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
fn clear_reservation(file: &File) -> io::Result<()> {
    file.set_len(0)?;
    craft_atomic::sync_file(file)
}

#[cfg(not(target_arch = "wasm32"))]
struct TemporaryPath {
    path: PathBuf,
    #[cfg(unix)]
    file_id: (u64, u64),
    remove: bool,
}

#[cfg(not(target_arch = "wasm32"))]
impl TemporaryPath {
    fn create(target: &Path) -> io::Result<(Self, File)> {
        let mut options = File::options();
        options.read(true).write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        for _ in 0..8 {
            let path = temporary_neighbor(target);
            match options.open(&path) {
                Ok(file) => {
                    let metadata = file.metadata().inspect_err(|_| {
                        let _ = fs::remove_file(&path);
                    })?;
                    return Ok((Self::new(path, &metadata), file));
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
        }
        Err(io::Error::new(io::ErrorKind::AlreadyExists, "could not create an export stage"))
    }

    fn new(path: PathBuf, _metadata: &fs::Metadata) -> Self {
        Self {
            path,
            #[cfg(unix)]
            file_id: identity(_metadata),
            remove: true,
        }
    }

    fn remove_owned(&mut self) -> io::Result<()> {
        if !self.remove {
            return Ok(());
        }
        #[cfg(unix)]
        if !fs::symlink_metadata(&self.path).is_ok_and(|metadata| identity(&metadata) == self.file_id) {
            return Ok(());
        }
        fs::remove_file(&self.path)?;
        self.remove = false;
        Ok(())
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for TemporaryPath {
    fn drop(&mut self) {
        let _ = self.remove_owned();
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn temporary_neighbor(target: &Path) -> PathBuf {
    let name = target.file_name().unwrap_or_default().to_string_lossy();
    output_parent(target).join(craft_atomic::temp_name(&name))
}

#[cfg(not(target_arch = "wasm32"))]
enum Backup {
    InPlace,
    Missing,
    Previous(TemporaryPath),
}

#[cfg(not(target_arch = "wasm32"))]
impl Backup {
    fn prepare(stage: &Stage<'_>) -> io::Result<Self> {
        let Storage::File(stage) = &stage.storage else { return Ok(Self::InPlace) };
        let FileDestination::Replace(target) = &stage.destination else { return Ok(Self::InPlace) };
        target.verify(&target.resolved)?;
        let metadata = match fs::symlink_metadata(&target.resolved) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Self::Missing),
            Err(error) => return Err(error),
        };
        if !metadata.is_file() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "group destination is not a regular file"));
        }
        for _ in 0..8 {
            let backup = temporary_neighbor(&target.resolved).with_extension("old");
            match fs::hard_link(&target.resolved, &backup) {
                Ok(()) => return Ok(Self::Previous(TemporaryPath::new(backup, &metadata))),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
        }
        Err(io::Error::new(io::ErrorKind::AlreadyExists, "could not create an export backup"))
    }

    fn verify_unchanged(&self, stage: &Stage<'_>) -> io::Result<()> {
        let Storage::File(stage) = &stage.storage else { return Ok(()) };
        let path = &stage.destination.target().resolved;
        match (self, fs::symlink_metadata(path)) {
            (Self::InPlace, _) => Ok(()),
            (Self::Missing, Err(error)) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            (_, Err(error)) => Err(error),
            // A case-insensitive volume can resolve two previously absent names to the
            // same directory entry after the first has been published.
            (Self::Missing, Ok(_)) => Err(io::Error::new(io::ErrorKind::AlreadyExists, "a group destination appeared during commit")),
            #[cfg(unix)]
            (Self::Previous(backup), Ok(metadata)) if identity(&metadata) != backup.file_id => {
                Err(io::Error::other("a group destination was replaced during commit"))
            }
            (Self::Previous(_), Ok(_)) => Ok(()),
        }
    }

    fn restore(&mut self, stage: &mut Stage<'_>) -> io::Result<()> {
        let Storage::File(stage) = &mut stage.storage else { return Ok(()) };
        let target = stage.destination.target();
        let resolved = &target.resolved;
        if let Self::Previous(backup) = self {
            // Leave a recovery file if the original name cannot be restored.
            backup.remove = false;
            return target.verify(resolved).and_then(|()| fs::rename(&backup.path, resolved)).map_err(|error| {
                io::Error::new(error.kind(), format!("could not restore {} from {}: {error}", resolved.display(), backup.path.display()))
            });
        }
        match &stage.destination {
            FileDestination::Reserved { file, .. } => clear_reservation(file),
            FileDestination::Replace(_) => target.verify(resolved).and_then(|()| fs::remove_file(resolved)),
        }
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "txn_tests.rs"]
mod tests;
