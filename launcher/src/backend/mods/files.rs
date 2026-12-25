// ------------ Importing And Toggling Mods ------------
// Imports mod archives into the mods folder, and toggles, replaces and deletes installed mods, with the
// snapshot helpers other modules use.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::backend::library::game_profiles::{self, GameProfile, ModKind};
use crate::backend::mods::{
    claim_folder, disabled_name, display_name_of, forget_metadata, is_disabled_folder, is_valid_mod_folder,
    load_library, mod_id_of, mods_root, notify_mods_changed, pin_library_root, publish_progress, read_library,
    record_metadata, rename_metadata_locked, sanitize_folder_name, scan_mods, toolchain_root, update_library,
    variant_for, write_library, xxmi, ModView, Toggled, KEPT_PREFIX, LIBRARY_LOCK, MAX_UNPACKED_BYTES, REPLACED_PREFIX,
    SPENT_PREFIX, UNPACK_HEADROOM,
};
use crate::backend::system::fs_util;
use crate::backend::system::fs_util::dialog::Pick;
use crate::backend::system::host::{self, App};

// ------------ Importing Mod Archives ------------
// Checks there is room, unpacks an archive and moves its mods into the mods folder: the parts of one mod together, as
// when unpacked by hand, and versions of one mod apart. Installs for a game are queued so two imports never collide.

// Returns the name of a loader config file found in a folder, which means it is not a mod.
fn rogue_config_in(dir: &Path) -> Option<String> {
    let entries = std::fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() || !path.extension().is_some_and(|x| x.eq_ignore_ascii_case("ini")) {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        if super::game_settings::ROGUE_NAMES.iter().any(|rogue| name.eq_ignore_ascii_case(rogue)) {
            return Some(name);
        }
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        if super::game_settings::is_rogue_config(&text) {
            return Some(name);
        }
    }
    None
}

// Returns the file extension that marks a mod's folder: an ini for XXMI, a pak for a pak game.
fn root_mark(kind: ModKind) -> &'static str {
    match kind {
        ModKind::Xxmi => "ini",
        ModKind::Pak => "pak",
    }
}

// Collects the folders holding the kind's marking file, stopping at the first one down each branch.
fn find_mod_roots(dir: &Path, depth: usize, kind: ModKind, found: &mut Vec<PathBuf>) {
    if depth > 6 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let entries: Vec<_> = entries.flatten().filter(|e| !is_mac_metadata(&e.file_name().to_string_lossy())).collect();

    let has_mark = entries.iter().any(|e| {
        e.path().is_file() && e.path().extension().map(|x| x.eq_ignore_ascii_case(root_mark(kind))).unwrap_or(false)
    });
    if has_mark {
        found.push(dir.to_path_buf());
        return;
    }
    for entry in entries.iter().filter(|e| e.path().is_dir()) {
        find_mod_roots(&entry.path(), depth + 1, kind, found);
    }
}

// What the switched-on ini files of one mod folder replace in the game, name and point at.
#[derive(Default)]
struct Part {
    replaced: BTreeSet<(String, String)>,
    sections: BTreeSet<String>,
    namespaces: BTreeSet<String>,
    reaches_out: bool,
    text: String,
}

impl Part {
    // Tells whether this part uses something only the other part defines.
    fn uses(&self, other: &Part) -> bool {
        other.namespaces.difference(&self.namespaces).any(|name| self.text.contains(&format!("\\{name}\\")))
    }

    // Tells whether both parts replace the same things in the game, so only one of them can be on.
    fn is_version_of(&self, other: &Part) -> bool {
        same_mostly(&self.replaced, &other.replaced)
            && (self.namespaces.is_disjoint(&other.namespaces) || same_mostly(&self.sections, &other.sections))
    }
}

// Tells whether two sets share at least four in five of the larger one's items.
fn same_mostly<T: Ord>(one: &BTreeSet<T>, other: &BTreeSet<T>) -> bool {
    let shared = one.intersection(other).count();
    shared > 0 && shared * 5 >= one.len().max(other.len()) * 4
}

// Tells whether an ini value is a path that leaves the mod's folder from an ini this many folders deep in it.
fn climbs_out(value: &str, depth: usize) -> bool {
    let mut depth = depth;
    for step in value.trim().trim_matches('"').split(['\\', '/']) {
        match step.trim() {
            ".." if depth == 0 => return true,
            ".." => depth -= 1,
            "" | "." => {}
            _ => depth += 1,
        }
    }
    false
}

// Reads the switched-on ini files of one mod folder.
fn read_part(root: &Path) -> Part {
    let mut part = Part::default();
    let mut files = Vec::new();
    super::game_settings::ini_files(root, super::MOD_SCAN_DEPTH, &mut files);
    for path in files {
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        let text = String::from_utf8_lossy(&bytes).to_lowercase();
        let depth = path.strip_prefix(root).map_or(0, |inner| inner.components().count().saturating_sub(1));
        part.namespaces.extend(super::game_settings::namespace_of(&text));
        let mut replaced: BTreeMap<&str, (&str, &str)> = BTreeMap::new();
        let mut section = "";
        for line in text.lines().map(|line| line.trim().trim_start_matches('\u{feff}').trim()) {
            if let Some(rest) = line.strip_prefix('[') {
                section = rest.split(']').next().unwrap_or_default().trim();
                continue;
            }
            let Some((key, value)) = line.split_once('=').filter(|_| !line.starts_with(';')) else {
                continue;
            };
            part.reaches_out |= climbs_out(value, depth);
            if section.starts_with("textureoverride") {
                match key.trim() {
                    "hash" => replaced.entry(section).or_default().0 = value.trim().trim_start_matches("0x"),
                    "match_first_index" => replaced.entry(section).or_default().1 = value.trim(),
                    _ => {}
                }
            }
        }
        for (section, (hash, first_index)) in replaced.into_iter().filter(|(_, (hash, _))| !hash.is_empty()) {
            part.sections.insert(section.to_string());
            part.replaced.insert((hash.to_string(), first_index.to_string()));
        }
        part.text.push_str(&text);
    }
    part
}

// Returns the folder an archive's contents start in, past folders that hold nothing but one other folder.
fn top_folder(staging: &Path) -> PathBuf {
    let mut top = staging.to_path_buf();
    loop {
        let entries: Vec<_> = std::fs::read_dir(&top).map(|found| found.flatten().collect()).unwrap_or_default();
        match entries.as_slice() {
            [only] if only.path().is_dir() => top = only.path(),
            _ => return top,
        }
    }
}

// Returns the folders that hold one mod each: the ones in a whole Mods folder, or else the unpacked folder itself.
fn mod_holders(staging: &Path, kind: ModKind) -> Vec<PathBuf> {
    let entries = |dir: &Path| -> Vec<PathBuf> {
        std::fs::read_dir(dir).map(|found| found.flatten().map(|entry| entry.path()).collect()).unwrap_or_default()
    };
    let whole = vec![staging.to_path_buf()];
    let found = entries(staging);
    let [library] = found.as_slice() else {
        return whole;
    };
    let is_library = library.file_name().is_some_and(|name| name.eq_ignore_ascii_case("Mods")) && library.is_dir();
    if kind == ModKind::Pak || !is_library {
        return whole;
    }
    let inside = entries(library);
    if inside.iter().any(|path| path.extension().is_some_and(|kind| kind.eq_ignore_ascii_case("ini"))) {
        return whole;
    }
    inside.into_iter().filter(|path| path.is_dir()).collect()
}

// Picks the folders to install and which start on: one folder for parts that belong together, one each for versions.
fn folders_to_place(
    holder: &Path,
    roots: Vec<PathBuf>,
    kind: ModKind,
    in_parts: Option<bool>,
) -> Result<Vec<(PathBuf, bool)>, String> {
    let shipped_off = |root: &PathBuf| {
        let inner = root.strip_prefix(holder).unwrap_or(root);
        inner.components().any(|step| is_disabled_folder(&step.as_os_str().to_string_lossy()))
    };
    let off: Vec<bool> = roots.iter().map(shipped_off).collect();
    if kind == ModKind::Pak || in_parts == Some(true) || (roots.len() > 1 && off.iter().all(|off| *off)) {
        return Ok(roots.into_iter().enumerate().map(|(index, root)| (root, index == 0)).collect());
    }
    let parts: Vec<Part> = roots.iter().map(|root| read_part(root)).collect();
    let tied = parts.iter().any(|part| part.reaches_out || parts.iter().any(|other| part.uses(other)));
    let mut on: Vec<bool> = Vec::new();
    for (part, off) in parts.iter().zip(&off) {
        let repeated = parts.iter().zip(&on).any(|(earlier, on)| *on && part.is_version_of(earlier));
        on.push(!off && !repeated);
    }
    if roots.len() == 1 && !tied {
        return Ok(roots.into_iter().map(|root| (root, true)).collect());
    }
    let repeats: Vec<&PathBuf> =
        roots.iter().zip(on.iter().zip(&off)).filter(|(_, (on, off))| !**on && !**off).map(|(root, _)| root).collect();
    if !tied && !repeats.is_empty() {
        if in_parts.is_none() {
            return Ok(roots.into_iter().zip(on).collect());
        }
        for root in repeats {
            let name = root.file_name().unwrap_or_default().to_string_lossy();
            rename_with_retry(root, &root.with_file_name(disabled_name(&name)))
                .map_err(|e| format!("Could not switch off {name}: {e}"))?;
        }
    }
    Ok(vec![(top_folder(holder), true)])
}

// Tells whether a name is macOS archive metadata that mods never need.
fn is_mac_metadata(name: &str) -> bool {
    name.eq_ignore_ascii_case("__MACOSX") || name.starts_with("._")
}

// Deletes macOS metadata files and folders under an unpacked archive, without following links.
fn remove_mac_metadata(dir: &Path, depth: usize) {
    if depth > 8 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        let path = entry.path();
        if is_mac_metadata(&entry.file_name().to_string_lossy()) {
            let removed = if kind.is_dir() { std::fs::remove_dir_all(&path) } else { std::fs::remove_file(&path) };
            if let Err(e) = removed {
                log::warn!("mods: could not remove macOS metadata {} ({e})", path.display());
            }
        } else if kind.is_dir() && !kind.is_symlink() {
            remove_mac_metadata(&path, depth + 1);
        }
    }
}

// Moves an unpacked mod into its folder, putting everything back when a move fails.
fn place_mod(source: &Path, destination: &Path) -> Result<(), String> {
    let mut moved = Vec::new();
    if let Err(e) = move_contents(source, destination, &mut moved) {
        for name in moved.iter().rev() {
            let _ = std::fs::rename(destination.join(name), source.join(name));
        }
        let _ = std::fs::remove_dir_all(destination);
        return Err(e);
    }
    let _ = std::fs::remove_dir_all(source);
    Ok(())
}

// Moves or copies each entry into the destination, noting which ones were moved.
fn move_contents(source: &Path, destination: &Path, moved: &mut Vec<std::ffi::OsString>) -> Result<(), String> {
    let entries = std::fs::read_dir(source).map_err(|e| format!("Could not read {source:?}: {e}"))?;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let target = destination.join(&name);
        if std::fs::rename(entry.path(), &target).is_ok() {
            moved.push(name);
        } else if entry.path().is_dir() {
            copy_dir(&entry.path(), &target)?;
        } else {
            std::fs::copy(entry.path(), &target).map_err(|e| format!("Could not copy {name:?}: {e}"))?;
        }
    }
    Ok(())
}

// Copies a folder and everything in it to a new folder.
fn copy_dir(source: &Path, destination: &Path) -> Result<(), String> {
    std::fs::create_dir(destination).map_err(|e| format!("Could not create {destination:?}: {e}"))?;
    let entries = std::fs::read_dir(source).map_err(|e| format!("Could not read {source:?}: {e}"))?;
    for entry in entries.flatten() {
        let target = destination.join(entry.file_name());
        if entry.path().is_dir() {
            copy_dir(&entry.path(), &target)?;
        } else {
            std::fs::copy(entry.path(), &target).map_err(|e| format!("Could not copy {:?}: {e}", entry.file_name()))?;
        }
    }
    Ok(())
}

