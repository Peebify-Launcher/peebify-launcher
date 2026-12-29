// ------------ Game Manager ------------
// Tracks which games are running for the rest of the launcher, and reads installed versions off disk.
// Also answers the launch, running game, kill game, Steam, update check and game link commands.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use peebify_helpers::common::process::Owned;
use peebify_helpers::front_end;
use serde_json::{json, Value};

use crate::backend::downloads::manifest;
use crate::backend::downloads::validator::GAME_CONFIG_FILE;
use crate::backend::library::playtime::{PlaytimeTracker, ProcessIdentity};
use crate::backend::library::game_profiles::GameProfile;
use crate::backend::library::{game_profiles, steam};
use crate::backend::mods::{self, fps_unlock, xxmi};
use crate::backend::overlay::windows::{game_windows, GameWindows};
use crate::backend::system::host::{self, App};
use crate::backend::system::{config, fs_util, platform, process};
use crate::backend::{err_response, ok_with};
use crate::views::text::{tv, Arg};

const PROCESS_MONITOR_INTERVAL: Duration = Duration::from_secs(1);
const PID_RECONFIRM_INTERVAL: Duration = Duration::from_secs(12);
const LAUNCH_CONFIRM_TIMEOUT: Duration = Duration::from_secs(90);
const STEAM_LAUNCH_CONFIRM_TIMEOUT: Duration = Duration::from_secs(6 * 60);
const CUSTOM_LAUNCH_CONFIRM_TIMEOUT: Duration = Duration::from_secs(6 * 60);
const STEAM_UPDATE_WATCH_TIMEOUT: Duration = Duration::from_secs(3 * 60 * 60);
const PASSIVE_WATCH_PROBE_INTERVAL: Duration = Duration::from_secs(5);
const LAUNCH_FAILED_GRACE: Duration = Duration::from_secs(3);
const LAUNCH_HANDOFF_MAX_WAIT: Duration = Duration::from_secs(10 * 60);
const LAUNCH_NEVER_STARTED: &str = "The game never started. It may have been cancelled at the Windows permission prompt or blocked by security software.";
const STEAM_LAUNCH_NEVER_STARTED: &str = "Steam never started the game. Check Steam for an update or a prompt.";
const STEAM_LAUNCH_STILL_WAITING: &str = "Steam hasn't started the game yet, check for updates or a prompt in Steam. \
    Peebify will start tracking your session when the game opens";
pub(super) const UPDATE_CACHE_TIMEOUT: Duration = Duration::from_secs(5 * 60);
const MISSING_GRACE: Duration = Duration::from_secs(10);
const STUCK_GRACE: Duration = Duration::from_secs(45);

struct GameSession {
    proc_name: String,
    pid: Option<u32>,
    started_at: Option<i64>,
    last_pid_reconfirm: Instant,
    launch_deadline: Option<Instant>,
    passive: bool,
    via_steam: bool,
    handed_off: bool,
    last_seen_ms: i64,
    missing_since: Option<Instant>,
    next_probe: Instant,
    end_watch: Option<ProcessWait>,
    shown_by: Option<u32>,
    stuck_since: Option<Instant>,
}

impl GameSession {
    // Starts a session for a game's process that has not been seen running yet.
    fn new(proc_name: String) -> Self {
        Self {
            proc_name,
            pid: None,
            started_at: None,
            last_pid_reconfirm: Instant::now(),
            launch_deadline: None,
            passive: false,
            via_steam: false,
            handed_off: true,
            last_seen_ms: 0,
            missing_since: None,
            next_probe: Instant::now(),
            end_watch: None,
            shown_by: None,
            stuck_since: None,
        }
    }

    // Follows a running game's windows, telling when it closed them long ago but its process hangs instead of ending.
    fn stuck_on_exit(&mut self, windows: GameWindows, now: Instant) -> bool {
        match windows {
            GameWindows::Gone if self.shown_by.is_some() => {
                let since = *self.stuck_since.get_or_insert(now);
                return now.saturating_duration_since(since) >= STUCK_GRACE;
            }
            GameWindows::Shown(thread) => self.shown_by = Some(thread),
            GameWindows::Answering | GameWindows::Gone => {}
        }
        self.stuck_since = None;
        false
    }

    // Tells whether the game's process has been seen running in this session.
    fn is_running(&self) -> bool {
        self.started_at.is_some()
    }

    // Tells whether this tick should look for the process, slowing idle passive watches down.
    fn probe_due(&mut self, now: Instant) -> bool {
        if !self.passive || self.is_running() {
            return true;
        }
        if now < self.next_probe {
            return false;
        }
        self.next_probe = now + PASSIVE_WATCH_PROBE_INTERVAL;
        true
    }

    // Tells whether the session counts as an active game, which an idle passive watch does not.
    fn counts_as_active(&self) -> bool {
        !self.passive || self.is_running()
    }

    // Returns how long to wait before the next look, resting while Windows watches the process end.
    fn next_check(&mut self) -> Duration {
        if self.passive && !self.is_running() {
            return PASSIVE_WATCH_PROBE_INTERVAL;
        }
        let Some(pid) = self.pid.filter(|_| self.is_running() && self.missing_since.is_none()) else {
            self.end_watch = None;
            return PROCESS_MONITOR_INTERVAL;
        };
        if self.end_watch.as_ref().is_none_or(|watch| watch.pid != pid) {
            self.end_watch = ProcessWait::start(pid);
        }
        match &self.end_watch {
            Some(watch) if watch.ended_ms().is_none() && self.stuck_since.is_none() => PID_RECONFIRM_INTERVAL,
            _ => PROCESS_MONITOR_INTERVAL,
        }
    }
}

enum Transition {
    None,
    Started,
    Stopped { duration_ms: i64, ended_ms: i64 },
    LaunchFailed,
    SteamStillStarting,
    WatchExpired,
}

#[derive(Default)]
struct Monitor {
    sessions: HashMap<String, GameSession>,
    task: Option<tokio::task::JoinHandle<()>>,
}

pub struct GameManager {
    pub(super) app: App,
    pub playtime: PlaytimeTracker,
    monitor: Mutex<Monitor>,
    launching: Mutex<HashSet<String>>,
    pub(super) update_cache: Mutex<HashMap<String, (Value, Instant)>>,
    pub(super) update_locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

pub(crate) struct LaunchingGuard {
    manager: Arc<GameManager>,
    game_id: String,
}

impl Drop for LaunchingGuard {
    // Clears the game's launching mark, refreshes the tray menu and shows a closed launcher if the start failed.
    fn drop(&mut self) {
        self.manager.launching.lock().remove(&self.game_id);
        if let Some(state) = self.manager.app.try_backend() {
            state.window.update_tray_menu();
            self.manager.reopen_if_closed();
        }
    }
}

impl GameManager {
    // Creates the game manager with no sessions, launches or cached update checks.
    pub fn new(app: App) -> Arc<Self> {
        Arc::new(Self {
            app,
            playtime: PlaytimeTracker::new(),
            monitor: Mutex::new(Monitor::default()),
            launching: Mutex::new(HashSet::new()),
            update_cache: Mutex::new(HashMap::new()),
            update_locks: Mutex::new(HashMap::new()),
        })
    }

    // Marks a game as starting until the guard goes, or returns nothing when it already is.
    pub(crate) fn mark_launching(self: &Arc<Self>, game_id: &str) -> Option<LaunchingGuard> {
        let marked = self.launching.lock().insert(game_id.to_string());
        marked.then(|| LaunchingGuard { manager: Arc::clone(self), game_id: game_id.to_string() })
    }

    // Shows a launcher closed for a game that failed to start, unless another game is starting or running.
    fn reopen_if_closed(&self) {
        if !self.is_any_game_active() {
            self.app.backend().window.reopen_after_failed_launch();
        }
    }

    // Tells whether the game is launching, running or being actively watched.
    pub fn is_game_active_id(&self, game_id: &str) -> bool {
        self.monitor.lock().sessions.get(game_id).is_some_and(GameSession::counts_as_active)
            || self.launching.lock().contains(game_id)
    }

    // Tells whether any game is launching, running or being actively watched.
    pub fn is_any_game_active(&self) -> bool {
        !self.launching.lock().is_empty() || self.monitor.lock().sessions.values().any(GameSession::counts_as_active)
    }

    // Tells whether some other game is launching, running or being actively watched.
    fn has_other_session(&self, game_id: &str) -> bool {
        self.monitor.lock().sessions.iter().any(|(id, session)| id != game_id && session.counts_as_active())
            || self.launching.lock().iter().any(|id| id != game_id)
    }

    // Tells whether any game's process is running right now.
    pub fn is_game_running(&self) -> bool {
        self.monitor.lock().sessions.values().any(GameSession::is_running)
    }

    // Tells whether this game's process is running right now.
    pub fn is_game_running_id(&self, game_id: &str) -> bool {
        self.monitor.lock().sessions.get(game_id).is_some_and(GameSession::is_running)
    }

    // Returns the process id of the running game, or nothing when it is not running or unknown.
    pub fn running_pid(&self, game_id: &str) -> Option<u32> {
        self.monitor.lock().sessions.get(game_id).filter(|s| s.is_running()).and_then(|s| s.pid)
    }

    // Returns one running game's id and process id, or nothing when no game runs.
    pub fn running_game(&self) -> Option<(String, Option<u32>)> {
        self.monitor.lock().sessions.iter().find(|(_, s)| s.is_running()).map(|(id, s)| (id.clone(), s.pid))
    }

    // Returns the ids of every running game, sorted.
    fn running_games(&self) -> Vec<String> {
        let mut games: Vec<String> =
            self.monitor.lock().sessions.iter().filter(|(_, s)| s.is_running()).map(|(id, _)| id.clone()).collect();
        games.sort();
        games
    }

    // Returns the launcher's shared config.
    pub(super) fn config(&self) -> Arc<crate::backend::system::config::LauncherConfig> {
        self.app.backend().config.clone()
    }

    // Returns the id of the game selected in the launcher.
    fn active_game_id(&self) -> String {
        self.config().active_game_id()
    }

    // Returns the given game id, or the selected game when none is given.
    pub(super) fn resolve_game_id(&self, target: Option<&str>) -> String {
        match target {
            Some(id) if !id.is_empty() => id.to_string(),
            _ => self.active_game_id(),
        }
    }

