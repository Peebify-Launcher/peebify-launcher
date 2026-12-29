// ------------ Windows Platform ------------
// Thin wrappers over Windows: toast notifications and the app identity behind them, the launch link, the tasks that
// start the launcher, the elevated start, and the power settings that keep transfers fast and the PC awake.

use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Once, OnceLock};
use std::time::Duration;

use parking_lot::Mutex;
use peebify_ui::thread::Ui;
use peebify_ui::window::{self, Sent};
use serde_json::{json, Value};
use windows::core::{Interface, BSTR};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::System::TaskScheduler::{
    IExecAction, IRegisteredTask, ITaskFolder, ITaskService, TaskScheduler, TASK_CREATE_OR_UPDATE,
    TASK_LOGON_INTERACTIVE_TOKEN,
};
use windows::Win32::System::Variant::VARIANT;
use windows_sys::Win32::System::Power::{PowerRegisterSuspendResumeNotification, DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS};
use windows_sys::Win32::UI::WindowsAndMessaging::{DEVICE_NOTIFY_CALLBACK, PBT_APMRESUMEAUTOMATIC, PBT_APMSUSPEND};

use crate::backend::system::host;
use crate::backend::system::host::{App, IDENTIFIER};
use crate::backend::{now_ms, BackendState};
use crate::views::text::{tv, Arg};

// ------------ System Notifications ------------
// Windows toasts, worded from the language files, for what happened out of sight, each with a replacing tag and a link.
// While a game runs or Windows is busy they are held, and one toast sums them up when that ends.

pub(crate) struct Toast {
    tag: String,
    title: String,
    body: String,
    open: String,
    button: Option<(String, String)>,
}

impl Toast {
    // Makes a toast under a tag, with a title and body, that opens the launcher's Home page.
    pub(crate) fn new(tag: impl Into<String>, title: impl Into<String>, body: impl Into<String>) -> Self {
        let (tag, title, body) = (tag.into(), title.into(), body.into());
        Self { tag, title, body, open: open_link("home", None), button: None }
    }

    // Sets the link a click on the toast opens.
    pub(crate) fn opens(mut self, link: String) -> Self {
        self.open = link;
        self
    }

    // Adds a button with this label that opens a link.
    pub(crate) fn button(mut self, label: String, link: String) -> Self {
        self.button = Some((label, link));
        self
    }
}

// Returns the link that opens a page of the launcher, on a game when one is given.
pub(crate) fn open_link(page: &str, game: Option<&str>) -> String {
    match game {
        Some(game) => format!("{LINK_SCHEME}://open/{page}/{game}"),
        None => format!("{LINK_SCHEME}://open/{page}"),
    }
}

// Returns the link that starts a game.
pub(crate) fn launch_link(game: &str) -> String {
    format!("{LINK_SCHEME}://launch/{game}")
}

const HELD_CAP: usize = 20;
const HELD_CHECK: Duration = Duration::from_secs(20);
const HELD_NAMES: usize = 3;

static WATCHING: AtomicBool = AtomicBool::new(false);
static HELD_TOASTS: Mutex<Vec<Toast>> = Mutex::new(Vec::new());

// Shows a Windows toast when notifications are on and the window is hidden or minimized, or holds it for later.
pub(crate) fn notify(app: &App, toast: Toast) {
    if !notifications_on(app) {
        log::debug!("[os-notify] Skipped \"{}\": system notifications are off", toast.title);
        return;
    }
    if !out_of_sight() {
        log::debug!("[os-notify] Skipped \"{}\": the launcher window is open", toast.title);
        return;
    }
    if held_back(app) {
        hold(&mut HELD_TOASTS.lock(), toast);
        watch(app);
        return;
    }
    if let Err(e) = show(app, &toast) {
        log::warn!("[os-notify] Failed to show system notification \"{}\": {e}", toast.title);
    }
}

// Tells something about a game in the launcher, and in Windows while its window is hidden. Its next word replaces it.
pub(crate) fn tell_of_game(app: &App, what: &str, game: &str, title: String, text: String) {
    let key = format!("{what}-{game}");
    let _ = app.emit("game-alert", serde_json::json!({ "gameId": game, "key": key, "title": title, "text": text }));
    notify(app, Toast::new(key, title, text).opens(open_link("home", Some(game))));
}

// Tells whether the player has turned system notifications on.
fn notifications_on(app: &App) -> bool {
    app.try_backend().is_some_and(|state| matches!(state.config.get("behavior.osNotifications"), Value::Bool(true)))
}

// Tells whether the main window is hidden in the tray or minimized.
fn out_of_sight() -> bool {
    super::window::main_view().is_none_or(|view| !view.visible.unwrap_or(true) || view.minimized.unwrap_or(false))
}

// Tells whether toasts wait: a game runs or Windows says the player is busy.
fn held_back(app: &App) -> bool {
    app.try_backend().is_some_and(|state| state.game.is_any_game_active()) || windows_busy()
}

// Tells whether Windows reports a fullscreen app, a presentation or a busy state.
fn windows_busy() -> bool {
    use windows_sys::Win32::UI::Shell::{
        SHQueryUserNotificationState, QUNS_APP, QUNS_BUSY, QUNS_PRESENTATION_MODE, QUNS_RUNNING_D3D_FULL_SCREEN,
    };

    let mut state = 0;
    let read = unsafe { SHQueryUserNotificationState(&mut state) };
    read >= 0 && [QUNS_BUSY, QUNS_RUNNING_D3D_FULL_SCREEN, QUNS_PRESENTATION_MODE, QUNS_APP].contains(&state)
}

// Keeps a toast for later, replacing an older one under the same tag and keeping the newest twenty.
fn hold(held: &mut Vec<Toast>, toast: Toast) {
    held.retain(|kept| kept.tag != toast.tag);
    held.push(toast);
    let extra = held.len().saturating_sub(HELD_CAP);
    held.drain(..extra);
}

// Starts one background check that shows the held toasts once nothing holds them back.
fn watch(app: &App) {
    if WATCHING.swap(true, Ordering::SeqCst) {
        return;
    }
    let app = app.clone();
    host::spawn(async move {
        loop {
            tokio::time::sleep(HELD_CHECK).await;
            if host::exiting() {
                WATCHING.store(false, Ordering::SeqCst);
                return;
            }
            if !held_back(&app) {
                WATCHING.store(false, Ordering::SeqCst);
                show_held(&app);
                return;
            }
        }
    });
}

// Shows the held toasts as one, or drops them when the window is open again or notifications were turned off.
fn show_held(app: &App) {
    let held = std::mem::take(&mut *HELD_TOASTS.lock());
    if !notifications_on(app) || !out_of_sight() {
        return;
    }
    if let Some(toast) = summary(held) {
        if let Err(e) = show(app, &toast) {
            log::warn!("[os-notify] Failed to show the held notifications: {e}");
        }
    }
}

// Gives the one toast that stands for the held ones: the toast itself, or a count with the first titles.
fn summary(mut held: Vec<Toast>) -> Option<Toast> {
    if held.len() <= 1 {
        return held.pop();
    }
    let title = tv("app.toast.heldTitle", &[("count", Arg::Number(held.len() as f64))]);
    let names: Vec<&str> = held.iter().rev().take(HELD_NAMES).map(|toast| toast.title.as_str()).collect();
    Some(Toast::new("held", title, names.join("\n")).opens(open_link("notifications", None)))
}

// Escapes a text so it is safe inside the toast's XML.
fn escaped(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(c),
        }
    }
    out
}

// Builds the toast XML with its escaped texts, its link and its button, activated by link or in the process.
fn toast_xml(toast: &Toast, by_link: bool) -> String {
    let activation = if by_link { "protocol" } else { "foreground" };
    let button = toast.button.as_ref().map_or_else(String::new, |(label, link)| {
        format!(
            "<actions><action content=\"{}\" arguments=\"{}\" activationType=\"{activation}\"/></actions>",
            escaped(label),
            escaped(link)
        )
    });
    format!(
        "<toast duration=\"short\" launch=\"{}\" activationType=\"{activation}\"><visual><binding \
         template=\"ToastGeneric\"><text>{}</text><text>{}</text></binding></visual>{button}</toast>",
        escaped(&toast.open),
        escaped(&toast.title),
        escaped(&toast.body)
    )
}

// Shows a toast under the launcher's app identity, replacing one with the same tag, that opens its link when clicked.
fn show(app: &App, toast: &Toast) -> Result<(), String> {
    use windows::core::{Interface, HSTRING};
    use windows::Data::Xml::Dom::XmlDocument;
    use windows::Foundation::TypedEventHandler;
    use windows::UI::Notifications::{ToastActivatedEventArgs, ToastNotification, ToastNotificationManager};

    let by_link = link_registered();
    let app = app.clone();
    let shown = || -> windows::core::Result<()> {
        let xml = XmlDocument::new()?;
        xml.LoadXml(&HSTRING::from(toast_xml(toast, by_link)))?;
        let made = ToastNotification::CreateToastNotification(&xml)?;
        made.SetTag(&HSTRING::from(tag_of(&toast.tag)))?;
        made.SetGroup(&HSTRING::from(TOAST_GROUP))?;
        if !by_link {
            made.Activated(&TypedEventHandler::new(
                move |_, args: windows::core::Ref<windows::core::IInspectable>| {
                    let link = args
                        .as_ref()
                        .and_then(|args| args.cast::<ToastActivatedEventArgs>().ok())
                        .and_then(|args| args.Arguments().ok())
                        .map(|link| link.to_string())
                        .unwrap_or_default();
                    follow(&app, &link);
                    Ok(())
                },
            ))?;
        }
        ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(AUMID))?.Show(&made)
    };
    shown().map_err(|e| e.to_string())
}

const TOAST_GROUP: &str = "peebify";
const TAG_LIMIT: usize = 64;

// Cuts a tag to the length Windows accepts.
fn tag_of(tag: &str) -> String {
    tag.chars().take(TAG_LIMIT).collect()
}

// Opens what a clicked toast links to, or shows the window when the link says nothing known.
fn follow(app: &App, link: &str) {
    let Some(state) = app.try_backend() else {
        return;
    };
    act(app, state, request(&[link.to_string()]));
}

pub const AUMID: &str = "com.peebify.launcher";

const DISPLAY_NAME: &str = "Peebify Launcher";

// Finds the app icon beside the exe or in the source tree, or None when neither has it.
pub fn icon_path() -> Option<std::path::PathBuf> {
    let dir = host::exe_dir()?;

    let installed = dir.join("icons").join("app.png");
    if installed.exists() {
        return Some(installed);
    }

    let dev = dir.parent()?.parent()?.join("launcher/assets/icons/app.png");
    dev.exists().then_some(dev)
}

// Writes the app identity's name and this exe's icon to the desktop user's registry so toasts show them.
fn describe_to_shell() -> std::io::Result<()> {
    let (key, _) = user_classes()?.create_subkey(format!(r"AppUserModelId\{AUMID}"))?;
    key.set_value("DisplayName", &DISPLAY_NAME)?;
    key.set_value("ShowInSettings", &1u32)?;

    match icon_path() {
        Some(icon) => key.set_value("IconUri", &icon.as_os_str())?,
        None => log::warn!("[aumid] app.png not found; toasts will show no icon"),
    }
    Ok(())
}

