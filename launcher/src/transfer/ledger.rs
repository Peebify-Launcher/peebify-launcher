// ------------ Durability Ledger ------------
// Flushes finished downloads to disk in batches and only then renames them and records progress, so a crash never trusts lost bytes.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;

use crate::fsx::TransferError;

pub const CHECKPOINT_INTERVAL: Duration = Duration::from_secs(5);
pub const CHECKPOINT_BYTES: u64 = 1 << 30;
const CHECKPOINT_ITEMS: usize = 2048;
const FLUSH_THREADS: usize = 8;

#[derive(Debug, Clone, Copy)]
pub struct Sealed(());

impl Sealed {
    // Gives a seal for a job that wrote nothing and so has nothing to flush.
    pub fn nothing_written() -> Self {
        Self(())
    }
}

pub trait InProgress: Send + Sync {
    // Returns the path of the file still being written.
    fn path(&self) -> &Path;
    // Returns the open handle to flush, or none when the file is not held open.
    fn handle(&self) -> Option<Arc<std::fs::File>>;
    // Captures the progress to record once the flush lands, or none when nothing is new.
    fn snapshot(&self) -> Option<Box<dyn FnOnce() + Send>>;
}

enum Pending {
    Part {
        handle: Option<Arc<std::fs::File>>,
        part: PathBuf,
        dest: PathBuf,
        live: bool,
        cleanup: Box<dyn FnOnce() + Send>,
    },
    InPlace {
        handle: Arc<std::fs::File>,
        path: PathBuf,
    },
    Marker {
        path: PathBuf,
    },
    Adopted {
        path: PathBuf,
    },
}

type FlushTarget = (PathBuf, Option<Arc<std::fs::File>>, bool);

impl Pending {
    // Returns every finished file to flush, reopening closed parts and skipping only markers.
    fn flush_target(&self) -> Option<FlushTarget> {
        match self {
            Self::Part { handle, part, .. } => Some((part.clone(), handle.clone(), false)),
            Self::InPlace { handle, path } => Some((path.clone(), Some(Arc::clone(handle)), false)),
            Self::Adopted { path } => Some((path.clone(), None, true)),
            _ => None,
        }
    }
}

pub type BeforeLiveRename = Arc<dyn Fn() + Send + Sync>;

pub struct Ledger {
    pending: Mutex<Vec<Pending>>,
    in_progress: Mutex<HashMap<u64, Arc<dyn InProgress>>>,
    next_id: AtomicU64,
    written: AtomicU64,
    wake: tokio::sync::Notify,
    running: Arc<tokio::sync::Mutex<()>>,
    failure: Mutex<Option<TransferError>>,
    before_live_rename: Option<BeforeLiveRename>,
    checkpoints: AtomicU64,
}

pub struct Checkpoints {
    stop: tokio::sync::oneshot::Sender<()>,
    worker: tokio::task::JoinHandle<Result<(), TransferError>>,
}

impl Checkpoints {
    // Stops new checkpoints and waits for the current blocking write and its error handling.
    pub async fn finish(self) -> Result<(), TransferError> {
        let _ = self.stop.send(());
        self.worker.await.map_err(|e| TransferError::from(format!("checkpoint worker failed: {e}")))?
    }
}

pub struct ProgressToken {
    ledger: Arc<Ledger>,
    id: u64,
}

impl Drop for ProgressToken {
    // Stops tracking the in-progress file once its writer lets go.
    fn drop(&mut self) {
        self.ledger.in_progress.lock().remove(&self.id);
    }
}

impl Ledger {
    // Creates an empty ledger, with an optional hook run before a live file is replaced.
    pub fn new(before_live_rename: Option<BeforeLiveRename>) -> Arc<Self> {
        Arc::new(Self {
            pending: Mutex::new(Vec::new()),
            in_progress: Mutex::new(HashMap::new()),
            next_id: AtomicU64::new(0),
            written: AtomicU64::new(0),
            wake: tokio::sync::Notify::new(),
            running: Arc::new(tokio::sync::Mutex::new(())),
            failure: Mutex::new(None),
            before_live_rename,
            checkpoints: AtomicU64::new(0),
        })
    }

    // Registers a file still being written so every checkpoint flushes it and records its progress.
    pub fn track(self: &Arc<Self>, file: Arc<dyn InProgress>) -> ProgressToken {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        self.in_progress.lock().insert(id, file);
        ProgressToken { ledger: Arc::clone(self), id }
    }

