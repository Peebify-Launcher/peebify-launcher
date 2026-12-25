// ------------ Windows Helpers ------------
// Windows plumbing for install and uninstall: shortcuts, the Installed apps entry, the desktop user and their hive, the
// launcher's tasks, closing Peebify processes, message boxes, elevation, locked folders and the drives they can be on.

use std::os::windows::io::{AsRawHandle, FromRawHandle, IntoRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use windows::core::{Interface, BSTR, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, E_OUTOFMEMORY, GENERIC_ALL, GENERIC_WRITE, HANDLE, HLOCAL, HWND,
    LPARAM, SYSTEMTIME, WAIT_OBJECT_0, WPARAM,
};
use windows::Win32::Storage::EnhancedStorage::PKEY_AppUserModel_ID;
use windows::Win32::Storage::FileSystem::{
    BusTypeAta, BusTypeAtapi, BusTypeNvme, BusTypeRAID, BusTypeSCM, BusTypeSas, BusTypeSata, BusTypeScsi,
    BusTypeSpaces, BusTypeUfs, GetDiskFreeSpaceExW, GetDriveTypeW, GetVolumeInformationW, DELETE, FILE_APPEND_DATA,
    FILE_DELETE_CHILD, FILE_WRITE_ATTRIBUTES, FILE_WRITE_DATA, FILE_WRITE_EA, STORAGE_BUS_TYPE,
    WRITE_DAC, WRITE_OWNER,
};
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemAlloc, CoTaskMemFree, CoUninitialize, IPersistFile,
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, STGM_READ,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::LibraryLoader::{SetDefaultDllDirectories, LOAD_LIBRARY_SEARCH_SYSTEM32};
use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::TaskScheduler::{ITaskFolder, ITaskService, TaskScheduler};
use windows::Win32::System::Threading::{
    CreateMutexW, GetExitCodeProcess, OpenProcess, QueryFullProcessImageNameW, TerminateProcess, WaitForSingleObject,
    PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
};
use windows::Win32::System::Variant::{VARIANT, VT_LPWSTR};
use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;
use windows::Win32::UI::Shell::{
    FOLDERID_CommonPrograms, FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Downloads, FOLDERID_Favorites,
    FOLDERID_LocalAppData, FOLDERID_Music, FOLDERID_Pictures, FOLDERID_Profile, FOLDERID_ProgramData,
    FOLDERID_ProgramFiles, FOLDERID_Programs, FOLDERID_RoamingAppData, FOLDERID_SavedGames, FOLDERID_Videos,
    FOLDERID_Windows, IShellLinkW, SHGetKnownFolderPath, ShellExecuteExW, ShellExecuteW, ShellLink, KF_FLAG_DEFAULT,
    SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, SLGP_RAWPATH,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindowThreadProcessId, IsWindowVisible, MessageBoxW, PostMessageW, SystemParametersInfoW, IDYES,
    MB_ICONERROR, MB_ICONINFORMATION, MB_ICONWARNING, MB_OK, MB_YESNO, MESSAGEBOX_RESULT, MESSAGEBOX_STYLE,
    SPI_GETCLIENTAREAANIMATION, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, WM_CLOSE,
};
use winreg::enums::{
    HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, HKEY_USERS, KEY_READ, KEY_SET_VALUE, KEY_WOW64_64KEY, KEY_WRITE,
};
use winreg::RegKey;

use crate::consts;
use crate::ilog::ilog;

// Limits DLL loading to System32 so planted DLLs beside setup are ignored, telling whether it worked.
pub fn restrict_dll_search() -> bool {
    unsafe { SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32) }.is_ok()
}

// Tells whether setup runs elevated, worked out once, answering no when the token cannot be read.
pub fn is_elevated() -> bool {
    static ELEVATED: OnceLock<bool> = OnceLock::new();
    *ELEVATED.get_or_init(|| {
        use windows::Win32::Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY};
        let Some(token) = current_token(TOKEN_QUERY) else {
            return false;
        };
        let mut elevation = TOKEN_ELEVATION::default();
        let mut returned = 0u32;
        let queried = unsafe {
            GetTokenInformation(
                HANDLE(token.as_raw_handle()),
                TokenElevation,
                Some(&mut elevation as *mut TOKEN_ELEVATION as *mut core::ffi::c_void),
                std::mem::size_of::<TOKEN_ELEVATION>() as u32,
                &mut returned,
            )
        };
        queried.is_ok() && elevation.TokenIsElevated != 0
    })
}

// Returns the System32 folder, falling back to the usual Windows path.
pub fn system32_dir() -> PathBuf {
    windows_dir().join("System32")
}

// Returns the Windows folder, falling back to the usual path.
pub fn windows_dir() -> PathBuf {
    known_folder(&FOLDERID_Windows)
        .or_else(|| std::env::var_os("SystemRoot").map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"))
}

// Creates a fresh, uniquely named folder for one run: in the temp folder, or locked in Windows' own when elevated.
pub fn create_run_dir(prefix: &str) -> Result<PathBuf, String> {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let name = format!("{prefix}-{}-{nanos}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
    let dir = run_base().join(name);
    let made = if is_elevated() { create_locked(&dir, ADMINS_LOCK) } else { std::fs::create_dir(&dir) };
    made.map_err(|e| format!("could not create {}: {e}", dir.display()))?;
    Ok(dir)
}

// Returns where run folders go: the temp folder, or Windows' Temp when elevated, where no user may change ours.
pub fn run_base() -> PathBuf {
    if is_elevated() {
        windows_dir().join("Temp")
    } else {
        std::env::temp_dir()
    }
}

// Shows a Windows message box with the given style and returns the button pressed.
fn message_box(title: &str, text: &str, style: MESSAGEBOX_STYLE) -> MESSAGEBOX_RESULT {
    unsafe { MessageBoxW(None, &HSTRING::from(text), &HSTRING::from(title), style) }
}

// Shows an error message box with an OK button.
pub fn message_box_error(title: &str, text: &str) {
    message_box(title, text, MB_OK | MB_ICONERROR);
}

// Shows an information message box with an OK button.
pub fn message_box_info(title: &str, text: &str) {
    message_box(title, text, MB_OK | MB_ICONINFORMATION);
}

// Shows a warning box with Yes and No and tells whether Yes was pressed.
pub fn message_box_yes_no(title: &str, text: &str) -> bool {
    message_box(title, text, MB_YESNO | MB_ICONWARNING) == IDYES
}

// Returns the path of a known folder as the token's user, or setup's own with no token, or nothing.
fn known_folder_as(id: &windows::core::GUID, token: Option<HANDLE>) -> Option<PathBuf> {
    unsafe {
        let pw = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, token).ok()?;
        let s = pw.to_string().ok();
        CoTaskMemFree(Some(pw.as_ptr() as *const _));
        s.map(PathBuf::from)
    }
}

// Returns the path of one of setup's own or the machine's known folders, or nothing when it cannot be resolved.
fn known_folder(id: &windows::core::GUID) -> Option<PathBuf> {
    known_folder_as(id, None)
}

// Returns one of the desktop user's known folders, looked up with their token when setup runs as someone else.
fn user_folder(id: &windows::core::GUID) -> Option<PathBuf> {
    match session_user() {
        Some(user) if !user.own => known_folder_as(id, Some(user.lookup_token()?)),
        _ => known_folder(id),
    }
}

// Returns the 64-bit Program Files folder.
pub fn program_files_dir() -> Option<PathBuf> {
    known_folder(&FOLDERID_ProgramFiles)
}

// Returns the machine's ProgramData folder.
pub fn program_data_dir() -> Option<PathBuf> {
    known_folder(&FOLDERID_ProgramData)
}

// Returns the desktop user's roaming AppData folder.
pub fn user_roaming_app_data() -> Option<PathBuf> {
    user_folder(&FOLDERID_RoamingAppData)
}

// Returns the desktop user's local AppData folder.
pub fn user_local_app_data() -> Option<PathBuf> {
    user_folder(&FOLDERID_LocalAppData)
}

// Returns the desktop user's profile folder.
pub fn user_profile_dir() -> Option<PathBuf> {
    user_folder(&FOLDERID_Profile)
}

// Returns the desktop user's desktop folder.
pub fn desktop_dir() -> Option<PathBuf> {
    user_folder(&FOLDERID_Desktop)
}

// Returns the desktop user's own Start menu Programs folder, where older versions put their shortcut.
pub fn user_start_menu_dir() -> Option<PathBuf> {
    user_folder(&FOLDERID_Programs)
}

// Returns the Start menu Programs folder every user shares, where the shared install puts its shortcut.
pub fn common_start_menu_dir() -> Option<PathBuf> {
    known_folder(&FOLDERID_CommonPrograms)
}

// Returns the desktop user's taskbar pins folder.
pub fn taskbar_pins_dir() -> Option<PathBuf> {
    user_roaming_app_data().map(|dir| dir.join(r"Microsoft\Internet Explorer\Quick Launch\User Pinned\TaskBar"))
}

// Returns the desktop user's personal folders, such as Documents and Downloads, that setup must never take.
pub fn user_known_folders() -> Vec<PathBuf> {
    [
        FOLDERID_Desktop,
        FOLDERID_Documents,
        FOLDERID_Downloads,
        FOLDERID_Pictures,
        FOLDERID_Music,
        FOLDERID_Videos,
        FOLDERID_SavedGames,
        FOLDERID_Favorites,
        FOLDERID_Profile,
        FOLDERID_RoamingAppData,
        FOLDERID_LocalAppData,
    ]
    .iter()
    .filter_map(user_folder)
    .collect()
}

// Tells whether a file sits in Program Files, where only administrators can change it.
fn in_program_files(path: &Path) -> bool {
    program_files_dir().is_some_and(|folder| crate::paths::is_strictly_inside(path, &folder))
}

// Tells whether only administrators can change a program, in Program Files or a locked home, so it may start elevated.
pub fn is_protected(exe: &Path) -> bool {
    in_program_files(exe) || exe.parent().is_some_and(locked_home)
}

// Stamps the launcher's app id on a shortcut so the taskbar groups it with the running launcher.
unsafe fn set_shortcut_app_id(link: &IShellLinkW) -> windows::core::Result<()> {
    let store: IPropertyStore = link.cast()?;

    let app_id = HSTRING::from(consts::APP_IDENTIFIER);
    let chars = app_id.len() + 1;
    let buffer = CoTaskMemAlloc(chars * std::mem::size_of::<u16>()) as *mut u16;
    if buffer.is_null() {
        return Err(windows::core::Error::from(E_OUTOFMEMORY));
    }
    std::ptr::copy_nonoverlapping(app_id.as_ptr(), buffer, chars);

    let mut value = PROPVARIANT::default();
    let inner = &mut *value.Anonymous.Anonymous;
    inner.vt = VT_LPWSTR;
    inner.Anonymous.pwszVal = PWSTR(buffer);

    store.SetValue(&PKEY_AppUserModel_ID, &value)?;
    store.Commit()
}

// Runs a job on a new shell link object, starting COM on this thread for it.
fn with_shell_link<T>(job: impl FnOnce(&IShellLinkW) -> windows::core::Result<T>) -> windows::core::Result<T> {
    unsafe {
        let init = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let result = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).and_then(|link| job(&link));
        if init.is_ok() {
            CoUninitialize();
        }
        result
    }
}

