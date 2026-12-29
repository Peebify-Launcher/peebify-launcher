// ------------ Remote Config ------------
// Everything the launcher asks of Peebify's server, only while Peebify online content is on: the remote config, the
// signed game endpoint list, and the anonymous usage check-in.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use parking_lot::{Mutex, RwLock};
use serde_json::{json, Map, Value};

use crate::backend::system::config::LauncherConfig;
use crate::backend::system::host::{self, App};
use crate::backend::system::{fs_util, http, updater};

// ------------ API Config ------------
// Fetches the launcher's remote config from peebify.net, which names the news and slogan endpoints per game.
// A copy on disk lasts an hour, is refreshed only while online content is on, and is used when offline.

const CACHE_FILE_NAME: &str = "api-config-cache.json";
const CACHE_DURATION_MS: i64 = 1000 * 60 * 60;
const REFRESH_POLL: std::time::Duration = std::time::Duration::from_secs(5 * 60);
static CONTENT_ON: tokio::sync::Notify = tokio::sync::Notify::const_new();

pub const DEFAULT_API_CONFIG_URL: &str = "https://peebify.net/launcher/api.json";

// Returns the remote config address.
pub fn api_config_url() -> String {
    DEFAULT_API_CONFIG_URL.to_string()
}

// Tells whether Peebify online content is on, counting it as on before the backend is ready.
pub fn peebify_content_on(app: &App) -> bool {
    app.try_backend().is_none_or(|s| s.config.get("behavior.peebifyContent") != Value::Bool(false))
}

// Wakes the config refresh loop after Peebify online content was turned back on.
pub(crate) fn content_turned_on() {
    CONTENT_ON.notify_one();
}

// Returns the origin of the remote config address, falling back to peebify.net when it can't be parsed.
pub fn api_origin() -> String {
    url::Url::parse(&api_config_url())
        .map(|u| u.origin().ascii_serialization())
        .unwrap_or_else(|_| "https://peebify.net".to_string())
}

#[derive(Default)]
struct Inner {
    config: Option<Value>,
    last_fetched: Option<i64>,
    etag: Option<String>,
}

pub struct ApiConfig {
    cache_file: PathBuf,
    inner: RwLock<Inner>,
    save_lock: Mutex<()>,
}

impl ApiConfig {
    // Creates an empty remote config holder that keeps its copy in the user data folder.
    pub fn new(user_data: &Path) -> Arc<Self> {
        Arc::new(Self {
            cache_file: user_data.join(CACHE_FILE_NAME),
            inner: RwLock::new(Inner::default()),
            save_lock: Mutex::new(()),
        })
    }

    // Tells whether a remote config is held, from the server or the disk copy.
    pub fn is_loaded(&self) -> bool {
        self.inner.read().config.is_some()
    }

    // Loads the disk copy and fetches a fresh config once it is an hour old, keeping the copy on failure.
    pub async fn initialize(self: &Arc<Self>) -> Result<(), String> {
        self.load_from_cache();

        if !self.should_refresh() {
            log::info!("API config: using the cache ({})", self.cache_age_label());
            return Ok(());
        }

        match self.fetch_and_cache().await {
            Ok(()) => Ok(()),
            Err(e) if self.is_loaded() => {
                log::warn!("API config refresh failed, serving the cache ({}): {e}", self.cache_age_label());
                Ok(())
            }
            Err(e) => Err(format!("no API config from {} and nothing cached: {e}", api_config_url())),
        }
    }

    // Starts a loop that refreshes the config when its copy expires, while online and content is on.
    pub fn start_periodic_refresh(self: &Arc<Self>, app: App) {
        let me = Arc::clone(self);
        host::spawn(async move {
            loop {
                if peebify_content_on(&app) {
                    tokio::time::sleep(me.next_refresh_in()).await;
                } else {
                    CONTENT_ON.notified().await;
                }
                if !http::is_online_cached() || !peebify_content_on(&app) || !me.should_refresh() {
                    continue;
                }
                if let Err(e) = me.fetch_and_cache().await {
                    log::warn!("Periodic API config refresh failed: {e}");
                }
            }
        });
    }

    // Returns how old the held config is, for the log.
    fn cache_age_label(&self) -> String {
        match self.inner.read().last_fetched {
            Some(last) => format_age(crate::backend::now_ms() - last),
            None => "age unknown".to_string(),
        }
    }

