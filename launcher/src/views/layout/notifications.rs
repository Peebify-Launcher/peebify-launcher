// ------------ Notifications ------------
// The toasts under the window controls and the panel of recent notifications that slides in under the bell.

use super::*;

// ------------ Toast Layer ------------
// Short messages under the window controls, errors first: each buds from the bell and slides off when its time is up.
// The drawer's toasts sit over the game, where nothing can be blurred, so they take the opaque panel fill.

const TOAST_MS: u64 = 5000;
const ERROR_TOAST_MS: u64 = 8000;
const MIN_RESUME: Duration = Duration::from_millis(700);
const COLUMN_RIGHT: f32 = 14.0;
const COLUMN_TOP: f32 = 56.0;
const WIDTH: f32 = 330.0;
const BUD_SCALE: f32 = 0.12;
const BUD_STRETCH: f32 = 1.75;
const BUD_FADE: u32 = (140.0 * BUD_STRETCH) as u32;
const BUD_SPRING: Spring = Spring {
    stiffness: SPRING_DRIP.stiffness / (BUD_STRETCH * BUD_STRETCH),
    damping: SPRING_DRIP.damping / BUD_STRETCH,
};
const SLIDE_IN: f32 = 24.0;
const SLIDE_OUT: f32 = 48.0;
const SLIDE: Timed = Timed { curve: EASE_OUT, ms: 200 };
const LEAVE: Timed = Timed { curve: EASE_IN, ms: 200 };
pub(super) const WRAPS: f32 = 100_000.0;

// ------------ Shared Pieces ------------
// The type tile, the small action button and the dismiss cross, the same in a toast and in a panel row.

// Adds the plain tile with the notification type's icon in its colour, or greyed for an older row.
pub fn plant_tile(scene: &mut Scene, parent: NodeId, kind: NotifType, dim: bool) -> NodeId {
    let tile = scene.add(parent, Content::Box(plate(TILE_FILL, None, RADIUS_TILE)));
    let style = Style {
        size: (Dim::Px(32.0), Dim::Px(32.0)),
        align: Align::Center,
        justify: Align::Center,
        shrink: 0.0,
        ..flow()
    };
    scene.set_style(tile, style);
    let ink = if dim { white(0.5) } else { notif_icon_colors(kind).fg };
    plant_icon(scene, tile, Icon { shape: notif_icon(kind), size: 16.0, spin: false }, ink);
    tile
}

// Adds a notification's small action button.
pub fn plant_action(scene: &mut Scene, parent: NodeId, action: &NotifAction, top: f32) -> NodeId {
    let rest = plate(white(0.1), None, RADIUS_SMALL);
    let button = scene.add(parent, Content::Box(rest.clone()));
    let margin = Edges { top: Dim::Px(top), ..Edges::all(Dim::Px(0.0)) };
    let style = Style {
        padding: Edges { top: 4.0, right: 10.0, bottom: 4.0, left: 10.0 },
        margin,
        align_self: Some(Align::Start),
        ..flow()
    };
    scene.set_style(button, style);
    scene.set_input(button, pressable(Focus::Stop, false));
    scene.set_states(button, lit(&rest, plate(white(0.16), None, RADIUS_SMALL), None));
    scene.set_access(button, Access::new(Role::Button, &action.label));
    scene.add(button, Content::Text(label(&action.label, crate::views::sans(12.0, 500), white(1.0))));
    button
}

// Returns the small dismiss cross used on toasts and panel rows.
pub fn dismiss_props() -> IconButtonProps {
    let look = IconLook {
        side: 22.0,
        radius: RADIUS_SMALL,
        fill: white(0.0),
        hover_fill: white(0.1),
        ink: Ink { rest: white(0.45), hover: white(1.0) },
        press_scale: None,
    };
    IconButtonProps {
        label: t("common.dismiss"),
        placement: Placement::Bottom,
        icon: Some(Icon { shape: X, size: 12.0, spin: false }),
        look,
        ..IconButtonProps::default()
    }
}

// Adds a notification's wrapped title and text, quieter for an older row.
pub fn words(scene: &mut Scene, parent: NodeId, item: &Notification, dim: bool) {
    let (head, body) = if dim { (white(0.7), white(0.55)) } else { (white(1.0), white(0.65)) };
    let mut title = label(&item.title, crate::views::sans(13.0, 500), head);
    (title.line_height, title.wrap) = (LEADING_TIGHT, Some(WRAPS));
    scene.add(parent, Content::Text(title));
    if item.text.is_empty() {
        return;
    }
    let mut text = label(&item.text, crate::views::sans(12.0, 400), body);
    (text.line_height, text.wrap) = (LEADING_SNUG, Some(WRAPS));
    let line = scene.add(parent, Content::Text(text));
    scene.set_style(line, Style { margin: Edges { top: Dim::Px(2.0), ..Edges::all(Dim::Px(0.0)) }, ..flow() });
}

// Tells whether a notification is a title alone, which then sits centred beside its tile.
fn title_only(item: &Notification) -> bool {
    item.text.is_empty() && item.action.is_none()
}

// Returns the panel glass with its large shadow.
pub fn glass_look() -> Content {
    panel_look(Recipe::Panel, vec![SHADOW_2XL])
}

// Returns the panel glass without a shadow.
pub fn pill_look() -> Content {
    panel_look(Recipe::Panel, Vec::new())
}

// Returns a rounded glass of the given recipe with the given shadows.
fn panel_look(recipe: Recipe, shadows: Vec<Shadow>) -> Content {
    Content::Glass(GlassLook { radius: Corners::all(RADIUS_UI), shadows, ..crate::views::glass(recipe) })
}

// Returns a toast's fill, the opaque panel for the drawer and the glass otherwise.
fn toast_look(lite: bool) -> Content {
    if lite {
        panel_look(Recipe::Opaque, vec![SHADOW_2XL])
    } else {
        glass_look()
    }
}

// ------------ One Toast ------------
// A toast keeps its own clock: hovering or focusing it pauses the time left, and leaving it gives at least 0.7 s more.

struct Toast {
    id: u64,
    error: bool,
    node: NodeId,
    body: NodeId,
    action: Option<(NodeId, NotifAction)>,
    dismiss: IconButton,
    timer: Option<u32>,
    left: Duration,
    armed: Instant,
    hovered: bool,
    focused: bool,
}