// Registers the launcher's app identity with Windows and sets it for this process.
pub fn register_app_id() {
    use windows_sys::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID;

    if let Err(e) = describe_to_shell() {
        log::warn!("[aumid] could not describe {AUMID} to the shell: {e}");
    }

    let hr = unsafe { SetCurrentProcessExplicitAppUserModelID(peebify_helpers::common::wide(AUMID).as_ptr()) };
    if hr < 0 {
        log::warn!("[aumid] SetCurrentProcessExplicitAppUserModelID failed: 0x{hr:08X}");
    } else {
        log::info!("[aumid] process identity set to {AUMID}");
    }
}

// ------------ Launch Links ------------
// The peebify:// link scheme, registered for the desktop's user under Software\Classes so a link starts a game through
// the launcher. A release build writes it again whenever it points at another exe, such as an older install's.

pub(crate) const LINK_SCHEME: &str = "peebify";

// Returns the command the launch link runs for this exe.
fn link_command(exe: &str) -> String {
    format!("\"{exe}\" \"%1\"")
}

// Returns the command the launch link runs now, if it is registered.
fn registered_link() -> Option<String> {
    let path = format!(r"{LINK_SCHEME}\shell\open\command");
    user_classes().ok()?.open_subkey(path).ok().and_then(|key| key.get_value("").ok())
}

// Tells whether the launch link starts this exe, so a toast can open its links through it.
fn link_registered() -> bool {
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    registered_link().is_some_and(|command| command == link_command(&exe.to_string_lossy()))
}

// Points the launch link at this exe for the desktop's user, writing it only when it is missing or stale.
pub(crate) fn register_launch_link() {
    if cfg!(debug_assertions) {
        return;
    }
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let exe = exe.to_string_lossy();
    let command = link_command(&exe);
    let was = registered_link();
    if was.as_deref() == Some(command.as_str()) {
        return;
    }
    let written = (|| -> std::io::Result<()> {
        let (key, _) = user_classes()?.create_subkey(LINK_SCHEME)?;
        key.set_value("", &format!("URL:{DISPLAY_NAME}"))?;
        key.set_value("URL Protocol", &"")?;
        key.create_subkey("DefaultIcon")?.0.set_value("", &format!("\"{exe}\",0"))?;
        key.create_subkey(r"shell\open\command")?.0.set_value("", &command)
    })();
    if let Some(was) = was {
        log::info!("[links] {LINK_SCHEME}:// pointed at another program: {was}");
    }
    match written {
        Ok(()) => log::info!("[links] {LINK_SCHEME}:// now starts games through {exe}"),
        Err(e) => log::warn!("[links] could not register the {LINK_SCHEME}:// link: {e}"),
    }
}

// ------------ Windows Startup ------------
// Two tasks per Windows user under \Peebify, each starting this exe with fixed arguments: one an unelevated start runs
// to reach an elevated copy with no prompt, one at sign in (--from-boot) while Start with Windows is on.

pub(crate) const FROM_TASK_FLAG: &str = "--from-task";
const BOOT_FLAG: &str = "--from-boot";
const TASK_FOLDER: &str = r"\Peebify";
const MAIN_TASK: &str = "Peebify Launcher";
const STARTUP_TASK: &str = "Peebify Launcher Startup";
const FOLDER_SDDL: &str = "D:(A;;GA;;;SY)(A;;GA;;;BA)(A;;GR;;;AU)";
const APP_NAME: &str = "PeebifyLauncher";
const RUN_SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const STARTUP_APPROVED_SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";
const FILE_NOT_FOUND: windows::core::HRESULT = windows::core::HRESULT(0x8007_0002_u32 as i32);
const PATH_NOT_FOUND: windows::core::HRESULT = windows::core::HRESULT(0x8007_0003_u32 as i32);

static BOOT_LAUNCH: OnceLock<bool> = OnceLock::new();

// Tells whether this run was started at Windows sign in, worked out once.
pub fn is_boot_launch() -> bool {
    *BOOT_LAUNCH.get_or_init(|| std::env::args().any(|a| a == BOOT_FLAG))
}

