// ------------ Game Manifests ------------
// What a publisher says its game holds: files with their sources and checksums, folders, archives and patches.
// Also the file and chunk executors that fetch entries, and the Publisher trait every game implements.

use std::collections::{HashMap, HashSet};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

use futures_util::future::BoxFuture;
use md5::{Digest, Md5};
use parking_lot::Mutex;
use peebify_transfer::control::{Control, FileEvent, FileEvent as Event, FileHooks, FileHooks as Hooks, RunGate};
use peebify_transfer::files::SharedFile;
use peebify_transfer::fsx::{ContentHasher, TransferError};
use peebify_transfer::part::with_suffix;
use peebify_transfer::{ChunkError, ChunkSink, FileSpec, Sealed};
#[cfg(test)]
use serde_json::json;
use serde_json::Value;

use crate::backend::downloads::engine::{note_write, BeforeWrite, JobCore, JobKind};
use crate::backend::downloads::extract::Extracted;
use crate::backend::downloads::install::{file_url, ContentPacks, Preview};
use crate::backend::downloads::validator::{update_game_config_file, FileCheck, Record, Triage};
use crate::backend::games::quality::{QualityBytes, QualityFiles};
use crate::backend::games::{
    bd2, bluepoch, dna, gf2, hypergryph, kuro, nte, silverpalace, sophon, wwm, yostar, zipped,
};
use crate::backend::library::game_profiles::{GameProfile, InstallMode};
use crate::backend::library::launch::local_game_version_at;
use crate::backend::system::fs_util::{
    checksum_matches, json_version, safe_join, tmp_sibling, write_all_at, write_unsynced, CRC32_PREFIX, CRC64_PREFIX,
    MURMUR_PREFIX,
};
use crate::backend::system::host::App;

pub(in crate::backend) const MAX_CHUNK_BYTES: u64 = 64 << 20;

#[derive(Default)]
pub(in crate::backend) struct Manifest {
    pub(in crate::backend) version: String,
    pub(in crate::backend) entries: Vec<Entry>,
    pub(in crate::backend) dirs: Vec<Box<str>>,
    pub(in crate::backend) containers: Vec<Container>,
    pub(in crate::backend) mirrors: Vec<String>,
    pub(in crate::backend) groups: Vec<String>,
    pub(in crate::backend) listed: Vec<Entry>,
    pub(in crate::backend) deltas: Vec<Delta>,
    pub(in crate::backend) unpatched: bool,
    pub(in crate::backend) expiring: bool,
}

impl Manifest {
    // Iterates every file to fetch, the plain entries first and then each container's parts.
    pub(super) fn files(&self) -> impl Iterator<Item = &Entry> {
        self.entries.iter().chain(self.containers.iter().flat_map(|c| c.parts.iter()))
    }