impl Toast {
    // Tells whether the toast is hovered or focused, which pauses its clock.
    fn held(&self) -> bool {
        self.hovered || self.focused
    }

    // Starts the toast's clock with the given time left.
    fn arm(&mut self, cx: &mut Cx, left: Duration) {
        self.armed = cx.now;
        self.timer = Some(cx.timer(left));
    }

    // Applies a hover or focus change, pausing the clock or resuming it with at least 0.7 s left.
    fn hold(&mut self, cx: &mut Cx, change: impl FnOnce(&mut Toast)) {
        let was = self.held();
        change(self);
        match (was, self.held()) {
            (false, true) => {
                self.timer = None;
                self.left = self.left.saturating_sub(cx.now.saturating_duration_since(self.armed));
            }
            (true, false) => {
                let left = self.left.max(MIN_RESUME);
                self.arm(cx, left);
            }
            _ => {}
        }
    }

    // Tells whether a node is one of the toast's pressable parts.
    fn owns(&self, node: NodeId) -> bool {
        node == self.body
            || node == self.dismiss.node
            || self.action.as_ref().is_some_and(|(action, _)| *action == node)
    }
}

// ------------ The Layer ------------

pub struct ToastLayer {
    errors: NodeId,
    others: NodeId,
    toasts: Vec<Toast>,
    leaving: Vec<(u32, NodeId, bool)>,
    synced: bool,
    lite: bool,
}

// Returns the store changes that make the toasts redraw.
pub fn notifications_reads() -> Changed {
    Changed::NOTIFICATIONS | Changed::LANGUAGE
}

// Returns a toast group's column style, with a gap below when asked.
fn group_style(gap_below: bool) -> Style {
    let margin = Edges { bottom: Dim::Px(if gap_below { 8.0 } else { 0.0 }), ..Edges::all(Dim::Px(0.0)) };
    Style { direction: Direction::Column, align: Align::End, gap: (0.0, 8.0), margin, ..flow() }
}

impl ToastLayer {
    // Builds the toast column with its error and other groups.
    pub fn plant(cx: &mut Cx, parent: NodeId, lite: bool) -> ToastLayer {
        let Some(scene) = cx.scene() else {
            return ToastLayer {
                errors: parent,
                others: parent,
                toasts: Vec::new(),
                leaving: Vec::new(),
                synced: false,
                lite,
            };
        };
        let node = scene.add(parent, Content::Group);
        let inset =
            Edges { top: Dim::Px(COLUMN_TOP), right: Dim::Px(COLUMN_RIGHT), bottom: Dim::Auto, left: Dim::Auto };
        scene.set_style(
            node,
            Style {
                position: Position::Absolute,
                inset,
                direction: Direction::Column,
                align: Align::End,
                ..Style::default()
            },
        );
        scene.set_input(node, Input { hit: Hit::Children, ..Input::default() });
        let errors = scene.add(node, Content::Group);
        scene.set_style(errors, group_style(false));
        let alert = Access { live: Live::Assertive, ..Access::new(Role::Alert, "") };
        scene.set_access(errors, alert);
        let others = scene.add(node, Content::Group);
        scene.set_style(others, group_style(false));
        scene.set_access(others, Access { live: Live::Polite, ..Access::new(Role::Group, "") });
        ToastLayer { errors, others, toasts: Vec::new(), leaving: Vec::new(), synced: false, lite }
    }

    // Slides dismissed toasts away and animates new arrivals after the first sync.
    pub fn update(&mut self, cx: &mut Cx, bell: Option<NodeId>) {
        let wanted: Vec<Notification> = cx.stores.notifications.toasts.clone();
        let gone: Vec<usize> = (0..self.toasts.len())
            .rev()
            .filter(|at| !wanted.iter().any(|item| item.id == self.toasts[*at].id))
            .collect();
        for at in gone {
            let toast = self.toasts.remove(at);
            self.leave(cx, toast);
        }
        let fresh: Vec<&Notification> =
            wanted.iter().filter(|item| !self.toasts.iter().any(|toast| toast.id == item.id)).collect();
        let entry = if fresh.is_empty() || !self.synced || motion::reduced() {
            ToastEntry::Still
        } else if let Some(rect) = bell.and_then(|node| cx.scene()?.bounds(node)) {
            let (x, y) = bud_offset(rect, window::client(cx.ui, cx.window).w);
            ToastEntry::Bell(x, y)
        } else {
            ToastEntry::Slide
        };
        for item in fresh {
            if let Some(toast) = self.plant_toast(cx, item, entry) {
                self.toasts.push(toast);
            }
        }
        self.synced = true;
        self.regroup(cx);
    }

    // Leaves a gap under the error group only while it holds a toast.
    fn regroup(&mut self, cx: &mut Cx) {
        let has_errors = self.toasts.iter().any(|toast| toast.error) || self.leaving.iter().any(|(_, _, error)| *error);
        if let Some(scene) = cx.scene() {
            scene.set_style(self.errors, group_style(has_errors));
        }
    }

    // Handles toast clocks, hover, focus, dismiss, opening the panel and running a toast's action.
    pub fn event(&mut self, cx: &mut Cx, event: &Event, setup_open: bool) -> bool {
        if let Event::Timer(id) = event {
            if let Some(at) = self.leaving.iter().position(|(timer, ..)| timer == id) {
                let (_, node, error) = self.leaving.remove(at);
                cx.drop_node(node);
                if error {
                    self.regroup(cx);
                }
                return true;
            }
            if let Some(toast) = self.toasts.iter().find(|toast| toast.timer == Some(*id)) {
                let id = toast.id;
                cx.stores.notifications.dismiss_toast(id);
                cx.stores.changed.insert(Changed::NOTIFICATIONS);
                return true;
            }
        }
        if let Event::Focus { node, .. } = event {
            for toast in &mut self.toasts {
                let inside = node.is_some_and(|node| toast.owns(node));
                if inside != toast.focused {
                    toast.hold(cx, |toast| toast.focused = inside);
                }
            }
        }
        if let Event::Hover { node, on } = event {
            if let Some(toast) = self.toasts.iter_mut().find(|toast| toast.node == *node) {
                let on = *on;
                toast.hold(cx, |toast| toast.hovered = on);
                return true;
            }
        }
        let mut picked = None;
        for (at, toast) in self.toasts.iter_mut().enumerate() {
            if toast.dismiss.event(cx, event).is_some() {
                picked = Some((at, Pick::Dismiss));
                break;
            }
            if activated(cx, toast.body, event) {
                picked = Some((at, Pick::Open));
                break;
            }
            if toast.action.as_ref().is_some_and(|(node, _)| activated(cx, *node, event)) {
                picked = Some((at, Pick::Action));
                break;
            }
        }
        let Some((at, pick)) = picked else {
            return false;
        };
        let id = self.toasts[at].id;
        let notes = &mut cx.stores.notifications;
        match pick {
            Pick::Open if !setup_open => notes.set_open(true),
            Pick::Open | Pick::Dismiss => notes.dismiss_toast(id),
            Pick::Action => {
                notes.dismiss_toast(id);
                if let Some((_, action)) = self.toasts[at].action.clone() {
                    let run = action.run.clone();
                    cx.after(Duration::ZERO, move |cx, screens| run(cx, screens));
                }
            }
        }
        cx.stores.changed.insert(Changed::NOTIFICATIONS);
        true
    }

