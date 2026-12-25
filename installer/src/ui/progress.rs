// ------------ Progress Pacing And Engine Thread ------------
// Progress pacing, the engine thread and the failure page shared by the setup windows.
// Each phase stays on screen for a moment so fast ones do not flicker past.

use super::{
    action_center, action_top, bullet_height, bullet_row, card, detail_box, line, link, link_size, page_title,
    paragraph, percent_figure, percent_size, pill_button, pill_width, progress_bar, sans, secondary, text, tx,
    wide_secondary, Col, Kit, Sense, Tone, Waker, BAR_STEADY, DANGER_TEXT, ITEM_GAP, NOTICE,
};

// Folds an engine phase into the step the progress screen names, or nothing for silent ones.
pub fn step_label(phase: &str) -> Option<&str> {
    Some(match phase {
        "Verifying installer…" => return None,
        "Closing Peebify Launcher…" => "Closing the launcher…",
        "Copying files…" | "Writing uninstaller…" | "Installing files…" => "Copying files…",
        "Registering with Windows…" | "Creating shortcuts…" => "Creating shortcuts…",
        "Finishing up…" => "Finishing up…",
        "Removing files…" | "Removing shortcuts and registry entries…" => "Removing files…",
        "Removing installed games…" => "Removing game files…",
        "Removing settings and data…" => "Removing settings & mods…",
        other => other,
    })
}

pub struct Pacer {
    phase: String,
    percent: f32,
    queue: std::collections::VecDeque<(String, f32)>,
    shown_at: std::time::Instant,
    dwell: std::time::Duration,
    reported: bool,
    finished: bool,
}

const PHASE_DWELL: std::time::Duration = std::time::Duration::from_millis(200);

impl Pacer {
    // Starts a pacer on the given phase at zero percent, already counting as shown.
    pub fn new(initial: impl Into<String>) -> Self {
        Self {
            phase: initial.into(),
            percent: 0.0,
            queue: std::collections::VecDeque::new(),
            shown_at: std::time::Instant::now(),
            dwell: PHASE_DWELL,
            reported: true,
            finished: false,
        }
    }

    // Starts a pacer with its own hold time whose first reported phase is shown right away.
    pub fn paced(initial: impl Into<String>, dwell: std::time::Duration) -> Self {
        Self { dwell, reported: false, ..Self::new(initial) }
    }

    // Queues a new phase, or moves the percent of the latest one when the phase is unchanged.
    pub fn push(&mut self, phase: String, percent: f32) {
        let current = self.queue.back().map(|(p, _)| p).unwrap_or(&self.phase);
        if current == &phase {
            self.advance(percent);
            return;
        }
        self.queue.push_back((phase, percent));
    }

    // Updates the percent of the newest phase, queued or on screen.
    pub fn advance(&mut self, percent: f32) {
        match self.queue.back_mut() {
            Some(last) => last.1 = percent,
            None => {
                self.percent = percent;
                self.reported = true;
            }
        }
    }

    // Takes an engine progress report, showing its step name or only moving the percent.
    pub fn report(&mut self, phase: &str, percent: f32) {
        match step_label(phase) {
            Some(label) => self.push(label.to_string(), percent),
            None => self.advance(percent),
        }
    }

    // Marks the work done, closing with Finishing up at a hundred percent.
    pub fn finish(&mut self) {
        self.finish_as("Finishing up…");
    }

    // Marks the work done, adding the given closing phase unless the last one already reached a hundred.
    pub fn finish_as(&mut self, closing: &str) {
        self.finished = true;
        let last = self.queue.back().map(|(_, p)| *p).unwrap_or(self.percent);
        if last < 100.0 {
            self.push(closing.to_string(), 100.0);
        }
        self.advance(100.0);
    }

    // Tells whether the phase on screen must stay a little longer.
    fn held(&self) -> bool {
        self.reported && self.shown_at.elapsed() < self.dwell
    }

    // Moves on to queued phases whose turn has come, called once per frame.
    pub fn tick(&mut self) {
        while !self.held() {
            let Some((phase, percent)) = self.queue.pop_front() else {
                break;
            };
            self.phase = phase;
            self.percent = percent;
            self.shown_at = std::time::Instant::now();
            self.reported = true;
        }
    }

