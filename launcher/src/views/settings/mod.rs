// ------------ Settings ------------
// The Settings page and its tabs: the setting rows, Appearance and Overlay. The Games and Launcher tabs are in
// settings_games.rs.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::Duration;

use peebify_ui::event::{Access, Event, Focus, Hit, Input, Key, Role};
use peebify_ui::field::{self, FieldLook};
use peebify_ui::glass::GlassLook;
use peebify_ui::image::{Fit, ImageLook, Source};
use peebify_ui::look::{
    Align, Border, BoxLook, Clip, Columns, Content, Corners, Dim, Direction, Display, Edges, Fill, Position, Shadow,
    Sides, Style,
};
use peebify_ui::motion::reduced;
use peebify_ui::path::{PathLook, Shape};
use peebify_ui::runs::Trim;
use peebify_ui::scene::{NodeId, Property, Scene};
use peebify_ui::scroll::{self, Axis, Bar, ScrollLook};
use peebify_ui::spring::Motion;
use peebify_ui::stage::Stage;
use peebify_ui::{focus, window, Color, Rect};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{VK_END, VK_ESCAPE, VK_HOME, VK_LEFT, VK_RIGHT};

use crate::views::actions::{media_look, warm_appearance};
use crate::views::app::{self, Cx, Screens};
use crate::views::assets::{
    self, css, fade, icon_src_for, list_in, list_out, wallpaper_for, Change, MediaSrc, ALERT_TRIANGLE, BELL,
    BRAND_DISCORD, BRAND_X, BRAND_YOUTUBE, CHECK, CHEVRON_DOWN, CHEVRON_UP, CLOCK_4, FADE_MS, FOLDER_OPEN, GAMEPAD_2,
    HOVER_MS, INFO, KEYBOARD, LAYOUT_TWEEN, LOADER_2, MESSAGE_CIRCLE, MIC, MINUS, NEWSPAPER, PLAY, REFRESH_CW,
    ROTATE_CCW, SETTINGS, SPRING_THUMB, SQUARE, USERS, USER_ROUND, VOLUME_2, X,
};
use crate::views::data::{
    self, game, game_color, is_game_color, section, setting, Choices, GameId, Kind, Setting, SettingOption,
    SettingText, SettingsCategory, GAMES, SETTINGS_SECTIONS,
};
use crate::views::events::{accelerator_of, capture_hint, Keys, KeysProps, ShortcutCapture};
use crate::views::ipc::{
    audio_track_label, channel_label, choose_capture_folder, discord_clients, get_loader_settings, get_overlay_config,
    hotkey_label, open_capture_folder, open_logs_folder, reset_capture_folder, save_diagnostics, select_game_icon_file,
    select_wallpaper_file, set_loader_setting, set_overlay_hotkey, set_setting, toggled_audio_tracks,
    wipe_launcher_data, DiscordClient, LoaderSetting, LoaderSettingKind, MediaSlice, MediaType, OverlayAudioTrack,
    OverlayConfig, SettingValue,
};
use crate::views::home::news_open;
use crate::views::layout::rail_nav;
use crate::views::menus::{
    ColorOut, ColorPopover, ColorProps, Fold, Hint, HintProps, Placement, Select, SelectProps, NARROW,
};
use crate::views::settings_games::{
    CardRow, Control, GameBanner, GameMaintenance, GameRegion, GameStorage, LauncherTab, LibraryPanel, Picked,
};
use crate::views::shaders::{GameShaders, ShaderSlots};
use crate::views::store::{
    self, set_game_icon, set_playtime_color, set_settings_game, set_wallpaper, Changed, Confirm, Held, Notice,
    NotifType, Stores, View,
};
use crate::views::text::{self, fmt_date, fmt_hm, now_ms, t, tv, Arg, DateParts};
use crate::views::widgets::{
    activated, flow, ink_to, label, lit, plain_box, plain_text, plant_icon, plate, pressable, ActionButton, BoxProps,
    ButtonProps, CardProps, CrossfadeMedia, CrossfadeProps, GroupBox, GroupLabel, GroupProps, Icon, Ink, LabelProps,
    MediaOut, SegmentProps, SegmentedControl, SettingCard, SettingsGroup, Size, Toggle, ToggleProps, Variant,
};
use crate::views::{
    accent_grad, black, white, Recipe, ACCENT_B, LEADING_SNUG, RADIUS_KEY, RADIUS_SMALL, RADIUS_TILE, RADIUS_TINY,
    RADIUS_UI, RAIL, SETTINGS_LIBRARY, SHADOW_2XL, START,
};

// ------------ Settings Page ------------
// The Settings tab with its tab strip, the chosen tab fading in underneath, the setting groups drawn from the settings
// table, the slots the other settings screens fill, and the game banner at the top of the Games tab.

const DISCORD_ROW: &str = "discordAccount";
const HOME_GROUP: &str = "settings.groups.homeScreen";
const SIDEBAR_GROUP: &str = "settings.groups.sidebar";
const SIDEBAR_HINT: &str = "settings.appearance.sidebarHint";
const CONTENT_MAX: f32 = 1260.0;
const SECTION_GAP: f32 = 28.0;
const ENTER_LAG_MS: u64 = 30;
const LIBRARY_WIDE: f32 = 292.0;
const LIBRARY_NARROW: f32 = 240.0;
const SCROLL: ScrollLook = ScrollLook { axis: Axis::Vertical, bar: Bar::Hover(6.0), fade: 0.0, contain: true };
const TAB_INK: Ink = Ink { rest: white(0.6), hover: white(0.8) };

// Tells whether every part must see the event, which holds for focus moves and frames.
pub fn everyone(event: &Event) -> bool {
    matches!(event, Event::Focus { .. } | Event::Frame(_))
}

// ------------ Slots ------------
// Where the other settings screens go. This page plants a holder for each where the web puts the component, and
// `part_for` plants the screen that fills it.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Slot {
    Overlay,
    HomeScreen,
    Artwork,
    Colors,
    Library,
    Region,
    Storage,
    Maintenance,
}

pub enum Part {
    Overlay(Box<OverlayPanel>),
    HomeScreen(Box<HomeScreenGroup>),
    Artwork(Box<GameArtwork>),
    Colors(Box<GameColorsCard>),
    Library(Box<LibraryPanel>),
    Region(Box<GameRegion>),
    Storage(Box<GameStorage>),
    Maintenance(Box<GameMaintenance>),
}

impl Part {
    // Returns the stores whose changes the part in this slot redraws for.
    fn reads(&self) -> Changed {
        match self {
            Part::Overlay(_) => OverlayPanel::reads(),
            Part::HomeScreen(_) => HomeScreenGroup::reads(),
            Part::Artwork(_) => GameArtwork::reads(),
            Part::Colors(_) => GameColorsCard::reads(),
            Part::Library(_) => LibraryPanel::reads(),
            Part::Region(_) => GameRegion::reads(),
            Part::Storage(_) => GameStorage::reads(),
            Part::Maintenance(_) => GameMaintenance::reads(),
        }
    }

    // Passes the change to the part, skipping it when none of its stores changed.
    pub fn update(&mut self, cx: &mut Cx, changed: Changed) {
        if !changed.meets(self.reads()) {
            return;
        }
        match self {
            Part::Overlay(part) => part.update(cx, changed),
            Part::HomeScreen(part) => part.update(cx, changed),
            Part::Artwork(part) => part.update(cx, changed),
            Part::Colors(part) => part.update(cx, changed),
            Part::Library(part) => part.update(cx, changed),
            Part::Region(part) => part.update(cx, changed),
            Part::Storage(part) => part.update(cx, changed),
            Part::Maintenance(part) => part.update(cx, changed),
        }
    }

    // Passes the event to the part and tells whether it took it.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        match self {
            Part::Overlay(part) => part.event(cx, event),
            Part::HomeScreen(part) => part.event(cx, event),
            Part::Artwork(part) => part.event(cx, event),
            Part::Colors(part) => part.event(cx, event),
            Part::Library(part) => part.event(cx, event),
            Part::Region(part) => part.event(cx, event),
            Part::Storage(part) => part.event(cx, event),
            Part::Maintenance(part) => part.event(cx, event),
        }
    }

    // Removes the part from the scene.
    pub fn remove(self, cx: &mut Cx) {
        match self {
            Part::Overlay(part) => part.remove(cx),
            Part::HomeScreen(part) => part.remove(cx),
            Part::Artwork(part) => part.remove(cx),
            Part::Colors(part) => part.remove(cx),
            Part::Library(part) => part.remove(cx),
            Part::Region(part) => part.remove(cx),
            Part::Storage(part) => part.remove(cx),
            Part::Maintenance(part) => part.remove(cx),
        }
    }
}

// Plants the settings screen that fills the slot.
fn part_for(cx: &mut Cx, slot: Slot, parent: NodeId) -> Part {
    match slot {
        Slot::Overlay => Part::Overlay(Box::new(OverlayPanel::plant(cx, parent))),
        Slot::HomeScreen => Part::HomeScreen(Box::new(HomeScreenGroup::plant(cx, parent))),
        Slot::Artwork => Part::Artwork(Box::new(GameArtwork::plant(cx, parent))),
        Slot::Colors => Part::Colors(Box::new(GameColorsCard::plant(cx, parent))),
        Slot::Library => Part::Library(Box::new(LibraryPanel::plant(cx, parent))),
        Slot::Region => Part::Region(Box::new(GameRegion::plant(cx, parent))),
        Slot::Storage => Part::Storage(Box::new(GameStorage::plant(cx, parent))),
        Slot::Maintenance => Part::Maintenance(Box::new(GameMaintenance::plant(cx, parent))),
    }
}

// Returns a column style with the given gap between children.
fn stack(gap: f32) -> Style {
    Style { direction: Direction::Column, gap: (0.0, gap), ..flow() }
}

// Plants a holder column in the parent and the slot's screen inside it.
fn hold(cx: &mut Cx, parent: NodeId, slot: Slot) -> Part {
    let node = cx.scene().map_or(parent, |scene| {
        let node = scene.add(parent, Content::Group);
        scene.set_style(node, stack(SECTION_GAP));
        node
    });
    part_for(cx, slot, node)
}

// ------------ Setting Groups ------------
// A tab's settings in table order, one box per run of rows sharing a group, its heading the group's name. The
// Discord account row is drawn here rather than by the generic row.

// Splits a tab's settings into runs of rows that share a group, in table order.
pub fn grouped(settings: &'static [Setting]) -> Vec<(Option<&'static str>, Vec<&'static Setting>)> {
    let mut out: Vec<(Option<&'static str>, Vec<&'static Setting>)> = Vec::new();
    for setting in settings {
        match out.last_mut() {
            Some((name, items)) if *name == setting.group => items.push(setting),
            _ => out.push((setting.group, vec![setting])),
        }
    }
    out
}

enum Row {
    Plain(SettingRow),
    Discord(DiscordAccountRow),
}

struct Group {
    name: Option<&'static str>,
    hint: Option<&'static str>,
    view: SettingsGroup,
    rows: Vec<Row>,
}

// Returns the group box's translated heading and hint.
fn group_props(group: &Group) -> GroupProps {
    GroupProps { label: group.name.map(t), hint: group.hint.map(t) }
}

pub struct Groups {
    groups: Vec<Group>,
}

impl Groups {
    // Plants a box for each included group with its rows, drawing the Discord account row itself.
    pub fn plant(
        cx: &mut Cx,
        parent: NodeId,
        settings: &'static [Setting],
        include: impl Fn(Option<&str>) -> bool,
        hint: Option<&'static str>,
    ) -> Groups {
        let mut groups = Vec::new();
        for (name, items) in grouped(settings).into_iter().filter(|(name, _)| include(*name)) {
            let mut group =
                Group { name, hint, view: SettingsGroup::plant(cx, parent, GroupProps::default()), rows: Vec::new() };
            group.view.set(cx, group_props(&group));
            let body = group.view.body.node;
            for setting in items {
                let row = if setting.id == DISCORD_ROW {
                    DiscordAccountRow::plant(cx, body, setting).map(Row::Discord)
                } else {
                    Some(Row::Plain(SettingRow::plant(cx, body, setting)))
                };
                group.rows.extend(row);
            }
            groups.push(group);
        }
        Groups { groups }
    }

    // Relabels the groups on a language change and redraws rows whose stores changed.
    pub fn update(&mut self, cx: &mut Cx, changed: Changed) {
        for group in &mut self.groups {
            if changed.meets(Changed::LANGUAGE) {
                let props = group_props(group);
                group.view.set(cx, props);
            }
            for row in &mut group.rows {
                match row {
                    Row::Plain(row) if changed.meets(SettingRow::reads()) => row.update(cx),
                    Row::Discord(row) if changed.meets(DiscordAccountRow::reads()) => row.update(cx),
                    _ => {}
                }
            }
        }
    }

    // Offers the event to each row and stops at the first that takes it, unless every row must see it.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        let all = everyone(event);
        let mut took = false;
        for row in self.groups.iter_mut().flat_map(|group| group.rows.iter_mut()) {
            took |= match row {
                Row::Plain(row) => row.event(cx, event),
                Row::Discord(row) => row.event(cx, event),
            };
            if took && !all {
                return true;
            }
        }
        took
    }

    // Removes every row and group box.
    pub fn remove(self, cx: &mut Cx) {
        for group in self.groups {
            for row in group.rows {
                match row {
                    Row::Plain(row) => row.remove(cx),
                    Row::Discord(row) => row.remove(cx),
                }
            }
            group.view.remove(cx);
        }
    }

    // Returns the Discord account row when one of the groups holds it.
    fn discord(&mut self) -> Option<&mut DiscordAccountRow> {
        self.groups.iter_mut().flat_map(|group| group.rows.iter_mut()).find_map(|row| match row {
            Row::Discord(row) => Some(row),
            Row::Plain(_) => None,
        })
    }
}

