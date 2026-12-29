// ------------ Steam And Shortcuts ------------
// For games that also exist on Steam: finding and launching the Steam copy, taking one over from Steam, and starting a
// game from outside the launcher through a non-Steam shortcut in each Steam user's library.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use peebify_helpers::common::section::Signal;
use regex_lite::Regex;
use serde_json::{json, Value};

use crate::backend::downloads::commands::queue_move;
use crate::backend::err_response;
use crate::backend::library::game_profiles::{self, GameProfile};
use crate::backend::library::{file_ops, updates};
use crate::backend::mods::upscalers::signed_by;
use crate::backend::system::fs_util::{drive_root, fmt_io, write_atomic};
use crate::backend::system::host::{self, App};
use crate::backend::system::platform::{self, LAUNCH_FLAG};
use crate::backend::system::process::{self, ProcessHandle, SpawnError};
use crate::backend::{known_profile_or_error, refusal_text};
use crate::views::text::{tv, Arg};

const STEAM_PROCESS: &str = "steam.exe";
const STEAM_SILENT: &str = "-silent";
const STEAM_POLL: Duration = Duration::from_millis(500);

// ------------ Steam Integration ------------
// For games that also exist on Steam. Detects whether an install came from Steam, finds steam.exe, and launches or
// uninstalls the game through it. Peebify installs, updates and repairs the Steam copy's files like any other install.

// Returns the game's Steam app id, or nothing when it is not on Steam.
pub fn app_id(profile: &GameProfile) -> Option<&'static str> {
    profile.steam_app_id
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SteamSignal {
    Marker(PathBuf),
    Library(PathBuf),
}

impl std::fmt::Display for SteamSignal {
    // Names the kind of evidence and its path, for the log.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Marker(path) => write!(f, "marker {}", path.display()),
            Self::Library(path) => write!(f, "library manifest {}", path.display()),
        }
    }
}

// Returns the Steam app id when the install came from Steam, else nothing.
pub fn detect(install_root: &Path, profile: &GameProfile) -> Option<String> {
    detect_signal(install_root, profile).map(|(app_id, _)| app_id)
}

// Returns the Steam app id and the evidence that the install came from Steam, else nothing.
pub fn detect_signal(install_root: &Path, profile: &GameProfile) -> Option<(String, SteamSignal)> {
    let expected = app_id(profile)?;
    let signal = matching_marker(install_root, profile, expected)
        .map(SteamSignal::Marker)
        .or_else(|| steam_library_manifest(install_root, expected).map(SteamSignal::Library))?;
    Some((expected.to_string(), signal))
}

// Returns the first app id file in the install that holds the expected Steam app id.
fn matching_marker(install_root: &Path, profile: &GameProfile, expected: &str) -> Option<PathBuf> {
    profile.steam_app_id_files.iter().find_map(|rel| {
        let path = rel.iter().fold(install_root.to_path_buf(), |p, part| p.join(part));
        std::fs::read_to_string(&path).is_ok_and(|body| body.trim() == expected).then_some(path)
    })
}

// Returns the Steam app id when the install sits in a Steam library that lists the game, so Steam updates it.
pub fn in_library(install_root: &Path, profile: &GameProfile) -> Option<String> {
    let expected = app_id(profile)?;
    steam_library_manifest(install_root, expected).map(|_| expected.to_string())
}

// Tells whether the install sits in a Steam library that no longer lists the game, as after an uninstall in Steam.
pub fn left_behind(install_root: &Path, profile: &GameProfile) -> bool {
    let in_steam = install_root
        .ancestors()
        .any(|dir| is_named(dir, "common") && dir.parent().is_some_and(|above| is_named(above, "steamapps")));
    in_steam && app_id(profile).is_some() && in_library(install_root, profile).is_none()
}

// Finds the Steam library manifest for the app above the install, when it owns that folder.
fn steam_library_manifest(install_root: &Path, expected: &str) -> Option<PathBuf> {
    let manifest = format!("appmanifest_{expected}.acf");
    let mut below: Option<&Path> = None;
    let mut dir = Some(install_root);
    while let Some(current) = dir {
        if is_named(current, "common") {
            if let Some(steamapps) = current.parent() {
                let path = steamapps.join(&manifest);
                if is_named(steamapps, "steamapps") && path.is_file() && manifest_owns_folder(&path, below) {
                    return Some(path);
                }
            }
        }
        below = Some(current);
        dir = current.parent();
    }
    None
}

// Tells whether the manifest's install folder matches, trusting it when either cannot be read.
fn manifest_owns_folder(manifest: &Path, folder: Option<&Path>) -> bool {
    let Some(folder) = folder.and_then(Path::file_name).and_then(|n| n.to_str()) else {
        return true;
    };
    let Ok(body) = std::fs::read_to_string(manifest) else {
        return true;
    };
    match manifest_install_dir(&body) {
        Some(dir) => dir.eq_ignore_ascii_case(folder),
        None => true,
    }
}

// Reads the install folder name from a Steam app manifest.
fn manifest_install_dir(body: &str) -> Option<&str> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r#"(?i)"installdir"\s*"([^"]*)""#).expect("static regex"));
    re.captures(body)?.get(1).map(|m| m.as_str())
}

// Tells whether the path's last part has the given name, ignoring case.
fn is_named(path: &Path, name: &str) -> bool {
    path.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.eq_ignore_ascii_case(name))
}

// Finds steam.exe from the desktop user's Steam registry keys, then the machine-wide one.
pub fn steam_exe() -> Option<PathBuf> {
    use winreg::enums::{HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_32KEY};
    use winreg::RegKey;

    let hkcu = crate::backend::system::platform::user_registry()
        .and_then(|user| user.open_subkey(r"Software\Valve\Steam"))
        .ok();
    if let Some(key) = hkcu {
        for value in ["SteamExe", "SteamPath"] {
            if let Ok(raw) = key.get_value::<String, _>(value) {
                if let Some(exe) = steam_exe_from(&raw) {
                    return Some(exe);
                }
            }
        }
    }

    let hklm = RegKey::predef(HKEY_LOCAL_MACHINE)
        .open_subkey_with_flags(r"SOFTWARE\Valve\Steam", KEY_READ | KEY_WOW64_32KEY)
        .ok()?;
    let raw = hklm.get_value::<String, _>("InstallPath").ok()?;
    steam_exe_from(&raw)
}

// Turns a registry path into steam.exe's path, or nothing when the file is not there.
fn steam_exe_from(raw: &str) -> Option<PathBuf> {
    let raw = raw.trim().replace('/', "\\");
    if raw.is_empty() {
        return None;
    }
    let path = PathBuf::from(&raw);
    let exe =
        if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("exe")) { path } else { path.join("steam.exe") };
    exe.is_file().then_some(exe)
}

// Starts the game through Steam with the given launch arguments, giving the steam.exe that hands it over when seen.
pub async fn launch(steam_exe: &Path, app_id: &str, args: &[String]) -> Result<Option<ProcessHandle>, String> {
    let mut argv = vec!["-applaunch".to_string(), app_id.to_string()];
    argv.extend_from_slice(args);
    spawn(steam_exe, argv).await
}

// Asks Steam to uninstall the game, which shows Steam's own prompt.
pub async fn request_uninstall(steam_exe: &Path, app_id: &str) -> Result<Option<ProcessHandle>, String> {
    spawn(steam_exe, vec![format!("steam://uninstall/{app_id}")]).await
}

// Runs steam.exe with the arguments from its own folder, always as the desktop's user, whatever the launcher runs as.
async fn spawn(steam_exe: &Path, args: Vec<String>) -> Result<Option<ProcessHandle>, String> {
    let exe = steam_exe.to_path_buf();
    let dir = exe.parent().unwrap_or(&exe).to_path_buf();
    host::spawn_blocking(move || process::start_as_user(&exe, &args, &dir).map_err(|e| e.message))
        .await
        .map_err(|e| e.to_string())?
}