// Removes the launcher's value under a registry key, telling whether there was one.
fn delete_app_value(subkey: &str) -> std::io::Result<bool> {
    use std::io::ErrorKind::NotFound;

    let key = match user_registry()?.open_subkey_with_flags(subkey, winreg::enums::KEY_SET_VALUE) {
        Ok(key) => key,
        Err(e) if e.kind() == NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    match key.delete_value(APP_NAME) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

// Removes the Run entry and its Startup Apps flag that started older versions at sign in.
fn drop_run_value() {
    for subkey in [RUN_SUBKEY, STARTUP_APPROVED_SUBKEY] {
        match delete_app_value(subkey) {
            Ok(true) => log::info!("[startup] Removed the old {APP_NAME} entry under {subkey}."),
            Ok(false) => {}
            Err(e) => log::warn!("[startup] The old {APP_NAME} entry under {subkey} could not be removed: {e}"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Task {
    Main,
    Startup,
}

impl Task {
    // Returns the task's name for a user, which carries the user's SID.
    fn name(self, sid: &str) -> String {
        let base = match self {
            Task::Main => MAIN_TASK,
            Task::Startup => STARTUP_TASK,
        };
        format!("{base} {sid}")
    }

    // Returns the fixed arguments the task starts the launcher with.
    fn arguments(self) -> &'static str {
        match self {
            Task::Main => FROM_TASK_FLAG,
            Task::Startup => BOOT_FLAG,
        }
    }
}

// Tells whether a SID is the plain text Windows writes, so it is safe inside a task's XML and security descriptor.
fn plain_sid(sid: &str) -> bool {
    let plain = |rest: &str| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit() || b == b'-');
    sid.strip_prefix("S-1-").is_some_and(plain)
}

// Builds a task's definition: this exe with fixed arguments as the user, at normal priority, with no time limit.
fn task_xml(task: Task, exe: &Path, sid: &str, elevated: bool) -> String {
    let triggers = match task {
        Task::Main => String::new(),
        Task::Startup => {
            format!("<Triggers><LogonTrigger><Enabled>true</Enabled><UserId>{sid}</UserId></LogonTrigger></Triggers>")
        }
    };
    let level = if elevated { "HighestAvailable" } else { "LeastPrivilege" };
    let command = escaped(&exe.to_string_lossy());
    let folder = exe.parent().map_or_else(String::new, |dir| escaped(&dir.to_string_lossy()));
    let arguments = task.arguments();
    format!(
        "<Task version=\"1.2\" xmlns=\"http://schemas.microsoft.com/windows/2004/02/mit/task\">\
         <RegistrationInfo><Author>{DISPLAY_NAME}</Author></RegistrationInfo>{triggers}\
         <Principals><Principal id=\"Author\"><UserId>{sid}</UserId><LogonType>InteractiveToken</LogonType>\
         <RunLevel>{level}</RunLevel></Principal></Principals>\
         <Settings><MultipleInstancesPolicy>Parallel</MultipleInstancesPolicy>\
         <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>\
         <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries><AllowHardTerminate>true</AllowHardTerminate>\
         <StartWhenAvailable>false</StartWhenAvailable><RunOnlyIfNetworkAvailable>false</RunOnlyIfNetworkAvailable>\
         <IdleSettings><StopOnIdleEnd>false</StopOnIdleEnd><RestartOnIdle>false</RestartOnIdle></IdleSettings>\
         <AllowStartOnDemand>true</AllowStartOnDemand><Enabled>true</Enabled><Hidden>false</Hidden>\
         <RunOnlyIfIdle>false</RunOnlyIfIdle><WakeToRun>false</WakeToRun>\
         <ExecutionTimeLimit>PT0S</ExecutionTimeLimit><Priority>4</Priority></Settings>\
         <Actions Context=\"Author\"><Exec><Command>\"{command}\"</Command><Arguments>{arguments}</Arguments>\
         <WorkingDirectory>{folder}</WorkingDirectory></Exec></Actions></Task>"
    )
}

// Returns an elevated task's security descriptor, under which the user may only read and run it, never change it.
fn task_sddl(sid: &str) -> String {
    format!("D:(A;;GA;;;SY)(A;;GA;;;BA)(A;;GRGX;;;{sid})")
}

// Tells whether a path lies inside a folder, comparing without case and refusing a path that climbs out with "..".
fn inside(path: &Path, folder: &Path) -> bool {
    let climbs = path.components().any(|part| part == std::path::Component::ParentDir);
    let (path, folder) = (path.to_string_lossy().to_lowercase(), folder.to_string_lossy().to_lowercase());
    !climbs && !folder.is_empty() && path.starts_with(&format!("{}\\", folder.trim_end_matches('\\')))
}

// Tells whether only administrators can change this exe, in Program Files or a folder setup locked at a drive's top.
pub(crate) fn exe_protected(exe: &Path) -> bool {
    host::program_files().is_some_and(|folder| inside(exe, &folder))
        || exe.parent().is_some_and(super::fs_util::locked_home)
}

// Tells whether the program a task starts is this exe, the way the task records it.
fn same_exe(recorded: &str, exe: &Path) -> bool {
    recorded.trim().trim_matches('"').to_lowercase() == exe.to_string_lossy().to_lowercase()
}

// Runs a job against the \Peebify task folder, starting COM on this thread for it and making the folder when asked.
fn in_task_folder<T>(
    make: bool,
    job: impl FnOnce(&ITaskFolder) -> windows::core::Result<T>,
) -> windows::core::Result<T> {
    let joined = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
    let done = (|| {
        let service: ITaskService = unsafe { CoCreateInstance(&TaskScheduler, None, CLSCTX_INPROC_SERVER) }?;
        let none = VARIANT::default();
        unsafe { service.Connect(&none, &none, &none, &none) }?;
        let folder = match unsafe { service.GetFolder(&BSTR::from(TASK_FOLDER)) } {
            Ok(folder) => folder,
            Err(_) if make => {
                let root = unsafe { service.GetFolder(&BSTR::from(r"\")) }?;
                unsafe { root.CreateFolder(&BSTR::from(TASK_FOLDER), &VARIANT::from(FOLDER_SDDL)) }?
            }
            Err(e) => return Err(e),
        };
        job(&folder)
    })();
    if joined {
        unsafe { CoUninitialize() };
    }
    done
}

// Writes or rewrites one of the user's tasks for this exe, elevated or not.
fn register(task: Task, exe: &Path, sid: &str, elevated: bool) -> Result<(), String> {
    if !plain_sid(sid) {
        return Err(format!("{sid} is not a user Windows names that way"));
    }
    in_task_folder(true, |folder| {
        let none = VARIANT::default();
        let sddl = if elevated { VARIANT::from(task_sddl(sid).as_str()) } else { VARIANT::default() };
        let xml = BSTR::from(task_xml(task, exe, sid, elevated));
        let flags = TASK_CREATE_OR_UPDATE.0;
        let name = BSTR::from(task.name(sid));
        unsafe { folder.RegisterTask(&name, &xml, flags, &none, &none, TASK_LOGON_INTERACTIVE_TOKEN, &sddl) }.map(drop)
    })
    .map_err(|e| e.message())
}

// Deletes one of the user's tasks, counting a task or folder that is not there as done.
fn remove(task: Task, sid: &str) -> Result<(), String> {
    let deleted = in_task_folder(false, |folder| unsafe { folder.DeleteTask(&BSTR::from(task.name(sid)), 0) });
    match deleted {
        Err(e) if e.code() != FILE_NOT_FOUND && e.code() != PATH_NOT_FOUND => Err(e.message()),
        _ => Ok(()),
    }
}

// Writes the sign-in task while Start with Windows is on, elevated when this exe is protected, or removes it.
fn set_startup_task(enable: bool) -> Result<(), String> {
    let (Some(sid), Ok(exe)) = (session_sid(), std::env::current_exe()) else {
        return Err("the Windows user or the launcher's own path is unknown".to_string());
    };
    if !enable {
        return remove(Task::Startup, sid).map_err(|e| format!("could not remove the Windows sign in task: {e}"));
    }
    register(Task::Startup, &exe, sid, is_elevated() && exe_protected(&exe))
        .map_err(|e| format!("could not write the Windows sign in task: {e}"))
}

// Adds or removes the launcher from Windows sign in, leaving it alone in a dev build.
pub async fn manage_windows_startup(enable: bool) -> Result<(), String> {
    if cfg!(debug_assertions) {
        log::info!("[startup] A dev build leaves the Windows sign in task alone.");
        return Ok(());
    }
    host::spawn_blocking(move || set_startup_task(enable)).await.map_err(|e| e.to_string())?
}

// Creates or repairs the user's tasks at an elevated start and removes the Run entry they replace.
pub fn repair_tasks(app: &App) {
    if cfg!(debug_assertions) || !is_elevated() {
        return;
    }
    drop_run_value();
    let on_boot = app.backend().config.get("behavior.startOnBoot") == Value::Bool(true);
    let (Some(sid), Ok(exe)) = (session_sid(), std::env::current_exe()) else {
        log::warn!("[startup] The Windows user or the launcher's own path is unknown, so its tasks were not checked.");
        return;
    };
    if !exe_protected(&exe) {
        log::warn!(
            "[startup] Others can change {}, so no task starts it as administrator and each start asks Windows.",
            exe.display()
        );
        let started = in_task_folder(false, |folder| main_task(folder, sid).map(|(_, path)| path));
        if started.is_ok_and(|path| same_exe(&path, &exe)) {
            if let Err(e) = remove(Task::Main, sid) {
                log::warn!("[startup] The task that starts Peebify as administrator could not be removed: {e}");
            }
        }
    } else if session_user().is_some_and(|user| !user.own) {
        log::info!("[startup] The administrator is not the signed-in user, so each start asks Windows.");
    } else {
        match register(Task::Main, &exe, sid, true) {
            Ok(()) => log::info!("[startup] The task that starts Peebify as administrator is in place."),
            Err(e) => log::warn!("[startup] The task that starts Peebify as administrator could not be written: {e}"),
        }
    }
    if let Err(e) = set_startup_task(on_boot) {
        log::warn!("[startup] {e}");
    }
}

// ------------ Transfer Performance ------------
// How many threads verify files. While a transfer or a shader compile runs it asks Windows not to throttle us or put
// the PC to sleep (the screen may still turn off), and after the PC wakes up it rechecks the network.

// Returns how many threads verify files, half the cores kept between four and eight.
pub fn validation_workers() -> usize {
    (peebify_transfer::cores() / 2).clamp(4, 8)
}

static TRANSFERS_ACTIVE: AtomicUsize = AtomicUsize::new(0);
static TRANSFERS_IDLE: AtomicUsize = AtomicUsize::new(0);
static COMPILES_ACTIVE: AtomicUsize = AtomicUsize::new(0);
static COMPILE_HELD: AtomicBool = AtomicBool::new(false);
static GAME_PLAYING: AtomicBool = AtomicBool::new(false);
static HOLDING_AWAKE: Mutex<bool> = Mutex::new(false);

const IDLE_PAUSED: u8 = 1;
const IDLE_OFFLINE: u8 = 2;

// ------------ Metered Connection ------------
// Windows marks a connection metered for a phone hotspot or a capped plan; downloads that start on their own skip it.

// Tells whether Windows reports the internet connection as metered, roaming or over its data limit.
pub fn connection_metered() -> bool {
    use windows::Networking::Connectivity::{NetworkCostType, NetworkInformation};
    use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};

    let joined = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
    let read = || -> windows::core::Result<bool> {
        let cost = NetworkInformation::GetInternetConnectionProfile()?.GetConnectionCost()?;
        let capped = matches!(cost.NetworkCostType()?, NetworkCostType::Fixed | NetworkCostType::Variable);
        Ok(capped || cost.Roaming()? || cost.OverDataLimit()?)
    };
    let metered = read().unwrap_or(false);
    if joined {
        unsafe { CoUninitialize() };
    }
    metered
}

// ------------ Power Throttling ------------
// A moving transfer or shader compile asks Windows not to throttle the launcher, unless a game plays or the PC is on
// battery. Otherwise Windows decides, and a hidden, minimized or resting launcher with no job runs in efficiency mode.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Throttle {
    FullSpeed,
    Windows,
    Efficient,
}

static THROTTLE: Mutex<Option<Throttle>> = Mutex::new(None);

// Picks the power throttling mode from whether a job moves, the window is in the background and jobs should stay calm.
fn throttle_for(jobs: bool, backgrounded: bool, calm: bool) -> Throttle {
    match (jobs, backgrounded) {
        (true, _) if !calm => Throttle::FullSpeed,
        (true, _) | (false, false) => Throttle::Windows,
        (false, true) => Throttle::Efficient,
    }
}

// Tells whether any job moves, given the transfers, how many of them idle, the compiles and whether those are held.
fn moving(transfers: usize, idle: usize, compiles: usize, held: bool) -> bool {
    transfers > idle || (compiles > 0 && !held)
}

// Tells whether a transfer or a shader compile moves right now.
fn jobs_moving() -> bool {
    moving(
        TRANSFERS_ACTIVE.load(Ordering::SeqCst),
        TRANSFERS_IDLE.load(Ordering::SeqCst),
        COMPILES_ACTIVE.load(Ordering::SeqCst),
        COMPILE_HELD.load(Ordering::SeqCst),
    )
}

// Asks Windows for the given power throttling mode and tells whether it agreed.
fn apply_throttle(throttle: Throttle) -> bool {
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, ProcessPowerThrottling, SetProcessInformation, PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        PROCESS_POWER_THROTTLING_EXECUTION_SPEED, PROCESS_POWER_THROTTLING_STATE,
    };

    let (control, state) = match throttle {
        Throttle::FullSpeed => (PROCESS_POWER_THROTTLING_EXECUTION_SPEED, 0),
        Throttle::Windows => (0, 0),
        Throttle::Efficient => (PROCESS_POWER_THROTTLING_EXECUTION_SPEED, PROCESS_POWER_THROTTLING_EXECUTION_SPEED),
    };
    let state = PROCESS_POWER_THROTTLING_STATE {
        Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: control,
        StateMask: state,
    };
    let ok = unsafe {
        SetProcessInformation(
            GetCurrentProcess(),
            ProcessPowerThrottling,
            std::ptr::addr_of!(state).cast(),
            std::mem::size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
        )
    };
    if ok == 0 {
        log::warn!(
            "[perf] Could not set processor power throttling to {throttle:?} ({}).",
            std::io::Error::last_os_error()
        );
    }
    ok != 0
}

// Applies the power throttling mode that fits now, skipping the call when it is already set.
pub fn refresh_throttle() {
    let mut applied = THROTTLE.lock();
    let calm = GAME_PLAYING.load(Ordering::SeqCst) || super::process::on_battery();
    let want = throttle_for(jobs_moving(), super::window::is_backgrounded(), calm);
    if *applied == Some(want) {
        return;
    }
    if apply_throttle(want) {
        log::debug!("[perf] Processor power throttling: {want:?}.");
        *applied = Some(want);
    }
}

// Updates throttling and progress pacing when the window goes to or leaves the background.
pub fn window_backgrounded(backgrounded: bool) {
    peebify_transfer::progress::set_background(backgrounded);
    refresh_throttle();
}

// Notes whether a game plays, so transfers and the processor mode make room for it.
pub fn game_playing(playing: bool) {
    GAME_PLAYING.store(playing, Ordering::SeqCst);
    super::http::shared_transfer().set_playing(playing);
    refresh_throttle();
}

// Returns the channel to the thread that holds or releases the system sleep request.
fn awake_channel() -> &'static std::sync::mpsc::Sender<bool> {
    use std::sync::mpsc;
    use std::sync::OnceLock;
    use windows_sys::Win32::System::Power::{SetThreadExecutionState, ES_CONTINUOUS, ES_SYSTEM_REQUIRED};

    static TX: OnceLock<mpsc::Sender<bool>> = OnceLock::new();
    TX.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<bool>();
        std::thread::Builder::new()
            .name("peebify-power".into())
            .spawn(move || {
                while let Ok(keep_awake) = rx.recv() {
                    let flags = if keep_awake { ES_CONTINUOUS | ES_SYSTEM_REQUIRED } else { ES_CONTINUOUS };
                    if unsafe { SetThreadExecutionState(flags) } == 0 {
                        log::warn!("[perf] Could not update the system sleep request.");
                    }
                }
            })
            .expect("the power thread cannot fail to spawn");
        tx
    })
}

// Asks the power thread to hold or release the system sleep request.
fn set_awake(keep_awake: bool) {
    let _ = awake_channel().send(keep_awake);
}

// Returns how many transfers are running.
pub fn transfers_active() -> usize {
    TRANSFERS_ACTIVE.load(Ordering::SeqCst)
}

// Holds the PC awake while a transfer or a compile moves, telling whether the request changed.
fn refresh_awake() -> bool {
    let mut holding = HOLDING_AWAKE.lock();
    let want = jobs_moving();
    if want == *holding {
        return false;
    }
    *holding = want;
    set_awake(want);
    true
}

// Tells whether setting an idle reason makes a transfer idle, busy again or changes nothing.
fn idle_change(before: u8, reason: u8, on: bool) -> Option<bool> {
    let after = if on { before | reason } else { before & !reason };
    match (before != 0, after != 0) {
        (false, true) => Some(true),
        (true, false) => Some(false),
        _ => None,
    }
}

pub struct TransferGuard {
    idle: AtomicU8,
}

impl TransferGuard {
    // Counts a transfer as running, holding the PC awake and unthrottled.
    pub fn acquire() -> Self {
        if TRANSFERS_ACTIVE.fetch_add(1, Ordering::SeqCst) == 0 {
            log::info!("[perf] Transfer started — holding the system awake and unthrottled.");
        }
        refresh_awake();
        refresh_throttle();
        Self { idle: AtomicU8::new(0) }
    }

    // Marks the transfer paused or moving, so a pause lets the PC sleep.
    pub fn set_paused(&self, paused: bool) {
        self.set_idle_reason(IDLE_PAUSED, paused);
    }

    // Marks the transfer waiting for the network or online again, so waiting lets the PC sleep.
    pub fn set_offline(&self, offline: bool) {
        self.set_idle_reason(IDLE_OFFLINE, offline);
    }

    // Sets or clears one idle reason and updates the sleep request and throttling when the transfer's idle state flips.
    fn set_idle_reason(&self, reason: u8, on: bool) {
        let before = if on {
            self.idle.fetch_or(reason, Ordering::SeqCst)
        } else {
            self.idle.fetch_and(!reason, Ordering::SeqCst)
        };
        match idle_change(before, reason, on) {
            Some(true) => {
                TRANSFERS_IDLE.fetch_add(1, Ordering::SeqCst);
                if refresh_awake() {
                    log::info!("[perf] Transfer paused or waiting for the network, released the sleep request.");
                }
            }
            Some(false) => {
                TRANSFERS_IDLE.fetch_sub(1, Ordering::SeqCst);
                if refresh_awake() {
                    log::info!("[perf] Transfer moving again, holding the system awake.");
                }
            }
            None => return,
        }
        refresh_throttle();
    }
}

impl Drop for TransferGuard {
    // Stops counting the transfer and releases the sleep request and throttling when it was the last job.
    fn drop(&mut self) {
        if *self.idle.get_mut() != 0 {
            TRANSFERS_IDLE.fetch_sub(1, Ordering::SeqCst);
        }
        if TRANSFERS_ACTIVE.fetch_sub(1, Ordering::SeqCst) == 1 {
            log::info!("[perf] Transfers finished — released the system sleep request.");
        }
        refresh_awake();
        refresh_throttle();
    }
}

// Notes the running shader compile as held or moving again, so a held one lets the PC sleep.
pub fn compile_held(held: bool) {
    COMPILE_HELD.store(held, Ordering::SeqCst);
    if refresh_awake() {
        let request = if held { "released the" } else { "holding a" };
        log::info!("[perf] Shader compile {}, {request} sleep request.", if held { "held" } else { "moving again" });
    }
    refresh_throttle();
}

pub struct CompileGuard;

impl CompileGuard {
    // Counts a shader compile as running, holding the PC awake and unthrottled.
    pub fn acquire() -> Self {
        COMPILE_HELD.store(false, Ordering::SeqCst);
        COMPILES_ACTIVE.fetch_add(1, Ordering::SeqCst);
        if refresh_awake() {
            log::info!("[perf] Shader compile started — holding the system awake.");
        }
        refresh_throttle();
        Self
    }
}

impl Drop for CompileGuard {
    // Stops counting the shader compile and releases the sleep request when no job is left.
    fn drop(&mut self) {
        COMPILES_ACTIVE.fetch_sub(1, Ordering::SeqCst);
        if refresh_awake() {
            log::info!("[perf] Shader compile ended — released the system sleep request.");
        }
        refresh_throttle();
    }
}

static SUSPENDED_AT_MS: AtomicI64 = AtomicI64::new(0);
static REGISTER: Once = Once::new();

// Returns the log line for the PC suspending, with the number of running transfers.
fn suspend_message(transfers_active: usize) -> String {
    format!("[power] System suspending (transfers active: {transfers_active}).")
}

// Returns the log line for the PC resuming, with whole seconds asleep when the suspend was seen.
fn resume_message(suspended_at_ms: i64, now_ms: i64) -> String {
    if suspended_at_ms <= 0 {
        return "[power] System resumed.".to_string();
    }
    let secs = (now_ms - suspended_at_ms).max(0) / 1000;
    format!("[power] Resumed after {secs}s.")
}

// Logs suspend and resume, and asks the network monitor to recheck after a resume.
unsafe extern "system" fn on_power_event(
    _context: *const core::ffi::c_void,
    kind: u32,
    _setting: *const core::ffi::c_void,
) -> u32 {
    match kind {
        PBT_APMSUSPEND => {
            SUSPENDED_AT_MS.store(now_ms(), Ordering::SeqCst);
            log::info!("{}", suspend_message(transfers_active()));
        }
        PBT_APMRESUMEAUTOMATIC => {
            let suspended_at = SUSPENDED_AT_MS.swap(0, Ordering::SeqCst);
            log::info!("{}", resume_message(suspended_at, now_ms()));
            super::http::recheck_after_resume();
        }
        _ => {}
    }
    0
}

// Subscribes to Windows suspend and resume notifications once.
pub fn watch_suspend_resume() {
    REGISTER.call_once(|| {
        let params: &'static DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS =
            Box::leak(Box::new(DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS {
                Callback: Some(on_power_event),
                Context: std::ptr::null_mut(),
            }));
        let mut handle: *mut core::ffi::c_void = std::ptr::null_mut();
        let status = unsafe {
            PowerRegisterSuspendResumeNotification(
                DEVICE_NOTIFY_CALLBACK,
                (params as *const DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS).cast_mut().cast(),
                &mut handle,
            )
        };
        if status != 0 {
            log::warn!(
                "[power] Could not subscribe to suspend and resume notifications ({}).",
                std::io::Error::from_raw_os_error(status as i32)
            );
        }
    });
}

// ------------ Elevation ------------
// Whether the launcher runs as administrator, and whose desktop it serves: the user of the shell's Explorer, who is
// not the elevated user when a standard account typed an administrator's password. Their registry hive follows.

pub(crate) struct SessionUser {
    pub(crate) sid: String,
    pub(crate) own: bool,
    token: Option<OwnedHandle>,
}

impl SessionUser {
    // Returns the shell's token to act for this user with, or nothing when the launcher's own token stands for them.
    pub(crate) fn token(&self) -> Option<std::os::windows::io::RawHandle> {
        self.token.as_ref().filter(|_| !self.own).map(AsRawHandle::as_raw_handle)
    }

    // Returns the shell's token even for the launcher's own user, as it carries their normal, unelevated rights.
    pub(crate) fn desktop_token(&self) -> Option<std::os::windows::io::RawHandle> {
        self.token.as_ref().map(AsRawHandle::as_raw_handle)
    }
}

struct Session {
    user: Option<SessionUser>,
    note: Option<&'static str>,
}

static SESSION: OnceLock<Session> = OnceLock::new();

// Tells whether the launcher runs as administrator, worked out once.
pub(crate) fn is_elevated() -> bool {
    static ELEVATED: OnceLock<bool> = OnceLock::new();
    *ELEVATED.get_or_init(peebify_helpers::common::process::is_elevated)
}

// Returns the user whose desktop the launcher serves, worked out once and without logging, so the logger may ask.
pub(crate) fn session_user() -> Option<&'static SessionUser> {
    SESSION.get_or_init(read_session).user.as_ref()
}

