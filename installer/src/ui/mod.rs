// ------------ Setup Window Kit ------------
// The shared look of the setup windows on Peebify's own toolkit: colours, fonts, motion, the window and its run,
// the backdrop, titlebar, rail and widgets. The install wizard, uninstall window and update splash build on it.

mod progress;
pub mod splash;
pub mod uninstall;
pub mod wizard;

use std::borrow::Cow;
use std::collections::HashMap;
use std::mem::Discriminant;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use peebify_ui::event::{Access, Cursor, Event, Focus, Hit, Input, Key, Role};
use peebify_ui::focus::{self, Ring};
use peebify_ui::frame::{self, FixedSpec};
use peebify_ui::image::{Fit, ImageLook, Source};
use peebify_ui::look::{Border, BoxLook, Clip, Content, Corners, Fill, Shadow, Sides};
use peebify_ui::motion::Timed;
use peebify_ui::path::{PathLook, Shape};
use peebify_ui::runs::Trim;
use peebify_ui::scene::{NodeId, Property, Scene};
use peebify_ui::scroll::{Axis, Bar, ScrollLook};
use peebify_ui::stage::Stage;
use peebify_ui::surface::{self, WindowEvent};
use peebify_ui::text::{Font, LineHeight, TextLook};
use peebify_ui::thread::{Delay, Poster, Ui};
use peebify_ui::window::{self, WindowId};
use peebify_ui::{pacer, Color, Px, Rect};

pub use progress::{
    bar_fraction, failure_actions, failure_page, forward, friendly_error, next_event, open_log_folder, progress_block,
    progress_block_height, spawn_engine, warnings_card, Copied, Failure, Pacer,
};

// ------------ Motion ------------
// Easing curves and tweens for state changes (stepper, badge, mood). Screens and text appear instantly. With
// Windows animations turned off, every tween becomes a short fade with no movement.
pub mod motion {
    #[derive(Clone, Copy, PartialEq, Debug)]
    pub enum Curve {
        Linear,
        Ease,
        Out,
        Spring,
        InOut,
        Sine,
    }

    // Returns the height of a cubic bezier easing curve at the given point along it.
    fn bezier(x1: f32, y1: f32, x2: f32, y2: f32, x: f32) -> f32 {
        let sample = |a1: f32, a2: f32, t: f32| {
            let u = 1.0 - t;
            3.0 * u * u * t * a1 + 3.0 * u * t * t * a2 + t * t * t
        };
        let (mut lo, mut hi) = (0.0_f32, 1.0_f32);
        let mut t = x;
        for _ in 0..24 {
            let guess = sample(x1, x2, t);
            if (guess - x).abs() < 1e-5 {
                break;
            }
            if guess < x {
                lo = t;
            } else {
                hi = t;
            }
            t = (lo + hi) / 2.0;
        }
        sample(y1, y2, t)
    }

    impl Curve {
        // Returns how far along this curve is at a given fraction of its time, clamped to the ends.
        pub fn at(self, t: f32) -> f32 {
            let t = t.clamp(0.0, 1.0);
            if t <= 0.0 || t >= 1.0 {
                return t;
            }
            match self {
                Curve::Linear => t,
                Curve::Ease => bezier(0.25, 0.1, 0.25, 1.0, t),
                Curve::Out => bezier(0.22, 1.0, 0.36, 1.0, t),
                Curve::Spring => bezier(0.34, 1.56, 0.64, 1.0, t),
                Curve::InOut => bezier(0.65, 0.0, 0.35, 1.0, t),
                Curve::Sine => bezier(0.42, 0.0, 0.58, 1.0, t),
            }
        }
    }

    // Tells whether Windows animations are turned off, checked once per run.
    pub fn reduced() -> bool {
        static REDUCED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *REDUCED.get_or_init(|| !crate::win::animations_enabled())
    }

    #[derive(Clone, Copy, PartialEq, Debug)]
    pub struct Spec {
        pub secs: f32,
        pub delay: f32,
        pub curve: Curve,
        pub steady: bool,
    }

    impl Spec {
        // Builds a tween timing from its length in milliseconds and its curve, with no delay.
        pub const fn new(ms: u32, curve: Curve) -> Self {
            Self { secs: ms as f32 / 1000.0, delay: 0.0, curve, steady: false }
        }

        // Builds a linear hover or press timing that keeps its length when Windows animations are off.
        pub const fn plain(ms: u32) -> Self {
            Self { steady: true, ..Self::new(ms, Curve::Linear) }
        }

        // Returns the same timing started after the given delay in milliseconds.
        pub const fn after(self, ms: u32) -> Self {
            Self { delay: ms as f32 / 1000.0, ..self }
        }

        // Returns the timing to use, a short linear fade when Windows animations are off.
        fn effective(self, reduced: bool) -> Self {
            if reduced && self.secs > 0.0 && !self.steady {
                Self::new(160, Curve::Linear)
            } else {
                self
            }
        }

        // Returns the eased progress after the given seconds, zero during the delay.
        pub fn at(self, elapsed: f32, reduced: bool) -> f32 {
            let spec = self.effective(reduced);
            if elapsed < spec.delay {
                return 0.0;
            }
            if spec.secs <= 0.0 {
                return 1.0;
            }
            spec.curve.at((elapsed - spec.delay) / spec.secs)
        }

        // Returns how long the tween runs in seconds, delay included.
        pub fn total(self, reduced: bool) -> f32 {
            let spec = self.effective(reduced);
            spec.delay + spec.secs
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq)]
    pub struct Tween {
        from: f32,
        to: f32,
        start: f64,
        spec: Spec,
    }

    impl Tween {
        // Returns the tween's value at the given time.
        pub fn value(&self, now: f64, reduced: bool) -> f32 {
            let k = self.spec.at((now - self.start) as f32, reduced);
            self.from + (self.to - self.from) * k
        }

        // Tells whether the tween is still moving at the given time.
        pub fn running(&self, now: f64, reduced: bool) -> bool {
            ((now - self.start) as f32) < self.spec.total(reduced)
        }
    }

    // Returns the tween toward a target, starting a new target from where the old one stands and a first one there.
    pub fn retarget(old: Option<Tween>, target: f32, spec: Spec, now: f64, reduced: bool) -> Tween {
        match old {
            Some(tween) if tween.to == target => tween,
            Some(tween) => Tween { from: tween.value(now, reduced), to: target, start: now, spec },
            None => Tween { from: target, to: target, start: now, spec },
        }
    }

    // Returns one for on and zero for off, as a tween target.
    pub fn flag(on: bool) -> f32 {
        if on {
            1.0
        } else {
            0.0
        }
    }

    // Returns the toolkit's form of a curve, for the motion the compositor runs on its own.
    pub fn toolkit(curve: Curve) -> peebify_ui::Curve {
        let (x1, y1, x2, y2) = match curve {
            Curve::Linear => (0.0, 0.0, 1.0, 1.0),
            Curve::Ease => (0.25, 0.1, 0.25, 1.0),
            Curve::Out => (0.22, 1.0, 0.36, 1.0),
            Curve::Spring => (0.34, 1.56, 0.64, 1.0),
            Curve::InOut => (0.65, 0.0, 0.35, 1.0),
            Curve::Sine => (0.42, 0.0, 0.58, 1.0),
        };
        peebify_ui::Curve { x1, y1, x2, y2 }
    }
}

use motion::{Curve, Spec};

// ------------ Theme ------------
// Sizes, colours and fonts of the setup windows, and the moods and rail states the screens pick from.

pub mod text {
    pub const MICRO: f32 = 10.5;
    pub const XS: f32 = 11.0;
    pub const SM: f32 = 11.5;
    pub const MD: f32 = 12.5;
    pub const BASE: f32 = 13.0;
    pub const BODY: f32 = 13.5;
}

pub const WINDOW: (f32, f32) = (820.0, 540.0);
pub const PAGE_TITLE_GAP: f32 = 10.0;
pub const PAGE_TITLE_SIZE: f32 = 28.0;
pub const ACTIONS_RESERVE: f32 = 58.0;

const RAIL_W: f32 = 312.0;
const RAIL_PAD_X: f32 = 26.0;
const RAIL_PAD_TOP: f32 = 30.0;
const RAIL_PAD_BOTTOM: f32 = 28.0;
const PANEL_PAD_X: f32 = 38.0;
const PANEL_PAD_TOP: f32 = 34.0;
const PANEL_PAD_BOTTOM: f32 = 30.0;
const PANE_BLUR: f32 = 11.5;
const WALL_SHADE: f32 = 0.22;
const WALL_FOCUS: (f32, f32) = (0.32, 0.5);
const ITEM_GAP: f32 = 8.0;
const ACTION_ROW: f32 = 38.0;
const BORDER_COLOR: u32 = 0x0048_3c3c;
const APP_ICON_ID: u16 = 32512;

pub const BG: Color = rgb(0x0b, 0x0c, 0x14);
pub const TEXT: Color = rgb(0xe9, 0xe9, 0xed);
pub const NOTICE: Color = rgb(0xe8, 0xb4, 0x4c);
pub const DANGER: Color = rgb(0xe0, 0x65, 0x5f);
pub const DANGER_TEXT: Color = rgb(0xff, 0x9b, 0x95);
pub const WHITE: Color = rgb(0xff, 0xff, 0xff);
const BLACK: Color = rgb(0, 0, 0);
const PANEL_TINT: Color = rgb(0x0e, 0x0f, 0x18);
const INK: Color = rgb(0x12, 0x13, 0x1e);

const SANS: &[&str] = &["Segoe UI", "Arial"];
const MONO: &[&str] = &["Consolas", "Segoe UI", "Arial"];
const WALLPAPER_JPG: &[u8] = include_bytes!("../../assets/wallpaper.jpg");

// Returns an opaque colour from its red, green and blue parts.
const fn rgb(r: u8, g: u8, b: u8) -> Color {
    Color { r, g, b, a: 1.0 }
}

// Returns the text colour at the given opacity.
pub fn tx(alpha: f32) -> Color {
    with_alpha(TEXT, alpha)
}

// Returns the colour with its opacity replaced by the given fraction.
pub fn with_alpha(color: Color, alpha: f32) -> Color {
    Color { a: alpha.clamp(0.0, 1.0), ..color }
}

// Blends between two colours by the given fraction, mixing their premultiplied parts.
fn lerp_color(a: Color, b: Color, t: f32) -> Color {
    let t = t.clamp(0.0, 1.0);
    let alpha = a.a + (b.a - a.a) * t;
    if alpha <= 0.0 {
        return Color { a: 0.0, ..b };
    }
    let mix = |x: u8, y: u8| {
        let premultiplied = f32::from(x) * a.a + (f32::from(y) * b.a - f32::from(x) * a.a) * t;
        (premultiplied / alpha).round().clamp(0.0, 255.0) as u8
    };
    Color { r: mix(a.r, b.r), g: mix(a.g, b.g), b: mix(a.b, b.b), a: alpha }
}

// Returns the regular interface font at the given size.
fn sans(size: f32) -> Font {
    Font { stack: SANS, size, weight: 400 }
}

// Returns the semibold interface font at the given size.
fn semibold(size: f32) -> Font {
    Font { stack: SANS, size, weight: 600 }
}

// Returns the monospace font used for paths and error details at the given size.
fn mono(size: f32) -> Font {
    Font { stack: MONO, size, weight: 400 }
}

// Returns a single line of text in the given font and colour.
fn line(body: &str, font: Font, color: Color) -> TextLook {
    TextLook {
        text: body.to_string(),
        font,
        color,
        wrap: None,
        centered: false,
        line_height: LineHeight::Normal,
        tracking_em: 0.0,
        trim: Trim::None,
        runs: Vec::new(),
        tabular: false,
        upper: false,
        language: Cow::Borrowed("en-us"),
        break_anywhere: false,
    }
}

