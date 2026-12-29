// ------------ First Run Setup ------------
// The first-run screen: a welcome over the games' wallpapers, the steps over one picture, then a last page.
// Installed games start ticked and the picked ones become the sidebar, changeable later in Settings.

use super::*;

const STEP_SLIDE: f32 = 32.0;
const ENTER: Timed = Timed { curve: EASE_OUT_SOFT, ms: 300 };
const STAGGER_MS: u64 = 35;
const EXIT_MS: u32 = 160;
const BODY_SCROLL: ScrollLook = ScrollLook { axis: Axis::Vertical, bar: Bar::Hover(6.0), fade: 0.0, contain: true };
const APP_ICON: &str = "/icons/app.png";
const POP_FROM: f32 = 0.6;
const LIFT: f32 = 14.0;
const AT_REST: [(Property, f32); 2] = [(Property::Opacity, 1.0), (Property::OffsetY, 0.0)];

// Returns the store changes that make the setup screen redraw.
pub fn first_run_reads() -> Changed {
    Changed::GAMES | Changed::CUSTOMIZATION | chrome_reads()
}

// Returns the dark colour the setup's shades are drawn in, at the given strength.
fn night(a: f32) -> Color {
    Color { r: 10, g: 10, b: 13, a }
}

// Returns a style margin with only the space above set.
fn above(top: f32) -> Edges<Dim> {
    Edges { top: Dim::Px(top), ..Edges::all(Dim::Px(0.0)) }
}

// Adds a text node that may shrink below its natural width.
fn text(scene: &mut Scene, parent: NodeId, look: TextLook) -> NodeId {
    let node = scene.add(parent, Content::Text(look));
    scene.set_style(node, Style { min: (Dim::Px(0.0), Dim::Auto), ..flow() });
    node
}

// Adds a column with the given gap that may shrink below its natural width.
fn column(scene: &mut Scene, parent: NodeId, gap: f32) -> NodeId {
    let node = scene.add(parent, Content::Group);
    let style = Style { direction: Direction::Column, gap: (0.0, gap), min: (Dim::Px(0.0), Dim::Auto), ..flow() };
    scene.set_style(node, style);
    node
}

// Adds a row with the given gap, its parts centred on each other.
fn row(scene: &mut Scene, parent: NodeId, gap: f32) -> NodeId {
    let node = scene.add(parent, Content::Group);
    scene.set_style(node, Style { align: Align::Center, gap: (gap, 0.0), ..flow() });
    node
}

// Returns a wrapping text look with the given line height.
fn wrapped(words: &str, size: f32, weight: u16, color: Color, leading: f32) -> TextLook {
    let mut look = label(words, crate::views::sans(size, weight), color);
    (look.wrap, look.line_height) = (Some(WRAPS), LineHeight::Times(leading));
    look
}

// Returns a single-line text look that ends in an ellipsis when it does not fit.
fn trimmed(words: &str, size: f32, weight: u16, color: Color) -> TextLook {
    TextLook { trim: Trim::Ellipsis, ..label(words, crate::views::sans(size, weight), color) }
}

// Returns a step's centred title.
fn title_look(words: &str) -> Content {
    let look = wrapped(words, 28.0, 600, white(1.0), 1.22);
    let font = crate::views::display(28.0, 600);
    Content::Text(TextLook { font, centered: true, tracking_em: -0.02, ..look })
}

// Returns the centred line under a step's title.
fn blurb_look(words: &str) -> Content {
    Content::Text(TextLook { centered: true, ..wrapped(words, 13.0, 400, white(0.85), 1.55) })
}

// Returns a built-in picture filling its box with rounded corners, or a plain tile when it is missing.
fn picture(source: Option<Source>, radius: f32) -> Content {
    match source {
        Some(source) => Content::Image(ImageLook { radius: Corners::all(radius), ..ImageLook::of(source) }),
        None => Content::Box(plate(white(0.06), None, radius)),
    }
}

// Adds a square picture with rounded corners.
fn square(scene: &mut Scene, parent: NodeId, source: Option<Source>, side: f32, radius: f32) -> NodeId {
    let node = scene.add(parent, picture(source, radius));
    scene.set_style(node, square_style(side));
    node
}

// Returns the fixed style of a square that never shrinks and centres what it holds.
fn square_style(side: f32) -> Style {
    let size = (Dim::Px(side), Dim::Px(side));
    Style { size, align: Align::Center, justify: Align::Center, shrink: 0.0, ..flow() }
}

// Fades a node in while it rises into place, after a delay.
fn rise(scene: &mut Scene, node: NodeId, from: f32, after: u64) {
    scene.set(node, Property::Opacity, 0.0);
    scene.set(node, Property::OffsetY, if kit_motion::reduced() { 0.0 } else { from });
    scene.animate_after(node, &AT_REST, ENTER, Duration::from_millis(after));
}

// Pops a node in from a smaller size on the jelly spring, after a delay.
fn pop(scene: &mut Scene, node: NodeId, after: u64) {
    let delay = Duration::from_millis(after);
    scene.set(node, Property::Opacity, 0.0);
    scene.set(node, Property::Scale, POP_FROM);
    scene.animate_after(node, &[(Property::Opacity, 1.0)], fade(EXIT_MS), delay);
    scene.animate_after(node, &[(Property::Scale, 1.0)], SPRING_JELLY, delay);
}

// ------------ The Backdrop ------------
// The welcome's wall: one row of nine tall wallpapers, dimmed, with a light passing along it. Every page after it
// shares one slowly drifting picture, darkest behind the title and the buttons.

const POSTERS: [(GameId, f32); 9] = [
    (GameId::Wuwa, 0.37),
    (GameId::Zzz, 0.84),
    (GameId::Hsr, 0.78),
    (GameId::Nte, 0.53),
    (GameId::Endfield, 0.6),
    (GameId::Genshin, 0.68),
    (GameId::Re1999, 0.51),
    (GameId::Dna, 0.74),
    (GameId::Pgr, 0.66),
];
const POSTER_GAP: f32 = 10.0;
const WAVE: Duration = Duration::from_secs(9);
const WAVE_STEP_MS: u64 = 550;
const DIM: f32 = 0.78;
const LIT: f32 = 0.08;
const BRIGHTEN: Timed = Timed { curve: EASE_IN_OUT, ms: 1080 };
const DARKEN: Timed = Timed { curve: EASE_IN_OUT, ms: 1980 };
const WALL_GROWN: f32 = 1.06;
const PICTURE: &str = "/icons/setup.webp";
const DRIFT: Timed = Timed { curve: EASE_IN_OUT, ms: 18_000 };
const DRIFT_ABOUT: (f32, f32) = (0.73, 0.35);

struct Wall {
    node: NodeId,
    dims: Vec<NodeId>,
    timer: u32,
}

impl Wall {
    // Builds the row of wallpapers above the picture, rising in one after another, and sends the first light.
    fn plant(cx: &mut Cx, parent: NodeId) -> Option<Wall> {
        let scene = cx.scene()?;
        let node = scene.insert(parent, 1, Content::Group);
        let inset = Edges::all(Dim::Px(-POSTER_GAP));
        scene.set_style(node, Style { inset, gap: (POSTER_GAP, 0.0), ..filled() });
        scene.set_input(node, Input { hit: Hit::None, ..Input::default() });
        let mut dims = Vec::new();
        for (at, (id, x)) in POSTERS.into_iter().enumerate() {
            let poster = scene.add(node, Content::Box(plate(Color { r: 22, g: 22, b: 28, a: 1.0 }, None, RADIUS_UI)));
            let least = (Dim::Px(0.0), Dim::Px(0.0));
            scene.set_style(poster, Style { grow: 1.0, basis: Dim::Px(0.0), min: least, ..flow() });
            if let Some(source) = assets::source(game(id).wallpaper_static) {
                let look = ImageLook { at: (x, 0.5), radius: Corners::all(RADIUS_UI), ..ImageLook::of(source) };
                let art = scene.add(poster, Content::Image(look));
                scene.set_style(art, filled());
            }
            let dim = scene.add(poster, Content::Box(plate(night(1.0), None, RADIUS_UI)));
            scene.set_style(dim, filled());
            scene.set(dim, Property::Opacity, DIM);
            rise(scene, poster, 28.0, STAGGER_MS * at as u64);
            dims.push(dim);
        }
        let mut wall = Wall { node, dims, timer: 0 };
        wall.wave(cx);
        Some(wall)
    }

    // Sends a light along the wall and sets the timer for the next, staying dark while the window rests.
    fn wave(&mut self, cx: &mut Cx) {
        self.timer = cx.timer(WAVE);
        let ui = &cx.stores.ui;
        if kit_motion::reduced() || ui.power_save || ui.covered || ui.away {
            return;
        }
        let Some(scene) = cx.scene() else {
            return;
        };
        for (at, dim) in self.dims.iter().enumerate() {
            let start = Duration::from_millis(WAVE_STEP_MS * at as u64);
            scene.animate_after(*dim, &[(Property::Opacity, LIT)], BRIGHTEN, start);
            let turn = start + Duration::from_millis(u64::from(BRIGHTEN.ms));
            scene.animate_after(*dim, &[(Property::Opacity, DIM)], DARKEN, turn);
        }
    }
}