// Returns the SID of the user whose desktop the launcher serves: the shell's user when elevated.
pub(crate) fn session_sid() -> Option<&'static str> {
    session_user().map(|user| user.sid.as_str())
}

// Logs whose desktop the launcher serves and anything that went wrong working it out.
pub(crate) fn log_session_user() {
    let session = SESSION.get_or_init(read_session);
    if let Some(note) = session.note {
        log::warn!("[elevation] {note}");
    }
    match &session.user {
        Some(user) if user.own => log::info!("[elevation] The launcher serves its own Windows user."),
        Some(user) => log::info!("[elevation] The launcher serves the desktop's user {}, not its own.", user.sid),
        None => log::warn!("[elevation] The launcher's Windows user could not be read."),
    }
}

// Works out the session user: the launcher's own when not elevated, else the shell's, with a note when it falls back.
fn read_session() -> Session {
    let own_sid = peebify_helpers::common::process::user_sid();
    let own =
        |sid: Option<String>, note| Session { user: sid.map(|sid| SessionUser { sid, own: true, token: None }), note };
    if !is_elevated() {
        return own(own_sid, None);
    }
    let Some(shell) = shell_token(TOKEN_ACCESS).or_else(|| shell_token(windows_sys::Win32::Security::TOKEN_QUERY))
    else {
        return own(own_sid, Some("The desktop shell's user could not be read, so the launcher's own user stands in."));
    };
    let Some(sid) = peebify_helpers::common::process::token_sid(shell.as_raw_handle()).filter(|sid| plain_sid(sid))
    else {
        return own(own_sid, Some("The desktop shell's user could not be read, so the launcher's own user stands in."));
    };
    let same = own_sid.as_deref() == Some(sid.as_str());
    let token = primary_copy(&shell);
    let note = (!same && token.is_none())
        .then_some("The desktop user's token could not be copied, so their folders are looked up as the launcher's.");
    Session { user: Some(SessionUser { sid, own: same, token }), note }
}

const TOKEN_ACCESS: u32 = windows_sys::Win32::Security::TOKEN_QUERY
    | windows_sys::Win32::Security::TOKEN_DUPLICATE
    | windows_sys::Win32::Security::TOKEN_IMPERSONATE;

// Opens the desktop shell's process with the access asked, or nothing when no shell runs or it is refused.
pub(crate) fn shell_process(access: u32) -> Option<OwnedHandle> {
    use windows_sys::Win32::System::Threading::OpenProcess;
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetShellWindow, GetWindowThreadProcessId};

    let shell = unsafe { GetShellWindow() };
    if shell.is_null() {
        return None;
    }
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(shell, &mut pid) };
    let process = unsafe { OpenProcess(access, 0, pid) };
    if pid == 0 || process.is_null() {
        return None;
    }
    Some(unsafe { OwnedHandle::from_raw_handle(process) })
}

// Opens the desktop shell's process token with the access asked, or nothing when no shell runs or it is refused.
fn shell_token(access: u32) -> Option<OwnedHandle> {
    use windows_sys::Win32::System::Threading::{OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION};

    let process = shell_process(PROCESS_QUERY_LIMITED_INFORMATION)?;
    let mut token = std::ptr::null_mut();
    let opened = unsafe { OpenProcessToken(process.as_raw_handle(), access, &mut token) };
    (opened != 0).then(|| unsafe { OwnedHandle::from_raw_handle(token) })
}

// Copies the shell's token into a primary token the launcher keeps, or nothing when Windows refuses.
fn primary_copy(shell: &OwnedHandle) -> Option<OwnedHandle> {
    use windows_sys::Win32::Security::{DuplicateTokenEx, SecurityImpersonation, TokenPrimary, TOKEN_ASSIGN_PRIMARY};

    let mut copy = std::ptr::null_mut();
    let access = TOKEN_ACCESS | TOKEN_ASSIGN_PRIMARY;
    let (source, level) = (shell.as_raw_handle(), SecurityImpersonation);
    let made = unsafe { DuplicateTokenEx(source, access, std::ptr::null(), level, TokenPrimary, &mut copy) };
    (made != 0).then(|| unsafe { OwnedHandle::from_raw_handle(copy) })
}

// Returns the session user's registry root: HKEY_CURRENT_USER when that is the launcher's own user, else HKEY_USERS.
pub(crate) fn user_registry() -> std::io::Result<winreg::RegKey> {
    user_hive("", "")
}

// Returns the session user's Software\Classes, which for another user lives in its own HKEY_USERS key.
pub(crate) fn user_classes() -> std::io::Result<winreg::RegKey> {
    user_hive("_Classes", r"Software\Classes")
}

