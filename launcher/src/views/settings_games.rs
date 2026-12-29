// ------------ Games And Launcher Tabs ------------
// The Games tab in Settings with its banner, options, game list and storage, and the About tab with its
// update button, settings and credits.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use peebify_ui::event::{Access, Cursor, Event, Focus, Hit, Input, Phase, Role};
use peebify_ui::field::{self, FieldLook};
use peebify_ui::glass::GlassLook;
use peebify_ui::image::{Fit, ImageLook, Source};
use peebify_ui::look::{
    Align, BoxLook, Clip, Content, Corners, Dim, Direction, Display, Edges, Fill, Position, Shadow, Style,
};
use peebify_ui::motion::{self, Timed};
use peebify_ui::path::{PathLook, Shape};
use peebify_ui::runs::{Run, Trim};
use peebify_ui::scene::{NodeId, Property, Scene};
use peebify_ui::spring::Motion;
use peebify_ui::stage::Stage;
use peebify_ui::text::{Font, LineHeight};
use peebify_ui::{focus, scroll, Color, Rect};
use serde_json::{json, Value};

use crate::views::actions::{
    add_to_steam, apply_quality, banner_art, check_quality, confirm_clean_up, fetch_typed, is_active_job,
    job_active_blocker, load_mods_force_dx11, load_quality, load_steam, mods_force_dx11, pick_region, quality_label,
    quality_state, reads, recall_typed, refresh_detail, region_select, remember_answer, set_quality, set_steam,
    warm_banners, warm_banners_at, warm_picture, GameActions, QualityState,
};
use crate::views::app::{Cx, Screens};
use crate::views::assets::{
    self, css_curve, icon_fallback, icon_src_for, key_target, preview_order, shift_for, wallpaper_for, Lifting,
    MediaSrc, Reorder, ALERT_TRIANGLE, APP_WINDOW, BRAND_DISCORD, CALENDAR_CLOCK, CHECK, CIRCLE_DASHED, CPU, DOWNLOAD,
    EASE_OUT_SOFT, EASE_STANDARD, EYE_OFF, FOLDER_INPUT, FOLDER_SEARCH, GAMEPAD_2, GLOBE, GRIP_VERTICAL, HARD_DRIVE,
    HISTORY, HOVER_MS, IMAGES, KEY_HINT, LANGUAGES, LAYERS, LIFT_SCALE, LIST_CHECKS, LOADER_2, PACKAGE, PLUS, POWER,
    REFRESH_CW, ROCKET, ROTATE_CCW, SETTLE_MS, SHIELD_CHECK, SHIFT_MS, SWAP_MS, TERMINAL_SQUARE, TRASH_2, VOLUME_2,
    WRENCH, X, ZAP,
};
use crate::views::data::{
    base_of, game, is_managed, region, supports_quick_repair, GameId, PackKind, Setting, GRAPHICS_APIS,
    PEEBIFY_DISCORD_URL, PEEBIFY_SITE_URL, PRIVACY_GROUP, SCSKILLER_URL, TROUBLESHOOTING_GROUP, UPDATES_GROUP, XXMI_URL,
};
use crate::views::ipc::{
    self, content_packs, default_graphics_api, download_enqueue, get_game_storage, open_external, open_game_folder,
    open_screenshot_folder, set_config_value, set_content_packs, set_custom_launcher, ContentPack, ContentPackList,
    ContentPacks, GameConfig, GameStorage as Storage, GameUpdatePrefs, InstallPathHealth, MediaSlice, RemoteMedia,
    SteamInstall, UpdatePhase, UpdateSchedule, DEFAULT_VOICE_PACK, RESOURCE_QUALITY_OPTIONS, VOICE_PACK_OPTIONS,
};
use crate::views::dialogs::{chosen_tags, pack_name};
use crate::views::layout::{announce_moved, PARK_AFTER};
use crate::views::menus::{Hint, HintProps, Placement, Select, SelectProps};
use crate::views::settings::{absolute, everyone, grouped, ExpanderProps, SettingRow, SettingsExpander};
use crate::views::shaders::{library_mark, set_pulse, ShaderMark};
use crate::views::store::{
    self, move_to, restart_for_update, seen, set_active_game, set_graphics_api, set_preview, set_settings_game,
    set_view, set_voice_pack, show_shaders_game, Changed, LauncherUpdateStore, Stores, View,
};
use crate::views::text::{fmt_bytes, fmt_date_time, now_ms, t, tv, Arg, TimeFormat};
use crate::views::widgets::{
    activated, flow, glyph, ink_to, label, lit, pad, plain_box, plain_text, plant_icon, plate, pressable, ActionButton,
    BoxProps, ButtonProps, CardProps, CrossfadeMedia, CrossfadeProps, GroupBox, GroupLabel, GroupProps, Icon, Ink,
    LabelProps, MediaOut, SegmentProps, SegmentedControl, SettingCard, SettingsGroup, Toggle, ToggleProps,
};
use crate::views::{
    art_mask, black, white, InputLook, Recipe, AMBER_300, EMERALD_300, ON_ACCENT, RADIUS_TILE, RADIUS_UI, RED_300,
    TEXT_INPUT,
};

mod maintenance;
use maintenance::{button, heard, icon, measure_of, named, PATH_MEASURE};
pub use maintenance::{config_of, remember_config, Facts, GameMaintenance, GameRegion};
mod launch_options;
pub use launch_options::{CardRow, Control, LaunchOptions, Picked};
mod upscalers;
use upscalers::GameUpscalers;
mod library_panel;
pub use library_panel::LibraryPanel;
mod storage;
use storage::game_of;
pub use storage::{preload, GameStorage};

// ------------ Games Tab ------------
// The per-game part of Settings, Games: the banner on top, the region, updates, repair, folders and removal,
// the voice packs, then the launch options and the danger zone.

// ------------ Game Banner ------------
// The header of the Games tab: the selected game's icon, name and artwork, changing together when another game is
// picked, and the game's animated wallpaper playing in the art while the tab is seen.

const BANNER_RADIUS: f32 = 11.0;
const FOCUS: (f32, f32) = (0.72, 0.28);

// ------------ Looks And Sources ------------
// The glass card and shade (the About banner wears them too), the still art, the icon and the animation.
// A picture that fails to load is skipped for the next one, and the animation is the video Home would play.

// Returns the banner's rounded glass card, which the About banner wears too.
pub fn banner_look() -> Content {
    Content::Glass(GlassLook { radius: Corners::all(BANNER_RADIUS), ..super::glass(Recipe::BannerArt) })
}

// Returns the shade that darkens the banner toward its bottom edge.
pub fn banner_shade() -> Content {
    let ink = |a: f32| Color { r: 10, g: 12, b: 16, a };
    let stops = vec![(0.0, ink(0.0)), (0.35, ink(0.0)), (1.0, ink(0.72))];
    Content::Box(BoxLook { fill: Fill::Linear { angle: 180.0, stops }, ..BoxLook::default() })
}

// Returns the still art, skipping videos and failed pictures and falling back to the built-in wallpaper.
pub fn art_src(id: GameId, slice: Option<&MediaSlice>, remote: Option<&RemoteMedia>, failed: &[MediaSrc]) -> MediaSrc {
    let candidates = [wallpaper_for(id, slice, remote, false), wallpaper_for(id, None, remote, false)];
    let usable = candidates.into_iter().filter(|src| !matches!(src, MediaSrc::Video(_)));
    if let Some(found) = usable.into_iter().find(|src| !failed.contains(src)) {
        return found;
    }
    let shown = game(id);
    match assets::source(shown.wallpaper_static) {
        Some(still) => MediaSrc::Image(still),
        None => MediaSrc::Gradient { wash: shown.wallpaper_fallback.wash(), glow: shown.wallpaper_fallback.glow() },
    }
}