    // Builds a toast in its group with its tile, words, action and dismiss button and starts its clock.
    fn plant_toast(&mut self, cx: &mut Cx, item: &Notification, entry: ToastEntry) -> Option<Toast> {
        let look = toast_look(self.lite);
        let error = item.kind == NotifType::Error;
        let parent = if error { self.errors } else { self.others };
        let left = Duration::from_millis(if error { ERROR_TOAST_MS } else { TOAST_MS });
        let (node, body, action) = {
            let scene = cx.scene()?;
            let node = scene.add(parent, look);
            let style = Style {
                direction: Direction::Row,
                align: if title_only(item) { Align::Center } else { Align::Stretch },
                gap: (10.0, 0.0),
                size: (Dim::Px(WIDTH), Dim::Auto),
                padding: Edges { top: 12.0, right: 13.0, bottom: 12.0, left: 13.0 },
                glide: Some(Motion::Timed(LAYOUT_TWEEN)),
                ..flow()
            };
            scene.set_style(node, style);
            scene.set_origin(node, (1.0, 0.0));
            scene.set_input(node, Input { hit: Hit::Box, ..Input::default() });
            plant_tile(scene, node, item.kind, false);
            let middle = scene.add(node, Content::Group);
            let column = Style {
                direction: Direction::Column,
                grow: 1.0,
                shrink: 1.0,
                min: (Dim::Px(0.0), Dim::Auto),
                ..flow()
            };
            scene.set_style(middle, column);
            let body = scene.add(middle, plain_box());
            scene.set_style(body, Style { direction: Direction::Column, ..flow() });
            scene.set_input(body, pressable(Focus::Stop, false));
            scene.set_access(body, Access::new(Role::Button, &item.title));
            words(scene, body, item, false);
            let action = item.action.as_ref().map(|action| (plant_action(scene, middle, action, 8.0), action.clone()));
            enter_toast(scene, node, entry);
            (node, body, action)
        };
        let dismiss = IconButton::plant(cx, node, dismiss_props());
        if let Some(scene) = cx.scene() {
            let top = Style {
                align: Align::Center,
                justify: Align::Center,
                align_self: Some(if title_only(item) { Align::Center } else { Align::Start }),
                shrink: 0.0,
                size: (Dim::Px(22.0), Dim::Px(22.0)),
                ..flow()
            };
            scene.set_style(dismiss.node, top);
        }
        let mut toast = Toast {
            id: item.id,
            error,
            node,
            body,
            action,
            dismiss,
            timer: None,
            left,
            armed: cx.now,
            hovered: false,
            focused: false,
        };
        toast.arm(cx, left);
        Some(toast)
    }

