// ------------ Upscaler Swaps ------------
// Swaps a game's DLSS, FSR and XeSS files for other versions from DLSS Swapper's public list, keeping the game's own
// files in the launcher's data folder. Jobs put the game's own back first; the swap returns after them and at launch.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::backend::library::{file_ops, game_profiles};
use crate::backend::system::fs_util::{self, md5_hex, write_atomic};
use crate::backend::system::host::{self, App};
use crate::backend::system::http;

const LIST_URL: &str = "https://beeradmoore.github.io/dlss-swapper/manifest.json";
const DOWNLOAD_HOST: &str = "dlss-swapper-downloads.beeradmoore.com";
const LIST_TTL: Duration = Duration::from_secs(6 * 60 * 60);
const MAX_LIST_BYTES: u64 = 8 * 1024 * 1024;
const MAX_ZIP_BYTES: u64 = 256 * 1024 * 1024;
const MAX_DLL_BYTES: u64 = 512 * 1024 * 1024;
const ORIGINAL: &str = "original";

static WORK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

// ------------ Kinds ------------
// Each file the list offers versions of: its key in the list, its name in a game and the company that signs it.

#[derive(Debug, PartialEq)]
struct Kind {
    key: &'static str,
    file: &'static str,
    signer: &'static str,
}

const KINDS: [Kind; 9] = [
    Kind { key: "dlss", file: "nvngx_dlss.dll", signer: "NVIDIA Corporation" },
    Kind { key: "dlss_g", file: "nvngx_dlssg.dll", signer: "NVIDIA Corporation" },
    Kind { key: "dlss_d", file: "nvngx_dlssd.dll", signer: "NVIDIA Corporation" },
    Kind { key: "fsr_31_dx12", file: "amd_fidelityfx_dx12.dll", signer: "Advanced Micro Devices" },
    Kind { key: "fsr_31_vk", file: "amd_fidelityfx_vk.dll", signer: "Advanced Micro Devices" },
    Kind { key: "xess", file: "libxess.dll", signer: "Intel Corporation" },
    Kind { key: "xess_dx11", file: "libxess_dx11.dll", signer: "Intel Corporation" },
    Kind { key: "xell", file: "libxell.dll", signer: "Intel Corporation" },
    Kind { key: "xess_fg", file: "libxess_fg.dll", signer: "Intel Corporation" },
];

// Returns the kind with the given list key.
fn kind_of(key: &str) -> Option<&'static Kind> {
    KINDS.iter().find(|kind| kind.key == key)
}

// Returns the kind a file in a game is, by its name in any case.
fn kind_of_file(name: &str) -> Option<&'static Kind> {
    KINDS.iter().find(|kind| kind.file.eq_ignore_ascii_case(name))
}

// ------------ The Swap Record ------------
// Per game and file, what was swapped in and the checksum of the game's own copy kept in the backups folder.

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Swap {
    kind: String,
    md5: String,
    version: String,
    original: String,
}

type Record = BTreeMap<String, BTreeMap<String, Swap>>;

// Returns the launcher's folder for the version list, downloaded files, backups and the swap record.
fn home_of(app: &App) -> PathBuf {
    app.backend().user_data.join("upscalers")
}

// Reads the swap record, taking a missing or damaged one as empty.
fn read_record(home: &Path) -> Record {
    let bytes = std::fs::read(home.join("swaps.json")).ok();
    bytes.and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default()
}

// Writes the swap record, dropping games left with no swaps.
fn write_record(home: &Path, record: &mut Record) -> Result<(), String> {
    record.retain(|_, swaps| !swaps.is_empty());
    let bytes = serde_json::to_vec_pretty(record).map_err(|e| e.to_string())?;
    write_atomic(&home.join("swaps.json"), &bytes)
}

// Returns where the game's own copy of a swapped file is kept.
fn backup_path(home: &Path, game_id: &str, rel: &str) -> PathBuf {
    rel.split('/').fold(home.join("backups").join(game_id), |path, part| path.join(part))
}

// Returns where a downloaded version is kept, by its checksum.
fn library_path(home: &Path, md5: &str, kind: &Kind) -> PathBuf {
    home.join("files").join(md5.to_ascii_lowercase()).join(kind.file)
}

// ------------ Files On Disk ------------
// Finding the files in a game, reading their version, checking their signature and copying them in place.

struct Found {
    kind: &'static Kind,
    rel: String,
}

