// ------------ Layout ------------
// The window's frame: sidebar, wallpaper, banners, toasts, notifications, first-run setup and window controls.

use std::time::{Duration, Instant};

use peebify_ui::event::{Access, Cursor, Event, Focus, Hit, Input, LayerId, Live, Phase, Role};
use peebify_ui::glass::GlassLook;
use peebify_ui::image::{Fit, ImageLook, Source};
use peebify_ui::layer::{self, Dismiss};
use peebify_ui::look::{
    Align, Border, BoxLook, Clip, Columns, Content, Corners, Dim, Direction, Display, Edges, Fill, Position, Shadow,
    Sides, Style,
};
use peebify_ui::motion::{self as kit_motion, Timed};
use peebify_ui::path::PathLook;
use peebify_ui::runs::Trim;
use peebify_ui::scene::{NodeId, Property, Scene};
use peebify_ui::scroll::{self, Axis, Bar, ScrollLook};
use peebify_ui::spring::{Motion, Spring};
use peebify_ui::text::{LineHeight, TextLook};
use peebify_ui::thread::Ui;
use peebify_ui::{access, focus, frame, motion, video, window, Color, Rect};

use crate::views::actions::{is_active_job, media_look, overall_percent};
use crate::views::app::{self, Cx};
use crate::views::assets::{
    css, css_curve, fade, icon_fallback, icon_src_for, key_target, preview_order, shift_for, tween, wallpaper_for,
    Lifting, MediaSrc, Reorder, ARROW_RIGHT, BELL, CAMERA, CHECK, CIRCLE_DOT, DOWNLOAD, EASE_BUD, EASE_IN, EASE_IN_OUT,
    EASE_OUT, EASE_OUT_SOFT, GAMEPAD_2, HISTORY, HOME, HOVER_MS, IMAGES, KEY_HINT, LAYERS, LAYOUT_TWEEN, LIFT_SCALE,
    LINEAR, LINE_CHART, LOADER_2, MINUS, PANEL_SLIDE, PUZZLE, RAIL_STRETCH_DOWN, RAIL_STRETCH_SCALE, RAIL_STRETCH_UP,
    REFRESH_CW, SETTINGS, SETTLE_MS, SHIFT_MS, SPRING_BADGE, SPRING_DRIP, SPRING_FLOW, SPRING_JELLY, SPRING_THUMB,
    SQUARE, SWAP_MS, USER_ROUND, WIFI, WIFI_OFF, X,
};
use crate::views::data::{game, region, GameId};
use crate::views::home::job_look;
use crate::views::ipc::{
    channel_label, close_window, minimize_window, network_recheck, open_logs_folder, toggle_maximize_window, QueueJob,
};
use crate::views::menus::{Fold, Hint, HintProps, IconButton, IconButtonProps, IconLook, Placement};
use crate::views::store::{
    auto_install, dismiss_auto_restart, dismiss_ready_card, dismiss_rollback_card, maximized_changed, move_to,
    network_changed, notif_icon, notif_icon_colors, postpone_auto_restart, restart_for_update, seen, set_active_game,
    set_preview, set_view, Changed, LibraryStore, NotifAction, NotifType, Notification, SettingsStore, Stores, Target,
    View,
};
use crate::views::text::{self, fmt_rel_time, t, tv, unwatch_now, watch_now, Arg};
use crate::views::widgets::{
    activated, filled, flow, glyph, ink_to, label, lit, name_of, pad, plain_box, plain_text, plant_icon, plate,
    pressable, ActionButton, ButtonProps, CrossfadeMedia, CrossfadeProps, Icon, Ink, MediaOut, Toggle, ToggleProps,
    Wave,
};
use crate::views::{
    accent_grad, assets, black, hairline, pill, progress_fill, store, white, Recipe, ACCENT_B, CLEAR, GLASS_BORDER,
    GLASS_STRONG, JOB_CARD, LEADING_SNUG, LEADING_TIGHT, ON_ACCENT, RADIUS_CARD, RADIUS_KEY, RADIUS_SMALL, RADIUS_TILE,
    RADIUS_UI, SHADOW_2XL, Z_PANEL,
};

mod notifications;
use notifications::WRAPS;
pub use notifications::{notifications_reads, panel_reads, pill_look, plant_tile, NotificationPanel, ToastLayer};
mod sidebar;
pub(crate) use sidebar::ICON;
pub use sidebar::{announce_moved, rail_nav, sidebar_reads, Sidebar};
mod first_run;
pub use first_run::{first_run_reads, FirstRunSetup};

// ------------ Window Chrome ------------
// What frames every page: the window controls, the status banners with the launcher's update cards, the
// wallpaper layer and the page drawn when one fails.

// ------------ Window Controls ------------
// The bell and the minimise, maximise and close buttons in the top right corner, in one glass pill that never changes
// size, and the transparent strips around them that drag the window. First run draws its own copy without the bell.

const STRIP_HEIGHT: f32 = 32.0;
const BADGE_FROM: f32 = 0.4;
const RESTORE: &[&str] = &[
    "M4 8H14a2 2 0 0 1 2 2V20a2 2 0 0 1 -2 2H4a2 2 0 0 1 -2 -2V10a2 2 0 0 1 2 -2Z",
    "M20 16c1.1 0 2-.9 2-2V4c0-1.1-.9-2-2-2H10c-1.1 0-2 .9-2 2",
];

// Returns the store changes that make the window controls redraw.
pub fn chrome_reads() -> Changed {
    Changed::NOTIFICATIONS | Changed::UI | Changed::LANGUAGE
}

// ------------ Drag Strips ------------
// The 32 px strip along the top between the rail and the controls (first run: from the left edge to its controls).

// Returns the drag strip along the top between the rail and the controls, or the setup's controls.
pub fn strips(width: f32, setup_open: bool) -> Rect {
    let (left, right) = if setup_open { (0.0, 124.0) } else { (60.0, 158.0) };
    Rect { x: left, y: 0.0, w: (width - left - right).max(0.0), h: STRIP_HEIGHT }
}

// Sets the window's draggable caption to the drag strip for the current width.
pub fn set_caption(cx: &mut Cx, setup_open: bool) {
    let client = window::client(cx.ui, cx.window);
    frame::set_caption(cx.ui, cx.window, &[strips(client.w, setup_open)]);
}

// Returns a window control button with its label, icon and the pill's button look.
fn button(label: String, aria: Option<String>, shape: &'static [&'static str], size: f32) -> IconButtonProps {
    let look = IconLook {
        side: 30.0,
        radius: RADIUS_KEY,
        fill: white(0.0),
        hover_fill: white(0.1),
        ink: Ink::fixed(white(1.0)),
        press_scale: None,
    };
    let icon = Some(Icon { shape, size, spin: false });
    IconButtonProps { label, aria, placement: Placement::Bottom, look, icon, ..IconButtonProps::default() }
}

// Returns the bell button, naming the unread count when there is one.
fn bell_props(unread: usize) -> IconButtonProps {
    let aria = (unread > 0).then(|| tv("layout.window.notificationsUnread", &[("count", Arg::Number(unread as f64))]));
    button(t("common.notifications"), aria, BELL, 15.0)
}

// Returns the maximise button, or the restore button while the window is maximised.
fn maximize_props(maximized: bool) -> IconButtonProps {
    if maximized {
        button(t("layout.window.restore"), None, RESTORE, 14.0)
    } else {
        button(t("common.maximize"), None, SQUARE, 14.0)
    }
}

// ------------ The Pill ------------

pub struct WindowControls {
    pub node: NodeId,
    pub bell: Option<IconButton>,
    badge: Option<(NodeId, NodeId)>,
    minimize: IconButton,
    maximize: IconButton,
    close: IconButton,
    unread: usize,
    maximized: bool,
}

impl WindowControls {
    // Builds the controls pill, with or without the bell.
    pub fn plant(cx: &mut Cx, parent: NodeId, with_bell: bool) -> WindowControls {
        let node = cx.scene().map_or(parent, |scene| {
            let node = scene.add(parent, pill_look());
            let inset = Edges { top: Dim::Px(12.0), right: Dim::Px(14.0), bottom: Dim::Auto, left: Dim::Auto };
            let pill = Style {
                position: Position::Absolute,
                inset,
                direction: Direction::Row,
                align: Align::Center,
                padding: Edges { top: 3.0, right: 7.0, bottom: 3.0, left: 7.0 },
                ..Style::default()
            };
            scene.set_style(node, pill);
            node
        });
        let unread = cx.stores.notifications.items.iter().filter(|item| !item.read).count();
        let maximized = cx.stores.ui.maximized;
        let bell = with_bell.then(|| IconButton::plant(cx, node, bell_props(unread)));
        let minimize = IconButton::plant(cx, node, button(t("common.minimize"), None, MINUS, 15.0));
        let maximize = IconButton::plant(cx, node, maximize_props(maximized));
        let close = IconButton::plant(cx, node, button(t("common.close"), None, X, 15.0));
        let mut controls = WindowControls { node, bell, badge: None, minimize, maximize, close, unread: 0, maximized };
        controls.expand_bell(cx, unread);
        controls.show_unread(cx, unread);
        controls
    }

