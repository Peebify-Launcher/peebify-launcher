// ------------ Backend Host ------------
// The backend's own handle and the services behind it: the task runtime, the event subscribers, Windows' folders,
// the locked data folder and the move into it, the moved install's clean-up, and the version.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use peebify_ui::thread::{Running, Ui};
use serde::Serialize;

use crate::backend::system::{platform, process, tray};
use crate::backend::BackendState;

pub(crate) const VERSION: &str = env!("CARGO_PKG_VERSION");
pub(crate) const IDENTIFIER: &str = "com.peebify.launcher";

// ------------ Runtime ------------
// The one tokio runtime every backend task runs on. It can be reached from any thread.

// Returns the one task runtime, building it on first use.
pub(crate) fn runtime() -> &'static tokio::runtime::Runtime {
    static RUNTIME: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    RUNTIME.get_or_init(|| tokio::runtime::Runtime::new().expect("the task runtime could not be built"))
}

// Starts an async task on the shared runtime from any thread, boxed so tokio is compiled per result and not per task.
pub(crate) fn spawn<F>(task: F) -> tokio::task::JoinHandle<F::Output>
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    let task: Pin<Box<dyn Future<Output = F::Output> + Send>> = Box::pin(task);
    runtime().spawn(task)
}

// Runs blocking work on the shared runtime's blocking pool from any thread, boxed like `spawn`.
pub(crate) fn spawn_blocking<F, R>(work: F) -> tokio::task::JoinHandle<R>
where
    F: FnOnce() -> R + Send + 'static,
    R: Send + 'static,
{
    let work: Box<dyn FnOnce() -> R + Send> = Box::new(work);
    runtime().spawn_blocking(work)
}

// Removes a folder with everything in it on the blocking pool, ignoring a failure.
pub(crate) async fn remove_dir(dir: &Path) {
    let dir = dir.to_path_buf();
    let _ = spawn_blocking(move || std::fs::remove_dir_all(dir)).await;
}

#[cfg(test)]
pub(crate) fn block_on<F: std::future::Future>(task: F) -> F::Output {
    runtime().block_on(task)
}

// ------------ Handle ------------
// What backend code holds: the state once it is built, and the event subscribers.

#[derive(Clone)]
pub(crate) struct App(Arc<Inner>);

struct Inner {
    board: parking_lot::Mutex<crate::backend::downloads::queue::Board>,
    queue_order: parking_lot::Mutex<()>,
    saved_queue: parking_lot::Mutex<crate::backend::downloads::queue::SavedQueue>,
    state: OnceLock<BackendState>,
    subscribers: parking_lot::RwLock<Arc<[Subscriber]>>,
    typed: parking_lot::RwLock<Arc<[TypedSubscriber]>>,
}

impl App {
    // Shares one download board between this app's publishers, windows and tray.
    pub(in crate::backend) fn board(&self) -> &parking_lot::Mutex<crate::backend::downloads::queue::Board> {
        &self.0.board
    }

    // Returns the lock that keeps this app's queue snapshots going out in the order they were made.
    pub(in crate::backend) fn queue_order(&self) -> &parking_lot::Mutex<()> {
        &self.0.queue_order
    }

    // Returns this app's saved download queue: its file, the last bytes written and the jobs still to restore.
    pub(in crate::backend) fn saved_queue(&self) -> &parking_lot::Mutex<crate::backend::downloads::queue::SavedQueue> {
        &self.0.saved_queue
    }

    // Creates a handle with no backend state and no subscribers yet.
    pub(crate) fn new() -> Self {
        Self(Arc::new(Inner {
            state: OnceLock::new(),
            board: Default::default(),
            queue_order: Default::default(),
            saved_queue: Default::default(),
            subscribers: parking_lot::RwLock::new(Arc::from(Vec::new())),
            typed: parking_lot::RwLock::new(Arc::from(Vec::new())),
        }))
    }

    // Hands the built backend state to the handle, keeping the first one if called twice.
    pub(crate) fn set_backend(&self, state: BackendState) {
        if self.0.state.set(state).is_err() {
            log::warn!("the backend state was handed over a second time; the first one stays");
        }
    }

    // Returns the backend state, panicking when it is not built yet.
    pub(crate) fn backend(&self) -> &BackendState {
        self.try_backend().expect("the backend state is not built yet")
    }

    // Returns the backend state, or None while it is not built yet.
    pub(crate) fn try_backend(&self) -> Option<&BackendState> {
        self.0.state.get()
    }
}

// ------------ Events ------------
// An event goes to every subscriber in the order they subscribed, on the thread that emits it. A typed event carries
// its backend data behind an `Arc`, so it is never turned into JSON and a subscriber that keeps it copies no payload.

pub(crate) struct Event<'a> {
    pub(crate) name: &'a str,
    pub(crate) payload: &'a serde_json::Value,
    pub(crate) window: Option<&'a str>,
}

#[derive(Clone, Debug)]
pub(crate) enum TypedEvent {
    Queue(Arc<[crate::backend::downloads::queue::QueueJob]>),
    ShaderProgress(Arc<crate::backend::shaders::ShaderProgress>),
    ShaderQueue(Arc<crate::backend::shaders::jobs::QueueView>),
    ShaderCloud(Arc<crate::backend::shaders::cloud::CloudView>),
    ShaderAsk(Arc<crate::backend::shaders::verdict::Asked>),
    ShaderFoldWaits(Arc<str>),
    ShaderRecorded(Arc<crate::backend::shaders::recorder::Recorded>),
    ModsProgress(Arc<crate::backend::mods::ModProgress>),
    Capture(Arc<crate::backend::overlay::capture::CaptureEvent>),
    SettingsChanged(Arc<crate::backend::system::config::SettingChange>),
    LauncherUpdate(Arc<crate::backend::system::updater::UpdateOffer>),
    WallpaperMedia(Arc<std::collections::HashMap<String, crate::backend::system::wallpaper_cache::GameMedia>>),
}

