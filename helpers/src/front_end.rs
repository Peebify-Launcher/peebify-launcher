// ------------ Official Launcher Driver ------------
// Runs a publisher's own launcher out of sight for the launcher: hides its windows, presses its Play button once its
// log says it is ready, waits on the game's process with its main window kept hidden, then closes it after the game.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED};
use windows::Win32::UI::Accessibility::{CUIAutomation, IUIAutomation, TreeScope_Children, UIA_ButtonControlTypeId};
use windows_sys::Win32::Foundation::{HWND, POINT, RECT, WAIT_OBJECT_0};
use windows_sys::Win32::Graphics::Gdi::ScreenToClient;
use windows_sys::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, TerminateProcess, INFINITE, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
};
use windows_sys::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows_sys::Win32::UI::HiDpi::{SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetAncestor, IsWindow, MsgWaitForMultipleObjects, PeekMessageW, PostMessageW, ShowWindow,
    TranslateMessage, CHILDID_SELF, EVENT_OBJECT_SHOW, GA_ROOT, MSG, OBJID_WINDOW, PM_REMOVE, QS_ALLINPUT, SW_HIDE,
    SW_SHOW, WINEVENT_OUTOFCONTEXT, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE,
};

use crate::common::process::{find_processes, list_processes, visible_windows_of, Owned};

pub const EXIT_LAUNCHER: i32 = 5;
pub const EXIT_NOT_STARTED: i32 = 6;

const TICK: Duration = Duration::from_millis(50);
const LOG_EVERY: u32 = 4;
const READY_LIMIT: Duration = Duration::from_secs(120);
const PRESS_RETRY: Duration = Duration::from_secs(10);
const PRESSES: u32 = 3;
const CLICK_GAP: Duration = Duration::from_millis(30);
const WATCH_TICK: Duration = Duration::from_millis(250);
const RESTART_GRACE: Duration = Duration::from_secs(10);
const MK_LBUTTON: usize = 1;

pub struct Plan {
    pub launcher: PathBuf,
    pub arguments: Vec<String>,
    pub client: String,
    pub ready_log: PathBuf,
    pub ready_line: String,
    pub button: String,
}

pub type Start<'a> = dyn FnMut(&Plan) -> Result<(Owned, u32), String> + 'a;

#[derive(Clone, Copy, PartialEq)]
enum Rule {
    Every,
    Only(isize),
    Nothing,
}

struct Hiding {
    rule: Rule,
    hidden: Vec<isize>,
}

static HIDING: Mutex<Hiding> = Mutex::new(Hiding { rule: Rule::Nothing, hidden: Vec::new() });

// ------------ Ready Line ------------

// Tells whether the ready line appears after this launcher's own pid in its log.
pub fn says_ready(log: &str, pid: u32, line: &str) -> bool {
    let marker = format!("pid={pid}");
    let mut from = 0;
    while let Some(found) = log[from..].find(&marker) {
        let end = from + found + marker.len();
        if !log[end..].starts_with(|c: char| c.is_ascii_digit()) {
            return log[end..].contains(line);
        }
        from = end;
    }
    false
}

// Reads the launcher's log as text, or an empty string when it cannot be read.
fn read_log(path: &Path) -> String {
    std::fs::read(path).map(|bytes| String::from_utf8_lossy(&bytes).into_owned()).unwrap_or_default()
}

// ------------ Windows ------------

// Gives the hiding state, shared by the driver's thread and a quitting launcher.
fn hiding() -> std::sync::MutexGuard<'static, Hiding> {
    HIDING.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

// Sets which of the launcher's windows the hiding rule should hide from now on.
fn set_rule(rule: Rule) {
    hiding().rule = rule;
}

// Hides a window when the current rule wants it and remembers it for later.
fn hide(window: HWND) {
    let wanted = match hiding().rule {
        Rule::Every => true,
        Rule::Only(main) => main == window as isize,
        Rule::Nothing => false,
    };
    if !wanted {
        return;
    }
    unsafe { ShowWindow(window, SW_HIDE) };
    let mut hiding = hiding();
    if !hiding.hidden.contains(&(window as isize)) {
        hiding.hidden.push(window as isize);
    }
}