    // Tells screen readers whether the bell's panel is open.
    fn expand_bell(&self, cx: &mut Cx, unread: usize) {
        let open = cx.stores.notifications.open;
        let (Some(bell), Some(scene)) = (self.bell.as_ref().map(|bell| bell.node), cx.scene()) else {
            return;
        };
        let props = bell_props(unread);
        let name = name_of(&props.aria, &props.label);
        scene.set_access(bell, Access { expanded: Some(open), ..Access::new(Role::Button, &name) });
    }

    // Refreshes the buttons' words, the maximise state and the unread badge.
    pub fn update(&mut self, cx: &mut Cx) {
        let unread = cx.stores.notifications.items.iter().filter(|item| !item.read).count();
        let maximized = cx.stores.ui.maximized;
        if let Some(bell) = self.bell.as_mut() {
            bell.set(cx, bell_props(unread));
        }
        self.expand_bell(cx, unread);
        self.minimize.set(cx, button(t("common.minimize"), None, MINUS, 15.0));
        self.maximize.set(cx, maximize_props(maximized));
        self.close.set(cx, button(t("common.close"), None, X, 15.0));
        self.maximized = maximized;
        if unread != self.unread {
            self.show_unread(cx, unread);
        }
    }

    // Handles the bell, minimise, maximise and close buttons.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        if self.bell.as_mut().and_then(|bell| bell.event(cx, event)).is_some() {
            cx.stores.notifications.toggle_panel();
            cx.stores.changed.insert(Changed::NOTIFICATIONS);
            return true;
        }
        if self.minimize.event(cx, event).is_some() {
            minimize_window(cx);
            return true;
        }
        if self.maximize.event(cx, event).is_some() {
            toggle_maximize_window(cx, |cx, _, maximized| maximized_changed(cx.stores, maximized));
            return true;
        }
        if self.close.event(cx, event).is_some() {
            close_window(cx);
            return true;
        }
        false
    }

    // Takes the controls and their buttons out of the scene.
    pub fn remove(self, cx: &mut Cx) {
        for button in [self.bell, Some(self.minimize), Some(self.maximize), Some(self.close)].into_iter().flatten() {
            button.remove(cx);
        }
        cx.drop_node(self.node);
    }

    // Shows the unread count badge on the bell with a pop, or removes it at zero.
    fn show_unread(&mut self, cx: &mut Cx, unread: usize) {
        self.unread = unread;
        let Some(bell) = self.bell.as_ref().map(|bell| bell.node) else {
            return;
        };
        let Some(scene) = cx.scene() else {
            return;
        };
        if unread == 0 {
            if let Some((badge, _)) = self.badge.take() {
                scene.remove(badge);
            }
            return;
        }
        let (badge, text) = match self.badge {
            Some(badge) => badge,
            None => {
                let rim = Border {
                    width: 1.5,
                    color: Color { r: 18, g: 18, b: 22, a: 0.8 },
                    sides: Sides::all(),
                    dashed: false,
                };
                let look =
                    BoxLook { fill: accent_grad(), border: Some(rim), radius: Corners::all(7.5), shadows: Vec::new() };
                let badge = scene.add(bell, Content::Box(look));
                let inset = Edges { top: Dim::Px(1.0), right: Dim::Px(1.0), bottom: Dim::Auto, left: Dim::Auto };
                let style = Style {
                    position: Position::Absolute,
                    inset,
                    size: (Dim::Auto, Dim::Px(15.0)),
                    min: (Dim::Px(15.0), Dim::Auto),
                    padding: Edges { top: 0.0, right: 4.5, bottom: 0.0, left: 4.5 },
                    align: Align::Center,
                    justify: Align::Center,
                    ..Style::default()
                };
                scene.set_style(badge, style);
                let text = scene.add(badge, Content::Text(label("", super::sans(9.0, 500), ON_ACCENT)));
                self.badge = Some((badge, text));
                (badge, text)
            }
        };
        let mut look = label(&unread.to_string(), super::sans(9.0, 500), ON_ACCENT);
        look.line_height = peebify_ui::text::LineHeight::Times(1.0);
        scene.set_content(text, Content::Text(look));
        scene.set(badge, Property::Scale, BADGE_FROM);
        scene.animate(badge, &[(Property::Scale, 1.0)], SPRING_BADGE);
    }
}

// ------------ Banners ------------
// The status cards that drop in at the top of the window and their parts, the column they hang in between the rail and
// the window controls, the offline banner and the launcher update card.

const CARD_WIDTH: f32 = 480.0;
const SHOW_FADE: Timed = Timed { curve: EASE_BUD, ms: 160 };
const HIDE: Timed = Timed { curve: EASE_IN, ms: 240 };
const STRIP_TICK: Timed = Timed { curve: LINEAR, ms: 1000 };
const DROP: [(Property, f32); 4] =
    [(Property::Opacity, 0.0), (Property::OffsetY, -44.0), (Property::ScaleX, 0.55), (Property::ScaleY, 0.7)];
const RAISE: [(Property, f32); 4] =
    [(Property::Opacity, 0.0), (Property::OffsetY, -44.0), (Property::ScaleX, 0.7), (Property::ScaleY, 0.8)];
const RETRY_SECONDS: f64 = 15.0;
const RECOVERED: Duration = Duration::from_millis(2400);
const TICK: Duration = Duration::from_secs(1);

// ------------ What A Card Shows ------------
// A faint tile with its icon in the colour of what the card means, a title with one detail line, at most one button,
// a close button, and the strip along the bottom edge that shows any timed wait.

pub const TILE_FILL: Color = white(0.05);

