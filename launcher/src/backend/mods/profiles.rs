// ------------ Mod Profiles ------------
// Named sets of mods per game. Applying a profile turns on its mods, except those switched off inside it, and turns off
// the rest. Profiles live in mods/profiles.json in the launcher's data folder.

use std::path::PathBuf;

use serde_json::{json, Value};

use crate::backend::library::game_profiles;
use crate::backend::system::host::App;
use crate::backend::mods::files::ModFailure;

const PROFILES_FILE: &str = "profiles.json";
pub(crate) const MAX_PROFILES_PER_GAME: usize = 50;
const MAX_NAME_LEN: usize = 60;
const MAX_MODS_PER_PROFILE: usize = 2000;
const OFF_IDS: &str = "offIds";

pub(crate) static PROFILES_LOCK: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

// Returns the full path of the mod profiles file.
fn profiles_path(app: &App) -> PathBuf {
    super::mods_root(app).join(PROFILES_FILE)
}

// Reads the profiles store, giving an empty object when the file is missing or not an object.
pub(crate) fn load_store(app: &App) -> Result<Value, String> {
    crate::backend::system::fs_util::read_kept_json_store(&profiles_path(app))
        .map(|stored| stored.filter(Value::is_object).unwrap_or_else(|| json!({})))
}

// Tells whether the game has a mod setup, so it can have mod profiles.
pub(crate) fn supports_mods(game_id: &str) -> bool {
    game_profiles::known_profile(game_id).and_then(game_profiles::mod_config).is_some()
}

// Keeps saved profiles for games with a mod definition even when support is temporarily disabled.
fn moddable_only(store: &Value) -> Value {
    let kept: serde_json::Map<String, Value> = store
        .as_object()
        .map(|map| {
            map.iter()
                .filter(|(id, _)| game_profiles::known_profile(id).and_then(game_profiles::mod_definition).is_some())
                .map(|(game_id, entry)| (game_id.clone(), entry.clone()))
                .collect()
        })
        .unwrap_or_default();
    Value::Object(kept)
}

// Saves the store atomically, dropping games without a mod definition.
pub(crate) fn write_store(app: &App, store: &Value) -> Result<(), String> {
    let body = serde_json::to_string_pretty(&moddable_only(store)).map_err(|e| e.to_string())?;
    crate::backend::system::fs_util::write_atomic(&profiles_path(app), body.as_bytes())
}

// Trims a profile name to the length limit, falling back to Profile when it is empty.
pub(crate) fn clean_name(raw: &str) -> String {
    let trimmed: String = raw.trim().chars().take(MAX_NAME_LEN).collect();
    if trimmed.is_empty() {
        "Profile".to_string()
    } else {
        trimmed
    }
}

// Returns the game's saved profiles, or an empty list when it has none.
pub(crate) fn profiles_of(store: &Value, game_id: &str) -> Vec<Value> {
    store[game_id]["profiles"]
        .as_array()
        .map(|profiles| profiles.iter().filter(|p| p.is_object()).cloned().collect())
        .unwrap_or_default()
}

// Finds where a profile with the given id sits in the list.
pub(crate) fn find_index(profiles: &[Value], profile_id: &str) -> Option<usize> {
    profiles.iter().position(|p| p["id"].as_str() == Some(profile_id))
}

// Reads a JSON array as a list of strings, skipping anything that is not a string.
pub(crate) fn string_list(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect())
        .unwrap_or_default()
}

// Returns the mod ids a profile holds.
pub(crate) fn mod_ids_of(profile: &Value) -> Vec<String> {
    string_list(Some(&profile["modIds"]))
}

// Returns the ids of the profile's mods that are switched off inside it.
pub(crate) fn off_ids_of(profile: &Value) -> Vec<String> {
    string_list(Some(&profile[OFF_IDS]))
}

// Saves the profile's switched-off ids, keeping only members and leaving the key out when none are left.
fn set_off_ids(profile: &mut Value, mut off: Vec<String>) {
    let members = mod_ids_of(profile);
    let mut seen = std::collections::HashSet::new();
    off.retain(|id| members.contains(id) && seen.insert(id.clone()));
    match profile.as_object_mut() {
        Some(map) if off.is_empty() => {
            map.remove(OFF_IDS);
        }
        Some(map) => {
            map.insert(OFF_IDS.to_string(), json!(off));
        }
        None => {}
    }
}

