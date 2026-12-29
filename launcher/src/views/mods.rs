// ------------ Mods ------------
// The Mods page: the first-time screen, the game strip, the game card with its frame rate row, the Library with its
// profile menu, and the Add mods, New profile and Advanced dialogs. Browsing GameBanana is in mod_browser.rs.

use std::cell::{Cell, RefCell};
use std::cmp::{Ordering, Reverse};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::rc::{Rc, Weak};
use std::time::Duration;

use peebify_ui::event::{Access, Cursor, Event, Focus, Hit, Input, LayerId, Role, States};
use peebify_ui::field::{self, FieldLook};
use peebify_ui::image::{Fit, ImageLook, Source};
use peebify_ui::layer::{self, Dismiss};
use peebify_ui::look::{
    Align, Border, BoxLook, Clip, Columns, Content, Corners, Dim, Direction, Display, Edges, Fill, Position, Style,
};
use peebify_ui::motion::reduced;
use peebify_ui::runs::{Run, Trim};
use peebify_ui::scene::{NodeId, Property, Scene};
use peebify_ui::spring::Motion;
use peebify_ui::stage::Stage;
use peebify_ui::text::{Font, LineHeight, TextLook};
use peebify_ui::{focus, input, window, Color};
use serde_json::json;
use windows::core::PCWSTR;
use windows::Win32::Globalization::{CompareStringEx, CSTR_EQUAL, CSTR_GREATER_THAN, CSTR_LESS_THAN, SORT_STRINGSORT};

use crate::views::actions::{fetch_typed, reads, recall_typed, remember_answer};
use crate::views::app::{Cx, Screens};
use crate::views::assets::{
    self, fade, icon_fallback, icon_src_for, ALERT_TRIANGLE, CHECK, EYE, FADE_MS, FOLDER_COG, FOLDER_OPEN, GAUGE,
    HOVER_MS, LAYERS, LOCK, MORE_HORIZONTAL, PLUS, POWER, REFRESH_CW, SEARCH, SLIDERS_HORIZONTAL, SPRING_START, TIMER,
    TRASH_2, UNDO_2, UPLOAD, WAND_2, X,
};
use crate::views::data::{game, mods_settings, GameId};
use crate::views::gallery::{chip_ink, chip_looks, game_look};
use crate::views::ipc::{
    choose_mods_path, delete_mod, delete_mod_profile, get_loader_settings, get_mods_status, import_mod_archive,
    open_mods_folder, reset_mods_path, roll_back_mod_tools, set_config_value, set_fps_unlock,
    set_game_mods_enabled, set_loader_setting, set_profile_mod_on, update_game_banana_mod, ApplyProfileResult,
    FpsUnlock, FpsUnlockPatch, FpsUnlockState, FpsUnlockStatus, Imported, LoaderSetting, LoaderSettingKind, ModEntry,
    ModProfile, ModProgress, ModSourceKind, ModSupportedGame, ModUpdate, ModsStatus,
};
use crate::views::menus::{
    menu_spot, menu_surface, refocus, DropPanel, DropProps, Fold, IconButton, IconButtonProps, IconLook, MenuItem,
    MenuRow, PanelOut, PanelRole, Placement, Select, SelectProps,
};
use crate::views::mod_browser::{BrowseMods, BrowseOut, BrowseProps};
use crate::views::settings::{NumberField, NumberProps, SettingRow};
use crate::views::store::{
    self, active_install_for, apply_profile, Changed, Confirm, ModsTab, Notice, NotifType, PreparedMods,
    PreparedProfiles, Stores, MOD_RISK_WARNING,
};
use crate::views::text::{now_ms, t, tv, Arg};
use crate::views::widgets::{
    activated, filled, flow, ink_to, label, lit, pad, plain_box, plain_text, plant_icon, plate, pressable, ActionButton,
    BarSize, BoxProps, ButtonProps, CardProps, GlassPage, GroupBox, GroupLabel, Icon, Ink, LabelProps, Modal, ModalOut,
    ModalProps, PageProps, ProgressBar, ProgressProps, SearchField, SearchOut, SearchProps, SegmentProps,
    SegmentedControl, SettingCard, Size, Toggle, ToggleProps, Variant,
};
use crate::views::{
    black, hairline, white, ACCENT_B, CLEAR, DANGER_SOFT, RADIUS_SMALL, RADIUS_TILE, RADIUS_UI, START, START_PRESSED,
    START_RAISED, Z_BANNER,
};

const FACE_FADE_MS: u32 = 200;
const SWAP_WAIT: Duration = Duration::from_millis(2500);
const FPS_CHOICES: [f64; 5] = [90.0, 120.0, 144.0, 165.0, 240.0];
const BACKGROUND_PRESETS: [&str; 4] = ["off", "10", "30", "60"];
const NAME_LIMIT: usize = 40;
const SELECTION: Color = Color { r: 0, g: 120, b: 215, a: 1.0 };
const DIALOG_WIDTH: f32 = 600.0;
const NAME_WIDTH: f32 = 430.0;
const MILLIS_MAX: f64 = 10_000.0;
const WRAPPING: f32 = 100_000.0;

mod opt_in;
pub use opt_in::{ModsOptIn, OptInGame, OptInOut};
mod progress;
pub use progress::ModProgressRow;
mod library;
pub use library::Library;
pub(super) use library::{press_row, shelf, ModRows, UpdatesLine};
mod dialogs;
#[cfg(test)]
use dialogs::{millis_props, place_subtitle, place_views, PickState};
pub(super) use dialogs::{Dialogs, SheetOut, Which};

// ------------ Sub-views ------------
// The Library and Browse views under the bar. A view reports what the page must do: open Browse, RabbitFX's or a mod's
// page in it or the Add mods dialog, or that it opened the page it was handed or took the event.

type ModPage = (i64, String, Option<String>);

#[derive(Clone, Debug, PartialEq)]
pub enum PartOut {
    Took,
    Browse,
    RabbitFx,
    Page(ModPage),
    Opened,
    AddMod,
}

pub enum Part {
    Library(Box<Library>),
    Browse(Box<BrowseMods>),
}

impl Part {
    // Redraws the Library from the facts, and passes a change to Browse when it is one Browse reads.
    fn update(&mut self, cx: &mut Cx, facts: &Facts, changed: Changed) {
        match self {
            Part::Library(library) => library.set(cx, facts, changed),
            Part::Browse(browse) if changed.meets(BrowseMods::reads()) => browse.update(cx, changed),
            Part::Browse(_) => {}
        }
    }

    // Passes the event to the shown view and turns its answer into what the page must do.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<PartOut> {
        match self {
            Part::Library(library) => library.event(cx, event),
            Part::Browse(browse) => browse.event(cx, event).map(|out| match out {
                BrowseOut::Took => PartOut::Took,
                BrowseOut::InitialModHandled => PartOut::Opened,
            }),
        }
    }

    // Removes the shown Library or Browse view.
    fn remove(self, cx: &mut Cx) {
        match self {
            Part::Library(library) => library.remove(cx),
            Part::Browse(browse) => browse.remove(cx),
        }
    }
}

// Plants the Library or Browse view for the tab.
fn part_for(cx: &mut Cx, facts: &Facts, parent: NodeId) -> Part {
    match facts.tab {
        ModsTab::Installed => Part::Library(Box::new(Library::plant(cx, parent, facts))),
        ModsTab::Browse => {
            let props = BrowseProps { game: facts.shown, initial_mod: facts.opening.clone(), compact: false };
            let mut browse = BrowseMods::plant(cx, parent, props);
            if let Some(scroller) = facts.scroller {
                browse.set_scroller(scroller);
            }
            Part::Browse(Box::new(browse))
        }
    }
}

// ------------ Page Rules ------------
// The loader name with its version, where the mod tools stand, the game card's status line, the frame rate choices,
// a library row's second line, the profile counts and the Add dialog's words.

// Returns the loader's name with its installed version when that is known.
pub fn version_label(status: &ModsStatus) -> String {
    let variant = version_variant(status);
    match status.variant.as_ref().and_then(|name| status.versions.get(name)) {
        Some(version) => format!("{variant} {version}"),
        None => variant,
    }
}

// Returns the loader's name in capitals, or XXMI when it is not known.
fn version_variant(status: &ModsStatus) -> String {
    match status.variant.as_deref() {
        Some(variant) if !status.takes_paks() => variant.to_uppercase(),
        _ => "XXMI".to_string(),
    }
}

// Returns only the loader settings the page knows how to draw.
pub fn drawn_loader_rows(rows: &[LoaderSetting]) -> Vec<LoaderSetting> {
    let drawn = |row: &&LoaderSetting| {
        matches!(row.kind, LoaderSettingKind::Bool | LoaderSettingKind::Millis | LoaderSettingKind::Choice)
    };
    rows.iter().filter(drawn).cloned().collect()
}

// Tells whether the game has a GameBanana page to browse.
pub fn has_gamebanana(status: &ModsStatus, id: GameId) -> bool {
    status.supported_games.iter().any(|row| row.id == id.as_str() && row.game_banana_id.is_some())
}