#[derive(Clone, Debug, Default, PartialEq)]
pub struct PillSpec {
    pub label: String,
    pub disabled: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Strip {
    pub left: f32,
    pub paused: bool,
    pub drain: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CardSpec {
    pub icon: Icon,
    pub tone: NotifType,
    pub title: String,
    pub detail: String,
    pub pill: Option<PillSpec>,
    pub close: Option<String>,
    pub strip: Option<Strip>,
}

impl CardSpec {
    // Returns the card's kinds of parts, which decide whether a change plants them again.
    fn shape(&self) -> (bool, bool, bool) {
        (self.pill.is_some(), self.close.is_some(), self.strip.is_some())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CardOut {
    Pill,
    Close,
    Hover(bool),
    Gone,
}

// ------------ Pill Button ------------
// The card's one small button, in the neutral button's faint fill and line, faded and inert while off.

pub struct Pill {
    pub node: NodeId,
    text: NodeId,
    spec: PillSpec,
}

impl Pill {
    // Builds a pill button for a card.
    fn plant(scene: &mut Scene, parent: NodeId, spec: PillSpec) -> Pill {
        let node = scene.add(parent, plain_box());
        let text = scene.add(node, plain_text());
        let mut pill = Pill { node, text, spec: PillSpec::default() };
        pill.dress(scene, spec);
        pill
    }

    // Draws the neutral button, faded and inert while off.
    fn dress(&mut self, scene: &mut Scene, spec: PillSpec) {
        let ink = white(1.0);
        let rest = plate(white(0.05), Some((white(0.15), false)), RADIUS_UI);
        let hover = plate(white(0.12), Some((white(0.25), false)), RADIUS_UI);
        let style = Style {
            size: (Dim::Auto, Dim::Px(28.0)),
            align: Align::Center,
            padding: Edges { top: 0.0, right: 14.0, bottom: 0.0, left: 14.0 },
            shrink: 0.0,
            ..flow()
        };
        scene.set_content(self.node, Content::Box(rest.clone()));
        scene.set_style(self.node, style);
        let inert = Input { inert: true, cursor: Cursor::NotAllowed, ..pressable(Focus::Stop, false) };
        scene.set_input(self.node, if spec.disabled { inert } else { pressable(Focus::Stop, false) });
        scene.set_states(self.node, lit(&rest, hover, None));
        scene.set_access(self.node, Access::new(Role::Button, &spec.label));
        scene.set(self.node, Property::Opacity, if spec.disabled { 0.45 } else { 1.0 });
        scene.set_content(self.text, Content::Text(label(&spec.label, super::sans(12.0, 600), ink)));
        self.spec = spec;
    }

    // Tells whether the pill was activated while it is on.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        !self.spec.disabled && activated(cx, self.node, event)
    }
}

// ------------ Status Card ------------
// The card drips down from the top edge on the drip spring and rises away when it goes; its parts are planted again
// only when their kinds change, so a countdown or a changed line never replays the entrance.

#[derive(Default)]
struct Parts {
    nodes: Vec<NodeId>,
    tile: Option<NodeId>,
    icon: Option<NodeId>,
    title: Option<NodeId>,
    detail: Option<NodeId>,
    pill: Option<Pill>,
    close: Option<IconButton>,
    strip: Option<NodeId>,
}

pub struct StatusCard {
    pub node: NodeId,
    parts: Parts,
    spec: CardSpec,
    leaving: Option<u32>,
}

// Returns the status card's rounded glass.
fn card_look() -> Content {
    Content::Glass(GlassLook { radius: Corners::all(RADIUS_UI), ..super::glass(Recipe::Status) })
}

// Returns the style every card shares: one width, even padding, its parts in a row.
fn card_style() -> Style {
    Style {
        direction: Direction::Row,
        align: Align::Center,
        gap: (12.0, 0.0),
        padding: Edges::all(12.0),
        size: (Dim::Px(CARD_WIDTH), Dim::Auto),
        max: (Dim::Pct(100.0), Dim::Auto),
        shrink: 1.0,
        ..flow()
    }
}

impl StatusCard {
    // Drops the status card into place once its contents have been drawn.
    pub fn plant(cx: &mut Cx, parent: NodeId, spec: CardSpec) -> StatusCard {
        let mut card = StatusCard { node: parent, parts: Parts::default(), spec: spec.clone(), leaving: None };
        let Some(scene) = cx.scene() else {
            return card;
        };
        card.node = scene.add(parent, card_look());
        scene.set_style(card.node, card_style());
        scene.set_input(card.node, Input { hit: Hit::Box, ..Input::default() });
        scene.set_access(card.node, Access::new(Role::Status, ""));
        scene.prepare_reveal(card.node);
        if !motion::reduced() {
            scene.set_origin(card.node, (0.5, 0.0));
            for (property, value) in DROP {
                scene.set(card.node, property, value);
            }
            let rest = [(Property::OffsetY, 0.0), (Property::ScaleX, 1.0), (Property::ScaleY, 1.0)];
            scene.animate(card.node, &rest, SPRING_DRIP);
            scene.animate(card.node, &[(Property::Opacity, 1.0)], SHOW_FADE);
        }
        card.build(cx);
        card
    }

    // Shows a new spec, planting the parts again only when their kinds change and never while leaving.
    pub fn set(&mut self, cx: &mut Cx, spec: CardSpec) {
        if spec == self.spec || self.leaving.is_some() {
            return;
        }
        let rebuild = spec.shape() != self.spec.shape();
        let old = std::mem::replace(&mut self.spec, spec);
        if rebuild {
            self.clear(cx);
            self.build(cx);
            return;
        }
        self.refresh(cx, &old);
    }

    // Raises the card away and sets the timer that removes it, safe to call twice.
    pub fn leave(&mut self, cx: &mut Cx) {
        if self.leaving.is_some() {
            return;
        }
        if let Some(scene) = cx.scene() {
            scene.animate(self.node, &RAISE, HIDE);
        }
        self.leaving = Some(cx.timer(Duration::from_millis(u64::from(HIDE.ms))));
    }

    // Reports the card's hover, close, pill presses and when it has gone after leaving.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<CardOut> {
        if let Event::Timer(id) = event {
            if self.leaving == Some(*id) {
                cx.drop_node(self.node);
                return Some(CardOut::Gone);
            }
        }
        if self.leaving.is_some() {
            return None;
        }
        if let Event::Hover { node, on } = event {
            if *node == self.node {
                return Some(CardOut::Hover(*on));
            }
        }
        if let Some(close) = self.parts.close.as_mut() {
            if close.event(cx, event).is_some() {
                return Some(CardOut::Close);
            }
        }
        self.parts.pill.as_mut().is_some_and(|pill| pill.event(cx, event)).then_some(CardOut::Pill)
    }

    // Removes the card's parts and its close button.
    fn clear(&mut self, cx: &mut Cx) {
        let parts = std::mem::take(&mut self.parts);
        if let Some(close) = parts.close {
            close.remove(cx);
        }
        if let Some(scene) = cx.scene() {
            for node in parts.nodes {
                scene.remove(node);
            }
        }
    }

    // Plants the card's tile, words, pills, countdown strip and close button for its spec.
    fn build(&mut self, cx: &mut Cx) {
        let spec = self.spec.clone();
        let Some(scene) = cx.scene() else {
            return;
        };
        let mut parts = Parts::default();
        let tile = scene.add(self.node, plain_box());
        scene.set_style(
            tile,
            Style {
                size: (Dim::Px(32.0), Dim::Px(32.0)),
                align: Align::Center,
                justify: Align::Center,
                shrink: 0.0,
                ..flow()
            },
        );
        parts.nodes.push(tile);
        parts.tile = Some(tile);
        let column = scene.add(self.node, Content::Group);
        scene.set_style(
            column,
            Style { direction: Direction::Column, grow: 1.0, shrink: 1.0, min: (Dim::Px(0.0), Dim::Auto), ..flow() },
        );
        parts.nodes.push(column);
        parts.title = Some(scene.add(column, plain_text()));
        parts.detail = Some(scene.add(column, plain_text()));
        if let Some(wanted) = spec.pill.clone() {
            let pill = Pill::plant(scene, self.node, wanted);
            parts.nodes.push(pill.node);
            parts.pill = Some(pill);
        }
        if spec.strip.is_some() {
            let edge = scene.add(self.node, Content::Group);
            let within = Style { position: Position::Absolute, inset: Edges::all(Dim::Px(1.0)), ..Style::default() };
            scene.set_style(edge, within);
            scene.set_input(edge, Input { hit: Hit::None, ..Input::default() });
            scene.set_clip(edge, Clip::Rounded(Corners::all(RADIUS_UI - 1.0)));
            let track = scene.add(edge, Content::Box(plate(white(0.06), None, 0.0)));
            let inset = Edges { top: Dim::Auto, right: Dim::Px(0.0), bottom: Dim::Px(0.0), left: Dim::Px(0.0) };
            scene.set_style(
                track,
                Style { position: Position::Absolute, inset, size: (Dim::Auto, Dim::Px(3.0)), ..Style::default() },
            );
            let glow = Shadow { dx: 0.0, dy: 0.0, blur: 8.0, spread: 0.0, color: white(0.45), inset: false };
            let fill = peebify_ui::look::BoxLook {
                fill: progress_fill(),
                border: None,
                radius: Corners { tl: 0.0, tr: 1.5, br: 1.5, bl: 0.0 },
                shadows: vec![glow],
            };
            let bar = scene.add(track, Content::Box(fill));
            scene.set_style(
                bar,
                Style { position: Position::Absolute, inset: Edges::all(Dim::Px(0.0)), ..Style::default() },
            );
            scene.set_origin(bar, (0.0, 0.5));
            parts.nodes.push(edge);
            parts.strip = Some(bar);
        }
        self.parts = parts;
        if let Some(close) = spec.close.clone() {
            self.parts.close = Some(IconButton::plant(cx, self.node, close_props(close)));
        }
        let unset = Icon { shape: &[], size: 0.0, spin: false };
        let blank = CardSpec { icon: unset, title: String::new(), detail: String::new(), strip: None, ..spec.clone() };
        self.refresh(cx, &blank);
    }

    // Redraws only the parts that changed, easing the countdown strip each tick.
    fn refresh(&mut self, cx: &mut Cx, old: &CardSpec) {
        let spec = self.spec.clone();
        if let Some(close) = self.parts.close.as_mut() {
            close.set(cx, close_props(spec.close.clone().unwrap_or_default()));
        }
        let Some(scene) = cx.scene() else {
            return;
        };
        if spec.icon != old.icon || spec.tone != old.tone {
            if let Some(icon) = self.parts.icon.take() {
                scene.remove(icon);
            }
            if let Some(tile) = self.parts.tile {
                self.parts.icon = Some(dress_tile(scene, tile, spec.icon, spec.tone));
            }
        }
        if let (Some(head), Some(line)) = (self.parts.title, self.parts.detail) {
            let mut head_look = label(&spec.title, super::sans(13.0, 600), white(1.0));
            head_look.line_height = peebify_ui::text::LineHeight::Times(1.3);
            scene.set_content(head, Content::Text(head_look));
            let mut line_look = label(&spec.detail, super::sans(12.0, 400), white(0.6));
            (line_look.tabular, line_look.wrap) = (true, Some(100_000.0));
            scene.set_content(line, Content::Text(line_look));
        }
        if let (Some(pill), Some(wanted)) = (self.parts.pill.as_mut(), spec.pill.as_ref()) {
            if pill.spec != *wanted {
                pill.dress(scene, wanted.clone());
            }
        }
        if let (Some(bar), Some(strip)) = (self.parts.strip, spec.strip) {
            let to = [
                (Property::ScaleX, strip.left.clamp(0.0, 1.0)),
                (Property::Opacity, if strip.paused { 0.35 } else { 1.0 }),
            ];
            if old.strip == Some(strip) {
                return;
            }
            if old.strip.is_none() || strip.drain {
                for (property, value) in to {
                    scene.set(bar, property, value);
                }
            }
            if strip.drain {
                let ms = RECOVERED.as_millis() as u32;
                scene.animate(bar, &[(Property::ScaleX, 0.0)], Timed { curve: LINEAR, ms });
            } else if old.strip.is_some() {
                scene.animate(bar, &to, STRIP_TICK);
            }
        }
    }
}

// Draws the tile with its icon in the tone's colour and returns the icon's node.
fn dress_tile(scene: &mut Scene, tile: NodeId, icon: Icon, tone: NotifType) -> NodeId {
    scene.set_content(tile, Content::Box(plate(TILE_FILL, None, RADIUS_TILE)));
    plant_icon(scene, tile, icon, notif_icon_colors(tone).fg)
}

// Returns the props for the card's small close button.
fn close_props(label: String) -> IconButtonProps {
    let look = IconLook {
        side: 22.0,
        radius: RADIUS_SMALL,
        fill: white(0.0),
        hover_fill: white(0.1),
        ink: Ink { rest: white(0.45), hover: white(1.0) },
        press_scale: None,
    };
    let icon = Some(Icon { shape: X, size: 12.0, spin: false });
    IconButtonProps { label, placement: Placement::Bottom, look, icon, ..IconButtonProps::default() }
}

// ------------ One Card At A Time ------------
// A banner's card while it shows, and the cards still rising away. A new card and the old one move at once.

#[derive(Default)]
pub struct Presence {
    shown: Option<(String, StatusCard)>,
    leaving: Vec<StatusCard>,
}

impl Presence {
    // Shows the wanted card, updating it in place when its key is the same and replacing it otherwise.
    pub fn show(&mut self, cx: &mut Cx, slot: NodeId, wanted: Option<(String, CardSpec)>) {
        let same = matches!((&self.shown, &wanted), (Some((key, _)), Some((next, _))) if key == next);
        if same {
            if let (Some((_, card)), Some((_, spec))) = (self.shown.as_mut(), wanted) {
                card.set(cx, spec);
            }
            return;
        }
        if let Some((_, mut card)) = self.shown.take() {
            card.leave(cx);
            self.leaving.push(card);
        }
        if let Some((key, spec)) = wanted {
            self.shown = Some((key, StatusCard::plant(cx, slot, spec)));
        }
    }

    // Tells whether no card is shown or still leaving.
    pub fn idle(&self) -> bool {
        self.shown.is_none() && self.leaving.is_empty()
    }

    // Drops cards that have gone and passes other events to the shown card.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<CardOut> {
        if let Some(at) = self.leaving.iter_mut().position(|card| card.event(cx, event) == Some(CardOut::Gone)) {
            self.leaving.remove(at);
            return Some(CardOut::Gone);
        }
        self.shown.as_mut().and_then(|(_, card)| card.event(cx, event))
    }
}

// Returns a banner slot's style, hidden while it is empty.
fn slot_style(empty: bool) -> Style {
    Style {
        display: if empty { Display::None } else { Display::Flex },
        direction: Direction::Column,
        align: Align::Center,
        gap: (0.0, 8.0),
        align_self: Some(Align::Stretch),
        ..flow()
    }
}

// Adds an empty, hidden slot for one banner kind.
pub fn plant_slot(scene: &mut Scene, parent: NodeId) -> NodeId {
    let slot = scene.add(parent, Content::Group);
    scene.set_style(slot, slot_style(true));
    scene.set_input(slot, Input { hit: Hit::Children, ..Input::default() });
    slot
}

// Hides the slot while its banner has no card and shows it otherwise.
pub fn show_slot(cx: &mut Cx, slot: NodeId, presence: &Presence) {
    if let Some(scene) = cx.scene() {
        scene.set_style(slot, slot_style(presence.idle()));
    }
}

// ------------ Offline Banner ------------
// "You're offline" while the network is down, counting down to the backend's next try (the number restarts after a
// manual check), with Retry and a close; coming back shows "Back online" for 2.4 s. Going offline again un-dismisses.

pub struct OfflineBanner {
    slot: NodeId,
    presence: Presence,
    online: bool,
    was_offline: bool,
    dismissed: bool,
    checking: bool,
    recovered: Option<u32>,
    next: f64,
    tick: Option<u32>,
}

impl OfflineBanner {
    // Builds the offline banner in its own slot.
    pub fn plant(cx: &mut Cx, parent: NodeId) -> OfflineBanner {
        let slot = cx.scene().map_or(parent, |scene| plant_slot(scene, parent));
        let mut banner = OfflineBanner {
            slot,
            presence: Presence::default(),
            online: true,
            was_offline: false,
            dismissed: false,
            checking: false,
            recovered: None,
            next: RETRY_SECONDS,
            tick: None,
        };
        banner.update(cx);
        banner
    }

