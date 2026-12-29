// ------------ Customization and Library ------------
// Wallpapers, game icons, graphics API, quality and voice packs, the list of games shown in the sidebar, and the
// official wallpapers fetched from the server.

use super::*;

use crate::backend::games::quality;
use crate::backend::library::game_profiles;
pub(crate) use crate::backend::games::quality::{QualityCheck as QualityCheckReply, ResourceQualities};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MediaType {
    #[default]
    Default,
    Custom,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct MediaSlice {
    pub kind: MediaType,
    pub path: Option<String>,
}

impl MediaSlice {
    // Gives the wallpaper or icon choice the backend saves, a custom one with no path as an empty one.
    pub(in crate::views) fn choice(&self) -> MediaChoice {
        match self.kind {
            MediaType::Custom => MediaChoice::Custom(self.path.clone().unwrap_or_default()),
            MediaType::Default => MediaChoice::Default,
        }
    }
}

// Reads a saved wallpaper or icon choice, treating anything but custom as the default.
pub fn norm_slice(v: &Value) -> MediaSlice {
    let custom = v.get("type").and_then(Value::as_str) == Some("custom");
    MediaSlice {
        kind: if custom { MediaType::Custom } else { MediaType::Default },
        path: v.get("path").and_then(Value::as_str).map(str::to_string),
    }
}

// Returns the graphics API the game uses when the player has not chosen one.
pub fn default_graphics_api(id: GameId) -> GraphicsApi {
    game(id).graphics_api_default
}

pub static RESOURCE_QUALITY_OPTIONS: [Choice<ResourceQuality>; 3] = [
    Choice { value: ResourceQuality::Sd, label_key: "ipc.quality.sd" },
    Choice { value: ResourceQuality::Hd, label_key: "ipc.quality.hd" },
    Choice { value: ResourceQuality::Uhd, label_key: "ipc.quality.uhd" },
];

// Returns the resource qualities a game offers, lowest first.
pub fn quality_options(id: GameId) -> impl Iterator<Item = &'static Choice<ResourceQuality>> {
    let profile = game_profiles::profile(id.as_str());
    RESOURCE_QUALITY_OPTIONS.iter().filter(move |option| game_profiles::offers_quality(profile, option.value.as_str()))
}

// Returns the quality a game downloads until another is chosen, HD for a game without a choice.
pub fn default_quality(id: GameId) -> ResourceQuality {
    let default = game_profiles::resource_quality_default(game_profiles::profile(id.as_str()));
    default.and_then(|word| word.parse().ok()).unwrap_or(ResourceQuality::Hd)
}