struct Backdrop {
    parent: NodeId,
    picture: NodeId,
    wall: Option<Wall>,
    leaving: Option<(u32, NodeId)>,
}

impl Backdrop {
    // Builds the drifting picture under its shade, still hidden, with the welcome's wall over it.
    fn plant(cx: &mut Cx, parent: NodeId) -> Option<Backdrop> {
        let scene = cx.scene()?;
        let picture = scene.insert(parent, 0, Content::Group);
        scene.set_style(picture, filled());
        scene.set_input(picture, Input { hit: Hit::None, ..Input::default() });
        scene.set(picture, Property::Opacity, 0.0);
        if let Some(source) = assets::source(PICTURE) {
            let photo = scene.add(picture, Content::Image(ImageLook { at: (0.5, 0.3), ..ImageLook::of(source) }));
            scene.set_style(photo, filled());
            scene.set_origin(photo, DRIFT_ABOUT);
            scene.repeat(photo, Property::Scale, 1.01, 1.08, DRIFT, true);
        }
        let stops = [(0.0, 0.76), (0.18, 0.66), (0.42, 0.34), (0.7, 0.34), (1.0, 0.76)];
        let stops = stops.map(|(at, dark)| (at, night(dark))).to_vec();
        let look = BoxLook { fill: Fill::Linear { angle: 180.0, stops }, ..BoxLook::default() };
        let shade = scene.add(picture, Content::Box(look));
        scene.set_style(shade, filled());
        let wall = Wall::plant(cx, parent);
        Some(Backdrop { parent, picture, wall, leaving: None })
    }

    // Fades from the wall to the picture when the welcome is left, and back when it returns.
    fn show(&mut self, cx: &mut Cx, welcome: bool) {
        if welcome == self.wall.is_some() {
            return;
        }
        if let Some(scene) = cx.scene() {
            let shown = if welcome { 0.0 } else { 1.0 };
            scene.animate(self.picture, &[(Property::Opacity, shown)], LAYOUT_TWEEN);
        }
        let Some(wall) = self.wall.take() else {
            self.wall = Wall::plant(cx, self.parent);
            return;
        };
        if let Some(scene) = cx.scene() {
            scene.animate(wall.node, &[(Property::Opacity, 0.0)], ENTER);
            scene.animate(wall.node, &[(Property::Scale, WALL_GROWN)], LAYOUT_TWEEN);
        }
        let timer = cx.timer(Duration::from_millis(u64::from(LAYOUT_TWEEN.ms)));
        if let Some((_, old)) = self.leaving.replace((timer, wall.node)) {
            cx.drop_node(old);
        }
    }

    // Takes the wall's timers, sending the next light or removing a wall that has faded out.
    fn timer(&mut self, cx: &mut Cx, id: u32) -> bool {
        if let Some((_, node)) = self.leaving.take_if(|(timer, _)| *timer == id) {
            cx.drop_node(node);
            return true;
        }
        let Some(wall) = self.wall.as_mut().filter(|wall| wall.timer == id) else {
            return false;
        };
        wall.wave(cx);
        true
    }
}

// ------------ The Buttons ------------
// The accent primary, with an arrow that leans forward on hover or a check on the last step, and the quiet ghost
// beside it. The welcome and the last page draw both a size larger than the footer does.

const NUDGE: f32 = 3.0;
const NUDGE_MS: u32 = 280;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Ghost,
    Primary,
}

struct SetupButton {
    node: NodeId,
    label: NodeId,
    icon: Option<NodeId>,
    kind: Kind,
    large: bool,
    drawn: Option<(String, bool, bool, bool)>,
    hovered: bool,
}

impl SetupButton {
    // Adds an empty button of the given kind and size, filled in later by set.
    fn plant(scene: &mut Scene, parent: NodeId, kind: Kind, large: bool) -> SetupButton {
        let node = scene.add(parent, Content::Box(BoxLook::default()));
        let label = text(scene, node, label("", crate::views::sans(13.0, 500), white(1.0)));
        SetupButton { node, label, icon: None, kind, large, drawn: None, hovered: false }
    }

    // Returns the resting and hovered text colours.
    fn ink(&self) -> Ink {
        match (self.kind, self.large) {
            (Kind::Primary, _) => Ink::fixed(ON_ACCENT),
            (Kind::Ghost, true) => Ink { rest: white(0.7), hover: white(1.0) },
            (Kind::Ghost, false) => Ink { rest: white(0.85), hover: white(1.0) },
        }
    }

    // Draws the button with its words, state and icon, doing nothing when nothing changed.
    fn set(&mut self, scene: &mut Scene, words: &str, disabled: bool, last: bool, shown: bool) {
        let drawn = (words.to_string(), disabled, last, shown);
        if self.drawn.as_ref() == Some(&drawn) {
            return;
        }
        let (padding, size) = match (self.kind, self.large) {
            (Kind::Primary, true) => (pad(24.0, 12.0), 14.0),
            (Kind::Primary, false) => (pad(18.0, 10.0), 13.0),
            (Kind::Ghost, true) => (pad(18.0, 12.0), 14.0),
            (Kind::Ghost, false) => (pad(14.0, 10.0), 13.0),
        };
        let display = if shown { Display::Flex } else { Display::None };
        scene.set_style(
            self.node,
            Style { display, align: Align::Center, gap: (8.0, 0.0), padding, shrink: 0.0, ..flow() },
        );
        let (rest, hover, weight) = match self.kind {
            Kind::Ghost => (plate(white(0.0), None, RADIUS_UI), plate(white(0.08), None, RADIUS_UI), 500),
            Kind::Primary => {
                let look = BoxLook { fill: accent_grad(), ..plate(CLEAR, None, RADIUS_UI) };
                (look.clone(), look, 600)
            }
        };
        scene.set_content(self.node, Content::Box(rest.clone()));
        scene.set_states(self.node, lit(&rest, hover, Some(0.97)));
        let input = if shown { pressable(Focus::Stop, disabled) } else { Input { hit: Hit::None, ..Input::default() } };
        scene.set_input(self.node, input);
        scene.set_access(self.node, Access { hidden: !shown, ..Access::new(Role::Button, words) });
        let ink = self.ink().drawn(true);
        scene.set_content(self.label, Content::Text(label(words, crate::views::sans(size, weight), ink)));
        if self.kind == Kind::Primary && self.drawn.as_ref().is_none_or(|old| old.2 != last) {
            if let Some(old) = self.icon.take() {
                scene.remove(old);
            }
            let (shape, stroke) = if last { (CHECK, 2.6) } else { (ARROW_RIGHT, 2.4) };
            let look = PathLook { stroke: Some((stroke, ON_ACCENT)), ..glyph(shape, ON_ACCENT) };
            let icon = scene.add(self.node, Content::Path(look));
            scene.set_style(icon, square_style(if self.large { 16.0 } else { 15.0 }));
            self.icon = Some(icon);
        }
        self.drawn = Some(drawn);
        self.shade(scene, false);
    }

    // Shows the hover or disabled look, fading the primary and leaning its arrow, and tinting the ghost.
    fn shade(&self, scene: &mut Scene, eased: bool) {
        let (disabled, last) = self.drawn.as_ref().map_or((false, false), |drawn| (drawn.1, drawn.2));
        let hovered = self.hovered && !disabled;
        if self.kind == Kind::Ghost {
            ink_to(scene, self.label, self.ink(), hovered);
            return;
        }
        let opacity = match (disabled, hovered) {
            (true, _) => 0.4,
            (false, true) => 0.9,
            (false, false) => 1.0,
        };
        let motion = |timed: Motion| if eased { timed } else { Motion::Instant };
        scene.animate(self.node, &[(Property::Opacity, opacity)], motion(css(HOVER_MS)));
        if let Some(icon) = self.icon {
            let lean = if hovered && !last { NUDGE } else { 0.0 };
            scene.animate(icon, &[(Property::OffsetX, lean)], motion(css_curve(EASE_BUD, NUDGE_MS)));
        }
    }

    // Tracks hover and tells whether the button was pressed while enabled.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        if let Event::Hover { node, on } = event {
            if *node == self.node {
                self.hovered = *on;
                if let Some(scene) = cx.scene() {
                    self.shade(scene, true);
                }
            }
            return false;
        }
        let disabled = self.drawn.as_ref().is_some_and(|drawn| drawn.1);
        !disabled && activated(cx, self.node, event)
    }
}

// ------------ The Progress Pills ------------
// A dot per step above the title. The current one is a long white pill that stretches and shrinks on the flow spring.

const PILL_ON: f32 = 26.0;
const PILL_OFF: f32 = 6.0;

struct Pills {
    node: NodeId,
    dots: Vec<NodeId>,
    at: Option<usize>,
}

// Returns a pill's brightness: white on the current step, softer on the ones done and faint on the ones to come.
fn pill_opacity(at: usize, current: usize) -> f32 {
    match at.cmp(&current) {
        std::cmp::Ordering::Less => 0.6,
        std::cmp::Ordering::Equal => 1.0,
        std::cmp::Ordering::Greater => 0.2,
    }
}