    // Follows the network state, showing Back online for a moment after an outage.
    pub fn update(&mut self, cx: &mut Cx) {
        let online = cx.stores.ui.online;
        if online != self.online {
            self.online = online;
            if !online {
                (self.was_offline, self.dismissed, self.recovered, self.next) = (true, false, None, RETRY_SECONDS);
            } else if self.was_offline {
                self.was_offline = false;
                self.recovered = Some(cx.timer(RECOVERED));
            }
        }
        self.arm(cx);
        self.draw(cx);
    }

    // Takes the result of a manual check and restarts the countdown.
    pub fn rechecked(&mut self, cx: &mut Cx, online: Option<bool>) {
        if let Some(online) = online {
            network_changed(cx.stores, online);
        }
        (self.next, self.checking) = (RETRY_SECONDS, false);
        self.update(cx);
    }

    // Handles the countdown, Back online timer, close and Retry, which starts a manual network check.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        if let Event::Timer(id) = event {
            if self.recovered == Some(*id) {
                self.recovered = None;
                self.draw(cx);
                return true;
            }
            if self.tick == Some(*id) {
                self.tick = None;
                self.next = if self.next <= 1.0 { RETRY_SECONDS } else { self.next - 1.0 };
                self.arm(cx);
                self.draw(cx);
                return true;
            }
        }
        match self.presence.event(cx, event) {
            Some(CardOut::Close) => {
                self.dismissed = true;
                self.draw(cx);
            }
            Some(CardOut::Pill) if !self.checking => {
                self.checking = true;
                network_recheck(cx, |cx, screens, online| {
                    if let Some(shell) = app::shell(screens) {
                        shell.banners.offline.rechecked(cx, online);
                    }
                    cx.stores.changed.insert(Changed::UI);
                });
                self.draw(cx);
            }
            Some(CardOut::Gone) => show_slot(cx, self.slot, &self.presence),
            Some(_) => {}
            None => return false,
        }
        true
    }

    // Runs the one second countdown only while offline, not dismissed and not checking.
    fn arm(&mut self, cx: &mut Cx) {
        let counting = !self.online && !self.dismissed && !self.checking;
        if counting && self.tick.is_none() {
            self.tick = Some(cx.timer(TICK));
        } else if !counting {
            self.tick = None;
        }
    }

    // Draws the offline, checking or back online card, or none when dismissed or online.
    fn draw(&mut self, cx: &mut Cx) {
        let shown = !self.dismissed && (!self.online || self.recovered.is_some());
        let spec = shown.then(|| {
            let close = Some(t("layout.offline.dismiss"));
            let spec = if self.online {
                CardSpec {
                    icon: Icon { shape: WIFI, size: 16.0, spin: false },
                    tone: NotifType::Success,
                    title: t("layout.offline.backOnline"),
                    detail: t("layout.offline.restored"),
                    pill: None,
                    close,
                    strip: Some(Strip { left: 1.0, paused: false, drain: true }),
                }
            } else {
                let detail = if self.checking {
                    t("layout.offline.checking")
                } else {
                    tv("layout.offline.retrying", &[("seconds", Arg::Number(self.next))])
                };
                let shape = if self.checking { LOADER_2 } else { WIFI_OFF };
                let left = (self.next / RETRY_SECONDS) as f32;
                CardSpec {
                    icon: Icon { shape, size: 16.0, spin: self.checking },
                    tone: NotifType::Warning,
                    title: t("layout.offline.title"),
                    detail,
                    pill: Some(PillSpec { label: t("common.retry"), disabled: self.checking }),
                    close,
                    strip: Some(Strip { left, paused: self.checking, drain: false }),
                }
            };
            ("offline".to_string(), spec)
        });
        self.presence.show(cx, self.slot, spec);
        show_slot(cx, self.slot, &self.presence);
    }
}

// ------------ The Column ------------
// Centred between the rail and the window controls, 12 px from the top; one slot per banner kind keeps their order.

pub struct Banners {
    pub offline: OfflineBanner,
    pub update: UpdateBanner,
}

// Returns the store changes the banners redraw for.
pub fn banners_reads() -> Changed {
    Changed::UI | Changed::LAUNCHER_UPDATE | Changed::SETTINGS | Changed::MODAL | Changed::LANGUAGE
}

impl Banners {
    // Builds the banner column between the rail and the window controls with the offline and update banners.
    pub fn plant(cx: &mut Cx, parent: NodeId) -> Banners {
        let node = cx.scene().map_or(parent, |scene| {
            let node = scene.add(parent, Content::Group);
            let inset = Edges { top: Dim::Px(12.0), right: Dim::Px(158.0), bottom: Dim::Auto, left: Dim::Px(60.0) };
            let column = Style {
                position: Position::Absolute,
                inset,
                direction: Direction::Column,
                align: Align::Center,
                gap: (0.0, 8.0),
                padding: Edges { top: 0.0, right: 16.0, bottom: 0.0, left: 16.0 },
                ..Style::default()
            };
            scene.set_style(node, column);
            scene.set_input(node, Input { hit: Hit::Children, ..Input::default() });
            node
        });
        let offline = OfflineBanner::plant(cx, node);
        let update = UpdateBanner::plant(cx, node);
        Banners { offline, update }
    }

    // Redraws the offline banner and the update banner.
    pub fn update(&mut self, cx: &mut Cx) {
        self.offline.update(cx);
        self.update.update(cx);
    }

    // Hands an event to the offline banner, then the update banner, and tells whether one took it.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        self.offline.event(cx, event) || self.update.event(cx, event)
    }
}

// ------------ Update Banner ------------
// The cards for the launcher's own update: the countdown to an automatic restart (paused while hovered or a dialog is
// open), a ready update and a rollback offered while rollbacks are allowed. What is new comes as a notice instead.

const COUNTDOWN: u32 = 10;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Auto,
    Ready,
    Rollback,
}