// Deletes staging entries older than the given age, logging what it removes.
pub(in crate::backend) fn prune_stale_staging(dir: &Path, max_age: std::time::Duration) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let stale = entry
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|m| m.elapsed().ok())
            .is_some_and(|age| age >= max_age);
        if !stale {
            continue;
        }
        let path = entry.path();
        let removed = if path.is_dir() { std::fs::remove_dir_all(&path) } else { std::fs::remove_file(&path) };
        match removed {
            Ok(()) => log::info!("Removed abandoned staging entry {}", path.display()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => log::warn!("Could not remove staging entry {}: {e}", path.display()),
        }
    }
}

const REPLACED_MAX_AGE: std::time::Duration = std::time::Duration::from_secs(60 * 60);

const KEPT_FOR_MS: i64 = 7 * 24 * 60 * 60 * 1000;

const MAX_UNPACKED_ENTRIES: u64 = 200_000;

// Restores or removes every leftover replaced mod copy for all mod loaders, whatever its age.
pub(in crate::backend) fn sweep_replaced_copies(root: &Path) {
    let variants: std::collections::BTreeSet<&str> = game_profiles::GAME_IDS
        .iter()
        .filter_map(|id| game_profiles::mod_variant(game_profiles::profile(id)))
        .collect();
    for variant in variants {
        sweep_replaced_in(&xxmi::mods_dir(root, variant), std::time::Duration::ZERO);
    }
}

// Returns the hidden name a mod folder gets while an update replaces it.
pub(super) fn replaced_copy_name(folder: &str, stamp_ms: i64) -> String {
    format!("{REPLACED_PREFIX}{stamp_ms}-{folder}")
}

// Returns the hidden name the replaced copy keeps for a week after an update, for a roll back.
fn kept_copy_name(folder: &str, stamp_ms: i64) -> String {
    format!("{KEPT_PREFIX}{stamp_ms}-{folder}")
}

// Reads when a copy kept after an update was made, or nothing for any other name.
fn kept_stamp(name: &str) -> Option<i64> {
    name.strip_prefix(KEPT_PREFIX)?.split_once('-')?.0.parse().ok()
}

// Puts back replaced copies whose original is gone, removes old or spent ones, and copies kept past a week.
fn sweep_replaced_in(mods_dir: &Path, max_age: std::time::Duration) {
    let Some(holder) = mods_dir.parent() else {
        return;
    };
    let Ok(entries) = std::fs::read_dir(holder) else {
        return;
    };
    let now_ms = crate::backend::now_ms();
    let max_age_ms = i64::try_from(max_age.as_millis()).unwrap_or(i64::MAX);
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with(SPENT_PREFIX) {
            let path = entry.path();
            match remove_dir_with_retry(&path) {
                Ok(()) => log::info!("mods: removed {}", path.display()),
                Err(e) => log::warn!("mods: could not remove {} ({e})", path.display()),
            }
            continue;
        }
        if let Some(stamp) = kept_stamp(&name).filter(|stamp| now_ms.saturating_sub(*stamp) >= KEPT_FOR_MS) {
            let path = entry.path();
            match remove_dir_with_retry(&path) {
                Ok(()) => log::info!("mods: removed the copy an update kept since {stamp}: {}", path.display()),
                Err(e) => log::warn!("mods: could not remove {} ({e})", path.display()),
            }
            continue;
        }
        let Some((stamp, folder)) = name.strip_prefix(REPLACED_PREFIX).and_then(|rest| rest.split_once('-')) else {
            continue;
        };
        let Ok(stamp) = stamp.parse::<i64>() else {
            continue;
        };
        if now_ms.saturating_sub(stamp) < max_age_ms {
            continue;
        }
        let path = entry.path();
        let original = mods_dir.join(folder);
        if is_valid_mod_folder(folder) && mods_dir.is_dir() && !original.exists() {
            match rename_with_retry(&path, &original) {
                Ok(()) => log::info!("mods: put \"{folder}\" back after an update that did not finish"),
                Err(e) => log::warn!("mods: could not put \"{folder}\" back from {} ({e})", path.display()),
            }
            continue;
        }
        match remove_dir_with_retry(&path) {
            Ok(()) => log::info!("mods: removed the replaced copy of \"{folder}\""),
            Err(e) => log::warn!("mods: could not remove {} ({e})", path.display()),
        }
    }
}

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
struct Unpacked {
    bytes: u64,
    entries: u64,
    listing: bool,
    encrypted: bool,
}

impl Unpacked {
    // Adds one line of a 7-Zip technical listing to the file count, unpacked size and password mark.
    fn read_line(&mut self, line: &str) {
        let line = line.trim_end();
        if line.starts_with("----------") {
            self.listing = true;
            return;
        }
        if !self.listing {
            return;
        }
        if line.starts_with("Path = ") {
            self.entries += 1;
        } else if let Some(size) = line.strip_prefix("Size = ") {
            self.bytes = self.bytes.saturating_add(size.trim().parse().unwrap_or(0));
        } else if line == "Encrypted = +" {
            self.encrypted = true;
        }
    }

    // Adds another listing's totals, for an archive unpacked inside this one.
    fn add(&mut self, other: &Unpacked) {
        self.bytes = self.bytes.saturating_add(other.bytes);
        self.entries = self.entries.saturating_add(other.entries);
        self.encrypted |= other.encrypted;
    }
}

// Turns a 7-Zip failure into a plain sentence when it means a password or a damaged archive.
fn plain_archive_error(name: &str, raw: &str) -> String {
    let lower = raw.to_ascii_lowercase();
    if lower.contains("password") || lower.contains("encrypted") {
        return locked_archive(name);
    }
    let damaged = [
        "data error",
        "crc failed",
        "headers error",
        "unexpected end of",
        "can not open the file as archive",
        "cannot open the file as archive",
        "is not archive",
    ];
    if damaged.iter().any(|needle| lower.contains(needle)) {
        return format!("{name} is damaged or isn't an archive Peebify can open. Download it again.");
    }
    format!("Could not read {name}: {raw}")
}

// Returns the sentence for an archive locked with a password.
fn locked_archive(name: &str) -> String {
    format!("{name} is locked with a password, so Peebify can't open it. Unpack it yourself and import the folder.")
}

// Lists an archive with 7-Zip to total its unpacked size, stopping early once it is too big.
async fn archive_unpacked_size(seven_zip: &Path, archive: &Path) -> Result<Unpacked, String> {
    use tokio::io::{AsyncBufReadExt, AsyncReadExt};

    let mut cmd = tokio::process::Command::new(seven_zip);
    cmd.arg("l")
        .arg("-slt")
        .arg(archive)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    cmd.creation_flags(crate::backend::system::process::CREATE_NO_WINDOW);

    let mut child = cmd.spawn().map_err(|e| format!("7z spawn failed: {e}"))?;
    let stdout = child.stdout.take().ok_or("failed to capture 7z stdout")?;
    let mut stderr_pipe = child.stderr.take().ok_or("failed to capture 7z stderr")?;
    let stderr_task = host::spawn(async move {
        let mut buf = String::new();
        let _ = stderr_pipe.read_to_string(&mut buf).await;
        buf
    });

    let mut tally = Unpacked::default();
    let mut lines = tokio::io::BufReader::new(stdout).lines();
    while let Some(line) = lines.next_line().await.map_err(|e| format!("7z stdout read failed: {e}"))? {
        tally.read_line(&line);
        if tally.bytes > MAX_UNPACKED_BYTES || tally.entries > MAX_UNPACKED_ENTRIES {
            let _ = child.kill().await;
            return Ok(tally);
        }
    }

    let status = child.wait().await.map_err(|e| format!("7z wait failed: {e}"))?;
    let stderr_text = stderr_task.await.unwrap_or_default();
    if !status.success() {
        return Err(format!(
            "7z could not list it (code {}): {}",
            status.code().unwrap_or(-1),
            if stderr_text.trim().is_empty() { "unknown error" } else { stderr_text.trim() }
        ));
    }
    Ok(tally)
}

// Refuses archives that unpack too large or to too many files, then checks free disk space.
fn check_unpack_budget(name: &str, unpacked: Unpacked, dirs: &[&Path]) -> Result<(), String> {
    if unpacked.bytes > MAX_UNPACKED_BYTES || unpacked.entries > MAX_UNPACKED_ENTRIES {
        log::warn!("mods: refused {name}, which lists {} bytes in {} entries", unpacked.bytes, unpacked.entries);
        return Err(format!(
            "{name} would unpack to more than {} GB or {MAX_UNPACKED_ENTRIES} files, far more than any mod needs, so Peebify did not extract it.",
            MAX_UNPACKED_BYTES >> 30
        ));
    }
    for dir in dirs {
        crate::backend::downloads::engine::ensure_disk_space(dir, unpacked.bytes, 1.0, UNPACK_HEADROOM)?;
    }
    Ok(())
}

#[derive(Clone, Copy, Default)]
pub struct ArchiveOptions<'a> {
    pub label: Option<&'a str>,
    pub progress: Option<(&'a str, f64, f64)>,
    pub disabled: bool,
    pub in_parts: Option<bool>,
}

type InstallLocks = BTreeMap<String, std::sync::Arc<tokio::sync::Mutex<()>>>;

static INSTALL_LOCKS: parking_lot::Mutex<InstallLocks> = parking_lot::Mutex::new(BTreeMap::new());

// Waits for and holds a game's install lock so mods are placed one at a time.
pub(super) async fn lock_installs(game_id: &str) -> tokio::sync::OwnedMutexGuard<()> {
    let lock = INSTALL_LOCKS.lock().entry(game_id.to_string()).or_default().clone();
    lock.lock_owned().await
}

// Installs a mod archive into a game's mods folder and returns the folders it made.
pub async fn install_archive(
    app: &App,
    game_id: &str,
    variant: &str,
    archive: &Path,
    source: Value,
    options: ArchiveOptions<'_>,
) -> Result<Vec<String>, String> {
    let root = toolchain_root(app);
    let mods_dir = xxmi::mods_dir(&root, variant);
    std::fs::create_dir_all(&mods_dir).map_err(|e| format!("Could not create the Mods folder: {e}"))?;

    let staging_root = mods_root(app).join(".staging");
    prune_stale_staging(&staging_root, std::time::Duration::from_secs(60 * 60 * 24));
    sweep_replaced_in(&mods_dir, REPLACED_MAX_AGE);
    std::fs::create_dir_all(&staging_root).map_err(|e| format!("Could not create staging dir: {e}"))?;
    let staging = staging_root.join(uuid::Uuid::new_v4().simple().to_string());
    std::fs::create_dir(&staging).map_err(|e| format!("Could not create staging dir: {e}"))?;

    let result = extract_and_place(app, game_id, archive, &staging, &mods_dir, source, options).await;
    host::remove_dir(&staging).await;
    result
}

