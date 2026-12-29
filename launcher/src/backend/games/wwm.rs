// ------------ Where Winds Meet ------------
// NetEase's server keeps the game in small server packs. An install sorts their files into numbered packs beside an
// SQLite index the game reads. Plans, fetches and indexes them, and offers the packs a player can leave out.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use base64::Engine;
use futures_util::future::BoxFuture;
use futures_util::{StreamExt, TryStreamExt};
use parking_lot::Mutex;
use peebify_transfer::fsx::Murmur;
use peebify_transfer::Sealed;
use serde_json::{json, Value};

use crate::backend::downloads::engine::{JobCore, JobKind};
use crate::backend::downloads::install::{merge_parts, ContentPack, ContentPacks, Preview};
use crate::backend::downloads::manifest::{
    Before, Chunk, Cut, Cx, Entry, Hash, Leftover, Leftovers, Manifest, OfficialLauncher, Policy, Publisher, Solid,
    Source, Store,
};
use crate::backend::downloads::validator::{Record, Triage};
use crate::backend::library::game_profiles::{self, required_endpoint, Endpoint, GameProfile};
use crate::backend::library::steam;
use crate::backend::system::fs_util::{md5_hex, write_atomic};
use crate::backend::system::host::{self, App};
use crate::backend::system::sqlite::{self, Connection};
use crate::backend::system::{fs_util, http};
use crate::views::text::{self, t};

const PATCH_DIR: &str = "LocalData/Patch";
const INDEX: &str = "LocalData/Patch/Patch.mpkdb";
const CONFIG: &str = "LocalData/patch_conf.json";
const FEED_FILE: &str = "patchmd5_global_publish_win64_formal_o_usual.txt";
const TAGS_FILE: &str = "file_tag_filelist.txt";
pub(in crate::backend) const STAGING: &str = ".peebify-wwm";
const PROGRAM: &str = "LocalData/Patch/BinPatch/Engine";
const PROGRAM_NAME: &str = "BinPatch/Engine/";

const GAME: &str = "pkg";
const TEXT: &str = "en";
const VOICE: &str = "English";
const INTERNAL: [&str; 4] = ["hexd", "legacy", "patch", "world"];
const DEVICE_TAG: u64 = 2;

// ------------ Feed ------------
// The feed names the build and its list of parts, and that list names each part's own file list. Every list but the
// feed is text in NetEase's own wrapping: base64 over a repeating key over zlib, holding JSON or MessagePack.

const WRAP_KEY: &[u8] = b"netease_hex_xor_encrypt_key";
const MAX_LIST_BYTES: u64 = 1 << 30;

// Mixes bytes with NetEase's repeating key, which both wraps and unwraps them.
fn keyed(bytes: &mut [u8]) {
    bytes.iter_mut().zip(WRAP_KEY.iter().cycle()).for_each(|(byte, key)| *byte ^= key);
}

// Unwraps one of NetEase's text files, giving back a file that is not wrapped as it is.
fn unwrapped(text: &[u8]) -> Result<Vec<u8>, String> {
    let text = text.trim_ascii();
    let Some(body) = text.strip_prefix(b"HEXB_").or_else(|| text.strip_prefix(b"HEX_")) else {
        return Ok(text.to_vec());
    };
    let mut packed = base64::engine::general_purpose::STANDARD.decode(body).map_err(|e| format!("bad base64: {e}"))?;
    keyed(&mut packed);
    let mut plain = Vec::new();
    let read = flate2::read::ZlibDecoder::new(&packed[..]).take(MAX_LIST_BYTES).read_to_end(&mut plain);
    read.map_err(|e| format!("bad zlib: {e}"))?;
    Ok(plain)
}

// Wraps JSON the way NetEase's launcher writes it.
fn wrapped(json: &[u8]) -> Vec<u8> {
    let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    let mut packed = encoder.write_all(json).and_then(|()| encoder.finish()).unwrap_or_default();
    keyed(&mut packed);
    format!("HEX_{}", base64::engine::general_purpose::STANDARD.encode(packed)).into_bytes()
}

// Unwraps a file and reads the JSON in it.
fn wrapped_json(text: &[u8], name: &str) -> Result<Value, String> {
    let plain = unwrapped(text).map_err(|e| format!("{name} could not be read: {e}"))?;
    serde_json::from_slice(&plain).map_err(|e| format!("{name} is not valid JSON: {e}"))
}

#[derive(Clone, Debug, Default, PartialEq)]
struct ListFile {
    name: String,
    md5: String,
}

impl ListFile {
    // Reads a list file's name and checksum, refusing a name that is not a plain file name.
    fn read(name: &str, md5: &Value) -> Result<Self, String> {
        let md5 = md5.as_str().filter(|md5| md5.len() == 32).ok_or_else(|| format!("{name} has no checksum"))?;
        if !plain_name(name) {
            return Err(format!("bad name {name}"));
        }
        Ok(Self { name: name.to_string(), md5: md5.to_lowercase() })
    }

    // Tells whether the bytes are this list.
    fn is(&self, bytes: &[u8]) -> bool {
        md5_hex(bytes) == self.md5
    }
}

// Tells whether a name from the feed is safe as one part of a link and as a file name.
fn plain_name(name: &str) -> bool {
    let plain = |c: u8| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.');
    !name.is_empty() && name.len() <= 120 && !name.starts_with('.') && name.bytes().all(plain)
}

#[derive(Clone, Debug, PartialEq)]
struct Feed {
    version: String,
    stamp: String,
    folder: String,
    mapped: String,
    parts: ListFile,
}

impl Feed {
    // Reads the feed, wrapped or not, failing when it names no build.
    fn read(text: &[u8]) -> Result<Self, String> {
        let feed = wrapped_json(text, "The version feed")?;
        let named = |key: &str| {
            let value = feed[key].as_str().unwrap_or("").trim();
            plain_name(value).then(|| value.to_string()).ok_or_else(|| format!("The version feed has no usable {key}."))
        };
        Ok(Self {
            version: named("patch_version")?,
            stamp: named("patchmd5")?,
            folder: named("version")?,
            mapped: named("mapping_version")?,
            parts: ListFile::read(feed["patchlist"]["name"].as_str().unwrap_or(""), &feed["patchlist"]["md5"])?,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    Pack,
    Text,
    Voice,
}

#[derive(Clone, Debug, PartialEq)]
struct Part {
    tag: String,
    kind: Kind,
    size: u64,
    list: ListFile,
    items: Option<ListFile>,
}

#[derive(Clone, Debug, Default, PartialEq)]
struct Parts {
    parts: Vec<Part>,
    tags: Option<ListFile>,
}

impl Parts {
    // Reads the list of parts: the game, its packs, and each text and voice language.
    fn read(text: &[u8]) -> Result<Self, String> {
        let lists = wrapped_json(text, "The part list")?;
        let mut parts = Vec::new();
        let mut take = |level: &Value, kind: Kind| {
            for (tag, files) in level.as_object().into_iter().flatten() {
                let name = format!("patchlist_mid_{tag}.txt");
                let Some(list) = files.get(&name) else { continue };
                let items = format!("patchlist_subitems_mid_{tag}.txt");
                parts.push(Part {
                    tag: tag.clone(),
                    kind,
                    size: list["patch_size"].as_f64().unwrap_or(0.0) as u64,
                    list: ListFile::read(&name, &list["md5"])?,
                    items: files.get(&items).map(|file| ListFile::read(&items, &file["md5"])).transpose()?,
                });
            }
            Ok::<_, String>(())
        };
        take(&lists["mid"], Kind::Pack)?;
        for (group, kind) in [("Languages", Kind::Text), ("Sounds", Kind::Voice)] {
            for language in lists[group].as_object().into_iter().flatten().map(|(_, language)| language) {
                take(&language["mid"], kind)?;
            }
        }
        if !parts.iter().any(|part| part.tag == GAME) {
            return Err("The part list does not list the game itself.".to_string());
        }
        let tags = &lists["file_tag_filelist"];
        let tags = tags[0].as_str().map(|name| ListFile::read(name, &tags[2])).transpose()?;
        Ok(Self { parts, tags })
    }

    // Returns a part by its tag.
    fn get(&self, tag: &str) -> Option<&Part> {
        self.parts.iter().find(|part| part.tag == tag)
    }

    // Returns the game and its packs, without the text and voice languages.
    fn packs(&self) -> impl Iterator<Item = &Part> {
        self.parts.iter().filter(|part| part.kind == Kind::Pack)
    }

    // Returns the packs a player can leave out, in the feed's order.
    fn optional(&self) -> impl Iterator<Item = &Part> {
        self.packs().filter(|part| part.tag != GAME && !INTERNAL.contains(&part.tag.as_str()))
    }
}

// Downloads a file of the feed, trying up to three times.
async fn fetch(url: &str) -> Result<Vec<u8>, String> {
    http::with_retry(|| http::get_bytes(url), 3, 1000, "Where Winds Meet list").await.map(|bytes| bytes.to_vec())
}

// Downloads a list and checks it, failing when it is not the one the feed names.
async fn fetch_list(url: &str, file: &ListFile) -> Result<Vec<u8>, String> {
    let bytes = fetch(url).await?;
    file.is(&bytes).then_some(bytes).ok_or_else(|| format!("{} did not match its checksum.", file.name))
}

// Fetches the version feed, as sent and as read.
async fn fetch_feed(profile: &GameProfile) -> Result<(Vec<u8>, Feed), String> {
    let raw = fetch(&required_endpoint(profile, Endpoint::WwmFeedUrl)?).await?;
    let feed = Feed::read(&raw)?;
    Ok((raw, feed))
}

// Returns the address of the build's file server without a trailing slash.
fn file_server(profile: &GameProfile) -> Result<String, String> {
    Ok(required_endpoint(profile, Endpoint::WwmFilesUrl)?.trim_end_matches('/').to_string())
}

// Fetches the feed's list of parts, as sent and as read.
async fn fetch_parts(profile: &GameProfile, feed: &Feed) -> Result<(Vec<u8>, Parts), String> {
    let url = format!("{}/{}/{}", file_server(profile)?, feed.folder, feed.parts.name);
    let raw = fetch_list(&url, &feed.parts).await?;
    let parts = Parts::read(&raw)?;
    Ok((raw, parts))
}

// ------------ File Lists ------------
// A part's list gives each server pack its size and checksum, and each file its size, checksum and place in one. A file
// named by a number goes into the install's own packs, one named by a path stays a file of its own.

struct Pull<'a> {
    rest: &'a [u8],
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Item<'a> {
    Number(u64),
    Text(&'a [u8]),
    List(usize),
    Map(usize),
    Other,
}

impl<'a> Pull<'a> {
    // Takes the next bytes, failing at the end of the list.
    fn take(&mut self, count: usize) -> Result<&'a [u8], String> {
        let (taken, rest) = self.rest.split_at_checked(count).ok_or("a file list ends too early")?;
        self.rest = rest;
        Ok(taken)
    }

    // Reads a big-endian number of up to eight bytes.
    fn number(&mut self, bytes: usize) -> Result<u64, String> {
        Ok(self.take(bytes)?.iter().fold(0, |value, byte| value << 8 | u64::from(*byte)))
    }

    // Reads the next MessagePack item, a negative number as its two's complement.
    fn next(&mut self) -> Result<Item<'a>, String> {
        let kind = self.take(1)?[0];
        Ok(match kind {
            0x00..=0x7f => Item::Number(u64::from(kind)),
            0x80..=0x8f => Item::Map(usize::from(kind & 15)),
            0x90..=0x9f => Item::List(usize::from(kind & 15)),
            0xa0..=0xbf => Item::Text(self.take(usize::from(kind & 31))?),
            0xe0..=0xff => Item::Number(i64::from(kind as i8) as u64),
            0xc4 | 0xd9 => self.text(1)?,
            0xc5 | 0xda => self.text(2)?,
            0xc6 | 0xdb => self.text(4)?,
            0xcc..=0xcf => Item::Number(self.number(1 << (kind - 0xcc))?),
            0xd0 => Item::Number(i64::from(self.number(1)? as i8) as u64),
            0xd1 => Item::Number(i64::from(self.number(2)? as i16) as u64),
            0xd2 => Item::Number(i64::from(self.number(4)? as i32) as u64),
            0xd3 => Item::Number(self.number(8)?),
            0xdc => Item::List(self.number(2)? as usize),
            0xdd => Item::List(self.number(4)? as usize),
            0xde => Item::Map(self.number(2)? as usize),
            0xdf => Item::Map(self.number(4)? as usize),
            0xc0 | 0xc2 | 0xc3 => Item::Other,
            0xca => self.take(4).map(|_| Item::Other)?,
            0xcb => self.take(8).map(|_| Item::Other)?,
            _ => return Err(format!("a file list holds an unknown item {kind:#x}")),
        })
    }

    // Reads a text whose length takes the given number of bytes.
    fn text(&mut self, length: usize) -> Result<Item<'a>, String> {
        let length = self.number(length)? as usize;
        self.take(length).map(Item::Text)
    }

    // Steps over the rest of an item and everything inside it.
    fn skip(&mut self, item: Item<'a>) -> Result<(), String> {
        let mut left = match item {
            Item::List(count) => count,
            Item::Map(count) => count * 2,
            _ => 0,
        };
        while left > 0 {
            left -= 1;
            left += match self.next()? {
                Item::List(count) => count,
                Item::Map(count) => count * 2,
                _ => 0,
            };
        }
        Ok(())
    }

