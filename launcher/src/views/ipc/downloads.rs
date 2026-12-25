// ------------ Download Queue ------------
// The queue's jobs, pausing, resuming, prioritising or cancelling one, and a job failure told once: by the queue when
// the job reached it, else by the call's own reply.

use super::*;

use std::sync::Arc;

use crate::backend::downloads::commands::{self as jobs, JobOutcome};
use crate::backend::library::launch;
pub(crate) use crate::backend::downloads::commands::{DefaultInstallPath, DiskSpace, GameStorage, InstallPathHealth};
pub(crate) use crate::backend::downloads::install::InstallPreview;
pub use crate::backend::downloads::queue::QueueJob;
pub(crate) use crate::backend::downloads::repair::CleanupPreview;
pub(crate) use crate::backend::games::nte::{ContentPack, ContentPacks};
use crate::backend::overlay::capture;
use crate::backend::system::config;

impl QueueJob {
    // Returns the job's base kind, or its own kind when it has none.
    pub fn base_kind_or_kind(&self) -> &str {
        self.base_kind.as_deref().filter(|kind| !kind.is_empty()).unwrap_or(&self.kind)
    }
}

// Reads the download queue's jobs, giving an empty list when the read fails.
pub fn download_state(cx: &mut Cx<'_>, then: impl FnOnce(&mut Cx<'_>, &mut Screens, Arc<[QueueJob]>) + 'static) {
    let task = |app: App| async move { Ok(crate::backend::downloads::queue::state(&app)) };
    ask(cx, "get-download-queue-state", task, move |cx, screens, jobs| {
        then(cx, screens, jobs.unwrap_or_else(|_| Arc::from(Vec::new())));
    });
}

// Puts the jobs in the queue store and runs the callbacks of watched jobs that just appeared.
pub fn apply_queue_jobs(cx: &mut Cx<'_>, screens: &mut Screens, jobs: &[QueueJob]) {
    let set = cx.stores.queue.set_jobs(jobs);
    if set.changed {
        cx.stores.changed.insert(Changed::QUEUE);
    }
    for on_queued in set.queued {
        on_queued(cx, screens);
    }
}

pub const ENDED_PHASES: [&str; 4] = ["done", "cancelled", "deferred", "error"];

pub const STARTS_DOWNLOAD: &[&str] = &["install", "update"];

pub const STARTS_PREDOWNLOAD: &[&str] = &["predownload"];

// Watches the queue for a job of the given kinds for the game, so its failure is told once.
pub fn watch_queued_job(
    stores: &mut Stores,
    game_id: &str,
    kinds: &'static [&'static str],
    on_queued: Option<OnQueued>,
) -> WatchId {
    stores.queue.watch(game_id, kinds, on_queued)
}

// Tells a job's failure, only logging it when the queue already reported the job.
pub fn report_job_failure(stores: &mut Stores, label: &str, game_id: &str, detail: Option<&str>, queued: bool) {
    if queued {
        log::warn!("[action] {label}: {}", detail.unwrap_or("(no detail)"));
    } else {
        surface_failure(stores, Some(label), label, detail, Some(job_key(game_id)));
    }
}

struct QueuedJob {
    game_id: String,
    kinds: &'static [&'static str],
    on_queued: Option<OnQueued>,
}

// Starts a queued job and reports its failure once, unless the queue took it; a cancel is never told.
fn queued_action<F>(
    cx: &mut Cx<'_>,
    channel: &'static str,
    label: &'static str,
    task: impl FnOnce(App) -> F + Send + 'static,
    job: QueuedJob,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Asked<JobOutcome>) + 'static,
) where
    F: std::future::Future<Output = Asked<JobOutcome>> + Send + 'static,
{
    let watch = watch_queued_job(cx.stores, &job.game_id, job.kinds, job.on_queued);
    let game_id = job.game_id;
    ask(cx, channel, task, move |cx, screens, outcome| {
        let taken = cx.stores.queue.stop(watch);
        if let Err(error) = &outcome {
            let error = Some(error).filter(|error| !error.is_empty()).map(String::as_str);
            report_job_failure(cx.stores, label, &game_id, error, taken);
        }
        then(cx, screens, outcome);
    });
}