// Opens one of the desktop user's Steam registry keys, the main one for an empty name.
fn steam_key(name: &str) -> Option<winreg::RegKey> {
    let path = format!(r"Software\Valve\Steam\{name}");
    platform::user_registry().and_then(|user| user.open_subkey(path.trim_end_matches('\\'))).ok()
}

// Reads a number from one of Steam's registry keys, zero when it is not there.
fn steam_number(key: &str, name: &str) -> u32 {
    steam_key(key).and_then(|key| key.get_value(name).ok()).unwrap_or(0)
}

// Tells whether Steam runs with an account signed in.
fn signed_in() -> bool {
    let running = (STEAM_PROCESS.to_string(), steam_number("ActiveProcess", "pid"));
    steam_number("ActiveProcess", "ActiveUser") != 0
        && process::snapshot_processes().is_some_and(|processes| processes.contains(&running))
}

// Waits until a check passes, telling whether it did within the time.
async fn until(limit: Duration, passed: impl Fn() -> bool) -> bool {
    let deadline = Instant::now() + limit;
    while !passed() {
        if Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(STEAM_POLL).await;
    }
    true
}

// ------------ Overlay Start ------------
// A Steam edition Peebify manages itself starts without Steam's update check or the publisher's launcher: a short-lived
// copy of Peebify loads Steam's overlay, which follows the programs that copy starts, and starts the game.

const OVERLAY_START_FLAG: &str = "--start-with-steam-overlay";
const OVERLAY_DLL: &str = "GameOverlayRenderer64.dll";
const OVERLAY_SIGNER: &str = "Valve Corp.";
const OVERLAY_START_WAIT: Duration = Duration::from_secs(30);
const OVERLAY_HAND_OVER: Duration = Duration::from_secs(2);
const STARTED_WITHOUT_OVERLAY: u32 = 0x2000_0001;
const STEAM_READY_WAIT: Duration = Duration::from_secs(60);

// Starts Steam out of sight when it is closed and waits a while for an account to be signed in.
pub async fn wake(steam_exe: &Path) {
    if signed_in() {
        return;
    }
    if !process::is_process_running(STEAM_PROCESS).await {
        log::info!("[steam] starting Steam, which the game's overlay needs");
        if let Err(e) = spawn(steam_exe, vec![STEAM_SILENT.to_string()]).await {
            log::warn!("[steam] Steam could not be started: {e}");
            return;
        }
    }
    if !until(STEAM_READY_WAIT, signed_in).await {
        log::warn!("[steam] no account signed in to Steam in time, so the game may start without its overlay");
    }
}

// Starts the game with Steam's overlay through a short-lived copy of Peebify, or says why it did not start.
pub fn start_with_overlay(steam_exe: &Path, app_id: &str, game: &Path, args: &[String]) -> Result<(), SpawnError> {
    let failed = |message: String| SpawnError { declined: false, message };
    let own = std::env::current_exe().map_err(|e| failed(format!("Could not find the launcher's own file ({e}).")))?;
    let cwd = game.parent().unwrap_or(game);
    let mut passed = vec![OVERLAY_START_FLAG.to_string()];
    passed.extend(start_request(steam_exe, app_id, game, args));
    let ended = |starter: ProcessHandle| starter.wait(OVERLAY_START_WAIT);
    let mut code = process::start_program(&own, &passed, cwd, &[], false).map(ended)?;
    if code == Some(process::ERROR_ELEVATION_REQUIRED) {
        code = process::elevation_required(&own, &passed, cwd, &[]).map(ended)?;
    }
    match code {
        Some(0) => log::info!("[steam] {} started with Steam's overlay", game.display()),
        Some(STARTED_WITHOUT_OVERLAY) => {
            log::warn!("[steam] {} started without Steam's overlay, which could not be loaded", game.display());
        }
        Some(code) => return Err(process::start_failed(game, code)),
        None => return Err(failed("Steam's overlay held up the start.".to_string())),
    }
    Ok(())
}

// Lists what a short-lived copy needs to start the game: its Steam app id, Steam's overlay, the game and its arguments.
fn start_request(steam_exe: &Path, app_id: &str, game: &Path, args: &[String]) -> Vec<String> {
    let text = |path: &Path| path.to_string_lossy().into_owned();
    let mut request = vec![app_id.to_string(), text(&steam_exe.with_file_name(OVERLAY_DLL)), text(game)];
    request.extend_from_slice(args);
    request
}

// Does the short-lived copy's work when this process was started as one, giving its exit code, or nothing otherwise.
pub(crate) fn overlay_start() -> Option<u32> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (flag, request) = args.split_first()?;
    if flag != OVERLAY_START_FLAG {
        return None;
    }
    Some(match start_hooked(request)? {
        Ok((child, hooked)) => {
            child.wait(OVERLAY_HAND_OVER);
            if hooked { 0 } else { STARTED_WITHOUT_OVERLAY }
        }
        Err(code) => code,
    })
}

// Starts the game a request names with the overlay loaded, telling whether it was, or nothing for a short request.
fn start_hooked(request: &[String]) -> Option<Result<(ProcessHandle, bool), u32>> {
    let [app_id, overlay, game, passed @ ..] = request else {
        return None;
    };
    for name in ["SteamAppId", "SteamGameId", "SteamOverlayGameId"] {
        std::env::set_var(name, app_id);
    }
    let hooked = load_overlay(Path::new(overlay));
    let game = Path::new(game);
    let started = process::start_child(game, passed, game.parent().unwrap_or(game), &[], 0);
    Some(started.map(|child| (child, hooked)))
}

// Loads Steam's overlay into this process, held open from the check of Valve's signature so it can't be swapped.
fn load_overlay(overlay: &Path) -> bool {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;
    use windows_sys::Win32::System::LibraryLoader::{LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};

    let held = std::fs::OpenOptions::new().read(true).share_mode(FILE_SHARE_READ).open(overlay);
    if held.is_err() || !signed_by(overlay, OVERLAY_SIGNER) {
        return false;
    }
    let path = process::wide_path(overlay);
    !unsafe { LoadLibraryExW(path.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) }.is_null()
}

// ------------ Steam Start ------------
// For a Steam edition that only runs when Steam started it: Steam runs Peebify's entry for the game, and that copy asks
// Windows for the game's rights, starts the game and stays until it ends, so Steam really is what started it.

const START_REQUEST_FILE: &str = "steam-start.json";
const STARTER_WAIT: Duration = Duration::from_secs(90);
const STARTER_GONE_WAIT: Duration = Duration::from_secs(15);
const STARTER_FAILED: u32 = 1;
const SHORTCUT_RUN_KIND: u64 = 0x0200_0000;

// Names the event that is there while Peebify waits for Steam to start the game.
fn start_event(id: &str) -> String {
    format!(r"Local\{}-steam-start-{id}", host::IDENTIFIER)
}

// Gives the id Steam runs Peebify's entry for the game by, adding the entry first when Steam has none.
pub async fn ready_to_start(app: &App, profile: &'static GameProfile, steam_exe: &Path) -> Result<u64, String> {
    let game = game_profiles::display_name(profile);
    let signed_out = || format!("{game} only starts through Steam, so sign in to Steam first.");
    let own = target(app, profile).await?;
    let entry = || {
        let user = steam_number("ActiveProcess", "ActiveUser").to_string();
        let folder = steam_exe.with_file_name("userdata").join(user);
        let contents = std::fs::read(SHORTCUTS_FILE.iter().fold(folder, |path, part| path.join(part))).ok()?;
        run_id(&contents, &own)
    };
    if !signed_in() {
        return Err(signed_out());
    }
    if let Some(run_id) = entry() {
        return Ok(run_id);
    }
    log::info!("[steam] restarting Steam once to add {game}, which only starts through it");
    let added = match close_steam(steam_exe).await {
        Ok(()) => add_entry(app, profile).await,
        Err(reply) if reply["code"] == STEAM_BUSY => {
            return Err(format!("{}, so {game} can't start through it yet.", refusal_text(&reply)));
        }
        Err(reply) => Err(refusal_text(&reply)),
    };
    reopen(steam_exe).await;
    added?;
    if !until(STEAM_READY_WAIT, signed_in).await {
        return Err(signed_out());
    }
    entry().ok_or_else(|| format!("{game} could not be added to Steam, which has to start it."))
}

