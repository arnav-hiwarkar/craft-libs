use std::fs;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use craft_testkit::TempDir;

use super::{OutputTxn, OutputWriter, Stage, TxnGroup};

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

#[test]
fn a_stage_publishes_only_on_commit() -> io::Result<()> {
    let dir = TempDir::new("stage-commit")?;
    let path = dir.file("movie.mp4")?;
    fs::write(&path, b"previous")?;
    let cancelled = AtomicBool::new(false);

    let mut stage = OutputTxn::file(&path, None).begin(&cancelled)?;
    stage.write_all(b"?complete")?;
    stage.seek(SeekFrom::Start(0))?;
    stage.write_all(b"!")?;
    assert_eq!(fs::read(&path)?, b"previous");
    let committed = stage.commit()?;

    assert!(committed.memory_bytes.is_none());
    assert_eq!(fs::read(&path)?, b"!complete");
    assert_eq!(fs::read_dir(dir.path())?.count(), 1);
    Ok(())
}

#[test]
fn cancelling_or_dropping_a_stage_keeps_existing_output() -> io::Result<()> {
    let dir = TempDir::new("stage-rollback")?;
    let path = dir.file("movie.mp4")?;
    fs::write(&path, b"previous")?;

    let cancelled = AtomicBool::new(false);
    let mut stage = OutputTxn::file(&path, None).begin(&cancelled)?;
    stage.write_all(b"incomplete")?;
    stage.flush()?;
    cancelled.store(true, Ordering::Relaxed);
    let error = stage.commit().expect_err("a cancelled stage must not publish");
    assert_eq!(error.kind(), io::ErrorKind::Interrupted);
    assert_eq!(fs::read(&path)?, b"previous");
    assert_eq!(fs::read_dir(dir.path())?.count(), 1);

    let error = OutputTxn::file(&path, None).begin(&cancelled).err().expect("cancelled before staging");
    assert_eq!(error.kind(), io::ErrorKind::Interrupted);
    assert_eq!(fs::read_dir(dir.path())?.count(), 1);

    let memory_cancelled = AtomicBool::new(false);
    let mut memory_stage = OutputTxn::memory().begin(&memory_cancelled)?;
    memory_stage.write_all(b"incomplete")?;
    memory_cancelled.store(true, Ordering::Relaxed);
    let error = memory_stage.commit().expect_err("a cancelled memory stage must not publish");
    assert_eq!(error.kind(), io::ErrorKind::Interrupted);

    let running = AtomicBool::new(false);
    let mut stage = OutputTxn::file(&path, None).begin(&running)?;
    stage.write_all(b"abandoned")?;
    stage.flush()?;
    drop(stage);
    assert_eq!(fs::read(&path)?, b"previous");
    assert_eq!(fs::read_dir(dir.path())?.count(), 1);
    Ok(())
}

#[test]
fn unwinding_past_a_stage_removes_it_and_preserves_output() -> io::Result<()> {
    let dir = TempDir::new("stage-unwind")?;
    let path = dir.file("movie.mp4")?;
    fs::write(&path, b"previous")?;
    let cancelled = AtomicBool::new(false);

    let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> io::Result<()> {
        let mut stage = OutputTxn::file(&path, None).begin(&cancelled)?;
        stage.write_all(b"incomplete")?;
        stage.flush()?;
        panic!("muxer panicked");
    }));
    assert!(unwound.is_err());
    assert_eq!(fs::read(&path)?, b"previous");
    assert_eq!(fs::read_dir(dir.path())?.count(), 1);
    Ok(())
}