impl Pills {
    // Adds the centred row of dots, sized and lit by the first set.
    fn plant(scene: &mut Scene, parent: NodeId) -> Pills {
        let node = scene.add(parent, Content::Group);
        let row = Style { gap: (6.0, 0.0), align_self: Some(Align::Center), shrink: 0.0, ..flow() };
        scene.set_style(node, row);
        let dot = |_| scene.add(node, Content::Box(BoxLook { radius: pill(PILL_OFF), ..plate(white(1.0), None, 0.0) }));
        let dots = (0..STEPS).map(dot).collect();
        Pills { node, dots, at: None }
    }

    // Stretches the current step's pill and shrinks the last one, doing nothing when unchanged.
    fn set(&mut self, scene: &mut Scene, current: usize) {
        if self.at == Some(current) {
            return;
        }
        let was = self.at.replace(current);
        let width = |at: usize, current: usize| if at == current { PILL_ON } else { PILL_OFF };
        for (at, dot) in self.dots.iter().enumerate() {
            let now = width(at, current);
            let size = (Dim::Px(now), Dim::Px(PILL_OFF));
            scene.set_style(*dot, Style { size, shrink: 0.0, glide: Some(Motion::Spring(SPRING_FLOW)), ..flow() });
            let opacity = pill_opacity(at, current);
            let Some(was) = was else {
                scene.set(*dot, Property::Opacity, opacity);
                continue;
            };
            scene.animate(*dot, &[(Property::Opacity, opacity)], css(200));
            let before = width(at, was);
            if before != now {
                scene.set(*dot, Property::EdgeRight, before - now);
                scene.animate(*dot, &[(Property::EdgeRight, 0.0)], SPRING_FLOW);
            }
        }
        let vars = [("n", Arg::Number((current + 1) as f64)), ("total", Arg::Number(STEPS as f64))];
        scene.set_access(self.node, Access::new(Role::Image, &tv("setup.step", &vars)));
    }
}

// ------------ The Screen ------------
// Pages fill the window: the welcome and the last one. Steps share a frame, with the pills and title above and the
// buttons below, and slide in by direction. The window controls sit on top, without the bell.

struct Panel {
    view: Step,
    node: NodeId,
    title: NodeId,
    blurb: NodeId,
    words: (String, String),
    body: Body,
}

pub struct FirstRunSetup {
    pub node: NodeId,
    backdrop: Backdrop,
    pages: NodeId,
    frame: NodeId,
    framed: bool,
    pills: Pills,
    stage: NodeId,
    count: NodeId,
    panel: Option<Panel>,
    leaving: Option<(u32, NodeId, Body)>,
    back: SetupButton,
    primary: SetupButton,
    controls: WindowControls,
    flow: Flow,
    picked: Vec<GameId>,
    touched: bool,
    size: (f32, f32),
}

impl FirstRunSetup {
    // Builds the whole setup screen with installed games ticked, or nothing when there is no scene.
    pub fn plant(cx: &mut Cx, parent: NodeId) -> Option<FirstRunSetup> {
        let client = window::client(cx.ui, cx.window);
        let scene = cx.scene()?;
        let node = scene.add(parent, Content::Box(plate(night(1.0), None, 0.0)));
        scene.set_style(node, filled());
        scene.watch_size(node, true);
        let pages = scene.add(node, Content::Group);
        scene.set_style(pages, filled());
        let frame = scene.add(node, Content::Group);
        scene.set(frame, Property::Opacity, 0.0);
        scene.set_input(frame, Input { hit: Hit::None, disabled: true, ..Input::default() });
        scene.set_access(frame, Access { hidden: true, ..Access::new(Role::Group, "") });
        let pills = Pills::plant(scene, frame);
        let stage = scene.add(frame, Content::Group);
        let filling = Style { direction: Direction::Column, grow: 1.0, min: (Dim::Auto, Dim::Px(0.0)), ..flow() };
        scene.set_style(stage, Style { basis: Dim::Px(0.0), ..filling });
        let footer = row(scene, frame, 16.0);
        let spread = Style { align: Align::Center, justify: Align::Between, gap: (16.0, 0.0), shrink: 0.0, ..flow() };
        scene.set_style(footer, Style { min: (Dim::Auto, Dim::Px(40.0)), ..spread });
        let left = row(scene, footer, 0.0);
        let count = text(scene, left, label("", crate::views::sans(13.0, 400), white(0.85)));
        let ends = row(scene, footer, 8.0);
        let back = SetupButton::plant(scene, ends, Kind::Ghost, false);
        let primary = SetupButton::plant(scene, ends, Kind::Primary, false);
        let backdrop = Backdrop::plant(cx, node)?;
        let controls = WindowControls::plant(cx, node, false);
        let mut setup = FirstRunSetup {
            node,
            backdrop,
            pages,
            frame,
            framed: false,
            pills,
            stage,
            count,
            panel: None,
            leaving: None,
            back,
            primary,
            controls,
            flow: Flow::default(),
            picked: Vec::new(),
            touched: false,
            size: (client.w, client.h),
        };
        setup.pick_installed(cx);
        setup.restyle(cx);
        setup.refresh(cx);
        Some(setup)
    }

    // Brings the screen up to date with the store changes, replanting the step when the language changes.
    pub fn update(&mut self, cx: &mut Cx, changed: Changed) {
        if changed.meets(chrome_reads()) {
            self.controls.update(cx);
        }
        if changed.meets(Changed::GAMES) {
            self.pick_installed(cx);
        }
        if changed.meets(Changed::LANGUAGE) {
            self.replant(cx);
        }
        self.refresh(cx);
    }