// Lists the upscaler files anywhere in the game folder, by kind and then path, never following links.
fn scan(dir: &Path) -> Vec<Found> {
    let mut found = Vec::new();
    let never = std::sync::atomic::AtomicBool::new(false);
    fs_util::walk_files(dir, &never, |path, _| {
        let kind = path.file_name().and_then(|name| name.to_str()).and_then(kind_of_file);
        let rel = path.strip_prefix(dir).ok().map(|rel| rel.to_string_lossy().replace('\\', "/"));
        if let (Some(kind), Some(rel)) = (kind, rel) {
            found.push(Found { kind, rel });
        }
    });
    found.sort_by(|a, b| (kind_rank(a.kind), &a.rel).cmp(&(kind_rank(b.kind), &b.rel)));
    found
}

// Returns a kind's place in the kinds list, so rows keep a steady order.
fn kind_rank(kind: &Kind) -> usize {
    KINDS.iter().position(|known| known.key == kind.key).unwrap_or(KINDS.len())
}

// Returns a file's checksum, or nothing when it cannot be read.
fn md5_of(path: &Path) -> Option<String> {
    fs_util::md5_file(path, &mut || false, &mut |_| {}).ok().map(|md5| md5.to_ascii_lowercase())
}

// Reads a file's four-part version, or nothing when it has no version info.
fn file_version(path: &Path) -> Option<String> {
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW, VS_FIXEDFILEINFO,
    };
    let wide = crate::backend::system::process::wide_path(path);
    let size = unsafe { GetFileVersionInfoSizeW(wide.as_ptr(), std::ptr::null_mut()) };
    let mut data = vec![0u8; usize::try_from(size).ok().filter(|size| *size > 0)?];
    if unsafe { GetFileVersionInfoW(wide.as_ptr(), 0, size, data.as_mut_ptr().cast()) } == 0 {
        return None;
    }
    let (root, mut info, mut len) = ([0x5c_u16, 0], std::ptr::null_mut(), 0u32);
    let found = unsafe { VerQueryValueW(data.as_ptr().cast(), root.as_ptr(), &mut info, &mut len) } != 0;
    if !found || info.is_null() || (len as usize) < std::mem::size_of::<VS_FIXEDFILEINFO>() {
        return None;
    }
    let fixed = unsafe { std::ptr::read_unaligned(info.cast::<VS_FIXEDFILEINFO>()) };
    let (ms, ls) = (fixed.dwFileVersionMS, fixed.dwFileVersionLS);
    Some(format!("{}.{}.{}.{}", ms >> 16, ms & 0xffff, ls >> 16, ls & 0xffff))
}

// Tells whether a file carries a valid embedded signature from the named company, checked offline.
pub(in crate::backend) fn signed_by(path: &Path, company: &str) -> bool {
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::Security::WinTrust::{
        WinVerifyTrust, WINTRUST_ACTION_GENERIC_VERIFY_V2, WINTRUST_DATA, WINTRUST_FILE_INFO,
        WTD_CACHE_ONLY_URL_RETRIEVAL, WTD_CHOICE_FILE, WTD_REVOKE_NONE, WTD_STATEACTION_CLOSE, WTD_STATEACTION_VERIFY,
        WTD_UI_NONE,
    };

    let wide = crate::backend::system::process::wide_path(path);
    let mut file = WINTRUST_FILE_INFO {
        cbStruct: std::mem::size_of::<WINTRUST_FILE_INFO>() as u32,
        pcwszFilePath: wide.as_ptr(),
        ..Default::default()
    };
    let mut data = WINTRUST_DATA {
        cbStruct: std::mem::size_of::<WINTRUST_DATA>() as u32,
        dwUIChoice: WTD_UI_NONE,
        fdwRevocationChecks: WTD_REVOKE_NONE,
        dwUnionChoice: WTD_CHOICE_FILE,
        dwStateAction: WTD_STATEACTION_VERIFY,
        dwProvFlags: WTD_CACHE_ONLY_URL_RETRIEVAL,
        ..Default::default()
    };
    data.Anonymous.pFile = &mut file;
    let mut action = WINTRUST_ACTION_GENERIC_VERIFY_V2;
    let mut verify = |data: &mut WINTRUST_DATA| unsafe {
        WinVerifyTrust(INVALID_HANDLE_VALUE as _, &mut action, (data as *mut WINTRUST_DATA).cast())
    };
    let signed = verify(&mut data) == 0 && signer_name(data.hWVTStateData).is_some_and(|name| name.contains(company));
    data.dwStateAction = WTD_STATEACTION_CLOSE;
    verify(&mut data);
    signed
}