// Describes an install or update job the queue should watch for the game.
fn download_job(game_id: &str, on_queued: Option<OnQueued>) -> QueuedJob {
    QueuedJob { game_id: game_id.to_string(), kinds: STARTS_DOWNLOAD, on_queued }
}

// Queues a download the backend starts from the request, telling a failure with the label.
fn queue_download(cx: &mut Cx<'_>, label: &'static str, request: Download, job: QueuedJob) {
    let task = move |app: App| async move { jobs::begin_download(&app, request).await };
    queued_action(cx, "start-download", label, task, job, |_, _, _| {});
}

// Queues the game's download into its default folder, asking first when the update is too old to patch.
pub fn download_enqueue(cx: &mut Cx<'_>, id: GameId, on_queued: Option<OnQueued>) {
    send_download(cx, id, on_queued, false);
}

// Queues the game's update once the user agreed to download the whole game again.
pub fn whole_download_enqueue(cx: &mut Cx<'_>, id: GameId) {
    send_download(cx, id, None, true);
}

// Sends the default download, turning the backend's too-old-to-patch answer into the question it needs.
fn send_download(cx: &mut Cx<'_>, id: GameId, on_queued: Option<OnQueued>, confirmed: bool) {
    let request = Download { game_id: id.as_str().into(), confirmed_full: confirmed, ..Download::default() };
    let task = move |app: App| async move { jobs::begin_download(&app, request).await };
    queued_action(cx, "start-download", "actions.failed.download", task, download_job(id.as_str(), on_queued), {
        move |cx, _, outcome| {
            if let Ok(JobOutcome::TooOldToPatch { download_bytes }) = outcome {
                crate::views::actions::confirm_whole_download(cx, id, download_bytes);
            }
        }
    });
}

// Queues the pre-download of the game's next version into its staging folder.
pub fn predownload_enqueue(cx: &mut Cx<'_>, id: GameId) {
    let request = Download { game_id: id.as_str().into(), version_type: "predownload".into(), ..Download::default() };
    let job = QueuedJob { game_id: id.as_str().to_string(), kinds: STARTS_PREDOWNLOAD, on_queued: None };
    queue_download(cx, "actions.failed.predownload", request, job);
}

// Runs a job control call for the game, telling a failure with the label.
fn job_call<F>(cx: &mut Cx<'_>, channel: &'static str, label: &'static str, call: fn(App, String) -> F, id: String)
where
    F: std::future::Future<Output = Asked<()>> + Send + 'static,
{
    act(cx, channel, Some(label), move |app: App| call(app, id), |_, _, _| {});
}

// Pauses the job, whether a repair or a download.
pub fn pause_job(cx: &mut Cx<'_>, job: &QueueJob) {
    if job.kind == "repair" {
        let call = |app: App, id: String| async move { jobs::pause_repair(&app, &id).await };
        job_call(cx, "pause-repair", "actions.failed.pause", call, job.game_id.clone());
    } else {
        let call = |app: App, id: String| async move { jobs::pause_download(&app, &id).await };
        job_call(cx, "pause-download", "actions.failed.pause", call, job.id.clone());
    }
}

// Resumes the job, whether a repair or a download.
pub fn resume_job(cx: &mut Cx<'_>, job: &QueueJob) {
    if job.kind == "repair" {
        let call = |app: App, id: String| async move { jobs::resume_repair(&app, &id).await };
        job_call(cx, "resume-repair", "actions.failed.resume", call, job.game_id.clone());
    } else {
        let call = |app: App, id: String| async move { jobs::resume_download(&app, &id).await };
        job_call(cx, "resume-download", "actions.failed.resume", call, job.id.clone());
    }
}

// Lets the game's job keep running while the game is being played.
pub fn keep_going_while_playing(cx: &mut Cx<'_>, job: &QueueJob) {
    let call = |app: App, id: String| async move { jobs::keep_going_while_playing(&app, &id).await };
    job_call(cx, "keep-going-while-playing", "actions.failed.keepGoing", call, job.game_id.clone());
}

// Moves a download to the front and tells the player which job was put back.
pub fn prioritize_download(cx: &mut Cx<'_>, id: &str) {
    let id = id.to_string();
    let task = move |app: App| async move { jobs::prioritize_download(&app, &id).await };
    act(cx, "prioritize-download", Some("actions.failed.prioritizeDownload"), task, |cx, _, deferred| {
        if let Some(deferred) = deferred.ok().flatten().filter(|deferred| !deferred.is_empty()) {
            let notice = Notice::new(NotifType::Info, t("ipc.upNext"), deferred);
            cx.stores.notifications.push(notice, crate::views::text::now_ms());
            cx.stores.changed.insert(Changed::NOTIFICATIONS);
        }
    });
}

// Returns the cancel channel for a job's kind, a download's by default.
fn cancel_channel(kind: &str) -> &'static str {
    match kind {
        "repair" => "cancel-repair",
        "cleanup" => "cancel-cleanup",
        "move" => "cancel-move",
        _ => "cancel-download",
    }
}