    // Slides a toast off to the right and removes it once the slide ends.
    fn leave(&mut self, cx: &mut Cx, mut toast: Toast) {
        toast.timer = None;
        let node = toast.node;
        toast.dismiss.remove(cx);
        if let Some(scene) = cx.scene() {
            scene.set_input(node, Input { hit: Hit::None, ..Input::default() });
            scene.animate(node, &[(Property::Opacity, 0.0), (Property::OffsetX, SLIDE_OUT)], LEAVE);
        }
        let timer = cx.timer(Duration::from_millis(u64::from(LEAVE.ms)));
        self.leaving.push((timer, node, toast.error));
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pick {
    Open,
    Dismiss,
    Action,
}

#[derive(Clone, Copy)]
enum ToastEntry {
    Still,
    Bell(f32, f32),
    Slide,
}

// Starts a toast's entrance after the first paint, leaving existing notifications in place.
fn enter_toast(scene: &mut Scene, node: NodeId, entry: ToastEntry) {
    scene.prepare_reveal(node);
    match entry {
        ToastEntry::Still => {}
        ToastEntry::Bell(x, y) => {
            for (property, value) in
                [(Property::OffsetX, x), (Property::OffsetY, y), (Property::Scale, BUD_SCALE), (Property::Opacity, 0.0)]
            {
                scene.set(node, property, value);
            }
            scene.animate(
                node,
                &[(Property::OffsetX, 0.0), (Property::OffsetY, 0.0), (Property::Scale, 1.0)],
                BUD_SPRING,
            );
            scene.animate(node, &[(Property::Opacity, 1.0)], fade(BUD_FADE));
        }
        ToastEntry::Slide => {
            scene.set(node, Property::OffsetX, SLIDE_IN);
            scene.set(node, Property::Opacity, 0.0);
            scene.animate(node, &[(Property::OffsetX, 0.0), (Property::Opacity, 1.0)], SLIDE);
        }
    }
}

// Returns how far the bell's centre sits from the toast column's top right corner.
fn bud_offset(bell: Rect, width: f32) -> (f32, f32) {
    (bell.x + bell.w / 2.0 - (width - COLUMN_RIGHT), bell.y + bell.h / 2.0 - COLUMN_TOP)
}

// ------------ Notification Panel ------------
// A panel under the bell down to the window's bottom: running work pinned on top, then New and Earlier.
// Escape or a press outside closes it; once slid out it leaves the layout, so nothing of it takes a press.

const PANEL_WIDTH: f32 = 360.0;
const CLOSED_X: f32 = 376.0;
const UNMOUNT_AFTER: Duration = Duration::from_millis(700);
const LIST: ScrollLook = ScrollLook { axis: Axis::Vertical, bar: Bar::Hover(6.0), fade: 0.0, contain: true };
const QUIET_INK: Ink = Ink { rest: white(0.55), hover: white(1.0) };

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Place {
    Pinned,
    New,
    Earlier,
}

struct JobParts {
    game: GameId,
    percent: NodeId,
    bar: NodeId,
    stats: NodeId,
}

struct Row {
    id: u64,
    time: f64,
    node: NodeId,
    stamp: Option<NodeId>,
    action: Option<(NodeId, NotifAction)>,
    opens: Option<NodeId>,
    target: Option<Target>,
    dismiss: Option<IconButton>,
    job: Option<JobParts>,
    hovered: bool,
    focused: bool,
}

impl Row {
    // Tells whether a node is one of the row's own focus stops.
    fn owns(&self, node: NodeId) -> bool {
        Some(node) == self.opens
            || self.dismiss.as_ref().is_some_and(|dismiss| dismiss.node == node)
            || self.action.as_ref().is_some_and(|(action, _)| *action == node)
    }

    // Shows the dismiss cross in place of the time while the row is hovered or holds the focus.
    fn reveal(&self, scene: &mut Scene) {
        let shown = self.hovered || self.focused;
        if let (Some(stamp), Some(dismiss)) = (self.stamp, self.dismiss.as_ref()) {
            scene.animate(stamp, &[(Property::Opacity, if shown { 0.0 } else { 1.0 })], css(HOVER_MS));
            scene.animate(dismiss.node, &[(Property::Opacity, if shown { 1.0 } else { 0.0 })], css(HOVER_MS));
        }
    }
}

enum Picked {
    Dismiss,
    Run(store::Run),
    Open(Target),
}

pub struct NotificationPanel {
    pub node: NodeId,
    glass: NodeId,
    title: Option<(NodeId, String)>,
    clear: NodeId,
    cleared: Option<(bool, String)>,
    list: NodeId,
    rows: Vec<Row>,
    shape: Vec<(u64, Place)>,
    list_children: Vec<NodeId>,
    empty: Option<NodeId>,
    open: bool,
    dismissal: Option<LayerId>,
    unmount: Option<u32>,
    watching: bool,
}

// Returns the store changes that make the panel redraw.
pub fn panel_reads() -> Changed {
    Changed::NOTIFICATIONS | Changed::QUEUE | Changed::NOW | Changed::LANGUAGE
}

// Returns the panel's column under the bell down to the window's bottom, out of the layout when not shown.
fn panel_style(shown: bool) -> Style {
    Style {
        display: if shown { Display::Flex } else { Display::None },
        position: Position::Absolute,
        inset: Edges { top: Dim::Px(52.0), right: Dim::Px(8.0), bottom: Dim::Px(8.0), left: Dim::Auto },
        size: (Dim::Px(PANEL_WIDTH), Dim::Auto),
        direction: Direction::Column,
        ..Style::default()
    }
}

// Returns the game's job while it runs, leaving out one still waiting in the queue.
fn running_job(jobs: &[QueueJob], game: GameId) -> Option<&QueueJob> {
    jobs.iter().find(|job| job.game_id == game.as_str() && is_active_job(job) && job.phase != "queued")
}

// Returns the running job a notice of work under way follows, when its game has one.
fn live_job<'a>(jobs: &'a [QueueJob], item: &Notification) -> Option<&'a QueueJob> {
    let game = item.target.and_then(|target| target.game).filter(|_| item.kind == NotifType::Progress)?;
    running_job(jobs, game)
}

// Orders the notifications: running work first, then the ones new since the panel opened, then the earlier ones.
fn places(items: &[Notification], fresh: &[u64], jobs: &[QueueJob]) -> Vec<(u64, Place)> {
    let place = |item: &Notification| {
        if live_job(jobs, item).is_some() {
            Place::Pinned
        } else if fresh.contains(&item.id) {
            Place::New
        } else {
            Place::Earlier
        }
    };
    let mut out: Vec<(u64, Place)> = items.iter().map(|item| (item.id, place(item))).collect();
    out.sort_by_key(|(_, place)| *place);
    out
}

// Returns a running job's percent, its bar's share and its numbers line, as the start bar words them.
fn job_numbers(job: &QueueJob) -> (String, f32, String) {
    let look = job_look(job, None);
    let share = (overall_percent(job, job.base_kind_or_kind()) / 100.0).clamp(0.0, 1.0) as f32;
    (look.percent.unwrap_or_default(), share, look.stats.unwrap_or_default())
}

// Adds a small spaced capital heading over a section of the list.
fn plant_eyebrow(scene: &mut Scene, parent: NodeId, words: &str) -> NodeId {
    let mut look = label(words, crate::views::sans(10.5, 600), white(0.55));
    (look.upper, look.tracking_em) = (true, 0.08);
    let node = scene.add(parent, Content::Text(look));
    let room = Edges { top: Dim::Px(10.0), right: Dim::Px(8.0), bottom: Dim::Px(4.0), left: Dim::Px(8.0) };
    scene.set_style(node, Style { margin: room, ..flow() });
    node
}

impl NotificationPanel {
    // Builds the shut panel with its title, the clear-all text button and an empty list.
    pub fn plant(cx: &mut Cx, parent: NodeId) -> NotificationPanel {
        let (node, glass, clear, list, title) = match cx.scene() {
            Some(scene) => {
                let node = scene.add(parent, Content::Group);
                scene.set_style(node, panel_style(false));
                scene.set_input(node, Input { hit: Hit::Children, ..Input::default() });
                scene.set(node, Property::OffsetX, CLOSED_X);
                let glass = scene.add(node, glass_look());
                let shrinking = Style {
                    direction: Direction::Column,
                    grow: 1.0,
                    shrink: 1.0,
                    min: (Dim::Auto, Dim::Px(0.0)),
                    ..flow()
                };
                scene.set_style(glass, Style { padding: Edges::all(1.0), ..shrinking.clone() });
                let inner = scene.add(glass, Content::Group);
                scene.set_style(inner, shrinking.clone());
                scene.set_clip(inner, Clip::Rounded(Corners::all(RADIUS_UI - 1.0)));
                let header = scene.add(inner, Content::Group);
                let between = Style {
                    direction: Direction::Row,
                    align: Align::Center,
                    justify: Align::Between,
                    gap: (12.0, 0.0),
                    padding: Edges { top: 14.0, right: 16.0, bottom: 10.0, left: 16.0 },
                    shrink: 0.0,
                    ..flow()
                };
                scene.set_style(header, between);
                let words = t("common.notifications");
                let title = scene.add(header, Content::Text(label(&words, crate::views::sans(15.0, 600), white(1.0))));
                scene.set_access(title, Access::new(Role::Heading(3), &words));
                let clear = scene.add(header, plain_text());
                scene.set_style(clear, flow());
                let scroll = scene.add(inner, Content::Scroll(LIST));
                scene.set_style(scroll, shrinking);
                let list = scene.add(scroll, Content::Group);
                let room = Edges { top: 0.0, right: 8.0, bottom: 8.0, left: 8.0 };
                scene.set_style(list, Style { direction: Direction::Column, padding: room, shrink: 0.0, ..flow() });
                (node, glass, clear, list, Some((title, words)))
            }
            None => (parent, parent, parent, parent, None),
        };
        let mut panel = NotificationPanel {
            node,
            glass,
            title,
            clear,
            cleared: None,
            list,
            rows: Vec::new(),
            shape: Vec::new(),
            list_children: Vec::new(),
            empty: None,
            open: false,
            dismissal: None,
            unmount: None,
            watching: false,
        };
        panel.dress_clear(cx);
        panel.shut_input(cx);
        panel
    }

