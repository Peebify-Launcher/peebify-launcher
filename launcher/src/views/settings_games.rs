// ------------ Games And Launcher Tabs ------------
// The Games tab in Settings with its banner, options, game list and storage, and the Launcher tab with its
// update rows and credits.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use peebify_ui::event::{Access, Cursor, Event, Focus, Hit, Input, Phase, Role};
use peebify_ui::field::{self, FieldLook};
use peebify_ui::glass::GlassLook;
use peebify_ui::image::{Fit, ImageLook, Source};
use peebify_ui::look::{
    Align, BoxLook, Clip, Columns, Content, Corners, Dim, Direction, Display, Edges, Fill, Position, Shadow, Style,
};
use peebify_ui::motion::{self, Timed};
use peebify_ui::path::{PathLook, Shape};
use peebify_ui::runs::Trim;
use peebify_ui::scene::{NodeId, Property, Scene};
use peebify_ui::spring::Motion;
use peebify_ui::stage::Stage;
use peebify_ui::text::LineHeight;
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
    MediaSrc, Reorder, ALERT_TRIANGLE, APP_WINDOW, ARROW_UP_RIGHT, BRAND_DISCORD, BRAND_GITHUB, CALENDAR_CLOCK, CHECK,
    CIRCLE_DASHED, CPU, DOWNLOAD, EASE_OUT_SOFT, EASE_STANDARD, EXTERNAL_LINK, EYE_OFF, FOLDER_INPUT, FOLDER_SEARCH,
    GAMEPAD_2, GLOBE, GRIP_VERTICAL, HARD_DRIVE, HISTORY, HOVER_MS, IMAGES, KEY_HINT, LANGUAGES, LAYERS, LIFT_SCALE,
    LIST_CHECKS, PACKAGE, PLUS, POWER, REFRESH_CW, ROCKET, ROTATE_CCW, SETTLE_MS, SHIELD_CHECK, SHIFT_MS, SWAP_MS,
    TERMINAL_SQUARE, TRASH_2, VOLUME_2, WRENCH, X, ZAP,
};
use crate::views::data::{
    base_of, game, is_managed, region, supports_quick_repair, GameId, Setting, GRAPHICS_APIS, PEEBIFY_DISCORD_URL,
    PEEBIFY_SITE_URL, SCSKILLER_URL, UPDATES_GROUP, XXMI_URL,
};
use crate::views::ipc::{
    content_packs, default_graphics_api, download_enqueue, get_game_storage, open_external, open_game_folder,
    open_screenshot_folder, set_config_value, set_content_packs, set_custom_launcher, ContentPack, ContentPackList,
    ContentPacks, GameConfig, GameStorage as Storage, GameUpdatePrefs, InstallPathHealth, MediaSlice, RemoteMedia,
    SteamInstall, UpdatePhase, UpdateSchedule, DEFAULT_VOICE_PACK, RESOURCE_QUALITY_OPTIONS, VOICE_PACK_OPTIONS,
};
use crate::views::layout::{announce_moved, PARK_AFTER};
use crate::views::menus::{Hint, HintProps, Placement, Select, SelectProps};
use crate::views::settings::{absolute, everyone, ExpanderProps, Groups, SettingsExpander};
use crate::views::shaders::{library_mark, set_pulse, ShaderMark};
use crate::views::store::{
    self, move_to, restart_for_update, seen, set_active_game, set_graphics_api, set_preview, set_settings_game,
    set_view, set_voice_pack, show_shaders_game, Changed, LauncherUpdateStore, Stores, View,
};
use crate::views::text::{fmt_bytes, t, tv, Arg};
use crate::views::widgets::{
    activated, flow, glyph, ink_to, label, lit, plain_box, plain_text, plant_icon, plate, pressable, ActionButton,
    BoxProps, ButtonProps, CardProps, CrossfadeMedia, CrossfadeProps, GroupBox, GroupLabel, GroupProps, Icon, Ink,
    LabelProps, MediaOut, SegmentProps, SegmentedControl, SettingCard, SettingsGroup, Size, Toggle, ToggleProps,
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
// The Launcher tab in Settings: the launcher's banner with its update status, the update rows, the credits and the
// troubleshooting rows.

const CREDITS_NARROW: f32 = 760.0;

// ------------ Update Status ------------
// Up to date (or checks turned off), an update or a rollback downloaded and ready, or the last attempt failed; with
// the line under the version and the buttons the banner offers for each.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Idle,
    Off,
    Available,
    Rollback,
    Error,
}

