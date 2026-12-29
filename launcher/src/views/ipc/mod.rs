// ------------ Backend Bridge ------------
// The calls into the backend: the typed call helpers, then typed calls and safe readers for the app, settings,
// customization, library and the launcher's update. Games, mods, overlay and shaders follow.

use std::collections::HashMap;
use std::sync::OnceLock;
use std::time::Duration;

use peebify_ui::thread::Ui;
use peebify_ui::window::WindowId;
use serde_json::{json, Map, Value};

use crate::backend::command::Download;
use crate::backend::system::config::is_set;
use crate::backend::system::host::App;
use crate::views::app::{self, Cx, Screens};
use crate::views::data::{game, is_game_color, GameId, GraphicsApi, ResourceQuality, REGIONS};
use crate::views::store::{job_key, Changed, Notice, NotifType, OnQueued, Stores, WatchId};
use crate::views::text::{now_ms, t};

// ------------ Failures ------------
// A failed action is logged; with a label it also shows an error notification, its text the backend's error or the
// generic one, folded with others of the same key.

// Returns a failure's own text, or the fallback text when it has none.
fn failure_text(error: String, fallback: &str) -> String {
    if error.is_empty() {
        t(fallback)
    } else {
        error
    }
}

// Logs a failed action and, when it has a label, shows an error notification for it.
pub fn surface_failure(
    stores: &mut Stores,
    label: Option<&str>,
    channel: &str,
    detail: Option<&str>,
    key: Option<String>,
) {
    log::warn!("[action] {}: {}", label.unwrap_or(channel), detail.unwrap_or("(no detail)"));
    let Some(label) = label else {
        return;
    };
    let text = detail.filter(|detail| !detail.is_empty()).map_or_else(|| t("common.genericError"), str::to_string);
    stores.notifications.push(Notice::new(NotifType::Error, t(label), text).key(key), now_ms());
    stores.changed.insert(Changed::NOTIFICATIONS);
}

// ------------ The Backend Handle ------------
// Set once when the views start; calls run against it on the backend's task runtime.

static APP: OnceLock<App> = OnceLock::new();

// Keeps the backend handle every call runs against, keeping the first one if set twice.
pub(crate) fn set_app(app: &App) {
    if APP.set(app.clone()).is_err() {
        log::warn!("the views' backend handle was set a second time; the first one stays");
    }
}

// ------------ Calls ------------
// A call keeps its `then` on the UI thread under its id while the backend works, so `then` need not be Send.

type Then<T> = Box<dyn FnOnce(&mut Cx<'_>, &mut Screens, T)>;

struct Pending<T> {
    last: u64,
    waiting: HashMap<u64, (WindowId, Then<T>)>,
}

impl<T> Default for Pending<T> {
    // Starts an independent callback table for each reply type.
    fn default() -> Self {
        Self { last: 0, waiting: HashMap::new() }
    }
}

// Keeps the callback and its window on the UI thread while a worker produces the reply.
fn register<T: 'static>(cx: &mut Cx<'_>, then: Then<T>) -> u64 {
    let pending = cx.ui.slot::<Pending<T>>();
    pending.last += 1;
    let id = pending.last;
    pending.waiting.insert(id, (cx.window, then));
    id
}

// ------------ Typed Backend Calls ------------
// A typed backend function runs on the backend's runtime and its result comes back with no JSON on the way. The label
// names it in timings and logs. A cancel is part of the function's own answer, so only an `Err` is ever told.

type Asked<T> = Result<T, String>;

// Runs a typed backend task on the runtime and hands its result to the asking window, or the main one if it closed.
pub(crate) fn ask<T, F>(
    cx: &mut Cx<'_>,
    label: &'static str,
    task: impl FnOnce(App) -> F + Send + 'static,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Asked<T>) + 'static,
) where
    T: Send + 'static,
    F: std::future::Future<Output = Asked<T>> + Send + 'static,
{
    let then: Then<Asked<T>> = Box::new(then);
    let Some(app) = APP.get().cloned() else {
        log::warn!("[rpc] {label} was called before the views started");
        let error = format!("{label} was called before the views started");
        cx.after(Duration::ZERO, move |cx, screens| then(cx, screens, Err(error)));
        return;
    };
    let id = register(cx, then);
    send(label, id, Box::pin(async move { task(app).await }));
}

// Runs a boxed backend task and posts its result to the UI thread, compiled per reply type and not per call.
fn send<T: Send + 'static>(
    label: &'static str,
    id: u64,
    task: std::pin::Pin<Box<dyn std::future::Future<Output = Asked<T>> + Send>>,
) {
    use crate::backend::system::host;
    host::spawn(async move {
        let result = run_task(label, task).await;
        host::post(move |ui| arrive(ui, id, result));
    });
}

// Runs a typed task on its own so a panic comes back as an error, and records its time and error under the label.
async fn run_task<T: Send + 'static>(
    label: &'static str,
    task: impl std::future::Future<Output = Asked<T>> + Send + 'static,
) -> Asked<T> {
    use crate::backend::system::{host, logger};
    let started = std::time::Instant::now();
    match host::spawn(task).await {
        Ok(result) => {
            logger::record_call(label, started.elapsed(), result.as_ref().err().map(String::as_str));
            result
        }
        Err(died) => {
            let error = died.to_string();
            logger::record_rpc(label, started.elapsed(), &Err(error.clone()));
            Err(error)
        }
    }
}

// Runs blocking typed backend work on the runtime's blocking pool and hands its result back like `ask`.
pub(crate) fn ask_blocking<T: Send + 'static>(
    cx: &mut Cx<'_>,
    label: &'static str,
    work: impl FnOnce(&App) -> Asked<T> + Send + 'static,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Asked<T>) + 'static,
) {
    use crate::backend::system::host;
    let task = move |app: App| async move {
        host::spawn_blocking(move || work(&app)).await.unwrap_or_else(|died| Err(died.to_string()))
    };
    ask(cx, label, task, then);
}

// Runs a typed backend task like `ask` and, when it fails, logs it and shows the labelled error notification.
pub(crate) fn act<T, F>(
    cx: &mut Cx<'_>,
    channel: &'static str,
    label: Option<&'static str>,
    task: impl FnOnce(App) -> F + Send + 'static,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Asked<T>) + 'static,
) where
    T: Send + 'static,
    F: std::future::Future<Output = Asked<T>> + Send + 'static,
{
    ask(cx, channel, task, move |cx, screens, result| {
        tell_failure(cx.stores, label, channel, &result);
        then(cx, screens, result);
    });
}

