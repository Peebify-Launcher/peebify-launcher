// ------------ Backend Root ------------
// Lists every backend module and holds the shared backend state and the small response helpers every module uses.

pub(crate) mod command;
pub(crate) mod downloads;
pub(crate) mod games;
pub(crate) mod library;
pub(crate) mod mods;
pub(crate) mod overlay;
pub(crate) mod shaders;
pub(crate) mod system;

use std::path::PathBuf;
use std::sync::Arc;

use serde_json::{json, Value};

use crate::backend::downloads::commands::EnginePools;
use crate::backend::library::game_profiles::GameProfile;
use crate::backend::library::launch::GameManager;
use crate::backend::library::updates::GameUpdater;
use crate::backend::overlay::OverlayManager;
use crate::backend::shaders::ShaderService;
use crate::backend::system::config::LauncherConfig;
use crate::backend::system::host::App;
use crate::backend::system::remote_config::ApiConfig;
use crate::backend::system::wallpaper_cache::WallpaperCache;
use crate::backend::system::window::WindowManager;

pub const BUILD_TYPE: &str = match option_env!("PEEBIFY_BUILD_TYPE") {
    Some(v) if matches!(v.as_bytes(), b"beta") => v,
    _ => "stable",
};

// Returns the shared backend state.
pub(crate) fn backend(app: &App) -> &BackendState {
    app.backend()
}

// Returns the id of the game currently picked in the launcher.
pub(crate) fn active_game_id(app: &App) -> String {
    backend(app).config.active_game_id()
}

// Returns the plain success reply.
pub(crate) fn ok_response() -> Value {
    json!({ "success": true })
}

// Returns the current time in milliseconds.
pub(crate) fn now_ms() -> i64 {
    jiff::Timestamp::now().as_millisecond()
}

// Resolves a timestamp using the system time zone at that instant.
pub(crate) fn local_time(ms: i64) -> Option<jiff::civil::DateTime> {
    let stamp = jiff::Timestamp::from_millisecond(ms).ok()?;
    Some(jiff::tz::TimeZone::system().to_datetime(stamp))
}

// Chooses the first occurrence of a repeated wall time and rejects skipped times.
pub(crate) fn local_timestamp(at: jiff::civil::DateTime) -> Option<jiff::Timestamp> {
    let local = jiff::tz::TimeZone::system().to_ambiguous_timestamp(at);
    if matches!(local.offset(), jiff::tz::AmbiguousOffset::Gap { .. }) {
        return None;
    }
    local.earlier().ok()
}

// Returns a success reply with the given object's fields merged in.
pub(crate) fn ok_with(data: Value) -> Value {
    let mut response = serde_json::Map::new();
    response.insert("success".to_string(), Value::Bool(true));
    if let Value::Object(map) = data {
        for (k, v) in map {
            response.insert(k, v);
        }
    }
    Value::Object(response)
}

// Returns a failure reply carrying the error message.
pub(crate) fn err_response(error: impl Into<String>) -> Value {
    json!({ "success": false, "error": error.into() })
}

// Returns the error message a failure reply carries, or nothing when it names none.
pub(crate) fn refusal_text(reply: &Value) -> String {
    reply.get("error").and_then(Value::as_str).unwrap_or_default().to_string()
}

// Gives a handler's reply back when it succeeded, else the error message it carries.
pub(crate) fn reply_result(reply: Value) -> Result<Value, String> {
    if reply.get("success") == Some(&Value::Bool(true)) {
        Ok(reply)
    } else {
        Err(refusal_text(&reply))
    }
}

// Returns the named game's profile, or the active game's when none is named, refusing unknown ids.
pub(crate) fn resolve_profile(app: &App, game_id: Option<&str>) -> Result<&'static GameProfile, Value> {
    requested_profile(game_id, || app.backend().config.active_game_id())
}

// Returns the named game's profile or the active game's, refusing a named game that is unknown.
fn requested_profile(
    game_id: Option<&str>,
    active_game_id: impl FnOnce() -> String,
) -> Result<&'static GameProfile, Value> {
    match game_id {
        Some(id) if !id.is_empty() => named_known_profile(Some(id)),
        _ => Ok(library::game_profiles::profile(&active_game_id())),
    }
}

// Returns a refusal reply when a game is named but unknown, else nothing.
pub(crate) fn unknown_game_refusal(game_id: Option<&str>) -> Option<Value> {
    game_id.filter(|id| !id.is_empty()).and_then(|id| named_known_profile(Some(id)).err())
}

// Returns the named or active game's profile, refusing when that game is unknown.
pub(crate) fn known_profile_or_error(app: &App, game_id: Option<&str>) -> Result<&'static GameProfile, Value> {
    match game_id {
        Some(id) if !id.is_empty() => named_known_profile(Some(id)),
        _ => named_known_profile(Some(&app.backend().config.active_game_id())),
    }
}

