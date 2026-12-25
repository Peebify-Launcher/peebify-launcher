// ------------ Game Overlay ------------
// Runs the in-game overlay: its hotkeys, capture folder, audio tracks and clip recording settings.

pub(crate) mod capture;
pub(crate) mod hud;
pub(crate) mod recorder;
pub(crate) mod recorder_session;
pub(crate) mod windows;

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use peebify_helpers::overlay::section::{SectionView, Signal};
use peebify_helpers::overlay::shared::{
    HELPER_PROTOCOL, HOTKEY_COUNT, HOTKEY_RECORD, HOTKEY_REPLAY, HOTKEY_SHOT, HOTKEY_TOGGLE, SIGNAL_TO_HELPER,
    SIGNAL_TO_LAUNCHER, STATUS_RUNNING,
};
use serde_json::{json, Value};
use tokio::process::Child;

use crate::backend::overlay::capture::CaptureEvent;
use crate::backend::overlay::windows::{
    activate_drawer, client_rect, create_windows, destroy_windows, drawer_blocked_by_fullscreen, drawer_is_open,
    drawer_window_exists, ensure_hud, find_game_window, focus_game, foreground_is_game_or_overlay, game_hwnd,
    hide_drawer_window, set_drawer_open, show_drawer_window, start_tracking, stop_tracking, tracking_ended,
    tracking_may_have_ended, we_hold_foreground, DRAWER_LABEL,
};
use crate::backend::system::fs_util::dialog::Pick;
use crate::backend::system::host::{self, App};
use crate::backend::system::{config, fs_util, process};

const HELPER_EXIT_WAIT: Duration = Duration::from_secs(5);
const FEEDBACK_HOLD_MS: i64 = 5_000;

pub const AUDIO_TRACKS: &[(&str, &str, bool)] = &[
    ("desktop", "Desktop", false),
    ("mic", "Microphone", false),
    ("game", "Game only", true),
    ("discord", "Discord only", true),
];

pub const HOTKEYS: &[(&str, &str, &str)] = &[
    ("overlayHotkey", "Open the overlay", "Alt+P"),
    ("overlayShotHotkey", "Screenshot", "Alt+S"),
    ("overlayRecHotkey", "Start or stop recording", "Alt+C"),
    ("overlayReplayHotkey", "Save the last 30 seconds", "Alt+L"),
];

// Returns the saved shortcut for an overlay hotkey, or its default when none is saved.
fn hotkey_text(read: impl Fn(&str) -> Value, key: &str, default: &str) -> String {
    let stored = read(&format!("behavior.{key}"));
    let text = stored.as_str().filter(|s| !s.is_empty());
    text.unwrap_or(default).to_string()
}

const BARE_KEY_WARNING: &str = "A key on its own does not reach the overlay while a game that runs as administrator is in front, and every supported game does. Combine it with Alt, Ctrl or Shift to be safe.";

const DEFAULT_AUDIO_TRACKS: &str = "desktop";