// Lists and extracts an archive into staging, then one archive level found inside when it holds no mod by itself.
async fn unpack_into(
    app: &App,
    game_id: &str,
    name: &str,
    archive: &Path,
    staging: &Path,
    mods_dir: &Path,
    options: ArchiveOptions<'_>,
) -> Result<(), String> {
    let seven_zip = crate::backend::downloads::extract::resolve_bundled_7z_binary().await?;
    log::info!("Extracting {name} with {}", seven_zip.display());
    let listed = |archive: PathBuf, shown: String| {
        let seven_zip = seven_zip.clone();
        async move {
            let unpacked = archive_unpacked_size(&seven_zip, &archive).await.map_err(|e| {
                log::warn!("mods: could not list {shown}: {e}");
                plain_archive_error(&shown, &e)
            })?;
            if unpacked.encrypted {
                return Err(locked_archive(&shown));
            }
            Ok::<Unpacked, String>(unpacked)
        }
    };
    let mut unpacked = listed(archive.to_path_buf(), name.to_string()).await?;
    check_unpack_budget(name, unpacked, &[staging, mods_dir])?;
    let extracted = crate::backend::downloads::extract::run_7z_extract(&seven_zip, archive, staging, |p| {
        if let Some((message, from, to)) = options.progress {
            let percent = from + (to - from) * (p.clamp(0.0, 100.0) / 100.0);
            publish_progress(app, game_id, message, percent.clamp(1.0, 99.0));
        }
    })
    .await;
    if let Err(e) = extracted {
        log::warn!("mods: could not extract {name}: {e}");
        return Err(plain_archive_error(name, &e));
    }

    refuse_links(name, staging).await?;
    let scan_dir = staging.to_path_buf();
    let kind = game_profiles::mod_kind(game_profiles::profile(game_id)).unwrap_or(ModKind::Xxmi);
    let inner = host::spawn_blocking(move || nested_archives(&scan_dir, kind)).await.unwrap_or_default();
    for nested in inner {
        let shown = nested.file_name().map_or_else(|| name.to_string(), |n| n.to_string_lossy().to_string());
        unpacked.add(&listed(nested.clone(), shown.clone()).await?);
        check_unpack_budget(name, unpacked, &[staging, mods_dir])?;
        let stem = nested.file_stem().map_or_else(|| "Mod".to_string(), |s| s.to_string_lossy().to_string());
        let parent = nested.parent().unwrap_or(staging);
        let target = (1..100)
            .map(|n| if n == 1 { parent.join(&stem) } else { parent.join(format!("{stem} ({n})")) })
            .find(|path| !path.exists())
            .ok_or_else(|| format!("There's no room to unpack {shown}."))?;
        std::fs::create_dir(&target).map_err(|e| format!("Could not unpack {shown}: {e}"))?;
        if let Err(e) = crate::backend::downloads::extract::run_7z_extract(&seven_zip, &nested, &target, |_| {}).await {
            log::warn!("mods: could not extract {shown} inside {name}: {e}");
            return Err(plain_archive_error(&shown, &e));
        }
        if let Err(e) = std::fs::remove_file(&nested) {
            log::warn!("mods: could not remove {} after unpacking it: {e}", nested.display());
        }
        log::info!("mods: unpacked {shown}, found inside {name}");
    }
    Ok(())
}

const NESTED_LIMIT: usize = 8;

// Lists the archives inside an unpacked archive that holds no mod of the kind, at its top or one folder down.
fn nested_archives(staging: &Path, kind: ModKind) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    find_mod_roots(staging, 0, kind, &mut roots);
    if !roots.is_empty() {
        return Vec::new();
    }
    let archives_in = |dir: &Path| -> Vec<PathBuf> {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return Vec::new();
        };
        entries
            .flatten()
            .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
            .map(|entry| entry.path())
            .filter(|path| {
                path.extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| super::IMPORT_EXTENSIONS.iter().any(|ok| e.eq_ignore_ascii_case(ok)))
            })
            .collect()
    };
    let mut found = archives_in(staging);
    if found.is_empty() {
        let folders: Vec<PathBuf> = std::fs::read_dir(staging)
            .map(|entries| {
                entries
                    .flatten()
                    .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
                    .map(|entry| entry.path())
                    .collect()
            })
            .unwrap_or_default();
        if let [only] = folders.as_slice() {
            found = archives_in(only);
        }
    }
    found.sort();
    found.truncate(NESTED_LIMIT);
    found
}

// Copies a dropped or imported mod folder into staging after checking its size and refusing links.
async fn copy_in_folder(name: &str, folder: &Path, staging: &Path, mods_dir: &Path) -> Result<(), String> {
    let (source, target) = (folder.to_path_buf(), staging.join(name));
    let counted = host::spawn_blocking(move || -> Result<Unpacked, String> {
        if super::super::system::fs_util::find_link(&source).is_some() {
            return Err("link".to_string());
        }
        let files = super::super::system::fs_util::list_files(&source);
        let bytes = files.iter().fold(0u64, |total, (_, size)| total.saturating_add(*size));
        Ok(Unpacked { bytes, entries: files.len() as u64, listing: true, encrypted: false })
    })
    .await
    .map_err(|e| e.to_string())?;
    let counted = match counted {
        Err(e) if e == "link" => {
            return Err(format!(
            "{name} contains a shortcut link to another folder, which mods never need, so Peebify did not import it."
        ))
        }
        other => other?,
    };
    check_unpack_budget(name, counted, &[staging, mods_dir])?;
    let source = folder.to_path_buf();
    host::spawn_blocking(move || copy_dir(&source, &target))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| format!("Could not copy {name}: {e}"))
}

// Refuses unpacked files that hold a link, which could lead out of the staging folder.
async fn refuse_links(name: &str, staging: &Path) -> Result<(), String> {
    let scan_dir = staging.to_path_buf();
    let link = host::spawn_blocking(move || super::super::system::fs_util::find_link(&scan_dir))
        .await
        .map_err(|e| format!("Could not check {name}: {e}"))?;
    let Some(link) = link else {
        return Ok(());
    };
    log::warn!("mods: refused {name}, which unpacked a link at {}", link.display());
    Err(format!(
        "{name} contains a shortcut link to another folder, which mods never need, so Peebify did not install it."
    ))
}

// Extracts an archive, refuses links, places the mods, tidies them and records each one.
async fn extract_and_place(
    app: &App,
    game_id: &str,
    archive: &Path,
    staging: &Path,
    mods_dir: &Path,
    source: Value,
    options: ArchiveOptions<'_>,
) -> Result<Vec<String>, String> {
    let started = std::time::Instant::now();
    let name =
        archive.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "the archive".to_string());
    let is_folder = std::fs::symlink_metadata(archive).is_ok_and(|meta| meta.is_dir());
    if is_folder {
        copy_in_folder(&name, archive, staging, mods_dir).await?;
    } else {
        unpack_into(app, game_id, &name, archive, staging, mods_dir, options).await?;
    }
    refuse_links(&name, staging).await?;

    let archive_stem = if is_folder { archive.file_name() } else { archive.file_stem() }
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "Mod".to_string());
    let staging_dir = staging.to_path_buf();
    let target_dir = mods_dir.to_path_buf();
    let label = options.label.map(str::trim).filter(|l| !l.is_empty());
    let blocking_label = label.map(str::to_string);
    let (disabled, in_parts) = (options.disabled, options.in_parts);
    let kind = game_profiles::mod_kind(game_profiles::profile(game_id)).unwrap_or(ModKind::Xxmi);
    let _placing = lock_installs(game_id).await;
    let placed = host::spawn_blocking(move || {
        let label = blocking_label.as_deref();
        place_extracted(&staging_dir, &target_dir, &archive_stem, label, disabled, kind, in_parts)
    })
    .await
    .map_err(|e| format!("Could not place the mod: {e}"))??;

    let folders: Vec<PathBuf> =
        placed.iter().filter(|_| kind == ModKind::Xxmi).map(|(folder, ..)| mods_dir.join(folder)).collect();
    let variant_dir = mods_dir.parent().unwrap_or(mods_dir).to_path_buf();
    let rules = super::game_settings::Rules::of(game_profiles::profile(game_id), &variant_dir);
    let tidied = host::spawn_blocking(move || {
        folders.iter().map(|folder| super::game_settings::tidy(folder, &rules)).collect::<Vec<_>>()
    })
    .await
    .unwrap_or_default();
    for report in tidied.iter().filter(|report| !report.is_empty()) {
        log::info!("mods: {}", report.summary(game_id));
    }

    let in_parts = in_parts == Some(true) || placed.len() > 1;
    let mut installed = Vec::new();
    let mut total_bytes = 0u64;
    for (folder, size, relative, display) in placed {
        let mut folder_source = source.clone();
        if let Some(map) = folder_source.as_object_mut() {
            map.insert("root".to_string(), Value::String(relative));
            map.insert(IN_PARTS.to_string(), json!(in_parts));
            if let Some(label) = label {
                map.insert("label".to_string(), json!(label));
            }
        }
        record_metadata(
            app,
            game_id,
            &folder,
            json!({
                "modId": uuid::Uuid::new_v4().to_string(),
                "name": display,
                "source": folder_source,
                "installedAt": jiff::Timestamp::now().to_string(),
                "version": source.get("version").cloned().unwrap_or(Value::Null),
                "thumbnailUrl": source.get("thumbnailUrl").cloned().unwrap_or(Value::Null),
                "sizeBytes": size,
            }),
        );
        total_bytes += size;
        installed.push(folder);
    }

    log::info!(
        "mods: installed {installed:?} for {game_id} from {name} ({total_bytes} bytes, {} ms)",
        started.elapsed().as_millis()
    );
    Ok(installed)
}

const IN_PARTS: &str = "inParts";

type Placed = Vec<(String, u64, String, String)>;

// Moves what the unpacked archive holds into new mod folders, undoing all on failure.
fn place_extracted(
    staging: &Path,
    mods_dir: &Path,
    archive_stem: &str,
    label: Option<&str>,
    disabled: bool,
    kind: ModKind,
    in_parts: Option<bool>,
) -> Result<Placed, String> {
    let label = label.map(str::trim).filter(|l| !l.is_empty());
    remove_mac_metadata(staging, 0);
    let holders = mod_holders(staging, kind);
    let mut sources = Vec::new();
    for holder in &holders {
        let mut roots = Vec::new();
        find_mod_roots(holder, 0, kind, &mut roots);
        for root_path in roots.iter().filter(|_| kind == ModKind::Xxmi) {
            if let Some(name) = rogue_config_in(root_path) {
                return Err(format!(
                    "This archive contains a 3DMigoto config ({name}), not a mod, so Peebify did not install it."
                ));
            }
        }
        if roots.is_empty() {
            continue;
        }
        roots.sort();
        let picked = folders_to_place(holder, roots, kind, in_parts)?;
        let alone = picked.len() == 1;
        for (root_path, on) in picked {
            let named_by = if alone { holder } else { &root_path };
            let own_name = named_by.file_name().filter(|_| !alone || holder != staging);
            let name = own_name.map_or_else(|| archive_stem.to_string(), |name| name.to_string_lossy().to_string());
            sources.push((root_path, on, name));
        }
    }
    if sources.is_empty() {
        let mark = root_mark(kind);
        return Err(format!("That file doesn't look like a mod. There was no .{mark} file inside it."));
    }

    let mut placed = Vec::new();
    for (root_path, on, name) in &sources {
        let raw_name = label.filter(|_| sources.len() == 1).unwrap_or(name);
        let desired = sanitize_folder_name(display_name_of(raw_name));
        let folder = match claim_folder(mods_dir, &desired) {
            Ok(folder) if disabled || !on => match claim_switched_off(mods_dir, &folder) {
                Ok(off) => off,
                Err(e) => {
                    take_back_placed(mods_dir, &placed);
                    return Err(e);
                }
            },
            Ok(folder) => folder,
            Err(e) => {
                take_back_placed(mods_dir, &placed);
                return Err(e);
            }
        };
        let target = mods_dir.join(&folder);
        if let Err(e) = place_mod(root_path, &target) {
            take_back_placed(mods_dir, &placed);
            return Err(e);
        }
        let size = super::super::system::fs_util::directory_size(&target);
        let relative =
            root_path.strip_prefix(staging).map(|p| p.to_string_lossy().replace('\\', "/")).unwrap_or_default();
        let display = match label {
            Some(label) if sources.len() == 1 => label.to_string(),
            Some(label) => format!("{label} ({})", display_name_of(raw_name)),
            None => display_name_of(&folder).to_string(),
        };
        placed.push((folder, size, relative, display));
    }
    Ok(placed)
}

