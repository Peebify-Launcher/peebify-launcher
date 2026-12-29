// ------------ Game Profiles ------------
// Every supported game's profile: names, executables, download sources, install type, mods and shaders.
// Other files look a game up here by id instead of hardcoding it, and the picked folder is checked here.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use serde_json::{json, Value};

use crate::backend::system::host::{self, App};

pub const GAME_IDS: [&str; 44] = [
    "wuwa",
    "zzz",
    "hsr",
    "nte",
    "endfield",
    "genshin",
    "hi3",
    "petitplanet",
    "pgr",
    "gf2",
    "gf1",
    "re1999",
    "bd2",
    "arknights",
    "bluearchive",
    "dna",
    "taimanin",
    "silverpalace",
    "stellasora",
    "aethergazer",
    "grandcross",
    "wwm",
    "genshin-cn",
    "hsr-cn",
    "zzz-cn",
    "hi3-cn",
    "hi3-sea",
    "hi3-jp",
    "hi3-kr",
    "hi3-tw",
    "petitplanet-cn",
    "wuwa-cn",
    "pgr-cn",
    "nte-cn",
    "endfield-cn",
    "arknights-cn",
    "arknights-jp",
    "arknights-kr",
    "re1999-jp",
    "re1999-kr",
    "gf2-cn",
    "gf2-haoplay",
    "stellasora-jp",
    "stellasora-kr",
];
pub const DEFAULT_GAME_ID: &str = "wuwa";
pub const VOICE_LANGUAGES: [&str; 4] = ["en-us", "ja-jp", "ko-kr", "zh-cn"];

// Tells whether the id is one of the supported games.
pub fn is_known_game_id(id: &str) -> bool {
    GAME_IDS.contains(&id)
}

// Returns the shared map of each game's chosen voice pack language.
fn voice_map() -> &'static parking_lot::Mutex<std::collections::HashMap<String, String>> {
    static MAP: OnceLock<parking_lot::Mutex<std::collections::HashMap<String, String>>> = OnceLock::new();
    MAP.get_or_init(|| parking_lot::Mutex::new(std::collections::HashMap::new()))
}

// Remembers a game's voice pack language, or forgets it when the language is not supported.
pub fn set_audio_language(profile_id: &str, language: &str) {
    let mut map = voice_map().lock();
    if VOICE_LANGUAGES.contains(&language) {
        log::info!("[voice] {profile_id} voice pack set to {language}");
        map.insert(profile_id.to_string(), language.to_string());
    } else {
        map.remove(profile_id);
    }
}

// Returns a game's voice pack language, falling back to the HoYoverse default.
pub fn audio_language(profile_id: &str) -> String {
    voice_map()
        .lock()
        .get(profile_id)
        .cloned()
        .unwrap_or_else(|| crate::backend::games::sophon::HOYO_AUDIO_LANGUAGE.to_string())
}

// Reads a voice pack language saved in the config, ignoring unsupported values.
fn saved_voice_language(app: &App, key: &str) -> Option<String> {
    crate::backend::backend(app)
        .config
        .get(key)
        .as_str()
        .filter(|lang| VOICE_LANGUAGES.contains(lang))
        .map(str::to_string)
}

// Finds which voice pack an install has on disk, fetching the build when none is given.
async fn voice_language_on_disk(
    profile: &GameProfile,
    dir: &std::path::Path,
    build: Option<&crate::backend::games::sophon::Build>,
) -> Option<String> {
    let probe = dir.to_path_buf();
    let has_files =
        host::spawn_blocking(move || std::fs::read_dir(&probe).is_ok_and(|mut entries| entries.next().is_some()))
            .await
            .unwrap_or(false);
    if !has_files {
        return None;
    }

    let fetched;
    let build = match build {
        Some(build) => build,
        None => {
            let fetch = async {
                let auth = crate::backend::games::sophon::cached_branch_auth_for_profile(profile).await?;
                crate::backend::games::sophon::fetch_build(&auth).await
            };
            match fetch.await {
                Ok(build) => {
                    fetched = build;
                    &fetched
                }
                Err(e) => {
                    log::warn!("[voice] {}: could not read the build to find the voice pack: {e}", profile_id(profile));
                    return None;
                }
            }
        }
    };
    match crate::backend::games::sophon::detect_voice_language(dir, build, &VOICE_LANGUAGES).await {
        Ok(found) => found,
        Err(e) => {
            log::warn!("[voice] {}: could not check the voice pack on disk: {e}", profile_id(profile));
            None
        }
    }
}

// Works out a game's voice pack from settings, its install record or disk, and saves what it finds.
pub(crate) async fn resolve_audio_language(
    app: &App,
    profile: &GameProfile,
    dir: &std::path::Path,
    build: Option<&crate::backend::games::sophon::Build>,
) -> String {
    let id = profile_id(profile);
    if InstallMode::of(profile) != InstallMode::Sophon {
        return audio_language(id);
    }
    let key = format!("games.{id}.voicePackLanguage");
    if let Some(lang) = saved_voice_language(app, &key) {
        return lang;
    }

    let recorded_dir = dir.to_path_buf();
    let recorded = host::spawn_blocking(move || {
        crate::backend::downloads::validator::Record::load(&recorded_dir)
            .groups
            .into_iter()
            .find(|lang| VOICE_LANGUAGES.contains(&lang.as_str()))
    })
    .await
    .ok()
    .flatten();
    let (found, source) = match recorded {
        Some(lang) => (Some(lang), "Peebify's install record"),
        None => (voice_language_on_disk(profile, dir, build).await, "the files on disk"),
    };
    let Some(lang) = found else {
        return audio_language(id);
    };

    if let Some(saved) = saved_voice_language(app, &key) {
        return saved;
    }
    log::info!("[voice] {id}: found the {lang} voice pack from {source}.");
    crate::backend::system::config::set_config_value(app, &key, json!(lang));
    set_audio_language(id, &lang);
    crate::backend::downloads::install::invalidate_preview(id);
    use crate::backend::system::config::{announce_setting, SettingValue};
    announce_setting(app, Some(&key), Some(SettingValue::Text(lang.clone())));
    lang
}

// Returns the shared map of each game's chosen download server.
fn server_region_map() -> &'static parking_lot::Mutex<std::collections::HashMap<String, String>> {
    static MAP: OnceLock<parking_lot::Mutex<std::collections::HashMap<String, String>>> = OnceLock::new();
    MAP.get_or_init(|| parking_lot::Mutex::new(std::collections::HashMap::new()))
}

// Remembers a game's chosen download server, or forgets it when the game does not offer that server.
pub fn set_server_region(profile_id: &str, region: &str) {
    let offered = known_profile(profile_id).is_some_and(|profile| server_regions(profile).contains(&region));
    let mut map = server_region_map().lock();
    if offered {
        log::info!("[region] {profile_id} downloads from its {region} server");
        map.insert(profile_id.to_string(), region.to_string());
    } else {
        map.remove(profile_id);
    }
}

// Lists the download servers a game offers, its default first, or none when it has no such choice.
pub fn server_regions(profile: &GameProfile) -> &'static [&'static str] {
    profile.server_regions
}

// Returns a game's chosen download server, else its default, or an empty string when it has no such choice.
pub fn server_region(profile: &GameProfile) -> String {
    let chosen = server_region_map().lock().get(profile_id(profile)).cloned();
    chosen.or_else(|| server_regions(profile).first().map(|region| region.to_string())).unwrap_or_default()
}

// Returns the shared list of games whose linked install is the Steam edition their publisher feeds apart.
fn steam_editions() -> &'static parking_lot::Mutex<Vec<&'static str>> {
    static LIST: parking_lot::Mutex<Vec<&'static str>> = parking_lot::Mutex::new(Vec::new());
    &LIST
}

// Remembers whether a game's linked install is the Steam edition, for games whose publisher feeds that one apart.
pub fn note_steam_edition(profile_id: &str, game_path: &str) {
    let fed_apart = |profile: &&GameProfile| Endpoint::SteamGameConfigUrl.built_in(profile).is_some();
    let Some(profile) = known_profile(profile_id).filter(fed_apart) else {
        return;
    };
    let steam = !game_path.is_empty() && super::steam::detect(Path::new(game_path), profile).is_some();
    let mut editions = steam_editions().lock();
    if editions.contains(&profile.id) == steam {
        return;
    }
    editions.retain(|id| *id != profile.id);
    if steam {
        editions.push(profile.id);
    }
    drop(editions);
    log::info!("[steam] {} downloads from its {} channel", profile.id, if steam { "Steam" } else { "usual" });
    crate::backend::downloads::install::invalidate_preview(profile.id);
}

// Tells whether a game's linked install is the Steam edition its publisher feeds apart.
pub fn is_steam_edition(profile: &GameProfile) -> bool {
    steam_editions().lock().contains(&profile.id)
}

// Returns the shared map of each game's chosen optional content packs.
fn content_tag_map() -> &'static parking_lot::Mutex<std::collections::HashMap<String, Vec<String>>> {
    static MAP: OnceLock<parking_lot::Mutex<std::collections::HashMap<String, Vec<String>>>> = OnceLock::new();
    MAP.get_or_init(|| parking_lot::Mutex::new(std::collections::HashMap::new()))
}

// Remembers a game's optional content packs, or clears them when none are given.
pub fn set_content_tags(profile_id: &str, tags: Option<Vec<String>>) {
    let mut map = content_tag_map().lock();
    match tags {
        Some(list) => {
            log::info!("[content] {profile_id} optional packs set to {list:?}");
            map.insert(profile_id.to_string(), list);
        }
        None => {
            map.remove(profile_id);
        }
    }
}

// Returns a game's chosen optional content packs, or nothing when none were set.
pub fn content_tags(profile_id: &str) -> Option<Vec<String>> {
    content_tag_map().lock().get(profile_id).cloned()
}

// ------------ Profile Types ------------
// The shape of a game's profile: plain values fixed at build time, with each publisher's own settings in its variant.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GameProfile {
    pub id: &'static str,
    pub base_game: Option<&'static str>,
    pub region: &'static str,
    pub region_needs: &'static [Endpoint],
    pub server_regions: &'static [&'static str],
    pub wallpaper_slug: &'static str,
    pub display_name: &'static str,
    pub managed: bool,
    pub install: Install,
    pub extra_mirrors: &'static [&'static str],
    pub executable_name: &'static str,
    pub client_process_name: &'static str,
    pub launch_parent: Option<&'static str>,
    pub install_root_marker: &'static [&'static [&'static str]],
    pub launch_candidates: &'static [LaunchCandidate],
    pub exit_companions: &'static [&'static str],
    pub front_end: Option<FrontEnd>,
    pub max_path_tail: usize,
    pub shaders: Option<ShaderProfile>,
    pub fps_setting: Option<u32>,
    pub fps_unlock: bool,
    pub unity_settings: Option<UnitySettings>,
    pub steam_app_id: Option<&'static str>,
    pub steam_app_id_files: &'static [&'static [&'static str]],
    pub steam_launch_args: &'static [&'static str],
    pub steam_takeover: bool,
    pub steam_start: bool,
    pub graphics_api: Option<Choices>,
    pub resource_quality: Option<Choices>,
    pub resource_quality_dir: &'static [&'static str],
    pub mods: Option<ModDefinition>,
    pub news_source: Option<NewsSource>,
    pub news_from_base: bool,
    pub wishes: Option<WishFeed>,
    pub sign_in: Option<SignInPlace>,
    pub official_tools: &'static [Link],
    pub community_tools: &'static [Link],
    pub social_urls: &'static [(&'static str, &'static str)],
}

impl GameProfile {
    pub const BLANK: GameProfile = GameProfile {
        id: "",
        base_game: None,
        region: "",
        region_needs: &[],
        server_regions: &[],
        wallpaper_slug: "",
        display_name: "",
        managed: false,
        install: Install::Unmanaged,
        extra_mirrors: &[],
        executable_name: "",
        client_process_name: "",
        launch_parent: None,
        install_root_marker: &[],
        launch_candidates: &[],
        exit_companions: &[],
        front_end: None,
        max_path_tail: DEFAULT_MAX_PATH_TAIL,
        shaders: None,
        fps_setting: None,
        fps_unlock: false,
        unity_settings: None,
        steam_app_id: None,
        steam_app_id_files: &[],
        steam_launch_args: &[],
        steam_takeover: false,
        steam_start: false,
        graphics_api: None,
        resource_quality: None,
        resource_quality_dir: &[],
        mods: None,
        news_source: None,
        news_from_base: false,
        wishes: None,
        sign_in: None,
        official_tools: &[],
        community_tools: &[],
        social_urls: &[],
    };
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Install {
    Unmanaged,
    Kuro(KuroFeed),
    Sophon(HoyoPlay),
    Netease(NteFeed),
    Hypergryph(Gryphline),
    Gf2(Gf2Feed),
    Bluepoch(BluepochApi),
    Bd2(Bd2Feed),
    Dna(DnaFeed),
    Yostar(YostarApi),
    SilverPalace(SilverPalaceApi),
    Zipped(ZipFeed),
    Wwm(WwmFeed),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KuroFeed {
    pub game_config_url: &'static str,
    pub steam_game_config_url: Option<&'static str>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HoyoPlay {
    pub biz: &'static str,
    pub game_id: &'static str,
    pub override_family: Option<&'static str>,
    pub api_url: Option<&'static str>,
    pub launcher_id: Option<&'static str>,
    pub build_url: Option<&'static str>,
    pub patch_build_url: Option<&'static str>,
    pub language: Option<&'static str>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NteFeed {
    pub res_urls: &'static [&'static str],
    pub launcher_urls: &'static [&'static str],
    pub branch: &'static str,
    pub app_id: &'static str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Gryphline {
    pub api_url: &'static str,
    pub web_api_url: &'static str,
    pub app_code: &'static str,
    pub channel: &'static str,
    pub sub_channel: &'static str,
    pub seq: &'static str,
    pub language: &'static str,
    pub launcher_app_code: &'static str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Gf2Feed {
    pub config_url: &'static str,
    pub client_package: &'static str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BluepochApi {
    pub hot_update_urls: &'static [&'static str],
    pub activity_urls: &'static [&'static str],
    pub game_id: &'static str,
    pub channel_id: i64,
    pub sub_channel_id: &'static str,
    pub os_type: i64,
    pub env_type: i64,
    pub lang: &'static str,
    pub news_url: &'static str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Bd2Feed {
    pub starter_config_url: &'static str,
    pub game_key: &'static str,
    pub news_api_url: &'static str,
    pub news_url: &'static str,
    pub news_locale: &'static str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DnaFeed {
    pub cdns: &'static [&'static str],
    pub package_path: &'static str,
    pub site_url: &'static str,
    pub news_category: &'static str,
    pub news_language: &'static str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct YostarApi {
    pub api_url: &'static str,
    pub game_tag: &'static str,
    pub launcher_version: &'static str,
    pub sign_key: &'static str,
    pub news_url: &'static str,
    pub news_api: &'static str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SilverPalaceApi {
    pub site_url: &'static str,
    pub api_urls: &'static [&'static str],
    pub app_id: &'static str,
    pub platform: &'static str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ZipFeed {
    pub feed_url: &'static str,
    pub maker: ZipMaker,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WwmFeed {
    pub feed_url: &'static str,
    pub files_url: &'static str,
    pub setup_url: &'static str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ZipMaker {
    Yongshi { news_api: &'static str, article_url: &'static str },
    Netmarble { channel: &'static str },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NewsSource {
    Pgr,
    Steam,
    Nexon(NexonForum),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NexonForum {
    pub forum_url: &'static str,
    pub forum_alias: &'static str,
    pub country_code: &'static str,
    pub notice_boards: &'static [&'static str],
    pub news_boards: &'static [&'static str],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WishFeed {
    pub source: WishSource,
    pub top_rank: u8,
    pub price: Price,
    pub pools: &'static [WishPool],
}

// What one pull costs in the game's paid currency, whose icon goes by this name, or 0 when it can't be bought with it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Price {
    pub coin: &'static str,
    pub each: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WishSource {
    Hoyo(HoyoWishes),
    Kuro,
    Gryphline,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HoyoWishes {
    pub host: &'static str,
    pub path: &'static str,
    pub pool_key: &'static str,
    pub uigf: &'static str,
    pub uigf_pool: &'static str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WishPool {
    pub name: &'static str,
    pub codes: &'static [&'static str],
    pub limit: u32,
    pub path: Option<&'static str>,
    pub optional: bool,
    pub apart: bool,
    pub coin: &'static str,
    pub price: Option<Price>,
    pub odds: Odds,
}

// How a banner gives its featured item. After a lost chance the next one is sure, unless the chance stays the same.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Odds {
    Untold,
    Any,
    Sure,
    Same(&'static str),
    Chance { odds: &'static str, usual: &'static [&'static str], either: &'static [Either] },
}

// Items that may come as the featured one or in its place between two days, so that nobody can tell which it was.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Either {
    pub names: &'static [&'static str],
    pub from: &'static str,
    pub to: &'static str,
}

impl WishPool {
    // Returns a banner by the key of its words, its types with the asked one first, its limit and its currency's icon.
    const fn new(name: &'static str, codes: &'static [&'static str], limit: u32, coin: &'static str) -> WishPool {
        let (path, optional, apart, price, odds) = (None, false, false, None, Odds::Untold);
        WishPool { name, codes, limit, path, optional, apart, coin, price, odds }
    }

    // Returns a banner whose featured item comes by these odds.
    const fn odds(self, odds: Odds) -> WishPool {
        WishPool { odds, ..self }
    }

    // Returns a banner that not every region has.
    const fn optional(self) -> WishPool {
        WishPool { optional: true, ..self }
    }
}

// Where a game keeps the sign-in it holds: HoYoverse's in the game's data folder, Kuro's in a folder of its kit, or in
// one folder under LocalLow, with the registry key that says who played last.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignInPlace {
    HoyoPass,
    Kuro,
    LocalLow { data: &'static str, folder: &'static str, registry: &'static str },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Link {
    pub name: &'static str,
    pub url: &'static str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Choices {
    pub args: &'static [(&'static str, &'static [&'static str])],
    pub default: &'static str,
}

impl Choices {
    // Returns the launch arguments of one choice, or nothing when the game does not offer it.
    pub fn args_of(&self, choice: &str) -> Option<&'static [&'static str]> {
        self.args.iter().find(|(name, _)| *name == choice).map(|(_, args)| *args)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UnitySettings {
    pub registry: &'static str,
    pub fps: Option<&'static str>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LaunchCandidate {
    pub parts: &'static [&'static str],
    pub args: &'static [&'static str],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrontEnd {
    pub ready_log: &'static [&'static str],
    pub ready_line: &'static str,
    pub button: &'static str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModDefinition {
    pub kind: ModKind,
    pub variant: &'static str,
    pub disabled: bool,
    pub loader_mode: Option<&'static str>,
    pub force_dx11_args: &'static [&'static str],
    pub game_banana_id: Option<u64>,
    pub game_banana_characters: Option<u64>,
    pub rabbitfx_page: Option<u64>,
    pub game_settings: Option<&'static str>,
    pub unwanted_triggers: &'static [&'static str],
    pub ib_trigger_replacement: Option<&'static str>,
    pub ini_defaults: &'static [(&'static str, &'static str, &'static str)],
    pub bundled_libraries: &'static [&'static str],
    pub pak_dir: &'static [&'static str],
    pub experimental: bool,
    pub staging_only: bool,
    pub unwanted_mod_files: &'static [&'static str],
}