// ------------ Tab Strip ------------
// The row of tabs at the top of Settings, from the settings table, with an underline that slides on the thumb spring.
// The underline lands without moving the first time, and the arrows, Home and End pick tabs as they move.

// Returns an absolutely placed style with the given inset and size.
pub(super) fn absolute(inset: Edges<Dim>, size: (Dim, Dim)) -> Style {
    Style { position: Position::Absolute, inset, size, ..Style::default() }
}

// Returns the tab an arrow, Home or End key moves to, wrapping at the ends.
pub fn tab_key_target(vk: u16, index: usize, count: usize) -> Option<usize> {
    let last = count.checked_sub(1)?;
    match vk {
        vk if vk == VK_RIGHT => Some(if index >= last { 0 } else { index + 1 }),
        vk if vk == VK_LEFT => Some(if index == 0 || index > last { last } else { index - 1 }),
        vk if vk == VK_HOME => Some(0),
        vk if vk == VK_END => Some(last),
        _ => None,
    }
}

// Returns the settings sections that have a tab, in table order.
pub fn tabs() -> Vec<(SettingsCategory, data::Tab)> {
    SETTINGS_SECTIONS.iter().filter_map(|section| section.tab.map(|tab| (section.category, tab))).collect()
}

struct TabButton {
    cat: SettingsCategory,
    label_key: &'static str,
    node: NodeId,
    icon: Option<(&'static [&'static str], NodeId)>,
    text: NodeId,
    rect: Option<Rect>,
    hovered: bool,
}

struct TabStrip {
    node: NodeId,
    tabs: Vec<TabButton>,
    underline: Option<NodeId>,
    width: Option<f32>,
    edges: Option<(f32, f32)>,
    active: SettingsCategory,
}

// Returns the underline's left and right insets under a tab.
fn underline_edges(tab: Rect, strip: f32) -> (f32, f32) {
    (tab.x, tab.x + tab.w - strip)
}

impl TabStrip {
    // Plants the tab strip with a button for each tab and shades them.
    fn plant(scene: &mut Scene, parent: NodeId, active: SettingsCategory) -> TabStrip {
        let sides = Sides { top: false, right: false, bottom: true, left: false };
        let rule = BoxLook {
            border: Some(Border { width: 1.0, color: white(0.08), sides, dashed: false }),
            ..BoxLook::default()
        };
        let node = scene.add(parent, Content::Box(rule));
        let padding = Edges { bottom: 1.0, ..Edges::all(0.0) };
        scene.set_style(node, Style { align: Align::Center, gap: (4.0, 0.0), padding, ..flow() });
        scene.set_input(node, Input { focus: Focus::Group, ..Input::default() });
        scene.set_access(node, Access::new(Role::TabList, ""));
        scene.watch_size(node, true);
        let mut buttons = Vec::new();
        for (cat, tab) in tabs() {
            let button = scene.add(node, plain_box());
            let padding = Edges { top: 9.0, right: 14.0, bottom: 11.0, left: 14.0 };
            scene.set_style(button, Style { align: Align::Center, gap: (7.0, 0.0), padding, shrink: 0.0, ..flow() });
            scene.set_input(button, pressable(Focus::Item, false));
            scene.watch_size(button, true);
            let icon = assets::lucide(tab.icon).map(|shape| {
                let icon = plant_icon(scene, button, Icon { shape, size: 16.0, spin: false }, white(1.0));
                (shape, icon)
            });
            let text = scene.add(button, plain_text());
            scene.set_style(text, flow());
            buttons.push(TabButton { cat, label_key: tab.label, node: button, icon, text, rect: None, hovered: false });
        }
        let strip = TabStrip { node, tabs: buttons, underline: None, width: None, edges: None, active };
        for at in 0..strip.tabs.len() {
            strip.shade(scene, at);
        }
        strip
    }

    // Draws a tab's words, icon and accessible state for whether it is picked or hovered.
    fn shade(&self, scene: &mut Scene, at: usize) {
        let Some(tab) = self.tabs.get(at) else {
            return;
        };
        let on = tab.cat == self.active;
        let ink = if on { Ink::fixed(white(1.0)) } else { TAB_INK };
        let color = ink.drawn(tab.hovered);
        let words = t(tab.label_key);
        let font = super::sans(13.0, if on { 600 } else { 500 });
        scene.set_content(tab.text, Content::Text(label(&words, font, color)));
        if let Some((shape, icon)) = tab.icon {
            scene.set_content(icon, Content::Path(crate::views::widgets::glyph(shape, color)));
        }
        let position = Some((at + 1, self.tabs.len()));
        scene.set_access(tab.node, Access { selected: Some(on), position, ..Access::new(Role::Tab, &words) });
        ink_to(scene, tab.node, ink, tab.hovered);
    }

    // Marks the tab as picked, shades every tab and moves the underline.
    fn pick(&mut self, scene: &mut Scene, cat: SettingsCategory) {
        if cat == self.active {
            return;
        }
        self.active = cat;
        for at in 0..self.tabs.len() {
            self.shade(scene, at);
        }
        self.aim(scene);
    }

    // Slides the underline under the picked tab, planting it in place the first time.
    fn aim(&mut self, scene: &mut Scene) {
        let target = self.tabs.iter().find(|tab| tab.cat == self.active).and_then(|tab| tab.rect).zip(self.width);
        let Some((rect, width)) = target else {
            if let Some(underline) = self.underline.take() {
                scene.remove(underline);
            }
            self.edges = None;
            return;
        };
        let to = underline_edges(rect, width);
        match (self.underline, self.edges) {
            (Some(underline), Some(from)) if from != to => {
                scene.animate(underline, &[(Property::EdgeLeft, to.0), (Property::EdgeRight, to.1)], SPRING_THUMB);
            }
            (Some(_), _) => {}
            (None, _) => {
                let underline = scene.add(self.node, Content::Box(plate(white(1.0), None, 0.0)));
                let inset = Edges { top: Dim::Auto, right: Dim::Px(0.0), bottom: Dim::Px(0.0), left: Dim::Px(0.0) };
                scene.set_style(underline, absolute(inset, (Dim::Auto, Dim::Px(2.0))));
                scene.set_input(underline, Input { hit: Hit::None, ..Input::default() });
                scene.set(underline, Property::EdgeLeft, to.0);
                scene.set(underline, Property::EdgeRight, to.1);
                self.underline = Some(underline);
            }
        }
        self.edges = Some(to);
    }

    // Tracks tab sizes and hover and returns the tab picked by click, keyboard focus or arrow keys.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> (bool, Option<SettingsCategory>) {
        match event {
            Event::Sized { node, rect } => {
                if *node == self.node {
                    self.width = Some(rect.w);
                } else if let Some(tab) = self.tabs.iter_mut().find(|tab| tab.node == *node) {
                    tab.rect = Some(*rect);
                } else {
                    return (false, None);
                }
                if let Some(scene) = cx.scene() {
                    self.aim(scene);
                }
                (true, None)
            }
            Event::Hover { node, on } => {
                let Some(at) = self.tabs.iter().position(|tab| tab.node == *node) else {
                    return (false, None);
                };
                self.tabs[at].hovered = *on;
                if let Some(scene) = cx.scene() {
                    self.shade(scene, at);
                }
                (true, None)
            }
            Event::Focus { node: Some(node), keyboard: true } => {
                (false, self.tabs.iter().find(|tab| tab.node == *node && tab.cat != self.active).map(|tab| tab.cat))
            }
            Event::Key(key) if key.down => {
                let Some(scene) = cx.scene() else {
                    return (false, None);
                };
                let focused = focus::focused(scene);
                let Some(at) = self.tabs.iter().position(|tab| Some(tab.node) == focused) else {
                    return (false, None);
                };
                let Some(next) = tab_key_target(key.vk, at, self.tabs.len()) else {
                    return (false, None);
                };
                focus::focus(scene, Some(self.tabs[next].node), true);
                (true, Some(self.tabs[next].cat))
            }
            _ => match self.tabs.iter().find(|tab| activated(cx, tab.node, event)) {
                Some(tab) => (true, Some(tab.cat)),
                None => (false, None),
            },
        }
    }

    // Redraws every tab's words, for a language change.
    fn relabel(&self, scene: &mut Scene) {
        for at in 0..self.tabs.len() {
            self.shade(scene, at);
        }
    }

    // Returns the tab button for the category.
    fn tab_of(&self, cat: SettingsCategory) -> Option<NodeId> {
        self.tabs.iter().find(|tab| tab.cat == cat).map(|tab| tab.node)
    }
}

// ------------ Tab Panels ------------
// Each tab is centred up to 1,260 px, and Overlay, Launcher, Appearance and Games add their own pieces.

struct Panel {
    cat: SettingsCategory,
    node: NodeId,
    groups: Vec<Groups>,
    parts: Vec<Part>,
    banner: Option<GameBanner>,
    library: Option<NodeId>,
    launcher: Option<LauncherTab>,
    shaders: Option<GameShaders>,
}

// Returns the library column's width, narrower when the window is at 1,100 px or below.
pub fn library_width(window: f32) -> f32 {
    if window <= SETTINGS_LIBRARY {
        LIBRARY_NARROW
    } else {
        LIBRARY_WIDE
    }
}

impl Panel {
    // Plants what the tab shows in its centred column.
    fn plant(cx: &mut Cx, parent: NodeId, cat: SettingsCategory, width: f32) -> Panel {
        let section = data::section(cat);
        let (node, column) = cx.scene().map_or((parent, parent), |scene| {
            let node = scene.add(parent, Content::Group);
            scene.set_style(node, Style { direction: Direction::Column, align: Align::Center, shrink: 0.0, ..flow() });
            let inner = scene.add(node, Content::Group);
            let style = Style {
                padding: Edges { bottom: 16.0, ..Edges::all(0.0) },
                size: (Dim::Pct(100.0), Dim::Auto),
                max: (Dim::Px(CONTENT_MAX), Dim::Auto),
                ..stack(SECTION_GAP)
            };
            scene.set_style(inner, style);
            (node, inner)
        });
        let mut panel = Panel {
            cat,
            node,
            groups: Vec::new(),
            parts: Vec::new(),
            banner: None,
            library: None,
            launcher: None,
            shaders: None,
        };
        let all = |_: Option<&str>| true;
        match cat {
            SettingsCategory::Overlay => panel.parts.push(hold(cx, column, Slot::Overlay)),
            SettingsCategory::Launcher => panel.launcher = LauncherTab::plant(cx, column, section.settings),
            SettingsCategory::Appearance => {
                panel.parts.push(hold(cx, column, Slot::HomeScreen));
                let sidebar = |name: Option<&str>| name == Some(SIDEBAR_GROUP);
                panel.groups.push(Groups::plant(cx, column, section.settings, sidebar, Some(SIDEBAR_HINT)));
                panel.parts.push(hold(cx, column, Slot::Artwork));
                panel.parts.push(hold(cx, column, Slot::Colors));
                let rest = |name: Option<&str>| name != Some(HOME_GROUP) && name != Some(SIDEBAR_GROUP);
                panel.groups.push(Groups::plant(cx, column, section.settings, rest, None));
            }
            SettingsCategory::Games => panel.plant_games(cx, column, width),
            SettingsCategory::General | SettingsCategory::Mods => {
                panel.groups.push(Groups::plant(cx, column, section.settings, all, None));
            }
        }
        panel
    }

    // Plants the Games tab: its banner, the queue and library column, and the region, storage and maintenance column.
    fn plant_games(&mut self, cx: &mut Cx, column: NodeId, width: f32) {
        self.banner = GameBanner::plant(cx, column);
        let Some(scene) = cx.scene() else {
            return;
        };
        let row = scene.add(column, Content::Group);
        scene.set_style(row, Style { align: Align::Start, gap: (SECTION_GAP, 0.0), ..flow() });
        let left = scene.add(row, Content::Group);
        let right = scene.add(row, Content::Group);
        let min = (Dim::Px(0.0), Dim::Auto);
        scene.set_style(right, Style { grow: 1.0, basis: Dim::Pct(0.0), min, ..stack(SECTION_GAP) });
        let queue = scene.add(left, Content::Group);
        self.library = Some(left);
        self.fit(cx, width);
        self.parts.push(hold(cx, left, Slot::Library));
        self.parts.push(part_for(cx, Slot::Region, right));
        self.parts.push(hold(cx, right, Slot::Storage));
        self.parts.push(hold(cx, right, Slot::Maintenance));
        if let Some(Part::Maintenance(maintenance)) = self.parts.last() {
            let (group, clear) = maintenance.shader_slots();
            self.shaders = Some(GameShaders::plant(cx, ShaderSlots { queue, group, clear }));
        }
    }

    // Sizes the library column to the window width.
    fn fit(&mut self, cx: &mut Cx, width: f32) {
        if let (Some(left), Some(scene)) = (self.library, cx.scene()) {
            let side = Dim::Px(library_width(width));
            scene.set_style(left, Style { size: (side, Dim::Auto), shrink: 0.0, ..stack(0.0) });
        }
    }

    // Lets the tab's groups, parts, banner, Launcher tab and Shaders tab redraw what the turn changed.
    fn update(&mut self, cx: &mut Cx, changed: Changed) {
        for groups in &mut self.groups {
            groups.update(cx, changed);
        }
        for part in &mut self.parts {
            part.update(cx, changed);
        }
        if let (true, Some(banner)) = (changed.meets(GameBanner::reads()), self.banner.as_mut()) {
            banner.update(cx, changed);
        }
        if let Some(launcher) = self.launcher.as_mut() {
            launcher.update(cx, changed);
        }
        if let Some(shaders) = self.shaders.as_mut() {
            shaders.update(cx, changed);
        }
    }