// Returns the display name on the first signer's certificate of a verified signature.
fn signer_name(state: windows_sys::Win32::Foundation::HANDLE) -> Option<String> {
    use windows_sys::Win32::Security::Cryptography::{CertGetNameStringW, CERT_NAME_SIMPLE_DISPLAY_TYPE};
    use windows_sys::Win32::Security::WinTrust::{
        WTHelperGetProvCertFromChain, WTHelperGetProvSignerFromChain, WTHelperProvDataFromStateData,
    };

    let provider = unsafe { WTHelperProvDataFromStateData(state) };
    let signer = (!provider.is_null()).then(|| unsafe { WTHelperGetProvSignerFromChain(provider, 0, 0, 0) })?;
    let cert = (!signer.is_null()).then(|| unsafe { WTHelperGetProvCertFromChain(signer, 0) })?;
    let context = (!cert.is_null()).then(|| unsafe { (*cert).pCert }).filter(|context| !context.is_null())?;
    let mut name = [0u16; 256];
    let kind = CERT_NAME_SIMPLE_DISPLAY_TYPE;
    let len = unsafe { CertGetNameStringW(context, kind, 0, std::ptr::null(), name.as_mut_ptr(), name.len() as u32) };
    (len > 1).then(|| String::from_utf16_lossy(&name[..len as usize - 1]))
}

// Copies a file over another through a temporary sibling, clearing a read-only mark first.
fn place(from: &Path, to: &Path) -> Result<(), String> {
    if let Some(parent) = to.parent() {
        let made = std::fs::create_dir_all(parent);
        made.map_err(|e| fs_util::fmt_io(&format!("Could not create {}", parent.display()), &e))?;
    }
    let tmp = fs_util::tmp_sibling(to);
    std::fs::copy(from, &tmp).map_err(|e| fs_util::fmt_io(&format!("Could not copy {}", from.display()), &e))?;
    if to.exists() {
        fs_util::ready_for_write(to);
    }
    fs_util::finalize_replace(&tmp, to).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

// ------------ The Version List ------------
// DLSS Swapper's list, kept for six hours and used as it was kept when it cannot be fetched again.

#[derive(Clone, Debug, PartialEq)]
struct Offer {
    kind: &'static Kind,
    version: String,
    label: String,
    md5: String,
    zip_md5: String,
    url: String,
}

// Tells whether a download link is on DLSS Swapper's download host over https.
fn trusted_url(raw: &str) -> bool {
    url::Url::parse(raw).is_ok_and(|url| url.scheme() == "https" && url.host_str() == Some(DOWNLOAD_HOST))
}

// Returns each kind's signed release versions from the list, newest first.
fn offers(list: &Value) -> Vec<Offer> {
    let text = |entry: &Value, key: &str| entry.get(key).and_then(Value::as_str).unwrap_or("").trim().to_string();
    let mut offers = Vec::new();
    for kind in &KINDS {
        let entries = list.get(kind.key).and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]);
        let mut found: Vec<Offer> = entries
            .iter()
            .filter(|entry| entry.get("is_signature_valid") == Some(&Value::Bool(true)))
            .filter(|entry| entry.get("is_dev_file") != Some(&Value::Bool(true)))
            .filter_map(|entry| {
                let (version, extra) = (text(entry, "version"), text(entry, "additional_label"));
                let (md5, url) = (text(entry, "md5_hash").to_ascii_lowercase(), text(entry, "download_url"));
                let usable = !version.is_empty() && md5.len() == 32 && trusted_url(&url);
                let label = if extra.is_empty() { version.clone() } else { format!("{version} {extra}") };
                usable.then(|| Offer {
                    kind,
                    version,
                    label,
                    md5,
                    zip_md5: text(entry, "zip_md5_hash").to_ascii_lowercase(),
                    url,
                })
            })
            .collect();
        found.sort_by(|a, b| match fs_util::is_version_newer(&a.version, &b.version) {
            true => std::cmp::Ordering::Less,
            false if fs_util::is_version_newer(&b.version, &a.version) => std::cmp::Ordering::Greater,
            false => std::cmp::Ordering::Equal,
        });
        found.dedup_by(|a, b| a.label == b.label);
        offers.extend(found);
    }
    offers
}

