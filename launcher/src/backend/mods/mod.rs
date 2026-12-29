// ------------ Mod Library ------------
// Installed mods for the games that support them: the mods folder and its library file, mod progress, and the commands
// behind the Mods page and the mod loader. Scanning is below; importing and toggling are in files.rs.

pub(crate) mod arrivals;
pub(crate) mod files;
pub(crate) mod fps_unlock;
pub(crate) mod game_settings;
pub(crate) mod gamebanana;
pub(crate) mod paks;
pub(crate) mod profiles;
mod shader_fixes;
pub(crate) mod upscalers;
pub(crate) mod xxmi;
pub(crate) mod xxmi_tools;

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::backend::library::game_profiles::{self, GameProfile};
use crate::backend::mods::files::{install_archive, ArchiveOptions};
use crate::backend::system::fs_util::dialog::Pick;
use crate::backend::system::fs_util::{self};
use crate::backend::system::host::{self, App, TypedEvent};
use crate::backend::resolve_profile;

const PROGRESS_INTERVAL: std::time::Duration = std::time::Duration::from_millis(120);

type ProgressMarks = std::collections::BTreeMap<String, (std::time::Instant, String)>;

static LAST_PROGRESS: parking_lot::Mutex<ProgressMarks> = parking_lot::Mutex::new(std::collections::BTreeMap::new());

// Tells whether a progress update should go out now, holding back a repeat of the same message.
fn progress_due(last: &mut ProgressMarks, game_id: &str, message: &str, done: bool, now: std::time::Instant) -> bool {
    if done {
        last.remove(game_id);
        return true;
    }
    if last.get(game_id).is_some_and(|(t, m)| m == message && now.duration_since(*t) < PROGRESS_INTERVAL) {
        return false;
    }
    last.insert(game_id.to_string(), (now, message.to_string()));
    true
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ModProgress {
    pub game_id: String,
    pub message: String,
    pub percentage: f64,
    pub done: bool,
    pub failed: bool,
}

// Builds a game's mod progress, where a percent outside 0 to 100 means done and one that is not a number shows as 0.
fn progress_of(game_id: &str, message: &str, percent: f64) -> ModProgress {
    ModProgress {
        game_id: game_id.to_string(),
        message: message.to_string(),
        percentage: if percent.is_finite() { percent } else { 0.0 },
        done: !(0.0..100.0).contains(&percent),
        failed: percent < 0.0,
    }
}

// Sends a mod progress event for a game, throttled, where a percent outside 0 to 100 means done.
pub(crate) fn publish_progress(app: &App, game_id: &str, message: &str, percent: f64) {
    let progress = progress_of(game_id, message, percent);
    if !progress_due(&mut LAST_PROGRESS.lock(), game_id, message, progress.done, std::time::Instant::now()) {
        return;
    }
    app.emit_typed(TypedEvent::ModsProgress(std::sync::Arc::new(progress)));
}

// Tells whether a game has mod progress showing that has not finished yet.
fn progress_running(game_id: &str) -> bool {
    LAST_PROGRESS.lock().contains_key(game_id)
}

// Sends the final progress event for a game, marked as failed or complete.
pub(crate) fn finish_progress(app: &App, game_id: &str, failed: bool) {
    publish_progress(app, game_id, "", if failed { -1.0 } else { 100.0 });
}

// Tells the Mods page that a game's mod list changed, and brings the files mods keep outside their folder in line.
pub(super) fn notify_mods_changed(app: &App, game_id: &str) {
    let _ = app.emit("mods-status-changed", json!({ "gameId": game_id }));
    match game_profiles::known_profile(game_id) {
        Some(profile) if takes_paks(profile) => refresh_pak_mods(app, vec![game_id.to_string()]),
        Some(_) => shader_fixes::refresh(app, game_id),
        None => {}
    }
}

// ------------ Mod Folders and Library File ------------
// A disabled mod is just a folder renamed with a DISABLED prefix. Each mod also gets a stable id, and extra
// details (names, sizes, thumbnails, where it came from) are kept in library.json next to the mods.
const DISABLED_PREFIX: &str = "DISABLED ";

const DISABLED_MARK: &str = "DISABLED";

const LIBRARY_FILE: &str = "library.json";

const ROOTS_KEY: &str = "_roots";

pub(crate) const PARKED_KEY: &str = "_parked";

const REPLACED_PREFIX: &str = ".peebify-old-";

const KEPT_PREFIX: &str = ".peebify-prev-";

const SPENT_PREFIX: &str = ".peebify-spent-";

const MAX_UNPACKED_BYTES: u64 = 30 << 30;

const UNPACK_HEADROOM: u64 = 1 << 30;

// Returns the mods folder under the user data folder, where the library and profiles files live.
pub(super) fn mods_root(app: &App) -> PathBuf {
    let state = app.backend();
    state.user_data.join("mods")
}

// Returns the folder the mod loader tools are installed in, from the settings, locking a chosen one on first use.
pub(crate) fn toolchain_root(app: &App) -> PathBuf {
    let state = app.backend();
    let root = xxmi::root(&state.config, &state.user_data);
    if root != xxmi::default_root(&state.user_data) {
        lock_tools_folder(&root);
    }
    root
}

static LOCKED_TOOLS: parking_lot::Mutex<Vec<PathBuf>> = parking_lot::Mutex::new(Vec::new());

// Returns the player the mods folders are locked for, or nothing when the launcher does not run as administrator.
fn locked_for() -> Option<&'static str> {
    use crate::backend::system::platform;
    platform::session_sid().filter(|_| platform::is_elevated())
}

// Gives a chosen mod tools folder the mods folder's lock once per run, since the loader in it runs as administrator.
pub(crate) fn lock_tools_folder(root: &Path) {
    let Some(sid) = locked_for() else {
        return;
    };
    let mut locked = LOCKED_TOOLS.lock();
    if locked.iter().any(|done| done == root) || !root.is_dir() {
        return;
    }
    match fs_util::lock_dir(root, &fs_util::Lock::runnable_by(sid)) {
        Ok(true) => log::info!("mods: the tools folder {} is now writable by administrators only", root.display()),
        Ok(false) => {}
        Err(e) => log::warn!("mods: the tools folder could not be locked: {e}"),
    }
    locked.push(root.to_path_buf());
}

// ------------ The Player's Mods Folders ------------
// Mods live in the player's own folder, with a link in the locked mod tools. Tools in a chosen folder keep their Mods,
// which the player may change; a locked folder inside means it is never empty, so it can't become a link elsewhere.

const KEEPER: &str = ".peebify";

const NEW_LINK: &str = ".peebify-link";

const NOT_LENT: &str = "Windows blocked the change to your mods folder, restart Peebify and try again";

static HANDING: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

// Tells whether a Mods folder lies outside the locked mod tools, so it only changes with the player's own rights.
pub(super) fn is_players(mods_dir: &Path) -> bool {
    let in_data = host::user_data_dir().is_some_and(|data| mods_dir.starts_with(data));
    let in_tools = || LOCKED_TOOLS.lock().iter().any(|root| mods_dir.starts_with(root));
    fs_util::is_link(mods_dir) || !(in_data || in_tools())
}

// Runs a change in a Mods folder with the player's rights when it is theirs, else with the launcher's own.
pub(super) fn as_player<T, E: From<String>>(mods_dir: &Path, job: impl FnOnce() -> Result<T, E>) -> Result<T, E> {
    if !is_players(mods_dir) {
        return job();
    }
    crate::backend::system::platform::as_desktop_user(job).unwrap_or_else(|| Err(E::from(NOT_LENT.to_string())))
}

// Makes sure a game's Mods folder exists and is the player's to change, moving it to their own folder when it can.
pub(super) fn ready_mods_dir(root: &Path, variant: &str) -> Result<PathBuf, String> {
    let _one = HANDING.lock();
    if let Err(e) = move_mods_out(root, variant) {
        log::warn!("mods: the {variant} mods stay with the mod tools for now: {e}");
    }
    let mods_dir = xxmi::mods_dir(root, variant);
    as_player(&mods_dir, || std::fs::create_dir_all(&mods_dir).map_err(|e| e.to_string()))
        .map_err(|e| format!("Could not create the Mods folder: {e}"))?;
    if !is_players(&mods_dir) && !mods_dir.join(KEEPER).is_dir() {
        hand_over(&mods_dir, true);
    }
    Ok(mods_dir)
}

// Lets the player change a Mods folder kept with the mod tools and every mod in it that is still locked.
pub(super) fn give_mods(mods_dir: &Path) {
    let _one = HANDING.lock();
    if !is_players(mods_dir) {
        hand_over(mods_dir, true);
    }
}

// Lets the player change a folder of theirs that Peebify filled, once it has nothing left to write in it.
pub(super) fn give_mod(folder: &Path) {
    let _one = HANDING.lock();
    hand_over(folder, false);
}

// Returns where a loader's mods live in the player's own folder, or nothing when its tools are in a chosen folder.
fn own_mods_dir(root: &Path, variant: &str) -> Option<PathBuf> {
    let own = host::own_dir()?;
    let has_variant = |id: &&&str| game_profiles::mod_variant(game_profiles::profile(id)) == Some(variant);
    let game = game_profiles::GAME_IDS.iter().find(has_variant)?;
    let folder = crate::backend::overlay::capture::game_folder(game);
    (root == xxmi::default_root(&host::user_data_dir()?)).then(|| own.join(folder).join(xxmi::MODS_FOLDER))
}

// Moves a game's mods out of the locked mod tools to the player's own folder, unless they are there already.
fn move_mods_out(root: &Path, variant: &str) -> Result<(), String> {
    let (Some(home), Some(sid)) = (own_mods_dir(root, variant), locked_for()) else {
        return Ok(());
    };
    let tools = xxmi::variant_dir(root, variant);
    let inside = tools.join(xxmi::MODS_FOLDER);
    if fs_util::is_link(&inside) {
        return Ok(());
    }
    std::fs::create_dir_all(&tools).map_err(|e| e.to_string())?;
    let change = fs_util::Handover::new(&fs_util::Lock::runnable_by(sid), &fs_util::Lock::changeable_by(sid))?;
    if inside.is_dir() {
        let _ = std::fs::remove_dir(inside.join(KEEPER));
        change.give_root(&inside)?;
        give_own_mods(&inside, fs_util::Lock::runnable_by(sid), fs_util::Lock::changeable_by(sid))?;
    }
    swap_for_link(&inside, &home, |home, link| std::os::windows::fs::symlink_dir(home, link))?;
    log::info!("mods: the {variant} mods now live in {}", home.display());
    move_kept_copies(&tools, home.parent().unwrap_or(&home), &change);
    Ok(())
}

// Moves a Mods folder to its new place and puts a link to it where it was, changing nothing when either can't be done.
fn swap_for_link(
    inside: &Path,
    home: &Path,
    make_link: impl Fn(&Path, &Path) -> std::io::Result<()>,
) -> Result<(), String> {
    let link = inside.with_file_name(NEW_LINK);
    let _ = std::fs::remove_dir(&link);
    make_link(home, &link).map_err(|e| format!("the link to {} could not be made: {e}", home.display()))?;
    let _library = LIBRARY_LOCK.lock();
    let moved = if inside.is_dir() {
        host::move_to_player(inside, home)
    } else {
        as_player(home, || std::fs::create_dir_all(home).map_err(|e| e.to_string()))
    };
    let linked = moved.and_then(|()| std::fs::rename(&link, inside).map_err(|e| e.to_string()));
    if linked.is_err() {
        let _ = std::fs::remove_dir(&link);
    }
    linked
}

// Moves the copies recent mod updates kept to where the mods went, leaving one that can't move for the weekly sweep.
fn move_kept_copies(tools: &Path, holder: &Path, change: &fs_util::Handover) {
    for entry in std::fs::read_dir(tools).into_iter().flatten().flatten() {
        let (path, name) = (entry.path(), entry.file_name());
        if !name.to_string_lossy().starts_with(KEPT_PREFIX) {
            continue;
        }
        let moved = change.give(&path).and_then(|_| host::move_to_player(&path, &holder.join(name)));
        if let Err(e) = moved {
            log::warn!("mods: a copy an update kept stays with the mod tools: {e}");
        }
    }
}

// Hands a whole Mods folder or one mod in it to the player when the launcher runs as administrator, logging the result.
fn hand_over(dir: &Path, whole: bool) {
    let Some(sid) = locked_for() else {
        return;
    };
    let (keeper, from, to) =
        (fs_util::Lock::readable_by(sid), fs_util::Lock::runnable_by(sid), fs_util::Lock::changeable_by(sid));
    let given = if whole {
        give_mods_dir(dir, &keeper, &from, &to).and_then(|given| Ok(given + give_own_mods(dir, from, to)?))
    } else {
        fs_util::Handover::new(&from, &to).and_then(|change| change.give(dir))
    };
    match given {
        Ok(0) => {}
        Ok(count) => log::info!("mods: the player can now change {} ({count} files and folders)", dir.display()),
        Err(e) => log::warn!("mods: the player can't change all of {} yet: {e}", dir.display()),
    }
}

