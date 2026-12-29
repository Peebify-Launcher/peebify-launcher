// ------------ Neverness to Everness ------------
// An encrypted resource list whose files come from md5-and-size URLs, whole or in blocks.
// Builds the manifest and pre-download of the chosen edition (UHD or HD), and answers the install preview and voices.

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use aes::cipher::block_padding::Pkcs7;
use aes::cipher::{BlockModeDecrypt, KeyIvInit};
use futures_util::future::BoxFuture;
use parking_lot::Mutex;
use serde_json::{json, Value};

use peebify_transfer::Sealed;

use super::quality::{
    count_present, forget_quality_switch, installed_quality, launch_quality, note_quality_switch, selected_quality,
    QualityBytes, QualityFiles,
};
use crate::backend::downloads::engine::{JobCore, JobKind};
use crate::backend::downloads::install::{merge_parts, ContentPack, ContentPacks, Preview};
use crate::backend::downloads::manifest::{
    md5_from_hex, Base, Before, Cx, Delta, Entry, Hash, Leftover, Leftovers, Manifest, Patch, Policy, Publisher,
    Segment, Source,
};
use crate::backend::downloads::validator::{self, Record, RecordEntry, Triage};
use crate::backend::downloads::{extract, members};
use crate::backend::library::game_profiles::{self, Endpoint, EndpointList, GameProfile};
use crate::backend::system::fs_util::{ini_key_value, manifest_key, md5_hex};
use crate::backend::system::host::{self, App};
use crate::backend::system::http;

type Aes128CbcDec = cbc::Decryptor<aes::Aes128>;

const CONTAINER_MAGIC: &[u8] = b"PatcherXML0\0";
const CONTAINER_HEADER_LEN: usize = 16;
const CRYPTO_IV: &[u8; 16] = b"PatcherSDK000000";
const BASE_TAG: &str = "baseTag";
const LAUNCHER_DIR: &str = "NTEGlobal";
const GAME_DIR: &str = "Client/WindowsNoEditor";
const GAME_EXE: &str = "Client/WindowsNoEditor/HT/Binaries/Win64/HTGame.exe";
const EDITION_LIST: &str = "ClientConfig/GameListConfig.json";
const UNFINISHED_MARK: &str = "peebify-unfinished-switch";
const STREAMED_TAG: &str = "ManageResTag";
const STREAMED_DIR: &str = "Client/WindowsNoEditor/HT/Content/TagPatchPaks/";
const MAX_LIST_BYTES: u64 = 64 * 1024 * 1024;

const MAX_BRANCH_HOPS: usize = 3;
const PRE_RELEASE_OPEN: &str = "start";

pub struct Config {
    pub res_version: String,
    pub list_hash: String,
    pub diff_hash: Option<String>,
    pub bases: Vec<String>,
    pub pre_release: Option<Vec<String>>,
}

// Returns the language a voice pack tag carries, or None for other tags.
pub fn tag_language(tag: &str) -> Option<&'static str> {
    match tag {
        "pakchunk101" => Some("Chinese"),
        "pakchunk102" => Some("English"),
        "pakchunk103" => Some("Japanese"),
        "pakchunk104" => Some("Korean"),
        _ => None,
    }
}

// Returns the profile's resource root URLs without trailing slashes.
fn res_roots(profile: &GameProfile) -> Vec<String> {
    trimmed_urls(game_profiles::endpoint_list(profile, EndpointList::NteResUrls))
}

// Drops the trailing slashes of a list of feed URLs.
fn trimmed_urls(urls: Vec<String>) -> Vec<String> {
    urls.into_iter().map(|u| u.trim_end_matches('/').to_string()).collect()
}

// Returns each resource root joined with the branch folder.
fn bases_of(roots: &[String], branch: &str) -> Vec<String> {
    roots.iter().map(|root| format!("{root}/{branch}")).collect()
}

// Returns the profile's feed branch, defaulting to publish_PC.
fn branch(profile: &GameProfile) -> String {
    game_profiles::endpoint(profile, Endpoint::NteBranch).unwrap_or_else(|| "publish_PC".to_string())
}

// Returns the profile's app id, defaulting to the global one.
fn app_id(profile: &GameProfile) -> String {
    game_profiles::endpoint(profile, Endpoint::NteAppId).unwrap_or_else(|| "3000001".to_string())
}

// Derives the resource list's AES key from the app id.
fn crypto_key(profile: &GameProfile) -> [u8; 16] {
    let mut key = [b'0'; 16];
    let source = format!("{}@Patcher0", app_id(profile));
    for (slot, byte) in key.iter_mut().zip(source.bytes()) {
        *slot = byte;
    }
    key
}

// Returns the content-addressed URL of a file by its md5 and size.
fn object_url(base: &str, md5: &str, size: u64) -> String {
    let shard = md5.chars().next().unwrap_or('0');
    format!("{base}/Res/{shard}/{md5}.{size}")
}

// Returns the trimmed text inside the first element with the given tag, or None.
fn xml_value<'a>(xml: &'a str, tag: &str) -> Option<&'a str> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = xml.find(&open)? + open.len();
    let end = xml[start..].find(&close)? + start;
    Some(xml[start..end].trim())
}

// Returns a quoted attribute value from a tag body, matching only whole attribute names.
fn attribute<'a>(raw: &'a str, name: &str) -> Option<&'a str> {
    let mut rest = raw;
    loop {
        let at = rest.find(name)?;
        let after = &rest[at + name.len()..];
        let before_ok = at == 0 || rest[..at].chars().next_back().is_some_and(|c| c.is_whitespace());
        let trimmed = after.trim_start();
        if before_ok && trimmed.starts_with('=') {
            let quoted = trimmed[1..].trim_start();
            let quote = quoted.chars().next()?;
            if quote == '"' || quote == '\'' {
                let end = quoted[1..].find(quote)? + 1;
                return Some(&quoted[1..end]);
            }
        }
        rest = &rest[at + name.len()..];
    }
}

// Returns a required attribute, or an error naming what lacks it.
fn need<'a>(body: &'a str, name: &str, owner: &str) -> Result<&'a str, String> {
    attribute(body, name).ok_or_else(|| format!("{owner} without {name}"))
}

// Returns a required numeric attribute, or an error when missing or not a number.
fn need_number(body: &str, name: &str, owner: &str) -> Result<u64, String> {
    need(body, name, owner)?.trim().parse().map_err(|_| format!("{owner} with a bad {name}"))
}

// Decodes a hex md5 into bytes, or an error naming its owner.
fn md5_bytes(text: &str, owner: &str) -> Result<[u8; 16], String> {
    md5_from_hex(text).ok_or_else(|| format!("{owner} with a bad md5"))
}

#[derive(Debug, PartialEq)]
struct Redirect {
    branch: String,
    roots: Vec<String>,
}

#[derive(Debug, PartialEq)]
struct Feed {
    res_version: Option<String>,
    list_hash: Option<String>,
    diff_hash: Option<String>,
    redirect: Option<Redirect>,
    pre_release: Option<String>,
}

// Reads an edition's version feed, following branch redirects up to three hops, into the list's config.
pub async fn fetch_config(profile: &GameProfile, quality: Option<&str>) -> Result<Config, String> {
    let mut roots = res_roots(profile);
    if roots.is_empty() {
        return Err("no nteResUrls for profile".to_string());
    }
    let mut branch = branch(profile);
    if quality == Some(HD) {
        let edition = fetch_edition(profile, HD).await?;
        branch = edition.branch;
        if !edition.roots.is_empty() {
            roots = edition.roots;
        }
    }
    let mut visited = vec![branch.clone()];
    for _ in 0..=MAX_BRANCH_HOPS {
        let bases = bases_of(&roots, &branch);
        let mut feed = read_feed(&bases).await?;
        match feed.redirect.take().filter(|r| !visited.contains(&r.branch)) {
            Some(next) => {
                log::info!("nte: the {branch} feed points at branch {}", next.branch);
                branch = next.branch;
                visited.push(branch.clone());
                if !next.roots.is_empty() {
                    roots = next.roots;
                }
            }
            None => {
                let pre_release = feed.pre_release.as_deref().map(|next| bases_of(&roots, next));
                return Ok(Config { pre_release, ..config_of(feed, bases)? });
            }
        }
    }
    Err("The NTE version feed points from branch to branch without end".to_string())
}

// Turns a feed into the config of its list, naming no pre-release.
fn config_of(feed: Feed, bases: Vec<String>) -> Result<Config, String> {
    Ok(Config {
        res_version: feed.res_version.ok_or("NTE config.xml has no ResVersion")?,
        list_hash: feed.list_hash.ok_or("NTE config.xml has no listHash")?,
        diff_hash: feed.diff_hash,
        bases,
        pre_release: None,
    })
}

// Reads the feed of the pre-release branch a config names into its list's config, or None while none is open.
async fn fetch_pre_release(config: &Config) -> Result<Option<Config>, String> {
    let Some(bases) = config.pre_release.clone() else {
        return Ok(None);
    };
    Ok(Some(config_of(read_feed(&bases).await?, bases)?))
}

// Reads config.xml from the first base that answers.
async fn read_feed(bases: &[String]) -> Result<Feed, String> {
    let mut last = String::new();
    for base in bases {
        let url = format!("{base}/Version/Windows/config.xml");
        match http::get_text(&url).await {
            Ok(xml) => return Ok(parse_config(&xml)),
            Err(e) => {
                log::warn!("nte: version feed {url} failed: {e}");
                last = e;
            }
        }
    }
    Err(format!("Could not read the NTE version feed: {last}"))
}

// Reads the version, list hash, diff hash, branch redirect and open pre-release branch out of config.xml.
fn parse_config(xml: &str) -> Feed {
    let open = xml_value(xml, "PreReleaseStatus") == Some(PRE_RELEASE_OPEN);
    Feed {
        res_version: xml_value(xml, "ResVersion").filter(|v| !v.is_empty()).map(str::to_string),
        list_hash: xml_value(xml, "listHash").filter(|v| v.len() == 32).map(str::to_lowercase),
        diff_hash: xml_value(xml, "diffHash").filter(|v| v.len() == 32).map(str::to_lowercase),
        redirect: xml_value(xml, "ResConfig").and_then(parse_redirect),
        pre_release: xml_value(xml, "PreReleaseBranch").filter(|b| open && safe_branch(b)).map(str::to_string),
    }
}

// Tells whether a branch name is a short plain folder name.
fn safe_branch(branch: &str) -> bool {
    let plain = |c: u8| c.is_ascii_alphanumeric() || c == b'_' || c == b'-';
    !branch.is_empty() && branch.len() <= 64 && branch.bytes().all(plain)
}

// Decodes the base64 ResConfig redirect.
fn parse_redirect(encoded: &str) -> Option<Redirect> {
    use base64::Engine;
    let raw = base64::engine::general_purpose::STANDARD.decode(encoded.trim()).ok()?;
    redirect_of(&serde_json::from_slice(&raw).ok()?)
}