// Returns the custom icon unless it failed, else the game's built-in icon or a gradient.
pub fn icon_src(id: GameId, custom: Option<MediaSrc>, failed: &[MediaSrc]) -> MediaSrc {
    let fallback = || {
        let shown = game(id);
        icon_fallback(id).map_or_else(
            || MediaSrc::Gradient { wash: shown.wallpaper_fallback.wash(), glow: shown.wallpaper_fallback.glow() },
            MediaSrc::Image,
        )
    };
    custom.filter(|src| !failed.contains(src)).unwrap_or_else(fallback)
}

// Returns the wallpaper's video while animated wallpapers are on and it has not failed, else nothing.
pub fn motion_src(
    id: GameId,
    slice: Option<&MediaSlice>,
    remote: Option<&RemoteMedia>,
    animated: bool,
    failed: &[MediaSrc],
) -> Option<MediaSrc> {
    let found = wallpaper_for(id, slice, remote, animated);
    (animated && matches!(found, MediaSrc::Video(_)) && !failed.contains(&found)).then_some(found)
}

// Tells whether animated wallpapers are on and motion is not reduced.
pub fn animated(stores: &Stores) -> bool {
    stores.settings.value("animatedWallpaper") != "false" && !motion::reduced()
}

// Returns the game's still art, icon and animation, skipping anything that failed.
pub fn game_sources(stores: &Stores, id: GameId, failed: &[MediaSrc]) -> (MediaSrc, MediaSrc, Option<MediaSrc>) {
    let (slice, remote) = (stores.customization.wallpaper.get(&id), stores.remote.media.get(&id));
    let art = art_src(id, slice, remote, failed);
    let custom = icon_src_for(id, &stores.customization.game_icons).map(MediaSrc::Image);
    (art, icon_src(id, custom, failed), motion_src(id, slice, remote, animated(stores), failed))
}

// Returns the still art and icon for the game picked in Settings.
pub fn sources(cx: &mut Cx, failed: &[MediaSrc]) -> (MediaSrc, MediaSrc) {
    let (art, icon, _) = game_sources(cx.stores, cx.stores.session.settings_game, failed);
    (art, icon)
}

// ------------ Playing ------------
// The animation plays as Home's wallpaper does, only on Settings while the window is seen and not suspended.
// After a minute suspended, or at once when a game runs, it parks on its still and releases its player.

// Tells whether the animation may play, on Settings while the window is seen and not suspended.
pub fn plays(stores: &Stores, suspended: bool) -> bool {
    let ui = &stores.ui;
    !suspended && ui.active_view == View::Settings && seen(ui, ui.focused)
}

#[derive(Debug, Default)]
struct Rest {
    suspended: bool,
    parked: bool,
    park: Option<u32>,
}

impl Rest {
    // Starts the park timer when the window is suspended and parks at once when a game runs meanwhile.
    fn follow(&mut self, cx: &mut Cx) {
        let suspended = cx.stores.ui.power_save;
        if suspended != self.suspended {
            self.suspended = suspended;
            self.parked = false;
            self.park = suspended.then(|| cx.timer(PARK_AFTER));
        }
        if suspended && !cx.stores.games.running.is_empty() {
            (self.park, self.parked) = (None, true);
        }
    }

    // Tells whether the timer is the park timer, parking the animation if the window is still suspended.
    fn fired(&mut self, timer: u32) -> bool {
        if self.park != Some(timer) {
            return false;
        }
        (self.park, self.parked) = (None, self.suspended);
        true
    }
}

// ------------ The Banner ------------
// The banner can fade straight to a cached first frame while the video starts.
// A newer pick drops what an older one had not shown yet.

pub struct GameBanner {
    pub node: NodeId,
    art_box: NodeId,
    art: CrossfadeMedia,
    icon: CrossfadeMedia,
    name: NodeId,
    line: NodeId,
    failed: Vec<MediaSrc>,
    named: Option<GameId>,
    warmed: Option<(f32, f32)>,
    rest: Rest,
}

// Fades the art at the focus point without waiting for a live video frame.
fn art(src: MediaSrc, playing: bool) -> CrossfadeProps {
    let instant = motion::reduced();
    let mask = Some(art_mask());
    CrossfadeProps { src, playing, instant, wave: None, mask, takes_failures: true, at: Some(FOCUS), quick: true }
}

// Returns the icon crossfade settings, instant under reduced motion.
fn banner_icon(src: MediaSrc) -> CrossfadeProps {
    let instant = motion::reduced();
    CrossfadeProps { src, playing: false, instant, wave: None, mask: None, takes_failures: true, at: None, quick: true }
}

impl GameBanner {
    // Returns the stores whose changes redraw the banner.
    pub fn reads() -> Changed {
        Changed::SESSION
            | Changed::CUSTOMIZATION
            | Changed::REMOTE
            | Changed::LANGUAGE
            | Changed::SETTINGS
            | Changed::UI
            | Changed::GAMES
    }

    // Plants the banner card with its art, shade, icon, name and line, warming every sidebar game first.
    pub fn plant(cx: &mut Cx, parent: NodeId) -> Option<GameBanner> {
        warm_banners(cx);
        let (art_src, icon_src) = sources(cx, &[]);
        let scene = cx.scene()?;
        let node = scene.add(parent, banner_look());
        let min = (Dim::Auto, Dim::Px(176.0));
        let hairline = Edges::all(1.0);
        let style = Style { direction: Direction::Column, justify: Align::End, min, padding: hairline, ..flow() };
        scene.set_style(node, style);
        scene.set_clip(node, Clip::Rounded(Corners::all(BANNER_RADIUS)));
        let art_box = scene.add(node, Content::Group);
        let right = Edges { top: Dim::Px(1.0), right: Dim::Px(1.0), bottom: Dim::Px(1.0), left: Dim::Auto };
        scene.set_style(art_box, absolute(right, (Dim::Pct(62.0), Dim::Auto)));
        scene.set_input(art_box, Input { hit: Hit::None, ..Input::default() });
        let shade = scene.add(node, banner_shade());
        scene.set_style(shade, absolute(Edges::all(Dim::Px(1.0)), (Dim::Auto, Dim::Auto)));
        let content = scene.add(node, Content::Group);
        let style = Style {
            wrap: true,
            align: Align::End,
            justify: Align::Between,
            gap: (24.0, 16.0),
            padding: Edges::all(22.0),
            ..flow()
        };
        scene.set_style(content, style);
        let left = scene.add(content, Content::Group);
        scene.set_style(
            left,
            Style { align: Align::Center, gap: (18.0, 0.0), min: (Dim::Px(0.0), Dim::Auto), ..flow() },
        );
        let drop = Shadow { dx: 0.0, dy: 6.0, blur: 14.0, spread: -6.0, color: black(0.6), inset: false };
        let ring = Shadow { dx: 0.0, dy: 0.0, blur: 0.0, spread: 1.0, color: white(0.12), inset: false };
        let look = BoxLook { radius: Corners::all(16.0), shadows: vec![ring, drop], ..BoxLook::default() };
        let frame = scene.add(left, Content::Box(look));
        scene.set_style(frame, Style { size: (Dim::Px(72.0), Dim::Px(72.0)), shrink: 0.0, ..flow() });
        let face = scene.add(frame, Content::Group);
        scene.set_style(face, Style { grow: 1.0, ..flow() });
        scene.set_clip(face, Clip::Rounded(Corners::all(16.0)));
        let words = scene.add(left, Content::Group);
        scene.set_style(words, Style { direction: Direction::Column, min: (Dim::Px(0.0), Dim::Auto), ..flow() });
        let name = scene.add(words, plain_text());
        scene.set_style(name, Style { min: (Dim::Px(0.0), Dim::Auto), ..flow() });
        let line = scene.add(words, plain_text());
        let margin = Edges { top: Dim::Px(6.0), ..Edges::all(Dim::Px(0.0)) };
        scene.set_style(line, Style { margin, ..flow() });
        let art_media = CrossfadeMedia::plant(cx, art_box, art(art_src, false));
        let icon_media = CrossfadeMedia::plant(cx, face, banner_icon(icon_src));
        let mut banner = GameBanner {
            node,
            art_box,
            art: art_media,
            icon: icon_media,
            name,
            line,
            failed: Vec::new(),
            named: None,
            warmed: None,
            rest: Rest::default(),
        };
        banner.update(cx, Changed::NONE);
        Some(banner)
    }

