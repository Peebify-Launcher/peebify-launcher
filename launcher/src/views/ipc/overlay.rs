// ------------ Overlay Bridge ------------
// Typed calls and readers for the overlay: its shortcuts, audio tracks and capture folder, its status, the Discord
// apps Rich Presence can show on, and the screenshots and clips it took.

use super::*;

use crate::backend::overlay::{self, capture};
pub use crate::backend::overlay::capture::{CaptureEvent, CaptureList, CaptureSupport, MediaItem, MediaKind};
pub use crate::backend::overlay::{OverlayAudioTrack, OverlayConfig, OverlayStatus};

// ------------ Overlay ------------
// Overlay shortcuts and audio tracks named from the UI's own strings, the overlay's config and status, capture
// support, and the capture folder.

const HOTKEY_LABELS: [(&str, &str); 4] = [
    ("overlayHotkey", "overlay.hotkeys.open"),
    ("overlayShotHotkey", "overlay.hotkeys.screenshot"),
    ("overlayRecHotkey", "overlay.hotkeys.record"),
    ("overlayReplayHotkey", "overlay.hotkeys.replay"),
];

const TRACK_LABELS: [(&str, &str); 4] = [
    ("desktop", "overlay.tracks.desktop"),
    ("mic", "overlay.tracks.mic"),
    ("game", "overlay.tracks.game"),
    ("discord", "overlay.tracks.discord"),
];

// Names a known option from the UI's own strings, else keeps the label the backend sent.
fn option_label(labels: &[(&str, &str)], id: &str, label: &str) -> String {
    labels.iter().find(|(known, _)| *known == id).map_or_else(|| label.to_string(), |(_, key)| t(key))
}

// Names an overlay shortcut from the UI's own strings, else keeps the backend's label.
pub fn hotkey_label(id: &str, label: &str) -> String {
    option_label(&HOTKEY_LABELS, id, label)
}

// Names an overlay audio track from the UI's own strings, else keeps the backend's label.
pub fn audio_track_label(id: &str, label: &str) -> String {
    option_label(&TRACK_LABELS, id, label)
}

const PER_APP_TRACKS: [&str; 2] = ["game", "discord"];

// Turns one audio track on or off, dropping the desktop track and per-app tracks for each other.
pub fn toggled_audio_tracks(selected: &[String], id: &str) -> Vec<String> {
    if selected.iter().any(|track| track == id) {
        return selected.iter().filter(|track| *track != id).cloned().collect();
    }
    let next = selected.iter().cloned().chain(std::iter::once(id.to_string()));
    if id == "desktop" {
        return next.filter(|track| !PER_APP_TRACKS.contains(&track.as_str())).collect();
    }
    if PER_APP_TRACKS.contains(&id) {
        return next.filter(|track| track != "desktop").collect();
    }
    next.collect()
}

// Reads the overlay's shortcuts, audio tracks and capture folder, or none when the read fails.
pub fn get_overlay_config(
    cx: &mut Cx<'_>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<OverlayConfig>) + 'static,
) {
    let task = |app: App| async move { Ok(overlay::overlay_config(&app)) };
    ask(cx, "get-overlay-config", task, move |cx, screens, config| then(cx, screens, config.ok()));
}

#[derive(Clone, Debug, PartialEq)]
pub struct HotkeySaved {
    pub ok: bool,
    pub warning: Option<String>,
    pub error: Option<String>,
}

// Saves an overlay shortcut and hands back whether it took, with any warning or error.
pub fn set_overlay_hotkey(
    cx: &mut Cx<'_>,
    id: &str,
    accelerator: &str,
    quiet: bool,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, HotkeySaved) + 'static,
) {
    let label = (!quiet).then_some("actions.failed.changeShortcut");
    let (id, accelerator) = (id.to_string(), accelerator.to_string());
    let task = move |app: App| async move { overlay::set_overlay_hotkey(&app, &id, &accelerator) };
    act(cx, "set-overlay-hotkey", label, task, move |cx, screens, saved| {
        let saved = match saved {
            Ok(warning) => HotkeySaved { ok: true, warning: warning.map(str::to_string), error: None },
            Err(error) => HotkeySaved { ok: false, warning: None, error: Some(error).filter(|e| !e.is_empty()) },
        };
        then(cx, screens, saved);
    });
}

// Pauses or resumes the overlay's shortcuts, ignoring the reply.
pub fn suspend_overlay_hotkeys(cx: &mut Cx<'_>, on: bool) {
    let task = move |app: App| async move {
        app.backend().overlay.suspend_hotkeys(on);
        Ok(())
    };
    ask(cx, "suspend-overlay-hotkeys", task, |_, _, _| {});
}