    // Returns the files that end up in the install, the plain entries plus those listed inside archives.
    pub(super) fn installed(&self) -> Vec<Entry> {
        self.entries.iter().chain(&self.listed).cloned().collect()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Entry {
    pub(in crate::backend) path: Box<str>,
    pub(in crate::backend) size: u64,
    pub(in crate::backend) hash: Hash,
    pub(in crate::backend) source: Source,
    pub(in crate::backend) live: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, std::hash::Hash)]
pub(crate) enum Hash {
    #[default]
    None,
    Md5([u8; 16]),
    Crc32(u32),
    Crc64(u64),
    Murmur(u64),
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Source {
    Url(Box<str>),
    Range { url: Box<str>, offset: u64 },
    Segments { object: Box<str>, parts: Arc<[Segment]> },
    Zip { url: Box<str>, size: u64, hash: Hash },
    Solid { stream: Arc<Solid>, at: u64, share: u64 },
    Chunks { store: Arc<Store>, chunks: Arc<[Chunk]> },
    Member { packs: Arc<[Pack]>, at: Option<MemberLoc> },
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub(crate) struct Pack {
    pub(in crate::backend) url: Box<str>,
    pub(in crate::backend) size: u64,
}

#[derive(Debug, PartialEq)]
pub(crate) struct Solid {
    pub(in crate::backend) url: Box<str>,
    pub(in crate::backend) offset: u64,
    pub(in crate::backend) size: u64,
    pub(in crate::backend) hash: Hash,
    pub(in crate::backend) props: u8,
    pub(in crate::backend) dict: u32,
    pub(in crate::backend) unpacked: u64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct MemberLoc {
    pub(super) csize: u64,
    pub(super) header_start: u64,
    pub(super) method: u16,
    pub(super) flags: u16,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Segment {
    pub(in crate::backend) src: u64,
    pub(in crate::backend) dst: u64,
    pub(in crate::backend) size: u64,
    pub(in crate::backend) md5: [u8; 16],
}

#[derive(Debug, PartialEq)]
pub(crate) struct Store {
    pub(in crate::backend) prefix: Box<str>,
    pub(in crate::backend) compressed: bool,
    pub(in crate::backend) local: Vec<PathBuf>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Chunk {
    pub(in crate::backend) name: Box<str>,
    pub(in crate::backend) hash: Hash,
    pub(in crate::backend) offset: u64,
    pub(in crate::backend) compressed_size: u64,
    pub(in crate::backend) size: u64,
    pub(in crate::backend) cut: Option<Cut>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Cut {
    pub(in crate::backend) at: u64,
    pub(in crate::backend) of: u64,
}

impl Store {
    // Returns the download URL of a chunk in this store.
    pub(super) fn url(&self, chunk: &Chunk) -> String {
        format!("{}/{}", self.prefix.trim_end_matches('/'), chunk.name)
    }
}

#[derive(Default)]
pub(in crate::backend) struct Container {
    pub(in crate::backend) parts: Vec<Entry>,
    pub(in crate::backend) unpack: Option<Arc<dyn Unpacker>>,
    pub(in crate::backend) room: u64,
}

pub(in crate::backend) trait Unpacker: Send + Sync {
    // Tells whether a downloaded file name is one of the packages this unpacker opens.
    fn is_package(&self, name: &str) -> bool;

    // Unpacks an archive into the install, only the wanted files when a set is given, and lists what it wrote.
    fn unpack<'a>(
        &'a self,
        job: &'a Arc<JobCore>,
        dir: &'a Path,
        archive: &'a Path,
        wanted: Option<&'a HashSet<String>>,
    ) -> BoxFuture<'a, Result<Unpacked, String>>;
}

pub(in crate::backend) struct Unpacked {
    pub(in crate::backend) written: Extracted,
    pub(in crate::backend) files: Vec<Entry>,
}

// Decodes an MD5 written as 32 hex characters, ignoring surrounding whitespace, or gives nothing for anything else.
pub(in crate::backend) fn md5_from_hex(text: &str) -> Option<[u8; 16]> {
    let mut md5 = [0u8; 16];
    hex::decode_to_slice(text.trim(), &mut md5).ok().map(|()| md5)
}

impl Hash {
    // Reads a checksum from text as crc64, crc32, MurmurHash3 or md5, giving no checksum when it is none of them.
    pub(in crate::backend) fn parse(text: &str) -> Self {
        let text = text.trim();
        if let Some(value) = text.strip_prefix(CRC64_PREFIX) {
            return value.parse().map_or(Self::None, Self::Crc64);
        }
        if let Some(value) = text.strip_prefix(CRC32_PREFIX) {
            return value.parse().map_or(Self::None, Self::Crc32);
        }
        if let Some(value) = text.strip_prefix(MURMUR_PREFIX) {
            return value.parse().map_or(Self::None, Self::Murmur);
        }
        Self::md5(text).unwrap_or(Self::None)
    }

    // Reads text that must be an MD5 of 32 hex characters, giving nothing for anything else.
    pub(in crate::backend) fn md5(text: &str) -> Option<Self> {
        md5_from_hex(text).map(Self::Md5)
    }

    // Writes the checksum back as text in the form the parser reads, empty when there is none.
    pub(in crate::backend) fn expected(&self) -> String {
        match self {
            Self::None => String::new(),
            Self::Md5(md5) => hex::encode(md5),
            Self::Crc32(value) => format!("{CRC32_PREFIX}{value}"),
            Self::Crc64(value) => format!("{CRC64_PREFIX}{value}"),
            Self::Murmur(value) => format!("{MURMUR_PREFIX}{value}"),
        }
    }

    // Checks bytes against the checksum, failing with what they gave and passing any when there is no checksum.
    fn check(&self, bytes: &[u8]) -> Result<(), String> {
        let expected = self.expected();
        if expected.is_empty() {
            return Ok(());
        }
        let mut hasher = ContentHasher::for_expected(&expected);
        hasher.update(bytes);
        let got = hasher.finish();
        checksum_matches(&expected, &got).then_some(()).ok_or(format!("got {got}, expected {expected}"))
    }
}

impl Entry {
    // Makes an entry fetched from a plain URL.
    pub(in crate::backend) fn new(path: impl Into<Box<str>>, size: u64, hash: Hash, url: impl Into<Box<str>>) -> Self {
        Self { path: path.into(), size, hash, source: Source::Url(url.into()), live: false }
    }

    // Marks the entry as live, so the file may change on the server while it is fetched.
    pub(in crate::backend) fn live(mut self) -> Self {
        self.live = true;
        self
    }

    // Returns the URL the entry downloads from, or an empty string for chunk and archive member entries.
    pub(in crate::backend) fn url(&self) -> &str {
        match &self.source {
            Source::Url(url) | Source::Range { url, .. } | Source::Zip { url, .. } => url,
            Source::Solid { stream, .. } => &stream.url,
            Source::Segments { object, .. } => object,
            Source::Chunks { .. } | Source::Member { .. } => "",
        }
    }

    // Tells whether the entry comes from a chunk store.
    pub(super) fn chunked(&self) -> bool {
        matches!(self.source, Source::Chunks { .. })
    }

    // Tells whether the entry is written in place, piece by piece, rather than as one stream.
    pub(super) fn in_place(&self) -> bool {
        matches!(self.source, Source::Chunks { .. } | Source::Segments { .. })
    }

    // Returns how many bytes fetching the entry downloads, which is the compressed size where there is one.
    pub(in crate::backend) fn fetch_size(&self) -> u64 {
        match &self.source {
            Source::Url(_) | Source::Range { .. } => self.size,
            Source::Zip { size, .. } => *size,
            Source::Solid { share, .. } => *share,
            Source::Segments { parts, .. } => parts.iter().map(|p| p.size).sum(),
            Source::Chunks { chunks, .. } => chunks.iter().map(|c| c.compressed_size).sum(),
            Source::Member { at, .. } => at.map_or(self.size, |at| at.csize),
        }
    }

    // Returns a size and URL worth timing a mirror with, or nothing for zips, solid streams and archive members.
    pub(super) fn sample(&self) -> Option<(u64, String)> {
        match &self.source {
            Source::Url(url) | Source::Range { url, .. } => Some((self.size, url.to_string())),
            Source::Segments { object, .. } => Some((self.fetch_size(), object.to_string())),
            Source::Zip { .. } | Source::Solid { .. } | Source::Member { .. } => None,
            Source::Chunks { store, chunks } => {
                chunks.iter().max_by_key(|c| c.compressed_size).map(|c| (c.compressed_size, store.url(c)))
            }
        }
    }

    // Turns the entry into a member of the given archive packs, to be located later.
    pub(in crate::backend) fn member_of(self, packs: &Arc<[Pack]>) -> Self {
        Self { source: Source::Member { packs: Arc::clone(packs), at: None }, ..self }
    }

    // Reads an entry from a file list item, using its own URL first and else joining the base and encoded path.
    pub(in crate::backend) fn from_json(value: &Value, base: &str) -> Self {
        let dest = value.get("dest").and_then(Value::as_str).unwrap_or("");
        let url = match value.get("fullUrl").and_then(Value::as_str).filter(|u| !u.is_empty()) {
            Some(url) => url.to_string(),
            None if base.is_empty() => String::new(),
            None => file_url(base, dest),
        };
        let md5 = value.get("md5").and_then(Value::as_str).unwrap_or("");
        Self::new(dest, json_u64(value.get("size")).unwrap_or(0), Hash::parse(md5), url)
    }

    // Writes the entry as a file list item, with the size as text and no URL when it has none.
    #[cfg(test)]
    pub(super) fn to_json(&self) -> Value {
        json!({
            "dest": &*self.path,
            "size": self.size.to_string(),
            "md5": self.hash.expected(),
            "fullUrl": Some(self.url()).filter(|u| !u.is_empty()),
        })
    }
}

// Reads a number that a feed may send as either a string or a number.
pub(in crate::backend) fn json_u64(value: Option<&Value>) -> Option<u64> {
    match value? {
        Value::String(s) => s.trim().parse().ok(),
        Value::Number(n) => n.as_u64(),
        _ => None,
    }
}

// Returns the origin of the first part that has a URL, or an empty list.
pub(in crate::backend) fn origin_of(parts: &[Entry]) -> Vec<String> {
    parts.iter().find_map(|p| super::engine::url_origin(p.url())).into_iter().collect()
}

// Creates the manifest's empty folders under the install, skipping any path that escapes it.
pub(super) fn make_dirs(dir: &Path, dirs: &[Box<str>]) {
    for folder in dirs {
        match safe_join(dir, folder) {
            Ok(path) => {
                let _ = std::fs::create_dir_all(path);
            }
            Err(e) => log::warn!("Skipping a folder from the manifest: {e}"),
        }
    }
}

// ------------ Deltas ------------
// A delta is one patch that turns files of the installed build into files of the new one.
// Each output keeps its entry's own source, which the engine falls back to whenever a patch cannot be used.

pub(in crate::backend) struct Delta {
    pub(in crate::backend) patch: Patch,
    pub(in crate::backend) bases: Vec<Base>,
    pub(in crate::backend) outputs: Vec<Box<str>>,
    pub(in crate::backend) apply: Arc<dyn Patcher>,
}

impl Delta {
    // Makes a delta from a patch, the old files it reads, the files it writes and its patcher.
    pub(in crate::backend) fn new(
        patch: Patch,
        bases: Vec<Base>,
        outputs: Vec<Box<str>>,
        apply: Arc<dyn Patcher>,
    ) -> Self {
        Self { patch, bases, outputs, apply }
    }

    // Makes a delta that turns one old file into one new file.
    pub(in crate::backend) fn single(
        patch: Patch,
        base: Base,
        output: impl Into<Box<str>>,
        apply: Arc<dyn Patcher>,
    ) -> Self {
        Self::new(patch, vec![base], vec![output.into()], apply)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(in crate::backend) struct Patch {
    pub(in crate::backend) url: Box<str>,
    pub(in crate::backend) offset: Option<u64>,
    pub(in crate::backend) size: u64,
    pub(in crate::backend) hash: Hash,
}

impl Patch {
    // Describes a patch that is a whole file of its own with a known checksum.
    pub(in crate::backend) fn whole(url: impl Into<Box<str>>, size: u64, hash: Hash) -> Self {
        Self { url: url.into(), offset: None, size, hash }
    }

    // Describes a patch that is a byte range inside a larger file, with no checksum of its own.
    pub(in crate::backend) fn range(url: impl Into<Box<str>>, offset: u64, length: u64) -> Self {
        Self { url: url.into(), offset: Some(offset), size: length, hash: Hash::None }
    }

    // Returns the manifest entry that fetches this patch to the given path.
    pub(in crate::backend) fn entry(&self, path: impl Into<Box<str>>) -> Entry {
        let source = match self.offset {
            Some(offset) => Source::Range { url: self.url.clone(), offset },
            None => Source::Url(self.url.clone()),
        };
        Entry { path: path.into(), size: self.size, hash: self.hash, source, live: false }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(in crate::backend) struct Base {
    pub(in crate::backend) path: Box<str>,
    pub(in crate::backend) size: u64,
    pub(in crate::backend) hash: Hash,
}

impl Base {
    // Describes an old file a patch reads, with the size and checksum it must have.
    pub(in crate::backend) fn new(path: impl Into<Box<str>>, size: u64, hash: Hash) -> Self {
        Self { path: path.into(), size, hash }
    }
}

// ------------ Patchers ------------
// The engine hands a patcher the fetched patch, the checked old files and where each output goes.
// A patch job is also the transfer core's file hooks, so an applier written against those takes it as it is.
pub(in crate::backend) trait Patcher: Send + Sync {
    // Applies the patch, writing every output, and returns the checksums it already knows.
    fn apply<'a>(&'a self, job: &'a PatchJob) -> BoxFuture<'a, Result<Patched, String>>;
}

#[derive(Clone, Debug, PartialEq)]
pub(in crate::backend) struct PatchFile {
    pub(in crate::backend) rel: Box<str>,
    pub(in crate::backend) path: PathBuf,
    pub(in crate::backend) size: u64,
    pub(in crate::backend) hash: Hash,
}

#[derive(Clone)]
pub(in crate::backend) struct PatchJob {
    pub(in crate::backend) patch: PathBuf,
    pub(in crate::backend) bases: Vec<PatchFile>,
    pub(in crate::backend) outputs: Vec<PatchFile>,
    pub(in crate::backend) control: Arc<dyn Control>,
    pub(in crate::backend) progress: Arc<dyn Fn(u64) + Send + Sync>,
}

pub(in crate::backend) const PATCH_CANCELLED: &str = "Download aborted by user.";

impl PatchJob {
    // Returns the cancelled error once the job has been cancelled, and success otherwise.
    pub(in crate::backend) fn check(&self) -> Result<(), String> {
        peebify_transfer::check_cancel(self.control.as_ref(), PATCH_CANCELLED)
    }

    // Reports bytes written to the job's progress.
    pub(in crate::backend) fn wrote(&self, bytes: u64) {
        (self.progress)(bytes);
    }
}

impl Control for PatchJob {
    // Tells whether the patch job's underlying job has been cancelled.
    fn is_cancelled(&self) -> bool {
        self.control.is_cancelled()
    }

    // Returns the underlying job's run gate, if it has one.
    fn gate(&self) -> Option<&RunGate> {
        self.control.gate()
    }

    // Tells whether the patch job's underlying job is paused.
    fn is_paused(&self) -> bool {
        self.control.is_paused()
    }
}

impl FileHooks for PatchJob {
    // Counts written bytes toward the patch job's progress and ignores other file events.
    fn event(&self, event: FileEvent) {
        if let FileEvent::Written { delta } = event {
            self.wrote(delta);
        }
    }
}

#[derive(Debug, Default, PartialEq)]
pub(in crate::backend) struct Patched {
    pub(in crate::backend) hashes: Vec<Option<Hash>>,
}

impl Patched {
    // Returns a result that leaves every output to be checked by hashing.
    pub(in crate::backend) fn unchecked() -> Self {
        Self::default()
    }

    // Returns a result carrying the checksums the patcher computed for each output.
    pub(in crate::backend) fn hashed(hashes: Vec<Option<Hash>>) -> Self {
        Self { hashes }
    }
}

// ------------ File Executor ------------
// URLs, pieces of a shared object, zips and solid streams go to the transfer core as files. Pieces are written straight
// into their file, marked until every piece is in; a zip or a stream is fetched beside its files, then unpacked once.

pub(super) struct Specs {
    files: Vec<FileSpec>,
    zips: Vec<(PathBuf, Box<str>)>,
    solids: Vec<(PathBuf, Arc<Solid>, Vec<Entry>)>,
    empty: Vec<(Box<str>, u64)>,
}

enum Packed {
    Zip(Box<str>),
    Solid(Arc<Solid>, Vec<Entry>),
}

// Turns URL, range, piece, zip and solid stream entries into transfer specs, setting aside files with no pieces.
pub(super) fn file_specs(dir: &Path, files: &[Entry], before_write: &BeforeWrite) -> Result<Specs, String> {
    let mut specs = Specs { files: Vec::new(), zips: Vec::new(), solids: Vec::new(), empty: Vec::new() };
    for entry in files {
        let (id, path) = (entry.path.to_string(), safe_join(dir, &entry.path)?);
        let spec = FileSpec { id: id.clone(), path: path.clone(), size: entry.size, ..Default::default() };
        match &entry.source {
            Source::Url(url) => {
                let (md5, url, live) = (entry.hash.expected(), url.to_string(), entry.live);
                specs.files.push(FileSpec { md5, url, live, ..spec });
            }
            Source::Range { url, offset } => {
                let (md5, url) = (entry.hash.expected(), url.to_string());
                specs.files.push(FileSpec { md5, url, source_offset: *offset, slice: true, ..spec });
            }
            Source::Zip { url, size, hash } => {
                let zip = with_suffix(&path, ".peebify-zip");
                specs.files.push(FileSpec {
                    path: zip.clone(),
                    size: *size,
                    md5: hash.expected(),
                    url: url.to_string(),
                    ..spec
                });
                specs.zips.push((zip, entry.path.clone()));
            }
            Source::Solid { stream, .. } => {
                if let Some((_, _, sharing)) = specs.solids.iter_mut().find(|(_, listed, _)| listed == stream) {
                    sharing.push(entry.clone());
                    continue;
                }
                let packed = with_suffix(&path, ".peebify-zip");
                specs.files.push(FileSpec {
                    path: packed.clone(),
                    size: stream.size,
                    md5: stream.hash.expected(),
                    url: stream.url.to_string(),
                    source_offset: stream.offset,
                    slice: true,
                    ..spec
                });
                specs.solids.push((packed, Arc::clone(stream), vec![entry.clone()]));
            }
            Source::Segments { object, parts } => {
                let parts: Vec<&Segment> = parts.iter().filter(|p| p.size > 0).collect();
                if parts.is_empty() {
                    specs.empty.push((entry.path.clone(), entry.size));
                    continue;
                }
                let file = SharedFile::new(
                    id,
                    path,
                    entry.size,
                    parts.len(),
                    Some(pending_marker(&spec.path)),
                    before_write.clone(),
                );
                for part in parts {
                    specs.files.push(FileSpec {
                        id: spec.id.clone(),
                        path: spec.path.clone(),
                        size: part.size,
                        md5: hex::encode(part.md5),
                        url: object.to_string(),
                        source_offset: part.src,
                        target: peebify_transfer::files::Target::InPlace(Arc::clone(&file), part.dst),
                        ..Default::default()
                    });
                }
            }
            Source::Chunks { .. } | Source::Member { .. } => {
                return Err(format!("{} is not fetched as a file", entry.path))
            }
        }
    }
    Ok(specs)
}

// Fetches the entries through the file, archive member and chunk executors, each with its own kind.
pub(super) async fn fetch_entries(
    dir: &Path,
    files: &[Entry],
    job: Arc<dyn peebify_transfer::JobHooks>,
    hooks: Arc<dyn Hooks>,
    before_write: BeforeWrite,
) -> Result<Sealed, TransferError> {
    let (chunked, rest): (Vec<Entry>, Vec<Entry>) = files.iter().cloned().partition(Entry::chunked);
    let (members, rest): (Vec<Entry>, Vec<Entry>) =
        rest.into_iter().partition(|f| matches!(f.source, Source::Member { .. }));
    let mut sealed = Sealed::nothing_written();
    if !rest.is_empty() {
        sealed = fetch_files(dir, &rest, Arc::clone(&job), before_write.clone()).await?;
    }
    if !members.is_empty() {
        sealed = super::members::fetch(dir, &members, Arc::clone(&job), before_write.clone()).await?;
    }
    if !chunked.is_empty() {
        sealed = fetch_chunked(dir, &chunked, job, hooks, before_write).await?;
    }
    Ok(sealed)
}

// Downloads file entries, creates the empty ones, unpacks fetched zips and solid streams, and seals what was written.
async fn fetch_files(
    dir: &Path,
    files: &[Entry],
    job: Arc<dyn peebify_transfer::JobHooks>,
    before_write: BeforeWrite,
) -> Result<Sealed, TransferError> {
    let specs = file_specs(dir, files, &before_write)?;
    for (path, size) in &specs.empty {
        note_write(&before_write);
        open_asset_file(dir, path, *size)?;
    }
    let ledger = peebify_transfer::Ledger::new(before_write);
    let report = peebify_transfer::download_files(
        &crate::backend::system::http::shared_transfer(),
        Arc::clone(&job),
        &ledger,
        specs.files,
    )
    .await?;
    log::info!(
        "Transferred {} file(s), {:.2} GB ({} range split(s), {:.2} GB hashed by reading back).",
        report.files,
        report.bytes as f64 / f64::from(1u32 << 30),
        report.splits,
        report.read_back as f64 / f64::from(1u32 << 30)
    );
    let zips = specs.zips.into_iter().map(|(zip, name)| (zip, Packed::Zip(name)));
    let solids = specs.solids.into_iter().map(|(packed, stream, files)| (packed, Packed::Solid(stream, files)));
    for (packed, held) in zips.chain(solids) {
        if job.gate().is_cancelled() {
            return Err(TransferError::cancelled(peebify_transfer::files::CANCELLED));
        }
        let (dir, ledger, job) = (dir.to_path_buf(), Arc::clone(&ledger), Arc::clone(&job));
        crate::backend::system::host::spawn_blocking(move || {
            let unpacked = match &held {
                Packed::Zip(name) => super::members::extract_member(&packed, name, &dir, job.gate(), &ledger),
                Packed::Solid(stream, files) => {
                    super::members::extract_solid(&packed, stream, files, &dir, job.gate(), &ledger)
                }
            };
            let _ = std::fs::remove_file(&packed);
            unpacked
        })
        .await
        .map_err(|e| format!("unpack task panicked: {e}"))??;
    }
    ledger.seal().await
}

// Returns the marker path that shows a pieced file is not finished yet.
fn pending_marker(path: &Path) -> PathBuf {
    with_suffix(path, ".peebify-pending")
}

// Checks a pieced file and returns the entry narrowed to the pieces that fail, or nothing when whole.
pub(super) fn scan_segments(
    path: &Path,
    entry: &Entry,
    quick: bool,
    scratch: &mut Vec<u8>,
    cancelled: &AtomicBool,
    mut on_progress: impl FnMut(u64),
) -> Result<Option<(Entry, FileCheck)>, String> {
    let Source::Segments { object, parts } = &entry.source else {
        return Err(format!("{} has no pieces to check", entry.path));
    };
    let whole = |check| Ok(Some((entry.clone(), check)));
    let marker = pending_marker(path);
    let interrupted = marker.exists();
    let Ok(meta) = std::fs::metadata(path) else {
        return whole(FileCheck::Missing);
    };
    if !meta.is_file() || quick && !interrupted && meta.len() != entry.size {
        return whole(FileCheck::SizeMismatch);
    }
    if quick && !interrupted {
        return Ok(None);
    }
    let Ok(mut file) = std::fs::File::open(path) else {
        return whole(FileCheck::Unreadable);
    };
    scratch.resize(scratch.len().max(1 << 20), 0);
    let mut broken: Vec<Segment> = Vec::new();
    for part in parts.iter() {
        if cancelled.load(Ordering::SeqCst) {
            return Err("Validation cancelled".to_string());
        }
        if part.dst.saturating_add(part.size) > meta.len() {
            broken.push(*part);
            continue;
        }
        let mut hasher = Md5::new();
        let mut left = part.size;
        let read = file.seek(SeekFrom::Start(part.dst)).and_then(|_| {
            while left > 0 {
                let want = (scratch.len() as u64).min(left) as usize;
                file.read_exact(&mut scratch[..want])?;
                hasher.update(&scratch[..want]);
                on_progress(want as u64);
                left -= want as u64;
            }
            Ok(())
        });
        if read.is_err() {
            return whole(FileCheck::Unreadable);
        }
        if <[u8; 16]>::from(hasher.finalize()) != part.md5 {
            broken.push(*part);
        }
    }
    if broken.is_empty() && meta.len() != entry.size {
        match parts.last() {
            Some(last) => broken.push(*last),
            None => return whole(FileCheck::SizeMismatch),
        }
    }
    if broken.is_empty() {
        if interrupted {
            let _ = std::fs::remove_file(marker);
        }
        return Ok(None);
    }
    let source = Source::Segments { object: object.clone(), parts: broken.into() };
    Ok(Some((Entry { source, ..entry.clone() }, FileCheck::HashMismatch)))
}

// ------------ Chunk Executor ------------
// Only chunks that fail their check come again. A shared chunk, or an object several are cut from, is fetched once.
// A store may name a folder of pre-downloaded chunks, read before the network; a pre-download fills such a folder.

// Returns where a chunk is kept in a staging folder, or nothing when its name is not a plain file name.
fn staged_chunk(dir: &Path, name: &str) -> Option<PathBuf> {
    let plain = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.');
    let fits = !name.is_empty() && name.len() <= 200 && !name.starts_with('.') && name.bytes().all(plain);
    fits.then(|| dir.join(name))
}

// Returns the staged copy of a chunk from the first staging folder holding it, or the only folder's path for it.
fn staged_in(dirs: &[PathBuf], name: &str) -> Option<PathBuf> {
    match dirs {
        [one] => staged_chunk(one, name),
        many => many.iter().filter_map(|dir| staged_chunk(dir, name)).find(|path| path.is_file()),
    }
}

// Checks a chunked file and returns the entry narrowed to the chunks that fail, or nothing when whole.
pub(in crate::backend::downloads) fn scan_chunks(
    path: &Path,
    entry: &Entry,
    scratch: &mut Vec<u8>,
    cancelled: &AtomicBool,
    mut on_progress: impl FnMut(u64),
) -> Result<Option<(Entry, FileCheck)>, String> {
    let Source::Chunks { store, chunks } = &entry.source else {
        return Err(format!("{} has no chunks to check", entry.path));
    };
    let whole = |check| Ok(Some((entry.clone(), check)));
    let Ok(meta) = std::fs::metadata(path) else {
        return whole(FileCheck::Missing);
    };
    if !meta.is_file() || meta.len() != entry.size {
        return whole(FileCheck::SizeMismatch);
    }
    let Ok(mut file) = std::fs::File::open(path) else {
        return whole(FileCheck::Unreadable);
    };
    let largest = chunks.iter().map(|c| usize::try_from(c.size).unwrap_or(usize::MAX)).max().unwrap_or(0);
    if scratch.len() < largest {
        scratch.resize(largest, 0);
    }
    let mut missing = Vec::new();
    for chunk in chunks.iter() {
        if cancelled.load(Ordering::SeqCst) {
            return Err("Validation cancelled".to_string());
        }
        let want = usize::try_from(chunk.size).unwrap_or(usize::MAX);
        let ok = file.seek(SeekFrom::Start(chunk.offset)).and_then(|_| file.read_exact(&mut scratch[..want])).is_ok()
            && chunk.hash.check(&scratch[..want]).is_ok();
        if !ok {
            missing.push(chunk.clone());
        }
        on_progress(chunk.size);
    }
    if missing.is_empty() {
        return Ok(None);
    }
    let source = Source::Chunks { store: Arc::clone(store), chunks: missing.into() };
    Ok(Some((Entry { source, ..entry.clone() }, FileCheck::HashMismatch)))
}

// Opens or creates a file under the install at its full size without truncating what is there.
fn open_asset_file(install_dir: &Path, name: &str, size: u64) -> Result<(PathBuf, std::fs::File), String> {
    let path = safe_join(install_dir, name)?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("Could not create {}: {e}", parent.display()))?;
    }
    if std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_dir()) {
        let _ = std::fs::remove_dir(&path);
    }
    crate::backend::system::fs_util::ready_for_write(&path);
    let file = crate::backend::system::fs_util::retry_while_locked(|| {
        std::fs::OpenOptions::new().create(true).read(true).write(true).truncate(false).open(&path)
    })
    .map_err(|e| crate::backend::system::fs_util::fmt_io(&format!("Could not open {}", path.display()), &e))?;
    file.set_len(size).map_err(|e| {
        let error = TransferError::io_worded(format!("Could not size {}: {e}", path.display()), &e);
        String::from(error.explain_disk_full(&path, size))
    })?;
    Ok((path, file))
}

struct Target {
    path: Box<str>,
    size: u64,
    missing: usize,
}

struct OpenAsset {
    file: Arc<std::fs::File>,
    path: PathBuf,
    remaining: AtomicUsize,
}

struct AssetFiles {
    open: Mutex<HashMap<usize, Arc<OpenAsset>>>,
    before_write: BeforeWrite,
}

impl AssetFiles {
    // Starts an empty set of open asset files.
    fn new(before_write: BeforeWrite) -> Self {
        Self { open: Mutex::new(HashMap::new()), before_write }
    }

    // Returns the open handle for a target file, opening and sizing it on first use.
    fn acquire(&self, install_dir: &Path, target: &Target, index: usize) -> Result<Arc<OpenAsset>, String> {
        if let Some(existing) = self.open.lock().get(&index) {
            return Ok(Arc::clone(existing));
        }
        note_write(&self.before_write);
        let (path, file) = open_asset_file(install_dir, &target.path, target.size)?;
        let mut open = self.open.lock();
        if let Some(existing) = open.get(&index) {
            return Ok(Arc::clone(existing));
        }
        let handle = Arc::new(OpenAsset { file: Arc::new(file), path, remaining: AtomicUsize::new(target.missing) });
        open.insert(index, Arc::clone(&handle));
        Ok(handle)
    }

    // Takes the target's handle out of the open set once its last chunk is written.
    fn release(&self, index: usize) -> Option<Arc<OpenAsset>> {
        self.open.lock().remove(&index)
    }
}

struct JobTarget {
    target_idx: usize,
    offset: u64,
    compressed_size: u64,
    at: usize,
    size: usize,
    hash: Hash,
}

struct ChunkJob {
    name: Arc<str>,
    compressed: bool,
    hash: Hash,
    size: u64,
    compressed_size: u64,
    targets: Vec<JobTarget>,
    local: Option<PathBuf>,
}

// Plans the chunk fetches so a chunk shared by several files is downloaded only once.
fn build_chunk_jobs(files: &[Entry]) -> (Vec<Target>, Vec<ChunkJob>, Vec<peebify_transfer::ChunkSpec>) {
    let mut targets: Vec<Target> = Vec::new();
    let mut jobs: Vec<ChunkJob> = Vec::new();
    let mut specs: Vec<peebify_transfer::ChunkSpec> = Vec::new();
    let mut by_content: HashMap<(Hash, u64, Option<&str>), usize> = HashMap::new();

    for file in files {
        let Source::Chunks { store, chunks } = &file.source else {
            continue;
        };
        let target_idx = targets.len();
        for chunk in chunks.iter() {
            let target = JobTarget {
                target_idx,
                offset: chunk.offset,
                compressed_size: chunk.compressed_size,
                at: chunk.cut.map_or(0, |cut| cut.at as usize),
                size: chunk.size as usize,
                hash: chunk.cut.map_or(Hash::None, |_| chunk.hash),
            };
            let (hash, size, body) = match chunk.cut {
                Some(cut) => (Hash::None, cut.of, cut.of),
                None => (chunk.hash, chunk.size, chunk.compressed_size),
            };
            match by_content.entry((hash, size, chunk.cut.map(|_| &*chunk.name))) {
                std::collections::hash_map::Entry::Occupied(slot) => {
                    jobs[*slot.get()].targets.push(target);
                }
                std::collections::hash_map::Entry::Vacant(slot) => {
                    slot.insert(jobs.len());
                    let name: Arc<str> = Arc::from(&*chunk.name);
                    specs.push(peebify_transfer::ChunkSpec {
                        id: Arc::clone(&name),
                        url: store.url(chunk),
                        size_hint: body,
                    });
                    jobs.push(ChunkJob {
                        local: staged_in(&store.local, &name),
                        name,
                        compressed: store.compressed,
                        hash,
                        size,
                        compressed_size: body,
                        targets: vec![target],
                    });
                }
            }
        }
        targets.push(Target { path: file.path.clone(), size: file.size, missing: chunks.len() });
    }
    (targets, jobs, specs)
}

// Decompresses a fetched chunk when needed and checks its size and checksums, failing on a damaged copy.
fn decode_chunk<'a>(job: &ChunkJob, raw: &'a [u8]) -> Result<std::borrow::Cow<'a, [u8]>, String> {
    let bytes: std::borrow::Cow<[u8]> = if job.compressed {
        let capacity = usize::try_from(job.size)
            .map_err(|_| format!("chunk {} size {} does not fit in memory", job.name, job.size))?;
        std::borrow::Cow::Owned(
            zstd::bulk::decompress(raw, capacity).map_err(|e| format!("chunk {} is not valid zstd: {e}", job.name))?,
        )
    } else {
        std::borrow::Cow::Borrowed(raw)
    };
    if bytes.len() as u64 != job.size {
        return Err(format!("chunk {} decompressed to {} bytes, expected {}", job.name, bytes.len(), job.size));
    }
    job.hash.check(&bytes).map_err(|e| format!("chunk {} failed verification ({e})", job.name))?;
    for target in &job.targets {
        let piece = bytes.get(target.at..target.at.saturating_add(target.size));
        let piece = piece.ok_or_else(|| format!("chunk {} ends before the piece at {}", job.name, target.at))?;
        target.hash.check(piece).map_err(|e| format!("chunk {} failed verification ({e})", job.name))?;
    }
    Ok(bytes)
}

struct ChunkWriter {
    install_dir: PathBuf,
    jobs: Vec<ChunkJob>,
    targets: Vec<Target>,
    files: AssetFiles,
    hooks: Arc<dyn Hooks>,
    ledger: Arc<peebify_transfer::Ledger>,
}

impl ChunkWriter {
    // Checks cancellation, pause, the gaming hold and checkpoint errors between disk operations.
    fn ready(&self) -> Result<(), String> {
        loop {
            if self.hooks.is_cancelled() {
                return Err("Operation cancelled by user.".to_string());
            }
            if let Some(error) = self.ledger.failure() {
                return Err(error.into());
            }
            if !self.hooks.is_paused() && !self.hooks.gate().is_some_and(RunGate::is_held) {
                return Ok(());
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
    }
}

impl ChunkSink for ChunkWriter {
    // Writes a fetched chunk into every file that holds it and hands finished files to the ledger.
    fn accept(&self, index: usize, raw: bytes::Bytes) -> Result<(), ChunkError> {
        let job = &self.jobs[index];
        let bytes = decode_chunk(job, &raw).map_err(ChunkError::Corrupt)?;
        for t in &job.targets {
            self.ready().map_err(ChunkError::Fatal)?;
            let Some(target) = self.targets.get(t.target_idx) else {
                continue;
            };
            let open = self.files.acquire(&self.install_dir, target, t.target_idx).map_err(ChunkError::Fatal)?;
            let piece = &bytes[t.at..t.at + t.size];
            write_all_at(&open.file, piece, t.offset)
                .map_err(|e| ChunkError::Fatal(crate::backend::system::fs_util::fmt_io("Write error", &e)))?;
            self.ledger.note_written(piece.len() as u64);
            let previous = open.remaining.fetch_sub(1, Ordering::SeqCst);
            self.hooks.event(Event::Written { delta: piece.len() as u64 });
            self.hooks.event(Event::Bytes { path: &target.path, delta: t.compressed_size });
            if previous <= 1 {
                if let Some(done) = self.files.release(t.target_idx) {
                    self.ledger.complete_in_place(Arc::clone(&done.file), done.path.clone());
                }
                self.hooks.event(Event::FileDone { path: &target.path });
            }
        }
        Ok(())
    }
}

struct Remaining {
    writer: Arc<ChunkWriter>,
    indexes: Vec<usize>,
}

impl ChunkSink for Remaining {
    // Hands a fetched chunk to the writer under its place in the full list of chunks.
    fn accept(&self, index: usize, raw: bytes::Bytes) -> Result<(), ChunkError> {
        match self.indexes.get(index) {
            Some(at) => self.writer.accept(*at, raw),
            None => Err(ChunkError::Fatal(format!("chunk {index} was not planned"))),
        }
    }
}

// Writes the chunks found staged on disk through the writer and returns the indexes it served.
async fn take_staged(writer: &Arc<ChunkWriter>) -> Result<HashSet<usize>, String> {
    if !writer.jobs.iter().any(|job| job.local.is_some()) {
        return Ok(HashSet::new());
    }
    let writer = Arc::clone(writer);
    crate::backend::system::host::spawn_blocking(move || {
        let mut served = HashSet::new();
        for (index, job) in writer.jobs.iter().enumerate() {
            let Some(path) = &job.local else {
                continue;
            };
            writer.ready()?;
            let Ok(raw) = std::fs::read(path) else {
                continue;
            };
            let playing = crate::backend::system::http::shared_transfer().is_playing();
            match peebify_transfer::beside_game(playing, || writer.accept(index, bytes::Bytes::from(raw))) {
                Ok(()) => {
                    served.insert(index);
                }
                Err(ChunkError::Corrupt(e)) => log::warn!("A pre-downloaded chunk is damaged, so it comes again: {e}"),
                Err(ChunkError::Fatal(e)) => return Err(e),
            }
        }
        Ok(served)
    })
    .await
    .map_err(|e| format!("pre-downloaded chunk task failed: {e}"))?
}

// Downloads chunked entries into their files in place, reading staged chunks first, and creates the empty ones.
async fn fetch_chunked(
    install_dir: &Path,
    files: &[Entry],
    job: Arc<dyn peebify_transfer::JobHooks>,
    hooks: Arc<dyn Hooks>,
    before_write: BeforeWrite,
) -> Result<Sealed, TransferError> {
    let empty: Vec<(Box<str>, u64)> = files
        .iter()
        .filter(|f| matches!(&f.source, Source::Chunks { chunks, .. } if chunks.is_empty()))
        .map(|f| (f.path.clone(), f.size))
        .collect();
    if !empty.is_empty() {
        let install_dir = install_dir.to_path_buf();
        let hooks = Arc::clone(&hooks);
        let before_write = before_write.clone();
        crate::backend::system::host::spawn_blocking(move || -> Result<(), String> {
            for (path, size) in empty {
                peebify_transfer::check_cancel(hooks.as_ref(), "Operation cancelled by user.")?;
                note_write(&before_write);
                open_asset_file(&install_dir, &path, size)?;
                hooks.event(Event::FileDone { path: &path });
            }
            Ok(())
        })
        .await
        .map_err(|e| format!("file setup task failed: {e}"))??;
    }

    let (targets, jobs, specs) = build_chunk_jobs(files);
    if jobs.is_empty() {
        return Ok(Sealed::nothing_written());
    }
    let unique = jobs.len();
    let occurrences: usize = jobs.iter().map(|j| j.targets.len()).sum();
    if occurrences > unique {
        log::info!(
            "{unique} unique chunks cover {occurrences} chunk slots, so {} duplicate downloads are skipped.",
            occurrences - unique
        );
    }

    let ledger = peebify_transfer::Ledger::new(None);
    let writer = Arc::new(ChunkWriter {
        install_dir: install_dir.to_path_buf(),
        jobs,
        targets,
        files: AssetFiles::new(before_write),
        hooks,
        ledger: Arc::clone(&ledger),
    });
    let (report, sealed) = peebify_transfer::chunks::fetch_prepared_chunks(
        &crate::backend::system::http::shared_transfer(),
        job,
        &ledger,
        MAX_CHUNK_BYTES,
        prepare_chunks(writer, specs),
    )
    .await?;
    log::info!(
        "Fetched {} chunk(s), {:.2} GB, {} fetched again after a damaged copy.",
        report.chunks,
        report.bytes as f64 / f64::from(1u32 << 30),
        report.refetched
    );
    Ok(sealed)
}

// Replays local bodies and maps remaining network responses back to their original job indexes.
async fn prepare_chunks(
    writer: Arc<ChunkWriter>,
    specs: Vec<peebify_transfer::ChunkSpec>,
) -> Result<peebify_transfer::chunks::ChunkBatch, String> {
    let unique = specs.len();
    let served = take_staged(&writer).await?;
    if served.is_empty() {
        return Ok((specs, writer));
    }
    let left = unique - served.len();
    log::info!("Read {} chunk(s) from the pre-download, {left} still come from the network.", served.len());
    let (indexes, specs) = specs.into_iter().enumerate().filter(|(i, _)| !served.contains(i)).unzip();
    Ok((specs, Arc::new(Remaining { writer, indexes })))
}

// ------------ Staged Chunks ------------
// A pre-download keeps each chunk's body as it came once its contents check out. Chunks reach the disk in batches and
// only then take their names, so one already kept at its size is whole and is not fetched again.
struct Stash {
    dir: PathBuf,
    jobs: Vec<ChunkJob>,
    hooks: Arc<dyn Hooks>,
    ledger: Arc<peebify_transfer::Ledger>,
}

impl ChunkSink for Stash {
    // Checks a fetched chunk and keeps its body in the staging folder.
    fn accept(&self, index: usize, raw: bytes::Bytes) -> Result<(), ChunkError> {
        let job = self.jobs.get(index).ok_or_else(|| ChunkError::Fatal(format!("chunk {index} was not planned")))?;
        decode_chunk(job, &raw).map_err(ChunkError::Corrupt)?;
        let unnamed = || ChunkError::Fatal(format!("chunk {} has no plain name", job.name));
        let path = staged_chunk(&self.dir, &job.name).ok_or_else(unnamed)?;
        let part = tmp_sibling(&path);
        let file = write_unsynced(&part, &raw).map_err(ChunkError::Fatal)?;
        self.ledger.note_written(raw.len() as u64);
        self.ledger.complete_part(Some(Arc::new(file)), part, path, false, || {});
        self.hooks.event(Event::Written { delta: raw.len() as u64 });
        self.hooks.event(Event::Bytes { path: &job.name, delta: job.compressed_size });
        self.hooks.event(Event::FileDone { path: &job.name });
        Ok(())
    }
}

// Removes the chunks an earlier run wrote but ended before naming, so they no longer take up room.
pub(in crate::backend) fn clear_unnamed_chunks(dir: &Path) {
    for path in std::fs::read_dir(dir).into_iter().flatten().flatten().map(|entry| entry.path()) {
        if path.extension().is_some_and(|extension| extension == "tmp") {
            let _ = std::fs::remove_file(path);
        }
    }
}

// Narrows chunked entries to the chunks not kept in the folder yet, and lists those chunks once each as entries.
pub(in crate::backend) fn unstaged_chunks(dir: &Path, files: &[Entry]) -> (Vec<Entry>, Vec<Entry>) {
    let kept = |chunk: &Chunk| {
        staged_chunk(dir, &chunk.name)
            .and_then(|path| std::fs::metadata(path).ok())
            .is_some_and(|meta| meta.is_file() && meta.len() == chunk.compressed_size)
    };
    let narrowed: Vec<Entry> = files
        .iter()
        .filter_map(|file| {
            let Source::Chunks { store, chunks } = &file.source else {
                return None;
            };
            let missing: Vec<Chunk> = chunks.iter().filter(|chunk| !kept(chunk)).cloned().collect();
            if missing.is_empty() {
                return None;
            }
            Some(Entry { source: Source::Chunks { store: Arc::clone(store), chunks: missing.into() }, ..file.clone() })
        })
        .collect();
    let (_, jobs, _) = build_chunk_jobs(&narrowed);
    let listed = jobs.iter().map(|job| Entry::new(&*job.name, job.compressed_size, Hash::None, "")).collect();
    (narrowed, listed)
}

// Fetches the chunks of the entries into the staging folder, keeping each chunk's body as it came.
pub(in crate::backend) async fn stash_chunks(
    dir: &Path,
    files: &[Entry],
    job: Arc<dyn peebify_transfer::JobHooks>,
    hooks: Arc<dyn Hooks>,
) -> Result<(), String> {
    let (_, jobs, specs) = build_chunk_jobs(files);
    if jobs.is_empty() {
        return Ok(());
    }
    std::fs::create_dir_all(dir).map_err(|e| format!("Could not create {}: {e}", dir.display()))?;
    let ledger = peebify_transfer::Ledger::new(None);
    let stash = Arc::new(Stash { dir: dir.to_path_buf(), jobs, hooks, ledger: Arc::clone(&ledger) });
    let (report, _) = peebify_transfer::fetch_chunks(
        &crate::backend::system::http::shared_transfer(),
        job,
        &ledger,
        specs,
        stash as Arc<dyn ChunkSink>,
        MAX_CHUNK_BYTES,
    )
    .await?;
    log::info!("Pre-downloaded {} chunk(s), {:.2} GB.", report.chunks, report.bytes as f64 / f64::from(1u32 << 30));
    Ok(())
}

// ------------ Publishers ------------
// What each game supplies around a reconcile: manifest, version lookups, install preview, repair and leftovers.
// Adding a game adds a publisher, never a branch in the engine.
pub(in crate::backend) struct Cx<'a> {
    pub(in crate::backend) app: &'a App,
    pub(in crate::backend) profile: &'static GameProfile,
    pub(in crate::backend) dir: &'a Path,
    pub(in crate::backend) purpose: JobKind,
    pub(in crate::backend) job: Arc<dyn peebify_transfer::JobHooks>,
    pub(in crate::backend) record: Option<Arc<Record>>,
}

impl Cx<'_> {
    // Returns the install record the job read before it began, or reads it off the async thread.
    pub(in crate::backend) async fn install_record(&self) -> Arc<Record> {
        match &self.record {
            Some(record) => Arc::clone(record),
            None => Arc::new(super::validator::recorded(self.dir).await),
        }
    }
}

pub(in crate::backend) struct Before {
    pub(in crate::backend) version: Option<String>,
    pub(in crate::backend) record: Arc<Record>,
}

#[derive(Default)]
pub(in crate::backend) struct Leftovers {
    pub(in crate::backend) files: Vec<Leftover>,
    pub(in crate::backend) dirs: Vec<Box<str>>,
    pub(in crate::backend) keep: Vec<Box<str>>,
    pub(in crate::backend) owned: Vec<Box<str>>,
}

#[derive(Clone, Debug, PartialEq)]
pub(in crate::backend) struct Leftover {
    pub(in crate::backend) path: Box<str>,
    pub(in crate::backend) size: Option<u64>,
}

impl Leftover {
    // Makes a leftover whose size is not known.
    pub(in crate::backend) fn new(path: impl Into<Box<str>>) -> Self {
        Self { path: path.into(), size: None }
    }

    // Makes a leftover with a known size.
    pub(in crate::backend) fn sized(path: impl Into<Box<str>>, size: u64) -> Self {
        Self { path: path.into(), size: Some(size) }
    }
}

#[derive(Default)]
pub(in crate::backend) struct Policy {
    pub(in crate::backend) latest: bool,
    pub(in crate::backend) checksums: bool,
    pub(in crate::backend) records: bool,
    pub(in crate::backend) nested: bool,
}

pub(in crate::backend) struct OfficialLauncher {
    pub(in crate::backend) name: &'static str,
    pub(in crate::backend) process: &'static str,
    pub(in crate::backend) beside_game: bool,
}

pub(in crate::backend) trait Publisher: Send + Sync {
    // Builds the manifest of what the game should hold for this job.
    fn manifest<'a>(&'a self, cx: &'a Cx<'a>) -> BoxFuture<'a, Result<Manifest, String>>;

    // Looks up the game's latest version info, skipping any cache when fresh is asked for.
    fn latest<'a>(&'a self, profile: &'a GameProfile, fresh: bool) -> BoxFuture<'a, Result<Value, String>>;

    // Returns the install preview with its download and install sizes, for the chosen quality if any.
    fn preview<'a>(
        &'a self,
        profile: &'a GameProfile,
        quality: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Preview, String>>;

    // Returns the disk room an install needs and a safety factor, by default the larger of the two sizes.
    fn write_space(&self, download: u64, install: u64) -> (u64, f64) {
        (download.max(install), 1.0)
    }

    // Reads the version installed in the folder, by default from the launcher's local version file.
    fn installed_version(&self, dir: &Path) -> Option<String> {
        local_game_version_at(dir)
    }

    // Tells whether an update is still pending beyond the version number, by default never.
    fn update_pending(&self, _profile: &GameProfile, _latest: &Value, _dir: &Path) -> bool {
        false
    }

    // Tells whether an update may lack a patch and fetch most of the game again, by default yes.
    fn may_lack_patch(&self) -> bool {
        true
    }

    // Returns how the game repairs and checks its files, by default with every option off.
    fn policy(&self, _dir: &Path) -> Policy {
        Policy::default()
    }

    // Sorts the files into those that need checking and those the install record vouches for.
    fn triage(&self, record: &Record, dir: &Path, files: &[Entry]) -> Triage {
        record.triage(dir, files)
    }

    // Runs the game's steps after the files are sealed, by default writing its config file.
    fn after_seal<'a>(
        &'a self,
        _job: &'a Arc<JobCore>,
        dir: &'a Path,
        manifest: &'a Manifest,
        sealed: &'a Sealed,
    ) -> BoxFuture<'a, Result<bool, String>> {
        Box::pin(async move { update_game_config_file(sealed, dir, &manifest.version).map(|()| true) })
    }

    // Names the old files only this game knows to remove after a reconcile, by default none.
    fn leftovers<'a>(
        &'a self,
        _cx: &'a Cx<'a>,
        _manifest: &'a Manifest,
        _before: &'a Before,
    ) -> BoxFuture<'a, Leftovers> {
        Box::pin(async { Leftovers::default() })
    }

