// ------------ File Validator and Install Records ------------
// Checks installed files by size and checksum on a few worker threads and hands back the ones to repair.
// Also keeps what an install leaves in its folder: the ownership marker, the install record and the version file.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use peebify_transfer::part::discard_part;
use peebify_transfer::Sealed;
use serde_json::{json, Value};

use crate::backend::downloads::engine::{JobCore, JobKind};
use crate::backend::downloads::manifest::{Entry, Hash, Manifest, Pack, Source};
use crate::backend::downloads::queue::{Phase, Update};
use crate::backend::downloads::repair::stray_artifact;
use crate::backend::library::game_profiles;
use crate::backend::system::fs_util::manifest_key;
use crate::backend::system::host;

const LOGGED_INVALID_FILES: usize = 25;
const GAMING_WORKERS: usize = 2;
const GAMING_RECHECK: Duration = Duration::from_millis(250);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileCheck {
    Valid,
    Missing,
    SizeMismatch,
    HashMismatch,
    Unreadable,
}

impl FileCheck {
    // Returns the words the log uses for this check result, such as fails the checksum.
    pub(crate) fn describe(self) -> &'static str {
        match self {
            FileCheck::Valid => "is valid",
            FileCheck::Missing => "is missing",
            FileCheck::SizeMismatch => "has the wrong size",
            FileCheck::HashMismatch => "fails the checksum",
            FileCheck::Unreadable => "could not be read",
        }
    }
}

type StampedHash = ((u64, u64), String);

pub struct FileValidator;

impl FileValidator {
    // Checks one file against its expected size and checksum, checking by size alone when none is given.
    pub fn check(
        path: &Path,
        expected_size: u64,
        expected_md5: &str,
        cancelled: Option<&AtomicBool>,
        on_progress: impl FnMut(u64),
    ) -> Result<FileCheck, String> {
        Self::hashed(path, expected_size, expected_md5, cancelled, on_progress).map(|(check, _)| check)
    }

    // Checks one file and also returns the checksum it computed, erroring only when cancelled.
    pub fn hashed(
        path: &Path,
        expected_size: u64,
        expected_md5: &str,
        cancelled: Option<&AtomicBool>,
        mut on_progress: impl FnMut(u64),
    ) -> Result<(FileCheck, Option<StampedHash>), String> {
        let meta = match std::fs::metadata(path) {
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok((FileCheck::Missing, None)),
            Err(e) => {
                log::debug!("validate: could not stat {}: {e}", path.display());
                return Ok((FileCheck::Unreadable, None));
            }
        };
        if meta.len() != expected_size {
            return Ok((FileCheck::SizeMismatch, None));
        }
        if expected_md5.is_empty() {
            return Ok((FileCheck::Valid, None));
        }

        let stamp = if meta.is_file() { modified_nanos(&meta).map(|time| (meta.len(), time)) } else { None };
        match crate::backend::system::fs_util::checksum_file(
            path,
            expected_md5,
            &mut || cancelled.is_some_and(|flag| flag.load(Ordering::SeqCst)),
            &mut |n| on_progress(n),
        ) {
            Ok(actual) if crate::backend::system::fs_util::checksum_matches(expected_md5, &actual) => {
                Ok((FileCheck::Valid, stamp.map(|at| (at, actual))))
            }
            Ok(actual) => Ok((FileCheck::HashMismatch, stamp.map(|at| (at, actual)))),
            Err(e) if e.kind == crate::backend::system::fs_util::FailureKind::Cancelled => {
                Err("Validation cancelled".to_string())
            }
            Err(e) => {
                log::warn!("validate: {e}");
                Ok((FileCheck::Unreadable, None))
            }
        }
    }
}

// ------------ Hashed Files ------------
// Checksums a check already read, with each file's size and time then, so a later step can skip a reread.
// An answer holds only while the file keeps that size and time, and only for a checksum of the same kind.
#[derive(Clone, Debug, Default)]
pub(super) struct Hashed(HashMap<String, Vec<StampedHash>>);

impl Hashed {
    // Remembers a checksum read for a file at the given size and modified time.
    pub(super) fn note(&mut self, key: String, stamp: (u64, u64), actual: String) {
        self.0.entry(key).or_default().push((stamp, actual));
    }

    // Adds every checksum another check learned to this one.
    pub(super) fn extend(&mut self, other: Hashed) {
        for (key, seen) in other.0 {
            self.0.entry(key).or_default().extend(seen);
        }
    }

    // Tells whether a file at this stamp is known to match the hash, or None when nothing fits to ask.
    pub(super) fn knows(&self, key: &str, stamp: Option<(u64, u64)>, hash: Hash) -> Option<bool> {
        let (stamp, expected) = (stamp?, hash.expected());
        let same_kind = |actual: &str| std::mem::discriminant(&Hash::parse(actual)) == std::mem::discriminant(&hash);
        let seen = self.0.get(key)?.iter().filter(|(at, actual)| *at == stamp && same_kind(actual));
        let mut answers = seen.map(|(_, actual)| actual.eq_ignore_ascii_case(&expected)).peekable();
        answers.peek()?;
        Some(answers.all(|matched| matched))
    }
}

pub(super) struct Checked {
    pub(super) invalid: Vec<Entry>,
    pub(super) hashed: Hashed,
}

// Checks the files on worker threads with progress and returns the ones missing or wrong.
pub(super) async fn check_files(
    job: &Arc<JobCore>,
    dir: &Path,
    files: Vec<Entry>,
    quick: bool,
    status: &str,
    after_fetch: bool,
) -> Result<Vec<(Entry, FileCheck)>, String> {
    check_hashing::<false>(job, dir, files, quick, status, after_fetch).await.map(|(flagged, _)| flagged)
}

// Checks the files with progress, returning the bad ones and the checksums it read along the way.
pub(super) async fn check_hashing<const RETAIN: bool>(
    job: &Arc<JobCore>,
    dir: &Path,
    files: Vec<Entry>,
    quick: bool,
    status: &str,
    after_fetch: bool,
) -> Result<(Vec<(Entry, FileCheck)>, Hashed), String> {
    let total = files.len();
    let total_bytes: u64 = files.iter().map(|f| f.size).sum();
    job.tracker.begin("validating", total_bytes as f64, total, None);
    log::info!(
        "{}: checking {total} files ({:.2} GB){}.",
        job.profile_id(),
        peebify_transfer::progress::gib(total_bytes as f64),
        if quick { " by size" } else { "" }
    );
    let started = Instant::now();
    let report: Arc<dyn Fn() + Send + Sync> = {
        let (job, status) = (Arc::clone(job), status.to_string());
        Arc::new(move || {
            if !job.tracker.should_update_ui() {
                return;
            }
            if after_fetch {
                job.send_progress(Update::new(Phase::Verifying).kind("verify"), &status, json!({}));
            } else {
                job.report_scan(&status);
            }
        })
    };
    let workers = match job.kind {
        JobKind::Repair => peebify_transfer::cores().min(8),
        _ => crate::backend::system::platform::validation_workers(),
    };
    let (dir, worker_job, worker_report) = (dir.to_path_buf(), Arc::clone(job), Arc::clone(&report));
    let flagged = host::spawn_blocking(move || {
        let (job, report) = (worker_job, worker_report);
        let cancelled = job.gate.flag();
        let playing = || crate::backend::system::http::shared_transfer().is_playing();
        par_scan(&files, workers, "validation worker", playing, Vec::new, |scratch, file| {
            job.block_while_paused();
            if cancelled.load(Ordering::SeqCst) {
                return Err("Validation cancelled".to_string());
            }
            let path = match crate::backend::system::fs_util::safe_join(&dir, &file.path) {
                Ok(path) => path,
                Err(e) => {
                    log::warn!("validate: skipping a file: {e}");
                    return Ok(None);
                }
            };
            let mut hashed = 0u64;
            let mut on_progress = |chunk: u64| {
                hashed += chunk;
                job.tracker.update_validation_progress(chunk as f64);
                report();
                job.block_while_paused();
            };
            let (flagged, noted) = match &file.source {
                Source::Chunks { .. } => {
                    (super::manifest::scan_chunks(&path, file, scratch, cancelled, &mut on_progress)?, None)
                }
                Source::Segments { .. } => {
                    (super::manifest::scan_segments(&path, file, quick, scratch, cancelled, &mut on_progress)?, None)
                }
                _ => {
                    let expected = if quick { String::new() } else { file.hash.expected() };
                    let (check, actual) =
                        FileValidator::hashed(&path, file.size, &expected, Some(cancelled), &mut on_progress)?;
                    let noted =
                        actual.filter(|_| RETAIN).map(|(stamp, actual)| (manifest_key(&file.path), stamp, actual));
                    ((check != FileCheck::Valid).then(|| (file.clone(), check)), noted)
                }
            };
            let unreported = file.size.saturating_sub(hashed);
            if unreported > 0 {
                job.tracker.update_validation_progress(unreported as f64);
            }
            report();
            Ok((flagged.is_some() || noted.is_some()).then_some((flagged, noted)))
        })
    })
    .await
    .map_err(|e| format!("validation worker panicked: {e}"))??;
    let mut hashed = Hashed::default();
    let flagged: Vec<(Entry, FileCheck)> = flagged
        .into_iter()
        .filter_map(|(flagged, noted)| {
            if let Some((key, stamp, actual)) = noted {
                hashed.note(key, stamp, actual);
            }
            flagged
        })
        .collect();

    job.tracker.force_next_update();
    report();
    let count = |kind: FileCheck| flagged.iter().filter(|(_, check)| *check == kind).count();
    log::info!(
        "{}: checked {total} files in {:.1}s, {} invalid ({} missing, {} wrong size, {} bad checksum, {} unreadable).",
        job.profile_id(),
        started.elapsed().as_secs_f64(),
        flagged.len(),
        count(FileCheck::Missing),
        count(FileCheck::SizeMismatch),
        count(FileCheck::HashMismatch),
        count(FileCheck::Unreadable),
    );
    for (file, check) in flagged.iter().take(LOGGED_INVALID_FILES) {
        log::info!("Invalid file: {} {}", file.path, check.describe());
    }
    if flagged.len() > LOGGED_INVALID_FILES {
        log::info!("{} more invalid files are not listed.", flagged.len() - LOGGED_INVALID_FILES);
    }
    Ok((flagged, hashed))
}

