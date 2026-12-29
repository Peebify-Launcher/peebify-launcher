// ------------ GameBanana Mods ------------
// Talks to the GameBanana API so the Mods page can browse, search, preview, download and update mods for a game.
// Search and feed results are cached for a few minutes, and anything marked NSFW is hidden unless a setting allows it.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use serde_json::{json, Value};

use crate::backend::library::game_profiles::{self, GameProfile, ModKind};
use crate::backend::system::host::{self, App};
use crate::backend::system::{fs_util, http};

const API: &str = "https://gamebanana.com/apiv11";

const CLEAN_AV_RESULT: &str = "clean";

const API_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

// Tells whether a GameBanana reply status is worth retrying: rate limits and server errors.
fn retryable_status(status: u16) -> bool {
    status == 429 || (500..600).contains(&status)
}

// Tells whether a request error is GameBanana refusing the request as bad.
fn is_bad_request(error: &str) -> bool {
    error == "GameBanana returned HTTP 400"
}

// Fetches a GameBanana API address as JSON, retrying busy or failing servers a few times.
async fn get_json(url: &str) -> Result<Value, String> {
    http::with_retry(
        || async {
            let response = http::client()
                .get(url)
                .header("Accept", "application/json")
                .timeout(API_TIMEOUT)
                .send()
                .await
                .map_err(|e| format!("Request error: {e}"))?;
            let status = response.status().as_u16();
            if status != 200 {
                let error = format!("GameBanana returned HTTP {status}");
                return if retryable_status(status) { Err(error) } else { Ok(Err(error)) };
            }
            let body = http::read_capped(response, url).await?;
            if body.iter().all(u8::is_ascii_whitespace) {
                return Err("GameBanana sent back an empty response".to_string());
            }
            serde_json::from_slice(&body).map(Ok).map_err(|e| format!("Invalid JSON from GameBanana: {e}"))
        },
        3,
        400,
        "GameBanana request",
    )
    .await?
}

// Tells whether the setting to show NSFW mods is on.
fn nsfw_allowed(app: &App) -> bool {
    app.backend().config.get("behavior.showNsfwMods") == Value::Bool(true)
}

// Tells whether GameBanana marks a mod record with content ratings.
fn is_nsfw(record: &Value) -> bool {
    record.get("_bHasContentRatings").and_then(Value::as_bool).unwrap_or(false)
}

// Returns a record's preview media list in either of the layouts GameBanana uses.
fn preview_media(record: &Value) -> &[Value] {
    let Some(media) = record.get("_aPreviewMedia") else {
        return &[];
    };
    media.as_array().or_else(|| media.get("_aImages").and_then(Value::as_array)).map(Vec::as_slice).unwrap_or_default()
}

// Returns the address of a record's first preview picture at the largest listed size.
fn preview_url(record: &Value) -> Option<String> {
    let first = preview_media(record).first()?;
    let base = first.get("_sBaseUrl").and_then(Value::as_str)?;
    let file = ["_sFile530", "_sFile220", "_sFile100", "_sFile"]
        .iter()
        .find_map(|key| first.get(*key).and_then(Value::as_str))?;
    Some(format!("{}/{}", base.trim_end_matches('/'), file))
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct GameBananaMod {
    pub id: i64,
    pub name: String,
    pub profile_url: Option<String>,
    pub version: Option<String>,
    pub updated_at: Option<f64>,
    pub likes: f64,
    pub views: f64,
    pub category: Option<String>,
    pub submitter: Option<String>,
    pub thumbnail_url: Option<String>,
}

// Returns a text field of a GameBanana record, if it has one.
fn text(record: &Value, key: &str) -> Option<String> {
    record.get(key).and_then(Value::as_str).map(str::to_string)
}

// Returns a GameBanana id field as a whole number, zero when it has none.
fn id_of(record: &Value) -> i64 {
    record.get("_idRow").and_then(Value::as_u64).map_or(0, |id| id as i64)
}

// Returns a time field of a GameBanana record in seconds, if it has one.
fn stamp(record: &Value, key: &str) -> Option<f64> {
    record.get(key).and_then(Value::as_u64).map(|at| at as f64)
}

// Turns a GameBanana mod record into the fields the Mods page shows on a card.
fn flatten_record(record: &Value) -> GameBananaMod {
    let category = record.get("_aSubCategory").or_else(|| record.get("_aRootCategory"));
    GameBananaMod {
        id: id_of(record),
        name: text(record, "_sName").unwrap_or_default(),
        profile_url: text(record, "_sProfileUrl"),
        version: text(record, "_sVersion"),
        updated_at: stamp(record, "_tsDateUpdated"),
        likes: number(record, "_nLikeCount") as f64,
        views: number(record, "_nViewCount") as f64,
        category: category.and_then(|c| text(c, "_sName")),
        submitter: record.get("_aSubmitter").and_then(|s| text(s, "_sName")),
        thumbnail_url: preview_url(record),
    }
}

// ------------ GameBanana Browsing ------------
// The mod feed, search and category lists with their paging and caching, one mod's page, and the preview pictures
// of mods already installed.

// ------------ Browsing And Search ------------
// The mod feed, search and category lists, including the paging and caching that stop the page from jumping around.
const MAX_PER_PAGE: u64 = 50;

const RAW_PER_PAGE: u64 = 50;

const SEARCH_PER_PAGE: u64 = 15;

const SEARCH_MAX_FETCHES: u64 = 10;

const NAME_MAX_FETCHES: u64 = 6;

const SEARCH_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(300);

const SEARCH_CACHE_ENTRIES: usize = 8;

const UPDATE_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(60 * 60);

const THUMBNAIL_PARALLELISM: usize = 4;

const UPDATE_PARALLELISM: usize = 6;

const MULTI_CHUNK: usize = 50;

const THUMBNAIL_PROPERTIES: &str = "_idRow,_aPreviewMedia";

const MAX_RAW_FETCHES_PER_REQUEST: u64 = 8;

const FEED_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(300);

const FEED_CACHE_ENTRIES: usize = 8;

const CATEGORY_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(60 * 60);

// Returns GameBanana's sort name for a page sort choice, newest first by default.
fn sort_alias(sort: &str) -> &'static str {
    match sort {
        "updated" => "Generic_LatestModified",
        "likes" => "Generic_MostLiked",
        "views" => "Generic_MostViewed",
        "downloads" => "Generic_MostDownloaded",
        _ => "Generic_Newest",
    }
}

// Returns the total record count from a GameBanana reply, if it has one.
fn record_count(json: &Value) -> Option<u64> {
    json.get("_aMetadata").and_then(|m| m.get("_nRecordCount")).and_then(Value::as_u64)
}

// Returns the records of a GameBanana reply, empty when it has none.
fn records(json: &Value) -> &[Value] {
    json.get("_aRecords").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default()
}

// Returns how many pages a GameBanana reply spans, at least one.
fn page_count(json: &Value, per_page: u64) -> u64 {
    let per_page = json
        .get("_aMetadata")
        .and_then(|m| m.get("_nPerpage"))
        .and_then(Value::as_u64)
        .filter(|n| *n > 0)
        .unwrap_or(per_page);
    record_count(json).map(|r| r.div_ceil(per_page).max(1)).unwrap_or(1)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum GameBananaSort {
    Relevance,
    #[default]
    New,
    Updated,
    Likes,
    Views,
    Downloads,
}

impl GameBananaSort {
    // Returns the sort's name as the feed and search code compare it.
    pub fn as_str(self) -> &'static str {
        match self {
            GameBananaSort::Relevance => "relevance",
            GameBananaSort::New => "new",
            GameBananaSort::Updated => "updated",
            GameBananaSort::Likes => "likes",
            GameBananaSort::Views => "views",
            GameBananaSort::Downloads => "downloads",
        }
    }
}

impl std::str::FromStr for GameBananaSort {
    type Err = ();