// Returns text wrapping at the given width with lines the given multiple of its size apart.
fn wrapped(body: &str, font: Font, color: Color, width: f32, leading: f32) -> TextLook {
    TextLook { wrap: Some(width.max(1.0)), line_height: LineHeight::Times(leading), ..line(body, font, color) }
}

// Returns text wrapping at the given width with the font's own line spacing.
fn plain_wrapped(body: &str, font: Font, color: Color, width: f32) -> TextLook {
    TextLook { wrap: Some(width.max(1.0)), ..line(body, font, color) }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Mood {
    pub brightness: f32,
    pub saturation: f32,
    pub dim: f32,
}

impl Mood {
    // Builds a mood from its brightness, saturation and dim levels.
    const fn new(brightness: f32, saturation: f32, dim: f32) -> Self {
        Self { brightness, saturation, dim }
    }

    pub const CALM: Mood = Mood::new(1.0, 1.0, 0.0);
    pub const DONE: Mood = Mood::new(1.06, 1.1, 0.0);
    pub const FAILED: Mood = Mood::new(0.8, 0.35, 0.12);
    pub const UNINSTALL: Mood = Mood::new(0.9, 0.6, 0.06);
    pub const REMOVING: Mood = Mood::new(0.85, 0.5, 0.12);
    pub const REMOVED: Mood = Mood::new(0.85, 0.4, 0.14);

    // Returns this mood eased in over about a second from the one shown before.
    fn eased(self, k: &mut Kit) -> Self {
        let filter = Spec::new(1000, Curve::Out);
        Self {
            brightness: k.tween(("mood", 0, 0), self.brightness, filter),
            saturation: k.tween(("mood", 0, 1), self.saturation, filter),
            dim: k.tween(("mood", 0, 2), self.dim, Spec::new(900, Curve::Out)),
        }
    }
}

#[derive(Clone, Copy, PartialEq, PartialOrd)]
pub enum Step {
    Setup,
    Install,
    Ready,
}

#[derive(Clone, Copy, PartialEq, Default)]
pub enum Badge {
    #[default]
    None,
    Done,
    Warnings,
    Failed,
}

#[derive(Default)]
pub struct Rail {
    pub step: Option<Step>,
    pub progress: f32,
    pub error: bool,
    pub muted: bool,
    pub badge: Badge,
    pub identity: String,
}

// ------------ The Window And Its Run ------------
// A setup window runs on the toolkit's own thread: it opens hidden, draws its first screen, shows once that is on
// screen and reports to the caller's thread when it opened, failed or closed with an exit code.

pub trait View: 'static {
    // Draws the screen for this frame and acts on what the user did since the last one.
    fn frame(&mut self, k: &mut Kit);

    // Returns the exit code to hand back once the window closes.
    fn code(&self) -> i32;
}

pub type Make = Box<dyn FnOnce(&mut Ui) -> Box<dyn View> + Send>;

enum Signal {
    Opened,
    Failed(String),
    Closed(i32),
}

const READY_WAIT: Duration = Duration::from_secs(5);
const STOP_WAIT: Duration = Duration::from_secs(2);
const READY_POLL: Duration = Duration::from_millis(40);
const PICTURE_WAIT: Duration = Duration::from_millis(1500);
const OPEN_LIMIT: Duration = Duration::from_secs(6);
const OPEN_WAIT: Duration = Duration::from_secs(15);

#[derive(Default)]
struct Host {
    window: Option<WindowId>,
    view: Option<Box<dyn View>>,
    book: Book,
    taken: Taken,
    start: Option<Instant>,
    frames: bool,
    wake: Option<(f64, Delay)>,
    closable: bool,
    caption: Vec<Rect>,
    shown: bool,
    done: bool,
    drawing: bool,
    signal: Option<mpsc::Sender<Signal>>,
}

#[derive(Default)]
struct Taken {
    clicks: Vec<NodeId>,
    keys: Vec<Key>,
}

#[derive(Clone)]
pub struct Waker(Poster, Arc<AtomicBool>);

impl Waker {
    // Asks the window for a new frame from any thread, folding asks that come before the last one was drawn.
    pub fn wake(&self) {
        if self.1.swap(true, Ordering::SeqCst) {
            return;
        }
        let queued = self.1.clone();
        self.0.post(move |ui| {
            queued.store(false, Ordering::SeqCst);
            redraw(ui);
        });
    }
}

// Returns a handle that asks the window for a frame from another thread.
pub fn waker(ui: &mut Ui) -> Waker {
    Waker(ui.poster(), Arc::new(AtomicBool::new(false)))
}

// Opens a setup window, runs it until it closes and returns its exit code, or why it could not open.
pub fn run_window(title: &'static str, size: (f32, f32), make: Make) -> Result<i32, String> {
    if !surface::composition_available() {
        return Err("the composition engine is not available on this version of Windows".into());
    }
    let running = peebify_ui::thread::start(|_| {}).ok_or("the window thread could not start")?;
    if !running.wait_ready(READY_WAIT) {
        running.stop(STOP_WAIT);
        return Err("the window thread did not come up".into());
    }
    let (signal, signals) = mpsc::channel();
    running.poster().post(move |ui| open(ui, title, size, make, signal));
    let mut opened = false;
    let result = loop {
        let next =
            if opened { signals.recv().map_err(|_| true) } else { signals.recv_timeout(OPEN_WAIT).map_err(is_gone) };
        match next {
            Ok(Signal::Opened) => opened = true,
            Ok(Signal::Failed(why)) => break Err(why),
            Ok(Signal::Closed(code)) => break Ok(code),
            Err(true) => break Err("the window thread ended without a result".into()),
            Err(false) => {
                running.poster().post(abandon);
                break Err("the window took too long to open".into());
            }
        }
    };
    running.stop(STOP_WAIT);
    result
}

// Tells whether a wait for the window ended because its thread went away rather than by running out of time.
fn is_gone(error: mpsc::RecvTimeoutError) -> bool {
    matches!(error, mpsc::RecvTimeoutError::Disconnected)
}

// Closes a window that opened after its caller stopped waiting, so it never shows.
fn abandon(ui: &mut Ui) {
    let host = ui.slot::<Host>();
    host.done = true;
    host.signal = None;
    if let Some(window) = host.window {
        surface::close(ui, window);
    }
}

// Opens the window hidden on the primary monitor, makes its view and starts watching for its first drawing.
fn open(ui: &mut Ui, title: &'static str, size: (f32, f32), make: Make, signal: mpsc::Sender<Signal>) {
    let spec = FixedSpec { title, rect: centred(size), icon: app_icon(), border: Some(BORDER_COLOR) };
    let Some(window) = frame::open_fixed(ui, &spec, on_window) else {
        let _ = signal.send(Signal::Failed("the window could not be created".into()));
        return;
    };
    peebify_ui::access::install(ui, window);
    frame::draw_hidden(ui, window);
    Stage::of(ui).prepare_devices();
    let view = make(ui);
    *ui.slot::<Host>() = Host {
        window: Some(window),
        view: Some(view),
        start: Some(Instant::now()),
        signal: Some(signal),
        ..Host::default()
    };
    redraw(ui);
    ui.after(READY_POLL, check_ready);
}

// Shows the window once its first screen is drawn, or closes it and reports a failure when it never is.
fn check_ready(ui: &mut Ui) {
    let host = ui.slot::<Host>();
    let (Some(window), Some(start)) = (host.window, host.start) else {
        return;
    };
    if host.shown || host.done {
        return;
    }
    let pictures = host.book.images.values().all(|reported| *reported) || start.elapsed() >= PICTURE_WAIT;
    let drawn = Stage::of(ui).scene(window).is_some_and(|scene| scene.drawn(scene.root()));
    if drawn && pictures {
        ui.slot::<Host>().shown = true;
        frame::show(ui, window, true);
        ui.after(Duration::ZERO, bring_forward);
        if let Some(signal) = &ui.slot::<Host>().signal {
            let _ = signal.send(Signal::Opened);
        }
        redraw(ui);
    } else if start.elapsed() >= OPEN_LIMIT {
        let host = ui.slot::<Host>();
        host.done = true;
        if let Some(signal) = host.signal.take() {
            let _ = signal.send(Signal::Failed("the window never finished drawing its first screen".into()));
        }
        surface::close(ui, window);
    } else {
        ui.mark();
        ui.after(READY_POLL, check_ready);
    }
}

// Brings the window forward once its queued show has run.
fn bring_forward(ui: &mut Ui) {
    if let Some(window) = ui.slot::<Host>().window {
        frame::foreground(ui, window);
    }
}

// Takes the window's events: input for the next frame, frames and sizes, and close requests when closing is allowed.
fn on_window(ui: &mut Ui, _window: WindowId, event: WindowEvent) {
    match event {
        WindowEvent::Close => {
            if ui.slot::<Host>().closable {
                finish(ui);
            }
        }
        WindowEvent::Input(event) => {
            take(ui.slot::<Host>(), event);
            redraw(ui);
        }
        WindowEvent::Frame(_) | WindowEvent::Resized | WindowEvent::Rescaled | WindowEvent::Activated(_) => redraw(ui),
        WindowEvent::Maximized(_) | WindowEvent::Moved | WindowEvent::Restore => {}
    }
}

// Keeps what an input event means for the next frame: clicks, keys and finished pictures.
fn take(host: &mut Host, event: Event) {
    match event {
        Event::Click { node, .. } => host.taken.clicks.push(node),
        Event::Access { node, action: peebify_ui::event::Action::Click } => host.taken.clicks.push(node),
        Event::Key(key) if key.down => host.taken.keys.push(key),
        Event::Image { node, .. } => {
            if let Some(reported) = host.book.images.get_mut(&node) {
                *reported = true;
            }
        }
        _ => {}
    }
}

// Closes the window and hands its exit code to the caller's thread, once.
fn finish(ui: &mut Ui) {
    let host = ui.slot::<Host>();
    if host.done {
        return;
    }
    host.done = true;
    let code = host.view.as_ref().map_or(crate::exit::OK, |view| view.code());
    let (window, frames) = (host.window, host.frames);
    if let Some(signal) = host.signal.take() {
        let _ = signal.send(Signal::Closed(code));
    }
    if let Some(window) = window {
        if frames {
            pacer::frames(ui, window, false);
        }
        surface::close(ui, window);
    }
}

// Draws one frame of the view and carries out what it asked for: frames, a wake-up, a resize or closing.
fn redraw(ui: &mut Ui) {
    let host = ui.slot::<Host>();
    if host.drawing || host.done {
        return;
    }
    let (Some(window), Some(mut view), Some(start)) = (host.window, host.view.take(), host.start) else {
        return;
    };
    host.drawing = true;
    let mut book = std::mem::take(&mut host.book);
    let taken = std::mem::take(&mut host.taken);
    let input = !(taken.clicks.is_empty() && taken.keys.is_empty());
    let shown = host.shown;
    let now = start.elapsed().as_secs_f64();
    let client = window::client(ui, window);
    let scale = window::scale(ui, window);
    book.turn += 1;
    let mut kit = Kit {
        ui,
        window,
        book: &mut book,
        taken: &taken,
        now,
        size: (client.w.max(1.0), client.h.max(1.0)),
        scale,
        alpha: 1.0,
        parent: None,
        wanted: HashMap::new(),
        busy: false,
        wake: None,
        close: false,
        closable: false,
        caption: Vec::new(),
        tip: None,
        resize: None,
        minimize: false,
        shown,
    };
    kit.parent = Stage::of(kit.ui).scene(window).map(|scene| (scene.root(), 0.0, 0.0));
    view.frame(&mut kit);
    kit.draw_tip();
    kit.settle();
    let after =
        (kit.busy, kit.wake, kit.close, kit.closable, std::mem::take(&mut kit.caption), kit.resize, kit.minimize);
    let (busy, wake, close, closable, caption, resize, minimize) = after;
    let wake = if input { Some(now) } else { wake };
    let host = ui.slot::<Host>();
    host.book = book;
    host.view = Some(view);
    host.closable = closable;
    host.drawing = false;
    let caption_changed = host.caption != caption;
    let frames_changed = host.frames != busy;
    host.frames = busy;
    if caption_changed {
        host.caption = caption.clone();
        frame::set_caption(ui, window, &caption);
    }
    if frames_changed {
        pacer::frames(ui, window, busy);
    }
    schedule(ui, wake, now);
    if let Some((w, h)) = resize {
        frame::resize(ui, window, w, h);
    }
    if minimize {
        frame::minimize(ui, window);
    }
    if close {
        finish(ui);
    }
}

