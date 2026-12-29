// ------------ Stores ------------
// The views' state, one store per area, kept together in Stores, and the bits that say which ones a turn changed.
// Seq is the latest-wins order every optimistic write follows.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::hash::Hash;
use std::ops::BitOr;
use std::rc::Rc;
use std::str::FromStr;
use std::time::Duration;

use peebify_ui::Color;
use serde_json::{json, Map, Value};

use crate::backend::system::tray;
use crate::views::actions::{
    install_ready, is_active_job, is_idle_job, warm_install, when_install_ready, GameFilter, PlaytimeRange,
};
use crate::views::app::{Cx, Screens};
use crate::views::data::{
    base_of, default_value, game_color, GameId, GraphicsApi, ResourceQuality, SettingsCategory, PEEBIFY_SITE_URL,
    SETTINGS_DEFAULTS,
};
use crate::views::ipc::{
    app_info, apply_active_game, apply_mod_profile, backfill_mod_thumbnails, check_launcher_update, check_mod_updates,
    copy_captures, create_mod_profile, delete_capture, get_config_value, get_customization, get_game_links,
    get_game_regions, get_launcher_update_state, get_library, get_loader_settings, get_mods_master_enabled,
    get_network_status, get_overlay_config, get_overlay_status, get_playtime, get_settings, get_wallpaper_media,
    get_window_maximized, list_captures, list_mod_profiles, list_mods, open_external, read_mods_status, save_game_icon,
    save_library, save_wallpaper, set_config_value, set_favourite, set_mod_profile_members, set_setting,
    settle_new_mods, take_whats_new, updater_auto_install, updater_install_and_restart, AppInfo, ApplyProfileResult,
    AutoInstall, BuildType, CaptureList, CloudStatus, Customization, FpsUnlockStatus, GameInfo, GameLinks,
    GameUpdateVersions, LibraryConfig, LibraryRead, LoaderSetting, MediaItem, MediaSlice, ModEntry, ModProfile,
    ModProfileList, ModProgress, ModSourceKind, ModUpdate, ModsStatus, OverlayConfig, OverlayStatus, PendingInstall,
    PlaytimeData, ProfileCounts, QueueJob, RemoteMedia, ShaderGameStatus, ShaderJob, ShaderOverview, ShaderPhase,
    ShaderQueueState, UpdateInfo, UpdatePhase, UpdateSnapshot, VoicePackLanguage, ENDED_PHASES,
};
use crate::views::ipc::{CaptureEvent, SettingChange, SettingValue};
use crate::views::shader_data::same_queue;
use crate::views::text::{now_ms, t, tv, Arg, TimeFormat};
use crate::views::{assets, text};

mod downloads;
mod game_window;
mod games;
mod kuro;
mod mods;
mod playtime;
mod shaders;
mod updates;

pub use downloads::*;
pub use game_window::*;
pub use games::*;
pub use kuro::*;
pub use mods::*;
pub use playtime::*;
pub use shaders::*;
pub use updates::*;

// ------------ All Stores ------------
// One per process, shared by every views window, and lent to a turn through `app::with`.

#[derive(Default)]
pub struct Stores {
    pub ui: UiStore,
    pub settings: SettingsStore,
    pub customization: CustomizationStore,
    pub library: LibraryStore,
    pub games: GamesStore,
    pub queue: QueueStore,
    pub downloads: Downloads,
    pub mods: ModsStore,
    pub profiles: ProfilesStore,
    pub modal: ModalStore,
    pub notifications: Notifications,
    pub playtime: PlaytimeStore,
    pub remote: RemoteContent,
    pub media: MediaStore,
    pub session: SessionUiStore,
    pub shaders: ShaderStore,
    pub overlay: OverlayStore,
    pub launcher_update: LauncherUpdateStore,
    pub game_window: GameWindowStore,
    pub kuro: KuroStore,
    pub changed: Changed,
}

// ------------ Changed ------------
// What a turn changed: one bit per store (the launcher update included), plus the loader settings, the FPS unlock
// state, the language and the shared clock. A screen updates when the bits it reads meet these.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Changed(u32);

impl Changed {
    pub const NONE: Changed = Changed(0);
    pub const UI: Changed = Changed(1);
    pub const SETTINGS: Changed = Changed(1 << 1);
    pub const CUSTOMIZATION: Changed = Changed(1 << 2);
    pub const LIBRARY: Changed = Changed(1 << 3);
    pub const GAMES: Changed = Changed(1 << 4);
    pub const QUEUE: Changed = Changed(1 << 5);
    pub const DOWNLOADS: Changed = Changed(1 << 6);
    pub const MODS: Changed = Changed(1 << 7);
    pub const PROFILES: Changed = Changed(1 << 8);
    pub const STAMINA: Changed = Changed(1 << 9);
    pub const GAME_WINDOW: Changed = Changed(1 << 10);
    pub const LAUNCHER_UPDATE: Changed = Changed(1 << 12);
    pub const MODAL: Changed = Changed(1 << 13);
    pub const NOTIFICATIONS: Changed = Changed(1 << 14);
    pub const PLAYTIME: Changed = Changed(1 << 15);
    pub const REMOTE: Changed = Changed(1 << 16);
    pub const MEDIA: Changed = Changed(1 << 17);
    pub const SESSION: Changed = Changed(1 << 18);
    pub const SHADERS: Changed = Changed(1 << 19);
    pub const OVERLAY: Changed = Changed(1 << 20);
    pub const LOADER: Changed = Changed(1 << 21);
    pub const FPS: Changed = Changed(1 << 22);
    pub const LANGUAGE: Changed = Changed(1 << 23);
    pub const NOW: Changed = Changed(1 << 24);

    // Adds the given change bits to this set.
    pub fn insert(&mut self, other: Changed) {
        self.0 |= other.0;
    }

    // Tells whether this set shares at least one bit with the other.
    pub fn meets(self, other: Changed) -> bool {
        self.0 & other.0 != 0
    }

    // Empties the set so the next turn starts with nothing changed.
    pub fn clear(&mut self) {
        self.0 = 0;
    }
}

impl BitOr for Changed {
    type Output = Changed;

    // Returns the union of both sets of change bits.
    fn bitor(self, other: Changed) -> Changed {
        Changed(self.0 | other.0)
    }
}

// ------------ Seq ------------
// Latest-wins writes per key: a write applies at once and takes the next number; its reply rolls back only while it
// is still the newest write of its key, and a success confirms only when it is newer than the last confirmed one.

pub struct Seq<K> {
    writes: u64,
    pending: HashMap<K, u64>,
    confirmed: HashMap<K, u64>,
}

impl<K> Default for Seq<K> {
    // Starts with no writes made, none waiting and none confirmed.
    fn default() -> Self {
        Self { writes: 0, pending: HashMap::new(), confirmed: HashMap::new() }
    }
}

impl<K: Eq + Hash> Seq<K> {
    // Records a new write for the key and returns its number, the newest so far.
    pub fn begin(&mut self, key: K) -> u64 {
        self.writes += 1;
        self.pending.insert(key, self.writes);
        self.writes
    }

    // Tells whether a reply is for the key's newest write, and stops waiting on it if so.
    pub fn settle(&mut self, key: &K, n: u64) -> bool {
        let newest = self.pending.get(key) == Some(&n);
        if newest {
            self.pending.remove(key);
        }
        newest
    }

    // Tells whether the key still has a write waiting for its reply.
    pub fn pending(&self, key: &K) -> bool {
        self.pending.contains_key(key)
    }

    // Confirms a write only when it is newer than the last confirmed one for the key.
    pub fn confirm(&mut self, key: K, n: u64) -> bool {
        let newer = self.confirmed.get(&key).is_none_or(|&last| n > last);
        if newer {
            self.confirmed.insert(key, n);
        }
        newer
    }
}

// ------------ Library Stores ------------
// Which games the sidebar shows and in what order, each game's looks and per-game choices, and the launcher's
// settings values; every save is shown at once and rolled back if it fails.

// ------------ Library Store ------------
// Which games are shown in the sidebar and in what order (one entry per game, its main or a regional one), which
// regions are ready, and whether first run setup is done. A failed read is tried once more and never opens setup.

// Keeps the first entry of each game in order and drops any other region of a game already kept.
fn one_per_game(ids: Vec<GameId>) -> Vec<GameId> {
    let mut kept: Vec<GameId> = Vec::new();
    for id in ids {
        if !kept.iter().any(|shown| base_of(*shown) == base_of(id)) {
            kept.push(id);
        }
    }
    kept
}

#[derive(Clone, Debug, PartialEq)]
pub struct LibraryPreview {
    pub source: String,
    pub order: Vec<GameId>,
}

#[derive(Debug, PartialEq)]
pub enum Edit {
    NotReady,
    Nothing,
    Save(u64, LibraryConfig),
}

// ------------ The Store ------------
// Every save applies at once and takes the next number; the last order the backend took is kept, and a failed save
// goes back to it only while it is the newest save and its order still shows.

#[derive(Default)]
pub struct LibraryStore {
    pub visible: Vec<GameId>,
    pub ready_regions: Vec<GameId>,
    pub preview: Option<LibraryPreview>,
    pub setup_complete: bool,
    pub hydrated: bool,
    writes: u64,
    pending: u32,
    saved: LibraryConfig,
    saved_seq: u64,
    read_settled: bool,
    detected: Vec<Vec<GameId>>,
}

impl LibraryStore {
    // Returns the shown games and the setup flag as the config that is saved.
    fn config(&self) -> LibraryConfig {
        LibraryConfig { visible: self.visible.clone(), setup_complete: self.setup_complete }
    }

    // Takes the library read and tells whether a failed first read should be tried once more.
    pub fn take_read(&mut self, read: LibraryRead, retried: bool) -> bool {
        let saved = match read {
            LibraryRead::Failed => return !retried,
            LibraryRead::Empty => LibraryConfig::default(),
            LibraryRead::Saved(saved) => saved,
        };
        self.visible = one_per_game(saved.visible);
        self.setup_complete = saved.setup_complete;
        self.hydrated = true;
        false
    }

    // Returns the entry the sidebar shows for a game's family, its main game or one of its regions.
    pub fn shown_of(&self, id: GameId) -> Option<GameId> {
        self.visible.iter().copied().find(|shown| base_of(*shown) == base_of(id))
    }

    // Applies a change at once, drops the preview and returns the numbered save to send.
    fn persist(&mut self, next: LibraryConfig) -> Edit {
        self.writes += 1;
        if self.pending == 0 {
            self.saved = self.config();
        }
        self.pending += 1;
        self.visible = next.visible.clone();
        self.setup_complete = next.setup_complete;
        self.preview = None;
        Edit::Save(self.writes, next)
    }

    // Shows a game in the sidebar, or reports that the library is not read yet or already shows that game.
    pub fn show(&mut self, id: GameId) -> Edit {
        if !self.hydrated {
            return Edit::NotReady;
        }
        if self.shown_of(id).is_some() {
            return Edit::Nothing;
        }
        let mut visible = self.visible.clone();
        visible.push(id);
        self.persist(LibraryConfig { visible, setup_complete: self.setup_complete })
    }

    // Puts a region of a game in the place of the entry the sidebar shows for it, or adds it when none shows.
    pub fn switch_region(&mut self, id: GameId) -> Edit {
        if !self.hydrated {
            return Edit::NotReady;
        }
        let mut visible = self.visible.clone();
        match visible.iter().position(|shown| base_of(*shown) == base_of(id)) {
            Some(at) if visible[at] == id => return Edit::Nothing,
            Some(at) => visible[at] = id,
            None => visible.push(id),
        }
        self.persist(LibraryConfig { visible, setup_complete: self.setup_complete })
    }

    // Hides a game from the sidebar, always keeping at least one shown.
    pub fn hide(&mut self, id: GameId) -> Edit {
        if !self.hydrated {
            return Edit::NotReady;
        }
        if self.visible.len() <= 1 || !self.visible.contains(&id) {
            return Edit::Nothing;
        }
        let visible = self.visible.iter().copied().filter(|shown| *shown != id).collect();
        self.persist(LibraryConfig { visible, setup_complete: self.setup_complete })
    }

    // Moves a shown game to a new place, clamped to the end of the list.
    pub fn move_to(&mut self, id: GameId, to_index: usize) -> Edit {
        if !self.hydrated {
            return Edit::NotReady;
        }
        let Some(from) = self.visible.iter().position(|shown| *shown == id) else {
            return Edit::Nothing;
        };
        let target = to_index.min(self.visible.len() - 1);
        if from == target {
            return Edit::Nothing;
        }
        let mut visible = self.visible.clone();
        visible.remove(from);
        visible.insert(target, id);
        self.persist(LibraryConfig { visible, setup_complete: self.setup_complete })
    }

    // Finishes setup with the picked games in game order, or every main game when none were picked.
    pub fn finish_setup(&mut self, ids: &[GameId]) -> Edit {
        let picked = one_per_game(GameId::ALL.into_iter().filter(|id| ids.contains(id)).collect());
        let visible = if picked.is_empty() { GameId::BASE.to_vec() } else { picked };
        self.persist(LibraryConfig { visible, setup_complete: true })
    }

    // Sets a dragged order preview, or clears it only for the source that set it.
    pub fn set_preview(&mut self, source: &str, order: Option<Vec<GameId>>) -> bool {
        match order {
            Some(order) => {
                self.preview = Some(LibraryPreview { source: source.to_string(), order });
                true
            }
            None if self.preview.as_ref().is_some_and(|preview| preview.source == source) => {
                self.preview = None;
                true
            }
            None => false,
        }
    }

    // Records a save's answer and puts the last saved order back if the newest save failed.
    pub fn settle(&mut self, n: u64, sent: &LibraryConfig, ok: bool) -> bool {
        self.pending = self.pending.saturating_sub(1);
        if ok {
            if n > self.saved_seq {
                self.saved = sent.clone();
                self.saved_seq = n;
            }
            return false;
        }
        if n != self.writes || self.config() != *sent {
            return false;
        }
        self.visible = self.saved.visible.clone();
        self.setup_complete = self.saved.setup_complete;
        true
    }
}

// ------------ Reading and Saving ------------
// After each change the active game is kept among the shown games.

// Switches to the first shown game when the active one is no longer shown.
fn keep_active_game_visible(cx: &mut Cx<'_>) {
    let visible = &cx.stores.library.visible;
    let Some(first) = visible.first().copied() else {
        return;
    };
    if !visible.contains(&cx.stores.ui.active_game) {
        set_active_game(cx, first);
    }
}

// Reads the library and the ready regions from the backend at startup.
pub fn hydrate(cx: &mut Cx<'_>) {
    read(cx, false);
    load_regions(cx);
}

// Reads which regions can be picked now, keeping the last list when the read fails.
pub fn load_regions(cx: &mut Cx<'_>) {
    get_game_regions(cx, |cx, _, ready| {
        if let Some(ready) = ready.filter(|ready| *ready != cx.stores.library.ready_regions) {
            cx.stores.library.ready_regions = ready;
            cx.stores.changed.insert(Changed::LIBRARY);
        }
    });
}

// Reads the library, trying once more after a failure, then lets waiting detected games join.
fn read(cx: &mut Cx<'_>, retried: bool) {
    get_library(cx, move |cx, _, read_back| {
        let applied = !matches!(read_back, LibraryRead::Failed);
        if cx.stores.library.take_read(read_back, retried) {
            return read(cx, true);
        }
        if applied {
            cx.stores.changed.insert(Changed::LIBRARY);
            keep_active_game_visible(cx);
        }
        settle_read(cx);
    });
}

// ------------ Detected Games ------------
// Games found on disk join a finished library once the startup read has settled, however long it takes.

// Marks the startup read as settled and adds the games detected while it ran.
fn settle_read(cx: &mut Cx<'_>) {
    cx.stores.library.read_settled = true;
    for ids in std::mem::take(&mut cx.stores.library.detected) {
        add_detected(cx, &ids);
    }
}

// Shows games found on disk in the sidebar once setup is done, never a second entry of a game already shown.
fn add_detected(cx: &mut Cx<'_>, ids: &[GameId]) {
    if !cx.stores.library.setup_complete {
        return;
    }
    for id in GameId::ALL.into_iter().filter(|id| ids.contains(id)) {
        show(cx, id);
    }
}

// Shows games found on disk now, or once the startup read has settled.
pub fn show_detected(cx: &mut Cx<'_>, ids: Vec<GameId>) {
    if cx.stores.library.read_settled {
        add_detected(cx, &ids);
    } else {
        cx.stores.library.detected.push(ids);
    }
}

// Sends a library change to the backend, reading the library first when it was not ready.
fn run(cx: &mut Cx<'_>, edit: Edit) {
    let (n, sent) = match edit {
        Edit::NotReady => return hydrate(cx),
        Edit::Nothing => return,
        Edit::Save(n, sent) => (n, sent),
    };
    cx.stores.changed.insert(Changed::LIBRARY);
    keep_active_game_visible(cx);
    save_library(cx, &sent.clone(), move |cx, _, ok| {
        if cx.stores.library.settle(n, &sent, ok) {
            cx.stores.changed.insert(Changed::LIBRARY);
            keep_active_game_visible(cx);
        }
    });
}

// Shows a game in the sidebar and saves the library.
pub fn show(cx: &mut Cx<'_>, id: GameId) {
    let edit = cx.stores.library.show(id);
    run(cx, edit);
}

// Shows a region of a game in that game's sidebar place, makes it the active game and saves the library.
pub fn switch_region(cx: &mut Cx<'_>, id: GameId) {
    let edit = cx.stores.library.switch_region(id);
    if !matches!(edit, Edit::NotReady) {
        set_active_game(cx, id);
    }
    run(cx, edit);
}

// Hides a game from the sidebar and saves the library.
pub fn hide(cx: &mut Cx<'_>, id: GameId) {
    let edit = cx.stores.library.hide(id);
    run(cx, edit);
}

// Moves a game in the sidebar and saves the new order.
pub fn move_to(cx: &mut Cx<'_>, id: GameId, to_index: usize) {
    let edit = cx.stores.library.move_to(id, to_index);
    run(cx, edit);
}