    // Opens or closes the panel to match the store and refreshes its list, times and running work.
    pub fn update(&mut self, cx: &mut Cx, controls: NodeId) {
        let open = cx.stores.notifications.open;
        self.restyle(cx);
        self.dress_clear(cx);
        if open != self.open {
            self.open = open;
            self.slide(cx, controls);
        }
        if self.open {
            self.fill(cx);
            self.progress(cx);
        }
        if self.watching {
            self.stamp(cx);
        }
    }

    // Updates the title when the language changes.
    fn restyle(&mut self, cx: &mut Cx) {
        let words = t("common.notifications");
        let Some(scene) = cx.scene() else {
            return;
        };
        if let Some((title, shown)) = self.title.as_mut().filter(|(_, shown)| *shown != words) {
            scene.set_content(*title, Content::Text(label(&words, crate::views::sans(15.0, 600), white(1.0))));
            scene.set_access(*title, Access::new(Role::Heading(3), &words));
            *shown = words;
        }
    }

    // Draws Clear all when its words or whether there is anything to clear changed, hidden while there is nothing.
    fn dress_clear(&mut self, cx: &mut Cx) {
        let empty = cx.stores.notifications.items.is_empty();
        let words = t("layout.notifications.clear");
        let drawn = Some((empty, words.clone()));
        if self.cleared == drawn {
            return;
        }
        let hiding = empty && self.cleared.as_ref().is_none_or(|(was, _)| !was);
        self.cleared = drawn;
        let Some(scene) = cx.scene() else {
            return;
        };
        scene.set_content(self.clear, Content::Text(label(&words, crate::views::sans(12.0, 500), white(1.0))));
        scene.set_style(self.clear, Style { display: if empty { Display::None } else { Display::Flex }, ..flow() });
        scene.set_input(self.clear, if empty { Input::default() } else { pressable(Focus::Stop, false) });
        scene.set_access(self.clear, Access::new(Role::Button, &t("layout.notifications.clearAll")));
        if hiding || (!empty && !scene.state(self.clear).hovered) {
            scene.set(self.clear, Property::Opacity, QUIET_INK.opacity(false));
        }
    }

    // Handles closing, clearing, hover and focus on rows, dismissing a row, its action and opening its page.
    pub fn event(&mut self, cx: &mut Cx, event: &Event, bell: NodeId) -> bool {
        match event {
            Event::Timer(id) if self.unmount == Some(*id) => {
                self.unmount = None;
                self.empty_list(cx);
                if let Some(scene) = cx.scene() {
                    scene.set_style(self.node, panel_style(false));
                }
                return true;
            }
            Event::Dismiss(layer) if Some(*layer) == self.dismissal => {
                self.close(cx, bell);
                return true;
            }
            Event::Hover { node, on } if *node == self.clear => {
                let shown = !cx.stores.notifications.items.is_empty();
                if let Some(scene) = cx.scene().filter(|_| shown) {
                    ink_to(scene, self.clear, QUIET_INK, *on);
                }
                return true;
            }
            Event::Hover { node, on } => {
                if let Some(row) = self.rows.iter_mut().find(|row| row.node == *node) {
                    row.hovered = *on;
                    if let Some(scene) = cx.scene() {
                        row.reveal(scene);
                    }
                    return true;
                }
            }
            Event::Focus { node, .. } => {
                for row in &mut self.rows {
                    let inside = node.is_some_and(|node| row.owns(node));
                    if inside != row.focused {
                        row.focused = inside;
                        if let Some(scene) = cx.scene() {
                            row.reveal(scene);
                        }
                    }
                }
            }
            _ => {}
        }
        if !cx.stores.notifications.items.is_empty() && activated(cx, self.clear, event) {
            cx.stores.notifications.clear_all();
            cx.stores.changed.insert(Changed::NOTIFICATIONS);
            return true;
        }
        let mut picked = None;
        for row in &mut self.rows {
            if row.dismiss.as_mut().is_some_and(|dismiss| dismiss.event(cx, event).is_some()) {
                picked = Some((row.id, Picked::Dismiss));
                break;
            }
            if let Some((node, action)) = &row.action {
                if activated(cx, *node, event) {
                    picked = Some((row.id, Picked::Run(action.run.clone())));
                    break;
                }
            }
            if row.opens.is_some_and(|node| activated(cx, node, event)) {
                let run = row.action.as_ref().map(|(_, action)| Picked::Run(action.run.clone()));
                picked = row.target.map(Picked::Open).or(run).map(|picked| (row.id, picked));
                break;
            }
        }
        let Some((id, picked)) = picked else {
            return false;
        };
        let notes = &mut cx.stores.notifications;
        match picked {
            Picked::Dismiss => notes.dismiss(id),
            Picked::Run(run) => {
                notes.dismiss(id);
                notes.set_open(false);
                cx.after(Duration::ZERO, move |cx, screens| run(cx, screens));
            }
            Picked::Open(target) => {
                notes.set_open(false);
                if let Some(game) = target.game {
                    store::set_active_game(cx, game);
                }
                store::set_view(cx, target.view);
            }
        }
        cx.stores.changed.insert(Changed::NOTIFICATIONS);
        true
    }