struct Countdown {
    version: String,
    left: u32,
    hovered: bool,
    started: bool,
    tick: Option<u32>,
}

pub struct UpdateBanner {
    slot: NodeId,
    presence: Presence,
    kind: Option<Kind>,
    countdown: Option<Countdown>,
}

// Returns the countdown card's detail line: counting, paused and why, or restarting.
fn countdown_detail(left: u32, hovered: bool, held: bool) -> String {
    if left == 0 {
        t("layout.autoRestart.restartingDetail")
    } else if hovered {
        t("layout.autoRestart.pausedHovered")
    } else if held {
        t("layout.autoRestart.paused")
    } else {
        tv("layout.autoRestart.countdown", &[("count", Arg::Number(f64::from(left)))])
    }
}

impl UpdateBanner {
    // Builds the update banner slot and shows the card the update state calls for.
    pub fn plant(cx: &mut Cx, parent: NodeId) -> UpdateBanner {
        let slot = cx.scene().map_or(parent, |scene| plant_slot(scene, parent));
        let mut banner = UpdateBanner { slot, presence: Presence::default(), kind: None, countdown: None };
        banner.update(cx);
        banner
    }

    // Picks the auto restart, ready, rollback or what's new card and shows it, restarting a new version's countdown.
    pub fn update(&mut self, cx: &mut Cx) {
        let update = &cx.stores.launcher_update;
        let rollback_allowed = cx.stores.settings.value("allowRollback") == "true";
        let picked = match (&update.auto_restart_version, &update.ready_card_version, &update.rollback_card_version) {
            (Some(version), _, _) => Some((Kind::Auto, version.clone())),
            (None, Some(version), _) => Some((Kind::Ready, version.clone())),
            (None, None, Some(version)) if rollback_allowed => Some((Kind::Rollback, version.clone())),
            _ => None,
        };
        self.kind = picked.as_ref().map(|(kind, _)| *kind);
        match &picked {
            Some((Kind::Auto, version)) if self.countdown.as_ref().is_none_or(|count| count.version != *version) => {
                let version = version.clone();
                self.countdown =
                    Some(Countdown { version, left: COUNTDOWN, hovered: false, started: false, tick: None });
            }
            Some((Kind::Auto, _)) => {}
            _ => self.countdown = None,
        }
        self.run(cx);
        let wanted = picked.map(|(kind, version)| self.card(cx, kind, &version));
        self.presence.show(cx, self.slot, wanted);
        show_slot(cx, self.slot, &self.presence);
    }

    // Handles countdown ticks, hover and the card's buttons, postponing, dismissing or restarting.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        if let (Event::Timer(id), Some(count)) = (event, self.countdown.as_mut()) {
            if count.tick == Some(*id) {
                count.tick = None;
                count.left = count.left.saturating_sub(1);
                self.update(cx);
                return true;
            }
        }
        let Some(out) = self.presence.event(cx, event) else {
            return false;
        };
        match (self.kind, out) {
            (_, CardOut::Hover(on)) => {
                if let Some(count) = self.countdown.as_mut() {
                    count.hovered = on;
                }
            }
            (Some(Kind::Auto), CardOut::Close) => postpone_auto_restart(cx.stores),
            (Some(Kind::Auto), CardOut::Pill) => {
                dismiss_auto_restart(cx.stores);
                restart_for_update(cx);
            }
            (Some(Kind::Ready), CardOut::Close) => dismiss_ready_card(cx.stores),
            (Some(Kind::Ready), CardOut::Pill) => {
                dismiss_ready_card(cx.stores);
                restart_for_update(cx);
            }
            (Some(Kind::Rollback), CardOut::Close) => dismiss_rollback_card(cx.stores),
            (Some(Kind::Rollback), CardOut::Pill) => {
                dismiss_rollback_card(cx.stores);
                restart_for_update(cx);
            }
            _ => {}
        }
        self.update(cx);
        true
    }

    // Tells whether a dialog is open, which pauses the countdown.
    fn held(cx: &Cx) -> bool {
        cx.stores.modal.modal.is_some()
    }

    // Ticks the countdown while not paused and starts the install once it reaches zero.
    fn run(&mut self, cx: &mut Cx) {
        let held = Self::held(cx);
        let Some(count) = self.countdown.as_mut() else {
            return;
        };
        if count.left == 0 {
            if !count.started {
                count.started = true;
                auto_install(cx);
            }
            return;
        }
        let paused = count.hovered || held;
        if paused {
            count.tick = None;
        } else if count.tick.is_none() {
            count.tick = Some(cx.timer(TICK));
        }
    }

    // Returns the card's key and look for the given kind of update and version.
    fn card(&self, cx: &Cx, kind: Kind, version: &str) -> (String, CardSpec) {
        let installing = cx.stores.launcher_update.installing;
        let named = [("version", Arg::Text(version.to_string()))];
        let pill = |label: &str, disabled: bool| Some(PillSpec { label: t(label), disabled });
        let icon = |shape, spin| Icon { shape, size: 16.0, spin };
        let spec = match kind {
            Kind::Auto => {
                let (left, hovered) =
                    self.countdown.as_ref().map_or((COUNTDOWN, false), |count| (count.left, count.hovered));
                let held = Self::held(cx);
                let detail = countdown_detail(left, hovered, held);
                if left == 0 {
                    CardSpec {
                        icon: icon(REFRESH_CW, true),
                        tone: NotifType::Info,
                        title: t("layout.autoRestart.restarting"),
                        detail,
                        pill: None,
                        close: None,
                        strip: Some(Strip { left: 1.0, paused: false, drain: false }),
                    }
                } else {
                    let strip = Strip { left: left as f32 / COUNTDOWN as f32, paused: hovered || held, drain: false };
                    CardSpec {
                        icon: icon(DOWNLOAD, false),
                        tone: NotifType::Info,
                        title: tv("layout.autoRestart.updateReady", &named),
                        detail,
                        pill: pill("layout.autoRestart.restartNow", false),
                        close: Some(t("layout.autoRestart.dismissUpdate")),
                        strip: Some(strip),
                    }
                }
            }
            Kind::Ready => CardSpec {
                icon: icon(DOWNLOAD, false),
                tone: NotifType::Info,
                title: tv("layout.autoRestart.updateReady", &named),
                detail: t("layout.autoRestart.restartToInstall"),
                pill: pill("launcherUpdate.restartNow", installing),
                close: Some(t("layout.autoRestart.dismissUpdate")),
                strip: None,
            },
            Kind::Rollback => {
                let current = &cx.stores.ui.app_version;
                let detail = if current.is_empty() {
                    t("layout.autoRestart.thisVersionPulled")
                } else {
                    tv("layout.autoRestart.versionPulled", &[("version", Arg::Text(current.clone()))])
                };
                CardSpec {
                    icon: icon(HISTORY, false),
                    tone: NotifType::Warning,
                    title: tv("layout.autoRestart.rollbackAvailable", &named),
                    detail,
                    pill: pill("layout.autoRestart.rollBack", installing),
                    close: Some(t("layout.autoRestart.dismissRollback")),
                    strip: None,
                }
            }
        };
        let key = match kind {
            Kind::Auto => format!("auto-{version}"),
            Kind::Ready => format!("ready-{version}"),
            Kind::Rollback => format!("rollback-{version}"),
        };
        (key, spec)
    }
}

// ------------ Wallpaper Layer ------------
// The active game's background (own, server or built-in, over its gradient), playing only on Home while
// seen, its still after a minute not playing (at once when a game runs), failed ones retried; the boot reveal.

pub const PARK_AFTER: Duration = Duration::from_secs(60);
const WAVE_WINDOW: Duration = Duration::from_millis(1500);
const FIRST_PAINT_CAP: Duration = Duration::from_millis(1500);
const BACKSTOP: Duration = Duration::from_secs(8);
const RETRY_AFTER: Duration = Duration::from_secs(5);
const RECENT: Duration = Duration::from_secs(600);
const TRIES: usize = 3;

// Returns the store changes that make the wallpaper update.
pub fn wallpaper_reads() -> Changed {
    Changed::UI | Changed::SETTINGS | Changed::CUSTOMIZATION | Changed::REMOTE | Changed::GAMES
}

// ------------ Game Switch Wave ------------
// For 1.5 s after a game switch, the wallpaper (on Home only), news banner and Games banner read the clicked icon.
// Each measures from its own corner and reaches the window's farthest corner, or its own if scrolled out further.

#[derive(Default)]
struct SwitchWave {
    point: Option<(f32, f32, Instant)>,
    stamp: u64,
}

// Notes where the clicked game icon is so the wallpaper and banners can wave from it.
pub fn start_game_switch_wave(ui: &mut Ui, x: f32, y: f32, now: Instant) {
    let wave = ui.slot::<SwitchWave>();
    wave.stamp += 1;
    wave.point = Some((x, y, now));
}

// Returns the current game switch wave seen from the given box, or nothing once it has passed.
pub fn game_switch_wave(ui: &mut Ui, now: Instant, own: Rect, window: (f32, f32)) -> Option<Wave> {
    let wave = ui.slot::<SwitchWave>();
    let (x, y, at) = wave.point?;
    wave_at((x, y), now.saturating_duration_since(at), own, window, wave.stamp)
}