// Sets the one timed wake-up the view asked for, replacing an earlier one at a different time.
fn schedule(ui: &mut Ui, at: Option<f64>, now: f64) {
    let kept = ui.slot::<Host>().wake;
    if let (Some(at), Some((old, _))) = (at, kept) {
        if (old - at).abs() < 0.001 {
            return;
        }
    }
    if let Some((_, delay)) = kept {
        ui.cancel(delay);
    }
    let delay = at.map(|at| {
        let wait = Duration::from_secs_f64((at - now).max(0.0));
        (at, ui.after(wait, wake_up))
    });
    ui.slot::<Host>().wake = delay;
}

// Runs the frame a timed wake-up was for.
fn wake_up(ui: &mut Ui) {
    ui.slot::<Host>().wake = None;
    redraw(ui);
}

// Returns the window's rectangle at the given CSS size, centred on the primary monitor at that monitor's scale.
fn centred(size: (f32, f32)) -> Px {
    use windows::Win32::Foundation::{POINT, RECT};
    use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTOPRIMARY};
    use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
    let monitor = unsafe { MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY) };
    let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    let area = if unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool() {
        info.rcMonitor
    } else {
        RECT { left: 0, top: 0, right: 1920, bottom: 1080 }
    };
    let (mut dpi_x, mut dpi_y) = (96u32, 96u32);
    let scale = match unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) } {
        Ok(()) if dpi_x > 0 => dpi_x as f32 / 96.0,
        _ => 1.0,
    };
    let (w, h) = ((size.0 * scale).round() as i32, (size.1 * scale).round() as i32);
    Px { x: area.left + (area.right - area.left - w) / 2, y: area.top + (area.bottom - area.top - h) / 2, w, h }
}

// Returns setup's app icon as a window icon handle, or none when it could not be loaded.
fn app_icon() -> Option<isize> {
    use windows::core::PCWSTR;
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{LoadImageW, IMAGE_ICON, LR_DEFAULTCOLOR};
    let module = unsafe { GetModuleHandleW(None) }.ok()?;
    let name = PCWSTR(APP_ICON_ID as usize as *const u16);
    let icon = unsafe { LoadImageW(Some(module.into()), name, IMAGE_ICON, 256, 256, LR_DEFAULTCOLOR) }.ok()?;
    Some(icon.0 as isize)
}

// Returns the largest image of the exe's app icon from its resources, if there is one.
fn icon_png() -> Option<&'static [u8]> {
    use windows::core::PCWSTR;
    use windows::Win32::System::LibraryLoader::{
        FindResourceW, GetModuleHandleW, LoadResource, LockResource, SizeofResource,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        LookupIconIdFromDirectoryEx, LR_DEFAULTCOLOR, RT_GROUP_ICON, RT_ICON,
    };
    unsafe {
        let module = GetModuleHandleW(None).ok()?;
        let resource = |id: u16, kind: PCWSTR| -> Option<&'static [u8]> {
            let info = FindResourceW(Some(module), PCWSTR(id as usize as *const u16), kind);
            if info.is_invalid() {
                return None;
            }
            let data = LockResource(LoadResource(Some(module), info).ok()?);
            let len = SizeofResource(Some(module), info) as usize;
            (!data.is_null() && len > 0).then(|| std::slice::from_raw_parts(data.cast::<u8>(), len))
        };
        let group = resource(APP_ICON_ID, RT_GROUP_ICON)?;
        let id = LookupIconIdFromDirectoryEx(group.as_ptr(), true, 256, 256, LR_DEFAULTCOLOR);
        u16::try_from(id).ok().filter(|id| *id != 0).and_then(|id| resource(id, RT_ICON))
    }
}

// ------------ The Frame Kit ------------
// Each frame the view names every node it wants by a key; the kit keeps one scene node per key, changes only what
// differs, puts them in the order they were named and drops the ones left out. Rectangles are in window px.