// Opens the session user's hive under HKEY_USERS with a suffix, or this process's own HKEY_CURRENT_USER key.
fn user_hive(suffix: &str, own_path: &str) -> std::io::Result<winreg::RegKey> {
    use winreg::enums::{HKEY_CURRENT_USER, HKEY_USERS, KEY_READ, KEY_WRITE};
    use winreg::RegKey;

    let (root, path) = match session_user() {
        Some(user) if !user.own => (RegKey::predef(HKEY_USERS), format!("{}{suffix}", user.sid)),
        _ if own_path.is_empty() => return Ok(RegKey::predef(HKEY_CURRENT_USER)),
        _ => (RegKey::predef(HKEY_CURRENT_USER), own_path.to_string()),
    };
    root.open_subkey_with_flags(&path, KEY_READ | KEY_WRITE).or_else(|_| root.open_subkey_with_flags(&path, KEY_READ))
}

// Runs a job on this thread with the desktop user's normal rights, or not at all when their token can't be borrowed.
pub(crate) fn as_desktop_user<T>(job: impl FnOnce() -> T) -> Option<T> {
    use windows_sys::Win32::Security::{ImpersonateLoggedOnUser, RevertToSelf};
    if !is_elevated() || borrowing_rights() {
        return Some(job());
    }
    let token = session_user()?.desktop_token()?;
    if unsafe { ImpersonateLoggedOnUser(token) } == 0 {
        log::warn!("[elevation] Could not act as the desktop user: {}", std::io::Error::last_os_error());
        return None;
    }
    let done = job();
    if unsafe { RevertToSelf() } == 0 {
        stop_borrowing();
    }
    Some(done)
}

// Tells whether this thread already acts as someone else, so a nested borrow neither repeats nor ends it early.
fn borrowing_rights() -> bool {
    use windows_sys::Win32::Security::TOKEN_QUERY;
    use windows_sys::Win32::System::Threading::{GetCurrentThread, OpenThreadToken};
    let mut token = std::ptr::null_mut();
    if unsafe { OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, 1, &mut token) } == 0 {
        return false;
    }
    drop(unsafe { OwnedHandle::from_raw_handle(token) });
    true
}

// Drops this thread's borrowed rights another way after RevertToSelf failed, ending the launcher when that fails too.
fn stop_borrowing() {
    use windows_sys::Win32::System::Threading::SetThreadToken;
    let error = std::io::Error::last_os_error();
    if unsafe { SetThreadToken(std::ptr::null(), std::ptr::null_mut()) } != 0 {
        log::error!("[elevation] Stopping acting as the desktop user failed ({error}), and a second way worked.");
        return;
    }
    log::error!("[elevation] A thread could not stop acting as the desktop user ({error}), so the launcher ends.");
    super::logger::flush();
    std::process::exit(1);
}

// ------------ Single Instance ------------
// Keeps one copy of the launcher running: the three names, the claim, the sender and receiver of a second start
// with both payload formats, and the release.

pub(crate) const QUIT_FOR_UPDATE_FLAG: &str = "--quit-for-update";
pub(crate) const LAUNCH_FLAG: &str = "--launch";

const BAR_PAYLOAD: usize = 1542;
const NUL_PAYLOAD: usize = 1543;
const FIND_TRIES: u32 = 40;
const FIND_EVERY: Duration = Duration::from_millis(25);
const FORWARD_WAIT: Duration = Duration::from_secs(10);

pub(crate) enum Claim {
    First,
    Second,
}

struct Names {
    mutex: String,
    class: String,
    window: String,
}

struct Held(isize);

static HELD: parking_lot::Mutex<Option<Held>> = parking_lot::Mutex::new(None);

// Claims the single-instance mutex and tells whether this copy is the first or a second start.
pub(crate) fn claim() -> Claim {
    match claim_as(&names(instance_id())) {
        Some(held) => {
            *HELD.lock() = Some(held);
            Claim::First
        }
        None => Claim::Second,
    }
}

// Lets go of the single-instance claim so a new copy can start as the first.
pub(crate) fn release() {
    HELD.lock().take();
}

// Returns the app identifier with the desktop user's SID, which an elevated and a normal copy on one desktop share.
fn instance_id() -> &'static str {
    static ID: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    ID.get_or_init(|| match session_sid() {
        Some(sid) => format!("{IDENTIFIER}-{sid}"),
        None => {
            log::warn!("The user's SID could not be read, so the single-instance names carry none.");
            IDENTIFIER.to_string()
        }
    })
}

// Builds the mutex, window class and window names from an app identifier.
fn names(identifier: &str) -> Names {
    Names {
        mutex: format!("{identifier}-sim"),
        class: format!("{identifier}-sic"),
        window: format!("{identifier}-siw"),
    }
}

// Creates the named mutex, or None when another copy already holds it.
fn claim_as(names: &Names) -> Option<Held> {
    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS};
    use windows_sys::Win32::System::Threading::CreateMutexW;

    let name = peebify_helpers::common::wide(&names.mutex);
    let handle = unsafe { CreateMutexW(std::ptr::null(), 1, name.as_ptr()) };
    let error = unsafe { GetLastError() };
    if error == ERROR_ALREADY_EXISTS {
        if !handle.is_null() {
            unsafe { CloseHandle(handle) };
        }
        return None;
    }
    // A copy run as administrator owns the mutex with a DACL a normal copy may not open.
    if handle.is_null() && error == ERROR_ACCESS_DENIED {
        log::info!("The single-instance mutex is held by a copy this one may not open, so this start is a second one.");
        return None;
    }
    if handle.is_null() {
        log::warn!("The single-instance mutex could not be made (error {error}), so this copy starts as the first.");
    }
    Some(Held(handle as isize))
}

impl Drop for Held {
    // Closes the single-instance mutex handle.
    fn drop(&mut self) {
        if self.0 != 0 {
            unsafe { windows_sys::Win32::Foundation::CloseHandle(self.0 as _) };
        }
    }
}

// ------------ The Sender ------------
// What a second start does: it finds the first copy's window and hands over its folder and arguments in the one
// payload every receiver reads, then leaves.

// Hands this start's folder and arguments to the running copy, logging when it cannot be reached.
pub(crate) fn forward() {
    match forward_within(FIND_TRIES, FIND_EVERY) {
        Sent::Delivered => {}
        Sent::NotFound => log::warn!("A launcher is already running, but its single-instance window was not found."),
        Sent::TimedOut => log::warn!(
            "A launcher is already running, but it did not take this start's arguments within {} s.",
            FORWARD_WAIT.as_secs()
        ),
    }
}

// Sends this start's folder and arguments to the running copy, looking for its window as many times as asked.
fn forward_within(tries: u32, every: Duration) -> Sent {
    let cwd = std::env::current_dir().unwrap_or_default().to_string_lossy().into_owned();
    let args: Vec<String> = std::env::args_os().map(|arg| arg.to_string_lossy().into_owned()).collect();
    forward_to(&names(instance_id()), &cwd, &args, tries, every)
}

// Sends the folder and arguments to the running copy's hidden window and reports how it went.
fn forward_to(names: &Names, cwd: &str, args: &[String], tries: u32, every: Duration) -> Sent {
    let payload = encode(cwd, args);
    window::send_data(&names.class, &names.window, BAR_PAYLOAD, &payload, tries, every, FORWARD_WAIT)
}

// Builds the bar-separated payload with one closing NUL that every receiver reads.
fn encode(cwd: &str, args: &[String]) -> Vec<u8> {
    format!("{cwd}|{}\0", args.join("|")).into_bytes()
}

// ------------ Elevated Start ------------
// A first start without administrator rights hands itself on: through the user's task, which needs no prompt, and
// then its request once the task's copy listens, or else through Windows' prompt. A declined prompt starts nothing.

pub(crate) const ASKED_FLAG: &str = "--elevation-asked";
const TASK_FIND_TRIES: u32 = 300;
const TASK_FIND_EVERY: Duration = Duration::from_millis(100);

#[derive(Debug, PartialEq, Eq)]
enum Route {
    Here,
    Task,
    Prompt,
}

// Picks how a first start goes on: here when elevated or already asked, by the prompt after a task, else by the task.
fn route(elevated: bool, args: &[String]) -> Route {
    let has = |flag: &str| args.iter().any(|arg| arg == flag);
    if elevated || has(ASKED_FLAG) {
        Route::Here
    } else if has(FROM_TASK_FLAG) {
        Route::Prompt
    } else {
        Route::Task
    }
}

// Hands a first start that is not elevated to an elevated copy, telling whether this copy should now exit.
pub(crate) fn hand_to_elevated() -> bool {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let route = route(is_elevated(), &args);
    if route == Route::Here {
        if !is_elevated() {
            log::warn!("[elevation] Windows started this copy unelevated after asking, so it runs as it is.");
        }
        return false;
    }
    release();
    if route == Route::Task && start_by_task() {
        let sent = forward_within(TASK_FIND_TRIES, TASK_FIND_EVERY);
        if sent != Sent::Delivered {
            log::warn!("[elevation] The copy the task started did not take this start ({sent:?}).");
        }
        return true;
    }
    ask_windows(args)
}

// Returns the user's main task with the program it starts.
fn main_task(folder: &ITaskFolder, sid: &str) -> windows::core::Result<(IRegisteredTask, String)> {
    let task = unsafe { folder.GetTask(&BSTR::from(Task::Main.name(sid))) }?;
    let action = unsafe { task.Definition()?.Actions()?.get_Item(1)? }.cast::<IExecAction>()?;
    let mut path = BSTR::new();
    unsafe { action.Path(&mut path) }?;
    Ok((task, path.to_string()))
}

// Runs the user's task when it starts this exe, telling whether it ran.
fn start_by_task() -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{AllowSetForegroundWindow, ASFW_ANY};

    let (Some(sid), Ok(exe)) = (session_sid(), std::env::current_exe()) else {
        return false;
    };
    let ran = in_task_folder(false, |folder| {
        let (task, path) = main_task(folder, sid)?;
        if !same_exe(&path, &exe) {
            log::info!("[elevation] The task starts {path}, not this exe, so Windows is asked instead.");
            return Ok(false);
        }
        // The task's copy starts in the background, so this start passes on its right to take the foreground.
        unsafe { AllowSetForegroundWindow(ASFW_ANY) };
        unsafe { task.Run(&VARIANT::default()) }.map(|_| true)
    });
    ran.unwrap_or_else(|e| {
        log::info!("[elevation] The user's task did not run ({}), so Windows is asked instead.", e.message());
        false
    })
}

// Asks Windows to start this exe as administrator with this start's arguments, telling whether this copy should exit.
fn ask_windows(mut args: Vec<String>) -> bool {
    use windows_sys::Win32::Foundation::ERROR_CANCELLED;

    let Ok(exe) = std::env::current_exe() else {
        return run_here();
    };
    let folder = std::env::current_dir().ok().or_else(|| exe.parent().map(Path::to_path_buf)).unwrap_or_default();
    args.push(ASKED_FLAG.to_string());
    match super::process::start_elevated(&exe, &args, &folder) {
        Ok(()) => {
            log::info!("[elevation] Windows was asked to start the launcher as administrator.");
            true
        }
        Err(ERROR_CANCELLED) => {
            log::info!("[elevation] The administrator prompt was declined, so the launcher does not start.");
            true
        }
        Err(code) => {
            log::warn!("[elevation] Windows could not start the launcher as administrator (error {code}).");
            run_here()
        }
    }
}