    // Reads the head of a map, giving how many pairs follow.
    fn map(&mut self) -> Result<usize, String> {
        match self.next()? {
            Item::Map(count) => Ok(count),
            other => Err(format!("a file list holds {other:?} where a map belongs")),
        }
    }

    // Reads the head of a list, giving how many items follow.
    fn list(&mut self) -> Result<usize, String> {
        match self.next()? {
            Item::List(count) => Ok(count),
            other => Err(format!("a file list holds {other:?} where a list belongs")),
        }
    }

    // Reads an item that must be a number.
    fn whole(&mut self) -> Result<u64, String> {
        match self.next()? {
            Item::Number(value) => Ok(value),
            other => Err(format!("a file list holds {other:?} where a number belongs")),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Pak {
    size: u64,
    hash: u64,
    common: bool,
    own: bool,
}

#[derive(Clone, Debug, PartialEq)]
enum From {
    Pak(u32, u64),
    Paks(Box<[u32]>),
    Alone { common: bool, own: bool },
}

#[derive(Clone, Debug, PartialEq)]
struct File {
    size: u64,
    hash: u64,
    part: u8,
    from: From,
}

#[derive(Default)]
struct Files {
    packed: HashMap<i64, File>,
    loose: BTreeMap<String, File>,
    paks: HashMap<u32, Pak>,
}

// Reads the server packs of one level of a part's list.
fn read_paks(pull: &mut Pull<'_>, common: bool, paks: &mut HashMap<u32, Pak>) -> Result<(), String> {
    for _ in 0..pull.map()? {
        let id = u32::try_from(pull.whole()?).map_err(|_| "a server pack has too large a number")?;
        let fields = pull.list()?;
        if fields < 2 {
            return Err(format!("server pack {id} has no checksum"));
        }
        let (size, hash) = (pull.whole()?, pull.whole()?);
        pull.skip(Item::List(fields - 2))?;
        paks.insert(id, Pak { size, hash, common, own: false });
    }
    Ok(())
}

// Reads where a file comes from, the last field of its entry.
fn read_from(pull: &mut Pull<'_>, common: bool) -> Result<From, String> {
    let count = match pull.next()? {
        Item::List(count) => count,
        other => return pull.skip(other).map(|()| From::Alone { common, own: true }),
    };
    let mut places = Vec::with_capacity(count / 2);
    for _ in 0..count / 2 {
        let id = u32::try_from(pull.whole()?).map_err(|_| "a server pack has too large a number")?;
        places.push((id, pull.whole()? as i64));
    }
    pull.skip(Item::List(count % 2))?;
    Ok(match places[..] {
        [] => From::Alone { common, own: true },
        [(id, at)] if at >= 0 => From::Pak(id, at as u64),
        _ if places.iter().all(|(_, at)| *at < 0) => From::Paks(places.into_iter().map(|(id, _)| id).collect()),
        _ => return Err("a file is joined from parts of server packs".to_string()),
    })
}

impl Files {
    // Adds a part's list. A file an earlier part has as well stays with that part, a changed one takes the later one's.
    fn add(&mut self, list: &[u8], part: u8) -> Result<(), String> {
        let mut pull = Pull { rest: list };
        for _ in 0..pull.map()? {
            let level = pull.next()?;
            let common = level == Item::Text(b"common");
            if !common && level != Item::Text(b"mid") {
                let value = pull.next()?;
                pull.skip(value)?;
                continue;
            }
            let mut own: HashSet<&[u8]> = HashSet::new();
            let mut names = Vec::new();
            for _ in 0..pull.map()? {
                match pull.next()? {
                    Item::Text(b"pak_filelist") => read_paks(&mut pull, common, &mut self.paks)?,
                    Item::Text(b"filelist") => names = self.read_files(&mut pull, common, part)?,
                    Item::Text(b"mapping_ignorelist") => {
                        for _ in 0..pull.list()? {
                            match pull.next()? {
                                Item::Text(name) => own.insert(name),
                                other => pull.skip(other).map(|()| false)?,
                            };
                        }
                    }
                    _ => {
                        let value = pull.next()?;
                        pull.skip(value)?;
                    }
                }
            }
            for name in &own {
                let number = name.strip_prefix(b"pak").and_then(|id| std::str::from_utf8(id).ok()?.parse().ok());
                if let Some(pak) = number.and_then(|id: u32| self.paks.get_mut(&id)) {
                    pak.own = true;
                }
            }
            for name in names {
                let listed = own.contains(name.as_bytes());
                if let Some(File { from: From::Alone { own, .. }, .. }) = self.loose.get_mut(&name) {
                    *own = listed;
                }
            }
        }
        Ok(())
    }

    // Reads the files of one level of a part's list and returns the paths among them.
    fn read_files(&mut self, pull: &mut Pull<'_>, common: bool, part: u8) -> Result<Vec<String>, String> {
        let mut names = Vec::new();
        let count = pull.map()?;
        self.packed.reserve(count.min(pull.rest.len() / 16));
        for _ in 0..count {
            let key = pull.next()?;
            let fields = pull.list()?;
            if fields < 2 {
                return Err("a file has no checksum".to_string());
            }
            let (size, hash) = (pull.whole()?, pull.whole()?);
            let from = match fields {
                2 => From::Alone { common, own: true },
                _ => read_from(pull, common)?,
            };
            pull.skip(Item::List(fields.saturating_sub(3)))?;
            let file = File { size, hash, part, from };
            match key {
                Item::Number(key) => {
                    let same = |held: &File| (held.size, held.hash) == (size, hash);
                    if !self.packed.get(&(key as i64)).is_some_and(same) {
                        self.packed.insert(key as i64, file);
                    }
                }
                Item::Text(name) => {
                    let name = std::str::from_utf8(name).map_err(|_| "a file has a name that is not text")?;
                    let name = fs_util::listed_path(name).ok_or_else(|| format!("bad file name {name}"))?;
                    if !self.loose.get(&name).is_some_and(|held| (held.size, held.hash) == (size, hash)) {
                        self.loose.insert(name.clone(), file);
                    }
                    names.push(name);
                }
                other => return Err(format!("a file is named by {other:?}")),
            }
        }
        Ok(names)
    }

    // Checks that every file's server packs are listed and hold it.
    fn check(&self) -> Result<(), String> {
        let named = self.loose.iter().map(|(name, file)| (name.clone(), file));
        for (name, file) in self.packed.iter().map(|(key, file)| (key.to_string(), file)).chain(named) {
            let held = |id: &u32| self.paks.get(id).map(|pak| pak.size);
            let whole = match &file.from {
                From::Pak(id, at) => {
                    held(id).is_some_and(|size| at.checked_add(file.size).is_some_and(|end| end <= size))
                }
                From::Paks(ids) => ids.iter().map(held).sum::<Option<u64>>() == Some(file.size),
                From::Alone { .. } => name.parse::<i64>().is_err(),
            };
            if !whole {
                return Err(format!("The file list does not say where {name} comes from."));
            }
        }
        Ok(())
    }
}

// ------------ Chosen Packs ------------
// The game's own settings file says which packs, text and voices an install holds. An update follows the player's
// choice in Peebify, but leaves alone a pack the player added inside the game.

#[derive(Clone, Debug, Default, PartialEq)]
struct Held {
    packs: Vec<String>,
    texts: Vec<String>,
    voices: Vec<String>,
}

// Reads what an install holds from the game's settings file, or nothing when there is no usable one.
fn held_in(root: &Path) -> Option<Held> {
    let config: Value = serde_json::from_slice(&std::fs::read(root.join(CONFIG)).ok()?).ok()?;
    let texts = |key: &str| -> Vec<String> {
        config[key].as_array().into_iter().flatten().filter_map(|tag| tag.as_str().map(str::to_string)).collect()
    };
    let held = Held { packs: texts("pkg_name_list"), texts: texts("lang_types"), voices: texts("sound_types") };
    held.packs.iter().any(|tag| tag == GAME).then_some(held)
}

#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
struct Choice {
    wanted: Vec<String>,
    dropped: Vec<String>,
}

// Works out which parts an install should hold, the game first, and which it gives up.
fn choose(parts: &Parts, held: Option<&Held>, groups: &[String], picked: Option<&[String]>) -> Choice {
    let spoken = |found: fn(&Held) -> &Vec<String>, usual: &str| match held.map(found) {
        Some(found) if !found.is_empty() => found.clone(),
        _ => vec![usual.to_string()],
    };
    let mut wanted = vec![GAME.to_string()];
    wanted.extend(spoken(|held| &held.texts, TEXT).iter().map(|text| format!("pkg_{text}")));
    wanted.extend(spoken(|held| &held.voices, VOICE).iter().map(|voice| format!("pkg_{voice}")));
    wanted.retain(|tag| parts.get(tag).is_some());
    let mut dropped = Vec::new();
    for tag in parts.optional().map(|part| &part.tag) {
        let installed = held.is_some_and(|held| held.packs.contains(tag));
        let keep = match picked {
            Some(picked) => picked.contains(tag) || installed && !groups.is_empty() && !groups.contains(tag),
            None => held.is_none() || installed,
        };
        match keep {
            true => wanted.push(tag.clone()),
            false if installed || groups.contains(tag) => dropped.push(tag.clone()),
            false => {}
        }
    }
    Choice { wanted, dropped }
}

// ------------ Install Index ------------
// The index gives each packed file its size, checksum, pack number and place. It is a WAL SQLite file whose tables and
// their exact SQL are the game's. Rows named by text belong to the game's own patcher and are never touched.

const SCHEMA: [&str; 4] = [
    "CREATE TABLE meta (\n\t\tkey BLOB PRIMARY KEY,\n\t\tval BLOB NOT NULL)",
    "CREATE TABLE info0 (\n\t\tv0 INT PRIMARY KEY,\n\t\tv1 INT NOT NULL,\n\t\tv2 INT NOT NULL,\
     \n\t\tv3 INT NOT NULL,\n\t\tv4 BOOL NOT NULL,\n\t\tv5 BOOL NOT NULL,\n\t\tv6 INT NOT NULL)",
    "CREATE TABLE pak (\n\t  v0 INT NOT NULL,\n\t  v1 INT NOT NULL,\n\t  v2 INT NOT NULL,\
     \n\t  v3 INT NOT NULL,\n\t  PRIMARY KEY (v0, v1))",
    "CREATE TABLE info1 (\n\t\tv0 INT PRIMARY KEY,\n\t\tv1 INT NOT NULL,\n\t\tv2 INT NOT NULL,\
     \n\t\tv3 INT NOT NULL,\n\t\tv4 BOOL NOT NULL,\n\t\tv5 INT NOT NULL,\n\t\tv6 INT NOT NULL)",
];
const SERVER_PACKS: u32 = 1000;

#[derive(Clone, Copy, Debug, PartialEq)]
struct Row {
    size: u64,
    hash: u64,
    pack: u32,
    at: u64,
}

#[derive(Default)]
struct Index {
    rows: HashMap<i64, Row>,
    patcher: HashSet<u32>,
}

// Rewords an index error for the player.
fn unreadable(e: sqlite::Error) -> String {
    format!("The game's file index could not be read ({e}). Run a full repair.")
}

// Reads the index of an install, or nothing when it has none.
fn read_index(path: &Path) -> Result<Option<Index>, sqlite::Error> {
    if !path.is_file() {
        return Ok(None);
    }
    let conn = Connection::open_read_write(path)?;
    let count = conn.query_row("SELECT count(*) FROM info0", &[], |row| row.get::<i64>(0))?;
    let mut index = Index { rows: HashMap::with_capacity(count.max(0) as usize), patcher: HashSet::new() };
    conn.rows("SELECT v0, v1, v2, v3, v6 FROM info0 WHERE v5 = 0", &[], |row| {
        let number = |column| row.get::<i64>(column);
        let (size, hash) = (number(1)? as u64, number(3)? as u64);
        let place = Row { size, hash, pack: number(2)? as u32, at: number(4)? as u64 };
        index.rows.insert(number(0)?, place);
        Ok(())
    })?;
    let patcher = conn.rows("SELECT DISTINCT v2 FROM info0 WHERE v5 <> 0", &[], |row| row.get::<i64>(0))?;
    index.patcher = patcher.into_iter().map(|pack| pack as u32).collect();
    Ok(Some(index))
}

// Reads an install's index for a job, a repair starting over from an empty one when it is damaged.
fn index_for(root: &Path, repairing: bool) -> Result<Index, String> {
    match read_index(&root.join(INDEX)) {
        Ok(index) => Ok(index.unwrap_or_default()),
        Err(e) if repairing && matches!(e.code(), Some(sqlite::CORRUPT | sqlite::NOTADB)) => {
            log::warn!("wwm: the file index is damaged ({e}), so the game's packs are fetched again");
            Ok(Index::default())
        }
        Err(e) => Err(unreadable(e)),
    }
}

// Returns a pack's file name.
fn pack_name(pack: u32) -> String {
    format!("Patch{pack}.mpk")
}

// Lists the numbered packs on disk with their sizes, leaving out the server's own.
fn packs_on_disk(root: &Path) -> HashMap<u32, u64> {
    let entries = std::fs::read_dir(root.join(PATCH_DIR)).into_iter().flatten().flatten();
    let sized = entries.filter_map(|entry| {
        let name = entry.file_name();
        let pack = name.to_str()?.strip_prefix("Patch")?.strip_suffix(".mpk")?.parse::<u32>().ok()?;
        (pack < SERVER_PACKS && pack_name(pack) == name.to_str()?).then_some((pack, entry.metadata().ok()?.len()))
    });
    sized.collect()
}

// ------------ Base Package ------------
// The files the game starts from never change and exist only inside NetEase's setup program, as part of one LZMA
// stream. Some listed files are already in there, and the game reads those from it.

const BASE_STREAM: (u64, u64, &str) = (5_472_288, 397_938_878, "9032a86659519520b662a0ac3f236001");
const BASE_UNPACKED: (u8, u32, u64) = (0x5d, 1 << 25, 702_733_179);
const BASE_PACK: &str = "Resources.mpk";
const BASE_INDEX: &str = "Resources.mpkinfo";
const BASE_FILES: [(&str, u64, u64, &str); 2] = [
    (BASE_PACK, 109_593_742, 570_629_807, "8b2f787fe7e4e1624349b5753352cfb1"),
    (BASE_INDEX, 680_223_549, 14_864, "e4c04c12a352a655295c61f7b0feca98"),
];

// Lists the base package's files, or none when the install holds another build of it.
fn base_entries(root: &Path, setup: &str) -> Vec<Entry> {
    let size = |name: &str| std::fs::metadata(root.join(name)).ok().map(|meta| meta.len());
    let pack = size(BASE_PACK);
    if pack.is_some_and(|size| size != BASE_FILES[0].2) {
        return Vec::new();
    }
    let ((offset, bytes, md5), (props, dict, unpacked)) = (BASE_STREAM, BASE_UNPACKED);
    let hash = Hash::parse(md5);
    let stream = Arc::new(Solid { url: setup.into(), offset, size: bytes, hash, props, dict, unpacked });
    let listed = BASE_FILES.iter().map(|(name, at, size, md5)| {
        let share = if *name == BASE_PACK || pack.is_some() { bytes } else { 0 };
        let source = Source::Solid { stream: Arc::clone(&stream), at: *at, share };
        Entry { path: (*name).into(), size: *size, hash: Hash::parse(md5), source, live: false }
    });
    listed.collect()
}

// Reads the places of the files inside the base package, by name hash, empty when it cannot be read.
fn base_places(root: &Path) -> HashMap<i64, (u64, u64)> {
    let list = std::fs::read(root.join(BASE_INDEX)).unwrap_or_default();
    let number = |bytes: &[u8]| u64::from(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]));
    let Some((head, rows)) = list.split_at_checked(8).filter(|(head, _)| number(head) == 3) else {
        return HashMap::new();
    };
    let rows = rows.as_chunks::<20>().0.iter().take(number(&head[4..]) as usize);
    rows.map(|row| {
        let key = i64::from_le_bytes([row[0], row[1], row[2], row[3], row[4], row[5], row[6], row[7]]);
        (key, (number(&row[8..]), number(&row[12..])))
    })
    .collect()
}

// Returns which of the wanted files the base package already holds, by name hash and checked by content.
fn held_by_base<'a>(root: &Path, wanted: impl Iterator<Item = (i64, &'a File)>) -> HashSet<i64> {
    let places = base_places(root);
    let Some(mut pack) = std::fs::File::open(root.join(BASE_PACK)).ok().filter(|_| !places.is_empty()) else {
        return HashSet::new();
    };
    let mut same = |place: (u64, u64), file: &File| {
        let mut bytes = vec![0; place.1 as usize];
        let read = pack.seek(SeekFrom::Start(place.0)).and_then(|_| pack.read_exact(&mut bytes));
        read.is_ok() && Murmur::of(&bytes) == file.hash
    };
    let matches = |(key, file): &(i64, &File)| {
        places.get(key).is_some_and(|place| place.1 == file.size && same(*place, file))
    };
    wanted.filter(matches).map(|(key, _)| key).collect()
}