pub type Id = (&'static str, u32);
type Slot = (&'static str, u32, u8);

const QUIET: Input =
    Input { hit: Hit::None, focus: Focus::None, cursor: Cursor::Default, disabled: false, drag: false, inert: false };
const SCROLL: ScrollLook = ScrollLook { axis: Axis::Vertical, bar: Bar::Hover(6.0), fade: 0.0, contain: true };
const TIP_DELAY: f64 = 0.5;
const TIP_WIDTH: f32 = 500.0;
const VK_RETURN: u16 = 0x0D;
const VK_ESCAPE: u16 = 0x1B;
const VK_SPACE: u16 = 0x20;

struct Kept {
    id: NodeId,
    parent: NodeId,
    kind: Discriminant<Content>,
    rect: Rect,
    content: Content,
    input: Input,
    access: Option<Access>,
    opacity: f32,
    seen: u64,
}

#[derive(Default)]
struct Book {
    kept: HashMap<Slot, Kept>,
    order: HashMap<NodeId, Vec<NodeId>>,
    tweens: HashMap<Slot, motion::Tween>,
    hovered: HashMap<Slot, f64>,
    images: HashMap<NodeId, bool>,
    turn: u64,
}

#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct Resp {
    pub hovered: bool,
    pub pressed: bool,
    pub focused: bool,
    pub ring: bool,
    pub clicked: bool,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Sense {
    Click,
    Inert,
    Off,
    Hover,
}

pub struct Kit<'a> {
    ui: &'a mut Ui,
    window: WindowId,
    book: &'a mut Book,
    taken: &'a Taken,
    pub now: f64,
    pub size: (f32, f32),
    scale: f32,
    alpha: f32,
    parent: Option<(NodeId, f32, f32)>,
    wanted: HashMap<NodeId, Vec<NodeId>>,
    busy: bool,
    wake: Option<f64>,
    close: bool,
    closable: bool,
    caption: Vec<Rect>,
    tip: Option<(Rect, String)>,
    resize: Option<(f32, f32)>,
    minimize: bool,
    shown: bool,
}

impl Kit<'_> {
    // Tells whether the window is on screen yet.
    pub fn shown(&self) -> bool {
        self.shown
    }

    // Asks for frames until the next one, for something that moves every frame.
    pub fn busy(&mut self) {
        self.busy = true;
    }

    // Asks for a frame after the given time.
    pub fn wake_in(&mut self, wait: Duration) {
        self.wake_at(self.now + wait.as_secs_f64());
    }

    // Asks for a frame at the given time on the window's clock.
    fn wake_at(&mut self, at: f64) {
        self.wake = Some(self.wake.map_or(at, |kept| kept.min(at)));
    }

    // Closes the window after this frame, past any close hold.
    pub fn close(&mut self) {
        self.close = true;
    }

    // Sets whether Windows may close the window now, as from the taskbar or Alt+F4.
    pub fn set_closable(&mut self, closable: bool) {
        self.closable = closable;
    }

    // Asks for a new window size in CSS px, keeping its top-left corner.
    pub fn resize(&mut self, width: f32, height: f32) {
        self.resize = Some((width, height));
    }

    // Returns the window's Windows handle.
    pub fn hwnd(&mut self) -> Option<isize> {
        window::hwnd(self.ui, self.window)
    }

    // Tells whether the given key went down since the last frame, ignoring repeats.
    pub fn pressed(&self, vk: u16) -> bool {
        self.taken.keys.iter().any(|key| key.vk == vk && !key.repeat)
    }

    // Tells whether Escape went down since the last frame.
    pub fn escape(&self) -> bool {
        self.pressed(VK_ESCAPE)
    }

    // Tells whether Enter went down since the last frame while nothing has focus.
    pub fn enter_unfocused(&mut self) -> bool {
        self.pressed(VK_RETURN) && self.scene().is_some_and(|scene| focus::focused(scene).is_none())
    }

    // Returns the window's scene.
    fn scene(&mut self) -> Option<&mut Scene> {
        Stage::of(self.ui).scene(self.window)
    }

    // Returns a tween's value toward its target, asking for frames while it moves.
    pub fn tween(&mut self, slot: Slot, target: f32, spec: Spec) -> f32 {
        let reduced = motion::reduced();
        let old = self.book.tweens.get(&slot).copied();
        let tween = motion::retarget(old, target, spec, self.now, reduced);
        self.book.tweens.insert(slot, tween);
        if tween.running(self.now, reduced) {
            self.busy = true;
        }
        tween.value(self.now, reduced)
    }

    // Draws what the body adds with every colour and picture faded by the given opacity.
    pub fn faded<R>(&mut self, opacity: f32, body: impl FnOnce(&mut Self) -> R) -> R {
        let kept = self.alpha;
        self.alpha *= opacity.clamp(0.0, 1.0);
        let result = body(self);
        self.alpha = kept;
        result
    }

    // Returns a colour faded by the opacity in force.
    fn fade(&self, color: Color) -> Color {
        Color { a: (color.a * self.alpha).clamp(0.0, 1.0), ..color }
    }

    // Returns the size of a text in CSS px.
    pub fn measure(&mut self, look: &TextLook) -> (f32, f32) {
        let measured = Stage::of(self.ui).measure(look, self.scale);
        (measured.width, measured.height)
    }

    // Keeps the node for a slot under the current parent with this rectangle and content, telling whether it is new.
    fn node(&mut self, slot: Slot, rect: Rect, content: Content) -> Option<(NodeId, bool)> {
        let (parent, x, y) = self.parent?;
        let rect = Rect { x: rect.x - x, y: rect.y - y, w: rect.w.max(0.0), h: rect.h.max(0.0) };
        let kind = std::mem::discriminant(&content);
        let turn = self.book.turn;
        let scene = Stage::of(self.ui).scene(self.window)?;
        let (id, fresh) = match self.book.kept.get_mut(&slot) {
            Some(kept) if kept.parent == parent && kept.kind == kind => {
                if kept.rect != rect {
                    scene.set_rect(kept.id, rect);
                    kept.rect = rect;
                }
                if kept.content != content {
                    scene.set_content(kept.id, content.clone());
                    kept.content = content;
                }
                kept.seen = turn;
                (kept.id, false)
            }
            _ => {
                if let Some(old) = self.book.kept.remove(&slot) {
                    scene.remove(old.id);
                    forget(self.book, old.id);
                }
                let id = scene.add(parent, content.clone());
                scene.set_rect(id, rect);
                scene.set_input(id, QUIET);
                if matches!(content, Content::Image(_)) {
                    self.book.images.insert(id, false);
                }
                self.book.order.entry(parent).or_default().push(id);
                let kept =
                    Kept { id, parent, kind, rect, content, input: QUIET, access: None, opacity: 1.0, seen: turn };
                self.book.kept.insert(slot, kept);
                (id, true)
            }
        };
        let wanted = self.wanted.entry(parent).or_default();
        if !wanted.contains(&id) {
            wanted.push(id);
        }
        Some((id, fresh))
    }

    // Returns the scene and the kept record of a slot named this frame.
    fn pair(&mut self, slot: Slot) -> Option<(&mut Scene, &mut Kept)> {
        let kept = self.book.kept.get_mut(&slot)?;
        let scene = Stage::of(self.ui).scene(self.window)?;
        Some((scene, kept))
    }

    // Sets how a slot's node takes the pointer and keyboard, when that changed.
    fn set_input(&mut self, slot: Slot, input: Input) {
        if let Some((scene, kept)) = self.pair(slot) {
            if kept.input != input {
                scene.set_input(kept.id, input);
                kept.input = input;
            }
        }
    }

    // Sets what a slot's node tells screen readers, when that changed.
    fn set_access(&mut self, slot: Slot, access: Access) {
        if let Some((scene, kept)) = self.pair(slot) {
            if kept.access.as_ref() != Some(&access) {
                scene.set_access(kept.id, access.clone());
                kept.access = Some(access);
            }
        }
    }

    // Sets a slot's node opacity, when that changed.
    fn set_opacity(&mut self, slot: Slot, opacity: f32) {
        if let Some((scene, kept)) = self.pair(slot) {
            if (kept.opacity - opacity).abs() > 0.0005 {
                scene.set(kept.id, Property::Opacity, opacity);
                kept.opacity = opacity;
            }
        }
    }

    // Draws a box with a fill, an optional inside border and round corners.
    pub fn boxed(&mut self, slot: Slot, rect: Rect, fill: Fill, border: Option<(f32, Color)>, radius: f32) {
        let fill = match fill {
            Fill::Solid(color) => Fill::Solid(self.fade(color)),
            Fill::Linear { angle, stops } => {
                Fill::Linear { angle, stops: stops.into_iter().map(|(at, color)| (at, self.fade(color))).collect() }
            }
            other => other,
        };
        let border =
            border.map(|(width, color)| Border { width, color: self.fade(color), sides: Sides::all(), dashed: false });
        let look = BoxLook { fill, border, radius: Corners::all(radius.max(0.0)), shadows: Vec::new() };
        self.node(slot, rect, Content::Box(look));
    }

    // Fills a rectangle with one colour.
    pub fn rect(&mut self, slot: Slot, rect: Rect, color: Color, radius: f32) {
        self.boxed(slot, rect, Fill::Solid(color), None, radius);
    }

    // Paints a vertical or horizontal gradient through the given stops.
    pub fn gradient(&mut self, slot: Slot, rect: Rect, vertical: bool, stops: &[(f32, Color)]) {
        let angle = if vertical { 180.0 } else { 90.0 };
        self.boxed(slot, rect, Fill::Linear { angle, stops: stops.to_vec() }, None, 0.0);
    }

    // Fills a circle.
    pub fn circle(&mut self, slot: Slot, center: (f32, f32), radius: f32, color: Color) {
        let r = radius.max(0.0);
        self.rect(slot, Rect { x: center.0 - r, y: center.1 - r, w: 2.0 * r, h: 2.0 * r }, color, r);
    }

    // Strokes a circle whose line is centred on the given radius.
    pub fn circle_stroke(&mut self, slot: Slot, center: (f32, f32), radius: f32, width: f32, color: Color) {
        let r = radius + width / 2.0;
        let rect = Rect { x: center.0 - r, y: center.1 - r, w: 2.0 * r, h: 2.0 * r };
        self.boxed(slot, rect, Fill::None, Some((width, color)), r);
    }

    // Strokes one or more polylines given in window px.
    pub fn lines(&mut self, slot: Slot, strokes: &[&[(f32, f32)]], width: f32, color: Color) {
        let points = strokes.iter().flat_map(|stroke| stroke.iter());
        let (mut left, mut top, mut right, mut bottom) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
        for (x, y) in points {
            (left, top, right, bottom) = (left.min(*x), top.min(*y), right.max(*x), bottom.max(*y));
        }
        if left > right {
            return;
        }
        let pad = width.max(1.0);
        let (x0, y0) = (left - pad, top - pad);
        let rect = Rect { x: x0, y: y0, w: right - left + 2.0 * pad, h: bottom - top + 2.0 * pad };
        let data = path_data(strokes, (x0, y0));
        let look = PathLook {
            shape: Shape::Data(data),
            view: (rect.w, rect.h),
            stroke: Some((width, self.fade(color))),
            fill: None,
            round: false,
            fixed_stroke: true,
        };
        self.node(slot, rect, Content::Path(look));
    }

    // Draws a text with its top-left corner at the given point and returns its measured size.
    pub fn text(&mut self, slot: Slot, x: f32, y: f32, look: TextLook, reader: bool) -> (f32, f32) {
        let mut look = look;
        look.color = self.fade(look.color);
        let (width, height) = self.measure(&look);
        let w = look.wrap.unwrap_or(width.ceil() + 1.0);
        if let Some((_, fresh)) = self.node(slot, Rect { x, y, w, h: height }, Content::Text(look)) {
            if fresh && !reader {
                self.set_access(slot, Access { hidden: true, ..Access::new(Role::Label, "") });
            }
        }
        (width, height)
    }

    // Draws a picture into a rectangle at the given opacity.
    pub fn image(&mut self, slot: Slot, rect: Rect, look: ImageLook, opacity: f32) {
        let opacity = (opacity * self.alpha).clamp(0.0, 1.0);
        if self.node(slot, rect, Content::Image(look)).is_some() {
            self.set_opacity(slot, opacity);
        }
    }

    // Draws the body inside a group at the given rectangle, clipped to it when a radius is given.
    pub fn group<R>(
        &mut self,
        slot: Slot,
        rect: Rect,
        clip: Option<f32>,
        body: impl FnOnce(&mut Self, bool) -> R,
    ) -> Option<R> {
        let (id, fresh) = self.node(slot, rect, Content::Group)?;
        if fresh {
            if let (Some(radius), Some(scene)) = (clip, self.scene()) {
                scene.set_clip(id, Clip::Rounded(Corners::all(radius)));
            }
        }
        let kept = self.parent;
        self.parent = Some((id, rect.x, rect.y));
        let result = body(self, fresh);
        self.parent = kept;
        Some(result)
    }

    // Starts a slow back and forth on the group just made, unless Windows animations are off.
    fn drift(&mut self, slot: Slot, offset: (f32, f32)) {
        if motion::reduced() {
            return;
        }
        let Some((scene, kept)) = self.pair(slot) else {
            return;
        };
        let timed = Timed { curve: motion::toolkit(Curve::Sine), ms: 40_000 };
        scene.set_origin(kept.id, (0.5, 0.5));
        scene.repeat(kept.id, Property::Scale, 1.0, 1.06, timed, true);
        scene.repeat(kept.id, Property::OffsetX, 0.0, offset.0, timed, true);
        scene.repeat(kept.id, Property::OffsetY, 0.0, offset.1, timed, true);
    }

    // Draws content in a viewport that scrolls vertically over content of the given height.
    pub fn scroll<R>(&mut self, slot: Slot, rect: Rect, content: f32, body: impl FnOnce(&mut Self) -> R) -> Option<R> {
        let (id, _) = self.node(slot, rect, Content::Scroll(SCROLL))?;
        let kept = self.parent;
        self.parent = Some((id, rect.x, rect.y));
        let inner = (slot.0, slot.1, slot.2.wrapping_add(100));
        let result = self.node(inner, Rect { h: content, ..rect }, Content::Group).map(|(list, _)| {
            self.parent = Some((list, rect.x, rect.y));
            body(self)
        });
        self.parent = kept;
        result
    }

    // Adds a node that takes the pointer and keyboard over a rectangle and returns its state this frame.
    pub fn hit(&mut self, slot: Slot, rect: Rect, radius: f32, sense: Sense, access: Access) -> Resp {
        let look = BoxLook { radius: Corners::all(radius), ..BoxLook::default() };
        let Some((id, fresh)) = self.node(slot, rect, Content::Box(look)) else {
            return Resp::default();
        };
        let input = match sense {
            Sense::Click => Input { hit: Hit::Box, focus: Focus::Stop, cursor: Cursor::Pointer, ..QUIET },
            Sense::Inert => Input { hit: Hit::Box, focus: Focus::Stop, inert: true, ..QUIET },
            Sense::Off => Input { hit: Hit::Box, focus: Focus::Stop, disabled: true, ..QUIET },
            Sense::Hover => Input { hit: Hit::Box, ..QUIET },
        };
        self.set_input(slot, input);
        if sense != Sense::Hover {
            self.set_access(slot, access);
        }
        let Some(scene) = self.scene() else {
            return Resp::default();
        };
        if fresh {
            focus::set_ring(scene, id, Some(Ring { color: Color { a: 0.0, ..WHITE }, offset: 0.0 }));
        }
        let state = scene.state(id);
        let keyed = state.focused
            && self.taken.keys.iter().any(|key| !key.repeat && (key.vk == VK_RETURN || key.vk == VK_SPACE));
        let clicked = sense == Sense::Click && (self.taken.clicks.contains(&id) || keyed);
        Resp {
            hovered: state.hovered,
            pressed: state.pressed,
            focused: state.focused,
            ring: state.focused && state.keyboard,
            clicked,
        }
    }

    // Draws the keyboard focus ring around a control while it has keyboard focus.
    pub fn focus_ring(&mut self, slot: Slot, rect: Rect, radius: f32, on: bool) {
        if on {
            let ring = expand(rect, 3.5);
            self.boxed(slot, ring, Fill::None, Some((1.5, tx(0.75))), radius + 3.5);
        }
    }

    // Shows a hover note under a control after it has been hovered for half a second.
    pub fn tooltip(&mut self, slot: Slot, anchor: Rect, hovered: bool, note: &str) {
        if !hovered {
            self.book.hovered.remove(&slot);
            return;
        }
        let since = *self.book.hovered.entry(slot).or_insert(self.now);
        if self.now - since >= TIP_DELAY {
            self.tip = Some((anchor, note.to_string()));
        } else {
            self.wake_at(since + TIP_DELAY);
        }
    }

    // Draws the hover note asked for this frame above everything else.
    fn draw_tip(&mut self) {
        let Some((anchor, note)) = self.tip.take() else {
            return;
        };
        const PAD: f32 = 6.0;
        let font = sans(12.5);
        let (natural, _) = self.measure(&line(&note, font, TEXT));
        let look = plain_wrapped(&note, font, TEXT, natural.ceil().min(TIP_WIDTH) + 1.0);
        let (_, height) = self.measure(&look);
        let w = look.wrap.unwrap_or(natural) + 2.0 * PAD;
        let h = height + 2.0 * PAD;
        let (width, tall) = self.size;
        let x = anchor.x.min(width - w - 4.0).max(4.0);
        let below = anchor.y + anchor.h + 4.0;
        let y = if below + h <= tall - 4.0 { below } else { (anchor.y - 4.0 - h).max(4.0) };
        let rect = Rect { x, y, w, h };
        let shadow =
            Shadow { dx: 6.0, dy: 10.0, blur: 8.0, spread: 0.0, color: with_alpha(BLACK, 96.0 / 255.0), inset: false };
        let border = Border { width: 1.0, color: rgb(60, 60, 60), sides: Sides::all(), dashed: false };
        let plate =
            BoxLook { fill: Fill::Solid(BG), border: Some(border), radius: Corners::all(6.0), shadows: vec![shadow] };
        self.node(("tip", 0, 0), rect, Content::Box(plate));
        self.text(("tip", 0, 1), x + PAD, y + PAD, look, true);
    }

    // Removes every node not named this frame and puts the named ones in the order they were named.
    fn settle(&mut self) {
        let turn = self.book.turn;
        let Some(scene) = Stage::of(self.ui).scene(self.window) else {
            return;
        };
        let gone: Vec<Slot> =
            self.book.kept.iter().filter(|(_, kept)| kept.seen != turn).map(|(slot, _)| *slot).collect();
        for slot in gone {
            if let Some(old) = self.book.kept.remove(&slot) {
                scene.remove(old.id);
                forget(self.book, old.id);
            }
        }
        for (parent, wanted) in std::mem::take(&mut self.wanted) {
            let actual = self.book.order.entry(parent).or_default();
            if *actual != wanted {
                let same = actual.iter().zip(&wanted).take_while(|(a, b)| a == b).count();
                for id in &wanted[same..] {
                    scene.reorder(*id, usize::MAX);
                }
                *actual = wanted;
            }
        }
        let book = &mut *self.book;
        let kept = &book.kept;
        book.hovered.retain(|slot, _| kept.contains_key(slot));
    }

    // Puts text on the clipboard through the window.
    pub fn copy_text(&mut self, body: &str) {
        if let Some(hwnd) = self.hwnd() {
            set_clipboard(hwnd, body);
        }
    }
}

