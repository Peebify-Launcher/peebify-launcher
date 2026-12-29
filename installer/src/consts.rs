// ------------ Installer Constants ------------
// Names and places install and uninstall share: product names, registry keys, swap folders and helper files.
// Also the Program Files install folder, the desktop user's data folders old and new, and the update attempt record.

pub const PRODUCT_NAME: &str = "Peebify Launcher";
pub const PUBLISHER: &str = "Peebify";
pub const MAIN_BINARY: &str = "Peebify Launcher.exe";
pub const APP_IDENTIFIER: &str = "com.peebify.launcher";
pub const DATA_DIR_NAME: &str = "Peebify Launcher";

pub const UNINSTALL_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\Peebify Launcher";
pub const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
pub const RUN_VALUE: &str = "PeebifyLauncher";
pub const LINK_NAME: &str = "peebify";

pub const UNINSTALLER_NAME: &str = "uninstall.exe";
pub const INSTALL_MANIFEST_NAME: &str = "install-manifest.json";
pub const UPDATE_STATE_NAME: &str = ".update-state.json";
pub const UPDATE_TRIAL_NAME: &str = ".update-trial.json";
pub const STAGED_DIR_NAME: &str = ".staged";
pub const BACKUP_DIR_NAME: &str = ".backup";
pub const STAGE_STAMP_NAME: &str = "stage.json";

pub const GAMES_DIR_NAME: &str = "games";

pub const RESOURCES_DIR_NAME: &str = "resources";
pub const HOOK_DLLS: [&str; 2] = ["peebify_helpers.dll", "peebify_shader_recorder.dll"];
pub const HELPER_BINARIES: [&str; 7] = [
    "peebify-mods.exe",
    "peebify-overlay-helper.exe",
    "peebify-shader-rec.exe",
    "peebify-shader-warm.exe",
    "peebify-shader-warm-nt.exe",
    "7z.exe",
    "hpatchz.exe",
];
pub const RETIRED_HELPERS: [&str; 5] = [
    "peebify-fps-helper.exe",
    "peebify-mod-loader.exe",
    "peebify-launch-shim.exe",
    "peebify-gpu-tool.exe",
    "peebify-elevated.exe",
];

// Lists every helper exe setup closes before it touches the install, the ones an older version shipped included.
pub fn helper_names() -> impl Iterator<Item = &'static str> {
    HELPER_BINARIES.into_iter().chain(RETIRED_HELPERS)
}

pub const SHORTCUT_NAME: &str = "Peebify Launcher.lnk";
pub const MIGRATED_SUFFIX: &str = ".migrated";

// Gives the install folder in Program Files, the same for every Windows user.
pub fn default_install_dir() -> std::path::PathBuf {
    crate::win::program_files_dir().unwrap_or_else(|| std::path::PathBuf::from(r"C:\Program Files")).join(PRODUCT_NAME)
}

// Gives the folder older versions installed into by default, under the desktop user's local Programs folder.
pub fn per_user_install_dir() -> Option<std::path::PathBuf> {
    crate::win::user_local_app_data().map(|dir| dir.join("Programs").join(PRODUCT_NAME))
}

pub const USERS_DIR_NAME: &str = "users";
pub const UNINSTALLED_NAME: &str = "uninstalled";
pub const MIGRATION_NAME: &str = "migration.json";
pub const DATA_NAME: &str = "data";

// Gives the machine's own Peebify folder under ProgramData.
pub fn machine_data_dir() -> Option<std::path::PathBuf> {
    crate::win::program_data_dir().map(|dir| dir.join(DATA_DIR_NAME))
}

// Gives the desktop user's locked folder under ProgramData, named by their SID.
pub fn user_root() -> Option<std::path::PathBuf> {
    Some(machine_data_dir()?.join(USERS_DIR_NAME).join(crate::win::session_sid()?))
}

// Gives the launcher's data folder for the desktop user, locked under ProgramData.
pub fn user_data_dir() -> Option<std::path::PathBuf> {
    user_root().map(|root| root.join(DATA_NAME))
}

// Gives the folder in the desktop user's local AppData that holds what they may change: the logs and their mods.
pub fn own_dir() -> Option<std::path::PathBuf> {
    crate::win::user_local_app_data().map(|dir| dir.join(DATA_DIR_NAME))
}