    // Loads the config, its time and its ETag from the disk copy, ignoring a missing or invalid file.
    fn load_from_cache(&self) {
        match std::fs::read_to_string(&self.cache_file) {
            Ok(text) => match serde_json::from_str::<Value>(&text) {
                Ok(cached) => {
                    let config = cached.get("config").cloned();
                    let timestamp = cached.get("timestamp").and_then(|v| v.as_i64());
                    let etag = cached.get("etag").and_then(Value::as_str).filter(|e| !e.is_empty()).map(str::to_string);
                    if let (Some(config), Some(timestamp)) = (config.filter(|c| !c.is_null()), timestamp) {
                        if !validate_config(&config) {
                            log::warn!("Ignoring an API config cache with an invalid structure");
                            return;
                        }
                        let mut inner = self.inner.write();
                        inner.config = Some(config);
                        inner.last_fetched = Some(timestamp);
                        inner.etag = etag;
                        log::debug!("Loaded API config from cache");
                    }
                }
                Err(e) => log::warn!("Failed to load API config cache: {e}"),
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => log::warn!("Failed to load API config cache: {e}"),
        }
    }

    // Writes the held config, its time and its ETag to the disk copy, logging a failure.
    fn save_to_cache(&self) {
        let _guard = self.save_lock.lock();
        let payload = {
            let inner = self.inner.read();
            json!({ "config": inner.config, "timestamp": inner.last_fetched, "etag": inner.etag })
        };
        let write = || -> Result<(), String> {
            let text = serde_json::to_string_pretty(&payload).map_err(|e| e.to_string())?;
            super::fs_util::write_atomic(&self.cache_file, text.as_bytes())
        };
        match write() {
            Ok(()) => log::debug!("Saved API config to cache"),
            Err(e) => log::warn!("Failed to save API config cache: {e}"),
        }
    }

    // Returns how long to wait until the held config expires, or the polling gap when there is none.
    fn next_refresh_in(&self) -> std::time::Duration {
        let inner = self.inner.read();
        let last = inner.last_fetched.filter(|_| inner.config.is_some());
        refresh_wait(last, crate::backend::now_ms())
    }

    // Tells whether the config should be fetched again: none is held or the copy is over an hour old.
    fn should_refresh(&self) -> bool {
        let inner = self.inner.read();
        let (Some(_), Some(last)) = (&inner.config, inner.last_fetched) else {
            return true;
        };
        cache_expired(last, crate::backend::now_ms())
    }

    // Fetches the config with its ETag, keeping the held one when unchanged and saving a new valid one.
    async fn fetch_and_cache(&self) -> Result<(), String> {
        let url = api_config_url();
        let known = self.inner.read().etag.clone();
        log::debug!("Fetching API config from {url}");

        let fetched =
            http::with_retry(|| http::get_text_conditional(&url, known.as_deref()), 3, 1000, "API config fetch")
                .await?;

        let (text, etag) = match fetched {
            http::Conditional::Unchanged => {
                self.inner.write().last_fetched = Some(crate::backend::now_ms());
                self.save_to_cache();
                log::info!("API config unchanged (304), keeping the cached copy");
                return Ok(());
            }
            http::Conditional::Fresh { text, etag } => (text, etag),
        };

        let config: Value = serde_json::from_str(&text).map_err(|e| format!("Invalid API config JSON: {e}"))?;
        if !validate_config(&config) {
            return Err("Invalid API config structure from server".to_string());
        }

        {
            let mut inner = self.inner.write();
            inner.config = Some(config);
            inner.last_fetched = Some(crate::backend::now_ms());
            inner.etag = etag;
        }
        self.save_to_cache();
        log::info!("API config fetched and cached successfully");
        Ok(())
    }

    // Returns one game's section of the config, using the default game when none is named.
    fn client_section(&self, client_key: Option<&str>) -> Option<Value> {
        let inner = self.inner.read();
        let clients = inner.config.as_ref()?.get("clients")?;
        let key =
            client_key.filter(|k| !k.is_empty()).unwrap_or(crate::backend::library::game_profiles::DEFAULT_GAME_ID);
        clients.get(key).cloned()
    }

    // Returns the address a game's config section names, or none when it is missing or empty.
    fn url_for_client(&self, client_key: Option<&str>, section: &str) -> Option<String> {
        self.client_section(client_key)?
            .get(section)?
            .get("url")?
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    }

    // Returns the news and notices address for a game, or none.
    pub fn news_url_for_client(&self, client_key: Option<&str>) -> Option<String> {
        self.url_for_client(client_key, "news-notices")
    }

    // Returns the wallpapers and slogan address for a game, or none.
    pub fn wallpapers_slogan_url_for_client(&self, client_key: Option<&str>) -> Option<String> {
        self.url_for_client(client_key, "wallpapers-slogan")
    }
}

// Tells whether a config has the clients list with a news address for Wuthering Waves.
fn validate_config(config: &Value) -> bool {
    let Some(clients) = config.get("clients").filter(|c| c.is_object()) else {
        log::error!("Missing clients in API config");
        return false;
    };
    let Some(wuwa) = clients.get("wuwa") else {
        log::error!("Missing clients.wuwa in API config");
        return false;
    };
    let has_news_url =
        wuwa.get("news-notices").and_then(|s| s.get("url")).and_then(|u| u.as_str()).is_some_and(|u| !u.is_empty());
    if !has_news_url {
        log::error!("Missing news-notices.url for WUWA in API config");
        return false;
    }
    log::debug!("API config structure validated successfully");
    true
}

// Tells whether a config fetched at this time has expired, counting a time in the future as expired.
fn cache_expired(last: i64, now: i64) -> bool {
    last > now || now - last > CACHE_DURATION_MS
}

// Returns the wait until a refresh is due, just past the copy's expiry or the polling gap.
fn refresh_wait(last: Option<i64>, now: i64) -> std::time::Duration {
    match last {
        Some(last) if !cache_expired(last, now) => {
            std::time::Duration::from_millis((last + CACHE_DURATION_MS - now + 1000) as u64)
        }
        _ => REFRESH_POLL,
    }
}

// Formats a config age in minutes or hours for the log.
fn format_age(age_ms: i64) -> String {
    let minutes = age_ms.max(0) / 60_000;
    if minutes < 60 {
        format!("age {minutes}m")
    } else {
        format!("age {}h", minutes / 60)
    }
}

// ------------ Game Endpoints ------------
// While online content is on, a list signed with its own keys ({api origin}/launcher/endpoints-lite.json) may move a
// feed address within its publisher's hosts below. Anything missing, expired, older or refused keeps the built-in one.

const ENDPOINTS_NAME: &str = "endpoints-lite.json";
const ENDPOINTS_SAVED: &str = "game-endpoints.json";
const ENDPOINTS_PAYLOAD: &str = "peebify-endpoints-v1";
const ENDPOINTS_SCHEMA: u64 = 1;
const ENDPOINTS_MAX_AHEAD_SECS: i64 = 90 * 24 * 60 * 60;
const ENDPOINTS_MAX_LIST: usize = 16;
const ENDPOINTS_MAX_TOKEN: usize = 64;
const ENDPOINTS_EVERY_MS: i64 = 24 * 60 * 60 * 1000;
const ENDPOINTS_FIRST_WAIT: std::time::Duration = std::time::Duration::from_secs(45);
const ENDPOINTS_ASK_GAP: std::time::Duration = std::time::Duration::from_secs(60 * 60);

const ENDPOINT_PUBLIC_KEYS: [&str; 2] =
    ["1zIoCPKHlg6jPH/kik83wuLea6QMToLygc+UykV72mc=", "xi3XQ+ZUhc5O4xN1GyEzjvCUMpbpA6G7naRm5SCR+VY="];

const ENDPOINT_HOSTS: [(&str, &[&str]); 16] = [
    ("hypApiUrl", &["hoyoverse.com", "mihoyo.com"]),
    ("buildUrl", &["hoyoverse.com", "mihoyo.com"]),
    ("patchBuildUrl", &["hoyoverse.com", "mihoyo.com"]),
    ("gameConfigUrl", &["kurogame.com", "aki-game.com"]),
    ("steamGameConfigUrl", &["kurogame.com", "aki-game.com"]),
    ("hgApiUrl", &["gryphline.com", "hypergryph.com"]),
    ("hgWebApiUrl", &["gryphline.com", "hypergryph.com"]),
    ("ysApiUrl", &["yo-star.com"]),
    ("gf2ConfigUrl", &["sunborngame.com", "haoplay.com"]),
    ("bdStarterConfigUrl", &["pmang.cloud"]),
    ("bpHotUpdateUrls", &["sl916.com", "bluepoch.com"]),
    ("bpActivityUrls", &["sl916.com", "bluepoch.com"]),
    ("nteResUrls", &["perfectworld.com", "wmupd.com"]),
    ("nteLauncherUrls", &["perfectworld.com", "wmupd.com"]),
    ("dnaCdns", &["dna-panstudio.com"]),
    ("spApiUrls", &["silverpalacegame.com", "elementagames.com"]),
];

const ENDPOINT_TOKENS: [&str; 6] = ["hypLauncherId", "hypLanguage", "hoyoBiz", "hoyoGameId", "nteBranch", "nteAppId"];

#[derive(Clone, Debug, PartialEq)]
struct Endpoints {
    serial: u64,
    expires_at: i64,
    games: Map<String, Value>,
}

struct EndpointStore {
    held: Option<Endpoints>,
    body: String,
    sig: String,
    etag: Option<String>,
    checked_at: i64,
    highest: u64,
    file: Option<PathBuf>,
}

static ENDPOINTS: RwLock<EndpointStore> = RwLock::new(EndpointStore {
    held: None,
    body: String::new(),
    sig: String::new(),
    etag: None,
    checked_at: 0,
    highest: 0,
    file: None,
});
static ENDPOINTS_WAKE: tokio::sync::Notify = tokio::sync::Notify::const_new();
static ENDPOINTS_ONLINE: tokio::sync::Notify = tokio::sync::Notify::const_new();
static ENDPOINTS_ASKED: Mutex<Option<std::time::Instant>> = Mutex::new(None);
static ENDPOINTS_REFUSED: Mutex<Vec<String>> = Mutex::new(Vec::new());
static ENDPOINTS_ON: AtomicBool = AtomicBool::new(false);

// Decodes the endpoint list's public keys built in, skipping broken ones.
fn endpoint_keys() -> Vec<[u8; 32]> {
    use base64::Engine;
    ENDPOINT_PUBLIC_KEYS
        .iter()
        .filter_map(|key| base64::engine::general_purpose::STANDARD.decode(key).ok()?.try_into().ok())
        .collect()
}

// Builds the exact bytes a list signature covers: the format, serial, expiry and the SHA-512 of the list text.
fn endpoints_payload(serial: u64, expires_at: i64, body: &[u8]) -> Vec<u8> {
    let digest = hex::encode(ring::digest::digest(&ring::digest::SHA512, body));
    format!("{ENDPOINTS_PAYLOAD}\n{serial}\n{expires_at}\n{digest}").into_bytes()
}

// Reads and checks a signed list: its signature under a built-in key, its schema, serial and expiry, and its keys.
fn read_endpoints(body: &str, sig: &str, keys: &[[u8; 32]], now_secs: i64) -> Result<Endpoints, String> {
    use base64::Engine;
    let list: Value = serde_json::from_str(body).map_err(|e| format!("the endpoint list is not JSON: {e}"))?;
    if list["schema"].as_u64() != Some(ENDPOINTS_SCHEMA) {
        return Err("the endpoint list has an unknown schema".into());
    }
    let serial = list["serial"].as_u64().filter(|serial| *serial > 0).ok_or("the endpoint list has no serial")?;
    let expires_at = list["expiresAt"].as_i64().ok_or("the endpoint list has no expiry")?;
    let signature: [u8; 64] = base64::engine::general_purpose::STANDARD
        .decode(sig.trim())
        .ok()
        .and_then(|bytes| bytes.try_into().ok())
        .ok_or("the endpoint list's signature is malformed")?;
    let payload = endpoints_payload(serial, expires_at, body.as_bytes());
    if !keys.iter().any(|key| updater::ed25519_verifies(key, &payload, &signature)) {
        return Err("the endpoint list's signature does not verify".into());
    }
    if expires_at <= now_secs {
        return Err(format!("the endpoint list {serial} has expired"));
    }
    if expires_at > now_secs + ENDPOINTS_MAX_AHEAD_SECS {
        return Err(format!("the endpoint list {serial} claims to last too long"));
    }
    let games = list["games"]
        .as_object()
        .ok_or("the endpoint list has no games")?
        .iter()
        .filter_map(|(game, values)| {
            let kept: Map<String, Value> = values
                .as_object()?
                .iter()
                .filter(|(key, value)| endpoint_shape_ok(key, value))
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect();
            (!kept.is_empty()).then(|| (game.clone(), Value::Object(kept)))
        })
        .collect();
    Ok(Endpoints { serial, expires_at, games })
}

// Tells whether a list value has the shape its key takes: a plain token, an https address or a short address list.
fn endpoint_shape_ok(key: &str, value: &Value) -> bool {
    if ENDPOINT_TOKENS.contains(&key) {
        return value.as_str().is_some_and(plain_token);
    }
    if !ENDPOINT_HOSTS.iter().any(|(name, _)| *name == key) {
        return false;
    }
    let https = |item: &Value| item.as_str().is_some_and(|url| url.trim().starts_with("https://"));
    match value {
        Value::String(_) => https(value),
        Value::Array(items) => !items.is_empty() && items.len() <= ENDPOINTS_MAX_LIST && items.iter().all(https),
        _ => false,
    }
}

// Tells whether a token is 1-64 letters, digits, dots, dashes or underscores.
fn plain_token(text: &str) -> bool {
    let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_');
    !text.is_empty() && text.len() <= ENDPOINTS_MAX_TOKEN && text.chars().all(plain)
}

// Tells whether a filled-in value may stand for the key: a plain token, or https on one of the key's own hosts.
pub fn endpoint_allowed(key: &str, value: &str) -> bool {
    if ENDPOINT_TOKENS.contains(&key) {
        return plain_token(value);
    }
    let Some((_, hosts)) = ENDPOINT_HOSTS.iter().find(|(name, _)| *name == key) else {
        return false;
    };
    let Ok(url) = url::Url::parse(value.trim()) else {
        return false;
    };
    let plain = url.scheme() == "https" && url.username().is_empty() && url.password().is_none();
    let Some(host) = url.host_str().map(str::to_ascii_lowercase).filter(|_| plain && url.port().is_none()) else {
        return false;
    };
    hosts.iter().any(|allowed| host == *allowed || host.ends_with(&format!(".{allowed}")))
}

// Returns the value the held signed list sets for a game's key, while content is on and the list has not expired.
pub fn signed_endpoint(game_id: &str, key: &str) -> Option<Value> {
    if !ENDPOINTS_ON.load(Ordering::SeqCst) {
        return None;
    }
    let store = ENDPOINTS.read();
    let list = store.held.as_ref().filter(|list| list.expires_at > jiff::Timestamp::now().as_second())?;
    list.games.get(game_id)?.get(key).cloned()
}

// Logs once that a value from the signed list was refused, so the built-in one is used.
pub fn note_refused_endpoint(game_id: &str, key: &str) {
    let named = format!("{game_id}.{key}");
    let mut refused = ENDPOINTS_REFUSED.lock();
    if !refused.contains(&named) {
        log::warn!("The signed endpoint list's {named} is not allowed for that key, so the built-in value is used.");
        refused.push(named);
    }
}

// Decides whether a checked list replaces the held one: an older serial is refused, and only a newer one replaces.
fn endpoints_take(highest: u64, held: Option<&Endpoints>, fresh: &Endpoints) -> Result<bool, String> {
    if fresh.serial < highest {
        return Err(format!("the endpoint list {} is older than {highest}, which was already seen", fresh.serial));
    }
    Ok(held.is_none_or(|held| fresh.serial > held.serial))
}

// Loads the saved endpoint list at start-up, keeping it only while its signature and expiry still check out.
pub(crate) fn load_endpoints(user_data: &Path, content_on: bool) {
    ENDPOINTS_ON.store(content_on, Ordering::SeqCst);
    let file = user_data.join(ENDPOINTS_SAVED);
    let saved = std::fs::read_to_string(&file).ok().and_then(|text| serde_json::from_str::<Value>(&text).ok());
    let mut store = ENDPOINTS.write();
    store.file = Some(file);
    let Some(saved) = saved else {
        return;
    };
    store.highest = saved["highestSerial"].as_u64().unwrap_or(0);
    store.checked_at = saved["checkedAt"].as_i64().unwrap_or(0);
    let (body, sig) = (saved["body"].as_str().unwrap_or(""), saved["sig"].as_str().unwrap_or(""));
    if body.is_empty() {
        return;
    }
    match read_endpoints(body, sig, &endpoint_keys(), jiff::Timestamp::now().as_second()) {
        Ok(list) => {
            log::info!("Using the saved endpoint list {} for {} game(s).", list.serial, list.games.len());
            store.highest = store.highest.max(list.serial);
            store.held = Some(list);
            (store.body, store.sig) = (body.to_string(), sig.to_string());
            store.etag = saved["etag"].as_str().filter(|etag| !etag.is_empty()).map(str::to_string);
        }
        Err(e) => log::info!("The saved endpoint list is not used: {e}"),
    }
}

// Writes the held list, its signature, ETag, last check and the highest serial seen to the saved copy.
fn save_endpoints(store: &EndpointStore) {
    let Some(file) = store.file.as_ref() else {
        return;
    };
    let saved = json!({
        "body": store.body,
        "sig": store.sig,
        "etag": store.etag,
        "checkedAt": store.checked_at,
        "highestSerial": store.highest,
    });
    if let Err(e) = fs_util::write_atomic(file, saved.to_string().as_bytes()) {
        log::warn!("Could not save the endpoint list: {e}");
    }
}

// Fetches the endpoint list with its ETag and its signature, keeping the held list unless a newer valid one arrives.
async fn fetch_endpoints() -> Result<(), String> {
    let url = format!("{}/launcher/{ENDPOINTS_NAME}", api_origin());
    let known = {
        let store = ENDPOINTS.read();
        store.etag.clone().filter(|_| store.held.is_some())
    };
    let fetched = http::get_text_conditional(&url, known.as_deref()).await;
    let now_ms = crate::backend::now_ms();
    let (body, etag) = match fetched {
        Ok(http::Conditional::Unchanged) => {
            let mut store = ENDPOINTS.write();
            store.checked_at = now_ms;
            save_endpoints(&store);
            return Ok(());
        }
        Ok(http::Conditional::Fresh { text, etag }) => (text, etag),
        Err(e) => {
            ENDPOINTS.write().checked_at = now_ms;
            return Err(e);
        }
    };
    let sig = http::get_text(&format!("{url}.sig")).await?;
    let list = read_endpoints(&body, &sig, &endpoint_keys(), now_ms / 1000);
    let mut store = ENDPOINTS.write();
    store.checked_at = now_ms;
    let taken = list.and_then(|list| {
        let take = endpoints_take(store.highest, store.held.as_ref(), &list)?;
        Ok((list, take))
    });
    let list = match taken {
        Ok((list, true)) => list,
        Ok((_, false)) => {
            store.etag = etag;
            save_endpoints(&store);
            return Ok(());
        }
        Err(e) => {
            save_endpoints(&store);
            return Err(e);
        }
    };
    log::info!("Took the endpoint list {} for {} game(s).", list.serial, list.games.len());
    store.highest = store.highest.max(list.serial);
    store.held = Some(list);
    (store.body, store.sig, store.etag) = (body, sig, etag);
    ENDPOINTS_REFUSED.lock().clear();
    save_endpoints(&store);
    Ok(())
}

// Asks for the endpoint list again after a game feed call failed, at most once an hour.
pub fn endpoints_wanted() {
    let mut asked = ENDPOINTS_ASKED.lock();
    if asked.is_some_and(|at| at.elapsed() < ENDPOINTS_ASK_GAP) {
        return;
    }
    *asked = Some(std::time::Instant::now());
    ENDPOINTS_WAKE.notify_one();
}

// Returns how long to wait until the daily endpoint check is due.
fn endpoints_wait(checked_at: i64, now_ms: i64) -> std::time::Duration {
    let due = checked_at.saturating_add(ENDPOINTS_EVERY_MS);
    let left = if checked_at > now_ms { 0 } else { due.saturating_sub(now_ms).max(0) };
    std::time::Duration::from_millis(left as u64).max(ENDPOINTS_FIRST_WAIT)
}

// Wakes an endpoint check that came due while the launcher was offline, once the network is back.
pub(crate) fn online_again() {
    ENDPOINTS_ONLINE.notify_one();
}

// Uses or sets aside the endpoint list as online content is turned on or off, and fetches it once it is on.
pub(crate) fn follow_content(app: &App) {
    let on = peebify_content_on(app);
    if ENDPOINTS_ON.swap(on, Ordering::SeqCst) != on && on {
        ENDPOINTS_WAKE.notify_one();
    }
}

// Starts the loop that fetches the endpoint list daily and when a game feed call failed, while content is on.
pub(crate) fn start_endpoints(app: &App) {
    let app = app.clone();
    host::spawn(async move {
        loop {
            let wait = endpoints_wait(ENDPOINTS.read().checked_at, crate::backend::now_ms());
            let mut asked = tokio::time::timeout(wait, ENDPOINTS_WAKE.notified()).await.is_ok();
            while !peebify_content_on(&app) {
                ENDPOINTS_ON.store(false, Ordering::SeqCst);
                ENDPOINTS_WAKE.notified().await;
                asked = true;
            }
            ENDPOINTS_ON.store(true, Ordering::SeqCst);
            if !http::is_online_cached() && asked {
                continue;
            }
            while !http::is_online_cached() {
                ENDPOINTS_ONLINE.notified().await;
            }
            match fetch_endpoints().await {
                Ok(()) => {}
                Err(e) if e.contains("HTTP 404") => log::debug!("No endpoint list is published: {e}"),
                Err(e) => log::info!("The endpoint list was not taken: {e}"),
            }
        }
    });
}

// ------------ Old Game Overrides ------------
// Earlier versions kept per-game feed addresses from the unsigned server policy in a file. Nothing reads them any more,
// so a copy left behind is deleted at start-up.

const OLD_OVERRIDES_FILE: &str = "game-overrides.json";

// Deletes the game overrides file an earlier version saved, if one is left.
pub(crate) fn drop_old_overrides(user_data: &Path) {
    match std::fs::remove_file(user_data.join(OLD_OVERRIDES_FILE)) {
        Ok(()) => log::info!("Deleted the old game overrides file; only built-in game addresses are used."),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => log::warn!("Could not delete the old game overrides file: {e}"),
    }
}

// ------------ Usage Check-In ------------
// An anonymous check-in to {api origin}/api/launcher/checkin at start and then every interval the server names: a
// random install id, the version, the edition and the OS.

const EDITION: &str = "lite";
const CHANNEL: &str = "stable";
const INSTALL_ID_KEY: &str = "installId";
const RECORD_KEY: &str = "checkIn";
const CHECK_IN_INTERVAL_MS: i64 = 12 * 60 * 60 * 1000;
const ROUND_EVERY: Duration = Duration::from_secs(10 * 60);
const MAX_REPLY: u64 = 64 * 1024;

static ROUND_BUSY: AtomicBool = AtomicBool::new(false);
static CHECK_IN_SUPPORTED: AtomicBool = AtomicBool::new(true);
static CHECK_IN_FAILURE_LOGGED: AtomicBool = AtomicBool::new(false);

struct RoundGuard;

impl Drop for RoundGuard {
    // Lets the next round run once this one ends, also when it ends by a panic.
    fn drop(&mut self) {
        ROUND_BUSY.store(false, Ordering::SeqCst);
    }
}

// Tells whether the usage check-in may run: it and Peebify online content are both on, counting a missing one as on.
fn usage_allowed(get: impl Fn(&str) -> Value) -> bool {
    get("behavior.usageCheckIn") != Value::Bool(false) && get("behavior.peebifyContent") != Value::Bool(false)
}

// Builds the check-in body with install id, version, channel, build type, platform and edition.
fn check_in_body(install_id: &str, version: &str) -> Value {
    json!({
        "installId": install_id,
        "appVersion": version,
        "channel": CHANNEL,
        "buildType": crate::backend::BUILD_TYPE,
        "platform": std::env::consts::OS,
        "edition": EDITION,
    })
}

// Tells whether a check-in is due: always for a new version, otherwise once the saved interval has passed.
fn check_in_due(record: &Value, version: &str, now: i64) -> bool {
    if record.get("lastVersion").and_then(Value::as_str) != Some(version) {
        return true;
    }
    let last = record.get("lastAt").and_then(Value::as_i64).unwrap_or(0);
    let interval =
        record.get("intervalMs").and_then(Value::as_i64).filter(|ms| *ms > 0).unwrap_or(CHECK_IN_INTERVAL_MS);
    last == 0 || last > now || now - last >= interval
}

// Returns the interval the server's reply names for the next check-in, or the default.
fn next_interval(reply: &Value) -> i64 {
    reply.get("nextCheckinMs").and_then(Value::as_i64).filter(|ms| *ms > 0).unwrap_or(CHECK_IN_INTERVAL_MS)
}

// Notes in the saved record when and from which version the server last answered, with its interval when it gave one.
fn stamp(record: &mut Map<String, Value>, now: i64, version: &str, interval: Option<i64>) {
    record.insert("lastAt".to_string(), json!(now));
    record.insert("lastVersion".to_string(), json!(version));
    if let Some(interval) = interval {
        record.insert("intervalMs".to_string(), json!(interval));
    }
}

// Changes the saved check-in record in the config, saving only when it really changed.
fn change_record(config: &Arc<LauncherConfig>, change: impl FnOnce(&mut Map<String, Value>)) {
    config.update(RECORD_KEY, |slot| {
        let mut record = slot.as_object().cloned().unwrap_or_default();
        change(&mut record);
        let next = Value::Object(record);
        let changed = *slot != next;
        *slot = next;
        changed
    });
}

// Returns the install id the check-in sends, making and saving a random one the first time.
fn ensure_install_id(config: &Arc<LauncherConfig>) -> String {
    if let Value::String(id) = config.get(INSTALL_ID_KEY) {
        if (16..=64).contains(&id.len()) && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
            return id;
        }
    }
    let id = uuid::Uuid::new_v4().simple().to_string();
    config.set(INSTALL_ID_KEY, json!(id));
    id
}

