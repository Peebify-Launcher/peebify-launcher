// ------------ Update Window ------------
// The small window an update runs in, with its Download, Install and Restart steps, or a taller failure panel.
// Each reported step stays up for a moment, then the launcher starts under Restarting and the splash closes.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use peebify_ui::{Color, Rect};

use crate::ilog::ilog;
use crate::msg::{self, EngineEvent};
use crate::ui::{self, motion, Col, Kit};
use crate::update::EngineWork;
use crate::win;

const WINDOW_TITLE: &str = "Peebify Launcher Update";
const SPLASH: (f32, f32) = (520.0, 232.0);
const FAILED_HEIGHT: f32 = 320.0;
const SPLASH_PAD_X: f32 = 28.0;
const SPLASH_PAD_TOP: f32 = 28.0;
const SPLASH_PAD_BOTTOM: f32 = 26.0;
const LAUNCHER_WAIT: Duration = Duration::from_millis(2500);
const UPDATE_FIRST_PHASE: &str = "Closing the launcher…";
const STEP_DWELL_MS: u32 = 300;
const STEP_DWELL: Duration = Duration::from_millis(STEP_DWELL_MS as u64);
const BAR_GLIDE: motion::Spec = motion::Spec::new(STEP_DWELL_MS, motion::Curve::Out);
const ROW_MIN: f32 = 18.0;

pub struct SplashSpec {
    pub version: String,
    pub downgrade_from: Option<String>,
    pub relaunch: bool,
}

pub type Reopen = Box<dyn FnOnce() -> bool + Send>;

impl SplashSpec {
    // Describes an update to the given version, noting a downgrade when it is older than the installed one.
    pub fn update(version: &str, installed: Option<&str>, relaunch: bool) -> Self {
        Self {
            version: version.to_string(),
            downgrade_from: installed.filter(|installed| is_older(version, installed)).map(str::to_string),
            relaunch,
        }
    }

    // Returns the splash title: downgrading to or updating to the version.
    fn title(&self) -> String {
        match &self.downgrade_from {
            Some(_) => format!("Downgrading to {}", self.version),
            None => format!("Updating to {}", self.version),
        }
    }
}

// Returns a comparable version key, ignoring trailing zeros and ranking pre-releases lower.
fn version_key(version: &str) -> (Vec<u64>, bool) {
    let version = version.trim().trim_start_matches(['v', 'V']);
    let (core, pre) = match version.find(['-', '+']) {
        Some(cut) => (&version[..cut], version[cut..].starts_with('-')),
        None => (version, false),
    };
    let mut parts: Vec<u64> = core
        .split('.')
        .map(|p| p.chars().take_while(char::is_ascii_digit).collect::<String>().parse().unwrap_or(0))
        .collect();
    while parts.last() == Some(&0) && parts.len() > 1 {
        parts.pop();
    }
    (parts, !pre)
}

// Tells whether one version is older than another, comparing their numbers.
pub fn is_older(candidate: &str, than: &str) -> bool {
    version_key(candidate) < version_key(than)
}

// Starts the update work and shows its splash, waiting for the work without a window when the window fails.
pub fn run(spec: SplashSpec, work: EngineWork, reopen: Reopen) -> Result<i32, String> {
    let (ended, outcome) = std::sync::mpsc::channel();
    let work: EngineWork = Box::new(move |sink| {
        let result = work(sink);
        let _ = ended.send(result.clone());
        result
    });
    let pending = Arc::new(Mutex::new(Some(ui::spawn_engine(work))));
    let slot = pending.clone();
    let result = ui::run_window(
        WINDOW_TITLE,
        SPLASH,
        Box::new(move |thread| {
            Box::new(SplashApp {
                title: spec.title(),
                spec,
                pending: slot,
                started: false,
                rx: None,
                pacer: ui::Pacer::paced(UPDATE_FIRST_PHASE, STEP_DWELL),
                error: None,
                restart_at: None,
                closing: false,
                reopen: Some(reopen),
                launcher_shown: None,
                copied: ui::Copied::default(),
                grown: false,
                code: crate::exit::OK,
                waker: ui::waker(thread),
            })
        }),
    );
    let Err(e) = result else {
        return result;
    };
    if let Some(rx) = pending.lock().ok().and_then(|mut pending| pending.take()) {
        ilog!("{WINDOW_TITLE}: the window could not open ({e}), running without it");
        return Ok(wait_without_window(rx));
    }
    ilog!("{WINDOW_TITLE}: the window failed after taking the work ({e}), waiting for the work to end");
    Ok(crate::engine_exit_code(ended_result(outcome.recv().ok()), WINDOW_TITLE))
}

