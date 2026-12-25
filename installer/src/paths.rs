// ------------ Folder Safety ------------
// Decides which folders setup may install into or move from, and which game folders uninstall may delete. Drive
// roots, Windows' own folders and your own Documents or Desktop are refused so nothing important is lost.

use std::path::{Path, PathBuf};

use crate::consts;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    NotSpecific,
    SystemOwned,
    UserContent,
    NotLocal,
    InsideInstall,
}

impl Refusal {
    // Returns the plain advice shown when setup refuses a folder for this reason.
    pub fn message(&self) -> &'static str {
        match self {
            Refusal::NotSpecific => {
                "Choose a folder inside a drive, not the drive itself. \
                 Setup needs a folder of its own so uninstalling can clean up after it."
            }
            Refusal::SystemOwned => {
                "That folder belongs to Windows. Pick somewhere else, such as \
                 a folder on another drive."
            }
            Refusal::UserContent => {
                "That is one of your own folders, and uninstalling Peebify would try \
                 to remove it. Pick a new folder. Adding \"Peebify Launcher\" to the \
                 end is enough."
            }
            Refusal::NotLocal => "Peebify Launcher needs a folder on one of this PC's own drives.",
            Refusal::InsideInstall => "That folder is inside the Peebify Launcher you have now. Pick one outside it.",
        }
    }
}

const USER_FOLDER_NAMES: [&str; 8] =
    ["Desktop", "Documents", "Downloads", "Pictures", "Videos", "Music", "Saved Games", "Favorites"];

// Returns the folder an environment variable names, or nothing when it is unset or empty.
fn env_dir(key: &str) -> Option<PathBuf> {
    std::env::var_os(key).map(PathBuf::from).filter(|p| !p.as_os_str().is_empty())
}

// Drops the long path prefix and turns forward slashes into backslashes.
fn strip_verbatim(p: &Path) -> PathBuf {
    let Some(raw) = p.to_str() else {
        return p.to_path_buf();
    };
    let slashed = raw.replace('/', "\\");
    if let Some(rest) = slashed.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    PathBuf::from(slashed.strip_prefix(r"\\?\").unwrap_or(&slashed))
}

// Returns the absolute form of a path with dot segments resolved, without touching the disk.
fn lexical(p: &Path) -> PathBuf {
    let plain = strip_verbatim(p);
    std::path::absolute(&plain).unwrap_or(plain)
}

// Resolves a path through links for the part that exists, keeping the missing tail as written.
fn resolved(p: &Path) -> PathBuf {
    let lexical = lexical(p);
    let mut tail = Vec::new();
    let mut cur = lexical.as_path();
    loop {
        if let Ok(real) = std::fs::canonicalize(cur) {
            let mut out = strip_verbatim(&real);
            out.extend(tail.iter().rev());
            return out;
        }
        match (cur.parent(), cur.file_name()) {
            (Some(parent), Some(name)) => {
                tail.push(name);
                cur = parent;
            }
            _ => return lexical.clone(),
        }
    }
}

// Returns a lowercase list of path parts so two spellings of one folder compare equal.
fn path_key(p: &Path) -> Vec<String> {
    resolved(p).components().map(|c| c.as_os_str().to_string_lossy().to_lowercase()).collect()
}

// Returns an absolute install folder in its clean form, leaving relative ones as given.
pub fn normalize_install_dir(dir: &Path) -> PathBuf {
    if dir.is_absolute() {
        lexical(dir)
    } else {
        dir.to_path_buf()
    }
}

// Tells whether two paths name the same place, ignoring case, slashes and dot segments.
pub fn same_path(a: &Path, b: &Path) -> bool {
    path_key(a) == path_key(b)
}

// Tells whether a path lies below a root folder, never counting the root itself.
pub fn is_strictly_inside(path: &Path, root: &Path) -> bool {
    let path = path_key(path);
    let root = path_key(root);
    path.len() > root.len() && path.starts_with(&root)
}

// Returns the Windows folder, which setup must never install into.
fn system_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(windir) = env_dir("SystemRoot").or_else(|| env_dir("windir")) {
        dirs.push(windir);
    }
    dirs
}

// Returns the Program Files and ProgramData folders, which need admin rights to write.
fn program_dirs() -> Vec<PathBuf> {
    ["ProgramFiles", "ProgramFiles(x86)", "ProgramData"].into_iter().filter_map(env_dir).collect()
}

// Lists the user, OneDrive and app data folders setup must not take over, for its own user and the desktop's.
fn user_content_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let mut onedrive_roots: Vec<PathBuf> =
        ["OneDrive", "OneDriveConsumer", "OneDriveCommercial"].into_iter().filter_map(env_dir).collect();
    for profile in env_dir("USERPROFILE").into_iter().chain(crate::win::user_profile_dir()) {
        dirs.extend(USER_FOLDER_NAMES.iter().map(|name| profile.join(name)));
        onedrive_roots.push(profile.join("OneDrive"));
        dirs.push(profile);
    }
    for root in onedrive_roots {
        dirs.extend(USER_FOLDER_NAMES.iter().map(|name| root.join(name)));
        dirs.push(root);
    }
    dirs.extend(crate::win::user_known_folders());
    for key in ["APPDATA", "LOCALAPPDATA", "PUBLIC"] {
        if let Some(dir) = env_dir(key) {
            dirs.push(dir);
        }
    }
    let data = [consts::user_data_dir(), consts::old_data_dir(), consts::old_cache_dir()];
    dirs.extend(data.into_iter().flatten());
    dirs
}