    // Returns how long until the phase on screen may give way to a queued one, none when nothing waits.
    pub fn next_turn(&self) -> Option<std::time::Duration> {
        if self.queue.is_empty() {
            return None;
        }
        Some(if self.reported { self.dwell.saturating_sub(self.shown_at.elapsed()) } else { std::time::Duration::ZERO })
    }

    // Returns the phase now on screen.
    pub fn phase(&self) -> &str {
        &self.phase
    }

    // Returns the percent now on screen.
    pub fn percent(&self) -> f32 {
        self.percent
    }

    // Tells whether every queued phase has been shown and held.
    pub fn caught_up(&self) -> bool {
        self.queue.is_empty() && !self.held()
    }

    // Tells whether the work finished and the screen has shown every phase of it.
    pub fn settled(&self) -> bool {
        self.finished && self.caught_up()
    }

    // Asks the window for a frame when the next queued phase or the end of the hold is due.
    pub fn keep_time(&self, k: &mut Kit) {
        if let Some(wait) = self.next_turn() {
            k.wake_in(wait);
        } else if self.finished && self.held() {
            k.wake_in(self.dwell.saturating_sub(self.shown_at.elapsed()));
        }
    }
}

const BLOCK_ROW: f32 = 35.0;

// Returns the height the phase, percent and bar take together.
pub fn progress_block_height() -> f32 {
    BLOCK_ROW + 12.0 + 6.0
}

// Draws the phase with a large percent on its right and the bar under them, leaving the percent out when unknown.
pub fn progress_block(k: &mut Kit, c: &mut Col, id: &'static str, label: &str, percent: f32) {
    let look = line(label, sans(text::BASE), tx(0.85));
    let (_, height) = k.measure(&look);
    let bottom = c.y + BLOCK_ROW;
    k.text((id, 0, 0), c.x, bottom - height, look, true);
    if percent >= 0.0 {
        let (width, _) = percent_size(k, percent);
        percent_figure(k, (id, 1), c.x + c.w - width, bottom, percent);
    }
    c.space(BLOCK_ROW + 12.0);
    progress_bar(k, c, (id, 2), bar_fraction(percent), BAR_STEADY);
}

// Draws the warnings in a notice card that scrolls past the given height.
pub fn warnings_card(k: &mut Kit, c: &mut Col, id: &'static str, warnings: &[String], max_height: f32) {
    card(k, c, (id, 0), Tone::Notice, 13.0, 0.0, |k, card| {
        let heights: Vec<f32> = warnings.iter().map(|warning| bullet_height(k, warning, card.w)).collect();
        let content = heights.iter().sum::<f32>() + 10.0 * heights.len().saturating_sub(1) as f32;
        let view = super::Rect { x: card.x, y: card.y, w: card.w, h: content.min(max_height) };
        k.scroll((id, 0, 1), view, content, |k| {
            let mut rows = Col { x: view.x, y: view.y, w: view.w, bottom: view.y + content };
            for (i, warning) in warnings.iter().enumerate() {
                if i > 0 {
                    rows.space(10.0);
                }
                bullet_row(k, &mut rows, (id, i as u32 + 1), NOTICE, warning);
            }
        });
        card.space(view.h);
    });
}

// Runs install or uninstall work on its own thread, ending its events with the outcome.
pub fn spawn_engine(
    work: impl FnOnce(&crate::msg::EventSink) -> Result<(), crate::msg::EngineError> + Send + 'static,
) -> std::sync::mpsc::Receiver<crate::msg::EngineEvent> {
    use crate::msg::{EngineError, EngineEvent};
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let result = work(&tx);
        let _ = match result {
            Ok(()) => tx.send(EngineEvent::Finished),
            Err(EngineError::Cancelled) => tx.send(EngineEvent::Cancelled),
            Err(EngineError::Failed(e)) => tx.send(EngineEvent::Failed(e)),
        };
    });
    rx
}

const EVENT_GAP: std::time::Duration = std::time::Duration::from_millis(30);