type Subscriber = Arc<dyn Fn(&Event<'_>) + Send + Sync>;
type TypedSubscriber = Arc<dyn Fn(&TypedEvent) + Send + Sync>;

impl App {
    // Sends an event with its payload to every subscriber.
    pub(crate) fn emit(&self, event: &str, payload: impl Serialize) -> Result<(), String> {
        self.deliver(None, event, payload)
    }

    // Adds a subscriber that receives every event from now on.
    pub(crate) fn subscribe(&self, subscriber: impl Fn(&Event<'_>) + Send + Sync + 'static) {
        let mut subscribers = self.0.subscribers.write();
        let mut grown = subscribers.to_vec();
        grown.push(Arc::new(subscriber));
        *subscribers = grown.into();
    }

    // Turns the payload into JSON and calls each subscriber in order on this thread.
    fn deliver(&self, window: Option<&str>, name: &str, payload: impl Serialize) -> Result<(), String> {
        let payload = serde_json::to_value(payload).map_err(|e| e.to_string())?;
        let subscribers = Arc::clone(&self.0.subscribers.read());
        let event = Event { name, payload: &payload, window };
        for subscriber in subscribers.iter() {
            subscriber(&event);
        }
        Ok(())
    }

    // Sends a typed event to every typed subscriber in order on this thread, as it is.
    pub(crate) fn emit_typed(&self, event: TypedEvent) {
        let subscribers = Arc::clone(&self.0.typed.read());
        for subscriber in subscribers.iter() {
            subscriber(&event);
        }
    }

    // Adds a subscriber that receives every typed event from now on.
    pub(crate) fn subscribe_typed(&self, subscriber: impl Fn(&TypedEvent) + Send + Sync + 'static) {
        let mut subscribers = self.0.typed.write();
        let mut grown = subscribers.to_vec();
        grown.push(Arc::new(subscriber));
        *subscribers = grown.into();
    }
}

// ------------ Folders ------------
// The Windows folders the launcher keeps its data in, and the folder its exe runs from. Per-user folders are the
// desktop user's, looked up with their token when that is not the launcher's own user.

const DATA_FOLDER: &str = "Peebify Launcher";
const USERS_FOLDER: &str = "users";
const DATA_NAME: &str = "data";
pub(crate) const LOGS_NAME: &str = "logs";
pub(crate) const MODS_NAME: &str = "mods";

static CHOSEN: OnceLock<PathBuf> = OnceLock::new();
static LOGS: OnceLock<PathBuf> = OnceLock::new();

// Asks Windows for a known folder's path as the token's user, or the process's own with a null token, or None.
fn known_folder_as(id: &windows_sys::core::GUID, token: windows_sys::Win32::Foundation::HANDLE) -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::System::Com::CoTaskMemFree;
    use windows_sys::Win32::UI::Shell::SHGetKnownFolderPath;

    let mut path: *mut u16 = std::ptr::null_mut();
    let found = unsafe { SHGetKnownFolderPath(id, 0, token, &mut path) };
    let dir = (found == 0).then(|| {
        let len = (0..).take_while(|&i| unsafe { *path.add(i) } != 0).count();
        PathBuf::from(std::ffi::OsString::from_wide(unsafe { std::slice::from_raw_parts(path, len) }))
    });
    unsafe { CoTaskMemFree(path as *const _) };
    dir
}

// Asks Windows for the desktop user's known folder, through their token when they are not the launcher's own user.
fn known_folder(id: &windows_sys::core::GUID) -> Option<PathBuf> {
    let token = platform::session_user().and_then(platform::SessionUser::token);
    known_folder_as(id, token.unwrap_or(std::ptr::null_mut()))
}

// Returns the 64-bit Program Files folder, which only administrators can write.
pub(crate) fn program_files() -> Option<PathBuf> {
    known_folder_as(&windows_sys::Win32::UI::Shell::FOLDERID_ProgramFiles, std::ptr::null_mut())
}

// Returns the Windows folder as Windows itself names it, never from a variable a user can set.
pub(crate) fn windows_dir() -> PathBuf {
    known_folder_as(&windows_sys::Win32::UI::Shell::FOLDERID_Windows, std::ptr::null_mut())
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"))
}

// Returns the machine's ProgramData folder.
fn program_data() -> Option<PathBuf> {
    known_folder_as(&windows_sys::Win32::UI::Shell::FOLDERID_ProgramData, std::ptr::null_mut())
}

// Returns the desktop user's profile folder.
pub(crate) fn profile_dir() -> Option<PathBuf> {
    known_folder(&windows_sys::Win32::UI::Shell::FOLDERID_Profile)
}

// Returns the desktop user's roaming AppData folder.
pub(crate) fn roaming_app_data() -> Option<PathBuf> {
    known_folder(&windows_sys::Win32::UI::Shell::FOLDERID_RoamingAppData)
}

// Returns the desktop user's local AppData folder.
pub(crate) fn local_app_data() -> Option<PathBuf> {
    known_folder(&windows_sys::Win32::UI::Shell::FOLDERID_LocalAppData)
}

// Returns the desktop user's LocalLow folder.
pub(crate) fn local_app_data_low() -> Option<PathBuf> {
    known_folder(&windows_sys::Win32::UI::Shell::FOLDERID_LocalAppDataLow)
}

// Returns the desktop user's Videos folder.
pub(crate) fn videos_dir() -> Option<PathBuf> {
    known_folder(&windows_sys::Win32::UI::Shell::FOLDERID_Videos)
}

// Returns the desktop user's Downloads folder, or their desktop when Windows names none.
pub(crate) fn downloads_dir() -> Option<PathBuf> {
    known_folder(&windows_sys::Win32::UI::Shell::FOLDERID_Downloads)
        .or_else(|| known_folder(&windows_sys::Win32::UI::Shell::FOLDERID_Desktop))
}

// Returns the data folder older versions kept in the desktop user's roaming AppData, worked out once.
pub(crate) fn old_data_dir() -> Option<PathBuf> {
    static OLD: OnceLock<Option<PathBuf>> = OnceLock::new();
    OLD.get_or_init(|| roaming_app_data().map(|dir| dir.join(DATA_FOLDER))).clone()
}

// Returns the desktop user's locked folder under ProgramData, named by their SID.
fn locked_root() -> Option<PathBuf> {
    let sid = platform::session_sid()?;
    Some(program_data()?.join(DATA_FOLDER).join(USERS_FOLDER).join(sid))
}

// Returns the data folder a run uses: the locked one when elevated, else the old per-user one.
fn planned_folder() -> Option<PathBuf> {
    match platform::is_elevated() {
        true => Some(locked_root()?.join(DATA_NAME)),
        false => old_data_dir(),
    }
}

// Returns the launcher's data folder: the one chosen at start, else the one this run would use.
pub(crate) fn user_data_dir() -> Option<PathBuf> {
    CHOSEN.get().cloned().or_else(planned_folder)
}

// Returns the logs folder once the start has picked it, and nothing before, so an early crash writes nowhere.
pub(crate) fn prepared_logs_dir() -> Option<&'static Path> {
    LOGS.get().map(PathBuf::as_path)
}

// Returns the folder holding the running exe, as Windows names it.
pub(crate) fn exe_dir() -> Option<PathBuf> {
    std::env::current_exe().ok()?.parent().map(Path::to_path_buf)
}

// Returns the folder the launcher's exe runs from, worked out once.
pub(crate) fn resource_dir() -> Option<&'static Path> {
    static EXE_DIR: OnceLock<Option<PathBuf>> = OnceLock::new();
    EXE_DIR
        .get_or_init(|| {
            let exe = std::env::current_exe().ok()?.canonicalize().ok()?;
            exe.parent().map(Path::to_path_buf)
        })
        .as_deref()
}

// ------------ The Player's Own Folder ------------
// Elevated, the logs and each game's mods live in the player's local AppData, theirs to change without a prompt. They
// can swap a folder there for a link at any time, so changes in it are made with their rights, never the launcher's.

const OWN_LOGS: &str = "Logs";

// Returns the player's own Peebify folder as it really is on disk, made on first use, or nothing when not elevated.
pub(crate) fn own_dir() -> Option<&'static Path> {
    static OWN: OnceLock<Option<PathBuf>> = OnceLock::new();
    let find = || {
        platform::session_user().filter(|_| platform::is_elevated())?.desktop_token()?;
        let dir = local_app_data()?.join(DATA_FOLDER);
        let made = platform::as_desktop_user(|| std::fs::create_dir_all(&dir).and_then(|()| dir.canonicalize()))?;
        made.map(|real| PathBuf::from(super::fs_util::plain_path(&real)))
            .inspect_err(|e| log::warn!("[data] {} could not be made: {e}", dir.display()))
            .ok()
    };
    OWN.get_or_init(find).as_deref()
}

// Moves a folder handed over to the player to a place of theirs, with their rights.
pub(crate) fn move_to_player(from: &Path, to: &Path) -> Result<(), String> {
    platform::as_desktop_user(|| move_over(from, to)).unwrap_or_else(|| Err("Windows lent no desktop token".into()))
}

// Renames a folder to a new place, or moves in what it holds when that place already has something.
fn move_over(from: &Path, to: &Path) -> Result<(), String> {
    let failed = |path: &Path, e: std::io::Error| format!("{} could not be moved: {e}", path.display());
    if let Some(parent) = to.parent() {
        std::fs::create_dir_all(parent).map_err(|e| failed(from, e))?;
    }
    let _ = std::fs::remove_dir(to);
    if !to.exists() {
        return std::fs::rename(from, to).map_err(|e| failed(from, e));
    }
    for entry in std::fs::read_dir(from).map_err(|e| failed(from, e))?.flatten() {
        let path = entry.path();
        std::fs::rename(&path, free_name(to, &path)).map_err(|e| failed(&path, e))?;
    }
    std::fs::remove_dir(from).map_err(|e| failed(from, e))
}

// Returns a path in a folder for something moving in, numbered when its name is taken there.
fn free_name(dir: &Path, path: &Path) -> PathBuf {
    let text = |part: Option<&std::ffi::OsStr>| part.unwrap_or_default().to_string_lossy().into_owned();
    let (stem, end) = match path.extension().filter(|_| !path.is_dir()) {
        Some(end) => (text(path.file_stem()), format!(".{}", end.to_string_lossy())),
        None => (text(path.file_name()), String::new()),
    };
    let numbered = (2..).map(|n: u32| dir.join(format!("{stem} ({n}){end}")));
    let mut names = std::iter::once(dir.join(path.file_name().unwrap_or_default())).chain(numbered);
    names.find(|name| std::fs::symlink_metadata(name).is_err()).unwrap_or_else(|| dir.join(&stem))
}

