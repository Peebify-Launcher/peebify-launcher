// ------------ Shader Library ------------
// What Peebify knows about one game's shaders on this PC: the shaders read from the game's files, with a note of which
// file gave which so a rescan reads only files that changed, and the shaders the recorder saw the game create.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::File;
use std::io::{BufWriter, Cursor, ErrorKind, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use peebify_helpers::shaders::d3d12::NONE;
use peebify_helpers::shaders::pack::{self, Key, Layout11, Record, Session, View, SESSION_LAYERS};
use peebify_transfer::fsx::{replace_retrying, retry_while_locked};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::backend::shaders::cloud::MAX_ITEM_BYTES;
use crate::backend::shaders::gpu::Caps;
use crate::backend::shaders::unity::{self, FileShaders};

pub const INDEX_FILE: &str = "files.json";
pub const LIBRARY_FILE: &str = "library.pack";
pub const RECORDING_FILE: &str = "recording.pack";
pub const RECORDING_ASIDE_FILE: &str = "recording.pack.bad";
pub const SHARED_FILE: &str = "shared.pack";
const RECORDED_GROUP: usize = 128;
const INDEX_VERSION: u32 = 1;
const CANCELLED: &str = "cancelled";
const WRITE_BUFFER: usize = 1 << 20;
const BLOB_HEAD: usize = 25;
const NAMED_SKIPS: usize = 20;
const DEAD_PARTS: usize = 3;
const PARK_AT: usize = 256 << 20;
const PARK_AT_LOW_MEMORY: usize = 64 << 20;
const LOW_MEMORY: u64 = 2 << 30;
const PARK_EVERY: Duration = Duration::from_secs(60);
const COUNT_TAIL: usize = 32;
const COUNT_VERSION: u32 = 1;

// Returns the SHA-1 key a shader or record is stored under.
pub fn key_of(bytes: &[u8]) -> Key {
    pack::sha1_of(bytes)
}

// Returns the key of a pipeline or other record from its encoded bytes.
pub fn item_key(item: &Record) -> Key {
    key_of(&pack::encode(item))
}

// ------------ Driver Cache Units ------------
// A unit is one D3D12 stage (shader and root signature) where the driver caches stages without fixed state, or one D3D11
// shader where it caches each alone; items sharing every unit are the same work, and others compile whole.
pub const UNIT_COVER: bool = true;

// Returns the given keys without the empty ones.
fn with(keys: [Key; 2]) -> Vec<Key> {
    keys.into_iter().filter(|k| *k != NONE).collect()
}

// Returns the driver cache units an item stands for, or nothing when it has to compile whole on this card.
pub fn item_units(item: &Record, caps: Caps) -> Option<Vec<Key>> {
    let (d3d12, d3d11) = (caps.state_independent && UNIT_COVER, caps.d3d11_per_shader && UNIT_COVER);
    match item {
        Record::Graphics12(pso) if d3d12 => Some(pso.stage_units()),
        Record::Compute12(pso) if d3d12 => Some(pso.stage_units()),
        Record::Vertex { vs } if d3d11 => Some(with([*vs, NONE])),
        Record::Pixel { vs, ps } if d3d11 => Some(with([*vs, *ps])),
        Record::Compute { cs } if d3d11 => Some(with([*cs, NONE])),
        Record::Geometry { gs } if d3d11 => Some(with([*gs, NONE])),
        Record::Tessellation { hs, ds } if d3d11 => Some(with([*hs, *ds])),
        _ => None,
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "camelCase")]
enum FileState {
    Shaders,
    Empty,
    Unreadable,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct HexKey(Key);

impl Serialize for HexKey {
    // Writes the key as hex text in the file notes.
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&hex::encode(self.0))
    }
}

impl<'de> Deserialize<'de> for HexKey {
    // Reads a key back from its hex text, failing on anything that is not 20 bytes of hex.
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        let mut key = [0u8; 20];
        hex::decode_to_slice(&text, &mut key).map_err(serde::de::Error::custom)?;
        Ok(HexKey(key))
    }
}

#[derive(Serialize, Deserialize, Clone, PartialEq)]
struct FileEntry {
    size: u64,
    mtime: i64,
    state: FileState,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    groups: Vec<Vec<HexKey>>,
}

#[derive(Serialize, Deserialize, Default)]
struct FileIndex {
    version: u32,
    #[serde(default = "first_reader")]
    reader: u32,
    files: BTreeMap<String, FileEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    library: Option<u64>,
}

#[derive(Deserialize)]
struct IndexHead {
    version: u32,
    #[serde(default = "first_reader")]
    reader: u32,
}

#[derive(Deserialize)]
struct NotedIndex {
    version: u32,
    #[serde(default = "first_reader")]
    reader: u32,
    files: BTreeMap<String, NotedFile>,
}

#[derive(Deserialize)]
struct NotedFile {
    size: u64,
    mtime: i64,
    state: FileState,
}

// Returns the reader version assumed for notes saved before it was recorded.
fn first_reader() -> u32 {
    1
}

// Returns empty file notes stamped with the current notes and reader versions.
fn fresh_index() -> FileIndex {
    FileIndex { version: INDEX_VERSION, reader: unity::READER_VERSION, files: BTreeMap::new(), library: None }
}

#[derive(Default, Clone)]
pub struct ScanReport {
    pub files: usize,
    pub read: usize,
    pub unreadable: usize,
    pub containers: usize,
    pub with_shaders: usize,
    pub objects: usize,
    pub blobs_changed: bool,
    pub index_changed: bool,
    pub skipped: usize,
    pub failed: usize,
    pub unreadable_files: Vec<(String, String)>,
    pub unreadable_folders: Vec<(String, String)>,
}

impl ScanReport {
    // Counts a file the scan could not read and names it, up to the first twenty.
    fn skip(&mut self, rel: &str, why: String) {
        self.unreadable += 1;
        self.skipped += 1;
        if self.unreadable_files.len() < NAMED_SKIPS {
            self.unreadable_files.push((rel.to_string(), why));
        }
    }

    // Counts a file whose read failed outright, also counting it as skipped.
    fn fail(&mut self, rel: &str, why: String) {
        self.failed += 1;
        self.skip(rel, why);
    }

    // Logs the folders that could not be listed and the files skipped, with a count of the rest.
    pub(super) fn log_skipped(&self, game_id: &str) {
        for (rel, why) in &self.unreadable_folders {
            log::warn!("shaders: {game_id}: couldn't list {rel}: {why}");
        }
        for (rel, why) in &self.unreadable_files {
            log::warn!("shaders: {game_id}: skipped {rel}: {why}");
        }
        let more = self.skipped.saturating_sub(self.unreadable_files.len());
        if more > 0 {
            log::warn!("shaders: {game_id}: ...and {more} more");
        }
    }
}

enum Noted {
    Entry(FileEntry),
    Other(FileEntry),
    Unnoted,
    Stopped,
}

#[derive(Default)]
struct Fresh {
    blobs: HashMap<Key, Vec<u8>>,
    bytes: usize,
}

impl Fresh {
    // Holds a newly read shader in memory until it is saved, once per key.
    fn add(&mut self, key: Key, bytes: Vec<u8>) {
        if let std::collections::hash_map::Entry::Vacant(slot) = self.blobs.entry(key) {
            self.bytes += bytes.len();
            slot.insert(bytes);
        }
    }
}

// Tells whether a file's note changed, ignoring a file that had and still has no shaders.
fn noted_change(old: Option<&FileEntry>, new: Option<&FileEntry>, other: bool) -> bool {
    let empty = |entry: Option<&FileEntry>| entry.is_none_or(|entry| entry.state == FileState::Empty);
    old != new && !(empty(old) && empty(new) && (other || new.is_none()))
}

// Returns how many bytes of new shaders to hold in memory before parking them, less when memory is low.
fn park_at() -> usize {
    let low = peebify_helpers::shaders::physical_memory().is_some_and(|(_, available)| available < LOW_MEMORY);
    if low {
        PARK_AT_LOW_MEMORY
    } else {
        PARK_AT
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Span {
    at: usize,
    len: usize,
}

impl Span {
    // Returns where a slice lies inside the bytes it was taken from.
    fn within(whole: &[u8], part: &[u8]) -> Span {
        Span { at: part.as_ptr() as usize - whole.as_ptr() as usize, len: part.len() }
    }

    // Returns the bytes this span covers, or nothing when it runs past the end.
    fn of(self, bytes: &[u8]) -> Option<&[u8]> {
        bytes.get(self.at..self.at + self.len)
    }
}

#[derive(PartialEq, Eq, Debug)]
enum Blob {
    Stored(Span),
    Fresh(Vec<u8>),
}

pub struct Library {
    dir: PathBuf,
    use_shared: bool,
    index: FileIndex,
    stored: Option<View>,
    blobs: HashMap<Key, Blob>,
    spare: HashMap<Key, Span>,
    packs: Vec<View>,
    recorded: HashMap<Key, (usize, Span)>,
    recorded_order: Vec<Key>,
    pipelines: Vec<Record<'static>>,
    vulkan: Vec<Record<'static>>,
    layouts: Vec<Layout11>,
    own: usize,
    blobs_changed: bool,
    index_changed: bool,
    park_at: usize,
}

type PackCounts = HashMap<PathBuf, (u64, i64, Counted)>;

static PACK_COUNTS: LazyLock<Mutex<PackCounts>> = LazyLock::new(Default::default);

pub(super) const KEEP_NEWEST: usize = 2;

// Keeps only the newest entries of a map by their stamp, removing the rest.
pub(super) fn keep_newest<K: Eq + std::hash::Hash + Clone, V, T: Ord>(
    map: &mut HashMap<K, V>,
    keep: usize,
    stamp: impl Fn(&V) -> T,
) {
    if map.len() <= keep {
        return;
    }
    let mut by_age: Vec<(T, K)> = map.iter().map(|(key, value)| (stamp(value), key.clone())).collect();
    by_age.sort_by(|a, b| b.0.cmp(&a.0));
    for (_, key) in by_age.into_iter().skip(keep) {
        map.remove(&key);
    }
}

// Returns a file's last change time in milliseconds, or 0 when it cannot be read.
pub(super) fn mtime_ms(meta: &std::fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

// Returns a file's size in bytes, or zero when it cannot be read.
pub(super) fn file_len(path: &Path) -> u64 {
    std::fs::metadata(path).map_or(0, |m| m.len())
}

// Returns a path relative to the data folder with forward slashes.
fn relative_name(path: &Path, data_dir: &Path) -> String {
    path.strip_prefix(data_dir).unwrap_or(path).to_string_lossy().replace('\\', "/")
}

// Returns the folders that could not be listed, or nothing when the data folder itself could not be.
fn unlisted_folders(unlisted: &[(PathBuf, String)], data_dir: &Path) -> Option<Vec<String>> {
    let names: Vec<String> = unlisted.iter().map(|(folder, _)| relative_name(folder, data_dir)).collect();
    (!names.iter().any(String::is_empty)).then_some(names)
}

// Tells whether a relative file name lies inside any of the given folders.
fn under_any(rel: &str, folders: &[String]) -> bool {
    folders.iter().any(|folder| rel.strip_prefix(folder.as_str()).is_some_and(|rest| rest.starts_with('/')))
}

// Writes a file through a temp copy so a reader never sees half of it.
pub(super) fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let tmp = write_tmp(path, 0, |out| out.write_all(bytes))?;
    replace_tmp(&tmp, path)
}

// Writes a large file through a buffered temp copy so a reader never sees half of it.
pub(super) fn write_streamed(
    path: &Path,
    write: impl FnOnce(&mut BufWriter<File>) -> std::io::Result<()>,
) -> std::io::Result<()> {
    let tmp = write_tmp(path, WRITE_BUFFER, write)?;
    replace_tmp(&tmp, path)
}

// Writes a temp copy beside the file and flushes it to disk, removing it when the write fails.
fn write_tmp(
    path: &Path,
    buffer: usize,
    write: impl FnOnce(&mut BufWriter<File>) -> std::io::Result<()>,
) -> std::io::Result<PathBuf> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = writer_tmp(path);
    let written = File::create(&tmp).and_then(|file| {
        let mut out = BufWriter::with_capacity(buffer, file);
        write(&mut out)?;
        out.into_inner().map_err(std::io::IntoInnerError::into_error)?.sync_all()
    });
    match written {
        Ok(()) => Ok(tmp),
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(e)
        }
    }
}