// Passes the engine's events on through a new channel, asking the window for a frame at most every 30 ms.
pub fn forward(
    rx: std::sync::mpsc::Receiver<crate::msg::EngineEvent>,
    waker: Waker,
) -> std::sync::mpsc::Receiver<crate::msg::EngineEvent> {
    use std::sync::mpsc::RecvTimeoutError;
    let (tx, out) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut woke: Option<std::time::Instant> = None;
        let mut owed = false;
        loop {
            let next = if owed {
                rx.recv_timeout(woke.map_or(std::time::Duration::ZERO, |at| EVENT_GAP.saturating_sub(at.elapsed())))
            } else {
                rx.recv().map_err(|_| RecvTimeoutError::Disconnected)
            };
            match next {
                Ok(event) => {
                    if tx.send(event).is_err() {
                        return;
                    }
                    owed = true;
                }
                Err(RecvTimeoutError::Disconnected) => break,
                Err(RecvTimeoutError::Timeout) => {}
            }
            if owed && woke.is_none_or(|at| at.elapsed() >= EVENT_GAP) {
                owed = false;
                woke = Some(std::time::Instant::now());
                waker.wake();
            }
        }
        drop(tx);
        waker.wake();
    });
    out
}

// Feeds progress reports to the pacer and returns the next other event, dropping the channel at the end.
pub fn next_event(
    rx: &mut Option<std::sync::mpsc::Receiver<crate::msg::EngineEvent>>,
    pacer: &mut Pacer,
) -> Option<crate::msg::EngineEvent> {
    use crate::msg::EngineEvent;
    loop {
        let event = rx.as_ref()?.try_recv().ok()?;
        match event {
            EngineEvent::Status { phase, percent } => pacer.report(&phase, percent),
            EngineEvent::Finished | EngineEvent::Cancelled | EngineEvent::Failed(_) => {
                *rx = None;
                return Some(event);
            }
            other => return Some(other),
        }
    }
}

// Tells whether an error text carries exactly the given Windows error code.
fn has_os_error(lower: &str, code: u32) -> bool {
    lower.match_indices("os error ").any(|(at, needle)| {
        let digits: String = lower[at + needle.len()..].chars().take_while(|c| c.is_ascii_digit()).collect();
        digits.parse::<u32>() == Ok(code)
    })
}

// Returns plain advice for common install errors, or an empty text when none fits.
pub fn friendly_error(raw: &str) -> &'static str {
    let lower = raw.to_lowercase();
    if has_os_error(&lower, 5) || lower.contains("access is denied") {
        "Windows or security software blocked a file setup needed. Close Peebify \
         Launcher and any running game, allow setup in your antivirus, or choose a \
         different folder, then try again."
    } else if has_os_error(&lower, 112) || lower.contains("not enough space") {
        "The drive ran out of space partway through. \
         Free some room, or install to another drive, and try again."
    } else if has_os_error(&lower, 32) || lower.contains("being used by another process") {
        "A file setup needed was in use. Close Peebify Launcher and any running \
         game, then try again."
    } else if lower.contains("checksum") || lower.contains("corrupt") {
        "The download is damaged. Download setup again from peebify.net. \
         A partial download is the usual cause."
    } else {
        ""
    }
}

// Turns a percent into a bar fraction, keeping unknown progress negative.
pub fn bar_fraction(percent: f32) -> f32 {
    if percent < 0.0 {
        percent
    } else {
        percent / 100.0
    }
}

// Returns the folder this run's setup log went to.
pub fn log_dir() -> Option<std::path::PathBuf> {
    crate::ilog::log_dir()
}

const COPIED_SHOWN: std::time::Duration = std::time::Duration::from_millis(1400);

#[derive(Default)]
pub struct Copied {
    at: Option<std::time::Instant>,
}

impl Copied {
    // Remembers that the details were just copied.
    pub fn mark(&mut self) {
        self.at = Some(std::time::Instant::now());
    }

    // Returns Copied for a moment after copying, then Copy details again.
    fn text(&self) -> (&'static str, Option<std::time::Duration>) {
        match self.at {
            Some(at) if at.elapsed() < COPIED_SHOWN => ("Copied", Some(COPIED_SHOWN - at.elapsed())),
            _ => ("Copy details", None),
        }
    }

    // Returns the copy button's label, asking for a frame when Copied should give way again.
    pub fn label(&self, k: &mut Kit) -> &'static str {
        let (label, left) = self.text();
        if let Some(left) = left {
            k.wake_in(left);
        }
        label
    }
}

pub enum Failure {
    Retry,
    Close,
}