// Returns the update status the tab shows: an error, a rollback, an update, up to date or checks off.
pub fn view_status(store: &LauncherUpdateStore, checks_on: bool) -> Status {
    if store.status == UpdatePhase::Error {
        return Status::Error;
    }
    match (&store.offer, checks_on) {
        (Some(offer), _) if offer.is_downgrade => Status::Rollback,
        (Some(_), _) => Status::Available,
        (None, true) => Status::Idle,
        (None, false) => Status::Off,
    }
}

// Returns the icon, words and tone of the line under the version for the status.
pub fn status_line(status: Status, version: &str) -> (&'static [&'static str], String, Color) {
    let v = || [("version", Arg::Text(version.to_string()))];
    match status {
        Status::Idle => (SHIELD_CHECK, t("launcherUpdate.upToDate"), white(0.7)),
        Status::Off => (REFRESH_CW, t("launcherUpdate.checksOff"), white(0.7)),
        Status::Available => (DOWNLOAD, tv("launcherUpdate.available", &v()), white(1.0)),
        Status::Rollback => (HISTORY, tv("launcherUpdate.rollback", &v()), white(0.7)),
        Status::Error => (ALERT_TRIANGLE, t("launcherUpdate.failed"), RED_300),
    }
}

// Returns the main button for the status: restart, roll back, try again or check now.
fn action_props(status: Status, store: &LauncherUpdateStore) -> ButtonProps {
    let (label, icon, disabled) = match status {
        Status::Available => (t("launcherUpdate.restartNow"), ROTATE_CCW, store.installing),
        Status::Rollback => (t("launcherUpdate.rollBack"), HISTORY, store.installing),
        Status::Error => (t("launcherUpdate.tryAgain"), ROTATE_CCW, store.checking || store.installing),
        Status::Idle | Status::Off if store.checking => (t("common.checking"), REFRESH_CW, true),
        Status::Idle | Status::Off => (t("launcherUpdate.checkNow"), REFRESH_CW, false),
    };
    let icon = Some(Icon { shape: icon, size: 15.0, spin: false });
    ButtonProps { label, size: Size::Sm, icon, disabled, ..ButtonProps::default() }
}

// Returns the What's new button when an update or rollback has a release page, else nothing.
fn notes_props(status: Status, store: &LauncherUpdateStore) -> Option<ButtonProps> {
    let page = store.offer.as_ref().map(|offer| offer.info.url.as_str()).filter(|url| !url.is_empty());
    (matches!(status, Status::Available | Status::Rollback) && page.is_some()).then(|| ButtonProps {
        label: t("launcherUpdate.whatsNew"),
        size: Size::Sm,
        icon: Some(Icon { shape: EXTERNAL_LINK, size: 15.0, spin: false }),
        ..ButtonProps::default()
    })
}

// ------------ The Tab ------------

pub struct LauncherTab {
    hero: AboutHero,
    updates: Groups,
    credits: Option<AboutCredits>,
    rest: Groups,
    line: NodeId,
    icon: Option<(Status, NodeId)>,
    text: NodeId,
    error: NodeId,
    action: Option<(Status, ActionButton)>,
    notes: Option<ActionButton>,
}

impl LauncherTab {
    // Returns the store changes the Launcher tab redraws for.
    pub fn reads() -> Changed {
        Changed::LAUNCHER_UPDATE | Changed::SETTINGS | Changed::UI | Changed::LANGUAGE
    }

    // Plants the banner, update rows, credits and remaining rows into the column.
    pub fn plant(cx: &mut Cx, column: NodeId, settings: &'static [Setting], width: f32) -> Option<LauncherTab> {
        store::hydrate_update(cx, |_, _| {});
        let hero = AboutHero::plant(cx, column)?;
        let scene = cx.scene()?;
        let line = scene.add(hero.status, Content::Group);
        let margin = Edges { top: Dim::Px(6.0), ..Edges::all(Dim::Px(0.0)) };
        scene.set_style(line, Style { align: Align::Center, gap: (7.0, 0.0), margin, ..flow() });
        let text = scene.add(line, plain_text());
        scene.set_style(text, flow());
        let error = scene.add(hero.status, plain_text());
        let updates = Groups::plant(cx, column, settings, |name| name == Some(UPDATES_GROUP), None);
        let credits = AboutCredits::plant(cx, column, width <= CREDITS_NARROW);
        let rest = Groups::plant(cx, column, settings, |name| name != Some(UPDATES_GROUP), None);
        let mut tab =
            LauncherTab { hero, updates, credits, rest, line, icon: None, text, error, action: None, notes: None };
        tab.dress(cx);
        Some(tab)
    }

    // Redraws the banner, update status, credits and rows for what the turn changed.
    pub fn update(&mut self, cx: &mut Cx, changed: Changed) {
        if changed.meets(Self::reads()) {
            self.hero.update(cx);
            self.dress(cx);
        }
        if let (true, Some(credits)) = (changed.meets(AboutCredits::reads()), self.credits.as_mut()) {
            credits.update(cx);
        }
        self.updates.update(cx, changed);
        self.rest.update(cx, changed);
    }