    // Shows the picked game's art or video, icon and name.
    pub fn update(&mut self, cx: &mut Cx, changed: Changed) {
        self.rest.follow(cx);
        self.warm(cx);
        let id = cx.stores.session.settings_game;
        let (still, face, moving) = game_sources(cx.stores, id, &self.failed);
        let moving = moving.filter(|_| !self.rest.parked);
        let playing = plays(cx.stores, self.rest.suspended);
        let shown = moving.unwrap_or(still);
        self.art.set(cx, art(shown, playing));
        self.icon.set(cx, banner_icon(face));
        if self.named != Some(id) || changed.meets(Changed::LANGUAGE) {
            self.named = Some(id);
            self.name(cx, id);
        }
    }

    // Warms every sidebar game's banner pictures at the art's laid-out size once it is known or changes.
    fn warm(&mut self, cx: &mut Cx) {
        let Some(laid) = cx.scene().and_then(|scene| scene.bounds(self.art_box)) else {
            return;
        };
        let size = (laid.w, laid.h);
        if size.0 > 0.0 && size.1 > 0.0 && self.warmed != Some(size) {
            self.warmed = Some(size);
            warm_banners_at(cx, size);
        }
    }

    // Draws the game's name and whether Peebify or the game's own launcher manages it.
    fn name(&mut self, cx: &mut Cx, id: GameId) {
        let Some(scene) = cx.scene() else {
            return;
        };
        let shown = game(id);
        scene.set_access(self.node, Access::new(Role::Region, shown.name));
        let mut name = label(shown.name, super::display(28.0, 600), white(1.0));
        (name.line_height, name.tracking_em, name.trim) = (LineHeight::Times(1.15), -0.01, Trim::Ellipsis);
        scene.set_content(self.name, Content::Text(name));
        let key = if is_managed(id) {
            "maintenance.selectedGame.managedByPeebify"
        } else {
            "maintenance.selectedGame.managedByOwn"
        };
        let mut line = label(&t(key), super::sans(13.0, 400), white(0.7));
        line.line_height = LineHeight::Times(18.0 / 13.0);
        scene.set_content(self.line, Content::Text(line));
    }

    // Handles the park timer and media results, skipping a failed source and redrawing when ready.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        if let Event::Timer(timer) = event {
            if self.rest.fired(*timer) {
                self.update(cx, Changed::NONE);
                return true;
            }
        }
        let out = match self.art.event(cx, event) {
            Some(out) => Some(out),
            None => self.icon.event(cx, event),
        };
        match out {
            Some(MediaOut::Failed(src)) => {
                self.failed.push(src);
                self.update(cx, Changed::NONE);
                true
            }
            Some(MediaOut::Ready) => {
                self.update(cx, Changed::NONE);
                true
            }
            None => false,
        }
    }

    // Removes the art and icon crossfades and the banner.
    pub fn remove(self, cx: &mut Cx) {
        self.art.remove(cx);
        self.icon.remove(cx);
        cx.drop_node(self.node);
    }
}

// ------------ Launcher Tab ------------
// The About tab in Settings: the launcher's banner with its update status and button, a card of rows for updates,
// privacy and troubleshooting each, and the credits.

const CARD_GAP: f32 = 14.0;
const TICK: Duration = Duration::from_secs(60);

// ------------ Update Status ------------
// Up to date (or checks turned off), an update or a rollback on offer, or the last attempt failed; with the line under
// the version and the button the banner shows for each. A check keeps the line it started from.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Idle,
    Available,
    Rollback,
    Error,
}

// Tells which update status the banner shows, with a failed attempt taking precedence over any offer.
pub fn view_status(store: &LauncherUpdateStore) -> Status {
    if store.status == UpdatePhase::Error {
        return Status::Error;
    }
    match &store.offer {
        None => Status::Idle,
        Some(offer) if !offer.is_downgrade => Status::Available,
        Some(_) => Status::Rollback,
    }
}

// Returns the icon, words and tone of the line under the version, a failure saying why when that is known.
pub fn status_line(store: &LauncherUpdateStore, checks_on: bool) -> (&'static [&'static str], String, Color) {
    let version = store.offer.as_ref().map(|offer| offer.info.version.clone()).unwrap_or_default();
    let v = [("version", Arg::Text(version))];
    match view_status(store) {
        Status::Idle if !checks_on && store.checked_at.is_none() => {
            (REFRESH_CW, t("launcherUpdate.checksOff"), white(0.7))
        }
        Status::Idle => (SHIELD_CHECK, t("launcherUpdate.upToDate"), white(0.7)),
        Status::Available => (DOWNLOAD, tv("launcherUpdate.available", &v), white(1.0)),
        Status::Rollback => (HISTORY, tv("launcherUpdate.rollback", &v), white(0.7)),
        Status::Error if store.error.is_empty() => (ALERT_TRIANGLE, t("launcherUpdate.failed"), RED_300),
        Status::Error => (ALERT_TRIANGLE, store.error.clone(), RED_300),
    }
}

// Tells how long ago the launcher last looked for an update, or nothing when it never did.
fn checked_words(at: Option<f64>, now: f64) -> String {
    let Some(at) = at else {
        return String::new();
    };
    match ((now - at) / 60_000.0).round() {
        ..1.0 => t("launcherUpdate.checkedNow"),
        minutes @ ..60.0 => tv("launcherUpdate.checkedMinutes", &[("count", Arg::Number(minutes))]),
        _ => tv("launcherUpdate.checkedAt", &[("time", Arg::Text(fmt_date_time(at, TimeFormat::System)))]),
    }
}