    // Puts a pak game's mods in its folder before it starts, or takes them out, saying so when they could not go in.
    async fn place_pak_mods(&self, profile_id: &str, profile: &'static GameProfile, install_root: &Path) {
        let active = mods::active_for(&self.app, profile_id, profile);
        if active {
            mods::files::log_launch_state(&self.app, profile_id, profile);
            if mods::take_update_notice(&self.app, profile_id) {
                self.emit_game_event("mods-notice", json!({ "gameId": profile_id, "kind": "gameUpdated" })).await;
            }
        }
        let (step, e) = match mods::tidy_pak_mods(&self.app, profile_id, install_root).await {
            Ok(count) if count > 0 && game_profiles::mod_staging_only(profile) => {
                static TOLD: std::sync::Once = std::sync::Once::new();
                TOLD.call_once(|| {
                    let payload = json!({ "gameId": profile_id, "kind": "stagedOnly" });
                    let _ = self.app.emit("mods-notice", payload);
                });
                return;
            }
            Ok(_) => return,
            Err(failure) => failure,
        };
        log::error!("mods: {e}");
        if step == mods::PakStep::Sync {
            if let Some(target) = mods::paks::target_for(profile, install_root) {
                let _ = host::spawn_blocking(move || mods::paks::clear(&target)).await;
            }
        }
        let (channel, payload) = mods::pak_failure_event(step, profile_id, &e);
        self.emit_game_event(channel, payload).await;
    }

    // Tells whether mods are on for a game whose mod tools are missing.
    fn lacks_mod_tools(&self, profile_id: &str, profile: &GameProfile) -> bool {
        mods::wanted_for(&self.app, profile_id, profile) && !mods::active_for(&self.app, profile_id, profile)
    }

    // Gets a modded game's missing mod tools and tells why it must start without its mods when they can't be had.
    async fn missing_mod_tools(&self, profile_id: &str, profile: &GameProfile) -> Option<String> {
        if !self.lacks_mod_tools(profile_id, profile) {
            return None;
        }
        xxmi::fetch_missing(&self.app, &mods::toolchain_root(&self.app), profile).await.err()
    }

    // Sends an event to the UI, logging when it cannot be sent.
    async fn emit_game_event(&self, channel: &str, payload: Value) {
        if let Err(e) = self.app.emit(channel, payload.clone()) {
            log::warn!("failed to emit '{channel}': {e}");
        }
    }

    // Returns the graphics API the game will launch with, forcing DX11 while mods need it.
    pub(crate) fn graphics_api(&self, profile_id: &str, profile: &GameProfile) -> Option<String> {
        if mods::active_for(&self.app, profile_id, profile) && !game_profiles::mod_force_dx11_args(profile).is_empty() {
            return Some("dx11".to_string());
        }
        let by_api = profile.graphics_api?;
        Some(match self.config().get(&format!("games.{profile_id}.graphicsApi")) {
            Value::String(s) if by_api.args_of(&s).is_some() => s,
            _ => by_api.default.to_string(),
        })
    }

    // Returns the launch arguments for the chosen graphics API, or none when the game has no choice.
    fn graphics_api_args(&self, profile_id: &str, profile: &GameProfile) -> Vec<String> {
        if mods::active_for(&self.app, profile_id, profile) {
            let forced = game_profiles::mod_force_dx11_args(profile);
            if !forced.is_empty() {
                log::info!("Mods are on for {profile_id} — forcing DX11 ({forced:?})");
                return forced;
            }
        }

        let Some(by_api) = profile.graphics_api else {
            return Vec::new();
        };
        let Some(choice) = self.graphics_api(profile_id, profile) else {
            return Vec::new();
        };
        by_api.args_of(&choice).map(|args| args.iter().map(|a| a.to_string()).collect()).unwrap_or_default()
    }

    // Finds the game's real install folder under its saved path and saves it when it differs.
    pub(crate) async fn resolve_install_root(
        &self,
        profile_id: &str,
        profile: &'static GameProfile,
    ) -> Option<PathBuf> {
        let game_path_str = match self.config().get(&format!("games.{profile_id}.gamePath")) {
            Value::String(s) if !s.is_empty() => s,
            _ => {
                log::debug!("{profile_id} has no configured game path");
                return None;
            }
        };

        let game_path_for_walk = game_path_str.clone();
        let install_root = host::spawn_blocking(move || {
            if let Some(markers) = game_profiles::install_root_markers(profile) {
                game_profiles::find_install_root_by_marker(Path::new(&game_path_for_walk), markers, 4)
            } else {
                game_profiles::find_game_install_root(
                    Path::new(&game_path_for_walk),
                    game_profiles::executable_name(profile),
                    4,
                )
            }
        })
        .await
        .ok()
        .flatten();

        let Some(install_root) = install_root else {
            log::error!("Game executable not found under {game_path_str}");
            return None;
        };
        let install_root_str = install_root.to_string_lossy().to_string();
        if install_root_str != game_path_str {
            log::info!("Resolved {profile_id} install root: {install_root_str}");
            config::set_config_value(&self.app, &format!("games.{profile_id}.gamePath"), json!(install_root_str));
        }
        Some(install_root)
    }