// Accepts a folder for an install or an older one to move from, else says why: a drive's root, Windows' or yours.
pub fn validate_install_dir(dir: &Path) -> Result<(), Refusal> {
    if !dir.is_absolute() {
        return Err(Refusal::NotSpecific);
    }
    let target = path_key(dir);
    if target == path_key(&consts::default_install_dir()) {
        return Ok(());
    }
    if target.len() < 3 {
        return Err(Refusal::NotSpecific);
    }
    let within_any = |dirs: Vec<PathBuf>| dirs.iter().any(|p| target.starts_with(&path_key(p)));
    let in_program_files = crate::win::program_files_dir().is_some_and(|folder| is_strictly_inside(dir, &folder));
    if within_any(system_dirs()) || (within_any(program_dirs()) && !in_program_files) {
        return Err(Refusal::SystemOwned);
    }
    if user_content_dirs().iter().any(|p| path_key(p) == target) {
        return Err(Refusal::UserContent);
    }
    Ok(())
}

// Tells whether a folder is the default install folder.
pub fn is_default_install_dir(dir: &Path) -> bool {
    same_path(dir, &consts::default_install_dir())
}

// Tells whether this is where Peebify is or goes by default, so an update stays in it.
pub fn is_install_home(dir: &Path) -> bool {
    is_default_install_dir(dir) || crate::win::registered_install_location().is_some_and(|home| same_path(&home, dir))
}

// Accepts a folder to install into, else says why, adding network drives and the inside of the install in use.
pub fn may_install_into(dir: &Path) -> Result<(), Refusal> {
    validate_install_dir(dir)?;
    if !crate::win::on_local_drive(dir) {
        return Err(Refusal::NotLocal);
    }
    let inside = crate::win::registered_install_location().is_some_and(|home| is_strictly_inside(dir, &home));
    if inside {
        return Err(Refusal::InsideInstall);
    }
    Ok(())
}

// Picks the folder when no one chose: where Peebify is, the one an older install was put in, else Program Files.
pub fn home_for(old: Option<&Path>) -> PathBuf {
    let chosen = old.filter(|old| consts::per_user_install_dir().is_none_or(|default| !same_path(old, &default)));
    crate::win::registered_install_location()
        .filter(|dir| may_install_into(dir).is_ok())
        .or_else(|| chosen.map(normalize_install_dir))
        .unwrap_or_else(consts::default_install_dir)
}