    // Switches the credits to their narrow layout when the width drops to 760 px or less.
    pub fn fit(&mut self, cx: &mut Cx, width: f32) {
        if let Some(credits) = self.credits.as_mut() {
            credits.fit(cx, width <= CREDITS_NARROW);
        }
    }

    // Runs the update button or opens the release notes, else hands the event to the banner, rows and credits.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        let all = everyone(event);
        let mut took = false;
        if let Some((status, button)) = self.action.as_mut() {
            if button.event(cx, event).is_some() {
                match status {
                    Status::Available | Status::Rollback => restart_for_update(cx),
                    Status::Error => store::retry(cx),
                    Status::Idle | Status::Off => store::check_now(cx),
                }
                return true;
            }
        }
        if self.notes.as_mut().is_some_and(|button| button.event(cx, event).is_some()) {
            let page = cx.stores.launcher_update.offer.as_ref().map(|offer| offer.info.url.clone());
            if let Some(page) = page.filter(|page| !page.is_empty()) {
                open_external(cx, &page);
            }
            return true;
        }
        took |= self.hero.event(cx, event);
        if took && !all {
            return true;
        }
        took |= self.updates.event(cx, event);
        if took && !all {
            return true;
        }
        took |= self.credits.as_mut().is_some_and(|credits| credits.event(cx, event));
        if took && !all {
            return true;
        }
        took | self.rest.event(cx, event)
    }

    // Removes the tab's buttons, rows and banner from the scene.
    pub fn remove(self, cx: &mut Cx) {
        if let Some((_, button)) = self.action {
            button.remove(cx);
        }
        if let Some(button) = self.notes {
            button.remove(cx);
        }
        self.updates.remove(cx);
        self.rest.remove(cx);
        cx.drop_node(self.hero.node);
    }

    // Writes the status line, error text and buttons for the current update state.
    fn dress(&mut self, cx: &mut Cx) {
        let checks_on = cx.stores.settings.value("checkForUpdates") != "false";
        let store = &cx.stores.launcher_update;
        let status = view_status(store, checks_on);
        let version = store.offer.as_ref().map(|offer| offer.info.version.clone()).unwrap_or_default();
        let (shape, words, tone) = status_line(status, &version);
        let failure = (status == Status::Error).then(|| store.error.clone()).filter(|error| !error.is_empty());
        let wanted = action_props(status, store);
        let notes = notes_props(status, store);
        match self.action.as_mut() {
            Some((shown, button)) if *shown == status => button.set(cx, wanted),
            _ => {
                if let Some((_, button)) = self.action.take() {
                    button.remove(cx);
                }
                let button = ActionButton::plant(cx, self.hero.actions, wanted);
                if let Some(scene) = cx.scene() {
                    scene.reorder(button.node, 0);
                }
                self.action = Some((status, button));
            }
        }
        match (notes, self.notes.as_mut()) {
            (Some(props), Some(button)) => button.set(cx, props),
            (Some(props), None) => {
                let button = ActionButton::plant(cx, self.hero.actions, props);
                if let Some(scene) = cx.scene() {
                    scene.reorder(button.node, 1);
                }
                self.notes = Some(button);
            }
            (None, _) => {
                if let Some(button) = self.notes.take() {
                    button.remove(cx);
                }
            }
        }
        let Some(scene) = cx.scene() else {
            return;
        };
        if self.icon.is_none_or(|(shown, _)| shown != status) {
            if let Some((_, old)) = self.icon.take() {
                scene.remove(old);
            }
            let icon = plant_icon(scene, self.line, Icon { shape, size: 14.0, spin: false }, tone);
            scene.reorder(icon, 0);
            self.icon = Some((status, icon));
        }
        let mut look = label(&words, super::sans(12.5, 400), tone);
        look.line_height = super::LEADING_SNUG;
        scene.set_content(self.text, Content::Text(look));
        let mut error = label(failure.as_deref().unwrap_or_default(), super::sans(12.0, 400), RED_300);
        error.wrap = Some(100_000.0);
        scene.set_content(self.error, Content::Text(error));
        let display = if failure.is_some() { Display::Flex } else { Display::None };
        let margin = Edges { top: Dim::Px(4.0), ..Edges::all(Dim::Px(0.0)) };
        scene.set_style(self.error, Style { display, margin, direction: Direction::Column, ..flow() });
    }
}

// ------------ About Credits ------------
// The top of the Launcher tab: the launcher's name, version, update line and links, then who made Peebify, XXMI and
// SCSKiller, each with a GitHub avatar and a Profile button.