    // Tells the UI whether the game is a Steam copy and whether Steam was found.
    pub async fn steam_install_info(&self, target_game_id: Option<&str>) -> SteamCopy {
        let game_id = self.resolve_game_id(target_game_id);
        let profile = game_profiles::profile(&game_id);
        let profile_id = game_profiles::profile_id(profile).to_string();

        let root = match steam::app_id(profile) {
            Some(_) => self.resolve_install_root(&profile_id, profile).await,
            None => None,
        };
        let is_steam_install = root.as_deref().is_some_and(|root| steam::detect(root, profile).is_some());
        SteamCopy {
            is_steam_install,
            steam_found: is_steam_install && steam::steam_exe().is_some(),
            in_library: root.is_some_and(|root| steam::in_library(&root, profile).is_some()),
            takeover: profile.steam_takeover,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct SteamCopy {
    pub is_steam_install: bool,
    pub steam_found: bool,
    pub in_library: bool,
    pub takeover: bool,
}

// ------------ Version Helpers ------------
// Reads the installed version off disk, which differs by game (a config file, an ini, a manifest).

// Reads the version from the install's game config file, or nothing when it is missing.
pub(in crate::backend) fn local_game_version_at(install_path: &Path) -> Option<String> {
    let text = std::fs::read_to_string(install_path.join(GAME_CONFIG_FILE)).ok()?;
    let config: Value = serde_json::from_str(&text).ok()?;
    fs_util::json_version(&config["version"])
}

// Returns the installed version the game's publisher reads off disk, or nothing without a path.
pub(in crate::backend) fn local_game_version_for(profile: &GameProfile, game_path: &str) -> Option<String> {
    (!game_path.is_empty()).then(|| manifest::publisher(profile).installed_version(Path::new(game_path))).flatten()
}

// Returns the message shown when a game cannot launch because it is being updated, repaired or moved.
fn busy_launch_message(display_name: &str, op: &str) -> String {
    let doing = match op {
        "repair" => "being repaired",
        "move" => "being moved",
        _ => "being updated",
    };
    format!("{display_name} is {doing}. Launch it when that finishes.")
}

// Joins game ids into one line for the log, or none when the list is empty.
fn describe_games(ids: &[String]) -> String {
    if ids.is_empty() {
        "none".to_string()
    } else {
        ids.join(", ")
    }
}

// Returns the game's shared update check lock, creating it on first use.
pub(super) fn flight_lock(
    locks: &Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    game_id: &str,
) -> Arc<tokio::sync::Mutex<()>> {
    Arc::clone(locks.lock().entry(game_id.to_string()).or_default())
}

// Tells whether a cached update check may answer, which a forced one allows only if newer.
pub(super) fn reuse_cached_check(force_check: bool, cached_at: Instant, requested_at: Instant) -> bool {
    !force_check || cached_at >= requested_at
}

// Returns the installed version for the log, or why there is none.
pub(super) fn local_version_label(local_version: Option<&str>, has_game_path: bool) -> String {
    match local_version {
        Some(version) => version.to_string(),
        None if has_game_path => "unknown (no version file)".to_string(),
        None => "not installed".to_string(),
    }
}

// ------------ Command Handlers ------------
// The thin functions the UI's launch, running game, Steam, update check and game link commands call into.

// Returns the launcher's game manager.
fn game(app: &App) -> Arc<GameManager> {
    app.backend().game.clone()
}

// Refuses a game id that names no known game, letting an empty id stand for the active game.
fn known_or_active(game_id: &str) -> Result<Option<&str>, String> {
    match crate::backend::unknown_game_refusal(Some(game_id)) {
        Some(refusal) => Err(crate::backend::refusal_text(&refusal)),
        None => Ok(Some(game_id).filter(|id| !id.is_empty())),
    }
}

// Handles the launch command, refusing unknown games, and tells whether Steam runs the game.
pub(crate) async fn launch_game(app: &App, game_id: &str) -> Result<Launched, String> {
    let target = known_or_active(game_id)?;
    let reply = crate::backend::reply_result(game(app).launch_game(target, false).await)?;
    Ok(Launched { via_steam: reply.get("viaSteam") == Some(&Value::Bool(true)) })
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Launched {
    pub via_steam: bool,
}

// Lists the ids of every running game.
pub(crate) fn get_running_game(app: &App) -> Vec<String> {
    game(app).running_games()
}

// Handles the kill game command, refusing a missing or unknown game.
pub(crate) async fn kill_game(app: &App, game_id: &str) -> Result<(), String> {
    if game_id.is_empty() {
        return Err("No game was named.".to_string());
    }
    known_or_active(game_id)?;
    crate::backend::reply_result(game(app).kill_game(game_id).await).map(drop)
}

// Handles the Steam install question for a game, refusing unknown games.
pub(crate) async fn get_steam_install(app: &App, game_id: &str) -> Result<SteamCopy, String> {
    let target = known_or_active(game_id)?;
    Ok(game(app).steam_install_info(target).await)
}

// Handles the update check command, treating a forced check as a manual one.
pub(crate) async fn check_for_updates(app: &App, game_id: &str, force: bool) -> Result<GameUpdate, String> {
    let target = known_or_active(game_id)?;
    let reason = if force { "manual" } else { "ui" };
    game_update(&game(app).check_for_updates(force, target, reason).await)
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct PreDownload {
    pub version: String,
    pub bytes: Option<f64>,
    pub done: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct GameUpdateVersions {
    pub current_version: Option<String>,
    pub latest_version: Option<String>,
    pub predownload: Option<PreDownload>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct GameUpdate {
    pub available: bool,
    pub versions: GameUpdateVersions,
}

// Reads the pre-download an update check offers, or none when no version is named.
fn predownload_of(check: &Value) -> Option<PreDownload> {
    let offer = check.get("predownload")?;
    let version = offer.get("version").and_then(Value::as_str).filter(|v| !v.trim().is_empty())?.to_string();
    let bytes = offer.get("downloadBytes").and_then(Value::as_f64).filter(|b| *b > 0.0);
    Some(PreDownload { version, bytes, done: offer.get("done") == Some(&Value::Bool(true)) })
}

// Reads the current and latest versions and any pre-download offer from an update check.
pub(crate) fn update_versions(check: &Value) -> GameUpdateVersions {
    let version = |name: &str| check.get(name).and_then(Value::as_str).map(str::to_string);
    let (current_version, latest_version) = (version("currentVersion"), version("latestVersion"));
    GameUpdateVersions { current_version, latest_version, predownload: predownload_of(check) }
}

// Reads an update check into whether one is available and its versions, or the check's error.
pub(crate) fn game_update(check: &Value) -> Result<GameUpdate, String> {
    if check.get("success") == Some(&Value::Bool(false)) || check.is_null() {
        let error = crate::backend::refusal_text(check);
        return Err(if error.is_empty() { crate::views::text::t("ipc.updateServerNoAnswer") } else { error });
    }
    let available = check.get("updateAvailable") == Some(&Value::Bool(true));
    Ok(GameUpdate { available, versions: update_versions(check) })
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Social {
    pub platform: String,
    pub url: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct CommunityTool {
    pub name: String,
    pub url: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct GameLinks {
    pub socials: Vec<Social>,
    pub community_tools: Vec<CommunityTool>,
}

// Returns every game's social links and official and community tools.
pub(crate) fn get_game_links() -> HashMap<String, GameLinks> {
    let mut links = HashMap::new();
    for id in game_profiles::GAME_IDS {
        let profile = game_profiles::profile(id);
        let socials = profile
            .social_urls
            .iter()
            .filter(|(_, url)| !url.is_empty())
            .map(|(platform, url)| Social { platform: platform.to_string(), url: url.to_string() })
            .collect();
        let tools = profile
            .official_tools
            .iter()
            .chain(profile.community_tools)
            .map(|tool| CommunityTool { name: tool.name.to_string(), url: tool.url.to_string() })
            .collect();

        links.insert(id.to_string(), GameLinks { socials, community_tools: tools });
    }
    links
}

// Opens the game's install folder, failing when no path is saved.
pub(crate) async fn open_game_folder(app: &App, game_id: &str) -> Result<(), String> {
    let profile = crate::backend::known_profile_or_error(app, Some(game_id))
        .map_err(|refusal| crate::backend::refusal_text(&refusal))?;
    let game_path = app.backend().config.get(&format!("games.{}.gamePath", game_profiles::profile_id(profile)));
    let game_path = game_path.as_str().unwrap_or("");
    if game_path.is_empty() {
        return Err("Game path not configured.".to_string());
    }
    crate::backend::system::fs_util::dialog::open_folder(Path::new(game_path)).map_err(|e| {
        log::error!("open-game-folder: {e}");
        e
    })
}

// ------------ Launching Games ------------
// Works out the install folder, launch arguments, FPS unlocker, mods and Steam or custom launcher hand off, then starts the game and begins watching it.

impl GameManager {
    // Starts a game with its mods, FPS unlocker and launcher of choice, or adopts a copy already running.
    pub async fn launch_game(self: &Arc<Self>, target_game_id: Option<&str>, from_outside: bool) -> Value {
        let game_id = self.resolve_game_id(target_game_id);
        let profile = game_profiles::profile(&game_id);
        let profile_id = game_profiles::profile_id(profile).to_string();
        let display_name = game_profiles::display_name(profile).to_string();

        match self.monitor.lock().sessions.get(&profile_id) {
            Some(session) if session.is_running() => {
                log::warn!("Launch attempted while {profile_id} is already running");
                return err_response(format!("{display_name} is already running."));
            }
            Some(session) if session.passive => {}
            Some(_) => {
                log::warn!("Launch attempted while {profile_id} is still starting");
                return err_response(format!("{display_name} is already starting."));
            }
            None => {}
        }
        if let Some(op) = self.app.backend().engine.queue.launch_blocker(&profile_id) {
            log::warn!("Launch attempted while a {op} for {profile_id} is queued or running");
            return err_response(busy_launch_message(&display_name, &op));
        }
        if super::file_ops::is_uninstalling(&profile_id) {
            log::warn!("Launch refused: {profile_id} is being uninstalled");
            return err_response(format!("{display_name} is being uninstalled."));
        }
        if self.update_left_unfinished(&profile_id) {
            log::warn!("Launch refused: the last update of {profile_id} didn't finish");
            return err_response(format!(
                "{display_name}'s last update didn't finish. Finish the update before playing."
            ));
        }
        let Some(_launching) = self.mark_launching(&profile_id) else {
            log::warn!("Launch attempted while {profile_id} is still starting");
            return err_response(format!("{display_name} is already starting."));
        };
        self.app.backend().window.update_tray_menu();

        let Some(install_root) = self.resolve_install_root(&profile_id, profile).await else {
            return err_response("Game executable not found. Run a full repair from Settings.");
        };

        let proc_name = game_profiles::client_process_name(profile).to_string();
        if let Some(pid) = process::find_by_name_under(&proc_name, &install_root).await {
            log::info!(
                "{profile_id} is already running outside Peebify (pid {pid}), tracking it instead of starting another copy"
            );
            if self.adopt_running(&profile_id, proc_name, pid) {
                self.handle_game_started(&profile_id).await;
                if mods::wanted_for(&self.app, &profile_id, profile) {
                    let message = format!(
                        "{display_name} was already running, so mods didn't load. Close the game and launch it from \
                         Peebify to play with mods"
                    );
                    log::warn!("mods: {message}");
                    self.emit_game_event(
                        "mods-load-failed",
                        json!({ "gameId": profile_id, "error": "The game was already running.", "message": message }),
                    )
                    .await;
                }
            }
            return ok_with(json!({ "viaSteam": false }));
        }

        let tools_missing = self.missing_mod_tools(&profile_id, profile).await;
        let shaders = self.app.backend().shaders.clone();
        shaders.before_launch(&profile_id).await;
        crate::backend::mods::upscalers::reapply(&self.app, &profile_id).await;
        let tools_missing = tools_missing.filter(|_| self.lacks_mod_tools(&profile_id, profile));

        let publisher = manifest::publisher(profile);
        let (readied, app, root) = (Arc::clone(&publisher), self.app.clone(), install_root.clone());
        let _ = host::spawn_blocking(move || readied.before_launch(&app, profile, &root)).await;
        let (executable_path, mut launch_args) = game_profiles::resolve_launch(&install_root, profile);
        launch_args.extend(self.graphics_api_args(&profile_id, profile));
        launch_args.extend(publisher.launch_args(&self.app, profile, &install_root));
        if let Value::String(custom) = self.config().get(&format!("games.{profile_id}.launchArgs")) {
            launch_args.extend(split_launch_args(&custom));
        }

        if !executable_path.exists() {
            log::error!("Game executable not found at {}", executable_path.display());
            return err_response("Game executable not found. Run a full repair from Settings.");
        }

        let args_suffix = if launch_args.is_empty() { String::new() } else { format!(" {}", launch_args.join(" ")) };

        let custom_launcher = self.custom_launcher(&profile_id);
        let steam_target = match custom_launcher {
            Some(_) => None,
            None => self.steam_launch_target(&profile_id, &install_root, profile),
        };
        let (via_steam, with_overlay) = match profile.steam_takeover {
            true => (None, steam_target),
            false => (steam_target, None),
        };
        if let Some(refusal) = publisher.launch_refusal(&self.app, profile, &install_root, via_steam.is_some()) {
            return err_response(refusal);
        }
        if fps_unlock::raises_setting(&self.app, &profile_id, profile) {
            let (publisher, root) = (Arc::clone(&publisher), install_root.clone());
            let raised = host::spawn_blocking(move || publisher.set_frame_rate(profile, &root))
                .await
                .unwrap_or_else(|e| Err(e.to_string()));
            if let Err(e) = raised {
                fps_unlock::report_failure(&self.app, &profile_id, &e);
            }
        }
        let steam_launch = via_steam.is_some();
        let steam_starts = profile.steam_start && with_overlay.is_some();
        let loader_wait = if custom_launcher.is_some() {
            CUSTOM_LAUNCH_CONFIRM_TIMEOUT
        } else if via_steam.is_some() || steam_starts {
            STEAM_LAUNCH_CONFIRM_TIMEOUT
        } else {
            LAUNCH_CONFIRM_TIMEOUT
        };
        let steam_copy = steam::detect(&install_root, profile).is_some();
        let parent_launch = match game_profiles::launch_parent(profile) {
            Some(name) if custom_launcher.is_none() && via_steam.is_none() && !steam_copy => {
                match through_launch_parent(&self.app, profile, name).await {
                    Ok(parent) => Some(parent),
                    Err(e) => {
                        log::error!("Could not prepare the launch parent for {profile_id}: {e}");
                        return err_response(format!("{display_name} couldn't be started: {e}"));
                    }
                }
            }
            _ => None,
        };
        let front_end_launch = match game_profiles::front_end(profile, &executable_path) {
            Some(spec)
                if custom_launcher.is_none() && via_steam.is_none() && !steam_copy && parent_launch.is_none() =>
            {
                Some(through_front_end(profile, &spec, &install_root, &executable_path, &launch_args))
            }
            _ => None,
        };

        let kept_out = {
            let programs: Vec<&Path> = match (&custom_launcher, &via_steam, &parent_launch, &front_end_launch) {
                (Some(launcher), _, _, _) => vec![launcher.as_path()],
                (None, Some(_), _, _) => Vec::new(),
                (None, None, Some(parent), _) => vec![executable_path.as_path(), parent.as_path()],
                (None, None, None, Some(plan)) => vec![plan.launcher.as_path()],
                (None, None, None, None) if steam_starts => Vec::new(),
                (None, None, None, None) => vec![executable_path.as_path()],
            };
            from_outside && platform::is_elevated() && !process::beyond_user(&programs)
        };
        if kept_out {
            log::warn!(
                "[launch] {profile_id} was asked for from outside Peebify and would start with administrator rights \
                 from a folder others can change, so it waits for Play"
            );
            let error = crate::views::text::t("app.launchFailed.pressPlay");
            return json!({ "success": false, "error": error, "pressPlay": true });
        }

        if let Some((steam_exe, _)) = &with_overlay {
            steam::wake(steam_exe).await;
        }
        let steam_run = match &with_overlay {
            Some((steam_exe, app_id)) if steam_starts => {
                match steam::ready_to_start(&self.app, profile, steam_exe).await {
                    Ok(run_id) => Some((steam_exe.clone(), app_id.clone(), run_id)),
                    Err(e) => {
                        log::error!("{profile_id} could not be readied for a start by Steam: {e}");
                        return err_response(e);
                    }
                }
            }
            _ => None,
        };

        let mut mods_armed = false;
        if game_profiles::mod_pak_dir(profile).is_some() {
            self.place_pak_mods(&profile_id, profile, &install_root).await;
        } else if let Some(e) = tools_missing {
            log::error!("The mod tools for {profile_id} are missing, so it starts without mods: {e}");
            self.emit_game_event("mods-load-failed", json!({ "gameId": profile_id, "error": e })).await;
        } else if mods::wanted_for(&self.app, &profile_id, profile) {
            let state = self.app.backend();
            let root = xxmi::root(&state.config, &state.user_data);
            mods::files::log_launch_state(&self.app, &profile_id, profile);
            if mods::take_update_notice(&self.app, &profile_id) {
                self.emit_game_event("mods-notice", json!({ "gameId": profile_id, "kind": "gameUpdated" })).await;
            }

            let adjusted = {
                let (config, game_id) = (state.config.clone(), profile_id.clone());
                let (root_dir, exe) = (install_root.clone(), executable_path.clone());
                host::spawn_blocking(move || {
                    crate::backend::mods::game_settings::apply(profile, &config, &game_id, &root_dir, &exe)
                })
                .await
                .unwrap_or_else(|e| Err(e.to_string()))
            };
            if let Err(e) = adjusted {
                log::warn!("mods: could not adjust {profile_id}'s game settings: {e}");
                let message =
                    format!("{display_name} is starting with its own settings, so some mods may not look right. {e}");
                self.emit_game_event(
                    "mods-notice",
                    json!({ "gameId": profile_id, "kind": "settings", "message": message }),
                )
                .await;
            }

            if custom_launcher.is_some() && !game_profiles::mod_force_dx11_args(profile).is_empty() {
                log::warn!("mods: {profile_id} needs DX11 for mods, which its custom launcher isn't told");
                if state.config.get(&mods::dx11_notice_key(&profile_id)) != Value::Bool(true) {
                    self.emit_game_event("mods-notice", json!({ "gameId": profile_id, "kind": "customLauncher" })).await;
                }
            }

            match xxmi::prepare_and_spawn(&self.app, &root, &install_root, profile, loader_wait).await {
                Ok(()) => mods_armed = true,
                Err(e) => {
                    log::error!("Mod loader failed to start for {profile_id}: {e}");
                    self.emit_game_event("mods-load-failed", json!({ "gameId": profile_id, "error": e })).await;
                }
            }
        }

        let unlock = match via_steam {
            Some(_) => None,
            None => match fps_unlock::prepare(&self.app, &profile_id, profile) {
                Ok(prepared) => prepared,
                Err(e) => {
                    fps_unlock::report_failure(&self.app, &profile_id, &e);
                    None
                }
            },
        };
        let unlocked = unlock.is_some();

        let handed_env = parent_launch.is_some() || front_end_launch.is_some();
        let carries_env = unlock.is_none() && handed_env;
        let shader_dir = crate::backend::shaders::status::game_dir(&self.app, &profile_id);
        let recording = crate::backend::shaders::recorder::Launch {
            dir: &shader_dir,
            root: &install_root,
            modded: mods_armed,
            carries_env,
        };
        let layer_armed = crate::backend::shaders::recorder::prepare(&self.app, &profile_id, recording).await;
        let record_env = crate::backend::shaders::recorder::launch_env(&profile_id, layer_armed);
        let child = match custom_launcher {
            Some(launcher) => {
                if let Some(unlock) = unlock {
                    log::info!("Starting the FPS unlocker first so it can attach once the game appears");
                    fps_unlock::attach(unlock, game_profiles::client_process_name(profile), &install_root);
                }
                let launcher_args = match self.config().get(&format!("games.{profile_id}.customLauncherArgs")) {
                    Value::String(text) => split_launch_args(&text),
                    _ => Vec::new(),
                };
                log::info!(
                    "Handing the launch to {}{}, which starts the game itself{}",
                    launcher.display(),
                    if launcher_args.is_empty() { String::new() } else { format!(" with {}", launcher_args.join(" ")) },
                    if launch_args.is_empty() { String::new() } else { format!(" (leaving{args_suffix} behind)") }
                );
                off_thread(move || {
                    let cwd = launcher.parent().unwrap_or(&launcher);
                    process::start_for_game(&launcher, &launcher_args, cwd, &[]).map(|_| None)
                })
                .await
            }
            None => match via_steam {
                Some((steam_exe, app_id)) => {
                    log::info!("Launching game through Steam (app {app_id}):{args_suffix}");
                    steam::launch(&steam_exe, &app_id, &launch_args)
                        .await
                        .map_err(|message| process::SpawnError { declined: false, message })
                }
                None => match (steam_run, unlock, parent_launch, front_end_launch) {
                    (Some((steam_exe, app_id, run_id)), ..) => {
                        log::info!("Having Steam start the game: {}{args_suffix}", executable_path.display());
                        let steam = (steam_exe.as_path(), app_id.as_str());
                        steam::start_from_steam(&self.app, profile, steam, run_id, &executable_path, &launch_args)
                            .await
                            .map(|()| None)
                    }
                    (None, Some(unlock), _, _) => {
                        log::info!("Launching game with the FPS unlocker: {}{args_suffix}", executable_path.display());
                        let (game, args) = (executable_path.clone(), launch_args.clone());
                        off_thread(move || fps_unlock::launch(unlock, &game, &args).map(|()| None)).await
                    }
                    (None, None, Some(parent), _) => {
                        log::info!(
                            "Launching game under its publisher's launcher: {}{args_suffix}",
                            executable_path.display()
                        );
                        let (game, args, env) = (executable_path.clone(), launch_args.clone(), record_env.clone());
                        off_thread(move || start_under_stand_in(&parent, &game, &args, &env).map(|()| None)).await
                    }
                    (None, None, None, Some(plan)) => {
                        log::info!(
                            "Launching game through its official launcher, kept out of sight: {}{args_suffix}",
                            executable_path.display()
                        );
                        start_front_end(plan, record_env.clone()).await.map(|()| None)
                    }
                    (None, None, None, None) => {
                        log::info!("Launching game from: {}{args_suffix}", executable_path.display());
                        let (game, args) = (executable_path.clone(), launch_args.clone());
                        off_thread(move || {
                            if let Some((steam_exe, app_id)) = with_overlay {
                                return steam::start_with_overlay(&steam_exe, &app_id, &game, &args).map(|()| None);
                            }
                            let cwd = game.parent().unwrap_or(&game);
                            process::start_for_game(&game, &args, cwd, &[]).map(|_| None)
                        })
                        .await
                    }
                },
            },
        };
        let child = match child {
            Ok(child) => child,
            Err(e) => {
                log::error!(
                    "Failed to launch game ({profile_id}): {}{}",
                    e.message,
                    if e.declined { " (permission prompt declined)" } else { "" }
                );
                if unlocked {
                    fps_unlock::end_session(&self.app, &profile_id);
                }
                crate::backend::shaders::recorder::cancel(&profile_id);
                if mods_armed {
                    xxmi::forget_in_game(&self.app, &profile_id);
                    if !self.has_other_session(&profile_id) {
                        xxmi::kill_orphan_loader().await;
                    }
                }
                return err_response(launch_error(&display_name, &e));
            }
        };

        if mods_armed {
            xxmi::handed_off(&profile_id);
        }
        self.begin_launch(&profile_id, proc_name, child, loader_wait, steam_launch);
        if unlocked {
            fps_unlock::watch(&self.app, &profile_id);
        }
        ok_with(json!({ "viaSteam": steam_launch }))
    }

    // Returns the user's custom launcher, warning and starting the game directly when it is missing.
    fn custom_launcher(&self, profile_id: &str) -> Option<PathBuf> {
        let Value::String(configured) = self.config().get(&format!("games.{profile_id}.customLauncher")) else {
            return None;
        };
        let trimmed = configured.trim();
        if trimmed.is_empty() {
            return None;
        }

        let path = PathBuf::from(trimmed);
        if path.is_file() {
            return Some(path);
        }

        log::warn!("{profile_id}: the custom launcher {trimmed} is missing, starting the game directly");
        let _ = self.app.emit("custom-launcher-missing", json!({ "gameId": profile_id, "path": trimmed }));
        None
    }

    // Returns Steam and the app id when a Steam copy should launch through Steam.
    fn steam_launch_target(
        &self,
        profile_id: &str,
        install_root: &Path,
        profile: &GameProfile,
    ) -> Option<(PathBuf, String)> {
        if self.config().get(&format!("games.{profile_id}.launchViaSteam")) == Value::Bool(false) {
            if let Some((app_id, signal)) = steam::detect_signal(install_root, profile) {
                log::info!(
                    "{profile_id}: Steam copy detected (app {app_id} via {signal}) but \
                     launchViaSteam is off, launching directly"
                );
            }
            return None;
        }
        let (app_id, signal) = steam::detect_signal(install_root, profile)?;
        log::info!("{profile_id}: Steam copy detected (app {app_id} via {signal})");
        match steam::steam_exe() {
            Some(exe) => Some((exe, app_id)),
            None => {
                log::warn!(
                    "{profile_id} is the Steam build (app {app_id}) but steam.exe could not be \
                     found — launching the game directly, without the Steam overlay."
                );
                None
            }
        }
    }

    // Starts watching for a launched game's process, keeping a session that already runs.
    fn begin_launch(
        self: &Arc<Self>,
        game_id: &str,
        proc_name: String,
        child: Option<process::ProcessHandle>,
        confirm_timeout: Duration,
        via_steam: bool,
    ) {
        {
            let mut monitor = self.monitor.lock();
            if monitor.sessions.get(game_id).is_some_and(GameSession::is_running) {
                log::info!("{game_id} is already being watched, keeping that session");
                return;
            }
            log::info!("Watching for {game_id} process ({proc_name})");
            monitor.sessions.insert(
                game_id.to_string(),
                GameSession {
                    launch_deadline: child.is_none().then(|| Instant::now() + confirm_timeout),
                    via_steam,
                    handed_off: child.is_none(),
                    ..GameSession::new(proc_name)
                },
            );
            self.ensure_ticker(&mut monitor);
        }
        if let Some(child) = child {
            self.watch_launch_handoff(game_id, child, confirm_timeout, via_steam);
        }
    }

    // Tracks a game already running outside Peebify, returning false if it is already tracked.
    fn adopt_running(self: &Arc<Self>, game_id: &str, proc_name: String, pid: u32) -> bool {
        let mut monitor = self.monitor.lock();
        if monitor.sessions.get(game_id).is_some_and(GameSession::is_running) {
            return false;
        }
        let now_ms = crate::backend::now_ms();
        monitor.sessions.insert(
            game_id.to_string(),
            GameSession {
                pid: Some(pid),
                started_at: Some(now_ms),
                last_seen_ms: now_ms,
                ..GameSession::new(proc_name)
            },
        );
        self.ensure_ticker(&mut monitor);
        true
    }

    // Tells whether the game's last update stopped before it finished.
    pub fn update_left_unfinished(&self, game_id: &str) -> bool {
        self.config().get(&crate::backend::downloads::commands::update_incomplete_key(game_id)).as_bool() == Some(true)
    }

    // Starts the process watch ticker if it is not running, else asks it to look right away.
    fn ensure_ticker(self: &Arc<Self>, monitor: &mut Monitor) {
        if monitor.task.is_some() {
            check_now();
            return;
        }
        log::info!("Starting game process monitoring");
        let me = Arc::clone(self);
        monitor.task = Some(host::spawn(async move {
            loop {
                if !me.check_game_processes().await {
                    log::info!("Stopped game process monitoring");
                    break;
                }
                rest(me.next_check()).await;
            }
        }));
    }

    // Waits for the hand off to Steam and sets how long the game has to appear after it.
    fn watch_launch_handoff(
        self: &Arc<Self>,
        game_id: &str,
        child: process::ProcessHandle,
        confirm_timeout: Duration,
        via_steam: bool,
    ) {
        let me = Arc::clone(self);
        let game_id = game_id.to_string();
        let spawned = Instant::now();
        host::spawn(async move {
            let exited = host::spawn_blocking(move || child.wait(LAUNCH_HANDOFF_MAX_WAIT)).await.ok().flatten();
            let handed_off = match exited {
                Some(code) if code != 0 => {
                    log::warn!("The hand-off for {game_id} failed (exit code {code})");
                    false
                }
                _ => true,
            };
            let deadline = handoff_deadline(spawned, Instant::now(), handed_off, confirm_timeout, via_steam);
            if let Some(session) = me.monitor.lock().sessions.get_mut(&game_id) {
                if !session.is_running() && !session.passive {
                    session.launch_deadline = Some(deadline);
                    session.handed_off = handed_off;
                }
            }
        });
    }
}

// Returns the kept copy of the publisher's launcher that the game starts under.
async fn through_launch_parent(app: &App, profile: &GameProfile, parent_name: &str) -> Result<PathBuf, String> {
    let user_data = app.backend().user_data.clone();
    let parent = crate::backend::games::hypergryph::launch_parent(&user_data, profile, parent_name).await?;
    Ok(process::resolve_subst(&parent))
}

// Builds the plan for driving the game's official launcher out of sight.
fn through_front_end(
    profile: &GameProfile,
    spec: &game_profiles::FrontEnd,
    install_root: &Path,
    executable: &Path,
    game_arguments: &[String],
) -> front_end::Plan {
    let ready_log = spec.ready_log.iter().fold(install_root.to_path_buf(), |path, part| path.join(part));
    front_end::Plan {
        launcher: process::resolve_subst(executable),
        arguments: game_arguments.to_vec(),
        client: game_profiles::client_process_name(profile).to_string(),
        ready_log: process::resolve_subst(&ready_log),
        ready_line: spec.ready_line.to_string(),
        button: spec.button.to_string(),
    }
}

// Runs a start off the async thread, turning a lost worker into a start error.
async fn off_thread<T: Send + 'static>(
    start: impl FnOnce() -> Result<T, process::SpawnError> + Send + 'static,
) -> Result<T, process::SpawnError> {
    host::spawn_blocking(start)
        .await
        .unwrap_or_else(|e| Err(process::SpawnError { declined: false, message: e.to_string() }))
}

// Logs the variables a game starts with that the launcher itself never carries.
fn log_game_env(env: &[(String, String)]) {
    for (name, value) in env {
        log::info!("[launch] the game starts with {name}={value}");
    }
}

// Starts the game under a suspended stand-in of its publisher's launcher, ending the stand-in once the game closes.
fn start_under_stand_in(
    parent: &Path,
    game: &Path,
    args: &[String],
    env: &[(String, String)],
) -> Result<(), process::SpawnError> {
    let folder = |path: &Path| path.parent().unwrap_or(path).to_path_buf();
    let stand_in = process::start_program(parent, &[], &folder(parent), &[], true)?;
    log::info!("[launch] stand-in {} started suspended", parent.display());
    let game_process = match process::start_under(&stand_in, game, args, &folder(game), env) {
        Ok(started) => started,
        Err(error) => {
            stand_in.terminate(1);
            return Err(error);
        }
    };
    log_game_env(env);
    log::info!("[launch] {} started", game.display());
    // A process started under another joins that process's job, so the stand-in joins Peebify's only after the game.
    let job = process::Job::kill_on_close()
        .inspect_err(|e| log::warn!("[launch] could not set up the job that ends the stand-in with Peebify: {e}"))
        .ok();
    if job.as_ref().is_some_and(|job| !job.hold(&stand_in)) {
        log::warn!("[launch] could not tie the stand-in to Peebify's job");
    }
    let watched = std::thread::Builder::new().name("stand-in".to_string()).spawn(move || {
        let code = game_process.wait(Duration::MAX).map_or_else(|| "unknown".to_string(), |code| code.to_string());
        stand_in.terminate(0);
        drop(job);
        log::info!("[launch] the game closed with exit code {code}");
    });
    if let Err(e) = watched {
        log::warn!("[launch] could not watch the game, so its stand-in was ended at once: {e}");
    }
    Ok(())
}

// Drives the game's official launcher out of sight on its own thread, answering once the launcher started or failed.
async fn start_front_end(plan: front_end::Plan, env: Vec<(String, String)>) -> Result<(), process::SpawnError> {
    let (tell, told) = tokio::sync::oneshot::channel();
    let driven = std::thread::Builder::new().name("front-end".to_string()).spawn(move || {
        let mut tell = Some(tell);
        let mut start = |plan: &front_end::Plan| {
            let folder = plan.launcher.parent().unwrap_or(&plan.launcher);
            let started = process::start_for_game(&plan.launcher, &plan.arguments, folder, &env);
            if let Some(tell) = tell.take() {
                let _ = tell.send(started.as_ref().map(|_| ()).map_err(Clone::clone));
            }
            let launcher = started.map_err(|error| error.message)?;
            log_game_env(&env);
            let pid = launcher.id();
            Ok((Owned(launcher.into_raw()), pid))
        };
        let code = front_end::run(&plan, &mut start, &mut |line| log::info!("[front-end] {line}"));
        log::info!("[front-end] finished with code {code}");
    });
    if let Err(e) = driven {
        let message = format!("Peebify couldn't drive the official launcher ({e}).");
        return Err(process::SpawnError { declined: false, message });
    }
    let stopped = || process::SpawnError {
        declined: false,
        message: "The official launcher's driver stopped before starting it.".to_string(),
    };
    told.await.unwrap_or_else(|_| Err(stopped()))
}

// Returns the launch failure message, naming a declined Windows prompt.
fn launch_error(display_name: &str, error: &process::SpawnError) -> String {
    match error.declined {
        true => format!("You declined the Windows prompt, so {display_name} didn't start."),
        false => format!("Failed to launch: {}", error.message),
    }
}

// Returns when a launch counts as failed, capping Steam starts at the hand off limit.
fn handoff_deadline(
    spawned: Instant,
    now: Instant,
    handed_off: bool,
    confirm_timeout: Duration,
    via_steam: bool,
) -> Instant {
    let deadline = now + if handed_off { confirm_timeout } else { LAUNCH_FAILED_GRACE };
    if via_steam {
        deadline.min(spawned + LAUNCH_HANDOFF_MAX_WAIT)
    } else {
        deadline
    }
}

// Splits custom launch arguments on spaces, keeping quoted parts together.
pub(in crate::backend) fn split_launch_args(input: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    for c in input.chars() {
        match c {
            '"' => in_quotes = !in_quotes,
            c if c.is_whitespace() && !in_quotes => {
                if !current.is_empty() {
                    args.push(std::mem::take(&mut current));
                }
            }
            c => current.push(c),
        }
    }
    if !current.is_empty() {
        args.push(current);
    }
    args
}

// ------------ Process Watching ------------
// A ticker that notices when a game starts, stops or restarts itself, and picks up games that were already running when
// Peebify opened. It checks every second while a game launches or is missing, and rests while Windows waits on it.

// ------------ Waiting For A Game To End ------------
// While a running game's pid is known, Windows says the moment its process ends, so the ticker can rest between name
// checks. A process that cannot be waited on is checked every second.

static CHECK_NOW: tokio::sync::Notify = tokio::sync::Notify::const_new();

pub(super) struct ProcessWait {
    pub(super) pid: u32,
    process: isize,
    wait: isize,
    ended_ms: Box<AtomicI64>,
}

// Records when the watched process ended and wakes the ticker, called by Windows.
unsafe extern "system" fn process_ended(context: *mut core::ffi::c_void, _timed_out: bool) {
    let ended = unsafe { &*(context as *const AtomicI64) };
    ended.store(crate::backend::now_ms(), Ordering::SeqCst);
    CHECK_NOW.notify_one();
}

impl ProcessWait {
    // Asks Windows to signal when the process ends, or returns nothing if it cannot be waited on.
    pub(super) fn start(pid: u32) -> Option<Self> {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Threading::{
            OpenProcess, RegisterWaitForSingleObject, INFINITE, PROCESS_SYNCHRONIZE, WT_EXECUTEONLYONCE,
        };
        let process = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
        if process.is_null() {
            return None;
        }
        let ended_ms = Box::new(AtomicI64::new(0));
        let context = std::ptr::from_ref::<AtomicI64>(&*ended_ms).cast::<core::ffi::c_void>();
        let mut wait = std::ptr::null_mut();
        let registered = unsafe {
            RegisterWaitForSingleObject(&mut wait, process, Some(process_ended), context, INFINITE, WT_EXECUTEONLYONCE)
        };
        if registered == 0 {
            unsafe { CloseHandle(process) };
            return None;
        }
        Some(Self { pid, process: process as isize, wait: wait as isize, ended_ms })
    }

    // Returns when the watched process ended, or nothing while it still runs.
    pub(super) fn ended_ms(&self) -> Option<i64> {
        Some(self.ended_ms.load(Ordering::SeqCst)).filter(|ms| *ms > 0)
    }
}

impl Drop for ProcessWait {
    // Stops waiting on the process and closes its handle.
    fn drop(&mut self) {
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::System::Threading::UnregisterWaitEx;
        unsafe {
            UnregisterWaitEx(self.wait as _, INVALID_HANDLE_VALUE);
            CloseHandle(self.process as _);
        }
    }
}

// Wakes the process watch ticker so it looks right away.
pub(super) fn check_now() {
    CHECK_NOW.notify_one();
}

// Sleeps until the next check is due or something asks for one sooner.
pub(super) async fn rest(wait: Duration) {
    let _ = tokio::time::timeout(wait, CHECK_NOW.notified()).await;
}

impl GameManager {
    // Looks for every watched game's process once, returning false when nothing is left to watch.
    pub(super) async fn check_game_processes(self: &Arc<Self>) -> bool {
        struct Probe {
            game_id: String,
            proc_name: String,
            by_name: bool,
            via_steam: bool,
            missing: bool,
        }

        let mut stuck: Vec<(String, u32)> = Vec::new();
        let probes: Vec<Probe> = {
            let mut monitor = self.monitor.lock();
            if monitor.sessions.is_empty() {
                monitor.task = None;
                return false;
            }
            let now = Instant::now();
            monitor
                .sessions
                .iter_mut()
                .filter_map(|(game_id, session)| {
                    if !session.probe_due(now) {
                        return None;
                    }
                    let ended = session.end_watch.as_ref().and_then(ProcessWait::ended_ms);
                    if let Some(ended) = ended.filter(|_| session.stuck_since.is_none()) {
                        session.last_seen_ms = session.last_seen_ms.max(ended);
                    }
                    let pid_alive =
                        session.is_running() && ended.is_none() && session.pid.is_some_and(process::is_pid_alive);
                    if let Some(pid) = session.pid.filter(|_| pid_alive) {
                        if session.stuck_on_exit(game_windows(pid, session.shown_by), now) {
                            session.stuck_since = Some(now);
                            stuck.push((game_id.clone(), pid));
                        }
                    }
                    let reconfirm_due = session.last_pid_reconfirm.elapsed() >= PID_RECONFIRM_INTERVAL;
                    Some(Probe {
                        game_id: game_id.clone(),
                        proc_name: session.proc_name.clone(),
                        by_name: !pid_alive || reconfirm_due,
                        via_steam: session.via_steam,
                        missing: session.missing_since.is_some() || session.stuck_since.is_some(),
                    })
                })
                .collect()
        };
        for (game_id, pid) in stuck {
            let seconds = STUCK_GRACE.as_secs();
            if process::terminate_pid(pid) {
                log::warn!("{game_id} closed its window but hung for {seconds}s on exit, so pid {pid} was ended");
            } else {
                log::warn!("{game_id} closed its window but hangs on its way out, and Windows won't end pid {pid}");
            }
        }
        let held: Vec<String> =
            probes.iter().filter(|probe| probe.missing).map(|probe| probe.game_id.clone()).collect();
        self.playtime.tick_holding(&held);

        let names: Vec<String> =
            probes.iter().filter(|probe| probe.by_name).map(|probe| probe.proc_name.clone()).collect();
        let Some(found) = process::pids_by_name(&names).await else {
            return true;
        };

        for probe in probes {
            let (seen, pid) = if probe.by_name {
                match found.get(&probe.proc_name.to_lowercase()) {
                    Some(&pid) => (true, Some(pid)),
                    None => (false, None),
                }
            } else {
                (true, None)
            };
            match self.apply_probe(&probe.game_id, seen, pid, probe.by_name) {
                Transition::Started => self.handle_game_started(&probe.game_id).await,
                Transition::Stopped { duration_ms, ended_ms } => {
                    self.handle_game_stopped(&probe.game_id, duration_ms, ended_ms).await
                }
                Transition::LaunchFailed => self.handle_launch_failed(&probe.game_id, probe.via_steam).await,
                Transition::SteamStillStarting => self.handle_steam_still_starting(&probe.game_id).await,
                Transition::WatchExpired => {
                    log::info!("Stopped waiting for Steam to start {}", probe.game_id);
                    if !self.is_any_game_active() {
                        self.app.backend().window.exit_if_closed_for_game();
                    }
                }
                Transition::None => {}
            }
        }
        true
    }

    // Returns the shortest wait any watched game needs before the next check.
    pub(super) fn next_check(&self) -> Duration {
        let mut monitor = self.monitor.lock();
        monitor.sessions.values_mut().map(GameSession::next_check).min().unwrap_or(PROCESS_MONITOR_INTERVAL)
    }

    // Applies one look to a game's session, ending it when stopped and noting a new process.
    fn apply_probe(&self, game_id: &str, seen: bool, pid: Option<u32>, by_name: bool) -> Transition {
        let now_ms = crate::backend::now_ms();
        let mut monitor = self.monitor.lock();
        let Some(session) = monitor.sessions.get_mut(game_id) else {
            return Transition::None;
        };
        let before = session.pid;
        let transition = fold_probe(session, seen, pid, by_name, now_ms, Instant::now());
        let moved = session.pid.filter(|now| session.is_running() && before != Some(*now));
        if matches!(transition, Transition::Stopped { .. } | Transition::LaunchFailed | Transition::WatchExpired) {
            monitor.sessions.remove(game_id);
        }
        drop(monitor);
        if let (Transition::None, Some(pid)) = (&transition, moved) {
            self.note_game_process(game_id, pid);
            if before.is_none_or(|old| !process::is_pid_alive(old)) {
                self.note_restart(game_id);
            }
        }
        transition
    }

    // Warns the user when a restarted game lost its mods or FPS unlocker.
    fn note_restart(&self, game_id: &str) {
        let mods = xxmi::loaded_in_game(game_id) && !xxmi::loader_active_for(game_id);
        let fps = fps_unlock::holding(game_id);
        if !mods && !fps {
            return;
        }
        log::warn!("{game_id} restarted itself, so it runs without {}", restart_losses(mods, fps));
        if mods {
            xxmi::forget_in_game(&self.app, game_id);
        }
        if fps {
            fps_unlock::end_session(&self.app, game_id);
        }
        let _ =
            self.app.emit("mods-notice", json!({ "gameId": game_id, "kind": "restarted", "mods": mods, "fps": fps }));
    }

    // Tells playtime which process the game now runs as and when it started.
    fn note_game_process(&self, game_id: &str, pid: u32) {
        let created_ms = process_identity(pid).map(|id| id.created_ms);
        if created_ms.is_none() {
            log::debug!("Could not read when {game_id}'s process (pid {pid}) started");
        }
        self.playtime.set_process(game_id, pid, created_ms);
    }

    // Starts playtime and tells the overlay, shaders, tray and UI that a game is running.
    pub(super) async fn handle_game_started(self: &Arc<Self>, game_id: &str) {
        let pid = self.running_pid(game_id);
        log::info!(
            "Game process started ({game_id}, pid {}, also running: {})",
            pid.map_or_else(|| "unknown".to_string(), |p| p.to_string()),
            describe_games(&self.other_running_games(game_id))
        );

        let proc_name =
            self.monitor.lock().sessions.get(game_id).map(|session| session.proc_name.clone()).unwrap_or_default();
        self.playtime.start_tracking(game_id, &proc_name);
        if let Some(pid) = pid {
            self.note_game_process(game_id, pid);
        }
        crate::backend::library::discord::refresh(&self.app);
        self.emit_game_event("game-started", json!({ "gameId": game_id, "pid": pid })).await;
        let state = self.app.backend();
        crate::backend::system::platform::game_playing(true);
        state.overlay.on_game_started(game_id, pid);
        state.shaders.on_game_started(game_id, pid);
        state.window.update_tray_menu();
        state.window.perform_launch_action();
        crate::backend::system::window::rest_while_playing(&self.app);
    }

    // Ends a game's session, saving playtime and tidying helpers, and reopens the window when all are closed.
    async fn handle_game_stopped(self: &Arc<Self>, game_id: &str, session_duration: i64, ended_ms: i64) {
        let session_ms =
            self.playtime.stop_tracking_at(&self.app, game_id, ended_ms).unwrap_or(session_duration).max(0);
        log::info!(
            "Game process stopped ({game_id}). Session duration: {}s, active: {}s, still running: {}",
            session_duration / 1000,
            session_ms / 1000,
            describe_games(&self.other_running_games(game_id))
        );

        fps_unlock::end_session(&self.app, game_id);
        xxmi::forget_in_game(&self.app, game_id);
        crate::backend::library::discord::refresh(&self.app);
        self.close_exit_companions(game_id).await;
        self.emit_game_event("game-stopped", json!({ "gameId": game_id })).await;
        self.clear_update_cache(game_id);

        let state = self.app.backend();
        match state.overlay.owner() {
            Some(owner) if owner != game_id && self.is_game_running_id(&owner) => {
                log::info!("overlay: staying on {owner} after {game_id} stopped");
            }
            _ => {
                state.overlay.on_game_stopped();
                if let Some((next, _)) = self.presence_target() {
                    log::info!("overlay: moving from {game_id} to {next}, which is still running");
                    state.overlay.on_game_started(&next, self.running_pid(&next));
                }
            }
        }
        crate::backend::system::platform::game_playing(self.is_game_running());
        state.game_updater.on_game_stopped(game_id);
        state.shaders.on_game_stopped(game_id);
        state.window.update_tray_menu();
        if !self.is_any_game_active() {
            state.window.reopen_after_game();
        }

        if !self.is_any_game_active() {
            xxmi::kill_orphan_loader().await;
            crate::backend::mods::xxmi_tools::on_game_stopped(&self.app);
            self.app.backend().window.exit_if_closed_for_game();
        } else {
            crate::backend::system::window::rest_while_playing(&self.app);
        }
    }

    // Picks up games still running from before Peebify started, closing sessions that cannot resume.
    pub fn resume_open_sessions(self: &Arc<Self>) {
        let leftovers = self.playtime.take_leftovers();
        if leftovers.is_empty() {
            return;
        }
        let me = Arc::clone(self);
        host::spawn(async move {
            let names: Vec<String> = leftovers
                .iter()
                .filter(|session| !session.proc_name.is_empty())
                .map(|session| session.proc_name.clone())
                .collect();
            let found = process::pids_by_name(&names).await.unwrap_or_default();
            let mut adopted = Vec::new();
            for session in leftovers {
                let by_name = found.get(&session.proc_name.to_lowercase()).copied();
                let pid = session.resumable_pid(by_name, process_identity);
                if pid.is_none() && by_name.is_some() {
                    log::info!(
                        "{} is running, but not as the process its open session tracked, so that session ends at its last checkpoint.",
                        session.game_id
                    );
                }
                let adoptable = pid.is_some() && {
                    let mut monitor = me.monitor.lock();
                    if monitor.sessions.contains_key(&session.game_id) {
                        false
                    } else {
                        monitor.sessions.insert(
                            session.game_id.clone(),
                            GameSession {
                                pid,
                                started_at: Some(session.start_ms),
                                last_seen_ms: crate::backend::now_ms(),
                                ..GameSession::new(session.proc_name.clone())
                            },
                        );
                        me.ensure_ticker(&mut monitor);
                        true
                    }
                };
                if adoptable {
                    let game_id = session.game_id.clone();
                    me.playtime.adopt(session);
                    if let Some(pid) = pid {
                        me.note_game_process(&game_id, pid);
                    }
                    adopted.push(game_id);
                } else {
                    me.playtime.close_leftover(session);
                }
            }
            me.playtime.retry_finished(&me.app);
            if !adopted.is_empty() {
                me.resume_started(&adopted).await;
            }
        });
    }

    // Tells the UI, transfers, shaders, overlay and tray about games picked up again after a restart.
    async fn resume_started(self: &Arc<Self>, adopted: &[String]) {
        for game_id in adopted {
            if !self.is_game_running_id(game_id) {
                continue;
            }
            let pid = self.running_pid(game_id);
            log::info!(
                "Game process picked up again after a restart ({game_id}, pid {})",
                pid.map_or_else(|| "unknown".to_string(), |p| p.to_string())
            );
            self.emit_game_event("game-started", json!({ "gameId": game_id, "pid": pid })).await;
            crate::backend::system::platform::game_playing(true);
            self.app.backend().shaders.on_game_started(game_id, pid);
        }
        crate::backend::system::window::rest_while_playing(&self.app);
        crate::backend::library::discord::refresh(&self.app);
        let state = self.app.backend();
        if state.overlay.owner().is_none() {
            if let Some((id, _)) = self.presence_target() {
                state.overlay.on_game_started(&id, self.running_pid(&id));
            }
        }
        state.window.update_tray_menu();
    }

    // Returns the ids of the other running games, sorted.
    fn other_running_games(&self, game_id: &str) -> Vec<String> {
        let mut ids: Vec<String> = self
            .monitor
            .lock()
            .sessions
            .iter()
            .filter(|(id, session)| id.as_str() != game_id && session.is_running())
            .map(|(id, _)| id.clone())
            .collect();
        ids.sort();
        ids
    }

    // Returns the most recently started running game and when it started.
    pub(crate) fn presence_target(&self) -> Option<(String, i64)> {
        self.monitor
            .lock()
            .sessions
            .iter()
            .filter_map(|(id, s)| s.started_at.map(|t| (id.clone(), t)))
            .max_by_key(|(_, t)| *t)
    }

    // Force-stops the running game: its tracked pid first, else its client process inside the install folder.
    pub(crate) async fn kill_game(&self, game_id: &str) -> Value {
        let profile = game_profiles::profile(game_id);
        let name = game_profiles::display_name(profile);
        if !self.is_game_running_id(game_id) {
            return err_response(format!("{name} isn't running."));
        }
        let mut ended = self.running_pid(game_id).is_some_and(process::terminate_pid);
        if !ended {
            let root = match self.config().get(&format!("games.{game_id}.gamePath")) {
                Value::String(s) if !s.is_empty() => Some(PathBuf::from(s)),
                _ => None,
            };
            if let Some(root) = root {
                let client = game_profiles::client_process_name(profile);
                ended = process::terminate_by_name_under(client, &root).await > 0;
            }
        }
        if !ended {
            log::warn!("Could not force-stop {game_id}");
            return err_response(format!(
                "Windows wouldn't let Peebify close {name}. It may be running as administrator."
            ));
        }
        log::info!("Force-stopped {game_id} at the user's request");
        check_now();
        crate::backend::ok_response()
    }

    // Closes the game's leftover helper processes once it exits, sparing the game itself.
    async fn close_exit_companions(&self, game_id: &str) {
        let profile = game_profiles::profile(game_id);
        let client = game_profiles::client_process_name(profile).to_lowercase();
        let root = match self.config().get(&format!("games.{game_id}.gamePath")) {
            Value::String(s) if !s.is_empty() => PathBuf::from(s),
            _ => {
                log::debug!("{game_id} has no configured game path, so its exit companions stay");
                return;
            }
        };
        for name in game_profiles::exit_companions(profile) {
            if name.to_lowercase() == client {
                continue;
            }
            let closed = process::terminate_by_name_under(&name, &root).await;
            if closed > 0 {
                log::info!("Closed {closed} leftover {name} process(es) after {game_id} exited.");
            }
        }
    }

    // Reports that a launched game never started, with the reason for Steam or a direct start.
    async fn handle_launch_failed(self: &Arc<Self>, game_id: &str, via_steam: bool) {
        log::warn!("Launch of {game_id} never produced a running process");
        let reason = if via_steam { STEAM_LAUNCH_NEVER_STARTED } else { LAUNCH_NEVER_STARTED };
        let name = game_profiles::display_name(game_profiles::profile(game_id));
        let title = tv("app.launchFailed.title", &[("game", Arg::Text(name.to_string()))]);
        self.announce_stalled_launch(game_id, "game-launch-failed", reason, title).await;
        self.reopen_if_closed();
    }

    // Reports that Steam has not started the game yet while it keeps watching for it.
    async fn handle_steam_still_starting(self: &Arc<Self>, game_id: &str) {
        log::warn!(
            "Steam hasn't started {game_id} yet, watching for it for up to {} h",
            STEAM_UPDATE_WATCH_TIMEOUT.as_secs() / 3600
        );
        let name = game_profiles::display_name(game_profiles::profile(game_id));
        self.announce_stalled_launch(
            game_id,
            "game-launch-waiting",
            STEAM_LAUNCH_STILL_WAITING,
            tv("app.launchWaiting.title", &[("game", Arg::Text(name.to_string()))]),
        )
        .await;
    }

    // Undoes a stalled launch's mods, unlocker and recorder and tells the UI and user why.
    async fn announce_stalled_launch(&self, game_id: &str, event: &str, reason: &str, title: String) {
        fps_unlock::end_session(&self.app, game_id);
        xxmi::forget_in_game(&self.app, game_id);
        crate::backend::shaders::recorder::cancel(game_id);
        if !self.is_any_game_active() {
            xxmi::kill_orphan_loader().await;
        }
        self.emit_game_event(event, json!({ "gameId": game_id, "reason": reason })).await;
        let open = platform::open_link("home", Some(game_id));
        platform::notify(&self.app, platform::Toast::new(format!("launch-{game_id}"), title, reason).opens(open));
        self.app.backend().window.update_tray_menu();
    }
}

// Names what a restarted game lost: mods, the FPS unlocker or both.
fn restart_losses(mods: bool, fps: bool) -> &'static str {
    match (mods, fps) {
        (true, true) => "mods and the FPS unlocker",
        (true, false) => "mods",
        _ => "the FPS unlocker",
    }
}

// Folds one look into a session and says whether the game started, stopped or never came.
fn fold_probe(
    session: &mut GameSession,
    seen: bool,
    pid: Option<u32>,
    by_name: bool,
    now_ms: i64,
    now: Instant,
) -> Transition {
    if by_name {
        session.last_pid_reconfirm = now;
        if pid.is_some() && pid != session.pid {
            (session.shown_by, session.stuck_since) = (None, None);
        }
        session.pid = pid;
    }
    match (session.started_at, seen) {
        (None, true) => {
            session.started_at = Some(now_ms);
            session.last_seen_ms = now_ms;
            Transition::Started
        }
        (Some(_), true) => {
            if session.missing_since.take().is_some() {
                log::info!("{} is back, keeping its session", session.proc_name);
            }
            if session.stuck_since.is_none() {
                session.last_seen_ms = now_ms;
            }
            Transition::None
        }
        (Some(start), false) => {
            let since = *session.missing_since.get_or_insert_with(|| {
                log::info!(
                    "{} is gone, waiting {}s in case it restarts itself",
                    session.proc_name,
                    MISSING_GRACE.as_secs()
                );
                now
            });
            if now.saturating_duration_since(since) < MISSING_GRACE {
                return Transition::None;
            }
            let ended_ms = session.last_seen_ms.max(start);
            Transition::Stopped { duration_ms: ended_ms - start, ended_ms }
        }
        (None, false) if session.launch_deadline.is_some_and(|deadline| now >= deadline) => {
            if session.passive {
                Transition::WatchExpired
            } else if session.via_steam && session.handed_off {
                session.passive = true;
                session.launch_deadline = Some(now + STEAM_UPDATE_WATCH_TIMEOUT);
                Transition::SteamStillStarting
            } else {
                Transition::LaunchFailed
            }
        }
        _ => Transition::None,
    }
}

// Returns a live process's image name and start time, or nothing when it cannot be read.
fn process_identity(pid: u32) -> Option<ProcessIdentity> {
    use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, STILL_ACTIVE};
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    const UNIX_EPOCH_MS: i64 = 11_644_473_600_000;

    if pid == 0 {
        return None;
    }
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return None;
        }
        let mut code: u32 = 0;
        let alive = GetExitCodeProcess(handle, &mut code) != 0 && code == STILL_ACTIVE as u32;
        let image = process::image_path(handle);
        let zero = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
        let (mut created, mut exited, mut kernel, mut user) = (zero, zero, zero, zero);
        let timed = GetProcessTimes(handle, &mut created, &mut exited, &mut kernel, &mut user) != 0;
        CloseHandle(handle);
        if !alive || !timed {
            return None;
        }
        let image = Path::new(&image?).file_name()?.to_string_lossy().to_string();
        let ticks = (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime);
        Some(ProcessIdentity { image, created_ms: (ticks / 10_000) as i64 - UNIX_EPOCH_MS })
    }
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::{fold_probe, Transition, *};

    // ------------ Game Manager Tests ------------
    // Covers the process watch's ticks, session tracking and how update checks share their results and locks.

    pub(super) fn session(passive: bool, deadline: Option<Instant>) -> GameSession {
        GameSession { launch_deadline: deadline, passive, ..GameSession::new("Client-Win64-Shipping.exe".to_string()) }
    }

    #[test]
    fn only_an_idle_passive_watch_skips_ticks() {
        let now = Instant::now();
        let mut launch = session(false, Some(now + Duration::from_secs(60)));
        assert!(launch.probe_due(now));
        assert!(launch.probe_due(now));

        let mut watch = session(true, Some(now + STEAM_UPDATE_WATCH_TIMEOUT));
        watch.next_probe = now;
        assert!(watch.probe_due(now));
        assert!(!watch.probe_due(now + Duration::from_secs(1)));
        assert!(watch.probe_due(now + PASSIVE_WATCH_PROBE_INTERVAL));

        watch.started_at = Some(1_000);
        assert!(watch.probe_due(now + PASSIVE_WATCH_PROBE_INTERVAL + Duration::from_secs(1)));
    }

    #[test]
    fn launched_sessions_count_as_active_before_the_game_appears() {
        assert!(session(false, None).counts_as_active());
    }

    #[test]
    fn forced_checks_reuse_only_results_that_finished_while_waiting() {
        let requested = Instant::now();
        let earlier = requested - Duration::from_secs(30);
        let later = requested + Duration::from_millis(5);
        assert!(reuse_cached_check(false, earlier, requested));
        assert!(!reuse_cached_check(true, earlier, requested));
        assert!(reuse_cached_check(true, later, requested));
        assert!(reuse_cached_check(true, requested, requested));
    }

    #[tokio::test]
    async fn concurrent_update_checks_share_one_lock_per_game() {
        let locks = Mutex::new(HashMap::new());
        let get = |id: &str| flight_lock(&locks, id);
        let first = get("zzz");
        let held = first.lock().await;
        assert!(get("zzz").try_lock().is_err());
        assert!(get("hsr").try_lock().is_ok());
        drop(held);
        assert!(get("zzz").try_lock().is_ok());
    }

    // ------------ Launching Games Tests ------------

    #[test]
    fn a_cold_steam_start_becomes_a_background_watch_at_the_hand_off_cap() {
        let spawned = Instant::now();
        let now = spawned + LAUNCH_HANDOFF_MAX_WAIT;
        let deadline = handoff_deadline(spawned, now, true, STEAM_LAUNCH_CONFIRM_TIMEOUT, true);
        assert_eq!(deadline, spawned + LAUNCH_HANDOFF_MAX_WAIT);
        let mut launch = session(false, Some(deadline));
        launch.via_steam = true;
        assert!(matches!(fold_probe(&mut launch, false, None, true, 0, now), Transition::SteamStillStarting));
        assert!(launch.passive);
        let slow = spawned + Duration::from_secs(7 * 60);
        assert_eq!(
            handoff_deadline(spawned, slow, true, STEAM_LAUNCH_CONFIRM_TIMEOUT, true),
            spawned + LAUNCH_HANDOFF_MAX_WAIT
        );
    }

    // ------------ Process Watching Tests ------------

    #[test]
    fn a_game_that_restarts_itself_keeps_its_session() {
        let now = Instant::now();
        let mut game = session(false, None);
        assert!(matches!(fold_probe(&mut game, true, Some(7), true, 1_000, now), Transition::Started));
        assert!(matches!(fold_probe(&mut game, true, None, false, 60_000, now), Transition::None));
        let gone = now + Duration::from_secs(1);
        assert!(matches!(fold_probe(&mut game, false, None, true, 61_000, gone), Transition::None));
        assert!(matches!(
            fold_probe(&mut game, false, None, true, 66_000, gone + Duration::from_secs(5)),
            Transition::None
        ));
        assert!(matches!(
            fold_probe(&mut game, true, Some(8), true, 67_000, gone + Duration::from_secs(6)),
            Transition::None
        ));
        assert!(game.missing_since.is_none());
        assert_eq!(game.pid, Some(8));
        assert_eq!(game.last_seen_ms, 67_000);
    }

    #[test]
    fn a_closed_game_ends_when_it_was_last_seen() {
        let now = Instant::now();
        let mut game = session(false, None);
        fold_probe(&mut game, true, Some(7), true, 1_000, now);
        fold_probe(&mut game, true, None, false, 60_000, now);
        let gone = now + Duration::from_secs(1);
        fold_probe(&mut game, false, None, true, 61_000, gone);
        assert!(matches!(
            fold_probe(&mut game, false, None, true, 71_000, gone + MISSING_GRACE),
            Transition::Stopped { duration_ms: 59_000, ended_ms: 60_000 }
        ));
    }

    #[test]
    fn a_game_that_hangs_after_closing_its_window_is_given_up_on() {
        let start = Instant::now();
        let at = |seconds| start + Duration::from_secs(seconds);
        let mut game = session(false, None);
        fold_probe(&mut game, true, Some(7), true, 1_000, start);
        assert!(!game.stuck_on_exit(GameWindows::Gone, start), "it has not shown a window yet");
        assert!(!game.stuck_on_exit(GameWindows::Gone, at(300)), "a slow start is never given up on");
        assert!(!game.stuck_on_exit(GameWindows::Shown(4), at(301)));
        assert!(!game.stuck_on_exit(GameWindows::Answering, at(900)), "a game hidden in the tray still answers");
        fold_probe(&mut game, true, None, false, 900_000, at(900));
        assert!(!game.stuck_on_exit(GameWindows::Gone, at(901)));
        assert_eq!(game.next_check(), PROCESS_MONITOR_INTERVAL);
        fold_probe(&mut game, true, None, false, 940_000, at(940));
        assert_eq!(game.last_seen_ms, 900_000, "playtime stops when the window closed");
        assert!(!game.stuck_on_exit(GameWindows::Gone, at(945)));
        assert!(game.stuck_on_exit(GameWindows::Gone, at(946)));
        assert!(!game.stuck_on_exit(GameWindows::Shown(4), at(947)), "a window that comes back clears it");
        assert!(!game.stuck_on_exit(GameWindows::Gone, at(948)));
        fold_probe(&mut game, true, Some(8), true, 950_000, at(950));
        assert!(!game.stuck_on_exit(GameWindows::Gone, at(1_200)), "a game that restarted itself starts afresh");
    }

    #[test]
    fn a_slow_steam_start_becomes_a_background_watch() {
        let now = Instant::now();
        let mut launch = session(false, Some(now));
        launch.via_steam = true;
        assert!(matches!(fold_probe(&mut launch, false, None, true, 0, now), Transition::SteamStillStarting));
        assert!(launch.passive);
        assert!(!launch.counts_as_active());
        assert_eq!(launch.launch_deadline, Some(now + STEAM_UPDATE_WATCH_TIMEOUT));
        assert!(matches!(fold_probe(&mut launch, true, Some(9), true, 1_000, now), Transition::Started));
    }

    #[test]
    fn a_failed_steam_hand_off_still_fails() {
        let now = Instant::now();
        let mut launch = session(false, Some(now));
        launch.via_steam = true;
        launch.handed_off = false;
        assert!(matches!(fold_probe(&mut launch, false, None, true, 0, now), Transition::LaunchFailed));
    }

    #[test]
    fn passive_watch_expires_quietly_instead_of_failing() {
        let now = Instant::now();
        let mut watch = session(true, Some(now));
        assert!(matches!(fold_probe(&mut watch, false, None, true, 0, now), Transition::WatchExpired));
        let mut launch = session(false, Some(now));
        assert!(matches!(fold_probe(&mut launch, false, None, true, 0, now), Transition::LaunchFailed));
    }

    #[test]
    fn passive_watch_adopts_the_game_when_it_appears() {
        let now = Instant::now();
        let mut watch = session(true, Some(now + STEAM_UPDATE_WATCH_TIMEOUT));
        assert!(!watch.counts_as_active());
        assert!(matches!(fold_probe(&mut watch, false, None, true, 0, now), Transition::None));
        assert!(matches!(fold_probe(&mut watch, true, Some(42), true, 1_000, now), Transition::Started));
        assert!(watch.is_running());
        assert!(watch.counts_as_active());
        assert_eq!(watch.pid, Some(42));
    }

    #[test]
    fn an_update_check_reads_its_versions_and_offer_or_its_error() {
        let check = serde_json::json!({
            "success": true,
            "updateAvailable": true,
            "currentVersion": "1.0",
            "latestVersion": "1.1",
            "predownload": { "version": "1.2", "downloadBytes": 0, "done": true }
        });
        let update = game_update(&check).unwrap();
        assert!(update.available);
        assert_eq!(update.versions.latest_version.as_deref(), Some("1.1"));
        assert_eq!(update.versions.predownload, Some(PreDownload { version: "1.2".into(), bytes: None, done: true }));
        let refused = serde_json::json!({ "success": false, "error": "Offline" });
        assert_eq!(game_update(&refused), Err("Offline".to_string()));
        assert!(predownload_of(&serde_json::json!({ "predownload": { "version": " " } })).is_none());
    }
}