// Returns the tab to show, falling back to the Library when the game has no GameBanana.
pub fn shown_tab(tab: ModsTab, gamebanana: bool) -> ModsTab {
    if gamebanana {
        tab
    } else {
        ModsTab::Installed
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FaceKind {
    OptIn,
    Mods,
}

// Returns which face to show, or none until the mods status has loaded.
pub fn face_kind(status: Option<&ModsStatus>) -> Option<FaceKind> {
    status.map(|status| if status.master_enabled { FaceKind::Mods } else { FaceKind::OptIn })
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ToolsState {
    #[default]
    Ready,
    Getting,
    Failed,
}

// Returns where the game's mod tools stand: ready (or not needed), on their way, or failed after a fetch.
pub fn tools_state(status: &ModsStatus, failed: bool) -> ToolsState {
    if status.takes_paks() || status.toolchain_installed {
        return ToolsState::Ready;
    }
    if (failed || status.tools_failed) && !status.tools_installing {
        return ToolsState::Failed;
    }
    ToolsState::Getting
}

// Returns the game card's one line: off, the tools on their way or failed, else the mods on and the loader.
pub fn status_line(status: &ModsStatus, tools: ToolsState, (on, total): (usize, usize), running: bool) -> String {
    if !status.game_enabled {
        return t("mods.card.off");
    }
    let loader = [("loader", Arg::Text(version_variant(status)))];
    match tools {
        ToolsState::Getting => return tv("mods.card.getting", &loader),
        ToolsState::Failed => return tv("mods.card.failed", &loader),
        ToolsState::Ready => {}
    }
    let count_key = if status.staging_only { "mods.card.selected" } else { "mods.card.count" };
    let count = match total {
        0 => t("mods.card.noMods"),
        _ => tv(count_key, &[("on", Arg::Number(on as f64)), ("count", Arg::Number(total as f64))]),
    };
    let count = if running { tv("mods.card.running", &[("count", Arg::Text(count))]) } else { count };
    let tail = if status.staging_only {
        t("mods.card.stagingOnly")
    } else if running {
        return count;
    } else if status.takes_paks() {
        t("mods.card.experimental")
    } else {
        version_label(status)
    };
    tv("mods.card.line", &[("count", Arg::Text(count)), ("tail", Arg::Text(tail))])
}

// Returns a frame rate as the Select shows it.
fn fps_words(value: &str) -> String {
    tv("mods.fps.value", &[("fps", Arg::Text(value.to_string()))])
}

// Returns the frame rate cap choices, with a saved cap that is not one of them added in order.
pub fn cap_options(saved: f64) -> Vec<(String, String)> {
    let mut caps = FPS_CHOICES.to_vec();
    if saved > 0.0 && !caps.contains(&saved) {
        caps.push(saved);
        caps.sort_by(f64::total_cmp);
    }
    caps.into_iter().map(|fps| (whole(fps), fps_words(&whole(fps)))).collect()
}

// Returns the tabbed-out choices, off shown as no cap, with a saved cap that is not one of them added at the end.
pub fn tabbed_options(saved: &str) -> Vec<(String, String)> {
    let mut values: Vec<String> = BACKGROUND_PRESETS.iter().map(|value| value.to_string()).collect();
    if !values.iter().any(|value| value == saved) {
        values.push(saved.to_string());
    }
    let shown = |value: &str| if value == "off" { t("settings.fpsUnlock.noCap") } else { fps_words(value) };
    values.into_iter().map(|value| (value.clone(), shown(&value))).collect()
}

// Returns a library row's second line: GameBanana with the version when known, or that it came from a file.
pub fn row_meta(entry: &ModEntry) -> String {
    if entry.source.kind != ModSourceKind::Gamebanana {
        return t("mods.library.fromFile");
    }
    match entry.source.version.as_deref().or(entry.version.as_deref()).filter(|version| !version.is_empty()) {
        Some(version) => tv("mods.library.gameBananaVersion", &[("version", Arg::Text(version.to_string()))]),
        None => t("mods.row.source.gamebanana"),
    }
}

// Returns the GameBanana page an installed mod came from, as Browse opens it, or nothing for one without a page.
fn page_of(entry: &ModEntry) -> Option<ModPage> {
    let source = Some(&entry.source).filter(|source| source.kind == ModSourceKind::Gamebanana)?;
    Some((source.gb_mod_id? as i64, entry.name.clone(), source.thumbnail_url.clone()))
}

// Returns how many of a profile's installed mods are on: as switched now for the active one, as saved for the rest.
pub fn on_count(profile: &ModProfile, mods: &[ModEntry], active: bool) -> usize {
    let member = |entry: &&ModEntry| profile.mod_ids.contains(&entry.mod_id);
    let on = |entry: &&ModEntry| if active { entry.enabled } else { !profile.off_ids.contains(&entry.mod_id) };
    mods.iter().filter(member).filter(on).count()
}

// Counts the switched-on mods that call RabbitFX while no copy of it is on, with a copy that only has to be turned on.
pub fn missing_rabbitfx(mods: &[ModEntry]) -> (usize, Option<ModEntry>) {
    let on = || mods.iter().filter(|entry| entry.enabled);
    if on().any(|entry| entry.rabbitfx.is_none_or(|found| found.has)) {
        return (0, None);
    }
    let calling = on().filter(|entry| entry.rabbitfx.is_some_and(|found| found.uses)).count();
    let copy = |entry: &&ModEntry| !entry.enabled && entry.rabbitfx.is_some_and(|found| found.has && !found.uses);
    (calling, mods.iter().find(copy).cloned())
}

// Returns the Add button's words: Add mods with nothing picked, else Add the picked mods.
pub fn add_label(picked: usize) -> String {
    match picked {
        0 => t("mods.add.none"),
        n => tv("mods.add.add", &count(n)),
    }
}

// Tells whether a profile name is already taken, ignoring case and the spaces around it.
pub fn name_taken(profiles: &[ModProfile], name: &str) -> bool {
    let name = name.trim().to_lowercase();
    profiles.iter().any(|profile| profile.name.trim().to_lowercase() == name)
}

// Returns the failures of an applied profile as one line, or nothing when every mod switched.
pub fn apply_failures(result: &ApplyProfileResult) -> Option<String> {
    let failed: Vec<String> = result.failed.iter().map(|f| format!("{}: {}", f.folder_name, f.error)).collect();
    (!failed.is_empty()).then(|| failed.join("; "))
}

// ------------ Facts ------------
// What one redraw reads: the status, the game on screen and whether the mods store has loaded it, where its tools
// stand, the mods on in the active profile, the view and the profile search.

pub(super) struct Facts {
    pub(super) status: ModsStatus,
    shown: GameId,
    name: &'static str,
    pub(super) current: bool,
    tools: ToolsState,
    counts: (usize, usize),
    running: bool,
    gamebanana: bool,
    tab: ModsTab,
    opening: Option<ModPage>,
    loader: Vec<LoaderSetting>,
    scroller: Option<NodeId>,
    pub(super) profile: Option<ModProfile>,
    query: String,
}

impl Facts {
    // Gathers what one redraw reads for the shown game, or none until the mods status has loaded.
    fn of(cx: &mut Cx, shown: GameId, failed: bool, query: &str, scroller: Option<NodeId>) -> Option<Facts> {
        let mods = &cx.stores.mods;
        let status = mods.status.clone()?;
        let profiles = &cx.stores.profiles;
        let profile = profiles.profiles.iter().find(|p| p.id == profiles.active_id).cloned();
        let members = profile_members(mods.by_name(), profile.as_ref(), "").members;
        let counts = (members.iter().filter(|m| m.enabled).count(), members.len());
        let gamebanana = has_gamebanana(&status, shown);
        let loader = cx.stores.overlay.loader.get(&shown).map(|rows| drawn_loader_rows(rows)).unwrap_or_default();
        Some(Facts {
            shown,
            name: game(shown).name,
            current: mods.loaded_game.as_deref() == Some(shown.as_str()),
            tools: tools_state(&status, failed),
            counts,
            running: cx.stores.games.running.contains(&shown),
            gamebanana,
            tab: shown_tab(cx.stores.session.mods_tab, gamebanana),
            opening: None,
            loader,
            scroller,
            profile,
            query: query.to_string(),
            status,
        })
    }

    // Gathers what the in-game drawer reads for its game, current once both its mods and its profiles are in.
    pub(super) fn drawer(cx: &mut Cx, shown: GameId, query: &str) -> Option<Facts> {
        let profiles = cx.stores.profiles.loaded_game.as_deref() == Some(shown.as_str());
        let facts = Facts::of(cx, shown, false, query, None)?;
        let profile = facts.profile.filter(|_| profiles);
        Some(Facts { current: facts.current && profiles, profile, ..facts })
    }

    // Returns the game name as the text argument for a translated line.
    fn game_var(&self) -> [(&'static str, Arg); 1] {
        [("game", Arg::Text(self.name.to_string()))]
    }

    // Returns the active profile's name, or an empty one before profiles load.
    fn profile_name(&self) -> String {
        self.profile.as_ref().map(|profile| profile.name.clone()).unwrap_or_default()
    }
}

// ------------ What A Press Asks For ------------
// Every control reports here; the page carries it out with the game on screen.

pub(super) enum Ask {
    TurnOn,
    UseMods(bool),
    RetryTools,
    Rescan,
    OpenFolder,
    Open(Which),
    Tab(ModsTab),
    Query(String),
    Sort(String),
    PickProfile(String),
    DeleteProfile(String),
    Part(PartOut),
}

// Returns a card icon of the given shape at the settings card size.
fn icon(shape: &'static [&'static str]) -> Option<Icon> {
    Some(Icon { shape, size: 18.0, spin: false })
}

// Returns a button icon of the given shape at the small button size.
fn small_icon(shape: &'static [&'static str]) -> Option<Icon> {
    Some(Icon { shape, size: 15.0, spin: false })
}

// Plants a column group with the given style.
fn column(cx: &mut Cx, parent: NodeId, style: Style) -> NodeId {
    cx.scene().map_or(parent, |scene| {
        let node = scene.add(parent, Content::Group);
        scene.set_style(node, Style { direction: Direction::Column, ..style });
        node
    })
}

// Plants a node with the given content and style, or hands back the parent without a scene.
fn put(cx: &mut Cx, parent: NodeId, content: Content, style: Style) -> NodeId {
    cx.scene().map_or(parent, |scene| {
        let node = scene.add(parent, content);
        scene.set_style(node, style);
        node
    })
}

// Writes a text look into a node.
fn write(cx: &mut Cx, node: NodeId, look: TextLook) {
    if let Some(scene) = cx.scene() {
        scene.set_content(node, Content::Text(look));
    }
}

// Returns a one-line text look, cut short with an ellipsis.
fn line_look(text: &str, size: f32, weight: u16, color: Color) -> TextLook {
    let mut look = label(text, super::sans(size, weight), color);
    look.trim = Trim::Ellipsis;
    look
}

// Returns a text look that wraps with snug line spacing.
fn wrapped_look(text: &str, size: f32, weight: u16, color: Color) -> TextLook {
    let mut look = label(text, super::sans(size, weight), color);
    (look.wrap, look.line_height) = (Some(WRAPPING), super::LEADING_SNUG);
    look
}

// Returns a style that may shrink below its content's width, growing when asked.
fn shrinking(grow: f32) -> Style {
    Style { grow, min: (Dim::Px(0.0), Dim::Auto), ..flow() }
}

// Shows or hides a node with the given style.
fn show_node(cx: &mut Cx, node: NodeId, style: Style, shown: bool) {
    if let Some(scene) = cx.scene() {
        let display = if shown { style.display } else { Display::None };
        scene.set_style(node, Style { display, ..style });
    }
}

// Plants a slot holding one control, so hiding the slot leaves the control's own style alone.
fn slot(cx: &mut Cx, parent: NodeId) -> NodeId {
    put(cx, parent, Content::Group, flow())
}

// Plants a full-width hairline that divides two parts of a card.
fn divider(cx: &mut Cx, parent: NodeId) -> NodeId {
    let style = Style { size: (Dim::Auto, Dim::Px(1.0)), shrink: 0.0, ..flow() };
    put(cx, parent, Content::Box(plate(white(0.08), None, 0.0)), style)
}

// Fades a node in from fully clear.
fn fade_in(scene: &mut Scene, node: NodeId, ms: u32) {
    scene.set(node, Property::Opacity, 0.0);
    scene.animate(node, &[(Property::Opacity, 1.0)], fade(ms));
}

// Pushes a notice and marks the notifications as changed.
fn push_notice(cx: &mut Cx, notice: Notice) {
    cx.stores.notifications.push(notice, now_ms());
    cx.stores.changed.insert(Changed::NOTIFICATIONS);
}

// ------------ Library And Browse ------------
// The view under the bar. Changing the view fades the old one out, then the new one in (120 ms each way); a new game
// swaps the view at once.

struct ViewSwitch {
    node: NodeId,
    holder: NodeId,
    part: Option<Part>,
    leaving: Option<(u32, NodeId, Option<Part>)>,
    tab: ModsTab,
    game: GameId,
}

impl ViewSwitch {
    // Plants the holder and the shown view in it.
    fn plant(cx: &mut Cx, parent: NodeId, facts: &Facts) -> ViewSwitch {
        let node = column(cx, parent, flow());
        let holder = column(cx, node, flow());
        let part = Some(part_for(cx, facts, holder));
        ViewSwitch { node, holder, part, leaving: None, tab: facts.tab, game: facts.shown }
    }

    // Updates the view, fading out on a tab change and swapping it at once on a new game.
    fn set(&mut self, cx: &mut Cx, facts: &Facts, changed: Changed) {
        if self.leaving.is_some() {
            return;
        }
        if facts.tab != self.tab {
            self.tab = facts.tab;
            self.game = facts.shown;
            if let Some(scene) = cx.scene() {
                scene.animate(self.holder, &[(Property::Opacity, 0.0)], fade(FADE_MS));
            }
            let timer = cx.timer(Duration::from_millis(u64::from(FADE_MS)));
            self.leaving = Some((timer, self.holder, self.part.take()));
            return;
        }
        if facts.shown != self.game {
            self.game = facts.shown;
            if let Some(part) = self.part.take() {
                part.remove(cx);
            }
            self.part = Some(part_for(cx, facts, self.holder));
            return;
        }
        if let Some(part) = self.part.as_mut() {
            part.update(cx, facts, changed);
        }
    }

    // Ends the fade out by planting the new view and fading it in, telling whether the timer was its own.
    fn timer(&mut self, cx: &mut Cx, id: u32, facts: &Facts) -> bool {
        if self.leaving.as_ref().is_none_or(|(timer, _, _)| *timer != id) {
            return false;
        }
        if let Some((_, holder, part)) = self.leaving.take() {
            if let Some(part) = part {
                part.remove(cx);
            }
            cx.drop_node(holder);
        }
        self.holder = column(cx, self.node, flow());
        if let Some(scene) = cx.scene() {
            fade_in(scene, self.holder, FADE_MS);
        }
        (self.tab, self.game) = (facts.tab, facts.shown);
        self.part = Some(part_for(cx, facts, self.holder));
        true
    }

    // Collects the view's answer as an ask for the page.
    fn event(&mut self, cx: &mut Cx, event: &Event, asks: &mut Vec<Ask>) -> bool {
        match self.part.as_mut().and_then(|part| part.event(cx, event)) {
            Some(out) => {
                asks.push(Ask::Part(out));
                true
            }
            None => false,
        }
    }

    // Removes the shown view, any view still fading out and the holder.
    fn remove(mut self, cx: &mut Cx) {
        if let Some(part) = self.part.take() {
            part.remove(cx);
        }
        if let Some((_, _, Some(part))) = self.leaving.take() {
            part.remove(cx);
        }
        cx.drop_node(self.node);
    }
}

// ------------ The Game Swap ------------
// A new active game's mods, profiles and loader settings are read and committed together.
// So the page never mixes two games; it swaps when all are in or after 2.5 s, and drops answers for an older game.

// Tells whether every read the game swap needs is already in for the game.
fn already_loaded(stores: &Stores, id: GameId) -> bool {
    let game = id.as_str();
    let held =
        |loaded: Option<&str>, asked: Option<&str>| loaded == Some(game) && asked.is_none_or(|asked| asked == game);
    let mods =
        stores.mods.status.is_some() && held(stores.mods.loaded_game.as_deref(), stores.mods.requested_game.as_deref());
    let profiles = held(stores.profiles.loaded_game.as_deref(), stores.profiles.requested_game.as_deref());
    let tools = stores.mods.status.as_ref().is_some_and(|status| status.toolchain_installed);
    let loader = !tools || stores.overlay.loader.contains_key(&id);
    mods && profiles && loader
}

#[derive(Default)]
struct Swap {
    token: u64,
    game: Option<GameId>,
    swapped: bool,
    landed: bool,
    mods: Option<PreparedMods>,
    profiles: Option<PreparedProfiles>,
    loader: Option<Vec<LoaderSetting>>,
}

// Returns the swap only while it is still for the given token.
fn live(swap: &Weak<RefCell<Swap>>, token: u64) -> Option<Rc<RefCell<Swap>>> {
    swap.upgrade().filter(|swap| swap.borrow().token == token)
}

// Stores one answer in a live swap and commits it when it is the last one missing.
fn fill(cx: &mut Cx, swap: &Weak<RefCell<Swap>>, token: u64, put: impl FnOnce(&mut Swap)) {
    if let Some(swap) = live(swap, token) {
        put(&mut swap.borrow_mut());
        land(cx, &swap);
    }
}

// Commits the mods, profiles and loader settings together once all have arrived.
fn land(cx: &mut Cx, swap: &Rc<RefCell<Swap>>) {
    let parts = {
        let mut held = swap.borrow_mut();
        let ready = held.mods.is_some() && held.profiles.is_some() && held.loader.is_some();
        if !ready {
            return;
        }
        (held.game, held.mods.take(), held.profiles.take(), held.loader.take())
    };
    let (Some(id), Some(found), Some(profiles), Some(loader)) = parts else {
        return;
    };
    store::commit(cx, found);
    store::commit_profiles(cx, profiles);
    store::set_loader(cx.stores, id, loader);
    swap.borrow_mut().landed = true;
    cx.stores.changed.insert(Changed::MODS);
}

// Stores the game's mods, then starts the profiles and loader reads it still needs.
fn prepared(cx: &mut Cx, swap: Weak<RefCell<Swap>>, token: u64, id: GameId, found: PreparedMods) {
    let Some(held) = live(&swap, token) else {
        return;
    };
    let tools = found.status.toolchain_installed;
    {
        let mut held = held.borrow_mut();
        held.mods = Some(found);
        if !tools {
            held.loader = Some(Vec::new());
        }
    }
    let weak = swap.clone();
    store::prepare_profiles(cx, id, move |cx, _, list| fill(cx, &weak, token, |held| held.profiles = Some(list)));
    if tools {
        get_loader_settings(cx, Some(id), move |cx, _, read| {
            fill(cx, &swap, token, |held| held.loader = Some(read.rows))
        });
    }
}

// ------------ The Page ------------
// The glass page holds one face at a time; changing face fades the old one out, then the new one in. It keeps the
// profile search, where each game's mod tools stand, and the one dialog that may be open.

#[derive(Default)]
struct ToolsWatch {
    asked: HashSet<GameId>,
    brought: HashSet<GameId>,
    seen: HashSet<GameId>,
    failed: HashSet<GameId>,
}

#[derive(Debug, PartialEq, Eq)]
enum ToolsNews {
    Nothing,
    Ready,
    Fetch,
}

impl ToolsWatch {
    // Notes where a game's tools stand and tells what to do: nothing, say they are ready, or have missing ones fetched.
    fn note(&mut self, id: GameId, status: &ModsStatus) -> ToolsNews {
        if status.toolchain_installed {
            self.failed.remove(&id);
            let arrived = self.seen.remove(&id);
            if self.asked.remove(&id) && arrived {
                self.brought.insert(id);
            }
            if arrived && status.game_enabled {
                return ToolsNews::Ready;
            }
        } else if status.tools_installing {
            self.seen.insert(id);
            self.failed.remove(&id);
        } else if self.seen.remove(&id) || self.brought.remove(&id) {
            self.failed.insert(id);
        } else if status.game_enabled && !self.failed.contains(&id) && self.asked.insert(id) {
            return ToolsNews::Fetch;
        }
        ToolsNews::Nothing
    }

    // Notes that the player just switched a game's mods or asked for its tools, so nothing else asks for them.
    fn pressed(&mut self, id: GameId) {
        self.failed.remove(&id);
        self.asked.insert(id);
    }

    // Follows the shown game's tools, announcing them once a fetch brought them, or having missing ones fetched.
    fn follow(&mut self, cx: &mut Cx, id: GameId) {
        let store = &cx.stores.mods;
        if store.loaded_game.as_deref() != Some(id.as_str()) {
            return;
        }
        let Some(status) = store.status.clone().filter(|status| !status.takes_paks()) else {
            return;
        };
        match self.note(id, &status) {
            ToolsNews::Nothing => {}
            ToolsNews::Ready => {
                let title = tv("mods.notice.toolsReady", &[("loader", Arg::Text(version_variant(&status)))]);
                push_notice(cx, Notice::new(NotifType::Success, title, String::new()));
            }
            ToolsNews::Fetch => crate::views::ipc::fetch_mod_tools(),
        }
    }
}

pub struct ModsPage {
    page: GlassPage,
    face: Option<Face>,
    leaving: Option<(u32, Face)>,
    shown: GameId,
    wanted: GameId,
    query: String,
    opening: Option<ModPage>,
    watch: ToolsWatch,
    loader_key: Option<(GameId, bool, bool)>,
    swap: Rc<RefCell<Swap>>,
    swap_timer: Option<u32>,
    dialogs: Dialogs,
}

// Returns the page's title and subtitle.
fn page_props() -> PageProps {
    PageProps { title: t("common.mods"), subtitle: Some(t("mods.page.subtitle")) }
}

impl ModsPage {
    // Returns the store changes the page redraws on.
    pub fn reads() -> Changed {
        Changed::MODS
            | Changed::PROFILES
            | Changed::LOADER
            | Changed::FPS
            | Changed::SETTINGS
            | Changed::LANGUAGE
            | Changed::UI
            | Changed::GAMES
            | Changed::SESSION
            | Changed::CUSTOMIZATION
            | Changed::MODAL
    }

    // Plants the page with its face, starting a game swap unless the game's reads are already in.
    pub fn plant(cx: &mut Cx, parent: NodeId) -> Result<ModsPage, String> {
        if cx.scene().is_none() {
            return Err("the window has no scene to plant the Mods page in".to_string());
        }
        let page = GlassPage::plant(cx, parent, page_props());
        let active = cx.stores.ui.active_game;
        let mut mods_page = ModsPage {
            page,
            face: None,
            leaving: None,
            shown: active,
            wanted: active,
            query: String::new(),
            opening: None,
            watch: ToolsWatch::default(),
            loader_key: None,
            swap: Rc::new(RefCell::new(Swap::default())),
            swap_timer: None,
            dialogs: Dialogs::default(),
        };
        if let Some(facts) = mods_page.facts(cx) {
            let kind = face_kind(Some(&facts.status)).unwrap_or(FaceKind::OptIn);
            mods_page.face = Some(Face::plant(cx, mods_page.page.body, kind, &facts));
        }
        if already_loaded(cx.stores, active) {
            mods_page.swap.borrow_mut().swapped = true;
            let tools = cx.stores.mods.status.as_ref().is_some_and(|status| status.toolchain_installed);
            mods_page.loader_key = Some((active, tools, true));
        } else {
            mods_page.start_swap(cx);
        }
        mods_page.watch.follow(cx, active);
        mods_page.follow(cx);
        mods_page.ask_about_new(cx);
        Ok(mods_page)
    }

    // Starts a swap when the active game moved, lands a finished one, follows the tools and redraws.
    pub fn update(&mut self, cx: &mut Cx, changed: Changed) {
        if !changed.meets(ModsPage::reads()) {
            return;
        }
        if cx.stores.ui.active_game != self.wanted {
            self.start_swap(cx);
        }
        let landed = {
            let mut swap = self.swap.borrow_mut();
            std::mem::take(&mut swap.landed) && !std::mem::replace(&mut swap.swapped, true)
        };
        if landed {
            self.swap_to_wanted(cx);
        }
        self.watch.follow(cx, self.shown);
        self.follow(cx);
        self.draw(cx, changed);
    }

    // Handles timers, closing dialogs, the open dialog, then what the face asked for, redrawing when anything took it.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        if let Some(out) = self.dialogs.event(cx, event) {
            self.sheet_out(cx, out);
            self.ask_about_new(cx);
            return true;
        }
        if let Event::Timer(id) = event {
            if self.timer(cx, *id) {
                return true;
            }
        }
        let mut asks = Vec::new();
        let mut took = self.face.as_mut().is_some_and(|face| face.event(cx, event, &mut asks));
        took |= !asks.is_empty();
        for ask in asks {
            self.act(cx, ask);
        }
        if took {
            self.draw(cx, Changed::NONE);
        }
        took
    }

    // Drops the pending swap's answers and removes the dialogs, the faces and the page.
    pub fn remove(mut self, cx: &mut Cx) {
        self.swap.borrow_mut().token += 1;
        self.dialogs.remove(cx);
        if let Some(face) = self.face {
            face.remove(cx);
        }
        if let Some((_, face)) = self.leaving {
            face.remove(cx);
        }
        self.page.remove(cx);
    }

    // Gathers the redraw facts for the shown game.
    fn facts(&self, cx: &mut Cx) -> Option<Facts> {
        let failed = self.watch.failed.contains(&self.shown);
        let facts = Facts::of(cx, self.shown, failed, &self.query, Some(self.page.node))?;
        Some(Facts { opening: self.opening.clone(), ..facts })
    }

    // Shows the wanted game, clearing the profile search and closing a dialog that was for the old one.
    fn swap_to_wanted(&mut self, cx: &mut Cx) {
        if self.shown != self.wanted {
            self.query.clear();
            self.opening = None;
            self.dialogs.close(cx);
        }
        self.shown = self.wanted;
    }

    // Starts reading the active game in the background with a new token and the 2.5 s wait.
    fn start_swap(&mut self, cx: &mut Cx) {
        let id = cx.stores.ui.active_game;
        self.wanted = id;
        let token = {
            let mut swap = self.swap.borrow_mut();
            *swap = Swap { token: swap.token + 1, game: Some(id), ..Swap::default() };
            swap.token
        };
        self.swap_timer = Some(cx.timer(SWAP_WAIT));
        let swap = Rc::downgrade(&self.swap);
        store::prepare(cx, id, move |cx, _, held| prepared(cx, swap, token, id, held));
    }

    // Refreshes mods for the active game when needed, and reloads loader settings when the shown game changes.
    fn follow(&mut self, cx: &mut Cx) {
        let active = cx.stores.ui.active_game;
        let store = &cx.stores.mods;
        let elsewhere = store.loaded_game.as_deref().is_some_and(|loaded| loaded != active.as_str());
        if elsewhere && store.requested_game.as_deref() != Some(active.as_str()) {
            store::refresh(cx, active.as_str());
        }
        let store = &cx.stores.mods;
        let tools = store.status.as_ref().is_some_and(|status| status.toolchain_installed);
        let current = store.loaded_game.as_deref() == Some(self.shown.as_str());
        let key = (self.shown, tools, current);
        if self.loader_key == Some(key) {
            return;
        }
        self.loader_key = Some(key);
        match (current, tools) {
            (true, true) => store::reload_loader(cx, self.shown),
            (true, false) => store::set_loader(cx.stores, self.shown, Vec::new()),
            (false, _) => {}
        }
    }

    // Handles the swap wait, the face fade and the view's fade, telling whether the timer was the page's.
    fn timer(&mut self, cx: &mut Cx, id: u32) -> bool {
        if self.swap_timer == Some(id) {
            self.swap_timer = None;
            if !std::mem::replace(&mut self.swap.borrow_mut().swapped, true) {
                self.swap_to_wanted(cx);
                self.follow(cx);
                self.draw(cx, Changed::NONE);
            }
            return true;
        }
        if self.leaving.as_ref().is_some_and(|(timer, _)| *timer == id) {
            if let Some((_, face)) = self.leaving.take() {
                face.remove(cx);
            }
            if let Some(facts) = self.facts(cx) {
                let kind = face_kind(Some(&facts.status)).unwrap_or(FaceKind::OptIn);
                let face = Face::plant(cx, self.page.body, kind, &facts);
                if let Some(scene) = cx.scene() {
                    fade_in(scene, face.node(), FACE_FADE_MS);
                }
                self.face = Some(face);
            }
            return true;
        }
        let Some(facts) = self.facts(cx) else {
            return false;
        };
        self.face.as_mut().is_some_and(|face| face.timer(cx, id, &facts))
    }

    // Fades to the other face when mod support switched, else redraws the current one and the open dialog.
    fn draw(&mut self, cx: &mut Cx, changed: Changed) {
        self.page.set(cx, page_props());
        let facts = self.facts(cx);
        let wanted = face_kind(facts.as_ref().map(|facts| &facts.status));
        if wanted != Some(FaceKind::Mods) {
            self.dialogs.close(cx);
        }
        if let Some(out) = facts.as_ref().and_then(|facts| self.dialogs.set(cx, facts)) {
            self.sheet_out(cx, out);
        }
        if self.leaving.is_none() && wanted != self.face.as_ref().map(Face::kind) {
            match self.face.take() {
                Some(face) => {
                    if let Some(scene) = cx.scene() {
                        scene.animate(face.node(), &[(Property::Opacity, 0.0)], fade(FACE_FADE_MS));
                    }
                    let timer = cx.timer(Duration::from_millis(u64::from(FACE_FADE_MS)));
                    self.leaving = Some((timer, face));
                }
                None => {
                    if let (Some(kind), Some(facts)) = (wanted, facts.as_ref()) {
                        let face = Face::plant(cx, self.page.body, kind, facts);
                        if let Some(scene) = cx.scene() {
                            fade_in(scene, face.node(), FACE_FADE_MS);
                        }
                        self.face = Some(face);
                    }
                }
            }
            return;
        }
        if let (Some(face), Some(facts)) = (self.face.as_mut(), facts.as_ref()) {
            face.set(cx, facts, changed);
        }
        self.ask_about_new(cx);
    }

    // Asks which profiles new mods go in, once the Library shows them and nothing else is open or running.
    fn ask_about_new(&mut self, cx: &mut Cx) {
        let id = self.shown;
        let (mods, profiles) = (&cx.stores.mods, &cx.stores.profiles);
        let free = !self.dialogs.showing() && cx.stores.modal.modal.is_none() && profiles.applying.is_none();
        if !free || mods.new_mods().is_empty() || active_install_for(&mods.installing, id.as_str()).is_some() {
            return;
        }
        let settled = self.shown == self.wanted && profiles.loaded_game.as_deref() == Some(id.as_str());
        let library = self.leaving.is_none() && matches!(self.face, Some(Face::Mods(_)));
        if !settled || !library || work(cx, id).busy {
            return;
        }
        let shows = |facts: &Facts| facts.current && facts.profile.is_some() && facts.tab == ModsTab::Installed;
        if let Some(facts) = self.facts(cx).filter(shows) {
            self.dialogs.open(cx, Which::Place, &facts);
        }
    }

    // Opens a dialog for the shown game, closing any other one first.
    fn open_sheet(&mut self, cx: &mut Cx, which: Which) {
        if let Some(facts) = self.facts(cx) {
            self.dialogs.open(cx, which, &facts);
        }
    }

    // Carries out what the open dialog asked for once it has closed.
    fn sheet_out(&mut self, cx: &mut Cx, out: SheetOut) {
        let id = self.shown;
        match out {
            SheetOut::Took | SheetOut::Close | SheetOut::Changed(_) => {}
            SheetOut::Browse => {
                self.query.clear();
                store::set_mods_tab(cx.stores, ModsTab::Browse);
            }
            SheetOut::Create(name) => create_new(cx, id, name),
            SheetOut::Place(mods, profiles) => place_new(cx, id, mods, &profiles),
            SheetOut::Folder(reset) => {
                let status = cx.stores.mods.status.clone().unwrap_or_default();
                confirm_folder(cx, reset, &status);
            }
        }
    }

    // Carries out one ask against the shown game.
    fn act(&mut self, cx: &mut Cx, ask: Ask) {
        let id = self.shown;
        match ask {
            Ask::TurnOn => enable_master(cx),
            Ask::UseMods(on) => {
                self.watch.pressed(id);
                set_game_mods_enabled(cx, id, on, move |cx, _, _| store::refresh_if_current(cx, id.as_str()));
            }
            Ask::RetryTools => {
                self.watch.pressed(id);
                set_game_mods_enabled(cx, id, true, move |cx, _, _| store::refresh_if_current(cx, id.as_str()));
            }
            Ask::Rescan => rescan(cx, id),
            Ask::OpenFolder => open_mods_folder(cx, id),
            Ask::Open(which) => self.open_sheet(cx, which),
            Ask::Tab(tab) => {
                self.query.clear();
                self.opening = None;
                store::set_mods_tab(cx.stores, tab);
            }
            Ask::Query(query) => self.query = query,
            Ask::Sort(sort) => store::set(cx, SORT_SETTING, crate::views::ipc::SettingValue::Text(sort)),
            Ask::PickProfile(profile_id) => pick_profile(cx, id, profile_id),
            Ask::DeleteProfile(profile_id) => delete_profile(cx, id, profile_id),
            Ask::Part(PartOut::Took) => {}
            Ask::Part(PartOut::Browse) => {
                self.query.clear();
                store::set_mods_tab(cx.stores, ModsTab::Browse);
            }
            Ask::Part(PartOut::RabbitFx) => {
                self.query.clear();
                let page = cx.stores.mods.status.as_ref().and_then(|status| status.rabbitfx_page);
                self.opening = page.map(|page| (page, "RabbitFX".to_string(), None));
                store::set_mods_tab(cx.stores, ModsTab::Browse);
            }
            Ask::Part(PartOut::Page(page)) => {
                self.query.clear();
                self.opening = Some(page);
                store::set_mods_tab(cx.stores, ModsTab::Browse);
            }
            Ask::Part(PartOut::Opened) => self.opening = None,
            Ask::Part(PartOut::AddMod) => self.open_sheet(cx, Which::Add),
        }
    }
}