// Runs a scan over the items on several threads, two calm ones while a game plays, and returns finds in item order.
pub(super) fn par_scan<T, S, R>(
    items: &[T],
    workers: usize,
    label: &str,
    playing: impl Fn() -> bool + Sync,
    init: impl Fn() -> S + Sync,
    scan: impl Fn(&mut S, &T) -> Result<Option<R>, String> + Sync,
) -> Result<Vec<R>, String>
where
    T: Sync,
    R: Send,
{
    let workers = workers.min(items.len()).max(1);
    let (cursor, started) = (AtomicUsize::new(0), AtomicUsize::new(0));
    let stop = AtomicBool::new(false);
    let first_error: Mutex<Option<String>> = Mutex::new(None);
    let fail = |e: String| {
        stop.store(true, Ordering::SeqCst);
        let mut slot = first_error.lock();
        if slot.is_none() {
            *slot = Some(e);
        }
    };
    let mut collected: Vec<(usize, R)> = Vec::new();
    std::thread::scope(|scope| {
        let handles: Vec<_> = (0..workers)
            .map(|_| {
                scope.spawn(|| {
                    let mut state = init();
                    let mut local: Vec<(usize, R)> = Vec::new();
                    let spare = started.fetch_add(1, Ordering::SeqCst) >= GAMING_WORKERS;
                    while !stop.load(Ordering::SeqCst) {
                        let gaming = playing();
                        if spare && gaming && cursor.load(Ordering::SeqCst) < items.len() {
                            std::thread::sleep(GAMING_RECHECK);
                            continue;
                        }
                        let index = cursor.fetch_add(1, Ordering::SeqCst);
                        let Some(item) = items.get(index) else {
                            break;
                        };
                        match peebify_transfer::beside_game(gaming, || scan(&mut state, item)) {
                            Ok(Some(found)) => local.push((index, found)),
                            Ok(None) => {}
                            Err(e) => {
                                fail(e);
                                break;
                            }
                        }
                    }
                    local
                })
            })
            .collect();
        for handle in handles {
            match handle.join() {
                Ok(local) => collected.extend(local),
                Err(_) => fail(format!("{label} panicked")),
            }
        }
    });
    if let Some(e) = first_error.into_inner() {
        return Err(e);
    }
    collected.sort_by_key(|(index, _)| *index);
    Ok(collected.into_iter().map(|(_, found)| found).collect())
}

// ------------ Install Folder Bookkeeping ------------
// Marks the install folder as ours, sweeps leftover part files the clean-up can prove are Peebify's, and writes the
// game's own config files.
pub(in crate::backend) const GAME_CONFIG_FILE: &str = "launcherDownloadConfig.json";
pub(in crate::backend) const INSTALL_MARKER_FILE: &str = ".peebify-install";

// Tells whether a folder exists and holds nothing.
fn dir_is_empty(dir: &Path) -> bool {
    std::fs::read_dir(dir).map(|mut entries| entries.next().is_none()).unwrap_or(false)
}

// Checks the install folder is writable and short enough, then marks it as this game's install.
pub(super) fn prepare_install_dir(install_path: &Path, game_id: &str) -> Result<(), String> {
    if game_profiles::is_windows_folder(install_path) {
        return Err(game_profiles::WINDOWS_FOLDER_REFUSAL.to_string());
    }
    let owned_dir = !install_path.exists() || dir_is_empty(install_path);

    let profile = game_profiles::profile(game_id);
    if let Some(too_deep) = game_profiles::path_budget_error(install_path, profile) {
        if owned_dir {
            return Err(too_deep);
        }
        log::warn!(
            "{} is installed at {} ({} characters), which is deeper than the {} this game can work from. {too_deep}",
            game_profiles::display_name(profile),
            install_path.display(),
            game_profiles::root_len(install_path),
            game_profiles::max_install_root_len(profile),
        );
    }

    let not_writable = |e: &std::io::Error| {
        if crate::backend::system::fs_util::is_access_denied(e) {
            log::warn!("{} is not writable: {e}", install_path.display());
            crate::backend::system::fs_util::not_writable_message(install_path)
        } else {
            crate::backend::system::fs_util::fmt_io(&format!("Could not prepare {}", install_path.display()), e)
        }
    };
    crate::backend::system::fs_util::probe_writable(install_path).map_err(|e| not_writable(&e))?;

    let marker = install_path.join(INSTALL_MARKER_FILE);
    if marker.exists() {
        let owner =
            read_install_marker(install_path).and_then(|m| m.get("gameId").and_then(Value::as_str).map(str::to_string));
        if owner.as_deref() == Some(game_id) {
            return Ok(());
        }
        log::warn!(
            "Replacing the install marker in {} (it was for {}).",
            install_path.display(),
            owner.as_deref().unwrap_or("an unknown game")
        );
    }
    let payload = json!({
        "gameId": game_id,
        "ownedDir": owned_dir,
        "startedAt": jiff::Timestamp::now().to_string(),
    });
    let text = serde_json::to_string_pretty(&payload).map_err(|e| e.to_string())?;
    let tmp = crate::backend::system::fs_util::tmp_sibling(&marker);
    let written =
        std::fs::write(&tmp, text).and_then(|()| crate::backend::system::fs_util::replace_retrying(&tmp, &marker));
    if let Err(e) = written {
        let _ = std::fs::remove_file(&tmp);
        if crate::backend::system::fs_util::is_access_denied(&e) {
            return Err(not_writable(&e));
        }
        log::warn!("Could not write install marker {}: {e}", marker.display());
    }
    Ok(())
}

// Removes the install marker from a folder, staying quiet when there is none.
pub(in crate::backend) fn clear_install_marker(install_path: &Path) {
    let marker = install_path.join(INSTALL_MARKER_FILE);
    if let Err(e) = std::fs::remove_file(&marker) {
        if e.kind() != std::io::ErrorKind::NotFound {
            log::warn!("Could not remove install marker {}: {e}", marker.display());
        }
    }
}

// Reads the install marker in a folder, or None when it is missing or broken.
fn read_install_marker(install_path: &Path) -> Option<Value> {
    let text = std::fs::read_to_string(install_path.join(INSTALL_MARKER_FILE)).ok()?;
    serde_json::from_str(&text).ok()
}

// Tells whether Peebify made the install folder itself, or None when it has no marker.
pub(in crate::backend) fn install_marker_owns_dir(install_path: &Path) -> Option<bool> {
    let marker = read_install_marker(install_path)?;
    Some(marker.get("ownedDir").and_then(|v| v.as_bool()).unwrap_or(false))
}

// Lists every file under a folder.
fn list_paths(dir: &Path) -> Vec<PathBuf> {
    crate::backend::system::fs_util::list_files(dir).into_iter().map(|(path, _)| path).collect()
}

// Tells whether the marker says Peebify made the folder for this very game.
fn marker_owns_dir_for(marker: &Value, game_id: &str) -> bool {
    marker.get("ownedDir").and_then(Value::as_bool).unwrap_or(false)
        && marker.get("gameId").and_then(Value::as_str) == Some(game_id)
}

pub(super) const PATCH_SUFFIX: &str = ".peebify-patch";
pub(super) const STAGED_SUFFIX: &str = ".peebify-new";
pub(super) const PENDING_SUFFIX: &str = ".peebify-pending";

pub(super) const PART_ARTIFACT_SUFFIXES: &[&str] = &[
    ".part",
    ".part.segments.json",
    ".part.segments.json.tmp",
    ".part.id.json",
    ".part.id.json.tmp",
    ".peebify_tmp",
    ".peebify-tmp",
    ".peebify-part",
    ".peebify-zip",
    STAGED_SUFFIX,
    PATCH_SUFFIX,
];

// Tells whether a file name is a part or staging file a download leaves while it works.
fn is_part_artifact(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    PART_ARTIFACT_SUFFIXES.iter().any(|suffix| name.len() > suffix.len() && name.ends_with(suffix))
}

// Returns the keys of every file the install record lists, counting the game's kept file list for older installs.
fn recorded_keys(install_path: &Path, game_id: &str) -> HashSet<String> {
    let publisher = super::manifest::publisher(game_profiles::profile(game_id));
    let kept = super::manifest::kept_index(&*publisher);
    Record::load_with(install_path, kept).files().iter().map(|file| manifest_key(&file.path)).collect()
}

