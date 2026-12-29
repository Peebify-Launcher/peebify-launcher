// ------------ Shader Fixes ------------
// The mod loader reads replacement shaders only from its own ShaderFixes folder, so those of the switched-on mods are
// copied there. A record of what Peebify put there keeps every other file in it untouched.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};

use super::{files, is_disabled_folder, toolchain_root, xxmi};
use crate::backend::library::game_profiles;
use crate::backend::system::fs_util;
use crate::backend::system::host::{self, App};

pub(super) const FOLDER: &str = "ShaderFixes";
const RECORD: &str = "peebify-shaders.json";
const KINDS: [&str; 6] = ["vs", "ps", "cs", "gs", "hs", "ds"];
const MAX_DEPTH: usize = 8;
const MAX_SHADER_BYTES: u64 = 8 << 20;

static SYNCING: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Synced {
    pub placed: usize,
    pub removed: usize,
    pub taken: Vec<String>,
}

// Tells whether a file name is one the loader replaces a shader by, such as 1a2b3c4d5e6f7a8b-ps_replace.txt.
pub(super) fn is_shader(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    let Some(stem) = name.strip_suffix(".txt").or_else(|| name.strip_suffix(".bin")) else {
        return false;
    };
    stem.strip_suffix("_replace").unwrap_or(stem).split_once('-').is_some_and(|(hash, kind)| {
        hash.len() == 16 && hash.bytes().all(|b| b.is_ascii_hexdigit()) && KINDS.contains(&kind)
    })
}

// Tells whether a folder is named like the loader's own folder for replacement shaders.
pub(super) fn is_fixes_folder(dir: &Path) -> bool {
    dir.file_name().is_some_and(|name| name.eq_ignore_ascii_case(FOLDER))
}

// The replacement shaders one mod holds, and whether the mod has an ini that uses the ones outside ShaderFixes itself.
#[derive(Default)]
struct Held {
    has_ini: bool,
    in_fixes: Vec<PathBuf>,
    loose: Vec<PathBuf>,
}

// Collects a mod's replacement shaders without following links or looking into folders that are switched off.
fn collect(dir: &Path, depth: usize, held: &mut Held) -> io::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let (kind, path) = (entry.file_type()?, entry.path());
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        if kind.is_dir() && depth < MAX_DEPTH && !is_disabled_folder(&name) {
            collect(&path, depth + 1, held)?;
        } else if kind.is_file() && is_shader(&name) {
            if is_fixes_folder(dir) { &mut held.in_fixes } else { &mut held.loose }.push(path);
        } else if kind.is_file() && name.ends_with(".ini") && name != "desktop.ini" {
            held.has_ini = true;
        }
    }
    Ok(())
}

// Reads the replacement shaders of the switched-on mods by lower-case name, keeping the first where two share one.
fn wanted(mods_dir: &Path) -> io::Result<BTreeMap<String, Vec<u8>>> {
    let entries = match std::fs::read_dir(mods_dir) {
        Ok(entries) => entries.collect::<io::Result<Vec<_>>>()?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(e) => return Err(e),
    };
    let mut mods: Vec<(String, PathBuf)> =
        entries.iter().map(|entry| (entry.file_name().to_string_lossy().to_lowercase(), entry.path())).collect();
    mods.retain(|(name, path)| !name.starts_with('.') && !is_disabled_folder(name) && path.is_dir());
    mods.sort();
    let mut found = BTreeMap::new();
    for (_, folder) in mods {
        let mut held = Held::default();
        collect(&folder, 0, &mut held)?;
        let mut shaders = held.in_fixes;
        if !held.has_ini {
            shaders.append(&mut held.loose);
        }
        shaders.sort_by_cached_key(|path| (path.components().count(), path.clone()));
        for path in shaders {
            let name = path.file_name().unwrap_or_default().to_string_lossy().to_ascii_lowercase();
            if !found.contains_key(&name) && std::fs::metadata(&path)?.len() <= MAX_SHADER_BYTES {
                found.insert(name, std::fs::read(&path)?);
            }
        }
    }
    Ok(found)
}