// Tells whether this Windows build can capture one app's audio on its own track.
pub fn supports_per_app_audio() -> bool {
    let build: u32 = winreg::RegKey::predef(winreg::enums::HKEY_LOCAL_MACHINE)
        .open_subkey(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion")
        .ok()
        .and_then(|key| key.get_value::<String, _>("CurrentBuildNumber").ok())
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    build >= 20348
}

// Returns the default capture folder, a Peebify folder inside the user's Videos.
pub fn default_capture_dir() -> PathBuf {
    crate::backend::system::host::videos_dir()
        .or_else(|| crate::backend::system::host::profile_dir().map(|home| home.join("Videos")))
        .unwrap_or_default()
        .join("Peebify")
}

// Returns the folder screenshots and clips are saved to.
pub fn capture_dir(app: &App) -> PathBuf {
    capture_dir_in(&app.backend().config)
}

// Returns the chosen capture folder from the config, or the default one when none is set.
fn capture_dir_in(config: &crate::backend::system::config::LauncherConfig) -> PathBuf {
    let configured = config.get("behavior.overlayCaptureFolder");
    match configured.as_str().filter(|s| !s.is_empty()) {
        Some(path) => PathBuf::from(path),
        None => default_capture_dir(),
    }
}

// Reads a comma separated setting as a list, using the fallback when it is not set.
fn csv_setting(app: &App, key: &str, fallback: &str) -> Vec<String> {
    let raw = app.backend().config.get(key);
    let text = raw.as_str().unwrap_or(fallback);
    text.split(',').map(str::trim).filter(|s| !s.is_empty()).map(str::to_string).collect()
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct OverlayHotkey {
    pub id: String,
    pub label: String,
    pub accelerator: String,
    pub default: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct OverlayAudioTrack {
    pub id: String,
    pub label: String,
    pub available: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct OverlayConfig {
    pub hotkeys: Vec<OverlayHotkey>,
    pub audio_tracks: Vec<OverlayAudioTrack>,
    pub selected_audio_tracks: Vec<String>,
    pub per_app_audio: bool,
    pub capture_folder: String,
    pub capture_folder_is_default: bool,
    pub launch_action: String,
    pub replay_game: Option<String>,
    pub instant_replay: bool,
}

// Returns the overlay's hotkeys, audio tracks, capture folder and instant replay state for the page.
pub(crate) fn overlay_config(app: &App) -> OverlayConfig {
    let config = &app.backend().config;
    let hotkeys = HOTKEYS
        .iter()
        .map(|(key, label, default)| OverlayHotkey {
            id: key.to_string(),
            label: label.to_string(),
            accelerator: hotkey_text(|k| config.get(k), key, default),
            default: default.to_string(),
        })
        .collect();
    let per_app_audio = supports_per_app_audio();
    let audio_tracks = AUDIO_TRACKS
        .iter()
        .map(|(id, label, needs_win11)| OverlayAudioTrack {
            id: id.to_string(),
            label: label.to_string(),
            available: !needs_win11 || per_app_audio,
        })
        .collect();
    let folder = capture_dir(app);
    let replay_game = app.backend().overlay.owner();
    let instant_replay = replay_game
        .as_ref()
        .is_some_and(|game_id| config.get(&format!("games.{game_id}.instantReplay")) == Value::Bool(true));
    OverlayConfig {
        hotkeys,
        audio_tracks,
        selected_audio_tracks: csv_setting(app, "behavior.overlayAudioTracks", DEFAULT_AUDIO_TRACKS),
        per_app_audio,
        capture_folder: folder.to_string_lossy().to_string(),
        capture_folder_is_default: folder == default_capture_dir(),
        launch_action: config.get("behavior.launchAction").as_str().unwrap_or_default().to_string(),
        replay_game,
        instant_replay,
    }
}

// Saves a new overlay shortcut, or its default when given none, and hands back any warning about it.
pub(crate) fn set_overlay_hotkey(app: &App, id: &str, accelerator: &str) -> Result<Option<&'static str>, String> {
    if id.is_empty() {
        return Err("No hotkey was specified.".into());
    }
    let Some((key, _, default)) = HOTKEYS.iter().find(|(k, _, _)| *k == id) else {
        return Err("That isn't an overlay hotkey.".into());
    };

    let accelerator = if accelerator.is_empty() { default } else { accelerator }.trim().to_string();
    let Some(parsed) = parse_accelerator(&accelerator) else {
        return Err("That shortcut won't work. Use a function key, or a modifier plus another key.".into());
    };
    let warning = (!accelerator.contains('+')).then_some(BARE_KEY_WARNING);

    let clash = HOTKEYS.iter().find_map(|(other, label, other_default)| {
        if other == key {
            return None;
        }
        let config = &app.backend().config;
        let current = hotkey_text(|k| config.get(k), other, other_default);
        (parse_accelerator(&current) == Some(parsed)).then_some(label)
    });
    if let Some(label) = clash {
        return Err(format!("\"{label}\" already uses that shortcut."));
    }
    let loader =
        crate::backend::mods::xxmi::loader_key_using(&app.backend().config, |text| same_key(text, &accelerator));
    if let Some((label, game)) = loader {
        return Err(format!("The mod loader's \"{label}\" for {game} already uses that shortcut."));
    }

    app.backend().config.set(&format!("behavior.{key}"), Value::String(accelerator.clone()));
    log::info!("overlay: {key} bound to {accelerator}");
    app.backend().overlay.publish_hotkeys();
    config::announce_setting(app, Some(key), Some(config::SettingValue::Text(accelerator)));
    Ok(warning)
}

// Lets the player pick the capture folder, or resets it to the default, handing back the folder now in use.
pub(crate) async fn set_overlay_capture_folder(app: &App, pick: bool) -> Result<Option<String>, String> {
    let state = app.backend();

    if !pick {
        let default_dir = default_capture_dir();
        state.config.set("behavior.overlayCaptureFolder", Value::String(String::new()));
        config::announce_setting(app, Some("overlayCaptureFolder"), None);
        return Ok(Some(default_dir.to_string_lossy().to_string()));
    }

    let owner = if drawer_is_open() { DRAWER_LABEL } else { "main" };
    let picked = crate::backend::system::fs_util::dialog::pick_folder(Pick {
        title: "Choose where captures are saved".into(),
        owner,
        ..Pick::default()
    })
    .await?;
    let Some(path) = picked else {
        return Ok(None);
    };

    state.config.set("behavior.overlayCaptureFolder", Value::String(path.clone()));
    log::info!("overlay: captures will be saved to {path}");
    config::announce_setting(app, Some("overlayCaptureFolder"), None);
    Ok(Some(path))
}

// Closes the overlay drawer and brings the launcher window to the front.
pub(crate) fn open_launcher(app: &App) {
    let state = app.backend();
    state.overlay.close_drawer(false);
    state.window.show_window();
}

// Opens the capture folder in Explorer, creating it first if needed.
pub(crate) fn open_capture_folder(app: &App) -> Result<(), String> {
    let dir = capture_dir(app);
    if let Err(e) = std::fs::create_dir_all(&dir) {
        return Err(format!("Could not open that folder: {e}"));
    }
    crate::backend::system::fs_util::dialog::open_folder(&dir)
}

#[derive(Debug, Default, PartialEq)]
struct HotkeyReport {
    registered: Vec<String>,
    unregistered: Vec<String>,
    invalid: Vec<String>,
}

impl HotkeyReport {
    // Formats which hotkeys were registered, not registered or invalid for the log.
    fn describe(&self) -> String {
        let list = |keys: &[String]| {
            if keys.is_empty() {
                "none".to_string()
            } else {
                keys.join(", ")
            }
        };
        let mut text =
            format!("hotkeys registered: {}; not registered: {}", list(&self.registered), list(&self.unregistered));
        if !self.invalid.is_empty() {
            text.push_str(&format!("; invalid: {}", list(&self.invalid)));
        }
        text
    }
}

// Sorts the overlay hotkeys into registered, not registered and invalid, leaving out the replay key while unused.
fn hotkey_report(stored: impl Fn(&str) -> Value, bits: u32, replay: bool) -> HotkeyReport {
    let mut report = HotkeyReport::default();
    for (index, (key, _, default)) in HOTKEYS.iter().enumerate() {
        if index == HOTKEY_REPLAY && !replay {
            continue;
        }
        let text = hotkey_text(&stored, key, default);
        if parse_accelerator(&text).is_none() {
            report.invalid.push(text);
        } else if bits & (1 << index) != 0 {
            report.registered.push(text);
        } else {
            report.unregistered.push(text);
        }
    }
    report
}

// Waits a few seconds for the previous overlay helper to exit, then ends it.
async fn retire_helper(mut child: Child) {
    let deadline = Instant::now() + HELPER_EXIT_WAIT;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                log::info!("overlay: the previous helper has exited ({status})");
                return;
            }
            Ok(None) if Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            Ok(None) => {
                log::warn!(
                    "overlay: the previous helper did not exit within {}s, so it is being ended",
                    HELPER_EXIT_WAIT.as_secs()
                );
                let _ = child.start_kill();
                let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
                return;
            }
            Err(e) => {
                log::warn!("overlay: could not check on the previous helper ({e})");
                return;
            }
        }
    }
}

// Returns when a process started in Unix milliseconds, or nothing when it cannot be opened.
fn process_started_ms(pid: u32) -> Option<i64> {
    use peebify_helpers::common::process::process_created;
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
    const UNIX_EPOCH_MS: i64 = 11_644_473_600_000;

    if pid == 0 {
        return None;
    }
    let ticks = unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return None;
        }
        let ticks = process_created(handle);
        CloseHandle(handle);
        ticks
    };
    ticks.map(|ticks| (ticks / 10_000) as i64 - UNIX_EPOCH_MS)
}

// Tells whether two shortcut texts name the same key combination.
fn same_key(one: &str, other: &str) -> bool {
    parse_accelerator(one).is_some_and(|key| parse_accelerator(other) == Some(key))
}

// Returns the label of the overlay hotkey that already uses the shortcut, if any.
pub(super) fn hotkey_using(
    config: &crate::backend::system::config::LauncherConfig,
    accelerator: &str,
) -> Option<&'static str> {
    HOTKEYS
        .iter()
        .find(|(key, _, default)| same_key(&hotkey_text(|k| config.get(k), key, default), accelerator))
        .map(|(_, label, _)| *label)
}

// Parses a shortcut into modifier flags and a key code, allowing bare keys only for function keys.
fn parse_accelerator(text: &str) -> Option<(u32, u32)> {
    const MOD_ALT: u32 = 0x0001;
    const MOD_CONTROL: u32 = 0x0002;
    const MOD_SHIFT: u32 = 0x0004;
    const MOD_WIN: u32 = 0x0008;

    let mut modifiers = 0u32;
    let mut key: Option<u32> = None;

    for part in text.split('+').map(str::trim).filter(|p| !p.is_empty()) {
        match part.to_ascii_lowercase().as_str() {
            "ctrl" => modifiers |= MOD_CONTROL,
            "alt" => modifiers |= MOD_ALT,
            "shift" => modifiers |= MOD_SHIFT,
            "win" => modifiers |= MOD_WIN,
            other => {
                if key.is_some() {
                    return None;
                }
                key = virtual_key(other);
            }
        }
    }

    let vk = key?;
    let bare_ok = (0x70..=0x87).contains(&vk);
    (modifiers != 0 || bare_ok).then_some((modifiers, vk))
}