// Renames a freshly claimed empty folder to its switched-off name, removing it when that fails.
fn claim_switched_off(mods_dir: &Path, folder: &str) -> Result<String, String> {
    let off = disabled_name(folder);
    match std::fs::rename(mods_dir.join(folder), mods_dir.join(&off)) {
        Ok(()) => Ok(off),
        Err(e) => {
            let _ = std::fs::remove_dir(mods_dir.join(folder));
            Err(format!("Could not create the folder for {off}: {e}"))
        }
    }
}

// Removes folders placed by an install that failed, switching them off when they cannot be removed.
fn take_back_placed(mods_dir: &Path, placed: &Placed) {
    for (folder, ..) in placed {
        let path = mods_dir.join(folder);
        let Err(e) = remove_dir_with_retry(&path) else {
            continue;
        };
        let parked = mods_dir.join(disabled_name(display_name_of(folder)));
        match rename_with_retry(&path, &parked) {
            Ok(()) => log::warn!(
                "mods: \"{folder}\" from an install that did not finish could not be removed ({e}), so it was switched off"
            ),
            Err(off) => log::error!(
                "mods: \"{folder}\" from an install that did not finish could not be removed ({e}) or switched off ({off})"
            ),
        }
    }
}

// ------------ Toggling, Replacing and Deleting Mods ------------
// Toggling a mod renames its folder, which Windows can refuse while a file is in use, so it retries a few times.
// This part also has the snapshot helpers other modules use, plus replace, bulk toggle and delete.

// Renames a file or folder, retrying for a moment while Windows reports it locked.
pub(super) fn rename_with_retry(from: &Path, to: &Path) -> Result<(), String> {
    super::super::system::fs_util::retry_while_locked(|| std::fs::rename(from, to)).map_err(|e| e.to_string())
}

#[derive(Debug)]
enum ToggleError {
    Busy(String),
    Failed(String),
}

impl ToggleError {
    // Returns the message a toggle failure carries, whether it was busy or failed outright.
    fn into_message(self) -> String {
        match self {
            ToggleError::Busy(e) | ToggleError::Failed(e) => e,
        }
    }
}

const TOGGLE_ATTEMPTS: u32 = 4;
const TOGGLE_RETRY_PAUSE: std::time::Duration = std::time::Duration::from_millis(80);

// Renames one mod folder to its enabled or DISABLED name, giving nothing when it is already right.
fn toggle_one(mods_dir: &Path, folder: &str, enabled: bool) -> Result<Option<Toggled>, ToggleError> {
    let failed = |e: &str| Err(ToggleError::Failed(e.to_string()));
    if !is_valid_mod_folder(folder) {
        return failed("That mod name isn't valid.");
    }
    let current = mods_dir.join(folder);
    if !current.is_dir() {
        return failed("That mod is no longer on disk.");
    }

    if is_disabled_folder(folder) != enabled {
        return Ok(None);
    }
    let display = display_name_of(folder).to_string();
    let target_name = if enabled { display } else { disabled_name(&display) };
    if target_name.is_empty() {
        return failed("Rename that folder in the Mods folder first, since its name is only DISABLED.");
    }
    if target_name == folder {
        return Ok(None);
    }

    let target = mods_dir.join(&target_name);
    if target.exists() {
        return failed(&format!("There's already a mod folder called \"{target_name}\"."));
    }
    if let Err(e) = std::fs::rename(&current, &target) {
        let message = format!("Could not update that mod: {e}");
        return Err(if e.kind() == std::io::ErrorKind::PermissionDenied {
            ToggleError::Busy(message)
        } else {
            ToggleError::Failed(message)
        });
    }
    Ok(Some(Toggled { from: folder.to_string(), to: target_name }))
}

pub(crate) struct GbEntry {
    pub folder: String,
    pub mod_id: String,
    pub name: String,
    pub gb_mod_id: u64,
    pub gb_file_id: u64,
    pub installed_at: Option<i64>,
    pub thumbnail_url: Option<String>,
}

// Lists the game's installed mods that came from GameBanana, with their file ids and state.
pub(crate) fn gamebanana_entries(app: &App, game_id: &str) -> Vec<GbEntry> {
    let Ok(mods_dir) = mods_dir_for(app, game_id) else {
        return Vec::new();
    };
    let library = read_library(app);
    let Some(folders) = library[game_id].as_object() else {
        return Vec::new();
    };
    folders
        .iter()
        .filter_map(|(folder, meta)| {
            let source = meta.get("source")?;
            if source["kind"].as_str() != Some("gamebanana") {
                return None;
            }
            if !mods_dir.join(folder).is_dir() {
                return None;
            }
            Some(GbEntry {
                folder: folder.clone(),
                mod_id: mod_id_of(game_id, folder, Some(meta)),
                name: meta["name"].as_str().filter(|s| !s.is_empty()).unwrap_or(display_name_of(folder)).to_string(),
                gb_mod_id: source["gbModId"].as_u64()?,
                gb_file_id: source["gbFileId"].as_u64()?,
                installed_at: meta["installedAt"]
                    .as_str()
                    .and_then(|s| s.parse::<jiff::Timestamp>().ok())
                    .map(|t| t.as_second()),
                thumbnail_url: meta["thumbnailUrl"].as_str().map(str::to_string),
            })
        })
        .collect()
}

// Deletes just installed mod folders and their library entries.
async fn discard_installed(app: &App, game_id: &str, mods_dir: &Path, folders: &[String]) {
    for folder in folders {
        host::remove_dir(&mods_dir.join(folder)).await;
        forget_metadata(app, game_id, folder);
    }
}

// Tells whether a mod is one of several folders its file was installed as, or nothing when that isn't known.
fn is_in_parts(mods: &Value, folder: &str, here: impl Fn(&str) -> bool) -> Option<bool> {
    let own = &mods[folder]["source"];
    let is_sibling = |(name, entry): (&String, &Value)| {
        let other = &entry["source"];
        name != folder
            && other["gbModId"] == own["gbModId"]
            && (other["gbFileId"] == own["gbFileId"] || other[IN_PARTS] == true)
            && here(name)
    };
    let has_sibling = || mods.as_object().is_some_and(|all| all.iter().any(is_sibling));
    own[IN_PARTS].as_bool().or_else(|| has_sibling().then_some(true))
}

// Installs a newer upload over an existing mod, keeping its folder name, id and details.
pub(in crate::backend) async fn replace_mod(
    app: &App,
    game_id: &str,
    variant: &str,
    folder: &str,
    archive: &Path,
    source: Value,
    progress: Option<(&str, f64, f64)>,
) -> Result<String, String> {
    if !is_valid_mod_folder(folder) {
        return Err("That mod name isn't valid.".to_string());
    }
    let mods_dir = xxmi::mods_dir(&toolchain_root(app), variant);
    let old_path = mods_dir.join(folder);
    if !old_path.is_dir() {
        return Err("That mod is no longer on disk.".to_string());
    }

    let new_file_id = source["gbFileId"].clone();
    let in_parts = is_in_parts(&read_library(app)[game_id], folder, |name| mods_dir.join(name).is_dir());
    let installed = install_archive(
        app,
        game_id,
        variant,
        archive,
        source,
        ArchiveOptions { label: None, progress, disabled: true, in_parts },
    )
    .await?;
    let _placing = lock_installs(game_id).await;
    let chosen = {
        let library = read_library(app);
        let root_of = |f: &str| library[game_id][f]["source"]["root"].as_str().map(str::to_string);
        let candidates: Vec<(String, Option<String>)> = installed.iter().map(|f| (f.clone(), root_of(f))).collect();
        pick_replacement(folder, root_of(folder).as_deref(), &candidates)
    };
    let Some(new_folder) = chosen else {
        discard_installed(app, game_id, &mods_dir, &installed).await;
        return Err(if installed.is_empty() {
            "The update contained nothing to install.".to_string()
        } else {
            format!("The update has no part that matches \"{}\", so it was left as it is.", display_name_of(folder))
        });
    };
    let extras: Vec<String> = installed.iter().filter(|f| **f != new_folder).cloned().collect();
    discard_installed(app, game_id, &mods_dir, &extras).await;

    let Some(holder) = mods_dir.parent().map(Path::to_path_buf) else {
        discard_installed(app, game_id, &mods_dir, std::slice::from_ref(&new_folder)).await;
        return Err("The Mods folder has no parent folder to swap the update through.".to_string());
    };
    let new_path = mods_dir.join(&new_folder);
    let swap_old = old_path.clone();
    let (swap_folder, swap_holder) = (folder.to_string(), holder.clone());
    let swapped = host::spawn_blocking(move || swap_in(&swap_holder, &swap_folder, &swap_old, &new_path))
        .await
        .map_err(|e| e.to_string())
        .and_then(|r| r);
    let kept = match swapped {
        Ok(kept) => kept,
        Err(e) => {
            discard_installed(app, game_id, &mods_dir, std::slice::from_ref(&new_folder)).await;
            return Err(e);
        }
    };

    let (old_file_id, earlier) = {
        let _guard = LIBRARY_LOCK.lock();
        let mut library = load_library(app).map_err(|e| {
            log::warn!("mods: {folder} was updated on disk but its details could not be merged: {e}");
            e
        })?;
        let old_meta = library[game_id].get(folder).cloned().unwrap_or_else(|| json!({}));
        let old_file_id = old_meta["source"]["gbFileId"].clone();
        let mut merged =
            library[game_id].get(&new_folder).filter(|entry| entry.is_object()).cloned().unwrap_or_else(|| json!({}));
        let earlier = old_meta["previous"]["copy"].as_str().map(str::to_string);
        if let Some(kept) = &kept {
            merged["previous"] = json!({
                "copy": kept,
                "source": old_meta["source"],
                "version": old_meta["version"],
                "keptAt": crate::backend::now_ms(),
            });
        }
        merged["modId"] = json!(mod_id_of(game_id, folder, Some(&old_meta)));
        merged["name"] = old_meta.get("name").cloned().unwrap_or_else(|| json!(display_name_of(folder)));
        if merged["thumbnailUrl"].is_null() {
            merged["thumbnailUrl"] = old_meta["thumbnailUrl"].clone();
        }
        if let Some(source) = merged.get_mut("source").and_then(Value::as_object_mut) {
            if let Some(kept) = old_meta["source"]["label"].as_str() {
                source.entry("label").or_insert_with(|| Value::String(kept.to_string()));
            }
        }
        if let Some(map) = library[game_id].as_object_mut() {
            map.remove(&new_folder);
            map.insert(folder.to_string(), merged);
        }
        write_library(app, &library)?;
        (old_file_id, earlier)
    };
    if let Some(earlier) = earlier.filter(|copy| kept_stamp(copy).is_some() && is_valid_mod_folder(copy)) {
        if let Err(e) = remove_dir_with_retry(&holder.join(&earlier)) {
            log::warn!("mods: the copy {earlier} kept by an earlier update could not be removed ({e})");
        }
    }

    log::info!("mods: replaced {folder} for {game_id} with a newer upload (file {old_file_id} to {new_file_id})");
    Ok(folder.to_string())
}

// Picks which installed folder of an update replaces the old mod, by root path or by name.
fn pick_replacement(
    old_folder: &str,
    old_root: Option<&str>,
    installed: &[(String, Option<String>)],
) -> Option<String> {
    if let [(only, _)] = installed {
        return Some(only.clone());
    }
    if let Some(root) = old_root.filter(|r| !r.is_empty()) {
        let by_root = installed.iter().find(|(_, r)| r.as_deref().is_some_and(|r| r.eq_ignore_ascii_case(root)));
        if let Some((found, _)) = by_root {
            return Some(found.clone());
        }
    }
    let base = |name: &str| super::profiles::strip_copy_suffix(display_name_of(name)).to_string();
    let wanted = base(old_folder);
    installed.iter().find(|(f, _)| base(f).eq_ignore_ascii_case(&wanted)).map(|(f, _)| f.clone())
}

