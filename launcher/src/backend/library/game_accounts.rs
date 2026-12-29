// ------------ Game Accounts ------------
// The sign-ins of games that a player saved on this PC. A game keeps its sign-in in files of its own, and swapping them
// switches accounts. Saved copies are sealed with DPAPI and never leave this PC.

use std::path::{Component, Path, PathBuf};

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use winreg::enums::{RegType, KEY_READ, KEY_SET_VALUE};
use winreg::{RegKey, RegValue};

use super::game_profiles::{self, GameProfile, SignInPlace};
use super::kuro_notes;
use crate::backend::system::fs_util;
use crate::backend::system::host::{self, App};
use crate::backend::system::{platform, process};

const KEPT_FOLDER: &str = "game-accounts";
const INDEX: &str = "accounts.json";
// Older game versions keep the sign-in in this registry value, whose name ends with the region and a hash.
const OLD_VALUE: &str = "MIHOYOSDK_ADL_PROD_";
// The registry values where a game writes down who played last.
const LAST_PLAYER: [&str; 4] =
    ["__LastUid__", "App_LastUserID", "GENERAL_DATA_V2_LastLoginUserId", "PLDK_cachedRoleId"];
const MAX_SIGN_IN: u64 = 8 * 1024 * 1024;
const MAX_NAME: usize = 40;
const MOST: usize = 20;