// Returns the update button's words and icon, and whether it is busy and takes no press.
fn update_face(store: &LauncherUpdateStore) -> (&'static str, &'static [&'static str], bool) {
    let (key, shape) = match view_status(store) {
        _ if store.checking => ("launcherUpdate.checking", LOADER_2),
        Status::Idle => ("launcherUpdate.check", REFRESH_CW),
        Status::Available => ("launcherUpdate.restartNow", ROTATE_CCW),
        Status::Rollback => ("launcherUpdate.rollBack", HISTORY),
        Status::Error => ("launcherUpdate.tryAgain", ROTATE_CCW),
    };
    let busy = store.checking || store.installing;
    (key, if busy { LOADER_2 } else { shape }, busy)
}

// ------------ Section Cards ------------
// One card per group of settings: its icon and name on the left, its rows on the right with a hairline between them,
// or under the name when the page is too narrow for both.

const SECTIONS: [(&str, &[&str]); 3] =
    [(UPDATES_GROUP, REFRESH_CW), (PRIVACY_GROUP, SHIELD_CHECK), (TROUBLESHOOTING_GROUP, WRENCH)];

struct Section {
    name: &'static str,
    heading: NodeId,
    rows: Vec<SettingRow>,
}

// Returns a section card's box, a little lighter at the top.
fn section_look() -> BoxLook {
    let fill = super::linear(180.0, &[(0.0, white(0.085)), (0.7, white(0.035)), (1.0, white(0.035))]);
    BoxLook { fill, ..plate(white(0.0), Some((white(0.1), false)), CARD_RADIUS) }
}

impl Section {
    // Plants the card with its icon, name and one bare row per setting.
    fn plant(
        cx: &mut Cx,
        parent: NodeId,
        (name, icon): (&'static str, &'static [&'static str]),
        settings: &[&'static Setting],
    ) -> Option<Section> {
        let scene = cx.scene()?;
        let node = scene.add(parent, Content::Box(section_look()));
        scene.set_style(node, Style { wrap: true, gap: (32.0, 0.0), padding: pad(25.0, 9.0), ..flow() });
        let head = scene.add(node, Content::Group);
        let style = Style {
            align: Align::Center,
            align_self: Some(Align::Start),
            gap: (11.0, 0.0),
            padding: Edges { top: 16.0, ..Edges::all(0.0) },
            grow: 1.0,
            shrink: 0.0,
            basis: Dim::Px(180.0),
            ..flow()
        };
        scene.set_style(head, style);
        plant_icon(scene, head, Icon { shape: icon, size: 18.0, spin: false }, white(0.7));
        let heading = scene.add(head, plain_text());
        scene.set_style(heading, flow());
        let list = scene.add(node, Content::Group);
        let min = (Dim::Px(0.0), Dim::Auto);
        let style = Style { direction: Direction::Column, grow: 999.0, basis: Dim::Px(480.0), min, ..flow() };
        scene.set_style(list, style);
        let mut rows = Vec::new();
        for (at, setting) in settings.iter().enumerate() {
            if let (true, Some(scene)) = (at > 0, cx.scene()) {
                let line = scene.add(list, Content::Box(plate(white(0.07), None, 0.0)));
                scene.set_style(line, Style { size: (Dim::Auto, Dim::Px(1.0)), shrink: 0.0, ..flow() });
            }
            rows.push(SettingRow::plant(cx, list, setting));
        }
        let section = Section { name, heading, rows };
        section.dress(cx);
        Some(section)
    }

    // Writes the section's name in the current language.
    fn dress(&self, cx: &mut Cx) {
        if let Some(scene) = cx.scene() {
            name_section(scene, self.heading, self.name);
        }
    }
}

// Writes a heading of the tab in the current language.
fn name_section(scene: &mut Scene, node: NodeId, key: &str) {
    let words = t(key);
    scene.set_content(node, Content::Text(label(&words, super::display(16.0, 600), white(1.0))));
    scene.set_access(node, Access::new(Role::Heading(2), &words));
}

// ------------ The Tab ------------

pub struct LauncherTab {
    node: NodeId,
    hero: AboutHero,
    sections: Vec<Section>,
    credits: Option<AboutCredits>,
    line: NodeId,
    icon: Option<(&'static [&'static str], NodeId)>,
    text: NodeId,
    checked: NodeId,
    tick: u32,
}

impl LauncherTab {
    // Returns the stores whose changes redraw the banner's update status.
    pub fn reads() -> Changed {
        Changed::LAUNCHER_UPDATE | Changed::SETTINGS | Changed::UI | Changed::LANGUAGE
    }

    // Plants the banner, a card for each group of settings and the credits into the column.
    pub fn plant(cx: &mut Cx, column: NodeId, settings: &'static [Setting]) -> Option<LauncherTab> {
        store::hydrate_update(cx, |_, _| {});
        let scene = cx.scene()?;
        let node = scene.add(column, Content::Group);
        scene.set_style(node, Style { direction: Direction::Column, gap: (0.0, CARD_GAP), ..flow() });
        let hero = AboutHero::plant(cx, node)?;
        let scene = cx.scene()?;
        let line = scene.add(hero.status, Content::Group);
        let margin = Edges { top: Dim::Px(6.0), ..Edges::all(Dim::Px(0.0)) };
        scene.set_style(line, Style { wrap: true, align: Align::Center, gap: (7.0, 0.0), margin, ..flow() });
        let text = scene.add(line, plain_text());
        let checked = scene.add(line, plain_text());
        scene.set_style(text, Style { max: (Dim::Px(STATUS_MEASURE), Dim::Auto), ..flow() });
        scene.set_style(checked, flow());
        let groups = grouped(settings);
        let mut sections = Vec::new();
        for section in SECTIONS {
            let rows = groups.iter().find(|(name, _)| *name == Some(section.0)).map(|(_, rows)| rows.as_slice());
            sections.extend(Section::plant(cx, node, section, rows.unwrap_or_default()));
        }
        let credits = AboutCredits::plant(cx, node);
        let tick = cx.timer(TICK);
        let mut tab = LauncherTab { node, hero, sections, credits, line, icon: None, text, checked, tick };
        tab.dress(cx);
        Some(tab)
    }

    // Redraws the banner, headings and credits when their stores change and passes changes to the rows.
    pub fn update(&mut self, cx: &mut Cx, changed: Changed) {
        if changed.meets(Self::reads()) {
            self.hero.update(cx);
            self.dress(cx);
        }
        if changed.meets(Changed::LANGUAGE) {
            self.sections.iter().for_each(|section| section.dress(cx));
            if let Some(credits) = self.credits.as_ref() {
                credits.dress(cx);
            }
        }
        if changed.meets(SettingRow::reads()) {
            self.sections.iter_mut().flat_map(|section| section.rows.iter_mut()).for_each(|row| row.update(cx));
        }
    }

    // Reads the update state again each minute, runs the update button, then offers the event to each part in turn.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        if matches!(event, Event::Timer(id) if *id == self.tick) {
            self.tick = cx.timer(TICK);
            store::hydrate_update(cx, |_, _| {});
            return true;
        }
        let all = everyone(event);
        if self.hero.pressed(cx, event) {
            match view_status(&cx.stores.launcher_update) {
                Status::Idle | Status::Error => store::retry(cx),
                Status::Available | Status::Rollback => restart_for_update(cx),
            }
            return true;
        }
        let mut took = self.hero.event(cx, event);
        for row in self.sections.iter_mut().flat_map(|section| section.rows.iter_mut()) {
            if took && !all {
                return true;
            }
            took |= row.event(cx, event);
        }
        if !took || all {
            took |= self.credits.as_ref().is_some_and(|credits| credits.event(cx, event));
        }
        took
    }

    // Removes the rows and the tab from the scene.
    pub fn remove(self, cx: &mut Cx) {
        for row in self.sections.into_iter().flat_map(|section| section.rows) {
            row.remove(cx);
        }
        cx.drop_node(self.node);
    }

    // Updates the status icon, line, last check and update button to the current update state.
    fn dress(&mut self, cx: &mut Cx) {
        let checks_on = cx.stores.settings.value("checkForUpdates") != "false";
        let store = &cx.stores.launcher_update;
        let (shape, words, tone) = status_line(store, checks_on);
        let idle = view_status(store) == Status::Idle;
        let checked = if idle { checked_words(store.checked_at, now_ms()) } else { String::new() };
        let face = update_face(store);
        let Some(scene) = cx.scene() else {
            return;
        };
        self.hero.wear(scene, face);
        if self.icon.is_none_or(|(shown, _)| shown != shape) {
            if let Some((_, old)) = self.icon.take() {
                scene.remove(old);
            }
            let icon = plant_icon(scene, self.line, Icon { shape, size: 14.0, spin: false }, tone);
            scene.reorder(icon, 0);
            self.icon = Some((shape, icon));
        }
        let small = |words: &str, tone: Color| {
            let mut look = label(words, super::sans(12.5, 400), tone);
            (look.line_height, look.wrap) = (super::LEADING_SNUG, Some(STATUS_MEASURE));
            Content::Text(look)
        };
        scene.set_content(self.text, small(&words, tone));
        let display = if checked.is_empty() { Display::None } else { Display::Flex };
        scene.set_content(self.checked, small(&checked, white(0.55)));
        scene.set_style(self.checked, Style { display, ..flow() });
    }
}

// ------------ About Banner And Credits ------------
// The top of the tab, with the launcher's name, version, update line and buttons, and the credits at its end.

pub const BRAND: &str = "Peebify Launcher";
const CARD_RADIUS: f32 = 11.0;
const PRESS: f32 = 0.97;
const STATUS_MEASURE: f32 = 420.0;

// ------------ Warming ------------
// The banner art, the launcher's icon and every avatar, decoded ahead at the sizes the tab draws them.
// Settings warms them each time it opens, so newer pages' pictures never push them out of the cache first.

// Decodes the tab's banner art, app icon and every maker's avatar ahead at their drawn sizes.
pub fn warm(cx: &mut Cx<'_>) {
    if let Some(source) = assets::source("/icons/about-banner.avif") {
        let art = banner_art(cx);
        warm_picture(cx, source, art);
    }
    if let Some(source) = assets::source("/icons/app.png") {
        warm_picture(cx, source, (66.0, 66.0));
    }
    for source in CREDITS.iter().flat_map(|credit| credit.makers).filter_map(|maker| assets::source(maker.avatar)) {
        warm_picture(cx, source, (FACE - 6.0, FACE - 6.0));
    }
}

// Returns a brand mark icon filled solid in the given color.
fn mark(shape: &'static [&'static str], color: Color) -> Content {
    let fill = Some(Fill::Solid(color));
    Content::Path(PathLook {
        shape: Shape::Icon(shape),
        view: (24.0, 24.0),
        stroke: None,
        fill,
        round: false,
        fixed_stroke: false,
    })
}

