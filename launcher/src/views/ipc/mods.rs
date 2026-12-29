// ------------ Mods Bridge ------------
// Typed calls and readers for mod support: a game's status, the loader's settings, importing and toggling mods, mod
// profiles (named sets of mods you can swap between), the mods folder and mod install progress.

use super::*;

use crate::backend::mods::upscalers as upscaler_files;
use crate::backend::mods::{self as backend_mods, files, gamebanana, profiles, xxmi, xxmi_tools};

// ------------ Mods ------------
// Mod support for a game, the loader's own settings, and the installed mods with their profiles.

pub use crate::backend::mods::{ModSupportedGame, ModsStatus};

// Returns the game's id in the shape the mod calls take.
fn game_arg(id: GameId) -> Option<String> {
    Some(id.as_str().to_string())
}

// Reads the game's mod support, loader and toolchain status and hands it to the caller, no mod support on a failure.
pub fn get_mods_status(
    cx: &mut Cx<'_>,
    id: GameId,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, ModsStatus) + 'static,
) {
    read_mods_status(cx, id, move |cx, screens, status| then(cx, screens, status.unwrap_or_default()));
}

// Reads the game's mod status and hands it to the caller, or none when the read failed so the last one can stay.
pub fn read_mods_status(
    cx: &mut Cx<'_>,
    id: GameId,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<ModsStatus>) + 'static,
) {
    let task = move |app: App| async move { backend_mods::mods_status(&app, game_arg(id)).await };
    ask(cx, "mods-status", task, move |cx, screens, status| then(cx, screens, status.ok()));
}

// Keeps the notice that a game's custom launcher isn't told about DX11 from showing for that game again.
pub fn hide_dx11_notice(cx: &mut Cx<'_>, game_id: &str) {
    set_config_value(cx, &backend_mods::dx11_notice_key(game_id), json!(true), |_, _, _| {});
}

// Reads whether mods are switched on for the launcher as a whole.
pub fn get_mods_master_enabled(cx: &mut Cx<'_>, then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static) {
    get_config_value(cx, "behavior.modsEnabled", move |cx, screens, value| {
        then(cx, screens, value == Some(Value::Bool(true)));
    });
}

pub use crate::backend::mods::xxmi::{LoaderSetting, LoaderSettingKind, LoaderSettings};

// Reads the loader's settings for a game, or the shared ones when no game is given, none when the read failed.
pub fn read_loader_settings(
    cx: &mut Cx<'_>,
    id: Option<GameId>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<LoaderSettings>) + 'static,
) {
    let game_id = id.map(|game| game.as_str().to_string());
    let task = move |app: App| async move { xxmi::mod_ini_settings(&app, game_id).await };
    ask(cx, "mod-ini-settings", task, move |cx, screens, settings| then(cx, screens, settings.ok()));
}

// Reads the loader's settings for a game, or the shared ones when no game is given, empty when the read failed.
pub fn get_loader_settings(
    cx: &mut Cx<'_>,
    id: Option<GameId>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, LoaderSettings) + 'static,
) {
    read_loader_settings(cx, id, move |cx, screens, settings| then(cx, screens, settings.unwrap_or_default()));
}

#[derive(Clone, Debug, PartialEq)]
pub struct Saved {
    pub ok: bool,
    pub error: Option<String>,
}

// Saves one loader setting, reporting a failure unless asked to stay quiet.
pub fn set_loader_setting(
    cx: &mut Cx<'_>,
    game_id: Option<&str>,
    id: &str,
    value: &str,
    quiet: bool,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Saved) + 'static,
) {
    let label = (!quiet).then_some("actions.failed.saveLoaderSetting");
    let (game_id, id, raw) = (game_id.map(str::to_owned), id.to_string(), value.to_string());
    let task = move |app: App| async move { xxmi::set_mod_ini_setting(&app, game_id, id, raw).await };
    act(cx, "set-mod-ini-setting", label, task, move |cx, screens, saved| {
        let ok = saved.is_ok();
        then(cx, screens, Saved { ok, error: saved.err().filter(|error| !error.is_empty()) });
    });
}

pub use crate::backend::mods::{Imported, ModEntry, ModSourceKind};