pub const BRAND: &str = "Peebify Launcher";
const CARD_RADIUS: f32 = 11.0;
const PRESS: f32 = 0.97;
const ASIDE_INK: Ink = Ink { rest: white(0.7), hover: white(1.0) };

struct Person {
    name: &'static str,
    github: &'static str,
    avatar: &'static str,
}

const DEVELOPER: Person = Person { name: "Acheuy", github: "Cheu3172", avatar: "/icons/credits/acheuy.webp" };
const CONTRIBUTORS: [Person; 2] = [
    Person { name: "Blackwolf", github: "blackwolf660", avatar: "/icons/credits/blackwolf.webp" },
    Person { name: "mrflashstudio", github: "mrflashstudio", avatar: "/icons/credits/mrflashstudio.webp" },
];
const XXMI_MAKERS: [Person; 2] = [
    Person { name: "SpectrumQT", github: "SpectrumQT", avatar: "/icons/credits/spectrumqt.webp" },
    Person { name: "leotorrez", github: "leotorrez", avatar: "/icons/credits/leotorrez.webp" },
];
const SCSKILLER_MAKERS: [Person; 1] =
    [Person { name: "BlueHeisenberg", github: "BlueHeisenberg", avatar: "/icons/credits/blueheisenberg.webp" }];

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
        warm_picture(cx, source, (60.0, 60.0));
    }
    let people = [DEVELOPER].into_iter().chain(CONTRIBUTORS).chain(XXMI_MAKERS).chain(SCSKILLER_MAKERS);
    for source in people.filter_map(|person| assets::source(person.avatar)) {
        warm_picture(cx, source, (48.0, 48.0));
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

// Returns the name's first letter in upper case, or an empty string for an empty name.
fn initial(name: &str) -> String {
    name.chars().next().map(|c| c.to_uppercase().collect()).unwrap_or_default()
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

// ------------ Link Buttons ------------
// The accent buttons of the banner: Discord with its mark, the website with a globe. They press in, and on hover a
// black veil over the whole button dims the gradient, the mark and the label together, as `brightness-95` does.

const DIM: Color = black(0.05);

struct LinkButton {
    node: NodeId,
    text: NodeId,
    veil: NodeId,
    url: &'static str,
    key: &'static str,
}

impl LinkButton {
    // Adds an accent banner button with its icon, label and hidden hover veil.
    fn plant(
        scene: &mut Scene,
        parent: NodeId,
        icon: Content,
        side: f32,
        key: &'static str,
        url: &'static str,
    ) -> LinkButton {
        let rest = BoxLook { fill: super::accent_grad(), radius: Corners::all(RADIUS_UI), ..BoxLook::default() };
        let node = scene.add(parent, Content::Box(rest.clone()));
        let padding = Edges { top: 0.0, right: 14.0, bottom: 0.0, left: 14.0 };
        let style =
            Style { align: Align::Center, gap: (8.0, 0.0), padding, size: (Dim::Auto, Dim::Px(34.0)), ..flow() };
        scene.set_style(node, style);
        scene.set_input(node, pressable(Focus::Stop, false));
        scene.set_states(node, lit(&rest, rest.clone(), Some(PRESS)));
        let glyph_node = scene.add(node, icon);
        sized(scene, glyph_node, side);
        let text = scene.add(node, plain_text());
        scene.set_style(text, flow());
        let veil = scene.add(node, Content::Box(plate(DIM, None, RADIUS_UI)));
        let filled = Edges::all(Dim::Px(0.0));
        scene.set_style(veil, Style { position: Position::Absolute, inset: filled, ..Style::default() });
        scene.set_input(veil, Input { hit: Hit::None, ..Input::default() });
        scene.set(veil, Property::Opacity, 0.0);
        let button = LinkButton { node, text, veil, url, key };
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
// name and version, a slot for the update line, and a row whose first slot is the update action.

pub struct AboutHero {
    pub node: NodeId,
    pub status: NodeId,
    pub actions: NodeId,
    version: NodeId,
    links: [LinkButton; 2],
}

impl AboutHero {
    // Builds the launcher's banner with its art, icon, name, version slot, update slot and link buttons.
    pub fn plant(cx: &mut Cx, parent: NodeId) -> Option<AboutHero> {
        let scene = cx.scene()?;
        let node = scene.add(parent, banner_look());
        let style = Style {
            wrap: true,
            align: Align::End,
            justify: Align::Between,
            gap: (28.0, 12.0),
            padding: Edges::all(23.0),
            min: (Dim::Auto, Dim::Px(176.0)),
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
            Style { size: (Dim::Px(72.0), Dim::Px(72.0)), padding: Edges::all(6.0), shrink: 0.0, ..flow() },
        );
        halo(scene, frame, 16.0, white(0.12));
        if let Some(source) = assets::source("/icons/app.png") {
            let picture = scene.add(frame, Content::Image(ImageLook { fit: Fit::Contain, ..ImageLook::of(source) }));
            scene.set_style(picture, Style { grow: 1.0, ..flow() });
        }
        let words = scene.add(left, Content::Group);
        scene.set_style(words, Style { direction: Direction::Column, min: (Dim::Px(0.0), Dim::Auto), ..flow() });
        let mut title = label(BRAND, super::display(28.0, 600), white(1.0));
        (title.line_height, title.tracking_em) = (peebify_ui::text::LineHeight::Times(1.15), -0.01);
        let name = scene.add(words, Content::Text(title));
        scene.set_style(name, flow());
        let version = scene.add(words, plain_text());
        let status = scene.add(words, Content::Group);
        scene.set_style(status, Style { direction: Direction::Column, ..flow() });
        let actions = scene.add(node, Content::Group);
        scene.set_style(actions, Style { wrap: true, gap: (10.0, 10.0), ..flow() });
        let discord = LinkButton::plant(
            scene,
            actions,
            mark(BRAND_DISCORD, ON_ACCENT),
            16.0,
            "settings.about.discord",
            PEEBIFY_DISCORD_URL,
        );
        let globe = Content::Path(glyph(GLOBE, ON_ACCENT));
        let website = LinkButton::plant(scene, actions, globe, 15.0, "settings.about.website", PEEBIFY_SITE_URL);
        let mut hero = AboutHero { node, status, actions, version, links: [discord, website] };
        hero.update(cx);
        Some(hero)
    }

    // Shows the current version line, hidden while the version is unknown, and relabels the links.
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
        for link in &self.links {
            link.dress(scene);
        }
    }

    // Dims a link button on hover and opens its website when one is pressed.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        if let Event::Hover { node, on } = event {
            if let (Some(link), Some(scene)) = (self.links.iter().find(|link| link.node == *node), cx.scene()) {
                link.hover(scene, *on);
            }
        }
        let Some(url) = self.links.iter().find(|link| activated(cx, link.node, event)).map(|link| link.url) else {
            return false;
        };
        open_external(cx, url);
        true
    }
}

// ------------ Person Cards ------------
// A maker's avatar (or initial when it will not load), name and Profile button. The card lifts a pixel and brightens
// on hover, and its button brightens with it.

// Returns the Profile button's rest and hover looks, brighter while its card is hovered.
fn profile_looks(card_hovered: bool) -> (BoxLook, BoxLook) {
    let rest = if card_hovered {
        plate(white(0.09), Some((white(0.25), false)), RADIUS_UI)
    } else {
        plate(white(0.05), Some((white(0.15), false)), RADIUS_UI)
    };
    (rest, plate(white(0.12), Some((white(0.3), false)), RADIUS_UI))
}

struct PersonCard {
    node: NodeId,
    avatar: NodeId,
    ring: Option<NodeId>,
    face: NodeId,
    picture: Option<NodeId>,
    button: NodeId,
    text: NodeId,
    person: &'static Person,
}

impl PersonCard {
    // Adds a maker's card with avatar, name and Profile button, using the initial when there is no avatar.
    fn plant(scene: &mut Scene, parent: NodeId, person: &'static Person) -> PersonCard {
        let rest = plate(white(0.05), Some((white(0.08), false)), CARD_RADIUS);
        let hover = plate(white(0.08), Some((white(0.18), false)), CARD_RADIUS);
        let node = scene.add(parent, Content::Box(rest.clone()));
        let padding = Edges { top: 17.0, right: 19.0, bottom: 17.0, left: 19.0 };
        scene.set_style(node, Style { align: Align::Center, gap: (14.0, 0.0), padding, ..flow() });
        scene.set_input(node, Input { hit: Hit::Box, ..Input::default() });
        scene.set_states(node, lit(&rest, hover, None));
        let look = BoxLook { radius: Corners::all(24.0), shadows: vec![LIFT], ..BoxLook::default() };
        let avatar = scene.add(node, Content::Box(look));
        let middle = Align::Center;
        scene.set_style(avatar, Style { size: (Dim::Px(48.0), Dim::Px(48.0)), shrink: 0.0, ..flow() });
        let ring = Some(halo(scene, avatar, 24.0, white(0.14)));
        let face = scene.add(avatar, Content::Group);
        let full = (Dim::Pct(100.0), Dim::Pct(100.0));
        scene.set_style(face, Style { size: full, align: middle, justify: middle, ..flow() });
        scene.set_clip(face, Clip::Rounded(Corners::all(24.0)));
        let picture = assets::source(person.avatar).map(|source| {
            let look = ImageLook { radius: Corners::all(24.0), ..ImageLook::of(source) };
            let picture = scene.add(face, Content::Image(look));
            scene.set_style(picture, Style { size: (Dim::Pct(100.0), Dim::Pct(100.0)), ..flow() });
            picture
        });
        let mut name = label(person.name, super::sans(14.5, 600), white(1.0));
        name.trim = Trim::Ellipsis;
        let named = scene.add(node, Content::Text(name));
        scene.set_style(named, Style { grow: 1.0, basis: Dim::Pct(0.0), min: (Dim::Px(0.0), Dim::Auto), ..flow() });
        let (rest, hover) = profile_looks(false);
        let button = scene.add(node, Content::Box(rest.clone()));
        let padding = Edges { top: 0.0, right: 11.0, bottom: 0.0, left: 11.0 };
        scene.set_style(
            button,
            Style {
                align: Align::Center,
                gap: (7.0, 0.0),
                padding,
                size: (Dim::Auto, Dim::Px(30.0)),
                shrink: 0.0,
                ..flow()
            },
        );
        scene.set_input(button, pressable(Focus::Stop, false));
        scene.set_states(button, lit(&rest, hover, Some(PRESS)));
        let github = scene.add(button, mark(BRAND_GITHUB, white(1.0)));
        sized(scene, github, 14.0);
        let text = scene.add(button, plain_text());
        scene.set_style(text, flow());
        let mut card = PersonCard { node, avatar, ring, face, picture, button, text, person };
        if card.picture.is_none() {
            card.fall_back(scene);
        }
        card.dress(scene);
        card
    }

    // Swaps the avatar picture and ring for the maker's initial on a plain disc.
    fn fall_back(&mut self, scene: &mut Scene) {
        if let Some(picture) = self.picture.take() {
            scene.remove(picture);
        }
        if let Some(ring) = self.ring.take() {
            scene.remove(ring);
        }
        let letter = scene.add(
            self.face,
            Content::Text(label(&initial(self.person.name), super::sans(48.0 * 0.38, 600), white(0.7))),
        );
        scene.set_style(letter, flow());
        scene.set_content(self.avatar, Content::Box(plate(white(0.08), None, 24.0)));
    }

    // Sets the Profile button's label and its accessible name naming the maker.
    fn dress(&self, scene: &mut Scene) {
        scene.set_content(
            self.text,
            Content::Text(label(&t("settings.about.profile"), super::sans(12.5, 500), white(1.0))),
        );
        let name = tv("settings.about.profileOf", &[("name", Arg::Text(self.person.name.to_string()))]);
        scene.set_access(self.button, Access::new(Role::Button, &name));
    }

    // Lifts the card on hover, falls back to the initial when the avatar fails, and opens the GitHub profile.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        match event {
            Event::Hover { node, on } if *node == self.node => {
                if let Some(scene) = cx.scene() {
                    scene.animate(
                        self.node,
                        &[(Property::OffsetY, if *on { -1.0 } else { 0.0 })],
                        assets::css(HOVER_MS),
                    );
                    let (rest, hover) = profile_looks(*on);
                    scene.set_content(self.button, Content::Box(rest.clone()));
                    scene.set_states(self.button, lit(&rest, hover, Some(PRESS)));
                }
                true
            }
            Event::Image { node, ok: false } if self.picture == Some(*node) => {
                if let Some(scene) = cx.scene() {
                    self.fall_back(scene);
                }
                true
            }
            _ if activated(cx, self.button, event) => {
                open_external(cx, &format!("https://github.com/{}", self.person.github));
                true
            }
            _ => false,
        }
    }
}

