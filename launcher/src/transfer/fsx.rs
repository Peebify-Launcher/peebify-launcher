// ------------ File System Helpers ------------
// Error classification, atomic replaces, readying locked, read-only or internet-marked files, safe manifest paths,
// positional reads and writes, and MD5/CRC32/CRC64 hashing.

use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use md5::{Digest, Md5};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureKind {
    Network,
    DiskFull,
    Validation,
    Cancelled,
    Locked,
    AccessDenied,
    DeviceGone,
    FileTooLarge,
    ShareLost,
    Unsupported,
    Gone,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferError {
    pub kind: FailureKind,
    pub status: Option<u16>,
    pub os_code: Option<i32>,
    pub message: String,
}

impl TransferError {
    // Creates an error of the given kind with no HTTP status or Windows error code.
    pub fn new(kind: FailureKind, message: impl Into<String>) -> Self {
        Self { kind, status: None, os_code: None, message: message.into() }
    }

    // Creates the error for a job the user cancelled, worded by the code that stopped it.
    pub fn cancelled(message: &str) -> Self {
        Self::new(FailureKind::Cancelled, message)
    }

    // Creates the error for a request or body that failed on the way, a stall or a connection cut short.
    pub fn network(message: impl Into<String>) -> Self {
        Self::new(FailureKind::Network, message)
    }

    // Creates the error for a server that answered with an HTTP status other than the one asked for.
    pub fn http(status: u16, message: impl Into<String>) -> Self {
        Self { status: Some(status), ..Self::new(FailureKind::Other, message) }
    }

    // Creates the error for a failed file operation, with its context and the kind its error code means.
    pub fn io(context: &str, e: &std::io::Error) -> Self {
        Self::io_worded(fmt_io(context, e), e)
    }

    // Creates the error for a failed file operation the caller worded, with the kind its error code means.
    pub fn io_worded(message: impl Into<String>, e: &std::io::Error) -> Self {
        Self { os_code: e.raw_os_error(), ..Self::new(io_kind(e), message) }
    }

    // Creates the error for a replace that failed, calling an in-use or denied file locked.
    pub fn replace(context: &str, e: &std::io::Error) -> Self {
        let error = Self::io(context, e);
        match error.os_code {
            Some(5 | 32 | 33) => Self { kind: FailureKind::Locked, ..error },
            _ => error,
        }
    }

    // Returns the error an IO error carries inside, or sorts a plain one by its code and otherwise as the given kind.
    pub fn from_io(e: &std::io::Error, plain: FailureKind) -> Self {
        if let Some(inner) = e.get_ref().and_then(|inner| inner.downcast_ref::<Self>()) {
            return inner.clone();
        }
        let error = Self::io_worded(e.to_string(), e);
        match error.kind {
            FailureKind::Other => Self { kind: plain, ..error },
            _ => error,
        }
    }

    // Wraps the error in an IO error that carries it, for code that reads through std::io.
    pub fn into_io(self) -> std::io::Error {
        std::io::Error::other(self)
    }

    // Rewords the message, keeping the kind, status and error code.
    pub fn reworded(self, wording: impl FnOnce(&str) -> String) -> Self {
        Self { message: wording(&self.message), ..self }
    }

    // Returns the 4xx status of a refusal that retrying will not fix, leaving out timeouts and rate limits.
    pub fn permanent_status(&self) -> Option<u16> {
        self.status.filter(|code| crate::net::is_permanent_client_status(*code))
    }

    // Adds the FAT size limit hint to a disk full error when that limit is the real cause.
    pub fn explain_disk_full(self, path: &Path, file_size: u64) -> Self {
        if self.kind != FailureKind::DiskFull {
            return self;
        }
        match fat_limit_message(path, file_size) {
            Some(hint) => self.reworded(|message| format!("{hint} ({message})")),
            None => self,
        }
    }
}

impl std::fmt::Display for TransferError {
    // Shows the message the user reads.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for TransferError {}

impl From<TransferError> for String {
    // Keeps only the message, for callers that still pass errors on as text.
    fn from(error: TransferError) -> Self {
        error.message
    }
}

impl From<String> for TransferError {
    // Takes a plain message as an unsorted failure, never reading a kind out of its wording.
    fn from(message: String) -> Self {
        Self::new(FailureKind::Other, message)
    }
}

impl From<&str> for TransferError {
    // Takes a plain message as an unsorted failure, never reading a kind out of its wording.
    fn from(message: &str) -> Self {
        Self::new(FailureKind::Other, message)
    }
}

// Sorts an IO error by its Windows error code, or by its kind where Windows gives none.
fn io_kind(e: &std::io::Error) -> FailureKind {
    match e.raw_os_error() {
        Some(112 | 39) => FailureKind::DiskFull,
        Some(21 | 55 | 483 | 1167) => FailureKind::DeviceGone,
        Some(223) => FailureKind::FileTooLarge,
        Some(5) => FailureKind::AccessDenied,
        Some(59 | 64) => FailureKind::ShareLost,
        _ => match e.kind() {
            std::io::ErrorKind::PermissionDenied => FailureKind::AccessDenied,
            std::io::ErrorKind::StorageFull => FailureKind::DiskFull,
            _ => FailureKind::Other,
        },
    }
}

pub const SHARE_LOST_ATTEMPTS: u32 = 3;

const CANCEL_PHRASES: [&str; 6] =
    ["aborted by user", "cancelled by", "cancelled while", "repair aborted", "clean-up aborted", "download aborted"];

// Sorts an error that reaches Peebify only as text, from code with no typed error, by its error code and wording.
pub fn classify_text(message: &str) -> FailureKind {
    let msg = message.to_lowercase();
    let has = |needles: &[&str]| needles.iter().any(|n| msg.contains(n));

    let code = os_error_code(&msg);
    if matches!(code, Some(112) | Some(39)) || has(&["there is not enough space"]) {
        return FailureKind::DiskFull;
    }
    if matches!(code, Some(21) | Some(55) | Some(483) | Some(1167)) {
        return FailureKind::DeviceGone;
    }
    if code == Some(223) {
        return FailureKind::FileTooLarge;
    }
    if msg.contains("could not replace") && has(&["[os:32]", "[os:33]", "[os:5]"]) {
        return FailureKind::Locked;
    }
    if has(&["[os:5]", "(os error 5)", "access is denied"]) {
        return FailureKind::AccessDenied;
    }
    if is_cancel_message(&msg) {
        return FailureKind::Cancelled;
    }
    if has(&["validation failed", "failed verification"]) {
        return FailureKind::Validation;
    }
    if has(&[
        "request error",
        "stream error",
        "error sending request",
        "decoding response body",
        "stalled",
        "timed out",
        "timeout",
        "dns error",
        "getaddrinfo",
        "socket hang up",
        "econnreset",
        "connection refused",
        "connection reset",
        "connection closed",
        "connection aborted",
    ]) {
        return FailureKind::Network;
    }
    if matches!(code, Some(59) | Some(64)) {
        return FailureKind::ShareLost;
    }
    FailureKind::Other
}

// Tells whether a lowercased message is one of the cancel messages Peebify writes, ignoring folder names in it.
fn is_cancel_message(msg: &str) -> bool {
    let tail = msg.trim_end_matches(['.', ' ']);
    let ends_in_word = |word: &str| tail.strip_suffix(word).is_some_and(|rest| !rest.ends_with(['\\', '/']));
    ends_in_word("cancelled") || ends_in_word("canceled") || CANCEL_PHRASES.iter().any(|phrase| msg.contains(phrase))
}

// Reads the last Windows error code written into an error message, or nothing when there is none.
pub fn os_error_code(message: &str) -> Option<i32> {
    ["(os error ", "[os:"].iter().find_map(|marker| {
        let start = message.rfind(marker)? + marker.len();
        let digits: String = message[start..].chars().take_while(char::is_ascii_digit).collect();
        digits.parse().ok()
    })
}

// Gives the user message for a missing drive, a file too big for it, or a lost network drive.
pub fn drive_failure_message(kind: FailureKind, dir: &Path, file: &Path, file_size: u64) -> Option<String> {
    match kind {
        FailureKind::DeviceGone => {
            Some(format!("The drive holding {} is no longer available. Reconnect it and try again.", dir.display()))
        }
        FailureKind::FileTooLarge => Some(fat_limit_message(file, file_size).unwrap_or_else(|| {
            format!("{} is too large for the drive it is on. Pick an NTFS or exFAT drive.", file.display())
        })),
        FailureKind::ShareLost => Some(format!(
            "The network drive containing {} stopped responding, check your connection and try again",
            dir.display()
        )),
        _ => None,
    }
}

// Formats an IO error with its context, adding the Windows error code that classify reads back.
pub fn fmt_io(context: &str, e: &std::io::Error) -> String {
    match e.raw_os_error() {
        Some(code) => format!("{context}: {e} [os:{code}]"),
        None => format!("{context}: {e}"),
    }
}

const REPLACE_ATTEMPTS: u32 = 5;
const REPLACE_RETRY_BASE_MS: u64 = 200;
const LOCKED_RETRIES: u32 = 10;
const LOCKED_RETRY: Duration = Duration::from_millis(50);
const ZONE_STREAM: &str = ":Zone.Identifier";

// Moves a temporary file over its destination, retrying briefly and naming a locked file in the error.
pub fn replace_file(tmp_path: &Path, dest: &Path) -> Result<(), TransferError> {
    replace_retrying(tmp_path, dest).map_err(|e| {
        TransferError::replace(
            &format!("Close the game and try replacing {} again. If the file is still locked, check \
                      your security software's recent notifications", dest.display()),
            &e,
        )
    })
}

// Moves a temporary file over its destination like replace_file, for callers that pass errors on as text.
pub fn finalize_replace(tmp_path: &Path, dest: &Path) -> Result<(), String> {
    replace_file(tmp_path, dest).map_err(String::from)
}

// Returns the path with a .tmp suffix added beside it.
pub fn tmp_sibling(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".tmp");
    PathBuf::from(name)
}

// Writes bytes to a file without syncing it, creating its folder and removing the file when the write fails.
pub fn write_unsynced(path: &Path, bytes: &[u8]) -> Result<std::fs::File, String> {
    use std::io::Write;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| fmt_io(&format!("Could not create {}", parent.display()), &e))?;
    }
    let write_error = |e: &std::io::Error| fmt_io(&format!("Could not write {}", path.display()), e);
    let mut file = retry_while_locked(|| std::fs::File::create(path)).map_err(|e| write_error(&e))?;
    match file.write_all(bytes) {
        Ok(()) => Ok(file),
        Err(e) => {
            drop(file);
            let _ = std::fs::remove_file(path);
            Err(write_error(&e))
        }
    }
}