// Reads the game's installed mods, handing the caller none when the read fails.
pub fn list_mods(
    cx: &mut Cx<'_>,
    id: GameId,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<Vec<ModEntry>>) + 'static,
) {
    let task = move |app: App| async move {
        let mods = backend_mods::list_mods(&app, game_arg(id)).await;
        backend_mods::arrivals::find_pages(&app, id.as_str());
        mods
    };
    ask(cx, "list-mods", task, move |cx, screens, mods| then(cx, screens, mods.ok()));
}

// Notes that the player was asked which profiles the mods go in, so they aren't asked about again.
pub fn settle_new_mods(cx: &mut Cx<'_>, id: GameId, mod_ids: Vec<String>) {
    let task = move |app: App| async move { backend_mods::arrivals::settle_new_mods(&app, game_arg(id), mod_ids).await };
    ask(cx, "settle-new-mods", task, |_, _, _| {});
}

// Imports mod archives for the game, asking the player to pick them when no paths are given.
pub fn import_mod_archive(
    cx: &mut Cx<'_>,
    id: GameId,
    paths: Option<Vec<String>>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<Imported>) + 'static,
) {
    let task = move |app: App| async move { backend_mods::import_mod_archive(&app, game_arg(id), paths).await };
    act(cx, "import-mod-archive", Some("actions.failed.importMod"), task, move |cx, screens, imported| {
        then(cx, screens, imported.ok());
    });
}

pub use crate::backend::mods::profiles::{ApplyProfileResult, ModProfile, ModProfileList};

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ProfileCounts {
    pub mod_count: Option<f64>,
    pub resolved_count: Option<f64>,
}

// Reads the game's mod profiles and which one is active, or none when the read fails.
pub fn list_mod_profiles(
    cx: &mut Cx<'_>,
    id: GameId,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<ModProfileList>) + 'static,
) {
    let task = move |app: App| async move { profiles::list_mod_profiles(&app, game_arg(id)).await };
    ask(cx, "list-mod-profiles", task, move |cx, screens, list| then(cx, screens, list.ok()));
}

// Creates a mod profile with the given name for the game.
pub fn create_mod_profile(
    cx: &mut Cx<'_>,
    id: GameId,
    name: &str,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<ModProfile>) + 'static,
) {
    let name = name.to_string();
    let task = move |app: App| async move { profiles::create_mod_profile(&app, game_arg(id), name).await };
    act(cx, "create-mod-profile", Some("actions.failed.createProfile"), task, move |cx, screens, profile| {
        then(cx, screens, profile.ok());
    });
}

// Adds and removes mods in a profile and hands back the profile with its counts.
pub fn set_mod_profile_members(
    cx: &mut Cx<'_>,
    id: GameId,
    profile_id: &str,
    add: Vec<String>,
    remove: Vec<String>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<(ModProfile, ProfileCounts)>) + 'static,
) {
    let profile_id = profile_id.to_string();
    let task = move |app: App| async move {
        profiles::set_mod_profile_members(&app, game_arg(id), profile_id, add, remove).await
    };
    act(cx, "set-mod-profile-members", Some("actions.failed.updateProfile"), task, move |cx, screens, profile| {
        let counted = profile.ok().map(|profile| {
            let counts =
                ProfileCounts { mod_count: Some(profile.mod_count), resolved_count: Some(profile.resolved_count) };
            (profile, counts)
        });
        then(cx, screens, counted);
    });
}

// Deletes one of the game's mod profiles and tells the caller whether it worked.
pub fn delete_mod_profile(
    cx: &mut Cx<'_>,
    id: GameId,
    profile_id: &str,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static,
) {
    let profile_id = profile_id.to_string();
    let task = move |app: App| async move { profiles::delete_mod_profile(&app, game_arg(id), profile_id).await };
    act(cx, "delete-mod-profile", Some("actions.failed.deleteProfile"), task, move |cx, screens, deleted| {
        then(cx, screens, deleted.is_ok());
    });
}

// Applies a mod profile and hands back which mods were turned on, off, failed or missing.
pub fn apply_mod_profile(
    cx: &mut Cx<'_>,
    id: GameId,
    profile_id: &str,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<ApplyProfileResult>) + 'static,
) {
    let profile_id = Some(profile_id.to_string());
    let task = move |app: App| async move { profiles::apply_mod_profile(&app, game_arg(id), profile_id).await };
    act(cx, "apply-mod-profile", Some("actions.failed.applyProfile"), task, move |cx, screens, result| {
        then(cx, screens, result.ok());
    });
}