// Removes abandoned part files older than the given age that the record does not list, with counts.
pub(in crate::backend) fn sweep_orphaned_parts(
    install_path: &Path,
    game_id: &str,
    min_age: std::time::Duration,
) -> (u64, u64) {
    if !install_path.is_dir() {
        return (0, 0);
    }

    let parts: Vec<PathBuf> = list_paths(install_path).into_iter().filter(|f| is_part_artifact(f)).collect();
    if parts.is_empty() {
        return (0, 0);
    }
    let recorded = recorded_keys(install_path, game_id);

    let mut removed_files = 0u64;
    let mut removed_bytes = 0u64;
    for file in parts.iter().filter(|f| stray_artifact(install_path, f, &recorded)) {
        let Ok(meta) = std::fs::symlink_metadata(file) else {
            continue;
        };
        let stale = meta.modified().ok().and_then(|m| m.elapsed().ok()).is_some_and(|age| age >= min_age);
        if !stale {
            continue;
        }
        let size = meta.len();
        match std::fs::remove_file(file) {
            Ok(()) => {
                removed_files += 1;
                removed_bytes += size;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => log::warn!("Part sweep: could not remove {}: {e}", file.display()),
        }
    }

    if removed_files > 0 {
        log::info!(
            "Part sweep: removed {removed_files} abandoned part file(s), {:.2} GB from {}.",
            removed_bytes as f64 / 1e9,
            install_path.display()
        );
    }
    (removed_files, removed_bytes)
}

// Removes an unfinished install, the whole folder when Peebify made it, otherwise only its part files.
pub(super) fn discard_partial_install_for(install_path: &Path, game_id: &str) -> (u64, u64) {
    let Some(marker) = read_install_marker(install_path) else {
        log::info!("Discard: no install marker at {}; leaving the folder untouched.", install_path.display());
        return (0, 0);
    };
    let owned_dir = marker_owns_dir_for(&marker, game_id);

    let mut files = list_paths(install_path);
    if !owned_dir {
        let recorded = recorded_keys(install_path, game_id);
        files.retain(|f| {
            (is_part_artifact(f) && stray_artifact(install_path, f, &recorded))
                || f.file_name().is_some_and(|n| n == INSTALL_MARKER_FILE)
        });
    }

    let mut removed_files = 0u64;
    let mut removed_bytes = 0u64;
    for file in &files {
        let size = std::fs::metadata(file).map(|m| m.len()).unwrap_or(0);
        match std::fs::remove_file(file) {
            Ok(()) => {
                removed_files += 1;
                removed_bytes += size;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => log::warn!("Discard: could not remove {}: {e}", file.display()),
        }
    }

    if owned_dir {
        if let Err(e) = std::fs::remove_dir_all(install_path) {
            if e.kind() != std::io::ErrorKind::NotFound {
                log::warn!("Discard: could not remove {}: {e}", install_path.display());
            }
        }
    }

    log::info!(
        "Discard: removed {removed_files} file(s), {:.2} GB from {} (owned={owned_dir}).",
        removed_bytes as f64 / 1e9,
        install_path.display()
    );
    (removed_files, removed_bytes)
}

#[derive(Default, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub(in crate::backend) struct SavedIndex {
    #[serde(default, alias = "resources")]
    pub(in crate::backend) resource: Vec<SavedEntry>,
    #[serde(default)]
    pub(in crate::backend) zip_infos: Vec<Value>,
    #[serde(default)]
    pub(in crate::backend) group_infos: Vec<Value>,
    #[serde(default)]
    pub(in crate::backend) delete_files: Vec<Value>,
}

#[derive(serde::Deserialize)]
#[serde(from = "Value")]
pub(in crate::backend) struct SavedEntry {
    pub(in crate::backend) entry: Entry,
    pub(in crate::backend) from_folder: bool,
}

impl From<Value> for SavedEntry {
    // Drops each temporary JSON object as soon as the ordinary entry reader has converted it.
    fn from(value: Value) -> Self {
        Self::of(&value)
    }
}

impl SavedEntry {
    // Reads one resource row, noting whether it names a folder it is fetched from.
    fn of(value: &Value) -> Self {
        Self { entry: Entry::from_json(value, ""), from_folder: value.get("fromFolder").is_some() }
    }
}

impl SavedIndex {
    // Builds the index from a whole JSON tree, taking resource over resources and skipping lists of the wrong type.
    fn of(data: &Value) -> Self {
        let list = |key: &str| data.get(key).and_then(Value::as_array).cloned().unwrap_or_default();
        let rows = data.get("resource").or_else(|| data.get("resources")).and_then(Value::as_array);
        Self {
            resource: rows.map(|rows| rows.iter().map(SavedEntry::of).collect()).unwrap_or_default(),
            zip_infos: list("zipInfos"),
            group_infos: list("groupInfos"),
            delete_files: list("deleteFiles"),
        }
    }
}

// Parses a resource index one row at a time, reading the whole tree only when it has both spellings or odd types.
pub(in crate::backend) fn parse_index(text: &str) -> serde_json::Result<SavedIndex> {
    match serde_json::from_str::<SavedIndex>(text) {
        Err(error) if error.is_data() => serde_json::from_str::<Value>(text).map(|data| SavedIndex::of(&data)),
        parsed => parsed,
    }
}

// Reads a saved index file's entries, or none when it is missing or unreadable.
pub(super) fn read_index_file(path: &Path) -> Vec<Entry> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    parse_index(&text).map(|index| index.resource.into_iter().map(|row| row.entry).collect()).unwrap_or_default()
}

#[derive(serde::Serialize)]
struct LocalIndex<'a> {
    #[serde(serialize_with = "serialize_entries")]
    resource: &'a [Entry],
}

// Serializes one entry at a time to avoid holding two complete JSON trees during a save.
fn serialize_entries<S: serde::Serializer>(files: &[Entry], serializer: S) -> Result<S::Ok, S::Error> {
    #[derive(serde::Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Row<'a> {
        dest: &'a str,
        size: String,
        md5: String,
        full_url: Option<&'a str>,
    }
    serializer.collect_seq(files.iter().map(|entry| Row {
        dest: &entry.path,
        size: entry.size.to_string(),
        md5: entry.hash.expected(),
        full_url: Some(entry.url()).filter(|url| !url.is_empty()),
    }))
}

// Saves the named local resource index used for quick repair, doing nothing for an empty list.
pub(super) fn write_local_index(dir: &Path, name: &str, files: &[Entry]) {
    if files.is_empty() {
        return;
    }
    let bytes = match serde_json::to_vec_pretty(&LocalIndex { resource: files }) {
        Ok(bytes) => bytes,
        Err(error) => {
            log::error!("Could not serialize the local game resources index: {error}");
            return;
        }
    };
    match crate::backend::system::fs_util::write_atomic(&dir.join(name), &bytes) {
        Ok(()) => log::info!("Local game resources index saved for quick repair."),
        Err(e) => log::error!("Failed to save local resources index: {e}"),
    }
}

// ------------ Version File ------------
// launcherDownloadConfig.json, which the game's official launcher reads, names the installed version.

// Writes the version file the game's official launcher reads.
pub fn update_game_config_file(sealed: &Sealed, install_path: &Path, version: &str) -> Result<(), String> {
    write_game_config(sealed, install_path, version, None, None)
}

// Writes the version file, with the app id and bundles when given.
pub(in crate::backend) fn write_game_config(
    _sealed: &Sealed,
    install_path: &Path,
    version: &str,
    app_id: Option<&str>,
    bundles: Option<Value>,
) -> Result<(), String> {
    let version = version.trim();
    let mut payload = match bundles {
        Some(bundles) => json!({ "version": version, "state": "", "bundles": bundles }),
        None => json!({ "version": version, "reUseVersion": "", "state": "" }),
    };
    if let Some(id) = app_id {
        payload["appId"] = json!(id);
    }
    let text = serde_json::to_string_pretty(&payload).map_err(|e| e.to_string())?;
    crate::backend::system::fs_util::write_atomic(&install_path.join(GAME_CONFIG_FILE), text.as_bytes())
}

// Returns the listed files that are missing or smaller or larger than their expected size.
pub(super) fn undersized_files(install_path: &Path, listed: Vec<(String, u64)>) -> HashSet<String> {
    listed
        .into_iter()
        .filter(|(dest, size)| {
            crate::backend::system::fs_util::safe_join(install_path, dest)
                .is_ok_and(|path| FileValidator::check(&path, *size, "", None, |_| {}) != Ok(FileCheck::Valid))
        })
        .map(|(dest, _)| dest)
        .collect()
}

// Removes the part files of the given download targets.
pub(super) fn remove_part_files(install_path: &Path, dests: &[String]) {
    for dest in dests {
        if let Ok(path) = crate::backend::system::fs_util::safe_join(install_path, dest) {
            discard_part(&path);
        }
    }
}

// ------------ Install Records ------------
// The install record Peebify keeps in a game's folder, and the older records its migration still reads.

// ------------ Install Record ------------
// What Peebify installed: version, unfinished update target, groups, source archive and each file's stamp.
// An untouched file skips its checksum, and older installs are read from the records older Peebify kept.
pub(in crate::backend::downloads) const INSTALL_RECORD_FILE: &str = "peebify-install.json";
const INSTALL_RECORD_FORMAT: &str = "peebify-install-v1";
pub(in crate::backend) const LOCAL_INDEX_FILE: &str = "LocalGameResources.json";
const SOPHON_RECORD_FILE: &str = "PeebifySophonManifest.json";
const SPLIT_RECORD_FILE: &str = "PeebifyManifest.json";
const BD2_RECORD_FILE: &str = "peebify_bd2_files.json";

#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
pub(in crate::backend) struct Record {
    format: String,
    pub(in crate::backend) version: String,
    #[serde(default)]
    pending: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(in crate::backend) groups: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(in crate::backend) packs: Vec<Pack>,
    files: Vec<RecordEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    leftovers: Vec<RecordEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(in crate::backend::downloads) unknown: Option<Unknown>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(in crate::backend::downloads) struct Unknown {
    pub(in crate::backend::downloads) files: u64,
    pub(in crate::backend::downloads) bytes: u64,
}

pub(in crate::backend) struct Tidied {
    pub(in crate::backend::downloads) leftovers: Vec<RecordEntry>,
    pub(in crate::backend::downloads) unknown: Unknown,
}

#[derive(serde::Deserialize)]
struct RecordHead {
    format: String,
    version: String,
    files: Count,
    #[serde(default)]
    unknown: Option<Unknown>,
}

struct Count(usize);

impl<'de> serde::Deserialize<'de> for Count {
    // Counts the items of a list without keeping any of them.
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Counter;
        impl<'de> serde::de::Visitor<'de> for Counter {
            type Value = Count;

            // Names what the counter reads, for parse errors.
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a list")
            }

            // Steps over every item of the list, counting them.
            fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<Count, A::Error> {
                let mut count = 0;
                while seq.next_element::<serde::de::IgnoredAny>()?.is_some() {
                    count += 1;
                }
                Ok(Count(count))
            }
        }
        deserializer.deserialize_seq(Counter)
    }
}

pub(in crate::backend) struct Summary {
    pub(in crate::backend) files: usize,
    pub(in crate::backend::downloads) unknown: Option<Unknown>,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub(in crate::backend) struct RecordEntry {
    #[serde(alias = "dest")]
    pub(in crate::backend) path: String,
    pub(in crate::backend) size: u64,
    #[serde(alias = "md5")]
    pub(in crate::backend) hash: String,
    #[serde(default)]
    pub(in crate::backend) mtime: Option<u64>,
}

impl RecordEntry {
    // Makes a record entry for a manifest entry, without a modified time.
    pub(in crate::backend::downloads) fn of(entry: &Entry) -> Self {
        Self { path: entry.path.to_string(), size: entry.size, hash: entry.hash.expected(), mtime: None }
    }

    // Tells whether the file still has the size and modified time it was recorded with.
    pub(in crate::backend) fn untouched(&self, dir: &Path) -> bool {
        self.mtime.is_some() && on_disk_stamp(dir, &self.path) == self.mtime.map(|mtime| (self.size, mtime))
    }
}

#[derive(Debug, Default)]
pub(in crate::backend) struct Triage {
    pub(in crate::backend) trusted: HashSet<String>,
    pub(in crate::backend) stale: HashSet<String>,
}

#[derive(Debug, PartialEq, Eq)]
enum Verdict {
    Check,
    Trusted,
    Stale,
}

// Tells whether a recorded file is trusted, stale or must be checked, from its stamp and checksum.
fn verdict(recorded: Option<&RecordEntry>, size: u64, hash: &str, on_disk: Option<(u64, u64)>) -> Verdict {
    let (Some(recorded), Some((len, mtime))) = (recorded, on_disk) else {
        return Verdict::Check;
    };
    let untouched = recorded.size == size && len == size && recorded.mtime == Some(mtime);
    if hash.is_empty() || recorded.hash.is_empty() || !untouched {
        Verdict::Check
    } else if recorded.hash.eq_ignore_ascii_case(hash) {
        Verdict::Trusted
    } else {
        Verdict::Stale
    }
}

impl Record {
    // Reads the install record in a folder, building one from older records when there is none.
    pub(in crate::backend) fn load(dir: &Path) -> Self {
        Self::load_with(dir, None)
    }