// Picks the folder this run logs to: the player's own with older logs moved in, else the locked one in the data folder.
fn place_logs(data: &Path) -> PathBuf {
    let locked = data.join(LOGS_NAME);
    let (Some(own), Some(sid)) = (own_dir(), platform::session_sid()) else {
        lock_logs(&locked);
        return locked;
    };
    let logs = own.join(OWN_LOGS);
    match own_logs(&locked, &logs, sid) {
        Ok(()) => logs,
        Err(e) => {
            log::warn!("[data] The logs stay in the data folder for this run: {e}");
            lock_logs(&locked);
            locked
        }
    }
}

// Moves the locked logs into the player's logs folder, and proves the player can write there.
fn own_logs(locked: &Path, logs: &Path, sid: &str) -> Result<(), String> {
    use super::fs_util::{probe_writable, Handover, Lock};
    if locked.is_dir() {
        Handover::new(&Lock::readable_by(sid), &Lock::changeable_by(sid))?.give_root(locked)?;
        move_to_player(locked, logs)?;
        log::info!("[data] The logs moved to {}.", logs.display());
    }
    platform::as_desktop_user(|| probe_writable(logs))
        .ok_or("Windows lent no desktop token")?
        .map_err(|e| format!("{} can't be written: {e}", logs.display()))
}

// Locks the logs folder in the data folder, readable by the player, when the launcher runs as administrator.
fn lock_logs(dir: &Path) {
    use super::fs_util::{lock_dir, Lock};
    if let Some(sid) = platform::session_sid().filter(|_| platform::is_elevated()) {
        if let Err(e) = lock_dir(dir, &Lock::readable_by(sid)) {
            log::error!("[data] {e}");
        }
    }
}

// ------------ Data Move ------------
// Elevated, the data lives locked in ProgramData\Peebify Launcher\users\<SID>\data. The first start copies the old
// folder in, never changing it, rewrites JSON paths and renames into place; a failed copy runs empty, redone next.

const STAGED: &str = ".migrating";
const FRESH: &str = ".fresh";
const SET_ASIDE: &str = ".set-aside-";
const MOVED_RECORD: &str = "migrated-from.json";
const UNINSTALLED: &str = "uninstalled";
const LARGEST_REWRITE: u64 = 64 << 20;

static OLD_DATA_UNREAD: OnceLock<String> = OnceLock::new();

// Returns why this run started empty beside old data it could not copy, or nothing when it did not.
pub(crate) fn old_data_unread() -> Option<&'static str> {
    OLD_DATA_UNREAD.get().map(String::as_str)
}

// Picks and prepares this run's data folder before anything reads it, telling why when it cannot.
pub(crate) fn prepare_folders() -> Result<(), String> {
    let chosen = if platform::is_elevated() {
        locked_folders()?
    } else {
        log::warn!("[data] The launcher runs without administrator rights, so it keeps its data in the old folder.");
        planned_folder().ok_or("Windows did not say where the user's AppData folder is")?
    };
    let logs = place_logs(&chosen);
    let _ = std::fs::create_dir_all(&logs);
    let real = logs.canonicalize().map(|real| PathBuf::from(super::fs_util::plain_path(&real)));
    let _ = LOGS.set(real.unwrap_or(logs));
    let _ = CHOSEN.set(chosen);
    Ok(())
}

// Secures the locked folders, moving the old data in when there is none yet, and returns the data folder.
fn locked_folders() -> Result<PathBuf, String> {
    use super::fs_util::Lock;

    let sid = platform::session_sid().ok_or("the Windows user could not be read")?;
    let product = program_data().ok_or("Windows did not say where ProgramData is")?.join(DATA_FOLDER);
    let users = product.join(USERS_FOLDER);
    let root = users.join(sid);
    for dir in [&product, &users, &root] {
        secure_own(dir)?;
    }
    if std::fs::remove_file(root.join(UNINSTALLED)).is_ok() {
        log::info!("[data] This Windows user had uninstalled Peebify before, so the mark setup left is gone.");
    }
    let data = root.join(DATA_NAME);
    if !data.exists() {
        let started = std::time::Instant::now();
        match move_in(&root, sid, &data) {
            Ok(note) => log::info!("[data] {note} ({} ms).", started.elapsed().as_millis()),
            Err(e) => {
                log::error!("[data] The old data could not be copied ({e}); this run starts empty, the next retries.");
                if old_data_dir().is_some_and(|dir| dir.is_dir()) {
                    let _ = OLD_DATA_UNREAD.set(e);
                }
                return fresh_folders(&root, sid);
            }
        }
    }
    let locks = [
        (data.clone(), Lock::admins()),
        (data.join(MODS_NAME), Lock::runnable_by(sid)),
    ];
    for (dir, lock) in locks {
        match super::fs_util::lock_dir(&dir, &lock) {
            Ok(true) => log::info!("[data] {} was locked again.", dir.display()),
            Ok(false) => {}
            Err(e) => log::error!("[data] {e}"),
        }
    }
    Ok(data)
}

// Locks one of the folders above the data, first setting aside one that is a link or that no administrator made.
fn secure_own(dir: &Path) -> Result<(), String> {
    use super::fs_util::{admin_owned, is_link, lock_dir, Lock};

    let foreign = is_link(dir) || (dir.exists() && (!dir.is_dir() || admin_owned(dir) != Some(true)));
    if foreign {
        let stamp = jiff::Timestamp::now().as_second();
        let name = dir.file_name().unwrap_or_default().to_string_lossy();
        let aside = dir.with_file_name(format!("{name}{SET_ASIDE}{stamp}"));
        std::fs::rename(dir, &aside)
            .map_err(|e| format!("{} was not made by Peebify and could not be set aside: {e}", dir.display()))?;
        log::warn!("[data] {} was not made by Peebify, so it was set aside as {}.", dir.display(), aside.display());
    }
    lock_dir(dir, &Lock::admins()).map(drop)
}

// Locks a fresh data folder with its logs and mods inside, for a run the copy failed for.
fn fresh_folders(root: &Path, sid: &str) -> Result<PathBuf, String> {
    let data = staged(root, DATA_NAME, FRESH);
    remove_own(&data);
    make_locked(&data, sid)?;
    Ok(data)
}

// Returns the path of a staged copy of a folder under the user's locked folder.
fn staged(root: &Path, name: &str, suffix: &str) -> PathBuf {
    root.join(format!("{name}{suffix}"))
}

// Deletes one of Peebify's own staged folders, never following a link inside.
fn remove_own(dir: &Path) {
    if let Err(e) = std::fs::remove_dir_all(dir) {
        if e.kind() != std::io::ErrorKind::NotFound {
            log::warn!("[data] {} could not be removed: {e}", dir.display());
        }
    }
}

// Makes the data folder with its logs and mods folders, each with its lock.
fn make_locked(data: &Path, sid: &str) -> Result<(), String> {
    use super::fs_util::{lock_dir, Lock};
    lock_dir(data, &Lock::admins())?;
    lock_dir(&data.join(LOGS_NAME), &Lock::readable_by(sid))?;
    lock_dir(&data.join(MODS_NAME), &Lock::runnable_by(sid)).map(drop)
}

// Copies the old data into a staged locked folder, rewrites and records it, then renames it into place.
fn move_in(root: &Path, sid: &str, data: &Path) -> Result<String, String> {
    for suffix in [STAGED, FRESH] {
        remove_own(&staged(root, DATA_NAME, suffix));
    }
    let staged_data = staged(root, DATA_NAME, STAGED);
    make_locked(&staged_data, sid)?;
    if platform::session_user().and_then(platform::SessionUser::desktop_token).is_none() {
        log::warn!("[data] Windows lent no desktop token, so the old data is read with administrator rights.");
    }
    let Some(old) = old_data_dir().filter(|dir| movable(dir)) else {
        std::fs::rename(&staged_data, data).map_err(|e| format!("the data folder could not be put in place: {e}"))?;
        return Ok("No older data was found, so the data folder starts empty".to_string());
    };
    let mut skipped = Vec::new();
    let copied = copy_tree(&old, &staged_data, &mut skipped)?;
    for path in &skipped {
        log::warn!("[data] Left out of the move: {}", path.display());
    }
    let rewritten = rewrite_paths(&staged_data, &[(old.clone(), data)]);
    let record = serde_json::json!({
        "data": old.to_string_lossy(),
        "at": jiff::Timestamp::now().to_string(),
        "version": VERSION,
    });
    let bytes = serde_json::to_vec_pretty(&record).map_err(|e| e.to_string())?;
    super::fs_util::write_atomic(&staged_data.join(MOVED_RECORD), &bytes)?;
    std::fs::rename(&staged_data, data).map_err(|e| format!("the data folder could not be put in place: {e}"))?;
    Ok(format!("The old data was copied in: {} MB, paths rewritten in {rewritten} file(s)", copied >> 20))
}