    // Hands an event to the tab's banner, groups, parts and tabs in turn, and tells whether one took it.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        let all = everyone(event);
        let mut took = self.banner.as_mut().is_some_and(|banner| banner.event(cx, event));
        for groups in &mut self.groups {
            if took && !all {
                return true;
            }
            took |= groups.event(cx, event);
        }
        for part in &mut self.parts {
            if took && !all {
                return true;
            }
            took |= part.event(cx, event);
        }
        if !took || all {
            took |= self.launcher.as_mut().is_some_and(|launcher| launcher.event(cx, event));
        }
        if !took || all {
            took |= self.shaders.as_mut().is_some_and(|shaders| shaders.event(cx, event));
        }
        took
    }

    // Removes everything the tab planted from the scene.
    fn remove(self, cx: &mut Cx) {
        if let Some(shaders) = self.shaders {
            shaders.remove(cx);
        }
        for groups in self.groups {
            groups.remove(cx);
        }
        for part in self.parts {
            part.remove(cx);
        }
        if let Some(banner) = self.banner {
            banner.remove(cx);
        }
        if let Some(launcher) = self.launcher {
            launcher.remove(cx);
        }
        cx.drop_node(self.node);
    }
}

// ------------ Page ------------
// The heading and tab strip over the scrolling panel.
// A new tab fades the old panel out over 120 ms before the new one fades in, and the first panel shows at once.

pub struct SettingsPage {
    pub node: NodeId,
    title: NodeId,
    strip: TabStrip,
    scroll: NodeId,
    panel: Option<Panel>,
    leaving: Option<(u32, Panel)>,
    width: f32,
}

impl SettingsPage {
    // Plants the settings page with its heading, tab strip and the picked tab, warming its pictures first.
    pub fn plant(cx: &mut Cx, parent: NodeId) -> Result<SettingsPage, String> {
        let first = cx.stores.session.settings_game;
        let mut ids = vec![first];
        ids.extend(cx.stores.games.installed.iter().copied().filter(|id| *id != first));
        super::settings_games::preload(cx, &ids);
        super::settings_games::warm(cx);
        warm_appearance(cx);
        let active = cx.stores.session.settings_cat;
        let width = window::client(cx.ui, cx.window).w;
        let scene = cx.scene().ok_or_else(|| "the settings page has no window to draw in".to_string())?;
        let node = scene.add(parent, Content::Group);
        let filled = Edges::all(Dim::Px(0.0));
        scene.set_style(
            node,
            Style { position: Position::Absolute, inset: filled, direction: Direction::Column, ..Style::default() },
        );
        scene.watch_size(node, true);
        let top = scene.add(node, Content::Group);
        let padding = Edges { top: 24.0, right: 40.0, bottom: 0.0, left: 40.0 };
        scene.set_style(top, Style { direction: Direction::Column, padding, shrink: 0.0, ..flow() });
        let title = scene.add(top, plain_text());
        let margin = Edges { bottom: Dim::Px(16.0), ..Edges::all(Dim::Px(0.0)) };
        scene.set_style(title, Style { margin, ..flow() });
        let strip = TabStrip::plant(scene, top, active);
        let min = (Dim::Auto, Dim::Px(0.0));
        let area = scene.add(node, Content::Group);
        scene.set_style(area, Style { direction: Direction::Column, grow: 1.0, basis: Dim::Pct(0.0), min, ..flow() });
        let scroll = scene.add(area, Content::Scroll(SCROLL));
        let padding = Edges { top: 24.0, right: 40.0, bottom: 40.0, left: 40.0 };
        scene.set_style(
            scroll,
            Style { direction: Direction::Column, padding, grow: 1.0, basis: Dim::Pct(0.0), min, ..flow() },
        );
        let panel = Panel::plant(cx, scroll, active, width);
        let mut page = SettingsPage { node, title, strip, scroll, panel: Some(panel), leaving: None, width };
        page.dress(cx);
        Ok(page)
    }

    // Relabels on a language change, picks the current tab and starts the switch when it changed.
    pub fn update(&mut self, cx: &mut Cx, changed: Changed) {
        if changed.meets(Changed::LANGUAGE) {
            self.dress(cx);
        }
        let cat = cx.stores.session.settings_cat;
        if let Some(scene) = cx.scene() {
            self.strip.pick(scene, cat);
        }
        if self.panel.as_ref().is_some_and(|panel| panel.cat != cat) {
            self.leave(cx);
        }
        if let Some(panel) = self.panel.as_mut() {
            panel.update(cx, changed);
        }
    }

    // Handles the switch timer, resizes and tab picks, then passes the event to the panel.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        match event {
            Event::Timer(id) if self.leaving.as_ref().is_some_and(|(timer, _)| timer == id) => {
                self.arrive(cx);
                return true;
            }
            Event::Sized { node, .. } if *node == self.node => {
                self.width = window::client(cx.ui, cx.window).w;
                let width = self.width;
                if let Some(panel) = self.panel.as_mut() {
                    panel.fit(cx, width);
                }
                return true;
            }
            _ => {}
        }
        let all = everyone(event);
        let (took, picked) = self.strip.event(cx, event);
        if let Some(cat) = picked {
            store::set_settings_cat(cx.stores, cat);
        }
        if took && !all {
            return true;
        }
        took | self.panel.as_mut().is_some_and(|panel| panel.event(cx, event))
    }

    // Removes the shown panel, any leaving panel and the page.
    pub fn remove(mut self, cx: &mut Cx) {
        if let Some(panel) = self.panel.take() {
            panel.remove(cx);
        }
        if let Some((_, panel)) = self.leaving.take() {
            panel.remove(cx);
        }
        cx.drop_node(self.node);
    }

    // Draws the heading, relabels the tabs and names the panel after its tab.
    fn dress(&mut self, cx: &mut Cx) {
        let tab = self.panel.as_ref().and_then(|panel| self.strip.tab_of(panel.cat));
        let Some(scene) = cx.scene() else {
            return;
        };
        let mut title = label(&t("common.settings"), super::display(24.0, 600), white(1.0));
        title.line_height = super::LEADING_TIGHT;
        scene.set_content(self.title, Content::Text(title));
        self.strip.relabel(scene);
        scene.set_access(self.scroll, Access { labelled_by: tab, ..Access::new(Role::TabPanel, "") });
    }

    // Scrolls to the top and fades the old panel out, then sets a timer for the new one.
    fn leave(&mut self, cx: &mut Cx) {
        let Some(old) = self.panel.take() else {
            return;
        };
        let ms = FADE_MS;
        if let Some(scene) = cx.scene() {
            scroll::scroll_to(scene, self.scroll, 0.0, false);
            scene.set_input(old.node, Input { hit: Hit::None, ..Input::default() });
            scene.animate(old.node, &[(Property::Opacity, 0.0)], fade(ms));
        }
        let timer = cx.timer(Duration::from_millis(u64::from(ms) + ENTER_LAG_MS));
        self.leaving = Some((timer, old));
    }

    // Removes the old panel and fades in the one for the current tab.
    fn arrive(&mut self, cx: &mut Cx) {
        if let Some((_, old)) = self.leaving.take() {
            old.remove(cx);
        }
        let cat = cx.stores.session.settings_cat;
        let panel = Panel::plant(cx, self.scroll, cat, self.width);
        if let Some(scene) = cx.scene() {
            scene.set(panel.node, Property::Opacity, 0.0);
            scene.animate(panel.node, &[(Property::Opacity, 1.0)], fade(FADE_MS));
        }
        self.panel = Some(panel);
        self.dress(cx);
    }

    // Returns the panel being shown, if any.
    fn panel(&mut self) -> Option<&mut Panel> {
        self.panel.as_mut()
    }
}

// ------------ Late Answers ------------
// Replies that arrive after a turn find their piece of the page through the window's screens.

// Finds the Discord account row on the open settings page, for replies that arrive later.
pub fn discord_row(screens: &mut Screens) -> Option<&mut DiscordAccountRow> {
    app::settings_page(screens)?.panel()?.groups.iter_mut().find_map(Groups::discord)
}

// ------------ Setting Rows ------------
// One settings row drawn from the settings table, the controls only settings rows use, and the Discord account
// row that picks where Rich Presence shows.

// ------------ Setting Row ------------
// One settings row drawn from the settings table, and the controls only settings rows use: the number field and the
// expander that opens to show more settings.

const NSFW: &str = "showNsfwMods";
const CLEAR_DATA: &str = "clearData";
const DRAFT_DIGITS: usize = 5;
const MEASURE: f32 = 56.0;
const SELECTION: Color = Color { r: 0, g: 120, b: 215, a: 1.0 };
const CHEVRON_INK: Ink = Ink { rest: white(0.5), hover: white(1.0) };
const CHEVRON_MS: u32 = 200;
const FOCUS_LINE: f32 = 0.15 / 0.85;

// ------------ Row Rules ------------
// A row dims while its parent switch is off, its own rule holds, or for the NSFW mods row, while mods are off.
// A row marked to fold hides instead, and a value the list does not hold (from an older version) is still offered.

// Tells whether a switch setting is on, reading the value the other way for inverted ones.
pub fn setting_on(setting: &Setting, value: &str) -> bool {
    match setting.kind {
        Kind::Toggle { invert } => (value == "true") != invert,
        _ => false,
    }
}

// Returns the value to save for a switch turned on or off, flipped for inverted settings.
fn toggle_value(invert: bool, on: bool) -> &'static str {
    if on != invert {
        "true"
    } else {
        "false"
    }
}

// Tells whether the setting's parent switch exists and is not on.
fn parent_off<'a>(setting: &Setting, value_of: &impl Fn(&str) -> Option<&'a str>) -> bool {
    let parent = setting.parent.and_then(|id| data::setting(id).map(|found| (id, found)));
    parent.is_some_and(|(id, found)| matches!(found.kind, Kind::Toggle { .. }) && value_of(id) != Some("true"))
}

// Tells whether a row is dimmed by its parent, its own disable rule or mods being off for the NSFW row.
pub fn row_disabled<'a>(setting: &Setting, value_of: impl Fn(&str) -> Option<&'a str>, mods_enabled: bool) -> bool {
    parent_off(setting, &value_of) || setting.disabled(&value_of) || (setting.id == NSFW && !mods_enabled)
}

// Tells whether a folding row is hidden because its parent switch is off.
fn row_folded<'a>(setting: &Setting, value_of: impl Fn(&str) -> Option<&'a str>) -> bool {
    setting.folds && parent_off(setting, &value_of)
}

// Returns the options as value and translated label pairs.
fn listed(options: &[SettingOption]) -> Vec<(String, String)> {
    options.iter().map(|option| (option.value.to_string(), option.label.text())).collect()
}

// Returns a dropdown's choices, listing the system language first and then every shipped language.
fn choices(options: Choices) -> Vec<(String, String)> {
    match options {
        Choices::List(options) => listed(options),
        Choices::Languages { system } => {
            let shipped = text::languages().into_iter().map(|language| (language.code, language.name));
            listed(&[system]).into_iter().chain(shipped).collect()
        }
    }
}

// Adds the current value to the choices when the list does not hold it, with its unit beside it.
fn options_for(mut list: Vec<(String, String)>, current: &str, unit: Option<&str>) -> Vec<(String, String)> {
    if !current.is_empty() && !list.iter().any(|(value, _)| value == current) {
        let shown = unit.map_or_else(|| current.to_string(), |unit| format!("{current} {unit}"));
        list.push((current.to_string(), shown));
    }
    list
}

// ------------ Clearing Launcher Data ------------
// Clear data asks first, then shows a toast and a spinning button on every row until the backend is done. Only one
// clear runs at a time.

#[derive(Default)]
struct Wiping(bool);

// Tells whether a launcher data clear is running.
fn wiping(cx: &mut Cx<'_>) -> bool {
    cx.ui.slot::<Wiping>().0
}

// Records whether a data clear is running and marks the settings as changed so rows redraw.
fn set_wiping(cx: &mut Cx<'_>, on: bool) {
    cx.ui.slot::<Wiping>().0 = on;
    cx.stores.changed.insert(Changed::SETTINGS);
}

// Starts clearing launcher data with a toast, doing nothing while a clear is already running.
fn clear_launcher_data(cx: &mut Cx<'_>) {
    if wiping(cx) {
        return;
    }
    set_wiping(cx, true);
    let notice = Notice::new(NotifType::Info, t("settings.clearData.toastTitle"), t("settings.clearData.toastText"));
    cx.stores.notifications.toast(notice, now_ms());
    cx.stores.changed.insert(Changed::NOTIFICATIONS);
    wipe_launcher_data(cx, |cx, _, _| set_wiping(cx, false));
}

// Shows a toast once the diagnostics zip is saved; a failure is already told by the call.
fn tell_diagnostics_saved(cx: &mut Cx<'_>, saved: bool) {
    if !saved {
        return;
    }
    let (title, text) = (t("settings.diagnostics.savedTitle"), t("settings.diagnostics.savedText"));
    cx.stores.notifications.toast(Notice::new(NotifType::Success, title, text), now_ms());
    cx.stores.changed.insert(Changed::NOTIFICATIONS);
}