// Drops what the book knows about a removed node.
fn forget(book: &mut Book, id: NodeId) {
    book.images.remove(&id);
    book.order.remove(&id);
    for list in book.order.values_mut() {
        list.retain(|kept| *kept != id);
    }
}

// Returns SVG path data for polylines, moved so the given point is the origin.
fn path_data(strokes: &[&[(f32, f32)]], origin: (f32, f32)) -> String {
    let mut data = String::new();
    for stroke in strokes {
        for (i, (x, y)) in stroke.iter().enumerate() {
            let verb = if i == 0 { 'M' } else { 'L' };
            data.push_str(&format!("{verb}{:.3} {:.3} ", x - origin.0, y - origin.1));
        }
    }
    data.trim_end().to_string()
}

// Returns a rectangle grown by the given amount on every side.
fn expand(rect: Rect, by: f32) -> Rect {
    Rect { x: rect.x - by, y: rect.y - by, w: rect.w + 2.0 * by, h: rect.h + 2.0 * by }
}

// Returns a rectangle of the given size centred on a point.
fn centred_on(center: (f32, f32), w: f32, h: f32) -> Rect {
    Rect { x: center.0 - w / 2.0, y: center.1 - h / 2.0, w, h }
}

// Returns the first part of a polyline up to the given fraction of its length.
fn partial_path(points: &[(f32, f32)], fraction: f32) -> Vec<(f32, f32)> {
    let distance = |a: (f32, f32), b: (f32, f32)| ((b.0 - a.0).powi(2) + (b.1 - a.1).powi(2)).sqrt();
    let total: f32 = points.windows(2).map(|w| distance(w[0], w[1])).sum();
    let mut left = total * fraction.clamp(0.0, 1.0);
    let mut out = vec![points[0]];
    for w in points.windows(2) {
        let len = distance(w[0], w[1]);
        if left >= len {
            out.push(w[1]);
            left -= len;
        } else {
            if left > 0.0 {
                let k = left / len;
                out.push((w[0].0 + (w[1].0 - w[0].0) * k, w[0].1 + (w[1].1 - w[0].1) * k));
            }
            break;
        }
    }
    out
}

// ------------ Clipboard ------------
// Copying error details for the user.

// Puts Unicode text on the clipboard, owned by the given window.
fn set_clipboard(hwnd: isize, body: &str) {
    use windows::Win32::Foundation::{GlobalFree, HANDLE, HWND};
    use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData};
    use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
    use windows::Win32::System::Ole::CF_UNICODETEXT;
    let units: Vec<u16> = body.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        if OpenClipboard(Some(HWND(hwnd as _))).is_err() {
            return;
        }
        let _ = EmptyClipboard();
        if let Ok(memory) = GlobalAlloc(GMEM_MOVEABLE, units.len() * 2) {
            let target = GlobalLock(memory).cast::<u16>();
            if target.is_null() {
                let _ = GlobalFree(Some(memory));
            } else {
                std::ptr::copy_nonoverlapping(units.as_ptr(), target, units.len());
                let _ = GlobalUnlock(memory);
                if SetClipboardData(u32::from(CF_UNICODETEXT.0), Some(HANDLE(memory.0))).is_err() {
                    let _ = GlobalFree(Some(memory));
                }
            }
        }
        let _ = CloseClipboard();
    }
}

// ------------ Backdrop And Titlebar ------------
// The backdrop: the wallpaper with its slow drift, the per screen mood (brightness, saturation, dim) and the frosted
// pane, then the drag strips and the minimize and close buttons.

// Returns the wallpaper picture, sharp or blurred, in colour or gray.
fn wall_look(blur: f32, gray: bool, focus: (f32, f32)) -> ImageLook {
    let mut look = ImageLook::of(Source::Embedded { key: "setup-wallpaper", bytes: WALLPAPER_JPG });
    (look.fit, look.at, look.blur, look.gray) = (Fit::Cover, focus, blur, gray);
    look
}

// Returns the wallpaper rectangle for a window at the given scale, centred on it.
fn wall_rect(window: Rect, scale: f32) -> Rect {
    centred_on((window.x + window.w / 2.0, window.y + window.h / 2.0), window.w * scale, window.h * scale)
}

// Paints the wallpaper shaded a little, with the mood's brightness and saturation, blending gray and colour copies.
fn paint_wall(k: &mut Kit, name: &'static str, window: Rect, scale: f32, blur: f32, mood: Mood) {
    let rect = wall_rect(window, scale);
    let drift = (-0.014 * window.w * 1.06 * scale, -0.008 * window.h * 1.06 * scale);
    k.group((name, 0, 0), rect, None, |k, fresh| {
        if fresh {
            k.drift((name, 0, 0), drift);
        }
        let saturation = mood.saturation.clamp(0.0, 1.0);
        k.image((name, 0, 1), rect, wall_look(blur, true, WALL_FOCUS), 1.0);
        k.image((name, 0, 2), rect, wall_look(blur, false, WALL_FOCUS), saturation);
        let level = (mood.brightness.min(1.0) * 255.0).round() / 255.0;
        k.rect((name, 0, 3), rect, with_alpha(BLACK, 1.0 - level), 0.0);
        k.rect((name, 0, 5), rect, scrim_color(WALL_SHADE), 0.0);
        let lift = ((mood.brightness - 1.0) * 0.45).max(0.0);
        k.rect((name, 0, 4), rect, with_alpha(WHITE, lift), 0.0);
    });
}

// Returns the backdrop colour at the given opacity, for scrims and dimming.
fn scrim_color(alpha: f32) -> Color {
    with_alpha(BG, alpha)
}

// Paints the full backdrop: wallpaper, frosted pane with its edge line, and the mood's dim.
fn paint_backdrop(k: &mut Kit, window: Rect, panel: Rect, mood: Mood) {
    let mood = mood.eased(k);
    k.rect(("backdrop", 0, 0), window, BG, 0.0);
    paint_wall(k, "wall", window, 1.0, 0.0, mood);
    k.group(("pane", 0, 0), panel, Some(0.0), |k, _| {
        paint_wall(k, "pane-wall", window, 1.08, PANE_BLUR, mood);
        let tint = [
            (0.0, with_alpha(PANEL_TINT, 0.20)),
            (0.26, with_alpha(PANEL_TINT, 0.55)),
            (1.0, with_alpha(PANEL_TINT, 0.62)),
        ];
        k.gradient(("pane", 0, 2), panel, false, &tint);
        let edge = [(0.0, tx(0.0)), (0.16, tx(0.18)), (0.84, tx(0.18)), (1.0, tx(0.0))];
        k.gradient(("pane", 0, 3), Rect { w: 1.0, ..panel }, true, &edge);
    });
    k.rect(("backdrop", 0, 2), window, scrim_color(mood.dim), 0.0);
}

// Returns where a titlebar button sits, counting slots in from the right edge.
fn titlebar_button_rect(window: Rect, slot: f32) -> Rect {
    Rect { x: window.x + window.w - 10.0 - 30.0 * (slot + 1.0), y: window.y + 9.0, w: 30.0, h: 24.0 }
}

// Draws one titlebar button with its hover and focus look, telling whether it was clicked.
fn titlebar_button(
    k: &mut Kit,
    name: &'static str,
    rect: Rect,
    label: &str,
    enabled: bool,
    hover_fill: Color,
    icon: impl FnOnce(&mut Kit, Slot, (f32, f32), Color),
) -> bool {
    let sense = if enabled { Sense::Click } else { Sense::Off };
    let response = k.hit((name, 0, 0), rect, 5.0, sense, Access::new(Role::Button, label));
    let presence = k.tween((name, 0, 1), if enabled { 1.0 } else { 0.3 }, Spec::new(300, Curve::Ease));
    k.faded(presence, |k| {
        let hot = enabled && response.hovered;
        k.rect((name, 0, 2), rect, if hot { hover_fill } else { with_alpha(hover_fill, 0.0) }, 5.0);
        let center = (rect.x + rect.w / 2.0, rect.y + rect.h / 2.0);
        icon(k, (name, 0, 3), center, if hot { WHITE } else { tx(0.55) });
        k.focus_ring((name, 0, 4), rect, 5.0, response.ring);
    });
    enabled && response.clicked
}

// Draws the minimize button and minimizes the window when it is clicked.
fn minimize_button(k: &mut Kit, window: Rect) {
    let hover = with_alpha(WHITE, 18.0 / 255.0);
    let bar = |k: &mut Kit, slot: Slot, c: (f32, f32), color: Color| {
        k.lines(slot, &[&[(c.0 - 4.5, c.1), (c.0 + 4.5, c.1)]], 1.4, color);
    };
    if titlebar_button(k, "minimize", titlebar_button_rect(window, 1.0), "Minimize", true, hover, bar) {
        k.minimize = true;
    }
}

// Draws the close button, faded and inert while closing is not allowed, and closes on click.
fn close_button(k: &mut Kit, window: Rect, enabled: bool) {
    let hover = Color { r: 0xe0, g: 0x65, b: 0x5f, a: 190.0 / 255.0 };
    let cross = |k: &mut Kit, slot: Slot, c: (f32, f32), color: Color| {
        let r = 4.0;
        let one: &[(f32, f32)] = &[(c.0 - r, c.1 - r), (c.0 + r, c.1 + r)];
        let two: &[(f32, f32)] = &[(c.0 - r, c.1 + r), (c.0 + r, c.1 - r)];
        k.lines(slot, &[one, two], 1.4, color);
    };
    if titlebar_button(k, "close", titlebar_button_rect(window, 0.0), "Close", enabled, hover, cross) {
        k.close();
    }
}

// ------------ Step Rail And Layouts ------------
// The left rail with the animated Setup, Install and Ready stepper, the error tag and the logo badge, and the split
// layout built around it.

const STEP_ROW: f32 = 17.0;
const STEP_LINK: f32 = 16.0;
const DOT: f32 = 7.0;
const STEPS: [(Step, &str); 3] = [(Step::Setup, "Setup"), (Step::Install, "Install"), (Step::Ready, "Ready")];

// Paints a step's label to the right of its dot, centred in the row.
fn paint_label(k: &mut Kit, slot: Slot, pos: (f32, f32), label: &str, color: Color) {
    let look = line(label, sans(text::MD), color);
    let (_, height) = k.measure(&look);
    k.text(slot, pos.0 + DOT + 11.0, pos.1 + (STEP_ROW - height) / 2.0, look, true);
}

// Paints the Setup, Install and Ready stepper with animated dots, labels and filling links.
fn paint_stepper(k: &mut Kit, x: f32, y: f32, step: Step, progress: f32) {
    let dot_fade = Spec::new(260, Curve::Ease).after(120);
    let dot_pop = Spec::new(520, Curve::Spring).after(120);
    let grow = Spec::new(420, Curve::Out);
    let fills = [
        k.tween(("stepper", 0, 0), motion::flag(step >= Step::Install), grow),
        match step {
            Step::Install => k.tween(("stepper", 0, 1), progress, Spec::new(160, Curve::Linear)),
            Step::Ready => k.tween(("stepper", 0, 1), 1.0, grow),
            Step::Setup => k.tween(("stepper", 0, 1), 0.0, grow),
        },
    ];
    let mut row_y = y;
    for (i, (this, label)) in STEPS.into_iter().enumerate() {
        let n = i as u32 + 1;
        let on = motion::flag(this == step);
        let center = (x + DOT / 2.0, row_y + STEP_ROW / 2.0);
        k.circle_stroke(("step-ring", n, 0), center, DOT / 2.0 - 0.5, 1.0, with_alpha(WHITE, 0.70));
        let fade = k.tween(("step-dot", n, 0), on, dot_fade);
        let pop = k.tween(("step-dot", n, 1), on, dot_pop);
        let scale = if motion::reduced() { 1.0 } else { 0.2 + 0.8 * pop };
        k.circle(("step-dot", n, 2), center, (DOT / 2.0 * scale).max(0.0), with_alpha(WHITE, fade));
        let lit = k.tween(("step-label", n, 0), on, Spec::new(400, Curve::Ease));
        paint_label(k, ("step-label", n, 1), (x, row_y), label, lerp_color(with_alpha(WHITE, 0.80), WHITE, lit));
        row_y += STEP_ROW;
        if let Some(fill) = fills.get(i) {
            let link = Rect { x: x + 3.0, y: row_y, w: 1.0, h: STEP_LINK };
            k.rect(("step-link", n, 0), link, with_alpha(WHITE, 0.40), 0.0);
            let lit = Rect { h: STEP_LINK * fill.clamp(0.0, 1.0), ..link };
            k.rect(("step-link", n, 1), lit, if *fill > 0.001 { WHITE } else { with_alpha(WHITE, 0.0) }, 0.0);
            row_y += STEP_LINK;
        }
    }
}