// Cancels the job with the command its kind needs.
pub fn download_cancel(cx: &mut Cx<'_>, id: &str, kind: &str) {
    let (channel, label, id) = (cancel_channel(kind), "actions.failed.cancel", id.to_string());
    match channel {
        "cancel-repair" => {
            job_call(cx, channel, label, |app, id| async move { jobs::cancel_repair(&app, &id).await }, id)
        }
        "cancel-cleanup" => {
            job_call(cx, channel, label, |app, id| async move { jobs::cancel_cleanup(&app, &id).await }, id)
        }
        "cancel-move" => job_call(cx, channel, label, |app, id| async move { jobs::cancel_move(&app, &id).await }, id),
        _ => job_call(cx, channel, label, |app, id| async move { jobs::cancel_download(&app, &id).await }, id),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RepairMode {
    Quick,
    Full,
}

#[derive(Default)]
struct RepairModes(HashMap<GameId, RepairMode>);

// Returns whether the game's last repair this session was quick or full, if any.
pub fn last_repair_mode(cx: &mut Cx<'_>, id: GameId) -> Option<RepairMode> {
    cx.ui.slot::<RepairModes>().0.get(&id).copied()
}

// Starts a quick or full repair of the game and remembers which one was chosen.
pub fn repair_game(
    cx: &mut Cx<'_>,
    id: GameId,
    quick: bool,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static,
) {
    cx.ui.slot::<RepairModes>().0.insert(id, if quick { RepairMode::Quick } else { RepairMode::Full });
    let channel = if quick { "start-quick-repair" } else { "start-repair" };
    let task = move |app: App| async move { jobs::repair(&app, id.as_str(), quick).await };
    act(cx, channel, Some("actions.failed.repair"), task, move |cx, screens, outcome| {
        then(cx, screens, outcome == Ok(JobOutcome::Accepted));
    });
}

// Queues a clean-up of files that do not belong to the game, removing only the ones the user confirmed.
pub fn clean_game_files(cx: &mut Cx<'_>, id: GameId, paths: Vec<String>) {
    let job = QueuedJob { game_id: id.as_str().to_string(), kinds: &["cleanup"], on_queued: None };
    let task = move |app: App| async move { jobs::clean_game_files(&app, id.as_str(), paths).await };
    queued_action(cx, "clean-game-files", "actions.failed.cleanGameFiles", task, job, |_, _, _| {});
}

// Asks which files a clean-up of the game would remove, handing back nothing when it could not tell.
pub fn preview_cleanup(
    cx: &mut Cx<'_>,
    id: GameId,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<CleanupPreview>) + 'static,
) {
    let task = move |app: App| async move { jobs::preview_cleanup(&app, id.as_str()).await };
    act(cx, "preview-cleanup", Some("actions.failed.cleanGameFiles"), task, move |cx, screens, preview| {
        then(cx, screens, preview.ok());
    });
}

// Queues moving the game to another folder.
pub fn move_game(cx: &mut Cx<'_>, id: GameId) {
    let job = QueuedJob { game_id: id.as_str().to_string(), kinds: &["move"], on_queued: None };
    let task = move |app: App| async move { jobs::move_game_location(&app, id.as_str()).await };
    queued_action(cx, "move-game-location", "actions.failed.moveGame", task, job, |_, _, _| {});
}

// Queues uninstalling the game and tells the caller whether it was accepted.
pub fn uninstall_game(cx: &mut Cx<'_>, id: GameId, then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static) {
    let job = QueuedJob { game_id: id.as_str().to_string(), kinds: &["uninstall"], on_queued: None };
    let task = move |app: App| async move { jobs::uninstall_game(&app, id.as_str()).await };
    queued_action(cx, "uninstall-game", "actions.failed.uninstall", task, job, move |cx, screens, outcome| {
        then(cx, screens, outcome == Ok(JobOutcome::Accepted));
    });
}

// Opens the folder an uninstall left behind for the game.
pub fn open_leftover_folder(cx: &mut Cx<'_>, id: GameId) {
    let task = move |_: App| async move { jobs::open_leftover_folder(id.as_str()).await };
    act(cx, "open-leftover-folder", Some("actions.failed.openFolder"), task, |_, _, _| {});
}

// Logs a quiet read's error and hands back its answer, or none when it failed.
fn quietly<T>(channel: &str, result: Asked<T>) -> Option<T> {
    result.map_err(|error| log::warn!("[read] {channel} failed: {error}")).ok()
}

// Reads the free and total space of the drive holding a path, or none when the read fails.
pub fn get_disk_space(
    cx: &mut Cx<'_>,
    path: Option<&str>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<DiskSpace>) + 'static,
) {
    let path = path.map(str::to_owned);
    let task = move |app: App| async move { jobs::get_disk_space(&app, path).await };
    ask(cx, "get-disk-space", task, move |cx, screens, disk| then(cx, screens, quietly("get-disk-space", disk)));
}