// Gives a node a fixed square size that never shrinks.
fn sized(scene: &mut Scene, node: NodeId, side: f32) {
    scene.set_style(node, Style { size: (Dim::Px(side), Dim::Px(side)), shrink: 0.0, ..flow() });
}

// Builds a shadow cast outside a box.
const fn drop(dx: f32, dy: f32, blur: f32, spread: f32, color: Color) -> Shadow {
    Shadow { dx, dy, blur, spread, color, inset: false }
}

const LIFT: Shadow = drop(0.0, 8.0, 20.0, -8.0, black(0.7));

// Adds a thin ring over the parent's edge that lets clicks pass through.
pub fn halo(scene: &mut Scene, parent: NodeId, radius: f32, color: Color) -> NodeId {
    let shadows = vec![drop(0.0, 0.0, 0.0, 1.0, color)];
    let look = BoxLook { radius: Corners::all(radius), shadows, ..BoxLook::default() };
    let node = scene.add(parent, Content::Box(look));
    let filled = Edges::all(Dim::Px(0.0));
    scene.set_style(node, Style { position: Position::Absolute, inset: filled, ..Style::default() });
    scene.set_input(node, Input { hit: Hit::None, ..Input::default() });
    node
}

// ------------ Banner Buttons ------------
// The banner's accent buttons: the update button, which keeps its width whatever it says, Discord and the website.
// They press in, and on hover a black veil dims the gradient, the mark and the label together.

const DIM: Color = black(0.05);
const UPDATE_WIDTH: f32 = 158.0;

struct AccentButton {
    node: NodeId,
    icon: NodeId,
    text: NodeId,
    veil: NodeId,
    key: &'static str,
}

impl AccentButton {
    // Adds an accent banner button with its icon, label and hidden hover veil, no narrower than asked.
    fn plant(
        scene: &mut Scene,
        parent: NodeId,
        icon: Content,
        side: f32,
        key: &'static str,
        width: Dim,
    ) -> AccentButton {
        let rest = BoxLook { fill: super::accent_grad(), radius: Corners::all(RADIUS_UI), ..BoxLook::default() };
        let node = scene.add(parent, Content::Box(rest.clone()));
        let style = Style {
            align: Align::Center,
            justify: Align::Center,
            gap: (8.0, 0.0),
            padding: pad(14.0, 0.0),
            size: (Dim::Auto, Dim::Px(34.0)),
            min: (width, Dim::Auto),
            ..flow()
        };
        scene.set_style(node, style);
        scene.set_input(node, pressable(Focus::Stop, false));
        scene.set_states(node, lit(&rest, rest.clone(), Some(PRESS)));
        let icon = scene.add(node, icon);
        sized(scene, icon, side);
        let text = scene.add(node, plain_text());
        scene.set_style(text, flow());
        let veil = scene.add(node, Content::Box(plate(DIM, None, RADIUS_UI)));
        let filled = Edges::all(Dim::Px(0.0));
        scene.set_style(veil, Style { position: Position::Absolute, inset: filled, ..Style::default() });
        scene.set_input(veil, Input { hit: Hit::None, ..Input::default() });
        scene.set(veil, Property::Opacity, 0.0);
        let button = AccentButton { node, icon, text, veil, key };
        button.dress(scene);
        button
    }

    // Fades the button's dimming veil in on hover and out when the pointer leaves.
    fn hover(&self, scene: &mut Scene, on: bool) {
        scene.animate(self.veil, &[(Property::Opacity, if on { 1.0 } else { 0.0 })], assets::css(HOVER_MS));
    }

    // Sets the button's label and accessible name in the current language.
    fn dress(&self, scene: &mut Scene) {
        let words = t(self.key);
        scene.set_content(self.text, Content::Text(label(&words, super::sans(13.0, 500), ON_ACCENT)));
        scene.set_access(self.node, Access::new(Role::Button, &words));
    }
}

// ------------ Hero ------------
// The launcher's banner, built like the Games tab's: the art mirrored on the right behind the mask, the app icon, the
// name and version, a slot for the update line, and a row that starts with the update button.