// ------------ Layout ------------
// Where new files go: into new packs, one part after another, with stretches of server packs kept in one piece. The
// layout is saved while a download runs, so one that goes on later, even to a newer build, keeps what it has.

const PACK_LIMIT: u64 = 1 << 30;

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
struct Run {
    pak: u32,
    hash: u64,
    from: u64,
    to: u64,
    pack: u32,
    at: u64,
}

#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
struct Layout {
    packs: BTreeMap<u32, u64>,
    runs: Vec<Run>,
}

struct Placer<'a> {
    files: &'a Files,
    layout: Layout,
    by_pak: HashMap<u32, Vec<usize>>,
    taken: HashSet<u32>,
    open: Option<(u8, u32)>,
}

impl<'a> Placer<'a> {
    // Starts from a saved layout, leaving out stretches of server packs that have changed since.
    fn new(files: &'a Files, mut layout: Layout, taken: HashSet<u32>) -> Self {
        layout.runs.retain(|run| files.paks.get(&run.pak).is_some_and(|pak| pak.hash == run.hash));
        let mut by_pak: HashMap<u32, Vec<usize>> = HashMap::new();
        for (index, run) in layout.runs.iter().enumerate() {
            by_pak.entry(run.pak).or_default().push(index);
        }
        Self { files, layout, by_pak, taken, open: None }
    }

    // Lists every place a stretch of a server pack already has in the layout.
    fn stretches(&self, pak: u32, from: u64, size: u64) -> impl Iterator<Item = (u32, u64)> + '_ {
        let runs = self.by_pak.get(&pak).into_iter().flatten().map(|index| &self.layout.runs[*index]);
        let inside = runs.filter(move |run| run.from <= from && from + size <= run.to);
        inside.map(move |run| (run.pack, run.at + from - run.from))
    }

    // Returns where a file already is in the layout.
    fn place(&self, file: &File) -> Option<(u32, u64)> {
        match &file.from {
            From::Pak(pak, at) => self.stretches(*pak, *at, file.size).next(),
            From::Paks(paks) => {
                let size = |pak: &u32| self.files.paks.get(pak).map_or(0, |pak| pak.size);
                let first = paks.first()?;
                self.stretches(*first, 0, size(first)).find(|(pack, start)| {
                    let mut at = *start;
                    paks.iter().all(|pak| {
                        let follows = self.stretches(*pak, 0, size(pak)).any(|place| place == (*pack, at));
                        at += size(pak);
                        follows
                    })
                })
            }
            From::Alone { .. } => None,
        }
    }

    // Returns the pack a part's files go to next, starting a new one for another part or a full pack.
    fn pack_for(&mut self, part: u8, size: u64) -> Result<u32, String> {
        if let Some((_, pack)) = self.open.filter(|(open, _)| *open == part) {
            let filled = self.layout.packs.get(&pack).copied().unwrap_or(0);
            if filled == 0 || filled + size <= PACK_LIMIT {
                return Ok(pack);
            }
        }
        let free = (1..SERVER_PACKS).find(|pack| !self.taken.contains(pack));
        let pack = free.ok_or("The game has no free pack number left. Uninstall it and install it again.")?;
        self.taken.insert(pack);
        self.layout.packs.insert(pack, 0);
        self.open = Some((part, pack));
        Ok(pack)
    }

    // Adds a stretch of a server pack to the end of a pack.
    fn append(&mut self, pak: u32, from: u64, to: u64, pack: u32) {
        let filled = self.layout.packs.entry(pack).or_default();
        let run = Run { pak, hash: self.files.paks.get(&pak).map_or(0, |pak| pak.hash), from, to, pack, at: *filled };
        *filled += to - from;
        self.by_pak.entry(pak).or_default().push(self.layout.runs.len());
        self.layout.runs.push(run);
    }

    // Makes room for a file that has no place yet, growing the last stretch when the file follows on from it.
    fn put(&mut self, file: &File) -> Result<(), String> {
        if self.place(file).is_some() {
            return Ok(());
        }
        let pack = self.pack_for(file.part, file.size)?;
        match &file.from {
            From::Pak(pak, at) => {
                let (at, end) = (*at, at + file.size);
                let last = self.layout.runs.last_mut();
                match last.filter(|run| run.pack == pack && run.pak == *pak && (run.from..=run.to).contains(&at)) {
                    Some(run) => {
                        *self.layout.packs.entry(pack).or_default() += end - run.to;
                        run.to = end;
                    }
                    None => self.append(*pak, at, end, pack),
                }
            }
            From::Paks(paks) => {
                for pak in paks {
                    let size = self.files.paks.get(pak).map_or(0, |pak| pak.size);
                    self.append(*pak, 0, size, pack);
                }
            }
            From::Alone { .. } => return Err("A packed file has no server pack.".to_string()),
        }
        Ok(())
    }
}

// Places the files, those an earlier run already laid out first, the rest part by part in server pack order.
fn lay_out(
    files: &Files,
    missing: Vec<i64>,
    saved: Layout,
    taken: HashSet<u32>,
) -> Result<(HashMap<i64, (u32, u64)>, Layout), String> {
    let mut placer = Placer::new(files, saved, taken);
    let mut wanted: Vec<(i64, &File)> = missing.iter().filter_map(|key| Some((*key, files.packed.get(key)?))).collect();
    wanted.sort_unstable_by_key(|(key, file)| match &file.from {
        From::Pak(pak, at) => (file.part, *pak, *at, *key),
        From::Paks(paks) => (file.part, paks.first().copied().unwrap_or(0), 0, *key),
        From::Alone { .. } => (file.part, 0, 0, *key),
    });
    for (_, file) in &wanted {
        placer.put(file)?;
    }
    // Only the finished layout decides a file's place, so planning again from the saved one gives the same answer.
    let placed = wanted.iter().filter_map(|(key, file)| Some((*key, placer.place(file)?))).collect();
    Ok((placed, placer.layout))
}

// ------------ Plan ------------
// Compares what an install should hold with its index. A file whose size and checksum the index already names stays
// where it is, the others are placed in new packs, and a pack left nearly empty is emptied so it can go.

const NEARLY_EMPTY: u64 = 4;

#[derive(Default)]
struct Plan {
    kept: HashMap<i64, Row>,
    placed: HashMap<i64, (u32, u64)>,
    stale: Vec<i64>,
    based: HashSet<i64>,
    layout: Layout,
    sizes: HashMap<u32, u64>,
}

// Plans an install from its index and what else the lists name, going on from a layout an unfinished run saved.
fn plan(root: &Path, files: &Files, others: &HashSet<i64>, index: &Index, saved: Layout) -> Result<Plan, String> {
    let sizes = packs_on_disk(root);
    let whole = |row: &Row| sizes.get(&row.pack).is_some_and(|size| row.at.saturating_add(row.size) <= *size);
    let mut plan = Plan::default();
    let mut live: HashMap<u32, (u64, bool)> = HashMap::new();
    for (key, row) in &index.rows {
        let wanted = files.packed.get(key);
        if wanted.is_some_and(|file| (file.size, file.hash) == (row.size, row.hash)) && whole(row) {
            plan.kept.insert(*key, *row);
            live.entry(row.pack).or_default().0 += row.size;
        } else if wanted.is_none() {
            match others.contains(key) {
                true => live.entry(row.pack).or_default().1 = true,
                false => plan.stale.push(*key),
            }
        }
    }
    let emptied: HashSet<u32> = live
        .iter()
        .filter(|(pack, (bytes, shared))| {
            let size = sizes.get(pack).copied().unwrap_or(0);
            !shared && !index.patcher.contains(pack) && **pack < SERVER_PACKS && bytes * NEARLY_EMPTY < size
        })
        .map(|(pack, _)| *pack)
        .collect();
    plan.kept.retain(|_, row| !emptied.contains(&row.pack));

    let unlisted = files.packed.iter().filter(|(key, _)| !index.rows.contains_key(key)).map(|(key, file)| (*key, file));
    plan.based = held_by_base(root, unlisted);
    let missing: Vec<i64> =
        files.packed.keys().filter(|key| !plan.kept.contains_key(key) && !plan.based.contains(key)).copied().collect();
    let taken = index.rows.values().map(|row| row.pack).chain(index.patcher.iter().copied());
    let taken = taken.chain(sizes.keys().copied()).chain(saved.packs.keys().copied()).collect();
    (plan.placed, plan.layout) = lay_out(files, missing, saved, taken)?;
    plan.sizes = sizes;
    Ok(plan)
}

struct Server {
    store: Arc<Store>,
    folder: String,
    mapped: String,
}

impl Server {
    // Describes the build's file server from its address and feed.
    fn new(address: &str, feed: &Feed) -> Self {
        let store = Arc::new(Store { prefix: address.into(), compressed: false, local: Vec::new() });
        Self { store, folder: feed.folder.clone(), mapped: feed.mapped.clone() }
    }

    // Returns the path of a file on the server, in the build's own folder or the one it shares with earlier builds.
    fn path(&self, name: &str, common: bool, own: bool) -> String {
        let (folder, level) = (if own { &self.folder } else { &self.mapped }, if common { "common" } else { "mid" });
        format!("{folder}/{level}/{name}")
    }