// ------------ Credits ------------
// Developer, contributors, then the makers of XXMI and of SCSKiller, each with its link and a line about it; the
// pairs sit side by side and stack below 760 px.

pub struct AboutCredits {
    headings: Vec<(NodeId, &'static str)>,
    cards: Vec<PersonCard>,
    grids: Vec<NodeId>,
    projects: Vec<Project>,
}

struct Credit {
    heading: &'static str,
    link: &'static str,
    description: &'static str,
    url: &'static str,
    makers: &'static [Person],
}

const XXMI: Credit = Credit {
    heading: "settings.about.xxmiMakers",
    link: "settings.about.xxmiLink",
    description: "settings.about.xxmiDescription",
    url: XXMI_URL,
    makers: &XXMI_MAKERS,
};

const SCSKILLER: Credit = Credit {
    heading: "settings.about.scsKillerMaker",
    link: "settings.about.scsKillerLink",
    description: "settings.about.scsKillerDescription",
    url: SCSKILLER_URL,
    makers: &SCSKILLER_MAKERS,
};

struct Project {
    credit: &'static Credit,
    aside: NodeId,
    aside_text: NodeId,
    about: NodeId,
}

// Adds a credits section with its heading row and returns the section, heading row and title nodes.
fn section(scene: &mut Scene, parent: NodeId) -> (NodeId, NodeId, NodeId) {
    let node = scene.add(parent, Content::Group);
    scene.set_style(node, Style { direction: Direction::Column, ..flow() });
    let head = scene.add(node, Content::Group);
    let margin = Edges { bottom: Dim::Px(10.0), ..Edges::all(Dim::Px(0.0)) };
    let padding = Edges { left: 4.0, right: 4.0, ..Edges::all(0.0) };
    let style = Style {
        wrap: true,
        align: Align::Baseline,
        justify: Align::Between,
        gap: (16.0, 4.0),
        margin,
        padding,
        ..flow()
    };
    scene.set_style(head, style);
    let title = scene.add(head, plain_text());
    scene.set_style(title, flow());
    (node, head, title)
}

// Adds a grid of maker cards, one column when narrow and two otherwise.
fn grid(scene: &mut Scene, parent: NodeId, narrow: bool) -> NodeId {
    let node = scene.add(parent, Content::Group);
    scene.set_style(node, grid_style(narrow));
    node
}

// Returns the card grid's style, one column when narrow and two otherwise.
fn grid_style(narrow: bool) -> Style {
    let columns = Columns::Count(if narrow { 1 } else { 2 });
    Style { display: peebify_ui::look::Display::Grid, columns, gap: (12.0, 12.0), ..flow() }
}

impl AboutCredits {
    // Tells the page the credits only need redrawing when the language changes.
    pub fn reads() -> Changed {
        Changed::LANGUAGE
    }

