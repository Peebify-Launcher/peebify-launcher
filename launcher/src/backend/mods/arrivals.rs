// ------------ New Mods ------------
// Notices mods put into a Mods folder outside Peebify, keeps which mods the player hasn't been asked about yet, and
// links mods that came from GameBanana to their page, so they get its picture and updates.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::backend::library::game_profiles;
use crate::backend::mods::files::{lock_installs, mods_dir_for};
use crate::backend::mods::gamebanana::{self, Page};
use crate::backend::mods::{
    display_name_of, list_mod_folders, load_library, modified_ms, notify_mods_changed, read_library, size_of_meta,
    stored_mod_id, update_library, LIBRARY_LOCK, NEW_KEY, SCANNED_KEY,
};
use crate::backend::system::host::{self, App};
use crate::backend::system::{fs_util, http};

pub(super) const LOOKED_KEY: &str = "pageLookedAt";

pub(super) const UPLOADED: &str = "uploadedAt";

const FILE: &str = "file";

const MD5: &str = "md5";

// Lists every file under a folder with its path from there and its size, without following links.
pub(super) fn files_in(dir: &Path) -> Vec<(String, u64)> {
    let mut out = Vec::new();
    let mut left = vec![(dir.to_path_buf(), String::new())];
    while let Some((folder, inner)) = left.pop() {
        for entry in std::fs::read_dir(&folder).into_iter().flatten().flatten() {
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            let path = format!("{inner}{}", entry.file_name().to_string_lossy());
            if meta.is_dir() {
                left.push((entry.path(), format!("{path}/")));
            } else if meta.is_file() {
                out.push((path, meta.len()));
            }
        }
    }
    out
}

// Returns how many files a folder holds and their size, to tell when something is done being copied into it.
fn measure(dir: &Path) -> (usize, u64) {
    let files = files_in(dir);
    (files.len(), files.iter().map(|(_, size)| size).sum())
}

// ------------ Asking About New Mods ------------
// A mod dropped on Peebify or put into the folder by hand is new until the player was asked which profiles it goes in.

// Marks just imported mods as new.
pub(super) fn mark_new(app: &App, game_id: &str, folders: &[String]) {
    update_library(app, "mark the new mods", |library| {
        let mut marked = false;
        for folder in folders {
            if let Some(entry) = library[game_id].get_mut(folder).and_then(Value::as_object_mut) {
                entry.insert(NEW_KEY.to_string(), json!(true));
                marked = true;
            }
        }
        marked
    });
}

// Takes the new mark off the mods the player was asked about.
pub(crate) async fn settle_new_mods(app: &App, game_id: Option<String>, mod_ids: Vec<String>) -> Result<(), String> {
    let game_id = game_profiles::profile_id(super::game_profile(app, game_id.as_deref())?);
    update_library(app, "take the mark off new mods", |library| unmark(library, game_id, &mod_ids));
    Ok(())
}

// Removes the new mark from the given mods' library entries, telling whether any had it.
fn unmark(library: &mut Value, game_id: &str, mod_ids: &[String]) -> bool {
    let entries = library[game_id].as_object_mut().into_iter().flat_map(|map| map.values_mut());
    let asked = entries.filter(|entry| stored_mod_id(Some(entry)).is_some_and(|id| mod_ids.iter().any(|m| m == id)));
    asked.filter_map(Value::as_object_mut).filter_map(|entry| entry.remove(NEW_KEY)).count() > 0
}

// ------------ Watching The Folders ------------
// Every few seconds the time of each Mods folder is read, which Windows changes when a folder in it comes, goes or is
// renamed. A mod still being copied is left alone until its files stop changing.

const WATCH_PAUSE: Duration = Duration::from_secs(3);

const MOST_WAITS: u32 = 200;

#[derive(Default)]
struct Watched {
    dir: PathBuf,
    stamp: Option<i64>,
    sizes: Vec<(String, (usize, u64))>,
    waits: u32,
}

// Starts watching every game's Mods folder while mods are turned on.
pub(super) fn watch(app: &App) {
    let app = app.clone();
    host::spawn(async move {
        let mut watched: HashMap<&str, Watched> = HashMap::new();
        loop {
            tokio::time::sleep(WATCH_PAUSE).await;
            if !super::master_enabled(&app) {
                continue;
            }
            for game_id in game_profiles::GAME_IDS {
                look_at(&app, game_id, watched.entry(game_id).or_default()).await;
            }
        }
    });
}

