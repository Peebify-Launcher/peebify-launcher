// ------------ Settings and Config ------------
// Reading and saving launcher settings and config keys, a game's update and launch preferences, a custom launcher,
// the FPS unlock, and Steam installs.

use super::*;

use crate::backend::mods::fps_unlock;

pub(crate) use crate::backend::system::config::{SettingChange, SettingValue};

#[derive(Clone, Debug, PartialEq)]
pub struct ConfigNotice {
    pub kind: NotifType,
    pub title: String,
    pub text: String,
    pub save_blocked: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SettingsReply {
    pub settings: HashMap<String, String>,
    pub config_notice: Option<ConfigNotice>,
}

// Turns the backend's settings into the shown words the settings store keeps, with the notice's kind.
pub(super) fn settings_reply(read: crate::backend::system::config::Settings) -> SettingsReply {
    let settings = read.values.iter().map(|(key, value)| (key.clone(), value.as_str().to_string())).collect();
    let config_notice = read.notice.map(|notice| ConfigNotice {
        kind: if notice.warning { NotifType::Warning } else { NotifType::Info },
        title: notice.title,
        text: notice.text,
        save_blocked: notice.save_blocked,
    });
    SettingsReply { settings, config_notice }
}

// Reads the launcher settings and any config notice and hands them to the caller.
pub fn get_settings(cx: &mut Cx<'_>, then: impl FnOnce(&mut Cx<'_>, &mut Screens, SettingsReply) + 'static) {
    use crate::backend::system::config;
    let work = |app: &App| Ok(config::get_settings(app));
    ask_blocking(cx, "get-settings", work, move |cx, screens, read| {
        then(cx, screens, quietly(read).map(settings_reply).unwrap_or_default());
    });
}

// Saves one launcher setting and tells the caller whether it was saved, reporting a failure.
pub fn set_setting(
    cx: &mut Cx<'_>,
    key: &str,
    value: SettingValue,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static,
) {
    use crate::backend::system::config;
    let key = key.to_string();
    let task = move |app: App| async move { config::save_setting(&app, key, value).await };
    act(cx, "set-setting", Some("actions.failed.saveSettings"), task, move |cx, screens, saved| {
        then(cx, screens, saved.is_ok());
    });
}

// Saves one config key and tells the caller whether it was saved, reporting a failure.
pub fn set_config_value(
    cx: &mut Cx<'_>,
    key: &str,
    value: Value,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static,
) {
    use crate::backend::system::config;
    let key = key.to_string();
    let task = move |app: App| async move { config::set_config(&app, key, value).await };
    act(cx, "set-config", Some("actions.failed.saveSetting"), task, move |cx, screens, saved| {
        then(cx, screens, saved.is_ok());
    });
}

// Reads one config key, handing the caller none when the read fails.
pub fn get_config_value(
    cx: &mut Cx<'_>,
    key: &str,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<Value>) + 'static,
) {
    use crate::backend::system::config;
    let key = key.to_string();
    let work = move |app: &App| config::config_value(app, &key);
    ask_blocking(cx, "get-config", work, move |cx, screens, value| then(cx, screens, quietly(value)));
}

// Reads several config keys at once, handing the caller none when the read fails.
pub fn get_config_values(
    cx: &mut Cx<'_>,
    keys: Vec<String>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<Map<String, Value>>) + 'static,
) {
    use crate::backend::system::config;
    let work = move |app: &App| config::config_values(app, &keys);
    ask_blocking(cx, "get-config", work, move |cx, screens, values| then(cx, screens, quietly(values)));
}

// Reads the game's update and launch preferences, handing the caller none when the read fails.
pub fn read_game_config(
    cx: &mut Cx<'_>,
    id: GameId,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<GameConfig>) + 'static,
) {
    get_config_values(cx, game_config_keys(id), move |cx, screens, values| {
        then(cx, screens, values.map(|values| game_config(id, &values)));
    });
}

vocab!(UpdateSchedule {
    Off = "off",
    #[default]
    Daily = "daily",
    Weekly = "weekly",
});