// Returns the mods applying the profile turns on: its members that are not switched off inside it.
fn wanted_on(profile: &Value) -> std::collections::HashSet<String> {
    let off = off_ids_of(profile);
    mod_ids_of(profile).into_iter().filter(|id| !off.contains(id)).collect()
}

// Takes the given mods out of a profile and out of its switched-off list, telling whether anything changed.
fn drop_from_profile(profile: &mut Value, mod_ids: &[String]) -> bool {
    let (members, off) = (mod_ids_of(profile), off_ids_of(profile));
    let kept: Vec<String> = members.iter().filter(|id| !mod_ids.contains(id)).cloned().collect();
    if kept.len() == members.len() && !off.iter().any(|id| mod_ids.contains(id)) {
        return false;
    }
    profile["modIds"] = json!(kept);
    set_off_ids(profile, off);
    true
}

// Notes a member switched on or off inside the profile, telling whether its switched-off list changed.
fn note_switch(profile: &mut Value, mod_id: &str, on: bool) -> bool {
    if !mod_ids_of(profile).iter().any(|id| id == mod_id) {
        return false;
    }
    let mut off = off_ids_of(profile);
    let was_off = off.iter().any(|id| id == mod_id);
    if on == !was_off {
        return false;
    }
    if on {
        off.retain(|id| id != mod_id);
    } else {
        off.push(mod_id.to_string());
    }
    set_off_ids(profile, off);
    true
}

// Returns the folder renames that bring the mods on disk in line with the mods a profile wants on.
fn apply_plan(present: &[super::ModView], wanted: &std::collections::HashSet<String>) -> Vec<(String, bool)> {
    present
        .iter()
        .filter_map(|m| {
            let want = wanted.contains(&m.mod_id);
            (want != m.enabled).then(|| (m.folder.clone(), want))
        })
        .collect()
}

// Builds a new profile with a fresh id, a cleaned name and the creation time.
fn new_profile(name: &str, mod_ids: Vec<String>) -> Value {
    json!({
        "id": uuid::Uuid::new_v4().to_string(),
        "name": clean_name(name),
        "modIds": mod_ids,
        "createdAt": jiff::Timestamp::now().to_string(),
    })
}

// Removes a trailing numbered copy suffix such as (2) from a name, leaving other brackets alone.
pub(crate) fn strip_copy_suffix(name: &str) -> &str {
    let Some(open) = name.rfind(" (") else {
        return name;
    };
    match name[open + 2..].strip_suffix(')') {
        Some(number) if !number.is_empty() && number.chars().all(|c| c.is_ascii_digit()) => &name[..open],
        _ => name,
    }
}

// Returns the game's profiles and active id, making a Default one from the enabled mods if none exist.
fn seeded_profiles(app: &App, game_id: &str, store: &mut Value) -> (Vec<Value>, String) {
    if !supports_mods(game_id) {
        return (Vec::new(), String::new());
    }
    let profiles = profiles_of(store, game_id);
    if !profiles.is_empty() {
        let active = store[game_id]["active"]
            .as_str()
            .filter(|id| find_index(&profiles, id).is_some())
            .map(str::to_string)
            .unwrap_or_else(|| profiles[0]["id"].as_str().unwrap_or_default().to_string());
        return (profiles, active);
    }

    let enabled: Vec<String> =
        super::files::snapshot(app, game_id).into_iter().filter(|m| m.enabled).map(|m| m.mod_id).collect();

    let profile = new_profile("Default", enabled);
    let id = profile["id"].as_str().unwrap_or_default().to_string();
    store[game_id] = json!({ "active": id, "profiles": [profile.clone()] });
    if let Err(e) = write_store(app, store) {
        log::warn!("mod-profiles: could not seed a default profile for {game_id}: {e}");
    }
    (vec![profile], id)
}

// Returns the name of the game's active profile, or nothing when there is none.
pub(super) fn active_profile_name(app: &App, game_id: &str) -> Option<String> {
    let store = {
        let _guard = PROFILES_LOCK.lock();
        load_store(app).ok()?
    };
    let profiles = profiles_of(&store, game_id);
    let index = find_index(&profiles, store[game_id]["active"].as_str()?)?;
    profiles[index]["name"].as_str().map(str::to_string)
}