// Lists a game's mods again once what changed in its Mods folder outside Peebify has settled.
async fn look_at(app: &App, game_id: &str, watched: &mut Watched) {
    let Ok(dir) = mods_dir_for(app, game_id) else {
        return;
    };
    let at = dir.clone();
    let read = host::spawn_blocking(move || std::fs::metadata(at).map(|meta| modified_ms(&meta)).ok()).await;
    let Some(stamp) = read.ok().flatten() else {
        *watched = Watched::default();
        return;
    };
    if watched.dir == dir && watched.stamp == Some(stamp) {
        return;
    }
    let _placing = lock_installs(game_id).await;
    let (task_app, task_game, task_dir) = (app.clone(), game_id.to_string(), dir.clone());
    let look = move || {
        let _guard = LIBRARY_LOCK.lock();
        let library = load_library(&task_app).ok()?;
        let (folders, listed, ..) = list_mod_folders(&task_dir);
        let fresh = changed_outside(&library[task_game.as_str()], &folders).filter(|_| listed)?;
        Some(fresh.into_iter().map(|folder| (folder.clone(), measure(&task_dir.join(folder)))).collect::<Vec<_>>())
    };
    let sizes = host::spawn_blocking(look).await.ok().flatten();
    if let Some(sizes) = sizes {
        let settled = sizes == watched.sizes && sizes.iter().all(|(_, (files, _))| *files > 0);
        if !sizes.is_empty() && !settled && watched.waits < MOST_WAITS {
            (watched.sizes, watched.waits) = (sizes, watched.waits + 1);
            return;
        }
        let fresh: Vec<String> = sizes.into_iter().map(|(folder, _)| folder).collect();
        log::info!("mods: the {game_id} Mods folder changed outside Peebify (new or still to look at: {fresh:?})");
        update_library(app, "look at the new mods again", |library| forget_looks(library, game_id, &fresh));
        if let Err(e) = super::list_mods(app, Some(game_id.to_string())).await {
            log::warn!("mods: could not list the changed {game_id} mods: {e}");
        }
        notify_mods_changed(app, game_id);
    }
    *watched = Watched { dir, stamp: Some(stamp), ..Watched::default() };
}

// Compares a game's library with its folders, giving the mods to wait for, or nothing when both already agree.
fn changed_outside(library: &Value, folders: &[String]) -> Option<Vec<String>> {
    let known = library.as_object()?;
    let is_fresh = |folder: &&String| {
        known.get(*folder).is_none_or(|entry| {
            entry[NEW_KEY] == true && entry["source"]["kind"] == "manual" && entry[LOOKED_KEY].is_null()
        })
    };
    let fresh: Vec<String> = folders.iter().filter(is_fresh).cloned().collect();
    (!fresh.is_empty() || known.len() != folders.len()).then_some(fresh)
}

// Drops what was found in mods that were still being copied, so they are measured and looked up as they are now.
fn forget_looks(library: &mut Value, game_id: &str, folders: &[String]) -> bool {
    let mut changed = false;
    for folder in folders {
        if let Some(entry) = library[game_id].get_mut(folder).and_then(Value::as_object_mut) {
            changed |= entry.remove(SCANNED_KEY).is_some() | entry.remove(LOOKED_KEY).is_some();
        }
    }
    changed
}

// ------------ Linking Mods To Their Page ------------
// Mods that didn't come through GameBanana are looked up there one at a time, each once until its folder changes. A
// linked mod is one like any other from GameBanana, but keeps its folder, its profiles and a name the player gave it.

const LOOK_PAUSE: Duration = Duration::from_secs(2);

const LOOK_REST: Duration = Duration::from_secs(15 * 60);

const MOST_FAILURES: usize = 3;

static LOOKING: parking_lot::Mutex<BTreeSet<String>> = parking_lot::Mutex::new(BTreeSet::new());

static RESTING_UNTIL: parking_lot::Mutex<Option<Instant>> = parking_lot::Mutex::new(None);

