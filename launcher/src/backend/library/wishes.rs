// ------------ Wish History ------------
// A player's pulls, read from the game's publisher with the link the game leaves on this PC and kept there in one file
// per player. HoYoverse's move in and out as UIGF 4. The link works like a key, so no log or error holds it.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::time::Duration;

use md5::{Digest, Md5};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use url::{form_urlencoded, Url};

use super::game_accounts;
use super::game_profiles::{self, GameProfile, HoyoWishes, Install, Odds, SignInPlace, WishFeed, WishPool, WishSource};
use super::pictures::{self, Book, Picture};
use crate::backend::system::fs_util::{self, dialog};
use crate::backend::system::host::{self, App};
use crate::backend::system::{http, process};

const FOLDER: &str = "wishes";
const PAGE: usize = 20;
const MOST_PAGES: usize = 2000;
const BETWEEN_PAGES: Duration = Duration::from_millis(350);
const TOO_FAST_WAIT: Duration = Duration::from_secs(3);
const TOO_FAST_TRIES: usize = 6;
const LINKS_TRIED: usize = 5;
const MAX_IMPORT: u64 = 64 * 1024 * 1024;
const SECOND_LIMIT: u32 = 10;

const LINK_ENDED: &str = "Your history link expired, open your history in the game and try again here";
const NO_LINK: &str = "No link was found. Open the history in the game, then try again.";
const NO_ANSWER: &str = "The game's servers didn't answer. Try again later.";
const NOTHING: &str = "The game server returned no recent history for this account";

// ------------ What Is Kept ------------
// Each wish as its publisher told it. `pool` is the banner it was read from, `banner` the banner's own type, and a free
// one doesn't count towards the banner's limit. `names` has the Chinese names of Kuro's items, which its wiki goes by.

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Wish {
    id: String,
    pool: String,
    banner: String,
    banner_id: String,
    item_id: String,
    name: String,
    item_type: String,
    rank: u8,
    time: String,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    free: bool,
}

impl Wish {
    // Returns what tells a wish apart, as ids are only sure to differ inside one banner.
    fn key(&self) -> Key {
        (self.pool.clone(), self.id.clone())
    }
}

type Key = (String, String);

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct History {
    uid: String,
    lang: String,
    timezone: i64,
    updated_at: i64,
    #[serde(skip_serializing_if = "HashMap::is_empty")]
    names: HashMap<String, String>,
    wishes: Vec<Wish>,
}

impl History {
    // Adds the wishes that are new, fills in names an import left out, and returns how many were added.
    fn merge(&mut self, wishes: Vec<Wish>) -> usize {
        let mut at: HashMap<Key, usize> =
            self.wishes.iter().enumerate().map(|(at, wish)| (wish.key(), at)).collect();
        let before = self.wishes.len();
        for wish in wishes {
            match at.get(&wish.key()) {
                Some(&kept) if self.wishes[kept].name.is_empty() => self.wishes[kept] = wish,
                Some(_) => {}
                None => {
                    at.insert(wish.key(), self.wishes.len());
                    self.wishes.push(wish);
                }
            }
        }
        self.wishes.sort_by_key(|wish| wish.id.parse::<u64>().unwrap_or_default());
        self.wishes.len() - before
    }
}

// Tells whether a text is a player's id, which also names the file.
fn is_uid(uid: &str) -> bool {
    (5..=12).contains(&uid.len()) && uid.bytes().all(|b| b.is_ascii_digit())
}

// Returns the folder that keeps a game's wishes.
fn folder(app: &App, profile: &GameProfile) -> PathBuf {
    app.backend().user_data.join(FOLDER).join(profile.id)
}

// Reads one player's wishes, or empty ones when there are none yet.
fn load(folder: &Path, uid: &str) -> Result<History, String> {
    let kept = fs_util::read_kept_json_store(&folder.join(format!("{uid}.json")))?;
    let history = kept.map(serde_json::from_value).transpose().map_err(|e| format!("The wishes can't be read: {e}"))?;
    Ok(history.unwrap_or_else(|| History { uid: uid.to_string(), ..History::default() }))
}

// Saves one player's wishes in place of the older file.
fn save(folder: &Path, history: &History) -> Result<(), String> {
    std::fs::create_dir_all(folder).map_err(|e| e.to_string())?;
    let bytes = serde_json::to_vec(history).map_err(|e| e.to_string())?;
    let path = folder.join(format!("{}.json", history.uid));
    fs_util::write_atomic(&path, &bytes).map_err(|e| format!("The wishes could not be saved: {e}"))
}

// Reads every player's wishes in a game, the most recently read first.
fn load_all(folder: &Path) -> Vec<History> {
    let names = std::fs::read_dir(folder).into_iter().flatten().flatten();
    let uids = names.filter_map(|entry| entry.file_name().to_str()?.strip_suffix(".json").map(str::to_string));
    let mut all: Vec<History> = uids
        .filter(|uid| is_uid(uid))
        .filter_map(|uid| load(folder, &uid).map_err(|e| log::warn!("[wishes] {e}")).ok())
        .filter(|history| !history.wishes.is_empty())
        .collect();
    all.sort_by_key(|history| std::cmp::Reverse(history.updated_at));
    all
}

// ------------ What The Window Shows ------------

#[derive(Clone, Debug, Default, PartialEq)]
pub struct WishPlayer {
    pub uid: String,
    pub updated_at: i64,
    pub pools: Vec<WishCount>,
}