// Returns the work's own result, or a failure when the work ended without reporting one.
fn ended_result(reported: Option<Result<(), msg::EngineError>>) -> Result<(), msg::EngineError> {
    reported.unwrap_or_else(|| Err(msg::EngineError::Failed("the update stopped without a result".into())))
}

// Waits for the update work to finish with no window and returns its exit code.
fn wait_without_window(rx: std::sync::mpsc::Receiver<EngineEvent>) -> i32 {
    let result = rx.iter().find_map(|event| match event {
        EngineEvent::Finished => Some(Ok(())),
        EngineEvent::Cancelled => Some(Err(msg::EngineError::Cancelled)),
        EngineEvent::Failed(e) => Some(Err(msg::EngineError::Failed(e))),
        _ => None,
    });
    crate::engine_exit_code(ended_result(result), WINDOW_TITLE)
}

struct SplashApp {
    title: String,
    spec: SplashSpec,
    pending: Arc<Mutex<Option<std::sync::mpsc::Receiver<EngineEvent>>>>,
    started: bool,
    rx: Option<std::sync::mpsc::Receiver<EngineEvent>>,
    pacer: ui::Pacer,
    error: Option<String>,
    restart_at: Option<std::time::Instant>,
    closing: bool,
    reopen: Option<Reopen>,
    launcher_shown: Option<win::NamedEvent>,
    copied: ui::Copied,
    grown: bool,
    code: i32,
    waker: ui::Waker,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Done {
    Close,
    Restart,
}

// Returns what a finished update does: close when it must not relaunch, else restart.
fn done_action(relaunch: bool) -> Done {
    if relaunch {
        Done::Restart
    } else {
        Done::Close
    }
}

// Returns which of Download, Install and Restart is under way, counted from one, with Download already done.
fn stage_of(restarting: bool) -> usize {
    if restarting {
        3
    } else {
        2
    }
}

// Returns how dim the backdrop is: lifted while failed or restarting.
fn dim_for(failed: bool, restarting: bool) -> f32 {
    if failed || restarting {
        0.0
    } else {
        0.08
    }
}

// Returns the line under the bar: the reopening note or the phase.
fn phase_line(restarting: bool, phase: &str) -> String {
    if restarting {
        "Reopening the launcher".to_string()
    } else {
        phase.to_string()
    }
}

impl SplashApp {
    // Handles the engine's events, recording a failure or closing on cancel.
    fn drain_events(&mut self, k: &mut Kit) {
        while let Some(event) = ui::next_event(&mut self.rx, &mut self.pacer) {
            match event {
                EngineEvent::Warning(w) => ilog!("update warning: {w}"),
                EngineEvent::Finished => self.pacer.finish_as("Done"),
                EngineEvent::Cancelled => {
                    self.code = crate::exit::CANCELLED;
                    self.close_once(k);
                }
                EngineEvent::Failed(e) => {
                    self.error = Some(e);
                    self.code = crate::exit::FAILED;
                }
                EngineEvent::Status { .. } | EngineEvent::Committed => {}
            }
        }
    }

    // Closes the splash the first time it is asked, ignoring repeats.
    fn close_once(&mut self, k: &mut Kit) {
        if !self.closing {
            self.closing = true;
            k.close();
        }
    }