// Hands over the mods the player moved in by hand and still owns, as the player, who could change them midway.
fn give_own_mods(mods_dir: &Path, from: fs_util::Lock, to: fs_util::Lock) -> Result<usize, String> {
    let give = || fs_util::Handover::new(&from.unowned(), &to.unowned())?.give_inside(mods_dir);
    crate::backend::system::platform::as_desktop_user(give).unwrap_or(Ok(0))
}

// Puts the locked keeper in a real Mods folder, then changes the lock of the folder and all in it that is still locked.
fn give_mods_dir(
    mods_dir: &Path,
    keeper: &fs_util::Lock,
    from: &fs_util::Lock,
    to: &fs_util::Lock,
) -> Result<usize, String> {
    if fs_util::is_link(mods_dir) {
        return Ok(0);
    }
    let kept = mods_dir.join(KEEPER);
    fs_util::lock_dir(&kept, keeper)?;
    crate::backend::overlay::capture::hide_dir(&kept);
    fs_util::Handover::new(from, to)?.give_root(mods_dir)
}

// Makes a new mod folder, locked while Peebify fills it with its own rights so nothing can lead its files elsewhere.
fn create_mod_folder(dir: &Path) -> std::io::Result<()> {
    match locked_for().filter(|_| !dir.parent().is_some_and(is_players)) {
        Some(sid) => fs_util::create_locked(dir, &fs_util::Lock::runnable_by(sid)),
        None => std::fs::create_dir(dir),
    }
}

// ------------ Mod Switches ------------
// Whether mods are on for the launcher and a game, and what a game's mods need.

// Tells whether the master mod support switch is on.
pub fn master_enabled(app: &App) -> bool {
    app.backend().config.get("behavior.modsEnabled") == Value::Bool(true)
}

// Tells whether the player wants mods in a game: it can take them, and the master and game switches are on.
pub fn wanted_for(app: &App, profile_id: &str, profile: &GameProfile) -> bool {
    let per_game = app.backend().config.get(&format!("games.{profile_id}.modsEnabled")) == Value::Bool(true);
    game_profiles::mod_config(profile).is_some() && master_enabled(app) && per_game
}

// Tells whether mods will load for a game: master switch, game switch and its loader all present.
pub fn active_for(app: &App, profile_id: &str, profile: &GameProfile) -> bool {
    let (Some(kind), Some(variant)) = (game_profiles::mod_kind(profile), game_profiles::mod_variant(profile)) else {
        return false;
    };
    let per_game = app.backend().config.get(&format!("games.{profile_id}.modsEnabled")) == Value::Bool(true);
    let tools = kind == game_profiles::ModKind::Pak || xxmi::variant_installed(&toolchain_root(app), variant);
    active_decision(kind, master_enabled(app), per_game, tools)
}

// Returns the config key that keeps a game's DX11 notice off for good once the player asked for that.
pub(crate) fn dx11_notice_key(game_id: &str) -> String {
    format!("games.{game_id}.dx11NoticeOff")
}

// Tells whether a game's mods are on: both switches on, and XXMI's tools installed unless it takes pak mods.
fn active_decision(kind: game_profiles::ModKind, master: bool, per_game: bool, tools_installed: bool) -> bool {
    master && per_game && (kind == game_profiles::ModKind::Pak || tools_installed)
}

// Tells whether the game takes Unreal pak mods placed in its own folder instead of XXMI's loader.
pub(crate) fn takes_paks(profile: &GameProfile) -> bool {
    game_profiles::mod_kind(profile) == Some(game_profiles::ModKind::Pak)
}

// ------------ Pak Mods In The Game ------------
// A pak game's mods reach its folder only here: mirrored before each launch and when a mods switch turns on, removed
// when one turns off.

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum PakStep {
    Sync,
    Clear,
}

// Returns what a pak game's folder needs: its mods mirrored while they are on, removed while off.
fn pak_step(active: bool) -> PakStep {
    if active {
        PakStep::Sync
    } else {
        PakStep::Clear
    }
}

// Returns the event that tells a failed pak step: mods not loaded after a failed copy, still in after a failed clear.
pub(crate) fn pak_failure_event(step: PakStep, game_id: &str, error: &str) -> (&'static str, Value) {
    match step {
        PakStep::Sync => ("mods-load-failed", json!({ "gameId": game_id, "error": error })),
        PakStep::Clear => ("mods-notice", json!({ "gameId": game_id, "kind": "stillIn" })),
    }
}

// Lists every game that takes pak mods.
pub(crate) fn pak_games() -> Vec<String> {
    game_profiles::GAME_IDS
        .iter()
        .filter(|id| takes_paks(game_profiles::profile(id)))
        .map(|id| id.to_string())
        .collect()
}

// Mirrors enabled mods or clears the mirror and returns the number of staged pak files.
pub(crate) async fn tidy_pak_mods(app: &App, game_id: &str, install_root: &Path) -> Result<usize, (PakStep, String)> {
    let profile = game_profiles::profile(game_id);
    let Some(target) = paks::target_for(profile, install_root) else {
        return Ok(0);
    };
    let _placing = files::lock_installs(game_id).await;
    let mods_dir = game_profiles::mod_variant(profile)
        .filter(|_| active_for(app, game_id, profile))
        .map(|variant| xxmi::mods_dir(&toolchain_root(app), variant));
    let step = pak_step(mods_dir.is_some());
    let shown = target.clone();
    let done = host::spawn_blocking(move || match mods_dir {
        Some(source) => paks::sync(&source, &target).map(Some),
        None => paks::clear(&target).map(|_| None),
    })
    .await
    .map_err(|e| (step, e.to_string()))?;
    match done {
        Ok(Some(synced)) => {
            let paks::Synced { packages, linked, copied, kept, removed } = synced;
            log::info!(
                "mods: {game_id} staged {packages} paks in {} \
                 ({linked} linked, {copied} copied, {kept} kept, {removed} removed)",
                shown.display()
            );
            Ok(packages)
        }
        Ok(None) => Ok(0),
        Err(e) if step == PakStep::Sync => {
            Err((step, format!("Peebify could not put its mods in {}: {e}", shown.display())))
        }
        Err(e) => Err((step, format!("Peebify could not take its mods out of {}: {e}", shown.display()))),
    }
}

// Brings each installed pak game's folder in line with its mods switches, in the background.
pub(crate) fn refresh_pak_mods(app: &App, game_ids: Vec<String>) {
    let app = app.clone();
    host::spawn(async move {
        for game_id in game_ids {
            let profile = game_profiles::profile(&game_id);
            if app.backend().config.get(&format!("games.{game_id}.gamePath")).as_str().is_none_or(str::is_empty) {
                continue;
            }
            let Some(root) = app.backend().game.resolve_install_root(&game_id, profile).await else {
                continue;
            };
            match tidy_pak_mods(&app, &game_id, &root).await {
                Err((PakStep::Clear, e)) => {
                    log::warn!("mods: {e}");
                    let (channel, payload) = pak_failure_event(PakStep::Clear, &game_id, &e);
                    let _ = app.emit(channel, payload);
                }
                Err((PakStep::Sync, e)) => {
                    log::warn!("mods: {e}");
                    let payload = json!({ "gameId": game_id, "kind": "pakSyncFailed", "message": e });
                    let _ = app.emit("mods-notice", payload);
                }
                Ok(_) => {}
            }
        }
    });
}

// ------------ After A Game Update ------------
// A game update can break mods, so the loader's updater and the GameBanana check run right away, and the next modded
// launch tells once that some mods may need updates.

const NOTICE_AFTER_UPDATE: &str = "modsNoticeAfterUpdate";

// Wakes the mod loader's updater and the GameBanana check for a modded game that was just updated.
pub(crate) fn after_game_update(app: &App, game_id: &str) {
    if !wanted_for(app, game_id, game_profiles::profile(game_id)) {
        return;
    }
    log::info!("mods: {game_id} was updated, so the mod tools and its GameBanana mods are checked now.");
    let key = format!("games.{game_id}.{NOTICE_AFTER_UPDATE}");
    crate::backend::system::config::set_config_value(app, &key, json!(true));
    if !takes_paks(game_profiles::profile(game_id)) {
        xxmi_tools::check_now();
    }
    let (app, game_id) = (app.clone(), game_id.to_string());
    host::spawn(async move {
        if let Err(e) = gamebanana::check_updates(&app, Some(game_id.clone()), true).await {
            log::info!("mods: the GameBanana check after {game_id}'s update failed: {e}");
        }
    });
}

// Tells once, at the first modded launch after the game was updated, that a notice is due.
pub(crate) fn take_update_notice(app: &App, game_id: &str) -> bool {
    let key = format!("games.{game_id}.{NOTICE_AFTER_UPDATE}");
    if app.backend().config.get(&key) != Value::Bool(true) {
        return false;
    }
    crate::backend::system::config::set_config_value(app, &key, json!(false));
    true
}

// Returns the mod loader variant a game uses, or an error saying the game has no mod loader.
pub(crate) fn variant_for(profile: &GameProfile) -> Result<String, String> {
    game_profiles::mod_variant(profile).map(str::to_string).ok_or_else(|| {
        format!("Peebify has no mod loader for {}, so it can't use mods.", game_profiles::display_name(profile))
    })
}

// Tells whether a mod folder name starts with the DISABLED mark, in any letter case.
pub(crate) fn is_disabled_folder(name: &str) -> bool {
    name.get(..DISABLED_MARK.len()).is_some_and(|p| p.eq_ignore_ascii_case(DISABLED_MARK))
}

// Returns the name a mod folder shows, without its DISABLED mark and the separators after it.
pub(crate) fn display_name_of(folder: &str) -> &str {
    if is_disabled_folder(folder) {
        folder[DISABLED_MARK.len()..].trim_start_matches([' ', '_', '-'])
    } else {
        folder
    }
}

// Returns the folder name that disables a mod with the given shown name.
fn disabled_name(display: &str) -> String {
    format!("{DISABLED_PREFIX}{display}")
}

// Returns a stable mod id made from the game and the mod's shown name, ignoring letter case.
fn derived_mod_id(game_id: &str, display: &str) -> String {
    let mut hasher = ring::digest::Context::new(&ring::digest::SHA256);
    hasher.update(game_id.to_lowercase().as_bytes());
    hasher.update(&[0u8]);
    hasher.update(display.to_lowercase().as_bytes());
    let digest = hasher.finish();
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest.as_ref()[..16]);
    uuid::Builder::from_sha1_bytes(bytes).into_uuid().to_string()
}

// Returns a fresh mod id for a folder, varied by the attempt number when an id is already taken.
fn folder_mod_id(game_id: &str, folder: &str, attempt: u32) -> String {
    derived_mod_id(game_id, &format!("\u{0}folder\u{0}{folder}\u{0}{attempt}"))
}

// Returns the mod id saved in a mod's library entry, or nothing when it has none.
fn stored_mod_id(meta: Option<&Value>) -> Option<&str> {
    meta.and_then(|m| m.get("modId")).and_then(Value::as_str).filter(|s| !s.is_empty())
}

// Returns a mod's saved id, or the id derived from its shown name when none is saved.
pub(crate) fn mod_id_of(game_id: &str, folder: &str, meta: Option<&Value>) -> String {
    stored_mod_id(meta).map(str::to_string).unwrap_or_else(|| derived_mod_id(game_id, display_name_of(folder)))
}

// Returns a folder name safe for Windows, falling back to Mod when nothing usable is left.
fn sanitize_folder_name(name: &str) -> String {
    let safe = crate::backend::system::fs_util::sanitize_folder_name(name);
    if safe.is_empty() {
        "Mod".to_string()
    } else {
        safe
    }
}

// Creates and returns a new mod folder named like the wanted one, numbered when the name is taken.
fn claim_folder(mods_dir: &Path, desired: &str) -> Result<String, String> {
    let shown: std::collections::HashSet<String> = std::fs::read_dir(mods_dir)
        .map(|entries| {
            entries.flatten().map(|e| display_name_of(&e.file_name().to_string_lossy()).to_lowercase()).collect()
        })
        .unwrap_or_default();
    let taken = |name: &str| {
        mods_dir.join(name).exists()
            || mods_dir.join(disabled_name(name)).exists()
            || shown.contains(&display_name_of(name).to_lowercase())
    };
    let candidates = std::iter::once(desired.to_string())
        .chain((2..1000).map(|n| format!("{desired} ({n})")))
        .chain(std::iter::once(format!("{desired} ({})", jiff::Timestamp::now().as_second())));
    for candidate in candidates {
        if taken(&candidate) {
            continue;
        }
        match create_mod_folder(&mods_dir.join(&candidate)) {
            Ok(()) => return Ok(candidate),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("Could not create the folder for {candidate}: {e}")),
        }
    }
    Err(format!("There's no free folder name left for {desired}."))
}