// What a banner's next highest wish will be: the featured one by some odds or for sure, any, or nobody can tell.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Next {
    #[default]
    Untold,
    Any,
    Sure,
    Odds(&'static str),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct WishCount {
    pub name: &'static str,
    pub coin: &'static str,
    pub total: u32,
    pub since_top: u32,
    pub limit: u32,
    pub since_second: u32,
    pub next: Next,
    pub won: Option<Won>,
    pub worth: Option<(&'static str, u32)>,
    pub tops: Vec<TopWish>,
}

// How many of a banner's chances at the featured item were won, and the odds they had.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Won {
    pub odds: &'static str,
    pub won: u32,
    pub of: u32,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct TopWish {
    pub name: String,
    pub took: u32,
    pub time: String,
    pub lost: bool,
    pub picture: Option<Picture>,
}

impl WishCount {
    // Returns how many wishes one of the highest rank took on average, leaving out those from free ones.
    pub fn average(&self) -> Option<f32> {
        let took: Vec<u32> = self.tops.iter().map(|top| top.took).filter(|took| *took > 0).collect();
        (!took.is_empty()).then(|| took.iter().sum::<u32>() as f32 / took.len() as f32)
    }

    // Returns within how many wishes one of the second highest rank comes.
    pub fn second_within(&self) -> u32 {
        SECOND_LIMIT.saturating_sub(self.since_second).max(1)
    }
}

// Follows a banner's chances at its featured item: whether the next one is sure, unless that can't be told.
struct Chances {
    odds: Odds,
    sure: Option<bool>,
    won: u32,
    of: u32,
}

impl Chances {
    // Takes one of the highest wishes and tells whether it came in the featured one's place.
    fn take(&mut self, wish: &Wish, is: impl Fn(&[&str]) -> bool) -> bool {
        let Odds::Chance { usual, either, .. } = self.odds else { return false };
        let within = |from: &str, to: &str| (from..to).contains(&wish.time.as_str());
        if self.sure != Some(true) && either.iter().any(|one| within(one.from, one.to) && is(one.names)) {
            self.sure = None;
            return false;
        }
        let lost = is(usual) && self.sure != Some(true);
        if self.sure == Some(false) {
            self.of += 1;
            self.won += u32::from(!lost);
        }
        self.sure = Some(lost);
        lost
    }

    // Tells what the next highest wish will be.
    fn next(&self) -> Next {
        match (self.odds, self.sure) {
            (Odds::Any, _) => Next::Any,
            (Odds::Sure, _) | (Odds::Chance { .. }, Some(true)) => Next::Sure,
            (Odds::Same(odds), _) | (Odds::Chance { odds, .. }, Some(false)) => Next::Odds(odds),
            (Odds::Untold, _) | (Odds::Chance { .. }, None) => Next::Untold,
        }
    }

    // Returns how the chances so far went, once there was one.
    fn told(&self) -> Option<Won> {
        let Odds::Chance { odds, .. } = self.odds else { return None };
        (self.of > 0).then_some(Won { odds, won: self.won, of: self.of })
    }
}

// Counts one banner's wishes, given oldest first, with its highest ones newest first and a free one having taken none.
fn count(feed: &WishFeed, pool: &WishPool, history: &History, book: &Book) -> Option<WishCount> {
    let mut found = WishCount { name: pool.name, coin: pool.coin, limit: pool.limit, ..WishCount::default() };
    let mut counts: HashMap<&str, (u32, u32)> = HashMap::new();
    let mut chances = Chances { odds: pool.odds, sure: Some(false), won: 0, of: 0 };
    let mut paid_for = 0;
    let kind = if pool.name == "bangboo" { "bangboo" } else { "character" };
    for wish in history.wishes.iter().filter(|wish| wish.pool == pool.codes[0]) {
        let (since_top, since_second) = counts.entry(if pool.apart { &wish.banner_id } else { "" }).or_default();
        let paid = u32::from(!wish.free);
        found.total += 1;
        paid_for += paid;
        *since_top += paid;
        *since_second += paid;
        if wish.rank == feed.top_rank {
            let name = if wish.name.is_empty() { wish.item_id.clone() } else { wish.name.clone() };
            // Endfield's wiki names an item by the MD5 of the game's own id for it.
            let hidden: String = Md5::digest(&wish.item_id).iter().map(|byte| format!("{byte:02x}")).collect();
            let chinese = history.names.get(&wish.item_id).map_or("", String::as_str);
            let names = [&wish.name, chinese, &wish.item_id, &hidden];
            let lost = chances.take(wish, |others| book.same(kind, &names, others));
            let picture = book.picture(kind, &names);
            found.tops.push(TopWish { name, took: *since_top * paid, time: wish.time.clone(), lost, picture });
            *since_top *= 1 - paid;
        } else if wish.rank + 1 == feed.top_rank {
            *since_second *= 1 - paid;
        }
        (found.since_top, found.since_second) = (*since_top, *since_second);
    }
    found.tops.reverse();
    (found.next, found.won) = (chances.next(), chances.told());
    let price = pool.price.unwrap_or(feed.price);
    found.worth = (price.each > 0).then_some((price.coin, paid_for * price.each));
    (found.total > 0).then_some(found)
}

// Turns a player's kept wishes into the counts of each banner that was used.
fn player(feed: &WishFeed, history: &History, book: &Book) -> WishPlayer {
    let pools = feed.pools.iter().filter_map(|pool| count(feed, pool, history, book)).collect();
    WishPlayer { uid: history.uid.clone(), updated_at: history.updated_at, pools }
}

// Returns a game's profile with how its wishes are read, refusing a game that has none.
fn wished(game_id: &str) -> Result<(&'static GameProfile, &'static WishFeed), String> {
    let profile = game_profiles::known_profile(game_id).ok_or("Peebify doesn't know that game.")?;
    let feed = profile.wishes.as_ref().ok_or("This game has no wish history.")?;
    Ok((profile, feed))
}

// Returns the players whose wishes are kept for a game, the most recently read first.
pub(crate) fn players(app: &App, game_id: &str) -> Result<Vec<WishPlayer>, String> {
    let (profile, feed) = wished(game_id)?;
    let book = pictures::book(app, profile.id);
    Ok(load_all(&folder(app, profile)).iter().map(|history| player(feed, history, &book)).collect())
}

// ------------ The Link ------------
// A HoYoverse game's own wish page asks with a link that lasts a day. Only its key and a few words are taken from it,
// and the address is always HoYoverse's own. The other publishers' links are read the same way.

#[derive(Clone, PartialEq)]
struct Link {
    key: String,
    biz: String,
    region: String,
    lang: String,
}

// Reads a HoYoverse link, or nothing when the text isn't one.
fn read_link(text: &str) -> Option<Link> {
    let url = Url::parse(text.trim()).ok()?;
    let part = |name: &str| url.query_pairs().find(|(key, _)| key == name).map(|(_, value)| value.to_string());
    let lang = part("lang").filter(|lang| lang.len() <= 8).unwrap_or_else(|| "en".to_string());
    let key = part("authkey").filter(|key| !key.is_empty())?;
    Some(Link { key, biz: part("game_biz")?, region: part("region").unwrap_or_default(), lang })
}

// Finds the links in a file the game wrote, the last written first and each once.
fn links_in<T: PartialEq>(file: &[u8], read: impl Fn(&str) -> Option<T>) -> Vec<T> {
    const START: &[u8] = b"https://";
    let mut found: Vec<T> = Vec::new();
    let mut at = file.len();
    while let Some(start) = file[..at].windows(START.len()).rposition(|part| part == START) {
        let rest = &file[start..at];
        let end = rest.iter().position(|b| !b.is_ascii_graphic() || b"\"'\\<>".contains(b)).unwrap_or(rest.len());
        if let Some(link) = std::str::from_utf8(&rest[..end]).ok().and_then(&read) {
            if !found.contains(&link) {
                found.push(link);
            }
        }
        at = start;
    }
    found
}

// Reads the newest web cache under a game's data folder, or nothing when its web page never opened.
fn newest_cache(data: &Path) -> Option<Vec<u8>> {
    let versions = std::fs::read_dir(data.join("webCaches")).ok()?.flatten();
    let caches = versions.filter_map(|version| {
        let path = version.path().join("Cache").join("Cache_Data").join("data_2");
        Some((std::fs::metadata(&path).ok()?.modified().ok()?, path))
    });
    std::fs::read(caches.max()?.1).ok()
}

// Returns the links the installed game left, the newest first.
async fn links(app: &App, profile: &'static GameProfile) -> Result<Vec<Link>, String> {
    let game = &app.backend().game;
    let root = game.resolve_install_root(profile.id, profile).await.ok_or("Install the game first.")?;
    let data = game_profiles::data_dir(&root, profile.executable_name);
    let read = move || newest_cache(&data).map(|cache| links_in(&cache, read_link)).unwrap_or_default();
    let found = host::spawn_blocking(read).await.map_err(|e| e.to_string())?;
    if found.is_empty() { Err(NO_LINK.to_string()) } else { Ok(found) }
}

// ------------ Asking The Publisher ------------
// Every publisher tells a banner page by page, newest first, or all of it at once.

#[derive(Debug, PartialEq)]
enum Refusal {
    Ended,
    TooFast,
    Other(String),
}

// One page of a banner's wishes, with where the next one starts when there is more.
#[derive(Default)]
struct Page {
    uid: String,
    lang: String,
    timezone: Option<i64>,
    wishes: Vec<Wish>,
    next: Option<String>,
}

#[derive(Default)]
struct Told {
    uid: String,
    lang: String,
    timezone: Option<i64>,
    names: HashMap<String, String>,
    wishes: Vec<Wish>,
}

// Sends one question and reads its answer, leaving the address out of every error.
async fn ask(question: reqwest::RequestBuilder) -> Result<Value, Refusal> {
    let down = || Refusal::Other(NO_ANSWER.to_string());
    let reply = question.send().await.map_err(|_| down())?;
    let body = http::read_capped_to(reply, "the pull history", http::MAX_FEED_RESPONSE).await;
    serde_json::from_slice(&body.map_err(Refusal::Other)?).map_err(|_| down())
}

// Reads a banner until it ends or reaches a wish that is already kept.
async fn read_pool<F: Future<Output = Result<Page, Refusal>>>(
    known: &HashSet<Key>,
    told: &mut Told,
    mut page: impl FnMut(String) -> F,
) -> Result<(), Refusal> {
    let mut at = "0".to_string();
    for _ in 0..MOST_PAGES {
        let Page { uid, lang, timezone, wishes, next } = page(at.clone()).await?;
        if !uid.is_empty() {
            (told.uid, told.lang) = (uid, lang);
        }
        told.timezone = timezone.or(told.timezone);
        let met = wishes.iter().any(|wish| known.contains(&wish.key()));
        told.wishes.extend(wishes);
        match next {
            Some(next) if !met && next != at => at = next,
            _ => return Ok(()),
        }
    }
    Ok(())
}

// Reads every banner, never asking faster than a player turns pages. One this region doesn't know counts as unused.
async fn read_pools<F: Future<Output = Result<Page, Refusal>>>(
    feed: &'static WishFeed,
    known: &HashSet<Key>,
    page: impl Fn(&'static WishPool, String) -> F,
) -> Result<Told, Refusal> {
    let mut told = Told::default();
    for pool in feed.pools {
        let slowly = |at: String| {
            let page = page(pool, at);
            async move {
                tokio::time::sleep(BETWEEN_PAGES).await;
                page.await
            }
        };
        match read_pool(known, &mut told, slowly).await {
            Err(Refusal::Other(why)) if pool.optional => log::info!("[wishes] {} was left out: {why}", pool.name),
            outcome => outcome?,
        }
    }
    Ok(told)
}

// Reads a text field that a publisher or another app wrote as text or as a number.
fn text(from: &Value, key: &str) -> String {
    match &from[key] {
        Value::String(text) => text.clone(),
        Value::Number(number) => number.to_string(),
        _ => String::new(),
    }
}

// ------------ HoYoverse ------------

// Returns the address of one page of a banner's wishes, on HoYoverse's own server for the link's region.
fn page_url(hoyo: &HoyoWishes, pool: &WishPool, link: &Link, end_id: &str) -> Result<Url, String> {
    let home = if link.biz.ends_with("_cn") { ".mihoyo.com" } else { "-sg.hoyoverse.com" };
    let path = pool.path.unwrap_or(hoyo.path);
    let mut url = Url::parse(&format!("https://{}{home}{path}", hoyo.host)).map_err(|e| e.to_string())?;
    url.query_pairs_mut()
        .extend_pairs([("authkey_ver", "1"), ("sign_type", "2"), ("auth_appid", "webview_gacha")])
        .extend_pairs([("lang", link.lang.as_str()), ("authkey", &link.key), ("game_biz", &link.biz)])
        .extend_pairs([("region", link.region.as_str()), (hoyo.pool_key, pool.codes[0]), ("page", "1")])
        .extend_pairs([("size", PAGE.to_string().as_str()), ("end_id", end_id)]);
    Ok(url)
}

// Returns an answer's data, or why HoYoverse refused.
fn answered(mut answer: Value) -> Result<Value, Refusal> {
    match answer["retcode"].as_i64() {
        Some(0) => Ok(answer["data"].take()),
        Some(-100 | -101) => Err(Refusal::Ended),
        Some(-110) => Err(Refusal::TooFast),
        Some(code) => Err(Refusal::Other(format!("The game server declined the history request ({code})"))),
        None => Err(Refusal::Other(NO_ANSWER.to_string())),
    }
}

// Asks for one page again and again while HoYoverse says it is asked too often.
async fn ask_patiently(url: Url) -> Result<Value, Refusal> {
    for _ in 1..TOO_FAST_TRIES {
        match ask(http::client().get(url.clone())).await.and_then(answered) {
            Err(Refusal::TooFast) => tokio::time::sleep(TOO_FAST_WAIT).await,
            answer => return answer,
        }
    }
    ask(http::client().get(url)).await.and_then(answered)
}

// Reads one wish of a banner, or nothing when it has no usable id.
fn wish(pool: &str, from: &Value) -> Option<Wish> {
    let id = text(from, "id");
    id.parse::<u64>().ok()?;
    Some(Wish {
        id,
        pool: pool.to_string(),
        banner: text(from, "gacha_type"),
        banner_id: text(from, "gacha_id"),
        item_id: text(from, "item_id"),
        name: text(from, "name"),
        item_type: text(from, "item_type"),
        rank: text(from, "rank_type").parse().unwrap_or_default(),
        time: text(from, "time"),
        free: false,
    })
}

// Reads one page of a HoYoverse banner. A page that isn't full is the last one.
fn hoyo_page(pool: &WishPool, data: &Value) -> Page {
    let list = data["list"].as_array().map(Vec::as_slice).unwrap_or_default();
    let who = |key: &str| list.first().map(|first| text(first, key)).unwrap_or_default();
    let wishes: Vec<Wish> = list.iter().filter_map(|one| wish(pool.codes[0], one)).collect();
    let next = wishes.last().map(|last| last.id.clone()).filter(|_| list.len() >= PAGE);
    Page { uid: who("uid"), lang: who("lang"), timezone: data["region_time_zone"].as_i64(), wishes, next }
}

// Returns a player's hours from UTC, which the first digit of an id tells for games that don't say it.
fn timezone_of(uid: &str) -> i64 {
    match uid.as_bytes().first() {
        Some(b'6') if uid.len() == 9 => -5,
        Some(b'7') if uid.len() == 9 => 1,
        _ => 8,
    }
}

// Reads a HoYoverse player's wishes with the newest link that still works.
async fn read_hoyo(
    app: &App,
    profile: &'static GameProfile,
    feed: &'static WishFeed,
    hoyo: &'static HoyoWishes,
) -> Result<Told, String> {
    let Install::Sophon(install) = profile.install else { return Err("This game has no wish history.".to_string()) };
    let known = known(&load_all(&folder(app, profile)));
    let mut problem = LINK_ENDED;
    for link in links(app, profile).await?.into_iter().take(LINKS_TRIED) {
        if link.biz != install.biz {
            problem = "That link is from another game or region.";
            continue;
        }
        let page = |pool, end_id: String| {
            let url = page_url(hoyo, pool, &link, &end_id);
            async move { Ok(hoyo_page(pool, &ask_patiently(url.map_err(Refusal::Other)?).await?)) }
        };
        match read_pools(feed, &known, page).await {
            Ok(told) => return Ok(told),
            Err(Refusal::Ended) => problem = LINK_ENDED,
            Err(Refusal::TooFast) => return Err("HoYoverse asks you to wait. Try again in a minute.".to_string()),
            Err(Refusal::Other(why)) => return Err(why),
        }
    }
    Err(problem.to_string())
}

// ------------ Kuro Games ------------
// The game writes its Convene page's link into its log. Kuro tells all of a banner's last six months at once, and gives
// a pull no id. Since version 3.4 each byte of the log is combined with one of two numbers, told by its lowest bit.

const LOG_KEYS: [u8; 2] = [0xEF, 0xA5];
const LOGS_READ: usize = 6;
const MAX_LOG: u64 = 256 * 1024 * 1024;

#[derive(Clone, PartialEq)]
struct KuroLink {
    china: bool,
    player: String,
    server: String,
    lang: String,
    banner: String,
    record: String,
}

// Reads a Convene link, whose words come after its page's name, or nothing when the text isn't one.
fn read_kuro_link(text: &str) -> Option<KuroLink> {
    let url = Url::parse(text).ok()?;
    let (page, words) = url.fragment()?.split_once('?')?;
    let part = |name: &str| {
        let mut words = form_urlencoded::parse(words.as_bytes());
        words.find(|(key, _)| key == name).map(|(_, value)| value.to_string()).filter(|value| !value.is_empty())
    };
    let player = part("player_id").filter(|player| page == "/record" && is_uid(player))?;
    Some(KuroLink {
        china: url.host_str()?.ends_with(".com"),
        player,
        server: part("svr_id")?,
        lang: part("lang").unwrap_or_else(|| "en".to_string()),
        banner: part("resources_id")?,
        record: part("record_id")?,
    })
}

// Finds the links of the newest log that has any, in the game's logs of its last few runs.
fn kuro_links(logs: &Path) -> Vec<KuroLink> {
    let files = std::fs::read_dir(logs).into_iter().flatten().flatten().filter_map(|file| {
        let (name, about) = (file.file_name().to_str()?.to_string(), file.metadata().ok()?);
        let wanted = name.starts_with("Client") && name.ends_with(".log") && about.len() <= MAX_LOG;
        wanted.then_some((about.modified().ok()?, file.path()))
    });
    let mut files: Vec<_> = files.collect();
    files.sort();
    let links = |path: &PathBuf| {
        let mut log = std::fs::read(path).ok()?;
        let plain = links_in(&log, read_kuro_link);
        if plain.is_empty() {
            log.iter_mut().for_each(|byte| *byte ^= LOG_KEYS[usize::from(*byte % 2)]);
            return Some(links_in(&log, read_kuro_link)).filter(|links| !links.is_empty());
        }
        Some(plain)
    };
    files.iter().rev().take(LOGS_READ).find_map(|(_, path)| links(path)).unwrap_or_default()
}

// Reads a banner's pulls, each with an id made of its time, its banner and its place among the pulls of that second.
fn kuro_page(pool: &WishPool, data: &Value) -> Page {
    let mut list: Vec<&Value> = data.as_array().into_iter().flatten().collect();
    let time = |one: Option<&&Value>| one.map(|one| text(one, "time")).unwrap_or_default();
    if time(list.first()) >= time(list.last()) {
        list.reverse();
    }
    let (mut second, mut place) = (String::new(), 0);
    let pulls = list.into_iter().filter_map(|one| {
        let time = text(one, "time");
        let digits: String = time.chars().filter(char::is_ascii_digit).collect();
        place = if digits == second { place + 1 } else { 0 };
        second.clone_from(&digits);
        (digits.len() == 14 && place < 100).then(|| Wish {
            id: format!("{digits}{:0>2}{place:02}", pool.codes[0]),
            pool: pool.codes[0].to_string(),
            banner: pool.codes[0].to_string(),
            item_id: text(one, "resourceId"),
            name: text(one, "name"),
            item_type: text(one, "resourceType"),
            rank: text(one, "qualityLevel").parse().unwrap_or_default(),
            time,
            ..Wish::default()
        })
    });
    Page { wishes: pulls.collect(), ..Page::default() }
}

// Asks Kuro for a banner's pulls, on its own server for the link's region.
async fn ask_kuro(link: KuroLink, pool: &WishPool) -> Result<Page, Refusal> {
    let url = format!("https://gmserver-api.aki-game2.{}/gacha/record/query", if link.china { "com" } else { "net" });
    let question = json!({ "playerId": link.player, "cardPoolId": link.banner, "recordId": link.record,
        "cardPoolType": pool.codes[0].parse::<u32>().unwrap_or_default(), "serverId": link.server,
        "languageCode": link.lang });
    let answer = ask(http::client().post(url).json(&question)).await?;
    match answer["code"].as_i64() {
        Some(0) => Ok(kuro_page(pool, &answer["data"])),
        Some(_) => Err(Refusal::Ended),
        None => Err(Refusal::Other(NO_ANSWER.to_string())),
    }
}

// Asks Kuro for the Chinese names of the highest pulls, from every banner that gave one.
async fn chinese_names(link: &KuroLink, feed: &'static WishFeed, pulls: &[Wish]) -> HashMap<String, String> {
    let gave = |pool: &&WishPool| pulls.iter().any(|pull| pull.pool == pool.codes[0] && pull.rank == feed.top_rank);
    let mut names = HashMap::new();
    for pool in feed.pools.iter().filter(gave) {
        tokio::time::sleep(BETWEEN_PAGES).await;
        match ask_kuro(KuroLink { lang: "zh-Hans".to_string(), ..link.clone() }, pool).await {
            Ok(page) => {
                let tops = page.wishes.into_iter().filter(|pull| pull.rank == feed.top_rank);
                names.extend(tops.map(|pull| (pull.item_id, pull.name)));
            }
            Err(_) => log::info!("[wishes] the Chinese names of {} could not be read", pool.name),
        }
    }
    names
}

// Reads a player's pulls in a Kuro game with the newest link that still works.
async fn read_kuro(app: &App, profile: &'static GameProfile, feed: &'static WishFeed) -> Result<Told, String> {
    let game = &app.backend().game;
    let root = game.resolve_install_root(profile.id, profile).await.ok_or("Install the game first.")?;
    let logs = root.join("Client").join("Saved").join("Logs");
    let links = host::spawn_blocking(move || kuro_links(&logs)).await.map_err(|e| e.to_string())?;
    let mut problem = NO_LINK;
    for link in links.into_iter().take(LINKS_TRIED) {
        problem = match read_pools(feed, &HashSet::new(), |pool, _| ask_kuro(link.clone(), pool)).await {
            Ok(told) if told.wishes.is_empty() => NOTHING,
            Ok(told) => {
                let names = chinese_names(&link, feed, &told.wishes).await;
                return Ok(Told { uid: link.player, lang: link.lang, timezone: Some(0), names, ..told });
            }
            Err(Refusal::Ended | Refusal::TooFast) => LINK_ENDED,
            Err(Refusal::Other(why)) => return Err(why),
        };
    }
    Err(problem.to_string())
}

// ------------ Gryphline ------------
// The game's web pages ask with a token that stays in their cache, and in older versions' log. It names nobody, so
// Gryphline is asked whose it is before its pulls are put with a player's.

const RECORDS: &str = "https://ef-webview.gryphline.com";
const ROLES: &str = "https://u8.gryphline.com/game/role/v1/query_role_list";

#[derive(Clone, PartialEq)]
struct Token {
    key: String,
    server: String,
    lang: String,
}

// Reads the token of one of Gryphline's history pages, or nothing when the text isn't the address of one.
fn read_token(text: &str) -> Option<Token> {
    let url = Url::parse(text).ok().filter(|url| url.host_str() == RECORDS.strip_prefix("https://"))?;
    let part = |names: [&str; 2]| {
        let mut words = url.query_pairs().filter(|(key, value)| names.contains(&key.as_ref()) && !value.is_empty());
        words.next().map(|(_, value)| value.to_string())
    };
    let lang = part(["lang", "language"]).unwrap_or_else(|| "en-us".to_string());
    Some(Token { key: part(["u8_token", "token"])?, server: part(["server", "server_id"])?, lang })
}

// Finds the tokens the game's web pages left, each once.
fn tokens(data: &Path) -> Vec<Token> {
    let cache = host::local_app_data().unwrap_or_default().join("PlatformProcess").join("Cache");
    let files = [data.join("sdklogs").join("HGWebview.log"), cache.join("data_1"), cache.join("data_2")];
    let mut found: Vec<Token> = Vec::new();
    for token in files.iter().filter_map(|file| std::fs::read(file).ok()).flat_map(|file| links_in(&file, read_token)) {
        if found.iter().all(|other| (&other.key, &other.server) != (&token.key, &token.server)) {
            found.push(token);
        }
    }
    found
}

// Returns Gryphline's answer, or why it refused.
fn granted(answer: &Value) -> Result<&Value, Refusal> {
    match answer["code"].as_i64().or(answer["status"].as_i64()) {
        Some(0) => Ok(&answer["data"]),
        Some(3 | 40100) => Err(Refusal::Ended),
        Some(code) => Err(Refusal::Other(format!("The game server declined the history request ({code})"))),
        None => Err(Refusal::Other(NO_ANSWER.to_string())),
    }
}

// Reads the id of the player's character on a server from the characters of a token.
fn role_on(server: &str, data: &Value) -> Option<String> {
    let role = data["roles"].as_array()?.iter().find(|role| text(role, "serverId") == server)?;
    Some(text(role, "roleId")).filter(|id| is_uid(id))
}

// Reads one page of an Endfield banner, leaving out the rows that give a present and not a pull.
fn gryphline_page(pool: &WishPool, data: &Value) -> Page {
    let list = data["list"].as_array().map(Vec::as_slice).unwrap_or_default();
    let either = |one: &Value, names: [&str; 2]| {
        let written = names.map(|name| text(one, name));
        written.into_iter().find(|text| !text.is_empty()).unwrap_or_default()
    };
    let pulls = list.iter().filter_map(|one| {
        let (id, item_id) = (text(one, "seqId"), either(one, ["charId", "weaponId"]));
        let rank = text(one, "rarity").parse().ok()?;
        id.parse::<u64>().ok().filter(|_| !item_id.is_empty())?;
        let at = jiff::Timestamp::from_millisecond(text(one, "gachaTs").parse().ok()?).ok()?;
        Some(Wish {
            id,
            pool: pool.codes[0].to_string(),
            banner: pool.codes[0].to_string(),
            banner_id: text(one, "poolId"),
            item_id,
            name: either(one, ["charName", "weaponName"]),
            item_type: text(one, "weaponType"),
            rank,
            time: at.strftime("%Y-%m-%d %H:%M:%S").to_string(),
            free: one["isFree"] == true,
        })
    });
    let next = list.last().map(|last| text(last, "seqId")).filter(|id| data["hasMore"] == true && !id.is_empty());
    Page { wishes: pulls.collect(), next, ..Page::default() }
}

// Asks Gryphline for one page of a banner.
async fn ask_gryphline(token: Token, pool: &WishPool, at: String) -> Result<Page, Refusal> {
    let mut url = Url::parse(RECORDS).map_err(|e| Refusal::Other(e.to_string()))?;
    url.set_path(pool.path.unwrap_or("/api/record/char"));
    url.query_pairs_mut().extend_pairs([("lang", &token.lang), ("token", &token.key), ("server_id", &token.server)]);
    if pool.path.is_none() {
        url.query_pairs_mut().append_pair("pool_type", pool.codes[0]);
    }
    if at != "0" {
        url.query_pairs_mut().append_pair("seq_id", &at);
    }
    let answer = ask(http::client().get(url)).await?;
    granted(&answer).map(|data| gryphline_page(pool, data))
}

// Returns whose token it is: who Gryphline says, else who played last when no other player's pulls are kept yet.
async fn owner(token: &Token, last: Option<String>, kept: &[History]) -> Result<Option<String>, Refusal> {
    let question = json!({ "token": token.key, "serverId": token.server });
    match ask(http::client().post(ROLES).json(&question)).await.and_then(|told| granted(&told).cloned()) {
        Ok(data) => Ok(role_on(&token.server, &data).or_else(|| guessed(last, kept))),
        Err(Refusal::Other(_)) => Ok(guessed(last, kept)),
        Err(why) => Err(why),
    }
}

// Takes who played last for the token's player, unless that could put two players' pulls together.
fn guessed(last: Option<String>, kept: &[History]) -> Option<String> {
    last.filter(|last| is_uid(last) && kept.iter().all(|history| history.uid == *last))
}

// Reads a player's pulls in a Gryphline game with a token that still works.
async fn read_gryphline(app: &App, profile: &'static GameProfile, feed: &'static WishFeed) -> Result<Told, String> {
    let Some(SignInPlace::LocalLow { data, registry, .. }) = profile.sign_in else { return Err(NO_LINK.to_string()) };
    let data = host::local_app_data_low().ok_or(NO_LINK)?.join(data);
    let kept = load_all(&folder(app, profile));
    let mut problem = NO_LINK;
    let tokens = host::spawn_blocking(move || tokens(&data)).await.map_err(|e| e.to_string())?;
    for token in tokens.into_iter().take(LINKS_TRIED) {
        let read = async {
            let uid = owner(&token, game_accounts::player_of(registry), &kept).await?;
            let uid = uid.ok_or_else(|| Refusal::Other("Peebify couldn't identify your account from the game server's \
                response".to_string()))?;
            let own: Vec<History> = kept.iter().filter(|history| history.uid == uid).cloned().collect();
            let page = |pool, at| ask_gryphline(token.clone(), pool, at);
            let told = read_pools(feed, &known(&own), page).await?;
            Ok(Told { uid, lang: token.lang.clone(), timezone: Some(0), ..told })
        };
        problem = match read.await {
            Ok(told) if told.wishes.is_empty() => NOTHING,
            Ok(told) => return Ok(told),
            Err(Refusal::Ended | Refusal::TooFast) => LINK_ENDED,
            Err(Refusal::Other(why)) => return Err(why),
        };
    }
    Err(problem.to_string())
}

// ------------ Reading New Wishes ------------

// Returns what tells the kept wishes of some players apart from new ones.
fn known(kept: &[History]) -> HashSet<Key> {
    kept.iter().flat_map(|history| &history.wishes).map(Wish::key).collect()
}

// Reads the player's new wishes with the game's own link and returns how many were new.
pub(crate) async fn read(app: &App, game_id: &str) -> Result<usize, String> {
    let (profile, feed) = wished(game_id)?;
    let told = match &feed.source {
        WishSource::Hoyo(hoyo) => read_hoyo(app, profile, feed, hoyo).await?,
        WishSource::Kuro => read_kuro(app, profile, feed).await?,
        WishSource::Gryphline => read_gryphline(app, profile, feed).await?,
    };
    if told.wishes.is_empty() {
        return Err(NOTHING.to_string());
    }
    if !is_uid(&told.uid) {
        return Err(NO_ANSWER.to_string());
    }
    let folder = folder(app, profile);
    let mut history = load(&folder, &told.uid)?;
    history.timezone = told.timezone.unwrap_or_else(|| timezone_of(&told.uid));
    history.lang = told.lang;
    history.names.extend(told.names);
    history.updated_at = crate::backend::now_ms();
    let added = history.merge(told.wishes);
    save(&folder, &history)?;
    log::info!("[wishes] {added} new wishes for {}", profile.id);
    Ok(added)
}

// ------------ UIGF ------------
// The format wish trackers share, version 4: one file with a list of players for each game.

const UIGF_VERSION: &str = "v4.1";

// Returns how a game's wishes are written in UIGF, which only HoYoverse's are.
fn uigf_of(feed: &'static WishFeed) -> Result<&'static HoyoWishes, String> {
    match &feed.source {
        WishSource::Hoyo(hoyo) => Ok(hoyo),
        _ => Err("This game doesn't support transferring history by file".to_string()),
    }
}

// Tells whether a game's wishes can be moved in and out as a file.
pub(crate) fn moves(feed: &'static WishFeed) -> bool {
    uigf_of(feed).is_ok()
}

// Returns one player's wishes as a UIGF file.
fn to_uigf(hoyo: &HoyoWishes, history: &History, now: i64) -> Value {
    let one = |wish: &Wish| {
        let mut out = Map::new();
        let banner = if hoyo.uigf_pool == "gacha_type" { &wish.pool } else { &wish.banner };
        out.insert("gacha_type".into(), json!(banner));
        out.insert(hoyo.uigf_pool.into(), json!(wish.pool));
        for (key, value) in [("gacha_id", &wish.banner_id), ("item_id", &wish.item_id), ("name", &wish.name)] {
            out.insert(key.into(), json!(value));
        }
        out.insert("item_type".into(), json!(wish.item_type));
        out.insert("rank_type".into(), json!(wish.rank.to_string()));
        out.insert("count".into(), json!("1"));
        out.insert("time".into(), json!(wish.time));
        out.insert("id".into(), json!(wish.id));
        Value::Object(out)
    };
    let list: Vec<Value> = history.wishes.iter().map(one).collect();
    let mut file = json!({ "info": { "export_timestamp": now / 1000, "export_app": "Peebify Launcher",
        "export_app_version": host::VERSION, "version": UIGF_VERSION } });
    file[hoyo.uigf] =
        json!([{ "uid": history.uid, "timezone": history.timezone, "lang": history.lang, "list": list }]);
    file
}

// Reads a game's players from a UIGF file, refusing one that has none.
fn from_uigf(feed: &'static WishFeed, file: &Value) -> Result<Vec<History>, String> {
    let hoyo = uigf_of(feed)?;
    let pool = |from: &Value| {
        let written = [text(from, hoyo.uigf_pool), text(from, "gacha_type")];
        feed.pools.iter().find(|pool| written.iter().any(|code| pool.codes.contains(&code.as_str())))
    };
    let read = |from: &Value| {
        let uid = text(from, "uid");
        let list = from["list"].as_array()?;
        let mut history = History { lang: text(from, "lang"), ..History::default() };
        history.timezone = from["timezone"].as_i64().unwrap_or_else(|| timezone_of(&uid));
        history.uid = uid;
        history.merge(list.iter().filter_map(|one| wish(pool(one)?.codes[0], one)).collect());
        (is_uid(&history.uid) && !history.wishes.is_empty()).then_some(history)
    };
    let players: Vec<History> = file[hoyo.uigf].as_array().into_iter().flatten().filter_map(read).collect();
    if players.is_empty() {
        return Err("This file has no wishes for the selected game, choose a UIGF 4 file with this game's \
                    history".to_string());
    }
    Ok(players)
}

// Adds the wishes from a UIGF file the player picks, and returns how many were new, or nothing when they cancel.
pub(crate) async fn import(app: &App, game_id: &str) -> Result<Option<usize>, String> {
    let (profile, feed) = wished(game_id)?;
    uigf_of(feed)?;
    let pick = dialog::Pick { title: "UIGF 4".into(), filters: &[("UIGF", &["json"])], ..Default::default() };
    let Some(path) = dialog::pick_file(pick).await? else { return Ok(None) };
    let folder = folder(app, profile);
    let work = move || {
        if std::fs::metadata(&path).map_err(|e| e.to_string())?.len() > MAX_IMPORT {
            return Err("That file is too large.".to_string());
        }
        let bytes = std::fs::read(&path).map_err(|e| e.to_string())?;
        let file = serde_json::from_slice(&bytes).map_err(|_| "That file isn't a UIGF file.".to_string())?;
        let mut added = 0;
        for told in from_uigf(feed, &file)? {
            let mut history = load(&folder, &told.uid)?;
            if history.wishes.is_empty() {
                (history.timezone, history.lang) = (told.timezone, told.lang);
            }
            added += history.merge(told.wishes);
            history.updated_at = crate::backend::now_ms();
            save(&folder, &history)?;
        }
        Ok(Some(added))
    };
    host::spawn_blocking(work).await.map_err(|e| e.to_string())?
}

// Writes one player's wishes as a UIGF file in the Downloads folder and shows it there.
pub(crate) fn export(app: &App, game_id: &str, uid: &str) -> Result<(), String> {
    let (profile, feed) = wished(game_id)?;
    let hoyo = uigf_of(feed)?;
    if !is_uid(uid) {
        return Err("Pick a player first.".to_string());
    }
    let history = load(&folder(app, profile), uid)?;
    let to = host::downloads_dir().ok_or("Peebify couldn't find your Downloads folder")?;
    let path = to.join(format!("peebify-wishes-{}-{uid}.json", profile.id));
    let file = to_uigf(hoyo, &history, crate::backend::now_ms());
    fs_util::write_atomic(&path, file.to_string().as_bytes()).map_err(|e| format!("{}: {e}", path.display()))?;
    process::reveal(&path)
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use super::*;

    fn feed(id: &str) -> &'static WishFeed {
        wished(id).unwrap().1
    }

    fn hoyo(id: &str) -> &'static HoyoWishes {
        uigf_of(feed(id)).unwrap()
    }

    fn raw(id: u64, rank: u8) -> Value {
        json!({ "uid": "700000001", "gacha_type": "301", "item_id": "", "count": "1", "time": "2026-12-01 10:00:00",
            "name": format!("Item {id}"), "lang": "en-us", "item_type": "Character", "rank_type": rank.to_string(),
            "id": id.to_string() })
    }

    fn wishes(from: std::ops::RangeInclusive<u64>, top: &[u64]) -> Vec<Wish> {
        from.map(|id| wish("301", &raw(id, if top.contains(&id) { 5 } else { 3 })).unwrap()).collect()
    }

    fn block_on<F: std::future::Future>(task: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(task)
    }

    #[test]
    fn a_banner_counts_since_its_last_top_wish() {
        let mut history = History::default();
        history.merge(wishes(1..=100, &[30, 90]));
        let shown = player(feed("genshin"), &history, &Book::default());
        assert_eq!(shown.pools.len(), 1, "unused banners are left out");
        let pool = &shown.pools[0];
        assert_eq!((pool.name, pool.total, pool.since_top, pool.limit), ("character", 100, 10, 90));
        assert_eq!(pool.tops.iter().map(|top| top.took).collect::<Vec<_>>(), [60, 30], "the newest comes first");
        assert_eq!(pool.average(), Some(45.0));
        assert_eq!(WishCount::default().average(), None);
    }

    #[test]
    fn merging_adds_each_wish_once_and_fills_in_names() {
        let mut history = History::default();
        let nameless = |mut wish: Wish| {
            wish.name.clear();
            wish
        };
        assert_eq!(history.merge(wishes(5..=9, &[]).into_iter().map(nameless).collect()), 5);
        assert_eq!(history.merge(wishes(3..=6, &[])), 2);
        let ids: Vec<&str> = history.wishes.iter().map(|wish| wish.id.as_str()).collect();
        assert_eq!(ids, ["3", "4", "5", "6", "7", "8", "9"]);
        assert_eq!((history.wishes[2].name.as_str(), history.wishes[6].name.as_str()), ("Item 5", ""));
    }

    #[test]
    fn a_banner_is_read_until_a_kept_wish_or_its_end() {
        let pool = &feed("genshin").pools[0];
        let page = |end_id: String| {
            let from: u64 = if end_id == "0" { 51 } else { end_id.parse().unwrap() };
            let list: Vec<Value> = (1..from).rev().take(PAGE).map(|id| raw(id, 3)).collect();
            std::future::ready(Ok(hoyo_page(pool, &json!({ "list": list }))))
        };
        let mut told = Told::default();
        block_on(read_pool(&HashSet::new(), &mut told, page)).unwrap();
        assert_eq!((told.wishes.len(), told.uid.as_str()), (50, "700000001"));
        let mut told = Told::default();
        let met = HashSet::from([("301".to_string(), "45".to_string())]);
        block_on(read_pool(&met, &mut told, page)).unwrap();
        assert_eq!(told.wishes.len(), PAGE, "the first page already meets a kept wish");
        let mut told = Told::default();
        let other = HashSet::from([("302".to_string(), "45".to_string())]);
        block_on(read_pool(&other, &mut told, page)).unwrap();
        assert_eq!(told.wishes.len(), 50, "another banner's wish with the same id doesn't end it");
        let refused = |_: String| std::future::ready(Err(Refusal::Ended));
        assert_eq!(block_on(read_pool(&HashSet::new(), &mut Told::default(), refused)), Err(Refusal::Ended));
    }

    #[test]
    fn links_are_found_in_a_cache_newest_first_and_each_once() {
        let link = |key: &str| {
            format!("https://gs.hoyoverse.com/genshin/index.html?authkey_ver=1&region=os_euro&authkey={key}\
                &lang=en&game_biz=hk4e_global#/log")
        };
        let mut cache = vec![0u8; 40];
        for part in [&link("old%2Bone"), "https://example.com/a.js", &link("new"), &link("new")] {
            cache.extend_from_slice(part.as_bytes());
            cache.extend_from_slice(&[0, 0, 7]);
        }
        let found = links_in(&cache, read_link);
        assert_eq!(found.iter().map(|link| link.key.as_str()).collect::<Vec<_>>(), ["new", "old+one"]);
        assert_eq!((found[0].biz.as_str(), found[0].region.as_str()), ("hk4e_global", "os_euro"));
        assert!(links_in(b"https://", read_link).is_empty() && links_in(&[], read_link).is_empty());
        assert!(read_link("https://a.b/?game_biz=hk4e_global").is_none() && read_link("hello").is_none());
    }

    #[test]
    fn the_key_only_goes_to_hoyoverse() {
        let link = read_link("https://evil.example/?authkey=k&game_biz=hkrpg_global&region=r").unwrap();
        for pool in feed("hsr").pools {
            let url = page_url(hoyo("hsr"), pool, &link, "0").unwrap();
            assert_eq!(url.host_str(), Some("public-operation-hkrpg-sg.hoyoverse.com"));
        }
        let china = Link { biz: "nap_cn".into(), ..link };
        let url = page_url(hoyo("zzz"), &feed("zzz").pools[0], &china, "7").unwrap();
        assert_eq!(url.host_str(), Some("public-operation-nap.mihoyo.com"));
        assert!(url.query().unwrap().contains("real_gacha_type=2&") && url.as_str().ends_with("end_id=7"));
    }

    #[test]
    fn refusals_are_told_apart() {
        assert_eq!(answered(json!({ "retcode": -101 })), Err(Refusal::Ended));
        assert_eq!(answered(json!({ "retcode": -110 })), Err(Refusal::TooFast));
        assert!(matches!(answered(json!({ "retcode": -111 })), Err(Refusal::Other(_))));
        assert!(matches!(answered(json!([])), Err(Refusal::Other(_))));
    }

    #[test]
    fn uigf_files_go_out_and_come_back_the_same() {
        for id in ["genshin", "hsr", "zzz"] {
            let feed = feed(id);
            let (uid, lang) = ("700000001".to_string(), "en-us".to_string());
            let mut history = History { uid, lang, timezone: 1, ..History::default() };
            let code = feed.pools[0].codes[0];
            let mut kept = wishes(1..=30, &[7]);
            for wish in &mut kept {
                (wish.pool, wish.banner) = (code.to_string(), code.to_string());
            }
            history.merge(kept);
            let file = to_uigf(hoyo(id), &history, 5000);
            assert_eq!(file["info"]["export_timestamp"], 5);
            assert_eq!(from_uigf(feed, &file).unwrap(), [history], "{id}");
        }
        assert!(from_uigf(feed("hsr"), &json!({ "info": {}, "hk4e": [] })).is_err());
        let second_banner = json!({ "hk4e": [{ "uid": "700000001", "list": [{ "gacha_type": "400", "id": "5" }] }] });
        assert_eq!(from_uigf(feed("genshin"), &second_banner).unwrap()[0].wishes[0].pool, "301");
        let path = json!({ "hk4e": [{ "uid": "..\\up", "list": [raw(1, 3)] }] });
        assert!(from_uigf(feed("genshin"), &path).is_err(), "a player's id names a file");
    }

    #[test]
    fn wishes_are_kept_in_a_file_of_their_own() {
        let dir = std::env::temp_dir().join(format!("peebify-wishes-{}", uuid::Uuid::new_v4()));
        let mut history = load(&dir, "700000001").unwrap();
        assert!(history.wishes.is_empty() && load_all(&dir).is_empty());
        history.merge(wishes(1..=3, &[]));
        save(&dir, &history).unwrap();
        assert_eq!(load_all(&dir), [history]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn free_pulls_and_banners_apart_dont_move_each_others_count() {
        let pull = |id: u64, rank: u8, banner: &str, free: bool| Wish {
            id: id.to_string(),
            banner_id: banner.to_string(),
            name: format!("Item {id}"),
            rank,
            free,
            ..Wish::default()
        };
        let counted = |pool: &str, pulls: &[Wish]| {
            let pool = feed("endfield").pools.iter().find(|one| one.name == pool).unwrap();
            let own = |pull: &Wish| Wish { pool: pool.codes[0].to_string(), ..pull.clone() };
            let history = History { wishes: pulls.iter().map(own).collect(), ..History::default() };
            count(feed("endfield"), pool, &history, &Book::default()).unwrap()
        };
        let pulls = [pull(1, 4, "a", false), pull(2, 6, "a", true), pull(3, 4, "b", false), pull(4, 6, "b", false)];
        let operator = counted("operator", &[&pulls[..], &[pull(5, 4, "b", false)]].concat());
        assert_eq!((operator.total, operator.since_top), (5, 1));
        assert_eq!(operator.tops.iter().map(|top| top.took).collect::<Vec<_>>(), [3, 0], "a free one took none");
        assert_eq!(operator.average(), Some(3.0));
        let arsenal = counted("arsenal", &[pulls[0].clone(), pulls[2].clone(), pull(6, 4, "b", false)]);
        assert_eq!((arsenal.since_top, arsenal.limit), (2, 40), "each issue counts by itself");
        assert_eq!(arsenal.worth, Some(("endfield-arsenal", 3 * 198)));
        assert_eq!((operator.worth, operator.next), (Some(("endfield-coin", 4 * 500)), Next::Odds("50/50")));
    }

    #[test]
    fn a_lost_chance_makes_the_next_one_sure() {
        let book = Book::open("hsr", PathBuf::new());
        let counted = |pool: &str, tops: &[(&str, &str)]| {
            let pool = feed("hsr").pools.iter().find(|one| one.name == pool).unwrap();
            let pull = |(at, (name, day)): (usize, &(&str, &str))| Wish {
                id: at.to_string(),
                pool: pool.codes[0].to_string(),
                name: name.to_string(),
                time: format!("{day} 10:00:00"),
                rank: 5,
                ..Wish::default()
            };
            let history = History { wishes: tops.iter().enumerate().map(pull).collect(), ..History::default() };
            count(feed("hsr"), pool, &history, &book).unwrap()
        };
        let day = "2026-12-01";
        let lost = |found: &WishCount| found.tops.iter().rev().map(|top| top.lost).collect::<Vec<_>>();
        let won = |won: u32, of: u32| Some(Won { odds: "50/50", won, of });
        let found = counted("character", &[("Acheron", day), ("姬子", day), ("Kafka", day), ("Bailu", day)]);
        assert_eq!(lost(&found), [false, true, false, true], "a sure one is no chance won");
        assert_eq!((found.won, found.next), (won(1, 3), Next::Sure));
        assert!(found.tops.iter().all(|top| top.picture.is_some()));
        let found = counted("character", &[("Seele", "2024-01-01"), ("Seele", day)]);
        assert_eq!((lost(&found), found.won, found.next), (vec![false, false], won(1, 1), Next::Untold));
        let found = counted("character", &[("Himeko", day), ("Seele", day)]);
        assert_eq!((found.won, found.next), (won(0, 1), Next::Odds("50/50")), "after a loss it was the featured one");
        assert_eq!(counted("standard", &[("Bailu", day)]).next, Next::Any);
        assert_eq!(counted("lightCone", &[("Moment of Victory", day)]).next, Next::Sure);
    }

    #[test]
    fn a_pull_is_found_by_its_name_its_number_or_its_chinese_name() {
        let book = Book::open("wuwa", PathBuf::new());
        let mut history = History::default();
        let mut seen = |id: &str, name: &str, chinese: &str| {
            let (item_id, name) = (id.to_string(), name.to_string());
            history.wishes = vec![Wish { pool: "1".into(), item_id, name, rank: 5, ..Wish::default() }];
            history.names.insert(id.into(), chinese.into());
            count(feed("wuwa"), &feed("wuwa").pools[0], &history, &book).unwrap()
        };
        assert!(seen("", "Verina", "").tops[0].picture.is_some() && seen("1503", "ヴェリーナ", "").tops[0].lost);
        assert!(seen("21020026", "Red Spring", "").tops[0].picture.is_some());
        assert!(seen("9999", "Somebody", "").tops[0].picture.is_none());
        let found = seen("9999", "Somebody", "维里奈");
        assert!(found.tops[0].picture.is_some() && found.tops[0].lost && found.next == Next::Sure);
        assert_eq!((found.second_within(), WishCount { since_second: 4, ..found }.second_within()), (9, 6));
    }

    #[test]
    fn convene_links_are_found_in_plain_and_scrambled_logs() {
        let logs = std::env::temp_dir().join(format!("peebify-logs-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&logs).unwrap();
        assert!(kuro_links(&logs).is_empty());
        let line = |home: &str, record: &str| {
            format!("[2026.12.24-10.00.00]{{\"url\":\"https://aki-gm-resources{home}/aki/gacha/index.html#/record\
                ?svr_id=s1&player_id=700000001&lang=en&gacha_id=4&gacha_type=1&svr_area=global&record_id={record}\
                &resources_id=r1&platform=PC\",\"x\":1}}\n")
        };
        let global = |record: &str| line("-oversea.aki-game.net", record);
        std::fs::write(logs.join("Client-backup-1.log"), global("older")).unwrap();
        assert_eq!(kuro_links(&logs)[0].record, "older");
        let scramble = |b: u8| (0..=255).find(|x: &u8| x ^ LOG_KEYS[usize::from(x % 2)] == b).unwrap();
        let text = format!("{}{}https://example.com/a#/record?player_id=1\n", global("first"), global("last"));
        std::fs::write(logs.join("Client.log"), text.bytes().map(scramble).collect::<Vec<_>>()).unwrap();
        let later = std::time::SystemTime::now() + Duration::from_secs(60);
        std::fs::File::options().write(true).open(logs.join("Client.log")).unwrap().set_modified(later).unwrap();
        let found = kuro_links(&logs);
        assert_eq!(found.iter().map(|link| link.record.as_str()).collect::<Vec<_>>(), ["last", "first"]);
        let link = &found[0];
        assert_eq!((link.player.as_str(), link.server.as_str(), link.banner.as_str()), ("700000001", "s1", "r1"));
        assert!(!link.china && links_in(line(".aki-game.com", "x").as_bytes(), read_kuro_link)[0].china);
        std::fs::remove_dir_all(&logs).unwrap();
    }

    #[test]
    fn convenes_get_the_same_ids_whichever_way_they_are_told() {
        let pool = &feed("wuwa").pools[0];
        let row = |time: &str, name: &str, rank: u8| {
            json!({ "cardPoolType": "Featured", "resourceId": 1101, "qualityLevel": rank, "resourceType": "Resonator",
                "name": name, "count": 1, "time": time })
        };
        let (early, late) = ("2026-12-01 10:00:00", "2026-12-02 09:30:05");
        let oldest_first = vec![row(early, "A", 3), row(late, "B", 4), row(late, "C", 5)];
        let newest_first: Vec<Value> = oldest_first.iter().rev().cloned().collect();
        let told = kuro_page(pool, &json!(newest_first));
        assert_eq!(told.wishes, kuro_page(pool, &json!(oldest_first)).wishes);
        let ids: Vec<&str> = told.wishes.iter().map(|wish| wish.id.as_str()).collect();
        assert_eq!(ids, ["202612011000000100", "202612020930050100", "202612020930050101"]);
        assert_eq!((told.wishes[2].name.as_str(), told.wishes[2].rank, told.next), ("C", 5, None));
        let mut history = History::default();
        assert_eq!((history.merge(told.wishes.clone()), history.merge(told.wishes)), (3, 0));
        assert!(kuro_page(pool, &json!([])).wishes.is_empty() && kuro_page(pool, &json!(null)).wishes.is_empty());
    }

    #[test]
    fn endfield_pages_leave_presents_out_but_go_on_from_them() {
        let row = |id: &str, more: Value| {
            let mut row = json!({ "seqId": id, "gachaTs": "1766570400000", "poolId": "special_1", "rarity": 6 });
            row.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
            row
        };
        let list = [
            row("12", json!({ "charId": "chr_1", "charName": "Laevatain", "isFree": true })),
            row("11", json!({ "weaponId": "wpn_1", "weaponName": "Blade", "weaponType": "E_Sword" })),
            json!({ "seqId": "10", "gachaTs": "1766570400000", "kind": "gift", "nameText": "Book" }),
        ];
        let page = gryphline_page(&feed("endfield").pools[0], &json!({ "list": list, "hasMore": true }));
        let told: Vec<_> = page.wishes.iter().map(|wish| (wish.id.as_str(), wish.name.as_str(), wish.free)).collect();
        assert_eq!(told, [("12", "Laevatain", true), ("11", "Blade", false)]);
        assert_eq!((page.wishes[0].time.as_str(), page.wishes[0].rank), ("2025-12-24 10:00:00", 6));
        assert_eq!(page.next.as_deref(), Some("10"));
        let last = gryphline_page(&feed("endfield").pools[0], &json!({ "list": list, "hasMore": false }));
        assert_eq!(last.next, None);
    }

    #[test]
    fn a_token_is_only_put_with_the_player_it_belongs_to() {
        let page = "https://ef-webview.gryphline.com/page/gacha_char?u8_token=a%2Bb&server=3&lang=en-us";
        let token = read_token(page).unwrap();
        assert_eq!((token.key.as_str(), token.server.as_str(), token.lang.as_str()), ("a+b", "3", "en-us"));
        let asked = "https://ef-webview.gryphline.com/api/record/char?lang=ja-jp&token=c&server_id=2";
        assert_eq!(read_token(asked).unwrap().server, "2");
        assert!(read_token("https://ef-webview.gryphline.com/page/gate_bulletin?u8_token=a").is_none());
        assert!(read_token("https://evil.example/?u8_token=a&server=3").is_none());

        let numbers = json!({ "serverId": 3, "roleId": 1000000003_u64 });
        let roles = json!({ "roles": [{ "serverId": "2", "roleId": "1000000002" }, numbers] });
        assert_eq!(role_on("3", &roles).as_deref(), Some("1000000003"));
        assert_eq!((role_on("4", &roles), role_on("3", &json!({}))), (None, None));
        let kept = [History { uid: "1000000002".into(), ..History::default() }];
        let last = |uid: &str| Some(uid.to_string());
        assert_eq!(guessed(last("1000000003"), &[]).as_deref(), Some("1000000003"));
        assert!(guessed(last("1000000002"), &kept).is_some());
        assert!(guessed(last("1000000003"), &kept).is_none(), "it could be the kept player's token");
        assert_eq!(granted(&json!({ "status": 3, "msg": "no" })), Err(Refusal::Ended));
        assert_eq!(granted(&json!({ "code": 40100, "msg": "no", "data": {} })), Err(Refusal::Ended));
        assert!(matches!(granted(&json!({ "code": 40000 })), Err(Refusal::Other(_))));
    }

    #[test]
    fn a_web_cache_is_read_while_the_game_holds_it() {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE};
        use windows_sys::Win32::Storage::FileSystem::{DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE};

        let data = std::env::temp_dir().join(format!("peebify-cache-{}", uuid::Uuid::new_v4()));
        let folder = data.join("webCaches").join("2.58.0.0").join("Cache").join("Cache_Data");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("data_2"), b"kept").unwrap();
        let access = GENERIC_READ | GENERIC_WRITE | DELETE;
        let mut like_the_game = std::fs::OpenOptions::new();
        like_the_game.access_mode(access).share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE);
        let held = like_the_game.open(folder.join("data_2")).unwrap();
        assert_eq!(newest_cache(&data).as_deref(), Some(&b"kept"[..]));
        drop(held);
        std::fs::remove_dir_all(&data).unwrap();
    }
}