    // Starts the updated launcher once and watches for the signal that its window is showing.
    fn start_launcher(&mut self) {
        let Some(reopen) = self.reopen.take() else {
            return;
        };
        let shown = win::NamedEvent::unset(win::LAUNCHER_SHOWN_EVENT);
        if reopen() {
            self.launcher_shown = shown;
        }
    }
}

impl ui::View for SplashApp {
    // Draws a frame, blocks closing while work runs, and restarts the launcher or closes when done.
    fn frame(&mut self, k: &mut Kit) {
        if !self.started && k.shown() {
            self.started = true;
            if let Some(rx) = self.pending.lock().ok().and_then(|mut pending| pending.take()) {
                self.rx = Some(ui::forward(rx, self.waker.clone()));
            }
        }
        self.drain_events(k);
        self.pacer.tick();
        self.pacer.keep_time(k);
        if self.started && self.error.is_none() && self.rx.is_none() && self.pacer.settled() {
            match done_action(self.spec.relaunch) {
                Done::Close => self.close_once(k),
                Done::Restart => {
                    let at = *self.restart_at.get_or_insert_with(std::time::Instant::now);
                    self.start_launcher();
                    let shown = self.launcher_shown.as_ref().is_some_and(win::NamedEvent::is_set);
                    if shown || at.elapsed() >= LAUNCHER_WAIT {
                        self.close_once(k);
                    } else {
                        k.wake_in(Duration::from_millis(50));
                    }
                }
            }
        }
        let failed = self.error.is_some();
        if failed && !self.grown {
            self.grown = true;
            k.resize(SPLASH.0, FAILED_HEIGHT);
        }
        let restarting = self.restart_at.is_some();
        if !failed {
            k.wake_in(Duration::from_millis(80));
        }

        let dim = dim_for(failed, restarting);
        let mut body = ui::compact(k, dim, failed, (SPLASH_PAD_X, SPLASH_PAD_TOP, SPLASH_PAD_BOTTOM));
        k.set_closable(failed && self.rx.is_none());
        if failed {
            self.failure_panel(k, &mut body);
        } else {
            self.progress_panel(k, &mut body, restarting);
        }
    }

    // Returns the exit code the update set.
    fn code(&self) -> i32 {
        self.code
    }
}

impl SplashApp {
    // Draws the logo, title and large percent, then the steps with Download already done, the readout and the bar.
    fn progress_panel(&mut self, k: &mut Kit, body: &mut Col, restarting: bool) {
        let percent = if restarting { 100.0 } else { self.pacer.percent() };
        let title = if restarting { "Restarting" } else { self.title.as_str() };
        let title_look = ui::line(title, ui::semibold(16.0), ui::WHITE);
        let (_, title_h) = k.measure(&title_look);
        let shows_percent = !restarting && percent >= 0.0;
        let (percent_w, percent_h) = if shows_percent { ui::percent_size(k, percent) } else { (0.0, 0.0) };
        let logo = ui::logo_look(false, 10.0);
        let row_h = if logo.is_some() { 38.0 } else { title_h.max(percent_h).max(ROW_MIN) };
        let mut x = body.x;
        if let Some(logo) = logo {
            k.image(("splash-logo", 0, 0), Rect { x, y: body.y + (row_h - 38.0) / 2.0, w: 38.0, h: 38.0 }, logo, 1.0);
            x += 38.0 + 14.0;
        }
        k.text(("splash-title", 0, 0), x, body.y + (row_h - title_h) / 2.0, title_look, true);
        if shows_percent {
            let bottom = body.y + (row_h + percent_h) / 2.0;
            ui::percent_figure(k, ("splash-percent", 0), body.x + body.w - 40.0 - percent_w, bottom, percent);
        }

        let phase = phase_line(restarting, self.pacer.phase());
        let stage = stage_of(restarting);
        let steps_top = body.bottom - 16.0;
        paint_steps(k, body.x, steps_top, stage);
        let phase_look = ui::line(&phase, ui::sans(12.0), ui::tx(0.80));
        let step_look = ui::line(&format!("Step {stage} of 3"), ui::sans(12.0), ui::tx(0.55));
        let (_, phase_text_h) = k.measure(&phase_look);
        let phase_h = phase_text_h.max(ROW_MIN);
        let phase_top = steps_top - 26.0 - phase_h;
        k.text(("splash-phase", 0, 0), body.x, phase_top + (phase_h - phase_text_h) / 2.0, phase_look, true);
        if !restarting {
            let (step_w, step_h) = k.measure(&step_look);
            k.text(
                ("splash-stage", 0, 0),
                body.x + body.w - step_w,
                phase_top + (phase_h - step_h) / 2.0,
                step_look,
                true,
            );
        }
        let mut bar = Col { y: phase_top - 12.0 - 6.0, ..*body };
        ui::progress_bar(k, &mut bar, ("splash-progress", 0), ui::bar_fraction(percent), BAR_GLIDE);
    }