// Tells whether an old folder can be moved in: a real folder, never a link, which is logged and left where it is.
fn movable(dir: &Path) -> bool {
    if super::fs_util::is_link(dir) {
        log::warn!("[data] {} is a link, so it is left out of the move.", dir.display());
        return false;
    }
    dir.is_dir()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Found {
    Link,
    Folder,
    File,
}

// Runs a read of the old folders with the desktop user's own rights, or the launcher's when Windows lends none.
fn as_owner<T>(read: impl Fn() -> T) -> T {
    platform::as_desktop_user(&read).unwrap_or_else(read)
}

// Lists a folder's entries and what each is, telling links apart without following them.
fn listing(dir: &Path) -> Result<Vec<(PathBuf, Found)>, String> {
    let entries = std::fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    entries
        .map(|entry| {
            let entry = entry.map_err(|e| format!("{}: {e}", dir.display()))?;
            let path = entry.path();
            let found = if super::fs_util::is_link(&path) {
                Found::Link
            } else if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                Found::Folder
            } else {
                Found::File
            };
            Ok((path, found))
        })
        .collect()
}

// Writes an opened file's bytes into a new file with the same modified time, giving the bytes copied.
fn copy_open(mut from: std::fs::File, into: &Path) -> std::io::Result<u64> {
    let mut out = std::fs::File::create_new(into)?;
    let bytes = std::io::copy(&mut from, &mut out)?;
    if let Ok(modified) = from.metadata().and_then(|meta| meta.modified()) {
        let _ = out.set_modified(modified);
    }
    Ok(bytes)
}

// Says why a file of the old data could not be copied, in plain words for the common causes.
fn copy_problem(path: &Path, error: &std::io::Error) -> String {
    match error.raw_os_error() {
        Some(32 | 33) => format!("another program is using {}", path.display()),
        Some(39 | 112) => "the drive is full".to_string(),
        _ => format!("{}: {error}", path.display()),
    }
}

// Copies a folder's files into another, read as the desktop user, skipping links and logs that fail, giving the bytes.
fn copy_tree(from: &Path, to: &Path, skipped: &mut Vec<PathBuf>) -> Result<u64, String> {
    let may_skip = |path: &Path| path.strip_prefix(from).is_ok_and(|rel| rel.starts_with(LOGS_NAME));
    let mut copied = 0u64;
    let mut stack = vec![(from.to_path_buf(), to.to_path_buf())];
    while let Some((source, target)) = stack.pop() {
        if super::fs_util::is_link(&source) {
            skipped.push(source);
            continue;
        }
        let entries = match as_owner(|| listing(&source)) {
            Ok(entries) => entries,
            Err(_) if may_skip(&source) => {
                skipped.push(source);
                continue;
            }
            Err(e) => return Err(e),
        };
        for (path, found) in entries {
            let into = target.join(path.file_name().unwrap_or_default());
            match found {
                Found::Link => skipped.push(path),
                Found::Folder => {
                    match std::fs::create_dir(&into) {
                        Ok(()) => {}
                        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && into.is_dir() => {}
                        Err(e) => return Err(format!("{}: {e}", into.display())),
                    }
                    stack.push((path, into));
                }
                Found::File => match as_owner(|| std::fs::File::open(&path)).and_then(|file| copy_open(file, &into)) {
                    Ok(bytes) => copied += bytes,
                    Err(_) if may_skip(&path) => {
                        let _ = std::fs::remove_file(&into);
                        skipped.push(path);
                    }
                    Err(e) => return Err(copy_problem(&path, &e)),
                },
            }
        }
    }
    Ok(copied)
}

// Points paths into the old folders, and on the user's subst drives, at the new ones in a folder's JSON files.
fn rewrite_paths(dir: &Path, moves: &[(PathBuf, &Path)]) -> usize {
    let text = |path: &Path| path.to_string_lossy().into_owned();
    let mut moves: Vec<(String, String)> = moves.iter().map(|(from, to)| (text(from), text(to))).collect();
    for (drive, folder) in super::process::subst_drives() {
        log::info!("[data] Paths on the subst drive {drive} are stored as {folder}, which the elevated launcher sees.");
        moves.push((drive, folder));
    }
    let mut changed = 0;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(next) = stack.pop() {
        for entry in std::fs::read_dir(&next).into_iter().flatten().flatten() {
            let path = entry.path();
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                stack.push(path);
            } else if json_file(&entry) && rewrite_file(&path, &moves) {
                changed += 1;
            }
        }
    }
    changed
}

// Tells whether a folder entry is a JSON store or its backup, small enough to read whole.
fn json_file(entry: &std::fs::DirEntry) -> bool {
    let name = entry.file_name().to_string_lossy().to_lowercase();
    let named = name.ends_with(".json") || name.ends_with(".json.bak");
    named && entry.metadata().is_ok_and(|meta| meta.is_file() && meta.len() <= LARGEST_REWRITE)
}

// Rewrites one JSON file's moved paths, keeping its layout style, and tells whether it changed.
fn rewrite_file(path: &Path, moves: &[(String, String)]) -> bool {
    let Ok(bytes) = std::fs::read(path) else {
        return false;
    };
    let Ok(mut value) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return false;
    };
    if !moved_strings(&mut value, moves) {
        return false;
    }
    let pretty = bytes.contains(&b'\n');
    let out = if pretty { serde_json::to_vec_pretty(&value) } else { serde_json::to_vec(&value) };
    match out.map_err(|e| e.to_string()).and_then(|out| super::fs_util::write_atomic(path, &out)) {
        Ok(()) => true,
        Err(e) => {
            log::warn!("[data] {} could not be rewritten: {e}", path.display());
            false
        }
    }
}

// Points every string in a JSON value that names a path in an old folder into its new folder, telling if any changed.
fn moved_strings(value: &mut serde_json::Value, moves: &[(String, String)]) -> bool {
    use serde_json::Value;
    match value {
        Value::String(text) => match moves.iter().find_map(|(from, to)| moved_path(text, from, to)) {
            Some(moved) => {
                *text = moved;
                true
            }
            None => false,
        },
        Value::Array(items) => items.iter_mut().fold(false, |any, item| moved_strings(item, moves) | any),
        Value::Object(map) => map.values_mut().fold(false, |any, item| moved_strings(item, moves) | any),
        _ => false,
    }
}

// Gives a path in the old folder with the new folder in its place, comparing without case or slash style.
fn moved_path(text: &str, from: &str, to: &str) -> Option<String> {
    let (lead, rest) = match text.strip_prefix(r"\\?\") {
        Some(rest) => (r"\\?\", rest),
        None => ("", text),
    };
    let from = from.trim_end_matches(['\\', '/']);
    let same = |a: char, b: char| {
        let slash = |c: char| c == '/' || c == '\\';
        (slash(a) && slash(b)) || a.to_lowercase().eq(b.to_lowercase())
    };
    let mut chars = rest.char_indices();
    for wanted in from.chars() {
        let (_, got) = chars.next()?;
        if !same(got, wanted) {
            return None;
        }
    }
    let tail = chars.next().map_or("", |(at, _)| &rest[at..]);
    if from.is_empty() || !(tail.is_empty() || tail.starts_with(['\\', '/'])) {
        return None;
    }
    Some(format!("{lead}{}{tail}", to.trim_end_matches(['\\', '/'])))
}

// ------------ Moved Install ------------
// Setup moves an older per-user install to the one all users share and records it in migration.json, on trial. Once a
// version runs healthy the move is done: the old app files go as their user, and after 7 days the old data folders.

const MOVE_RECORD: &str = "migration.json";
const MOVE_ON_TRIAL: &str = "trial";
const MOVE_DONE: &str = "done";
const PARKED_SUFFIX: &str = ".migrated";
const OLD_FOLDERS_AFTER: Duration = Duration::from_secs(7 * 24 * 60 * 60);
const OLD_INSTALL_RECORD: &str = "install-manifest.json";
const OLD_INSTALL_LEFTOVERS: [&str; 6] =
    ["uninstall.exe", ".update-state.json", ".update-trial.json", ".staged", ".backup", OLD_INSTALL_RECORD];
const OLD_GAMES: &str = "games";
const PER_USER_ENTRY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\Peebify Launcher";

type Record = serde_json::Map<String, serde_json::Value>;

// Reads the desktop user's move record and where it lives, or nothing when setup moved no install for them.
fn move_record() -> Option<(PathBuf, Record)> {
    let path = locked_root()?.join(MOVE_RECORD);
    let bytes = std::fs::read(&path).ok()?;
    let record = serde_json::from_slice::<serde_json::Value>(&bytes).ok()?.as_object()?.clone();
    Some((path, record))
}

// Returns a text field of a move record.
fn field<'a>(record: &'a Record, key: &str) -> Option<&'a str> {
    record.get(key).and_then(serde_json::Value::as_str)
}