// Reads the branch and roots a resource config names, keeping a safe branch name and only https roots.
fn redirect_of(config: &Value) -> Option<Redirect> {
    let branch = config["branchName"].as_str().filter(|b| safe_branch(b))?.to_string();
    let roots = config["gameResUrl"]
        .as_array()
        .map(|urls| {
            urls.iter()
                .filter_map(Value::as_str)
                .filter(|u| u.starts_with("https://"))
                .map(|u| u.trim_end_matches('/').to_string())
                .collect()
        })
        .unwrap_or_default();
    Some(Redirect { branch, roots })
}

// ------------ Resource List ------------
// Downloads and decrypts the resource list (an AES-wrapped container inside a zip) and parses it into file entries
// tagged with their content group, with the patch list the same zip carries. The last parsed list is cached by its hash.

// Decrypts and inflates a PatcherXML container, failing when its size does not match the header.
pub fn decode_container(raw: &[u8], key: &[u8; 16]) -> Result<Vec<u8>, String> {
    if raw.len() < CONTAINER_HEADER_LEN || !raw.starts_with(CONTAINER_MAGIC) {
        return Err("NTE resource list is not a PatcherXML container".to_string());
    }
    let declared = u32::from_le_bytes([raw[12], raw[13], raw[14], raw[15]]) as usize;

    let mut buffer = raw[CONTAINER_HEADER_LEN..].to_vec();
    if buffer.is_empty() || !buffer.len().is_multiple_of(16) {
        return Err("NTE resource list payload is not block aligned".to_string());
    }
    let plain = Aes128CbcDec::new(key.into(), CRYPTO_IV.into())
        .decrypt_padded::<Pkcs7>(&mut buffer)
        .map_err(|_| "NTE resource list failed to decrypt".to_string())?;

    let mut xml = Vec::new();
    flate2::read::ZlibDecoder::new(plain)
        .take(MAX_LIST_BYTES)
        .read_to_end(&mut xml)
        .map_err(|e| format!("NTE resource list is not valid zlib: {e}"))?;

    if xml.len() != declared {
        return Err(format!("NTE resource list expanded to {} bytes, expected {declared}", xml.len()));
    }
    Ok(xml)
}

#[derive(Clone)]
pub struct ResList {
    pub items: Vec<(String, Entry)>,
    streamed: Vec<Box<str>>,
    sections: Vec<(String, String)>,
    diffs: Vec<Diff>,
}

impl ResList {
    // Totals bytes and file counts per content group, in list order.
    fn tag_totals(&self) -> Vec<(String, u64, u64)> {
        let mut totals: Vec<(String, u64, u64)> = Vec::new();
        for (tag, entry) in &self.items {
            match totals.iter_mut().find(|t| &t.0 == tag) {
                Some(total) => {
                    total.1 += entry.size;
                    total.2 += 1;
                }
                None => totals.push((tag.clone(), entry.size, 1)),
            }
        }
        totals
    }

    // Sets the files the game fetches by itself apart from the ones to install.
    fn leave_streamed(&mut self) {
        let streams = |tag: &str, entry: &Entry| tag == STREAMED_TAG && entry.path.starts_with(STREAMED_DIR);
        let left = self.items.iter().filter(|(tag, entry)| streams(tag, entry)).map(|(_, entry)| entry.path.clone());
        self.streamed = left.collect();
        self.items.retain(|(tag, entry)| !streams(tag, entry));
    }

    // Returns the list with every path moved into an edition's folder.
    fn placed(&self, home: &str) -> ResList {
        let mut list = self.clone();
        let paths = list.items.iter_mut().map(|(_, entry)| &mut entry.path).chain(&mut list.streamed);
        paths.for_each(|path| *path = format!("{home}{path}").into());
        list
    }
}

type KeptList = (String, std::time::Instant, Arc<ResList>);
static RESLIST_CACHE: Mutex<Vec<KeptList>> = Mutex::new(Vec::new());
static RESLIST_FETCH: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
const RESLIST_KEPT: std::time::Duration = std::time::Duration::from_secs(10 * 60);

// Returns the cached resource list when it was parsed for the same hash and base.
fn cached_reslist(key: &str) -> Option<Arc<ResList>> {
    RESLIST_CACHE.lock().iter().find(|(cached, _, _)| cached == key).map(|(_, _, list)| Arc::clone(list))
}

// Caches the resource list beside the other edition's and drops it after ten minutes unless replaced sooner.
fn keep_reslist(key: String, list: Arc<ResList>) {
    let at = std::time::Instant::now();
    {
        let mut cache = RESLIST_CACHE.lock();
        cache.insert(0, (key, at, list));
        cache.truncate(QUALITIES.len());
    }
    host::spawn(async move {
        tokio::time::sleep(RESLIST_KEPT).await;
        RESLIST_CACHE.lock().retain(|(_, kept, _)| *kept != at);
    });
}

// Returns the resource list from cache, else downloads it once even when several callers ask.
pub async fn fetch_reslist(profile: &GameProfile, config: &Config) -> Result<Arc<ResList>, String> {
    let bases = &config.bases;
    let first = bases.first().ok_or("no nteResUrls for profile")?;
    let key = format!("{}@{first}", config.list_hash);
    if let Some(list) = cached_reslist(&key) {
        return Ok(list);
    }
    let _flight = RESLIST_FETCH.lock().await;
    if let Some(list) = cached_reslist(&key) {
        return Ok(list);
    }
    let list = Arc::new(download_reslist(profile, config, bases).await?);
    keep_reslist(key, Arc::clone(&list));
    Ok(list)
}

// Downloads and parses the resource list from the first base that serves a valid one.
async fn download_reslist(profile: &GameProfile, config: &Config, bases: &[String]) -> Result<ResList, String> {
    let key = crypto_key(profile);
    let mut last = String::new();

    for base in bases {
        let url = format!("{base}/Version/Windows/version/{}/ResList.bin.zip", config.res_version);
        let (xml, diffs) = match fetch_reslist_xml(&url, &key, config).await {
            Ok(fetched) => fetched,
            Err(e) => {
                log::warn!("nte: resource list {url} failed: {e}");
                last = e;
                continue;
            }
        };
        let text = String::from_utf8(xml).map_err(|e| format!("NTE resource list is not valid UTF-8: {e}"))?;
        let mut list = parse_reslist(&text, &bases[0])?;
        list.diffs = diffs;
        // The official launcher excludes these too: the game downloads them itself while it runs.
        if !launcher_bases(profile).is_empty() {
            list.leave_streamed();
        }
        return Ok(list);
    }

    Err(format!("Could not read the NTE resource list: {last}"))
}

// Fetches the list zip, decodes its list, checks it against the feed's hash and reads its patch list.
async fn fetch_reslist_xml(url: &str, key: &[u8; 16], config: &Config) -> Result<(Vec<u8>, Vec<Diff>), String> {
    let archive = http::get_bytes(url).await?;
    let container = members::read_member(archive.to_vec(), "ResList.bin", MAX_LIST_BYTES)?;
    let xml = decode_container(&container, key)?;
    let got = md5_hex(&xml);
    if got != config.list_hash {
        return Err(format!(
            "NTE resource list digest {got} does not match the {} advertised by config.xml",
            config.list_hash
        ));
    }
    Ok((xml, read_lastdiff(archive.to_vec(), key, config.diff_hash.as_deref())))
}

struct Open {
    tag: String,
    path: String,
    size: u64,
    md5: String,
    blocks: Vec<Segment>,
}

impl Open {
    // Turns a parsed Res into an entry, fetched in blocks when they cover the file, else whole.
    fn finish(mut self, base: &str) -> Result<(String, Entry), String> {
        let md5 = md5_bytes(&self.md5, "NTE resource list has a Res")?;
        let object = object_url(base, &self.md5, self.size).into_boxed_str();
        self.blocks.sort_by_key(|b| b.dst);
        let mut end = 0;
        let covers = self.blocks.iter().all(|b| {
            let contiguous = b.dst == end;
            end += b.size;
            contiguous
        }) && end == self.size;
        let source = match (self.size, covers) {
            (0, _) => Source::Segments { object, parts: Arc::from([]) },
            (_, true) => Source::Segments { object, parts: self.blocks.into() },
            (_, false) => Source::Url(object),
        };
        let entry = Entry { path: self.path.into(), size: self.size, hash: Hash::Md5(md5), source, live: true };
        Ok((self.tag, entry))
    }
}

// Parses the resource list into entries tagged with their group, plus its versioned sections.
pub fn parse_reslist(xml: &str, base: &str) -> Result<ResList, String> {
    let mut tag_stack: Vec<String> = vec![BASE_TAG.to_string()];
    let mut items: Vec<(String, Entry)> = Vec::new();
    let mut sections: Vec<(String, String)> = Vec::new();
    let mut open: Option<Open> = None;
    let mut pak: Option<(String, u64)> = None;

    for (name, body, self_closing, closing) in tags(xml) {
        match (name, closing) {
            ("BaseVersion", false) => {
                let tag = attribute(body, "tag").map(str::to_string).unwrap_or_else(|| current_tag(&tag_stack));
                if let Some(version) = attribute(body, "version") {
                    sections.push((version.to_string(), tag.clone()));
                }
                tag_stack.push(tag);
            }
            ("BaseVersion", true) if tag_stack.len() > 1 => {
                tag_stack.pop();
            }
            ("Res", false) => {
                let owner = "NTE resource list has a Res";
                let res = Open {
                    tag: current_tag(&tag_stack),
                    path: normalise(need(body, "filename", owner)?),
                    size: need_number(body, "filesize", owner)?,
                    md5: need(body, "md5", owner)?.to_lowercase(),
                    blocks: Vec::new(),
                };
                if self_closing {
                    items.push(res.finish(base)?);
                } else {
                    open = Some(res);
                }
            }
            ("Block", false) => {
                if let Some(res) = open.as_mut() {
                    let owner = "NTE resource list has a Block";
                    let start = need_number(body, "start", owner)?;
                    res.blocks.push(Segment {
                        src: start,
                        dst: start,
                        size: need_number(body, "size", owner)?,
                        md5: md5_bytes(need(body, "md5", owner)?, owner)?,
                    });
                }
            }
            ("Res", true) => {
                if let Some(res) = open.take() {
                    items.push(res.finish(base)?);
                }
            }
            ("Pak", false) => {
                let owner = "NTE resource list has a Pak";
                pak = Some((need(body, "md5", owner)?.to_lowercase(), need_number(body, "filesize", owner)?));
            }
            ("Pak", true) => pak = None,
            ("Entry", false) => {
                let owner = "NTE resource list has an Entry";
                let (pak_md5, pak_size) = pak.clone().ok_or("NTE resource list has an Entry outside a Pak")?;
                let size = need_number(body, "size", owner)?;
                let md5 = md5_bytes(need(body, "md5", owner)?, owner)?;
                let part = Segment { src: need_number(body, "offset", owner)?, dst: 0, size, md5 };
                let entry = Entry {
                    path: normalise(need(body, "name", owner)?).into(),
                    size,
                    hash: Hash::Md5(md5),
                    source: Source::Segments {
                        object: object_url(base, &pak_md5, pak_size).into(),
                        parts: Arc::from([part]),
                    },
                    live: true,
                };
                items.push((current_tag(&tag_stack), entry));
            }
            _ => {}
        }
    }

    if items.is_empty() {
        return Err("NTE resource list contained no files".to_string());
    }
    Ok(ResList { items, streamed: Vec::new(), sections, diffs: Vec::new() })
}

