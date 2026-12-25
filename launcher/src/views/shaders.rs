// ------------ Shaders ------------
// The shader views Settings, Games plants: the compile queue above the library, a game's Shaders group, its Clear
// row in the Danger zone and the Shader options dialog, with the library's marks and the reads that keep them fresh.

use std::hash::{BuildHasher, BuildHasherDefault, DefaultHasher};
use std::rc::Rc;
use std::time::Duration;

use peebify_ui::event::{Access, Cursor, Event, Focus, Hit, Input, Live, Phase, Role, Value};
use peebify_ui::image::{ImageLook, Source};
use peebify_ui::look::{
    Align, Border, BoxLook, Clip, Content, Corners, Dim, Direction, Display, Edges, Fill, Position, Sides, Style,
};
use peebify_ui::motion::{reduced, Timed};
use peebify_ui::runs::{Run, Trim};
use peebify_ui::scene::{NodeId, Property, Scene};
use peebify_ui::scroll;
use peebify_ui::text::{LineHeight, TextLook};
use peebify_ui::{access, focus, Color, Rect};
use serde_json::json;

use crate::views::app::Cx;
use crate::views::assets::{
    css, css_curve, fade, icon_fallback, icon_src_for, key_target, shift_for, Lifting, Reorder, ACTIVITY,
    ALERT_TRIANGLE, ARROW_UP_TO_LINE, CHEVRON_DOWN, CIRCLE_DOT, EASE_OUT, EASE_OUT_SOFT, GRIP_VERTICAL, LIFT_SCALE,
    LIST_CHECKS, PAUSE, PLAY, REFRESH_CW, SETTLE_MS, SHIFT_MS, SLIDERS_HORIZONTAL, SOLID_FADE_MS, X, ZAP,
};
use crate::views::data::{default_value, GameId};
use crate::views::ipc::{
    add_ready_shaders, add_to_shader_queue, clear_shader_queue, clear_shaders, delete_shader_recording,
    get_shader_overview, order_shader_queue, pause_shader_queue, remove_from_shader_queue, set_config_value,
    set_shader_cache_limit, start_shader_queue, sync_shared_shaders, ShaderBackground, ShaderGameStatus, ShaderGpu,
    ShaderJob, ShaderJobKind, ShaderOverview, ShaderPhase, ShaderQueueItem, ShaderQueueState, ShaderRecordBlock,
    ShaderRecorderPhase, ShaderTraversalBlock, ShaderVendor, ShaderWaitingFor,
};
use crate::views::layout::TILE_FILL;
use crate::views::menus::{
    Fold, Hint, HintProps, IconButton, IconButtonProps, IconLook, Placement, Select, SelectProps, WRAPPED,
};
use crate::views::settings_games::{CardRow, Control as RowControl, Picked};
use crate::views::shader_data::{
    addable_games, background_mode_of, cache_limit_bytes, cache_limit_matches, cache_note_key, cache_size_options,
    cache_size_request, cache_size_value, cache_slices, cache_warning, can_compile, can_raise_limit, cloud_line,
    fmt_count, fmt_percent, fmt_secs, head_progress, limit_text, mods_note, offers_check_now, ordered_queue,
    per_game_text, percent_of, queue_cache_warning, queue_entry, queue_head, queue_waiting, record_consent_key,
    record_limit_reached, record_limit_text, recorder_busy, recorder_starting, reordered_ids, row_counts,
    shader_game_name, shader_row_status, shader_sources, share_upload_key, shares_download, shows_recording_card,
    shows_traversal_card, unplanned_in_queue, waits_to_start, with_game_memory, CacheWarning, HeadProgress,
    QueueCacheWarning, ShaderQueueEntry, ShaderTone, BACKGROUND_MODES, BEFORE_LAUNCH_MODES,
};
use crate::views::store::{master, open_confirm, Changed, Confirm, ShaderStore};
use crate::views::text::{fmt_bytes, now_ms, t, tv, Arg};
use crate::views::widgets::{
    activated, flow, ink_to, label, lit, plain_box, plain_text, plant_icon, plate, pressable, pulse, ActionButton,
    BoxProps, ButtonProps, CardProps, GroupBox, Icon, Ink, Modal, ModalOut, ModalProps, SettingCard, Shimmer, Size,
    Toggle, ToggleProps, Variant,
};
use crate::views::{
    black, pill, store, text, white, ACCENT_A, AMBER_300, BLUE_300, DANGER_SOFT, EMERALD_300, JOB_ICON, RADIUS_TILE,
    RADIUS_UI, RED_300, WARNING,
};

// ------------ Game Shaders ------------
// The part Settings, Games plants into three slots: the queue above the library, the Shaders group between
// Maintenance and Launch options, and the Clear row in the Danger zone. It reads the overview while it shows.

const BUSY_POLL_MS: u64 = 5000;
const RECORDING_POLL_MS: u64 = 15_000;
const IDLE_POLL_MS: u64 = 30_000;
const EVENT_REFRESH_MS: u64 = 250;
const RECORD_LIMIT_MB: f64 = 1024.0;
const SCROLL_MARGIN: f32 = 16.0;
const SECTION_GAP: f32 = 28.0;

// Returns the stores used by the compile queue, which is shared across game selections.
fn queue_reads() -> Changed {
    Changed::SHADERS | Changed::SETTINGS | Changed::CUSTOMIZATION | Changed::LANGUAGE | Changed::NOW
}

// Returns the store changes the shader views redraw on.
pub fn reads() -> Changed {
    queue_reads() | Changed::SESSION | Changed::GAMES
}

pub struct ShaderSlots {
    pub queue: NodeId,
    pub group: NodeId,
    pub clear: NodeId,
}

pub struct GameShaders {
    queue: QueueGroup,
    group: ShadersGroup,
    clear: CardRow,
    sheet: Option<OptionsSheet>,
    gone: Vec<OptionsSheet>,
    poll: u64,
    poll_timer: Option<u32>,
    event_timer: Option<u32>,
    seen: (u64, u64),
    reveal: bool,
}

enum Ask {
    Took,
    Options,
}

impl GameShaders {
    // Plants the queue, the Shaders group and the Clear row in their slots and starts reading the overview.
    pub fn plant(cx: &mut Cx, slots: ShaderSlots) -> GameShaders {
        cx.ui.slot::<Fetch>().failed = false;
        let seen = (cx.stores.shaders.queue_rev, live_key(&cx.stores.shaders));
        let poll = poll_ms(&cx.stores.shaders);
        let reveal = cx.stores.session.shaders_game.take().is_some();
        let queue = QueueGroup::plant(cx, slots.queue);
        let group = ShadersGroup::plant(cx, slots.group);
        let clear = CardRow::plant(cx, slots.clear);
        let mut part = GameShaders {
            queue,
            group,
            clear,
            sheet: None,
            gone: Vec::new(),
            poll,
            poll_timer: None,
            event_timer: None,
            seen,
            reveal,
        };
        part.queue.update(cx);
        part.redraw(cx);
        text::watch_now(cx.ui);
        refresh(cx, false, |_, _| {});
        part.poll_timer = Some(cx.timer(Duration::from_millis(poll)));
        part
    }

    // Updates the affected views and reschedules reads when the poll rate or the jobs change.
    pub fn update(&mut self, cx: &mut Cx, changed: Changed) {
        if !changed.meets(reads()) {
            return;
        }
        if cx.stores.session.shaders_game.take().is_some() {
            self.reveal = true;
        }
        if changed.meets(queue_reads()) {
            self.queue.update(cx);
        }
        self.redraw(cx);
        if !changed.meets(Changed::SHADERS) {
            return;
        }
        let poll = poll_ms(&cx.stores.shaders);
        if poll != self.poll {
            self.poll = poll;
            refresh(cx, false, |_, _| {});
            self.poll_timer = Some(cx.timer(Duration::from_millis(poll)));
        }
        let seen = (cx.stores.shaders.queue_rev, live_key(&cx.stores.shaders));
        if seen != self.seen {
            self.seen = seen;
            self.event_timer = Some(cx.timer(Duration::from_millis(EVENT_REFRESH_MS)));
        }
    }

    // Redraws the selected game's group, Clear row and open dialog.
    fn redraw(&mut self, cx: &mut Cx) {
        self.group.update(cx);
        self.update_clear(cx);
        if let Some(sheet) = self.sheet.as_mut() {
            sheet.update(cx);
        }
        if self.reveal {
            self.bring_up(cx);
        }
    }

    // Shows the Clear row for a game Peebify compiled shaders for, or takes it away.
    fn update_clear(&mut self, cx: &mut Cx) {
        let id = cx.stores.session.settings_game.as_str().to_string();
        let compiled = shown_game(cx, &id).filter(|game| game.compiled > 0.0);
        let row = compiled.map(|game| {
            let name = shader_game_name(&game.game_id);
            let card = CardProps {
                title: t("shaders.row.clearTitle"),
                description: Some(t("shaders.row.clearDescription")),
                icon: glyph(ZAP, 18.0),
                ..CardProps::default()
            };
            let aria = Some(tv("shaders.row.clearFor", &[game_arg(&name)]));
            let props = ButtonProps { label: t("shaders.row.clear"), aria, ..ButtonProps::default() };
            (card, vec![RowControl::Button { id: "clear", props, tip: None }])
        });
        self.clear.set(cx, row);
    }

    // Scrolls the settings page so the Shaders group sits under its top, once layout has placed the group.
    fn bring_up(&mut self, cx: &mut Cx) {
        let node = self.group.node;
        let Some(scene) = cx.scene() else {
            return;
        };
        let Some(viewport) = scroll::nearest(scene, node) else {
            return;
        };
        let (Some(anchor), Some(frame)) = (scene.bounds(node), scene.bounds(viewport)) else {
            return;
        };
        if anchor.h <= 0.0 {
            return;
        }
        let offset = scroll::offset(scene, viewport) + anchor.y - frame.y - SCROLL_MARGIN;
        scroll::scroll_to(scene, viewport, offset.max(0.0), true);
        self.reveal = false;
    }

    // Opens the Shader options dialog, closing one still open first.
    fn open_options(&mut self, cx: &mut Cx) {
        self.close_options(cx);
        self.sheet = OptionsSheet::open(cx);
    }

    // Starts closing the dialog, keeping it until its exit has played.
    fn close_options(&mut self, cx: &mut Cx) {
        if let Some(mut sheet) = self.sheet.take() {
            sheet.modal.close(cx);
            self.gone.push(sheet);
        }
    }

    // Handles the read timers, the dialog and the three views, telling whether any took the event.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        match event {
            Event::Timer(id) if self.poll_timer == Some(*id) => {
                if !cx.stores.ui.power_save {
                    refresh(cx, false, |_, _| {});
                }
                self.poll_timer = Some(cx.timer(Duration::from_millis(self.poll)));
                return true;
            }
            Event::Timer(id) if self.event_timer == Some(*id) => {
                self.event_timer = None;
                refresh(cx, false, |_, _| {});
                return true;
            }
            Event::Sized { node, .. } if *node == self.group.node && self.reveal => self.bring_up(cx),
            _ => {}
        }
        if expire(cx, event) {
            return true;
        }
        if let Some(at) = self.gone.iter_mut().position(|sheet| sheet.modal.event(cx, event) == Some(ModalOut::Gone)) {
            self.gone.remove(at).remove_parts(cx);
            return true;
        }
        if let Some(sheet) = self.sheet.as_mut() {
            match sheet.event(cx, event) {
                Some(SheetOut::Close) => {
                    self.close_options(cx);
                    return true;
                }
                Some(SheetOut::Took) => return true,
                None => {}
            }
        }
        let asked = self.queue.event(cx, event).or_else(|| self.group.event(cx, event));
        match asked {
            Some(Ask::Options) => {
                self.open_options(cx);
                return true;
            }
            Some(Ask::Took) => return true,
            None => {}
        }
        if let Some(Picked::Pressed("clear")) = self.clear.event(cx, event) {
            let id = cx.stores.session.settings_game.as_str().to_string();
            clear(cx, &id);
            return true;
        }
        false
    }

    // Stops watching the clock and removes the views and any dialog.
    pub fn remove(mut self, cx: &mut Cx) {
        text::unwatch_now(cx.ui);
        if let Some(sheet) = self.sheet.take() {
            sheet.remove(cx);
        }
        for sheet in std::mem::take(&mut self.gone) {
            sheet.remove(cx);
        }
        self.clear.remove(cx);
        self.group.remove(cx);
        self.queue.remove(cx);
    }
}

// Gives the shown game's shader status while the graphics card can compile, or nothing.
fn shown_game(cx: &Cx, game_id: &str) -> Option<ShaderGameStatus> {
    let overview = cx.stores.shaders.overview.as_ref().filter(|overview| usable(overview.gpu.as_ref()))?;
    overview.games.iter().find(|game| game.game_id == game_id).cloned()
}

// ------------ Library Marks ------------
// The zap beside a game in the library: compiling (pulsing, amber while held), in the queue, or a status that needs a
// look. Nothing while shaders are off, nor for a game not compiled yet, up to date or turned off.

const QUIET: [&str; 3] = ["shaders.status.notCompiled", "shaders.status.compiled", "shaders.status.off"];

#[derive(Clone, Debug, PartialEq)]
pub struct ShaderMark {
    pub color: Color,
    pub pulsing: bool,
    pub tip: String,
}

// Gives the mark a game's library row shows, or none.
pub fn library_mark(cx: &Cx, game_id: &str) -> Option<ShaderMark> {
    if !master(&cx.stores.settings.values) {
        return None;
    }
    let overview = cx.stores.shaders.overview.as_ref().filter(|overview| usable(overview.gpu.as_ref()))?;
    let game = overview.games.iter().find(|game| game.game_id == game_id)?;
    mark_of(&words_for(cx, game))
}

// Works out the mark from a game's words.
pub fn mark_of(words: &GameWords) -> Option<ShaderMark> {
    if words.working {
        let held = words.tone == ShaderTone::Warn;
        let color = tone(if held { ShaderTone::Warn } else { ShaderTone::Busy }).dot;
        return Some(ShaderMark { color, pulsing: !held, tip: words.label.clone() });
    }
    if words.queued.is_some() {
        return Some(ShaderMark { color: white(0.55), pulsing: false, tip: t("shaders.library.inQueue") });
    }
    if QUIET.contains(&words.status) {
        return None;
    }
    matches!(words.tone, ShaderTone::Warn | ShaderTone::Bad).then(|| ShaderMark {
        color: tone(words.tone).dot,
        pulsing: false,
        tip: words.label.clone(),
    })
}

// ------------ Keeping Fresh ------------
// How often the overview is read: every 5 s while something compiles, scans or the recorder starts, 15 s while a
// recorder runs, else 30 s. A queue event that adds, drops or finishes a game, or a phase change, reads it in 250 ms.

// Returns how often to read the overview, shorter while work or a recorder runs.
pub fn poll_ms(store: &ShaderStore) -> u64 {
    let working = store.jobs.values().any(|job| matches!(job.phase, ShaderPhase::Compiling | ShaderPhase::Scanning));
    let running = store.queue.items.iter().any(|item| item.running);
    let games = store.overview.as_ref().map_or(&[][..], |overview| &overview.games[..]);
    if working || running || games.iter().any(recorder_starting) {
        BUSY_POLL_MS
    } else if games.iter().any(|game| game.recorder.as_ref().is_some_and(|r| r.phase != ShaderRecorderPhase::Failed)) {
        RECORDING_POLL_MS
    } else {
        IDLE_POLL_MS
    }
}

// Builds a key of every job and its phase that ignores their order, so a phase change can be noticed.
pub fn live_key(store: &ShaderStore) -> u64 {
    let hasher = BuildHasherDefault::<DefaultHasher>::default();
    store.jobs.values().fold(0, |key, job| key.wrapping_add(hasher.hash_one((&job.game_id, job.phase))))
}

// Tells whether the graphics card is from a vendor that can compile shaders.
pub fn usable(gpu: Option<&ShaderGpu>) -> bool {
    gpu.is_some_and(|gpu| matches!(gpu.vendor, ShaderVendor::Nvidia | ShaderVendor::Amd | ShaderVendor::Intel))
}

// Words the card line with the GPU name and its driver, or unknown driver when empty.
fn gpu_words(name: &str, driver: &str) -> String {
    let version = if driver.is_empty() { t("shaders.page.driverUnknown") } else { driver.to_string() };
    tv("shaders.page.gpu", &[("gpu", Arg::Text(name.to_string())), ("version", Arg::Text(version))])
}

// ------------ A Game's Words ------------
// What a game's status says from its status, live job and queue place: the label (its place while queued), the short
// reason and note, the full story for the tooltip, the dot, and what it can do.

pub struct StatusContext {
    pub master: bool,
    pub before_launch: String,
    pub vendor: Option<ShaderVendor>,
    pub sharing: bool,
    pub driver: String,
}

