#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

// ------------ Installer Entry Point ------------
// One exe does every setup job as administrator: the install window, /S, /uninstall, /UPDATE, /STAGE and --recover.
// A copy started without administrator rights asks UAC once, or exits with NEEDS_ADMIN when it has no window.

mod consts;

// ------------ Setup Log ------------
// Setup's installer.log in the launcher's logs folder, or in an older version's data folder until the launcher moves
// that in. Each start trims it to the last few runs, and every line also goes to stderr.
mod ilog {
    use std::io::Write;
    use std::path::{Path, PathBuf};
    use std::sync::{Mutex, OnceLock};

    static LOG_FILE: Mutex<Option<std::fs::File>> = Mutex::new(None);
    static LOG_DIR: OnceLock<PathBuf> = OnceLock::new();

    const RUN_MARKER: &str = "---- peebify-installer start";
    const KEEP_PREVIOUS_RUNS: usize = 9;
    const MAX_KEPT_BYTES: usize = 256 * 1024;
    const LOGS_NAME: &str = "logs";
    const OWN_LOGS: &str = "Logs";

    // Returns the byte offset of every line that marks the start of a setup run.
    fn run_starts(text: &str) -> Vec<usize> {
        let mut starts = Vec::new();
        let mut at = 0;
        for line in text.split_inclusive('\n') {
            if line.contains(RUN_MARKER) {
                starts.push(at);
            }
            at += line.len();
        }
        starts
    }

    // Returns the tail of the log holding the last few runs, cut back to whole runs under the size cap.
    fn recent_runs(text: &str) -> &str {
        let starts = run_starts(text);
        let mut from = starts.len().checked_sub(KEEP_PREVIOUS_RUNS).map_or(0, |first| starts[first]);
        if text.len() - from > MAX_KEPT_BYTES {
            let limit = text.len() - MAX_KEPT_BYTES;
            from = starts.iter().copied().find(|start| *start >= limit).unwrap_or(text.len());
        }
        &text[from..]
    }

    // Rewrites the log file with only its recent runs, leaving it alone when nothing needs cutting.
    fn trim(path: &Path) {
        let Ok(bytes) = std::fs::read(path) else {
            return;
        };
        let text = String::from_utf8_lossy(&bytes);
        let kept = recent_runs(&text);
        if kept.len() < text.len() {
            let _ = std::fs::write(path, kept.as_bytes());
        }
    }

    // Picks the logs folder, the old one while its data waits to move in, telling whether it is the user's own.
    fn pick_dir() -> Option<(PathBuf, bool)> {
        let old = crate::consts::old_data_dir().filter(|dir| dir.is_dir() && !crate::win::is_link(dir));
        if !crate::win::is_elevated() {
            return crate::consts::old_data_dir().map(|dir| (dir.join(LOGS_NAME), true));
        }
        let new = crate::consts::user_data_dir()?;
        let moving = crate::install::per_user_install(None).is_some();
        match old {
            Some(old) if moving || !new.is_dir() => Some((old.join(LOGS_NAME), true)),
            _ => own_logs().map(|dir| (dir, true)).or_else(|| locked_logs(&new).map(|dir| (dir, false))),
        }
    }

    // Makes the logs folder in the user's own Peebify folder, giving nothing when that can't be done as them.
    fn own_logs() -> Option<PathBuf> {
        let logs = crate::consts::own_dir()?.join(OWN_LOGS);
        let made = crate::win::as_desktop_user(|| std::fs::create_dir_all(&logs))?;
        made.is_ok().then_some(logs)
    }

    // Makes the locked data folder and its logs folder, readable by the desktop user as the launcher keeps it.
    fn locked_logs(data: &Path) -> Option<PathBuf> {
        let sid = crate::win::session_sid()?;
        let logs = data.join(LOGS_NAME);
        let made = crate::win::secure_user_root()
            .and_then(|_| crate::win::make_locked_dir(data, crate::win::ADMINS_LOCK))
            .and_then(|()| crate::win::make_locked_dir(&logs, &crate::win::readable_lock(sid)));
        match made {
            Ok(()) => Some(logs),
            Err(e) => {
                eprintln!("setup: the logs folder could not be made ({e})");
                None
            }
        }
    }

    // Trims and opens the log in a folder, making the folder when it is the user's own.
    fn open_in(dir: &Path, own_folder: bool) -> Option<std::fs::File> {
        if own_folder {
            let _ = std::fs::create_dir_all(dir);
        }
        let path = dir.join("installer.log");
        let _ = std::fs::remove_file(dir.join("installer.log.1"));
        trim(&path);
        std::fs::OpenOptions::new().create(true).append(true).open(&path).ok()
    }