// ------------ Install Flow ------------
// Everything the install dialog needs: disk space, default paths, size preview, content packs, starting or resuming a
// download, and finding a game that is already installed.

// Reads how much space the game, its mods, shaders and captures take, or none on failure.
pub fn get_game_storage(
    cx: &mut Cx<'_>,
    id: GameId,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<GameStorage>) + 'static,
) {
    let task = move |app: App| async move { jobs::get_game_storage(&app, id.as_str()).await };
    ask(cx, "get-game-storage", task, move |cx, screens, storage| {
        then(cx, screens, quietly("get-game-storage", storage));
    });
}

// Reads the game's install folder check, or none when the read fails.
pub fn read_install_path_health(
    cx: &mut Cx<'_>,
    id: GameId,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<InstallPathHealth>) + 'static,
) {
    let task = move |app: App| async move { jobs::get_install_path_health(&app, id.as_str()).await };
    ask(cx, "get-install-path-health", task, move |cx, screens, health| {
        then(cx, screens, quietly("get-install-path-health", health));
    });
}

// Reads the suggested install folder for the game, or none when there is none.
pub fn get_default_install_path(
    cx: &mut Cx<'_>,
    id: GameId,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<DefaultInstallPath>) + 'static,
) {
    let task = move |app: App| async move { jobs::get_default_install_path(&app, id.as_str()).await };
    ask(cx, "get-default-install-path", task, move |cx, screens, path| {
        let path = quietly("get-default-install-path", path).filter(|path| !path.path.is_empty());
        then(cx, screens, path);
    });
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct InstallPreviewResult {
    pub preview: Option<InstallPreview>,
    pub error: Option<String>,
}

// Reads an install size preview, or the error when it failed.
fn install_preview(result: Asked<InstallPreview>) -> InstallPreviewResult {
    match result {
        Ok(preview) => InstallPreviewResult { preview: Some(preview), error: None },
        Err(error) => {
            log::warn!("[read] get-install-preview failed: {error}");
            InstallPreviewResult { preview: None, error: Some(error).filter(|error| !error.is_empty()) }
        }
    }
}

// Asks the server for the game's download and install sizes and hands the result back.
pub fn get_install_preview(
    cx: &mut Cx<'_>,
    id: GameId,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, InstallPreviewResult) + 'static,
) {
    let task =
        move |app: App| async move { crate::backend::downloads::install::get_install_preview(&app, id.as_str()).await };
    ask(cx, "get-install-preview", task, move |cx, screens, result| then(cx, screens, install_preview(result)));
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ContentPackList {
    pub supported: bool,
    pub packs: Vec<ContentPack>,
    pub error: bool,
}

// Reads the game's content packs, telling a failed read from a game without packs.
pub fn content_packs(raw: Option<&ContentPacks>) -> ContentPackList {
    match raw {
        None => ContentPackList { supported: true, packs: Vec::new(), error: true },
        Some(raw) if !raw.supported => ContentPackList { supported: false, packs: Vec::new(), error: false },
        Some(raw) => ContentPackList { supported: true, packs: raw.packs.clone(), error: false },
    }
}

// Reads the game's optional content packs, or none when the read fails.
pub fn read_content_packs(
    cx: &mut Cx<'_>,
    id: GameId,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<ContentPacks>) + 'static,
) {
    let task = move |app: App| async move { crate::backend::games::nte::get_content_packs(&app, id.as_str()).await };
    ask(cx, "get-content-packs", task, move |cx, screens, packs| {
        then(cx, screens, quietly("get-content-packs", packs));
    });
}