// ------------ What Is Kept ------------
// The list of saved accounts, with the one the game holds now and who had played when that one was put in place.

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct GameAccount {
    pub id: String,
    pub name: String,
    pub player: Option<String>,
    mark: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Kept {
    current: Option<String>,
    left: Option<String>,
    accounts: Vec<GameAccount>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct GameAccounts {
    pub signed_in: bool,
    pub current: Option<String>,
    pub accounts: Vec<GameAccount>,
}

#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
struct SignIn {
    files: Vec<(String, String)>,
    values: Vec<(String, u32, String)>,
}

impl SignIn {
    // Returns a digest that is the same only for the same sign-in.
    fn mark(&self) -> String {
        let text = serde_json::to_vec(self).unwrap_or_default();
        hex::encode(ring::digest::digest(&ring::digest::SHA256, &text))
    }
}

// Where one game keeps its sign-in, and where Peebify keeps the saved ones. A Kuro game's folder holds more than its
// sign-in, so only those files are swapped, and they also say whose they are.
struct Place {
    data: PathBuf,
    folder: PathBuf,
    kuro: bool,
    registry: Option<&'static str>,
    kept: PathBuf,
}

impl Place {
    // Returns a neighbour of the sign-in's folder, for a swap that is on its way.
    fn beside(&self, what: &str) -> PathBuf {
        let name = self.folder.file_name().unwrap_or_default().to_string_lossy();
        self.folder.with_file_name(format!("{name}.peebify-{what}"))
    }

    // Opens the game's registry key as the desktop's user.
    fn key(&self, access: u32) -> Option<RegKey> {
        platform::user_registry().ok()?.open_subkey_with_flags(self.registry?, access).ok()
    }

    // Reads the list of saved accounts.
    fn index(&self) -> Result<Kept, String> {
        let kept = fs_util::read_kept_json_store(&self.kept.join(INDEX))?;
        kept.map(serde_json::from_value).transpose().map(Option::unwrap_or_default).map_err(|e| e.to_string())
    }

    // Saves the list of saved accounts.
    fn save_index(&self, kept: &Kept) -> Result<(), String> {
        std::fs::create_dir_all(&self.kept).map_err(|e| e.to_string())?;
        let bytes = serde_json::to_vec(kept).map_err(|e| e.to_string())?;
        fs_util::write_atomic(&self.kept.join(INDEX), &bytes).map_err(|e| format!("The accounts weren't saved: {e}"))
    }

    // Returns the file a saved sign-in is sealed in.
    fn sealed(&self, id: &str) -> PathBuf {
        self.kept.join(format!("{id}.bin"))
    }

    // Seals a sign-in and saves it under an account's id.
    fn seal(&self, id: &str, sign_in: &SignIn) -> Result<(), String> {
        std::fs::create_dir_all(&self.kept).map_err(|e| e.to_string())?;
        let plain = serde_json::to_vec(sign_in).map_err(|e| e.to_string())?;
        let sealed = protect(&plain).ok_or("Windows couldn't protect the sign-in, so it wasn't saved.")?;
        fs_util::write_atomic(&self.sealed(id), &sealed).map_err(|e| format!("The sign-in wasn't saved: {e}"))
    }

    // Opens a saved sign-in.
    fn open(&self, id: &str) -> Result<SignIn, String> {
        let gone = "That saved sign-in can't be opened. Sign in to the game again.";
        let sealed = std::fs::read(self.sealed(id)).map_err(|_| gone)?;
        serde_json::from_slice(&unprotect(&sealed)?).map_err(|_| gone.to_string())
    }
}

// ------------ The Game's Own Sign-in ------------

// Lists the files of a game's sign-in by their path inside its folder, a Kuro game's last used ones at the end.
fn listed(place: &Place) -> Vec<(String, PathBuf, u64)> {
    let folder = &place.folder;
    if !folder.is_dir() {
        return Vec::new();
    }
    let files = if place.kuro {
        let own = |folder: PathBuf| kuro_notes::SIGN_IN.map(|name| folder.join(name));
        let files = kuro_notes::sign_in_folders(folder).into_iter().flat_map(own);
        files.filter_map(|path| Some((path.clone(), std::fs::metadata(path).ok()?.len()))).collect()
    } else {
        let mut files = fs_util::list_files(folder);
        files.sort();
        files
    };
    let inside = |path: &Path| Some(path.strip_prefix(folder).ok()?.to_str()?.replace('\\', "/"));
    files.into_iter().filter_map(|(path, size)| Some((inside(&path)?, path, size))).collect()
}

// Reads the sign-in the game holds now, or nothing when it holds none.
fn read(place: &Place) -> Result<Option<SignIn>, String> {
    if place.kuro && last_player(place).is_none() {
        return Ok(None);
    }
    held(place).map(|held| (!held.files.is_empty() || !held.values.is_empty()).then_some(held))
}

// Reads the files and values a game keeps its sign-in in, whether or not anyone is signed in.
fn held(place: &Place) -> Result<SignIn, String> {
    let files = listed(place);
    if files.iter().map(|(.., size)| size).sum::<u64>() > MAX_SIGN_IN {
        return Err("Peebify doesn't recognize this game's sign-in format".to_string());
    }
    let mut sign_in = SignIn::default();
    for (name, path, _) in files {
        let bytes = std::fs::read(path).map_err(|e| format!("The game's sign-in can't be read: {e}"))?;
        sign_in.files.push((name, BASE64.encode(bytes)));
    }
    if let Some(key) = place.key(KEY_READ) {
        let old = key.enum_values().flatten().filter(|(name, _)| name.starts_with(OLD_VALUE));
        let kept = old.filter(|(_, value)| value.bytes.len() > 1);
        sign_in.values = kept.map(|(name, value)| (name, value.vtype as u32, BASE64.encode(&value.bytes))).collect();
    }
    Ok(sign_in)
}

// Reads a player's id from a registry value, which is a number or text that ends with a zero byte.
fn player_in(value: &RegValue) -> Option<String> {
    let id = match value.vtype {
        RegType::REG_DWORD => u32::from_le_bytes(value.bytes.get(..4)?.try_into().ok()?).to_string(),
        _ => String::from_utf8_lossy(&value.bytes).trim_matches(['\0', ' ']).to_string(),
    };
    (id.len() > 1 && id.bytes().all(|b| b.is_ascii_digit())).then_some(id)
}

// Returns who played last as a game wrote it down in its registry key.
pub(super) fn player_of(registry: &str) -> Option<String> {
    let known = |name: &str| LAST_PLAYER.iter().any(|start| name.starts_with(start));
    let key = platform::user_registry().ok()?.open_subkey_with_flags(registry, KEY_READ).ok()?;
    let player = key.enum_values().flatten().filter(|(name, _)| known(name)).find_map(|(_, value)| player_in(&value));
    player
}

// Returns who played last as the game wrote it down: with its sign-in, in the registry or in a file's name.
fn last_player(place: &Place) -> Option<String> {
    if place.kuro {
        return kuro_notes::last_account(&place.folder);
    }
    if let Some(player) = place.registry.and_then(player_of) {
        return Some(player);
    }
    let files = std::fs::read_dir(place.data.join("Persistent").join("LocalStorage")).ok()?.flatten();
    let own = files.filter_map(|file| {
        let name = file.file_name();
        let id = name.to_str()?.strip_prefix("USD_")?.strip_suffix(".bin")?.to_string();
        let played = id.len() > 1 && id.bytes().all(|b| b.is_ascii_digit());
        Some((file.metadata().ok()?.modified().ok()?, id)).filter(|_| played)
    });
    own.max().map(|(_, id)| id)
}

// Returns the player a game still names after a switch, though they no longer play. Kuro's name changes with the files.
fn left_behind(place: &Place) -> Option<String> {
    last_player(place).filter(|_| !place.kuro)
}

// Puts a swap that never finished back the way it was.
fn recover(place: &Place) {
    let (folder, old, new) = (&place.folder, place.beside("old"), place.beside("new"));
    if old.is_dir() && !folder.exists() {
        match std::fs::rename(&old, folder) {
            Ok(()) => log::warn!("[game-accounts] put back a sign-in from a switch that didn't finish"),
            Err(e) => log::warn!("[game-accounts] an unfinished switch could not be put back: {e}"),
        }
        return;
    }
    for left in [old, new] {
        let _ = std::fs::remove_dir_all(left);
    }
}

// Opens a sign-in's files with their places in a folder, refusing any path that would leave it.
fn opened(folder: &Path, sign_in: &SignIn) -> Result<Vec<(PathBuf, Vec<u8>)>, String> {
    let damaged = "That saved sign-in is damaged.";
    let one = |(name, bytes): &(String, String)| {
        let inside = Path::new(name);
        let stays = inside.components().all(|part| matches!(part, Component::Normal(_)));
        let bytes = BASE64.decode(bytes).ok().filter(|_| stays).ok_or(damaged)?;
        Ok((folder.join(inside), bytes))
    };
    sign_in.files.iter().map(one).collect()
}

// Writes a sign-in's files into a folder, each at once so none is ever half there.
fn write_files(folder: &Path, sign_in: &SignIn) -> Result<(), String> {
    for (path, bytes) in opened(folder, sign_in)? {
        std::fs::create_dir_all(path.parent().unwrap_or(folder)).map_err(|e| e.to_string())?;
        fs_util::write_atomic(&path, &bytes).map_err(|e| format!("Couldn't apply the saved sign-in ({e})"))?;
    }
    Ok(())
}

// Makes a Kuro game hold exactly the given sign-in files, and puts the old ones back on any failure.
fn replace_files(place: &Place, sign_in: &SignIn) -> Result<(), String> {
    let hold = |wanted: &SignIn| {
        write_files(&place.folder, wanted)?;
        for (name, path, _) in listed(place) {
            if wanted.files.iter().all(|(kept, _)| *kept != name) {
                std::fs::remove_file(path).map_err(|e| format!("Couldn't remove the saved sign-in ({e})"))?;
            }
        }
        Ok(())
    };
    let before = held(place)?;
    hold(sign_in).inspect_err(|_| {
        if let Err(e) = hold(&before) {
            log::warn!("[game-accounts] the old sign-in could not be put back: {e}");
        }
    })
}

// Makes the registry hold exactly the given old sign-in values.
fn write_values(place: &Place, values: &[(String, u32, String)]) -> Result<(), String> {
    let Some(key) = place.key(KEY_READ | KEY_SET_VALUE) else {
        return if values.is_empty() { Ok(()) } else { Err("Start the game once, then try again.".to_string()) };
    };
    let failed = |e: std::io::Error| format!("Couldn't apply the saved sign-in ({e})");
    let names: Vec<String> = key.enum_values().flatten().map(|(name, _)| name).collect();
    let gone = |name: &&String| name.starts_with(OLD_VALUE) && values.iter().all(|(kept, ..)| kept != *name);
    for name in names.iter().filter(gone) {
        key.delete_value(name).map_err(failed)?;
    }
    for (name, kind, bytes) in values {
        let vtype = if *kind == RegType::REG_SZ as u32 { RegType::REG_SZ } else { RegType::REG_BINARY };
        let bytes = BASE64.decode(bytes).map_err(|_| "That saved sign-in is damaged.")?;
        key.set_raw_value(name, &RegValue { bytes: bytes.into(), vtype }).map_err(failed)?;
    }
    Ok(())
}

// Gives up the old folder when nothing took its place, which would look like a switch that didn't finish.
fn set_aside(folder: &Path, old: &Path, new: &Path) -> Result<(), String> {
    if folder.exists() || !old.exists() {
        return Ok(());
    }
    std::fs::rename(old, new).map_err(|e| format!("Couldn't remove the saved sign-in ({e})"))
}

// Puts a sign-in in the game's place, or none so the game asks for one, and leaves the old one there on any failure.
fn replace(place: &Place, sign_in: &SignIn) -> Result<(), String> {
    if place.kuro {
        return replace_files(place, sign_in);
    }
    let (folder, old, new) = (&place.folder, place.beside("old"), place.beside("new"));
    let before = held(place)?;
    if !sign_in.files.is_empty() {
        if let Err(e) = write_files(&new, sign_in) {
            let _ = std::fs::remove_dir_all(&new);
            return Err(e);
        }
    }
    let had = folder.exists();
    let moved = (|| {
        if had {
            std::fs::rename(folder, &old)?;
        }
        if new.exists() {
            std::fs::rename(&new, folder)?;
        }
        Ok(())
    })();
    let put = moved
        .map_err(|e: std::io::Error| format!("Couldn't apply the saved sign-in ({e})"))
        .and_then(|()| write_values(place, &sign_in.values))
        .and_then(|()| set_aside(folder, &old, &new));
    if let Err(e) = put {
        if !had || old.exists() {
            let _ = std::fs::remove_dir_all(folder);
        }
        let _ = write_values(place, &before.values);
        recover(place);
        return Err(e);
    }
    recover(place);
    Ok(())
}

// ------------ Whose Sign-in It Is ------------
// Who played last says nothing while it is still the player from before the last switch.

// Returns which saved account the game's sign-in belongs to, or nothing when it could be someone new.
fn recognise(kept: &Kept, mark: &str, player: Option<&str>) -> Option<usize> {
    let at = |test: &dyn Fn(&GameAccount) -> bool| kept.accounts.iter().position(test);
    if let Some(same) = at(&|account| account.mark == mark) {
        return Some(same);
    }
    let player = player.filter(|player| kept.left.as_deref() != Some(player));
    if let Some(theirs) = player.and_then(|player| at(&|account| account.player.as_deref() == Some(player))) {
        return Some(theirs);
    }
    let current = at(&|account| Some(&account.id) == kept.current.as_ref())?;
    (player.is_none() || kept.accounts[current].player.is_none()).then_some(current)
}

// Brings the saved copy of the account the game holds up to date and returns the game's sign-in.
fn settle(place: &Place, kept: &mut Kept) -> Result<Option<SignIn>, String> {
    recover(place);
    let before = kept.clone();
    let now = read(place)?;
    let player = last_player(place);
    let found = now.as_ref().and_then(|now| recognise(kept, &now.mark(), player.as_deref()));
    if player.is_some() && player != kept.left {
        kept.left = None;
    }
    kept.current = found.map(|at| kept.accounts[at].id.clone());
    if let (Some(now), Some(at)) = (&now, found) {
        let fresh = player.filter(|player| {
            kept.left.as_ref() != Some(player)
                && kept.accounts.iter().all(|account| account.player.as_ref() != Some(player))
        });
        let account = &mut kept.accounts[at];
        if account.mark != now.mark() {
            place.seal(&account.id, now)?;
            account.mark = now.mark();
        }
        account.player = account.player.take().or(fresh);
    }
    if *kept != before {
        place.save_index(kept)?;
    }
    Ok(now)
}

// Saves the game's sign-in as a new account and makes it the current one.
fn add(place: &Place, kept: &mut Kept, sign_in: &SignIn, name: String) -> Result<(), String> {
    if kept.accounts.len() >= MOST {
        return Err(format!("You can save {MOST} accounts for a game. Remove one first."));
    }
    let id = uuid::Uuid::new_v4().simple().to_string();
    let used = |player: &String| kept.accounts.iter().any(|account| account.player.as_ref() == Some(player));
    let player = last_player(place).filter(|player| kept.left.as_ref() != Some(player) && !used(player));
    place.seal(&id, sign_in)?;
    kept.accounts.push(GameAccount { id: id.clone(), name, player, mark: sign_in.mark() });
    kept.current = Some(id);
    place.save_index(kept)
}

// Returns a name for an account nobody named: its player's id where the game shows it, or a number that is free.
fn unnamed(place: &Place, kept: &Kept) -> String {
    let taken = |name: &String| kept.accounts.iter().any(|account| account.name == *name);
    let player = left_behind(place).filter(|player| kept.left.as_ref() != Some(player) && !taken(player));
    player.unwrap_or_else(|| {
        let numbered = (1..).map(|n| format!("Account {n}"));
        numbered.into_iter().find(|name| !taken(name)).unwrap_or_default()
    })
}

// Checks a name the player typed.
fn named(name: &str) -> Result<String, String> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > MAX_NAME || name.chars().any(char::is_control) {
        return Err(format!("Use a name of 1 to {MAX_NAME} characters."));
    }
    Ok(name.to_string())
}

// ------------ What The Player Does ------------

pub(crate) enum Change {
    Look,
    Save(String),
    Switch(String),
    Another,
    Rename(String, String),
    Remove(String),
}

// Does one change to the saved accounts and returns how they stand after it.
fn apply(place: &Place, change: Change) -> Result<GameAccounts, String> {
    let gone = "Peebify no longer has a saved sign-in for that account";
    let mut kept = place.index()?;
    let mut now = settle(place, &mut kept)?;
    match change {
        Change::Look => {}
        Change::Save(name) => {
            let sign_in = now.as_ref().ok_or("Sign in to the game first")?;
            let name = if name.is_empty() { unnamed(place, &kept) } else { named(&name)? };
            match kept.accounts.iter_mut().find(|account| Some(&account.id) == kept.current.as_ref()) {
                Some(account) => {
                    account.name = name;
                    place.save_index(&kept)?;
                }
                None => add(place, &mut kept, sign_in, name)?,
            }
        }
        Change::Switch(id) => {
            if !kept.accounts.iter().any(|account| account.id == id) {
                return Err(gone.to_string());
            }
            if kept.current.as_ref() != Some(&id) {
                let next = place.open(&id)?;
                keep_outgoing(place, &mut kept, now.as_ref())?;
                replace(place, &next)?;
                (kept.left, kept.current) = (left_behind(place), Some(id));
                place.save_index(&kept)?;
                now = Some(next);
            }
        }
        Change::Another => {
            keep_outgoing(place, &mut kept, now.as_ref())?;
            replace(place, &SignIn::default())?;
            (kept.left, kept.current) = (left_behind(place), None);
            place.save_index(&kept)?;
            now = None;
        }
        Change::Rename(id, name) => {
            let name = named(&name)?;
            kept.accounts.iter_mut().find(|account| account.id == id).ok_or(gone)?.name = name;
            place.save_index(&kept)?;
        }
        Change::Remove(id) => {
            kept.accounts.retain(|account| account.id != id);
            kept.current = kept.current.filter(|current| *current != id);
            place.save_index(&kept)?;
            let sealed = place.sealed(&id);
            if id.bytes().all(|b| b.is_ascii_alphanumeric()) && sealed.exists() {
                std::fs::remove_file(sealed).map_err(|e| e.to_string())?;
            }
        }
    }
    if place.kuro {
        // Kuro's id for an account is not the one its games show.
        kept.accounts.iter_mut().for_each(|account| account.player = None);
    }
    Ok(GameAccounts { signed_in: now.is_some(), current: kept.current, accounts: kept.accounts })
}

// Saves the game's sign-in under a plain name when it isn't saved yet, so a switch never loses one.
fn keep_outgoing(place: &Place, kept: &mut Kept, now: Option<&SignIn>) -> Result<(), String> {
    match now {
        Some(now) if kept.current.is_none() => {
            let name = unnamed(place, kept);
            add(place, kept, now, name)
        }
        _ => Ok(()),
    }
}

// Does one change for an installed game that is closed, keeping it from starting meanwhile.
pub(crate) async fn change(app: &App, game_id: &str, change: Change) -> Result<GameAccounts, String> {
    let profile = game_profiles::known_profile(game_id).ok_or("Peebify doesn't know that game.")?;
    let sign_in = profile.sign_in.ok_or("This game has no saved accounts.")?;
    let game = &app.backend().game;
    let root = game.resolve_install_root(profile.id, profile).await.ok_or("Install the game first.")?;
    let running = format!("Close {} first.", game_profiles::display_name(profile));
    let _starting = if game.is_game_active_id(profile.id) { None } else { game.mark_launching(profile.id) };
    let _starting = _starting.ok_or(running.clone())?;
    if process::find_by_name_under(game_profiles::client_process_name(profile), &root).await.is_some() {
        return Err(running);
    }
    let kept = app.backend().user_data.join(KEPT_FOLDER).join(profile.id);
    let place = place(profile, sign_in, &root, kept).ok_or("The Windows user's folder could not be found.")?;
    host::spawn_blocking(move || apply(&place, change)).await.map_err(|e| e.to_string())?
}

// Returns where an installed game keeps its sign-in.
fn place(profile: &GameProfile, sign_in: SignInPlace, root: &Path, kept: PathBuf) -> Option<Place> {
    Some(match sign_in {
        SignInPlace::HoyoPass => {
            let data = game_profiles::data_dir(root, profile.executable_name);
            let registry = profile.unity_settings.map(|unity| unity.registry);
            Place { folder: data.join("SDKCaches").join("HoYoPass"), data, kuro: false, registry, kept }
        }
        SignInPlace::Kuro => {
            let folder = kuro_notes::sign_in_root(profile.id)?;
            Place { data: folder.clone(), folder, kuro: true, registry: None, kept }
        }
        SignInPlace::LocalLow { data, folder, registry } => {
            let data = host::local_app_data_low()?.join(data);
            Place { folder: data.join(folder), data, kuro: false, registry: Some(registry), kept }
        }
    })
}

// Deletes every saved sign-in, as clearing the launcher's data promises.
pub(crate) fn wipe(user_data: &Path) {
    let folder = user_data.join(KEPT_FOLDER);
    if folder.exists() {
        if let Err(e) = std::fs::remove_dir_all(&folder) {
            log::warn!("[game-accounts] the saved sign-ins could not be deleted: {e}");
        }
    }
}

// ------------ Sealing ------------
// Windows seals a saved sign-in so that only this Windows user can open it again.

// Encrypts bytes with DPAPI for the current Windows user, or nothing when that fails.
fn protect(data: &[u8]) -> Option<Vec<u8>> {
    use windows_sys::Win32::Security::Cryptography::{CryptProtectData, CRYPT_INTEGER_BLOB};

    let input = CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr() as *mut u8 };
    let mut output = CRYPT_INTEGER_BLOB { cbData: 0, pbData: std::ptr::null_mut() };

    let ok = unsafe {
        CryptProtectData(
            &input,
            std::ptr::null(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            0,
            &mut output,
        )
    };
    if ok == 0 {
        return None;
    }
    Some(take_blob(&mut output))
}

// Decrypts DPAPI bytes, with the Windows error when it fails.
fn unprotect(data: &[u8]) -> Result<Vec<u8>, String> {
    use windows_sys::Win32::Security::Cryptography::{CryptUnprotectData, CRYPT_INTEGER_BLOB};

    let input = CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr() as *mut u8 };
    let mut output = CRYPT_INTEGER_BLOB { cbData: 0, pbData: std::ptr::null_mut() };

    let ok = unsafe {
        CryptUnprotectData(
            &input,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            0,
            &mut output,
        )
    };
    if ok == 0 {
        return Err(format!("Windows could not decrypt it ({})", std::io::Error::last_os_error()));
    }
    Ok(take_blob(&mut output))
}