// Points a shell link at the target with its icon, folder and app id.
unsafe fn aim_shortcut(link: &IShellLinkW, target: &Path, working_dir: &Path) -> windows::core::Result<()> {
    link.SetPath(&HSTRING::from(target.as_os_str()))?;
    link.SetWorkingDirectory(&HSTRING::from(working_dir.as_os_str()))?;
    link.SetIconLocation(&HSTRING::from(target.as_os_str()), 0)?;
    if let Err(e) = set_shortcut_app_id(link) {
        ilog!("shortcut: could not set AppUserModelID: {e}");
    }
    Ok(())
}

// Creates a shortcut file pointing at the target with its icon, folder and description.
pub fn create_shortcut(lnk_path: &Path, target: &Path, working_dir: &Path, description: &str) -> Result<(), String> {
    with_shell_link(|link| unsafe {
        aim_shortcut(link, target, working_dir)?;
        link.SetDescription(&HSTRING::from(description))?;
        let persist: IPersistFile = link.cast()?;
        persist.Save(&HSTRING::from(lnk_path.as_os_str()), true)
    })
    .map_err(|e| format!("create shortcut {}: {e}", lnk_path.display()))
}

// Returns the program a shortcut file starts, as written in it, or nothing when it cannot be read.
pub fn shortcut_target(lnk_path: &Path) -> Option<PathBuf> {
    with_shell_link(|link| unsafe {
        let persist: IPersistFile = link.cast()?;
        persist.Load(&HSTRING::from(lnk_path.as_os_str()), STGM_READ)?;
        let mut buffer = vec![0u16; 32768];
        link.GetPath(&mut buffer, std::ptr::null_mut(), SLGP_RAWPATH.0 as u32)?;
        let len = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
        Ok(PathBuf::from(String::from_utf16_lossy(&buffer[..len])))
    })
    .ok()
    .filter(|path| !path.as_os_str().is_empty())
}

// Points every shortcut in a folder that starts one exe at another, telling how many changed; links are skipped.
pub fn retarget_shortcuts(dir: &Path, from: &Path, to: &Path) -> usize {
    let Some(working_dir) = to.parent() else {
        return 0;
    };
    let mut changed = 0;
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let lnk = entry.path();
        let is_lnk = lnk.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("lnk"));
        let aimed = shortcut_target(&lnk).is_some_and(|target| crate::paths::same_path(&target, from));
        if !is_lnk || is_link(&lnk) || !aimed {
            continue;
        }
        let saved = with_shell_link(|link| unsafe {
            let persist: IPersistFile = link.cast()?;
            persist.Load(&HSTRING::from(lnk.as_os_str()), STGM_READ)?;
            aim_shortcut(link, to, working_dir)?;
            persist.Save(&HSTRING::from(lnk.as_os_str()), true)
        });
        match saved {
            Ok(()) => changed += 1,
            Err(e) => ilog!("shortcut: {} could not be pointed at {} ({e})", lnk.display(), to.display()),
        }
    }
    changed
}

// Deletes the shortcuts in a folder that start the given exe, telling how many went; links are skipped.
pub fn remove_shortcuts_to(dir: &Path, exe: &Path) -> usize {
    let mut removed = 0;
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let lnk = entry.path();
        let is_lnk = lnk.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("lnk"));
        if is_lnk && !is_link(&lnk) && shortcut_target(&lnk).is_some_and(|target| crate::paths::same_path(&target, exe))
        {
            removed += usize::from(std::fs::remove_file(&lnk).is_ok());
        }
    }
    removed
}

// ------------ Installed Apps Entry ------------
// The install is listed for every user under HKLM. Older versions listed their per-user install under the user's own
// hive, which a move to the shared install removes and a rollback of that move writes again.

// Returns the computer's local date and time.
pub fn local_time() -> SYSTEMTIME {
    unsafe { GetLocalTime() }
}

// Writes an Installed apps entry under the given root with version, size, icon and the uninstall commands.
fn write_entry_into(root: &RegKey, install_dir: &Path, version: &str, estimated_size_kb: u64) -> Result<(), String> {
    let (key, _) = root
        .create_subkey_with_flags(consts::UNINSTALL_KEY, KEY_READ | KEY_WRITE | KEY_WOW64_64KEY)
        .map_err(|e| format!("create uninstall key: {e}"))?;
    let main_exe = install_dir.join(consts::MAIN_BINARY);
    let uninstaller = install_dir.join(consts::UNINSTALLER_NAME);
    let set = |name: &str, value: String| -> Result<(), String> {
        key.set_value(name, &value).map_err(|e| format!("set {name}: {e}"))
    };
    set("DisplayName", consts::PRODUCT_NAME.into())?;
    set("DisplayVersion", version.into())?;
    set("DisplayIcon", format!("{},0", main_exe.display()))?;
    set("Publisher", consts::PUBLISHER.into())?;
    set("InstallLocation", install_dir.display().to_string())?;
    set("UninstallString", format!("\"{}\" /uninstall", uninstaller.display()))?;
    set("QuietUninstallString", format!("\"{}\" /uninstall /S", uninstaller.display()))?;
    let today = local_time();
    set("InstallDate", format!("{:04}{:02}{:02}", today.wYear, today.wMonth, today.wDay))?;
    key.set_value("EstimatedSize", &(estimated_size_kb.min(u32::MAX as u64) as u32))
        .map_err(|e| format!("set EstimatedSize: {e}"))?;
    key.set_value("NoModify", &1u32).map_err(|e| format!("set NoModify: {e}"))?;
    key.set_value("NoRepair", &1u32).map_err(|e| format!("set NoRepair: {e}"))?;
    Ok(())
}

// Writes the machine's Installed apps entry for the install every user shares.
pub fn write_uninstall_entry(install_dir: &Path, version: &str, estimated_size_kb: u64) -> Result<(), String> {
    write_entry_into(&RegKey::predef(HKEY_LOCAL_MACHINE), install_dir, version, estimated_size_kb)
}

// Writes the desktop user's own Installed apps entry again for a per-user install a rollback put back.
pub fn write_user_uninstall_entry(install_dir: &Path, version: &str, estimated_size_kb: u64) -> Result<(), String> {
    let root = user_registry().map_err(|e| format!("the user's registry could not be opened: {e}"))?;
    write_entry_into(&root, install_dir, version, estimated_size_kb)
}

// Sets the version the machine's Installed apps entry shows, leaving a missing entry alone.
pub fn set_uninstall_version(version: &str) {
    let hklm = RegKey::predef(HKEY_LOCAL_MACHINE);
    if let Ok(key) = hklm.open_subkey_with_flags(consts::UNINSTALL_KEY, KEY_SET_VALUE | KEY_WOW64_64KEY) {
        if let Err(e) = key.set_value("DisplayVersion", &version.to_string()) {
            ilog!("could not set the installed version shown in Installed apps ({e})");
        }
    }
}

// Removes the machine's Installed apps entry.
pub fn delete_uninstall_entry() {
    let _ = RegKey::predef(HKEY_LOCAL_MACHINE).delete_subkey_all(consts::UNINSTALL_KEY);
}

// Removes a key of the desktop user's with everything in it, logging only real failures.
fn delete_user_key(root: std::io::Result<RegKey>, path: &str, what: &str) {
    match root.and_then(|root| root.delete_subkey_all(path)) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => ilog!("could not remove {what} ({e})"),
        _ => {}
    }
}

// Removes the desktop user's own Installed apps entry an older per-user install wrote.
pub fn delete_user_uninstall_entry() {
    delete_user_key(user_registry(), consts::UNINSTALL_KEY, "the user's old Installed apps entry");
}

// Returns the install folder named by an Installed apps entry under the root when the launcher exe is still in it.
fn entry_location(root: &RegKey, flags: u32) -> Option<PathBuf> {
    let key = root.open_subkey_with_flags(consts::UNINSTALL_KEY, KEY_READ | flags).ok()?;
    let loc: String = key.get_value("InstallLocation").ok()?;
    let path = PathBuf::from(loc);
    path.join(consts::MAIN_BINARY).is_file().then_some(path)
}

// Returns the shared install folder the machine's entry names, when the launcher exe is still in it.
pub fn registered_install_location() -> Option<PathBuf> {
    entry_location(&RegKey::predef(HKEY_LOCAL_MACHINE), KEY_WOW64_64KEY)
}

// Returns the per-user install folder the desktop user's own entry names, when the launcher exe is still in it.
pub fn user_registered_install_location() -> Option<PathBuf> {
    entry_location(&user_registry().ok()?, 0)
}

// Removes the launcher's notification registration from the desktop user's hive.
pub fn delete_app_user_model_id() {
    let path = format!(r"AppUserModelId\{}", consts::APP_IDENTIFIER);
    delete_user_key(user_classes(), &path, "the notification registration");
}

// Removes the peebify:// launch link the launcher registered for the desktop user.
pub fn delete_launch_link() {
    delete_user_key(user_classes(), consts::LINK_NAME, "the launch link");
}

// Returns the desktop user's old start with Windows command, or nothing when there is none.
pub fn user_run_command() -> Option<String> {
    let key = user_registry().ok()?.open_subkey_with_flags(consts::RUN_KEY, KEY_READ).ok()?;
    key.get_value(consts::RUN_VALUE).ok()
}

// Writes the desktop user's start with Windows command, as older versions kept it.
pub fn set_user_run_command(command: &str) -> Result<(), String> {
    let root = user_registry().map_err(|e| e.to_string())?;
    let (key, _) = root.create_subkey(consts::RUN_KEY).map_err(|e| e.to_string())?;
    key.set_value(consts::RUN_VALUE, &command.to_string()).map_err(|e| e.to_string())
}

// Deletes the desktop user's start with Windows command when it passes the check.
pub fn delete_user_run_command(when: impl Fn(&str) -> bool) {
    let Ok(root) = user_registry() else {
        return;
    };
    if let Ok(key) = root.open_subkey_with_flags(consts::RUN_KEY, KEY_READ | KEY_SET_VALUE) {
        if key.get_value::<String, _>(consts::RUN_VALUE).is_ok_and(|command| when(&command)) {
            let _ = key.delete_value(consts::RUN_VALUE);
        }
    }
}

// ------------ Session User ------------
// Whose desktop setup serves: the user of the shell's Explorer, who is not the elevated user when a standard account
// typed an administrator's password. Their folders and hive follow, and their own files change only with their rights.

pub struct SessionUser {
    pub sid: String,
    pub own: bool,
    token: Option<OwnedHandle>,
}

impl SessionUser {
    // Returns the shell's token to look up this user's folders with when setup's own token does not stand for them.
    fn lookup_token(&self) -> Option<HANDLE> {
        self.token.as_ref().filter(|_| !self.own).map(|token| HANDLE(token.as_raw_handle()))
    }
}

// Returns the user whose desktop setup serves, worked out once.
pub fn session_user() -> Option<&'static SessionUser> {
    static SESSION: OnceLock<Option<SessionUser>> = OnceLock::new();
    SESSION.get_or_init(read_session_user).as_ref()
}