#[test]
fn exiting_with_an_open_stage_leaves_the_original_and_a_recoverable_stage() -> io::Result<()> {
    const CRASH_PATH: &str = "CRAFT_EXPORT_CORE_STAGE_CRASH_TEST_PATH";
    const CRASH_EXIT: i32 = 74;

    if let Some(path) = std::env::var_os(CRASH_PATH) {
        let cancelled = AtomicBool::new(false);
        let mut stage = OutputTxn::file(Path::new(&path), None).begin(&cancelled)?;
        stage.write_all(b"partially encoded footage")?;
        stage.flush()?;
        std::process::exit(CRASH_EXIT);
    }

    let dir = TempDir::new("stage-crash")?;
    let path = dir.file("movie.mp4")?;
    fs::write(&path, b"previous")?;
    let status = std::process::Command::new(std::env::current_exe()?)
        .args(["--exact", "txn::tests::exiting_with_an_open_stage_leaves_the_original_and_a_recoverable_stage"])
        .env(CRASH_PATH, &path)
        .status()?;

    assert_eq!(status.code(), Some(CRASH_EXIT));
    assert_eq!(fs::read(&path)?, b"previous");
    assert_eq!(craft_atomic::sweep_temp_files(dir.path(), std::time::Duration::ZERO)?, 1);
    assert_eq!(fs::read_dir(dir.path())?.count(), 1);
    Ok(())
}

#[test]
fn a_reserved_handle_stays_empty_until_commit_and_receives_the_output() -> io::Result<()> {
    let dir = TempDir::new("stage-reserved")?;
    let path = dir.file("movie.mp4")?;
    // A save panel can hand over a fresh file that the app may only write.
    let reserved = fs::File::options().write(true).create_new(true).open(&path)?;
    #[cfg(unix)]
    let reserved_inode = std::os::unix::fs::MetadataExt::ino(&reserved.metadata()?);
    let cancelled = AtomicBool::new(false);

    let mut stage = OutputTxn::reserved(reserved, &path).begin(&cancelled)?;
    stage.write_all(b"?complete")?;
    stage.seek(SeekFrom::Start(0))?;
    stage.write_all(b"!")?;
    stage.seek(SeekFrom::Start(0))?;
    let mut read_back = Vec::new();
    stage.read_to_end(&mut read_back)?;
    assert_eq!(read_back, b"!complete");
    assert!(fs::read(&path)?.is_empty(), "the placeholder stays empty while the export runs");
    stage.commit()?;

    assert_eq!(fs::read(&path)?, b"!complete");
    #[cfg(unix)]
    assert_eq!(std::os::unix::fs::MetadataExt::ino(&fs::metadata(&path)?), reserved_inode, "commit writes through the reserved handle");
    assert_eq!(fs::read_dir(dir.path())?.count(), 1);

    let abandoned = dir.file("abandoned.mp4")?;
    let reserved = fs::File::options().write(true).create_new(true).open(&abandoned)?;
    let mut stage = OutputTxn::reserved(reserved, &abandoned).begin(&cancelled)?;
    stage.write_all(b"incomplete")?;
    drop(stage);
    assert!(fs::read(&abandoned)?.is_empty(), "an abandoned reservation is left empty");
    assert_eq!(fs::read_dir(dir.path())?.count(), 2);
    Ok(())
}

#[test]
fn a_group_publishes_every_member_on_commit() -> io::Result<()> {
    let dir = TempDir::new("group-commit")?;
    let video = dir.file("clip_v1.mxf")?;
    let audio = dir.file("clip_a1.mxf")?;
    fs::write(&video, b"previous video")?;
    fs::write(&audio, b"previous audio")?;
    let cancelled = AtomicBool::new(false);

    let mut group = TxnGroup::begin([OutputTxn::file(&video, None), OutputTxn::file(&audio, None)], &cancelled)?;
    assert_eq!(fs::read_dir(dir.path())?.count(), 4, "only two outputs and two stages remain after the hard-link probe");
    {
        let mut stages = group.stages_mut();
        assert_eq!(stages.len(), 2);
        stages.next().expect("video stage").write_all(b"new video")?;
        stages.next().expect("audio stage").write_all(b"new audio")?;
    }
    assert_eq!(fs::read(&video)?, b"previous video");
    assert_eq!(fs::read(&audio)?, b"previous audio");
    let committed = group.commit()?;

    assert_eq!(committed.len(), 2);
    assert_eq!(fs::read(&video)?, b"new video");
    assert_eq!(fs::read(&audio)?, b"new audio");
    assert_eq!(fs::read_dir(dir.path())?.count(), 2);
    Ok(())
}