    // Reads a sort from its name, refusing a name it does not know.
    fn from_str(value: &str) -> Result<GameBananaSort, ()> {
        let all = [
            GameBananaSort::Relevance,
            GameBananaSort::New,
            GameBananaSort::Updated,
            GameBananaSort::Likes,
            GameBananaSort::Views,
            GameBananaSort::Downloads,
        ];
        all.into_iter().find(|sort| sort.as_str() == value).ok_or(())
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct FeedQuery {
    pub page: u32,
    pub sort: GameBananaSort,
    pub query: String,
    pub category: Option<i64>,
    pub per_page: u32,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct FeedPage {
    pub mods: Vec<GameBananaMod>,
    pub total_pages: f64,
    pub has_more: bool,
    pub matches: f64,
    pub total_matches: f64,
    pub truncated: bool,
    pub hidden: f64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct GameBananaCategory {
    pub id: i64,
    pub name: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct GameBananaCategories {
    pub all: Vec<GameBananaCategory>,
    pub characters: Vec<GameBananaCategory>,
}

struct Query {
    gb_id: u64,
    sort: String,
    query: String,
    category: Option<u64>,
}

impl Query {
    // Tells whether the query is a text search rather than a plain feed.
    fn searching(&self) -> bool {
        !self.query.is_empty()
    }

    // Returns the GameBanana search address for one page of results.
    fn search_url(&self, page: u64) -> String {
        format!(
            "{API}/Util/Search/Results?_sSearchString={}&_idGameRow={}&_sModelName=Mod&_nPage={page}",
            urlencode(&self.query),
            self.gb_id
        )
    }

    // Returns the mod index address for one page, with the sort and any category filter.
    fn url(&self, page: u64, per_page: u64) -> String {
        let mut u = format!(
            "{API}/Mod/Index?_nPage={page}&_nPerpage={per_page}\
             &_aFilters%5BGeneric_Game%5D={}&_sSort={}",
            self.gb_id,
            sort_alias(&self.sort)
        );
        if let Some(id) = self.category {
            u.push_str(&format!("&_aFilters%5BGeneric_Category%5D={id}"));
        }
        u
    }

    // Returns the mod index address for one page of the mods whose name has a text in it, most liked first.
    fn name_url(&self, text: &str, page: u64) -> String {
        let (sort, query) = ("likes".to_string(), String::new());
        let liked = Query { gb_id: self.gb_id, sort, query, category: self.category };
        let filter = format!("&_aFilters%5BGeneric_Name%5D=contains%2C{}", urlencode(text));
        liked.url(page, RAW_PER_PAGE) + &filter
    }

    // Returns the texts to look for in mod names: the whole search, and its longest word when it has several.
    fn name_texts(&self) -> Vec<&str> {
        // GameBanana ends a name filter at its first comma.
        let size = |part: &&str| part.chars().count();
        let whole = self.query.split(',').map(str::trim).max_by_key(size);
        let word = self.query.split([',', ' ']).max_by_key(size);
        let mut texts: Vec<&str> = whole.into_iter().chain(word).filter(|text| !text.is_empty()).collect();
        texts.dedup();
        texts
    }

    // Tells how closely a mod's name fits the search: 3 the same, 2 has it whole, 1 has every word, 0 less.
    fn name_fit(&self, record: &Value) -> u8 {
        let name = text(record, "_sName").unwrap_or_default().to_lowercase();
        let query = self.query.to_lowercase();
        if name.trim() == query {
            3
        } else if name.contains(&query) {
            2
        } else {
            u8::from(query.split_whitespace().all(|word| name.contains(word)))
        }
    }
}

#[derive(Clone)]
struct SearchWorkingSet {
    records: Arc<Vec<Value>>,
    total_matches: u64,
    truncated: bool,
    downloads: HashMap<u64, u64>,
}

static SEARCH_CACHE: http::TtlCache<SearchWorkingSet> = http::TtlCache::new(SEARCH_CACHE_TTL, SEARCH_CACHE_ENTRIES);

static UPDATE_CACHE: http::TtlCache<Vec<ModUpdate>> = http::TtlCache::new(UPDATE_CACHE_TTL, 16);

#[derive(Clone)]
struct FeedWorkingSet {
    clean: Arc<Vec<GameBananaMod>>,
    raw_seen: u64,
    next_page: u64,
    total: Option<u64>,
    exhausted: bool,
    started: std::time::Instant,
}

static FEED_CACHE: http::TtlCache<FeedWorkingSet> = http::TtlCache::new(FEED_CACHE_TTL, FEED_CACHE_ENTRIES);

static CATEGORY_CACHE: http::TtlCache<GameBananaCategories> = http::TtlCache::new(CATEGORY_CACHE_TTL, 16);

// Tells whether a mod record is filed under a category, read from the links of its outermost and innermost ones.
fn filed_under(record: &Value, id: u64) -> bool {
    let link = |key: &str| record.get(key)?.get("_sProfileUrl")?.as_str()?.rsplit('/').next()?.parse::<u64>().ok();
    ["_aRootCategory", "_aSubCategory"].into_iter().any(|key| link(key) == Some(id))
}

// Returns a whole number field of a record, zero when missing.
fn number(record: &Value, key: &str) -> u64 {
    record.get(key).and_then(Value::as_u64).unwrap_or(0)
}

// Returns the value search results are ordered by for the chosen sort.
fn search_rank(record: &Value, sort: &str, downloads: &HashMap<u64, u64>) -> u64 {
    match sort {
        "updated" => number(record, "_tsDateModified").max(number(record, "_tsDateUpdated")),
        "likes" => number(record, "_nLikeCount"),
        "views" => number(record, "_nViewCount"),
        "downloads" => {
            record.get("_idRow").and_then(Value::as_u64).and_then(|id| downloads.get(&id).copied()).unwrap_or(0)
        }
        _ => number(record, "_tsDateAdded"),
    }
}

// Fetches download counts for a set of mods, giving an empty map when they cannot be read.
async fn download_counts(ids: &[u64]) -> HashMap<u64, u64> {
    let records = match mod_multi(ids, "_idRow,_nDownloadCount").await {
        Ok(records) => records,
        Err(e) => {
            log::warn!("gamebanana: download counts unavailable: {e}");
            return HashMap::new();
        }
    };
    records.into_iter().filter_map(|(id, record)| Some((id, record.get("_nDownloadCount")?.as_u64()?))).collect()
}

// Fetches a listing's pages up to a limit, giving its records, how many there are in all and whether some are missing.
async fn listing(url: impl Fn(u64) -> String, per_page: u64, most: u64) -> Result<(Vec<Value>, u64, bool), String> {
    let first = match get_json(&url(1)).await {
        // GameBanana refuses a search that is too short for it.
        Err(e) if is_bad_request(&e) => return Ok((Vec::new(), 0, false)),
        first => first?,
    };
    let total = record_count(&first).unwrap_or(0);
    let available = total.div_ceil(per_page).max(1);
    let requests = (2..=available.min(most)).map(|page| {
        let url = url(page);
        async move { get_json(&url).await }
    });
    let mut found = records(&first).to_vec();
    let mut missing = available > most;
    for result in futures_util::future::join_all(requests).await {
        match result {
            Ok(json) => found.extend(records(&json).iter().cloned()),
            Err(e) => {
                log::warn!("gamebanana: a search page failed: {e}");
                missing = true;
            }
        }
    }
    Ok((found, total, missing))
}

// Fetches a search's results and the mods whose names fit it, without duplicates, telling whether more were left.
async fn search_working_set(q: &Query) -> Result<(Vec<Value>, u64, bool), String> {
    // GameBanana's search finds whole words only and leaves some mods out; its name filter finds those.
    let names = q.name_texts().into_iter().map(|text| {
        let url = move |page| q.name_url(text, page);
        listing(url, RAW_PER_PAGE, NAME_MAX_FETCHES)
    });
    let search = listing(|page| q.search_url(page), SEARCH_PER_PAGE, SEARCH_MAX_FETCHES);
    let (search, names) = tokio::join!(search, futures_util::future::join_all(names));

    let (mut found, mut total, mut truncated) = (Vec::new(), 0, false);
    let mut failure = None;
    let mut answered = false;
    for part in std::iter::once(search).chain(names) {
        match part {
            Ok((records, matches, missing)) => {
                answered = true;
                found.extend(records);
                total = total.max(matches);
                truncated |= missing;
            }
            Err(e) => {
                log::warn!("gamebanana: part of a search failed: {e}");
                truncated = true;
                failure = Some(e);
            }
        }
    }
    if let Some(e) = failure.filter(|_| !answered) {
        return Err(e);
    }

    let mut seen = HashSet::new();
    found.retain(|r| r.get("_idRow").and_then(Value::as_u64).is_some_and(|id| seen.insert(id)));
    let total = total.max(found.len() as u64);
    Ok((found, total, truncated))
}

// Orders search results for a sort, the names that fit the search before the rest.
fn sort_matches(q: &Query, matches: &mut [&Value], downloads: &HashMap<u64, u64>) {
    if q.sort == "relevance" {
        matches.sort_by_cached_key(|r| std::cmp::Reverse(q.name_fit(r)));
    } else {
        matches.sort_by_cached_key(|r| std::cmp::Reverse((q.name_fit(r) > 0, search_rank(r, &q.sort, downloads))));
    }
}

// Answers a search from cached results, filtering, sorting and paging them for the page.
async fn search_feed(app: &App, q: &Query, page: u64, per_page: u64) -> Result<FeedPage, String> {
    let key = format!("{}:{}:{}", q.gb_id, q.category.unwrap_or(0), q.query.to_lowercase());
    let mut working = match SEARCH_CACHE.get(&key) {
        Some(hit) => hit,
        None => match search_working_set(q).await {
            Ok((fetched, total_matches, truncated)) => {
                let working = SearchWorkingSet {
                    records: Arc::new(fetched),
                    total_matches,
                    truncated,
                    downloads: HashMap::new(),
                };
                SEARCH_CACHE.set(&key, working.clone());
                working
            }
            Err(e) => {
                log::warn!("gamebanana: search failed: {e}");
                return Err(e);
            }
        },
    };

    if q.sort == "downloads" && working.downloads.is_empty() {
        let ids: Vec<u64> = working.records.iter().filter_map(|r| r.get("_idRow").and_then(Value::as_u64)).collect();
        working.downloads = download_counts(&ids).await;
        SEARCH_CACHE.set(&key, working.clone());
    }
    let SearchWorkingSet { records: records_out, total_matches, truncated, downloads } = working;

    let allow_nsfw = nsfw_allowed(app);
    let filed = records_out.iter().filter(|r| q.category.is_none_or(|id| filed_under(r, id)));
    let (mut matches, hidden): (Vec<&Value>, Vec<&Value>) = filed.partition(|r| allow_nsfw || !is_nsfw(r));
    let hidden = hidden.into_iter().filter(|r| q.name_fit(r) > 0).count();
    sort_matches(q, &mut matches, &downloads);

    let mods = matches.iter().skip(((page - 1) * per_page) as usize).take(per_page as usize).map(|r| flatten_record(r));

    Ok(FeedPage {
        mods: mods.collect(),
        total_pages: (matches.len() as u64).div_ceil(per_page).max(1) as f64,
        has_more: (matches.len() as u64) > page * per_page,
        matches: matches.len() as f64,
        total_matches: total_matches as f64,
        truncated,
        hidden: hidden as f64,
    })
}

// Estimates how many pages the feed has once NSFW mods are taken out.
fn visible_page_count(total: Option<u64>, clean: u64, raw_seen: u64, per_page: u64) -> u64 {
    let Some(total) = total else { return 1 };
    if raw_seen == 0 {
        return total.div_ceil(per_page).max(1);
    }
    let ratio = clean as f64 / raw_seen as f64;
    ((total as f64 * ratio).round() as u64).div_ceil(per_page).max(1)
}

// Returns one page of a game's mod feed or search, hiding NSFW mods unless they are allowed.
pub(crate) async fn feed(app: &App, game_id: String, asked: FeedQuery) -> Result<FeedPage, String> {
    let profile = super::game_profile(app, Some(&game_id))?;
    let Some(gb_id) = game_profiles::mod_gamebanana_id(profile) else {
        return Err(format!("{} has no GameBanana page.", game_profiles::display_name(profile)));
    };

    let page = u64::from(asked.page).max(1);
    let q = Query {
        gb_id,
        sort: asked.sort.as_str().to_string(),
        query: asked.query.trim().to_string(),
        category: asked.category.and_then(|c| u64::try_from(c).ok()).filter(|c| *c > 0),
    };
    let per_page = u64::from(asked.per_page).clamp(1, MAX_PER_PAGE);

    if q.searching() {
        return search_feed(app, &q, page, per_page).await;
    }

    if nsfw_allowed(app) {
        let json = match get_json(&q.url(page, per_page)).await {
            Ok(v) => v,
            Err(e) => {
                log::warn!("gamebanana: feed request failed: {e}");
                return Err(e);
            }
        };
        let total_pages = page_count(&json, per_page);
        return Ok(FeedPage {
            mods: records(&json).iter().map(flatten_record).collect(),
            total_pages: total_pages as f64,
            has_more: page < total_pages,
            ..FeedPage::default()
        });
    }

    let key = format!("{}:{}:{}", q.gb_id, q.sort, q.category.unwrap_or(0));
    let cached = FEED_CACHE.get(&key).filter(|w| w.started.elapsed() < FEED_CACHE_TTL);
    let mut working = match cached {
        Some(hit) => hit,
        None => {
            let first = match get_json(&q.url(1, RAW_PER_PAGE)).await {
                Ok(v) => v,
                Err(e) => {
                    log::warn!("gamebanana: feed request failed: {e}");
                    return Err(e);
                }
            };
            let batch = records(&first);
            let total = record_count(&first);
            FeedWorkingSet {
                clean: Arc::new(batch.iter().filter(|r| !is_nsfw(r)).map(flatten_record).collect()),
                raw_seen: batch.len() as u64,
                next_page: 2,
                total,
                exhausted: batch.is_empty() || raw_page_count(total).is_some_and(|pages| pages < 2),
                started: std::time::Instant::now(),
            }
        }
    };

    let wanted = page * per_page;
    let failure = extend_feed(&q, &mut working, wanted).await;
    FEED_CACHE.set(&key, working.clone());

    let clean_len = working.clean.len() as u64;
    let skip = (page - 1) * per_page;
    if let Some(e) = failure {
        if clean_len <= skip {
            return Err(e);
        }
    }
    let (total_pages, has_more) = feed_paging(&working, page, per_page);
    let mods = working.clean.iter().skip(skip as usize).take(per_page as usize).cloned().collect();

    Ok(FeedPage { mods, total_pages: total_pages as f64, has_more, ..FeedPage::default() })
}

// Returns how many raw feed pages there are for a total, if the total is known.
fn raw_page_count(total: Option<u64>) -> Option<u64> {
    total.map(|t| t.div_ceil(RAW_PER_PAGE))
}

// Returns the page count to show and whether more pages follow for the loaded feed.
fn feed_paging(working: &FeedWorkingSet, page: u64, per_page: u64) -> (u64, bool) {
    let clean_len = working.clean.len() as u64;
    let loaded_pages = clean_len.div_ceil(per_page).max(1);
    if working.exhausted {
        return (loaded_pages, clean_len > page * per_page);
    }
    let estimate = visible_page_count(working.total, clean_len, working.raw_seen, per_page);
    (estimate.max(loaded_pages).max(page + 1), true)
}

// Fetches more raw feed pages until enough clean mods are loaded, giving the first failure.
async fn extend_feed(q: &Query, working: &mut FeedWorkingSet, wanted: u64) -> Option<String> {
    let budget_end = working.next_page + MAX_RAW_FETCHES_PER_REQUEST - 1;
    let mut failure = None;
    while (working.clean.len() as u64) < wanted && !working.exhausted && working.next_page <= budget_end {
        let ratio =
            if working.raw_seen > 0 { (working.clean.len() as f64 / working.raw_seen as f64).max(0.2) } else { 1.0 };
        let short = wanted - working.clean.len() as u64;
        let needed = ((short as f64) / (ratio * RAW_PER_PAGE as f64)).ceil() as u64;
        let mut last = (working.next_page + needed.max(1) - 1).min(budget_end);
        if let Some(pages) = raw_page_count(working.total) {
            last = last.min(pages);
        }
        if last < working.next_page {
            working.exhausted = true;
            break;
        }
        let requests = (working.next_page..=last).map(|p| {
            let url = q.url(p, RAW_PER_PAGE);
            async move { get_json(&url).await }
        });
        let results = futures_util::future::join_all(requests).await;
        let clean = Arc::make_mut(&mut working.clean);
        let mut seen: HashSet<i64> = clean.iter().map(|r| r.id).filter(|id| *id > 0).collect();
        for result in results {
            match result {
                Ok(json) => {
                    let batch = records(&json);
                    working.next_page += 1;
                    if batch.is_empty() {
                        working.exhausted = true;
                        break;
                    }
                    working.raw_seen += batch.len() as u64;
                    clean.extend(
                        batch
                            .iter()
                            .filter(|r| !is_nsfw(r))
                            .map(flatten_record)
                            .filter(|r| r.id <= 0 || seen.insert(r.id)),
                    );
                }
                Err(e) => {
                    log::warn!("gamebanana: a feed page failed: {e}");
                    failure = Some(e);
                    break;
                }
            }
        }
        if failure.is_some() {
            break;
        }
        if raw_page_count(working.total).is_some_and(|pages| working.next_page > pages) {
            working.exhausted = true;
        }
    }
    failure
}

// Returns a game's GameBanana mod categories and its characters that have mods, cached for an hour.
pub(crate) async fn categories(app: &App, game_id: String) -> Result<GameBananaCategories, String> {
    let profile = super::game_profile(app, Some(&game_id))?;
    let Some(gb_id) = game_profiles::mod_gamebanana_id(profile) else {
        return Ok(GameBananaCategories::default());
    };

    let cache_key = gb_id.to_string();
    if let Some(categories) = CATEGORY_CACHE.get(&cache_key) {
        return Ok(categories);
    }

    let characters = async {
        match game_profiles::mod_gamebanana_characters(profile) {
            Some(id) => get_json(&format!("{API}/Mod/Categories?_idCategoryRow={id}&_sSort=a_to_z")).await,
            None => Ok(Value::Null),
        }
    };
    let page = format!("{API}/Game/{gb_id}/ProfilePage");
    let (json, characters) = tokio::try_join!(get_json(&page), characters)?;
    let categories = GameBananaCategories {
        all: category_list(json.get("_aModRootCategories").unwrap_or(&Value::Null)),
        characters: category_list(&characters),
    };
    CATEGORY_CACHE.set(&cache_key, categories.clone());
    Ok(categories)
}

// Reads a list of categories, leaving out the ones without a name or id.
fn category_list(json: &Value) -> Vec<GameBananaCategory> {
    let one = |c: &Value| Some(GameBananaCategory { id: c.get("_idRow")?.as_i64()?, name: text(c, "_sName")? });
    json.as_array().into_iter().flatten().filter_map(one).collect()
}

// ------------ Mod Details ------------
// Fetches one mod's page: description, preview images and downloadable files.

#[derive(Clone, Debug, Default, PartialEq)]
pub struct GameBananaImage {
    pub url: String,
    pub thumb_url: String,
    pub hero_url: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct GameBananaFile {
    pub id: i64,
    pub file_name: String,
    pub size_bytes: f64,
    pub version: Option<String>,
    pub description: Option<String>,
    pub av_result: String,
    pub installable: bool,
    pub archived: bool,
    pub date_added: Option<f64>,
    pub family: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct GameBananaProfile {
    pub id: i64,
    pub name: String,
    pub profile_url: Option<String>,
    pub version: Option<String>,
    pub likes: f64,
    pub views: f64,
    pub updated_at: Option<f64>,
    pub submitter: Option<String>,
    pub category: Option<String>,
    pub tagline: Option<String>,
    pub description: String,
    pub images: Vec<GameBananaImage>,
    pub files: Vec<GameBananaFile>,
    pub files_error: Option<String>,
}

// Returns one mod's details with its description, preview images and downloadable files.
pub(crate) async fn mod_profile(mod_id: i64) -> Result<GameBananaProfile, String> {
    let Ok(mod_id) = u64::try_from(mod_id) else {
        return Err("No mod was specified.".to_string());
    };

    let profile_url = format!("{API}/Mod/{mod_id}/ProfilePage");
    let downloads_url = format!("{API}/Mod/{mod_id}/DownloadPage");
    let (profile, downloads) = tokio::join!(get_json(&profile_url), get_json(&downloads_url));
    let profile = profile?;
    let (files, files_error) = match downloads {
        Ok(d) => (flatten_files(&d), None),
        Err(e) => {
            log::warn!("gamebanana: file list for mod {mod_id} failed: {e}");
            (Vec::new(), Some(e))
        }
    };

    let card = flatten_record(&profile);
    Ok(GameBananaProfile {
        id: mod_id as i64,
        name: card.name,
        profile_url: card.profile_url,
        version: card.version,
        likes: card.likes,
        views: card.views,
        updated_at: stamp(&profile, "_tsDateModified"),
        submitter: card.submitter,
        category: card.category,
        tagline: text(&profile, "_sDescription"),
        description: profile.get("_sText").and_then(Value::as_str).map(html_to_text).unwrap_or_default(),
        images: preview_images(&profile),
        files,
        files_error,
    })
}

// Percent-encodes text for use in an address query.
fn urlencode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(*byte as char),
            b' ' => out.push_str("%20"),
            b => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

// Turns a mod's HTML description into plain text with line breaks, dropping scripts and styles.
fn html_to_text(html: &str) -> String {
    const BLOCK_TAGS: [&str; 12] = ["br", "p", "div", "li", "tr", "h1", "h2", "h3", "h4", "h5", "h6", "blockquote"];
    const VOID_CONTENT_TAGS: [&str; 2] = ["script", "style"];

    let mut out = String::with_capacity(html.len());
    let mut chars = html.chars().peekable();
    let mut tag = String::new();
    let mut skipping: Option<&str> = None;

    while let Some(c) = chars.next() {
        if c != '<' {
            if skipping.is_none() {
                out.push(c);
            }
            continue;
        }
        tag.clear();
        for t in chars.by_ref() {
            if t == '>' {
                break;
            }
            tag.push(t);
        }
        let closing = tag.starts_with('/');
        let name: String = tag
            .trim_start_matches('/')
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric())
            .collect::<String>()
            .to_ascii_lowercase();

        if let Some(open) = skipping {
            if closing && name == open {
                skipping = None;
            }
            continue;
        }
        if let Some(t) = VOID_CONTENT_TAGS.iter().find(|t| **t == name) {
            if !closing {
                skipping = Some(t);
            }
            continue;
        }
        let line_only = matches!(name.as_str(), "li" | "tr");
        if BLOCK_TAGS.contains(&name.as_str()) && !(closing && line_only) {
            out.push('\n');
        }
    }

    let decoded = decode_entities(&out);
    let mut lines: Vec<&str> = Vec::new();
    for line in decoded.lines().map(str::trim) {
        if line.is_empty() && lines.last().is_none_or(|l| l.is_empty()) {
            continue;
        }
        lines.push(line);
    }
    while lines.last().is_some_and(|l| l.is_empty()) {
        lines.pop();
    }
    lines.join("\n")
}

// Replaces HTML entities with their characters, leaving unknown ones as written.
fn decode_entities(text: &str) -> String {
    const NAMED: [(&str, char); 22] = [
        ("nbsp", ' '),
        ("amp", '&'),
        ("lt", '<'),
        ("gt", '>'),
        ("quot", '"'),
        ("apos", '\''),
        ("rsquo", '\u{2019}'),
        ("lsquo", '\u{2018}'),
        ("rdquo", '\u{201D}'),
        ("ldquo", '\u{201C}'),
        ("hellip", '\u{2026}'),
        ("mdash", '\u{2014}'),
        ("ndash", '\u{2013}'),
        ("laquo", '\u{00AB}'),
        ("raquo", '\u{00BB}'),
        ("bull", '\u{2022}'),
        ("middot", '\u{00B7}'),
        ("copy", '\u{00A9}'),
        ("reg", '\u{00AE}'),
        ("trade", '\u{2122}'),
        ("deg", '\u{00B0}'),
        ("times", '\u{00D7}'),
    ];

    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let decoded = rest[1..].find(';').filter(|end| *end <= 10).and_then(|end| {
            let entity = &rest[1..=end];
            let c = if let Some(num) = entity.strip_prefix('#') {
                let code = match num.strip_prefix(['x', 'X']) {
                    Some(hex) => u32::from_str_radix(hex, 16).ok(),
                    None => num.parse::<u32>().ok(),
                }?;
                if code == 0xA0 {
                    ' '
                } else {
                    char::from_u32(code).filter(|c| *c != '\0')?
                }
            } else {
                NAMED.iter().find(|(name, _)| *name == entity)?.1
            };
            Some((c, end + 2))
        });
        match decoded {
            Some((c, len)) => {
                out.push(c);
                rest = &rest[len..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

// Returns full, thumbnail and large picture addresses for each preview image of a mod.
fn preview_images(record: &Value) -> Vec<GameBananaImage> {
    preview_media(record)
        .iter()
        .filter_map(|img| {
            let base = img.get("_sBaseUrl")?.as_str()?.trim_end_matches('/');
            let full = ["_sFile", "_sFile530", "_sFile220"].iter().find_map(|k| img.get(*k).and_then(Value::as_str))?;
            let thumb = ["_sFile220", "_sFile100", "_sFile530", "_sFile"]
                .iter()
                .find_map(|k| img.get(*k).and_then(Value::as_str))?;
            let hero = ["_sFile530", "_sFile220", "_sFile"].iter().find_map(|k| img.get(*k).and_then(Value::as_str))?;
            Some(GameBananaImage {
                url: format!("{base}/{full}"),
                thumb_url: format!("{base}/{thumb}"),
                hero_url: Some(format!("{base}/{hero}")),
            })
        })
        .collect()
}

// Lists a mod's current files in GameBanana's order, then the ones its author archived, newest first.
fn listed_files(download_page: &Value) -> Vec<&Value> {
    let list = |key| download_page.get(key).and_then(Value::as_array).into_iter().flatten();
    let mut archived: Vec<&Value> = list("_aArchivedFiles").collect();
    archived.sort_by_key(|f| std::cmp::Reverse(number(f, "_tsDateAdded")));
    list("_aFiles").chain(archived).collect()
}

// Tells whether the author moved a file to the mod's archived ones.
fn is_archived(file: &Value) -> bool {
    file.get("_bIsArchived").and_then(Value::as_bool).unwrap_or(false)
}

// Turns a mod's download page into the file list the page shows, marking which are installable or archived.
fn flatten_files(download_page: &Value) -> Vec<GameBananaFile> {
    listed_files(download_page)
        .into_iter()
        .map(|f| {
            let file_name = text(f, "_sFile").unwrap_or_default();
            GameBananaFile {
                id: id_of(f),
                family: Some(file_family(&file_name)),
                file_name,
                size_bytes: number(f, "_nFilesize") as f64,
                version: text(f, "_sVersion"),
                description: text(f, "_sDescription"),
                av_result: text(f, "_sAvResult").unwrap_or_else(|| "unknown".to_string()),
                installable: is_clean_file(f),
                archived: is_archived(f),
                date_added: stamp(f, "_tsDateAdded"),
            }
        })
        .collect()
}

// ------------ Thumbnails ------------
// Fills in missing preview pictures for mods that are already installed.

// Looks up preview pictures for installed GameBanana mods that lack one and saves them.
pub(crate) async fn backfill_thumbnails(app: &App, game_id: String) -> Result<usize, String> {
    let profile = super::game_profile(app, Some(&game_id))?;
    let game_id = game_profiles::profile_id(profile).to_string();

    use futures_util::StreamExt;

    let missing = super::mods_missing_thumbnails(app, &game_id);
    if missing.is_empty() {
        return Ok(0);
    }
    let mut ids: Vec<u64> = missing.iter().map(|(_, id)| *id).collect();
    ids.sort_unstable();
    ids.dedup();

    let batches =
        ids.chunks(MULTI_CHUNK).map(|chunk| async move { (chunk, mod_multi(chunk, THUMBNAIL_PROPERTIES).await) });
    let mut records = HashMap::new();
    let mut answered: HashSet<u64> = HashSet::new();
    let mut refused: Vec<Vec<u64>> = Vec::new();
    for (chunk, result) in futures_util::future::join_all(batches).await {
        sort_thumbnail_batch(chunk, result, &mut records, &mut answered, &mut refused);
    }
    while !refused.is_empty() && http::is_online_cached() {
        let halves: Vec<Vec<u64>> = refused
            .drain(..)
            .flat_map(|mut left| {
                let right = left.split_off(left.len() / 2);
                [left, right]
            })
            .collect();
        let results: Vec<_> = futures_util::stream::iter(halves)
            .map(|half| async move {
                let result = mod_multi(&half, THUMBNAIL_PROPERTIES).await;
                (half, result)
            })
            .buffer_unordered(THUMBNAIL_PARALLELISM)
            .collect()
            .await;
        for (half, result) in results {
            sort_thumbnail_batch(&half, result, &mut records, &mut answered, &mut refused);
        }
    }

    let thumbnails = thumbnail_answers(missing, &records, &answered);
    let updated = thumbnails.iter().filter(|(_, url)| url.is_some()).count();

    if !thumbnails.is_empty() {
        let blocking_app = app.clone();
        let blocking_game = game_id.clone();
        host::spawn_blocking(move || {
            super::set_mod_thumbnails(&blocking_app, &blocking_game, &thumbnails);
        })
        .await
        .map_err(|e| e.to_string())?;
    }

    if updated > 0 {
        log::info!("gamebanana: backfilled {updated} mod thumbnail(s) for {game_id}");
    }
    Ok(updated)
}

// Sorts one thumbnail lookup result into found records, answered ids or batches to split and retry.
fn sort_thumbnail_batch(
    ids: &[u64],
    result: Result<HashMap<u64, Value>, String>,
    records: &mut HashMap<u64, Value>,
    answered: &mut HashSet<u64>,
    refused: &mut Vec<Vec<u64>>,
) {
    match result {
        Ok(found) => {
            answered.extend(ids);
            records.extend(found);
        }
        Err(e) if is_bad_request(&e) && ids.len() > 1 => refused.push(ids.to_vec()),
        Err(e) if is_bad_request(&e) => answered.extend(ids),
        Err(_) => {}
    }
}

// Pairs each mod folder with its found preview, or none when GameBanana answered without one.
fn thumbnail_answers(
    missing: Vec<(String, u64)>,
    records: &HashMap<u64, Value>,
    answered: &HashSet<u64>,
) -> Vec<(String, Option<String>)> {
    missing
        .into_iter()
        .filter_map(|(folder, mod_id)| match records.get(&mod_id).and_then(preview_url) {
            Some(url) => Some((folder, Some(url))),
            None if answered.contains(&mod_id) => Some((folder, None)),
            None => None,
        })
        .collect()
}

// ------------ GameBanana Installs ------------
// Downloads a mod file with a size cap and an archive check, installs it through the mod library, and updates
// installed mods when newer files exist.

// ------------ Installing Mods ------------
// Downloads a mod file from GameBanana, checks the archive and hands it to the mod library to install.

pub(crate) struct InstallArgs {
    pub game_id: Option<String>,
    pub mod_id: u64,
    pub file_id: u64,
    pub title: String,
    pub thumbnail: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ModInstall {
    Installed { installed: Vec<String>, already_installed: bool },
    Cancelled,
}

// Installs a GameBanana mod file that cannot be cancelled by the caller.
pub(crate) async fn install(app: &App, args: InstallArgs) -> Result<ModInstall, String> {
    install_with_cancel(app, args, None).await
}

// Installs a GameBanana mod file and logs whether it was cancelled or refused.
pub(crate) async fn install_with_cancel(
    app: &App,
    args: InstallArgs,
    cancel: Option<Arc<AtomicBool>>,
) -> Result<ModInstall, String> {
    log::info!(
        "gamebanana: install requested (game {}, mod {}, file {})",
        args.game_id.as_deref().unwrap_or("active"),
        args.mod_id,
        args.file_id,
    );
    if args.mod_id == 0 || args.file_id == 0 {
        log::warn!("gamebanana: install refused: No mod file was specified.");
        return Err("No mod file was specified.".to_string());
    }
    let outcome = install_inner(app, args, cancel).await;
    match &outcome {
        Ok(ModInstall::Cancelled) => log::info!("gamebanana: install cancelled"),
        Ok(ModInstall::Installed { .. }) => {}
        Err(reason) => log::warn!("gamebanana: install refused: {reason}"),
    }
    outcome
}

// Cancels a game's running mod downloads.
pub(crate) async fn cancel_install(app: &App, game_id: String) -> Result<(), String> {
    let profile = super::game_profile(app, Some(&game_id))?;
    let game_id = game_profiles::profile_id(profile);
    let stopped = cancel_fetches(game_id);
    log::info!("gamebanana: cancel requested for {stopped} {game_id} mod download(s)");
    Ok(())
}

// Flags a game's downloads to stop, skipping ones the caller cancels itself.
fn cancel_fetches(game_id: &str) -> usize {
    let active = IN_FLIGHT.lock();
    let mut stopped = 0;
    for fetch in active.iter().filter(|f| f.game_id == game_id && !f.caller_cancel) {
        fetch.cancel.store(true, Ordering::SeqCst);
        stopped += 1;
    }
    stopped
}

// Downloads and installs a mod file, switched off, skipping one already installed.
async fn install_inner(app: &App, args: InstallArgs, cancel: Option<Arc<AtomicBool>>) -> Result<ModInstall, String> {
    if !super::master_enabled(app) {
        return Err("Turn on mod support first.".to_string());
    }

    let profile = super::game_profile(app, args.game_id.as_deref())?;
    let profile_id = game_profiles::profile_id(profile).to_string();
    let Some(variant) = game_profiles::mod_variant(profile).map(str::to_string) else {
        return Err(format!("{} can't use mods.", game_profiles::display_name(profile)));
    };
    let (mod_id, file_id) = (args.mod_id, args.file_id);
    let title = Some(args.title.trim()).filter(|t| !t.is_empty()).map(str::to_string);
    let label = title.clone().unwrap_or_else(|| "the mod".to_string());
    let publish = |message: &str, percent: f64| super::publish_progress(app, &profile_id, message, percent);

    let existing: Vec<super::files::GbEntry> = super::files::gamebanana_entries(app, &profile_id)
        .into_iter()
        .filter(|e| e.gb_mod_id == mod_id && e.gb_file_id == file_id)
        .collect();
    if !existing.is_empty() {
        log::info!(
            "gamebanana: file {file_id} of mod {mod_id} is already installed for {profile_id}, skipping the download"
        );
        let installed = existing.into_iter().map(|e| e.folder).collect();
        return Ok(ModInstall::Installed { installed, already_installed: true });
    }

    let record = mod_multi(&[mod_id], RECORD_FIELDS).await.ok().and_then(|mut found| found.remove(&mod_id));
    if let Some(refusal) = record.as_ref().and_then(|record| wrong_game(record, profile)) {
        log::warn!("gamebanana: refused mod {mod_id} for {profile_id}: {refusal}");
        return Err(refusal);
    }

    let fetched = match fetch_gb_file(app, &profile_id, mod_id, file_id, &label, cancel).await {
        Ok(fetched) => fetched,
        Err(e) if e == fs_util::CANCELLED_MSG => return Ok(ModInstall::Cancelled),
        Err(e) => return Err(e),
    };
    if fetched.cancel_requested(app, &profile_id) {
        return Ok(ModInstall::Cancelled);
    }

    let installing = format!("Installing {label}…");
    publish(&installing, INSTALL_PERCENT);
    let thumbnail = args.thumbnail.or_else(|| preview_url(&fetched.listing));
    let source = gb_source(&fetched, mod_id, fetched.file_id, thumbnail);

    let result = super::files::install_archive(
        app,
        &profile_id,
        &variant,
        &fetched.archive,
        source,
        super::files::ArchiveOptions {
            label: title.as_deref(),
            progress: Some((&installing, INSTALL_PERCENT, 99.0)),
            disabled: true,
            in_parts: None,
        },
    )
    .await;
    host::remove_dir(&fetched.staging).await;

    match result {
        Ok(installed) => {
            super::finish_progress(app, &profile_id, false);
            super::notify_mods_changed(app, &profile_id);
            Ok(ModInstall::Installed { installed, already_installed: false })
        }
        Err(e) => {
            super::finish_progress(app, &profile_id, true);
            Err(e)
        }
    }
}

struct ActiveFetch {
    key: (u64, u64),
    game_id: String,
    cancel: Arc<AtomicBool>,
    caller_cancel: bool,
}

static IN_FLIGHT: parking_lot::Mutex<Vec<ActiveFetch>> = parking_lot::Mutex::new(Vec::new());

// Tells whether any GameBanana mod download is running.
pub(in crate::backend) fn any_in_flight() -> bool {
    !IN_FLIGHT.lock().is_empty()
}

struct InFlight {
    key: (u64, u64),
    cancel: Arc<AtomicBool>,
}

impl InFlight {
    // Registers a download of one mod file, giving nothing when that file is already downloading.
    fn claim(game_id: &str, mod_id: u64, file_id: u64, cancel: Option<Arc<AtomicBool>>) -> Option<Self> {
        let key = (mod_id, file_id);
        let mut active = IN_FLIGHT.lock();
        if active.iter().any(|f| f.key == key) {
            return None;
        }
        let caller_cancel = cancel.is_some();
        let cancel = cancel.unwrap_or_default();
        active.push(ActiveFetch { key, game_id: game_id.to_string(), cancel: cancel.clone(), caller_cancel });
        Some(Self { key, cancel })
    }
}

impl Drop for InFlight {
    // Removes the download from the running list once it finishes.
    fn drop(&mut self) {
        IN_FLIGHT.lock().retain(|f| f.key != self.key);
    }
}

struct ProgressGuard<F: FnOnce()> {
    finish: Option<F>,
}

impl<F: FnOnce()> ProgressGuard<F> {
    // Creates a guard that runs the finish step if the download ends early.
    fn new(finish: F) -> Self {
        Self { finish: Some(finish) }
    }

    // Keeps the guard from running its finish step, once the download succeeded.
    fn disarm(mut self) {
        self.finish = None;
    }
}

impl<F: FnOnce()> Drop for ProgressGuard<F> {
    // Runs the finish step when the guard was not disarmed.
    fn drop(&mut self) {
        if let Some(finish) = self.finish.take() {
            finish();
        }
    }
}

struct Fetched {
    staging: PathBuf,
    archive: PathBuf,
    listing: Value,
    file: Value,
    file_id: u64,
    _claim: InFlight,
}

const INSTALL_PERCENT: f64 = 90.0;

impl Fetched {
    // Tells whether the fetched file was cancelled, cleaning up its download and progress if so.
    fn cancel_requested(&self, app: &App, game_id: &str) -> bool {
        if !self._claim.cancel.load(Ordering::SeqCst) {
            return false;
        }
        let _ = std::fs::remove_dir_all(&self.staging);
        super::finish_progress(app, game_id, true);
        true
    }
}

// Builds the library source record for a mod installed from GameBanana.
fn gb_source(fetched: &Fetched, mod_id: u64, file_id: u64, thumbnail: Option<String>) -> Value {
    json!({
        "kind": "gamebanana",
        "gbModId": mod_id,
        "gbFileId": file_id,
        "version": fetched.file.get("_sVersion").and_then(Value::as_str),
        "thumbnailUrl": thumbnail,
    })
}

const RECORD_FIELDS: &str = "_idRow,_aGame";

// Returns a plain refusal when GameBanana files the mod under a different game than this one.
fn wrong_game(record: &Value, profile: &GameProfile) -> Option<String> {
    let expected = game_profiles::mod_gamebanana_id(profile)?;
    let game = record.get("_aGame")?;
    let found = game.get("_idRow").and_then(Value::as_u64)?;
    if found == expected {
        return None;
    }
    let shown = game_profiles::display_name(profile);
    Some(match game.get("_sName").and_then(Value::as_str).map(str::trim).filter(|name| !name.is_empty()) {
        Some(other) => format!("That mod is made for {other}, not {shown}, so Peebify didn't install it."),
        None => format!("That mod is made for another game, not {shown}, so Peebify didn't install it."),
    })
}

// Tells whether GameBanana's virus scan marked a file clean.
fn is_clean_file(file: &Value) -> bool {
    file.get("_sAvResult").and_then(Value::as_str).is_some_and(|av| av.eq_ignore_ascii_case(CLEAN_AV_RESULT))
}

// Returns a file name's words without numbers or version words, to match later uploads of it.
fn file_family(name: &str) -> String {
    const VERSION_WORDS: [&str; 5] = ["v", "ver", "version", "update", "updated"];
    let lower = name.to_lowercase();
    let stem = match lower.rsplit_once('.') {
        Some((stem, _)) if !stem.is_empty() => stem,
        _ => lower.as_str(),
    };
    stem.split(|c: char| !c.is_alphabetic())
        .filter(|token| !token.is_empty() && !VERSION_WORDS.contains(token))
        .collect::<Vec<_>>()
        .join(" ")
}

// Picks the newest clean file of the same family after the installed one, or the sole clean file once it is gone.
fn update_target(listing: &Value, installed_file_id: u64) -> Option<&Value> {
    let files = listing.get("_aFiles")?.as_array()?;
    let mut clean = files.iter().filter(|f| is_clean_file(f));
    let installed = files.iter().find(|f| f.get("_idRow").and_then(Value::as_u64) == Some(installed_file_id));
    let Some(installed) = installed else {
        let only = clean.next();
        return only.filter(|_| clean.next().is_none());
    };
    let family = file_family(installed.get("_sFile").and_then(Value::as_str).unwrap_or(""));
    let installed_at = number(installed, "_tsDateAdded");
    clean
        .filter(|f| f.get("_idRow").and_then(Value::as_u64) != Some(installed_file_id))
        .filter(|f| number(f, "_tsDateAdded") > installed_at)
        .filter(|f| file_family(f.get("_sFile").and_then(Value::as_str).unwrap_or("")) == family)
        .max_by_key(|f| number(f, "_tsDateAdded"))
}

// Tells whether the installed file is gone from the mod's page and several clean files are left to pick from.
fn file_removed(listing: &Value, installed_file_id: u64) -> bool {
    let Some(files) = listing.get("_aFiles").and_then(Value::as_array) else {
        return false;
    };
    let listed = files.iter().any(|f| f.get("_idRow").and_then(Value::as_u64) == Some(installed_file_id));
    !listed && files.iter().filter(|f| is_clean_file(f)).count() > 1
}

// Finds the file asked for on the mod's page, among its archived files as well.
fn wanted_file(listing: &Value, file_id: u64) -> Option<&Value> {
    let is_asked = |f: &&Value| f.get("_idRow").and_then(Value::as_u64) == Some(file_id);
    listed_files(listing).into_iter().find(is_asked)
}

const MOST_LOOKED_INTO: usize = 6;

// Says why a file has nothing to install, from GameBanana's list of what is in it, naming one on its page that has.
async fn refused_by_contents(listing: &Value, file: &Value, kind: ModKind) -> Option<String> {
    let paths = archive_paths(file).await.ok().filter(|paths| !paths.is_empty())?;
    if super::files::may_hold_mod(kind, &paths) {
        return None;
    }
    let reason = super::files::why_not_a_mod(kind, &paths);
    let current = listing.get("_aFiles").and_then(Value::as_array).into_iter().flatten();
    let others = current.filter(|other| is_clean_file(other) && id_of(other) != id_of(file));
    for other in others.take(MOST_LOOKED_INTO) {
        if archive_paths(other).await.is_ok_and(|paths| super::files::may_hold_mod(kind, &paths)) {
            let name = text(other, "_sFile").unwrap_or_default();
            return Some(format!("{reason} Pick \"{name}\" on the same page instead."));
        }
    }
    Some(reason)
}

// Downloads a mod file to a staging folder after checking its scan, contents, link and checksum.
async fn fetch_gb_file(
    app: &App,
    profile_id: &str,
    mod_id: u64,
    file_id: u64,
    label: &str,
    cancel: Option<Arc<AtomicBool>>,
) -> Result<Fetched, String> {
    let claim = InFlight::claim(profile_id, mod_id, file_id, cancel)
        .ok_or_else(|| format!("{label} is already downloading. Wait for it to finish."))?;
    let cancel = claim.cancel.clone();
    let publish = |message: &str, percent: f64| super::publish_progress(app, profile_id, message, percent);

    let listing = get_json(&format!("{API}/Mod/{mod_id}/DownloadPage")).await?;
    let file = wanted_file(&listing, file_id).cloned().ok_or("That file is no longer available.")?;

    let av = file.get("_sAvResult").and_then(Value::as_str).unwrap_or("unknown");
    if !av.eq_ignore_ascii_case(CLEAN_AV_RESULT) {
        log::warn!("gamebanana: refusing file {file_id} — AV result \"{av}\"");
        return Err(format!("GameBanana's virus scan reported \"{av}\" for this file, so Peebify won't install it."));
    }

    let download_url =
        file.get("_sDownloadUrl").and_then(Value::as_str).ok_or("That file has no download link.")?.to_string();
    if !download_url.starts_with("https://") {
        log::warn!("gamebanana: refusing file {file_id} — download link is not HTTPS ({download_url})");
        return Err("GameBanana gave a download link that is not secure, so Peebify won't install it.".to_string());
    }
    let kind = game_profiles::mod_kind(game_profiles::profile(profile_id)).unwrap_or(ModKind::Xxmi);
    if let Some(refusal) = refused_by_contents(&listing, &file, kind).await {
        log::info!("gamebanana: file {file_id} of mod {mod_id} is not downloaded: {refusal}");
        return Err(refusal);
    }
    let file_name = archive_file_name(file.get("_sFile").and_then(Value::as_str).unwrap_or("mod.zip"));
    let expected_md5 = file.get("_sMd5Checksum").and_then(Value::as_str).map(str::to_string);
    let listed_size = file.get("_nFilesize").and_then(Value::as_u64).unwrap_or(0);
    let split = expected_md5.is_some() && listed_size >= SPLIT_MIN_BYTES;

    publish(&format!("Downloading {label}…"), 1.0);
    let progress = ProgressGuard::new(|| super::finish_progress(app, profile_id, true));

    let state = app.backend();
    let downloads_root = state.user_data.join("mods").join(".downloads");
    super::files::prune_stale_staging(&downloads_root, std::time::Duration::from_secs(60 * 60 * 24));
    let staging: PathBuf = downloads_root.join(format!("{mod_id}-{file_id}-{}", crate::backend::now_ms()));
    std::fs::create_dir_all(&staging).map_err(|e| format!("Could not prepare a download: {e}"))?;
    let archive = staging.join(&file_name);

    let downloaded = http::with_retry(
        || async {
            let fetched = download(&download_url, &archive, listed_size, split, &cancel, |p| {
                publish(&format!("Downloading {label}…"), (p * 0.8).clamp(1.0, 99.0))
            })
            .await;
            match fetched {
                Ok(()) => archive_sanity_check(&archive).map(Ok),
                Err(e) => Ok(Err(e)),
            }
        },
        3,
        1000,
        "GameBanana mod download",
    )
    .await
    .and_then(|r| r);
    if let Err(e) = downloaded {
        if e == fs_util::CANCELLED_MSG {
            log::info!("gamebanana: download of {file_name} cancelled");
        }
        host::remove_dir(&staging).await;
        return Err(e);
    }

    if let Some(expected) = expected_md5.as_deref() {
        publish(&format!("Verifying {label}…"), 85.0);
        let hash_path = archive.clone();
        let hash_cancel = cancel.clone();
        let hashed = host::spawn_blocking(move || {
            fs_util::md5_file(&hash_path, &mut || hash_cancel.load(Ordering::SeqCst), &mut |_| {})
        })
        .await
        .map_err(|e| e.to_string())
        .and_then(|r| r);
        match hashed {
            Ok(actual) if actual.eq_ignore_ascii_case(expected) => {}
            Err(e) if e == fs_util::CANCELLED_MSG => {
                log::info!("gamebanana: download of {file_name} cancelled while it was verified");
                host::remove_dir(&staging).await;
                return Err(e);
            }
            Ok(actual) => {
                host::remove_dir(&staging).await;
                log::warn!("gamebanana: md5 mismatch for {file_name} ({actual} != {expected})");
                return Err(
                    "The downloaded file didn't match GameBanana's checksum, so it wasn't installed.".to_string()
                );
            }
            Err(e) => {
                host::remove_dir(&staging).await;
                log::warn!("gamebanana: could not hash {file_name}: {e}");
                return Err(
                    "Peebify couldn't check the downloaded file against GameBanana's checksum, so it wasn't installed."
                        .to_string(),
                );
            }
        }
    }

    progress.disarm();
    Ok(Fetched { staging, archive, listing, file, file_id, _claim: claim })
}

// Fetches chosen fields for many mods in batches, failing only when every batch failed.
async fn mod_multi(ids: &[u64], properties: &str) -> Result<HashMap<u64, Value>, String> {
    let requests = ids.chunks(MULTI_CHUNK).map(|chunk| {
        let csv = chunk.iter().map(u64::to_string).collect::<Vec<_>>().join(",");
        let url = format!("{API}/Mod/Multi?_csvRowIds={csv}&_csvProperties={properties}");
        async move { (csv, get_json(&url).await) }
    });
    let mut out = HashMap::new();
    let mut succeeded = 0usize;
    let mut last_error = None;
    for (csv, result) in futures_util::future::join_all(requests).await {
        let json = match result {
            Ok(json) => json,
            Err(e) => {
                log::info!("gamebanana: skipped a batch of mods ({csv}) that GameBanana refused: {e}");
                last_error = Some(e);
                continue;
            }
        };
        succeeded += 1;
        for record in json.as_array().map(Vec::as_slice).unwrap_or_default() {
            if let Some(id) = record.get("_idRow").and_then(Value::as_u64) {
                out.insert(id, record.clone());
            }
        }
    }
    match last_error {
        Some(e) if succeeded == 0 => Err(e),
        _ => Ok(out),
    }
}

// ------------ Finding A Mod's Page ------------
// Finds the GameBanana file a mod on this PC came from: the same archive by its checksum, or one that holds the same
// files. A name only says where to look; a mod is never linked on its name alone.

const LOOK_SEARCH_PAGES: u64 = 2;

const MOST_COMPARED: usize = 8;

const COMPARED_AT_ONCE: usize = 4;

const COMPARE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

const PLAIN_WORDS: [&str; 22] = [
    "and", "complete", "disabled", "final", "fix", "fixed", "for", "full", "mod", "mods", "new", "nsfw", "outfit",
    "release", "series", "sfw", "skin", "the", "update", "updated", "version", "with",
];

const UNCOMPARED_TYPES: [&str; 10] = ["gif", "html", "jpeg", "jpg", "md", "mp4", "png", "txt", "url", "webp"];

pub(super) struct Page {
    pub title: String,
    pub root: Option<String>,
    pub source: Value,
}

struct Candidate<'a> {
    record: &'a Value,
    file: &'a Value,
    same_name: bool,
    fit: usize,
}

struct Local {
    path: PathBuf,
    size: u64,
}

struct Remote {
    path: String,
    plain: String,
    content: Option<(u64, u32)>,
}

// Drops the five characters GameBanana ends an upload's file name with.
fn without_upload_mark(name: &str) -> &str {
    match name.rsplit_once('_') {
        Some((stem, mark)) if mark.len() == 5 && mark.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) => stem,
        _ => name,
    }
}

// Splits a name into its lowercase words, at every sign and where a capital follows a small letter.
fn words_of(name: &str) -> Vec<String> {
    let mut spaced = String::with_capacity(name.len());
    let mut small = false;
    for c in name.chars() {
        if small && c.is_uppercase() {
            spaced.push(' ');
        }
        small = c.is_lowercase();
        spaced.push(if c.is_alphanumeric() { c } else { ' ' });
    }
    spaced.to_lowercase().split_whitespace().map(str::to_string).collect()
}

// Tells whether a folder and an upload have the same name, as GameBanana writes spaces and capitals its own way.
fn is_same_name(a: &str, b: &str) -> bool {
    let plain = |name: &str| {
        let words = name.split(|c: char| !c.is_alphanumeric()).filter(|word| !word.is_empty());
        words.map(str::to_lowercase).collect::<Vec<_>>()
    };
    plain(a) == plain(b)
}

// Tells whether a word can be searched for: not a number, a version or too short to mean anything.
fn is_telling(word: &str) -> bool {
    let version = word.len() < 5 && word.trim_start_matches('v').starts_with(|c: char| c.is_ascii_digit());
    !version && !word.bytes().all(|b| b.is_ascii_digit()) && (word.len() > 2 || !word.is_ascii())
}

// Cuts the game's own words, longest first, out of a word they were written together with.
fn cut_out(word: &str, known: &[String], about: &mut Vec<String>, own: &mut Vec<String>) {
    let inside = known.iter().filter(|k| k.len() > 3 || k.as_str() == word);
    let found = inside.filter_map(|k| Some((k, word.find(k.as_str())?))).max_by_key(|(k, _)| k.len());
    if let Some((k, at)) = found {
        cut_out(&word[..at], known, about, own);
        about.push(k.clone());
        return cut_out(&word[at + k.len()..], known, about, own);
    }
    let word = word.strip_suffix("mods").or_else(|| word.strip_suffix("mod")).unwrap_or(word);
    if is_telling(word) && !PLAIN_WORDS.contains(&word) {
        own.push(word.to_string());
    }
}

// Sorts a mod's name into the game's own words in it, like its character, and the words that are the mod's.
fn name_words(name: &str, known: &[String]) -> (Vec<String>, Vec<String>) {
    let (mut about, mut own) = (Vec::new(), Vec::new());
    for word in words_of(without_upload_mark(name)) {
        cut_out(&word, known, &mut about, &mut own);
    }
    (about, own)
}

// Finds the mods a search for the words gives, with the most liked ones named after its longest word or character.
async fn look_for(gb_id: u64, about: &[String], own: &[String]) -> Result<Vec<Value>, String> {
    let q = Query { gb_id, sort: "likes".to_string(), query: [about, own].concat().join(" "), category: None };
    let longest = |words: &[String]| words.iter().max_by_key(|word| word.chars().count()).cloned();
    let named = [(longest(own), 1), (longest(about), 2)].into_iter().filter_map(|(word, most)| Some((word?, most)));
    let named = named.map(|(word, most)| {
        let q = &q;
        async move { listing(|page| q.name_url(&word, page), RAW_PER_PAGE, most).await }
    });
    let search = listing(|page| q.search_url(page), SEARCH_PER_PAGE, LOOK_SEARCH_PAGES);
    let (search, named) = tokio::try_join!(search, futures_util::future::try_join_all(named))?;
    let mut found = search.0;
    found.extend(named.into_iter().flat_map(|(records, ..)| records));
    let mut seen = HashSet::new();
    found.retain(|r| r.get("_idRow").and_then(Value::as_u64).is_some_and(|id| seen.insert(id)));
    Ok(found)
}

// Lists the clean files of the found mods, one named like the mod first and then by how many of its words fit.
fn candidates<'a>(
    name: &str,
    (about, own): (&[String], &[String]),
    records: &'a [Value],
    files: &'a HashMap<u64, Value>,
) -> Vec<Candidate<'a>> {
    let mut out = Vec::new();
    for record in records {
        let title = text(record, "_sName").unwrap_or_default();
        let listed = files.get(&number(record, "_idRow")).and_then(|found| found.get("_aFiles")?.as_array());
        for file in listed.into_iter().flatten().filter(|file| is_clean_file(file)) {
            let file_name = text(file, "_sFile").unwrap_or_default();
            let stem = file_name.rsplit_once('.').map_or(file_name.as_str(), |(stem, _)| stem);
            let letters = words_of(&format!("{title} {stem}")).concat();
            let count = |words: &[String]| words.iter().filter(|word| letters.contains(word.as_str())).count();
            let (same_name, fit) = (is_same_name(stem, name), 2 * count(own) + count(about));
            if same_name || fit > 0 {
                out.push(Candidate { record, file, same_name, fit });
            }
        }
    }
    out.sort_by_key(|c| (!c.same_name, std::cmp::Reverse((c.fit, number(c.file, "_tsDateAdded")))));
    out
}

// Returns a path as two copies of a mod are compared by, or nothing for a file that isn't part of how it works.
fn plain_path(path: &str) -> Option<String> {
    let steps = path.split(['/', '\\']).filter(|step| !step.is_empty());
    let steps: Vec<String> = steps.map(|step| super::display_name_of(step).to_lowercase()).collect();
    let name = steps.last()?;
    let (_, kind) = name.rsplit_once('.')?;
    let skipped = UNCOMPARED_TYPES.contains(&kind)
        || matches!(name.as_str(), ".ds_store" | "desktop.ini" | "thumbs.db")
        || steps.iter().any(|step| super::files::is_mac_metadata(step));
    (!skipped).then(|| steps.join("/"))
}

// Lists the files that make up a mod's folder, by the path they are compared by.
fn local_files(dir: &std::path::Path) -> BTreeMap<String, Local> {
    let listed = super::arrivals::files_in(dir).into_iter();
    listed.filter_map(|(path, size)| Some((plain_path(&path)?, Local { path: dir.join(path), size }))).collect()
}

// Lists the files in GameBanana's own listing of an archive, whose folders are maps, or lists when only files are in.
fn tree_paths(node: &Value, folder: &str, out: &mut Vec<String>) {
    let items: Vec<(Option<&String>, &Value)> = match node {
        Value::Array(items) => items.iter().map(|item| (None, item)).collect(),
        Value::Object(items) => items.iter().map(|(name, item)| (Some(name), item)).collect(),
        _ => Vec::new(),
    };
    for (name, item) in items {
        match (item.as_str(), name) {
            (Some(file), _) => out.push(format!("{folder}{file}")),
            (None, Some(name)) => tree_paths(item, &format!("{folder}{name}/"), out),
            (None, None) => tree_paths(item, folder, out),
        }
    }
}

// Asks GameBanana which files an archive of its holds, giving none when it never listed them.
async fn archive_paths(file: &Value) -> Result<Vec<String>, String> {
    let listed = get_json(&format!("{API}/File/{}", id_of(file))).await?;
    let mut paths = Vec::new();
    tree_paths(listed.get("_aArchiveFileTree").unwrap_or(&Value::Null), "", &mut paths);
    Ok(paths)
}

// Lists what a GameBanana file holds, with sizes and checksums for a zip, reading only its index and never the mod.
async fn remote_files(file: &Value) -> Result<Vec<Remote>, String> {
    use crate::backend::downloads::{manifest, members};

    let remote = |path: &str, content| Some(Remote { path: path.to_string(), plain: plain_path(path)?, content });
    let is_zip = text(file, "_sFile").is_some_and(|name| name.to_lowercase().ends_with(".zip"));
    let url = text(file, "_sDownloadUrl").filter(|url| is_zip && url.starts_with("https://"));
    let Some(url) = url else {
        return Ok(archive_paths(file).await?.iter().filter_map(|path| remote(path, None)).collect());
    };
    let cancel = Arc::new(AtomicBool::new(false));
    let job: Arc<dyn peebify_transfer::JobHooks> = Arc::new(http::ToolJob::new(Arc::clone(&cancel)));
    let packs = Arc::from([manifest::Pack { url: url.into(), size: number(file, "_nFilesize") }]);
    let listed = tokio::time::timeout(COMPARE_TIMEOUT, members::listing(&packs, &job)).await;
    cancel.store(true, Ordering::SeqCst);
    let entries = listed.map_err(|_| "its file list took too long to read".to_string())??;
    let checksum = |entry: &manifest::Entry| match entry.hash {
        manifest::Hash::Crc32(crc) => Some((entry.size, crc)),
        _ => None,
    };
    Ok(entries.iter().filter_map(|entry| remote(&entry.path, checksum(entry))).collect())
}

// Returns the zip checksum of a file on this PC, or nothing when it cannot be read.
fn crc_of(path: &std::path::Path) -> Option<u32> {
    use std::io::Read;

    let mut file = std::fs::File::open(path).ok()?;
    let mut hasher = crc32fast::Hasher::new();
    let mut buffer = vec![0u8; 1 << 20];
    loop {
        match file.read(&mut buffer).ok()? {
            0 => return Some(hasher.finalize()),
            read => hasher.update(&buffer[..read]),
        }
    }
}

// Returns where in an archive a mod's folder starts and how many files differ, or nothing when it isn't the same mod.
fn same_files(local: &BTreeMap<String, Local>, remote: &[Remote]) -> Option<(String, usize)> {
    let starts: BTreeSet<&str> = local
        .keys()
        .take(5)
        .flat_map(|path| remote.iter().filter_map(move |r| r.plain.strip_suffix(path.as_str())))
        .filter(|start| start.is_empty() || start.ends_with('/'))
        .collect();
    let is_ini = |path: &str| path.ends_with(".ini");
    let only_inis = local.keys().all(|path| is_ini(path));
    starts.into_iter().find_map(|start| {
        let inside: BTreeMap<&str, &Remote> =
            remote.iter().filter_map(|r| Some((r.plain.strip_prefix(start)?, r))).collect();
        let first = inside.values().next()?;
        let known = first.content.is_some();
        // Players and Peebify change a mod's ini files, so the other files are the ones whose contents are compared.
        let counts = |path: &str| !known || only_inis || !is_ini(path);
        let ours = local.keys().filter(|path| counts(path)).count();
        let most = ours.max(inside.keys().filter(|path| counts(path)).count());
        let enough = |same: usize| match known {
            true => same > 0 && same * 10 >= most * 9,
            false => same > 3 && same * 20 >= most * 19,
        };
        let mut same: Vec<(&str, &Local, &Remote)> = local
            .iter()
            .filter_map(|(path, file)| Some((path.as_str(), file, *inside.get(path.as_str())?)))
            .filter(|(_, file, r)| r.content.is_none_or(|(size, _)| size == file.size))
            .collect();
        let counted = |same: &[(&str, &Local, &Remote)]| same.iter().filter(|(path, ..)| counts(path)).count();
        if !enough(counted(&same)) {
            return None;
        }
        same.retain(|(_, file, r)| r.content.is_none_or(|(_, crc)| crc_of(&file.path) == Some(crc)));
        if !enough(counted(&same)) {
            return None;
        }
        let steps = first.path.split(['/', '\\']).filter(|step| !step.is_empty());
        let root = steps.take(start.matches('/').count()).collect::<Vec<_>>().join("/");
        Some((root, local.len().max(inside.len()) - same.len()))
    })
}

// Picks the proven file with the mod's name, else the one that differs least, then the newest, if all are of one mod.
fn pick_proven<'a>(proven: Vec<(&'a Candidate<'a>, String, usize)>) -> Option<(&'a Candidate<'a>, String)> {
    let pages: HashSet<i64> = proven.iter().map(|(c, ..)| id_of(c.record)).collect();
    let fit = |(c, _, differ): &(&Candidate, String, usize)| {
        (!c.same_name, *differ, std::cmp::Reverse(number(c.file, "_tsDateAdded")))
    };
    let best = proven.into_iter().min_by_key(fit)?;
    (best.0.same_name || pages.len() == 1).then_some((best.0, best.1))
}

// Builds what the library keeps for a mod found on GameBanana, its picture included.
fn page_of(found: &Candidate, root: Option<String>) -> Page {
    let title = text(found.record, "_sName").unwrap_or_default();
    let source = json!({
        "kind": "gamebanana",
        "gbModId": id_of(found.record),
        "gbFileId": id_of(found.file),
        "version": text(found.file, "_sVersion"),
        "thumbnailUrl": preview_url(found.record),
        "label": title,
        super::arrivals::UPLOADED: number(found.file, "_tsDateAdded"),
    });
    Page { title, root, source }
}

// Finds the GameBanana file a mod's folder came from by its names and its archive's checksum, or nothing without proof.
pub(super) async fn find_page(
    app: &App,
    game_id: &str,
    names: &[String],
    md5: Option<&str>,
    dir: PathBuf,
) -> Result<Option<Page>, String> {
    use futures_util::StreamExt;

    let Some(gb_id) = game_profiles::mod_gamebanana_id(game_profiles::profile(game_id)) else {
        return Ok(None);
    };
    let listed = categories(app, game_id.to_string()).await?;
    let known: BTreeSet<String> = listed.all.iter().chain(&listed.characters).flat_map(|c| words_of(&c.name)).collect();
    let known: Vec<String> = known.into_iter().filter(|word| is_telling(word)).collect();
    let local = Arc::new(host::spawn_blocking(move || local_files(&dir)).await.map_err(|e| e.to_string())?);
    for name in names {
        let (about, own) = name_words(name, &known);
        if about.is_empty() && own.is_empty() {
            continue;
        }
        let records = look_for(gb_id, &about, &own).await?;
        let ids: Vec<u64> = records.iter().map(|record| number(record, "_idRow")).collect();
        let files = match mod_multi(&ids, "_idRow,_aFiles").await {
            Err(e) if is_bad_request(&e) => HashMap::new(),
            files => files?,
        };
        let listed = candidates(name, (&about, &own), &records, &files);
        let is_archive = |c: &&Candidate| {
            text(c.file, "_sMd5Checksum").zip(md5).is_some_and(|(listed, md5)| listed.eq_ignore_ascii_case(md5))
        };
        if let Some(found) = listed.iter().find(is_archive) {
            return Ok(Some(page_of(found, None)));
        }
        let mut proven = Vec::new();
        let at_once = if listed.first().is_some_and(|c| c.same_name) { 1 } else { COMPARED_AT_ONCE };
        let reads = listed.iter().take(MOST_COMPARED).map(|c| async move { (c, remote_files(c.file).await) });
        let mut reads = futures_util::stream::iter(reads.collect::<Vec<_>>()).buffered(at_once);
        while let Some((candidate, remote)) = reads.next().await {
            let remote = match remote {
                Ok(remote) => remote,
                Err(e) => {
                    log::info!("gamebanana: file {} could not be compared: {e}", id_of(candidate.file));
                    continue;
                }
            };
            if !candidate.same_name && remote.iter().any(|r| r.content.is_none()) {
                continue;
            }
            let local = Arc::clone(&local);
            let start = host::spawn_blocking(move || same_files(&local, &remote)).await.map_err(|e| e.to_string())?;
            proven.extend(start.map(|(start, differ)| (candidate, start, differ)));
            if candidate.same_name && !proven.is_empty() {
                break;
            }
        }
        if let Some((found, start)) = pick_proven(proven) {
            return Ok(Some(page_of(found, Some(start))));
        }
    }
    Ok(None)
}

// Forgets a game's last update check, so the next one covers the mods linked since.
pub(super) fn forget_updates(game_id: &str) {
    UPDATE_CACHE.remove(game_id);
}

// ------------ Mod Updates ------------
// Checks whether newer files exist for installed GameBanana mods and updates them on request.

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ModUpdate {
    pub mod_id: String,
    pub name: String,
    pub file_id: i64,
    pub version: Option<String>,
    pub removed: bool,
}

// Finds installed GameBanana mods with a newer upload, cached for an hour unless forced.
pub(crate) async fn check_updates(app: &App, game_id: Option<String>, force: bool) -> Result<Vec<ModUpdate>, String> {
    use futures_util::StreamExt;

    let profile = super::game_profile(app, game_id.as_deref())?;
    let game_id = game_profiles::profile_id(profile).to_string();

    if !force {
        if let Some(cached) = UPDATE_CACHE.get(&game_id) {
            return Ok(cached);
        }
    }

    let entries = super::files::gamebanana_entries(app, &game_id);
    if entries.is_empty() {
        UPDATE_CACHE.set(&game_id, Vec::new());
        return Ok(Vec::new());
    }

    let ids: Vec<u64> = entries.iter().map(|e| e.gb_mod_id).collect::<HashSet<u64>>().into_iter().collect();
    let records = match mod_multi(&ids, "_idRow,_tsDateUpdated,_tsDateModified,_sVersion").await {
        Ok(records) => records,
        Err(e) => {
            log::warn!("gamebanana: update check failed: {e}");
            return Err(e);
        }
    };

    let candidates: Vec<(usize, u64)> = entries
        .iter()
        .enumerate()
        .filter(|(_, entry)| {
            let Some(record) = records.get(&entry.gb_mod_id) else {
                return false;
            };
            let updated = number(record, "_tsDateUpdated").max(number(record, "_tsDateModified"));
            match entry.installed_at {
                Some(installed) => updated as i64 > installed,
                None => true,
            }
        })
        .map(|(index, entry)| (index, entry.gb_mod_id))
        .collect();

    let checks: Vec<(usize, Result<Value, String>)> = futures_util::stream::iter(candidates)
        .map(|(index, gb_mod_id)| async move {
            let listing = get_json(&format!("{API}/Mod/{gb_mod_id}/DownloadPage")).await;
            (index, listing)
        })
        .buffer_unordered(UPDATE_PARALLELISM)
        .collect()
        .await;

    let mut updates = Vec::new();
    for (index, listing) in checks {
        let entry = &entries[index];
        let listing = match listing {
            Ok(listing) => listing,
            Err(e) => {
                log::warn!("gamebanana: could not read files for \"{}\": {e}", entry.name);
                continue;
            }
        };
        let Some(newest) = update_target(&listing, entry.gb_file_id) else {
            if file_removed(&listing, entry.gb_file_id) {
                log::info!("gamebanana: the installed file of \"{}\" was removed, so the player picks one", entry.name);
                let name = entry.name.clone();
                updates.push(ModUpdate { mod_id: entry.mod_id.clone(), name, removed: true, ..ModUpdate::default() });
            }
            continue;
        };
        let Some(newest_id) = newest.get("_idRow").and_then(Value::as_u64) else {
            continue;
        };
        if newest_id == entry.gb_file_id {
            continue;
        }
        let version = newest
            .get("_sVersion")
            .and_then(Value::as_str)
            .filter(|v| !v.is_empty())
            .or_else(|| records.get(&entry.gb_mod_id)?.get("_sVersion")?.as_str());
        updates.push(ModUpdate {
            mod_id: entry.mod_id.clone(),
            name: entry.name.clone(),
            file_id: newest_id as i64,
            version: version.map(str::to_string),
            removed: false,
        });
    }
    updates.sort_by_cached_key(|update| update.name.to_lowercase());

    log::info!("gamebanana: {} of {} installed mod(s) for {game_id} have a newer upload", updates.len(), entries.len());
    UPDATE_CACHE.set(&game_id, updates.clone());
    Ok(updates)
}

// Replaces an installed GameBanana mod with its newer file and gives its folder, or none when cancelled.
pub(crate) async fn update_mod(
    app: &App,
    game_id: Option<String>,
    local_id: String,
    file_id: Option<i64>,
) -> Result<Option<String>, String> {
    if !super::master_enabled(app) {
        return Err("Turn on mod support first.".to_string());
    }
    let profile = super::game_profile(app, game_id.as_deref())?;
    let game_id = game_profiles::profile_id(profile).to_string();
    let Some(variant) = game_profiles::mod_variant(profile).map(str::to_string) else {
        return Err(format!("{} can't use mods.", game_profiles::display_name(profile)));
    };
    if local_id.is_empty() {
        return Err("No mod was specified.".to_string());
    }
    let Some(entry) = super::files::gamebanana_entries(app, &game_id).into_iter().find(|e| e.mod_id == local_id) else {
        return Err("That mod did not come from GameBanana, or it is no longer installed.".to_string());
    };

    let chosen = file_id.and_then(|id| u64::try_from(id).ok());
    let cached_target = || {
        UPDATE_CACHE
            .get(&game_id)
            .and_then(|list| list.into_iter().find(|u| u.mod_id == local_id))
            .and_then(|u| u64::try_from(u.file_id).ok())
            .filter(|file_id| *file_id > 0)
    };
    let file_id = match chosen.or_else(cached_target) {
        Some(id) => id,
        None => {
            let listing = get_json(&format!("{API}/Mod/{}/DownloadPage", entry.gb_mod_id)).await?;
            match update_target(&listing, entry.gb_file_id).and_then(|f| f.get("_idRow")?.as_u64()) {
                Some(id) => id,
                None if file_removed(&listing, entry.gb_file_id) => {
                    return Err(format!("{}'s file was removed from GameBanana. Pick another one there.", entry.name));
                }
                None => return Err(format!("{} is already up to date.", entry.name)),
            }
        }
    };
    if file_id == entry.gb_file_id {
        return Err(format!("{} is already up to date.", entry.name));
    }

    let label = entry.name.clone();
    let publish = |message: &str, percent: f64| super::publish_progress(app, &game_id, message, percent);
    let fetched = match fetch_gb_file(app, &game_id, entry.gb_mod_id, file_id, &label, None).await {
        Ok(fetched) => fetched,
        Err(e) if e == fs_util::CANCELLED_MSG => return Ok(None),
        Err(e) => return Err(e),
    };
    if fetched.cancel_requested(app, &game_id) {
        return Ok(None);
    }

    let updating = format!("Updating {label}…");
    publish(&updating, INSTALL_PERCENT);
    let thumbnail = preview_url(&fetched.listing).or_else(|| entry.thumbnail_url.clone());
    let source = gb_source(&fetched, entry.gb_mod_id, file_id, thumbnail);
    let result = super::files::replace_mod(
        app,
        &game_id,
        &variant,
        &entry.folder,
        &fetched.archive,
        source,
        Some((&updating, INSTALL_PERCENT, 99.0)),
    )
    .await;
    host::remove_dir(&fetched.staging).await;

    match result {
        Ok(folder) => {
            super::finish_progress(app, &game_id, false);
            if let Some(mut list) = UPDATE_CACHE.get(&game_id) {
                list.retain(|u| u.mod_id != local_id);
                UPDATE_CACHE.set(&game_id, list);
            }
            super::notify_mods_changed(app, &game_id);
            Ok(Some(folder))
        }
        Err(e) => {
            super::finish_progress(app, &game_id, true);
            Err(e)
        }
    }
}

// ------------ Archive Downloads ------------
// The actual file download, with a size cap and a quick sanity check on the archive.
const OVERSIZED_DOWNLOAD: &str =
    "GameBanana sent more data than the file size it announced, so the download was stopped.";

const TOO_LARGE_DOWNLOAD: &str = "GameBanana sent a file larger than 8 GB, so the download was stopped.";

const MAX_ARCHIVE_BYTES: u64 = 8 << 30;

const SPLIT_MIN_BYTES: u64 = 4 << 20;

// Returns why a download must stop when it grows past its announced size or the 8 GB cap.
fn download_refusal(received: u64, announced: u64) -> Option<&'static str> {
    if announced > MAX_ARCHIVE_BYTES {
        Some(TOO_LARGE_DOWNLOAD)
    } else if announced > 0 {
        (received > announced).then_some(OVERSIZED_DOWNLOAD)
    } else {
        (received > MAX_ARCHIVE_BYTES).then_some(TOO_LARGE_DOWNLOAD)
    }
}

// Downloads a file to disk with the size limits, split over several connections if asked, stopping on cancel.
async fn download(
    url: &str,
    destination: &std::path::Path,
    listed_size: u64,
    split: bool,
    cancel: &Arc<AtomicBool>,
    mut on_percent: impl FnMut(f64),
) -> Result<(), String> {
    if cancel.load(Ordering::SeqCst) {
        return Err(fs_util::CANCELLED_MSG.to_string());
    }
    let _power = crate::backend::system::platform::TransferGuard::acquire();
    let job = http::ToolJob::new(Arc::clone(cancel));
    let refusal = |received: u64, announced: u64| {
        let announced = if announced > 0 { announced } else { listed_size };
        let refused = download_refusal(received, announced)?;
        log::warn!("gamebanana: {url} is refused ({received} received, {announced} announced): {refused}");
        Some(refused.to_string())
    };
    let mut on_progress = |written: u64, announced: u64| {
        let total = if announced > 0 { announced } else { listed_size };
        if total > 0 {
            on_percent((written as f64 / total as f64) * 100.0);
        }
    };
    let transfer = http::shared_transfer();
    let fetched = if split {
        peebify_transfer::download_split(&transfer, &job, url, destination, &refusal, &mut on_progress).await
    } else {
        peebify_transfer::download_stream(&transfer, &job, url, destination, &refusal, &mut on_progress).await
    };
    fetched
        .map(|_| ())
        .map_err(|e| if e == peebify_transfer::files::CANCELLED { fs_util::CANCELLED_MSG.to_string() } else { e })
}

// Checks that a downloaded file is not empty and not a web page sent in place of the mod.
fn archive_sanity_check(path: &std::path::Path) -> Result<(), String> {
    use std::io::Read;

    let mut head = [0u8; 512];
    let read = std::fs::File::open(path)
        .and_then(|mut f| f.read(&mut head))
        .map_err(|e| format!("Could not read the downloaded file: {e}"))?;
    if read == 0 {
        return Err("The downloaded file was empty.".to_string());
    }
    let text = String::from_utf8_lossy(&head[..read]);
    let start = text.trim_start().to_ascii_lowercase();
    if start.starts_with("<!doctype") || start.starts_with("<html") {
        return Err("GameBanana sent back a web page instead of the mod file. Try again in a moment.".to_string());
    }
    Ok(())
}

// Returns a safe file name for a downloaded archive, keeping its extension.
fn archive_file_name(raw: &str) -> String {
    let (stem, extension) = match raw.rsplit_once('.') {
        Some((stem, extension)) if !stem.trim().is_empty() => (stem, fs_util::sanitize_folder_name(extension)),
        _ => (raw, String::new()),
    };
    let stem = fs_util::sanitize_folder_name(stem);
    let stem = if stem.is_empty() { "mod".to_string() } else { stem };
    if extension.is_empty() {
        stem
    } else {
        format!("{stem}.{extension}")
    }
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use super::InFlight;

    // ------------ GameBanana Tests ------------
    // Covers feed paging, in flight installs, update picking and download limits.

    #[test]
    fn in_flight_refuses_duplicate_until_released() {
        let first = InFlight::claim("test-a", 9_000_001, 7, None).expect("first claim");
        assert!(InFlight::claim("test-a", 9_000_001, 7, None).is_none());
        let other = InFlight::claim("test-a", 9_000_001, 8, None).expect("different file");
        drop(first);
        assert!(InFlight::claim("test-a", 9_000_001, 7, None).is_some());
        drop(other);
    }

    #[test]
    fn progress_is_finished_on_an_early_return_but_not_once_handed_on() {
        use super::ProgressGuard;
        use std::cell::Cell;

        let finished = Cell::new(0);
        let prepare = || -> Result<(), String> {
            let _progress = ProgressGuard::new(|| finished.set(finished.get() + 1));
            std::fs::create_dir_all("\0").map_err(|e| format!("Could not prepare a download: {e}"))?;
            Ok(())
        };
        assert!(prepare().is_err());
        assert_eq!(finished.get(), 1);

        ProgressGuard::new(|| finished.set(finished.get() + 1)).disarm();
        assert_eq!(finished.get(), 1);
    }

    #[test]
    fn cancel_stops_only_its_own_download() {
        use super::cancel_fetches;
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::Arc;

        let restore_flag = Arc::new(AtomicBool::new(false));
        let restore = InFlight::claim("test-b", 9_000_002, 1, Some(restore_flag.clone())).expect("restore");
        let first = InFlight::claim("test-b", 9_000_002, 2, None).expect("first");
        let second = InFlight::claim("test-b", 9_000_002, 3, None).expect("second");
        let elsewhere = InFlight::claim("test-c", 9_000_002, 4, None).expect("other game");

        assert_eq!(cancel_fetches("test-b"), 2);
        assert!(first.cancel.load(Ordering::SeqCst));
        assert!(second.cancel.load(Ordering::SeqCst));

        let third = InFlight::claim("test-b", 9_000_002, 5, None).expect("third");
        assert!(!third.cancel.load(Ordering::SeqCst));
        assert_eq!(cancel_fetches("test-b"), 3);
        assert!(third.cancel.load(Ordering::SeqCst));
        assert!(!restore_flag.load(Ordering::SeqCst));
        assert!(!elsewhere.cancel.load(Ordering::SeqCst));

        restore_flag.store(true, Ordering::SeqCst);
        assert!(restore.cancel.load(Ordering::SeqCst));
        drop((restore, first, second, third, elsewhere));
    }

    #[test]
    fn downloads_stop_past_the_announced_size_or_the_hard_cap() {
        use super::{download_refusal, MAX_ARCHIVE_BYTES, OVERSIZED_DOWNLOAD, TOO_LARGE_DOWNLOAD};
        assert_eq!(download_refusal(0, 1_000), None);
        assert_eq!(download_refusal(1_000, 1_000), None);
        assert_eq!(download_refusal(1_001, 1_000), Some(OVERSIZED_DOWNLOAD));
        assert_eq!(download_refusal(0, 0), None);
        assert_eq!(download_refusal(MAX_ARCHIVE_BYTES, 0), None);
        assert_eq!(download_refusal(MAX_ARCHIVE_BYTES + 1, 0), Some(TOO_LARGE_DOWNLOAD));
        assert_eq!(download_refusal(0, MAX_ARCHIVE_BYTES + 1), Some(TOO_LARGE_DOWNLOAD));
    }

    #[test]
    fn archive_names_keep_their_extension_and_avoid_devices() {
        use super::archive_file_name;
        assert_eq!(archive_file_name("nul.zip"), "nul_.zip");
        assert_eq!(archive_file_name("Keqing Summer.7z"), "Keqing Summer.7z");
        assert_eq!(archive_file_name("a:b.rar"), "a_b.rar");
        assert_eq!(archive_file_name(""), "mod");
        assert_eq!(archive_file_name(".zip"), ".zip");
        assert!(!archive_file_name("../x.zip").contains(['/', '\\']));
    }

    #[test]
    fn descriptions_decode_entities_and_keep_paragraphs() {
        use super::html_to_text;
        assert_eq!(
            html_to_text("<p>Don&#039;t &ldquo;touch&rdquo; &amp;lt;this&gt;&hellip;</p><p>Second&#x21;</p>"),
            "Don't \u{201C}touch\u{201D} &lt;this>\u{2026}\n\nSecond!"
        );
        assert_eq!(html_to_text("a<br>b<br><br><br>c"), "a\nb\n\nc");
        assert_eq!(html_to_text("<ul><li>one</li><li>two</li></ul>"), "one\ntwo");
        assert_eq!(html_to_text("R&D &unknown; & &#0; 5 &lt 6"), "R&D &unknown; & &#0; 5 &lt 6");
        assert_eq!(html_to_text("<script>x</script>&nbsp;hi&#160;there"), "hi there");
    }

    fn file(id: u64, name: &str, added: u64) -> serde_json::Value {
        serde_json::json!({
            "_idRow": id,
            "_sFile": name,
            "_tsDateAdded": added,
            "_sAvResult": "clean",
        })
    }

    fn target_id(listing: &serde_json::Value, installed: u64) -> Option<u64> {
        super::update_target(listing, installed).and_then(|f| f.get("_idRow")).and_then(serde_json::Value::as_u64)
    }

    #[test]
    fn file_family_ignores_versions_and_extension() {
        assert_eq!(super::file_family("Variant_A_v1.2.zip"), "variant a");
        assert_eq!(super::file_family("variant a V1.3.7z"), "variant a");
        assert_ne!(super::file_family("Variant_A.zip"), super::file_family("Variant_B.zip"));
    }

    #[test]
    fn sibling_variant_is_not_an_update() {
        let listing = serde_json::json!({
            "_aFiles": [file(1, "Variant A.zip", 100), file(2, "Variant B.zip", 105)],
        });
        assert_eq!(target_id(&listing, 1), None);
    }

    #[test]
    fn newer_upload_of_the_same_file_is_an_update() {
        let listing = serde_json::json!({
            "_aFiles": [
                file(1, "Variant A v1.zip", 100),
                file(2, "Variant B v1.zip", 105),
                file(3, "Variant A v2.zip", 200),
            ],
        });
        assert_eq!(target_id(&listing, 1), Some(3));
        assert_eq!(target_id(&listing, 3), None);
    }

    #[test]
    fn a_removed_file_is_replaced_only_by_the_one_clean_file_left_else_the_player_picks() {
        let listing = serde_json::json!({
            "_aFiles": [file(4, "Anything.zip", 300), file(5, "Other.zip", 250)],
        });
        assert_eq!(target_id(&listing, 1), None);
        assert!(super::file_removed(&listing, 1));
        assert!(!super::file_removed(&listing, 4));
        let single = serde_json::json!({ "_aFiles": [file(4, "Anything.zip", 300)] });
        assert_eq!(target_id(&single, 1), Some(4));
        assert!(!super::file_removed(&single, 1));
    }

    fn archived(id: u64, name: &str, added: u64) -> serde_json::Value {
        let mut old = file(id, name, added);
        old["_bIsArchived"] = true.into();
        old
    }

    #[test]
    fn a_mods_page_lists_its_archived_files_after_the_current_ones_newest_first() {
        let page = serde_json::json!({
            "_aFiles": [file(3, "map_v1_2.zip", 300)],
            "_aArchivedFiles": [archived(1, "map_v1.zip", 100), archived(2, "map_v1_1.zip", 200)],
        });
        let shown: Vec<(i64, bool)> = super::flatten_files(&page).iter().map(|f| (f.id, f.archived)).collect();
        assert_eq!(shown, [(3, false), (2, true), (1, true)]);
    }

    #[test]
    fn an_archived_file_installs_when_picked() {
        let page = serde_json::json!({
            "_aFiles": [file(3, "map_v1_2.zip", 300)],
            "_aArchivedFiles": [archived(1, "map_v1.zip", 100)],
        });
        let wanted = |id| super::wanted_file(&page, id).and_then(|f| f.get("_idRow")?.as_u64());
        assert_eq!((wanted(1), wanted(3), wanted(9)), (Some(1), Some(3), None));
        assert_eq!(target_id(&page, 3), None);
    }

    fn working(clean: usize, total: Option<u64>, raw_seen: u64, exhausted: bool) -> super::FeedWorkingSet {
        super::FeedWorkingSet {
            clean: std::sync::Arc::new(vec![super::GameBananaMod::default(); clean]),
            raw_seen,
            next_page: 9,
            total,
            exhausted,
            started: std::time::Instant::now(),
        }
    }

    fn search(query: &str, sort: &str) -> super::Query {
        super::Query { gb_id: 20357, sort: sort.to_string(), query: query.to_string(), category: Some(36003) }
    }

    #[test]
    fn names_are_looked_up_whole_and_by_their_longest_word() {
        assert_eq!(search("cantar", "new").name_texts(), ["cantar"]);
        assert_eq!(search("qipao phoenix", "new").name_texts(), ["qipao phoenix", "phoenix"]);
        assert_eq!(search("Carlotta, with a hat", "new").name_texts(), ["with a hat", "Carlotta"]);
        assert!(search(",", "new").name_texts().is_empty());
        let url = search("a & b", "new").name_url("a & b", 2);
        assert!(url.contains("_nPage=2&") && url.contains("Generic_Category%5D=36003"), "{url}");
        assert!(url.ends_with("Generic_Name%5D=contains%2Ca%20%26%20b"), "{url}");
    }

    #[test]
    fn the_exact_name_comes_first_and_other_sorts_keep_fitting_names_on_top() {
        let named = |name: &str, likes: u64| serde_json::json!({ "_sName": name, "_nLikeCount": likes });
        let records = [
            named("Changli dress", 900),
            named("Phoenix of the Qipao", 5),
            named("New Phoenix Qipao", 7),
            named("PHOENIX QIPAO", 1),
        ];
        let order = |sort: &str| {
            let mut matches: Vec<&serde_json::Value> = records.iter().collect();
            super::sort_matches(&search("Phoenix Qipao", sort), &mut matches, &Default::default());
            matches.iter().map(|r| r["_nLikeCount"].as_u64().unwrap()).collect::<Vec<_>>()
        };
        assert_eq!(order("relevance"), [1, 7, 5, 900]);
        assert_eq!(order("likes"), [7, 5, 1, 900]);
    }

    #[test]
    fn a_mod_is_filed_under_its_outermost_and_innermost_category() {
        let link = |id: u64| serde_json::json!({ "_sProfileUrl": format!("https://gamebanana.com/mods/cats/{id}") });
        let record = serde_json::json!({ "_aRootCategory": link(29524), "_aSubCategory": link(36003) });
        assert!(super::filed_under(&record, 29524) && super::filed_under(&record, 36003));
        assert!(!super::filed_under(&record, 1) && !super::filed_under(&serde_json::json!({}), 1));
    }

    #[test]
    fn exhausted_feed_reports_only_reachable_pages() {
        let (pages, more) = super::feed_paging(&working(340, Some(5000), 400, true), 22, 16);
        assert_eq!(pages, 22);
        assert!(!more);
        let (_, more) = super::feed_paging(&working(340, Some(5000), 400, true), 21, 16);
        assert!(more);
    }

    #[test]
    fn open_feed_always_offers_a_next_page() {
        let (pages, more) = super::feed_paging(&working(340, Some(5000), 400, false), 21, 16);
        assert!(more);
        assert!(pages > 21);
    }

    #[test]
    fn only_definitive_thumbnail_answers_are_recorded() {
        use super::{sort_thumbnail_batch, thumbnail_answers};
        use std::collections::{HashMap, HashSet};

        let preview = serde_json::json!({
            "_idRow": 1,
            "_aPreviewMedia": { "_aImages": [{ "_sBaseUrl": "https://img/", "_sFile530": "a.jpg" }] },
        });
        let bare = serde_json::json!({ "_idRow": 2, "_aPreviewMedia": [] });
        let mut records = HashMap::new();
        let mut answered = HashSet::new();
        let mut refused = Vec::new();

        let found = HashMap::from([(1, preview), (2, bare)]);
        sort_thumbnail_batch(&[1, 2, 3], Ok(found), &mut records, &mut answered, &mut refused);
        let bad = || Err("GameBanana returned HTTP 400".to_string());
        sort_thumbnail_batch(&[4, 5], bad(), &mut records, &mut answered, &mut refused);
        sort_thumbnail_batch(&[4], bad(), &mut records, &mut answered, &mut refused);
        let down = Err("GameBanana returned HTTP 503".to_string());
        sort_thumbnail_batch(&[6], down, &mut records, &mut answered, &mut refused);
        assert_eq!(refused, vec![vec![4, 5]]);

        let missing = (1..=6).map(|id| (format!("m{id}"), id)).collect();
        let answers = thumbnail_answers(missing, &records, &answered);
        assert_eq!(
            answers,
            vec![
                ("m1".to_string(), Some("https://img/a.jpg".to_string())),
                ("m2".to_string(), None),
                ("m3".to_string(), None),
                ("m4".to_string(), None),
            ]
        );
    }

    #[test]
    fn a_mod_filed_under_another_game_is_refused_by_name() {
        use crate::backend::library::game_profiles::{GameProfile, ModDefinition};

        let mods = Some(ModDefinition { game_banana_id: Some(20357), ..ModDefinition::BLANK });
        let profile = GameProfile { display_name: "Wuthering Waves", mods, ..GameProfile::BLANK };
        let ours = serde_json::json!({ "_aGame": { "_idRow": 20357, "_sName": "Wuthering Waves" } });
        let theirs = serde_json::json!({ "_aGame": { "_idRow": 8552, "_sName": "Genshin Impact" } });
        assert_eq!(super::wrong_game(&ours, &profile), None);
        let refusal = super::wrong_game(&theirs, &profile).unwrap();
        assert!(refusal.contains("Genshin Impact") && refusal.contains("Wuthering Waves"), "{refusal}");
        assert_eq!(super::wrong_game(&serde_json::json!({}), &profile), None, "an unknown game never blocks");
        let other = GameProfile { display_name: "Other", ..GameProfile::BLANK };
        assert_eq!(super::wrong_game(&theirs, &other), None);
    }

    // ------------ Finding A Mod's Page Tests ------------
    // Which words of a name are searched for, which files a mod is compared by, and what counts as proof.

    fn strings(list: &[&str]) -> Vec<String> {
        list.iter().map(|text| text.to_string()).collect()
    }

    #[test]
    fn a_name_is_split_into_the_games_words_and_the_mods_own() {
        let known = strings(&["ellen", "joe", "jane", "raiden", "shogun"]);
        let words = |name: &str| super::name_words(name, &known);
        assert_eq!(words("EllenJoe_BikiniMod_a1b2c"), (strings(&["ellen", "joe"]), strings(&["bikini"])));
        assert_eq!(words("raidenshogunmaid v2.1"), (strings(&["raiden", "shogun"]), strings(&["maid"])));
        assert_eq!(words("DISABLED Mod Fix 1.0"), (Vec::new(), Vec::new()), "nothing in it says what it is");
        assert_eq!(super::without_upload_mark("maid_a1b2c"), "maid");
        assert_eq!(super::without_upload_mark("maid_dress"), "maid_dress");
        assert_eq!(super::without_upload_mark("maid_a1b2"), "maid_a1b2");
    }

    #[test]
    fn files_are_compared_without_the_off_mark_case_pictures_or_leftovers() {
        let plain = |path: &str| super::plain_path(path);
        assert_eq!(plain("Maid\\DISABLED Body.ini").as_deref(), Some("maid/body.ini"));
        assert_eq!(plain("DISABLED Maid/Body.buf").as_deref(), Some("maid/body.buf"));
        for skipped in ["preview.png", "readme.txt", "Maid/", "Maid/desktop.ini", "__MACOSX/Maid/Body.buf"] {
            assert_eq!(plain(skipped), None, "{skipped}");
        }
    }

    #[test]
    fn gamebananas_own_file_list_is_read_whether_a_folder_is_a_list_or_a_map() {
        let listed = serde_json::json!({ "Maid": ["a.ini", "b.buf"], "Alt": { "0": "c.buf", "Red": ["d.buf"] } });
        let mut paths = Vec::new();
        super::tree_paths(&listed, "", &mut paths);
        paths.sort();
        assert_eq!(paths, ["Alt/Red/d.buf", "Alt/c.buf", "Maid/a.ini", "Maid/b.buf"]);
        let mut none = Vec::new();
        super::tree_paths(&serde_json::Value::Null, "", &mut none);
        assert!(none.is_empty());
    }

    #[test]
    fn a_mod_is_proven_by_its_files_contents_and_not_by_its_ini_or_names() {
        use crate::backend::system::fs_util::TempDir;

        let dir = TempDir::new("gb-same-files");
        dir.write("Body.buf", b"body");
        dir.write("in/Hair.buf", b"hair");
        dir.write("mod.ini", b"changed by the player");
        dir.write("preview.png", b"picture");
        let local = super::local_files(dir.path());
        assert_eq!(local.len(), 3);
        let remote = |path: &str, bytes: &[u8]| super::Remote {
            path: path.to_string(),
            plain: super::plain_path(path).unwrap(),
            content: Some((bytes.len() as u64, crc32fast::hash(bytes))),
        };
        let own = [
            remote("Keqing Maid/Red/Body.buf", b"body"),
            remote("Keqing Maid/Red/in/Hair.buf", b"hair"),
            remote("Keqing Maid/Red/mod.ini", b"as it was"),
            remote("Keqing Maid/Blue/Body.buf", b"blue"),
        ];
        let changed_ini = Some(("Keqing Maid/Red".to_string(), 1));
        assert_eq!(super::same_files(&local, &own), changed_ini, "a changed ini differs but doesn't count against it");
        let other = [remote("Red/Body.buf", b"BODY"), remote("Red/in/Hair.buf", b"hair"), remote("Red/mod.ini", b"x")];
        assert_eq!(super::same_files(&local, &other), None, "same names and sizes, but another body");
        let bigger: Vec<_> =
            (0..5).map(|n| remote(&format!("x{n}.buf"), b"x")).chain([remote("Body.buf", b"body")]).collect();
        assert_eq!(super::same_files(&local, &bigger), None, "most of that mod is not here");
    }

    #[test]
    fn names_alone_prove_a_mod_only_when_nearly_all_of_several_files_match() {
        use crate::backend::system::fs_util::TempDir;

        let dir = TempDir::new("gb-same-names");
        for name in ["a.buf", "b.buf", "c.buf"] {
            dir.write(name, b"1");
        }
        let named = |paths: &[&str]| -> Vec<super::Remote> {
            let remote = |path: &&str| super::Remote {
                path: path.to_string(),
                plain: super::plain_path(path).unwrap(),
                content: None,
            };
            paths.iter().map(remote).collect()
        };
        let three = named(&["M/a.buf", "M/b.buf", "M/c.buf"]);
        assert_eq!(super::same_files(&super::local_files(dir.path()), &three), None, "three names prove nothing");
        dir.write("d.buf", b"1");
        let four = named(&["M/a.buf", "M/b.buf", "M/c.buf", "M/d.buf"]);
        assert_eq!(super::same_files(&super::local_files(dir.path()), &four), Some(("M".to_string(), 0)));
    }

    #[test]
    fn mods_named_alike_are_told_apart_or_left_alone() {
        use serde_json::json;

        let records = [json!({ "_idRow": 1, "_sName": "Maid" }), json!({ "_idRow": 2, "_sName": "Maid Recolor" })];
        let files = std::collections::HashMap::from([
            (1, json!({ "_aFiles": [file(10, "maid_a1b2c.zip", 5), file(11, "maid2.zip", 9)] })),
            (2, json!({ "_aFiles": [file(20, "recolor.zip", 7)] })),
        ]);
        let own = strings(&["maid"]);
        let listed = super::candidates("maid_a1b2c", (&[], &own), &records, &files);
        assert_eq!(super::id_of(listed[0].file), 10, "the file with the mod's own name comes first");
        assert_eq!(listed.len(), 3);
        let picked = |listed: &[super::Candidate], proven: &[(i64, usize)]| {
            let of = |id: i64| listed.iter().find(|c| super::id_of(c.file) == id).unwrap();
            let proven = proven.iter().map(|&(id, differ)| (of(id), String::new(), differ)).collect();
            super::pick_proven(proven).map(|(c, _)| super::id_of(c.file))
        };
        assert_eq!(picked(&listed, &[(20, 0), (10, 1)]), Some(10));
        assert_eq!(picked(&listed, &[(11, 0), (20, 0)]), None, "two mods hold the same files, so neither is sure");
        assert_eq!(picked(&listed, &[(11, 0)]), Some(11));
        assert_eq!(picked(&listed, &[]), None);
        let renamed = super::candidates("maid", (&[], &own), &records, &files);
        assert_eq!(picked(&renamed, &[(10, 0), (11, 1)]), Some(10), "the version that is here, not the newest");
        assert_eq!(picked(&renamed, &[(10, 1), (11, 1)]), Some(11));
    }
}