// Finishes first run setup with the picked games and saves the library.
pub fn finish_setup(cx: &mut Cx<'_>, ids: &[GameId]) {
    let edit = cx.stores.library.finish_setup(ids);
    run(cx, edit);
}

// Sets or clears the sidebar order preview and marks the library changed when it did.
pub fn set_preview(cx: &mut Cx<'_>, source: &str, order: Option<Vec<GameId>>) {
    if cx.stores.library.set_preview(source, order) {
        cx.stores.changed.insert(Changed::LIBRARY);
    }
}

// ------------ Customization Store ------------
// Per-game looks and settings: wallpaper, game icon, graphics API, download quality, voice pack and playtime color.
// Saves to the backend as you change them and puts a value back when its save fails.

const PLAYTIME_COLOR_PERSIST_DELAY: Duration = Duration::from_millis(300);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MediaSection {
    Wallpaper,
    GameIcons,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ConfigSection {
    GraphicsApi,
    ResourceQuality,
    VoicePack,
}

impl ConfigSection {
    // Returns the per-game config key this section is saved under.
    fn key(self) -> &'static str {
        match self {
            ConfigSection::GraphicsApi => "graphicsApi",
            ConfigSection::ResourceQuality => "resourceQuality",
            ConfigSection::VoicePack => "voicePackLanguage",
        }
    }
}

struct ConfigWrites {
    latest: u64,
    pending: u32,
    saved: Option<String>,
    saved_seq: u64,
}

// ------------ The Store ------------
// A failed media save rolls back only while it is still the newest write of that slice and still shows.
// A failed config save puts back the last value the backend took, and only when no newer write was made.

#[derive(Default)]
pub struct CustomizationStore {
    pub wallpaper: HashMap<GameId, MediaSlice>,
    pub game_icons: HashMap<GameId, MediaSlice>,
    pub graphics_api: HashMap<GameId, GraphicsApi>,
    pub resource_quality: HashMap<GameId, ResourceQuality>,
    pub voice_pack: HashMap<GameId, VoicePackLanguage>,
    pub playtime_color: HashMap<GameId, String>,
    pub hydrated: bool,
    media_writes: HashMap<(MediaSection, GameId), u64>,
    config_writes: HashMap<(ConfigSection, GameId), ConfigWrites>,
    seq: u64,
    color_timers: HashMap<GameId, u64>,
}

pub struct MediaWrite {
    pub n: u64,
    pub previous: Option<MediaSlice>,
}

impl CustomizationStore {
    // Takes the customization read from the backend, keeping what the store had when the read failed.
    pub fn apply(&mut self, read: Option<Customization>) {
        if let Some(read) = read {
            self.wallpaper = read.wallpaper;
            self.game_icons = read.game_icons;
            self.graphics_api = read.graphics_api;
            self.resource_quality = read.resource_quality;
            self.voice_pack = read.voice_pack;
            self.playtime_color = read.playtime_color;
        }
        self.hydrated = true;
    }

    // Returns the game's playtime colour, using the custom one when set.
    pub fn game_color(&self, id: &str) -> Color {
        let custom = id.parse::<GameId>().ok().and_then(|known| self.playtime_color.get(&known));
        game_color(id, custom.map(String::as_str))
    }

    // Returns the wallpaper or game icon map for a media section.
    fn media(&mut self, section: MediaSection) -> &mut HashMap<GameId, MediaSlice> {
        match section {
            MediaSection::Wallpaper => &mut self.wallpaper,
            MediaSection::GameIcons => &mut self.game_icons,
        }
    }

    // Shows a new media slice at once and returns the write number with the slice it replaced.
    pub fn begin_media(&mut self, section: MediaSection, id: GameId, slice: MediaSlice) -> MediaWrite {
        self.seq += 1;
        let n = self.seq;
        self.media_writes.insert((section, id), n);
        let previous = self.media(section).insert(id, slice);
        MediaWrite { n, previous }
    }

    // Puts the previous slice back after a failed save if this write is still newest and shown.
    pub fn settle_media(
        &mut self,
        section: MediaSection,
        id: GameId,
        slice: &MediaSlice,
        write: MediaWrite,
        saved: bool,
    ) -> bool {
        let newest = self.media_writes.get(&(section, id)) == Some(&write.n);
        if newest {
            self.media_writes.remove(&(section, id));
        }
        if saved || !newest || self.media(section).get(&id) != Some(slice) {
            return false;
        }
        match write.previous {
            Some(previous) => self.media(section).insert(id, previous),
            None => self.media(section).remove(&id),
        };
        true
    }

    // Returns a config section's current value for a game as saved text.
    fn config_value(&self, section: ConfigSection, id: GameId) -> Option<String> {
        match section {
            ConfigSection::GraphicsApi => self.graphics_api.get(&id).map(|api| api.as_str().to_string()),
            ConfigSection::ResourceQuality => self.resource_quality.get(&id).map(|q| q.as_str().to_string()),
            ConfigSection::VoicePack => self.voice_pack.get(&id).map(|language| language.as_str().to_string()),
        }
    }

    // Sets or clears a config section's value for a game from its saved text.
    fn put_config(&mut self, section: ConfigSection, id: GameId, value: Option<&str>) {
        fn put<T>(map: &mut HashMap<GameId, T>, id: GameId, value: Option<T>) {
            match value {
                Some(value) => map.insert(id, value),
                None => map.remove(&id),
            };
        }
        match section {
            ConfigSection::GraphicsApi => put(&mut self.graphics_api, id, value.and_then(|v| v.parse().ok())),
            ConfigSection::ResourceQuality => put(&mut self.resource_quality, id, value.and_then(|v| v.parse().ok())),
            ConfigSection::VoicePack => put(&mut self.voice_pack, id, value.and_then(|v| v.parse().ok())),
        }
    }

    // Shows a new config value at once and returns its write number, remembering the last saved one.
    pub fn begin_config(&mut self, section: ConfigSection, id: GameId, value: &str) -> u64 {
        self.seq += 1;
        let n = self.seq;
        let saved = self.config_value(section, id);
        let writes = self.config_writes.entry((section, id)).or_insert(ConfigWrites {
            latest: n,
            pending: 0,
            saved,
            saved_seq: 0,
        });
        writes.latest = n;
        writes.pending += 1;
        self.put_config(section, id, Some(value));
        n
    }

    // Puts the last value the backend took back after a failed save, unless a newer write was made.
    pub fn settle_config(&mut self, section: ConfigSection, id: GameId, value: &str, n: u64, saved: bool) -> bool {
        let Some(writes) = self.config_writes.get_mut(&(section, id)) else {
            return false;
        };
        writes.pending = writes.pending.saturating_sub(1);
        let (latest, back) = (writes.latest, writes.saved.clone());
        if saved && n > writes.saved_seq {
            writes.saved = Some(value.to_string());
            writes.saved_seq = n;
        }
        if writes.pending == 0 {
            self.config_writes.remove(&(section, id));
        }
        if saved || latest != n || self.config_value(section, id).as_deref() != Some(value) {
            return false;
        }
        self.put_config(section, id, back.as_deref());
        true
    }

    // Shows a new playtime colour at once and returns the number that its delayed save waits on.
    pub fn begin_color(&mut self, id: GameId, color: Option<&str>) -> u64 {
        match color.filter(|color| !color.is_empty()) {
            Some(color) => self.playtime_color.insert(id, color.to_string()),
            None => self.playtime_color.remove(&id),
        };
        self.seq += 1;
        self.color_timers.insert(id, self.seq);
        self.seq
    }

    // Tells whether this colour change is still the newest, so its save should go ahead.
    pub fn color_due(&mut self, id: GameId, n: u64) -> bool {
        let due = self.color_timers.get(&id) == Some(&n);
        if due {
            self.color_timers.remove(&id);
        }
        due
    }
}

// ------------ Reading and Saving ------------

// Reads every game's customization from the backend, then runs the follow-up.
pub fn hydrate_customization(cx: &mut Cx<'_>, then: impl FnOnce(&mut Cx<'_>, &mut Screens) + 'static) {
    get_customization(cx, move |cx, screens, read| {
        cx.stores.customization.apply(read);
        cx.stores.changed.insert(Changed::CUSTOMIZATION);
        then(cx, screens);
    });
}

// Marks the customization as changed.
fn mark_library(stores: &mut Stores) {
    stores.changed.insert(Changed::CUSTOMIZATION);
}

// Shows a wallpaper or game icon at once and saves it, rolling it back if the save fails.
fn set_media(cx: &mut Cx<'_>, section: MediaSection, id: GameId, slice: MediaSlice) {
    let sent = slice.clone();
    let write = cx.stores.customization.begin_media(section, id, slice.clone());
    mark_library(cx.stores);
    let settle = move |cx: &mut Cx<'_>, _: &mut Screens, saved: bool| {
        if cx.stores.customization.settle_media(section, id, &slice, write, saved) {
            mark_library(cx.stores);
        }
    };
    match section {
        MediaSection::Wallpaper => save_wallpaper(cx, id, &sent, settle),
        MediaSection::GameIcons => save_game_icon(cx, id, &sent, settle),
    }
}

// Sets a game's wallpaper and saves it.
pub fn set_wallpaper(cx: &mut Cx<'_>, id: GameId, slice: MediaSlice) {
    set_media(cx, MediaSection::Wallpaper, id, slice);
}

// Sets a game's icon and saves it.
pub fn set_game_icon(cx: &mut Cx<'_>, id: GameId, slice: MediaSlice) {
    set_media(cx, MediaSection::GameIcons, id, slice);
}

// Shows a per-game config value at once and saves it, putting the old one back on failure.
fn save_config(cx: &mut Cx<'_>, section: ConfigSection, id: GameId, value: &str) {
    let n = cx.stores.customization.begin_config(section, id, value);
    mark_library(cx.stores);
    let key = format!("games.{}.{}", id.as_str(), section.key());
    let value = value.to_string();
    set_config_value(cx, &key, json!(value), move |cx, _, saved| {
        if cx.stores.customization.settle_config(section, id, &value, n, saved) {
            mark_library(cx.stores);
        }
    });
}

// Sets a game's graphics API and saves it.
pub fn set_graphics_api(cx: &mut Cx<'_>, id: GameId, api: GraphicsApi) {
    save_config(cx, ConfigSection::GraphicsApi, id, api.as_str());
}

// Sets a game's download quality and saves it.
pub fn set_resource_quality(cx: &mut Cx<'_>, id: GameId, quality: ResourceQuality) {
    save_config(cx, ConfigSection::ResourceQuality, id, quality.as_str());
}

// Sets a game's voice pack language and saves it.
pub fn set_voice_pack(cx: &mut Cx<'_>, id: GameId, language: VoicePackLanguage) {
    save_config(cx, ConfigSection::VoicePack, id, language.as_str());
}

// Sets a game's playtime colour, saving only the last change after a short pause.
pub fn set_playtime_color(cx: &mut Cx<'_>, id: GameId, color: Option<&str>) {
    let n = cx.stores.customization.begin_color(id, color);
    mark_library(cx.stores);
    let key = format!("games.{}.playtimeColor", id.as_str());
    let Some(color) = color.filter(|color| !color.is_empty()).map(str::to_string) else {
        cx.stores.customization.color_due(id, n);
        set_config_value(cx, &key, json!(""), |_, _, _| {});
        return;
    };
    cx.after(PLAYTIME_COLOR_PERSIST_DELAY, move |cx, _| {
        if cx.stores.customization.color_due(id, n) {
            set_config_value(cx, &key, json!(color), |_, _, _| {});
        }
    });
}

// ------------ Settings Store ------------
// The launcher's settings values, shown at once, saved to the backend and rolled back if saving fails.
// A new language marks its own bit, and a new Interface size closes the pop-outs before the window rescales.

const LANGUAGE: &str = "language";
const UI_SCALE: &str = "uiScale";

// Returns the setting key a change event names, or nothing when it names none.
pub fn changed_setting_key(change: &SettingChange) -> Option<&str> {
    change.key.as_deref().filter(|key| !key.is_empty())
}

// Tells whether a change event concerns the launcher settings rather than a game's own settings.
pub fn change_touches_settings(change: &SettingChange) -> bool {
    changed_setting_key(change).is_none_or(|key| !key.contains('.') || key.starts_with("behavior."))
}

// Settings the read derives from other values, or that the backend may clamp or heal on save, so only a read is sure.
const REREAD_SETTINGS: [&str; 5] =
    ["animatedWallpaper", "disableAnimations", "updateBehavior", "activeGameId", "overlayDefaults"];

// Reads a change event's setting id and value as the settings read would show them, or none when only a read can tell.
pub fn changed_setting(change: &SettingChange) -> Option<(&str, String)> {
    let key = changed_setting_key(change)?;
    let id = key.strip_prefix("behavior.").unwrap_or(key);
    let healed = ["download", "shader"].iter().any(|prefix| id.starts_with(prefix));
    if id.contains('.') || healed || REREAD_SETTINGS.contains(&id) {
        return None;
    }
    let value = change.value.as_ref()?.as_str();
    (!matches!(value, "" | "null" | "undefined")).then(|| (id, value.to_string()))
}

// Reads the mods switch a change event carried, or none when it carried no plain on or off.
fn changed_switch(change: &SettingChange) -> Option<bool> {
    match change.value.as_ref()? {
        SettingValue::Flag(on) => Some(*on),
        SettingValue::Text(text) => text.parse().ok(),
    }
}

// ------------ The Store ------------
// A failed save rolls back only while it is the newest write and its value still shows.
// A read merges only keys with no write waiting or saved since it began, and repeat asks rerun it once.

pub struct SettingsStore {
    pub values: HashMap<String, String>,
    pub hydrated: bool,
    seq: Seq<String>,
    confirmed: HashMap<String, String>,
    written: HashSet<String>,
    hydrating: bool,
    rerun: bool,
}