// Returns the Windows key code of a lower case key name, or nothing for keys it does not know.
fn virtual_key(lowercase: &str) -> Option<u32> {
    if let Some(number) = lowercase.strip_prefix('f') {
        if let Ok(n) = number.parse::<u32>() {
            if (1..=24).contains(&n) {
                return Some(0x6F + n);
            }
        }
    }
    let mut chars = lowercase.chars();
    let (first, rest) = (chars.next()?, chars.next());
    if rest.is_some() {
        return match lowercase {
            "space" => Some(0x20),
            "tab" => Some(0x09),
            "insert" => Some(0x2D),
            "delete" => Some(0x2E),
            "home" => Some(0x24),
            "end" => Some(0x23),
            "pageup" => Some(0x21),
            "pagedown" => Some(0x22),
            "arrowleft" => Some(0x25),
            "arrowup" => Some(0x26),
            "arrowright" => Some(0x27),
            "arrowdown" => Some(0x28),
            "enter" => Some(0x0D),
            "backspace" => Some(0x08),
            _ => None,
        };
    }
    match first {
        'a'..='z' => Some(first.to_ascii_uppercase() as u32),
        '0'..='9' => Some(first as u32),
        _ => None,
    }
}

// ------------ Discord Audio Clients ------------
// Finds which Discord apps are running (stable, PTB, Canary, Development) so the recorder can capture Discord's
// voice audio.

pub const AUDIO_CLIENTS: &[(&str, &str)] = &[
    ("discord.exe", "Discord"),
    ("discordptb.exe", "Discord PTB"),
    ("discordcanary.exe", "Discord Canary"),
    ("discorddevelopment.exe", "Discord Development"),
];

// Lists each running Discord app with its label and the pid of its top process.
pub fn running_audio_clients() -> Vec<(String, String, u32)> {
    let processes = crate::backend::system::process::snapshot_with_parents();
    let mut out: Vec<(String, String, u32)> = Vec::new();

    for (executable, label) in AUDIO_CLIENTS {
        let mine: Vec<(u32, u32)> = processes
            .iter()
            .filter(|(name, _, _)| name == executable)
            .map(|(_, pid, parent)| (*pid, *parent))
            .collect();
        if mine.is_empty() {
            continue;
        }
        let owned: Vec<u32> = mine.iter().map(|(pid, _)| *pid).collect();
        let root = mine.iter().find(|(_, parent)| !owned.contains(parent)).map(|(pid, _)| *pid).unwrap_or(mine[0].0);
        out.push(((*executable).to_string(), (*label).to_string(), root));
    }
    out
}

// ------------ Recording ------------
// The clip recorder: started on first use, toggled by the hotkey or the drawer with the resolution, codec, folder and
// audio track settings, and refused with the reason the readout shows.

impl OverlayManager {
    // Returns the clip recorder, starting it on first use.
    fn recorder(&self) -> &recorder::RecorderHandle {
        self.recorder.get_or_init(|| recorder::start(self.app.clone()))
    }

    // Tells whether a clip is being recorded right now.
    pub fn is_recording(&self) -> bool {
        self.recorder.get().is_some_and(|r| r.status.is_recording())
    }

    // Stops the recording and waits up to the timeout, giving true when no recorder ever started.
    pub fn stop_recording_and_wait(&self, timeout: Duration) -> bool {
        self.recorder.get().is_none_or(|recorder| recorder.stop_and_wait(timeout))
    }

    // Returns the file the current recording is being written to, or nothing when idle.
    pub fn active_recording_path(&self) -> Option<PathBuf> {
        let recorder = self.recorder.get()?;
        (!recorder.status.is_idle()).then(|| recorder.status.active_path()).flatten()
    }

    // Builds the recorder settings from the saved resolution, codec, frame rate, quality and folder.
    fn rec_settings(&self) -> recorder::RecSettings {
        let config = self.config();
        let number = |key: &str, fallback: u32| {
            config.get(&format!("behavior.{key}")).as_str().and_then(|s| s.parse::<u32>().ok()).unwrap_or(fallback)
        };
        let (audio, warnings) = self.audio_sources();
        recorder::RecSettings {
            height: match config.get("behavior.overlayRecRes").as_str() {
                Some("720") => 720,
                Some("1080") => 1080,
                Some("1440") => 1440,
                _ => 0,
            },
            codec: config.get("behavior.overlayRecCodec").as_str().unwrap_or("h264").to_string(),
            fps: number("overlayRecFps", 60).clamp(24, 240),
            quality: config.get("behavior.overlayRecQuality").as_str().unwrap_or("balanced").to_string(),
            directory: capture_dir(&self.app),
            audio,
            warnings,
        }
    }

    // Returns the audio sources to record from the chosen tracks, with warnings for ones left out.
    fn audio_sources(&self) -> (Vec<recorder::AudioSource>, Vec<String>) {
        use recorder::AudioSource;
        use recorder_session::SourceKind;

        let chosen = csv_setting(&self.app, "behavior.overlayAudioTracks", DEFAULT_AUDIO_TRACKS);
        let mut sources = Vec::new();
        let mut warnings = Vec::new();
        let source = |kind: SourceKind, name: &str| AudioSource { kind, name: name.to_string() };
        let desktop = chosen.iter().any(|t| t == "desktop");

        if desktop {
            sources.push(source(SourceKind::Desktop, "desktop"));
        }
        if chosen.iter().any(|t| t == "mic") {
            sources.push(source(SourceKind::Microphone, "microphone"));
        }

        if desktop {
            if chosen.iter().any(|t| t == "game" || t == "discord") {
                log::info!(
                    "recorder: desktop audio already carries the game and Discord, so those tracks are not captured separately"
                );
            }
            return (sources, warnings);
        }

        if !supports_per_app_audio() {
            if chosen.iter().any(|t| t == "game" || t == "discord") {
                log::warn!(
                    "recorder: this build of Windows cannot capture one app's audio, so the game and Discord tracks are skipped"
                );
                warnings.push(
                    "No game or Discord audio in this clip: this version of Windows cannot capture one app's audio."
                        .to_string(),
                );
            }
            return (sources, warnings);
        }

        if chosen.iter().any(|t| t == "game") {
            match self.game_pid() {
                0 => {
                    log::warn!("recorder: no game process to capture audio from");
                    warnings.push("No game audio in this clip: the game process was not found.".to_string());
                }
                pid => sources.push(source(SourceKind::Process(pid), "game")),
            }
        }

        if chosen.iter().any(|t| t == "discord") {
            let wanted = csv_setting(&self.app, "behavior.overlayAudioDiscord", "");
            let running = running_audio_clients();
            if running.is_empty() {
                log::warn!("recorder: no Discord client is running, so its audio is not captured");
                warnings.push("No Discord audio in this clip: Discord is not running.".to_string());
            }
            let chosen_client = |id: &String| wanted.is_empty() || wanted.contains(id);
            let take_all = !running.is_empty() && !running.iter().any(|(id, _, _)| chosen_client(id));
            if take_all {
                log::warn!(
                    "recorder: none of the chosen Discord clients ({}) is running, so every running Discord client is captured instead",
                    wanted.join(", ")
                );
            }
            for (id, label, pid) in running {
                if take_all || chosen_client(&id) {
                    log::info!("recorder: capturing audio from {label} (pid {pid})");
                    sources.push(source(SourceKind::Process(pid), &label));
                }
            }
        }

        (sources, warnings)
    }