impl ModDefinition {
    pub const BLANK: ModDefinition = ModDefinition {
        kind: ModKind::Xxmi,
        variant: "",
        disabled: false,
        loader_mode: None,
        force_dx11_args: &[],
        game_banana_id: None,
        game_banana_characters: None,
        rabbitfx_page: None,
        game_settings: None,
        unwanted_triggers: &[],
        ib_trigger_replacement: None,
        ini_defaults: &[],
        bundled_libraries: &[],
        pak_dir: &[],
        experimental: false,
        staging_only: false,
        unwanted_mod_files: &[],
    };
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Endpoint {
    HypApiUrl,
    HypLauncherId,
    BuildUrl,
    PatchBuildUrl,
    HypLanguage,
    HoyoBiz,
    HoyoGameId,
    GameConfigUrl,
    SteamGameConfigUrl,
    HgApiUrl,
    HgWebApiUrl,
    HgAppCode,
    YsApiUrl,
    YsGameTag,
    Gf2ConfigUrl,
    BdStarterConfigUrl,
    BpGameId,
    NteBranch,
    NteAppId,
    ZipFeedUrl,
    WwmFeedUrl,
    WwmFilesUrl,
    WwmSetupUrl,
}

impl Endpoint {
    // Returns the name the signed endpoint list uses for the field.
    pub fn key(self) -> &'static str {
        match self {
            Endpoint::HypApiUrl => "hypApiUrl",
            Endpoint::HypLauncherId => "hypLauncherId",
            Endpoint::BuildUrl => "buildUrl",
            Endpoint::PatchBuildUrl => "patchBuildUrl",
            Endpoint::HypLanguage => "hypLanguage",
            Endpoint::HoyoBiz => "hoyoBiz",
            Endpoint::HoyoGameId => "hoyoGameId",
            Endpoint::GameConfigUrl => "gameConfigUrl",
            Endpoint::SteamGameConfigUrl => "steamGameConfigUrl",
            Endpoint::HgApiUrl => "hgApiUrl",
            Endpoint::HgWebApiUrl => "hgWebApiUrl",
            Endpoint::HgAppCode => "hgAppCode",
            Endpoint::YsApiUrl => "ysApiUrl",
            Endpoint::YsGameTag => "ysGameTag",
            Endpoint::Gf2ConfigUrl => "gf2ConfigUrl",
            Endpoint::BdStarterConfigUrl => "bdStarterConfigUrl",
            Endpoint::BpGameId => "bpGameId",
            Endpoint::NteBranch => "nteBranch",
            Endpoint::NteAppId => "nteAppId",
            Endpoint::ZipFeedUrl => "zipFeedUrl",
            Endpoint::WwmFeedUrl => "wwmFeedUrl",
            Endpoint::WwmFilesUrl => "wwmFilesUrl",
            Endpoint::WwmSetupUrl => "wwmSetupUrl",
        }
    }

    // Returns the profile's built-in value for the field, or nothing when its publisher has no such field.
    pub fn built_in(self, profile: &GameProfile) -> Option<&'static str> {
        match (self, profile.install) {
            (Endpoint::HypApiUrl, Install::Sophon(hoyo)) => hoyo.api_url,
            (Endpoint::HypLauncherId, Install::Sophon(hoyo)) => hoyo.launcher_id,
            (Endpoint::BuildUrl, Install::Sophon(hoyo)) => hoyo.build_url,
            (Endpoint::PatchBuildUrl, Install::Sophon(hoyo)) => hoyo.patch_build_url,
            (Endpoint::HypLanguage, Install::Sophon(hoyo)) => hoyo.language,
            (Endpoint::HoyoBiz, Install::Sophon(hoyo)) => Some(hoyo.biz),
            (Endpoint::HoyoGameId, Install::Sophon(hoyo)) => Some(hoyo.game_id),
            (Endpoint::GameConfigUrl, Install::Kuro(kuro)) => Some(kuro.game_config_url),
            (Endpoint::SteamGameConfigUrl, Install::Kuro(kuro)) => kuro.steam_game_config_url,
            (Endpoint::HgApiUrl, Install::Hypergryph(hg)) => Some(hg.api_url),
            (Endpoint::HgWebApiUrl, Install::Hypergryph(hg)) => Some(hg.web_api_url),
            (Endpoint::HgAppCode, Install::Hypergryph(hg)) => Some(hg.app_code),
            (Endpoint::YsApiUrl, Install::Yostar(ys)) => Some(ys.api_url),
            (Endpoint::YsGameTag, Install::Yostar(ys)) => Some(ys.game_tag),
            (Endpoint::Gf2ConfigUrl, Install::Gf2(gf2)) => Some(gf2.config_url),
            (Endpoint::BdStarterConfigUrl, Install::Bd2(bd2)) => Some(bd2.starter_config_url),
            (Endpoint::BpGameId, Install::Bluepoch(bp)) => Some(bp.game_id),
            (Endpoint::NteBranch, Install::Netease(nte)) => Some(nte.branch),
            (Endpoint::NteAppId, Install::Netease(nte)) => Some(nte.app_id),
            (Endpoint::ZipFeedUrl, Install::Zipped(zip)) => Some(zip.feed_url),
            (Endpoint::WwmFeedUrl, Install::Wwm(wwm)) => Some(wwm.feed_url),
            (Endpoint::WwmFilesUrl, Install::Wwm(wwm)) => Some(wwm.files_url),
            (Endpoint::WwmSetupUrl, Install::Wwm(wwm)) => Some(wwm.setup_url),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndpointList {
    BpHotUpdateUrls,
    BpActivityUrls,
    NteResUrls,
    NteLauncherUrls,
    DnaCdns,
    SpApiUrls,
}

impl EndpointList {
    // Returns the name the signed endpoint list uses for the field.
    pub fn key(self) -> &'static str {
        match self {
            EndpointList::BpHotUpdateUrls => "bpHotUpdateUrls",
            EndpointList::BpActivityUrls => "bpActivityUrls",
            EndpointList::NteResUrls => "nteResUrls",
            EndpointList::NteLauncherUrls => "nteLauncherUrls",
            EndpointList::DnaCdns => "dnaCdns",
            EndpointList::SpApiUrls => "spApiUrls",
        }
    }

    // Returns the profile's built-in list for the field, empty when its publisher has no such field.
    pub fn built_in(self, profile: &GameProfile) -> &'static [&'static str] {
        match (self, profile.install) {
            (EndpointList::BpHotUpdateUrls, Install::Bluepoch(bp)) => bp.hot_update_urls,
            (EndpointList::BpActivityUrls, Install::Bluepoch(bp)) => bp.activity_urls,
            (EndpointList::NteResUrls, Install::Netease(nte)) => nte.res_urls,
            (EndpointList::NteLauncherUrls, Install::Netease(nte)) => nte.launcher_urls,
            (EndpointList::DnaCdns, Install::Dna(dna)) => dna.cdns,
            (EndpointList::SpApiUrls, Install::SilverPalace(sp)) => sp.api_urls,
            _ => &[],
        }
    }
}

// ------------ Profile Table ------------
// The profile of every supported game, in the order of GAME_IDS. A regional entry is its base game's profile with the
// region's own values on top.

const HOOK_INI: &[(&str, &str, &str)] = &[
    ("Rendering", "texture_hash", "0"),
    ("Rendering", "track_texture_updates", "0"),
    ("Rendering", "track_region_hashes", "0"),
    ("Rendering", "allow_buffer_resize", "1"),
    ("System", "dll_initialization_delay", "0"),
    ("Logging", "show_warnings", "0"),
];

const WUWA_RESONATORS: Odds = Odds::Chance {
    odds: "50/50",
    usual: &["Verina", "维里奈", "Calcharo", "卡卡罗", "Encore", "安可", "Jianxin", "鉴心", "Lingyang", "凌阳"],
    either: &[],
};

const WUWA: GameProfile = GameProfile {
    id: "wuwa",
    wallpaper_slug: "wuthering-waves",
    display_name: "Wuthering Waves",
    managed: true,
    wishes: Some(WishFeed {
        source: WishSource::Kuro,
        top_rank: 5,
        price: Price { coin: "wuwa-coin", each: 160 },
        pools: &[
            WishPool::new("resonator", &["1"], 80, "wuwa-radiant").odds(WUWA_RESONATORS),
            WishPool::new("resonatorWeapon", &["2"], 80, "wuwa-forging").odds(Odds::Sure),
            WishPool::new("collabResonator", &["10"], 80, "wuwa-dream"),
            WishPool::new("collabWeapon", &["11"], 80, "wuwa-imprint").odds(Odds::Sure),
            WishPool::new("reverbResonator", &["12"], 80, "wuwa-radiant"),
            WishPool::new("reverbWeapon", &["13"], 80, "wuwa-forging").odds(Odds::Sure),
            WishPool::new("newVoyageResonator", &["8"], 80, "wuwa-radiant"),
            WishPool::new("newVoyageWeapon", &["9"], 80, "wuwa-forging"),
            WishPool::new("standardResonator", &["3"], 80, "wuwa-lustrous").odds(Odds::Any),
            WishPool::new("standardWeapon", &["4"], 80, "wuwa-lustrous").odds(Odds::Any),
            WishPool::new("beginner", &["5"], 50, "wuwa-lustrous").odds(Odds::Any),
            WishPool::new("beginnerChoice", &["6"], 80, "wuwa-lustrous"),
        ],
    }),
    sign_in: Some(SignInPlace::Kuro),
    install: Install::Kuro(KuroFeed {
        game_config_url: "https://prod-alicdn-gamestarter.kurogame.com/launcher/game/50004_P7xcUZnEr1AXIGON25E6KjpOgTlVrg6e/G153/official/index.json",
        steam_game_config_url: Some("https://prod-alicdn-gamestarter.kurogame.com/launcher/game/50019_OvWd4dYrxkUbVcxfVb3QztlYCOc2xNuc/G153/steam/index.json"),
    }),
    extra_mirrors: &["https://hw-pcdownload-aliyun.aki-game.net"],
    executable_name: "Wuthering Waves.exe",
    client_process_name: "Client-Win64-Shipping.exe",
    shaders: Some(ShaderProfile { admin: true, cache_bytes_per_item: Some(46700), ..ShaderProfile::UNREAL }),
    fps_setting: Some(120),
    steam_app_id: Some("3513350"),
    steam_app_id_files: &[&["Client", "Binaries", "Win64", "steam_appid.txt"]],
    steam_takeover: true,
    graphics_api: Some(Choices { args: &[("dx11", &[]), ("dx12", &["-dx12"])], default: "dx12" }),
    resource_quality: Some(Choices {
        args: &[("sd", &["-krqlv=sd"]), ("hd", &["-krqlv=hd"]), ("uhd", &["-krqlv=uhd"])],
        default: "hd",
    }),
    resource_quality_dir: &["Client", "Content", "{QUALITY}"],
    mods: Some(ModDefinition {
        variant: "wwmi",
        loader_mode: Some("inject"),
        force_dx11_args: &["-dx11"],
        game_banana_id: Some(20357),
        game_banana_characters: Some(29524),
        rabbitfx_page: Some(527815),
        game_settings: Some("wuwa"),
        unwanted_triggers: &["ib", "vb0"],
        ib_trigger_replacement: Some("$\\WWMIv1\\enable_ib_callbacks = 1"),
        ini_defaults: &[
            ("Rendering", "texture_hash", "1"),
            ("Rendering", "track_texture_updates", "1"),
            ("Rendering", "track_region_hashes", "0"),
            ("Rendering", "allow_buffer_resize", "1"),
            ("System", "dll_initialization_delay", "500"),
            ("Logging", "show_warnings", "0"),
        ],
        ..ModDefinition::BLANK
    }),
    official_tools: &[
        Link { name: "Wuthering Waves Official", url: "https://wutheringwaves.kurogames.com/en/main" },
        Link { name: "Wuthering Waves News", url: "https://wutheringwaves.kurogames.com/en/main#news" },
    ],
    community_tools: &[
        Link { name: "Wuthering Waves Tracker", url: "https://wuwatracker.com/" },
        Link { name: "Wuthering Waves Map", url: "https://wuthering-waves-map.appsample.com/" },
        Link { name: "Wuthering Waves Builds", url: "https://game8.co/games/Wuthering-Waves/archives/457465" },
    ],
    social_urls: &[
        ("discord", "https://discord.gg/wutheringwaves"),
        ("youtube", "https://www.youtube.com/c/WutheringWaves"),
        ("x", "https://twitter.com/Wuthering_Waves"),
        ("lunite", "https://payment.kurogame-service.com/pay/wutheringwaves/"),
    ],
    ..GameProfile::BLANK
};

// Custom Search lets players put agents that were only featured before among the ones a lost chance gives.
const ZZZ_AGENTS: Odds = Odds::Chance {
    odds: "50/50",
    usual: &[
        "Grace Howard",
        "Alexandrina Sebastiane",
        "Koleda Belobog",
        "Nekomiya Mana",
        "Soldier 11",
        "Von Lycaon",
    ],
    either: &[Either {
        names: &[
            "Ellen Joe",
            "Zhu Yuan",
            "Qingyi",
            "Jane Doe",
            "Caesar King",
            "Burnice White",
            "Tsukishiro Yanagi",
            "Lighter",
        ],
        from: "2025-06-06",
        to: "9999",
    }],
};
const ZZZ_ENGINES: Odds = Odds::Chance {
    odds: "75/25",
    usual: &[
        "Fusion Compiler",
        "Weeping Cradle",
        "Steel Cushion",
        "The Restrained",
        "The Brimstone",
        "Hellfire Gears",
    ],
    either: &[Either {
        names: &[
            "Deep Sea Visitor",
            "Riot Suppressor Mark VI",
            "Ice-Jade Teapot",
            "Sharpened Stinger",
            "Tusks of Fury",
            "Flamemaker Shaker",
            "Timeweaver",
            "Blazing Laurel",
        ],
        from: "2025-06-06",
        to: "9999",
    }],
};

const ZZZ: GameProfile = GameProfile {
    id: "zzz",
    wallpaper_slug: "zenless-zone-zero",
    display_name: "Zenless Zone Zero",
    managed: true,
    wishes: Some(WishFeed {
        source: WishSource::Hoyo(HoyoWishes {
            host: "public-operation-nap",
            path: "/common/gacha_record/api/getGachaLog",
            pool_key: "real_gacha_type",
            uigf: "nap",
            uigf_pool: "gacha_type",
        }),
        top_rank: 4,
        price: Price { coin: "zzz-coin", each: 160 },
        pools: &[
            WishPool::new("agent", &["2", "2001"], 90, "zzz-encrypted").odds(ZZZ_AGENTS),
            WishPool::new("wEngine", &["3", "3001"], 80, "zzz-encrypted").odds(ZZZ_ENGINES),
            WishPool::new("agentRerun", &["102"], 90, "zzz-encrypted").odds(ZZZ_AGENTS).optional(),
            WishPool::new("wEngineRerun", &["103"], 80, "zzz-encrypted").odds(ZZZ_ENGINES).optional(),
            WishPool::new("standard", &["1", "1001"], 90, "zzz-tape").odds(Odds::Any),
            WishPool {
                price: Some(Price { coin: "", each: 0 }),
                ..WishPool::new("bangboo", &["5", "5001"], 80, "zzz-boopon").odds(Odds::Any)
            },
        ],
    }),
    sign_in: Some(SignInPlace::HoyoPass),
    install: Install::Sophon(HoyoPlay { biz: "nap_global", game_id: "U5hbdsT9W7", ..HoyoPlay::GLOBAL }),
    executable_name: "ZenlessZoneZero.exe",
    client_process_name: "ZenlessZoneZero.exe",
    shaders: Some(ShaderProfile { admin: true, ..ShaderProfile::UNITY }),
    unity_settings: Some(UnitySettings { registry: "Software\\miHoYo\\ZenlessZoneZero", fps: None }),
    steam_app_id: Some("4162040"),
    steam_app_id_files: &[&["steam_appid.txt"]],
    steam_takeover: true,
    steam_start: true,
    graphics_api: Some(Choices { args: &[("dx11", &[]), ("dx12", &["-use-d3d12"])], default: "dx11" }),
    mods: Some(ModDefinition {
        variant: "zzmi",
        loader_mode: Some("hook"),
        force_dx11_args: &["-use-d3d11"],
        game_banana_id: Some(19567),
        game_banana_characters: Some(30305),
        rabbitfx_page: Some(531649),
        game_settings: Some("zzz"),
        bundled_libraries: &["Core", "ZZMI", "Libraries"],
        ini_defaults: HOOK_INI,
        ..ModDefinition::BLANK
    }),
    official_tools: &[
        Link { name: "Zenless Zone Zero Official", url: "https://zenless.hoyoverse.com/" },
        Link { name: "Zenless Zone Zero News", url: "https://zenless.hoyoverse.com/news" },
    ],
    community_tools: &[
        Link {
            name: "Zenless Zone Zero Builds",
            url: "https://docs.google.com/spreadsheets/d/e/2PACX-1vTj2PaPq6Py_1B5fsOPj_Moc-tN_7mut7fICczI6lz1njyEIAInTnfB7lAraX4pYCRGNbaHGlIbFZ90/pubhtml",
        },
        Link { name: "Interknot Network", url: "https://interknot-network.com/" },
    ],
    social_urls: &[
        ("discord", "https://discord.com/invite/zenlesszonezero"),
        ("youtube", "https://www.youtube.com/@ZZZ_Official"),
        ("x", "https://twitter.com/ZZZ_EN"),
        ("hoyolab", "https://www.hoyolab.com/accountCenter/postList?id=219270333"),
    ],
    ..GameProfile::BLANK
};

const COLLABORATION_WARPS: &str = "/common/gacha_record/api/getLdGachaLog";

// Celestial Invitation lets players put these characters among the ones a lost chance gives, from the day it named them.
const HSR_CHARACTERS: Odds = Odds::Chance {
    odds: "50/50",
    usual: &["Himeko", "Welt", "Bronya", "Gepard", "Clara", "Yanqing", "Bailu"],
    either: &[
        Either { names: &["Seele", "Blade", "Fu Xuan"], from: "2025-04-09", to: "9999" },
        Either { names: &["Yunli", "Argenti", "Silver Wolf"], from: "2026-04-22", to: "9999" },
    ],
};
const HSR_LIGHT_CONES: Odds = Odds::Chance {
    odds: "75/25",
    usual: &[
        "Night on the Milky Way",
        "Something Irreplaceable",
        "But the Battle Isn't Over",
        "In the Name of the World",
        "Moment of Victory",
        "Sleep Like the Dead",
        "Time Waits for No One",
    ],
    either: &[
        Either {
            names: &["In the Night", "The Unreachable Side", "She Already Shut Her Eyes"],
            from: "2025-04-09",
            to: "9999",
        },
        Either {
            names: &["Dance at Sunset", "An Instant Before A Gaze", "Incessant Rain"],
            from: "2026-04-22",
            to: "9999",
        },
    ],
};