// Copies the bytes out of a Windows-owned blob and frees it.
fn take_blob(blob: &mut windows_sys::Win32::Security::Cryptography::CRYPT_INTEGER_BLOB) -> Vec<u8> {
    use windows_sys::Win32::Foundation::LocalFree;

    let out = unsafe { std::slice::from_raw_parts(blob.pbData, blob.cbData as usize).to_vec() };
    unsafe { LocalFree(blob.pbData as *mut core::ffi::c_void) };
    blob.pbData = std::ptr::null_mut();
    blob.cbData = 0;
    out
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use super::*;

    struct Game {
        place: Place,
        root: PathBuf,
    }

    impl Drop for Game {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    impl Game {
        fn new() -> Game {
            let root = std::env::temp_dir().join(format!("peebify-accounts-{}", uuid::Uuid::new_v4()));
            let data = root.join("Game_Data");
            let folder = data.join("SDKCaches").join("HoYoPass");
            Game { place: Place { folder, data, kuro: false, registry: None, kept: root.join("kept") }, root }
        }

        fn sign_in(&self, who: &str) {
            let folder = self.place.folder.join("ABC");
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::write(folder.join("HYPass_2"), who).unwrap();
        }

        fn signed_in(&self) -> Option<String> {
            std::fs::read_to_string(self.place.folder.join("ABC").join("HYPass_2")).ok()
        }

        fn plays(&self, uid: &str) {
            let folder = self.place.data.join("Persistent").join("LocalStorage");
            let _ = std::fs::remove_dir_all(&folder);
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::write(folder.join("USD_0.bin"), "").unwrap();
            std::fs::write(folder.join(format!("USD_{uid}.bin")), "").unwrap();
        }

        fn does(&self, change: Change) -> GameAccounts {
            apply(&self.place, change).unwrap()
        }

        fn named(&self, name: &str) -> String {
            let accounts = self.does(Change::Look).accounts;
            accounts.into_iter().find(|account| account.name == name).unwrap().id
        }
    }

    #[test]
    fn switching_swaps_the_sign_in_and_keeps_the_newest_of_each() {
        let game = Game::new();
        assert_eq!(game.does(Change::Look), GameAccounts::default());
        assert!(apply(&game.place, Change::Save("Main".into())).is_err(), "nobody is signed in");
        game.sign_in("main 1");
        let saved = game.does(Change::Save(" Main ".into()));
        assert_eq!((saved.accounts.len(), saved.accounts[0].name.as_str()), (1, "Main"));

        let empty = game.does(Change::Another);
        assert!(!empty.signed_in && empty.current.is_none() && game.signed_in().is_none());
        assert!(!game.does(Change::Look).signed_in, "looking again doesn't bring the old one back");
        assert!(!game.place.beside("old").exists() && !game.place.beside("new").exists());
        game.sign_in("alt 1");
        assert!(game.does(Change::Look).current.is_none(), "a new sign-in isn't taken for a saved one");
        game.does(Change::Save("Alt".into()));

        game.sign_in("alt 2");
        assert_eq!(game.does(Change::Switch(game.named("Main"))).current, Some(game.named("Main")));
        assert_eq!(game.signed_in().as_deref(), Some("main 1"));
        game.does(Change::Switch(game.named("Alt")));
        assert_eq!(game.signed_in().as_deref(), Some("alt 2"), "a renewed sign-in is kept");
    }

    #[test]
    fn a_sign_in_that_is_not_saved_is_kept_before_a_switch() {
        let game = Game::new();
        game.sign_in("main");
        game.does(Change::Save("Main".into()));
        game.does(Change::Another);
        game.sign_in("friend");
        let after = game.does(Change::Switch(game.named("Main")));
        assert_eq!(after.accounts.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(), ["Main", "Account 1"]);
        game.does(Change::Switch(game.named("Account 1")));
        assert_eq!(game.signed_in().as_deref(), Some("friend"));
    }

    #[test]
    fn another_player_is_never_saved_over_someone() {
        let game = Game::new();
        game.sign_in("main");
        game.plays("700000001");
        game.does(Change::Save("Main".into()));
        assert_eq!(game.does(Change::Look).accounts[0].player.as_deref(), Some("700000001"));
        game.sign_in("someone else");
        game.plays("700000002");
        assert!(game.does(Change::Look).current.is_none());
        game.does(Change::Switch(game.named("Main")));
        assert_eq!(game.signed_in().as_deref(), Some("main"));

        game.does(Change::Another);
        game.sign_in("a third, who has not played yet");
        assert!(game.does(Change::Look).current.is_none(), "the last player is still the one from before");
        assert_eq!(game.place.open(&game.named("Main")).unwrap().files[0].1, BASE64.encode("main"));
    }

    #[test]
    fn a_failed_or_unfinished_switch_leaves_the_old_sign_in() {
        let game = Game::new();
        game.sign_in("main");
        let bad = SignIn { files: vec![("../out".into(), BASE64.encode("x"))], values: Vec::new() };
        assert!(replace(&game.place, &bad).is_err());
        let damaged = SignIn { files: vec![("ABC/HYPass_2".into(), "?".into())], values: Vec::new() };
        assert!(replace(&game.place, &damaged).is_err());
        let values = vec![("MIHOYOSDK_ADL_PROD_X".to_string(), 3, String::new())];
        assert!(replace(&game.place, &SignIn { files: Vec::new(), values }).is_err());
        assert_eq!(game.signed_in().as_deref(), Some("main"));

        std::fs::rename(&game.place.folder, game.place.beside("old")).unwrap();
        game.does(Change::Look);
        assert_eq!(game.signed_in().as_deref(), Some("main"));
        assert!(!game.place.beside("old").exists() && !game.place.beside("new").exists());
    }

    #[test]
    fn accounts_are_renamed_and_removed_with_their_sign_in() {
        let game = Game::new();
        game.sign_in("main");
        game.does(Change::Save("Main".into()));
        let id = game.named("Main");
        game.does(Change::Rename(id.clone(), "Europe".into()));
        assert!(apply(&game.place, Change::Rename(id.clone(), "  ".into())).is_err());
        assert_eq!(game.named("Europe"), id);
        let sealed = std::fs::read(game.place.sealed(&id)).unwrap();
        assert!(!sealed.windows(4).any(|part| part == b"ABC/"), "the sign-in is sealed");
        assert!(game.does(Change::Remove(id.clone())).accounts.is_empty());
        assert!(!game.place.sealed(&id).exists() && game.signed_in().is_some());
        assert!(apply(&game.place, Change::Switch(id)).is_err());
    }

    #[test]
    fn a_player_is_read_from_a_number_or_from_text() {
        let value = |vtype, bytes: &[u8]| RegValue { bytes: bytes.to_vec().into(), vtype };
        assert_eq!(player_in(&value(RegType::REG_BINARY, b"700000001\0")).as_deref(), Some("700000001"));
        assert_eq!(player_in(&value(RegType::REG_DWORD, &77_u32.to_le_bytes())).as_deref(), Some("77"));
        let empty = [(RegType::REG_DWORD, &[0u8; 4][..]), (RegType::REG_BINARY, b"0\0"), (RegType::REG_SZ, b"")];
        for (kind, bytes) in empty {
            assert_eq!(player_in(&value(kind, bytes)), None);
        }
    }

    #[test]
    fn a_kuro_switch_only_touches_the_sign_in_files_of_each_release() {
        let mut game = Game::new();
        let root = game.root.join("KR_G1");
        (game.place.folder, game.place.data, game.place.kuro) = (root.clone(), root.clone(), true);
        let sign_in = |release: &str, who: &str, token: &str| {
            let folder = root.join(release);
            std::fs::create_dir_all(&folder).unwrap();
            let accounts = serde_json::json!([{ "cuid": who, "token": token }]);
            let cache = serde_json::json!({ "account_list": accounts, "last_login_cuid": who });
            std::fs::write(folder.join("KRSDKUserCache.json"), cache.to_string()).unwrap();
            let codes = serde_json::json!([{ "cuid": who, "oauthCode": token }]);
            std::fs::write(folder.join("KRSDKUserLauncherCache.json"), codes.to_string()).unwrap();
        };
        let holds = |release: &str, token: &str| {
            let text = std::fs::read_to_string(root.join(release).join("KRSDKUserCache.json")).unwrap_or_default();
            text.contains(token)
        };
        assert!(!game.does(Change::Look).signed_in);
        sign_in("A1730", "111111111", "main old");
        sign_in("A1834", "111111111", "main new");
        std::fs::write(root.join("KDData-data.db"), "kept").unwrap();
        std::fs::write(root.join("A1834").join("other.json"), "kept").unwrap();
        let saved = game.does(Change::Save("Main".into()));
        assert_eq!((saved.signed_in, saved.accounts[0].player.as_deref()), (true, None), "Kuro's own id isn't shown");

        assert!(!game.does(Change::Another).signed_in);
        assert!(!root.join("A1730").join("KRSDKUserCache.json").exists() && !holds("A1834", "main"));
        sign_in("A1834", "222222222", "alt 1");
        assert!(game.does(Change::Look).current.is_none(), "someone new isn't taken for a saved account");
        game.does(Change::Save("Alt".into()));
        game.does(Change::Switch(game.named("Main")));
        assert!(holds("A1730", "main old") && holds("A1834", "main new"), "each release has its own sign-in back");
        sign_in("A1834", "111111111", "main newer");
        game.does(Change::Switch(game.named("Alt")));
        assert!(holds("A1834", "alt 1") && !root.join("A1730").join("KRSDKUserCache.json").exists());
        game.does(Change::Switch(game.named("Main")));
        assert!(holds("A1834", "main newer"), "a renewed sign-in is kept");
        assert_eq!(kuro_notes::last_account(&root).as_deref(), Some("111111111"));
        assert_eq!(kuro_notes::sign_in_folders(&root).last(), Some(&root.join("A1834")), "the last used stays last");

        sign_in("A1834", "", "");
        assert!(!game.does(Change::Look).signed_in, "signed out inside the game");
        sign_in("A1834", "111111111", "main again");
        assert_eq!(game.does(Change::Look).current, Some(game.named("Main")));
        for kept in [root.join("KDData-data.db"), root.join("A1834").join("other.json")] {
            assert_eq!(std::fs::read_to_string(kept).unwrap(), "kept");
        }
    }

    #[test]
    fn a_kuro_switch_that_fails_puts_every_file_back() {
        let mut game = Game::new();
        let root = game.root.join("KR_G1");
        (game.place.folder, game.place.data, game.place.kuro) = (root.clone(), root.clone(), true);
        let file = root.join("A1").join("KRSDKUserLauncherCache.json");
        std::fs::create_dir_all(root.join("A1")).unwrap();
        std::fs::write(&file, "main").unwrap();
        std::fs::write(root.join("A2"), "a file where a folder should go").unwrap();
        let named = |release: &str| (format!("{release}/KRSDKUserLauncherCache.json"), BASE64.encode("alt"));
        let blocked = SignIn { files: vec![named("A1"), named("A2")], values: Vec::new() };
        assert!(replace(&game.place, &blocked).is_err());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "main");
        let outside = SignIn { files: vec![named("A1"), named("../A3")], values: Vec::new() };
        assert!(replace(&game.place, &outside).is_err() && !game.root.join("A3").exists());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "main");
    }

    #[test]
    fn every_game_with_a_sign_in_place_has_one_on_this_pc() {
        let kept = PathBuf::from("kept");
        let found = |id: &str| {
            let profile = game_profiles::known_profile(id).unwrap();
            profile.sign_in.map(|sign_in| place(profile, sign_in, Path::new("C:/Game"), kept.clone()).unwrap())
        };
        assert!(found("wuwa").unwrap().folder.ends_with("KR_G153"));
        assert!(found("pgr").unwrap().folder.ends_with("KR_G143"));
        let endfield = found("endfield").unwrap();
        assert!(endfield.folder.parent() == Some(endfield.data.as_path()) && endfield.registry.is_some());
        assert!(found("genshin").unwrap().folder.ends_with("GenshinImpact_Data/SDKCaches/HoYoPass"));
        for id in ["genshin-cn", "hi3-jp", "petitplanet"] {
            assert!(found(id).is_some(), "{id}");
        }
        for id in ["wuwa-cn", "pgr-cn", "endfield-cn", "nte", "re1999"] {
            assert!(found(id).is_none(), "{id}");
        }
    }
}