// Reads the overlay's current status, handing the caller none when the read fails.
pub fn get_overlay_status(
    cx: &mut Cx<'_>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<OverlayStatus>) + 'static,
) {
    let task = |app: App| async move { Ok(app.backend().overlay.status()) };
    ask(cx, "get-overlay-status", task, move |cx, screens, status| then(cx, screens, status.ok()));
}

// Reads whether screenshots and recording are supported and hands the answer to the caller.
pub fn get_capture_support(cx: &mut Cx<'_>, then: impl FnOnce(&mut Cx<'_>, &mut Screens, CaptureSupport) + 'static) {
    let task = |_: App| async move { Ok(capture::capture_support()) };
    ask(cx, "overlay-capture-status", task, move |cx, screens, support| {
        let unknown = CaptureSupport { supported: false, recording_supported: true };
        then(cx, screens, support.unwrap_or(unknown));
    });
}

// Closes the in-game overlay without reporting a failure.
pub fn close_overlay(cx: &mut Cx<'_>) {
    let task = |app: App| async move {
        app.backend().overlay.close_drawer(true);
        Ok(())
    };
    ask(cx, "overlay-toggle", task, |_, _, _| {});
}

// Closes the in-game overlay and brings the launcher to the front.
pub fn open_launcher(cx: &mut Cx<'_>) {
    let task = |app: App| async move {
        overlay::open_launcher(&app);
        Ok(())
    };
    ask(cx, "overlay-open-launcher", task, |_, _, _| {});
}

// Takes a screenshot of the game and hands back the error text when it failed.
pub fn take_screenshot(cx: &mut Cx<'_>, then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<String>) + 'static) {
    let task = |app: App| async move { capture::take_screenshot(&app, None).await };
    ask(cx, "overlay-screenshot", task, move |cx, screens, shot| {
        then(cx, screens, shot.err().map(|error| failure_text(error, "overlay.captures.screenshotFailed")));
    });
}

// Starts or stops a recording and hands back the error text when it was refused.
pub fn toggle_recording(cx: &mut Cx<'_>, then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<String>) + 'static) {
    let task = |app: App| async move { app.backend().overlay.toggle_recording() };
    ask(cx, "overlay-record", task, move |cx, screens, toggled| {
        then(cx, screens, toggled.err().map(|error| failure_text(error, "overlay.captures.recordingStartFailed")));
    });
}

// Saves the instant replay as a clip and hands back the error text when the call itself failed.
pub fn save_replay(cx: &mut Cx<'_>, then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<String>) + 'static) {
    let task = |app: App| async move {
        app.backend().overlay.save_replay();
        Ok(())
    };
    ask(cx, "overlay-save-replay", task, move |cx, screens, saved| {
        then(cx, screens, saved.err().map(|error| failure_text(error, "hud.replayFailed")));
    });
}

// Picks a new capture folder or resets it to the default, handing back the folder now in use.
fn capture_folder(
    cx: &mut Cx<'_>,
    label: &'static str,
    pick: bool,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<String>) + 'static,
) {
    let task = move |app: App| async move { overlay::set_overlay_capture_folder(&app, pick).await };
    act(cx, "set-overlay-capture-folder", Some(label), task, move |cx, screens, folder| {
        then(cx, screens, folder.ok().flatten());
    });
}

// Lets the player choose a new capture folder and hands back the folder now in use.
pub fn choose_capture_folder(cx: &mut Cx<'_>, then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<String>) + 'static) {
    capture_folder(cx, "actions.failed.changeCapturesFolder", true, then);
}

// Puts the capture folder back to the default and hands back the folder now in use.
pub fn reset_capture_folder(cx: &mut Cx<'_>, then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<String>) + 'static) {
    capture_folder(cx, "actions.failed.resetCapturesFolder", false, then);
}

// Opens the folder screenshots and clips are saved in.
pub fn open_capture_folder(cx: &mut Cx<'_>) {
    let task = |app: App| async move { overlay::open_capture_folder(&app) };
    act(cx, "open-capture-folder", Some("actions.failed.openCapturesFolder"), task, |_, _, _| {});
}

// ------------ Discord ------------
// The Discord apps signed in on this PC, for picking which account Rich Presence shows on.

pub use crate::backend::library::discord::DiscordClient;

// Lists the Discord apps signed in on this PC, checking again when forced, or none on failure.
pub fn discord_clients(
    cx: &mut Cx<'_>,
    force: bool,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Vec<DiscordClient>) + 'static,
) {
    use crate::backend::library::discord;
    let task = move |_: App| discord::list_clients(force);
    ask(cx, "discord-clients", task, move |cx, screens, clients| {
        then(cx, screens, quietly(clients).unwrap_or_default());
    });
}