const HSR: GameProfile = GameProfile {
    id: "hsr",
    wallpaper_slug: "honkai-star-rail",
    display_name: "Honkai: Star Rail",
    managed: true,
    wishes: Some(WishFeed {
        source: WishSource::Hoyo(HoyoWishes {
            host: "public-operation-hkrpg",
            path: "/common/gacha_record/api/getGachaLog",
            pool_key: "gacha_type",
            uigf: "hkrpg",
            uigf_pool: "gacha_type",
        }),
        top_rank: 5,
        price: Price { coin: "hsr-coin", each: 160 },
        pools: &[
            WishPool::new("character", &["11"], 90, "hsr-special").odds(HSR_CHARACTERS),
            WishPool::new("lightCone", &["12"], 80, "hsr-special").odds(HSR_LIGHT_CONES),
            WishPool {
                path: Some(COLLABORATION_WARPS),
                ..WishPool::new("collabCharacter", &["21"], 90, "hsr-special").odds(HSR_CHARACTERS).optional()
            },
            WishPool {
                path: Some(COLLABORATION_WARPS),
                ..WishPool::new("collabLightCone", &["22"], 80, "hsr-special").odds(HSR_LIGHT_CONES).optional()
            },
            WishPool::new("standard", &["1"], 90, "hsr-pass").odds(Odds::Any),
            WishPool::new("beginner", &["2"], 50, "hsr-pass").odds(Odds::Any),
        ],
    }),
    sign_in: Some(SignInPlace::HoyoPass),
    install: Install::Sophon(HoyoPlay { biz: "hkrpg_global", game_id: "4ziysqXOQ8", ..HoyoPlay::GLOBAL }),
    executable_name: "StarRail.exe",
    client_process_name: "StarRail.exe",
    shaders: Some(ShaderProfile { api: Some("dx11"), admin: true, ..ShaderProfile::UNITY }),
    fps_setting: Some(120),
    unity_settings: Some(UnitySettings { registry: "Software\\Cognosphere\\Star Rail", fps: Some("graphicsModel") }),
    mods: Some(ModDefinition {
        variant: "srmi",
        loader_mode: Some("hook"),
        game_banana_id: Some(18366),
        game_banana_characters: Some(22832),
        rabbitfx_page: Some(608041),
        ini_defaults: &[
            ("Rendering", "texture_hash", "0"),
            ("Rendering", "track_texture_updates", "0"),
            ("Rendering", "track_region_hashes", "0"),
            ("Rendering", "track_implicit_index_buffers", "1"),
            ("Rendering", "allow_buffer_resize", "1"),
            ("System", "dll_initialization_delay", "0"),
            ("Logging", "show_warnings", "0"),
        ],
        ..ModDefinition::BLANK
    }),
    official_tools: &[
        Link { name: "Honkai: Star Rail Official", url: "https://hsr.hoyoverse.com/" },
        Link { name: "Honkai: Star Rail News", url: "https://hsr.hoyoverse.com/en/news" },
    ],
    community_tools: &[Link {
        name: "Honkai: Star Rail Builds",
        url: "https://game8.co/games/Honkai-Star-Rail/archives/404256",
    }],
    social_urls: &[
        ("discord", "https://discord.gg/honkaistarrail"),
        ("youtube", "https://www.youtube.com/@HonkaiStarRail"),
        ("x", "https://twitter.com/HonkaiStarRail"),
        ("hoyolab", "https://www.hoyolab.com/accountCenter/postList?id=172534910"),
    ],
    ..GameProfile::BLANK
};

const NTE_GAME_EXE: &[&str] = &["Client", "WindowsNoEditor", "HT", "Binaries", "Win64", "HTGame.exe"];
const NTE_UHD_EXE: &[&str] = &["fhd", "Client", "WindowsNoEditor", "HT", "Binaries", "Win64", "HTGame.exe"];
const NTE_HD_EXE: &[&str] = &["hd", "Client", "WindowsNoEditor", "HT", "Binaries", "Win64", "HTGame.exe"];

const NTE: GameProfile = GameProfile {
    id: "nte",
    wallpaper_slug: "neverness-to-everness",
    display_name: "Neverness to Everness",
    managed: true,
    install: Install::Netease(NteFeed {
        res_urls: &["https://ntecdn1.perfectworld.com/clientRes", "https://ntecdn2.perfectworld.com/clientRes"],
        launcher_urls: &[
            "https://ntecdn1.perfectworld.com/hd/publish_PC/launcher",
            "https://ntecdn2.perfectworld.com/hd/publish_PC/launcher",
        ],
        branch: "publish_PC",
        app_id: "3000001",
    }),
    install_root_marker: &[NTE_UHD_EXE, NTE_HD_EXE, NTE_GAME_EXE],
    launch_candidates: &[
        LaunchCandidate { parts: &["NTEGlobal", "NTEGlobalGame.exe"], args: &["/launcher"] },
        LaunchCandidate { parts: NTE_GAME_EXE, args: &[] },
        LaunchCandidate { parts: NTE_UHD_EXE, args: &[] },
        LaunchCandidate { parts: NTE_HD_EXE, args: &[] },
    ],
    executable_name: "NTEGlobalGame.exe",
    client_process_name: "HTGame.exe",
    exit_companions: &["NTEGlobalGame.exe", "NTEGlobalBrowser.exe", "NTEGlobalWebBooster.exe"],
    resource_quality: Some(Choices { args: &[("hd", &[]), ("uhd", &[])], default: "uhd" }),
    mods: Some(ModDefinition {
        kind: ModKind::Pak,
        variant: "ntepak",
        disabled: true,
        pak_dir: &["Client", "WindowsNoEditor", "HT", "Content", "Paks", "~mods"],
        game_banana_id: Some(23012),
        game_banana_characters: Some(37906),
        experimental: true,
        ..ModDefinition::BLANK
    }),
    front_end: Some(FrontEnd {
        ready_log: &["NTEGlobal", "UserData", "Log", "NTEGlobalGame.log"],
        ready_line: "all ready, wait for start game",
        button: "TextButton_",
    }),
    official_tools: &[
        Link { name: "NTE Official", url: "https://nte.perfectworld.com/en/" },
        Link { name: "NTE News", url: "https://nte.perfectworld.com/en/article/news/gamenews/index.html" },
    ],
    community_tools: &[Link {
        name: "Neverness to Everness Builds",
        url: "https://game8.co/games/Neverness-to-Everness/archives/596186",
    }],
    ..GameProfile::BLANK
};

const ARSENAL_ISSUES: &str = "/api/record/weapon";

const ENDFIELD: GameProfile = GameProfile {
    id: "endfield",
    wallpaper_slug: "arknights-endfield",
    display_name: "Arknights: Endfield",
    managed: true,
    wishes: Some(WishFeed {
        source: WishSource::Gryphline,
        top_rank: 6,
        price: Price { coin: "endfield-coin", each: 500 },
        pools: &[
            WishPool::new("operator", &["E_CharacterGachaPoolType_Special"], 80, "endfield-chartered")
                .odds(Odds::Same("50/50")),
            WishPool::new("jointOperator", &["E_CharacterGachaPoolType_Joint"], 80, "endfield-chartered").optional(),
            WishPool::new("operatorRerun", &["E_CharacterGachaPoolType_Rerun"], 80, "endfield-chartered").optional(),
            WishPool {
                path: Some(ARSENAL_ISSUES),
                apart: true,
                price: Some(Price { coin: "endfield-arsenal", each: 198 }),
                ..WishPool::new("arsenal", &["weapon"], 40, "endfield-arsenal")
            },
            WishPool::new("standard", &["E_CharacterGachaPoolType_Standard"], 80, "endfield-basic").odds(Odds::Any),
            WishPool {
                price: Some(Price { coin: "", each: 0 }),
                ..WishPool::new("beginner", &["E_CharacterGachaPoolType_Beginner"], 40, "endfield-newHorizons")
                    .odds(Odds::Any)
            },
        ],
    }),
    sign_in: Some(SignInPlace::LocalLow {
        data: "Gryphline\\Endfield",
        folder: "sdk_data_e64e200fc9f5ea3996533c6a5d5c026e",
        registry: "Software\\Gryphline\\Endfield",
    }),
    install: Install::Hypergryph(Gryphline {
        api_url: "https://launcher.gryphline.com/api/proxy/batch_proxy",
        web_api_url: "https://launcher.gryphline.com/api/proxy/web/batch_proxy",
        app_code: "YDUTE5gscDZ229CW",
        channel: "6",
        sub_channel: "6",
        seq: "3",
        language: "en-us",
        launcher_app_code: "TiaytKBUIEdoEwRT",
    }),
    executable_name: "Endfield.exe",
    client_process_name: "Endfield.exe",
    launch_parent: Some("Games.exe"),
    steam_app_id: Some("4732690"),
    shaders: Some(ShaderProfile { api: Some("vulkan"), admin: true, ..ShaderProfile::UNITY }),
    mods: Some(ModDefinition {
        variant: "efmi",
        loader_mode: Some("inject"),
        force_dx11_args: &["-force-d3d11"],
        game_banana_id: Some(21842),
        game_banana_characters: Some(42770),
        rabbitfx_page: Some(651557),
        unwanted_triggers: &["ib"],
        unwanted_mod_files: &["VSCheck.ini"],
        ini_defaults: &[
            ("Rendering", "texture_hash", "0"),
            ("Rendering", "track_texture_updates", "0"),
            ("Rendering", "track_region_hashes", "1"),
            ("Rendering", "track_implicit_index_buffers", "1"),
            ("Rendering", "allow_buffer_resize", "0"),
            ("System", "dll_initialization_delay", "0"),
            ("Logging", "show_warnings", "0"),
        ],
        ..ModDefinition::BLANK
    }),
    official_tools: &[
        Link { name: "Arknights: Endfield Official", url: "https://endfield.gryphline.com/en-us#home" },
        Link { name: "Arknights: Endfield News", url: "https://endfield.gryphline.com/en-us#notice" },
    ],
    social_urls: &[
        ("discord", "https://discord.com/invite/akendfield"),
        ("youtube", "https://youtube.com/@arknightsendfielden"),
        ("x", "https://x.com/AKEndfield"),
    ],
    ..GameProfile::BLANK
};

// Some of these had a banner of their own first, and the weapons were often featured in the early years.
const GENSHIN_CHARACTERS: Odds = Odds::Chance {
    odds: "50/50",
    usual: &["Jean", "Qiqi", "Diluc", "Mona", "Keqing", "Tighnari", "Dehya", "Yumemizuki Mizuki"],
    either: &[
        Either { names: &["Keqing"], from: "2021-02-17", to: "2021-03-03" },
        Either { names: &["Tighnari"], from: "2022-08-24", to: "2022-09-10" },
        Either { names: &["Dehya"], from: "2023-03-01", to: "2023-03-22" },
        Either { names: &["Yumemizuki Mizuki"], from: "2025-02-12", to: "2025-03-05" },
    ],
};
const GENSHIN_USUAL_WEAPONS: &[&str] = &[
    "Amos' Bow",
    "Aquila Favonia",
    "Lost Prayer to the Sacred Winds",
    "Primordial Jade Winged-Spear",
    "Skyward Atlas",
    "Skyward Blade",
    "Skyward Harp",
    "Skyward Pride",
    "Skyward Spine",
    "Wolf's Gravestone",
];
const GENSHIN_WEAPONS: Odds = Odds::Chance {
    odds: "75/25",
    usual: GENSHIN_USUAL_WEAPONS,
    either: &[Either { names: GENSHIN_USUAL_WEAPONS, from: "2020", to: "2024" }],
};

const GENSHIN: GameProfile = GameProfile {
    id: "genshin",
    wallpaper_slug: "genshin-impact",
    display_name: "Genshin Impact",
    managed: true,
    wishes: Some(WishFeed {
        source: WishSource::Hoyo(HoyoWishes {
            host: "public-operation-hk4e",
            path: "/gacha_info/api/getGachaLog",
            pool_key: "gacha_type",
            uigf: "hk4e",
            uigf_pool: "uigf_gacha_type",
        }),
        top_rank: 5,
        price: Price { coin: "genshin-coin", each: 160 },
        pools: &[
            WishPool::new("character", &["301", "400"], 90, "genshin-intertwined").odds(GENSHIN_CHARACTERS),
            WishPool::new("weapon", &["302"], 80, "genshin-intertwined").odds(GENSHIN_WEAPONS),
            WishPool::new("chronicled", &["500"], 90, "genshin-intertwined"),
            WishPool::new("standard", &["200"], 90, "genshin-acquaint").odds(Odds::Any),
            WishPool::new("beginner", &["100"], 20, "genshin-acquaint").odds(Odds::Any),
        ],
    }),
    sign_in: Some(SignInPlace::HoyoPass),
    install: Install::Sophon(HoyoPlay { biz: "hk4e_global", game_id: "gopR6Cufr3", ..HoyoPlay::GLOBAL }),
    executable_name: "GenshinImpact.exe",
    client_process_name: "GenshinImpact.exe",
    shaders: Some(ShaderProfile {
        api: Some("dx11"),
        admin: true,
        log: Some("output_log.txt"),
        ..ShaderProfile::UNITY
    }),
    fps_unlock: true,
    unity_settings: Some(UnitySettings { registry: "Software\\miHoYo\\Genshin Impact", fps: None }),
    mods: Some(ModDefinition {
        variant: "gimi",
        loader_mode: Some("hook"),
        game_banana_id: Some(8552),
        game_banana_characters: Some(18140),
        game_settings: Some("genshin"),
        bundled_libraries: &["Core", "GIMI", "Libraries"],
        ini_defaults: HOOK_INI,
        ..ModDefinition::BLANK
    }),
    official_tools: &[
        Link { name: "Genshin Impact Official", url: "https://genshin.hoyoverse.com/" },
        Link { name: "Genshin Impact News", url: "https://genshin.hoyoverse.com/en/news" },
    ],
    community_tools: &[
        Link { name: "Genshin Interactive Map", url: "https://act.hoyolab.com/ys/app/interactive-map/index.html" },
        Link { name: "Genshin Impact Builds", url: "https://genshin-builds.com/" },
    ],
    social_urls: &[
        ("discord", "https://discord.gg/genshinimpact"),
        ("youtube", "https://www.youtube.com/@GenshinImpact"),
        ("x", "https://twitter.com/GenshinImpact"),
        ("hoyolab", "https://www.hoyolab.com/accountCenter/postList?id=143134221"),
    ],
    ..GameProfile::BLANK
};

const HI3_HOYOPLAY: HoyoPlay = HoyoPlay { biz: "bh3_global", game_id: "5TIVvvcwtM", ..HoyoPlay::GLOBAL };

const HI3: GameProfile = GameProfile {
    id: "hi3",
    wallpaper_slug: "honkai-impact-3rd",
    display_name: "Honkai Impact 3rd",
    managed: true,
    sign_in: Some(SignInPlace::HoyoPass),
    install: Install::Sophon(HI3_HOYOPLAY),
    executable_name: "BH3.exe",
    client_process_name: "BH3.exe",
    shaders: Some(ShaderProfile { api: Some("dx11"), admin: true, ..ShaderProfile::UNITY }),
    unity_settings: Some(UnitySettings { registry: "Software\\miHoYo\\Honkai Impact 3rd", fps: None }),
    mods: Some(ModDefinition {
        variant: "himi",
        loader_mode: Some("hook"),
        game_banana_id: Some(10349),
        game_banana_characters: Some(23620),
        experimental: true,
        ini_defaults: HOOK_INI,
        ..ModDefinition::BLANK
    }),
    steam_app_id: Some("1671200"),
    official_tools: &[
        Link { name: "Honkai Impact 3rd Official", url: "https://honkaiimpact3.hoyoverse.com/" },
        Link { name: "Honkai Impact 3rd News", url: "https://honkaiimpact3.hoyoverse.com/news" },
    ],
    community_tools: &[Link { name: "Honkai Impact 3rd Builds", url: "https://game8.co/games/Honkai-Impact-3rd" }],
    social_urls: &[
        ("discord", "https://discord.gg/honkaiimpact3"),
        ("youtube", "https://www.youtube.com/@HonkaiImpact3rd"),
        ("x", "https://twitter.com/HonkaiImpact3"),
        ("hoyolab", "https://www.hoyolab.com/accountCenter/postList?id=73565430"),
    ],
    ..GameProfile::BLANK
};

const PETITPLANET: GameProfile = GameProfile {
    id: "petitplanet",
    wallpaper_slug: "petit-planet",
    display_name: "Petit Planet",
    managed: true,
    sign_in: Some(SignInPlace::HoyoPass),
    install: Install::Sophon(HoyoPlay { biz: "hyg_global", game_id: "viiywh5G2H", ..HoyoPlay::GLOBAL }),
    executable_name: "PetitPlanet.exe",
    client_process_name: "PetitPlanet.exe",
    shaders: Some(ShaderProfile { api: Some("dx11"), admin: true, ..ShaderProfile::UNITY }),
    unity_settings: Some(UnitySettings { registry: "Software\\miHoYo\\PetitPlanet", fps: None }),
    official_tools: &[Link { name: "Petit Planet Official", url: "https://planet.hoyoverse.com/" }],
    social_urls: &[
        ("discord", "https://discord.com/invite/petitplanetofficial"),
        ("youtube", "https://www.youtube.com/@PetitPlanetGame"),
        ("x", "https://x.com/PetitPlanetGame"),
        ("hoyolab", "https://www.hoyolab.com/circles/10"),
    ],
    ..GameProfile::BLANK
};

const PGR: GameProfile = GameProfile {
    id: "pgr",
    wallpaper_slug: "punishing-gray-raven",
    display_name: "Punishing: Gray Raven",
    managed: true,
    sign_in: Some(SignInPlace::Kuro),
    install: Install::Kuro(KuroFeed {
        game_config_url: "https://prod-alicdn-gamestarter.kurogame.com/launcher/game/G143/50015_LWdk9D2Ep9mpJmqBZZkcPBU2YNraEWBQ/index.json",
        steam_game_config_url: None,
    }),
    extra_mirrors: &["https://zspms-alicdn-gamestarter.kurogame.net"],
    news_source: Some(NewsSource::Pgr),
    executable_name: "PGR.exe",
    client_process_name: "PGR.exe",
    shaders: Some(ShaderProfile::UNITY),
    steam_app_id: Some("4125930"),
    graphics_api: Some(Choices { args: &[("dx11", &["-force-d3d11"]), ("dx12", &["-force-d3d12"])], default: "dx11" }),
    official_tools: &[
        Link { name: "Punishing: Gray Raven Official", url: "https://pgr.kurogame.net/" },
        Link { name: "Punishing: Gray Raven News", url: "https://pgr.kurogame.net/news" },
    ],
    community_tools: &[Link { name: "Punishing: Gray Raven Builds", url: "https://grayravens.com/wiki/Guides" }],
    social_urls: &[
        ("discord", "https://discord.gg/pgr"),
        ("youtube", "https://www.youtube.com/@PunishingGrayRaven"),
        ("x", "https://twitter.com/PGR_Global"),
    ],
    ..GameProfile::BLANK
};

