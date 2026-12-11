use std::fs;
use std::io::{self, SeekFrom};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use craft_testkit::TempDir;

use super::{OutputTxn, OutputWriter};

fn write_and_patch(output: &mut dyn OutputWriter) -> io::Result<u64> {
    output.write_all(b"?complete")?;
    let len = output.stream_position()?;
    output.seek(SeekFrom::Start(0))?;
    output.write_all(b"!")?;
    Ok(len)
}

#[test]
fn file_and_memory_commit_the_same_patched_bytes() -> io::Result<()> {
    let dir = TempDir::new("output-commit")?;
    let path = dir.file("movie.mp4")?;
    fs::write(&path, b"previous")?;
    let cancelled = AtomicBool::new(false);

    let file = OutputTxn::file(&path, None).write(&cancelled, |stage| {
        let result = write_and_patch(stage)?;
        assert_eq!(fs::read(&path)?, b"previous");
        Ok(result)
    })?;
    let memory = OutputTxn::memory().write(&cancelled, write_and_patch)?;

    assert_eq!(memory.memory_bytes.as_deref(), Some(b"!complete".as_slice()));
    assert_eq!(memory.memory_bytes, Some(fs::read(path)?));
    assert_eq!(file.value, memory.value);
    assert!(file.memory_bytes.is_none());
    assert_eq!(fs::read_dir(dir.path())?.count(), 1);
    Ok(())
}

#[test]
fn cancellation_and_a_full_volume_keep_existing_output() -> io::Result<()> {
    let dir = TempDir::new("output-rollback")?;
    let path = dir.file("movie.mp4")?;
    fs::write(&path, b"previous")?;

    for kind in [io::ErrorKind::Interrupted, io::ErrorKind::StorageFull] {
        let cancelled = AtomicBool::new(false);
        let error = OutputTxn::file(&path, None)
            .write(&cancelled, |stage| {
                stage.write_all(b"incomplete")?;
                stage.flush()?;
                if kind == io::ErrorKind::StorageFull {
                    return Err(io::Error::from(kind));
                }
                cancelled.store(true, Ordering::Relaxed);
                Ok(())
            })
            .expect_err("the partial file must be discarded");
        assert_eq!(error.kind(), kind);
        assert_eq!(fs::read(&path)?, b"previous");
        assert_eq!(fs::read_dir(dir.path())?.count(), 1);
    }
    Ok(())
}

#[test]
fn writer_panic_removes_stage_and_preserves_output() -> io::Result<()> {
    let dir = TempDir::new("output-unwind")?;
    let path = dir.file("movie.mp4")?;
    fs::write(&path, b"previous")?;

    let error = std::panic::catch_unwind(|| {
        OutputTxn::file(&path, None).write(&AtomicBool::new(false), |stage| -> io::Result<()> {
            stage.write_all(b"incomplete")?;
            stage.flush()?;
            panic!("muxer panicked");
        })
    });
    assert!(error.is_err());
    assert_eq!(fs::read(&path)?, b"previous");
    assert_eq!(fs::read_dir(dir.path())?.count(), 1);
    Ok(())
}

#[test]
fn unsuitable_destination_fails_before_the_encoder_runs() -> io::Result<()> {
    let dir = TempDir::new("output-preflight")?;
    let cancelled = AtomicBool::new(false);
    let error = OutputTxn::file(dir.path(), None)
        .write(&cancelled, |_| -> io::Result<()> { panic!("rendering starts after pre-flight") })
        .expect_err("a directory is not an output file");
    assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    assert_eq!(fs::read_dir(dir.path())?.count(), 0);
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn a_read_only_destination_fails_before_the_encoder_runs() -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;

    let dir = TempDir::new("output-read-only")?;
    let path = dir.file("movie.mp4")?;
    fs::write(&path, b"previous")?;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o444))?;
    let error = OutputTxn::file(&path, None)
        .write(&AtomicBool::new(false), |_| -> io::Result<()> { panic!("read-only destination must fail pre-flight") })
        .expect_err("the destination is read-only");
    assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
    assert_eq!(fs::read(&path)?, b"previous");
    assert_eq!(fs::read_dir(dir.path())?.count(), 1);
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn a_held_destination_fails_before_the_encoder_runs() -> io::Result<()> {
    let dir = TempDir::new("output-locked")?;
    let path = dir.file("movie.mp4")?;
    fs::write(&path, b"previous")?;
    let held = fs::File::options().write(true).open(&path)?;
    held.lock()?;
    let error = OutputTxn::file(&path, None)
        .write(&AtomicBool::new(false), |_| -> io::Result<()> { panic!("rendering starts after pre-flight") })
        .expect_err("the destination is locked");
    assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
    assert_eq!(fs::read(&path)?, b"previous");
    assert_eq!(fs::read_dir(dir.path())?.count(), 1);
    Ok(())
}

#[test]
fn aborting_mid_write_leaves_the_original_and_a_recoverable_stage() -> io::Result<()> {
    const CRASH_PATH: &str = "CRAFT_EXPORT_CORE_CRASH_TEST_PATH";
    const CRASH_EXIT: i32 = 73;

    if let Some(path) = std::env::var_os(CRASH_PATH) {
        return OutputTxn::file(Path::new(&path), None)
            .write(&AtomicBool::new(false), |stage| {
                stage.write_all(b"partially encoded footage")?;
                stage.flush()?;
                std::process::exit(CRASH_EXIT);
            })
            .map(|done| done.value);
    }

    let dir = TempDir::new("output-crash")?;
    let path = dir.file("movie.mp4")?;
    fs::write(&path, b"previous")?;
    let status = std::process::Command::new(std::env::current_exe()?)
        .args(["--exact", "txn::tests::aborting_mid_write_leaves_the_original_and_a_recoverable_stage"])
        .env(CRASH_PATH, &path)
        .status()?;

    assert_eq!(status.code(), Some(CRASH_EXIT));
    assert_eq!(fs::read(&path)?, b"previous");
    assert_eq!(craft_atomic::sweep_temp_files(dir.path(), std::time::Duration::ZERO)?, 1);
    assert_eq!(fs::read_dir(dir.path())?.count(), 1);
    Ok(())
}
