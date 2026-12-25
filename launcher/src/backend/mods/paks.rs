// ------------ Pak Mods ------------
// Unreal pak mods: before a pak game starts, its switched-on mods' pak files are mirrored into a Peebify folder inside
// the game's own mods folder, and that folder is removed when its mods are off. Nothing else in the game is touched.

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

use super::is_disabled_folder;
use crate::backend::library::game_profiles::{self, GameProfile};

pub(crate) const OWN_FOLDER: &str = "Peebify";
const PAK_FILES: [&str; 3] = ["pak", "utoc", "ucas"];
const MAX_DEPTH: usize = 8;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Synced {
    pub packages: usize,
    pub linked: usize,
    pub copied: usize,
    pub kept: usize,
    pub removed: usize,
}

// Returns the Peebify folder inside a pak game's own mods folder, or nothing for a game without pak mods.
pub(crate) fn target_for(profile: &GameProfile, install_root: &Path) -> Option<PathBuf> {
    let parts = game_profiles::mod_pak_dir(profile)?;
    Some(parts.iter().fold(install_root.to_path_buf(), |path, part| path.join(part)).join(OWN_FOLDER))
}

// Mirrors the switched-on mods' pak files into the Peebify folder and removes everything else in it.
pub(crate) fn sync(mods_dir: &Path, target: &Path) -> io::Result<Synced> {
    ours(target)?;
    let mut wanted = BTreeMap::new();
    let entries = match std::fs::read_dir(mods_dir) {
        Ok(entries) => Some(entries),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };
    for entry in entries.into_iter().flatten() {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().to_string();
        if entry.file_type()?.is_dir() && !name.starts_with('.') && !is_disabled_folder(&name) {
            collect(&entry.path(), Path::new(&name), 0, &mut wanted)?;
        }
    }
    drop_links(target)?;
    std::fs::create_dir_all(target)?;
    let packages = wanted.keys().filter(|key| key.ends_with(".pak")).count();
    let mut synced = Synced { packages, ..Synced::default() };
    for (rel, src) in wanted.values() {
        let dst = target.join(rel);
        if unchanged(src, &dst) {
            synced.kept += 1;
            continue;
        }
        if let Some(parent) = dst.parent() {
            std::fs::create_dir_all(parent)?;
        }
        if dst.exists() {
            std::fs::remove_file(&dst)?;
        }
        if place(src, &dst, true)? {
            synced.linked += 1;
        } else {
            synced.copied += 1;
        }
    }
    synced.removed = prune(target, target, &wanted)?;
    Ok(synced)
}

// Removes the Peebify folder and the mods in it, telling whether there was one.
pub(crate) fn clear(target: &Path) -> io::Result<bool> {
    ours(target)?;
    match std::fs::symlink_metadata(target) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
        Ok(_) => std::fs::remove_dir_all(target).map(|()| true),
    }
}

// Refuses any folder but Peebify's own, so nothing the player put in the game's mods folder is ever removed.
fn ours(target: &Path) -> io::Result<()> {
    if target.file_name().is_some_and(|name| name == OWN_FOLDER) {
        Ok(())
    } else {
        Err(io::Error::new(io::ErrorKind::InvalidInput, format!("{} is not Peebify's mods folder", target.display())))
    }
}

// Removes every link or junction at or under the Peebify folder unfollowed, so nothing reaches past the folder.
fn drop_links(path: &Path) -> io::Result<()> {
    let kind = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta.file_type(),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    if kind.is_symlink() {
        return std::fs::remove_dir(path).or_else(|_| std::fs::remove_file(path));
    }
    if kind.is_dir() {
        for entry in std::fs::read_dir(path)? {
            drop_links(&entry?.path())?;
        }
    }
    Ok(())
}

// Collects a mod's pak files under their path in the Peebify folder, keyed in lower case, without following links.
fn collect(dir: &Path, rel: &Path, depth: usize, wanted: &mut BTreeMap<String, (PathBuf, PathBuf)>) -> io::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        let path = entry.path();
        let inner = rel.join(entry.file_name());
        if kind.is_dir() && depth < MAX_DEPTH {
            collect(&path, &inner, depth + 1, wanted)?;
        } else if kind.is_file() && is_pak_file(&path) {
            wanted.insert(key_of(&inner), (inner, path));
        }
    }
    Ok(())
}