// Writes bytes to a temporary file, syncs it and moves it over the destination, creating its folder.
pub fn write_atomic(dest: &Path, bytes: &[u8]) -> Result<(), String> {
    let tmp = tmp_sibling(dest);
    if let Err(e) = write_unsynced(&tmp, bytes)?.sync_all() {
        let _ = std::fs::remove_file(&tmp);
        return Err(fmt_io(&format!("Could not write {}", tmp.display()), &e));
    }
    replace_retrying(&tmp, dest).map_err(|e| {
        if dest.exists() {
            let _ = std::fs::remove_file(&tmp);
        }
        fmt_io(&format!("Could not save {}", dest.display()), &e)
    })
}

// Renames a temporary file over its destination, retrying a few times while it is locked or denied.
pub fn replace_retrying(tmp_path: &Path, dest: &Path) -> std::io::Result<()> {
    let mut attempt = 0u32;
    loop {
        match try_replace(tmp_path, dest) {
            Ok(()) => return Ok(()),
            Err(e) => {
                attempt += 1;
                let retryable = matches!(e.raw_os_error(), Some(5) | Some(32));
                if attempt >= REPLACE_ATTEMPTS || !retryable {
                    return Err(e);
                }
                log::warn!("Replacing {} is blocked ({e}), retry {attempt}/{REPLACE_ATTEMPTS}", dest.display());
                std::thread::sleep(Duration::from_millis(REPLACE_RETRY_BASE_MS * u64::from(attempt)));
            }
        }
    }
}

// Runs a file operation again while the file is in use, ten times 50 ms apart, or a few slower times while denied.
pub fn retry_while_locked<T>(mut op: impl FnMut() -> std::io::Result<T>) -> std::io::Result<T> {
    let mut attempt = 0u32;
    loop {
        match op() {
            Ok(value) => return Ok(value),
            Err(e) => {
                attempt += 1;
                let Some(delay) = locked_retry_delay(&e, attempt) else {
                    return Err(e);
                };
                if attempt == 1 {
                    log::warn!("A file is locked ({e}), trying again.");
                }
                std::thread::sleep(delay);
            }
        }
    }
}