    // Opens the setup log for appending after trimming it, as the desktop user in their own folder.
    pub fn init() {
        let Some((dir, own_folder)) = pick_dir() else {
            return;
        };
        let file = if own_folder {
            crate::win::as_desktop_user(|| open_in(&dir, true)).flatten()
        } else {
            open_in(&dir, false)
        };
        if let Some(file) = file {
            *LOG_FILE.lock().unwrap() = Some(file);
            let _ = LOG_DIR.set(dir);
        }
    }

    // Returns the folder this run's log went to, once it was opened.
    pub fn log_dir() -> Option<PathBuf> {
        LOG_DIR.get().cloned()
    }

    // Writes one timestamped line to stderr and to the setup log when it is open.
    pub fn log(msg: &str) {
        let t = crate::win::local_time();
        let line = format!(
            "[{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03}] {msg}\n",
            t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond, t.wMilliseconds
        );
        eprint!("{line}");
        if let Ok(mut guard) = LOG_FILE.lock() {
            if let Some(f) = guard.as_mut() {
                let _ = f.write_all(line.as_bytes());
            }
        }
    }

    macro_rules! ilog {
        ($($arg:tt)*) => {
            $crate::ilog::log(&format!($($arg)*))
        };
    }
    pub(crate) use ilog;

    #[cfg(test)]
    mod tests {
        use super::*;

        fn runs(count: usize) -> String {
            (0..count)
                .map(|i| format!("[t] {RUN_MARKER}: run {i}\n[t] work {i}\n[t] ---- peebify-installer exit: 0\n"))
                .collect()
        }

        #[test]
        fn only_the_last_runs_are_kept() {
            let text = runs(30);
            let kept = recent_runs(&text);
            assert_eq!(run_starts(kept).len(), KEEP_PREVIOUS_RUNS);
            assert!(kept.starts_with(&format!("[t] {RUN_MARKER}: run 21\n")));
            assert!(kept.ends_with("run 29\n[t] work 29\n[t] ---- peebify-installer exit: 0\n"));
        }

        #[test]
        fn a_short_log_is_left_alone() {
            let text = format!("[t] stray line\n{}", runs(3));
            assert_eq!(recent_runs(&text), text);
        }

        #[test]
        fn huge_runs_are_cut_back_to_whole_runs_under_the_cap() {
            let filler = "x".repeat(200 * 1024);
            let text: String = (0..3).map(|i| format!("{RUN_MARKER}: run {i}\n{filler}\n")).collect();
            let kept = recent_runs(&text);
            assert!(kept.len() <= MAX_KEPT_BYTES);
            assert!(kept.starts_with(&format!("{RUN_MARKER}: run 2\n")));
        }
    }
}
mod install;