// Returns the SID of the user whose desktop setup serves.
pub fn session_sid() -> Option<&'static str> {
    session_user().map(|user| user.sid.as_str())
}

// Works out the session user: setup's own when not elevated, else the shell's, falling back to setup's own.
fn read_session_user() -> Option<SessionUser> {
    use windows::Win32::Security::{TOKEN_DUPLICATE, TOKEN_IMPERSONATE, TOKEN_QUERY};
    let own_sid = current_token(TOKEN_QUERY).and_then(|token| token_sid(&token));
    let own = |sid: Option<String>| sid.map(|sid| SessionUser { sid, own: true, token: None });
    if !is_elevated() {
        return own(own_sid);
    }
    let (shell, usable) = match shell_token(TOKEN_QUERY | TOKEN_DUPLICATE | TOKEN_IMPERSONATE) {
        Some(token) => (Some(token), true),
        None => (shell_token(TOKEN_QUERY), false),
    };
    let Some((sid, token)) = shell.and_then(|token| Some((token_sid(&token).filter(|sid| plain_sid(sid))?, token)))
    else {
        ilog!("setup: the desktop shell's user could not be read, so setup's own user stands in");
        return own(own_sid);
    };
    if !usable {
        ilog!("setup: the desktop user's token could not be borrowed, so their own files are left alone");
    }
    let same = own_sid.as_deref() == Some(sid.as_str());
    Some(SessionUser { sid, own: same, token: usable.then_some(token) })
}

// Opens setup's own process token with the access asked.
fn current_token(access: windows::Win32::Security::TOKEN_ACCESS_MASK) -> Option<OwnedHandle> {
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    let mut token = HANDLE::default();
    unsafe { OpenProcessToken(GetCurrentProcess(), access, &mut token) }.ok()?;
    Some(unsafe { OwnedHandle::from_raw_handle(token.0) })
}

// Opens the desktop shell's process with the access asked, or nothing when no shell runs or it is refused.
fn shell_process(access: windows::Win32::System::Threading::PROCESS_ACCESS_RIGHTS) -> Option<OwnedHandle> {
    use windows::Win32::UI::WindowsAndMessaging::GetShellWindow;
    let shell = unsafe { GetShellWindow() };
    if shell.is_invalid() {
        return None;
    }
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(shell, Some(&mut pid)) };
    if pid == 0 {
        return None;
    }
    let process = unsafe { OpenProcess(access, false, pid) }.ok()?;
    Some(unsafe { OwnedHandle::from_raw_handle(process.0) })
}

// Opens the desktop shell's process token with the access asked, or nothing when no shell runs or it is refused.
fn shell_token(access: windows::Win32::Security::TOKEN_ACCESS_MASK) -> Option<OwnedHandle> {
    use windows::Win32::System::Threading::OpenProcessToken;
    let process = shell_process(PROCESS_QUERY_LIMITED_INFORMATION)?;
    let mut token = HANDLE::default();
    unsafe { OpenProcessToken(HANDLE(process.as_raw_handle()), access, &mut token) }.ok()?;
    Some(unsafe { OwnedHandle::from_raw_handle(token.0) })
}

// Reads the SID of the user a token belongs to, as text.
fn token_sid(token: &OwnedHandle) -> Option<String> {
    use windows::Win32::Security::{GetTokenInformation, TokenUser, TOKEN_USER};
    let handle = HANDLE(token.as_raw_handle());
    let mut needed = 0u32;
    let _ = unsafe { GetTokenInformation(handle, TokenUser, None, 0, &mut needed) };
    if needed == 0 {
        return None;
    }
    let mut buffer = vec![0u64; (needed as usize).div_ceil(8)];
    unsafe { GetTokenInformation(handle, TokenUser, Some(buffer.as_mut_ptr().cast()), needed, &mut needed) }.ok()?;
    sid_text(unsafe { &*(buffer.as_ptr() as *const TOKEN_USER) }.User.Sid)
}

// Returns a SID as the text Windows writes it as.
fn sid_text(sid: windows::Win32::Security::PSID) -> Option<String> {
    use windows::Win32::Security::Authorization::ConvertSidToStringSidW;
    let mut text = PWSTR::null();
    unsafe { ConvertSidToStringSidW(sid, &mut text) }.ok()?;
    let sid = unsafe { text.to_string() }.ok();
    free_local(text.0.cast());
    sid
}

// Frees memory Windows handed back from LocalAlloc.
fn free_local(memory: *mut core::ffi::c_void) {
    let _ = unsafe { windows::Win32::Foundation::LocalFree(Some(HLOCAL(memory))) };
}

// Tells whether a SID is the plain text Windows writes, so it is safe in a path, a key name and a task name.
pub fn plain_sid(sid: &str) -> bool {
    let plain = |rest: &str| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit() || b == b'-');
    sid.strip_prefix("S-1-").is_some_and(plain)
}

// Runs a job with the desktop user's own rights, or not at all when setup cannot borrow their token.
pub fn as_desktop_user<T>(job: impl FnOnce() -> T) -> Option<T> {
    use windows::Win32::Security::{ImpersonateLoggedOnUser, RevertToSelf};
    if !is_elevated() || borrowing_rights() {
        return Some(job());
    }
    let token = session_user()?.token.as_ref()?;
    if let Err(e) = unsafe { ImpersonateLoggedOnUser(HANDLE(token.as_raw_handle())) } {
        ilog!("setup: could not act as the desktop user ({e})");
        return None;
    }
    let done = job();
    if let Err(e) = unsafe { RevertToSelf() } {
        stop_borrowing(&e);
    }
    Some(done)
}

// Tells whether this thread already acts as someone else, so a nested borrow neither repeats nor ends it early.
fn borrowing_rights() -> bool {
    use windows::Win32::Security::TOKEN_QUERY;
    use windows::Win32::System::Threading::{GetCurrentThread, OpenThreadToken};
    let mut token = HANDLE::default();
    if unsafe { OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, true, &mut token) }.is_err() {
        return false;
    }
    drop(unsafe { OwnedHandle::from_raw_handle(token.0) });
    true
}

// Drops this thread's borrowed rights another way after RevertToSelf failed, ending setup when that fails too.
fn stop_borrowing(error: &windows::core::Error) {
    use windows::Win32::System::Threading::SetThreadToken;
    if unsafe { SetThreadToken(None, None) }.is_ok() {
        ilog!("setup: stopping acting as the desktop user failed ({error}), and a second way worked");
        return;
    }
    ilog!("setup: a thread could not stop acting as the desktop user ({error}), so setup ends");
    std::process::exit(1);
}

// Returns the desktop user's registry root: HKEY_CURRENT_USER for setup's own user, else theirs under HKEY_USERS.
pub fn user_registry() -> std::io::Result<RegKey> {
    user_hive("", "")
}

// Returns the desktop user's Software\Classes, which for another user lives in its own HKEY_USERS key.
pub fn user_classes() -> std::io::Result<RegKey> {
    user_hive("_Classes", r"Software\Classes")
}

// Opens the desktop user's hive under HKEY_USERS with a suffix, or setup's own HKEY_CURRENT_USER key.
fn user_hive(suffix: &str, own_path: &str) -> std::io::Result<RegKey> {
    let (root, path) = match session_user() {
        Some(user) if !user.own => (RegKey::predef(HKEY_USERS), format!("{}{suffix}", user.sid)),
        _ if own_path.is_empty() => return Ok(RegKey::predef(HKEY_CURRENT_USER)),
        _ => (RegKey::predef(HKEY_CURRENT_USER), own_path.to_string()),
    };
    root.open_subkey_with_flags(&path, KEY_READ | KEY_WRITE).or_else(|_| root.open_subkey_with_flags(&path, KEY_READ))
}

// ------------ Launcher Tasks ------------
// The launcher keeps two tasks per Windows user under \Peebify, which it writes itself at its first elevated start.
// Setup only reads whether the sign in one is there and removes both, with the folder once it is empty.

const TASK_FOLDER: &str = r"\Peebify";
const MAIN_TASK: &str = "Peebify Launcher";
const STARTUP_TASK: &str = "Peebify Launcher Startup";
const TASK_ENUM_HIDDEN: i32 = 1;

// Runs a job against the \Peebify task folder, starting COM on this thread for it.
fn in_task_folder<T>(
    job: impl FnOnce(&ITaskService, &ITaskFolder) -> windows::core::Result<T>,
) -> windows::core::Result<T> {
    let joined = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok();
    let done = (|| {
        let service: ITaskService = unsafe { CoCreateInstance(&TaskScheduler, None, CLSCTX_INPROC_SERVER) }?;
        let none = VARIANT::default();
        unsafe { service.Connect(&none, &none, &none, &none) }?;
        let folder = unsafe { service.GetFolder(&BSTR::from(TASK_FOLDER)) }?;
        job(&service, &folder)
    })();
    if joined {
        unsafe { CoUninitialize() };
    }
    done
}

// Tells which of the user's launcher tasks are there: the main one, and the sign in one kept for Start with Windows.
pub fn user_tasks(sid: &str) -> (bool, bool) {
    let there = |base: &str| {
        in_task_folder(|_, folder| unsafe { folder.GetTask(&BSTR::from(format!("{base} {sid}"))) }).is_ok()
    };
    (there(MAIN_TASK), there(STARTUP_TASK))
}