    // Builds the developer, contributors, XXMI and SCSKiller sections with their cards and project links.
    pub fn plant(cx: &mut Cx, parent: NodeId, narrow: bool) -> Option<AboutCredits> {
        let scene = cx.scene()?;
        let mut headings = Vec::new();
        let mut cards = Vec::new();
        let (developer, _, title) = section(scene, parent);
        headings.push((title, "settings.about.developer"));
        cards.push(PersonCard::plant(scene, developer, &DEVELOPER));
        let (contributors, _, title) = section(scene, parent);
        headings.push((title, "settings.about.contributors"));
        let first = grid(scene, contributors, narrow);
        cards.extend(CONTRIBUTORS.iter().map(|person| PersonCard::plant(scene, first, person)));
        let mut grids = vec![first];
        let mut projects = Vec::new();
        for credit in [&XXMI, &SCSKILLER] {
            let (makers, head, title) = section(scene, parent);
            headings.push((title, credit.heading));
            let aside = scene.add(head, Content::Group);
            scene.set_style(aside, Style { align: Align::Center, gap: (5.0, 0.0), ..flow() });
            scene.set_input(aside, pressable(Focus::Stop, false));
            let aside_text = scene.add(aside, plain_text());
            scene.set_style(aside_text, flow());
            plant_icon(scene, aside, Icon { shape: ARROW_UP_RIGHT, size: 12.0, spin: false }, white(1.0));
            ink_to(scene, aside, ASIDE_INK, false);
            let about = scene.add(makers, plain_text());
            let margin = Edges { bottom: Dim::Px(12.0), left: Dim::Px(4.0), right: Dim::Px(4.0), top: Dim::Px(0.0) };
            scene.set_style(about, Style { margin, ..flow() });
            let people = grid(scene, makers, narrow);
            cards.extend(credit.makers.iter().map(|person| PersonCard::plant(scene, people, person)));
            grids.push(people);
            projects.push(Project { credit, aside, aside_text, about });
        }
        let credits = AboutCredits { headings, cards, grids, projects };
        credits.dress(scene);
        Some(credits)
    }