// ------------ Engine Messages ------------
// How the install and uninstall work, which runs on its own thread, talks to the window: progress, warnings,
// finished, failed or cancelled, plus the cancel flag. Progress is logged too so silent runs leave a trail.
mod msg {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};

    pub const INDETERMINATE: f32 = -1.0;

    #[derive(Debug, Clone)]
    pub enum EngineEvent {
        Status { phase: String, percent: f32 },
        Warning(String),
        Committed,
        Finished,
        Cancelled,
        Failed(String),
    }

    #[derive(Debug, Clone)]
    pub enum EngineError {
        Failed(String),
        Cancelled,
    }

    impl From<String> for EngineError {
        // Turns a plain error message into a failed engine result.
        fn from(message: String) -> Self {
            EngineError::Failed(message)
        }
    }

    impl std::fmt::Display for EngineError {
        // Writes the failure message, or the word cancelled for a cancelled run.
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            match self {
                EngineError::Failed(m) => f.write_str(m),
                EngineError::Cancelled => f.write_str("cancelled"),
            }
        }
    }

    #[derive(Debug, Clone, Default)]
    pub struct Cancel(Arc<AtomicBool>);

    impl Cancel {
        // Asks the running install or uninstall to stop at its next check.
        pub fn cancel(&self) {
            self.0.store(true, Ordering::Relaxed);
        }

        // Tells whether the user has asked the running work to stop.
        pub fn is_cancelled(&self) -> bool {
            self.0.load(Ordering::Relaxed)
        }

        // Returns a cancelled error once a stop was asked for, so work can bail out with a question mark.
        pub fn check(&self) -> Result<(), EngineError> {
            if self.is_cancelled() {
                Err(EngineError::Cancelled)
            } else {
                Ok(())
            }
        }
    }

    pub type EventSink = std::sync::mpsc::Sender<EngineEvent>;

    static LAST_LOGGED: Mutex<Option<(String, i32)>> = Mutex::new(None);

    // Returns the phase name without the detail after its colon, so repeated phases compare equal.
    pub(crate) fn phase_key(phase: &str) -> &str {
        phase.split(": ").next().unwrap_or(phase)
    }

    // Puts a percentage into a ten percent bucket, with its own buckets for unknown and complete.
    fn progress_bucket(percent: f32) -> i32 {
        if percent < 0.0 {
            -1
        } else if percent >= 100.0 {
            10
        } else {
            (percent / 10.0).floor() as i32
        }
    }

    // Tells whether a progress report is worth logging, once per phase and ten percent step.
    fn should_log(last: &mut Option<(String, i32)>, phase: &str, percent: f32) -> bool {
        let entry = (phase_key(phase).to_string(), progress_bucket(percent));
        if last.as_ref() == Some(&entry) {
            return false;
        }
        *last = Some(entry);
        true
    }

    // Sends a progress report to the window and logs it when it moved on enough to matter.
    pub fn status(sink: &EventSink, phase: &str, percent: f32) {
        let log_it = LAST_LOGGED.lock().map(|mut last| should_log(&mut last, phase, percent)).unwrap_or(true);
        if log_it {
            if percent < 0.0 {
                crate::ilog::ilog!("[  ..  ] {phase}");
            } else {
                crate::ilog::ilog!("[{percent:>5.1}%] {phase}");
            }
        }
        let _ = sink.send(EngineEvent::Status { phase: phase.to_string(), percent });
    }

    // Logs and reports that the new files are in place and the install can no longer roll back.
    pub fn committed(sink: &EventSink) {
        crate::ilog::ilog!("install: committed");
        let _ = sink.send(EngineEvent::Committed);
    }

    // Logs a warning and passes it to the window to show at the end.
    pub fn warn(sink: &EventSink, text: String) {
        crate::ilog::ilog!("WARN: {text}");
        let _ = sink.send(EngineEvent::Warning(text));
    }

    // Returns a sink that quietly drains events, for runs with no window, which still get logged.
    pub fn log_sink() -> EventSink {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || while rx.recv().is_ok() {});
        tx
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn progress_ticks_log_once_per_phase_and_ten_percent() {
            let mut last = None;
            assert!(should_log(&mut last, "Verifying installer\u{2026}", 0.5));
            assert!(!should_log(&mut last, "Verifying installer\u{2026}", 3.0));
            assert!(!should_log(&mut last, "Verifying installer\u{2026}", 4.0));
            assert!(should_log(&mut last, "Copying files\u{2026}", 10.0));
            assert!(!should_log(&mut last, "Copying files\u{2026}", 19.9));
            assert!(should_log(&mut last, "Copying files\u{2026}", 20.0));
            assert!(should_log(&mut last, "Copying files\u{2026}", 60.0));
            assert!(!should_log(&mut last, "Copying files\u{2026}", 60.0));
            assert!(should_log(&mut last, "Done", 100.0));
            assert!(!should_log(&mut last, "Done", 100.0));
        }
    }
}
mod paths;
mod payload;
mod swap;
mod ui;
mod update;
mod win;

use std::path::{Path, PathBuf};
use std::time::Duration;

use ilog::ilog;
use install::{InstallOptions, UninstallOptions};
use msg::{Cancel, EngineError};
use payload::Payload;

mod exit {
    pub const OK: i32 = 0;
    pub const FAILED: i32 = 1;
    pub const PAYLOAD_CORRUPT: i32 = 2;
    pub const ALREADY_RUNNING: i32 = 3;
    pub const CANCELLED: i32 = 6;
    pub const NEEDS_ADMIN: i32 = 7;
    pub const BAD_USAGE: i32 = 64;
}

const KNOWN_FLAGS: &[&str] = &[
    "s",
    "silent",
    "uninstall",
    "second-stage",
    "choose",
    "remove-data",
    "remove-games",
    "no-desktop-shortcut",
    "launch",
    "update",
    "stage",
    "recover",
    "failed-update",
    "no-relaunch",
    "elevated",
    "help",
    "?",
];

const KNOWN_OPTIONS: &[&str] = &["install-dir", "dir", "file", "pid"];

const USAGE_MODES: &[(&str, &str)] = &[
    ("(no arguments)", "Install with the setup window."),
    ("/S", "Install silently."),
    ("/uninstall", "Remove Peebify Launcher."),
    ("/UPDATE", "Update an existing install in place."),
];