impl StatusContext {
    // Gathers what every game's status reads: the master switch, launch rule, GPU vendor, sharing and driver.
    pub fn of(cx: &Cx) -> StatusContext {
        let gpu = cx.stores.shaders.overview.as_ref().and_then(|overview| overview.gpu.as_ref());
        StatusContext {
            master: master(&cx.stores.settings.values),
            before_launch: cx.stores.settings.values.get("shaderBeforeLaunch").cloned().unwrap_or_default(),
            vendor: gpu.map(|gpu| gpu.vendor),
            sharing: shares_download(&cx.stores.settings.values),
            driver: gpu
                .map(|gpu| gpu.driver_version.clone())
                .filter(|version| !version.is_empty())
                .unwrap_or_else(|| t("shaders.page.driverUnknown")),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct GameWords {
    pub status: &'static str,
    pub name: String,
    pub label: String,
    pub detail: String,
    pub note: String,
    pub tip: String,
    pub tone: ShaderTone,
    pub dot: Color,
    pub pulsing: bool,
    pub working: bool,
    pub percent: f64,
    pub can_compile: bool,
    pub queued: Option<usize>,
}

// Gives a game's place among the waiting games, counting from one, or nothing when it is not waiting.
pub fn waiting_place(queue: &ShaderQueueState, game_id: &str) -> Option<usize> {
    queue_waiting(queue).iter().position(|item| item.game_id == game_id).map(|at| at + 1)
}

// Works out a game's label, reason, note, tooltip, dot and meter from its status, job and queue place.
pub fn game_words(
    game: &ShaderGameStatus,
    job: Option<&ShaderJob>,
    entry: Option<ShaderQueueEntry>,
    place: Option<usize>,
    cx: &StatusContext,
) -> GameWords {
    let name = shader_game_name(&game.game_id);
    let live = job.or(game.job.as_ref());
    let status = shader_row_status(game, job, cx.master, entry.as_ref(), &cx.before_launch, cx.vendor, cx.sharing);
    let working = live.is_some_and(|job| {
        matches!(
            job.phase,
            ShaderPhase::Compiling | ShaderPhase::Scanning | ShaderPhase::Finishing | ShaderPhase::Handing
        )
    });
    let queued = entry.filter(|entry| entry.kind == ShaderJobKind::Compile && !entry.running).and(place);
    let count = status.count.unwrap_or(0.0);
    let vars = [
        ("percent", Arg::Number(status.percent.unwrap_or(0.0))),
        ("count", Arg::Number(count)),
        ("n", Arg::Text(num(count))),
    ];
    let label = match queued {
        Some(position) if status.label == "shaders.status.inQueue" => {
            tv("shaders.row.inQueueAt", &[("position", Arg::Number(position as f64))])
        }
        _ => tv(status.label, &vars),
    };
    let mut args = vec![
        ("count", Arg::Number(count)),
        ("n", Arg::Text(num(count))),
        ("total", Arg::Text(num(status.total.unwrap_or(0.0)))),
        ("driver", Arg::Text(cx.driver.clone())),
    ];
    args.extend(status.vars.iter().cloned());
    let why = status.detail.map(|key| tv(key, &args)).unwrap_or_default();
    let eta = status.eta_secs.filter(|secs| *secs > 0.0).map(fmt_secs).unwrap_or_default();
    let extra: Vec<String> = [
        (working && !eta.is_empty() && !status.stalled)
            .then(|| tv("shaders.queue.left", &[("time", Arg::Text(eta.clone()))])),
        (!working && !eta.is_empty()).then(|| tv("shaders.status.estimate", &[("time", Arg::Text(eta.clone()))])),
        status.workers.zip(status.threads).filter(|(w, n)| *w != 0.0 && *n != 0.0).map(|(workers, threads)| {
            tv("shaders.queue.memoryLimit", &[("n", Arg::Text(num(workers))), ("max", Arg::Text(num(threads)))])
        }),
    ]
    .into_iter()
    .flatten()
    .collect();
    let long = status.long.map(|key| tv(key, &args)).unwrap_or_else(|| why.clone());
    let note = status.note.map(t).unwrap_or_default();
    let joined = |parts: Vec<String>| parts.into_iter().filter(|part| !part.is_empty()).collect::<Vec<_>>().join(" · ");
    let mut told = vec![label.clone(), long];
    told.extend(extra.iter().cloned());
    told.extend([note.clone()].into_iter().chain(mods_note(game).map(t)));
    let tip = joined(told);
    let detail = joined(std::iter::once(why).chain(extra).collect());
    let percent = if working { status.percent.unwrap_or(0.0) } else { percent_of_counts(game, live) };
    let dot = if queued.is_some() { WARNING } else { tone(status.tone).dot };
    GameWords {
        status: status.label,
        name,
        label,
        detail,
        note,
        tip,
        tone: status.tone,
        dot,
        pulsing: working || recorder_busy(game),
        working,
        percent,
        can_compile: can_compile(game, cx.master),
        queued,
    }
}

// Gives how much of a game is compiled as a percent of what its card can build.
fn percent_of_counts(game: &ShaderGameStatus, job: Option<&ShaderJob>) -> f64 {
    let counts = row_counts(game, job);
    percent_of(counts.done, counts.total)
}

// Works out a game's words from the stores' current status, job and queue.
pub fn words_for(cx: &Cx, game: &ShaderGameStatus) -> GameWords {
    let context = StatusContext::of(cx);
    let queue = &cx.stores.shaders.queue;
    let entry = queue_entry(queue, &game.game_id);
    let place = waiting_place(queue, &game.game_id);
    game_words(game, cx.stores.shaders.jobs.get(&game.game_id), entry, place, &context)
}

// ------------ A Game's Facts ------------
// The Shaders facts line (how many, from where, what they take on disk), and the recording and traversal rows' lines.

// Builds the count arguments for a translated count line.
fn counted(n: f64) -> [(&'static str, Arg); 2] {
    [("count", Arg::Number(n)), ("n", Arg::Text(num(n)))]
}

// Words where a game's shaders came from and what they take on disk, with the length of the leading total.
pub fn sources_text(game: &ShaderGameStatus) -> Option<(String, usize)> {
    let sources = shader_sources(game);
    if sources.total <= 0.0 {
        return None;
    }
    let total = num(sources.total);
    let vars = [
        ("files", Arg::Text(num(sources.files))),
        ("recorded", Arg::Text(num(sources.recorded))),
        ("shared", Arg::Text(num(sources.shared))),
    ];
    let disk = game.recording_bytes + game.shared_bytes + game.library_bytes;
    let on_disk = (disk > 0.0).then(|| tv("shaders.games.onDisk", &[("size", Arg::Text(fmt_bytes(disk)))]));
    let parts = [Some(total.clone()), Some(tv("shaders.games.sourcesLine", &vars)), on_disk];
    Some((parts.into_iter().flatten().collect::<Vec<_>>().join(" · "), total.len()))
}

// Returns the wording key for why recording is blocked, naming Vulkan when the card can't compile it yet.
fn record_block_key(game: &ShaderGameStatus) -> Option<String> {
    let key = match game.record_block? {
        ShaderRecordBlock::Gpu if game.api == "vulkan" => "shaders.record.block.gpuVulkan",
        ShaderRecordBlock::Gpu => "shaders.record.block.gpu",
        ShaderRecordBlock::NotDirectX => "shaders.record.block.notDirectX",
        ShaderRecordBlock::Protected => "shaders.record.block.protected",
    };
    Some(key.to_string())
}

// Gives the recording row's line from the recorder's state, a block, a lost opt-in, the size limit or what is saved.
pub fn record_line(game: &ShaderGameStatus, name: &str, limit_mb: f64) -> String {
    let named = [game_arg(name)];
    match game.recorder.as_ref().map(|recorder| (recorder, recorder.phase)) {
        Some((recorder, ShaderRecorderPhase::Recording)) => {
            return tv("shaders.record.live", &counted(recorder.new_shaders))
        }
        Some((
            _,
            phase @ (ShaderRecorderPhase::Waiting | ShaderRecorderPhase::Attaching | ShaderRecorderPhase::Attached),
        )) => {
            let key = match phase {
                ShaderRecorderPhase::Attaching => "shaders.record.phase.attaching",
                ShaderRecorderPhase::Attached => "shaders.record.phase.attached",
                _ => "shaders.record.phase.waiting",
            };
            return tv(key, &named);
        }
        Some((_, ShaderRecorderPhase::Full)) => return t("shaders.record.paused"),
        Some((recorder, ShaderRecorderPhase::Failed)) if recorder.hooked => return t("shaders.record.failedRecording"),
        Some((_, ShaderRecorderPhase::Failed)) => return tv("shaders.record.failedAttach", &named),
        _ => {}
    }
    if let Some(key) = record_block_key(game) {
        return tv(&key, &named);
    }
    if !game.record_enabled && game.record_again {
        return tv("shaders.record.again", &named);
    }
    if !game.record_enabled {
        return tv("shaders.record.off", &named);
    }
    if game.recorder_missed {
        return tv("shaders.record.failedAttach", &named);
    }
    if record_limit_reached(game, limit_mb) {
        return tv("shaders.record.full", &[("size", Arg::Text(record_limit_text(limit_mb)))]);
    }
    if game.recorded > 0.0 {
        tv("shaders.record.saved", &counted(game.recorded))
    } else {
        tv("shaders.record.onEmpty", &named)
    }
}

// Gives the wording key for why the traversal fix is blocked, or none when it isn't.
fn traversal_block_key(game: &ShaderGameStatus) -> Option<&'static str> {
    Some(match game.traversal_block? {
        ShaderTraversalBlock::NotDx12 => "shaders.traversal.block.notDx12",
        ShaderTraversalBlock::Gpu => "shaders.traversal.block.gpu",
        ShaderTraversalBlock::Protected => "shaders.traversal.block.protected",
    })
}

// Gives the traversal fix row's line: a block, off, off while mods are on, or how its last session went.
pub fn traversal_line(game: &ShaderGameStatus, name: &str) -> String {
    let named = [game_arg(name)];
    if let Some(key) = traversal_block_key(game) {
        return tv(key, &named);
    }
    if !game.traversal_enabled {
        return tv("shaders.traversal.off", &named);
    }
    if game.mods_active {
        return t("shaders.traversal.modded");
    }
    match game.traversal_run {
        None => tv("shaders.traversal.onEmpty", &named),
        Some(run) if run.active => tv("shaders.traversal.placed", &counted(run.placed)),
        Some(_) => t("shaders.traversal.inactive"),
    }
}

// Tells whether a recording is left on disk to delete while recording is off.
pub fn offers_delete(game: &ShaderGameStatus) -> bool {
    !game.record_enabled && game.recording_bytes > 0.0
}

// ------------ Heading Links ------------
// A link-like button drawn as Storage's Rescan is: white words, an optional 13 px icon, a faint plate under the
// pointer. The Shader options, Raise the limit and Clear queue links use it.

const LINK_INK: Ink = Ink { rest: white(0.6), hover: white(1.0) };

struct HeadLink {
    node: NodeId,
    ink: NodeId,
    text: NodeId,
    words: String,
    hovered: bool,
}

impl HeadLink {
    // Plants the link with its icon, its words written later.
    fn plant(scene: &mut Scene, parent: NodeId, icon: Option<&'static [&'static str]>) -> HeadLink {
        let node = scene.add(parent, plain_box());
        let margin = Edges { top: Dim::Px(-4.0), bottom: Dim::Px(-4.0), ..Edges::all(Dim::Px(0.0)) };
        let padding = Edges { top: 4.0, right: 8.0, bottom: 4.0, left: 8.0 };
        scene.set_style(node, Style { margin, padding, shrink: 0.0, ..flow() });
        let rest = plate(white(0.0), None, RADIUS_TILE);
        scene.set_content(node, Content::Box(rest.clone()));
        scene.set_states(node, lit(&rest, plate(white(0.06), None, RADIUS_TILE), None));
        scene.set_input(node, pressable(Focus::Stop, false));
        let ink = scene.add(node, Content::Group);
        scene.set_style(ink, row(6.0));
        scene.set_input(ink, Input { hit: Hit::None, ..Input::default() });
        if let Some(shape) = icon {
            plant_icon(scene, ink, Icon { shape, size: 13.0, spin: false }, white(1.0));
        }
        let text = put(scene, ink, plain_text(), flow());
        ink_to(scene, ink, LINK_INK, false);
        HeadLink { node, ink, text, words: String::new(), hovered: false }
    }

    // Writes the link's words when they changed.
    fn set(&mut self, scene: &mut Scene, words: &str) {
        if words == self.words {
            return;
        }
        self.words = words.to_string();
        scene.set_content(self.text, Content::Text(label(words, super::sans(12.0, 500), white(1.0))));
        scene.set_access(self.node, Access::new(Role::Button, words));
    }

    // Brightens the link under the pointer and tells when it was pressed.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        if let Event::Hover { node, on } = event {
            if *node == self.node {
                self.hovered = *on;
                if let Some(scene) = cx.scene() {
                    ink_to(scene, self.ink, LINK_INK, self.hovered);
                }
            }
            return false;
        }
        activated(cx, self.node, event)
    }
}

// Plants a heading row like Storage's: the uppercase name on the left, room on the right for a link.
fn plant_heading(scene: &mut Scene, parent: NodeId) -> (NodeId, NodeId) {
    let header = scene.add(parent, Content::Group);
    let margin = Edges { bottom: Dim::Px(10.0), ..Edges::all(Dim::Px(0.0)) };
    let padding = Edges { left: 4.0, right: 4.0, ..Edges::all(0.0) };
    let head = Style { align: Align::Center, justify: Align::Between, gap: (12.0, 0.0), margin, padding, ..flow() };
    scene.set_style(header, head);
    let title = put(scene, header, plain_text(), flow());
    (header, title)
}

// Writes a heading's uppercase name and names it for screen readers.
fn set_heading(scene: &mut Scene, node: NodeId, name: &str) {
    let mut look = label(name, super::sans(12.0, 600), white(0.55));
    (look.upper, look.tracking_em) = (true, 0.07);
    scene.set_content(node, Content::Text(look));
    scene.set_access(node, Access::new(Role::Heading(3), name));
}

// ------------ The Status Row ------------
// The Shaders group's first row: a zap tile, the dot, label (its queue place while it waits) and detail, then Stop
// while it compiles or Compile; the chevron folds out the Shaders facts line under a darker band.

const CHEVRON_MS: u32 = 200;

#[derive(Clone, Debug, PartialEq)]
enum Side {
    Nothing,
    Stop,
    Compile,
    Retry,
}

#[derive(Clone, Debug, PartialEq)]
struct StatusLook {
    name: String,
    label: String,
    detail: String,
    ink: Color,
    dot: Color,
    pulsing: bool,
    meter: Option<f64>,
    side: Side,
    facts: Option<String>,
}

// Works out what the status row says for a game, or nothing while the group stays hidden.
fn status_look(cx: &mut Cx, game_id: &str) -> Option<StatusLook> {
    let failed = cx.ui.slot::<Fetch>().failed;
    let name = shader_game_name(game_id);
    let plain = |label: String, detail: String, side: Side| StatusLook {
        name: name.clone(),
        label,
        detail,
        ink: white(1.0),
        dot: tone(ShaderTone::Idle).dot,
        pulsing: false,
        meter: None,
        side,
        facts: None,
    };
    let Some(overview) = cx.stores.shaders.overview.as_ref() else {
        return failed.then(|| plain(t("shaders.page.loadFailed"), String::new(), Side::Retry));
    };
    if !usable(overview.gpu.as_ref()) {
        return Some(plain(t("shaders.page.noGpu"), t("shaders.page.noGpuText"), Side::Nothing));
    }
    let game = overview.games.iter().find(|game| game.game_id == game_id)?.clone();
    let facts = sources_text(&game).map(|(text, _)| text);
    if !master(&cx.stores.settings.values) {
        let off = plain(t("shaders.status.off"), t("shaders.group.offEverywhere"), Side::Nothing);
        return Some(StatusLook { facts, ..off });
    }
    let words = words_for(cx, &game);
    let side = match words.queued {
        _ if words.working => Side::Stop,
        Some(_) => Side::Nothing,
        None if words.can_compile => Side::Compile,
        None => Side::Nothing,
    };
    let ink = if words.tone == ShaderTone::Busy { white(1.0) } else { tone(words.tone).text };
    Some(StatusLook {
        name,
        label: words.label,
        detail: words.detail,
        ink,
        dot: words.dot,
        pulsing: words.pulsing,
        meter: words.working.then_some(words.percent),
        side,
        facts,
    })
}

// Returns the Try again button with its refresh icon.
fn retry_props() -> ButtonProps {
    ButtonProps {
        label: t("shaders.page.retry"),
        icon: Some(Icon { shape: REFRESH_CW, size: 14.0, spin: false }),
        ..ButtonProps::default()
    }
}

// Builds the chevron that shows or hides a game's Shaders facts.
fn chevron_props(name: &str, open: bool) -> IconButtonProps {
    let key = if open { "shaders.row.hideFor" } else { "shaders.row.detailsFor" };
    IconButtonProps {
        label: tv(key, &[game_arg(name)]),
        tip: Some(t("shaders.row.details")),
        placement: Placement::Left,
        icon: glyph(CHEVRON_DOWN, 16.0),
        look: IconLook { side: 32.0, ..icon_look() },
        ..IconButtonProps::default()
    }
}

// Gives the meter's room under the status line, lined up with the words past the tile.
fn meter_style(on: bool) -> Style {
    let padding = Edges { top: 0.0, right: 20.0, bottom: 16.0, left: 68.0 };
    shown(Style { padding, ..column(0.0) }, on)
}

enum RowAsk {
    Took,
    Stop,
    Compile,
    Retry,
}

struct StatusRow {
    node: NodeId,
    dot: NodeId,
    label: NodeId,
    detail: NodeId,
    slots: [NodeId; 4],
    stop: ActionButton,
    compile: ActionButton,
    retry: ActionButton,
    chevron: IconButton,
    meter: NodeId,
    track: NodeId,
    fill: LiveFill,
    fold: Fold,
    fact_label: NodeId,
    fact_value: NodeId,
    open: bool,
    drawn: Option<StatusLook>,
    pulsing: Option<bool>,
}

impl StatusRow {
    // Plants the row: the tile, dot, label and detail, the hidden buttons, the meter and the folded facts.
    fn plant(cx: &mut Cx, parent: NodeId) -> Option<StatusRow> {
        let scene = cx.scene()?;
        let node = put(scene, parent, Content::Group, column(0.0));
        let padding = Edges { top: 16.0, right: 14.0, bottom: 16.0, left: 20.0 };
        let head = put(scene, node, Content::Group, Style { padding, ..row(12.0) });
        icon_tile(scene, head, (36.0, RADIUS_TILE, white(0.05)), Icon { shape: ZAP, size: 18.0, spin: false });
        let words_box = put(scene, head, Content::Group, Style { grow: 1.0, ..column_min(4.0) });
        let line_box = put(scene, words_box, Content::Group, row_min(8.0));
        let dot = status_dot(scene, line_box, white(0.35));
        let label = put(scene, line_box, plain_text(), Style { grow: 1.0, ..grown() });
        let detail = put(scene, words_box, plain_text(), grown());
        let buttons = put(scene, head, Content::Group, Style { shrink: 0.0, ..row(8.0) });
        let slots = [(); 4].map(|()| put(scene, buttons, Content::Group, shown(flow(), false)));
        let stop = ActionButton::plant(cx, slots[0], ButtonProps::default());
        let compile = ActionButton::plant(cx, slots[1], ButtonProps::default());
        let retry = ActionButton::plant(cx, slots[2], retry_props());
        let chevron = IconButton::plant(cx, slots[3], chevron_props("", false));
        let scene = cx.scene()?;
        scene.set_origin(chevron.node, (0.5, 0.5));
        let meter = put(scene, node, Content::Group, meter_style(false));
        let track = track(scene, meter, 4.0);
        let fill = LiveFill::plant(cx, track, 4.0, FillProps::default());
        let scene = cx.scene()?;
        let fold = Fold::plant(scene, node);
        let band = BoxLook { fill: Fill::Solid(black(0.14)), ..BoxLook::default() };
        let padding = Edges { top: 14.0, right: 20.0, bottom: 16.0, left: 68.0 };
        let facts = Style { align: Align::Start, gap: (16.0, 0.0), padding, ..grown() };
        let facts = put(scene, fold.body, Content::Box(band), facts);
        let fact_label = put(scene, facts, plain_text(), Style { shrink: 0.0, ..flow() });
        let fact_value = put(scene, facts, plain_text(), Style { grow: 1.0, ..grown() });
        Some(StatusRow {
            node,
            dot,
            label,
            detail,
            slots,
            stop,
            compile,
            retry,
            chevron,
            meter,
            track,
            fill,
            fold,
            fact_label,
            fact_value,
            open: false,
            drawn: None,
            pulsing: None,
        })
    }

    // Redraws the row from its look, shutting the facts when there are none to show.
    fn set(&mut self, cx: &mut Cx, look: StatusLook) {
        let named = [game_arg(&look.name)];
        let stop = ButtonProps {
            label: t("shaders.row.stop"),
            aria: Some(tv("shaders.row.stopFor", &named)),
            ..ButtonProps::default()
        };
        self.stop.set(cx, stop);
        let compile = ButtonProps {
            label: t("shaders.group.compile"),
            aria: Some(tv("shaders.row.compileFor", &named)),
            ..ButtonProps::default()
        };
        self.compile.set(cx, compile);
        self.retry.set(cx, retry_props());
        self.chevron.set(cx, chevron_props(&look.name, self.open));
        let props =
            FillProps { value: look.meter.unwrap_or(0.0), shimmer: look.meter.is_some(), color: Some(white(1.0)) };
        self.fill.set(cx, 4.0, props);
        if look.facts.is_none() && self.open {
            self.toggle(cx, false, false);
        }
        if self.drawn.as_ref() == Some(&look) {
            return;
        }
        let Some(scene) = cx.scene() else {
            return;
        };
        scene.set_content(self.dot, Content::Box(plate(look.dot, None, 3.5)));
        if self.pulsing != Some(look.pulsing) {
            set_pulse(scene, self.dot, look.pulsing);
            self.pulsing = Some(look.pulsing);
        }
        scene.set_content(self.label, line(&look.label, 14.0, 500, look.ink));
        let mut detail = words(&look.detail, 12.5, 400, white(0.55));
        (detail.wrap, detail.line_height, detail.tabular) = (Some(100_000.0), super::LEADING_SNUG, true);
        scene.set_content(self.detail, Content::Text(detail));
        scene.set_style(self.detail, shown(grown(), !look.detail.is_empty()));
        let shows =
            [look.side == Side::Stop, look.side == Side::Compile, look.side == Side::Retry, look.facts.is_some()];
        for (slot, on) in self.slots.iter().zip(shows) {
            scene.set_style(*slot, shown(flow(), on));
        }
        scene.set_style(self.meter, meter_style(look.meter.is_some()));
        let value = Value::Number { now: look.meter.unwrap_or(0.0).round(), min: 0.0, max: 100.0, step: 1.0 };
        let named = tv("shaders.row.progress", &[game_arg(&look.name)]);
        scene.set_access(self.track, Access { value: Some(value), ..Access::new(Role::ProgressBar, &named) });
        scene.set_content(self.fact_label, Content::Text(words(&t("shaders.details.shaders"), 12.5, 400, white(0.55))));
        let mut facts = words(look.facts.as_deref().unwrap_or_default(), 12.5, 400, white(0.8));
        (facts.wrap, facts.line_height, facts.tabular) = (Some(100_000.0), LineHeight::Times(1.4), true);
        scene.set_content(self.fact_value, Content::Text(facts));
        self.drawn = Some(look);
    }

    // Opens or shuts the facts, turning the chevron with them.
    fn toggle(&mut self, cx: &mut Cx, open: bool, moving: bool) {
        self.open = open;
        if moving {
            self.fold.go(cx, open);
        } else {
            self.fold.set_now(cx, open);
        }
        let name = self.drawn.as_ref().map(|look| look.name.clone()).unwrap_or_default();
        let props = chevron_props(&name, open);
        let label = props.label.clone();
        self.chevron.set(cx, props);
        let Some(scene) = cx.scene() else {
            return;
        };
        let turn = if open { 180.0 } else { 0.0 };
        if moving && !reduced() {
            scene.animate(self.chevron.node, &[(Property::Rotation, turn)], css(CHEVRON_MS));
        } else {
            scene.set(self.chevron.node, Property::Rotation, turn);
        }
        scene.set_access(self.chevron.node, Access { expanded: Some(open), ..Access::new(Role::Button, &label) });
    }

    // Handles the shown button, the chevron and the meter, giving back what the row asks for.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<RowAsk> {
        self.fold.event(cx, event);
        if self.fill.event(cx, event) {
            return Some(RowAsk::Took);
        }
        let side = self.drawn.as_ref().map_or(Side::Nothing, |look| look.side.clone());
        match side {
            Side::Stop if self.stop.event(cx, event).is_some() => return Some(RowAsk::Stop),
            Side::Compile if self.compile.event(cx, event).is_some() => return Some(RowAsk::Compile),
            Side::Retry if self.retry.event(cx, event).is_some() => return Some(RowAsk::Retry),
            _ => {}
        }
        if self.chevron.event(cx, event).is_some() {
            let open = !self.open;
            self.toggle(cx, open, true);
            return Some(RowAsk::Took);
        }
        None
    }

    // Stops the facts folding and removes the row.
    fn remove(mut self, cx: &mut Cx) {
        self.fold.stop(cx);
        self.chevron.remove(cx);
        cx.drop_node(self.node);
    }
}

// Builds a single line in tabular figures.
fn tabular_look(text: &str, size: f32, color: Color) -> TextLook {
    let mut look = words(text, size, 500, color);
    look.tabular = true;
    look
}

// ------------ The Shaders Group ------------
// Between Maintenance and Launch options for a game with shader support: the heading with its Shader options link,
// the status row, then Pre-compile, Recording (with Delete) and, on DirectX 12, the traversal fix.

struct ShadersGroup {
    node: NodeId,
    title: NodeId,
    link: HeadLink,
    body: GroupBox,
    status: Option<StatusRow>,
    pre: CardRow,
    record: CardRow,
    traversal: CardRow,
    game: String,
}

// Gives the group's style, left out of layout while it has nothing to show.
fn group_style(on: bool) -> Style {
    shown(Style { direction: Direction::Column, ..flow() }, on)
}

impl ShadersGroup {
    // Plants the hidden group into its slot with its heading, box, status row and three switch rows.
    fn plant(cx: &mut Cx, node: NodeId) -> ShadersGroup {
        let (title, link) = match cx.scene() {
            Some(scene) => {
                scene.set_style(node, group_style(false));
                scene.watch_size(node, true);
                let (header, title) = plant_heading(scene, node);
                (title, HeadLink::plant(scene, header, Some(SLIDERS_HORIZONTAL)))
            }
            None => (node, HeadLink { node, ink: node, text: node, words: String::new(), hovered: false }),
        };
        let body = GroupBox::plant(cx, node, BoxProps::default());
        let status = StatusRow::plant(cx, body.node);
        let pre = CardRow::plant(cx, body.node);
        let record = CardRow::plant(cx, body.node);
        let traversal = CardRow::plant(cx, body.node);
        ShadersGroup { node, title, link, body, status, pre, record, traversal, game: String::new() }
    }

    // Redraws the group for the shown game, hiding it while there is nothing to say about the game's shaders.
    fn update(&mut self, cx: &mut Cx) {
        let id = cx.stores.session.settings_game.as_str().to_string();
        if id != self.game {
            self.game.clone_from(&id);
            if let Some(status) = self.status.as_mut() {
                status.toggle(cx, false, false);
            }
        }
        let look = status_look(cx, &id);
        let game = shown_game(cx, &id);
        if let Some(scene) = cx.scene() {
            scene.set_style(self.node, group_style(look.is_some()));
            set_heading(scene, self.title, &t("common.shaders"));
            self.link.set(scene, &t("shaders.options.title"));
        }
        if let (Some(status), Some(look)) = (self.status.as_mut(), look) {
            status.set(cx, look);
        }
        let name = shader_game_name(&id);
        let named = [game_arg(&name)];
        let on = master(&cx.stores.settings.values);
        let pre = game.as_ref().map(|game| {
            let title = tv("shaders.row.enableTitle", &named);
            let card = CardProps {
                title: title.clone(),
                description: Some(t("shaders.row.enableDescription")),
                icon: glyph(LIST_CHECKS, 18.0),
                ..CardProps::default()
            };
            let props = ToggleProps { checked: game.enabled, disabled: !on, aria: Some(title), compact: false };
            (card, vec![RowControl::Toggle { id: "pre", props }])
        });
        self.pre.set(cx, pre);
        let record = game.as_ref().filter(|game| shows_recording_card(game)).map(|game| {
            let size = (game.recording_bytes > 0.0)
                .then(|| tv("shaders.games.onDisk", &[("size", Arg::Text(fmt_bytes(game.recording_bytes)))]));
            let said = [Some(record_line(game, &name, RECORD_LIMIT_MB)), size].into_iter().flatten();
            let card = CardProps {
                title: t("shaders.row.recordingTitle"),
                description: Some(said.collect::<Vec<_>>().join(" ")),
                icon: glyph(CIRCLE_DOT, 18.0),
                ..CardProps::default()
            };
            let mut controls = Vec::new();
            if offers_delete(game) {
                let aria = Some(tv("shaders.record.deleteFor", &named));
                let props = ButtonProps { label: t("shaders.record.delete"), aria, ..ButtonProps::default() };
                controls.push(RowControl::Button { id: "delete", props, tip: Some(t("shaders.record.deleteTip")) });
            }
            let props = ToggleProps {
                checked: game.record_enabled,
                disabled: game.record_block.is_some(),
                aria: Some(tv("shaders.record.tip", &named)),
                compact: false,
            };
            controls.push(RowControl::Toggle { id: "record", props });
            (card, controls)
        });
        self.record.set(cx, record);
        let traversal = game.as_ref().filter(|game| shows_traversal_card(game)).map(|game| {
            let card = CardProps {
                title: t("shaders.traversal.title"),
                description: Some(traversal_line(game, &name)),
                icon: glyph(ACTIVITY, 18.0),
                ..CardProps::default()
            };
            let props = ToggleProps {
                checked: game.traversal_enabled,
                disabled: game.traversal_block.is_some(),
                aria: Some(tv("shaders.traversal.tip", &named)),
                compact: false,
            };
            (card, vec![RowControl::Toggle { id: "traversal", props }])
        });
        self.traversal.set(cx, traversal);
    }