// Returns the game's profiles and active id under the lock, seeding a Default one when needed.
pub(crate) fn ensure_game(app: &App, game_id: &str) -> (Vec<Value>, String) {
    let _guard = PROFILES_LOCK.lock();
    match load_store(app) {
        Ok(mut store) => seeded_profiles(app, game_id, &mut store),
        Err(e) => {
            log::warn!("mod-profiles: could not load the profiles of {game_id}: {e}");
            (Vec::new(), String::new())
        }
    }
}

// Runs an edit on the game's profiles under the lock and saves, keeping a valid profile active.
fn mutate<T>(
    app: &App,
    game_id: &str,
    edit: impl FnOnce(&mut Vec<Value>, &mut String) -> Result<T, String>,
) -> Result<T, String> {
    if !supports_mods(game_id) {
        return Err("This game does not support mods.".to_string());
    }
    let _guard = PROFILES_LOCK.lock();
    let mut store = load_store(app)?;
    let (mut profiles, mut active) = seeded_profiles(app, game_id, &mut store);

    let outcome = edit(&mut profiles, &mut active)?;

    if find_index(&profiles, &active).is_none() {
        active = profiles.first().and_then(|p| p["id"].as_str()).unwrap_or_default().to_string();
    }
    store[game_id] = json!({ "active": active, "profiles": profiles });
    write_store(app, &store)?;
    Ok(outcome)
}

// Resolves the game a profile call names, or the active one, and refuses games without mod support.
fn game_id_from(app: &App, game_id: Option<&str>) -> Result<String, String> {
    let profile = super::game_profile(app, game_id)?;
    if game_profiles::mod_config(profile).is_none() {
        return Err(format!("{} does not support mods.", game_profiles::display_name(profile)));
    }
    Ok(game_profiles::profile_id(profile).to_string())
}