// Returns the kept list when it is young enough or the fetch is not wanted, else fetches it and keeps it.
async fn load_list(home: &Path, fresh: bool) -> Option<Value> {
    let path = home.join("list.json");
    let kept = || std::fs::read(&path).ok().and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
    let age = std::fs::metadata(&path).and_then(|meta| meta.modified()).ok().and_then(|at| at.elapsed().ok());
    if !fresh && age.is_some_and(|age| age < LIST_TTL) {
        if let Some(list) = kept() {
            return Some(list);
        }
    }
    match fetch_list().await {
        Ok((list, bytes)) => {
            if let Err(e) = write_atomic(&path, &bytes) {
                log::warn!("upscalers: the version list could not be kept: {e}");
            }
            Some(list)
        }
        Err(e) => {
            log::warn!("upscalers: the version list could not be fetched: {e}");
            kept()
        }
    }
}

// Fetches DLSS Swapper's list and returns it parsed and as it came.
async fn fetch_list() -> Result<(Value, bytes::Bytes), String> {
    let sent = http::client().get(LIST_URL).send().await;
    let response = sent.map_err(|e| format!("Request error: {}", http::describe(&e)))?;
    let status = response.status().as_u16();
    if status != 200 {
        return Err(format!("HTTP {status} for {LIST_URL}"));
    }
    let bytes = http::read_capped_to(response, LIST_URL, MAX_LIST_BYTES).await?;
    let list = serde_json::from_slice::<Value>(&bytes).map_err(|e| format!("Invalid JSON from {LIST_URL}: {e}"))?;
    Ok((list, bytes))
}

// Returns the downloaded version, fetching its zip, checking both checksums and the company's signature first.
async fn library_file(home: &Path, offer: &Offer) -> Result<PathBuf, String> {
    let path = library_path(home, &offer.md5, offer.kind);
    let kept = path.clone();
    if host::spawn_blocking(move || md5_of(&kept)).await.ok().flatten().as_deref() == Some(offer.md5.as_str()) {
        return Ok(path);
    }
    if !trusted_url(&offer.url) {
        return Err(format!("{} is not on the download host", offer.url));
    }
    let response = http::download_client()
        .get(&offer.url)
        .send()
        .await
        .map_err(|e| format!("Request error: {}", http::describe(&e)))?;
    let status = response.status().as_u16();
    if status != 200 {
        return Err(format!("HTTP {status} for {}", offer.url));
    }
    let zip = http::read_capped_to(response, &offer.url, MAX_ZIP_BYTES).await?;
    let (offer, target) = (offer.clone(), path.clone());
    host::spawn_blocking(move || unpack(&zip, &offer, &target)).await.map_err(|e| e.to_string())??;
    Ok(path)
}

// Checks a downloaded zip and the file in it against the list, writes the file and keeps it only when it is signed.
fn unpack(zip: &[u8], offer: &Offer, target: &Path) -> Result<(), String> {
    if !offer.zip_md5.is_empty() && md5_hex(zip) != offer.zip_md5 {
        return Err(format!("The download of {} {} failed its checksum.", offer.kind.file, offer.version));
    }
    let members = crate::backend::downloads::members::read_named_member(zip.to_vec(), offer.kind.file, MAX_DLL_BYTES);
    let dll = members?;
    if md5_hex(&dll) != offer.md5 {
        return Err(format!("{} {} failed its checksum.", offer.kind.file, offer.version));
    }
    write_atomic(target, &dll)?;
    if !signed_by(target, offer.kind.signer) {
        let _ = std::fs::remove_file(target);
        return Err(format!("{} {} is not signed by {}.", offer.kind.file, offer.version, offer.kind.signer));
    }
    Ok(())
}

// ------------ Swapping ------------
// Swapping every copy of one kind in a game, putting the game's own back, and checking the swaps again later.

// Puts the given version over every copy of the kind, keeping the game's own copy of a file not yet swapped.
fn swap_in(home: &Path, game_id: &str, dir: &Path, kind: &Kind, offer: &Offer, file: &Path) -> Result<(), String> {
    let mut record = read_record(home);
    let found: Vec<Found> = scan(dir).into_iter().filter(|found| found.kind.key == kind.key).collect();
    if found.is_empty() {
        return Err(format!("{} is no longer in the game folder.", kind.file));
    }
    let swaps = record.entry(game_id.to_string()).or_default();
    for found in &found {
        let path = dir.join(&found.rel);
        let original = match swaps.get(&found.rel) {
            Some(swap) => swap.original.clone(),
            None => {
                let backup = backup_path(home, game_id, &found.rel);
                place(&path, &backup)?;
                md5_of(&backup).ok_or_else(|| format!("{} could not be read.", backup.display()))?
            }
        };
        place(file, &path)?;
        let (md5, version) = (offer.md5.clone(), offer.version.clone());
        swaps.insert(found.rel.clone(), Swap { kind: kind.key.to_string(), md5, version, original });
        log::info!("upscalers: {game_id} {} is now {}", found.rel, offer.version);
    }
    write_record(home, &mut record)
}