    // Closes the panel, moving focus back to the bell when it was inside the panel.
    fn close(&mut self, cx: &mut Cx, bell: NodeId) {
        if let Some(scene) = cx.scene() {
            let panel = scene.bounds(self.glass);
            let focused = focus::focused(scene).and_then(|node| scene.bounds(node));
            if let (Some(panel), Some(focused)) = (panel, focused) {
                if within(focused, panel) {
                    focus::focus(scene, Some(bell), true);
                }
            }
        }
        cx.stores.notifications.set_open(false);
        cx.stores.changed.insert(Changed::NOTIFICATIONS);
    }

    // Slides the panel in or out, opening its dismiss layer and the clock only while open.
    fn slide(&mut self, cx: &mut Cx, controls: NodeId) {
        let to = if self.open { 0.0 } else { CLOSED_X };
        if let Some(scene) = cx.scene() {
            if self.open {
                scene.set_style(self.node, panel_style(true));
            }
            scene.animate(self.node, &[(Property::OffsetX, to)], Motion::Spring(PANEL_SLIDE));
            if self.open {
                let (layer, group) =
                    layer::open_layer(scene, Z_PANEL, Dismiss { escape: true, outside: true, viewport: false });
                scene.set_input(group, Input { hit: Hit::None, ..Input::default() });
                layer::hold_inside(scene, layer, self.glass);
                layer::hold_inside(scene, layer, controls);
                self.dismissal = Some(layer);
            } else if let Some(layer) = self.dismissal.take() {
                layer::close_layer(scene, layer);
            }
        }
        if self.open {
            self.unmount = None;
            if !self.watching {
                watch_now(cx.ui);
                self.watching = true;
            }
        } else {
            self.unmount = Some(cx.timer(if motion::reduced() { Duration::ZERO } else { UNMOUNT_AFTER }));
            if self.watching {
                unwatch_now(cx.ui);
                self.watching = false;
            }
        }
        self.shut_input(cx);
    }

    // Lets the panel take presses and be heard only while it is open.
    fn shut_input(&mut self, cx: &mut Cx) {
        let open = self.open;
        if let Some(scene) = cx.scene() {
            scene.set_input(self.glass, Input { hit: Hit::Box, disabled: !open, ..Input::default() });
            let access = Access { hidden: !open, ..Access::new(Role::Region, &t("common.notifications")) };
            scene.set_access(self.glass, access);
        }
    }

    // Removes every row, heading and the empty note from the list.
    fn empty_list(&mut self, cx: &mut Cx) {
        for row in std::mem::take(&mut self.rows) {
            if let Some(dismiss) = row.dismiss {
                dismiss.remove(cx);
            }
        }
        self.shape.clear();
        if let Some(scene) = cx.scene() {
            if let Some(empty) = self.empty.take() {
                scene.remove(empty);
            }
            for child in std::mem::take(&mut self.list_children) {
                scene.remove(child);
            }
        }
    }

    // Rebuilds the list when its rows or their places changed, or shows the empty note when there are none.
    fn fill(&mut self, cx: &mut Cx) {
        let notes = &cx.stores.notifications;
        let items: Vec<Notification> = notes.items.clone();
        let shape = places(&items, &notes.fresh, &cx.stores.queue.jobs);
        if shape == self.shape && (self.empty.is_some() || !items.is_empty()) {
            return;
        }
        self.empty_list(cx);
        if items.is_empty() {
            self.plant_empty(cx);
            return;
        }
        let now = text::now(cx.ui);
        let split = shape.iter().any(|(_, place)| *place == Place::New)
            && shape.iter().any(|(_, place)| *place == Place::Earlier);
        let mut last = None;
        for (id, place) in &shape {
            let Some(item) = items.iter().find(|item| item.id == *id) else {
                continue;
            };
            if split && last != Some(*place) && *place != Place::Pinned {
                self.plant_heading(cx, *place);
            }
            last = Some(*place);
            let row = if *place == Place::Pinned {
                self.plant_job(cx, item)
            } else {
                self.plant_row(cx, item, *place == Place::Earlier, now)
            };
            if let Some(row) = row {
                self.rows.push(row);
            }
        }
        self.shape = shape;
    }

    // Adds the dim bell over the empty note.
    fn plant_empty(&mut self, cx: &mut Cx) {
        let Some(scene) = cx.scene() else {
            return;
        };
        let empty = scene.add(self.list, Content::Group);
        let block = Style {
            direction: Direction::Column,
            align: Align::Center,
            align_self: Some(Align::Stretch),
            gap: (0.0, 10.0),
            padding: Edges { top: 36.0, right: 20.0, bottom: 44.0, left: 20.0 },
            ..flow()
        };
        scene.set_style(empty, block);
        plant_icon(scene, empty, Icon { shape: BELL, size: 20.0, spin: false }, white(0.3));
        let mut look = label(&t("layout.notifications.empty"), crate::views::sans(13.0, 400), white(0.45));
        look.centered = true;
        let text = scene.add(empty, Content::Text(look));
        scene.set_style(text, flow());
        self.empty = Some(empty);
    }

    // Adds the New or Earlier heading, with a hairline above Earlier.
    fn plant_heading(&mut self, cx: &mut Cx, place: Place) {
        let Some(scene) = cx.scene() else {
            return;
        };
        if place == Place::Earlier {
            let line = scene.add(self.list, Content::Box(plate(white(0.07), None, 0.0)));
            let room = Edges { top: Dim::Px(8.0), right: Dim::Px(8.0), bottom: Dim::Px(0.0), left: Dim::Px(8.0) };
            scene.set_style(line, Style { size: (Dim::Auto, Dim::Px(1.0)), margin: room, shrink: 0.0, ..flow() });
            self.list_children.push(line);
        }
        let key = if place == Place::New { "layout.notifications.new" } else { "layout.notifications.earlier" };
        let heading = plant_eyebrow(scene, self.list, &t(key));
        self.list_children.push(heading);
    }