// Logs a typed call's error and, when it has a label, shows the error notification for it.
fn tell_failure<T>(stores: &mut Stores, label: Option<&'static str>, channel: &'static str, result: &Asked<T>) {
    if let Err(error) = result {
        surface_failure(stores, label, channel, Some(error), None);
    }
}

// Hands a reply to the follow-up waiting under its id, in the main window when the asking one has closed.
fn arrive<T: 'static>(ui: &mut Ui, id: u64, reply: T) {
    let Some((asked, then)) = ui.slot::<Pending<T>>().waiting.remove(&id) else {
        return;
    };
    let windows = ui.slot::<app::Windows>();
    let open = windows.screens.iter().map(|(open, _)| *open);
    let Some(window) = reply_window(asked, open, windows.main, windows.drawer) else {
        return;
    };
    app::with(ui, window, move |cx, screens| then(cx, screens, reply));
}

// Picks the window a reply's follow-up runs in: the asking one while open, else the main window or the drawer.
fn reply_window<W: Copy + PartialEq>(
    asked: W,
    mut open: impl Iterator<Item = W>,
    main: Option<W>,
    drawer: Option<W>,
) -> Option<W> {
    if open.any(|window| window == asked) {
        return Some(asked);
    }
    main.or(drawer)
}

// Opens the launcher's logs folder.
pub fn open_logs_folder(cx: &mut Cx<'_>) {
    use crate::backend::system::config;
    let task = |app: App| async move { config::open_logs_folder(&app).await };
    act(cx, "open-logs-folder", Some("actions.failed.openLogsFolder"), task, |_, _, _| {});
}

// Saves a diagnostics zip to the Downloads folder and tells the caller whether it worked.
pub fn save_diagnostics(cx: &mut Cx<'_>, then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static) {
    use crate::backend::system::config;
    let task = |app: App| async move { config::save_diagnostics(&app).await };
    act(cx, "save-diagnostics", Some("actions.failed.saveDiagnostics"), task, move |cx, screens, result| {
        then(cx, screens, result.is_ok())
    });
}

// Wipes the launcher's own data and tells the caller whether it worked.
pub fn wipe_launcher_data(cx: &mut Cx<'_>, then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static) {
    use crate::backend::system::config;
    let task = |app: App| async move { config::wipe_launcher_data(&app).await };
    act(cx, "wipe-launcher-data", Some("actions.failed.wipeLauncherData"), task, move |cx, screens, result| {
        then(cx, screens, result.is_ok())
    });
}

// ------------ Typed Calls ------------
// Typed calls into the backend and readers that give their replies safe defaults: the app, settings and config,
// customization and library, network and window, and playtime. Games, mods, overlay and shaders have their own files.

// ------------ Normalisers ------------
// Readers for untrusted JSON (strings, objects, game ids, JavaScript's truthiness), the backend's word lists, and a
// choice labelled from the strings.

// Reads a string from the reply, or an empty one when it is not a string.
pub fn string(v: &Value) -> String {
    v.as_str().unwrap_or_default().to_string()
}

// Returns the value as an object map, or none when it is not an object.
pub fn rec(v: &Value) -> Option<&Map<String, Value>> {
    v.as_object()
}

// Reads the payload's game id as text, giving an empty string when it is missing or null.
pub fn id_of(p: &Value) -> String {
    match p.get("gameId") {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(id)) => id.clone(),
        Some(other) => other.to_string(),
    }
}

// Reads a list as strings, writing non-string items out as JSON, or an empty list.
pub fn strings(v: &Value) -> Vec<String> {
    let text = |item: &Value| item.as_str().map_or_else(|| item.to_string(), str::to_string);
    v.as_array().map(|list| list.iter().map(text).collect()).unwrap_or_default()
}