    // Reads the install record in a folder, building one from older records and the kept file list when there is none.
    pub(in crate::backend) fn load_with(dir: &Path, kept_index: Option<&str>) -> Self {
        let read = std::fs::read_to_string(dir.join(INSTALL_RECORD_FILE))
            .ok()
            .and_then(|text| serde_json::from_str::<Self>(&text).ok());
        match read {
            Some(record) if record.format == INSTALL_RECORD_FORMAT => record,
            _ => Self::migrated(dir, kept_index),
        }
    }

    // Builds an install record from the records an older Peebify left, merging the scan, kept index and split ones.
    fn migrated(dir: &Path, kept_index: Option<&str>) -> Self {
        if let Some(record) = read_sophon_record(dir).or_else(|| read_bd2_record(dir)) {
            return record;
        }
        let mut files = read_scan_record(dir);
        for entry in kept_index.map(|name| read_index_file(&dir.join(name))).unwrap_or_default() {
            files.entry(manifest_key(&entry.path)).or_insert_with(|| RecordEntry {
                path: entry.path.to_string(),
                size: entry.size,
                hash: entry.hash.expected(),
                mtime: None,
            });
        }
        let mut record = read_split_record(dir).unwrap_or_default();
        for file in std::mem::take(&mut record.files) {
            files.insert(manifest_key(&file.path), file);
        }
        record.files = files.into_values().collect();
        record
    }

    // Tells whether the record lists no files.
    pub(in crate::backend) fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    // Returns the files the record lists.
    pub(in crate::backend) fn files(&self) -> &[RecordEntry] {
        &self.files
    }

    // Returns the files a clean-up could not remove, kept for the next job to try again.
    pub(in crate::backend::downloads) fn leftovers(&self) -> &[RecordEntry] {
        &self.leftovers
    }

    // Tells whether an unfinished update is holding the record.
    pub(in crate::backend::downloads) fn held(&self) -> bool {
        self.pending.is_some()
    }

    // Reads the head of a current install record, leaving its file list unread, or nothing when there is none.
    fn head_at(dir: &Path) -> Option<RecordHead> {
        let text = std::fs::read_to_string(dir.join(INSTALL_RECORD_FILE)).ok()?;
        serde_json::from_str::<RecordHead>(&text).ok().filter(|head| head.format == INSTALL_RECORD_FORMAT)
    }

    // Returns the installed version the record names, reading only its head, or None when it has none.
    pub(in crate::backend) fn version_at(dir: &Path) -> Option<String> {
        let version = match Self::head_at(dir) {
            Some(head) => head.version,
            None => Self::older_version(dir).unwrap_or_default(),
        };
        Some(version).filter(|version| !version.is_empty())
    }

    // Returns how many files the record lists and its unknown-file counts, reading only the head of a current one.
    pub(in crate::backend) fn summary_at(dir: &Path) -> Summary {
        match Self::head_at(dir) {
            Some(head) => Summary { files: head.files.0, unknown: head.unknown },
            None => {
                let record = Self::migrated(dir, None);
                Summary { files: record.files.len(), unknown: record.unknown }
            }
        }
    }

    // Returns the version the older records name, the only ones of them that carry one.
    fn older_version(dir: &Path) -> Option<String> {
        let older = read_sophon_record(dir).or_else(|| read_bd2_record(dir)).or_else(|| read_split_record(dir));
        older.map(|record| record.version)
    }

    // Makes a record of the files now on disk at their expected size, stamped with their modified time.
    pub(in crate::backend) fn of(dir: &Path, version: &str, files: &[Entry]) -> Self {
        let packs = files
            .iter()
            .find_map(|file| match &file.source {
                Source::Member { packs, .. } => Some(packs.to_vec()),
                _ => None,
            })
            .unwrap_or_default();
        let files = files
            .iter()
            .filter_map(|file| {
                let (len, mtime) = on_disk_stamp(dir, &file.path)?;
                (len == file.size).then(|| RecordEntry {
                    path: file.path.to_string(),
                    size: file.size,
                    hash: file.hash.expected(),
                    mtime: Some(mtime),
                })
            })
            .collect();
        Self {
            format: INSTALL_RECORD_FORMAT.to_string(),
            version: version.trim().to_string(),
            packs,
            files,
            ..Self::default()
        }
    }

    // Saves the record and removes the older record files it replaces.
    pub(in crate::backend) fn save(&mut self, dir: &Path) -> Result<(), String> {
        self.format = INSTALL_RECORD_FORMAT.to_string();
        let text = serde_json::to_string(self).map_err(|e| e.to_string())?;
        crate::backend::system::fs_util::write_atomic(&dir.join(INSTALL_RECORD_FILE), text.as_bytes())?;
        forget_older_records(dir);
        Ok(())
    }

    // Returns the files whose size and checksum are the same as recorded.
    fn unchanged(&self, files: &[Entry]) -> HashSet<String> {
        let recorded: HashMap<String, &RecordEntry> = self.files.iter().map(|f| (manifest_key(&f.path), f)).collect();
        files
            .iter()
            .filter(|file| {
                let hash = file.hash.expected();
                let key = manifest_key(&file.path);
                !hash.is_empty()
                    && recorded.get(&key).is_some_and(|r| r.size == file.size && r.hash.eq_ignore_ascii_case(&hash))
            })
            .map(|file| manifest_key(&file.path))
            .collect()
    }

    // Returns the files that are unchanged in the record and still the right size on disk.
    pub(in crate::backend) fn vouches(&self, dir: &Path, files: &[Entry]) -> HashSet<String> {
        let unchanged = self.unchanged(files);
        files
            .iter()
            .map(|file| (manifest_key(&file.path), file))
            .filter(|(key, file)| {
                unchanged.contains(key) && on_disk_stamp(dir, &file.path).is_some_and(|(len, _)| len == file.size)
            })
            .map(|(key, _)| key)
            .collect()
    }

    // Marks the record as held by an update to this version, leaving an empty record alone.
    pub(in crate::backend::downloads) fn hold(dir: &Path, version: &str) {
        let mut record = Self::load(dir);
        if record.files.is_empty() {
            return;
        }
        record.pending = Some(version.to_string());
        if let Err(e) = record.save(dir) {
            log::warn!("Could not update {INSTALL_RECORD_FILE}: {e}");
        }
    }

    // Returns the recorded files as manifest entries.
    pub(in crate::backend) fn entries(&self) -> Vec<Entry> {
        self.files.iter().map(|f| Entry::new(f.path.as_str(), f.size, Hash::parse(&f.hash), "")).collect()
    }

    // Sorts the files into trusted and stale by the record, trusting none while an update holds it.
    pub(in crate::backend) fn triage(&self, dir: &Path, files: &[Entry]) -> Triage {
        let mut triage = Triage::default();
        if self.pending.is_some() || self.files.is_empty() {
            return triage;
        }
        let recorded: HashMap<String, &RecordEntry> = self.files.iter().map(|f| (manifest_key(&f.path), f)).collect();
        for file in files {
            let key = manifest_key(&file.path);
            let on_disk = on_disk_stamp(dir, &file.path);
            match verdict(recorded.get(&key).copied(), file.size, &file.hash.expected(), on_disk) {
                Verdict::Trusted => triage.trusted.insert(key),
                Verdict::Stale => triage.stale.insert(key),
                Verdict::Check => false,
            };
        }
        triage
    }
}

// Marks the record as held by an update to this version, off the async thread.
pub(in crate::backend::downloads) async fn hold_record(dir: &Path, version: &str) {
    let (dir, version) = (dir.to_path_buf(), version.to_string());
    if let Err(e) = host::spawn_blocking(move || Record::hold(&dir, &version)).await {
        log::warn!("Install record task panicked: {e}");
    }
}

// Reads the install record off the async thread, or an empty one if the read fails.
pub(in crate::backend) async fn recorded(dir: &Path) -> Record {
    let dir = dir.to_path_buf();
    host::spawn_blocking(move || Record::load(&dir)).await.unwrap_or_default()
}

// Removes the install record, or keeps only the leftovers when some could not be removed.
pub(in crate::backend::downloads) fn forget_record(dir: &Path, leftovers: Vec<RecordEntry>) {
    if leftovers.is_empty() {
        let _ = std::fs::remove_file(dir.join(INSTALL_RECORD_FILE));
        forget_older_records(dir);
        return;
    }
    if let Err(e) = (Record { leftovers, ..Record::default() }).save(dir) {
        log::warn!("Could not save {INSTALL_RECORD_FILE}: {e}");
    }
}

// Saves a clean-up's leftovers and unknown-file counts into the record, skipping when nothing changed.
pub(in crate::backend::downloads) async fn keep_tidied(dir: &Path, kept_index: Option<&'static str>, tidied: Tidied) {
    let dir = dir.to_path_buf();
    let kept = host::spawn_blocking(move || {
        let mut record = Record::load_with(&dir, kept_index);
        let unknown = (!record.files.is_empty()).then_some(tidied.unknown);
        if record.leftovers == tidied.leftovers && record.unknown == unknown {
            return Ok(());
        }
        (record.leftovers, record.unknown) = (tidied.leftovers, unknown);
        record.save(&dir)
    })
    .await
    .map_err(|e| format!("install record task panicked: {e}"))
    .and_then(|saved| saved);
    if let Err(e) = kept {
        log::warn!("Could not save {INSTALL_RECORD_FILE}: {e}");
    }
}

// Removes the older record files the install record replaces.
fn forget_older_records(dir: &Path) {
    clear_scan_record(dir);
    for older in [SOPHON_RECORD_FILE, SPLIT_RECORD_FILE, BD2_RECORD_FILE] {
        let _ = std::fs::remove_file(dir.join(older));
    }
}

// Saves the install record of a finished install, keeping earlier leftovers unless new ones come.
pub(in crate::backend::downloads) async fn record_install(dir: &Path, manifest: &Manifest, tidied: Option<Tidied>) {
    let (dir, version, groups, files) =
        (dir.to_path_buf(), manifest.version.clone(), manifest.groups.clone(), manifest.installed());
    let saved = host::spawn_blocking(move || {
        let (leftovers, unknown) = match tidied {
            Some(tidied) => (tidied.leftovers, Some(tidied.unknown)),
            None => {
                let before = Record::load(&dir);
                (before.leftovers, before.unknown)
            }
        };
        Record { groups, leftovers, unknown, ..Record::of(&dir, &version, &files) }.save(&dir)
    })
    .await
    .map_err(|e| format!("install record task panicked: {e}"))
    .and_then(|saved| saved);
    match saved {
        Ok(()) => log::info!("Install record saved for quick repair and the next update."),
        Err(e) => log::warn!("Could not save {INSTALL_RECORD_FILE}: {e}"),
    }
}

// ------------ Scan Record ------------
// What an older Peebify kept of the files it checked, which the install record's migration still reads.
const SCAN_RECORD_FILE: &str = "peebify-scan-record.json";
const SCAN_RECORD_FORMAT: &str = "peebify-scan-record-v1";

#[derive(Debug, serde::Deserialize)]
struct ScanRecord {
    format: String,
    files: Vec<RecordEntry>,
}

// Returns a file's modified time in nanoseconds since 1970, or None when it cannot be read.
pub(in crate::backend::downloads) fn modified_nanos(meta: &std::fs::Metadata) -> Option<u64> {
    let since = meta.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?;
    u64::try_from(since.as_nanos()).ok()
}

// Returns a file's size and modified time, or None when it is missing or not a file.
pub(in crate::backend::downloads) fn on_disk_stamp(install_path: &Path, dest: &str) -> Option<(u64, u64)> {
    let path = crate::backend::system::fs_util::safe_join(install_path, dest).ok()?;
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    Some((meta.len(), modified_nanos(&meta)?))
}

// Removes the old scan record from an install folder.
fn clear_scan_record(install_path: &Path) {
    match std::fs::remove_file(install_path.join(SCAN_RECORD_FILE)) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => log::warn!("Could not remove {SCAN_RECORD_FILE}: {e}"),
    }
}