// Puts the temp copy in place of the file, retrying while it is locked and removing it on failure.
fn replace_tmp(tmp: &Path, path: &Path) -> std::io::Result<()> {
    let result = replace_retrying(tmp, path);
    if result.is_err() {
        let _ = std::fs::remove_file(tmp);
    }
    result
}

// Returns a temp file path beside the file, unique to this process and thread.
pub(super) fn writer_tmp(path: &Path) -> PathBuf {
    let thread: String = format!("{:?}", std::thread::current().id()).chars().filter(char::is_ascii_digit).collect();
    let mut name = path.as_os_str().to_owned();
    name.push(format!(".{}-{thread}.tmp", std::process::id()));
    PathBuf::from(name)
}

// Scans a pack in the game's folder, empty when it is missing or unreadable.
pub(super) fn pack_scan(dir: &Path, file: &str) -> pack::Scan {
    std::fs::File::open(dir.join(file)).ok().and_then(|mut f| pack::scan_pack(&mut f).ok()).unwrap_or_default()
}

// Returns the keys of the shaders a pack in the game's folder holds.
pub(super) fn pack_keys(dir: &Path, file: &str) -> HashSet<Key> {
    pack_scan(dir, file).blobs
}

#[derive(Serialize, Deserialize, Clone, Copy, Default)]
struct Counted {
    shaders: usize,
    pipelines: usize,
    states: usize,
    good: u64,
    tail: [u8; COUNT_TAIL],
}

// Returns where a pack's count is kept between runs, beside the pack.
pub(super) fn count_path(pack: &Path) -> PathBuf {
    let mut name = pack.as_os_str().to_owned();
    name.push(".count");
    PathBuf::from(name)
}

// Reads the count an earlier run kept for a pack with its size and time then, or nothing when the pack's end is lost.
fn kept_count(path: &Path) -> Option<(u64, i64, Counted)> {
    let bytes = std::fs::read(count_path(path)).ok()?;
    let (version, len, at, counted): (u32, u64, i64, Counted) = serde_json::from_slice(&bytes).ok()?;
    let torn = tail_before(path, counted.good).is_ok_and(|tail| tail != counted.tail);
    (version == COUNT_VERSION && !torn).then_some((len, at, counted))
}

// Keeps a pack's count in memory and beside the pack, so the next start need not read the pack again.
fn keep_count(path: &Path, (len, at): (u64, i64), counted: Counted) {
    PACK_COUNTS.lock().insert(path.to_path_buf(), (len, at, counted));
    let kept = serde_json::to_vec(&(COUNT_VERSION, len, at, counted)).map_err(std::io::Error::from);
    if let Err(e) = kept.and_then(|bytes| std::fs::write(count_path(path), bytes)) {
        log::debug!("shaders: the count of {} was not kept: {e}", path.display());
    }
}

// Counts what a pack holds, going on from its last count as it grows, and gives none for one that cannot be read now.
fn pack_counted(path: &Path) -> Counted {
    let Ok(meta) = std::fs::metadata(path) else {
        return Counted::default();
    };
    let stamp = (meta.len(), mtime_ms(&meta));
    let cached = PACK_COUNTS.lock().get(path).copied();
    let cached = cached.or_else(|| kept_count(path));
    if let Some((len, at, counted)) = cached {
        if (len, at) == stamp {
            PACK_COUNTS.lock().insert(path.to_path_buf(), (len, at, counted));
            return counted;
        }
    }
    let grown = cached.and_then(|(len, _, counted)| grown_count(path, stamp.0, len, counted));
    let whole = || {
        let mut counted = Counted::default();
        counted.good = count_walk(std::fs::File::open(path)?, &mut counted)?;
        counted.tail = tail_before(path, counted.good).unwrap_or_default();
        Ok::<Counted, std::io::Error>(counted)
    };
    let Some(counted) = grown.or_else(|| whole().ok()) else {
        return Counted::default();
    };
    keep_count(path, stamp, counted);
    counted
}

// Adds a pack walk's shaders, pipelines and ray tracing objects to a count and gives the walk's good length.
fn count_walk(reader: impl Read + Seek, counted: &mut Counted) -> std::io::Result<u64> {
    pack::walk(reader, MAX_ITEM_BYTES, |found| match found {
        pack::Found::Blob { .. } => counted.shaders += 1,
        pack::Found::Item { raw, .. } if raw[0] == pack::TAG_LAYOUT11 => {}
        pack::Found::Item { raw, .. } => {
            counted.pipelines += 1;
            counted.states += usize::from(raw[0] == pack::TAG_STATE12);
        }
        pack::Found::Session(_) => {}
    })
}

// Returns the last bytes before a pack's good length, which tell a grown pack from a replaced one.
fn tail_before(path: &Path, good: u64) -> std::io::Result<[u8; COUNT_TAIL]> {
    let mut tail = [0u8; COUNT_TAIL];
    let from = good.saturating_sub(COUNT_TAIL as u64);
    let mut file = std::fs::File::open(path)?;
    file.seek(SeekFrom::Start(from))?;
    file.read_exact(&mut tail[..(good - from) as usize])?;
    Ok(tail)
}

// Counts only what was added after a cached count, or gives nothing unless the pack grew past it unchanged.
fn grown_count(path: &Path, len: u64, before: u64, counted: Counted) -> Option<Counted> {
    let from = counted.good;
    if len <= before || from < pack::HEADER_LEN as u64 || tail_before(path, from).ok()? != counted.tail {
        return None;
    }
    let file = std::fs::File::open(path).ok()?;
    let mut grown = counted;
    let good = count_walk(Resumed { file, from, at: 0, len: len - from }, &mut grown).ok()?;
    grown.good = from + good.checked_sub(pack::HEADER_LEN as u64)?;
    grown.tail = tail_before(path, grown.good).unwrap_or_default();
    Some(grown)
}

// ------------ Resumed Walks ------------
// A pack seen from a record boundary on, read as a pack header followed by the file's bytes from there.
struct Resumed {
    file: std::fs::File,
    from: u64,
    at: u64,
    len: u64,
}

impl Read for Resumed {
    // Reads the made-up header first, then the file's bytes from the boundary.
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let head = pack::HEADER_LEN as u64;
        let read = if self.at < head {
            let header = pack::header();
            let part = &header[self.at as usize..];
            let n = part.len().min(buf.len());
            buf[..n].copy_from_slice(&part[..n]);
            n
        } else {
            self.file.seek(SeekFrom::Start(self.from + self.at - head))?;
            self.file.read(buf)?
        };
        self.at += read as u64;
        Ok(read)
    }
}

impl Seek for Resumed {
    // Moves within the made-up header and the file's bytes from the boundary.
    fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
        let total = pack::HEADER_LEN as u64 + self.len;
        let at = match to {
            SeekFrom::Start(at) => Some(at),
            SeekFrom::End(by) => total.checked_add_signed(by),
            SeekFrom::Current(by) => self.at.checked_add_signed(by),
        };
        self.at = at.ok_or_else(|| std::io::Error::from(std::io::ErrorKind::InvalidInput))?;
        Ok(self.at)
    }
}

// ------------ The Library ------------
// The file notes and library.pack, plus the recorded and (while downloading) shared shaders: saves only what changed
// and hands the planner shaders by key, groups, pipelines (this PC's first) and D3D11 input layouts.
impl Library {
    // Opens a game's library, using its file notes only when they match the current reader.
    pub fn load(dir: &Path, use_shared: bool) -> Library {
        let index = std::fs::read(dir.join(INDEX_FILE))
            .ok()
            .and_then(|b| serde_json::from_slice::<FileIndex>(&b).ok())
            .filter(|i| i.version == INDEX_VERSION && i.reader == unity::READER_VERSION)
            .unwrap_or_default();
        let stored = View::open(&dir.join(LIBRARY_FILE)).ok();
        let trusted = index.library.map(|len| len as usize);
        let found = stored.as_ref().map(|view| stored_blobs(view.bytes(), trusted)).unwrap_or_default();
        let noted: HashSet<Key> = index.files.values().flat_map(|e| e.groups.iter().flatten()).map(|k| k.0).collect();
        let (live, spare): (HashMap<Key, Span>, HashMap<Key, Span>) =
            found.into_iter().partition(|(key, _)| noted.contains(key));
        Library {
            dir: dir.to_path_buf(),
            use_shared,
            index,
            stored,
            blobs: live.into_iter().map(|(key, span)| (key, Blob::Stored(span))).collect(),
            spare,
            packs: Vec::new(),
            recorded: HashMap::new(),
            recorded_order: Vec::new(),
            pipelines: Vec::new(),
            vulkan: Vec::new(),
            layouts: Vec::new(),
            own: 0,
            blobs_changed: false,
            index_changed: false,
            park_at: park_at(),
        }
    }

    // Opens a game's library for planning with its recordings, dropping file shaders when not wanted.
    pub fn load_for_plan(dir: &Path, from_files: bool, use_shared: bool) -> Library {
        let mut library = Library::load(dir, use_shared);
        match from_files {
            true => library.load_recording(),
            false => {
                library.refresh_recorded();
            }
        }
        library
    }

    // Tells whether the game's file notes were made by the current notes and reader versions.
    pub fn notes_current(dir: &Path) -> bool {
        let head = std::fs::read(dir.join(INDEX_FILE)).ok().and_then(|b| serde_json::from_slice::<IndexHead>(&b).ok());
        head.is_some_and(|head| head.version == INDEX_VERSION && head.reader == unity::READER_VERSION)
    }

    // Lists the game files that hold shaders, each with its size and change time.
    pub fn shader_files(&self) -> Vec<(String, String)> {
        let found = self.index.files.iter().filter(|(_, entry)| entry.state == FileState::Shaders);
        found.map(|(name, entry)| (name.clone(), format!("{}:{}", entry.size, entry.mtime))).collect()
    }

    // Tells whether the file notes still match the game's files, so a scan would find nothing new.
    pub fn index_matches(dir: &Path, data_dir: &Path) -> bool {
        let noted =
            std::fs::read(dir.join(INDEX_FILE)).ok().and_then(|b| serde_json::from_slice::<NotedIndex>(&b).ok());
        let Some(noted) = noted.filter(|i| i.version == INDEX_VERSION && i.reader == unity::READER_VERSION) else {
            return false;
        };
        let (files, unlisted) = unity::candidate_files(data_dir);
        let Some(unlisted) = unlisted_folders(&unlisted, data_dir) else {
            return false;
        };
        let mut present = HashSet::with_capacity(files.len());
        for path in files {
            let rel = relative_name(&path, data_dir);
            let note = noted.files.get(&rel);
            let stamp = std::fs::metadata(&path).ok().map(|meta| (meta.len(), mtime_ms(&meta)));
            let same = note.is_some_and(|file| stamp == Some((file.size, file.mtime)));
            let empty = note.is_none_or(|file| file.state == FileState::Empty);
            if !same && !(empty && unity::may_hold_shaders(&path) == Some(false)) {
                return false;
            }
            present.insert(rel);
        }
        noted
            .files
            .iter()
            .all(|(rel, file)| present.contains(rel) || file.state == FileState::Empty || under_any(rel, &unlisted))
    }