// Returns the innermost group tag, or the base tag.
fn current_tag(stack: &[String]) -> String {
    stack.last().cloned().unwrap_or_else(|| BASE_TAG.to_string())
}

// Turns a listed path into a relative path with forward slashes.
fn normalise(path: &str) -> String {
    path.replace('\\', "/").trim_start_matches('/').to_string()
}

// Splits XML into tags with their bodies, giving self-closing tags a matching close.
fn tags(xml: &str) -> Vec<(&str, &str, bool, bool)> {
    let mut out = Vec::new();
    let mut at = 0usize;
    while let Some(open) = xml[at..].find('<') {
        let start = at + open + 1;
        let Some(close) = xml[start..].find('>') else {
            break;
        };
        let end = start + close;
        let raw = &xml[start..end];
        at = end + 1;
        if raw.starts_with('?') || raw.starts_with('!') {
            continue;
        }
        let closing = raw.starts_with('/');
        let self_closing = raw.ends_with('/');
        let inner = raw.trim_start_matches('/').trim_end_matches('/');
        let name_end = inner.find(|c: char| c.is_whitespace()).unwrap_or(inner.len());
        let name = &inner[..name_end];
        if name.is_empty() {
            continue;
        }
        out.push((name, &inner[name_end..], self_closing, closing));
        if self_closing && !closing {
            out.push((name, "", false, true));
        }
    }
    out
}

// ------------ Launcher Runtime Files ------------
// The global game also needs a few launcher runtime files published on a separate feed (Version.ini plus a manifest).
// Each is a zip of one file, installed with the game; an entry that names no such feed installs the game alone.

// Returns the profile's launcher feed URLs without trailing slashes.
fn launcher_bases(profile: &GameProfile) -> Vec<String> {
    trimmed_urls(game_profiles::endpoint_list(profile, EndpointList::NteLauncherUrls))
}

// Parses the launcher manifest into entries, each fetched from a zip of one file.
pub fn parse_launcher_manifest(xml: &str) -> Result<Vec<Entry>, String> {
    let mut base = String::new();
    let mut version = String::new();
    let mut files = Vec::new();

    for (name, body, _, closing) in tags(xml) {
        if closing {
            continue;
        }
        match name {
            "Url" => {
                if let Some(v) = attribute(body, "BaseUrl") {
                    base = v.trim_end_matches('/').to_string();
                }
            }
            "ProductVersion" => {
                if let Some(v) = attribute(body, "Version") {
                    version = v.to_string();
                }
            }
            "File" => {
                let owner = "NTE launcher manifest has a File";
                files.push((
                    normalise(need(body, "Path", owner)?),
                    need_number(body, "Size", owner)?,
                    md5_bytes(need(body, "Checksum", owner)?, owner)?,
                    need_number(body, "ZipSize", owner)?,
                    md5_bytes(need(body, "ZipChecksum", owner)?, owner)?,
                ));
            }
            _ => {}
        }
    }

    if base.is_empty() || version.is_empty() {
        return Err("NTE launcher manifest has no BaseUrl or ProductVersion".to_string());
    }
    if files.is_empty() {
        return Err("NTE launcher manifest listed no files".to_string());
    }
    Ok(files
        .into_iter()
        .map(|(path, size, md5, zip_size, zip_md5)| Entry {
            path: format!("{LAUNCHER_DIR}/{path}").into(),
            size,
            hash: if size == 0 { Hash::None } else { Hash::Md5(md5) },
            source: Source::Zip {
                url: format!("{base}/{version}/{path}.zip").into(),
                size: zip_size,
                hash: Hash::Md5(zip_md5),
            },
            live: true,
        })
        .collect())
}

static LAUNCHER_CACHE: http::TtlCache<Vec<Entry>> = http::TtlCache::new(std::time::Duration::from_secs(120), 2);

// Returns the launcher runtime files, reusing a two-minute copy.
pub async fn fetch_launcher(profile: &GameProfile) -> Result<Vec<Entry>, String> {
    let profile_id = game_profiles::profile_id(profile);
    if let Some(files) = LAUNCHER_CACHE.get(profile_id) {
        return Ok(files);
    }
    let files = read_launcher(profile).await?;
    LAUNCHER_CACHE.set(profile_id, files.clone());
    Ok(files)
}

// Reads Version.ini and the launcher manifest it names from the first feed that answers, or nothing without a feed.
async fn read_launcher(profile: &GameProfile) -> Result<Vec<Entry>, String> {
    let bases = launcher_bases(profile);
    if bases.is_empty() {
        log::info!("nte: {} has no launcher feed, so only the game is installed.", game_profiles::profile_id(profile));
        return Ok(Vec::new());
    }

    let mut last = String::new();
    for base in &bases {
        let ini_url = format!("{base}/Version.ini");
        let ini = match http::get_text(&ini_url).await {
            Ok(text) => text,
            Err(e) => {
                log::warn!("nte: launcher feed {ini_url} failed: {e}");
                last = e;
                continue;
            }
        };
        let list_url = crate::backend::system::fs_util::ini_entries(&ini)
            .find(|(_, key, _)| key.eq_ignore_ascii_case("FileListURL"))
            .map(|(_, _, value)| value.to_string())
            .filter(|url| !url.is_empty());
        let Some(list_url) = list_url else {
            log::warn!("nte: launcher feed {ini_url} has no FileListURL");
            last = "NTE launcher Version.ini has no FileListURL".to_string();
            continue;
        };
        match http::get_text(&list_url).await {
            Ok(xml) => return parse_launcher_manifest(&xml),
            Err(e) => {
                log::warn!("nte: launcher manifest {list_url} failed: {e}");
                last = e;
            }
        }
    }
    Err(format!("Could not read the NTE launcher manifest: {last}"))
}

// ------------ Editions ------------
// UHD and HD are two builds on their own feed branches, which the official launcher names in a file of its runtime.
// It keeps each in its own folder, except a UHD install from before there were two, which stays in the main folder.

const UHD: &str = "uhd";
const HD: &str = "hd";
const QUALITIES: [&str; 2] = [UHD, HD];

// Returns the official launcher's short name for an edition.
fn abbr(quality: &str) -> &'static str {
    if quality == HD { "hd" } else { "fhd" }
}

// Finds an edition's branch and roots in the launcher's edition list.
fn parse_edition(json: &[u8], quality: &str) -> Option<Redirect> {
    let list: Value = serde_json::from_slice(json).ok()?;
    let edition = list.as_array()?.iter().find(|edition| edition["abbr"] == abbr(quality))?;
    redirect_of(&edition["resConfig"])
}

// Reads the branch and roots of an edition from the edition list published with the launcher runtime.
async fn fetch_edition(profile: &GameProfile, quality: &str) -> Result<Redirect, String> {
    let missing = || format!("The NTE launcher feed names no {} edition", quality.to_ascii_uppercase());
    let launcher = fetch_launcher(profile).await?;
    let listed = launcher.iter().find(|entry| entry.path.ends_with(EDITION_LIST)).ok_or_else(missing)?;
    let archive = http::get_bytes(listed.url()).await?;
    let name = listed.path.rsplit('/').next().unwrap_or_default();
    let json = members::read_member(archive.to_vec(), name, MAX_LIST_BYTES)?;
    if md5_hex(&json) != listed.hash.expected() {
        return Err("The NTE edition list does not match its checksum".to_string());
    }
    parse_edition(&json, quality).ok_or_else(missing)
}

// Tells whether the main folder is where the UHD edition belongs, as in an install from before there were editions.
fn in_main_folder(root: &Path) -> bool {
    root.join(GAME_EXE).is_file() || (root.join(GAME_DIR).is_dir() && !root.join("fhd").join(GAME_EXE).is_file())
}

// Returns the folder an edition sits in, as a path prefix that is empty for the main folder.
fn home(profile: &GameProfile, root: &Path, quality: Option<&str>) -> &'static str {
    match quality {
        _ if profile.resource_quality.is_none() => "",
        Some(HD) => "hd/",
        _ if in_main_folder(root) => "",
        _ => "fhd/",
    }
}

// Returns the editions whose game is on disk, believing the install record when a switch left both there.
fn editions_on_disk(profile: &GameProfile, root: &Path) -> Vec<String> {
    let homes = QUALITIES.map(|quality| (quality, home(profile, root, Some(quality))));
    let there: Vec<_> = homes.into_iter().filter(|(_, home)| root.join(home).join(GAME_EXE).is_file()).collect();
    let names = |found: &[(&str, &str)]| found.iter().map(|(quality, _)| quality.to_string()).collect();
    if there.len() < 2 {
        return names(&there);
    }
    let record = Record::load(root);
    let exe = |home: &str| manifest_key(&format!("{home}{GAME_EXE}"));
    let recorded = |home: &str| record.files().iter().any(|file| manifest_key(&file.path) == exe(home));
    let held: Vec<_> = there.iter().copied().filter(|(_, home)| recorded(home)).collect();
    names(if held.is_empty() { &there } else { &held })
}

// Returns the INI text with a key of a section set, adding the key or the section when it is missing.
fn with_ini_value(text: &str, section: &str, key: &str, value: &str) -> String {
    let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let line = format!("{key}={value}");
    let mut lines: Vec<&str> = text.lines().collect();
    let header = |line: &str| line.trim().strip_prefix('[').and_then(|l| l.strip_suffix(']')).map(str::to_string);
    let named = |line: &&str| header(line).is_some_and(|name| name.eq_ignore_ascii_case(section));
    let titled = format!("[{section}]");
    match lines.iter().position(|line| named(line)) {
        Some(at) => {
            let end = lines[at + 1..].iter().position(|l| header(l).is_some()).map_or(lines.len(), |n| at + 1 + n);
            let same = |l: &&str| ini_key_value(l.trim()).is_some_and(|(k, _)| k.eq_ignore_ascii_case(key));
            match lines[at + 1..end].iter().position(|line| same(line)) {
                Some(n) => lines[at + 1 + n] = &line,
                None => lines.insert(at + 1, &line),
            }
        }
        None => lines.extend([titled.as_str(), &line]),
    }
    lines.join(newline) + newline
}