// Writes a move record back in place, keeping every field setup wrote.
fn save_move(path: &Path, record: &Record) {
    let written = serde_json::to_vec_pretty(record)
        .map_err(|e| e.to_string())
        .and_then(|bytes| super::fs_util::write_atomic(path, &bytes));
    if let Err(e) = written {
        log::warn!("[move] The move record could not be updated: {e}");
    }
}

// Tells whether the move to this version is still on trial, so a version that keeps failing puts the old one back.
pub(crate) fn move_on_trial(version: &str) -> bool {
    move_record().is_some_and(|(_, record)| {
        field(&record, "state") == Some(MOVE_ON_TRIAL) && field(&record, "to") == Some(version)
    })
}

// Tells whether a move waits for a healthy start to be done.
pub(crate) fn move_waiting() -> bool {
    move_record().is_some_and(|(_, record)| field(&record, "state") == Some(MOVE_ON_TRIAL))
}

// Marks a move on trial done now that the version it moved to runs healthy, then tidies what it left.
pub(crate) fn settle_move() {
    if !platform::is_elevated() {
        return;
    }
    let Some((path, mut record)) = move_record() else {
        return;
    };
    if field(&record, "state") == Some(MOVE_ON_TRIAL) {
        record.insert("state".into(), MOVE_DONE.into());
        record.insert("doneAt".into(), jiff::Timestamp::now().to_string().into());
        save_move(&path, &record);
        log::info!("[move] The move from {} is done.", field(&record, "oldInstall").unwrap_or("?"));
    }
    tidy_move();
}

// Tells whether the old data folders may go: 7 days after the move was done, and never while they hold the only copy.
fn old_folders_due(done_at: Option<&str>, now: jiff::Timestamp, unread: bool) -> bool {
    let done_at = done_at.and_then(|at| at.parse::<jiff::Timestamp>().ok());
    let aged = done_at.is_some_and(|at| {
        let age = std::time::Duration::try_from(now.duration_since(at)).unwrap_or_default();
        age >= OLD_FOLDERS_AFTER
    });
    aged && !unread
}

// Clears what a finished move left: the old install's app files at once, its old data folders 7 days later.
pub(crate) fn tidy_move() {
    if !platform::is_elevated() {
        return;
    }
    let Some((path, mut record)) = move_record().filter(|(_, record)| field(record, "state") == Some(MOVE_DONE)) else {
        return;
    };
    let old = field(&record, "oldInstall").map(PathBuf::from);
    let flag = |record: &Record, key: &str| record.get(key).and_then(serde_json::Value::as_bool) == Some(true);
    if let Some(old) = old.as_deref().filter(|_| !flag(&record, "oldFilesRemoved")) {
        let parked = field(&record, "migratedExe").unwrap_or_default().to_string();
        if remove_old_install(old, &parked) {
            record.insert("oldFilesRemoved".into(), true.into());
            save_move(&path, &record);
        }
    }
    let due = old_folders_due(field(&record, "doneAt"), jiff::Timestamp::now(), old_data_unread().is_some());
    if !due || flag(&record, "oldFoldersRemoved") {
        return;
    }
    let exe = field(&record, "migratedExe").and_then(|name| name.strip_suffix(PARKED_SUFFIX)).unwrap_or_default();
    if per_user_install_left(old.as_deref(), exe) {
        log::info!("[move] An install from an older version is still there, so its old data folders stay.");
        return;
    }
    remove_old_folders();
    record.insert("oldFoldersRemoved".into(), true.into());
    save_move(&path, &record);
}

// Tells whether an install from an older version is left for the desktop user: its exe, or its Installed apps entry.
fn per_user_install_left(old: Option<&Path>, exe: &str) -> bool {
    let entry = platform::user_registry().is_ok_and(|hive| hive.open_subkey(PER_USER_ENTRY).is_ok());
    let default = local_app_data().map(|dir| dir.join("Programs").join("Peebify Launcher"));
    let has_exe = |dir: &Path| !exe.is_empty() && dir.join(exe).is_file();
    entry || old.is_some_and(has_exe) || default.as_deref().is_some_and(has_exe)
}

// Gives the folder an old install's record names, or nothing for a path that leaves the folder or enters its games.
fn listed_in(old: &Path, rel: &str) -> Option<PathBuf> {
    use std::path::Component;
    let rel = Path::new(rel);
    let plain = rel.components().all(|part| matches!(part, Component::Normal(_)));
    let first = rel.components().next().map(|part| part.as_os_str().to_string_lossy().to_lowercase());
    (plain && first.is_some_and(|first| first != OLD_GAMES)).then(|| old.join(rel))
}

// Deletes the old install's app files as its user, never its games folder, and tells whether none are left.
fn remove_old_install(old: &Path, parked: &str) -> bool {
    if !old.exists() {
        return true;
    }
    if !clearable(old) {
        log::warn!("[move] {} is not a folder the launcher clears, so the old install stays.", old.display());
        return true;
    }
    let record = std::fs::read(old.join(OLD_INSTALL_RECORD)).ok();
    let listed: Vec<String> = record
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        .and_then(|manifest| manifest.get("files")?.as_array().cloned())
        .map(|files| files.iter().filter_map(|file| file.as_str().map(str::to_string)).collect())
        .unwrap_or_default();
    let mut paths: Vec<PathBuf> = listed.iter().filter_map(|rel| listed_in(old, rel)).collect();
    paths.extend(listed_in(old, parked));
    paths.extend(OLD_INSTALL_LEFTOVERS.iter().filter_map(|name| listed_in(old, name)));
    let removed = platform::as_desktop_user(|| {
        let mut left = 0usize;
        for path in &paths {
            if std::fs::symlink_metadata(path).is_err() {
                continue;
            }
            let gone = if path.is_dir() && !super::fs_util::is_link(path) {
                remove_tree(path)
            } else {
                !super::fs_util::is_link(path) && std::fs::remove_file(path).is_ok()
            };
            if gone {
                super::fs_util::remove_empty_parents(path, old);
            } else {
                left += 1;
            }
        }
        let _ = std::fs::remove_dir(old);
        left
    });
    match removed {
        Some(0) => {
            log::info!("[move] The old install's app files in {} were removed.", old.display());
            true
        }
        Some(left) => {
            log::warn!("[move] {left} of the old install's files in {} stay, the next start retries.", old.display());
            false
        }
        None => {
            log::info!("[move] The old install's files change only with their user's rights, the next start retries.");
            false
        }
    }
}

// Deletes the old data folder and web cache as their user, keeping one that a setting still points into.
fn remove_old_folders() {
    let config = user_data_dir().and_then(|data| std::fs::read(data.join("launcher-config.json")).ok());
    let config = config.and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok());
    let old_cache = local_app_data().map(|dir| dir.join(IDENTIFIER));
    for dir in [old_data_dir(), old_cache].into_iter().flatten() {
        if !dir.exists() {
            continue;
        }
        if !clearable(&dir) {
            log::warn!("[move] {} is not a folder the launcher clears, so it stays.", dir.display());
            continue;
        }
        if config.as_ref().is_some_and(|config| points_into(config, &dir.to_string_lossy())) {
            log::info!("[move] A setting still points into {}, so it stays.", dir.display());
            continue;
        }
        match platform::as_desktop_user(|| remove_tree(&dir)) {
            Some(true) => log::info!("[move] The old folder {} was removed, 7 days after the move.", dir.display()),
            Some(false) => log::warn!("[move] Parts of the old folder {} stay.", dir.display()),
            None => log::info!("[move] {} changes only with its user's rights, so it stays.", dir.display()),
        }
    }
}