// Turns mod support on, refreshes the active game's mods and pushes a success notice.
fn enable_master(cx: &mut Cx) {
    set_config_value(cx, "behavior.modsEnabled", json!(true), |cx, _, saved| {
        if !saved {
            return;
        }
        store::edit(cx, |store| store.master_enabled = true);
        let active = cx.stores.ui.active_game;
        store::refresh_if_current(cx, active.as_str());
        let notice = Notice::new(NotifType::Success, t("mods.page.off.enabledTitle"), t("mods.page.off.enabledText"));
        push_notice(cx, notice);
    });
}

// ------------ Profile Calls ------------
// Picking a profile applies it; deleting the active one applies the one the backend chose instead; a new profile
// starts empty and is applied at once. Only failures to switch a mod are worth a notice when picking.

// Applies the picked profile, saying only when some mods could not be switched.
pub(super) fn pick_profile(cx: &mut Cx, id: GameId, profile_id: String) {
    if cx.stores.profiles.active_id == profile_id {
        return;
    }
    apply_profile(cx, id, &profile_id, move |cx, _, result| {
        store::refresh_if_current(cx, id.as_str());
        if let Some(failed) = result.as_ref().and_then(apply_failures) {
            push_notice(cx, Notice::new(NotifType::Warning, t("mods.notice.someFailed"), failed));
        }
    });
}

// Deletes a profile, then applies the profile now in use when the deleted one was active.
pub(super) fn delete_profile(cx: &mut Cx, id: GameId, profile_id: String) {
    let profiles = &cx.stores.profiles;
    let was_active = profiles.active_id == profile_id;
    let name = profiles.profiles.iter().find(|p| p.id == profile_id).map(|p| p.name.clone()).unwrap_or_default();
    delete_mod_profile(cx, id, &profile_id, move |cx, _, ok| {
        if !ok {
            return;
        }
        store::prepare_profiles(cx, id, move |cx, _, prepared| {
            store::commit_profiles(cx, prepared);
            let profiles = &cx.stores.profiles;
            let now = profiles.profiles.iter().find(|p| p.id == profiles.active_id).cloned();
            let title = tv("mods.notice.deleted", &[("name", Arg::Text(name))]);
            let text = match now.as_ref().filter(|_| was_active) {
                Some(now) => tv("mods.notice.nowInUse", &[("name", Arg::Text(now.name.clone()))]),
                None => String::new(),
            };
            push_notice(cx, Notice::new(NotifType::Info, title, text));
            if let Some(now) = now.filter(|_| was_active) {
                apply_profile(cx, id, &now.id, move |cx, _, _| store::refresh_if_current(cx, id.as_str()));
            }
        });
    });
}

// Creates an empty profile and applies it, so every mod switches off until some are added.
pub(super) fn create_new(cx: &mut Cx, id: GameId, name: String) {
    store::create_profile(cx, id, &name, move |cx, _, created| {
        let Some(created) = created else {
            return;
        };
        let title = tv("mods.notice.created", &[("name", Arg::Text(created.name.clone()))]);
        push_notice(cx, Notice::new(NotifType::Success, title, String::new()));
        apply_profile(cx, id, &created.id, move |cx, _, _| store::refresh_if_current(cx, id.as_str()));
    });
}

// Reads the mods and profiles again, checks GameBanana for updates and says how many mods it found.
fn rescan(cx: &mut Cx<'_>, id: GameId) {
    let left = Rc::new(Cell::new(2u8));
    let done = move |cx: &mut Cx<'_>, left: &Cell<u8>| {
        left.set(left.get().saturating_sub(1));
        if left.get() > 0 {
            return;
        }
        let text = tv("mods.notice.found", &count(cx.stores.mods.mods.len()));
        push_notice(cx, Notice::new(NotifType::Info, t("mods.notice.refreshed"), text));
        if cx.stores.mods.mods.iter().any(|m| m.source.kind == ModSourceKind::Gamebanana) {
            store::check_updates(cx, id.as_str(), true, |_, _, _| {});
        }
    };
    let profiles = Rc::clone(&left);
    store::prepare_profiles(cx, id, move |cx, _, prepared| {
        store::commit_profiles(cx, prepared);
        done(cx, &profiles);
    });
    store::prepare(cx, id, move |cx, _, prepared| {
        store::commit(cx, prepared);
        done(cx, &left);
    });
}

// ------------ The Faces ------------
// Off: the first-time screen. On: the game strip, the game card, the bar and the view under it.

struct ModsFace {
    node: NodeId,
    strip: GameStrip,
    card: GameCard,
    bar_slot: NodeId,
    bar: Option<Toolbar>,
    view_slot: NodeId,
    view: Option<ViewSwitch>,
}

enum Face {
    OptIn(ModsOptIn),
    Mods(Box<ModsFace>),
}

// Returns the mod-capable games with their loaders for the opt-in panel.
fn opt_in_games(status: &ModsStatus) -> Vec<OptInGame> {
    let row = |found: &ModSupportedGame| {
        found.id.parse::<GameId>().ok().map(|id| OptInGame { id, variant: found.variant.clone() })
    };
    status.supported_games.iter().filter_map(row).collect()
}

impl ModsFace {
    // Plants the mods face: the strip, the card and the slots for the bar and the view.
    fn plant(cx: &mut Cx, parent: NodeId, facts: &Facts) -> ModsFace {
        let node = column(cx, parent, Style { gap: (0.0, 18.0), ..flow() });
        let strip = GameStrip::plant(cx, node);
        let card = GameCard::plant(cx, node, facts);
        let bar_slot = column(cx, node, flow());
        let view_slot = column(cx, node, flow());
        let mut face = ModsFace { node, strip, card, bar_slot, bar: None, view_slot, view: None };
        face.set(cx, facts, Changed::NONE);
        face
    }

    // Redraws the face, showing the bar and the view only while the game supports mods.
    fn set(&mut self, cx: &mut Cx, facts: &Facts, changed: Changed) {
        self.strip.set(cx, &facts.status);
        self.card.set(cx, facts);
        match (facts.status.supports_mods, self.bar.as_mut()) {
            (true, Some(bar)) => bar.set(cx, facts),
            (true, None) => self.bar = Some(Toolbar::plant(cx, self.bar_slot, facts)),
            (false, _) => {
                if let Some(bar) = self.bar.take() {
                    bar.remove(cx);
                }
            }
        }
        match (facts.status.supports_mods, self.view.as_mut()) {
            (true, Some(view)) => view.set(cx, facts, changed),
            (true, None) => self.view = Some(ViewSwitch::plant(cx, self.view_slot, facts)),
            (false, _) => {
                if let Some(view) = self.view.take() {
                    view.remove(cx);
                }
            }
        }
    }

    // Passes the event to every part of the face, collecting asks and telling whether one took it.
    fn event(&mut self, cx: &mut Cx, event: &Event, asks: &mut Vec<Ask>) -> bool {
        let mut took = self.strip.event(cx, event);
        took |= self.card.event(cx, event, asks);
        if let Some(bar) = self.bar.as_mut() {
            took |= bar.event(cx, event, asks);
        }
        if let Some(view) = self.view.as_mut() {
            took |= view.event(cx, event, asks);
        }
        took
    }

    // Removes every part of the face and the face itself.
    fn remove(self, cx: &mut Cx) {
        self.strip.remove(cx);
        self.card.remove(cx);
        if let Some(bar) = self.bar {
            bar.remove(cx);
        }
        if let Some(view) = self.view {
            view.remove(cx);
        }
        cx.drop_node(self.node);
    }
}

impl Face {
    // Plants the opt-in or mods face.
    fn plant(cx: &mut Cx, parent: NodeId, kind: FaceKind, facts: &Facts) -> Face {
        match kind {
            FaceKind::OptIn => Face::OptIn(ModsOptIn::plant(cx, parent, opt_in_games(&facts.status))),
            FaceKind::Mods => Face::Mods(Box::new(ModsFace::plant(cx, parent, facts))),
        }
    }

    // Returns which face this is.
    fn kind(&self) -> FaceKind {
        match self {
            Face::OptIn(_) => FaceKind::OptIn,
            Face::Mods(_) => FaceKind::Mods,
        }
    }

    // Returns the face's root node.
    fn node(&self) -> NodeId {
        match self {
            Face::OptIn(face) => face.node,
            Face::Mods(face) => face.node,
        }
    }

    // Redraws the face, relabelling the opt-in panel only when the language changed.
    fn set(&mut self, cx: &mut Cx, facts: &Facts, changed: Changed) {
        match self {
            Face::OptIn(face) => {
                face.set(cx, opt_in_games(&facts.status), changed.meets(Changed::LANGUAGE));
            }
            Face::Mods(face) => face.set(cx, facts, changed),
        }
    }

    // Passes the event to the face, turning the opt-in button's press into the turn-on ask.
    fn event(&mut self, cx: &mut Cx, event: &Event, asks: &mut Vec<Ask>) -> bool {
        match self {
            Face::OptIn(face) => match face.event(cx, event) {
                Some(OptInOut::TurnOn) => {
                    asks.push(Ask::TurnOn);
                    true
                }
                Some(OptInOut::Took) => true,
                None => false,
            },
            Face::Mods(face) => face.event(cx, event, asks),
        }
    }

    // Passes a timer to the view of the mods face, telling whether it was its own.
    fn timer(&mut self, cx: &mut Cx, id: u32, facts: &Facts) -> bool {
        match self {
            Face::Mods(face) => face.view.as_mut().is_some_and(|view| view.timer(cx, id, facts)),
            Face::OptIn(_) => false,
        }
    }

    // Removes the face from the scene.
    fn remove(self, cx: &mut Cx) {
        match self {
            Face::OptIn(face) => face.remove(cx),
            Face::Mods(face) => face.remove(cx),
        }
    }
}

// ------------ Game Strip ------------
// One chip per game with mod support: its icon and short name. The active game's chip is pressed in; a press makes
// that game active. An icon that fails to load falls back to the built-in one.

struct StripChip {
    id: GameId,
    node: NodeId,
    icon: NodeId,
    words: NodeId,
    wanted: Option<Source>,
    fell: bool,
    hovered: bool,
    drawn: Option<(bool, bool)>,
}

pub struct GameStrip {
    node: NodeId,
    chips: Vec<StripChip>,
}

// Returns the game's short name, or its full name when it has none.
fn short_name(id: GameId) -> &'static str {
    let shown = game(id);
    if shown.short.is_empty() {
        shown.name
    } else {
        shown.short
    }
}

impl StripChip {
    // Plants a chip with the game's icon and short name.
    fn plant(cx: &mut Cx, parent: NodeId, id: GameId, wanted: Option<Source>) -> Option<StripChip> {
        let scene = cx.scene()?;
        let style = Style {
            size: (Dim::Auto, Dim::Px(34.0)),
            padding: Edges { top: 0.0, right: 11.0, bottom: 0.0, left: 8.0 },
            align: Align::Center,
            gap: (8.0, 0.0),
            shrink: 0.0,
            ..flow()
        };
        let node = scene.add(parent, Content::Box(chip_looks(false).0));
        scene.set_style(node, style);
        let lead = wanted.clone().map_or(Content::Group, |source| Content::Image(game_look(source)));
        let icon = scene.add(node, lead);
        scene.set_style(icon, Style { size: (Dim::Px(20.0), Dim::Px(20.0)), shrink: 0.0, ..flow() });
        scene.set_input(icon, Input { hit: Hit::None, ..Input::default() });
        let words = scene.add(node, plain_text());
        scene.set_style(words, flow());
        Some(StripChip { id, node, icon, words, wanted, fell: false, hovered: false, drawn: None })
    }

    // Dresses the chip for whether it is picked and whether the game's mods are on.
    fn dress(&mut self, scene: &mut Scene, active: bool, on: bool) {
        if self.drawn != Some((active, on)) {
            let (rest, hover) = chip_looks(active);
            scene.set_content(self.node, Content::Box(rest.clone()));
            scene.set_states(self.node, lit(&rest, hover, None));
            scene.set_input(self.node, pressable(Focus::Stop, false));
            let name = game(self.id).name.to_string();
            let key = if on { "mods.strip.on" } else { "mods.strip.off" };
            let aria = tv(key, &[("game", Arg::Text(name))]);
            scene.set_access(self.node, Access { checked: Some(active), ..Access::new(Role::Button, &aria) });
            self.drawn = Some((active, on));
        }
        self.shade(scene);
    }

    // Draws the chip's name in the ink for its state and hover.
    fn shade(&self, scene: &mut Scene) {
        let active = self.drawn.is_some_and(|(active, _)| active);
        let ink = chip_ink(active);
        let look = label(short_name(self.id), super::sans(13.0, 500), ink.drawn(self.hovered));
        scene.set_content(self.words, Content::Text(look));
        ink_to(scene, self.words, ink, self.hovered);
    }
}