#[test]
fn a_cancelled_or_unsuitable_group_publishes_nothing() -> io::Result<()> {
    let dir = TempDir::new("group-rollback")?;
    let video = dir.file("clip_v1.mxf")?;
    let audio = dir.file("clip_a1.mxf")?;
    fs::write(&video, b"previous video")?;
    fs::write(&audio, b"previous audio")?;

    let cancelled = AtomicBool::new(false);
    let mut group = TxnGroup::begin([OutputTxn::file(&video, None), OutputTxn::file(&audio, None)], &cancelled)?;
    for stage in group.stages_mut() {
        stage.write_all(b"incomplete")?;
    }
    cancelled.store(true, Ordering::Relaxed);
    let error = group.commit().expect_err("a cancelled group must not publish");
    assert_eq!(error.kind(), io::ErrorKind::Interrupted);
    assert_eq!(fs::read(&video)?, b"previous video");
    assert_eq!(fs::read(&audio)?, b"previous audio");
    assert_eq!(fs::read_dir(dir.path())?.count(), 2);

    let error = TxnGroup::begin([OutputTxn::file(&video, None), OutputTxn::file(dir.path(), None)], &AtomicBool::new(false))
        .err()
        .expect("a directory is not an output file");
    assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    assert_eq!(fs::read(&video)?, b"previous video");
    assert_eq!(fs::read_dir(dir.path())?.count(), 2);
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn a_later_group_member_failing_restores_the_earlier_destination() -> io::Result<()> {
    let dir = TempDir::new("group-partial")?;
    let video = dir.file("clip_v1.mxf")?;
    let new_audio = dir.file("clip_a1.mxf")?;
    let held_audio = dir.file("clip_a2.mxf")?;
    fs::write(&video, b"previous video")?;
    fs::write(&held_audio, b"previous audio")?;
    let cancelled = AtomicBool::new(false);

    let mut group =
        TxnGroup::begin([OutputTxn::file(&video, None), OutputTxn::file(&new_audio, None), OutputTxn::file(&held_audio, None)], &cancelled)?;
    for (stage, bytes) in group.stages_mut().zip([b"new video", b"new audio", b"new audio"]) {
        stage.write_all(bytes)?;
    }
    // Another program takes the last destination after pre-flight, so publication fails after the first member.
    let held = fs::File::options().write(true).open(&held_audio)?;
    held.lock()?;
    let error = group.commit().expect_err("the last destination is locked");
    drop(held);

    assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
    assert_eq!(fs::read(&video)?, b"previous video");
    assert!(!new_audio.exists(), "the newly published output is removed");
    assert_eq!(fs::read(&held_audio)?, b"previous audio");
    assert_eq!(fs::read_dir(dir.path())?.count(), 2, "no stage or backup is left behind");
    Ok(())
}

const FRAMES: [&[u8]; 3] = [b"frame-0", b"frame-1!", b"frame-2!!"];

fn mp4_box(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut out = u32::try_from(8 + payload.len()).expect("small box").to_be_bytes().to_vec();
    out.extend_from_slice(kind);
    out.extend_from_slice(payload);
    out
}

fn moov_with(chunk_offsets: &[u32]) -> Vec<u8> {
    let mut stco = vec![0; 4];
    stco.extend_from_slice(&u32::try_from(chunk_offsets.len()).expect("few chunks").to_be_bytes());
    for offset in chunk_offsets {
        stco.extend_from_slice(&offset.to_be_bytes());
    }
    mp4_box(b"moov", &mp4_box(b"stco", &stco))
}

fn chunk_offsets(moov: &[u8]) -> Vec<u32> {
    assert_eq!(&moov[4..8], b"moov");
    assert_eq!(&moov[12..16], b"stco");
    let (offsets, rest) = moov[24..].as_chunks::<4>();
    assert!(rest.is_empty(), "stco entries are whole u32s");
    offsets.iter().map(|offset| u32::from_be_bytes(*offset)).collect()
}

/// Top-level boxes as (kind, start, length).
fn top_level_boxes(bytes: &[u8]) -> Vec<([u8; 4], usize, usize)> {
    let mut boxes = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        let len = usize::try_from(u32::from_be_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])).expect("box size");
        assert!(len >= 8 && at + len <= bytes.len(), "malformed box at {at}");
        boxes.push(([bytes[at + 4], bytes[at + 5], bytes[at + 6], bytes[at + 7]], at, len));
        at += len;
    }
    boxes
}