// Claims the single copy again to run without administrator rights, handing over to a copy that got there first.
fn run_here() -> bool {
    match claim() {
        Claim::First => false,
        Claim::Second => {
            forward();
            true
        }
    }
}

// ------------ The Receiver ------------
// What the first copy does with a second start: it reads either payload format, then quits for setup or shows the
// window. A start that comes before the backend is built is kept (a quit outranks a show) and served once it is.

#[derive(Clone, Debug, PartialEq, Eq)]
enum Request {
    Quit,
    Show,
    Launch(String),
    Open(String, Option<String>),
}

// Opens the hidden window that receives second starts, logging when it cannot be made.
pub(crate) fn listen(ui: &mut Ui, host: App) {
    if !listen_as(ui, &names(instance_id()), move |args| second_start(&host, &args)) {
        log::error!("The single-instance window could not be made, so a second start will not reach this launcher.");
    }
}

// Opens the hidden window under the given names and passes each decoded argument list on.
fn listen_as(ui: &mut Ui, names: &Names, received: impl Fn(Vec<String>) + 'static) -> bool {
    window::listen(ui, &names.class, &names.window, move |kind, bytes| {
        if let Some(args) = decode(kind, bytes) {
            received(args);
        }
    })
}

// Reads the arguments from a bar or NUL separated payload, or None for an unknown kind.
fn decode(kind: usize, bytes: &[u8]) -> Option<Vec<String>> {
    let (bytes, separator) = match kind {
        NUL_PAYLOAD => (bytes, '\0'),
        BAR_PAYLOAD => (bytes.split(|byte| *byte == 0).next().unwrap_or_default(), '|'),
        _ => return None,
    };
    let text = String::from_utf8_lossy(bytes);
    Some(text.split(separator).skip(1).map(str::to_string).collect())
}

// Tells whether a second start asks the launcher to quit for an update, start a game or show itself.
fn request(args: &[String]) -> Request {
    if args.iter().any(|arg| arg == QUIT_FOR_UPDATE_FLAG) {
        Request::Quit
    } else if let Some(game_id) = launch_target(args) {
        Request::Launch(game_id)
    } else if let Some((page, game)) = open_target(args) {
        Request::Open(page, game)
    } else {
        Request::Show
    }
}

// Returns the game a start asks for, from --launch <id> or a launch link, when it is a known game.
fn launch_target(args: &[String]) -> Option<String> {
    let link = format!("{}://launch/", LINK_SCHEME);
    let wanted = args.iter().enumerate().find_map(|(at, arg)| {
        if arg == LAUNCH_FLAG {
            return args.get(at + 1).map(|id| id.trim().to_lowercase());
        }
        let lowered = arg.trim().trim_matches('"').to_lowercase();
        lowered.strip_prefix(&link).map(|id| id.trim_end_matches('/').to_string())
    })?;
    crate::backend::library::game_profiles::is_known_game_id(&wanted).then_some(wanted)
}

const OPEN_PAGES: [&str; 7] = ["home", "playtime", "gallery", "mods", "settings", "downloads", "notifications"];

// Returns the page and game an open link asks for, when the page is one the launcher has.
fn open_target(args: &[String]) -> Option<(String, Option<String>)> {
    let link = format!("{LINK_SCHEME}://open/");
    let wanted = args.iter().find_map(|arg| {
        let lowered = arg.trim().trim_matches('"').to_lowercase();
        lowered.strip_prefix(&link).map(|rest| rest.trim_end_matches('/').to_string())
    })?;
    let (page, game) = wanted.split_once('/').map_or((wanted.as_str(), None), |(page, game)| (page, Some(game)));
    let game = game.filter(|game| crate::backend::library::game_profiles::is_known_game_id(game));
    OPEN_PAGES.contains(&page).then(|| (page.to_string(), game.map(str::to_string)))
}

static WANTED: Mutex<Option<Request>> = Mutex::new(None);

// Quits the launcher, shows its window or starts the asked-for game, as the second start asked.
fn act(host: &App, state: &BackendState, request: Request) {
    match request {
        Request::Quit => {
            log::info!("quit requested by setup");
            state.window.quit_app();
        }
        Request::Show => state.window.show_asked(),
        Request::Launch(game_id) => super::tray::launch_in_background(host, game_id, true),
        Request::Open(page, game) => {
            let _ = host.emit("open-view", json!({ "page": page, "gameId": game }));
            state.window.show_asked();
        }
    }
}

// Handles a second start's arguments as a quit or show request.
fn second_start(host: &App, args: &[String]) {
    serve(&WANTED, host, request(args), |state, request| act(host, state, request));
}

// Serves a second start that arrived before the backend was built.
pub(crate) fn serve_early_start(host: &App) {
    serve_kept(&WANTED, host, |state, request| act(host, state, request));
}

// Starts the game this start's own arguments ask for, if any.
pub(crate) fn launch_at_start(host: &App) {
    let args: Vec<String> = std::env::args().collect();
    if let Some(game_id) = launch_target(&args) {
        super::tray::launch_in_background(host, game_id, true);
    }
}

// Keeps a request for later, never letting a show replace a kept quit.
fn keep(kept: &mut Option<Request>, request: Request) {
    if *kept != Some(Request::Quit) {
        *kept = Some(request);
    }
}

// Acts on a request now, keeping it when the backend is not built and ignoring all but a quit while leaving.
fn serve(wanted: &Mutex<Option<Request>>, host: &App, request: Request, act: impl FnOnce(&BackendState, Request)) {
    let state = {
        let mut kept = wanted.lock();
        match host.try_backend() {
            Some(state) => state,
            None => {
                log::info!("A second start came before the backend was built; it is served once it is.");
                keep(&mut kept, request);
                return;
            }
        }
    };
    let leaving = host::exiting() || state.window.is_quitting();
    if request != Request::Quit && leaving {
        return;
    }
    act(state, request);
}