// Returns the wave from a point reaching the farthest corner of the window and of the box, or nothing after 1.5 s.
fn wave_at(point: (f32, f32), age: Duration, own: Rect, window: (f32, f32), stamp: u64) -> Option<Wave> {
    if age > WAVE_WINDOW {
        return None;
    }
    let whole = Rect { x: 0.0, y: 0.0, w: window.0, h: window.1 };
    let r = reach(point, whole).max(reach(point, own));
    Some(Wave { x: point.0 - own.x, y: point.1 - own.y, r, at: stamp })
}

// Returns how far a point is from a box's farthest corner.
fn reach((x, y): (f32, f32), area: Rect) -> f32 {
    let wide = (x - area.x).abs().max((area.x + area.w - x).abs());
    let tall = (y - area.y).abs().max((area.y + area.h - y).abs());
    wide.hypot(tall)
}

// ------------ Boot Reveal ------------
// The window stays hidden until the first wallpaper paints and first-run setup is decided, at most 1.5 s.
// The backend then shows it as the start asks, and its failsafe shows a still hidden window after 8 s.

pub struct Reveal {
    done: bool,
    painted: bool,
    settled: bool,
    cap: Option<u32>,
    backstop: Option<u32>,
}

impl Reveal {
    // Starts waiting for the first paint, with the 1.5 s cap and the 8 s failsafe timers.
    pub fn start(cx: &mut Cx) -> Reveal {
        Reveal {
            done: false,
            painted: false,
            settled: false,
            cap: Some(cx.timer(FIRST_PAINT_CAP)),
            backstop: Some(cx.timer(BACKSTOP)),
        }
    }

    // Notes that the first wallpaper has painted and shows the window if setup is decided too.
    pub fn painted(&mut self) {
        self.painted = true;
        self.ready();
    }

    // Notes that first-run setup is decided and shows the window if the wallpaper has painted too.
    pub fn settled(&mut self) {
        self.settled = true;
        self.ready();
    }

    // Tells whether the window is still hidden with both the paint and setup ready.
    fn due(&self) -> bool {
        !self.done && self.painted && self.settled
    }

    // Tells the backend the views are ready to show, once both conditions are met.
    fn ready(&mut self) {
        if !self.due() {
            return;
        }
        self.done = true;
        self.cap = None;
        if let Some(app) = crate::views::host() {
            crate::backend::system::window::views_ready(app);
        }
    }

    // Handles the cap timer, which shows the window anyway, and the failsafe timer.
    pub fn event(&mut self, event: &Event) -> bool {
        let Event::Timer(id) = event else {
            return false;
        };
        if self.cap == Some(*id) {
            (self.painted, self.settled) = (true, true);
            self.ready();
            return true;
        }
        if self.backstop == Some(*id) {
            self.backstop = None;
            if let Some(app) = crate::views::host() {
                crate::backend::system::window::failsafe(app);
            }
            return true;
        }
        false
    }
}

// ------------ Failed Sources ------------
// A source that failed gives way to the next one down until it is tried again: 5 s after it failed and whenever the
// window comes back, unless it failed three times in the last ten minutes.

#[derive(Debug, Default)]
struct Failures {
    kept: Vec<(MediaSrc, Vec<Instant>, bool)>,
}

impl Failures {
    // Records a source's failure and tells whether it may be retried, false after three in ten minutes.
    fn failed(&mut self, src: MediaSrc, now: Instant) -> bool {
        let at = match self.kept.iter().position(|(kept, _, _)| *kept == src) {
            Some(at) => at,
            None => {
                self.kept.push((src, Vec::new(), true));
                self.kept.len() - 1
            }
        };
        let (_, times, skipped) = &mut self.kept[at];
        times.retain(|when| now.saturating_duration_since(*when) < RECENT);
        times.push(now);
        *skipped = true;
        times.len() < TRIES
    }

    // Tells whether a failed source is being skipped for now.
    fn skips(&self, src: &MediaSrc) -> bool {
        self.kept.iter().any(|(kept, _, skipped)| kept == src && *skipped)
    }

    // Lets failed sources be tried again unless they failed three times recently, forgetting old failures.
    fn retry(&mut self, now: Instant) {
        for (_, times, skipped) in &mut self.kept {
            times.retain(|when| now.saturating_duration_since(*when) < RECENT);
            *skipped = times.len() >= TRIES;
        }
        self.kept.retain(|(_, times, _)| !times.is_empty());
    }
}

// ------------ Parking ------------
// A wallpaper that has not played for a minute parks on its still. A custom video keeps its paused frame while the
// window is seen, and rests as its first frame only once the window was put away for that minute or for a game.

#[derive(Debug, Default)]
struct Parking {
    suspended: bool,
    idle: bool,
    parked: bool,
    rested: bool,
    let_go: bool,
}

impl Parking {
    // Follows power save and idling, telling whether the wait to park starts over or ends, or nothing when it goes on.
    fn follow(&mut self, suspended: bool, idle: bool) -> Option<bool> {
        let (turned, put_away) = (idle != self.idle, suspended && !self.suspended);
        (self.suspended, self.idle) = (suspended, idle);
        self.parked &= idle;
        self.rested &= suspended;
        self.let_go &= suspended;
        (turned || put_away).then_some(idle)
    }

    // Parks an idle wallpaper, and rests it too while power save is on.
    fn park(&mut self) {
        (self.parked, self.rested) = (self.idle, self.suspended);
    }

    // Rests a wallpaper whose pictures are about to be let go, until the window is seen again.
    fn let_go(&mut self) {
        self.park();
        self.let_go = true;
    }
}

// ------------ The Layer ------------

pub struct WallpaperLayer {
    pub node: NodeId,
    wash: NodeId,
    glow: NodeId,
    media: Option<CrossfadeMedia>,
    game: Option<GameId>,
    failures: Failures,
    retry: Option<u32>,
    parking: Parking,
    park: Option<u32>,
}

// Tells whether the wallpaper is not playing, because of power save or not being on a seen Home.
fn unplayed(suspended: bool, on_home: bool, seen: bool) -> bool {
    suspended || !(on_home && seen)
}

// Adds a full-size box with the given fill.
fn plant_fill(scene: &mut Scene, parent: NodeId, fill: Fill) -> NodeId {
    let node = scene.add(parent, Content::Box(BoxLook { fill, ..BoxLook::default() }));
    scene.set_style(node, filled());
    node
}

// Returns a video's first frame in its place, and any other media as it is.
fn stilled(src: MediaSrc) -> MediaSrc {
    match src {
        MediaSrc::Video(path) => MediaSrc::Image(Source::Frame { path, at_ms: 0 }),
        other => other,
    }
}

// Tells whether a picture under a video belongs to the video's game: its first frame or one of the game's stills.
fn stands_in(under: &MediaSrc, video: &MediaSrc, stills: &[MediaSrc; 2]) -> bool {
    matches!(under, MediaSrc::Image(_)) && (*under == stilled(video.clone()) || stills.contains(under))
}

// Returns the stills a game's wallpaper falls back to: the one served for it, then the built-in one.
fn stills_of(stores: &Stores, id: GameId) -> [MediaSrc; 2] {
    let shown = game(id);
    let built_in = assets::source(shown.wallpaper_static).map_or_else(
        || MediaSrc::Gradient { wash: shown.wallpaper_fallback.wash(), glow: shown.wallpaper_fallback.glow() },
        MediaSrc::Image,
    );
    [wallpaper_for(id, None, stores.remote.media.get(&id), false), built_in]
}

impl WallpaperLayer {
    // Builds the wallpaper layer with the game's gradient wash and glow under the media.
    pub fn plant(cx: &mut Cx, parent: NodeId) -> WallpaperLayer {
        let (node, wash, glow) = match cx.scene() {
            Some(scene) => {
                let node = scene.add(parent, Content::Group);
                scene.set_style(node, filled());
                scene.set_input(node, Input { hit: Hit::None, ..Input::default() });
                let wash = plant_fill(scene, node, Fill::None);
                let glow = plant_fill(scene, node, Fill::None);
                (node, wash, glow)
            }
            None => (parent, parent, parent),
        };
        WallpaperLayer {
            node,
            wash,
            glow,
            media: None,
            game: None,
            failures: Failures::default(),
            retry: None,
            parking: Parking::default(),
            park: None,
        }
    }

    // Follows power save, idling and the active game, showing the right wallpaper once the stores load.
    pub fn update(&mut self, cx: &mut Cx, focused: bool) {
        let (id, suspended) = (cx.stores.ui.active_game, cx.stores.ui.power_save);
        if suspended != self.parking.suspended {
            video::hidden(cx.ui, suspended);
            if !suspended {
                self.failures.retry(cx.now);
            }
        }
        let idle = unplayed(suspended, cx.stores.ui.active_view == View::Home, seen(&cx.stores.ui, focused));
        if let Some(waits) = self.parking.follow(suspended, idle) {
            self.park = waits.then(|| cx.timer(PARK_AFTER));
        }
        if self.game != Some(id) {
            self.game = Some(id);
            let fallback = &game(id).wallpaper_fallback;
            let (wash, glow) = (fallback.wash(), fallback.glow());
            if let Some(scene) = cx.scene() {
                scene.set_content(self.wash, Content::Box(BoxLook { fill: wash, ..BoxLook::default() }));
                scene.set_content(self.glow, Content::Box(BoxLook { fill: glow, ..BoxLook::default() }));
            }
        }
        let stores = &cx.stores;
        let ready = stores.settings.hydrated && stores.customization.hydrated && stores.remote.media_hydrated;
        if !ready {
            return;
        }
        let props = self.props(cx, focused);
        match self.media.as_mut() {
            Some(media) => {
                media.set(cx, props);
                if self.parking.let_go {
                    media.settle(cx);
                }
            }
            None => {
                let media = CrossfadeMedia::plant(cx, self.node, props);
                if let Some(scene) = cx.scene() {
                    scene.reorder(media.node, 2);
                }
                self.media = Some(media);
            }
        }
    }