// Reads the files the old scan record lists, or nothing when it is missing or another format.
fn read_scan_record(install_path: &Path) -> HashMap<String, RecordEntry> {
    let Ok(text) = std::fs::read_to_string(install_path.join(SCAN_RECORD_FILE)) else {
        return HashMap::new();
    };
    match serde_json::from_str::<ScanRecord>(&text) {
        Ok(record) if record.format == SCAN_RECORD_FORMAT => {
            record.files.into_iter().map(|entry| (entry.path.clone(), entry)).collect()
        }
        _ => HashMap::new(),
    }
}

// Reads the old Sophon record as an install record with its groups, or None when it is absent.
fn read_sophon_record(dir: &Path) -> Option<Record> {
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Applied {
        format: String,
        tag: String,
        categories: Vec<Category>,
    }
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Category {
        matching_field: String,
        files: Vec<RecordEntry>,
    }
    let applied: Applied = serde_json::from_str(&std::fs::read_to_string(dir.join(SOPHON_RECORD_FILE)).ok()?).ok()?;
    (applied.format == "sophon-v1").then(|| Record {
        version: applied.tag.trim().to_string(),
        groups: applied.categories.iter().map(|c| c.matching_field.clone()).collect(),
        files: applied.categories.into_iter().flat_map(|c| c.files).collect(),
        ..Record::default()
    })
}

// Reads the old split zip record with its archives and CRC32 checksums, or None when it is absent.
fn read_split_record(dir: &Path) -> Option<Record> {
    #[derive(serde::Deserialize)]
    struct Old {
        format: String,
        version: String,
        packs: Vec<Pack>,
        files: Vec<OldFile>,
    }
    #[derive(serde::Deserialize)]
    struct OldFile {
        path: String,
        size: u64,
        crc32: u32,
    }
    let old: Old = serde_json::from_str(&std::fs::read_to_string(dir.join(SPLIT_RECORD_FILE)).ok()?).ok()?;
    (old.format == "hypergryph-split-zip-v1").then(|| Record {
        version: old.version.trim().to_string(),
        packs: old.packs,
        files: (old.files.into_iter())
            .map(|f| RecordEntry { path: f.path, size: f.size, hash: Hash::Crc32(f.crc32).expected(), mtime: None })
            .collect(),
        ..Record::default()
    })
}

