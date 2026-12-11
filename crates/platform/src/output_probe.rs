//! Checks an export destination before any frames are rendered.

use std::fs::{self, File, TryLockError};
use std::io;
use std::path::Path;

/// Check the resolved destination passed to an atomic write's validation callback.
///
/// An existing destination must be a writable regular file. The probe detects sharing
/// violations and cooperating file locks where the host exposes them. A byte estimate
/// is compared with the space available to the caller on supported volumes. These
/// checks reserve neither space nor access. Creating the stage and committing it can
/// still fail if the filesystem changes.
pub fn check_output(path: &Path, estimated_bytes: Option<u64>) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) if !meta.is_file() => {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "export destination is not a regular file"));
        }
        Ok(meta) if meta.permissions().readonly() => {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "export destination is read-only"));
        }
        Ok(_) => check_existing(path)?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    if let Some(estimated) = estimated_bytes
        && let Some(available) = available_bytes(path)?
        && estimated > available
    {
        return Err(io::Error::new(
            io::ErrorKind::StorageFull,
            format!("export needs {estimated} bytes of staging space, but only {available} bytes are available"),
        ));
    }
    Ok(())
}

fn check_existing(path: &Path) -> io::Result<()> {
    let file = open_for_probe(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "export destination changed during pre-flight"));
    }
    match file.try_lock() {
        Ok(()) => Ok(()),
        Err(TryLockError::Error(error)) if error.kind() == io::ErrorKind::Unsupported => Ok(()),
        Err(TryLockError::WouldBlock) => Err(io::Error::new(io::ErrorKind::WouldBlock, "export destination is locked")),
        Err(TryLockError::Error(error)) => Err(error),
    }
}

#[cfg(any(target_os = "linux", target_os = "android", target_os = "freebsd", target_vendor = "apple"))]
fn open_for_probe(path: &Path) -> io::Result<File> {
    use rustix::fs::{Mode, OFlags, open};
    // A FIFO or symlink swapped in after the metadata check must not block or redirect the probe.
    Ok(open(path, OFlags::WRONLY | OFlags::NONBLOCK | OFlags::NOFOLLOW | OFlags::CLOEXEC, Mode::empty())?.into())
}

#[cfg(windows)]
fn open_for_probe(path: &Path) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt as _;
    // GENERIC_WRITE | DELETE also detects handles that permit writing but refuse replacement.
    File::options().write(true).access_mode(0x4000_0000 | 0x0001_0000).open(path)
}

#[cfg(not(any(windows, target_os = "linux", target_os = "android", target_os = "freebsd", target_vendor = "apple")))]
fn open_for_probe(path: &Path) -> io::Result<File> {
    File::options().write(true).open(path)
}

#[cfg(any(target_os = "linux", target_os = "android", target_os = "freebsd", target_vendor = "apple"))]
fn available_bytes(path: &Path) -> io::Result<Option<u64>> {
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
    let space = rustix::fs::statvfs(parent)?;
    Ok(Some(space.f_bavail.saturating_mul(space.f_frsize)))
}

#[cfg(not(any(target_os = "linux", target_os = "android", target_os = "freebsd", target_vendor = "apple")))]
fn available_bytes(_: &Path) -> io::Result<Option<u64>> {
    Ok(None)
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::check_output;
    use std::fs::File;
    use std::io;

    #[test]
    fn held_destination_is_refused_until_the_lock_releases() -> io::Result<()> {
        let dir = craft_testkit::temp::TempDir::new("output-probe")?;
        let path = dir.file("output.mp4")?;
        let file = File::create(&path)?;
        file.lock()?;

        assert_eq!(check_output(&path, None).err().map(|error| error.kind()), Some(io::ErrorKind::WouldBlock));
        drop(file);
        check_output(&path, None)
    }

    #[test]
    fn oversized_estimate_is_refused_without_creating_the_destination() -> io::Result<()> {
        let dir = craft_testkit::temp::TempDir::new("output-space")?;
        let path = dir.file("output.mp4")?;
        assert_eq!(check_output(&path, Some(u64::MAX)).err().map(|error| error.kind()), Some(io::ErrorKind::StorageFull));
        assert!(!path.exists());
        Ok(())
    }
}