// Returns the fade, scale and stroke progress of a badge popping in or out.
fn badge_pop(k: &mut Kit, name: &'static str, show: bool, delay: u32) -> (f32, f32, f32) {
    let on = motion::flag(show);
    let fade = if show { Spec::new(220, Curve::Ease).after(delay) } else { Spec::new(160, Curve::Ease) };
    let pop = if show { Spec::new(600, Curve::Spring).after(delay) } else { Spec::new(0, Curve::Linear).after(180) };
    let stroke =
        if show { Spec::new(420, Curve::InOut).after(delay + 220) } else { Spec::new(0, Curve::Linear).after(180) };
    let fade = k.tween((name, 0, 10), on, fade).clamp(0.0, 1.0);
    let pop = k.tween((name, 0, 11), on, pop);
    let scale = if motion::reduced() { 1.0 } else { 0.4 + 0.6 * pop };
    (fade, scale, k.tween((name, 0, 12), on, stroke).clamp(0.0, 1.0))
}

// Paints the logo badge: a green check when done, an amber mark for warnings, or a red cross when failed.
fn paint_badge(k: &mut Kit, center: (f32, f32), badge: Badge) {
    let ring = rgb(14, 15, 24);
    let icon = |x: f32, y: f32, scale: f32| {
        let f = (10.0 / 24.0) * scale;
        (center.0 + (x - 12.0) * f, center.1 + (y - 12.0) * f)
    };
    let kinds = [
        (Badge::Done, "badge-ok", 360, rgb(0x6e, 0xe7, 0xb7), rgb(0x0b, 0x2a, 0x1f)),
        (Badge::Warnings, "badge-warn", 280, rgb(0xfc, 0xd3, 0x4d), rgb(0x2a, 0x20, 0x05)),
        (Badge::Failed, "badge-err", 200, rgb(0xf8, 0x71, 0x71), rgb(0x2a, 0x0d, 0x0d)),
    ];
    for (kind, name, delay, fill, ink) in kinds {
        let (fade, scale, stroke) = badge_pop(k, name, badge == kind, delay);
        if fade <= 0.001 {
            continue;
        }
        k.faded(fade, |k| {
            k.circle((name, 0, 0), center, 10.0 * scale, ring);
            k.circle((name, 0, 1), center, 8.0 * scale, fill);
            let pen = 1.6 * scale;
            match kind {
                Badge::Done => {
                    let check = [icon(20.0, 6.0, scale), icon(9.0, 17.0, scale), icon(4.0, 12.0, scale)];
                    let drawn = partial_path(&check, stroke);
                    if drawn.len() > 1 {
                        k.lines((name, 0, 2), &[&drawn], pen, ink);
                    }
                }
                Badge::Warnings => {
                    k.lines((name, 0, 2), &[&[icon(12.0, 6.5, scale), icon(12.0, 13.0, scale)]], pen, ink);
                    k.circle((name, 0, 3), icon(12.0, 17.5, scale), 0.95 * scale, ink);
                }
                _ => {
                    let one: &[(f32, f32)] = &[icon(17.0, 7.0, scale), icon(7.0, 17.0, scale)];
                    let two: &[(f32, f32)] = &[icon(7.0, 7.0, scale), icon(17.0, 17.0, scale)];
                    k.lines((name, 0, 2), &[one, two], pen, ink);
                }
            }
        });
    }
}

// Returns the app logo picture, in colour or gray, with the rail's rounded corners.
fn logo_look(gray: bool, radius: f32) -> Option<ImageLook> {
    let bytes = icon_png()?;
    let mut look = ImageLook::of(Source::Embedded { key: "setup-logo", bytes });
    (look.fit, look.radius, look.gray) = (Fit::Fill, Corners::all(radius), gray);
    Some(look)
}

// Paints the left rail: the stepper or error tag on top, then logo, badge, name and identity below.
fn paint_rail(k: &mut Kit, rail_rect: Rect, rail: &Rail) {
    let x = rail_rect.x + RAIL_PAD_X;
    let y = rail_rect.y + RAIL_PAD_TOP;
    let shade = |alpha: f32| scrim_color(alpha);
    let top_band = Rect { h: 170.0, ..rail_rect };
    k.gradient(("rail-shade", 0, 0), top_band, true, &[(0.0, shade(0.30)), (1.0, shade(0.0))]);
    let bottom_band = Rect { y: rail_rect.y + rail_rect.h - 190.0, h: 190.0, ..rail_rect };
    k.gradient(("rail-shade", 0, 1), bottom_band, true, &[(0.0, shade(0.0)), (1.0, shade(0.36))]);
    if rail.error {
        k.circle(("rail-error", 0, 0), (x + DOT / 2.0, y + STEP_ROW / 2.0), DOT / 2.0, DANGER);
        paint_label(k, ("rail-error", 0, 1), (x, y), "Error", DANGER);
    } else if let Some(step) = rail.step {
        paint_stepper(k, x, y, step, rail.progress.clamp(0.0, 1.0));
    }

    const LOGO: f32 = 34.0;
    const NAME_H: f32 = 21.0;
    const IDENT_H: f32 = 15.0;
    let block_h = LOGO + 11.0 + NAME_H + IDENT_H;
    let top = rail_rect.y + rail_rect.h - RAIL_PAD_BOTTOM - block_h;
    let logo_rect = Rect { x, y: top, w: LOGO, h: LOGO };
    if let (Some(color), Some(gray)) = (logo_look(false, 9.0), logo_look(true, 9.0)) {
        let muted = k.tween(("rail-logo", 0, 0), motion::flag(rail.muted), Spec::new(700, Curve::Out));
        k.image(("rail-logo", 0, 1), logo_rect, color, 1.0);
        k.image(("rail-logo", 0, 2), logo_rect, gray, 0.8 * muted);
        k.rect(("rail-logo", 0, 3), logo_rect, with_alpha(BLACK, 0.15 * muted), 9.0);
    }
    paint_badge(k, (logo_rect.x + LOGO - 3.0, logo_rect.y + LOGO - 3.0), rail.badge);
    let name = line(crate::consts::PRODUCT_NAME, semibold(15.5), WHITE);
    k.text(("rail-name", 0, 0), x, top + LOGO + 11.0, name, true);
    let ident = line(&rail.identity, sans(text::SM), with_alpha(WHITE, 0.88));
    k.text(("rail-ident", 0, 0), x, top + LOGO + 11.0 + NAME_H, ident, true);
}

// Lays out a screen with the backdrop, titlebar and left rail, returning the body's column in the panel beside it.
pub fn split(k: &mut Kit, mood: Mood, closable: bool, rail: &Rail) -> Col {
    let (w, h) = k.size;
    let window = Rect { x: 0.0, y: 0.0, w, h };
    let panel = Rect { x: RAIL_W, y: 0.0, w: w - RAIL_W, h };
    paint_backdrop(k, window, panel, mood);
    let rail_rect = Rect { x: 0.0, y: 0.0, w: RAIL_W, h };
    k.caption = vec![rail_rect, Rect { h: 42.0, ..panel }];
    minimize_button(k, window);
    close_button(k, window, closable);
    paint_rail(k, rail_rect, rail);
    k.set_closable(closable);
    Col { x: panel.x + PANEL_PAD_X, y: PANEL_PAD_TOP, w: panel.w - 2.0 * PANEL_PAD_X, bottom: h - PANEL_PAD_BOTTOM }
}

// Lays out the compact update window with its blurred wallpaper, dim and titlebar, returning the padded body.
pub fn compact(k: &mut Kit, dim: f32, closable: bool, pads: (f32, f32, f32)) -> Col {
    let (w, h) = k.size;
    let window = Rect { x: 0.0, y: 0.0, w, h };
    k.rect(("backdrop", 0, 0), window, BG, 0.0);
    k.image(("backdrop", 0, 1), expand(window, 30.0), wall_look(6.7, false, (0.20, 0.40)), 1.0);
    k.gradient(("backdrop", 0, 2), window, false, &[(0.0, scrim_color(0.60)), (1.0, scrim_color(0.88))]);
    let dim = k.tween(("splash-dim", 0, 0), dim, Spec::new(900, Curve::Out));
    k.rect(("backdrop", 0, 3), window, scrim_color(dim), 0.0);
    k.caption = vec![Rect { h: 42.0, ..window }];
    minimize_button(k, window);
    close_button(k, window, closable);
    k.set_closable(closable);
    let (pad_x, pad_top, pad_bottom) = pads;
    Col { x: pad_x, y: pad_top, w: w - 2.0 * pad_x, bottom: h - pad_bottom }
}

// ------------ Shared Widgets ------------
// Text, cards, checkboxes, the folder field, the buttons, the percent figure and the progress bar, laid top-down in a
// column the way the screens read, with the button row at its bottom.

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Col {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub bottom: f32,
}

impl Col {
    // Moves the column's cursor down by the given amount.
    pub fn space(&mut self, amount: f32) {
        self.y += amount;
    }

    // Returns the height left between the cursor and the column's bottom.
    pub fn available(&self) -> f32 {
        self.bottom - self.y
    }

    // Returns the column narrowed from both sides by the given padding, starting at the cursor.
    fn inset(&self, pad: f32) -> Col {
        Col { x: self.x + pad, y: self.y + pad, w: self.w - 2.0 * pad, bottom: self.bottom - pad }
    }
}

// Adds a semibold page title after the given gap.
pub fn page_title(k: &mut Kit, c: &mut Col, title: &str) {
    c.space(PAGE_TITLE_GAP);
    let look = plain_wrapped(title, semibold(PAGE_TITLE_SIZE), WHITE, c.w);
    let (_, height) = k.text(("page-title", 0, 0), c.x, c.y, look, true);
    c.space(height);
}

// Adds a wrapping paragraph no wider than the given width or the column.
pub fn paragraph(k: &mut Kit, c: &mut Col, id: Id, body: &str, size: f32, color: Color, max_width: f32) {
    let look = wrapped(body, sans(size), color, max_width.min(c.w), 1.55);
    let (_, height) = k.text((id.0, id.1, 0), c.x, c.y, look, true);
    c.space(height);
}

// Adds a small line of text in the given colour, wrapping at the column.
pub fn caption(k: &mut Kit, c: &mut Col, id: Id, body: &str, color: Color) {
    let (_, height) = k.text((id.0, id.1, 0), c.x, c.y, plain_wrapped(body, sans(12.0), color, c.w), true);
    c.space(height);
}

// Returns the small upper-case caption look in muted text.
fn meta_look(label: &str, width: f32) -> TextLook {
    TextLook { tracking_em: 0.04, ..plain_wrapped(&label.to_uppercase(), sans(text::MICRO), tx(0.55), width) }
}

// Adds a small upper-case caption in muted text.
pub fn meta_label(k: &mut Kit, c: &mut Col, id: Id, label: &str) {
    let (_, height) = k.text((id.0, id.1, 0), c.x, c.y, meta_look(label, c.w), true);
    c.space(height);
}