    // Reads the recorded and shared packs into shaders by key, pipelines (this PC's first), Vulkan's and layouts.
    fn load_recording(&mut self) {
        self.packs.clear();
        self.recorded.clear();
        self.recorded_order.clear();
        self.pipelines.clear();
        self.vulkan.clear();
        self.layouts.clear();
        self.own = 0;
        let mut seen = HashSet::new();
        let (mut unreadable, mut scratch) = (0, Vec::new());
        for file in recorded_files(self.use_shared) {
            let Ok(view) = View::open(&self.dir.join(file)) else {
                continue;
            };
            let Ok((records, skipped)) = pack::parse_lenient(view.bytes()) else {
                continue;
            };
            let pack = self.packs.len();
            unreadable += skipped;
            for record in records {
                match record {
                    Record::Blob { key, bytes } => {
                        if self.recorded.insert(key, (pack, Span::within(view.bytes(), bytes))).is_none() {
                            self.recorded_order.push(key);
                        }
                    }
                    Record::Graphics12(_) | Record::Compute12(_) | Record::State12(_) => {
                        scratch.clear();
                        pack::encode_into(&mut scratch, &record).expect("a Vec takes every write");
                        if seen.insert(key_of(&scratch)) {
                            self.pipelines.push(match record {
                                Record::Graphics12(pso) => Record::Graphics12(pso),
                                Record::Compute12(pso) => Record::Compute12(pso),
                                Record::State12(object) => Record::State12(object),
                                _ => continue,
                            });
                            self.own += usize::from(*file == RECORDING_FILE);
                        }
                    }
                    Record::VkGraphics(_) | Record::VkCompute(_) => {
                        scratch.clear();
                        pack::encode_into(&mut scratch, &record).expect("a Vec takes every write");
                        if seen.insert(key_of(&scratch)) {
                            self.vulkan.push(match record {
                                Record::VkGraphics(pipeline) => Record::VkGraphics(pipeline),
                                Record::VkCompute(pipeline) => Record::VkCompute(pipeline),
                                _ => continue,
                            });
                        }
                    }
                    Record::Layout11(_) => {
                        scratch.clear();
                        pack::encode_into(&mut scratch, &record).expect("a Vec takes every write");
                        if let (true, Record::Layout11(layout)) = (seen.insert(key_of(&scratch)), record) {
                            self.layouts.push(*layout);
                        }
                    }
                    _ => {}
                }
            }
            self.packs.push(view);
        }
        if unreadable > 0 {
            log::warn!("shaders: {}: {unreadable} saved records could not be read and were skipped", self.game());
        }
    }

    // Tells whether the recording, or the shared pack when used, holds any shaders.
    pub fn has_recorded_shaders(dir: &Path, use_shared: bool) -> bool {
        recorded_files(use_shared).iter().any(|file| Library::pack_shaders(dir, file) > 0)
    }

    // Returns how many shaders a pack in the game's folder holds.
    pub fn pack_shaders(dir: &Path, file: &str) -> usize {
        pack_counted(&dir.join(file)).shaders
    }

    // Returns how many pipelines the recording and the shared pack hold together.
    pub fn pack_pipelines(dir: &Path) -> usize {
        [RECORDING_FILE, SHARED_FILE].iter().map(|file| pack_counted(&dir.join(file)).pipelines).sum()
    }

    // Returns how many ray tracing state objects the recording, and the shared pack when used, hold.
    pub fn ray_tracing_objects(dir: &Path, use_shared: bool) -> usize {
        recorded_files(use_shared).iter().map(|file| pack_counted(&dir.join(file)).states).sum()
    }

    // Adds a session marker to the recording after its last good record, or returns false if none can be read.
    pub fn mark_session(dir: &Path, label: &str, flags: u8) -> std::io::Result<bool> {
        let path = dir.join(RECORDING_FILE);
        let len = file_len(&path);
        let counted = pack_counted(&path);
        let good = counted.good;
        if len > 0 && good == 0 {
            return Ok(false);
        }
        std::fs::create_dir_all(dir)?;
        let mut bytes = if good == 0 { pack::header() } else { Vec::new() };
        bytes.extend(pack::session_record(label, flags));
        let mut file =
            retry_while_locked(|| std::fs::OpenOptions::new().write(true).create(true).truncate(false).open(&path))?;
        if len > good {
            file.set_len(good)?;
        }
        file.seek(SeekFrom::Start(good))?;
        file.write_all(&bytes)?;
        file.sync_data()?;
        drop(file);
        let meta = std::fs::metadata(&path)?;
        let good = good + bytes.len() as u64;
        let counted = Counted { good, tail: tail_before(&path, good).unwrap_or_default(), ..counted };
        keep_count(&path, (meta.len(), mtime_ms(&meta)), counted);
        Ok(true)
    }

    // Keeps one game version's sessions and the shaders their pipelines name in the recording, returning what went.
    pub fn keep_version(dir: &Path, label: &str) -> std::io::Result<usize> {
        let path = dir.join(RECORDING_FILE);
        let view = match View::open(&path) {
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(0),
            opened => opened?,
        };
        let bytes = view.bytes();
        let of_version = |session: Option<&Session>| session.is_some_and(|session| session.label == label);
        let (mut current, mut named, mut older) = (false, HashSet::new(), Vec::new());
        let (mut kept, mut gone) = (0, 0);
        pack::walk(Cursor::new(bytes), MAX_ITEM_BYTES, |found| match found {
            pack::Found::Session(session) => current = of_version(session.as_ref()),
            pack::Found::Blob { key, .. } if !current => older.push(key),
            pack::Found::Item { .. } if !current => gone += 1,
            pack::Found::Item { raw, .. } => {
                kept += 1;
                named.extend(pack::decode_framed(&raw).iter().flat_map(Record::keys));
            }
            pack::Found::Blob { .. } => kept += 1,
        })?;
        let spared = older.iter().filter(|key| named.contains(*key)).count();
        gone += older.len() - spared;
        if gone == 0 {
            return Ok(0);
        }
        if kept + spared == 0 {
            drop(view);
            retry_while_locked(|| std::fs::remove_file(&path))?;
            let _ = std::fs::remove_file(count_path(&path));
            return Ok(gone);
        }
        let tmp = write_tmp(&path, WRITE_BUFFER, |out| {
            out.write_all(&pack::header())?;
            let (mut current, mut mark, mut wrote) = (false, Vec::new(), Ok(()));
            pack::walk(Cursor::new(bytes), MAX_ITEM_BYTES, |found| {
                let entry = match &found {
                    pack::Found::Session(session) => {
                        current = of_version(session.as_ref());
                        let (label, flags) = session.as_ref().map_or(("", SESSION_LAYERS), |s| (&s.label, s.flags));
                        mark = pack::session_record(label, flags);
                        return;
                    }
                    pack::Found::Blob { key, at, len } if current || named.contains(key) => {
                        &bytes[*at as usize - BLOB_HEAD..(at + len) as usize]
                    }
                    pack::Found::Item { raw, .. } if current => raw.as_slice(),
                    _ => return,
                };
                if wrote.is_ok() {
                    wrote = out.write_all(&std::mem::take(&mut mark)).and_then(|()| out.write_all(entry));
                }
            })?;
            wrote
        })?;
        drop(view);
        replace_tmp(&tmp, &path)?;
        Ok(gone)
    }

    // Returns a shader's bytes by key from the library or the recordings, or nothing when it is unknown.
    pub fn blob(&self, key: &Key) -> Option<&[u8]> {
        let stored = |span: &Span| self.stored.as_ref().and_then(|view| span.of(view.bytes()));
        let library = match self.blobs.get(key) {
            Some(Blob::Fresh(bytes)) => Some(bytes.as_slice()),
            Some(Blob::Stored(span)) => stored(span),
            None => self.spare.get(key).and_then(stored),
        };
        library.or_else(|| {
            let (pack, span) = self.recorded.get(key)?;
            span.of(self.packs.get(*pack)?.bytes())
        })
    }

    // Saves library.pack and the file notes, writing only what changed.
    pub fn save(&mut self) -> Result<(), String> {
        if self.blobs_changed {
            self.save_blobs().map_err(|e| e.to_string())?;
            self.blobs_changed = false;
            let saved = self.stored.as_ref().map(|view| view.bytes().len() as u64);
            self.index_changed |= saved != self.index.library;
            self.index.library = saved;
        }
        if self.index_changed {
            let index = serde_json::to_vec(&self.index).map_err(|e| e.to_string())?;
            write_atomic(&self.dir.join(INDEX_FILE), &index).map_err(|e| e.to_string())?;
            self.index_changed = false;
        }
        Ok(())
    }

    // Returns the shader groups from the game files followed by those from recordings.
    pub(super) fn groups(&self) -> Vec<Vec<Key>> {
        let mut groups = self.file_groups();
        groups.extend(self.recorded_groups());
        groups
    }

    // Returns the shader groups read from the game files.
    pub(super) fn file_groups(&self) -> Vec<Vec<Key>> {
        let files = self.index.files.values().flat_map(|e| e.groups.iter());
        files.map(|g| g.iter().map(|k| k.0).collect()).collect()
    }

    // Returns the keys of every recorded shader.
    pub(super) fn recorded_keys(&self) -> HashSet<Key> {
        self.recorded_order.iter().copied().collect()
    }

    // Returns recorded shaders not used only by Direct3D 12 or Vulkan pipelines, in groups of 128.
    pub(super) fn recorded_groups(&self) -> Vec<Vec<Key>> {
        let (mut d3d12, mut d3d11) = (HashSet::new(), HashSet::new());
        for item in self.pipelines.iter().chain(&self.vulkan) {
            match item {
                Record::Graphics12(_) | Record::Compute12(_) | Record::State12(_) => d3d12.extend(item.keys()),
                Record::VkGraphics(_) | Record::VkCompute(_) => d3d12.extend(item.keys()),
                Record::Layout11(_) => d3d11.extend(item.keys()),
                _ => {}
            }
        }
        let d3d11_shader = |key: &&Key| !d3d12.contains(*key) || d3d11.contains(*key);
        let keys: Vec<Key> = self.recorded_order.iter().filter(d3d11_shader).copied().collect();
        keys.chunks(RECORDED_GROUP).map(<[Key]>::to_vec).collect()
    }

    // Returns the game's id, taken from its folder name, for the logs.
    pub(super) fn game(&self) -> String {
        self.dir.file_name().unwrap_or_default().to_string_lossy().into_owned()
    }

    // Returns the recorded and shared pipelines, this PC's own first.
    pub(super) fn pipelines(&self) -> &[Record<'static>] {
        &self.pipelines
    }

    // Returns the recorded Vulkan pipelines.
    pub(super) fn vulkan_pipelines(&self) -> &[Record<'static>] {
        &self.vulkan
    }

    // Returns how many of the pipelines were recorded on this PC.
    pub(super) fn own_pipelines(&self) -> usize {
        self.own
    }

    // Returns the recorded Direct3D 11 input layouts.
    pub(super) fn layouts(&self) -> &[Layout11] {
        &self.layouts
    }
}

// ------------ Saving library.pack ------------
// New shaders are added to the end of library.pack, also while a long read goes on, and dropped ones stay as dead space
// until it passes a third of the file; the notes record its length, and on load what lies past it must match its key.
impl Library {
    // Saves new shaders by adding them to library.pack, or rewrites it when it is damaged or too much is dead.
    fn save_blobs(&mut self) -> std::io::Result<()> {
        let mut fresh: Vec<Key> =
            self.blobs.iter().filter(|(_, blob)| matches!(blob, Blob::Fresh(_))).map(|(key, _)| *key).collect();
        fresh.sort();
        let adding: usize = fresh.iter().filter_map(|key| self.blob(key)).map(|bytes| BLOB_HEAD + bytes.len()).sum();
        let live: usize = self.stored_spans().map(|span| BLOB_HEAD + span.len).sum();
        let end = self.stored_end();
        let on_disk = std::fs::metadata(self.dir.join(LIBRARY_FILE)).map_or(0, |meta| meta.len());
        let whole = |bytes: &[u8]| bytes.len() == end && bytes.starts_with(&pack::header());
        match self.stored.as_ref().is_some_and(|view| whole(view.bytes())) && on_disk == end as u64 {
            true if !compacts(end, live, adding) => self.append_blobs(&fresh, end),
            _ => self.rewrite_blobs(),
        }
    }