impl Default for SettingsStore {
    // Starts with every setting at its default value, before the first read.
    fn default() -> SettingsStore {
        SettingsStore {
            values: SETTINGS_DEFAULTS.iter().map(|(key, value)| (key.to_string(), value.to_string())).collect(),
            hydrated: false,
            seq: Seq::default(),
            confirmed: HashMap::new(),
            written: HashSet::new(),
            hydrating: false,
            rerun: false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pulled {
    Done { changed: bool },
    Again { changed: bool },
}

impl SettingsStore {
    // Returns a setting's shown value, or an empty string when it has none.
    pub fn value(&self, id: &str) -> &str {
        self.values.get(id).map_or("", String::as_str)
    }

    // Returns the clock format the time format setting asks for.
    pub fn time_format(&self) -> TimeFormat {
        TimeFormat::parse(self.value("timeFormat"))
    }

    // Shows a new value at once and returns the write's number.
    pub fn begin_write(&mut self, id: &str, value: &str) -> u64 {
        self.values.insert(id.to_string(), value.to_string());
        self.seq.begin(id.to_string())
    }

    // Settles a save reply, rolling a failed newest write back, and tells whether the shown value changed.
    pub fn settle_write(&mut self, id: &str, value: &str, n: u64, saved: bool) -> bool {
        let newest = self.seq.settle(&id.to_string(), n);
        if saved {
            self.written.insert(id.to_string());
            if self.seq.confirm(id.to_string(), n) {
                self.confirmed.insert(id.to_string(), value.to_string());
            }
            return false;
        }
        if !newest || self.values.get(id).map(String::as_str) != Some(value) {
            return false;
        }
        match self.confirmed.get(id).cloned().or_else(|| default_value(id).map(str::to_string)) {
            Some(back) => self.values.insert(id.to_string(), back),
            None => self.values.remove(id),
        };
        true
    }

    // Takes a value a change event carried, unless a write of it is waiting, and says whether it changed.
    pub fn heard(&mut self, id: &str, value: String) -> bool {
        if self.hydrating {
            self.written.insert(id.to_string());
        }
        self.confirmed.insert(id.to_string(), value.clone());
        if self.seq.pending(&id.to_string()) || self.values.get(id) == Some(&value) {
            return false;
        }
        self.values.insert(id.to_string(), value);
        true
    }

    // Starts a read of the settings, or marks one more run and returns false while one is running.
    pub fn begin_pull(&mut self) -> bool {
        if self.hydrating {
            self.rerun = true;
            return false;
        }
        self.hydrating = true;
        self.rerun = false;
        self.written.clear();
        true
    }

    // Merges a read's values without undoing newer writes, and says whether to read once more.
    pub fn pulled(&mut self, remote: HashMap<String, String>) -> Pulled {
        let mut changed = false;
        for (id, value) in remote {
            if self.written.contains(&id) {
                continue;
            }
            self.confirmed.insert(id.clone(), value.clone());
            if self.seq.pending(&id) || self.values.get(&id) == Some(&value) {
                continue;
            }
            self.values.insert(id, value);
            changed = true;
        }
        if self.rerun {
            self.rerun = false;
            self.written.clear();
            return Pulled::Again { changed };
        }
        self.hydrating = false;
        if !self.hydrated {
            self.hydrated = true;
            changed = true;
        }
        Pulled::Done { changed }
    }
}

// ------------ Language ------------
// After any change the store compares the language with what it was before it; the first read applies the language
// even when it did not change, as the web did when the store loaded.

struct Before {
    language: String,
}

// Notes the language before a change so the change can tell whether it moved.
fn before(stores: &Stores) -> Before {
    Before { language: stores.settings.value(LANGUAGE).to_string() }
}

// Applies the language when it changed, or on the first read, and refreshes the menu words.
fn after(cx: &mut Cx<'_>, was: Before, first_read: bool) {
    let language = cx.stores.settings.value(LANGUAGE).to_string();
    if (first_read || language != was.language) && text::set_language(&language) {
        cx.stores.changed.insert(Changed::LANGUAGE);
        peebify_ui::clipboard::set_menu_words(cx.ui, text::menu_words());
    }
}

// ------------ Saving and Reading ------------
// A value can show at once and be held back from the backend until its dropdown has poured back in, so a new
// Interface size rescales the window only once nothing is left sliding in the old one.

pub struct Held {
    id: String,
    value: SettingValue,
    n: u64,
    rescale: bool,
}

// Tells whether saving this value would change the Interface size.
pub fn rescales(stores: &Stores, id: &str, value: &str) -> bool {
    id == UI_SCALE && stores.settings.value(UI_SCALE) != value
}

// Shows a setting's new value and saves it to the backend straight away.
pub fn set(cx: &mut Cx<'_>, id: &str, value: SettingValue) {
    let held = hold(cx, id, value);
    save(cx, held);
}

// Shows a setting's new value at once and returns it held, not yet saved to the backend.
pub fn hold(cx: &mut Cx<'_>, id: &str, value: SettingValue) -> Held {
    let rescale = rescales(cx.stores, id, value.as_str());
    let was = before(cx.stores);
    let n = cx.stores.settings.begin_write(id, value.as_str());
    cx.stores.changed.insert(Changed::SETTINGS);
    after(cx, was, false);
    Held { id: id.to_string(), value, n, rescale }
}

// Saves a held value to the backend, bracing for a rescale first, and rolls back if it fails.
pub fn save(cx: &mut Cx<'_>, held: Held) {
    let Held { id, value, n, rescale } = held;
    if rescale {
        assets::brace(cx);
    }
    let (key, written) = (id.clone(), value.as_str().to_string());
    set_setting(cx, &id, value, move |cx, _, saved| {
        let was = before(cx.stores);
        if cx.stores.settings.settle_write(&key, &written, n, saved) {
            cx.stores.changed.insert(Changed::SETTINGS);
            after(cx, was, false);
        }
    });
}

// Shows a setting's value a change event carried, applying the language when it moved.
fn hear_setting(cx: &mut Cx<'_>, id: &str, value: String) {
    let was = before(cx.stores);
    if cx.stores.settings.heard(id, value) {
        cx.stores.changed.insert(Changed::SETTINGS);
        after(cx, was, false);
    }
}

// Reads the settings from the backend, or reruns the running read once it lands.
pub fn hydrate_settings(cx: &mut Cx<'_>) {
    if cx.stores.settings.begin_pull() {
        pull(cx);
    }
}

// Reads the settings once and reads again when more reads were asked for meanwhile.
fn pull(cx: &mut Cx<'_>) {
    get_settings(cx, |cx, _, reply| {
        let was = before(cx.stores);
        let first_read = !cx.stores.settings.hydrated;
        let pulled = cx.stores.settings.pulled(reply.settings);
        let (Pulled::Done { changed } | Pulled::Again { changed }) = pulled;
        if changed {
            cx.stores.changed.insert(Changed::SETTINGS);
        }
        after(cx, was, first_read && cx.stores.settings.hydrated);
        if matches!(pulled, Pulled::Again { .. }) {
            pull(cx);
        }
    });
}

// Takes the setting a backend change event carried, or reloads the settings, mods switch, customization or library.
pub fn settings_changed(cx: &mut Cx<'_>, change: &SettingChange) {
    let key = changed_setting_key(change).map(str::to_string);
    if change_touches_settings(change) {
        match changed_setting(change) {
            Some((id, value)) => hear_setting(cx, id, value),
            None => hydrate_settings(cx),
        }
    }
    if matches!(key.as_deref(), None | Some("modsEnabled" | "behavior.modsEnabled")) {
        match changed_switch(change).filter(|_| key.is_some()) {
            Some(enabled) => set_master_enabled(cx, enabled),
            None => hydrate_master_enabled(cx),
        }
    }
    match key.as_deref() {
        None => {
            hydrate_customization(cx, |_, _| {});
            hydrate(cx);
        }
        Some(key) if key.starts_with("games.") && key.ends_with(".voicePackLanguage") => {
            hydrate_customization(cx, |_, _| {});
        }
        Some(_) => {}
    }
}

// ------------ Session Stores ------------
// What this run of the window shows: the page, game and window state, the tabs left open on each page, the open
// dialog, the notifications and toasts, and the overlay's status and config.

// ------------ UI Store ------------
// The current page, the active game, the app version, the online state and the window's state. Every start opens on
// Home; the game is kept across restarts in the interface state file and the backend's config settles it after boot.

const GAME_KEY: &str = "activeGame";
const ACTIVE_GAME_KEY: &str = "behavior.activeGameId";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum View {
    #[default]
    Home,
    Playtime,
    Gallery,
    Mods,
    Settings,
    Downloads,
}

impl View {
    pub const ALL: [View; 6] = [View::Home, View::Playtime, View::Gallery, View::Mods, View::Settings, View::Downloads];

    // Returns the name a page is saved and linked under.
    pub fn as_str(self) -> &'static str {
        match self {
            View::Home => "home",
            View::Playtime => "playtime",
            View::Gallery => "gallery",
            View::Mods => "mods",
            View::Settings => "settings",
            View::Downloads => "downloads",
        }
    }
}

impl FromStr for View {
    type Err = ();

    // Reads a page from its saved name, failing on names no page has.
    fn from_str(value: &str) -> Result<View, ()> {
        View::ALL.into_iter().find(|view| view.as_str() == value).ok_or(())
    }
}

// Returns the saved active game, or the first game when none or an unknown one was saved.
pub fn game_of(saved: Option<&Value>) -> GameId {
    saved.and_then(Value::as_str).and_then(|id| id.parse().ok()).unwrap_or(GameId::ALL[0])
}

// ------------ The Store ------------
// The facts every page reads. A network or maximize event that arrives before the first read wins over it.

pub struct UiStore {
    pub active_game: GameId,
    pub active_view: View,
    pub app_version: String,
    pub build_type: BuildType,
    pub online: bool,
    pub maximized: bool,
    pub covered: bool,
    pub away: bool,
    pub power_save: bool,
    pub focused: bool,
    pub shown: bool,
    online_heard: bool,
    maximized_heard: bool,
}

impl Default for UiStore {
    // Starts on Home with the first game, online and the window not maximized.
    fn default() -> UiStore {
        UiStore {
            active_game: GameId::ALL[0],
            active_view: View::Home,
            app_version: String::new(),
            build_type: BuildType::Stable,
            online: true,
            maximized: false,
            covered: false,
            away: false,
            power_save: false,
            focused: false,
            shown: false,
            online_heard: false,
            maximized_heard: false,
        }
    }
}

impl UiStore {
    // Opens on Home with the active game saved in the interface state file.
    pub fn restore(&mut self) {
        self.active_view = View::Home;
        self.active_game = game_of(tray::get(GAME_KEY).as_ref());
    }
}

// Sets one UI field, marking the UI changed only when the value differs.
fn put<T: PartialEq>(stores: &mut Stores, field: impl FnOnce(&mut UiStore) -> &mut T, value: T) {
    let slot = field(&mut stores.ui);
    if *slot != value {
        *slot = value;
        stores.changed.insert(Changed::UI);
    }
}

// ------------ Changes ------------
// Each write marks the UI bit when it changed something. A page switch lasts for this run only; the page dissolve
// belongs to the shell.

// Switches to another page for this run only.
pub fn set_view(cx: &mut Cx<'_>, view: View) {
    put(cx.stores, |ui| &mut ui.active_view, view);
}

// Makes a game active, saves it and moves the settings page with it, returning false when already active.
fn follow_active_game(stores: &mut Stores, id: GameId) -> bool {
    if stores.ui.active_game == id {
        return false;
    }
    tray::put(GAME_KEY, json!(id.as_str()));
    put(stores, |ui| &mut ui.active_game, id);
    stores.session.settings_game = id;
    stores.changed.insert(Changed::SESSION);
    true
}

// Makes a game active and tells the backend, doing nothing when it already is.
pub fn set_active_game(cx: &mut Cx<'_>, id: GameId) {
    if follow_active_game(cx.stores, id) {
        apply_active_game(cx, id);
    }
}

// Points the settings page at the restored game, then follows the backend's saved active game.
pub fn hydrate_active_game(cx: &mut Cx<'_>) {
    let restored = cx.stores.ui.active_game;
    if cx.stores.session.settings_game != restored {
        cx.stores.session.settings_game = restored;
        cx.stores.changed.insert(Changed::SESSION);
    }
    get_config_value(cx, ACTIVE_GAME_KEY, |cx, _, value| {
        if let Some(id) = value.as_ref().and_then(Value::as_str).and_then(|id| id.parse::<GameId>().ok()) {
            follow_active_game(cx.stores, id);
        }
    });
}

// Stores the app version and build type.
pub fn set_app_info(stores: &mut Stores, info: AppInfo) {
    put(stores, |ui| &mut ui.app_version, info.version);
    put(stores, |ui| &mut ui.build_type, info.build_type);
}

// Reads the app version and build type from the backend.
pub fn hydrate_app_info(cx: &mut Cx<'_>) {
    app_info(cx, |cx, _, info| set_app_info(cx.stores, info));
}

// Records an online or offline event, which then wins over any read still answering.
pub fn network_changed(stores: &mut Stores, online: bool) {
    stores.ui.online_heard = true;
    put(stores, |ui| &mut ui.online, online);
}

// Reads the network state unless an online event already arrived.
pub fn hydrate_online(cx: &mut Cx<'_>) {
    get_network_status(cx, |cx, _, online| {
        if let Some(online) = online.filter(|_| !cx.stores.ui.online_heard) {
            put(cx.stores, |ui| &mut ui.online, online);
        }
    });
}

// Records a maximize event, which then wins over any read still answering.
pub fn maximized_changed(stores: &mut Stores, maximized: bool) {
    stores.ui.maximized_heard = true;
    put(stores, |ui| &mut ui.maximized, maximized);
}

// Reads whether the window is maximized unless a maximize event already arrived.
pub fn hydrate_maximized(cx: &mut Cx<'_>) {
    get_window_maximized(cx, |cx, _, maximized| {
        if !cx.stores.ui.maximized_heard {
            put(cx.stores, |ui| &mut ui.maximized, maximized);
        }
    });
}

// Records whether other windows cover the launcher window.
pub fn set_covered(stores: &mut Stores, covered: bool) {
    put(stores, |ui| &mut ui.covered, covered);
}

// Records whether the display is off, so nobody can see the window.
pub fn set_away(stores: &mut Stores, away: bool) {
    put(stores, |ui| &mut ui.away, away);
}

// Tells whether someone can see the window: the display is on and it is focused or uncovered.
pub fn seen(ui: &UiStore, focused: bool) -> bool {
    !ui.away && (focused || !ui.covered)
}

// Records whether the launcher is saving power.
pub fn set_power_save(stores: &mut Stores, power_save: bool) {
    put(stores, |ui| &mut ui.power_save, power_save);
}

// Records that the launcher window has been shown since the start.
pub fn set_window_shown(stores: &mut Stores) {
    put(stores, |ui| &mut ui.shown, true);
}

// Records whether the launcher window has the focus.
pub fn set_focused(stores: &mut Stores, focused: bool) {
    put(stores, |ui| &mut ui.focused, focused);
}

// ------------ Session UI Store ------------
// Remembers the tab, range and game open on the Settings, Mods and Playtime pages while running. A link to one
// game's shaders leaves its id here for Settings, Games to bring its Shaders group into view.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ModsTab {
    #[default]
    Installed,
    Browse,
}

pub struct SessionUiStore {
    pub settings_cat: SettingsCategory,
    pub settings_game: GameId,
    pub shaders_game: Option<String>,
    pub mods_tab: ModsTab,
    pub playtime_range: PlaytimeRange,
    pub playtime_game: GameFilter,
}

impl Default for SessionUiStore {
    // Starts on General settings, installed mods and a month of every game.
    fn default() -> SessionUiStore {
        SessionUiStore {
            settings_cat: SettingsCategory::General,
            settings_game: GameId::ALL[0],
            shaders_game: None,
            mods_tab: ModsTab::Installed,
            playtime_range: PlaytimeRange::Month,
            playtime_game: GameFilter::All,
        }
    }
}

// Sets one remembered field, marking the session changed only when the value differs.
fn put_session<T: PartialEq>(stores: &mut Stores, field: impl FnOnce(&mut SessionUiStore) -> &mut T, value: T) {
    let slot = field(&mut stores.session);
    if *slot != value {
        *slot = value;
        stores.changed.insert(Changed::SESSION);
    }
}

// Remembers the settings category last open.
pub fn set_settings_cat(stores: &mut Stores, cat: SettingsCategory) {
    put_session(stores, |s| &mut s.settings_cat, cat);
}

// Remembers the game whose settings were last open.
pub fn set_settings_game(stores: &mut Stores, id: GameId) {
    put_session(stores, |s| &mut s.settings_game, id);
}

// Opens Settings, Games on one game and asks for its Shaders group to be brought into view.
pub fn show_shaders_game(stores: &mut Stores, id: GameId) {
    put_session(stores, |s| &mut s.settings_cat, SettingsCategory::Games);
    put_session(stores, |s| &mut s.settings_game, id);
    put_session(stores, |s| &mut s.shaders_game, Some(id.as_str().to_string()));
}

// Remembers whether the Mods page shows installed mods or the browser.
pub fn set_mods_tab(stores: &mut Stores, tab: ModsTab) {
    put_session(stores, |s| &mut s.mods_tab, tab);
}

// Remembers the time range the Playtime page shows.
pub fn set_playtime_range(stores: &mut Stores, range: PlaytimeRange) {
    put_session(stores, |s| &mut s.playtime_range, range);
}

// Remembers which game the Playtime page is filtered to.
pub fn set_playtime_game(stores: &mut Stores, game: GameFilter) {
    put_session(stores, |s| &mut s.playtime_game, game);
}

// ------------ Modal Store ------------
// Which dialog is open: a confirm box, the install dialog or window of a game, or what is new. Only one is open at a
// time.

#[derive(Clone)]
pub struct Confirm {
    pub title: String,
    pub message: String,
    pub confirm_label: Option<String>,
    pub cancel_label: Option<Option<String>>,
    pub danger: bool,
    pub on_confirm: Run,
}

#[derive(Clone)]
pub struct ConfirmExtra {
    pub label: String,
    pub run: Run,
    pub on_cancel: Run,
}

#[derive(Clone)]
pub enum Modal {
    Confirm(Confirm),
    Install(GameId),
    WhatsNew { version: String, notes: String },
    Game(GameId),
}

#[derive(Default)]
pub struct ModalStore {
    pub modal: Option<Modal>,
    pub listed: Vec<String>,
    pub extra: Option<ConfirmExtra>,
    install_token: u64,
    ending_told: bool,
}

// Opens the dialog, replacing whichever one was open.
pub fn open(stores: &mut Stores, modal: Modal) {
    stores.modal.modal = Some(modal);
    stores.modal.listed.clear();
    stores.modal.extra = None;
    stores.changed.insert(Changed::MODAL);
}

// Opens a confirm box in place of any open dialog.
pub fn open_confirm(stores: &mut Stores, confirm: Confirm) {
    open(stores, Modal::Confirm(confirm));
}

// Opens a confirm box with a second choice beside its confirm button and a run for closing it without a choice.
pub fn open_extra_confirm(stores: &mut Stores, confirm: Confirm, extra: ConfirmExtra) {
    open(stores, Modal::Confirm(confirm));
    stores.modal.extra = Some(extra);
}

// Opens a confirm box that shows a scrolling list of lines under its message.
pub fn open_listed_confirm(stores: &mut Stores, confirm: Confirm, listed: Vec<String>) {
    open(stores, Modal::Confirm(confirm));
    stores.modal.listed = listed;
}

// Closes the open dialog, doing nothing when none is open.
pub fn close(stores: &mut Stores) {
    if stores.modal.modal.take().is_none() {
        return;
    }
    stores.changed.insert(Changed::MODAL);
}

// ------------ The Ending Note ------------
// Every start says once that Peebify Lite is ending and what replaces it, as soon as the window is open, setup is done
// and no other dialog is in the way.

// Tells whether the ending note is still to be shown and nothing stands in its way.
fn ending_due(stores: &Stores) -> bool {
    let seen = stores.ui.shown && !stores.ui.power_save;
    let ready = stores.settings.hydrated && stores.library.hydrated && stores.library.setup_complete;
    seen && ready && !stores.modal.ending_told && stores.modal.modal.is_none()
}

// Opens the ending note once per start, when it is due.
pub fn tell_ending(stores: &mut Stores) {
    if !ending_due(stores) {
        return;
    }
    stores.modal.ending_told = true;
    let note = Confirm {
        title: t("app.ending.title"),
        message: t("app.ending.message"),
        confirm_label: Some(t("app.ending.get")),
        cancel_label: Some(Some(t("common.notNow"))),
        danger: false,
        on_confirm: Rc::new(|cx, _| open_external(cx, PEEBIFY_SITE_URL)),
    };
    open_confirm(stores, note);
}

// ------------ The Install Dialog ------------
// A game whose dialog data (a managed game's) or pictures are not ready yet waits up to a second for them, then opens
// only if no other dialog opened meanwhile and no newer install was asked for; a ready one opens at once.

// Opens a game's install dialog at once when ready, else after its data loads if nothing else opened.
pub fn open_install(cx: &mut Cx<'_>, id: GameId) {
    cx.stores.modal.install_token += 1;
    let token = cx.stores.modal.install_token;
    if install_ready(cx, id) {
        warm_install(cx, id);
        open(cx.stores, Modal::Install(id));
        return;
    }
    when_install_ready(cx, id, move |cx, _| {
        if token == cx.stores.modal.install_token && cx.stores.modal.modal.is_none() {
            open(cx.stores, Modal::Install(id));
        }
    });
}

// ------------ Notifications ------------
// The notification list and toasts, and the icon and colors each notification type is drawn with. The main window and
// the drawer each keep one.

// ------------ Notification Store ------------
// The notification list and the short lived toasts. Repeated errors in a row are collapsed so they don't flood the
// screen. Every rule takes the time it runs at, in milliseconds since the epoch.

const ERROR_DEDUPE_MS: f64 = 5000.0;
const MAX_ITEMS: usize = 50;
const MAX_TOASTS: usize = 4;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum NotifType {
    #[default]
    Info,
    Progress,
    Success,
    Warning,
    Error,
}

pub type Run = Rc<dyn Fn(&mut Cx<'_>, &mut Screens)>;

#[derive(Clone)]
pub struct NotifAction {
    pub label: String,
    pub run: Run,
}

#[derive(Clone)]
pub struct Notification {
    pub id: u64,
    pub kind: NotifType,
    pub title: String,
    pub text: String,
    pub time: f64,
    pub read: bool,
    pub action: Option<NotifAction>,
    pub key: Option<String>,
    pub target: Option<Target>,
}

#[derive(Clone)]
pub struct Notice {
    pub kind: NotifType,
    pub title: String,
    pub text: String,
    pub action: Option<NotifAction>,
    pub key: Option<String>,
    pub target: Option<Target>,
}

impl Notice {
    // Makes a notice of the given type with no action and no key.
    pub fn new(kind: NotifType, title: String, text: String) -> Notice {
        Notice { kind, title, text, action: None, key: None, target: None }
    }

    // Sets the key under which a newer notice replaces an older one of any kind.
    pub fn key(mut self, key: Option<String>) -> Notice {
        self.key = key;
        self
    }

    // Adds a button with this label that runs the given action.
    pub fn action(mut self, label: String, run: Run) -> Notice {
        self.action = Some(NotifAction { label, run });
        self
    }

    // Sets the page, and maybe the game, a click on the notice's row opens.
    pub fn target(mut self, view: View, game: Option<GameId>) -> Notice {
        self.target = Some(Target { view, game });
        self
    }
}

// Builds the notification key a game's job work and outcome share, so each replaces the one before.
pub fn job_key(game_id: &str) -> String {
    format!("job:{game_id}")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Target {
    pub view: View,
    pub game: Option<GameId>,
}

// Adds the notice for a game's job under way, which the job's outcome replaces later.
pub fn job_working(stores: &mut Stores, id: GameId, title: String, text: String) {
    let key = Some(job_key(id.as_str()));
    let notice = Notice::new(NotifType::Progress, title, text).key(key).target(View::Downloads, Some(id));
    stores.notifications.push(notice, now_ms());
    stores.changed.insert(Changed::NOTIFICATIONS);
}

#[derive(Default)]
pub struct Notifications {
    pub items: Vec<Notification>,
    pub toasts: Vec<Notification>,
    pub open: bool,
    pub fresh: Vec<u64>,
    made: u64,
    pub rev: u64,
    saved: u64,
}

impl Notifications {
    // Hands out the next notification id, never reused.
    fn next_id(&mut self) -> u64 {
        self.made += 1;
        self.made
    }

    // Marks the list changed, so the next turn keeps it on disk.
    fn touch(&mut self) {
        self.rev += 1;
    }

    // Adds a toast and drops the oldest ones past the toast limit.
    fn add_toast(&mut self, item: Notification) {
        self.toasts.push(item);
        let over = self.toasts.len().saturating_sub(MAX_TOASTS);
        self.toasts.drain(..over);
    }

    // Adds a notice with a toast while the panel is shut, replacing one under its key and skipping repeated errors.
    pub fn push(&mut self, notice: Notice, now_ms: f64) {
        let repeated = |item: &Notification| {
            item.kind == NotifType::Error
                && (item.text == notice.text || (notice.key.is_some() && item.key == notice.key))
                && now_ms - item.time < ERROR_DEDUPE_MS
        };
        if notice.kind == NotifType::Error && self.items.iter().any(repeated) {
            return;
        }
        if notice.key.is_some() {
            self.items.retain(|item| item.key != notice.key);
            self.toasts.retain(|item| item.key != notice.key);
        }
        let item = Notification {
            id: self.next_id(),
            kind: notice.kind,
            title: notice.title,
            text: notice.text,
            time: now_ms,
            read: self.open,
            action: notice.action,
            key: notice.key,
            target: notice.target,
        };
        if self.open {
            self.fresh.push(item.id);
        } else {
            self.add_toast(item.clone());
        }
        self.items.insert(0, item);
        self.items.truncate(MAX_ITEMS);
        self.touch();
    }

    // Shows a toast only, never kept in the list, and nothing while the panel is open.
    pub fn toast(&mut self, notice: Notice, now_ms: f64) {
        if self.open {
            return;
        }
        let item = Notification {
            id: self.next_id(),
            kind: notice.kind,
            title: notice.title,
            text: notice.text,
            time: now_ms,
            read: true,
            action: notice.action,
            key: None,
            target: notice.target,
        };
        self.add_toast(item);
    }

    // Removes a notification from the list and from the toasts.
    pub fn dismiss(&mut self, id: u64) {
        self.items.retain(|item| item.id != id);
        self.toasts.retain(|item| item.id != id);
        self.touch();
    }

    // Removes a toast while keeping its notification in the list.
    pub fn dismiss_toast(&mut self, id: u64) {
        self.toasts.retain(|item| item.id != id);
    }

    // Empties the notification list and the toasts.
    pub fn clear_all(&mut self) {
        self.items.clear();
        self.toasts.clear();
        self.touch();
    }

    // Opens the panel when closed and closes it when open.
    pub fn toggle_panel(&mut self) {
        let open = !self.open;
        self.set_open(open);
    }

    // Opens or closes the panel; opening notes which notifications were unread, then marks all read and clears toasts.
    pub fn set_open(&mut self, open: bool) {
        if open && !self.open {
            self.fresh = self.items.iter().filter(|item| !item.read).map(|item| item.id).collect();
        }
        self.open = open;
        if open {
            for item in &mut self.items {
                item.read = true;
            }
            self.toasts.clear();
            self.touch();
        }
    }

    // Gives the list to keep on disk when it changed since the last save, leaving out work still under way.
    pub fn unsaved(&mut self) -> Option<Value> {
        if self.rev == self.saved {
            return None;
        }
        self.saved = self.rev;
        let kept = self.items.iter().filter(|item| item.kind != NotifType::Progress).map(|item| {
            json!({
                "kind": kind_name(item.kind),
                "title": item.title,
                "text": item.text,
                "time": item.time,
                "read": item.read,
                "key": item.key,
                "view": item.target.map(|target| target.view.as_str()),
                "game": item.target.and_then(|target| target.game).map(GameId::as_str),
            })
        });
        Some(Value::Array(kept.collect()))
    }

    // Reads the kept list back, dropping notices older than a week and anything that does not read.
    pub fn restore(&mut self, kept: &Value, now_ms: f64) {
        let Some(kept) = kept.as_array() else {
            return;
        };
        let fresh = |item: &&Value| item["time"].as_f64().is_some_and(|time| now_ms - time < KEEP_FOR_MS);
        for item in kept.iter().filter(fresh).take(MAX_ITEMS) {
            let (Some(kind), Some(title)) = (item["kind"].as_str().and_then(kind_of), item["title"].as_str()) else {
                continue;
            };
            let target = item["view"]
                .as_str()
                .and_then(|view| view.parse::<View>().ok())
                .map(|view| Target { view, game: item["game"].as_str().and_then(|game| game.parse().ok()) });
            let id = self.next_id();
            self.items.push(Notification {
                id,
                kind,
                title: title.to_string(),
                text: item["text"].as_str().unwrap_or_default().to_string(),
                time: item["time"].as_f64().unwrap_or(now_ms),
                read: item["read"].as_bool().unwrap_or(true),
                action: None,
                key: item["key"].as_str().map(str::to_string),
                target,
            });
        }
        self.saved = self.rev;
    }
}

const KEEP_FOR_MS: f64 = 7.0 * 24.0 * 60.0 * 60.0 * 1000.0;
const KIND_NAMES: [(NotifType, &str); 5] = [
    (NotifType::Info, "info"),
    (NotifType::Progress, "progress"),
    (NotifType::Success, "success"),
    (NotifType::Warning, "warning"),
    (NotifType::Error, "error"),
];

// Returns the name a notification type is kept under.
fn kind_name(kind: NotifType) -> &'static str {
    KIND_NAMES.iter().find(|(known, _)| *known == kind).map_or("info", |(_, name)| name)
}

// Reads a notification type from its kept name.
fn kind_of(name: &str) -> Option<NotifType> {
    KIND_NAMES.iter().find(|(_, known)| *known == name).map(|(kind, _)| *kind)
}

const NOTIFICATIONS_KEY: &str = "notifications";

// Reads the notifications the last run kept.
pub fn restore_notifications(stores: &mut Stores) {
    if let Some(kept) = tray::get(NOTIFICATIONS_KEY) {
        stores.notifications.restore(&kept, now_ms());
    }
}

// Keeps the notification list on disk when it changed in this turn.
pub fn keep_notifications(stores: &mut Stores) {
    if let Some(list) = stores.notifications.unsaved() {
        tray::put(NOTIFICATIONS_KEY, list);
    }
}

// ------------ Notification Icons ------------
// Blue for information, violet for work under way, green when done, amber when it needs a look, red when it failed,
// each with its own icon so the color is never the only difference. The icon wears the color on a plain tile.

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NotifColors {
    pub fg: Color,
}

// Builds a type's icon color from a hex value like 0x93c5fd.
const fn colors(value: u32) -> NotifColors {
    NotifColors { fg: Color { r: (value >> 16) as u8, g: (value >> 8) as u8, b: value as u8, a: 1.0 } }
}

// Returns the icon drawn for a notification type.
pub fn notif_icon(kind: NotifType) -> &'static [&'static str] {
    match kind {
        NotifType::Info => assets::INFO,
        NotifType::Progress => assets::ACTIVITY,
        NotifType::Success => assets::CHECK_CIRCLE_2,
        NotifType::Warning => assets::ALERT_TRIANGLE,
        NotifType::Error => assets::X_CIRCLE,
    }
}

// Returns the icon color of a notification type.
pub const fn notif_icon_colors(kind: NotifType) -> NotifColors {
    match kind {
        NotifType::Info => colors(0x93c5fd),
        NotifType::Progress => colors(0xc4b5fd),
        NotifType::Success => colors(0x6ee7b7),
        NotifType::Warning => colors(0xfcd34d),
        NotifType::Error => colors(0xfca5a5),
    }
}

// ------------ Overlay Store ------------
// The overlay's status and config, each game's loader settings, the recording phase and whether the drawer shows.
// It is filled from the overlay events and from reads made when the backend says something changed.

#[derive(Clone, Debug, PartialEq)]
pub enum RecordPhase {
    Idle { reason: Option<String> },
    Starting,
    Recording { audio_warnings: Vec<String> },
    Failed(String),
}

impl Default for RecordPhase {
    // Starts idle with no reason given.
    fn default() -> RecordPhase {
        RecordPhase::Idle { reason: None }
    }
}

// Returns the recording phase a capture event moves to, or nothing for events that are not about recording.
pub fn record_phase(event: &CaptureEvent) -> Option<RecordPhase> {
    Some(match event {
        CaptureEvent::RecordStarting => RecordPhase::Starting,
        CaptureEvent::RecordStarted { warnings } => RecordPhase::Recording { audio_warnings: warnings.clone() },
        CaptureEvent::RecordStopped { reason, .. } => {
            RecordPhase::Idle { reason: reason.clone().filter(|reason| !reason.is_empty()) }
        }
        CaptureEvent::RecordCancelled => RecordPhase::Idle { reason: None },
        CaptureEvent::RecordFailed(error) => RecordPhase::Failed(if error.is_empty() {
            t("overlay.captures.recordingFailed")
        } else {
            error.clone()
        }),
        _ => return None,
    })
}

#[derive(Default)]
pub struct OverlayStore {
    pub status: Option<OverlayStatus>,
    pub config: Option<OverlayConfig>,
    pub loader: HashMap<GameId, Vec<LoaderSetting>>,
    pub record: RecordPhase,
    pub shown: bool,
}

// ------------ Changes ------------
// The events land here: a record event moves the phase, opening and closing the drawer flips `shown`, and the status,
// config and loader settings are read again when the backend says they changed.

// Marks the given change bit only when something actually changed.
fn mark_session(stores: &mut Stores, bit: Changed, changed: bool) {
    if changed {
        stores.changed.insert(bit);
    }
}

// Sets the recording phase, marking the overlay changed only when it differs.
pub fn set_record(stores: &mut Stores, phase: RecordPhase) {
    let changed = stores.overlay.record != phase;
    stores.overlay.record = phase;
    mark_session(stores, Changed::OVERLAY, changed);
}

// Moves the recording phase when the event is a record event and ignores the rest.
pub fn record_event(stores: &mut Stores, event: &CaptureEvent) {
    if let Some(phase) = record_phase(event) {
        set_record(stores, phase);
    }
}

// Records whether the drawer is showing, marking the overlay changed only when it flips.
pub fn set_shown(stores: &mut Stores, shown: bool) {
    let changed = stores.overlay.shown != shown;
    stores.overlay.shown = shown;
    mark_session(stores, Changed::OVERLAY, changed);
}

// Stores the overlay status, marking the overlay changed only when it differs.
pub fn set_status(stores: &mut Stores, status: Option<OverlayStatus>) {
    let changed = stores.overlay.status != status;
    stores.overlay.status = status;
    mark_session(stores, Changed::OVERLAY, changed);
}

// Stores a newly read overlay config, keeping the old one when the read failed.
pub fn set_config(stores: &mut Stores, config: Option<OverlayConfig>) {
    let changed = config.is_some() && stores.overlay.config != config;
    if changed {
        stores.overlay.config = config;
    }
    mark_session(stores, Changed::OVERLAY, changed);
}

// Stores a game's loader settings, marking the loader bit only when they differ.
pub fn set_loader(stores: &mut Stores, id: GameId, rows: Vec<LoaderSetting>) {
    let changed = stores.overlay.loader.get(&id) != Some(&rows);
    stores.overlay.loader.insert(id, rows);
    mark_session(stores, Changed::LOADER, changed);
}

// Reads the overlay status from the backend again.
pub fn reload_status(cx: &mut Cx<'_>) {
    get_overlay_status(cx, |cx, _, status| set_status(cx.stores, status));
}

// Reads the overlay config from the backend again.
pub fn reload_config(cx: &mut Cx<'_>) {
    get_overlay_config(cx, |cx, _, config| set_config(cx.stores, config));
}

// Reads a game's loader settings again, filed under the game the backend answered for.
pub fn reload_loader(cx: &mut Cx<'_>, id: GameId) {
    get_loader_settings(cx, Some(id), move |cx, _, read| {
        let game = read.game_id.as_deref().and_then(|game| game.parse::<GameId>().ok()).unwrap_or(id);
        set_loader(cx.stores, game, read.rows);
    });
}

// ------------ Content Stores ------------
// What the pages list: each game's links and official wallpaper media, the screenshots and clips for the
// gallery, and the installed mods and profiles the Mods page and the drawer share.

// ------------ Remote Content Store ------------
// Things fetched from the network rather than set by the user: each game's links and its official wallpaper media.

#[derive(Default)]
pub struct RemoteContent {
    pub links: HashMap<String, GameLinks>,
    pub media: HashMap<GameId, RemoteMedia>,
    pub media_hydrated: bool,
}

// Reads every game's links from the backend and stores them.
pub fn hydrate_links(cx: &mut Cx<'_>) {
    get_game_links(cx, |cx, _, links| {
        cx.stores.remote.links = links;
        cx.stores.changed.insert(Changed::REMOTE);
    });
}

// Replaces the stored wallpaper media wholesale and marks it as read.
pub fn apply_media(stores: &mut Stores, media: HashMap<GameId, RemoteMedia>) {
    stores.remote.media = media;
    stores.remote.media_hydrated = true;
    stores.changed.insert(Changed::REMOTE);
}

// Reads the official wallpaper media from the backend, then runs the given follow-up.
pub fn hydrate_media(cx: &mut Cx<'_>, then: impl FnOnce(&mut Cx<'_>, &mut Screens) + 'static) {
    get_wallpaper_media(cx, move |cx, screens, media| {
        apply_media(cx.stores, media);
        then(cx, screens);
    });
}