impl GameStrip {
    // Plants the empty strip; its chips come with the first status.
    fn plant(cx: &mut Cx, parent: NodeId) -> GameStrip {
        let node = put(cx, parent, Content::Group, Style { wrap: true, gap: (8.0, 8.0), ..flow() });
        if let Some(scene) = cx.scene() {
            scene.set_access(node, Access::new(Role::Group, &t("mods.strip.label")));
        }
        GameStrip { node, chips: Vec::new() }
    }

    // Plants the chips again when the games or their icons changed, then dresses each one.
    fn set(&mut self, cx: &mut Cx, status: &ModsStatus) {
        let games: Vec<(GameId, bool)> = status
            .supported_games
            .iter()
            .filter_map(|row| row.id.parse::<GameId>().ok().map(|id| (id, row.enabled)))
            .collect();
        let wanted: Vec<(GameId, Option<Source>)> =
            games.iter().map(|(id, _)| (*id, icon_src_for(*id, &cx.stores.customization.game_icons))).collect();
        let kept: Vec<(GameId, Option<Source>)> =
            self.chips.iter().map(|chip| (chip.id, chip.wanted.clone())).collect();
        if kept != wanted {
            if let Some(scene) = cx.scene() {
                for chip in self.chips.drain(..) {
                    scene.remove(chip.node);
                }
            }
            for (id, source) in wanted {
                if let Some(chip) = StripChip::plant(cx, self.node, id, source) {
                    self.chips.push(chip);
                }
            }
        }
        let active = cx.stores.ui.active_game;
        let Some(scene) = cx.scene() else {
            return;
        };
        for (chip, (_, on)) in self.chips.iter_mut().zip(&games) {
            chip.dress(scene, chip.id == active, *on);
        }
    }

    // Follows hover, swaps a failed icon for the built-in one and makes a pressed game active.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        if let Event::Hover { node, on } = event {
            if let Some(chip) = self.chips.iter_mut().find(|chip| chip.node == *node) {
                chip.hovered = *on;
                if let Some(scene) = cx.scene() {
                    chip.shade(scene);
                }
            }
            return false;
        }
        if let Event::Image { node, ok: false } = event {
            for chip in self.chips.iter_mut().filter(|chip| chip.icon == *node && !chip.fell) {
                chip.fell = true;
                let fallback = icon_fallback(chip.id).filter(|fallback| chip.wanted.as_ref() != Some(fallback));
                if let (Some(source), Some(scene)) = (fallback, cx.scene()) {
                    scene.set_content(chip.icon, Content::Image(game_look(source)));
                }
            }
            return false;
        }
        let Some(id) = self.chips.iter().find(|chip| activated(cx, chip.node, event)).map(|chip| chip.id) else {
            return false;
        };
        if id != cx.stores.ui.active_game {
            store::set_active_game(cx, id);
        }
        true
    }

    // Removes the strip with its chips.
    fn remove(self, cx: &mut Cx) {
        cx.drop_node(self.node);
    }
}

// ------------ Game Card ------------
// The game's icon, name and one status line, with the More menu and the switch that turns its mods on; Try again
// shows when its tools could not be fetched. The frame rate row sits under it for a game that has one.

const MORE_ITEMS: usize = 3;

struct CardIcon {
    node: NodeId,
    game: GameId,
    wanted: Source,
    fell: bool,
}

pub struct GameCard {
    group: GroupBox,
    left: NodeId,
    icon: Option<CardIcon>,
    name: NodeId,
    status: NodeId,
    controls: NodeId,
    retry: Option<ActionButton>,
    more: IconButton,
    menu: Option<crate::views::menus::PopoverMenu>,
    toggle: Toggle,
    fps_slot: NodeId,
    fps: Option<FpsRow>,
}

// Resolves the selected game's artwork without requesting images for suspended games.
fn card_icon_source(id: GameId, icons: &HashMap<GameId, crate::views::ipc::MediaSlice>) -> Option<Source> {
    if crate::views::data::mods_suspended(id) {
        return None;
    }
    icon_src_for(id, icons)
}

// Gives both custom and built-in card icons the same rounded crop.
fn card_icon(source: Source) -> Content {
    Content::Image(ImageLook { fit: Fit::Cover, radius: Corners::all(RADIUS_UI), ..ImageLook::of(source) })
}

// Returns the More button's props: a 32 px row of dots.
fn more_props(name: &str) -> IconButtonProps {
    let look = IconLook { side: 32.0, ink: Ink { rest: white(0.85), hover: white(1.0) }, ..IconLook::default() };
    let aria = Some(tv("mods.card.more", &[("game", Arg::Text(name.to_string()))]));
    let icon = Some(Icon { shape: MORE_HORIZONTAL, size: 16.0, spin: false });
    IconButtonProps { label: t("mods.card.moreTip"), aria, icon, look, ..IconButtonProps::default() }
}

// Returns the More menu's items: refresh, open the mods folder and the Advanced dialog.
fn more_items() -> Vec<MenuItem> {
    let item = |key: &str, shape: &'static [&'static str]| MenuItem {
        label: t(key),
        icon: Some(Icon { shape, size: 15.0, spin: false }),
        ..MenuItem::default()
    };
    vec![
        item("mods.card.refresh", REFRESH_CW),
        item("mods.card.openFolder", FOLDER_OPEN),
        item("mods.card.advanced", SLIDERS_HORIZONTAL),
    ]
}

impl GameCard {
    // Plants the card with its icon, words, controls and the slot for the frame rate row.
    fn plant(cx: &mut Cx, parent: NodeId, facts: &Facts) -> GameCard {
        let group = GroupBox::plant(cx, parent, BoxProps::default());
        let top = put(
            cx,
            group.node,
            Content::Group,
            Style {
                align: Align::Center,
                justify: Align::Between,
                gap: (16.0, 0.0),
                padding: pad(20.0, 16.0),
                ..flow()
            },
        );
        let left = put(cx, top, Content::Group, Style { align: Align::Center, gap: (14.0, 0.0), ..shrinking(1.0) });
        let words = column(cx, left, shrinking(1.0));
        let name = put(cx, words, plain_text(), shrinking(0.0));
        let status = put(cx, words, plain_text(), shrinking(0.0));
        let controls =
            put(cx, top, Content::Group, Style { align: Align::Center, gap: (10.0, 0.0), shrink: 0.0, ..flow() });
        let more = IconButton::plant(cx, controls, more_props(facts.name));
        let toggle = Toggle::plant(cx, controls, ToggleProps::default());
        let fps_slot = column(cx, group.node, flow());
        let mut card = GameCard {
            group,
            left,
            icon: None,
            name,
            status,
            controls,
            retry: None,
            more,
            menu: None,
            toggle,
            fps_slot,
            fps: None,
        };
        card.set(cx, facts);
        card
    }

    // Inserts a real image before the words, replacing its node so late failures belong only to the old image.
    fn set_icon(&mut self, cx: &mut Cx, id: GameId) {
        let wanted = card_icon_source(id, &cx.stores.customization.game_icons);
        if self.icon.as_ref().is_some_and(|icon| icon.game == id && Some(&icon.wanted) == wanted.as_ref()) {
            return;
        }
        let Some(scene) = cx.scene() else {
            return;
        };
        if let Some(old) = self.icon.take() {
            scene.remove(old.node);
        }
        if let Some(wanted) = wanted {
            let node = scene.insert(self.left, 0, card_icon(wanted.clone()));
            let square = Style { size: (Dim::Px(44.0), Dim::Px(44.0)), shrink: 0.0, ..flow() };
            scene.set_style(node, square);
            self.icon = Some(CardIcon { node, game: id, wanted, fell: false });
        }
    }

    // Redraws the icon, words, controls and frame rate row for the shown game.
    fn set(&mut self, cx: &mut Cx, facts: &Facts) {
        self.set_icon(cx, facts.shown);
        write(cx, self.name, line_look(facts.name, 15.0, 600, white(1.0)));
        let line = if facts.status.supports_mods {
            status_line(&facts.status, facts.tools, facts.counts, facts.running)
        } else {
            t("mods.page.unsupported.noLoader")
        };
        let mut look = wrapped_look(&line, 12.5, 400, white(0.55));
        look.tabular = true;
        write(cx, self.status, look);
        let supported = facts.status.supports_mods;
        show_node(
            cx,
            self.controls,
            Style { align: Align::Center, gap: (10.0, 0.0), shrink: 0.0, ..flow() },
            supported,
        );
        let failed = supported && facts.status.game_enabled && facts.tools == ToolsState::Failed;
        match (failed, self.retry.as_mut()) {
            (true, Some(_)) => {}
            (true, None) => {
                let props = ButtonProps { label: t("common.tryAgain"), size: Size::Sm, ..ButtonProps::default() };
                let button = ActionButton::plant(cx, self.controls, props);
                if let Some(scene) = cx.scene() {
                    scene.reorder(button.node, 0);
                }
                self.retry = Some(button);
            }
            (false, _) => {
                if let Some(button) = self.retry.take() {
                    button.remove(cx);
                }
            }
        }
        self.more.set(cx, more_props(facts.name));
        let aria = tv("mods.page.setup.useMods", &facts.game_var());
        let toggle = ToggleProps {
            checked: facts.status.game_enabled,
            disabled: !facts.current,
            aria: Some(aria),
            compact: false,
        };
        self.toggle.set(cx, toggle);
        let wanted = (supported && game(facts.shown).fps_unlock).then_some(facts.shown);
        match self.fps.as_mut() {
            Some(row) if Some(row.id) == wanted => row.update(cx),
            _ => {
                if let Some(old) = self.fps.take() {
                    old.remove(cx);
                }
                self.fps = wanted.map(|id| FpsRow::plant(cx, self.fps_slot, id, false));
            }
        }
    }

    // Collects the switch, Try again, the More menu's picks and the frame rate row's changes.
    fn event(&mut self, cx: &mut Cx, event: &Event, asks: &mut Vec<Ask>) -> bool {
        if let Event::Image { node, ok: false } = event {
            if let Some(icon) = self.icon.as_mut().filter(|icon| icon.node == *node && !icon.fell) {
                icon.fell = true;
                let fallback = icon_fallback(icon.game).filter(|src| src != &icon.wanted);
                if let (Some(source), Some(scene)) = (fallback, cx.scene()) {
                    scene.set_content(icon.node, card_icon(source));
                }
                return true;
            }
        }
        if let Some(menu) = self.menu.as_mut() {
            match menu.event(cx, event) {
                Some(crate::views::menus::MenuOut::Picked(at)) => {
                    // An open dialog takes every event, so a menu still folding away under it would stay as a sliver.
                    if at >= 2 {
                        if let Some(menu) = self.menu.take() {
                            menu.remove(cx);
                        }
                    }
                    asks.push(match at {
                        0 => Ask::Rescan,
                        1 => Ask::OpenFolder,
                        _ => Ask::Open(Which::Advanced),
                    });
                    return true;
                }
                Some(crate::views::menus::MenuOut::Gone) => {
                    if let Some(menu) = self.menu.take() {
                        menu.remove(cx);
                    }
                    return true;
                }
                Some(crate::views::menus::MenuOut::Closed) => return true,
                None => {}
            }
        }
        if let Some(on) = self.toggle.event(cx, event) {
            asks.push(Ask::UseMods(on));
            return true;
        }
        if self.retry.as_mut().is_some_and(|button| button.event(cx, event).is_some()) {
            asks.push(Ask::RetryTools);
            return true;
        }
        if self.more.event(cx, event).is_some() && self.menu.is_none() {
            let props = crate::views::menus::MenuProps {
                anchor: self.more.node,
                width: 230.0,
                estimated_height: 40.0 * MORE_ITEMS as f32 + 12.0,
                items: more_items(),
            };
            self.menu = crate::views::menus::PopoverMenu::open(cx, props);
            return true;
        }
        self.fps.as_mut().is_some_and(|row| row.event(cx, event))
    }

    // Removes the card with its menu and frame rate row.
    fn remove(self, cx: &mut Cx) {
        if let Some(menu) = self.menu {
            menu.remove(cx);
        }
        if let Some(row) = self.fps {
            row.remove(cx);
        }
        self.more.remove(cx);
        self.group.remove(cx);
    }
}

// ------------ Frame Rate Row ------------
// A switch for every game with an unlock; while on, a helper-unlocked game adds its cap and tabbed-out cap Selects.
// The last answer shows until a fresh one is in; no unlock hides the row. The drawer boxes it and says "next start".

#[derive(Default)]
struct Inbox {
    fetched: Option<FpsUnlock>,
    applies: Option<bool>,
}

pub struct FpsRow {
    node: NodeId,
    card: SettingCard,
    toggle: Toggle,
    fold: Fold,
    cap_label: NodeId,
    cap: Select,
    tabbed_label: NodeId,
    tabbed: Select,
    failure_slot: NodeId,
    failure: Option<NodeId>,
    next_slot: NodeId,
    next: Option<NodeId>,
    id: GameId,
    loaded: Option<FpsUnlock>,
    inbox: Rc<RefCell<Inbox>>,
    heard: Option<FpsUnlockStatus>,
    running: bool,
    drawn: bool,
    drawer: bool,
}

// Returns the row's style, taking no room when hidden and keeping the box's hairline room in the drawer.
fn fps_style(hidden: bool, drawer: bool) -> Style {
    let display = if hidden { Display::None } else { Display::Flex };
    let padding = Edges::all(if drawer { 1.0 } else { 0.0 });
    Style { display, direction: Direction::Column, padding, ..flow() }
}

// Plants a labelled spot for one Select in the nested row, returning the label node and the spot.
fn select_spot(cx: &mut Cx, parent: NodeId) -> (NodeId, NodeId) {
    let spot = put(cx, parent, Content::Group, Style { align: Align::Center, gap: (12.0, 0.0), ..flow() });
    let words = put(cx, spot, plain_text(), flow());
    (words, spot)
}

impl FpsRow {
    // Plants a game's frame rate row, under a hairline on the page or boxed in the drawer, and asks for its config.
    pub(super) fn plant(cx: &mut Cx, parent: NodeId, id: GameId, drawer: bool) -> FpsRow {
        let node = if drawer {
            GroupBox::plant(cx, parent, BoxProps::default()).node
        } else {
            let node = column(cx, parent, flow());
            divider(cx, node);
            node
        };
        let card = SettingCard::plant(cx, node, CardProps::default());
        let toggle = Toggle::plant(cx, card.control, ToggleProps::default());
        let fold = match cx.scene() {
            Some(scene) => Fold::plant(scene, node),
            None => Fold::empty(node),
        };
        let inner = put(
            cx,
            fold.body,
            Content::Box(plate(white(0.03), None, 0.0)),
            Style { direction: Direction::Column, ..flow() },
        );
        divider(cx, inner);
        let selects = put(
            cx,
            inner,
            Content::Group,
            Style {
                wrap: true,
                align: Align::Center,
                gap: (28.0, 12.0),
                padding: Edges { top: 12.0, right: 20.0, bottom: 14.0, left: 68.0 },
                ..flow()
            },
        );
        let (cap_label, cap_spot) = select_spot(cx, selects);
        let cap = Select::plant(cx, cap_spot, SelectProps::default());
        let (tabbed_label, tabbed_spot) = select_spot(cx, selects);
        let tabbed = Select::plant(cx, tabbed_spot, SelectProps::default());
        let failure_slot = column(cx, node, flow());
        let next_slot = column(cx, node, flow());
        let heard = cx.stores.games.fps_unlock.get(&id).cloned();
        let running = cx.stores.games.running.contains(&id);
        let mut row = FpsRow {
            node,
            card,
            toggle,
            fold,
            cap_label,
            cap,
            tabbed_label,
            tabbed,
            failure_slot,
            failure: None,
            next_slot,
            next: None,
            id,
            loaded: None,
            inbox: Rc::new(RefCell::new(Inbox::default())),
            heard,
            running,
            drawn: false,
            drawer,
        };
        row.fetch(cx);
        row.draw(cx);
        row
    }

    // Takes in fetched answers, live status and a game stop, then redraws.
    pub(super) fn update(&mut self, cx: &mut Cx) {
        let inbox = std::mem::take(&mut *self.inbox.borrow_mut());
        if let Some(fetched) = inbox.fetched {
            self.loaded = Some(fetched);
        }
        if let Some(applies) = inbox.applies {
            self.change(cx, |config| FpsUnlock { applies_next_launch: applies, ..config });
        }
        let status = cx.stores.games.fps_unlock.get(&self.id).cloned();
        if status != self.heard {
            self.heard = status.clone();
            if let Some(status) = status {
                self.change(cx, |config| heard(config, &status));
            }
        }
        let running = cx.stores.games.running.contains(&self.id);
        if self.running && !running {
            self.change(cx, |config| FpsUnlock { applies_next_launch: false, ..config });
        }
        self.running = running;
        self.draw(cx);
    }