// Switches one mod on or off by id, noting it in the game's active profile, and hands back its folder or none.
pub fn set_profile_mod_on(
    cx: &mut Cx<'_>,
    id: GameId,
    mod_id: &str,
    on: bool,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<String>) + 'static,
) {
    let label = if on { "actions.failed.enableMod" } else { "actions.failed.disableMod" };
    let mod_id = mod_id.to_string();
    let task = move |app: App| async move { profiles::set_profile_mod_on(&app, game_arg(id), mod_id, on).await };
    act(cx, "set-profile-mod-on", Some(label), task, move |cx, screens, folder| then(cx, screens, folder.ok()));
}

// Turns mods on or off for one game and tells the caller whether it was saved.
pub fn set_game_mods_enabled(
    cx: &mut Cx<'_>,
    id: GameId,
    on: bool,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static,
) {
    let task = move |app: App| async move { backend_mods::set_game_mods_enabled(&app, game_arg(id), on).await };
    act(cx, "set-game-mods-enabled", Some("actions.failed.saveSetting"), task, move |cx, screens, saved| {
        then(cx, screens, saved.is_ok());
    });
}

// Has the updater look for missing mod tools right away, leaving the game's mods switch as it is.
pub fn fetch_mod_tools() {
    xxmi_tools::check_now();
}

// Deletes one of the game's mods by folder, and by mod id when one is known.
pub fn delete_mod(
    cx: &mut Cx<'_>,
    id: GameId,
    folder_name: &str,
    mod_id: Option<&str>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static,
) {
    let folder_name = folder_name.to_string();
    let mod_id = mod_id.filter(|id| !id.is_empty()).map(str::to_owned);
    let task = move |app: App| async move { files::delete_mod(&app, game_arg(id), folder_name, mod_id).await };
    act(cx, "delete-mod", Some("actions.failed.deleteMod"), task, move |cx, screens, deleted| {
        then(cx, screens, deleted.is_ok());
    });
}

// Puts back the game's previous mod loader version.
pub fn roll_back_mod_tools(cx: &mut Cx<'_>, id: GameId, then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static) {
    let task = move |app: App| async move { xxmi_tools::roll_back_tools(&app, game_arg(id)).await };
    act(cx, "roll-back-mod-tools", Some("actions.failed.rollBackModTools"), task, move |cx, screens, done| {
        then(cx, screens, done.is_ok());
    });
}

// ------------ Upscalers ------------
// A game's DLSS, FSR and XeSS files with the versions on offer, and swapping one kind to another version.

pub use crate::backend::mods::upscalers::{UpscalerFile, Upscalers};

// Reads the game's upscaler files, fetching the version list again when fresh, or none when the read failed.
pub fn read_upscalers(
    cx: &mut Cx<'_>,
    id: GameId,
    fresh: bool,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<Upscalers>) + 'static,
) {
    let game_id = id.as_str().to_string();
    let task = move |app: App| async move { upscaler_files::get_upscalers(&app, game_id, fresh).await };
    ask(cx, "get-upscalers", task, move |cx, screens, answer| then(cx, screens, answer.ok()));
}

// Swaps one kind of the game's upscaler files to a version or the game's own, handing back the new answer.
pub fn set_upscaler(
    cx: &mut Cx<'_>,
    id: GameId,
    kind: &str,
    pick: &str,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<Upscalers>) + 'static,
) {
    let (game_id, kind, pick) = (id.as_str().to_string(), kind.to_string(), pick.to_string());
    let task = move |app: App| async move { upscaler_files::set_upscaler(&app, game_id, kind, pick).await };
    act(cx, "set-upscaler", Some("actions.failed.swapUpscaler"), task, move |cx, screens, answer| {
        then(cx, screens, answer.ok());
    });
}

// ------------ Mods Folder ------------
// Opening and choosing the mods folder, and the progress of a mod install.

// Opens the game's mods folder.
pub fn open_mods_folder(cx: &mut Cx<'_>, id: GameId) {
    let task = move |app: App| async move { files::open_mods_folder(&app, game_arg(id)).await };
    act(cx, "open-mods-folder", Some("actions.failed.openModsFolder"), task, |_, _, _| {});
}

// Picks a new mods folder or resets it to the default, handing back the folder now in use.
fn mods_path(
    cx: &mut Cx<'_>,
    label: &'static str,
    pick: bool,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<String>) + 'static,
) {
    let task = move |app: App| async move { files::set_mods_path(&app, pick).await };
    act(cx, "set-mods-path", Some(label), task, move |cx, screens, path| then(cx, screens, path.ok().flatten()));
}