// Reads the game's optional content packs and which are selected.
pub fn get_content_packs(
    cx: &mut Cx<'_>,
    id: GameId,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, ContentPackList) + 'static,
) {
    read_content_packs(cx, id, move |cx, screens, packs| then(cx, screens, content_packs(packs.as_ref())));
}

// Saves the content packs chosen for the game and tells the caller whether it was saved.
pub fn set_content_packs(
    cx: &mut Cx<'_>,
    id: GameId,
    tags: Option<Vec<String>>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static,
) {
    set_config_value(cx, &format!("games.{}.contentTags", id.as_str()), json!(tags), then);
}

// Opens a folder picker for the install folder and hands back the path, or none when cancelled.
pub fn select_install_directory(
    cx: &mut Cx<'_>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<String>) + 'static,
) {
    let task = |_: App| async move { jobs::select_install_directory().await };
    ask(cx, "select-install-directory", task, move |cx, screens, picked| {
        let picked = quietly("select-install-directory", picked).flatten();
        then(cx, screens, picked.filter(|path| !path.is_empty()));
    });
}

// Queues the game's install into the chosen folder.
pub fn start_download(cx: &mut Cx<'_>, install_path: &str, id: GameId, on_queued: Option<OnQueued>) {
    let request =
        Download { game_id: id.as_str().into(), install_path: Some(install_path.into()), ..Download::default() };
    queue_download(cx, "actions.failed.install", request, download_job(id.as_str(), on_queued));
}

// Queues an install that was started but not finished again, into its saved folder.
pub fn resume_install(cx: &mut Cx<'_>, id: GameId, pending: &PendingInstall) {
    let request = Download {
        game_id: id.as_str().into(),
        install_path: Some(pending.path.clone()),
        version_type: pending.version_type.clone(),
        ..Download::default()
    };
    queue_download(cx, "actions.failed.resumeInstall", request, download_job(id.as_str(), None));
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct LocateResult {
    pub ok: bool,
    pub path: Option<String>,
    pub error: Option<String>,
    pub cancelled: bool,
}

// Reads a locate answer into the found path, or why nothing was found.
fn located(answer: Result<config::Picked, String>) -> LocateResult {
    match answer {
        Ok(config::Picked::Chosen(path)) if !path.is_empty() => {
            LocateResult { ok: true, path: Some(path), ..LocateResult::default() }
        }
        Ok(config::Picked::Chosen(_)) => LocateResult::default(),
        Ok(config::Picked::Cancelled) => LocateResult { cancelled: true, ..LocateResult::default() },
        Err(error) => LocateResult { error: Some(error).filter(|error| !error.is_empty()), ..LocateResult::default() },
    }
}

// Lets the player browse to an existing install of the game.
pub fn locate_game_install(
    cx: &mut Cx<'_>,
    id: GameId,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, LocateResult) + 'static,
) {
    let game_id = id.as_str().to_string();
    let task = move |app: App| async move { config::browse_game_path(&app, game_id).await };
    ask(cx, "browse-game-path", task, move |cx, screens, answer| then(cx, screens, located(answer)));
}

// Looks for the game in its usual install folder without asking the player.
pub fn detect_default_game_install(
    cx: &mut Cx<'_>,
    id: GameId,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, LocateResult) + 'static,
) {
    let game_id = id.as_str().to_string();
    let task = move |app: App| async move { config::detect_default_game_path(&app, game_id).await };
    ask(cx, "detect-default-game-path", task, move |cx, screens, answer| {
        then(cx, screens, located(answer.map(config::Picked::Chosen)));
    });
}

// Opens the game's install folder.
pub fn open_game_folder(cx: &mut Cx<'_>, id: GameId) {
    let task = move |app: App| async move { launch::open_game_folder(&app, id.as_str()).await };
    act(cx, "open-game-folder", Some("actions.failed.openGameFolder"), task, |_, _, _| {});
}