// Returns the copy a mod's last update kept, while it is less than a week old and plainly named.
fn kept_copy_of(meta: &Value) -> Option<&str> {
    let copy = meta["previous"]["copy"].as_str().filter(|copy| is_valid_mod_folder(copy))?;
    let fresh = |stamp: &i64| crate::backend::now_ms().saturating_sub(*stamp) < KEPT_FOR_MS;
    kept_stamp(copy).filter(fresh).map(|_| copy)
}

// Swaps the new folder in, putting the old copy back on failure, and returns the name the old copy is kept under.
fn swap_in(holder: &Path, folder: &str, old: &Path, new: &Path) -> Result<Option<String>, String> {
    let mut stamp = crate::backend::now_ms();
    let mut backup = holder.join(replaced_copy_name(folder, stamp));
    while backup.exists() {
        stamp += 1;
        backup = holder.join(replaced_copy_name(folder, stamp));
    }
    rename_with_retry(old, &backup)
        .map_err(|e| format!("The old files could not be replaced ({e}). Close the game and try again."))?;
    if let Err(e) = rename_with_retry(new, old) {
        if let Err(back) = rename_with_retry(&backup, old) {
            log::error!(
                "mods: the old copy of {folder} stays at {} because it could not be put back ({back})",
                backup.display()
            );
        }
        return Err(format!("The updated files could not be moved into place: {e}"));
    }
    let kept = kept_copy_name(folder, stamp);
    match rename_with_retry(&backup, &holder.join(&kept)) {
        Ok(()) => return Ok(Some(kept)),
        Err(e) => log::warn!("mods: the replaced copy of {folder} could not be kept for a roll back ({e})"),
    }
    if let Err(e) = remove_dir_with_retry(&backup) {
        let spent = holder.join(format!("{SPENT_PREFIX}{stamp}-{folder}"));
        let parked = rename_with_retry(&backup, &spent).is_ok();
        log::warn!(
            "mods: the replaced copy of {folder} stays at {} for now ({e})",
            if parked { spent.display() } else { backup.display() }
        );
    }
    Ok(None)
}

// Returns the game's Mods folder with how many mods are installed and how many are enabled.
pub(in crate::backend) fn storage_dir(app: &App, game_id: &str) -> Option<(PathBuf, usize, usize)> {
    let dir = mods_dir_for(app, game_id).ok()?;
    let (mut installed, mut enabled) = (0, 0);
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for entry in entries.filter_map(|e| e.ok()) {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') || !entry.file_type().is_ok_and(|t| t.is_dir()) {
                continue;
            }
            installed += 1;
            if !is_disabled_folder(&name) {
                enabled += 1;
            }
        }
    }
    Some((dir, installed, enabled))
}

// Returns the Mods folder of the game's loader package, or an error when the game has no mods.
pub(crate) fn mods_dir_for(app: &App, game_id: &str) -> Result<PathBuf, String> {
    let variant = variant_for(game_profiles::profile(game_id))?;
    Ok(xxmi::mods_dir(&toolchain_root(app), &variant))
}

// Logs how many mods are on and off, the loader version and the active profile as a game starts.
pub(in crate::backend) fn log_launch_state(app: &App, game_id: &str, profile: &GameProfile) {
    let mods = snapshot(app, game_id);
    let enabled = mods.iter().filter(|m| m.enabled).count();
    let variant = game_profiles::mod_variant(profile).unwrap_or("none");
    let version =
        xxmi::installed_versions(&toolchain_root(app)).remove(variant).unwrap_or_else(|| "unknown".to_string());
    let active = super::profiles::active_profile_name(app, game_id).unwrap_or_else(|| "none".to_string());
    log::info!(
        "mods: {game_id} starting with {enabled} enabled, {} disabled ({variant} {version}, profile \"{active}\")",
        mods.len() - enabled
    );
}

// Returns each mod's id, folder and enabled state as found on disk now.
pub(crate) fn snapshot(app: &App, game_id: &str) -> Vec<ModView> {
    let Ok(mods_dir) = mods_dir_for(app, game_id) else {
        return Vec::new();
    };
    scan_mods(app, game_id, &mods_dir)
        .into_iter()
        .map(|m| ModView { mod_id: m.mod_id, folder: m.folder_name, enabled: m.enabled })
        .collect()
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ModFailure {
    pub folder_name: String,
    pub error: String,
}

// Runs a batch of mod toggles off the main thread and returns each moved folder with its state, and what failed.
pub(in crate::backend) async fn apply_enabled(
    app: &App,
    game_id: &str,
    mods_dir: &Path,
    wanted: &[(String, bool)],
) -> (Vec<(String, bool)>, Vec<ModFailure>) {
    let app = app.clone();
    let game = game_id.to_string();
    let dir = mods_dir.to_path_buf();
    let plan = wanted.to_vec();
    let count = plan.len();
    match host::spawn_blocking(move || apply_enabled_now(&app, &game, &dir, &plan)).await {
        Ok(result) => result,
        Err(e) => {
            log::warn!("mods: toggling {count} mod(s) for {game_id} did not finish: {e}");
            (Vec::new(), Vec::new())
        }
    }
}

// Toggles the given mods, retrying the ones Windows reports busy, and keeps the library in step.
fn apply_enabled_now(
    app: &App,
    game_id: &str,
    mods_dir: &Path,
    wanted: &[(String, bool)],
) -> (Vec<(String, bool)>, Vec<ModFailure>) {
    let mut changed: Vec<(String, bool)> = Vec::new();
    let mut failed: Vec<ModFailure> = Vec::new();

    let mut pending: Vec<(String, bool)> = wanted.to_vec();
    for attempt in 1..=TOGGLE_ATTEMPTS {
        let mut moves: Vec<Toggled> = Vec::new();
        let mut busy: Vec<(String, bool)> = Vec::new();
        let guard = LIBRARY_LOCK.lock();
        for (folder, enabled) in pending {
            match toggle_one(mods_dir, &folder, enabled) {
                Ok(Some(moved)) => {
                    changed.push((moved.to.clone(), enabled));
                    moves.push(moved);
                }
                Ok(None) => {}
                Err(ToggleError::Busy(_)) if attempt < TOGGLE_ATTEMPTS => {
                    busy.push((folder, enabled));
                }
                Err(error) => failed.push(ModFailure { folder_name: folder, error: error.into_message() }),
            }
        }
        rename_metadata_locked(app, game_id, &moves);
        drop(guard);
        if busy.is_empty() {
            break;
        }
        pending = busy;
        std::thread::sleep(TOGGLE_RETRY_PAUSE);
    }

    if !changed.is_empty() {
        log::info!("mods: toggled {} mod(s) for {game_id} ({} failed)", changed.len(), failed.len());
    }
    (changed, failed)
}

// Deletes a mod folder, finding it by id or name if it was renamed, and drops it from profiles.
pub(crate) async fn delete_mod(
    app: &App,
    game_id: Option<String>,
    folder_name: String,
    mod_id: Option<String>,
) -> Result<(), String> {
    let profile = super::game_profile(app, game_id.as_deref())?;
    let profile_id = game_profiles::profile_id(profile).to_string();
    let variant = variant_for(profile)?;
    let asked = folder_name.as_str();
    if asked.is_empty() {
        return Err("No mod was specified.".to_string());
    }

    if !is_valid_mod_folder(asked) {
        return Err("That mod name isn't valid.".to_string());
    }

    let mods_dir = xxmi::mods_dir(&toolchain_root(app), &variant);
    let listed = snapshot(app, &profile_id);
    let current = if mods_dir.join(asked).is_dir() {
        listed.iter().find(|m| m.folder == asked)
    } else {
        match mod_id.as_deref().filter(|id| !id.is_empty()) {
            Some(id) => listed.iter().find(|m| m.mod_id == id),
            None if asked_still_recorded(app, &profile_id, asked) => None,
            None => {
                let same = |m: &&ModView| display_name_of(&m.folder).eq_ignore_ascii_case(display_name_of(asked));
                match listed.iter().filter(same).collect::<Vec<_>>().as_slice() {
                    [only] => Some(*only),
                    _ => None,
                }
            }
        }
    };
    let (folder, mod_id) = match current {
        Some(m) => (m.folder.clone(), Some(m.mod_id.clone())),
        None if mods_dir.join(asked).is_dir() => (asked.to_string(), None),
        None => {
            log::warn!("mods: \"{asked}\" for {profile_id} was not found to delete");
            return Err("That mod was renamed or moved. Refresh and try again.".to_string());
        }
    };
    if folder != asked {
        log::info!("mods: \"{asked}\" is now \"{folder}\" for {profile_id}, so that folder is deleted");
    }
    let folder = folder.as_str();

    let path = match recyclable_mod_folder(&mods_dir, folder) {
        Ok(path) => path,
        Err(e) => {
            log::warn!("mods: refused to delete \"{folder}\" for {profile_id}: {e}");
            return Err(e);
        }
    };
    use crate::backend::overlay::capture::{recycle_folder, RecycleError};
    match recycle_folder(path).await {
        Ok(()) => {}
        Err(RecycleError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => {
            log::info!("mods: \"{folder}\" for {profile_id} was already gone");
        }
        Err(RecycleError::NotRecyclable) => {
            log::warn!("mods: kept \"{folder}\" for {profile_id}, the Recycle Bin refused it");
            return Err(
                "This mod can't go to the Recycle Bin (it may be too large for it, or this drive has none), so it was not deleted."
                    .to_string(),
            );
        }
        Err(RecycleError::Io(e)) => {
            log::warn!("mods: could not recycle \"{folder}\" for {profile_id}: {e}");
            return Err(crate::backend::system::fs_util::fmt_io("Could not delete that mod", &e));
        }
    }
    let kept = kept_copy_of(&read_library(app)[profile_id.as_str()][folder]).map(str::to_string);
    if let (Some(kept), Some(holder)) = (kept, mods_dir.parent()) {
        if let Err(e) = remove_dir_blocking(holder.join(&kept)).await {
            log::warn!("mods: the copy {kept} kept by an update stays until the weekly sweep ({e})");
        }
    }
    forget_metadata(app, &profile_id, folder);
    if let Some(id) = mod_id.as_deref() {
        super::profiles::forget_mods(app, &profile_id, &[id.to_string()]);
    }
    log::info!("mods: deleted \"{folder}\" for {profile_id}");
    notify_mods_changed(app, &profile_id);
    Ok(())
}

// Returns a mod folder's path once it is a plain folder sitting directly in the Mods folder, or why it is not.
fn recyclable_mod_folder(mods_dir: &Path, folder: &str) -> Result<PathBuf, String> {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    if !super::is_valid_mod_folder(folder) {
        return Err("That mod name isn't valid.".to_string());
    }
    let path = mods_dir.join(folder);
    let meta = match std::fs::symlink_metadata(&path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(path),
        Err(e) => return Err(format!("Could not read that mod folder: {e}")),
    };
    if !meta.is_dir() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err("That mod is a link to another folder, so Peebify won't delete it. Remove it yourself.".to_string());
    }
    let canonical = |dir: &Path| dir.canonicalize().map_err(|e| format!("Could not read the Mods folder: {e}"));
    let home = canonical(mods_dir)?;
    if canonical(&path)?.parent() != Some(home.as_path()) {
        return Err("That folder isn't inside the Mods folder, so Peebify won't delete it.".to_string());
    }
    Ok(path)
}

// Tells whether the library still has an entry for the folder, assuming yes when it cannot be read.
fn asked_still_recorded(app: &App, game_id: &str, folder: &str) -> bool {
    match load_library(app) {
        Ok(library) => library[game_id].get(folder).is_some(),
        Err(e) => {
            log::warn!("mods: could not check the library before deleting \"{folder}\": {e}");
            true
        }
    }
}

// Removes a folder off the main thread, clearing read-only files if needed.
async fn remove_dir_blocking(path: PathBuf) -> Result<(), String> {
    host::spawn_blocking(move || remove_dir_with_retry(&path)).await.map_err(|e| e.to_string())?
}

// Removes a folder, and on access denied clears read-only flags and tries once more.
pub(super) fn remove_dir_with_retry(path: &Path) -> Result<(), String> {
    match std::fs::remove_dir_all(path) {
        Ok(()) => return Ok(()),
        Err(e) if e.kind() != std::io::ErrorKind::PermissionDenied => {
            return Err(e.to_string());
        }
        Err(_) => {}
    }
    clear_readonly(path);
    std::fs::remove_dir_all(path).map_err(|e| e.to_string())
}

// Clears the read-only flag on every file in a folder, never following links out of it.
fn clear_readonly(path: &Path) {
    let Ok(entries) = std::fs::read_dir(path) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        let child = entry.path();
        if meta.is_dir() {
            clear_readonly(&child);
        } else {
            let mut perms = meta.permissions();
            #[allow(clippy::permissions_set_readonly_false)]
            perms.set_readonly(false);
            let _ = std::fs::set_permissions(&child, perms);
        }
    }
}