// Tells whether Windows still keeps a profile for a user, so a folder a removed account left doesn't count.
pub fn has_profile(sid: &str) -> bool {
    let key = format!(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\ProfileList\{sid}");
    plain_sid(sid) && RegKey::predef(HKEY_LOCAL_MACHINE).open_subkey_with_flags(key, KEY_READ | KEY_WOW64_64KEY).is_ok()
}

// Deletes both of the user's launcher tasks, then the \Peebify folder when nothing else is in it.
pub fn remove_user_tasks(sid: &str) {
    if !plain_sid(sid) {
        return;
    }
    let removed = in_task_folder(|service, folder| {
        for base in [MAIN_TASK, STARTUP_TASK] {
            match unsafe { folder.DeleteTask(&BSTR::from(format!("{base} {sid}")), 0) } {
                Ok(()) => ilog!("setup: removed the task {base} {sid}"),
                Err(e) if is_missing(&e) => {}
                Err(e) => ilog!("setup: the task {base} {sid} could not be removed ({e})"),
            }
        }
        let tasks = unsafe { folder.GetTasks(TASK_ENUM_HIDDEN)?.Count() }?;
        let folders = unsafe { folder.GetFolders(0)?.Count() }?;
        if tasks == 0 && folders == 0 {
            let root = unsafe { service.GetFolder(&BSTR::from(r"\")) }?;
            unsafe { root.DeleteFolder(&BSTR::from(TASK_FOLDER.trim_start_matches('\\')), 0) }?;
            ilog!("setup: removed the empty {TASK_FOLDER} task folder");
        }
        Ok(())
    });
    match removed {
        Err(e) if !is_missing(&e) => ilog!("setup: the launcher's tasks could not be checked ({e})"),
        _ => {}
    }
}

// Tells whether a task error only says the task or folder is not there.
fn is_missing(error: &windows::core::Error) -> bool {
    const FILE_NOT_FOUND: windows::core::HRESULT = windows::core::HRESULT(0x8007_0002_u32 as i32);
    const PATH_NOT_FOUND: windows::core::HRESULT = windows::core::HRESULT(0x8007_0003_u32 as i32);
    error.code() == FILE_NOT_FOUND || error.code() == PATH_NOT_FOUND
}

// ------------ Processes ------------
// Finding, asking and forcing Peebify's programs to close, in setup's own Windows session only.

// Returns the Windows session a process runs in, or nothing when it cannot be read.
fn session_of(pid: u32) -> Option<u32> {
    let mut session = 0u32;
    unsafe { ProcessIdToSessionId(pid, &mut session) }.ok()?;
    Some(session)
}

// Tells whether another process shares setup's session, counting all when setup's own is unknown.
fn in_own_session(own: Option<u32>, other: Option<u32>) -> bool {
    match own {
        Some(own) => other == Some(own),
        None => true,
    }
}

// Lists the pids of processes with this exe name in setup's own session, leaving setup out.
pub fn pids_by_exe_name(exe_name: &str) -> Vec<u32> {
    let own_session = session_of(std::process::id());
    let mut pids = Vec::new();
    unsafe {
        let Ok(snapshot) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return pids;
        };
        let mut entry = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let me = std::process::id();
        if Process32FirstW(snapshot, &mut entry).is_ok() {
            loop {
                let name_len = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(entry.szExeFile.len());
                let name = String::from_utf16_lossy(&entry.szExeFile[..name_len]);
                if entry.th32ProcessID != me
                    && name.eq_ignore_ascii_case(exe_name)
                    && in_own_session(own_session, session_of(entry.th32ProcessID))
                {
                    pids.push(entry.th32ProcessID);
                }
                if Process32NextW(snapshot, &mut entry).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snapshot);
    }
    pids
}

// Waits up to the timeout for a process to exit, telling true when it is gone or cannot be opened.
pub fn wait_for_pid_exit(pid: u32, timeout: Duration) -> bool {
    unsafe {
        let Ok(handle) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) else {
            return true;
        };
        let waited = WaitForSingleObject(handle, timeout.as_millis().min(u32::MAX as u128) as u32);
        let _ = CloseHandle(handle);
        waited == WAIT_OBJECT_0
    }
}

// Posts a close message to every window owned by the given processes.
fn post_close_to_windows(pids: &[u32]) {
    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> windows::core::BOOL {
        let pids = unsafe { &*(lparam.0 as *const Vec<u32>) };
        let mut pid = 0u32;
        unsafe {
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
        }
        if pids.contains(&pid) {
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
        }
        true.into()
    }
    let owned: Vec<u32> = pids.to_vec();
    unsafe {
        let _ = EnumWindows(Some(enum_proc), LPARAM(&owned as *const Vec<u32> as isize));
    }
}

// Tells whether a process has shown a visible window of real size.
pub fn has_visible_window(pid: u32) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;
    visible_windows_of(pid).iter().any(|hwnd| {
        let mut rect = windows::Win32::Foundation::RECT::default();
        unsafe { GetWindowRect(*hwnd, &mut rect) }.is_ok() && rect.right - rect.left > 100
    })
}

// Lists the visible top-level windows that belong to a process.
fn visible_windows_of(pid: u32) -> Vec<HWND> {
    struct Search {
        pid: u32,
        found: Vec<HWND>,
    }

    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> windows::core::BOOL {
        let search = unsafe { &mut *(lparam.0 as *mut Search) };
        let mut pid = 0u32;
        unsafe {
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
        }
        if pid == search.pid && unsafe { IsWindowVisible(hwnd) }.as_bool() {
            search.found.push(hwnd);
        }
        true.into()
    }

    let mut search = Search { pid, found: Vec::new() };
    unsafe {
        let _ = EnumWindows(Some(enum_proc), LPARAM(&mut search as *mut Search as isize));
    }
    search.found
}

// Tells whether Windows animations are on, assuming yes when the setting cannot be read.
pub fn animations_enabled() -> bool {
    let mut enabled = windows::core::BOOL(1);
    let queried = unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            Some(&mut enabled as *mut windows::core::BOOL as *mut _),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    queried.is_err() || enabled.as_bool()
}

// Returns the full exe path of a running process, or nothing when it cannot be opened.
fn process_image_path(pid: u32) -> Option<PathBuf> {
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = vec![0u16; 32768];
        let mut len = buf.len() as u32;
        let queried = QueryFullProcessImageNameW(handle, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len);
        let _ = CloseHandle(handle);
        queried.ok()?;
        use std::os::windows::ffi::OsStringExt;
        Some(PathBuf::from(std::ffi::OsString::from_wide(&buf[..len as usize])))
    }
}

const QUIT_FOR_UPDATE_FLAG: &str = "--quit-for-update";

// Asks each launcher to quit for the update within the budget, as the desktop user for one others can change.
fn request_cooperative_quit(pids: &[u32], budget: Duration) {
    let mut paths: Vec<PathBuf> = Vec::new();
    for pid in pids {
        if let Some(path) = process_image_path(*pid) {
            if !paths.contains(&path) {
                paths.push(path);
            }
        }
    }
    let deadline = Instant::now() + budget;
    for path in paths {
        let dir = path.parent();
        let started = if is_protected(&path) {
            spawn_tracked(&path, &[QUIT_FOR_UPDATE_FLAG], dir)
        } else {
            spawn_as_desktop_user(&path, &[QUIT_FOR_UPDATE_FLAG], dir)
        };
        let child = match started {
            Ok(child) => child,
            Err(e) => {
                ilog!("close: could not ask {} to quit: {e}", path.display());
                continue;
            }
        };
        if child.wait(deadline.saturating_duration_since(Instant::now())).is_none() {
            ilog!("close: quit request to {} did not finish in time", path.display());
        }
    }
}

// Ends a process forcibly, doing nothing when it cannot be opened.
fn terminate_pid(pid: u32) {
    unsafe {
        if let Ok(handle) = OpenProcess(PROCESS_TERMINATE, false, pid) {
            let _ = TerminateProcess(handle, 1);
            let _ = CloseHandle(handle);
        }
    }
}

// Closes every process with this name, asking politely first and forcing it after the grace time.
pub fn close_all_by_name(exe_name: &str, graceful: Duration, force_wait: Duration) -> bool {
    let pids = pids_by_exe_name(exe_name);
    if pids.is_empty() {
        return true;
    }
    let started = Instant::now();
    request_cooperative_quit(&pids, graceful);
    post_close_to_windows(&pids);
    if wait_until_gone(exe_name, graceful.saturating_sub(started.elapsed())) {
        return true;
    }
    for pid in pids_by_exe_name(exe_name) {
        ilog!("close: pid {pid} did not exit in {graceful:?}, terminating");
        terminate_pid(pid);
    }
    wait_until_gone(exe_name, force_wait)
}

// Lists the pids of processes with this exe name whose exe lies inside the given folder.
pub fn pids_by_exe_name_under(exe_name: &str, root: &Path) -> Vec<u32> {
    pids_by_exe_name(exe_name)
        .into_iter()
        .filter(|pid| process_image_path(*pid).is_some_and(|image| crate::paths::is_strictly_inside(&image, root)))
        .collect()
}

// Closes the given processes politely, forces any that stay and tells whether all are gone.
pub fn close_pids(pids: &[u32], graceful: Duration, force_wait: Duration) -> bool {
    if pids.is_empty() {
        return true;
    }
    post_close_to_windows(pids);
    let deadline = Instant::now() + graceful;
    for pid in pids {
        wait_for_pid_exit(*pid, deadline.saturating_duration_since(Instant::now()));
    }
    for pid in pids {
        if wait_for_pid_exit(*pid, Duration::ZERO) {
            continue;
        }
        ilog!("close: pid {pid} did not exit in {graceful:?}, terminating");
        terminate_pid(*pid);
    }
    let deadline = Instant::now() + force_wait;
    pids.iter().all(|pid| wait_for_pid_exit(*pid, deadline.saturating_duration_since(Instant::now())))
}

// Tells whether a file is held open or mapped by another process.
pub fn file_in_use(path: &Path) -> bool {
    const ERROR_SHARING_VIOLATION: i32 = 32;
    const ERROR_USER_MAPPED_FILE: i32 = 1224;
    match std::fs::OpenOptions::new().write(true).open(path) {
        Ok(_) => false,
        Err(e) => matches!(e.raw_os_error(), Some(ERROR_SHARING_VIOLATION) | Some(ERROR_USER_MAPPED_FILE)),
    }
}

// Waits up to the timeout for every process with this name to exit, telling whether they did.
pub fn wait_until_gone(exe_name: &str, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    let mut unwaitable: Option<u32> = None;
    loop {
        let pids = pids_by_exe_name(exe_name);
        if pids.is_empty() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if unwaitable == Some(pids[0]) {
            std::thread::sleep(remaining.min(Duration::from_millis(250)));
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        unwaitable = wait_for_pid_exit(pids[0], remaining.min(Duration::from_millis(500))).then_some(pids[0]);
    }
}

pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const DETACHED_PROCESS: u32 = 0x0000_0008;

// Starts a program detached from setup's console in the given folder.
pub fn spawn_detached(program: &Path, args: &[&str], cwd: Option<&Path>) -> Result<(), String> {
    spawn_tracked(program, args, cwd).map(drop)
}

// Starts a program detached from setup's console in the given folder and keeps its process to wait on.
pub fn spawn_tracked(program: &Path, args: &[&str], cwd: Option<&Path>) -> Result<Started, String> {
    use std::os::windows::process::CommandExt;
    let mut cmd = std::process::Command::new(program);
    cmd.args(args).creation_flags(DETACHED_PROCESS);
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    let child = cmd.spawn().map_err(|e| format!("spawn {}: {e}", program.display()))?;
    Ok(Started(unsafe { OwnedHandle::from_raw_handle(child.into_raw_handle()) }))
}

pub struct Started(OwnedHandle);

impl Started {
    // Waits up to the timeout for the process to exit and returns its exit code, or nothing while it still runs.
    pub fn wait(&self, timeout: Duration) -> Option<u32> {
        let handle = HANDLE(self.0.as_raw_handle());
        let wait = timeout.as_millis().min(u32::MAX as u128 - 1) as u32;
        if unsafe { WaitForSingleObject(handle, wait) } != WAIT_OBJECT_0 {
            return None;
        }
        let mut code = 0u32;
        unsafe { GetExitCodeProcess(handle, &mut code) }.ok()?;
        Some(code)
    }

    // Returns the process id.
    pub fn pid(&self) -> u32 {
        unsafe { windows::Win32::System::Threading::GetProcessId(HANDLE(self.0.as_raw_handle())) }
    }
}

// Starts a program as the desktop user with the shell's unelevated token and environment, the shell as its parent.
pub fn spawn_as_desktop_user(program: &Path, args: &[&str], cwd: Option<&Path>) -> Result<Started, String> {
    use windows::Win32::System::Environment::{CreateEnvironmentBlock, DestroyEnvironmentBlock};
    use windows::Win32::System::Threading::{
        CreateProcessW, DeleteProcThreadAttributeList, InitializeProcThreadAttributeList, UpdateProcThreadAttribute,
        CREATE_UNICODE_ENVIRONMENT, EXTENDED_STARTUPINFO_PRESENT, LPPROC_THREAD_ATTRIBUTE_LIST, PROCESS_CREATE_PROCESS,
        PROCESS_CREATION_FLAGS, PROCESS_INFORMATION, PROC_THREAD_ATTRIBUTE_PARENT_PROCESS, STARTUPINFOEXW,
    };
    if !is_elevated() {
        return spawn_tracked(program, args, cwd);
    }
    let shell = shell_process(PROCESS_CREATE_PROCESS).ok_or("the desktop shell could not be reached")?;
    let mut size = 0usize;
    let _ = unsafe { InitializeProcThreadAttributeList(None, 1, None, &mut size) };
    let mut list_memory = vec![0u64; size.div_ceil(8).max(1)];
    let list = LPPROC_THREAD_ATTRIBUTE_LIST(list_memory.as_mut_ptr().cast());
    unsafe { InitializeProcThreadAttributeList(Some(list), 1, None, &mut size) }.map_err(|e| e.message())?;
    let parent = HANDLE(shell.as_raw_handle());
    let attribute = PROC_THREAD_ATTRIBUTE_PARENT_PROCESS as usize;
    let value = &parent as *const HANDLE as *const core::ffi::c_void;
    let size_of = std::mem::size_of::<HANDLE>();
    if let Err(e) = unsafe { UpdateProcThreadAttribute(list, 0, attribute, Some(value), size_of, None, None) } {
        unsafe { DeleteProcThreadAttributeList(list) };
        return Err(e.message());
    }
    let mut environment: *mut core::ffi::c_void = std::ptr::null_mut();
    let token = session_user().and_then(|user| user.token.as_ref()).map(|token| HANDLE(token.as_raw_handle()));
    let has_environment = token.is_some() && unsafe { CreateEnvironmentBlock(&mut environment, token, false) }.is_ok();
    let mut startup = STARTUPINFOEXW::default();
    startup.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
    startup.lpAttributeList = list;
    let mut words: Vec<String> = vec![program.display().to_string()];
    words.extend(args.iter().map(|arg| arg.to_string()));
    let mut line: Vec<u16> = command_line(&words).encode_utf16().chain(std::iter::once(0)).collect();
    let app = HSTRING::from(program.as_os_str());
    let folder = cwd.map(|dir| HSTRING::from(dir.as_os_str()));
    let folder = folder.as_ref().map_or(PCWSTR::null(), |dir| PCWSTR(dir.as_ptr()));
    let mut flags = EXTENDED_STARTUPINFO_PRESENT | PROCESS_CREATION_FLAGS(DETACHED_PROCESS);
    if has_environment {
        flags |= CREATE_UNICODE_ENVIRONMENT;
    }
    let mut process = PROCESS_INFORMATION::default();
    let created = unsafe {
        CreateProcessW(
            &app,
            Some(PWSTR(line.as_mut_ptr())),
            None,
            None,
            false,
            flags,
            has_environment.then_some(environment as *const core::ffi::c_void),
            folder,
            &startup.StartupInfo,
            &mut process,
        )
    };
    unsafe { DeleteProcThreadAttributeList(list) };
    if has_environment {
        let _ = unsafe { DestroyEnvironmentBlock(environment) };
    }
    created.map_err(|e| format!("start {} as the desktop user: {}", program.display(), e.message()))?;
    let _ = unsafe { CloseHandle(process.hThread) };
    Ok(Started(unsafe { OwnedHandle::from_raw_handle(process.hProcess.0) }))
}

// Joins arguments into one command line that Windows splits back into the same arguments.
pub fn command_line(args: &[String]) -> String {
    args.iter().map(|arg| quoted_arg(arg)).collect::<Vec<_>>().join(" ")
}

// Quotes one argument the way Windows reads it back, doubling the backslashes that come before a quote.
fn quoted_arg(arg: &str) -> String {
    if !arg.is_empty() && !arg.contains([' ', '\t', '\n', '\u{b}', '"']) {
        return arg.to_string();
    }
    let mut out = String::from('"');
    let mut slashes = 0usize;
    for c in arg.chars() {
        match c {
            '\\' => slashes += 1,
            '"' => {
                out.push_str(&"\\".repeat(slashes * 2 + 1));
                out.push('"');
                slashes = 0;
            }
            _ => {
                out.push_str(&"\\".repeat(slashes));
                out.push(c);
                slashes = 0;
            }
        }
    }
    out.push_str(&"\\".repeat(slashes * 2));
    out.push('"');
    out
}

// ------------ Elevation ------------
// Setup does its work as administrator. A copy started without it asks Windows once, through UAC, for an elevated copy
// of itself with the same arguments and --elevated, which marks the copy so it never asks again.

pub const ELEVATED_FLAG: &str = "--elevated";

pub enum Asked {
    Started(Started),
    Declined,
    Failed(String),
}

// Asks Windows, through UAC, to start an elevated copy of setup with these arguments and the elevated mark.
pub fn start_elevated(args: &[String]) -> Asked {
    const ERROR_CANCELLED: u32 = 1223;
    let exe = match std::env::current_exe() {
        Ok(exe) => exe,
        Err(e) => return Asked::Failed(format!("setup could not find itself ({e})")),
    };
    let mut passed: Vec<String> = args.to_vec();
    passed.push(ELEVATED_FLAG.to_string());
    let verb = HSTRING::from("runas");
    let file = HSTRING::from(exe.as_os_str());
    let params = HSTRING::from(command_line(&passed));
    let folder = exe.parent().map(|dir| HSTRING::from(dir.as_os_str()));
    let owner = visible_windows_of(std::process::id()).into_iter().next().unwrap_or_default();
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS,
        hwnd: owner,
        lpVerb: PCWSTR(verb.as_ptr()),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR(params.as_ptr()),
        lpDirectory: folder.as_ref().map_or(PCWSTR::null(), |dir| PCWSTR(dir.as_ptr())),
        nShow: 1,
        ..Default::default()
    };
    let init = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    let asked = unsafe { ShellExecuteExW(&mut info) };
    let declined = asked.is_err() && unsafe { GetLastError() }.0 == ERROR_CANCELLED;
    if init.is_ok() {
        unsafe { CoUninitialize() };
    }
    match asked {
        Err(_) if declined => Asked::Declined,
        Err(e) => Asked::Failed(format!("Windows could not start setup as administrator ({})", e.message())),
        Ok(()) if info.hProcess.is_invalid() => Asked::Failed("Windows did not hand back setup's copy".into()),
        Ok(()) => Asked::Started(Started(unsafe { OwnedHandle::from_raw_handle(info.hProcess.0) })),
    }
}

// Keeps setup's own exe open against change and deletion while it runs, so the payload it reads is the one started.
pub fn hold_own_exe() {
    use std::os::windows::fs::OpenOptionsExt;
    static HELD: OnceLock<Option<std::fs::File>> = OnceLock::new();
    HELD.get_or_init(|| {
        let exe = std::env::current_exe().ok()?;
        const FILE_SHARE_READ: u32 = 1;
        let held = std::fs::OpenOptions::new().read(true).share_mode(FILE_SHARE_READ).open(&exe);
        if let Err(e) = &held {
            ilog!("setup: could not hold its own exe ({e})");
        }
        held.ok()
    });
}

// Returns the free bytes on the drive of the folder or its nearest existing parent.
pub fn free_space_bytes(dir: &Path) -> Option<u64> {
    let mut probe = dir;
    loop {
        if probe.exists() {
            break;
        }
        probe = probe.parent()?;
    }
    let wide = HSTRING::from(probe.as_os_str());
    let mut available = 0u64;
    unsafe {
        GetDiskFreeSpaceExW(PCWSTR(wide.as_ptr()), Some(&mut available), None, None).ok()?;
    }
    Some(available)
}

pub struct SingleInstance(HANDLE);

impl Drop for SingleInstance {
    // Closes the mutex handle.
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

// Claims the setup mutex, returning nothing when another setup window already holds it.
pub fn claim_single_instance() -> Option<SingleInstance> {
    unsafe {
        let name = HSTRING::from(r"Local\PeebifyLauncherSetup");
        let handle = CreateMutexW(None, true, PCWSTR(name.as_ptr())).ok()?;
        if GetLastError() == ERROR_ALREADY_EXISTS {
            let _ = CloseHandle(handle);
            return None;
        }
        Some(SingleInstance(handle))
    }
}

// Opens the folder in File Explorer.
pub fn open_folder(dir: &Path) {
    let verb = HSTRING::from("open");
    let file = HSTRING::from(dir.as_os_str());
    unsafe {
        ShellExecuteW(
            None,
            PCWSTR(verb.as_ptr()),
            PCWSTR(file.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL,
        );
    }
}

// ------------ Launcher Handoff ------------
// The update splash waits for the launcher's window before it closes, so nothing blinks off in between: the launcher
// says through a named event when it is on screen.
pub const LAUNCHER_SHOWN_EVENT: &str = r"Local\PeebifyLauncherShown";

pub struct NamedEvent(HANDLE);

impl NamedEvent {
    // Opens the named event and clears it, so only a later signal from the launcher counts.
    pub fn unset(name: &str) -> Option<Self> {
        use windows::Win32::System::Threading::{CreateEventW, ResetEvent};
        let name = HSTRING::from(name);
        unsafe {
            let handle = CreateEventW(None, true, false, PCWSTR(name.as_ptr())).ok()?;
            let _ = ResetEvent(handle);
            Some(Self(handle))
        }
    }

    #[cfg(test)]
    pub fn signal(name: &str) -> Option<Self> {
        use windows::Win32::System::Threading::{CreateEventW, SetEvent};
        let name = HSTRING::from(name);
        unsafe {
            let handle = CreateEventW(None, true, false, PCWSTR(name.as_ptr())).ok()?;
            let event = Self(handle);
            SetEvent(event.0).ok()?;
            Some(event)
        }
    }

    // Tells whether the launcher has signalled that its window is on screen.
    pub fn is_set(&self) -> bool {
        unsafe { WaitForSingleObject(self.0, 0) == WAIT_OBJECT_0 }
    }
}

impl Drop for NamedEvent {
    // Closes the event handle.
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

// Runs a file operation up to the given number of attempts, waiting between tries.
pub fn retry<T>(attempts: u32, delay: Duration, mut op: impl FnMut() -> std::io::Result<T>) -> std::io::Result<T> {
    let mut last;
    let mut n = 0;
    loop {
        match op() {
            Ok(v) => return Ok(v),
            Err(e) => last = e,
        }
        n += 1;
        if n >= attempts {
            return Err(last);
        }
        std::thread::sleep(delay);
    }
}

// Retries a removal for about two seconds, treating an already missing file as done.
pub fn remove_quietly(mut op: impl FnMut() -> std::io::Result<()>) -> std::io::Result<()> {
    retry(8, Duration::from_millis(250), || match op() {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    })
}

// ------------ Locked Folders ------------
// Folders setup makes under ProgramData and for its own runs: owned by and open only to SYSTEM and administrators, as
// the launcher keeps them. A link, or a folder no administrator made, is set aside in its place and never followed.

pub const ADMINS_LOCK: &str = "O:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)";
const SYSTEM_SID: &str = "S-1-5-18";
const ADMINS_SID: &str = "S-1-5-32-544";
const INSTALLER_SID: &str = "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464";
const SET_ASIDE: &str = ".set-aside-";

// Returns the administrators' lock that also lets one user read, the lock the launcher keeps its logs folder with.
pub fn readable_lock(sid: &str) -> String {
    format!("{ADMINS_LOCK}(A;OICI;FR;;;{sid})")
}

// Tells whether a path is a link or junction rather than a real file or folder.
pub fn is_link(path: &Path) -> bool {
    use std::os::windows::fs::MetadataExt;
    const REPARSE_POINT: u32 = 0x400;
    std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_attributes() & REPARSE_POINT != 0)
}

// Reads a folder's own owner and DACL into a buffer that holds them, without following a link at its place.
fn read_security(dir: &Path) -> Option<Vec<u64>> {
    use windows::Win32::Security::{
        GetFileSecurityW, DACL_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR,
    };
    if is_link(dir) {
        return None;
    }
    let path = HSTRING::from(dir.as_os_str());
    let wanted = OWNER_SECURITY_INFORMATION.0 | DACL_SECURITY_INFORMATION.0;
    let mut needed = 0u32;
    let _ = unsafe { GetFileSecurityW(&path, wanted, None, 0, &mut needed) };
    if needed == 0 {
        return None;
    }
    let mut buffer = vec![0u64; (needed as usize).div_ceil(8)];
    let descriptor = PSECURITY_DESCRIPTOR(buffer.as_mut_ptr().cast());
    let read = unsafe { GetFileSecurityW(&path, wanted, Some(descriptor), needed, &mut needed) };
    read.as_bool().then_some(buffer)
}

// Returns the SID that owns what a security buffer was read from, as text.
fn owner_in(security: &mut [u64]) -> Option<String> {
    use windows::Win32::Security::{GetSecurityDescriptorOwner, PSECURITY_DESCRIPTOR, PSID};
    let descriptor = PSECURITY_DESCRIPTOR(security.as_mut_ptr().cast());
    let (mut owner, mut defaulted) = (PSID::default(), windows::core::BOOL(0));
    unsafe { GetSecurityDescriptorOwner(descriptor, &mut owner, &mut defaulted) }.ok()?;
    (!owner.is_invalid()).then(|| sid_text(owner))?
}

// Tells whether a folder is owned by the administrators or SYSTEM, or nothing when its owner can't be read.
fn admin_owned(dir: &Path) -> Option<bool> {
    let owner = owner_in(&mut read_security(dir)?)?;
    Some([ADMINS_SID, SYSTEM_SID].contains(&owner.as_str()))
}

// Creates a folder with the given lock, failing when the path is already taken.
fn create_locked(dir: &Path, sddl: &str) -> std::io::Result<()> {
    use windows::Win32::Security::Authorization::{
        ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
    };
    use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
    use windows::Win32::Storage::FileSystem::CreateDirectoryW;
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    let text = HSTRING::from(sddl);
    unsafe { ConvertStringSecurityDescriptorToSecurityDescriptorW(&text, SDDL_REVISION_1, &mut descriptor, None) }
        .map_err(|e| std::io::Error::other(format!("the lock {sddl} could not be read: {}", e.message())))?;
    let attributes = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor.0,
        bInheritHandle: false.into(),
    };
    let made = unsafe { CreateDirectoryW(&HSTRING::from(dir.as_os_str()), Some(&attributes)) };
    free_local(descriptor.0);
    made.map_err(|e| std::io::Error::from_raw_os_error(e.code().0 & 0xFFFF))
}

// Makes sure a folder exists as one an administrator made, setting aside a link or another's folder in its place.
pub fn make_locked_dir(dir: &Path, sddl: &str) -> Result<(), String> {
    match create_locked(dir, sddl) {
        Ok(()) => return Ok(()),
        Err(e) if e.raw_os_error() != Some(ERROR_ALREADY_EXISTS.0 as i32) => {
            return Err(format!("{} could not be made: {e}", dir.display()));
        }
        Err(_) => {}
    }
    if !is_link(dir) && dir.is_dir() && admin_owned(dir) == Some(true) {
        return Ok(());
    }
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let name = dir.file_name().unwrap_or_default().to_string_lossy();
    let aside = dir.with_file_name(format!("{name}{SET_ASIDE}{stamp}"));
    std::fs::rename(dir, &aside)
        .map_err(|e| format!("{} was not made by Peebify and could not be set aside: {e}", dir.display()))?;
    ilog!("setup: {} was not made by Peebify, so it was set aside as {}", dir.display(), aside.display());
    create_locked(dir, sddl).map_err(|e| format!("{} could not be made: {e}", dir.display()))
}

// Makes or checks ProgramData\Peebify Launcher, its users folder and the desktop user's folder, returning the last.
pub fn secure_user_root() -> Result<PathBuf, String> {
    let root = consts::user_root().ok_or("Windows did not say where ProgramData is or whose desktop this is")?;
    let users = root.parent().ok_or("the users folder has no parent")?;
    let product = users.parent().ok_or("the product folder has no parent")?;
    for dir in [product, users, root.as_path()] {
        make_locked_dir(dir, ADMINS_LOCK)?;
    }
    Ok(root)
}

// Tells whether the folder chain to a path is ours all the way: real folders, none a link, owned by administrators.
pub fn trusted_chain(path: &Path, from: &Path) -> bool {
    let Ok(rest) = path.strip_prefix(from) else {
        return false;
    };
    let mut at = from.to_path_buf();
    for part in rest.components() {
        at.push(part);
        if is_link(&at) || (at.is_dir() && admin_owned(&at) != Some(true)) {
            return false;
        }
    }
    true
}

// ------------ Install Folder ------------
// Peebify can live in any folder. A new one at the top of an internal drive is locked as Program Files is and starts
// without asking. Elsewhere a program could swap a folder above it, or another disk take an unplugged one's letter.

pub const HOME_LOCK: &str = "O:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;0x1200a9;;;BU)(A;OICI;0x1200a9;;;AC)";
const SWAP_RIGHTS: u32 = FILE_DELETE_CHILD.0 | WRITE_DAC.0 | WRITE_OWNER.0 | GENERIC_ALL.0;
const CHANGE_RIGHTS: u32 = SWAP_RIGHTS
    | FILE_WRITE_DATA.0
    | FILE_APPEND_DATA.0
    | FILE_WRITE_EA.0
    | FILE_WRITE_ATTRIBUTES.0
    | DELETE.0
    | GENERIC_WRITE.0;

// Tells whether anyone but Windows and administrators owns a folder or has a right on it, also when it can't be read.
fn others_can(dir: &Path, rights: u32) -> bool {
    use windows::Win32::Security::{
        GetAce, GetSecurityDescriptorDacl, ACCESS_ALLOWED_ACE, ACL, INHERIT_ONLY_ACE, PSECURITY_DESCRIPTOR, PSID,
    };
    use windows::Win32::System::SystemServices::{ACCESS_ALLOWED_ACE_TYPE, ACCESS_DENIED_ACE_TYPE};
    let trusted = |sid: Option<String>| {
        sid.is_some_and(|sid| [SYSTEM_SID, ADMINS_SID, INSTALLER_SID].contains(&sid.as_str()))
    };
    let Some(mut security) = read_security(dir) else {
        return true;
    };
    if !trusted(owner_in(&mut security)) {
        return true;
    }
    let descriptor = PSECURITY_DESCRIPTOR(security.as_mut_ptr().cast());
    let (mut present, mut defaulted) = (windows::core::BOOL(0), windows::core::BOOL(0));
    let mut acl: *mut ACL = std::ptr::null_mut();
    let read = unsafe { GetSecurityDescriptorDacl(descriptor, &mut present, &mut acl, &mut defaulted) };
    if read.is_err() || !present.as_bool() || acl.is_null() {
        return true;
    }
    (0..u32::from(unsafe { (*acl).AceCount })).any(|at| {
        let mut entry = std::ptr::null_mut();
        if unsafe { GetAce(acl, at, &mut entry) }.is_err() {
            return true;
        }
        let allowed = unsafe { &*(entry as *const ACCESS_ALLOWED_ACE) };
        let kind = u32::from(allowed.Header.AceType);
        let applies = u32::from(allowed.Header.AceFlags) & INHERIT_ONLY_ACE.0 == 0 && kind != ACCESS_DENIED_ACE_TYPE;
        let sid = PSID(&allowed.SidStart as *const u32 as *mut core::ffi::c_void);
        applies && allowed.Mask & rights != 0 && !(kind == ACCESS_ALLOWED_ACE_TYPE && trusted(sid_text(sid)))
    })
}

// Tells whether a folder at the top of a drive is one only administrators can change or put another in place of.
pub fn locked_home(dir: &Path) -> bool {
    let top = dir.parent().filter(|root| root.parent().is_none());
    top.is_some_and(|root| dir.is_dir() && !others_can(dir, CHANGE_RIGHTS) && !others_can(root, SWAP_RIGHTS))
}

// Tells whether setup can make a folder a locked one: free or empty, and at the top of an internal drive.
pub fn can_lock(dir: &Path) -> bool {
    let empty = || std::fs::read_dir(dir).is_ok_and(|mut entries| entries.next().is_none());
    let free = std::fs::symlink_metadata(dir).is_err() || (!is_link(dir) && empty());
    let top = dir.parent().filter(|root| root.parent().is_none());
    free && top.is_some_and(|root| internal_drive(root) && !others_can(root, SWAP_RIGHTS))
}

// Tells whether Peebify would start from a folder without Windows asking, as only administrators can change it.
pub fn starts_unasked(dir: &Path) -> bool {
    in_program_files(dir) || locked_home(dir) || can_lock(dir)
}

// Tells whether a folder is on a drive of this PC that is there now, not a network one.
pub fn on_local_drive(dir: &Path) -> bool {
    use windows::Win32::System::WindowsProgramming::{DRIVE_FIXED, DRIVE_RAMDISK, DRIVE_REMOVABLE};
    let kind = |root: &Path| unsafe { GetDriveTypeW(&HSTRING::from(root.as_os_str())) };
    dir.ancestors().last().is_some_and(|root| [DRIVE_FIXED, DRIVE_REMOVABLE, DRIVE_RAMDISK].contains(&kind(root)))
}

// Makes a locked folder for Peebify, readable by all and changed only by administrators, or keeps the one there.
pub fn claim_home(dir: &Path) -> Result<(), String> {
    if locked_home(dir) {
        return Ok(());
    }
    if !is_link(dir) {
        let _ = std::fs::remove_dir(dir);
    }
    create_locked(dir, HOME_LOCK).map_err(|e| format!("{} could not be made: {e}", dir.display()))
}

// Tells whether a drive sits inside this PC and keeps Windows permissions, so no other disk takes its letter.
fn internal_drive(root: &Path) -> bool {
    use windows::Win32::System::SystemServices::FILE_PERSISTENT_ACLS;
    use windows::Win32::System::WindowsProgramming::DRIVE_FIXED;
    let wide = HSTRING::from(root.as_os_str());
    let mut flags = 0u32;
    let fixed = unsafe { GetDriveTypeW(&wide) } == DRIVE_FIXED;
    fixed
        && unsafe { GetVolumeInformationW(&wide, None, None, None, Some(&mut flags), None) }.is_ok()
        && flags & FILE_PERSISTENT_ACLS != 0
        && bus_of(root).is_some_and(is_internal_bus)
}

// Tells whether a disk on this kind of connection stays in the PC, leaving out USB, card readers and mounted images.
fn is_internal_bus(bus: STORAGE_BUS_TYPE) -> bool {
    [
        BusTypeScsi,
        BusTypeAtapi,
        BusTypeAta,
        BusTypeRAID,
        BusTypeSas,
        BusTypeSata,
        BusTypeSpaces,
        BusTypeNvme,
        BusTypeSCM,
        BusTypeUfs,
    ]
    .contains(&bus)
}

// Returns how a drive's disk is connected, or nothing when Windows doesn't say.
fn bus_of(root: &Path) -> Option<STORAGE_BUS_TYPE> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows::Win32::System::Ioctl::{
        PropertyStandardQuery, StorageDeviceProperty, IOCTL_STORAGE_QUERY_PROPERTY, STORAGE_DEVICE_DESCRIPTOR,
        STORAGE_PROPERTY_QUERY,
    };
    let device = format!(r"\\.\{}", root.to_str()?.trim_end_matches('\\'));
    let volume = std::fs::OpenOptions::new().access_mode(0).open(device).ok()?;
    let query = STORAGE_PROPERTY_QUERY {
        PropertyId: StorageDeviceProperty,
        QueryType: PropertyStandardQuery,
        ..Default::default()
    };
    let mut found = STORAGE_DEVICE_DESCRIPTOR::default();
    let mut returned = 0u32;
    unsafe {
        windows::Win32::System::IO::DeviceIoControl(
            HANDLE(volume.as_raw_handle()),
            IOCTL_STORAGE_QUERY_PROPERTY,
            Some(&query as *const _ as *const core::ffi::c_void),
            std::mem::size_of_val(&query) as u32,
            Some(&mut found as *mut _ as *mut core::ffi::c_void),
            std::mem::size_of_val(&found) as u32,
            Some(&mut returned),
            None,
        )
    }
    .ok()?;
    Some(found.BusType)
}

// Shows Windows' folder picker over a window, opened beside the given folder, and returns the folder picked.
pub fn pick_folder(owner: Option<isize>, beside: &Path) -> Option<PathBuf> {
    use windows::Win32::Foundation::ERROR_CANCELLED;
    use windows::Win32::UI::Shell::{
        FileOpenDialog, IFileOpenDialog, IShellItem, SHCreateItemFromParsingName, FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS,
        SIGDN_FILESYSPATH,
    };
    let start = beside.ancestors().skip(1).find(|dir| dir.is_dir());
    let show = || unsafe {
        let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
        dialog.SetOptions(dialog.GetOptions()? | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM)?;
        if let Some(start) = start {
            let item: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(start.as_os_str()), None)?;
            dialog.SetFolder(&item)?;
        }
        dialog.Show(owner.map(|owner| HWND(owner as *mut core::ffi::c_void)))?;
        let name = dialog.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
        let picked = PathBuf::from(name.to_hstring().to_os_string());
        CoTaskMemFree(Some(name.0 as *const core::ffi::c_void));
        Ok::<_, windows::core::Error>(picked)
    };
    let joined = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok();
    let picked = show();
    if joined {
        unsafe { CoUninitialize() };
    }
    picked
        .inspect_err(|e| {
            if e.code() != ERROR_CANCELLED.to_hresult() {
                ilog!("setup: the folder picker did not open ({e})");
            }
        })
        .ok()
}