// Opens the game's screenshots folder.
pub fn open_screenshot_folder(cx: &mut Cx<'_>, id: GameId) {
    let task = move |app: App| async move { capture::open_screenshot_folder(&app, id.as_str()) };
    act(cx, "open-screenshot-folder", Some("actions.failed.openScreenshotsFolder"), task, |_, _, _| {});
}

#[cfg(test)]
mod tests {
    use crate::views::store::Notification;

    use super::*;

    // ------------ Games Bridge Tests ------------
    // The game list's quality-switch rule, game events, queue jobs and their cancel channel, a failed queued job told
    // once whether the queue or the reply hears of it first, and the install readers.

    fn job(game_id: &str, kind: &str, phase: &str, error: Option<&str>) -> QueueJob {
        QueueJob {
            id: game_id.to_string(),
            game_id: game_id.to_string(),
            kind: kind.to_string(),
            base_kind: Some(kind.to_string()),
            phase: phase.to_string(),
            error: error.map(str::to_string),
            ..QueueJob::default()
        }
    }

    fn errors(stores: &Stores) -> Vec<&Notification> {
        stores.notifications.items.iter().filter(|n| n.kind == NotifType::Error).collect()
    }

    fn queue_notice(stores: &mut Stores, game_id: &str, error: &str) {
        let notice = Notice::new(NotifType::Error, "Genshin Impact update failed".to_string(), error.to_string())
            .key(Some(job_key(game_id)));
        stores.notifications.push(notice, crate::views::text::now_ms());
    }

    // ------------ Game List ------------