// Opens the game's Mods folder in Explorer, refusing when the mod tools are not installed yet.
pub(crate) async fn open_mods_folder(app: &App, game_id: Option<String>) -> Result<(), String> {
    let profile = super::game_profile(app, game_id.as_deref())?;
    let variant = variant_for(profile)?;
    let path = xxmi::mods_dir(&toolchain_root(app), &variant);
    if !path.is_dir() {
        return Err("The mod tools aren't installed yet, so there's no folder to open.".to_string());
    }
    crate::backend::system::fs_util::dialog::open_folder(&path)
}

// Lets the player pick a folder for the mod tools, or resets it to the default, giving the folder or none if cancelled.
pub(crate) async fn set_mods_path(app: &App, pick: bool) -> Result<Option<String>, String> {
    let state = app.backend();

    if !pick {
        pin_library_root(app);
        state.config.set("behavior.modsPath", Value::String(String::new()));
        super::xxmi_tools::wake();
        super::refresh_pak_mods(app, super::pak_games());
        return Ok(Some(xxmi::root(&state.config, &state.user_data).to_string_lossy().into_owned()));
    }

    let picked = crate::backend::system::fs_util::dialog::pick_folder(Pick {
        title: "Choose a folder for Peebify's mod tools".into(),
        ..Pick::default()
    })
    .await?;
    let Some(path) = picked.as_deref() else {
        return Ok(None);
    };

    let games: Vec<(String, PathBuf)> = game_profiles::GAME_IDS
        .iter()
        .filter_map(|id| match state.config.get(&format!("games.{id}.gamePath")) {
            Value::String(p) if !p.trim().is_empty() => {
                Some((game_profiles::display_name(game_profiles::profile(id)).to_string(), PathBuf::from(p.trim())))
            }
            _ => None,
        })
        .collect();
    let launcher_dir = crate::backend::system::host::exe_dir();
    let folder = choose_toolchain_folder(Path::new(path), &games, launcher_dir.as_deref())?;
    if super::super::library::game_profiles::is_windows_folder(&folder) {
        return Err(super::super::library::game_profiles::WINDOWS_FOLDER_REFUSAL.to_string());
    }
    if let Err(e) = std::fs::create_dir_all(&folder) {
        return Err(format!("Could not create {}: {e}", folder.display()));
    }

    super::lock_tools_folder(&folder);
    let folder = folder.to_string_lossy().to_string();
    pin_library_root(app);
    state.config.set("behavior.modsPath", Value::String(folder.clone()));
    super::xxmi_tools::wake();
    super::refresh_pak_mods(app, super::pak_games());
    log::info!("mods: toolchain path set to {folder} (picked {path})");
    Ok(Some(folder))
}

// Checks a picked mod tools folder, using a subfolder when it already holds other files.
fn choose_toolchain_folder(
    pick: &Path,
    games: &[(String, PathBuf)],
    launcher_dir: Option<&Path>,
) -> Result<PathBuf, String> {
    if pick.parent().is_none() {
        return Err("Peebify can't keep its mod tools at the top of a drive. Pick a folder instead.".to_string());
    }
    let occupied = std::fs::read_dir(pick).map(|mut entries| entries.next().is_some()).unwrap_or(false);
    let folder =
        if occupied && !xxmi::is_toolchain_folder(pick) { pick.join(xxmi::OWN_SUBFOLDER) } else { pick.to_path_buf() };
    let target = folder.to_string_lossy();
    let overlaps = |other: &Path| {
        let other = other.to_string_lossy();
        fs_util::is_same_or_inside(&target, &other) || fs_util::is_same_or_inside(&other, &target)
    };
    if let Some((name, _)) = games.iter().find(|(_, game)| overlaps(game)) {
        return Err(format!(
            "That folder overlaps the {name} install. Pick a folder outside your games for the mod tools."
        ));
    }
    if launcher_dir.is_some_and(overlaps) {
        return Err(
            "That folder is part of Peebify's own install. Pick a different folder for the mod tools.".to_string()
        );
    }
    Ok(folder)
}