// Runs a settings action button, asking for confirmation before clearing launcher data.
fn on_action(cx: &mut Cx<'_>, id: &str) {
    match id {
        "openLogs" => open_logs_folder(cx),
        "saveDiagnostics" => save_diagnostics(cx, |cx, _, saved| tell_diagnostics_saved(cx, saved)),
        CLEAR_DATA if !wiping(cx) => {
            let confirm = Confirm {
                title: t("settings.clearData.confirmTitle"),
                message: t("settings.clearData.confirmMessage"),
                confirm_label: Some(t("settings.items.clearData.button")),
                cancel_label: None,
                danger: true,
                on_confirm: Rc::new(|cx: &mut Cx<'_>, _: &mut Screens| clear_launcher_data(cx)),
            };
            store::open_confirm(cx.stores, confirm);
        }
        _ => {}
    }
}

// ------------ Row ------------
// Draws one setting as a card with its control and saves what is picked through the settings store.
// A new Interface size shows at once but saves only once its dropdown has closed, since saving rescales the window.

enum RowControl {
    Toggle(Toggle),
    Segmented(SegmentedControl),
    Select(Select),
    Number(NumberField),
    Action(Vec<(ActionButton, &'static str)>),
}

struct Drawn {
    card: CardProps,
    value: String,
    disabled: bool,
    busy: bool,
    folded: bool,
}

pub struct SettingRow {
    pub card: SettingCard,
    setting: &'static Setting,
    control: RowControl,
    fold: Option<Fold>,
    held: Option<Held>,
}

impl SettingRow {
    // Returns the stores whose changes redraw a settings row.
    pub fn reads() -> Changed {
        Changed::SETTINGS | Changed::MODS | Changed::LANGUAGE
    }

    // Plants the setting's card with the control for its kind, inside a fold when the row folds.
    pub fn plant(cx: &mut Cx<'_>, parent: NodeId, setting: &'static Setting) -> SettingRow {
        let drawn = drawn(cx, setting);
        let fold = setting.folds.then(|| match cx.scene() {
            Some(scene) => Fold::plant(scene, parent),
            None => Fold::empty(parent),
        });
        let card = SettingCard::plant(cx, fold.as_ref().map_or(parent, |fold| fold.body), drawn.card.clone());
        let slot = card.control;
        let control = match setting.kind {
            Kind::Toggle { .. } => RowControl::Toggle(Toggle::plant(cx, slot, toggle_props(setting, &drawn))),
            Kind::Segmented { .. } => {
                RowControl::Segmented(SegmentedControl::plant(cx, slot, segment_props(setting, &drawn)))
            }
            Kind::Select { .. } => RowControl::Select(Select::plant(cx, slot, select_props(setting, &drawn))),
            Kind::Number { .. } => RowControl::Number(NumberField::plant(cx, slot, number_props(setting, &drawn))),
            Kind::Action { .. } => {
                let mut plant = |(id, props)| (ActionButton::plant(cx, slot, props), id);
                RowControl::Action(buttons(setting, &drawn).into_iter().map(&mut plant).collect())
            }
        };
        let mut row = SettingRow { card, setting, control, fold, held: None };
        if let Some(fold) = row.fold.as_mut().filter(|_| !drawn.folded) {
            fold.set_now(cx, true);
        }
        row
    }

    // Redraws the card and control, opens or shuts the fold and saves a held value once its list has closed.
    pub fn update(&mut self, cx: &mut Cx<'_>) {
        let setting = self.setting;
        let drawn = drawn(cx, setting);
        self.card.set(cx, drawn.card.clone());
        match &mut self.control {
            RowControl::Toggle(toggle) => toggle.set(cx, toggle_props(setting, &drawn)),
            RowControl::Segmented(segments) => segments.set(cx, segment_props(setting, &drawn)),
            RowControl::Select(select) => select.set(cx, select_props(setting, &drawn)),
            RowControl::Number(number) => number.set(cx, number_props(setting, &drawn)),
            RowControl::Action(shown) => {
                for ((button, _), (_, props)) in shown.iter_mut().zip(buttons(setting, &drawn)) {
                    button.set(cx, props);
                }
            }
        }
        if let Some(fold) = self.fold.as_mut() {
            fold.go(cx, !drawn.folded);
        }
        self.save_held(cx);
    }

    // Saves what the control picked, holding a rescaling value while its list is still open.
    pub fn event(&mut self, cx: &mut Cx<'_>, event: &Event) -> bool {
        if let Some(fold) = self.fold.as_mut() {
            fold.event(cx, event);
        }
        let id = self.setting.id;
        let picked = match &mut self.control {
            RowControl::Toggle(toggle) => {
                let invert = matches!(self.setting.kind, Kind::Toggle { invert: true });
                toggle.event(cx, event).map(|on| SettingValue::Flag(toggle_value(invert, on) == "true"))
            }
            RowControl::Segmented(segments) => segments.event(cx, event).map(SettingValue::Text),
            RowControl::Select(select) => select.event(cx, event).map(SettingValue::Text),
            RowControl::Number(number) => number.event(cx, event).map(SettingValue::Text),
            RowControl::Action(shown) => {
                let mut pressed = None;
                for (button, action) in shown {
                    pressed = pressed.or(button.event(cx, event).map(|()| *action));
                }
                if let Some(action) = pressed {
                    on_action(cx, action);
                }
                return pressed.is_some();
            }
        };
        let Some(value) = picked else {
            self.save_held(cx);
            return false;
        };
        let pouring = self.list_shown();
        if pouring && (self.held.is_some() || store::rescales(cx.stores, id, value.as_str())) {
            self.held = Some(store::hold(cx, id, value));
        } else {
            store::set(cx, id, value);
        }
        !matches!(event, Event::Focus { .. })
    }

    // Removes the control, the card and the fold, saving any value still held.
    pub fn remove(self, cx: &mut Cx<'_>) {
        match self.control {
            RowControl::Toggle(toggle) => toggle.remove(cx),
            RowControl::Segmented(segments) => segments.remove(cx),
            RowControl::Select(select) => select.remove(cx),
            RowControl::Number(number) => number.remove(cx),
            RowControl::Action(shown) => shown.into_iter().for_each(|(button, _)| button.remove(cx)),
        }
        if let Some(held) = self.held {
            store::save(cx, held);
        }
        self.card.remove(cx);
        if let Some(mut fold) = self.fold {
            fold.stop(cx);
            cx.drop_node(fold.clip);
        }
    }

    // Tells whether the row's dropdown list is open.
    fn list_shown(&self) -> bool {
        matches!(&self.control, RowControl::Select(select) if select.list_shown())
    }

    // Saves the held value once the dropdown list has closed.
    fn save_held(&mut self, cx: &mut Cx<'_>) {
        if self.list_shown() {
            return;
        }
        if let Some(held) = self.held.take() {
            store::save(cx, held);
        }
    }
}

// Works out the row's card, current value, dimming, busy and folded state from the stores.
fn drawn(cx: &mut Cx<'_>, setting: &Setting) -> Drawn {
    let busy = setting.id == CLEAR_DATA && wiping(cx);
    let stores: &Stores = cx.stores;
    let values = &stores.settings.values;
    let disabled = row_disabled(setting, |id| values.get(id).map(String::as_str), stores.mods.master_enabled);
    let folded = row_folded(setting, |id| values.get(id).map(String::as_str));
    let card = CardProps {
        title: setting.title.text(),
        description: Some(t(setting.description)),
        icon: assets::lucide(setting.icon).map(|shape| Icon { shape, size: 18.0, spin: false }),
        disabled,
        danger: false,
        nested: setting.indent,
        compact: false,
        bare: setting.icon.is_empty(),
    };
    Drawn { card, value: stores.settings.value(setting.id).to_string(), disabled, busy, folded }
}

// Returns the switch's settings from the row's value and dimming.
fn toggle_props(setting: &Setting, drawn: &Drawn) -> ToggleProps {
    let checked = setting_on(setting, &drawn.value);
    ToggleProps { checked, disabled: drawn.disabled, aria: Some(drawn.card.title.clone()), compact: false }
}

// Returns the segmented control's settings, keeping a value the options do not hold.
fn segment_props(setting: &Setting, drawn: &Drawn) -> SegmentProps {
    let (options, width) = match setting.kind {
        Kind::Segmented { options, width } => (options_for(listed(options), &drawn.value, None), width),
        _ => (Vec::new(), None),
    };
    let (value, disabled, aria) = (drawn.value.clone(), drawn.disabled, Some(drawn.card.title.clone()));
    SegmentProps { options, value, width, disabled, aria, compact: false }
}

// Returns the dropdown's settings, keeping a value the choices do not hold.
fn select_props(setting: &Setting, drawn: &Drawn) -> SelectProps {
    let options = match setting.kind {
        Kind::Select { options, unit } => options_for(choices(options), &drawn.value, unit),
        _ => Vec::new(),
    };
    SelectProps { value: drawn.value.clone(), options, disabled: drawn.disabled, aria: Some(drawn.card.title.clone()) }
}

// Returns the number field's settings with the setting's range and unit.
fn number_props(setting: &Setting, drawn: &Drawn) -> NumberProps {
    let (min, max, unit) = match setting.kind {
        Kind::Number { min, max, unit } => (min, max, unit.to_string()),
        _ => (0, 0, String::new()),
    };
    let (value, disabled, aria) = (drawn.value.clone(), drawn.disabled, Some(drawn.card.title.clone()));
    NumberProps { value, min, max, unit, zero_label: String::new(), disabled, aria }
}

// Returns the row's buttons with what each does, clearing data being red and showing a spinner while it runs.
fn buttons(setting: &Setting, drawn: &Drawn) -> Vec<(&'static str, ButtonProps)> {
    let Kind::Action { button, second } = setting.kind else {
        return Vec::new();
    };
    let props = |(id, label): (&'static str, SettingText)| {
        let label = if drawn.busy { t("settings.clearData.clearing") } else { label.text() };
        let icon = drawn.busy.then_some(Icon { shape: LOADER_2, size: 15.0, spin: !reduced() });
        let variant = if id == CLEAR_DATA { Variant::Danger } else { Variant::Neutral };
        (id, ButtonProps { label, variant, size: Size::Sm, icon, disabled: drawn.busy, ..ButtonProps::default() })
    };
    [Some((setting.id, button)), second].into_iter().flatten().map(props).collect()
}

// ------------ Number Field ------------
// A number box with a unit label, applied on leaving it or Enter and clamped to the allowed range.
// Empty means off where the box has a zero label, and 0 or anything not a number shows as an empty box.

#[derive(Clone, Debug, Default, PartialEq)]
pub struct NumberProps {
    pub value: String,
    pub min: u32,
    pub max: u32,
    pub unit: String,
    pub zero_label: String,
    pub disabled: bool,
    pub aria: Option<String>,
}

// Returns the value as the box shows it, empty for zero or anything not a whole number.
pub fn shown_number(value: &str) -> String {
    let number = !value.is_empty() && value.chars().all(|c| c.is_ascii_digit());
    if value == "0" || !number {
        String::new()
    } else {
        value.to_string()
    }
}

// Returns what the box shows after leaving it and the value to save, or nothing when unchanged.
pub fn committed(draft: &str, value: &str, min: u32, max: u32, zero_label: &str) -> (String, Option<String>) {
    let typed = draft.parse::<u64>().ok();
    if draft.is_empty() && zero_label.is_empty() {
        return (shown_number(value), None);
    }
    if draft.is_empty() || (!zero_label.is_empty() && typed == Some(0)) {
        return (String::new(), (value != "0").then(|| "0".to_string()));
    }
    let clamped = typed.unwrap_or(0).clamp(u64::from(min), u64::from(max.max(min))).to_string();
    let change = (clamped != value).then(|| clamped.clone());
    (clamped, change)
}

// Returns the number box's dark frame.
fn number_frame() -> BoxLook {
    plate(black(0.3), Some((white(0.15), false)), RADIUS_UI)
}

// Returns the focus ring that fades in over the number box.
fn number_ring() -> BoxLook {
    plate(white(0.0), Some((white(FOCUS_LINE), false)), RADIUS_UI)
}

// Returns the digits-only field look, showing the zero label as its placeholder.
fn number_look(zero_label: &str) -> FieldLook {
    FieldLook {
        text: label("", super::sans(13.0, 500), white(1.0)),
        placeholder: zero_label.to_string(),
        placeholder_color: white(0.45),
        caret: white(1.0),
        selection: SELECTION,
        mask: false,
        max_len: Some(DRAFT_DIGITS),
        digits: true,
        hidden: false,
    }
}

pub struct NumberField {
    pub node: NodeId,
    ring: NodeId,
    field: NodeId,
    unit: NodeId,
    props: NumberProps,
    draft: String,
    focused: bool,
}

impl NumberField {
    // Plants the number box with its focus ring, field and unit label.
    pub fn plant(cx: &mut Cx<'_>, parent: NodeId, props: NumberProps) -> NumberField {
        let draft = shown_number(&props.value);
        let Some(scene) = cx.scene() else {
            let (node, ring, field, unit) = (parent, parent, parent, parent);
            return NumberField { node, ring, field, unit, props, draft, focused: false };
        };
        let node = scene.add(parent, Content::Box(number_frame()));
        let ring = scene.add(node, Content::Box(number_ring()));
        let filled = Edges::all(Dim::Px(0.0));
        scene.set_style(ring, Style { position: Position::Absolute, inset: filled, ..Style::default() });
        scene.set_input(ring, Input { hit: Hit::None, ..Input::default() });
        scene.set(ring, Property::Opacity, 0.0);
        let field = scene.add(node, Content::Field(number_look(&props.zero_label)));
        let unit = scene.add(node, plain_text());
        let padding = Edges { top: 9.0, right: 12.0, bottom: 9.0, left: 15.0 };
        let row =
            Style { direction: Direction::Row, align: Align::Center, gap: (8.0, 0.0), padding, shrink: 0.0, ..flow() };
        scene.set_style(node, row);
        scene.set_style(field, Style { size: (Dim::Px(76.0), Dim::Auto), shrink: 0.0, ..flow() });
        scene.set_style(unit, Style { shrink: 0.0, ..flow() });
        scene.set_input(unit, Input { hit: Hit::None, ..Input::default() });
        field::set_value(scene, field, &draft);
        let mut number = NumberField { node, ring, field, unit, props: NumberProps::default(), draft, focused: false };
        number.dress(scene, props);
        number
    }

    // Applies new settings, replacing the typed text only when the stored value changed.
    pub fn set(&mut self, cx: &mut Cx<'_>, props: NumberProps) {
        if props == self.props {
            return;
        }
        let Some(scene) = cx.scene() else {
            return;
        };
        let external = shown_number(&props.value);
        if external != shown_number(&self.props.value) {
            self.draft = external;
            field::set_value(scene, self.field, &self.draft);
        }
        self.dress(scene, props);
    }

    // Tracks typing and focus, and returns the value to save when the box is left or Enter is pressed.
    pub fn event(&mut self, cx: &mut Cx<'_>, event: &Event) -> Option<String> {
        match event {
            Event::Edited { node } if *node == self.field => {
                let scene = cx.scene()?;
                self.draft = field::value(scene, self.field);
                self.show_unit(scene);
                None
            }
            Event::Submit { node } if *node == self.field => {
                let scene = cx.scene()?;
                self.focused = false;
                self.glow(scene);
                focus::focus(scene, None, false);
                self.commit(scene)
            }
            Event::Focus { node, .. } => {
                let focused = *node == Some(self.field);
                if focused == self.focused {
                    return None;
                }
                self.focused = focused;
                let scene = cx.scene()?;
                self.glow(scene);
                if focused {
                    None
                } else {
                    self.commit(scene)
                }
            }
            _ => None,
        }
    }

    // Removes the number box from the scene.
    pub fn remove(self, cx: &mut Cx<'_>) {
        cx.drop_node(self.node);
    }

    // Clamps the typed text, shows the result and returns the value to save when it changed.
    fn commit(&mut self, scene: &mut Scene) -> Option<String> {
        let props = &self.props;
        let (draft, change) = committed(&self.draft, &props.value, props.min, props.max, &props.zero_label);
        self.draft = draft;
        field::set_value(scene, self.field, &self.draft);
        self.show_unit(scene);
        change
    }

    // Fades the focus ring in or out to match the focus.
    fn glow(&self, scene: &mut Scene) {
        let shown = if self.focused { 1.0 } else { 0.0 };
        scene.animate(self.ring, &[(Property::Opacity, shown)], assets::css(assets::HOVER_MS));
    }

    // Applies the dimming, field look and accessible name and redraws the unit.
    fn dress(&mut self, scene: &mut Scene, props: NumberProps) {
        scene.set_input(self.node, Input { hit: Hit::Children, disabled: props.disabled, ..Input::default() });
        scene.set(self.node, Property::Opacity, if props.disabled { 0.5 } else { 1.0 });
        scene.set_content(self.field, Content::Field(number_look(&props.zero_label)));
        scene.set_input(self.field, Input { disabled: props.disabled, ..field::INPUT });
        scene.set_access(self.field, Access::new(Role::TextInput, props.aria.as_deref().unwrap_or_default()));
        self.props = props;
        self.show_unit(scene);
    }

    // Shows the unit beside the number, hiding it while the box is empty.
    fn show_unit(&self, scene: &mut Scene) {
        let unit = if self.draft.is_empty() { "" } else { self.props.unit.as_str() };
        scene.set_content(self.unit, Content::Text(label(unit, super::sans(13.0, 500), white(0.45))));
    }
}

// ------------ Settings Expander ------------
// A row that opens to show more settings, with a summary while closed and the full description while open.
// The owner plants into control and body. Given open, the owner holds the state and event reports the ask.

#[derive(Clone, Debug, PartialEq)]
pub struct ExpanderProps {
    pub icon: Icon,
    pub title: String,
    pub summary: Option<String>,
    pub description: Option<String>,
    pub disabled: bool,
    pub open: Option<bool>,
}

// Returns the line under the title, the description while open and the summary while closed.
pub fn expander_line(shown: bool, summary: Option<&str>, description: Option<&str>) -> Option<String> {
    let line = if shown { description.or(summary) } else { summary };
    line.filter(|line| !line.is_empty()).map(str::to_string)
}

struct Head {
    row: NodeId,
    button: NodeId,
    tile: NodeId,
    icon: Option<NodeId>,
    column: NodeId,
    title: NodeId,
    line: Option<NodeId>,
    chevron: NodeId,
}

pub struct SettingsExpander {
    pub node: NodeId,
    pub control: NodeId,
    pub body: NodeId,
    head: Option<Head>,
    fold: Fold,
    props: ExpanderProps,
    own_open: bool,
    shown: bool,
}

impl SettingsExpander {
    // Plants the expander's head, control slot, chevron and folding body, open at once when asked.
    pub fn plant(cx: &mut Cx<'_>, parent: NodeId, props: ExpanderProps) -> SettingsExpander {
        let measure = measure_of(cx);
        let empty = |node, props| SettingsExpander {
            node,
            control: node,
            body: node,
            head: None,
            fold: Fold::empty(node),
            props,
            own_open: false,
            shown: false,
        };
        let Some(scene) = cx.scene() else {
            return empty(parent, props);
        };
        let node = scene.add(parent, Content::Group);
        let row = scene.add(node, plain_box());
        let button = scene.add(row, Content::Group);
        let tile = scene.add(button, Content::Box(plate(white(0.05), None, RADIUS_TILE)));
        let column = scene.add(button, Content::Group);
        let title = scene.add(column, plain_text());
        let right = scene.add(row, Content::Group);
        let control = scene.add(right, Content::Group);
        let knob = scene.add(right, Content::Group);
        let chevron = plant_icon(scene, knob, Icon { shape: CHEVRON_DOWN, size: 16.0, spin: false }, white(1.0));
        let fold = Fold::plant(scene, node);
        let body = scene.add(fold.body, Content::Box(plate(black(0.14), None, 0.0)));
        scene.set_style(node, Style { direction: Direction::Column, ..flow() });
        let padding = Edges { top: 16.0, right: 20.0, bottom: 16.0, left: 20.0 };
        let head = Style { align: Align::Center, justify: Align::Between, gap: (16.0, 0.0), padding, ..flow() };
        scene.set_style(row, head);
        let rest = BoxLook::default();
        scene.set_states(row, lit(&rest, plate(white(0.04), None, 0.0), None));
        let min = (Dim::Px(0.0), Dim::Auto);
        let line = Style { align: Align::Center, gap: (12.0, 0.0), grow: 1.0, min, ..flow() };
        scene.set_style(button, line);
        let (side, middle) = ((Dim::Px(36.0), Dim::Px(36.0)), Align::Center);
        scene.set_style(tile, Style { size: side, align: middle, justify: middle, shrink: 0.0, ..flow() });
        scene.set_style(column, Style { direction: Direction::Column, min, ..flow() });
        scene.set_style(title, flow());
        scene.set_style(right, Style { align: Align::Center, gap: (8.0, 0.0), shrink: 0.0, ..flow() });
        scene.set_style(control, Style { align: Align::Center, gap: (8.0, 0.0), ..flow() });
        let square = (Dim::Px(32.0), Dim::Px(32.0));
        scene.set_style(knob, Style { size: square, align: middle, justify: middle, shrink: 0.0, ..flow() });
        scene.set_input(knob, Input { hit: Hit::None, ..Input::default() });
        scene.set(chevron, Property::Rotation, 0.0);
        scene.set(chevron, Property::Opacity, CHEVRON_INK.opacity(false));
        scene.set_style(body, Style { direction: Direction::Column, shrink: 0.0, ..flow() });
        let head = Head { row, button, tile, icon: None, column, title, line: None, chevron };
        let mut expander = SettingsExpander { control, body, head: Some(head), fold, ..empty(node, props.clone()) };
        expander.dress(scene, props, measure);
        let shown = expander.open() && !expander.props.disabled;
        expander.shown = shown;
        if shown {
            expander.fold.set_now(cx, true);
            if let Some(scene) = cx.scene() {
                scene.set(chevron, Property::Rotation, 180.0);
                let props = expander.props.clone();
                expander.dress(scene, props, measure);
            }
        }
        expander
    }

    // Applies new settings and opens or closes the body to match, doing nothing when unchanged.
    pub fn set(&mut self, cx: &mut Cx<'_>, props: ExpanderProps) {
        if props == self.props {
            return;
        }
        let measure = measure_of(cx);
        if let Some(scene) = cx.scene() {
            self.dress(scene, props, measure);
        }
        self.go(cx);
    }

    // Lights the chevron on hover and returns whether a press asked to open or close.
    pub fn event(&mut self, cx: &mut Cx<'_>, event: &Event) -> Option<bool> {
        self.fold.event(cx, event);
        let (row, button, chevron) = self.head.as_ref().map(|head| (head.row, head.button, head.chevron))?;
        if let Event::Hover { node, on } = event {
            if *node == row {
                if let Some(scene) = cx.scene() {
                    ink_to(scene, chevron, CHEVRON_INK, *on);
                }
            }
            return None;
        }
        if self.props.disabled || !(activated(cx, row, event) || activated(cx, button, event)) {
            return None;
        }
        let open = !self.open();
        if self.props.open.is_none() {
            self.own_open = open;
            self.go(cx);
        }
        Some(open)
    }

    // Stops the fold and removes the expander.
    pub fn remove(mut self, cx: &mut Cx<'_>) {
        self.fold.stop(cx);
        cx.drop_node(self.node);
    }

    // Tells whether the expander is open, from the owner's state when given.
    fn open(&self) -> bool {
        self.props.open.unwrap_or(self.own_open)
    }

    // Opens or closes the body and turns the chevron, doing nothing when already there.
    fn go(&mut self, cx: &mut Cx<'_>) {
        let shown = self.open() && !self.props.disabled;
        if shown == self.shown {
            return;
        }
        self.shown = shown;
        self.fold.go(cx, shown);
        let measure = measure_of(cx);
        let Some(scene) = cx.scene() else {
            return;
        };
        if let Some(head) = &self.head {
            let turned = if shown { 180.0 } else { 0.0 };
            scene.animate(head.chevron, &[(Property::Rotation, turned)], assets::css(CHEVRON_MS));
        }
        let props = self.props.clone();
        self.dress(scene, props, measure);
    }

    // Draws the head's dimming, icon, title and the summary or wrapped description line.
    fn dress(&mut self, scene: &mut Scene, props: ExpanderProps, measure: f32) {
        let Some(head) = self.head.as_mut() else {
            return;
        };
        let disabled = props.disabled;
        scene.set_input(self.node, Input { disabled, ..Input::default() });
        scene.set_access(self.node, Access { hidden: disabled, ..Access::new(Role::Group, "") });
        scene.set(self.node, Property::Opacity, if disabled { 0.5 } else { 1.0 });
        scene.set_input(head.row, pressable(Focus::None, disabled));
        scene.set_input(head.button, pressable(Focus::Stop, disabled));
        let access = Access { expanded: Some(self.shown), ..Access::new(Role::Button, &props.title) };
        scene.set_access(head.button, access);
        if head.icon.is_none() || self.props.icon != props.icon {
            if let Some(old) = head.icon.take() {
                scene.remove(old);
            }
            let icon = plant_icon(scene, head.tile, props.icon, white(0.7));
            scene.set_input(icon, Input { hit: Hit::None, ..Input::default() });
            head.icon = Some(icon);
        }
        scene.set_content(head.title, Content::Text(label(&props.title, super::sans(14.0, 500), white(1.0))));
        let wanted = expander_line(self.shown, props.summary.as_deref(), props.description.as_deref());
        match (wanted, head.line) {
            (Some(text), at) => {
                let node = at.unwrap_or_else(|| scene.add(head.column, plain_text()));
                let room = MEASURE * measure;
                let mut look = label(&text, super::sans(12.5, 400), white(0.55));
                look.line_height = super::LEADING_SNUG;
                if self.shown {
                    look.wrap = Some(room);
                } else {
                    look.trim = Trim::Ellipsis;
                }
                let margin = Edges { top: Dim::Px(4.0), ..Edges::all(Dim::Px(0.0)) };
                scene.set_content(node, Content::Text(look));
                scene.set_style(
                    node,
                    Style { margin, max: (Dim::Px(room), Dim::Auto), min: (Dim::Px(0.0), Dim::Auto), ..flow() },
                );
                head.line = Some(node);
            }
            (None, Some(node)) => {
                scene.remove(node);
                head.line = None;
            }
            (None, None) => {}
        }
        self.props = props;
    }
}

// Returns the width of one digit in body text, used to size line lengths.
fn measure_of(cx: &mut Cx<'_>) -> f32 {
    Stage::of(cx.ui).measure(&label("0", super::sans(12.5, 400), white(1.0)), 1.0).width.max(1.0)
}

// ------------ Discord Account Row ------------
// Which Discord account Rich Presence shows on, picked from the Discord apps running on this PC.

const KEY: &str = "discordAccount";
const AVATAR: f32 = 32.0;
const SCAN_INK: Ink = Ink { rest: white(0.55), hover: white(1.0) };
const LEAVE_MS: u64 = 120;

// ------------ Cards ------------
// One account to pick: its picture (or initial, or an icon), its name and a second line, and a check on the chosen
// one. The chosen card takes the accent outline; the others brighten on hover.

#[derive(Clone, Debug, PartialEq)]
enum Face {
    Icon(&'static [&'static str], Color),
    Picture(String, String),
}

#[derive(Clone, Debug, PartialEq)]
struct DiscordCardProps {
    face: Face,
    title: String,
    subtitle: String,
    active: bool,
}

// Returns the name's first letter in upper case, or an empty string for an empty name.
fn initial(name: &str) -> String {
    name.chars().next().map(|c| c.to_uppercase().collect()).unwrap_or_default()
}

// Returns the client's tag as its second line, or a signed in note when the tag adds nothing.
pub fn client_subtitle(client: &DiscordClient) -> String {
    if !client.tag.is_empty() && client.tag != client.name {
        format!("@{}", client.tag)
    } else {
        t("discord.signedIn")
    }
}

// Returns an account card's rest and hover looks and title ink, accent outlined when chosen.
fn card_looks(active: bool) -> (BoxLook, BoxLook, Ink) {
    if active {
        let look = plate(white(0.0), Some((Color { a: 0.6, ..ACCENT_B }, false)), RADIUS_UI);
        (look.clone(), look, Ink::fixed(white(1.0)))
    } else {
        let rest = plate(white(0.0), Some((white(0.1), false)), RADIUS_UI);
        let hover = plate(white(0.06), Some((white(0.25), false)), RADIUS_UI);
        (rest, hover, Ink { rest: white(0.7), hover: white(1.0) })
    }
}

#[derive(Default)]
struct Answered(HashSet<String>);

#[derive(Clone, Debug, PartialEq)]
enum DiscordDrawn {
    Icon(&'static [&'static str], Color),
    Letter(String),
    Image(Source),
    Blank,
}

struct Card {
    node: NodeId,
    face: NodeId,
    inner: Option<(DiscordDrawn, NodeId)>,
    title: NodeId,
    subtitle: NodeId,
    check: NodeId,
    props: Option<DiscordCardProps>,
    hovered: bool,
    failed: bool,
    asked: bool,
}

// Returns an account card's style, sliding to its new place when it may glide.
fn card_style(glide: bool) -> Style {
    Style {
        align: Align::Center,
        gap: (10.0, 0.0),
        padding: Edges { top: 10.0, right: 11.0, bottom: 10.0, left: 11.0 },
        min: (Dim::Px(178.0), Dim::Auto),
        max: (Dim::Px(260.0), Dim::Auto),
        glide: glide.then_some(Motion::Timed(LAYOUT_TWEEN)),
        ..flow()
    }
}

// Returns a card style pinned at its last laid out spot, for a card leaving the list.
fn popped(spot: Rect) -> Style {
    let inset = Edges { top: Dim::Px(spot.y), right: Dim::Auto, bottom: Dim::Auto, left: Dim::Px(spot.x) };
    let size = (Dim::Px(spot.w), Dim::Px(spot.h));
    Style { position: Position::Absolute, inset, size, ..card_style(false) }
}

impl Card {
    // Adds an empty account card with its face, title, second line and hidden check.
    fn plant(scene: &mut Scene, parent: NodeId, glide: bool) -> Card {
        let node = scene.add(parent, plain_box());
        let face = scene.add(node, plain_box());
        let words = scene.add(node, Content::Group);
        let title = scene.add(words, plain_text());
        let subtitle = scene.add(words, plain_text());
        let check = plant_icon(scene, node, Icon { shape: CHECK, size: 15.0, spin: false }, white(1.0));
        scene.set_style(node, card_style(glide));
        let side = (Dim::Px(AVATAR), Dim::Px(AVATAR));
        let middle = Align::Center;
        scene.set_style(face, Style { size: side, align: middle, justify: middle, shrink: 0.0, ..flow() });
        scene.set_clip(face, Clip::Rounded(Corners::all(AVATAR / 2.0)));
        let min = (Dim::Px(0.0), Dim::Auto);
        scene.set_style(words, Style { direction: Direction::Column, grow: 1.0, basis: Dim::Pct(0.0), min, ..flow() });
        scene.set_style(title, Style { min, ..flow() });
        scene.set_style(subtitle, Style { min, ..flow() });
        scene.set(check, Property::Opacity, 0.0);
        Card {
            node,
            face,
            inner: None,
            title,
            subtitle,
            check,
            props: None,
            hovered: false,
            failed: false,
            asked: false,
        }
    }

    // Picks what the card's face shows, fetching the avatar once and using the initial when it fails.
    fn drawn(&mut self, cx: &mut Cx, face: &Face) -> DiscordDrawn {
        match face {
            Face::Icon(shape, color) => DiscordDrawn::Icon(shape, *color),
            Face::Picture(url, name) if url.is_empty() || self.failed => DiscordDrawn::Letter(initial(name)),
            Face::Picture(url, name) => match assets::cached(cx.ui, url) {
                Some(source) => DiscordDrawn::Image(source),
                None if cx.ui.slot::<Answered>().0.contains(url) => DiscordDrawn::Letter(initial(name)),
                None if self.asked => DiscordDrawn::Blank,
                None => {
                    self.asked = true;
                    let url = url.clone();
                    assets::fetch(cx, &url.clone(), move |cx, screens, _| {
                        cx.ui.slot::<Answered>().0.insert(url);
                        if let Some(row) = discord_row(screens) {
                            row.redraw(cx);
                        }
                    });
                    DiscordDrawn::Blank
                }
            },
        }
    }

    // Fills the card with its face, name, second line and chosen state.
    fn dress(&mut self, cx: &mut Cx, props: DiscordCardProps) {
        let drawn = self.drawn(cx, &props.face);
        let Some(scene) = cx.scene() else {
            return;
        };
        let (rest, hover, ink) = card_looks(props.active);
        scene.set_content(self.node, Content::Box(rest.clone()));
        scene.set_input(self.node, pressable(Focus::Stop, false));
        scene.set_states(self.node, lit(&rest, hover, None));
        scene.set_access(self.node, Access { checked: Some(props.active), ..Access::new(Role::Button, &props.title) });
        self.paint_face(scene, drawn);
        let mut subtitle = label(&props.subtitle, super::sans(11.5, 400), white(0.45));
        subtitle.trim = Trim::Ellipsis;
        scene.set_content(self.subtitle, Content::Text(subtitle));
        let shown = if props.active { 1.0 } else { 0.0 };
        scene.animate(self.check, &[(Property::Opacity, shown)], assets::css(assets::HOVER_MS));
        self.props = Some(props);
        self.shade(scene, ink);
    }

    // Redraws the card's title in its ink for the current hover.
    fn shade(&self, scene: &mut Scene, ink: Ink) {
        let Some(props) = &self.props else {
            return;
        };
        let mut title = label(&props.title, super::sans(13.0, 500), ink.drawn(self.hovered));
        title.trim = Trim::Ellipsis;
        scene.set_content(self.title, Content::Text(title));
        ink_to(scene, self.title, ink, self.hovered);
    }

    // Draws the card's face as an icon, letter, picture or blank disc, only when it changes.
    fn paint_face(&mut self, scene: &mut Scene, drawn: DiscordDrawn) {
        if self.inner.as_ref().is_some_and(|(shown, _)| *shown == drawn) {
            return;
        }
        if let Some((_, old)) = self.inner.take() {
            scene.remove(old);
        }
        let round = AVATAR / 2.0;
        let fill =
            if matches!(drawn, DiscordDrawn::Image(_) | DiscordDrawn::Blank) { white(0.06) } else { white(0.08) };
        scene.set_content(self.face, Content::Box(plate(fill, None, round)));
        let inner = match &drawn {
            DiscordDrawn::Icon(shape, color) => {
                Some(plant_icon(scene, self.face, Icon { shape, size: 15.0, spin: false }, *color))
            }
            DiscordDrawn::Letter(letter) => {
                let node = scene.add(self.face, Content::Text(label(letter, super::sans(13.0, 600), white(0.7))));
                scene.set_style(node, flow());
                Some(node)
            }
            DiscordDrawn::Image(source) => {
                let look = ImageLook { radius: Corners::all(round), ..ImageLook::of(source.clone()) };
                let node = scene.add(self.face, Content::Image(look));
                scene.set_style(node, Style { size: (Dim::Pct(100.0), Dim::Pct(100.0)), ..flow() });
                Some(node)
            }
            DiscordDrawn::Blank => None,
        };
        self.inner = inner.map(|node| (drawn, node));
    }

    // Tells whether the card was picked, or only took a hover or failed picture, or neither.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<bool> {
        match event {
            Event::Hover { node, on } if *node == self.node => {
                self.hovered = *on;
                let ink = card_looks(self.props.as_ref().is_some_and(|props| props.active)).2;
                if let Some(scene) = cx.scene() {
                    self.shade(scene, ink);
                }
                Some(false)
            }
            Event::Image { node, ok: false } if self.inner.as_ref().is_some_and(|(_, inner)| inner == node) => {
                self.failed = true;
                let props = self.props.take()?;
                self.dress(cx, props);
                Some(false)
            }
            _ => activated(cx, self.node, event).then_some(true),
        }
    }
}