// ------------ Captures ------------
// Listing, revealing, copying, marking as favourite and deleting screenshots and clips, and the events that say the
// list changed.

// Lists the screenshots and clips in the capture folder and hands them, or the error, to the caller.
pub fn list_captures(
    cx: &mut Cx<'_>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Result<CaptureList, String>) + 'static,
) {
    let task = |app: App| async move { capture::list_captures(&app).await };
    ask(cx, "overlay-list-captures", task, then);
}

// Tells whether a settings change moved the capture folder, so the capture list should be read again.
pub fn capture_folder_changed(change: &crate::backend::system::config::SettingChange) -> bool {
    matches!(change.key.as_deref(), Some("overlayCaptureFolder" | "behavior.overlayCaptureFolder"))
}

// Tells whether a capture event means the capture list changed.
pub fn captures_changed(event: &CaptureEvent) -> bool {
    matches!(
        event,
        CaptureEvent::Saved { .. }
            | CaptureEvent::RecordStopped { .. }
            | CaptureEvent::Deleted(_)
            | CaptureEvent::Added(_)
            | CaptureEvent::ReplaySaved { .. }
            | CaptureEvent::ThumbsReady
    )
}

// Returns the capture a capture event carries, saved or cut just now, or none.
pub fn captured_item(event: &CaptureEvent) -> Option<&MediaItem> {
    match event {
        CaptureEvent::Saved { item, .. }
        | CaptureEvent::Added(item)
        | CaptureEvent::RecordStopped { item, .. }
        | CaptureEvent::ReplaySaved { item, .. } => item.as_ref(),
        _ => None,
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct CaptureDone {
    pub ok: bool,
    pub error: Option<String>,
}

// Turns a capture command's answer into whether it worked, with the error if not.
fn capture_done(result: Result<(), String>) -> CaptureDone {
    match result {
        Ok(()) => CaptureDone { ok: true, error: None },
        Err(error) => CaptureDone { ok: false, error: Some(error).filter(|error| !error.is_empty()) },
    }
}

// Deletes one capture and tells the caller whether it worked, with the error if not.
pub fn delete_capture(
    cx: &mut Cx<'_>,
    path: &str,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, CaptureDone) + 'static,
) {
    let path = path.to_string();
    let task = move |app: App| async move { capture::delete_capture(&app, path).await };
    ask(cx, "overlay-delete-capture", task, move |cx, screens, deleted| {
        let deleted = deleted.map_err(|error| failure_text(error, "ipc.captures.deleteFailed"));
        then(cx, screens, capture_done(deleted));
    });
}

// Cuts a clip between two times into a new clip beside it and tells the caller whether it worked.
pub fn trim_clip(
    cx: &mut Cx<'_>,
    path: &str,
    start_ms: u32,
    end_ms: u32,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, CaptureDone) + 'static,
) {
    let path = path.to_string();
    let task = move |app: App| async move {
        capture::trim_capture(&app, path, u64::from(start_ms), u64::from(end_ms)).await
    };
    act(cx, "overlay-trim-clip", Some("gallery.viewer.cutFailed"), task, move |cx, screens, cut| {
        then(cx, screens, capture_done(cut));
    });
}

// Shows one capture in its folder, reporting a failure unless asked to stay quiet.
pub fn reveal_capture(
    cx: &mut Cx<'_>,
    path: &str,
    quiet: bool,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, CaptureDone) + 'static,
) {
    let path = path.to_string();
    let task = move |app: App| async move { capture::reveal_capture(&app, &path) };
    let label = (!quiet).then_some("actions.failed.showInFolder");
    act(cx, "overlay-reveal-capture", label, task, move |cx, screens, shown| then(cx, screens, capture_done(shown)));
}

// Marks captures as favourites or clears the mark, and tells the caller whether it worked.
pub fn set_favourite(
    cx: &mut Cx<'_>,
    paths: &[String],
    on: bool,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static,
) {
    let paths = paths.to_vec();
    let task = move |app: App| async move { capture::set_favourite(&app, paths, on).await };
    act(cx, "overlay-set-favourite", Some("actions.failed.favourite"), task, move |cx, screens, saved| {
        then(cx, screens, saved.is_ok());
    });
}

// Copies the captures to the clipboard and tells the caller whether it worked.
pub fn copy_captures(cx: &mut Cx<'_>, paths: &[String], then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static) {
    let paths = paths.to_vec();
    let task = move |app: App| async move { capture::copy_captures(&app, paths).await };
    act(cx, "overlay-copy-captures", Some("actions.failed.copy"), task, move |cx, screens, copied| {
        then(cx, screens, copied.is_ok());
    });
}