    // Lists the chunks that fill the given places, a whole server pack where all of it is wanted there in one piece.
    fn chunks(&self, files: &Files, wanted: impl Iterator<Item = (u64, File)>) -> Vec<Chunk> {
        let mut whole: BTreeSet<(u64, u32)> = BTreeSet::new();
        let mut pieces: Vec<(u32, i64, u64, u64, u64)> = Vec::new();
        for (at, file) in wanted {
            match file.from {
                From::Pak(pak, from) => pieces.push((pak, at as i64 - from as i64, from, file.size, file.hash)),
                From::Paks(paks) => {
                    let mut at = at;
                    for pak in paks {
                        whole.insert((at, pak));
                        at += files.paks.get(&pak).map_or(0, |pak| pak.size);
                    }
                }
                From::Alone { .. } => {}
            }
        }
        pieces.sort_unstable();
        pieces.dedup();
        let mut chunks = Vec::new();
        for group in pieces.chunk_by(|a, b| (a.0, a.1) == (b.0, b.1)) {
            let Some(pak) = files.paks.get(&group[0].0) else { continue };
            if group[0].1 >= 0 && group.iter().map(|piece| piece.3).sum::<u64>() == pak.size {
                whole.insert((group[0].1 as u64, group[0].0));
                continue;
            }
            let name: Box<str> = self.path(&format!("pak{}.txt", group[0].0), pak.common, pak.own).into();
            chunks.extend(group.iter().map(|(_, shift, from, size, hash)| Chunk {
                name: name.clone(),
                hash: Hash::Murmur(*hash),
                offset: (*shift + *from as i64) as u64,
                compressed_size: *size,
                size: *size,
                cut: Some(Cut { at: *from, of: pak.size }),
            }));
        }
        chunks.extend(whole.into_iter().filter_map(|(offset, id)| {
            let pak = files.paks.get(&id)?;
            Some(Chunk {
                name: self.path(&format!("pak{id}.txt"), pak.common, pak.own).into(),
                hash: Hash::Murmur(pak.hash),
                offset,
                compressed_size: pak.size,
                size: pak.size,
                cut: None,
            })
        }));
        chunks.sort_unstable_by_key(|chunk| chunk.offset);
        chunks
    }

    // Lists a file that stays a file of its own.
    fn loose(&self, files: &Files, path: String, name: &str, file: &File) -> Entry {
        let source = match file.from {
            From::Alone { common, own } => {
                Source::Url(format!("{}/{}", self.store.prefix, self.path(name, common, own)).into())
            }
            _ => {
                let chunks = self.chunks(files, std::iter::once((0, file.clone())));
                Source::Chunks { store: Arc::clone(&self.store), chunks: chunks.into() }
            }
        };
        Entry { path: path.into(), size: file.size, hash: Hash::Murmur(file.hash), source, live: false }
    }

    // Lists the packs, each named by what it holds. Chunks for the packs already in place are listed only on request.
    fn packs(&self, files: &Files, plan: &Plan, check: bool) -> Vec<Entry> {
        let mut held: BTreeMap<u32, Vec<(u64, i64)>> = BTreeMap::new();
        let kept = plan.kept.iter().map(|(key, row)| (row.pack, row.at, *key));
        for (pack, at, key) in kept.chain(plan.placed.iter().map(|(key, (pack, at))| (*pack, *at, *key))) {
            held.entry(pack).or_default().push((at, key));
        }
        let entry = |(pack, mut members): (u32, Vec<(u64, i64)>)| {
            members.sort_unstable();
            let mut named = Murmur::default();
            for (at, key) in &members {
                let file = files.packed.get(key);
                named.update(&key.to_le_bytes());
                named.update(&at.to_le_bytes());
                named.update(&file.map_or(0, |file| file.hash).to_le_bytes());
            }
            let placed = plan.layout.packs.get(&pack);
            let chunks = match placed.is_some() || check {
                true => {
                    let wanted = members.iter().filter_map(|(at, key)| Some((*at, files.packed.get(key)?.clone())));
                    self.chunks(files, wanted)
                }
                false => Vec::new(),
            };
            let size = placed.or(plan.sizes.get(&pack)).copied().unwrap_or(0);
            let source = Source::Chunks { store: Arc::clone(&self.store), chunks: chunks.into() };
            let path = format!("{PATCH_DIR}/{}", pack_name(pack));
            Entry { path: path.into(), size, hash: Hash::Murmur(named.finish()), source, live: false }
        };
        held.into_iter().map(entry).collect()
    }
}

// ------------ Build ------------
// Everything a job needs to know about the build: its feed and lists as sent, and the parts chosen. A job keeps them in
// the game's folder until the install is finished, so finishing needs no server and a stopped job goes on from them.

const STAGED_FEED: &str = "feed.txt";
const STAGED_PARTS: &str = "parts.txt";
const STAGED_CHOICE: &str = "choice.json";
const STAGED_LAYOUT: &str = "layout.json";
const LIST_FETCHES: usize = 6;

struct Build {
    raw_feed: Vec<u8>,
    raw_parts: Vec<u8>,
    feed: Feed,
    parts: Parts,
    choice: Choice,
    lists: BTreeMap<String, Vec<u8>>,
}

#[derive(Default)]
struct Others {
    packed: HashSet<i64>,
    loose: HashSet<String>,
    dropped: BTreeMap<String, u64>,
}

// Finds a list already on disk, kept by an unfinished job or by the install itself, by its checksum.
fn list_on_disk(root: &Path, file: &ListFile) -> Option<Vec<u8>> {
    let patch = root.join(PATCH_DIR);
    let kept = [root.join(STAGING).join(&file.name), patch.join(format!("sub_{}", file.name)), patch.join(&file.name)];
    kept.iter().filter_map(|path| std::fs::read(path).ok()).find(|bytes| file.is(bytes))
}

// Writes a file unless it already holds these bytes, making its folder first.
fn put_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if std::fs::read(path).is_ok_and(|held| held == bytes) {
        return Ok(());
    }
    if let Some(folder) = path.parent() {
        let failed = |e| fs_util::fmt_io(&format!("Could not create {}", folder.display()), &e);
        std::fs::create_dir_all(folder).map_err(failed)?;
    }
    write_atomic(path, bytes)
}

impl Build {
    // Lists the parts whose file lists an install keeps: all but the patcher's own and the languages not chosen.
    fn listed<'a>(parts: &'a Parts, choice: &'a Choice) -> impl Iterator<Item = &'a Part> {
        parts.parts.iter().filter(|part| match part.kind {
            Kind::Pack => part.tag != "patch",
            Kind::Text | Kind::Voice => choice.wanted.contains(&part.tag),
        })
    }

    // Lists the list files a build needs, each with whether it sits beside the part list rather than in a level.
    fn needed(parts: &Parts, choice: &Choice) -> Vec<(ListFile, bool)> {
        let lists = Self::listed(parts, choice).flat_map(|part| std::iter::once(&part.list).chain(&part.items));
        let lists = lists.map(|list| (list.clone(), false));
        lists.chain(parts.tags.iter().map(|tags| (tags.clone(), true))).collect()
    }

    // Collects a build's lists, reading those already on disk and fetching the others.
    async fn gather(cx: &Cx<'_>, picked: Option<&[String]>) -> Result<Self, String> {
        let (raw_feed, feed) = fetch_feed(cx.profile).await?;
        let (raw_parts, parts) = fetch_parts(cx.profile, &feed).await?;
        let (record, root) = (cx.install_record().await, cx.dir.to_path_buf());
        let choice = choose(&parts, held_in(&root).as_ref(), &record.groups, picked);
        let base = format!("{}/{}", file_server(cx.profile)?, feed.folder);
        let fetched = futures_util::stream::iter(Self::needed(&parts, &choice)).map(|(list, beside)| {
            let (root, base) = (root.clone(), &base);
            async move {
                let wanted = list.clone();
                let on_disk = host::spawn_blocking(move || list_on_disk(&root, &wanted)).await.ok().flatten();
                let bytes = match on_disk {
                    Some(bytes) => bytes,
                    None if beside => fetch_list(&format!("{base}/{}", list.name), &list).await?,
                    None => fetch_list(&format!("{base}/mid/{}", list.name), &list).await?,
                };
                Ok::<_, String>((list.name, bytes))
            }
        });
        let lists = fetched.buffer_unordered(LIST_FETCHES).try_collect().await?;
        Ok(Self { raw_feed, raw_parts, feed, parts, choice, lists })
    }

    // Keeps the build in the game's folder until its install is finished.
    fn stage(&self, root: &Path, layout: &Layout) -> Result<(), String> {
        let staging = root.join(STAGING);
        let json = |value: Result<Vec<u8>, serde_json::Error>| value.map_err(|e| e.to_string());
        put_file(&staging.join(STAGED_FEED), &self.raw_feed)?;
        put_file(&staging.join(STAGED_PARTS), &self.raw_parts)?;
        put_file(&staging.join(STAGED_CHOICE), &json(serde_json::to_vec(&self.choice))?)?;
        put_file(&staging.join(STAGED_LAYOUT), &json(serde_json::to_vec(layout))?)?;
        for (list, _) in Self::needed(&self.parts, &self.choice) {
            if list_on_disk(root, &list).is_none() {
                put_file(&staging.join(&list.name), self.lists.get(&list.name).map_or(&[], Vec::as_slice))?;
            }
        }
        Ok(())
    }

    // Reads back the build a job kept.
    fn staged(root: &Path) -> Result<Self, String> {
        let staging = root.join(STAGING);
        let read = |name: &str| std::fs::read(staging.join(name)).map_err(|e| format!("{name} is gone: {e}"));
        let (raw_feed, raw_parts) = (read(STAGED_FEED)?, read(STAGED_PARTS)?);
        let (feed, parts) = (Feed::read(&raw_feed)?, Parts::read(&raw_parts)?);
        let choice: Choice = serde_json::from_slice(&read(STAGED_CHOICE)?).map_err(|e| e.to_string())?;
        let needed = Self::needed(&parts, &choice).into_iter().map(|(list, _)| {
            let bytes = list_on_disk(root, &list).ok_or_else(|| format!("{} is gone.", list.name))?;
            Ok::<_, String>((list.name, bytes))
        });
        let lists = needed.collect::<Result<_, _>>()?;
        Ok(Self { raw_feed, raw_parts, feed, parts, choice, lists })
    }

    // Adds a part's list to the files.
    fn read_part(&self, tag: &str, order: usize, files: &mut Files) -> Result<(), String> {
        let list = &self.parts.get(tag).ok_or_else(|| format!("The part list has no {tag}."))?.list;
        let text = self.lists.get(&list.name).ok_or_else(|| format!("{} was not fetched.", list.name))?;
        let order = u8::try_from(order).map_err(|_| "The game has too many parts.")?;
        let read = unwrapped(text).and_then(|plain| files.add(&plain, order));
        read.map_err(|e| format!("{} could not be read: {e}", list.name))
    }

    // Lists the files an install of the chosen parts holds, leaving out those meant for other devices.
    fn files(&self) -> Result<Files, String> {
        let mut files = Files::default();
        for (order, tag) in self.choice.wanted.iter().enumerate() {
            self.read_part(tag, order, &mut files)?;
        }
        if let Some(text) = self.parts.tags.as_ref().and_then(|tags| self.lists.get(&tags.name)) {
            let tags = wrapped_json(text, TAGS_FILE)?;
            files.loose.retain(|name, _| tags[name.as_str()].as_u64().is_none_or(|tag| tag == DEVICE_TAG));
        }
        files.check()?;
        Ok(files)
    }

    // Names what the parts not chosen hold: files the game may have fetched by itself, and those a dropped pack leaves.
    fn others(&self, files: &Files) -> Result<Others, String> {
        let mut others = Others::default();
        let (mut rest, mut dropped) = (Files::default(), Files::default());
        for part in Self::listed(&self.parts, &self.choice).filter(|part| !self.choice.wanted.contains(&part.tag)) {
            let given_up = self.choice.dropped.contains(&part.tag);
            self.read_part(&part.tag, 0, if given_up { &mut dropped } else { &mut rest })?;
        }
        others.packed.extend(rest.packed.into_keys());
        others.loose.extend(rest.loose.into_keys());
        let gone = dropped.loose.into_iter().filter(|(name, _)| !files.loose.contains_key(name));
        let unused = gone.filter(|(name, _)| !others.loose.contains(name));
        others.dropped = unused.map(|(name, file)| (name, file.size)).collect();
        Ok(others)
    }

    // Lists the chosen parts of one kind, by the names the game's settings use.
    fn chosen(&self, kind: Kind) -> Vec<&str> {
        let parts = self.choice.wanted.iter().filter_map(|tag| self.parts.get(tag)).filter(|part| part.kind == kind);
        parts.map(|part| part.tag.strip_prefix("pkg_").unwrap_or(&part.tag)).collect()
    }
}

// Reads the layout an unfinished job saved, or an empty one.
fn saved_layout(root: &Path) -> Layout {
    let saved = std::fs::read(root.join(STAGING).join(STAGED_LAYOUT)).ok();
    saved.and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default()
}

#[derive(Default)]
struct Notes {
    keep: Vec<Box<str>>,
    gone: Vec<Leftover>,
}

// Builds a job's manifest from the build and what the install already holds, with the layout to save.
fn manifest_of(
    root: &Path,
    address: &str,
    setup: &str,
    build: &Build,
    repairing: bool,
) -> Result<(Manifest, Layout, Notes), String> {
    let files = build.files()?;
    let others = build.others(&files)?;
    let index = index_for(root, repairing)?;
    let plan = plan(root, &files, &others.packed, &index, saved_layout(root))?;
    log::info!(
        "wwm: {} of {} packed files are in place, {} go into {} new pack(s), {} are in the base package",
        plan.kept.len(),
        files.packed.len(),
        plan.placed.len(),
        plan.layout.packs.len(),
        plan.based.len()
    );
    let server = Server::new(address, &build.feed);
    let mut entries = base_entries(root, setup);
    entries.extend(server.packs(&files, &plan, repairing));
    for (name, file) in &files.loose {
        entries.push(server.loose(&files, format!("{PATCH_DIR}/{name}"), name, file));
        if let Some(inside) = name.strip_prefix(PROGRAM_NAME) {
            entries.push(server.loose(&files, format!("Engine/{inside}"), name, file));
        }
    }
    let live = index.rows.values().map(|row| row.pack).chain(index.patcher).chain(plan.layout.packs.keys().copied());
    let live: BTreeSet<u32> = live.collect();
    let notes = Notes {
        keep: live.into_iter().map(|pack| format!("{PATCH_DIR}/{}", pack_name(pack)).into()).collect(),
        gone: others.dropped.iter().map(|(name, size)| Leftover::sized(format!("{PATCH_DIR}/{name}"), *size)).collect(),
    };
    let manifest = Manifest {
        version: build.feed.version.clone(),
        entries,
        mirrors: vec![address.to_string()],
        groups: build.choice.wanted.clone(),
        ..Manifest::default()
    };
    Ok((manifest, plan.layout, notes))
}

