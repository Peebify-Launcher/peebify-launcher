// ------------ Shader Bridge ------------
// The shader pre-compilation calls into the backend: each game's compile status, the compile queue and its controls,
// the live progress of the compile that is running, and how the check for shared shaders on peebify.net went.

use super::*;

use crate::backend::shaders::cloud::{self, CloudView};
use crate::backend::shaders::recorder::{Live, Recorded};
use crate::backend::shaders::status::{self, GameStatus, Overview};
use crate::backend::shaders::verdict::{Asked, WhyVars};
use crate::backend::shaders::{self as backend_shaders, gpu, jobs, ShaderProgress};

// ------------ Words ------------
// Every word the backend uses for a shader state, as the backend's own types.

pub(crate) use crate::backend::shaders::cache::CacheLoss as ShaderCacheVerdict;
pub(crate) use crate::backend::shaders::cloud::State as CloudState;
pub(crate) use crate::backend::shaders::gpu::{LimitMode as ShaderCacheMode, Vendor as ShaderVendor};
pub(crate) use crate::backend::shaders::jobs::{
    Code as ShaderFailureCode, Ended as ShaderOutcome, Kind as ShaderJobKind, Source as ShaderQueueSource,
    Wait as ShaderWaitingFor,
};
pub(crate) use crate::backend::shaders::recorder::{
    RecordBlock as ShaderRecordBlock, RecordedStatus as ShaderRecordedStatus, RecorderPhase as ShaderRecorderPhase,
    TraversalBlock as ShaderTraversalBlock,
};
pub(crate) use crate::backend::shaders::status::{
    Background as ShaderBackground, Coverage as ShaderCoverage, Unsupported as ShaderReason,
};
pub(crate) use crate::backend::shaders::verdict::{StatusCode as ShaderStatusCode, Why as ShaderWhy};
pub(crate) use crate::backend::shaders::ShownPhase as ShaderPhase;