const USAGE_OPTIONS: &[(&str, &str)] = &[
    ("--install-dir <folder>", "Install into this folder (silent install)."),
    ("--no-desktop-shortcut", "Do not create a desktop shortcut (silent install)."),
    ("--launch", "Start the launcher when a silent install finishes."),
    ("--remove-data", "Also remove settings and launcher data (uninstall)."),
    ("--remove-games", "Also remove installed game files (uninstall)."),
    ("--pid <id>", "Wait for this process to exit before updating."),
    ("--no-relaunch", "Do not start the launcher after an update."),
];

const USAGE_EXIT_CODES: &[(&str, &str)] = &[
    ("0", "done"),
    ("1", "failed"),
    ("2", "damaged download"),
    ("3", "already running"),
    ("6", "cancelled"),
    ("7", "needs administrator"),
    ("64", "bad usage"),
];

// Builds the help text, laid out in columns for a console or in stacked lines for a message box.
fn usage(console: bool) -> String {
    let mut text = String::from("Peebify Launcher Setup\n");
    let mut section = |title: Option<&str>, rows: &[(&str, &str)]| {
        text.push('\n');
        if let Some(title) = title {
            text.push_str(title);
            text.push('\n');
        }
        for (name, what) in rows {
            if console {
                text.push_str(&format!("  {name:<24}{what}\n"));
            } else {
                text.push_str(&format!("{name}\n      {what}\n"));
            }
        }
    };
    section(None, USAGE_MODES);
    section(Some("Options"), USAGE_OPTIONS);
    let codes: Vec<String> = USAGE_EXIT_CODES.iter().map(|(code, what)| format!("{code} {what}")).collect();
    text.push_str("\nExit codes\n");
    if console {
        text.push_str("  ");
        text.push_str(&codes.join("   "));
    } else {
        text.push_str(&codes.join(", "));
    }
    text
}

// Checks the arguments, runs the setup job they ask for and exits with its code.
fn main() {
    let dll_search_restricted = win::restrict_dll_search();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let subcommand = args.first().map(String::as_str);
    let is_tool = subcommand == Some("inspect");
    if !is_tool {
        win::hold_own_exe();
        ilog::init();
    }
    ilog!(
        "---- peebify-installer start: setup v{} args={args:?} elevated={}",
        option_env!("PEEBIFY_VERSION").unwrap_or("0.0.0"),
        win::is_elevated()
    );
    if !dll_search_restricted {
        ilog!("could not limit the DLL search path to System32");
    }

    let silent = flag(&args, "s") || flag(&args, "silent");
    let code = if let Err(bad) = validate_args(&args) {
        if is_tool {
            eprintln!("{bad}\n\n{}", usage(true));
        } else if silent {
            ilog!("bad usage: {bad}");
        } else {
            win::message_box_error("Peebify Launcher Setup", &format!("{bad}\n\n{}", usage(false)));
        }
        exit::BAD_USAGE
    } else if flag(&args, "help") || flag(&args, "?") {
        if is_tool {
            println!("{}", usage(true));
        } else if !silent {
            win::message_box_info("Peebify Launcher Setup", &usage(false));
        }
        exit::OK
    } else if subcommand == Some("inspect") {
        inspect_main(&args)
    } else if !win::is_elevated() {
        elevate_main(&args, silent)
    } else if flag(&args, "second-stage") {
        uninstall_main(&args, silent)
    } else {
        if flag(&args, "stage") {
            exit_with(update::stage_main(&args));
        }
        if flag(&args, "update") {
            exit_with(update::main(&args, silent));
        }
        if flag(&args, "recover") {
            exit_with(update::recover_main(&args));
        }
        let Some(_instance) = win::claim_single_instance() else {
            ilog!("another copy of setup is already running");
            if !silent {
                win::message_box_error(
                    "Peebify Launcher Setup",
                    "Setup is already running, finish or close the other window first",
                );
            }
            exit_with(exit::ALREADY_RUNNING);
        };
        if flag(&args, "uninstall") {
            uninstall_main(&args, silent)
        } else if silent {
            silent_install_main(&args)
        } else {
            gui_main()
        }
    };
    exit_with(code);
}

// Tells whether a run of these arguments may show no window, so it must never wait on a UAC prompt.
fn headless(args: &[String], silent: bool) -> bool {
    silent || flag(args, "stage") || flag(args, "recover")
}