    // Returns where each live shader lies in the stored library.pack.
    fn stored_spans(&self) -> impl Iterator<Item = Span> + '_ {
        self.blobs.values().filter_map(|blob| match blob {
            Blob::Stored(span) => Some(*span),
            Blob::Fresh(_) => None,
        })
    }

    // Returns where the last stored shader in library.pack ends, or the header's end when there is none.
    fn stored_end(&self) -> usize {
        let end = self.stored_spans().chain(self.spare.values().copied()).map(|span| span.at + span.len).max();
        end.unwrap_or(pack::HEADER_LEN)
    }

    // Adds the shaders held in memory to library.pack during a long read, returning its new length or nothing.
    fn park(&mut self, fresh: &mut Fresh) -> std::io::Result<Option<u64>> {
        let path = self.dir.join(LIBRARY_FILE);
        if self.stored.is_none() && self.blobs.is_empty() && self.spare.is_empty() && !path.exists() {
            write_atomic(&path, &pack::header())?;
            self.stored = View::open(&path).ok();
        }
        let end = self.stored_end();
        let on_disk = std::fs::metadata(&path).map_or(0, |meta| meta.len());
        let whole = |bytes: &[u8]| bytes.len() == end && bytes.starts_with(&pack::header());
        if !self.stored.as_ref().is_some_and(|view| whole(view.bytes())) || on_disk != end as u64 {
            return Ok(None);
        }
        let mut keys: Vec<Key> = fresh.blobs.keys().copied().collect();
        keys.sort();
        let file = retry_while_locked(|| std::fs::OpenOptions::new().append(true).open(&path))?;
        let mut out = BufWriter::with_capacity(WRITE_BUFFER, file);
        let (mut spans, mut at) = (Vec::with_capacity(keys.len()), end);
        for key in &keys {
            let bytes = &fresh.blobs[key];
            pack::write_blob(&mut out, key, bytes)?;
            spans.push(Span { at: at + BLOB_HEAD, len: bytes.len() });
            at += BLOB_HEAD + bytes.len();
        }
        out.into_inner().map_err(std::io::IntoInnerError::into_error)?.sync_data()?;
        if let Ok(view) = View::open(&path) {
            self.stored = Some(view);
        }
        if self.stored.as_ref().map(|view| view.bytes().len()) != Some(at) {
            return Err(std::io::Error::other(format!("{} could not be read back", path.display())));
        }
        for (key, span) in keys.into_iter().zip(spans) {
            fresh.blobs.remove(&key);
            self.spare.insert(key, span);
        }
        fresh.bytes = 0;
        Ok(Some(at as u64))
    }

    // Adds new shaders to the end of library.pack and checks the file reads back at its new length.
    fn append_blobs(&mut self, keys: &[Key], end: usize) -> std::io::Result<()> {
        if keys.is_empty() {
            return Ok(());
        }
        let path = self.dir.join(LIBRARY_FILE);
        let file = retry_while_locked(|| std::fs::OpenOptions::new().append(true).open(&path))?;
        let mut out = BufWriter::with_capacity(WRITE_BUFFER, file);
        let (mut spans, mut at) = (Vec::with_capacity(keys.len()), end);
        for key in keys {
            let bytes = self.blob(key).ok_or_else(|| std::io::Error::other("a new shader could not be read"))?;
            pack::write_blob(&mut out, key, bytes)?;
            spans.push(Span { at: at + BLOB_HEAD, len: bytes.len() });
            at += BLOB_HEAD + bytes.len();
        }
        out.into_inner().map_err(std::io::IntoInnerError::into_error)?.sync_data()?;
        self.stored = View::open(&path).ok();
        self.read_back(&path, at, keys.iter().copied().zip(spans))
    }

    // Writes library.pack again with only the live shaders.
    fn rewrite_blobs(&mut self) -> std::io::Result<()> {
        let path = self.dir.join(LIBRARY_FILE);
        let mut keys: Vec<Key> = self.blobs.keys().copied().collect();
        keys.sort();
        let mut spans = Vec::with_capacity(keys.len());
        let tmp = write_tmp(&path, WRITE_BUFFER, |out| {
            out.write_all(&pack::header())?;
            let mut at = pack::HEADER_LEN;
            for key in &keys {
                let bytes = self.blob(key).ok_or_else(|| std::io::Error::other("a saved shader could not be read"))?;
                pack::write_blob(out, key, bytes)?;
                spans.push(Span { at: at + BLOB_HEAD, len: bytes.len() });
                at += BLOB_HEAD + bytes.len();
            }
            Ok(())
        })?;
        let end = spans.last().map_or(pack::HEADER_LEN, |span| span.at + span.len);
        self.stored = None;
        let replaced = replace_tmp(&tmp, &path);
        self.stored = View::open(&path).ok();
        replaced?;
        self.spare.clear();
        self.read_back(&path, end, keys.into_iter().zip(spans))
    }

    // Checks library.pack has the expected length and marks the saved shaders as stored there.
    fn read_back(&mut self, path: &Path, end: usize, saved: impl Iterator<Item = (Key, Span)>) -> std::io::Result<()> {
        if self.stored.as_ref().map(|view| view.bytes().len()) != Some(end) {
            self.stored = None;
            return Err(std::io::Error::other(format!("{} could not be read back", path.display())));
        }
        for (key, span) in saved {
            self.blobs.insert(key, Blob::Stored(span));
        }
        Ok(())
    }
}

// Tells whether dead space in library.pack has passed a third of it, so it is written again.
fn compacts(end: usize, live: usize, adding: usize) -> bool {
    let dead = end.saturating_sub(pack::HEADER_LEN + live);
    dead * DEAD_PARTS > end + adding - pack::HEADER_LEN
}

// Returns the recorded packs to read, adding the shared pack when it is used.
fn recorded_files(use_shared: bool) -> &'static [&'static str] {
    match use_shared {
        true => &[RECORDING_FILE, SHARED_FILE],
        false => &[RECORDING_FILE],
    }
}

// Finds the shaders stored in library.pack, checking keys only for what lies past the noted length.
fn stored_blobs(bytes: &[u8], trusted: Option<usize>) -> HashMap<Key, Span> {
    let Ok((records, _)) = pack::parse_lenient(bytes) else {
        return HashMap::new();
    };
    let sound = |key: &Key, blob: &[u8], span: Span| {
        trusted.is_none_or(|len| span.at + span.len <= len) || key_of(blob) == *key
    };
    records
        .into_iter()
        .filter_map(|record| match record {
            Record::Blob { key, bytes: blob } => {
                let span = Span::within(bytes, blob);
                sound(&key, blob, span).then_some((key, span))
            }
            _ => None,
        })
        .collect()
}

// ------------ Reading Game Files ------------
// Only new or changed files are read, new shaders parked in library.pack and the notes saved as it goes; an unreadable
// file or folder keeps its notes, a non-Unity file's change alone isn't saved, and without a reader recordings count.

struct ReadProgress<'a> {
    data_dir: &'a Path,
    unlisted: &'a [String],
    since: Instant,
    parking: bool,
    noting: bool,
    unsaved: bool,
    trusted: Option<u64>,
}

impl Library {
    // Forgets the shaders from game files and reads only the recordings again, for games without a reader.
    pub fn refresh_recorded(&mut self) -> ScanReport {
        self.index = fresh_index();
        self.blobs.clear();
        self.spare.clear();
        self.stored = None;
        self.load_recording();
        ScanReport::default()
    }

    // Reads only new or changed game files for shaders, saving progress as it goes, and reports what it found.
    pub fn refresh(
        &mut self,
        data_dir: &Path,
        cancel: &AtomicBool,
        mut progress: impl FnMut(usize, usize),
    ) -> Result<ScanReport, String> {
        let (files, unlisted) = unity::candidate_files(data_dir);
        let Some(unlisted_names) = unlisted_folders(&unlisted, data_dir) else {
            let why = unlisted.first().map_or_else(String::new, |(_, why)| why.clone());
            return Err(format!("the game's data folder couldn't be read: {why}"));
        };
        let mut report = ScanReport {
            files: files.len(),
            unreadable_folders: unlisted_names.iter().cloned().zip(unlisted.into_iter().map(|(_, why)| why)).collect(),
            ..ScanReport::default()
        };
        let mut next = fresh_index();
        let mut fresh = Fresh::default();
        let (mut cancelled_at, mut changed) = (None, false);
        let unread = self.index.version != INDEX_VERSION;
        let mut read = ReadProgress {
            data_dir,
            unlisted: &unlisted_names,
            since: Instant::now(),
            parking: true,
            noting: true,
            unsaved: unread,
            trusted: self.index.library,
        };
        for (i, path) in files.iter().enumerate() {
            if cancel.load(Ordering::Relaxed) {
                cancelled_at = Some(i);
                break;
            }
            progress(i, files.len());
            let rel = relative_name(path, data_dir);
            let meta = std::fs::metadata(path);
            let (entry, other) = match self.note_file(&rel, meta, path, cancel, &mut fresh, &mut report) {
                Noted::Entry(entry) => (Some(entry), false),
                Noted::Other(entry) => (Some(entry), true),
                Noted::Unnoted => (None, false),
                Noted::Stopped => {
                    cancelled_at = Some(i);
                    break;
                }
            };
            let change = noted_change(self.index.files.get(&rel), entry.as_ref(), other);
            (changed, read.unsaved) = (changed || change, read.unsaved || change);
            if let Some(entry) = entry {
                next.files.insert(rel, entry);
            }
            self.checkpoint(&mut read, &mut fresh, &next, &files[i + 1..]);
        }
        if let Some(at) = cancelled_at {
            self.keep_unreached(&mut next, &files[at..], data_dir);
        } else {
            progress(files.len(), files.len());
        }
        self.keep_unlisted(&mut next, &unlisted_names);
        self.load_recording();
        let had = self.blobs.len();
        let wanted: HashSet<Key> = next.files.values().flat_map(|e| e.groups.iter().flatten()).map(|k| k.0).collect();
        let mut blobs = HashMap::with_capacity(wanted.len());
        let mut kept = 0;
        for key in &wanted {
            kept += usize::from(self.blobs.contains_key(key));
            let stored = self.blobs.remove(key).or_else(|| self.spare.remove(key).map(Blob::Stored));
            if let Some(blob) = stored.or_else(|| fresh.blobs.remove(key).map(Blob::Fresh)) {
                blobs.insert(*key, blob);
            }
        }
        for (key, blob) in self.blobs.drain() {
            if let Blob::Stored(span) = blob {
                self.spare.insert(key, span);
            }
        }
        report.containers = blobs.len();
        report.with_shaders = next.files.values().filter(|e| e.state == FileState::Shaders).count();
        report.objects = next.files.values().map(|e| e.groups.len()).sum();
        report.blobs_changed = blobs.len() != had || kept != blobs.len();
        let vanished =
            self.index.files.iter().any(|(rel, old)| !next.files.contains_key(rel) && old.state != FileState::Empty);
        report.index_changed = changed || vanished || (unread && !next.files.is_empty());
        self.blobs_changed |= report.blobs_changed;
        self.index_changed |= report.index_changed;
        next.library = self.index.library;
        self.index = next;
        self.blobs = blobs;
        if cancelled_at.is_some() {
            return Err(CANCELLED.into());
        }
        Ok(report)
    }

    // Notes one game file, reusing its note when unchanged and reading it for shaders otherwise.
    fn note_file(
        &self,
        rel: &str,
        meta: std::io::Result<std::fs::Metadata>,
        path: &Path,
        cancel: &AtomicBool,
        fresh: &mut Fresh,
        report: &mut ScanReport,
    ) -> Noted {
        let previous = self.index.files.get(rel);
        let kept = || previous.cloned().map_or(Noted::Unnoted, Noted::Entry);
        let meta = match meta {
            Ok(meta) => meta,
            Err(e) => {
                report.fail(rel, e.to_string());
                return kept();
            }
        };
        let (size, mtime) = (meta.len(), mtime_ms(&meta));
        let known = previous
            .filter(|e| e.size == size && e.mtime == mtime)
            .filter(|e| e.groups.iter().flatten().all(|k| self.blobs.contains_key(&k.0)));
        if let Some(entry) = known {
            report.unreadable += usize::from(entry.state == FileState::Unreadable);
            return Noted::Entry(entry.clone());
        }
        report.read += 1;
        let (state, groups) = match unity::scan_file(path, cancel) {
            FileShaders::Shaders(groups) => (FileState::Shaders, self.keyed(groups, fresh)),
            FileShaders::NoShaders => (FileState::Empty, Vec::new()),
            FileShaders::NotUnity => {
                return Noted::Other(FileEntry { size, mtime, state: FileState::Empty, groups: Vec::new() })
            }
            FileShaders::Unreadable(why) => {
                report.skip(rel, why);
                (FileState::Unreadable, Vec::new())
            }
            FileShaders::Failed(why) => {
                report.fail(rel, why);
                return kept();
            }
            FileShaders::Stopped => return Noted::Stopped,
        };
        Noted::Entry(FileEntry { size, mtime, state, groups })
    }