// ------------ Jobs And The Queue ------------
// The compile or scan that is running, the queue's items and what it finished.

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ShaderJob {
    pub game_id: String,
    pub kind: ShaderJobKind,
    pub phase: ShaderPhase,
    pub done: f64,
    pub total: f64,
    pub rate: f64,
    pub eta: f64,
    pub prelaunch: bool,
    pub workers: Option<f64>,
    pub threads: Option<f64>,
    pub refused: Option<f64>,
    pub stalled_secs: Option<f64>,
    pub skipped: Option<f64>,
    pub exe_name: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ShaderQueueItem {
    pub game_id: String,
    pub kind: ShaderJobKind,
    pub then_compile: bool,
    pub source: ShaderQueueSource,
    pub running: bool,
    pub estimate_secs: Option<f64>,
    pub cache_bytes: Option<f64>,
    pub cache_estimate: Option<f64>,
    pub cache_growth: Option<f64>,
    pub cache_capped: bool,
    pub waiting_for: Option<ShaderWaitingFor>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ShaderFinishedItem {
    pub game_id: String,
    pub outcome: ShaderOutcome,
    pub code: Option<String>,
    pub kind: Option<ShaderJobKind>,
    pub source: Option<ShaderQueueSource>,
    pub prelaunch: bool,
    pub done: f64,
    pub total: f64,
    pub refused: f64,
    pub skipped: f64,
    pub at_ms: f64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ShaderQueueState {
    pub started: bool,
    pub paused: bool,
    pub head: Option<String>,
    pub items: Vec<ShaderQueueItem>,
    pub finished: Vec<ShaderFinishedItem>,
}

// ------------ Game Status ------------
// What the backend knows about one game's shaders: the verdict and why, the counts, the caches, the recorder and the
// shared shaders.

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ShaderRecorder {
    pub phase: ShaderRecorderPhase,
    pub hooked: bool,
    pub total: f64,
    pub new_shaders: f64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ShaderTraversalRun {
    pub active: bool,
    pub placed: f64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ShaderWhyVars {
    pub done: Option<f64>,
    pub total: Option<f64>,
    pub from: Option<String>,
    pub to: Option<String>,
    pub count: Option<f64>,
    pub refused: Option<f64>,
    pub items: Option<f64>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ShaderGameStatus {
    pub game_id: String,
    pub supported: bool,
    pub reason: Option<ShaderReason>,
    pub ready: bool,
    pub plan_stale: bool,
    pub status: ShaderStatusCode,
    pub why: Option<ShaderWhy>,
    pub why_vars: ShaderWhyVars,
    pub api: String,
    pub enabled: bool,
    pub mods_active: bool,
    pub shaders: f64,
    pub items: f64,
    pub pending: f64,
    pub compiled: f64,
    pub unsupported: f64,
    pub refused: Option<f64>,
    pub crashed: f64,
    pub recorded_only: bool,
    pub last_compile_ms: Option<f64>,
    pub estimate_secs: Option<f64>,
    pub job: Option<ShaderJob>,
    pub cache_bytes: Option<f64>,
    pub cache_on_disk: Option<f64>,
    pub windows_cache_bytes: Option<f64>,
    pub cache_estimate: Option<f64>,
    pub cache_verdict: Option<ShaderCacheVerdict>,
    pub coverage: ShaderCoverage,
    pub recordable: bool,
    pub record_block: Option<ShaderRecordBlock>,
    pub record_enabled: bool,
    pub record_again: bool,
    pub recorded: f64,
    pub recorder_missed: bool,
    pub traversal_block: Option<ShaderTraversalBlock>,
    pub traversal_enabled: bool,
    pub traversal_run: Option<ShaderTraversalRun>,
    pub shared: f64,
    pub recording_bytes: f64,
    pub recording_aside_bytes: f64,
    pub shared_bytes: f64,
    pub library_bytes: f64,
    pub recorder: Option<ShaderRecorder>,
}

// ------------ Overview ------------
// Every shader view in one read: the card, the driver's cache and its limit, the PC's memory, the queue, every game
// and the shared shaders.

#[derive(Clone, Debug, Default, PartialEq)]
pub struct CloudStatus {
    pub state: CloudState,
    pub retry_at_ms: Option<f64>,
    pub have: f64,
    pub uploading: bool,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ShaderCacheLimit {
    pub raw: f64,
    pub is_default: bool,
    pub bytes: Option<f64>,
    pub off: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ShaderGpu {
    pub vendor: ShaderVendor,
    pub name: String,
    pub driver_version: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ShaderCache {
    pub used_bytes: f64,
    pub link_missing: Option<String>,
    pub limit: Option<ShaderCacheLimit>,
    pub can_change: bool,
    pub fixed_cap_bytes: Option<f64>,
    pub cap_used_bytes: Option<f64>,
    pub game_cap_bytes: Option<f64>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ShaderMemory {
    pub ram_gb: f64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ShaderOverview {
    pub gpu: Option<ShaderGpu>,
    pub cache: ShaderCache,
    pub memory: ShaderMemory,
    pub queue: ShaderQueueState,
    pub games: Vec<ShaderGameStatus>,
    pub cloud: CloudStatus,
}

// ------------ Reading The Overview ------------
// The backend's overview as the page shows it, its counts and sizes as numbers.

// Reads a backend count as the page's number.
fn count(n: usize) -> f64 {
    n as f64
}

// Reads a backend byte count as the page's number.
fn bytes(count: Option<u64>) -> Option<f64> {
    count.map(|count| count as f64)
}

// Turns the reason's numbers into the ones the page fills in.
fn why_vars(vars: &WhyVars) -> ShaderWhyVars {
    ShaderWhyVars {
        done: vars.done.map(count),
        total: vars.total.map(count),
        from: vars.from.clone(),
        to: vars.to.clone(),
        count: vars.count.map(count),
        refused: vars.refused.map(count),
        items: vars.items.map(count),
    }
}

// Turns the live recorder status into the one the page shows.
fn recorder(live: &Live) -> ShaderRecorder {
    ShaderRecorder {
        phase: live.phase,
        hooked: live.hooked,
        total: count(live.total),
        new_shaders: count(live.new_shaders),
    }
}

// Turns one game's status into the row the page shows.
fn game_status(g: &GameStatus) -> ShaderGameStatus {
    ShaderGameStatus {
        game_id: g.game_id.clone(),
        supported: g.supported,
        reason: g.reason,
        ready: g.ready,
        plan_stale: g.plan_stale,
        status: g.status,
        why: g.why,
        why_vars: why_vars(&g.why_vars),
        api: g.api.clone(),
        enabled: g.enabled,
        mods_active: g.mods_active,
        shaders: count(g.shaders),
        items: count(g.items),
        pending: count(g.pending),
        compiled: count(g.compiled),
        unsupported: count(g.unsupported),
        refused: g.refused.map(count),
        crashed: count(g.crashed),
        recorded_only: g.recorded_only,
        last_compile_ms: g.last_compile_ms.map(|ms| ms as f64),
        estimate_secs: g.estimate_secs,
        job: g.job.as_ref().map(shader_progress),
        cache_bytes: bytes(g.cache_bytes),
        cache_on_disk: bytes(g.cache_on_disk),
        windows_cache_bytes: bytes(g.windows_cache_bytes),
        cache_estimate: bytes(g.cache_estimate),
        cache_verdict: g.cache_verdict,
        coverage: g.coverage,
        recordable: g.recordable,
        record_block: g.record_block,
        record_enabled: g.record_enabled,
        record_again: g.record_again,
        recorded: count(g.recorded),
        recorder_missed: g.recorder_missed,
        traversal_block: g.traversal_block,
        traversal_enabled: g.traversal_enabled,
        traversal_run: g.traversal_run.map(|run| ShaderTraversalRun { active: run.active, placed: run.placed as f64 }),
        shared: count(g.shared),
        recording_bytes: g.recording_bytes as f64,
        recording_aside_bytes: g.recording_aside_bytes as f64,
        shared_bytes: g.shared_bytes as f64,
        library_bytes: g.library_bytes as f64,
        recorder: g.recorder.as_ref().map(recorder),
    }
}

// Turns the backend's overview into the one every shader view reads.
pub fn shader_overview(o: &Overview) -> ShaderOverview {
    let limit = o.cache.limit.map(|limit| ShaderCacheLimit {
        raw: f64::from(limit.raw),
        is_default: limit.is_default,
        bytes: bytes(limit.bytes()),
        off: limit.off(),
    });
    ShaderOverview {
        gpu: o.gpu.as_ref().map(|gpu| ShaderGpu {
            vendor: gpu.vendor,
            name: gpu.name.clone(),
            driver_version: gpu.driver_version.clone(),
        }),
        cache: ShaderCache {
            used_bytes: o.cache.used_bytes as f64,
            link_missing: o.cache.link_missing.clone(),
            limit,
            can_change: o.cache.can_change,
            fixed_cap_bytes: bytes(o.cache.fixed_cap_bytes),
            cap_used_bytes: bytes(o.cache.cap_used_bytes),
            game_cap_bytes: bytes(o.cache.game_cap_bytes),
        },
        memory: ShaderMemory { ram_gb: o.ram_gb },
        queue: shader_queue(&o.queue),
        games: o.games.iter().map(game_status).collect(),
        cloud: cloud_status(&o.cloud),
    }
}

// ------------ Calls ------------
// Reading the overview, the cache limit, compiling, and the queue's controls.

// Reads the shader overview quietly, asking the backend to measure afresh when told to, or nothing.
pub fn get_shader_overview(
    cx: &mut Cx<'_>,
    fresh: bool,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<ShaderOverview>) + 'static,
) {
    let task = move |app: App| async move { status::overview(&app, fresh).await };
    ask(cx, "shaders-overview", task, move |cx, screens, overview| {
        then(cx, screens, overview.ok().map(|overview| shader_overview(&overview)));
    });
}

// Sets the driver's shader cache limit and hands back the failure text when it did not take.
pub fn set_shader_cache_limit(
    cx: &mut Cx<'_>,
    mode: ShaderCacheMode,
    gigabytes: Option<f64>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Result<(), String>) + 'static,
) {
    let task = move |_: App| gpu::set_cache_limit(mode, gigabytes);
    ask(cx, "shaders-set-cache-limit", task, move |cx, screens, set| {
        let worded = |error: String| if error.is_empty() { t("actions.failed.setShaderCacheLimit") } else { error };
        then(cx, screens, set.map_err(worded));
    });
}

// Starts compiling the given games right away and hands back whether the backend took it.
pub fn compile_shaders(
    cx: &mut Cx<'_>,
    game_ids: Vec<String>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static,
) {
    let task = move |app: App| async move { backend_shaders::compile_games(&app, game_ids).await };
    act(cx, "shaders-compile", Some("actions.failed.compileShaders"), task, move |cx, screens, done| {
        then(cx, screens, done.is_ok());
    });
}

// Runs a queue-adding task and hands back how many games were added, or nothing when it failed.
fn added<F>(
    cx: &mut Cx<'_>,
    label: &'static str,
    task: impl FnOnce(App) -> F + Send + 'static,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<f64>) + 'static,
) where
    F: std::future::Future<Output = Result<usize, String>> + Send + 'static,
{
    act(cx, label, Some("actions.failed.queueShaders"), task, move |cx, screens, added| {
        then(cx, screens, added.ok().map(count));
    });
}

// Runs a shader task, telling about a failure under the label, and hands back whether it worked.
fn done<F>(
    cx: &mut Cx<'_>,
    channel: &'static str,
    label: Option<&'static str>,
    task: impl FnOnce(App) -> F + Send + 'static,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static,
) where
    F: std::future::Future<Output = Result<(), String>> + Send + 'static,
{
    act(cx, channel, label, task, move |cx, screens, done| then(cx, screens, done.is_ok()));
}

// Adds the given games to the compile queue and hands back how many were added.
pub fn add_to_shader_queue(
    cx: &mut Cx<'_>,
    game_ids: Vec<String>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<f64>) + 'static,
) {
    added(cx, "shaders-queue-add", move |app: App| async move { jobs::add(&app, game_ids).await }, then);
}

// Adds every game ready to compile to the queue and hands back how many were added.
pub fn add_ready_shaders(cx: &mut Cx<'_>, then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<f64>) + 'static) {
    added(cx, "shaders-queue-add-ready", |app: App| async move { jobs::add_ready(&app).await }, then);
}

// Takes a game out of the compile queue and hands back whether it worked.
pub fn remove_from_shader_queue(
    cx: &mut Cx<'_>,
    game_id: &str,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static,
) {
    let game_id = game_id.to_string();
    let task = move |app: App| async move { jobs::remove(&app, game_id).await };
    done(cx, "shaders-queue-remove", Some("actions.failed.queueShaders"), task, then);
}

// Sets the compile queue's order to the given games and hands back whether it worked.
pub fn order_shader_queue(
    cx: &mut Cx<'_>,
    game_ids: Vec<String>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static,
) {
    let task = move |app: App| async move { jobs::order(&app, game_ids).await };
    done(cx, "shaders-queue-order", Some("actions.failed.queueShaders"), task, then);
}

// Starts the compile queue and hands back whether the backend took it.
pub fn start_shader_queue(cx: &mut Cx<'_>, then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static) {
    let task = |app: App| async move { jobs::start(&app).await };
    done(cx, "shaders-queue-start", Some("actions.failed.compileShaders"), task, then);
}

// Pauses or resumes the compile queue and hands back whether it worked.
pub fn pause_shader_queue(cx: &mut Cx<'_>, paused: bool, then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static) {
    let task = move |app: App| async move { jobs::pause(&app, paused).await };
    done(cx, "shaders-queue-pause", Some("actions.failed.queueShaders"), task, then);
}

// Clears the given games from the compile queue, or the whole queue when none are given.
pub fn clear_shader_queue(
    cx: &mut Cx<'_>,
    game_ids: Option<Vec<String>>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static,
) {
    let task = move |app: App| async move { jobs::clear(&app, game_ids).await };
    done(cx, "shaders-queue-clear", Some("actions.failed.queueShaders"), task, then);
}

// Skips the compile a game is running, quietly, and hands back whether it worked.
pub fn skip_shaders(cx: &mut Cx<'_>, game_id: &str, then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static) {
    let game_id = game_id.to_string();
    let task = move |app: App| async move { backend_shaders::skip(&app, game_id).await };
    done(cx, "shaders-skip", None, task, then);
}

// Clears a game's compiled shaders and hands back whether it worked.
pub fn clear_shaders(cx: &mut Cx<'_>, game_id: &str, then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static) {
    let game_id = game_id.to_string();
    let task = move |app: App| async move { backend_shaders::clear(&app, game_id).await };
    done(cx, "shaders-clear", Some("actions.failed.clearShaders"), task, then);
}

// Deletes a game's shader recording and hands back whether it worked.
pub fn delete_shader_recording(
    cx: &mut Cx<'_>,
    game_id: &str,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static,
) {
    let game_id = game_id.to_string();
    let task = move |app: App| async move { backend_shaders::delete_recording(&app, game_id).await };
    done(cx, "shaders-delete-recording", Some("actions.failed.deleteShaderRecording"), task, then);
}

// Asks the backend to check for shared shaders now, quietly, and hands back whether it worked.
pub fn sync_shared_shaders(cx: &mut Cx<'_>, then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static) {
    let task = |_: App| async move {
        cloud::sync_now();
        Ok(())
    };
    done(cx, "shaders-cloud-sync", None, task, then);
}

// ------------ Events ------------
// Each shader event's backend data as the page reads it.

// Turns the shared shaders check status into the one the page shows.
pub fn cloud_status(v: &CloudView) -> CloudStatus {
    CloudStatus {
        state: v.state,
        retry_at_ms: v.retry_at_ms.map(|ms| ms as f64),
        have: v.have as f64,
        uploading: v.uploading,
        error: v.error.clone(),
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ShaderHeld {
    pub game_id: String,
    pub bytes: f64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ShaderAsk {
    pub game_ids: Vec<String>,
    pub held: Vec<ShaderHeld>,
}

// Turns which games the backend asks about, and the cache bytes each holds, into the page's ask.
pub fn shader_ask(a: &Asked) -> ShaderAsk {
    let held = |(game_id, bytes): &(String, u64)| ShaderHeld { game_id: game_id.clone(), bytes: *bytes as f64 };
    ShaderAsk { game_ids: a.game_ids.clone(), held: a.held.iter().map(held).collect() }
}

// Turns one finished job into the item the page lists.
fn finished_item(item: &jobs::Finished) -> ShaderFinishedItem {
    ShaderFinishedItem {
        game_id: item.game_id.clone(),
        outcome: item.ended,
        code: item.code.clone(),
        kind: item.kind,
        source: item.source,
        prelaunch: item.prelaunch,
        done: count(item.done),
        total: count(item.total),
        refused: count(item.refused),
        skipped: count(item.skipped),
        at_ms: item.at_ms as f64,
    }
}

// Turns the backend's compile queue into the queue the page shows.
pub fn shader_queue(queue: &jobs::QueueView) -> ShaderQueueState {
    let item = |item: &jobs::ItemView| ShaderQueueItem {
        game_id: item.game_id.clone(),
        kind: item.kind,
        then_compile: item.then_compile,
        source: item.source,
        running: item.running,
        estimate_secs: item.estimate_secs,
        cache_bytes: bytes(item.cache_bytes),
        cache_estimate: bytes(item.cache_estimate),
        cache_growth: bytes(item.cache_growth),
        cache_capped: item.cache_capped,
        waiting_for: item.waiting_for,
    };
    ShaderQueueState {
        started: queue.started,
        paused: queue.paused,
        head: queue.head.clone(),
        items: queue.items.iter().map(item).collect(),
        finished: queue.finished.iter().map(finished_item).collect(),
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ShaderRecorded {
    pub game_id: String,
    pub added: f64,
    pub total: f64,
    pub attached: bool,
    pub error: Option<String>,
    pub status: ShaderRecordedStatus,
    pub api: Option<String>,
    pub before_recorder: f64,
}

// Turns what a recorded session added into what the page tells.
pub fn shader_recorded(r: &Recorded) -> ShaderRecorded {
    ShaderRecorded {
        game_id: r.game_id.clone(),
        added: r.added as f64,
        total: r.total as f64,
        attached: r.attached,
        error: r.error.clone(),
        status: r.status,
        api: r.api.map(str::to_string),
        before_recorder: r.before_recorder as f64,
    }
}

// Turns the backend's progress of a game's job into the job the page shows, a rate or time that is not a number as 0.
pub fn shader_progress(p: &ShaderProgress) -> ShaderJob {
    let finite = |n: f64| if n.is_finite() { n } else { 0.0 };
    ShaderJob {
        game_id: p.game_id.clone(),
        kind: p.kind,
        phase: p.phase,
        done: count(p.done),
        total: count(p.total),
        rate: finite(p.rate),
        eta: finite(p.eta),
        prelaunch: p.prelaunch,
        workers: p.workers.map(count),
        threads: p.threads.map(count),
        refused: p.refused.map(count),
        stalled_secs: p.stalled_secs.map(|secs| secs as f64),
        skipped: p.skipped.map(count),
        exe_name: p.exe_name.clone().unwrap_or_default(),
    }
}