// Has Steam start the game through Peebify's entry, waiting until it did or saying why it did not.
pub async fn start_from_steam(
    app: &App,
    profile: &GameProfile,
    (steam_exe, app_id): (&Path, &str),
    run_id: u64,
    game: &Path,
    args: &[String],
) -> Result<(), SpawnError> {
    use windows_sys::Win32::UI::WindowsAndMessaging::{AllowSetForegroundWindow, ASFW_ANY};

    let failed = |message: String| SpawnError { declined: false, message };
    let own = std::env::current_exe().map_err(|e| failed(format!("Could not find the launcher's own file ({e}).")))?;
    let own = own.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
    let starting = || {
        let processes = process::snapshot_with_parents();
        let mut copies = processes.iter().filter(|(name, pid, _)| *name == own && *pid != std::process::id());
        copies.any(|(_, pid, _)| under_steam(&processes, *pid))
    };
    until(STARTER_GONE_WAIT, || !starting()).await;

    let file = app.backend().user_data.join(START_REQUEST_FILE);
    write_atomic(&file, json!(start_request(steam_exe, app_id, game, args)).to_string().as_bytes()).map_err(failed)?;
    let _waiting = Signal::manual(&start_event(game_profiles::profile_id(profile)))
        .map_err(|code| failed(format!("Windows gave no signal for Steam's start (error {code}).")))?;
    // Windows opens its prompt behind other windows when what asks for it may not take the foreground.
    unsafe { AllowSetForegroundWindow(ASFW_ANY) };
    let mut result = match spawn(steam_exe, vec![format!("steam://rungameid/{run_id}")]).await {
        Ok(_) if until(STARTER_WAIT, || starting() || !file.exists()).await => Ok(()),
        Ok(_) => Err(failed("Steam did not start it.".to_string())),
        Err(e) => Err(failed(e)),
    };
    while result.is_ok() && file.exists() {
        if !starting() && file.exists() {
            let code = std::fs::read(&file).ok().and_then(|held| serde_json::from_slice::<u32>(&held).ok());
            result = Err(match code {
                Some(code) => process::start_failed(game, code),
                None => SpawnError { declined: true, message: "The permission prompt was declined.".to_string() },
            });
            break;
        }
        tokio::time::sleep(STEAM_POLL).await;
    }
    let _ = std::fs::remove_file(&file);
    result
}

// Does the work of the copy Steam started while Peebify waits for it, giving its exit code, or nothing otherwise.
pub(crate) fn steam_start() -> Option<u32> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [flag, id, ..] = args.as_slice() else {
        return None;
    };
    if flag != LAUNCH_FLAG || !process::named_event_exists(&start_event(id)) {
        return None;
    }
    if platform::is_elevated() {
        return Some(start_requested().unwrap_or(STARTER_FAILED));
    }
    if !under_steam(&process::snapshot_with_parents(), std::process::id()) {
        return None;
    }
    let own = std::env::current_exe().ok()?;
    let starter = process::elevation_required(&own, &args, own.parent().unwrap_or(&own), &[]);
    Some(starter.ok().and_then(|starter| starter.wait(Duration::MAX)).unwrap_or(STARTER_FAILED))
}

// Starts the game Peebify left a request for and stays until it ends, leaving Windows' error when it did not start.
fn start_requested() -> Option<u32> {
    let file = host::user_data_dir()?.join(START_REQUEST_FILE);
    let request: Vec<String> = serde_json::from_slice(&std::fs::read(&file).ok()?).ok()?;
    match start_hooked(&request)? {
        Ok((game, _)) => {
            let _ = std::fs::remove_file(&file);
            game.wait(Duration::MAX)
        }
        Err(code) => {
            let _ = write_atomic(&file, code.to_string().as_bytes());
            Some(code)
        }
    }
}

// Tells whether Steam is among the programs a process was started by, however far up.
fn under_steam(processes: &[(String, u32, u32)], pid: u32) -> bool {
    let entry = |pid: u32| processes.iter().find(|(_, other, _)| *other == pid);
    let above = std::iter::successors(entry(pid), |(_, _, parent)| entry(*parent));
    above.skip(1).take(processes.len()).any(|(name, _, _)| name == STEAM_PROCESS)
}

// Gives the id Steam runs the game's entry by, or nothing when a shortcuts file has no such entry.
fn run_id(contents: &[u8], target: &Target) -> Option<u64> {
    let top = parse(contents).ok()?;
    let (_, Node::Map(list)) = top.iter().find(|(name, _)| name.eq_ignore_ascii_case("shortcuts"))? else {
        return None;
    };
    let wanted = steam_entry(target);
    let entry = list.iter().find_map(|(_, node)| match node {
        Node::Map(entry) if same_start(entry, &wanted) => Some(entry),
        _ => None,
    })?;
    entry.iter().find_map(|(name, node)| match node {
        Node::Int(id) if name.eq_ignore_ascii_case("appid") => Some(u64::from(*id as u32) << 32 | SHORTCUT_RUN_KIND),
        _ => None,
    })
}

// ------------ Takeover ------------
// A linked Steam copy Peebify manages leaves Steam's library, so Steam stops updating it: with Steam closed (never in
// a game or a download) its record goes first, so a stop half-way is safe, then the folder moves out on its drive.

const TAKEOVER_RETRY: Duration = Duration::from_secs(60);
const STEAM_CLOSE_WAIT: Duration = Duration::from_secs(60);
const UPDATE_PAUSED: u32 = 0x200;
const UPDATE_STARTED: u32 = 0x400;
const APP_AT_WORK: u32 = 0x00FF_1940;
const STEAM_BUSY: &str = "steamBusy";
const STEAM_UNCHECKED: &str = "Steam could not be checked";

static TAKEOVERS: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());