// Gives the data folder older versions kept in the desktop user's roaming AppData.
pub fn old_data_dir() -> Option<std::path::PathBuf> {
    crate::win::user_roaming_app_data().map(|dir| dir.join(DATA_DIR_NAME))
}

// Gives the cache folder older versions kept in the desktop user's local AppData.
pub fn old_cache_dir() -> Option<std::path::PathBuf> {
    crate::win::user_local_app_data().map(|dir| dir.join(APP_IDENTIFIER))
}

pub const UPDATE_ATTEMPT_PATH: [&str; 2] = ["updates", "update-attempt.json"];
pub const FAILED_UPDATE_ATTEMPTS: u32 = 1000;

// Marks a release that was rolled back as failed in both attempt records, so neither launcher installs it on its own.
pub fn mark_update_failed(version: &str) {
    if let Some(data) = user_data_dir() {
        mark_failed_in(&data, version);
    }
    if let Some(data) = old_data_dir() {
        crate::win::as_desktop_user(|| mark_failed_in(&data, version));
    }
}

// Marks the release failed in the attempt record in one data folder, leaving a record for another release alone.
fn mark_failed_in(data: &std::path::Path, version: &str) {
    let path = UPDATE_ATTEMPT_PATH.iter().fold(data.to_path_buf(), |path, part| path.join(part));
    let Some(mut record) =
        std::fs::read(&path).ok().and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
    else {
        return;
    };
    if record.get("version").and_then(|v| v.as_str()) != Some(version) {
        return;
    }
    record["attempts"] = serde_json::json!(FAILED_UPDATE_ATTEMPTS);
    let _ = std::fs::write(&path, record.to_string());
}

#[cfg(test)]
mod tests {
    use super::*;

    const RELEASE_SCRIPT: &str = include_str!("../../xtask/src/build_installer.rs");

    fn shipped_helpers() -> Vec<&'static str> {
        let list = RELEASE_SCRIPT
            .split("const HELPER_ARTIFACTS: &[Helper] = &[")
            .nth(1)
            .and_then(|rest| rest.split("];").next())
            .expect("build_installer.rs lists HELPER_ARTIFACTS");
        list.split("file: \"").skip(1).filter_map(|item| item.split('"').next()).collect()
    }

    fn shipped_tools() -> Vec<String> {
        let list = RELEASE_SCRIPT
            .split("const RESOURCES: &[(&str, &str)] = &[")
            .nth(1)
            .and_then(|rest| rest.split("];").next())
            .expect("build_installer.rs lists RESOURCES");
        list.lines()
            .filter_map(|line| line.split(", ").nth(1))
            .filter_map(|dest| {
                dest.trim().trim_end_matches(',').trim_end_matches(')').trim_matches('"').strip_prefix("resources/")
            })
            .filter(|name| name.ends_with(".exe"))
            .map(str::to_string)
            .collect()
    }

    #[test]
    fn every_shipped_helper_is_released_before_an_update() {
        let helpers = shipped_helpers();
        for name in &helpers {
            if name.ends_with(".dll") {
                assert!(HOOK_DLLS.contains(name), "{name} is shipped but not in HOOK_DLLS");
            } else {
                assert!(HELPER_BINARIES.contains(name), "{name} is shipped but not in HELPER_BINARIES");
            }
        }
        let tools = shipped_tools();
        assert!(tools.iter().any(|name| name == "7z.exe") && tools.iter().any(|name| name == "hpatchz.exe"));
        for name in &tools {
            assert!(HELPER_BINARIES.contains(&name.as_str()), "{name} is shipped but not in HELPER_BINARIES");
        }
        for name in RETIRED_HELPERS {
            assert!(!helpers.contains(&name) && !HELPER_BINARIES.contains(&name), "{name} is retired but still listed");
            assert!(helper_names().any(|known| known == name), "{name} is not closed before an update");
        }
        for name in HELPER_BINARIES.iter().chain(HOOK_DLLS.iter()) {
            assert!(
                helpers.contains(name) || tools.iter().any(|tool| tool == name),
                "{name} is listed but never shipped"
            );
        }
    }
}