    // Adds one row: its tile, words, action and the time that gives way to the dismiss cross on hover.
    fn plant_row(&mut self, cx: &mut Cx, item: &Notification, dim: bool, now: f64) -> Option<Row> {
        let (node, stamp, side, action, opens) = {
            let scene = cx.scene()?;
            let rest = plate(CLEAR, None, RADIUS_TILE);
            let node = scene.add(self.list, Content::Box(rest.clone()));
            let opens = (item.target.is_some() || item.action.is_some()).then_some(node);
            if opens.is_some() {
                scene.set_input(node, pressable(Focus::Stop, false));
                scene.set_states(node, lit(&rest, plate(white(0.05), None, RADIUS_TILE), None));
                scene.set_access(node, Access::new(Role::Button, &item.title));
            } else {
                scene.set_input(node, Input { hit: Hit::Box, ..Input::default() });
            }
            let style = Style {
                direction: Direction::Row,
                align: if title_only(item) { Align::Center } else { Align::Stretch },
                gap: (10.0, 0.0),
                padding: Edges { top: 9.0, right: 8.0, bottom: 9.0, left: 8.0 },
                shrink: 0.0,
                ..flow()
            };
            scene.set_style(node, style);
            plant_tile(scene, node, item.kind, dim);
            let middle = scene.add(node, Content::Group);
            let column = Style {
                direction: Direction::Column,
                align: Align::Start,
                grow: 1.0,
                shrink: 1.0,
                min: (Dim::Px(0.0), Dim::Auto),
                ..flow()
            };
            scene.set_style(middle, column);
            words(scene, middle, item, dim);
            let action = item.action.as_ref().map(|action| (plant_action(scene, middle, action, 5.0), action.clone()));
            let side = scene.add(node, Content::Group);
            let corner = Style {
                align_self: Some(if title_only(item) { Align::Center } else { Align::Start }),
                justify: Align::End,
                shrink: 0.0,
                min: (Dim::Px(22.0), Dim::Px(22.0)),
                ..flow()
            };
            scene.set_style(side, corner);
            let stamp = scene.add(side, Content::Text(stamp_look(item.time, now)));
            scene.set_style(stamp, Style { margin: Edges { top: Dim::Px(2.0), ..Edges::all(Dim::Px(0.0)) }, ..flow() });
            (node, stamp, side, action, opens)
        };
        self.list_children.push(node);
        let dismiss = IconButton::plant(cx, side, IconButtonProps { tip: None, ..dismiss_props() });
        if let Some(scene) = cx.scene() {
            let corner = Edges { top: Dim::Px(-3.0), right: Dim::Px(-3.0), bottom: Dim::Auto, left: Dim::Auto };
            let pinned = Style {
                position: Position::Absolute,
                inset: corner,
                align: Align::Center,
                justify: Align::Center,
                size: (Dim::Px(22.0), Dim::Px(22.0)),
                ..Style::default()
            };
            scene.set_style(dismiss.node, pinned);
            scene.set(dismiss.node, Property::Opacity, 0.0);
        }
        Some(Row {
            id: item.id,
            time: item.time,
            node,
            stamp: Some(stamp),
            action,
            opens,
            target: item.target,
            dismiss: Some(dismiss),
            job: None,
            hovered: false,
            focused: false,
        })
    }

    // Adds the pinned block for work under way: its title and percent, a thin bar and the speed and time left.
    fn plant_job(&mut self, cx: &mut Cx, item: &Notification) -> Option<Row> {
        let game = item.target.and_then(|target| target.game)?;
        let scene = cx.scene()?;
        let rest = plate(white(0.05), None, RADIUS_TILE);
        let node = scene.add(self.list, Content::Box(rest.clone()));
        scene.set_input(node, pressable(Focus::Stop, false));
        scene.set_states(node, lit(&rest, plate(white(0.08), None, RADIUS_TILE), None));
        scene.set_access(node, Access::new(Role::Button, &item.title));
        let style = Style {
            direction: Direction::Row,
            gap: (10.0, 0.0),
            padding: Edges { top: 10.0, right: 8.0, bottom: 10.0, left: 8.0 },
            margin: Edges { bottom: Dim::Px(4.0), ..Edges::all(Dim::Px(0.0)) },
            shrink: 0.0,
            ..flow()
        };
        scene.set_style(node, style);
        plant_tile(scene, node, NotifType::Progress, false);
        let middle = scene.add(node, Content::Group);
        let column = Style {
            direction: Direction::Column,
            gap: (0.0, 6.0),
            grow: 1.0,
            shrink: 1.0,
            min: (Dim::Px(0.0), Dim::Auto),
            ..flow()
        };
        scene.set_style(middle, column);
        let top = scene.add(middle, Content::Group);
        scene.set_style(top, Style { justify: Align::Between, align: Align::Center, gap: (8.0, 0.0), ..flow() });
        let mut title = label(&item.title, crate::views::sans(13.0, 500), white(1.0));
        (title.line_height, title.wrap) = (LEADING_TIGHT, Some(WRAPS));
        let words = scene.add(top, Content::Text(title));
        scene.set_style(words, Style { shrink: 1.0, min: (Dim::Px(0.0), Dim::Auto), ..flow() });
        let percent = scene.add(top, plain_text());
        scene.set_style(percent, Style { shrink: 0.0, ..flow() });
        let track = scene.add(middle, Content::Box(plate(white(0.08), None, 2.0)));
        scene.set_style(track, Style { size: (Dim::Auto, Dim::Px(4.0)), shrink: 0.0, ..flow() });
        scene.set_clip(track, Clip::Rounded(Corners::all(2.0)));
        let violet = notif_icon_colors(NotifType::Progress).fg;
        let bar = scene.add(track, Content::Box(plate(violet, None, 2.0)));
        let filled = Style { position: Position::Absolute, inset: Edges::all(Dim::Px(0.0)), ..Style::default() };
        scene.set_style(bar, filled);
        scene.set_origin(bar, (0.0, 0.5));
        scene.set(bar, Property::ScaleX, 0.0);
        let stats = scene.add(middle, plain_text());
        scene.set_style(stats, flow());
        self.list_children.push(node);
        Some(Row {
            id: item.id,
            time: item.time,
            node,
            stamp: None,
            action: None,
            opens: Some(node),
            target: item.target,
            dismiss: None,
            job: Some(JobParts { game, percent, bar, stats }),
            hovered: false,
            focused: false,
        })
    }