// Returns every window the driver has hidden so far.
fn hidden_windows() -> Vec<HWND> {
    hiding().hidden.iter().map(|&window| window as HWND).collect()
}

// Hides each top-level window of the launcher the moment it is shown.
unsafe extern "system" fn on_show(
    _hook: HWINEVENTHOOK,
    _event: u32,
    window: HWND,
    object: i32,
    child: i32,
    _thread: u32,
    _time: u32,
) {
    if object == OBJID_WINDOW && child == CHILDID_SELF as i32 && GetAncestor(window, GA_ROOT) == window {
        hide(window);
    }
}

// Hides any visible windows of the launcher that the show hook missed.
fn sweep(pid: u32) {
    for window in visible_windows_of(pid) {
        hide(window);
    }
}

// Stops hiding and shows the hidden windows again, returning how many came back.
pub fn reveal() -> usize {
    set_rule(Rule::Nothing);
    show_again(hidden_windows())
}

// Shows the hidden windows again from a crashing launcher, skipping it when the driver holds the list right now.
pub fn reveal_on_crash() -> usize {
    let mut hiding = match HIDING.try_lock() {
        Ok(hiding) => hiding,
        Err(std::sync::TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => return 0,
    };
    hiding.rule = Rule::Nothing;
    let hidden = hiding.hidden.iter().map(|&window| window as HWND).collect();
    drop(hiding);
    show_again(hidden)
}

// Shows each window that still exists and was hidden, returning how many came back.
fn show_again(windows: Vec<HWND>) -> usize {
    windows.into_iter().filter(|&window| unsafe { IsWindow(window) != 0 && ShowWindow(window, SW_SHOW) == 0 }).count()
}

// Handles the window messages already waiting, so hooks and posted clicks get through.
fn drain() {
    let mut message: MSG = unsafe { std::mem::zeroed() };
    while unsafe { PeekMessageW(&mut message, std::ptr::null_mut(), 0, 0, PM_REMOVE) } != 0 {
        unsafe {
            TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
}

// Handles window messages for the given time so hooks and posted clicks get through.
fn pump(wait: Duration) {
    let until = Instant::now() + wait;
    loop {
        drain();
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        unsafe { MsgWaitForMultipleObjects(0, std::ptr::null(), 0, left.as_millis() as u32, QS_ALLINPUT) };
    }
}

// ------------ Play Button ------------

struct Automation(IUIAutomation);

impl Automation {
    // Starts UI Automation, or returns none when Windows cannot provide it.
    fn new() -> Option<Self> {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).ok().map(Self)
        }
    }

    // Finds a button among the window's children whose class starts with the prefix.
    fn button(&self, window: HWND, prefix: &str) -> Option<RECT> {
        unsafe {
            let root = self.0.ElementFromHandle(windows::Win32::Foundation::HWND(window)).ok()?;
            let children = root.FindAll(TreeScope_Children, &self.0.CreateTrueCondition().ok()?).ok()?;
            for index in 0..children.Length().ok()? {
                let Ok(child) = children.GetElement(index) else { continue };
                if child.CurrentControlType().ok() != Some(UIA_ButtonControlTypeId) {
                    continue;
                }
                let class = child.CurrentClassName().map(|c| c.to_string()).unwrap_or_default();
                let Ok(r) = child.CurrentBoundingRectangle() else { continue };
                if class.starts_with(prefix) && r.right > r.left && r.bottom > r.top {
                    return Some(RECT { left: r.left, top: r.top, right: r.right, bottom: r.bottom });
                }
            }
            None
        }
    }

    // Finds the Play button in any of the hidden launcher windows, with its window.
    fn find(&self, prefix: &str) -> Option<(HWND, RECT)> {
        hidden_windows()
            .into_iter()
            .filter(|&window| unsafe { IsWindow(window) != 0 })
            .find_map(|window| self.button(window, prefix).map(|rect| (window, rect)))
    }
}

// Clicks the middle of the button by posting mouse messages to its window.
fn press(window: HWND, button: RECT) {
    let mut point = POINT { x: (button.left + button.right) / 2, y: (button.top + button.bottom) / 2 };
    unsafe { ScreenToClient(window, &mut point) };
    let position = (((point.y as u32 & 0xFFFF) << 16) | (point.x as u32 & 0xFFFF)) as isize;
    unsafe { PostMessageW(window, WM_MOUSEMOVE, 0, position) };
    pump(CLICK_GAP);
    unsafe { PostMessageW(window, WM_LBUTTONDOWN, MK_LBUTTON, position) };
    pump(CLICK_GAP);
    unsafe { PostMessageW(window, WM_LBUTTONUP, 0, position) };
}

// ------------ Processes ------------

// Tells whether the game client process is running.
fn client_running(client: &str) -> bool {
    !find_processes(client).is_empty()
}

enum Waited {
    Ended,
    Unavailable,
}

// Waits on the running client's process until it ends, handling messages for the show hook, unless it can't be opened.
fn wait_for_client(client: &str) -> Waited {
    let Some(&pid) = find_processes(client).first() else {
        return Waited::Ended;
    };
    let process = Owned(unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) });
    if process.0.is_null() {
        return Waited::Unavailable;
    }
    loop {
        drain();
        match unsafe { MsgWaitForMultipleObjects(1, &process.0, 0, INFINITE, QS_ALLINPUT) } {
            WAIT_OBJECT_0 => return Waited::Ended,
            woke if woke == WAIT_OBJECT_0 + 1 => continue,
            _ => return Waited::Unavailable,
        }
    }
}