// Tells whether any text in a settings value names a path in a folder.
fn points_into(value: &serde_json::Value, dir: &str) -> bool {
    use serde_json::Value;
    match value {
        Value::String(text) => super::fs_util::is_same_or_inside(text, dir),
        Value::Array(items) => items.iter().any(|item| points_into(item, dir)),
        Value::Object(map) => map.values().any(|item| points_into(item, dir)),
        _ => false,
    }
}

// Tells whether a folder may be cleared: a real, named folder that is no protected root and holds nothing of ours.
fn clearable(dir: &Path) -> bool {
    let text = |path: &Path| path.to_string_lossy().into_owned();
    let protected = [program_files(), Some(windows_dir()), profile_dir(), roaming_app_data(), local_app_data()];
    let protected = protected.into_iter().flatten().any(|root| super::fs_util::same_path(&text(&root), &text(dir)));
    let ours = [exe_dir(), user_data_dir()];
    let inside = |inner: PathBuf| super::fs_util::is_same_or_inside(&text(&inner), &text(dir));
    let holds_ours = ours.into_iter().flatten().any(inside);
    dir.is_absolute()
        && dir.file_name().is_some()
        && !super::fs_util::is_link(dir)
        && dir.is_dir()
        && !protected
        && !holds_ours
}

// Deletes a folder's contents as found, leaving links and the folders holding them, and tells whether it is gone.
fn remove_tree(dir: &Path) -> bool {
    if super::fs_util::is_link(dir) {
        return false;
    }
    let mut clear = true;
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        clear &= if super::fs_util::is_link(&path) {
            false
        } else if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            remove_tree(&path)
        } else {
            std::fs::remove_file(&path).is_ok()
        };
    }
    clear && std::fs::remove_dir(dir).is_ok()
}

// ------------ Native UI ------------
// Starts the native UI thread and its hang watch, posts jobs to it and shuts it down.
// Holds the launcher's exit, a restart or a Windows sign out until the main thread has run the exit sequence.

const READY_WAIT: Duration = Duration::from_secs(2);
const SESSION_END_WAIT: Duration = Duration::from_secs(5);

static RUNNING: OnceLock<Running> = OnceLock::new();
static UP: AtomicBool = AtomicBool::new(false);
static EXITING: AtomicBool = AtomicBool::new(false);
static SESSION_ENDING: AtomicBool = AtomicBool::new(false);
static EXIT: Latch = Latch::new();

// Starts the UI thread with the views, the second-start window and the tray, then the hang watch.
pub(crate) fn start(host: &App) {
    let host = host.clone();
    peebify_ui::procedure::on_session_end(session_ending);
    let started = peebify_ui::thread::start(move |ui| {
        crate::views::start(&host);
        platform::listen(ui, host);
        tray::prepare(ui);
        UP.store(true, Ordering::SeqCst);
    });
    if let Some(running) = started {
        running.wait_ready(READY_WAIT);
        let _ = RUNNING.set(running);
        process::start();
    }
}

// Tells whether the UI thread has started and built its windows.
pub(crate) fn up() -> bool {
    UP.load(Ordering::SeqCst)
}

// Runs a job on the UI thread, dropping it when the thread never started.
pub(crate) fn post(job: impl FnOnce(&mut Ui) + Send + 'static) {
    if let Some(running) = RUNNING.get() {
        running.poster().post(job);
    }
}

// Marks that the launcher has started leaving.
pub(crate) fn begin_exit() {
    EXITING.store(true, Ordering::SeqCst);
}

// Tells whether the launcher has started leaving.
pub(crate) fn exiting() -> bool {
    EXITING.load(Ordering::SeqCst)
}

// Asks for the exit sequence when Windows signs out and holds the sign out a few seconds for it.
fn session_ending() {
    log::info!("Windows is signing out or shutting down; running the exit sequence first.");
    SESSION_ENDING.store(true, Ordering::SeqCst);
    request_exit(0);
    std::thread::sleep(SESSION_END_WAIT);
}

// Removes the tray icon, stops the UI thread within the time given and releases the single-instance claim.
pub(crate) fn shutdown(within: Duration) {
    tray::remove();
    if SESSION_ENDING.load(Ordering::SeqCst) {
        platform::release();
        return;
    }
    if let Some(running) = RUNNING.get() {
        if !running.stop(within) {
            log::warn!("The native UI thread did not shut down within {} ms.", within.as_millis());
        }
    }
    platform::release();
}

// ------------ Exit Latch ------------
// The main thread waits here until something asks the launcher to end. The first ask decides the exit code and whether
// the exe starts again; later asks change nothing.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Asked {
    code: i32,
    relaunch: bool,
}

struct Latch {
    asked: Mutex<Option<Asked>>,
    set: Condvar,
}

impl Latch {
    // Creates a latch that nothing has asked yet.
    const fn new() -> Latch {
        Latch { asked: Mutex::new(None), set: Condvar::new() }
    }

    // Locks the latch's answer, carrying on even if a holder panicked.
    fn held(&self) -> MutexGuard<'_, Option<Asked>> {
        self.asked.lock().unwrap_or_else(PoisonError::into_inner)
    }

    // Records the exit code and restart wish and wakes the waiter, ignoring every ask after the first.
    fn ask(&self, code: i32, relaunch: bool) {
        let mut asked = self.held();
        if asked.is_none() {
            *asked = Some(Asked { code, relaunch });
            self.set.notify_all();
        }
    }

    // Blocks until something asks the launcher to end, then returns that ask.
    fn wait(&self) -> Asked {
        let mut asked = self.held();
        loop {
            if let Some(done) = *asked {
                return done;
            }
            asked = self.set.wait(asked).unwrap_or_else(PoisonError::into_inner);
        }
    }

    // Tells whether the first ask wanted the launcher to start again.
    fn relaunch(&self) -> bool {
        self.held().is_some_and(|asked| asked.relaunch)
    }
}

// Asks the launcher to exit with the given code.
pub(crate) fn request_exit(code: i32) {
    EXIT.ask(code, false);
}

// Asks the launcher to exit and start itself again.
pub(crate) fn request_restart() {
    EXIT.ask(0, true);
}

// Blocks the main thread until an exit is asked and returns its exit code.
pub(crate) fn wait_for_exit() -> i32 {
    EXIT.wait().code
}

// Tells whether the exit asked for a restart.
pub(crate) fn relaunch_wanted() -> bool {
    EXIT.relaunch()
}

// Returns the arguments for a restart without the one-shot flags: quit for update, after recovery and how it started.
pub(crate) fn relaunch_args(args: impl IntoIterator<Item = String>) -> Vec<String> {
    let one_shot =
        [platform::QUIT_FOR_UPDATE_FLAG, crate::AFTER_RECOVERY_FLAG, platform::FROM_TASK_FLAG, platform::ASKED_FLAG];
    args.into_iter().filter(|arg| !one_shot.contains(&arg.as_str())).collect()
}