const GF2_FEED: Gf2Feed = Gf2Feed {
    config_url: "https://gf2-launcher-us.sunborngame.com/flexible_config?version=1.0.2",
    client_package: "GF2_Exilium_Origin.zip",
};

const GF2: GameProfile = GameProfile {
    id: "gf2",
    wallpaper_slug: "girls-frontline-2",
    display_name: "Girls' Frontline 2: Exilium",
    managed: true,
    install: Install::Gf2(GF2_FEED),
    executable_name: "GF2_Exilium.exe",
    client_process_name: "GF2_Exilium.exe",
    shaders: Some(ShaderProfile { api: Some("dx11"), ..ShaderProfile::UNITY }),
    steam_app_id: Some("3347400"),
    official_tools: &[
        Link { name: "Girls' Frontline 2 Official", url: "https://gf2exilium.sunborngame.com/" },
        Link { name: "Girls' Frontline 2 News", url: "https://gf2exilium.sunborngame.com/main/noticeMore" },
    ],
    community_tools: &[
        Link { name: "IOP Wiki", url: "https://iopwiki.com/wiki/Girls%27_Frontline_2:_Exilium" },
        Link { name: "Girls' Frontline 2 Builds", url: "https://game8.co/games/Girls-Frontline-2-Exilium" },
    ],
    social_urls: &[
        ("discord", "https://discord.gg/gfl2"),
        ("youtube", "https://www.youtube.com/@GFL2EXILIUM"),
        ("x", "https://x.com/gfl2exilium_en"),
    ],
    ..GameProfile::BLANK
};

const GF1: GameProfile = GameProfile {
    id: "gf1",
    wallpaper_slug: "girls-frontline",
    display_name: "Girls' Frontline",
    news_source: Some(NewsSource::Steam),
    executable_name: "GirlsFrontLine.exe",
    client_process_name: "GirlsFrontLine.exe",
    exit_companions: &["ZFGameBrowser.exe"],
    steam_app_id: Some("3887700"),
    official_tools: &[
        Link { name: "Girls' Frontline Official", url: "https://gf.sunborngame.com/" },
        Link { name: "Girls' Frontline News", url: "https://store.steampowered.com/news/app/3887700" },
    ],
    community_tools: &[
        Link { name: "IOP Wiki", url: "https://iopwiki.com/wiki/Girls%27_Frontline" },
        Link { name: "Girls' Frontline Guides", url: "https://iopwiki.com/wiki/Category:Guides" },
    ],
    social_urls: &[("x", "https://x.com/GirlsFrontlineE")],
    ..GameProfile::BLANK
};

const RE1999_API: BluepochApi = BluepochApi {
    hot_update_urls: &["https://hotupdate-hw.sl916.com", "https://hotupdate-bak-hw.sl916.com"],
    activity_urls: &["https://launcher-hw.sl916.com", "https://launcher-bak-hw.sl916.com"],
    game_id: "60001",
    channel_id: 200,
    sub_channel_id: "6001",
    os_type: 2,
    env_type: 4,
    lang: "en",
    news_url: "https://re1999.bluepoch.com/",
};

const RE1999: GameProfile = GameProfile {
    id: "re1999",
    wallpaper_slug: "reverse-1999",
    display_name: "Reverse: 1999",
    managed: true,
    install: Install::Bluepoch(RE1999_API),
    max_path_tail: 200,
    extra_mirrors: &["https://download.bluepoch.com", "https://download-bak.bluepoch.com"],
    executable_name: "reverse1999.exe",
    client_process_name: "reverse1999.exe",
    shaders: Some(ShaderProfile { files: true, api: Some("dx11"), admin: true, ..ShaderProfile::UNITY }),
    exit_companions: &["ZFGameBrowser.exe", "UnityCrashHandler64.exe"],
    official_tools: &[
        Link { name: "Reverse: 1999 Official", url: "https://re1999.bluepoch.com/" },
        Link { name: "Reverse: 1999 News", url: "https://re1999.bluepoch.com/#news" },
    ],
    community_tools: &[
        Link { name: "Reverse: 1999 Wiki", url: "https://reverse1999.fandom.com/wiki/Reverse:1999_Wiki" },
        Link { name: "Reverse: 1999 Builds", url: "https://game8.co/games/Reverse-1999" },
    ],
    social_urls: &[
        ("discord", "https://discord.gg/reverse1999"),
        ("youtube", "https://www.youtube.com/@Reverse1999"),
        ("x", "https://twitter.com/Reverse1999_GL"),
    ],
    ..GameProfile::BLANK
};

const BD2: GameProfile = GameProfile {
    id: "bd2",
    wallpaper_slug: "brown-dust-2",
    display_name: "Brown Dust II",
    managed: true,
    install: Install::Bd2(Bd2Feed {
        starter_config_url: "https://pc.bd2.pmang.cloud/browndust2starter/starter/config/launcher_g.json",
        game_key: "10000002",
        news_api_url: "https://webapi.browndust2.com/api",
        news_url: "https://www.browndust2.com",
        news_locale: "en-us",
    }),
    executable_name: "BrownDust II.exe",
    client_process_name: "BrownDust II.exe",
    shaders: Some(ShaderProfile { files: true, api: Some("dx11"), ..ShaderProfile::UNITY }),
    exit_companions: &["UnityCrashHandler64.exe"],
    official_tools: &[
        Link { name: "Brown Dust II Official", url: "https://www.browndust2.com/en-us/" },
        Link { name: "Brown Dust II News", url: "https://www.browndust2.com/en-us/news?page=0&type=all" },
    ],
    community_tools: &[
        Link { name: "Brown Dust 2 Database", url: "https://dotgg.gg/brown-dust-2/" },
        Link { name: "Brown Dust 2 Tier Lists", url: "https://dotgg.gg/brown-dust-2/tier-lists/" },
    ],
    social_urls: &[
        ("discord", "https://discord.com/invite/qMbpbvWwja"),
        ("youtube", "https://www.youtube.com/channel/UCmnj4VhKgycXSq3-GrQhhgQ"),
    ],
    ..GameProfile::BLANK
};

const ARKNIGHTS_API: YostarApi = YostarApi {
    api_url: "https://api-launcher-en.yo-star.com",
    game_tag: "Arknights_EN",
    launcher_version: "1.8.1",
    sign_key: "DE7108E9B2842FD460F4777702727869",
    news_url: "https://www.arknights.global/news",
    news_api: "https://www.arknights.global/api/resource/news",
};

const ARKNIGHTS: GameProfile = GameProfile {
    id: "arknights",
    wallpaper_slug: "arknights",
    display_name: "Arknights",
    managed: true,
    install: Install::Yostar(ARKNIGHTS_API),
    executable_name: "Arknights.exe",
    client_process_name: "Arknights.exe",
    shaders: Some(ShaderProfile { files: true, admin: true, ..ShaderProfile::UNITY }),
    exit_companions: &["UnityCrashHandler64.exe"],
    graphics_api: Some(Choices { args: &[("dx11", &["-force-d3d11"]), ("dx12", &["-force-d3d12"])], default: "dx11" }),
    official_tools: &[
        Link { name: "Arknights Official", url: "https://www.arknights.global/" },
        Link { name: "Arknights News", url: "https://www.arknights.global/news" },
    ],
    community_tools: &[
        Link { name: "Arknights Terra Wiki", url: "https://arknights.wiki.gg/" },
        Link { name: "Penguin Statistics", url: "https://penguin-stats.io/" },
    ],
    social_urls: &[
        ("discord", "https://discord.com/invite/arknights"),
        ("youtube", "https://www.youtube.com/channel/UCR0J2NYGuC8epsa1O4DMmXQ"),
        ("x", "https://x.com/ArknightsEN"),
    ],
    ..GameProfile::BLANK
};

const BLUEARCHIVE: GameProfile = GameProfile {
    id: "bluearchive",
    wallpaper_slug: "blue-archive",
    display_name: "Blue Archive",
    news_source: Some(NewsSource::Nexon(NexonForum {
        forum_url: "https://forum.nexon.com",
        forum_alias: "bluearchive-en",
        country_code: "US",
        notice_boards: &["3028", "3219"],
        news_boards: &["3217", "3218"],
    })),
    executable_name: "BlueArchive.exe",
    client_process_name: "BlueArchive.exe",
    steam_app_id: Some("3557620"),
    official_tools: &[
        Link { name: "Blue Archive Official", url: "https://bluearchive.nexon.com/home" },
        Link { name: "Blue Archive News", url: "https://forum.nexon.com/bluearchive-en/board_list?board=3028" },
    ],
    community_tools: &[
        Link { name: "SchaleDB", url: "https://schaledb.com/" },
        Link { name: "Blue Archive Wiki", url: "https://bluearchive.wiki/" },
    ],
    social_urls: &[("discord", "https://discord.gg/bluearchiveglobal"), ("x", "https://x.com/en_BlueArchive")],
    ..GameProfile::BLANK
};

const DNA: GameProfile = GameProfile {
    id: "dna",
    wallpaper_slug: "duet-night-abyss",
    display_name: "Duet Night Abyss",
    managed: true,
    install: Install::Dna(DnaFeed {
        cdns: &[
            "https://pan01-cdn-ali-jp.dna-panstudio.com",
            "https://pan01-cdn-eo-jp.dna-panstudio.com",
            "https://pan01-cdn-aws-jp.dna-panstudio.com",
            "https://pan01-cdn-hs-jp.dna-panstudio.com",
        ],
        package_path: "Packages/Global/WindowsNoEditor/PC_OBT_Global_Pub",
        site_url: "https://duetnightabyss.dna-panstudio.com",
        news_category: "860",
        news_language: "EN",
    }),
    executable_name: "EM.exe",
    client_process_name: "EM-Win64-Shipping.exe",
    shaders: Some(ShaderProfile { admin: true, ..ShaderProfile::UNREAL }),
    graphics_api: Some(Choices { args: &[("dx11", &["-dx11"]), ("dx12", &[])], default: "dx12" }),
    official_tools: &[
        Link { name: "Duet Night Abyss Official", url: "https://duetnightabyss.dna-panstudio.com/#/home" },
        Link { name: "Duet Night Abyss News", url: "https://duetnightabyss.dna-panstudio.com/#/news" },
    ],
    social_urls: &[
        ("discord", "https://discord.com/invite/CuYCcPhKfA"),
        ("youtube", "https://www.youtube.com/@DuetNightAbyss_Official"),
        ("x", "https://x.com/DNAbyss_EN"),
    ],
    ..GameProfile::BLANK
};

const TAIMANIN: GameProfile = GameProfile {
    id: "taimanin",
    wallpaper_slug: "action-taimanin",
    display_name: "Action Taimanin",
    news_source: Some(NewsSource::Steam),
    executable_name: "ActionTaimanin.exe",
    client_process_name: "ActionTaimanin.exe",
    steam_app_id: Some("1335200"),
    official_tools: &[
        Link { name: "Action Taimanin Official", url: "https://www.actiontaimanin.net/" },
        Link { name: "Action Taimanin News", url: "https://www.actiontaimanin.net/news" },
    ],
    social_urls: &[
        ("youtube", "https://www.youtube.com/c/officialactiontaimanin"),
        ("x", "https://x.com/Action_Taimanin"),
    ],
    ..GameProfile::BLANK
};

const SILVERPALACE: GameProfile = GameProfile {
    id: "silverpalace",
    wallpaper_slug: "silver-palace",
    display_name: "Silver Palace",
    managed: true,
    install: Install::SilverPalace(SilverPalaceApi {
        site_url: "https://silverpalace.elementagames.com",
        api_urls: &["https://launch-server-ob.silverpalacegame.com", "https://launch-server-ob.elementagames.com"],
        app_id: "silver",
        platform: "official",
    }),
    install_root_marker: &[&["SilverPalace", "Binaries", "Win64", "SilverPalaceClient-Win64-Shipping.exe"]],
    launch_candidates: &[LaunchCandidate { parts: &["SilverPalaceClient.exe"], args: &[] }],
    executable_name: "SilverPalaceClient-Win64-Shipping.exe",
    client_process_name: "SilverPalaceClient-Win64-Shipping.exe",
    mods: Some(ModDefinition {
        kind: ModKind::Pak,
        variant: "sppak",
        disabled: true,
        staging_only: true,
        pak_dir: &["SilverPalace", "Content", "Paks", "~mods"],
        game_banana_id: Some(24145),
        game_banana_characters: Some(52707),
        experimental: true,
        ..ModDefinition::BLANK
    }),
    official_tools: &[Link { name: "Silver Palace Official", url: "https://silverpalace.elementagames.com/en-us/" }],
    social_urls: &[
        ("discord", "https://discord.gg/silverpalace"),
        ("youtube", "https://www.youtube.com/@SilverPalace-Official"),
        ("x", "https://x.com/SilverPalace_EN"),
    ],
    ..GameProfile::BLANK
};

const STELLASORA: GameProfile = GameProfile {
    id: "stellasora",
    wallpaper_slug: "stella-sora",
    display_name: "Stella Sora",
    managed: true,
    install: Install::Yostar(YostarApi {
        game_tag: "StellaSora_EN",
        news_url: "https://stellasora.global/news",
        news_api: "",
        ..ARKNIGHTS_API
    }),
    executable_name: "StellaSora.exe",
    client_process_name: "StellaSora.exe",
    exit_companions: &["UnityCrashHandler64.exe"],
    steam_app_id: Some("4813850"),
    official_tools: &[
        Link { name: "Stella Sora Official", url: "https://stellasora.global/" },
        Link { name: "Stella Sora News", url: "https://stellasora.global/news" },
    ],
    social_urls: &[
        ("discord", "https://discord.gg/stellasoraofficial"),
        ("youtube", "https://www.youtube.com/@StellaSoraEN"),
        ("x", "https://x.com/StellaSoraEN"),
    ],
    ..GameProfile::BLANK
};

const AETHERGAZER: GameProfile = GameProfile {
    id: "aethergazer",
    wallpaper_slug: "aether-gazer",
    display_name: "Aether Gazer",
    managed: true,
    install: Install::Zipped(ZipFeed {
        feed_url: "https://us-api.yongshigame.com/game-website-server/pass/sdk/get_update_version?gameId=1",
        maker: ZipMaker::Yongshi {
            news_api: "https://us-api.yongshigame.com/game-website-server/pass/game/news/list?websiteId=1",
            article_url: "https://www.aethergazer.com/main/article/?id=",
        },
    }),
    executable_name: "AetherGazer.exe",
    client_process_name: "AetherGazer.exe",
    exit_companions: &["UnityCrashHandler64.exe"],
    official_tools: &[
        Link { name: "Aether Gazer Official", url: "https://www.aethergazer.com/main/" },
        Link { name: "Aether Gazer News", url: "https://www.aethergazer.com/main/news/" },
    ],
    social_urls: &[
        ("discord", "https://discord.gg/aethergazerglobal"),
        ("youtube", "https://www.youtube.com/channel/UCOQQOafLaOY8TENJApgMKgw"),
        ("x", "https://x.com/AetherGazerEN"),
    ],
    ..GameProfile::BLANK
};

const GRANDCROSS: GameProfile = GameProfile {
    id: "grandcross",
    wallpaper_slug: "grand-cross",
    display_name: "The Seven Deadly Sins: Grand Cross",
    managed: true,
    install: Install::Zipped(ZipFeed {
        feed_url: "https://apis.netmarble.com/cpplauncher/api/game/nanagb/builds?buildCode=A",
        maker: ZipMaker::Netmarble { channel: "ypWjRL2aNi" },
    }),
    executable_name: "7dsgc.exe",
    client_process_name: "7dsgc.exe",
    exit_companions: &["UnityCrashHandler64.exe"],
    official_tools: &[
        Link { name: "Grand Cross Official", url: "https://7dsgc.netmarble.com/en" },
        Link { name: "Grand Cross News", url: "https://forum.netmarble.com/7ds_en" },
    ],
    social_urls: &[
        ("discord", "https://discord.gg/7dsgc"),
        ("youtube", "https://www.youtube.com/@TheSevenDeadlySinsGrandCross"),
        ("x", "https://x.com/7DS_en"),
    ],
    ..GameProfile::BLANK
};

const WWM_EXE: &[&str] = &["Engine", "Binaries", "Win64r", "wwm.exe"];
const WWM_PATCH_EXE: &[&str] = &["LocalData", "Patch", "BinPatch", "Engine", "Binaries", "Win64r", "wwm.exe"];

const WWM: GameProfile = GameProfile {
    id: "wwm",
    wallpaper_slug: "where-winds-meet",
    display_name: "Where Winds Meet",
    managed: true,
    install: Install::Wwm(WwmFeed {
        feed_url: "https://h72naxx2gb.update.easebar.com/pl/patchmd5_global_publish_win64_formal_o_usual.txt",
        files_url: "https://h72naxx2gb.gph.easebar.com",
        setup_url: "https://h72naxx2gb.gdl.easebar.com/wwm_1.0.0_neteaseglobal_setup.exe",
    }),
    install_root_marker: &[WWM_EXE, WWM_PATCH_EXE],
    launch_candidates: &[
        LaunchCandidate { parts: WWM_EXE, args: &[] },
        LaunchCandidate { parts: WWM_PATCH_EXE, args: &[] },
    ],
    executable_name: "wwm.exe",
    client_process_name: "wwm.exe",
    steam_app_id: Some("3564740"),
    official_tools: &[
        Link { name: "Where Winds Meet Official", url: "https://www.wherewindsmeetgame.com/" },
        Link { name: "Where Winds Meet News", url: "https://www.wherewindsmeetgame.com/news/" },
    ],
    social_urls: &[
        ("discord", "https://discord.gg/wherewindsmeet"),
        ("youtube", "https://www.youtube.com/@WhereWindsMeet"),
        ("x", "https://x.com/WhereWindsMeet_"),
    ],
    ..GameProfile::BLANK
};

impl HoyoPlay {
    pub const GLOBAL: HoyoPlay = HoyoPlay {
        biz: "",
        game_id: "",
        override_family: None,
        api_url: None,
        launcher_id: None,
        build_url: None,
        patch_build_url: None,
        language: None,
    };
}

// ------------ Regional Profiles ------------
// Each regional entry starts from its base game with its name and region, no Steam copy, and what it needs to be
// offered; the publisher helpers below then add the region's own launcher, game and feed values.

const HYP_CN_API_URL: &str = "https://hyp-api.mihoyo.com/hyp/hyp-connect/api";
const HYP_CN_LAUNCHER_ID: &str = "jGHBHlcOq1";
const CN_BUILD_URL: &str = "https://downloader-api.mihoyo.com/downloader/sophon_chunk/api/getBuild";
const CN_PATCH_BUILD_URL: &str = "https://downloader-api.mihoyo.com/downloader/sophon_chunk/api/getPatchBuild";
const HG_CN_LAUNCHER_APP_CODE: &str = "abYeZZ16BPluCFyT";
const YOSTAR_JP_API_URL: &str = "https://api-launcher-jp.yo-star.com";
const YOSTAR_KR_API_URL: &str = "https://api-launcher-kr.yo-star.com";