// Hands an unelevated run to an elevated copy through one UAC prompt, or refuses with NEEDS_ADMIN when it may not ask.
fn elevate_main(args: &[String], silent: bool) -> i32 {
    let handed_over = flag(args, "elevated");
    if headless(args, silent) || handed_over {
        let why = if handed_over { "Windows did not give them" } else { "a run without a window never asks" };
        ilog!("setup needs administrator rights and {why}, so nothing was changed");
        if handed_over && !silent {
            win::message_box_error(SETUP_TITLE, NEEDS_ADMIN_TEXT);
        }
        if flag(args, "update") {
            update::reopen_untouched_launcher(args);
        } else if flag(args, "recover") {
            update::reopen_after_refused_recovery(args);
        }
        update::clean_up_recover_run_dir();
        return exit::NEEDS_ADMIN;
    }
    if flag(args, "update") {
        return update::elevate_with_splash(args);
    }
    match win::start_elevated(args) {
        win::Asked::Started(copy) => {
            ilog!("setup: handed over to an elevated copy (pid {})", copy.pid());
            let code = copy.wait(Duration::MAX).map_or(exit::FAILED, |code| code as i32);
            ilog!("setup: the elevated copy exited with {code}");
            code
        }
        win::Asked::Declined => {
            ilog!("setup: the administrator prompt was declined, nothing was changed");
            exit::NEEDS_ADMIN
        }
        win::Asked::Failed(e) => {
            ilog!("setup: {e}");
            win::message_box_error(SETUP_TITLE, NEEDS_ADMIN_TEXT);
            exit::NEEDS_ADMIN
        }
    }
}

// Logs the exit code and ends the process with it.
fn exit_with(code: i32) -> ! {
    ilog!("---- peebify-installer exit: {code}");
    std::process::exit(code);
}

// Checks every argument is a known flag or an option followed by a value, naming the first bad one.
fn validate_args(args: &[String]) -> Result<(), String> {
    let mut i = 0;
    if args.first().map(String::as_str) == Some("inspect") {
        i = 1;
    }
    while i < args.len() {
        let token = norm(&args[i]);
        if KNOWN_OPTIONS.contains(&token.as_str()) {
            let missing = args
                .get(i + 1)
                .is_none_or(|value| value.trim().is_empty() || value.starts_with('-') || value.starts_with('/'));
            if missing {
                return Err(format!("{} needs a value", args[i]));
            }
            i += 2;
            continue;
        }
        if !KNOWN_FLAGS.contains(&token.as_str()) {
            return Err(format!("Unknown option: {}", args[i]));
        }
        i += 1;
    }
    Ok(())
}

// Turns an engine result into the process exit code, logging failures and cancels.
fn engine_exit_code(result: Result<(), EngineError>, context: &str) -> i32 {
    match result {
        Ok(()) => exit::OK,
        Err(EngineError::Cancelled) => {
            ilog!("{context}: cancelled");
            exit::CANCELLED
        }
        Err(EngineError::Failed(e)) => {
            ilog!("{context} failed: {e}");
            exit::FAILED
        }
    }
}

// Strips the slash or dash prefix from an argument and lowercases it for matching.
fn norm(token: &str) -> String {
    token.trim_start_matches('/').trim_start_matches("--").trim_start_matches('-').to_ascii_lowercase()
}

// Tells whether the named flag was passed, in any prefix or case.
fn flag(args: &[String], name: &str) -> bool {
    args.iter().any(|a| norm(a) == name)
}

// Returns the argument that follows the named option, if any.
fn value_of(args: &[String], name: &str) -> Option<String> {
    let idx = args.iter().position(|a| norm(a) == name)?;
    args.get(idx + 1).cloned()
}

// Opens the payload attached to this exe, failing when there is none.
fn require_payload() -> Result<Payload, String> {
    match Payload::open_current_exe()? {
        Some(p) => {
            ilog!("payload: v{}", p.manifest.version);
            Ok(p)
        }
        None => Err("this installer has no payload attached, so the download is damaged".into()),
    }
}

// Runs the install window, or opens the uninstaller when this copy carries no payload.
fn gui_main() -> i32 {
    match Payload::open_current_exe() {
        Ok(Some(payload)) => {
            ilog!("payload: v{}", payload.manifest.version);
            match ui::wizard::run(payload.clone()) {
                Ok(code) => code,
                Err(e) => {
                    ilog!("setup: the window could not open ({e})");
                    install_without_window(&payload)
                }
            }
        }
        Ok(None) => {
            let dir = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.to_path_buf()));
            match dir {
                Some(dir) if dir.join(consts::INSTALL_MANIFEST_NAME).exists() => open_uninstaller(dir),
                _ => {
                    win::message_box_error(
                        "Peebify Launcher Setup",
                        "This installer is incomplete, download a fresh copy from peebify.net",
                    );
                    exit::PAYLOAD_CORRUPT
                }
            }
        }
        Err(e) => {
            win::message_box_error("Peebify Launcher Setup", &e);
            exit::PAYLOAD_CORRUPT
        }
    }
}