// ------------ The Row ------------
// Lists First available, every Discord client found, and the chosen one when it is not running.
// Found clients pop in and out while the rest glide, the last answer is kept, and it dims while Rich Presence is off.

#[derive(Default)]
struct LastSeen(Vec<DiscordClient>);

pub struct DiscordAccountRow {
    pub node: NodeId,
    setting: &'static Setting,
    title: NodeId,
    description: NodeId,
    hint: Hint,
    scan: NodeId,
    scan_icon: Option<(bool, NodeId)>,
    list: NodeId,
    first: Card,
    cards: Vec<(String, Card)>,
    leaving: Vec<(u32, NodeId)>,
    missing: Option<Card>,
    note: NodeId,
    clients: Vec<DiscordClient>,
    scanning: bool,
    disabled: bool,
    scan_hovered: bool,
    dressed: bool,
}

// Plays a list motion on a node from its starting values to its targets.
fn play(scene: &mut Scene, node: NodeId, change: Change) {
    for (property, value) in change.from {
        scene.set(node, *property, *value);
    }
    for (property, value, timed) in change.to {
        scene.animate(node, &[(*property, *value)], *timed);
    }
}

// Tells whether an account is chosen that none of the running clients match.
pub fn chosen_missing(value: &str, clients: &[DiscordClient]) -> bool {
    !value.is_empty() && !clients.iter().any(|client| client.id == value)
}