    // Swaps to the still at once while power save is on and lets the video under it go.
    pub fn park_now(&mut self, cx: &mut Cx, focused: bool) {
        if self.parking.suspended {
            self.park = None;
            self.parking.let_go();
            self.update(cx, focused);
        }
    }

    // Returns the still the window shows first, the one under a video that fades in, or nothing once it plays alone.
    pub fn still(&self, stores: &Stores) -> Option<ImageLook> {
        let media = self.media.as_ref()?;
        let newest = media.newest()?;
        let moving = matches!(newest, MediaSrc::Video(_));
        let stills = stills_of(stores, self.game?);
        let under = media.under().filter(|under| moving && stands_in(under, newest, &stills));
        let playing = moving && under.is_none() && media.showing() == Some(newest);
        media_look(under.unwrap_or(newest)).filter(|_| !playing)
    }

    // Handles park and retry timers and media results, telling whether the wallpaper became ready.
    pub fn event(&mut self, cx: &mut Cx, event: &Event, focused: bool) -> Option<bool> {
        if let Event::Timer(id) = event {
            if self.park == Some(*id) {
                self.park = None;
                self.parking.park();
                self.update(cx, focused);
                return Some(false);
            }
            if self.retry == Some(*id) {
                self.retry = None;
                self.failures.retry(cx.now);
                self.update(cx, focused);
                return Some(false);
            }
        }
        match self.media.as_mut()?.event(cx, event)? {
            MediaOut::Ready => Some(true),
            MediaOut::Failed(src) => {
                if self.failures.failed(src, cx.now) {
                    self.retry = Some(cx.timer(RETRY_AFTER));
                }
                self.update(cx, focused);
                Some(false)
            }
        }
    }

    // Returns the wallpaper to show, the first source not skipped, and whether it plays and waves.
    fn props(&self, cx: &mut Cx, focused: bool) -> CrossfadeProps {
        let stores = &cx.stores;
        let id = stores.ui.active_game;
        let animated = stores.settings.value("animatedWallpaper") != "false";
        let slice = stores.customization.wallpaper.get(&id);
        let remote = stores.remote.media.get(&id);
        let (suspended, parked) = (self.parking.suspended, self.parking.parked);
        let [served, built_in] = stills_of(stores, id);
        let chosen = wallpaper_for(id, slice, remote, animated && !parked);
        let chosen = if self.parking.rested { stilled(chosen) } else { chosen };
        let candidates = [chosen, served, built_in];
        let src = candidates.iter().find(|src| !self.failures.skips(src)).unwrap_or(&candidates[2]).clone();
        let on_home = stores.ui.active_view == View::Home;
        let playing = !suspended && on_home && seen(&stores.ui, focused);
        let client = window::client(cx.ui, cx.window);
        let waves = on_home && !motion::reduced();
        let wave = if waves { game_switch_wave(cx.ui, cx.now, client, (client.w, client.h)) } else { None };
        CrossfadeProps {
            src,
            playing,
            instant: suspended,
            wave,
            mask: None,
            takes_failures: true,
            at: None,
            quick: false,
        }
    }
}

// ------------ Error Boundary ------------
// The page drawn in place of one whose data could not be built: the failure is written to the log with where it
// happened, then Try again, Back home (off Home) and Open logs folder. A second try within 10 s rebuilds the window.

const RETRY_WINDOW: Duration = Duration::from_secs(10);

#[derive(Default)]
struct LastRetry(Option<Instant>);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PageErrorOut {
    Retry,
    Reload,
    Home,
    Logs,
}

// Writes the page failure to the log with the page, active game and version, then flushes it.
pub fn report(cx: &mut Cx, view: View, error: &str) {
    let ui = &cx.stores.ui;
    let version = if ui.app_version.is_empty() { "unknown" } else { ui.app_version.as_str() };
    log::error!(
        "Page build failure (page {}): {error} (view {}, active game {}, version {version})",
        view.as_str(),
        view.as_str(),
        ui.active_game.as_str()
    );
    crate::backend::system::logger::flush();
}

// Tells whether the last try was less than ten seconds ago.
fn retried_lately(last: Option<Instant>, now: Instant) -> bool {
    last.is_some_and(|last| now.saturating_duration_since(last) < RETRY_WINDOW)
}

pub struct PageError {
    retry: ActionButton,
    home: Option<ActionButton>,
    logs: ActionButton,
}

impl PageError {
    // Builds the error page with its message and Try again, Back home off Home, and Open logs folder.
    pub fn plant(cx: &mut Cx, parent: NodeId, view: View) -> PageError {
        let node = cx.scene().map_or(parent, |scene| {
            let node = scene.add(parent, Content::Group);
            let center = Style {
                position: Position::Absolute,
                inset: Edges::all(Dim::Px(0.0)),
                direction: Direction::Column,
                align: Align::Center,
                justify: Align::Center,
                gap: (0.0, 16.0),
                padding: Edges { top: 0.0, right: 24.0, bottom: 0.0, left: 24.0 },
                ..Style::default()
            };
            scene.set_style(node, center);
            let title = scene.add(node, plain_text());
            let mut heading = label(&t("crash.page.title"), super::sans(18.0, 600), white(1.0));
            heading.line_height = LineHeight::Times(28.0 / 18.0);
            scene.set_content(title, Content::Text(heading));
            scene.set_style(title, flow());
            scene.set_access(title, Access::new(Role::Heading(2), &t("crash.page.title")));
            let mut body = label(&t("crash.page.body"), super::sans(14.0, 400), white(0.6));
            (body.centered, body.wrap, body.line_height) = (true, Some(420.0), LineHeight::Times(20.0 / 14.0));
            let body = scene.add(node, Content::Text(body));
            scene.set_style(body, flow());
            node
        });
        let row = cx.scene().map_or(node, |scene| {
            let row = scene.add(node, Content::Group);
            scene.set_style(row, Style { direction: Direction::Row, align: Align::Center, gap: (8.0, 0.0), ..flow() });
            row
        });
        let button = |key: &str| ButtonProps { label: t(key), ..ButtonProps::default() };
        let retry = ActionButton::plant(cx, row, button("common.tryAgain"));
        let home = (view != View::Home).then(|| ActionButton::plant(cx, row, button("crash.page.backHome")));
        let logs = ActionButton::plant(cx, row, button("common.openLogsFolder"));
        PageError { retry, home, logs }
    }