// Installs without a window from the command line options and optionally starts the launcher.
fn silent_install_main(args: &[String]) -> i32 {
    let payload = match require_payload() {
        Ok(p) => p,
        Err(e) => {
            ilog!("silent install: {e}");
            return exit::PAYLOAD_CORRUPT;
        }
    };
    let move_from = install::per_user_install(None);
    let named = value_of(args, "install-dir").map(PathBuf::from);
    let opts = InstallOptions {
        install_dir: named.unwrap_or_else(|| paths::home_for(move_from.as_deref())),
        desktop_shortcut: !flag(args, "no-desktop-shortcut"),
        move_from,
    };
    let sink = msg::log_sink();
    let code = engine_exit_code(install::perform_install(&payload, &opts, &Cancel::default(), &sink), "silent install");
    if code != exit::OK {
        return code;
    }

    if flag(args, "launch") {
        let _ = install::launch_app(&opts.install_dir, &payload.manifest.main_binary, &[]);
    }
    exit::OK
}

const SETUP_TITLE: &str = "Peebify Launcher Setup";
const NEEDS_ADMIN_TEXT: &str = "Setup needs administrator permission to install Peebify Launcher, so nothing has \
                                changed";
const REMOVE_WITHOUT_WINDOW: &str = "Setup couldn't open its window, would you like to uninstall Peebify Launcher \
                                     anyway?\n\nYour settings and installed games will stay on this PC";

// Asks by message box, installs where Peebify is or goes by default, then reports the result and warnings.
fn install_without_window(payload: &Payload) -> i32 {
    if !win::message_box_yes_no(
        SETUP_TITLE,
        "Setup couldn't open its window, would you like to install Peebify Launcher anyway?\n\nYou'll see a message \
         when it's finished. To install without a window next time, run setup with /S",
    ) {
        return exit::CANCELLED;
    }
    let move_from = install::per_user_install(None);
    let install_dir = paths::home_for(move_from.as_deref());
    let opts = InstallOptions { install_dir, desktop_shortcut: true, move_from };
    let (sink, events) = std::sync::mpsc::channel();
    let result = install::perform_install(payload, &opts, &Cancel::default(), &sink);
    drop(sink);
    let warnings: Vec<String> = events
        .try_iter()
        .filter_map(|event| match event {
            msg::EngineEvent::Warning(warning) => Some(warning),
            _ => None,
        })
        .collect();
    match &result {
        Ok(()) => {
            let mut text = format!("{} is installed in {}.", consts::PRODUCT_NAME, opts.install_dir.display());
            for warning in &warnings {
                text.push_str("\n\n");
                text.push_str(warning);
            }
            win::message_box_info(SETUP_TITLE, &text);
            let _ = install::launch_app(&opts.install_dir, &payload.manifest.main_binary, &[]);
        }
        Err(EngineError::Failed(e)) => {
            win::message_box_error(SETUP_TITLE, &format!("Setup couldn't install {}\n\n{e}", consts::PRODUCT_NAME));
        }
        Err(EngineError::Cancelled) => {}
    }
    engine_exit_code(result, "install without a window")
}

// Asks by message box and starts an uninstall that keeps settings and games.
fn uninstall_without_window(install_dir: PathBuf) -> i32 {
    if !win::message_box_yes_no(consts::PRODUCT_NAME, REMOVE_WITHOUT_WINDOW) {
        return exit::CANCELLED;
    }
    let opts = UninstallOptions { install_dir, remove_data: false, remove_games: false };
    match install::respawn_for_uninstall(&opts, install::SecondStage::Run) {
        Ok(()) => exit::OK,
        Err(e) => {
            ilog!("uninstall respawn failed: {e}");
            win::message_box_error(consts::PRODUCT_NAME, &e);
            exit::FAILED
        }
    }
}

// Finds the install folder to remove and runs or stages the uninstall the arguments ask for.
fn uninstall_main(args: &[String], silent: bool) -> i32 {
    let exe_dir = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.to_path_buf()));
    let install_dir = match resolve_uninstall_dir(
        value_of(args, "dir").map(PathBuf::from),
        exe_dir,
        win::registered_install_location(),
        |dir| dir.join(consts::INSTALL_MANIFEST_NAME).exists(),
    ) {
        Ok(dir) => dir,
        Err(message) => {
            ilog!("uninstall refused: {message}");
            if !silent {
                win::message_box_error("Peebify Launcher", &message);
            }
            if flag(args, "second-stage") {
                install::schedule_self_delete();
            }
            return exit::FAILED;
        }
    };
    if !paths::is_install_home(&install_dir) {
        let message = format!(
            "{} is not where {} is installed, so nothing was removed.",
            install_dir.display(),
            consts::PRODUCT_NAME
        );
        ilog!("uninstall refused: {message}");
        if !silent {
            win::message_box_error("Peebify Launcher", &message);
        }
        if flag(args, "second-stage") {
            install::schedule_self_delete();
        }
        return exit::FAILED;
    }
    let opts = UninstallOptions {
        install_dir,
        remove_data: flag(args, "remove-data"),
        remove_games: flag(args, "remove-games"),
    };

    if flag(args, "second-stage") {
        let code = if silent {
            engine_exit_code(install::perform_uninstall(&opts, &msg::log_sink()), "uninstall")
        } else {
            staged_uninstall(opts, flag(args, "choose"))
        };
        install::schedule_self_delete();
        code
    } else if silent {
        match install::respawn_for_uninstall(&opts, install::SecondStage::Silent) {
            Ok(()) => exit::OK,
            Err(e) => {
                ilog!("uninstall respawn failed: {e}");
                exit::FAILED
            }
        }
    } else {
        open_uninstaller(opts.install_dir)
    }
}