    // Handles the link, the status row and the three rows, giving back what the part should do.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<Ask> {
        if self.link.event(cx, event) {
            return Some(Ask::Options);
        }
        let id = self.game.clone();
        match self.status.as_mut().and_then(|status| status.event(cx, event)) {
            Some(RowAsk::Took) => return Some(Ask::Took),
            Some(RowAsk::Stop) => {
                remove_from_queue(cx, &id);
                return Some(Ask::Took);
            }
            Some(RowAsk::Compile) => {
                compile(cx, &id);
                return Some(Ask::Took);
            }
            Some(RowAsk::Retry) => {
                refresh(cx, false, |_, _| {});
                return Some(Ask::Took);
            }
            None => {}
        }
        let picked =
            [&mut self.pre, &mut self.record, &mut self.traversal].into_iter().find_map(|row| row.event(cx, event))?;
        match picked {
            Picked::Toggled("pre", on) => set_enabled(cx, &id, on),
            Picked::Toggled("record", on) => set_record(cx, &id, on),
            Picked::Toggled("traversal", on) => set_traversal(cx, &id, on),
            Picked::Pressed("delete") => delete_recording(cx, &id),
            _ => {}
        }
        Some(Ask::Took)
    }

    // Removes the rows, the status row and the group's contents.
    fn remove(self, cx: &mut Cx) {
        for row in [self.pre, self.record, self.traversal] {
            row.remove(cx);
        }
        if let Some(status) = self.status {
            status.remove(cx);
        }
        self.body.remove(cx);
        if let Some(scene) = cx.scene() {
            scene.remove(self.link.node);
            scene.remove(self.title);
        }
    }
}

// ------------ The Compile Queue Group ------------
// Above the library while pre-compiling is on and a game waits, runs or is ready: the heading with how many games the
// queue holds, then the running or idle card, the cache warning and Up next.

struct QueueGroup {
    node: NodeId,
    header: NodeId,
    title: NodeId,
    aside: NodeId,
    body: NodeId,
    section: Option<QueueSection>,
}

// Gives the queue group's style, left out of layout while it has nothing to show.
fn queue_style(on: bool) -> Style {
    let margin = Edges { bottom: Dim::Px(SECTION_GAP), ..Edges::all(Dim::Px(0.0)) };
    shown(Style { direction: Direction::Column, margin, ..flow() }, on)
}

impl QueueGroup {
    // Plants the hidden group with its heading and the queue's cards.
    fn plant(cx: &mut Cx, node: NodeId) -> QueueGroup {
        let Some(scene) = cx.scene() else {
            return QueueGroup { node, header: node, title: node, aside: node, body: node, section: None };
        };
        scene.set_style(node, queue_style(false));
        let (header, title) = plant_heading(scene, node);
        let aside = put(scene, header, plain_text(), flow());
        let body = put(scene, node, Content::Group, column(12.0));
        let section = QueueSection::plant(cx, body);
        QueueGroup { node, header, title, aside, body, section }
    }

    // Shows the group while there is something to compile and redraws its cards.
    fn update(&mut self, cx: &mut Cx) {
        let on = master(&cx.stores.settings.values);
        let queue = cx.stores.shaders.queue.clone();
        let overview = cx.stores.shaders.overview.clone().filter(|overview| on && usable(overview.gpu.as_ref()));
        let listed = queue_waiting(&queue).len() + usize::from(queue_head(&queue).is_some());
        let shows = overview
            .as_ref()
            .is_some_and(|overview| listed > 0 || !addable_games(&overview.games, &queue, on).is_empty());
        if let Some(scene) = cx.scene() {
            scene.set_style(self.node, queue_style(shows));
            set_heading(scene, self.title, &t("shaders.queue.title"));
            let aside = if listed > 0 { tv("shaders.queue.games", &count(listed)) } else { String::new() };
            scene.set_content(self.aside, Content::Text(tabular_look(&aside, 12.0, white(0.55))));
        }
        if let (true, Some(overview), Some(section)) = (shows, overview, self.section.as_mut()) {
            section.update(cx, &overview);
        }
    }

    // Passes an event to the queue's cards.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<Ask> {
        self.section.as_mut().and_then(|section| section.event(cx, event))
    }

    // Removes the heading and the cards from the slot.
    fn remove(self, cx: &mut Cx) {
        if let Some(scene) = cx.scene() {
            scene.remove(self.header);
            scene.remove(self.body);
        }
    }
}

// ------------ Shader Queue ------------
// Inside the Compile queue group: what compiles now (or what to do while nothing does), any cache warning, and the
// games up next (drag, Alt+arrows or Move to top to reorder).

const DRAG_RELEASE_MS: u64 = 300;

// Builds the game name argument for a game's translated text.
fn named(game_id: &str) -> [(&'static str, Arg); 1] {
    [game_arg(&shader_game_name(game_id))]
}

// Builds the count argument for translated text.
fn count(n: usize) -> [(&'static str, Arg); 1] {
    [("count", Arg::Number(n as f64))]
}

// ------------ Wording ------------
// Why an item waits, the summary of the waiting games, the idle line and the cache warning's words.

// Gives the translation key for why a queued item waits.
pub fn wait_reason(waiting: ShaderWaitingFor) -> &'static str {
    match waiting {
        ShaderWaitingFor::Start => "shaders.status.pressStart",
        ShaderWaitingFor::Idle => "shaders.status.scheduledIdle",
        ShaderWaitingFor::Battery => "shaders.queue.waitBattery",
        ShaderWaitingFor::Paused => "shaders.queue.paused",
        ShaderWaitingFor::Game => "shaders.status.waitsForGame",
        ShaderWaitingFor::Disabled => "shaders.status.waitsDisabled",
        ShaderWaitingFor::Busy => "shaders.status.waitsBusy",
        ShaderWaitingFor::NoCard => "shaders.status.waitsNoCard",
        ShaderWaitingFor::Disk => "shaders.queue.pausedDisk",
        ShaderWaitingFor::Turn => "shaders.status.waitsTurn",
    }
}

// Gives a waiting game's note: how many pipelines it has and why it waits.
pub fn wait_note(item: &ShaderQueueItem, game: Option<&ShaderGameStatus>) -> String {
    if item.kind == ShaderJobKind::Scan {
        return t(if item.then_compile { "shaders.queue.waitCheck" } else { "shaders.queue.waitScan" });
    }
    let pending = game.map_or(0.0, |game| game.pending);
    let work = (pending > 0.0).then(|| tv("shaders.queue.pipelines", &counted(pending)));
    let why = match item.waiting_for {
        Some(waiting) => Some(t(wait_reason(waiting))),
        None if work.is_none() => Some(t("shaders.queue.waitCheck")),
        None => None,
    };
    [work, why].into_iter().flatten().collect::<Vec<_>>().join(" · ")
}

// Gives an item's time estimate in seconds, from the queue or else the game, or zero.
fn estimate_of(item: &ShaderQueueItem, game: Option<&ShaderGameStatus>) -> f64 {
    item.estimate_secs.or_else(|| game.and_then(|game| game.estimate_secs)).unwrap_or(0.0)
}

// Sums up the waiting games: how many, how long together, plans still to make and a queue not started.
pub fn up_next_summary(
    waiting: &[ShaderQueueItem],
    games: &[ShaderGameStatus],
    running: bool,
    started: bool,
) -> String {
    let game = |id: &str| games.iter().find(|game| game.game_id == id);
    let secs: f64 = waiting.iter().map(|item| estimate_of(item, game(&item.game_id))).sum();
    [
        Some(tv("shaders.queue.games", &count(waiting.len()))),
        (secs > 0.0).then(|| tv("shaders.queue.total", &[("time", Arg::Text(fmt_secs(secs)))])),
        unplanned_in_queue(waiting).then(|| t("shaders.queue.plusPlans")),
        (!running && !started).then(|| t("shaders.queue.notStarted")),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(" · ")
}

// Gives the words of a cache warning with its sizes and games filled in.
pub fn warning_words(warning: &QueueCacheWarning) -> String {
    let size = |bytes: f64| Arg::Text(fmt_bytes(bytes));
    let games: Vec<String> =
        warning.games.iter().map(|g| format!("{} ({})", shader_game_name(&g.game_id), fmt_bytes(g.bytes))).collect();
    let vars = [
        ("size", size(warning.bytes)),
        ("limit", size(warning.limit.unwrap_or(0.0))),
        ("game", Arg::Text(warning.game_id.as_deref().map(shader_game_name).unwrap_or_default())),
        ("count", Arg::Number(warning.games.len() as f64)),
        ("games", Arg::Text(games.join(", "))),
        ("over", size(warning.over.unwrap_or(0.0))),
        ("free", size(warning.limit.unwrap_or(0.0))),
    ];
    tv(&format!("shaders.queue.warning.{}", warning.kind.as_str()), &vars)
}

// Gives the idle card's line: waiting to start, why the next game waits, games ready or all done.
pub fn idle_text(queue: &ShaderQueueState, next: Option<&ShaderQueueItem>, addable: usize) -> String {
    match next {
        Some(_) if queue.paused => t("shaders.queue.paused"),
        Some(_) if waits_to_start(queue) => t("shaders.status.pressStart"),
        Some(next) => next.waiting_for.map(|waiting| t(wait_reason(waiting))).unwrap_or_default(),
        None if addable > 0 => tv("shaders.overview.idleReady", &count(addable)),
        None => t("shaders.overview.idleDone"),
    }
}

// Words the line above Up next's footer: the one ready game by name, or how many are ready.
pub fn ready_words(ready: &[&ShaderGameStatus]) -> String {
    match ready {
        [one] => tv("shaders.queue.readyOne", &named(&one.game_id)),
        _ => tv("shaders.overview.idleReady", &count(ready.len())),
    }
}

// ------------ Idle ------------
// Nothing compiling: why (waiting to start, what the next game waits for, games ready, or all done), and the buttons
// that apply: Pause or Resume while started or paused, then Start, or Compile for the games that are ready.

struct IdleCard {
    pane: NodeId,
    text: NodeId,
    slots: [NodeId; 3],
    pause: ActionButton,
    start: ActionButton,
    add: ActionButton,
    shows: [bool; 3],
}

// Builds a small button with the given label, icon and variant.
fn sized(label: String, icon: Option<Icon>, variant: Variant) -> ButtonProps {
    ButtonProps { label, size: Size::Sm, icon, variant, ..ButtonProps::default() }
}

// Builds the Start button that compiles the waiting games.
fn start_props() -> ButtonProps {
    sized(t("shaders.queue.start"), glyph(PLAY, 14.0), Variant::Neutral)
}

// Builds the Compile button for one ready game, or Compile all for several.
fn queue_add_props(n: usize) -> ButtonProps {
    let label = if n == 1 { t("shaders.group.compile") } else { t("shaders.queue.compileAll") };
    sized(label, None, Variant::Neutral)
}

// Gives the current queue action its label and icon.
fn pause_action(paused: bool) -> (String, Option<Icon>) {
    let (key, shape) = if paused { ("shaders.queue.resume", PLAY) } else { ("shaders.queue.pause", PAUSE) };
    (t(key), glyph(shape, 14.0))
}

// Builds the labelled pause control for a queue with no running game.
fn pause_props(paused: bool) -> ButtonProps {
    let (label, icon) = pause_action(paused);
    ButtonProps { label, size: Size::Sm, icon, ..ButtonProps::default() }
}

// Gives the active game a fixed-size control with the action named on hover and keyboard focus.
fn now_pause_props(paused: bool) -> IconButtonProps {
    let (label, icon) = pause_action(paused);
    let look = IconLook { fill: white(0.08), hover_fill: white(0.14), ..icon_look() };
    IconButtonProps { label, icon, look, ..IconButtonProps::default() }
}

// Gives the active game and its meter consistent inset spacing.
fn now_style() -> Style {
    Style { padding: framed(Edges::all(14.0)), ..column(10.0) }
}

impl IdleCard {
    // Plants one readiness line beside the actions that apply.
    fn plant(cx: &mut Cx, parent: NodeId) -> Option<IdleCard> {
        let on = master(&cx.stores.settings.values);
        let scene = cx.scene()?;
        let pane = held_pane(scene, parent, &t("shaders.overview.now"), on);
        let style = Style { wrap: true, gap: (8.0, 8.0), padding: framed(Edges::all(14.0)), ..row_min(8.0) };
        scene.set_style(pane, style);
        let text = put(scene, pane, plain_text(), grown());
        let buttons = Style { align: Align::Center, wrap: true, gap: (6.0, 6.0), ..flow() };
        let buttons = put(scene, pane, Content::Group, buttons);
        let slots = [(); 3].map(|()| put(scene, buttons, Content::Group, shown(flow(), false)));
        let pause = ActionButton::plant(cx, slots[0], pause_props(false));
        let start = ActionButton::plant(cx, slots[1], start_props());
        let add = ActionButton::plant(cx, slots[2], queue_add_props(0));
        Some(IdleCard { pane, text, slots, pause, start, add, shows: [false; 3] })
    }

    // Shows the current reason or number of ready games just once, beside the available actions.
    fn update(&mut self, cx: &mut Cx, addable: usize, next: Option<&ShaderQueueItem>) {
        let queue = cx.stores.shaders.queue.clone();
        let starts = waits_to_start(&queue);
        self.shows = [queue.started || queue.paused, starts, !starts && addable > 0 && next.is_none()];
        self.pause.set(cx, pause_props(queue.paused));
        self.start.set(cx, start_props());
        self.add.set(cx, queue_add_props(addable));
        let text = idle_text(&queue, next, addable);
        let text = if text.is_empty() { t("shaders.overview.idleTitle") } else { text };
        let Some(scene) = cx.scene() else {
            return;
        };
        let style = Style { grow: 1.0, basis: Dim::Px(88.0), ..grown() };
        scene.set_style(self.text, style);
        scene.set_content(self.text, prose(&text, 13.0, white(0.88)));
        for (slot, on) in self.slots.iter().zip(self.shows) {
            scene.set_style(*slot, shown(flow(), on));
        }
    }

    // Pauses or resumes, starts the queue or adds ready games when a shown button is pressed.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        let [pause, start, add] = self.shows;
        if pause && self.pause.event(cx, event).is_some() {
            let paused = cx.stores.shaders.queue.paused;
            pause_queue(cx, !paused);
        } else if start && self.start.event(cx, event).is_some() {
            start_queue(cx);
        } else if add && self.add.event(cx, event).is_some() {
            compile_ready(cx);
        } else {
            return false;
        }
        true
    }
}

// ------------ Now ------------
// The game and stage sit beside the controls. The meter carries the percentage and reveals counts on hover.
// Stalls, refused work and memory limits stay visible below the meter.

const QUEUE_TRACK: f32 = 5.0;

struct NowCard {
    pane: NodeId,
    game_id: String,
    icon: GameIcon,
    dot: NodeId,
    stage: NodeId,
    name: NodeId,
    alerts: NodeId,
    threads: Hint,
    threads_text: NodeId,
    percent: NodeId,
    meter: Hint,
    pause: IconButton,
    stop: IconButton,
    bar: NodeId,
    fill: LiveFill,
    held: Option<bool>,
}

// Pairs a moving job's stage with its time left, suppressing old estimates when work stops.
fn queue_stage(progress: &HeadProgress, estimate: f64) -> String {
    if progress.held || progress.stalled {
        return progress.stage.clone();
    }
    let time = if progress.left.is_empty() { fmt_secs(estimate) } else { progress.left.clone() };
    if time.is_empty() {
        return progress.stage.clone();
    }
    let left = tv("shaders.queue.left", &[("time", Arg::Text(time))]);
    format!("{} · {left}", progress.stage)
}

// Builds the X that stops the running game and takes it off the queue.
fn now_stop_props(game_id: &str) -> IconButtonProps {
    IconButtonProps {
        label: tv("shaders.queue.removeFor", &named(game_id)),
        tip: Some(t("shaders.queue.stopRemove")),
        placement: Placement::Left,
        icon: glyph(X, 16.0),
        look: icon_look(),
        ..IconButtonProps::default()
    }
}

impl NowCard {
    // Keeps the controls on one line and lets the game name use the remaining width.
    fn plant(cx: &mut Cx, parent: NodeId, game_id: &str) -> Option<NowCard> {
        let on = master(&cx.stores.settings.values);
        let scene = cx.scene()?;
        let pane = held_pane(scene, parent, &t("shaders.overview.now"), on);
        scene.set_style(pane, now_style());
        let top = put(scene, pane, Content::Group, row_min(9.0));
        let icon = GameIcon::plant(cx, top, game_id, 34.0, false);
        let scene = cx.scene()?;
        let info = Style { grow: 1.0, basis: Dim::Px(0.0), ..column_min(2.0) };
        let info = put(scene, top, Content::Group, info);
        let name = put(scene, info, plain_text(), grown());
        let stage_row = put(scene, info, Content::Group, row_min(5.0));
        let dot = status_dot(scene, stage_row, ACCENT_A);
        let stage = put(scene, stage_row, plain_text(), Style { grow: 1.0, ..grown() });
        let buttons = put(scene, top, Content::Group, Style { shrink: 0.0, ..row(2.0) });
        let pause = IconButton::plant(cx, buttons, now_pause_props(false));
        let stop = IconButton::plant(cx, buttons, now_stop_props(game_id));
        let meter = Hint::plant(cx, pane, HintProps::default());
        let scene = cx.scene()?;
        scene.set_style(meter.node, row_min(10.0));
        let width = Style { grow: 1.0, basis: Dim::Px(0.0), ..column_min(0.0) };
        let rail = put(scene, meter.node, Content::Group, width);
        let bar = track(scene, rail, QUEUE_TRACK);
        let percent = put(scene, meter.node, plain_text(), flow());
        let alerts = put(scene, pane, plain_text(), shown(grown(), false));
        let threads = Hint::plant(cx, pane, HintProps::default());
        let scene = cx.scene()?;
        scene.set_style(threads.node, shown(grown(), false));
        let threads_text = put(scene, threads.node, plain_text(), grown());
        let fill = LiveFill::plant(cx, bar, QUEUE_TRACK, FillProps::default());
        Some(NowCard {
            pane,
            game_id: game_id.to_string(),
            icon,
            dot,
            stage,
            name,
            alerts,
            threads,
            threads_text,
            percent,
            meter,
            pause,
            stop,
            bar,
            fill,
            held: None,
        })
    }

    // Redraws the Now card from the job's progress.
    fn update(&mut self, cx: &mut Cx, item: &ShaderQueueItem, game: Option<&ShaderGameStatus>, paused: bool) {
        let job = cx.stores.shaders.jobs.get(&item.game_id).cloned();
        let name = shader_game_name(&item.game_id);
        let progress = head_progress(item, job.as_ref(), paused, game);
        let stage = queue_stage(&progress, estimate_of(item, game));
        let details = format!("{name}\n{}", progress.text);
        let hint = HintProps { tip: Some(details), wrap: Some(WRAPPED), ..HintProps::default() };
        self.meter.set(cx, hint);
        self.game_id.clone_from(&item.game_id);
        self.icon.set(cx, &item.game_id, false);
        self.pause.set(cx, now_pause_props(paused));
        self.stop.set(cx, now_stop_props(&item.game_id));
        let tip = Some(progress.threads_tip.clone()).filter(|tip| !tip.is_empty());
        self.threads.set(cx, HintProps { tip, wrap: Some(WRAPPED), ..HintProps::default() });
        let shimmer = !progress.held && !progress.stalled;
        self.fill.set(cx, QUEUE_TRACK, FillProps { value: progress.percent, shimmer, color: None });
        let Some(scene) = cx.scene() else {
            return;
        };
        let ink = if progress.held { AMBER_300 } else { ACCENT_A };
        scene.set_content(self.dot, Content::Box(plate(ink, None, 3.5)));
        scene.set_content(self.stage, para(&stage, 11.5, ink));
        let mut title = words(&name, 14.0, 600, white(1.0));
        (title.wrap, title.line_height, title.trim) = (Some(100_000.0), super::LEADING_SNUG, Trim::Lines(2));
        scene.set_content(self.name, Content::Text(title));
        scene.set_content(self.alerts, para(&progress.alerts, 12.0, AMBER_300));
        scene.set_style(self.alerts, shown(grown(), !progress.alerts.is_empty()));
        scene.set_content(self.threads_text, para(&progress.threads, 12.0, white(0.7)));
        scene.set_style(self.threads.node, shown(grown(), !progress.threads.is_empty()));
        let percent = tabular(words(&fmt_percent(progress.percent), 12.5, 600, white(0.9)));
        scene.set_content(self.percent, percent);
        scene.set_style(self.percent, shown(Style { shrink: 0.0, ..flow() }, progress.counted));
        let value = match progress.counted {
            true => Value::Number { now: progress.percent.round(), min: 0.0, max: 100.0, step: 1.0 },
            false => Value::Text(progress.stage.clone()),
        };
        let bar_name = tv("shaders.row.progress", &[game_arg(&name)]);
        let mut access = Access::new(Role::ProgressBar, &bar_name);
        access.value = Some(value);
        access.description = Some(progress.text);
        scene.set_access(self.bar, access);
        if self.held != Some(progress.held) {
            set_pulse(scene, self.dot, !progress.held);
            self.held = Some(progress.held);
        }
    }

    // Pauses or resumes the queue, or stops the running game, telling whether the card took the event.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        let details = self.meter.event(cx, event) | self.threads.event(cx, event);
        let took = self.icon.event(cx, event) | details | self.fill.event(cx, event);
        if took {
            return true;
        }
        if self.pause.event(cx, event).is_some() {
            let paused = cx.stores.shaders.queue.paused;
            pause_queue(cx, !paused);
        } else if self.stop.event(cx, event).is_some() {
            let id = self.game_id.clone();
            remove_from_queue(cx, &id);
        } else {
            return false;
        }
        true
    }
}