// Puts the game's own copy back over every swapped file of the kind and forgets those swaps.
fn restore(home: &Path, game_id: &str, dir: &Path, kind: &Kind) -> Result<(), String> {
    let mut record = read_record(home);
    let Some(swaps) = record.get_mut(game_id) else {
        return Ok(());
    };
    let ours = swaps.iter().filter(|(_, swap)| swap.kind == kind.key);
    let rels: Vec<String> = ours.map(|(rel, _)| rel.clone()).collect();
    for rel in rels {
        let backup = backup_path(home, game_id, &rel);
        if backup.exists() {
            place(&backup, &dir.join(&rel))?;
            let _ = std::fs::remove_file(&backup);
        }
        swaps.remove(&rel);
        log::info!("upscalers: {game_id} {rel} is the game's own again");
    }
    write_record(home, &mut record)
}

// Puts the game's own copy back over each swapped file still in place, keeping the swaps to return later.
fn put_back_in(home: &Path, game_id: &str, dir: &Path) {
    let record = read_record(home);
    for (rel, swap) in record.get(game_id).into_iter().flatten() {
        let (path, backup) = (dir.join(rel), backup_path(home, game_id, rel));
        if md5_of(&path).as_deref() != Some(swap.md5.as_str()) || !backup.exists() {
            continue;
        }
        if let Err(e) = place(&backup, &path) {
            log::warn!("upscalers: {game_id} {rel} could not be put back before the job: {e}");
        }
    }
}

// What checking one swapped file again found.
#[derive(Debug, PartialEq)]
enum Check {
    InPlace,
    Gone,
    GameNewer,
    Return { original: Option<String> },
}

// Checks one swapped file: still swapped, gone, replaced by a newer version of the game's, or due to return.
fn check(swap: &Swap, md5: Option<&str>, version: Option<&str>) -> Check {
    let Some(md5) = md5 else {
        return Check::Gone;
    };
    if md5 == swap.md5 {
        return Check::InPlace;
    }
    if md5 == swap.original {
        return Check::Return { original: None };
    }
    if version.is_some_and(|version| fs_util::is_version_newer(version, &swap.version)) {
        return Check::GameNewer;
    }
    Check::Return { original: Some(md5.to_string()) }
}

// Checks every swap of the game again, returning the swapped version, or letting a newer one the game brought stay.
fn reapply_in(home: &Path, game_id: &str, dir: &Path, files: &BTreeMap<String, PathBuf>) -> Record {
    let mut record = read_record(home);
    let Some(swaps) = record.get_mut(game_id) else {
        return record;
    };
    let present = dir.is_absolute() && dir.is_dir();
    swaps.retain(|rel, swap| {
        let (path, backup) = (dir.join(rel), backup_path(home, game_id, rel));
        let md5 = match present && path.is_file() {
            true => match md5_of(&path) {
                Some(md5) => Some(md5),
                None => return true,
            },
            false => None,
        };
        let found = check(swap, md5.as_deref(), md5.as_ref().and_then(|_| file_version(&path)).as_deref());
        match found {
            Check::InPlace => true,
            Check::Gone | Check::GameNewer => {
                log::info!("upscalers: {game_id} {rel} is the game's own now ({found:?})");
                let _ = std::fs::remove_file(&backup);
                false
            }
            Check::Return { original } => {
                let Some(file) = files.get(&swap.md5) else {
                    log::warn!("upscalers: {game_id} {rel} can't return: {} {} isn't kept", swap.kind, swap.version);
                    return true;
                };
                if let Some(original) = original {
                    if let Err(e) = place(&path, &backup) {
                        log::warn!("upscalers: {game_id} {rel}'s new copy could not be kept: {e}");
                        return true;
                    }
                    swap.original = original;
                }
                if let Err(e) = place(file, &path) {
                    log::warn!("upscalers: {game_id} {rel} could not be swapped again: {e}");
                }
                true
            }
        }
    });
    record
}

// Returns the game's folder from its config, or nothing when it has none.
fn game_dir(app: &App, game_id: &str) -> Option<PathBuf> {
    let path = app.backend().config.get(&format!("games.{game_id}.gamePath"));
    path.as_str().filter(|path| !path.is_empty()).map(PathBuf::from)
}