// Returns the bullet text look for a row of the given width.
fn bullet_look(body: &str, width: f32) -> TextLook {
    wrapped(body, sans(text::MD), tx(0.72), width - 16.0, 1.5)
}

// Returns the height of a bullet row of the given width.
fn bullet_height(k: &mut Kit, body: &str, width: f32) -> f32 {
    k.measure(&bullet_look(body, width)).1.max(text::MD * 1.5)
}

// Adds a row with a coloured dot and wrapping text beside it.
pub fn bullet_row(k: &mut Kit, c: &mut Col, id: Id, color: Color, body: &str) {
    let line_h = text::MD * 1.5;
    k.circle((id.0, id.1, 0), (c.x + 3.0, c.y + line_h / 2.0), 3.0, color);
    let (_, height) = k.text((id.0, id.1, 1), c.x + 6.0 + ITEM_GAP + 10.0, c.y, bullet_look(body, c.w), true);
    c.space(height.max(line_h));
}

#[derive(Clone, Copy, PartialEq)]
pub enum Tone {
    Notice,
    Danger,
    Plain,
}

impl Tone {
    // Returns the border and fill colours for this card tone.
    fn colors(self) -> (Color, Color) {
        match self {
            Tone::Notice => (with_alpha(NOTICE, 0.26), with_alpha(NOTICE, 0.06)),
            Tone::Danger => (with_alpha(DANGER, 0.24), with_alpha(DANGER, 0.06)),
            Tone::Plain => (tx(0.12), tx(0.04)),
        }
    }
}

// Draws a rounded card in the given tone and padding around the body, which lays out in the card's own column.
pub fn card(
    k: &mut Kit,
    c: &mut Col,
    id: Id,
    tone: Tone,
    pad: f32,
    overflow: f32,
    body: impl FnOnce(&mut Kit, &mut Col),
) {
    let (stroke, fill) = tone.colors();
    let slot = (id.0, id.1, 0);
    let top = c.y;
    k.boxed(slot, Rect { x: c.x, y: top, w: c.w + overflow, h: 0.0 }, Fill::Solid(fill), Some((1.0, stroke)), 8.0);
    let mut inner = c.inset(pad + 1.0);
    body(k, &mut inner);
    let height = inner.y - top + pad + 1.0;
    k.boxed(slot, Rect { x: c.x, y: top, w: c.w + overflow, h: height }, Fill::Solid(fill), Some((1.0, stroke)), 8.0);
    c.space(height);
}

// Returns the detail text look used for error details at the given width.
fn detail_look(body: &str, width: f32) -> TextLook {
    wrapped(body, mono(text::SM), tx(0.60), width, 17.0 / text::SM)
}

// Draws a card with a caption and scrollable text for details like errors.
pub fn detail_box(k: &mut Kit, c: &mut Col, id: Id, tone: Tone, label: &str, body: &str, max_height: f32) {
    card(k, c, id, tone, 12.0, 0.0, |k, card| {
        meta_label(k, card, (id.0, id.1 + 1), label);
        card.space(5.0);
        let look = detail_look(body, card.w);
        let (_, height) = k.measure(&look);
        let view = Rect { x: card.x, y: card.y, w: card.w, h: height.min(max_height) };
        k.scroll((id.0, id.1, 2), view, height, |k| {
            k.text((id.0, id.1, 3), view.x, view.y, look, true);
        });
        card.space(view.h);
    });
}

// Returns a checkbox's size for its label.
pub fn checkbox_size(k: &mut Kit, label: &str) -> (f32, f32) {
    let (w, h) = k.measure(&line(label, sans(text::BASE), WHITE));
    (17.0 + 11.0 + w, 17.0f32.max(h))
}

// Draws an animated checkbox with its label at the given corner, flipping the value when clicked.
pub fn checkbox(k: &mut Kit, id: Id, at: (f32, f32), checked: &mut bool, label: &str) -> f32 {
    const BOX: f32 = 17.0;
    const GAP: f32 = 11.0;
    const RADIUS: f32 = 4.0;
    let (w, h) = checkbox_size(k, label);
    let rect = Rect { x: at.0, y: at.1, w, h };
    let access = Access { checked: Some(*checked), ..Access::new(Role::Checkbox, label) };
    let response = k.hit((id.0, id.1, 0), rect, 0.0, Sense::Click, access);
    if response.clicked {
        *checked = !*checked;
    }
    let on = motion::flag(*checked);
    let hover = k.tween((id.0, id.1, 10), motion::flag(response.hovered), Spec::plain(150));
    let fill = k.tween((id.0, id.1, 11), on, Spec::new(160, Curve::Ease));
    let pop = k.tween((id.0, id.1, 12), on, Spec::new(380, Curve::Spring));
    let draw_spec = if *checked { Spec::new(280, Curve::InOut).after(80) } else { Spec::new(120, Curve::Ease) };
    let draw = k.tween((id.0, id.1, 13), on, draw_spec);
    let scale = if *checked && !motion::reduced() { 0.9 + 0.1 * pop } else { 1.0 };
    let center = (rect.x + BOX / 2.0, rect.y + rect.h / 2.0);
    let box_rect = centred_on(center, BOX * scale, BOX * scale);
    let idle_border = tx(0.32 + 0.23 * hover);
    let fill_color = lerp_color(with_alpha(WHITE, 14.0 * hover / 255.0), WHITE, fill);
    let border = lerp_color(idle_border, WHITE, fill);
    k.boxed((id.0, id.1, 1), box_rect, Fill::Solid(fill_color), Some((1.0, border)), RADIUS);
    let origin = (center.0 - 5.5 * scale, center.1 - 4.5 * scale);
    let at = |x: f32, y: f32| (origin.0 + x * scale, origin.1 + y * scale);
    let points = partial_path(&[at(1.5, 4.6), at(4.5, 7.5), at(9.5, 1.5)], draw);
    if draw > 0.001 && points.len() > 1 {
        k.lines((id.0, id.1, 2), &[&points], 2.0 * scale, INK);
    }
    let look = line(label, sans(text::BASE), lerp_color(tx(0.90), WHITE, hover));
    let (_, text_h) = k.measure(&look);
    k.text((id.0, id.1, 3), rect.x + BOX + GAP, center.1 - text_h / 2.0, look, false);
    k.focus_ring((id.0, id.1, 4), box_rect, RADIUS, response.ring);
    h
}

#[derive(Clone, Copy)]
pub struct Pill {
    text: Color,
    text_hover: Color,
    fill: Color,
    fill_hover: Color,
    stroke: Color,
    stroke_hover: Color,
    pad: f32,
    height: f32,
    min_width: f32,
}

// Returns the outlined, see-through pill style with the given padding and size.
fn secondary_pill(pad: f32, height: f32, min_width: f32) -> Pill {
    Pill {
        text: tx(0.78),
        text_hover: WHITE,
        fill: tx(0.0),
        fill_hover: tx(0.06),
        stroke: tx(0.20),
        stroke_hover: tx(0.34),
        pad,
        height,
        min_width,
    }
}

// Returns the outlined button every action but Uninstall uses.
pub fn secondary() -> Pill {
    secondary_pill(20.0, 38.0, 0.0)
}

// Returns the outlined secondary button no narrower than the given width.
pub fn wide_secondary(min_width: f32) -> Pill {
    secondary_pill(20.0, 38.0, min_width)
}

// Returns the red-tinted button for destructive actions such as Uninstall.
pub fn danger() -> Pill {
    Pill {
        text: DANGER_TEXT,
        text_hover: DANGER_TEXT,
        fill: with_alpha(DANGER, 0.09),
        fill_hover: with_alpha(DANGER, 0.18),
        stroke: with_alpha(DANGER, 0.70),
        stroke_hover: with_alpha(DANGER, 0.95),
        pad: 24.0,
        height: 38.0,
        min_width: 0.0,
    }
}

// Returns a pill button's width for its label.
pub fn pill_width(k: &mut Kit, label: &str, pill: Pill) -> f32 {
    let (w, _) = k.measure(&line(label, semibold(text::BODY), WHITE));
    (w + pill.pad * 2.0).max(pill.min_width)
}

// Draws a rounded button in the given pill colours at its top-left corner, with hover and press motion.
pub fn pill_button(k: &mut Kit, id: Id, at: (f32, f32), label: &str, pill: Pill, sense: Sense) -> Resp {
    let w = pill_width(k, label, pill);
    let rect = Rect { x: at.0, y: at.1, w, h: pill.height };
    let response = k.hit((id.0, id.1, 0), rect, 8.0, sense, Access::new(Role::Button, label));
    let enabled = sense == Sense::Click;
    let t = k.tween((id.0, id.1, 10), motion::flag(enabled && response.hovered), Spec::plain(150));
    let pressed = k.tween((id.0, id.1, 11), motion::flag(enabled && response.pressed), Spec::plain(120));
    let shown = if motion::reduced() {
        rect
    } else {
        centred_on(
            (rect.x + w / 2.0, rect.y + pill.height / 2.0),
            w * (1.0 - 0.03 * pressed),
            pill.height * (1.0 - 0.03 * pressed),
        )
    };
    k.faded(if enabled { 1.0 } else { 0.5 }, |k| {
        let fill = Fill::Solid(lerp_color(pill.fill, pill.fill_hover, t));
        k.boxed((id.0, id.1, 1), shown, fill, Some((1.0, lerp_color(pill.stroke, pill.stroke_hover, t))), 8.0);
        let look = line(label, semibold(text::BODY), lerp_color(pill.text, pill.text_hover, t));
        let (tw, th) = k.measure(&look);
        let center = (shown.x + shown.w / 2.0, shown.y + shown.h / 2.0);
        k.text((id.0, id.1, 2), center.0 - tw / 2.0, center.1 - th / 2.0, look, false);
        k.focus_ring((id.0, id.1, 3), shown, 8.0, response.ring);
    });
    response
}

// Returns a text link's size for its label.
pub fn link_size(k: &mut Kit, label: &str) -> (f32, f32) {
    let (w, h) = k.measure(&line(label, sans(12.0), WHITE));
    (w, h + 4.0)
}

// Draws an underlined text link at its top-left corner that brightens on hover.
pub fn link(k: &mut Kit, id: Id, at: (f32, f32), label: &str) -> Resp {
    let (w, h) = link_size(k, label);
    let rect = Rect { x: at.0, y: at.1, w, h };
    let response = k.hit((id.0, id.1, 0), rect, 2.0, Sense::Click, Access::new(Role::Link, label));
    let hovered = response.hovered;
    k.text((id.0, id.1, 1), rect.x, rect.y, line(label, sans(12.0), if hovered { tx(0.85) } else { tx(0.60) }), false);
    let underline = Rect { x: rect.x, y: rect.y + h - 1.5, w, h: 1.0 };
    k.rect((id.0, id.1, 2), underline, if hovered { tx(0.55) } else { tx(0.28) }, 0.0);
    k.focus_ring((id.0, id.1, 3), rect, 2.0, response.ring);
    response
}

// Returns the large percent figure and its small sign.
fn percent_looks(percent: f32) -> (TextLook, TextLook) {
    let figure = (percent.max(0.0).round() as i32).to_string();
    (line(&figure, semibold(28.0), WHITE), line("%", sans(14.0), tx(0.55)))
}

// Returns the percent figure's width and height.
pub fn percent_size(k: &mut Kit, percent: f32) -> (f32, f32) {
    let (figure, sign) = percent_looks(percent);
    let (fw, fh) = k.measure(&figure);
    let (sw, sh) = k.measure(&sign);
    (fw + sw, fh.max(sh))
}

// Draws a percent as a large figure with a smaller, dimmer percent sign, both resting on the given bottom line.
pub fn percent_figure(k: &mut Kit, id: Id, x: f32, bottom: f32, percent: f32) {
    let (figure, sign) = percent_looks(percent);
    let (fw, fh) = k.measure(&figure);
    let (_, sh) = k.measure(&sign);
    k.text((id.0, id.1, 0), x, bottom - fh, figure, true);
    k.text((id.0, id.1, 1), x + fw, bottom - sh, sign, false);
}