// Returns the install id that names shader uploads, only while usage reports and online content are on.
pub(crate) fn upload_install_id(app: &App) -> Option<String> {
    let state = app.try_backend()?;
    usage_allowed(|key| state.config.get(key)).then(|| ensure_install_id(&state.config))
}

// Posts a JSON body and returns the status with the parsed reply, or null when the reply is not JSON.
async fn post_json(url: &str, body: &Value) -> Result<(u16, Value), String> {
    let response = http::client()
        .post(url)
        .header("Accept", "application/json")
        .json(body)
        .send()
        .await
        .map_err(|e| format!("Request error: {}", http::describe(&e)))?;
    let status = response.status().as_u16();
    http::note_reachable();
    let text = http::read_text_capped(response, url, MAX_REPLY).await.unwrap_or_default();
    Ok((status, serde_json::from_str(&text).unwrap_or(Value::Null)))
}

// Logs a failed check-in as a warning the first time in a row and quietly after that.
fn note_check_in_failure(detail: &str) {
    if CHECK_IN_FAILURE_LOGGED.swap(true, Ordering::SeqCst) {
        log::info!("The usage check-in failed again: {detail}");
    } else {
        log::warn!("The usage check-in failed: {detail}");
    }
}

// Sends the check-in when due, saving when to send the next.
async fn check_in(config: &Arc<LauncherConfig>) {
    if !CHECK_IN_SUPPORTED.load(Ordering::SeqCst) {
        return;
    }
    let now = crate::backend::now_ms();
    let record = config.get(RECORD_KEY);
    if !check_in_due(&record, host::VERSION, now) {
        return;
    }
    let body = check_in_body(&ensure_install_id(config), host::VERSION);
    match post_json(&format!("{}/api/launcher/checkin", api_origin()), &body).await {
        Ok((200, reply)) => {
            CHECK_IN_FAILURE_LOGGED.store(false, Ordering::SeqCst);
            let interval = next_interval(&reply);
            change_record(config, |record| stamp(record, now, host::VERSION, Some(interval)));
        }
        Ok((404 | 501, _)) => {
            CHECK_IN_SUPPORTED.store(false, Ordering::SeqCst);
            log::info!("This server does not take usage check-ins, so none are sent until the next start.");
        }
        Ok((429, _)) => change_record(config, |record| stamp(record, now, host::VERSION, None)),
        Ok((status, _)) => note_check_in_failure(&format!("HTTP {status}")),
        Err(e) => note_check_in_failure(&e),
    }
}