struct TakeoverMark(&'static str);

impl TakeoverMark {
    // Marks the game as being taken over, or gives nothing when it already is.
    fn set(id: &'static str) -> Option<Self> {
        let mut marked = TAKEOVERS.lock();
        if marked.contains(&id) {
            return None;
        }
        marked.push(id);
        Some(Self(id))
    }
}

impl Drop for TakeoverMark {
    // Lets the game be taken over again.
    fn drop(&mut self) {
        TAKEOVERS.lock().retain(|id| *id != self.0);
    }
}

// Takes over every linked Steam copy that is still in Steam's library, once the window is up.
pub(crate) async fn take_over_linked(app: &App) {
    crate::backend::system::window::wait_for_renderer(app).await;
    for id in game_profiles::GAME_IDS {
        take_over(app, game_profiles::profile(id)).await;
    }
}

// Takes a linked Steam copy out of Steam's library now, or keeps trying in the background until it can.
pub(crate) async fn take_over(app: &App, profile: &'static GameProfile) {
    let id = game_profiles::profile_id(profile);
    let Some(mark) = Some(id).filter(|_| profile.steam_takeover).and_then(TakeoverMark::set) else {
        return;
    };
    let Some(mut in_the_way) = try_takeover(app, profile).await else {
        return;
    };
    log::info!("[steam] {id} stays in Steam's library for now: {in_the_way}");
    let app = app.clone();
    host::spawn(async move {
        let _mark = mark;
        loop {
            tokio::time::sleep(TAKEOVER_RETRY).await;
            match try_takeover(&app, profile).await {
                None => return,
                Some(reason) if reason != in_the_way => {
                    log::info!("[steam] {id} still stays in Steam's library: {reason}");
                    in_the_way = reason;
                }
                Some(_) => {}
            }
        }
    });
}

// Takes the game out of Steam's library and gives what is in the way, or nothing once there is no more to try.
async fn try_takeover(app: &App, profile: &'static GameProfile) -> Option<&'static str> {
    let id = game_profiles::profile_id(profile);
    let app_id = app_id(profile)?;
    let linked = app.backend().config.get(&format!("games.{id}.gamePath"));
    let root = PathBuf::from(linked.as_str().filter(|path| !path.is_empty())?);
    let looked_in = root.clone();
    let manifest = host::spawn_blocking(move || steam_library_manifest(&looked_in, app_id)).await.ok()??;

    let queue = &app.backend().engine.queue;
    if queue.is_busy() || queue.has_job_for(id) || file_ops::is_uninstalling(id) {
        return Some("a job is running");
    }
    if updates::busy_reason(app, id).await.is_some() || file_ops::running_refusal(app, profile).await.is_some() {
        return Some("a game or its launcher is running");
    }
    if process::is_process_running(STEAM_PROCESS).await {
        if let Some(reason) = host::spawn_blocking(steam_busy).await.unwrap_or(Some(STEAM_UNCHECKED)) {
            return Some(reason);
        }
    }
    let Some(new_root) = takeover_folder(profile, &root) else {
        log::warn!("[steam] {id} stays in Steam's library, since its drive has no free folder to move it to");
        return None;
    };
    let reply = queue_move(app, id, Box::pin(leave_library(app.clone(), profile, root, new_root, manifest))).await;
    if reply["code"] == STEAM_BUSY {
        return Some("Steam got busy");
    }
    if reply["success"] != Value::Bool(true) {
        log::warn!("[steam] {id} could not be taken out of Steam's library: {}", refusal_text(&reply));
    }
    None
}

// Closes Steam, drops its record of the game, moves the folder out and opens Steam again when it was open.
async fn leave_library(
    app: App,
    profile: &'static GameProfile,
    root: PathBuf,
    new_root: PathBuf,
    manifest: PathBuf,
) -> Value {
    let open = steam_exe().filter(|_| !steam_closed());
    let closed = match &open {
        Some(steam) => {
            log::info!("[steam] closing Steam to take {} out of its library", game_profiles::profile_id(profile));
            close_steam(steam).await
        }
        None => Ok(()),
    };
    let reply = match closed {
        Ok(()) => move_out(&app, profile, root, new_root, &manifest).await,
        Err(reply) if reply["code"] == STEAM_BUSY => return reply,
        Err(reply) => reply,
    };
    if profile.steam_start && reply["success"] == Value::Bool(true) {
        if let Err(e) = add_entry(&app, profile).await {
            log::warn!("[steam] {} gets its Steam entry at its first start: {e}", game_profiles::profile_id(profile));
        }
    }
    if let Some(steam) = open {
        reopen(&steam).await;
    }
    reply
}

// Asks Steam to close and waits until it has, or gives the refusal when it is busy or stays open.
async fn close_steam(steam: &Path) -> Result<(), Value> {
    if let Some(reason) = host::spawn_blocking(steam_busy).await.unwrap_or(Some(STEAM_UNCHECKED)) {
        return Err(json!({ "success": false, "error": reason, "code": STEAM_BUSY }));
    }
    if let Err(e) = spawn(steam, vec!["-shutdown".to_string()]).await {
        return Err(err_response(format!("Steam could not be asked to close: {e}")));
    }
    match until(STEAM_CLOSE_WAIT, steam_closed).await {
        true => Ok(()),
        false => Err(err_response("Steam did not close.")),
    }
}

// Opens Steam again out of sight.
async fn reopen(steam: &Path) {
    if let Err(e) = spawn(steam, vec![STEAM_SILENT.to_string()]).await {
        log::warn!("[steam] Steam could not be opened again: {e}");
    }
}

// Drops Steam's record of the game and moves its folder, putting the record back when the folder stayed.
async fn move_out(
    app: &App,
    profile: &'static GameProfile,
    root: PathBuf,
    new_root: PathBuf,
    manifest: &Path,
) -> Value {
    let record = match drop_record(&root, profile, manifest) {
        Ok(record) => record,
        Err(e) => return err_response(e),
    };
    let named = |path: &Path| Arg::Text(path.to_string_lossy().into_owned());
    let game = Arg::Text(game_profiles::display_name(profile).to_string());
    let said = tv("app.steamTakeover", &[("game", game), ("folder", named(&new_root))]);
    let reply = file_ops::run_move(app, profile, root.clone(), new_root, Some(said)).await;
    if reply["success"] != Value::Bool(true) && root.is_dir() {
        if let Err(e) = write_atomic(manifest, &record) {
            log::warn!("[steam] Steam's record {} could not be put back: {e}", manifest.display());
        }
    }
    reply
}

// Marks the install as the Steam edition, then removes Steam's record of it and gives what the record held.
fn drop_record(root: &Path, profile: &GameProfile, manifest: &Path) -> Result<Vec<u8>, String> {
    let app_id = app_id(profile).ok_or("The game is not on Steam.")?;
    if matching_marker(root, profile, app_id).is_none() {
        let parts = profile.steam_app_id_files.first().ok_or("The game has no Steam edition file.")?;
        write_atomic(&parts.iter().fold(root.to_path_buf(), |path, part| path.join(part)), app_id.as_bytes())?;
    }
    let failed = |e: std::io::Error| fmt_io(&format!("Could not remove Steam's record {}", manifest.display()), &e);
    let record = std::fs::read(manifest).map_err(failed)?;
    std::fs::remove_file(manifest).map_err(failed)?;
    Ok(record)
}

// Picks a folder that does not exist yet on the game's own drive, one Peebify installs to where there is one.
fn takeover_folder(profile: &GameProfile, root: &Path) -> Option<PathBuf> {
    let drive = drive_root(&root.to_string_lossy())?;
    let name = game_profiles::install_folder_name(profile);
    let own = game_profiles::default_install_dirs(profile).into_iter().map(|(_, dir)| dir);
    let parents: Vec<PathBuf> = own
        .filter_map(|dir| dir.parent().map(Path::to_path_buf))
        .chain([Path::new(&drive).join(game_profiles::DRIVE_GAMES_DIR)])
        .filter(|dir| drive_root(&dir.to_string_lossy()).is_some_and(|other| other.eq_ignore_ascii_case(&drive)))
        .collect();
    let fits = |dir: &PathBuf| !dir.exists() && game_profiles::path_budget_error(dir, profile).is_none();
    let named = |name: &str| parents.iter().map(|parent| parent.join(name)).find(fits);
    named(&name).or_else(|| named(&format!("{name} (Steam)")))
}

// Tells whether no Steam process is left.
fn steam_closed() -> bool {
    process::snapshot_processes().is_some_and(|processes| processes.iter().all(|(name, _)| name != STEAM_PROCESS))
}

// Tells why Steam can't be closed right now, or nothing when it can.
fn steam_busy() -> Option<&'static str> {
    if !signed_in() {
        return Some("Steam is still starting");
    }
    if steam_number("", "RunningAppID") != 0 {
        return Some("Steam has a game running");
    }
    let steam = steam_exe()?;
    let at_work = |library: &PathBuf| {
        let entries = std::fs::read_dir(library).into_iter().flatten().flatten();
        let manifests = entries.map(|entry| entry.path()).filter(|p| p.extension().is_some_and(|ext| ext == "acf"));
        manifests.filter_map(|path| std::fs::read_to_string(path).ok()).any(|body| app_at_work(&body))
    };
    let libraries = library_folders(steam.parent().unwrap_or(&steam));
    libraries.iter().any(at_work).then_some("Steam is downloading")
}

// Lists the steamapps folder of every Steam library on this PC, Steam's own first.
fn library_folders(steam_root: &Path) -> Vec<PathBuf> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r#"(?i)"path"\s*"([^"]*)""#).expect("static regex"));
    let own = steam_root.join("steamapps");
    let listed = std::fs::read_to_string(own.join("libraryfolders.vdf")).unwrap_or_default();
    let others = re.captures_iter(&listed).map(|found| Path::new(&found[1].replace(r"\\", r"\")).join("steamapps"));
    let mut folders = vec![own];
    for other in others {
        if !folders.iter().any(|known| known.as_os_str().eq_ignore_ascii_case(other.as_os_str())) {
            folders.push(other);
        }
    }
    folders
}

// Tells whether a Steam app manifest says Steam runs the app or works on its files, a paused update not counting.
fn app_at_work(manifest: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r#"(?i)"StateFlags"\s*"(\d+)""#).expect("static regex"));
    let flags: u32 = re.captures(manifest).and_then(|found| found[1].parse().ok()).unwrap_or(0);
    flags & APP_AT_WORK != 0 || flags & (UPDATE_STARTED | UPDATE_PAUSED) == UPDATE_STARTED
}

// ------------ Game Shortcuts ------------
// Starting a game from outside the launcher: a non-Steam game in each Steam user's library, running the launcher with
// --launch and the game's id, and carrying the game's own icon when it is installed.

const SHORTCUTS_FILE: [&str; 2] = ["config", "shortcuts.vdf"];

struct Target {
    id: String,
    name: String,
    launcher: PathBuf,
    icon: PathBuf,
}

// Works out what a shortcut to the game runs and which icon it shows.
async fn target(app: &App, profile: &'static GameProfile) -> Result<Target, String> {
    let launcher = std::env::current_exe().map_err(|e| format!("Could not find the launcher's own file ({e})."))?;
    let launcher = PathBuf::from(crate::backend::system::fs_util::plain_path(&launcher));
    let id = game_profiles::profile_id(profile).to_string();
    let game = app.backend().game.clone();
    let icon = match game.resolve_install_root(&id, profile).await {
        Some(root) => Some(game_profiles::resolve_launch(&root, profile).0).filter(|exe| exe.is_file()),
        None => None,
    };
    let name = game_profiles::display_name(profile).to_string();
    Ok(Target { icon: icon.unwrap_or_else(|| launcher.clone()), id, name, launcher })
}

// Returns the arguments a shortcut passes the launcher to start the game.
fn launch_arguments(id: &str) -> String {
    format!("{LAUNCH_FLAG} {id}")
}

// ------------ Steam Library ------------
// Steam reads shortcuts.vdf when it starts and writes it back when it closes, so Steam has to be closed for the change
// to stay. A game already added with the same program and arguments is left alone.

// Lists every Steam user's shortcuts file on this PC.
fn shortcut_files(steam_root: &Path) -> Vec<PathBuf> {
    let Ok(users) = std::fs::read_dir(steam_root.join("userdata")) else {
        return Vec::new();
    };
    users
        .flatten()
        .filter(|user| user.file_name().to_string_lossy().chars().all(|c| c.is_ascii_digit()))
        .map(|user| user.path())
        .filter(|user| user.file_name().is_some_and(|name| name != "0") && user.join(SHORTCUTS_FILE[0]).is_dir())
        .map(|user| SHORTCUTS_FILE.iter().fold(user, |path, part| path.join(part)))
        .collect()
}

// Builds the Steam entry for the game, with the app id Steam itself would give it.
fn steam_entry(target: &Target) -> Vec<(String, Node)> {
    let exe = format!("\"{}\"", target.launcher.display());
    let start = format!("\"{}\"", target.launcher.parent().unwrap_or(Path::new("")).display());
    let app_id = (crc32(format!("{exe}{}", target.name).as_bytes()) | 0x8000_0000) as i32;
    let text = |value: &str| Node::Text(value.to_string());
    vec![
        ("appid".into(), Node::Int(app_id)),
        ("AppName".into(), text(&target.name)),
        ("Exe".into(), text(&exe)),
        ("StartDir".into(), text(&start)),
        ("icon".into(), text(&target.icon.to_string_lossy())),
        ("ShortcutPath".into(), text("")),
        ("LaunchOptions".into(), text(&launch_arguments(&target.id))),
        ("IsHidden".into(), Node::Int(0)),
        ("AllowDesktopConfig".into(), Node::Int(1)),
        ("AllowOverlay".into(), Node::Int(1)),
        ("OpenVR".into(), Node::Int(0)),
        ("Devkit".into(), Node::Int(0)),
        ("DevkitGameID".into(), text("")),
        ("DevkitOverrideAppID".into(), Node::Int(0)),
        ("LastPlayTime".into(), Node::Int(0)),
        ("FlatpakAppID".into(), text("")),
        ("tags".into(), Node::Map(Vec::new())),
    ]
}

// Tells whether two entries start the same program with the same arguments.
fn same_start(one: &[(String, Node)], other: &[(String, Node)]) -> bool {
    ["exe", "LaunchOptions"].iter().all(|key| text(one, key) == text(other, key))
}

// Adds the entry to a shortcuts file's contents, or gives nothing when the same game is already there.
fn with_entry(contents: Option<&[u8]>, entry: Vec<(String, Node)>) -> Result<Option<Vec<u8>>, String> {
    let mut top = match contents {
        Some(bytes) if !bytes.is_empty() => parse(bytes)?,
        _ => Vec::new(),
    };
    if !top.iter().any(|(name, node)| name.eq_ignore_ascii_case("shortcuts") && matches!(node, Node::Map(_))) {
        top.push(("shortcuts".to_string(), Node::Map(Vec::new())));
    }
    let Some(Node::Map(list)) = top.iter_mut().find(|(name, _)| name.eq_ignore_ascii_case("shortcuts")).map(|(_, n)| n)
    else {
        return Err("Steam's shortcuts file has no shortcut list.".to_string());
    };
    if list.iter().any(|(_, node)| matches!(node, Node::Map(other) if same_start(other, &entry))) {
        return Ok(None);
    }
    let next = list.iter().filter_map(|(name, _)| name.parse::<usize>().ok()).max().map_or(0, |last| last + 1);
    list.push((next.to_string(), Node::Map(entry)));
    Ok(Some(write(&top)))
}

// Adds the game to every Steam user's library, telling how many libraries got it.
fn add_to_libraries(steam_root: &Path, target: &Target) -> Result<usize, String> {
    let files = shortcut_files(steam_root);
    if files.is_empty() {
        return Err("No Steam account has signed in on this PC yet.".to_string());
    }
    let mut added = 0;
    for file in files {
        let contents = std::fs::read(&file).ok();
        let Some(updated) = with_entry(contents.as_deref(), steam_entry(target))? else {
            continue;
        };
        crate::backend::system::fs_util::write_atomic(&file, &updated)?;
        added += 1;
    }
    Ok(added)
}

// Adds the game to every Steam user's library while Steam is closed, telling how many libraries got it.
async fn add_entry(app: &App, profile: &'static GameProfile) -> Result<usize, String> {
    let steam_root = steam_exe().and_then(|exe| exe.parent().map(Path::to_path_buf));
    let steam_root = steam_root.ok_or("Steam isn't installed on this PC.")?;
    let target = target(app, profile).await?;
    host::spawn_blocking(move || add_to_libraries(&steam_root, &target)).await.map_err(|e| e.to_string())?
}

// Handles the Add to Steam command, refusing while Steam runs since it would overwrite the change.
pub(crate) async fn add_to_steam(app: &App, game_id: &str) -> Result<usize, String> {
    let profile = known_profile_or_error(app, Some(game_id)).map_err(|refusal| refusal_text(&refusal))?;
    if process::is_process_running("steam.exe").await {
        return Err(
            "Close Steam first, then add the game again. Steam rewrites its library when it closes.".to_string(),
        );
    }
    let name = game_profiles::display_name(profile);
    match add_entry(app, profile).await {
        Ok(count) => {
            log::info!("[shortcuts] added {name} to {count} Steam librar{}", if count == 1 { "y" } else { "ies" });
            Ok(count)
        }
        Err(e) => {
            log::warn!("[shortcuts] could not add {name} to Steam: {e}");
            Err(e)
        }
    }
}

// ------------ Moved Launcher ------------
// Once the launcher runs from the folder setup gave it, Peebify's Steam shortcuts to an earlier copy point here, once
// per exe, at a start with Steam closed. Each keeps its app id, so Steam keeps its art and play time.

const REPOINTED_FILE: &str = "steam-shortcuts-exe.txt";

// Points Peebify's Steam shortcuts that start another copy of the launcher at this exe, once for each exe.
pub(crate) async fn repoint_shortcuts(app: &App) {
    use crate::backend::system::platform;

    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let exe = PathBuf::from(crate::backend::system::fs_util::plain_path(&exe));
    if cfg!(debug_assertions) || !platform::is_elevated() || !platform::exe_protected(&exe) {
        return;
    }
    let record = app.backend().user_data.join(REPOINTED_FILE);
    let exe_text = exe.to_string_lossy().into_owned();
    if std::fs::read_to_string(&record).is_ok_and(|was| was.trim().eq_ignore_ascii_case(&exe_text)) {
        return;
    }
    if let Some(steam_root) = steam_exe().and_then(|steam| steam.parent().map(Path::to_path_buf)) {
        if process::is_process_running("steam.exe").await {
            log::info!("[shortcuts] Steam is running, so its Peebify shortcuts are checked at a later start.");
            return;
        }
        let target = exe.clone();
        match host::spawn_blocking(move || repoint_in_libraries(&steam_root, &target)).await {
            Ok(Ok(0)) => {}
            Ok(Ok(count)) => log::info!("[shortcuts] {count} Steam shortcut(s) now start {}", exe.display()),
            Ok(Err(e)) => {
                log::warn!("[shortcuts] Steam's shortcuts could not be pointed at this launcher: {e}");
                return;
            }
            Err(e) => {
                log::warn!("[shortcuts] Steam's shortcuts could not be checked: {e}");
                return;
            }
        }
    }
    if let Err(e) = crate::backend::system::fs_util::write_atomic(&record, exe_text.as_bytes()) {
        log::warn!("[shortcuts] The Steam shortcut check could not be recorded: {e}");
    }
}

// Points every Steam user's Peebify shortcuts at the exe, giving how many entries changed.
fn repoint_in_libraries(steam_root: &Path, exe: &Path) -> Result<usize, String> {
    let mut changed = 0;
    for file in shortcut_files(steam_root) {
        let Ok(contents) = std::fs::read(&file) else {
            continue;
        };
        let Some((updated, count)) = repointed(&contents, exe)? else {
            continue;
        };
        crate::backend::system::fs_util::write_atomic(&file, &updated)?;
        changed += count;
    }
    Ok(changed)
}

// Gives a shortcuts file with Peebify's entries for another launcher copy pointed at the exe, and how many, or nothing.
fn repointed(contents: &[u8], exe: &Path) -> Result<Option<(Vec<u8>, usize)>, String> {
    if contents.is_empty() {
        return Ok(None);
    }
    let mut top = parse(contents)?;
    let Some(Node::Map(list)) = top.iter_mut().find(|(name, _)| name.eq_ignore_ascii_case("shortcuts")).map(|(_, n)| n)
    else {
        return Ok(None);
    };
    let quoted = |path: &Path| format!("\"{}\"", path.display());
    let folder = exe.parent().unwrap_or(Path::new(""));
    let mut changed = 0;
    for (_, node) in list.iter_mut() {
        let Node::Map(entry) = node else {
            continue;
        };
        let Some(old) = text(entry, "exe").map(|old| PathBuf::from(old.trim().trim_matches('"'))) else {
            continue;
        };
        let launch = format!("{LAUNCH_FLAG} ");
        let ours = text(entry, "LaunchOptions").is_some_and(|options| options.starts_with(&launch));
        let same_name = old.file_name().zip(exe.file_name()).is_some_and(|(a, b)| a.eq_ignore_ascii_case(b));
        if !ours || !same_name || old.to_string_lossy().eq_ignore_ascii_case(&exe.to_string_lossy()) {
            continue;
        }
        let icon_was_exe = text(entry, "icon").is_some_and(|icon| Path::new(icon.trim_matches('"')) == old);
        set_text(entry, "exe", quoted(exe));
        set_text(entry, "StartDir", quoted(folder));
        if icon_was_exe {
            set_text(entry, "icon", exe.to_string_lossy().into_owned());
        }
        changed += 1;
    }
    Ok((changed > 0).then(|| (write(&top), changed)))
}

// Sets a text value in a shortcut by name, ignoring case as Steam does, adding it when missing.
fn set_text(entry: &mut Vec<(String, Node)>, name: &str, value: String) {
    match entry.iter_mut().find(|(key, _)| key.eq_ignore_ascii_case(name)) {
        Some((_, node)) => *node = Node::Text(value),
        None => entry.push((name.to_string(), Node::Text(value))),
    }
}

// ------------ Steam Shortcuts File ------------
// Steam's binary key-value format in shortcuts.vdf: a map is 0x00, its name, its entries and 0x08; text is 0x01, a
// name and zero-ended text; a number is 0x02, a name and four little-endian bytes. Floats and 64-bit numbers are kept.

#[derive(Clone, Debug, PartialEq)]
enum Node {
    Map(Vec<(String, Node)>),
    Text(String),
    Int(i32),
    Raw(u8, Vec<u8>),
}

const MAP: u8 = 0x00;
const TEXT: u8 = 0x01;
const INT: u8 = 0x02;
const FLOAT: u8 = 0x03;
const WIDE_INT: u8 = 0x07;
const END: u8 = 0x08;

// Reads a whole shortcuts file into its top-level entries.
fn parse(bytes: &[u8]) -> Result<Vec<(String, Node)>, String> {
    let mut at = 0;
    let entries = read_map(bytes, &mut at)?;
    Ok(entries)
}

// Reads map entries up to the map's end byte or the end of the file.
fn read_map(bytes: &[u8], at: &mut usize) -> Result<Vec<(String, Node)>, String> {
    let mut entries = Vec::new();
    while let Some(&kind) = bytes.get(*at) {
        *at += 1;
        if kind == END {
            return Ok(entries);
        }
        let name = read_text(bytes, at)?;
        let node = match kind {
            MAP => Node::Map(read_map(bytes, at)?),
            TEXT => Node::Text(read_text(bytes, at)?),
            INT => {
                let raw = take(bytes, at, 4)?;
                Node::Int(i32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]))
            }
            FLOAT => Node::Raw(kind, take(bytes, at, 4)?.to_vec()),
            WIDE_INT => Node::Raw(kind, take(bytes, at, 8)?.to_vec()),
            other => return Err(format!("Steam's shortcuts file has a value type Peebify doesn't know ({other})")),
        };
        entries.push((name, node));
    }
    Ok(entries)
}

// Reads zero-ended text and moves past its zero.
fn read_text(bytes: &[u8], at: &mut usize) -> Result<String, String> {
    let rest = bytes.get(*at..).unwrap_or_default();
    let end = rest.iter().position(|b| *b == 0).ok_or("Steam's shortcuts file ends in the middle of a name")?;
    *at += end + 1;
    Ok(String::from_utf8_lossy(&rest[..end]).into_owned())
}

// Takes the next few bytes, failing when the file ends first.
fn take<'a>(bytes: &'a [u8], at: &mut usize, count: usize) -> Result<&'a [u8], String> {
    let raw = bytes.get(*at..*at + count).ok_or("Steam's shortcuts file ends in the middle of a number")?;
    *at += count;
    Ok(raw)
}