    // Handles timers, resizes, the window controls, footer buttons and the step's own presses.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        match event {
            Event::Timer(id) if self.leaving.as_ref().is_some_and(|(timer, _, _)| timer == id) => {
                if let Some((_, node, body)) = self.leaving.take() {
                    body.remove(cx);
                    cx.drop_node(node);
                }
                self.refresh(cx);
                return true;
            }
            Event::Timer(id) if self.backdrop.timer(cx, *id) => return true,
            Event::Sized { node, rect } if *node == self.node => {
                let was = compact(self.size.0);
                self.size = (rect.w, rect.h);
                if was != compact(self.size.0) {
                    self.replant(cx);
                }
                self.restyle(cx);
                return true;
            }
            _ => {}
        }
        if self.controls.event(cx, event) {
            return true;
        }
        if self.back.event(cx, event) {
            self.flow.back();
            self.refresh(cx);
            return true;
        }
        if self.primary.event(cx, event) {
            self.flow.next();
            self.refresh(cx);
            return true;
        }
        self.body_event(cx, event)
    }

    // Takes the setup screen and its window controls out of the scene.
    pub fn remove(self, cx: &mut Cx) {
        if let Some(panel) = self.panel {
            panel.body.remove(cx);
        }
        if let Some((_, _, body)) = self.leaving {
            body.remove(cx);
        }
        self.controls.remove(cx);
        cx.drop_node(self.node);
    }

    // ------------ Acting ------------

    // Hands the event to the step in view and applies what the step reports.
    fn body_event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        let Some(out) = self.panel.as_mut().and_then(|panel| panel.body.event(cx, event)) else {
            return false;
        };
        match out {
            StepOut::Took => {}
            StepOut::Next => self.flow.next(),
            StepOut::Defaults => {
                (self.flow, self.touched) = (Flow { step: Step::Done, ..Flow::default() }, true);
                self.picked.clear();
            }
            StepOut::Open => {
                self.finish(cx);
                return true;
            }
            StepOut::Pick(id) => {
                self.touched = true;
                match self.picked.iter().position(|picked| *picked == id) {
                    Some(at) => {
                        self.picked.remove(at);
                    }
                    None => self.picked.push(id),
                }
            }
            StepOut::Overlay(on) => self.flow.overlay = on,
            StepOut::Discord(on) => self.flow.discord = on,
        }
        self.refresh(cx);
        true
    }

    // Saves the overlay and presence choices and the picked games, which closes the setup.
    fn finish(&mut self, cx: &mut Cx) {
        let on = crate::views::ipc::SettingValue::Flag;
        store::set(cx, "overlayEnabled", on(self.flow.overlay));
        store::set(cx, "discordPresence", on(self.flow.discord));
        store::finish_setup(cx, &self.picked);
    }

    // Ticks the installed games, unless the user has already changed the picks.
    fn pick_installed(&mut self, cx: &mut Cx) {
        if !self.touched {
            let installed = &cx.stores.games.installed;
            self.picked = GameId::ALL.into_iter().filter(|id| installed.contains(id)).collect();
        }
    }

    // ------------ Drawing ------------

    // Returns the games the sidebar will show, for the last page.
    fn chosen(&self) -> Vec<GameId> {
        if self.picked.is_empty() {
            return GameId::BASE.to_vec();
        }
        GameId::ALL.into_iter().filter(|id| self.picked.contains(id)).collect()
    }

    // Redraws the backdrop, the frame and the step's body from the current state.
    fn refresh(&mut self, cx: &mut Cx) {
        let (view, words) = (self.flow.step, words(self.flow.step));
        self.backdrop.show(cx, view == Step::Welcome);
        self.place(cx, view, &words);
        if let Some(scene) = cx.scene() {
            self.show_frame(scene, view.pill().is_some());
            if let Some(at) = view.pill() {
                self.pills.set(scene, at);
                let games = view == Step::Games;
                let counted = if games { picked_words(self.picked.len()) } else { String::new() };
                let live = if games { Live::Polite } else { Live::Off };
                scene.set_access(self.count, Access { live, ..Access::new(Role::Status, &counted) });
                let look = label(&counted, crate::views::sans(13.0, 400), white(0.85));
                scene.set_content(self.count, Content::Text(look));
                self.back.set(scene, &t("common.back"), false, false, true);
                self.primary.set(scene, &words.primary, false, view == Step::Play, true);
            }
        }
        let installed = cx.stores.games.installed.clone();
        let icons = &cx.stores.customization.game_icons;
        let icons: Vec<_> = GameId::BASE.iter().map(|id| icon_src_for(*id, icons)).collect();
        let body = self.panel.as_mut().map(|panel| &mut panel.body);
        if let (Some(Body::Games(tiles)), Some(scene)) = (body, cx.scene()) {
            for (tile, source) in tiles.iter_mut().zip(icons) {
                tile.show_icon(scene, source);
                tile.draw(scene, self.picked.contains(&tile.id), installed.contains(&tile.id));
            }
        }
    }

    // Fades the steps' frame in or out, taking no input while it is out.
    fn show_frame(&mut self, scene: &mut Scene, on: bool) {
        if self.framed == on {
            return;
        }
        self.framed = on;
        let hit = if on { Hit::Children } else { Hit::None };
        scene.set_input(self.frame, Input { hit, disabled: !on, ..Input::default() });
        scene.set_access(self.frame, Access { hidden: !on, ..Access::new(Role::Group, "") });
        if on {
            scene.animate_after(self.frame, &[(Property::Opacity, 1.0)], ENTER, Duration::from_millis(120));
        } else {
            scene.animate(self.frame, &[(Property::Opacity, 0.0)], fade(EXIT_MS));
        }
    }

    // Updates the panel's words in place, or sends the old panel out before the new view comes in.
    fn place(&mut self, cx: &mut Cx, view: Step, words: &StepWords) {
        match self.panel.as_mut() {
            Some(panel) if panel.view == view => {
                if panel.words != (words.title.clone(), words.blurb.clone()) {
                    panel.words = (words.title.clone(), words.blurb.clone());
                    if let Some(scene) = cx.scene().filter(|_| view.pill().is_some()) {
                        scene.set_content(panel.title, title_look(&words.title));
                        scene.set_access(panel.title, Access::new(Role::Heading(1), &words.title));
                        scene.set_content(panel.blurb, blurb_look(&words.blurb));
                    }
                }
            }
            Some(_) if self.leaving.is_some() => {}
            Some(_) => {
                if let Some(panel) = self.panel.take() {
                    let still = panel.view.pill().is_none() || view.pill().is_none();
                    let slide = if still { 0.0 } else { self.slide() };
                    if let Some(scene) = cx.scene() {
                        scene.set_input(panel.node, Input { hit: Hit::None, ..Input::default() });
                        scene.animate(panel.node, &[(Property::Opacity, 0.0)], fade(EXIT_MS));
                        scene.animate(panel.node, &[(Property::OffsetX, -slide)], tween(Property::OffsetX, EXIT_MS));
                    }
                    let timer = cx.timer(Duration::from_millis(u64::from(EXIT_MS)));
                    self.leaving = Some((timer, panel.node, panel.body));
                }
            }
            None if self.leaving.is_some() => {}
            None => self.plant_panel(cx, view, words, true),
        }
    }

    // Returns how far a step slides by its direction, not at all under reduced motion.
    fn slide(&self) -> f32 {
        if kit_motion::reduced() {
            0.0
        } else {
            self.flow.dir * STEP_SLIDE
        }
    }

    // Builds the panel for a view, a page of its own or a step inside the frame, moving it in when asked.
    fn plant_panel(&mut self, cx: &mut Cx, view: Step, words: &StepWords, eased: bool) {
        let planted = if view.pill().is_some() {
            self.plant_step(cx, view, words, eased)
        } else {
            self.plant_page(cx, view, words, eased)
        };
        let Some((node, title, blurb, body)) = planted else {
            return;
        };
        if let Some(scene) = cx.scene() {
            scene.set_access(title, Access::new(Role::Heading(1), &words.title));
            let dialog = Access { modal: true, labelled_by: Some(title), ..Access::new(Role::Dialog, "") };
            scene.set_access(self.node, dialog);
        }
        self.panel = Some(Panel { view, node, title, blurb, words: (words.title.clone(), words.blurb.clone()), body });
    }

    // Builds the welcome or the last page: the app icon, the big title and line, the picked games and the buttons.
    fn plant_page(&self, cx: &mut Cx, view: Step, words: &StepWords, eased: bool) -> Option<Planted> {
        let welcome = view == Step::Welcome;
        let icons: Vec<Option<Source>> = if welcome {
            Vec::new()
        } else {
            let chosen = self.chosen();
            chosen.into_iter().map(|id| icon_src_for(id, &cx.stores.customization.game_icons)).collect()
        };
        let scene = cx.scene()?;
        let shades = if welcome { [0.95, 0.86] } else { [0.74, 0.6] };
        let stops = vec![(0.0, night(shades[0])), (0.45, night(shades[1])), (1.0, night(0.0))];
        let fill = Fill::Radial { at: (0.5, 0.5), size: (0.48, 0.62), stops };
        let node = scene.add(self.pages, Content::Box(BoxLook { fill, ..BoxLook::default() }));
        let centred = Style { align: Align::Center, justify: Align::Center, ..filled() };
        scene.set_style(node, Style { direction: Direction::Column, padding: Edges::all(24.0), ..centred });
        let mark = scene.add(node, Self::mark());
        scene.set_style(mark, square_style(76.0));
        let look = wrapped(&words.title, 44.0, 600, white(1.0), 1.15);
        let font = crate::views::display(44.0, 600);
        let title = text(scene, node, TextLook { font, centered: true, tracking_em: -0.025, ..look });
        scene.set_style(title, Style { margin: above(22.0), shrink: 0.0, ..flow() });
        let look = TextLook { centered: true, ..wrapped(&words.blurb, 15.0, 400, white(0.7), 1.55) };
        let blurb = text(scene, node, look);
        let measure = (Dim::Px(430.0), Dim::Auto);
        scene.set_style(blurb, Style { margin: above(12.0), max: measure, shrink: 0.0, ..flow() });
        let mut games = Vec::new();
        if !welcome {
            let shelf = row(scene, node, 10.0);
            let wide = (Dim::Px(450.0), Dim::Auto);
            let spread = Style { wrap: true, justify: Align::Center, gap: (10.0, 10.0), max: wide, ..flow() };
            scene.set_style(shelf, Style { margin: above(28.0), shrink: 0.0, ..spread });
            games = icons.into_iter().map(|icon| square(scene, shelf, icon, 40.0, RADIUS_UI)).collect();
        }
        let buttons = row(scene, node, 10.0);
        let below = Style { align: Align::Center, gap: (10.0, 0.0), margin: above(30.0), shrink: 0.0, ..flow() };
        scene.set_style(buttons, below);
        let mut primary = SetupButton::plant(scene, buttons, Kind::Primary, true);
        primary.set(scene, &words.primary, false, false, true);
        let defaults = welcome.then(|| {
            let mut ghost = SetupButton::plant(scene, buttons, Kind::Ghost, true);
            ghost.set(scene, &t("setup.welcome.defaults"), false, false, true);
            ghost
        });
        if eased {
            pop(scene, mark, 260);
            rise(scene, title, LIFT, STAGGER_MS * 4);
            rise(scene, blurb, LIFT, STAGGER_MS * 5);
            rise(scene, buttons, LIFT, STAGGER_MS * 5);
            for (at, icon) in games.iter().enumerate() {
                pop(scene, *icon, 330 + STAGGER_MS * at as u64);
            }
        }
        Some((node, title, blurb, Body::Page(Page { primary, defaults })))
    }

    // Returns the launcher's own icon at its natural shape.
    fn mark() -> Content {
        match assets::source(APP_ICON) {
            Some(source) => Content::Image(ImageLook { fit: Fit::Contain, ..ImageLook::of(source) }),
            None => Content::Box(plate(white(0.06), None, RADIUS_UI)),
        }
    }

    // Builds a step inside the frame: its title and line, then its body in a viewport that scrolls when short.
    fn plant_step(&self, cx: &mut Cx, view: Step, words: &StepWords, eased: bool) -> Option<Planted> {
        let scene = cx.scene()?;
        let node = scene.add(self.stage, Content::Group);
        let filling = Style { direction: Direction::Column, grow: 1.0, min: (Dim::Auto, Dim::Px(0.0)), ..flow() };
        scene.set_style(node, Style { basis: Dim::Px(0.0), ..filling.clone() });
        let title = scene.add(node, title_look(&words.title));
        let centred = Style { align_self: Some(Align::Center), shrink: 0.0, ..flow() };
        scene.set_style(title, Style { margin: above(16.0), ..centred.clone() });
        let blurb = scene.add(node, blurb_look(&words.blurb));
        scene.set_style(blurb, Style { margin: above(5.0), ..centred });
        let scroll = scene.add(node, Content::Scroll(BODY_SCROLL));
        let around = Edges { top: Dim::Px(BODY_TOP), bottom: Dim::Px(BODY_BOTTOM), ..Edges::all(Dim::Px(0.0)) };
        scene.set_style(scroll, Style { margin: around, basis: Dim::Px(0.0), ..filling });
        let mut items = vec![(title, 0), (blurb, 0)];
        let body = self.plant_body(cx, scroll, view, &mut items)?;
        if let Some(scene) = cx.scene().filter(|_| eased) {
            let slide = self.slide();
            scene.set(node, Property::OffsetX, slide);
            scene.animate(node, &[(Property::OffsetX, 0.0)], ENTER);
            for (item, after) in items {
                rise(scene, item, if view == Step::Games { LIFT } else { 10.0 }, after);
            }
        }
        Some((node, title, blurb, body))
    }

    // Builds what a step shows under its title, adding the parts that come in one after another with their delays.
    fn plant_body(&self, cx: &mut Cx, parent: NodeId, view: Step, items: &mut Items) -> Option<Body> {
        let icons = &cx.stores.customization.game_icons;
        match view {
            Step::Welcome | Step::Done => None,
            Step::Games => {
                let icons: Vec<_> = GameId::BASE.iter().map(|id| icon_src_for(*id, icons)).collect();
                let height = tile_height(self.size.1);
                let scene = cx.scene()?;
                let grid = scene.add(parent, Content::Group);
                let columns = Columns::Count(GAME_COLUMNS as u16);
                let style = Style { display: Display::Grid, columns, gap: (TILE_GAP, TILE_GAP), shrink: 0.0, ..flow() };
                let middle = Edges { top: Dim::Auto, bottom: Dim::Auto, ..Edges::all(Dim::Px(0.0)) };
                scene.set_style(grid, Style { margin: middle, ..style });
                let mut tiles = Vec::new();
                for (at, (id, icon)) in GameId::BASE.into_iter().zip(icons).enumerate() {
                    let tile = GameTile::plant(scene, grid, id, icon, height);
                    items.push((tile.node, STAGGER_MS * (at % GAME_COLUMNS + at / GAME_COLUMNS) as u64));
                    tiles.push(tile);
                }
                Some(Body::Games(tiles))
            }
            Step::Play => {
                let lead = self.picked.last().copied().unwrap_or(GameId::BASE[0]);
                let lead = (game(lead).name, icon_src_for(lead, icons));
                let body = PlayBody::plant(cx, parent, items, &self.flow, lead, compact(self.size.0))?;
                Some(Body::Play(Box::new(body)))
            }
        }
    }

    // Rebuilds the panel without animation, for a new language or a window that crossed the compact width.
    fn replant(&mut self, cx: &mut Cx) {
        if self.leaving.is_some() {
            return;
        }
        if let Some(panel) = self.panel.take() {
            panel.body.remove(cx);
            cx.drop_node(panel.node);
        }
        self.pills.at = None;
        let (view, words) = (self.flow.step, words(self.flow.step));
        self.plant_panel(cx, view, &words, false);
        self.refresh(cx);
    }

    // Fits the frame's padding and the game tiles to the current window size.
    fn restyle(&mut self, cx: &mut Cx) {
        let (width, height) = self.size;
        let Some(scene) = cx.scene() else {
            return;
        };
        let (side, bottom) = if compact(width) { (32.0, 16.0) } else { ((width / 2.0 - 592.0).max(48.0), 20.0) };
        let padding = Edges { top: FRAME_TOP, right: side, bottom, left: side };
        scene.set_style(self.frame, Style { direction: Direction::Column, padding, ..filled() });
        if let Some(Body::Games(tiles)) = self.panel.as_ref().map(|panel| &panel.body) {
            for tile in tiles {
                scene.set_style(tile.node, tile_style(tile_height(height)));
            }
        }
    }
}