    // Saves switch and Select changes, telling whether it took the event.
    pub(super) fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        let mut took = self.fold.event(cx, event).is_some();
        if let Some(on) = self.toggle.event(cx, event) {
            self.save(cx, FpsUnlockPatch { enabled: Some(on), ..FpsUnlockPatch::default() });
            took = true;
        }
        if let Some(value) = self.cap.event(cx, event) {
            if let Ok(fps) = value.parse::<f64>() {
                self.set_target(cx, fps);
            }
            took = true;
        }
        if let Some(value) = self.tabbed.event(cx, event) {
            if let Some(patch) = tabbed_patch(&value) {
                self.save(cx, patch);
            }
            took = true;
        }
        took
    }

    // Removes the row and its controls from the scene.
    pub(super) fn remove(mut self, cx: &mut Cx) {
        self.fold.stop(cx);
        self.cap.remove(cx);
        self.tabbed.remove(cx);
        self.toggle.remove(cx);
        self.card.remove(cx);
        cx.drop_node(self.node);
    }

    // Returns the config to show, the fresh one or else the last remembered answer.
    fn shown(&self, cx: &mut Cx) -> Option<FpsUnlock> {
        self.loaded.clone().or_else(|| recall_typed::<FpsUnlock>(cx.ui, &reads::fps_unlock(self.id)).cloned())
    }

    // Changes the shown config, doing nothing until one is known.
    fn change(&mut self, cx: &mut Cx, change: impl FnOnce(FpsUnlock) -> FpsUnlock) {
        if let Some(base) = self.shown(cx) {
            self.loaded = Some(change(base));
        }
    }

    // Asks for the game's config and posts the answer to the row's inbox.
    fn fetch(&self, cx: &mut Cx) {
        let inbox = Rc::downgrade(&self.inbox);
        fetch_typed::<FpsUnlock>(cx, &reads::fps_unlock(self.id), move |cx, _, answer| {
            if let (Some(inbox), Some(answer)) = (Weak::upgrade(&inbox), answer) {
                inbox.borrow_mut().fetched = Some(answer);
                cx.stores.changed.insert(Changed::FPS);
            }
        });
    }

    // Shows a change at once, remembers it and sends it, taking the next-launch reply later.
    fn save(&mut self, cx: &mut Cx, patch: FpsUnlockPatch) {
        let shown = self.shown(cx);
        self.change(cx, |config| patched(config, &patch));
        if let Some(shown) = shown {
            remember_answer(cx.ui, &reads::fps_unlock(self.id), patched(shown, &patch));
        }
        let inbox = Rc::downgrade(&self.inbox);
        set_fps_unlock(cx, self.id, &patch, move |cx, _, applies| {
            if let (Some(inbox), Some(applies)) = (Weak::upgrade(&inbox), applies) {
                inbox.borrow_mut().applies = Some(applies);
                cx.stores.changed.insert(Changed::FPS);
            }
        });
        self.draw(cx);
    }

    // Saves a new target frame rate when it differs from the current one.
    fn set_target(&mut self, cx: &mut Cx, value: f64) {
        let clamped = clamped_target(value);
        let config = self.shown(cx).filter(|config| config.supported);
        if config.is_some_and(|config| config.target_fps != clamped) {
            self.save(cx, FpsUnlockPatch { target_fps: Some(clamped), ..FpsUnlockPatch::default() });
        }
    }

    // Draws the switch, the Selects and the notes from the shown config.
    fn draw(&mut self, cx: &mut Cx) {
        let shown = self.shown(cx);
        let ready = shown.is_some();
        let config = shown.filter(|config| config.supported);
        let enabled = config.as_ref().is_some_and(|config| config.enabled);
        let name = game(self.id).name;
        if let Some(scene) = cx.scene() {
            scene.set_style(self.node, fps_style(ready && config.is_none(), self.drawer));
        }
        let fixed = config.as_ref().and_then(|config| config.fixed_fps);
        let setting = if self.drawer { "mods.fps.settingNextStart" } else { "mods.fps.setting" };
        let description = match fixed {
            Some(fps) => tv(setting, &[("fps", Arg::Text(whole(fps)))]),
            None => t("mods.fps.description"),
        };
        let title = t("mods.fps.title");
        let card = CardProps {
            title: title.clone(),
            description: Some(description),
            icon: icon(GAUGE),
            ..CardProps::default()
        };
        self.card.set(cx, card);
        self.toggle.set(cx, ToggleProps { checked: enabled, disabled: !ready, aria: Some(title), compact: false });
        let open = enabled && fixed.is_none();
        match (self.drawn, open) {
            (true, _) => self.fold.go(cx, open),
            (false, true) => self.fold.set_now(cx, true),
            (false, false) => {}
        }
        self.drawn = true;
        let failure = config
            .as_ref()
            .filter(|config| config.session.state == FpsUnlockState::Failed)
            .and_then(|config| config.session.error.clone())
            .filter(|error| !error.is_empty());
        let next = config
            .as_ref()
            .filter(|config| config.applies_next_launch)
            .map(|_| tv("settings.fpsUnlock.nextLaunch", &[("game", Arg::Text(name.to_string()))]));
        if let Some(scene) = cx.scene() {
            line(scene, self.failure_slot, &mut self.failure, failure.map(|text| (text, DANGER_SOFT)));
            line(scene, self.next_slot, &mut self.next, next.map(|text| (text, white(0.55))));
        }
        let fallback = FpsUnlock::default();
        let values = config.as_ref().unwrap_or(&fallback);
        write(cx, self.cap_label, label(&t("settings.fpsUnlock.capTitle"), super::sans(13.0, 400), white(0.7)));
        write(cx, self.tabbed_label, label(&t("settings.fpsUnlock.tabbedOut"), super::sans(13.0, 400), white(0.7)));
        let cap = SelectProps {
            value: whole(values.target_fps),
            options: cap_options(values.target_fps),
            disabled: !ready,
            aria: Some(t("settings.fpsUnlock.capTitle")),
        };
        self.cap.set(cx, cap);
        let saved = tabbed_value(values);
        let tabbed = SelectProps {
            value: saved.clone(),
            options: tabbed_options(&saved),
            disabled: !ready,
            aria: Some(t("settings.fpsUnlock.tabbedOutAria")),
        };
        self.tabbed.set(cx, tabbed);
    }
}

// ------------ The Bar ------------
// Library with its count and Browse; on the Library, the Profile menu's button on the left and the sort menu, the
// profile search and Add mod on the right.

struct Toolbar {
    node: NodeId,
    segments: SegmentedControl,
    left: NodeId,
    profile: ActionButton,
    menu: Option<ProfileMenu>,
    right: NodeId,
    sort: Select,
    search: SearchField,
    add: ActionButton,
}

// Returns the view switch's options, with the profile's count and Browse only when GameBanana exists.
fn view_options(count: usize, gamebanana: bool) -> Vec<(String, String)> {
    let library = if count > 0 {
        tv("mods.page.view.libraryCount", &[("count", Arg::Number(count as f64))])
    } else {
        t("mods.page.view.library")
    };
    let mut options = vec![("installed".to_string(), library)];
    if gamebanana {
        options.push(("browse".to_string(), t("mods.page.view.browse")));
    }
    options
}

// Returns the switch value for a tab.
fn tab_value(tab: ModsTab) -> &'static str {
    match tab {
        ModsTab::Installed => "installed",
        ModsTab::Browse => "browse",
    }
}

// Returns the view switch props for the shown tab and count.
fn segment_props(facts: &Facts) -> SegmentProps {
    SegmentProps {
        options: view_options(facts.counts.1, facts.gamebanana),
        value: tab_value(facts.tab).to_string(),
        aria: Some(t("mods.page.view.ariaLabel")),
        ..SegmentProps::default()
    }
}

// Returns the Profile button's props: the active profile's name with the layers icon.
pub(super) fn profile_button(facts: &Facts) -> ButtonProps {
    let name = facts.profile_name();
    let aria = Some(tv("mods.profile.button", &[("name", Arg::Text(name.clone()))]));
    let disabled = facts.profile.is_none() || !facts.current;
    ButtonProps { label: name, size: Size::Sm, icon: small_icon(LAYERS), disabled, aria, ..ButtonProps::default() }
}

// Returns the Add mod button's props.
pub(super) fn add_button(facts: &Facts) -> ButtonProps {
    let disabled = facts.profile.is_none() || !facts.current;
    ButtonProps {
        label: t("mods.library.addMod"),
        size: Size::Sm,
        icon: small_icon(PLUS),
        disabled,
        ..ButtonProps::default()
    }
}

// Returns the profile search's props.
fn search_props(query: &str) -> SearchProps {
    let words = t("mods.library.search");
    SearchProps { value: query.to_string(), placeholder: words.clone(), aria: words, min_width: 250.0 }
}

// Returns the sort menu's props for the picked order.
fn sort_props(stores: &Stores) -> SelectProps {
    let options = SORTS.iter().map(|(sort, words)| (sort.to_string(), t(words))).collect();
    SelectProps { value: picked_sort(stores).to_string(), options, disabled: false, aria: Some(t("common.sort")) }
}

// Returns the left and right tool groups' style.
fn tools_style() -> Style {
    Style { align: Align::Center, gap: (12.0, 0.0), ..flow() }
}

impl Toolbar {
    // Plants the bar with its switch, the Profile button, the sort menu, the search and Add mod.
    fn plant(cx: &mut Cx, parent: NodeId, facts: &Facts) -> Toolbar {
        let node =
            put(cx, parent, Content::Group, Style { wrap: true, align: Align::Center, gap: (12.0, 12.0), ..flow() });
        let segments = SegmentedControl::plant(cx, node, segment_props(facts));
        let left = put(cx, node, Content::Group, tools_style());
        let profile = ActionButton::plant(cx, left, profile_button(facts));
        put(cx, node, Content::Group, Style { grow: 1.0, basis: Dim::Px(40.0), ..flow() });
        let right = put(cx, node, Content::Group, tools_style());
        let props = sort_props(cx.stores);
        let sort = Select::plant_among_buttons(cx, right, props);
        let search = SearchField::plant(cx, right, search_props(&facts.query));
        let add = ActionButton::plant(cx, right, add_button(facts));
        let mut bar = Toolbar { node, segments, left, profile, menu: None, right, sort, search, add };
        bar.set(cx, facts);
        bar
    }

    // Redraws the bar, showing the profile tools only on the Library and keeping an open menu current.
    fn set(&mut self, cx: &mut Cx, facts: &Facts) {
        self.segments.set(cx, segment_props(facts));
        let library = facts.tab == ModsTab::Installed;
        show_node(cx, self.left, tools_style(), library);
        show_node(cx, self.right, tools_style(), library);
        self.profile.set(cx, profile_button(facts));
        let sort = sort_props(cx.stores);
        self.sort.set(cx, sort);
        self.search.set(cx, search_props(&facts.query));
        self.add.set(cx, add_button(facts));
        if let Some(menu) = self.menu.as_mut() {
            menu.set(cx);
        }
        if !library {
            if let Some(mut menu) = self.menu.take() {
                menu.close(cx);
                self.menu = Some(menu);
            }
        }
    }

    // Collects tab picks, the sort, the search, Add mod and the Profile menu's choices.
    fn event(&mut self, cx: &mut Cx, event: &Event, asks: &mut Vec<Ask>) -> bool {
        if let Some(menu) = self.menu.as_mut() {
            match menu.event(cx, event) {
                Some(MenuPick::Gone) => {
                    if let Some(menu) = self.menu.take() {
                        menu.remove(cx);
                    }
                    return true;
                }
                Some(MenuPick::Took) => return true,
                Some(MenuPick::Ask(ask)) => {
                    asks.push(ask);
                    return true;
                }
                None => {}
            }
        }
        if let Some(value) = self.segments.event(cx, event) {
            asks.push(Ask::Tab(if value == "browse" { ModsTab::Browse } else { ModsTab::Installed }));
            return true;
        }
        if let Some(sort) = self.sort.event(cx, event) {
            asks.push(Ask::Sort(sort));
            return true;
        }
        match self.search.event(cx, event) {
            Some(SearchOut::Changed(query)) => {
                asks.push(Ask::Query(query));
                return true;
            }
            Some(SearchOut::Cleared) => {
                asks.push(Ask::Query(String::new()));
                return true;
            }
            None => {}
        }
        if self.add.event(cx, event).is_some() {
            asks.push(Ask::Open(Which::Add));
            return true;
        }
        if self.profile.event(cx, event).is_some() && self.menu.is_none() {
            self.menu = ProfileMenu::open(cx, self.profile.node);
            return true;
        }
        false
    }

    // Removes the bar with its open menu.
    fn remove(self, cx: &mut Cx) {
        if let Some(menu) = self.menu {
            menu.remove(cx);
        }
        self.sort.remove(cx);
        self.search.remove(cx);
        cx.drop_node(self.node);
    }
}

// ------------ Profile Menu ------------
// Every profile with its mods on and a check on the active one; picking applies it. With more than one, a hover bin
// asks inline before deleting. Then New profile.

const PROFILE_MENU_WIDTH: f32 = 280.0;

pub(super) enum MenuPick {
    Took,
    Gone,
    Ask(Ask),
}

#[derive(Clone, Debug, PartialEq)]
struct ProfileView {
    id: String,
    name: String,
    count: usize,
    active: bool,
    can_delete: bool,
    asking: bool,
}

struct ProfileRow {
    node: NodeId,
    view: ProfileView,
    main: Option<NodeId>,
    bin: Option<IconButton>,
    keep: Option<ActionButton>,
    delete: Option<ActionButton>,
}

// Returns the bin's props: a small trash can naming the profile it deletes.
fn bin_props(label_text: String, shape: &'static [&'static str]) -> IconButtonProps {
    let look = IconLook { side: 28.0, ink: Ink { rest: white(0.7), hover: white(1.0) }, ..IconLook::default() };
    IconButtonProps {
        label: label_text,
        icon: Some(Icon { shape, size: 14.0, spin: false }),
        look,
        ..IconButtonProps::default()
    }
}

// Shows a row's hover-only button at its resting strength or hides it.
fn reveal(cx: &mut Cx, node: NodeId, on: bool) {
    if let Some(scene) = cx.scene() {
        scene.animate(node, &[(Property::Opacity, if on { 0.7 } else { 0.0 })], assets::css(HOVER_MS));
    }
}

impl ProfileRow {
    // Plants a profile row, as a pickable row with its bin or as the inline delete question.
    fn plant(cx: &mut Cx, parent: NodeId, view: ProfileView) -> ProfileRow {
        let node = put(
            cx,
            parent,
            Content::Group,
            Style { align: Align::Center, gap: (2.0, 0.0), padding: pad(6.0, 0.0), ..flow() },
        );
        if let Some(scene) = cx.scene() {
            scene.set_input(node, Input { hit: Hit::Box, ..Input::default() });
        }
        let mut row = ProfileRow { node, view: view.clone(), main: None, bin: None, keep: None, delete: None };
        if view.asking {
            let ask = put(
                cx,
                node,
                Content::Box(plate(white(0.06), None, RADIUS_SMALL)),
                Style {
                    align: Align::Center,
                    gap: (6.0, 0.0),
                    size: (Dim::Auto, Dim::Px(38.0)),
                    padding: Edges { top: 0.0, right: 4.0, bottom: 0.0, left: 12.0 },
                    ..shrinking(1.0)
                },
            );
            let words = put(cx, ask, plain_text(), shrinking(1.0));
            let text = tv("mods.profile.deleteAsk", &[("name", Arg::Text(view.name.clone()))]);
            write(cx, words, line_look(&text, 13.0, 500, white(1.0)));
            let compact = |label: String, variant: Variant| ButtonProps {
                label,
                variant,
                size: Size::Compact,
                ..ButtonProps::default()
            };
            row.keep = Some(ActionButton::plant(cx, ask, compact(t("mods.profile.keep"), Variant::Neutral)));
            row.delete = Some(ActionButton::plant(cx, ask, compact(t("common.delete"), Variant::Danger)));
            return row;
        }
        let main = put(
            cx,
            node,
            plain_box(),
            Style {
                align: Align::Center,
                gap: (8.0, 0.0),
                size: (Dim::Auto, Dim::Px(36.0)),
                padding: pad(10.0, 0.0),
                ..shrinking(1.0)
            },
        );
        if let Some(scene) = cx.scene() {
            let rest = plate(CLEAR, None, RADIUS_SMALL);
            scene.set_content(main, Content::Box(rest.clone()));
            scene.set_states(main, lit(&rest, plate(white(0.08), None, RADIUS_SMALL), None));
            scene.set_input(main, pressable(Focus::Stop, false));
            let access = Access { checked: Some(view.active), ..Access::new(Role::MenuItem, &view.name) };
            scene.set_access(main, access);
        }
        let name = put(cx, main, plain_text(), shrinking(0.0));
        write(cx, name, line_look(&view.name, 13.5, 400, white(0.9)));
        let on = put(cx, main, plain_text(), Style { shrink: 0.0, ..flow() });
        let on_words = tv("mods.profile.onCount", &[("count", Arg::Number(view.count as f64))]);
        write(cx, on, label(&on_words, super::sans(13.0, 400), white(0.55)));
        put(cx, main, Content::Group, Style { grow: 1.0, ..flow() });
        if view.active {
            if let Some(scene) = cx.scene() {
                plant_icon(scene, main, Icon { shape: CHECK, size: 14.0, spin: false }, white(0.9));
            }
        }
        row.main = Some(main);
        if view.can_delete {
            let words = tv("mods.profile.delete", &[("name", Arg::Text(view.name.clone()))]);
            let bin = IconButton::plant(cx, node, bin_props(words, TRASH_2));
            if let Some(scene) = cx.scene() {
                scene.set(bin.node, Property::Opacity, 0.0);
            }
            row.bin = Some(bin);
        }
        row
    }

    // Tells whether the node is one of the row's own.
    fn holds(&self, node: NodeId) -> bool {
        let buttons = [self.keep.as_ref().map(|b| b.node), self.delete.as_ref().map(|b| b.node)];
        node == self.node
            || self.main == Some(node)
            || self.bin.as_ref().is_some_and(|bin| bin.node == node)
            || buttons.contains(&Some(node))
    }

    // Reveals the bin while the row is hovered or the bin has the focus.
    fn hover(&mut self, cx: &mut Cx, event: &Event) {
        let Some(bin) = self.bin.as_ref().map(|bin| bin.node) else {
            return;
        };
        match event {
            Event::Hover { node, on } if *node == self.node => reveal(cx, bin, *on),
            Event::Focus { node, .. } if *node == Some(bin) => reveal(cx, bin, true),
            _ => {}
        }
    }

    // Removes the row from the scene.
    fn remove(self, cx: &mut Cx) {
        if let Some(bin) = self.bin {
            bin.remove(cx);
        }
        cx.drop_node(self.node);
    }
}

pub(super) struct ProfileMenu {
    panel: DropPanel,
    anchor: NodeId,
    list: NodeId,
    rows: Vec<ProfileRow>,
    asking: Option<String>,
    fresh: MenuRow,
}

// Returns each profile's row view, with how many of its mods are on.
fn profile_views(stores: &Stores, asking: Option<&str>) -> Vec<ProfileView> {
    let profiles = &stores.profiles;
    let many = profiles.profiles.len() > 1;
    let view = |profile: &ModProfile| {
        let active = profile.id == profiles.active_id;
        ProfileView {
            id: profile.id.clone(),
            name: profile.name.clone(),
            count: on_count(profile, &stores.mods.mods, active),
            active,
            can_delete: many,
            asking: many && asking == Some(profile.id.as_str()),
        }
    };
    profiles.profiles.iter().map(view).collect()
}