// Puts the game's own files back before a job touches the game, unless it runs.
pub(crate) async fn put_back(app: &App, game_id: &str) {
    let home = home_of(app);
    if !home.join("swaps.json").exists() || app.backend().game.is_game_running_id(game_id) {
        return;
    }
    let Some(dir) = game_dir(app, game_id) else {
        return;
    };
    let _work = WORK.lock().await;
    let game_id = game_id.to_string();
    let _ = host::spawn_blocking(move || put_back_in(&home, &game_id, &dir)).await;
}

// Returns the game's swaps after a job or before a launch, fetching any version no longer kept, unless it runs.
pub(crate) async fn reapply(app: &App, game_id: &str) {
    let home = home_of(app);
    let Some(swaps) = read_record(&home).remove(game_id) else {
        return;
    };
    if app.backend().game.is_game_running_id(game_id) {
        return;
    }
    let _work = WORK.lock().await;
    let mut files = BTreeMap::new();
    let mut list = None;
    for swap in swaps.values() {
        let Some(kind) = kind_of(&swap.kind) else {
            continue;
        };
        let path = library_path(&home, &swap.md5, kind);
        if path.exists() || files.contains_key(&swap.md5) {
            files.insert(swap.md5.clone(), path);
            continue;
        }
        if list.is_none() {
            list = Some(load_list(&home, false).await.map(|list| offers(&list)).unwrap_or_default());
        }
        let offer = list.iter().flatten().find(|offer| offer.md5 == swap.md5 && offer.kind.key == kind.key);
        match offer {
            Some(offer) => match library_file(&home, offer).await {
                Ok(path) => {
                    files.insert(swap.md5.clone(), path);
                }
                Err(e) => log::warn!("upscalers: {} {} could not be fetched again: {e}", swap.kind, swap.version),
            },
            None => log::warn!("upscalers: {} {} is no longer on the list", swap.kind, swap.version),
        }
    }
    let dir = game_dir(app, game_id).unwrap_or_default();
    let game_id = game_id.to_string();
    let written = host::spawn_blocking(move || {
        let mut record = reapply_in(&home, &game_id, &dir, &files);
        if record.get(&game_id).is_none_or(BTreeMap::is_empty) {
            let _ = std::fs::remove_dir_all(home.join("backups").join(&game_id));
        }
        write_record(&home, &mut record)
    });
    if let Ok(Err(e)) = written.await {
        log::warn!("upscalers: the swap record could not be saved: {e}");
    }
}

// ------------ What The Page Shows ------------
// One row per kind in the game: its version, the game's own version when swapped, and the versions on offer.