// ------------ Finishing ------------
// Once every file is whole the index is brought up to date in one transaction, then the launcher's own state files are
// written the way the game expects them, and only then do packs the index no longer names go.

const PIECE: usize = 2 << 20;
const STARTUP_FILES: [i64; 3] = [-8_183_511_597_370_546_937, 8_424_260_491_033_994_503, 5_993_303_422_183_827_716];

// Copies the game's programs from its patch folder to where they run, only those that differ.
fn ready_program(root: &Path) -> Result<(), String> {
    let (from, to) = (root.join(PROGRAM), root.join("Engine"));
    if !from.is_dir() {
        return Ok(());
    }
    let mut copied = 0;
    for (source, size) in fs_util::list_files(&from) {
        let Ok(rel) = source.strip_prefix(&from) else { continue };
        let target = to.join(rel);
        let failed = |e: &std::io::Error| fs_util::fmt_io(&format!("Could not write {}", target.display()), e);
        let modified = std::fs::metadata(&source).and_then(|meta| meta.modified()).map_err(|e| failed(&e))?;
        let there = std::fs::metadata(&target).ok().filter(|meta| meta.len() == size);
        if there.as_ref().and_then(|meta| meta.modified().ok()) == Some(modified) {
            continue;
        }
        if there.is_none() || !same_bytes(&source, &target) {
            if let Some(folder) = target.parent() {
                std::fs::create_dir_all(folder).map_err(|e| failed(&e))?;
            }
            fs_util::ready_for_write(&target);
            std::fs::copy(&source, &target).map_err(|e| failed(&e))?;
            copied += 1;
        }
        let opened = std::fs::OpenOptions::new().write(true).open(&target);
        opened.and_then(|file| file.set_modified(modified)).map_err(|e| failed(&e))?;
    }
    if copied > 0 {
        log::info!("wwm: copied {copied} program file(s) to where the game runs them");
    }
    Ok(())
}

// Tells whether two files of the same size hold the same bytes.
fn same_bytes(one: &Path, other: &Path) -> bool {
    let sum = |path: &Path| fs_util::checksum_file(path, fs_util::MURMUR_PREFIX, &mut || false, &mut |_| {}).ok();
    sum(one).is_some_and(|one| sum(other) == Some(one))
}

// Lists the size and checksum of each piece of a file, the way the index keeps them for packs the server made.
fn pieces_of(path: &Path) -> std::io::Result<Vec<(i64, i64)>> {
    let mut file = std::fs::File::open(path)?;
    let (mut pieces, mut piece) = (Vec::new(), Vec::with_capacity(PIECE));
    loop {
        piece.clear();
        if Read::by_ref(&mut file).take(PIECE as u64).read_to_end(&mut piece)? == 0 {
            return Ok(pieces);
        }
        pieces.push((piece.len() as i64, Murmur::of(&piece) as i64));
    }
}

// Mixes the index's own settings with the pattern the game hides them under.
fn hidden(text: &str) -> Vec<u8> {
    let key = |at: usize| if at % 2 == 1 { 0x33 } else if at < 10 { 0x34 } else { 0x35 };
    text.bytes().enumerate().map(|(at, byte)| byte ^ key(at)).collect()
}

// Brings the index up to date with a finished plan, making it when there is none or it is damaged.
fn write_index(root: &Path, files: &Files, others: &Others, plan: &Plan, essential: &[u8]) -> Result<(), String> {
    let path = root.join(INDEX);
    let failed = |e: sqlite::Error| format!("The game's file index could not be written ({e}).");
    let mut pieces = Vec::new();
    for name in files.loose.keys().filter(|name| name.ends_with(".mpk")) {
        let file = root.join(PATCH_DIR).join(name);
        let read = pieces_of(&file).map_err(|e| fs_util::fmt_io(&format!("Could not read {}", file.display()), &e))?;
        pieces.push((Murmur::of(name.as_bytes()) as i64, read));
    }
    let conn = Connection::open(&path).map_err(failed)?;
    let tables = conn.rows("SELECT name FROM sqlite_master WHERE type = 'table'", &[], |row| row.get::<String>(0));
    if tables.map_err(failed)?.is_empty() {
        conn.execute_batch("PRAGMA journal_mode = WAL").map_err(failed)?;
        SCHEMA.iter().try_for_each(|table| conn.execute(table, &[])).map_err(failed)?;
    }
    let write = || -> Result<(), sqlite::Error> {
        conn.execute_batch("BEGIN IMMEDIATE")?;
        let mut rows: Vec<[i64; 5]> = plan
            .placed
            .iter()
            .filter_map(|(key, (pack, at))| {
                let file = files.packed.get(key)?;
                Some([*key, file.size as i64, i64::from(*pack), file.hash as i64, *at as i64])
            })
            .collect();
        rows.sort_unstable();
        conn.execute_each("INSERT OR REPLACE INTO info0 VALUES (?1, ?2, ?3, ?4, 0, 0, ?5)", rows)?;
        conn.execute_each("DELETE FROM info0 WHERE v0 = ?1", plan.stale.iter().map(|key| [*key]))?;
        let kept: HashSet<i64> = others.loose.iter().map(|name| Murmur::of(name.as_bytes()) as i64).collect();
        let held = conn.rows("SELECT DISTINCT v0 FROM pak", &[], |row| row.get::<i64>(0))?;
        let gone = held.into_iter().filter(|key| !kept.contains(key));
        conn.execute_each("DELETE FROM pak WHERE v0 = ?1", gone.map(|key| [key]))?;
        let listed = pieces.iter().flat_map(|(key, pieces)| {
            pieces.iter().enumerate().map(|(at, (size, hash))| [*key, at as i64 + 1, *size, *hash])
        });
        conn.execute_each("INSERT OR REPLACE INTO pak VALUES (?1, ?2, ?3, ?4)", listed)?;
        let status = format!(
            r#"{{"sort_version":"<sorted_version>","essential_list_md5":"{}","compact_list":[],"verifying_list":[]}}"#,
            md5_hex(essential)
        );
        let (key, value) = (hidden("status"), hidden(&status));
        conn.execute("INSERT OR REPLACE INTO meta VALUES (?1, ?2)", &[&key.as_slice(), &value.as_slice()])?;
        conn.execute_batch("COMMIT")
    };
    write().map_err(failed)
}

// Lists the files the game needs before its patcher runs, in the form its launcher writes.
fn essential_list(files: &Files, stamp: &str) -> Value {
    let first = |name: &str| match name.rsplit_once('.') {
        Some((stem, "mpk")) => stem.starts_with("LT"),
        Some((stem, "mpkinfo")) => ["LT", "MpkCached_", "TinyFiles_"].iter().any(|start| stem.starts_with(start)),
        _ => false,
    };
    let loose = files.loose.iter().filter(|(name, _)| !name.contains('/') && first(name));
    let mut listed: Vec<Value> = loose.map(|(name, file)| json!([name, file.size, file.hash as i64, true])).collect();
    listed.extend(STARTUP_FILES.iter().filter_map(|key| {
        let file = files.packed.get(key)?;
        Some(json!([key, file.size, file.hash as i64, false]))
    }));
    json!({ "files": listed, "patchmd5": stamp })
}

// Brings the game's settings file up to date with the installed build, keeping whatever else it holds.
fn settings_after(held: Option<Value>, build: &Build, now_ms: i64) -> Value {
    let now = now_ms / 1000;
    let known: Vec<&str> = build.parts.packs().map(|part| part.tag.as_str()).filter(|tag| *tag != "patch").collect();
    let singles = build.parts.parts.iter().filter(|part| part.items.is_some()).map(|part| &part.tag);
    let mut settings = held.filter(Value::is_object).unwrap_or_else(|| {
        json!({
            "pkg_patch_level": "mid",
            "qinghe_downloaded": true,
            "patch_level": "mid",
            "first_install_time": now,
            "is_low2": false,
            "launcher_language": TEXT,
        })
    });
    let news = json!({
        "patch_update_start_version": null,
        "update_time": now_ms as f64 / 1000.0,
        "recovering_list": null,
        "last_patch_finish_ts": now,
        "deleting_list": [],
        "known_list": known,
        "waiting_list": [],
        "pkg_name_list": build.chosen(Kind::Pack),
        "premature_list": singles.collect::<Vec<_>>(),
        "last_patch_version": build.feed.stamp,
        "lang_types": build.chosen(Kind::Text),
        "sound_types": build.chosen(Kind::Voice),
        "downloading_list": [],
    });
    for (key, value) in news.as_object().into_iter().flatten() {
        settings[key] = value.clone();
    }
    settings
}

// Writes the state files the game and NetEase's launcher read, the feed last since it names the installed version.
fn write_state(root: &Path, build: &Build, essential: &[u8]) -> Result<(), String> {
    let (data, patch) = (root.join("LocalData"), root.join(PATCH_DIR));
    let compact = |value: &Value| serde_json::to_vec(value).unwrap_or_default();
    for (list, beside) in Build::needed(&build.parts, &build.choice) {
        let bytes = build.lists.get(&list.name).map_or(&[][..], Vec::as_slice);
        put_file(&patch.join(if beside { list.name.clone() } else { format!("sub_{}", list.name) }), bytes)?;
    }
    for part in build.parts.packs().filter(|part| part.tag != "patch") {
        let own = patch.join(&part.list.name);
        match build.lists.get(&part.list.name).filter(|_| build.choice.wanted.contains(&part.tag)) {
            Some(bytes) => put_file(&own, bytes)?,
            None => drop(std::fs::remove_file(&own)),
        }
    }
    let own = build.parts.packs().filter(|part| part.tag != "patch");
    let sizes: serde_json::Map<String, Value> = own.map(|part| (part.tag.clone(), json!(part.size))).collect();
    put_file(&patch.join("fenbao_sizes.tag"), &compact(&Value::Object(sizes)))?;
    put_file(&patch.join("essential.txt"), essential)?;

    let options = json!({
        "patch_md5_file": FEED_FILE,
        "is_publish": true,
        "enable_fenbao": true,
        "review_name": "win64",
        "mini_pkg": false,
    });
    let branch = json!({ "publish_type": "formal", "branch": "global_publish" });
    let once = [
        (patch.join("patch_config.json"), wrapped(&compact(&options))),
        (patch.join("cr_tag.tag"), DEVICE_TAG.to_string().into_bytes()),
        (patch.join("CanCompactSize.tag"), b"0".to_vec()),
        (patch.join("pcfenbao_inited.tag"), Vec::new()),
        (data.join("package_info.txt"), compact(&branch)),
    ];
    for (path, bytes) in once.iter().filter(|(path, _)| !path.exists()) {
        put_file(path, bytes)?;
    }
    let held = std::fs::read(root.join(CONFIG)).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok());
    let settings = compact(&settings_after(held, build, crate::backend::now_ms()));
    put_file(&root.join(CONFIG), &settings)?;
    put_file(&root.join(format!("{CONFIG}.bak")), &settings)?;
    put_file(&patch.join("patching_version.txt"), build.feed.stamp.as_bytes())?;
    put_file(&patch.join(FEED_FILE), &wrapped(&build.raw_feed))
}

// Finishes an install or repair whose files are all in place, from the build the job kept.
fn finish(root: &Path) -> Result<(), String> {
    let build = Build::staged(root)?;
    let files = build.files()?;
    let others = build.others(&files)?;
    let index = match read_index(&root.join(INDEX)) {
        Ok(index) => index.unwrap_or_default(),
        Err(e) if matches!(e.code(), Some(sqlite::CORRUPT | sqlite::NOTADB)) => {
            for file in [INDEX.to_string(), format!("{INDEX}-wal"), format!("{INDEX}-shm")] {
                let _ = std::fs::remove_file(root.join(file));
            }
            Index::default()
        }
        Err(e) => return Err(unreadable(e)),
    };
    let plan = plan(root, &files, &others.packed, &index, saved_layout(root))?;
    let short = |pack: &u32| plan.layout.packs.get(pack).is_some_and(|size| plan.sizes.get(pack) != Some(size));
    if let Some((pack, _)) = plan.placed.values().find(|(pack, _)| short(pack)) {
        return Err(format!("{} is not whole. Run a full repair.", pack_name(*pack)));
    }
    ready_program(root)?;
    let essential = wrapped(essential_list(&files, &build.feed.stamp).to_string().as_bytes());
    write_index(root, &files, &others, &plan, &essential)?;
    write_state(root, &build, &essential)?;
    remove_unused_packs(root)?;
    let _ = std::fs::remove_dir_all(root.join(STAGING));
    Ok(())
}