impl ProfileMenu {
    // Opens the menu under the Profile button with every profile and New profile.
    pub(super) fn open(cx: &mut Cx, anchor: NodeId) -> Option<ProfileMenu> {
        let client = window::client(cx.ui, cx.window);
        let rect = cx.scene()?.exact_bounds(anchor)?;
        let count = cx.stores.profiles.profiles.len() as f32;
        let spot = menu_spot(rect, (client.w, client.h), PROFILE_MENU_WIDTH, 40.0 * (count + 1.0) + 20.0);
        let drop = DropProps { role: PanelRole::Menu, label: Some(t("mods.profile.menu")), spot, anchor: Some(anchor) };
        let panel = DropPanel::open(cx, drop)?;
        let body = column(
            cx,
            panel.body(),
            Style { padding: Edges { top: 6.0, right: 0.0, bottom: 6.0, left: 0.0 }, ..flow() },
        );
        let list = column(cx, body, Style { gap: (0.0, 2.0), ..flow() });
        put(
            cx,
            body,
            Content::Box(plate(white(0.1), None, 0.0)),
            Style {
                size: (Dim::Auto, Dim::Px(1.0)),
                margin: Edges { top: Dim::Px(4.0), right: Dim::Px(12.0), bottom: Dim::Px(4.0), left: Dim::Px(12.0) },
                ..flow()
            },
        );
        let item = |key: &str, shape: &'static [&'static str]| MenuItem {
            label: t(key),
            icon: Some(Icon { shape, size: 15.0, spin: false }),
            ..MenuItem::default()
        };
        let fresh = MenuRow::plant(cx, body, item("mods.profile.new", PLUS));
        let mut menu = ProfileMenu { panel, anchor, list, rows: Vec::new(), asking: None, fresh };
        menu.fill(cx);
        let first = menu.rows.iter().find(|row| row.view.active).and_then(|row| row.main);
        if let Some(first) = first {
            refocus(cx, first);
        }
        Some(menu)
    }

    // Plants the profile rows again when what they show changed.
    fn fill(&mut self, cx: &mut Cx) {
        let views = profile_views(cx.stores, self.asking.as_deref());
        if views == self.rows.iter().map(|row| row.view.clone()).collect::<Vec<_>>() {
            return;
        }
        for row in self.rows.drain(..) {
            row.remove(cx);
        }
        for view in views {
            let row = ProfileRow::plant(cx, self.list, view);
            self.rows.push(row);
        }
    }

    // Keeps the rows current, closing the menu when its game's profiles are gone.
    pub(super) fn set(&mut self, cx: &mut Cx) {
        if cx.stores.profiles.profiles.is_empty() {
            self.close(cx);
            return;
        }
        self.fill(cx);
    }

    // Starts closing the menu.
    pub(super) fn close(&mut self, cx: &mut Cx) {
        self.panel.close(cx);
    }

    // Tells whether the node is part of the menu.
    fn holds(&self, node: NodeId) -> bool {
        node == self.panel.glass
            || node == self.list
            || node == self.fresh.node
            || self.rows.iter().any(|row| row.holds(node))
    }

    // Handles hover, the inline delete question, picks and closing, giving back what the page must do.
    pub(super) fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<MenuPick> {
        if let Event::Focus { node: Some(node), .. } = event {
            if !self.panel.closing() && *node != self.anchor && !self.holds(*node) {
                self.panel.close(cx);
                return Some(MenuPick::Took);
            }
        }
        for row in &mut self.rows {
            row.hover(cx, event);
        }
        let mut pressed = None;
        for row in &mut self.rows {
            if row.bin.as_mut().is_some_and(|bin| bin.event(cx, event).is_some()) {
                pressed = Some((row.view.id.clone(), 1));
            } else if row.keep.as_mut().is_some_and(|keep| keep.event(cx, event).is_some()) {
                pressed = Some((row.view.id.clone(), 2));
            } else if row.delete.as_mut().is_some_and(|delete| delete.event(cx, event).is_some()) {
                pressed = Some((row.view.id.clone(), 3));
            } else if row.main.is_some_and(|main| activated(cx, main, event)) {
                pressed = Some((row.view.id.clone(), 0));
            }
            if pressed.is_some() {
                break;
            }
        }
        if let Some((id, what)) = pressed {
            match what {
                0 => {
                    self.shut(cx);
                    return Some(MenuPick::Ask(Ask::PickProfile(id)));
                }
                1 => self.asking = Some(id),
                2 => self.asking = None,
                _ => {
                    self.asking = None;
                    self.shut(cx);
                    return Some(MenuPick::Ask(Ask::DeleteProfile(id)));
                }
            }
            self.fill(cx);
            let focused =
                self.rows.iter().find(|row| row.view.asking).and_then(|row| row.keep.as_ref().map(|keep| keep.node));
            if let Some(node) = focused.or_else(|| self.rows.first().and_then(|row| row.main)) {
                refocus(cx, node);
            }
            return Some(MenuPick::Took);
        }
        if self.fresh.event(cx, event).is_some() {
            self.shut(cx);
            return Some(MenuPick::Ask(Ask::Open(Which::Name)));
        }
        match self.panel.event(cx, event)? {
            PanelOut::Dismissed => {
                self.shut(cx);
                Some(MenuPick::Took)
            }
            PanelOut::Gone => Some(MenuPick::Gone),
        }
    }

    // Closes the menu and gives the focus back to the Profile button.
    fn shut(&mut self, cx: &mut Cx) {
        self.panel.close(cx);
        refocus(cx, self.anchor);
    }

    // Removes the menu at once.
    pub(super) fn remove(self, cx: &mut Cx) {
        for row in self.rows {
            row.remove(cx);
        }
        self.panel.remove(cx);
    }
}

// ------------ Folder Changes ------------
// Changing or resetting the mod tools folder asks first; once it is done the toast says whether the tools are in it.

// Asks before changing or resetting the mod tools folder, then does it and announces the result.
fn confirm_folder(cx: &mut Cx, reset: bool, status: &ModsStatus) {
    let (folder, variant) = (status.toolchain_path.clone(), version_variant(status));
    let (title, message, confirm) = if reset {
        (
            "mods.page.confirm.resetFolderTitle",
            "mods.page.confirm.resetFolderMessage",
            "mods.page.confirm.resetFolderConfirm",
        )
    } else {
        (
            "mods.page.confirm.changeFolderTitle",
            match status.is_default {
                true => "mods.page.confirm.leaveDefaultMessage",
                false => "mods.page.confirm.changeFolderMessage",
            },
            "mods.page.confirm.changeFolderConfirm",
        )
    };
    let on_confirm = Rc::new(move |cx: &mut Cx<'_>, _: &mut Screens| {
        let variant = variant.clone();
        let done = move |cx: &mut Cx<'_>, _: &mut Screens, path: Option<String>| announce_folder(cx, path, variant);
        if reset {
            reset_mods_path(cx, done);
        } else {
            choose_mods_path(cx, done);
        }
    });
    let confirm = Confirm {
        title: t(title),
        message: tv(message, &[("folder", Arg::Text(folder))]),
        confirm_label: Some(t(confirm)),
        cancel_label: None,
        danger: false,
        on_confirm,
    };
    store::open_confirm(cx.stores, confirm);
}

// Refreshes the mods and tells in a toast whether the mod tools are in the new folder.
fn announce_folder(cx: &mut Cx, path: Option<String>, variant: String) {
    let Some(path) = path.filter(|path| !path.is_empty()) else {
        return;
    };
    let active = cx.stores.ui.active_game;
    store::refresh_if_current(cx, active.as_str());
    get_mods_status(cx, active, move |cx, _, status| {
        let key = if status.takes_paks() {
            "mods.page.toasts.folderChangedPak"
        } else if status.toolchain_installed {
            "mods.page.toasts.folderChangedFound"
        } else {
            "mods.page.toasts.folderChangedMissing"
        };
        let text = tv(key, &[("path", Arg::Text(path)), ("variant", Arg::Text(variant))]);
        push_notice(cx, Notice::new(NotifType::Info, t("mods.page.toasts.folderChangedTitle"), text));
    });
}

// ------------ Work In Flight ------------
// What the Library is doing for a game, kept outside the view so it outlives a redraw.
// A Library planted again starts idle, and a reply to a call made before that changes nothing.

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Work {
    pub busy: bool,
    pub rescanning: bool,
    pub updating: Option<String>,
    pub updating_all: bool,
    pub toggling: HashSet<String>,
    pub created: Option<String>,
    pub planted: u64,
}

#[derive(Default)]
struct Works(HashMap<GameId, Work>);

// Returns the Library's work in flight for a game, idle when there is none.
pub fn work(cx: &mut Cx<'_>, id: GameId) -> Work {
    cx.ui.slot::<Works>().0.get(&id).cloned().unwrap_or_default()
}

// Changes the game's work in flight and marks the mods bit.
pub fn edit_work(cx: &mut Cx<'_>, id: GameId, change: impl FnOnce(&mut Work)) {
    change(cx.ui.slot::<Works>().0.entry(id).or_default());
    cx.stores.changed.insert(Changed::MODS);
}

// Returns the stamp of the Library planting the game's work belongs to.
pub fn planted(cx: &mut Cx<'_>, id: GameId) -> u64 {
    work(cx, id).planted
}

// Changes the game's work only when it still belongs to the same planting.
pub fn edit_work_from(cx: &mut Cx<'_>, id: GameId, planted: u64, change: impl FnOnce(&mut Work)) {
    let work = cx.ui.slot::<Works>().0.entry(id).or_default();
    if work.planted == planted {
        change(work);
        cx.stores.changed.insert(Changed::MODS);
    }
}

// Resets the game's work to idle under a new planting stamp.
fn restart_work(cx: &mut Cx<'_>, id: GameId) {
    let work = cx.ui.slot::<Works>().0.entry(id).or_default();
    *work = Work { planted: work.planted.wrapping_add(1), ..Work::default() };
}

// Reads the game's mods and profiles again when the game is still the one shown.
pub fn refresh_all(cx: &mut Cx<'_>, id: GameId) {
    store::refresh_if_current(cx, id.as_str());
    store::refresh_profiles_if_current(cx, id.as_str());
}

// Adds a notification and marks the notifications bit.
fn push(cx: &mut Cx<'_>, kind: NotifType, title: String, text: String) {
    cx.stores.notifications.push(Notice::new(kind, title, text), now_ms());
    cx.stores.changed.insert(Changed::NOTIFICATIONS);
}

// Warns that another mod is still installing.
fn still_installing(cx: &mut Cx<'_>) {
    push(cx, NotifType::Warning, t("mods.hub.stillInstallingTitle"), t("mods.hub.stillInstallingText"));
}