// Checks in when due, while the check-in is on and the PC is online.
async fn usage_round(app: &App) {
    let Some(state) = app.try_backend() else {
        return;
    };
    if ROUND_BUSY.swap(true, Ordering::SeqCst) {
        return;
    }
    let _guard = RoundGuard;
    if usage_allowed(|key| state.config.get(key)) && http::is_online_cached() {
        check_in(&state.config).await;
    }
}

// Runs a usage round in the background after the check-in or online content setting changed.
pub(crate) fn spawn_usage_round(app: &App) {
    let app = app.clone();
    host::spawn(async move {
        usage_round(&app).await;
    });
}

// Starts the usage rounds: now and every ten minutes.
pub(crate) fn start_check_ins(app: &App) {
    let app = app.clone();
    host::spawn(async move {
        loop {
            usage_round(&app).await;
            tokio::time::sleep(ROUND_EVERY).await;
        }
    });
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    // ------------ API Config Tests ------------

    #[test]
    fn validate_config_needs_only_news() {
        let config = json!({
            "clients": { "wuwa": { "news-notices": { "url": "https://example.com/news.json" } } }
        });
        assert!(validate_config(&config));
        assert!(!validate_config(&json!({ "clients": { "wuwa": {} } })));
    }

    fn cached_api(name: &str, client: &str, age_ms: i64) -> (PathBuf, Arc<ApiConfig>) {
        let dir = std::env::temp_dir().join(format!("peebify-api-config-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let config = json!({ "clients": { client: { "news-notices": { "url": "https://example.com/news.json" } } } });
        let stamp = crate::backend::now_ms() - age_ms;
        std::fs::write(
            dir.join(CACHE_FILE_NAME),
            json!({ "config": config, "timestamp": stamp, "etag": "abc" }).to_string(),
        )
        .unwrap();
        let api = ApiConfig::new(&dir);
        api.load_from_cache();
        (dir, api)
    }

    #[test]
    fn load_from_cache_reads_a_stale_file_and_skips_an_invalid_one() {
        let (dir, api) = cached_api("stale", "wuwa", CACHE_DURATION_MS * 2);
        assert!(api.is_loaded());
        assert!(api.should_refresh());
        let news = Some("https://example.com/news.json");
        assert_eq!(api.news_url_for_client(Some("wuwa")).as_deref(), news);
        assert_eq!(api.news_url_for_client(None).as_deref(), news);
        let _ = std::fs::remove_dir_all(&dir);

        let (dir, api) = cached_api("invalid", "osLive", 0);
        assert!(!api.is_loaded());
        assert!(api.should_refresh());
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ------------ Game Endpoints Tests ------------

    const NOW: i64 = 1_800_000_000;

    fn signing_key(seed: u8) -> ring::signature::Ed25519KeyPair {
        ring::signature::Ed25519KeyPair::from_seed_unchecked(&[seed; 32]).unwrap()
    }

    fn public(key: &ring::signature::Ed25519KeyPair) -> [u8; 32] {
        use ring::signature::KeyPair;
        key.public_key().as_ref().try_into().unwrap()
    }

    fn signed_list(
        key: &ring::signature::Ed25519KeyPair,
        serial: u64,
        expires_at: i64,
        games: Value,
    ) -> (String, String) {
        use base64::Engine;
        let body = json!({ "schema": 1, "serial": serial, "expiresAt": expires_at, "games": games }).to_string();
        let signature = key.sign(&endpoints_payload(serial, expires_at, body.as_bytes()));
        (body, base64::engine::general_purpose::STANDARD.encode(signature.as_ref()))
    }

    #[test]
    fn the_list_signer_s_answer_still_verifies() {
        use base64::Engine;
        let key = public(&signing_key(7));
        let signature: [u8; 64] = base64::engine::general_purpose::STANDARD
            .decode("dr9DorO5JOoHdohH8rdlCI1a8kqqJEKuYcCHODg6L64aqeofOi6/U6Wf+wXX2bQXvYBf9bcjt5UQ7HApnk3zDw==")
            .unwrap()
            .try_into()
            .unwrap();
        assert!(updater::ed25519_verifies(&key, &endpoints_payload(1, NOW, b"{}"), &signature));
        assert!(!updater::ed25519_verifies(&key, &endpoints_payload(1, NOW, b"{ }"), &signature));
        assert!(!updater::ed25519_verifies(&key, &endpoints_payload(2, NOW, b"{}"), &signature));
    }

    #[test]
    fn a_signed_list_is_read_and_a_changed_or_foreign_one_is_refused() {
        let key = signing_key(3);
        let keys = [public(&key)];
        let games = json!({ "wuwa": { "gameConfigUrl": "https://cn.kurogame.com/index.json" } });
        let (body, sig) = signed_list(&key, 4, NOW + 3600, games.clone());
        let list = read_endpoints(&body, &sig, &keys, NOW).unwrap();
        assert_eq!((list.serial, list.games.len()), (4, 1));
        let tampered = body.replace("cn.kurogame", "xx.kurogame");
        assert!(read_endpoints(&tampered, &sig, &keys, NOW).unwrap_err().contains("does not verify"));
        let (foreign_body, foreign_sig) = signed_list(&signing_key(4), 4, NOW + 3600, games);
        assert!(read_endpoints(&foreign_body, &foreign_sig, &keys, NOW).is_err());
        assert!(read_endpoints(&body, "not base64!", &keys, NOW).is_err());
    }

    #[test]
    fn an_expired_or_far_off_list_is_refused() {
        let key = signing_key(5);
        let keys = [public(&key)];
        let (body, sig) = signed_list(&key, 2, NOW - 1, json!({}));
        assert!(read_endpoints(&body, &sig, &keys, NOW).unwrap_err().contains("expired"));
        let (body, sig) = signed_list(&key, 2, NOW + ENDPOINTS_MAX_AHEAD_SECS + 60, json!({}));
        assert!(read_endpoints(&body, &sig, &keys, NOW).unwrap_err().contains("too long"));
    }

    #[test]
    fn an_older_serial_is_refused_and_only_a_newer_one_replaces() {
        let list = |serial| Endpoints { serial, expires_at: NOW, games: Map::new() };
        assert!(endpoints_take(7, Some(&list(7)), &list(6)).is_err());
        assert_eq!(endpoints_take(7, Some(&list(7)), &list(7)), Ok(false));
        assert_eq!(endpoints_take(7, Some(&list(7)), &list(8)), Ok(true));
        assert_eq!(endpoints_take(7, None, &list(7)), Ok(true));
        assert!(endpoints_take(9, None, &list(8)).is_err());
    }

    #[test]
    fn only_built_in_keys_on_their_publishers_hosts_are_kept() {
        let key = signing_key(6);
        let games = json!({
            "wuwa": { "gameConfigUrl": "https://x.kurogame.com/i.json", "madeUpUrl": "https://kurogame.com/" },
            "nte": { "nteBranch": "PC_150", "nteAppId": "12 34" },
            "dna": { "dnaCdns": [] }
        });
        let (body, sig) = signed_list(&key, 1, NOW + 60, games);
        let list = read_endpoints(&body, &sig, &[public(&key)], NOW).unwrap();
        assert_eq!(list.games["wuwa"], json!({ "gameConfigUrl": "https://x.kurogame.com/i.json" }));
        assert_eq!(list.games["nte"], json!({ "nteBranch": "PC_150" }));
        assert!(!list.games.contains_key("dna"));

        assert!(endpoint_allowed("gameConfigUrl", "https://prod-cn-alicdn-gamestarter.kurogame.com/a/index.json"));
        assert!(endpoint_allowed("gameConfigUrl", "https://kurogame.com/index.json"));
        assert!(endpoint_allowed("gf2ConfigUrl", "https://gf2-launcher-jp.haoplay.com/flexible_config?version=1.0.2"));
        for refused in [
            "https://evilkurogame.com/index.json",
            "https://kurogame.com.evil.example/index.json",
            "http://prod.kurogame.com/index.json",
            "https://user@prod.kurogame.com/index.json",
            "https://prod.kurogame.com:8443/index.json",
            "https://sg-hyp-api.hoyoverse.com/x",
        ] {
            assert!(!endpoint_allowed("gameConfigUrl", refused), "{refused}");
        }
        assert!(endpoint_allowed("hypApiUrl", "https://hyp-api.mihoyo.com/hyp/hyp-connect/api"));
        assert!(endpoint_allowed("nteBranch", "PC_140") && !endpoint_allowed("nteBranch", "../PC"));
        assert!(!endpoint_allowed("executableName", "HTGame.exe"));
    }

    #[test]
    fn the_built_in_endpoint_keys_decode() {
        assert_eq!(endpoint_keys().len(), ENDPOINT_PUBLIC_KEYS.len());
    }

    #[test]
    fn the_daily_check_waits_for_its_day_but_never_less_than_the_first_wait() {
        let day = ENDPOINTS_EVERY_MS;
        assert_eq!(endpoints_wait(0, NOW * 1000), ENDPOINTS_FIRST_WAIT);
        assert_eq!(endpoints_wait(NOW * 1000, NOW * 1000).as_millis(), day as u128);
        assert_eq!(endpoints_wait(NOW * 1000 + 5, NOW * 1000), ENDPOINTS_FIRST_WAIT);
    }

    #[test]
    fn a_left_over_overrides_file_is_deleted() {
        let dir = std::env::temp_dir().join(format!("pb-old-overrides-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(OLD_OVERRIDES_FILE), "{}").unwrap();
        drop_old_overrides(&dir);
        assert!(!dir.join(OLD_OVERRIDES_FILE).exists());
        drop_old_overrides(&dir);
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ------------ Usage Check-In Tests ------------

    fn lookup_in(values: Value) -> impl Fn(&str) -> Value {
        move |key: &str| values.get(key).cloned().unwrap_or(Value::Null)
    }

    #[test]
    fn a_check_in_names_lite_and_carries_nothing_about_an_account_or_pc() {
        let body = check_in_body("0123456789abcdef0123456789abcdef", "5.1.1");
        let mut keys: Vec<&str> = body.as_object().unwrap().keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(keys, ["appVersion", "buildType", "channel", "edition", "installId", "platform"]);
        assert_eq!(body["edition"], json!("lite"));
        assert_eq!(body["channel"], json!("stable"));
    }

    #[test]
    fn the_check_in_needs_both_its_own_switch_and_online_content() {
        assert!(usage_allowed(lookup_in(json!({}))));
        assert!(usage_allowed(lookup_in(json!({ "behavior.usageCheckIn": true, "behavior.peebifyContent": true }))));
        assert!(!usage_allowed(lookup_in(json!({ "behavior.usageCheckIn": false }))));
        assert!(!usage_allowed(lookup_in(json!({ "behavior.peebifyContent": false }))));
    }

    #[test]
    fn a_check_in_is_due_for_a_new_version_or_after_its_interval() {
        let now = 100 * CHECK_IN_INTERVAL_MS;
        assert!(check_in_due(&Value::Null, "5.1.1", now));
        let record = json!({ "lastAt": now - 1000, "lastVersion": "5.1.1", "intervalMs": 60_000 });
        assert!(!check_in_due(&record, "5.1.1", now));
        assert!(check_in_due(&record, "5.1.2", now), "a new version checks in at once");
        assert!(check_in_due(&record, "5.1.1", now + 60_000));
        assert!(check_in_due(&json!({ "lastAt": now + 1, "lastVersion": "5.1.1" }), "5.1.1", now));
        let unset = json!({ "lastAt": now - 1000, "lastVersion": "5.1.1" });
        assert!(!check_in_due(&unset, "5.1.1", now + CHECK_IN_INTERVAL_MS - 2000));
        assert_eq!(next_interval(&json!({ "nextCheckinMs": 3_600_000 })), 3_600_000);
        assert_eq!(next_interval(&json!({ "nextCheckinMs": -5 })), CHECK_IN_INTERVAL_MS);
    }

    #[test]
    fn a_refused_check_in_keeps_the_interval() {
        let mut record = Map::new();
        stamp(&mut record, 42, "5.1.1", Some(60_000));
        let stamped = json!({ "lastAt": 42, "lastVersion": "5.1.1", "intervalMs": 60_000 });
        assert_eq!(Value::Object(record.clone()), stamped);
        stamp(&mut record, 43, "5.1.1", None);
        assert_eq!(record["intervalMs"], json!(60_000));
    }
}