#[derive(Debug, PartialEq)]
struct Unlinked {
    mod_id: String,
    folder: String,
    stamp: i64,
    names: Vec<String>,
    md5: Option<String>,
}

// Returns the source an imported file or folder is recorded with, a file's name and checksum included.
pub(super) async fn archive_source(archive: &Path, name: &str) -> Value {
    let path = archive.to_path_buf();
    let hash = move || path.is_file().then(|| fs_util::md5_file(&path, &mut || false, &mut |_| {}).ok()).flatten();
    match host::spawn_blocking(hash).await.ok().flatten() {
        Some(md5) => json!({ "kind": "archive", FILE: name, MD5: md5 }),
        None => json!({ "kind": "archive" }),
    }
}

// Looks up a game's unlinked mods on GameBanana in the background, unless that already runs or lately failed.
pub(crate) fn find_pages(app: &App, game_id: &str) {
    let on_gamebanana = game_profiles::mod_gamebanana_id(game_profiles::profile(game_id)).is_some();
    let resting = RESTING_UNTIL.lock().is_some_and(|until| Instant::now() < until);
    if !on_gamebanana || resting || !http::is_online_cached() || !LOOKING.lock().insert(game_id.to_string()) {
        return;
    }
    let (app, game_id) = (app.clone(), game_id.to_string());
    host::spawn(async move {
        let linked = look_up_all(&app, &game_id).await;
        LOOKING.lock().remove(&game_id);
        if linked > 0 {
            log::info!("mods: linked {linked} {game_id} mod(s) to their GameBanana page");
        }
    });
}

// Looks up one unlinked mod after another, stopping for a while when GameBanana keeps failing, and counts the links.
async fn look_up_all(app: &App, game_id: &str) -> usize {
    let (mut linked, mut failures) = (0, 0);
    let mut tried: HashSet<(String, i64)> = HashSet::new();
    while let Ok(mods_dir) = mods_dir_for(app, game_id) {
        let (task_app, task_game, task_dir) = (app.clone(), game_id.to_string(), mods_dir.clone());
        let skipped = tried.clone();
        let next = move || {
            let stamps = list_mod_folders(&task_dir).3;
            next_unlinked(&read_library(&task_app)[task_game.as_str()], &stamps, &skipped)
        };
        let Some(one) = host::spawn_blocking(next).await.ok().flatten() else {
            break;
        };
        let dir = mods_dir.join(&one.folder);
        let before = measured(&dir).await;
        tokio::time::sleep(LOOK_PAUSE).await;
        if measured(&dir).await != before {
            continue;
        }
        tried.insert((one.mod_id.clone(), one.stamp));
        match gamebanana::find_page(app, game_id, &one.names, one.md5.as_deref(), dir).await {
            Ok(page) => {
                let mut found = 0;
                update_library(app, "link a mod to its page", |library| {
                    found = link(&mut library[game_id], &one, page.as_ref());
                    true
                });
                if let Some(id) = page.as_ref().filter(|_| found > 0).and_then(|page| page.source["gbModId"].as_u64()) {
                    log::info!("mods: \"{}\" for {game_id} is GameBanana mod {id}", one.folder);
                    gamebanana::forget_updates(game_id);
                    notify_mods_changed(app, game_id);
                }
                (linked, failures) = (linked + found, 0);
            }
            Err(e) => {
                log::warn!("mods: could not look up \"{}\" for {game_id} on GameBanana: {e}", one.folder);
                failures += 1;
                if failures == MOST_FAILURES {
                    *RESTING_UNTIL.lock() = Some(Instant::now() + LOOK_REST);
                    break;
                }
            }
        }
    }
    linked
}

// Measures a folder without holding up other work.
async fn measured(dir: &Path) -> Option<(usize, u64)> {
    let dir = dir.to_path_buf();
    host::spawn_blocking(move || measure(&dir)).await.ok()
}