// Reads the old Brown Dust II file record with its CRC32 checksums, or None when it is absent.
fn read_bd2_record(dir: &Path) -> Option<Record> {
    #[derive(serde::Deserialize)]
    struct Old {
        version: String,
        files: Vec<OldFile>,
    }
    #[derive(serde::Deserialize)]
    struct OldFile {
        path: String,
        size: u64,
        crc: String,
    }
    let old: Old = serde_json::from_str(&std::fs::read_to_string(dir.join(BD2_RECORD_FILE)).ok()?).ok()?;
    Some(Record {
        version: old.version.trim().to_string(),
        files: (old.files.into_iter())
            .filter(|f| !f.path.is_empty())
            .map(|f| RecordEntry {
                hash: Hash::Crc32(u32::from_str_radix(&f.crc, 16).unwrap_or(0)).expected(),
                path: f.path,
                size: f.size,
                mtime: None,
            })
            .collect(),
        ..Record::default()
    })
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use crate::backend::downloads::manifest::{Manifest, Pack};
    use crate::backend::system::fs_util::TempDir;

    use super::{
        verdict, Verdict, BD2_RECORD_FILE, INSTALL_RECORD_FORMAT, SCAN_RECORD_FILE, SCAN_RECORD_FORMAT,
        SOPHON_RECORD_FILE, SPLIT_RECORD_FILE, *,
    };

    // ------------ File Validator and Install Records Tests ------------
    // File checks, the install marker, the install record with its migration and leftovers, scan records and part
    // sweeps.

    fn recorded(files: &[Entry]) -> Record {
        Record { files: files.iter().map(RecordEntry::of).collect(), ..Record::default() }
    }

    #[test]
    fn a_check_keeps_two_workers_busy_beside_a_game_and_all_of_them_once_it_closes() {
        let (busy, most) = (AtomicUsize::new(0), AtomicUsize::new(0));
        let scan = |_: &mut (), item: &usize| {
            most.fetch_max(busy.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(15));
            busy.fetch_sub(1, Ordering::SeqCst);
            Ok(Some(*item))
        };
        let items: Vec<usize> = (0..24).collect();
        assert_eq!(par_scan(&items, 6, "scan", || true, || (), scan).unwrap(), items);
        assert!(most.swap(0, Ordering::SeqCst) <= 2, "a game keeps the check to two workers");
        assert_eq!(par_scan(&items, 6, "scan", || false, || (), scan).unwrap(), items);
        assert!(most.swap(0, Ordering::SeqCst) > 2);

        let items: Vec<usize> = (0..200).collect();
        let closes = Instant::now() + Duration::from_millis(60);
        assert_eq!(par_scan(&items, 6, "scan", || Instant::now() < closes, || (), scan).unwrap(), items);
        assert!(most.load(Ordering::SeqCst) > 2, "the waiting workers join in when the game closes");

        let failed = par_scan(&items, 6, "scan", || true, || (), |(), _| Err::<Option<()>, _>("stopped".to_string()));
        assert_eq!(failed.unwrap_err(), "stopped");
    }

    const HELLO_MD5: &str = "5d41402abc4b2a76b9719d911017c592";

    fn check(path: &Path, size: u64, md5: &str) -> FileCheck {
        FileValidator::check(path, size, md5, None, |_| {}).unwrap()
    }

    #[test]
    #[ignore = "run with cargo xtask benchmark"]
    fn benchmark_local_index() {
        let dir = TempDir::new("index-benchmark");
        let path = dir.path().join(LOCAL_INDEX_FILE);
        let files: Vec<_> =
            (0..100_000).map(|i| Entry::new(format!("asset-{i}.bin"), 5, Hash::parse(HELLO_MD5), "")).collect();
        #[cfg(feature = "bench-alloc")]
        let sample = crate::allocations::Sample::start();
        let start = std::time::Instant::now();
        let listed: Vec<Value> = files.iter().map(Entry::to_json).collect();
        let reference = serde_json::to_vec_pretty(&json!({ "resource": listed })).unwrap();
        let baseline = start.elapsed();
        #[cfg(feature = "bench-alloc")]
        sample.finish("index reference");
        drop(listed);
        #[cfg(feature = "bench-alloc")]
        let sample = crate::allocations::Sample::start();
        let start = std::time::Instant::now();
        let bytes = serde_json::to_vec_pretty(&LocalIndex { resource: &files }).unwrap();
        let elapsed = start.elapsed();
        #[cfg(feature = "bench-alloc")]
        sample.finish("index save");
        assert!(bytes == reference);
        println!("100000 entries encoded in {elapsed:?}, reference {baseline:?}, {} bytes", bytes.len());
        std::fs::write(&path, bytes).unwrap();
        #[cfg(feature = "bench-alloc")]
        let sample = crate::allocations::Sample::start();
        let start = std::time::Instant::now();
        let loaded = read_index_file(&path);
        let elapsed = start.elapsed();
        #[cfg(feature = "bench-alloc")]
        sample.finish("index read");
        println!("100000 entries read in {elapsed:?}");
        assert!(loaded == files);
    }

    #[test]
    #[ignore = "run with cargo xtask benchmark"]
    fn benchmark_ordinary_validation() {
        let dir = TempDir::new("validation-benchmark");
        let count = if std::env::var_os("PEEBIFY_BENCH_DISTINCT").is_some() { 100_000 } else { 1000 };
        let files: Vec<_> = (0..count).map(|i| format!("asset-{i}.bin")).collect();
        for name in &files {
            std::fs::write(dir.path().join(name), b"hello").unwrap();
        }
        for rounds in [1, 100] {
            for _ in 0..3 {
                #[cfg(feature = "bench-alloc")]
                let sample = crate::allocations::Sample::start();
                let start = std::time::Instant::now();
                for name in files.iter().cycle().take(1000 * rounds) {
                    let path = crate::backend::system::fs_util::safe_join(dir.path(), name).unwrap();
                    let (check, actual) = FileValidator::hashed(&path, 5, "", None, |_| {}).unwrap();
                    assert_eq!(check, FileCheck::Valid);
                    assert!(std::hint::black_box(actual).is_none());
                }
                #[cfg(feature = "bench-alloc")]
                sample.finish("validation");
                println!("quick validation {} checks on {count} warm files: {:?}", 1000 * rounds, start.elapsed());
            }
        }
        for rounds in [1, 100] {
            #[cfg(feature = "bench-alloc")]
            let sample = crate::allocations::Sample::start();
            let start = std::time::Instant::now();
            let mut bytes = 0;
            for name in files.iter().cycle().take(1000 * rounds) {
                let path = crate::backend::system::fs_util::safe_join(dir.path(), name).unwrap();
                let (check, actual) = FileValidator::hashed(&path, 5, HELLO_MD5, None, |n| bytes += n).unwrap();
                assert_eq!(check, FileCheck::Valid);
                assert!(actual.is_some());
            }
            #[cfg(feature = "bench-alloc")]
            sample.finish("full validation");
            assert_eq!(bytes, 5000 * rounds as u64);
            println!("full validation {} checks, {bytes} bytes hashed: {:?}", 1000 * rounds, start.elapsed());
        }
    }

    #[test]
    fn each_failure_reports_its_own_reason() {
        let dir = TempDir::new("reasons");
        let file = dir.0.join("hello.bin");
        std::fs::write(&file, b"hello").unwrap();

        assert_eq!(check(&dir.0.join("absent.bin"), 5, HELLO_MD5), FileCheck::Missing);
        assert_eq!(check(&file, 6, HELLO_MD5), FileCheck::SizeMismatch);
        assert_eq!(check(&file, 5, "00000000000000000000000000000000"), FileCheck::HashMismatch);
        assert_eq!(check(&file, 5, &HELLO_MD5.to_uppercase()), FileCheck::Valid);
    }

    #[test]
    fn a_crc32_checksum_is_checked_like_any_other() {
        let dir = TempDir::new("crc32");
        let file = dir.write("hello.bin", b"hello");
        let crc = crc32fast::hash(b"hello");
        assert_eq!(check(&file, 5, &format!("crc32:{crc}")), FileCheck::Valid);
        assert_eq!(check(&file, 5, &format!("crc32:{}", crc ^ 1)), FileCheck::HashMismatch);
    }

    #[test]
    fn a_resource_without_a_checksum_is_checked_by_size() {
        let dir = TempDir::new("no-md5");
        let file = dir.0.join("client.7z");
        std::fs::write(&file, b"hello").unwrap();

        assert_eq!(check(&file, 5, ""), FileCheck::Valid);
        assert_eq!(check(&file, 6, ""), FileCheck::SizeMismatch);
        assert_eq!(check(&dir.0.join("absent.7z"), 5, ""), FileCheck::Missing);
    }

    #[test]
    fn a_cancelled_hash_is_an_error_not_a_verdict() {
        let dir = TempDir::new("cancel");
        let file = dir.0.join("hello.bin");
        std::fs::write(&file, b"hello").unwrap();
        let cancelled = AtomicBool::new(true);

        let result = FileValidator::check(&file, 5, HELLO_MD5, Some(&cancelled), |_| {});
        assert_eq!(result, Err("Validation cancelled".to_string()));
    }

    #[test]
    fn discarding_in_a_foreign_folder_removes_part_sidecars_and_keeps_game_files() {
        let dir = TempDir::new("discard-foreign");
        dir.write(INSTALL_MARKER_FILE, br#"{"ownedDir": false}"#);
        let game_file = dir.write("Game/data.pak", b"live");
        let part = dir.write("Game/new.pak.part", b"partial");
        let sidecar = dir.write("Game/new.pak.part.segments.json", b"{}");

        let (removed, _) = discard_partial_install_for(dir.path(), "wuwa");

        assert_eq!(removed, 3);
        assert!(game_file.exists());
        assert!(!part.exists());
        assert!(!sidecar.exists());
        assert!(!dir.path().join(INSTALL_MARKER_FILE).exists());
    }

    #[test]
    fn another_games_owned_marker_does_not_let_a_discard_remove_the_folder() {
        let dir = TempDir::new("discard-other-game");
        dir.write(INSTALL_MARKER_FILE, br#"{"gameId": "hsr", "ownedDir": true}"#);
        let user_file = dir.write("ReShade/preset.ini", b"mine");
        let part = dir.write("Game/new.pak.part", b"partial");
        dir.write("Game/new.pak.part.id.json", b"{}");

        discard_partial_install_for(dir.path(), "wuwa");

        assert!(user_file.exists());
        assert!(!part.exists());
    }

    #[test]
    fn the_games_own_marker_lets_a_discard_remove_the_folder() {
        let dir = TempDir::new("discard-own-game");
        dir.write(INSTALL_MARKER_FILE, br#"{"gameId": "wuwa", "ownedDir": true}"#);
        dir.write("Game/data.pak", b"partial");

        discard_partial_install_for(dir.path(), "wuwa");

        assert!(!dir.path().exists());
    }

    #[test]
    fn preparing_over_another_games_marker_takes_it_over_without_owning_the_folder() {
        let dir = TempDir::new("prepare-other-game");
        dir.write(INSTALL_MARKER_FILE, br#"{"gameId": "hsr", "ownedDir": true}"#);

        prepare_install_dir(dir.path(), "wuwa").unwrap();

        let marker = read_install_marker(dir.path()).unwrap();
        assert_eq!(marker["gameId"], "wuwa");
        assert_eq!(marker["ownedDir"], false);
    }

    const MD5_A: &str = "0cc175b9c0f1b6a831c399e269772661";
    const MD5_B: &str = "92eb5ffee6ae2fec3ad71c777531578f";

    #[test]
    fn only_an_untouched_file_at_its_recorded_checksum_skips_the_check() {
        let entry =
            RecordEntry { path: "client/a.pak".to_string(), size: 10, hash: MD5_A.to_string(), mtime: Some(77) };
        let at = |size, hash: &str, on_disk| verdict(Some(&entry), size, hash, on_disk);
        let upper = MD5_A.to_uppercase();
        assert_eq!(at(10, MD5_A, Some((10, 77))), Verdict::Trusted);
        assert_eq!(at(10, &upper, Some((10, 77))), Verdict::Trusted);
        assert_eq!(at(10, MD5_B, Some((10, 77))), Verdict::Stale);
        for (size, hash, on_disk) in [
            (10, "", Some((10, 77))),
            (11, MD5_A, Some((11, 77))),
            (10, MD5_A, Some((9, 77))),
            (10, MD5_A, Some((10, 78))),
            (10, MD5_B, Some((10, 78))),
            (10, MD5_A, None),
        ] {
            assert_eq!(at(size, hash, on_disk), Verdict::Check, "{size} {hash} {on_disk:?}");
        }
        assert_eq!(verdict(None, 10, MD5_A, Some((10, 77))), Verdict::Check);
        let unstamped = RecordEntry { mtime: None, ..entry.clone() };
        assert_eq!(verdict(Some(&unstamped), 10, MD5_A, Some((10, 77))), Verdict::Check);
    }

    #[test]
    fn the_planner_trusts_untouched_files_until_an_update_holds_the_record() {
        let dir = TempDir::new("install-record");
        dir.write("Client/a.pak", b"aaaaaaaaaa");
        dir.write("Client/b.pak", b"bbbbbbbbbb");
        let c = dir.write("Client/c.pak", b"cccccccccc");
        let entry = |path: &str, md5: &str| Entry::new(path, 10, Hash::parse(md5), "");
        let installed = [entry("Client/a.pak", MD5_A), entry("Client/b.pak", MD5_A), entry("Client/c.pak", MD5_A)];
        let mut record = Record::of(dir.path(), "1.0", &installed);
        record.save(dir.path()).unwrap();
        let later = std::fs::metadata(&c).unwrap().modified().unwrap() + Duration::from_secs(5);
        std::fs::OpenOptions::new().write(true).open(&c).unwrap().set_modified(later).unwrap();

        let next = [entry("client\\A.pak", MD5_A), entry("Client/b.pak", MD5_B), entry("Client/c.pak", MD5_A)];
        let triage = Record::load(dir.path()).triage(dir.path(), &next);
        assert_eq!(triage.trusted, HashSet::from([manifest_key("Client/a.pak")]));
        assert_eq!(triage.stale, HashSet::from([manifest_key("Client/b.pak")]));

        Record::hold(dir.path(), "1.1");
        let held = Record::load(dir.path());
        assert_eq!(held.pending.as_deref(), Some("1.1"));
        assert_eq!(held.files.len(), 3, "a held record still lists what to prune");
        assert!(held.triage(dir.path(), &next).trusted.is_empty());
    }

    #[test]
    fn a_chunked_install_trusts_files_recorded_at_their_checksum_and_size_even_mid_update() {
        let dir = TempDir::new("vouches");
        dir.write("Data/a.blk", &[0u8; 10]);
        dir.write("Data/b.blk", b"bbbb");
        let entry = |path: &str, size, md5: &str| Entry::new(path, size, Hash::parse(md5), "");
        let mut record = recorded(&[entry("Data/b.blk", 10, MD5_A)]);
        record.files.push(RecordEntry { path: "Data/a.blk".into(), size: 10, hash: MD5_A.to_uppercase(), mtime: None });
        record.pending = Some("2.0".to_string());

        let next = [entry("Data/a.blk", 10, MD5_A), entry("Data/b.blk", 10, MD5_A), entry("Data/c.blk", 10, MD5_A)];
        let both = HashSet::from([manifest_key("Data/a.blk"), manifest_key("Data/b.blk")]);
        assert_eq!(record.unchanged(&next), both, "a new file awaits the update");
        assert_eq!(
            record.vouches(dir.path(), &next),
            HashSet::from([manifest_key("Data/a.blk")]),
            "b is short on disk"
        );
        for other in [entry("Data/a.blk", 10, MD5_B), entry("Data/a.blk", 11, MD5_A), entry("Data/a.blk", 10, "")] {
            assert!(record.unchanged(&[other]).is_empty());
        }
    }

    #[test]
    fn a_sophon_install_is_read_from_its_record_with_its_tag_and_categories() {
        let dir = TempDir::new("sophon-migration");
        let applied = json!({
            "format": "sophon-v1",
            "tag": " 5.3.0 ",
            "audioLanguages": ["ja-jp"],
            "categories": [
                { "matchingField": "game", "manifestId": "m1", "files": [{ "path": "GenshinImpact.exe", "size": 10, "md5": MD5_A }] },
                { "matchingField": "ja-jp", "manifestId": "m2", "files": [{ "path": "Audio/ja.pck", "size": 4, "md5": MD5_B }] },
            ],
        });
        dir.write(SOPHON_RECORD_FILE, applied.to_string().as_bytes());

        let mut record = Record::load(dir.path());
        assert_eq!(
            (record.version.as_str(), record.groups.as_slice()),
            ("5.3.0", &["game".to_string(), "ja-jp".to_string()][..])
        );
        assert_eq!(record.unchanged(&[Entry::new("Audio/ja.pck", 4, Hash::parse(MD5_B), "")]).len(), 1);
        record.save(dir.path()).unwrap();
        assert!(!dir.path().join(SOPHON_RECORD_FILE).exists(), "the install record replaces the Sophon record");
        let saved = Record::load(dir.path());
        assert_eq!((saved.version, saved.groups, saved.files.len()), (record.version, record.groups, 2));

        dir.write(SOPHON_RECORD_FILE, br#"{"format":"other","tag":"2.0.0","categories":[]}"#);
        std::fs::remove_file(dir.path().join(INSTALL_RECORD_FILE)).unwrap();
        assert!(Record::load(dir.path()).version.is_empty(), "a record of another format is ignored");
    }

    #[tokio::test]
    #[ignore = "run with cargo xtask benchmark"]
    async fn benchmark_repair_scan() {
        use crate::backend::system::fs_util::md5_hex;
        let dir = TempDir::new("repair-benchmark");
        let core = JobCore::new(host::App::new(), JobKind::Repair, game_profiles::profile("wuwa"));
        let samples = [5, 4096, 16384, 65536].map(|size| {
            let bytes = vec![7u8; size];
            let hash = Hash::parse(&md5_hex(&bytes));
            (bytes, hash)
        });
        let files: Vec<_> = (0..10_000)
            .map(|i| {
                let (data, hash) = &samples[i % samples.len()];
                let name = format!("asset-{i}.bin");
                dir.write(&name, data);
                Entry::new(name, data.len() as u64, *hash, "")
            })
            .collect();
        for retain in [true, false, false, true] {
            let input = files.clone();
            #[cfg(feature = "bench-alloc")]
            let sample = crate::allocations::Sample::start();
            let start = std::time::Instant::now();
            let (bad, hashes) = if retain {
                check_hashing::<true>(&core, dir.path(), input, false, "test", false).await.unwrap()
            } else {
                check_hashing::<false>(&core, dir.path(), input, false, "test", false).await.unwrap()
            };
            let elapsed = start.elapsed();
            #[cfg(feature = "bench-alloc")]
            sample.finish(if retain { "patch hashes" } else { "repair scan" });
            println!("10000 distinct mixed-size files retain={retain} elapsed={elapsed:?}");
            assert!(bad.is_empty());
            assert_eq!(hashes.0.len(), if retain { files.len() } else { 0 });
        }
    }

    #[tokio::test]
    async fn repair_checks_every_file_without_retaining_patch_metadata() {
        let dir = TempDir::new("repair-retention");
        let core = JobCore::new(host::App::new(), JobKind::Repair, game_profiles::profile("wuwa"));
        let files: Vec<_> = ["valid", "bad", "missing"]
            .into_iter()
            .map(|path| Entry::new(path, 5, Hash::parse(HELLO_MD5), ""))
            .collect();
        dir.write("valid", b"hello");
        dir.write("bad", b"world");
        let (bad, hashes) =
            check_hashing::<false>(&core, dir.path(), files.clone(), false, "test", false).await.unwrap();
        assert!(hashes.0.is_empty());
        assert_eq!(bad, vec![(files[1].clone(), FileCheck::HashMismatch), (files[2].clone(), FileCheck::Missing)]);
        let (invalid, hashes) =
            check_hashing::<true>(&core, dir.path(), files.clone(), false, "test", false).await.unwrap();
        assert_eq!(bad, invalid);
        assert_eq!(hashes.0.len(), 2);
        core.gate.cancel();
        assert!(check_files(&core, dir.path(), files, false, "test", false).await.is_err());
    }

    #[test]
    fn local_index_preserves_old_keys_order_and_invalid_index_behavior() {
        let dir = TempDir::new("index-spellings");
        let path = dir.path().join(LOCAL_INDEX_FILE);
        let files = [
            Entry::new("a.bin", 5, Hash::parse(HELLO_MD5), ""),
            Entry::new("b.bin", 5, Hash::Crc32(17), "https://cdn.example/b.bin"),
            Entry::new("c.bin", u64::MAX, Hash::Crc64(128), ""),
            Entry::new("d.bin", 0, Hash::None, "https://cdn.example/d.bin"),
        ];
        let rows: Vec<_> = files.iter().map(Entry::to_json).collect();
        let expected = serde_json::to_vec_pretty(&json!({ "resource": rows })).unwrap();
        write_local_index(dir.path(), LOCAL_INDEX_FILE, &files);
        assert_eq!(std::fs::read(&path).unwrap(), expected);
        for data in [
            json!({ "resources": rows }),
            json!({ "resource": rows, "resources": [] }),
            json!({ "resource": rows, "unknown": true }),
        ] {
            std::fs::write(&path, data.to_string()).unwrap();
            assert_eq!(read_index_file(&path), files);
        }
        std::fs::write(&path, json!({ "resource": null, "resources": rows }).to_string()).unwrap();
        assert!(read_index_file(&path).is_empty());
        std::fs::write(&path, &expected[..expected.len() - 1]).unwrap();
        assert!(read_index_file(&path).is_empty());
    }

    #[test]
    fn an_older_install_is_read_from_its_scan_record_and_local_index() {
        let dir = TempDir::new("record-migration");
        dir.write("Client/a.pak", b"aaaaaaaaaa");
        let stamp = on_disk_stamp(dir.path(), "Client/a.pak").unwrap().1;
        let scanned = json!({ "format": SCAN_RECORD_FORMAT, "files": [{ "path": "client/a.pak", "size": 10, "hash": MD5_A, "mtime": stamp }] });
        dir.write(SCAN_RECORD_FILE, scanned.to_string().as_bytes());
        let listed = [
            Entry::new("Client/a.pak", 10, Hash::parse(MD5_A), "https://cdn.example/Client/a.pak"),
            Entry::new("Client/old.pak", 4, Hash::parse(MD5_B), ""),
        ];
        write_local_index(dir.path(), LOCAL_INDEX_FILE, &listed);
        write_local_index(dir.path(), LOCAL_INDEX_FILE, &[]);
        assert_eq!(
            read_index_file(&dir.path().join(LOCAL_INDEX_FILE)),
            listed,
            "an empty list is never written over it"
        );

        assert_eq!(Record::load(dir.path()).files.len(), 1, "with no kept index only the scan record is read");
        let record = Record::load_with(dir.path(), Some(LOCAL_INDEX_FILE));
        assert_eq!(record.files.len(), 2);
        let trusted = record.triage(dir.path(), &[Entry::new("Client/a.pak", 10, Hash::parse(MD5_A), "")]);
        assert_eq!(trusted.trusted.len(), 1, "the scan record's modified time carries over");
        let old = record.files.iter().find(|f| f.path == "Client/old.pak").unwrap();
        assert_eq!((old.size, old.mtime), (4, None));
        assert_eq!(record.entries().len(), 2);

        Record::of(dir.path(), "2.0", &[]).save(dir.path()).unwrap();
        assert!(!dir.path().join(SCAN_RECORD_FILE).exists(), "the install record replaces the scan record");
        assert!(Record::load(dir.path()).files.is_empty());
    }

    #[test]
    fn an_install_from_the_split_zip_record_keeps_its_files_checksums_and_archive() {
        let dir = TempDir::new("split-migration");
        let packs = json!([{ "url": "https://cdn.example/g.zip.001", "size": 9 }]);
        let old = json!({
            "format": "hypergryph-split-zip-v1", "version": " 1.0.2 ", "packs": packs,
            "files": [{ "path": "Data/a.bin", "size": 5, "crc32": 3 }],
        });
        dir.write(SPLIT_RECORD_FILE, old.to_string().as_bytes());
        write_local_index(dir.path(), LOCAL_INDEX_FILE, &[Entry::new("Bundles/b.bundle", 4, Hash::parse(MD5_A), "")]);

        let mut record = Record::load_with(dir.path(), Some(LOCAL_INDEX_FILE));
        assert_eq!((record.version.as_str(), record.packs.len(), record.files.len()), ("1.0.2", 1, 2));
        let listed = record.entries();
        assert_eq!(listed.iter().find(|f| &*f.path == "Data/a.bin").map(|f| f.hash), Some(Hash::Crc32(3)));
        record.save(dir.path()).unwrap();
        assert!(!dir.path().join(SPLIT_RECORD_FILE).exists(), "the install record replaces the split zip record");
        let saved = Record::load(dir.path());
        assert_eq!((saved.version, saved.packs, saved.files.len()), (record.version, record.packs, 2));

        forget_record(dir.path(), Vec::new());
        std::fs::remove_file(dir.path().join(LOCAL_INDEX_FILE)).unwrap();
        dir.write(SPLIT_RECORD_FILE, br#"{"format":"other","version":"9","packs":[],"files":[]}"#);
        assert!(Record::load(dir.path()).is_empty(), "a record of another format is ignored");
        forget_record(dir.path(), Vec::new());
        assert!(!dir.path().join(SPLIT_RECORD_FILE).exists() && !dir.path().join(INSTALL_RECORD_FILE).exists());
    }

    #[tokio::test]
    async fn leftovers_ride_along_with_the_record_until_a_job_clears_them() {
        let dir = TempDir::new("record-leftovers");
        dir.write("Client/a.pak", b"aaaaaaaaaa");
        let manifest = Manifest {
            version: "2.0".to_string(),
            entries: vec![Entry::new("Client/a.pak", 10, Hash::parse(MD5_A), "")],
            ..Manifest::default()
        };
        let waiting =
            vec![RecordEntry { path: "Client/old.pak".to_string(), size: 4, hash: MD5_B.to_string(), mtime: Some(7) }];

        let tidied = |leftovers: &[RecordEntry], files| Tidied {
            leftovers: leftovers.to_vec(),
            unknown: Unknown { files, bytes: files * 10 },
        };
        record_install(dir.path(), &manifest, Some(tidied(&waiting, 3))).await;
        let saved = std::fs::read_to_string(dir.path().join(INSTALL_RECORD_FILE)).unwrap();
        assert!(saved.contains("\"leftovers\"") && saved.contains("\"unknown\""), "{saved}");
        assert_eq!(Record::load(dir.path()).leftovers(), waiting);
        assert_eq!(Record::load(dir.path()).unknown, Some(Unknown { files: 3, bytes: 30 }));
        let summary = Record::summary_at(dir.path());
        assert_eq!((summary.files, summary.unknown), (1, Some(Unknown { files: 3, bytes: 30 })), "read from the head");
        assert!(
            !Record::load(dir.path()).files().iter().any(|f| f.path == "Client/old.pak"),
            "a leftover is not an installed file"
        );

        record_install(dir.path(), &manifest, None).await;
        assert_eq!(Record::load(dir.path()).leftovers(), waiting, "a job that cleaned nothing keeps the list");
        assert_eq!(Record::load(dir.path()).unknown.map(|unknown| unknown.files), Some(3));
        Record::hold(dir.path(), "2.1");
        assert_eq!(Record::load(dir.path()).leftovers(), waiting);

        keep_tidied(dir.path(), None, tidied(&[], 0)).await;
        let cleared = std::fs::read_to_string(dir.path().join(INSTALL_RECORD_FILE)).unwrap();
        assert!(!cleared.contains("leftovers") && Record::load(dir.path()).files().len() == 1, "{cleared}");
        assert_eq!(Record::load(dir.path()).unknown, Some(Unknown::default()));
        assert!(Record::load(dir.path()).held(), "saving the list leaves the rest of the record as it was");

        forget_record(dir.path(), waiting.clone());
        let ledger = Record::load(dir.path());
        assert!(ledger.is_empty() && ledger.version.is_empty());
        assert_eq!((ledger.leftovers(), Record::version_at(dir.path())), (&waiting[..], None));
        forget_record(dir.path(), Vec::new());
        assert!(!dir.path().join(INSTALL_RECORD_FILE).exists());

        keep_tidied(dir.path(), None, tidied(&[], 2)).await;
        assert!(!dir.path().join(INSTALL_RECORD_FILE).exists(), "nothing to remember writes no record");
        let old = json!({ "format": INSTALL_RECORD_FORMAT, "version": "1.0", "files": [{ "path": "a", "size": 1, "hash": MD5_A }] });
        dir.write(INSTALL_RECORD_FILE, old.to_string().as_bytes());
        assert!(Record::load(dir.path()).leftovers().is_empty(), "a record from before the list still loads");
        assert_eq!(Record::load(dir.path()).unknown, None, "and says nothing was counted yet");
        let stamped = RecordEntry::of(&Entry::new("Client/a.pak", 10, Hash::parse(MD5_A), ""));
        assert!(!stamped.untouched(dir.path()), "an entry without a modified time is never taken as untouched");
        let on_disk = Record::of(dir.path(), "2.0", &manifest.entries);
        assert!(on_disk.files()[0].untouched(dir.path()));
    }

    #[test]
    fn the_version_alone_reads_the_same_as_the_whole_record_in_every_format() {
        let same = |dir: &Path| {
            let version = Record::version_at(dir);
            assert_eq!(version.clone().unwrap_or_default(), Record::load(dir).version, "{}", dir.display());
            version
        };
        let current = TempDir::new("version-current");
        let files = (0..50_000u64)
            .map(|i| RecordEntry { path: format!("Data/{i}.bin"), size: i, hash: MD5_A.into(), mtime: Some(i) })
            .collect();
        Record { version: "3.1.0".into(), pending: Some("3.2.0".into()), files, ..Record::default() }
            .save(current.path())
            .unwrap();
        assert_eq!(same(current.path()).as_deref(), Some("3.1.0"));
        assert_eq!(Record::load(current.path()).files.len(), 50_000);
        assert_eq!(Record::summary_at(current.path()).files, 50_000);

        let sophon = TempDir::new("version-sophon");
        let applied = json!({ "format": "sophon-v1", "tag": " 5.3.0 ", "categories": [{ "matchingField": "game", "files": [] }] });
        sophon.write(SOPHON_RECORD_FILE, applied.to_string().as_bytes());
        assert_eq!(same(sophon.path()).as_deref(), Some("5.3.0"));
        sophon.write(INSTALL_RECORD_FILE, br#"{"format":"other","version":"9.9","files":[]}"#);
        assert_eq!(
            same(sophon.path()).as_deref(),
            Some("5.3.0"),
            "an install record of another format is migrated past"
        );

        let split = TempDir::new("version-split");
        let old = json!({ "format": "hypergryph-split-zip-v1", "version": " 1.0.2 ", "packs": [], "files": [{ "path": "a", "size": 1, "crc32": 3 }] });
        split.write(SPLIT_RECORD_FILE, old.to_string().as_bytes());
        assert_eq!(same(split.path()).as_deref(), Some("1.0.2"));
        split.write(INSTALL_RECORD_FILE, br#"{"format":"peebify-install-v1","version":"9.9"}"#);
        assert_eq!(same(split.path()).as_deref(), Some("1.0.2"), "a record without its file list is migrated past");

        let bd2 = TempDir::new("version-bd2");
        bd2.write(BD2_RECORD_FILE, br#"{"version":" 00412 ","files":[{"path":"a","size":1,"crc":"ff"}]}"#);
        assert_eq!(same(bd2.path()).as_deref(), Some("00412"));

        let scanned = TempDir::new("version-scan");
        let record = json!({ "format": SCAN_RECORD_FORMAT, "files": [{ "path": "a", "size": 1, "hash": MD5_A }] });
        scanned.write(SCAN_RECORD_FILE, record.to_string().as_bytes());
        write_local_index(scanned.path(), LOCAL_INDEX_FILE, &[Entry::new("b", 4, Hash::parse(MD5_B), "")]);
        assert_eq!(same(scanned.path()), None, "the scan record and local index name no version");
        assert_eq!(same(TempDir::new("version-none").path()), None);
    }

    #[tokio::test]
    async fn a_manifest_that_only_lists_members_is_recorded_with_their_archive_and_adopted_installs_read_back() {
        let dir = TempDir::new("record-listed");
        let packs: Arc<[Pack]> = vec![Pack { url: "https://cdn.example/g.zip.001".into(), size: 9 }].into();
        let member = |path: &str, data: &[u8]| {
            dir.write(path, data);
            Entry::new(path, data.len() as u64, Hash::Crc32(crc32fast::hash(data)), "").member_of(&packs)
        };
        let manifest = Manifest {
            version: "2.0.0".to_string(),
            listed: vec![member("Data/a.bin", b"alpha"), member("Data/b.bin", b"bravo!")],
            containers: vec![super::super::manifest::Container::default()],
            ..Manifest::default()
        };
        assert_eq!(
            (manifest.files().count(), manifest.installed().len()),
            (0, 2),
            "listed files are recorded, not fetched"
        );

        record_install(dir.path(), &manifest, None).await;

        let record = super::recorded(dir.path()).await;
        assert_eq!((record.version.as_str(), record.packs.clone()), ("2.0.0", packs.to_vec()));
        let read: Vec<(String, Hash)> = record.entries().iter().map(|f| (f.path.to_string(), f.hash)).collect();
        assert!(read.contains(&("Data/b.bin".to_string(), Hash::Crc32(crc32fast::hash(b"bravo!")))), "{read:?}");
        assert_eq!(record.triage(dir.path(), &manifest.installed()).trusted.len(), 2);
    }

    #[test]
    fn the_size_sweep_flags_short_and_missing_files_and_parts_are_cleared() {
        let dir = TempDir::new("size-sweep");
        dir.write("Client/ok.pak", b"aaaa");
        dir.write("Client/short.pak", b"aa");
        let part = dir.write("Client/ok.pak.part", b"a");
        let short = undersized_files(
            dir.path(),
            vec![
                ("Client/ok.pak".to_string(), 4),
                ("Client/short.pak".to_string(), 4),
                ("Client/missing.pak".to_string(), 4),
            ],
        );
        assert_eq!(short, HashSet::from(["Client/short.pak".to_string(), "Client/missing.pak".to_string()]));
        remove_part_files(dir.path(), &["Client/ok.pak".to_string()]);
        assert!(!part.exists());
        assert!(dir.path().join("Client/ok.pak").exists());
    }

    #[test]
    fn finishing_a_file_clears_its_part_and_every_record_beside_it() {
        let dir = TempDir::new("part-records");
        let names = [
            "Client/a.pak.part",
            "Client/a.pak.part.segments.json",
            "Client/a.pak.part.segments.json.tmp",
            "Client/a.pak.part.id.json",
            "Client/a.pak.part.id.json.tmp",
        ];
        let written: Vec<PathBuf> = names.iter().map(|n| dir.write(n, b"x")).collect();
        let game_file = dir.write("Client/a.pak", b"data");

        remove_part_files(dir.path(), &["Client/a.pak".to_string()]);

        for path in &written {
            assert!(!path.exists(), "{} was left behind", path.display());
        }
        assert!(game_file.exists());
    }

    #[test]
    fn the_sweep_removes_old_repair_and_unpack_temps_only() {
        let dir = TempDir::new("temp-sweep");
        let repair = dir.write("Client/a.pak.peebify_tmp", b"x");
        let nte = dir.write("Client/b.pak.peebify-tmp", b"x");
        let reconcile = dir.write("Game/c.bin.512.peebify-part", b"x");
        let game_file = dir.write("Client/a.pak", b"x");

        assert_eq!(sweep_orphaned_parts(dir.path(), "wuwa", Duration::from_secs(3600)).0, 0);
        assert_eq!(sweep_orphaned_parts(dir.path(), "wuwa", Duration::ZERO).0, 3);

        assert!(!repair.exists() && !nte.exists() && !reconcile.exists());
        assert!(game_file.exists());
    }

    #[test]
    fn the_sweep_takes_a_bare_part_only_with_proof_and_never_from_saves_or_mods() {
        let dir = TempDir::new("part-proof");
        let known = dir.write("Client/a.pak.part", b"x");
        let sidecar = dir.write("Client/b.pak.part", b"x");
        let identity = dir.write("Client/b.pak.part.id.json", b"{}");
        let named = dir.write("Client/c.bin.512.peebify-part", b"x");
        let mine = dir.write("Notes/chapter.part", b"mine");
        let saved = dir.write("Saved/Config/d.pak.peebify-part", b"x");
        let modded = dir.write("Mods/e.pak.part", b"x");
        let modded_id = dir.write("Mods/e.pak.part.id.json", b"{}");
        let mut record = recorded(&[Entry::new("Client/a.pak", 1, Hash::None, "")]);
        record.save(dir.path()).unwrap();

        sweep_orphaned_parts(dir.path(), "wuwa", Duration::ZERO);

        assert!(!known.exists() && !sidecar.exists() && !identity.exists() && !named.exists());
        assert!(mine.exists(), "a file of the user's that ends in .part was removed");
        assert!(saved.exists() && modded.exists() && modded_id.exists(), "a saves or mods folder was swept");

        dir.write(INSTALL_MARKER_FILE, br#"{"ownedDir": false}"#);
        discard_partial_install_for(dir.path(), "wuwa");
        assert!(mine.exists() && saved.exists() && modded.exists());
    }
}