// Returns a regional entry made from its base game: its own id, name and region, no Steam copy, and what it needs.
const fn regional(
    base: GameProfile,
    id: &'static str,
    name: &'static str,
    region: &'static str,
    needs: &'static [Endpoint],
) -> GameProfile {
    GameProfile {
        id,
        base_game: Some(base.id),
        display_name: name,
        region,
        region_needs: needs,
        steam_app_id: None,
        steam_app_id_files: &[],
        steam_takeover: false,
        steam_start: false,
        ..base
    }
}

// Returns a HoYoverse China entry: the China HoYoPlay launcher, its own game, executable and settings key.
const fn hoyo_cn(
    base: GameProfile,
    id: &'static str,
    name: &'static str,
    biz: &'static str,
    game_id: &'static str,
    exe: &'static str,
    unity: UnitySettings,
) -> GameProfile {
    GameProfile {
        install: Install::Sophon(HoyoPlay {
            biz,
            game_id,
            override_family: Some("hoyoplay-cn"),
            api_url: Some(HYP_CN_API_URL),
            launcher_id: Some(HYP_CN_LAUNCHER_ID),
            build_url: Some(CN_BUILD_URL),
            patch_build_url: Some(CN_PATCH_BUILD_URL),
            language: Some("zh-cn"),
        }),
        executable_name: exe,
        client_process_name: exe,
        unity_settings: Some(unity),
        ..regional(base, id, name, "cn", &[Endpoint::HoyoBiz, Endpoint::HypLauncherId, Endpoint::BuildUrl])
    }
}

// Returns a Honkai Impact 3rd entry on the global HoYoPlay launcher: its own game id and settings key.
const fn hi3_global_api(
    id: &'static str,
    name: &'static str,
    region: &'static str,
    game_id: &'static str,
    registry: &'static str,
) -> GameProfile {
    GameProfile {
        install: Install::Sophon(HoyoPlay { game_id, ..HI3_HOYOPLAY }),
        unity_settings: Some(UnitySettings { registry, fps: None }),
        ..regional(HI3, id, name, region, &[Endpoint::HoyoBiz, Endpoint::HoyoGameId])
    }
}

// Returns a Kuro Games China entry: its own launcher index, which lists its own CDNs.
const fn kuro_cn(
    base: GameProfile,
    id: &'static str,
    name: &'static str,
    game_config_url: &'static str,
) -> GameProfile {
    GameProfile {
        install: Install::Kuro(KuroFeed { game_config_url, steam_game_config_url: None }),
        extra_mirrors: &[],
        sign_in: None,
        ..regional(base, id, name, "cn", &[Endpoint::GameConfigUrl])
    }
}

// Returns a Hypergryph China entry: the China launcher API with the official channel, and news from its base game.
const fn hypergryph_cn(base: GameProfile, id: &'static str, name: &'static str, app_code: &'static str) -> GameProfile {
    GameProfile {
        install: Install::Hypergryph(Gryphline {
            api_url: "https://launcher.hypergryph.com/api/proxy/batch_proxy",
            web_api_url: "https://launcher.hypergryph.com/api/proxy/web/batch_proxy",
            app_code,
            channel: "1",
            sub_channel: "1",
            seq: "3",
            language: "zh-cn",
            launcher_app_code: HG_CN_LAUNCHER_APP_CODE,
        }),
        news_from_base: true,
        wishes: None,
        sign_in: None,
        ..regional(base, id, name, "cn", &[Endpoint::HgApiUrl, Endpoint::HgAppCode])
    }
}

// Returns a regional entry on Yostar's launcher API: its own API host and tag, and news from the global game.
const fn yostar_region(
    base: GameProfile,
    id: &'static str,
    name: &'static str,
    region: &'static str,
    api_url: &'static str,
    tag: &'static str,
) -> GameProfile {
    let Install::Yostar(global) = base.install else { panic!("the base game uses Yostar's launcher API") };
    GameProfile {
        install: Install::Yostar(YostarApi { api_url, game_tag: tag, ..global }),
        news_from_base: true,
        ..regional(base, id, name, region, &[Endpoint::YsApiUrl, Endpoint::YsGameTag])
    }
}

// Returns a Reverse: 1999 entry: its own game, channel and sub-channel ids, and news from the global game.
const fn bluepoch_region(
    id: &'static str,
    name: &'static str,
    region: &'static str,
    (game_id, channel_id, sub_channel_id): (&'static str, i64, &'static str),
) -> GameProfile {
    GameProfile {
        install: Install::Bluepoch(BluepochApi { game_id, channel_id, sub_channel_id, ..RE1999_API }),
        news_from_base: true,
        ..regional(RE1999, id, name, region, &[Endpoint::BpGameId])
    }
}

pub static PROFILES: [GameProfile; 44] = [
    WUWA,
    ZZZ,
    HSR,
    NTE,
    ENDFIELD,
    GENSHIN,
    HI3,
    PETITPLANET,
    PGR,
    GF2,
    GF1,
    RE1999,
    BD2,
    ARKNIGHTS,
    BLUEARCHIVE,
    DNA,
    TAIMANIN,
    SILVERPALACE,
    STELLASORA,
    AETHERGAZER,
    GRANDCROSS,
    WWM,
    hoyo_cn(
        GENSHIN,
        "genshin-cn",
        "Genshin Impact CN",
        "hk4e_cn",
        "1Z8W5NHUQb",
        "YuanShen.exe",
        UnitySettings { registry: "Software\\miHoYo\\原神", fps: None },
    ),
    hoyo_cn(
        HSR,
        "hsr-cn",
        "Honkai: Star Rail CN",
        "hkrpg_cn",
        "64kMb5iAWu",
        "StarRail.exe",
        UnitySettings { registry: "Software\\miHoYo\\崩坏：星穹铁道", fps: Some("graphicsModel") },
    ),
    hoyo_cn(
        ZZZ,
        "zzz-cn",
        "Zenless Zone Zero CN",
        "nap_cn",
        "x6znKlJ0xK",
        "ZenlessZoneZero.exe",
        UnitySettings { registry: "Software\\miHoYo\\绝区零", fps: None },
    ),
    hoyo_cn(
        HI3,
        "hi3-cn",
        "Honkai Impact 3rd CN",
        "bh3_cn",
        "osvnlOc0S8",
        "BH3.exe",
        UnitySettings { registry: "Software\\miHoYo\\崩坏3", fps: None },
    ),
    hi3_global_api("hi3-sea", "Honkai Impact 3rd SEA", "sea", "bxPTXSET5t", "Software\\miHoYo\\Honkai Impact 3"),
    hi3_global_api("hi3-jp", "Honkai Impact 3rd JP", "jp", "g0mMIvshDb", "Software\\miHoYo\\崩壊3rd"),
    hi3_global_api("hi3-kr", "Honkai Impact 3rd KR", "kr", "uxB4MC7nzC", "Software\\miHoYo\\붕괴3rd"),
    hi3_global_api("hi3-tw", "Honkai Impact 3rd TW", "tw", "wkE5P5WsIf", "Software\\miHoYo\\崩壊3rd"),
    hoyo_cn(
        PETITPLANET,
        "petitplanet-cn",
        "Petit Planet CN",
        "hyg_cn",
        "ERYDdvf0w8",
        "PetitPlanet.exe",
        UnitySettings { registry: "Software\\miHoYo\\星布谷地", fps: None },
    ),
    kuro_cn(
        WUWA,
        "wuwa-cn",
        "Wuthering Waves CN",
        "https://prod-cn-alicdn-gamestarter.kurogame.com/launcher/game/10003_oLNgHF1CESo51DGHN2odtp40e3oI1HfZ/G152/official/index.json",
    ),
    kuro_cn(
        PGR,
        "pgr-cn",
        "Punishing: Gray Raven CN",
        "https://prod-cn-alicdn-gamestarter.kurogame.com/launcher/game/G148/10012_RnIUKs3r59Csliu3N0rl5uRWWBOFDaJL/index.json",
    ),
    GameProfile {
        install: Install::Netease(NteFeed {
            res_urls: &["https://yhcdn1.wmupd.com/clientRes", "https://yhcdn2.wmupd.com/clientRes"],
            launcher_urls: &[],
            app_id: "1289",
            branch: "publish_PC",
        }),
        install_root_marker: &[NTE_GAME_EXE],
        launch_candidates: &[LaunchCandidate { parts: NTE_GAME_EXE, args: &[] }],
        executable_name: "HTGame.exe",
        exit_companions: &[],
        front_end: None,
        resource_quality: None,
        ..regional(NTE, "nte-cn", "Neverness to Everness CN", "cn", &[Endpoint::NteAppId])
    },
    hypergryph_cn(ENDFIELD, "endfield-cn", "Arknights: Endfield CN", "6LL0KJuqHBVz33WK"),
    hypergryph_cn(ARKNIGHTS, "arknights-cn", "Arknights CN", "GzD1CpaWgmSq1wew"),
    yostar_region(ARKNIGHTS, "arknights-jp", "Arknights JP", "jp", YOSTAR_JP_API_URL, "Arknights_JP"),
    yostar_region(ARKNIGHTS, "arknights-kr", "Arknights KR", "kr", YOSTAR_KR_API_URL, "Arknights_KR"),
    bluepoch_region("re1999-jp", "Reverse: 1999 JP", "jp", ("70001", 300, "6002")),
    GameProfile {
        extra_mirrors: &[],
        ..bluepoch_region("re1999-kr", "Reverse: 1999 KR", "kr", ("90001", 202, "6004"))
    },
    GameProfile {
        install: Install::Gf2(Gf2Feed {
            config_url: "https://gf2-zoneinfo.sunborngame.com/flexible_config?version=1.0.2",
            ..GF2_FEED
        }),
        ..regional(GF2, "gf2-cn", "Girls' Frontline 2: Exilium CN", "cn", &[Endpoint::Gf2ConfigUrl])
    },
    GameProfile {
        install: Install::Gf2(Gf2Feed {
            config_url: "https://gf2-launcher-{region}.haoplay.com/flexible_config?version=1.0.2",
            ..GF2_FEED
        }),
        server_regions: &["asia", "jp", "kr"],
        ..regional(GF2, "gf2-haoplay", "Girls' Frontline 2: Exilium Haoplay", "haoplay", &[Endpoint::Gf2ConfigUrl])
    },
    yostar_region(STELLASORA, "stellasora-jp", "Stella Sora JP", "jp", YOSTAR_JP_API_URL, "StellaSora_JP"),
    yostar_region(STELLASORA, "stellasora-kr", "Stella Sora KR", "kr", YOSTAR_KR_API_URL, "StellaSora_KR"),
];

// ------------ Profile Lookups ------------
// Small getters that read one field out of a profile. Endpoint fields are the built-in values unless the signed
// endpoint list moves them, with the chosen download server filled in.

const REGION_SLOT: &str = "{region}";

// Returns the profile for an id, or nothing when the id is unknown.
pub fn known_profile(id: &str) -> Option<&'static GameProfile> {
    PROFILES.iter().find(|profile| profile.id == id)
}

// Returns the profile for an id, falling back to Wuthering Waves with a warning when unknown.
pub fn profile(id: &str) -> &'static GameProfile {
    match known_profile(id) {
        Some(p) => p,
        None => {
            log::warn!("game_profiles: unknown game id \"{id}\", falling back to WUWA.");
            known_profile(DEFAULT_GAME_ID).expect("WUWA profile must exist")
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Engine {
    Unity,
    Unreal,
}

impl Engine {
    // Returns the window class name the engine's game windows use.
    pub fn window_class(self) -> &'static str {
        match self {
            Engine::Unity => "UnityWndClass",
            Engine::Unreal => "UnrealWindow",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShaderProfile {
    pub engine: Engine,
    pub api: Option<&'static str>,
    pub admin: bool,
    pub files: bool,
    pub cache_bytes_per_item: Option<u64>,
    pub log: Option<&'static str>,
    pub recorder: bool,
}

impl ShaderProfile {
    pub const UNITY: ShaderProfile = ShaderProfile {
        engine: Engine::Unity,
        api: None,
        admin: false,
        files: false,
        cache_bytes_per_item: None,
        log: None,
        recorder: true,
    };
    pub const UNREAL: ShaderProfile = ShaderProfile { engine: Engine::Unreal, ..ShaderProfile::UNITY };
}

// Reads a game's shader settings, or nothing when the game has no known shader engine.
pub fn shader_profile(profile: &GameProfile) -> Option<ShaderProfile> {
    profile.shaders
}

// Lists the ids of every game that supports shader pre-compilation.
pub fn shader_game_ids() -> impl Iterator<Item = &'static str> {
    GAME_IDS.iter().copied().filter(|id| known_profile(id).and_then(shader_profile).is_some())
}

// Tells whether Peebify can install and update the game itself.
pub fn is_managed(profile: &GameProfile) -> bool {
    profile.managed
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallMode {
    Default,
    Sophon,
    Netease,
    Hypergryph,
    Gf2,
    Bluepoch,
    Bd2,
    Dna,
    Yostar,
    SilverPalace,
    Zipped,
    Wwm,
}

impl InstallMode {
    // Returns the install mode a profile downloads with.
    pub fn of(profile: &GameProfile) -> Self {
        match profile.install {
            Install::Unmanaged | Install::Kuro(_) => Self::Default,
            Install::Sophon(_) => Self::Sophon,
            Install::Netease(_) => Self::Netease,
            Install::Hypergryph(_) => Self::Hypergryph,
            Install::Gf2(_) => Self::Gf2,
            Install::Bluepoch(_) => Self::Bluepoch,
            Install::Bd2(_) => Self::Bd2,
            Install::Dna(_) => Self::Dna,
            Install::Yostar(_) => Self::Yostar,
            Install::SilverPalace(_) => Self::SilverPalace,
            Install::Zipped(_) => Self::Zipped,
            Install::Wwm(_) => Self::Wwm,
        }
    }

    // Returns the install mode's name for logs, or nothing for the default downloader.
    pub fn name(self) -> Option<&'static str> {
        match self {
            Self::Default => None,
            Self::Sophon => Some("sophon"),
            Self::Netease => Some("netease"),
            Self::Hypergryph => Some("hypergryph"),
            Self::Gf2 => Some("gf2"),
            Self::Bluepoch => Some("bluepoch"),
            Self::Bd2 => Some("bd2"),
            Self::Dna => Some("dna"),
            Self::Yostar => Some("yostar"),
            Self::SilverPalace => Some("silverpalace"),
            Self::Zipped => Some("zipped"),
            Self::Wwm => Some("wwm"),
        }
    }
}

// Fills the chosen download server into an endpoint that names one.
fn with_region(profile: &GameProfile, value: String) -> String {
    match value.contains(REGION_SLOT) {
        true => value.replace(REGION_SLOT, &server_region(profile)),
        false => value,
    }
}

// Returns the value the signed endpoint list sets for the game's field, or nothing when it sets none.
fn signed_endpoint(profile: &GameProfile, key: &str) -> Option<Value> {
    crate::backend::system::remote_config::signed_endpoint(profile_id(profile), key)
}

// Fills in the download server of a signed text value and keeps it only when it is allowed for the field.
fn signed_text(profile: &GameProfile, key: &str, signed: Option<&Value>) -> Option<String> {
    let value = with_region(profile, signed?.as_str()?.trim().to_string());
    if value.is_empty() || !crate::backend::system::remote_config::endpoint_allowed(key, &value) {
        crate::backend::system::remote_config::note_refused_endpoint(profile_id(profile), key);
        return None;
    }
    Some(value)
}

// Fills in the download server of a signed list and keeps it only when every entry is allowed for the field.
fn signed_list(profile: &GameProfile, key: &str, signed: Option<&Value>) -> Option<Vec<String>> {
    let items = signed?.as_array()?;
    let filled: Option<Vec<String>> =
        items.iter().map(|item| Some(with_region(profile, item.as_str()?.trim().to_string()))).collect();
    let allowed = |values: &Vec<String>| {
        !values.is_empty()
            && values.iter().all(|value| crate::backend::system::remote_config::endpoint_allowed(key, value))
    };
    let kept = filled.filter(allowed);
    if kept.is_none() {
        crate::backend::system::remote_config::note_refused_endpoint(profile_id(profile), key);
    }
    kept
}

// Returns an endpoint field of the profile with the chosen download server filled in, or nothing when it is empty.
pub fn endpoint(profile: &GameProfile, field: Endpoint) -> Option<String> {
    if let Some(value) = signed_text(profile, field.key(), signed_endpoint(profile, field.key()).as_ref()) {
        return Some(value);
    }
    let built_in = field.built_in(profile).map(str::trim).filter(|value| !value.is_empty());
    built_in.map(|value| with_region(profile, value.into()))
}

// Returns an endpoint field with the download server filled in, or an error naming the game when it is missing.
pub fn required_endpoint(profile: &GameProfile, field: Endpoint) -> Result<String, String> {
    endpoint(profile, field).ok_or_else(|| format!("{} is missing its {} setting.", display_name(profile), field.key()))
}

// Returns an endpoint list of the profile with the download server filled in, without empty entries.
pub fn endpoint_list(profile: &GameProfile, field: EndpointList) -> Vec<String> {
    if let Some(values) = signed_list(profile, field.key(), signed_endpoint(profile, field.key()).as_ref()) {
        return values;
    }
    field
        .built_in(profile)
        .iter()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .map(|value| with_region(profile, value))
        .collect()
}

// Returns the game's display name, or an empty string when it has none.
pub fn display_name(profile: &GameProfile) -> &'static str {
    profile.display_name
}

// Returns the profile's id.
pub fn profile_id(profile: &GameProfile) -> &'static str {
    profile.id
}

// Returns the file name of the game's main executable.
pub fn executable_name(profile: &GameProfile) -> &'static str {
    profile.executable_name
}

// Returns the Unity data folder that sits beside the executable.
pub fn data_dir(install_path: &Path, executable_name: &str) -> PathBuf {
    install_path.join(format!("{}_Data", executable_name.trim_end_matches(".exe")))
}

// Returns a folder name safe for Windows, made from the game's display name or id.
pub fn install_folder_name(profile: &GameProfile) -> String {
    let name = display_name(profile);
    let name = if name.is_empty() { profile_id(profile) } else { name };
    name.chars()
        .filter(|c| !matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*'))
        .collect::<String>()
        .trim()
        .trim_end_matches(|c: char| c == '.' || c.is_whitespace())
        .to_string()
}

pub const DEFAULT_MAX_PATH_TAIL: usize = 160;

// Returns how many path characters the game needs below its folder.
pub fn max_path_tail(profile: &GameProfile) -> usize {
    profile.max_path_tail
}

// Returns the name of the game's real client process, falling back to its executable.
pub fn client_process_name(profile: &GameProfile) -> &'static str {
    Some(profile.client_process_name).filter(|s| !s.is_empty()).unwrap_or(profile.executable_name)
}