    // Returns the files of the previous build, by default an empty list.
    fn previous_files<'a>(&'a self, _cx: &'a Cx<'a>, _before: &'a Before) -> BoxFuture<'a, Result<Vec<Entry>, String>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    // Builds the manifest of the next version a pre-download fetches ahead of its release, by default none offered.
    fn predownload<'a>(&'a self, _cx: &'a Cx<'a>) -> BoxFuture<'a, Result<Option<Manifest>, String>> {
        Box::pin(async { Ok(None) })
    }

    // Returns the game's own repair when it has one, or nothing to use the engine's repair.
    fn repair<'a>(
        &'a self,
        _job: &'a Arc<JobCore>,
        _dir: &'a Path,
        _start_ms: i64,
    ) -> Option<BoxFuture<'a, Result<(), String>>> {
        None
    }

    // Returns the game's variant name, such as its region, or nothing when it has none.
    fn variant(&self, _app: &App, _profile: &GameProfile) -> Option<String> {
        None
    }

    // Reads the latest version from the feed's version field.
    fn latest_version(&self, latest: &Value) -> Option<String> {
        latest.get("version").and_then(json_version)
    }

    // Tells why the game may not be launched from this folder, by default never refusing.
    fn launch_refusal(&self, _app: &App, _profile: &GameProfile, _root: &Path, _via_steam: bool) -> Option<String> {
        None
    }

    // Returns the extra launch arguments the game needs, by default none.
    fn launch_args(&self, _app: &App, _profile: &GameProfile, _root: &Path) -> Vec<String> {
        Vec::new()
    }

    // Readies the game's own files just before a launch, by default doing nothing.
    fn before_launch(&self, _app: &App, _profile: &GameProfile, _root: &Path) {}

    // Names the publisher's own launcher, which may write the game's files while it runs, by default none.
    fn official_launcher(&self) -> Option<OfficialLauncher> {
        None
    }

    // Names the resource qualities whose files are on disk, by default none.
    fn qualities_on_disk(&self, _profile: &GameProfile, _root: &Path) -> Vec<String> {
        Vec::new()
    }

    // Lists the parts of the game a player can leave out, by default telling that it has none.
    fn content_packs<'a>(
        &'a self,
        _app: &'a App,
        _profile: &'a GameProfile,
    ) -> BoxFuture<'a, Result<ContentPacks, String>> {
        Box::pin(async { Ok(ContentPacks::default()) })
    }

    // Returns the download and install size of each resource quality, by default none.
    fn quality_sizes<'a>(
        &'a self,
        _profile: &'a GameProfile,
    ) -> BoxFuture<'a, Result<HashMap<String, QualityBytes>, String>> {
        Box::pin(async { Ok(HashMap::new()) })
    }

    // Counts the files in place of each asked resource quality, by default none.
    fn quality_files<'a>(
        &'a self,
        _profile: &'a GameProfile,
        _root: &'a Path,
        _asked: &'a [String],
    ) -> BoxFuture<'a, Result<HashMap<String, QualityFiles>, String>> {
        Box::pin(async { Ok(HashMap::new()) })
    }

    // Forgets any pending work only this game tracks, by default nothing.
    fn forget_pending(&self, _app: &App, _profile_id: &str) {}

    // Names the game's file lists in the resource index format: the one Peebify keeps first, then any the game ships.
    fn local_indexes(&self) -> &'static [&'static str] {
        &[]
    }

    // Raises the game's own frame-rate option before a launch, by default doing nothing.
    fn set_frame_rate(&self, _profile: &GameProfile, _root: &Path) -> Result<(), String> {
        Ok(())
    }
}