enum Head {
    Running(Box<NowCard>),
    Idle(Box<IdleCard>),
}

impl Head {
    // Gives the pane node of the running or idle card.
    fn pane(&self) -> NodeId {
        match self {
            Head::Running(head) => head.pane,
            Head::Idle(idle) => idle.pane,
        }
    }

    // Passes an event to the running or idle card.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        match self {
            Head::Running(head) => head.event(cx, event),
            Head::Idle(idle) => idle.event(cx, event),
        }
    }
}

// ------------ Rows ------------
// Each game keeps one draggable row with a name, short caption and actions. Its details are read with the row.

struct WaitingRow {
    id: String,
    node: NodeId,
    grip: Hint,
    icon: GameIcon,
    name: NodeId,
    note_hint: Hint,
    note: NodeId,
    top: IconButton,
    remove: IconButton,
    laid: Option<Rect>,
    drawn: Option<(String, String, bool)>,
}

// Gives the input that lets a row be grabbed and dragged.
fn grab() -> Input {
    Input { hit: Hit::Box, cursor: Cursor::Grab, drag: true, ..Input::default() }
}

// Builds the button that moves a waiting game to the front, off for the first one.
fn top_props(game_id: &str, first: bool) -> IconButtonProps {
    IconButtonProps {
        label: tv("shaders.queue.topFor", &named(game_id)),
        tip: Some(t("shaders.queue.top")),
        icon: glyph(ARROW_UP_TO_LINE, 15.0),
        look: icon_look(),
        disabled: first,
        ..IconButtonProps::default()
    }
}

// Builds the X that takes a waiting game off the queue.
fn remove_props(game_id: &str) -> IconButtonProps {
    IconButtonProps {
        label: tv("shaders.queue.removeFor", &named(game_id)),
        tip: Some(t("shaders.queue.remove")),
        placement: Placement::Left,
        icon: glyph(X, 15.0),
        look: icon_look(),
        ..IconButtonProps::default()
    }
}

// Shows only the next useful detail, leaving pipeline counts and the full wait reason in the hint.
fn waiting_caption(item: &ShaderQueueItem, game: Option<&ShaderGameStatus>) -> String {
    match item.waiting_for {
        Some(ShaderWaitingFor::Paused | ShaderWaitingFor::Turn | ShaderWaitingFor::Start) | None => {}
        Some(why) => return t(wait_reason(why)),
    }
    if item.kind == ShaderJobKind::Scan {
        return wait_note(item, game);
    }
    let time = fmt_secs(estimate_of(item, game));
    if !time.is_empty() {
        return time;
    }
    match game.map(|g| g.pending) {
        Some(n) if n > 0.0 => tv("shaders.queue.pipelines", &counted(n)),
        _ => t("shaders.queue.waitCheck"),
    }
}

// Gives a waiting row a single line of controls with space reserved for the name and caption.
fn waiting_style() -> Style {
    let padding = ruled(Edges { top: 10.0, right: 8.0, bottom: 10.0, left: 10.0 }, false, true);
    Style { padding, min: (Dim::Px(0.0), Dim::Px(56.0)), ..row(7.0) }
}

impl WaitingRow {
    // Plants the draggable game and its two actions in the same row at both sidebar widths.
    fn plant(cx: &mut Cx, parent: NodeId, id: &str) -> Option<WaitingRow> {
        let scene = cx.scene()?;
        let node = put(scene, parent, Content::Box(rule(false, true, white(0.0))), waiting_style());
        scene.set_input(node, grab());
        scene.watch_size(node, true);
        let grip_tip = HintProps { tip: Some(t("shaders.queue.drag")), placement: Placement::Right, wrap: None };
        let grip = Hint::plant(cx, node, grip_tip);
        let scene = cx.scene()?;
        let side = (Dim::Px(16.0), Dim::Px(28.0));
        let grip_style = Style { size: side, align: Align::Center, justify: Align::Center, shrink: 0.0, ..flow() };
        scene.set_style(grip.node, grip_style);
        scene.set_input(grip.node, Input { focus: Focus::Stop, ..grab() });
        plant_icon(scene, grip.node, Icon { shape: GRIP_VERTICAL, size: 16.0, spin: false }, white(0.35));
        let icon = GameIcon::plant(cx, node, id, 28.0, false);
        let note_hint = Hint::plant(cx, node, HintProps::default());
        let scene = cx.scene()?;
        scene.set_input(note_hint.node, grab());
        let words_box = Style { grow: 1.0, basis: Dim::Px(0.0), ..column_min(2.0) };
        scene.set_style(note_hint.node, words_box);
        let name = put(scene, note_hint.node, plain_text(), grown());
        let note = put(scene, note_hint.node, plain_text(), grown());
        let buttons = put(scene, node, Content::Group, Style { shrink: 0.0, ..row(0.0) });
        let top = IconButton::plant(cx, buttons, top_props(id, true));
        let remove = IconButton::plant(cx, buttons, remove_props(id));
        let id = id.to_string();
        Some(WaitingRow { id, node, grip, icon, name, note_hint, note, top, remove, laid: None, drawn: None })
    }

    // Keeps the full name and wait reason available even when the visible caption is short.
    fn update(
        &mut self,
        cx: &mut Cx,
        item: &ShaderQueueItem,
        game: Option<&ShaderGameStatus>,
        first: bool,
        lit_on: bool,
    ) {
        let name = shader_game_name(&item.game_id);
        let note = waiting_caption(item, game);
        let detail = wait_note(item, game);
        let tip = Some(format!("{name}\n{detail}"));
        self.icon.set(cx, &item.game_id, false);
        self.top.set(cx, top_props(&item.game_id, first));
        self.remove.set(cx, remove_props(&item.game_id));
        self.note_hint.set(cx, HintProps { tip, wrap: Some(WRAPPED), ..HintProps::default() });
        let drawn = (name.clone(), format!("{note}\n{detail}"), lit_on);
        if self.drawn.as_ref() == Some(&drawn) {
            return;
        }
        let Some(scene) = cx.scene() else {
            return;
        };
        let base = if lit_on { 0.08 } else { 0.0 };
        let rest = rule(false, true, white(base));
        scene.set_content(self.node, Content::Box(rest.clone()));
        scene.set_states(self.node, lit(&rest, rule(false, true, white(base + 0.035 * (1.0 - base))), None));
        scene.set_content(self.name, line(&name, 13.0, 600, white(1.0)));
        scene.set_content(self.note, line(&note, 11.5, 400, white(0.65)));
        let mut access = Access::new(Role::ListItem, &name);
        access.selected = Some(lit_on);
        access.description = Some(detail);
        scene.set_access(self.node, access);
        scene.set_access(self.grip.node, Access::new(Role::Button, &tv("shaders.queue.dragFor", &[game_arg(&name)])));
        self.drawn = Some(drawn);
    }

    // Tells whether a node is the row, its grip or its note.
    fn owns(&self, node: NodeId) -> bool {
        node == self.node || node == self.grip.node || node == self.note_hint.node
    }

    // Tells whether a focused node belongs to the row, its buttons included.
    fn holds_focus(&self, node: NodeId) -> bool {
        self.owns(node) || node == self.top.node || node == self.remove.node
    }
}

// ------------ Up Next ------------
// The pane with its title, the summary of the waiting games and Clear, the rows, and a footer to add the games that
// are ready.

struct UpNext {
    pane: NodeId,
    head: NodeId,
    summary: Hint,
    title: NodeId,
    clear: (Hint, CardLink),
    list: NodeId,
    rows: Vec<WaitingRow>,
    footer: NodeId,
    ready: NodeId,
    add: ActionButton,
}

// Keeps the waiting list heading and Clear queue on the same line.
fn next_head_style(on: bool) -> Style {
    let padding = Edges { top: 11.0, right: 14.0, bottom: 11.0, left: 14.0 };
    shown(Style { padding, ..row_min(8.0) }, on)
}

// Shows the ready count and action together, allowing the count to wrap when needed.
fn footer_style(on: bool) -> Style {
    shown(Style { padding: Edges::all(12.0), ..row_min(8.0) }, on)
}

impl UpNext {
    // Plants the list with the full queue summary on its heading and a footer for ready games.
    fn plant(cx: &mut Cx, parent: NodeId) -> Option<UpNext> {
        let on = master(&cx.stores.settings.values);
        let scene = cx.scene()?;
        let pane = held_pane(scene, parent, &t("shaders.overview.upNext"), on);
        scene.set_clip(pane, Clip::Rounded(Corners::all(RADIUS_UI)));
        let head = put(scene, pane, Content::Group, next_head_style(true));
        let summary = Hint::plant(cx, head, HintProps::default());
        let scene = cx.scene()?;
        scene.set_style(summary.node, Style { grow: 1.0, ..grown() });
        let title = put(scene, summary.node, plain_text(), grown());
        let tip = HintProps { tip: Some(t("shaders.queue.clearTip")), placement: Placement::Left, wrap: None };
        let mut hint = Hint::plant(cx, head, tip);
        let link = CardLink::plant(cx, hint.node, &t("shaders.queue.clear"));
        hint.focus_with(link.node);
        let scene = cx.scene()?;
        scene.set_style(hint.node, Style { shrink: 0.0, ..flow() });
        let list = put(scene, pane, Content::Box(rule(true, false, white(0.0))), list_style(true));
        scene.set_access(list, Access::new(Role::List, &t("shaders.overview.upNext")));
        let footer = put(scene, pane, Content::Box(plate(black(0.12), None, 0.0)), footer_style(false));
        let ready = put(scene, footer, plain_text(), Style { grow: 1.0, basis: Dim::Px(0.0), ..grown() });
        let add_props = ButtonProps { label: t("shaders.row.addToQueue"), size: Size::Sm, ..ButtonProps::default() };
        let add = ActionButton::plant(cx, footer, add_props);
        Some(UpNext { pane, head, summary, title, clear: (hint, link), list, rows: Vec::new(), footer, ready, add })
    }

    // Keeps rows of games still waiting, plants new ones and puts them in the queue's order.
    fn place_rows(&mut self, cx: &mut Cx, waiting: &[ShaderQueueItem]) {
        let mut kept: Vec<WaitingRow> = Vec::new();
        for row in self.rows.drain(..) {
            if waiting.iter().any(|item| item.game_id == row.id) {
                kept.push(row);
            } else {
                cx.drop_node(row.node);
            }
        }
        for item in waiting {
            match kept.iter().position(|row| row.id == item.game_id) {
                Some(at) => self.rows.push(kept.remove(at)),
                None => self.rows.extend(WaitingRow::plant(cx, self.list, &item.game_id)),
            }
        }
        if let Some(scene) = cx.scene() {
            for (index, row) in self.rows.iter().enumerate() {
                scene.reorder(row.node, index);
            }
        }
    }
}

// ------------ Dragging ------------
// A press that moves 4 px picks a row up, the others step aside, and the drop asks for the new order.
// While a row is held the list shown is the one the drag began with, kept 300 ms after a drop that moved nothing.

#[derive(Default)]
struct Picking {
    held: Option<Vec<ShaderQueueItem>>,
    drag: Option<Reorder<String>>,
    release: Option<u32>,
}

// ------------ The Section ------------
// The card for now, the cache warning (planted once and shown while there is one) and Up next while games wait, or
// while one compiles and others are ready to add.

struct Warning {
    node: NodeId,
    text: NodeId,
    link: CardLink,
}

struct QueueSection {
    head_wrap: NodeId,
    head: Option<Head>,
    warning: Option<Warning>,
    next_wrap: NodeId,
    next: Option<UpNext>,
    picking: Picking,
}

// Gives the cache warning banner's style, left out of layout when there is no warning.
fn warning_style(on: bool) -> Style {
    shown(Style { padding: framed(Edges::all(14.0)), ..column_min(8.0) }, on)
}

impl QueueSection {
    // Plants the head slot, the hidden cache warning banner and the slot for Up next.
    fn plant(cx: &mut Cx, parent: NodeId) -> Option<QueueSection> {
        let scene = cx.scene()?;
        let head_wrap = rise(scene, parent, 0);
        let look = plate(TILE_FILL, Some((white(0.08), false)), RADIUS_UI);
        let banner = put(scene, parent, Content::Box(look), warning_style(false));
        let (_, text) = warning_line(scene, banner, 15.0, AMBER_300);
        let next_wrap = rise(scene, parent, 1);
        scene.set_style(next_wrap, shown(Style { direction: Direction::Column, ..grown() }, false));
        let link = CardLink::plant(cx, banner, &t("shaders.queue.raiseLimit"));
        Some(QueueSection {
            head_wrap,
            head: None,
            warning: Some(Warning { node: banner, text, link }),
            next_wrap,
            next: None,
            picking: Picking::default(),
        })
    }

    // Gives the waiting list to show, the one a drag began with while a row is held.
    fn waiting(&self, queue: &ShaderQueueState) -> Vec<ShaderQueueItem> {
        self.picking.held.clone().unwrap_or_else(|| queue_waiting(queue).into_iter().cloned().collect())
    }

    // Redraws the head card, the cache warning and Up next from the stores.
    fn update(&mut self, cx: &mut Cx, overview: &ShaderOverview) {
        let queue = cx.stores.shaders.queue.clone();
        let on = master(&cx.stores.settings.values);
        let game = |id: &str| overview.games.iter().find(|game| game.game_id == id);
        let waiting = self.waiting(&queue);
        let ready = addable_games(&overview.games, &queue, on);
        let head = queue_head(&queue).cloned();
        self.place_head(cx, head.as_ref());
        match (self.head.as_mut(), head.as_ref()) {
            (Some(Head::Running(card)), Some(item)) => card.update(cx, item, game(&item.game_id), queue.paused),
            (Some(Head::Idle(card)), _) => card.update(cx, ready.len(), waiting.first()),
            _ => {}
        }
        let vendor = overview.gpu.as_ref().map(|gpu| gpu.vendor);
        let found = queue_cache_warning(&queue, &overview.cache);
        let warning = with_game_memory(found, &queue, vendor, overview.memory.ram_gb);
        self.warn(cx, warning, can_raise_limit(&overview.cache));
        let shows = !waiting.is_empty() || (head.is_some() && !ready.is_empty());
        match (shows, self.next.is_some()) {
            (true, false) => self.next = UpNext::plant(cx, self.next_wrap),
            (false, true) => {
                if let (Some(next), Some(scene)) = (self.next.take(), cx.scene()) {
                    scene.remove(next.pane);
                }
            }
            _ => {}
        }
        if let Some(scene) = cx.scene() {
            scene.set_style(self.next_wrap, shown(Style { direction: Direction::Column, ..grown() }, shows));
        }
        let dragging = self.picking.drag.as_ref().filter(|drag| drag.moved).map(|drag| drag.id.clone());
        let Some(next) = self.next.as_mut() else {
            return;
        };
        next.place_rows(cx, &waiting);
        for (index, (row, item)) in next.rows.iter_mut().zip(&waiting).enumerate() {
            let lit_on = dragging.as_deref() == Some(item.game_id.as_str());
            row.update(cx, item, game(&item.game_id), index == 0, lit_on);
        }
        let summary = if waiting.is_empty() {
            String::new()
        } else {
            up_next_summary(&waiting, &overview.games, head.is_some(), queue.started)
        };
        next.clear.1.set(cx, &t("shaders.queue.clear"));
        let tip = (!summary.is_empty()).then_some(summary);
        next.summary.set(cx, HintProps { tip: tip.clone(), wrap: Some(WRAPPED), ..HintProps::default() });
        let ready_line = ready_words(&ready);
        let Some(scene) = cx.scene() else {
            return;
        };
        let title = t("shaders.overview.upNext");
        let mut access = Access::new(Role::Heading(3), &title);
        access.description = tip;
        scene.set_access(next.title, access);
        scene.set_content(next.title, line(&title, 13.0, 600, white(0.95)));
        scene.set_style(next.head, next_head_style(!waiting.is_empty()));
        scene.set_style(next.list, list_style(!waiting.is_empty()));
        scene.set_content(next.ready, para(&ready_line, 12.5, white(0.8)));
        scene.set_style(next.footer, footer_style(!ready.is_empty()));
    }

    // Swaps between the running and idle cards when whether something runs changes.
    fn place_head(&mut self, cx: &mut Cx, head: Option<&ShaderQueueItem>) {
        let fits =
            matches!((self.head.as_ref(), head), (Some(Head::Running(_)), Some(_)) | (Some(Head::Idle(_)), None));
        if fits {
            return;
        }
        if let (Some(gone), Some(scene)) = (self.head.take(), cx.scene()) {
            scene.remove(gone.pane());
        }
        let wrap = self.head_wrap;
        self.head = match head {
            Some(item) => NowCard::plant(cx, wrap, &item.game_id).map(Box::new).map(Head::Running),
            None => IdleCard::plant(cx, wrap).map(Box::new).map(Head::Idle),
        };
    }

    // Shows or hides the cache warning and its Raise limit link.
    fn warn(&mut self, cx: &mut Cx, warning: Option<QueueCacheWarning>, raise: bool) {
        let Some(banner) = self.warning.as_mut() else {
            return;
        };
        banner.link.set(cx, &t("shaders.queue.raiseLimit"));
        if let Some(scene) = cx.scene() {
            scene.set_style(banner.node, warning_style(warning.is_some()));
            let margin = Edges { left: Dim::Px(23.0), ..Edges::all(Dim::Px(0.0)) };
            let link = Style { align_self: Some(Align::Start), margin, shrink: 0.0, ..flow() };
            scene.set_style(banner.link.node, shown(link, raise));
            let words_of = warning.as_ref().map(warning_words).unwrap_or_default();
            scene.set_content(banner.text, para(&words_of, 12.5, white(0.8)));
        }
    }

    // Redraws the section from the stores' current overview.
    fn redraw(&mut self, cx: &mut Cx) {
        if let Some(overview) = cx.stores.shaders.overview.clone() {
            self.update(cx, &overview);
        }
    }

    // Handles drag timers, the head card, the warning link, picking and Up next, giving back what it asks the view.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<Ask> {
        if let Event::Timer(id) = event {
            if self.picking.drag.as_ref().is_some_and(|drag| drag.settle == Some(*id)) {
                self.land(cx);
                return Some(Ask::Took);
            }
            if self.picking.release == Some(*id) {
                self.release(cx);
                return Some(Ask::Took);
            }
        }
        if self.head.as_mut().is_some_and(|head| head.event(cx, event)) {
            return Some(Ask::Took);
        }
        if let Some(banner) = self.warning.as_mut() {
            if banner.link.event(cx, event).is_some() {
                return Some(Ask::Options);
            }
        }
        self.next_event(cx, event).then_some(Ask::Took)
    }

    // Handles Up next's links, buttons, picking, keyboard reorder and drag events, telling whether it took one.
    fn next_event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        let queue = cx.stores.shaders.queue.clone();
        let waiting = self.waiting(&queue);
        let ids: Vec<String> = waiting.iter().map(|item| item.game_id.clone()).collect();
        let Some(next) = self.next.as_mut() else {
            return false;
        };
        next.summary.event(cx, event);
        next.clear.0.event(cx, event);
        if !waiting.is_empty() && next.clear.1.event(cx, event).is_some() {
            clear_queue(cx);
            return true;
        }
        if next.add.event(cx, event).is_some() {
            add_ready(cx);
            return true;
        }
        let mut asked = None;
        for row in next.rows.iter_mut() {
            row.grip.event(cx, event);
            row.note_hint.event(cx, event);
            row.icon.event(cx, event);
            if row.top.event(cx, event).is_some() {
                asked = Some((row.id.clone(), Some(0)));
            } else if row.remove.event(cx, event).is_some() {
                asked = Some((row.id.clone(), None));
            }
            if let Event::Sized { node, rect } = event {
                if *node == row.node {
                    row.laid = Some(*rect);
                }
            }
        }
        match asked {
            Some((id, Some(to))) => {
                order_queue(cx, reordered_ids(&ids, &id, to));
                return true;
            }
            Some((id, None)) => {
                remove_from_queue(cx, &id);
                return true;
            }
            None => {}
        }
        match event {
            Event::Key(key) if self.picking.drag.is_none() => {
                let Some(at) = self.focused_row(cx) else {
                    return false;
                };
                let Some(to) = key_target(key, at, ids.len()) else {
                    return false;
                };
                order_queue(cx, reordered_ids(&ids, &ids[at], to as isize));
                let offset = usize::from(queue_head(&queue).is_some());
                let vars = [
                    game_arg(&shader_game_name(&ids[at])),
                    ("position", Arg::Number((to + 1 + offset) as f64)),
                    ("total", Arg::Number((ids.len() + offset) as f64)),
                ];
                access::announce(cx.ui, cx.window, &tv("shaders.queue.moved", &vars), Live::Polite);
                true
            }
            Event::Drag { node, phase, y, .. } => {
                let Some(at) = next.rows.iter().position(|row| row.owns(*node)) else {
                    return false;
                };
                self.dragged(cx, at, *phase, *y, &waiting);
                true
            }
            _ => false,
        }
    }

    // Gives the index of the waiting row that holds the focus, or nothing.
    fn focused_row(&mut self, cx: &mut Cx) -> Option<usize> {
        let focused = cx.scene().and_then(|scene| focus::focused(scene))?;
        self.next.as_ref()?.rows.iter().position(|row| row.holds_focus(focused))
    }

    // Gives the list's top on screen, or zero when it is not laid out.
    fn list_top(&self, cx: &mut Cx) -> f32 {
        let list = self.next.as_ref().map(|next| next.list);
        list.and_then(|list| cx.scene().and_then(|scene| scene.bounds(list))).map_or(0.0, |rect| rect.y)
    }

    // Starts, moves or drops a drag on the given row, needing at least two waiting games to start.
    fn dragged(&mut self, cx: &mut Cx, at: usize, phase: Phase, y: f32, waiting: &[ShaderQueueItem]) {
        let Some(id) = self.next.as_ref().and_then(|next| next.rows.get(at)).map(|row| row.id.clone()) else {
            return;
        };
        match phase {
            Phase::Start if waiting.len() >= 2 => {
                if self.picking.drag.as_ref().is_some_and(|drag| drag.settle.is_some()) {
                    self.land(cx);
                }
                let list_at = self.list_top(cx);
                self.picking.drag = Some(Reorder::new(id, y, list_at));
            }
            Phase::Start => {}
            Phase::Move => self.pulled(cx, y, waiting),
            Phase::End | Phase::Cancel => self.dropped(cx),
        }
    }

    // Picks the row up once it moves 4 px, then moves it with the pointer and steps the others aside.
    fn pulled(&mut self, cx: &mut Cx, y: f32, waiting: &[ShaderQueueItem]) {
        let (Some(next), Some(drag)) =
            (self.next.as_ref(), self.picking.drag.as_mut().filter(|drag| drag.settle.is_none()))
        else {
            return;
        };
        match drag.lift(y, next.rows.iter().map(|row| row.laid)) {
            Lifting::Short => return,
            Lifting::Lost => {
                self.picking.drag = None;
                return;
            }
            Lifting::Lifted => self.picking.held = Some(waiting.to_vec()),
            Lifting::Held => {}
        }
        let mut list_now = drag.mark;
        if let Some(scene) = cx.scene() {
            if let Some(scroller) = scroll::nearest(scene, next.list) {
                scroll::edge_scroll(scene, scroller, y);
            }
            list_now = scene.bounds(next.list).map_or(list_now, |rect| rect.y);
        }
        let scrolled = drag.mark - list_now;
        let Some(from) = next.rows.iter().position(|row| row.id == drag.id) else {
            return;
        };
        let Some(held) = drag.follow(from, y, scrolled) else {
            return;
        };
        let shift = css_curve(EASE_OUT_SOFT, SHIFT_MS);
        let nodes: Vec<NodeId> = next.rows.iter().map(|row| row.node).collect();
        if let Some(scene) = cx.scene() {
            for (index, node) in nodes.into_iter().enumerate() {
                if index == from {
                    scene.set(node, Property::OffsetY, held.offset);
                    scene.set(node, Property::Scale, LIFT_SCALE);
                } else {
                    scene.animate(node, &[(Property::OffsetY, shift_for(&held, index))], shift);
                }
            }
        }
        self.redraw(cx);
    }

    // Settles a moved row into its new place, or ends a drag that never moved.
    fn dropped(&mut self, cx: &mut Cx) {
        let Some(drag) = self.picking.drag.as_mut() else {
            return;
        };
        let Some(held) = drag.rest() else {
            self.picking.drag = None;
            return;
        };
        if reduced() {
            return self.land(cx);
        }
        let node = self.next.as_ref().and_then(|next| next.rows.get(held.from)).map(|row| row.node);
        if let (Some(node), Some(scene)) = (node, cx.scene()) {
            let settle = css_curve(EASE_OUT_SOFT, SETTLE_MS);
            scene.animate(node, &[(Property::OffsetY, held.offset), (Property::Scale, 1.0)], settle);
        }
        let timer = cx.timer(Duration::from_millis(u64::from(SETTLE_MS)));
        if let Some(drag) = self.picking.drag.as_mut() {
            drag.settle = Some(timer);
        }
    }

    // Puts every row back in place and sends the new order, or keeps the old list a moment longer.
    fn land(&mut self, cx: &mut Cx) {
        let Some(drag) = self.picking.drag.take() else {
            return;
        };
        let list = self.picking.held.take().unwrap_or_default();
        let nodes: Vec<NodeId> = self.next.iter().flat_map(|next| next.rows.iter().map(|row| row.node)).collect();
        if let Some(scene) = cx.scene() {
            for node in nodes {
                scene.set(node, Property::OffsetY, 0.0);
                scene.set(node, Property::Scale, 1.0);
            }
        }
        match drag.landed() {
            Some(held) => {
                let ids: Vec<String> = list.into_iter().map(|item| item.game_id).collect();
                order_queue(cx, reordered_ids(&ids, &drag.id, held.to as isize));
            }
            None if !list.is_empty() => {
                self.picking.held = Some(list);
                self.picking.release = Some(cx.timer(Duration::from_millis(DRAG_RELEASE_MS)));
            }
            None => {}
        }
        self.redraw(cx);
    }

    // Stops showing the held list once the drag is over and redraws.
    fn release(&mut self, cx: &mut Cx) {
        self.picking.release = None;
        if self.picking.drag.as_ref().is_some_and(|drag| drag.moved) {
            return;
        }
        self.picking.held = None;
        self.redraw(cx);
    }
}