// Returns how far down a block of the given height sits in the space left above a reserved strip.
pub fn float_space(c: &Col, reserve: f32, share: f32, height: f32) -> f32 {
    ((c.available() - reserve - height) * share).max(0.0)
}

pub const BAR_STEADY: Spec = Spec::new(160, Curve::Linear);

// Draws the progress bar with an eased fill and sheen, or a sliding band when the fraction is negative.
pub fn progress_bar(k: &mut Kit, c: &mut Col, id: Id, fraction: f32, spec: Spec) {
    const HEIGHT: f32 = 6.0;
    const RADIUS: f32 = 3.0;
    let rect = Rect { x: c.x, y: c.y, w: c.w, h: HEIGHT };
    c.space(HEIGHT);
    k.rect((id.0, id.1, 0), rect, tx(0.10), RADIUS);
    let access = Access {
        value: (fraction >= 0.0).then(|| peebify_ui::event::Value::Number {
            now: f64::from(fraction.clamp(0.0, 1.0) * 100.0),
            min: 0.0,
            max: 100.0,
            step: 1.0,
        }),
        ..Access::new(Role::ProgressBar, "Progress")
    };
    k.set_access((id.0, id.1, 0), access);
    if fraction < 0.0 {
        let width = rect.w * 0.3;
        let travel = rect.w + width;
        let t = ((k.now % 1.4) / 1.4) as f32;
        let x = rect.x - width + travel * t;
        let left = x.max(rect.x);
        let right = (x + width).min(rect.x + rect.w);
        let band = Rect { x: left, y: rect.y, w: (right - left).max(0.0), h: HEIGHT };
        k.rect((id.0, id.1, 1), band, if band.w > 0.5 { WHITE } else { tx(0.0) }, RADIUS);
        k.busy();
        return;
    }
    let eased = k.tween((id.0, id.1, 10), fraction.clamp(0.0, 1.0), spec);
    let fill = Rect { w: (rect.w * eased).max(rect.w * 0.015).max(HEIGHT), ..rect };
    k.rect((id.0, id.1, 2), fill, WHITE, RADIUS);
    if motion::reduced() {
        return;
    }
    let band = fill.w * 0.35;
    let t = ((k.now % 1.6) / 1.6) as f32;
    let x = fill.x + band * (-1.0 + 3.86 * Curve::Sine.at(t));
    let clip = Rect { x: fill.x + 1.0, w: (fill.w - 2.0).max(0.0), ..fill };
    k.group((id.0, id.1, 3), clip, Some(0.0), |k, _| {
        let sheen = Rect { x, y: fill.y, w: band, h: HEIGHT };
        let stops = [(0.0, with_alpha(INK, 0.0)), (0.5, with_alpha(INK, 0.22)), (1.0, with_alpha(INK, 0.0))];
        k.gradient((id.0, id.1, 4), sheen, false, &stops);
    });
    k.busy();
}

// Returns the top of the button row at the column's bottom.
pub fn action_top(c: &Col) -> f32 {
    c.bottom - ACTION_ROW
}

// Returns the top of an item of the given height centred in the button row.
pub fn action_center(c: &Col, height: f32) -> f32 {
    action_top(c) + (ACTION_ROW - height) / 2.0
}

#[cfg(test)]
mod tests {
    use super::*;

    struct ClosesOnceShown(u32);

    impl View for ClosesOnceShown {
        fn frame(&mut self, k: &mut Kit) {
            k.text(("probe", 0, 0), 20.0, 20.0, line("Setup", semibold(16.0), WHITE), true);
            self.0 += 1;
            if k.shown() {
                k.close();
            }
        }

        fn code(&self) -> i32 {
            7
        }
    }

    #[test]
    fn a_window_with_text_draws_its_first_screen_shows_and_returns_its_code() {
        let began = Instant::now();
        let result = run_window("Peebify Setup Test", (320.0, 160.0), Box::new(|_| Box::new(ClosesOnceShown(0))));
        assert_eq!(result, Ok(7));
        assert!(began.elapsed() < OPEN_LIMIT, "the window showed only after {:?}", began.elapsed());
    }

    struct SplitProbe;

    impl View for SplitProbe {
        fn frame(&mut self, k: &mut Kit) {
            let rail = Rail {
                step: Some(Step::Setup),
                progress: 0.0,
                error: false,
                muted: false,
                badge: Badge::None,
                identity: String::new(),
            };
            split(k, Mood::CALM, true, &rail);
        }

        fn code(&self) -> i32 {
            7
        }
    }

    #[test]
    fn the_titlebar_buttons_take_clicks_while_the_strip_beside_them_drags() {
        use windows::core::w;
        use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT, WPARAM};
        use windows::Win32::Graphics::Gdi::ClientToScreen;
        use windows::Win32::UI::WindowsAndMessaging::{
            FindWindowW, GetClientRect, IsWindowVisible, PostMessageW, SendMessageW, WM_CLOSE, WM_NCHITTEST,
        };
        let title = "Peebify Setup Hit Test";
        let (told, heard) = std::sync::mpsc::channel();
        let prober = std::thread::spawn(move || {
            let hwnd = loop {
                let found = unsafe { FindWindowW(None, w!("Peebify Setup Hit Test")) }.unwrap_or_default();
                if !found.0.is_null() && unsafe { IsWindowVisible(found) }.as_bool() {
                    break found;
                }
                std::thread::sleep(Duration::from_millis(20));
            };
            std::thread::sleep(Duration::from_millis(800));
            let mut client = RECT::default();
            let _ = unsafe { GetClientRect(hwnd, &mut client) };
            let scale = (client.right - client.left) as f32 / 820.0;
            let ask = |x: f32, y: f32| {
                let mut at = POINT { x: (x * scale) as i32, y: (y * scale) as i32 };
                let _ = unsafe { ClientToScreen(hwnd, &mut at) };
                let lparam = ((at.y as isize & 0xFFFF) << 16) | (at.x as isize & 0xFFFF);
                unsafe { SendMessageW(HWND(hwnd.0), WM_NCHITTEST, Some(WPARAM(0)), Some(LPARAM(lparam))) }.0
            };
            let answers = (ask(795.0, 21.0), ask(765.0, 21.0), ask(500.0, 21.0), ask(100.0, 100.0));
            let _ = unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) };
            let _ = told.send(answers);
        });
        let result = run_window(title, (820.0, 540.0), Box::new(|_| Box::new(SplitProbe)));
        let _ = prober.join();
        assert_eq!(result, Ok(7));
        let (close, minimize, strip, rail) = heard.recv().expect("the probe's answers");
        let (client, caption) = (1isize, 2isize);
        assert_eq!((close, minimize, strip, rail), (client, client, caption, caption));
    }

    #[test]
    fn curves_start_at_zero_end_at_one_and_the_spring_overshoots() {
        for curve in [Curve::Linear, Curve::Ease, Curve::Out, Curve::Spring, Curve::InOut, Curve::Sine] {
            assert_eq!(curve.at(0.0), 0.0);
            assert_eq!(curve.at(1.0), 1.0);
            assert_eq!(curve.at(-3.0), 0.0);
        }
        assert!((0..16).map(|t| Curve::Spring.at(t as f32 / 16.0)).any(|v| v > 1.0));
        assert!((Curve::Sine.at(0.5) - 0.5).abs() < 0.01);
    }

    #[test]
    fn a_tween_starts_at_its_first_target_and_turns_back_from_where_it_stands() {
        let spec = Spec::new(1000, Curve::Linear);
        let first = motion::retarget(None, 0.3, spec, 0.0, false);
        assert_eq!(first.value(0.0, false), 0.3);
        assert!(!first.running(0.0, true) || first.value(0.0, true) == 0.3);
        let rising = motion::retarget(Some(motion::retarget(None, 0.0, spec, 0.0, false)), 1.0, spec, 1.0, false);
        assert!((rising.value(1.5, false) - 0.5).abs() < 1e-4);
        let back = motion::retarget(Some(rising), 0.0, spec, 1.5, false);
        assert!((back.value(1.5, false) - 0.5).abs() < 1e-4);
        assert!(back.running(2.0, false) && !back.running(2.6, false));
    }

    #[test]
    fn with_animations_off_tweens_become_short_fades_but_hover_keeps_its_time() {
        let spring = Spec::new(600, Curve::Spring).after(300);
        assert!((spring.total(true) - 0.16).abs() < 1e-6);
        assert!((spring.total(false) - 0.9).abs() < 1e-6);
        assert!((Spec::plain(150).total(true) - 0.15).abs() < 1e-6);
        assert_eq!(Spec::new(0, Curve::Linear).after(180).total(true), 0.18);
    }

    #[test]
    fn colours_blend_through_their_premultiplied_parts() {
        assert_eq!(lerp_color(tx(0.40), WHITE, 0.0), tx(0.40));
        assert_eq!(lerp_color(tx(0.40), WHITE, 1.0), WHITE);
        let clear_to_white = lerp_color(with_alpha(WHITE, 0.0), WHITE, 0.5);
        assert_eq!((clear_to_white.r, clear_to_white.a), (255, 0.5));
        assert_eq!(tx(0.55), Color { r: 0xe9, g: 0xe9, b: 0xed, a: 0.55 });
    }

    #[test]
    fn a_partial_check_mark_stops_part_way_along_its_length() {
        let points = [(0.0, 0.0), (10.0, 0.0), (10.0, 10.0)];
        assert_eq!(partial_path(&points, 0.0), vec![(0.0, 0.0)]);
        assert_eq!(partial_path(&points, 0.25), vec![(0.0, 0.0), (5.0, 0.0)]);
        assert_eq!(partial_path(&points, 1.0), points.to_vec());
    }

    #[test]
    fn titlebar_buttons_sit_in_from_the_right_edge() {
        let window = Rect { x: 0.0, y: 0.0, w: 820.0, h: 540.0 };
        assert_eq!(titlebar_button_rect(window, 0.0), Rect { x: 780.0, y: 9.0, w: 30.0, h: 24.0 });
        assert_eq!(titlebar_button_rect(window, 1.0), Rect { x: 750.0, y: 9.0, w: 30.0, h: 24.0 });
        let grown = wall_rect(window, 1.08);
        assert!((grown.x + 32.8).abs() < 1e-3 && (grown.w - 885.6).abs() < 1e-3);
    }

    #[test]
    fn polylines_become_path_data_from_their_own_corner() {
        let one: &[(f32, f32)] = &[(10.0, 20.0), (14.5, 20.0)];
        let two: &[(f32, f32)] = &[(10.0, 24.0), (12.0, 22.0)];
        assert_eq!(path_data(&[one, two], (9.0, 19.0)), "M1.000 1.000 L5.500 1.000 M1.000 5.000 L3.000 3.000");
    }

    #[test]
    fn a_floating_block_takes_its_share_of_the_room_left_and_never_less_than_none() {
        let body = Col { x: 350.0, y: 100.0, w: 432.0, bottom: 510.0 };
        assert_eq!(float_space(&body, ACTIONS_RESERVE, 0.5, 52.0), 150.0);
        assert_eq!(float_space(&body, 34.0, 1.0, 53.0), 323.0);
        assert_eq!(float_space(&body, ACTIONS_RESERVE, 0.5, 900.0), 0.0);
        assert_eq!(action_top(&body), 472.0);
        assert_eq!(action_center(&body, 20.0), 481.0);
    }

    #[test]
    fn the_body_column_sits_inside_the_panel_padding() {
        let inner =
            Col { x: RAIL_W + PANEL_PAD_X, y: PANEL_PAD_TOP, w: WINDOW.0 - RAIL_W - 2.0 * PANEL_PAD_X, bottom: 510.0 };
        assert_eq!((inner.x, inner.w, inner.x + inner.w), (350.0, 432.0, 782.0));
        let card = inner.inset(16.0);
        assert_eq!((card.x, card.y, card.w), (366.0, 50.0, 400.0));
    }
}