macro_rules! vocab {
    ($name:ident { $($(#[$attr:meta])* $variant:ident = $wire:literal),+ $(,)? }) => {
        #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
        pub enum $name {
            $($(#[$attr])* $variant),+
        }

        impl $name {
            pub const ALL: &'static [$name] = &[$($name::$variant),+];

            // Returns the word the backend uses for this choice.
            pub fn as_str(self) -> &'static str {
                match self {
                    $($name::$variant => $wire),+
                }
            }
        }

        impl std::str::FromStr for $name {
            type Err = ();

            // Reads a choice from the backend's word, refusing any word it does not know.
            fn from_str(value: &str) -> Result<$name, ()> {
                $name::ALL.iter().copied().find(|choice| choice.as_str() == value).ok_or(())
            }
        }

        impl<'de> serde::Deserialize<'de> for $name {
            // Reads a choice from the reply, falling back to the default for an unknown or missing word.
            fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<$name, D::Error> {
                let value = serde_json::Value::deserialize(deserializer)?;
                Ok(value.as_str().and_then(|wire| wire.parse().ok()).unwrap_or_default())
            }
        }
    };
}

pub(crate) use vocab;

pub struct Choice<V: 'static> {
    pub value: V,
    label_key: &'static str,
}

impl<V> Choice<V> {
    // Returns the choice's label in the current language.
    pub fn label(&self) -> String {
        t(self.label_key)
    }
}

mod downloads;
mod games;
mod library;
mod mods;
mod overlay;
mod playtime;
mod settings;
mod shaders;
mod updates;

pub use downloads::*;
pub use games::*;
pub use library::*;
pub use mods::*;
pub use overlay::*;
pub use playtime::*;
pub use settings::*;
pub use shaders::*;
pub use updates::*;

// ------------ App ------------
// The launcher's version and build channel, and an install that was started but not finished.

pub(crate) use crate::backend::system::config::PendingInstall;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BuildType {
    #[default]
    Stable,
    Beta,
}

// Returns the translated name of the stable or beta build channel.
pub fn channel_label(build: BuildType) -> String {
    match build {
        BuildType::Stable => t("ipc.channel.stable"),
        BuildType::Beta => t("ipc.channel.beta"),
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct AppInfo {
    pub version: String,
    pub build_type: BuildType,
}

// Builds the app info from the version and build channel, using 0.0.0 when the version is missing.
fn app_info_of(version: &str, build: &str) -> AppInfo {
    AppInfo {
        version: if version.is_empty() { "0.0.0".to_string() } else { version.to_string() },
        build_type: if build == "beta" { BuildType::Beta } else { BuildType::Stable },
    }
}

// Reads the launcher's version and build channel and hands them to the caller.
pub fn app_info(cx: &mut Cx<'_>, then: impl FnOnce(&mut Cx<'_>, &mut Screens, AppInfo) + 'static) {
    let info = app_info_of(crate::backend::system::host::VERSION, crate::backend::BUILD_TYPE);
    cx.after(Duration::ZERO, move |cx, screens| then(cx, screens, info));
}

// ------------ Network and Window ------------
// Online status, the window's own buttons, maximize and power saving, opening a link, and the events that say a game
// finished installing or was found on disk.

// Reads whether the launcher is online and hands the answer to the caller.
pub fn get_network_status(cx: &mut Cx<'_>, then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<bool>) + 'static) {
    use crate::backend::system::http;
    let work = |_: &App| Ok(http::is_online_cached());
    ask_blocking(cx, "get-network-status", work, move |cx, screens, online| then(cx, screens, quietly(online)));
}

// Asks the backend to check the network again and hands the caller the new answer.
pub fn network_recheck(cx: &mut Cx<'_>, then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<bool>) + 'static) {
    use crate::backend::system::http;
    let task = |app: App| async move { http::network_recheck(&app).await };
    ask(cx, "network-recheck", task, move |cx, screens, online| then(cx, screens, quietly(online)));
}

// Logs a typed read's error and passes none in its place.
fn quietly<T>(result: Asked<T>) -> Option<T> {
    result.inspect_err(|error| log::warn!("[read] {error}")).ok()
}

// Reads a network change event, counting anything but an explicit offline as online.
pub fn network_status_changed(p: &Value) -> bool {
    p.get("isOnline") != Some(&Value::Bool(false))
}

// Reads an install finished event into the game id and its version, if given.
pub fn installation_complete(p: &Value) -> (String, Option<String>) {
    (string(&p["gameId"]), p.get("version").and_then(Value::as_str).map(str::to_string))
}

// Reads the ids of games just found on disk.
pub fn games_detected(p: &Value) -> Vec<String> {
    p.get("gameIds").map(strings).unwrap_or_default()
}

// Reads a power saving event, counting anything but an explicit false as on.
pub fn renderer_power_save(p: &Value) -> bool {
    p != &Value::Bool(false)
}

// Reads whether the window is now covered, counting only an explicit true.
pub fn window_covered(p: &Value) -> bool {
    p == &Value::Bool(true)
}

// Reads whether the window is maximized from a window state.
pub fn window_maximized_changed(p: &Value) -> bool {
    p.get("maximized").is_some_and(is_set)
}

// Maximizes or restores the window and tells the caller whether it is now maximized.
pub fn toggle_maximize_window(cx: &mut Cx<'_>, then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static) {
    use crate::backend::system::window;
    let task = |app: App| async move { window::toggle_maximize_window(&app).await };
    ask(cx, "toggle-maximize-window", task, move |cx, screens, maximized| {
        then(cx, screens, quietly(maximized).unwrap_or(false))
    });
}

// Reads whether the window is maximized and hands the answer to the caller.
pub fn get_window_maximized(cx: &mut Cx<'_>, then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static) {
    use crate::backend::system::window;
    let task = |app: App| async move { window::get_window_state(&app).await };
    ask(cx, "get-window-state", task, move |cx, screens, maximized| {
        then(cx, screens, quietly(maximized).unwrap_or(false))
    });
}

// Logs a failed window command.
fn window_done(_: &mut Cx<'_>, _: &mut Screens, result: Asked<()>) {
    if let Err(error) = result {
        log::warn!("[window] {error}");
    }
}

// Minimizes the launcher window.
pub fn minimize_window(cx: &mut Cx<'_>) {
    use crate::backend::system::window;
    ask(cx, "minimize-window", |app: App| async move { window::minimize_window(&app).await }, window_done);
}

// Closes the launcher window.
pub fn close_window(cx: &mut Cx<'_>) {
    use crate::backend::system::window;
    ask(cx, "close-window", |app: App| async move { window::close_window(&app).await }, window_done);
}

// Tells the backend the quit prompt's answer: quit, keep running in the tray, or cancel.
pub fn answer_quit(cx: &mut Cx<'_>, answer: crate::backend::system::window::QuitAnswer) {
    use crate::backend::system::window;
    let task = move |app: App| async move { window::quit_prompt_answer(&app, answer).await };
    ask(cx, "quit-prompt-answer", task, window_done);
}

// Opens a link in the default browser, doing nothing for an empty one.
pub fn open_external(cx: &mut Cx<'_>, url: &str) {
    use crate::backend::system::config;
    if url.is_empty() {
        return;
    }
    let url = url.to_string();
    let task = move |_: App| config::open_external_url(url);
    act(cx, "open-external-url", Some("actions.failed.openLink"), task, |_, _, _| {});
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use super::*;

    // ------------ Typed Calls Tests ------------
    // What a typed task hands back, when a failed action tells about itself, and where a reply lands.

    fn errors(stores: &Stores) -> Vec<String> {
        stores.notifications.items.iter().filter(|n| n.kind == NotifType::Error).map(|n| n.text.clone()).collect()
    }

    #[test]
    fn a_labelled_failure_shows_its_error_and_an_unlabelled_one_only_logs() {
        let mut stores = Stores::default();
        surface_failure(&mut stores, None, "set-overlay-hotkey", Some("Nope."), None);
        assert!(errors(&stores).is_empty());
        assert!(!stores.changed.meets(Changed::NOTIFICATIONS));
        let label = Some("actions.failed.changeModsFolder");
        surface_failure(&mut stores, label, "set-mods-path", Some("Access denied."), None);
        assert_eq!(errors(&stores), ["Access denied."]);
        assert!(stores.changed.meets(Changed::NOTIFICATIONS));
    }

    #[test]
    fn a_typed_task_gives_its_own_result_and_a_panic_comes_back_as_an_error() {
        use crate::backend::system::host::block_on;
        assert_eq!(block_on(run_task("typed-test", async { Ok(7) })), Ok(7));
        let failed = block_on(run_task::<u8>("typed-test", async { Err("Disk full.".to_string()) }));
        assert_eq!(failed, Err("Disk full.".to_string()));
        let died = block_on(run_task::<u8>("typed-test", async { panic!("gone") }));
        assert!(died.is_err_and(|error| error.contains("panic")));
    }

    #[test]
    fn a_typed_action_tells_its_error_once_and_a_success_or_no_label_quietly() {
        let mut stores = Stores::default();
        tell_failure(&mut stores, Some("actions.failed.removeSession"), "playtime-delete-session", &Ok(()));
        tell_failure::<()>(&mut stores, None, "playtime-delete-session", &Err("Nope.".to_string()));
        assert!(errors(&stores).is_empty());
        let failed: Asked<()> = Err("That session could not be found.".to_string());
        tell_failure(&mut stores, Some("actions.failed.removeSession"), "playtime-delete-session", &failed);
        assert_eq!(errors(&stores), ["That session could not be found."]);
    }

    #[test]
    fn a_reply_for_a_closed_window_still_runs_in_the_main_window_so_the_stores_settle() {
        assert_eq!(reply_window(2, [1, 2].into_iter(), Some(1), Some(2)), Some(2));
        assert_eq!(reply_window(2, [1].into_iter(), Some(1), None), Some(1));
        assert_eq!(reply_window(3, [2].into_iter(), None, Some(2)), Some(2));
        assert_eq!(reply_window(3, std::iter::empty(), None, None), None);
    }

    #[test]
    fn a_failure_without_detail_shows_the_generic_text() {
        let mut stores = Stores::default();
        surface_failure(&mut stores, Some("actions.failed.deleteMod"), "delete-mod", Some(""), Some("k".to_string()));
        assert_eq!(errors(&stores), [t("common.genericError")]);
        assert_eq!(stores.notifications.items[0].title, t("actions.failed.deleteMod"));
        assert_eq!(stores.notifications.items[0].key.as_deref(), Some("k"));
    }

    // ------------ Mods Bridge Tests ------------
    // The mod events read their game.

    #[test]
    fn mod_status_and_loader_events_read_their_game() {
        assert_eq!(mods_status_changed(&json!({})), None);
        assert_eq!(mods_status_changed(&json!({ "gameId": "zzz" })).as_deref(), Some("zzz"));
        assert_eq!(mod_ini_changed(&json!({ "gameId": "zzz", "settingId": "x" })), "zzz");
    }

    // ------------ GameBanana Client Tests ------------
    // What a failed feed tells the user, what an install is called, and how an install's outcome reads.

    #[test]
    fn says_gamebanana_cant_be_reached_for_no_error_or_a_network_error() {
        let unreachable =
            FeedError { title: t("ipc.gamebanana.unreachable.title"), text: t("ipc.gamebanana.unreachable.text") };
        assert_eq!(feed_error_text(""), unreachable);
        assert_eq!(feed_error_text("Request error: dns"), unreachable);
        assert_eq!(feed_error_text("operation timed out"), unreachable);
    }

    #[test]
    fn says_gamebanana_is_busy_for_rate_limits_server_errors_and_bad_bodies() {
        let busy = FeedError { title: t("ipc.gamebanana.loadFailed"), text: t("ipc.gamebanana.busy") };
        assert_eq!(feed_error_text("HTTP 429"), busy);
        assert_eq!(feed_error_text("HTTP 502"), busy);
        assert_eq!(feed_error_text("Invalid JSON at 3"), busy);
    }

    #[test]
    fn shows_any_other_error_as_it_is() {
        let shown = FeedError { title: t("ipc.gamebanana.loadFailed"), text: "HTTP 404".to_string() };
        assert_eq!(feed_error_text("HTTP 404"), shown);
        assert_eq!(feed_error_text("HTTP 5x").text, "HTTP 5x");
    }

    #[test]
    fn an_install_reads_as_installed_cancelled_or_failed_with_its_reason() {
        use crate::backend::mods::gamebanana::ModInstall as Outcome;
        let done = Outcome::Installed { installed: vec!["Hat".to_string()], already_installed: true };
        let expected = ModInstall::Installed { installed: vec!["Hat".to_string()], already_installed: true };
        assert_eq!(mods::mod_install(Ok(done)), expected);
        assert_eq!(mods::mod_install(Ok(Outcome::Cancelled)), ModInstall::Cancelled);
        let damaged = ModInstall::Failed("Archive damaged.".to_string());
        assert_eq!(mods::mod_install(Err("Archive damaged.".to_string())), damaged);
        let unfinished = ModInstall::Failed(t("ipc.gamebanana.installUnfinished"));
        assert_eq!(mods::mod_install(Err(String::new())), unfinished);
    }

    #[test]
    fn an_install_refuses_ids_that_are_not_positive() {
        let request = InstallRequest { mod_id: 7, file_id: -1, mod_name: "Hat".to_string(), thumbnail_url: None };
        let args = mods::install_args(GameId::Wuwa, &request);
        assert_eq!((args.game_id.as_deref(), args.mod_id, args.file_id), (Some("wuwa"), 7, 0));
        assert_eq!((args.title.as_str(), args.thumbnail), ("Hat", None));
    }

    #[test]
    fn names_an_install_by_its_file_only_when_the_mod_has_more_than_one() {
        assert_eq!(install_label("Hat", 1, "hat.zip"), "Hat");
        assert_eq!(install_label("Hat", 2, "Red Hat.7z"), "Hat (Red Hat)");
        assert_eq!(install_label("Hat", 2, ".zip"), "Hat");
    }

    // ------------ Overlay Bridge Tests ------------
    // Every overlay shortcut and audio track the backend lists is named from the UI's own strings, the track rules, and
    // the capture readers.

    const HOTKEYS: [(&str, &str); 4] = [
        ("overlayHotkey", "Open the overlay"),
        ("overlayShotHotkey", "Screenshot"),
        ("overlayRecHotkey", "Start or stop recording"),
        ("overlayReplayHotkey", "Save the last 30 seconds"),
    ];

    const TRACKS: [(&str, &str); 4] =
        [("desktop", "Desktop"), ("mic", "Microphone"), ("game", "Game"), ("discord", "Discord")];

    fn owned(list: &[&str]) -> Vec<String> {
        list.iter().map(|item| item.to_string()).collect()
    }

    #[test]
    fn names_every_overlay_shortcut_from_the_uis_strings() {
        for (id, text) in HOTKEYS {
            assert_eq!(hotkey_label(id, "sent"), text);
        }
    }

    #[test]
    fn keeps_the_label_the_backend_sent_for_a_shortcut_it_does_not_know() {
        assert_eq!(hotkey_label("overlayNewHotkey", "Something new"), "Something new");
    }

    #[test]
    fn names_every_audio_track_from_the_uis_strings() {
        for (id, text) in TRACKS {
            assert_eq!(audio_track_label(id, "sent"), text);
        }
    }

    #[test]
    fn keeps_the_label_the_backend_sent_for_a_track_it_does_not_know() {
        assert_eq!(audio_track_label("constructor", "Something new"), "Something new");
    }

    #[test]
    fn the_desktop_track_and_the_per_app_tracks_exclude_each_other() {
        assert_eq!(toggled_audio_tracks(&owned(&["game", "mic", "discord"]), "desktop"), owned(&["mic", "desktop"]));
        assert_eq!(toggled_audio_tracks(&owned(&["desktop", "mic"]), "game"), owned(&["mic", "game"]));
        assert_eq!(toggled_audio_tracks(&owned(&["desktop"]), "mic"), owned(&["desktop", "mic"]));
        assert_eq!(toggled_audio_tracks(&owned(&["desktop", "mic"]), "desktop"), owned(&["mic"]));
    }

    #[test]
    fn the_capture_list_refreshes_on_new_and_deleted_captures_and_a_new_folder() {
        let changed = [
            CaptureEvent::Saved { path: "C:/a.png".to_string(), item: None },
            CaptureEvent::RecordStopped { path: "C:/a.mp4".to_string(), duration_ms: 1, reason: None, item: None },
            CaptureEvent::Deleted("C:/a.png".to_string()),
            CaptureEvent::Added(None),
            CaptureEvent::ReplaySaved { path: "C:/b.mp4".to_string(), duration_ms: 1, item: None },
            CaptureEvent::ThumbsReady,
        ];
        assert!(changed.iter().all(captures_changed));
        let unchanged = [
            CaptureEvent::RecordStarted { warnings: Vec::new() },
            CaptureEvent::RecordStarting,
            CaptureEvent::Failed("No game is running.".to_string()),
            CaptureEvent::ReplayFailed("Nothing has been recorded yet.".to_string()),
        ];
        assert!(!unchanged.iter().any(captures_changed));
        use crate::backend::system::config::SettingChange;
        let change = |key: Option<&str>| SettingChange { key: key.map(str::to_string), value: None };
        assert!(capture_folder_changed(&change(Some("overlayCaptureFolder"))));
        assert!(capture_folder_changed(&change(Some("behavior.overlayCaptureFolder"))));
        assert!(!capture_folder_changed(&change(Some("language"))));
        assert!(!capture_folder_changed(&change(None)));
    }

    #[test]
    fn a_saved_or_cut_capture_carries_its_item_and_a_deleted_one_does_not() {
        let shot = MediaItem {
            path: "C:/a.png".to_string(),
            kind: MediaKind::Screenshot,
            game_id: None,
            name: "a.png".to_string(),
            size_bytes: 1.0,
            taken_at: 0.0,
            thumb_path: None,
            favourite: false,
            duration_ms: None,
            read_only: false,
        };
        let saved = CaptureEvent::Saved { path: shot.path.clone(), item: Some(shot.clone()) };
        assert_eq!(captured_item(&saved), Some(&shot));
        assert_eq!(captured_item(&CaptureEvent::Added(Some(shot.clone()))), Some(&shot));
        assert_eq!(captured_item(&CaptureEvent::Added(None)), None);
        assert_eq!(captured_item(&CaptureEvent::Deleted(shot.path.clone())), None);
    }

    // ------------ Shader Bridge Tests ------------
    // The shader events and the overview keep what the backend sent, its counts and sizes read as numbers.

    #[test]
    fn progress_keeps_the_refused_count_and_how_long_a_compile_has_not_moved() {
        use crate::backend::shaders::{jobs::Kind, ShaderProgress, ShownPhase};
        let progress = ShaderProgress {
            game_id: "bd2".to_string(),
            kind: Kind::Compile,
            phase: ShownPhase::Compiling,
            done: 5,
            total: 9,
            rate: f64::NAN,
            eta: 3.0,
            prelaunch: false,
            workers: None,
            threads: None,
            refused: Some(2),
            stalled_secs: Some(90),
            skipped: None,
            exe_name: Some("BrownDust II.exe".to_string()),
        };
        let job = shader_progress(&progress);
        assert_eq!((job.game_id.as_str(), job.done, job.total, job.phase), ("bd2", 5.0, 9.0, ShaderPhase::Compiling));
        assert_eq!((job.refused, job.stalled_secs, job.workers), (Some(2.0), Some(90.0), None));
        assert_eq!((job.rate, job.eta, job.exe_name.as_str()), (0.0, 3.0, "BrownDust II.exe"));
        let scan = shader_progress(&ShaderProgress { kind: Kind::Scan, exe_name: None, ..progress });
        assert_eq!((scan.kind, scan.exe_name.as_str()), (ShaderJobKind::Scan, ""));
    }

    #[test]
    fn the_queue_event_shows_every_item_and_finished_job() {
        use crate::backend::shaders::jobs::{Ended, Finished, ItemView, Kind, QueueView, Source, Wait};
        let item = ItemView {
            game_id: "zzz".to_string(),
            source: Source::Background,
            kind: Kind::Compile,
            then_compile: false,
            running: true,
            estimate_secs: Some(12.0),
            cache_bytes: Some(10),
            cache_estimate: None,
            cache_growth: Some(5),
            cache_capped: true,
            waiting_for: Some(Wait::Battery),
        };
        let finished = Finished {
            game_id: "hsr".to_string(),
            ended: Ended::Scanned,
            code: None,
            kind: Some(Kind::Scan),
            source: Some(Source::Now),
            prelaunch: false,
            scan: None,
            done: 3,
            total: 4,
            refused: 0,
            skipped: 1,
            secs: None,
            at_ms: 99,
        };
        let head = Some("zzz".to_string());
        let view = QueueView { started: true, paused: false, head, items: vec![item], finished: vec![finished] };
        let queue = shader_queue(&view);
        assert!(queue.started && !queue.paused);
        assert_eq!(queue.head.as_deref(), Some("zzz"));
        assert_eq!(queue.items[0].waiting_for, Some(ShaderWaitingFor::Battery));
        assert_eq!(queue.items[0].source, ShaderQueueSource::Background);
        assert_eq!((queue.items[0].cache_bytes, queue.items[0].cache_estimate), (Some(10.0), None));
        let ended = &queue.finished[0];
        assert_eq!((ended.outcome, ended.kind), (ShaderOutcome::Scanned, Some(ShaderJobKind::Scan)));
        assert_eq!((ended.skipped, ended.at_ms), (1.0, 99.0));
        assert_eq!(shader_queue(&QueueView::default()), ShaderQueueState::default());
    }

    #[test]
    fn recorded_cloud_and_ask_events_keep_what_the_backend_sent() {
        use crate::backend::shaders::cloud::{CloudView, State};
        use crate::backend::shaders::recorder::{Recorded, RecordedStatus};
        use crate::backend::shaders::verdict::Asked;
        let told = Recorded { game_id: "wuwa".into(), status: RecordedStatus::AntiCheat, ..Recorded::default() };
        let recorded = shader_recorded(&told);
        assert_eq!((recorded.status, recorded.added, recorded.attached), (ShaderRecordedStatus::AntiCheat, 0.0, false));
        assert_eq!(shader_recorded(&Recorded::default()).status, ShaderRecordedStatus::Unknown);
        let cloud = cloud_status(&CloudView { state: State::Waiting, retry_at_ms: Some(9), ..CloudView::default() });
        assert_eq!((cloud.state, cloud.retry_at_ms, cloud.uploading), (CloudState::Waiting, Some(9.0), false));
        let ask = shader_ask(&Asked { game_ids: vec!["zzz".into()], held: vec![("zzz".into(), 10)] });
        assert_eq!(ask.game_ids, ["zzz"]);
        assert_eq!(ask.held, [ShaderHeld { game_id: "zzz".to_string(), bytes: 10.0 }]);
        assert_eq!(shader_ask(&Asked::default()), ShaderAsk::default());
    }

    #[test]
    fn the_overview_keeps_the_backends_words_and_reads_its_counts_as_numbers() {
        use crate::backend::shaders::cloud::{CloudView, State};
        use crate::backend::shaders::gpu::{Gpu, Vendor};
        use crate::backend::shaders::recorder::{Live, RecorderPhase};
        use crate::backend::shaders::status::{CacheView, GameStatus, Overview};
        use crate::backend::shaders::verdict::{StatusCode, Why, WhyVars};
        use peebify_helpers::shaders::nvapi::Limit;
        let gpu = Gpu {
            vendor: Vendor::Amd,
            name: "RX".into(),
            luid: 0,
            ids: (0, 0, 0),
            memory: 0,
            driver_id: String::new(),
            driver_version: "24.1".into(),
        };
        let game = GameStatus {
            game_id: "zzz".into(),
            status: StatusCode::Stale,
            why: Some(Why::CanCompileMore),
            why_vars: WhyVars { from: Some("1".into()), count: Some(500), ..WhyVars::default() },
            items: 40,
            cache_bytes: Some(10),
            recorder: Some(Live { phase: RecorderPhase::Recording, total: 7, ..Live::default() }),
            ..GameStatus::default()
        };
        let overview = shader_overview(&Overview {
            gpu: Some(gpu),
            cache: CacheView { used_bytes: 5, limit: Some(Limit { raw: 0, is_default: true }), ..CacheView::default() },
            games: vec![game],
            cloud: CloudView { state: State::Synced, ..CloudView::default() },
            ..Overview::default()
        });
        assert_eq!(overview.gpu.map(|gpu| gpu.vendor), Some(ShaderVendor::Amd));
        let limit = overview.cache.limit.unwrap();
        assert_eq!((limit.is_default, limit.off, overview.cache.used_bytes), (true, true, 5.0));
        let game = &overview.games[0];
        assert_eq!(
            (game.status, game.why, game.reason),
            (ShaderStatusCode::Stale, Some(ShaderWhy::CanCompileMore), None)
        );
        assert_eq!((game.why_vars.from.as_deref(), game.why_vars.count), (Some("1"), Some(500.0)));
        assert_eq!((game.items, game.cache_bytes, game.cache_on_disk), (40.0, Some(10.0), None));
        assert_eq!(game.recorder.as_ref().map(|r| (r.phase, r.total)), Some((ShaderRecorderPhase::Recording, 7.0)));
        assert_eq!((game.coverage, overview.cloud.state), (ShaderCoverage::None, CloudState::Synced));
        assert!(overview.queue.items.is_empty());
    }

    #[test]
    fn every_failure_code_reads_back_from_its_saved_word() {
        assert_eq!(ShaderFailureCode::ALL.len(), 21);
        for code in ShaderFailureCode::ALL {
            assert_eq!(code.as_str().parse::<ShaderFailureCode>(), Ok(code));
        }
        assert_eq!("brand-new".parse::<ShaderFailureCode>(), Err(()));
    }
}

#[cfg(test)]
mod ipc_tests {
    use crate::views::data::{game, GraphicsApi, ResourceQuality};

    use super::{customization, customization_keys, norm_slice, quality_check, QualityFiles, *};

    // ------------ Backend Bridge Tests ------------
    // Config, library and settings reads that fail or come back partly filled, the customization and quality readers,
    // playtime, the window events, the normalisers and the word lists.

    fn values(pairs: &[(&str, Value)]) -> Map<String, Value> {
        pairs.iter().map(|(key, value)| (key.to_string(), value.clone())).collect()
    }

    #[test]
    fn reads_a_games_settings_in_one_targeted_get_config_call() {
        let keys = game_config_keys(GameId::Wuwa);
        assert_eq!(keys.len(), 8);
        assert!(keys.iter().all(|key| key.starts_with("games.wuwa.")));
        let mut cfg: Map<String, Value> = keys.iter().map(|key| (key.clone(), Value::Null)).collect();
        cfg.extend(values(&[
            ("games.wuwa.autoUpdate", json!(false)),
            ("games.wuwa.autoUpdateSchedule", json!("weekly")),
            ("games.wuwa.launchArgs", json!("-dx11")),
            ("games.wuwa.launchViaSteam", json!(false)),
        ]));
        let config = game_config(GameId::Wuwa, &cfg);
        let prefs = GameUpdatePrefs {
            auto_update: false,
            auto_update_on_startup: true,
            auto_update_schedule: UpdateSchedule::Weekly,
        };
        let wanted = GameConfig { prefs, launch_args: "-dx11".to_string(), ..GameConfig::default() };
        assert_eq!(config, wanted);
    }

    #[test]
    fn an_unknown_schedule_falls_back_to_daily() {
        let cfg = values(&[("games.zzz.autoUpdateSchedule", json!("hourly"))]);
        assert_eq!(game_config(GameId::Zzz, &cfg).prefs.auto_update_schedule, UpdateSchedule::Daily);
    }

    #[test]
    fn reads_only_the_library_key_for_the_library() {
        let read = library(Some(&json!({ "visible": ["wuwa", "wuwa", "nope"], "setupComplete": true })));
        assert_eq!(read, LibraryRead::Saved(LibraryConfig { visible: vec![GameId::Wuwa], setup_complete: true }));
    }

    #[test]
    fn tells_a_failed_library_read_from_a_first_run_with_nothing_saved() {
        assert_eq!(library(None), LibraryRead::Failed);
        assert_eq!(library(Some(&Value::Null)), LibraryRead::Empty);
        assert_eq!(library(Some(&json!(false))), LibraryRead::Empty);
        let odd = library(Some(&json!({ "visible": "wuwa" })));
        assert_eq!(odd, LibraryRead::Saved(LibraryConfig::default()));
    }

    #[test]
    fn the_settings_read_shows_flags_and_text_as_words_with_the_notice_kind() {
        use crate::backend::system::config::{ConfigNotice as Notice, Settings};
        let values = HashMap::from([
            ("language".to_string(), SettingValue::Text("en".to_string())),
            ("osNotifications".to_string(), SettingValue::Flag(false)),
        ]);
        let notice = Notice { warning: true, title: "Config".into(), text: "Read only.".into(), save_blocked: true };
        let read = settings_reply(Settings { values, notice: Some(notice) });
        assert_eq!(read.settings.len(), 2);
        assert_eq!((read.settings["language"].as_str(), read.settings["osNotifications"].as_str()), ("en", "false"));
        let notice = read.config_notice.unwrap();
        assert_eq!((notice.kind, notice.title.as_str(), notice.save_blocked), (NotifType::Warning, "Config", true));
        let plain = Notice { warning: false, title: "T".into(), text: "X".into(), save_blocked: false };
        let plain = settings_reply(Settings { notice: Some(plain), ..Settings::default() }).config_notice;
        assert_eq!(plain.map(|n| (n.kind, n.save_blocked)), Some((NotifType::Info, false)));
        assert_eq!(settings_reply(Settings::default()), SettingsReply::default());
    }

    #[test]
    fn customization_keeps_known_values_and_lowercases_colors() {
        let cfg = values(&[
            ("wallpaper", json!({ "wuwa": { "type": "custom", "path": "C:/a.png" }, "nope": {}, "zzz": null })),
            ("gameIcons", json!([])),
            ("games.wuwa.graphicsApi", json!("dx12")),
            ("games.zzz.graphicsApi", json!("vulkan")),
            ("games.wuwa.resourceQuality", json!("uhd")),
            ("games.wuwa.playtimeColor", json!(" #A1B2C3 ")),
            ("games.zzz.playtimeColor", json!("red")),
            ("games.wuwa.voicePackLanguage", json!("ja-jp")),
            ("games.zzz.voicePackLanguage", json!("fr-fr")),
        ]);
        let read = customization(&cfg);
        assert_eq!(
            read.wallpaper[&GameId::Wuwa],
            MediaSlice { kind: MediaType::Custom, path: Some("C:/a.png".to_string()) }
        );
        assert_eq!(read.wallpaper[&GameId::Zzz], MediaSlice::default());
        assert_eq!(read.wallpaper.len(), 2);
        assert!(read.game_icons.is_empty());
        assert_eq!(read.graphics_api, HashMap::from([(GameId::Wuwa, GraphicsApi::Dx12)]));
        assert_eq!(read.resource_quality, HashMap::from([(GameId::Wuwa, ResourceQuality::Uhd)]));
        assert_eq!(read.playtime_color, HashMap::from([(GameId::Wuwa, "#a1b2c3".to_string())]));
        assert_eq!(read.voice_pack, HashMap::from([(GameId::Wuwa, VoicePackLanguage::JaJp)]));
        assert_eq!(customization_keys().len(), 2 + 4 * GameId::ALL.len());
    }

    #[test]
    fn resource_quality_drops_unknown_qualities_and_half_sizes() {
        use crate::backend::games::quality::QualityBytes;
        let bytes = |download_bytes, install_bytes| QualityBytes { download_bytes, install_bytes };
        let raw = ResourceQualities {
            installed: vec!["hd".to_string(), "8k".to_string()],
            sizes: HashMap::from([("hd".to_string(), bytes(10.0, 20.0)), ("8k".to_string(), bytes(1.0, 1.0))]),
            steam_quality: Some("sd".to_string()),
        };
        let read = resource_quality(Some(&raw));
        assert_eq!(read.installed, [ResourceQuality::Hd]);
        let sizes = read.sizes.unwrap();
        assert_eq!(sizes.len(), 1);
        assert_eq!(sizes[&ResourceQuality::Hd], QualitySize { download_bytes: 10.0, install_bytes: 20.0 });
        assert_eq!(read.steam_quality, Some(ResourceQuality::Sd));
        let empty = resource_quality(Some(&ResourceQualities::default()));
        assert_eq!((empty.sizes, empty.steam_quality), (None, None));
        assert_eq!(resource_quality(None), ResourceQualityInfo::default());
    }

    #[test]
    fn a_quality_check_needs_both_qualities_and_keeps_counted_files() {
        use crate::backend::games::quality::QualityFiles as Counted;
        let good = QualityCheckReply {
            selected: "hd".to_string(),
            launch_with: "sd".to_string(),
            on_disk: vec!["sd".to_string(), "x".to_string()],
            files: HashMap::from([("hd".to_string(), Counted { present: 3.0, total: 9.0 })]),
        };
        let check = quality_check(Ok(good.clone())).unwrap();
        assert_eq!((check.selected, check.launch_with), (ResourceQuality::Hd, ResourceQuality::Sd));
        assert_eq!(check.on_disk, [ResourceQuality::Sd]);
        assert_eq!(check.files, HashMap::from([(ResourceQuality::Hd, QualityFiles { present: 3.0, total: 9.0 })]));
        assert_eq!(quality_check(Err("No files.".to_string())), Err("No files.".to_string()));
        assert_eq!(quality_check(Err(String::new())), Err(t("common.genericError")));
        let unknown = QualityCheckReply { launch_with: "8k".to_string(), ..good };
        assert_eq!(quality_check(Ok(unknown)), Err(t("common.genericError")));
    }

    #[test]
    fn the_fps_unlock_and_steam_reads_start_from_their_defaults() {
        let fps = FpsUnlock::default();
        assert!(!fps.supported && !fps.enabled);
        assert_eq!((fps.target_fps, fps.background_fps), (120.0, 30.0));
        let status = fps_unlock_status(&json!({ "gameId": "hsr", "state": "weird" }));
        assert_eq!(status, FpsUnlockStatus { game_id: "hsr".to_string(), state: FpsUnlockState::Idle, error: None });
        let ready = fps_unlock_status(&json!({ "gameId": "hsr", "state": "ready", "error": "x" }));
        assert_eq!((ready.state, ready.error.as_deref()), (FpsUnlockState::Ready, Some("x")));
        assert_eq!(fps_unlock_status(&json!({ "gameId": "hsr", "state": 3 })).state, FpsUnlockState::Idle);
        let none = steam_install(None, false);
        assert_eq!((none.is_steam_install, none.launch_via_steam), (false, true));
        let copy = SteamCopy { is_steam_install: true, in_library: true, ..SteamCopy::default() };
        let found = steam_install(Some(&copy), false);
        assert!(found.is_steam_install && found.in_library);
        assert!(!found.steam_found && !found.takeover && !found.launch_via_steam);
    }

    #[test]
    fn the_app_version_and_build_fall_back() {
        let none = app_info_of("", "stable");
        assert_eq!(none, AppInfo { version: "0.0.0".to_string(), build_type: BuildType::Stable });
        let beta = app_info_of("5.1.1", "beta");
        assert_eq!(beta, AppInfo { version: "5.1.1".to_string(), build_type: BuildType::Beta });
        assert_eq!(channel_label(BuildType::Beta), t("ipc.channel.beta"));
    }

    #[test]
    fn window_and_network_events_read_as_the_web_did() {
        assert!(network_status_changed(&Value::Null));
        assert!(!network_status_changed(&json!({ "isOnline": false })));
        assert!(renderer_power_save(&Value::Null));
        assert!(!renderer_power_save(&json!(false)));
        assert!(window_covered(&json!(true)));
        assert!(!window_covered(&json!(1)));
        assert!(window_maximized_changed(&json!({ "maximized": 1 })));
        assert!(!window_maximized_changed(&json!({})));
        assert_eq!(games_detected(&json!({ "gameIds": ["wuwa", 5] })), ["wuwa", "5"]);
        assert!(games_detected(&json!({ "gameIds": "wuwa" })).is_empty());
        assert_eq!(installation_complete(&json!({ "gameId": "zzz" })), ("zzz".to_string(), None));
    }

    #[test]
    fn media_slices_and_server_wallpapers_take_their_defaults() {
        assert_eq!(norm_slice(&Value::Null), MediaSlice::default());
        let slice = MediaSlice { kind: MediaType::Custom, path: Some("C:/w.mp4".to_string()) };
        assert_eq!(slice.choice(), MediaChoice::Custom("C:/w.mp4".to_string()));
        assert_eq!(MediaSlice { path: None, ..slice }.choice(), MediaChoice::Custom(String::new()));
        assert_eq!(MediaSlice::default().choice(), MediaChoice::Default);
        let still = |path: &str| RemoteMedia { wallpaper: None, still: Some(path.to_string()) };
        let listed = HashMap::from([("dna".into(), still("C:/s.webp")), ("x".into(), RemoteMedia::default())]);
        let media = remote_media(&listed);
        assert_eq!(media.len(), 1);
        assert_eq!(media[&GameId::Dna], still("C:/s.webp"));
        assert!(remote_media(&HashMap::new()).is_empty());
        assert_eq!(ready_regions(&["hi3-jp", "nope"]), [GameId::Hi3Jp]);
        assert!(ready_regions(&[]).is_empty());
        let read = HashMap::from([("hi3".into(), still("C:/h.webp")), ("hi3-jp".into(), still("C:/old.webp"))]);
        let shared = remote_media(&read);
        assert_eq!(shared[&GameId::Hi3Jp], shared[&GameId::Hi3]);
        assert_eq!(shared.len(), 6);
        assert_eq!(default_graphics_api(GameId::Wuwa), game(GameId::Wuwa).graphics_api_default);
    }

    #[test]
    fn the_normalisers_coerce_untrusted_values() {
        assert_eq!(string(&json!(5)), "");
        assert!(rec(&json!([])).is_none() && rec(&json!({})).is_some());
        assert_eq!(id_of(&json!({ "gameId": "wuwa" })), "wuwa");
        assert_eq!(id_of(&json!({ "gameId": 7 })), "7");
        assert_eq!(id_of(&Value::Null), "");
        assert_eq!(id_of(&json!({ "gameId": null })), "");
    }

    #[test]
    fn word_lists_name_every_choice_and_vocabularies_read_unknowns_as_their_default() {
        let qualities: Vec<ResourceQuality> = RESOURCE_QUALITY_OPTIONS.iter().map(|choice| choice.value).collect();
        assert_eq!(qualities, ResourceQuality::ALL.to_vec());
        assert_eq!(RESOURCE_QUALITY_OPTIONS[2].label(), t("ipc.quality.uhd"));
        let offered = |id| quality_options(id).map(|choice| choice.value).collect::<Vec<_>>();
        assert_eq!((offered(GameId::Wuwa), default_quality(GameId::Wuwa)), (qualities, ResourceQuality::Hd));
        let editions = vec![ResourceQuality::Hd, ResourceQuality::Uhd];
        assert_eq!((offered(GameId::Nte), default_quality(GameId::Nte)), (editions, ResourceQuality::Uhd));
        assert!(offered(GameId::NteCn).is_empty());
        let voices: Vec<VoicePackLanguage> = VOICE_PACK_OPTIONS.iter().map(|choice| choice.value).collect();
        assert_eq!(voices, VoicePackLanguage::ALL);
        assert_eq!(VOICE_PACK_OPTIONS[0].label(), t("ipc.voicePack.en"));
        assert_eq!(DEFAULT_VOICE_PACK, VoicePackLanguage::default());
        assert_eq!("weekly".parse::<UpdateSchedule>(), Ok(UpdateSchedule::Weekly));
        assert_eq!(UpdateSchedule::Off.as_str(), "off");
    }
}