// Gives the waiting list's style, under a hairline and left out of layout while empty.
fn list_style(on: bool) -> Style {
    shown(Style { padding: ruled(Edges::all(0.0), true, false), ..column(0.0) }, on)
}

// ------------ Shader Cards ------------
// The pieces the shader views share: the group boxes, the text sizes, the status colours, game icons, the live
// progress fill and link buttons.

pub const EMERALD: Color = Color { r: 110, g: 231, b: 183, a: 1.0 };
pub const BLUE: Color = Color { r: 147, g: 197, b: 253, a: 1.0 };

const FILL_MS: u32 = 300;
const SLIVER: f32 = 1.5;
const RISE_MS: u32 = 260;
const RISE_STEP_MS: u64 = 50;

// ------------ Words And Colours ------------
// Text in the shader views, the colours each status tone is drawn in, and a node
// shown or left out of layout.

// Builds a text look in the sans font at the given size, weight and colour.
pub fn words(text: &str, size: f32, weight: u16, color: Color) -> TextLook {
    label(text, super::sans(size, weight), color)
}

// Builds a single text line that ends in an ellipsis when it runs out of room.
pub fn line(text: &str, size: f32, weight: u16, color: Color) -> Content {
    let mut look = words(text, size, weight, color);
    look.trim = Trim::Ellipsis;
    Content::Text(look)
}

// Builds a wrapping paragraph with snug line spacing.
pub fn para(text: &str, size: f32, color: Color) -> Content {
    let mut look = words(text, size, 400, color);
    (look.wrap, look.line_height) = (Some(100_000.0), super::LEADING_SNUG);
    Content::Text(look)
}

// Builds wrapping text with the normal line spacing.
pub fn prose(text: &str, size: f32, color: Color) -> Content {
    let mut look = words(text, size, 400, color);
    look.wrap = Some(100_000.0);
    Content::Text(look)
}

// Turns on tabular figures for a text look and gives it back as content.
pub fn tabular(mut look: TextLook) -> Content {
    look.tabular = true;
    Content::Text(look)
}

// Shows a style or takes it out of layout.
pub fn shown(style: Style, on: bool) -> Style {
    Style { display: if on { Display::Flex } else { Display::None }, ..style }
}

// Gives a flow style allowed to shrink below its content's width.
pub fn grown() -> Style {
    Style { min: (Dim::Px(0.0), Dim::Auto), ..flow() }
}

// Gives a centred row style with the given gap.
pub fn row(gap: f32) -> Style {
    Style { direction: Direction::Row, align: Align::Center, gap: (gap, 0.0), ..flow() }
}

// Returns a column style with the given gap between children.
pub fn column(gap: f32) -> Style {
    Style { direction: Direction::Column, gap: (0.0, gap), ..flow() }
}

// Formats a count the way the shader views show numbers.
pub fn num(n: f64) -> String {
    fmt_count(n)
}

// Builds the game name argument for translated text.
pub fn game_arg(name: &str) -> (&'static str, Arg) {
    ("game", Arg::Text(name.to_string()))
}

// Gives a margin with only the given top space.
pub fn above(px: f32) -> Edges<Dim> {
    Edges { top: Dim::Px(px), ..Edges::all(Dim::Px(0.0)) }
}

// ------------ Planting ------------
// Small builders every Shaders view plants with: hairlines and the room a border takes beside the padding.
// Also the icon button looks, the status dot, the icon tile and the amber warning line with its triangle.

// Adds a node with its content and style in one step.
pub fn put(scene: &mut Scene, parent: NodeId, content: Content, style: Style) -> NodeId {
    let node = scene.add(parent, content);
    scene.set_style(node, style);
    node
}

// Builds a filled box with a faint hairline on the top or bottom, or none.
pub fn rule(top: bool, bottom: bool, fill: Color) -> BoxLook {
    let sides = Sides { top, right: false, bottom, left: false };
    let border = (top || bottom).then_some(Border { width: 1.0, color: white(0.06), sides, dashed: false });
    BoxLook { fill: Fill::Solid(fill), border, ..BoxLook::default() }
}

// Adds the pixel a top or bottom hairline takes to the padding.
pub fn ruled(padding: Edges<f32>, top: bool, bottom: bool) -> Edges<f32> {
    let room = |on: bool| if on { 1.0 } else { 0.0 };
    Edges { top: padding.top + room(top), bottom: padding.bottom + room(bottom), ..padding }
}

// Adds the pixel a full border takes to every side of the padding.
pub fn framed(padding: Edges<f32>) -> Edges<f32> {
    Edges { top: padding.top + 1.0, right: padding.right + 1.0, bottom: padding.bottom + 1.0, left: padding.left + 1.0 }
}

// Gives the plain 30 px icon button look that brightens under the pointer.
pub fn icon_look() -> IconLook {
    let ink = Ink { rest: white(0.7), hover: white(1.0) };
    IconLook { side: 30.0, radius: 8.0, fill: white(0.0), hover_fill: white(0.1), ink, ..IconLook::default() }
}

// Builds a still icon of the given shape and size.
pub fn glyph(shape: &'static [&'static str], size: f32) -> Option<Icon> {
    Some(Icon { shape, size, spin: false })
}

// Plants a round 7 px status dot in the given colour.
pub fn status_dot(scene: &mut Scene, parent: NodeId, color: Color) -> NodeId {
    let style = Style { size: (Dim::Px(7.0), Dim::Px(7.0)), shrink: 0.0, ..flow() };
    put(scene, parent, Content::Box(plate(color, None, 3.5)), style)
}

// Starts the dot's pulse, or stops it and leaves it fully shown.
pub fn set_pulse(scene: &mut Scene, node: NodeId, on: bool) {
    if on {
        pulse(scene, node);
    } else {
        scene.stop(node, Property::Opacity);
        scene.set(node, Property::Opacity, 1.0);
    }
}

// Plants an icon centred on a rounded tile of the given side, corner and fill.
pub fn icon_tile(scene: &mut Scene, parent: NodeId, (side, radius, fill): (f32, f32, Color), icon: Icon) -> NodeId {
    let style = Style {
        size: (Dim::Px(side), Dim::Px(side)),
        align: Align::Center,
        justify: Align::Center,
        shrink: 0.0,
        ..flow()
    };
    let tile = put(scene, parent, Content::Box(plate(fill, None, radius)), style);
    plant_icon(scene, tile, icon, white(0.7));
    tile
}

// Plants a warning triangle beside an empty text node and gives back both.
pub fn warning_line(scene: &mut Scene, parent: NodeId, size: f32, color: Color) -> (NodeId, NodeId) {
    let node = put(scene, parent, Content::Group, Style { align: Align::Start, gap: (8.0, 0.0), ..grown() });
    let icon = plant_icon(scene, node, Icon { shape: ALERT_TRIANGLE, size, spin: false }, color);
    let style = Style { margin: above(1.0), size: (Dim::Px(size), Dim::Px(size)), shrink: 0.0, ..flow() };
    scene.set_style(icon, style);
    let text = put(scene, node, plain_text(), Style { grow: 1.0, ..grown() });
    (node, text)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ToneInk {
    pub dot: Color,
    pub text: Color,
    pub color: Color,
}

// Gives the dot, text and fill colours a status tone is drawn in.
pub fn tone(tone: ShaderTone) -> ToneInk {
    let inked = |ink: Color, color: Color| ToneInk { dot: ink, text: ink, color };
    match tone {
        ShaderTone::Good => inked(EMERALD_300, EMERALD),
        ShaderTone::Warn => inked(AMBER_300, WARNING),
        ShaderTone::Info => inked(BLUE_300, BLUE),
        ShaderTone::Busy => ToneInk { dot: ACCENT_A, text: white(1.0), color: ACCENT_A },
        ShaderTone::Idle => ToneInk { dot: white(0.35), text: white(0.55), color: white(0.35) },
        ShaderTone::Bad => inked(RED_300, DANGER_SOFT),
    }
}

// ------------ Group Boxes ------------
// A pane is the faint rounded box every block sits in, its border taking 1 px of room; it dims to half while
// pre-compiling is off. A swatch is a little colour square.

// Plants the faint rounded box a block sits in, named for screen readers.
pub fn pane(scene: &mut Scene, parent: NodeId, name: &str) -> NodeId {
    let node = scene.add(parent, Content::Box(plate(white(0.05), Some((white(0.08), false)), RADIUS_UI)));
    scene.set_style(node, Style { direction: Direction::Column, padding: framed(Edges::all(0.0)), ..grown() });
    scene.set_access(node, Access::new(Role::Region, name));
    node
}

// Plants a pane already dimmed to half when pre-compiling is off.
pub fn held_pane(scene: &mut Scene, parent: NodeId, name: &str, master: bool) -> NodeId {
    let node = pane(scene, parent, name);
    if !master {
        scene.set(node, Property::Opacity, 0.5);
    }
    node
}

// Plants a small 9 px colour square.
pub fn swatch(scene: &mut Scene, parent: NodeId, color: Color) -> NodeId {
    let node = scene.add(parent, Content::Box(plate(color, None, 3.0)));
    scene.set_style(node, Style { size: (Dim::Px(9.0), Dim::Px(9.0)), shrink: 0.0, ..flow() });
    node
}

// Gives a column style with the given gap that may shrink below its content's width.
pub fn column_min(gap: f32) -> Style {
    Style { min: (Dim::Px(0.0), Dim::Auto), ..column(gap) }
}

// Gives a centred row style with the given gap that may shrink below its content's width.
pub fn row_min(gap: f32) -> Style {
    Style { min: (Dim::Px(0.0), Dim::Auto), ..row(gap) }
}

// ------------ Rise ------------
// The staggered entrance of the Options' blocks: each fades in and rises 8 px, 50 ms after the one before it. Under
// reduced motion the blocks are simply there.

// Plants a block that fades in and rises after its place in the stagger, or at once under reduced motion.
pub fn rise(scene: &mut Scene, parent: NodeId, index: usize) -> NodeId {
    let node = scene.add(parent, Content::Group);
    scene.set_style(node, Style { direction: Direction::Column, ..grown() });
    if reduced() {
        return node;
    }
    let delay = Duration::from_millis(RISE_STEP_MS * index as u64);
    scene.set(node, Property::Opacity, 0.0);
    scene.set(node, Property::OffsetY, 8.0);
    scene.animate_after(node, &[(Property::Opacity, 1.0)], fade(SOLID_FADE_MS), delay);
    scene.animate_after(node, &[(Property::OffsetY, 0.0)], Timed { curve: EASE_OUT_SOFT, ms: RISE_MS }, delay);
    node
}

// ------------ Card Link ------------
// A white text button that underlines under the pointer.

pub struct CardLink {
    pub node: NodeId,
    text: String,
    hovered: bool,
}

// Builds the link's white text, underlined while hovered.
fn link_look(text: &str, hovered: bool) -> TextLook {
    let mut look = words(text, 12.5, 500, white(1.0));
    if hovered {
        look.runs = vec![Run { range: 0..text.len(), underline: true, ink_underline: true, ..Run::default() }];
    }
    look
}

impl CardLink {
    // Plants a pressable white text link.
    pub fn plant(cx: &mut Cx, parent: NodeId, text: &str) -> CardLink {
        let Some(scene) = cx.scene() else {
            return CardLink { node: parent, text: text.to_string(), hovered: false };
        };
        let node = scene.add(parent, Content::Text(link_look(text, false)));
        scene.set_style(node, Style { align_self: Some(Align::Center), shrink: 0.0, ..flow() });
        scene.set_input(node, pressable(Focus::Stop, false));
        scene.set_access(node, Access::new(Role::Button, text));
        CardLink { node, text: text.to_string(), hovered: false }
    }

    // Changes the link's text when it differs.
    pub fn set(&mut self, cx: &mut Cx, text: &str) {
        if text == self.text {
            return;
        }
        self.text = text.to_string();
        if let Some(scene) = cx.scene() {
            scene.set_content(self.node, Content::Text(link_look(text, self.hovered)));
            scene.set_access(self.node, Access::new(Role::Button, text));
        }
    }

    // Underlines the link under the pointer and tells when it was pressed.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<()> {
        if let Event::Hover { node, on } = event {
            if *node == self.node {
                self.hovered = *on;
                let look = link_look(&self.text, self.hovered);
                cx.scene()?.set_content(self.node, Content::Text(look));
            }
            return None;
        }
        crate::views::widgets::activated(cx, self.node, event).then_some(())
    }
}

// ------------ Game Icon ------------
// A game's icon (its custom one when set) with a faint ring, rounder as it grows, swapped for the stock icon when the
// custom one fails to load, and dimmed when asked.

// Gives the icon's corner radius, rounder for larger icons.
pub fn icon_radius(size: f32) -> f32 {
    if size >= 40.0 {
        12.0
    } else if size >= 36.0 {
        10.0
    } else if size >= 32.0 {
        9.0
    } else {
        8.0
    }
}

pub struct GameIcon {
    pub node: NodeId,
    image: Option<NodeId>,
    id: String,
    size: f32,
    pictured: Option<Source>,
    failed: Option<Source>,
}

impl GameIcon {
    // Plants a game's icon in its ringed tile, dimmed when asked.
    pub fn plant(cx: &mut Cx, parent: NodeId, id: &str, size: f32, dim: bool) -> GameIcon {
        let mut icon = GameIcon { node: parent, image: None, id: id.to_string(), size, pictured: None, failed: None };
        let wanted = icon.wanted(cx);
        let Some(scene) = cx.scene() else {
            return icon;
        };
        let radius = Corners::all(icon_radius(size));
        let ring = BoxLook { fill: Fill::None, radius, shadows: JOB_ICON.to_vec(), ..BoxLook::default() };
        icon.node = scene.add(parent, Content::Box(ring));
        let side = (Dim::Px(size), Dim::Px(size));
        scene.set_style(icon.node, Style { size: side, shrink: 0.0, ..flow() });
        scene.set_clip(icon.node, Clip::Rounded(radius));
        scene.set_input(icon.node, Input { hit: Hit::None, ..Input::default() });
        icon.picture(scene, wanted);
        scene.set(icon.node, Property::Opacity, if dim { 0.55 } else { 1.0 });
        icon
    }

    // Gives the icon source to show, the stock icon when the custom one failed.
    fn wanted(&self, cx: &mut Cx) -> Option<Source> {
        let id = self.id.parse::<GameId>().ok()?;
        let source = icon_src_for(id, &cx.stores.customization.game_icons);
        match source {
            Some(source) if Some(&source) == self.failed.as_ref() => icon_fallback(id),
            other => other,
        }
    }

    // Swaps the shown picture when the wanted source changed, removing the old one.
    fn picture(&mut self, scene: &mut Scene, wanted: Option<Source>) {
        if wanted == self.pictured && (self.image.is_some() || wanted.is_none()) {
            return;
        }
        if let Some(old) = self.image.take() {
            scene.remove(old);
        }
        self.image = wanted.clone().map(|source| {
            let look = ImageLook { radius: Corners::all(icon_radius(self.size)), ..ImageLook::of(source) };
            let image = scene.add(self.node, Content::Image(look));
            let fill = Style { position: Position::Absolute, inset: Edges::all(Dim::Px(0.0)), ..Style::default() };
            scene.set_style(image, fill);
            scene.set_input(image, Input { hit: Hit::None, ..Input::default() });
            image
        });
        self.pictured = wanted;
    }

    // Points the icon at another game or dim state and updates its picture.
    pub fn set(&mut self, cx: &mut Cx, id: &str, dim: bool) {
        if id != self.id {
            self.id = id.to_string();
            self.failed = None;
        }
        let wanted = self.wanted(cx);
        if let Some(scene) = cx.scene() {
            self.picture(scene, wanted);
            scene.set(self.node, Property::Opacity, if dim { 0.55 } else { 1.0 });
        }
    }

    // Falls back to the stock icon when the custom picture fails to load.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        let Event::Image { node, ok: false } = event else {
            return false;
        };
        if Some(*node) != self.image {
            return false;
        }
        self.failed = self.pictured.clone();
        let wanted = self.wanted(cx);
        if let Some(scene) = cx.scene() {
            self.picture(scene, wanted);
        }
        true
    }
}

// ------------ Live Fill ------------
// The fill inside a progress track: once started it always shows a sliver, its width eases over 300 ms, it takes the
// accent gradient unless a colour is given, and it carries the moving sheen while its job works.

// Gives the fill width as a percent, at least a sliver once started and never past full.
pub fn live_width(value: f64) -> f32 {
    if value.is_nan() || value <= 0.0 {
        0.0
    } else {
        (value as f32).clamp(SLIVER, 100.0)
    }
}

// Plants a rounded progress track of the given height and watches its width.
pub fn track(scene: &mut Scene, parent: NodeId, height: f32) -> NodeId {
    let radius = pill(height);
    let node = scene.add(parent, Content::Box(BoxLook { radius, ..super::progress_track() }));
    scene.set_style(node, Style { size: (Dim::Auto, Dim::Px(height)), shrink: 0.0, ..flow() });
    scene.set_clip(node, Clip::Rounded(radius));
    scene.watch_size(node, true);
    node
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FillProps {
    pub value: f64,
    pub shimmer: bool,
    pub color: Option<Color>,
}

pub struct LiveFill {
    track: NodeId,
    fill: NodeId,
    shimmer: Option<Shimmer>,
    props: FillProps,
    width: Option<f32>,
}

// Builds the fill's look, the accent gradient unless a colour is given.
fn fill_look(color: Option<Color>, height: f32) -> BoxLook {
    let fill = color.map_or_else(super::progress_fill, Fill::Solid);
    BoxLook { fill, radius: pill(height), ..BoxLook::default() }
}

impl LiveFill {
    // Plants the progress fill inside a track, with its sheen when the job works.
    pub fn plant(cx: &mut Cx, track: NodeId, height: f32, props: FillProps) -> LiveFill {
        let mut live = LiveFill { track, fill: track, shimmer: None, props, width: None };
        if let Some(scene) = cx.scene() {
            live.fill = scene.add(track, Content::Box(fill_look(props.color, height)));
            scene.set_input(live.fill, Input { hit: Hit::None, ..Input::default() });
            scene.set_clip(live.fill, Clip::Rounded(pill(height)));
            scene.set_style(live.fill, fill_style(props.value));
        }
        live.sheen(cx);
        live
    }

    // Adds or removes the moving sheen to match whether the job is working.
    fn sheen(&mut self, cx: &mut Cx) {
        match (self.props.shimmer && self.props.value > 0.0, self.shimmer.take()) {
            (true, Some(kept)) => self.shimmer = Some(kept),
            (true, None) => self.shimmer = Some(Shimmer::plant(cx, self.fill)),
            (false, Some(gone)) => gone.remove(cx),
            (false, None) => {}
        }
    }

    // Eases the fill to a new value over 300 ms and recolours it when needed.
    pub fn set(&mut self, cx: &mut Cx, height: f32, props: FillProps) {
        if props == self.props {
            return;
        }
        let now = cx.now;
        let (from, to) = (live_width(self.props.value), live_width(props.value));
        let recoloured = props.color != self.props.color;
        self.props = props;
        if let Some(scene) = cx.scene() {
            if recoloured {
                scene.set_content(self.fill, Content::Box(fill_look(props.color, height)));
            }
            scene.set_style(self.fill, fill_style(props.value));
            if let Some(track) = self.width.filter(|_| from != to) {
                let moving = scene.value(self.fill, Property::EdgeRight, now);
                scene.set(self.fill, Property::EdgeRight, (from - to) / 100.0 * track + moving);
                scene.animate(self.fill, &[(Property::EdgeRight, 0.0)], css_curve(EASE_OUT, FILL_MS));
            }
        }
        self.sheen(cx);
    }

    // Records the track's width and passes events to the sheen.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        if let Event::Sized { node, rect } = event {
            if *node == self.track {
                self.width = Some(rect.w);
                return true;
            }
        }
        self.shimmer.as_mut().is_some_and(|shimmer| shimmer.event(cx, event))
    }
}