// Reads a list of resource quality words, skipping unknown ones.
fn qualities(words: &[String]) -> Vec<ResourceQuality> {
    words.iter().filter_map(|word| word.parse().ok()).collect()
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct QualitySize {
    pub download_bytes: f64,
    pub install_bytes: f64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ResourceQualityInfo {
    pub installed: Vec<ResourceQuality>,
    pub sizes: Option<HashMap<ResourceQuality, QualitySize>>,
    pub steam_quality: Option<ResourceQuality>,
}

// Reads the game's installed qualities, their sizes and the Steam copy's quality, empty on failure.
pub fn resource_quality(raw: Option<&ResourceQualities>) -> ResourceQualityInfo {
    let Some(raw) = raw else {
        return ResourceQualityInfo::default();
    };
    let sizes: HashMap<ResourceQuality, QualitySize> = raw
        .sizes
        .iter()
        .filter_map(|(key, size)| {
            let size = QualitySize { download_bytes: size.download_bytes, install_bytes: size.install_bytes };
            Some((key.parse().ok()?, size))
        })
        .collect();
    ResourceQualityInfo {
        installed: qualities(&raw.installed),
        sizes: (!sizes.is_empty()).then_some(sizes),
        steam_quality: raw.steam_quality.as_deref().and_then(|word| word.parse().ok()),
    }
}

// Reads the game's resource quality facts, with download and install sizes when asked, or none on failure.
pub fn read_resource_quality(
    cx: &mut Cx<'_>,
    id: GameId,
    with_sizes: bool,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<ResourceQualities>) + 'static,
) {
    let task = move |app: App| async move { quality::get_resource_quality(&app, id.as_str(), with_sizes).await };
    ask(cx, "get-resource-quality", task, move |cx, screens, info| {
        if let Err(error) = &info {
            log::warn!("[read] get-resource-quality failed: {error}");
        }
        then(cx, screens, info.ok());
    });
}

// Reads the game's resource quality info, with download and install sizes when asked.
pub fn get_resource_quality(
    cx: &mut Cx<'_>,
    id: GameId,
    with_sizes: bool,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, ResourceQualityInfo) + 'static,
) {
    read_resource_quality(cx, id, with_sizes, move |cx, screens, info| {
        then(cx, screens, resource_quality(info.as_ref()));
    });
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct QualityFiles {
    pub present: f64,
    pub total: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct QualityCheck {
    pub selected: ResourceQuality,
    pub launch_with: ResourceQuality,
    pub on_disk: Vec<ResourceQuality>,
    pub files: HashMap<ResourceQuality, QualityFiles>,
}

// Reads a quality check into the chosen and launch qualities and file counts, or why it could not be read.
pub fn quality_check(reply: Result<QualityCheckReply, String>) -> Result<QualityCheck, String> {
    let reply = reply.map_err(|error| if error.is_empty() { t("common.genericError") } else { error })?;
    let (Ok(selected), Ok(launch_with)) = (reply.selected.parse(), reply.launch_with.parse()) else {
        return Err(t("common.genericError"));
    };
    let files = reply
        .files
        .iter()
        .filter_map(|(key, f)| Some((key.parse().ok()?, QualityFiles { present: f.present, total: f.total })))
        .collect();
    Ok(QualityCheck { selected, launch_with, on_disk: qualities(&reply.on_disk), files })
}

// Checks which resource qualities of the game are on disk and hands the result to the caller.
pub fn check_resource_quality(
    cx: &mut Cx<'_>,
    id: GameId,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Result<QualityCheck, String>) + 'static,
) {
    let task = move |app: App| async move { quality::check_resource_quality(&app, id.as_str()).await };
    ask(cx, "check-resource-quality", task, move |cx, screens, reply| then(cx, screens, quality_check(reply)));
}

vocab!(VoicePackLanguage {
    #[default]
    EnUs = "en-us",
    JaJp = "ja-jp",
    KoKr = "ko-kr",
    ZhCn = "zh-cn",
});

pub const DEFAULT_VOICE_PACK: VoicePackLanguage = VoicePackLanguage::EnUs;

pub static VOICE_PACK_OPTIONS: [Choice<VoicePackLanguage>; 4] = [
    Choice { value: VoicePackLanguage::EnUs, label_key: "ipc.voicePack.en" },
    Choice { value: VoicePackLanguage::JaJp, label_key: "ipc.voicePack.ja" },
    Choice { value: VoicePackLanguage::KoKr, label_key: "ipc.voicePack.ko" },
    Choice { value: VoicePackLanguage::ZhCn, label_key: "ipc.voicePack.zh" },
];

// Reads the voice pack languages applied to the game, the outer none when the read failed and the inner when unknown.
pub fn read_applied_voice_packs(
    cx: &mut Cx<'_>,
    id: GameId,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<Option<Vec<String>>>) + 'static,
) {
    let task =
        move |app: App| async move { crate::backend::games::sophon::get_applied_voice_packs(&app, id.as_str()).await };
    ask(cx, "get-applied-voice-packs", task, move |cx, screens, languages| {
        if let Err(error) = &languages {
            log::warn!("[read] get-applied-voice-packs failed: {error}");
        }
        then(cx, screens, languages.ok());
    });
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Customization {
    pub wallpaper: HashMap<GameId, MediaSlice>,
    pub game_icons: HashMap<GameId, MediaSlice>,
    pub graphics_api: HashMap<GameId, GraphicsApi>,
    pub resource_quality: HashMap<GameId, ResourceQuality>,
    pub voice_pack: HashMap<GameId, VoicePackLanguage>,
    pub playtime_color: HashMap<GameId, String>,
}

// Lists the config keys of wallpapers, game icons and every game's customization fields.
pub fn customization_keys() -> Vec<String> {
    let mut keys = vec!["wallpaper".to_string(), "gameIcons".to_string()];
    for id in GameId::ALL {
        for field in ["graphicsApi", "resourceQuality", "voicePackLanguage", "playtimeColor"] {
            keys.push(format!("games.{}.{field}", id.as_str()));
        }
    }
    keys
}

// Reads a map of per-game wallpaper or icon choices, skipping unknown game ids.
fn slices(raw: Option<&Value>) -> HashMap<GameId, MediaSlice> {
    let entries = raw.and_then(rec).into_iter().flatten();
    entries.filter_map(|(key, v)| Some((key.parse().ok()?, norm_slice(v)))).collect()
}

// Reads wallpapers, icons, graphics API, quality, voice pack and playtime color from config.
pub fn customization(cfg: &Map<String, Value>) -> Customization {
    let mut out = Customization {
        wallpaper: slices(cfg.get("wallpaper")),
        game_icons: slices(cfg.get("gameIcons")),
        ..Customization::default()
    };
    for id in GameId::ALL {
        let field = |name: &str| cfg.get(&format!("games.{}.{name}", id.as_str())).and_then(Value::as_str);
        if let Some(api) = field("graphicsApi").and_then(|api| api.parse().ok()) {
            out.graphics_api.insert(id, api);
        }
        if let Some(q) = field("resourceQuality").and_then(|q| q.parse().ok()) {
            out.resource_quality.insert(id, q);
        }
        if let Some(color) = field("playtimeColor").filter(|color| is_game_color(Some(color))) {
            out.playtime_color.insert(id, color.trim().to_lowercase());
        }
        if let Some(language) = field("voicePackLanguage").and_then(|language| language.parse().ok()) {
            out.voice_pack.insert(id, language);
        }
    }
    out
}

// Reads the whole customization from config, handing the caller none when the read fails.
pub fn get_customization(
    cx: &mut Cx<'_>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<Customization>) + 'static,
) {
    get_config_values(cx, customization_keys(), move |cx, screens, cfg| {
        then(cx, screens, cfg.map(|cfg| customization(&cfg)));
    });
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct LibraryConfig {
    pub visible: Vec<GameId>,
    pub setup_complete: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum LibraryRead {
    Failed,
    Empty,
    Saved(LibraryConfig),
}

#[derive(Default)]
struct SavedSetup(Option<bool>);

// Reads the saved library into its visible games and setup flag, telling failed from never saved.
pub fn library(saved: Option<&Value>) -> LibraryRead {
    let Some(saved) = saved else {
        return LibraryRead::Failed;
    };
    let library = Some(saved).filter(|library| is_set(library));
    let Some(library) = library else {
        return LibraryRead::Empty;
    };
    let mut visible = Vec::new();
    for id in library.get("visible").and_then(Value::as_array).into_iter().flatten() {
        if let Some(id) = id.as_str().and_then(|id| id.parse::<GameId>().ok()).filter(|id| !visible.contains(id)) {
            visible.push(id);
        }
    }
    let setup_complete = library.get("setupComplete") == Some(&Value::Bool(true));
    LibraryRead::Saved(LibraryConfig { visible, setup_complete })
}

// Reads the saved library and remembers its setup flag so a save can skip writing it again.
pub fn get_library(cx: &mut Cx<'_>, then: impl FnOnce(&mut Cx<'_>, &mut Screens, LibraryRead) + 'static) {
    get_config_value(cx, "library", move |cx, screens, saved| {
        let read = library(saved.as_ref());
        match &read {
            LibraryRead::Saved(saved) => cx.ui.slot::<SavedSetup>().0 = Some(saved.setup_complete),
            LibraryRead::Empty => cx.ui.slot::<SavedSetup>().0 = None,
            LibraryRead::Failed => {}
        }
        then(cx, screens, read);
    });
}

// Saves the visible games and writes the setup flag only when it changed.
pub fn save_library(
    cx: &mut Cx<'_>,
    library: &LibraryConfig,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static,
) {
    let visible: Vec<&str> = library.visible.iter().map(|id| id.as_str()).collect();
    let setup_complete = library.setup_complete;
    set_config_value(cx, "library.visible", json!(visible), move |cx, screens, shown| {
        if cx.ui.slot::<SavedSetup>().0 == Some(setup_complete) {
            return then(cx, screens, shown);
        }
        set_config_value(cx, "library.setupComplete", json!(setup_complete), move |cx, screens, saved| {
            cx.ui.slot::<SavedSetup>().0 = saved.then_some(setup_complete);
            then(cx, screens, shown && saved);
        });
    });
}

// Reads the regional entries named as ready, skipping unknown ids.
pub fn ready_regions(ready: &[&str]) -> Vec<GameId> {
    ready.iter().filter_map(|id| id.parse().ok()).collect()
}

// Reads which regional entries can be chosen now, or nothing when the read fails.
pub fn get_game_regions(cx: &mut Cx<'_>, then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<Vec<GameId>>) + 'static) {
    let work = |_: &App| Ok(ready_regions(&crate::backend::library::game_profiles::ready_regions()));
    ask_blocking(cx, "get-game-regions", work, move |cx, screens, ready| then(cx, screens, ready.ok()));
}

pub(crate) use crate::backend::system::config::MediaChoice;

// Opens the file picker for a wallpaper or an icon and hands the caller the chosen path, or none when cancelled.
fn select_media(
    cx: &mut Cx<'_>,
    label: &'static str,
    section: &'static str,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<String>) + 'static,
) {
    use crate::backend::system::config;
    let task = move |_: App| config::select_media_file(section);
    ask(cx, label, task, move |cx, screens, picked| {
        then(cx, screens, quietly(picked).flatten().filter(|path| !path.is_empty()));
    });
}

// Opens the file picker for a wallpaper and hands the caller the chosen path or none.
pub fn select_wallpaper_file(cx: &mut Cx<'_>, then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<String>) + 'static) {
    select_media(cx, "select-wallpaper-file", "wallpaper", then);
}

// Opens the file picker for a game icon and hands the caller the chosen path or none.
pub fn select_game_icon_file(cx: &mut Cx<'_>, then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<String>) + 'static) {
    select_media(cx, "select-game-icon-file", "gameIcons", then);
}

// Saves the game's wallpaper or icon choice and tells the caller whether it was saved, reporting a failure.
fn save_media(
    cx: &mut Cx<'_>,
    channel: &'static str,
    label: &'static str,
    (section, id): (&'static str, GameId),
    slice: &MediaSlice,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static,
) {
    use crate::backend::system::config;
    let (game_id, choice) = (id.as_str().to_string(), slice.choice());
    let task = move |app: App| async move { config::save_media(&app, section, game_id, choice).await };
    act(cx, channel, Some(label), task, move |cx, screens, saved| then(cx, screens, saved.is_ok()));
}

// Saves the game's wallpaper choice and tells the caller whether it was saved.
pub fn save_wallpaper(
    cx: &mut Cx<'_>,
    id: GameId,
    slice: &MediaSlice,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static,
) {
    save_media(cx, "save-wallpaper", "actions.failed.saveWallpaper", ("wallpaper", id), slice, then);
}

// Saves the game's icon choice and tells the caller whether it was saved.
pub fn save_game_icon(
    cx: &mut Cx<'_>,
    id: GameId,
    slice: &MediaSlice,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static,
) {
    save_media(cx, "save-game-icon", "actions.failed.saveGameIcon", ("gameIcons", id), slice, then);
}

pub(crate) use crate::backend::system::wallpaper_cache::GameMedia as RemoteMedia;

// Keeps the server's official wallpapers for known games; a regional entry wears its base's.
pub fn remote_media(media: &HashMap<String, RemoteMedia>) -> HashMap<GameId, RemoteMedia> {
    let entries = media.iter().filter_map(|(key, media)| Some((key.parse().ok()?, media.clone())));
    let mut read: HashMap<GameId, RemoteMedia> = entries.collect();
    for entry in &REGIONS {
        match read.get(&entry.base).cloned() {
            Some(base) => read.insert(entry.id, base),
            None => read.remove(&entry.id),
        };
    }
    read
}

// Reads the official wallpapers fetched from the server, or none when the read fails.
pub fn get_wallpaper_media(
    cx: &mut Cx<'_>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, HashMap<GameId, RemoteMedia>) + 'static,
) {
    use crate::backend::system::wallpaper_cache;
    let work = |app: &App| Ok(wallpaper_cache::get_wallpaper_media(app));
    ask_blocking(cx, "get-wallpaper-media", work, move |cx, screens, media| {
        then(cx, screens, quietly(media).as_ref().map(remote_media).unwrap_or_default());
    });
}

// ------------ Kuro's Games ------------
// Stamina and daily progress, read from Kuro itself. A read only logs its failure; what the player pressed tells it.

pub use crate::backend::library::kuro_notes::{KuroNote, KuroView};

// Tells whether the player is told before a game's stamina is full.
pub fn stamina_alerts(id: GameId) -> bool {
    crate::backend::library::stamina::alerts(id.as_str())
}

// Turns the alert before a game's stamina is full on or off.
pub fn set_stamina_alerts(id: GameId, on: bool) {
    crate::backend::library::stamina::set_alerts(id.as_str(), on);
}

// Returns the key of what a Kuro game calls its stamina, or nothing for any other game.
pub fn kuro_stamina(id: GameId) -> Option<&'static str> {
    crate::backend::library::stamina::of_kuro(id.as_str())
}

// Reads a game's note for a connected server, or only whether there is a sign-in to connect.
pub fn kuro_look(
    cx: &mut Cx<'_>,
    id: GameId,
    server: Option<String>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<KuroView>) + 'static,
) {
    use crate::backend::library::kuro_notes;
    let task = move |_: App| async move { kuro_notes::look(id.as_str(), server.as_deref()).await };
    ask(cx, "kuro-look", task, move |cx, screens, view| then(cx, screens, quietly(view)));
}

// Reads a game's note for the server the player asked for, or nothing when it failed.
pub fn kuro_connect(
    cx: &mut Cx<'_>,
    id: GameId,
    server: String,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<KuroView>) + 'static,
) {
    use crate::backend::library::kuro_notes;
    let task = move |_: App| async move { kuro_notes::look(id.as_str(), Some(&server)).await };
    let label = Some("actions.failed.connectKuro");
    act(cx, "kuro-connect", label, task, move |cx, screens, view| then(cx, screens, view.ok()));
}