// ------------ The Measures ------------
// What the frame takes from the window's height, which leaves the rest to the step, and the width under which the
// overlay's preview is drawn smaller.

const FRAME_TOP: f32 = 26.0;
const BODY_TOP: f32 = 22.0;
const BODY_BOTTOM: f32 = 18.0;
const FRAME_USED: f32 = 207.0;
const COMPACT: f32 = 1100.0;
const GAME_COLUMNS: usize = 4;
const TILE_GAP: f32 = 8.0;

type Items = Vec<(NodeId, u64)>;
type Planted = (NodeId, NodeId, NodeId, Body);

// Tells whether the window is narrow enough for the smaller padding and preview.
fn compact(width: f32) -> bool {
    width <= COMPACT
}

// Returns the height of a game tile that fits every row in the window, between 48 and 64 px.
fn tile_height(window: f32) -> f32 {
    let rows = GameId::BASE.len().div_ceil(GAME_COLUMNS) as f32;
    ((window - FRAME_USED - (rows - 1.0) * TILE_GAP) / rows).clamp(48.0, 64.0)
}

// ------------ The Flow ------------
// The welcome, the games, what runs while you play, then the last page. Back walks the same way.

const STEPS: usize = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Welcome,
    Games,
    Play,
    Done,
}

impl Step {
    // Returns which progress pill the step lights, or nothing for the pages without the frame.
    fn pill(self) -> Option<usize> {
        match self {
            Step::Welcome | Step::Done => None,
            Step::Games => Some(0),
            Step::Play => Some(1),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Flow {
    step: Step,
    dir: f32,
    overlay: bool,
    discord: bool,
}

impl Default for Flow {
    // Starts the flow on the welcome with the overlay off and Discord on.
    fn default() -> Flow {
        Flow { step: Step::Welcome, dir: 1.0, overlay: false, discord: true }
    }
}

impl Flow {
    // Moves forward a step, ending on the last page.
    fn next(&mut self) {
        self.dir = 1.0;
        self.step = match self.step {
            Step::Welcome => Step::Games,
            Step::Games => Step::Play,
            Step::Play | Step::Done => Step::Done,
        };
    }

    // Moves back a step, as far as the welcome.
    fn back(&mut self) {
        self.dir = -1.0;
        self.step = match self.step {
            Step::Welcome | Step::Games => Step::Welcome,
            Step::Play | Step::Done => Step::Games,
        };
    }
}

// ------------ What Each Step Says ------------
// The title, the line under it and the primary button.

#[derive(Clone, Debug, PartialEq)]
struct StepWords {
    title: String,
    blurb: String,
    primary: String,
}

// Returns the footer's line for how many games are picked.
fn picked_words(picked: usize) -> String {
    if picked > 0 {
        tv("setup.games.picked", &[("count", Arg::Number(picked as f64))])
    } else {
        t("setup.games.nothingPicked")
    }
}

// Returns the title, line and primary button for a step.
fn words(step: Step) -> StepWords {
    let (title, blurb, primary) = match step {
        Step::Welcome => ("setup.welcome.title", "setup.welcome.text", "setup.welcome.start"),
        Step::Games => ("setup.games.title", "setup.games.text", "common.continue"),
        Step::Play => ("setup.play.title", "setup.play.text", "setup.done.finish"),
        Step::Done => ("setup.done.title", "setup.done.text", "setup.done.open"),
    };
    StepWords { title: t(title), blurb: t(blurb), primary: t(primary) }
}

// ------------ Pages And Steps ------------
// What a view holds under its title, what a press in it means, and the glass card and switch row the steps share.

#[derive(Clone, Debug, PartialEq, Eq)]
enum StepOut {
    Took,
    Next,
    Defaults,
    Open,
    Pick(GameId),
    Overlay(bool),
    Discord(bool),
}

struct Page {
    primary: SetupButton,
    defaults: Option<SetupButton>,
}

enum Body {
    Page(Page),
    Games(Vec<GameTile>),
    Play(Box<PlayBody>),
}

impl Body {
    // Returns what a press inside the body means, if anything.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<StepOut> {
        match self {
            Body::Page(page) => {
                if page.primary.event(cx, event) {
                    return Some(if page.defaults.is_some() { StepOut::Next } else { StepOut::Open });
                }
                let ghost = page.defaults.as_mut()?;
                ghost.event(cx, event).then_some(StepOut::Defaults)
            }
            Body::Games(tiles) => tiles.iter_mut().find_map(|tile| tile.event(cx, event)),
            Body::Play(body) => body.event(cx, event),
        }
    }

    // Stops what the body keeps moving and removes the parts that need it.
    fn remove(self, cx: &mut Cx) {
        match self {
            Body::Play(mut body) => body.activity.stop(cx),
            _ => {}
        }
    }
}

// Returns the look of the glass cards that sit over the picture.
fn card_look() -> Content {
    let glass = crate::views::glass(Recipe::Panel);
    let border = Some(hairline(white(0.08)));
    Content::Glass(GlassLook { tint: GLASS_STRONG, border, radius: Corners::all(RADIUS_UI), ..glass })
}

// Returns the look of the solid little panels drawn inside the previews.
fn preview_look() -> Content {
    let look = plate(PREVIEW, Some((GLASS_BORDER, false)), RADIUS_CARD);
    Content::Box(BoxLook { shadows: JOB_CARD.to_vec(), ..look })
}

struct SetupToggle {
    row: NodeId,
    toggle: Toggle,
    words: String,
    checked: bool,
}

impl SetupToggle {
    // Adds a switch row with its icon, label and hint, ruled off from what is above it when asked.
    fn plant(
        cx: &mut Cx,
        parent: NodeId,
        icon: Option<&'static [&'static str]>,
        (words, hint): (String, String),
        checked: bool,
        ruled: bool,
    ) -> Option<SetupToggle> {
        let scene = cx.scene()?;
        let sides = Sides { top: true, right: false, bottom: false, left: false };
        let rule = Border { width: 1.0, color: white(0.08), sides, dashed: false };
        let look = BoxLook { border: ruled.then_some(rule), ..BoxLook::default() };
        let line = scene.add(parent, Content::Box(look));
        let least = (Dim::Auto, Dim::Px(if icon.is_some() { 88.0 } else { 0.0 }));
        let style = Style { align: Align::Center, gap: (14.0, 0.0), padding: pad(16.0, 14.0), min: least, ..flow() };
        scene.set_style(line, Style { shrink: 0.0, ..style });
        scene.set_input(line, Input { hit: Hit::Box, cursor: Cursor::Pointer, ..Input::default() });
        if let Some(shape) = icon {
            let tile = scene.add(line, Content::Box(plate(white(0.07), None, RADIUS_TILE)));
            scene.set_style(tile, square_style(32.0));
            plant_icon(scene, tile, Icon { shape, size: 16.0, spin: false }, white(0.7));
        }
        let lines = column(scene, line, 2.0);
        let least = (Dim::Px(0.0), Dim::Auto);
        let filling = Style { grow: 1.0, basis: Dim::Px(0.0), min: least, ..flow() };
        scene.set_style(lines, Style { direction: Direction::Column, gap: (0.0, 2.0), ..filling });
        text(scene, lines, wrapped(&words, 14.0, 500, white(1.0), 1.5));
        text(scene, lines, wrapped(&hint, 12.5, 400, white(0.55), 1.5));
        let props = ToggleProps { checked, aria: Some(words.clone()), ..ToggleProps::default() };
        let toggle = Toggle::plant(cx, line, props);
        Some(SetupToggle { row: line, toggle, words, checked })
    }

    // Flips the switch and returns its new state when it or anywhere on its row is pressed.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<bool> {
        let on = self.toggle.event(cx, event).or_else(|| {
            let pressed = matches!(event, Event::Click { node, .. } if *node == self.row);
            pressed.then_some(!self.checked)
        })?;
        self.checked = on;
        let aria = Some(self.words.clone());
        self.toggle.set(cx, ToggleProps { checked: on, aria, ..ToggleProps::default() });
        Some(on)
    }
}