// Points the official launcher at an edition and at the folder it is in, leaving its other settings as they are.
fn point_launcher_at(root: &Path, quality: &str) -> Result<(), String> {
    if !root.join(LAUNCHER_DIR).is_dir() {
        return Ok(());
    }
    let path = root.join(LAUNCHER_DIR).join("UserData/Config/Config.ini");
    let raw = match std::fs::read(&path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(format!("could not read {} ({e})", path.display())),
    };
    // One character per byte keeps text the launcher wrote in another encoding exactly as it was.
    let text: String = raw.iter().map(|byte| char::from(*byte)).collect();
    let main = if root.join(GAME_EXE).is_file() { "1" } else { "0" };
    let set = with_ini_value(&text, "GENERAL", "previousGameExist", main);
    let set = with_ini_value(&set, "MulClient", "Category", abbr(quality));
    let bytes: Vec<u8> = set.chars().map(|c| c as u8).collect();
    if bytes == raw {
        return Ok(());
    }
    if let Some(folder) = path.parent() {
        std::fs::create_dir_all(folder).map_err(|e| format!("could not create {} ({e})", folder.display()))?;
    }
    crate::backend::system::fs_util::write_atomic(&path, &bytes)
}

// ------------ Manifest ------------
// Every group but the voice packs, the voice packs picked (all when none are set) and the launcher runtime make up the
// files. An install uses the packs picked now, and repair and clean-up check the groups the install holds.

// Tells whether a group is kept: always one that is not a voice pack, and a voice pack when picked.
fn keeps(picked: Option<&[String]>, tag: &str) -> bool {
    tag_language(tag).is_none() || picked.is_none_or(|list| list.iter().any(|t| t == tag))
}

// Builds the manifest from the kept groups' files plus the launcher runtime, listing the groups.
fn manifest_of(
    version: String,
    mirrors: Vec<String>,
    list: &ResList,
    launcher: Vec<Entry>,
    picked: Option<&[String]>,
) -> Manifest {
    let mut manifest = Manifest { version, mirrors, ..Manifest::default() };
    for (tag, entry) in list.items.iter().filter(|(tag, _)| keeps(picked, tag)) {
        if !manifest.groups.contains(tag) {
            manifest.groups.push(tag.clone());
        }
        manifest.entries.push(entry.clone());
    }
    manifest.entries.extend(launcher);
    manifest
}

// Picks patches that turn recorded files of the kept groups into their new versions.
fn update_patches(list: &ResList, manifest: &Manifest, record: &Record, base: &str) -> Vec<Delta> {
    let files =
        list.items.iter().filter(|(tag, _)| manifest.groups.contains(tag)).map(|(tag, entry)| (tag.as_str(), entry));
    let chosen = select(&list.diffs, &list.sections, files, record.files(), &record.groups, base);
    if !chosen.deltas.is_empty() || chosen.too_big > 0 {
        log::info!(
            "nte: {} file(s) can be patched with {:.2} GB of patches; {} patch(es) are too large next to their file and are skipped",
            chosen.deltas.len(),
            peebify_transfer::progress::gib(chosen.deltas.iter().map(|d| d.patch.size).sum::<u64>() as f64),
            chosen.too_big
        );
    }
    chosen.deltas
}

// Returns the edition a job works on: the chosen one for an install, the one on disk for a repair.
fn edition_for(cx: &Cx<'_>) -> Option<String> {
    let selected = selected_quality(cx.app, cx.profile)?;
    match cx.purpose {
        JobKind::Install => Some(selected),
        JobKind::Repair | JobKind::Cleanup => Some(launch_quality(cx.profile, cx.dir, &selected)),
    }
}

// Builds the manifest of a config's version for the picked or installed groups, with patches for an install.
async fn build(cx: &Cx<'_>, config: Config, home: &str) -> Result<(Manifest, Vec<Box<str>>), String> {
    let (list, launcher) = tokio::join!(fetch_reslist(cx.profile, &config), fetch_launcher(cx.profile));
    let (list, launcher) = (list?.placed(home), launcher?);
    let selected = game_profiles::content_tags(game_profiles::profile_id(cx.profile));
    let picked = match cx.purpose {
        JobKind::Install => selected,
        JobKind::Repair | JobKind::Cleanup => installed_groups(cx).await.or(selected),
    };
    let base = config.bases.first().cloned().unwrap_or_default();
    let mut manifest = manifest_of(config.res_version, config.bases, &list, launcher, picked.as_deref());
    if cx.purpose == JobKind::Install && !list.diffs.is_empty() {
        manifest.deltas = update_patches(&list, &manifest, &*cx.install_record().await, &base);
    }
    Ok((manifest, list.streamed))
}

// Returns the content groups the install record holds, or None when it holds none.
async fn installed_groups(cx: &Cx<'_>) -> Option<Vec<String>> {
    let groups = cx.install_record().await.groups.clone();
    (!groups.is_empty()).then_some(groups)
}

// Returns the official launcher's own records of an edition's installed files.
fn patcher_records(dir: &Path, quality: Option<&str>) -> Vec<PathBuf> {
    let kept: &[&str] = match quality {
        Some(HD) => &["UserData/Patcher/hd/PatcherSDK"],
        _ => &["UserData/Patcher/PatcherSDK", "UserData/Patcher/fhd/PatcherSDK"],
    };
    let children = std::fs::read_dir(dir).into_iter().flatten().flatten();
    children.flat_map(|child| kept.iter().map(move |rel| child.path().join(rel))).filter(|dir| dir.is_dir()).collect()
}

// Deletes the official launcher's own records of an edition's files, returning how many were found.
fn forget_patcher_record(dir: &Path, quality: Option<&str>) -> usize {
    let records = patcher_records(dir, quality);
    for record in &records {
        match std::fs::remove_dir_all(record) {
            Ok(()) => log::info!("nte: removed {} so the official launcher checks the files again", record.display()),
            Err(e) => {
                log::warn!("nte: could not remove {} ({e}); the official launcher may delete files", record.display())
            }
        }
    }
    records.len()
}

// Returns the resource versions the official launcher's records of an edition name.
fn patcher_record_versions(dir: &Path, quality: Option<&str>) -> Vec<String> {
    let configs = patcher_records(dir, quality).into_iter().map(|record| record.join("config.xml"));
    let read = |path: PathBuf| std::fs::read_to_string(path).ok();
    configs.filter_map(read).filter_map(|xml| xml_value(&xml, "ResVersion").map(str::to_string)).collect()
}

// Drops the official launcher's records of an edition when one names another version than the one installed.
fn drop_stale_records(root: &Path, quality: Option<&str>, installed: Option<&str>) {
    let recorded = patcher_record_versions(root, quality);
    let Some(installed) = installed.filter(|installed| recorded.iter().any(|version| version != installed)) else {
        return;
    };
    log::info!("nte: the official launcher's record says {} but {installed} is installed", recorded.join(", "));
    forget_patcher_record(root, quality);
}

// Marks an edition's own folder as a switch still under way, so going back to the other edition removes it.
fn mark_unfinished(root: &Path, home: &str) -> Result<(), String> {
    let dir = root.join(home);
    let failed = |e: std::io::Error| format!("Could not write to {} ({e}).", dir.display());
    std::fs::create_dir_all(&dir).map_err(failed)?;
    std::fs::write(dir.join(UNFINISHED_MARK), b"").map_err(failed)
}

// Names what the other edition left: all of it after a switch, else only a switch to it that never finished.
fn other_edition(root: &Path, home: &str, switched: bool, recorded: &[RecordEntry]) -> Leftovers {
    let mut left = Leftovers::default();
    let others: &[&str] = if home == "hd/" { &["", "fhd/"] } else { &["hd/"] };
    for other in others {
        if !switched && (other.is_empty() || !root.join(other).join(UNFINISHED_MARK).is_file()) {
            continue;
        }
        let folder = if other.is_empty() { "Client" } else { other.trim_end_matches('/') };
        let inside = manifest_key(&format!("{folder}/"));
        let theirs = recorded.iter().filter(|file| manifest_key(&file.path).starts_with(&inside));
        left.files.extend(theirs.map(|file| Leftover::sized(file.path.as_str(), file.size)));
        left.dirs.push(folder.into());
    }
    left
}

#[derive(Clone, Default)]
struct Job {
    quality: Option<String>,
    home: &'static str,
    streamed: Vec<Box<str>>,
    chosen: bool,
    switched: bool,
}

#[derive(Default)]
pub struct Nte {
    job: Mutex<Job>,
}