/// Mux a tiny MP4 in steps the way a streaming muxer does, patching the mdat header after each
/// step, then make it fast-start by reading it back and moving moov ahead of mdat.
fn mux_fast_start(stage: &mut Stage<'_>) -> io::Result<()> {
    stage.write_all(&mp4_box(b"ftyp", b"isom\0\0\0\0isom"))?;
    let mdat_start = stage.stream_position()?;
    stage.write_all(b"\0\0\0\0mdat")?;
    let mut offsets = Vec::new();
    for frame in FRAMES {
        offsets.push(u32::try_from(stage.stream_position()?).expect("small file"));
        stage.write_all(frame)?;
        let end = stage.stream_position()?;
        let size = u32::try_from(end - mdat_start).expect("small mdat");
        stage.seek(SeekFrom::Start(mdat_start))?;
        stage.write_all(&size.to_be_bytes())?;
        let mut kind = [0; 4];
        stage.read_exact(&mut kind)?;
        assert_eq!(&kind, b"mdat", "reading immediately after writing uses the logical cursor");
        stage.seek(SeekFrom::Start(mdat_start))?;
        let mut header = [0; 8];
        stage.read_exact(&mut header)?;
        assert_eq!(header[..4], size.to_be_bytes(), "a patched header reads back before any flush");
        assert_eq!(&header[4..], b"mdat");
        assert_eq!(stage.seek(SeekFrom::End(0))?, end);
    }
    stage.write_all(&moov_with(&offsets))?;

    stage.seek(SeekFrom::Start(0))?;
    let mut muxed = Vec::new();
    stage.read_to_end(&mut muxed)?;
    let boxes = top_level_boxes(&muxed);
    assert_eq!(boxes.iter().map(|b| b.0).collect::<Vec<_>>(), [*b"ftyp", *b"mdat", *b"moov"]);
    let [ftyp, mdat, moov] = [0, 1, 2].map(|i| &muxed[boxes[i].1..][..boxes[i].2]);
    let shift = u32::try_from(moov.len()).expect("small moov");
    let moved: Vec<u32> = chunk_offsets(moov).iter().map(|offset| offset + shift).collect();
    let fast_start = [ftyp, moov_with(&moved).as_slice(), mdat].concat();
    assert_eq!(fast_start.len(), muxed.len());
    stage.seek(SeekFrom::Start(0))?;
    stage.write_all(&fast_start)?;
    Ok(())
}

fn assert_fast_start(bytes: &[u8]) {
    let boxes = top_level_boxes(bytes);
    assert_eq!(boxes.iter().map(|b| b.0).collect::<Vec<_>>(), [*b"ftyp", *b"moov", *b"mdat"]);
    let moov = &bytes[boxes[1].1..][..boxes[1].2];
    let offsets = chunk_offsets(moov);
    assert_eq!(offsets.len(), FRAMES.len());
    for (offset, frame) in offsets.into_iter().zip(FRAMES) {
        let offset = usize::try_from(offset).expect("offset");
        assert_eq!(&bytes[offset..][..frame.len()], frame);
    }
}

#[test]
fn mp4_fast_start_reads_back_and_patches_headers_through_file_and_memory_stages() -> io::Result<()> {
    let dir = TempDir::new("stage-fast-start")?;
    let path = dir.file("movie.mp4")?;
    fs::write(&path, b"previous")?;
    let cancelled = AtomicBool::new(false);

    let mut stage = OutputTxn::file(&path, None).begin(&cancelled)?;
    mux_fast_start(&mut stage)?;
    assert_eq!(fs::read(&path)?, b"previous");
    let file = stage.commit()?;
    let mut stage = OutputTxn::memory().begin(&cancelled)?;
    mux_fast_start(&mut stage)?;
    let memory = stage.commit()?;

    let bytes = fs::read(&path)?;
    assert_fast_start(&bytes);
    assert!(file.memory_bytes.is_none());
    assert_eq!(memory.memory_bytes.as_deref(), Some(bytes.as_slice()));
    assert_eq!(fs::read_dir(dir.path())?.count(), 1);
    Ok(())
}