// ------------ The Games Step ------------
// A flat glass card per game, three to a row: its icon (softer while off, the stock one if a custom one fails), its
// name and whether it is installed. A picked card takes a plain tint, a brighter hairline and a check.

const INSTALLED: Color = Color { r: 94, g: 233, b: 181, a: 1.0 };
const RESTING: f32 = 0.7;

struct GameTile {
    id: GameId,
    node: NodeId,
    edge: NodeId,
    tint: NodeId,
    icon: NodeId,
    pictured: Option<Source>,
    failed: Option<Source>,
    name: NodeId,
    installed: NodeId,
    check: NodeId,
    drawn: Option<(bool, bool)>,
}

// Returns a game card's style at the given height.
fn tile_style(height: f32) -> Style {
    let padding = Edges { left: 13.0, right: 16.0, ..Edges::all(0.0) };
    let size = (Dim::Auto, Dim::Px(height));
    let least = (Dim::Px(0.0), Dim::Auto);
    Style { align: Align::Center, gap: (12.0, 0.0), padding, size, min: least, shrink: 0.0, ..flow() }
}

// Returns the plain tint and hairline a picked game card takes.
fn picked_look() -> BoxLook {
    plate(Color { a: 0.18, ..ACCENT_B }, Some((Color { a: 0.45, ..ACCENT_B }, false)), RADIUS_UI)
}

impl GameTile {
    // Adds a game card with its hidden hover edge, tint and check, its icon and its words.
    fn plant(scene: &mut Scene, grid: NodeId, id: GameId, source: Option<Source>, height: f32) -> GameTile {
        let node = scene.add(grid, card_look());
        scene.set_style(node, tile_style(height));
        scene.set_input(node, pressable(Focus::Stop, false));
        let plain = BoxLook::default();
        scene.set_states(node, lit(&plain, plain.clone(), Some(0.98)));
        let mut layer = |look: BoxLook| {
            let layer = scene.add(node, Content::Box(look));
            scene.set_style(layer, filled());
            scene.set_input(layer, Input { hit: Hit::None, ..Input::default() });
            scene.set(layer, Property::Opacity, 0.0);
            layer
        };
        let edge = layer(plate(CLEAR, Some((white(0.13), false)), RADIUS_UI));
        let tint = layer(picked_look());
        let icon = square(scene, node, source.clone(), 38.0, RADIUS_UI);
        let lines = column(scene, node, 0.0);
        let least = (Dim::Px(0.0), Dim::Auto);
        let filling = Style { grow: 1.0, basis: Dim::Px(0.0), min: least, ..flow() };
        scene.set_style(lines, Style { direction: Direction::Column, ..filling });
        let shown = trimmed(game(id).name, 13.0, 500, white(1.0));
        let name = text(scene, lines, TextLook { line_height: LineHeight::Times(1.385), ..shown });
        let have = trimmed(&t("setup.games.installed"), 11.0, 400, INSTALLED);
        let installed = text(scene, lines, TextLook { line_height: LineHeight::Times(1.364), ..have });
        let look = PathLook { stroke: Some((2.4, white(1.0))), ..glyph(CHECK, white(1.0)) };
        let check = scene.add(node, Content::Path(look));
        scene.set_style(check, square_style(17.0));
        scene.set(check, Property::Scale, 0.0);
        let (pictured, failed) = (source, None);
        GameTile { id, node, edge, tint, icon, pictured, failed, name, installed, check, drawn: None }
    }

    // Shows the wanted icon, falling back to the stock one when that custom icon failed.
    fn show_icon(&mut self, scene: &mut Scene, wanted: Option<Source>) {
        let wanted = match wanted {
            Some(source) if Some(&source) == self.failed.as_ref() => icon_fallback(self.id),
            other => other,
        };
        if wanted == self.pictured {
            return;
        }
        if self.pictured.is_some() && wanted.is_some() {
            scene.set_content(self.icon, picture(wanted.clone(), RADIUS_UI));
        } else {
            scene.remove(self.icon);
            self.icon = scene.insert(self.node, 2, picture(wanted.clone(), RADIUS_UI));
            scene.set_style(self.icon, square_style(38.0));
            let on = self.drawn.is_some_and(|(on, _)| on);
            scene.set(self.icon, Property::Opacity, if on { 1.0 } else { RESTING });
        }
        self.pictured = wanted;
    }

    // Draws the card as picked or not and shows the installed line, skipping when unchanged.
    fn draw(&mut self, scene: &mut Scene, on: bool, installed: bool) {
        if self.drawn == Some((on, installed)) {
            return;
        }
        scene.set_access(self.node, Access { checked: Some(on), ..Access::new(Role::Button, game(self.id).name) });
        let display = if installed { Display::Flex } else { Display::None };
        scene.set_style(self.installed, Style { display, min: (Dim::Px(0.0), Dim::Auto), ..flow() });
        let ease = if self.drawn.is_some() { css(HOVER_MS) } else { Motion::Instant };
        let (tint, words, check) = if on { (1.0, 1.0, 1.0) } else { (0.0, RESTING, 0.0) };
        scene.animate(self.tint, &[(Property::Opacity, tint)], ease);
        for part in [self.icon, self.name] {
            scene.animate(part, &[(Property::Opacity, words)], ease);
        }
        let grow = if on && self.drawn.is_some() { Motion::Spring(SPRING_JELLY) } else { ease };
        scene.animate(self.check, &[(Property::Scale, check)], grow);
        self.drawn = Some((on, installed));
    }

    // Lights the hairline on hover, drops a custom icon that failed and reports a press.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<StepOut> {
        match event {
            Event::Hover { node, on } if *node == self.node => {
                let lit = if *on { 1.0 } else { 0.0 };
                cx.scene()?.animate(self.edge, &[(Property::Opacity, lit)], css(HOVER_MS));
                None
            }
            Event::Image { node, ok: false } if *node == self.icon => {
                self.failed = self.pictured.clone();
                let wanted = self.pictured.clone();
                self.show_icon(cx.scene()?, wanted);
                Some(StepOut::Took)
            }
            _ => activated(cx, self.node, event).then_some(StepOut::Pick(self.id)),
        }
    }
}

// ------------ While You Play ------------
// Two cards side by side, each a live preview over its switch. The overlay's panels drop out and back as its keys are
// pressed; Discord's activity folds away while it is off. The game shown is the last one picked.

const PREVIEW: Color = Color { r: 18, g: 18, b: 22, a: 0.9 };
const KEY: Color = Color { r: 26, g: 26, b: 32, a: 1.0 };
const DISCORD_GREEN: Color = Color { r: 67, g: 181, b: 129, a: 1.0 };
const DISCORD_RING: Color = Color { r: 18, g: 18, b: 22, a: 1.0 };
const DROP: f32 = 12.0;
const DROP_MS: u32 = 240;
const SWITCH_MS: u32 = 220;
const KEY_TRAVEL: f32 = 4.0;
const KEY_MS: u32 = 160;
const FIRST_BEAT_MS: u64 = 4640;
const BEATS_MS: [u64; 4] = [320, 960, 320, 6400];