// Returns the default resource quality, only for games that offer quality choices.
pub fn resource_quality_default(profile: &GameProfile) -> Option<&'static str> {
    profile.resource_quality.map(|choices| choices.default)
}

// Tells whether the game offers the resource quality.
pub fn offers_quality(profile: &GameProfile, quality: &str) -> bool {
    profile.resource_quality.is_some_and(|choices| choices.args_of(quality).is_some())
}

// Returns the path parts of each file that can mark a game's install root, if it has any.
pub fn install_root_markers(profile: &GameProfile) -> Option<&'static [&'static [&'static str]]> {
    Some(profile.install_root_marker).filter(|markers| !markers.is_empty())
}

// Returns the helper processes that should close together with the game.
pub fn exit_companions(profile: &GameProfile) -> &'static [&'static str] {
    profile.exit_companions
}

// Returns the name of the process the game must be launched from, if any.
pub fn launch_parent(profile: &GameProfile) -> Option<&'static str> {
    profile.launch_parent.filter(|name| !name.is_empty())
}

// Returns the game's front end settings when the given executable is its own front end.
pub fn front_end(profile: &GameProfile, executable: &std::path::Path) -> Option<FrontEnd> {
    let spec = profile.front_end?;
    let file_name = executable.file_name()?.to_str()?;
    file_name.eq_ignore_ascii_case(executable_name(profile)).then_some(spec)
}

// Keeps suspended games' definitions available for preserving profiles and clearing previously staged files.
pub(crate) fn mod_definition(profile: &GameProfile) -> Option<&ModDefinition> {
    profile.mods.as_ref()
}

// Returns only mod settings that are available to the player and the game launcher.
pub fn mod_config(profile: &GameProfile) -> Option<&ModDefinition> {
    mod_definition(profile).filter(|mods| !mods.disabled)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ModKind {
    Xxmi,
    Pak,
}

// Returns how the game's mods work: XXMI's loader, or Unreal pak files placed in the game; nothing without mods.
pub fn mod_kind(profile: &GameProfile) -> Option<ModKind> {
    mod_config(profile).map(|mods| mods.kind)
}

// Returns the game's pak folder even when it only needs cleanup, rejecting paths outside the install.
pub fn mod_pak_dir(profile: &GameProfile) -> Option<&'static [&'static str]> {
    let mods = mod_definition(profile).filter(|mods| mods.kind == ModKind::Pak)?;
    let safe = |part: &&str| !part.is_empty() && *part != "." && *part != ".." && !part.contains(['/', '\\', ':']);
    (!mods.pak_dir.is_empty() && mods.pak_dir.iter().all(safe)).then_some(mods.pak_dir)
}

// Returns the mod loader variant the game uses, if any.
pub fn mod_variant(profile: &GameProfile) -> Option<&'static str> {
    mod_config(profile).map(|mods| mods.variant)
}

// Returns how the mod loader attaches to the game, defaulting to hook.
pub fn mod_loader_mode(profile: &GameProfile) -> &'static str {
    mod_config(profile).and_then(|mods| mods.loader_mode).unwrap_or("hook")
}

// Returns the launch arguments that force DX11 when mods are on.
pub fn mod_force_dx11_args(profile: &GameProfile) -> Vec<String> {
    mod_config(profile).map_or(&[][..], |mods| mods.force_dx11_args).iter().map(|arg| arg.to_string()).collect()
}

// Returns the game's GameBanana id, if it has one.
pub fn mod_gamebanana_id(profile: &GameProfile) -> Option<u64> {
    mod_config(profile)?.game_banana_id
}

// Returns the GameBanana category whose own categories are the game's characters, if it has one.
pub fn mod_gamebanana_characters(profile: &GameProfile) -> Option<u64> {
    mod_config(profile)?.game_banana_characters
}

// Returns the GameBanana page of the game's RabbitFX, a helper many of its mods call, if it has one.
pub fn mod_rabbitfx_page(profile: &GameProfile) -> Option<u64> {
    mod_config(profile)?.rabbitfx_page
}

// Lists the mod loader ini values the game needs, as section, key and value text.
pub fn mod_ini_defaults(profile: &GameProfile) -> Vec<(String, String, String)> {
    let defaults = mod_config(profile).map_or(&[][..], |mods| mods.ini_defaults);
    defaults.iter().map(|(section, key, value)| (section.to_string(), key.to_string(), value.to_string())).collect()
}

// Tells whether Peebify can stage mod files for the game without providing an in-game loader.
pub fn mod_staging_only(profile: &GameProfile) -> bool {
    mod_config(profile).is_some_and(|mods| mods.staging_only)
}

// Tells whether the game's mod support is marked experimental.
pub fn mod_is_experimental(profile: &GameProfile) -> bool {
    mod_config(profile).is_some_and(|mods| mods.experimental)
}

// Returns the frame rate the game's own settings can be raised to, or nothing when it has no such option.
pub fn frame_rate_setting(profile: &GameProfile) -> Option<u32> {
    profile.fps_setting
}

// ------------ Game Paths ------------
// Where a game really lives from the folder someone picked, the Windows path length budget, and the places Peebify
// offers to install a game into, best first.

// ------------ Game Path Checks ------------
// Figures out where a game really lives from the folder someone picked, looking a few levels in each direction for its executable, and decides if that folder is acceptable.
// It also holds the Windows path length budget, since some games break when installed too deep.

pub struct Validation {
    pub is_valid: bool,
    pub error: Option<String>,
    pub resolved_path: Option<String>,
}

impl Validation {
    // Builds a failed check carrying the given error.
    fn invalid(error: impl Into<String>) -> Self {
        Self { is_valid: false, error: Some(error.into()), resolved_path: None }
    }
}

// Returns the absolute form of a path, or the path itself when that fails.
fn resolve(path: &Path) -> PathBuf {
    std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())
}

const WALK_DIR_BUDGET: usize = 5_000;
const WHOLE_DRIVE: &str = "Pick the game's own folder, not a whole drive.";

// Tells whether the path is the root of a whole drive.
fn is_volume_root(path: &Path) -> bool {
    resolve(path).parent().is_none()
}

// Tells whether a folder is hidden, a system folder or the Windows folder, which searches skip.
fn skipped_dir(entry: &std::fs::DirEntry) -> bool {
    use std::os::windows::fs::MetadataExt;
    const HIDDEN_OR_SYSTEM: u32 = 0x2 | 0x4;
    if entry.metadata().is_ok_and(|m| m.file_attributes() & HIDDEN_OR_SYSTEM != 0) {
        return true;
    }
    std::env::var_os("SystemRoot").is_some_and(|root| entry.path().as_os_str().eq_ignore_ascii_case(&root))
}

// Lists a folder's searchable subfolders, or nothing once the shared search budget runs out.
fn subdirs(dir: &Path, budget: &mut usize) -> Option<Vec<PathBuf>> {
    if *budget == 0 {
        return None;
    }
    *budget -= 1;
    Some(
        std::fs::read_dir(dir)
            .ok()?
            .filter_map(|e| e.ok())
            .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false) && !skipped_dir(e))
            .map(|e| e.path())
            .collect(),
    )
}

// Finds the folder holding the executable, searching the picked folder and a few levels below it.
pub fn find_game_install_root(game_path: &Path, executable_name: &str, max_depth: u32) -> Option<PathBuf> {
    if executable_name.is_empty() {
        return None;
    }
    if game_path.join(executable_name).exists() {
        return Some(game_path.to_path_buf());
    }
    if is_volume_root(game_path) {
        return None;
    }

    fn walk(dir: &Path, exe: &str, depth: u32, max_depth: u32, budget: &mut usize) -> Option<PathBuf> {
        if depth > max_depth {
            return None;
        }
        let entries = subdirs(dir, budget)?;

        for sub in &entries {
            if sub.join(exe).exists() {
                return Some(sub.clone());
            }
        }
        for sub in &entries {
            if let Some(found) = walk(sub, exe, depth + 1, max_depth, budget) {
                return Some(found);
            }
        }
        None
    }

    let mut budget = WALK_DIR_BUDGET;
    walk(game_path, executable_name, 1, max_depth, &mut budget)
}

// Finds the install root by its marker files, looking up through the parents for each in turn and then down.
pub fn find_install_root_by_marker(game_path: &Path, markers: &[&[&str]], max_depth: u32) -> Option<PathBuf> {
    let holds = |root: &Path, marker: &[&str]| {
        !marker.is_empty() && marker.iter().fold(root.to_path_buf(), |path, part| path.join(part)).exists()
    };
    let marker_exists = |root: &Path| markers.iter().any(|marker| holds(root, marker));

    let start = resolve(game_path);
    for marker in markers {
        if let Some(root) = start.ancestors().take(5).find(|dir| holds(dir, marker)) {
            return Some(root.to_path_buf());
        }
    }

    if is_volume_root(game_path) {
        return None;
    }

    fn walk(
        dir: &Path,
        depth: u32,
        max_depth: u32,
        marker_exists: &dyn Fn(&Path) -> bool,
        budget: &mut usize,
    ) -> Option<PathBuf> {
        if depth > max_depth {
            return None;
        }
        if marker_exists(dir) {
            return Some(dir.to_path_buf());
        }
        if depth == max_depth {
            return None;
        }
        for sub in subdirs(dir, budget)? {
            if let Some(found) = walk(&sub, depth + 1, max_depth, marker_exists, budget) {
                return Some(found);
            }
        }
        None
    }

    let mut budget = WALK_DIR_BUDGET;
    walk(&resolve(game_path), 0, max_depth, &marker_exists, &mut budget)
}

// Returns the first launch executable that exists and its arguments, else the first candidate or the main executable.
pub fn resolve_launch(install_root: &Path, profile: &GameProfile) -> (PathBuf, Vec<String>) {
    let joined = |parts: &[&str]| parts.iter().fold(install_root.to_path_buf(), |p, part| p.join(part));
    let args = |candidate: &LaunchCandidate| candidate.args.iter().map(|arg| arg.to_string()).collect();
    for candidate in profile.launch_candidates {
        let path = joined(candidate.parts);
        if path.exists() {
            return (path, args(candidate));
        }
    }
    match profile.launch_candidates.first() {
        Some(first) => (joined(first.parts), args(first)),
        None => (install_root.join(executable_name(profile)), Vec::new()),
    }
}

// Returns the path of the executable a launch would start.
pub fn launch_executable_path(install_root: &Path, profile: &GameProfile) -> PathBuf {
    resolve_launch(install_root, profile).0
}

pub const WINDOWS_MAX_PATH: usize = 259;

// Returns the longest install folder path the game can use under the Windows limit.
pub fn max_install_root_len(profile: &GameProfile) -> usize {
    WINDOWS_MAX_PATH.saturating_sub(max_path_tail(profile))
}

// Tells whether the folder is short enough for the game's path budget.
pub fn fits_path_budget(root: &Path, profile: &GameProfile) -> bool {
    root_len(root) <= max_install_root_len(profile)
}

// Returns a folder path's length in UTF-16 characters, ignoring trailing slashes.
pub(crate) fn root_len(root: &Path) -> usize {
    root.to_string_lossy().trim_end_matches(['\\', '/']).encode_utf16().count()
}

// Explains how far a folder is over the game's path budget, or nothing when it fits.
pub fn path_budget_error(root: &Path, profile: &GameProfile) -> Option<String> {
    let limit = max_install_root_len(profile);
    let len = root_len(root);
    if len <= limit {
        return None;
    }
    Some(format!(
        "This folder is {} character{} too deep for {}. Windows limits the game to {WINDOWS_MAX_PATH}-character paths, and {} needs {} of those for the files it writes itself, so its folder has to be at most {limit} characters long (this one is {len}). Pick a shorter folder, such as one directly off C:\\.",
        len - limit,
        if len - limit == 1 { "" } else { "s" },
        display_name(profile),
        display_name(profile),
        max_path_tail(profile),
    ))
}

// Checks a picked folder for the game and gives back the real install root when it differs.
pub fn validate_game_path_for_profile(game_path: &str, profile: &GameProfile) -> Validation {
    if game_path.is_empty() {
        return Validation::invalid("No path provided.");
    }
    let picked = Path::new(game_path);

    if let Some(markers) = install_root_markers(profile) {
        let Some(install_root) = find_install_root_by_marker(picked, markers, 4) else {
            return Validation::invalid(if is_volume_root(picked) {
                WHOLE_DRIVE.to_string()
            } else {
                format!("Could not find {} game files in this folder or its parents.", display_name(profile))
            });
        };
        let launch_exe = launch_executable_path(&install_root, profile);
        if !launch_exe.exists() {
            let base = launch_exe.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            return Validation::invalid(format!("\"{base}\" not found under the detected install folder."));
        }
        let selected = resolve(picked);
        let resolved = resolve(&install_root);
        return Validation {
            is_valid: true,
            error: None,
            resolved_path: (resolved != selected).then(|| install_root.to_string_lossy().to_string()),
        };
    }

    let exe = executable_name(profile);
    let Some(resolved) = find_game_install_root(picked, exe, 4) else {
        return Validation::invalid(if is_volume_root(picked) {
            WHOLE_DRIVE.to_string()
        } else {
            format!("\"{exe}\" not found in this folder or its subfolders.")
        });
    };
    let resolved_str = resolved.to_string_lossy().to_string();
    Validation { is_valid: true, error: None, resolved_path: (resolved_str != game_path).then_some(resolved_str) }
}

// ------------ Default Install Folders ------------
// The places Peebify offers to install a game into, best first, and whether a game already sits in one of them.
pub(crate) const GAMES_DIR_NAME: &str = "games";

// Returns the launcher's own folder, or the project folder in debug builds.
pub(crate) fn launcher_dir() -> PathBuf {
    if cfg!(debug_assertions) {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).parent().map(|p| p.to_path_buf()).unwrap_or_default()
    } else {
        crate::backend::system::host::exe_dir().unwrap_or_default()
    }
}

pub(crate) const WINDOWS_FOLDER_REFUSAL: &str = "Windows protects that folder. Pick one outside the Windows folder.";

// Tells whether a folder is inside the Windows folder, the one place games and mods may never go.
pub(crate) fn is_windows_folder(dir: &Path) -> bool {
    let named = crate::backend::system::host::windows_dir().to_string_lossy().into_owned();
    is_under_any(dir, &["SystemRoot", "windir"]) || is_under_roots(dir, [named])
}

// Tells whether a folder is inside one of the folders the environment variables name.
fn is_under_any(dir: &Path, vars: &[&str]) -> bool {
    is_under_roots(dir, vars.iter().filter_map(|var| std::env::var(var).ok()))
}

// Tells whether a folder is one of these roots or inside one, ignoring case.
fn is_under_roots(dir: &Path, roots: impl IntoIterator<Item = String>) -> bool {
    let dir_lower = dir.to_string_lossy().to_lowercase();
    roots
        .into_iter()
        .filter(|v| !v.is_empty())
        .map(|v| v.trim_end_matches('\\').to_lowercase())
        .any(|root| dir_lower == root || dir_lower.starts_with(&format!("{root}\\")))
}

// Returns where games go by the launcher: in its own folder, or beside one setup locked, as games write to theirs.
fn launcher_games_root(launcher: &Path, locked: bool) -> PathBuf {
    match launcher.parent().filter(|_| locked) {
        Some(drive) => drive.join(DRIVE_GAMES_DIR),
        None => launcher.join(GAMES_DIR_NAME),
    }
}

// Lists the folders Peebify offers for a new install, those that fit the path budget first.
pub(crate) fn default_install_dirs(profile: &GameProfile) -> Vec<(&'static str, PathBuf)> {
    let folder_name = install_folder_name(profile);

    let mut candidates: Vec<(&'static str, PathBuf)> = Vec::with_capacity(3);

    let dir = launcher_dir();
    let system_folders = ["ProgramFiles", "ProgramFiles(x86)", "ProgramW6432", "SystemRoot", "windir"];
    if !is_under_any(&dir, &system_folders) {
        let locked = crate::backend::system::fs_util::locked_home(&dir);
        candidates.push(("launcher", launcher_games_root(&dir, locked).join(&folder_name)));
    }

    if let Some(home) = crate::backend::system::host::profile_dir() {
        candidates.push(("user-home", home.join("Peebify Games").join(&folder_name)));
    }

    candidates.push(("system-drive", system_drive_games_root().join(&folder_name)));

    candidates.sort_by_key(|(_, dir)| !fits_path_budget(dir, profile));
    candidates
}

pub(crate) const DRIVE_GAMES_DIR: &str = "Peebify Games";

// Returns the Peebify Games folder at the root of the system drive.
pub(crate) fn system_drive_games_root() -> PathBuf {
    let system_drive = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".to_string());
    Path::new(&format!("{system_drive}\\")).join(DRIVE_GAMES_DIR)
}

// Finds a valid install of the game in one of the default folders, skipping unfinished fresh installs.
pub(crate) fn install_in_default_dirs(profile: &'static GameProfile) -> Option<String> {
    default_install_dirs(profile).into_iter().find_map(|(_, dir)| {
        if !dir.is_dir() {
            return None;
        }
        let picked = dir.to_string_lossy().to_string();
        let validation = validate_game_path_for_profile(&picked, profile);
        if !validation.is_valid {
            return None;
        }
        let resolved = validation.resolved_path.unwrap_or(picked);
        if is_unfinished_fresh_install(&dir, Path::new(&resolved)) {
            log::info!("Startup scan: skipped {resolved} because a fresh install there never finished.");
            return None;
        }
        Some(resolved)
    })
}

// Tells whether a fresh install that never finished owns the folder or its install root.
pub(crate) fn is_unfinished_fresh_install(dir: &Path, resolved: &Path) -> bool {
    crate::backend::downloads::validator::install_marker_owns_dir(dir) == Some(true)
        || crate::backend::downloads::validator::install_marker_owns_dir(resolved) == Some(true)
}

// ------------ Game Regions ------------
// The other regions of a game, each its own library entry built from its base game's profile with the region's own
// values on top. A region is offered once every endpoint it needs is known.

pub const REGIONAL_IDS: [&str; 22] = [
    "genshin-cn",
    "hsr-cn",
    "zzz-cn",
    "hi3-cn",
    "hi3-sea",
    "hi3-jp",
    "hi3-kr",
    "hi3-tw",
    "petitplanet-cn",
    "wuwa-cn",
    "pgr-cn",
    "nte-cn",
    "endfield-cn",
    "arknights-cn",
    "arknights-jp",
    "arknights-kr",
    "re1999-jp",
    "re1999-kr",
    "gf2-cn",
    "gf2-haoplay",
    "stellasora-jp",
    "stellasora-kr",
];

// Returns the game a regional entry was made from, or the game's own id when it is not a regional entry.
pub fn base_id(profile: &GameProfile) -> &'static str {
    profile.base_game.unwrap_or(profile.id)
}

// Tells whether a game belongs in lists of games: a main game always, a regional entry once it is in the library.
pub fn listed(id: &str, visible: &Value) -> bool {
    !REGIONAL_IDS.contains(&id) || visible.as_array().is_some_and(|shown| shown.iter().any(|entry| entry == id))
}

