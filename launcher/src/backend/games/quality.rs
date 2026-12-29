// ------------ Resource Quality ------------
// The resource quality a game offers in more than one: which one is chosen, installed and launched, and what a check
// of the files finds. Each publisher answers for its own files.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::backend::downloads::manifest::{self, Entry};
use crate::backend::library::game_profiles::{self, GameProfile};
use crate::backend::system::host::App;

// Returns the quality whose launch arguments Steam's own launch arguments always include.
fn steam_pinned_quality(profile: &GameProfile) -> Option<String> {
    let fixed = profile.steam_launch_args;
    profile.resource_quality?.args.iter().find_map(|(quality, args)| {
        let pinned = !fixed.is_empty() && !args.is_empty() && args.iter().all(|arg| fixed.contains(arg));
        pinned.then(|| quality.to_string())
    })
}

// Returns the quality Steam forces when the game launches through a detected Steam copy.
pub(super) fn steam_quality(app: &App, profile: &GameProfile) -> Option<String> {
    let pinned = steam_pinned_quality(profile)?;
    let config = &app.backend().config;
    let profile_id = game_profiles::profile_id(profile);
    if config.get(&format!("games.{profile_id}.launchViaSteam")) == Value::Bool(false) {
        return None;
    }
    let game_path = config.get(&format!("games.{profile_id}.gamePath"));
    let root = Path::new(game_path.as_str().filter(|p| !p.is_empty())?);
    crate::backend::library::steam::detect(root, profile)?;
    crate::backend::library::steam::steam_exe()?;
    Some(pinned)
}

// Returns the quality Steam forces, else the user's choice when valid, else the default.
pub(super) fn selected_quality(app: &App, profile: &GameProfile) -> Option<String> {
    let default = game_profiles::resource_quality_default(profile)?;
    if let Some(quality) = steam_quality(app, profile) {
        return Some(quality);
    }
    let key = format!("games.{}.resourceQuality", game_profiles::profile_id(profile));
    let chosen = app.backend().config.get(&key);
    Some(match chosen.as_str() {
        Some(q) if game_profiles::offers_quality(profile, q) => q.to_string(),
        _ => default.to_string(),
    })
}

// Returns the preferred quality if it is on disk, else the first one on disk, or None.
pub(super) fn installed_quality(profile: &GameProfile, install_path: &Path, preferred: Option<&str>) -> Option<String> {
    let on_disk = manifest::publisher(profile).qualities_on_disk(profile, install_path);
    preferred.filter(|p| on_disk.iter().any(|q| q == p)).map(str::to_string).or_else(|| on_disk.into_iter().next())
}

// Returns the selected quality when it is on disk, else another quality that is.
pub(super) fn launch_quality(profile: &GameProfile, install_path: &Path, selected: &str) -> String {
    installed_quality(profile, install_path, Some(selected)).unwrap_or_else(|| selected.to_string())
}

// Returns the settings key that notes a pending quality switch.
fn quality_switch_key(profile_id: &str) -> String {
    format!("games.{profile_id}.qualitySwitch")
}

// Clears a pending quality switch note, doing nothing when there is none.
pub(super) fn forget_quality_switch(app: &App, profile_id: &str) {
    let state = app.backend();
    let key = quality_switch_key(profile_id);
    if state.config.get(&key).is_null() {
        return;
    }
    crate::backend::system::config::set_config_value(app, &key, Value::Null);
    state.config.flush();
}

// Notes a pending switch when the selected quality is not among the ones on disk, telling whether there is one.
pub(super) fn note_quality_switch(app: &App, profile: &GameProfile, install_path: &Path) -> bool {
    let Some(quality) = selected_quality(app, profile) else {
        return false;
    };
    let on_disk = manifest::publisher(profile).qualities_on_disk(profile, install_path);
    if on_disk.is_empty() || on_disk.contains(&quality) {
        return false;
    }
    let profile_id = game_profiles::profile_id(profile);
    log::info!(
        "{profile_id} is switching to {} quality ({} on disk).",
        quality.to_ascii_uppercase(),
        on_disk.join(" + ").to_ascii_uppercase()
    );
    crate::backend::system::config::set_config_value(app, &quality_switch_key(profile_id), json!(quality));
    app.backend().config.flush();
    true
}