// Picks the next mod to look up, new ones first: on disk, not from GameBanana, and not looked up since it changed.
fn next_unlinked(library: &Value, stamps: &HashMap<String, i64>, tried: &HashSet<(String, i64)>) -> Option<Unlinked> {
    let waiting = library.as_object()?.iter().filter_map(|(folder, entry)| {
        let stamp = *stamps.get(folder)?;
        let mod_id = stored_mod_id(Some(entry))?.to_string();
        let source = &entry["source"];
        let done = source["kind"] == "gamebanana" || entry[LOOKED_KEY].as_i64() == Some(stamp);
        if done || size_of_meta(Some(entry)).unwrap_or(0) == 0 || tried.contains(&(mod_id.clone(), stamp)) {
            return None;
        }
        let file = source[FILE].as_str().map(|file| file.rsplit_once('.').map_or(file, |(stem, _)| stem));
        let mut names: Vec<String> = file.into_iter().chain([display_name_of(folder)]).map(str::to_string).collect();
        names.dedup();
        let md5 = source[MD5].as_str().map(str::to_string);
        Some((entry[NEW_KEY] != true, Unlinked { mod_id, folder: folder.clone(), stamp, names, md5 }))
    });
    waiting.min_by_key(|(old, _)| *old).map(|(_, one)| one)
}