// Brings a loader's ShaderFixes folder in line with the switched-on mods, changing only files Peebify put there.
pub(super) fn sync(mods_dir: &Path, variant_dir: &Path) -> Result<Synced, String> {
    let _one = SYNCING.lock();
    let wanted = super::as_player(mods_dir, || {
        wanted(mods_dir).map_err(|e| format!("Could not read the shader files in {}: {e}", mods_dir.display()))
    })?;
    let (folder, record_file) = (variant_dir.join(FOLDER), variant_dir.join(RECORD));
    let stored = fs_util::read_json_store(&record_file).ok().flatten();
    let mut ours: BTreeMap<String, u32> =
        stored.and_then(|stored| serde_json::from_value(stored).ok()).unwrap_or_default();
    ours.retain(|name, _| is_shader(name));

    let failed = |name: &str, e: io::Error| format!("Could not update {name} in {}: {e}", folder.display());
    let mut synced = Synced::default();
    let (mut record, mut missing) = (BTreeMap::new(), Vec::new());
    let names: BTreeSet<&String> = ours.keys().chain(wanted.keys()).collect();
    for name in names {
        let path = folder.join(name);
        let there = match std::fs::read(&path) {
            Ok(bytes) => Some(crc32fast::hash(&bytes)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(failed(name, e)),
        };
        let sum = wanted.get(name).map(|bytes| crc32fast::hash(bytes));
        let own = there.is_some() && there == ours.get(name).copied();
        if own && there != sum {
            std::fs::remove_file(&path).map_err(|e| failed(name, e))?;
            synced.removed += usize::from(sum.is_none());
        }
        let Some(sum) = sum else {
            continue;
        };
        if there.is_some() && !own {
            synced.taken.push(name.clone());
            continue;
        }
        record.insert(name.clone(), sum);
        if there != Some(sum) {
            missing.push(name);
        }
    }
    // The record is saved before the files, so a stop in between never leaves a file nobody would remove.
    if record != ours {
        let body = serde_json::to_vec(&record).map_err(|e| e.to_string())?;
        fs_util::write_atomic(&record_file, &body)?;
    }
    for name in missing {
        std::fs::create_dir_all(&folder).map_err(|e| failed(name, e))?;
        std::fs::write(folder.join(name), &wanted[name]).map_err(|e| failed(name, e))?;
        synced.placed += 1;
    }
    Ok(synced)
}

// Syncs a loader's shader files off the main thread and logs what changed or went wrong.
pub(super) async fn sync_logged(mods_dir: PathBuf, variant_dir: PathBuf) {
    let shown = variant_dir.join(FOLDER);
    let synced = host::spawn_blocking(move || sync(&mods_dir, &variant_dir)).await;
    match synced.map_err(|e| e.to_string()).and_then(|synced| synced) {
        Ok(synced) if synced == Synced::default() => {}
        Ok(Synced { placed, removed, taken }) => log::info!(
            "mods: {placed} shader files put in {}, {removed} taken out, left as they were: {taken:?}",
            shown.display()
        ),
        Err(e) => log::warn!("mods: {e}"),
    }
}

// Brings a game's shader files in line with its mods in the background, once its loader is installed.
pub(super) fn refresh(app: &App, game_id: &str) {
    let Some(variant) = game_profiles::mod_variant(game_profiles::profile(game_id)) else {
        return;
    };
    let (app, game_id) = (app.clone(), game_id.to_string());
    host::spawn(async move {
        let root = toolchain_root(&app);
        if xxmi::variant_installed(&root, variant) {
            let _placing = files::lock_installs(&game_id).await;
            sync_logged(xxmi::mods_dir(&root, variant), xxmi::variant_dir(&root, variant)).await;
        }
    });
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use crate::backend::system::fs_util::TempDir;

    use super::*;

    const ONE: &str = "1a2b3c4d5e6f7a8b-ps_replace.txt";
    const TWO: &str = "00112233445566ff-vs_replace.txt";

    fn fix(dir: &TempDir, name: &str) -> Option<String> {
        std::fs::read_to_string(dir.path().join("wwmi").join(FOLDER).join(name)).ok()
    }

    fn sync_in(dir: &TempDir) -> Synced {
        sync(&dir.path().join("Mods"), &dir.path().join("wwmi")).unwrap()
    }

    #[test]
    fn only_names_the_loader_replaces_shaders_by_are_shaders() {
        for name in [ONE, "1A2B3C4D5E6F7A8B-CS.txt", "1a2b3c4d5e6f7a8b-vs_replace.bin", "1a2b3c4d5e6f7a8b-ps.bin"] {
            assert!(is_shader(name), "{name}");
        }
        let others = ["readme.txt", "mouse.hlsl", "1a2b-ps_replace.txt", "1a2b3c4d5e6f7a8b-ps_replace.ini"];
        for name in others.into_iter().chain(["1a2b3c4d5e6f7a8b-xx.txt", "../4d5e6f7a8b1a2-ps.txt", "Sucrose.png"]) {
            assert!(!is_shader(name), "{name}");
        }
    }

    #[test]
    fn switched_on_mods_put_their_shaders_in_and_take_them_out_again() {
        let dir = TempDir::new("shaders-on-off");
        dir.write(&format!("Mods/Uncensor/ShaderFixes/{ONE}"), b"one");
        dir.write(&format!("Mods/HideUid/{TWO}"), b"two");
        dir.write(&format!("Mods/DISABLED Other/ShaderFixes/{ONE}"), b"other");
        assert_eq!(sync_in(&dir), Synced { placed: 2, ..Synced::default() });
        assert_eq!((fix(&dir, ONE).as_deref(), fix(&dir, TWO).as_deref()), (Some("one"), Some("two")));
        assert_eq!(sync_in(&dir), Synced::default());
        let mods = dir.path().join("Mods");
        std::fs::rename(mods.join("Uncensor"), mods.join("DISABLED Uncensor")).unwrap();
        assert_eq!(sync_in(&dir), Synced { removed: 1, ..Synced::default() });
        assert_eq!((fix(&dir, ONE), fix(&dir, TWO).as_deref()), (None, Some("two")));
        std::fs::rename(mods.join("DISABLED Other"), mods.join("Other")).unwrap();
        sync_in(&dir);
        assert_eq!(fix(&dir, ONE).as_deref(), Some("other"));
        dir.write(&format!("Mods/Other/ShaderFixes/{ONE}"), b"newer");
        sync_in(&dir);
        assert_eq!(fix(&dir, ONE).as_deref(), Some("newer"));
    }

    #[test]
    fn files_peebify_did_not_put_there_are_never_changed_or_removed() {
        let dir = TempDir::new("shaders-theirs");
        dir.write(&format!("wwmi/ShaderFixes/{ONE}"), b"the loader's own");
        dir.write("wwmi/ShaderFixes/mouse.hlsl", b"mouse");
        dir.write(&format!("Mods/Mine/ShaderFixes/{ONE}"), b"mine");
        dir.write(&format!("Mods/Mine/ShaderFixes/{TWO}"), b"two");
        let synced = sync_in(&dir);
        assert_eq!(synced, Synced { placed: 1, taken: vec![ONE.to_string()], ..Synced::default() });
        dir.write(&format!("wwmi/ShaderFixes/{TWO}"), b"changed by the player");
        std::fs::remove_dir_all(dir.path().join("Mods")).unwrap();
        assert_eq!(sync_in(&dir), Synced::default());
        assert_eq!(fix(&dir, ONE).as_deref(), Some("the loader's own"));
        assert_eq!(fix(&dir, TWO).as_deref(), Some("changed by the player"));
        assert_eq!(fix(&dir, "mouse.hlsl").as_deref(), Some("mouse"));
    }

    #[test]
    fn an_ini_mod_only_shares_its_shader_fixes_folder() {
        let dir = TempDir::new("shaders-ini");
        dir.write("Mods/Map/map.ini", b"[ShaderOverrideMap]");
        dir.write(&format!("Mods/Map/{ONE}"), b"used by the ini");
        dir.write(&format!("Mods/Map/ShaderFixes/{TWO}"), b"two");
        dir.write(&format!("Mods/Map/DISABLED Extra/ShaderFixes/{ONE}"), b"off");
        assert_eq!(sync_in(&dir).placed, 1);
        assert_eq!((fix(&dir, ONE), fix(&dir, TWO).as_deref()), (None, Some("two")));
    }

    #[test]
    fn the_first_mod_wins_when_two_replace_the_same_shader() {
        let dir = TempDir::new("shaders-clash");
        dir.write(&format!("Mods/b/{ONE}"), b"b");
        dir.write(&format!("Mods/A/ShaderFixes/{ONE}"), b"a");
        sync_in(&dir);
        assert_eq!(fix(&dir, ONE).as_deref(), Some("a"));
    }

    #[test]
    fn an_unreadable_mods_folder_leaves_the_shaders_alone() {
        let dir = TempDir::new("shaders-unread");
        dir.write(&format!("Mods/A/{ONE}"), b"a");
        sync_in(&dir);
        std::fs::remove_dir_all(dir.path().join("Mods")).unwrap();
        dir.write("Mods", b"not a folder");
        assert!(sync(&dir.path().join("Mods"), &dir.path().join("wwmi")).is_err());
        assert_eq!(fix(&dir, ONE).as_deref(), Some("a"));
    }
}