// Returns how long to wait before retry number attempt of a blocked file operation, or nothing to give up.
fn locked_retry_delay(e: &std::io::Error, attempt: u32) -> Option<Duration> {
    match e.raw_os_error() {
        Some(32) | Some(33) => (attempt <= LOCKED_RETRIES).then_some(LOCKED_RETRY),
        Some(5) => {
            (attempt < REPLACE_ATTEMPTS).then(|| Duration::from_millis(REPLACE_RETRY_BASE_MS * u64::from(attempt)))
        }
        _ => None,
    }
}

// Readies an existing file to be changed: drops the mark Windows puts on files from the internet and its read-only flag.
pub fn ready_for_write(path: &Path) {
    strip_zone_mark(path);
    clear_read_only(path);
}

// Removes the Zone.Identifier stream that marks a file as downloaded from the internet, when it has one.
#[cfg(windows)]
fn strip_zone_mark(path: &Path) {
    let mut stream = path.as_os_str().to_owned();
    stream.push(ZONE_STREAM);
    if std::fs::remove_file(PathBuf::from(stream)).is_ok() {
        log::info!("{} carried the downloaded-from-the-internet mark, which was removed.", path.display());
    }
}

// Does nothing, since only Windows marks files downloaded from the internet.
#[cfg(not(windows))]
fn strip_zone_mark(_path: &Path) {}

// Turns off a file's read-only flag when it is set, telling whether it was turned off.
fn clear_read_only(path: &Path) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return false;
    };
    let mut perms = meta.permissions();
    if !meta.is_file() || !perms.readonly() {
        return false;
    }
    #[allow(clippy::permissions_set_readonly_false)]
    perms.set_readonly(false);
    std::fs::set_permissions(path, perms).is_ok()
}

// Tells whether an IO error means access was denied.
pub fn is_access_denied(e: &std::io::Error) -> bool {
    e.kind() == std::io::ErrorKind::PermissionDenied || e.raw_os_error() == Some(5)
}

// Builds the message for an install folder Peebify cannot write to.
pub fn not_writable_message(dir: &Path) -> String {
    format!(
        "Peebify can't write to {}, choose a folder you can save files to or copy the game to one and select Locate",
        dir.display()
    )
}

pub const FAT_MAX_FILE_BYTES: u64 = u32::MAX as u64;

// Tells whether a file system name is one of the FAT family.
fn is_fat_name(name: &str) -> bool {
    matches!(name.to_ascii_uppercase().as_str(), "FAT" | "FAT12" | "FAT16" | "FAT32")
}

// Returns the file system name of the volume holding a path, or nothing when Windows cannot say.
#[cfg(windows)]
pub fn volume_fs_name(path: &Path) -> Option<String> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{GetVolumeInformationW, GetVolumePathNameW};
    let existing = path.ancestors().find(|p| p.exists())?;
    let wide: Vec<u16> = existing.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    let mut root = [0u16; 1024];
    if unsafe { GetVolumePathNameW(wide.as_ptr(), root.as_mut_ptr(), root.len() as u32) } == 0 {
        return None;
    }
    let mut fs_name = [0u16; 64];
    let ok = unsafe {
        GetVolumeInformationW(
            root.as_ptr(),
            std::ptr::null_mut(),
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            fs_name.as_mut_ptr(),
            fs_name.len() as u32,
        )
    };
    if ok == 0 {
        return None;
    }
    let len = fs_name.iter().position(|&c| c == 0).unwrap_or(fs_name.len());
    Some(String::from_utf16_lossy(&fs_name[..len]))
}

// Returns nothing, since file system names are only read on Windows.
#[cfg(not(windows))]
pub fn volume_fs_name(_path: &Path) -> Option<String> {
    None
}

// Explains that a file over 4 GB cannot go on a FAT drive, or returns nothing when that is not the cause.
pub fn fat_limit_message(path: &Path, file_size: u64) -> Option<String> {
    if file_size <= FAT_MAX_FILE_BYTES {
        return None;
    }
    let name = volume_fs_name(path)?;
    is_fat_name(&name).then(|| {
        format!(
            "This drive is formatted as {name}, which cannot store files larger than 4 GB. Pick an NTFS or exFAT drive."
        )
    })
}

// Writes the whole buffer at an offset in the file without moving its cursor.
#[cfg(windows)]
pub fn write_all_at(file: &std::fs::File, mut buf: &[u8], mut offset: u64) -> std::io::Result<()> {
    use std::os::windows::fs::FileExt;
    while !buf.is_empty() {
        let written = file.seek_write(buf, offset)?;
        if written == 0 {
            return Err(std::io::Error::new(std::io::ErrorKind::WriteZero, "wrote zero bytes"));
        }
        buf = &buf[written..];
        offset += written as u64;
    }
    Ok(())
}

// Fills the buffer from an offset in the file, failing when the file ends early.
#[cfg(windows)]
pub fn read_exact_at(file: &std::fs::File, mut buf: &mut [u8], mut offset: u64) -> std::io::Result<()> {
    use std::os::windows::fs::FileExt;
    while !buf.is_empty() {
        let read = file.seek_read(buf, offset)?;
        if read == 0 {
            return Err(std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "the file ended early"));
        }
        buf = &mut buf[read..];
        offset += read as u64;
    }
    Ok(())
}

// Writes the whole buffer at an offset in the file without moving its cursor.
#[cfg(unix)]
pub fn write_all_at(file: &std::fs::File, buf: &[u8], offset: u64) -> std::io::Result<()> {
    std::os::unix::fs::FileExt::write_all_at(file, buf, offset)
}

// Fills the buffer from an offset in the file, failing when the file ends early.
#[cfg(unix)]
pub fn read_exact_at(file: &std::fs::File, buf: &mut [u8], offset: u64) -> std::io::Result<()> {
    std::os::unix::fs::FileExt::read_exact_at(file, buf, offset)
}