    // Counts written bytes and wakes the checkpoint early once a gigabyte has built up.
    pub fn note_written(&self, bytes: u64) {
        let before = self.written.fetch_add(bytes, Ordering::Relaxed);
        if before < CHECKPOINT_BYTES && before + bytes >= CHECKPOINT_BYTES {
            self.wake.notify_one();
        }
    }

    // Queues a verified part to be flushed, renamed over its destination, then cleaned up.
    pub fn complete_part(
        &self,
        handle: Option<Arc<std::fs::File>>,
        part: PathBuf,
        dest: PathBuf,
        live: bool,
        cleanup: impl FnOnce() + Send + 'static,
    ) {
        self.push(Pending::Part { handle, part, dest, live, cleanup: Box::new(cleanup) });
    }

    // Queues a file written in place to be flushed at the next checkpoint.
    pub fn complete_in_place(&self, handle: Arc<std::fs::File>, path: PathBuf) {
        self.push(Pending::InPlace { handle, path });
    }

    // Queues a marker file to be deleted once the next checkpoint has flushed everything.
    pub fn clear_marker(&self, path: PathBuf) {
        self.push(Pending::Marker { path });
    }

    // Queues a file already on disk to be flushed at the next checkpoint.
    pub fn adopt_file(&self, path: PathBuf) {
        self.push(Pending::Adopted { path });
    }

    // Queues every file under a folder for flushing, skipping the given subfolders, and returns the count.
    pub fn adopt_tree(&self, root: &Path, skip: &[&Path]) -> usize {
        let mut adopted = Vec::new();
        let mut folders = vec![root.to_path_buf()];
        while let Some(folder) = folders.pop() {
            let Ok(entries) = std::fs::read_dir(&folder) else {
                continue;
            };
            for entry in entries.flatten() {
                let Ok(kind) = entry.file_type() else {
                    continue;
                };
                let path = entry.path();
                if kind.is_dir() {
                    if !skip.iter().any(|s| *s == path) {
                        folders.push(path);
                    }
                } else if kind.is_file() {
                    adopted.push(Pending::Adopted { path });
                }
            }
        }
        let count = adopted.len();
        let mut pending = self.pending.lock();
        pending.extend(adopted);
        if pending.len() >= CHECKPOINT_ITEMS {
            self.wake.notify_one();
        }
        count
    }

    // Adds a finished item and wakes the checkpoint early once too many are waiting.
    fn push(&self, item: Pending) {
        let mut pending = self.pending.lock();
        pending.push(item);
        if pending.len() == CHECKPOINT_ITEMS {
            self.wake.notify_one();
        }
    }

    // Returns the first checkpoint failure seen by the background loop, if any.
    pub fn failure(&self) -> Option<TransferError> {
        self.failure.lock().clone()
    }

    // Returns how many checkpoints have completed so far.
    pub fn checkpoints(&self) -> u64 {
        self.checkpoints.load(Ordering::Relaxed)
    }

    // Tells whether finished items are still waiting for a checkpoint.
    pub fn has_pending(&self) -> bool {
        !self.pending.lock().is_empty()
    }

    #[cfg(test)]
    pub async fn hold_checkpoints(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.running.lock().await
    }

    // Starts periodic checkpoints on the transfer runtime until the owner stops or drops the worker.
    pub fn start(self: &Arc<Self>, runtime: &tokio::runtime::Handle, interval: Duration) -> Checkpoints {
        let (stop, mut stopped) = tokio::sync::oneshot::channel();
        let ledger = Arc::clone(self);
        let worker = runtime.spawn(async move {
            loop {
                tokio::select! {
                    biased;
                    _ = &mut stopped => return Ok(()),
                    _ = tokio::time::sleep(interval) => {}
                    _ = ledger.wake.notified() => {}
                }
                if let Err(e) = ledger.checkpoint().await {
                    log::warn!("A durability checkpoint failed: {e}");
                    ledger.failure.lock().get_or_insert_with(|| e.clone());
                    return Err(e);
                }
            }
        });
        Checkpoints { stop, worker }
    }

    // Runs one checkpoint on a blocking thread, never two at once.
    pub async fn checkpoint(self: &Arc<Self>) -> Result<(), TransferError> {
        let running = Arc::clone(&self.running).lock_owned().await;
        let me = Arc::clone(self);
        tokio::task::spawn_blocking(move || {
            let _running = running;
            if let Some(error) = me.failure() {
                return Err(error);
            }
            let result = me.checkpoint_blocking();
            if let Err(e) = &result {
                me.failure.lock().get_or_insert_with(|| e.clone());
            }
            result
        })
        .await
        .map_err(|e| TransferError::from(format!("checkpoint task panicked: {e}")))?
    }