// Notes that a mod was looked up and links it, with every other mod from the same file, to the page found for it.
fn link(library: &mut Value, one: &Unlinked, page: Option<&Page>) -> usize {
    let Some(map) = library.as_object_mut() else {
        return 0;
    };
    let is_one = |entry: &Value| stored_mod_id(Some(entry)) == Some(one.mod_id.as_str());
    let same_file = |entry: &Value| one.md5.is_some() && entry["source"][MD5].as_str() == one.md5.as_deref();
    if let Some(entry) = map.values_mut().find(|entry| is_one(entry)) {
        entry[LOOKED_KEY] = json!(one.stamp);
    }
    let Some(page) = page else {
        return 0;
    };
    let linking = |entry: &Value| (is_one(entry) || same_file(entry)) && entry["source"]["kind"] != "gamebanana";
    let parts = map.values().filter(|entry| linking(entry)).count();
    for (folder, entry) in map.iter_mut().filter(|(_, entry)| linking(entry)) {
        let own_name = display_name_of(folder);
        if entry["source"]["kind"] == "archive" && entry["name"] == own_name {
            entry["name"] = json!(if parts > 1 { format!("{} ({own_name})", page.title) } else { page.title.clone() });
        }
        entry["version"] = page.source["version"].clone();
        entry["thumbnailUrl"] = page.source["thumbnailUrl"].clone();
        let Some(source) = entry["source"].as_object_mut() else {
            continue;
        };
        source.remove(FILE);
        source.remove(MD5);
        source.extend(page.source.as_object().cloned().unwrap_or_default());
        if let Some(root) = &page.root {
            source.entry("root").or_insert_with(|| json!(root));
        }
    }
    parts
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use super::*;

    fn stamps(folders: &[(&str, i64)]) -> HashMap<String, i64> {
        folders.iter().map(|(folder, stamp)| (folder.to_string(), *stamp)).collect()
    }

    fn page(root: Option<&str>) -> Page {
        Page {
            title: "Keqing Opulent".to_string(),
            root: root.map(str::to_string),
            source: json!({
                "kind": "gamebanana", "gbModId": 7, "gbFileId": 9, "version": "1.2", "thumbnailUrl": "https://x/y.jpg",
                "label": "Keqing Opulent", UPLOADED: 50,
            }),
        }
    }

    #[test]
    fn a_mods_folder_that_agrees_with_the_library_is_left_alone() {
        let folders = ["Keqing".to_string(), "DISABLED Ellen".to_string()];
        let known = json!({ "Keqing": { "modId": "a" }, "DISABLED Ellen": { "modId": "b" } });
        assert_eq!(changed_outside(&known, &folders), None);
        assert_eq!(changed_outside(&Value::Null, &folders), None, "a game never listed has nothing to compare");
        assert_eq!(changed_outside(&known, &folders[..1]), Some(Vec::new()), "a mod that is gone is listed at once");
        let one = json!({ "Keqing": { "modId": "a" } });
        assert_eq!(changed_outside(&one, &folders), Some(vec!["DISABLED Ellen".to_string()]));
        let half = json!({
            "Keqing": { "modId": "a", "isNew": true, "source": { "kind": "manual" } },
            "DISABLED Ellen": { "modId": "b", "isNew": true, "source": { "kind": "archive" } },
        });
        assert_eq!(changed_outside(&half, &folders), Some(vec!["Keqing".to_string()]), "listed while it was copied");
    }

    #[test]
    fn a_mod_put_in_by_hand_is_listed_as_new_once_its_files_stop_changing() {
        use crate::backend::system::config::LauncherConfig;
        use crate::backend::BackendState;

        *RESTING_UNTIL.lock() = Some(Instant::now() + LOOK_REST);
        let dir = fs_util::TempDir::new("arrivals-watch");
        let app = App::new();
        let config = LauncherConfig::load(dir.path());
        app.set_backend(BackendState::assemble(&app, dir.path().to_path_buf(), config));
        app.backend().config.set("behavior.modsEnabled", json!(true));
        let mods = mods_dir_for(&app, "genshin").unwrap();
        std::fs::create_dir_all(mods.join("Keqing")).unwrap();
        std::fs::write(mods.join("Keqing").join("Body.buf"), b"body").unwrap();
        let entry = |folder: &str| read_library(&app)["genshin"][folder].clone();
        host::block_on(async {
            let mut watched = Watched::default();
            look_at(&app, "genshin", &mut watched).await;
            assert!(entry("Keqing").is_null(), "the player's list is made by the first look at the Mods page");
            super::super::list_mods(&app, Some("genshin".to_string())).await.unwrap();
            assert!(entry("Keqing").is_object() && entry("Keqing").get(NEW_KEY).is_none());

            std::fs::create_dir_all(mods.join("Ellen")).unwrap();
            watched.stamp = None;
            look_at(&app, "genshin", &mut watched).await;
            look_at(&app, "genshin", &mut watched).await;
            assert!(entry("Ellen").is_null(), "an empty folder is still being filled");
            std::fs::write(mods.join("Ellen").join("Body.buf"), b"half").unwrap();
            look_at(&app, "genshin", &mut watched).await;
            std::fs::write(mods.join("Ellen").join("Body.buf"), b"all of it").unwrap();
            look_at(&app, "genshin", &mut watched).await;
            assert!(entry("Ellen").is_null() && watched.stamp.is_none());
            look_at(&app, "genshin", &mut watched).await;
            assert_eq!((entry("Ellen")[NEW_KEY].clone(), watched.waits), (json!(true), 0));
            assert!(watched.stamp.is_some(), "nothing is looked at again until the folder changes");
        });
    }

    #[test]
    fn a_mod_is_new_until_the_player_was_asked() {
        let mut library = json!({ "genshin": {
            "Keqing": { "modId": "a", "isNew": true },
            "Ellen": { "modId": "b", "isNew": true },
        } });
        assert!(unmark(&mut library, "genshin", &["a".to_string(), "gone".to_string()]));
        assert!(library["genshin"]["Keqing"].get(NEW_KEY).is_none());
        assert_eq!(library["genshin"]["Ellen"][NEW_KEY], true);
        assert!(!unmark(&mut library, "genshin", &["a".to_string()]));
        assert!(!unmark(&mut library, "zzz", &["a".to_string()]));
    }

    #[test]
    fn each_mod_is_looked_up_once_until_its_folder_changes_and_new_ones_first() {
        let library = json!({
            "Arlecchino": { "modId": "a", "sizeBytes": 5, "source": { "kind": "manual" } },
            "DISABLED Keqing_a1b2c": {
                "modId": "b", "sizeBytes": 5, "isNew": true,
                "source": { "kind": "archive", "file": "keqing_a1b2c.zip", "md5": "ff" },
            },
            "Empty": { "modId": "c", "sizeBytes": 0, "source": { "kind": "manual" } },
            "Gone": { "modId": "d", "sizeBytes": 5, "source": { "kind": "manual" } },
            "Online": { "modId": "e", "sizeBytes": 5, "source": { "kind": "gamebanana" } },
            "Seen": { "modId": "f", "sizeBytes": 5, "pageLookedAt": 3, "source": { "kind": "manual" } },
        });
        let on_disk = |seen: i64| {
            stamps(&[("Arlecchino", 1), ("DISABLED Keqing_a1b2c", 2), ("Empty", 1), ("Online", 1), ("Seen", seen)])
        };
        let mut tried = HashSet::new();
        let first = next_unlinked(&library, &on_disk(3), &tried).unwrap();
        assert_eq!((first.mod_id.as_str(), first.stamp, first.md5.as_deref()), ("b", 2, Some("ff")));
        assert_eq!(first.names, ["keqing_a1b2c", "Keqing_a1b2c"], "capitals can tell a name's words apart");
        tried.insert((first.mod_id, first.stamp));
        assert_eq!(next_unlinked(&library, &on_disk(3), &tried).unwrap().mod_id, "a");
        tried.insert(("a".to_string(), 1));
        assert_eq!(next_unlinked(&library, &on_disk(3), &tried), None);
        assert_eq!(next_unlinked(&library, &on_disk(4), &tried).unwrap().mod_id, "f", "its folder changed");
    }

    #[test]
    fn a_linked_mod_takes_its_pages_details_and_keeps_a_name_the_player_gave_it() {
        let one = |id: &str, md5: Option<&str>| Unlinked {
            mod_id: id.to_string(),
            folder: String::new(),
            stamp: 4,
            names: Vec::new(),
            md5: md5.map(str::to_string),
        };
        let mut library = json!({
            "My favourite": { "modId": "a", "sizeBytes": 5, "isNew": true, "source": { "kind": "manual" } },
            "DISABLED keqing_a1b2c": {
                "modId": "b", "name": "keqing_a1b2c",
                "source": { "kind": "archive", "root": "own", "file": "keqing_a1b2c.zip", "md5": "ff" },
            },
        });
        assert_eq!(link(&mut library, &one("a", None), None), 0);
        assert_eq!(library["My favourite"][LOOKED_KEY], 4);
        assert_eq!(library["My favourite"]["source"]["kind"], "manual");

        assert_eq!(link(&mut library, &one("a", None), Some(&page(Some("Keqing")))), 1);
        let entry = &library["My favourite"];
        assert_eq!((&entry["source"]["gbModId"], &entry["source"]["gbFileId"]), (&json!(7), &json!(9)));
        assert_eq!((&entry["source"]["root"], &entry["thumbnailUrl"]), (&json!("Keqing"), &json!("https://x/y.jpg")));
        assert!(entry.get("name").is_none() && entry[NEW_KEY] == true, "its name and mark stay");

        assert_eq!(link(&mut library, &one("b", Some("ff")), Some(&page(None))), 1);
        let entry = &library["DISABLED keqing_a1b2c"];
        assert_eq!((&entry["name"], &entry["source"]["root"]), (&json!("Keqing Opulent"), &json!("own")));
        assert!(entry["source"].get(MD5).is_none() && entry["source"].get(FILE).is_none());
        assert_eq!(link(&mut library, &one("b", None), Some(&page(None))), 0, "a linked mod is not linked again");
    }

    #[test]
    fn every_mod_of_one_file_is_linked_together_and_told_apart() {
        let part = |id: &str, name: &str| {
            json!({ "modId": id, "name": name, "source": { "kind": "archive", "inParts": true, "md5": "ff" } })
        };
        let mut library = json!({ "DISABLED Red": part("a", "Red"), "DISABLED Blue": part("b", "Mine") });
        let one =
            Unlinked { mod_id: "a".into(), folder: String::new(), stamp: 4, names: Vec::new(), md5: Some("ff".into()) };
        assert_eq!(link(&mut library, &one, Some(&page(None))), 2);
        assert_eq!(library["DISABLED Red"]["name"], "Keqing Opulent (Red)");
        assert_eq!(library["DISABLED Blue"]["name"], "Mine", "a name the player gave stays");
        assert_eq!(library["DISABLED Blue"]["source"]["inParts"], true);
    }

    #[test]
    fn a_folder_is_measured_with_everything_in_it() {
        let dir = fs_util::TempDir::new("arrivals-measure");
        dir.write("a.ini", b"12");
        dir.write("in/b.buf", b"345");
        let mut files = files_in(dir.path());
        files.sort();
        assert_eq!(files, [("a.ini".to_string(), 2), ("in/b.buf".to_string(), 3)]);
        assert_eq!(measure(dir.path()), (2, 5));
        assert_eq!(measure(&dir.path().join("gone")), (0, 0));
    }
}