// Returns the folder to use for a picked one: itself when it is empty, named for us or ours, else a new one inside it.
pub fn folder_in(picked: &Path) -> PathBuf {
    let empty = std::fs::read_dir(picked).is_ok_and(|mut entries| entries.next().is_none());
    let named = picked.file_name().is_some_and(|name| name.eq_ignore_ascii_case(consts::PRODUCT_NAME));
    let ours = picked.join(consts::INSTALL_MANIFEST_NAME).is_file();
    if validate_install_dir(picked).is_ok() && (empty || named || ours) {
        normalize_install_dir(picked)
    } else {
        normalize_install_dir(&picked.join(consts::PRODUCT_NAME))
    }
}

// Tells whether a folder holds files and has no install record of ours.
pub fn is_foreign_non_empty(dir: &Path) -> bool {
    if dir.join(consts::INSTALL_MANIFEST_NAME).exists() {
        return false;
    }
    std::fs::read_dir(dir).map(|mut entries| entries.next().is_some()).unwrap_or(false)
}

// Tells whether setup may own an existing folder: it holds our record, or is empty and named for us.
pub fn may_claim_existing_dir(dir: &Path) -> bool {
    if dir.join(consts::INSTALL_MANIFEST_NAME).exists() {
        return true;
    }
    let empty = std::fs::read_dir(dir).map(|mut entries| entries.next().is_none()).unwrap_or(false);
    empty && dir.file_name().is_some_and(|name| name.to_string_lossy().eq_ignore_ascii_case(consts::PRODUCT_NAME))
}

// Tells whether a game folder may be deleted, refusing roots and folders that contain protected ones.
pub fn safe_to_remove_game_dir(dir: &Path) -> bool {
    if !dir.is_absolute() {
        return false;
    }
    let target = path_key(dir);
    if target.len() < 3 {
        return false;
    }
    let mut protected: Vec<PathBuf> = Vec::new();
    protected.extend(system_dirs());
    protected.extend(program_dirs());
    protected.extend(user_content_dirs());
    protected.push(consts::default_install_dir());
    !protected.iter().any(|p| path_key(p).starts_with(&target))
}