#[test]
fn a_stepped_job_can_own_its_cancellation_flag() -> io::Result<()> {
    let cancelled = std::sync::Arc::new(AtomicBool::new(false));
    let mut stage: Stage<'static> = OutputTxn::memory().begin(cancelled.clone())?;
    stage.write_all(b"unpublished")?;
    cancelled.store(true, Ordering::Relaxed);
    assert_eq!(stage.commit().expect_err("owned flag cancels publication").kind(), io::ErrorKind::Interrupted);
    Ok(())
}

#[cfg(unix)]
#[test]
fn a_replaced_reserved_path_keeps_the_replacement() -> io::Result<()> {
    let dir = TempDir::new("stage-reservation-swap")?;
    let path = dir.file("movie.mp4")?;
    let reserved = fs::File::options().write(true).create_new(true).open(&path)?;
    let held = reserved.try_clone()?;
    let cancelled = AtomicBool::new(false);
    let mut stage = OutputTxn::reserved(reserved, &path).begin(&cancelled)?;
    stage.write_all(b"unpublished")?;
    fs::remove_file(&path)?;
    fs::write(&path, b"new owner")?;

    stage.commit().expect_err("a replaced reservation is no longer the destination");
    assert_eq!(held.metadata()?.len(), 0);
    assert_eq!(fs::read(&path)?, b"new owner");
    Ok(())
}

#[test]
fn a_group_can_commit_stages_returned_by_owning_muxers() -> io::Result<()> {
    let dir = TempDir::new("group-owned")?;
    let path = dir.file("clip.mxf")?;
    let cancelled = AtomicBool::new(false);
    let mut file = OutputTxn::file(&path, None).begin(&cancelled)?;
    let mut memory = OutputTxn::memory().begin(&cancelled)?;
    file.write_all(b"picture")?;
    memory.write_all(b"sound")?;

    let committed = TxnGroup::from_stages([file, memory])?.commit()?;
    assert_eq!(fs::read(&path)?, b"picture");
    assert!(committed[0].memory_bytes.is_none());
    assert_eq!(committed[1].memory_bytes.as_deref(), Some(b"sound".as_slice()));
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn staged_file_and_reservation_preflight_budget_for_both_copies() -> io::Result<()> {
    let dir = TempDir::new("stage-space")?;
    let path = dir.file("movie.mp4")?;
    let file = fs::File::create_new(&path)?;
    let estimate = u64::MAX / 2;
    let cancelled = AtomicBool::new(false);

    for txn in [OutputTxn::file(&path, Some(estimate)), OutputTxn::reserved_with_estimate(file, &path, Some(estimate))] {
        let error = txn.begin(&cancelled).err().expect("preflight should refuse an oversized export");
        assert_eq!(error.kind(), io::ErrorKind::StorageFull);
        assert!(error.to_string().contains(&format!("needs {} bytes", estimate * 2)));
        assert_eq!(fs::metadata(&path)?.len(), 0);
        assert_eq!(fs::read_dir(dir.path())?.count(), 1);
    }
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn staged_file_and_reservation_preflight_reject_read_only_output() -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;

    let dir = TempDir::new("stage-read-only")?;
    let path = dir.file("movie.mp4")?;
    let file = fs::File::create_new(&path)?;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o444))?;
    let cancelled = AtomicBool::new(false);

    for txn in [OutputTxn::file(&path, None), OutputTxn::reserved(file, &path)] {
        let error = txn.begin(&cancelled).err().expect("preflight should refuse a read-only output");
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(fs::metadata(&path)?.len(), 0);
        assert_eq!(fs::read_dir(dir.path())?.count(), 1);
    }
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn staged_file_and_reservation_preflight_reject_locked_output() -> io::Result<()> {
    let dir = TempDir::new("stage-lock")?;
    let path = dir.file("movie.mp4")?;
    let held = fs::File::create_new(&path)?;
    let reserved = held.try_clone()?;
    held.lock()?;
    let cancelled = AtomicBool::new(false);

    for txn in [OutputTxn::file(&path, None), OutputTxn::reserved(reserved, &path)] {
        let error = txn.begin(&cancelled).err().expect("preflight should refuse a locked output");
        assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
        assert_eq!(fs::metadata(&path)?.len(), 0);
        assert_eq!(fs::read_dir(dir.path())?.count(), 1);
    }
    Ok(())
}