// Writes top-level entries back in Steam's format, closing the file the way Steam does.
fn write(entries: &[(String, Node)]) -> Vec<u8> {
    let mut out = Vec::new();
    write_entries(&mut out, entries);
    out.push(END);
    out
}

// Writes each entry with its type byte and name, closing every nested map.
fn write_entries(out: &mut Vec<u8>, entries: &[(String, Node)]) {
    for (name, node) in entries {
        let kind = match node {
            Node::Map(_) => MAP,
            Node::Text(_) => TEXT,
            Node::Int(_) => INT,
            Node::Raw(kind, _) => *kind,
        };
        out.push(kind);
        out.extend(name.as_bytes());
        out.push(0);
        match node {
            Node::Map(children) => {
                write_entries(out, children);
                out.push(END);
            }
            Node::Text(text) => {
                out.extend(text.as_bytes());
                out.push(0);
            }
            Node::Int(value) => out.extend(value.to_le_bytes()),
            Node::Raw(_, raw) => out.extend(raw),
        }
    }
}

// Returns a text value from a shortcut by name, ignoring case as Steam does.
fn text<'a>(entry: &'a [(String, Node)], name: &str) -> Option<&'a str> {
    entry.iter().find_map(|(key, node)| match node {
        Node::Text(text) if key.eq_ignore_ascii_case(name) => Some(text.as_str()),
        _ => None,
    })
}