// ------------ Disk Cleanup Setting ------------
// Uninstall puts back the disk cleanup setting the launcher saved as PeebifyAutorun when it kept D3DSCache from
// Windows' cleanup, written straight to HKLM as setup runs elevated.
const CLEANUP_HANDLER_KEY: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Explorer\VolumeCaches\D3D Shader Cache";
const CLEANUP_AUTORUN_VALUE: &str = "Autorun";
const CLEANUP_SAVED_VALUE: &str = "PeebifyAutorun";
const CLEANUP_NO_VALUE: u32 = u32::MAX;

// Reads the disk cleanup setting saved before Peebify changed it, or nothing when none was saved.
fn saved_cleanup_setting() -> Option<u32> {
    RegKey::predef(HKEY_LOCAL_MACHINE)
        .open_subkey_with_flags(CLEANUP_HANDLER_KEY, KEY_READ | KEY_WOW64_64KEY)
        .ok()?
        .get_value::<u32, _>(CLEANUP_SAVED_VALUE)
        .ok()
}

// Gives the Autorun value to put back for a saved one: nothing when there was no value before.
fn restored_autorun(saved: u32) -> Option<u32> {
    (saved != CLEANUP_NO_VALUE).then_some(saved)
}

// Writes the saved Autorun value back, checks Windows kept it, then drops the saved copy.
fn put_back_cleanup(saved: u32) -> std::io::Result<()> {
    let access = KEY_READ | KEY_SET_VALUE | KEY_WOW64_64KEY;
    let key = RegKey::predef(HKEY_LOCAL_MACHINE).open_subkey_with_flags(CLEANUP_HANDLER_KEY, access)?;
    let wanted = restored_autorun(saved);
    match wanted {
        Some(value) => key.set_value(CLEANUP_AUTORUN_VALUE, &value)?,
        None => match key.delete_value(CLEANUP_AUTORUN_VALUE) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
            _ => {}
        },
    }
    if key.get_value::<u32, _>(CLEANUP_AUTORUN_VALUE).ok() != wanted {
        return Err(std::io::Error::other("Windows didn't keep the change"));
    }
    key.delete_value(CLEANUP_SAVED_VALUE)
}