// Draws the failure page with details, advice and actions, returning the choice the user made.
pub fn failure_page(
    k: &mut Kit,
    c: &mut Col,
    copied: &mut Copied,
    err: &str,
    title: &str,
    note: Option<&str>,
    retry: bool,
) -> Option<Failure> {
    page_title(k, c, title);
    let friendly = friendly_error(err);
    let mut g = *c;
    g.space(18.0);
    detail_box(k, &mut g, ("failure-details", 0), Tone::Danger, "Details", err, 170.0);
    if !friendly.is_empty() {
        g.space(10.0);
        paragraph(k, &mut g, ("failure-advice", 0), friendly, 12.0, tx(0.62), 440.0);
    }
    if let Some(note) = note {
        g.space(10.0);
        paragraph(k, &mut g, ("failure-note", 0), note, 12.0, DANGER_TEXT, 440.0);
    }
    failure_actions(k, c, copied, err, retry)
}

// Draws the copy, log, retry and close actions, returning retry or close when chosen.
pub fn failure_actions(k: &mut Kit, c: &Col, copied: &mut Copied, err: &str, retry: bool) -> Option<Failure> {
    let copy_label = copied.label(k);
    let top = action_top(c);
    let copy_pill = wide_secondary(116.0);
    let copy_w = pill_width(k, copy_label, copy_pill);
    let copy = pill_button(k, ("failure-copy", 0), (c.x, top), copy_label, copy_pill, Sense::Click).clicked;
    let (_, link_h) = link_size(k, "Open log");
    let link_x = c.x + copy_w + ITEM_GAP + 14.0;
    let open_log = link(k, ("failure-log", 0), (link_x, action_center(c, link_h)), "Open log").clicked;
    let mut right = c.x + c.w;
    let mut again = false;
    if retry {
        let w = pill_width(k, "Retry", secondary());
        again = pill_button(k, ("failure-retry", 0), (right - w, top), "Retry", secondary(), Sense::Click).clicked;
        right -= w + ITEM_GAP + 10.0;
    }
    let w = pill_width(k, "Close", secondary());
    let close = pill_button(k, ("failure-close", 0), (right - w, top), "Close", secondary(), Sense::Click).clicked;
    if copy {
        k.copy_text(err);
        copied.mark();
        k.wake_in(std::time::Duration::ZERO);
    } else if open_log {
        open_log_folder();
    } else if again {
        return Some(Failure::Retry);
    } else if close {
        return Some(Failure::Close);
    }
    None
}

// Opens the logs folder in Explorer.
pub fn open_log_folder() {
    if let Some(dir) = log_dir() {
        crate::win::open_folder(&dir);
    }
}

#[cfg(test)]
mod tests {
    use super::{bar_fraction, friendly_error, progress_block_height, step_label, Copied, Pacer};

    #[test]
    fn access_denied_never_suggests_administrator() {
        for raw in ["Access is denied. (os error 5)", "rename failed: ACCESS IS DENIED"] {
            let msg = friendly_error(raw);
            assert!(msg.contains("security software"));
            assert!(!msg.to_lowercase().contains("administrator"));
        }
    }

    #[test]
    fn os_error_codes_match_exactly() {
        for raw in [
            "copy failed: The network path was not found. (os error 53)",
            "read failed: An unexpected network error occurred. (os error 59)",
            "write failed (os error 320)",
            "write failed (os error 1120)",
        ] {
            assert_eq!(friendly_error(raw), "", "{raw}");
        }
        assert!(friendly_error("write failed (os error 112)").contains("ran out of space"));
        assert!(friendly_error("rename failed (os error 32)").contains("in use"));
        assert!(friendly_error("os error 5").contains("security software"));
    }

    #[test]
    fn finish_does_not_follow_done_with_finishing_up() {
        let mut pacer = Pacer::new("Preparing…");
        pacer.push("Done".to_string(), 100.0);
        pacer.finish();
        assert_eq!(pacer.queue.back().map(|(p, _)| p.as_str()), Some("Done"));

        let mut pacer = Pacer::new("Preparing…");
        pacer.push("Copying…".to_string(), 60.0);
        pacer.finish();
        assert_eq!(pacer.queue.back().map(|(p, pct)| (p.as_str(), *pct)), Some(("Finishing up…", 100.0)));
    }