// ------------ Captures Store ------------
// The list of screenshots and clips for the gallery, with its filters, selection, favourites, copying and deleting.

const REFRESH_DELAY: Duration = Duration::from_millis(150);
const DELETE_CONCURRENCY: usize = 4;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum KindFilter {
    #[default]
    All,
    Screenshot,
    Clip,
}

// ------------ The Store ------------
// Only the newest list read lands, keeping just the selections that still exist; a failed read shows its error
// instead of loading forever. Selecting lasts while anything is selected, and a filter change clears the selection.

#[derive(Default)]
pub struct MediaStore {
    pub items: Vec<MediaItem>,
    pub folder: String,
    pub hydrated: bool,
    pub loading: bool,
    pub error: Option<String>,
    pub kind: KindFilter,
    pub game: Option<String>,
    pub favourites: bool,
    pub selected: HashSet<String>,
    pub missed: bool,
    pub truncated: bool,
    list_token: u64,
    refresh_token: u64,
}

impl MediaStore {
    // Starts a list read, clearing any error, and returns its number so only the newest one lands.
    pub fn begin_load(&mut self) -> u64 {
        self.list_token += 1;
        self.loading = true;
        self.error = None;
        self.list_token
    }

    // Takes the newest list read, or its error, keeping only selections that still exist.
    pub fn loaded(&mut self, token: u64, list: Result<CaptureList, String>) -> bool {
        if token != self.list_token {
            return false;
        }
        self.loading = false;
        self.hydrated = true;
        let list = match list {
            Ok(list) => list,
            Err(error) => {
                let error = Some(error).filter(|error| !error.is_empty());
                self.error = Some(error.unwrap_or_else(|| t("ipc.captures.readFailed")));
                return true;
            }
        };
        let known: HashSet<&str> = list.items.iter().map(|item| item.path.as_str()).collect();
        self.selected.retain(|path| known.contains(path.as_str()));
        self.items = list.items;
        self.folder = list.folder;
        self.truncated = list.truncated;
        true
    }

    // Adds a capture saved just now in its place by date, replacing the entry with the same path.
    pub fn insert(&mut self, item: MediaItem) {
        self.items.retain(|kept| kept.path != item.path);
        let at = self.items.iter().position(|kept| kept.taken_at < item.taken_at).unwrap_or(self.items.len());
        self.items.insert(at, item);
    }