// Returns the named game's profile, refusing when no game or an unknown game is named.
pub(crate) fn named_known_profile(game_id: Option<&str>) -> Result<&'static GameProfile, Value> {
    let Some(id) = game_id.filter(|id| !id.is_empty()) else {
        log::warn!("Refusing a file operation that named no game.");
        return Err(err_response("No game was given. Select the game again and retry."));
    };
    library::game_profiles::known_profile(id).ok_or_else(|| {
        log::warn!("Refusing a file operation for unknown game id \"{id}\".");
        err_response(format!("Unknown game \"{id}\". Select the game again and retry."))
    })
}

// ------------ Backend State ------------
// The shared state every command can reach, made once at startup from the user data folder and the config.
// It holds the managers for games, downloads, windows and the overlay, plus the shader service.

pub struct BackendState {
    pub user_data: PathBuf,
    pub logs_dir: PathBuf,
    pub config: Arc<LauncherConfig>,
    pub api_config: Arc<ApiConfig>,
    pub wallpaper: Arc<WallpaperCache>,
    pub game: Arc<GameManager>,
    pub engine: Arc<EnginePools>,
    pub window: Arc<WindowManager>,
    pub game_updater: Arc<GameUpdater>,
    pub overlay: Arc<OverlayManager>,
    pub shaders: Arc<ShaderService>,
}

impl BackendState {
    // Builds the backend state and its managers from a loaded config, without any startup work.
    pub(crate) fn assemble(app: &App, user_data: PathBuf, config: Arc<LauncherConfig>) -> Self {
        let logs_dir = system::host::prepared_logs_dir().map_or_else(|| user_data.join("logs"), PathBuf::from);
        let api_config = ApiConfig::new(&user_data);
        let wallpaper = WallpaperCache::new(app.clone(), &user_data);
        let game = GameManager::new(app.clone());
        let engine = EnginePools::new(app.clone());
        let window = WindowManager::new(app.clone());
        let game_updater = GameUpdater::new(app.clone());
        let overlay = OverlayManager::new(app.clone());
        let shaders = ShaderService::new(app.clone(), &user_data);

        Self {
            user_data,
            logs_dir,
            config,
            api_config,
            wallpaper,
            game,
            engine,
            window,
            game_updater,
            overlay,
            shaders,
        }
    }

    // Sets up logging and the config, starts the background cleanups and builds the backend state.
    pub fn init(app: &App, user_data: PathBuf) -> Self {
        let _ = std::fs::create_dir_all(&user_data);
        let logs_dir = system::host::prepared_logs_dir().map_or_else(|| user_data.join("logs"), PathBuf::from);
        system::logger::init(&logs_dir, Some(system::platform::is_boot_launch()));

        let config = LauncherConfig::load(&user_data);
        system::config::apply_game_packs(&config);
        games::sophon::set_manifest_cache_dir(user_data.join("manifest-cache").join("sophon"));
        system::tray::set_dir(user_data.clone());
        system::host::spawn_blocking(|| {
            games::sophon::sweep_manifest_cache(std::time::Duration::from_secs(60 * 60 * 24 * 14));
        });

        let sweep_config = Arc::clone(&config);
        system::host::spawn(async move {
            tokio::time::sleep(PART_SWEEP_DELAY).await;
            if system::platform::transfers_active() > 0 {
                log::info!("Part sweep: a transfer is running, so the sweep waits for the next start.");
                return;
            }
            let _ = system::host::spawn_blocking(move || sweep_stale_parts(&sweep_config)).await;
        });
        let state = Self::assemble(app, user_data, config);
        system::remote_config::drop_old_overrides(&state.user_data);
        let _ = std::fs::remove_dir_all(state.user_data.join("crash-reports"));
        let content_on = state.config.get("behavior.peebifyContent") != serde_json::Value::Bool(false);
        system::remote_config::load_endpoints(&state.user_data, content_on);
        downloads::queue::load_saved(app, &state.user_data);
        state.shaders.start();
        let transfer_settings = system::config::transfer_settings(&state.config.get("behavior"));
        system::host::spawn_blocking(move || {
            system::http::shared_transfer().apply_settings(transfer_settings);
        });
        state
    }
}

const PART_SWEEP_INTERVAL_MS: i64 = 24 * 60 * 60 * 1000;
const PART_SWEEP_DELAY: std::time::Duration = std::time::Duration::from_secs(3 * 60);

// Removes week-old leftover part files from every installed game not swept for a day, and notes each sweep.
fn sweep_stale_parts(config: &Arc<LauncherConfig>) {
    let now_ms = crate::backend::now_ms();
    for id in library::game_profiles::GAME_IDS {
        if !part_sweep_due(&config.get(&format!("games.{id}.lastPartSweep")), now_ms) {
            continue;
        }
        let root = match config.get(&format!("games.{id}.gamePath")) {
            serde_json::Value::String(path) if !path.trim().is_empty() => std::path::PathBuf::from(path),
            _ => continue,
        };
        downloads::validator::sweep_orphaned_parts(&root, id, std::time::Duration::from_secs(60 * 60 * 24 * 7));
        config.set(&format!("games.{id}.lastPartSweep"), serde_json::json!(crate::backend::now_ms()));
    }
}