// Removes the packs the index no longer names.
fn remove_unused_packs(root: &Path) -> Result<(), String> {
    let conn = Connection::open_read_write(&root.join(INDEX)).map_err(unreadable)?;
    let named = conn.rows("SELECT DISTINCT v2 FROM info0", &[], |row| row.get::<i64>(0)).map_err(unreadable)?;
    let mut freed = 0;
    for (pack, size) in packs_on_disk(root).into_iter().filter(|(pack, _)| !named.contains(&i64::from(*pack))) {
        match std::fs::remove_file(root.join(PATCH_DIR).join(pack_name(pack))) {
            Ok(()) => freed += size,
            Err(e) => log::warn!("wwm: {} could not be removed: {e}", pack_name(pack)),
        }
    }
    if freed > 0 {
        let freed = peebify_transfer::progress::gib(freed as f64);
        log::info!("wwm: removed the packs nothing uses any more, {freed:.2} GB");
    }
    Ok(())
}

// ------------ Publisher ------------

struct Pending {
    build: Build,
    layout: Layout,
}

#[derive(Default)]
pub struct Wwm {
    pending: Mutex<Option<Pending>>,
    notes: Mutex<Notes>,
}

impl Wwm {
    // Keeps the build a job was planned from in the game's folder, once.
    fn keep_pending(&self, root: &Path) -> Result<(), String> {
        match self.pending.lock().take() {
            Some(Pending { build, layout }) => build.stage(root, &layout),
            None => Ok(()),
        }
    }
}

// Tells whether a folder is the copy Steam keeps up to date itself.
fn is_steam_copy(root: &Path) -> bool {
    steam::detect(root, game_profiles::profile("wwm")).is_some()
}

// Returns the player's choice of packs, or nothing when none was made.
fn picked(profile: &GameProfile) -> Option<Vec<String>> {
    game_profiles::content_tags(game_profiles::profile_id(profile))
}

// Tells whether the player's choice of offered packs differs from what is installed.
fn choice_differs(held: &Held, groups: &[String], picked: &[String], offered: &[String]) -> bool {
    offered.iter().any(|tag| match (picked.contains(tag), held.packs.contains(tag)) {
        (true, installed) => !installed,
        (false, true) => groups.is_empty() || groups.contains(tag),
        (false, false) => false,
    })
}

impl Publisher for Wwm {
    // Builds the manifest of the current build for the chosen packs, or for the installed ones outside an update.
    fn manifest<'a>(&'a self, cx: &'a Cx<'a>) -> BoxFuture<'a, Result<Manifest, String>> {
        Box::pin(async move {
            let root = cx.dir.to_path_buf();
            let steam = host::spawn_blocking(move || is_steam_copy(&root)).await.unwrap_or(false);
            if steam {
                return Err("Steam installs and updates this copy of Where Winds Meet.".to_string());
            }
            let installing = cx.purpose == JobKind::Install;
            let picked = picked(cx.profile).filter(|_| installing);
            let build = Build::gather(cx, picked.as_deref()).await?;
            let (address, setup) = (file_server(cx.profile)?, required_endpoint(cx.profile, Endpoint::WwmSetupUrl)?);
            let (root, repairing) = (cx.dir.to_path_buf(), cx.purpose == JobKind::Repair);
            let worked = host::spawn_blocking(move || {
                if repairing {
                    ready_program(&root)?;
                }
                let (manifest, layout, notes) = manifest_of(&root, &address, &setup, &build, repairing)?;
                Ok::<_, String>((manifest, notes, Pending { build, layout }))
            });
            let (manifest, notes, pending) = worked.await.map_err(|e| format!("the file plan stopped: {e}"))??;
            *self.notes.lock() = notes;
            *self.pending.lock() = Some(pending);
            Ok(manifest)
        })
    }

    // Keeps the job's build in the game's folder, then trusts the packs the index names and what the record holds.
    fn triage(&self, record: &Record, dir: &Path, files: &[Entry]) -> Triage {
        if let Err(e) = self.keep_pending(dir).and_then(|()| ready_program(dir)) {
            log::warn!("wwm: the job could not be prepared: {e}");
        }
        let mut triage = record.triage(dir, files);
        let in_place = |file: &&Entry| matches!(&file.source, Source::Chunks { chunks, .. } if chunks.is_empty());
        for file in files.iter().filter(in_place) {
            let key = fs_util::manifest_key(&file.path);
            triage.stale.remove(&key);
            triage.trusted.insert(key);
        }
        triage
    }

    // Tells that an update never lacks a patch, since it always fetches only the files that changed.
    fn may_lack_patch(&self) -> bool {
        false
    }

    // Returns the current version with its build stamp and the packs it offers.
    fn latest<'a>(&'a self, profile: &'a GameProfile, _fresh: bool) -> BoxFuture<'a, Result<Value, String>> {
        Box::pin(async move {
            let (_, feed) = fetch_feed(profile).await?;
            let (_, parts) = fetch_parts(profile, &feed).await?;
            let packs: Vec<&str> = parts.optional().map(|part| part.tag.as_str()).collect();
            Ok(json!({ "version": feed.version, "stamp": feed.stamp, "packs": packs }))
        })
    }

    // Sizes the download and install of the chosen packs.
    fn preview<'a>(
        &'a self,
        profile: &'a GameProfile,
        _quality: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Preview, String>> {
        Box::pin(async move {
            let (_, feed) = fetch_feed(profile).await?;
            let (_, parts) = fetch_parts(profile, &feed).await?;
            Ok(preview_of(feed.version, &parts, picked(profile).as_deref()))
        })
    }

    // Reads the installed version from the feed the last finished update left, none for Steam's copy.
    fn installed_version(&self, dir: &Path) -> Option<String> {
        installed_feed(dir).filter(|_| !is_steam_copy(dir)).map(|feed| feed.version)
    }

    // Tells whether the same version was built again, or the player's choice of packs is not what is installed.
    fn update_pending(&self, profile: &GameProfile, latest: &Value, dir: &Path) -> bool {
        let Some(feed) = installed_feed(dir) else { return false };
        if latest["stamp"].as_str().is_some_and(|stamp| stamp != feed.stamp) {
            return true;
        }
        let (Some(picked), Some(held)) = (picked(profile), held_in(dir)) else { return false };
        let offered = latest["packs"].as_array().into_iter().flatten();
        let offered: Vec<String> = offered.filter_map(|tag| tag.as_str().map(str::to_string)).collect();
        choice_differs(&held, &Record::load(dir).groups, &picked, &offered)
    }

    // Always wants the latest version, checks checksums and keeps install records.
    fn policy(&self, _dir: &Path) -> Policy {
        Policy { latest: true, checksums: true, records: true, nested: false }
    }

    // Brings the game's index and state files up to date, then removes the packs nothing uses.
    fn after_seal<'a>(
        &'a self,
        _job: &'a Arc<JobCore>,
        dir: &'a Path,
        _manifest: &'a Manifest,
        _sealed: &'a Sealed,
    ) -> BoxFuture<'a, Result<bool, String>> {
        Box::pin(async move {
            let (root, kept) = (dir.to_path_buf(), self.keep_pending(dir));
            host::spawn_blocking(move || kept.and_then(|()| finish(&root)))
                .await
                .map_err(|e| format!("finishing stopped: {e}"))??;
            Ok(true)
        })
    }

    // Keeps the packs the index still names and the game's state files, and names the files of a pack given up.
    fn leftovers<'a>(
        &'a self,
        cx: &'a Cx<'a>,
        _manifest: &'a Manifest,
        before: &'a Before,
    ) -> BoxFuture<'a, Leftovers> {
        Box::pin(async move {
            let Notes { mut keep, gone } = std::mem::take(&mut *self.notes.lock());
            let recorded: HashSet<String> =
                before.record.files().iter().map(|file| fs_util::manifest_key(&file.path)).collect();
            let given_up: HashSet<String> = gone.iter().map(|file| fs_util::manifest_key(&file.path)).collect();
            let patch = cx.dir.join(PATCH_DIR);
            let names = host::spawn_blocking(move || {
                let entries = std::fs::read_dir(patch).into_iter().flatten().flatten();
                entries.filter_map(|entry| entry.file_name().into_string().ok()).collect::<Vec<_>>()
            });
            keep.extend(names.await.unwrap_or_default().into_iter().filter_map(|name| {
                let path = format!("{PATCH_DIR}/{name}");
                let key = fs_util::manifest_key(&path);
                (!recorded.contains(&key) && !given_up.contains(&key)).then(|| path.into())
            }));
            Leftovers { files: gone, keep, ..Leftovers::default() }
        })
    }

    // Starts the game the way NetEase's launcher does, which its programs check.
    fn launch_args(&self, _app: &App, _profile: &GameProfile, root: &Path) -> Vec<String> {
        match is_steam_copy(root) {
            true => Vec::new(),
            false => vec!["--launch-type=launcher".to_string()],
        }
    }

    // Copies changed programs to where the game runs them, as NetEase's launcher does before every start.
    fn before_launch(&self, _app: &App, _profile: &GameProfile, root: &Path) {
        if is_steam_copy(root) {
            return;
        }
        if let Err(e) = ready_program(root) {
            log::warn!("wwm: the game's programs were not brought up to date: {e}");
        }
    }

    // Names NetEase's launcher, which writes the game's files while it runs.
    fn official_launcher(&self) -> Option<OfficialLauncher> {
        Some(OfficialLauncher { name: "Where Winds Meet's launcher", process: "launcher.exe", beside_game: true })
    }

    // Lists the packs a player can leave out, with sizes and whether each is chosen.
    fn content_packs<'a>(
        &'a self,
        app: &'a App,
        profile: &'a GameProfile,
    ) -> BoxFuture<'a, Result<ContentPacks, String>> {
        Box::pin(async move {
            let (_, feed) = fetch_feed(profile).await?;
            let (_, parts) = fetch_parts(profile, &feed).await?;
            let path = app.backend().config.get(&format!("games.{}.gamePath", game_profiles::profile_id(profile)));
            let root = path.as_str().filter(|path| !path.is_empty()).map(PathBuf::from);
            let installed = host::spawn_blocking(move || {
                root.and_then(|root| Some((held_in(&root)?, Record::load(&root).groups)))
            });
            let (held, groups) = installed.await.ok().flatten().unzip();
            let choice = choose(&parts, held.as_ref(), &groups.unwrap_or_default(), picked(profile).as_deref());
            let packs = parts.optional().map(|part| ContentPack {
                tag: part.tag.clone(),
                name: Some(pack_title(&part.tag)),
                language: None,
                bytes: part.size as f64,
                files: 0.0,
                selected: choice.wanted.contains(&part.tag),
            });
            Ok(ContentPacks { supported: true, packs: packs.collect() })
        })
    }
}

// Reads the feed the last finished update left in the install.
fn installed_feed(root: &Path) -> Option<Feed> {
    Feed::read(&std::fs::read(root.join(PATCH_DIR).join(FEED_FILE)).ok()?).ok()
}

// Returns a pack's name for the player, or its tag for one Peebify does not know yet.
fn pack_title(tag: &str) -> String {
    let key = format!("common.wwmPacks.{tag}");
    if text::has(&key) { t(&key) } else { tag.to_string() }
}