impl Publisher for Nte {
    // Builds the manifest of the job's edition for the picked or installed groups, with patches for an update.
    fn manifest<'a>(&'a self, cx: &'a Cx<'a>) -> BoxFuture<'a, Result<Manifest, String>> {
        Box::pin(async move {
            let quality = edition_for(cx);
            let home = home(cx.profile, cx.dir, quality.as_deref());
            let config = fetch_config(cx.profile, quality.as_deref()).await?;
            let (manifest, streamed) = build(cx, config, home).await?;
            let switched = cx.purpose == JobKind::Install && note_quality_switch(cx.app, cx.profile, cx.dir);
            if switched && !home.is_empty() {
                mark_unfinished(cx.dir, home)?;
            }
            let chosen = quality.is_some() && quality == selected_quality(cx.app, cx.profile);
            *self.job.lock() = Job { quality, home, streamed, chosen, switched };
            Ok(manifest)
        })
    }

    // Builds the manifest of the version the open pre-release branch offers, with patches from the install.
    fn predownload<'a>(&'a self, cx: &'a Cx<'a>) -> BoxFuture<'a, Result<Option<Manifest>, String>> {
        Box::pin(async move {
            let selected = selected_quality(cx.app, cx.profile);
            let quality = installed_quality(cx.profile, cx.dir, selected.as_deref()).or(selected);
            let Some(next) = fetch_pre_release(&fetch_config(cx.profile, quality.as_deref()).await?).await? else {
                return Ok(None);
            };
            let home = home(cx.profile, cx.dir, quality.as_deref());
            Ok(Some(build(cx, next, home).await?.0))
        })
    }

    // Trusts the files the install record vouches for.
    fn triage(&self, record: &Record, dir: &Path, files: &[Entry]) -> Triage {
        Triage { trusted: record.triage(dir, files).trusted, ..Triage::default() }
    }

    // Returns the latest resource version from the version feed.
    fn latest<'a>(&'a self, profile: &'a GameProfile, _fresh: bool) -> BoxFuture<'a, Result<Value, String>> {
        Box::pin(async move { Ok(json!({ "version": fetch_config(profile, None).await?.res_version })) })
    }

    // Sizes the chosen edition's download and install for the preview.
    fn preview<'a>(
        &'a self,
        profile: &'a GameProfile,
        quality: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Preview, String>> {
        Box::pin(preview(profile, quality))
    }

    // Always wants the latest version and keeps install records.
    fn policy(&self, _dir: &Path) -> Policy {
        Policy { latest: true, records: true, ..Policy::default() }
    }

    // Writes the version file, then drops the official launcher's file record so it checks the new files itself.
    fn after_seal<'a>(
        &'a self,
        _job: &'a Arc<JobCore>,
        dir: &'a Path,
        manifest: &'a Manifest,
        sealed: &'a Sealed,
    ) -> BoxFuture<'a, Result<bool, String>> {
        Box::pin(async move {
            validator::update_game_config_file(sealed, dir, &manifest.version)?;
            // NetEase's patcher deletes, unread, any file whose recorded version differs from the feed.
            let (dir, job) = (dir.to_path_buf(), self.job.lock().clone());
            let _ = host::spawn_blocking(move || {
                let _ = std::fs::remove_file(dir.join(job.home).join(UNFINISHED_MARK));
                forget_patcher_record(&dir, job.quality.as_deref())
            })
            .await;
            Ok(true)
        })
    }

    // Keeps the files the game fetches by itself, and names what the edition that is not chosen left.
    fn leftovers<'a>(
        &'a self,
        cx: &'a Cx<'a>,
        _manifest: &'a Manifest,
        before: &'a Before,
    ) -> BoxFuture<'a, Leftovers> {
        Box::pin(async move {
            let job = self.job.lock().clone();
            let other = match job.chosen {
                true => other_edition(cx.dir, job.home, job.switched, before.record.files()),
                false => Leftovers::default(),
            };
            Leftovers { keep: job.streamed, ..other }
        })
    }

    // Returns the chosen edition as the install's variant.
    fn variant(&self, app: &App, profile: &GameProfile) -> Option<String> {
        selected_quality(app, profile)
    }

    // Returns the editions whose game is on disk.
    fn qualities_on_disk(&self, profile: &GameProfile, root: &Path) -> Vec<String> {
        match profile.resource_quality {
            Some(_) => editions_on_disk(profile, root),
            None => Vec::new(),
        }
    }

    // Returns the download and install size of each edition.
    fn quality_sizes<'a>(
        &'a self,
        profile: &'a GameProfile,
    ) -> BoxFuture<'a, Result<HashMap<String, QualityBytes>, String>> {
        Box::pin(async move {
            let mut sizes = HashMap::new();
            for quality in QUALITIES {
                let sized = preview(profile, Some(quality)).await?;
                let (download_bytes, install_bytes) = (sized.download_bytes as f64, sized.install_bytes as f64);
                sizes.insert(quality.to_string(), QualityBytes { download_bytes, install_bytes });
            }
            Ok(sizes)
        })
    }

    // Counts the files in place of each asked edition.
    fn quality_files<'a>(
        &'a self,
        profile: &'a GameProfile,
        root: &'a Path,
        asked: &'a [String],
    ) -> BoxFuture<'a, Result<HashMap<String, QualityFiles>, String>> {
        Box::pin(async move {
            let mut files = HashMap::new();
            for quality in asked {
                let config = fetch_config(profile, Some(quality)).await?;
                let list = fetch_reslist(profile, &config).await?;
                let (dir, home) = (root.to_path_buf(), home(profile, root, Some(quality)));
                let count = move || {
                    let placed: Vec<Entry> = list.placed(home).items.into_iter().map(|(_, entry)| entry).collect();
                    count_present(&dir, &placed)
                };
                files.insert(quality.clone(), host::spawn_blocking(count).await.map_err(|e| e.to_string())?);
            }
            Ok(files)
        })
    }

    // Clears the pending edition switch note.
    fn forget_pending(&self, app: &App, profile_id: &str) {
        forget_quality_switch(app, profile_id);
    }

    // Points the official launcher at the edition on disk and drops its file record when that names another version.
    fn before_launch(&self, app: &App, profile: &GameProfile, root: &Path) {
        let quality = selected_quality(app, profile).map(|selected| launch_quality(profile, root, &selected));
        if let Some(quality) = &quality {
            if let Err(e) = point_launcher_at(root, quality) {
                log::warn!("nte: the official launcher was not pointed at the {quality} edition: {e}");
            }
        }
        drop_stale_records(root, quality.as_deref(), self.installed_version(root).as_deref());
    }

    // Returns the voice packs on offer with sizes and whether each is picked.
    fn content_packs<'a>(
        &'a self,
        app: &'a App,
        profile: &'a GameProfile,
    ) -> BoxFuture<'a, Result<ContentPacks, String>> {
        Box::pin(async move {
            let config = fetch_config(profile, selected_quality(app, profile).as_deref()).await?;
            let list = fetch_reslist(profile, &config).await?;
            let selected = game_profiles::content_tags(game_profiles::profile_id(profile));
            let totals = list.tag_totals().into_iter();
            let packs = totals.filter_map(|(tag, bytes, files)| {
                let language = Some(tag_language(&tag)?.to_string());
                let selected = selected.as_ref().is_none_or(|list| list.contains(&tag));
                Some(ContentPack { tag, name: None, language, bytes: bytes as f64, files: files as f64, selected })
            });
            Ok(ContentPacks { supported: true, packs: packs.collect() })
        })
    }
}

// ------------ Install Preview ------------
// The download and install size of the selected voice packs.

// Returns an edition's download and install size per picked group and the launcher runtime.
pub(super) async fn preview(profile: &GameProfile, quality: Option<&str>) -> Result<Preview, String> {
    let (config_list, launcher) = tokio::join!(
        async {
            let config = fetch_config(profile, quality).await?;
            let list = fetch_reslist(profile, &config).await?;
            Ok::<_, String>((config, list))
        },
        fetch_launcher(profile),
    );
    let (config, list) = config_list?;
    let launcher = launcher?;

    let wanted = game_profiles::content_tags(game_profiles::profile_id(profile));
    let mut entries: Vec<(String, String, u64, u64)> = list
        .tag_totals()
        .into_iter()
        .filter(|(tag, _, _)| keeps(wanted.as_deref(), tag))
        .map(|(tag, bytes, files)| {
            let label = match tag_language(&tag) {
                Some(language) => format!("{language} voice"),
                None => "game files".to_string(),
            };
            (tag, label, bytes, files)
        })
        .collect();
    let packed: u64 = launcher.iter().map(Entry::fetch_size).sum();
    if !launcher.is_empty() {
        entries.push(("launcher".to_string(), "launcher runtime".to_string(), packed, launcher.len() as u64));
    }

    let chosen = list.items.iter().filter(|(tag, _)| keeps(wanted.as_deref(), tag));
    let game_bytes: u64 = chosen.clone().map(|(_, e)| e.size).sum();
    Ok(Preview {
        version: config.res_version,
        download_bytes: game_bytes + packed,
        install_bytes: game_bytes + launcher.iter().map(|e| e.size).sum::<u64>(),
        approximate: false,
        parts: merge_parts(&entries),
    })
}

// ------------ Patch Updates ------------
// The binary patches published beside the resource list (`lastdiff.bin`), and the deltas an update takes from them: a
// patch is used when the installed file is the recorded old object and the patch is small next to the new file.

const LASTDIFF_MEMBER: &str = "lastdiff.bin";
const MAX_PATCH_SHARE: (u64, u64) = (3, 5);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Object {
    md5: [u8; 16],
    size: u64,
}

#[derive(Clone, Debug, PartialEq)]
struct Diff {
    old: Object,
    new: Object,
    patch: Object,
    section: Option<String>,
}

// Reads an md5-dot-size object name, or None when either half is malformed.
fn object(text: &str) -> Option<Object> {
    let (md5, size) = text.trim().rsplit_once('.')?;
    Some(Object { md5: md5_from_hex(md5)?, size: size.parse().ok()? })
}

// Parses the patch list into diffs with their voice section, skipping unreadable patches.
fn parse_lastdiff(xml: &str) -> Vec<Diff> {
    let mut section: Option<String> = None;
    let mut diffs = Vec::new();
    let mut bad = 0usize;
    for (name, body, _, closing) in tags(xml) {
        match (name, closing) {
            ("Section", false) => section = Some(attribute(body, "resversion").unwrap_or_default().to_string()),
            ("Section", true) => section = None,
            ("Patch", false) => {
                let read = |name| attribute(body, name).and_then(object);
                match (read("oldfile"), read("newfile"), read("patch")) {
                    (Some(old), Some(new), Some(patch)) if patch.size > 0 => {
                        diffs.push(Diff { old, new, patch, section: section.clone() })
                    }
                    _ => bad += 1,
                }
            }
            _ => {}
        }
    }
    if bad > 0 {
        log::warn!("nte: {bad} patch(es) in lastdiff.bin could not be read and are not used");
    }
    diffs
}

// Decodes and checks the patch list from the list zip, giving no patches on any failure.
fn read_lastdiff(archive: Vec<u8>, key: &[u8; 16], expected: Option<&str>) -> Vec<Diff> {
    let decoded =
        members::read_member(archive, LASTDIFF_MEMBER, MAX_LIST_BYTES).and_then(|raw| decode_container(&raw, key));
    let xml = match decoded {
        Ok(xml) => xml,
        Err(e) => {
            log::warn!("nte: no patch list, updates download whole files: {e}");
            return Vec::new();
        }
    };
    if let Some(expected) = expected {
        let got = md5_hex(&xml);
        if got != expected {
            log::warn!(
                "nte: the patch list digest {got} does not match the {expected} config.xml gives; patches are not used"
            );
            return Vec::new();
        }
    }
    match String::from_utf8(xml) {
        Ok(text) => parse_lastdiff(&text),
        Err(e) => {
            log::warn!("nte: the patch list is not valid UTF-8 ({e}); patches are not used");
            Vec::new()
        }
    }
}

// Tells whether a patch is at most three fifths of the new file's size.
fn worth_it(patch: u64, size: u64) -> bool {
    patch.saturating_mul(MAX_PATCH_SHARE.1) <= size.saturating_mul(MAX_PATCH_SHARE.0)
}

struct Selection {
    deltas: Vec<Delta>,
    too_big: usize,
}