// Puts back Windows' disk cleanup setting when Peebify changed it.
pub fn restore_disk_cleanup() {
    let Some(saved) = saved_cleanup_setting() else {
        return;
    };
    match put_back_cleanup(saved) {
        Ok(()) => ilog!("uninstall: Windows' disk cleanup setting put back"),
        Err(e) => ilog!("uninstall: Windows' disk cleanup setting stays changed ({e})"),
    }
}

// ------------ Recorder Layer Registrations ------------
// The shader recorder's helper registers its Vulkan layer while it runs. One a crashed helper left is removed at
// uninstall: the desktop user's by setup, the machine's by that helper's own sweep, or by setup when it can't run.
const VK_LAYER_KEY: &str = r"SOFTWARE\Khronos\Vulkan\ImplicitLayers";
const VK_LAYER_MANIFEST: &str = "peebify-vk-layer.json";
const RECORDER_HELPER_NAME: &str = "peebify-shader-rec.exe";
const RECORDER_SWEEP: &str = "--sweep-layers";
const RECORDER_SWEEP_TIMEOUT: Duration = Duration::from_secs(30);
const VK_LAYER_COPIES: [&str; 2] = ["Peebify", "vk"];

// Tells whether a registered implicit layer is the recorder's, by its manifest's file name.
fn is_recorder_layer(name: &str) -> bool {
    let file = name.rsplit(['\\', '/']).next().unwrap_or(name);
    file.eq_ignore_ascii_case(VK_LAYER_MANIFEST)
}