// Deletes all of the game's mods, drops its library entries and returns how many were removed.
pub(in crate::backend) async fn remove_game_mods(app: &App, profile: &GameProfile) -> usize {
    let profile_id = game_profiles::profile_id(profile).to_string();
    let Ok(variant) = variant_for(profile) else {
        return 0;
    };

    let mods_dir = xxmi::mods_dir(&toolchain_root(app), &variant);
    let folders: Vec<(PathBuf, Option<String>)> = scan_mods(app, &profile_id, &mods_dir)
        .iter()
        .map(|entry| (mods_dir.join(&entry.folder_name), Some(entry.mod_id.clone())))
        .collect();
    let (removed, removed_ids) = host::spawn_blocking(move || {
        let mut count = 0usize;
        let mut ids = Vec::new();
        for (path, mod_id) in &folders {
            if remove_dir_with_retry(path).is_ok() {
                count += 1;
                ids.extend(mod_id.clone());
            }
        }
        (count, ids)
    })
    .await
    .unwrap_or_default();
    super::profiles::forget_mods(app, &profile_id, &removed_ids);

    update_library(app, &format!("drop the library entries of {profile_id}"), |library| {
        if let Some(map) = library.as_object_mut() {
            map.remove(&profile_id);
        }
        true
    });

    log::info!("mods: removed {removed} mod(s) for {profile_id}");
    removed
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use crate::backend::mods::tests::scratch;
    use crate::backend::mods::REPLACED_PREFIX;

    use super::*;

    // ------------ Pak Mod Import Tests ------------

    fn staged(dir: &Path, files: &[&str]) -> PathBuf {
        let staging = dir.join("staging");
        for file in files {
            let path = staging.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, b"x").unwrap();
        }
        std::fs::create_dir_all(dir.join("Mods")).unwrap();
        staging
    }

    #[test]
    fn a_pak_only_archive_becomes_one_mod() {
        let dir = scratch("pak-one");
        let staging = staged(&dir, &["a/zzz_x_P.pak", "a/zzz_x_P.utoc", "a/zzz_x_P.ucas"]);
        let placed = place_extracted(&staging, &dir.join("Mods"), "Munin", None, false, ModKind::Pak, None).unwrap();
        assert_eq!(placed.len(), 1);
        for name in ["zzz_x_P.pak", "zzz_x_P.utoc", "zzz_x_P.ucas"] {
            assert!(dir.join("Mods").join("Munin").join(name).is_file(), "{name}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn several_pak_folders_become_several_mods_with_only_the_first_on() {
        let dir = scratch("pak-several");
        let staging = staged(&dir, &["blue/x.pak", "red/x.pak"]);
        let placed = place_extracted(&staging, &dir.join("Mods"), "Colours", None, false, ModKind::Pak, None).unwrap();
        let folders: Vec<&str> = placed.iter().map(|(folder, ..)| folder.as_str()).collect();
        assert_eq!(folders, vec!["blue", "DISABLED red"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_archive_without_a_pak_is_refused_for_a_pak_game() {
        let dir = scratch("pak-none");
        let staging = staged(&dir, &["readme.txt", "mod.ini"]);
        let refused = place_extracted(&staging, &dir.join("Mods"), "Nope", None, false, ModKind::Pak, None);
        assert_eq!(refused.unwrap_err(), "That file doesn't look like a mod. There was no .pak file inside it.");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_ini_mod_still_needs_its_ini() {
        let dir = scratch("pak-ini");
        let staging = staged(&dir, &["x.pak"]);
        let refused = place_extracted(&staging, &dir.join("Mods"), "Nope", None, false, ModKind::Xxmi, None);
        assert_eq!(refused.unwrap_err(), "That file doesn't look like a mod. There was no .ini file inside it.");
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ------------ Importing Mod Archives Tests ------------

    #[cfg(windows)]
    #[test]
    fn a_failed_copy_leaves_no_partial_mod() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = scratch("partial");
        let source = dir.join("source");
        std::fs::create_dir_all(&source).unwrap();
        std::fs::write(source.join("a.ini"), b"[x]").unwrap();
        std::fs::write(source.join("b.dds"), b"data").unwrap();
        let lock = std::fs::OpenOptions::new().read(true).share_mode(0).open(source.join("b.dds")).unwrap();
        std::fs::create_dir_all(dir.join("Mods")).unwrap();
        let folder = claim_folder(&dir.join("Mods"), "Keqing").unwrap();
        let destination = dir.join("Mods").join(folder);
        assert!(place_mod(&source, &destination).is_err());
        assert!(!destination.exists());
        drop(lock);
        assert!(source.join("a.ini").is_file());
        assert!(source.join("b.dds").is_file());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_single_root_takes_the_display_label() {
        let dir = scratch("label");
        let staging = dir.join("staging");
        std::fs::create_dir_all(staging.join("Release")).unwrap();
        std::fs::write(staging.join("Release").join("mod.ini"), b"[x]").unwrap();
        let mods_dir = dir.join("Mods");
        std::fs::create_dir_all(&mods_dir).unwrap();
        let label = Some("Keqing: Summer");
        let placed = place_extracted(&staging, &mods_dir, "Release", label, false, ModKind::Xxmi, None).unwrap();
        assert_eq!(placed[0].0, "Keqing_ Summer");
        assert_eq!(placed[0].3, "Keqing: Summer");
        assert!(mods_dir.join("Keqing_ Summer").join("mod.ini").is_file());
        let _ = std::fs::remove_dir_all(&dir);
    }

    // Writes a mod folder whose ini holds the given text, creating its folders.
    fn write_ini(folder: &Path, text: &str) {
        std::fs::create_dir_all(folder).unwrap();
        std::fs::write(folder.join("mod.ini"), text).unwrap();
    }

    #[test]
    fn versions_of_one_mod_become_several_mods_with_only_the_first_on() {
        let dir = scratch("versions");
        let staging = dir.join("staging");
        write_ini(&staging.join("Slim"), "[TextureOverrideBody]\nhash = 0a0a0a0a\n");
        write_ini(&staging.join("Thicc"), "[TextureOverrideThiccBody]\nhash = 0A0A0A0A\n");
        write_ini(&staging.join("Weapon"), "[TextureOverrideSaw]\nhash = 0b0b0b0b\n");
        let mods_dir = dir.join("Mods");
        std::fs::create_dir_all(&mods_dir).unwrap();
        let placed = place_extracted(&staging, &mods_dir, "pack", Some("Ellen"), false, ModKind::Xxmi, None).unwrap();
        let found: Vec<(&str, &str)> = placed.iter().map(|p| (p.0.as_str(), p.3.as_str())).collect();
        assert_eq!(
            found,
            vec![("Slim", "Ellen (Slim)"), ("DISABLED Thicc", "Ellen (Thicc)"), ("Weapon", "Ellen (Weapon)")]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parts_of_one_mod_stay_in_one_folder_with_everything_beside_them() {
        let dir = scratch("parts");
        let staging = dir.join("staging");
        let pack = staging.join("Ellen v2");
        write_ini(&pack.join("Body"), "[TextureOverrideBody]\nhash = 0a0a0a0a\nmatch_first_index = 0\n");
        write_ini(&pack.join("Dress"), "[TextureOverrideBody]\nhash = 0a0a0a0a\nmatch_first_index = 900\n");
        write_ini(&pack.join("Extra").join("Hair"), "[TextureOverrideHair]\nhash = 0b0b0b0b\n");
        std::fs::create_dir_all(pack.join("Shared")).unwrap();
        std::fs::write(pack.join("Shared").join("skin.dds"), b"dds").unwrap();
        let mods_dir = dir.join("Mods");
        std::fs::create_dir_all(&mods_dir).unwrap();
        let placed = place_extracted(&staging, &mods_dir, "pack", Some("Ellen"), false, ModKind::Xxmi, None).unwrap();
        assert_eq!(placed.len(), 1);
        assert_eq!((placed[0].0.as_str(), placed[0].2.as_str(), placed[0].3.as_str()), ("Ellen", "Ellen v2", "Ellen"));
        for file in ["Body/mod.ini", "Dress/mod.ini", "Extra/Hair/mod.ini", "Shared/skin.dds"] {
            assert!(mods_dir.join("Ellen").join(file).is_file(), "{file}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn files_an_ini_points_to_outside_its_folder_come_along() {
        let dir = scratch("reach");
        let staging = dir.join("staging");
        let pack = staging.join("Maid");
        write_ini(&pack.join("104"), "[ResourceIB]\ntype = Buffer\nfilename = ..\\43\\Meshes\\IB.buf\n");
        std::fs::create_dir_all(pack.join("43").join("Meshes")).unwrap();
        std::fs::write(pack.join("43").join("Meshes").join("IB.buf"), b"buf").unwrap();
        let mods_dir = dir.join("Mods");
        std::fs::create_dir_all(&mods_dir).unwrap();
        let placed = place_extracted(&staging, &mods_dir, "maid", None, false, ModKind::Xxmi, None).unwrap();
        assert_eq!(placed.len(), 1);
        assert_eq!(placed[0].0, "maid");
        let ini_folder = mods_dir.join("maid").join("104");
        assert!(ini_folder.join("mod.ini").is_file());
        assert!(ini_folder.join("..\\43\\Meshes\\IB.buf").is_file());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn outfits_run_by_a_shared_menu_stay_together() {
        let dir = scratch("menu");
        let mods_dir = dir.join("Mods");
        std::fs::create_dir_all(&mods_dir).unwrap();

        let staging = dir.join("named");
        write_ini(&staging.join("Core"), "namespace = Yvonne\\Menu\n[Constants]\nglobal $outfit = 0\n");
        for outfit in ["Bunny", "Kitty"] {
            let text = "[TextureOverrideComponent0]\nhash = 0a0a0a0a\nif $\\yvonne\\menu\\outfit == 1\nendif\n";
            write_ini(&staging.join("Modules").join(outfit), text);
        }
        let placed = place_extracted(&staging, &mods_dir, "Yvonne", None, false, ModKind::Xxmi, None).unwrap();
        assert_eq!(placed.len(), 1);
        assert!(mods_dir.join("Yvonne").join("Modules").join("Kitty").join("mod.ini").is_file());

        let staging = dir.join("shared");
        for outfit in ["Bunny", "Kitty"] {
            let text = format!("namespace = Endmin\n[TextureOverride{outfit}]\nhash = 0a0a0a0a\n");
            write_ini(&staging.join(outfit), &text);
        }
        let placed = place_extracted(&staging, &mods_dir, "Endmin", None, false, ModKind::Xxmi, None).unwrap();
        assert_eq!(placed.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_version_shipped_switched_off_leaves_the_other_one_on() {
        let dir = scratch("shipped-off");
        let mods_dir = dir.join("Mods");
        std::fs::create_dir_all(&mods_dir).unwrap();
        let text = "[TextureOverrideBody]\nhash = 0a0a0a0a\n";

        let staging = dir.join("two");
        write_ini(&staging.join("DISABLED Dress"), text);
        write_ini(&staging.join("Dress"), text);
        let placed = place_extracted(&staging, &mods_dir, "Ellen", None, false, ModKind::Xxmi, None).unwrap();
        assert_eq!(placed.len(), 1);
        assert!(mods_dir.join("Ellen").join("Dress").is_dir());
        assert!(mods_dir.join("Ellen").join("DISABLED Dress").is_dir());

        let staging = dir.join("all-off");
        write_ini(&staging.join("DISABLED Blue"), text);
        write_ini(&staging.join("DISABLED Red"), text);
        let placed = place_extracted(&staging, &mods_dir, "Keqing", None, false, ModKind::Xxmi, None).unwrap();
        let folders: Vec<&str> = placed.iter().map(|(folder, ..)| folder.as_str()).collect();
        assert_eq!(folders, vec!["Blue", "DISABLED Red"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_whole_mods_folder_gives_each_mod_inside_its_own_folder() {
        let dir = scratch("library");
        let staging = dir.join("staging");
        let library = staging.join("Mods");
        write_ini(&library.join("DISABLED Keqing"), "[TextureOverrideKeqing]\nhash = 0c0c0c0c\n");
        write_ini(&library.join("Ellen").join("Body"), "[TextureOverrideBody]\nhash = 0a0a0a0a\n");
        write_ini(&library.join("Ellen").join("Hair"), "[TextureOverrideHair]\nhash = 0b0b0b0b\n");
        std::fs::create_dir_all(library.join("Empty")).unwrap();
        let mods_dir = dir.join("Placed");
        std::fs::create_dir_all(&mods_dir).unwrap();
        let placed = place_extracted(&staging, &mods_dir, "Mods", None, true, ModKind::Xxmi, None).unwrap();
        let folders: Vec<&str> = placed.iter().map(|(folder, ..)| folder.as_str()).collect();
        assert_eq!(folders, vec!["DISABLED Keqing", "DISABLED Ellen"]);
        assert!(mods_dir.join("DISABLED Ellen").join("Hair").join("mod.ini").is_file());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_update_keeps_a_mod_installed_in_parts_apart() {
        let dir = scratch("in-parts");
        let staging = dir.join("staging");
        write_ini(&staging.join("Body"), "[TextureOverrideBody]\nhash = 0a0a0a0a\n");
        write_ini(&staging.join("Hair"), "[TextureOverrideHair]\nhash = 0b0b0b0b\n");
        let mods_dir = dir.join("Mods");
        std::fs::create_dir_all(&mods_dir).unwrap();
        let placed = place_extracted(&staging, &mods_dir, "pack", None, true, ModKind::Xxmi, Some(true)).unwrap();
        let folders: Vec<&str> = placed.iter().map(|(folder, ..)| folder.as_str()).collect();
        assert_eq!(folders, vec!["DISABLED Body", "DISABLED Hair"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_update_keeps_a_whole_mod_in_one_folder_with_its_other_versions_off() {
        let dir = scratch("stay-whole");
        let staging = dir.join("staging");
        write_ini(&staging.join("Ellen"), "[TextureOverrideBody]\nhash = 0a0a0a0a\n");
        write_ini(&staging.join("Ellen NSFW"), "[TextureOverrideBody]\nhash = 0a0a0a0a\n");
        write_ini(&staging.join("Weapon"), "[TextureOverrideSaw]\nhash = 0b0b0b0b\n");
        let mods_dir = dir.join("Mods");
        std::fs::create_dir_all(&mods_dir).unwrap();
        let placed = place_extracted(&staging, &mods_dir, "pack", None, true, ModKind::Xxmi, Some(false)).unwrap();
        assert_eq!(placed.len(), 1);
        for part in ["Ellen", "DISABLED Ellen NSFW", "Weapon"] {
            assert!(mods_dir.join("DISABLED pack").join(part).join("mod.ini").is_file(), "{part}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_mod_is_known_to_be_in_parts_by_its_record_or_else_by_its_siblings() {
        let part = |file: u64, in_parts: Option<bool>| {
            let mut source = json!({ "gbModId": 1, "gbFileId": file });
            if let Some(known) = in_parts {
                source[IN_PARTS] = json!(known);
            }
            json!({ "source": source })
        };
        let known = |mods: Value, folder: &str| is_in_parts(&mods, folder, |name| name != "Gone");
        assert_eq!(known(json!({ "Body": part(10, None), "Hair": part(10, None) }), "Body"), Some(true));
        assert_eq!(known(json!({ "Body": part(11, Some(true)), "Hair": part(10, None) }), "Hair"), Some(true));
        assert_eq!(known(json!({ "Body": part(11, Some(true)), "Hair": part(10, None) }), "Body"), Some(true));
        let whole = json!({ "Maid": part(10, Some(false)), "Maid (2)": part(11, Some(false)) });
        assert_eq!(known(whole, "Maid"), Some(false));
        assert_eq!(known(json!({ "Maid": part(10, None), "Maid (2)": part(11, None) }), "Maid"), None);
        assert_eq!(known(json!({ "Body": part(10, None), "Gone": part(10, None) }), "Body"), None);
    }

    #[test]
    fn a_path_leaves_the_mod_only_when_it_climbs_past_its_top() {
        assert!(climbs_out(" ..\\43\\Meshes\\IB.buf", 0));
        assert!(climbs_out("../../skin.dds", 1));
        assert!(climbs_out("Textures/../../skin.dds", 0));
        assert!(!climbs_out("..\\skin.dds", 1));
        assert!(!climbs_out("Textures\\skin.dds", 0));
        assert!(!climbs_out("0.5", 0));
    }

    #[test]
    fn replaced_copies_are_restored_or_removed() {
        let dir = scratch("sweep");
        let mods = dir.join("Mods");
        std::fs::create_dir_all(mods.join("Kept")).unwrap();
        let orphaned = dir.join(replaced_copy_name("Lost", 1));
        let stale = dir.join(replaced_copy_name("Kept", 1));
        let fresh_stamp = crate::backend::now_ms();
        let fresh = dir.join(replaced_copy_name("Kept", fresh_stamp));
        for path in [&orphaned, &stale, &fresh] {
            std::fs::create_dir_all(path).unwrap();
        }

        sweep_replaced_in(&mods, REPLACED_MAX_AGE);
        assert!(mods.join("Lost").is_dir());
        assert!(!orphaned.exists());
        assert!(!stale.exists());
        assert!(fresh.exists());

        sweep_replaced_in(&mods, std::time::Duration::ZERO);
        assert!(!fresh.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_listing_is_totalled_after_its_header() {
        let listing = "Listing archive: pack.zip\n\n--\nPath = pack.zip\nType = zip\nPhysical Size = 900\n\n----------\nPath = a.ini\nFolder = -\nSize = 100\nPacked Size = 40\n\nPath = dir\nFolder = +\nSize = 0\n\nPath = dir/b.buf\nSize = 2500\r\n";
        let mut tally = Unpacked::default();
        for line in listing.lines() {
            tally.read_line(line);
        }
        assert_eq!(tally.bytes, 2600);
        assert_eq!(tally.entries, 3);
    }

    #[test]
    fn a_decompression_bomb_is_refused() {
        let bomb = Unpacked { bytes: MAX_UNPACKED_BYTES + 1, entries: 1, listing: true, encrypted: false };
        assert!(check_unpack_budget("bomb.zip", bomb, &[]).is_err());
        let swarm = Unpacked { bytes: 1, entries: MAX_UNPACKED_ENTRIES + 1, listing: true, encrypted: false };
        assert!(check_unpack_budget("swarm.zip", swarm, &[]).is_err());
        let fine = Unpacked { bytes: 10, entries: 2, listing: true, encrypted: false };
        assert!(check_unpack_budget("fine.zip", fine, &[]).is_ok());
    }

    #[test]
    fn macos_metadata_is_not_installed() {
        let dir = scratch("macosx");
        let staging = dir.join("staging");
        std::fs::create_dir_all(staging.join("Keqing")).unwrap();
        std::fs::write(staging.join("Keqing").join("mod.ini"), b"[x]").unwrap();
        std::fs::write(staging.join("Keqing").join("._mod.ini"), b"\x00\x05\x16\x07").unwrap();
        std::fs::create_dir_all(staging.join("__MACOSX").join("Keqing")).unwrap();
        std::fs::write(staging.join("__MACOSX").join("Keqing").join("._mod.ini"), b"\x00\x05\x16\x07").unwrap();
        let mods_dir = dir.join("Mods");
        std::fs::create_dir_all(&mods_dir).unwrap();
        let placed = place_extracted(&staging, &mods_dir, "Keqing", None, false, ModKind::Xxmi, None).unwrap();
        assert_eq!(placed.len(), 1);
        assert_eq!(placed[0].0, "Keqing");
        assert!(mods_dir.join("Keqing").join("mod.ini").is_file());
        assert!(!mods_dir.join("Keqing").join("._mod.ini").exists());

        let flat = dir.join("flat");
        std::fs::create_dir_all(flat.join("__MACOSX")).unwrap();
        std::fs::write(flat.join("mod.ini"), b"[x]").unwrap();
        std::fs::write(flat.join("__MACOSX").join("._mod.ini"), b"\x00").unwrap();
        let placed = place_extracted(&flat, &mods_dir, "Ellen", None, false, ModKind::Xxmi, None).unwrap();
        assert_eq!(placed[0].0, "Ellen");
        assert!(!mods_dir.join("Ellen").join("__MACOSX").exists());

        let mut roots = Vec::new();
        let only_meta = dir.join("only-meta");
        std::fs::create_dir_all(only_meta.join("__MACOSX").join("X")).unwrap();
        std::fs::write(only_meta.join("__MACOSX").join("X").join("._a.ini"), b"\x00").unwrap();
        find_mod_roots(&only_meta, 0, ModKind::Xxmi, &mut roots);
        assert!(roots.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn a_failed_pack_install_takes_back_the_parts_it_placed() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = scratch("pack-rollback");
        let staging = dir.join("staging");
        for root in ["Body", "Hair"] {
            write_ini(&staging.join(root), "[TextureOverrideA]\nhash = 0a0a0a0a\n");
        }
        std::fs::write(staging.join("Hair").join("b.dds"), b"data").unwrap();
        let lock =
            std::fs::OpenOptions::new().read(true).share_mode(0).open(staging.join("Hair").join("b.dds")).unwrap();
        let mods_dir = dir.join("Mods");
        std::fs::create_dir_all(&mods_dir).unwrap();
        assert!(place_extracted(&staging, &mods_dir, "pack", Some("Ellen"), false, ModKind::Xxmi, None).is_err());
        drop(lock);
        let left: Vec<String> = std::fs::read_dir(&mods_dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().to_string())
            .collect();
        assert!(left.is_empty(), "left behind: {left:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ------------ Toggling, Replacing and Deleting Mods Tests ------------

    #[test]
    fn an_occupied_folder_gets_its_own_subfolder() {
        let dir = scratch("occupied");
        assert_eq!(choose_toolchain_folder(&dir, &[], None).unwrap(), dir);
        std::fs::write(dir.join("XXMI Launcher.exe"), b"MZ").unwrap();
        assert_eq!(choose_toolchain_folder(&dir, &[], None).unwrap(), dir.join(xxmi::OWN_SUBFOLDER));
        std::fs::write(dir.join(xxmi::VERSION_FILE), "xxmi=v1\n").unwrap();
        assert_eq!(choose_toolchain_folder(&dir, &[], None).unwrap(), dir);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn game_and_launcher_folders_are_refused() {
        let dir = scratch("games");
        let game = dir.join("ZZZ");
        std::fs::create_dir_all(&game).unwrap();
        let games = vec![("Zenless Zone Zero".to_string(), game.clone())];
        assert!(choose_toolchain_folder(&game, &games, None).is_err());
        assert!(choose_toolchain_folder(&game.join("Tools"), &games, None).is_err());
        assert_eq!(choose_toolchain_folder(&dir, &games, None).unwrap(), dir.join(xxmi::OWN_SUBFOLDER));
        assert!(choose_toolchain_folder(&dir, &[], Some(&dir)).is_err());
        assert!(choose_toolchain_folder(Path::new("D:\\"), &[], None).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_foreign_disabled_folder_switches_on_and_stays_off() {
        let dir = scratch("toggle");
        std::fs::create_dir_all(dir.join("DISABLED_Keqing")).unwrap();
        assert!(toggle_one(&dir, "DISABLED_Keqing", false).unwrap().is_none());
        let moved = toggle_one(&dir, "DISABLED_Keqing", true).unwrap().unwrap();
        assert_eq!(moved.to, "Keqing");
        assert!(dir.join("Keqing").is_dir());
        assert!(toggle_one(&dir, "Keqing", true).unwrap().is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_update_replaces_the_matching_part_of_a_pack() {
        let installed = vec![
            ("Nicole Outfit (2)".to_string(), Some("Pack/Nicole Outfit".to_string())),
            ("Nicole Weapon (2)".to_string(), Some("Pack/Nicole Weapon".to_string())),
        ];
        assert_eq!(pick_replacement("Nicole Weapon", None, &installed).as_deref(), Some("Nicole Weapon (2)"));
        assert_eq!(pick_replacement("DISABLED Nicole Weapon", None, &installed).as_deref(), Some("Nicole Weapon (2)"));
        assert_eq!(
            pick_replacement("Renamed", Some("pack/nicole weapon"), &installed).as_deref(),
            Some("Nicole Weapon (2)")
        );
        assert_eq!(pick_replacement("Nicole Hat", None, &installed), None);
        let single = vec![("Anything".to_string(), None)];
        assert_eq!(pick_replacement("Nicole Hat", None, &single).as_deref(), Some("Anything"));
        assert_eq!(pick_replacement("Nicole Hat", None, &[]), None);
    }

    #[test]
    fn an_update_swap_never_loses_the_old_copy() {
        let dir = scratch("swap");
        let mods = dir.join("Mods");
        std::fs::create_dir_all(mods.join("Ellen")).unwrap();
        std::fs::write(mods.join("Ellen").join("old.ini"), b"old").unwrap();

        let missing = swap_in(&dir, "Ellen", &mods.join("Ellen"), &mods.join("Nope"));
        assert!(missing.is_err());
        assert!(mods.join("Ellen").join("old.ini").is_file());

        std::fs::create_dir_all(mods.join("Ellen (2)")).unwrap();
        std::fs::write(mods.join("Ellen (2)").join("new.ini"), b"new").unwrap();
        swap_in(&dir, "Ellen", &mods.join("Ellen"), &mods.join("Ellen (2)")).unwrap();
        assert!(mods.join("Ellen").join("new.ini").is_file());
        assert!(!mods.join("Ellen (2)").exists());
        let leftovers = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with(REPLACED_PREFIX))
            .count();
        assert_eq!(leftovers, 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn clearing_read_only_never_leaves_the_mod_through_a_junction() {
        let set_readonly = |path: &Path, on: bool| {
            let mut perms = std::fs::metadata(path).unwrap().permissions();
            #[allow(clippy::permissions_set_readonly_false)]
            perms.set_readonly(on);
            std::fs::set_permissions(path, perms).unwrap();
        };
        let dir = scratch("junction");
        let outside = dir.join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        let kept = outside.join("shared.dds");
        std::fs::write(&kept, b"data").unwrap();
        set_readonly(&kept, true);

        let mod_dir = dir.join("Mods").join("Keqing");
        std::fs::create_dir_all(&mod_dir).unwrap();
        let inside = mod_dir.join("mod.ini");
        std::fs::write(&inside, b"[x]").unwrap();
        set_readonly(&inside, true);
        let linked = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(mod_dir.join("Textures"))
            .arg(&outside)
            .output()
            .is_ok_and(|o| o.status.success());

        clear_readonly(&mod_dir);
        assert!(!std::fs::metadata(&inside).unwrap().permissions().readonly());
        if linked {
            assert!(std::fs::metadata(&kept).unwrap().permissions().readonly());
            remove_dir_with_retry(&mod_dir).unwrap();
            assert!(kept.is_file());
        }
        set_readonly(&kept, false);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn password_and_damage_failures_read_as_plain_sentences() {
        let locked = plain_archive_error("a.7z", "ERROR: Wrong password : x.ini");
        assert_eq!(locked, locked_archive("a.7z"));
        let damaged = plain_archive_error("b.zip", "7z could not list it (code 2): Can not open the file as archive");
        assert!(damaged.contains("damaged"), "{damaged}");
        assert_eq!(plain_archive_error("c.rar", "disk gone"), "Could not read c.rar: disk gone");
    }

    #[test]
    fn a_listing_marks_an_encrypted_entry() {
        let mut unpacked = Unpacked::default();
        for line in ["----------", "Path = a.ini", "Size = 4", "Encrypted = +"] {
            unpacked.read_line(line);
        }
        assert!(unpacked.encrypted);
        let mut total = Unpacked { bytes: 1, entries: 1, listing: true, encrypted: false };
        total.add(&unpacked);
        assert_eq!((total.bytes, total.entries, total.encrypted), (5, 2, true));
    }

    #[test]
    fn archives_inside_an_archive_are_found_only_when_it_holds_no_mod() {
        let dir = std::env::temp_dir().join(format!("peebify-nested-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("Pack")).unwrap();
        std::fs::write(dir.join("Pack").join("Hat.zip"), "x").unwrap();
        std::fs::write(dir.join("Pack").join("Coat.7z"), "x").unwrap();
        std::fs::write(dir.join("Pack").join("readme.txt"), "x").unwrap();
        let names = |found: Vec<PathBuf>| -> Vec<String> {
            found.iter().map(|path| path.file_name().unwrap().to_string_lossy().to_string()).collect()
        };
        let found = names(nested_archives(&dir, ModKind::Xxmi));
        assert_eq!(found, vec!["Coat.7z".to_string(), "Hat.zip".to_string()]);
        std::fs::write(dir.join("Pack").join("mod.ini"), "[Constants]").unwrap();
        assert!(nested_archives(&dir, ModKind::Xxmi).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_a_plain_folder_inside_the_mods_folder_can_be_recycled() {
        let dir = std::env::temp_dir().join(format!("peebify-recycle-{}", std::process::id()));
        let mods = dir.join("Mods");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(mods.join("Hat")).unwrap();
        std::fs::create_dir_all(dir.join("Outside")).unwrap();
        std::fs::write(mods.join("note.txt"), "x").unwrap();
        assert_eq!(recyclable_mod_folder(&mods, "Hat").unwrap(), mods.join("Hat"));
        assert!(recyclable_mod_folder(&mods, "..").is_err());
        assert!(recyclable_mod_folder(&mods, r"..\Outside").is_err());
        assert!(recyclable_mod_folder(&mods, "note.txt").is_err(), "a file is not a mod folder");
        let junction = mods.join("Linked");
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&junction)
            .arg(dir.join("Outside"))
            .output()
            .is_ok_and(|out| out.status.success());
        if made {
            assert!(recyclable_mod_folder(&mods, "Linked").is_err(), "a junction is never followed");
            let _ = std::fs::remove_dir(&junction);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