    // Starts or stops a clip, refusing with a reason when recording cannot start.
    pub fn toggle_recording(&self) -> Result<(), String> {
        let idle = self.recorder.get().is_none_or(|r| r.status.toggle_starts());
        if idle && !recorder::recording_supported() {
            return self.refuse_recording(
                "Recording needs Windows Media Foundation. Install the Media Feature Pack from Optional features.",
            );
        }
        let hwnd = match game_hwnd() {
            Some(hwnd) => hwnd as i64,
            None if idle => return self.refuse_recording("No game is running."),
            None => 0,
        };
        let game_id = self.capture_game_id();
        let settings = self.rec_settings();
        self.recorder().toggle(hwnd, &game_id, settings);
        Ok(())
    }

    // Tells whether instant replay is turned on for the session's game and clips may be recorded at all.
    fn replay_wanted(&self) -> bool {
        let Some(game_id) = self.owner() else {
            return false;
        };
        let on = self.config().get(&format!("games.{game_id}.instantReplay")) == Value::Bool(true);
        on && recorder::recording_supported()
    }

    // Arms the replay buffer for the attached game window when instant replay is on, and stops it otherwise.
    fn follow_replay(&self) {
        let window = game_hwnd().filter(|_| self.attached_game.lock().is_some());
        match window {
            Some(hwnd) if self.replay_wanted() => {
                let game_id = self.capture_game_id();
                let settings = self.rec_settings();
                self.recorder().arm_replay(hwnd as i64, &game_id, settings);
            }
            _ => {
                if let Some(recorder) = self.recorder.get() {
                    recorder.disarm_replay();
                }
            }
        }
    }

    // Saves the last half minute when instant replay runs, telling the readout why not otherwise.
    pub(crate) fn save_replay(&self) {
        let replaying = self.recorder.get().is_some_and(|r| r.status.is_replaying());
        if replaying {
            self.recorder().save_replay();
            return;
        }
        let error = match self.replay_wanted() {
            true => "Instant replay is still starting. Try again in a moment.",
            false => "Instant replay is off for this game. Turn it on in the overlay.",
        };
        capture::tell(&self.app, CaptureEvent::ReplayFailed(error.to_string()));
    }

    // Tells the overlay why recording was refused and returns that reason as an error.
    fn refuse_recording(&self, error: &str) -> Result<(), String> {
        capture::tell(&self.app, CaptureEvent::RecordFailed(error.to_string()));
        Err(error.to_string())
    }

    // Returns when the current recording started in milliseconds, or zero when not recording.
    pub(in crate::backend) fn recording_since_ms(&self) -> u64 {
        self.recorder.get().filter(|r| r.status.is_recording()).map(|r| r.status.started_ms()).unwrap_or(0)
    }
}

// ------------ Overlay Manager ------------
// Owns the helper process for the current game: spawning it, watching its status, restarting it if it dies,
// and handling hotkey presses and the drawer.

const HELPER_NAME: &str = "peebify-overlay-helper.exe";
pub(super) const STATUS_INTERVAL: Duration = Duration::from_millis(1500);
pub(super) const STALE_AFTER: Duration = Duration::from_secs(3);
pub(super) const STALE_TICKS: u32 = (STALE_AFTER.as_millis() / STATUS_INTERVAL.as_millis()) as u32;
const TRACKING_CHECK: Duration = Duration::from_secs(2);
const INFINITE: u32 = u32::MAX;
const HOTKEYS_REGISTERED_EVENT: &str = "overlay-hotkeys-registered";
const WINDOW_WAIT_TICKS: u32 = 120;

// Wakes the hotkey watcher thread so it notices a session change.
fn wake_hotkey_watcher() {
    if let Ok(signal) = Signal::open_or_create(SIGNAL_TO_LAUNCHER) {
        signal.raise();
    }
}

enum HelperCheck {
    NotReady,
    Mismatch { theirs: u32 },
    Live,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HelperState {
    Idle,
    Starting,
    Running,
    Mismatched,
    Failed,
}

impl HelperState {
    // Returns the helper state's name as the overlay status reports it.
    fn label(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Starting => "starting",
            Self::Running => "running",
            Self::Mismatched => "mismatched",
            Self::Failed => "failed",
        }
    }
}

struct Link {
    section: SectionView,
    to_helper: Option<Signal>,
}

pub(crate) struct OverlayManager {
    pub(super) app: App,
    link: Mutex<Option<Link>>,
    state: Mutex<HelperState>,
    attached_game: Mutex<Option<String>>,
    owner_game: Mutex<Option<String>>,
    generation: AtomicU64,
    helper: tokio::sync::Mutex<Option<Child>>,
    respawned: AtomicU64,
    window_error: Mutex<Option<String>>,
    suspend_token: AtomicU64,
    pub(super) recorder: std::sync::OnceLock<recorder::RecorderHandle>,
}

impl OverlayManager {
    // Creates an idle overlay manager with no helper or session yet.
    pub fn new(app: App) -> Arc<Self> {
        Arc::new(Self {
            app,
            link: Mutex::new(None),
            state: Mutex::new(HelperState::Idle),
            attached_game: Mutex::new(None),
            owner_game: Mutex::new(None),
            generation: AtomicU64::new(0),
            helper: tokio::sync::Mutex::new(None),
            respawned: AtomicU64::new(0),
            window_error: Mutex::new(None),
            suspend_token: AtomicU64::new(0),
            recorder: std::sync::OnceLock::new(),
        })
    }

    // Returns the game's pid from the shared section, or zero when no session is live.
    pub(super) fn game_pid(&self) -> u32 {
        self.link.lock().as_ref().map(|link| link.section.shared().game_pid.load(Ordering::Relaxed)).unwrap_or(0)
    }

    // Returns the launcher's current config.
    pub(super) fn config(&self) -> Arc<config::LauncherConfig> {
        self.app.backend().config.clone()
    }

    // Tells whether the overlay is turned on in the settings.
    fn enabled(&self) -> bool {
        self.config().get("behavior.overlayEnabled") == Value::Bool(true)
    }

    // Sets the helper state and announces it with the helper's error message.
    fn set_state(&self, state: HelperState) {
        *self.state.lock() = state;
        let _ = self.app.emit("overlay-status", json!({ "state": state.label(), "error": self.error_message() }));
    }

    // Returns the helper's error message from the shared section, empty when none.
    fn error_message(&self) -> String {
        self.link.lock().as_ref().map(|l| l.section.shared().error_message()).unwrap_or_default()
    }

    // Records that the overlay window could not be made and announces it in the overlay status.
    pub(super) fn window_failed(&self, error: String) {
        log::error!("overlay: {error}");
        *self.window_error.lock() = Some(error.clone());
        self.set_game_in_front(false);
        let state = *self.state.lock();
        let _ =
            self.app.emit("overlay-status", json!({ "state": state.label(), "error": error, "windowError": error }));
    }

    // Writes the hotkey settings into the shared section and tells the helper to reload them.
    pub fn publish_hotkeys(&self) {
        let link = self.link.lock();
        let Some(link) = link.as_ref() else {
            return;
        };
        let shared = link.section.shared();
        let config = self.config();

        let replay = self.replay_wanted();
        for (index, (key, label, default)) in HOTKEYS.iter().enumerate() {
            let text = hotkey_text(|k| config.get(k), key, default);
            if index == HOTKEY_REPLAY && !replay {
                shared.hotkey_vk[index].store(0, Ordering::Relaxed);
                continue;
            }
            match parse_accelerator(&text) {
                Some((modifiers, vk)) => {
                    shared.hotkey_mods[index].store(modifiers, Ordering::Relaxed);
                    shared.hotkey_vk[index].store(vk, Ordering::Relaxed);
                    log::debug!("overlay: hotkey {index} is {text} (vk {vk}, mods {modifiers})");
                    if modifiers == 0 {
                        log::warn!("overlay: {label} is bound to the bare key {text}, which Windows will not deliver while an elevated game is in front");
                    }
                }
                None => {
                    log::warn!("overlay: \"{text}\" is not a usable shortcut for {label}");
                    shared.hotkey_vk[index].store(0, Ordering::Relaxed);
                }
            }
        }
        shared.hotkey_generation.fetch_add(1, Ordering::Release);
        if let Some(signal) = link.to_helper.as_ref() {
            signal.raise();
        }
    }