// ------------ Qualities On Offer ------------
// Which qualities are on disk and how large each one is.

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct QualityBytes {
    pub download_bytes: f64,
    pub install_bytes: f64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct ResourceQualities {
    pub installed: Vec<String>,
    pub sizes: HashMap<String, QualityBytes>,
    pub steam_quality: Option<String>,
}

// Refuses a game id that names no known game and returns the named game, or the active one for an empty id.
fn known_or_active(app: &App, game_id: &str) -> Result<String, String> {
    if let Some(refusal) = crate::backend::unknown_game_refusal(Some(game_id)) {
        return Err(crate::backend::refusal_text(&refusal));
    }
    Ok(if game_id.is_empty() { app.backend().config.active_game_id() } else { game_id.to_string() })
}

// Returns which qualities are on disk, the one Steam forces and, when asked, each quality's sizes.
pub(crate) async fn get_resource_quality(
    app: &App,
    game_id: &str,
    with_sizes: bool,
) -> Result<ResourceQualities, String> {
    let game_id = known_or_active(app, game_id)?;
    let profile = game_profiles::profile(&game_id);
    if profile.resource_quality.is_none() {
        return Ok(ResourceQualities::default());
    }
    let publisher = manifest::publisher(profile);
    let key = format!("games.{}.gamePath", game_profiles::profile_id(profile));
    let game_path = app.backend().config.get(&key);
    let installed = match game_path.as_str().filter(|p| !p.is_empty()) {
        Some(path) => publisher.qualities_on_disk(profile, Path::new(path)),
        None => Vec::new(),
    };
    let sizes = match with_sizes {
        true => publisher.quality_sizes(profile).await.unwrap_or_else(|e| {
            log::debug!("Resource quality sizes unavailable for {game_id}: {e}");
            HashMap::new()
        }),
        false => HashMap::new(),
    };
    Ok(ResourceQualities { installed, sizes, steam_quality: steam_quality(app, profile) })
}

// ------------ Quality Check ------------
// Compares what is selected with what is on disk and with what a launch would pass the game, counting each quality's
// own files against its file list. It changes nothing: the answer decides whether Apply or a repair is what is needed.

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct QualityFiles {
    pub present: f64,
    pub total: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct QualityCheck {
    pub selected: String,
    pub launch_with: String,
    pub on_disk: Vec<String>,
    pub files: HashMap<String, QualityFiles>,
}

// Counts the entries present on disk at their listed size, and the total.
pub(super) fn count_present(install_path: &Path, entries: &[Entry]) -> QualityFiles {
    let present = entries
        .iter()
        .filter(|entry| {
            crate::backend::system::fs_util::safe_join(install_path, &entry.path)
                .ok()
                .and_then(|path| std::fs::metadata(path).ok())
                .is_some_and(|meta| meta.is_file() && meta.len() == entry.size)
        })
        .count();
    QualityFiles { present: present as f64, total: entries.len() as f64 }
}

// Reports the selected, on-disk and launch quality with each quality's file counts, changing nothing.
pub(crate) async fn check_resource_quality(app: &App, game_id: &str) -> Result<QualityCheck, String> {
    let game_id = known_or_active(app, game_id)?;
    let profile = game_profiles::profile(&game_id);
    let name = game_profiles::display_name(profile);
    let Some(selected) = selected_quality(app, profile) else {
        return Err(format!("{name} has no resource quality to check."));
    };
    let game_path = app.backend().config.get(&format!("games.{}.gamePath", game_profiles::profile_id(profile)));
    let Some(path) = game_path.as_str().filter(|p| !p.is_empty()).map(PathBuf::from).filter(|p| p.is_dir()) else {
        return Err(format!("{name} isn't installed."));
    };
    let publisher = manifest::publisher(profile);
    let on_disk = publisher.qualities_on_disk(profile, &path);
    let mut asked = on_disk.clone();
    if !asked.contains(&selected) {
        asked.push(selected.clone());
    }
    let files = publisher.quality_files(profile, &path, &asked).await?;
    let launch_with = launch_quality(profile, &path, &selected);
    log::info!(
        "{name}: quality check: selected {selected}, on disk {on_disk:?}, launches at {launch_with}, files {files:?}"
    );
    Ok(QualityCheck { selected, launch_with, on_disk, files })
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use crate::backend::library::game_profiles::Choices;

    use super::*;

    #[test]
    fn steam_pins_the_quality_its_launch_entry_passes() {
        assert_eq!(steam_pinned_quality(game_profiles::profile("wuwa")), None);
        let steam = |steam_launch_args| GameProfile {
            steam_launch_args,
            resource_quality: Some(Choices { args: &[("hd", &["-krqlv=hd"])], default: "hd" }),
            ..GameProfile::BLANK
        };
        let pinned = steam(&["-krqlv=hd"]);
        assert_eq!(steam_pinned_quality(&pinned).as_deref(), Some("hd"));
        assert_eq!(steam_pinned_quality(game_profiles::profile("pgr")), None);
        let unpinned = steam(&["-dx12"]);
        assert_eq!(steam_pinned_quality(&unpinned), None);
    }
}