// Adds up the chosen packs of a new install. The programs sit in it twice, which the feed does not count.
fn preview_of(version: String, parts: &Parts, picked: Option<&[String]>) -> Preview {
    const PROGRAM_BYTES: u64 = 2_500_000_000;
    let choice = choose(parts, None, &[], picked);
    let chosen: Vec<&Part> = choice.wanted.iter().filter_map(|tag| parts.get(tag)).collect();
    let bytes: u64 = chosen.iter().map(|part| part.size).sum();
    let base: u64 = BASE_FILES.iter().map(|(_, _, size, _)| size).sum();
    let listed = chosen.iter().map(|part| match part.tag.starts_with(GAME) {
        true => (GAME.to_string(), "game files".to_string(), part.size, 0),
        false => (part.tag.clone(), pack_title(&part.tag), part.size, 0),
    });
    let mut entries: Vec<(String, String, u64, u64)> = listed.collect();
    entries.push((GAME.to_string(), "game files".to_string(), BASE_STREAM.1, 0));
    Preview {
        version,
        download_bytes: bytes + BASE_STREAM.1,
        install_bytes: bytes + base + PROGRAM_BYTES,
        approximate: true,
        parts: merge_parts(&entries),
    }
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use crate::backend::system::fs_util::TempDir;

    use super::*;

    const STAMP: &str = "20261225175836";

    fn num(value: i64) -> Vec<u8> {
        [&[0xd3][..], &value.to_be_bytes()].concat()
    }

    fn word(value: &str) -> Vec<u8> {
        [&[0xd9, value.len() as u8][..], value.as_bytes()].concat()
    }

    fn list(items: &[Vec<u8>]) -> Vec<u8> {
        [&[0xdc][..], &(items.len() as u16).to_be_bytes(), &items.concat()].concat()
    }

    fn map(pairs: &[(Vec<u8>, Vec<u8>)]) -> Vec<u8> {
        let body: Vec<u8> = pairs.iter().flat_map(|(key, value)| [&key[..], value].concat()).collect();
        [&[0xde][..], &(pairs.len() as u16).to_be_bytes(), &body].concat()
    }

    fn hash(bytes: &[u8]) -> i64 {
        Murmur::of(bytes) as i64
    }

    #[derive(Default)]
    struct Made {
        paks: Vec<(Vec<u8>, Vec<u8>)>,
        files: Vec<(Vec<u8>, Vec<u8>)>,
        own: Vec<Vec<u8>>,
        bodies: HashMap<u32, Vec<u8>>,
    }

    impl Made {
        fn pak(&mut self, id: u32, members: &[(i64, &[u8])]) {
            let mut body = Vec::new();
            for (key, bytes) in members {
                let from = list(&[num(id.into()), num(body.len() as i64)]);
                self.files.push((num(*key), list(&[num(bytes.len() as i64), num(hash(bytes)), from])));
                body.extend_from_slice(bytes);
            }
            self.paks.push((num(id.into()), list(&[num(body.len() as i64), num(hash(&body))])));
            self.bodies.insert(id, body);
        }

        fn loose(&mut self, name: &str, ids: &[u32], bytes: &[u8]) {
            let from: Vec<Vec<u8>> = ids.iter().flat_map(|id| [num((*id).into()), num(-1)]).collect();
            self.files.push((word(name), list(&[num(bytes.len() as i64), num(hash(bytes)), list(&from)])));
        }

        fn list(&self) -> Vec<u8> {
            let level = map(&[
                (word("pak_filelist"), map(&self.paks)),
                (word("filelist"), map(&self.files)),
                (word("mapping_ignorelist"), list(&self.own)),
            ]);
            map(&[(word("mid"), level)])
        }
    }

    fn files_of(made: &[&Made]) -> Files {
        let mut files = Files::default();
        for (part, made) in made.iter().enumerate() {
            files.add(&made.list(), part as u8).unwrap();
        }
        files.check().unwrap();
        files
    }

    fn feed_text() -> Vec<u8> {
        let feed = json!({
            "patch_version": "1.17.6.67957", "patchmd5": STAMP,
            "version": "build.17.6", "mapping_version": "build.17.0",
            "patchlist": { "name": "patchlist_dict.txt", "size": 5, "md5": "0".repeat(32) },
        });
        feed.to_string().into_bytes()
    }

    fn parts_text(lists: &[(&str, &[u8])]) -> Vec<u8> {
        let part = |(tag, body): &(&str, &[u8])| {
            let file = json!({ "md5": md5_hex(body), "size": body.len(), "patch_size": 1000.0 });
            (tag.to_string(), json!({ format!("patchlist_mid_{tag}.txt"): file }))
        };
        let (spoken, packs): (Vec<_>, Vec<_>) = lists.iter().partition(|(tag, _)| tag.starts_with("pkg_"));
        let group = |name: &str| {
            let part = spoken.iter().find(|(tag, _)| *tag == format!("pkg_{name}")).map(|one| part(one));
            json!({ name: { "mid": serde_json::Map::from_iter(part) } })
        };
        let level: serde_json::Map<String, Value> = packs.iter().map(part).collect();
        json!({ "mid": level, "Languages": group("en"), "Sounds": group("English") }).to_string().into_bytes()
    }

    fn some_parts() -> Parts {
        let tags = ["pkg", "kaifeng", "pvp", "world", "legacy", "patch", "pkg_en", "pkg_English"];
        Parts::read(&parts_text(&tags.map(|tag| (tag, tag.as_bytes())))).unwrap()
    }

    fn texts(list: &[&str]) -> Vec<String> {
        list.iter().map(|text| text.to_string()).collect()
    }

    #[test]
    fn a_wrapped_file_reads_back_and_plain_text_stays_as_it_is() {
        let text = wrapped(br#"{"a":1}"#);
        assert!(text.starts_with(b"HEX_") && unwrapped(&text).unwrap() == br#"{"a":1}"#);
        assert_eq!(unwrapped(b" {} \n").unwrap(), b"{}");
        assert!(unwrapped(b"HEXB_!!").is_err() && unwrapped(b"HEX_AAAA").is_err());
    }

    #[test]
    fn the_feed_names_a_build_and_refuses_names_that_leave_its_folder() {
        let feed = Feed::read(&feed_text()).unwrap();
        assert_eq!((feed.version.as_str(), feed.stamp.as_str()), ("1.17.6.67957", STAMP));
        assert_eq!((feed.folder.as_str(), feed.mapped.as_str()), ("build.17.6", "build.17.0"));
        assert_eq!(Feed::read(&wrapped(&feed_text())).unwrap(), feed);
        let moved = String::from_utf8(feed_text()).unwrap().replace("build.17.6", "../17.6");
        assert!(Feed::read(moved.as_bytes()).is_err());
        assert!(Feed::read(b"{}").is_err() && Feed::read(b"<html>").is_err());
        for name in ["", "..", "a/b", "a\\b", ".hidden", "a b"] {
            assert!(!plain_name(name), "{name}");
        }
    }

    #[test]
    fn the_part_list_tells_packs_from_languages_and_what_can_be_left_out() {
        let parts = some_parts();
        let kind = |tag: &str| parts.get(tag).map(|part| part.kind);
        assert_eq!((kind("pkg"), kind("pkg_en")), (Some(Kind::Pack), Some(Kind::Text)));
        assert_eq!((kind("pkg_English"), kind("pkg_de")), (Some(Kind::Voice), None));
        assert_eq!(parts.optional().map(|part| part.tag.as_str()).collect::<Vec<_>>(), ["kaifeng", "pvp"]);
        assert!(Parts::read(&parts_text(&[("pvp", b"x")])).is_err(), "a list without the game itself");
    }

    #[test]
    fn a_file_list_gives_each_file_its_place_and_each_server_pack_its_folder() {
        let mut made = Made::default();
        made.pak(7, &[(-5, b"first"), (9, b"second")]);
        made.pak(8, &[(3, b"third")]);
        made.loose("HD/a.mpk", &[7, 8], b"firstsecondthird");
        made.files.push((word("BinPatch/version.ini"), list(&[num(2), num(1)])));
        made.files.push((word("BinPatch/old.ini"), list(&[num(2), num(1)])));
        made.own = vec![word("pak8"), word("BinPatch/version.ini")];
        let files = files_of(&[&made]);
        assert_eq!(files.packed[&-5].from, From::Pak(7, 0));
        assert_eq!(files.packed[&9].from, From::Pak(7, 5));
        assert_eq!(files.loose["HD/a.mpk"].from, From::Paks([7, 8].into()));
        assert_eq!(files.loose["BinPatch/version.ini"].from, From::Alone { common: false, own: true });
        assert_eq!(files.loose["BinPatch/old.ini"].from, From::Alone { common: false, own: false });
        assert!(!files.paks[&7].own && files.paks[&8].own);

        let server = Server::new("https://files", &Feed::read(&feed_text()).unwrap());
        assert_eq!(server.path("pak8.txt", false, true), "build.17.6/mid/pak8.txt");
        assert_eq!(server.path("pak7.txt", true, false), "build.17.0/common/pak7.txt");
    }

    #[test]
    fn a_broken_file_list_is_refused() {
        let mut files = Files::default();
        assert!(files.add(&[0xde, 0, 1], 0).is_err(), "cut short");
        assert!(files.add(&[0xc1], 0).is_err(), "an unknown item");
        let mut outside = Made::default();
        outside.loose("../wwm.exe", &[], b"x");
        assert!(files.add(&outside.list(), 0).unwrap_err().contains("bad file name"));
        let mut missing = Made::default();
        missing.files.push((num(4), list(&[num(9), num(1), list(&[num(1), num(0)])])));
        let mut files = Files::default();
        files.add(&missing.list(), 0).unwrap();
        assert!(files.check().is_err(), "a file in a server pack nobody lists");
    }

    #[test]
    fn a_later_part_wins_only_where_its_file_differs() {
        let (mut one, mut two) = (Made::default(), Made::default());
        one.pak(1, &[(1, b"same"), (2, b"old")]);
        two.pak(2, &[(1, b"same"), (2, b"new")]);
        let files = files_of(&[&one, &two]);
        assert_eq!((files.packed[&1].part, files.packed[&2].part), (0, 1));
        assert_eq!(files.packed[&2].hash as i64, hash(b"new"));
    }

    #[test]
    fn a_choice_follows_the_player_but_keeps_what_was_added_in_the_game() {
        let parts = some_parts();
        let held = |packs: &[&str]| Held { packs: texts(packs), texts: texts(&["en"]), voices: texts(&["English"]) };
        let fresh = choose(&parts, None, &[], None);
        assert_eq!(fresh.wanted, ["pkg", "pkg_en", "pkg_English", "kaifeng", "pvp"]);
        assert!(fresh.dropped.is_empty());
        let linked = choose(&parts, Some(&held(&["pkg", "pvp"])), &[], None);
        assert_eq!(linked.wanted, ["pkg", "pkg_en", "pkg_English", "pvp"], "a linked install keeps what it has");
        let groups = texts(&["pkg", "kaifeng"]);
        let both = held(&["pkg", "kaifeng", "pvp"]);
        let fewer = choose(&parts, Some(&both), &groups, Some(&[]));
        assert_eq!(fewer.dropped, ["kaifeng"], "the pack added inside the game stays");
        assert!(fewer.wanted.contains(&"pvp".to_string()));

        let offered = texts(&["kaifeng", "pvp"]);
        assert!(choice_differs(&both, &groups, &[], &offered));
        assert!(!choice_differs(&both, &groups, &texts(&["kaifeng"]), &offered));
        assert!(choice_differs(&held(&["pkg"]), &[], &texts(&["pvp"]), &offered));
        assert!(!choice_differs(&held(&["pkg"]), &[], &[], &offered));
    }

    #[test]
    fn a_layout_keeps_stretches_whole_and_gives_the_same_places_again() {
        let (mut one, mut two) = (Made::default(), Made::default());
        one.pak(5, &[(1, b"aaaa"), (2, b"bbb"), (3, b"cc")]);
        one.pak(6, &[(4, b"dddd")]);
        two.pak(9, &[(5, b"eeeee")]);
        let files = files_of(&[&one, &two]);
        let taken: HashSet<u32> = [1].into();
        let (placed, layout) = lay_out(&files, vec![4, 5, 2, 3], Layout::default(), taken.clone()).unwrap();
        assert_eq!((placed[&2], placed[&3], placed[&4]), ((2, 0), (2, 3), (2, 5)));
        assert_eq!(placed[&5], (3, 0), "another part starts a pack of its own");
        assert_eq!(layout.packs, BTreeMap::from([(2, 9), (3, 5)]));
        assert_eq!(layout.runs.len(), 3);
        let (again, same) = lay_out(&files, vec![2, 3, 4, 5], layout.clone(), taken).unwrap();
        assert_eq!((again, same), (placed, layout.clone()));

        let mut changed = Made::default();
        changed.pak(5, &[(2, b"BBB")]);
        let placer = Placer::new(&files_of(&[&changed]), layout, HashSet::new()).layout;
        assert!(placer.runs.is_empty(), "a server pack that changed loses its stretches");
    }

    #[test]
    fn a_whole_server_pack_is_fetched_in_one_piece_and_part_of_one_in_cuts() {
        let mut made = Made::default();
        made.pak(5, &[(1, b"aaaa"), (2, b"bbb")]);
        let files = files_of(&[&made]);
        let server = Server::new("https://files", &Feed::read(&feed_text()).unwrap());
        let wanted = |keys: &[i64], base: u64| {
            let at = |key: &i64| if let From::Pak(_, at) = files.packed[key].from { at } else { 0 };
            let list: Vec<(u64, File)> = keys.iter().map(|key| (base + at(key), files.packed[key].clone())).collect();
            server.chunks(&files, list.into_iter())
        };
        let whole = wanted(&[2, 1], 10);
        assert_eq!((whole.len(), whole[0].offset, whole[0].size), (1, 10, 7));
        assert!(whole[0].cut.is_none() && &*whole[0].name == "build.17.0/mid/pak5.txt");
        let part = wanted(&[2], 0);
        assert_eq!((part.len(), part[0].offset, part[0].size), (1, 4, 3));
        assert_eq!(part[0].cut.as_ref().map(|cut| (cut.at, cut.of)), Some((4, 7)));
    }

    #[test]
    fn changed_programs_are_copied_to_where_the_game_runs() {
        let dir = TempDir::new("wwm-program");
        let (from, to) = (dir.path().join(PROGRAM).join("Binaries"), dir.path().join("Engine/Binaries"));
        std::fs::create_dir_all(&from).unwrap();
        std::fs::write(from.join("wwm.exe"), b"one").unwrap();
        ready_program(dir.path()).unwrap();
        assert_eq!(std::fs::read(to.join("wwm.exe")).unwrap(), b"one");
        std::fs::write(from.join("wwm.exe"), b"two").unwrap();
        let later = std::time::SystemTime::now() + std::time::Duration::from_secs(60);
        std::fs::File::options().write(true).open(from.join("wwm.exe")).unwrap().set_modified(later).unwrap();
        ready_program(dir.path()).unwrap();
        assert_eq!(std::fs::read(to.join("wwm.exe")).unwrap(), b"two");
        let time = |path: PathBuf| std::fs::metadata(path).unwrap().modified().unwrap();
        assert_eq!(time(to.join("wwm.exe")), time(from.join("wwm.exe")));
        assert!(ready_program(&dir.path().join("nothing")).is_ok());
    }

    #[test]
    fn the_index_settings_are_hidden_the_way_the_game_hides_them() {
        assert_eq!(hidden("status"), [0x47, 0x47, 0x55, 0x47, 0x41, 0x40]);
        assert_eq!(hidden("0123456789ab")[10..], [b'a' ^ 0x35, b'b' ^ 0x33]);
    }

    struct Job {
        dir: TempDir,
        parts: Vec<(&'static str, Made)>,
    }

    impl Job {
        fn new(name: &str) -> Self {
            let mut parts: Vec<(&'static str, Made)> =
                ["pkg", "kaifeng", "world", "pkg_en", "pkg_English"].map(|tag| (tag, Made::default())).into();
            parts[0].1.pak(1, &[(11, b"game one"), (12, b"game two")]);
            parts[0].1.loose("LT1.mpk", &[1], b"game onegame two");
            parts[1].1.pak(2, &[(21, b"kaifeng one")]);
            parts[2].1.pak(3, &[(31, b"a single")]);
            parts[3].1.pak(4, &[(41, b"english text")]);
            parts[4].1.pak(5, &[(51, b"english voice")]);
            Self { dir: TempDir::new(name), parts }
        }

        fn build(&self, picked: Option<&[String]>) -> Build {
            let lists: Vec<(&str, Vec<u8>)> = self.parts.iter().map(|(tag, made)| (*tag, made.list())).collect();
            let raw_parts = parts_text(&lists.iter().map(|(tag, body)| (*tag, &body[..])).collect::<Vec<_>>());
            let (feed, parts) = (Feed::read(&feed_text()).unwrap(), Parts::read(&raw_parts).unwrap());
            let groups = Record::load(self.dir.path()).groups;
            let choice = choose(&parts, held_in(self.dir.path()).as_ref(), &groups, picked);
            let named = lists.into_iter().map(|(tag, body)| (format!("patchlist_mid_{tag}.txt"), body));
            Build { raw_feed: feed_text(), raw_parts, feed, parts, choice, lists: named.collect() }
        }

        fn run(&self, picked: Option<&[String]>, repairing: bool) -> (Manifest, Notes) {
            let (root, build) = (self.dir.path(), self.build(picked));
            let made = manifest_of(root, "https://files", "https://setup", &build, repairing);
            let (manifest, layout, notes) = made.unwrap();
            build.stage(root, &layout).unwrap();
            for entry in &manifest.entries {
                let Source::Chunks { chunks, .. } = &entry.source else { continue };
                if !chunks.is_empty() {
                    let mut body = vec![0; entry.size as usize];
                    for chunk in chunks.iter() {
                        let id = chunk.name.rsplit_once("pak").unwrap().1.trim_end_matches(".txt").parse().unwrap();
                        let pak = self.parts.iter().find_map(|(_, made)| made.bodies.get(&id)).unwrap();
                        let from = chunk.cut.as_ref().map_or(0, |cut| cut.at) as usize;
                        let piece = &pak[from..from + chunk.size as usize];
                        assert_eq!(chunk.hash, Hash::Murmur(Murmur::of(piece)));
                        body[chunk.offset as usize..][..piece.len()].copy_from_slice(piece);
                    }
                    put_file(&root.join(&*entry.path), &body).unwrap();
                }
            }
            finish(root).unwrap();
            assert!(!root.join(STAGING).exists());
            (manifest, notes)
        }

        fn read(&self, key: i64) -> Option<Vec<u8>> {
            let index = read_index(&self.dir.path().join(INDEX)).unwrap().unwrap();
            let row = index.rows.get(&key)?;
            let pack = std::fs::read(self.dir.path().join(PATCH_DIR).join(pack_name(row.pack))).unwrap();
            let bytes = pack[row.at as usize..][..row.size as usize].to_vec();
            assert_eq!(Murmur::of(&bytes), row.hash);
            Some(bytes)
        }
    }

    #[test]
    fn an_install_an_update_and_a_dropped_pack_leave_an_index_that_reads_every_file() {
        let mut job = Job::new("wwm-install");
        let (manifest, _) = job.run(None, false);
        assert_eq!(manifest.groups, ["pkg", "pkg_en", "pkg_English", "kaifeng"]);
        for (key, body) in [(11, "game one"), (12, "game two"), (21, "kaifeng one"), (51, "english voice")] {
            assert_eq!(job.read(key).unwrap(), body.as_bytes());
        }
        assert_eq!(job.read(31), None, "the parts the game fetches by itself are not installed");
        let root = job.dir.path().to_path_buf();
        let game = Wwm::default();
        assert_eq!(game.installed_version(&root).as_deref(), Some("1.17.6.67957"));
        assert_eq!(held_in(&root).unwrap().packs, ["pkg", "kaifeng"]);
        let conn = Connection::open(root.join(INDEX)).unwrap();
        let pieces = conn.rows("SELECT v0, v1, v2, v3 FROM pak", &[], |row| {
            Ok((row.get::<i64>(0)?, row.get::<i64>(1)?, row.get::<i64>(2)?, row.get::<i64>(3)?))
        });
        assert_eq!(pieces.unwrap(), [(hash(b"LT1.mpk"), 1, 16, hash(b"game onegame two"))]);
        drop(conn);
        let list = std::fs::read(root.join(PATCH_DIR).join("essential.txt")).unwrap();
        let list = wrapped_json(&list, "essential").unwrap();
        assert_eq!(list["files"][0][0], "LT1.mpk");

        let (again, _) = job.run(None, false);
        let fetches = |manifest: &Manifest| {
            let packs = manifest.entries.iter().filter(|entry| entry.path.contains("Patch/Patch"));
            packs.filter(|entry| matches!(&entry.source, Source::Chunks { chunks, .. } if !chunks.is_empty())).count()
        };
        assert_eq!(fetches(&again), 0, "an install that is up to date fetches no pack");

        job.parts[0].1 = Made::default();
        job.parts[0].1.pak(1, &[(11, b"game one"), (12, b"game two")]);
        job.parts[0].1.pak(6, &[(13, b"game three")]);
        job.parts[0].1.files.remove(1);
        let (update, notes) = job.run(Some(&[]), false);
        assert_eq!(fetches(&update), 1);
        assert_eq!(job.read(13).unwrap(), b"game three");
        assert_eq!((job.read(12), job.read(21)), (None, None), "files the build or the player gave up leave the index");
        assert_eq!(job.read(11).unwrap(), b"game one");
        assert_eq!(held_in(&root).unwrap().packs, ["pkg"]);
        assert!(notes.keep.iter().any(|path| path.starts_with("LocalData/Patch/Patch")));
        assert_eq!(packs_on_disk(&root).len(), 4, "the pack that held only Kaifeng is gone");
    }

    #[test]
    fn a_damaged_index_is_made_again_by_a_repair_only() {
        let job = Job::new("wwm-damaged");
        job.run(None, false);
        let index = job.dir.path().join(INDEX);
        for end in ["-wal", "-shm"] {
            let _ = std::fs::remove_file(job.dir.path().join(format!("{INDEX}{end}")));
        }
        std::fs::write(&index, vec![7; 8192]).unwrap();
        assert!(index_for(job.dir.path(), false).is_err_and(|e| e.contains("full repair")));
        assert!(index_for(job.dir.path(), true).is_ok_and(|index| index.rows.is_empty()));
        job.run(None, true);
        assert_eq!(job.read(11).unwrap(), b"game one");
    }

    #[test]
    #[ignore = "needs a stand-in for a real install, named by PEEBIFY_WWM, with the lists of its build kept for a job"]
    fn a_real_install_needs_nothing_and_a_fresh_one_ends_up_the_same() {
        let root = PathBuf::from(std::env::var("PEEBIFY_WWM").unwrap());
        let timed = std::time::Instant::now();
        let say = |what: &str| println!("{:>6.1} s  {what}", timed.elapsed().as_secs_f64());
        let build = Build::staged(&root).unwrap();
        let files = build.files().unwrap();
        say(&format!("{} packed, {} loose files", files.packed.len(), files.loose.len()));
        let own_pack = |path: &str| {
            let number = path.strip_prefix("LocalData/Patch/Patch").and_then(|name| name.strip_suffix(".mpk"));
            number.and_then(|number| number.parse::<u32>().ok()).is_some_and(|pack| pack < SERVER_PACKS)
        };
        let plan_of = |root: &Path, repairing| {
            let (manifest, layout, notes) = manifest_of(root, "https://f", "https://s", &build, repairing).unwrap();
            let listed = manifest.entries.iter().filter_map(|entry| match &entry.source {
                Source::Chunks { chunks, .. } if own_pack(&entry.path) => Some(chunks.len()),
                _ => None,
            });
            let (packs, chunks) = (listed.clone().filter(|chunks| *chunks > 0).count(), listed.sum::<usize>());
            let bytes: u64 = manifest.entries.iter().map(Entry::fetch_size).sum();
            let entries = manifest.entries.len();
            say(&format!("{entries} entries, {packs} packs to fetch in {chunks} pieces, {bytes} bytes"));
            (manifest, layout, notes, packs)
        };
        let (_, layout, _, packs) = plan_of(&root, false);
        assert_eq!((packs, layout.packs.len()), (0, 0), "nothing is missing");
        let before = read_index(&root.join(INDEX)).unwrap().unwrap();
        let (checked, ..) = plan_of(&root, true);
        if let Ok(real) = std::env::var("PEEBIFY_WWM_REAL") {
            let (mut read, mut pieces) = (0, 0);
            let packs = checked.entries.iter().filter(|entry| own_pack(&entry.path)).step_by(50);
            let on_disk = |entry: &&Entry| Path::new(&real).join(&*entry.path).is_file();
            let loose = checked.entries.iter().filter(|entry| !own_pack(&entry.path));
            let missing: Vec<&str> = loose.clone().filter(|entry| !on_disk(entry)).map(|entry| &*entry.path).collect();
            println!("not in the real install: {missing:?}");
            let loose = loose.filter(on_disk);
            for entry in packs.chain(loose.step_by(4)) {
                let mut file = std::fs::File::open(Path::new(&real).join(&*entry.path)).unwrap();
                let Source::Chunks { chunks, .. } = &entry.source else { continue };
                let mut body = Vec::new();
                for chunk in chunks.iter() {
                    body.resize(chunk.size as usize, 0);
                    file.seek(SeekFrom::Start(chunk.offset)).unwrap();
                    file.read_exact(&mut body).unwrap();
                    assert_eq!(chunk.hash, Hash::Murmur(Murmur::of(&body)), "{} at {}", entry.path, chunk.offset);
                    (read, pieces) = (read + chunk.size, pieces + 1);
                }
            }
            say(&format!("{pieces} pieces of the real install match, {read} bytes"));
        }

        let fresh = TempDir::new("wwm-fresh");
        let (manifest, layout, _, packs) = plan_of(fresh.path(), false);
        assert_eq!(packs, layout.packs.len());
        assert!(manifest.entries.iter().all(|entry| entry.size > 0 || entry.path.contains('/')));
        say(&format!("a fresh layout of {} packs, {} stretches", layout.packs.len(), layout.runs.len()));
        let laid = Placer::new(&files, layout, HashSet::new());
        let based = held_by_base(&root, files.packed.iter().map(|(key, file)| (*key, file)));
        let missed = files.packed.iter().filter(|(key, file)| laid.place(file).is_none() && !based.contains(key));
        assert_eq!(missed.count(), 0, "every file has a place");

        let shown = |root: &Path| {
            let conn = Connection::open(root.join(INDEX)).unwrap();
            let sums = "SELECT count(*), sum(v3 / 1000), max(v0), sum(v1) FROM pak";
            let pak = conn.query_row(sums, &[], |row| {
                Ok((row.get::<i64>(0)?, row.get::<i64>(1)?, row.get::<i64>(2)?, row.get::<i64>(3)?))
            });
            let meta = conn.query_row("SELECT key, val FROM meta", &[], |row| {
                Ok((row.get::<Vec<u8>>(0)?, row.get::<Vec<u8>>(1)?))
            });
            (pak.unwrap(), meta.unwrap())
        };
        let kept = shown(&root);
        let state = |name: &str| std::fs::read(root.join(PATCH_DIR).join(name)).unwrap();
        let (listed, config) = (state("essential.txt"), std::fs::read(root.join(CONFIG)).unwrap());
        finish(&root).unwrap();
        say("finished");
        assert!(read_index(&root.join(INDEX)).unwrap().unwrap().rows == before.rows, "the index names the same places");
        let after = shown(&root);
        assert_eq!((after.0, &after.1 .0), (kept.0, &kept.1 .0));
        let essential = |text: &[u8]| wrapped_json(text, "essential").unwrap();
        assert_eq!(essential(&state("essential.txt")), essential(&listed));
        let old: Value = serde_json::from_slice(&config).unwrap();
        let new: Value = serde_json::from_slice(&std::fs::read(root.join(CONFIG)).unwrap()).unwrap();
        for (key, value) in old.as_object().unwrap() {
            println!("{key}: {value} -> {}", new[key.as_str()]);
        }
    }

    #[test]
    fn the_settings_file_keeps_what_the_game_wrote_beside_the_new_build() {
        let job = Job::new("wwm-settings");
        let build = job.build(None);
        let fresh = settings_after(None, &build, 1_798_214_391_649);
        assert_eq!(fresh["update_time"], json!(1798214391.649));
        assert_eq!(fresh["first_install_time"], json!(1798214391));
        assert_eq!(fresh["known_list"], json!(["pkg", "kaifeng", "world"]));
        assert_eq!((&fresh["lang_types"], &fresh["sound_types"]), (&json!(["en"]), &json!(["English"])));
        let held = json!({ "first_install_time": 5, "launcher_language": "de", "waiting_list": ["pvp"] });
        let kept = settings_after(Some(held), &build, 1_798_214_391_649);
        assert_eq!((&kept["first_install_time"], &kept["launcher_language"]), (&json!(5), &json!("de")));
        assert_eq!(kept["waiting_list"], json!([]));
        assert!(kept.get("patch_level").is_none());
    }
}