// Tells whether every endpoint a regional entry needs is known, so it can be offered.
pub fn region_ready(profile: &GameProfile) -> bool {
    profile.region_needs.iter().all(|field| endpoint(profile, *field).is_some())
}

// Lists the regional entries that can be chosen now.
pub fn ready_regions() -> Vec<&'static str> {
    REGIONAL_IDS.iter().copied().filter(|id| known_profile(id).is_some_and(region_ready)).collect()
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use super::{executable_name, profile, profile_id, GAME_IDS, *};

    // ------------ Profile Table Tests ------------

    fn hoyoplay(id: &str) -> HoyoPlay {
        match profile(id).install {
            Install::Sophon(hoyo) => hoyo,
            other => panic!("{id} is not a HoYoPlay game: {other:?}"),
        }
    }

    #[test]
    fn the_table_follows_the_game_ids_once_each() {
        let ids: Vec<&str> = PROFILES.iter().map(|profile| profile.id).collect();
        assert_eq!(ids, GAME_IDS);
        let mut unique = ids.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(unique.len(), ids.len());
        assert_eq!(PROFILES.iter().filter(|profile| profile.base_game.is_some()).count(), REGIONAL_IDS.len());
    }

    #[test]
    fn an_unknown_id_falls_back_to_wuthering_waves_only_where_asked() {
        assert_eq!(profile_id(profile("not-a-game")), DEFAULT_GAME_ID);
        assert_eq!(profile_id(profile("")), DEFAULT_GAME_ID);
        assert!(known_profile("not-a-game").is_none());
        assert_eq!(known_profile("hsr").map(profile_id), Some("hsr"));
    }

    #[test]
    fn every_profile_carries_its_mandatory_settings() {
        let text = |id: &str, name: &str, value: &str| assert!(!value.trim().is_empty(), "{id} has no {name}");
        let list = |id: &str, name: &str, values: &[&str]| {
            assert!(!values.is_empty(), "{id} has no {name}");
            assert!(values.iter().all(|value| !value.trim().is_empty()), "{id} has an empty {name}");
        };
        for profile in &PROFILES {
            let id = profile.id;
            for (name, value) in [
                ("wallpaper slug", profile.wallpaper_slug),
                ("display name", profile.display_name),
                ("executable", profile.executable_name),
                ("client process", profile.client_process_name),
            ] {
                text(id, name, value);
            }
            assert!(!profile.official_tools.is_empty(), "{id} has no official site");
            for link in profile.official_tools.iter().chain(profile.community_tools) {
                text(id, "link name", link.name);
                assert!(link.url.starts_with("https://"), "{id} {}", link.url);
            }
            for (platform, url) in profile.social_urls {
                text(id, "social platform", platform);
                assert!(url.starts_with("https://"), "{id} {url}");
            }
            match profile.install {
                Install::Unmanaged => assert!(!profile.managed, "{id} is managed without a download source"),
                Install::Kuro(kuro) => text(id, "gameConfigUrl", kuro.game_config_url),
                Install::Sophon(hoyo) => {
                    text(id, "hoyoBiz", hoyo.biz);
                    text(id, "hoyoGameId", hoyo.game_id);
                }
                Install::Netease(nte) => {
                    list(id, "nteResUrls", nte.res_urls);
                    text(id, "nteBranch", nte.branch);
                    text(id, "nteAppId", nte.app_id);
                }
                Install::Hypergryph(hg) => {
                    for value in [hg.api_url, hg.web_api_url, hg.app_code, hg.channel, hg.sub_channel, hg.seq] {
                        text(id, "Gryphline setting", value);
                    }
                    text(id, "hgLanguage", hg.language);
                    text(id, "hgLauncherAppCode", hg.launcher_app_code);
                }
                Install::Gf2(gf2) => {
                    text(id, "gf2ConfigUrl", gf2.config_url);
                    text(id, "gf2ClientPackage", gf2.client_package);
                }
                Install::Bluepoch(bp) => {
                    list(id, "bpHotUpdateUrls", bp.hot_update_urls);
                    list(id, "bpActivityUrls", bp.activity_urls);
                    for value in [bp.game_id, bp.sub_channel_id, bp.lang, bp.news_url] {
                        text(id, "Bluepoch setting", value);
                    }
                }
                Install::Bd2(bd2) => {
                    let feed = [bd2.starter_config_url, bd2.game_key, bd2.news_api_url];
                    for value in feed.into_iter().chain([bd2.news_url, bd2.news_locale]) {
                        text(id, "Brown Dust II setting", value);
                    }
                }
                Install::Dna(dna) => {
                    list(id, "dnaCdns", dna.cdns);
                    for value in [dna.package_path, dna.site_url, dna.news_category, dna.news_language] {
                        text(id, "Duet Night Abyss setting", value);
                    }
                }
                Install::Yostar(ys) => {
                    for value in [ys.api_url, ys.game_tag, ys.launcher_version, ys.sign_key, ys.news_url] {
                        text(id, "Yostar setting", value);
                    }
                }
                Install::SilverPalace(sp) => {
                    list(id, "spApiUrls", sp.api_urls);
                    for value in [sp.site_url, sp.app_id, sp.platform] {
                        text(id, "Silver Palace setting", value);
                    }
                }
                Install::Zipped(zip) => {
                    text(id, "zipFeedUrl", zip.feed_url);
                    match zip.maker {
                        ZipMaker::Yongshi { news_api, article_url } => {
                            text(id, "news list", news_api);
                            text(id, "article address", article_url);
                        }
                        ZipMaker::Netmarble { channel } => text(id, "launcher channel", channel),
                    }
                }
                Install::Wwm(wwm) => {
                    text(id, "wwmFeedUrl", wwm.feed_url);
                    text(id, "wwmFilesUrl", wwm.files_url);
                    text(id, "wwmSetupUrl", wwm.setup_url);
                }
            }
            if let Some(NewsSource::Nexon(forum)) = profile.news_source {
                text(id, "nexonForumUrl", forum.forum_url);
                text(id, "nexonForumAlias", forum.forum_alias);
                list(id, "nexonNoticeBoards", forum.notice_boards);
            }
            for choices in [profile.graphics_api, profile.resource_quality].into_iter().flatten() {
                assert!(choices.args_of(choices.default).is_some(), "{id} defaults to a choice it does not offer");
            }
            if let Some(mods) = profile.mods {
                text(id, "mod variant", mods.variant);
            }
            for candidate in profile.launch_candidates {
                list(id, "launch candidate", candidate.parts);
            }
            if let Some(front) = profile.front_end {
                list(id, "front end log", front.ready_log);
                text(id, "front end line", front.ready_line);
                text(id, "front end button", front.button);
            }
        }
    }

    #[test]
    fn the_table_keeps_the_values_the_json_table_had() {
        let wuwa = profile("wuwa");
        assert_eq!(
            endpoint(wuwa, Endpoint::GameConfigUrl).as_deref(),
            Some("https://prod-alicdn-gamestarter.kurogame.com/launcher/game/50004_P7xcUZnEr1AXIGON25E6KjpOgTlVrg6e/G153/official/index.json")
        );
        assert_eq!(wuwa.extra_mirrors, ["https://hw-pcdownload-aliyun.aki-game.net"]);
        assert_eq!(wuwa.graphics_api.map(|api| api.default), Some("dx12"));
        assert_eq!(wuwa.graphics_api.and_then(|api| api.args_of("dx11")), Some(&[][..]));
        assert_eq!(wuwa.resource_quality.and_then(|quality| quality.args_of("uhd")), Some(&["-krqlv=uhd"][..]));
        assert_eq!(resource_quality_default(wuwa), Some("hd"));
        assert_eq!(wuwa.steam_app_id_files, [&["Client", "Binaries", "Win64", "steam_appid.txt"][..]]);
        assert_eq!(
            mod_ini_defaults(wuwa).first(),
            Some(&("Rendering".to_string(), "texture_hash".to_string(), "1".to_string()))
        );
        assert_eq!(mod_ini_defaults(wuwa).len(), 6);
        assert_eq!(mod_loader_mode(wuwa), "inject");
        assert_eq!(wuwa.social_urls.first(), Some(&("discord", "https://discord.gg/wutheringwaves")));
        assert_eq!(client_process_name(wuwa), "Client-Win64-Shipping.exe");
        assert_eq!(frame_rate_setting(wuwa), Some(120));
        assert_eq!(profile("hsr").unity_settings.and_then(|unity| unity.fps), Some("graphicsModel"));
        assert_eq!(max_path_tail(profile("re1999")), 200);
        assert_eq!(max_path_tail(wuwa), DEFAULT_MAX_PATH_TAIL);
        let Install::Bluepoch(bp) = profile("re1999").install else { panic!("Reverse: 1999 is a Bluepoch game") };
        assert_eq!((bp.channel_id, bp.sub_channel_id, bp.os_type, bp.env_type, bp.lang), (200, "6001", 2, 4, "en"));
        let Install::Netease(nte) = profile("nte").install else { panic!("NTE is a NetEase game") };
        assert_eq!((nte.branch, nte.app_id, nte.launcher_urls.len()), ("publish_PC", "3000001", 2));
        let Install::Hypergryph(hg) = profile("endfield").install else { panic!("Endfield is a Gryphline game") };
        assert_eq!((hg.channel, hg.sub_channel, hg.seq, hg.language), ("6", "6", "3", "en-us"));
        assert_eq!(launch_parent(profile("endfield")), Some("Games.exe"));
        assert_eq!(profile("genshin").shaders.and_then(|shaders| shaders.log), Some("output_log.txt"));
        assert!(profile("genshin").fps_unlock && profile("genshin-cn").steam_app_id.is_none());
        assert_eq!(profile("gf1").news_source, Some(NewsSource::Steam));
        assert_eq!(exit_companions(profile("re1999")), ["ZFGameBrowser.exe", "UnityCrashHandler64.exe"]);
        let Some(NewsSource::Nexon(forum)) = profile("bluearchive").news_source else { panic!("a Nexon forum") };
        assert_eq!((forum.notice_boards, forum.news_boards), (&["3028", "3219"][..], &["3217", "3218"][..]));
        let markers = install_root_markers(profile("silverpalace")).unwrap_or_default();
        let marker = markers.first().and_then(|parts| parts.last()).copied();
        assert_eq!(marker, Some("SilverPalaceClient-Win64-Shipping.exe"));
        assert_eq!(install_root_markers(wuwa), None);
    }

    #[test]
    fn a_game_taken_over_from_steam_can_be_marked_and_only_its_steam_edition_uses_the_steam_channel() {
        for id in GAME_IDS {
            let profile = profile(id);
            let marked = profile.steam_app_id.is_some() && !profile.steam_app_id_files.is_empty() && profile.managed;
            assert!(!profile.steam_takeover || marked, "{id}");
            assert!(!profile.steam_start || profile.steam_takeover, "{id}");
        }
        let wuwa = profile("wuwa");
        let steam = endpoint(wuwa, Endpoint::SteamGameConfigUrl).unwrap();
        assert!(steam.contains("/50019_") && steam.ends_with("/steam/index.json"));
        assert_eq!(endpoint(profile("pgr"), Endpoint::SteamGameConfigUrl), None);
    }

    // ------------ Game Regions Tests ------------

    #[test]
    fn every_regional_entry_is_a_known_game_built_from_its_base() {
        for id in REGIONAL_IDS {
            assert!(GAME_IDS.contains(&id), "{id}");
            let regional = profile(id);
            let base = regional.base_game.expect("a regional entry names its base game");
            assert!(!REGIONAL_IDS.contains(&base), "{id}");
            assert_eq!(profile_id(regional), id);
            assert_eq!(base_id(regional), base);
            assert_eq!(regional.wallpaper_slug, profile(base).wallpaper_slug, "{id} shares its base's art");
            if id != "arknights-cn" {
                let publisher = InstallMode::of(profile(base));
                assert_eq!(InstallMode::of(regional), publisher, "{id} keeps its base's publisher");
            }
            assert!(!regional.region.is_empty(), "{id}");
            assert!(regional.steam_app_id.is_none(), "{id} has no Steam copy");
            assert_ne!(regional.display_name, profile(base).display_name, "{id} installs to its own folder");
        }
        assert_eq!(base_id(profile("genshin")), "genshin");
        assert_eq!(profile("genshin").region, "");
        assert_eq!(executable_name(profile("genshin-cn")), "YuanShen.exe");
        assert_eq!(profile("hi3-sea").mods, profile("hi3").mods);
    }

    #[test]
    fn a_region_is_offered_only_once_its_endpoints_are_known() {
        for id in REGIONAL_IDS {
            assert!(region_ready(profile(id)), "{id} is built in");
        }
        let unfilled = GameProfile {
            region_needs: &[Endpoint::HoyoBiz],
            install: Install::Sophon(HoyoPlay { biz: "", ..HoyoPlay::GLOBAL }),
            ..GameProfile::BLANK
        };
        assert!(!region_ready(&unfilled));
        assert!(region_ready(profile("genshin")), "a main entry needs nothing");
        assert!(ready_regions().iter().all(|id| REGIONAL_IDS.contains(id)));
    }

    #[test]
    fn the_built_in_regions_carry_their_own_launcher_game_and_settings_key() {
        let china = hoyoplay("hsr-cn");
        assert_eq!(china.launcher_id, Some("jGHBHlcOq1"));
        assert_eq!(china.biz, "hkrpg_cn");
        assert_eq!(china.game_id, "64kMb5iAWu");
        assert!(china.build_url.is_some_and(|url| url.starts_with("https://downloader-api.mihoyo.com/")));
        let settings = profile("hsr-cn").unity_settings.expect("a settings key");
        assert_eq!(settings.registry, "Software\\miHoYo\\崩坏：星穹铁道");
        assert_eq!(settings.fps, Some("graphicsModel"), "the base game's frame-rate setting is kept");
        assert_eq!(executable_name(profile("genshin-cn")), "YuanShen.exe");
        let japan = hoyoplay("hi3-jp");
        assert_eq!(japan.biz, "bh3_global");
        assert_eq!(japan.game_id, "g0mMIvshDb");
        assert!(japan.launcher_id.is_none(), "HI3's regions use the global launcher");
        assert_eq!(profile("hi3-tw").unity_settings.map(|unity| unity.registry), Some("Software\\miHoYo\\崩壊3rd"));
        let planet = hoyoplay("petitplanet-cn");
        assert_eq!((planet.biz, planet.game_id), ("hyg_cn", "ERYDdvf0w8"));
        assert_eq!(planet.launcher_id, Some("jGHBHlcOq1"));
        let registry = |id| profile(id).unity_settings.map(|unity| unity.registry);
        assert_eq!(registry("petitplanet-cn"), Some("Software\\miHoYo\\星布谷地"));
        assert_eq!(hoyoplay("petitplanet").biz, "hyg_global");
        assert_eq!(registry("petitplanet"), Some("Software\\miHoYo\\PetitPlanet"));
    }

    #[test]
    fn the_other_publishers_regions_carry_their_own_feeds() {
        let china = endpoint(profile("wuwa-cn"), Endpoint::GameConfigUrl).unwrap();
        assert!(china.contains("/10003_oLNgHF1CESo51DGHN2odtp40e3oI1HfZ/"));
        assert!(profile("wuwa-cn").extra_mirrors.is_empty(), "the China index lists its own CDNs");
        let nte = profile("nte-cn");
        let Install::Netease(feed) = nte.install else { panic!("NTE China is a NetEase game") };
        assert_eq!((feed.app_id, executable_name(nte)), ("1289", "HTGame.exe"));
        assert!(feed.launcher_urls.is_empty() && nte.front_end.is_none());
        let arknights = profile("arknights-cn");
        assert_eq!(InstallMode::of(arknights), InstallMode::Hypergryph);
        assert_eq!(endpoint(arknights, Endpoint::HgAppCode).as_deref(), Some("GzD1CpaWgmSq1wew"));
        assert_eq!(endpoint(arknights, Endpoint::YsApiUrl), None, "the China build does not use Yostar's API");
        assert_eq!(executable_name(arknights), "Arknights.exe");
        assert_eq!(launch_parent(profile("endfield-cn")), Some("Games.exe"));
        let korea = endpoint(profile("arknights-kr"), Endpoint::YsApiUrl);
        assert_eq!(korea.as_deref(), Some("https://api-launcher-kr.yo-star.com"));
        let yostar = |id| match profile(id).install {
            Install::Yostar(api) => (api.api_url, api.game_tag, api.news_api.is_empty()),
            other => panic!("{id} is not a Yostar game: {other:?}"),
        };
        assert_eq!(yostar("arknights-jp"), ("https://api-launcher-jp.yo-star.com", "Arknights_JP", false));
        assert_eq!(yostar("stellasora"), ("https://api-launcher-en.yo-star.com", "StellaSora_EN", true));
        assert_eq!(yostar("stellasora-jp"), ("https://api-launcher-jp.yo-star.com", "StellaSora_JP", true));
        assert_eq!(yostar("stellasora-kr"), ("https://api-launcher-kr.yo-star.com", "StellaSora_KR", true));
        let Install::Bluepoch(bp) = profile("re1999-kr").install else { panic!("Reverse: 1999 is a Bluepoch game") };
        assert_eq!(bp.channel_id, 202);
        assert!(profile("re1999-kr").extra_mirrors.is_empty());
        assert_eq!(profile("re1999-jp").extra_mirrors, profile("re1999").extra_mirrors);
        assert!(profile("gf2-haoplay").steam_app_id.is_none());
    }

    #[test]
    fn a_haoplay_entry_downloads_from_the_server_it_was_set_to() {
        let haoplay = profile("gf2-haoplay");
        assert_eq!(super::server_regions(haoplay), ["asia", "jp", "kr"]);
        let url = |profile| endpoint(profile, Endpoint::Gf2ConfigUrl).unwrap();
        assert_eq!(url(haoplay), "https://gf2-launcher-asia.haoplay.com/flexible_config?version=1.0.2");
        super::set_server_region("gf2-haoplay", "kr");
        assert_eq!(url(haoplay), "https://gf2-launcher-kr.haoplay.com/flexible_config?version=1.0.2");
        super::set_server_region("gf2-haoplay", "us");
        assert!(url(haoplay).contains("-asia."), "a server it does not offer falls back to the default");
        assert_eq!(super::server_region(profile("gf2")), "");
    }

    #[test]
    fn a_signed_value_is_used_only_on_its_publishers_hosts_and_a_refused_one_falls_back() {
        let wuwa = profile("wuwa");
        let moved = json!("https://other-gamestarter.kurogame.com/launcher/index.json");
        let taken = super::signed_text(wuwa, "gameConfigUrl", Some(&moved));
        assert_eq!(taken.as_deref(), moved.as_str());
        assert_eq!(super::signed_text(wuwa, "gameConfigUrl", Some(&json!("https://evil.example/index.json"))), None);
        assert_eq!(super::signed_text(wuwa, "gameConfigUrl", None), None);
        assert!(endpoint(wuwa, Endpoint::GameConfigUrl).unwrap().contains("prod-alicdn-gamestarter.kurogame.com"));

        let haoplay = profile("gf2-haoplay");
        let filled = super::signed_text(haoplay, "gf2ConfigUrl", Some(&json!("https://gf2-{region}.haoplay.com/c")));
        assert!(filled.is_some_and(|url| !url.contains("{region}")));
        let dna = profile("dna");
        let mixed = json!(["https://pan02-cdn.dna-panstudio.com", "https://cdn.evil.example"]);
        assert_eq!(super::signed_list(dna, "dnaCdns", Some(&mixed)), None);
        let list = super::signed_list(dna, "dnaCdns", Some(&json!(["https://pan02-cdn.dna-panstudio.com"])));
        assert_eq!(list, Some(vec!["https://pan02-cdn.dna-panstudio.com".to_string()]));
        assert_eq!(endpoint_list(dna, EndpointList::DnaCdns).len(), 4);
    }

    #[test]
    fn a_regional_entry_is_listed_only_once_it_is_in_the_library() {
        assert!(listed("genshin", &Value::Null));
        assert!(!listed("genshin-cn", &json!(["genshin"])));
        assert!(listed("genshin-cn", &json!(["genshin", "genshin-cn"])));
    }
}