// Lets the player choose a new mods folder and hands back the folder now in use.
pub fn choose_mods_path(cx: &mut Cx<'_>, then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<String>) + 'static) {
    mods_path(cx, "actions.failed.changeModsFolder", true, then);
}

// Puts the mods folder back to the default and hands back the folder now in use.
pub fn reset_mods_path(cx: &mut Cx<'_>, then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<String>) + 'static) {
    mods_path(cx, "actions.failed.resetModsFolder", false, then);
}

pub use crate::backend::mods::ModProgress;

// Reads the id of the game whose loader settings changed.
pub fn mod_ini_changed(p: &Value) -> String {
    string(&p["gameId"])
}

// Reads the id of the game whose mod status changed, or none without one.
pub fn mods_status_changed(p: &Value) -> Option<String> {
    p.get("gameId").and_then(Value::as_str).filter(|id| !id.is_empty()).map(str::to_string)
}

// ------------ GameBanana Client ------------
// Talks to the backend to browse GameBanana: the mod feed, categories, mod pages, update checks, and installing a mod
// from a link.

// ------------ Feed and Pages ------------
// A page of the feed with its paging, the categories, a mod's own page, and what a failed feed tells the user.

pub use crate::backend::mods::gamebanana::{
    FeedPage, FeedQuery, GameBananaCategories, GameBananaCategory, GameBananaFile, GameBananaImage, GameBananaMod,
    GameBananaProfile, GameBananaSort, ModUpdate,
};

// Asks the backend for one page of a game's GameBanana mod feed.
pub fn game_banana_feed(
    cx: &mut Cx<'_>,
    game: GameId,
    q: FeedQuery,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Result<FeedPage, String>) + 'static,
) {
    let game_id = game.as_str().to_string();
    let task = move |app: App| async move { gamebanana::feed(&app, game_id, q).await };
    ask(cx, "gamebanana-feed", task, then);
}

#[derive(Clone, Debug, PartialEq)]
pub struct FeedError {
    pub title: String,
    pub text: String,
}

// Tells whether an error names an HTTP 429 or 5xx status, meaning GameBanana is busy.
fn http_busy(error: &str) -> bool {
    error.match_indices("HTTP ").any(|(at, _)| {
        let code = &error.as_bytes()[at + 5..];
        code.starts_with(b"429") || (code.len() >= 3 && code[0] == b'5' && code[1..3].iter().all(u8::is_ascii_digit))
    })
}

// Returns the title and text a failed feed shows, for unreachable, busy or other errors.
pub fn feed_error_text(error: &str) -> FeedError {
    let lower = error.to_lowercase();
    let unreachable = lower.starts_with("request error") || lower.contains("timed out");
    if error.is_empty() || unreachable || lower.contains("error sending request") {
        return FeedError { title: t("ipc.gamebanana.unreachable.title"), text: t("ipc.gamebanana.unreachable.text") };
    }
    if http_busy(error) || error.contains("Invalid JSON") || error.contains("empty response") {
        return FeedError { title: t("ipc.gamebanana.loadFailed"), text: t("ipc.gamebanana.busy") };
    }
    FeedError { title: t("ipc.gamebanana.loadFailed"), text: error.to_string() }
}

// Asks the backend for a game's GameBanana mod categories and characters, none when the read failed.
pub fn game_banana_categories(
    cx: &mut Cx<'_>,
    game: GameId,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, GameBananaCategories) + 'static,
) {
    let game_id = game.as_str().to_string();
    let task = move |app: App| async move { gamebanana::categories(&app, game_id).await };
    ask(cx, "gamebanana-categories", task, move |cx, screens, listed| then(cx, screens, listed.unwrap_or_default()));
}

// Asks the backend for a mod's GameBanana page, giving nothing when it failed.
pub fn game_banana_mod_profile(
    cx: &mut Cx<'_>,
    mod_id: i64,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<GameBananaProfile>) + 'static,
) {
    let task = move |_: App| async move { gamebanana::mod_profile(mod_id).await };
    act(cx, "gamebanana-mod-profile", Some("actions.failed.loadMod"), task, move |cx, screens, profile| {
        then(cx, screens, profile.ok());
    });
}

// ------------ Updates ------------
// Filling in missing thumbnails, which installed mods have a newer file, and updating one.