    // Pauses or resumes the helper's hotkeys, resuming on its own after 12 seconds if never ended.
    pub fn suspend_hotkeys(self: &Arc<Self>, on: bool) {
        let token = self.suspend_token.fetch_add(1, Ordering::SeqCst) + 1;
        {
            let link = self.link.lock();
            let Some(link) = link.as_ref() else {
                return;
            };
            link.section.shared().hotkey_suspend.store(u32::from(on), Ordering::Release);
            if let Some(signal) = link.to_helper.as_ref() {
                signal.raise();
            }
        }
        if !on {
            return;
        }
        let manager = self.clone();
        host::spawn(async move {
            tokio::time::sleep(Duration::from_secs(12)).await;
            if manager.suspend_token.load(Ordering::SeqCst) != token {
                return;
            }
            log::info!("overlay: the hotkey editor never finished, putting the shortcuts back");
            manager.suspend_hotkeys(false);
        });
    }

    // Tells the helper whether the game is in front, so it takes or hands back the shortcuts.
    pub fn set_game_in_front(&self, in_front: bool) {
        let link = self.link.lock();
        let Some(link) = link.as_ref() else {
            return;
        };
        let wanted = u32::from(in_front);
        if link.section.shared().game_in_front.swap(wanted, Ordering::AcqRel) == wanted {
            return;
        }
        log::info!(
            "overlay: {}",
            if in_front {
                "the game is in front again, taking the shortcuts back"
            } else {
                "another app is in front, handing the shortcuts back to it"
            }
        );
        if let Some(signal) = link.to_helper.as_ref() {
            signal.raise();
        }
    }

    // Tells whether the game or the overlay is the foreground window.
    fn hotkey_target_in_front(&self) -> bool {
        foreground_is_game_or_overlay(self.game_pid())
    }

    // Starts an overlay session for the game, replacing any live one, when the overlay is on.
    pub fn on_game_started(self: &Arc<Self>, game_id: &str, pid: Option<u32>) {
        if !self.enabled() {
            return;
        }
        let previous = self.owner_game.lock().replace(game_id.to_string());
        if let Some(previous) = previous.filter(|p| p != game_id) {
            log::info!("overlay: moving from {previous} to {game_id}");
        }
        let live = self.link.lock().is_some();
        if live {
            stop_tracking();
            self.end_session();
        }
        let generation = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        wake_hotkey_watcher();

        let manager = self.clone();
        let game = game_id.to_string();
        host::spawn(async move {
            manager.attach_windows(game, pid, generation).await;
        });

        let section = match SectionView::create() {
            Ok(section) => section,
            Err(code) => {
                log::error!("overlay: could not create the shared section (error {code})");
                self.set_state(HelperState::Failed);
                return;
            }
        };
        section.shared().game_pid.store(pid.unwrap_or(0), Ordering::Relaxed);
        section.shared().game_in_front.store(0, Ordering::Relaxed);

        *self.link.lock() = Some(Link { section, to_helper: Signal::open_or_create(SIGNAL_TO_HELPER).ok() });
        self.publish_hotkeys();
        self.set_state(HelperState::Starting);

        let manager = self.clone();
        let helper_game_id = game_id.to_string();
        host::spawn(async move {
            manager.spawn_helper(generation, &helper_game_id).await;
        });
    }