// Reads the game and the profile id a profile call is aimed at.
fn target(app: &App, game_id: Option<&str>, profile_id: &str) -> Result<(String, String), String> {
    let game_id = game_id_from(app, game_id)?;
    if profile_id.is_empty() {
        return Err("No profile was specified.".to_string());
    }
    Ok((game_id, profile_id.to_string()))
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ModProfile {
    pub id: String,
    pub name: String,
    pub mod_ids: Vec<String>,
    pub off_ids: Vec<String>,
    pub mod_count: f64,
    pub resolved_count: f64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ModProfileList {
    pub game_id: String,
    pub profiles: Vec<ModProfile>,
    pub active_id: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ProfileMod {
    pub folder_name: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ApplyProfileResult {
    pub active_id: String,
    pub enabled: Vec<ProfileMod>,
    pub disabled: Vec<ProfileMod>,
    pub failed: Vec<ModFailure>,
    pub missing: Vec<String>,
}

// Reads a stored profile with how many mods it lists and how many of those are on disk.
fn profile_of(profile: &Value, mod_count: usize, resolved_count: usize) -> ModProfile {
    let text = |key: &str| profile[key].as_str().unwrap_or_default().to_string();
    ModProfile {
        id: text("id"),
        name: text("name"),
        mod_ids: mod_ids_of(profile),
        off_ids: off_ids_of(profile),
        mod_count: mod_count as f64,
        resolved_count: resolved_count as f64,
    }
}

// Removes the given mods from every profile of the game, saving only when something changed.
pub(super) fn forget_mods(app: &App, game_id: &str, mod_ids: &[String]) {
    if mod_ids.is_empty() {
        return;
    }
    let _guard = PROFILES_LOCK.lock();
    let mut store = match load_store(app) {
        Ok(store) => store,
        Err(e) => {
            log::warn!("mod-profiles: could not drop {} mod(s) from {game_id}: {e}", mod_ids.len());
            return;
        }
    };
    let Some(profiles) = store[game_id]["profiles"].as_array_mut() else {
        return;
    };
    let mut changed = false;
    for profile in profiles.iter_mut().filter(|p| p.is_object()) {
        changed |= drop_from_profile(profile, mod_ids);
    }
    if changed {
        if let Err(e) = write_store(app, &store) {
            log::warn!("mod-profiles: could not drop {} mod(s) from {game_id}: {e}", mod_ids.len());
        }
    }
}

// Notes mods switched on or off in the game's active profile, so applying it later keeps them that way.
pub(super) fn record_switches(app: &App, game_id: &str, switches: &[(String, bool)]) {
    if switches.is_empty() || !supports_mods(game_id) {
        return;
    }
    let (profiles, active) = ensure_game(app, game_id);
    let Some(mut probe) = find_index(&profiles, &active).map(|index| profiles[index].clone()) else {
        return;
    };
    if !switches.iter().fold(false, |changed, (mod_id, on)| note_switch(&mut probe, mod_id, *on) || changed) {
        return;
    }
    let outcome = mutate(app, game_id, |profiles, active| {
        let Some(index) = find_index(profiles, active) else {
            return Ok(false);
        };
        let mut changed = false;
        for (mod_id, on) in switches {
            changed |= note_switch(&mut profiles[index], mod_id, *on);
        }
        Ok(changed)
    });
    if let Err(e) = outcome {
        log::warn!("mod-profiles: could not note {} switched mod(s) for {game_id}: {e}", switches.len());
    }
}

// Lists the game's profiles with how many of each profile's mods are still on disk.
pub(crate) async fn list_mod_profiles(app: &App, game_id: Option<String>) -> Result<ModProfileList, String> {
    let profile = super::game_profile(app, game_id.as_deref())?;
    let game_id = game_profiles::profile_id(profile).to_string();
    if game_profiles::mod_config(profile).is_none() {
        return Ok(ModProfileList { game_id, ..ModProfileList::default() });
    }
    let (profiles, active) = ensure_game(app, &game_id);

    let present: std::collections::HashSet<String> =
        super::files::snapshot(app, &game_id).into_iter().map(|m| m.mod_id).collect();
    let profiles = profiles
        .iter()
        .map(|p| {
            let ids = mod_ids_of(p);
            profile_of(p, ids.len(), ids.iter().filter(|id| present.contains(*id)).count())
        })
        .collect();

    Ok(ModProfileList { game_id, profiles, active_id: active })
}

// Creates an empty profile for the game, refusing once the per-game limit is reached.
pub(crate) async fn create_mod_profile(app: &App, game_id: Option<String>, name: String) -> Result<ModProfile, String> {
    let game_id = game_id_from(app, game_id.as_deref())?;
    let name = if name.is_empty() { "Profile".to_string() } else { name };

    let created = mutate(app, &game_id, |profiles, _| {
        if profiles.len() >= MAX_PROFILES_PER_GAME {
            return Err(format!("You can have at most {MAX_PROFILES_PER_GAME} profiles for one game."));
        }
        let profile = new_profile(&name, Vec::new());
        profiles.push(profile.clone());
        Ok(profile)
    });

    match created {
        Ok(profile) => {
            log::info!(
                "mod-profiles: created {} \"{}\" for {game_id}",
                profile["id"].as_str().unwrap_or_default(),
                profile["name"].as_str().unwrap_or_default()
            );
            Ok(profile_of(&profile, 0, 0))
        }
        Err(e) => {
            log::warn!("mod-profiles: could not create a profile for {game_id}: {e}");
            Err(e)
        }
    }
}

// Deletes a profile, refusing to remove the last one.
pub(crate) async fn delete_mod_profile(app: &App, game_id: Option<String>, profile_id: String) -> Result<(), String> {
    let (game_id, profile_id) = target(app, game_id.as_deref(), &profile_id)?;

    let outcome = mutate(app, &game_id, |profiles, _| {
        if profiles.len() <= 1 {
            return Err("You need at least one profile.".to_string());
        }
        let Some(index) = find_index(profiles, &profile_id) else {
            return Err("That profile no longer exists.".to_string());
        };
        profiles.remove(index);
        Ok(())
    });

    if let Err(e) = outcome {
        log::warn!("mod-profiles: could not delete {profile_id} for {game_id}: {e}");
        return Err(e);
    }
    let (_, active) = ensure_game(app, &game_id);
    log::info!("mod-profiles: deleted {profile_id} for {game_id}, active is {active}");
    Ok(())
}

// Turns on the profile's or the active one's mods and off the rest, marks it active, and reports missing mods.
pub(crate) async fn apply_mod_profile(
    app: &App,
    game_id: Option<String>,
    profile_id: Option<String>,
) -> Result<ApplyProfileResult, String> {
    let game_id = game_id_from(app, game_id.as_deref())?;
    let mods_dir = super::files::mods_dir_for(app, &game_id)?;

    let (profiles, active) = ensure_game(app, &game_id);
    let profile_id = profile_id.filter(|id| !id.is_empty()).unwrap_or(active);
    let Some(index) = find_index(&profiles, &profile_id) else {
        return Err("That profile no longer exists.".to_string());
    };

    let wanted = wanted_on(&profiles[index]);
    let present = super::files::snapshot(app, &game_id);

    let on_disk: std::collections::HashSet<&str> = present.iter().map(|m| m.mod_id.as_str()).collect();
    let missing: Vec<String> =
        mod_ids_of(&profiles[index]).into_iter().filter(|id| !on_disk.contains(id.as_str())).collect();

    let plan = apply_plan(&present, &wanted);

    let (changed, failed) = super::files::apply_enabled(app, &game_id, &mods_dir, &plan).await;

    let set_active = mutate(app, &game_id, |profiles, active| {
        if find_index(profiles, &profile_id).is_none() {
            return Err("That profile no longer exists.".to_string());
        }
        *active = profile_id.clone();
        Ok(())
    });
    if let Err(e) = set_active {
        log::warn!("mod-profiles: applied {profile_id} but could not mark it active: {e}");
    }

    let moved = |on: bool| -> Vec<ProfileMod> {
        let switched = changed.iter().filter(|(_, enabled)| *enabled == on);
        switched.map(|(folder, _)| ProfileMod { folder_name: folder.clone() }).collect()
    };
    let (enabled, disabled) = (moved(true), moved(false));

    log::info!(
        "mod-profiles: applied \"{}\" ({profile_id}) for {game_id}: {} on, {} off, {} failed, {} missing",
        profiles[index]["name"].as_str().unwrap_or_default(),
        enabled.len(),
        disabled.len(),
        failed.len(),
        missing.len()
    );
    super::notify_mods_changed(app, &game_id);

    Ok(ApplyProfileResult { active_id: profile_id, enabled, disabled, failed, missing })
}

// Switches one mod on or off by id and notes it in the active profile, giving the mod's folder name now.
pub(crate) async fn set_profile_mod_on(
    app: &App,
    game_id: Option<String>,
    mod_id: String,
    on: bool,
) -> Result<String, String> {
    let game_id = game_id_from(app, game_id.as_deref())?;
    if mod_id.is_empty() {
        return Err("No mod was specified.".to_string());
    }
    let mods_dir = super::files::mods_dir_for(app, &game_id)?;
    let Some(folder) = super::files::snapshot(app, &game_id).into_iter().find(|m| m.mod_id == mod_id).map(|m| m.folder)
    else {
        return Err("That mod is no longer on disk. Refresh and try again.".to_string());
    };

    let (changed, failed) = super::files::apply_enabled(app, &game_id, &mods_dir, &[(folder.clone(), on)]).await;
    if let Some(failure) = failed.into_iter().next() {
        return Err(failure.error);
    }
    record_switches(app, &game_id, &[(mod_id.clone(), on)]);
    let moved = changed.into_iter().next().map(|(folder, _)| folder);
    if moved.is_some() {
        log::info!("mod-profiles: switched {mod_id} {} for {game_id}", if on { "on" } else { "off" });
        super::notify_mods_changed(app, &game_id);
    }
    Ok(moved.unwrap_or(folder))
}

// Adds and removes mods in a profile, ignoring added ids that are not installed, and gives it back with its counts.
pub(crate) async fn set_mod_profile_members(
    app: &App,
    game_id: Option<String>,
    profile_id: String,
    add: Vec<String>,
    remove: Vec<String>,
) -> Result<ModProfile, String> {
    let (game_id, profile_id) = target(app, game_id.as_deref(), &profile_id)?;
    if add.is_empty() && remove.is_empty() {
        return Err("Nothing to change.".to_string());
    }
    let known: std::collections::HashSet<String> =
        super::files::snapshot(app, &game_id).into_iter().map(|m| m.mod_id).collect();

    let outcome = mutate(app, &game_id, |profiles, _active| {
        let Some(index) = find_index(profiles, &profile_id) else {
            return Err("That profile no longer exists.".to_string());
        };
        drop_from_profile(&mut profiles[index], &remove);
        let mut ids = mod_ids_of(&profiles[index]);
        for id in &add {
            if known.contains(id) && !ids.iter().any(|existing| existing == id) {
                ids.push(id.clone());
            }
        }
        if ids.len() > MAX_MODS_PER_PROFILE {
            return Err(format!("A profile can hold at most {MAX_MODS_PER_PROFILE} mods."));
        }
        profiles[index]["modIds"] = json!(ids);
        let off = off_ids_of(&profiles[index]).into_iter().filter(|id| !add.contains(id)).collect();
        set_off_ids(&mut profiles[index], off);
        Ok(profiles[index].clone())
    });

    match outcome {
        Ok(profile) => {
            let ids = mod_ids_of(&profile);
            log::info!(
                "mod-profiles: {game_id} {profile_id} members +{} -{} now {}",
                add.len(),
                remove.len(),
                ids.len()
            );
            Ok(profile_of(&profile, ids.len(), ids.iter().filter(|id| known.contains(*id)).count()))
        }
        Err(e) => {
            log::warn!("mod-profiles: could not change members of {profile_id} for {game_id}: {e}");
            Err(e)
        }
    }
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use super::*;

    // ------------ Mod Profiles Tests ------------

    #[test]
    fn copy_suffix_is_stripped_only_when_numeric() {
        assert_eq!(strip_copy_suffix("hat (2)"), "hat");
        assert_eq!(strip_copy_suffix("hat (red)"), "hat (red)");
        assert_eq!(strip_copy_suffix("hat ()"), "hat ()");
        assert_eq!(strip_copy_suffix("hat"), "hat");
    }

    fn ids(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    fn on_disk(mod_id: &str, enabled: bool) -> crate::backend::mods::ModView {
        let folder = if enabled { mod_id.to_string() } else { format!("DISABLED {mod_id}") };
        crate::backend::mods::ModView { mod_id: mod_id.to_string(), folder, enabled }
    }

    #[test]
    fn a_new_profile_carries_no_off_list() {
        let profile = new_profile("Main", ids(&["a"]));
        assert!(profile.get(OFF_IDS).is_none());
        assert!(off_ids_of(&profile).is_empty());
    }

    #[test]
    fn applying_turns_on_members_not_switched_off_and_everything_else_off() {
        let profile = json!({ "modIds": ["a", "b", "c"], "offIds": ["b"] });
        let present = [on_disk("a", false), on_disk("b", true), on_disk("c", true), on_disk("d", true)];
        let mut plan = apply_plan(&present, &wanted_on(&profile));
        plan.sort();
        assert_eq!(plan, vec![("DISABLED a".to_string(), true), ("b".to_string(), false), ("d".to_string(), false)]);
    }

    #[test]
    fn the_off_list_keeps_only_members_once_and_leaves_the_key_out_when_empty() {
        let mut profile = json!({ "modIds": ["a", "b"] });
        set_off_ids(&mut profile, ids(&["b", "x", "b"]));
        assert_eq!(profile[OFF_IDS], json!(["b"]));
        set_off_ids(&mut profile, Vec::new());
        assert!(profile.get(OFF_IDS).is_none());
    }

    #[test]
    fn switching_a_member_is_noted_and_a_stranger_is_ignored() {
        let mut profile = json!({ "modIds": ["a", "b"] });
        assert!(note_switch(&mut profile, "a", false));
        assert!(!note_switch(&mut profile, "a", false));
        assert_eq!(off_ids_of(&profile), ids(&["a"]));
        assert!(!note_switch(&mut profile, "z", false));
        assert!(note_switch(&mut profile, "a", true));
        assert!(profile.get(OFF_IDS).is_none());
    }

    #[test]
    fn dropping_a_mod_takes_it_out_of_the_members_and_the_off_list() {
        let mut profile = json!({ "modIds": ["a", "b", "c"], "offIds": ["b", "c"] });
        assert!(drop_from_profile(&mut profile, &ids(&["b"])));
        assert_eq!(mod_ids_of(&profile), ids(&["a", "c"]));
        assert_eq!(off_ids_of(&profile), ids(&["c"]));
        assert!(!drop_from_profile(&mut profile, &ids(&["z"])));
    }

    #[test]
    fn saving_other_games_preserves_suspended_profiles() {
        for id in ["silverpalace", "nte", "nte-cn"] {
            let store = json!({ (id): { "active": "p", "profiles": [{ "id": "p", "modIds": ["hat"] }] } });
            assert!(!supports_mods(id));
            assert_eq!(moddable_only(&store), store);
        }
    }

    #[test]
    fn games_without_mod_support_are_dropped_from_the_store() {
        let store = json!({
            "zzz": { "active": "p", "profiles": [] },
            "gf2": { "active": "q", "profiles": [] },
            "not-a-game": {},
        });
        let kept = moddable_only(&store);
        let keys: Vec<&String> = kept.as_object().expect("object").keys().collect();
        assert_eq!(keys, vec!["zzz"]);
        assert!(supports_mods("zzz"));
        assert!(!supports_mods("gf2"));
    }
}