    // Draws the update failed panel with its icon, advice, the raw details and the close actions.
    fn failure_panel(&mut self, k: &mut Kit, body: &mut Col) {
        let err = self.error.clone().unwrap_or_default();
        let tile = Rect { x: body.x, y: body.y, w: 38.0, h: 38.0 };
        paint_failure_icon(k, tile);
        let title_look = ui::line("Update failed", ui::semibold(16.0), ui::WHITE);
        let (_, title_h) = k.measure(&title_look);
        k.text(("splash-title", 0, 0), body.x + 38.0 + 14.0, body.y + (38.0 - title_h) / 2.0, title_look, true);
        let friendly = ui::friendly_error(&err);
        let mut g = *body;
        g.space(38.0 + 18.0);
        let max_height = (g.available() - ui::ACTIONS_RESERVE).max(20.0);
        let advice =
            (!friendly.is_empty()).then(|| ui::wrapped(friendly, ui::sans(12.0), ui::tx(0.72), g.w.min(464.0), 1.55));
        let advice_h = advice.as_ref().map_or(0.0, |look| k.measure(look).1 + 10.0);
        let details = ui::plain_wrapped(&err, ui::mono(ui::text::SM), ui::tx(0.60), g.w - 26.0);
        let details_h = k.measure(&details).1;
        let content = advice_h + details_h + 22.0;
        let view = Rect { x: g.x, y: g.y, w: g.w, h: content.min(max_height) };
        k.scroll(("splash-details", 0, 0), view, content, |k| {
            if let Some(look) = advice {
                k.text(("splash-advice", 0, 0), view.x, view.y, look, true);
            }
            let frame = Rect { x: view.x, y: view.y + advice_h, w: view.w, h: details_h + 22.0 };
            let stroke = Color { r: 239, g: 68, b: 68, a: 102.0 / 255.0 };
            let fill = peebify_ui::look::Fill::Solid(ui::with_alpha(ui::rgb(0, 0, 0), 77.0 / 255.0));
            k.boxed(("splash-frame", 0, 0), frame, fill, Some((1.0, stroke)), 8.0);
            k.text(("splash-error", 0, 0), frame.x + 13.0, frame.y + 11.0, details, true);
        });

        if let Some(ui::Failure::Close) = ui::failure_actions(k, body, &mut self.copied, &err, false) {
            self.close_once(k);
        }
    }
}

// Draws the Download, Install and Restart steps: done ones checked, the current one ringed, the rest hollow.
fn paint_steps(k: &mut Kit, left: f32, top: f32, current: usize) {
    const DOT: f32 = 16.0;
    let mut x = left;
    let center_y = top + DOT / 2.0;
    for (i, label) in ["Download", "Install", "Restart"].into_iter().enumerate() {
        let step = i + 1;
        let n = step as u32;
        let center = (x + DOT / 2.0, center_y);
        let (font, color) = if step < current {
            k.circle(("splash-step", n, 0), center, DOT / 2.0, ui::rgb(0xea, 0xea, 0xec));
            let at =
                |px: f32, py: f32| (center.0 + (px - 12.0) * (10.0 / 24.0), center.1 + (py - 12.0) * (10.0 / 24.0));
            let check = [at(20.0, 6.0), at(9.0, 17.0), at(4.0, 12.0)];
            k.lines(("splash-step", n, 1), &[&check], 1.5, ui::rgb(0x12, 0x12, 0x16));
            (ui::sans(ui::text::SM), ui::tx(0.70))
        } else if step == current {
            k.circle_stroke(("splash-step", n, 0), center, DOT / 2.0 - 0.75, 1.5, ui::WHITE);
            k.circle(("splash-step", n, 1), center, 3.0, ui::WHITE);
            (ui::semibold(ui::text::SM), ui::WHITE)
        } else {
            k.circle_stroke(("splash-step", n, 0), center, DOT / 2.0 - 0.75, 1.5, ui::tx(0.30));
            (ui::sans(ui::text::SM), ui::tx(0.55))
        };
        let look = ui::line(label, font, color);
        let (width, height) = k.measure(&look);
        k.text(("splash-step", n, 2), x + DOT + 7.0, center_y - height / 2.0, look, true);
        x += DOT + 7.0 + width + 20.0;
    }
}

// Paints the red tile with an alert circle that stands in for the logo on the failure panel.
fn paint_failure_icon(k: &mut Kit, tile: Rect) {
    k.rect(("splash-icon", 0, 0), tile, Color { r: 239, g: 68, b: 68, a: 46.0 / 255.0 }, 10.0);
    let ink = ui::rgb(0xfc, 0xa5, 0xa5);
    let c = (tile.x + tile.w / 2.0, tile.y + tile.h / 2.0);
    k.circle_stroke(("splash-icon", 0, 1), c, 7.5, 1.5, ink);
    k.lines(("splash-icon", 0, 2), &[&[(c.0, c.1 - 3.0), c]], 1.5, ink);
    k.circle(("splash-icon", 0, 3), (c.0, c.1 + 3.0), 0.9, ink);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_splash_opens_runs_finished_work_and_closes_with_its_code() {
        let began = std::time::Instant::now();
        let spec = SplashSpec::update("9.9.9", Some("9.9.8"), false);
        let result = run(spec, Box::new(|_| Ok(())), Box::new(|| false));
        assert_eq!(result, Ok(crate::exit::OK));
        assert!(began.elapsed() < Duration::from_secs(5), "the splash took {:?}", began.elapsed());
    }

    #[test]
    fn work_that_ends_without_a_result_counts_as_failed() {
        assert!(ended_result(Some(Ok(()))).is_ok());
        assert!(matches!(ended_result(Some(Err(msg::EngineError::Cancelled))), Err(msg::EngineError::Cancelled)));
        assert!(matches!(ended_result(None), Err(msg::EngineError::Failed(_))));
    }

    #[test]
    fn older_versions_are_detected_numerically() {
        assert!(is_older("5.0.0", "5.0.1"));
        assert!(is_older("5.0.9", "5.0.10"));
        assert!(is_older("5.1.0-beta.2", "5.1.0"));
        assert!(!is_older("5.0.1", "5.0.1"));
        assert!(!is_older("5.0", "5.0.0"));
        assert!(!is_older("5.1.0", "5.0.10"));
    }

    #[test]
    fn only_a_lower_target_is_a_downgrade() {
        let down = SplashSpec::update("5.0.0", Some("5.0.1"), true);
        assert_eq!(down.downgrade_from.as_deref(), Some("5.0.1"));
        assert_eq!(down.title(), "Downgrading to 5.0.0");

        let up = SplashSpec::update("5.0.1", Some("5.0.0"), true);
        assert_eq!(up.downgrade_from, None);
        assert_eq!(up.title(), "Updating to 5.0.1");

        assert_eq!(SplashSpec::update("5.0.1", None, true).downgrade_from, None);
    }

    #[test]
    fn the_steps_follow_download_install_and_restart() {
        assert_eq!(stage_of(false), 2);
        assert_eq!(stage_of(true), 3);
        assert_eq!(done_action(false), Done::Close);
        assert_eq!(done_action(true), Done::Restart);
    }

    #[test]
    fn the_backdrop_dims_only_while_installing() {
        assert_eq!(dim_for(false, false), 0.08);
        assert_eq!(dim_for(true, false), 0.0);
        assert_eq!(dim_for(false, true), 0.0);
    }

    #[test]
    fn the_line_under_the_bar_names_the_phase() {
        assert_eq!(phase_line(true, "Installing update…"), "Reopening the launcher");
        assert_eq!(phase_line(false, "Installing update…"), "Installing update…");
        assert_eq!(WINDOW_TITLE, "Peebify Launcher Update");
    }
}