struct PlayBody {
    overlay: SetupToggle,
    drops: [NodeId; 2],
    keys: Vec<NodeId>,
    caps: NodeId,
    beat: (u32, usize),
    discord: SetupToggle,
    activity: Fold,
}

// Adds one of the two cards with the area its preview is centred in, returning both.
fn feature(scene: &mut Scene, parent: NodeId, compact: bool) -> (NodeId, NodeId) {
    let card = scene.add(parent, card_look());
    let least = (Dim::Px(0.0), Dim::Px(0.0));
    let filling = Style { direction: Direction::Column, grow: 1.0, basis: Dim::Px(0.0), min: least, ..flow() };
    scene.set_style(card, filling.clone());
    let radius = Corners { tl: RADIUS_UI, tr: RADIUS_UI, ..Corners::default() };
    let show = scene.add(card, Content::Box(BoxLook { radius, ..plate(black(0.12), None, 0.0) }));
    let padding = if compact { Edges::all(16.0) } else { pad(28.0, 24.0) };
    scene.set_style(show, Style { align: Align::Center, justify: Align::Center, padding, ..filling });
    scene.set_access(show, Access { hidden: true, ..Access::new(Role::Group, "") });
    (card, show)
}

// Adds a small keycap as the overlay's own rows draw their shortcuts.
fn key_cap(scene: &mut Scene, parent: NodeId, words: &str) {
    let cap = scene.add(parent, Content::Box(plate(white(0.08), Some((white(0.15), false)), RADIUS_SMALL)));
    let size = (Dim::Auto, Dim::Px(22.0));
    let centred = Style { align: Align::Center, justify: Align::Center, padding: pad(6.0, 0.0), size, ..flow() };
    scene.set_style(cap, Style { min: (Dim::Px(22.0), Dim::Auto), shrink: 0.0, ..centred });
    text(scene, cap, label(words, crate::views::sans(11.0, 500), white(0.85)));
}

// Adds a big key standing on its own shade and returns the part that moves when it is pressed.
fn big_key(scene: &mut Scene, parent: NodeId, words: &str, compact: bool) -> NodeId {
    let (side, across, size) = if compact { (46.0, 12.0, 15.0) } else { (58.0, 16.0, 18.0) };
    let well = scene.add(parent, Content::Group);
    scene.set_style(well, Style { shrink: 0.0, ..flow() });
    let shade = scene.add(well, Content::Box(plate(black(0.55), None, 13.0)));
    let inset = Edges { top: Dim::Px(5.0), bottom: Dim::Px(-5.0), ..Edges::all(Dim::Px(0.0)) };
    scene.set_style(shade, Style { inset, ..filled() });
    let key = scene.add(well, Content::Box(plate(KEY, Some((white(0.2), false)), 13.0)));
    let centred = Style { align: Align::Center, justify: Align::Center, padding: pad(across, 0.0), ..flow() };
    scene.set_style(key, Style { min: (Dim::Px(side), Dim::Auto), size: (Dim::Auto, Dim::Px(side)), ..centred });
    text(scene, key, label(words, crate::views::sans(size, 600), white(1.0)));
    key
}

impl PlayBody {
    // Builds both cards with their previews and switches, the overlay's preview playing only while it is on.
    fn plant(
        cx: &mut Cx,
        parent: NodeId,
        items: &mut Items,
        flow_now: &Flow,
        (name, icon): (&str, Option<Source>),
        compact: bool,
    ) -> Option<PlayBody> {
        let scene = cx.scene()?;
        let pair = scene.add(parent, Content::Group);
        let middle = Edges { top: Dim::Auto, bottom: Dim::Auto, ..Edges::all(Dim::Px(0.0)) };
        let tall = Style { grow: 1.0, max: (Dim::Auto, Dim::Px(460.0)), shrink: 0.0, ..flow() };
        scene.set_style(pair, Style { gap: (16.0, 0.0), margin: middle, ..tall });
        let (left, show) = feature(scene, pair, compact);
        let (drops, keys, caps) = Self::plant_overlay(scene, show, (name, icon), compact);
        let (right, show) = feature(scene, pair, compact);
        let activity = Self::plant_discord(scene, show, name);
        items.extend([(left, STAGGER_MS), (right, STAGGER_MS * 2)]);
        let words = (t("setup.play.overlay"), t("setup.play.overlayHint"));
        let overlay = SetupToggle::plant(cx, left, Some(LAYERS), words, flow_now.overlay, true)?;
        let words = (t("setup.play.discord"), t("setup.play.discordHint"));
        let discord = SetupToggle::plant(cx, right, Some(GAMEPAD_2), words, flow_now.discord, true)?;
        let mut body = PlayBody { overlay, drops, keys, caps, beat: (0, 0), discord, activity };
        body.activity.set_now(cx, flow_now.discord);
        body.show_overlay(cx, flow_now.overlay, false);
        Some(body)
    }

    // Adds the overlay's preview: its bar, its capture panel and the two keys that open it.
    fn plant_overlay(
        scene: &mut Scene,
        parent: NodeId,
        (name, icon): (&str, Option<Source>),
        compact: bool,
    ) -> ([NodeId; 2], Vec<NodeId>, NodeId) {
        let whole = column(scene, parent, 14.0);
        let size = (Dim::Pct(100.0), Dim::Auto);
        let stacked = Style { direction: Direction::Column, gap: (0.0, 14.0), size, ..flow() };
        scene.set_style(whole, Style { max: (Dim::Px(560.0), Dim::Auto), ..stacked });
        let bar = scene.add(whole, preview_look());
        let spread = Style { align: Align::Center, justify: Align::Between, gap: (14.0, 0.0), ..flow() };
        scene.set_style(bar, Style { padding: pad(12.0, 9.0), ..spread });
        let playing = row(scene, bar, 10.0);
        let least = (Dim::Px(0.0), Dim::Auto);
        scene.set_style(playing, Style { align: Align::Center, gap: (10.0, 0.0), min: least, ..flow() });
        square(scene, playing, icon, 30.0, RADIUS_UI);
        let lines = column(scene, playing, 0.0);
        text(scene, lines, TextLook { line_height: LEADING_TIGHT, ..trimmed(name, 13.0, 600, white(1.0)) });
        let session = tv("overlay.app.thisSession", &[("elapsed", Arg::Text("42m".to_string()))]);
        text(scene, lines, trimmed(&session, 11.5, 400, white(0.65)));
        if !compact {
            let tabs = scene.add(bar, Content::Box(plate(black(0.3), Some((white(0.08), false)), RADIUS_UI)));
            scene.set_style(tabs, Style { padding: Edges::all(4.0), shrink: 0.0, ..flow() });
            let names = [("overlay.app.capture", true), ("common.mods", false), ("common.settings", false)];
            for (key, on) in names {
                let (fill, ink) = if on { (white(0.12), white(1.0)) } else { (CLEAR, white(0.65)) };
                let tab = scene.add(tabs, Content::Box(plate(fill, None, RADIUS_SMALL)));
                scene.set_style(tab, Style { padding: pad(14.0, 4.0), ..flow() });
                text(scene, tab, label(&t(key), crate::views::sans(12.0, 500), ink));
            }
        }
        let below = row(scene, whole, 14.0);
        let capture = scene.add(below, preview_look());
        let padding = Edges { top: 13.0, right: 16.0, bottom: 10.0, left: 16.0 };
        let stacked = Style { direction: Direction::Column, padding, shrink: 0.0, ..flow() };
        scene.set_style(capture, Style { size: (Dim::Px(264.0), Dim::Auto), ..stacked });
        let head = text(scene, capture, label(&t("overlay.app.capture"), crate::views::sans(13.0, 600), white(1.0)));
        scene.set_style(head, Style { margin: Edges { bottom: Dim::Px(4.0), ..above(0.0) }, ..flow() });
        let actions = [
            (CAMERA, t("overlay.captures.takeScreenshot"), "S"),
            (CIRCLE_DOT, t("overlay.captures.startRecording"), "C"),
            (HISTORY, t("setup.play.replay"), "L"),
        ];
        for (shape, words, key) in actions {
            let line = row(scene, capture, 10.0);
            let size = (Dim::Auto, Dim::Px(38.0));
            scene.set_style(line, Style { align: Align::Center, gap: (6.0, 0.0), size, ..flow() });
            let icon = plant_icon(scene, line, Icon { shape, size: 16.0, spin: false }, white(0.7));
            let after = Edges { right: Dim::Px(4.0), ..above(0.0) };
            scene.set_style(icon, Style { margin: after, ..square_style(16.0) });
            let words = text(scene, line, trimmed(&words, 13.0, 500, white(1.0)));
            scene.set_style(words, Style { grow: 1.0, basis: Dim::Px(0.0), min: least, ..flow() });
            key_cap(scene, line, "Alt");
            key_cap(scene, line, key);
        }
        let caps = column(scene, below, 16.0);
        let stacked = Style { direction: Direction::Column, align: Align::Center, gap: (0.0, 16.0), ..flow() };
        scene.set_style(caps, Style { grow: 1.0, basis: Dim::Px(0.0), min: least, ..stacked });
        let pressed = row(scene, caps, 8.0);
        let keys = ["Alt", "P"].map(|words| big_key(scene, pressed, words, compact)).to_vec();
        let hint = wrapped(&t("setup.play.opensOverlay"), 12.0, 400, white(0.65), 1.5);
        text(scene, caps, TextLook { centered: true, ..hint });
        ([bar, capture], keys, caps)
    }