// Gives the fill's absolute style at the value's width.
fn fill_style(value: f64) -> Style {
    let inset = Edges { top: Dim::Px(0.0), right: Dim::Auto, bottom: Dim::Px(0.0), left: Dim::Px(0.0) };
    Style { position: Position::Absolute, inset, size: (Dim::Pct(live_width(value)), Dim::Auto), ..Style::default() }
}

// ------------ Shader Actions ------------
// Everything the shader views ask the backend to do, with confirm dialogs for recording, clearing and deleting.
// Settings and clearing refresh the overview after, queue changes wait for the queue event, a reorder shows at once.

// ------------ The Overview Read ------------
// Each read is numbered; only the newest one may set the overview or say it failed to load, and either change
// marks the shaders bit so the views redraw.

#[derive(Default)]
pub struct Fetch {
    latest: u64,
    pub failed: bool,
}

// Reads the shader overview and stores it only when this is still the newest read, then calls back.
pub fn refresh(cx: &mut Cx, fresh: bool, then: impl FnOnce(&mut Cx, Option<&ShaderOverview>) + 'static) {
    let fetch = cx.ui.slot::<Fetch>();
    fetch.latest += 1;
    let request = fetch.latest;
    let requested_at = now_ms();
    get_shader_overview(cx, fresh, move |cx, _, next| {
        let fetch = cx.ui.slot::<Fetch>();
        if fetch.latest == request {
            let failed = next.is_none();
            if fetch.failed != failed {
                fetch.failed = failed;
                cx.stores.changed.insert(Changed::SHADERS);
            }
            if let Some(overview) = next.clone() {
                if cx.stores.shaders.set_overview(overview, requested_at) {
                    cx.stores.changed.insert(Changed::SHADERS);
                }
            }
        }
        then(cx, next.as_ref());
    });
}

// Reads the shader overview again without forcing a fresh scan.
fn then_refresh(cx: &mut Cx) {
    refresh(cx, false, |_, _| {});
}

// ------------ Compiling ------------

// Adds one game to the compile queue and starts the queue when nothing compiles.
pub fn compile(cx: &mut Cx, game_id: &str) {
    let idle = queue_head(&cx.stores.shaders.queue).is_none();
    add_to_shader_queue(cx, vec![game_id.to_string()], move |cx, _, _| {
        if idle {
            start_queue(cx);
        }
    });
}

// Adds every game that is ready to the compile queue and starts it.
pub fn compile_ready(cx: &mut Cx) {
    add_ready_shaders(cx, |cx, _, _| start_queue(cx));
}

// Adds every game whose shaders are ready to compile to the queue.
pub fn add_ready(cx: &mut Cx) {
    add_ready_shaders(cx, |_, _, _| {});
}

// ------------ A Game's Own Settings ------------

// Saves one of a game's own shader settings and reads the overview again.
fn set_game(cx: &mut Cx, game_id: &str, key: &str, value: serde_json::Value) {
    set_config_value(cx, &format!("games.{game_id}.{key}"), value, |cx, _, _| then_refresh(cx));
}

// Turns shader pre-compilation on or off for a game.
pub fn set_enabled(cx: &mut Cx, game_id: &str, on: bool) {
    set_game(cx, game_id, "shaderPrecompile", json!(on));
}

// Gives the game name argument the confirm dialogs use.
fn game_var(game_id: &str) -> [(&'static str, Arg); 1] {
    [("game", Arg::Text(shader_game_name(game_id)))]
}

// Turns recording off at once, or asks the user to confirm before turning it on.
pub fn set_record(cx: &mut Cx, game_id: &str, on: bool) {
    let id = game_id.to_string();
    if !on {
        return set_game(cx, &id, "shaderRecord", json!(false));
    }
    let vendor = cx.stores.shaders.overview.as_ref().and_then(|overview| overview.gpu.as_ref()).map(|gpu| gpu.vendor);
    let message = record_consent_key(&cx.stores.settings.values, vendor);
    let confirm = Confirm {
        title: tv("shaders.record.confirmTitle", &game_var(game_id)),
        message: tv(message, &game_var(game_id)),
        confirm_label: Some(t("shaders.record.confirm")),
        cancel_label: None,
        danger: true,
        on_confirm: Rc::new(move |cx, _| set_game(cx, &id, "shaderRecord", json!(true))),
    };
    open_confirm(cx.stores, confirm);
}

// Turns the traversal fix off at once, or asks the user to confirm the ban risk before turning it on.
pub fn set_traversal(cx: &mut Cx, game_id: &str, on: bool) {
    let id = game_id.to_string();
    if !on {
        return set_game(cx, &id, "shaderTraversal", json!(false));
    }
    let confirm = Confirm {
        title: tv("shaders.traversal.confirmTitle", &game_var(game_id)),
        message: tv("shaders.traversal.confirmMessage", &game_var(game_id)),
        confirm_label: Some(t("shaders.traversal.confirm")),
        cancel_label: None,
        danger: true,
        on_confirm: Rc::new(move |cx, _| set_game(cx, &id, "shaderTraversal", json!(true))),
    };
    open_confirm(cx.stores, confirm);
}

// Asks the user to confirm, then clears a game's compiled shaders and reads the overview again.
pub fn clear(cx: &mut Cx, game_id: &str) {
    let id = game_id.to_string();
    let confirm = Confirm {
        title: tv("shaders.row.clearConfirmTitle", &game_var(game_id)),
        message: tv("shaders.row.clearConfirmMessage", &game_var(game_id)),
        confirm_label: Some(t("shaders.row.clear")),
        cancel_label: None,
        danger: true,
        on_confirm: Rc::new(move |cx, _| clear_shaders(cx, &id, |cx, _, _| then_refresh(cx))),
    };
    open_confirm(cx.stores, confirm);
}

// Asks the user to confirm, then deletes a game's shader recording and reads the overview again.
pub fn delete_recording(cx: &mut Cx, game_id: &str) {
    let id = game_id.to_string();
    let confirm = Confirm {
        title: tv("shaders.record.deleteConfirmTitle", &game_var(game_id)),
        message: tv("shaders.record.deleteConfirmMessage", &game_var(game_id)),
        confirm_label: Some(t("shaders.record.delete")),
        cancel_label: None,
        danger: true,
        on_confirm: Rc::new(move |cx, _| delete_shader_recording(cx, &id, |cx, _, _| then_refresh(cx))),
    };
    open_confirm(cx.stores, confirm);
}

// ------------ The Queue ------------

// Asks the backend to start the compile queue.
pub fn start_queue(cx: &mut Cx) {
    start_shader_queue(cx, |_, _, _| {});
}

// Pauses or resumes the compile queue.
pub fn pause_queue(cx: &mut Cx, paused: bool) {
    pause_shader_queue(cx, paused, |_, _, _| {});
}

// Empties the whole compile queue.
pub fn clear_queue(cx: &mut Cx) {
    clear_shader_queue(cx, None, |_, _, _| {});
}

// Takes one game out of the compile queue.
pub fn remove_from_queue(cx: &mut Cx, game_id: &str) {
    remove_from_shader_queue(cx, game_id, |_, _, _| {});
}

// Shows the queue in its new order right away and sends the order to the backend.
pub fn order_queue(cx: &mut Cx, game_ids: Vec<String>) {
    let ordered = ordered_queue(&cx.stores.shaders.queue, &game_ids);
    if cx.stores.shaders.set_queue(ordered) {
        cx.stores.changed.insert(Changed::SHADERS);
    }
    order_shader_queue(cx, game_ids, |_, _, _| {});
}

// ------------ Shader Charts ------------
// The 8 px stacked bar of the driver's cache against a total or a limit.

const BAR_H: f32 = 8.0;
const GROW_MS: u32 = 1000;
const SEGMENT_GAP: f32 = 2.0;

// ------------ Stacked Bar ------------
// The parts side by side in one well, as wide together as their total is of `max`, each at least 3 px, 2 px apart;
// the well's round ends clip them. It grows in from the left when it first shows.

#[derive(Clone, Debug, PartialEq)]
pub struct ChartPart {
    pub key: String,
    pub value: f64,
    pub color: Color,
}

// Gives the bar's width as the percent its parts' total is of the maximum, zero when there is none.
pub fn stack_width(parts: &[ChartPart], max: f64) -> f32 {
    let total: f64 = parts.iter().map(|part| part.value.max(0.0)).sum();
    if max <= 0.0 {
        return 0.0;
    }
    let share = total / max * 100.0;
    (if share.is_finite() { share } else { 0.0 }).clamp(0.0, 100.0) as f32
}

pub struct StackBar {
    pub node: NodeId,
    inner: NodeId,
    segments: Vec<NodeId>,
    drawn: Option<(Vec<ChartPart>, f64, String)>,
}

impl StackBar {
    // Plants an empty stacked bar in its rounded well, growing in from the left unless motion is reduced.
    pub fn plant(cx: &mut Cx, parent: NodeId) -> StackBar {
        let Some(scene) = cx.scene() else {
            return StackBar { node: parent, inner: parent, segments: Vec::new(), drawn: None };
        };
        let radius = pill(BAR_H);
        let node = scene.add(parent, Content::Box(BoxLook { radius, ..super::progress_track() }));
        scene.set_style(node, Style { size: (Dim::Auto, Dim::Px(BAR_H)), shrink: 0.0, ..flow() });
        scene.set_clip(node, Clip::Rounded(radius));
        let inner = scene.add(node, Content::Group);
        scene.set_input(inner, Input { hit: Hit::None, ..Input::default() });
        scene.set_origin(inner, (0.0, 0.5));
        if !reduced() {
            scene.set(inner, Property::ScaleX, 0.0);
            scene.animate(inner, &[(Property::ScaleX, 1.0)], Timed { curve: EASE_OUT_SOFT, ms: GROW_MS });
        }
        StackBar { node, inner, segments: Vec::new(), drawn: None }
    }

    // Draws the bar's parts against the maximum with its screen reader label.
    pub fn set(&mut self, cx: &mut Cx, parts: Vec<ChartPart>, max: f64, label: &str) {
        if let Some(scene) = cx.scene() {
            self.draw(scene, parts, max, label);
        }
    }

    // Redraws the bar's segments only when the parts, maximum or label changed, skipping empty parts.
    fn draw(&mut self, scene: &mut Scene, parts: Vec<ChartPart>, max: f64, label: &str) {
        let wanted = (parts, max, label.to_string());
        if self.drawn.as_ref() == Some(&wanted) {
            return;
        }
        let (parts, max, label) = wanted;
        let width = stack_width(&parts, max);
        let style =
            Style { direction: Direction::Row, gap: (SEGMENT_GAP, 0.0), size: (Dim::Pct(width), Dim::Auto), ..flow() };
        scene.set_style(self.inner, style);
        scene.set_access(self.node, Access::new(Role::Image, &label));
        let shown_parts: Vec<&ChartPart> = parts.iter().filter(|part| part.value > 0.0).collect();
        while self.segments.len() > shown_parts.len() {
            if let Some(gone) = self.segments.pop() {
                scene.remove(gone);
            }
        }
        while self.segments.len() < shown_parts.len() {
            let segment = scene.add(self.inner, Content::Box(BoxLook::default()));
            self.segments.push(segment);
        }
        for (segment, part) in self.segments.iter().zip(&shown_parts) {
            scene.set_content(*segment, Content::Box(BoxLook { fill: Fill::Solid(part.color), ..BoxLook::default() }));
            let style = Style {
                grow: part.value as f32,
                shrink: 1.0,
                basis: Dim::Px(0.0),
                min: (Dim::Px(3.0), Dim::Auto),
                ..flow()
            };
            scene.set_style(*segment, style);
        }
        self.drawn = Some((parts, max, label));
    }
}

// ------------ Shader Options ------------
// The dialog the Shaders group and Raise the limit open: the graphics card and sharing under its title, then the
// master switch, when to compile, sharing and the driver's shader cache. Every row is a title, one line and a control.

const OPTIONS_WIDTH: f32 = 560.0;
const SAID_FOR: Duration = Duration::from_secs(6);

// ------------ The Rows ------------
// Each option, the setting it saves (the cache size goes through the backend instead), its words, and whether it
// rests while pre-compiling is off.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Opt {
    Master,
    BeforeLaunch,
    Background,
    ShareDownload,
    ShareUpload,
    CacheSize,
}

const GROUPS: [(Option<&str>, &[Opt]); 4] = [
    (None, &[Opt::Master]),
    (Some("shaders.options.groups.compiling"), &[Opt::BeforeLaunch, Opt::Background]),
    (Some("shaders.options.groups.sharing"), &[Opt::ShareDownload, Opt::ShareUpload]),
    (Some("shaders.cache.title"), &[Opt::CacheSize]),
];

impl Opt {
    // Gives the setting an option saves, empty for the cache size the backend handles.
    fn key(self) -> &'static str {
        match self {
            Opt::Master => "shaderPrecompile",
            Opt::BeforeLaunch => "shaderBeforeLaunch",
            Opt::Background => "shaderBackground",
            Opt::ShareDownload => "shaderShareDownload",
            Opt::ShareUpload => "shaderShareUpload",
            Opt::CacheSize => "",
        }
    }

    // Gives the translation keys of an option's title and description.
    fn words(self) -> (&'static str, &'static str) {
        match self {
            Opt::Master => ("shaders.options.precompile.title", "shaders.options.precompile.description"),
            Opt::BeforeLaunch => ("shaders.options.beforeLaunch.title", "shaders.options.beforeLaunch.description"),
            Opt::Background => ("shaders.options.background.title", "shaders.options.background.description"),
            Opt::ShareDownload => ("shaders.options.shareDownload.title", "shaders.options.shareDownload.description"),
            Opt::ShareUpload => ("shaders.options.shareUpload.title", "shaders.options.shareUpload.description"),
            Opt::CacheSize => ("shaders.options.cacheSize.title", "shaders.options.cacheSize.description"),
        }
    }

    // Tells whether an option is greyed out while pre-compiling is off.
    fn rests_while_off(self) -> bool {
        matches!(self, Opt::BeforeLaunch | Opt::Background | Opt::ShareDownload | Opt::ShareUpload)
    }
}

// ------------ The Cache Row ------------
// NVIDIA's limit is picked from a list, AMD's fixed and Intel's per game sizes are only shown, else no row.

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum CacheShape {
    Choose,
    Fixed(f64),
    PerGame(f64),
    Hidden,
}

// Keeps a number only when it is set, nonzero and not NaN, and gives nothing otherwise.
fn truthy(n: Option<f64>) -> Option<f64> {
    n.filter(|n| *n != 0.0 && !n.is_nan())
}

// Tells how the cache size row shows: a choice, a fixed size, a per game size, or hidden.
pub fn cache_shape(overview: &ShaderOverview) -> CacheShape {
    let cache = &overview.cache;
    if let Some(bytes) = truthy(cache.fixed_cap_bytes) {
        CacheShape::Fixed(bytes)
    } else if let Some(bytes) = truthy(cache.game_cap_bytes) {
        CacheShape::PerGame(bytes)
    } else if cache.can_change {
        CacheShape::Choose
    } else {
        CacheShape::Hidden
    }
}

// ------------ What A Row Shows ------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OptionShape {
    Toggle,
    Select,
    Text,
    Hidden,
}

#[derive(Clone, Debug, PartialEq)]
struct Model {
    shape: OptionShape,
    title: String,
    description: String,
    rests: bool,
    disabled: bool,
    value: String,
    options: Vec<(String, String)>,
}

// Gives a setting's saved value, or its default when it was never saved.
fn value_of(cx: &Cx, id: &str) -> String {
    let saved = cx.stores.settings.values.get(id).cloned();
    saved.or_else(|| default_value(id).map(str::to_string)).unwrap_or_default()
}

// Lists the choices for the before launch or background option.
fn mode_options(opt: Opt) -> Vec<(String, String)> {
    match opt {
        Opt::BeforeLaunch => BEFORE_LAUNCH_MODES
            .iter()
            .map(|value| (value.to_string(), t(&format!("settings.items.shaderBeforeLaunch.options.{value}"))))
            .collect(),
        _ => {
            let option =
                |value: ShaderBackground| t(&format!("settings.items.shaderBackground.options.{}", value.as_str()));
            BACKGROUND_MODES.iter().map(|value| (value.as_str().to_string(), option(*value))).collect()
        }
    }
}

// Works out what an option's row shows: its control, words, value, choices and whether it rests.
fn model(cx: &mut Cx, opt: Opt, overview: &ShaderOverview) -> Model {
    let (title, description) = opt.words();
    let on = master(&cx.stores.settings.values);
    let rests = opt.rests_while_off() && !on;
    let base = Model {
        shape: OptionShape::Toggle,
        title: t(title),
        description: t(description),
        rests,
        disabled: rests,
        value: value_of(cx, opt.key()),
        options: Vec::new(),
    };
    let toggle = |checked: bool| Model { value: checked.to_string(), ..base.clone() };
    match opt {
        Opt::Master => toggle(on),
        Opt::ShareDownload => toggle(base.value != "false"),
        Opt::ShareUpload => {
            let vendor = overview.gpu.as_ref().map(|gpu| gpu.vendor);
            Model { description: t(share_upload_key(vendor)), ..toggle(base.value != "false") }
        }
        Opt::BeforeLaunch => Model { shape: OptionShape::Select, options: mode_options(opt), ..base },
        Opt::Background => {
            let value = background_mode_of(Some(&base.value)).as_str().to_string();
            Model { shape: OptionShape::Select, options: mode_options(opt), value, ..base }
        }
        Opt::CacheSize => options_cache_model(cx, base, overview),
    }
}

// Works out the cache size row from the cache, with the last message while applying.
fn options_cache_model(cx: &mut Cx, base: Model, overview: &ShaderOverview) -> Model {
    let size = |bytes: f64| [("size", Arg::Text(fmt_bytes(bytes)))];
    match cache_shape(overview) {
        CacheShape::Fixed(bytes) => Model {
            shape: OptionShape::Text,
            value: fmt_bytes(bytes),
            description: t("shaders.options.cacheSize.fixed"),
            ..base
        },
        CacheShape::PerGame(bytes) => Model {
            shape: OptionShape::Text,
            value: tv("shaders.cache.perGame", &size(bytes)),
            description: t("shaders.options.cacheSize.perGame"),
            ..base
        },
        CacheShape::Choose => {
            let note = heard(cx);
            let value = note.asked.clone().unwrap_or_else(|| cache_size_value(overview.cache.limit.as_ref()));
            let description = if note.message.is_empty() { base.description.clone() } else { note.message };
            Model {
                shape: OptionShape::Select,
                options: cache_size_options(&value),
                value,
                description,
                disabled: note.busy,
                ..base
            }
        }
        CacheShape::Hidden => Model { shape: OptionShape::Hidden, ..base },
    }
}

// ------------ One Row ------------
// A setting card in a wrap that carries the hairline above it; the control is planted again when its shape changes,
// and a hidden row leaves layout.

enum Control {
    None,
    Toggle(Toggle),
    Select(Box<Select>),
    Text(NodeId),
}

// Builds a box with a faint top hairline, or a plain one.
fn rule_top(on: bool) -> BoxLook {
    let sides = Sides { top: true, right: false, bottom: false, left: false };
    let border = on.then_some(Border { width: 1.0, color: white(0.06), sides, dashed: false });
    BoxLook { border, ..BoxLook::default() }
}

// Gives a row wrap's style with room for its top hairline, left out of layout when hidden.
fn wrap_style(ruled_top: bool, visible: bool) -> Style {
    shown(Style { padding: ruled(Edges::all(0.0), ruled_top, false), ..column(0.0) }, visible)
}

struct Row {
    opt: Opt,
    wrap: NodeId,
    card: SettingCard,
    control: Control,
    shape: OptionShape,
}

impl Row {
    // Plants an empty, hidden row with its setting card.
    fn plant(cx: &mut Cx, parent: NodeId, opt: Opt) -> Option<Row> {
        let wrap =
            cx.scene().map(|scene| put(scene, parent, Content::Box(rule_top(false)), wrap_style(false, false)))?;
        let card = SettingCard::plant(cx, wrap, CardProps::default());
        Some(Row { opt, wrap, card, control: Control::None, shape: OptionShape::Hidden })
    }

    // Removes the row's old control and plants the one its new shape needs.
    fn replant(&mut self, cx: &mut Cx, model: &Model) {
        match std::mem::replace(&mut self.control, Control::None) {
            Control::Select(select) => select.remove(cx),
            Control::Toggle(toggle) => toggle.remove(cx),
            Control::Text(node) => {
                cx.drop_node(node);
            }
            Control::None => {}
        }
        let parent = self.card.control;
        self.control = match model.shape {
            OptionShape::Toggle => Control::Toggle(Toggle::plant(cx, parent, ToggleProps::default())),
            OptionShape::Select => Control::Select(Box::new(Select::plant(cx, parent, SelectProps::default()))),
            OptionShape::Text => {
                cx.scene().map_or(Control::None, |scene| Control::Text(put(scene, parent, plain_text(), flow())))
            }
            OptionShape::Hidden => Control::None,
        };
        self.shape = model.shape;
    }

    // Updates the row's control, card words and hairline, planting a new control when the shape changed.
    fn update(&mut self, cx: &mut Cx, model: &Model, ruled_top: bool) {
        if model.shape != self.shape {
            self.replant(cx, model);
        }
        let aria = Some(model.title.clone());
        match &mut self.control {
            Control::Toggle(toggle) => {
                let props =
                    ToggleProps { checked: model.value == "true", disabled: model.disabled, aria, compact: false };
                toggle.set(cx, props);
            }
            Control::Select(select) => {
                let props = SelectProps {
                    value: model.value.clone(),
                    options: model.options.clone(),
                    disabled: model.disabled,
                    aria,
                };
                select.set(cx, props);
            }
            Control::Text(node) => {
                if let Some(scene) = cx.scene() {
                    scene.set_content(*node, tabular(words(&model.value, 13.0, 500, white(0.85))));
                }
            }
            Control::None => {}
        }
        let props = CardProps {
            title: model.title.clone(),
            description: Some(model.description.clone()),
            disabled: model.rests,
            ..CardProps::default()
        };
        self.card.set(cx, props);
        if let Some(scene) = cx.scene() {
            scene.set_content(self.wrap, Content::Box(rule_top(ruled_top)));
            scene.set_style(self.wrap, wrap_style(ruled_top, model.shape != OptionShape::Hidden));
        }
    }

    // Gives the value the user picked in the row's control, or nothing.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<crate::views::ipc::SettingValue> {
        match &mut self.control {
            Control::Toggle(toggle) => toggle.event(cx, event).map(crate::views::ipc::SettingValue::Flag),
            Control::Select(select) => select.event(cx, event).map(crate::views::ipc::SettingValue::Text),
            Control::Text(_) | Control::None => None,
        }
    }

    // Removes the row's dropdown so its open list does not linger.
    fn remove(self, cx: &mut Cx) {
        if let Control::Select(select) = self.control {
            select.remove(cx);
        }
    }
}