// Tells whether a day has passed since the last sweep of leftover part files.
fn part_sweep_due(last: &serde_json::Value, now_ms: i64) -> bool {
    match last.as_i64() {
        Some(last) if last <= now_ms => now_ms - last >= PART_SWEEP_INTERVAL_MS,
        _ => true,
    }
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use super::*;

    // ------------ Backend Root Tests ------------

    #[test]
    fn part_sweep_waits_for_interval() {
        let now = 10 * PART_SWEEP_INTERVAL_MS;
        assert!(part_sweep_due(&serde_json::Value::Null, now));
        assert!(!part_sweep_due(&serde_json::json!(now - 1), now));
        assert!(!part_sweep_due(&serde_json::json!(now - PART_SWEEP_INTERVAL_MS + 1), now));
        assert!(part_sweep_due(&serde_json::json!(now - PART_SWEEP_INTERVAL_MS), now));
    }

    #[test]
    fn destructive_operations_refuse_a_missing_game_id() {
        assert!(named_known_profile(None).is_err());
        assert!(named_known_profile(Some("")).is_err());
    }

    #[test]
    fn destructive_operations_refuse_an_unknown_game_id() {
        let refusal = named_known_profile(Some("not-a-game")).unwrap_err();
        assert_eq!(refusal["success"], json!(false));
    }

    #[test]
    fn destructive_operations_resolve_the_named_game_not_the_default() {
        let profile = named_known_profile(Some("zzz")).unwrap();
        assert_eq!(super::library::game_profiles::profile_id(profile), "zzz");
    }

    #[test]
    fn a_requested_unknown_game_is_refused_not_treated_as_the_default() {
        let refusal = requested_profile(Some("not-a-game"), || "zzz".to_string()).unwrap_err();
        assert_eq!(refusal, named_known_profile(Some("not-a-game")).unwrap_err());
        assert_eq!(refusal["success"], json!(false));
        assert!(refusal["error"].as_str().is_some_and(|e| e.contains("not-a-game")));
    }

    #[test]
    fn no_requested_game_resolves_the_active_game() {
        let none = requested_profile(None, || "zzz".to_string()).unwrap();
        let empty = requested_profile(Some(""), || "hsr".to_string()).unwrap();
        assert_eq!(super::library::game_profiles::profile_id(none), "zzz");
        assert_eq!(super::library::game_profiles::profile_id(empty), "hsr");
        let saved_but_gone = requested_profile(None, || "not-a-game".to_string()).unwrap();
        assert_eq!(
            super::library::game_profiles::profile_id(saved_but_gone),
            super::library::game_profiles::DEFAULT_GAME_ID
        );
    }

    #[test]
    fn only_an_unknown_requested_game_is_refused_at_the_boundary() {
        let refusal = unknown_game_refusal(Some("not-a-game")).unwrap();
        assert_eq!(refusal, named_known_profile(Some("not-a-game")).unwrap_err());
        assert_eq!(unknown_game_refusal(Some("hsr")), None);
        assert_eq!(unknown_game_refusal(Some("")), None);
        assert_eq!(unknown_game_refusal(None), None);
    }

    #[test]
    fn a_requested_known_game_resolves_that_game() {
        let profile = requested_profile(Some("hsr"), || "zzz".to_string()).unwrap();
        assert_eq!(super::library::game_profiles::profile_id(profile), "hsr");
    }

    #[test]
    fn settings_commands_run_with_no_window() {
        use super::system::config::{self, SettingValue};
        let dir = super::system::fs_util::TempDir::new("no-window-settings");
        let app = App::new();
        let seen = Arc::new(parking_lot::Mutex::new(Vec::new()));
        let log = Arc::clone(&seen);
        app.subscribe_typed(move |event| {
            if let super::system::host::TypedEvent::SettingsChanged(change) = event {
                log.lock().push(change.key.clone());
            }
        });
        let config = LauncherConfig::load(dir.path());
        app.set_backend(BackendState::assemble(&app, dir.path().to_path_buf(), config));
        assert_eq!(config::get_settings(&app).values["osNotifications"], SettingValue::Flag(true));
        super::system::host::block_on(config::save_setting(&app, "osNotifications".into(), SettingValue::Flag(false)))
            .unwrap();
        assert_eq!(config::get_settings(&app).values["osNotifications"], SettingValue::Flag(false));
        assert!(seen.lock().iter().any(|key| key.as_deref() == Some("osNotifications")));
        app.backend().config.flush();
        let saved = std::fs::read_to_string(dir.path().join(config::CONFIG_FILE)).unwrap();
        assert!(saved.contains("\"osNotifications\": false") || saved.contains("\"osNotifications\":false"));
    }
}