// Returns the file list the publisher keeps beside the game, if any.
pub(in crate::backend) fn kept_index<P: Publisher + ?Sized>(publisher: &P) -> Option<&'static str> {
    publisher.local_indexes().first().copied()
}

// Returns the publisher for the game's install mode, the default one when the mode is unknown.
pub(in crate::backend) fn publisher(profile: &GameProfile) -> Arc<dyn Publisher> {
    match InstallMode::of(profile) {
        InstallMode::Default => Arc::new(kuro::Kuro::default()),
        InstallMode::Yostar => Arc::new(yostar::Yostar),
        InstallMode::Gf2 => Arc::new(gf2::Gf2),
        InstallMode::Bluepoch => Arc::new(bluepoch::Bluepoch),
        InstallMode::Hypergryph => Arc::new(hypergryph::Hypergryph),
        InstallMode::Sophon => Arc::new(sophon::Sophon),
        InstallMode::Netease => Arc::new(nte::Nte::default()),
        InstallMode::Bd2 => Arc::new(bd2::Bd2::default()),
        InstallMode::Dna => Arc::new(dna::Dna),
        InstallMode::SilverPalace => Arc::new(silverpalace::SilverPalace),
        InstallMode::Zipped => Arc::new(zipped::Zipped),
        InstallMode::Wwm => Arc::new(wwm::Wwm::default()),
    }
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use peebify_transfer::control::FileEvent as Event;

    use crate::backend::system::fs_util::{md5_hex, TempDir};

    use super::*;

    // ------------ Game Manifests Tests ------------
    // Checksum parsing, file list entries, and the file, segment and chunk executors.

    #[test]
    fn checksums_round_trip_and_anything_else_checks_by_size() {
        let md5 = "5D41402ABC4B2A76B9719D911017C592";
        assert_eq!(Hash::parse(md5).expected(), md5.to_lowercase());
        assert_eq!(Hash::parse("crc64:1157254865370011820"), Hash::Crc64(1157254865370011820));
        assert_eq!(Hash::Crc64(0).expected(), "crc64:0");
        assert_eq!(Hash::parse("crc32:3421780262"), Hash::Crc32(3421780262));
        assert_eq!(Hash::Crc32(7).expected(), "crc32:7");
        assert_eq!(Hash::parse("mm3:18446744073709551615"), Hash::Murmur(u64::MAX));
        assert_eq!(Hash::Murmur(7).expected(), "mm3:7");
        for other in ["", "abc", "crc64:x", "crc32:-1", "crc32:4294967296", "zz41402abc4b2a76b9719d911017c592"] {
            assert_eq!(Hash::parse(other), Hash::None, "{other}");
        }
        assert_eq!(Hash::None.expected(), "");
    }

    #[test]
    fn each_game_repairs_the_way_it_always_did() {
        let policy = |game: &dyn Fn(&Path) -> Policy| {
            let p = game(Path::new("no-such-install"));
            (p.latest, p.checksums, p.records, p.nested)
        };
        assert_eq!(
            policy(&|d| kuro::Kuro::default().policy(d)),
            (false, true, true, false),
            "an install nothing recorded"
        );
        assert_eq!(policy(&|d| yostar::Yostar.policy(d)), (false, false, true, false));
        assert_eq!(policy(&|d| gf2::Gf2.policy(d)), (false, true, true, false), "an install nothing recorded");
        assert_eq!(policy(&|d| bluepoch::Bluepoch.policy(d)), (false, false, false, true));
        assert_eq!(policy(&|d| nte::Nte::default().policy(d)), (true, false, true, false));
        assert_eq!(policy(&|d| sophon::Sophon.policy(d)), (true, true, true, true));
        assert_eq!(
            policy(&|d| hypergryph::Hypergryph.policy(d)),
            (true, true, true, true),
            "an install nothing recorded"
        );
        assert_eq!(
            policy(&|d| bd2::Bd2::default().policy(d)),
            (false, true, true, false),
            "an install nothing recorded"
        );
        assert_eq!(policy(&|d| dna::Dna.policy(d)), (false, true, true, false));
        assert_eq!(policy(&|d| silverpalace::SilverPalace.policy(d)), (false, true, true, false));
        assert_eq!(policy(&|d| zipped::Zipped.policy(d)), (true, true, true, true), "an install nothing recorded");
        assert_eq!(policy(&|d| wwm::Wwm::default().policy(d)), (true, true, true, false));
    }

    #[test]
    fn every_game_that_installs_a_local_index_writes_it_on_repair_too() {
        let kept = super::super::validator::LOCAL_INDEX_FILE;
        assert_eq!(kuro::Kuro::default().local_indexes(), [kept, "OriginResource.json"]);
        assert_eq!(kept_index(&yostar::Yostar), Some(kept));
        assert_eq!(kept_index(&gf2::Gf2), Some(kept), "a GF2 repair writes the index its install writes");
        assert_eq!(kept_index(&bluepoch::Bluepoch), Some(kept));
        assert!(sophon::Sophon.local_indexes().is_empty());
        assert!(nte::Nte::default().local_indexes().is_empty());
        assert!(hypergryph::Hypergryph.local_indexes().is_empty());
        assert!(bd2::Bd2::default().local_indexes().is_empty());
        assert!(dna::Dna.local_indexes().is_empty());
        assert!(silverpalace::SilverPalace.local_indexes().is_empty());
        assert!(zipped::Zipped.local_indexes().is_empty());
        assert!(wwm::Wwm::default().local_indexes().is_empty());
    }

    #[test]
    fn the_latest_version_is_read_from_the_feeds_version() {
        assert_eq!(
            gf2::Gf2.latest_version(&json!({ "version": " 1.2.3 ", "clientVersion": "9" })).as_deref(),
            Some("1.2.3")
        );
        assert_eq!(yostar::Yostar.latest_version(&json!({ "version": 7 })).as_deref(), Some("7"));
        assert_eq!(sophon::Sophon.latest_version(&json!({ "version": null })), None);
        assert_eq!(nte::Nte::default().latest_version(&json!({})), None);
    }

    #[test]
    fn file_list_entries_read_either_size_and_their_own_url_first() {
        let listed = json!({ "dest": "Client/a.pak", "size": "12", "md5": "5d41402abc4b2a76b9719d911017c592" });
        let entry = Entry::from_json(&listed, "https://cdn.example/game/");
        assert_eq!((&*entry.path, entry.size), ("Client/a.pak", 12));
        assert_eq!(entry.url(), "https://cdn.example/game/Client/a.pak");
        let own = json!({ "dest": "b.pak", "size": 3, "fullUrl": "https://other.example/b.pak" });
        assert_eq!(Entry::from_json(&own, "https://cdn.example").url(), "https://other.example/b.pak");
        assert_eq!(Entry::from_json(&json!({ "dest": "c.pak" }), "").url(), "");
        let named = Entry::from_json(&json!({ "dest": "Res/kr_goback@2x.png", "size": 1 }), "https://cdn.example/g");
        assert_eq!(&*named.path, "Res/kr_goback@2x.png");
        assert_eq!(named.url(), "https://cdn.example/g/Res/kr_goback%402x.png");
        let own = json!({ "dest": "d e.pak", "fullUrl": "https://other.example/d%20e.pak" });
        assert_eq!(Entry::from_json(&own, "https://cdn.example").url(), "https://other.example/d%20e.pak");
        assert_eq!(json_u64(Some(&json!(" 7 "))), Some(7));
        assert_eq!(json_u64(Some(&json!(null))), None);
        let shown = entry.to_json();
        assert_eq!(shown["size"], "12");
        assert_eq!(shown["fullUrl"], "https://cdn.example/game/Client/a.pak");
    }

    #[test]
    fn url_entries_become_transfer_specs_under_the_install() {
        let dir = Path::new(if cfg!(windows) { r"C:\game" } else { "/game" });
        let files = [
            Entry::new("Client/a.pak", 4, Hash::Crc64(9), "https://cdn.example/a.pak").live(),
            Entry::new("game.7z.001", 8, Hash::None, "https://cdn.example/game.7z.001"),
        ];
        let specs = file_specs(dir, &files, &None).unwrap().files;
        assert_eq!(specs[0].id, "Client/a.pak");
        assert_eq!(specs[0].path, dir.join("Client").join("a.pak"));
        assert_eq!((specs[0].size, specs[0].md5.as_str(), specs[0].live), (4, "crc64:9", true));
        assert_eq!((specs[1].md5.as_str(), specs[1].live), ("", false));
        assert_eq!(specs[1].url, "https://cdn.example/game.7z.001");
        assert!(file_specs(dir, &[Entry::new("../x", 1, Hash::None, "")], &None).is_err());
    }

    struct NoHooks;

    impl peebify_transfer::control::Control for NoHooks {
        fn is_cancelled(&self) -> bool {
            false
        }
    }

    impl Hooks for NoHooks {
        fn event(&self, _event: Event) {}
    }

    fn md5_of(bytes: &[u8]) -> [u8; 16] {
        let mut md5 = [0u8; 16];
        hex::decode_to_slice(md5_hex(bytes), &mut md5).unwrap();
        md5
    }

    fn chunked(name: &str, compressed: bool, parts: &[&[u8]]) -> Entry {
        let mut offset = 0u64;
        let chunks: Vec<Chunk> = parts
            .iter()
            .map(|bytes| {
                let chunk = Chunk {
                    name: hex::encode(md5_of(bytes)).into(),
                    hash: Hash::Md5(md5_of(bytes)),
                    offset,
                    compressed_size: bytes.len() as u64,
                    size: bytes.len() as u64,
                    cut: None,
                };
                offset += bytes.len() as u64;
                chunk
            })
            .collect();
        let store = Arc::new(Store { prefix: "https://cdn.example.com/chunks/".into(), compressed, local: Vec::new() });
        Entry {
            path: name.into(),
            size: offset,
            hash: Hash::Md5(md5_of(&parts.concat())),
            source: Source::Chunks { store, chunks: chunks.into() },
            live: false,
        }
    }

    fn chunk_offsets(entry: &Entry) -> Vec<u64> {
        match &entry.source {
            Source::Chunks { chunks, .. } => chunks.iter().map(|c| c.offset).collect(),
            _ => Vec::new(),
        }
    }

    #[test]
    fn a_chunked_entry_fetches_its_chunks_and_samples_the_largest() {
        let entry = chunked("Data/blob.blk", false, &[b"aaaa", b"bbbbbb"]);
        assert!(entry.chunked());
        assert_eq!(entry.url(), "");
        assert_eq!(entry.fetch_size(), 10);
        let (size, url) = entry.sample().unwrap();
        assert_eq!(size, 6);
        assert_eq!(url, format!("https://cdn.example.com/chunks/{}", hex::encode(md5_of(b"bbbbbb"))));
        assert!(entry.to_json()["fullUrl"].is_null());
    }

    #[test]
    fn a_scan_narrows_a_chunked_file_to_the_chunks_that_fail() {
        let dir = TempDir::new("chunk-scan");
        let entry = chunked("Data/blob.blk", false, &[b"aaaa", b"bbbb", b"cccc"]);
        let path = dir.0.join("Data").join("blob.blk");
        let scan =
            |scratch: &mut Vec<u8>| scan_chunks(&path, &entry, scratch, &AtomicBool::new(false), |_| {}).unwrap();
        let mut scratch = Vec::new();

        let (missing, check) = scan(&mut scratch).unwrap();
        assert_eq!((chunk_offsets(&missing), check), (vec![0, 4, 8], FileCheck::Missing));
        dir.write("Data/blob.blk", b"aaaa");
        assert_eq!(scan(&mut scratch).unwrap().1, FileCheck::SizeMismatch);

        dir.write("Data/blob.blk", b"aaaa\0\0\0\0cccc");
        let (gap, check) = scan(&mut scratch).unwrap();
        assert_eq!((chunk_offsets(&gap), check), (vec![4], FileCheck::HashMismatch));
        assert_eq!((gap.size, gap.fetch_size()), (12, 4));

        dir.write("Data/blob.blk", b"aaaabbbbcccc");
        assert!(scan(&mut scratch).is_none());
    }

    fn cut_from(path: &str, pack: &str, body: &[u8], cuts: &[(u64, u64)]) -> Entry {
        let mut offset = 0;
        let chunks: Vec<Chunk> = cuts
            .iter()
            .map(|(at, size)| {
                let bytes = &body[*at as usize..(*at + *size) as usize];
                offset += size;
                Chunk {
                    name: pack.into(),
                    hash: Hash::Murmur(peebify_transfer::fsx::Murmur::of(bytes)),
                    offset: offset - size,
                    compressed_size: *size,
                    size: *size,
                    cut: Some(Cut { at: *at, of: body.len() as u64 }),
                }
            })
            .collect();
        let store = Arc::new(Store { prefix: "https://cdn.example".into(), compressed: false, local: Vec::new() });
        let source = Source::Chunks { store, chunks: chunks.into() };
        Entry { path: path.into(), size: offset, hash: Hash::Murmur(1), source, live: false }
    }

    #[tokio::test]
    async fn pieces_cut_from_one_pack_come_from_a_single_fetch_of_it() {
        let dir = TempDir::new("chunk-cuts");
        let pack = b"--first--second--";
        let (both, one) = ([(2, 5), (9, 6)], [(9, 6)]);
        let files = [cut_from("a.mpk", "v1/pak7.txt", pack, &both), cut_from("b.bin", "v1/pak7.txt", pack, &one)];
        assert_eq!(files[0].fetch_size(), 11, "only the wanted bytes count");
        let (_, jobs, specs) = build_chunk_jobs(&files);
        assert_eq!((jobs.len(), specs.len()), (1, 1));
        assert_eq!((specs[0].url.as_str(), specs[0].size_hint), ("https://cdn.example/v1/pak7.txt", 17));

        let (writer, ledger) = writer_for(&dir, &files);
        for damaged in [&b"--first--sec0nd--"[..], b"--first--sec", b""] {
            let refused = writer.accept(0, bytes::Bytes::copy_from_slice(damaged));
            assert!(matches!(refused, Err(ChunkError::Corrupt(_))), "{} byte(s)", damaged.len());
        }
        assert!(!dir.0.join("a.mpk").exists(), "a damaged pack writes nothing");
        writer.accept(0, bytes::Bytes::from_static(pack)).unwrap();
        ledger.seal().await.unwrap();
        assert_eq!(std::fs::read(dir.0.join("a.mpk")).unwrap(), b"firstsecond");
        assert_eq!(std::fs::read(dir.0.join("b.bin")).unwrap(), b"second");

        dir.write("a.mpk", b"firstSECOND");
        let scan = scan_chunks(&dir.0.join("a.mpk"), &files[0], &mut Vec::new(), &AtomicBool::new(false), |_| {});
        assert_eq!(chunk_offsets(&scan.unwrap().unwrap().0), [5]);
    }

    fn segmented(path: &str, parts: &[(&[u8], u64)]) -> Entry {
        let whole = parts.iter().flat_map(|(bytes, _)| bytes.iter().copied()).collect::<Vec<u8>>();
        let mut dst = 0;
        let segments: Vec<Segment> = parts
            .iter()
            .map(|(bytes, src)| {
                let part = Segment { src: *src, dst, size: bytes.len() as u64, md5: md5_of(bytes) };
                dst += part.size;
                part
            })
            .collect();
        Entry {
            path: path.into(),
            size: whole.len() as u64,
            hash: Hash::Md5(md5_of(&whole)),
            source: Source::Segments { object: "https://cdn.example/Res/pak".into(), parts: segments.into() },
            live: true,
        }
    }

    fn pieces(entry: &Entry) -> Vec<(u64, u64)> {
        match &entry.source {
            Source::Segments { parts, .. } => parts.iter().map(|p| (p.src, p.dst)).collect(),
            _ => Vec::new(),
        }
    }

    #[test]
    fn pieces_and_zips_are_fetched_into_their_files_and_empty_files_are_only_made() {
        let dir = Path::new(if cfg!(windows) { r"C:\game" } else { "/game" });
        let zipped = Entry {
            source: Source::Zip { url: "https://cdn.example/a.dll.zip".into(), size: 3, hash: Hash::Md5([1; 16]) },
            ..Entry::new("NTEGlobal/a.dll", 9, Hash::None, "")
        };
        let files = [segmented("big.pak", &[(b"head", 0), (b"tail", 40)]), segmented("none.bin", &[]), zipped];
        let specs = file_specs(dir, &files, &None).unwrap();
        assert_eq!(specs.empty, vec![("none.bin".into(), 0)]);
        let ranges: Vec<_> = specs.files.iter().map(|s| (s.id.as_str(), s.size, s.source_offset)).collect();
        assert_eq!(ranges, vec![("big.pak", 4, 0), ("big.pak", 4, 40), ("NTEGlobal/a.dll", 3, 0)]);
        assert_eq!(specs.files[0].url, "https://cdn.example/Res/pak");
        assert_eq!(specs.files[2].path, dir.join("NTEGlobal").join("a.dll.peebify-zip"));
        assert_eq!(specs.zips[0].1.as_ref(), "NTEGlobal/a.dll");
        assert_eq!(files[0].fetch_size(), 8);
        assert!(!files[2].in_place() && files[2].sample().is_none());
    }

    #[test]
    fn files_of_one_solid_stream_share_its_download() {
        let dir = Path::new(if cfg!(windows) { r"C:\game" } else { "/game" });
        let stream = Arc::new(Solid {
            url: "https://cdn.example/setup.exe".into(),
            offset: 32,
            size: 90,
            hash: Hash::Md5([2; 16]),
            props: 0x5d,
            dict: 1 << 16,
            unpacked: 500,
        });
        let packed = |path: &str, at, share| Entry {
            source: Source::Solid { stream: Arc::clone(&stream), at, share },
            ..Entry::new(path, 5, Hash::None, "")
        };
        let files = [packed("Resources.mpk", 100, 90), packed("Resources.mpkinfo", 105, 0)];
        let specs = file_specs(dir, &files, &None).unwrap();
        let fetched: Vec<_> = specs.files.iter().map(|s| (s.id.as_str(), s.size, s.source_offset, s.slice)).collect();
        assert_eq!(fetched, [("Resources.mpk", 90, 32, true)]);
        assert_eq!(specs.files[0].path, dir.join("Resources.mpk.peebify-zip"));
        assert_eq!((specs.solids.len(), specs.solids[0].2.len()), (1, 2));
        assert_eq!(files.iter().map(Entry::fetch_size).sum::<u64>(), 90);
        assert!(!files[0].in_place() && files[0].sample().is_none());
    }

    #[test]
    fn a_scan_narrows_a_segmented_file_to_the_pieces_that_fail() {
        let dir = TempDir::new("segment-scan");
        let entry = segmented("big.pak", &[(b"first block", 0), (b"second block", 100)]);
        let path = dir.0.join("big.pak");
        let scan =
            |quick| scan_segments(&path, &entry, quick, &mut Vec::new(), &AtomicBool::new(false), |_| {}).unwrap();
        let narrowed = |found: Option<(Entry, FileCheck)>| found.map(|(e, check)| (pieces(&e), check));
        let second = vec![(100, 11)];

        assert_eq!(narrowed(scan(false)), Some((vec![(0, 0), (100, 11)], FileCheck::Missing)));
        dir.write("big.pak", b"first blockSECOND BLOCK");
        assert_eq!(narrowed(scan(false)), Some((second.clone(), FileCheck::HashMismatch)));
        assert_eq!(scan(true), None, "a quick check compares sizes only");
        dir.write("big.pak", b"first block");
        assert_eq!(
            narrowed(scan(false)),
            Some((second.clone(), FileCheck::HashMismatch)),
            "a short file keeps its good block"
        );
        assert_eq!(scan(true).map(|(_, check)| check), Some(FileCheck::SizeMismatch));
        dir.write("big.pak", b"first blocksecond block and more");
        assert_eq!(
            narrowed(scan(false)),
            Some((second.clone(), FileCheck::HashMismatch)),
            "a long file is cut by its last block"
        );

        dir.write("big.pak", b"first block\0\0\0\0\0\0\0\0\0\0\0\0");
        dir.write("big.pak.peebify-pending", b"");
        assert_eq!(
            narrowed(scan(true)),
            Some((second, FileCheck::HashMismatch)),
            "an unfinished file is checked block by block"
        );
        assert!(pending_marker(&path).exists());
        dir.write("big.pak", b"first blocksecond block");
        assert_eq!(scan(true), None);
        assert!(!pending_marker(&path).exists(), "a whole file loses its marker");
        assert!(scan_segments(&path, &entry, false, &mut Vec::new(), &AtomicBool::new(true), |_| {}).is_err());
    }

    fn writer_for(dir: &TempDir, files: &[Entry]) -> (ChunkWriter, Arc<peebify_transfer::Ledger>) {
        let (targets, jobs, _) = build_chunk_jobs(files);
        let ledger = peebify_transfer::Ledger::new(None);
        let writer = ChunkWriter {
            install_dir: dir.0.clone(),
            jobs,
            targets,
            files: AssetFiles::new(None),
            hooks: Arc::new(NoHooks),
            ledger: Arc::clone(&ledger),
        };
        (writer, ledger)
    }

    #[tokio::test]
    #[ignore = "fetches about 900 MB from the game's own server"]
    async fn a_small_part_of_where_winds_meet_arrives_whole() {
        use crate::backend::downloads::engine::{FileProgress, TransferJob};
        use crate::backend::library::game_profiles;
        use crate::backend::system::fs_util::checksum_file;
        let profile = game_profiles::profile("wwm");
        game_profiles::set_content_tags("wwm", Some(Vec::new()));
        let (dir, app) = (TempDir::new("wwm-live"), App::new());
        let core = JobCore::new(app.clone(), JobKind::Install, profile);
        let job = TransferJob::new(&core, dir.path(), None).shared();
        let cx = Cx { app: &app, profile, dir: dir.path(), purpose: JobKind::Install, job, record: None };
        let game = publisher(profile);
        println!("latest {}", game.latest(profile, true).await.unwrap());
        let preview = game.preview(profile, None).await.unwrap();
        println!("{} to download, {} installed, {:?}", preview.download_bytes, preview.install_bytes, preview.parts);
        let manifest = game.manifest(&cx).await.unwrap();
        assert_eq!(manifest.groups, ["pkg", "pkg_en", "pkg_English"]);
        let small = |entry: &&Entry| entry.path.starts_with("Resources") || entry.size < 200_000_000;
        let packs = manifest.entries.iter().filter(|entry| entry.path.contains("Patch/Patch") && small(entry)).take(3);
        let loose = manifest.entries.iter().filter(|entry| !entry.path.contains("Patch/Patch") && small(entry));
        let wanted: Vec<Entry> = packs.chain(loose.step_by(3)).cloned().collect();
        let (bytes, count) = (wanted.iter().map(Entry::fetch_size).sum::<u64>(), wanted.len());
        println!("{} entries, fetching {count} of them, {bytes} bytes", manifest.entries.len());
        let hooks = Arc::new(FileProgress::transfer(&core));
        fetch_entries(dir.path(), &wanted, Arc::clone(&cx.job), hooks, None).await.unwrap();
        for entry in &wanted {
            let path = dir.path().join(&*entry.path);
            assert_eq!(std::fs::metadata(&path).unwrap().len(), entry.size, "{}", entry.path);
            if !matches!(entry.source, Source::Chunks { .. }) || !entry.path.contains("Patch/Patch") {
                let sum = checksum_file(&path, &entry.hash.expected(), &mut || false, &mut |_| {});
                assert_eq!(sum.unwrap(), entry.hash.expected(), "{}", entry.path);
            }
        }
        game_profiles::set_content_tags("wwm", None);
    }

    #[tokio::test]
    #[ignore = "local staged file throughput and checkpoint timing"]
    async fn benchmark_staged_replay() {
        use crate::backend::downloads::engine::TransferJob;
        use std::time::{Duration, Instant};
        let dir = TempDir::new("staged-replay");
        let mut files = Vec::new();
        let mut sources = Vec::new();
        let mut bytes = 0u64;
        for i in 0..4096u32 {
            let size = [64, 4096, 16384, 65536][i as usize % 4];
            let mut data = vec![7u8; size];
            data[..4].copy_from_slice(&i.to_le_bytes());
            bytes += size as u64;
            files.push(chunked(&format!("out-{i}"), false, &[&data]));
            sources.push(dir.write(&format!("part-{i}"), &data));
        }
        let (mut writer, ledger) = writer_for(&dir, &files);
        let (_, _, specs) = build_chunk_jobs(&files);
        for (job, path) in writer.jobs.iter_mut().zip(sources) {
            job.local = Some(path);
        }
        let core = JobCore::new(App::new(), JobKind::Install, crate::backend::library::game_profiles::profile("wuwa"));
        let job = TransferJob::new(&core, dir.path(), None).shared();
        let rt = crate::backend::system::http::shared_transfer();
        let start = Instant::now();
        let (report, _) = peebify_transfer::chunks::fetch_prepared_chunks(&rt, job, &ledger, MAX_CHUNK_BYTES, async {
            let batch = prepare_chunks(Arc::new(writer), specs).await?;
            assert!(batch.0.is_empty());
            tokio::time::timeout(Duration::from_secs(30), async {
                while ledger.checkpoints() == 0 && ledger.failure().is_none() {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("the checkpoint worker did not run during staging");
            assert!(ledger.checkpoints() > 0);
            Ok(batch)
        })
        .await
        .unwrap();
        println!("staged files=4096 bytes={bytes} checkpoints={} elapsed={:?}", ledger.checkpoints(), start.elapsed());
        assert_eq!(report.chunks, 0);
        assert!(!ledger.has_pending());
        for i in 0..4096u32 {
            assert_eq!(
                std::fs::read(dir.path().join(format!("out-{i}"))).unwrap(),
                std::fs::read(dir.path().join(format!("part-{i}"))).unwrap()
            );
        }
    }

    struct Gated(RunGate);

    impl Control for Gated {
        fn is_cancelled(&self) -> bool {
            self.0.is_cancelled()
        }
        fn gate(&self) -> Option<&RunGate> {
            Some(&self.0)
        }
    }

    impl Hooks for Gated {
        fn event(&self, event: Event) {
            if matches!(event, Event::FileDone { path: "first" }) {
                self.0.pause();
            }
        }
    }

    #[tokio::test]
    async fn a_staged_chunk_takes_its_name_only_once_a_batch_reached_the_disk() {
        let dir = TempDir::new("stash");
        let files = [chunked("asset", false, &[b"aaa", b"bbbb"])];
        let (_, jobs, _) = build_chunk_jobs(&files);
        let named: Vec<PathBuf> = jobs.iter().map(|job| super::staged_chunk(&dir.0, &job.name).unwrap()).collect();
        let ledger = peebify_transfer::Ledger::new(None);
        let stash = Stash { dir: dir.0.clone(), jobs, hooks: Arc::new(NoHooks), ledger: Arc::clone(&ledger) };
        stash.accept(0, bytes::Bytes::from_static(b"aaa")).unwrap();
        stash.accept(1, bytes::Bytes::from_static(b"bbbb")).unwrap();
        assert!(ledger.has_pending() && named.iter().all(|path| !path.exists()));
        assert_eq!(super::unstaged_chunks(&dir.0, &files).1.len(), 2, "a chunk not flushed yet is fetched again");
        ledger.seal().await.unwrap();
        assert_eq!(std::fs::read(&named[0]).unwrap(), b"aaa");
        assert_eq!(std::fs::read(&named[1]).unwrap(), b"bbbb");
        assert!(super::unstaged_chunks(&dir.0, &files).1.is_empty());
        assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 2, "no temporary file is left");
    }

    #[tokio::test]
    async fn chunks_an_ended_run_never_named_are_cleared_and_the_named_ones_stay() {
        let dir = TempDir::new("unnamed");
        let files = [chunked("asset", false, &[b"aaa", b"bbbb"])];
        let (_, jobs, _) = build_chunk_jobs(&files);
        let named: Vec<PathBuf> = jobs.iter().map(|job| super::staged_chunk(&dir.0, &job.name).unwrap()).collect();
        let ledger = peebify_transfer::Ledger::new(None);
        let stash = Stash { dir: dir.0.clone(), jobs, hooks: Arc::new(NoHooks), ledger: Arc::clone(&ledger) };
        stash.accept(0, bytes::Bytes::from_static(b"aaa")).unwrap();
        ledger.seal().await.unwrap();
        stash.accept(1, bytes::Bytes::from_static(b"bbbb")).unwrap();
        assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 2);
        super::clear_unnamed_chunks(&dir.0);
        assert!(named[0].exists());
        assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 1);
        super::clear_unnamed_chunks(&dir.0.join("missing"));
    }

    #[tokio::test]
    async fn pause_between_two_destinations_of_one_local_chunk() {
        use std::time::Duration;
        for cancel in [false, true] {
            let dir = TempDir::new("paused-target");
            let files = [chunked("first", false, &[b"shared"]), chunked("second", false, &[b"shared"])];
            let (mut writer, ledger) = writer_for(&dir, &files);
            let (_, _, specs) = build_chunk_jobs(&files);
            writer.jobs[0].local = Some(dir.write("part", b"shared"));
            let control = Arc::new(Gated(RunGate::new()));
            writer.hooks = control.clone();
            let mut task = tokio::spawn(prepare_chunks(Arc::new(writer), specs));
            tokio::time::timeout(Duration::from_secs(5), async {
                while !control.0.is_paused() {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .unwrap();
            assert!(tokio::time::timeout(Duration::from_millis(75), &mut task).await.is_err());
            assert_eq!(std::fs::read(dir.path().join("first")).unwrap(), b"shared");
            assert!(!dir.path().join("second").exists());
            if cancel {
                control.0.cancel();
            } else {
                control.0.resume();
            }
            let result = tokio::time::timeout(Duration::from_secs(5), task).await.unwrap().unwrap();
            ledger.seal().await.unwrap();
            if cancel {
                assert!(result.is_err());
                assert!(!dir.path().join("second").exists());
            } else {
                assert!(result.unwrap().0.is_empty());
                assert_eq!(std::fs::read(dir.path().join("second")).unwrap(), b"shared");
            }
        }
    }

    #[tokio::test]
    #[ignore = "run with cargo xtask benchmark"]
    async fn benchmark_staged_cancellation() {
        use std::time::{Duration, Instant};
        let dir = TempDir::new("cancel-staged");
        let files = [chunked("asset", false, &[b"aaa"])];
        let path = dir.write("part", b"aaa");
        let mut latency = Vec::new();
        for i in 0..25 {
            let (mut writer, _) = writer_for(&dir, &files);
            let (_, _, specs) = build_chunk_jobs(&files);
            writer.jobs[0].local = Some(path.clone());
            let control = Arc::new(Gated(RunGate::new()));
            control.0.pause();
            writer.hooks = control.clone();
            let mut task = tokio::spawn(prepare_chunks(Arc::new(writer), specs));
            assert!(tokio::time::timeout(Duration::from_millis(30 + i), &mut task).await.is_err());
            let start = Instant::now();
            control.0.cancel();
            assert!(tokio::time::timeout(Duration::from_secs(2), task).await.unwrap().unwrap().is_err());
            latency.push(start.elapsed());
            assert!(!dir.path().join("asset").exists());
        }
        latency.sort_unstable();
        println!("paused staged cancellation median={:?} p95={:?}", latency[12], latency[23]);
    }

    #[tokio::test]
    async fn replay_honors_pause_resume_and_cancel_and_preserves_network_indexes() {
        use std::time::Duration;
        for cancel in [true, false] {
            let dir = TempDir::new("paused-staged");
            let files = [chunked("asset", false, &[b"aaa", b"bbb"])];
            let (mut writer, ledger) = writer_for(&dir, &files);
            let (_, _, specs) = build_chunk_jobs(&files);
            writer.jobs[0].local = Some(dir.write("part", b"aaa"));
            let control = Arc::new(Gated(RunGate::new()));
            control.0.pause();
            writer.hooks = control.clone();
            let mut task = tokio::spawn(prepare_chunks(Arc::new(writer), specs));
            assert!(tokio::time::timeout(Duration::from_millis(100), &mut task).await.is_err());
            assert!(!dir.path().join("asset").exists());
            if cancel {
                control.0.cancel();
                assert!(tokio::time::timeout(Duration::from_secs(2), task).await.unwrap().unwrap().is_err());
                assert!(!dir.path().join("asset").exists());
            } else {
                control.0.resume();
                let (remaining, sink) =
                    tokio::time::timeout(Duration::from_secs(2), task).await.unwrap().unwrap().unwrap();
                assert_eq!(remaining.len(), 1);
                sink.accept(0, bytes::Bytes::from_static(b"bbb")).unwrap();
                ledger.seal().await.unwrap();
                assert_eq!(std::fs::read(dir.path().join("asset")).unwrap(), b"aaabbb");
            }
        }
    }

    #[test]
    fn staging_subsets_keep_every_unstaged_offset_and_request_each_missing_body_once() {
        let parts: [&[u8]; 3] = [b"x", b"yy", b"zzz"];
        let files = [chunked("one", false, &parts), chunked("two", false, &parts)];
        for mask in 0..8u32 {
            let dir = TempDir::new("staging-subset");
            let mut missing = Vec::new();
            let mut offset = 0;
            for (i, bytes) in parts.iter().enumerate() {
                if mask & (1 << i) != 0 {
                    std::fs::write(dir.0.join(hex::encode(md5_of(bytes))), bytes).unwrap();
                } else {
                    missing.push(offset);
                }
                offset += bytes.len() as u64;
            }
            let (remaining, listed) = super::unstaged_chunks(&dir.0, &files);
            assert_eq!(listed.len(), missing.len());
            assert_eq!(remaining.len(), if missing.is_empty() { 0 } else { files.len() });
            for file in remaining {
                assert_eq!(chunk_offsets(&file), missing);
            }
        }
    }

    #[test]
    #[ignore = "run with cargo xtask benchmark"]
    fn benchmark_shared_chunk_manifest() {
        for count in [1_000, 100_000] {
            let template = chunked("file", false, &[b"one", b"two", b"one"]);
            let files: Vec<_> =
                (0..count).map(|i| Entry { path: format!("asset-{i}").into(), ..template.clone() }).collect();
            #[cfg(feature = "bench-alloc")]
            let sample = crate::allocations::Sample::start();
            let start = std::time::Instant::now();
            let (targets, jobs, specs) = build_chunk_jobs(&files);
            #[cfg(feature = "bench-alloc")]
            sample.finish("manifest");
            println!("{count} entries with shared chunks: {:?}", start.elapsed());
            assert_eq!(targets.len(), count);
            assert_eq!((jobs.len(), specs.len()), (2, 2));
            assert_eq!(jobs.iter().map(|job| job.targets.len()).sum::<usize>(), 3 * count);
        }
    }

    #[tokio::test]
    async fn one_fetched_chunk_lands_in_every_file_that_holds_it_and_finished_files_wait_for_the_ledger() {
        use peebify_transfer::ChunkSink;
        let dir = TempDir::new("chunk-writer");
        let files = [chunked("a.bin", false, &[b"hello ", b"world"]), chunked("sub/b.bin", false, &[b"world", b"!!"])];
        let (writer, ledger) = writer_for(&dir, &files);
        assert_eq!(writer.jobs.len(), 3, "the shared chunk is fetched once");

        for (index, job) in writer.jobs.iter().enumerate() {
            let body = [&b"hello "[..], b"world", b"!!"].into_iter().find(|b| job.hash.check(b).is_ok()).unwrap();
            writer.accept(index, bytes::Bytes::copy_from_slice(body)).unwrap();
        }
        let waiting = ledger.has_pending();
        let open_after = writer.files.open.lock().len();
        ledger.seal().await.unwrap();

        assert_eq!(std::fs::read(dir.0.join("a.bin")).unwrap(), b"hello world");
        assert_eq!(std::fs::read(dir.0.join("sub").join("b.bin")).unwrap(), b"world!!");
        assert!(waiting, "finished files wait for the ledger instead of a flush each");
        assert_eq!(open_after, 0);
    }

    #[test]
    fn a_damaged_or_mismatched_chunk_is_sent_back_for_another_fetch() {
        use peebify_transfer::{ChunkError, ChunkSink};
        let dir = TempDir::new("chunk-damaged");
        let (writer, _ledger) = writer_for(&dir, &[chunked("a.bin", true, &[b"payload"])]);

        let garbage = writer.accept(0, bytes::Bytes::from_static(b"not zstd at all"));
        assert!(matches!(garbage, Err(ChunkError::Corrupt(ref why)) if why.contains("not valid zstd")), "{garbage:?}");

        let wrong = zstd::bulk::compress(b"PAYLOAD", 0).unwrap();
        let mismatch = writer.accept(0, bytes::Bytes::from(wrong));
        assert!(
            matches!(mismatch, Err(ChunkError::Corrupt(ref why)) if why.contains("failed verification")),
            "{mismatch:?}"
        );

        let right = zstd::bulk::compress(b"payload", 0).unwrap();
        writer.accept(0, bytes::Bytes::from(right)).unwrap();
        assert_eq!(std::fs::read(dir.0.join("a.bin")).unwrap(), b"payload");
    }
}