// Renames a file over its destination, clearing a read-only flag on the destination if that blocks it.
fn try_replace(tmp_path: &Path, dest: &Path) -> std::io::Result<()> {
    let first = match std::fs::rename(tmp_path, dest) {
        Ok(()) => return Ok(()),
        Err(e) => e,
    };
    if !clear_read_only(dest) {
        return Err(first);
    }
    std::fs::rename(tmp_path, dest)
}

// Joins a manifest path under the install root, refusing escapes, absolute paths and bad Windows names.
pub fn safe_join(root: &Path, rel: &str) -> Result<PathBuf, String> {
    let normalised = rel.replace('\\', "/");
    let trimmed = normalised.trim_start_matches('/');
    if trimmed.is_empty() {
        return Err("refusing empty path from manifest".to_string());
    }

    let mut out = root.to_path_buf();
    let mut pushed = 0usize;
    for component in Path::new(trimmed).components() {
        match component {
            Component::Normal(part) => {
                let name = part.to_string_lossy();
                if name.contains(':') {
                    return Err(format!("refusing manifest path '{rel}': ':' is not allowed in a name"));
                }
                if let Some(problem) = unsafe_name_problem(&name) {
                    return Err(format!("refusing manifest path '{rel}': {problem}"));
                }
                out.push(part);
                pushed += 1;
            }
            Component::CurDir => {}
            Component::ParentDir => {
                return Err(format!("refusing manifest path '{rel}': contains '..'"));
            }
            Component::RootDir | Component::Prefix(_) => {
                return Err(format!("refusing manifest path '{rel}': not a relative path"));
            }
        }
    }

    if pushed == 0 {
        return Err(format!("refusing manifest path '{rel}': it names no file under the install"));
    }

    Ok(out)
}

const RESERVED_DEVICE_NAMES: [&str; 24] = [
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8", "COM9", "LPT1", "LPT2",
    "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9", "CONIN$", "CONOUT$",
];

// Tells what is wrong with a file name Windows cannot use, or nothing when it is fine.
fn unsafe_name_problem(name: &str) -> Option<&'static str> {
    if name.trim_end_matches(['.', ' ']).is_empty() {
        return Some("a name made only of dots or spaces");
    }
    if name.ends_with(['.', ' ']) {
        return Some("a name ending in a dot or space, which Windows drops");
    }
    if name.chars().any(|c| (c as u32) < 0x20 || matches!(c, '<' | '>' | '"' | '|' | '?' | '*')) {
        return Some("a name with characters Windows does not allow");
    }
    let stem = name.split('.').next().unwrap_or(name).trim_end_matches(' ').to_ascii_uppercase();
    RESERVED_DEVICE_NAMES.contains(&stem.as_str()).then_some("a reserved device name")
}

pub const STREAM_CHUNK_SIZE: usize = 1 << 20;
thread_local! {
    static HASH_BUF: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
}
pub const CANCELLED_MSG: &str = "Operation cancelled by user.";