// Picks a patch for each file whose recorded copy is its old object and whose pack is installed.
fn select<'a>(
    diffs: &[Diff],
    sections: &[(String, String)],
    files: impl IntoIterator<Item = (&'a str, &'a Entry)>,
    recorded: &[RecordEntry],
    installed: &[String],
    base: &str,
) -> Selection {
    let mut selection = Selection { deltas: Vec::new(), too_big: 0 };
    if diffs.is_empty() || recorded.is_empty() {
        return selection;
    }
    let old: HashMap<String, &RecordEntry> = recorded.iter().map(|file| (manifest_key(&file.path), file)).collect();
    let voices: HashMap<&str, &str> = sections.iter().map(|(version, tag)| (version.as_str(), tag.as_str())).collect();
    let mut by_new: HashMap<Object, Vec<&Diff>> = HashMap::new();
    for diff in diffs {
        by_new.entry(diff.new).or_default().push(diff);
    }
    let applies = |diff: &Diff, tag: &str| match diff.section.as_deref() {
        None => true,
        Some(version) => {
            voices.get(version) == Some(&tag) && (installed.is_empty() || installed.iter().any(|t| t == tag))
        }
    };
    for (tag, entry) in files {
        let Hash::Md5(md5) = entry.hash else {
            continue;
        };
        let Some(was) = old.get(&manifest_key(&entry.path)) else {
            continue;
        };
        let Hash::Md5(was_md5) = Hash::parse(&was.hash) else {
            continue;
        };
        let (new, from) = (Object { md5, size: entry.size }, Object { md5: was_md5, size: was.size });
        if new == from {
            continue;
        }
        let Some(diff) = by_new.get(&new).and_then(|found| found.iter().find(|d| d.old == from && applies(d, tag)))
        else {
            continue;
        };
        if !worth_it(diff.patch.size, entry.size) {
            selection.too_big += 1;
            continue;
        }
        let patch = &diff.patch;
        selection.deltas.push(Delta::single(
            Patch::whole(object_url(base, &hex::encode(patch.md5), patch.size), patch.size, Hash::Md5(patch.md5)),
            Base::new(entry.path.clone(), from.size, Hash::Md5(from.md5)),
            entry.path.clone(),
            extract::hpatchz_patcher(),
        ));
    }
    selection
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use crate::backend::downloads::manifest::Source;

    use super::*;

    // ------------ Patch Updates Tests ------------

    const BASE: &str = "https://cdn.example/PC_150";
    const OLD: &str = "d51e240ea0935ae807a6e2bda01705c5";
    const NEW: &str = "2fe7737c5ee0cb465dd214a07d59f372";
    const PATCH: &str = "4b722df4bf5fd4f63b7407734dcabaa1";
    const VOICE_OLD: &str = "e0320e641218a9ecc0fe33a9a0eecae2";
    const VOICE_NEW: &str = "510045ff1a80daf344298da7c3ad2803";
    const VOICE_PATCH: &str = "5566025e41106fc1c36557acf7145fde";

    fn md5(text: &str) -> [u8; 16] {
        let mut bytes = [0u8; 16];
        hex::decode_to_slice(text, &mut bytes).unwrap();
        bytes
    }

    fn entry(path: &str, md5_text: &str, size: u64) -> Entry {
        Entry { path: path.into(), size, hash: Hash::Md5(md5(md5_text)), source: Source::Url("".into()), live: true }
    }

    fn recorded(path: &str, md5_text: &str, size: u64) -> RecordEntry {
        RecordEntry { path: path.to_string(), size, hash: md5_text.to_string(), mtime: Some(1) }
    }

    fn sample() -> String {
        format!(
            r#"<?xml version="1.0" ?>
<PatchList>
	<Patch oldfile="{OLD}.1000" newfile="{NEW}.1100" patch="{PATCH}.100" v="caede9"/>
	<Patch oldfile="{NEW}.1100" newfile="{OLD}.1000" patch="{PATCH}.900" v="caede9">
		<Block index="0" start="0" size="900" md5="{PATCH}"/>
	</Patch>
	<Patch oldfile="broken" newfile="{NEW}.1100" patch="{PATCH}.1" v="x"/>
	<Section resversion="0.104.4">
		<Patch oldfile="{VOICE_OLD}.500" newfile="{VOICE_NEW}.600" patch="{VOICE_PATCH}.50" v="a19166"/>
	</Section>
	<Section resversion="0.103.4"/>
</PatchList>"#
        )
    }

    fn sections() -> Vec<(String, String)> {
        vec![("0.104.4".into(), "pakchunk104".into()), ("0.103.4".into(), "pakchunk103".into())]
    }

    #[test]
    fn the_patch_list_reads_patches_blocks_and_voice_sections() {
        let diffs = parse_lastdiff(&sample());
        assert_eq!(diffs.len(), 3, "the unreadable patch is dropped");
        assert_eq!(diffs[0].old, Object { md5: md5(OLD), size: 1000 });
        assert_eq!(diffs[0].new, Object { md5: md5(NEW), size: 1100 });
        assert_eq!(diffs[0].patch, Object { md5: md5(PATCH), size: 100 });
        assert_eq!(diffs[0].section, None);
        assert_eq!(diffs[1].patch.size, 900);
        assert_eq!(diffs[1].section, None, "blocks inside a patch do not open a section");
        assert_eq!(diffs[2].section.as_deref(), Some("0.104.4"));
        assert!(parse_lastdiff("not xml").is_empty());
    }

    #[test]
    fn a_patch_is_used_when_the_recorded_file_is_its_old_object() {
        let diffs = parse_lastdiff(&sample());
        let files = [entry("Paks/a.pak", NEW, 1100), entry("Paks/b.pak", NEW, 1100), entry("Paks/c.pak", NEW, 1100)];
        let record =
            [recorded("paks/A.pak", OLD, 1000), recorded("Paks/b.pak", OLD, 999), recorded("Paks/c.pak", NEW, 1100)];
        let listed = files.iter().map(|e| ("baseTag", e));
        let chosen = select(&diffs, &sections(), listed, &record, &[], BASE);
        assert_eq!(chosen.deltas.len(), 1, "only the file whose recorded md5 and size match the old object");
        let delta = &chosen.deltas[0];
        assert_eq!(delta.outputs, vec![Box::<str>::from("Paks/a.pak")]);
        assert_eq!(delta.bases, vec![Base::new("Paks/a.pak", 1000, Hash::Md5(md5(OLD)))]);
        assert_eq!(delta.patch, Patch::whole(format!("{BASE}/Res/4/{PATCH}.100"), 100, Hash::Md5(md5(PATCH))));
    }

    #[test]
    fn a_patch_over_sixty_percent_of_the_new_file_is_not_used() {
        assert!(worth_it(60, 100));
        assert!(!worth_it(61, 100));
        assert!(worth_it(0, 0));
        let diffs = parse_lastdiff(&sample());
        let files = [entry("a.pak", OLD, 1000)];
        let chosen =
            select(&diffs, &[], files.iter().map(|e| ("baseTag", e)), &[recorded("a.pak", NEW, 1100)], &[], BASE);
        assert!(chosen.deltas.is_empty());
        assert_eq!(chosen.too_big, 1);
    }

    #[test]
    fn no_record_or_no_patch_list_gives_no_delta() {
        let diffs = parse_lastdiff(&sample());
        let files = [entry("a.pak", NEW, 1100)];
        assert!(select(&diffs, &[], files.iter().map(|e| ("baseTag", e)), &[], &[], BASE).deltas.is_empty());
        assert!(select(&[], &[], files.iter().map(|e| ("baseTag", e)), &[recorded("a.pak", OLD, 1000)], &[], BASE)
            .deltas
            .is_empty());
        let unhashed = [Entry { hash: Hash::None, ..entry("a.pak", NEW, 1100) }];
        assert!(select(
            &diffs,
            &[],
            unhashed.iter().map(|e| ("baseTag", e)),
            &[recorded("a.pak", OLD, 1000)],
            &[],
            BASE
        )
        .deltas
        .is_empty());
    }

    #[test]
    fn voice_section_patches_apply_only_to_their_installed_voice_pack() {
        let diffs = parse_lastdiff(&sample());
        let voice = entry("TagPatchPaks/pakchunk104-Windows_0_P.pak", VOICE_NEW, 600);
        let record = [recorded("TagPatchPaks/pakchunk104-Windows_0_P.pak", VOICE_OLD, 500)];
        let run = |tag: &'static str, installed: &[String]| {
            select(&diffs, &sections(), [(tag, &voice)], &record, installed, BASE).deltas.len()
        };
        assert_eq!(run("pakchunk104", &["baseTag".into(), "pakchunk104".into()]), 1);
        assert_eq!(run("pakchunk104", &[]), 1, "a record without groups still matches by tag");
        assert_eq!(run("pakchunk104", &["baseTag".into(), "pakchunk103".into()]), 0, "the pack is not installed");
        assert_eq!(run("pakchunk103", &[]), 0, "the section belongs to another pack");
        assert_eq!(run("baseTag", &[]), 0);
        assert_eq!(
            select(&diffs, &[], [("pakchunk104", &voice)], &record, &[], BASE).deltas.len(),
            0,
            "an unknown section is never used"
        );
    }

    #[test]
    fn a_patch_object_sits_beside_the_game_files() {
        assert_eq!(object_url(BASE, PATCH, 67985333), format!("{BASE}/Res/4/{PATCH}.67985333"));
        assert_eq!(object(&format!("{PATCH}.67985333")), Some(Object { md5: md5(PATCH), size: 67985333 }));
        assert_eq!(object("nodot"), None);
        assert_eq!(object(&format!("{PATCH}.x")), None);
    }
}

#[cfg(test)]
mod nte_tests {
    use crate::backend::system::fs_util::TempDir;

    use super::*;

    // ------------ Neverness to Everness Tests ------------
    // The resource list read into whole files, blocks written in place and pak ranges, update patches, the launcher
    // feed, and branch redirects.

    const BASE: &str = "https://cdn.example/publish_PC";
    const MD5_A: &str = "0cc175b9c0f1b6a831c399e269772661";
    const MD5_B: &str = "92eb5ffee6ae2fec3ad71c777531578f";

    fn parsed(xml: &str) -> Vec<(String, Entry)> {
        parse_reslist(xml, BASE).unwrap().items
    }

    #[test]
    fn files_belong_to_the_group_they_are_listed_in_not_the_one_they_are_nested_in() {
        let xml = format!(
            r#"<ResList version="7">
            <Res filename="Base/a.pak" filesize="1" md5="{MD5_A}"/>
            <BaseVersion>
                <Res filename="Base/b.pak" filesize="2" md5="{MD5_A}"/>
            </BaseVersion>
            <BaseVersion tag="baseTag">
                <Res filename="Base/c.pak" filesize="3" md5="{MD5_A}"/>
            </BaseVersion>
            <BaseVersion tag="pakchunk102">
                <Res filename="Voice/en.pak" filesize="4" md5="{MD5_A}"/>
                <BaseVersion>
                    <Res filename="Voice/en2.pak" filesize="5" md5="{MD5_A}"/>
                </BaseVersion>
            </BaseVersion>
        </ResList>"#
        );
        let list = parse_reslist(&xml, BASE).unwrap();
        let tagged: Vec<(&str, &str)> = list.items.iter().map(|(tag, e)| (&*e.path, tag.as_str())).collect();
        assert_eq!(
            tagged,
            vec![
                ("Base/a.pak", BASE_TAG),
                ("Base/b.pak", BASE_TAG),
                ("Base/c.pak", BASE_TAG),
                ("Voice/en.pak", "pakchunk102"),
                ("Voice/en2.pak", "pakchunk102"),
            ]
        );
        assert_eq!(list.tag_totals(), vec![(BASE_TAG.to_string(), 6, 3), ("pakchunk102".to_string(), 9, 2)]);

        let picks = |picked: Option<&[String]>| manifest_of("7".into(), vec![], &list, vec![], picked);
        let all = picks(None);
        assert_eq!(
            (all.entries.len(), all.groups.as_slice()),
            (5, &[BASE_TAG.to_string(), "pakchunk102".to_string()][..])
        );
        let base_only = picks(Some(&[]));
        assert_eq!((base_only.entries.len(), base_only.groups.as_slice()), (3, &[BASE_TAG.to_string()][..]));
    }