// Builds the count argument for translated text.
fn count(n: usize) -> [(&'static str, Arg); 1] {
    [("count", Arg::Number(n as f64))]
}

// ------------ File And Update Rules ------------
// Which dropped files are archives, and which updates belong to mods still listed.

// Tells whether a path ends in zip, 7z or rar, ignoring case.
pub fn is_archive(path: &str) -> bool {
    let lower = path.to_lowercase();
    [".zip", ".7z", ".rar"].iter().any(|ext| lower.ends_with(ext))
}

// Returns the updates for mods still installed, or none when they are for another game.
pub fn updates_for(updates: &[ModUpdate], shown: bool, mods: &[ModEntry]) -> Vec<ModUpdate> {
    let listed = |update: &&ModUpdate| mods.iter().any(|m| m.mod_id == update.mod_id);
    if !shown {
        return Vec::new();
    }
    updates.iter().filter(listed).cloned().collect()
}

// ------------ Calls ------------
// Importing, installing updates and switching mods. Only one install runs per game; a second asks to wait. Imports
// and GameBanana installs land in the game's mods list, switched off and outside every profile.

// Returns the imported mods' names without the switched-off mark.
fn imported_names(installed: &[String]) -> Vec<String> {
    installed.iter().map(|folder| folder.strip_prefix("DISABLED ").unwrap_or(folder).to_string()).collect()
}

// Imports mod archives, picked or dropped, refusing while another install runs, then hands the caller the folders.
fn run_import(
    cx: &mut Cx<'_>,
    id: GameId,
    paths: Option<Vec<String>>,
    then: impl FnOnce(&mut Cx<'_>, Vec<String>) + 'static,
) {
    let key = format!("{}:import", id.as_str());
    let updating = work(cx, id).updating.is_some();
    let installs = &mut cx.stores.mods;
    if updating || active_install_for(&installs.installing, id.as_str()).is_some() || !installs.begin_install(&key) {
        return still_installing(cx);
    }
    edit_work(cx, id, |work| work.busy = true);
    let planted = planted(cx, id);
    let dropped = paths.is_some();
    import_mod_archive(cx, id, paths, move |cx, _, result| {
        cx.stores.mods.end_install(&key);
        edit_work_from(cx, id, planted, |work| work.busy = false);
        match result {
            Some(Imported::Cancelled) => {}
            Some(Imported::Done { installed, failed }) => {
                let names = imported_names(&installed);
                if !failed.is_empty() {
                    push(cx, NotifType::Warning, t("mods.hub.nothingInstalled"), failed.join("; "));
                }
                if let Some(first) = names.first().filter(|_| !dropped) {
                    let vars = [("count", Arg::Number(names.len() as f64)), ("name", Arg::Text(first.clone()))];
                    push(cx, NotifType::Info, tv("mods.notice.imported", &vars), String::new());
                }
                refresh_all(cx, id);
                then(cx, installed);
            }
            None => refresh_all(cx, id),
        }
    });
}

// Takes the game's update install slot, warning and giving nothing when another install runs.
fn take_update_lock(cx: &mut Cx<'_>, id: GameId) -> Option<String> {
    let key = format!("{}:update", id.as_str());
    let installs = &mut cx.stores.mods;
    if active_install_for(&installs.installing, id.as_str()).is_some() || !installs.begin_install(&key) {
        still_installing(cx);
        return None;
    }
    cx.stores.changed.insert(Changed::MODS);
    Some(key)
}

// Updates one GameBanana mod to its newest file and says when it is done.
fn update_one(cx: &mut Cx<'_>, id: GameId, entry: ModEntry) {
    if work(cx, id).updating.is_some() {
        return;
    }
    let Some(key) = take_update_lock(cx, id) else {
        return;
    };
    let mod_id = entry.mod_id.clone();
    edit_work(cx, id, |work| work.updating = Some(mod_id.clone()));
    let planted = planted(cx, id);
    update_game_banana_mod(cx, id, &mod_id, None, move |cx, _, folder| {
        cx.stores.mods.end_install(&key);
        edit_work_from(cx, id, planted, |work| work.updating = None);
        store::set_progress(cx, None);
        if folder.is_none() {
            return refresh_all(cx, id);
        }
        store::edit(cx, |store| store.drop_update(&entry.mod_id));
        let title = tv("mods.notice.updated", &[("name", Arg::Text(entry.name.clone()))]);
        push(cx, NotifType::Success, title, String::new());
    });
}

// Starts updating every listed mod in turn, unless an update is already running.
fn update_all(cx: &mut Cx<'_>, id: GameId, queue: Vec<String>) {
    let now = work(cx, id);
    if now.updating_all || now.updating.is_some() {
        return;
    }
    let Some(key) = take_update_lock(cx, id) else {
        return;
    };
    edit_work(cx, id, |work| work.updating_all = true);
    let run = UpdateRun { id, key, planted: planted(cx, id) };
    update_next(cx, run, queue.into(), (0, 0));
}

struct UpdateRun {
    id: GameId,
    key: String,
    planted: u64,
}

// Updates the next mod in the queue, and after the last says how many were updated.
fn update_next(cx: &mut Cx<'_>, run: UpdateRun, mut queue: VecDeque<String>, (tried, done): (usize, usize)) {
    let (id, planted) = (run.id, run.planted);
    let Some(mod_id) = queue.pop_front() else {
        cx.stores.mods.end_install(&run.key);
        edit_work_from(cx, id, planted, |work| (work.updating, work.updating_all) = (None, false));
        store::set_progress(cx, None);
        let (kind, title, text) = if done > 0 {
            (NotifType::Success, tv("mods.hub.updatedAllTitle", &count(done)), String::new())
        } else {
            (NotifType::Warning, t("mods.hub.nothingUpdated"), t("mods.hub.updatedAllFailed"))
        };
        push(cx, kind, title, text);
        if done < tried {
            refresh_all(cx, id);
        }
        return;
    };
    let listed = mod_id.clone();
    edit_work_from(cx, id, planted, |work| work.updating = Some(listed));
    let asked = mod_id.clone();
    update_game_banana_mod(cx, id, &asked, None, move |cx, _, folder| {
        let done = done + usize::from(folder.is_some());
        if folder.is_some() {
            store::edit(cx, |store| store.drop_update(&mod_id));
        }
        update_next(cx, run, queue, (tried + 1, done));
    });
}

// Switches a mod on or off at once on screen, ignoring a mod already being switched.
fn toggle_enabled(cx: &mut Cx<'_>, id: GameId, entry: &ModEntry, on: bool) {
    if work(cx, id).toggling.contains(&entry.mod_id) {
        return;
    }
    let mod_id = entry.mod_id.clone();
    edit_work(cx, id, |work| {
        work.toggling.insert(mod_id.clone());
    });
    let planted = planted(cx, id);
    store::edit(cx, |store| store.patch_mod_local(&mod_id, Some(on), None));
    set_profile_mod_on(cx, id, &entry.mod_id, on, move |cx, _, folder| {
        if let Some(folder) = folder.as_deref() {
            store::edit(cx, |store| store.patch_mod_local(&mod_id, Some(on), Some(folder)));
        }
        edit_work_from(cx, id, planted, |work| {
            work.toggling.remove(&mod_id);
        });
        if folder.is_none() {
            store::refresh_if_current(cx, id.as_str());
        }
    });
}

// Takes a mod out of the active profile and switches it off, saying so.
fn remove_member(cx: &mut Cx<'_>, id: GameId, profile: ModProfile, entry: ModEntry) {
    edit_work(cx, id, |work| work.busy = true);
    let planted = planted(cx, id);
    let gone = vec![entry.mod_id.clone()];
    store::set_profile_members(cx, id, &profile.id, Vec::new(), gone, move |cx, _, ok| {
        edit_work_from(cx, id, planted, |work| work.busy = false);
        if !ok {
            return;
        }
        let now = cx.stores.mods.mods.iter().find(|m| m.mod_id == entry.mod_id).cloned();
        if let Some(now) = now.filter(|now| now.enabled) {
            toggle_enabled(cx, id, &now, false);
        }
        let vars = [("name", Arg::Text(entry.name.clone())), ("profile", Arg::Text(profile.name.clone()))];
        push(cx, NotifType::Info, tv("mods.notice.removed", &vars), String::new());
    });
}

// Puts new mods in the picked profiles, applying the one in use, and notes that the player was asked about them.
fn place_new(cx: &mut Cx<'_>, id: GameId, mods: Vec<String>, picked: &[String]) {
    store::settle_new(cx, id, &mods);
    let active = cx.stores.profiles.active_id.clone();
    let profiles = cx.stores.profiles.profiles.clone().into_iter();
    for profile in profiles.filter(|profile| picked.contains(&profile.id)) {
        if profile.id == active {
            add_picked(cx, id, profile, mods.clone());
            continue;
        }
        let vars = [("count", Arg::Number(mods.len() as f64)), ("profile", Arg::Text(profile.name))];
        store::set_profile_members(cx, id, &profile.id, mods.clone(), Vec::new(), move |cx, _, ok| {
            if ok {
                push(cx, NotifType::Success, tv("mods.notice.added", &vars), String::new());
            }
        });
    }
}

// Adds the picked mods to the active profile and applies it, then says how many were added.
fn add_picked(cx: &mut Cx<'_>, id: GameId, profile: ModProfile, local: Vec<String>) {
    if local.is_empty() {
        return;
    }
    let added = local.len();
    let (name, profile_id) = (profile.name.clone(), profile.id.clone());
    edit_work(cx, id, |work| work.busy = true);
    let planted = planted(cx, id);
    store::set_profile_members(cx, id, &profile.id, local, Vec::new(), move |cx, _, ok| {
        edit_work_from(cx, id, planted, |work| work.busy = false);
        if !ok {
            return;
        }
        apply_profile(cx, id, &profile_id, move |cx, _, _| {
            refresh_all(cx, id);
            let vars = [("count", Arg::Number(added as f64)), ("profile", Arg::Text(name))];
            push(cx, NotifType::Success, tv("mods.notice.added", &vars), String::new());
        });
    });
}

// Uninstalls a mod into the Recycle Bin, saying so, then reads the lists again.
fn uninstall(cx: &mut Cx<'_>, id: GameId, entry: ModEntry) {
    edit_work(cx, id, |work| work.busy = true);
    let planted = planted(cx, id);
    delete_mod(cx, id, &entry.folder_name, Some(&entry.mod_id), move |cx, _, deleted| {
        edit_work_from(cx, id, planted, |work| work.busy = false);
        refresh_all(cx, id);
        if deleted {
            let title = tv("mods.notice.uninstalled", &[("name", Arg::Text(entry.name.clone()))]);
            push(cx, NotifType::Info, title, t("mods.notice.recycled"));
        }
    });
}

// ------------ Mod Row Parts ------------
// What the mod rows share: the order they are listed in, a mod's thumbnail and the profile helpers.

// Returns input that lets the pointer pass through to what lies below.
pub fn inert() -> Input {
    Input { hit: Hit::None, ..Input::default() }
}

// Orders two mod names already written out as UTF-16, as Windows sorts strings, putting lowercase first on a tie.
fn name_order((a, first): (&str, &[u16]), (b, second): (&str, &[u16])) -> Ordering {
    let plain = || a.to_lowercase().cmp(&b.to_lowercase()).then_with(|| b.cmp(a));
    if a.is_empty() || b.is_empty() {
        return plain();
    }
    let said = unsafe { CompareStringEx(PCWSTR::null(), SORT_STRINGSORT, first, second, None, None, None) };
    match said {
        CSTR_LESS_THAN => Ordering::Less,
        CSTR_GREATER_THAN => Ordering::Greater,
        CSTR_EQUAL => b.cmp(a),
        _ => plain(),
    }
}

// Returns the places of the mods in name order, writing each name out as UTF-16 once for the whole sort.
pub fn name_order_of(list: &[ModEntry]) -> Vec<usize> {
    let wide: Vec<Vec<u16>> = list.iter().map(|entry| entry.name.encode_utf16().collect()).collect();
    let mut order: Vec<usize> = (0..list.len()).collect();
    order.sort_by(|&a, &b| name_order((&list[a].name, &wide[a]), (&list[b].name, &wide[b])));
    order
}

const SORT_SETTING: &str = "modsSort";

const SORTS: [(&str, &str); 5] = [
    ("name", "mods.sort.name"),
    ("updated", "mods.sort.updated"),
    ("added", "mods.sort.added"),
    ("size", "mods.sort.size"),
    ("on", "mods.sort.on"),
];

// Returns the order the player picked for their mods, by name when none or an unknown one is saved.
fn picked_sort(stores: &Stores) -> &'static str {
    let saved = stores.settings.value(SORT_SETTING);
    SORTS.iter().map(|(sort, _)| *sort).find(|sort| *sort == saved).unwrap_or(SORTS[0].0)
}

// Puts mods already in name order into the given order, keeping names in order where it finds no difference.
fn sort_mods(mods: &mut [&ModEntry], sort: &str) {
    match sort {
        "updated" => mods.sort_by_key(|entry| Reverse(entry.updated_at)),
        "added" => mods.sort_by_key(|entry| Reverse(entry.added_at)),
        "size" => mods.sort_by_key(|entry| Reverse(entry.size_bytes.unwrap_or_default() as u64)),
        "on" => mods.sort_by_key(|entry| !entry.enabled),
        _ => {}
    }
}

// Returns the installed mods in the order the player picked.
fn listed_mods(stores: &Stores) -> Vec<&ModEntry> {
    let mut mods = stores.mods.by_name();
    sort_mods(&mut mods, picked_sort(stores));
    mods
}

// ------------ Thumbnails ------------
// A mod's square picture, fetched once per address for every row that shows it, and kept empty while it loads.
// Without a picture it shows faint stripes.

// Returns the faint diagonal stripes a square thumbnail shows without a picture.
fn stripes() -> Fill {
    Fill::Stripes { angle: 135.0, a: (5.0, white(0.09)), b: (5.0, white(0.02)) }
}

#[derive(Default)]
struct Thumbs {
    failed: HashSet<String>,
    waiting: HashSet<String>,
}

// Returns the cached picture for an address, or starts one fetch and returns none until it lands.
fn thumb_source(cx: &mut Cx, url: &str) -> Option<Source> {
    if !url.starts_with("http://") && !url.starts_with("https://") {
        let path = PathBuf::from(url);
        return path.is_absolute().then_some(Source::File(path));
    }
    if cx.ui.slot::<Thumbs>().failed.contains(url) {
        return None;
    }
    if let Some(found) = assets::cached(cx.ui, url) {
        return Some(found);
    }
    if cx.ui.slot::<Thumbs>().waiting.insert(url.to_string()) {
        let address = url.to_string();
        assets::fetch(cx, url, move |cx, _, found| {
            let thumbs = cx.ui.slot::<Thumbs>();
            thumbs.waiting.remove(&address);
            if found.is_none() {
                thumbs.failed.insert(address);
            }
            cx.stores.changed.insert(Changed::MODS);
        });
    }
    None
}

pub struct Thumb {
    pub node: NodeId,
    image: Option<NodeId>,
    source: Option<Source>,
    url: Option<String>,
    dim: bool,
}

impl Thumb {
    // Plants a mod's square thumbnail at the given side, then shows its picture.
    pub fn sized(cx: &mut Cx, parent: NodeId, url: Option<&str>, dim: bool, side: f32) -> Thumb {
        let node = match cx.scene() {
            Some(scene) => {
                let node = scene.add(parent, plain_box());
                let size = (Dim::Px(side), Dim::Px(side));
                let style = Style { size, align: Align::Center, justify: Align::Center, shrink: 0.0, ..flow() };
                scene.set_style(node, style);
                scene.set_clip(node, Clip::Rounded(Corners::all(RADIUS_TILE)));
                node
            }
            None => parent,
        };
        let mut thumb = Thumb { node, image: None, source: None, url: None, dim };
        thumb.set(cx, url, dim);
        thumb
    }

    // Shows the picture or the stripes for the address, greyed and faded when the mod is off.
    pub fn set(&mut self, cx: &mut Cx, url: Option<&str>, dim: bool) {
        let url = url.filter(|url| !url.is_empty()).map(str::to_string);
        let failed = url.as_deref().is_some_and(|url| cx.ui.slot::<Thumbs>().failed.contains(url));
        if url != self.url || failed {
            self.source = None;
        }
        if self.source.is_none() && !failed {
            self.source = url.as_deref().and_then(|url| thumb_source(cx, url));
        }
        let Some(scene) = cx.scene() else {
            return;
        };
        let (inset, radius) = (1.0, RADIUS_TILE - 1.0);
        let look = |source: &Source| {
            let plain = ImageLook { fit: Fit::Cover, gray: dim, thumb: true, ..ImageLook::of(source.clone()) };
            Content::Image(ImageLook { radius: Corners::all(radius), ..plain })
        };
        match (&self.source, self.image) {
            (Some(source), None) => {
                let image = scene.add(self.node, look(source));
                let inside =
                    Style { position: Position::Absolute, inset: Edges::all(Dim::Px(inset)), ..Style::default() };
                scene.set_style(image, inside);
                scene.set_input(image, inert());
                self.image = Some(image);
            }
            (Some(source), Some(image)) => scene.set_content(image, look(source)),
            (None, Some(image)) => {
                scene.remove(image);
                self.image = None;
            }
            (None, None) => {}
        }
        let fill = if url.is_none() || failed { stripes() } else { Fill::None };
        let border = Some((white(0.1), false));
        scene.set_content(self.node, Content::Box(BoxLook { fill, ..plate(white(0.0), border, RADIUS_TILE) }));
        scene.set(self.node, Property::Opacity, if dim { 0.5 } else { 1.0 });
        (self.url, self.dim) = (url, dim);
    }

    // Tells whether the thumbnail still waits for its picture to download, so it must be drawn again once it lands.
    pub fn waiting(&self, cx: &mut Cx) -> bool {
        self.source.is_none() && self.url.as_deref().is_some_and(|url| !cx.ui.slot::<Thumbs>().failed.contains(url))
    }

    // Marks the address as failed when its picture cannot load, telling whether the event was its own.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        let Event::Image { node, ok: false } = event else {
            return false;
        };
        if self.image != Some(*node) {
            return false;
        }
        if let Some(url) = self.url.clone() {
            cx.ui.slot::<Thumbs>().failed.insert(url.clone());
            let dim = self.dim;
            self.set(cx, Some(&url), dim);
        }
        true
    }
}

// ------------ Profile Helpers ------------
// The installed mods a profile holds, in the order they are given, and those the search still shows.

pub struct Members {
    pub members: Vec<ModEntry>,
    pub shown: Vec<ModEntry>,
}

// Tells whether a mod's name contains the lowercase search, with an empty search matching all.
pub fn matches(entry: &ModEntry, query: &str) -> bool {
    query.is_empty() || entry.name.to_lowercase().contains(query)
}

// Returns the installed mods in the profile from mods already in order, and those the search still shows.
pub fn profile_members<'a>(
    sorted: impl IntoIterator<Item = &'a ModEntry>,
    profile: Option<&ModProfile>,
    query: &str,
) -> Members {
    let in_profile: HashSet<&str> = profile.map(|p| p.mod_ids.iter().map(String::as_str).collect()).unwrap_or_default();
    let members: Vec<ModEntry> =
        sorted.into_iter().filter(|m| in_profile.contains(m.mod_id.as_str())).cloned().collect();
    let shown = members.iter().filter(|m| matches(m, query)).cloned().collect();
    Members { members, shown }
}

// ------------ FPS Unlock Section ------------
// The frame rate unlock settings on the Mods page: the switch with its live status, and under it the target frame
// rate and a lower cap while tabbed out. A game unlocked through its own settings shows the switch alone.

const MIN_FPS: f64 = 30.0;
const MAX_FPS: f64 = 360.0;

// ------------ Config Rules ------------
// What the live status says once the game starts, a change merged over the shown config, the target kept in range,
// and the tabbed-out choice read from and written to the config.

// Applies the live status to the config, clearing the next-launch note once the unlock attaches.
pub fn heard(config: FpsUnlock, status: &FpsUnlockStatus) -> FpsUnlock {
    let attached = !matches!(status.state, FpsUnlockState::Idle | FpsUnlockState::Failed);
    let mut next = config;
    next.session.state = status.state;
    next.session.error = status.error.clone();
    if attached {
        next.applies_next_launch = false;
    }
    next
}

// Merges a change over the config, keeping every field it does not name.
pub fn patched(config: FpsUnlock, patch: &FpsUnlockPatch) -> FpsUnlock {
    FpsUnlock {
        enabled: patch.enabled.unwrap_or(config.enabled),
        target_fps: patch.target_fps.unwrap_or(config.target_fps),
        power_save: patch.power_save.unwrap_or(config.power_save),
        background_fps: patch.background_fps.unwrap_or(config.background_fps),
        ..config
    }
}

// Keeps a target frame rate between 30 and 360.
pub fn clamped_target(value: f64) -> f64 {
    value.clamp(MIN_FPS, MAX_FPS)
}

// Formats a number without a decimal point when it is whole.
pub fn whole(value: f64) -> String {
    if value.fract() == 0.0 && value.abs() < 1e15 {
        format!("{}", value as i64)
    } else {
        value.to_string()
    }
}

// Returns the tabbed-out choice for the config, off or the cap.
pub fn tabbed_value(config: &FpsUnlock) -> String {
    if config.power_save {
        whole(config.background_fps)
    } else {
        "off".to_string()
    }
}

// Turns a tabbed-out choice into the matching change, or nothing for an unknown value.
pub fn tabbed_patch(value: &str) -> Option<FpsUnlockPatch> {
    if value == "off" {
        return Some(FpsUnlockPatch { power_save: Some(false), ..FpsUnlockPatch::default() });
    }
    let fps = value.parse::<f64>().ok()?;
    Some(FpsUnlockPatch { power_save: Some(true), background_fps: Some(fps), ..FpsUnlockPatch::default() })
}