// Tells whether a folder sits inside a Steam library's steamapps common folder.
pub fn in_steam_library(dir: &Path) -> bool {
    let named = |p: &Path, name: &str| p.file_name().is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case(name));
    dir.ancestors()
        .any(|current| named(current, "common") && current.parent().is_some_and(|parent| named(parent, "steamapps")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile() -> PathBuf {
        env_dir("USERPROFILE").expect("USERPROFILE is set")
    }

    fn slashed(p: &Path) -> PathBuf {
        PathBuf::from(p.to_string_lossy().replace('\\', "/"))
    }

    fn scratch(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("peebify-paths-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("create scratch dir");
        root
    }

    #[test]
    fn strip_verbatim_handles_prefixes_and_slashes() {
        assert_eq!(strip_verbatim(Path::new(r"\\?\C:\Games\Peebify")), PathBuf::from(r"C:\Games\Peebify"));
        assert_eq!(strip_verbatim(Path::new(r"\\?\UNC\server\share\x")), PathBuf::from(r"\\server\share\x"));
        assert_eq!(strip_verbatim(Path::new("C:/Games/Peebify")), PathBuf::from(r"C:\Games\Peebify"));
    }

    #[test]
    fn same_path_ignores_case_separators_and_dot_segments() {
        let base = r"C:\PeebifyTestMissing\Peebify";
        for other in [
            r"c:\peebifytestmissing\peebify\",
            "C:/PeebifyTestMissing/Peebify",
            r"C:\PeebifyTestMissing\x\..\Peebify",
            r"C:\PeebifyTestMissing\.\Peebify",
            r"\\?\C:\PeebifyTestMissing\Peebify",
            r"C:\PeebifyTestMissing\\Peebify",
        ] {
            assert!(same_path(Path::new(base), Path::new(other)), "{other}");
        }
        assert!(!same_path(Path::new(base), Path::new(r"C:\PeebifyTestMissing\Peebify Launcher")));
    }

    #[test]
    fn strictly_inside_needs_a_real_child() {
        let root = scratch("inside");
        std::fs::create_dir_all(root.join("sub")).expect("create test dir");
        assert!(is_strictly_inside(&root.join("sub").join("x.dll"), &root));
        assert!(is_strictly_inside(&slashed(&root.join("Missing")), &root));
        assert!(is_strictly_inside(&root.join("SUB"), &slashed(&root)));
        assert!(!is_strictly_inside(&root, &root));
        assert!(!is_strictly_inside(&root.join("sub").join(".."), &root));
        assert!(!is_strictly_inside(&root.join("..").join("elsewhere"), &root));
        assert!(!is_strictly_inside(&root.with_extension("x").join("a"), &root));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn normalize_install_dir_resolves_lexically() {
        assert_eq!(
            normalize_install_dir(Path::new("C:/Games/x/../Peebify Launcher")),
            PathBuf::from(r"C:\Games\Peebify Launcher")
        );
        assert_eq!(normalize_install_dir(Path::new("Peebify Launcher")), PathBuf::from("Peebify Launcher"));
    }

    #[test]
    fn user_folders_are_refused_however_they_are_written() {
        let profile = profile();
        let music = profile.join("Music");
        for dir in [
            slashed(&music),
            profile.join("x").join("..").join("Music"),
            PathBuf::from(format!(r"\\?\{}", music.display())),
            music,
            slashed(&profile),
            profile.join("OneDrive").join("Pictures"),
        ] {
            assert_eq!(validate_install_dir(&dir), Err(Refusal::UserContent), "{}", dir.display());
        }
    }

    #[test]
    fn known_folders_are_refused() {
        for dir in crate::win::user_known_folders() {
            assert!(validate_install_dir(&dir).is_err(), "{}", dir.display());
            assert!(validate_install_dir(&slashed(&dir)).is_err(), "{}", dir.display());
        }
    }

    #[test]
    fn folder_inside_a_user_folder_is_allowed() {
        let dir = profile().join("Music").join(consts::PRODUCT_NAME);
        assert_eq!(validate_install_dir(&dir), Ok(()));
    }

    #[test]
    fn drive_roots_and_relative_paths_are_refused() {
        for raw in [r"C:\", "C:/", r"C:\x\..", r"C:\Games\..\.", r"\\?\C:\", "Peebify"] {
            assert_eq!(validate_install_dir(Path::new(raw)), Err(Refusal::NotSpecific), "{raw}");
        }
    }

    #[test]
    fn program_files_itself_and_program_data_are_refused_but_a_folder_in_program_files_is_not() {
        let program_files = crate::win::program_files_dir().unwrap();
        assert_eq!(validate_install_dir(&slashed(&program_files.join("Peebify"))), Ok(()));
        assert!(validate_install_dir(&slashed(&program_files)).is_err());
        let data = crate::win::program_data_dir().unwrap();
        assert_eq!(validate_install_dir(&slashed(&data.join("Peebify"))), Err(Refusal::SystemOwned));
    }

    #[test]
    fn default_install_dir_is_accepted_in_any_spelling() {
        let default = consts::default_install_dir();
        assert_eq!(validate_install_dir(&slashed(&default)), Ok(()));
        assert!(is_default_install_dir(&slashed(&default)));
    }

    #[test]
    fn any_folder_of_its_own_on_a_local_drive_can_be_installed_into() {
        assert_eq!(may_install_into(&slashed(&consts::default_install_dir())), Ok(()));
        assert_eq!(may_install_into(&profile().join("Games").join("My Launcher")), Ok(()));
        assert_eq!(may_install_into(Path::new(r"C:\Games\Peebify")), Ok(()));
        assert_eq!(may_install_into(Path::new(r"\\localhost\share\Peebify Launcher")), Err(Refusal::NotLocal));
        assert_eq!(may_install_into(Path::new(r"C:\")), Err(Refusal::NotSpecific));
    }

    #[test]
    fn a_picked_folder_is_used_as_it_is_unless_it_holds_other_files() {
        let root = scratch("picked");
        let (mine, busy) = (root.join("My Launcher"), root.join("Games"));
        for dir in [&mine, &busy] {
            std::fs::create_dir_all(dir).expect("create test dir");
        }
        std::fs::write(busy.join("notes.txt"), b"x").expect("write test file");
        assert_eq!(folder_in(&mine), mine);
        assert_eq!(folder_in(&busy), busy.join(consts::PRODUCT_NAME));
        std::fs::write(mine.join(consts::INSTALL_MANIFEST_NAME), b"{}").expect("write manifest");
        assert_eq!(folder_in(&mine), mine);
        let _ = std::fs::remove_dir_all(&root);

        assert_eq!(folder_in(&profile()), profile().join(consts::PRODUCT_NAME));
        assert_eq!(folder_in(&crate::win::program_files_dir().unwrap()), consts::default_install_dir());
        assert_eq!(folder_in(Path::new(r"C:\")), Path::new(r"C:\").join(consts::PRODUCT_NAME));
    }

    #[test]
    fn an_older_install_stays_in_the_folder_its_user_picked() {
        let shared = home_for(None);
        assert!(is_install_home(&shared));
        assert_eq!(home_for(consts::per_user_install_dir().as_deref()), shared);
        let picked = Path::new(r"C:\Games\My Launcher");
        let registered = crate::win::registered_install_location().is_some();
        assert_eq!(home_for(Some(picked)), if registered { shared } else { picked.to_path_buf() });
    }

    #[test]
    fn game_dir_removal_refuses_protected_ancestors() {
        let profile = profile();
        assert!(!safe_to_remove_game_dir(&slashed(&profile)));
        assert!(!safe_to_remove_game_dir(&profile.join("Games").join("..")));
        assert!(!safe_to_remove_game_dir(Path::new("C:/")));
        assert!(safe_to_remove_game_dir(&profile.join("PeebifyTestMissing").join("Some Game")));
    }

    #[test]
    fn steam_library_is_detected_from_any_ancestor() {
        assert!(in_steam_library(Path::new("D:/SteamLibrary/steamapps/common/Wuthering Waves")));
        assert!(in_steam_library(Path::new("C:\\Program Files (x86)\\Steam\\SteamApps\\Common\\Game\\Client")));
        assert!(!in_steam_library(Path::new("D:/Games/common/Game")));
        assert!(!in_steam_library(Path::new("D:/steamapps/Game")));
        assert!(!in_steam_library(Path::new("D:/Games/Wuthering Waves")));
    }

    #[test]
    fn existing_dir_is_claimed_only_when_named_for_the_product_or_ours() {
        let root = scratch("claim");
        let named = root.join(consts::PRODUCT_NAME);
        let music = root.join("Music");
        let busy = root.join("Busy").join(consts::PRODUCT_NAME);
        let ours = root.join("Ours");
        for dir in [&named, &music, &busy, &ours] {
            std::fs::create_dir_all(dir).expect("create test dir");
        }
        std::fs::write(busy.join("notes.txt"), b"x").expect("write test file");
        std::fs::write(ours.join(consts::INSTALL_MANIFEST_NAME), b"{}").expect("write manifest");

        assert!(may_claim_existing_dir(&named));
        assert!(!may_claim_existing_dir(&music));
        assert!(!may_claim_existing_dir(&busy));
        assert!(may_claim_existing_dir(&ours));

        let _ = std::fs::remove_dir_all(&root);
    }
}