#[derive(Clone, Debug, Default, PartialEq)]
pub struct GameUpdatePrefs {
    pub auto_update: bool,
    pub auto_update_on_startup: bool,
    pub auto_update_schedule: UpdateSchedule,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct GameConfig {
    pub prefs: GameUpdatePrefs,
    pub launch_args: String,
    pub custom_launcher: String,
    pub custom_launcher_args: String,
    pub launch_via_steam: bool,
    pub server_region: String,
}

const GAME_CONFIG_KEYS: [&str; 8] = [
    "autoUpdate",
    "autoUpdateOnStartup",
    "autoUpdateSchedule",
    "launchArgs",
    "customLauncher",
    "customLauncherArgs",
    "launchViaSteam",
    "serverRegion",
];

// Lists the config keys that hold the game's update and launch preferences.
pub fn game_config_keys(id: GameId) -> Vec<String> {
    GAME_CONFIG_KEYS.iter().map(|field| format!("games.{}.{field}", id.as_str())).collect()
}

// Reads the game's update and launch preferences from config values, treating missing flags as on.
pub fn game_config(id: GameId, values: &Map<String, Value>) -> GameConfig {
    let field = |name: &str| values.get(&format!("games.{}.{name}", id.as_str())).unwrap_or(&Value::Null);
    let not_false = |name: &str| field(name) != &Value::Bool(false);
    let schedule = field("autoUpdateSchedule").as_str().and_then(|s| s.parse().ok()).unwrap_or_default();
    GameConfig {
        prefs: GameUpdatePrefs {
            auto_update: not_false("autoUpdate"),
            auto_update_on_startup: not_false("autoUpdateOnStartup"),
            auto_update_schedule: schedule,
        },
        launch_args: string(field("launchArgs")),
        custom_launcher: string(field("customLauncher")),
        custom_launcher_args: string(field("customLauncherArgs")),
        launch_via_steam: not_false("launchViaSteam"),
        server_region: string(field("serverRegion")),
    }
}

// Picks a new custom launcher for the game or clears it, handing the caller the saved path.
pub fn set_custom_launcher(
    cx: &mut Cx<'_>,
    id: GameId,
    pick: bool,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<String>) + 'static,
) {
    use crate::backend::system::config::{self, Picked};
    let game_id = id.as_str().to_string();
    let task = move |app: App| async move { config::set_custom_launcher(&app, game_id, pick).await };
    act(cx, "set-custom-launcher", Some("actions.failed.changeCustomLauncher"), task, move |cx, screens, picked| {
        let path = match picked {
            Ok(Picked::Chosen(path)) => Some(path),
            Ok(Picked::Cancelled) | Err(_) => None,
        };
        then(cx, screens, path);
    });
}

pub use crate::backend::mods::fps_unlock::{FpsUnlock, FpsUnlockPatch, FpsUnlockState};

// Reads the game's FPS unlock settings and hands them to the caller, or none when the read failed.
pub fn read_fps_unlock(
    cx: &mut Cx<'_>,
    id: GameId,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<FpsUnlock>) + 'static,
) {
    let game_id = Some(id.as_str().to_string());
    let task = move |app: App| async move { fps_unlock::get_fps_unlock(&app, game_id).await };
    ask(cx, "get-fps-unlock", task, move |cx, screens, config| then(cx, screens, config.ok()));
}

// Saves changes to the game's FPS unlock and tells the caller whether they apply at next launch.
pub fn set_fps_unlock(
    cx: &mut Cx<'_>,
    id: GameId,
    patch: &FpsUnlockPatch,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<bool>) + 'static,
) {
    let (game_id, patch) = (id.as_str().to_string(), patch.clone());
    let task = move |app: App| async move { fps_unlock::set_fps_unlock(&app, game_id, patch).await };
    act(cx, "set-fps-unlock", Some("actions.failed.saveFpsUnlock"), task, move |cx, screens, applies| {
        then(cx, screens, applies.ok());
    });
}

#[derive(Clone, Debug, PartialEq)]
pub struct FpsUnlockStatus {
    pub game_id: String,
    pub state: FpsUnlockState,
    pub error: Option<String>,
}

// Reads an FPS unlock status event into the game id, its state and any error.
pub fn fps_unlock_status(p: &Value) -> FpsUnlockStatus {
    FpsUnlockStatus {
        game_id: id_of(p),
        state: p.get("state").and_then(Value::as_str).and_then(|state| state.parse().ok()).unwrap_or_default(),
        error: p.get("error").and_then(Value::as_str).map(str::to_string),
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct SteamInstall {
    pub is_steam_install: bool,
    pub steam_found: bool,
    pub in_library: bool,
    pub takeover: bool,
    pub launch_via_steam: bool,
}

// Reads a Steam install check, taking no reply as a plain install that launches through Steam.
pub fn steam_install(detected: Option<&SteamCopy>, launch_via_steam: bool) -> SteamInstall {
    let launch_via_steam = detected.is_none() || launch_via_steam;
    let SteamCopy { is_steam_install, steam_found, in_library, takeover } = detected.copied().unwrap_or_default();
    SteamInstall { is_steam_install, steam_found, in_library, takeover, launch_via_steam }
}

// Checks whether the game is a Steam install, reading the launch-via-Steam choice when not given.
pub fn get_steam_install(
    cx: &mut Cx<'_>,
    id: GameId,
    launch_via_steam: Option<bool>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, SteamInstall) + 'static,
) {
    read_steam_copy(cx, id, move |cx, screens, detected| {
        match launch_via_steam {
            Some(via) => then(cx, screens, steam_install(detected.as_ref(), via)),
            None => {
                let key = format!("games.{}.launchViaSteam", id.as_str());
                get_config_value(cx, &key, move |cx, screens, via| {
                    let via = via != Some(Value::Bool(false));
                    then(cx, screens, steam_install(detected.as_ref(), via));
                });
            }
        }
    });
}