// ------------ Groups ------------
// Each group is an optional heading over a box of rows; the cache group also holds the cache's bar and legend. A group
// with nothing to show leaves layout.

struct Group {
    node: NodeId,
    heading: Option<(NodeId, &'static str)>,
    rows: Vec<Row>,
}

// Plants a group's block with its heading when it has one and its clipped box.
fn plant_group(cx: &mut Cx, parent: NodeId, heading: Option<&'static str>) -> Option<(NodeId, Option<NodeId>, NodeId)> {
    let scene = cx.scene()?;
    let node = put(scene, parent, Content::Group, column(0.0));
    let title = heading.map(|_| {
        let margin = Edges { top: Dim::Px(0.0), right: Dim::Px(4.0), bottom: Dim::Px(10.0), left: Dim::Px(4.0) };
        put(scene, node, plain_text(), Style { margin, ..flow() })
    });
    let pane = GroupBox::plant(cx, node, BoxProps::default()).node;
    Some((node, title, pane))
}

// ------------ The Dialog ------------

enum SheetOut {
    Took,
    Close,
}

struct OptionsSheet {
    modal: Modal,
    title: NodeId,
    subtitle: NodeId,
    close: IconButton,
    cloud: NodeId,
    cloud_dot: NodeId,
    cloud_text: NodeId,
    check: CardLink,
    pulsing: Option<bool>,
    groups: Vec<Group>,
    cache: Option<CacheView>,
}

// Builds the dialog's close cross.
fn close_props() -> IconButtonProps {
    let look = IconLook { side: 32.0, ink: Ink { rest: white(0.7), hover: white(1.0) }, ..IconLook::default() };
    let icon = Some(Icon { shape: X, size: 16.0, spin: false });
    IconButtonProps { label: t("common.close"), icon, look, placement: Placement::Bottom, ..IconButtonProps::default() }
}

// Gives the sharing line's style, left out of layout while there is no sharing status.
fn cloud_style(on: bool) -> Style {
    shown(Style { wrap: true, align: Align::Center, gap: (12.0, 4.0), min: (Dim::Px(0.0), Dim::Auto), ..flow() }, on)
}

impl OptionsSheet {
    // Opens the dialog with its head, sharing line, groups and rows, and puts the focus on the close cross.
    fn open(cx: &mut Cx) -> Option<OptionsSheet> {
        begin(cx);
        let mut modal = Modal::open(cx, ModalProps { width: OPTIONS_WIDTH, ..ModalProps::default() })?;
        let scene = cx.scene()?;
        let padding = Edges { top: 22.0, right: 24.0, bottom: 24.0, left: 24.0 };
        let parent = put(scene, modal.body, Content::Group, Style { padding, ..column(20.0) });
        let head =
            put(scene, parent, Content::Group, Style { align: Align::Start, justify: Align::Between, ..row(12.0) });
        let words_box = put(scene, head, Content::Group, Style { grow: 1.0, ..column_min(4.0) });
        let title = put(scene, words_box, plain_text(), grown());
        let subtitle = put(scene, words_box, plain_text(), grown());
        let cloud = put(scene, words_box, Content::Group, cloud_style(false));
        let status = put(scene, cloud, Content::Group, Style { min: (Dim::Px(0.0), Dim::Auto), ..row(8.0) });
        let cloud_dot = status_dot(scene, status, white(0.35));
        let cloud_text = put(scene, status, plain_text(), grown());
        let check = CardLink::plant(cx, cloud, &t("shaders.cloud.checkNow"));
        let close = IconButton::plant(cx, head, close_props());
        let mut groups = Vec::new();
        let mut cache = None;
        for (heading, opts) in GROUPS {
            let Some((node, title, pane)) = plant_group(cx, parent, heading) else {
                continue;
            };
            if opts.contains(&Opt::CacheSize) {
                cache = CacheView::plant(cx, pane);
            }
            let rows = opts.iter().filter_map(|opt| Row::plant(cx, pane, *opt)).collect();
            groups.push(Group { node, heading: title.zip(heading), rows });
        }
        if let Some(scene) = cx.scene() {
            scene.set_access(title, Access::new(Role::Heading(2), &t("shaders.options.title")));
        }
        modal.set(cx, ModalProps { width: OPTIONS_WIDTH, labelled_by: Some(title), ..ModalProps::default() });
        let first = close.node;
        modal.trap(cx, Some(first));
        let mut sheet = OptionsSheet {
            modal,
            title,
            subtitle,
            close,
            cloud,
            cloud_dot,
            cloud_text,
            check,
            pulsing: None,
            groups,
            cache,
        };
        sheet.update(cx);
        Some(sheet)
    }

    // Redraws the head, the sharing line, the cache and every row from the stores.
    fn update(&mut self, cx: &mut Cx) {
        let Some(overview) = cx.stores.shaders.overview.clone() else {
            return;
        };
        let gpu = overview.gpu.clone().unwrap_or_default();
        let mut card = gpu_words(&gpu.name, &gpu.driver_version);
        if gpu.vendor == ShaderVendor::Intel {
            card = format!("{card} · {}", t("shaders.page.intel"));
        }
        let cloud = cx.stores.shaders.cloud.clone().unwrap_or_else(|| overview.cloud.clone());
        let said = cloud_line(&cloud, now_ms());
        self.check.set(cx, &t("shaders.cloud.checkNow"));
        if let Some(view) = self.cache.as_mut() {
            view.update(cx, &overview);
        }
        for group in self.groups.iter_mut() {
            let mut first = true;
            for row in group.rows.iter_mut() {
                let model = model(cx, row.opt, &overview);
                let visible = model.shape != OptionShape::Hidden;
                row.update(cx, &model, visible && !first);
                first &= !visible;
            }
            if let (Some((node, key)), Some(scene)) = (group.heading, cx.scene()) {
                let mut look = words(&t(key), 12.0, 600, white(0.7));
                (look.upper, look.tracking_em) = (true, 0.07);
                scene.set_content(node, Content::Text(look));
                scene.set_access(node, Access::new(Role::Heading(3), &t(key)));
            }
            if let Some(scene) = cx.scene() {
                scene.set_style(group.node, shown(column(0.0), !first));
            }
        }
        let Some(scene) = cx.scene() else {
            return;
        };
        scene.set_content(self.title, line(&t("shaders.options.title"), 15.0, 600, white(1.0)));
        scene.set_content(self.subtitle, para(&card, 12.5, white(0.55)));
        scene.set_content(self.cloud_dot, Content::Box(plate(tone(said.tone).dot, None, 3.5)));
        let busy = said.tone == ShaderTone::Busy;
        if self.pulsing != Some(busy) {
            set_pulse(scene, self.cloud_dot, busy);
            self.pulsing = Some(busy);
        }
        scene.set_content(self.cloud_text, para(&tv(said.key, &said.vars), 12.5, white(0.7)));
        scene.set_style(self.cloud, cloud_style(true));
        let link = Style { align_self: Some(Align::Center), shrink: 0.0, ..flow() };
        scene.set_style(self.check.node, shown(link, offers_check_now(&cloud)));
    }

    // Closes on the cross, checks sharing, and saves a picked value, sending the cache size to the backend.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<SheetOut> {
        if self.modal.event(cx, event) == Some(ModalOut::Close) || self.close.event(cx, event).is_some() {
            return Some(SheetOut::Close);
        }
        if self.check.event(cx, event).is_some() {
            sync_shared_shaders(cx, |_, _, _| {});
            return Some(SheetOut::Took);
        }
        let mut picked = None;
        for row in self.groups.iter_mut().flat_map(|group| group.rows.iter_mut()) {
            if let Some(value) = row.event(cx, event) {
                picked = Some((row.opt, value));
            }
        }
        let (opt, value) = picked?;
        match opt {
            Opt::CacheSize => apply_cache_size(cx, value.as_str()),
            _ => store::set(cx, opt.key(), value),
        }
        Some(SheetOut::Took)
    }

    // Removes the rows' dropdowns and the close cross's tooltip once the dialog's layer is gone.
    fn remove_parts(mut self, cx: &mut Cx) {
        for group in self.groups.drain(..) {
            for row in group.rows {
                row.remove(cx);
            }
        }
        self.close.remove(cx);
    }

    // Removes the dialog's parts and its layer at once.
    fn remove(mut self, cx: &mut Cx) {
        for group in self.groups.drain(..) {
            for row in group.rows {
                row.remove(cx);
            }
        }
        self.close.remove(cx);
        self.modal.remove(cx);
    }
}

// ------------ What The Cache Row Last Said ------------
// The cache row's last message, kept beside the views because the backend answers after the turn that asked.
// Opening the dialog starts a new generation so old answers are dropped, and a finished message clears itself.

#[derive(Clone, Debug, Default, PartialEq)]
struct Note {
    message: String,
    busy: bool,
    asked: Option<String>,
    generation: u64,
    timer: Option<u32>,
}

// Starts a new generation, clearing the message so late answers are ignored.
fn begin(cx: &mut Cx) {
    let note = cx.ui.slot::<Note>();
    *note = Note { generation: note.generation + 1, ..Note::default() };
}

// Returns a copy of what the cache row last said.
fn heard(cx: &mut Cx) -> Note {
    cx.ui.slot::<Note>().clone()
}

// Sets the cache row's message when the generation still matches, timing out a finished one.
fn say(cx: &mut Cx, generation: u64, message: String, asked: Option<String>) {
    if cx.ui.slot::<Note>().generation != generation {
        return;
    }
    let busy = asked.is_some();
    let timer = (!busy && !message.is_empty()).then(|| cx.timer(SAID_FOR));
    let note = cx.ui.slot::<Note>();
    (note.message, note.busy, note.asked, note.timer) = (message, busy, asked, timer);
    cx.stores.changed.insert(Changed::SHADERS);
}

// Clears a finished message whose timer fired, telling whether it was cleared.
fn expire(cx: &mut Cx, event: &Event) -> bool {
    let Event::Timer(id) = event else {
        return false;
    };
    let note = cx.ui.slot::<Note>();
    if note.timer != Some(*id) || note.busy {
        return false;
    }
    (note.message, note.timer) = (String::new(), None);
    cx.stores.changed.insert(Changed::SHADERS);
    true
}

// ------------ Cache Size ------------
// The size picked goes to the driver, then the limit is read back to tell whether it took. Picking what the driver
// already has sends nothing.

// Sends the picked cache size to the driver and reads it back to tell whether it took.
fn apply_cache_size(cx: &mut Cx, value: &str) {
    let Some((mode, gigabytes)) = cache_size_request(value) else {
        return;
    };
    let size = gigabytes.unwrap_or(0.0);
    let limit = cx.stores.shaders.overview.as_ref().and_then(|overview| overview.cache.limit.clone());
    if cache_limit_matches(limit.as_ref(), mode, size) {
        return;
    }
    let generation = cx.ui.slot::<Note>().generation;
    say(cx, generation, t("shaders.cache.saving"), Some(value.to_string()));
    set_shader_cache_limit(cx, mode, gigabytes, move |cx, _, started| {
        if let Err(error) = started {
            return say(cx, generation, error, None);
        }
        refresh(cx, true, move |cx, next| {
            let took = next.is_some_and(|next| cache_limit_matches(next.cache.limit.as_ref(), mode, size));
            let key = if took { "shaders.cache.saved" } else { "shaders.cache.notSaved" };
            say(cx, generation, t(key), None);
        });
    });
}

// ------------ Driver Cache ------------
// How full the driver's shader cache is, inside the cache group above the size row: the size against its limit, a
// bar of the four biggest games and the rest, the legend, and any warning or note.

const CACHE_GAMES_SHOWN: usize = 4;

#[derive(Clone, Debug, PartialEq)]
pub struct CacheModel {
    pub shown: f64,
    pub aside: String,
    pub parts: Vec<(ChartPart, String)>,
    pub max: f64,
    pub warning: Option<String>,
    pub note: Option<String>,
}

// Works out the cache's size, what it is against, its four biggest games, the bar's scale, a warning and a note.
pub fn cache_model(overview: &ShaderOverview, color_of: impl Fn(&str) -> Color) -> CacheModel {
    let cache = &overview.cache;
    let limit_bytes = cache_limit_bytes(cache);
    let fixed = cache.fixed_cap_bytes.is_some();
    let shown = if fixed { cache.cap_used_bytes.unwrap_or(0.0) } else { cache.used_bytes };
    let bar_limit = if fixed { None } else { limit_bytes };
    let slices = cache_slices(&overview.games, cache.used_bytes);
    let sliced: f64 = slices.iter().map(|slice| slice.bytes).sum();
    let max = bar_limit.unwrap_or(0.0).max(cache.used_bytes).max(sliced);
    let named: Vec<_> = slices.iter().filter(|slice| slice.game_id.is_some()).take(CACHE_GAMES_SHOWN).collect();
    let rest = sliced - named.iter().map(|slice| slice.bytes).sum::<f64>();
    let mut parts: Vec<(ChartPart, String)> = named
        .iter()
        .map(|slice| {
            let id = slice.game_id.clone().unwrap_or_default();
            let part = ChartPart { key: id.clone(), value: slice.bytes, color: color_of(&id) };
            (part, shader_game_name(&id))
        })
        .collect();
    if rest > 0.0 {
        let part = ChartPart { key: "other".to_string(), value: rest, color: white(0.28) };
        parts.push((part, t("shaders.overview.otherApps")));
    }
    let aside = match limit_bytes {
        Some(bytes) => tv("shaders.overview.ofLimit", &[("size", Arg::Text(fmt_bytes(bytes)))]),
        None => [per_game_text(cache), limit_text(cache.limit.as_ref())]
            .into_iter()
            .find(|text| !text.is_empty())
            .unwrap_or_else(|| t("shaders.overview.used")),
    };
    let warning = match (&cache.link_missing, cache_warning(cache)) {
        (Some(dir), _) => Some(tv("shaders.cache.linkMissing", &[("dir", Arg::Text(dir.clone()))])),
        (None, Some(CacheWarning::Default)) => Some(t("shaders.cache.warnDefault")),
        (None, Some(CacheWarning::Full)) => Some(t("shaders.cache.warnFull")),
        (None, Some(CacheWarning::FixedFull)) => Some(t("shaders.cache.warnFixedFull")),
        (None, None) => None,
    };
    let bare =
        cache.limit.is_none() && truthy(cache.fixed_cap_bytes).is_none() && truthy(cache.game_cap_bytes).is_none();
    let note = (warning.is_none() && bare).then(|| t(cache_note_key(cache)));
    CacheModel { shown, aside, parts, max, warning, note }
}

struct Legend {
    node: NodeId,
    mark: NodeId,
    name: NodeId,
    value: NodeId,
}

// Plants one legend line with its swatch, name and size.
fn plant_legend(scene: &mut Scene, parent: NodeId) -> Legend {
    let node = put(scene, parent, Content::Group, row_min(9.0));
    let mark = swatch(scene, node, white(0.0));
    let name = put(scene, node, plain_text(), Style { grow: 1.0, ..grown() });
    let value = put(scene, node, plain_text(), Style { shrink: 0.0, ..flow() });
    Legend { node, mark, name, value }
}

// Adds or removes legend lines until there are exactly as many as asked.
fn fit_legend(scene: &mut Scene, parent: NodeId, rows: &mut Vec<Legend>, count: usize) {
    while rows.len() > count {
        if let Some(gone) = rows.pop() {
            scene.remove(gone.node);
        }
    }
    while rows.len() < count {
        rows.push(plant_legend(scene, parent));
    }
}

struct CacheView {
    value: NodeId,
    aside: NodeId,
    empty: NodeId,
    bar_wrap: NodeId,
    bar: StackBar,
    legend: NodeId,
    rows: Vec<Legend>,
    warning: (NodeId, NodeId),
    note: NodeId,
}

impl CacheView {
    // Plants the size line, the bar, the legend, the warning and the note at the top of the cache group's box.
    fn plant(cx: &mut Cx, parent: NodeId) -> Option<CacheView> {
        let scene = cx.scene()?;
        let padding = Edges { top: 16.0, right: 20.0, bottom: 16.0, left: 20.0 };
        let node = put(scene, parent, Content::Group, Style { padding, ..column_min(12.0) });
        let head = put(scene, node, Content::Group, Style { wrap: true, align: Align::Baseline, ..row(8.0) });
        let value = put(scene, head, plain_text(), flow());
        let aside = put(scene, head, plain_text(), grown());
        let empty = put(scene, node, plain_text(), shown(grown(), false));
        let bar_wrap = put(scene, node, Content::Group, shown(column_min(0.0), false));
        let bar = StackBar::plant(cx, bar_wrap);
        let scene = cx.scene()?;
        let legend = put(scene, node, Content::Group, shown(column_min(8.0), false));
        let warning = warning_line(scene, node, 14.0, AMBER_300);
        let note = put(scene, node, plain_text(), shown(grown(), false));
        Some(CacheView { value, aside, empty, bar_wrap, bar, legend, rows: Vec::new(), warning, note })
    }

    // Redraws the size, bar, legend, warning and note from the cache and the games' shares of it.
    fn update(&mut self, cx: &mut Cx, overview: &ShaderOverview) {
        let customization = &cx.stores.customization;
        let model = cache_model(overview, |id| customization.game_color(id));
        let label = model.parts.iter().map(|(part, name)| format!("{name} {}", fmt_bytes(part.value)));
        let label = label.collect::<Vec<_>>().join(", ");
        let parts: Vec<ChartPart> = model.parts.iter().map(|(part, _)| part.clone()).collect();
        self.bar.set(cx, parts, model.max, &label);
        let Some(scene) = cx.scene() else {
            return;
        };
        scene.set_content(self.value, Content::Text(tabular_look(&fmt_bytes(model.shown), 15.0, white(1.0))));
        scene.set_content(self.aside, Content::Text(words(&model.aside, 12.5, 400, white(0.7))));
        let charted = !model.parts.is_empty();
        scene.set_content(self.empty, para(&t("shaders.overview.byGameEmpty"), 12.5, white(0.55)));
        scene.set_style(self.empty, shown(grown(), !charted));
        scene.set_style(self.bar_wrap, shown(column_min(0.0), charted));
        scene.set_style(self.legend, shown(column_min(8.0), charted));
        fit_legend(scene, self.legend, &mut self.rows, model.parts.len());
        for (legend, (part, name)) in self.rows.iter().zip(&model.parts) {
            scene.set_content(legend.mark, Content::Box(plate(part.color, None, 3.0)));
            scene.set_content(legend.name, line(name, 12.5, 400, white(0.8)));
            scene.set_content(legend.value, Content::Text(tabular_look(&fmt_bytes(part.value), 12.5, white(1.0))));
        }
        let warned = model.warning.clone().unwrap_or_default();
        scene.set_content(self.warning.1, para(&warned, 12.5, white(0.8)));
        let warning = Style { align: Align::Start, gap: (8.0, 0.0), ..grown() };
        scene.set_style(self.warning.0, shown(warning, model.warning.is_some()));
        scene.set_content(self.note, para(&model.note.clone().unwrap_or_default(), 12.5, white(0.7)));
        scene.set_style(self.note, shown(grown(), model.note.is_some()));
    }
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use crate::views::ipc::{
        ShaderCache, ShaderCacheLimit, ShaderGameStatus, ShaderGpu, ShaderJob, ShaderJobKind, ShaderOverview,
        ShaderQueueItem, ShaderQueueSource, ShaderRecorder, ShaderStatusCode, ShaderTraversalRun,
    };
    use crate::views::shader_data::QueueWarningKind;

    use super::*;

    // ------------ Keeping Fresh Tests ------------
    // How often the views read the overview, the key that notices a job changing phase, and which cards can compile.

    fn job(id: &str, phase: ShaderPhase) -> ShaderJob {
        ShaderJob { game_id: id.to_string(), kind: ShaderJobKind::Compile, phase, ..ShaderJob::default() }
    }

    fn recording(phase: ShaderRecorderPhase) -> ShaderStore {
        let recorder = Some(ShaderRecorder { phase, ..ShaderRecorder::default() });
        let game = ShaderGameStatus { game_id: "genshin".to_string(), recorder, ..ShaderGameStatus::default() };
        ShaderStore {
            overview: Some(ShaderOverview { games: vec![game], ..ShaderOverview::default() }),
            ..ShaderStore::default()
        }
    }

    #[test]
    fn the_page_reads_often_while_work_runs_and_seldom_when_idle() {
        let mut store = ShaderStore::default();
        assert_eq!(poll_ms(&store), IDLE_POLL_MS);
        store.jobs.insert("genshin".to_string(), job("genshin", ShaderPhase::Compiling));
        assert_eq!(poll_ms(&store), BUSY_POLL_MS);
        store.jobs.insert("genshin".to_string(), job("genshin", ShaderPhase::Finishing));
        assert_eq!(poll_ms(&store), IDLE_POLL_MS);
        store.queue.items.push(ShaderQueueItem { running: true, ..ShaderQueueItem::default() });
        assert_eq!(poll_ms(&store), BUSY_POLL_MS);
        assert_eq!(poll_ms(&recording(ShaderRecorderPhase::Attaching)), BUSY_POLL_MS);
        assert_eq!(poll_ms(&recording(ShaderRecorderPhase::Recording)), RECORDING_POLL_MS);
        assert_eq!(poll_ms(&recording(ShaderRecorderPhase::Failed)), IDLE_POLL_MS);
    }

    #[test]
    fn the_live_key_follows_each_job_and_its_phase_in_any_order() {
        let mut store = ShaderStore::default();
        assert_eq!(live_key(&store), 0);
        store.jobs.insert("zzz".to_string(), job("zzz", ShaderPhase::Scanning));
        store.jobs.insert("genshin".to_string(), job("genshin", ShaderPhase::Compiling));
        let both = live_key(&store);
        let mut other = ShaderStore::default();
        other.jobs.insert("genshin".to_string(), job("genshin", ShaderPhase::Compiling));
        other.jobs.insert("zzz".to_string(), job("zzz", ShaderPhase::Scanning));
        assert_eq!(live_key(&other), both);
        store.jobs.insert("zzz".to_string(), ShaderJob { done: 4.0, ..job("zzz", ShaderPhase::Scanning) });
        assert_eq!(live_key(&store), both);
        store.jobs.insert("zzz".to_string(), job("zzz", ShaderPhase::Compiling));
        assert_ne!(live_key(&store), both);
    }

    #[test]
    fn only_the_three_vendors_can_compile_and_the_card_line_names_the_driver() {
        let gpu = |vendor| ShaderGpu { vendor, ..ShaderGpu::default() };
        assert!(usable(Some(&gpu(ShaderVendor::Nvidia))) && usable(Some(&gpu(ShaderVendor::Amd))));
        assert!(usable(Some(&gpu(ShaderVendor::Intel))));
        assert!(!usable(Some(&gpu(ShaderVendor::Other))) && !usable(None));
        let unknown = gpu_words("RTX", "");
        assert!(unknown.contains(&t("shaders.page.driverUnknown")), "{unknown}");
    }