impl DiscordAccountRow {
    // Returns the stores whose changes redraw a settings row.
    pub fn reads() -> Changed {
        Changed::SETTINGS | Changed::MODS | Changed::LANGUAGE
    }

    // Builds the row with its heading, look again button and cards, scanning at once unless dimmed.
    pub fn plant(cx: &mut Cx, parent: NodeId, setting: &'static Setting) -> Option<DiscordAccountRow> {
        let clients = cx.ui.slot::<LastSeen>().0.clone();
        let tip = HintProps { tip: Some(t("discord.scan")), placement: Placement::Left, wrap: None };
        let scene = cx.scene()?;
        let node = scene.add(parent, Content::Box(plate(black(0.12), None, 0.0)));
        let padding = Edges { top: 0.0, right: 20.0, bottom: 16.0, left: 68.0 };
        scene.set_style(node, Style { direction: Direction::Column, padding, ..flow() });
        let head = scene.add(node, Content::Group);
        let padding = Edges { top: 16.0, right: 0.0, bottom: 16.0, left: 0.0 };
        let style = Style { align: Align::Center, justify: Align::Between, gap: (16.0, 0.0), padding, ..flow() };
        scene.set_style(head, style);
        let words = scene.add(head, Content::Group);
        scene.set_style(words, Style { direction: Direction::Column, min: (Dim::Px(0.0), Dim::Auto), ..flow() });
        let title = scene.add(words, plain_text());
        let description = scene.add(words, plain_text());
        scene.set_style(title, flow());
        let mut hint = Hint::plant(cx, head, tip);
        let scene = cx.scene()?;
        scene.set_style(hint.node, Style { shrink: 0.0, ..flow() });
        let rest = plate(white(0.0), Some((white(0.1), false)), RADIUS_TILE);
        let scan = scene.add(hint.node, Content::Box(rest.clone()));
        scene.set_style(scan, Style { padding: Edges::all(8.0), ..flow() });
        scene.set_states(scan, lit(&rest, plate(white(0.0), Some((white(0.25), false)), RADIUS_TILE), None));
        hint.focus_with(scan);
        let list = scene.add(node, Content::Group);
        scene.set_style(list, Style { wrap: true, gap: (8.0, 8.0), ..flow() });
        let first = Card::plant(scene, list, false);
        let note = scene.add(node, plain_text());
        let mut row = DiscordAccountRow {
            node,
            setting,
            title,
            description,
            hint,
            scan,
            scan_icon: None,
            list,
            first,
            cards: Vec::new(),
            leaving: Vec::new(),
            missing: None,
            note,
            clients,
            scanning: false,
            disabled: false,
            scan_hovered: false,
            dressed: false,
        };
        row.disabled = row.dimmed(cx);
        row.redraw(cx);
        if !row.disabled {
            row.scan(cx, false);
        }
        Some(row)
    }

    // Redraws the row for its dimmed state and scans again when Rich Presence turns back on.
    pub fn update(&mut self, cx: &mut Cx) {
        let disabled = self.dimmed(cx);
        let woke = self.disabled && !disabled;
        self.disabled = disabled;
        self.redraw(cx);
        if woke {
            self.scan(cx, false);
        }
    }

    // Takes the clients a scan found and redraws the cards.
    pub fn found(&mut self, cx: &mut Cx, clients: Vec<DiscordClient>) {
        (self.clients, self.scanning) = (clients, false);
        self.redraw(cx);
    }