// Returns the path of the mod library file.
fn library_path(app: &App) -> PathBuf {
    mods_root(app).join(LIBRARY_FILE)
}

// Returns the normalized tools folder path that the library records each game's entries against.
fn library_root_key(app: &App) -> String {
    fs_util::normalize_path(&toolchain_root(app).to_string_lossy())
}

// Reads the library and points it at the current tools folder, telling whether that changed it.
fn load_claimed_library(app: &App) -> Result<(Value, bool), String> {
    let mut library = crate::backend::system::fs_util::read_kept_json_store(&library_path(app))
        .map(|stored| stored.filter(Value::is_object).unwrap_or_else(|| json!({})))?;
    let claimed = claim_root(&mut library, &library_root_key(app));
    Ok((library, claimed))
}

// Reads the mod library, already matched to the current tools folder.
pub(crate) fn load_library(app: &App) -> Result<Value, String> {
    load_claimed_library(app).map(|(library, _)| library)
}

// Reads the mod library, giving an empty one and a log line when it cannot be read.
pub(crate) fn read_library(app: &App) -> Value {
    load_library(app).unwrap_or_else(|e| {
        log::warn!("mods: {e}, so the mod library reads as empty");
        json!({})
    })
}

// Returns the object stored under a key, putting an empty object there when it is missing or not one.
fn object_at<'a>(map: &'a mut serde_json::Map<String, Value>, key: &str) -> &'a mut serde_json::Map<String, Value> {
    let slot = map.entry(key).or_insert_with(|| json!({}));
    if !slot.is_object() {
        *slot = json!({});
    }
    match slot {
        Value::Object(inner) => inner,
        _ => unreachable!("the slot was just made an object"),
    }
}

// Points every game's library entries at a tools folder, telling whether anything changed.
fn claim_root(library: &mut Value, root: &str) -> bool {
    let mut changed = false;
    for game_id in game_profiles::GAME_IDS {
        changed |= claim_game(library, game_id, root);
    }
    changed
}

// Moves a game's entries to a new tools folder, parking the old ones and restoring any parked there.
fn claim_game(library: &mut Value, game_id: &str, root: &str) -> bool {
    let Some(top) = library.as_object_mut() else {
        return false;
    };
    let roots = object_at(top, ROOTS_KEY);
    let recorded = roots.get(game_id).and_then(Value::as_str).map(str::to_string);
    if recorded.as_deref() == Some(root) {
        return false;
    }
    roots.insert(game_id.to_string(), json!(root));
    let Some(recorded) = recorded else {
        return true;
    };

    let outgoing = top.remove(game_id).filter(|entries| entries.as_object().is_some_and(|m| !m.is_empty()));
    let parked_games = object_at(top, PARKED_KEY);
    let parked = object_at(parked_games, game_id);
    let incoming = parked.remove(root).filter(Value::is_object);
    if let Some(outgoing) = outgoing {
        parked.insert(recorded.clone(), outgoing);
    }
    if parked.is_empty() {
        parked_games.remove(game_id);
    }
    if parked_games.is_empty() {
        top.remove(PARKED_KEY);
    }
    if let Some(incoming) = incoming {
        top.insert(game_id.to_string(), incoming);
    }
    log::info!("mods: the {game_id} library now follows {root} (was {recorded})");
    true
}

// Saves the library once it has been matched to a new tools folder, logging any failure.
fn pin_library_root(app: &App) {
    let _guard = LIBRARY_LOCK.lock();
    match load_claimed_library(app) {
        Ok((library, true)) => {
            if let Err(e) = write_library(app, &library) {
                log::warn!("mods: could not record the library's tools folder: {e}");
            }
        }
        Ok((_, false)) => {}
        Err(e) => log::warn!("mods: could not record the library's tools folder: {e}"),
    }
}

pub(crate) static LIBRARY_LOCK: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

// Writes the mod library file safely and clears the list of mods whose sizing failed.
pub(crate) fn write_library(app: &App, library: &Value) -> Result<(), String> {
    let body = serde_json::to_string_pretty(library).map_err(|e| e.to_string())?;
    crate::backend::system::fs_util::write_atomic(&mods_root(app).join(LIBRARY_FILE), body.as_bytes())?;
    SIZING_FAILED.lock().clear();
    Ok(())
}

// Takes the library lock and applies an edit, saving only when the edit reports a change.
fn update_library(app: &App, what: &str, edit: impl FnOnce(&mut Value) -> bool) {
    let _guard = LIBRARY_LOCK.lock();
    update_library_locked(app, what, edit);
}

// Applies an edit to the library for a caller already holding the lock, logging any failure.
fn update_library_locked(app: &App, what: &str, edit: impl FnOnce(&mut Value) -> bool) {
    let mut library = match load_library(app) {
        Ok(library) => library,
        Err(e) => {
            log::warn!("mods: could not {what}: {e}");
            return;
        }
    };
    if edit(&mut library) {
        if let Err(e) = write_library(app, &library) {
            log::warn!("mods: could not {what}: {e}");
        }
    }
}

// Saves the library entry for one mod folder, replacing whatever was there.
fn record_metadata(app: &App, game_id: &str, folder: &str, meta: Value) {
    update_library(app, &format!("record metadata for {folder}"), |library| {
        if !library[game_id].is_object() {
            library[game_id] = json!({});
        }
        library[game_id][folder] = meta;
        true
    });
}

// Moves library entries to their new folder names after mods were renamed, under a held lock.
fn rename_metadata_locked(app: &App, game_id: &str, moves: &[Toggled]) {
    if moves.is_empty() {
        return;
    }
    update_library_locked(app, &format!("re-key metadata for {game_id}"), |library| {
        let Some(map) = library[game_id].as_object_mut() else {
            return false;
        };
        let mut changed = false;
        for m in moves {
            if let Some(entry) = map.remove(&m.from) {
                map.insert(m.to.clone(), entry);
                changed = true;
            }
        }
        changed
    });
}

// Removes the library entry of one mod folder.
fn forget_metadata(app: &App, game_id: &str, folder: &str) {
    update_library(app, &format!("forget the metadata of {folder}"), |library| {
        library[game_id].as_object_mut().is_some_and(|map| map.remove(folder).is_some())
    });
}

const THUMBNAIL_CHECKED_KEY: &str = "thumbnailCheckedAt";

const THUMBNAIL_RECHECK_SECS: i64 = 7 * 24 * 60 * 60;

// Lists the GameBanana mods of a game that still need a preview image looked up.
pub(super) fn mods_missing_thumbnails(app: &App, game_id: &str) -> Vec<(String, u64)> {
    missing_thumbnails_in(&read_library(app), game_id, jiff::Timestamp::now().as_second())
}

const NEW_KEY: &str = "isNew";

const INSTALLED_KEY: &str = "installedAt";

const ADDED_KEY: &str = "addedAt";

// Finds GameBanana mods without a preview that weren't checked within the last week.
fn missing_thumbnails_in(library: &Value, game_id: &str, now: i64) -> Vec<(String, u64)> {
    let Some(map) = library[game_id].as_object() else {
        return Vec::new();
    };
    map.iter()
        .filter_map(|(folder, meta)| {
            let has_thumbnail =
                meta.get("thumbnailUrl").and_then(Value::as_str).map(|s| !s.is_empty()).unwrap_or(false);
            if has_thumbnail {
                return None;
            }
            let checked_recently = meta
                .get(THUMBNAIL_CHECKED_KEY)
                .and_then(Value::as_i64)
                .is_some_and(|at| (0..THUMBNAIL_RECHECK_SECS).contains(&now.saturating_sub(at)));
            if checked_recently {
                return None;
            }
            let source = meta.get("source")?;
            if source.get("kind").and_then(Value::as_str) != Some("gamebanana") {
                return None;
            }
            let mod_id = source.get("gbModId").and_then(Value::as_u64)?;
            Some((folder.clone(), mod_id))
        })
        .collect()
}

// Saves looked-up preview images for a game's mods, noting the time for mods that have none.
pub(super) fn set_mod_thumbnails(app: &App, game_id: &str, thumbnails: &[(String, Option<String>)]) {
    if thumbnails.is_empty() {
        return;
    }
    update_library(app, &format!("save the thumbnails for {game_id}"), |library| {
        apply_thumbnails(library, game_id, thumbnails, jiff::Timestamp::now().as_second())
    });
}

// Writes found preview links into the library and stamps the check time for those not found.
fn apply_thumbnails(library: &mut Value, game_id: &str, thumbnails: &[(String, Option<String>)], now: i64) -> bool {
    let Some(map) = library[game_id].as_object_mut() else {
        return false;
    };
    let mut changed = false;
    for (folder, url) in thumbnails {
        let Some(entry) = map.get_mut(folder).and_then(Value::as_object_mut) else {
            continue;
        };
        match url {
            Some(url) => {
                entry.insert("thumbnailUrl".to_string(), json!(url));
                entry.remove(THUMBNAIL_CHECKED_KEY);
            }
            None => {
                entry.insert(THUMBNAIL_CHECKED_KEY.to_string(), json!(now));
            }
        }
        changed = true;
    }
    changed
}

// Returns the saved size of a mod from its library entry, if known.
fn size_of_meta(meta: Option<&Value>) -> Option<u64> {
    meta?.get("sizeBytes")?.as_u64()
}