// Starts the uninstall chooser from a temp copy, falling back to running it in place.
fn open_uninstaller(install_dir: PathBuf) -> i32 {
    let opts = UninstallOptions { install_dir: install_dir.clone(), remove_data: false, remove_games: false };
    match install::respawn_for_uninstall(&opts, install::SecondStage::Choose) {
        Ok(()) => return exit::OK,
        Err(e) => ilog!("uninstall: could not stage the uninstaller ({e}), choosing in place"),
    }
    let launch =
        ui::uninstall::Launch { install_dir: install_dir.clone(), staged: false, start: ui::uninstall::Start::Choose };
    match ui::uninstall::run(launch) {
        Ok(code) => code,
        Err(e) => {
            ilog!("uninstall: the window could not open ({e})");
            uninstall_without_window(install_dir)
        }
    }
}

// Runs the second stage uninstall window, or removes without it after asking when it cannot open.
fn staged_uninstall(opts: UninstallOptions, choose: bool) -> i32 {
    let launch = ui::uninstall::Launch {
        install_dir: opts.install_dir.clone(),
        staged: true,
        start: if choose { ui::uninstall::Start::Choose } else { ui::uninstall::Start::Remove(opts.clone()) },
    };
    match ui::uninstall::run(launch) {
        Ok(code) => code,
        Err(e) => {
            ilog!("uninstall: the window could not open ({e}), running without it");
            let confirmed = !choose || win::message_box_yes_no(consts::PRODUCT_NAME, REMOVE_WITHOUT_WINDOW);
            if !confirmed {
                return exit::CANCELLED;
            }
            engine_exit_code(install::perform_uninstall(&opts, &msg::log_sink()), "uninstall")
        }
    }
}

// Picks the folder to uninstall and refuses one that is not a recognised launcher install.
fn resolve_uninstall_dir(
    explicit: Option<PathBuf>,
    exe_dir: Option<PathBuf>,
    registered: Option<PathBuf>,
    has_manifest: impl Fn(&Path) -> bool,
) -> Result<PathBuf, String> {
    let is_registered = |dir: &Path| registered.as_deref().is_some_and(|r| paths::same_path(dir, r));
    let dir = match explicit {
        Some(dir) => dir,
        None => match exe_dir {
            Some(dir) if has_manifest(&dir) || is_registered(&dir) => dir,
            other => {
                registered.clone().or(other).ok_or_else(|| "Setup couldn't find the installation folder".to_string())?
            }
        },
    };
    let recognised = has_manifest(&dir) || is_registered(&dir) || paths::is_default_install_dir(&dir);
    if paths::validate_install_dir(&dir).is_err() || !recognised {
        return Err(format!(
            "{} is not a {} install folder, so nothing was removed.",
            dir.display(),
            consts::PRODUCT_NAME
        ));
    }
    Ok(dir)
}

// Turns a tool result into an exit code, printing failures as JSON to stderr.
fn tool_exit(result: Result<(), String>) -> i32 {
    match result {
        Ok(()) => exit::OK,
        Err(e) => {
            eprintln!("{}", serde_json::json!({ "ok": false, "error": e }));
            exit::FAILED
        }
    }
}