// Returns the full exe path of a process, or none when it cannot be opened.
fn image_of(pid: u32) -> Option<PathBuf> {
    let process = Owned(unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) });
    if process.0.is_null() {
        return None;
    }
    let mut buffer = [0u16; 1024];
    let mut length = buffer.len() as u32;
    let read = unsafe { QueryFullProcessImageNameW(process.0, PROCESS_NAME_WIN32, buffer.as_mut_ptr(), &mut length) };
    (read != 0).then(|| PathBuf::from(String::from_utf16_lossy(&buffer[..length as usize])))
}

// Ends the launcher and its child processes from its folder, returning how many closed.
fn close_launcher(launcher: &Owned, pid: u32, folder: &Path) -> usize {
    let processes = list_processes();
    let mut tree = vec![pid];
    let mut next = 0;
    while next < tree.len() {
        let parent = tree[next];
        for (_, child, of) in &processes {
            if *of == parent && !tree.contains(child) {
                tree.push(*child);
            }
        }
        next += 1;
    }
    let mut closed = 0;
    for &member in tree.iter().skip(1).rev() {
        if !image_of(member).is_some_and(|image| image.starts_with(folder)) {
            continue;
        }
        let process = Owned(unsafe { OpenProcess(PROCESS_TERMINATE, 0, member) });
        if !process.0.is_null() && unsafe { TerminateProcess(process.0, 0) } != 0 {
            closed += 1;
        }
    }
    if launcher.alive() && unsafe { TerminateProcess(launcher.0, 0) } != 0 {
        closed += 1;
    }
    closed
}

// ------------ Run ------------

// Starts the launcher out of sight on this thread, drives it until the game ends and returns the exit code.
pub fn run(plan: &Plan, start: &mut Start, log: &mut dyn FnMut(&str)) -> i32 {
    unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    {
        let mut hiding = hiding();
        hiding.rule = Rule::Every;
        hiding.hidden.clear();
    }
    let (launcher, pid) = match start(plan) {
        Ok(started) => started,
        Err(error) => {
            log(&error);
            return EXIT_LAUNCHER;
        }
    };
    log(&format!("{} started out of sight, pid {pid}", plan.launcher.display()));
    let hook = unsafe {
        SetWinEventHook(
            EVENT_OBJECT_SHOW,
            EVENT_OBJECT_SHOW,
            std::ptr::null_mut(),
            Some(on_show),
            pid,
            0,
            WINEVENT_OUTOFCONTEXT,
        )
    };
    if hook.is_null() {
        log("could not watch the launcher's windows as they open, falling back to checking every 50 ms");
    }
    let code = drive(plan, &launcher, pid, !hook.is_null(), log);
    if !hook.is_null() {
        unsafe { UnhookWinEvent(hook) };
    }
    code
}