    // Flushes everything outstanding and returns a seal only when no checkpoint has failed.
    pub async fn seal(self: &Arc<Self>) -> Result<Sealed, TransferError> {
        self.checkpoint().await?;
        if let Some(e) = self.failure() {
            return Err(e);
        }
        Ok(Sealed(()))
    }

    // Flushes finished and running files, then renames parts and records progress, giving the first error.
    fn checkpoint_blocking(&self) -> Result<(), TransferError> {
        let items: Vec<Pending> = std::mem::take(&mut *self.pending.lock());
        self.written.store(0, Ordering::Relaxed);
        let running: Vec<Arc<dyn InProgress>> = self.in_progress.lock().values().map(Arc::clone).collect();
        if items.is_empty() && running.is_empty() {
            return Ok(());
        }

        let records: Vec<Box<dyn FnOnce() + Send>> = running.iter().filter_map(|f| f.snapshot()).collect();
        let mut targets: Vec<FlushTarget> = items.iter().filter_map(Pending::flush_target).collect();
        targets.extend(running.iter().filter_map(|f| f.handle().map(|h| (f.path().to_path_buf(), Some(h), false))));
        flush_all(&targets)?;
        drop(targets);

        let mut first_error: Option<TransferError> = None;
        for item in items {
            match item {
                Pending::Part { handle, part, dest, live, cleanup } => {
                    drop(handle);
                    if live {
                        if let Some(note) = &self.before_live_rename {
                            note();
                        }
                    }
                    match crate::fsx::replace_file(&part, &dest) {
                        Ok(()) => cleanup(),
                        Err(e) => {
                            log::warn!("{} stays a verified part: {e}", part.display());
                            first_error.get_or_insert(e);
                        }
                    }
                }
                Pending::InPlace { handle, .. } => drop(handle),
                Pending::Adopted { .. } => {}
                Pending::Marker { path } => {
                    let _ = std::fs::remove_file(path);
                }
            }
        }
        for record in records {
            record();
        }
        self.checkpoints.fetch_add(1, Ordering::Relaxed);
        match first_error {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }
}

// Flushes many files in parallel, then empties each drive's cache once.
fn flush_all(targets: &[FlushTarget]) -> Result<(), TransferError> {
    flush_with(targets, write_back, std::fs::File::sync_data)
}

// Fails the batch before recording progress if either the fallback write or final flush fails.
fn flush_with(
    targets: &[FlushTarget],
    write: impl Fn(&std::fs::File) -> std::io::Result<()> + Sync,
    sync: impl Fn(&std::fs::File) -> std::io::Result<()> + Sync,
) -> Result<(), TransferError> {
    let cursor = AtomicUsize::new(0);
    let failure = Mutex::new(None);
    let volumes: Mutex<HashMap<std::ffi::OsString, Arc<std::fs::File>>> = Mutex::new(HashMap::new());
    std::thread::scope(|scope| {
        for _ in 0..FLUSH_THREADS.min(targets.len()) {
            scope.spawn(|| loop {
                let i = cursor.fetch_add(1, Ordering::Relaxed);
                let Some((path, handle, optional)) = targets.get(i) else {
                    return;
                };
                let handle = match handle {
                    Some(h) => Arc::clone(h),
                    None => match std::fs::OpenOptions::new().write(true).open(path) {
                        Ok(f) => Arc::new(f),
                        Err(e) if *optional && e.kind() == std::io::ErrorKind::NotFound => continue,
                        Err(e) => {
                            failure.lock().get_or_insert_with(|| {
                                TransferError::io_worded(format!("Could not open {} to flush: {e}", path.display()), &e)
                            });
                            continue;
                        }
                    },
                };
                if write(&handle).is_err() {
                    if let Err(e) = sync(&handle) {
                        failure.lock().get_or_insert_with(|| {
                            TransferError::io_worded(format!("Could not flush {}: {e}", path.display()), &e)
                        });
                    }
                } else {
                    volumes.lock().entry(volume_key(path)).or_insert(handle);
                }
            });
        }
    });
    for (volume, handle) in volumes.into_inner() {
        if let Err(e) = sync(&handle) {
            let worded = format!("Could not flush volume {volume:?}: {e}");
            failure.lock().get_or_insert_with(|| TransferError::io_worded(worded, &e));
        }
    }
    failure.into_inner().map_or(Ok(()), Err)
}

// Returns the drive prefix of a path in upper case, used to group files by volume.
fn volume_key(path: &Path) -> std::ffi::OsString {
    match path.components().next() {
        Some(std::path::Component::Prefix(prefix)) => prefix.as_os_str().to_ascii_uppercase(),
        _ => std::ffi::OsString::new(),
    }
}

// Pushes a file's cached writes to the drive without waiting for the drive cache to empty.
#[cfg(windows)]
fn write_back(file: &std::fs::File) -> std::io::Result<()> {
    use std::ffi::c_void;
    use std::os::windows::io::AsRawHandle;

    #[repr(C)]
    struct IoStatusBlock {
        status: usize,
        information: usize,
    }

    #[link(name = "ntdll")]
    extern "system" {
        fn NtFlushBuffersFileEx(
            file: *mut c_void,
            flags: u32,
            parameters: *const c_void,
            parameters_size: u32,
            io_status: *mut IoStatusBlock,
        ) -> i32;
    }

    const FLUSH_FLAGS_NO_SYNC: u32 = 0x0000_0002;
    let mut io_status = IoStatusBlock { status: 0, information: 0 };
    let status =
        unsafe { NtFlushBuffersFileEx(file.as_raw_handle(), FLUSH_FLAGS_NO_SYNC, std::ptr::null(), 0, &mut io_status) };
    if status >= 0 {
        Ok(())
    } else {
        Err(std::io::Error::other(format!("NtFlushBuffersFileEx failed with {:#x}", status as u32)))
    }
}

// Flushes a file's data to disk on systems without a batched write-back.
#[cfg(not(windows))]
fn write_back(file: &std::fs::File) -> std::io::Result<()> {
    file.sync_data()
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicBool;

    use super::*;

    // ------------ Durability Ledger Tests ------------

    struct Growing {
        path: PathBuf,
        handle: Arc<std::fs::File>,
        recorded: Arc<Mutex<Vec<u64>>>,
    }

    impl InProgress for Growing {
        fn path(&self) -> &Path {
            &self.path
        }
        fn handle(&self) -> Option<Arc<std::fs::File>> {
            Some(Arc::clone(&self.handle))
        }
        fn snapshot(&self) -> Option<Box<dyn FnOnce() + Send>> {
            let len = self.handle.metadata().map(|m| m.len()).unwrap_or(0);
            let recorded = Arc::clone(&self.recorded);
            Some(Box::new(move || recorded.lock().push(len)))
        }
    }

    #[tokio::test]
    async fn parts_are_renamed_only_at_a_checkpoint_and_records_follow_the_flush() {
        let dir = crate::testing::scratch_dir("ledger");
        let dest = dir.join("a.pak");
        let part = crate::part::part_path_for(&dest);
        std::fs::write(&dest, b"old").unwrap();
        std::fs::write(&part, b"new").unwrap();
        let marker = dir.join(".pending");
        std::fs::write(&marker, b"").unwrap();
        let noted = Arc::new(AtomicBool::new(false));
        let seen = Arc::clone(&noted);
        let ledger = Ledger::new(Some(Arc::new(move || seen.store(true, Ordering::SeqCst))));

        let growing_path = dir.join("b.pak.part");
        let growing = Arc::new(std::fs::File::create(&growing_path).unwrap());
        crate::fsx::write_all_at(&growing, b"12345", 0).unwrap();
        let recorded = Arc::new(Mutex::new(Vec::new()));
        let token = ledger.track(Arc::new(Growing {
            path: growing_path,
            handle: Arc::clone(&growing),
            recorded: Arc::clone(&recorded),
        }));

        let cleaned = Arc::new(AtomicBool::new(false));
        let did_clean = Arc::clone(&cleaned);
        ledger.complete_part(None, part.clone(), dest.clone(), true, move || did_clean.store(true, Ordering::SeqCst));
        ledger.clear_marker(marker.clone());
        let before = std::fs::read(&dest).unwrap();
        let marker_before = marker.exists();

        ledger.checkpoint().await.unwrap();
        let after = std::fs::read(&dest).unwrap();
        drop(token);
        let sealed = ledger.seal().await;
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(before, b"old");
        assert!(marker_before);
        assert_eq!(after, b"new");
        assert!(!part.exists());
        assert!(!marker.exists());
        assert!(noted.load(Ordering::SeqCst), "a live file was about to change");
        assert!(cleaned.load(Ordering::SeqCst));
        assert_eq!(*recorded.lock(), vec![5]);
        assert!(sealed.is_ok());
        assert_eq!(ledger.checkpoints(), 1, "an empty seal does no work");
    }

    #[tokio::test]
    async fn adopted_files_are_flushed_at_the_seal_and_skipped_folders_left_alone() {
        let dir = crate::testing::scratch_dir("ledger-adopt");
        std::fs::create_dir_all(dir.join("Data/sub")).unwrap();
        std::fs::create_dir_all(dir.join("download")).unwrap();
        std::fs::write(dir.join("game.exe"), b"exe").unwrap();
        std::fs::write(dir.join("Data/sub/a.pak"), b"pak").unwrap();
        std::fs::write(dir.join("download/archive.zip"), b"zip").unwrap();
        let ledger = Ledger::new(None);
        let skip = dir.join("download");
        let adopted = ledger.adopt_tree(&dir, &[skip.as_path()]);
        ledger.adopt_file(dir.join("gone.bin"));
        let pending = ledger.has_pending();
        let sealed = ledger.seal().await;
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(adopted, 2);
        assert!(pending);
        assert!(sealed.is_ok(), "a file that vanished is not a failure");
        assert!(!ledger.has_pending());
    }

    #[test]
    fn both_fallback_and_drive_flush_errors_fail_the_batch() {
        let dir = crate::testing::scratch_dir("failed-flush");
        let path = dir.join("f");
        let targets = [(path.clone(), Some(Arc::new(std::fs::File::create(&path).unwrap())), false)];
        let fail = |_: &std::fs::File| Err(std::io::Error::other("disk offline"));
        assert!(flush_with(&targets, fail, fail).is_err());
        assert!(flush_with(&targets, |_| Ok(()), fail).is_err());
        assert!(flush_with(&targets, fail, |_| Ok(())).is_ok());
        drop(targets);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn a_missing_closed_part_blocks_the_batch_but_an_adopted_file_may_disappear() {
        let dir = crate::testing::scratch_dir("closed-part");
        let ledger = Ledger::new(None);
        ledger.adopt_file(dir.join("optional"));
        ledger.checkpoint().await.unwrap();
        let marker = dir.join("pending");
        std::fs::write(&marker, []).unwrap();
        ledger.clear_marker(marker.clone());
        ledger.complete_part(None, dir.join("required.part"), dir.join("game"), false, || {});
        assert!(ledger.seal().await.is_err());
        assert!(marker.exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn a_failed_flush_keeps_markers_and_refuses_later_seals() {
        let dir = crate::testing::scratch_dir("failed-marker");
        let marker = dir.join("pending");
        std::fs::write(&marker, []).unwrap();
        let ledger = Ledger::new(None);
        ledger.adopt_file(dir.clone());
        ledger.clear_marker(marker.clone());
        assert!(ledger.checkpoint().await.is_err());
        assert!(ledger.seal().await.is_err());
        assert!(marker.exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn shutdown_waits_for_a_checkpoint_that_fails_after_stop() {
        let dir = crate::testing::scratch_dir("checkpoint-shutdown");
        let part = dir.join("game.part");
        std::fs::write(&part, b"verified").unwrap();
        let entered = Arc::new(tokio::sync::Notify::new());
        let signal = entered.clone();
        let (release, wait) = std::sync::mpsc::channel();
        let wait = Mutex::new(wait);
        let ledger = Ledger::new(Some(Arc::new(move || {
            signal.notify_one();
            wait.lock().recv_timeout(Duration::from_secs(10)).unwrap();
        })));
        ledger.complete_part(None, part.clone(), dir.join("missing/game"), true, || {});
        let checkpoints = ledger.start(&tokio::runtime::Handle::current(), Duration::from_secs(60));
        ledger.wake.notify_one();
        tokio::time::timeout(Duration::from_secs(10), entered.notified()).await.unwrap();
        let finish = checkpoints.finish();
        tokio::pin!(finish);
        tokio::select! {
            biased;
            _ = &mut finish => panic!("checkpoint returned before its rename"),
            _ = std::future::ready(()) => {}
        }
        release.send(()).unwrap();
        let error = finish.await.unwrap_err();
        assert_eq!(ledger.seal().await.err(), Some(error));
        assert_eq!(std::fs::read(&part).unwrap(), b"verified");
        let resumed = Ledger::new(None);
        resumed.complete_part(None, part, dir.join("game"), true, || {});
        resumed.seal().await.unwrap();
        assert_eq!(std::fs::read(dir.join("game")).unwrap(), b"verified");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn a_failed_rename_keeps_the_part_and_refuses_the_seal() {
        let dir = crate::testing::scratch_dir("ledger-fail");
        let dest = dir.join("missing-dir").join("a.pak");
        let part = dir.join("a.pak.part");
        std::fs::write(&part, b"new").unwrap();
        let ledger = Ledger::new(None);
        ledger.complete_part(None, part.clone(), dest, false, || {});
        let sealed = ledger.seal().await;
        let kept = part.exists();
        let _ = std::fs::remove_dir_all(&dir);

        assert!(sealed.is_err());
        assert!(kept);
    }
}