// Checks a built setup's payload and prints its manifest and file list as JSON.
fn inspect_main(args: &[String]) -> i32 {
    tool_exit((|| -> Result<(), String> {
        let file = PathBuf::from(value_of(args, "file").ok_or_else(|| "inspect: missing --file".to_string())?);
        let payload = Payload::open(&file)?.ok_or_else(|| "no payload footer found (plain stub?)".to_string())?;
        payload.verify()?;
        let files = payload.list()?;
        if files.len() as u64 != payload.manifest.file_count {
            return Err(format!(
                "the payload holds {} files but its manifest lists {}",
                files.len(),
                payload.manifest.file_count
            ));
        }
        if !files.contains(&payload.manifest.main_binary) {
            return Err(format!("the payload has no {}", payload.manifest.main_binary));
        }
        println!(
            "{}",
            serde_json::json!({
                "ok": true,
                "verified": true,
                "manifest": serde_json::to_value(&payload.manifest).map_err(|e| e.to_string())?,
                "payloadBytes": payload.footer.payload_len,
                "files": files,
            })
        );
        Ok(())
    })())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> PathBuf {
        PathBuf::from(s)
    }

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|a| a.to_string()).collect()
    }

    #[test]
    fn options_need_a_value() {
        assert!(validate_args(&args(&["/S", "--install-dir", r"D:\Peebify"])).is_ok());
        assert!(validate_args(&args(&["inspect", "--file", "setup.exe"])).is_ok());
        let missing = validate_args(&args(&["/S", "--install-dir"])).unwrap_err();
        assert!(missing.contains("--install-dir"));
        assert!(validate_args(&args(&["--install-dir", "--launch"])).is_err());
        assert!(validate_args(&args(&["--install-dir", "/S"])).is_err());
        assert!(validate_args(&args(&["--install-dir", ""])).is_err());
        assert!(validate_args(&args(&["--bogus"])).unwrap_err().starts_with("Unknown option: --bogus"));
        assert!(validate_args(&args(&["/passive"])).is_err());
    }

    #[test]
    fn usage_lists_every_option_in_both_layouts() {
        for console in [true, false] {
            let text = usage(console);
            for (name, what) in USAGE_MODES.iter().chain(USAGE_OPTIONS) {
                assert!(text.contains(name) && text.contains(what), "{name}");
            }
            assert!(text.contains("64 bad usage"));
        }
        assert!(usage(true).contains(&format!("  {:<24}Start the launcher", "--launch")));
        assert!(usage(true).contains("7 needs administrator"));
    }

    #[test]
    fn only_runs_that_may_show_a_window_ask_for_administrator_rights() {
        assert!(headless(&args(&["/UPDATE", "/S"]), true));
        assert!(headless(&args(&["/STAGE", "--install-dir", r"C:\P"]), false));
        assert!(headless(&args(&["--recover", "--pid", "1"]), false));
        assert!(!headless(&args(&["/UPDATE", "--pid", "1"]), false));
        assert!(!headless(&args(&[]), false));
        assert!(validate_args(&args(&["/UPDATE", "--elevated"])).is_ok());
        assert_eq!(exit::NEEDS_ADMIN, 7);
    }

    #[test]
    fn stray_setup_folder_falls_back_to_registered_install() {
        let real = p(r"D:\Games\Peebify Launcher");
        let dir = resolve_uninstall_dir(None, Some(p(r"D:\Stuff\Setups")), Some(real.clone()), |_| false).unwrap();
        assert_eq!(dir, real);
    }

    #[test]
    fn stray_setup_folder_without_registration_is_refused() {
        let result = resolve_uninstall_dir(None, Some(p(r"D:\Stuff\Setups")), None, |_| false);
        assert!(result.is_err());
    }

    #[test]
    fn exe_folder_with_manifest_is_used() {
        let own = p(r"D:\Apps\Peebify");
        let dir = resolve_uninstall_dir(None, Some(own.clone()), Some(p(r"D:\Games\Peebify Launcher")), |d| {
            paths::same_path(d, &own)
        })
        .unwrap();
        assert_eq!(dir, own);
    }

    #[test]
    fn registered_folder_without_manifest_is_allowed() {
        let real = p(r"D:\Games\Peebify Launcher");
        let dir = resolve_uninstall_dir(None, Some(p(r"d:\games\peebify launcher\")), Some(real), |_| false).unwrap();
        assert_eq!(dir, p(r"d:\games\peebify launcher\"));
    }

    #[test]
    fn explicit_unrecognised_dir_is_refused() {
        let result =
            resolve_uninstall_dir(Some(p(r"D:\Stuff\Setups")), None, Some(p(r"D:\Games\Peebify Launcher")), |_| false);
        assert!(result.is_err());
    }

    #[test]
    fn explicit_drive_root_is_refused_even_with_manifest() {
        let result = resolve_uninstall_dir(Some(p(r"D:\")), None, None, |_| true);
        assert!(result.is_err());
    }

    #[test]
    fn default_install_dir_without_manifest_is_allowed() {
        let default = consts::default_install_dir();
        let dir = resolve_uninstall_dir(Some(default.clone()), None, None, |_| false).unwrap();
        assert_eq!(dir, default);
    }
}