    // ------------ A Game's Words Tests ------------
    // A game's status words (its place among the waiting games, Compile while it can, the meter while it works), where
    // its shaders came from, and the library's mark.

    fn context() -> StatusContext {
        StatusContext {
            master: true,
            before_launch: "always".to_string(),
            vendor: Some(ShaderVendor::Nvidia),
            sharing: true,
            driver: "591.44".to_string(),
        }
    }

    fn game() -> ShaderGameStatus {
        ShaderGameStatus {
            game_id: "genshin".to_string(),
            supported: true,
            enabled: true,
            api: "dx11".to_string(),
            items: 400.0,
            compiled: 100.0,
            status: ShaderStatusCode::Ready,
            ..ShaderGameStatus::default()
        }
    }

    fn item(id: &str) -> ShaderQueueItem {
        ShaderQueueItem { game_id: id.to_string(), source: ShaderQueueSource::Manual, ..ShaderQueueItem::default() }
    }

    #[test]
    fn a_free_game_can_compile_and_counts_its_pipelines() {
        let words = game_words(&game(), None, None, None, &context());
        assert!(words.can_compile && words.queued.is_none() && !words.working);
        assert_eq!(words.percent, 25.0);
        assert!(words.tip.starts_with(&words.label), "{}", words.tip);
        assert!(!words.tip.contains('Â'), "{}", words.tip);
        let off = game_words(&ShaderGameStatus { enabled: false, ..game() }, None, None, None, &context());
        assert!(!off.can_compile);
        assert_eq!(off.label, t("shaders.status.off"));
    }

    #[test]
    fn a_queued_game_says_its_place_among_the_waiting_ones() {
        let queue = ShaderQueueState {
            head: Some("zzz".to_string()),
            items: vec![ShaderQueueItem { running: true, ..item("zzz") }, item("hsr"), item("genshin")],
            ..ShaderQueueState::default()
        };
        assert_eq!(waiting_place(&queue, "genshin"), Some(2));
        assert_eq!(waiting_place(&queue, "zzz"), None);
        let entry = queue_entry(&queue, "genshin");
        let words = game_words(&game(), None, entry, waiting_place(&queue, "genshin"), &context());
        assert_eq!(words.queued, Some(2));
        assert_eq!(words.label, tv("shaders.row.inQueueAt", &[("position", Arg::Number(2.0))]));
        assert_eq!(words.dot, WARNING);
    }

    #[test]
    fn a_working_game_pulses_and_fills_its_meter_from_the_job() {
        let job = ShaderJob {
            game_id: "genshin".to_string(),
            phase: ShaderPhase::Compiling,
            done: 10.0,
            total: 40.0,
            ..ShaderJob::default()
        };
        let words = game_words(&game(), Some(&job), None, None, &context());
        assert!(words.working && words.pulsing);
        assert_eq!(words.percent, 25.0);
    }

    #[test]
    fn the_shaders_fact_adds_up_where_they_came_from_and_bolds_the_total() {
        assert_eq!(sources_text(&ShaderGameStatus { shaders: 0.0, ..game() }), None);
        let mixed =
            ShaderGameStatus { shaders: 1000.0, recorded: 200.0, shared: 34.0, recording_bytes: 2048.0, ..game() };
        let (text, bold) = sources_text(&mixed).unwrap_or_default();
        assert_eq!(&text[..bold], num(1234.0));
        assert!(text.contains(&tv("shaders.games.onDisk", &[("size", Arg::Text(fmt_bytes(2048.0)))])), "{text}");
    }

    #[test]
    fn the_library_marks_a_compile_a_queued_game_and_trouble_but_not_a_quiet_game() {
        let quiet = game_words(&game(), None, None, None, &context());
        let busy = GameWords { working: true, tone: ShaderTone::Busy, label: "Compiling".into(), ..quiet.clone() };
        assert_eq!(mark_of(&busy).map(|mark| (mark.pulsing, mark.tip)), Some((true, "Compiling".to_string())));
        let held = GameWords { tone: ShaderTone::Warn, ..busy };
        assert_eq!(mark_of(&held).map(|mark| (mark.color, mark.pulsing)), Some((tone(ShaderTone::Warn).dot, false)));
        let queued = GameWords { queued: Some(2), ..quiet.clone() };
        assert_eq!(mark_of(&queued).map(|mark| mark.tip), Some(t("shaders.library.inQueue")));
        let bad = GameWords { status: "shaders.status.failed", tone: ShaderTone::Bad, ..quiet.clone() };
        assert_eq!(mark_of(&bad).map(|mark| mark.color), Some(tone(ShaderTone::Bad).dot));
        let fresh = GameWords { status: "shaders.status.notCompiled", tone: ShaderTone::Warn, ..quiet.clone() };
        assert_eq!(mark_of(&fresh), None);
        assert_eq!(mark_of(&GameWords { tone: ShaderTone::Good, ..quiet }), None);
    }

    // ------------ A Game's Facts Tests ------------
    // The recording and traversal lines and Delete.

    #[test]
    fn the_recording_line_says_what_the_recorder_is_doing() {
        let name = "Genshin Impact";
        let game = || ShaderGameStatus { game_id: "genshin".to_string(), ..ShaderGameStatus::default() };
        assert_eq!(record_line(&game(), name, 0.0), tv("shaders.record.off", &[game_arg(name)]));
        let recorder = |phase| Some(ShaderRecorder { phase, new_shaders: 4.0, ..ShaderRecorder::default() });
        let live = ShaderGameStatus { recorder: recorder(ShaderRecorderPhase::Recording), ..game() };
        assert_eq!(record_line(&live, name, 0.0), tv("shaders.record.live", &counted(4.0)));
        let attaching = ShaderGameStatus { recorder: recorder(ShaderRecorderPhase::Attaching), ..game() };
        assert_eq!(record_line(&attaching, name, 0.0), tv("shaders.record.phase.attaching", &[game_arg(name)]));
        let full = ShaderGameStatus { recorder: recorder(ShaderRecorderPhase::Full), ..game() };
        assert_eq!(record_line(&full, name, 0.0), t("shaders.record.paused"));
        let failed = ShaderGameStatus { recorder: recorder(ShaderRecorderPhase::Failed), ..game() };
        assert_eq!(record_line(&failed, name, 0.0), tv("shaders.record.failedAttach", &[game_arg(name)]));
        let on = ShaderGameStatus { record_enabled: true, recorded: 12.0, ..game() };
        assert_eq!(record_line(&on, name, 0.0), tv("shaders.record.saved", &counted(12.0)));
        let fresh = ShaderGameStatus { record_enabled: true, ..game() };
        assert_eq!(record_line(&fresh, name, 0.0), tv("shaders.record.onEmpty", &[game_arg(name)]));
        let missed = ShaderGameStatus { recorder_missed: true, recorded: 12.0, ..fresh.clone() };
        assert_eq!(record_line(&missed, name, 0.0), tv("shaders.record.failedAttach", &[game_arg(name)]));
        let off = ShaderGameStatus { record_enabled: false, ..missed };
        assert_eq!(record_line(&off, name, 0.0), tv("shaders.record.off", &[game_arg(name)]));
        let lost = ShaderGameStatus { record_again: true, ..off };
        assert_eq!(record_line(&lost, name, 0.0), tv("shaders.record.again", &[game_arg(name)]));
        let back_on = ShaderGameStatus { record_again: true, ..fresh };
        assert_eq!(record_line(&back_on, name, 0.0), tv("shaders.record.onEmpty", &[game_arg(name)]));
    }

    #[test]
    fn the_traversal_line_says_why_it_is_blocked_or_off_and_what_the_last_session_placed() {
        let name = "Wuthering Waves";
        let named = [game_arg(name)];
        let game = || ShaderGameStatus { game_id: "wuwa".to_string(), ..ShaderGameStatus::default() };
        assert_eq!(traversal_line(&game(), name), tv("shaders.traversal.off", &named));
        let gpu = ShaderGameStatus { traversal_block: Some(ShaderTraversalBlock::Gpu), ..game() };
        assert_eq!(traversal_line(&gpu, name), t("shaders.traversal.block.gpu"));
        let blocked = ShaderGameStatus { traversal_block: Some(ShaderTraversalBlock::Protected), ..game() };
        assert_eq!(traversal_line(&blocked, name), tv("shaders.traversal.block.protected", &named));
        let on = ShaderGameStatus { traversal_enabled: true, ..game() };
        assert_eq!(traversal_line(&on, name), tv("shaders.traversal.onEmpty", &named));
        let modded = ShaderGameStatus { mods_active: true, ..on.clone() };
        assert_eq!(traversal_line(&modded, name), t("shaders.traversal.modded"));
        let placed = Some(ShaderTraversalRun { active: true, placed: 1.0 });
        let ran = ShaderGameStatus { traversal_run: placed, ..on.clone() };
        assert_eq!(traversal_line(&ran, name), tv("shaders.traversal.placed", &counted(1.0)));
        assert!(traversal_line(&ran, name).contains('1') && !traversal_line(&ran, name).contains("resources"));
        let idle = ShaderGameStatus { traversal_run: Some(ShaderTraversalRun::default()), ..on.clone() };
        assert_eq!(traversal_line(&idle, name), t("shaders.traversal.inactive"));
        let off = ShaderGameStatus { traversal_enabled: false, ..ran };
        assert_eq!(traversal_line(&off, name), tv("shaders.traversal.off", &named), "a past run says nothing once off");
    }

    #[test]
    fn a_recording_can_be_deleted_only_once_recording_is_off_and_one_is_on_disk() {
        let game = || ShaderGameStatus::default();
        assert!(offers_delete(&ShaderGameStatus { recording_bytes: 9.0, ..game() }));
        assert!(!offers_delete(&ShaderGameStatus { recording_bytes: 9.0, record_enabled: true, ..game() }));
        assert!(!offers_delete(&game()));
    }

    // ------------ Cards Tests ------------
    // The live fill, icon corners and colours.

    #[test]
    fn a_started_fill_shows_a_sliver_and_never_passes_full() {
        assert_eq!(live_width(0.0), 0.0);
        assert_eq!(live_width(-3.0), 0.0);
        assert_eq!(live_width(f64::NAN), 0.0);
        assert_eq!(live_width(0.4), 1.5);
        assert_eq!(live_width(42.0), 42.0);
        assert_eq!(live_width(180.0), 100.0);
    }

    #[test]
    fn icons_round_more_as_they_grow() {
        assert_eq!(
            [icon_radius(56.0), icon_radius(40.0), icon_radius(36.0), icon_radius(32.0)],
            [12.0, 12.0, 10.0, 9.0]
        );
        assert_eq!(icon_radius(24.0), 8.0);
    }

    #[test]
    fn tones_take_the_design_colours() {
        assert_eq!(tone(ShaderTone::Good), ToneInk { dot: EMERALD_300, text: EMERALD_300, color: EMERALD });
        assert_eq!(tone(ShaderTone::Warn), ToneInk { dot: AMBER_300, text: AMBER_300, color: WARNING });
        assert_eq!(tone(ShaderTone::Info), ToneInk { dot: BLUE_300, text: BLUE_300, color: BLUE });
        assert_eq!(tone(ShaderTone::Bad), ToneInk { dot: RED_300, text: RED_300, color: DANGER_SOFT });
        assert_eq!(tone(ShaderTone::Busy), ToneInk { dot: ACCENT_A, text: white(1.0), color: ACCENT_A });
        assert_eq!(tone(ShaderTone::Idle).dot, white(0.35));
        assert_eq!((EMERALD.r, EMERALD.g, EMERALD.b), (0x6e, 0xe7, 0xb7));
        assert_eq!((BLUE.r, BLUE.g, BLUE.b), (0x93, 0xc5, 0xfd));
    }

    // ------------ Driver Cache Tests ------------
    // The cache's parts, aside, scale, warnings and note.

    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;

    fn cached(id: &str, bytes: f64) -> ShaderGameStatus {
        ShaderGameStatus { game_id: id.to_string(), cache_bytes: Some(bytes), ..ShaderGameStatus::default() }
    }

    #[test]
    fn the_cache_card_names_the_four_biggest_games_and_the_rest_as_other() {
        let sizes = [("genshin", 5.0), ("zzz", 4.0), ("wuwa", 3.0), ("hsr", 2.0), ("bd2", 1.0)];
        let games = sizes.iter().map(|(id, bytes)| cached(id, *bytes)).collect();
        let cache = ShaderCache { used_bytes: 20.0, ..ShaderCache::default() };
        let overview = ShaderOverview { games, cache, ..ShaderOverview::default() };
        let model = cache_model(&overview, |_| white(1.0));
        let keys: Vec<&str> = model.parts.iter().map(|(part, _)| part.key.as_str()).collect();
        assert_eq!(keys, ["genshin", "zzz", "wuwa", "hsr", "other"]);
        assert_eq!(model.parts[4].0.value, 6.0);
        assert_eq!((model.max, model.shown), (20.0, 20.0));
        assert_eq!(model.note, Some(t("shaders.cache.cantChange")));
        assert!(model.warning.is_none());
    }

    #[test]
    fn a_limit_sets_the_aside_the_scale_and_the_warning() {
        let limit = ShaderCacheLimit { raw: 4096.0, is_default: false, bytes: Some(4.0 * GIB), off: false };
        let cache = ShaderCache { used_bytes: 3.5 * GIB, limit: Some(limit), ..ShaderCache::default() };
        let overview = ShaderOverview { games: vec![cached("genshin", GIB)], cache, ..ShaderOverview::default() };
        let model = cache_model(&overview, |_| white(1.0));
        assert_eq!(model.aside, tv("shaders.overview.ofLimit", &[("size", Arg::Text(fmt_bytes(4.0 * GIB)))]));
        assert_eq!(model.warning, Some(t("shaders.cache.warnFull")));
        assert_eq!((model.note, model.max), (None, 4.0 * GIB));
        let missing = ShaderCache { link_missing: Some("D:\\Cache".to_string()), ..overview.cache.clone() };
        let model = cache_model(&ShaderOverview { cache: missing, ..overview }, |_| white(1.0));
        assert_eq!(
            model.warning,
            Some(tv("shaders.cache.linkMissing", &[("dir", Arg::Text("D:\\Cache".to_string()))]))
        );
    }

    #[test]
    fn a_fixed_cap_shows_its_own_use() {
        let cache = ShaderCache {
            used_bytes: 10.0 * GIB,
            fixed_cap_bytes: Some(4.0 * GIB),
            cap_used_bytes: Some(3.9 * GIB),
            ..ShaderCache::default()
        };
        let overview = ShaderOverview { cache, ..ShaderOverview::default() };
        let model = cache_model(&overview, |_| white(1.0));
        assert_eq!(model.shown, 3.9 * GIB);
        assert_eq!(model.warning, Some(t("shaders.cache.warnFixedFull")));
        assert_eq!(model.parts.len(), 1);
    }

    // ------------ Options Tests ------------
    // Which cache row each driver gets, and the dialog's rows.

    #[test]
    fn the_cache_row_holds_what_the_driver_offers() {
        let nvidia = Some(ShaderGpu { vendor: ShaderVendor::Nvidia, ..ShaderGpu::default() });
        let mut overview = ShaderOverview { gpu: nvidia, ..ShaderOverview::default() };
        assert_eq!(cache_shape(&overview), CacheShape::Hidden, "a limit it can neither change nor read");
        overview.cache = ShaderCache { can_change: true, ..ShaderCache::default() };
        assert_eq!(cache_shape(&overview), CacheShape::Choose);
        overview.cache.game_cap_bytes = Some(1024.0);
        assert_eq!(cache_shape(&overview), CacheShape::PerGame(1024.0));
        overview.cache.fixed_cap_bytes = Some(2048.0);
        assert_eq!(cache_shape(&overview), CacheShape::Fixed(2048.0));
    }

    #[test]
    fn every_group_names_its_rows_once_and_only_the_rows_that_follow_pre_compiling_rest() {
        let all: Vec<Opt> = GROUPS.iter().flat_map(|(_, opts)| opts.iter().copied()).collect();
        assert_eq!(all.len(), 6);
        let resting: Vec<Opt> = all.iter().copied().filter(|opt| opt.rests_while_off()).collect();
        assert_eq!(resting, [Opt::BeforeLaunch, Opt::Background, Opt::ShareDownload, Opt::ShareUpload]);
        for opt in all {
            let (title, description) = opt.words();
            assert_ne!(t(title), title, "{opt:?}");
            assert_ne!(t(description), description, "{opt:?}");
        }
    }

    // ------------ Queue Tests ------------
    // Why a game waits, the summary of the waiting games, the idle line, the footer's words and the cache warning.

    #[test]
    fn queue_stage_shows_time_only_while_work_advances() {
        let active = HeadProgress {
            stage: "Compiling".into(),
            left: "2 min".into(),
            text: "Compiling · 2.6% · 640 of 25,053 pipelines".into(),
            ..HeadProgress::default()
        };
        assert_eq!(queue_stage(&active, 300.0), "Compiling · 2 min left");
        let paused = HeadProgress { held: true, stage: "Paused".into(), ..active.clone() };
        assert_eq!(queue_stage(&paused, 300.0), "Paused");
        let stuck = HeadProgress { stalled: true, ..active };
        assert_eq!(queue_stage(&stuck, 300.0), "Compiling");
        let unknown = HeadProgress { stage: "Starting".into(), ..HeadProgress::default() };
        assert_eq!(queue_stage(&unknown, 0.0), "Starting");
        assert_eq!(queue_stage(&unknown, 60.0), "Starting · 1 min left");
    }

    #[test]
    fn waiting_rows_keep_counts_in_the_hint_and_surface_blockers_in_the_caption() {
        let game = ShaderGameStatus { pending: 62269.0, estimate_secs: Some(360.0), ..game() };
        let paused = ShaderQueueItem { waiting_for: Some(ShaderWaitingFor::Paused), ..item("zzz") };
        assert_eq!(waiting_caption(&paused, Some(&game)), "6 min");
        assert!(wait_note(&paused, Some(&game)).contains("62,269 pipelines"));
        let disk = ShaderQueueItem { waiting_for: Some(ShaderWaitingFor::Disk), ..paused };
        assert_eq!(waiting_caption(&disk, Some(&game)), t("shaders.queue.pausedDisk"));
        assert!(!waiting_style().wrap);
        assert!(!next_head_style(true).wrap);
        assert_eq!(warning_style(true).direction, Direction::Column);
    }

    #[test]
    fn a_waiting_scan_says_what_it_will_do_and_a_compile_says_how_much() {
        let scan = ShaderQueueItem { kind: ShaderJobKind::Scan, ..item("genshin") };
        assert_eq!(wait_note(&scan, None), t("shaders.queue.waitScan"));
        let check = ShaderQueueItem { then_compile: true, ..scan };
        assert_eq!(wait_note(&check, None), t("shaders.queue.waitCheck"));
        assert_eq!(wait_note(&item("genshin"), None), t("shaders.queue.waitCheck"));
        let game = ShaderGameStatus { pending: 1200.0, ..ShaderGameStatus::default() };
        let pipelines = tv("shaders.queue.pipelines", &counted(1200.0));
        assert_eq!(wait_note(&item("genshin"), Some(&game)), pipelines);
        let idle = ShaderQueueItem { waiting_for: Some(ShaderWaitingFor::Idle), ..item("genshin") };
        assert_eq!(wait_note(&idle, Some(&game)), format!("{pipelines} · {}", t("shaders.status.scheduledIdle")));
        assert_eq!(wait_reason(ShaderWaitingFor::Paused), "shaders.queue.paused");
        assert_eq!(wait_reason(ShaderWaitingFor::NoCard), "shaders.status.waitsNoCard");
    }

    #[test]
    fn the_summary_counts_the_waiting_games_adds_their_time_and_says_when_nothing_started() {
        let planned = ShaderQueueItem { estimate_secs: Some(120.0), ..item("genshin") };
        let game =
            ShaderGameStatus { game_id: "zzz".to_string(), estimate_secs: Some(60.0), ..ShaderGameStatus::default() };
        let summary = up_next_summary(&[planned.clone(), item("zzz")], &[game], true, true);
        let total = tv("shaders.queue.total", &[("time", Arg::Text(fmt_secs(180.0)))]);
        assert!(summary.starts_with(&tv("shaders.queue.games", &count(2))), "{summary}");
        assert!(summary.contains(&total) && summary.ends_with(&t("shaders.queue.plusPlans")), "{summary}");
        let waits = up_next_summary(&[planned], &[], false, false);
        assert!(waits.ends_with(&t("shaders.queue.notStarted")), "{waits}");
    }

    #[test]
    fn the_idle_card_says_press_start_what_the_next_waits_for_or_what_is_ready() {
        let waiting = item("genshin");
        let queue = ShaderQueueState { items: vec![waiting.clone()], ..ShaderQueueState::default() };
        assert_eq!(idle_text(&queue, Some(&waiting), 0), t("shaders.status.pressStart"));
        let started = ShaderQueueState { started: true, ..queue };
        let busy = ShaderQueueItem { waiting_for: Some(ShaderWaitingFor::Busy), ..waiting };
        assert_eq!(idle_text(&started, Some(&busy), 0), t("shaders.status.waitsBusy"));
        let empty = ShaderQueueState::default();
        assert_eq!(idle_text(&empty, None, 2), tv("shaders.overview.idleReady", &count(2)));
        assert_eq!(idle_text(&empty, None, 0), t("shaders.overview.idleDone"));
    }

    #[test]
    fn the_footer_names_one_ready_game_and_counts_several() {
        let one = ShaderGameStatus { game_id: "genshin".to_string(), ..ShaderGameStatus::default() };
        assert_eq!(ready_words(&[&one]), tv("shaders.queue.readyOne", &named("genshin")));
        assert_eq!(ready_words(&[&one, &one]), tv("shaders.overview.idleReady", &count(2)));
    }

    #[test]
    fn the_cache_warning_is_worded_from_its_kind() {
        let warning = QueueCacheWarning {
            kind: QueueWarningKind::TooBig,
            bytes: 2048.0,
            limit: Some(1024.0),
            game_id: Some("genshin".to_string()),
            over: None,
            games: Vec::new(),
        };
        let words_of = warning_words(&warning);
        assert!(!words_of.starts_with("shaders.queue.warning."), "{words_of}");
        assert!(words_of.contains(&shader_game_name("genshin")), "{words_of}");
    }

    // ------------ Charts Tests ------------
    // The bar's width against its maximum.

    fn part(value: f64) -> ChartPart {
        ChartPart { key: String::new(), value, color: white(1.0) }
    }

    #[test]
    fn the_bar_is_as_wide_as_its_total_is_of_the_maximum() {
        assert_eq!(stack_width(&[part(2.0), part(3.0)], 10.0), 50.0);
        assert_eq!(stack_width(&[part(-4.0), part(3.0)], 10.0), 30.0);
        assert_eq!(stack_width(&[part(30.0)], 10.0), 100.0);
        assert_eq!(stack_width(&[part(3.0)], 0.0), 0.0);
        assert_eq!(stack_width(&[part(f64::INFINITY)], 10.0), 0.0);
    }
}