// Returns the picture a mod shows: its GameBanana preview, else a preview file found in its folder.
fn thumbnail_of(mods_dir: &Path, folder: &str, meta: Option<&Value>) -> Option<String> {
    let linked = meta.and_then(|m| m.get("thumbnailUrl")).and_then(Value::as_str).filter(|url| !url.is_empty());
    if let Some(url) = linked {
        return Some(url.to_string());
    }
    let file = meta.and_then(|m| m.get(PREVIEW_KEY)).and_then(Value::as_str).filter(|name| is_preview_name(name));
    file.map(|name| mods_dir.join(folder).join(name).to_string_lossy().into_owned())
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ModSourceKind {
    #[default]
    Archive,
    Gamebanana,
    Manual,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ModSource {
    pub kind: ModSourceKind,
    pub gb_mod_id: Option<f64>,
    pub gb_file_id: Option<f64>,
    pub version: Option<String>,
    pub thumbnail_url: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RabbitFx {
    pub uses: bool,
    pub has: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ModEntry {
    pub mod_id: String,
    pub folder_name: String,
    pub name: String,
    pub enabled: bool,
    pub is_new: bool,
    pub added_at: i64,
    pub updated_at: i64,
    pub size_bytes: Option<f64>,
    pub source: ModSource,
    pub version: Option<String>,
    pub thumbnail_url: Option<String>,
    pub keys: Vec<String>,
    pub rabbitfx: Option<RabbitFx>,
}

// Reads where a mod came from out of its library record, a manual mod when it has none.
fn source_of(source: Option<&Value>) -> ModSource {
    let Some(source) = source else {
        return ModSource { kind: ModSourceKind::Manual, ..ModSource::default() };
    };
    let text = |key: &str| source.get(key).and_then(Value::as_str).map(str::to_string);
    ModSource {
        kind: match source.get("kind").and_then(Value::as_str) {
            Some("gamebanana") => ModSourceKind::Gamebanana,
            Some("manual") => ModSourceKind::Manual,
            _ => ModSourceKind::Archive,
        },
        gb_mod_id: source.get("gbModId").and_then(Value::as_f64),
        gb_file_id: source.get("gbFileId").and_then(Value::as_f64),
        version: text("version"),
        thumbnail_url: text("thumbnailUrl"),
    }
}

// Builds what the Mods page shows for one mod, filling gaps with the folder's name and time and a manual source.
fn mod_entry_of(game_id: &str, folder: &str, meta: Option<&Value>, mods_dir: &Path, stamp: i64) -> ModEntry {
    let text = |key: &str| meta.and_then(|m| m.get(key)).and_then(Value::as_str).map(str::to_string);
    let time = |key: &str| Some(text(key)?.parse::<jiff::Timestamp>().ok()?.as_millisecond());
    let installed_at = time(INSTALLED_KEY);
    let keys = meta.and_then(|m| m.get(KEYS_KEY)).and_then(Value::as_array).into_iter().flatten();
    let found = |key: &str| meta?.get(RABBITFX)?.get(key)?.as_bool();
    ModEntry {
        mod_id: mod_id_of(game_id, folder, meta),
        folder_name: folder.to_string(),
        name: text("name").unwrap_or_else(|| display_name_of(folder).to_string()),
        enabled: !is_disabled_folder(folder),
        is_new: meta.is_some_and(|m| m[NEW_KEY] == true) && size_of_meta(meta).is_some_and(|size| size > 0),
        added_at: time(ADDED_KEY).or(installed_at).unwrap_or(stamp),
        updated_at: installed_at.map_or(stamp, |at| at.max(stamp)),
        size_bytes: size_of_meta(meta).map(|size| size as f64),
        source: source_of(meta.and_then(|m| m.get("source"))),
        version: text("version"),
        thumbnail_url: thumbnail_of(mods_dir, folder, meta),
        keys: keys.filter_map(Value::as_str).map(str::to_string).collect(),
        rabbitfx: found("uses").zip(found("has")).map(|(uses, has)| RabbitFx { uses, has }),
    }
}

// ------------ Mod Loader and Mod List Commands ------------
// The commands behind the Mods page: mod loader status, installing and removing the loader, the master and
// per-game switches, listing mods and importing an archive.

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ModSupportedGame {
    pub id: String,
    pub variant: String,
    pub kind: String,
    pub game_banana_id: Option<f64>,
    pub installed: bool,
    pub enabled: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ModsStatus {
    pub master_enabled: bool,
    pub game_enabled: bool,
    pub game_id: String,
    pub supports_mods: bool,
    pub experimental: bool,
    pub staging_only: bool,
    pub forces_dx11: bool,
    pub loaded_in_game: bool,
    pub variant: Option<String>,
    pub kind: String,
    pub toolchain_installed: bool,
    pub toolchain_path: String,
    pub mods_path: String,
    pub is_default: bool,
    pub versions: HashMap<String, String>,
    pub tools_installing: bool,
    pub tools_failed: bool,
    pub progress_running: Option<bool>,
    pub supported_games: Vec<ModSupportedGame>,
    pub game_settings: Vec<game_settings::ModGameSetting>,
    pub previous_version: Option<String>,
    pub rabbitfx_page: Option<i64>,
}

impl Default for ModsStatus {
    // Returns the status of a game without mod support, with the default mods folder.
    fn default() -> ModsStatus {
        ModsStatus {
            master_enabled: false,
            game_enabled: false,
            game_id: String::new(),
            supports_mods: false,
            experimental: false,
            staging_only: false,
            forces_dx11: false,
            loaded_in_game: false,
            variant: None,
            kind: String::new(),
            toolchain_installed: false,
            toolchain_path: String::new(),
            mods_path: String::new(),
            is_default: true,
            versions: HashMap::new(),
            tools_installing: false,
            tools_failed: false,
            progress_running: None,
            supported_games: Vec::new(),
            game_settings: Vec::new(),
            previous_version: None,
            rabbitfx_page: None,
        }
    }
}

impl ModsStatus {
    // Tells whether Peebify manages pak files for the game.
    pub fn takes_paks(&self) -> bool {
        self.kind == "pak"
    }

    // Tells whether a launch would load the game's mods as things stand: they are on and their tools are in place.
    pub fn loads_mods(&self) -> bool {
        self.game_enabled && self.toolchain_installed
    }
}

// Returns the named game's profile or the active game's, giving the refusal's message for an unknown game.
pub(crate) fn game_profile(app: &App, game_id: Option<&str>) -> Result<&'static GameProfile, String> {
    resolve_profile(app, game_id).map_err(|refusal| refusal["error"].as_str().unwrap_or_default().to_string())
}

// Returns the word for how a game takes mods: pak files in its folder or XXMI's loader.
fn kind_word(profile: &GameProfile) -> String {
    if takes_paks(profile) { "pak" } else { "xxmi" }.to_string()
}

// Tells whether a copy of RabbitFX lies switched on straight in the Mods folder, where only the loader sees it.
fn has_loose_rabbitfx(mods_dir: &Path) -> bool {
    let mut files = Vec::new();
    game_settings::ini_files(mods_dir, 0, &mut files);
    files.iter().filter_map(|path| std::fs::read(path).ok()).any(|bytes| {
        game_settings::namespace_of(&String::from_utf8_lossy(&bytes)).as_deref() == Some(RABBITFX)
    })
}

// Returns mod loader status for a game: switches, installed tools, versions and supported games.
pub(crate) async fn mods_status(app: &App, game_id: Option<String>) -> Result<ModsStatus, String> {
    let profile = game_profile(app, game_id.as_deref())?;
    let profile_id = game_profiles::profile_id(profile).to_string();
    let root = toolchain_root(app);
    let versions = xxmi::installed_versions(&root);

    let config = &app.backend().config;
    let visible = config.get("library.visible");
    let supported = game_profiles::GAME_IDS
        .iter()
        .filter(|id| game_profiles::listed(id, &visible))
        .filter_map(|id| {
            let p = game_profiles::profile(id);
            let variant = game_profiles::mod_variant(p)?;
            Some(ModSupportedGame {
                id: id.to_string(),
                variant: variant.to_string(),
                kind: kind_word(p),
                game_banana_id: game_profiles::mod_gamebanana_id(p).map(|id| id as f64),
                installed: takes_paks(p) || xxmi::variant_installed(&root, variant),
                enabled: config.get(&format!("games.{id}.modsEnabled")) == Value::Bool(true),
            })
        })
        .collect();

    let variant = game_profiles::mod_variant(profile);
    let installed = takes_paks(profile) || variant.is_some_and(|v| xxmi::variant_installed(&root, v));
    let default_root = xxmi::default_root(&app.backend().user_data);
    let loose = variant.is_some_and(|v| has_loose_rabbitfx(&xxmi::mods_dir(&root, v)));
    let is_default = fs_util::same_path(&root.to_string_lossy(), &default_root.to_string_lossy());
    let shown = variant.filter(|_| is_default).map_or_else(|| root.clone(), |v| xxmi::mods_dir(&root, v));

    Ok(ModsStatus {
        master_enabled: master_enabled(app),
        game_enabled: wanted_for(app, &profile_id, profile),
        supports_mods: game_profiles::mod_config(profile).is_some(),
        experimental: game_profiles::mod_is_experimental(profile),
        staging_only: game_profiles::mod_staging_only(profile),
        forces_dx11: !game_profiles::mod_force_dx11_args(profile).is_empty(),
        loaded_in_game: xxmi::loaded_in_game(&profile_id),
        game_settings: game_settings::status(profile, config, &profile_id),
        variant: variant.map(str::to_string),
        kind: kind_word(profile),
        toolchain_installed: installed,
        toolchain_path: root.to_string_lossy().into_owned(),
        mods_path: shown.to_string_lossy().into_owned(),
        is_default,
        versions: versions.into_iter().collect(),
        previous_version: variant.and_then(|v| xxmi_tools::previous_version(&root, v)),
        rabbitfx_page: game_profiles::mod_rabbitfx_page(profile).filter(|_| !loose).map(|id| id as i64),
        tools_installing: xxmi_tools::installing(),
        tools_failed: xxmi_tools::fetch_failed(),
        progress_running: Some(progress_running(&profile_id)),
        supported_games: supported,
        game_id: profile_id,
    })
}

// Turns mods on or off for one game and tells the shader service the settings changed.
pub(crate) async fn set_game_mods_enabled(app: &App, game_id: Option<String>, enabled: bool) -> Result<(), String> {
    let profile = game_profile(app, game_id.as_deref())?;
    let profile_id = game_profiles::profile_id(profile).to_string();
    if game_profiles::mod_config(profile).is_none() {
        return Err(format!("{} can't use mods.", game_profiles::display_name(profile)));
    }

    app.backend().config.set(&format!("games.{profile_id}.modsEnabled"), json!(enabled));
    app.backend().shaders.settings_changed();
    if takes_paks(profile) {
        refresh_pak_mods(app, vec![profile_id.clone()]);
    } else if enabled {
        xxmi_tools::check_now();
    }

    log::info!("mods: {} for {profile_id}", if enabled { "enabled" } else { "disabled" });
    Ok(())
}

// Scans a game's mods folder, updates the library to match and returns the mod list.
pub(crate) async fn list_mods(app: &App, game_id: Option<String>) -> Result<Vec<ModEntry>, String> {
    let profile = game_profile(app, game_id.as_deref())?;
    let profile_id = game_profiles::profile_id(profile).to_string();
    let Ok(variant) = variant_for(profile) else {
        return Ok(Vec::new());
    };

    let mods_dir = xxmi::mods_dir(&toolchain_root(app), &variant);
    let scanned = {
        let app = app.clone();
        let profile_id = profile_id.clone();
        let mods_dir = mods_dir.clone();
        host::spawn_blocking(move || -> Result<Scan, String> {
            let _guard = LIBRARY_LOCK.lock();
            let (mut library, claimed) = load_claimed_library(&app)?;
            let scan = scan_and_reconcile(&profile_id, &library_root_key(&app), &mods_dir, &mut library);
            if scan.changed || claimed {
                if let Err(e) = write_library(&app, &library) {
                    log::warn!("mods: could not reconcile the library for {profile_id}: {e}");
                }
            }
            Ok(scan)
        })
        .await
        .map_err(|e| e.to_string())
        .and_then(|scanned| scanned)
    };
    let scan = match scanned {
        Ok(scan) => scan,
        Err(e) => {
            log::warn!("mods: could not list the mods for {profile_id}: {e}");
            return Err(e);
        }
    };
    if let Some(e) = scan.unreadable {
        return Err(format!("Couldn't read the Mods folder at {}: {e}", mods_dir.display()));
    }
    if !scan.unmeasured.is_empty() {
        fill_sizes_in_background(app, &profile_id, mods_dir.clone(), scan.unmeasured);
    }
    Ok(scan.mods)
}

#[derive(Clone, Debug, PartialEq)]
pub enum Imported {
    Done { installed: Vec<String>, failed: Vec<String> },
    Cancelled,
}

// Imports mod archives into a game switched off and in no profile, asking for files when none were dropped on it.
pub(crate) async fn import_mod_archive(
    app: &App,
    game_id: Option<String>,
    paths: Option<Vec<String>>,
) -> Result<Imported, String> {
    if !master_enabled(app) {
        return Err("Turn on mod support first.".to_string());
    }
    let profile = game_profile(app, game_id.as_deref())?;
    let profile_id = game_profiles::profile_id(profile).to_string();
    let variant = variant_for(profile)?;

    let mut paths = paths.unwrap_or_default();
    let from_renderer = !paths.is_empty();

    if paths.is_empty() {
        paths = crate::backend::system::fs_util::dialog::pick_files(Pick {
            title: "Choose mod archives".into(),
            filters: &[("Mod archive", &["zip", "7z", "rar"])],
            ..Pick::default()
        })
        .await?;
        if paths.is_empty() {
            return Ok(Imported::Cancelled);
        }
    }

    let mut installed = Vec::new();
    let mut failures = Vec::new();
    let count = paths.len();
    let root = toolchain_root(app);
    let kept = [xxmi::mods_dir(&root, &variant), root, mods_root(app)];
    for (index, path) in paths.iter().enumerate() {
        let archive = PathBuf::from(path);
        let label = archive.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| path.clone());
        let archive = if from_renderer {
            match importable_path(path, &kept) {
                Ok(archive) => archive,
                Err(e) => {
                    log::warn!("mods: refused to import {path}: {e}");
                    failures.push(format!("{label}: {e}"));
                    continue;
                }
            }
        } else {
            archive
        };
        let message = format!("Importing {label} ({} of {count})…", index + 1);
        let from = index as f64 * 100.0 / count as f64;
        let to = (index + 1) as f64 * 100.0 / count as f64;
        publish_progress(app, &profile_id, &message, from.clamp(1.0, 99.0));
        let source = arrivals::archive_source(&archive, &label).await;
        match install_archive(
            app,
            &profile_id,
            &variant,
            &archive,
            source,
            ArchiveOptions { label: None, progress: Some((&message, from, to)), disabled: true, in_parts: None },
        )
        .await
        {
            Ok(names) => installed.extend(names),
            Err(e) => {
                log::warn!("mods: import of {label} failed: {e}");
                failures.push(format!("{label}: {e}"));
            }
        }
    }

    if installed.is_empty() {
        finish_progress(app, &profile_id, true);
        return Err(failures.join("; "));
    }
    finish_progress(app, &profile_id, false);
    if from_renderer {
        arrivals::mark_new(app, &profile_id, &installed);
    }
    notify_mods_changed(app, &profile_id);
    Ok(Imported::Done { installed, failed: failures })
}

// Tells whether a mod folder name is a single plain name Windows will keep as written.
fn is_valid_mod_folder(folder: &str) -> bool {
    !folder.is_empty()
        && !folder.contains(['/', '\\'])
        && !folder.contains("..")
        && !folder.contains(':')
        && folder != "."
        && !folder.ends_with(['.', ' '])
        && !folder.chars().any(|c| (c as u32) < 0x20 || matches!(c, '<' | '>' | '"' | '|' | '?' | '*'))
}

const IMPORT_EXTENSIONS: [&str; 3] = ["zip", "7z", "rar"];

// Checks that a path from the page is a zip, 7z or rar file or a plain folder on a local drive, apart from our own.
fn importable_path(path: &str, kept: &[PathBuf]) -> Result<PathBuf, String> {
    let archive = PathBuf::from(path);
    let local = matches!(
        archive.components().next(),
        Some(std::path::Component::Prefix(prefix))
            if matches!(prefix.kind(), std::path::Prefix::Disk(_))
    );
    if !local || !archive.is_absolute() {
        return Err("Only archives and folders on this PC's drives can be imported.".to_string());
    }
    let Ok(meta) = std::fs::symlink_metadata(&archive) else {
        return Err("That file or folder could not be found.".to_string());
    };
    if meta.is_dir() {
        if archive.parent().is_none() {
            return Err("A whole drive can't be imported as a mod.".to_string());
        }
        let plain = |path: &Path| {
            let path = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
            let text = path.to_string_lossy().trim_start_matches(r"\\?\").to_lowercase();
            format!("{}\\", text.trim_end_matches(['\\', '/']))
        };
        let folder = plain(&archive);
        let overlaps = |own: &PathBuf| {
            let own = plain(own);
            folder.starts_with(&own) || own.starts_with(&folder)
        };
        if kept.iter().any(overlaps) {
            return Err("That folder holds Peebify's own mod files, so it can't be imported.".to_string());
        }
        return Ok(archive);
    }
    let extension_ok = archive
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| IMPORT_EXTENSIONS.iter().any(|ok| e.eq_ignore_ascii_case(ok)));
    if !meta.is_file() || !extension_ok {
        return Err("Only .zip, .7z and .rar archives or mod folders can be imported.".to_string());
    }
    Ok(archive)
}

pub(super) struct Toggled {
    pub from: String,
    pub to: String,
}

pub(crate) struct ModView {
    pub mod_id: String,
    pub folder: String,
    pub enabled: bool,
}

// ------------ Scanning the Mods Folder ------------
// Reads what is actually on disk, matches it with the library file, fixes ids and renamed folders, and
// measures folder sizes in the background so the list shows up quickly.

pub(super) struct Scan {
    pub(super) mods: Vec<ModEntry>,
    pub(super) changed: bool,
    pub(super) unmeasured: Vec<(String, i64)>,
    pub(super) unreadable: Option<String>,
}

type Listing = (Vec<String>, bool, Option<String>, HashMap<String, i64>);

// Lists the mod folders with their modified times, telling whether the listing is complete enough to prune.
fn list_mod_folders(mods_dir: &Path) -> Listing {
    let entries = match std::fs::read_dir(mods_dir) {
        Ok(entries) => entries,
        Err(e) => {
            let missing = e.kind() == std::io::ErrorKind::NotFound;
            let variant_present = mods_dir.parent().is_some_and(Path::is_dir);
            let removed = missing && variant_present;
            if !removed {
                log::warn!("mods: cannot read {} ({e}), so the library is left as it is", mods_dir.display());
            }
            return (Vec::new(), removed, (!missing).then(|| e.to_string()), HashMap::new());
        }
    };
    let mut complete = true;
    let mut folders = Vec::new();
    let mut stamps = HashMap::new();
    for entry in entries {
        match entry {
            Ok(entry) => {
                let name = entry.file_name().to_string_lossy().to_string();
                if entry.path().is_dir() && !name.starts_with('.') {
                    // A folder listing can carry a stale time for a subfolder, so the folder's own record is read.
                    let stamp = std::fs::metadata(entry.path()).map(|meta| modified_ms(&meta)).unwrap_or(0);
                    stamps.insert(name.clone(), stamp);
                    folders.push(name);
                }
            }
            Err(e) => {
                log::warn!(
                    "mods: an entry in {} could not be read ({e}), so nothing is pruned this time",
                    mods_dir.display()
                );
                complete = false;
            }
        }
    }
    (folders, complete, None, stamps)
}

// Returns a modified time in milliseconds, or zero when it cannot be read.
pub(super) fn modified_ms(meta: &std::fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|at| at.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |since| i64::try_from(since.as_millis()).unwrap_or(i64::MAX))
}

// Tells whether a library entry holds only an id, a manual source and what Peebify noted or found by itself.
fn is_placeholder_entry(entry: &Value) -> bool {
    const FOUND: [&str; 7] =
        [HASHES_KEY, KEYS_KEY, PREVIEW_KEY, RABBITFX, SCANNED_KEY, NEW_KEY, arrivals::LOOKED_KEY];
    entry.as_object().is_some_and(|map| {
        map.keys().all(|k| {
            matches!(k.as_str(), "modId" | "source" | "sizeBytes" | INSTALLED_KEY) || FOUND.contains(&k.as_str())
        })
    }) && entry["source"]["kind"].as_str().unwrap_or("manual") == "manual"
}

// Tells whether a mod still needs its folder scanned: never measured, or changed since its last scan.
fn needs_scan(meta: Option<&Value>, stamp: i64) -> bool {
    size_of_meta(meta).is_none()
        || meta.and_then(|m| m.get(SCANNED_KEY)).and_then(Value::as_i64) != Some(stamp)
        || meta.and_then(|m| m.get(HASHES_KEY)).is_none_or(|hashes| !hashes.is_array())
        || meta.and_then(|m| m.get(RABBITFX)).is_none()
}

// Moves the details of folders renamed outside Peebify to their new name when the match is unambiguous.
fn rekey_renamed(map: &mut serde_json::Map<String, Value>, folders: &[String]) -> bool {
    let present: std::collections::HashSet<&str> = folders.iter().map(String::as_str).collect();
    let orphans: Vec<String> = map.keys().filter(|key| !present.contains(key.as_str())).cloned().collect();
    if orphans.is_empty() {
        return false;
    }
    let key = |folder: &str| display_name_of(folder).to_ascii_lowercase();
    let mut by_name: std::collections::HashMap<String, Vec<&String>> = std::collections::HashMap::new();
    for folder in folders {
        by_name.entry(key(folder)).or_default().push(folder);
    }
    let mut orphan_names: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for orphan in &orphans {
        *orphan_names.entry(key(orphan)).or_default() += 1;
    }
    let mut changed = false;
    for orphan in &orphans {
        let name = key(orphan);
        if orphan_names.get(&name) != Some(&1) {
            continue;
        }
        let Some(&[target]) = by_name.get(&name).map(Vec::as_slice) else {
            continue;
        };
        let orphan_id = stored_mod_id(map.get(orphan));
        if map.get(target).is_some_and(|entry| {
            !is_placeholder_entry(entry) || stored_mod_id(Some(entry)).is_some_and(|id| Some(id) != orphan_id)
        }) {
            continue;
        }
        if let Some(entry) = map.remove(orphan) {
            log::info!("mods: \"{orphan}\" was renamed to \"{target}\" outside Peebify, so its details moved with it");
            map.insert(target.clone(), entry);
            changed = true;
        }
    }
    changed
}

// Gives every mod folder a unique id, keeping stored and GameBanana ids first when two collide.
fn assign_unique_ids(
    game_id: &str,
    map: &mut serde_json::Map<String, Value>,
    folders: &[String],
    listed: bool,
) -> bool {
    let mut used: std::collections::HashSet<String> = if listed {
        std::collections::HashSet::new()
    } else {
        let present: std::collections::HashSet<&str> = folders.iter().map(String::as_str).collect();
        map.iter()
            .filter(|(folder, _)| !present.contains(folder.as_str()))
            .filter_map(|(_, meta)| stored_mod_id(Some(meta)).map(str::to_string))
            .collect()
    };
    let mut order: Vec<&String> = folders.iter().collect();
    order.sort_by_cached_key(|folder| {
        let meta = map.get(*folder);
        (
            stored_mod_id(meta).is_none(),
            meta.is_none_or(|m| m["source"]["kind"].as_str() != Some("gamebanana")),
            is_disabled_folder(folder),
            folder.to_lowercase(),
        )
    });

    let mut changed = false;
    for folder in order {
        let stored = stored_mod_id(map.get(folder)).map(str::to_string);
        let wanted = stored.clone().unwrap_or_else(|| derived_mod_id(game_id, display_name_of(folder)));
        let id = if used.contains(&wanted) {
            (0u32..)
                .map(|attempt| folder_mod_id(game_id, folder, attempt))
                .find(|id| !used.contains(id))
                .unwrap_or_else(|| uuid::Uuid::new_v4().to_string())
        } else {
            wanted
        };
        if stored.as_deref() != Some(id.as_str()) {
            let entry = map.entry(folder.clone()).or_insert_with(|| json!({ "source": { "kind": "manual" } }));
            if !entry.is_object() {
                *entry = json!({ "source": { "kind": "manual" } });
            }
            entry["modId"] = Value::String(id.clone());
            changed = true;
        }
        used.insert(id);
    }
    changed
}

// Matches the Mods folder with the library, fixing ids, marking new folders and pruning gone ones, and lists the mods.
pub(super) fn scan_and_reconcile(game_id: &str, root: &str, mods_dir: &Path, library: &mut Value) -> Scan {
    let (folders, listed, unreadable, stamps) = list_mod_folders(mods_dir);

    let mut changed = claim_game(library, game_id, root);
    let mut unmeasured = Vec::new();
    let mut mods = Vec::with_capacity(folders.len());

    let listed_before = library[game_id].is_object();
    if (listed || !folders.is_empty()) && !listed_before {
        library[game_id] = json!({});
        changed = true;
    }
    if let Some(map) = library[game_id].as_object_mut() {
        if listed && rekey_renamed(map, &folders) {
            changed = true;
        }
        let unknown: Vec<&String> = folders.iter().filter(|folder| !map.contains_key(*folder)).collect();
        changed |= assign_unique_ids(game_id, map, &folders, listed);
        for folder in unknown.into_iter().filter(|_| listed_before) {
            if let Some(entry) = map.get_mut(folder).and_then(Value::as_object_mut) {
                entry.insert(NEW_KEY.to_string(), json!(true));
                entry.insert(INSTALLED_KEY.to_string(), json!(jiff::Timestamp::now().to_string()));
            }
        }
        for folder in &folders {
            let meta = map.get(folder);
            let stamp = stamps.get(folder).copied().unwrap_or(0);
            if needs_scan(meta, stamp) {
                unmeasured.push((folder.clone(), stamp));
            }
            mods.push(mod_entry_of(game_id, folder, meta, mods_dir, stamp));
        }
        let before = map.len();
        if listed {
            let present: std::collections::HashSet<&str> = folders.iter().map(String::as_str).collect();
            map.retain(|folder, _| present.contains(folder.as_str()));
        }
        if map.len() != before {
            changed = true;
        }
    }

    mods.sort_by_cached_key(|entry| entry.name.to_lowercase());
    Scan { mods, changed, unmeasured, unreadable }
}

// Returns the game's mods as found on disk without saving any library changes.
pub(super) fn scan_mods(app: &App, game_id: &str, mods_dir: &Path) -> Vec<ModEntry> {
    let mut library = read_library(app);
    scan_and_reconcile(game_id, &library_root_key(app), mods_dir, &mut library).mods
}

static SIZING: parking_lot::Mutex<Option<std::collections::HashSet<String>>> = parking_lot::Mutex::new(None);

pub(super) static SIZING_FAILED: parking_lot::Mutex<std::collections::BTreeSet<String>> =
    parking_lot::Mutex::new(std::collections::BTreeSet::new());

// ------------ Scanning One Mod Folder ------------
// One walk per changed mod gives its size, the texture hashes its [TextureOverride*] sections replace (to spot two
// mods changing the same thing), its toggle keys, a preview picture, and whether it calls RabbitFX or is a copy of it.

const HASHES_KEY: &str = "hashes";
const KEYS_KEY: &str = "keys";
const PREVIEW_KEY: &str = "preview";
const RABBITFX: &str = "rabbitfx";
const RABBITFX_CALLS: [&str; 3] = ["commandlist\\rabbitfx\\", "resource\\rabbitfx\\", "$\\rabbitfx\\"];
const SCANNED_KEY: &str = "scannedAt";
const MAX_HASHES: usize = 256;
const MAX_KEYS: usize = 8;
const MAX_INI_BYTES: u64 = 4 << 20;
const MOD_SCAN_DEPTH: usize = 12;
const PREVIEW_TYPES: [&str; 5] = ["png", "jpg", "jpeg", "webp", "gif"];

#[derive(Default, Debug, PartialEq)]
struct FolderScan {
    size: u64,
    hashes: std::collections::BTreeSet<String>,
    keys: Vec<String>,
    preview: Option<String>,
    rabbitfx: RabbitFx,
}

#[derive(Clone, Copy, PartialEq)]
enum IniPart {
    Texture,
    Key,
    Other,
}

// Tells whether a file name is a preview picture, such as preview.png.
fn is_preview_name(name: &str) -> bool {
    name.rsplit_once('.').is_some_and(|(stem, kind)| {
        stem.eq_ignore_ascii_case("preview") && PREVIEW_TYPES.iter().any(|ok| kind.eq_ignore_ascii_case(ok))
    })
}

// Adds the texture hashes and toggle keys one ini file defines to the scan, and what it has to do with RabbitFX.
fn read_ini_marks(text: &str, scan: &mut FolderScan) {
    let copy = game_settings::namespace_of(text).as_deref() == Some(RABBITFX);
    scan.rabbitfx.has |= copy;
    let mut part = IniPart::Other;
    for raw in text.lines() {
        let line = raw.trim().trim_start_matches('\u{feff}').trim();
        if line.is_empty() || line.starts_with(';') {
            continue;
        }
        if !copy && !scan.rabbitfx.uses {
            let lower = line.to_ascii_lowercase();
            scan.rabbitfx.uses = RABBITFX_CALLS.iter().any(|call| lower.contains(call));
        }
        if let Some(rest) = line.strip_prefix('[') {
            let name = rest.split(']').next().unwrap_or_default().trim().to_ascii_lowercase();
            part = if name.starts_with("textureoverride") {
                IniPart::Texture
            } else if name.starts_with("key") {
                IniPart::Key
            } else {
                IniPart::Other
            };
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let (key, value) = (key.trim(), value.trim());
        match part {
            IniPart::Texture if key.eq_ignore_ascii_case("hash") => {
                let hash = value.trim_start_matches("0x").to_ascii_lowercase();
                let plain = (1..=16).contains(&hash.len()) && hash.chars().all(|c| c.is_ascii_hexdigit());
                if plain && scan.hashes.len() < MAX_HASHES {
                    scan.hashes.insert(hash);
                }
            }
            IniPart::Key if key.eq_ignore_ascii_case("key") && !value.is_empty() && !value.contains('$') => {
                let shortcut = xxmi::ini_to_accelerator(value);
                let whole = !shortcut.is_empty() && !shortcut.ends_with('+');
                if whole && !scan.keys.contains(&shortcut) && scan.keys.len() < MAX_KEYS {
                    scan.keys.push(shortcut);
                }
            }
            _ => {}
        }
    }
}

// Walks a mod folder without following links, adding up its size and reading its switched-on ini files.
fn walk_mod(dir: &Path, depth: usize, on: bool, scan: &mut FolderScan) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let (Ok(kind), Ok(meta)) = (entry.file_type(), entry.metadata()) else {
            continue;
        };
        if kind.is_symlink() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        let switched_on = on && !is_disabled_folder(&name);
        if kind.is_dir() {
            if depth < MOD_SCAN_DEPTH {
                walk_mod(&entry.path(), depth + 1, switched_on, scan);
            }
            continue;
        }
        scan.size = scan.size.saturating_add(meta.len());
        if depth == 0 && scan.preview.is_none() && is_preview_name(&name) {
            scan.preview = Some(name.clone());
        }
        let ini = name.to_ascii_lowercase().ends_with(".ini");
        if switched_on && ini && meta.len() <= MAX_INI_BYTES {
            if let Ok(bytes) = std::fs::read(entry.path()) {
                read_ini_marks(&String::from_utf8_lossy(&bytes), scan);
            }
        }
    }
}

// Scans one mod folder for its size, texture hashes, toggle keys, RabbitFX use and preview picture.
fn scan_folder(dir: &Path) -> FolderScan {
    let mut scan = FolderScan::default();
    walk_mod(dir, 0, true, &mut scan);
    scan
}

// Writes what a folder scan found into a mod's library entry.
fn record_scan(entry: &mut serde_json::Map<String, Value>, scan: FolderScan, stamp: i64) {
    entry.insert("sizeBytes".to_string(), json!(scan.size));
    entry.insert(HASHES_KEY.to_string(), json!(scan.hashes));
    entry.insert(RABBITFX.to_string(), json!({ "uses": scan.rabbitfx.uses, "has": scan.rabbitfx.has }));
    entry.insert(SCANNED_KEY.to_string(), json!(stamp));
    if scan.keys.is_empty() {
        entry.remove(KEYS_KEY);
    } else {
        entry.insert(KEYS_KEY.to_string(), json!(scan.keys));
    }
    match scan.preview {
        Some(name) => entry.insert(PREVIEW_KEY.to_string(), json!(name)),
        None => entry.remove(PREVIEW_KEY),
    };
}

// Measures and scans changed mod folders off the main thread and saves them, at most once per game at a time.
pub(super) fn fill_sizes_in_background(app: &App, game_id: &str, mods_dir: PathBuf, folders: Vec<(String, i64)>) {
    if SIZING_FAILED.lock().contains(game_id) {
        return;
    }
    {
        let mut sizing = SIZING.lock();
        let set = sizing.get_or_insert_with(std::collections::HashSet::new);
        if !set.insert(game_id.to_string()) {
            return;
        }
    }
    let app = app.clone();
    let game_id = game_id.to_string();
    let root = library_root_key(&app);
    host::spawn(async move {
        let scans: Vec<(String, i64, FolderScan)> = host::spawn_blocking(move || {
            folders
                .into_iter()
                .map(|(folder, stamp)| {
                    let scan = scan_folder(&mods_dir.join(&folder));
                    (folder, stamp, scan)
                })
                .collect()
        })
        .await
        .unwrap_or_default();

        let mut stale = false;
        let saved = 'save: {
            let _guard = LIBRARY_LOCK.lock();
            if library_root_key(&app) != root {
                log::info!("mods: the tools folder changed while sizing {game_id}'s mods, so the sizes are dropped");
                stale = true;
                break 'save false;
            }
            let mut library = match load_library(&app) {
                Ok(library) => library,
                Err(e) => {
                    log::warn!("mods: could not record mod sizes for {game_id}: {e}");
                    break 'save false;
                }
            };
            if !library[game_id.as_str()].is_object() {
                library[game_id.as_str()] = json!({});
            }
            if let Some(map) = library[game_id.as_str()].as_object_mut() {
                for (folder, stamp, scan) in scans {
                    let slot = map.entry(folder).or_insert_with(|| json!({ "source": { "kind": "manual" } }));
                    if !slot.is_object() {
                        *slot = json!({ "source": { "kind": "manual" } });
                    }
                    if let Some(entry) = slot.as_object_mut() {
                        record_scan(entry, scan, stamp);
                    }
                }
            }
            match write_library(&app, &library) {
                Ok(()) => true,
                Err(e) => {
                    log::warn!("mods: could not record mod sizes for {game_id}: {e}");
                    false
                }
            }
        };
        if !saved && !stale {
            SIZING_FAILED.lock().insert(game_id.clone());
        }
        if let Some(set) = SIZING.lock().as_mut() {
            set.remove(&game_id);
        }
        if saved {
            let _ = app.emit("mods-status-changed", json!({ "gameId": game_id }));
            arrivals::find_pages(&app, &game_id);
        }
    });
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use crate::backend::system::fs_util;

    use super::*;

    #[test]
    fn suspended_games_are_excluded_from_mod_installs_and_background_staging() {
        let games = pak_games();
        for id in ["silverpalace", "nte", "nte-cn"] {
            let profile = game_profiles::profile(id);
            assert!(!takes_paks(profile));
            assert!(variant_for(profile).is_err());
            assert!(!games.iter().any(|game| game == id));
        }
    }

    #[test]
    fn a_pak_game_is_cleared_when_mods_are_off() {
        assert_eq!(pak_step(true), PakStep::Sync);
        assert_eq!(pak_step(false), PakStep::Clear);
    }

    #[test]
    fn a_failed_copy_says_mods_did_not_load_and_a_failed_clear_says_they_are_still_in() {
        let (channel, payload) = pak_failure_event(PakStep::Sync, "silverpalace", "disk full");
        assert_eq!(channel, "mods-load-failed");
        assert_eq!(payload, json!({ "gameId": "silverpalace", "error": "disk full" }));
        let (channel, payload) = pak_failure_event(PakStep::Clear, "nte", "in use");
        assert_eq!(channel, "mods-notice");
        assert_eq!(payload, json!({ "gameId": "nte", "kind": "stillIn" }));
    }

    #[test]
    fn missing_tools_leave_a_games_mods_on_but_not_active() {
        use crate::backend::system::config::LauncherConfig;
        use crate::backend::BackendState;

        let dir = fs_util::TempDir::new("mods-without-tools");
        let app = App::new();
        let config = LauncherConfig::load(dir.path());
        app.set_backend(BackendState::assemble(&app, dir.path().to_path_buf(), config));
        let config = &app.backend().config;
        config.set("behavior.modsEnabled", json!(true));
        config.set("games.wuwa.modsEnabled", json!(true));
        let read = || host::block_on(mods_status(&app, Some("wuwa".to_string()))).unwrap();
        let status = read();
        assert!(status.game_enabled && !status.toolchain_installed, "the switch stays on without the tools");
        assert!(!active_for(&app, "wuwa", game_profiles::profile("wuwa")), "nothing loads without them");
        assert!(!status.loads_mods());
        config.set("games.wuwa.modsEnabled", json!(false));
        assert!(!read().game_enabled);
    }

    #[test]
    fn a_pak_game_needs_no_tools_to_be_active() {
        use game_profiles::ModKind::{Pak, Xxmi};
        assert!(active_decision(Pak, true, true, false));
        assert!(!active_decision(Xxmi, true, true, false));
        assert!(active_decision(Xxmi, true, true, true));
        assert!(!active_decision(Pak, false, true, true));
        assert!(!active_decision(Pak, true, false, true));
    }

    // ------------ Mod Library Tests ------------
    // Unit tests for folder naming, importing by path, progress throttling, the disabled-folder rules and missing
    // previews.

    #[test]
    fn mod_folder_names_windows_would_rewrite_are_refused() {
        assert!(is_valid_mod_folder("Keqing"));
        assert!(is_valid_mod_folder("DISABLED_Keqing v1.2"));
        for bad in ["", ".", "..", " .", ". ", " ", "a.", "a ", "a/b", r"a\b", "C:x", "a?", "a\u{7}"] {
            assert!(!is_valid_mod_folder(bad), "{bad:?} was accepted");
        }
    }

    #[test]
    fn only_local_archives_and_folders_can_be_imported_by_path() {
        let dir = std::env::temp_dir().join(format!("peebify-import-{}", std::process::id()));
        let tools = dir.join("tools");
        std::fs::create_dir_all(tools.join("GIMI").join("Mods")).unwrap();
        std::fs::create_dir_all(dir.join("Some Mod")).unwrap();
        let zip = dir.join("mod.zip");
        std::fs::write(&zip, "x").unwrap();
        std::fs::write(dir.join("mod.exe"), "x").unwrap();
        let importable = |path: &Path| importable_path(&path.to_string_lossy(), std::slice::from_ref(&tools));
        assert_eq!(importable(&zip).unwrap(), zip);
        assert_eq!(importable(&dir.join("Some Mod")).unwrap(), dir.join("Some Mod"));
        assert!(importable(&dir.join("mod.exe")).is_err());
        assert!(importable(&dir.join("gone.7z")).is_err());
        assert!(importable(&tools.join("GIMI").join("Mods")).is_err(), "nothing inside the tools");
        assert!(importable(&dir).is_err(), "nothing holding the tools");
        assert!(importable(Path::new(r"C:\")).is_err());
        assert!(importable(Path::new(r"\\attacker\share\mod.zip")).is_err());
        assert!(importable(Path::new(r"\\?\C:\mod.zip")).is_err());
        assert!(importable(Path::new("mod.zip")).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn progress_throttle_is_per_game_and_never_holds_back_a_new_message() {
        let mut last = std::collections::BTreeMap::new();
        let start = std::time::Instant::now();
        assert!(progress_due(&mut last, "genshin", "a", false, start));
        assert!(!progress_due(&mut last, "genshin", "a", false, start));
        assert!(progress_due(&mut last, "zzz", "a", false, start));
        assert!(progress_due(&mut last, "genshin", "a", false, start + PROGRESS_INTERVAL));
        assert!(progress_due(&mut last, "zzz", "a", true, start));
        assert!(!last.contains_key("zzz"));
        assert!(progress_due(&mut last, "zzz", "a", false, start));
        assert!(progress_due(&mut last, "zzz", "b", false, start));
    }

    #[test]
    fn mod_progress_ends_outside_zero_to_a_hundred_and_fails_below_zero() {
        let running = progress_of("wuwa", "Copying", 40.0);
        assert_eq!((running.percentage, running.done, running.failed), (40.0, false, false));
        let done = progress_of("wuwa", "", 100.0);
        assert_eq!((done.done, done.failed), (true, false));
        let failed = progress_of("wuwa", "", -1.0);
        assert_eq!((failed.done, failed.failed), (true, true));
        let broken = progress_of("wuwa", "", f64::NAN);
        assert_eq!((broken.percentage, broken.done, broken.failed), (0.0, true, false));
    }

    #[test]
    fn mod_folder_names_avoid_reserved_devices() {
        assert_eq!(sanitize_folder_name("nul"), "nul_");
        assert_eq!(sanitize_folder_name("AUX"), "AUX_");
        assert_eq!(sanitize_folder_name("  ...  "), "Mod");
        assert_eq!(sanitize_folder_name("Keqing: Outfit"), "Keqing_ Outfit");
    }

    pub(super) fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("peebify-mods-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn every_disabled_spelling_is_recognised() {
        assert!(is_disabled_folder("DISABLED Keqing"));
        assert!(is_disabled_folder("DISABLED_Keqing Outfit"));
        assert!(is_disabled_folder("disabledKeqing"));
        assert!(!is_disabled_folder("Keqing"));
        assert!(!is_disabled_folder("DISABLE"));
        assert!(!is_disabled_folder("日本語テキスト"));
        assert_eq!(display_name_of("DISABLED Keqing"), "Keqing");
        assert_eq!(display_name_of("DISABLED_Keqing Outfit"), "Keqing Outfit");
        assert_eq!(display_name_of("DISABLED - Keqing"), "Keqing");
        assert_eq!(display_name_of("DISABLEDKeqing"), "Keqing");
        assert_eq!(display_name_of("Keqing"), "Keqing");
    }

    #[test]
    fn a_mods_folder_becomes_the_players_and_keeps_its_locked_keeper() {
        use crate::backend::system::fs_util::{create_locked, lock_dir, Lock};
        let dir = scratch("give-mods");
        let [keeper, from, to] = ["FR", "0x1200a9", "0x1301bf"].map(Lock::of_this_test);
        let mods = dir.join("Mods");
        assert_eq!(lock_dir(&mods, &from), Ok(true));
        std::fs::create_dir_all(mods.join("Verina")).unwrap();
        assert_eq!(give_mods_dir(&mods, &keeper, &from, &to), Ok(1));
        assert_eq!(lock_dir(&mods, &to), Ok(false), "the folder itself is the player's");
        assert_eq!(lock_dir(&mods.join(KEEPER), &keeper), Ok(false), "the keeper stays locked");
        assert_eq!(list_mod_folders(&mods).0, ["Verina"], "the keeper is not a mod");
        create_locked(&mods.join("Carlotta"), &from).unwrap();
        assert_eq!(give_mods_dir(&mods, &keeper, &from, &to), Ok(1), "a mod still locked is handed over next time");
        assert_eq!(give_mods_dir(&mods, &keeper, &from, &to), Ok(0));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_new_folder_never_takes_a_name_shown_by_a_disabled_one() {
        let dir = scratch("unique-name");
        std::fs::create_dir_all(dir.join("DISABLED_Keqing")).unwrap();
        assert_eq!(claim_folder(&dir, "Keqing").unwrap(), "Keqing (2)");
        assert_eq!(claim_folder(&dir, "keqing").unwrap(), "keqing (3)");
        assert_eq!(claim_folder(&dir, "Ellen").unwrap(), "Ellen");
        assert!(dir.join("Ellen").is_dir());
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn gb_part(id: &str, gb_mod: i64, gb_file: i64, name: &str, root: &str) -> Value {
        json!({
            "modId": id,
            "name": name,
            "source": { "kind": "gamebanana", "gbModId": gb_mod, "gbFileId": gb_file, "root": root },
        })
    }

    #[test]
    fn a_mod_without_a_preview_is_not_asked_about_every_session() {
        let now = 1_000_000_000;
        let mut library = json!({
            "genshin": {
                "Bare": gb_part("a", 1, 10, "Bare", ""),
                "Shown": gb_part("b", 2, 20, "Shown", ""),
                "Manual": { "modId": "c", "source": { "kind": "manual" } },
            },
        });
        let missing = |library: &Value, now| {
            let mut ids: Vec<u64> =
                missing_thumbnails_in(library, "genshin", now).into_iter().map(|(_, id)| id).collect();
            ids.sort_unstable();
            ids
        };
        assert_eq!(missing(&library, now), vec![1, 2]);

        let answers = [
            ("Bare".to_string(), None),
            ("Shown".to_string(), Some("https://img/b.jpg".to_string())),
            ("Removed".to_string(), Some("https://img/x.jpg".to_string())),
        ];
        assert!(apply_thumbnails(&mut library, "genshin", &answers, now));
        assert_eq!(library["genshin"]["Shown"]["thumbnailUrl"], "https://img/b.jpg");
        assert!(library["genshin"].get("Removed").is_none());
        assert!(missing(&library, now + 60).is_empty());
        assert_eq!(missing(&library, now + THUMBNAIL_RECHECK_SECS), vec![1]);
        assert_eq!(missing(&library, now - 60), vec![1]);
        assert!(!apply_thumbnails(&mut library, "hkrpg", &answers, now));
    }

    // ------------ Scanning the Mods Folder Tests ------------

    fn comparable_path(path: &Path) -> String {
        fs_util::normalize_path(&path.to_string_lossy())
    }

    fn gb_entry(id: &str) -> Value {
        json!({ "modId": id, "source": { "kind": "gamebanana", "gbModId": 1, "gbFileId": 2 }, "installedAt": "x" })
    }

    #[test]
    fn a_folder_renamed_outside_peebify_keeps_its_details() {
        let folders = vec!["DISABLED Ellen".to_string()];
        let mut map = serde_json::Map::new();
        map.insert("Ellen".into(), gb_entry("u1"));
        assert!(rekey_renamed(&mut map, &folders));
        assert_eq!(map["DISABLED Ellen"]["modId"], "u1");
        assert!(!map.contains_key("Ellen"));

        let mut map = serde_json::Map::new();
        map.insert("Ellen".into(), gb_entry("u1"));
        map.insert("ellen".into(), json!({ "source": { "kind": "manual" }, "sizeBytes": 4 }));
        assert!(rekey_renamed(&mut map, &["ellen".to_string()]));
        assert_eq!(map["ellen"]["modId"], "u1");

        let mut map = serde_json::Map::new();
        map.insert("Ellen".into(), gb_entry("u1"));
        map.insert("DISABLED Ellen".into(), json!({ "modId": "d", "source": { "kind": "manual" }, "sizeBytes": 4 }));
        assert!(!rekey_renamed(&mut map, &["DISABLED Ellen".to_string()]));
        assert_eq!(map["DISABLED Ellen"]["modId"], "d");

        let mut map = serde_json::Map::new();
        map.insert("Ellen".into(), gb_entry("u1"));
        map.insert("DISABLED Ellen".into(), gb_entry("u2"));
        assert!(!rekey_renamed(&mut map, &["DISABLED Ellen".to_string()]));

        let mut map = serde_json::Map::new();
        map.insert("Ellen".into(), gb_entry("u1"));
        let two = vec!["DISABLED Ellen".to_string(), "DISABLED_Ellen".to_string()];
        assert!(!rekey_renamed(&mut map, &two));
    }

    #[test]
    fn an_unreachable_mods_folder_leaves_the_library_alone() {
        let dir = scratch("unreachable");
        let root = comparable_path(&dir);
        let mut library = json!({
            "_roots": { "genshin": root },
            "genshin": { "Ellen": gb_entry("u1") },
        });

        let offline = dir.join("unplugged").join("gimi").join("Mods");
        let scan = scan_and_reconcile("genshin", &root, &offline, &mut library);
        assert!(!scan.changed);
        assert!(scan.unreadable.is_none());
        assert!(library["genshin"]["Ellen"].is_object());

        let not_installed = dir.join("gimi").join("Mods");
        let scan = scan_and_reconcile("genshin", &root, &not_installed, &mut library);
        assert!(!scan.changed);
        assert!(scan.unreadable.is_none());
        assert!(library["genshin"]["Ellen"].is_object());

        std::fs::create_dir_all(dir.join("gimi")).unwrap();
        std::fs::write(&not_installed, b"not a folder").unwrap();
        let scan = scan_and_reconcile("genshin", &root, &not_installed, &mut library);
        assert!(!scan.changed);
        assert!(scan.unreadable.is_some());
        assert!(library["genshin"]["Ellen"].is_object());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_deleted_mods_folder_prunes_the_library() {
        let dir = scratch("deleted-mods");
        let root = comparable_path(&dir);
        std::fs::create_dir_all(dir.join("gimi")).unwrap();
        let mut library = json!({
            "_roots": { "genshin": root },
            "genshin": { "Ellen": gb_entry("u1") },
        });

        let deleted = dir.join("gimi").join("Mods");
        let scan = scan_and_reconcile("genshin", &root, &deleted, &mut library);
        assert!(scan.changed);
        assert!(library["genshin"]["Ellen"].is_null());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_new_tools_folder_leaves_the_old_ones_library_alone() {
        let dir = scratch("root-change");
        let old_root = dir.join("old");
        let new_root = dir.join("new");
        let (old_key, new_key) = (comparable_path(&old_root), comparable_path(&new_root));
        std::fs::create_dir_all(old_root.join("gimi").join("Mods").join("Ellen")).unwrap();
        std::fs::create_dir_all(new_root.join("gimi").join("Mods")).unwrap();

        let mut library = json!({ "genshin": { "Ellen": gb_entry("u1") } });
        let old_mods = old_root.join("gimi").join("Mods");
        let scan = scan_and_reconcile("genshin", &old_key, &old_mods, &mut library);
        assert!(scan.changed);
        assert_eq!(library["_roots"]["genshin"], old_key.as_str());
        assert_eq!(scan.mods[0].mod_id, "u1");

        let new_mods = new_root.join("gimi").join("Mods");
        let scan = scan_and_reconcile("genshin", &new_key, &new_mods, &mut library);
        assert!(scan.mods.is_empty());
        assert!(library["genshin"]["Ellen"].is_null());
        assert_eq!(library["_parked"]["genshin"][old_key.as_str()]["Ellen"]["modId"], "u1");

        let scan = scan_and_reconcile("genshin", &old_key, &old_mods, &mut library);
        assert_eq!(scan.mods[0].mod_id, "u1");
        assert_eq!(scan.mods[0].source.kind, ModSourceKind::Gamebanana);
        assert_eq!(library["genshin"]["Ellen"]["modId"], "u1");
        assert!(library.get("_parked").is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn manual_entry(id: &str) -> Value {
        json!({ "modId": id, "source": { "kind": "manual" }, "sizeBytes": 1 })
    }

    fn ids_by_folder(scan: &Scan) -> std::collections::BTreeMap<String, String> {
        scan.mods
            .iter()
            .map(|m| (m.folder_name.clone(), m.mod_id.clone()))
            .collect()
    }

    fn mods_dir_with(name: &str, folders: &[&str]) -> (PathBuf, String, PathBuf) {
        let dir = scratch(name);
        let mods = dir.join("gimi").join("Mods");
        for folder in folders {
            std::fs::create_dir_all(mods.join(folder)).unwrap();
        }
        let root = comparable_path(&dir);
        (dir, root, mods)
    }

    #[test]
    fn folders_that_differ_only_by_disabled_get_their_own_ids() {
        let (dir, root, mods) = mods_dir_with("unique-ids", &["Keqing", "DISABLED_Keqing"]);
        let mut library = json!({ "_roots": { "genshin": root } });

        let scan = scan_and_reconcile("genshin", &root, &mods, &mut library);
        let ids = ids_by_folder(&scan);
        assert_ne!(ids["Keqing"], ids["DISABLED_Keqing"]);
        assert_eq!(ids["Keqing"], derived_mod_id("genshin", "Keqing"));
        assert!(scan.changed);
        assert_eq!(library["genshin"]["DISABLED_Keqing"]["modId"], ids["DISABLED_Keqing"].as_str());

        let mut unsaved = json!({ "_roots": { "genshin": root } });
        let again = scan_and_reconcile("genshin", &root, &mods, &mut unsaved);
        assert_eq!(ids_by_folder(&again), ids);
        let stored = scan_and_reconcile("genshin", &root, &mods, &mut library);
        assert_eq!(ids_by_folder(&stored), ids);
        assert!(!stored.changed);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_folder_put_in_by_hand_is_new_but_the_ones_found_first_or_only_renamed_are_not() {
        let (dir, root, mods) = mods_dir_with("new-by-hand", &["Keqing"]);
        let mut library = json!({ "_roots": { "genshin": root } });
        scan_and_reconcile("genshin", &root, &mods, &mut library);
        assert!(library["genshin"]["Keqing"].get(NEW_KEY).is_none(), "the first look at a folder finds nothing new");

        std::fs::create_dir_all(mods.join("Ellen")).unwrap();
        std::fs::rename(mods.join("Keqing"), mods.join("DISABLED Keqing")).unwrap();
        let scan = scan_and_reconcile("genshin", &root, &mods, &mut library);
        assert!(scan.changed);
        assert_eq!(library["genshin"]["Ellen"][NEW_KEY], true);
        assert!(library["genshin"]["DISABLED Keqing"].get(NEW_KEY).is_none(), "switched by hand, not new");
        assert!(scan.mods.iter().all(|entry| !entry.is_new), "nothing is asked about a mod before it is measured");

        library["genshin"]["Ellen"]["sizeBytes"] = json!(0);
        assert!(scan_and_reconcile("genshin", &root, &mods, &mut library).mods.iter().all(|entry| !entry.is_new));
        library["genshin"]["Ellen"]["sizeBytes"] = json!(5);
        let scan = scan_and_reconcile("genshin", &root, &mods, &mut library);
        let new: Vec<&str> = scan.mods.iter().filter(|entry| entry.is_new).map(|entry| entry.name.as_str()).collect();
        assert_eq!(new, ["Ellen"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_empty_mods_folder_counts_as_looked_at_so_the_first_mod_put_in_is_new() {
        let (dir, root, mods) = mods_dir_with("new-in-empty", &[]);
        std::fs::create_dir_all(&mods).unwrap();
        let mut library = json!({ "_roots": { "genshin": root } });
        assert!(scan_and_reconcile("genshin", &root, &mods, &mut library).changed);
        std::fs::create_dir_all(mods.join("Ellen")).unwrap();
        scan_and_reconcile("genshin", &root, &mods, &mut library);
        assert_eq!(library["genshin"]["Ellen"][NEW_KEY], true);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_mod_was_added_when_it_first_came_and_updated_when_its_files_last_changed() {
        let time = |meta: Value, stamp: i64| {
            let entry = mod_entry_of("genshin", "Ellen", Some(&meta), Path::new("C:\\Mods"), stamp);
            (entry.added_at, entry.updated_at)
        };
        assert_eq!(time(json!({}), 7), (7, 7));
        assert_eq!(time(json!({ "installedAt": "1970-01-01T00:00:01Z" }), 7), (1000, 1000));
        assert_eq!(time(json!({ "installedAt": "1970-01-01T00:00:01Z" }), 5000), (1000, 5000));
        let updated = json!({ "installedAt": "1970-01-01T00:00:03Z", "addedAt": "1970-01-01T00:00:01Z" });
        assert_eq!(time(updated, 7), (1000, 3000));
    }

    #[test]
    fn a_shared_stored_id_is_split_once() {
        let (dir, root, mods) =
            mods_dir_with("split-ids", &["Keqing", "DISABLED Keqing", "Raiden", "DISABLED Raiden", "Ellen"]);
        let shared = derived_mod_id("genshin", "Keqing");
        let original = json!({
            "_roots": { "genshin": root },
            "genshin": {
                "Keqing": manual_entry(&shared),
                "DISABLED Keqing": manual_entry(&shared),
                "Raiden": manual_entry(&shared),
                "DISABLED Raiden": manual_entry(&shared),
                "Ellen": gb_entry("u1"),
            },
        });

        let mut library = original.clone();
        let scan = scan_and_reconcile("genshin", &root, &mods, &mut library);
        let ids = ids_by_folder(&scan);
        assert_eq!(ids["Keqing"], shared);
        assert_eq!(ids["Ellen"], "u1");
        assert_ne!(ids["DISABLED Keqing"], shared);
        assert_ne!(ids["Raiden"], shared);
        assert_ne!(ids["Raiden"], ids["DISABLED Keqing"]);
        assert_ne!(ids["DISABLED Raiden"], shared);
        assert_ne!(ids["DISABLED Raiden"], ids["Raiden"]);
        assert!(scan.changed);

        let after = scan_and_reconcile("genshin", &root, &mods, &mut library);
        assert!(!after.changed);
        assert_eq!(ids_by_folder(&after), ids);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_gamebanana_id_is_never_the_one_replaced() {
        let (dir, root, mods) = mods_dir_with("gb-keeps-id", &["Keqing", "DISABLED Keqing", "Ellen"]);
        let mut library = json!({
            "_roots": { "genshin": root },
            "genshin": {
                "Keqing": manual_entry("u1"),
                "DISABLED Keqing": gb_entry("u1"),
                "Ellen": manual_entry("u1"),
            },
        });
        let scan = scan_and_reconcile("genshin", &root, &mods, &mut library);
        let ids = ids_by_folder(&scan);
        assert_eq!(ids["DISABLED Keqing"], "u1");
        assert_ne!(ids["Keqing"], "u1");
        assert_ne!(ids["Ellen"], "u1");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn texture_hashes_and_toggle_keys_are_read_from_a_mod_ini() {
        let text = "\u{feff}[TextureOverrideHair]\nhash = 0x1A2B3C4D\n; hash = ffffffff\n[TextureOverrideBad]\n\
                    hash = not-hex\n[KeySwap]\nkey = ctrl VK_F1\n[KeyCycle]\nkey = $var\n[KeyTwice]\nkey = ctrl VK_F1\n\
                    [Constants]\nhash = 99999999\n";
        let mut scan = FolderScan::default();
        read_ini_marks(text, &mut scan);
        assert_eq!(scan.hashes.into_iter().collect::<Vec<_>>(), vec!["1a2b3c4d".to_string()]);
        assert_eq!(scan.keys.len(), 1, "a variable and a repeat are left out: {:?}", scan.keys);
    }

    #[test]
    fn a_mod_that_calls_rabbitfx_is_told_apart_from_a_copy_of_it() {
        let read = |text: &str| {
            let mut scan = FolderScan::default();
            read_ini_marks(text, &mut scan);
            scan.rabbitfx
        };
        let uses = RabbitFx { uses: true, has: false };
        assert_eq!(read("[TextureOverrideBody]\nrun = CommandList\\rabbitfx\\Run\n"), uses);
        assert_eq!(read("[TextureOverrideBody]\nResource\\RabbitFX\\GlowMap = ref ResourceGlow\n"), uses);
        let named = "; run = CommandList\\RabbitFX\\Run\n[ResourceGlow]\nfilename = Maps\\RabbitFX\\Glow.dds\n";
        assert_eq!(read(named), RabbitFx::default());
        let copy = "; RabbitFX v2.5\nnamespace = RabbitFX\n[Present]\nrun = CommandList\\RabbitFX\\Reset\n";
        assert_eq!(read(copy), RabbitFx { uses: false, has: true });
    }

    #[test]
    fn a_rabbitfx_file_loose_in_the_mods_folder_counts_only_while_it_is_on() {
        let dir = std::env::temp_dir().join(format!("peebify-loose-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("Laevatain")).unwrap();
        std::fs::write(dir.join("Laevatain").join("mod.ini"), "namespace = RabbitFX\n").unwrap();
        std::fs::write(dir.join("other.ini"), "namespace = Other\n").unwrap();
        std::fs::write(dir.join("DISABLED_RabbitFX.ini"), "namespace = RabbitFX\n").unwrap();
        assert!(!has_loose_rabbitfx(&dir));
        std::fs::write(dir.join("RabbitFX.ini"), "; RabbitFX v2.5\nnamespace = RabbitFX\n").unwrap();
        assert!(has_loose_rabbitfx(&dir));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn what_a_scan_found_about_rabbitfx_reaches_the_mod_list() {
        let listed = |entry: &serde_json::Map<String, Value>| {
            mod_entry_of("endfield", "Laevatain", Some(&Value::Object(entry.clone())), Path::new(""), 0).rabbitfx
        };
        let mut entry = serde_json::Map::new();
        assert_eq!(listed(&entry), None);
        let rabbitfx = RabbitFx { uses: true, has: false };
        record_scan(&mut entry, FolderScan { rabbitfx, ..FolderScan::default() }, 5);
        assert_eq!(listed(&entry), Some(rabbitfx));
        assert!(!needs_scan(Some(&Value::Object(entry.clone())), 5));
        assert!(is_placeholder_entry(&Value::Object(entry)));
    }

    #[test]
    fn only_a_preview_picture_counts_as_the_thumbnail() {
        assert!(is_preview_name("preview.png") && is_preview_name("Preview.JPG") && is_preview_name("preview.webp"));
        assert!(!is_preview_name("preview.ini") && !is_preview_name("cover.png") && !is_preview_name("preview"));
    }

    #[test]
    fn a_folder_is_scanned_again_when_its_time_changes_or_a_finding_is_missing() {
        let rabbitfx = json!({ "uses": false, "has": false });
        let scanned = json!({ "sizeBytes": 10, "hashes": [], "rabbitfx": rabbitfx, "scannedAt": 5 });
        assert!(!needs_scan(Some(&scanned), 5));
        assert!(needs_scan(Some(&scanned), 6));
        assert!(needs_scan(Some(&json!({ "sizeBytes": 10, "rabbitfx": rabbitfx, "scannedAt": 5 })), 5));
        assert!(needs_scan(Some(&json!({ "sizeBytes": 10, "hashes": [], "scannedAt": 5 })), 5));
        assert!(needs_scan(None, 0));
    }

    #[test]
    fn a_folder_scan_skips_switched_off_parts_and_finds_its_preview() {
        let dir = std::env::temp_dir().join(format!("peebify-scan-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("DISABLED_Extra")).unwrap();
        std::fs::write(dir.join("mod.ini"), "[TextureOverrideA]\nhash = 0a0a0a0a\n").unwrap();
        std::fs::write(dir.join("DISABLED_Extra").join("x.ini"), "[TextureOverrideB]\nhash = 0b0b0b0b\n").unwrap();
        std::fs::write(dir.join("Preview.png"), "png").unwrap();
        let scan = scan_folder(&dir);
        assert_eq!(scan.hashes.iter().collect::<Vec<_>>(), vec!["0a0a0a0a"]);
        assert_eq!(scan.preview.as_deref(), Some("Preview.png"));
        assert!(scan.size > 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn junction(target: &Path, link: &Path) -> std::io::Result<()> {
        let made = std::process::Command::new("cmd").args(["/C", "mklink", "/J"]).arg(link).arg(target).output()?;
        made.status.success().then_some(()).ok_or_else(|| std::io::Error::other("mklink failed"))
    }

    #[test]
    fn mods_moved_to_the_player_stay_where_the_loader_looks() {
        let dir = fs_util::TempDir::new("mods-out");
        let (root, home) = (dir.path().join("xxmi"), dir.path().join("own").join("Wuthering Waves").join("Mods"));
        dir.write("xxmi/wwmi/Mods/Rover/mod.ini", b"x");
        let inside = xxmi::mods_dir(&root, "wwmi");
        assert_eq!(inside, root.join("wwmi").join("Mods"), "until they move, the mods are with the tools");

        swap_for_link(&inside, &home, junction).unwrap();
        assert!(home.join("Rover").join("mod.ini").is_file());
        assert!(fs_util::is_link(&inside) && inside.join("Rover").join("mod.ini").is_file());
        assert_eq!(xxmi::mods_dir(&root, "wwmi"), home);
        assert!(is_players(&inside) && is_players(&home));
        assert!(std::fs::symlink_metadata(inside.with_file_name(NEW_LINK)).is_err());
    }

    #[test]
    fn a_game_without_mods_gets_its_folder_and_the_link_to_it() {
        let dir = fs_util::TempDir::new("mods-out-new");
        let (inside, home) = (dir.path().join("zzmi").join("Mods"), dir.path().join("own").join("Mods"));
        std::fs::create_dir_all(dir.path().join("zzmi")).unwrap();
        swap_for_link(&inside, &home, junction).unwrap();
        std::fs::write(home.join("a.ini"), "x").unwrap();
        assert!(inside.join("a.ini").is_file());
    }

    #[test]
    fn mods_that_cannot_move_stay_whole_where_they_were() {
        let dir = fs_util::TempDir::new("mods-out-busy");
        let (inside, home) = (dir.path().join("wwmi").join("Mods"), dir.path().join("own").join("Mods"));
        let file = dir.write("wwmi/Mods/Rover/mod.ini", b"x");
        assert!(swap_for_link(&inside, &home, |_, _| Err(std::io::Error::other("no link"))).is_err());
        assert!(file.is_file() && !home.exists());

        let held = std::fs::File::open(&file).unwrap();
        assert!(swap_for_link(&inside, &home, junction).is_err());
        drop(held);
        assert!(file.is_file() && !fs_util::is_link(&inside) && !home.exists());
        assert!(std::fs::symlink_metadata(inside.with_file_name(NEW_LINK)).is_err());
    }

    #[test]
    fn a_derived_mod_id_keeps_its_known_value() {
        assert_eq!(derived_mod_id("genshin", "Keqing"), "456e6da7-1bc4-59cd-8507-235ee28f6dd6");
        assert_eq!(derived_mod_id("Genshin", "KEQING"), "456e6da7-1bc4-59cd-8507-235ee28f6dd6");
    }
}