    // Turns a file's shader groups into keys, holding any new shaders until they are saved.
    fn keyed(&self, groups: Vec<unity::Group>, fresh: &mut Fresh) -> Vec<Vec<HexKey>> {
        let mut keyed = Vec::with_capacity(groups.len());
        for group in groups {
            let mut keys = Vec::with_capacity(group.len());
            for bytes in group {
                let key = key_of(&bytes);
                keys.push(HexKey(key));
                if !self.blobs.contains_key(&key) && !self.spare.contains_key(&key) {
                    fresh.add(key, bytes);
                }
            }
            keyed.push(keys);
        }
        keyed
    }

    // Keeps the notes of files inside folders that could not be listed.
    fn keep_unlisted(&self, next: &mut FileIndex, folders: &[String]) {
        for (rel, entry) in &self.index.files {
            if under_any(rel, folders) && !next.files.contains_key(rel) {
                next.files.insert(rel.clone(), entry.clone());
            }
        }
    }

    // Keeps the notes of files a stopped read did not reach.
    fn keep_unreached(&self, next: &mut FileIndex, rest: &[PathBuf], data_dir: &Path) {
        for path in rest {
            let rel = relative_name(path, data_dir);
            if let Some(entry) = self.index.files.get(&rel) {
                next.files.insert(rel, entry.clone());
            }
        }
    }

    // Parks new shaders when memory fills or a minute passes, and saves the read's progress.
    fn checkpoint(&mut self, read: &mut ReadProgress, fresh: &mut Fresh, next: &FileIndex, rest: &[PathBuf]) {
        let full = read.parking && fresh.bytes >= self.park_at;
        if !full && read.since.elapsed() < PARK_EVERY {
            return;
        }
        read.since = Instant::now();
        if read.parking && fresh.bytes > 0 {
            match self.park(fresh) {
                Ok(Some(len)) => read.trusted = Some(len),
                Ok(None) => read.parking = false,
                Err(e) => {
                    log::warn!("shaders: {}: new shaders stay in memory until the read ends: {e}", self.game());
                    read.parking = false;
                }
            }
        }
        if read.noting && read.unsaved {
            match self.note_progress(read, next, rest) {
                Ok(()) => read.unsaved = false,
                Err(e) => {
                    log::warn!("shaders: {}: the read's progress couldn't be saved: {e}", self.game());
                    read.noting = false;
                }
            }
        }
    }

    // Saves the file notes as they stand mid-read, keeping those for files not reached yet.
    fn note_progress(&self, read: &ReadProgress, next: &FileIndex, rest: &[PathBuf]) -> Result<(), String> {
        let mut index = FileIndex { files: next.files.clone(), library: read.trusted, ..fresh_index() };
        self.keep_unreached(&mut index, rest, read.data_dir);
        self.keep_unlisted(&mut index, read.unlisted);
        let bytes = serde_json::to_vec(&index).map_err(|e| e.to_string())?;
        write_atomic(&self.dir.join(INDEX_FILE), &bytes).map_err(|e| e.to_string())
    }
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::*;

    // ------------ Shader Library Tests ------------
    // Reading game files once and parking their shaders as it goes, the notes, the mapped library.pack with its
    // appends, compaction and cut tails, the recording's marks and counts, and driver cache units.