    #[test]
    fn an_update_patches_recorded_files_of_the_packs_it_keeps() {
        let xml = format!(
            r#"<ResList version="2">
            <Res filename="a.pak" filesize="10" md5="{MD5_B}"/>
            <BaseVersion version="0.102.4" tag="pakchunk102">
                <Res filename="v.pak" filesize="10" md5="{MD5_B}"/>
            </BaseVersion>
        </ResList>"#
        );
        let mut list = parse_reslist(&xml, BASE).unwrap();
        assert_eq!(list.sections, vec![("0.102.4".to_string(), "pakchunk102".to_string())]);
        list.diffs = super::parse_lastdiff(&format!(
            r#"<PatchList><Patch oldfile="{MD5_A}.8" newfile="{MD5_B}.10" patch="{MD5_A}.2"/>
            <Section resversion="0.102.4"><Patch oldfile="{MD5_A}.9" newfile="{MD5_B}.10" patch="{MD5_B}.3"/></Section></PatchList>"#
        ));
        let record: Record = serde_json::from_value(json!({
            "format": "test", "version": "1", "groups": [BASE_TAG, "pakchunk102"],
            "files": [{ "path": "a.pak", "size": 8, "hash": MD5_A }, { "path": "v.pak", "size": 9, "hash": MD5_A }]
        }))
        .unwrap();
        let outputs = |picked: Option<&[String]>| {
            let manifest = manifest_of("2".into(), vec![], &list, vec![], picked);
            update_patches(&list, &manifest, &record, BASE).into_iter().flat_map(|d| d.outputs).collect::<Vec<_>>()
        };
        assert_eq!(outputs(None), vec![Box::<str>::from("a.pak"), "v.pak".into()]);
        assert_eq!(outputs(Some(&[])), vec![Box::<str>::from("a.pak")], "a pack the update drops gets no patch");
        assert!(update_patches(&list, &manifest_of("2".into(), vec![], &list, vec![], None), &Record::default(), BASE)
            .is_empty());
    }