#[derive(Clone, Debug, Default, PartialEq)]
pub struct UpscalerVersion {
    pub value: String,
    pub label: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct UpscalerFile {
    pub kind: String,
    pub version: Option<String>,
    pub original: Option<String>,
    pub picked: String,
    pub versions: Vec<UpscalerVersion>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Upscalers {
    pub files: Vec<UpscalerFile>,
    pub list_failed: bool,
}

// Builds the page's answer from the game's files, the swap record and the offered versions.
fn summary(home: &Path, game_id: &str, dir: &Path, found: &[Found], offered: Option<&[Offer]>) -> Upscalers {
    let record = read_record(home);
    let swaps = record.get(game_id);
    let mut rows = Vec::new();
    for kind in &KINDS {
        let rels: Vec<&Found> = found.iter().filter(|found| found.kind.key == kind.key).collect();
        let Some(first) = rels.first() else {
            continue;
        };
        let swap = swaps.and_then(|swaps| swaps.get(&first.rel));
        let version = match swap {
            Some(swap) => Some(swap.version.clone()),
            None => file_version(&dir.join(&first.rel)),
        };
        let original = swap.and_then(|_| file_version(&backup_path(home, game_id, &first.rel)));
        let versions = offered
            .unwrap_or(&[])
            .iter()
            .filter(|offer| offer.kind.key == kind.key)
            .map(|offer| UpscalerVersion { value: offer.md5.clone(), label: offer.label.clone() })
            .collect();
        rows.push(UpscalerFile {
            kind: kind.key.to_string(),
            version,
            original,
            picked: swap.map_or(ORIGINAL, |swap| swap.md5.as_str()).to_string(),
            versions,
        });
    }
    Upscalers { files: rows, list_failed: offered.is_none() }
}

// Returns the page's answer for the game, with no rows when it isn't installed.
async fn answer(app: &App, game_id: &str, fresh: bool) -> Result<Upscalers, String> {
    let home = home_of(app);
    let Some(dir) = game_dir(app, game_id).filter(|dir| dir.is_dir()) else {
        return Ok(Upscalers::default());
    };
    let probe = dir.clone();
    let found = host::spawn_blocking(move || scan(&probe)).await.unwrap_or_default();
    let offered = match found.is_empty() {
        false => load_list(&home, fresh).await.map(|list| offers(&list)),
        true => Some(Vec::new()),
    };
    let game_id = game_id.to_string();
    let built = host::spawn_blocking(move || summary(&home, &game_id, &dir, &found, offered.as_deref())).await;
    built.map_err(|e| e.to_string())
}

// Handles the page's read of a game's upscaler files, fetching the version list again when asked.
pub(crate) async fn get_upscalers(app: &App, game_id: String, fresh: bool) -> Result<Upscalers, String> {
    if !game_profiles::is_known_game_id(&game_id) {
        return Err("unknown game id".to_string());
    }
    answer(app, &game_id, fresh).await
}

// Handles a pick for one kind: the game's own, or a version from the list, refusing while the game runs or is busy.
pub(crate) async fn set_upscaler(app: &App, game_id: String, kind: String, pick: String) -> Result<Upscalers, String> {
    if !game_profiles::is_known_game_id(&game_id) {
        return Err("unknown game id".to_string());
    }
    let game_id = game_id.as_str();
    let (Some(kind), false) = (kind_of(&kind), pick.is_empty()) else {
        return Err("no upscaler or version given".to_string());
    };
    let pick = pick.as_str();
    let profile = game_profiles::profile(game_id);
    if let Some(refusal) = file_ops::refuse_if_running(app, profile).await {
        return Err(refusal["error"].as_str().unwrap_or_default().to_string());
    }
    if app.backend().engine.queue.has_job_for(game_id) {
        let name = game_profiles::display_name(profile);
        return Err(format!("Wait for {name}'s download or repair to finish first."));
    }
    let Some(dir) = game_dir(app, game_id).filter(|dir| dir.is_dir()) else {
        return Err("The game folder couldn't be found.".to_string());
    };
    let home = home_of(app);
    let _work = WORK.lock().await;
    let done = if pick == ORIGINAL {
        let (home, game_id) = (home.clone(), game_id.to_string());
        host::spawn_blocking(move || restore(&home, &game_id, &dir, kind)).await.map_err(|e| e.to_string())?
    } else {
        let list = load_list(&home, false).await.map(|list| offers(&list)).unwrap_or_default();
        let Some(offer) = list.into_iter().find(|offer| offer.kind.key == kind.key && offer.md5 == pick) else {
            return Err("That version is no longer on the list.".to_string());
        };
        match library_file(&home, &offer).await {
            Ok(file) => {
                let (home, game_id) = (home.clone(), game_id.to_string());
                host::spawn_blocking(move || swap_in(&home, &game_id, &dir, kind, &offer, &file))
                    .await
                    .map_err(|e| e.to_string())?
            }
            Err(e) => Err(e),
        }
    };
    drop(_work);
    if let Err(e) = done {
        log::warn!("upscalers: {game_id} {} could not be swapped: {e}", kind.key);
        return Err(e);
    }
    answer(app, game_id, false).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::system::fs_util::TempDir;
    use serde_json::json;

    // ------------ Upscaler Swap Tests ------------
    // Reading the list, finding files in a game, swapping and restoring with backups, and checking swaps again.

    fn swap(md5: &str, version: &str, original: &str) -> Swap {
        Swap { kind: "dlss".into(), md5: md5.into(), version: version.into(), original: original.into() }
    }

    fn entry(version: &str, md5: &str, url: &str) -> Value {
        json!({
            "version": version,
            "md5_hash": md5,
            "zip_md5_hash": "",
            "download_url": url,
            "is_signature_valid": true,
            "additional_label": "",
        })
    }

    const HOST: &str = "https://dlss-swapper-downloads.beeradmoore.com/dlss/x.zip";

    #[test]
    fn the_list_offers_signed_versions_on_the_download_host_newest_first() {
        let (a, b, c) = ("a".repeat(32), "b".repeat(32), "c".repeat(32));
        let mut unsigned = entry("9.0.0.0", &c, HOST);
        unsigned["is_signature_valid"] = json!(false);
        let list = json!({
            "dlss": [
                entry("3.5.0.0", &a, HOST),
                entry("3.10.1.0", &b, HOST),
                entry("4.0.0.0", &c, "https://example.com/x.zip"),
                unsigned,
            ],
            "xess": [entry("1.3.0.0", &a, "http://dlss-swapper-downloads.beeradmoore.com/x.zip")],
        });
        let offered = offers(&list);
        let versions: Vec<&str> = offered.iter().map(|offer| offer.version.as_str()).collect();
        assert_eq!(versions, ["3.10.1.0", "3.5.0.0"]);
        assert!(offered.iter().all(|offer| offer.kind.key == "dlss"));
    }

    #[test]
    fn files_are_found_by_name_in_any_folder_and_case() {
        let temp = TempDir::new("upscalers-scan");
        let deep = temp.0.join("Engine").join("Plugins");
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::write(deep.join("NVNGX_DLSS.dll"), b"x").unwrap();
        std::fs::write(temp.0.join("libxess.dll"), b"x").unwrap();
        std::fs::write(temp.0.join("other.dll"), b"x").unwrap();
        let found: Vec<(&str, String)> = scan(&temp.0).into_iter().map(|found| (found.kind.key, found.rel)).collect();
        assert_eq!(found, [("dlss", "Engine/Plugins/NVNGX_DLSS.dll".to_string()), ("xess", "libxess.dll".to_string())]);
    }

    #[test]
    fn a_swap_keeps_the_games_copy_and_a_restore_puts_it_back() {
        let temp = TempDir::new("upscalers-swap");
        let (home, game) = (temp.0.join("home"), temp.0.join("game"));
        std::fs::create_dir_all(&game).unwrap();
        std::fs::write(game.join("nvngx_dlss.dll"), b"game's own").unwrap();
        let file = temp.0.join("new.dll");
        std::fs::write(&file, b"swapped in").unwrap();
        let kind = kind_of("dlss").unwrap();
        let offer = Offer {
            kind,
            version: "3.7.0.0".into(),
            label: "3.7.0.0".into(),
            md5: md5_hex(b"swapped in"),
            zip_md5: String::new(),
            url: HOST.into(),
        };
        swap_in(&home, "wuwa", &game, kind, &offer, &file).unwrap();
        assert_eq!(std::fs::read(game.join("nvngx_dlss.dll")).unwrap(), b"swapped in");
        let kept = read_record(&home)["wuwa"]["nvngx_dlss.dll"].clone();
        assert_eq!(kept, swap(&md5_hex(b"swapped in"), "3.7.0.0", &md5_hex(b"game's own")));

        put_back_in(&home, "wuwa", &game);
        assert_eq!(std::fs::read(game.join("nvngx_dlss.dll")).unwrap(), b"game's own");
        let files = BTreeMap::from([(md5_hex(b"swapped in"), file.clone())]);
        let record = reapply_in(&home, "wuwa", &game, &files);
        assert!(record["wuwa"].contains_key("nvngx_dlss.dll"));
        assert_eq!(std::fs::read(game.join("nvngx_dlss.dll")).unwrap(), b"swapped in");

        restore(&home, "wuwa", &game, kind).unwrap();
        assert_eq!(std::fs::read(game.join("nvngx_dlss.dll")).unwrap(), b"game's own");
        assert!(read_record(&home).is_empty());
        assert!(!backup_path(&home, "wuwa", "nvngx_dlss.dll").exists());
    }

    #[test]
    fn a_swapped_file_the_game_replaced_returns_unless_the_games_is_newer() {
        let kept = swap("s", "3.7.0.0", "o");
        assert_eq!(check(&kept, Some("s"), None), Check::InPlace);
        assert_eq!(check(&kept, None, None), Check::Gone);
        assert_eq!(check(&kept, Some("o"), Some("3.5.0.0")), Check::Return { original: None });
        assert_eq!(check(&kept, Some("n"), Some("3.6.0.0")), Check::Return { original: Some("n".into()) });
        assert_eq!(check(&kept, Some("n"), Some("3.8.0.0")), Check::GameNewer);
    }

    #[test]
    fn a_zip_must_match_the_lists_checksums() {
        let temp = TempDir::new("upscalers-unpack");
        let kind = kind_of("dlss").unwrap();
        let offer = Offer {
            kind,
            version: "1.0.0.0".into(),
            label: "1.0.0.0".into(),
            md5: md5_hex(b"other"),
            zip_md5: md5_hex(b"not a zip"),
            url: HOST.into(),
        };
        let target = temp.0.join("nvngx_dlss.dll");
        assert!(unpack(b"zip bytes", &offer, &target).unwrap_err().contains("download"));
        assert!(!target.exists());
    }
}