// Lists the recorder's layer registrations in the hive.
fn recorder_layers(hive: &RegKey) -> Vec<String> {
    let Ok(key) = hive.open_subkey_with_flags(VK_LAYER_KEY, KEY_READ | KEY_WOW64_64KEY) else {
        return Vec::new();
    };
    key.enum_values().flatten().map(|(name, _)| name).filter(|name| is_recorder_layer(name)).collect()
}

// Deletes the named layer registrations from the hive and tells whether every one went.
fn delete_recorder_layers(hive: &RegKey, names: &[String]) -> bool {
    let Ok(key) = hive.open_subkey_with_flags(VK_LAYER_KEY, KEY_SET_VALUE | KEY_WOW64_64KEY) else {
        return false;
    };
    names.iter().filter(|name| key.delete_value(name).is_err()).count() == 0
}

// Returns the recorder helper that sweeps the machine's registrations, or nothing when there is nothing to sweep.
fn recorder_sweep_tool(found: bool, install_dir: &Path, exists: impl Fn(&Path) -> bool) -> Option<PathBuf> {
    if !found {
        return None;
    }
    let tool = install_dir.join(consts::RESOURCES_DIR_NAME).join(RECORDER_HELPER_NAME);
    exists(&tool).then_some(tool)
}

// Returns the machine's folder of the recorder's layer copies under ProgramData, or nothing when Windows won't name it.
fn layer_copies_dir() -> Option<PathBuf> {
    program_data_dir().map(|base| VK_LAYER_COPIES.iter().fold(base, |path, part| path.join(part)))
}

// Deletes the recorder's layer copies and the empty Peebify folder above them, never following a link.
fn remove_layer_copies(dir: &Path) {
    if !std::fs::symlink_metadata(dir).is_ok_and(|meta| meta.is_dir() && !meta.file_type().is_symlink()) {
        return;
    }
    match std::fs::remove_dir_all(dir) {
        Ok(()) => ilog!("uninstall: removed the shader recorder's Vulkan layer copies"),
        Err(e) => ilog!("uninstall: the shader recorder's Vulkan layer copies stay ({e})"),
    }
    if let Some(parent) = dir.parent() {
        let _ = std::fs::remove_dir(parent);
    }
}

// Removes the recorder's Vulkan layer registrations the desktop user's hive holds.
pub fn remove_user_recorder_layers() {
    let Ok(user) = user_registry() else {
        return;
    };
    let names = recorder_layers(&user);
    if !names.is_empty() && !delete_recorder_layers(&user, &names) {
        ilog!("uninstall: a registration of the shader recorder's Vulkan layer could not be removed");
    }
}

// Removes the recorder's machine-wide Vulkan layer registration and copies, through the recorder's own sweep first.
pub fn remove_machine_recorder_layers(install_dir: &Path) {
    let machine = RegKey::predef(HKEY_LOCAL_MACHINE);
    let found = !recorder_layers(&machine).is_empty() || layer_copies_dir().is_some_and(|dir| dir.is_dir());
    if let Some(tool) = recorder_sweep_tool(found, install_dir, Path::is_file) {
        ilog!("uninstall: removing the shader recorder's machine-wide Vulkan layer registration");
        match spawn_tracked(&tool, &[RECORDER_SWEEP], tool.parent()).map(|child| child.wait(RECORDER_SWEEP_TIMEOUT)) {
            Ok(Some(0)) => ilog!("uninstall: the shader recorder's Vulkan layer registration was removed"),
            Ok(code) => ilog!("uninstall: the recorder's sweep did not finish ({code:?}), removing it here"),
            Err(e) => ilog!("uninstall: the recorder's sweep could not run ({e}), removing it here"),
        }
    }
    let names = recorder_layers(&machine);
    if !names.is_empty() && !delete_recorder_layers(&machine, &names) {
        ilog!("uninstall: the shader recorder's machine-wide Vulkan layer registration could not be removed");
    }
    if let Some(dir) = layer_copies_dir().filter(|dir| dir.is_dir()) {
        remove_layer_copies(&dir);
    }
}