// Asks the backend to fill in missing thumbnails for a game's installed mods, handing back how many it filled in.
pub fn backfill_mod_thumbnails(
    cx: &mut Cx<'_>,
    game: &str,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, f64) + 'static,
) {
    let game_id = game.to_string();
    let task = move |app: App| async move { gamebanana::backfill_thumbnails(&app, game_id).await };
    ask(cx, "gamebanana-backfill-thumbnails", task, move |cx, screens, filled| {
        then(cx, screens, filled.map_or(0.0, |filled| filled as f64));
    });
}

// Asks the backend which of a game's installed mods have updates, forcing a fresh check if asked.
pub fn check_mod_updates(
    cx: &mut Cx<'_>,
    game: &str,
    force: bool,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<Vec<ModUpdate>>) + 'static,
) {
    let game_id = Some(game.to_string());
    let task = move |app: App| async move { gamebanana::check_updates(&app, game_id, force).await };
    ask(cx, "check-mod-updates", task, move |cx, screens, updates| then(cx, screens, updates.ok()));
}

// Updates an installed mod from GameBanana and gives back its folder name when it worked.
pub fn update_game_banana_mod(
    cx: &mut Cx<'_>,
    game: GameId,
    mod_id: &str,
    file_id: Option<i64>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<String>) + 'static,
) {
    let mod_id = mod_id.to_string();
    let task = move |app: App| async move { gamebanana::update_mod(&app, game_arg(game), mod_id, file_id).await };
    act(cx, "update-gamebanana-mod", Some("actions.failed.updateMod"), task, move |cx, screens, folder| {
        then(cx, screens, folder.ok().flatten());
    });
}

// ------------ Installing ------------
// What an install is called, putting a mod in from GameBanana, and stopping a download.

// Returns what an install is called, adding the file's name when the mod has several files.
pub fn install_label(mod_name: &str, file_count: usize, file_name: &str) -> String {
    if file_count < 2 {
        return mod_name.to_string();
    }
    let base = match file_name.rfind('.') {
        Some(dot) if dot + 1 < file_name.len() => &file_name[..dot],
        _ => file_name,
    };
    let base = base.trim();
    if base.is_empty() {
        mod_name.to_string()
    } else {
        format!("{mod_name} ({base})")
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum ModInstall {
    Installed { installed: Vec<String>, already_installed: bool },
    Cancelled,
    Failed(String),
}

// Reads whether a mod install finished, was cancelled or failed, with its reason.
pub(super) fn mod_install(outcome: Result<gamebanana::ModInstall, String>) -> ModInstall {
    match outcome {
        Ok(gamebanana::ModInstall::Installed { installed, already_installed }) => {
            ModInstall::Installed { installed, already_installed }
        }
        Ok(gamebanana::ModInstall::Cancelled) => ModInstall::Cancelled,
        Err(error) if error.is_empty() => ModInstall::Failed(t("ipc.gamebanana.installUnfinished")),
        Err(error) => ModInstall::Failed(error),
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct InstallRequest {
    pub mod_id: i64,
    pub file_id: i64,
    pub mod_name: String,
    pub thumbnail_url: Option<String>,
}

// Builds the install for a mod file, where an id that is not positive is refused by the backend.
pub(super) fn install_args(game: GameId, request: &InstallRequest) -> gamebanana::InstallArgs {
    gamebanana::InstallArgs {
        game_id: game_arg(game),
        mod_id: u64::try_from(request.mod_id).unwrap_or(0),
        file_id: u64::try_from(request.file_id).unwrap_or(0),
        title: request.mod_name.clone(),
        thumbnail: request.thumbnail_url.clone(),
    }
}

// Installs a mod file from GameBanana for a game, switched off, and reports how it went.
pub fn install_game_banana_mod(
    cx: &mut Cx<'_>,
    game: GameId,
    request: &InstallRequest,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, ModInstall) + 'static,
) {
    let args = install_args(game, request);
    let task = move |app: App| async move { gamebanana::install(&app, args).await };
    ask(cx, "install-gamebanana-mod", task, move |cx, screens, outcome| then(cx, screens, mod_install(outcome)));
}

// Stops a game's GameBanana mod download that is under way.
pub fn cancel_game_banana_install(cx: &mut Cx<'_>, game: GameId) {
    let game_id = game.as_str().to_string();
    let task = move |app: App| async move { gamebanana::cancel_install(&app, game_id).await };
    act(cx, "cancel-gamebanana-install", Some("actions.failed.cancelModDownload"), task, |_, _, _| {});
}