// Starts the launcher again with this run's arguments when a restart was asked.
pub(crate) fn relaunch_if_wanted() {
    if !relaunch_wanted() {
        return;
    }
    let started = std::env::current_exe()
        .and_then(|exe| std::process::Command::new(exe).args(relaunch_args(std::env::args().skip(1))).spawn());
    if let Err(e) = started {
        log::warn!("The launcher could not start itself again: {e}");
    }
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use super::*;

    // ------------ Native UI Tests ------------
    // With no UI thread started, as in every test, a post is dropped and a shut-down is harmless and can be repeated.
    // The latch wakes its waiter with the first ask, and a relaunch leaves out the one-shot flags.

    #[test]
    fn a_post_is_dropped_and_a_shut_down_is_harmless_when_the_thread_never_started() {
        static RAN: AtomicBool = AtomicBool::new(false);
        assert!(!up());
        post(|_| RAN.store(true, Ordering::SeqCst));
        shutdown(Duration::ZERO);
        shutdown(Duration::ZERO);
        assert!(!RAN.load(Ordering::SeqCst));
        assert!(!up());
    }

    #[test]
    fn an_ask_wakes_the_waiter_with_its_code() {
        static LATCH: Latch = Latch::new();
        let waiter = std::thread::spawn(|| LATCH.wait());
        std::thread::sleep(Duration::from_millis(20));
        LATCH.ask(3, false);
        assert_eq!(waiter.join().unwrap(), Asked { code: 3, relaunch: false });
        assert!(!LATCH.relaunch());
    }

    #[test]
    fn a_second_ask_changes_nothing() {
        let latch = Latch::new();
        latch.ask(0, true);
        latch.ask(5, false);
        assert_eq!(latch.wait(), Asked { code: 0, relaunch: true });
        assert!(latch.relaunch());
    }

    // ------------ Data Move Tests ------------
    // Paths into the old folders are rewritten however they are spelt, the copy leaves links out, and the folders
    // follow the desktop user.

    #[test]
    fn a_path_in_an_old_folder_moves_to_the_new_one_however_it_is_spelt() {
        let from = r"C:\Users\Jörg\AppData\Roaming\Peebify Launcher";
        let to = r"C:\ProgramData\Peebify Launcher\users\S-1-5\data";
        let moved = |text: &str| moved_path(text, from, to);
        assert_eq!(moved(&format!(r"{from}\mods\XXMI")).unwrap(), format!(r"{to}\mods\XXMI"));
        assert_eq!(moved(r"c:/users/JÖRG/appdata/roaming/peebify launcher/mods").unwrap(), format!("{to}/mods"));
        assert_eq!(moved(r"\\?\C:\Users\Jörg\AppData\Roaming\Peebify Launcher\x").unwrap(), format!(r"\\?\{to}\x"));
        assert_eq!(moved(from).unwrap(), to);
        assert_eq!(moved(&format!(r"{from}\")).unwrap(), format!(r"{to}\"));
        assert_eq!(moved(r"C:\Users\Jörg\AppData\Roaming\Peebify Launcher2\x"), None, "only the whole folder name");
        assert_eq!(moved(r"D:\Games\Genshin Impact"), None, "a game's folder stays");
        assert_eq!(moved(r"C:\Users\Jörg"), None);
        assert_eq!(moved_path("anything", "", to), None);
    }

    #[test]
    fn every_json_file_gets_its_moved_paths_and_nothing_else_changes() {
        let dir = super::super::fs_util::TempDir::new("data-rewrite");
        let old = r"C:\Users\a\AppData\Roaming\Peebify Launcher";
        let new = r"C:\ProgramData\Peebify Launcher\users\S\data";
        let config = serde_json::json!({
            "behavior": { "modsPath": format!(r"{old}\mods\XXMI"), "zeta": 1, "alpha": [format!(r"{old}/shaders")] },
            "games": { "genshin": { "gamePath": r"D:\Games\Genshin Impact" } }
        });
        let pretty = serde_json::to_vec_pretty(&config).unwrap();
        dir.write("launcher-config.json", &pretty);
        dir.write("launcher-config.json.bak", &serde_json::to_vec(&config).unwrap());
        dir.write(r"mods\library.json", br#"{"root":"D:\\Mods"}"#);
        dir.write("notes.txt", old.as_bytes());
        dir.write("broken.json", b"{ not json");
        let moves = [(PathBuf::from(old), Path::new(new))];
        assert_eq!(rewrite_paths(dir.path(), &moves), 2);
        let read = |name: &str| std::fs::read(dir.path().join(name)).unwrap();
        let got: serde_json::Value = serde_json::from_slice(&read("launcher-config.json")).unwrap();
        assert_eq!(got["behavior"]["modsPath"], format!(r"{new}\mods\XXMI"));
        assert_eq!(got["behavior"]["alpha"][0], format!(r"{new}/shaders"));
        assert_eq!(got["games"]["genshin"]["gamePath"], r"D:\Games\Genshin Impact");
        let keys: Vec<&String> = got["behavior"].as_object().unwrap().keys().collect();
        assert_eq!(keys, ["modsPath", "zeta", "alpha"], "the order is kept");
        assert!(read("launcher-config.json").contains(&b'\n'), "a pretty file stays pretty");
        assert!(!read("launcher-config.json.bak").contains(&b'\n'));
        assert_eq!(read(r"mods\library.json"), br#"{"root":"D:\\Mods"}"#);
        assert_eq!(read("notes.txt"), old.as_bytes());
        assert_eq!(read("broken.json"), b"{ not json");
    }

    #[test]
    fn the_copy_takes_every_file_and_leaves_links_out() {
        let dir = super::super::fs_util::TempDir::new("data-copy");
        let from = dir.path().join("old");
        let to = dir.path().join("new");
        std::fs::create_dir_all(from.join("mods").join("XXMI")).unwrap();
        std::fs::write(from.join("launcher-config.json"), b"{}").unwrap();
        std::fs::write(from.join("mods").join("XXMI").join("d3d11.dll"), b"dll").unwrap();
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("secret.txt"), b"x").unwrap();
        let link = from.join("mods").join("linked");
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&link)
            .arg(&outside)
            .output()
            .is_ok_and(|out| out.status.success());
        std::fs::create_dir_all(to.join("mods")).unwrap();
        let mut skipped = Vec::new();
        assert_eq!(copy_tree(&from, &to, &mut skipped), Ok(5));
        assert_eq!(std::fs::read(to.join("mods").join("XXMI").join("d3d11.dll")).unwrap(), b"dll");
        assert_eq!(std::fs::read(to.join("launcher-config.json")).unwrap(), b"{}");
        assert!(from.join("launcher-config.json").is_file(), "the old folder is never changed");
        if made {
            assert_eq!(skipped, std::slice::from_ref(&link));
            assert!(!to.join("mods").join("linked").exists());
            let _ = std::fs::remove_dir(&link);
        }
    }

    #[test]
    fn a_file_in_use_stops_the_data_copy_but_is_left_out_of_the_logs() {
        let dir = super::super::fs_util::TempDir::new("data-in-use");
        let (from, to) = (dir.path().join("old"), dir.path().join("new"));
        std::fs::create_dir_all(from.join(LOGS_NAME)).unwrap();
        std::fs::create_dir_all(&to).unwrap();
        std::fs::write(from.join("kept.json"), b"{}").unwrap();
        let log = from.join(LOGS_NAME).join("busy.log");
        std::fs::write(&log, b"busy").unwrap();
        let held = std::fs::File::open(&log).unwrap();
        held.lock().unwrap();
        let mut skipped = Vec::new();
        assert_eq!(copy_tree(&from, &to, &mut skipped), Ok(2));
        assert_eq!(skipped, std::slice::from_ref(&log));
        assert!(!to.join(LOGS_NAME).join("busy.log").exists(), "no half copy is left behind");
        std::fs::remove_dir_all(&to).unwrap();
        std::fs::create_dir_all(&to).unwrap();
        let busy = from.join("busy.json");
        std::fs::write(&busy, b"busy").unwrap();
        let held = std::fs::File::open(&busy).unwrap();
        held.lock().unwrap();
        let refused = copy_tree(&from, &to, &mut skipped).unwrap_err();
        assert_eq!(refused, format!("another program is using {}", busy.display()));
    }

    #[test]
    fn old_folders_stay_until_a_week_after_the_move_and_while_their_data_is_unread() {
        let done: jiff::Timestamp = "2026-12-01T00:00:00Z".parse().unwrap();
        let days = |count: i64| done + jiff::SignedDuration::from_hours(24 * count);
        let at = done.to_string();
        assert!(!old_folders_due(None, days(8), false), "the move is not done");
        assert!(!old_folders_due(Some(&at), days(6), false));
        assert!(old_folders_due(Some(&at), days(8), false));
        assert!(!old_folders_due(Some(&at), days(8), true), "the only copy is never deleted");
    }

    #[test]
    fn an_old_folder_that_is_a_link_is_never_moved_or_read() {
        let dir = super::super::fs_util::TempDir::new("data-link");
        let real = dir.path().join("real");
        std::fs::create_dir_all(&real).unwrap();
        std::fs::write(real.join("secret.txt"), b"x").unwrap();
        let link = dir.path().join("linked");
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&link)
            .arg(&real)
            .output()
            .is_ok_and(|out| out.status.success());
        assert!(movable(&real));
        assert!(!movable(&dir.path().join("missing")));
        if made {
            assert!(!movable(&link));
            let to = dir.path().join("new");
            std::fs::create_dir_all(&to).unwrap();
            let mut skipped = Vec::new();
            assert_eq!(copy_tree(&link, &to, &mut skipped), Ok(0));
            assert_eq!(skipped, std::slice::from_ref(&link));
            assert!(!to.join("secret.txt").exists());
            let _ = std::fs::remove_dir(&link);
        }
    }

    #[test]
    fn a_folder_moves_whole_or_joins_what_its_new_place_holds() {
        let dir = super::super::fs_util::TempDir::new("move-over");
        let (from, to) = (dir.path().join("Mods"), dir.path().join("own").join("Mods"));
        dir.write("Mods/Verina/mod.ini", b"first");
        assert_eq!(move_over(&from, &to), Ok(()));
        assert!(to.join("Verina").join("mod.ini").is_file() && !from.exists(), "a new place takes the folder whole");
        dir.write("Mods/Verina v1.2/mod.ini", b"x");
        dir.write("Mods/Verina/mod.ini", b"second");
        dir.write("Mods/setup.log", b"old");
        dir.write("own/Mods/setup.log", b"new");
        assert_eq!(move_over(&from, &to), Ok(()));
        let text = |rel: &str| std::fs::read_to_string(to.join(rel)).unwrap();
        assert_eq!((text("Verina/mod.ini"), text("Verina (2)/mod.ini")), ("first".to_string(), "second".to_string()));
        assert_eq!((text("setup.log"), text("setup (2).log")), ("new".to_string(), "old".to_string()));
        assert!(to.join("Verina v1.2").is_dir() && !from.exists());
    }

    #[test]
    fn a_folder_in_use_stays_whole_where_it_was() {
        let dir = super::super::fs_util::TempDir::new("move-busy");
        let (from, to) = (dir.path().join("Mods"), dir.path().join("own").join("Mods"));
        let held = std::fs::File::open(dir.write("Mods/Verina/mod.ini", b"x")).unwrap();
        assert!(move_over(&from, &to).is_err());
        assert!(from.join("Verina").join("mod.ini").is_file() && !to.exists());
        drop(held);
    }

    #[test]
    fn the_folders_follow_the_desktop_user_and_wait_for_the_start_to_prepare_them() {
        assert!(old_data_dir().is_some_and(|dir| dir.ends_with(r"AppData\Roaming\Peebify Launcher")));
        assert!(profile_dir().is_some_and(|home| old_data_dir().unwrap().starts_with(home)));
        assert!(local_app_data_low().is_some_and(|dir| dir.ends_with("LocalLow")));
        assert_eq!(prepared_logs_dir(), None, "nothing is prepared before a start");
        if !platform::is_elevated() {
            assert_eq!(own_dir(), None, "without administrator rights everything is the player's already");
            assert_eq!(user_data_dir(), old_data_dir(), "a run without administrator rights keeps the old folder");
        }
        assert_eq!(staged(Path::new(r"C:\x"), DATA_NAME, STAGED), Path::new(r"C:\x\data.migrating"));
    }

    #[test]
    fn a_relaunch_drops_the_one_shot_flags_and_keeps_the_rest() {
        let args = ["--autostart", platform::QUIT_FOR_UPDATE_FLAG, "名前", "--x"];
        assert_eq!(relaunch_args(args.map(String::from)), ["--autostart", "名前", "--x"]);
        let started = [platform::FROM_TASK_FLAG, "--launch", "hsr", platform::ASKED_FLAG];
        assert_eq!(relaunch_args(started.map(String::from)), ["--launch", "hsr"]);
        assert!(relaunch_args(Vec::new()).is_empty());
    }

    // ------------ Moved Install Tests ------------
    // An old install's record never reaches outside its folder or into its games, a clean-up leaves links and games,
    // and the folders setup and the launcher share have the same names.

    #[test]
    fn an_old_install_record_reaches_only_its_own_app_files() {
        let old = Path::new(r"C:\Users\a\AppData\Local\Programs\Peebify Launcher");
        assert_eq!(listed_in(old, r"resources\7z.exe"), Some(old.join(r"resources\7z.exe")));
        assert_eq!(listed_in(old, "Peebify Launcher.exe.migrated"), Some(old.join("Peebify Launcher.exe.migrated")));
        assert_eq!(listed_in(old, r"games\Genshin Impact\x.dat"), None);
        assert_eq!(listed_in(old, r"Games\y"), None);
        assert_eq!(listed_in(old, r"..\elsewhere.txt"), None);
        assert_eq!(listed_in(old, r"C:\Windows\x.dll"), None);
        assert_eq!(listed_in(old, r"\x.dll"), None);
        assert_eq!(listed_in(old, ""), None);
    }

    #[test]
    fn a_clean_up_leaves_links_and_what_they_point_at() {
        let dir = super::super::fs_util::TempDir::new("moved-tree");
        let tree = dir.path().join("old");
        std::fs::create_dir_all(tree.join("a").join("b")).unwrap();
        std::fs::write(tree.join("a").join("b").join("x.txt"), b"x").unwrap();
        std::fs::write(tree.join("y.txt"), b"y").unwrap();
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("keep.txt"), b"k").unwrap();
        let link = tree.join("linked");
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&link)
            .arg(&outside)
            .output()
            .is_ok_and(|out| out.status.success());
        assert_eq!(remove_tree(&tree), !made);
        assert!(!tree.join("a").exists() && !tree.join("y.txt").exists());
        assert!(outside.join("keep.txt").is_file(), "a link is never followed");
        if made {
            assert!(link.exists() && tree.is_dir());
            let _ = std::fs::remove_dir(&link);
        }
    }

    #[test]
    fn a_setting_that_names_a_path_in_a_folder_keeps_it() {
        let dir = r"C:\Users\a\AppData\Roaming\Peebify Launcher";
        let game = r"c:/users/A/appdata/roaming/peebify launcher/g";
        let config = serde_json::json!({ "games": { "x": { "gamePath": game } } });
        assert!(points_into(&config, dir));
        assert!(!points_into(&serde_json::json!({ "p": r"C:\Users\a\AppData\Roaming\Peebify Launcher2" }), dir));
        assert!(!points_into(&serde_json::json!([1, true, null]), dir));
    }

    #[test]
    fn only_a_folder_of_its_own_is_cleared() {
        assert!(!clearable(Path::new(r"C:\")));
        assert!(!clearable(Path::new("relative")));
        for root in [program_files(), profile_dir(), roaming_app_data(), local_app_data()].into_iter().flatten() {
            assert!(!clearable(&root), "{}", root.display());
        }
        if let Some(exe) = exe_dir() {
            assert!(exe.parent().is_none_or(|parent| !clearable(parent)), "never a folder holding the launcher");
        }
        let dir = super::super::fs_util::TempDir::new("moved-clearable");
        assert!(clearable(dir.path()));
    }

    #[test]
    fn the_move_record_names_match_setup() {
        let install = include_str!("../../../../installer/src/install.rs");
        assert!(install.contains(&format!("pub const ON_TRIAL: &str = \"{MOVE_ON_TRIAL}\";")));
        assert!(install.contains("pub struct MoveRecord {") && install.contains("pub old_install: PathBuf,"));
        assert!(install.contains("pub migrated_exe: String,") && install.contains("pub to: String,"));
        assert!(install.contains(&format!("const DONE: &str = \"{MOVE_DONE}\";")));
        let host = include_str!("host.rs");
        for kept in ["oldFilesRemoved", "doneAt"] {
            assert!(install.contains(&format!("\"{kept}\".to_string()")), "{kept} spares an install kept in place");
            assert!(host.contains(&format!("&record, \"{kept}\")")), "{kept} is what the launcher reads");
        }
        let consts = include_str!("../../../../installer/src/consts.rs");
        assert!(consts.contains(&format!("pub const MIGRATION_NAME: &str = \"{MOVE_RECORD}\";")));
        assert!(consts.contains(&format!("pub const UNINSTALLED_NAME: &str = \"{UNINSTALLED}\";")));
        assert!(consts.contains(&format!("pub const MIGRATED_SUFFIX: &str = \"{PARKED_SUFFIX}\";")));
        assert!(consts.contains(&format!("pub const INSTALL_MANIFEST_NAME: &str = \"{OLD_INSTALL_RECORD}\";")));
        assert!(consts.contains(&format!("pub const GAMES_DIR_NAME: &str = \"{OLD_GAMES}\";")));
        assert!(consts.contains(&format!("pub const USERS_DIR_NAME: &str = \"{USERS_FOLDER}\";")));
        assert!(consts.contains(&format!("pub const DATA_NAME: &str = \"{DATA_NAME}\";")));
        assert!(consts.contains(&format!("pub const DATA_DIR_NAME: &str = \"{DATA_FOLDER}\";")));
        let (_, uninstall_key) = consts.split_once("pub const UNINSTALL_KEY: &str =").unwrap();
        assert!(uninstall_key.trim_start().starts_with(&format!("r\"{PER_USER_ENTRY}\";")));
    }
}