    // Drops a deleted capture from the list and the selection.
    pub fn remove(&mut self, path: &str) {
        self.items.retain(|kept| kept.path != path);
        self.selected.remove(path);
    }

    // Sets the screenshot or clip filter and clears the selection.
    pub fn set_kind(&mut self, kind: KindFilter) {
        self.kind = kind;
        self.selected.clear();
    }

    // Sets the game filter and clears the selection.
    pub fn set_game(&mut self, game: Option<String>) {
        self.game = game;
        self.selected.clear();
    }

    // Turns the favourites filter on or off and clears the selection.
    pub fn set_favourites(&mut self, on: bool) {
        self.favourites = on;
        self.selected.clear();
    }

    // Selects a capture, or unselects it when it was already selected.
    pub fn toggle_selected(&mut self, path: &str) {
        if !self.selected.remove(path) {
            self.selected.insert(path.to_string());
        }
    }

    // Adds several captures to the selection.
    pub fn select_many(&mut self, paths: &[String]) {
        self.selected.extend(paths.iter().cloned());
    }

    // Marks the listed captures as favourites or not in the list.
    pub fn mark(&mut self, paths: &[String], on: bool) {
        for item in self.items.iter_mut().filter(|item| paths.contains(&item.path)) {
            item.favourite = on;
        }
    }
}

// ------------ Favourites And Copying ------------
// A favourite shows at once and the backend keeps it; if it could not, the list is read again. A copy tells how many
// went to the clipboard; a failure tells itself through the action's notice.

// Shows a favourite change at once and saves it, reading the list again if the save failed.
pub fn favour(cx: &mut Cx<'_>, paths: Vec<String>, on: bool) {
    if paths.is_empty() {
        return;
    }
    edit_media(cx, |media| media.mark(&paths, on));
    set_favourite(cx, &paths, on, |cx, _, saved| {
        if !saved {
            load(cx);
        }
    });
}

// Copies captures to the clipboard and toasts how many went.
pub fn copy(cx: &mut Cx<'_>, paths: Vec<String>) {
    if paths.is_empty() {
        return;
    }
    let count = Arg::Number(paths.len() as f64);
    copy_captures(cx, &paths, move |cx, _, copied| {
        if copied {
            let text = tv("gallery.copied.text", &[("count", count)]);
            cx.stores.notifications.toast(Notice::new(NotifType::Success, t("gallery.copied.title"), text), now_ms());
            cx.stores.changed.insert(Changed::NOTIFICATIONS);
        }
    });
}

// ------------ Deleting ------------
// A few at a time, counting every result; one notification tells what failed, then the list reloads.

pub struct Removal {
    paths: Vec<String>,
    next: usize,
    running: usize,
    deleted: usize,
    error: Option<String>,
}

impl Removal {
    // Starts a removal of the given captures with nothing deleted yet.
    pub fn new(paths: Vec<String>) -> Removal {
        Removal { paths, next: 0, running: 0, deleted: 0, error: None }
    }

    // Hands out the next capture to delete, or none when every one was handed out.
    pub fn take(&mut self) -> Option<String> {
        let path = self.paths.get(self.next)?.clone();
        self.next += 1;
        self.running += 1;
        Some(path)
    }

    // Counts one delete's result, keeping the first error, and tells whether the removal is done.
    pub fn done(&mut self, ok: bool, error: Option<String>) -> bool {
        self.running = self.running.saturating_sub(1);
        if ok {
            self.deleted += 1;
        } else if self.error.is_none() {
            self.error = error;
        }
        self.running == 0 && self.next >= self.paths.len()
    }

    // Returns the notice telling what failed to delete, or none when all were deleted.
    pub fn notice(&self) -> Option<Notice> {
        let failed = self.paths.len() - self.deleted;
        if failed == 0 {
            return None;
        }
        if self.deleted == 0 {
            let text = self.error.clone().unwrap_or_else(|| t("stores.media.noneDeleted"));
            return Some(Notice::new(NotifType::Error, t("stores.media.failedTitle"), text));
        }
        let error = self.error.clone().unwrap_or_else(|| t("stores.media.checkLogs"));
        let vars = [
            ("deleted", Arg::Number(self.deleted as f64)),
            ("failed", Arg::Number(failed as f64)),
            ("error", Arg::Text(error)),
        ];
        Some(Notice::new(NotifType::Warning, t("stores.media.partialTitle"), tv("stores.media.partialText", &vars)))
    }
}

type Removing = Rc<RefCell<(Removal, Option<Box<dyn FnOnce(&mut Cx<'_>, &mut Screens, usize)>>)>>;

// Deletes the next capture, and after the last one posts the notice and reloads the list.
fn delete_next(cx: &mut Cx<'_>, removing: Removing) {
    let Some(path) = removing.borrow_mut().0.take() else {
        return;
    };
    delete_capture(cx, &path, move |cx, _screens, done| {
        let finished = removing.borrow_mut().0.done(done.ok, done.error);
        if !finished {
            return delete_next(cx, removing);
        }
        let (removal, then) = {
            let mut shared = removing.borrow_mut();
            (std::mem::replace(&mut shared.0, Removal::new(Vec::new())), shared.1.take())
        };
        if let Some(notice) = removal.notice() {
            cx.stores.notifications.push(notice, now_ms());
            cx.stores.changed.insert(Changed::NOTIFICATIONS);
        }
        for path in &removal.paths {
            cx.stores.media.selected.remove(path);
        }
        cx.stores.changed.insert(Changed::MEDIA);
        let deleted = removal.deleted;
        load_then(cx, move |cx, screens| {
            if let Some(then) = then {
                then(cx, screens, deleted);
            }
        });
    });
}

// Deletes captures a few at a time, then reloads the list and tells how many were deleted.
pub fn remove(cx: &mut Cx<'_>, paths: Vec<String>, then: impl FnOnce(&mut Cx<'_>, &mut Screens, usize) + 'static) {
    if paths.is_empty() {
        load_then(cx, move |cx, screens| then(cx, screens, 0));
        return;
    }
    let workers = paths.len().min(DELETE_CONCURRENCY);
    let removing: Removing = Rc::new(RefCell::new((Removal::new(paths), Some(Box::new(then)))));
    for _ in 0..workers {
        delete_next(cx, removing.clone());
    }
}

// ------------ Loading ------------
// A delete waits for its reload's answer before it reports back.

// Reads the capture list from the backend.
pub fn load(cx: &mut Cx<'_>) {
    load_then(cx, |_, _| {});
}

// Reads the capture list, then runs the follow-up once the answer is in.
fn load_then(cx: &mut Cx<'_>, then: impl FnOnce(&mut Cx<'_>, &mut Screens) + 'static) {
    let token = cx.stores.media.begin_load();
    cx.stores.changed.insert(Changed::MEDIA);
    list_captures(cx, move |cx, screens, list| {
        if cx.stores.media.loaded(token, list) {
            cx.stores.changed.insert(Changed::MEDIA);
        }
        then(cx, screens);
    });
}

// Reads the capture list again after a short pause, folding quick repeat calls into one.
pub fn refresh_media(cx: &mut Cx<'_>) {
    cx.stores.media.refresh_token += 1;
    let token = cx.stores.media.refresh_token;
    cx.after(REFRESH_DELAY, move |cx, _| {
        if cx.stores.media.refresh_token == token {
            load(cx);
        }
    });
}