// ------------ Wishes And Game Accounts ------------
// A game's pull history and saved sign-ins, both kept on this PC. Failures go to the window that asked.

pub(crate) use crate::backend::library::game_accounts::{Change as AccountChange, GameAccount, GameAccounts};
pub use crate::backend::library::codes::GameCode;
pub use crate::backend::library::wishes::{Next, TopWish, WishCount, WishPlayer};

// Reads every game's codes, giving nothing when the server did not answer.
pub fn game_codes(cx: &mut Cx<'_>, then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<Vec<GameCode>>) + 'static) {
    use crate::backend::library::codes;
    let task = |app: App| async move { codes::codes(&app).await };
    ask(cx, "game-codes", task, move |cx, screens, codes| then(cx, screens, quietly(codes)));
}

// Tells whether a game has a wish history Peebify can read.
pub fn has_wishes(id: GameId) -> bool {
    game_profiles::known_profile(id.as_str()).is_some_and(|profile| profile.wishes.is_some())
}

// Tells whether a game's wishes can be moved in and out as a file, as only HoYoverse's can.
pub fn moves_wishes(id: GameId) -> bool {
    let feed = game_profiles::known_profile(id.as_str()).and_then(|profile| profile.wishes.as_ref());
    feed.is_some_and(crate::backend::library::wishes::moves)
}