pub struct AboutHero {
    pub status: NodeId,
    version: NodeId,
    update: AccentButton,
    worn: Option<(&'static str, &'static [&'static str], bool)>,
    links: [(AccentButton, &'static str); 2],
}

impl AboutHero {
    // Builds the launcher's banner with its art, icon, name, version slot, update slot and buttons.
    pub fn plant(cx: &mut Cx, parent: NodeId) -> Option<AboutHero> {
        let scene = cx.scene()?;
        let node = scene.add(parent, banner_look());
        let style = Style {
            wrap: true,
            align: Align::End,
            justify: Align::Between,
            gap: (28.0, 12.0),
            padding: Edges::all(27.0),
            min: (Dim::Auto, Dim::Px(220.0)),
            ..flow()
        };
        scene.set_style(node, style);
        scene.set_clip(node, Clip::Rounded(Corners::all(CARD_RADIUS)));
        scene.set_access(node, Access::new(Role::Region, BRAND));
        let art = scene.add(node, Content::Group);
        let inset = Edges { top: Dim::Px(1.0), right: Dim::Px(1.0), bottom: Dim::Px(1.0), left: Dim::Auto };
        let size = (Dim::Pct(62.0), Dim::Auto);
        scene.set_style(art, Style { position: Position::Absolute, inset, size, ..Style::default() });
        scene.set_input(art, Input { hit: Hit::None, ..Input::default() });
        scene.set_clip(art, Clip::Mask(art_mask()));
        if let Some(source) = assets::source("/icons/about-banner.avif") {
            let look = ImageLook { mirror: true, at: (0.4, 0.62), ..ImageLook::of(source) };
            let picture = scene.add(art, Content::Image(look));
            let filled = Edges::all(Dim::Px(0.0));
            scene.set_style(picture, Style { position: Position::Absolute, inset: filled, ..Style::default() });
        }
        let shade = scene.add(node, banner_shade());
        scene.set_style(
            shade,
            Style { position: Position::Absolute, inset: Edges::all(Dim::Px(1.0)), ..Style::default() },
        );
        scene.set_input(shade, Input { hit: Hit::None, ..Input::default() });
        let left = scene.add(node, Content::Group);
        scene.set_style(
            left,
            Style { align: Align::Center, gap: (18.0, 0.0), min: (Dim::Px(0.0), Dim::Auto), ..flow() },
        );
        let look = BoxLook { shadows: vec![LIFT], ..plate(black(0.3), None, 16.0) };
        let frame = scene.add(left, Content::Box(look));
        scene.set_style(
            frame,
            Style { size: (Dim::Px(80.0), Dim::Px(80.0)), padding: Edges::all(7.0), shrink: 0.0, ..flow() },
        );
        halo(scene, frame, 16.0, white(0.12));
        if let Some(source) = assets::source("/icons/app.png") {
            let picture = scene.add(frame, Content::Image(ImageLook { fit: Fit::Contain, ..ImageLook::of(source) }));
            scene.set_style(picture, Style { grow: 1.0, ..flow() });
        }
        let words = scene.add(left, Content::Group);
        scene.set_style(words, Style { direction: Direction::Column, min: (Dim::Px(0.0), Dim::Auto), ..flow() });
        let mut title = label(BRAND, super::display(30.0, 600), white(1.0));
        (title.line_height, title.tracking_em) = (peebify_ui::text::LineHeight::Times(1.15), -0.01);
        let name = scene.add(words, Content::Text(title));
        scene.set_style(name, flow());
        let version = scene.add(words, plain_text());
        let status = scene.add(words, Content::Group);
        scene.set_style(status, Style { direction: Direction::Column, ..flow() });
        let actions = scene.add(node, Content::Group);
        scene.set_style(actions, Style { wrap: true, gap: (10.0, 10.0), ..flow() });
        let icon = |shape| Content::Path(glyph(shape, ON_ACCENT));
        let (key, width) = ("launcherUpdate.check", Dim::Px(UPDATE_WIDTH));
        let update = AccentButton::plant(scene, actions, icon(REFRESH_CW), 15.0, key, width);
        let discord = mark(BRAND_DISCORD, ON_ACCENT);
        let discord = AccentButton::plant(scene, actions, discord, 16.0, "settings.about.discord", Dim::Auto);
        let website = AccentButton::plant(scene, actions, icon(GLOBE), 15.0, "settings.about.website", Dim::Auto);
        let links = [(discord, PEEBIFY_DISCORD_URL), (website, PEEBIFY_SITE_URL)];
        let mut hero = AboutHero { status, version, update, worn: None, links };
        hero.update(cx);
        Some(hero)
    }

    // Walks every button of the banner.
    fn buttons(&self) -> impl Iterator<Item = &AccentButton> {
        std::iter::once(&self.update).chain(self.links.iter().map(|(button, _)| button))
    }

    // Shows the current version line, hidden while the version is unknown, and relabels the buttons.
    pub fn update(&mut self, cx: &mut Cx) {
        let version = cx.stores.ui.app_version.clone();
        let Some(scene) = cx.scene() else {
            return;
        };
        let mut line = label(
            &tv("settings.about.version", &[("version", Arg::Text(version.clone()))]),
            super::sans(13.0, 400),
            white(0.7),
        );
        (line.line_height, line.tabular) = (peebify_ui::text::LineHeight::Times(18.0 / 13.0), true);
        scene.set_content(self.version, Content::Text(line));
        let display = if version.is_empty() { Display::None } else { Display::Flex };
        let margin = Edges { top: Dim::Px(6.0), ..Edges::all(Dim::Px(0.0)) };
        scene.set_style(self.version, Style { display, margin, ..flow() });
        for button in self.buttons() {
            button.dress(scene);
        }
    }

    // Gives the update button its words and icon, turning and taking no press while busy.
    fn wear(&mut self, scene: &mut Scene, face: (&'static str, &'static [&'static str], bool)) {
        if self.worn == Some(face) {
            return;
        }
        let (key, shape, busy) = face;
        scene.remove(self.update.icon);
        let spin = busy && !motion::reduced();
        let icon = plant_icon(scene, self.update.node, Icon { shape, size: 15.0, spin }, ON_ACCENT);
        scene.reorder(icon, 0);
        scene.set_input(self.update.node, Input { inert: busy, ..pressable(Focus::Stop, false) });
        (self.update.icon, self.update.key, self.worn) = (icon, key, Some(face));
        self.update.dress(scene);
    }

    // Tells whether the update button was pressed while it takes presses.
    fn pressed(&self, cx: &mut Cx, event: &Event) -> bool {
        let busy = self.worn.is_some_and(|(_, _, busy)| busy);
        !busy && activated(cx, self.update.node, event)
    }

    // Dims a button on hover and opens the website of the link that was pressed.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        if let Event::Hover { node, on } = event {
            if let (Some(button), Some(scene)) = (self.buttons().find(|button| button.node == *node), cx.scene()) {
                button.hover(scene, *on);
            }
        }
        let Some((_, url)) = self.links.iter().find(|(link, _)| activated(cx, link.node, event)) else {
            return false;
        };
        open_external(cx, url);
        true
    }
}

// ------------ Credits ------------
// Who makes Peebify, XXMI and SCSKiller: three tiles side by side, each lit from the top by its makers' own pictures,
// with their faces, what is credited and a line about it. Every name opens its GitHub page.

const FACE: f32 = 56.0;
const FACE_EDGE: Color = Color { r: 27, g: 28, b: 33, a: 1.0 };
const GLOW: f32 = 0.55;
const TILE_MIN: f32 = 250.0;

struct Maker {
    name: &'static str,
    url: &'static str,
    avatar: &'static str,
}

struct Credit {
    name: &'static str,
    url: &'static str,
    words: &'static str,
    makers: &'static [Maker],
}

const CREDITS: [Credit; 3] = [
    Credit {
        name: "Acheuy",
        url: "https://github.com/Cheu3172",
        words: "settings.about.developer",
        makers: &[Maker { name: "Acheuy", url: "https://github.com/Cheu3172", avatar: "/icons/credits/acheuy.webp" }],
    },
    Credit {
        name: "XXMI",
        url: XXMI_URL,
        words: "settings.about.xxmi",
        makers: &[
            Maker {
                name: "SpectrumQT",
                url: "https://github.com/SpectrumQT",
                avatar: "/icons/credits/spectrumqt.webp",
            },
            Maker { name: "leotorrez", url: "https://github.com/leotorrez", avatar: "/icons/credits/leotorrez.webp" },
        ],
    },
    Credit {
        name: "SCSKiller",
        url: SCSKILLER_URL,
        words: "settings.about.scsKiller",
        makers: &[Maker {
            name: "BlueHeisenberg",
            url: "https://github.com/BlueHeisenberg",
            avatar: "/icons/credits/blueheisenberg.webp",
        }],
    },
];

struct NameLink {
    node: NodeId,
    name: &'static str,
    url: &'static str,
    font: Font,
}

impl NameLink {
    // Adds a name that opens its page.
    fn plant(scene: &mut Scene, parent: NodeId, name: &'static str, url: &'static str, font: Font) -> NameLink {
        let node = scene.add(parent, plain_text());
        scene.set_style(node, flow());
        scene.set_input(node, pressable(Focus::Stop, false));
        scene.set_access(node, Access::new(Role::Link, name));
        let link = NameLink { node, name, url, font };
        link.draw(scene, false);
        link
    }

    // Draws the name, underlined under the pointer.
    fn draw(&self, scene: &mut Scene, underline: bool) {
        let mut look = label(self.name, self.font, white(1.0));
        look.runs = vec![Run { range: 0..self.name.len(), underline, ..Run::default() }];
        scene.set_content(self.node, Content::Text(look));
    }
}

// Splits a credit's line into its plain words and, as a place in the list, the makers named between them.
fn line_parts(words: &str) -> Vec<Result<String, usize>> {
    let marks = [("first", Arg::Text("\u{1}".to_string())), ("second", Arg::Text("\u{2}".to_string()))];
    let line = tv(words, &marks);
    let mut parts = Vec::new();
    for piece in line.split_inclusive(['\u{1}', '\u{2}']) {
        let plain = piece.trim_end_matches(['\u{1}', '\u{2}']).trim();
        if !plain.is_empty() {
            parts.push(Ok(plain.to_string()));
        }
        parts.extend(piece.strip_suffix('\u{1}').map(|_| Err(0)));
        parts.extend(piece.strip_suffix('\u{2}').map(|_| Err(1)));
    }
    parts
}

pub struct AboutCredits {
    heading: NodeId,
    links: Vec<NameLink>,
}

impl AboutCredits {
    // Builds the heading and one tile for each thing that is credited.
    pub fn plant(cx: &mut Cx, parent: NodeId) -> Option<AboutCredits> {
        let scene = cx.scene()?;
        let heading = scene.add(parent, plain_text());
        let margin = Edges { top: Dim::Px(18.0), left: Dim::Px(4.0), ..Edges::all(Dim::Px(0.0)) };
        scene.set_style(heading, Style { margin, ..flow() });
        let row = scene.add(parent, Content::Group);
        scene.set_style(row, Style { wrap: true, gap: (CARD_GAP, CARD_GAP), ..flow() });
        let links = CREDITS.iter().flat_map(|credit| Self::plant_tile(scene, row, credit)).collect();
        let credits = AboutCredits { heading, links };
        credits.dress(cx);
        Some(credits)
    }

    // Adds one tile with its glow, faces, name and line, and returns the names that open a page.
    fn plant_tile(scene: &mut Scene, parent: NodeId, credit: &'static Credit) -> Vec<NameLink> {
        let tile = scene.add(parent, Content::Box(plate(white(0.05), Some((white(0.1), false)), CARD_RADIUS)));
        let style = Style {
            direction: Direction::Column,
            gap: (0.0, 14.0),
            padding: Edges { top: 23.0, right: 23.0, bottom: 21.0, left: 23.0 },
            grow: 1.0,
            basis: Dim::Px(TILE_MIN),
            min: (Dim::Px(TILE_MIN), Dim::Auto),
            ..flow()
        };
        scene.set_style(tile, style);
        scene.set_clip(tile, Clip::Rounded(Corners::all(CARD_RADIUS)));
        let glow = scene.add(tile, Content::Group);
        let inset = Edges::all(Dim::Px(1.0));
        scene.set_style(glow, Style { position: Position::Absolute, inset, ..Style::default() });
        scene.set_input(glow, Input { hit: Hit::None, ..Input::default() });
        scene.set_clip(glow, Clip::Mask(super::linear(180.0, &[(0.0, black(1.0)), (0.78, black(0.0))])));
        scene.set(glow, Property::Opacity, GLOW);
        let faces = scene.add(tile, Content::Group);
        let margin = Edges { left: Dim::Px(-3.0), ..Edges::all(Dim::Px(0.0)) };
        scene.set_style(faces, Style { margin, ..flow() });
        let blend = super::linear(90.0, &[(0.0, black(0.0)), (1.0, black(1.0))]);
        for (at, maker) in credit.makers.iter().enumerate() {
            let Some(source) = assets::source(maker.avatar) else {
                continue;
            };
            let crop = Some((0.0, 0.0, 1.3));
            let look = ImageLook { blur: 64.0, saturate: 1.4, crop, ..ImageLook::of(source.clone()) };
            let light = scene.add(glow, Content::Image(look));
            let inset = Edges { top: Dim::Px(-40.0), ..Edges::all(Dim::Px(0.0)) };
            scene.set_style(light, Style { position: Position::Absolute, inset, ..Style::default() });
            if at > 0 {
                scene.set_clip(light, Clip::Mask(blend.clone()));
            }
            let edge = scene.add(faces, Content::Box(plate(FACE_EDGE, None, FACE / 2.0)));
            let margin = Edges { left: Dim::Px(if at > 0 { -16.0 } else { 0.0 }), ..Edges::all(Dim::Px(0.0)) };
            let size = (Dim::Px(FACE), Dim::Px(FACE));
            scene.set_style(edge, Style { size, margin, padding: Edges::all(3.0), shrink: 0.0, ..flow() });
            let look = ImageLook { radius: Corners::all(FACE / 2.0 - 3.0), ..ImageLook::of(source) };
            let picture = scene.add(edge, Content::Image(look));
            scene.set_style(picture, Style { grow: 1.0, ..flow() });
        }
        let words = scene.add(tile, Content::Group);
        let style = Style { direction: Direction::Column, align: Align::Start, gap: (0.0, 3.0), ..flow() };
        scene.set_style(words, style);
        let mut links = vec![NameLink::plant(scene, words, credit.name, credit.url, super::display(16.0, 600))];
        let line = scene.add(words, Content::Group);
        scene.set_style(line, Style { wrap: true, gap: (4.0, 0.0), ..flow() });
        for part in line_parts(credit.words) {
            match part {
                Ok(plain) => {
                    let mut look = label(&plain, super::sans(12.5, 400), white(0.65));
                    (look.line_height, look.wrap) = (super::LEADING_SNUG, Some(100_000.0));
                    let node = scene.add(line, Content::Text(look));
                    scene.set_style(node, flow());
                }
                Err(at) => links.extend(
                    credit.makers.get(at).map(|m| NameLink::plant(scene, line, m.name, m.url, super::sans(12.5, 500))),
                ),
            }
        }
        links
    }

    // Underlines a name under the pointer and opens the page of the one that was pressed.
    fn event(&self, cx: &mut Cx, event: &Event) -> bool {
        if let Event::Hover { node, on } = event {
            if let (Some(link), Some(scene)) = (self.links.iter().find(|link| link.node == *node), cx.scene()) {
                link.draw(scene, *on);
            }
        }
        let Some(link) = self.links.iter().find(|link| activated(cx, link.node, event)) else {
            return false;
        };
        open_external(cx, link.url);
        true
    }

    // Writes the heading in the current language.
    fn dress(&self, cx: &mut Cx) {
        if let Some(scene) = cx.scene() {
            name_section(scene, self.heading, "settings.about.credits");
        }
    }
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::views::ipc::{MediaType, UpdateInfo};
    use crate::views::store::Offer;
    use peebify_ui::image::Source;
    use std::path::PathBuf;

    // ------------ Game Banner Tests ------------
    // The art skips failed pictures and videos, the icon falls back past a failed one, and the animation plays. The
    // animation is the wallpaper's video only while animated wallpapers are on, and plays only while seen.

    fn looped() -> RemoteMedia {
        RemoteMedia { wallpaper: Some("C:/cache/dna/loop.mp4".to_string()), still: None }
    }

    #[test]
    fn the_art_skips_a_failed_picture_and_is_never_a_video() {
        let id = GameId::Dna;
        let still = art_src(id, None, None, &[]);
        assert!(matches!(still, MediaSrc::Image(_)));
        let after = art_src(id, None, None, std::slice::from_ref(&still));
        assert_eq!(after, still);
        assert!(!matches!(art_src(id, None, Some(&looped()), &[]), MediaSrc::Video(_)));
        let custom = Some(MediaSrc::Image(Source::File("C:/pics/dna.png".into())));
        let icon = icon_src(id, custom.clone(), &[]);
        assert_eq!(Some(icon.clone()), custom);
        assert_ne!(icon_src(id, custom, &[icon]), MediaSrc::Image(Source::File("C:/pics/dna.png".into())));
    }

    #[test]
    fn the_animation_is_the_wallpapers_video_only_while_animated_wallpapers_are_on() {
        let id = GameId::Dna;
        let video = MediaSrc::Video(PathBuf::from("C:/cache/dna/loop.mp4"));
        assert_eq!(motion_src(id, None, Some(&looped()), true, &[]), Some(video.clone()));
        assert_eq!(motion_src(id, None, Some(&looped()), false, &[]), None);
        assert_eq!(motion_src(id, None, Some(&looped()), true, &[video]), None);
        assert_eq!(motion_src(id, None, None, true, &[]), None);
        let picture = MediaSlice { kind: MediaType::Custom, path: Some("C:/pics/mine.png".to_string()) };
        assert_eq!(motion_src(id, Some(&picture), Some(&looped()), true, &[]), None);
        let clip = MediaSlice { kind: MediaType::Custom, path: Some("C:/clips/mine.webm".to_string()) };
        let mine = Some(MediaSrc::Video(PathBuf::from("C:/clips/mine.webm")));
        assert_eq!(motion_src(id, Some(&clip), None, true, &[]), mine);
        let mut stores = Stores::default();
        stores.settings.values.insert("animatedWallpaper".to_string(), "false".to_string());
        assert!(!animated(&stores));
    }

    #[test]
    fn the_animation_plays_on_settings_while_the_window_is_seen() {
        let mut stores = Stores::default();
        (stores.ui.active_view, stores.ui.focused) = (View::Settings, true);
        assert!(plays(&stores, false) && !plays(&stores, true));
        (stores.ui.focused, stores.ui.covered) = (false, true);
        assert!(!plays(&stores, false));
        stores.ui.covered = false;
        assert!(plays(&stores, false));
        stores.games.running.push(GameId::Zzz);
        assert!(plays(&stores, false), "a running game alone pauses nothing");
        stores.ui.away = true;
        assert!(!plays(&stores, false));
        stores.ui.focused = true;
        assert!(!plays(&stores, false), "the display is off");
        stores.ui.away = false;
        assert!(plays(&stores, false));
        stores.ui.active_view = View::Home;
        assert!(!plays(&stores, false));
    }

    // ------------ Launcher Tab Tests ------------
    // The status the banner shows for each update state, its line and the button it offers.

    fn offer(is_downgrade: bool) -> Option<Offer> {
        let info = UpdateInfo { version: "5.2.0".to_string(), ..UpdateInfo::default() };
        Some(Offer { info, is_downgrade })
    }

    #[test]
    fn the_banner_reads_the_update_state() {
        let mut store = LauncherUpdateStore::default();
        assert_eq!(view_status(&store), Status::Idle);
        assert_eq!(status_line(&store, true).1, "You're up to date");
        assert_eq!(status_line(&store, false).1, "Update checks are off");
        store.checked_at = Some(1.0);
        assert_eq!(status_line(&store, false).1, "You're up to date", "it was checked by hand");
        store.offer = offer(false);
        assert_eq!(view_status(&store), Status::Available);
        let (_, words, tone) = status_line(&store, true);
        assert_eq!((words.as_str(), tone), ("v5.2.0 is ready, restart Peebify to install it", white(1.0)));
        store.offer = offer(true);
        assert_eq!(view_status(&store), Status::Rollback);
        store.status = UpdatePhase::Error;
        assert_eq!((view_status(&store), status_line(&store, true).2), (Status::Error, RED_300));
        store.error = "Locked.".to_string();
        assert_eq!(status_line(&store, true).1, "Locked.", "why it failed is said once, in the line");
    }

    #[test]
    fn the_update_button_follows_the_state_and_takes_no_press_while_busy() {
        let mut store = LauncherUpdateStore::default();
        assert_eq!(update_face(&store), ("launcherUpdate.check", REFRESH_CW, false));
        store.checking = true;
        assert_eq!(update_face(&store), ("launcherUpdate.checking", LOADER_2, true));
        (store.checking, store.offer) = (false, offer(false));
        assert_eq!(update_face(&store), ("launcherUpdate.restartNow", ROTATE_CCW, false));
        store.installing = true;
        assert_eq!(update_face(&store), ("launcherUpdate.restartNow", LOADER_2, true));
        (store.installing, store.offer) = (false, offer(true));
        assert_eq!(update_face(&store).0, "launcherUpdate.rollBack");
        store.status = UpdatePhase::Error;
        assert_eq!(update_face(&store).0, "launcherUpdate.tryAgain");
    }

    #[test]
    fn the_last_check_is_told_in_minutes_then_as_a_time() {
        let now = 1_800_000_000_000.0;
        let told = |minutes: f64| checked_words(Some(now - minutes * 60_000.0), now);
        assert_eq!(checked_words(None, now), "");
        assert_eq!((told(0.2), told(-3.0)), ("Checked just now".to_string(), "Checked just now".to_string()));
        assert_eq!((told(1.0), told(20.0)), ("Checked 1 minute ago".into(), "Checked 20 minutes ago".into()));
        assert!(told(90.0).starts_with("Checked ") && !told(90.0).contains("ago"));
    }

    #[test]
    fn every_row_of_the_tab_sits_in_one_of_its_cards() {
        let groups = grouped(crate::views::data::section(crate::views::data::SettingsCategory::Launcher).settings);
        assert_eq!(groups.iter().map(|(name, _)| *name).collect::<Vec<_>>(), SECTIONS.map(|(name, _)| Some(name)));
    }

    // ------------ About Credits Tests ------------
    // The makers with their built-in avatars, the names inside each line, and the dimmed accent.

    #[test]
    fn every_maker_has_a_built_in_avatar_and_is_named_in_the_line() {
        for credit in &CREDITS {
            let named = line_parts(credit.words).into_iter().filter_map(Result::err).collect::<Vec<_>>();
            let whole = (0..credit.makers.len()).collect::<Vec<_>>();
            assert!(named == whole || credit.makers[0].name == credit.name, "{}", credit.name);
            for maker in credit.makers {
                assert!(assets::source(maker.avatar).is_some(), "{}", maker.name);
                assert!(maker.url.starts_with("https://github.com/"));
            }
        }
        let parts = line_parts("settings.about.xxmi");
        assert_eq!(parts, [Ok("Mod loader by".to_string()), Err(0), Ok("and".to_string()), Err(1)]);
    }

    #[test]
    fn the_veil_dims_the_accent_a_little() {
        let dimmed = |c: u8| (f32::from(c) * (1.0 - DIM.a)).round() as u8;
        assert_eq!((DIM.r, dimmed(255), dimmed(212), dimmed(ON_ACCENT.b)), (0, 242, 201, 21));
        assert_eq!(BRAND, "Peebify Launcher");
    }
}