    // Handles the look again button, leaving cards' timers and picks, saving the chosen account.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        if self.hint.event(cx, event) {
            return true;
        }
        match event {
            Event::Hover { node, on } if *node == self.scan => {
                self.scan_hovered = *on;
                if let Some((_, icon)) = self.scan_icon {
                    if let Some(scene) = cx.scene() {
                        ink_to(scene, icon, SCAN_INK, *on);
                    }
                }
                return true;
            }
            Event::Timer(id) => {
                if let Some(at) = self.leaving.iter().position(|(timer, _)| timer == id) {
                    let (_, node) = self.leaving.remove(at);
                    cx.drop_node(node);
                    return true;
                }
            }
            _ => {}
        }
        if !self.scanning && activated(cx, self.scan, event) {
            self.scan(cx, true);
            return true;
        }
        let all = everyone(event);
        let mut picked = None;
        let mut took = false;
        match self.first.event(cx, event) {
            Some(true) => picked = Some(String::new()),
            Some(false) => took = true,
            None => {}
        }
        for (id, card) in &mut self.cards {
            match card.event(cx, event) {
                Some(true) => picked = Some(id.clone()),
                Some(false) => took = true,
                None => {}
            }
        }
        if let Some(missing) = self.missing.as_mut() {
            took |= missing.event(cx, event).is_some();
        }
        if let Some(value) = picked {
            store::set(cx, KEY, SettingValue::Text(value));
            return true;
        }
        took && !all
    }

    // Removes the row and its name tooltip.
    pub fn remove(self, cx: &mut Cx) {
        self.hint.remove(cx);
        cx.drop_node(self.node);
    }

    // Tells whether the row is dimmed because Rich Presence or what it depends on is off.
    fn dimmed(&self, cx: &mut Cx) -> bool {
        let stores = &cx.stores;
        let values = &stores.settings.values;
        row_disabled(self.setting, |id| values.get(id).map(String::as_str), stores.mods.master_enabled)
    }

    // Starts looking for running Discord clients and keeps the answer for the next time the row opens.
    fn scan(&mut self, cx: &mut Cx, force: bool) {
        self.scanning = true;
        self.redraw(cx);
        discord_clients(cx, force, |cx, screens, found| {
            cx.ui.slot::<LastSeen>().0 = found.clone();
            if let Some(row) = discord_row(screens) {
                row.found(cx, found);
            }
        });
    }

    // Redraws the whole row: its cards, dimmed state, texts, spinning scan icon and empty note.
    fn redraw(&mut self, cx: &mut Cx) {
        let value = cx.stores.settings.value(KEY).to_string();
        let measure = Stage::of(cx.ui).measure(&label("0", super::sans(12.5, 400), white(1.0)), 1.0).width.max(1.0);
        let first = DiscordCardProps {
            face: Face::Icon(USERS, white(0.7)),
            title: t("discord.firstAvailable"),
            subtitle: t("discord.firstAvailableHint"),
            active: value.is_empty(),
        };
        self.first.dress(cx, first);
        self.sync_cards(cx, &value);
        self.sync_missing(cx, &value);
        self.dressed = true;
        let Some(scene) = cx.scene() else {
            return;
        };
        let disabled = self.disabled;
        scene.set_input(self.node, Input { disabled, ..Input::default() });
        scene.set_access(self.node, Access { hidden: disabled, ..Access::new(Role::Group, "") });
        scene.set(self.node, Property::Opacity, if disabled { 0.5 } else { 1.0 });
        scene.set_content(
            self.title,
            Content::Text(label(&self.setting.title.text(), super::sans(14.0, 500), white(1.0))),
        );
        let mut look = label(&t(self.setting.description), super::sans(12.5, 400), white(0.55));
        (look.line_height, look.wrap) = (LEADING_SNUG, Some(MEASURE * measure));
        scene.set_content(self.description, Content::Text(look));
        let margin = Edges { top: Dim::Px(4.0), ..Edges::all(Dim::Px(0.0)) };
        scene.set_style(self.description, Style { margin, max: (Dim::Px(MEASURE * measure), Dim::Auto), ..flow() });
        let spin = self.scanning && !reduced();
        if self.scan_icon.is_none_or(|(spinning, _)| spinning != spin) {
            if let Some((_, old)) = self.scan_icon.take() {
                scene.remove(old);
            }
            let icon = plant_icon(scene, self.scan, Icon { shape: REFRESH_CW, size: 14.0, spin }, SCAN_INK.drawn(true));
            scene.set_input(icon, Input { hit: Hit::None, ..Input::default() });
            scene.set(icon, Property::Opacity, SCAN_INK.opacity(self.scan_hovered));
            self.scan_icon = Some((spin, icon));
        }
        let name = t("discord.scan");
        let input = pressable(Focus::Stop, self.scanning);
        scene.set_input(self.scan, Input { disabled: false, inert: self.scanning, ..input });
        scene.set_access(self.scan, Access::new(Role::Button, &name));
        scene.set(self.scan, Property::Opacity, if self.scanning { 0.4 } else { 1.0 });
        let quiet = !self.scanning && self.clients.is_empty();
        let mut note = label(&t("discord.noneFound"), super::sans(12.0, 400), white(0.55));
        note.wrap = Some(100_000.0);
        scene.set_content(self.note, Content::Text(note));
        let display = if quiet { Display::Flex } else { Display::None };
        let padding = Edges { top: 12.0, ..Edges::all(0.0) };
        scene.set_style(self.note, Style { display, padding, ..flow() });
        self.restack(cx);
    }

    // Matches the cards to the found clients, fading out the gone ones and popping in the new ones.
    fn sync_cards(&mut self, cx: &mut Cx, value: &str) {
        let wanted: Vec<String> = self.clients.iter().map(|client| client.id.clone()).collect();
        type Cards = Vec<(String, Card)>;
        let (kept, gone): (Cards, Cards) = self.cards.drain(..).partition(|(id, _)| wanted.contains(id));
        self.cards = kept;
        for (_, card) in gone {
            let timer = cx.timer(Duration::from_millis(LEAVE_MS));
            if let Some(scene) = cx.scene() {
                if let Some(spot) = scene.laid(card.node) {
                    scene.set_style(card.node, popped(spot));
                }
                scene.set_input(card.node, Input { hit: Hit::None, ..Input::default() });
                play(scene, card.node, list_out());
            }
            self.leaving.push((timer, card.node));
        }
        for client in self.clients.clone() {
            let props = DiscordCardProps {
                face: Face::Picture(client.avatar.clone(), client.name.clone()),
                title: client.name.clone(),
                subtitle: client_subtitle(&client),
                active: value == client.id,
            };
            match self.cards.iter_mut().find(|(id, _)| *id == client.id) {
                Some((_, card)) => card.dress(cx, props),
                None => {
                    let Some(scene) = cx.scene() else {
                        return;
                    };
                    let mut card = Card::plant(scene, self.list, true);
                    if self.dressed {
                        play(scene, card.node, list_in());
                    }
                    card.dress(cx, props);
                    self.cards.push((client.id.clone(), card));
                }
            }
        }
        let order = |id: &String| wanted.iter().position(|wanted| wanted == id).unwrap_or(usize::MAX);
        self.cards.sort_by_key(|(id, _)| order(id));
    }

    // Adds or removes the chosen account card shown while that account is not running.
    fn sync_missing(&mut self, cx: &mut Cx, value: &str) {
        let missing = chosen_missing(value, &self.clients);
        match (missing, self.missing.is_some()) {
            (true, false) => {
                if let Some(scene) = cx.scene() {
                    self.missing = Some(Card::plant(scene, self.list, false));
                }
            }
            (false, true) => {
                if let (Some(card), Some(scene)) = (self.missing.take(), cx.scene()) {
                    scene.remove(card.node);
                }
            }
            _ => {}
        }
        let props = DiscordCardProps {
            face: Face::Icon(USER_ROUND, white(0.45)),
            title: t("discord.chosenAccount"),
            subtitle: t("discord.notRunning"),
            active: true,
        };
        if let Some(card) = self.missing.as_mut() {
            card.dress(cx, props);
        }
    }

    // Puts the cards in order: First available, the found clients, leaving ones, then the missing one.
    fn restack(&mut self, cx: &mut Cx) {
        let Some(scene) = cx.scene() else {
            return;
        };
        let order = std::iter::once(self.first.node)
            .chain(self.cards.iter().map(|(_, card)| card.node))
            .chain(self.leaving.iter().map(|(_, node)| *node))
            .chain(self.missing.as_ref().map(|card| card.node));
        for (at, node) in order.enumerate() {
            scene.reorder(node, at);
        }
    }
}

mod appearance;
pub use appearance::*;