// Returns the highest rank a game's wishes give.
pub fn top_rank(id: GameId) -> u8 {
    let feed = game_profiles::known_profile(id.as_str()).and_then(|profile| profile.wishes.as_ref());
    feed.map_or(5, |feed| feed.top_rank)
}

// Fetches the pictures a game got after this version and tells whether there are new ones.
pub fn wish_pictures(cx: &mut Cx<'_>, id: GameId, then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static) {
    use crate::backend::library::pictures;
    let task = move |app: App| async move { pictures::refresh(&app, id.as_str()).await };
    ask(cx, "wish-pictures", task, move |cx, screens, new| then(cx, screens, quietly(new).unwrap_or_default()));
}

// Tells whether Peebify can save and switch a game's sign-ins.
pub fn has_game_accounts(id: GameId) -> bool {
    game_profiles::known_profile(id.as_str()).is_some_and(|profile| profile.sign_in.is_some())
}

// Reads the players whose wishes are kept for a game.
pub fn wish_players(
    cx: &mut Cx<'_>,
    id: GameId,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Result<Vec<WishPlayer>, String>) + 'static,
) {
    use crate::backend::library::wishes;
    ask_blocking(cx, "wish-players", move |app: &App| wishes::players(app, id.as_str()), then);
}

// Reads new wishes with the game's own link and hands back how many were new.
pub fn wish_read(
    cx: &mut Cx<'_>,
    id: GameId,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Result<usize, String>) + 'static,
) {
    use crate::backend::library::wishes;
    ask(cx, "wish-read", move |app: App| async move { wishes::read(&app, id.as_str()).await }, then);
}

// Adds the wishes of a picked file and hands back how many were new, or nothing when none was picked.
pub fn wish_import(
    cx: &mut Cx<'_>,
    id: GameId,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Result<Option<usize>, String>) + 'static,
) {
    use crate::backend::library::wishes;
    ask(cx, "wish-import", move |app: App| async move { wishes::import(&app, id.as_str()).await }, then);
}

// Saves a player's wishes in the Downloads folder and shows the file there.
pub fn wish_export(
    cx: &mut Cx<'_>,
    id: GameId,
    uid: String,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Result<(), String>) + 'static,
) {
    use crate::backend::library::wishes;
    ask_blocking(cx, "wish-export", move |app: &App| wishes::export(app, id.as_str(), &uid), then);
}

// Does one change to a game's saved sign-ins and hands back how they stand.
pub(crate) fn change_game_accounts(
    cx: &mut Cx<'_>,
    id: GameId,
    change: AccountChange,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Result<GameAccounts, String>) + 'static,
) {
    use crate::backend::library::game_accounts;
    let task = move |app: App| async move { game_accounts::change(&app, id.as_str(), change).await };
    ask(cx, "game-accounts", task, then);
}