// Takes the kept request, if any, and serves it.
fn serve_kept(wanted: &Mutex<Option<Request>>, host: &App, act: impl FnOnce(&BackendState, Request)) {
    let kept = wanted.lock().take();
    if let Some(request) = kept {
        serve(wanted, host, request, act);
    }
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use std::ffi::CStr;
    use std::sync::{mpsc, Arc, Mutex};

    use crate::backend::system::config::LauncherConfig;
    use crate::backend::system::fs_util::TempDir;

    use super::*;

    // ------------ Windows Platform Tests ------------

    #[test]
    fn a_toast_escapes_its_texts_and_carries_its_link_and_button() {
        let toast = Toast::new("job-zzz", "Tom & \"Jerry\"", "<b>it's</b>")
            .opens(open_link("downloads", Some("zzz")))
            .button("Launch".to_string(), launch_link("zzz"));
        let xml = toast_xml(&toast, true);
        assert!(xml.contains("<text>Tom &amp; &quot;Jerry&quot;</text>"));
        assert!(xml.contains("<text>&lt;b&gt;it&apos;s&lt;/b&gt;</text>"));
        assert!(xml.starts_with("<toast duration=\"short\" launch=\"peebify://open/downloads/zzz\""));
        assert!(xml.contains("arguments=\"peebify://launch/zzz\" activationType=\"protocol\""));
        let plain = toast_xml(&Toast::new("a", "b", "c"), false);
        assert!(plain.contains("launch=\"peebify://open/home\" activationType=\"foreground\""));
        assert!(!plain.contains("<actions>"));
        assert_eq!(tag_of(&"x".repeat(100)).len(), 64);
    }

    #[test]
    fn a_held_toast_replaces_its_tag_and_many_become_one_summary() {
        let mut held = Vec::new();
        hold(&mut held, Toast::new("job-zzz", "ZZZ installing", ""));
        hold(&mut held, Toast::new("job-hsr", "HSR updated", ""));
        hold(&mut held, Toast::new("job-zzz", "ZZZ installed", ""));
        let titles: Vec<&str> = held.iter().map(|toast| toast.title.as_str()).collect();
        assert_eq!(titles, vec!["HSR updated", "ZZZ installed"]);
        for n in 0..30 {
            hold(&mut held, Toast::new(format!("t{n}"), format!("n{n}"), ""));
        }
        assert_eq!(held.len(), HELD_CAP);
        assert_eq!(held.last().map(|toast| toast.title.as_str()), Some("n29"));

        assert!(summary(Vec::new()).is_none());
        let one = summary(vec![Toast::new("job-zzz", "ZZZ installed", "body")]).unwrap();
        assert_eq!((one.tag.as_str(), one.body.as_str()), ("job-zzz", "body"));
        let many = summary(held).unwrap();
        assert_eq!(many.tag, "held");
        assert_eq!(many.open, "peebify://open/notifications");
        assert_eq!(many.body, "n29\nn28\nn27");
        assert!(many.title.contains("20"));
    }

    #[test]
    fn an_open_link_names_a_known_page_and_maybe_a_known_game() {
        let strings = |args: &[&str]| args.iter().map(|arg| arg.to_string()).collect::<Vec<_>>();
        let open = |page: &str, game: Option<&str>| Request::Open(page.to_string(), game.map(str::to_string));
        assert_eq!(request(&strings(&["peebify://open/downloads"])), open("downloads", None));
        assert_eq!(request(&strings(&["\"peebify://open/Downloads/ZZZ/\""])), open("downloads", Some("zzz")));
        assert_eq!(request(&strings(&["peebify://open/home/not-a-game"])), open("home", None));
        assert_eq!(request(&strings(&["peebify://open/notifications"])), open("notifications", None));
        assert_eq!(request(&strings(&["peebify://open/nowhere"])), Request::Show);
        assert_eq!(request(&strings(&[&open_link("gallery", None)])), open("gallery", None));
        assert_eq!(request(&strings(&[&launch_link("hsr")])), Request::Launch("hsr".to_string()));
    }

    #[test]
    fn each_task_carries_the_users_sid_and_only_its_fixed_arguments() {
        let sid = "S-1-5-21-1004336348-1177238915-682003330-1001";
        assert_eq!(Task::Main.name(sid), format!("Peebify Launcher {sid}"));
        assert_eq!(Task::Startup.name(sid), format!("Peebify Launcher Startup {sid}"));
        let exe = Path::new(r"C:\Program Files\Peebify & Co\Peebify Launcher.exe");
        let main = task_xml(Task::Main, exe, sid, true);
        assert!(main.contains(r#"<Command>"C:\Program Files\Peebify &amp; Co\Peebify Launcher.exe"</Command>"#));
        assert!(main.contains("<Arguments>--from-task</Arguments>"));
        assert!(main.contains(r"<WorkingDirectory>C:\Program Files\Peebify &amp; Co</WorkingDirectory>"));
        assert!(main.contains(&format!("<UserId>{sid}</UserId><LogonType>InteractiveToken</LogonType>")));
        assert!(main.contains("<RunLevel>HighestAvailable</RunLevel>"));
        assert!(main.contains("<ExecutionTimeLimit>PT0S</ExecutionTimeLimit><Priority>4</Priority>"));
        assert!(main.contains("<MultipleInstancesPolicy>Parallel</MultipleInstancesPolicy>"));
        assert!(main.contains("<DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>"));
        assert!(!main.contains("<Triggers>") && !main.contains("RestartOnFailure"));
        let startup = task_xml(Task::Startup, exe, sid, false);
        assert!(startup.contains("<Arguments>--from-boot</Arguments>"));
        assert!(startup.contains(&format!("<LogonTrigger><Enabled>true</Enabled><UserId>{sid}</UserId>")));
        assert!(startup.contains("<RunLevel>LeastPrivilege</RunLevel>"));
        assert_eq!(task_sddl(sid), format!("D:(A;;GA;;;SY)(A;;GA;;;BA)(A;;GRGX;;;{sid})"));
    }

    #[test]
    fn only_a_plain_sid_goes_into_a_task() {
        assert!(plain_sid("S-1-5-21-1004336348-1177238915-682003330-1001"));
        assert!(plain_sid("S-1-5-18"));
        for odd in ["", "S-1-", "S-1-5-21-1</UserId>", "S-1-5;(A;;GA;;;WD)", "s-1-5-18", "X-1-5-18"] {
            assert!(!plain_sid(odd), "{odd}");
        }
    }

    #[test]
    fn only_an_exe_inside_program_files_counts_as_protected() {
        let folder = Path::new(r"C:\Program Files");
        assert!(inside(Path::new(r"C:\Program Files\Peebify Launcher\Peebify Launcher.exe"), folder));
        let slashed = Path::new(r"C:\Program Files\");
        assert!(inside(Path::new(r"c:\program files\Peebify Launcher\Peebify Launcher.exe"), slashed));
        assert!(!inside(Path::new(r"C:\Program Files (x86)\Peebify\Peebify Launcher.exe"), folder));
        assert!(!inside(Path::new(r"C:\Program Files\..\Users\me\Peebify Launcher.exe"), folder));
        assert!(!inside(Path::new(r"C:\Users\me\AppData\Local\Programs\Peebify Launcher.exe"), folder));
        assert!(!inside(Path::new(r"C:\Program Files"), folder));
        assert!(!inside(Path::new(r"C:\Program Files\Peebify.exe"), Path::new("")));
        assert!(!exe_protected(&std::env::temp_dir().join("Peebify Launcher.exe")));
    }

    #[test]
    fn a_task_runs_this_exe_only_when_it_names_it() {
        let exe = Path::new(r"C:\Program Files\Peebify Launcher\Peebify Launcher.exe");
        assert!(same_exe(r#""C:\Program Files\Peebify Launcher\Peebify Launcher.exe""#, exe));
        assert!(same_exe(r"c:\program files\peebify launcher\peebify launcher.exe", exe));
        assert!(!same_exe(r#""D:\Peebify\target\debug\peebify-launcher.exe""#, exe));
        assert!(!same_exe("", exe));
    }

    #[test]
    fn a_first_start_goes_by_the_task_then_the_prompt_and_runs_once_elevated_or_asked() {
        let args = |list: &[&str]| list.iter().map(|arg| arg.to_string()).collect::<Vec<_>>();
        assert_eq!(route(true, &args(&[])), Route::Here);
        assert_eq!(route(true, &args(&[FROM_TASK_FLAG])), Route::Here);
        assert_eq!(route(false, &args(&[])), Route::Task);
        assert_eq!(route(false, &args(&["--launch", "hsr"])), Route::Task);
        assert_eq!(route(false, &args(&[BOOT_FLAG])), Route::Task);
        assert_eq!(route(false, &args(&[FROM_TASK_FLAG])), Route::Prompt);
        assert_eq!(route(false, &args(&[BOOT_FLAG, ASKED_FLAG])), Route::Here);
        assert_eq!(route(false, &args(&[FROM_TASK_FLAG, ASKED_FLAG])), Route::Here);
        assert_eq!(route(false, &args(&["--elevation-asked=1"])), Route::Task);
    }

    #[test]
    fn the_task_arguments_never_ask_for_anything_but_a_show() {
        let args = |list: &[&str]| list.iter().map(|arg| arg.to_string()).collect::<Vec<_>>();
        assert_eq!(request(&args(&["launcher.exe", Task::Main.arguments()])), Request::Show);
        assert_eq!(request(&args(&["launcher.exe", Task::Startup.arguments()])), Request::Show);
        assert_eq!(request(&args(&["launcher.exe", ASKED_FLAG])), Request::Show);
    }

    #[test]
    fn a_job_counts_as_idle_once_whatever_the_reasons() {
        assert_eq!(idle_change(0, IDLE_PAUSED, true), Some(true));
        assert_eq!(idle_change(IDLE_PAUSED, IDLE_PAUSED, true), None);
        assert_eq!(idle_change(IDLE_PAUSED, IDLE_OFFLINE, true), None);
        assert_eq!(idle_change(IDLE_PAUSED | IDLE_OFFLINE, IDLE_OFFLINE, false), None);
        assert_eq!(idle_change(IDLE_PAUSED, IDLE_PAUSED, false), Some(false));
        assert_eq!(idle_change(0, IDLE_OFFLINE, false), None);
    }

    #[test]
    fn a_job_runs_full_speed_and_the_background_runs_efficient() {
        for calm in [false, true] {
            assert_eq!(throttle_for(false, false, calm), Throttle::Windows);
            assert_eq!(throttle_for(false, true, calm), Throttle::Efficient);
        }
        assert_eq!(throttle_for(true, false, false), Throttle::FullSpeed);
        assert_eq!(throttle_for(true, true, false), Throttle::FullSpeed);
    }

    #[test]
    fn windows_decides_how_fast_a_job_runs_beside_a_game_or_on_battery() {
        assert_eq!(throttle_for(true, false, true), Throttle::Windows);
        assert_eq!(throttle_for(true, true, true), Throttle::Windows);
    }

    #[test]
    fn only_a_job_that_moves_counts() {
        assert!(moving(1, 0, 0, false) && moving(2, 1, 0, false) && moving(0, 0, 1, false));
        assert!(!moving(0, 0, 0, false));
        assert!(!moving(1, 1, 0, false), "a paused transfer lets the PC sleep");
        assert!(!moving(0, 0, 1, true), "a held compile lets the PC sleep");
        assert!(moving(1, 0, 1, true) && moving(1, 1, 1, false));
    }

    #[test]
    fn resume_message_reports_whole_seconds_asleep() {
        assert_eq!(resume_message(1_000_000, 1_125_900), "[power] Resumed after 125s.");
    }

    #[test]
    fn resume_message_without_a_recorded_suspend() {
        assert_eq!(resume_message(0, 1_125_900), "[power] System resumed.");
    }

    #[test]
    fn resume_message_clamps_a_backwards_clock() {
        assert_eq!(resume_message(2_000_000, 1_000_000), "[power] Resumed after 0s.");
    }

    // ------------ Single Instance Tests ------------
    // The payload bytes against the steps of the plugin this replaces, the second start's rules, and a real mutex and
    // hidden window under names made from this process's id.

    const LONG_WAIT: Duration = Duration::from_secs(30);

    fn test_names(tag: &str) -> Names {
        names(&format!("peebify-instance-test-{}-{tag}", std::process::id()))
    }

    fn strings(args: &[&str]) -> Vec<String> {
        args.iter().map(|arg| arg.to_string()).collect()
    }

    fn samples() -> Vec<(&'static str, Vec<String>)> {
        vec![
            ("C:\\Program Files\\Peebify", strings(&["C:\\Program Files\\Peebify\\Peebify Launcher.exe"])),
            ("C:\\Games", strings(&["Peebify Launcher.exe", QUIT_FOR_UPDATE_FLAG])),
            ("D:\\Spiele\\Größe 東京", strings(&["launcher.exe", "--after-recovery", "名前"])),
            ("", strings(&["launcher.exe", "", "--last"])),
        ]
    }

    fn the_older_plugins_payload(cwd: &str, args: &[String]) -> Vec<u8> {
        let args = args.join("|");
        let data = format!("{cwd}|{args}\0",);
        data.as_bytes().to_vec()
    }

    fn the_newer_plugins_payload(cwd: &str, args: &[String]) -> Vec<u8> {
        let mut data = cwd.to_string();
        for arg in args {
            data.push('\0');
            data.push_str(arg);
        }
        data.as_bytes().to_vec()
    }

    fn the_older_plugins_receiver(kind: usize, bytes: &[u8]) -> Option<(String, Vec<String>)> {
        assert_eq!(bytes.last(), Some(&0));
        if kind != 1542 {
            return None;
        }
        let data = unsafe { CStr::from_ptr(bytes.as_ptr() as _).to_string_lossy() };
        let mut s = data.split('|');
        let cwd = s.next().unwrap();
        let args = s.map(|s| s.to_string()).collect();
        Some((cwd.to_string(), args))
    }

    fn the_newer_plugins_receiver(kind: usize, bytes: &[u8]) -> Option<(String, Vec<String>)> {
        let separator = match kind {
            1543 => '\0',
            1542 => '|',
            _ => return None,
        };
        let bytes = if separator == '|' { bytes.split(|b| *b == 0).next().unwrap_or_default() } else { bytes };
        let data = String::from_utf8_lossy(bytes);
        let mut s = data.split(separator);
        let cwd = s.next().unwrap_or_default().to_string();
        let args = s.map(|s| s.to_string()).collect();
        Some((cwd, args))
    }

    fn with_a_backend(dir: &TempDir) -> App {
        let app = App::new();
        let config = LauncherConfig::load(dir.path());
        app.set_backend(BackendState::assemble(&app, dir.path().to_path_buf(), config));
        app
    }

    #[test]
    fn a_test_run_serves_its_own_user_and_their_own_registry() {
        let user = session_user().unwrap();
        assert!(user.own && plain_sid(&user.sid));
        assert_eq!(user.token(), None, "the launcher's own token stands for its own user");
        assert_eq!(session_sid(), peebify_helpers::common::process::user_sid().as_deref());
        assert!(user_registry().unwrap().open_subkey("Software").is_ok());
        assert!(user_classes().is_ok());
    }

    #[test]
    fn the_instance_names_come_from_the_app_identifier() {
        assert_eq!(IDENTIFIER, "com.peebify.launcher");
        let real = names(IDENTIFIER);
        assert_eq!(real.mutex, "com.peebify.launcher-sim");
        assert_eq!(real.class, "com.peebify.launcher-sic");
        assert_eq!(real.window, "com.peebify.launcher-siw");
        let other = names("some.other.app");
        assert_eq!(other.mutex, "some.other.app-sim");
        assert_eq!(other.class, "some.other.app-sic");
        assert_eq!(other.window, "some.other.app-siw");
        let sid = peebify_helpers::common::process::user_sid().unwrap();
        assert!(sid.starts_with("S-1-"));
        assert_eq!(instance_id(), format!("{IDENTIFIER}-{sid}"), "the user's SID, not the elevation, names it");
    }

    #[test]
    fn a_second_instance_sends_the_payload_every_receiver_reads() {
        let names = test_names("sends");
        let cwd = "C:\\Program Files\\Peebify Launcher";
        let args = strings(&["C:\\Program Files\\Peebify Launcher\\Peebify Launcher.exe", QUIT_FOR_UPDATE_FLAG]);
        let running = peebify_ui::thread::start(|_| {}).unwrap();
        assert!(running.wait_ready(LONG_WAIT));
        let got = Arc::new(Mutex::new(Vec::new()));
        let (kept, class, title) = (got.clone(), names.class.clone(), names.window.clone());
        let (opened, open) = mpsc::channel();
        running.poster().post(move |ui| {
            let keep = move |kind: usize, bytes: &[u8]| kept.lock().unwrap().push((kind, bytes.to_vec()));
            opened.send(window::listen(ui, &class, &title, keep)).unwrap();
        });
        assert!(open.recv_timeout(LONG_WAIT).unwrap());

        assert_eq!(forward_to(&names, cwd, &args, FIND_TRIES, FIND_EVERY), Sent::Delivered);
        let got = got.lock().unwrap().clone();
        assert_eq!(got.len(), 1);
        let (kind, bytes) = &got[0];
        assert_eq!(*kind, 1542);
        assert_eq!(*bytes, the_older_plugins_payload(cwd, &args));
        assert_eq!(the_older_plugins_receiver(*kind, bytes), Some((cwd.to_string(), args.clone())));
        assert_eq!(the_newer_plugins_receiver(*kind, bytes), Some((cwd.to_string(), args.clone())));
        assert_eq!(decode(*kind, bytes), Some(args));
        assert!(running.stop(LONG_WAIT));
    }

    #[test]
    fn the_legacy_payload_ends_with_one_counted_nul() {
        let bytes = encode("C:\\dir", &strings(&["launcher.exe", "--flag"]));
        assert_eq!(bytes, b"C:\\dir|launcher.exe|--flag\0");
        for (cwd, args) in samples().into_iter().chain([("C:\\none", Vec::new())]) {
            let bytes = encode(cwd, &args);
            assert_eq!(bytes, the_older_plugins_payload(cwd, &args));
            assert_eq!(bytes.last(), Some(&0));
            assert_eq!(bytes.iter().filter(|byte| **byte == 0).count(), 1);
        }
    }

    #[test]
    fn the_payload_an_old_receiver_parses_gives_back_the_arguments_sent() {
        for (cwd, args) in samples() {
            let bytes = encode(cwd, &args);
            assert_eq!(the_older_plugins_receiver(BAR_PAYLOAD, &bytes), Some((cwd.to_string(), args.clone())));
            assert_eq!(the_newer_plugins_receiver(BAR_PAYLOAD, &bytes), Some((cwd.to_string(), args.clone())));
            assert_eq!(request(&the_older_plugins_receiver(BAR_PAYLOAD, &bytes).unwrap().1), request(&args));
        }
    }

    #[test]
    fn the_receiver_reads_the_nul_separated_payload_of_newer_senders() {
        let mut all = samples();
        all.push(("C:\\bars", strings(&["launcher.exe", "one|two", "--name=a|b"])));
        all.push(("C:\\empty-last", strings(&["launcher.exe", ""])));
        all.push(("C:\\none", Vec::new()));
        for (cwd, args) in all {
            let bytes = the_newer_plugins_payload(cwd, &args);
            assert_eq!(decode(1543, &bytes), Some(args.clone()));
            assert_eq!(decode(1543, &bytes), the_newer_plugins_receiver(1543, &bytes).map(|(_, args)| args));
        }
        assert_eq!(decode(1543, b""), Some(Vec::new()));
        assert_eq!(decode(1543, b"C:\\dir\0a\0"), Some(strings(&["a", ""])));
    }

    #[test]
    fn the_receiver_reads_the_bar_separated_payload_of_older_senders() {
        for (cwd, args) in samples() {
            let bytes = the_older_plugins_payload(cwd, &args);
            assert_eq!(decode(1542, &bytes), Some(args.clone()));
            assert_eq!(decode(1542, &bytes), the_newer_plugins_receiver(1542, &bytes).map(|(_, args)| args));
        }
        assert_eq!(decode(1542, b"C:\\dir|a|b\0left|over"), Some(strings(&["a", "b"])));
        assert_eq!(decode(1542, b"C:\\dir|a|b"), Some(strings(&["a", "b"])));
        assert_eq!(decode(1542, b"C:\\dir|\0"), Some(strings(&[""])));
        assert_eq!(decode(1542, b""), Some(Vec::new()));
    }

    #[test]
    fn an_unknown_payload_kind_is_ignored() {
        let bytes = encode("C:\\dir", &strings(&["launcher.exe", QUIT_FOR_UPDATE_FLAG]));
        for kind in [0, 1, 1541, 1544, usize::MAX] {
            assert_eq!(decode(kind, &bytes), None);
            assert_eq!(the_newer_plugins_receiver(kind, &bytes), None);
        }
        assert!(decode(BAR_PAYLOAD, &bytes).is_some());
        assert!(decode(NUL_PAYLOAD, &bytes).is_some());
    }

    #[test]
    fn only_the_exact_quit_flag_means_quit_and_everything_else_means_show() {
        assert_eq!(request(&strings(&["launcher.exe", "--quit-for-update"])), Request::Quit);
        assert_eq!(request(&strings(&["--quit-for-update"])), Request::Quit);
        assert_eq!(request(&strings(&["launcher.exe", "--other", "--quit-for-update", "--more"])), Request::Quit);
        for args in [
            strings(&[]),
            strings(&["launcher.exe"]),
            strings(&["launcher.exe", "--quit-for-update=1"]),
            strings(&["launcher.exe", "--QUIT-FOR-UPDATE"]),
            strings(&["launcher.exe", " --quit-for-update"]),
            strings(&["launcher.exe", "quit-for-update"]),
            strings(&["launcher.exe", "--after-recovery"]),
        ] {
            assert_eq!(request(&args), Request::Show);
        }
    }

    #[test]
    fn a_launch_flag_or_link_names_a_known_game_and_a_quit_still_wins() {
        let link = format!("{}://launch/ZZZ/", super::LINK_SCHEME);
        assert_eq!(request(&strings(&["launcher.exe", LAUNCH_FLAG, "hsr"])), Request::Launch("hsr".to_string()));
        assert_eq!(request(&strings(&["launcher.exe", &link])), Request::Launch("zzz".to_string()));
        assert_eq!(request(&strings(&["launcher.exe", LAUNCH_FLAG, "nothing"])), Request::Show);
        assert_eq!(request(&strings(&["launcher.exe", LAUNCH_FLAG])), Request::Show);
        assert_eq!(request(&strings(&["launcher.exe", LAUNCH_FLAG, "hsr", QUIT_FOR_UPDATE_FLAG])), Request::Quit);
    }

    #[test]
    fn the_quit_flag_is_the_one_setup_passes() {
        let setup = include_str!("../../../../installer/src/win.rs");
        assert!(setup.contains(&format!("const QUIT_FOR_UPDATE_FLAG: &str = \"{QUIT_FOR_UPDATE_FLAG}\";")));
        assert!(setup.contains("spawn_as_desktop_user(&path, &[QUIT_FOR_UPDATE_FLAG], dir)"));
    }

    #[test]
    fn a_request_before_the_backend_exists_is_kept_without_waiting_and_served_once_it_does() {
        let dir = TempDir::new("instance-early");
        let app = App::new();
        let wanted = parking_lot::Mutex::new(None);
        let mut served = Vec::new();
        serve(&wanted, &app, request(&strings(&["launcher.exe"])), |_, request| served.push(request));
        assert!(served.is_empty());
        assert_eq!(*wanted.lock(), Some(Request::Show));
        serve_kept(&wanted, &app, |_, request| served.push(request));
        assert!(served.is_empty(), "still no backend, so the start stays kept");
        assert_eq!(*wanted.lock(), Some(Request::Show));
        let config = LauncherConfig::load(dir.path());
        app.set_backend(BackendState::assemble(&app, dir.path().to_path_buf(), config));
        serve_kept(&wanted, &app, |_, request| served.push(request));
        assert_eq!(served, vec![Request::Show]);
        assert_eq!(*wanted.lock(), None);
        serve_kept(&wanted, &app, |_, request| served.push(request));
        assert_eq!(served, vec![Request::Show]);
    }

    #[test]
    fn a_kept_quit_outranks_a_later_show() {
        let app = App::new();
        let wanted = parking_lot::Mutex::new(None);
        let quit = request(&strings(&["launcher.exe", QUIT_FOR_UPDATE_FLAG]));
        serve(&wanted, &app, request(&strings(&["launcher.exe"])), |_, _| {});
        serve(&wanted, &app, quit, |_, _| {});
        serve(&wanted, &app, request(&strings(&["launcher.exe"])), |_, _| {});
        assert_eq!(*wanted.lock(), Some(Request::Quit));
    }

    #[test]
    fn a_show_request_while_the_launcher_leaves_is_ignored_and_a_quit_request_is_not() {
        let dir = TempDir::new("instance-leaving");
        let app = with_a_backend(&dir);
        let wanted = parking_lot::Mutex::new(None);
        let show = request(&strings(&["launcher.exe"]));
        let quit = request(&strings(&["launcher.exe", QUIT_FOR_UPDATE_FLAG]));
        let mut served = Vec::new();
        serve(&wanted, &app, show.clone(), |_, request| served.push(request));
        assert_eq!(served, vec![Request::Show]);
        app.backend().window.begin_exit();
        serve(&wanted, &app, show, |_, request| served.push(request));
        assert_eq!(served, vec![Request::Show]);
        serve(&wanted, &app, quit, |_, request| served.push(request));
        assert_eq!(served, vec![Request::Show, Request::Quit]);
        assert_eq!(*wanted.lock(), None);
    }

    #[test]
    fn a_test_never_uses_the_launchers_own_instance_names() {
        let tests = include_str!("platform.rs").split_once("mod tests {").unwrap().1;
        for public in ["claim", "forward", "release"] {
            assert!(!tests.contains(&format!("{public}()")), "a test calls {public}");
        }
        let listens = ["listen", "("].concat();
        assert_eq!(tests.matches(&listens).count(), tests.matches(&format!("window::{listens}")).count());
        assert_eq!(tests.matches(&["names(IDENT", "IFIER)"].concat()).count(), 1);
        assert_eq!(tests.matches(&[IDENTIFIER, "-si"].concat()).count(), 3);
        assert!(test_names("any").mutex.starts_with("peebify-instance-test-"));
        assert!(!test_names("any").class.contains(IDENTIFIER));
    }

    #[test]
    fn a_second_claim_under_the_same_names_is_second() {
        let names = test_names("second");
        let first = claim_as(&names);
        assert!(first.as_ref().is_some_and(|held| held.0 != 0));
        assert!(claim_as(&names).is_none());
        assert!(claim_as(&names).is_none());
        assert!(claim_as(&test_names("second-other")).is_some());
        drop(first);
    }

    #[test]
    fn a_released_claim_lets_the_next_one_be_first() {
        let names = test_names("released");
        let first = claim_as(&names);
        assert!(first.is_some());
        assert!(claim_as(&names).is_none());
        std::thread::spawn(move || drop(first)).join().unwrap();
        let next = claim_as(&names);
        assert!(next.as_ref().is_some_and(|held| held.0 != 0));
        assert!(claim_as(&names).is_none());
    }
}