mod overlay;
pub use overlay::*;

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use crate::views::ipc::{MediaSlice, MediaType};

    use super::*;

    // ------------ Settings Page Tests ------------
    // The tab keys, the tabs in table order, how rows group, the underline's edges, the library column's breakpoint and
    // what the page reads.

    #[test]
    fn the_arrows_wrap_and_home_and_end_jump() {
        assert_eq!(tab_key_target(VK_RIGHT, 0, 7), Some(1));
        assert_eq!(tab_key_target(VK_RIGHT, 6, 7), Some(0));
        assert_eq!(tab_key_target(VK_LEFT, 0, 7), Some(6));
        assert_eq!(tab_key_target(VK_LEFT, 3, 7), Some(2));
        assert_eq!(tab_key_target(VK_HOME, 4, 7), Some(0));
        assert_eq!(tab_key_target(VK_END, 1, 7), Some(6));
        assert_eq!(tab_key_target(0x41, 1, 7), None);
        assert_eq!(tab_key_target(VK_RIGHT, 0, 0), None);
    }

    #[test]
    fn the_tabs_follow_the_table_and_mods_has_none() {
        let cats: Vec<SettingsCategory> = tabs().into_iter().map(|(cat, _)| cat).collect();
        use SettingsCategory::*;
        assert_eq!(cats, [General, Appearance, Games, Overlay, Launcher]);
        assert!(tabs().iter().all(|(_, tab)| assets::lucide(tab.icon).is_some()));
    }

    #[test]
    fn rows_group_by_runs_of_the_same_group() {
        let general = grouped(data::section(SettingsCategory::General).settings);
        let names: Vec<Option<&str>> = general.iter().map(|(name, _)| *name).collect();
        assert_eq!(
            names,
            [
                Some("settings.groups.languageAndStartup"),
                Some("settings.groups.windowBehavior"),
                Some("settings.groups.notificationsAndDiscord"),
                Some("settings.groups.gameDownloads"),
            ]
        );
        assert!(general[2].1.iter().any(|setting| setting.id == "osNotifications"));
        let appearance = grouped(data::section(SettingsCategory::Appearance).settings);
        assert!(appearance.iter().any(|(name, _)| *name == Some(HOME_GROUP)));
        assert!(appearance.iter().any(|(name, _)| *name == Some(SIDEBAR_GROUP)));
    }

    #[test]
    fn the_underline_spans_its_tab_and_the_library_narrows_at_1100() {
        let tab = Rect { x: 120.0, y: 0.0, w: 90.0, h: 40.0 };
        assert_eq!(underline_edges(tab, 700.0), (120.0, -490.0));
        assert_eq!(library_width(1100.0), 240.0);
        assert_eq!(library_width(1101.0), 292.0);
    }

    #[test]
    fn focus_moves_reach_every_part_and_timers_do_not() {
        assert!(everyone(&Event::Focus { node: None, keyboard: false }) && !everyone(&Event::Timer(1)));
    }

    // ------------ Setting Row Tests ------------
    // The switch value with and without invert, the dimming rules, the choices a row offers, the number box's shown
    // value and what leaving it saves, and the expander's line.

    fn row(id: &str) -> &'static Setting {
        let Some(found) = data::setting(id) else {
            panic!("{id} is in the settings table");
        };
        found
    }

    fn dimmed(id: &str, values: &[(&str, &str)], mods_enabled: bool) -> bool {
        let values: HashMap<&str, &str> = values.iter().copied().collect();
        row_disabled(row(id), |key| values.get(key).copied(), mods_enabled)
    }

    #[test]
    fn a_switch_is_on_by_its_value_and_an_inverted_one_by_the_opposite() {
        let (plain, shown) = (row("startOnBoot"), row("hideNewsPanel"));
        assert!(setting_on(plain, "true") && !setting_on(plain, "false") && !setting_on(plain, ""));
        assert!(!setting_on(shown, "true") && setting_on(shown, "false") && setting_on(shown, ""));
        assert!(!setting_on(row("launchAction"), "true"));
        assert_eq!((toggle_value(false, true), toggle_value(false, false)), ("true", "false"));
        assert_eq!((toggle_value(true, true), toggle_value(true, false)), ("false", "true"));
    }

    #[test]
    fn a_row_dims_under_an_off_parent_its_own_rule_and_mods_being_off() {
        assert!(dimmed("startOnBootAction", &[("startOnBoot", "false")], true));
        assert!(dimmed("startOnBootAction", &[], true));
        assert!(!dimmed("startOnBootAction", &[("startOnBoot", "true")], true));
        assert!(dimmed("reopenAfterGameClose", &[("launchAction", "close")], true));
        assert!(!dimmed("reopenAfterGameClose", &[("launchAction", "tray")], true));
        assert!(dimmed("showNsfwMods", &[], false) && !dimmed("showNsfwMods", &[], true));
        assert!(!dimmed("startOnBoot", &[("startOnBoot", "false")], false));
        assert!(dimmed("overlayShotQuality", &[("overlayEnabled", "false")], true));
    }

    #[test]
    fn only_a_folding_row_hides_under_its_off_parent() {
        let folded = |id: &str, values: &[(&str, &str)]| {
            let values: HashMap<&str, &str> = values.iter().copied().collect();
            row_folded(row(id), |key| values.get(key).copied())
        };
        assert!(folded("startOnBootAction", &[("startOnBoot", "false")]));
        assert!(folded("startOnBootAction", &[]));
        assert!(!folded("startOnBootAction", &[("startOnBoot", "true")]));
        assert!(!folded("overlayShotQuality", &[("overlayEnabled", "false")]));
        assert!(!folded("discordAccount", &[("discordPresence", "false")]));
        assert!(!folded("startOnBoot", &[]));
    }

    #[test]
    fn a_value_the_list_does_not_hold_is_still_offered_with_its_unit() {
        let list = vec![("0".to_string(), "Unlimited".to_string()), ("5".to_string(), "5 MB/s".to_string())];
        assert_eq!(options_for(list.clone(), "5", Some("MB/s")), list);
        assert_eq!(options_for(list.clone(), "", Some("MB/s")), list);
        let kept = options_for(list.clone(), "7", Some("MB/s"));
        assert_eq!(kept.last(), Some(&("7".to_string(), "7 MB/s".to_string())));
        let plain = options_for(list, "x", None);
        assert_eq!(plain.last(), Some(&("x".to_string(), "x".to_string())));
        let Kind::Select { options, .. } = row("language").kind else {
            panic!("the language row is a dropdown");
        };
        let languages = choices(options);
        assert_eq!(languages.first().map(|(value, _)| value.as_str()), Some("system"));
        assert!(languages.iter().any(|(value, _)| value == "en"));
    }

    #[test]
    fn the_number_box_shows_only_real_numbers_other_than_zero() {
        assert_eq!(shown_number("85"), "85");
        assert_eq!(shown_number("0"), "");
        assert_eq!(shown_number(""), "");
        assert_eq!(shown_number("8.5"), "");
        assert_eq!(shown_number("abc"), "");
    }

    #[test]
    fn leaving_the_number_box_clamps_and_saves_only_a_change() {
        assert_eq!(committed("120", "85", 40, 100, ""), ("100".to_string(), Some("100".to_string())));
        assert_eq!(committed("7", "85", 40, 100, ""), ("40".to_string(), Some("40".to_string())));
        assert_eq!(committed("85", "85", 40, 100, ""), ("85".to_string(), None));
        assert_eq!(committed("", "85", 40, 100, ""), ("85".to_string(), None));
        assert_eq!(committed("", "0", 40, 100, ""), (String::new(), None));
        assert_eq!(committed("", "250", 0, 10000, "0"), (String::new(), Some("0".to_string())));
        assert_eq!(committed("00", "250", 0, 10000, "0"), (String::new(), Some("0".to_string())));
        assert_eq!(committed("0", "0", 0, 10000, "0"), (String::new(), None));
        assert_eq!(committed("99999", "250", 0, 10000, "0"), ("10000".to_string(), Some("10000".to_string())));
        assert_eq!(committed("012", "250", 0, 10000, "0"), ("12".to_string(), Some("12".to_string())));
    }

    #[test]
    fn the_expander_shows_its_summary_shut_and_its_description_open() {
        assert_eq!(expander_line(false, Some("On"), Some("Long")), Some("On".to_string()));
        assert_eq!(expander_line(true, Some("On"), Some("Long")), Some("Long".to_string()));
        assert_eq!(expander_line(true, Some("On"), None), Some("On".to_string()));
        assert_eq!(expander_line(false, None, Some("Long")), None);
        assert_eq!(expander_line(false, Some(""), None), None);
    }

    #[test]
    fn rows_read_the_settings_mods_and_language_bits() {
        for bit in [Changed::SETTINGS, Changed::MODS, Changed::LANGUAGE] {
            assert!(SettingRow::reads().meets(bit));
        }
        assert!(!SettingRow::reads().meets(Changed::QUEUE));
        assert_eq!(number_frame().border.map(|line| line.color), Some(white(0.15)));
        let ring = number_ring().border.map_or(0.0, |line| line.color.a);
        assert!((0.15 + ring * (1.0 - 0.15) - 0.3).abs() < 1e-6);
        let look = number_look("0");
        assert_eq!((look.digits, look.max_len, look.placeholder.as_str()), (true, Some(DRAFT_DIGITS), "0"));
    }

    // ------------ Discord Account Row Tests ------------
    // A client's second line, the chosen account counted missing only when it is set and not running, the card looks
    // and the initial letter.

    fn client(id: &str, name: &str, tag: &str) -> DiscordClient {
        DiscordClient { id: id.to_string(), name: name.to_string(), tag: tag.to_string(), avatar: String::new() }
    }

    #[test]
    fn a_client_shows_its_tag_unless_it_is_its_name() {
        assert_eq!(client_subtitle(&client("1", "Ana", "ana_99")), "@ana_99");
        assert_eq!(client_subtitle(&client("1", "Ana", "Ana")), "Signed in");
        assert_eq!(client_subtitle(&client("1", "Ana", "")), "Signed in");
    }

    #[test]
    fn the_chosen_account_is_missing_only_when_set_and_not_running() {
        let clients = [client("1", "Ana", ""), client("2", "Bo", "")];
        assert!(!chosen_missing("", &clients));
        assert!(!chosen_missing("2", &clients));
        assert!(chosen_missing("3", &clients));
        assert!(chosen_missing("3", &[]));
    }

    #[test]
    fn the_chosen_card_takes_the_accent_outline_and_the_others_brighten_on_hover() {
        let (rest, hover, ink) = card_looks(true);
        assert_eq!((rest.clone(), ink), (hover, Ink::fixed(white(1.0))));
        assert_eq!(rest.border.map(|line| line.color), Some(Color { a: 0.6, ..ACCENT_B }));
        let chosen = rest.fill;
        let (rest, hover, ink) = card_looks(false);
        assert_eq!(rest.fill, chosen);
        assert_eq!(rest.border.map(|line| line.color), Some(white(0.1)));
        assert_eq!(hover.border.map(|line| line.color), Some(white(0.25)));
        assert_eq!((ink.opacity(false), ink.opacity(true)), (0.7, 1.0));
        assert_eq!((initial("ana"), initial("")), ("A".to_string(), String::new()));
        assert_eq!(BoxLook::default().radius, Corners::default());
    }

    // ------------ Appearance Editors Tests ------------
    // The sidebar's games with the picked one added, the Home screen rows, and the card stages' sizes the preload
    // warms.

    #[test]
    fn the_picked_game_joins_the_sidebars_list_when_it_is_hidden() {
        let mut stores = Stores::default();
        assert_eq!(sidebar_games(&stores).len(), GameId::BASE.len());
        stores.library.visible = vec![GameId::Wuwa];
        assert_eq!(with_selected(sidebar_games(&stores), GameId::Zzz), [GameId::Wuwa, GameId::Zzz]);
        assert_eq!(with_selected(sidebar_games(&stores), GameId::Wuwa), [GameId::Wuwa]);
        assert_eq!(home_rows().len(), 4);
    }

    #[test]
    fn the_card_stages_share_one_line_by_their_grow_or_take_the_column() {
        let ((wide, tall), icon) = stage_sizes(1016.0);
        assert_eq!((wide, tall, icon), (550.0, 309.375, (366.0, 309.375)));
        assert_eq!(stage_sizes(600.0), ((558.0, 313.875), (558.0, ICON_STAGE_MIN)));
        assert_eq!(stage_sizes(796.0), ((418.0, 235.125), (278.0, 235.125)));
        let stores = Stores::default();
        let listed = artwork_pictures(&stores, GameId::Dna, 1016.0);
        let wallpaper = media_look(&wallpaper_shown(&stores, GameId::Dna).0);
        let warmed = listed.iter().any(|(look, at)| Some(look) == wallpaper.as_ref() && *at == (wide, tall));
        assert_eq!(wallpaper.is_some(), warmed);
    }

    // ------------ Game Colors Tests ------------
    // Colours as text and the picker's presets, and the sample week's colour slots.

    #[test]
    fn a_colour_reads_as_its_hex_and_the_presets_hold_sixteen_distinct_ones() {
        let mut overrides = HashMap::new();
        assert_eq!(color_text(GameId::Wuwa, &overrides), hex(game(GameId::Wuwa).color));
        overrides.insert(GameId::Wuwa, "#abc".to_string());
        assert_eq!(color_text(GameId::Wuwa, &overrides), "#abc");
        overrides.insert(GameId::Wuwa, "nope".to_string());
        assert_eq!(color_text(GameId::Wuwa, &overrides), hex(game(GameId::Wuwa).color));
        let presets = color_presets();
        assert!(presets.len() <= 16 && presets.iter().all(|hex| hex.starts_with('#') && hex.len() == 7));
        let mut unique = presets.clone();
        unique.dedup();
        assert_eq!(unique.len(), presets.len());
    }

    #[test]
    fn the_sample_week_numbers_its_colour_slots_in_order() {
        let week = sample_week();
        assert_eq!(week.len(), 7);
        assert_eq!(week[0], vec![(0, 46.0), (1, 22.0)]);
        assert_eq!(week[1][2], (4, 12.0));
        assert_eq!(week.iter().map(Vec::len).sum::<usize>(), 17);
    }

    // ------------ Home Preview Tests ------------
    // A moving wallpaper shows its still, the switches and the sidebar's list decide what the preview draws, and its
    // pictures are listed at the sizes it draws them.

    #[test]
    fn a_video_wallpaper_shows_the_still_under_it() {
        let mut stores = Stores::default();
        let video = MediaSlice { kind: MediaType::Custom, path: Some("C:/clips/loop.mp4".into()) };
        stores.customization.wallpaper.insert(GameId::Dna, video);
        assert_eq!(still_of(GameId::Dna, &stores), wallpaper_for(GameId::Dna, None, None, false));
        let picture = MediaSlice { kind: MediaType::Custom, path: Some("C:/pics/mine.png".into()) };
        stores.customization.wallpaper.insert(GameId::Dna, picture.clone());
        assert_eq!(still_of(GameId::Dna, &stores), wallpaper_for(GameId::Dna, Some(&picture), None, false));
    }

    #[test]
    fn the_preview_lists_its_pictures_at_the_sizes_it_draws_them() {
        let mut stores = Stores::default();
        let picture = MediaSlice { kind: MediaType::Custom, path: Some("C:/pics/mine.png".into()) };
        stores.customization.wallpaper.insert(GameId::Dna, picture);
        let still = media_look(&still_of(GameId::Dna, &stores));
        let sized = |pictures: &[(ImageLook, (f32, f32))], area: (f32, f32)| {
            pictures.iter().any(|(look, at)| *at == area && Some(look) == still.as_ref())
        };
        let listed = pictures(&stores, GameId::Dna);
        assert_eq!(still.is_some(), sized(&listed, WIN) && sized(&listed, NEWS_CARD));
        let icons = rail_games(&stores).into_iter().filter(|(_, source)| source.is_some()).count();
        assert_eq!(listed.iter().filter(|(_, at)| *at == (RAIL_ICON, RAIL_ICON)).count(), icons);
        stores.settings.values.insert("hideNewsPanel".into(), "true".into());
        assert!(!sized(&pictures(&stores, GameId::Dna), NEWS_CARD));
    }

    #[test]
    fn the_rail_window_centres_the_game_and_stays_inside_the_list() {
        let games = GameId::BASE.to_vec();
        assert_eq!(rail_window(&games, games[0]), games[..5].to_vec());
        assert_eq!(rail_window(&games, games[6]), games[4..9].to_vec());
        assert_eq!(rail_window(&games, games[games.len() - 1]), games[games.len() - 5..].to_vec());
        assert_eq!(rail_window(&games[..3], games[1]), games[..3].to_vec());
    }

    #[test]
    fn the_switches_hide_their_parts_and_the_preview_is_a_third_of_the_window() {
        let mut stores = Stores::default();
        assert!(shown(&stores, "hideSocials"));
        stores.settings.values.insert("hideSocials".into(), "true".into());
        assert!(!shown(&stores, "hideSocials"));
        assert_eq!((SCALE, WIN.1 * SCALE), (0.375, 270.0));
    }

    // ------------ Overlay Panel Tests ------------
    // Which setting changes read the config again, the screenshot rows JPEG adds, and the icon each track wears.

    #[test]
    fn overlay_settings_and_the_launch_action_read_the_config_again() {
        assert!(reloads_on("overlayEnabled") && reloads_on("overlayRecFps") && reloads_on("launchAction"));
        assert!(!reloads_on("closeAction") && !reloads_on("language"));
        let mut stores = Stores::default();
        stores.settings.values.insert("language".into(), "en".into());
        stores.settings.values.insert("overlayShotFormat".into(), "png".into());
        let watched = watched_settings(&stores);
        assert!(watched.iter().all(|(key, _)| reloads_on(key)));
        assert!(watched.contains(&("overlayShotFormat".to_string(), "png".to_string())));
        assert!(watched.windows(2).all(|pair| pair[0] <= pair[1]));
    }

    #[test]
    fn the_quality_row_shows_only_for_jpeg() {
        let mut stores = Stores::default();
        stores.settings.values.insert("overlayShotFormat".into(), "png".into());
        assert!(shot_rows(&stores).iter().all(|row| row.id != "overlayShotQuality"));
        stores.settings.values.insert("overlayShotFormat".into(), "jpeg".into());
        assert!(shot_rows(&stores).iter().any(|row| row.id == "overlayShotQuality"));
        assert!(!overlay_rows("settings.groups.recording").is_empty());
    }

    #[test]
    fn each_track_wears_its_icon() {
        assert_eq!(track_icon("mic"), MIC);
        assert_eq!(track_icon("discord"), MESSAGE_CIRCLE);
        assert_eq!(track_icon("game"), GAMEPAD_2);
        assert_eq!(track_icon("desktop"), VOLUME_2);
        assert_eq!(track_icon("other"), VOLUME_2);
        assert_eq!(capture_frame(true, true).border.map(|line| line.color), Some(white(1.0)));
    }
}