// Presses Play when ready, waits out the game and its restarts, then closes the launcher.
fn drive(plan: &Plan, launcher: &Owned, pid: u32, hooked: bool, log: &mut dyn FnMut(&str)) -> i32 {
    let automation = Automation::new();
    if automation.is_none() {
        log("UI Automation is unavailable, so the Play button can't be pressed");
    }
    let started = Instant::now();
    let mut ready = false;
    let mut main: Option<HWND> = None;
    let mut presses = 0;
    let mut last_press: Option<Instant> = None;
    let mut gave_up = false;
    let mut tick = 0u32;

    while !client_running(&plan.client) {
        if !launcher.alive() {
            log("the launcher closed before the game started");
            return EXIT_LAUNCHER;
        }
        sweep(pid);
        if !ready && tick.is_multiple_of(LOG_EVERY) && says_ready(&read_log(&plan.ready_log), pid, &plan.ready_line) {
            ready = true;
            log(&format!("the launcher is ready after {} ms", started.elapsed().as_millis()));
        }
        let due = last_press.is_none_or(|at| at.elapsed() >= PRESS_RETRY);
        if ready && !gave_up && presses < PRESSES && due {
            if let Some((window, button)) = automation.as_ref().and_then(|a| a.find(&plan.button)) {
                press(window, button);
                main = Some(window);
                presses += 1;
                last_press = Some(Instant::now());
                log(&format!("pressed Play (try {presses}) after {} ms", started.elapsed().as_millis()));
            }
        }
        let stuck = started.elapsed() >= READY_LIMIT || (presses == PRESSES && due);
        if stuck && !gave_up {
            gave_up = true;
            let shown = reveal();
            log(&format!(
                "the game didn't start (ready: {ready}, presses: {presses}), so {shown} launcher window(s) were shown again"
            ));
        }
        pump(TICK);
        tick = tick.wrapping_add(1);
    }
    log(&format!("{} started after {} ms", plan.client, started.elapsed().as_millis()));
    set_rule(match (gave_up, main) {
        (false, Some(window)) => Rule::Only(window as isize),
        _ => Rule::Nothing,
    });

    let mut by_handle = hooked;
    loop {
        while client_running(&plan.client) {
            sweep(pid);
            if by_handle {
                match wait_for_client(&plan.client) {
                    Waited::Ended => continue,
                    Waited::Unavailable => {
                        by_handle = false;
                        log("could not wait on the game's process, falling back to checking every 250 ms");
                    }
                }
            }
            pump(WATCH_TICK);
        }
        let closed_at = Instant::now();
        while closed_at.elapsed() < RESTART_GRACE && !client_running(&plan.client) {
            sweep(pid);
            pump(WATCH_TICK);
        }
        if !client_running(&plan.client) {
            break;
        }
        log(&format!("{} started again", plan.client));
    }

    if gave_up || !launcher.alive() {
        log("the game closed");
        return if gave_up { EXIT_NOT_STARTED } else { 0 };
    }
    let folder = plan.launcher.parent().unwrap_or(Path::new(""));
    let closed = close_launcher(launcher, pid, folder);
    log(&format!("the game closed, so the launcher was closed ({closed} process(es))"));
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ready_line_must_follow_this_launchers_pid() {
        let log = "Log Init (pid=7068) =====\nall ready, wait for start game\n";
        assert!(says_ready(log, 7068, "all ready, wait for start game"));
        assert!(!says_ready(log, 706, "all ready, wait for start game"));
        assert!(!says_ready(log, 9448, "all ready, wait for start game"));
        assert!(!says_ready("Log Init (pid=7068)\nchecking\n", 7068, "all ready"));
        assert!(!says_ready("all ready\nLog Init (pid=7068)\n", 7068, "all ready"));
        assert!(says_ready("pid=70681 x\npid=7068)\nall ready\n", 7068, "all ready"));
    }
}