#[cfg(test)]
mod game_profiles_tests {
    use std::path::{Path, PathBuf};

    use super::{fits_path_budget, is_volume_root, max_path_tail, WHOLE_DRIVE, WINDOWS_MAX_PATH, *};

    // ------------ Game Profiles Tests ------------
    // Every profile's install mode, shaders entry and launcher, the default install folders offered and adopted, the
    // games folder the installer spares, and the Windows path length budget.

    #[test]
    fn silver_palace_mods_are_disabled_but_their_definition_can_be_reactivated() {
        let disabled = profile("silverpalace");
        assert_eq!(mod_config(disabled), None);
        assert_eq!((mod_kind(disabled), mod_variant(disabled), mod_gamebanana_id(disabled)), (None, None, None));
        assert!(!mod_staging_only(disabled));
        let mods = disabled.mods.map(|mods| ModDefinition { disabled: false, ..mods });
        let restored = GameProfile { mods, ..*disabled };
        let sp = &restored;
        assert!(mod_staging_only(sp));
        assert_eq!(mod_kind(sp), Some(ModKind::Pak));
        assert_eq!(mod_pak_dir(sp), Some(&["SilverPalace", "Content", "Paks", "~mods"][..]));
        assert_eq!(
            (mod_variant(sp), mod_gamebanana_id(sp), mod_is_experimental(sp)),
            (Some("sppak"), Some(24145), true)
        );
    }

    #[test]
    fn games_with_a_rabbitfx_of_their_own_name_its_page() {
        let page = |id: &str| mod_rabbitfx_page(profile(id));
        assert_eq!((page("endfield"), page("hsr")), (Some(651557), Some(608041)));
        assert_eq!((page("wuwa"), page("zzz")), (Some(527815), Some(531649)));
        assert_eq!((page("genshin"), page("hi3")), (None, None));
    }

    #[test]
    fn nte_mods_are_suspended_in_both_regions_with_the_mirror_available_for_cleanup() {
        for id in ["nte", "nte-cn"] {
            let disabled = profile(id);
            assert_eq!(mod_config(disabled), None);
            assert_eq!((mod_kind(disabled), mod_variant(disabled), mod_gamebanana_id(disabled)), (None, None, None));
            let expected = ["Client", "WindowsNoEditor", "HT", "Content", "Paks", "~mods"];
            assert_eq!(mod_pak_dir(disabled), Some(&expected[..]));
        }
        let suspended = profile("nte");
        let mods = suspended.mods.map(|mods| ModDefinition { disabled: false, ..mods });
        let restored = GameProfile { mods, ..*suspended };
        let nte = &restored;
        assert!(!mod_staging_only(nte));
        assert_eq!(mod_kind(nte), Some(ModKind::Pak));
        assert_eq!(mod_pak_dir(nte), Some(&["Client", "WindowsNoEditor", "HT", "Content", "Paks", "~mods"][..]));
        assert_eq!(
            (mod_variant(nte), mod_gamebanana_id(nte), mod_is_experimental(nte)),
            (Some("ntepak"), Some(23012), true)
        );
    }

    #[test]
    fn nte_china_inherits_the_suspended_mod_definition() {
        assert_eq!(mod_definition(profile("nte-cn")), mod_definition(profile("nte")));
    }

    #[test]
    fn the_xxmi_games_stay_xxmi() {
        assert_eq!(mod_kind(profile("wuwa")), Some(ModKind::Xxmi));
        assert_eq!(mod_pak_dir(profile("wuwa")), None);
        assert_eq!(mod_kind(profile("bd2")), None);
    }

    #[test]
    fn nte_is_found_from_its_folder_an_editions_folder_or_a_folder_above() {
        for home in ["", "fhd/", "hd/"] {
            let dir = crate::backend::system::fs_util::TempDir::new("nte-root");
            let exe = NTE_GAME_EXE.join("/");
            dir.write(&format!("NTE/{home}{exe}"), b"x");
            dir.write("NTE/NTEGlobal/NTEGlobalGame.exe", b"x");
            let root = resolve(&dir.path().join("NTE"));
            for picked in ["NTE".to_string(), format!("NTE/{home}Client"), String::new()] {
                let picked = dir.path().join(&picked);
                let found = validate_game_path_for_profile(&picked.to_string_lossy(), profile("nte"));
                assert!(found.is_valid, "{home:?} from {picked:?}");
                let resolved = found.resolved_path.map(PathBuf::from).unwrap_or_else(|| resolve(&picked));
                assert_eq!(resolved, root, "{home:?} from {picked:?}");
            }
        }
    }

    #[test]
    fn a_pak_dir_that_climbs_out_is_refused() {
        let paks = |pak_dir| GameProfile {
            mods: Some(ModDefinition { kind: ModKind::Pak, variant: "x", pak_dir, ..ModDefinition::BLANK }),
            ..GameProfile::BLANK
        };
        let (climbs, slashed, empty) = (paks(&["..", "x"]), paks(&["a/b"]), paks(&[]));
        assert_eq!((mod_pak_dir(&climbs), mod_pak_dir(&slashed), mod_pak_dir(&empty)), (None, None, None));
    }

    #[test]
    fn every_profile_keeps_the_install_mode_it_had() {
        let named = |id| InstallMode::of(profile(id)).name();
        let expected = [
            ("wuwa", None),
            ("gf1", None),
            ("zzz", Some("sophon")),
            ("hi3-jp", Some("sophon")),
            ("nte", Some("netease")),
            ("endfield", Some("hypergryph")),
            ("arknights-cn", Some("hypergryph")),
            ("gf2-haoplay", Some("gf2")),
            ("re1999", Some("bluepoch")),
            ("bd2", Some("bd2")),
            ("dna", Some("dna")),
            ("arknights", Some("yostar")),
            ("silverpalace", Some("silverpalace")),
            ("stellasora-kr", Some("yostar")),
            ("aethergazer", Some("zipped")),
            ("grandcross", Some("zipped")),
            ("wwm", Some("wwm")),
        ];
        for (id, mode) in expected {
            assert_eq!(named(id), mode, "{id}");
        }
        assert_eq!(InstallMode::of(&GameProfile::BLANK), InstallMode::Default);
    }

    #[test]
    fn every_shaders_entry_names_a_known_engine_and_one_source_for_its_graphics_api() {
        let mut games = 0;
        for id in GAME_IDS {
            let profile = profile(id);
            let Some(shaders) = shader_profile(profile) else {
                continue;
            };
            games += 1;
            let log_is_a_file_name = |name: &str| !name.is_empty() && !name.contains(['/', '\\']);
            assert!(shaders.log.is_none_or(log_is_a_file_name), "{id}'s shaders log is a file name");
            assert!(
                !(shaders.api.is_some() && profile.graphics_api.is_some()),
                "{id} sets both shaders.api and graphicsApiArgs, so shaders.api is never read"
            );
            assert!(
                shaders.api.is_some_and(|api| matches!(api, "dx11" | "dx12" | "vulkan"))
                    || profile.graphics_api.is_some(),
                "{id} names no graphics API, so it would be taken for DirectX 11"
            );
            assert_ne!(shaders.cache_bytes_per_item, Some(0), "{id}'s cacheBytesPerItem is a whole number of bytes");
        }
        assert_eq!(shader_game_ids().count(), games);
        let wuwa = shader_profile(profile("wuwa")).and_then(|shaders| shaders.cache_bytes_per_item);
        assert!(
            wuwa.is_some_and(|bytes| (40_000..50_000).contains(&bytes)),
            "WuWa's raster pipelines measured on NVIDIA"
        );
        let recordable = |id| shader_profile(profile(id)).is_some_and(|shaders| shaders.recorder);
        assert!(recordable("wuwa") && recordable("gf2") && recordable("petitplanet"), "opt-in, as its siblings");
        for id in ["nte", "nte-cn", "silverpalace"] {
            assert!(shader_profile(profile(id)).is_none(), "{id} has no shader support");
            assert!(!shader_game_ids().any(|listed| listed == id), "{id} never shows in the shader section");
        }
        assert!(shader_profile(&GameProfile::BLANK).is_none());
    }

    #[test]
    fn only_the_nte_launcher_is_driven_out_of_sight() {
        let nte = profile("nte");
        let driven = front_end(nte, std::path::Path::new(r"D:\Games\NTE\NTEGlobal\ntegloBALgame.EXE"))
            .expect("NTE's launcher is driven");
        assert_eq!(driven.ready_log.last().copied(), Some("NTEGlobalGame.log"));
        assert!(!driven.ready_line.is_empty() && !driven.button.is_empty());
        assert!(front_end(
            nte,
            std::path::Path::new(r"D:\Games\NTE\Client\WindowsNoEditor\HT\Binaries\Win64\HTGame.exe")
        )
        .is_none());
        assert!(front_end(profile("wuwa"), std::path::Path::new(r"D:\Games\NTEGlobalGame.exe")).is_none());
    }

    fn dir_for<'a>(dirs: &'a [(&'static str, PathBuf)], kind: &str) -> Option<&'a std::path::Path> {
        dirs.iter().find(|(k, _)| *k == kind).map(|(_, dir)| dir.as_path())
    }

    #[test]
    fn a_game_folder_is_offered_next_to_the_launcher_and_under_the_profile() {
        let dirs = default_install_dirs(profile("wuwa"));

        assert_eq!(dirs.len(), 3, "tests do not run from a protected root");
        assert!(dir_for(&dirs, "launcher")
            .expect("a launcher folder")
            .ends_with(Path::new("games").join("Wuthering Waves")));
        assert!(dir_for(&dirs, "user-home")
            .expect("a profile folder")
            .ends_with(Path::new("Peebify Games").join("Wuthering Waves")));
        assert!(dir_for(&dirs, "system-drive")
            .expect("a drive-root folder")
            .ends_with(Path::new("Peebify Games").join("Wuthering Waves")));
    }

    #[test]
    fn games_go_beside_a_launcher_folder_only_administrators_can_change() {
        let launcher = Path::new(r"D:\Peebify Launcher");
        assert_eq!(launcher_games_root(launcher, false), launcher.join("games"));
        assert_eq!(launcher_games_root(launcher, true), Path::new(r"D:\Peebify Games"));
    }

    #[test]
    fn only_the_windows_folder_is_refused_for_games_and_mods() {
        let windows = PathBuf::from(std::env::var("SystemRoot").expect("Windows names its folder"));
        assert!(is_windows_folder(&windows));
        assert!(is_windows_folder(&windows.join("System32").join("Games")));
        let program_files = PathBuf::from(std::env::var("ProgramFiles").expect("Windows names Program Files"));
        assert!(!is_windows_folder(&program_files.join("HoYoPlay").join("games")));
        assert!(!is_windows_folder(&PathBuf::from(format!("{}Games", windows.display()))));
    }

    #[test]
    fn a_name_windows_cannot_use_is_stripped_the_same_way_on_both_sides() {
        let dirs = default_install_dirs(profile("gf2"));

        let launcher = dir_for(&dirs, "launcher").expect("a launcher folder");
        assert!(
            launcher.ends_with(Path::new("games").join("Girls' Frontline 2 Exilium")),
            "unexpected folder: {}",
            launcher.display()
        );
    }

    #[test]
    fn a_game_that_needs_room_is_not_offered_the_deepest_folder_first() {
        let profile = profile("re1999");
        let dirs = default_install_dirs(profile);

        let launcher = dir_for(&dirs, "launcher").expect("a launcher folder");
        if !fits_path_budget(launcher, profile) {
            assert_ne!(dirs[0].0, "launcher", "offered a folder the game cannot write from: {}", launcher.display());
        }
        assert!(
            fits_path_budget(dirs[0].1.as_path(), profile),
            "the first choice has no room for the game's own paths: {}",
            dirs[0].1.display()
        );
        assert!(
            dirs.iter().any(|(kind, _)| *kind == "launcher"),
            "detection can no longer find installs next to the launcher"
        );
    }

    #[test]
    fn nothing_is_adopted_from_a_folder_that_holds_no_game() {
        let empty = std::env::temp_dir().join(format!(
            "peebify-detect-test-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir_all(&empty).unwrap();

        let validation = validate_game_path_for_profile(&empty.to_string_lossy(), profile("wuwa"));

        let _ = std::fs::remove_dir_all(&empty);
        assert!(!validation.is_valid);
    }

    #[test]
    fn only_a_fresh_install_that_never_finished_blocks_adoption() {
        let tmp = crate::backend::system::fs_util::TempDir::new("marker");
        let dir = tmp.path().to_path_buf();
        let nested = dir.join("Game");
        std::fs::create_dir_all(&nested).unwrap();

        assert!(!is_unfinished_fresh_install(&dir, &nested));

        std::fs::write(dir.join(".peebify-install"), r#"{"ownedDir": false}"#).unwrap();
        assert!(!is_unfinished_fresh_install(&dir, &nested));

        std::fs::write(dir.join(".peebify-install"), r#"{"ownedDir": true}"#).unwrap();
        assert!(is_unfinished_fresh_install(&dir, &nested));

        std::fs::remove_file(dir.join(".peebify-install")).unwrap();
        std::fs::write(nested.join(".peebify-install"), r#"{"ownedDir": true}"#).unwrap();
        assert!(is_unfinished_fresh_install(&dir, &nested));
    }

    #[test]
    fn the_games_folder_matches_the_one_the_installer_spares() {
        let installer = include_str!("../../../../installer/src/consts.rs");
        let declared = format!("pub const GAMES_DIR_NAME: &str = \"{GAMES_DIR_NAME}\";");
        assert!(installer.contains(&declared));
    }

    // ------------ Path Budget ------------
    // The Windows path length budget against the path a game failed on, trailing separators and characters outside
    // the BMP, and finding a game below or above the picked folder.

    const RE1999_WORST_TAIL: &str = concat!(
        r"reverse1999_Data\StreamingAssets\PersistentRoot\_tmp1\60001\Windows\",
        r"b506cfbcc5e4cd49f865962da80b7300\",
        "hotupdate_847690_49bb686f5d6b59c49f47158e0c30c633_",
        "7256a44a1d7e5767113affb11ad09e8d.zip",
    );

    #[test]
    fn the_budget_covers_the_path_the_game_actually_failed_on() {
        let profile = profile("re1999");
        let needed = RE1999_WORST_TAIL.len() + 1;
        assert!(
            needed <= max_path_tail(profile),
            "{} needs {needed} characters below its folder, but the budget is {}",
            display_name(profile),
            max_path_tail(profile),
        );
    }

    #[test]
    fn the_folder_that_broke_the_game_is_refused() {
        let profile = profile("re1999");
        let too_deep = Path::new(r"C:\Users\Alice\AppData\Local\Programs\Peebify Launcher\games\Reverse 1999");

        assert!(!fits_path_budget(too_deep, profile));
        let message = path_budget_error(too_deep, profile).expect("a reason");
        assert!(message.contains("Reverse: 1999"), "unhelpful: {message}");

        let full = too_deep.join(RE1999_WORST_TAIL);
        assert!(full.to_string_lossy().chars().count() > WINDOWS_MAX_PATH);
    }

    #[test]
    fn a_short_folder_is_accepted_and_has_no_complaint() {
        let profile = profile("re1999");
        let fine = Path::new(r"C:\Users\Alice\Peebify Games\Reverse 1999");

        assert!(fits_path_budget(fine, profile));
        assert!(path_budget_error(fine, profile).is_none());
        assert!(fine.join(RE1999_WORST_TAIL).to_string_lossy().chars().count() <= WINDOWS_MAX_PATH);
    }

    #[test]
    fn a_trailing_separator_does_not_change_the_verdict() {
        let profile = profile("re1999");
        let limit = max_install_root_len(profile);
        let exact = "a".repeat(limit);

        assert!(fits_path_budget(Path::new(&exact), profile));
        assert!(fits_path_budget(Path::new(&format!("{exact}\\")), profile));
        assert!(!fits_path_budget(Path::new(&format!("{exact}a")), profile));
    }

    #[test]
    fn characters_outside_the_bmp_count_as_two_path_units() {
        let profile = profile("re1999");
        let limit = max_install_root_len(profile);
        let ascii = "a".repeat(limit - 1);
        let with_emoji = format!("{ascii}\u{1F600}");

        assert_eq!(root_len(Path::new(&with_emoji)), limit + 1);
        assert!(!fits_path_budget(Path::new(&with_emoji), profile));
        assert!(path_budget_error(Path::new(&with_emoji), profile).is_some());
        assert!(fits_path_budget(Path::new(&format!("{ascii}\u{e9}")), profile));
    }

    #[cfg(windows)]
    #[test]
    fn a_drive_root_is_not_searched_below() {
        assert!(is_volume_root(Path::new(r"C:\")));
        assert!(is_volume_root(Path::new(r"D:\")));
        assert!(is_volume_root(Path::new(r"\\server\share\")));
        assert!(!is_volume_root(Path::new(r"C:\Games")));
        assert!(!is_volume_root(Path::new(r"D:\Games\Wuthering Waves")));

        assert_eq!(find_game_install_root(Path::new(r"C:\"), "no-such-game.exe", 4), None);
        let validation = validate_game_path_for_profile(r"C:\", profile("re1999"));
        assert!(!validation.is_valid);
        assert_eq!(validation.error.as_deref(), Some(WHOLE_DRIVE));
    }

    #[test]
    fn a_game_below_the_picked_folder_is_still_found() {
        let root = std::env::temp_dir().join(format!("peebify-locate-{}", uuid::Uuid::new_v4()));
        let game = root.join("Games").join("Game");
        std::fs::create_dir_all(&game).unwrap();
        std::fs::write(game.join("game.exe"), b"x").unwrap();

        let found = find_game_install_root(&root, "game.exe", 4);
        let direct = find_game_install_root(&game, "game.exe", 4);
        let too_shallow = find_game_install_root(&root, "game.exe", 1);
        let _ = std::fs::remove_dir_all(&root);

        assert_eq!(found, Some(game.clone()));
        assert_eq!(direct, Some(game));
        assert_eq!(too_shallow, None);
    }
}