// Tells whether a file is one of the three files of an Unreal pak.
fn is_pak_file(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| PAK_FILES.iter().any(|ok| e.eq_ignore_ascii_case(ok)))
}

// Returns a path's key for matching, in lower case with forward slashes, as Windows paths ignore letter case.
fn key_of(rel: &Path) -> String {
    rel.to_string_lossy().replace('\\', "/").to_lowercase()
}

// Tells whether the game's copy has the mod file's length and modified time, so it needs no new copy.
fn unchanged(src: &Path, dst: &Path) -> bool {
    match (std::fs::metadata(src), std::fs::symlink_metadata(dst)) {
        (Ok(a), Ok(b)) => b.is_file() && a.len() == b.len() && a.modified().ok() == b.modified().ok(),
        _ => false,
    }
}

// Places a mod file in the game as a hard link when asked and possible, else as a copy with the file's time.
fn place(src: &Path, dst: &Path, link: bool) -> io::Result<bool> {
    if link && std::fs::hard_link(src, dst).is_ok() {
        return Ok(true);
    }
    std::fs::copy(src, dst)?;
    let modified = std::fs::metadata(src)?.modified()?;
    std::fs::File::options().write(true).open(dst)?.set_modified(modified)?;
    Ok(false)
}

// Removes every file under the Peebify folder that no switched-on mod wants, then the folders left empty.
fn prune(dir: &Path, target: &Path, wanted: &BTreeMap<String, (PathBuf, PathBuf)>) -> io::Result<usize> {
    let mut removed = 0;
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let kind = entry.file_type()?;
        if kind.is_dir() {
            removed += prune(&path, target, wanted)?;
            let _ = std::fs::remove_dir(&path);
            continue;
        }
        let rel = path.strip_prefix(target).unwrap_or(&path);
        if kind.is_symlink() || !wanted.contains_key(&key_of(rel)) {
            if std::fs::remove_file(&path).is_err() {
                std::fs::remove_dir(&path)?;
            }
            removed += 1;
        }
    }
    Ok(removed)
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use crate::backend::library::game_profiles;
    use crate::backend::system::fs_util::TempDir;

    use super::*;

    fn names_in(dir: &Path) -> Vec<String> {
        let mut found = Vec::new();
        let mut stack = vec![dir.to_path_buf()];
        while let Some(at) = stack.pop() {
            for entry in std::fs::read_dir(&at).unwrap().flatten() {
                if entry.path().is_dir() {
                    stack.push(entry.path());
                } else {
                    let rel = entry.path().strip_prefix(dir).unwrap().to_string_lossy().replace('\\', "/");
                    found.push(rel);
                }
            }
        }
        found.sort();
        found
    }

    #[test]
    fn enabled_mods_are_mirrored_and_disabled_ones_are_not() {
        let dir = TempDir::new("paks-enabled");
        dir.write("Mods/Munin/zzz_munin_P.pak", b"pak");
        dir.write("Mods/Munin/zzz_munin_P.utoc", b"utoc");
        dir.write("Mods/Munin/zzz_munin_P.ucas", b"ucas");
        dir.write("Mods/DISABLED Hat/hat.pak", b"hat");
        dir.write("Mods/.peebify-prev-Old/old.pak", b"old");
        let target = dir.path().join("game").join("~mods").join(OWN_FOLDER);
        let synced = sync(&dir.path().join("Mods"), &target).unwrap();
        assert_eq!(names_in(&target), ["Munin/zzz_munin_P.pak", "Munin/zzz_munin_P.ucas", "Munin/zzz_munin_P.utoc"]);
        assert_eq!(synced.packages, 1);
        assert_eq!(synced.linked + synced.copied, 3);
        assert_eq!(std::fs::read(target.join("Munin").join("zzz_munin_P.pak")).unwrap(), b"pak");
    }

    #[test]
    fn only_present_paks_count_as_staged_even_when_kept_from_a_previous_launch() {
        let dir = TempDir::new("paks-staged");
        let mods = dir.path().join("Mods");
        let target = target_for(game_profiles::profile("silverpalace"), dir.path()).unwrap();
        assert_eq!(sync(&mods, &target).unwrap().packages, 0);
        dir.write("Mods/DISABLED Hat/hat.pak", b"hat");
        dir.write("Mods/Skin/skin.utoc", b"utoc");
        assert_eq!(sync(&mods, &target).unwrap().packages, 0);
        dir.write("Mods/Skin/skin.PAK", b"skin");
        assert_eq!(sync(&mods, &target).unwrap().packages, 1);
        let again = sync(&mods, &target).unwrap();
        assert_eq!((again.packages, again.kept), (1, 2));
    }

    #[test]
    fn a_failed_library_scan_does_not_silently_prune_the_mirror() {
        let dir = TempDir::new("paks-scan");
        let bad = dir.write("Mods", b"not a directory");
        let previous = dir.write("game/Peebify/skin.pak", b"skin");
        assert!(sync(&bad, &dir.path().join("game").join(OWN_FOLDER)).is_err());
        assert_eq!(std::fs::read(previous).unwrap(), b"skin");
    }

    #[test]
    fn only_pak_files_reach_the_game() {
        let dir = TempDir::new("paks-only");
        dir.write("Mods/Skin/Sub/skin.PAK", b"pak");
        dir.write("Mods/Skin/readme.txt", b"read me");
        dir.write("Mods/Skin/preview.png", b"png");
        let target = dir.path().join("game").join(OWN_FOLDER);
        sync(&dir.path().join("Mods"), &target).unwrap();
        assert_eq!(names_in(&target), ["Skin/Sub/skin.PAK"]);
    }

    #[test]
    fn two_mods_with_the_same_file_name_both_land() {
        let dir = TempDir::new("paks-same-name");
        dir.write("Mods/Red/zzz_skin_P.pak", b"red");
        dir.write("Mods/Blue/zzz_skin_P.pak", b"blue");
        let target = dir.path().join("game").join(OWN_FOLDER);
        sync(&dir.path().join("Mods"), &target).unwrap();
        assert_eq!(names_in(&target), ["Blue/zzz_skin_P.pak", "Red/zzz_skin_P.pak"]);
        assert_eq!(std::fs::read(target.join("Blue").join("zzz_skin_P.pak")).unwrap(), b"blue");
    }

    #[test]
    fn a_second_sync_keeps_unchanged_files_and_drops_removed_ones() {
        let dir = TempDir::new("paks-second");
        dir.write("Mods/Keep/keep.pak", b"keep");
        dir.write("Mods/Gone/gone.pak", b"gone");
        let mods = dir.path().join("Mods");
        let target = dir.path().join("game").join(OWN_FOLDER);
        sync(&mods, &target).unwrap();
        std::fs::rename(mods.join("Gone"), mods.join("DISABLED Gone")).unwrap();
        let again = sync(&mods, &target).unwrap();
        assert_eq!((again.kept, again.linked + again.copied, again.removed), (1, 0, 1));
        assert_eq!(names_in(&target), ["Keep/keep.pak"]);
        assert!(!target.join("Gone").exists(), "an emptied mod folder goes too");
    }

    #[test]
    fn a_renamed_letter_case_keeps_the_file() {
        let dir = TempDir::new("paks-case");
        dir.write("Mods/Skin/skin.pak", b"x");
        let mods = dir.path().join("Mods");
        let target = dir.path().join("game").join(OWN_FOLDER);
        sync(&mods, &target).unwrap();
        std::fs::rename(mods.join("Skin"), mods.join("SKIN")).unwrap();
        sync(&mods, &target).unwrap();
        assert_eq!(names_in(&target).len(), 1);
        assert!(target.join("SKIN").join("skin.pak").is_file());
    }

    #[test]
    fn the_players_own_files_in_mods_are_never_touched() {
        let dir = TempDir::new("paks-own");
        dir.write("Mods/Skin/skin.pak", b"x");
        let mine = dir.write("game/~mods/mine_P.pak", b"mine");
        let target = dir.path().join("game").join("~mods").join(OWN_FOLDER);
        sync(&dir.path().join("Mods"), &target).unwrap();
        assert!(clear(&target).unwrap());
        assert!(!target.exists());
        assert_eq!(std::fs::read(mine).unwrap(), b"mine");
        assert!(!clear(&target).unwrap(), "a second clear finds nothing");
    }

    #[test]
    fn a_folder_that_is_not_peebifys_own_is_refused() {
        let dir = TempDir::new("paks-refuse");
        let mine = dir.write("game/~mods/mine_P.pak", b"mine");
        let not_ours = dir.path().join("game").join("~mods");
        assert!(sync(&dir.path().join("Mods"), &not_ours).is_err());
        assert!(clear(&not_ours).is_err());
        assert!(mine.is_file());
    }

    #[test]
    fn a_copy_is_made_when_a_link_cannot_be() {
        let dir = TempDir::new("paks-copy");
        let src = dir.write("src/skin.pak", b"skin");
        let dst = dir.path().join("dst").join("skin.pak");
        std::fs::create_dir_all(dst.parent().unwrap()).unwrap();
        assert!(!place(&src, &dst, false).unwrap(), "a copy, not a link");
        assert_eq!(std::fs::read(&dst).unwrap(), b"skin");
        assert!(unchanged(&src, &dst), "the copy carries the source's length and time");
    }

    fn junction(link: &Path, to: &Path) {
        std::fs::create_dir_all(link.parent().unwrap()).unwrap();
        let made = std::process::Command::new("cmd").args(["/C", "mklink", "/J"]).arg(link).arg(to).output().unwrap();
        assert!(made.status.success(), "mklink failed: {made:?}");
    }

    #[test]
    fn a_peebify_folder_that_is_a_junction_never_deletes_through_it() {
        let dir = TempDir::new("paks-junction-top");
        dir.write("Mods/Munin/zzz_munin_P.pak", b"pak");
        dir.write("Mods/Munin/readme.txt", b"keep");
        dir.write("Mods/DISABLED Hat/hat.pak", b"keep");
        let mods = dir.path().join("Mods");
        let target = dir.path().join("game").join(OWN_FOLDER);
        junction(&target, &mods);
        sync(&mods, &target).unwrap();
        assert_eq!(std::fs::read(mods.join("Munin").join("readme.txt")).unwrap(), b"keep");
        assert_eq!(std::fs::read(mods.join("DISABLED Hat").join("hat.pak")).unwrap(), b"keep");
        assert!(!std::fs::symlink_metadata(&target).unwrap().file_type().is_symlink());
        assert_eq!(names_in(&target), ["Munin/zzz_munin_P.pak"]);
    }

    #[test]
    fn a_junction_inside_the_peebify_folder_is_removed_not_followed() {
        let dir = TempDir::new("paks-junction-inner");
        dir.write("Mods/Munin/zzz_munin_P.pak", b"pak");
        dir.write("elsewhere/zzz_munin_P.pak", b"keep");
        dir.write("elsewhere/other.txt", b"keep");
        let elsewhere = dir.path().join("elsewhere");
        let target = dir.path().join("game").join(OWN_FOLDER);
        junction(&target.join("Munin"), &elsewhere);
        sync(&dir.path().join("Mods"), &target).unwrap();
        assert_eq!(std::fs::read(elsewhere.join("zzz_munin_P.pak")).unwrap(), b"keep");
        assert_eq!(std::fs::read(elsewhere.join("other.txt")).unwrap(), b"keep");
        assert_eq!(std::fs::read(target.join("Munin").join("zzz_munin_P.pak")).unwrap(), b"pak");
    }

    #[test]
    fn target_for_builds_the_pak_folder() {
        let root = Path::new("C:\\Games\\Silver Palace");
        let expected = root.join("SilverPalace").join("Content").join("Paks").join("~mods").join(OWN_FOLDER);
        assert_eq!(target_for(game_profiles::profile("silverpalace"), root), Some(expected));
        assert_eq!(target_for(game_profiles::profile("wuwa"), root), None);
    }
}