    // Returns the button pressed, asking for a window rebuild when Try again comes twice within 10 s.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<PageErrorOut> {
        if self.retry.event(cx, event).is_some() {
            let last = cx.ui.slot::<LastRetry>();
            let reload = retried_lately(last.0, cx.now);
            last.0 = Some(cx.now);
            return Some(if reload { PageErrorOut::Reload } else { PageErrorOut::Retry });
        }
        if self.home.as_mut().and_then(|home| home.event(cx, event)).is_some() {
            return Some(PageErrorOut::Home);
        }
        if self.logs.event(cx, event).is_some() {
            open_logs_folder(cx);
            return Some(PageErrorOut::Logs);
        }
        None
    }
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::views::store::NotifType;
    use std::path::PathBuf;

    // ------------ Window Controls Tests ------------
    // The drag strip sits between the rail and the pill, or from the left edge to first run's own controls.

    #[test]
    fn the_strip_leaves_the_rail_and_the_controls_out() {
        assert_eq!(strips(1280.0, false), Rect { x: 60.0, y: 0.0, w: 1062.0, h: 32.0 });
        assert_eq!(strips(1280.0, true), Rect { x: 0.0, y: 0.0, w: 1156.0, h: 32.0 });
        assert_eq!(strips(100.0, false).w, 0.0);
        assert_eq!(maximize_props(true).icon.map(|icon| icon.shape), Some(RESTORE));
        assert_eq!(bell_props(0).aria, None);
        assert_eq!(bell_props(3).aria.as_deref(), Some("Notifications, 3 unread"));
    }

    // ------------ Banners Tests ------------
    // Which changes plant a card's parts again, the drip's start and end, and the width and padding cards share.

    fn spec(pill: bool) -> CardSpec {
        CardSpec {
            icon: Icon { shape: DOWNLOAD, size: 16.0, spin: false },
            tone: NotifType::Info,
            title: "A".into(),
            detail: "B".into(),
            pill: pill.then(PillSpec::default),
            close: None,
            strip: None,
        }
    }

    #[test]
    fn only_a_change_of_kinds_plants_the_parts_again() {
        let a = spec(true);
        let texts = CardSpec { title: "C".into(), detail: "D".into(), ..a.clone() };
        assert_eq!(a.shape(), texts.shape());
        assert_ne!(a.shape(), spec(false).shape());
        let strip = Some(Strip { left: 1.0, paused: false, drain: false });
        assert_ne!(a.shape(), CardSpec { strip, ..a.clone() }.shape());
    }

    #[test]
    fn a_card_drips_from_its_top_and_rises_away() {
        assert_eq!(DROP.map(|(_, value)| value), [0.0, -44.0, 0.55, 0.7]);
        assert_eq!(RAISE.map(|(_, value)| value), [0.0, -44.0, 0.7, 0.8]);
        assert_eq!((SHOW_FADE.ms, HIDE.ms, HIDE.curve), (160, 240, EASE_IN));
        let style = card_style();
        assert_eq!((style.size.0, style.padding), (Dim::Px(480.0), Edges::all(12.0)));
    }

    // ------------ Update Banner Tests ------------
    // The countdown's line: counting, paused by a hover or by a dialog, and restarting.

    #[test]
    fn the_countdown_line_says_why_it_waits() {
        assert_eq!(countdown_detail(0, true, true), t("layout.autoRestart.restartingDetail"));
        assert_eq!(countdown_detail(4, true, false), t("layout.autoRestart.pausedHovered"));
        assert_eq!(countdown_detail(4, false, true), t("layout.autoRestart.paused"));
        assert_eq!(countdown_detail(1, false, false), "Restarting to install in 1 second.");
        assert_eq!(countdown_detail(7, false, false), "Restarting to install in 7 seconds.");
    }

    // ------------ Wallpaper Layer Tests ------------
    // The wave's reach and its 1.5 s window, a full wave covering every device pixel at each scale and a scrolled-out
    // banner, the pour's start square, failed sources tried again, what the boot reveal waits for.

    #[test]
    fn the_window_is_revealed_once_the_wallpaper_painted_and_setup_is_decided() {
        let reveal = |painted, settled| Reveal { done: false, painted, settled, cap: None, backstop: None };
        assert!(reveal(true, true).due());
        assert!(!reveal(true, false).due() && !reveal(false, true).due());
        assert!(!Reveal { done: true, ..reveal(true, true) }.due());
    }

    #[test]
    fn a_failed_source_is_tried_again_until_it_fails_three_times_in_ten_minutes() {
        let (now, video) = (Instant::now(), MediaSrc::Video(PathBuf::from("C:/cache/wuwa/loop.mp4")));
        let still = MediaSrc::Image(peebify_ui::image::Source::File(PathBuf::from("C:/cache/wuwa/still.webp")));
        let mut failures = Failures::default();
        assert!(!failures.skips(&video));
        assert!(failures.failed(video.clone(), now));
        assert!(failures.skips(&video) && !failures.skips(&still));
        failures.retry(now + RETRY_AFTER);
        assert!(!failures.skips(&video));
        assert!(failures.failed(video.clone(), now + RETRY_AFTER));
        assert!(!failures.failed(video.clone(), now + RETRY_AFTER * 2));
        failures.retry(now + RETRY_AFTER * 3);
        assert!(failures.skips(&video));
        failures.retry(now + RECENT + RETRY_AFTER);
        assert!(!failures.skips(&video));
        failures.retry(now + RECENT * 2);
        assert!(failures.kept.is_empty());
    }

    #[test]
    fn the_wallpaper_waits_to_park_whenever_it_is_not_playing() {
        assert!(!unplayed(false, true, true));
        assert!(unplayed(true, true, true));
        assert!(unplayed(false, false, true));
        assert!(unplayed(false, true, false));
        assert_eq!(PARK_AFTER, Duration::from_secs(60));
    }

    #[test]
    fn a_wallpaper_parked_on_another_page_rests_only_after_the_window_was_put_away_for_a_while() {
        let mut parking = Parking::default();
        assert_eq!(parking.follow(false, true), Some(true));
        parking.park();
        assert!(parking.parked && !parking.rested);
        assert_eq!(parking.follow(true, true), Some(true), "put away while parked, it waits again");
        assert!(parking.parked && !parking.rested, "a short minimise leaves its picture alone");
        assert_eq!(parking.follow(false, true), None);
        assert!(!parking.rested);
        parking.follow(true, true);
        parking.park();
        assert!(parking.rested);
        assert_eq!(parking.follow(true, true), None);
        assert!(parking.rested);
        assert!(!parking.let_go, "its pictures are still there without a game");
        parking.let_go();
        assert_eq!(parking.follow(true, true), None);
        assert!(parking.rested && parking.let_go);
        parking.follow(false, true);
        assert!(!parking.let_go);
        assert!(parking.parked && !parking.rested, "it goes back to its paused video once it is seen");
        assert_eq!(parking.follow(false, false), Some(false));
        assert!(!parking.parked);
    }

    #[test]
    fn a_custom_video_rests_as_its_first_frame() {
        let path = PathBuf::from("C:/wallpapers/loop.mp4");
        let frame = MediaSrc::Image(Source::Frame { path: path.clone(), at_ms: 0 });
        assert_eq!(stilled(MediaSrc::Video(path)), frame);
        let still = MediaSrc::Image(Source::File(PathBuf::from("C:/wallpapers/still.webp")));
        assert_eq!(stilled(still.clone()), still);
    }

    #[test]
    fn only_the_games_own_picture_stands_in_for_a_video_that_has_yet_to_start() {
        let image = |name: &str| MediaSrc::Image(Source::File(PathBuf::from(name)));
        let video = MediaSrc::Video(PathBuf::from("C:/wallpapers/loop.mp4"));
        let stills = [image("C:/wallpapers/served.webp"), image("C:/wallpapers/built-in.webp")];
        assert!(stands_in(&stilled(video.clone()), &video, &stills));
        assert!(stands_in(&stills[0], &video, &stills) && stands_in(&stills[1], &video, &stills));
        assert!(!stands_in(&image("C:/wallpapers/other-game.webp"), &video, &stills));
        assert!(!stands_in(&video, &video, &stills));
    }

    fn boxed(x: f32, y: f32, w: f32, h: f32) -> Rect {
        Rect { x, y, w, h }
    }

    #[test]
    fn the_wave_reaches_the_farthest_corner_and_fades_out_of_reach_after_its_window() {
        let whole = boxed(0.0, 0.0, 1280.0, 720.0);
        let wave = wave_at((30.0, 200.0), Duration::from_millis(100), whole, (1280.0, 720.0), 3);
        let reach = (1250.0f32).hypot(520.0);
        assert_eq!(wave, Some(Wave { x: 30.0, y: 200.0, r: reach, at: 3 }));
        let banner = wave_at((30.0, 200.0), Duration::ZERO, boxed(60.0, 40.0, 500.0, 176.0), (1280.0, 720.0), 3);
        assert_eq!(banner.map(|wave| (wave.x, wave.y, wave.r)), Some((-30.0, 160.0, reach)));
        assert_eq!(wave_at((30.0, 200.0), Duration::from_millis(1600), whole, (1280.0, 720.0), 3), None);
    }

    #[test]
    fn a_wave_still_reaches_every_corner_of_a_banner_scrolled_out_of_the_window() {
        let (point, window) = ((200.0, 600.0), (1280.0, 800.0));
        let scrolled = boxed(420.0, -900.0, 520.0, 176.0);
        let wave = wave_at(point, Duration::ZERO, scrolled, window, 2).unwrap();
        assert_eq!((wave.x, wave.y), (-220.0, 1500.0));
        for (x, y) in [(0.0, 0.0), (scrolled.w, 0.0), (0.0, scrolled.h), (scrolled.w, scrolled.h)] {
            assert!((x - wave.x).hypot(y - wave.y) <= wave.r, "({x}, {y}) is outside {}", wave.r);
        }
        let seen = wave_at(point, Duration::ZERO, boxed(420.0, 100.0, 520.0, 176.0), window, 2);
        assert_eq!(seen.map(|wave| wave.r), Some((1080.0f32).hypot(600.0)));
    }

    #[test]
    fn a_full_wave_covers_every_device_pixel_of_the_window_at_every_scale() {
        for scale in [1.0f32, 1.25, 1.5, 1.75] {
            for (wide, tall) in [(1280.0f32, 800.0f32), (1921.0, 1201.0), (3840.0, 2091.0), (3840.0, 2160.0)] {
                let window = (wide / scale, tall / scale);
                for point in [(30.0, window.1 * 0.6), (30.0, window.1 - 40.0), (window.0 - 30.0, 30.0)] {
                    let wave = wave_at(point, Duration::ZERO, boxed(0.0, 0.0, window.0, window.1), window, 1).unwrap();
                    let (cx, cy, r) = (wave.x * scale, wave.y * scale, wave.r * scale);
                    for (px, py) in [(0.5, 0.5), (wide - 0.5, 0.5), (0.5, tall - 0.5), (wide - 0.5, tall - 0.5)] {
                        let inside = r - (px - cx).hypot(py - cy);
                        assert!(inside > 0.25, "scale {scale}, {wide}x{tall} from {point:?}: ({px}, {py}) {inside}");
                    }
                }
            }
        }
    }

    // ------------ Error Boundary Tests ------------
    // A second try within ten seconds of the first rebuilds the window instead.

    #[test]
    fn a_second_try_within_ten_seconds_reloads() {
        let now = Instant::now();
        assert!(!retried_lately(None, now));
        assert!(retried_lately(Some(now), now + Duration::from_secs(9)));
        assert!(!retried_lately(Some(now), now + Duration::from_secs(10)));
    }
}