// Shows, updates or removes a wrapped note line in its slot.
fn line(scene: &mut Scene, slot: NodeId, at: &mut Option<NodeId>, wanted: Option<(String, peebify_ui::Color)>) {
    match (wanted, *at) {
        (Some((text, color)), node) => {
            let node = node.unwrap_or_else(|| {
                let node = scene.add(slot, plain_text());
                scene.set_style(node, Style { padding: pad(20.0, 12.0), ..flow() });
                node
            });
            let mut look = label(&text, super::sans(12.5, 400), color);
            (look.line_height, look.wrap) = (super::LEADING_SNUG, Some(100_000.0));
            scene.set_content(node, Content::Text(look));
            *at = Some(node);
        }
        (None, Some(node)) => {
            scene.remove(node);
            *at = None;
        }
        (None, None) => {}
    }
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::mods::files::ModFailure;
    use crate::backend::mods::fps_unlock::FpsSession;
    use crate::backend::mods::{ModSource, RabbitFx};
    use peebify_ui::look::Fill;
    use std::collections::HashMap;

    fn status() -> ModsStatus {
        let supported = |id: &str, installed: bool, enabled: bool, banana: Option<f64>| ModSupportedGame {
            id: id.to_string(),
            variant: "wwmi".to_string(),
            kind: "xxmi".to_string(),
            game_banana_id: banana,
            installed,
            enabled,
        };
        ModsStatus {
            supports_mods: true,
            variant: Some("wwmi".to_string()),
            versions: HashMap::from([("wwmi".to_string(), "0.9.1".to_string())]),
            supported_games: vec![
                supported("wuwa", true, true, Some(20357.0)),
                supported("zzz", true, false, None),
                supported("hsr", false, false, None),
            ],
            ..ModsStatus::default()
        }
    }

    #[test]
    fn mods_card_builds_an_image_for_each_supported_game_and_skips_suspended_games() {
        use GameId::{Endfield, Genshin, Hi3, Hsr, Nte, NteCn, SilverPalace, Wuwa, Zzz};

        let icons = HashMap::new();
        for id in [Hi3, Wuwa, Zzz, Hsr, Endfield, Genshin, GameId::Hi3Sea] {
            let source = card_icon_source(id, &icons).expect("built-in game icon");
            let Content::Image(look) = card_icon(source) else {
                panic!("missing card image for {id:?}");
            };
            assert_eq!(Some(look.source), icon_fallback(id));
        }
        let status = status();
        for id in [SilverPalace, Nte, NteCn] {
            assert_eq!(card_icon_source(id, &icons), None);
            assert!(!opt_in_games(&status).iter().any(|row| row.id == id));
        }
    }

    #[test]
    fn mods_card_uses_custom_art_only_for_visible_games() {
        use crate::views::ipc::{MediaSlice, MediaType};

        let path = "C:/pics/custom.webp";
        let custom = || MediaSlice { kind: MediaType::Custom, path: Some(path.to_string()) };
        let icons = HashMap::from([(GameId::Hi3, custom()), (GameId::Nte, custom())]);
        assert_eq!(card_icon_source(GameId::Hi3, &icons), Some(Source::File(path.into())));
        assert_eq!(card_icon_source(GameId::Nte, &icons), None);
    }

    fn paks() -> ModsStatus {
        ModsStatus {
            kind: "pak".to_string(),
            variant: Some("sppak".to_string()),
            staging_only: true,
            game_enabled: true,
            ..ModsStatus::default()
        }
    }

    fn entry(id: &str, name: &str, enabled: bool) -> ModEntry {
        ModEntry { mod_id: id.to_string(), name: name.to_string(), enabled, ..ModEntry::default() }
    }

    fn profile(id: &str, name: &str, mods: &[&str]) -> ModProfile {
        ModProfile {
            id: id.to_string(),
            name: name.to_string(),
            mod_ids: mods.iter().map(|m| m.to_string()).collect(),
            ..ModProfile::default()
        }
    }

    #[test]
    fn mods_miss_rabbitfx_only_while_no_copy_of_it_is_on() {
        let found = |id: &str, enabled: bool, uses: bool, has: bool| ModEntry {
            rabbitfx: Some(RabbitFx { uses, has }),
            ..entry(id, id, enabled)
        };
        let calls = [found("a", true, true, false), found("b", true, true, false), found("c", false, true, false)];
        let with = |more: ModEntry| [&calls[..], &[more]].concat();
        assert_eq!(missing_rabbitfx(&calls), (2, None));
        assert_eq!(missing_rabbitfx(&with(found("fx", true, false, true))), (0, None));
        let off = found("fx", false, false, true);
        assert_eq!(missing_rabbitfx(&with(off.clone())), (2, Some(off)));
        assert_eq!(missing_rabbitfx(&with(found("skin", false, true, true))), (2, None), "a skin that ships a copy");
        assert_eq!(missing_rabbitfx(&with(entry("new", "new", true))), (0, None), "one not scanned yet may be a copy");
        assert_eq!(missing_rabbitfx(&with(entry("new", "new", false))), (2, None));
        assert_eq!(missing_rabbitfx(&[found("plain", true, false, false)]), (0, None));
    }

    // ------------ Page Rules Tests ------------
    // The loader label, where the tools stand, the card's status line, the frame rate choices, a row's second line,
    // the profile counts and the dialogs' words.

    #[test]
    fn the_loader_label_carries_its_version_when_known() {
        assert_eq!(version_label(&status()), "WWMI 0.9.1");
        let unversioned = ModsStatus { versions: HashMap::new(), ..status() };
        assert_eq!(version_label(&unversioned), "WWMI");
        assert_eq!(version_label(&ModsStatus::default()), "XXMI");
        assert_eq!(version_variant(&paks()), "XXMI");
    }

    #[test]
    fn missing_tools_are_fetched_once_and_a_fetch_that_ends_without_them_has_failed() {
        let id = GameId::Wuwa;
        let mut watch = ToolsWatch::default();
        let missing = ModsStatus { game_enabled: true, toolchain_installed: false, ..status() };
        let off = ModsStatus { game_enabled: false, ..missing.clone() };
        assert_eq!(watch.note(id, &off), ToolsNews::Nothing);
        assert_eq!(watch.note(id, &missing), ToolsNews::Fetch);
        assert_eq!(watch.note(id, &missing), ToolsNews::Nothing, "one ask is enough");
        assert!(!watch.failed.contains(&id));
        let fetching = ModsStatus { tools_installing: true, ..missing.clone() };
        assert_eq!(watch.note(id, &fetching), ToolsNews::Nothing);
        assert_eq!(watch.note(id, &missing), ToolsNews::Nothing);
        assert!(watch.failed.contains(&id));
        assert_eq!(watch.note(id, &fetching), ToolsNews::Nothing);
        let there = ModsStatus { toolchain_installed: true, ..missing };
        assert_eq!(watch.note(id, &there), ToolsNews::Ready);
        assert!(!watch.failed.contains(&id));
        let gone = ModsStatus { toolchain_installed: false, ..there };
        assert_eq!(watch.note(id, &gone), ToolsNews::Nothing, "tools taken away again are not fetched over and over");
        assert!(watch.failed.contains(&id));
    }

    #[test]
    fn a_press_is_the_only_ask_for_missing_tools_and_no_ask_when_they_are_there() {
        let id = GameId::Wuwa;
        let missing = ModsStatus { game_enabled: true, toolchain_installed: false, ..status() };
        let there = ModsStatus { toolchain_installed: true, ..missing.clone() };
        let mut watch = ToolsWatch::default();
        watch.failed.insert(id);
        watch.pressed(id);
        assert!(!watch.failed.contains(&id));
        assert_eq!(watch.note(id, &missing), ToolsNews::Nothing, "the status read before the press asks for nothing");
        let mut watch = ToolsWatch::default();
        watch.pressed(id);
        assert_eq!(watch.note(id, &there), ToolsNews::Nothing);
        assert_eq!(watch.note(id, &missing), ToolsNews::Fetch, "tools lost later are fetched");
    }

    #[test]
    fn tools_are_ready_when_installed_or_not_needed_and_fail_only_after_a_fetch_ends() {
        let missing = ModsStatus { toolchain_installed: false, ..status() };
        assert_eq!(tools_state(&missing, false), ToolsState::Getting);
        assert_eq!(tools_state(&missing, true), ToolsState::Failed);
        let unfetched = ModsStatus { tools_failed: true, ..missing.clone() };
        assert_eq!(tools_state(&unfetched, false), ToolsState::Failed);
        let fetching = ModsStatus { tools_installing: true, ..missing };
        assert_eq!(tools_state(&fetching, true), ToolsState::Getting);
        assert_eq!(tools_state(&ModsStatus { toolchain_installed: true, ..status() }, true), ToolsState::Ready);
        assert_eq!(tools_state(&paks(), true), ToolsState::Ready);
    }

    #[test]
    fn the_status_line_says_off_the_tools_or_the_mods_on_with_the_loader() {
        let off = ModsStatus { game_enabled: false, toolchain_installed: true, ..status() };
        assert_eq!(status_line(&off, ToolsState::Ready, (1, 2), false), "Mods are off");
        let on = ModsStatus { game_enabled: true, ..off };
        assert_eq!(status_line(&on, ToolsState::Getting, (0, 0), false), "Getting WWMI ready…");
        assert_eq!(status_line(&on, ToolsState::Failed, (0, 0), false), "Couldn't get WWMI");
        assert_eq!(status_line(&on, ToolsState::Ready, (0, 0), false), "No mods yet · WWMI 0.9.1");
        assert_eq!(status_line(&on, ToolsState::Ready, (1, 1), false), "1 of 1 mod on · WWMI 0.9.1");
        assert_eq!(status_line(&on, ToolsState::Ready, (2, 5), true), "Running · 2 of 5 mods on");
        let nte = ModsStatus { variant: Some("ntepak".to_string()), staging_only: false, ..paks() };
        assert_eq!(status_line(&nte, ToolsState::Ready, (0, 3), false), "0 of 3 mods on · Experimental");
    }

    #[test]
    fn staging_does_not_claim_the_game_loaded_the_selected_mods() {
        let status = ModsStatus { game_enabled: true, kind: "pak".to_string(), ..ModsStatus::default() };
        let status = ModsStatus { staging_only: true, ..status };
        assert_eq!(status_line(&status, ToolsState::Ready, (0, 0), false), "No mods yet · No built-in mod loader");
        let line = "1 of 3 selected · No built-in mod loader";
        assert_eq!(status_line(&status, ToolsState::Ready, (1, 3), false), line);
        assert_eq!(status_line(&status, ToolsState::Ready, (1, 3), true), format!("Running · {line}"));
        let off = ModsStatus { game_enabled: false, ..status };
        assert_eq!(status_line(&off, ToolsState::Ready, (1, 3), false), "Mods are off");
    }

    #[test]
    fn a_saved_cap_outside_the_presets_joins_them_in_order() {
        let values = |options: Vec<(String, String)>| options.into_iter().map(|(value, _)| value).collect::<Vec<_>>();
        assert_eq!(values(cap_options(120.0)), ["90", "120", "144", "165", "240"]);
        assert_eq!(values(cap_options(200.0)), ["90", "120", "144", "165", "200", "240"]);
        assert_eq!(cap_options(144.0)[2].1, "144 FPS");
        let tabbed = tabbed_options("off");
        assert_eq!(values(tabbed.clone()), BACKGROUND_PRESETS);
        assert_eq!(tabbed[0].1, t("settings.fpsUnlock.noCap"));
        assert_eq!(values(tabbed_options("45")), ["off", "10", "30", "60", "45"]);
    }

    #[test]
    fn a_row_names_its_gamebanana_version_or_that_it_came_from_a_file() {
        let mut mod_entry = entry("a", "Hat", true);
        assert_eq!(row_meta(&mod_entry), "Added from a file");
        mod_entry.source = ModSource { kind: ModSourceKind::Gamebanana, ..ModSource::default() };
        assert_eq!(row_meta(&mod_entry), t("mods.row.source.gamebanana"));
        mod_entry.version = Some("1.2".to_string());
        assert_eq!(row_meta(&mod_entry), "GameBanana · v1.2");
    }

    #[test]
    fn only_a_mod_from_gamebanana_has_a_page_to_open() {
        let mut found = entry("a", "Keqing", true);
        assert_eq!(page_of(&found), None);
        found.source = ModSource { kind: ModSourceKind::Gamebanana, gb_mod_id: Some(7.0), ..ModSource::default() };
        assert_eq!(page_of(&found), Some((7, "Keqing".to_string(), None)));
        found.source.gb_mod_id = None;
        assert_eq!(page_of(&found), None);
    }

    #[test]
    fn the_active_profile_counts_live_switches_and_the_others_their_saved_ones() {
        let mods = vec![entry("a", "Hat", true), entry("b", "Bow", false), entry("c", "Cap", true)];
        let mut raid = profile("p", "Raid", &["a", "b", "x"]);
        assert_eq!(on_count(&raid, &mods, true), 1);
        assert_eq!(on_count(&raid, &mods, false), 2);
        raid.off_ids = vec!["a".to_string()];
        assert_eq!(on_count(&raid, &mods, false), 1);
    }

    #[test]
    fn the_add_button_counts_the_picks() {
        assert_eq!(add_label(0), "Add mods");
        assert_eq!(add_label(1), "Add 1 mod");
        assert_eq!(add_label(3), "Add 3 mods");
    }

    #[test]
    fn a_taken_name_ignores_case_and_the_spaces_around_it() {
        let profiles = vec![profile("p1", "Main", &[]), profile("p2", "Raid", &[])];
        assert!(name_taken(&profiles, " main ") && name_taken(&profiles, "RAID"));
        assert!(!name_taken(&profiles, "Exploration"));
    }

    #[test]
    fn an_applied_profile_reports_only_its_failures() {
        assert_eq!(apply_failures(&ApplyProfileResult::default()), None);
        let failed = vec![ModFailure { folder_name: "Hat".to_string(), error: "Locked".to_string() }];
        let result = ApplyProfileResult { failed, ..ApplyProfileResult::default() };
        assert_eq!(apply_failures(&result).as_deref(), Some("Hat: Locked"));
    }

    #[test]
    fn the_face_follows_the_master_switch_and_browse_needs_gamebanana() {
        assert_eq!(face_kind(None), None);
        assert_eq!(face_kind(Some(&status())), Some(FaceKind::OptIn));
        let on = ModsStatus { master_enabled: true, ..status() };
        assert_eq!(face_kind(Some(&on)), Some(FaceKind::Mods));
        assert!(has_gamebanana(&status(), GameId::Wuwa) && !has_gamebanana(&status(), GameId::Zzz));
        assert_eq!(shown_tab(ModsTab::Browse, true), ModsTab::Browse);
        assert_eq!(shown_tab(ModsTab::Browse, false), ModsTab::Installed);
    }

    #[test]
    fn only_switches_choices_and_milliseconds_draw_as_loader_rows() {
        let row = |id: &str, kind| LoaderSetting { id: id.to_string(), kind, ..LoaderSetting::default() };
        let rows = [
            row("a", LoaderSettingKind::Bool),
            row("b", LoaderSettingKind::Key),
            row("c", LoaderSettingKind::Millis),
            row("d", LoaderSettingKind::Choice),
        ];
        let drawn: Vec<String> = drawn_loader_rows(&rows).into_iter().map(|row| row.id).collect();
        assert_eq!(drawn, ["a", "c", "d"]);
        let props = millis_props(&LoaderSetting { min: Some(50.0), ..row("c", LoaderSettingKind::Millis) }, false);
        assert_eq!((props.min, props.max, props.zero_label.as_str(), props.disabled), (50, 10_000, "0", true));
    }

    #[test]
    fn the_strip_lists_the_capable_games_with_their_short_names() {
        let games = opt_in_games(&status());
        assert_eq!(games[0], OptInGame { id: GameId::Wuwa, variant: "wwmi".to_string() });
        assert_eq!(games.len(), 3);
        assert_eq!(short_name(GameId::Wuwa), "WW");
        for id in GameId::ALL {
            assert!(!short_name(id).is_empty());
        }
    }

    #[test]
    fn the_page_reads_nothing_again_when_every_read_of_its_game_is_in() {
        let mut stores = Stores::default();
        assert!(!already_loaded(&stores, GameId::Wuwa));
        stores.mods.status = Some(ModsStatus { toolchain_installed: true, ..status() });
        stores.mods.loaded_game = Some("wuwa".to_string());
        stores.profiles.loaded_game = Some("wuwa".to_string());
        assert!(!already_loaded(&stores, GameId::Wuwa), "the loader settings are not in yet");
        stores.overlay.loader.insert(GameId::Wuwa, Vec::new());
        assert!(already_loaded(&stores, GameId::Wuwa));
        assert!(!already_loaded(&stores, GameId::Zzz));
        stores.mods.requested_game = Some("zzz".to_string());
        assert!(!already_loaded(&stores, GameId::Wuwa), "another game's read is on its way");
        stores.mods.requested_game = Some("wuwa".to_string());
        assert!(already_loaded(&stores, GameId::Wuwa));
    }

    // ------------ Files And Updates Tests ------------
    // Which dropped files count as mods and which updates the Library lists.

    #[test]
    fn only_zip_7z_and_rar_files_are_imported() {
        assert!(is_archive("C:\\Mods\\Hat.ZIP") && is_archive("a.7z") && is_archive("b.rar"));
        assert!(!is_archive("c.txt") && !is_archive("zip"));
    }

    #[test]
    fn updates_list_only_this_games_installed_mods() {
        let update = |id: &str| ModUpdate { mod_id: id.to_string(), ..ModUpdate::default() };
        let mods = vec![entry("a", "Hat", true)];
        let listed = updates_for(&[update("a"), update("gone")], true, &mods);
        assert_eq!(listed.iter().map(|u| u.mod_id.as_str()).collect::<Vec<_>>(), ["a"]);
        assert!(updates_for(&[update("a")], false, &mods).is_empty());
    }

    // ------------ Mod Row Parts Tests ------------
    // Name order, a profile's members and the search, and the stripes a thumbnail shows without a picture.

    fn by_name(list: &[ModEntry]) -> Vec<ModEntry> {
        name_order_of(list).into_iter().map(|at| list[at].clone()).collect()
    }

    #[test]
    fn names_sort_without_case_and_lowercase_first_on_a_tie() {
        let sorted = by_name(&[entry("1", "beta", true), entry("2", "Alpha", true), entry("3", "alpha", true)]);
        let names: Vec<&str> = sorted.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(names, ["alpha", "Alpha", "beta"]);
    }

    #[test]
    fn mods_list_in_the_picked_order_and_by_name_where_it_finds_no_difference() {
        let mut stores = Stores::default();
        let made = |id: &str, enabled: bool, (added_at, updated_at): (i64, i64), size: f64| ModEntry {
            added_at,
            updated_at,
            size_bytes: Some(size),
            ..entry(id, id, enabled)
        };
        let mods = vec![
            made("cap", true, (1, 9), 5.0),
            made("bow", false, (3, 3), 9.0),
            made("arc", false, (2, 9), 5.0),
            entry("dot", "dot", true),
        ];
        stores.mods.apply_fetched("wuwa", ModsStatus::default(), Some(mods));
        let mut listed = |sort: &str| {
            stores.settings.values.insert(SORT_SETTING.to_string(), sort.to_string());
            listed_mods(&stores).iter().map(|m| m.name.clone()).collect::<Vec<_>>()
        };
        assert_eq!(listed("name"), ["arc", "bow", "cap", "dot"]);
        assert_eq!(listed("updated"), ["arc", "cap", "bow", "dot"]);
        assert_eq!(listed("added"), ["bow", "arc", "cap", "dot"]);
        assert_eq!(listed("size"), ["bow", "arc", "cap", "dot"]);
        assert_eq!(listed("on"), ["cap", "dot", "arc", "bow"]);
        assert_eq!(listed("something newer"), ["arc", "bow", "cap", "dot"]);
        let props = sort_props(&stores);
        assert_eq!((props.value.as_str(), props.options.len()), ("name", SORTS.len()));
    }

    #[test]
    fn the_question_where_new_mods_go_names_one_and_counts_more_and_ticks_the_picked_profiles() {
        let (one, two) = (entry("a", "Keqing", true), entry("b", "Bow", true));
        assert_eq!(place_subtitle(&[&one]), "Keqing");
        assert_eq!(place_subtitle(&[&one, &two]), "2 new mods");
        let mut stores = Stores::default();
        stores.profiles.profiles = vec![profile("p", "Main", &["a"]), profile("q", "Co-op", &["a", "b"])];
        stores.profiles.active_id = "p".to_string();
        let rows = place_views(&stores, &HashSet::from(["p".to_string()]));
        let shown: Vec<_> = rows.iter().map(|row| (row.name.as_str(), row.meta.as_str())).collect();
        assert_eq!(shown, [("Main", "1 mod · in use"), ("Co-op", "2 mods")]);
        let states: Vec<_> = rows.iter().map(|row| row.state).collect();
        assert_eq!(states, [PickState::Free(true), PickState::Free(false)]);
    }

    #[test]
    fn members_are_the_profiles_installed_mods_by_name_and_the_search_narrows_them() {
        let mods = vec![entry("a", "Zed", true), entry("b", "Bow", true), entry("c", "Cap", true)];
        let shown = profile("p", "Main", &["a", "b", "x"]);
        let found = profile_members(&by_name(&mods), Some(&shown), "");
        assert_eq!(found.members.iter().map(|m| m.mod_id.as_str()).collect::<Vec<_>>(), ["b", "a"]);
        assert_eq!(profile_members(&by_name(&mods), Some(&shown), "ze").shown.len(), 1);
        let mut store = crate::views::store::ModsStore::default();
        store.apply_fetched("wuwa", ModsStatus::default(), Some(mods.clone()));
        let names: Vec<&str> = store.by_name().iter().map(|m| m.name.as_str()).collect();
        assert_eq!(names, ["Bow", "Cap", "Zed"]);
        store.mods.push(entry("d", "Arc", true));
        assert_eq!(store.by_name()[0].name, "Arc");
        assert!(matches!(stripes(), Fill::Stripes { angle, .. } if angle == 135.0));
    }

    // ------------ Frame Rate Rules Tests ------------
    // What the live status and a change do to the config, the target range, and the tabbed-out choice both ways.

    fn config() -> FpsUnlock {
        FpsUnlock { supported: true, enabled: true, applies_next_launch: true, ..FpsUnlock::default() }
    }

    #[test]
    fn an_attached_status_clears_the_next_launch_note_and_a_failure_keeps_it() {
        let status = |state, error: Option<&str>| FpsUnlockStatus {
            game_id: "genshin".to_string(),
            state,
            error: error.map(str::to_string),
        };
        let attached = heard(config(), &status(FpsUnlockState::Attaching, None));
        assert_eq!((attached.session.state, attached.applies_next_launch), (FpsUnlockState::Attaching, false));
        let failed = heard(config(), &status(FpsUnlockState::Failed, Some("No access.")));
        assert_eq!(failed.session, FpsSession { state: FpsUnlockState::Failed, error: Some("No access.".to_string()) });
        assert!(failed.applies_next_launch);
    }

    #[test]
    fn a_change_merges_only_the_fields_it_names_and_the_tabbed_choice_reads_both_ways() {
        let patch = FpsUnlockPatch { target_fps: Some(144.0), ..FpsUnlockPatch::default() };
        let next = patched(config(), &patch);
        assert_eq!((next.target_fps, next.enabled, next.background_fps), (144.0, true, 30.0));
        assert_eq!((clamped_target(10.0), clamped_target(500.0), clamped_target(144.0)), (30.0, 360.0, 144.0));
        let mut shown = config();
        assert_eq!(tabbed_value(&shown), "off");
        (shown.power_save, shown.background_fps) = (true, 10.0);
        assert_eq!(tabbed_value(&shown), "10");
        let capped = tabbed_patch("60").map(|patch| (patch.power_save, patch.background_fps));
        assert_eq!(capped, Some((Some(true), Some(60.0))));
        assert_eq!(tabbed_patch("fast"), None);
        assert_eq!((whole(360.0), whole(2.5)), ("360".to_string(), "2.5".to_string()));
    }
}