    // Moves each pinned block's percent, bar and numbers to its job's latest state.
    fn progress(&mut self, cx: &mut Cx) {
        let jobs = &cx.stores.queue.jobs;
        let numbers: Vec<(usize, (String, f32, String))> = self
            .rows
            .iter()
            .enumerate()
            .filter_map(|(at, row)| {
                let job = running_job(jobs, row.job.as_ref()?.game)?;
                Some((at, job_numbers(job)))
            })
            .collect();
        let Some(scene) = cx.scene() else {
            return;
        };
        for (at, (percent, share, stats)) in numbers {
            let Some(parts) = self.rows[at].job.as_ref() else {
                continue;
            };
            let mut figure = label(&percent, crate::views::sans(12.0, 400), white(0.7));
            figure.tabular = true;
            scene.set_content(parts.percent, Content::Text(figure));
            let mut line = label(&stats, crate::views::sans(11.0, 400), white(0.55));
            line.tabular = true;
            scene.set_content(parts.stats, Content::Text(line));
            scene.set(parts.bar, Property::ScaleX, share);
        }
    }

    // Refreshes each row's relative time.
    fn stamp(&mut self, cx: &mut Cx) {
        let now = text::now(cx.ui);
        let Some(scene) = cx.scene() else {
            return;
        };
        for row in &self.rows {
            if let Some(stamp) = row.stamp {
                scene.set_content(stamp, Content::Text(stamp_look(row.time, now)));
            }
        }
    }
}

// Returns a row's relative time, small and quiet.
fn stamp_look(time: f64, now: f64) -> TextLook {
    label(&fmt_rel_time(time, now), crate::views::sans(11.0, 400), white(0.55))
}

// Tells whether one rectangle lies wholly inside another.
fn within(inner: Rect, outer: Rect) -> bool {
    inner.x >= outer.x
        && inner.y >= outer.y
        && inner.x + inner.w <= outer.x + outer.w
        && inner.y + inner.h <= outer.y + outer.h
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::views::store::NotifType;

    // ------------ Toast Layer Tests ------------
    // Toast lifetimes, stack spacing and the opaque drawer fill.

    #[test]
    fn a_toast_buds_from_the_bells_centre() {
        let bell = Rect { x: 1112.0, y: 15.0, w: 30.0, h: 30.0 };
        assert_eq!(bud_offset(bell, 1280.0), (1127.0 - 1266.0, 30.0 - 56.0));
    }

    #[test]
    fn bell_toasts_follow_the_original_spring_at_a_slower_pace() {
        use peebify_ui::spring::spring_at;

        assert_eq!(BUD_FADE, 245);
        for (from, to) in [(BUD_SCALE, 1.0), (-139.0, 0.0), (-26.0, 0.0)] {
            for t in [0.04, 0.10, 0.14, 0.195, 0.30, 0.50] {
                let original = spring_at(SPRING_DRIP, from, to, 0.0, t).0;
                let slower = spring_at(BUD_SPRING, from, to, 0.0, t * 1.75).0;
                assert!((slower - original).abs() < 0.001);
            }
        }
    }

    #[test]
    fn toast_lifetimes_exit_and_stack_spacing_stay_consistent() {
        assert_eq!((TOAST_MS, ERROR_TOAST_MS, MIN_RESUME.as_millis()), (5000, 8000, 700));
        assert_eq!((SLIDE.ms, LEAVE.ms, SLIDE_IN, SLIDE_OUT, BUD_SCALE), (200, 200, 24.0, 48.0, 0.12));
        assert_eq!(LAYOUT_TWEEN.ms, 450);
        assert_eq!(group_style(true).margin.bottom, Dim::Px(8.0));
    }

    #[test]
    fn the_drawer_fill_is_the_opaque_panel_with_no_blur() {
        let Content::Glass(look) = toast_look(true) else {
            panic!("the drawer toast is not a glass look");
        };
        assert_eq!(
            (look.blur, look.tint.a, look.radius, look.shadows),
            (0.0, 0.9, Corners::all(9.0), vec![SHADOW_2XL])
        );
        let Content::Glass(full) = toast_look(false) else {
            panic!("the main toast is not a glass look");
        };
        assert_eq!((full.blur, full.tint.a), (20.0, 0.6));
    }

    // ------------ Notification Panel Tests ------------
    // Running work pinned first, then new and earlier rows, what counts as focus inside the panel, and a shut panel
    // taken out of the layout.

    fn item(id: u64, kind: NotifType, game: Option<GameId>) -> Notification {
        Notification {
            id,
            kind,
            title: String::new(),
            text: String::new(),
            time: 0.0,
            read: true,
            action: None,
            key: None,
            target: game.map(|game| Target { view: View::Downloads, game: Some(game) }),
        }
    }

    #[test]
    fn running_work_is_pinned_then_new_then_earlier() {
        let items = [
            item(4, NotifType::Error, None),
            item(3, NotifType::Progress, Some(GameId::Zzz)),
            item(2, NotifType::Progress, Some(GameId::Hsr)),
            item(1, NotifType::Success, None),
        ];
        let jobs = [
            QueueJob { game_id: "zzz".into(), phase: "downloading".into(), ..QueueJob::default() },
            QueueJob { game_id: "hsr".into(), phase: "queued".into(), ..QueueJob::default() },
        ];
        let placed = places(&items, &[1], &jobs);
        assert_eq!(placed, [(3, Place::Pinned), (1, Place::New), (4, Place::Earlier), (2, Place::Earlier)]);
        assert!(live_job(&jobs, &items[2]).is_none());
    }

    #[test]
    fn a_shut_panel_is_out_of_the_layout_and_an_open_one_keeps_its_place() {
        let (shut, open) = (panel_style(false), panel_style(true));
        assert_eq!((shut.display, open.display), (Display::None, Display::Flex));
        assert_eq!((open.inset.top, open.inset.right, open.size.0), (Dim::Px(52.0), Dim::Px(8.0), Dim::Px(360.0)));
        assert_eq!((shut.inset, shut.size), (open.inset, open.size));
        let (Dim::Px(width), Dim::Px(right)) = (open.size.0, open.inset.right) else { unreachable!() };
        assert!(CLOSED_X >= width + right);
    }

    #[test]
    fn focus_counts_as_inside_when_its_box_is_within_the_panel() {
        let panel = Rect { x: 900.0, y: 52.0, w: 360.0, h: 600.0 };
        assert!(within(Rect { x: 910.0, y: 60.0, w: 22.0, h: 22.0 }, panel));
        assert!(!within(Rect { x: 1120.0, y: 15.0, w: 30.0, h: 30.0 }, panel));
    }
}