    #[test]
    fn a_cancelled_refresh_keeps_the_files_it_noted_so_the_next_one_resumes() {
        let dir = std::env::temp_dir().join(format!("peebify-shader-cancel-{}", std::process::id()));
        let data = dir.join("data");
        std::fs::create_dir_all(&data).unwrap();
        for name in ["level0", "level1", "level2", "level3"] {
            std::fs::write(data.join(name), [7u8; 40]).unwrap();
        }
        let cancel = AtomicBool::new(false);
        let mut library = Library::load(&dir, true);
        let stopped = library.refresh(&data, &cancel, |done, _| {
            if done == 2 {
                cancel.store(true, Ordering::Relaxed);
            }
        });
        assert_eq!(stopped.err().as_deref(), Some(CANCELLED));
        assert_eq!(library.index.files.len(), 3, "the files read before the stop are kept");
        library.save().unwrap();

        let mut resumed = Library::load(&dir, true);
        let report = resumed.refresh(&data, &AtomicBool::new(false), |_, _| {}).unwrap();
        assert_eq!((report.files, report.read), (4, 1), "only the file after the stop is read");

        let stop_now = AtomicBool::new(true);
        assert!(resumed.refresh(&data, &stop_now, |_, _| {}).is_err());
        assert_eq!(resumed.index.files.len(), 4, "a stop before any file keeps what was known");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_refresh_that_read_files_again_rewrites_only_the_notes_when_no_shader_changed() {
        let dir = std::env::temp_dir().join(format!("peebify-shader-changed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let data = dir.join("data");
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(data.join("level0"), unity_without_shaders(40)).unwrap();
        let mut library = Library::load(&dir, true);
        let first = library.refresh(&data, &AtomicBool::new(false), |_, _| {}).unwrap();
        assert!(first.index_changed && !first.blobs_changed);
        library.save().unwrap();
        assert!(dir.join(INDEX_FILE).exists() && !dir.join(LIBRARY_FILE).exists());

        std::fs::write(data.join("level0"), unity_without_shaders(41)).unwrap();
        let mut again = Library::load(&dir, true);
        let second = again.refresh(&data, &AtomicBool::new(false), |_, _| {}).unwrap();
        assert_eq!(second.read, 1);
        assert!(second.index_changed && !second.blobs_changed, "a re-read file with the same shaders");
        let third = again.refresh(&data, &AtomicBool::new(false), |_, _| {}).unwrap();
        assert!(!third.index_changed && !third.blobs_changed);

        again.blobs.insert([3; 20], Blob::Fresh(vec![1, 2, 3]));
        again.blobs_changed = true;
        again.index_changed = false;
        std::fs::remove_file(dir.join(INDEX_FILE)).unwrap();
        again.save().unwrap();
        assert!(
            dir.join(LIBRARY_FILE).exists() && dir.join(INDEX_FILE).exists(),
            "the notes record library.pack's length"
        );
        assert!(!again.blobs_changed);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn unity_without_shaders(len: u32) -> Vec<u8> {
        let mut file = vec![0u8; len as usize];
        file[4..8].copy_from_slice(&len.to_be_bytes());
        file[8..12].copy_from_slice(&17u32.to_be_bytes());
        file
    }

    fn note(library: &mut Library, keys: &[Key]) {
        let groups = vec![keys.iter().map(|key| HexKey(*key)).collect()];
        let entry = FileEntry { size: 40, mtime: 7, state: FileState::Shaders, groups };
        let saved = library.index.library;
        library.index = FileIndex { files: [("level0".to_string(), entry)].into(), library: saved, ..fresh_index() };
        library.index_changed = true;
    }

    fn add(library: &mut Library, shaders: &[(Key, Vec<u8>)]) {
        for (key, bytes) in shaders {
            library.blobs.insert(*key, Blob::Fresh(bytes.clone()));
        }
        let keys: Vec<Key> = library.blobs.keys().copied().collect();
        note(library, &keys);
        library.blobs_changed = true;
    }

    fn drop_blob(library: &mut Library, key: &Key) {
        if let Some(Blob::Stored(span)) = library.blobs.remove(key) {
            library.spare.insert(*key, span);
        }
        let keys: Vec<Key> = library.blobs.keys().copied().collect();
        note(library, &keys);
        library.blobs_changed = true;
    }

    fn encoded(shaders: &[(Key, Vec<u8>)]) -> Vec<u8> {
        shaders.iter().flat_map(|(key, bytes)| pack::encode(&Record::Blob { key: *key, bytes })).collect()
    }

    #[test]
    fn saved_shaders_are_read_back_from_the_mapped_pack_and_only_a_changed_set_writes_it() {
        let dir = std::env::temp_dir().join(format!("peebify-shader-spans-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let shaders: Vec<(Key, Vec<u8>)> = (1u8..=3).map(|b| ([b; 20], vec![b; 40 * b as usize])).collect();
        let mut library = Library::load(&dir, true);
        add(&mut library, &shaders);
        library.save().unwrap();
        assert!(library.blobs.values().all(|blob| matches!(blob, Blob::Stored(_))), "nothing stays in memory");
        for (key, bytes) in &shaders {
            assert_eq!(library.blob(key), Some(&bytes[..]));
        }
        let whole = [pack::header(), encoded(&shaders)].concat();
        assert_eq!(std::fs::read(dir.join(LIBRARY_FILE)).unwrap(), whole);
        assert_eq!(library.index.library, Some(whole.len() as u64));

        let mut again = Library::load(&dir, true);
        assert_eq!(again.blobs, library.blobs, "loaded as the same spans");
        assert_eq!(again.blob(&shaders[2].0), Some(&shaders[2].1[..]));
        let stamp = std::fs::metadata(dir.join(LIBRARY_FILE)).unwrap().modified().unwrap();
        again.index_changed = true;
        again.save().unwrap();
        assert_eq!(std::fs::metadata(dir.join(LIBRARY_FILE)).unwrap().modified().unwrap(), stamp, "only the notes");
        drop_blob(&mut again, &shaders[0].0);
        add(&mut again, &[([9; 20], b"new".to_vec())]);
        again.save().unwrap();
        assert_eq!((again.blob(&shaders[1].0), again.blob(&[9; 20])), (Some(&shaders[1].1[..]), Some(&b"new"[..])));
        let appended = [whole, encoded(&[([9; 20], b"new".to_vec())])].concat();
        assert_eq!(std::fs::read(dir.join(LIBRARY_FILE)).unwrap(), appended, "the new shader is added at the end");
        assert_eq!(again.index.library, Some(appended.len() as u64));
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2, "library.pack and files.json, no temp file");

        let reloaded = Library::load(&dir, true);
        assert_eq!(reloaded.blobs.len(), 3, "the shaders the notes name");
        assert_eq!(
            reloaded.blob(&shaders[0].0),
            Some(&shaders[0].1[..]),
            "a dropped shader is still read until compacted"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_library_a_third_dead_is_written_again_with_only_its_live_shaders() {
        let dir = std::env::temp_dir().join(format!("peebify-shader-compact-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let shaders: Vec<(Key, Vec<u8>)> = (1u8..=3).map(|b| ([b; 20], vec![b; 40])).collect();
        let mut library = Library::load(&dir, true);
        add(&mut library, &shaders);
        library.save().unwrap();
        drop_blob(&mut library, &shaders[0].0);
        library.save().unwrap();
        let whole = [pack::header(), encoded(&shaders)].concat();
        assert_eq!(std::fs::read(dir.join(LIBRARY_FILE)).unwrap(), whole, "a third dead, nothing new: left alone");
        drop_blob(&mut library, &shaders[1].0);
        library.save().unwrap();
        assert_eq!(std::fs::read(dir.join(LIBRARY_FILE)).unwrap(), [pack::header(), encoded(&shaders[2..])].concat());
        assert!(library.spare.is_empty() && library.blob(&shaders[0].0).is_none());
        assert_eq!(library.blob(&shaders[2].0), Some(&shaders[2].1[..]));
        let again = Library::load(&dir, true);
        assert_eq!((again.blobs.len(), again.spare.len()), (1, 0));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn dead_space_compacts_past_a_third_of_the_file_it_would_make() {
        let head = pack::HEADER_LEN;
        assert!(!compacts(head, 0, 0), "an empty library");
        assert!(!compacts(head + 300, 200, 0), "exactly a third dead");
        assert!(compacts(head + 300, 199, 0));
        assert!(!compacts(head + 300, 199, 100), "new shaders make the dead share smaller");
        assert!(compacts(head + 1000, 0, 0), "nothing live");
    }

    #[test]
    fn an_interrupted_append_leaves_a_readable_library_that_the_next_save_writes_whole() {
        let dir = std::env::temp_dir().join(format!("peebify-shader-torn-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let shaders: Vec<(Key, Vec<u8>)> = [b"one".to_vec(), b"two".to_vec(), b"three".to_vec()]
            .into_iter()
            .map(|bytes| (key_of(&bytes), bytes))
            .collect();
        let mut library = Library::load(&dir, true);
        add(&mut library, &shaders[..2]);
        library.save().unwrap();
        drop(library);
        let path = dir.join(LIBRARY_FILE);
        let whole = std::fs::read(&path).unwrap();
        let cut = encoded(&shaders[2..]);
        std::fs::write(&path, [&whole[..], &cut[..cut.len() - 2]].concat()).unwrap();

        let mut torn = Library::load(&dir, true);
        assert_eq!((torn.blob(&shaders[0].0), torn.blob(&shaders[1].0)), (Some(&b"one"[..]), Some(&b"two"[..])));
        assert_eq!(torn.blob(&shaders[2].0), None);
        add(&mut torn, &shaders[2..]);
        torn.save().unwrap();
        let mut sorted = shaders.clone();
        sorted.sort();
        assert_eq!(std::fs::read(&path).unwrap(), [pack::header(), encoded(&sorted)].concat(), "the cut tail is gone");
        drop(torn);

        let committed = std::fs::read(&path).unwrap();
        let zeroed = pack::encode(&Record::Blob { key: key_of(b"four"), bytes: &[0; 4] });
        let landed = encoded(&[(key_of(b"five"), b"five".to_vec())]);
        std::fs::write(&path, [&committed[..], &zeroed[..], &landed[..]].concat()).unwrap();
        let after_power_cut = Library::load(&dir, true);
        assert_eq!(after_power_cut.blob(&key_of(b"four")), None, "past the noted length, a shader must match its key");
        assert_eq!(after_power_cut.blob(&key_of(b"five")), Some(&b"five"[..]));
        assert_eq!(after_power_cut.blob(&shaders[2].0), Some(&b"three"[..]));
        let unnoted = stored_blobs(&[&committed[..], &zeroed[..]].concat(), None);
        assert!(unnoted.contains_key(&key_of(b"four")), "notes from before the length was kept trust the whole file");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_library_pack_cut_short_keeps_the_shaders_before_the_cut() {
        let dir = std::env::temp_dir().join(format!("peebify-shader-cut-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let shaders: Vec<(Key, Vec<u8>)> = (1u8..=3).map(|b| ([b; 20], vec![b; 40])).collect();
        let mut library = Library::load(&dir, true);
        for (key, bytes) in &shaders {
            library.blobs.insert(*key, Blob::Fresh(bytes.clone()));
        }
        library.blobs_changed = true;
        library.save().unwrap();
        drop(library);
        let path = dir.join(LIBRARY_FILE);
        let whole = std::fs::read(&path).unwrap();
        std::fs::write(&path, &whole[..whole.len() - 10]).unwrap();
        let cut = Library::load(&dir, true);
        assert_eq!(cut.blob(&shaders[0].0), Some(&shaders[0].1[..]));
        assert_eq!(cut.blob(&shaders[1].0), Some(&shaders[1].1[..]));
        assert_eq!(cut.blob(&shaders[2].0), None, "only the shader that was cut is read from the game's files again");
        drop(cut);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_failed_streamed_write_leaves_the_old_file_and_no_temp_behind() {
        let dir = std::env::temp_dir().join(format!("peebify-shader-failed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("warm.pack");
        write_streamed(&path, |out| out.write_all(b"old")).unwrap();
        let failed = write_streamed(&path, |out| {
            out.write_all(b"half of the new")?;
            Err(std::io::Error::other("the disk is full"))
        });
        assert_eq!(failed.unwrap_err().to_string(), "the disk is full");
        assert_eq!(std::fs::read(&path).unwrap(), b"old");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_write_waits_out_a_short_lock_on_the_file_it_replaces() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = std::env::temp_dir().join(format!("peebify-shader-locked-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("state.json");
        write_atomic(&path, b"one").unwrap();
        let held = std::fs::OpenOptions::new().read(true).share_mode(1).open(&path).unwrap();
        let release = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(300));
            drop(held);
        });
        write_atomic(&path, b"two").unwrap();
        release.join().unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"two");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "no temp file is left");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_atomic_write_leaves_the_file_and_no_temp_behind() {
        let dir = std::env::temp_dir().join(format!("peebify-shader-write-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("state.json");
        write_atomic(&path, b"one").unwrap();
        write_atomic(&path, b"two").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"two");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        assert_ne!(writer_tmp(&path), path.with_extension("json.tmp"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_session_mark_starts_or_extends_the_recording_and_alone_is_not_a_recording() {
        let dir = std::env::temp_dir().join(format!("peebify-shader-mark-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert!(Library::mark_session(&dir, "1.0", 0).unwrap());
        let mark = pack::session_record("1.0", 0);
        assert_eq!(std::fs::read(dir.join(RECORDING_FILE)).unwrap(), [pack::header(), mark.clone()].concat());
        assert!(!Library::has_recorded_shaders(&dir, true), "a header and a mark hold no shader");

        let mut file = std::fs::read(dir.join(RECORDING_FILE)).unwrap();
        file.extend(pack::encode(&Record::Blob { key: [4; 20], bytes: b"DXBC" }));
        let whole = file.len();
        file.extend(&pack::encode(&Record::Blob { key: [5; 20], bytes: b"cut" })[..7]);
        std::fs::write(dir.join(RECORDING_FILE), &file).unwrap();
        assert!(Library::has_recorded_shaders(&dir, true));
        assert!(Library::mark_session(&dir, "", pack::SESSION_LAYERS).unwrap());
        let after = std::fs::read(dir.join(RECORDING_FILE)).unwrap();
        assert_eq!(
            after,
            [&file[..whole], &pack::session_record("", pack::SESSION_LAYERS)].concat(),
            "the cut tail goes"
        );
        let counted = pack_counted(&dir.join(RECORDING_FILE));
        assert_eq!((counted.shaders, counted.good), (1, after.len() as u64));

        std::fs::write(dir.join(RECORDING_FILE), b"someone's work").unwrap();
        assert!(!Library::mark_session(&dir, "1.0", 0).unwrap(), "the recorder sets an unreadable file aside itself");
        assert_eq!(std::fs::read(dir.join(RECORDING_FILE)).unwrap(), b"someone's work");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_new_game_version_keeps_only_its_own_sessions_and_the_shaders_their_pipelines_name() {
        use peebify_helpers::shaders::d3d12::ComputePso;
        let dir = std::env::temp_dir().join(format!("peebify-shader-version-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(RECORDING_FILE);
        let blob = |key: u8| pack::encode(&Record::Blob { key: [key; 20], bytes: &[key; 9] });
        let pso = |cs: u8| {
            pack::encode(&Record::Compute12(ComputePso {
                root_signature: [9; 20],
                shader: [cs; 20],
                node_mask: 0,
                flags: 0,
            }))
        };
        let mark = |label: &str, flags: u8| pack::session_record(label, flags);
        let (unmarked, layered) = ([blob(1), blob(2)].concat(), [blob(9), blob(3), pso(3)].concat());
        let own = [blob(4), pso(2), pso(4)].concat();
        let file =
            [pack::header(), unmarked, mark("3.8.0", SESSION_LAYERS), layered, mark("4.0.0", 0), own.clone()].concat();
        std::fs::write(&path, &file).unwrap();

        assert_eq!(Library::keep_version(&dir, "4.0.0").unwrap(), 3, "two shaders and a pipeline were older");
        let kept = [pack::header(), blob(2), mark("3.8.0", SESSION_LAYERS), blob(9), mark("4.0.0", 0), own].concat();
        assert_eq!(std::fs::read(&path).unwrap(), kept, "an older shader stays under the session that recorded it");
        assert_eq!(Library::keep_version(&dir, "4.0.0").unwrap(), 0, "a second look finds nothing");
        assert_eq!(std::fs::read(&path).unwrap(), kept);

        assert!(pack_counted(&path).shaders > 0 && count_path(&path).exists());
        assert_eq!(Library::keep_version(&dir, "4.1.0").unwrap(), 5);
        assert!(!path.exists(), "nothing of the new version is recorded yet");
        assert!(!count_path(&path).exists(), "its count goes with it");
        assert_eq!(Library::keep_version(&dir, "4.1.0").unwrap(), 0, "a game without a recording is fine");
        std::fs::write(&path, b"someone's work").unwrap();
        assert_eq!(Library::keep_version(&dir, "4.1.0").unwrap(), 0);
        assert_eq!(std::fs::read(&path).unwrap(), b"someone's work", "an unreadable file is left to the recorder");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_growing_pack_is_counted_on_from_where_it_ended_and_a_replaced_or_cut_one_from_the_start() {
        let dir = std::env::temp_dir().join(format!("peebify-shader-grown-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(RECORDING_FILE);
        let whole = |path: &Path| {
            let mut counted = Counted::default();
            counted.good = count_walk(File::open(path).unwrap(), &mut counted).unwrap();
            (counted.shaders, counted.pipelines, counted.good)
        };
        let seen = |path: &Path| {
            let counted = pack_counted(path);
            (counted.shaders, counted.pipelines, counted.good)
        };
        let mut file = pack::header();
        file.extend(pack::encode(&Record::Blob { key: [1; 20], bytes: b"DXBC-one" }));
        std::fs::write(&path, &file).unwrap();
        assert_eq!(seen(&path), (1, 0, file.len() as u64));

        file.extend(pack::encode(&Record::Blob { key: [2; 20], bytes: b"DXBC-two" }));
        file.extend(pack::encode(&Record::Vertex { vs: [2; 20] }));
        file.extend(&pack::encode(&Record::Blob { key: [3; 20], bytes: b"cut" })[..9]);
        std::fs::write(&path, &file).unwrap();
        assert_eq!(seen(&path), whole(&path), "the grown part is added to the cached count");
        assert_eq!(seen(&path).0, 2);

        let mut other = pack::header();
        for key in 4..8 {
            other.extend(pack::encode(&Record::Blob { key: [key; 20], bytes: b"DXBC-other-shader" }));
        }
        std::fs::write(&path, &other).unwrap();
        assert_eq!(seen(&path), (4, 0, other.len() as u64), "a bigger file put in its place is read whole");

        std::fs::write(&path, &other[..other.len() / 2]).unwrap();
        assert_eq!(seen(&path), whole(&path), "a cut file is read whole");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_pack_counted_before_a_restart_is_read_again_only_past_where_it_grew() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = std::env::temp_dir().join(format!("peebify-shader-counted-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(RECORDING_FILE);
        let restart = || assert!(PACK_COUNTS.lock().remove(&path).is_some());
        let blob = |key: u8| pack::encode(&Record::Blob { key: [key; 20], bytes: &[key; 40] });
        let file = [pack::header(), blob(1), blob(2), blob(3)].concat();
        std::fs::write(&path, &file).unwrap();
        assert_eq!(pack_counted(&path).shaders, 3);
        let changed = std::fs::metadata(&path).unwrap().modified().unwrap();

        let mut unreadable = file.clone();
        unreadable[..pack::HEADER_LEN].fill(b'x');
        std::fs::write(&path, &unreadable).unwrap();
        File::options().write(true).open(&path).unwrap().set_modified(changed).unwrap();
        restart();
        assert_eq!(pack_counted(&path).shaders, 3, "an unchanged pack is not walked again");

        std::fs::write(&path, [unreadable, blob(4)].concat()).unwrap();
        restart();
        assert_eq!(pack_counted(&path).shaders, 4, "only what was added is walked");

        std::fs::write(&path, [file, blob(5), blob(6)].concat()).unwrap();
        std::fs::write(count_path(&path), b"[1,").unwrap();
        restart();
        assert_eq!(pack_counted(&path).shaders, 5, "a damaged count is taken again from the pack");

        let mut torn = std::fs::read(&path).unwrap();
        let (end, changed) = (torn.len(), std::fs::metadata(&path).unwrap().modified().unwrap());
        torn[end - blob(6).len()..].fill(0);
        std::fs::write(&path, &torn).unwrap();
        File::options().write(true).open(&path).unwrap().set_modified(changed).unwrap();
        restart();
        assert_eq!(pack_counted(&path).shaders, 4, "a pack whose end was lost in a power cut is walked again");

        restart();
        let alone = || File::options().read(true).share_mode(0).open(&path).unwrap();
        let held = alone();
        assert_eq!(pack_counted(&path).shaders, 4, "a pack another program holds keeps its count");
        drop(held);
        restart();
        std::fs::remove_file(count_path(&path)).unwrap();
        let held = alone();
        pack_counted(&path);
        drop(held);
        assert_eq!(pack_counted(&path).shaders, 4, "a pack that could not be read is not kept as empty");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_recorded_and_shared_pipelines_are_counted_apart_from_their_shaders() {
        use peebify_helpers::shaders::d3d12::{state, ComputePso, StateObject, Subobject};
        let dir = std::env::temp_dir().join(format!("peebify-shader-pipelines-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let pso = |cs: u8| {
            Record::Compute12(ComputePso { root_signature: [9; 20], shader: [cs; 20], node_mask: 0, flags: 0 })
        };
        let mut recording = pack::header();
        recording.extend(pack::encode(&Record::Blob { key: [1; 20], bytes: b"DXBC" }));
        recording.extend(pack::encode(&pso(1)));
        recording.extend(pack::encode(&pso(2)));
        std::fs::write(dir.join(RECORDING_FILE), &recording).unwrap();
        assert_eq!(Library::pack_pipelines(&dir), 2);
        std::fs::write(dir.join(SHARED_FILE), [pack::header(), pack::encode(&pso(3))].concat()).unwrap();
        assert_eq!((Library::pack_pipelines(&dir), Library::pack_shaders(&dir, RECORDING_FILE)), (3, 1));
        let pipelines = || pack_counted(&dir.join(SHARED_FILE)).pipelines;
        assert_eq!((pipelines(), Library::ray_tracing_objects(&dir, true)), (1, 0));

        let object = Record::State12(Box::new(StateObject {
            kind: state::RAYTRACING_PIPELINE,
            grows: None,
            subobjects: vec![Subobject::Library { dxil: [5; 20], exports: Vec::new() }],
        }));
        let layout = Record::Layout11(Box::new(Layout11 { vs: [1; 20], input: Vec::new() }));
        let shared = [pack::header(), pack::encode(&pso(3)), pack::encode(&object), pack::encode(&layout)].concat();
        std::fs::write(dir.join(SHARED_FILE), shared).unwrap();
        assert_eq!(pipelines(), 2, "a state object is a pipeline, a vertex layout isn't");
        assert_eq!((Library::ray_tracing_objects(&dir, true), Library::ray_tracing_objects(&dir, false)), (1, 0));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn shared_shaders_count_and_load_only_while_downloading_is_on() {
        use super::super::plan::PlanBudget;
        use peebify_helpers::shaders::d3d12::ComputePso;
        let dir = std::env::temp_dir().join(format!("peebify-shader-shared-off-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let pso = |cs: u8| {
            Record::Compute12(ComputePso { root_signature: [9; 20], shader: [cs; 20], node_mask: 0, flags: 0 })
        };
        let blob = |key: u8, bytes: &[u8]| pack::encode(&Record::Blob { key: [key; 20], bytes });
        let shared = [pack::header(), blob(9, b"root"), blob(2, b"shared"), pack::encode(&pso(2))].concat();
        std::fs::write(dir.join(SHARED_FILE), shared).unwrap();
        assert!(!Library::has_recorded_shaders(&dir, false), "only shared shaders, while downloading is off");
        assert!(Library::has_recorded_shaders(&dir, true));

        let own = [pack::header(), blob(9, b"root"), blob(1, b"own"), pack::encode(&pso(1)), pack::encode(&pso(2))];
        std::fs::write(dir.join(RECORDING_FILE), own.concat()).unwrap();
        let mut off = Library::load(&dir, false);
        off.refresh_recorded();
        assert_eq!((off.pipelines().len(), off.own_pipelines()), (2, 2));
        assert_eq!(off.blob(&[2; 20]), None, "a shader only shared.pack holds");
        assert!(off.groups().iter().flatten().all(|key| *key != [2; 20]), "so no D3D11 plan has it");
        let plan = off.plan_d3d12(None, true, &mut PlanBudget::new(&AtomicBool::new(false))).unwrap();
        assert_eq!(plan.items, vec![pso(1)], "a pipeline missing its shared shader is left out");

        drop(off);
        std::fs::write(dir.join(RECORDING_FILE), own[..4].concat()).unwrap();
        let mut on = Library::load(&dir, true);
        on.refresh_recorded();
        assert_eq!((on.pipelines().len(), on.own_pipelines()), (2, 1), "the recording's pipelines come first");
        assert_eq!(on.blob(&[2; 20]), Some(&b"shared"[..]));
        let plan = on.plan_d3d12(None, true, &mut PlanBudget::new(&AtomicBool::new(false))).unwrap();
        assert_eq!(plan.items, vec![pso(1), pso(2)]);
        drop(on);

        let alone = [pack::header(), blob(9, b"root"), blob(1, b"own"), blob(7, b"alone"), pack::encode(&pso(1))];
        std::fs::write(dir.join(RECORDING_FILE), alone.concat()).unwrap();
        let mut mixed = Library::load(&dir, false);
        mixed.refresh_recorded();
        let d3d11: Vec<Key> = mixed.recorded_groups().into_iter().flatten().collect();
        assert_eq!(d3d11, vec![[7; 20]], "shaders recorded only inside D3D12 pipelines stay out of D3D11 plans");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn units_follow_the_vendor_then_the_record() {
        use super::super::gpu::{caps, Vendor};
        use peebify_helpers::shaders::d3d12::{stage_unit, sub, ComputePso};
        let (vs, ps, cs, root) = ([1u8; 20], [2u8; 20], [3u8; 20], [9u8; 20]);
        let nvidia = caps(Vendor::Nvidia);
        assert_eq!(item_units(&Record::Pixel { vs, ps }, nvidia), Some(vec![vs, ps]), "a D3D11 unit per shader");
        assert_eq!(item_units(&Record::Pixel { vs: NONE, ps }, nvidia), Some(vec![ps]), "a pass-through vs is free");
        assert_eq!(item_units(&Record::Vertex { vs }, nvidia), Some(vec![vs]));
        assert_eq!(item_units(&Record::Compute { cs }, nvidia), Some(vec![cs]));
        let compute12 = Record::Compute12(ComputePso { root_signature: root, shader: cs, node_mask: 0, flags: 0 });
        assert_eq!(item_units(&compute12, nvidia), Some(vec![stage_unit(sub::CS as u8, &cs, &root)]));
        assert_eq!(
            item_units(&Record::Pixel { vs, ps }, caps(Vendor::Amd)),
            None,
            "AMD keeps whole-item identity for now"
        );
        assert_eq!(
            item_units(&compute12, caps(Vendor::Intel)),
            None,
            "Intel's stages recompile for state: whole items"
        );
        let intel = caps(Vendor::Intel);
        assert_eq!(item_units(&Record::Pixel { vs, ps }, intel), Some(vec![vs, ps]), "Intel caches each D3D11 shader");
        assert_eq!(item_units(&Record::Compute { cs }, intel), Some(vec![cs]));
        assert_eq!(item_units(&compute12, caps(Vendor::Other)), None);
        assert_eq!(item_units(&Record::Blob { key: vs, bytes: b"x" }, nvidia), None);
    }

    #[test]
    fn a_saved_file_index_reads_its_keys_once_and_writes_back_the_same_json() {
        let (a, b) = (hex::encode([1u8; 20]), hex::encode([0xabu8; 20]));
        let text = format!(
            r#"{{"version":1,"reader":1,"files":{{"a/level0":{{"size":40,"mtime":7,"state":"shaders","groups":[["{a}","{b}"],["{a}"]]}},"b/level1":{{"size":3,"mtime":1,"state":"unreadable"}}}}}}"#
        );
        let index: FileIndex = serde_json::from_str(&text).unwrap();
        assert_eq!(
            index.files["a/level0"].groups,
            vec![vec![HexKey([1; 20]), HexKey([0xab; 20])], vec![HexKey([1; 20])]]
        );
        assert_eq!(serde_json::to_string(&index).unwrap(), text);
        let older: FileIndex = serde_json::from_str(&text.replace(r#""reader":1,"#, "")).unwrap();
        assert_eq!(older.reader, 1, "notes saved before the reader had a version are the first reader's");
        assert_eq!(index.library, None, "notes from before library.pack's length was kept");
        let measured = r#"{"version":1,"reader":1,"files":{},"library":96}"#;
        assert_eq!(serde_json::to_string(&serde_json::from_str::<FileIndex>(measured).unwrap()).unwrap(), measured);
    }

    #[test]
    fn a_plan_made_again_keeps_the_file_notes_and_reads_which_files_held_shaders() {
        let dir = std::env::temp_dir().join(format!("peebify-shader-kept-notes-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut library = Library::load(&dir, true);
        library.blobs.insert([1; 20], Blob::Fresh(b"one".to_vec()));
        let entry = |state, groups| FileEntry { size: 40, mtime: 7, state, groups };
        let shaders = entry(FileState::Shaders, vec![vec![HexKey([1; 20])]]);
        let files = [("a/level0".to_string(), shaders), ("b/x".to_string(), entry(FileState::Empty, vec![]))];
        library.index = FileIndex { files: files.into(), ..fresh_index() };
        (library.blobs_changed, library.index_changed) = (true, true);
        library.save().unwrap();

        let kept = Library::load_for_plan(&dir, true, true);
        assert_eq!(kept.groups(), vec![vec![[1; 20]]]);
        assert_eq!(kept.blob(&[1; 20]), Some(&b"one"[..]));
        assert_eq!(kept.shader_files(), vec![("a/level0".to_string(), "40:7".to_string())]);
        assert!(Library::load_for_plan(&dir, false, true).groups().is_empty(), "without a file reader only its packs");

        let mut older = serde_json::from_slice::<FileIndex>(&std::fs::read(dir.join(INDEX_FILE)).unwrap()).unwrap();
        older.reader = unity::READER_VERSION + 1;
        std::fs::write(dir.join(INDEX_FILE), serde_json::to_vec(&older).unwrap()).unwrap();
        assert!(Library::load(&dir, true).index.files.is_empty(), "notes of another reader are read again");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_notes_match_only_while_every_file_a_read_looks_at_is_as_it_was() {
        let dir = std::env::temp_dir().join(format!("peebify-shader-noted-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let data = dir.join("Game_Data");
        std::fs::create_dir_all(data.join("aa")).unwrap();
        std::fs::write(data.join("aa").join("one.bundle"), odd_bundle()).unwrap();
        std::fs::write(data.join("level0"), unity_without_shaders(40)).unwrap();
        std::fs::write(data.join("notes.txt"), b"skipped").unwrap();
        assert!(!Library::index_matches(&dir, &data), "nothing noted yet");
        let mut library = Library::load(&dir, true);
        library.refresh(&data, &AtomicBool::new(false), |_, _| {}).unwrap();
        library.save().unwrap();
        assert!(Library::index_matches(&dir, &data));
        std::fs::write(data.join("notes.txt"), b"a file no read looks at").unwrap();
        assert!(Library::index_matches(&dir, &data));
        std::fs::write(data.join("aa").join("one.bundle"), [&odd_bundle()[..], &[0xee]].concat()).unwrap();
        assert!(!Library::index_matches(&dir, &data), "a bundle-only patch");
        let mut again = Library::load(&dir, true);
        again.refresh(&data, &AtomicBool::new(false), |_, _| {}).unwrap();
        again.save().unwrap();
        std::fs::write(data.join("aa").join("two.bundle"), odd_bundle()).unwrap();
        assert!(!Library::index_matches(&dir, &data), "a file added");
        std::fs::remove_file(data.join("aa").join("two.bundle")).unwrap();
        std::fs::remove_file(data.join("level0")).unwrap();
        assert!(Library::index_matches(&dir, &data), "a file that held no shaders went");
        std::fs::remove_file(data.join("aa").join("one.bundle")).unwrap();
        assert!(!Library::index_matches(&dir, &data), "a file removed");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn files_in_neither_unity_format_change_neither_the_notes_nor_whether_they_match() {
        use super::super::unity::tests::shader_file;
        let (dir, data) = data_folder("not-unity");
        let cache = data.join("webCaches").join("Cache_Data");
        std::fs::create_dir_all(&cache).unwrap();
        std::fs::write(cache.join("data_0"), [7u8; 40]).unwrap();
        std::fs::write(data.join("level0"), shader_file(1)).unwrap();
        let go = AtomicBool::new(false);
        let mut library = Library::load(&dir, true);
        library.refresh(&data, &go, |_, _| {}).unwrap();
        library.save().unwrap();
        assert_eq!(library.index.files["level0"].state, FileState::Shaders);
        let noted = std::fs::metadata(dir.join(INDEX_FILE)).unwrap().modified().unwrap();

        std::fs::write(cache.join("data_0"), [7u8; 90]).unwrap();
        std::fs::write(cache.join("f_000001"), [8u8; 30]).unwrap();
        assert!(Library::index_matches(&dir, &data), "a cache the game wrote while it ran");
        let mut again = Library::load(&dir, true);
        let report = again.refresh(&data, &go, |_, _| {}).unwrap();
        again.save().unwrap();
        assert_eq!((report.read, report.index_changed), (2, false));
        assert_eq!(
            std::fs::metadata(dir.join(INDEX_FILE)).unwrap().modified().unwrap(),
            noted,
            "files.json is left alone"
        );

        std::fs::write(cache.join("f_000001"), odd_bundle()).unwrap();
        assert!(!Library::index_matches(&dir, &data), "a cache file that became a bundle");
        let report = again.refresh(&data, &go, |_, _| {}).unwrap();
        assert!(
            report.index_changed && again.index.files["webCaches/Cache_Data/f_000001"].state == FileState::Unreadable
        );
        again.save().unwrap();
        std::fs::write(data.join("new.bundle"), odd_bundle()).unwrap();
        assert!(!Library::index_matches(&dir, &data), "a new UnityFS file");
        std::fs::remove_file(data.join("new.bundle")).unwrap();
        assert!(Library::index_matches(&dir, &data));
        std::fs::write(data.join("level0"), shader_file(2)).unwrap();
        assert!(!Library::index_matches(&dir, &data), "a changed file that held shaders");
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn shader_game(tag: &str) -> (PathBuf, PathBuf) {
        let (dir, data) = data_folder(tag);
        for seed in 1..=4u8 {
            std::fs::write(data.join(format!("level{seed}")), super::super::unity::tests::shader_file(seed)).unwrap();
        }
        (dir, data)
    }

    fn stopped_after_two_parks(tag: &str) -> (PathBuf, PathBuf) {
        let (dir, data) = shader_game(tag);
        let cancel = AtomicBool::new(false);
        let mut library = Library::load(&dir, true);
        library.park_at = 1;
        let stopped = library.refresh(&data, &cancel, |done, _| {
            if done == 2 {
                cancel.store(true, Ordering::Relaxed);
            }
        });
        assert_eq!(stopped.err().as_deref(), Some(CANCELLED));
        (dir, data)
    }

    #[test]
    fn a_read_parks_new_shaders_in_library_pack_as_it_goes_and_ends_as_an_unparked_read_would() {
        let (dir, data) = shader_game("parked");
        let (plain_dir, _) = data_folder("parked-plain");
        let go = AtomicBool::new(false);
        let mut plain = Library::load(&plain_dir, true);
        let whole = plain.refresh(&data, &go, |_, _| {}).unwrap();
        let mut parked = Library::load(&dir, true);
        parked.park_at = 1;
        let report = parked.refresh(&data, &go, |_, _| {}).unwrap();
        let pack = std::fs::metadata(dir.join(LIBRARY_FILE)).unwrap().len();
        assert!(pack > pack::HEADER_LEN as u64, "written before the read ended");
        assert!(parked.blobs.values().all(|blob| matches!(blob, Blob::Stored(_))), "nothing new stays in memory");
        let counts = |r: &ScanReport| {
            (r.files, r.read, r.containers, r.with_shaders, r.objects, r.blobs_changed, r.index_changed)
        };
        assert_eq!(counts(&report), counts(&whole));
        assert_eq!((report.containers, parked.groups()), (4, plain.groups()));
        let sorted = |library: &Library| -> BTreeMap<Key, Vec<u8>> {
            library.blobs.keys().map(|key| (*key, library.blob(key).unwrap_or_default().to_vec())).collect()
        };
        assert_eq!(sorted(&parked), sorted(&plain));
        parked.save().unwrap();
        assert_eq!(std::fs::metadata(dir.join(LIBRARY_FILE)).unwrap().len(), pack, "the save appends nothing");
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&plain_dir);
    }

    #[test]
    fn a_read_that_ends_without_saving_keeps_the_files_noted_up_to_its_last_whole_park() {
        let go = AtomicBool::new(false);
        let (dir, data) = stopped_after_two_parks("park-exit");
        let mut resumed = Library::load(&dir, true);
        assert_eq!(resumed.refresh(&data, &go, |_, _| {}).unwrap().read, 2, "only the files after the last park");
        drop(resumed);
        let _ = std::fs::remove_dir_all(&dir);

        let (dir, data) = stopped_after_two_parks("park-torn");
        let path = dir.join(LIBRARY_FILE);
        let parked = std::fs::read(&path).unwrap();
        std::fs::write(&path, &parked[..parked.len() - 10]).unwrap();
        let mut torn = Library::load(&dir, true);
        assert_eq!(
            torn.refresh(&data, &go, |_, _| {}).unwrap().read,
            3,
            "the file whose shaders were cut is read again"
        );
        drop(torn);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn data_folder(tag: &str) -> (PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!("peebify-shader-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let data = dir.join("data");
        std::fs::create_dir_all(&data).unwrap();
        (dir, data)
    }

    fn odd_bundle() -> Vec<u8> {
        [&b"UnityFS\0"[..], &[0xee; 60]].concat()
    }

    #[test]
    fn a_locked_file_is_named_and_read_again_while_one_peebify_cant_parse_stays_noted() {
        use std::os::windows::fs::OpenOptionsExt;
        let (dir, data) = data_folder("locked-file");
        std::fs::write(data.join("level0"), [7u8; 40]).unwrap();
        std::fs::write(data.join("level1"), [7u8; 40]).unwrap();
        std::fs::write(data.join("odd.bundle"), odd_bundle()).unwrap();
        let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(data.join("level1")).unwrap();
        let go = AtomicBool::new(false);
        let mut library = Library::load(&dir, true);
        let report = library.refresh(&data, &go, |_, _| {}).unwrap();
        assert_eq!((report.files, report.read, report.unreadable, report.skipped, report.failed), (3, 3, 2, 2, 1));
        let named: Vec<&str> = report.unreadable_files.iter().map(|(rel, _)| rel.as_str()).collect();
        assert_eq!(named, ["level1", "odd.bundle"]);
        assert!(report.unreadable_files.iter().all(|(_, why)| !why.is_empty()));
        assert!(!library.index.files.contains_key("level1"), "a file that couldn't be read isn't noted");
        assert_eq!(library.index.files["odd.bundle"].state, FileState::Unreadable);
        assert!(library.index.files.contains_key("level0"), "the other files are still read");
        drop(held);
        let again = library.refresh(&data, &go, |_, _| {}).unwrap();
        assert_eq!((again.read, again.unreadable, again.skipped), (1, 1, 0), "only the locked file is read again");
        assert!(again.unreadable_files.is_empty() && library.index.files.contains_key("level1"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_file_that_cant_be_looked_at_or_read_keeps_its_old_note_and_shaders() {
        use std::os::windows::fs::OpenOptionsExt;
        let (dir, data) = data_folder("kept-note");
        std::fs::write(data.join("level0"), [7u8; 41]).unwrap();
        let go = AtomicBool::new(false);
        let mut library = Library::load(&dir, true);
        library.blobs.insert([1; 20], Blob::Fresh(b"one".to_vec()));
        let noted = FileEntry { size: 40, mtime: 7, state: FileState::Shaders, groups: vec![vec![HexKey([1; 20])]] };
        library.index.files.insert("level0".into(), noted.clone());
        let (mut fresh, mut report) = (Fresh::default(), ScanReport::default());
        let lost = || Err(std::io::Error::other("the drive went away"));
        let path = data.join("level0");
        let kept = library.note_file("level0", lost(), &path, &go, &mut fresh, &mut report);
        assert!(matches!(kept, Noted::Entry(entry) if entry == noted));
        assert!(matches!(library.note_file("new", lost(), &path, &go, &mut fresh, &mut report), Noted::Unnoted));
        assert_eq!((report.unreadable, report.read), (2, 0));
        assert_eq!(report.unreadable_files[0], ("level0".to_string(), "the drive went away".to_string()));

        let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(&path).unwrap();
        let report = library.refresh(&data, &go, |_, _| {}).unwrap();
        drop(held);
        assert_eq!((report.read, report.unreadable), (1, 1), "a changed file that is locked");
        assert!(library.index.files["level0"] == noted, "keeps its old note");
        assert_eq!(library.blob(&[1; 20]), Some(&b"one"[..]), "and its shaders");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_folder_that_cant_be_listed_keeps_its_files_and_their_shaders_and_a_lost_data_folder_changes_nothing() {
        let (dir, data) = data_folder("unlisted");
        let locked = data.join("aa");
        std::fs::create_dir_all(&locked).unwrap();
        std::fs::write(locked.join("one"), [7u8; 40]).unwrap();
        std::fs::write(data.join("level0"), [7u8; 40]).unwrap();
        let go = AtomicBool::new(false);
        let mut library = Library::load(&dir, true);
        library.blobs.insert([1; 20], Blob::Fresh(b"one".to_vec()));
        let entry = |groups| FileEntry { size: 1, mtime: 1, state: FileState::Shaders, groups };
        library.index.files.insert("aa/one".into(), entry(vec![vec![HexKey([1; 20])]]));
        library.index.files.insert("aab/gone".into(), entry(Vec::new()));

        let icacls = |args: &[&str]| std::process::Command::new("icacls").arg(&locked).args(args).output();
        assert!(icacls(&["/deny", "*S-1-1-0:(RD)"]).is_ok_and(|out| out.status.success()));
        let report = library.refresh(&data, &go, |_, _| {});
        let _ = icacls(&["/remove:d", "*S-1-1-0"]);
        let report = report.unwrap();
        assert!(matches!(report.unreadable_folders.as_slice(), [(rel, why)] if rel == "aa" && !why.is_empty()));
        assert_eq!(library.index.files.keys().collect::<Vec<_>>(), ["aa/one", "level0"], "aab isn't under aa");
        assert_eq!(library.blob(&[1; 20]), Some(&b"one"[..]));
        assert_eq!((report.files, report.unreadable), (1, 0));

        let before = library.index.files.len();
        let lost = library.refresh(&dir.join("gone"), &go, |_, _| {});
        assert!(lost.is_err_and(|e| e.starts_with("the game's data folder couldn't be read")));
        assert_eq!((library.index.files.len(), library.blob(&[1; 20]).is_some()), (before, true));
        assert!(under_any("aa/x/y", &["aa/x".into()]) && !under_any("aa/xy", &["aa/x".into()]));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn many_unreadable_files_are_all_counted_and_the_first_twenty_named() {
        let (dir, data) = data_folder("many-unreadable");
        for i in 0..25 {
            std::fs::write(data.join(format!("odd{i:02}.bundle")), odd_bundle()).unwrap();
        }
        let mut library = Library::load(&dir, true);
        let report = library.refresh(&data, &AtomicBool::new(false), |_, _| {}).unwrap();
        assert_eq!((report.unreadable, report.skipped, report.unreadable_files.len()), (25, 25, NAMED_SKIPS));
        assert_eq!(report.unreadable_files[0].0, "odd00.bundle");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