    #[test]
    fn a_quality_switch_counts_only_while_the_chosen_quality_is_unset_or_its_target() {
        let entry = |game_id: &'static str, switch: Option<&str>, chosen: Option<&str>| GameEntry {
            game_id,
            installed: false,
            pending_install: None,
            update_incomplete: false,
            quality_switch: switch.map(str::to_string),
            resource_quality: chosen.map(str::to_string),
        };
        let pending = PendingInstall { path: "E:/Genshin".to_string(), version_type: "default".to_string() };
        let games = game_infos(vec![
            GameEntry { installed: true, update_incomplete: true, ..entry("wuwa", Some("uhd"), None) },
            entry("zzz", Some("uhd"), Some("hd")),
            entry("hsr", Some("sd"), Some("sd")),
            GameEntry { pending_install: Some(pending.clone()), ..entry("genshin", None, Some("odd")) },
            entry("not-a-game", Some("uhd"), None),
        ]);
        assert_eq!(games.len(), GameId::ALL.len());
        let of = |id: GameId| games.iter().find(|info| info.id == id).unwrap();
        assert!(of(GameId::Wuwa).installed && !of(GameId::Zzz).installed);
        assert!(of(GameId::Wuwa).unfinished && !of(GameId::Zzz).unfinished);
        assert_eq!(of(GameId::Wuwa).quality_switch, Some(ResourceQuality::Uhd));
        assert_eq!(of(GameId::Zzz).quality_switch, None);
        assert_eq!(of(GameId::Hsr).quality_switch, Some(ResourceQuality::Sd));
        assert_eq!(of(GameId::Genshin).pending_install, Some(pending));
        assert_eq!((of(GameId::Nte).pending_install.as_ref(), of(GameId::Nte).installed), (None, false));
    }

    // ------------ Updates And Events ------------

    #[test]
    fn game_events_take_their_defaults() {
        assert_eq!(game_started(&json!({ "gameId": "wuwa", "pid": 4 })), "wuwa");
        assert_eq!(game_stopped(&Value::Null), "");
        assert_eq!(game_launch_failed(&json!({ "gameId": "zzz" })), ("zzz".to_string(), String::new()));
        assert_eq!(update_available(&json!({ "currentVersion": "1" })), None);
        assert_eq!(update_available(&json!({ "gameId": "zzz" })).map(|(id, ..)| id).as_deref(), Some("zzz"));
        assert_eq!(update_available(&json!({ "gameId": "zzz" })).map(|(_, available, _)| available), Some(true));
        let offer_only = json!({ "gameId": "zzz", "updateAvailable": false });
        assert_eq!(update_available(&offer_only).map(|(_, available, _)| available), Some(false));
        assert_eq!(mods_notice(&json!({ "kind": "settings" })), None);
        assert_eq!(
            mods_notice(&json!({ "kind": "settings", "message": "m" })),
            Some((ModsNoticeKind::Settings, String::new(), "m".to_string()))
        );
        assert_eq!(
            mods_notice(&json!({ "kind": "x", "message": "m" })).map(|(kind, ..)| kind),
            Some(ModsNoticeKind::Tidied)
        );
        assert_eq!(
            mods_notice(&json!({ "gameId": "wuwa", "kind": "customLauncher" })).map(|(kind, id, _)| (kind, id)),
            Some((ModsNoticeKind::CustomLauncher, "wuwa".to_string()))
        );
        assert_eq!(
            mods_notice(&json!({ "gameId": "genshin", "kind": "restarted", "fps": true })).map(|(kind, ..)| kind),
            Some(ModsNoticeKind::Restarted { mods: false, fps: true })
        );
        assert_eq!(
            mods_notice(&json!({ "kind": "unconfirmed" })).map(|(kind, ..)| kind),
            Some(ModsNoticeKind::Unconfirmed)
        );
        assert_eq!(
            mods_notice(&json!({ "gameId": "zzz", "kind": "gameUpdated" })).map(|(kind, ..)| kind),
            Some(ModsNoticeKind::GameUpdated)
        );
        assert_eq!(
            mods_notice(&json!({ "gameId": "nte", "kind": "stillIn" })).map(|(kind, id, _)| (kind, id)),
            Some((ModsNoticeKind::StillIn, "nte".to_string()))
        );
        assert_eq!(
            mods_notice(&json!({ "gameId": "silverpalace", "kind": "stagedOnly" })),
            Some((ModsNoticeKind::StagedOnly, "silverpalace".to_string(), String::new()))
        );
        assert_eq!(
            mods_notice(&json!({ "gameId": "silverpalace", "kind": "pakSyncFailed", "message": "disk full" })),
            Some((ModsNoticeKind::PakSyncFailed, "silverpalace".to_string(), "disk full".to_string()))
        );
        assert_eq!(mods_load_failed(&json!({ "gameId": "wuwa", "error": "e" })).1, "e");
    }

    // ------------ Queue ------------

    #[test]
    fn a_job_with_no_base_kind_goes_by_its_own_kind() {
        let plain = QueueJob { base_kind: None, ..job("wuwa", "update", "downloading", None) };
        assert_eq!(plain.base_kind_or_kind(), "update");
        assert_eq!(QueueJob { base_kind: Some(String::new()), ..plain }.base_kind_or_kind(), "update");
        let based = QueueJob { base_kind: Some("install".to_string()), ..job("zzz", "update", "queued", None) };
        assert_eq!(based.base_kind_or_kind(), "install");
    }

    #[test]
    fn the_cancel_channel_follows_the_jobs_kind() {
        assert_eq!(cancel_channel("repair"), "cancel-repair");
        assert_eq!(cancel_channel("cleanup"), "cancel-cleanup");
        assert_eq!(cancel_channel("move"), "cancel-move");
        assert_eq!(cancel_channel("install"), "cancel-download");
        assert_eq!(cancel_channel("update"), "cancel-download");
        assert!(ENDED_PHASES.contains(&"deferred") && STARTS_DOWNLOAD == ["install", "update"]);
    }

    // ------------ A Failed Queued Job ------------

    #[test]
    fn is_told_once_by_the_queue_when_the_job_reached_the_queue() {
        let mut stores = Stores::default();
        stores.queue.set_jobs(&[]);
        let watch = watch_queued_job(&mut stores, "genshin", STARTS_DOWNLOAD, Some(Box::new(|_, _| {})));
        let mut queued = stores.queue.set_jobs(&[job("genshin", "update", "queued", None)]).queued.len();
        queued += stores.queue.set_jobs(&[job("genshin", "update", "downloading", None)]).queued.len();
        queued += stores.queue.set_jobs(&[job("genshin", "update", "error", Some("Disk full."))]).queued.len();
        queue_notice(&mut stores, "genshin", "Disk full.");
        let taken = stores.queue.taken(watch);
        report_job_failure(
            &mut stores,
            "actions.failed.download",
            "genshin",
            Some("Download failed: Disk full."),
            taken,
        );
        stores.queue.stop(watch);
        assert_eq!(queued, 1);
        assert_eq!(errors(&stores).len(), 1);
        assert_eq!(errors(&stores)[0].title, "Genshin Impact update failed");
    }

    #[test]
    fn is_told_once_when_the_reply_arrives_before_the_queues_last_event() {
        let mut stores = Stores::default();
        report_job_failure(
            &mut stores,
            "actions.failed.moveGame",
            "genshin",
            Some("Move failed: Access denied."),
            false,
        );
        queue_notice(&mut stores, "genshin", "Access denied.");
        assert_eq!(errors(&stores).len(), 1);
    }

    #[test]
    fn is_told_by_the_reply_when_the_backend_refused_it_before_queueing() {
        let mut stores = Stores::default();
        let watch = watch_queued_job(&mut stores, "genshin", &["move"], Some(Box::new(|_, _| {})));
        let taken = stores.queue.stop(watch);
        report_job_failure(
            &mut stores,
            "actions.failed.moveGame",
            "genshin",
            Some("Close Genshin Impact first."),
            taken,
        );
        assert!(!taken);
        assert_eq!(errors(&stores).len(), 1);
        assert_eq!(errors(&stores)[0].text, "Close Genshin Impact first.");
    }

    #[test]
    fn does_not_take_a_job_of_that_kind_that_was_already_running_as_its_own() {
        let mut stores = Stores::default();
        stores.queue.set_jobs(&[job("genshin", "move", "downloading", None)]);
        let watch = watch_queued_job(&mut stores, "genshin", &["move"], None);
        stores.queue.set_jobs(&[job("genshin", "move", "downloading", None)]);
        stores.queue.set_jobs(&[job("genshin", "move", "moving", None)]);
        assert!(!stores.queue.taken(watch));
        stores.queue.stop(watch);
    }

    #[test]
    fn keeps_failures_of_different_games_apart() {
        let mut stores = Stores::default();
        report_job_failure(&mut stores, "actions.failed.download", "genshin", Some("Offline."), false);
        report_job_failure(&mut stores, "actions.failed.download", "hsr", Some("Server error."), false);
        assert_eq!(errors(&stores).len(), 2);
    }

    // ------------ Active Game ------------

    // ------------ Install Readers ------------

    #[test]
    fn content_packs_tell_a_failed_read_from_an_unsupported_game() {
        assert_eq!(content_packs(None), ContentPackList { supported: true, packs: Vec::new(), error: true });
        assert_eq!(
            content_packs(Some(&ContentPacks { supported: false, packs: Vec::new() })),
            ContentPackList { supported: false, packs: Vec::new(), error: false }
        );
        let pack = ContentPack { tag: "ja".to_string(), bytes: 3.0, selected: true, ..ContentPack::default() };
        let listed = content_packs(Some(&ContentPacks { supported: true, packs: vec![pack] }));
        assert_eq!((listed.packs.len(), listed.packs[0].selected, listed.error), (1, true, false));
    }

    #[test]
    fn the_install_preview_keeps_its_sizes_and_an_error_drops_it() {
        let read = install_preview(Ok(InstallPreview { download_bytes: Some(10.0), ..InstallPreview::default() }));
        assert_eq!(read.preview.map(|preview| preview.download_bytes), Some(Some(10.0)));
        let failed = install_preview(Err("Offline.".to_string()));
        assert_eq!(failed, InstallPreviewResult { preview: None, error: Some("Offline.".to_string()) });
        assert_eq!(install_preview(Err(String::new())).error, None);
    }

    #[test]
    fn a_located_install_needs_success_and_a_path() {
        let found = located(Ok(config::Picked::Chosen("D:/G".to_string())));
        assert_eq!((found.ok, found.path.as_deref()), (true, Some("D:/G")));
        let cancelled = located(Ok(config::Picked::Cancelled));
        assert_eq!((cancelled.ok, cancelled.cancelled, cancelled.error), (false, true, None));
        assert!(!located(Ok(config::Picked::Chosen(String::new()))).ok);
        let refused = located(Err("Invalid game path".to_string()));
        assert_eq!((refused.ok, refused.cancelled, refused.error.as_deref()), (false, false, Some("Invalid game path")));
    }
}