    #[test]
    fn a_list_becomes_whole_files_blocks_written_in_place_and_ranges_of_a_pak() {
        let xml = format!(
            r#"<ResList version="1">
            <Res filename="whole.bin" filesize="10" md5="{MD5_A}"/>
            <Res filename="empty.bin" filesize="0" md5="{MD5_A}"/>
            <Res filename="blocks.pak" filesize="10" md5="{MD5_A}">
                <Block start="5" size="5" md5="{MD5_B}"/>
                <Block start="0" size="5" md5="{MD5_A}"/>
            </Res>
            <Res filename="gap.pak" filesize="10" md5="{MD5_A}">
                <Block start="0" size="5" md5="{MD5_A}"/>
            </Res>
            <Pak md5="{MD5_B}" filesize="1000">
                <Entry name="\Content\x.uasset" offset="40" size="7" md5="{MD5_A}"/>
            </Pak>
        </ResList>"#
        );
        let sources: Vec<Source> = parsed(&xml).into_iter().map(|(_, e)| e.source).collect();
        let whole = format!("{BASE}/Res/0/{MD5_A}.10");
        assert_eq!(sources[0], Source::Url(whole.clone().into()));
        assert!(matches!(&sources[1], Source::Segments { parts, .. } if parts.is_empty()));
        match &sources[2] {
            Source::Segments { object, parts } => {
                assert_eq!(**object, *whole);
                assert_eq!(
                    parts.iter().map(|p| (p.src, p.dst, p.size)).collect::<Vec<_>>(),
                    vec![(0, 0, 5), (5, 5, 5)]
                );
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(sources[3], Source::Url(whole.into()), "blocks that leave a gap fall back to the whole file");
        let Source::Segments { object, parts } = &sources[4] else { panic!() };
        assert_eq!(**object, *format!("{BASE}/Res/9/{MD5_B}.1000"));
        assert_eq!((parts[0].src, parts[0].dst, parts[0].size), (40, 0, 7));
        assert_eq!(&*parsed(&xml)[4].1.path, "Content/x.uasset");
    }

    #[test]
    fn the_launcher_feed_lists_one_zip_per_runtime_file() {
        let xml = format!(
            r#"<Manifest><Url BaseUrl="https://dl.example/launcher/"/><ProductVersion Version="2.1"/>
            <File Path="bin\cef.dll" Size="9" Checksum="{MD5_A}" ZipSize="4" ZipChecksum="{MD5_B}"/>
            <File Path="qml/Flat/plugins.qmltypes" Size="0" Checksum="{MD5_A}" ZipSize="158" ZipChecksum="{MD5_B}"/></Manifest>"#
        );
        let files = parse_launcher_manifest(&xml).unwrap();
        assert_eq!(&*files[0].path, "NTEGlobal/bin/cef.dll");
        assert_eq!(files[0].url(), "https://dl.example/launcher/2.1/bin/cef.dll.zip");
        assert_eq!((files[0].size, files[0].fetch_size()), (9, 4));
        assert_eq!(files[0].hash, Hash::Md5(md5_bytes(MD5_A, "test").unwrap()));
        assert_eq!(files[1].hash, Hash::None, "an empty runtime file is checked by size, its listed checksum is wrong");
        assert!(parse_launcher_manifest("<Manifest/>").is_err());
    }

    #[test]
    fn a_pinned_container_still_decodes() {
        let raw = hex::decode(
            "50617463686572584d4c300017000000f396f7631f828281094c269cf67fd3ee745c86fb8d0e846fcf1e681eca909320",
        )
        .unwrap();
        assert_eq!(decode_container(&raw, &[0x11; 16]).unwrap(), b"<ResourceList kat='1'/>".to_vec());
        assert!(decode_container(&raw, &[0x12; 16]).is_err());
    }

    fn encoded(json: &str) -> String {
        use base64::Engine;
        base64::engine::general_purpose::STANDARD.encode(json)
    }

    #[test]
    fn an_old_branch_points_at_the_one_now_published() {
        let config = encoded(
            r#"{"appVersion":"0.0","gameResUrl":["https://ntecdn1.perfectworld.com/clientRes","https://ntecdn2.perfectworld.com/clientRes/"],"branchName":"PC_140","appId":"3000001"}"#,
        );
        let xml = format!(
            "<config><ResVersion>1.3.10</ResVersion><ResConfig>{config}</ResConfig><Extra><listHash>{MD5_A}</listHash></Extra></config>"
        );
        let feed = parse_config(&xml);
        assert_eq!(feed.res_version.as_deref(), Some("1.3.10"));
        assert_eq!(feed.list_hash.as_deref(), Some(MD5_A));
        assert_eq!(
            feed.redirect,
            Some(Redirect {
                branch: "PC_140".into(),
                roots: vec![
                    "https://ntecdn1.perfectworld.com/clientRes".into(),
                    "https://ntecdn2.perfectworld.com/clientRes".into()
                ],
            })
        );
        assert_eq!(
            bases_of(&feed.redirect.unwrap().roots, "PC_140"),
            vec![
                "https://ntecdn1.perfectworld.com/clientRes/PC_140".to_string(),
                "https://ntecdn2.perfectworld.com/clientRes/PC_140".to_string()
            ]
        );
    }

    #[test]
    fn the_published_branch_has_no_redirect_and_bad_ones_are_ignored() {
        let feed = parse_config(&format!(
            "<config><ResVersion>1.4.5</ResVersion><listHash>{MD5_B}</listHash><diffHash>{MD5_A}</diffHash></config>"
        ));
        assert_eq!(
            feed,
            Feed {
                res_version: Some("1.4.5".into()),
                list_hash: Some(MD5_B.into()),
                diff_hash: Some(MD5_A.into()),
                redirect: None,
                pre_release: None
            }
        );
        for json in [r#"{"branchName":"../../etc"}"#, r#"{"branchName":""}"#, r#"{"gameResUrl":["https://x.example"]}"#]
        {
            assert_eq!(parse_redirect(&encoded(json)), None, "{json}");
        }
        assert_eq!(parse_redirect("not base64!"), None);
        let insecure =
            parse_redirect(&encoded(r#"{"branchName":"PC_150","gameResUrl":["http://x.example/clientRes"]}"#)).unwrap();
        assert!(insecure.roots.is_empty(), "only https roots are taken");
        assert_eq!(
            parse_config("<config/>"),
            Feed { res_version: None, list_hash: None, diff_hash: None, redirect: None, pre_release: None }
        );
    }

    #[tokio::test]
    async fn only_an_open_pre_release_names_its_branch() {
        let feed = |status: &str, branch: &str| {
            parse_config(&format!(
                "<config><ResVersion>1.5.12</ResVersion><PreReleaseBranch>{branch}</PreReleaseBranch>\
                 <PreReleaseVersion>1.6.2</PreReleaseVersion><PreReleaseStatus>{status}</PreReleaseStatus></config>"
            ))
            .pre_release
        };
        assert_eq!(feed("start", "PC_160").as_deref(), Some("PC_160"));
        assert_eq!(feed("end", "PC_150"), None, "a pre-release that has ended is not offered");
        assert_eq!(feed("start", "../PC_160"), None);
        assert_eq!(feed("start", ""), None);
        assert_eq!(parse_config("<config><PreReleaseBranch>PC_160</PreReleaseBranch></config>").pre_release, None);
        let live = Config {
            res_version: "1.5.12".into(),
            list_hash: MD5_A.into(),
            diff_hash: None,
            bases: vec![BASE.into()],
            pre_release: None,
        };
        assert_eq!(fetch_pre_release(&live).await.map(|next| next.is_none()), Ok(true));
    }

    #[test]
    fn every_group_but_a_voice_pack_is_kept_whatever_is_picked() {
        let xml = format!(
            r#"<ResList version="1.6.2">
            <Res filename="a.pak" filesize="1" md5="{MD5_A}"/>
            <BaseVersion version="0.101.2" tag="ManageResTag">
                <Res filename="m.pak" filesize="2" md5="{MD5_A}"/>
            </BaseVersion>
            <BaseVersion version="0.102.2" tag="MoviesTag">
                <Res filename="s.mp4" filesize="3" md5="{MD5_A}"/>
            </BaseVersion>
            <BaseVersion version="0.102.13" tag="pakchunk102">
                <Res filename="v.pak" filesize="4" md5="{MD5_A}"/>
            </BaseVersion>
        </ResList>"#
        );
        let list = parse_reslist(&xml, BASE).unwrap();
        let none = manifest_of("1.6.2".into(), vec![], &list, vec![], Some(&[]));
        assert_eq!(none.groups, vec![BASE_TAG.to_string(), "ManageResTag".into(), "MoviesTag".into()]);
        let english = manifest_of("1.6.2".into(), vec![], &list, vec![], Some(&["pakchunk102".into()]));
        assert_eq!(english.entries.len(), 4);
    }

    #[tokio::test]
    async fn an_entry_without_a_launcher_feed_installs_the_game_alone() {
        let china = crate::backend::library::game_profiles::profile("nte-cn");
        assert_eq!(fetch_launcher(china).await, Ok(Vec::new()));
        assert_eq!(app_id(china), "1289");
        assert_eq!(&crypto_key(china)[..13], b"1289@Patcher0");
    }

    #[test]
    fn only_the_official_launchers_file_record_is_forgotten() {
        let dir = TempDir::new("nte-patcher-record");
        dir.write("NTEGlobal/UserData/Patcher/PatcherSDK/config.xml", b"<config/>");
        dir.write("NTEGlobal/UserData/Patcher/PatcherSDK/tmp/client.xml", b"x");
        dir.write("NTEGlobal/UserData/Patcher/fhd/PatcherSDK/config.xml", b"<config/>");
        dir.write("NTEGlobal/UserData/Patcher/hd/PatcherSDK/config.xml", b"<config/>");
        dir.write("NTEGlobal/UserData/Config/Config.ini", b"x");
        dir.write("NTEGlobal/UserData/Log/Patcher/log/PC_150.log", b"x");
        dir.write(GAME_EXE, b"x");
        assert_eq!(forget_patcher_record(dir.path(), Some(UHD)), 2);
        let root = dir.path();
        assert!(!root.join("NTEGlobal/UserData/Patcher/PatcherSDK").exists());
        assert!(root.join("NTEGlobal/UserData/Patcher/hd/PatcherSDK").is_dir(), "the other edition's record stays");
        assert!(root.join("NTEGlobal/UserData/Config/Config.ini").is_file());
        assert!(root.join("NTEGlobal/UserData/Log/Patcher/log/PC_150.log").is_file());
        assert!(root.join(GAME_EXE).is_file());
        assert_eq!(forget_patcher_record(root, None), 0);
        assert_eq!(forget_patcher_record(root, Some(HD)), 1);
        assert_eq!(forget_patcher_record(&root.join("missing"), None), 0);
    }

    #[test]
    fn a_launch_forgets_only_a_record_of_another_version() {
        let dir = TempDir::new("nte-stale-record");
        let config = "NTEGlobal/UserData/Patcher/PatcherSDK/config.xml";
        dir.write(config, b"<config>\n    <ResVersion>1.5.8</ResVersion>\n</config>");
        assert_eq!(patcher_record_versions(dir.path(), None), ["1.5.8"]);
        drop_stale_records(dir.path(), None, Some("1.5.8"));
        drop_stale_records(dir.path(), None, None);
        assert!(dir.path().join(config).is_file());

        drop_stale_records(dir.path(), None, Some("1.6.4"));
        assert!(!dir.path().join("NTEGlobal/UserData/Patcher/PatcherSDK").exists());
        assert!(patcher_record_versions(dir.path(), None).is_empty());
        drop_stale_records(dir.path(), None, Some("1.6.4"));
    }

    // ------------ Editions Tests ------------

    fn nte() -> &'static GameProfile {
        game_profiles::profile("nte")
    }

    fn recorded(root: &Path, files: &[(&str, u64)]) -> Vec<RecordEntry> {
        let entries: Vec<Entry> = files.iter().map(|(path, size)| Entry::new(*path, *size, Hash::None, "")).collect();
        let mut record = Record::of(root, "1.6.4", &entries);
        record.save(root).unwrap();
        record.files().to_vec()
    }

    #[test]
    fn an_edition_is_found_by_the_launchers_short_name() {
        let json = br#"[
            {"abbr": "fhd", "resConfig": {"branchName": "PC_160", "gameResUrl": ["https://a.example/clientRes/"]}},
            {"abbr": "hd", "resConfig": {"branchName": "PC_160_SD", "gameResUrl": ["http://plain.example"]}}
        ]"#;
        let roots = vec!["https://a.example/clientRes".to_string()];
        assert_eq!(parse_edition(json, UHD), Some(Redirect { branch: "PC_160".into(), roots }));
        assert_eq!(parse_edition(json, HD), Some(Redirect { branch: "PC_160_SD".into(), roots: vec![] }));
        assert_eq!(parse_edition(br#"[{"abbr": "hd", "resConfig": {"branchName": "../x"}}]"#, HD), None);
        assert_eq!(parse_edition(b"{}", HD), None);
    }

    #[test]
    fn a_new_install_uses_the_editions_folder_and_an_older_one_stays_in_the_main_folder() {
        let dir = TempDir::new("nte-homes");
        let root = dir.path();
        assert_eq!((home(nte(), root, Some(UHD)), home(nte(), root, Some(HD))), ("fhd/", "hd/"));
        assert!(editions_on_disk(nte(), root).is_empty());
        let china = game_profiles::profile("nte-cn");
        assert_eq!(home(china, root, None), "", "a region without editions keeps its one folder");
        assert!(Nte::default().qualities_on_disk(china, root).is_empty());

        dir.write("Client/WindowsNoEditor/HT/Content/Paks/a.pak.part", b"x");
        assert_eq!(home(nte(), root, Some(UHD)), "", "an unfinished older download goes on where it was");
        dir.write(&format!("fhd/{GAME_EXE}"), b"x");
        assert_eq!(home(nte(), root, Some(UHD)), "fhd/", "what is left in the main folder does not count");
        dir.write(GAME_EXE, b"x");
        assert_eq!(home(nte(), root, Some(UHD)), "");
        assert_eq!(editions_on_disk(nte(), root), [UHD]);
    }

    #[test]
    fn a_half_finished_switch_leaves_the_recorded_edition_installed() {
        let dir = TempDir::new("nte-half-switch");
        dir.write(GAME_EXE, b"x");
        dir.write(&format!("hd/{GAME_EXE}"), b"x");
        assert_eq!(editions_on_disk(nte(), dir.path()), [UHD, HD], "with no record both are taken as installed");
        recorded(dir.path(), &[(GAME_EXE, 1)]);
        assert_eq!(editions_on_disk(nte(), dir.path()), [UHD]);
        assert_eq!(launch_quality(nte(), dir.path(), HD), UHD);
        recorded(dir.path(), &[(&format!("hd/{GAME_EXE}"), 1)]);
        assert_eq!(editions_on_disk(nte(), dir.path()), [HD]);
    }

    #[test]
    fn a_switch_names_the_whole_other_edition_and_nothing_else_does() {
        let dir = TempDir::new("nte-other-edition");
        dir.write(GAME_EXE, b"x");
        dir.write("NTEGlobal/NTEGlobalGame.exe", b"x");
        let files = recorded(dir.path(), &[(GAME_EXE, 1), ("NTEGlobal/NTEGlobalGame.exe", 1)]);
        let left = other_edition(dir.path(), "hd/", true, &files);
        assert_eq!(left.files, [Leftover::sized(GAME_EXE, 1)], "the shared launcher stays");
        assert_eq!(left.dirs, [Box::<str>::from("Client"), "fhd".into()]);

        dir.write(&format!("hd/{GAME_EXE}"), b"x");
        let kept = other_edition(dir.path(), "", false, &files);
        assert!(kept.files.is_empty() && kept.dirs.is_empty(), "a second edition the player installed stays");
        mark_unfinished(dir.path(), "hd/").unwrap();
        assert_eq!(other_edition(dir.path(), "", false, &files).dirs, [Box::<str>::from("hd")]);
    }

    #[test]
    fn files_the_game_streams_are_not_installed_and_paths_move_into_the_editions_folder() {
        let xml = format!(
            r#"<ResList version="1.6.4">
            <Res filename="Client/WindowsNoEditor/HT/Content/Paks/a.pak" filesize="1" md5="{MD5_A}"/>
            <BaseVersion version="0.101.2" tag="ManageResTag">
                <Res filename="Client/WindowsNoEditor/HT/Content/TagPatchPaks/m.pak" filesize="2" md5="{MD5_A}"/>
                <Res filename="Client/WindowsNoEditor/HT/Content/PatchPaks/p.pak" filesize="3" md5="{MD5_A}"/>
            </BaseVersion>
            <BaseVersion version="0.102.2" tag="pakchunk102">
                <Res filename="Client/WindowsNoEditor/HT/Content/TagPatchPaks/v.pak" filesize="4" md5="{MD5_A}"/>
            </BaseVersion>
        </ResList>"#
        );
        let mut list = parse_reslist(&xml, BASE).unwrap();
        list.leave_streamed();
        let placed = list.placed("hd/");
        let paths: Vec<&str> = placed.items.iter().map(|(_, entry)| &*entry.path).collect();
        let content = "hd/Client/WindowsNoEditor/HT/Content";
        let kept = ["Paks/a.pak", "PatchPaks/p.pak", "TagPatchPaks/v.pak"].map(|path| format!("{content}/{path}"));
        assert_eq!(paths, kept);
        assert_eq!(placed.streamed, [format!("{content}/TagPatchPaks/m.pak").into()]);
        assert_eq!(list.placed("").items[0].1, list.items[0].1, "the main folder adds nothing");
    }

    #[test]
    fn an_ini_value_is_set_in_its_own_section_and_the_rest_is_untouched() {
        let text =
            "[GENERAL]\r\nad=1\r\npreviousGameExist=0\r\n[MulClient]\r\ngameList=a|b\r\n[Game]\r\nCategory=x\r\n";
        let main = with_ini_value(text, "general", "previousGameExist", "1");
        assert_eq!(main, text.replace("previousGameExist=0", "previousGameExist=1"));
        let picked = with_ini_value(text, "MulClient", "Category", "hd");
        assert_eq!(picked, text.replace("[MulClient]\r\n", "[MulClient]\r\nCategory=hd\r\n"));
        assert_eq!(with_ini_value("", "MulClient", "Category", "hd"), "[MulClient]\nCategory=hd\n");
    }

    #[test]
    fn the_official_launcher_is_pointed_at_the_edition_and_its_folder() {
        let dir = TempDir::new("nte-launcher-edition");
        let path = "NTEGlobal/UserData/Config/Config.ini";
        point_launcher_at(dir.path(), HD).unwrap();
        assert!(!dir.path().join("NTEGlobal").exists(), "a copy without the launcher gets no settings");

        dir.write("NTEGlobal/NTEGlobalGame.exe", b"x");
        let read = || std::fs::read(dir.path().join(path)).unwrap();
        point_launcher_at(dir.path(), HD).unwrap();
        assert_eq!(read(), b"[GENERAL]\npreviousGameExist=0\n[MulClient]\nCategory=hd\n");

        dir.write(path, b"[GENERAL]\r\npreviousGameExist=0\r\nname=\xd3\xc3\r\n[MulClient]\r\nCategory=hd\r\n");
        dir.write(GAME_EXE, b"x");
        point_launcher_at(dir.path(), UHD).unwrap();
        let expected = b"[GENERAL]\r\npreviousGameExist=1\r\nname=\xd3\xc3\r\n[MulClient]\r\nCategory=fhd\r\n";
        assert_eq!(read(), expected, "text in another encoding is kept byte for byte");
    }
}