    // Starts the helper after retiring the old one and waits up to ten seconds for it to report in.
    async fn spawn_helper(self: &Arc<Self>, generation: u64, game_id: &str) {
        let Some(helper) = fs_util::resource(HELPER_NAME) else {
            log::error!("overlay: {HELPER_NAME} is missing from this install");
            self.set_state(HelperState::Failed);
            return;
        };
        let cwd = helper.parent().map(std::path::Path::to_path_buf).unwrap_or_default();
        let mut args = vec![std::process::id().to_string()];
        let logs = host::user_data_dir().map(|dir| dir.join(host::LOGS_NAME));
        args.extend(logs.map(|dir| dir.to_string_lossy().into_owned()));

        {
            let mut slot = self.helper.lock().await;
            if let Some(previous) = slot.take() {
                retire_helper(previous).await;
            }
            if self.generation.load(Ordering::SeqCst) != generation {
                return;
            }
            match self.link.lock().as_ref() {
                Some(link) => link.section.shared().reset_session(),
                None => return,
            }
            match process::spawn_tool(&helper, &args, &cwd).await {
                Ok(child) => *slot = Some(child),
                Err(e) => {
                    log::warn!("overlay: the helper was not started ({e})");
                    self.set_state(HelperState::Failed);
                    return;
                }
            }
        }

        for _ in 0..40 {
            if self.generation.load(Ordering::SeqCst) != generation {
                return;
            }
            match self.helper_check() {
                HelperCheck::Live => {
                    let bits = self
                        .link
                        .lock()
                        .as_ref()
                        .map(|l| l.section.shared().hotkey_registered.load(Ordering::Acquire))
                        .unwrap_or(0);
                    let config = self.config();
                    let report = hotkey_report(|key| config.get(key), bits, self.replay_wanted());
                    log::info!(
                        "overlay: helper is running for {game_id} (protocol {HELPER_PROTOCOL:#x}; {})",
                        report.describe()
                    );
                    self.set_state(HelperState::Running);
                    self.clone().start_status_loop(generation);
                    return;
                }
                HelperCheck::Mismatch { theirs } => {
                    log::error!(
                        "overlay: the attached helper reports protocol {theirs:#x} but this launcher speaks {HELPER_PROTOCOL:#x}. It is a different build, so its readings are not being used. Helper: {}",
                        helper.display()
                    );
                    self.set_state(HelperState::Mismatched);
                    return;
                }
                HelperCheck::NotReady => {}
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }

        let status = self.link.lock().as_ref().map(|l| l.section.shared().status.load(Ordering::Acquire));
        let error = self.error_message();
        log::warn!(
            "overlay: the helper did not report in within 10s (status {}, error: {})",
            status.map_or_else(|| "unknown".to_string(), |s| s.to_string()),
            if error.is_empty() { "none" } else { error.as_str() }
        );
        self.set_state(HelperState::Failed);
        self.clone().start_status_loop(generation);
    }

    // Waits for the game's window, attaches the overlay windows and reattaches when it reopens one.
    async fn attach_windows(self: Arc<Self>, game_id: String, pid: Option<u32>, generation: u64) {
        if pid.filter(|p| *p != 0).is_none() {
            log::warn!("overlay: no pid for {game_id} — cannot attach");
            return;
        }
        let games = { self.app.backend().game.clone() };
        let mut watching = false;

        loop {
            let mut found = None;
            for _ in 0..WINDOW_WAIT_TICKS {
                if self.generation.load(Ordering::SeqCst) != generation {
                    return;
                }
                let Some(probe) = games.running_pid(&game_id).or(pid).filter(|p| *p != 0) else {
                    self.set_game_in_front(false);
                    return;
                };
                if let Some(hwnd) =
                    host::spawn_blocking(move || find_game_window(probe).map(|h| h as i64)).await.ok().flatten()
                {
                    found = Some((hwnd, probe));
                    break;
                }
                tokio::time::sleep(Duration::from_millis(500)).await;
            }

            let Some((raw, probe)) = found else {
                log::warn!("overlay: {game_id} never showed a window — the overlay will not attach");
                self.set_game_in_front(false);
                return;
            };

            if self.generation.load(Ordering::SeqCst) != generation {
                return;
            }
            *self.attached_game.lock() = Some(game_id.clone());
            let handle = raw as windows_sys::Win32::Foundation::HWND;
            let rect = client_rect(handle).unwrap_or_default();
            *self.window_error.lock() = None;
            if let Err(e) = create_windows(&self.app, rect) {
                self.window_failed(e);
                return;
            }
            if let Some(link) = self.link.lock().as_ref() {
                link.section.shared().game_pid.store(probe, Ordering::Relaxed);
            }
            start_tracking(self.app.clone(), handle, probe);
            log::info!("overlay: attached to {game_id} (pid {probe})");
            self.follow_replay();

            if !watching {
                watching = true;
                self.clone().start_hotkey_watcher(generation);
            }

            loop {
                tracking_may_have_ended(TRACKING_CHECK).await;
                if self.generation.load(Ordering::SeqCst) != generation {
                    return;
                }
                if tracking_ended() {
                    break;
                }
            }
            self.set_game_in_front(false);

            if !games.is_game_running_id(&game_id) {
                return;
            }
            log::info!(
                "overlay: {game_id} closed its window (pid {probe}), waiting for a new one or for the game to exit"
            );
        }
    }

    // Starts the thread that turns the helper's hotkey signals into actions for this session.
    fn start_hotkey_watcher(self: Arc<Self>, generation: u64) {
        std::thread::Builder::new()
            .name("overlay-ipc".into())
            .spawn(move || {
                let Ok(signal) = Signal::open_or_create(SIGNAL_TO_LAUNCHER) else {
                    log::warn!("overlay: could not open the hotkey signal");
                    return;
                };
                let mut seen = [0u32; HOTKEY_COUNT];
                {
                    let link = self.link.lock();
                    if let Some(link) = link.as_ref() {
                        let shared = link.section.shared();
                        for (index, slot) in seen.iter_mut().enumerate() {
                            *slot = shared.hotkey_epoch[index].load(Ordering::Acquire);
                        }
                    }
                }

                loop {
                    if self.generation.load(Ordering::SeqCst) != generation {
                        return;
                    }
                    signal.wait(INFINITE);
                    if self.generation.load(Ordering::SeqCst) != generation {
                        return;
                    }
                    let fired: Vec<usize> = {
                        let link = self.link.lock();
                        let Some(link) = link.as_ref() else { return };
                        let shared = link.section.shared();
                        (0..HOTKEY_COUNT)
                            .filter(|index| {
                                let now = shared.hotkey_epoch[*index].load(Ordering::Acquire);
                                let changed = now != seen[*index];
                                seen[*index] = now;
                                changed
                            })
                            .collect()
                    };
                    for index in fired {
                        self.on_hotkey(index);
                    }
                }
            })
            .map(|_| ())
            .unwrap_or_else(|e| log::error!("overlay: could not start the hotkey watcher: {e}"));
    }

    // Runs the action for a fired hotkey, ignoring it when the game is not in front.
    fn on_hotkey(&self, index: usize) {
        let name = HOTKEYS.get(index).map(|(_, label, _)| *label).unwrap_or("unknown");
        if !self.hotkey_target_in_front() {
            log::info!("overlay: hotkey {index} ({name}) ignored because the game is not in front");
            return;
        }
        log::info!("overlay: hotkey {index} fired ({name})");
        match index {
            HOTKEY_TOGGLE => self.toggle_drawer(),
            HOTKEY_SHOT => {
                ensure_hud(&self.app);
                let app = self.app.clone();
                host::spawn(async move {
                    let _ = capture::take_screenshot(&app, None).await;
                });
            }
            HOTKEY_RECORD => {
                ensure_hud(&self.app);
                let _ = self.toggle_recording();
            }
            HOTKEY_REPLAY => {
                ensure_hud(&self.app);
                self.save_replay();
            }
            _ => {}
        }
    }

    // Republishes the hotkeys or starts or ends the session when an overlay setting changes.
    pub fn on_setting_changed(self: &Arc<Self>, key: &str) {
        if HOTKEYS.iter().any(|(hotkey, _, _)| *hotkey == key) {
            self.publish_hotkeys();
            return;
        }
        if key == "overlayEnabled" {
            self.apply_enabled();
        } else if key == "overlayKeepClips" {
            capture::keep_clips(&self.app);
        } else if key.starts_with("overlayRec") || key.starts_with("overlayAudio") || key == "overlayCaptureFolder" {
            self.follow_replay();
        }
    }

    // Follows a game's own instant replay switch when it changes while that game owns the overlay.
    pub fn on_replay_changed(self: &Arc<Self>, game_id: &str) {
        if self.owner().as_deref() == Some(game_id) {
            self.publish_hotkeys();
            self.follow_replay();
        }
    }

    // Starts a session for the running game when the overlay is turned on, or ends it when off.
    fn apply_enabled(self: &Arc<Self>) {
        let live = self.link.lock().is_some();
        if !self.enabled() {
            if live || self.owner_game.lock().is_some() {
                log::info!("overlay: turned off while a game runs, so the session ends now");
                self.on_game_stopped();
            }
            return;
        }
        if live {
            return;
        }
        let games = self.app.backend().game.clone();
        let running = games.presence_target().map(|(game_id, _)| {
            let pid = games.running_pid(&game_id);
            (game_id, pid)
        });
        if let Some((game_id, pid)) = running {
            log::info!("overlay: turned on while {game_id} runs, so the session starts now");
            self.on_game_started(&game_id, pid);
        }
    }

    // Opens or closes the overlay drawer, never opening it over exclusive fullscreen.
    pub fn toggle_drawer(&self) {
        if !drawer_window_exists() {
            log::warn!("overlay: the drawer window does not exist, so there is nothing to open");
            if self.link.lock().is_some() {
                let _ = self.app.emit("overlay-starting", json!({}));
            }
            return;
        }
        if drawer_is_open() {
            log::info!("overlay: closing the drawer");
            self.close_drawer(true);
        } else if !drawer_blocked_by_fullscreen(&self.app) {
            log::info!("overlay: opening the drawer");
            set_drawer_open(true);
            show_drawer_window();
            activate_drawer();
            let _ = self.app.emit("overlay-opened", Value::Null);
        }
    }

    // Hides the drawer and gives focus back to the game when the overlay held it.
    pub fn close_drawer(&self, refocus_game: bool) {
        let held_foreground = refocus_game && we_hold_foreground();
        set_drawer_open(false);
        hide_drawer_window();
        if held_foreground {
            focus_game();
        }
        let _ = self.app.emit("overlay-closed", Value::Null);
    }

    // Checks whether the helper is running and speaks the same protocol as the launcher.
    fn helper_check(&self) -> HelperCheck {
        let link = self.link.lock();
        let Some(link) = link.as_ref() else {
            return HelperCheck::NotReady;
        };
        let shared = link.section.shared();
        if !shared.is_valid() || shared.status.load(Ordering::Acquire) != STATUS_RUNNING {
            return HelperCheck::NotReady;
        }
        let theirs = shared.helper_protocol.load(Ordering::Acquire);
        if theirs != HELPER_PROTOCOL {
            return HelperCheck::Mismatch { theirs };
        }
        HelperCheck::Live
    }

    // Watches the helper's heartbeat, marking it failed when it goes quiet and restarting it if it exited.
    fn start_status_loop(self: Arc<Self>, generation: u64) {
        host::spawn(async move {
            let mut last_sample = 0u32;
            let mut stale_ticks = 0u32;
            let mut last_registered: Option<u32> = None;
            loop {
                tokio::time::sleep(STATUS_INTERVAL).await;
                if self.generation.load(Ordering::SeqCst) != generation {
                    return;
                }

                let registered = {
                    let link = self.link.lock();
                    let Some(link) = link.as_ref() else { return };
                    let shared = link.section.shared();
                    if !shared.is_valid() {
                        return;
                    }

                    let sample = shared.sample_seq.load(Ordering::Acquire);
                    if sample == last_sample {
                        stale_ticks += 1;
                    } else {
                        stale_ticks = 0;
                        last_sample = sample;
                    }

                    shared.hotkey_registered.load(Ordering::Acquire)
                };

                if last_registered.replace(registered) != Some(registered) {
                    let _ = self.app.emit(HOTKEYS_REGISTERED_EVENT, ());
                }
                if stale_ticks >= STALE_TICKS && self.restart_exited_helper(generation) {
                    return;
                }
                if stale_ticks == STALE_TICKS {
                    log::warn!("overlay: the helper stopped responding");
                    self.set_state(HelperState::Failed);
                } else if stale_ticks == 0 && *self.state.lock() == HelperState::Failed {
                    log::info!("overlay: the helper is responding again");
                    self.set_state(HelperState::Running);
                }
            }
        });
    }

    // Starts the helper again once per session after it exited, telling whether it did.
    fn restart_exited_helper(self: &Arc<Self>, generation: u64) -> bool {
        let status = {
            let Ok(mut slot) = self.helper.try_lock() else {
                return false;
            };
            match slot.as_mut().map(Child::try_wait) {
                Some(Ok(Some(status))) => status,
                _ => return false,
            }
        };
        if self.respawned.swap(generation, Ordering::SeqCst) == generation {
            return false;
        }
        log::warn!("overlay: the helper exited ({status}), starting it again");
        self.set_state(HelperState::Starting);
        let manager = self.clone();
        let game_id = self.owner().unwrap_or_default();
        host::spawn(async move {
            manager.spawn_helper(generation, &game_id).await;
        });
        true
    }

    // Returns the game the overlay session belongs to, if any.
    pub fn owner(&self) -> Option<String> {
        self.owner_game.lock().clone()
    }

    // Returns the game captures are filed under, the session's or else the running or active one.
    pub fn capture_game_id(&self) -> String {
        let state = self.app.backend();
        self.owner()
            .or_else(|| state.game.running_game().map(|(id, _)| id))
            .unwrap_or_else(|| state.config.active_game_id())
    }

    // Ends the overlay session, stopping recording, closing the windows and retiring the helper.
    pub fn on_game_stopped(self: &Arc<Self>) {
        if let Some(recorder) = self.recorder.get() {
            recorder.disarm_replay();
            recorder.stop();
        }
        stop_tracking();
        destroy_windows();
        self.end_session();
        let generation = self.generation.load(Ordering::SeqCst);
        if let Some(game_id) = self.owner_game.lock().take() {
            log::info!("overlay: session ended for {game_id}");
        }
        self.set_state(HelperState::Idle);

        let manager = self.clone();
        host::spawn(async move {
            let mut slot = manager.helper.lock().await;
            if manager.generation.load(Ordering::SeqCst) != generation {
                return;
            }
            if let Some(child) = slot.take() {
                retire_helper(child).await;
            }
        });
    }

    // Ends the session's link to the helper and tells it to stop.
    fn end_session(&self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        wake_hotkey_watcher();
        *self.attached_game.lock() = None;
        *self.window_error.lock() = None;

        let link = self.link.lock().take();
        if let Some(link) = link {
            link.section.shared().stop.store(1, Ordering::Release);
            if let Some(signal) = link.to_helper.as_ref() {
                signal.raise();
            }
        }
    }

    // Returns the overlay status: helper state, hotkey problems, recording and when the game started.
    pub fn status(&self) -> OverlayStatus {
        let state = *self.state.lock();
        let config = self.config();
        let (error, bits, game_pid) = {
            let link = self.link.lock();
            link.as_ref()
                .map(|l| {
                    let shared = l.section.shared();
                    (
                        shared.error_message(),
                        shared.hotkey_registered.load(Ordering::Acquire),
                        shared.game_pid.load(Ordering::Relaxed),
                    )
                })
                .unwrap_or((String::new(), 0, 0))
        };

        let live = matches!(state, HelperState::Running | HelperState::Mismatched);
        let mut report = hotkey_report(|key| config.get(key), bits, self.replay_wanted());
        if !live {
            report.unregistered.clear();
        }

        OverlayStatus {
            state: state.label(),
            game_id: self.attached_game.lock().clone(),
            error,
            unregistered: report.unregistered,
            invalid: report.invalid,
            window_error: self.window_error.lock().clone(),
            recording: self.is_recording(),
            recording_since_ms: self.recording_since_ms(),
            session_started_ms: process_started_ms(game_pid),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct OverlayStatus {
    pub state: &'static str,
    pub game_id: Option<String>,
    pub error: String,
    pub unregistered: Vec<String>,
    pub invalid: Vec<String>,
    pub window_error: Option<String>,
    pub recording: bool,
    pub recording_since_ms: u64,
    pub session_started_ms: Option<i64>,
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use serde_json::{json, Value};
    use windows_sys::Win32::Foundation::HWND;

    use crate::backend::overlay::windows::{is_game_or_overlay, wait_ms, went_away, DEBOUNCE_MS, RECONCILE_MS};

    use super::*;

    // ------------ Overlay Tests ------------
    // Covers hotkey parsing, the clash report, the tracker's wait, who owns the shortcuts,
    // the readout after every drawer move, a window that could not open, when a silent helper counts as unresponsive.

    fn storable(text: &str) -> bool {
        parse_accelerator(text).is_some()
    }

    #[test]
    fn the_overlay_went_away_once_neither_the_drawer_nor_the_readout_is_up() {
        assert!(went_away(Some((true, false)), (false, false)));
        assert!(went_away(Some((false, true)), (false, false)));
        assert!(!went_away(Some((true, true)), (false, true)), "the readout is still up");
        assert!(!went_away(Some((false, false)), (false, false)) && !went_away(None, (false, false)));
        assert!(!went_away(Some((false, false)), (true, false)));
    }

    #[test]
    fn hotkey_report_splits_by_registration_bits() {
        let report = hotkey_report(|_| Value::Null, 0b011, false);
        assert_eq!(report.registered, vec!["Alt+P", "Alt+S"]);
        assert_eq!(report.unregistered, vec!["Alt+C"]);
        let replay = hotkey_report(|_| Value::Null, 0b1011, true);
        assert_eq!(replay.registered, vec!["Alt+P", "Alt+S", "Alt+L"]);
        assert!(report.invalid.is_empty());
        assert!(!report.describe().contains("invalid"));

        let custom = hotkey_report(
            |key| {
                if key == "behavior.overlayShotHotkey" {
                    json!("Alt+Nope")
                } else {
                    json!("")
                }
            },
            0,
            false,
        );
        assert_eq!(custom.invalid, vec!["Alt+Nope"]);
        assert!(custom.registered.is_empty());
        assert!(custom.describe().starts_with("hotkeys registered: none;"));
        assert!(custom.describe().ends_with("; invalid: Alt+Nope"));
    }

    #[test]
    fn an_overlay_shortcut_and_a_mod_loader_key_clash_when_they_are_the_same_keys() {
        use crate::backend::mods::xxmi::{accelerator_to_ini, ini_to_accelerator};
        assert!(same_key(&ini_to_accelerator("no_modifiers VK_F10"), "F10"));
        assert!(same_key(&ini_to_accelerator("alt VK_P"), "alt + p"));
        assert!(same_key(&ini_to_accelerator(&accelerator_to_ini("Ctrl+Shift+End").unwrap()), "Shift+Ctrl+End"));
        assert!(!same_key(&ini_to_accelerator("ctrl VK_P"), "Alt+P"));
        assert!(!same_key(&ini_to_accelerator("no_modifiers K"), "K"), "a bare letter is never an overlay shortcut");
        assert!(!same_key("Alt+Nope", "Alt+Nope"));
    }

    #[test]
    fn arrows_enter_and_backspace_map_to_their_virtual_keys() {
        assert_eq!(parse_accelerator("Alt+ArrowLeft"), Some((0x0001, 0x25)));
        assert_eq!(parse_accelerator("Alt+ArrowUp"), Some((0x0001, 0x26)));
        assert_eq!(parse_accelerator("Ctrl+ArrowRight"), Some((0x0002, 0x27)));
        assert_eq!(parse_accelerator("Shift+ArrowDown"), Some((0x0004, 0x28)));
        assert_eq!(parse_accelerator("Alt+Enter"), Some((0x0001, 0x0D)));
        assert_eq!(parse_accelerator("Alt+Backspace"), Some((0x0001, 0x08)));
    }

    #[test]
    fn modifier_order_and_case_do_not_hide_a_clash() {
        assert_eq!(parse_accelerator("Ctrl+Alt+S"), parse_accelerator("alt+ctrl+s"));
        assert_ne!(parse_accelerator("Alt+S"), parse_accelerator("Alt+Shift+S"));
    }

    #[test]
    fn rejects_shortcuts_the_helper_cannot_register() {
        assert!(!storable("Shift+!"));
        assert!(!storable("Alt+ScrollLock"));
        assert!(!storable("Alt+&"));
        assert!(!storable("Alt+Ы"));
        assert!(!storable("S"));
        assert!(!storable("F25"));
    }

    #[test]
    fn every_hotkey_has_a_matching_default() {
        let mut merged = json!({});
        crate::backend::system::config::sanitize_behavior(&mut merged);
        for (key, _, default) in HOTKEYS {
            assert_eq!(merged["behavior"][key], json!(default), "{key}");
            assert!(storable(default), "{key}");
        }
    }

    #[test]
    fn the_tracker_sleeps_until_a_change_settles_or_the_next_tick() {
        use std::time::{Duration, Instant};
        let now = Instant::now() + Duration::from_secs(1);
        let ago = |ms: u64| now - Duration::from_millis(ms);
        assert_eq!(wait_ms(None, now, now, RECONCILE_MS), RECONCILE_MS as u32);
        assert_eq!(wait_ms(None, ago(200), now, RECONCILE_MS), 300);
        assert_eq!(wait_ms(None, ago(900), now, RECONCILE_MS), 0);
        assert_eq!(wait_ms(Some(now), now, now, RECONCILE_MS), DEBOUNCE_MS as u32);
        assert_eq!(wait_ms(Some(ago(10)), ago(100), now, RECONCILE_MS), 6);
        assert_eq!(wait_ms(Some(ago(10)), ago(495), now, RECONCILE_MS), 5);
        assert_eq!(wait_ms(Some(ago(40)), ago(100), now, RECONCILE_MS), 0);
    }

    #[test]
    fn a_silent_helper_is_called_unresponsive_after_three_seconds_whatever_the_tick() {
        use super::{STALE_AFTER, STALE_TICKS, STATUS_INTERVAL};
        assert_eq!(STALE_AFTER, std::time::Duration::from_secs(3));
        assert_eq!(STATUS_INTERVAL * STALE_TICKS, STALE_AFTER);
    }

    #[test]
    fn shortcuts_belong_to_the_game_only_while_it_or_the_overlay_is_in_front() {
        let game = 0x1000 as HWND;
        let drawer = 0x2000 as HWND;
        let other = 0x3000 as HWND;
        let ours = [drawer];
        assert!(is_game_or_overlay(game, Some(game), 0, &ours));
        assert!(is_game_or_overlay(drawer, Some(game), 0, &ours));
        assert!(!is_game_or_overlay(other, Some(game), 0, &ours));
        assert!(!is_game_or_overlay(other, None, u32::MAX, &ours));
        assert!(!is_game_or_overlay(std::ptr::null_mut(), Some(game), 0, &ours));
    }

    #[test]
    fn the_hud_is_raised_after_each_of_the_three_places_that_move_the_drawer() {
        let code = include_str!("windows.rs");
        let calls = code.matches("    hud_above_drawer();").count();
        assert_eq!(calls, 3, "the visibility block, the covered check and activate_drawer");
        let activate = &code[code.find("pub(super) fn activate_drawer()").unwrap()..];
        let body = &activate[..activate.find("\n}\n").unwrap()];
        assert!(body.trim_end().ends_with("hud_above_drawer();"));
        assert!(body.contains("host::post(crate::views::overlay::activate)"));
        let above = &code[code.find("fn hud_above_drawer()").unwrap()..];
        let above = &above[..above.find("\n}\n").unwrap()];
        assert_eq!(above.trim_end(), "fn hud_above_drawer() {\n    hud::place(None, None, true);");
    }

    #[test]
    fn a_window_that_could_not_open_is_reported_in_the_status_and_its_event() {
        use super::super::BackendState;
        use crate::backend::system::config::LauncherConfig;
        use crate::backend::system::fs_util;

        let dir = fs_util::TempDir::new("overlay-window-failed");
        let app = App::new();
        let seen = std::sync::Arc::new(parking_lot::Mutex::new(Vec::new()));
        let log = std::sync::Arc::clone(&seen);
        app.subscribe(move |event| log.lock().push((event.name.to_string(), event.payload.clone())));
        let config = LauncherConfig::load(dir.path());
        app.set_backend(BackendState::assemble(&app, dir.path().to_path_buf(), config));

        app.backend().overlay.window_failed("no drawer".into());

        assert_eq!(app.backend().overlay.status().window_error.as_deref(), Some("no drawer"));
        let told =
            seen.lock().iter().rev().find(|(name, _)| name == "overlay-status").map(|(_, payload)| payload.clone());
        assert_eq!(told, Some(json!({ "state": "idle", "error": "no drawer", "windowError": "no drawer" })));
    }
}