    // Adds Discord's profile card with the activity in a fold, returning the fold.
    fn plant_discord(scene: &mut Scene, parent: NodeId, name: &str) -> Fold {
        let card = scene.add(parent, preview_look());
        let size = (Dim::Px(300.0), Dim::Auto);
        let stacked = Style { direction: Direction::Column, padding: Edges::all(15.0), size, ..flow() };
        scene.set_style(card, Style { max: (Dim::Pct(100.0), Dim::Auto), ..stacked });
        let friend = row(scene, card, 12.0);
        let face = scene.add(friend, Content::Box(BoxLook { radius: pill(44.0), ..plate(white(0.1), None, 0.0) }));
        scene.set_style(face, square_style(44.0));
        plant_icon(scene, face, Icon { shape: USER_ROUND, size: 20.0, spin: false }, white(0.7));
        let ring = Border { width: 3.0, color: DISCORD_RING, sides: Sides::all(), dashed: false };
        let look = BoxLook { border: Some(ring), radius: pill(16.0), ..plate(DISCORD_GREEN, None, 0.0) };
        let online = scene.add(face, Content::Box(look));
        let inset = Edges { right: Dim::Px(-2.0), bottom: Dim::Px(-2.0), ..Edges::all(Dim::Auto) };
        let size = (Dim::Px(16.0), Dim::Px(16.0));
        scene.set_style(online, Style { position: Position::Absolute, inset, size, ..Style::default() });
        let lines = column(scene, friend, 0.0);
        text(scene, lines, label(&t("setup.play.you"), crate::views::sans(14.0, 600), white(1.0)));
        text(scene, lines, label(&t("setup.play.online"), crate::views::sans(12.0, 400), white(0.65)));
        let activity = Fold::plant(scene, card);
        let body = activity.body;
        let head = text(scene, body, label(&t("setup.play.playing"), crate::views::sans(11.0, 600), white(0.65)));
        scene.set_style(head, Style { margin: above(14.0), ..flow() });
        let playing = row(scene, body, 12.0);
        scene.set_style(playing, Style { align: Align::Center, gap: (12.0, 0.0), margin: above(8.0), ..flow() });
        square(scene, playing, assets::source(APP_ICON), 54.0, RADIUS_UI);
        let lines = column(scene, playing, 0.0);
        text(scene, lines, trimmed("Peebify Launcher", 12.5, 600, white(1.0)));
        text(scene, lines, trimmed(name, 11.5, 400, white(0.7)));
        text(scene, lines, trimmed("2h 14m played", 11.5, 400, white(0.6)));
        let link = scene.add(body, Content::Box(plate(white(0.07), None, RADIUS_SMALL)));
        let centred = Style { justify: Align::Center, padding: pad(0.0, 6.0), margin: above(11.0), ..flow() };
        scene.set_style(link, centred);
        text(scene, link, label("Get Peebify", crate::views::sans(11.5, 500), white(0.85)));
        activity
    }

    // Lights the overlay's preview and starts its loop, or dims it, lifts it away and stops the loop.
    fn show_overlay(&mut self, cx: &mut Cx, on: bool, eased: bool) {
        let timer = if on && !kit_motion::reduced() { cx.timer(Duration::from_millis(FIRST_BEAT_MS)) } else { 0 };
        self.beat = (timer, 0);
        let Some(scene) = cx.scene() else {
            return;
        };
        let motion = if eased { Motion::Timed(Timed { ms: SWITCH_MS, ..ENTER }) } else { Motion::Instant };
        let (lit, lift, caps) = if on { (1.0, 0.0, 1.0) } else { (0.3, -DROP, 0.35) };
        for drop in self.drops {
            scene.animate(drop, &[(Property::Opacity, lit), (Property::OffsetY, lift)], motion);
        }
        scene.animate(self.caps, &[(Property::Opacity, caps)], motion);
        for key in &self.keys {
            scene.animate(*key, &[(Property::OffsetY, 0.0)], motion);
        }
    }

    // Plays the loop's next beat: the keys go down, come up as the panels leave, go down again and bring them back.
    fn play(&mut self, cx: &mut Cx) {
        let (beat, ui) = (self.beat.1, &cx.stores.ui);
        if beat == 0 && (ui.power_save || ui.covered || ui.away) {
            self.beat = (cx.timer(Duration::from_millis(FIRST_BEAT_MS)), 0);
            return;
        }
        self.beat = (cx.timer(Duration::from_millis(BEATS_MS[beat])), (beat + 1) % BEATS_MS.len());
        let Some(scene) = cx.scene() else {
            return;
        };
        let (travel, ms) = if beat % 2 == 0 { (KEY_TRAVEL, KEY_MS) } else { (0.0, DROP_MS) };
        for key in &self.keys {
            scene.animate(*key, &[(Property::OffsetY, travel)], css(ms));
        }
        if beat % 2 == 1 {
            let to = if beat == 1 { [(Property::Opacity, 0.0), (Property::OffsetY, -DROP)] } else { AT_REST };
            for drop in self.drops {
                scene.animate(drop, &to, Timed { ms: DROP_MS, ..ENTER });
            }
        }
    }

    // Follows the switches, the overlay's loop and the activity's fold.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<StepOut> {
        self.activity.event(cx, event);
        if matches!(event, Event::Timer(id) if *id == self.beat.0) {
            self.play(cx);
            return Some(StepOut::Took);
        }
        if let Some(on) = self.overlay.event(cx, event) {
            self.show_overlay(cx, on, true);
            return Some(StepOut::Overlay(on));
        }
        let on = self.discord.event(cx, event)?;
        self.activity.go(cx, on);
        Some(StepOut::Discord(on))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // ------------ First Run Setup Tests ------------
    // The flow and the way back, what each step says, the pills, and how the game cards fit.

    #[test]
    fn the_screen_redraws_for_the_games_and_the_window_controls() {
        let reads = first_run_reads();
        assert!(reads.meets(Changed::GAMES) && reads.meets(Changed::CUSTOMIZATION));
        assert!(reads.meets(Changed::NOTIFICATIONS) && reads.meets(Changed::LANGUAGE));
    }

    #[test]
    fn the_flow_walks_from_the_welcome_to_the_last_page_and_back() {
        let mut flow = Flow::default();
        assert!(flow.step == Step::Welcome && !flow.overlay && flow.discord);
        for step in [Step::Games, Step::Play, Step::Done, Step::Done] {
            flow.next();
            assert_eq!((flow.step, flow.dir), (step, 1.0));
        }
        flow.step = Step::Play;
        for step in [Step::Games, Step::Welcome, Step::Welcome] {
            flow.back();
            assert_eq!((flow.step, flow.dir), (step, -1.0));
        }
    }

    #[test]
    fn the_pills_follow_the_steps_and_the_pages_have_none() {
        assert_eq!([Step::Games, Step::Play].map(Step::pill), [Some(0), Some(STEPS - 1)]);
        assert!(Step::Welcome.pill().is_none() && Step::Done.pill().is_none());
        assert_eq!([0, 1, 2].map(|at| pill_opacity(at, 1)), [0.6, 1.0, 0.2]);
    }

    #[test]
    fn each_step_says_what_its_button_does() {
        assert_eq!(words(Step::Games).primary, t("common.continue"));
        assert_eq!(words(Step::Play).primary, t("setup.done.finish"));
        assert_eq!(words(Step::Done).primary, t("setup.done.open"));
        assert_eq!(picked_words(0), t("setup.games.nothingPicked"));
        assert_eq!(picked_words(2), tv("setup.games.picked", &[("count", Arg::Number(2.0))]));
    }

    #[test]
    fn the_game_cards_shrink_to_fit_every_row_in_the_smallest_window() {
        assert_eq!(tile_height(720.0), 64.0);
        let short = tile_height(crate::views::MIN_SIZE.1);
        let rows = GameId::BASE.len().div_ceil(GAME_COLUMNS) as f32;
        assert!(short >= 48.0 && FRAME_USED + rows * short + (rows - 1.0) * TILE_GAP <= crate::views::MIN_SIZE.1);
        assert_eq!(tile_height(400.0), 48.0);
        assert!(compact(crate::views::MIN_SIZE.0) && !compact(1280.0));
    }

    #[test]
    fn a_picked_game_card_takes_a_plain_tint_and_the_accent_hairline() {
        let look = picked_look();
        assert_eq!(look.fill, Fill::Solid(Color { a: 0.18, ..ACCENT_B }));
        assert_eq!(look.border.map(|border| border.color), Some(Color { a: 0.45, ..ACCENT_B }));
    }

    #[test]
    fn the_wall_shows_nine_different_games_that_ship_a_wallpaper() {
        let mut shown: Vec<GameId> = POSTERS.iter().map(|(id, _)| *id).collect();
        assert!(shown.iter().all(|id| assets::source(game(*id).wallpaper_static).is_some()));
        shown.dedup();
        assert_eq!(shown.len(), 9);
        assert!(assets::source(PICTURE).is_some() && assets::source(APP_ICON).is_some());
    }
}
