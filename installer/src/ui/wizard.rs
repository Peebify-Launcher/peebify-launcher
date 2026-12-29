// ------------ Install Wizard ------------
// The install window: Welcome, Preferences, Progress, then Done, a warnings page or Failed with Retry.
// The folder is checked and picked on background threads and the install itself runs on a worker thread.

use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

use peebify_ui::event::{Access, Role};
use peebify_ui::look::Fill;
use peebify_ui::runs::Trim;
use peebify_ui::text::TextLook;
use peebify_ui::{Color, Rect};

use crate::consts;
use crate::install::{human_bytes, launch_app, per_user_install, perform_install, required_bytes, InstallOptions};
use crate::msg::{Cancel, EngineEvent};
use crate::paths;
use crate::payload::Payload;
use crate::ui::{self, Col, Kit, Sense};

const TITLE: &str = "Peebify Launcher Setup";

// Opens the setup window for the given payload and returns its exit code.
pub fn run(payload: Payload) -> Result<i32, String> {
    ui::run_window(TITLE, ui::WINDOW, Box::new(move |thread| Box::new(WizardApp::new(payload, ui::waker(thread)))))
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Page {
    Welcome,
    Options,
    Progress,
    Done,
}

#[derive(Clone, Copy, PartialEq, Hash, Debug)]
enum Screen {
    Welcome,
    Options,
    Progress,
    Done,
    Warnings,
    Failed,
}

struct WizardApp {
    payload: Payload,
    page: Page,
    install_dir: PathBuf,
    picker: Option<mpsc::Receiver<Option<PathBuf>>>,
    installed: Option<PathBuf>,
    moving: Option<PathBuf>,
    desktop_shortcut: bool,
    launch_after: bool,
    rx: Option<mpsc::Receiver<EngineEvent>>,
    cancel: Cancel,
    cancelling: bool,
    committed: bool,
    pacer: ui::Pacer,
    warnings: Vec<String>,
    error: Option<String>,
    launcher_running: bool,
    running_checked_at: Option<std::time::Instant>,
    copied: ui::Copied,
    launched_at: Option<std::time::Instant>,
    stay_open: bool,
    target_check: Option<(std::time::Instant, TargetCheck)>,
    target_job: Option<mpsc::Receiver<TargetCheck>>,
    code: i32,
    waker: ui::Waker,
}

struct TargetCheck {
    refusal: Option<&'static str>,
    free: Option<u64>,
    needed: u64,
    foreign: bool,
    asks: bool,
}

impl TargetCheck {
    // Tells whether the folder holds files setup would replace or its drive lacks the space needed.
    fn blocks_install(&self) -> bool {
        self.refusal.is_some() || self.free.is_some_and(|free| free < self.needed)
    }

    // Returns the not enough space message, or nothing when the drive has room.
    fn short_of_space(&self) -> Option<String> {
        match self.free {
            Some(free) if free < self.needed => Some(format!(
                "Setup needs about {}, but this drive only has {} free",
                human_bytes(self.needed),
                human_bytes(free)
            )),
            _ => None,
        }
    }

    // Returns the needed and free size line, or nothing for a blocked folder or unknown free space.
    fn size_line(&self) -> Option<String> {
        if self.refusal.is_some() {
            return None;
        }
        let free = self.free.map(human_bytes)?;
        Some(format!("{} · {free} free", human_bytes(self.needed)))
    }
}

const COLLIDES: &str = "Setup would replace files in this folder, so move them first or choose another folder";

// Checks whether setup may use the install folder, its free space, files of others in it and whether starts ask.
fn compute_target_check(dir: &Path, estimated_size_kb: u64) -> TargetCheck {
    let collides = !crate::swap::foreign_collisions(dir, &crate::swap::expected_top_names()).is_empty();
    let refused = paths::may_install_into(dir).err().map(|refusal| refusal.message());
    let refusal = refused.or(collides.then_some(COLLIDES));
    let usable = refusal.is_none();
    TargetCheck {
        refusal,
        free: if usable { crate::win::free_space_bytes(dir) } else { None },
        needed: required_bytes(estimated_size_kb),
        foreign: usable && paths::is_foreign_non_empty(dir),
        asks: usable && !crate::win::starts_unasked(dir),
    }
}

// Tells whether a folder check was made and allows the install.
fn install_allowed(check: Option<&(std::time::Instant, TargetCheck)>) -> bool {
    check.is_some_and(|(_, check)| !check.blocks_install())
}

const TARGET_RECHECK: Duration = Duration::from_secs(2);
const CHECKING_FOLDER: &str = "Checking folder…";
const AUTO_CLOSE: Duration = Duration::from_secs(3);
const FOREIGN_NOTICE: &str = "This folder already has files in it, but uninstalling Peebify will only remove the \
                              files setup adds";
const ASKS_NOTE: &str = "Windows will ask for permission each time you open Peebify from this folder";
const WELCOME_TEXT: &str = "Choose Install to get started, or Customize to change the install folder and desktop \
                            shortcut";
const WARNINGS_TEXT: &str = "Peebify can still run, review the warnings above or open the logs for details";
const CANCEL_TOO_LATE: &str = "Setup is finishing up, so you can't cancel this step";

// Builds the note that the launcher already installed moves to the folder setup installs into.
fn moving_notice(old: &Path) -> String {
    format!("Setup will move {} here from {} and leave your games where they are", consts::PRODUCT_NAME, old.display())
}

// Returns the Welcome page's notices: the install that moves over, then files of others in the folder.
fn welcome_notices(moving: Option<String>, foreign: bool) -> Vec<String> {
    moving.into_iter().chain(foreign.then(|| FOREIGN_NOTICE.to_string())).collect()
}

// Returns the line under the folder on the Welcome card: a problem in red, else the size in gray.
fn card_line(blocker: Option<String>, size: Option<String>) -> Option<(String, Color)> {
    match (blocker, size) {
        (Some(blocker), _) => Some((blocker, ui::DANGER_TEXT)),
        (None, Some(size)) => Some((size, ui::tx(0.55))),
        (None, None) => None,
    }
}

// Returns the Done page's main button: the closing countdown, Launch, or Close once launched.
fn primary_label(countdown: Option<Duration>, can_launch: bool) -> String {
    match countdown {
        Some(left) => format!("Close ({})", (left.as_secs() + 1).min(AUTO_CLOSE.as_secs())),
        None if can_launch => "Launch".to_string(),
        None => "Close".to_string(),
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Escape {
    Back,
    Ignore,
    Close,
}

// Returns what Escape does on a screen: back from Preferences, nothing while installing, else close.
fn escape_action(screen: Screen) -> Escape {
    match screen {
        Screen::Options => Escape::Back,
        Screen::Progress => Escape::Ignore,
        _ => Escape::Close,
    }
}

// Returns the rail and backdrop mood for a screen.
fn rail_and_mood(screen: Screen, percent: f32, identity: String) -> (ui::Rail, ui::Mood) {
    let rail = ui::Rail { identity, ..Default::default() };
    let rail = match screen {
        Screen::Welcome | Screen::Options => ui::Rail { step: Some(ui::Step::Setup), ..rail },
        Screen::Progress => ui::Rail { step: Some(ui::Step::Install), progress: ui::bar_fraction(percent), ..rail },
        Screen::Done => ui::Rail { step: Some(ui::Step::Ready), badge: ui::Badge::Done, ..rail },
        Screen::Warnings => ui::Rail { step: Some(ui::Step::Ready), badge: ui::Badge::Warnings, ..rail },
        Screen::Failed => ui::Rail { error: true, muted: true, badge: ui::Badge::Failed, ..rail },
    };
    let mood = match screen {
        Screen::Welcome | Screen::Options | Screen::Warnings | Screen::Progress => ui::Mood::CALM,
        Screen::Done => ui::Mood::DONE,
        Screen::Failed => ui::Mood::FAILED,
    };
    (rail, mood)
}

// Returns the look of an install folder path, cut short with an ellipsis at the given width.
fn path_look(path: &str, width: f32) -> TextLook {
    TextLook { wrap: Some(width), trim: Trim::Ellipsis, ..ui::line(path, ui::mono(ui::text::MD), ui::tx(0.85)) }
}

// Draws an install folder path on one line of the given width, with the whole path on hover, returning its height.
fn path_line(k: &mut Kit, id: ui::Id, (x, y): (f32, f32), width: f32, path: &str) -> f32 {
    let look = path_look(path, width);
    let (w, h) = k.measure(&look);
    k.text((id.0, id.1, 5), x, y, look, true);
    let anchor = Rect { x, y, w: w.min(width), h };
    let hover = k.hit((id.0, id.1, 6), anchor, 0.0, Sense::Hover, Access::new(Role::Label, path));
    k.tooltip((id.0, id.1, 6), anchor, hover.hovered, path);
    h
}

// Returns the height of the folder card for the given column width and optional line.
fn path_card_height(k: &mut Kit, width: f32, label: &str, path: &str, line: Option<&(String, Color)>) -> f32 {
    let inner = width - 2.0 * 16.0;
    let meta = k.measure(&ui::meta_look(label, inner)).1;
    let shown = k.measure(&path_look(path, inner)).1;
    let extra =
        line.map_or(0.0, |(body, color)| 6.0 + k.measure(&ui::plain_wrapped(body, ui::sans(12.0), *color, inner)).1);
    2.0 * 16.0 + meta + 6.0 + shown + extra
}

// Draws the card naming the install folder, its path in full on hover and an optional size or problem line.
fn path_card(k: &mut Kit, c: &mut Col, id: ui::Id, label: &str, path: &str, line: Option<(String, Color)>) {
    ui::card(k, c, id, ui::Tone::Plain, 15.0, 0.0, |k, card| {
        ui::meta_label(k, card, (id.0, id.1 + 1), label);
        card.space(6.0);
        let height = path_line(k, id, (card.x, card.y), card.w, path);
        card.space(height);
        if let Some((line, color)) = line {
            card.space(6.0);
            ui::caption(k, card, (id.0, id.1 + 2), &line, color);
        }
    });
}

impl WizardApp {
    // Sets up the wizard on the Welcome page with the defaults and the per-user install that moves over, if any.
    fn new(payload: Payload, waker: ui::Waker) -> Self {
        let moving = per_user_install(None);
        Self {
            install_dir: paths::home_for(moving.as_deref()),
            picker: None,
            installed: crate::win::registered_install_location(),
            moving,
            desktop_shortcut: true,
            launch_after: true,
            page: Page::Welcome,
            rx: None,
            cancel: Cancel::default(),
            cancelling: false,
            committed: false,
            pacer: ui::Pacer::new(""),
            warnings: Vec::new(),
            error: None,
            launcher_running: false,
            running_checked_at: None,
            copied: ui::Copied::default(),
            launched_at: None,
            stay_open: false,
            target_check: None,
            target_job: None,
            code: crate::exit::OK,
            waker,
            payload,
        }
    }

    // Returns the screen to show, telling Done apart into success, warnings or failure.
    fn screen(&self) -> Screen {
        screen_of(self.page, self.error.is_some(), !self.warnings.is_empty())
    }

    // Tells whether the launcher is running, asking Windows at most every two seconds.
    fn launcher_running(&mut self) -> bool {
        let stale = self.running_checked_at.map(|t| t.elapsed() >= Duration::from_secs(2)).unwrap_or(true);
        if stale {
            self.launcher_running = !crate::win::pids_by_exe_name(&self.payload.manifest.main_binary).is_empty();
            self.running_checked_at = Some(std::time::Instant::now());
        }
        self.launcher_running
    }

    // Returns the install folder as text for the cards.
    fn target_path(&self) -> String {
        self.install_dir.display().to_string()
    }

    // Takes the folder picked in Windows' picker, once it closed with one, and checks that folder afresh.
    fn poll_picker(&mut self) {
        let Some(picked) = self.picker.as_ref().and_then(|picker| picker.try_recv().ok()) else {
            return;
        };
        self.picker = None;
        if let Some(dir) = picked {
            self.install_dir = dir;
            self.target_check = None;
            self.target_job = None;
        }
    }

    // Opens Windows' folder picker over the window, on its own thread so the window keeps drawing.
    fn browse(&mut self, k: &mut Kit) {
        let (tx, picker) = mpsc::channel();
        let (owner, beside, waker) = (k.hwnd(), self.install_dir.clone(), self.waker.clone());
        std::thread::spawn(move || {
            let _ = tx.send(crate::win::pick_folder(owner, &beside).map(|picked| paths::folder_in(&picked)));
            waker.wake();
        });
        self.picker = Some(picker);
    }

    // Returns the install that moves to the picked folder, the shared one before the per-user one, or none that stays.
    fn leaving(&self) -> Option<&Path> {
        let elsewhere = |dir: &&Path| !dir.as_os_str().eq_ignore_ascii_case(&self.install_dir);
        let (installed, moving) = (self.installed.as_deref(), self.moving.as_deref());
        installed.filter(elsewhere).or_else(|| moving.filter(elsewhere))
    }

    // Collects a finished folder check and starts a new one when the last is old.
    fn poll_target_check(&mut self, k: &mut Kit) {
        let received = self.target_job.as_ref().map(mpsc::Receiver::try_recv);
        match received {
            Some(Ok(check)) => {
                self.target_job = None;
                self.target_check = Some((std::time::Instant::now(), check));
            }
            Some(Err(mpsc::TryRecvError::Disconnected)) => self.target_job = None,
            Some(Err(mpsc::TryRecvError::Empty)) | None => {}
        }

        let due = self.target_check.as_ref().is_none_or(|(at, _)| at.elapsed() >= TARGET_RECHECK);
        if due && self.target_job.is_none() {
            let (tx, rx) = mpsc::channel();
            let dir = self.install_dir.clone();
            let estimated_size_kb = self.payload.manifest.estimated_size_kb;
            let waker = self.waker.clone();
            std::thread::spawn(move || {
                let _ = tx.send(compute_target_check(&dir, estimated_size_kb));
                waker.wake();
            });
            self.target_job = Some(rx);
        }
        if self.target_check.is_none() {
            k.wake_in(Duration::from_millis(100));
        }
    }

    // Tells whether Install may be pressed now.
    fn install_ready(&self) -> bool {
        install_allowed(self.target_check.as_ref())
    }

    // Returns the last folder check, once there is one.
    fn shown_check(&self) -> Option<&TargetCheck> {
        self.target_check.as_ref().map(|(_, check)| check)
    }

    // Starts the install on a worker thread with the chosen options and moves to Progress.
    fn start_install(&mut self) {
        let payload = self.payload.clone();
        let opts = InstallOptions {
            install_dir: self.install_dir.clone(),
            desktop_shortcut: self.desktop_shortcut,
            move_from: self.moving.clone(),
        };
        let cancel = self.cancel.clone();
        let first = if self.launcher_running() { "Closing the launcher…" } else { "Copying files…" };
        self.code = crate::exit::OK;
        self.page = Page::Progress;
        self.pacer = ui::Pacer::new(first);
        let rx = ui::spawn_engine(move |sink| perform_install(&payload, &opts, &cancel, sink));
        self.rx = Some(ui::forward(rx, self.waker.clone()));
    }

    // Clears the last run's result, cancel state and folder checks before another try.
    fn reset_run(&mut self) {
        self.error = None;
        self.committed = false;
        self.cancelling = false;
        self.cancel = Cancel::default();
        self.warnings.clear();
        self.target_check = None;
        self.target_job = None;
    }

    // Takes the engine's events, collecting warnings and moving to Welcome or Failed as they say.
    fn drain_events(&mut self) {
        while let Some(event) = ui::next_event(&mut self.rx, &mut self.pacer) {
            match event {
                EngineEvent::Warning(w) => self.warnings.push(w),
                EngineEvent::Committed => {
                    self.committed = true;
                    self.cancelling = false;
                }
                EngineEvent::Finished => self.pacer.finish(),
                EngineEvent::Cancelled => {
                    self.code = crate::exit::CANCELLED;
                    self.reset_run();
                    self.page = Page::Welcome;
                }
                EngineEvent::Failed(e) => {
                    self.code = crate::exit::FAILED;
                    self.error = Some(e);
                    self.page = Page::Done;
                }
                _ => {}
            }
        }
    }

    // Checks the folder again right away and reinstalls, or goes back to Welcome, which says what is in the way.
    fn retry(&mut self) {
        self.reset_run();
        let check = compute_target_check(&self.install_dir, self.payload.manifest.estimated_size_kb);
        let allowed = !check.blocks_install();
        self.target_check = Some((std::time::Instant::now(), check));
        if allowed {
            self.start_install();
        } else {
            self.page = Page::Welcome;
        }
    }
}

// Returns the screen for a page, telling Done apart into success, warnings or failure.
fn screen_of(page: Page, failed: bool, warned: bool) -> Screen {
    match page {
        Page::Welcome => Screen::Welcome,
        Page::Options => Screen::Options,
        Page::Progress => Screen::Progress,
        Page::Done if failed => Screen::Failed,
        Page::Done if warned => Screen::Warnings,
        Page::Done => Screen::Done,
    }
}

impl ui::View for WizardApp {
    // Draws the current screen with its rail and mood, and keeps the window open while installing.
    fn frame(&mut self, k: &mut Kit) {
        self.drain_events();
        if matches!(self.page, Page::Welcome | Page::Options) {
            self.poll_picker();
            self.poll_target_check(k);
        }
        match self.page {
            Page::Progress => {
                self.pacer.tick();
                if self.pacer.settled() {
                    self.page = Page::Done;
                }
                self.pacer.keep_time(k);
                k.wake_in(Duration::from_millis(80));
            }
            Page::Welcome | Page::Options => k.wake_in(Duration::from_secs(1)),
            Page::Done => {
                if self.error.is_none() {
                    self.start_launcher_once();
                }
            }
        }

        if k.escape() {
            match escape_action(self.screen()) {
                Escape::Back => self.page = Page::Welcome,
                Escape::Ignore => {}
                Escape::Close => k.close(),
            }
        }

        let screen = self.screen();
        let closable = screen != Screen::Progress;
        let identity = format!("Version {}", self.payload.manifest.version);
        let (rail, mood) = rail_and_mood(screen, self.pacer.percent(), identity);
        let mut c = ui::split(k, mood, closable, &rail);
        k.set_closable(closable && self.rx.is_none());
        match screen {
            Screen::Welcome => self.page_welcome(k, &mut c),
            Screen::Options => self.page_options(k, &mut c),
            Screen::Progress => self.page_progress(k, &mut c),
            Screen::Done => self.page_done(k, &mut c),
            Screen::Warnings => self.page_warnings(k, &mut c),
            Screen::Failed => self.page_failed(k, &mut c),
        }
    }

    // Returns the exit code the last install set.
    fn code(&self) -> i32 {
        self.code
    }
}

impl WizardApp {
    // Draws the Welcome page with its notices, the target folder card and the Install and Customize buttons.
    fn page_welcome(&mut self, k: &mut Kit, c: &mut Col) {
        ui::page_title(k, c, "Setup");

        let (foreign, blocker, size) = match self.shown_check() {
            Some(check) => {
                (check.foreign, check.refusal.map(str::to_string).or_else(|| check.short_of_space()), check.size_line())
            }
            None => (false, None, Some(CHECKING_FOLDER.to_string())),
        };
        let notices = welcome_notices(self.leaving().map(moving_notice), foreign);

        c.space(12.0);
        ui::paragraph(k, c, ("welcome-text", 0), WELCOME_TEXT, ui::text::BODY, ui::tx(0.68), 380.0);
        for (i, notice) in notices.iter().enumerate() {
            c.space(if i == 0 { 20.0 } else { 10.0 });
            ui::bullet_row(k, c, ("welcome-notice", i as u32), ui::NOTICE, notice);
        }

        let ok = self.install_ready();
        let path = self.target_path();
        let line = card_line(blocker, size);
        let height = path_card_height(k, c.w, "Install to", &path, line.as_ref());
        c.space(ui::float_space(c, ui::ACTIONS_RESERVE, 0.5, height));
        path_card(k, c, ("welcome-path", 0), "Install to", &path, line);

        let top = ui::action_top(c);
        let sense = if ok { Sense::Click } else { Sense::Off };
        let start = ui::pill_button(k, ("welcome-install", 0), (c.x, top), "Install", ui::secondary(), sense).clicked;
        let customize_x = c.x + ui::pill_width(k, "Install", ui::secondary()) + 8.0 + 10.0;
        let customize = ui::pill_button(
            k,
            ("welcome-customize", 0),
            (customize_x, top),
            "Customize",
            ui::secondary(),
            Sense::Click,
        );

        if customize.clicked {
            self.page = Page::Options;
        } else if (start || k.enter_unfocused()) && ok {
            self.start_install();
        }
    }

    // Draws the Preferences page with the folder, the option boxes, what stops the install if anything, and Install.
    fn page_options(&mut self, k: &mut Kit, c: &mut Col) {
        ui::page_title(k, c, "Preferences");

        c.space(22.0);
        self.folder_choice(k, c);
        let height = ui::checkbox(k, ("desktop", 0), (c.x, c.y), &mut self.desktop_shortcut, "Desktop shortcut");
        c.space(height);
        c.space(16.0);
        let height = ui::checkbox(k, ("open-after", 0), (c.x, c.y), &mut self.launch_after, "Open when finished");
        c.space(height);
        self.target_feedback(k, c);

        let ok = self.install_ready();
        let top = ui::action_top(c);
        let back = ui::pill_button(k, ("options-back", 0), (c.x, top), "Back", ui::secondary(), Sense::Click).clicked;
        let install_w = ui::pill_width(k, "Install", ui::secondary());
        let sense = if ok { Sense::Click } else { Sense::Off };
        let at = (c.x + c.w - install_w, top);
        let start = ui::pill_button(k, ("options-install", 0), at, "Install", ui::secondary(), sense).clicked;

        if back {
            self.page = Page::Welcome;
        } else if start {
            self.start_install();
        }
    }

    // Draws the install folder with Change beside it, and under them whether starts ask there.
    fn folder_choice(&mut self, k: &mut Kit, c: &mut Col) {
        ui::meta_label(k, c, ("folder", 0), "Install to");
        c.space(10.0);
        let pill = ui::secondary();
        let change_w = ui::pill_width(k, "Change", pill);
        let field = Rect { x: c.x, y: c.y, w: c.w - change_w - 8.0, h: pill.height };
        k.boxed(("folder-field", 0, 0), field, Fill::Solid(ui::tx(0.04)), Some((1.0, ui::tx(0.12))), 8.0);
        let (path, width) = (self.target_path(), field.w - 2.0 * 14.0);
        let height = k.measure(&path_look(&path, width)).1;
        path_line(k, ("folder-path", 0), (field.x + 14.0, field.y + (field.h - height) / 2.0), width, &path);
        let at = (field.x + field.w + 8.0, field.y);
        if ui::pill_button(k, ("folder-change", 0), at, "Change", pill, Sense::Click).clicked && self.picker.is_none() {
            self.browse(k);
        }
        c.space(field.h);
        if self.shown_check().is_some_and(|check| check.asks) {
            c.space(10.0);
            ui::caption(k, c, ("folder-asks", 0), ASKS_NOTE, ui::tx(0.55));
        }
        c.space(24.0);
    }

    // Shows under the options what stops the install, when something does.
    fn target_feedback(&mut self, k: &mut Kit, c: &mut Col) {
        let blocker = self.shown_check().and_then(|check| check.refusal.map(str::to_string).or(check.short_of_space()));
        if let Some(blocker) = blocker {
            c.space(26.0);
            ui::caption(k, c, ("folder-feedback", 0), &blocker, ui::DANGER_TEXT);
        }
    }

    // Draws the progress page with the paced bar and a Cancel button until the install commits.
    fn page_progress(&mut self, k: &mut Kit, c: &mut Col) {
        ui::page_title(k, c, "Installing");
        let percent = self.pacer.percent();
        let label = if self.cancelling { "Stopping…" } else { self.pacer.phase() }.to_string();
        c.space(ui::float_space(c, ui::ACTIONS_RESERVE, 0.5, ui::progress_block_height()));
        ui::progress_block(k, c, "install-progress", &label, percent);

        let stoppable = !self.cancelling && !self.committed && self.rx.is_some();
        let mut stop = false;
        if self.rx.is_some() {
            let top = ui::action_top(c);
            let sense = if stoppable {
                Sense::Click
            } else if self.committed {
                Sense::Inert
            } else {
                Sense::Off
            };
            let button = ui::pill_button(k, ("cancel", 0), (c.x, top), "Cancel", ui::secondary(), sense);
            if self.committed {
                let w = ui::pill_width(k, "Cancel", ui::secondary());
                let anchor = Rect { x: c.x, y: top, w, h: 38.0 };
                k.tooltip(("cancel", 0, 0), anchor, button.hovered, CANCEL_TOO_LATE);
            }
            stop = button.clicked;
        }
        if stop {
            self.cancelling = true;
            self.cancel.cancel();
        }
    }

    // Draws the finished page with Launch or a closing countdown and an Open folder button.
    fn page_done(&mut self, k: &mut Kit, c: &mut Col) {
        ui::page_title(k, c, "All set");
        let launched = self.launched_at.is_some();
        c.space(12.0);
        let body = if launched { "Opening Peebify…" } else { "Ready when you are" };
        ui::paragraph(k, c, ("done-text", 0), body, ui::text::BODY, ui::tx(0.68), 380.0);

        let countdown = self.auto_close_remaining();
        if let Some(left) = countdown {
            if left.is_zero() {
                k.close();
            }
            k.wake_in(Duration::from_millis(120));
        }
        let can_launch = !launched;
        let label = primary_label(countdown, can_launch);

        let path = self.target_path();
        let height = path_card_height(k, c.w, "Installed at", &path, None);
        c.space(ui::float_space(c, ui::ACTIONS_RESERVE, 0.5, height));
        path_card(k, c, ("done-path", 0), "Installed at", &path, None);

        let top = ui::action_top(c);
        let primary =
            ui::pill_button(k, ("done-primary", 0), (c.x, top), &label, ui::secondary(), Sense::Click).clicked;
        let folder_x = c.x + ui::pill_width(k, &label, ui::secondary()) + 8.0 + 10.0;
        let open_folder =
            ui::pill_button(k, ("done-folder", 0), (folder_x, top), "Open folder", ui::secondary(), Sense::Click);

        if open_folder.clicked {
            self.stay_open = true;
            crate::win::open_folder(&PathBuf::from(&path));
        } else if primary || k.enter_unfocused() {
            if can_launch {
                self.launch_after = true;
                self.start_launcher_once();
                if self.warnings.is_empty() {
                    k.close();
                }
            } else {
                k.close();
            }
        }
    }

    // Draws the installed with warnings page, listing warnings with Finish, Open folder and Open logs.
    fn page_warnings(&mut self, k: &mut Kit, c: &mut Col) {
        ui::page_title(k, c, "Installed with warnings");
        let warnings = self.warnings.clone();
        c.space(20.0);
        ui::warnings_card(k, c, "install-warnings", &warnings, 200.0);
        c.space(16.0);
        ui::paragraph(k, c, ("warnings-text", 0), WARNINGS_TEXT, ui::text::BODY, ui::tx(0.68), 380.0);

        let top = ui::action_top(c);
        let (_, link_h) = ui::link_size(k, "Open logs");
        let open_log = ui::link(k, ("warnings-log", 0), (c.x, ui::action_center(c, link_h)), "Open logs").clicked;
        let mut right = c.x + c.w;
        let finish_w = ui::pill_width(k, "Finish", ui::secondary());
        let close = ui::pill_button(
            k,
            ("warnings-finish", 0),
            (right - finish_w, top),
            "Finish",
            ui::secondary(),
            Sense::Click,
        );
        right -= finish_w + 8.0 + 10.0;
        let folder_w = ui::pill_width(k, "Open folder", ui::secondary());
        let at = (right - folder_w, top);
        let open_folder = ui::pill_button(k, ("warnings-folder", 0), at, "Open folder", ui::secondary(), Sense::Click);

        if open_log {
            ui::open_log_folder();
        } else if open_folder.clicked {
            crate::win::open_folder(&PathBuf::from(self.target_path()));
        } else if close.clicked {
            k.close();
        }
    }

    // Starts the installed launcher once when asked to, turning a failure into a warning.
    fn start_launcher_once(&mut self) {
        if !self.launch_after || self.launched_at.is_some() {
            return;
        }
        let dir = PathBuf::from(self.target_path());
        match launch_app(&dir, &self.payload.manifest.main_binary, &[]) {
            Ok(()) => self.launched_at = Some(std::time::Instant::now()),
            Err(e) => {
                self.launch_after = false;
                self.warnings.push(format!("Peebify Launcher couldn't start ({e})"));
            }
        }
    }

    // Returns the time left before the window closes itself, or nothing when it should stay open.
    fn auto_close_remaining(&self) -> Option<Duration> {
        if !self.warnings.is_empty() || self.stay_open {
            return None;
        }
        let started = self.launched_at?;
        Some(AUTO_CLOSE.saturating_sub(started.elapsed()))
    }

    // Draws the failure page, adding a repair note when rollback failed, and handles Retry or Close.
    fn page_failed(&mut self, k: &mut Kit, c: &mut Col) {
        let err = self.error.clone().unwrap_or_default();
        let note = err
            .contains(crate::install::ROLLBACK_FAILED)
            .then_some("Setup couldn't undo all its changes, run setup again to repair Peebify");
        match ui::failure_page(k, c, &mut self.copied, &err, "Install failed", note, true) {
            Some(ui::Failure::Retry) => self.retry(),
            Some(ui::Failure::Close) => k.close(),
            None => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct WelcomeOnly(WizardApp);

    impl ui::View for WelcomeOnly {
        fn frame(&mut self, k: &mut Kit) {
            ui::View::frame(&mut self.0, k);
            if k.shown() {
                k.close();
            }
        }

        fn code(&self) -> i32 {
            7
        }
    }

    #[test]
    fn the_welcome_screen_draws_and_shows_in_its_window() {
        let payload = Payload {
            exe_path: PathBuf::from("setup.exe"),
            footer: crate::payload::Footer {
                format_version: crate::payload::FORMAT_VERSION,
                payload_offset: 0,
                payload_len: 0,
                manifest_offset: 0,
                manifest_len: 0,
                sha256: [0; 32],
            },
            manifest: crate::payload::PayloadManifest {
                format_version: crate::payload::FORMAT_VERSION,
                version: "9.9.9".into(),
                main_binary: crate::consts::MAIN_BINARY.into(),
                estimated_size_kb: 1,
                file_count: 1,
                created_at: String::new(),
            },
        };
        let began = std::time::Instant::now();
        let make: ui::Make = Box::new(move |thread| Box::new(WelcomeOnly(WizardApp::new(payload, ui::waker(thread)))));
        assert_eq!(ui::run_window(TITLE, ui::WINDOW, make), Ok(7));
        assert!(began.elapsed() < std::time::Duration::from_secs(5), "the window took {:?}", began.elapsed());
    }

    fn ok_check() -> TargetCheck {
        TargetCheck { refusal: None, free: Some(10 << 30), needed: 1 << 20, foreign: false, asks: false }
    }

    #[test]
    fn install_needs_a_verdict_that_allows_it() {
        let now = std::time::Instant::now();
        assert!(install_allowed(Some(&(now, ok_check()))));
        assert!(!install_allowed(None));
        assert!(!install_allowed(Some(&(now, TargetCheck { refusal: Some("no"), ..ok_check() }))));
    }

    #[test]
    fn a_folder_with_files_setup_would_replace_is_refused() {
        let dir = std::env::temp_dir().join(format!("peebify-wizard-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join(consts::RESOURCES_DIR_NAME)).unwrap();
        let check = compute_target_check(&dir, 1024);
        assert_eq!(check.refusal, Some(COLLIDES));
        assert!(check.free.is_none() && !check.foreign && !check.asks);
        std::fs::remove_dir(dir.join(consts::RESOURCES_DIR_NAME)).unwrap();
        let check = compute_target_check(&dir, 1024);
        assert!(check.refusal.is_none() && check.asks, "any folder is taken, and starts from this one ask");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pages_map_to_screens_with_failure_before_warnings() {
        assert_eq!(screen_of(Page::Welcome, true, true), Screen::Welcome);
        assert_eq!(screen_of(Page::Options, false, false), Screen::Options);
        assert_eq!(screen_of(Page::Progress, true, false), Screen::Progress);
        assert_eq!(screen_of(Page::Done, false, false), Screen::Done);
        assert_eq!(screen_of(Page::Done, false, true), Screen::Warnings);
        assert_eq!(screen_of(Page::Done, true, true), Screen::Failed);
    }

    #[test]
    fn escape_goes_back_from_preferences_waits_while_installing_and_closes_elsewhere() {
        assert_eq!(escape_action(Screen::Options), Escape::Back);
        assert_eq!(escape_action(Screen::Progress), Escape::Ignore);
        for screen in [Screen::Welcome, Screen::Done, Screen::Warnings, Screen::Failed] {
            assert_eq!(escape_action(screen), Escape::Close);
        }
    }

    #[test]
    fn each_screen_has_its_step_badge_and_mood() {
        let (rail, mood) = rail_and_mood(Screen::Welcome, 0.0, "Version 5.4.0".into());
        assert!(rail.step == Some(ui::Step::Setup) && rail.identity == "Version 5.4.0" && mood == ui::Mood::CALM);
        let (rail, _) = rail_and_mood(Screen::Progress, 40.0, String::new());
        assert!(rail.step == Some(ui::Step::Install) && rail.progress == 0.4);
        let (rail, mood) = rail_and_mood(Screen::Done, 100.0, String::new());
        assert!(rail.badge == ui::Badge::Done && mood == ui::Mood::DONE);
        let (rail, mood) = rail_and_mood(Screen::Warnings, 100.0, String::new());
        assert!(rail.badge == ui::Badge::Warnings && rail.step == Some(ui::Step::Ready) && mood == ui::Mood::CALM);
        let (rail, mood) = rail_and_mood(Screen::Failed, 0.0, String::new());
        assert!(rail.error && rail.muted && rail.badge == ui::Badge::Failed && mood == ui::Mood::FAILED);
    }

    #[test]
    fn the_welcome_notices_keep_their_order_and_words() {
        assert!(welcome_notices(None, false).is_empty());
        assert_eq!(welcome_notices(Some("moving".into()), true), ["moving", FOREIGN_NOTICE]);
        let old = Path::new(r"C:\Users\x\AppData\Local\Programs\Peebify Launcher");
        assert_eq!(
            moving_notice(old),
            format!("Setup will move Peebify Launcher here from {} and leave your games where they are", old.display())
        );
        assert_eq!(WARNINGS_TEXT, "Peebify can still run, review the warnings above or open the logs for details");
        assert_eq!(CANCEL_TOO_LATE, "Setup is finishing up, so you can't cancel this step");
    }

    #[test]
    fn the_folder_card_shows_a_problem_before_the_size() {
        let size = Some("100 MB · 10 GB free".to_string());
        assert_eq!(card_line(Some("no".into()), size.clone()), Some(("no".to_string(), ui::DANGER_TEXT)));
        assert_eq!(card_line(None, size), Some(("100 MB · 10 GB free".to_string(), ui::tx(0.55))));
        assert_eq!(card_line(None, None), None);
    }

    #[test]
    fn the_done_button_counts_down_then_offers_launch_or_close() {
        assert_eq!(primary_label(Some(Duration::from_millis(2500)), false), "Close (3)");
        assert_eq!(primary_label(Some(Duration::from_millis(900)), false), "Close (1)");
        assert_eq!(primary_label(Some(Duration::from_secs(9)), false), "Close (3)");
        assert_eq!(primary_label(None, true), "Launch");
        assert_eq!(primary_label(None, false), "Close");
    }

    #[test]
    fn size_lines_name_what_is_needed_and_free() {
        let check = TargetCheck { free: Some(1 << 30), needed: 2 << 30, ..ok_check() };
        assert!(check.blocks_install());
        assert!(check.short_of_space().is_some_and(|line| line.starts_with("Setup needs about ")));
        assert_eq!(TargetCheck { refusal: Some("no"), ..ok_check() }.size_line(), None);
        assert!(ok_check().size_line().is_some_and(|line| line.ends_with(" free")));
    }
}