// Returns the CRC-32 of the bytes, which Steam builds a shortcut's app id from.
fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = !0u32;
    for byte in bytes {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = if crc & 1 == 1 { (crc >> 1) ^ 0xEDB8_8320 } else { crc >> 1 };
        }
    }
    !crc
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use super::*;

    // ------------ Steam Integration Tests ------------

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "peebify-steam-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn profile() -> GameProfile {
        GameProfile {
            steam_app_id: Some("3513350"),
            steam_app_id_files: &[&["Client", "steam_appid.txt"]],
            ..GameProfile::BLANK
        }
    }

    #[test]
    fn marker_signal_names_the_marker_file() {
        let root = scratch("marker");
        std::fs::create_dir_all(root.join("Client")).unwrap();
        std::fs::write(root.join("Client").join("steam_appid.txt"), "3513350\n").unwrap();
        let found = detect_signal(&root, &profile());
        assert_eq!(
            found,
            Some(("3513350".to_string(), SteamSignal::Marker(root.join("Client").join("steam_appid.txt"))))
        );
        assert_eq!(detect(&root, &profile()), Some("3513350".to_string()));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn library_signal_names_the_app_manifest() {
        let base = scratch("library");
        let steamapps = base.join("steamapps");
        let root = steamapps.join("common").join("Wuthering Waves");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(steamapps.join("appmanifest_3513350.acf"), "").unwrap();
        assert_eq!(
            detect_signal(&root, &profile()),
            Some(("3513350".to_string(), SteamSignal::Library(steamapps.join("appmanifest_3513350.acf"))))
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn library_signal_ignores_sibling_of_install_dir() {
        let base = scratch("sibling");
        let steamapps = base.join("steamapps");
        let steam_copy = steamapps.join("common").join("Wuthering Waves");
        let own_copy = steamapps.join("common").join("WuWa-Peebify");
        std::fs::create_dir_all(&steam_copy).unwrap();
        std::fs::create_dir_all(own_copy.join("Client")).unwrap();
        std::fs::write(
            steamapps.join("appmanifest_3513350.acf"),
            "\"AppState\"\n{\n\t\"appid\"\t\t\"3513350\"\n\t\"installdir\"\t\t\"Wuthering Waves\"\n}\n",
        )
        .unwrap();
        let manifest = steamapps.join("appmanifest_3513350.acf");
        assert_eq!(
            detect_signal(&steam_copy, &profile()),
            Some(("3513350".to_string(), SteamSignal::Library(manifest.clone())))
        );
        assert_eq!(
            detect_signal(&steam_copy.join("Client"), &profile()),
            Some(("3513350".to_string(), SteamSignal::Library(manifest)))
        );
        assert_eq!(detect_signal(&own_copy, &profile()), None);
        assert_eq!(detect_signal(&own_copy.join("Client"), &profile()), None);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn manifest_install_dir_is_case_insensitive_key() {
        assert_eq!(manifest_install_dir("\"AppState\" { \"InstallDir\" \"Game\" }"), Some("Game"));
        assert_eq!(manifest_install_dir("\"AppState\" { }"), None);
    }

    #[test]
    fn wrong_marker_and_no_manifest_is_not_steam() {
        let root = scratch("none");
        std::fs::create_dir_all(root.join("Client")).unwrap();
        std::fs::write(root.join("Client").join("steam_appid.txt"), "4162040").unwrap();
        assert_eq!(detect_signal(&root, &profile()), None);
        assert_eq!(detect(&root, &profile()), None);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn only_a_copy_steam_lists_is_in_its_library_and_a_marker_alone_is_not() {
        let base = scratch("in-library");
        let steamapps = base.join("steamapps");
        let root = steamapps.join("common").join("Wuthering Waves").join("Wuthering Waves Game");
        std::fs::create_dir_all(root.join("Client")).unwrap();
        std::fs::write(root.join("Client").join("steam_appid.txt"), "3513350").unwrap();
        assert_eq!(in_library(&root, &profile()), None);
        assert!(left_behind(&root, &profile()) && !left_behind(&base, &profile()));
        assert!(!left_behind(&root, &GameProfile::BLANK), "the game is not on Steam");
        assert!(detect(&root, &profile()).is_some());
        std::fs::write(steamapps.join("appmanifest_3513350.acf"), r#""installdir" "Wuthering Waves""#).unwrap();
        assert_eq!(in_library(&root, &profile()), Some("3513350".to_string()));
        assert!(!left_behind(&root, &profile()));
        let _ = std::fs::remove_dir_all(&base);
    }

    // ------------ Steam Start Tests ------------
    // Steam found however far up a process's parents, and the id Steam runs an entry by.

    #[test]
    fn steam_counts_as_what_started_a_process_however_far_up_it_is() {
        let row = |name: &str, pid: u32, parent: u32| (name.to_string(), pid, parent);
        let processes = [
            row("explorer.exe", 1, 900),
            row("steam.exe", 2, 1),
            row("peebify launcher.exe", 3, 2),
            row("peebify launcher.exe", 4, 3),
            row("game.exe", 5, 4),
            row("peebify launcher.exe", 6, 1),
            row("a.exe", 7, 8),
            row("b.exe", 8, 7),
            row("idle", 0, 0),
        ];
        for started in [3, 4, 5] {
            assert!(under_steam(&processes, started), "{started}");
        }
        for not in [0, 1, 2, 6, 7, 999] {
            assert!(!under_steam(&processes, not), "{not}");
        }
    }

    #[test]
    fn an_entry_runs_by_its_app_id_and_only_when_it_starts_this_game_here() {
        let file = with_entry(None, steam_entry(&target())).unwrap().unwrap();
        let app_id = crc32(b"\"C:\\Peebify\\Peebify Launcher.exe\"Honkai: Star Rail") | 0x8000_0000;
        assert_eq!(run_id(&file, &target()), Some(u64::from(app_id) << 32 | 0x0200_0000));
        assert_eq!(run_id(&file, &Target { id: "zzz".to_string(), ..target() }), None);
        assert_eq!(run_id(&file, &target_with(&old_path())), None);
        assert_eq!(run_id(&[], &target()), None);
    }

    #[test]
    fn a_start_request_names_the_app_the_overlay_and_the_game_before_its_arguments() {
        let steam = Path::new(r"C:\Steam\steam.exe");
        let request = start_request(steam, "4162040", Path::new(r"D:\Zenless\Game.exe"), &["-use-d3d12".to_string()]);
        let overlay = r"C:\Steam\GameOverlayRenderer64.dll";
        assert_eq!(request, ["4162040", overlay, r"D:\Zenless\Game.exe", "-use-d3d12"]);
        let written = json!(request).to_string();
        assert_eq!(serde_json::from_str::<Vec<String>>(&written).unwrap(), request);
        assert!(serde_json::from_str::<u32>(&written).is_err(), "a waiting request is not an error code");
        assert!(start_hooked(&request[..2]).is_none());
    }

    // ------------ Takeover Tests ------------
    // The record dropped only once the install is marked, a free folder on the same drive, and when Steam is at work.

    #[test]
    fn a_dropped_record_leaves_a_marked_install_steam_no_longer_lists() {
        let base = scratch("record");
        let steamapps = base.join("steamapps");
        let root = steamapps.join("common").join("Wuthering Waves");
        std::fs::create_dir_all(root.join("Client")).unwrap();
        let manifest = steamapps.join("appmanifest_3513350.acf");
        std::fs::write(&manifest, r#""installdir" "Wuthering Waves""#).unwrap();
        let record = drop_record(&root, &profile(), &manifest).unwrap();
        assert_eq!(record, br#""installdir" "Wuthering Waves""#);
        assert!(!manifest.exists() && in_library(&root, &profile()).is_none());
        assert_eq!(detect(&root, &profile()), Some("3513350".to_string()));
        assert!(drop_record(&root, &profile(), &manifest).is_err(), "a record that is gone can't be dropped");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_takeover_stays_on_the_drive_in_a_folder_that_is_not_there_yet() {
        let wuwa = game_profiles::profile("wuwa");
        let root = scratch("folder");
        let folder = takeover_folder(wuwa, &root).unwrap();
        let drive = |path: &Path| drive_root(&path.to_string_lossy()).map(|drive| drive.to_uppercase());
        assert_eq!(drive(&folder), drive(&root));
        assert!(!folder.exists());
        assert!(folder.file_name().unwrap().to_string_lossy().starts_with("Wuthering Waves"));
        let elsewhere = takeover_folder(wuwa, Path::new(r"Q:\SteamLibrary\steamapps\common\Wuthering Waves"));
        assert_eq!(elsewhere, Some(PathBuf::from(r"Q:\Peebify Games\Wuthering Waves")));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn steam_is_at_work_while_it_runs_or_updates_an_app_but_not_when_that_is_paused() {
        let flags = |flags: u32| app_at_work(&format!("\"AppState\"\n{{\n\t\"StateFlags\"\t\t\"{flags}\"\n}}"));
        for idle in [4, 6, 2 | 0x200 | 0x400] {
            assert!(!flags(idle), "{idle}");
        }
        for at_work in [4 | 0x40, 2 | 0x400, 2 | 0x100 | 0x400, 2 | 0x10_0000, 2 | 0x40_0000] {
            assert!(flags(at_work), "{at_work}");
        }
        assert!(!app_at_work(""));
    }

    #[test]
    fn every_steam_library_is_listed_once() {
        let root = scratch("libraries");
        std::fs::create_dir_all(root.join("steamapps")).unwrap();
        assert_eq!(library_folders(&root), [root.join("steamapps")]);
        let own = root.to_string_lossy().replace('\\', r"\\");
        let listed = format!(r#""0" {{ "path" "{own}" }} "1" {{ "path" "D:\\SteamLibrary" }}"#);
        std::fs::write(root.join("steamapps").join("libraryfolders.vdf"), listed).unwrap();
        assert_eq!(library_folders(&root), [root.join("steamapps"), PathBuf::from(r"D:\SteamLibrary\steamapps")]);
        let _ = std::fs::remove_dir_all(&root);
    }

    // ------------ Game Shortcuts Tests ------------
    // The Steam entry and its app id, and a game added once only.

    fn target() -> Target {
        Target {
            id: "hsr".to_string(),
            name: "Honkai: Star Rail".to_string(),
            launcher: PathBuf::from(r"C:\Peebify\Peebify Launcher.exe"),
            icon: PathBuf::from(r"C:\Games\StarRail.exe"),
        }
    }

    #[test]
    fn a_game_is_added_once_and_numbered_after_the_last_entry() {
        let first = with_entry(None, steam_entry(&target())).unwrap().unwrap();
        let top = super::parse(&first).unwrap();
        let Node::Map(list) = &top[0].1 else { panic!("no list") };
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].0, "0");
        let Node::Map(entry) = &list[0].1 else { panic!("no entry") };
        assert_eq!(super::text(entry, "LaunchOptions"), Some("--launch hsr"));
        assert_eq!(super::text(entry, "exe"), Some(r#""C:\Peebify\Peebify Launcher.exe""#));
        assert!(matches!(entry[0].1, Node::Int(id) if id < 0));
        assert_eq!(with_entry(Some(&first), steam_entry(&target())).unwrap(), None);
        let other = Target { id: "zzz".to_string(), ..target() };
        let second = with_entry(Some(&first), steam_entry(&other)).unwrap().unwrap();
        let Node::Map(list) = &super::parse(&second).unwrap()[0].1 else { panic!("no list") };
        assert_eq!(list.iter().map(|(name, _)| name.as_str()).collect::<Vec<_>>(), ["0", "1"]);
    }

    #[test]
    fn shortcuts_to_another_copy_of_the_launcher_move_to_this_one_and_keep_their_app_id() {
        let old = target_with(&old_path());
        let mut entry = steam_entry(&old);
        set_text(&mut entry, "icon", old.launcher.to_string_lossy().into_owned());
        let game = Target { id: "zzz".to_string(), ..old };
        let first = with_entry(None, entry).unwrap().unwrap();
        let file = with_entry(Some(&first), steam_entry(&game)).unwrap().unwrap();
        let stranger = vec![
            ("Exe".to_string(), Node::Text(r#""D:\Tools\Peebify Launcher.exe""#.to_string())),
            ("LaunchOptions".to_string(), Node::Text("-something".to_string())),
        ];
        let other = with_entry(Some(&file), stranger).unwrap().unwrap();
        let exe = Path::new(r"C:\Program Files\Peebify Launcher\Peebify Launcher.exe");
        let (moved, count) = repointed(&other, exe).unwrap().unwrap();
        assert_eq!(count, 2, "only Peebify's own entries move");
        let Node::Map(list) = &parse(&moved).unwrap()[0].1 else { panic!("no list") };
        let entry = |at: usize| match &list[at].1 {
            Node::Map(entry) => entry.clone(),
            _ => panic!("no entry"),
        };
        let first = entry(0);
        assert_eq!(text(&first, "exe"), Some(r#""C:\Program Files\Peebify Launcher\Peebify Launcher.exe""#));
        assert_eq!(text(&first, "StartDir"), Some(r#""C:\Program Files\Peebify Launcher""#));
        assert_eq!(text(&first, "icon"), Some(r"C:\Program Files\Peebify Launcher\Peebify Launcher.exe"));
        assert_eq!(text(&entry(1), "icon"), Some(r"C:\Games\StarRail.exe"), "a game's own icon stays");
        assert_eq!(first[0], steam_entry(&target_with(&old_path()))[0], "the app id is kept");
        assert_eq!(text(&entry(2), "exe"), Some(r#""D:\Tools\Peebify Launcher.exe""#));
        assert_eq!(repointed(&moved, exe).unwrap(), None, "a second pass changes nothing");
    }

    fn old_path() -> PathBuf {
        PathBuf::from(r"C:\Users\a\AppData\Local\Programs\Peebify Launcher\Peebify Launcher.exe")
    }

    fn target_with(launcher: &Path) -> Target {
        Target { launcher: launcher.to_path_buf(), ..target() }
    }

    // ------------ Steam Shortcuts File Tests ------------
    // A file read and written back unchanged, a new entry appended, and the checksum against a known value.

    fn sample() -> Vec<(String, Node)> {
        let entry = vec![
            ("appid".to_string(), Node::Int(-123)),
            ("AppName".to_string(), Node::Text("Game".to_string())),
            ("LastPlayTime".to_string(), Node::Raw(WIDE_INT, vec![1, 2, 3, 4, 5, 6, 7, 8])),
            ("tags".to_string(), Node::Map(Vec::new())),
        ];
        vec![("shortcuts".to_string(), Node::Map(vec![("0".to_string(), Node::Map(entry))]))]
    }

    #[test]
    fn a_file_reads_back_as_it_was_written() {
        let bytes = write(&sample());
        assert_eq!(&bytes[..11], b"\x00shortcuts\x00");
        assert!(bytes.ends_with(&[END, END, END, END]));
        assert_eq!(parse(&bytes).unwrap(), sample());
        assert_eq!(write(&parse(&bytes).unwrap()), bytes);
        assert_eq!(parse(&[]).unwrap(), Vec::new());
        assert!(parse(b"\x01name\x00no end").is_err());
        assert!(parse(b"\x09odd\x00").is_err());
    }

    #[test]
    fn a_shortcut_text_is_found_whatever_its_case() {
        let Node::Map(list) = &sample()[0].1 else { panic!() };
        let Node::Map(entry) = &list[0].1 else { panic!() };
        assert_eq!(text(entry, "appname"), Some("Game"));
        assert_eq!(text(entry, "exe"), None);
    }

    #[test]
    fn the_checksum_matches_the_standard_one() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(crc32(b""), 0);
    }
}