// Changes the captures store and marks the gallery as changed.
pub fn edit_media(cx: &mut Cx<'_>, change: impl FnOnce(&mut MediaStore)) {
    change(&mut cx.stores.media);
    cx.stores.changed.insert(Changed::MEDIA);
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::rc::Rc;

    use serde_json::json;

    use crate::views::ipc::{FpsUnlockState, MediaType};

    use super::*;

    // ------------ Stores Tests ------------
    // The bits are distinct, and `Seq` keeps the newest write: an older reply is dropped, an older confirm refused.

    const ALL: &[Changed] = &[
        Changed::UI,
        Changed::SETTINGS,
        Changed::CUSTOMIZATION,
        Changed::LIBRARY,
        Changed::GAMES,
        Changed::QUEUE,
        Changed::DOWNLOADS,
        Changed::MODS,
        Changed::PROFILES,
        Changed::STAMINA,
        Changed::GAME_WINDOW,
        Changed::LAUNCHER_UPDATE,
        Changed::MODAL,
        Changed::NOTIFICATIONS,
        Changed::PLAYTIME,
        Changed::REMOTE,
        Changed::MEDIA,
        Changed::SESSION,
        Changed::SHADERS,
        Changed::OVERLAY,
        Changed::LOADER,
        Changed::FPS,
        Changed::LANGUAGE,
        Changed::NOW,
    ];

    #[test]
    fn every_bit_is_one_distinct_bit() {
        let mut seen = Changed::NONE;
        for &bit in ALL {
            assert_eq!(bit.0.count_ones(), 1, "{bit:?}");
            assert!(!seen.meets(bit), "{bit:?} is used twice");
            seen.insert(bit);
        }
        assert_eq!(seen.0.count_ones() as usize, ALL.len());
    }

    #[test]
    fn bits_meet_only_when_they_share_one() {
        let read = Changed::SETTINGS | Changed::LANGUAGE;
        assert!(read.meets(Changed::LANGUAGE));
        assert!(!read.meets(Changed::QUEUE | Changed::NOW));
        assert!(!Changed::NONE.meets(read));
        let mut changed = Changed::QUEUE;
        changed.insert(Changed::SETTINGS);
        assert!(read.meets(changed));
        changed.clear();
        assert_eq!(changed, Changed::NONE);
    }

    #[test]
    fn the_newest_write_settles_and_clears_its_key() {
        let mut seq = Seq::default();
        let n = seq.begin("language");
        assert!(seq.pending(&"language"));
        assert!(!seq.pending(&"timeFormat"));
        assert!(seq.settle(&"language", n));
        assert!(!seq.pending(&"language"));
    }

    #[test]
    fn an_older_reply_is_dropped_while_a_newer_write_waits() {
        let mut seq = Seq::default();
        let first = seq.begin("uiScale");
        let second = seq.begin("uiScale");
        let other = seq.begin("timeFormat");
        assert!(!seq.settle(&"uiScale", first));
        assert!(seq.pending(&"uiScale"));
        assert!(seq.settle(&"uiScale", second));
        assert!(!seq.settle(&"uiScale", first));
        assert!(seq.settle(&"timeFormat", other));
    }

    #[test]
    fn an_older_confirm_is_refused() {
        let mut seq = Seq::default();
        let first = seq.begin("uiScale");
        let second = seq.begin("uiScale");
        assert!(seq.confirm("uiScale", second));
        assert!(!seq.confirm("uiScale", first));
        assert!(!seq.confirm("uiScale", second));
        assert!(seq.confirm("timeFormat", first));
    }

    // ------------ Games Store Tests ------------
    // Installed games keep only their own update state, launching ends when running starts, and a slow read of the
    // running games loses to a newer start or stop.

    fn versions() -> GameUpdateVersions {
        GameUpdateVersions::default()
    }

    #[test]
    fn drops_the_update_state_of_a_game_that_is_no_longer_installed() {
        let mut store = GamesStore::default();
        store.set_installed(vec![GameId::Genshin, GameId::Hsr]);
        store.set_update(GameId::Genshin, true, Some(versions()));
        store.set_update(GameId::Hsr, true, Some(versions()));
        assert!(store.set_installed(vec![GameId::Hsr]));
        assert_eq!(store.updates, [GameId::Hsr]);
        assert_eq!(store.update_versions.keys().copied().collect::<Vec<_>>(), [GameId::Hsr]);
    }

    #[test]
    fn keeps_the_same_update_state_when_nothing_was_uninstalled() {
        let mut store = GamesStore::default();
        store.set_installed(vec![GameId::Hsr]);
        store.set_update(GameId::Hsr, true, Some(versions()));
        let before = (store.updates.clone(), store.update_versions.clone());
        assert!(store.set_installed(vec![GameId::Hsr, GameId::Genshin]));
        assert_eq!((store.updates.clone(), store.update_versions.clone()), before);
        assert!(!store.set_installed(vec![GameId::Hsr, GameId::Genshin]));
    }

    #[test]
    fn launching_ends_when_the_game_starts_running() {
        let mut store = GamesStore::default();
        assert!(store.set_launching(GameId::Zzz, true, true));
        assert_eq!((store.launching.len(), store.launching_via_steam.len()), (1, 1));
        assert!(!store.set_launching(GameId::Zzz, true, true));
        assert!(store.started(GameId::Zzz));
        assert!(store.launching.is_empty() && store.launching_via_steam.is_empty());
        assert!(store.stopped(None));
        assert!(store.running.is_empty());
    }

    #[test]
    fn a_running_read_from_before_a_start_or_stop_is_dropped() {
        let mut store = GamesStore::default();
        let epoch = store.seed_epoch();
        store.started(GameId::Wuwa);
        assert!(!store.seeded(epoch, Vec::new()));
        assert_eq!(store.running, [GameId::Wuwa]);
        let fresh = store.seed_epoch();
        assert!(store.seeded(fresh, vec![GameId::Wuwa, GameId::Hsr]));
    }

    #[test]
    fn an_update_without_versions_keeps_the_known_ones_until_it_goes_away() {
        let mut store = GamesStore::default();
        let known = GameUpdateVersions { latest_version: Some("2.0".to_string()), ..versions() };
        store.set_update(GameId::Wuwa, true, Some(known.clone()));
        assert!(!store.set_update(GameId::Wuwa, true, None));
        assert_eq!(store.update_versions.get(&GameId::Wuwa), Some(&known));
        assert!(store.set_update(GameId::Wuwa, false, None));
        assert!(store.updates.is_empty() && store.update_versions.is_empty());
    }

    #[test]
    fn the_fps_unlock_state_is_kept_per_game_and_cleared_when_the_game_stops() {
        let mut stores = Stores::default();
        let status = |id: &str| FpsUnlockStatus { game_id: id.to_string(), state: FpsUnlockState::Ready, error: None };
        fps_unlock_status(&mut stores, status("wuwa"));
        fps_unlock_status(&mut stores, status("nope"));
        assert!(stores.changed.meets(Changed::FPS));
        assert_eq!(stores.games.fps_unlock.len(), 1);
        stores.changed.clear();
        game_stopped(&mut stores, Some(GameId::Wuwa));
        assert!(stores.games.fps_unlock.is_empty() && stores.changed.meets(Changed::FPS));
    }

    #[test]
    fn a_listed_game_carries_its_pending_install_and_its_quality_switch_only_when_installed() {
        let info = |id, installed, switch| GameInfo {
            id,
            installed,
            pending_install: None,
            unfinished: false,
            quality_switch: switch,
        };
        let pending = PendingInstall { path: "D:/Games".to_string(), version_type: "default".to_string() };
        let games = [
            info(GameId::Wuwa, true, Some(ResourceQuality::Uhd)),
            GameInfo { pending_install: Some(pending.clone()), ..info(GameId::Zzz, false, Some(ResourceQuality::Sd)) },
        ];
        let mut store = GamesStore::default();
        assert!(store.apply_listed(&games));
        assert_eq!(store.installed, [GameId::Wuwa]);
        assert_eq!(store.pending_installs.get(&GameId::Zzz), Some(&pending));
        assert_eq!(store.quality_switches.len(), 1);
        assert!(!store.apply_listed(&games));
    }

    #[test]
    fn a_half_written_game_is_listed_until_it_is_finished_or_gone() {
        let info = |installed, unfinished| {
            [GameInfo { id: GameId::Wuwa, installed, pending_install: None, unfinished, quality_switch: None }]
        };
        let mut store = GamesStore::default();
        store.apply_listed(&info(true, false));
        assert!(store.apply_listed(&info(true, true)), "a mark alone is a change");
        assert_eq!(store.unfinished, [GameId::Wuwa]);
        assert!(!store.apply_listed(&info(true, true)));
        store.apply_listed(&info(false, true));
        assert!(store.unfinished.is_empty());
    }

    // ------------ Queue Store Tests ------------
    // Equal job lists change nothing once hydrated, any listed field counts as a change, and a watch takes only a job
    // that appears after it began.

    fn job(game_id: &str, kind: &str, phase: &str) -> QueueJob {
        QueueJob {
            id: game_id.to_string(),
            game_id: game_id.to_string(),
            kind: kind.to_string(),
            base_kind: Some(kind.to_string()),
            phase: phase.to_string(),
            ..QueueJob::default()
        }
    }

    #[test]
    fn the_first_list_always_lands_and_an_equal_one_changes_nothing() {
        let mut store = QueueStore::default();
        assert!(store.set_jobs(&[]).changed);
        assert!(store.hydrated);
        assert!(!store.set_jobs(&[]).changed);
        assert!(store.set_jobs(&[job("wuwa", "update", "queued")]).changed);
        assert!(!store.set_jobs(&[job("wuwa", "update", "queued")]).changed);
    }

    #[test]
    fn every_listed_field_counts_as_a_change() {
        let base = job("wuwa", "update", "downloading");
        let changes: Vec<fn(&mut QueueJob)> = vec![
            |j| j.percent = 5.0,
            |j| j.speed = 1.0,
            |j| j.network_speed = 1.0,
            |j| j.disk_speed = 1.0,
            |j| j.eta_secs = 9.0,
            |j| j.paused = true,
            |j| j.parked = true,
            |j| j.waiting_network = true,
            |j| j.network_parked = true,
            |j| j.held_for_game = true,
            |j| j.checking = true,
            |j| j.warning = true,
            |j| j.message = Some("Checking".to_string()),
            |j| j.error = Some("Disk full.".to_string()),
            |j| j.error_code = Some("disk".to_string()),
            |j| j.base_kind = None,
            |j| j.total = 10.0,
            |j| j.downloaded = 2.0,
            |j| j.freed_bytes = 4096.0,
            |j| j.freed_files = 3.0,
        ];
        for change in changes {
            let mut other = base.clone();
            change(&mut other);
            assert!(!job_equals(&base, &other), "{other:?}");
        }
        assert!(job_equals(&base, &base.clone()));
    }

    #[test]
    fn a_watch_is_taken_once_when_its_job_shows_up_unfinished() {
        let mut store = QueueStore::default();
        let watch = store.watch("genshin", &["install", "update"], Some(Box::new(|_, _| {})));
        assert!(!store.taken(watch));
        assert!(store.set_jobs(&[job("genshin", "cleanup", "queued")]).queued.is_empty());
        assert_eq!(store.set_jobs(&[job("genshin", "update", "queued")]).queued.len(), 1);
        assert!(store.taken(watch));
        assert!(store.set_jobs(&[job("genshin", "update", "downloading")]).queued.is_empty());
        assert!(store.stop(watch));
        assert!(!store.taken(watch));
    }

    #[test]
    fn an_ended_job_or_another_game_does_not_take_a_watch() {
        let mut store = QueueStore::default();
        let watch = store.watch("genshin", &["move"], None);
        store.set_jobs(&[job("genshin", "move", "done"), job("hsr", "move", "moving")]);
        assert!(!store.stop(watch));
    }

    // ------------ Library Store Tests ------------
    // Reads that fail or come back empty, saves that fail, and one sidebar entry per game when switching region.

    fn saved(visible: &[GameId], setup_complete: bool) -> LibraryRead {
        LibraryRead::Saved(LibraryConfig { visible: visible.to_vec(), setup_complete })
    }

    fn setup_open(store: &LibraryStore) -> bool {
        store.hydrated && !store.setup_complete
    }

    fn hydrated_wuwa() -> LibraryStore {
        let mut store = LibraryStore::default();
        assert!(!store.take_read(saved(&[GameId::Wuwa], true), false));
        store
    }

    fn settle(store: &mut LibraryStore, edit: Edit, ok: bool) {
        let Edit::Save(n, sent) = edit else {
            panic!("the change did not save: {edit:?}");
        };
        store.settle(n, &sent, ok);
    }

    #[test]
    fn keeps_waiting_after_a_failed_read_trying_once_more_and_never_opens_setup() {
        let mut store = LibraryStore::default();
        assert!(store.take_read(LibraryRead::Failed, false));
        assert!(!store.take_read(LibraryRead::Failed, true));
        assert!(!store.hydrated);
        assert!(!setup_open(&store));
    }

    #[test]
    fn keeps_a_finished_setup_when_a_later_read_fails() {
        let mut store = hydrated_wuwa();
        assert!(store.take_read(LibraryRead::Failed, false));
        assert!(!store.take_read(LibraryRead::Failed, true));
        assert_eq!((store.visible.as_slice(), store.setup_complete, store.hydrated), (&[GameId::Wuwa][..], true, true));
        assert!(!setup_open(&store));
    }

    #[test]
    fn saves_nothing_when_the_library_is_changed_after_a_failed_read() {
        let mut store = LibraryStore::default();
        store.take_read(LibraryRead::Failed, false);
        store.take_read(LibraryRead::Failed, true);
        assert_eq!(store.show(GameId::Wuwa), Edit::NotReady);
        assert_eq!(store.hide(GameId::Wuwa), Edit::NotReady);
        assert_eq!(store.move_to(GameId::Wuwa, 1), Edit::NotReady);
        assert!(store.visible.is_empty() && !store.setup_complete && !store.hydrated);
    }

    #[test]
    fn uses_the_second_try_when_the_first_read_fails() {
        let mut store = LibraryStore::default();
        assert!(store.take_read(LibraryRead::Failed, false));
        assert!(!store.take_read(saved(&[GameId::Wuwa], true), true));
        assert_eq!((store.visible.as_slice(), store.setup_complete, store.hydrated), (&[GameId::Wuwa][..], true, true));
    }

    #[test]
    fn opens_setup_on_a_first_run_with_nothing_saved() {
        let mut store = LibraryStore::default();
        store.take_read(LibraryRead::Empty, false);
        assert!(setup_open(&store));
    }

    #[test]
    fn put_the_library_back_to_the_last_order_the_backend_took() {
        let mut store = hydrated_wuwa();
        let first = store.show(GameId::Zzz);
        let second = store.show(GameId::Hsr);
        settle(&mut store, first, true);
        settle(&mut store, second, false);
        assert_eq!(store.visible, [GameId::Wuwa, GameId::Zzz]);
    }

    #[test]
    fn put_the_library_back() {
        let mut store = hydrated_wuwa();
        let edit = store.show(GameId::Zzz);
        assert_eq!(store.visible, [GameId::Wuwa, GameId::Zzz]);
        settle(&mut store, edit, false);
        assert_eq!((store.visible.as_slice(), store.setup_complete), (&[GameId::Wuwa][..], true));
    }

    #[test]
    fn leave_a_newer_library_alone() {
        let mut store = hydrated_wuwa();
        let first = store.show(GameId::Zzz);
        let second = store.hide(GameId::Zzz);
        let third = store.show(GameId::Zzz);
        settle(&mut store, third, true);
        settle(&mut store, second, false);
        settle(&mut store, first, false);
        assert_eq!(store.visible, [GameId::Wuwa, GameId::Zzz]);
    }

    #[test]
    fn hiding_keeps_one_game_and_moves_are_clamped() {
        let mut store = hydrated_wuwa();
        assert_eq!(store.hide(GameId::Wuwa), Edit::Nothing);
        store.show(GameId::Zzz);
        store.show(GameId::Hsr);
        assert!(matches!(store.move_to(GameId::Wuwa, 9), Edit::Save(..)));
        assert_eq!(store.visible, [GameId::Zzz, GameId::Hsr, GameId::Wuwa]);
        assert_eq!(store.move_to(GameId::Wuwa, 2), Edit::Nothing);
        assert_eq!(store.move_to(GameId::Gf1, 0), Edit::Nothing);
    }

    #[test]
    fn finishing_setup_keeps_the_game_order_and_shows_every_game_when_none_were_picked() {
        let mut store = LibraryStore::default();
        store.finish_setup(&[GameId::Hsr, GameId::Wuwa]);
        assert_eq!((store.visible.as_slice(), store.setup_complete), (&[GameId::Wuwa, GameId::Hsr][..], true));
        store.finish_setup(&[]);
        assert_eq!(store.visible, GameId::BASE.to_vec());
    }

    #[test]
    fn switching_region_takes_the_games_place_in_the_sidebar() {
        let mut store = LibraryStore::default();
        store.take_read(saved(&[GameId::Wuwa, GameId::Genshin, GameId::Hsr], true), false);
        assert!(matches!(store.switch_region(GameId::GenshinCn), Edit::Save(..)));
        assert_eq!(store.visible, [GameId::Wuwa, GameId::GenshinCn, GameId::Hsr]);
        assert_eq!(store.switch_region(GameId::GenshinCn), Edit::Nothing);
        store.switch_region(GameId::Genshin);
        assert_eq!(store.visible, [GameId::Wuwa, GameId::Genshin, GameId::Hsr]);
        store.switch_region(GameId::Hi3Jp);
        assert_eq!(store.visible, [GameId::Wuwa, GameId::Genshin, GameId::Hsr, GameId::Hi3Jp]);
        assert_eq!(store.shown_of(GameId::Hi3), Some(GameId::Hi3Jp));
        assert_eq!(LibraryStore::default().switch_region(GameId::GenshinCn), Edit::NotReady);
    }

    #[test]
    fn a_game_shows_once_whether_shown_found_on_disk_or_read_back() {
        let mut store = hydrated_wuwa();
        store.switch_region(GameId::WuwaCn);
        assert_eq!(store.show(GameId::Wuwa), Edit::Nothing);
        let found = [GameId::HsrCn, GameId::Hsr, GameId::WuwaCn];
        for id in GameId::ALL.into_iter().filter(|id| found.contains(id)) {
            store.show(id);
        }
        assert_eq!(store.visible, [GameId::WuwaCn, GameId::Hsr]);
        let mut read = LibraryStore::default();
        read.take_read(saved(&[GameId::Hi3Jp, GameId::Zzz, GameId::Hi3, GameId::Hi3Kr, GameId::ZzzCn], true), false);
        assert_eq!(read.visible, [GameId::Hi3Jp, GameId::Zzz]);
        read.finish_setup(&[GameId::Hsr, GameId::HsrCn]);
        assert_eq!(read.visible, [GameId::Hsr]);
    }

    #[test]
    fn a_preview_clears_only_for_its_own_source_and_a_save_drops_it() {
        let mut store = hydrated_wuwa();
        assert!(store.set_preview("rail", Some(vec![GameId::Wuwa])));
        assert!(!store.set_preview("settings", None));
        assert!(store.preview.is_some());
        store.show(GameId::Zzz);
        assert_eq!(store.preview, None);
    }

    // ------------ Customization Store Tests ------------
    // A failed read keeps what the store had, and saves that fail put back the last value the backend took, leaving a
    // newer one alone.

    fn wuwa_dx11() -> CustomizationStore {
        let mut store = CustomizationStore::default();
        store.graphics_api.insert(GameId::Wuwa, GraphicsApi::Dx11);
        store
    }

    #[test]
    fn keeps_the_customization_in_the_store_when_its_read_fails() {
        let mut store = wuwa_dx11();
        store.voice_pack.insert(GameId::Wuwa, VoicePackLanguage::JaJp);
        store.apply(None);
        assert_eq!(store.graphics_api.get(&GameId::Wuwa), Some(&GraphicsApi::Dx11));
        assert_eq!(store.voice_pack.get(&GameId::Wuwa), Some(&VoicePackLanguage::JaJp));
        assert!(store.hydrated);
    }

    #[test]
    fn put_the_graphics_api_and_voice_pack_back() {
        let mut store = wuwa_dx11();
        let api = store.begin_config(ConfigSection::GraphicsApi, GameId::Wuwa, "dx12");
        assert_eq!(store.graphics_api.get(&GameId::Wuwa), Some(&GraphicsApi::Dx12));
        let voice = store.begin_config(ConfigSection::VoicePack, GameId::Wuwa, "ja-jp");
        assert!(store.settle_config(ConfigSection::GraphicsApi, GameId::Wuwa, "dx12", api, false));
        assert!(store.settle_config(ConfigSection::VoicePack, GameId::Wuwa, "ja-jp", voice, false));
        assert_eq!(store.graphics_api.get(&GameId::Wuwa), Some(&GraphicsApi::Dx11));
        assert_eq!(store.voice_pack.get(&GameId::Wuwa), None);
    }

    #[test]
    fn leave_a_newer_graphics_api_alone() {
        let mut store = wuwa_dx11();
        let section = ConfigSection::GraphicsApi;
        let writes: Vec<(u64, &str)> = ["dx12", "dx11", "dx12"]
            .into_iter()
            .map(|api| (store.begin_config(section, GameId::Wuwa, api), api))
            .collect();
        store.settle_config(section, GameId::Wuwa, writes[2].1, writes[2].0, true);
        store.settle_config(section, GameId::Wuwa, writes[1].1, writes[1].0, false);
        store.settle_config(section, GameId::Wuwa, writes[0].1, writes[0].0, false);
        assert_eq!(store.graphics_api.get(&GameId::Wuwa), Some(&GraphicsApi::Dx12));
    }

    #[test]
    fn put_the_setting_back_to_the_last_value_the_backend_took() {
        let mut store = CustomizationStore::default();
        store.resource_quality.insert(GameId::Wuwa, ResourceQuality::Sd);
        let section = ConfigSection::ResourceQuality;
        let hd = store.begin_config(section, GameId::Wuwa, "hd");
        let uhd = store.begin_config(section, GameId::Wuwa, "uhd");
        store.settle_config(section, GameId::Wuwa, "hd", hd, true);
        assert!(store.settle_config(section, GameId::Wuwa, "uhd", uhd, false));
        assert_eq!(store.resource_quality.get(&GameId::Wuwa), Some(&ResourceQuality::Hd));
    }

    #[test]
    fn a_failed_media_save_puts_the_previous_slice_back_unless_a_newer_one_was_set() {
        let mut store = CustomizationStore::default();
        let custom = |path: &str| MediaSlice { kind: MediaType::Custom, path: Some(path.to_string()) };
        let first = store.begin_media(MediaSection::Wallpaper, GameId::Zzz, custom("a.png"));
        assert!(store.settle_media(MediaSection::Wallpaper, GameId::Zzz, &custom("a.png"), first, false));
        assert!(!store.wallpaper.contains_key(&GameId::Zzz));
        let older = store.begin_media(MediaSection::Wallpaper, GameId::Zzz, custom("b.png"));
        let newer = store.begin_media(MediaSection::Wallpaper, GameId::Zzz, custom("c.png"));
        assert!(!store.settle_media(MediaSection::Wallpaper, GameId::Zzz, &custom("b.png"), older, false));
        assert!(!store.settle_media(MediaSection::Wallpaper, GameId::Zzz, &custom("c.png"), newer, true));
        assert_eq!(store.wallpaper.get(&GameId::Zzz), Some(&custom("c.png")));
    }

    #[test]
    fn only_the_last_color_change_is_saved_and_a_custom_color_paints_the_game() {
        let mut store = CustomizationStore::default();
        let first = store.begin_color(GameId::Hsr, Some("#ff0000"));
        let second = store.begin_color(GameId::Hsr, Some("#00ff00"));
        assert!(!store.color_due(GameId::Hsr, first));
        assert!(store.color_due(GameId::Hsr, second));
        assert_eq!(store.game_color("hsr"), Color { r: 0, g: 255, b: 0, a: 1.0 });
        store.begin_color(GameId::Hsr, None);
        assert_eq!(store.game_color("hsr"), game_color("hsr", None));
    }

    // ------------ Settings Store Tests ------------
    // Writes and reads that overlap: a stale read or an older failed save never undoes a newer value.

    const KEY: &str = "timeFormat";

    fn remote(value: &str) -> HashMap<String, String> {
        HashMap::from([(KEY.to_string(), value.to_string())])
    }

    fn shown(store: &SettingsStore) -> &str {
        store.value(KEY)
    }

    #[test]
    fn keeps_a_written_value_when_a_stale_read_lands_during_the_write() {
        let mut store = SettingsStore::default();
        assert!(store.begin_pull());
        let n = store.begin_write(KEY, "12");
        store.pulled(remote("24"));
        assert_eq!(shown(&store), "12");
        store.settle_write(KEY, "12", n, true);
        assert_eq!(shown(&store), "12");
    }

    #[test]
    fn keeps_a_written_value_when_a_read_from_before_the_write_lands_after_it() {
        let mut store = SettingsStore::default();
        store.begin_pull();
        let n = store.begin_write(KEY, "12");
        store.settle_write(KEY, "12", n, true);
        store.pulled(remote("24"));
        assert_eq!(shown(&store), "12");
    }

    #[test]
    fn shows_the_backends_value_when_a_write_fails_before_a_running_read_returns() {
        let mut store = SettingsStore::default();
        store.begin_pull();
        let n = store.begin_write(KEY, "12");
        assert!(store.settle_write(KEY, "12", n, false));
        store.pulled(remote("24"));
        assert_eq!(shown(&store), "24");
    }

    #[test]
    fn rolls_back_to_what_a_read_reported_during_the_write_when_the_write_then_fails() {
        let mut store = SettingsStore::default();
        store.begin_pull();
        let n = store.begin_write(KEY, "12");
        store.pulled(remote("24"));
        assert_eq!(shown(&store), "12");
        store.settle_write(KEY, "12", n, false);
        assert_eq!(shown(&store), "24");
    }

    #[test]
    fn confirms_the_newest_write_when_two_successes_arrive_out_of_order() {
        let mut store = SettingsStore::default();
        let first = store.begin_write(KEY, "12");
        let second = store.begin_write(KEY, "24");
        store.settle_write(KEY, "24", second, true);
        store.settle_write(KEY, "12", first, true);
        assert_eq!(shown(&store), "24");
        let third = store.begin_write(KEY, "system");
        store.settle_write(KEY, "system", third, false);
        assert_eq!(shown(&store), "24");
    }

    #[test]
    fn keeps_write_twos_value_when_write_one_fails_after_write_two_succeeded() {
        let mut store = SettingsStore::default();
        let first = store.begin_write(KEY, "12");
        let second = store.begin_write(KEY, "24");
        store.settle_write(KEY, "24", second, true);
        assert!(!store.settle_write(KEY, "12", first, false));
        assert_eq!(shown(&store), "24");
    }

    #[test]
    fn rolls_a_failed_write_back_to_the_value_the_backend_last_confirmed() {
        let mut store = SettingsStore::default();
        store.begin_pull();
        store.pulled(remote("24"));
        let n = store.begin_write(KEY, "12");
        store.settle_write(KEY, "12", n, false);
        assert_eq!(shown(&store), "24");
    }

    #[test]
    fn keeps_its_values_and_the_confirmed_value_when_a_read_fails() {
        let mut store = SettingsStore::default();
        store.begin_pull();
        store.pulled(remote("24"));
        let before = store.values.clone();
        store.begin_pull();
        assert_eq!(store.pulled(HashMap::new()), Pulled::Done { changed: false });
        assert_eq!(store.values, before);
        let n = store.begin_write(KEY, "12");
        store.settle_write(KEY, "12", n, false);
        assert_eq!(shown(&store), "24");
    }

    #[test]
    fn changes_nothing_when_a_read_brings_nothing_new() {
        let mut store = SettingsStore::default();
        store.begin_pull();
        assert_eq!(store.pulled(remote("24")), Pulled::Done { changed: true });
        store.begin_pull();
        assert_eq!(store.pulled(remote("24")), Pulled::Done { changed: false });
    }

    #[test]
    fn runs_once_more_after_a_running_read_when_asked_twice_during_it_never_overlapping() {
        let mut store = SettingsStore::default();
        assert!(store.begin_pull());
        assert!(!store.begin_pull());
        assert!(!store.begin_pull());
        assert_eq!(store.pulled(remote("24")), Pulled::Again { changed: true });
        assert!(!store.hydrated);
        assert_eq!(store.pulled(remote("12")), Pulled::Done { changed: true });
        assert!(store.hydrated && !store.hydrating);
        assert_eq!(shown(&store), "12");
    }

    #[test]
    fn a_failed_write_of_a_setting_with_no_default_and_no_read_takes_it_away() {
        let mut store = SettingsStore::default();
        let n = store.begin_write("someNewSetting", "on");
        store.settle_write("someNewSetting", "on", n, false);
        assert!(!store.values.contains_key("someNewSetting"));
        assert_eq!(store.value("timeFormat"), default_value("timeFormat").unwrap_or_default());
    }

    fn change(key: Option<&str>, value: Option<SettingValue>) -> SettingChange {
        SettingChange { key: key.map(str::to_string), value }
    }

    fn text(word: &str) -> Option<SettingValue> {
        Some(SettingValue::Text(word.to_string()))
    }

    #[test]
    fn a_change_touches_the_settings_for_plain_and_behavior_keys_and_an_empty_payload() {
        assert!(change_touches_settings(&change(None, None)));
        assert!(change_touches_settings(&change(Some(""), None)));
        assert!(change_touches_settings(&change(Some("language"), None)));
        assert!(change_touches_settings(&change(Some("behavior.modsEnabled"), None)));
        assert!(!change_touches_settings(&change(Some("games.wuwa.launchArgs"), None)));
        assert_eq!(changed_setting_key(&change(Some("language"), None)), Some("language"));
        assert_eq!(changed_setting_key(&change(Some(""), None)), None);
    }

    #[test]
    fn a_change_event_carries_its_value_unless_only_a_read_can_tell_it() {
        let heard = |key: &str, value| changed_setting(&change(Some(key), value)).map(|(id, v)| (id.to_string(), v));
        assert_eq!(heard("language", text("de")), Some(("language".into(), "de".into())));
        let mods = Some(("modsEnabled".to_string(), "true".to_string()));
        assert_eq!(heard("behavior.modsEnabled", Some(SettingValue::Flag(true))), mods);
        assert_eq!(heard("overlayCaptureFolder", None), None);
        assert_eq!(heard("language", text("")), None);
        assert_eq!(heard("language", text("null")), None);
        assert_eq!(heard("downloadSpeedLimit", text("99999")), None);
        assert_eq!(heard("animatedWallpaper", text("true")), None);
        assert_eq!(heard("games.wuwa.shaderRecord", Some(SettingValue::Flag(false))), None);
        assert_eq!(changed_switch(&change(Some("modsEnabled"), text("true"))), Some(true));
        assert_eq!(changed_switch(&change(Some("modsEnabled"), Some(SettingValue::Flag(false)))), Some(false));
        assert_eq!(changed_switch(&change(Some("modsEnabled"), text("odd"))), None);
        assert_eq!(changed_switch(&change(Some("modsEnabled"), None)), None);
    }

    #[test]
    fn a_heard_value_shows_at_once_but_never_undoes_a_waiting_write_or_loses_to_an_older_read() {
        let mut store = SettingsStore::default();
        assert!(store.heard(KEY, "24".into()));
        assert!(!store.heard(KEY, "24".into()));
        let n = store.begin_write(KEY, "12");
        assert!(!store.heard(KEY, "24".into()));
        store.settle_write(KEY, "12", n, true);
        assert_eq!(shown(&store), "12");
        assert!(store.begin_pull());
        assert!(store.heard(KEY, "24".into()));
        store.pulled(remote("12"));
        assert_eq!(shown(&store), "24");
    }

    #[test]
    fn only_a_new_interface_size_rescales() {
        let mut stores = Stores::default();
        assert!(rescales(&stores, UI_SCALE, "125"));
        assert!(!rescales(&stores, UI_SCALE, "100"));
        assert!(!rescales(&stores, KEY, "12"));
        stores.settings.begin_write(UI_SCALE, "125");
        assert!(!rescales(&stores, UI_SCALE, "125"));
        assert!(rescales(&stores, UI_SCALE, "100"));
    }

    #[test]
    fn the_time_format_reads_its_setting() {
        let mut store = SettingsStore::default();
        store.values.insert(KEY.to_string(), "12".to_string());
        assert_eq!(store.time_format(), TimeFormat::Twelve);
    }

    // ------------ UI Store Tests ------------
    // Every start opens on Home, a saved game reads back, and writes mark the UI bit only when they change something.

    #[test]
    fn every_start_opens_on_home_and_a_saved_game_reads_back() {
        for view in View::ALL {
            let mut ui = UiStore { active_view: view, ..UiStore::default() };
            ui.restore();
            assert_eq!(ui.active_view, View::Home);
            assert_eq!(view.as_str().parse::<View>(), Ok(view));
        }
        assert_eq!(game_of(Some(&json!(GameId::Zzz.as_str()))), GameId::Zzz);
        assert_eq!(game_of(Some(&json!("nothing"))), GameId::ALL[0]);
        assert_eq!(game_of(None), GameId::ALL[0]);
    }

    #[test]
    fn writes_mark_the_ui_bit_only_when_they_change_something() {
        let mut stores = Stores::default();
        set_covered(&mut stores, false);
        assert!(!stores.changed.meets(Changed::UI));
        set_covered(&mut stores, true);
        set_power_save(&mut stores, true);
        assert!(stores.changed.meets(Changed::UI) && stores.ui.covered && stores.ui.power_save);
        assert!(seen(&stores.ui, true) && !seen(&stores.ui, false), "a covered window is seen only when focused");
        set_away(&mut stores, true);
        assert!(!seen(&stores.ui, true), "nobody sees a window whose display is off");
    }

    #[test]
    fn an_event_wins_over_a_read_that_answers_after_it() {
        let mut stores = Stores::default();
        network_changed(&mut stores, false);
        assert!(stores.ui.online_heard && !stores.ui.online);
        maximized_changed(&mut stores, true);
        assert!(stores.ui.maximized_heard && stores.ui.maximized);
    }

    #[test]
    fn a_new_active_game_carries_the_settings_page_with_it() {
        let mut stores = Stores::default();
        assert!(!follow_active_game(&mut stores, GameId::ALL[0]));
        assert!(follow_active_game(&mut stores, GameId::Zzz));
        assert_eq!((stores.ui.active_game, stores.session.settings_game), (GameId::Zzz, GameId::Zzz));
        assert!(stores.changed.meets(Changed::UI | Changed::SESSION));
        set_app_info(&mut stores, AppInfo { version: "5.2.0".to_string(), build_type: BuildType::Beta });
        assert_eq!((stores.ui.app_version.as_str(), stores.ui.build_type), ("5.2.0", BuildType::Beta));
    }

    // ------------ Session UI Store Tests ------------
    // The defaults the web opens with, and a write marks the session bit only when it changes something.

    #[test]
    fn opens_on_general_installed_and_a_month_of_every_game() {
        let session = SessionUiStore::default();
        assert_eq!(session.settings_cat, SettingsCategory::General);
        assert_eq!((session.shaders_game, session.mods_tab), (None, ModsTab::Installed));
        assert_eq!((session.playtime_range, session.playtime_game), (PlaytimeRange::Month, GameFilter::All));
    }

    #[test]
    fn a_write_marks_the_session_bit_only_when_it_changes_something() {
        let mut stores = Stores::default();
        set_mods_tab(&mut stores, ModsTab::Installed);
        assert!(!stores.changed.meets(Changed::SESSION));
        set_mods_tab(&mut stores, ModsTab::Browse);
        set_playtime_game(&mut stores, GameFilter::Game(GameId::Zzz));
        set_settings_cat(&mut stores, SettingsCategory::Launcher);
        set_settings_game(&mut stores, GameId::Hsr);
        set_playtime_range(&mut stores, PlaytimeRange::All);
        assert!(stores.changed.meets(Changed::SESSION));
        assert_eq!(stores.session.mods_tab, ModsTab::Browse);
        show_shaders_game(&mut stores, GameId::Zzz);
        assert_eq!(
            (stores.session.settings_cat, stores.session.settings_game, stores.session.shaders_game.as_deref()),
            (SettingsCategory::Games, GameId::Zzz, Some("zzz"))
        );
    }

    // ------------ Modal Store Tests ------------
    // One dialog at a time, and closing one that is open marks the modal bit.

    #[test]
    fn a_new_dialog_replaces_the_open_one_and_closing_marks_the_bit() {
        let mut stores = Stores::default();
        open(&mut stores, Modal::Install(GameId::Wuwa));
        let confirm = Confirm {
            title: "Sure?".to_string(),
            message: String::new(),
            confirm_label: None,
            cancel_label: Some(None),
            danger: false,
            on_confirm: Rc::new(|_, _| {}),
        };
        open_confirm(&mut stores, confirm);
        assert!(matches!(&stores.modal.modal, Some(Modal::Confirm(c)) if c.cancel_label == Some(None)));
        stores.changed.clear();
        close(&mut stores);
        assert!(stores.modal.modal.is_none() && stores.changed.meets(Changed::MODAL));
        stores.changed.clear();
        close(&mut stores);
        assert!(!stores.changed.meets(Changed::MODAL));
    }

    // ------------ The Ending Note Tests ------------
    // Every start tells it once, after setup, when the window is open and no other dialog is.

    // Returns the stores of a start that has read everything and shows its window.
    fn started() -> Stores {
        let mut stores = Stores::default();
        (stores.settings.hydrated, stores.library.hydrated, stores.library.setup_complete) = (true, true, true);
        set_window_shown(&mut stores);
        stores
    }

    #[test]
    fn every_start_tells_once_that_lite_is_ending() {
        let mut stores = started();
        tell_ending(&mut stores);
        let Some(Modal::Confirm(note)) = &stores.modal.modal else {
            panic!("no note");
        };
        assert_eq!(note.title, "Peebify Lite is ending");
        assert!(note.message.contains("5.6.2") && note.message.contains("January 2027"));
        assert_eq!(note.confirm_label.as_deref(), Some("Get Peebify Launcher"));
        assert_eq!(note.cancel_label, Some(Some("Not now".to_string())));
        close(&mut stores);
        set_power_save(&mut stores, true);
        set_power_save(&mut stores, false);
        tell_ending(&mut stores);
        assert!(stores.modal.modal.is_none(), "coming back from the tray doesn't tell it again");
    }

    #[test]
    fn the_ending_note_waits_for_the_window_setup_and_other_dialogs() {
        let waits: [fn(&mut Stores); 4] = [
            |stores| stores.ui.shown = false,
            |stores| stores.ui.power_save = true,
            |stores| stores.library.setup_complete = false,
            |stores| open(stores, Modal::Install(GameId::Wuwa)),
        ];
        for wait in waits {
            let mut stores = started();
            wait(&mut stores);
            tell_ending(&mut stores);
            assert!(!matches!(stores.modal.modal, Some(Modal::Confirm(_))));
            (stores.ui.shown, stores.ui.power_save, stores.library.setup_complete) = (true, false, true);
            close(&mut stores);
            tell_ending(&mut stores);
            assert!(matches!(stores.modal.modal, Some(Modal::Confirm(_))), "it comes once nothing is in the way");
        }
    }

    // ------------ Notifications Tests ------------
    // Repeated errors folded within five seconds, the list and toast caps, and opening the panel marking things read,
    // against a fixed clock.

    const START: f64 = 1_773_565_200_000.0;

    fn note(kind: NotifType, title: &str, text: &str) -> Notice {
        Notice::new(kind, title.to_string(), text.to_string())
    }

    fn error(title: &str, text: &str) -> Notice {
        note(NotifType::Error, title, text)
    }

    fn info(title: &str, text: &str) -> Notice {
        note(NotifType::Info, title, text)
    }

    fn texts(list: &[Notification]) -> Vec<&str> {
        list.iter().map(|item| item.text.as_str()).collect()
    }

    #[test]
    fn keeps_one_error_when_the_same_text_comes_again_within_5_seconds() {
        let mut store = Notifications::default();
        store.push(error("Download failed", "Disk full."), START);
        store.push(error("Download failed", "Disk full."), START + 4999.0);
        assert_eq!(store.items.len(), 1);
        assert_eq!(store.toasts.len(), 1);
    }

    #[test]
    fn shows_the_same_error_again_once_5_seconds_have_passed() {
        let mut store = Notifications::default();
        store.push(error("Download failed", "Disk full."), START);
        store.push(error("Download failed", "Disk full."), START + 5000.0);
        assert_eq!(store.items.len(), 2);
    }

    #[test]
    fn folds_errors_that_share_a_key_even_when_their_text_differs() {
        let mut store = Notifications::default();
        let keyed = |text: &str, key: &str| error("Update failed", text).key(Some(key.to_string()));
        store.push(keyed("Disk full.", "job-failure:wuwa"), START);
        store.push(keyed("Offline.", "job-failure:wuwa"), START);
        store.push(keyed("Offline.", "job-failure:zzz"), START);
        let keys: Vec<Option<&str>> = store.items.iter().map(|item| item.key.as_deref()).collect();
        assert_eq!(keys, [Some("job-failure:zzz"), Some("job-failure:wuwa")]);
    }

    #[test]
    fn keeps_different_errors_and_repeated_notices_of_other_types() {
        let mut store = Notifications::default();
        store.push(error("Failed", "Disk full."), START);
        store.push(error("Failed", "Offline."), START);
        store.push(note(NotifType::Warning, "Heads up", "Disk full."), START);
        store.push(note(NotifType::Warning, "Heads up", "Disk full."), START);
        store.push(info("Info", "Same."), START);
        store.push(info("Info", "Same."), START);
        assert_eq!(store.items.len(), 6);
    }

    #[test]
    fn keeps_the_newest_50_notifications_newest_first() {
        let mut store = Notifications::default();
        for i in 0..60 {
            store.push(info("Note", &format!("n{i}")), START);
        }
        assert_eq!(store.items.len(), 50);
        assert_eq!(store.items[0].text, "n59");
        assert_eq!(store.items[49].text, "n10");
    }

    #[test]
    fn shows_at_most_4_toasts_the_newest_ones() {
        let mut store = Notifications::default();
        for i in 0..6 {
            store.push(info("Note", &format!("n{i}")), START);
        }
        assert_eq!(texts(&store.toasts), ["n2", "n3", "n4", "n5"]);
        store.toast(info("Toast", "t0"), START);
        assert_eq!(texts(&store.toasts), ["n3", "n4", "n5", "t0"]);
        assert_eq!(store.items.len(), 6);
    }

    #[test]
    fn marks_every_notification_read_and_clears_the_toasts_when_opened() {
        let mut store = Notifications::default();
        store.push(info("One", "a"), START);
        store.push(error("Two", "b"), START);
        assert!(store.items.iter().all(|item| !item.read));
        store.toggle_panel();
        assert!(store.open);
        assert!(store.items.iter().all(|item| item.read));
        assert!(store.toasts.is_empty());
    }

    #[test]
    fn marks_them_read_through_set_open_too_and_leaves_them_when_closed() {
        let mut store = Notifications::default();
        store.push(info("One", "a"), START);
        store.set_open(false);
        assert!(!store.items[0].read);
        assert_eq!(store.toasts.len(), 1);
        store.set_open(true);
        assert!(store.items[0].read);
        assert!(store.toasts.is_empty());
    }

    #[test]
    fn files_new_notifications_as_read_with_no_toast_while_it_is_open() {
        let mut store = Notifications::default();
        store.set_open(true);
        store.push(info("One", "a"), START);
        store.toast(info("Toast", "t"), START);
        assert_eq!(store.items.len(), 1);
        assert!(store.items[0].read);
        assert!(store.toasts.is_empty());
    }

    #[test]
    fn keeps_the_read_marks_when_closed_again() {
        let mut store = Notifications::default();
        store.push(info("One", "a"), START);
        store.toggle_panel();
        store.toggle_panel();
        assert!(!store.open);
        assert!(store.items[0].read);
    }

    #[test]
    fn dismissing_removes_from_the_list_and_the_toasts_and_ids_stay_apart() {
        let mut store = Notifications::default();
        store.push(info("One", "a"), START);
        store.push(info("Two", "b"), START);
        assert_ne!(store.items[0].id, store.items[1].id);
        let first = store.items[1].id;
        store.dismiss_toast(first);
        assert_eq!(texts(&store.toasts), ["b"]);
        assert_eq!(store.items.len(), 2);
        store.dismiss(first);
        assert_eq!(texts(&store.items), ["b"]);
        store.clear_all();
        assert!(store.items.is_empty() && store.toasts.is_empty());
        assert_eq!(job_key("wuwa"), "job:wuwa");
    }

    #[test]
    fn a_keyed_notice_replaces_the_older_one_of_any_type() {
        let mut store = Notifications::default();
        let keyed = |kind, text: &str, key: &str| note(kind, "Job", text).key(Some(key.to_string()));
        store.push(keyed(NotifType::Progress, "Installing", "job:zzz"), START);
        store.push(keyed(NotifType::Progress, "Repairing", "job:hsr"), START);
        store.push(info("Other", "x"), START);
        store.push(keyed(NotifType::Success, "Installed", "job:zzz"), START + 10.0);
        assert_eq!(texts(&store.items), ["Installed", "x", "Repairing"]);
        assert_eq!(texts(&store.toasts), ["Repairing", "x", "Installed"]);
        store.push(keyed(NotifType::Error, "Failed", "job:hsr"), START + 20.0);
        assert_eq!(texts(&store.items), ["Failed", "Installed", "x"]);
    }

    #[test]
    fn the_list_is_kept_once_per_change_without_work_under_way_and_read_back_for_a_week() {
        let mut store = Notifications::default();
        assert!(store.unsaved().is_none());
        let done = note(NotifType::Success, "Installed", "ok").target(View::Downloads, Some(GameId::Zzz));
        store.push(done, START);
        store.push(note(NotifType::Progress, "Repairing", "busy"), START);
        store.push(error("Failed", "Disk full.").key(Some(job_key("hsr"))), START - 8.0 * 24.0 * 3600.0 * 1000.0);
        let kept = store.unsaved().unwrap();
        assert!(store.unsaved().is_none());
        assert_eq!(kept.as_array().map(Vec::len), Some(2));
        assert_eq!(kept[1]["view"], "downloads");
        assert_eq!(kept[1]["game"], "zzz");

        let mut next = Notifications::default();
        next.restore(&kept, START + 1.0);
        assert_eq!(texts(&next.items), ["ok"]);
        let restored = &next.items[0];
        assert_eq!((restored.kind, restored.read), (NotifType::Success, false));
        assert_eq!(restored.target, Some(Target { view: View::Downloads, game: Some(GameId::Zzz) }));
        assert!(restored.action.is_none());
        let id = restored.id;
        assert!(next.unsaved().is_none());
        next.restore(&json!("not a list"), START);
        next.dismiss(id);
        assert_eq!(next.unsaved(), Some(json!([])));
    }

    #[test]
    fn each_type_has_its_own_icon_and_the_web_colors() {
        let kinds = [NotifType::Info, NotifType::Progress, NotifType::Success, NotifType::Warning, NotifType::Error];
        for (at, kind) in kinds.iter().enumerate() {
            for other in &kinds[at + 1..] {
                assert_ne!(notif_icon(*kind), notif_icon(*other));
            }
        }
        assert_eq!(notif_icon_colors(NotifType::Info).fg, Color { r: 0x93, g: 0xc5, b: 0xfd, a: 1.0 });
        assert_eq!(notif_icon_colors(NotifType::Error).fg, Color { r: 0xfc, g: 0xa5, b: 0xa5, a: 1.0 });
    }

    #[test]
    fn opening_the_panel_keeps_which_notices_were_new() {
        let mut notes = Notifications::default();
        let notice = |title: &str| Notice::new(NotifType::Info, title.to_string(), String::new());
        notes.push(notice("old"), 1.0);
        notes.set_open(true);
        notes.set_open(false);
        notes.push(notice("new"), 2.0);
        notes.set_open(true);
        let new = notes.items[0].id;
        assert_eq!(notes.fresh, vec![new]);
        assert!(notes.items.iter().all(|item| item.read));
        notes.push(notice("while open"), 3.0);
        assert_eq!(notes.fresh, vec![new, notes.items[0].id]);
        notes.set_open(true);
        assert_eq!(notes.fresh.len(), 2);
    }

    #[test]
    fn the_whats_new_notice_opens_the_notes_only_when_there_are_some() {
        let notice = whats_new_notice("5.4.5".to_string(), "## New\n- Faster".to_string());
        assert_eq!((notice.kind, notice.key.as_deref()), (NotifType::Info, Some("whats-new")));
        assert!(notice.action.is_some());
        assert!(whats_new_notice("5.4.5".to_string(), "  ".to_string()).action.is_none());
    }

    // ------------ Overlay Store Tests ------------
    // The record phase each event moves to, with the reason a stop gave, and writes mark their bit only when they
    // change something.

    #[test]
    fn each_record_event_moves_the_phase() {
        let phase = |event: CaptureEvent| record_phase(&event);
        let stopped = |reason: Option<&str>| CaptureEvent::RecordStopped {
            path: "a.mp4".to_string(),
            duration_ms: 1_000,
            reason: reason.map(str::to_string),
            item: None,
        };
        assert_eq!(phase(CaptureEvent::RecordStarting), Some(RecordPhase::Starting));
        let warned = phase(CaptureEvent::RecordStarted { warnings: vec!["Mic missing.".to_string()] });
        assert_eq!(warned, Some(RecordPhase::Recording { audio_warnings: vec!["Mic missing.".to_string()] }));
        assert_eq!(
            phase(CaptureEvent::RecordStarted { warnings: Vec::new() }),
            Some(RecordPhase::Recording { audio_warnings: Vec::new() })
        );
        assert_eq!(phase(stopped(None)), Some(RecordPhase::default()));
        assert_eq!(phase(stopped(Some(""))), Some(RecordPhase::default()));
        assert_eq!(
            phase(stopped(Some("The disk is full."))),
            Some(RecordPhase::Idle { reason: Some("The disk is full.".to_string()) })
        );
        assert_eq!(phase(CaptureEvent::RecordCancelled), Some(RecordPhase::default()));
        assert_eq!(
            phase(CaptureEvent::RecordFailed("Encoder lost.".to_string())),
            Some(RecordPhase::Failed("Encoder lost.".to_string()))
        );
        assert_eq!(
            phase(CaptureEvent::RecordFailed(String::new())),
            Some(RecordPhase::Failed(t("overlay.captures.recordingFailed")))
        );
        assert_eq!(phase(CaptureEvent::Saved { path: "a.png".to_string(), item: None }), None);
    }

    #[test]
    fn writes_mark_their_bit_only_when_they_change_something() {
        let mut stores = Stores::default();
        set_shown(&mut stores, false);
        record_event(&mut stores, &CaptureEvent::RecordCancelled);
        set_config(&mut stores, None);
        assert!(!stores.changed.meets(Changed::OVERLAY));
        set_shown(&mut stores, true);
        assert!(stores.changed.meets(Changed::OVERLAY));
        set_loader(&mut stores, GameId::Wuwa, Vec::new());
        assert!(stores.changed.meets(Changed::LOADER));
        stores.changed.clear();
        set_loader(&mut stores, GameId::Wuwa, Vec::new());
        assert!(!stores.changed.meets(Changed::LOADER));
    }

    // ------------ Remote Content Store Tests ------------
    // The server's media replaces the old list wholesale and marks it read.

    #[test]
    fn new_media_replaces_the_old_list_wholesale() {
        let mut stores = Stores::default();
        let still = |path: &str| RemoteMedia { wallpaper: None, still: Some(path.to_string()) };
        apply_media(&mut stores, HashMap::from([(GameId::Wuwa, still("a.webp"))]));
        apply_media(&mut stores, HashMap::from([(GameId::Zzz, still("b.webp"))]));
        assert_eq!(stores.remote.media.keys().copied().collect::<Vec<_>>(), [GameId::Zzz]);
        assert!(stores.remote.media_hydrated && stores.changed.meets(Changed::REMOTE));
    }

    // ------------ Captures Store Tests ------------
    // Removing captures a few at a time, a failed load showing its error instead of loading forever, and the selection.

    #[test]
    fn deletes_a_few_at_a_time_and_counts_every_result() {
        let paths: Vec<String> =
            (0..23).map(|i| if i == 5 { "locked.png".to_string() } else { format!("{i}.png") }).collect();
        let mut removal = Removal::new(paths.clone());
        let mut flying: Vec<String> = (0..DELETE_CONCURRENCY).filter_map(|_| removal.take()).collect();
        let mut peak = flying.len();
        let mut finished = false;
        while let Some(path) = flying.pop() {
            let locked = path.contains("locked");
            finished = removal.done(!locked, locked.then(|| "locked".to_string()));
            flying.extend(removal.take());
            peak = peak.max(flying.len());
        }
        assert!(finished);
        assert_eq!(removal.deleted, 22);
        assert!(peak > 1 && peak <= DELETE_CONCURRENCY);
        let notice = removal.notice().unwrap();
        assert_eq!(notice.kind, NotifType::Warning);
        assert_eq!(notice.title, t("stores.media.partialTitle"));
    }

    #[test]
    fn tells_the_first_error_when_nothing_was_deleted_and_nothing_when_all_were() {
        let mut removal = Removal::new(vec!["a.png".to_string()]);
        removal.take();
        removal.done(false, Some("In use.".to_string()));
        let notice = removal.notice().unwrap();
        assert_eq!((notice.kind, notice.text.as_str()), (NotifType::Error, "In use."));
        let mut clean = Removal::new(vec!["b.png".to_string()]);
        clean.take();
        assert!(clean.done(true, None));
        assert!(clean.notice().is_none());
    }

    #[test]
    fn shows_the_error_instead_of_loading_forever_when_the_backend_call_fails() {
        let mut store = MediaStore::default();
        let token = store.begin_load();
        assert!(store.loaded(token, Err("Backend gone.".to_string())));
        assert!(store.hydrated && !store.loading);
        assert_eq!(store.error.as_deref(), Some("Backend gone."));
    }

    #[test]
    fn only_the_newest_load_lands_and_keeps_the_selections_that_still_exist() {
        let mut store = MediaStore::default();
        store.select_many(&["a.png".to_string(), "gone.png".to_string()]);
        let old = store.begin_load();
        let new = store.begin_load();
        let item = |path: &str| MediaItem {
            path: path.to_string(),
            kind: Default::default(),
            game_id: None,
            name: String::new(),
            size_bytes: 0.0,
            taken_at: 0.0,
            thumb_path: None,
            favourite: false,
            duration_ms: None,
            read_only: false,
        };
        let folder = "C:/Shots".to_string();
        let list = CaptureList { items: vec![item("a.png")], folder, truncated: false };
        assert!(!store.loaded(old, Ok(list.clone())));
        assert!(store.loaded(new, Ok(list)));
        assert_eq!(store.selected.iter().collect::<Vec<_>>(), ["a.png"]);
        store.set_kind(KindFilter::Clip);
        assert!(store.selected.is_empty());
        store.toggle_selected("a.png");
        store.toggle_selected("a.png");
        assert!(store.selected.is_empty());
        store.select_many(&["a.png".to_string()]);
        store.set_favourites(true);
        assert!(store.selected.is_empty() && store.favourites);
        store.select_many(&["a.png".to_string()]);
        store.set_game(Some("wuwa".to_string()));
        assert!(store.selected.is_empty());
        store.mark(&["a.png".to_string(), "gone.png".to_string()], true);
        assert!(store.items[0].favourite);
    }

    // ------------ Mods Stores Tests ------------
    // Refreshes when the game changes or a read fails, the follow-ups after a load, and when old install progress is
    // cleared.

    fn status() -> ModsStatus {
        ModsStatus { supports_mods: true, master_enabled: true, ..ModsStatus::default() }
    }

    fn entry(mod_id: &str) -> ModEntry {
        ModEntry {
            mod_id: mod_id.to_string(),
            name: mod_id.to_string(),
            folder_name: mod_id.to_string(),
            enabled: true,
            ..ModEntry::default()
        }
    }

    fn progress(game: &str) -> ModProgress {
        ModProgress {
            game_id: game.to_string(),
            message: "Downloading".to_string(),
            percentage: 40.0,
            done: false,
            failed: false,
        }
    }

    fn keys(list: &[&str]) -> HashSet<String> {
        list.iter().map(|key| key.to_string()).collect()
    }

    #[test]
    fn keeps_the_newer_game_when_an_older_refresh_finishes_last() {
        let mut store = ModsStore::default();
        assert!(store.begin_refresh("wuwa"));
        assert!(store.begin_refresh("zzz"));
        let (zzz, _) = store.finish_refresh("zzz", status(), Some(vec![entry("b")]));
        let (wuwa, _) = store.finish_refresh("wuwa", status(), Some(vec![entry("a")]));
        assert_eq!((zzz.applied, wuwa.applied, wuwa.again), (true, false, false));
        assert_eq!(store.loaded_game.as_deref(), Some("zzz"));
        assert_eq!(store.mods.iter().map(|m| m.mod_id.as_str()).collect::<Vec<_>>(), ["b"]);
    }

    #[test]
    fn a_new_mod_is_asked_about_once_even_when_an_older_list_still_calls_it_new() {
        let new = |id: &str, added_at: i64| ModEntry { is_new: true, added_at, ..entry(id) };
        let mut store = ModsStore::default();
        let list = vec![entry("old"), new("a", 5), new("b", 6)];
        store.apply_fetched("wuwa", status(), Some(list.clone()));
        let ids = |store: &ModsStore| store.new_mods().iter().map(|m| m.mod_id.clone()).collect::<Vec<_>>();
        assert_eq!(ids(&store), ["a", "b"]);
        store.note_asked(&["a".to_string()]);
        store.apply_fetched("wuwa", status(), Some(list));
        assert_eq!(ids(&store), ["b"]);
        store.apply_fetched("wuwa", status(), Some(vec![new("a", 9)]));
        assert_eq!(ids(&store), ["a"], "the same folder put back later is a new mod again");
    }

    #[test]
    fn a_refresh_during_one_runs_once_more_and_drops_the_first_answer() {
        let mut store = ModsStore::default();
        assert!(store.begin_refresh("wuwa"));
        assert!(!store.begin_refresh("wuwa"));
        assert!(!store.begin_refresh("wuwa"));
        let (first, _) = store.finish_refresh("wuwa", status(), Some(vec![entry("old")]));
        assert_eq!(first, Finished { applied: false, again: true });
        assert!(store.begin_refresh("wuwa"));
        let (second, _) = store.finish_refresh("wuwa", status(), Some(vec![entry("new")]));
        assert_eq!(second, Finished { applied: true, again: false });
        assert_eq!(store.mods[0].mod_id, "new");
    }

    #[test]
    fn refreshing_if_current_ignores_a_game_the_store_has_moved_away_from() {
        let mut store = ModsStore::default();
        store.begin_refresh("zzz");
        store.finish_refresh("zzz", status(), Some(Vec::new()));
        assert!(!store.is_requested("wuwa"));
        assert!(store.is_requested("zzz"));
        assert_eq!(store.requested_game.as_deref(), Some("zzz"));
    }

    #[test]
    fn flags_a_failed_mods_read_instead_of_showing_an_empty_folder() {
        let mut store = ModsStore::default();
        store.begin_refresh("wuwa");
        store.finish_refresh("wuwa", status(), None);
        assert!(store.mods_error && store.mods.is_empty());
    }

    #[test]
    fn backfills_and_checks_updates_once_per_game_with_gamebanana_mods() {
        let mut store = ModsStore::default();
        let gamebanana = || {
            let mut m = entry("g");
            m.source.kind = ModSourceKind::Gamebanana;
            m
        };
        let follow = store.apply_fetched("wuwa", status(), Some(vec![gamebanana()]));
        assert_eq!(follow, FollowUps { backfill: true, check_updates: true });
        let again = store.apply_fetched("wuwa", status(), Some(vec![gamebanana()]));
        assert_eq!(again, FollowUps::default());
        let plain = store.apply_fetched("zzz", status(), Some(vec![entry("a")]));
        assert_eq!(plain, FollowUps::default());
    }

    #[test]
    fn a_failed_status_read_keeps_the_last_status_of_the_same_game() {
        let mut store = ModsStore::default();
        assert!(!store.known_status("wuwa").supports_mods);
        store.apply_fetched("wuwa", status(), Some(vec![entry("a")]));
        assert!(store.known_status("wuwa").supports_mods);
        assert!(!store.known_status("zzz").supports_mods);
    }

    #[test]
    fn only_the_newest_update_check_lands() {
        let mut store = ModsStore::default();
        let old = store.begin_updates();
        let new = store.begin_updates();
        assert!(!store.updates_checked(old, "wuwa", Some(Vec::new())));
        assert!(store.checking_updates);
        assert!(store.updates_checked(new, "wuwa", None));
        assert!(!store.checking_updates && store.updates_game.is_none());
    }

    #[test]
    fn clears_progress_the_backend_no_longer_runs_and_this_page_is_not_installing() {
        assert!(progress_outlived(Some(&progress("wuwa")), "wuwa", &HashSet::new(), Some(false)));
    }

    #[test]
    fn keeps_progress_while_the_backend_still_runs_it_or_this_page_is_installing() {
        assert!(!progress_outlived(Some(&progress("wuwa")), "wuwa", &HashSet::new(), Some(true)));
        assert!(!progress_outlived(Some(&progress("wuwa")), "wuwa", &keys(&["wuwa:12:34"]), Some(false)));
    }

    #[test]
    fn keeps_progress_when_the_backend_could_not_be_asked() {
        assert!(!progress_outlived(Some(&progress("wuwa")), "wuwa", &HashSet::new(), None));
    }

    #[test]
    fn leaves_other_games_progress_and_an_empty_slot_alone() {
        assert!(!progress_outlived(Some(&progress("wuwa")), "zzz", &HashSet::new(), Some(false)));
        assert!(!progress_outlived(None, "wuwa", &HashSet::new(), Some(false)));
        assert!(progress_outlived(Some(&progress("wuwa")), "wuwa", &keys(&["zzz:1:2"]), Some(false)));
        assert_eq!(mod_install_key("wuwa", 12, 34), "wuwa:12:34");
    }

    #[test]
    fn a_profile_refresh_keeps_the_newer_game_and_a_member_change_patches_only_a_shown_profile() {
        let mut store = ProfilesStore::default();
        store.begin_refresh("wuwa");
        store.begin_refresh("zzz");
        let profile = |id: &str, count: f64| ModProfile {
            id: id.to_string(),
            mod_count: count,
            resolved_count: 2.0,
            ..ModProfile::default()
        };
        let list = ModProfileList {
            game_id: "zzz".to_string(),
            profiles: vec![profile("p1", 2.0)],
            active_id: "p1".to_string(),
        };
        assert!(store.finish_refresh("zzz", Some(list)).applied);
        assert!(!store.finish_refresh("wuwa", None).applied);
        let updated =
            ModProfile { mod_ids: vec!["a".to_string(), "b".to_string(), "c".to_string()], ..profile("p1", 0.0) };
        store.patch_members("wuwa", "p1", updated.clone(), ProfileCounts::default());
        assert_eq!(store.profiles[0].mod_count, 2.0);
        store.patch_members("zzz", "p1", updated.clone(), ProfileCounts::default());
        assert_eq!((store.profiles[0].mod_count, store.profiles[0].resolved_count), (3.0, 2.0));
        let emptied = ProfileCounts { mod_count: Some(3.0), resolved_count: Some(0.0) };
        store.patch_members("zzz", "p1", updated, emptied);
        assert_eq!((store.profiles[0].mod_count, store.profiles[0].resolved_count), (3.0, 0.0));
    }

    #[test]
    fn local_patches_change_only_the_named_mods() {
        let mut store = ModsStore::default();
        store.mods = vec![entry("a"), entry("b")];
        store.patch_mod_local("a", Some(false), None);
        store.patch_mod_local("b", None, Some("B2"));
        assert_eq!((store.mods[0].enabled, store.mods[1].folder_name.as_str()), (false, "B2"));
        store.add_pending("wuwa", 0);
        assert!(store.pending.is_empty());
        store.add_pending("wuwa", 2);
        store.add_pending("wuwa", 1);
        assert_eq!(store.pending["wuwa"], 3);
        store.clear_pending("wuwa");
        assert_eq!(store.pending["wuwa"], 0);
    }
}