// ------------ Windows Helpers Tests ------------
// Processes in our session, files in use, named events, the recorder's sweep and its disk cleanup names, command
// lines, SIDs, locked folders set aside, and file versions and image paths.
#[cfg(test)]
mod tests {
    use windows::Win32::Storage::FileSystem::{BusTypeFileBackedVirtual, BusTypeSd, BusTypeUnknown, BusTypeUsb};

    use super::*;

    #[test]
    fn only_processes_in_our_session_count() {
        assert!(in_own_session(Some(1), Some(1)));
        assert!(!in_own_session(Some(1), Some(2)));
        assert!(!in_own_session(Some(1), None));
        assert!(in_own_session(None, Some(2)));
        assert!(in_own_session(None, None));
    }

    #[test]
    fn file_in_use_sees_a_held_file_only() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = create_run_dir("peebify-win-test").unwrap();
        let path = dir.join("hook.dll");
        assert!(!file_in_use(&path));
        std::fs::write(&path, b"MZ").unwrap();
        assert!(!file_in_use(&path));
        let hold = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(windows::Win32::Storage::FileSystem::FILE_SHARE_READ.0)
            .open(&path)
            .unwrap();
        assert!(file_in_use(&path));
        drop(hold);
        assert!(!file_in_use(&path));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn mapped_image_counts_as_in_use() {
        use windows::Win32::Foundation::FreeLibrary;
        use windows::Win32::System::LibraryLoader::{LoadLibraryExW, LOAD_LIBRARY_AS_IMAGE_RESOURCE};
        let dir = create_run_dir("peebify-win-test").unwrap();
        let path = dir.join("hook.dll");
        std::fs::copy(system32_dir().join("version.dll"), &path).unwrap();
        let module =
            unsafe { LoadLibraryExW(&HSTRING::from(path.as_os_str()), None, LOAD_LIBRARY_AS_IMAGE_RESOURCE) }.unwrap();
        assert!(file_in_use(&path));
        unsafe { FreeLibrary(module) }.unwrap();
        assert!(!file_in_use(&path));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_named_event_is_seen_once_set() {
        let name = format!(r"Local\PeebifyTestEvent{}", std::process::id());
        let waiting = NamedEvent::unset(&name).expect("event");
        assert!(!waiting.is_set());
        let _set = NamedEvent::signal(&name).expect("event");
        assert!(waiting.is_set());
        drop(NamedEvent::unset(&name));
        assert!(!waiting.is_set());
    }

    #[test]
    fn the_saved_cleanup_setting_comes_back_as_it_was() {
        assert_eq!(restored_autorun(1), Some(1));
        assert_eq!(restored_autorun(0), Some(0));
        assert_eq!(restored_autorun(CLEANUP_NO_VALUE), None, "no Autorun value before means none after");
    }

    #[test]
    fn the_recorder_sweeps_the_machines_layer_only_when_one_was_left_and_its_helper_is_there() {
        let dir = Path::new(r"C:\Program Files\Peebify Launcher");
        let tool = dir.join(consts::RESOURCES_DIR_NAME).join(RECORDER_HELPER_NAME);
        assert_eq!(recorder_sweep_tool(true, dir, |_| true), Some(tool));
        assert_eq!(recorder_sweep_tool(false, dir, |_| true), None, "nothing left behind");
        assert_eq!(recorder_sweep_tool(true, dir, |_| false), None, "setup removes it itself");
        assert!(is_recorder_layer(r"C:\Users\a\AppData\Roaming\Peebify\shaders\endfield\PEEBIFY-VK-LAYER.json"));
        assert!(!is_recorder_layer(r"C:\Program Files\Overlay\vk-layer.json"));
    }

    #[test]
    fn the_recorder_layer_names_match_the_recorder_helper() {
        let session = include_str!("../../helpers/src/shaders/session.rs");
        assert!(session.contains(&format!(r#"VK_LAYER_KEY: &str = r"{VK_LAYER_KEY}";"#)));
        assert!(session.contains(&format!(r#"VK_LAYER_MANIFEST: &str = "{VK_LAYER_MANIFEST}";"#)));
        let helper = include_str!("../../helpers/src/bin/rec.rs");
        assert!(helper.contains(&format!(r#"SWEEP_LAYERS: &str = "{RECORDER_SWEEP}";"#)));
        let cargo = include_str!("../../helpers/Cargo.toml");
        assert!(cargo.contains(&format!(r#"name = "{}""#, RECORDER_HELPER_NAME.trim_end_matches(".exe"))));
    }

    #[test]
    fn the_disk_cleanup_names_match_the_launcher() {
        let launcher = include_str!("../../launcher/src/backend/shaders/d3dscache.rs");
        assert!(launcher.contains(&format!("const CLEANUP_HANDLER: &str = r\"{CLEANUP_HANDLER_KEY}\";")));
        assert!(launcher.contains(&format!("const CLEANUP_AUTORUN: &str = \"{CLEANUP_AUTORUN_VALUE}\";")));
        assert!(launcher.contains(&format!("const CLEANUP_SAVED: &str = \"{CLEANUP_SAVED_VALUE}\";")));
        assert!(launcher.contains("const CLEANUP_NO_VALUE: u32 = u32::MAX;"));
    }

    #[test]
    fn the_task_names_and_locks_match_the_launcher() {
        let platform = include_str!("../../launcher/src/backend/system/platform.rs");
        assert!(platform.contains(&format!("const TASK_FOLDER: &str = r\"{TASK_FOLDER}\";")));
        assert!(platform.contains(&format!("const MAIN_TASK: &str = \"{MAIN_TASK}\";")));
        assert!(platform.contains(&format!("const STARTUP_TASK: &str = \"{STARTUP_TASK}\";")));
        assert!(platform.contains("format!(\"{base} {sid}\")"));
        let fs_util = include_str!("../../launcher/src/backend/system/fs_util.rs");
        assert!(fs_util.contains("D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA), owned by them"));
        assert!(fs_util.contains("Lock::admins().with(\"FR\", sid)"));
        assert_eq!(readable_lock("S-1-5-21-1"), format!("{ADMINS_LOCK}(A;OICI;FR;;;S-1-5-21-1)"));
    }

    #[test]
    fn command_lines_quote_only_what_needs_it() {
        let line = |args: &[&str]| command_line(&args.iter().map(|a| a.to_string()).collect::<Vec<_>>());
        assert_eq!(line(&["/UPDATE", "--pid", "42"]), "/UPDATE --pid 42");
        let spaced = line(&["--install-dir", r"C:\Users\a b\Peebify Launcher"]);
        assert_eq!(spaced, r#"--install-dir "C:\Users\a b\Peebify Launcher""#);
        assert_eq!(line(&[r"C:\a b\"]), r#""C:\a b\\""#);
        assert_eq!(line(&[r#"say "hi""#]), r#""say \"hi\"""#);
        assert_eq!(line(&[""]), r#""""#);
        assert_eq!(line(&[r"C:\no\spaces\"]), r"C:\no\spaces\");
    }

    #[test]
    fn only_plain_sids_pass() {
        assert!(plain_sid("S-1-5-21-111-222-333-1001"));
        assert!(!plain_sid("S-1-"));
        assert!(!plain_sid("S-1-5-21\\..\\x"));
        assert!(!plain_sid("1-5-21"));
        assert!(session_sid().is_some_and(plain_sid));
    }

    #[test]
    fn a_folder_no_administrator_made_or_a_link_is_set_aside() {
        let own = session_sid().expect("own sid").to_string();
        let lock = format!("D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FA;;;{own})");
        let root = std::env::temp_dir().join(format!("peebify-lock-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let theirs = root.join("theirs");
        std::fs::create_dir(&theirs).unwrap();
        std::fs::write(theirs.join("planted.txt"), b"x").unwrap();
        make_locked_dir(&theirs, &lock).unwrap();
        assert!(theirs.is_dir() && !theirs.join("planted.txt").exists());
        let aside: Vec<String> = std::fs::read_dir(&root)
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with("theirs.set-aside-"))
            .collect();
        assert_eq!(aside.len(), 1);

        let target = root.join("target");
        std::fs::create_dir(&target).unwrap();
        let link = root.join("link");
        let made = std::process::Command::new(system32_dir().join("cmd.exe"))
            .args(["/C", "mklink", "/J"])
            .arg(&link)
            .arg(&target)
            .output()
            .unwrap();
        assert!(made.status.success());
        assert!(is_link(&link) && !is_link(&target));
        assert!(!trusted_chain(&link.join("x"), &root));
        assert!(admin_owned(&link).is_none());
        let _ = std::fs::remove_dir(&link);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn only_a_folder_at_a_drives_top_that_others_cannot_change_is_a_home() {
        let own = session_sid().expect("own sid").to_string();
        let root = std::env::temp_dir().join(format!("peebify-home-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        assert!(others_can(&root, CHANGE_RIGHTS), "a folder this test made is the user's own");
        let locked = root.join("locked");
        create_locked(&locked, &format!("D:P(A;OICI;0x1200a9;;;BU)(A;OICI;FA;;;{own})")).unwrap();
        assert!(!locked_home(&locked) && !can_lock(&root.join("new")), "not at the top of a drive");
        let _ = std::fs::remove_dir_all(&root);

        let program_files = program_files_dir().unwrap();
        assert!(!others_can(&program_files, CHANGE_RIGHTS));
        assert!(!others_can(&windows_dir(), SWAP_RIGHTS));
        assert!(!is_protected(&std::env::temp_dir().join("x.exe")));
        assert!(starts_unasked(&program_files.join("Peebify Launcher")) && !starts_unasked(&root));
        assert!(on_local_drive(&root) && !on_local_drive(Path::new(r"\\localhost\share\Peebify Launcher")));
        assert!(others_can(Path::new(r"C:\PeebifyTestMissing"), 0), "what can't be read is never trusted");
    }

    #[test]
    fn only_a_folder_on_an_internal_drive_is_locked() {
        for bus in [BusTypeSata, BusTypeNvme, BusTypeRAID, BusTypeSpaces] {
            assert!(is_internal_bus(bus));
        }
        for bus in [BusTypeUsb, BusTypeSd, BusTypeFileBackedVirtual, BusTypeUnknown] {
            assert!(!is_internal_bus(bus));
        }
    }

    #[test]
    fn own_process_session_and_image_path_resolve() {
        let pid = std::process::id();
        assert!(session_of(pid).is_some());
        let image = process_image_path(pid).expect("image path");
        let expected = std::env::current_exe().unwrap();
        assert!(image.file_name().unwrap().eq_ignore_ascii_case(expected.file_name().unwrap()));
    }

    #[test]
    fn machine_and_user_folders_resolve() {
        assert!(program_files_dir().is_some_and(|dir| dir.is_dir()));
        assert!(program_data_dir().is_some_and(|dir| dir.is_dir()));
        assert!(user_local_app_data().is_some_and(|dir| dir.is_dir()));
        assert!(!in_program_files(&std::env::temp_dir().join("x.exe")));
        assert!(program_files_dir().is_some_and(|dir| in_program_files(&dir.join("Peebify Launcher").join("x.exe"))));
        assert_eq!(as_desktop_user(|| 5), Some(5), "an unelevated setup already acts as its user");
    }
}