    // Redraws every heading, project line and card in the current language.
    pub fn update(&mut self, cx: &mut Cx) {
        if let Some(scene) = cx.scene() {
            self.dress(scene);
        }
    }

    // Switches every card grid between one and two columns for the page width.
    pub fn fit(&mut self, cx: &mut Cx, narrow: bool) {
        if let Some(scene) = cx.scene() {
            for grid in &self.grids {
                scene.set_style(*grid, grid_style(narrow));
            }
        }
    }

    // Handles hover and clicks on the project links and the maker cards, opening the matching website.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        for project in &self.projects {
            if matches!(event, Event::Hover { node, .. } if *node == project.aside) {
                let on = matches!(event, Event::Hover { on: true, .. });
                if let Some(scene) = cx.scene() {
                    ink_to(scene, project.aside, ASIDE_INK, on);
                }
                return true;
            }
            if activated(cx, project.aside, event) {
                open_external(cx, project.credit.url);
                return true;
            }
        }
        self.cards.iter_mut().any(|card| card.event(cx, event))
    }

    // Sets every heading, project link, project description and card label in the current language.
    fn dress(&self, scene: &mut Scene) {
        for (node, key) in &self.headings {
            let mut look = label(&t(key), super::sans(12.0, 600), white(0.55));
            (look.upper, look.tracking_em) = (true, 0.07);
            scene.set_content(*node, Content::Text(look));
        }
        for project in &self.projects {
            let link = t(project.credit.link);
            scene.set_content(project.aside_text, Content::Text(label(&link, super::sans(12.5, 500), white(1.0))));
            scene.set_access(project.aside, Access::new(Role::Link, &link));
            let mut about = label(&t(project.credit.description), super::sans(12.0, 400), white(0.55));
            (about.wrap, about.line_height) = (Some(100_000.0), super::LEADING_SNUG);
            scene.set_content(project.about, Content::Text(about));
        }
        for card in &self.cards {
            card.dress(scene);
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
    // The status the banner shows for each update state, its line and the buttons it offers.

    fn offer(url: &str) -> Option<Offer> {
        let info = UpdateInfo { version: "5.3.3".to_string(), url: url.to_string(), ..UpdateInfo::default() };
        Some(Offer { info, is_downgrade: false })
    }

    #[test]
    fn the_banner_reads_the_update_state() {
        let mut store = LauncherUpdateStore::default();
        assert_eq!(view_status(&store, true), Status::Idle);
        assert_eq!(view_status(&store, false), Status::Off);
        store.offer = offer("");
        assert_eq!(view_status(&store, false), Status::Available);
        store.offer = offer("").map(|offer| Offer { is_downgrade: true, ..offer });
        assert_eq!(view_status(&store, true), Status::Rollback);
        store.status = UpdatePhase::Error;
        assert_eq!(view_status(&store, true), Status::Error);
    }

    #[test]
    fn each_status_has_its_line_and_buttons() {
        let (_, words, tone) = status_line(Status::Available, "5.3.3");
        assert_eq!((words.contains("5.3.3"), tone), (true, white(1.0)));
        assert_eq!(status_line(Status::Error, "").2, RED_300);
        let mut store = LauncherUpdateStore::default();
        assert_eq!(action_props(Status::Idle, &store).label, t("launcherUpdate.checkNow"));
        store.checking = true;
        let checking = action_props(Status::Off, &store);
        assert_eq!((checking.label, checking.disabled), (t("common.checking"), true));
        let retry = action_props(Status::Error, &store);
        assert_eq!((retry.label, retry.disabled, retry.size), (t("launcherUpdate.tryAgain"), true, Size::Sm));
        assert_eq!(notes_props(Status::Available, &store), None, "no page, no What's new");
        store.offer = offer("https://github.com/Peebify-Launcher/peebify-launcher-lite/releases/tag/v5.3.3");
        assert_eq!(notes_props(Status::Available, &store).map(|props| props.label), Some(t("launcherUpdate.whatsNew")));
        assert_eq!(notes_props(Status::Error, &store), None);
        let back = action_props(Status::Rollback, &store);
        assert_eq!((back.label, back.disabled), (t("launcherUpdate.rollBack"), false));
    }

    // ------------ About Credits Tests ------------
    // The makers listed with their built-in avatars, the profile button brightening with its card, the dimmed accent
    // and the stacked grid.

    #[test]
    fn every_maker_has_a_built_in_avatar_and_a_github_name() {
        for person in std::iter::once(&DEVELOPER).chain(&CONTRIBUTORS).chain(&XXMI_MAKERS).chain(&SCSKILLER_MAKERS) {
            assert!(assets::source(person.avatar).is_some(), "{}", person.name);
            assert!(!person.github.is_empty() && !person.github.contains('/'));
        }
        assert_eq!((initial("leotorrez"), initial("")), ("L".to_string(), String::new()));
    }

    #[test]
    fn the_profile_button_brightens_with_its_card_and_the_grid_stacks_when_narrow() {
        let (rest, hover) = profile_looks(false);
        assert_eq!(rest.border.map(|line| line.color), Some(white(0.15)));
        assert_eq!(hover.border.map(|line| line.color), Some(white(0.3)));
        assert_eq!(profile_looks(true).0.fill, Fill::Solid(white(0.09)));
        assert_eq!(grid_style(true).columns, Columns::Count(1));
        assert_eq!(grid_style(false).columns, Columns::Count(2));
        let dimmed = |c: u8| (f32::from(c) * (1.0 - DIM.a)).round() as u8;
        assert_eq!((DIM.r, dimmed(255), dimmed(212), dimmed(ON_ACCENT.b)), (0, 242, 201, 21));
        assert_eq!(BRAND, "Peebify Launcher");
    }
}