    #[test]
    fn engine_phases_collapse_into_the_four_install_steps() {
        let mut pacer = Pacer::new("Copying files…");
        for (phase, pct) in [
            ("Verifying installer…", 2.0),
            ("Copying files…", 30.0),
            ("Writing uninstaller…", 68.0),
            ("Installing files…", 72.0),
            ("Registering with Windows…", 78.0),
            ("Creating shortcuts…", 82.0),
            ("Finishing up…", 98.0),
        ] {
            pacer.report(phase, pct);
        }
        let labels: Vec<&str> = pacer.queue.iter().map(|(p, _)| p.as_str()).collect();
        assert_eq!(labels, ["Creating shortcuts…", "Finishing up…"]);
        assert_eq!(pacer.queue.back().map(|(_, pct)| *pct), Some(98.0));
        assert_eq!(pacer.percent(), 72.0);
    }

    #[test]
    fn unknown_phases_pass_through_and_verification_is_silent() {
        assert_eq!(step_label("Downloading the update…"), Some("Downloading the update…"));
        assert_eq!(step_label("Verifying installer…"), None);
        assert_eq!(step_label("Removing installed games…"), Some("Removing game files…"));
    }

    #[test]
    fn steps_done_before_the_window_drew_still_show_one_by_one_for_the_dwell() {
        let dwell = std::time::Duration::from_millis(40);
        let mut pacer = Pacer::paced("Closing the launcher…", dwell);
        for (phase, pct) in [
            ("Verifying update…", 10.0),
            ("Closing the launcher…", 40.0),
            ("Installing update…", 60.0),
            ("Installing update…", 85.0),
            ("Done", 100.0),
        ] {
            pacer.report(phase, pct);
        }
        pacer.finish_as("Done");
        pacer.tick();
        assert_eq!((pacer.phase(), pacer.percent()), ("Verifying update…", 10.0));
        let started = std::time::Instant::now();
        let mut shown = vec![(pacer.phase().to_string(), pacer.percent())];
        while !pacer.settled() {
            std::thread::sleep(std::time::Duration::from_millis(2));
            pacer.tick();
            if shown.last().map(|(phase, _)| phase.as_str()) != Some(pacer.phase()) {
                shown.push((pacer.phase().to_string(), pacer.percent()));
            }
        }
        let labels: Vec<(&str, f32)> = shown.iter().map(|(phase, pct)| (phase.as_str(), *pct)).collect();
        let expected = [
            ("Verifying update…", 10.0),
            ("Closing the launcher…", 40.0),
            ("Installing update…", 85.0),
            ("Done", 100.0),
        ];
        assert_eq!(labels, expected);
        assert!(started.elapsed() >= dwell * 4);
    }

    #[test]
    fn a_queued_phase_names_when_its_turn_comes() {
        let mut pacer = Pacer::new("Copying files…");
        assert_eq!(pacer.next_turn(), None);
        pacer.report("Creating shortcuts…", 80.0);
        let wait = pacer.next_turn().expect("a phase waits");
        assert!(wait <= std::time::Duration::from_millis(200));
        let fresh = Pacer::paced("Closing the launcher…", std::time::Duration::from_secs(5));
        let mut fresh = fresh;
        fresh.report("Installing update…", 50.0);
        assert_eq!(fresh.next_turn(), Some(std::time::Duration::ZERO));
    }

    #[test]
    fn progress_maps_percent_to_the_bar_and_keeps_unknown_negative() {
        assert_eq!(bar_fraction(0.0), 0.0);
        assert_eq!(bar_fraction(50.0), 0.5);
        assert_eq!(bar_fraction(100.0), 1.0);
        assert_eq!(bar_fraction(-1.0), -1.0);
        assert_eq!(progress_block_height(), 53.0);
    }

    #[test]
    fn the_copy_button_says_copied_for_a_moment() {
        let mut copied = Copied::default();
        assert_eq!(copied.text(), ("Copy details", None));
        copied.mark();
        let (label, left) = copied.text();
        assert_eq!(label, "Copied");
        assert!(left.is_some_and(|left| left <= std::time::Duration::from_millis(1400)));
        copied.at = Some(std::time::Instant::now() - std::time::Duration::from_millis(1500));
        assert_eq!(copied.text().0, "Copy details");
    }
}