// Returns the MD5 of the bytes as lowercase hex.
pub fn md5_hex(bytes: &[u8]) -> String {
    let mut hasher = Md5::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

pub const CRC64_PREFIX: &str = "crc64:";
static CRC64_XZ: crc::Crc<u64> = crc::Crc::<u64>::new(&crc::CRC_64_XZ);

pub const CRC32_PREFIX: &str = "crc32:";

pub const MURMUR_PREFIX: &str = "mm3:";

// NetEase's checksum: MurmurHash3 with its two halves joined by XOR into one number. Over two pieces of 2 MiB, it is
// the checksums of all pieces joined the same way.
#[derive(Clone, Default)]
pub struct Murmur {
    whole: MurmurState,
    piece: MurmurState,
    joined: u64,
    len: u64,
}

impl Murmur {
    const PIECE: u64 = 2 << 20;

    // Returns the checksum of the bytes.
    pub fn of(bytes: &[u8]) -> u64 {
        let mut hasher = Self::default();
        hasher.update(bytes);
        hasher.finish()
    }

    // Adds bytes to the running checksum, piece by piece.
    pub fn update(&mut self, mut bytes: &[u8]) {
        while !bytes.is_empty() {
            let room = (Self::PIECE - self.piece.len).min(bytes.len() as u64) as usize;
            let (now, rest) = bytes.split_at(room);
            if (Self::PIECE..2 * Self::PIECE).contains(&self.len) {
                self.whole.update(now);
            }
            self.piece.update(now);
            self.len += now.len() as u64;
            if self.piece.len == Self::PIECE {
                if self.len == Self::PIECE {
                    self.whole = self.piece.clone();
                }
                self.joined ^= std::mem::take(&mut self.piece).finish();
            }
            bytes = rest;
        }
    }

    // Returns the checksum of all bytes added.
    pub fn finish(self) -> u64 {
        match self.len {
            len if len < Self::PIECE => self.piece.finish(),
            len if len <= 2 * Self::PIECE => self.whole.finish(),
            _ if self.piece.len == 0 => self.joined,
            _ => self.joined ^ self.piece.finish(),
        }
    }
}

// MurmurHash3 in its 128-bit form for x64 with seed 0.
#[derive(Clone, Default)]
struct MurmurState {
    halves: (u64, u64),
    held: [u8; 16],
    len: u64,
}

impl MurmurState {
    const FIRST: u64 = 0x87c3_7b91_1142_53d5;
    const SECOND: u64 = 0x4cf5_ad43_2745_937f;

    // Adds bytes to the running checksum, holding back any that do not fill a block yet.
    fn update(&mut self, mut bytes: &[u8]) {
        let filled = (self.len % 16) as usize;
        self.len += bytes.len() as u64;
        if filled > 0 {
            let (first, rest) = bytes.split_at(bytes.len().min(16 - filled));
            self.held[filled..filled + first.len()].copy_from_slice(first);
            if filled + first.len() < 16 {
                return;
            }
            self.block(self.held);
            bytes = rest;
        }
        let (blocks, rest) = bytes.as_chunks::<16>();
        blocks.iter().for_each(|block| self.block(*block));
        self.held[..rest.len()].copy_from_slice(rest);
    }

    // Splits a block into its two numbers and scrambles each.
    fn scrambled(block: [u8; 16]) -> (u64, u64) {
        let whole = u128::from_le_bytes(block);
        let (first, second) = (whole as u64, (whole >> 64) as u64);
        (
            first.wrapping_mul(Self::FIRST).rotate_left(31).wrapping_mul(Self::SECOND),
            second.wrapping_mul(Self::SECOND).rotate_left(33).wrapping_mul(Self::FIRST),
        )
    }

    // Mixes one full block into the two halves.
    fn block(&mut self, block: [u8; 16]) {
        let (first, second) = Self::scrambled(block);
        let (mut a, mut b) = self.halves;
        a = (a ^ first).rotate_left(27).wrapping_add(b).wrapping_mul(5).wrapping_add(0x52dc_e729);
        b = (b ^ second).rotate_left(31).wrapping_add(a).wrapping_mul(5).wrapping_add(0x3849_5ab5);
        self.halves = (a, b);
    }

    // Mixes in the held bytes and the length, and returns the checksum.
    fn finish(mut self) -> u64 {
        self.held[(self.len % 16) as usize..].fill(0);
        let (first, second) = Self::scrambled(self.held);
        let (mut a, mut b) = (self.halves.0 ^ first ^ self.len, self.halves.1 ^ second ^ self.len);
        let last = |mut half: u64| {
            half = (half ^ half >> 33).wrapping_mul(0xff51_afd7_ed55_8ccd);
            half = (half ^ half >> 33).wrapping_mul(0xc4ce_b9fe_1a85_ec53);
            half ^ half >> 33
        };
        a = a.wrapping_add(b);
        b = b.wrapping_add(a);
        (a, b) = (last(a), last(b));
        a = a.wrapping_add(b);
        a ^ b.wrapping_add(a)
    }
}

pub enum ContentHasher {
    Md5(Md5),
    Crc64(crc::Digest<'static, u64>),
    Crc32(crc32fast::Hasher),
    Murmur(Murmur),
}

impl ContentHasher {
    // Picks MD5, CRC64, CRC32 or MurmurHash3 from the prefix of the expected checksum.
    pub fn for_expected(expected: &str) -> Self {
        if expected.starts_with(CRC64_PREFIX) {
            Self::Crc64(CRC64_XZ.digest())
        } else if expected.starts_with(CRC32_PREFIX) {
            Self::Crc32(crc32fast::Hasher::new())
        } else if expected.starts_with(MURMUR_PREFIX) {
            Self::Murmur(Murmur::default())
        } else {
            Self::Md5(Md5::new())
        }
    }

    // Adds bytes to the running checksum.
    pub fn update(&mut self, bytes: &[u8]) {
        match self {
            Self::Md5(hasher) => hasher.update(bytes),
            Self::Crc64(digest) => digest.update(bytes),
            Self::Crc32(hasher) => hasher.update(bytes),
            Self::Murmur(hasher) => hasher.update(bytes),
        }
    }

    // Returns the checksum in the same form as the expected value, with its prefix unless it is an MD5.
    pub fn finish(self) -> String {
        match self {
            Self::Md5(hasher) => hex::encode(hasher.finalize()),
            Self::Crc64(digest) => format!("{CRC64_PREFIX}{}", digest.finalize()),
            Self::Crc32(hasher) => format!("{CRC32_PREFIX}{}", hasher.finalize()),
            Self::Murmur(hasher) => format!("{MURMUR_PREFIX}{}", hasher.finish()),
        }
    }
}

// Tells whether two checksums match, ignoring letter case.
pub fn checksum_matches(expected: &str, got: &str) -> bool {
    got.eq_ignore_ascii_case(expected)
}

// Returns the MD5 of a file, reporting progress and stopping when asked to cancel.
pub fn md5_file(
    path: &Path,
    should_cancel: &mut dyn FnMut() -> bool,
    on_progress: &mut dyn FnMut(u64),
) -> Result<String, String> {
    checksum_file(path, "", should_cancel, on_progress).map_err(String::from)
}

// Returns a file checksum of the kind the expected value names, reporting progress and stopping on cancel.
pub fn checksum_file(
    path: &Path,
    expected: &str,
    should_cancel: &mut dyn FnMut() -> bool,
    on_progress: &mut dyn FnMut(u64),
) -> Result<String, TransferError> {
    let unreadable = |e: &std::io::Error| TransferError::io(&format!("Could not read {}", path.display()), e);
    let mut file = std::fs::File::open(path).map_err(|e| unreadable(&e))?;
    let mut hasher = ContentHasher::for_expected(expected);
    let mut hash_with = |buf: &mut [u8]| -> Result<(), TransferError> {
        loop {
            if should_cancel() {
                return Err(TransferError::cancelled(CANCELLED_MSG));
            }
            let read = file.read(buf).map_err(|e| unreadable(&e))?;
            if read == 0 {
                return Ok(());
            }
            hasher.update(&buf[..read]);
            on_progress(read as u64);
        }
    };
    with_hash_buf(|buf| hash_with(buf))?;
    Ok(hasher.finish())
}

// Lends the thread's reusable 1 MiB hashing buffer, or a fresh one when it is already in use.
pub fn with_hash_buf<T>(f: impl FnOnce(&mut [u8]) -> T) -> T {
    HASH_BUF.with(|cell| match cell.try_borrow_mut() {
        Ok(mut buf) => {
            if buf.len() < STREAM_CHUNK_SIZE {
                buf.resize(STREAM_CHUNK_SIZE, 0);
            }
            f(&mut buf)
        }
        Err(_) => f(&mut vec![0u8; STREAM_CHUNK_SIZE]),
    })
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use super::*;

    // ------------ File System Helpers Tests ------------

    pub(crate) fn scratch(tag: &str) -> PathBuf {
        crate::testing::scratch_dir(tag)
    }

    #[test]
    fn only_fat_family_names_hit_the_four_gigabyte_cap() {
        assert!(is_fat_name("FAT32"));
        assert!(is_fat_name("fat"));
        assert!(is_fat_name("FAT16"));
        assert!(!is_fat_name("exFAT"));
        assert!(!is_fat_name("NTFS"));
        assert!(!is_fat_name("ReFS"));
    }

    #[test]
    fn md5_file_reuses_its_buffer_across_files_and_nested_calls() {
        let dir = scratch("md5");
        let small = dir.join("small.bin");
        let large = dir.join("large.bin");
        let large_bytes: Vec<u8> = (0..STREAM_CHUNK_SIZE * 2 + 7).map(|i| i as u8).collect();
        std::fs::write(&small, b"abc").unwrap();
        std::fs::write(&large, &large_bytes).unwrap();

        let large_md5 = md5_file(&large, &mut || false, &mut |_| {}).unwrap();
        let small_md5 = md5_file(&small, &mut || false, &mut |_| {}).unwrap();
        let mut nested = None;
        let outer = md5_file(&large, &mut || false, &mut |_| {
            if nested.is_none() {
                nested = Some(md5_file(&small, &mut || false, &mut |_| {}).unwrap());
            }
        })
        .unwrap();
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(large_md5, md5_hex(&large_bytes));
        assert_eq!(small_md5, md5_hex(b"abc"));
        assert_eq!(outer, large_md5);
        assert_eq!(nested.as_deref(), Some(small_md5.as_str()));
    }

    #[test]
    fn murmur_matches_known_values_however_the_bytes_arrive() {
        let long: Vec<u8> = (0..=255u8).cycle().take(1280).chain(*b"xyz").collect();
        let whole = 10917165797575880203;
        let known = [(&b""[..], 0), (b"hello", 10432086992150038043), (b"0123456789abcdef", 14709661043444799869)];
        for (bytes, expected) in known {
            assert_eq!(Murmur::of(bytes), expected, "{} byte(s)", bytes.len());
        }
        assert_eq!(Murmur::of(&long), whole);
        for step in [1, 5, 16, 17, 100] {
            let mut hasher = ContentHasher::for_expected("mm3:0");
            long.chunks(step).for_each(|piece| hasher.update(piece));
            assert_eq!(hasher.finish(), format!("mm3:{whole}"), "in pieces of {step}");
        }
    }

    #[test]
    fn a_large_murmur_joins_the_checksums_of_its_pieces() {
        let piece = Murmur::PIECE as usize;
        let bytes: Vec<u8> = (0..3 * piece as u32 + 9).map(|n| (n.wrapping_mul(2_654_435_761) >> 13) as u8).collect();
        let joined = |bytes: &[u8]| bytes.chunks(piece).fold(0, |sum, piece| sum ^ Murmur::of(piece));
        let straight = |bytes: &[u8]| {
            let mut state = MurmurState::default();
            state.update(bytes);
            state.finish()
        };
        for len in [piece - 1, piece, piece + 1, 2 * piece] {
            assert_eq!(Murmur::of(&bytes[..len]), straight(&bytes[..len]), "{len} bytes stay whole");
        }
        for len in [2 * piece + 1, 3 * piece, bytes.len()] {
            assert_eq!(Murmur::of(&bytes[..len]), joined(&bytes[..len]), "{len} bytes come in pieces");
            let mut hasher = Murmur::default();
            bytes[..len].chunks(700_001).for_each(|part| hasher.update(part));
            assert_eq!(hasher.finish(), joined(&bytes[..len]));
        }
    }

    #[test]
    fn positional_reads_return_what_positional_writes_put_down() {
        let dir = scratch("positional");
        let path = dir.join("p.bin");
        let file = std::fs::OpenOptions::new().create(true).truncate(true).read(true).write(true).open(&path).unwrap();
        write_all_at(&file, b"world", 6).unwrap();
        write_all_at(&file, b"hello ", 0).unwrap();
        let mut back = [0u8; 11];
        read_exact_at(&file, &mut back, 0).unwrap();
        let mut past = [0u8; 4];
        let short = read_exact_at(&file, &mut past, 9);
        drop(file);
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(&back, b"hello world");
        assert!(short.is_err());
    }

    #[test]
    fn os_codes_are_read_from_both_spellings() {
        assert_eq!(os_error_code("write error: gone (os error 1167)"), Some(1167));
        assert_eq!(os_error_code("could not save x: denied [os:5]"), Some(5));
        assert_eq!(os_error_code("http 503 for https://a/b"), None);
        assert_eq!(os_error_code("(os error x)"), None);
    }

    #[test]
    fn drive_failures_are_classified_by_code() {
        let kind = |code| TransferError::io("Write error", &std::io::Error::from_raw_os_error(code)).kind;
        assert_eq!(kind(1167), FailureKind::DeviceGone);
        assert_eq!(kind(21), FailureKind::DeviceGone);
        assert_eq!(kind(223), FailureKind::FileTooLarge);
        assert_eq!(kind(112), FailureKind::DiskFull);
        assert_eq!(kind(64), FailureKind::ShareLost);
        let lost = std::io::Error::from_raw_os_error(1167);
        let gone = TransferError::io("Write error", &lost);
        assert_eq!((gone.os_code, gone.message), (Some(1167), fmt_io("Write error", &lost)));
        assert_eq!(classify_text("Write error: x (os error 21)"), FailureKind::DeviceGone);
        assert_eq!(classify_text("Stream error: error decoding response body (os error 64)"), FailureKind::Network);
        let dir = Path::new("E:\\g");
        let file = dir.join("a.pak");
        assert!(drive_failure_message(FailureKind::DeviceGone, dir, &file, 1).is_some_and(|m| m.contains("E:\\g")));
        assert!(drive_failure_message(FailureKind::Other, dir, &file, 1).is_none());
    }

    #[test]
    fn a_failed_replace_keeps_the_destination() {
        let dir = scratch("replace");
        let dest = dir.join("store.json");
        std::fs::write(&dest, b"old").unwrap();

        let missing_tmp = finalize_replace(&dir.join("absent.tmp"), &dest);
        let kept = std::fs::read(&dest).unwrap();

        let tmp = dir.join("store.json.tmp");
        std::fs::write(&tmp, b"new").unwrap();
        let mut perms = std::fs::metadata(&dest).unwrap().permissions();
        perms.set_readonly(true);
        std::fs::set_permissions(&dest, perms).unwrap();
        let replaced = finalize_replace(&tmp, &dest);
        let after = std::fs::read(&dest).unwrap();
        let tmp_left = tmp.exists();
        let _ = std::fs::remove_dir_all(&dir);

        assert!(missing_tmp.is_err());
        assert_eq!(kept, b"old");
        assert!(replaced.is_ok());
        assert_eq!(after, b"new");
        assert!(!tmp_left);
    }

    #[cfg(windows)]
    #[test]
    fn a_readied_file_loses_its_internet_mark_and_read_only_flag() {
        let dir = scratch("ready");
        let file = dir.join("Game.exe");
        let mark = dir.join("Game.exe:Zone.Identifier");
        std::fs::write(&file, b"exe").unwrap();
        std::fs::write(&mark, b"[ZoneTransfer]\r\nZoneId=3\r\n").unwrap();
        let mut perms = std::fs::metadata(&file).unwrap().permissions();
        perms.set_readonly(true);
        std::fs::set_permissions(&file, perms).unwrap();
        let marked = mark.exists();
        ready_for_write(&file);
        let still_marked = mark.exists();
        let read_only = std::fs::metadata(&file).unwrap().permissions().readonly();
        let body = std::fs::read(&file).unwrap();
        ready_for_write(&dir.join("missing.bin"));
        let _ = std::fs::remove_dir_all(&dir);

        assert!(marked);
        assert!(!still_marked);
        assert!(!read_only);
        assert_eq!(body, b"exe");
    }

    #[test]
    fn a_locked_file_is_tried_ten_more_times_and_a_missing_one_never() {
        let locked = std::io::Error::from_raw_os_error(32);
        assert_eq!(locked_retry_delay(&locked, 1), Some(LOCKED_RETRY));
        assert_eq!(locked_retry_delay(&std::io::Error::from_raw_os_error(33), 10), Some(LOCKED_RETRY));
        assert_eq!(locked_retry_delay(&locked, 11), None);
        assert!(locked_retry_delay(&std::io::Error::from_raw_os_error(5), 4).is_some());
        assert_eq!(locked_retry_delay(&std::io::Error::from_raw_os_error(5), 5), None);
        assert_eq!(locked_retry_delay(&std::io::Error::from_raw_os_error(2), 1), None);
        let mut calls = 0;
        let out = retry_while_locked(|| {
            calls += 1;
            if calls < 3 {
                Err(std::io::Error::from_raw_os_error(32))
            } else {
                Ok(calls)
            }
        });
        assert_eq!(out.unwrap(), 3);
    }

    #[cfg(windows)]
    #[test]
    fn atomic_write_waits_for_a_briefly_locked_temporary_file() {
        use std::os::windows::fs::OpenOptionsExt;

        let dir = scratch("atomic-locked");
        let dest = dir.join("update-attempt.json");
        let tmp = tmp_sibling(&dest);
        let lock = std::fs::File::options().write(true).create_new(true).share_mode(0).open(&tmp).unwrap();
        let release = std::thread::spawn(move || {
            std::thread::sleep(LOCKED_RETRY);
            drop(lock);
        });
        let result = write_atomic(&dest, b"new");
        release.join().unwrap();
        let contents = std::fs::read(&dest);
        let tmp_left = tmp.exists();
        let _ = std::fs::remove_dir_all(&dir);

        result.unwrap();
        assert_eq!(contents.unwrap(), b"new");
        assert!(!tmp_left);
    }

    #[test]
    fn atomic_writes_replace_and_leave_no_tmp() {
        let dir = scratch("atomic");
        let dest = dir.join("nested").join("state.json");

        let first = write_atomic(&dest, b"{\"a\":1}");
        let second = write_atomic(&dest, b"{\"a\":2}");
        let body = std::fs::read_to_string(&dest).unwrap();
        let tmp_left = tmp_sibling(&dest).exists();
        let _ = std::fs::remove_dir_all(&dir);

        assert!(first.is_ok());
        assert!(second.is_ok());
        assert_eq!(body, "{\"a\":2}");
        assert!(!tmp_left);
    }

    #[test]
    fn small_files_and_other_failures_skip_the_fat_hint() {
        let dir = std::env::temp_dir();
        assert_eq!(fat_limit_message(&dir, FAT_MAX_FILE_BYTES), None);
        let other = TransferError::from("Write error: stream error");
        assert_eq!(other.clone().explain_disk_full(&dir, u64::MAX), other);
    }

    #[cfg(windows)]
    #[test]
    fn the_volume_of_an_existing_or_missing_path_is_named() {
        let missing = std::env::temp_dir().join("peebify-missing-volume-probe").join("x.pak");
        let name = volume_fs_name(&missing).unwrap();
        assert!(!name.is_empty());
    }

    #[test]
    fn joined_manifest_paths_use_one_native_separator() {
        let root = Path::new(if cfg!(windows) { r"C:\game" } else { "/game" });
        let joined = safe_join(root, "Client/Content/Paks/pakchunk0.pak").unwrap();

        let rebuilt = joined.parent().unwrap().join(joined.file_name().unwrap());
        assert_eq!(joined, rebuilt);
        assert_eq!(joined.to_string_lossy(), rebuilt.to_string_lossy());

        if cfg!(windows) {
            assert!(
                !joined.to_string_lossy().contains('/'),
                "a joined path kept a foreign separator: {}",
                joined.display()
            );
        }
    }

    #[test]
    fn backslash_and_slash_manifests_agree() {
        let root = Path::new(if cfg!(windows) { r"C:\game" } else { "/game" });
        assert_eq!(safe_join(root, "a/b/c.pak").unwrap(), safe_join(root, r"a\b\c.pak").unwrap());
    }

    #[test]
    fn traversal_and_empty_paths_are_refused() {
        let root = Path::new(if cfg!(windows) { r"C:\game" } else { "/game" });
        assert!(safe_join(root, "../escape.pak").is_err());
        assert!(safe_join(root, "a/../../escape.pak").is_err());
        assert!(safe_join(root, "").is_err());
        assert!(safe_join(root, "/").is_err());
        assert!(safe_join(root, ".").is_err());
        assert!(safe_join(root, "./").is_err());
    }

    #[test]
    fn names_windows_would_rewrite_or_treat_as_devices_are_refused() {
        let root = Path::new(r"C:\game");
        assert!(safe_join(root, "a/.. /escape.pak").is_err());
        assert!(safe_join(root, "a/.../b.pak").is_err());
        assert!(safe_join(root, "a/ ./b.pak").is_err());
        assert!(safe_join(root, "a/NUL").is_err());
        assert!(safe_join(root, "a/con.txt").is_err());
        assert!(safe_join(root, "a/b?.pak").is_err());
        assert!(safe_join(root, "a/b\u{1}.pak").is_err());
        assert!(safe_join(root, "Content/console.pak").is_ok());
        assert!(safe_join(root, "Content/.hidden/nul_table.bin").is_ok());
    }

    #[test]
    fn names_windows_would_trim_are_refused() {
        let root = Path::new(r"C:\game");
        assert!(safe_join(root, "Content/a.pak.").is_err());
        assert!(safe_join(root, "Content/a.pak ").is_err());
        assert!(safe_join(root, "Content./a.pak").is_err());
        assert!(safe_join(root, r"Content \a.pak").is_err());
        assert!(safe_join(root, "Content/ a.pak").is_ok());
        assert!(safe_join(root, "Content/a.b.pak").is_ok());
    }

    #[test]
    fn locked_and_denied_failures_are_told_apart() {
        let os = std::io::Error::from_raw_os_error;
        let locked = TransferError::replace("Could not replace C:\\g\\a.pak. Is the game running?", &os(32));
        assert_eq!(locked.reworded(|e| format!("Finalize error for a.pak: {e}")).kind, FailureKind::Locked);
        assert_eq!(TransferError::replace("Could not replace C:\\g\\a.pak", &os(5)).kind, FailureKind::Locked);
        assert_eq!(TransferError::io("Write error", &os(5)).kind, FailureKind::AccessDenied);
        assert_eq!(TransferError::io("Write error", &os(50)).kind, FailureKind::Other);
        assert_eq!(TransferError::cancelled("Download aborted by user.").kind, FailureKind::Cancelled);
        let av = fmt_io("Could not replace C:\\g\\a.pak", &os(5));
        assert_eq!(classify_text(&av), FailureKind::Locked);
        assert_eq!(classify_text("Write error: Access is denied. (os error 5)"), FailureKind::AccessDenied);
    }

    #[test]
    fn folder_names_never_read_as_a_cancel() {
        let full = fmt_io("Write error for D:\\Aborted\\Game\\a.pak", &std::io::Error::from_raw_os_error(112));
        assert_eq!(classify_text(&full), FailureKind::DiskFull);
        assert_eq!(classify_text("Write error: D:\\Cancelled\\Game\\a.pak (os error 112)"), FailureKind::DiskFull);
        assert_eq!(classify_text("Could not create D:\\Games\\Cancelled"), FailureKind::Other);
        assert_eq!(classify_text("Could not open D:\\Aborted\\Game\\a.pak"), FailureKind::Other);
        assert_eq!(classify_text("Stream error: connection aborted"), FailureKind::Network);
        for cancel in [
            "cancelled",
            "stream error for 'a.zip': cancelled",
            "Operation cancelled by user.",
            "Download was cancelled by the user.",
            "Validation cancelled",
            "Repair aborted",
            "Clean-up aborted",
            "Patching was cancelled",
            "Cancelled while queued.",
        ] {
            assert_eq!(classify_text(cancel), FailureKind::Cancelled, "{cancel}");
        }
    }

    #[test]
    fn words_in_a_path_never_change_a_typed_failure() {
        let path = "D:\\Games\\Cancelled\\HTTP 404\\Download aborted by user.";
        let denied = TransferError::io(&format!("Could not create {path}"), &std::io::Error::from_raw_os_error(5));
        assert_eq!((denied.kind, denied.status), (FailureKind::AccessDenied, None));
        let missing = TransferError::io(&format!("Could not open {path}"), &std::io::Error::from_raw_os_error(3));
        assert_eq!((missing.kind, missing.status), (FailureKind::Other, None));
        let refused = TransferError::from(format!("refusing manifest path '{path}': contains '..'"));
        assert_eq!((refused.kind, refused.status, refused.permanent_status()), (FailureKind::Other, None, None));
        let busy = TransferError::http(503, "HTTP Error: 503 for URL https://cdn/cancelled/HTTP 404/a.pak");
        assert_eq!((busy.kind, busy.status, busy.permanent_status()), (FailureKind::Other, Some(503), None));
        let lost = TransferError::network("Request error: error sending request for url (https://cdn/aborted)");
        assert_eq!(lost.kind, FailureKind::Network);
    }

    #[test]
    fn a_typed_failure_passes_through_std_io_unchanged() {
        let gone = TransferError::http(404, "HTTP Error: 404 for URL https://cdn/a.zip");
        let carried = gone.clone().into_io();
        assert_eq!(format!("read tail: {carried}"), format!("read tail: {gone}"));
        assert_eq!(TransferError::from_io(&carried, FailureKind::Other), gone);
        let plain = std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "the file ended early");
        assert_eq!(TransferError::from_io(&plain, FailureKind::Validation).kind, FailureKind::Validation);
        let full = TransferError::from_io(&std::io::Error::from_raw_os_error(112), FailureKind::Validation);
        assert_eq!((full.kind, full.os_code), (FailureKind::DiskFull, Some(112)));
    }

    #[test]
    fn a_crc64_expectation_hashes_with_crc64_xz_in_decimal() {
        let mut hasher = ContentHasher::for_expected("crc64:0");
        hasher.update(b"1234");
        hasher.update(b"56789");
        assert_eq!(hasher.finish(), "crc64:11051210869376104954");
    }

    #[test]
    fn a_crc32_expectation_hashes_with_the_zip_crc_in_decimal() {
        let mut hasher = ContentHasher::for_expected("crc32:0");
        hasher.update(b"1234");
        hasher.update(b"56789");
        assert_eq!(hasher.finish(), "crc32:3421780262");
        assert_eq!(ContentHasher::for_expected("crc32:7").finish(), "crc32:0");
    }

    #[test]
    fn an_empty_crc64_input_hashes_to_zero() {
        assert_eq!(ContentHasher::for_expected("crc64:0").finish(), "crc64:0");
    }

    #[test]
    fn a_plain_expectation_still_hashes_with_md5() {
        let mut hasher = ContentHasher::for_expected("900150983cd24fb0d6963f7d28e17f72");
        hasher.update(b"abc");
        let got = hasher.finish();
        assert!(checksum_matches("900150983CD24FB0D6963F7D28E17F72", &got));
    }

    #[test]
    fn checksum_file_follows_the_expected_algorithm() {
        let dir = scratch("checksum");
        let path = dir.join("digits.bin");
        std::fs::write(&path, b"123456789").unwrap();
        let crc = checksum_file(&path, "crc64:1", &mut || false, &mut |_| {}).unwrap();
        let md5 = checksum_file(&path, "", &mut || false, &mut |_| {}).unwrap();
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(crc, "crc64:11051210869376104954");
        assert_eq!(md5, "25f9e794323b453885f5181f1b624d0b");
    }
}
