// ------------ Appearance Editors ------------
// The Appearance settings tab's custom sections: the home screen switches beside a preview of the launcher, the
// per-game wallpaper and icon cards with their previews, and the playtime chart colors with a sample chart.

use super::*;

const CARD_RADIUS: f32 = 11.0;
const CARD_PADDING: f32 = 21.0;
const CARD_GAP: f32 = 16.0;
const WALLPAPER_CARD: (f32, f32) = (3.0, 460.0);
const ICON_CARD: (f32, f32) = (2.0, 320.0);
const STAGE: Color = Color { r: 0x0a, g: 0x0e, b: 0x14, a: 1.0 };

// ------------ Shared Rules ------------
// The games the sidebar lists (every game while its list is empty) with the picked one added, the Home screen rows,
// and the heading, card and stage every section's cards are built from.

// Returns the games the sidebar lists, or every main game while that list is empty.
pub(super) fn sidebar_games(stores: &Stores) -> Vec<GameId> {
    if stores.library.visible.is_empty() {
        GameId::BASE.to_vec()
    } else {
        stores.library.visible.clone()
    }
}

// Adds the picked game to the list when it is not already there.
pub(super) fn with_selected(mut games: Vec<GameId>, selected: GameId) -> Vec<GameId> {
    if !games.contains(&selected) {
        games.push(selected);
    }
    games
}

// Returns the Appearance settings that belong to the Home screen group.
pub(super) fn home_rows() -> Vec<&'static Setting> {
    section(SettingsCategory::Appearance).settings.iter().filter(|row| row.group == Some(HOME_GROUP)).collect()
}

// Adds a card's title and description line and returns both nodes.
fn head_lines(scene: &mut Scene, parent: NodeId) -> (NodeId, NodeId) {
    let block = scene.add(parent, Content::Group);
    scene.set_style(block, Style { direction: Direction::Column, ..flow() });
    let title = scene.add(block, plain_text());
    scene.set_style(title, flow());
    let line = scene.add(block, plain_text());
    let margin = Edges { top: Dim::Px(2.0), ..Edges::all(Dim::Px(0.0)) };
    scene.set_style(line, Style { margin, ..flow() });
    (title, line)
}

// Sets a card's title and wrapping description from their language keys.
fn dress_heading(scene: &mut Scene, (title, line): (NodeId, NodeId), words: (&str, &str)) {
    scene.set_content(title, Content::Text(label(&t(words.0), crate::views::sans(14.0, 500), white(1.0))));
    let mut look = label(&t(words.1), crate::views::sans(12.5, 400), white(0.55));
    (look.line_height, look.wrap) = (crate::views::LEADING_SNUG, Some(100_000.0));
    scene.set_content(line, Content::Text(look));
}

// Adds an artwork card that shares its row by the given grow and basis.
pub(super) fn card(scene: &mut Scene, parent: NodeId, grow: f32, basis: f32) -> NodeId {
    let node = scene.add(parent, Content::Box(plate(white(0.05), Some((white(0.08), false)), CARD_RADIUS)));
    let style = Style {
        direction: Direction::Column,
        gap: (0.0, 14.0),
        padding: Edges::all(CARD_PADDING),
        grow,
        basis: Dim::Px(basis),
        min: (Dim::Px(0.0), Dim::Auto),
        ..flow()
    };
    scene.set_style(node, style);
    node
}

// Adds the dark rounded stage a card shows its preview in.
pub(super) fn stage(scene: &mut Scene, parent: NodeId) -> NodeId {
    let node = scene.add(parent, Content::Box(plate(STAGE, Some((white(0.12), false)), RADIUS_UI)));
    scene.set_clip(node, Clip::Rounded(Corners::all(RADIUS_UI)));
    node
}

// Adds a column for a section, or reuses the parent when nothing is drawn.
fn section_node(cx: &mut Cx<'_>, parent: NodeId) -> NodeId {
    match cx.scene() {
        Some(scene) => {
            let node = scene.add(parent, Content::Group);
            scene.set_style(node, Style { direction: Direction::Column, ..flow() });
            node
        }
        None => parent,
    }
}

// ------------ Footer ------------
// The caption under a stage and its two buttons: pick a file, and reset to the default.

struct Footer {
    caption: NodeId,
    pick: ActionButton,
    reset: ActionButton,
}

impl Footer {
    // Adds the caption with its pick file and reset buttons under a stage.
    fn plant(cx: &mut Cx<'_>, parent: NodeId) -> Option<Footer> {
        let scene = cx.scene()?;
        let row = scene.add(parent, Content::Group);
        let wrap = Style { wrap: true, align: Align::Center, justify: Align::Between, gap: (10.0, 10.0), ..flow() };
        scene.set_style(row, wrap);
        let caption = scene.add(row, plain_text());
        scene.set_style(caption, flow());
        let buttons = scene.add(row, Content::Group);
        scene.set_style(buttons, Style { gap: (8.0, 0.0), ..flow() });
        let pick = ActionButton::plant(cx, buttons, ButtonProps::default());
        let reset = ActionButton::plant(cx, buttons, ButtonProps::default());
        Some(Footer { caption, pick, reset })
    }

    // Sets the caption and button labels, with reset only enabled for custom artwork.
    fn dress(&mut self, cx: &mut Cx<'_>, caption: &str, pick: &str, custom: bool) {
        let icon = |shape| Some(Icon { shape, size: 14.0, spin: false });
        self.pick.set(cx, ButtonProps { label: t(pick), icon: icon(FOLDER_OPEN), ..ButtonProps::default() });
        let reset = ButtonProps {
            label: t("common.reset"),
            icon: icon(ROTATE_CCW),
            disabled: !custom,
            ..ButtonProps::default()
        };
        self.reset.set(cx, reset);
        if let Some(scene) = cx.scene() {
            scene.set_content(self.caption, Content::Text(label(caption, crate::views::sans(11.5, 400), white(0.55))));
        }
    }
}

// ------------ Home Screen ------------
// The preview beside the four switches that hide Home's parts.

pub struct HomeScreenGroup {
    pub node: NodeId,
    heading: GroupLabel,
    group: GroupBox,
    preview: HomePreview,
    rows: Vec<SettingRow>,
}

impl HomeScreenGroup {
    // Tells the page the group follows whatever its preview and setting rows read.
    pub fn reads() -> Changed {
        HomePreview::reads() | SettingRow::reads()
    }

    // Builds the Home screen group with its preview on the left and its switches on the right.
    pub fn plant(cx: &mut Cx<'_>, parent: NodeId) -> HomeScreenGroup {
        let node = section_node(cx, parent);
        let heading = GroupLabel::plant(cx, node, LabelProps { label: t(HOME_GROUP), ..LabelProps::default() });
        let group = GroupBox::plant(cx, node, BoxProps::default());
        let (left, right) = match cx.scene() {
            Some(scene) => {
                let row = Style { wrap: true, align: Align::Stretch, padding: Edges::all(1.0), ..flow() };
                scene.set_style(group.node, row);
                let left = scene.add(group.node, Content::Group);
                let column = Style {
                    direction: Direction::Column,
                    gap: (0.0, 10.0),
                    padding: Edges::all(20.0),
                    shrink: 0.0,
                    ..flow()
                };
                scene.set_style(left, column);
                let right = scene.add(group.node, Content::Group);
                let fill = Style {
                    direction: Direction::Column,
                    grow: 1.0,
                    basis: Dim::Px(420.0),
                    min: (Dim::Px(0.0), Dim::Auto),
                    ..flow()
                };
                scene.set_style(right, fill);
                (left, right)
            }
            None => (group.node, group.node),
        };
        let game = cx.stores.session.settings_game;
        let preview = HomePreview::plant(cx, left, game);
        let rows = home_rows().into_iter().map(|row| SettingRow::plant(cx, right, row)).collect();
        HomeScreenGroup { node, heading, group, preview, rows }
    }

    // Refreshes the heading, the preview for the picked game and every switch row.
    pub fn update(&mut self, cx: &mut Cx<'_>, _changed: Changed) {
        self.heading.set(cx, LabelProps { label: t(HOME_GROUP), ..LabelProps::default() });
        self.preview.update(cx, cx.stores.session.settings_game);
        for row in &mut self.rows {
            row.update(cx);
        }
    }

    // Passes the event to the preview and every row, telling whether any took it.
    pub fn event(&mut self, cx: &mut Cx<'_>, event: &Event) -> bool {
        let mut took = self.preview.event(cx, event);
        for row in &mut self.rows {
            took |= row.event(cx, event);
        }
        took
    }

    // Removes the preview, the group box and the section.
    pub fn remove(self, cx: &mut Cx<'_>) {
        self.preview.remove(cx);
        self.group.remove(cx);
        cx.drop_node(self.node);
    }
}

// ------------ Game Artwork ------------
// The game picker (the sidebar's games as tiles), then the wallpaper card and the icon card for the picked game.

struct PickerTile {
    id: GameId,
    hint: Hint,
    button: NodeId,
    image: NodeId,
    face: Option<NodeId>,
    source: Option<Source>,
    active: Option<bool>,
}

// Returns a game tile's look: ringed when picked, faintly lit on hover, clear otherwise.
fn tile_box(active: bool, hovered: bool) -> BoxLook {
    match (active, hovered) {
        (true, _) => plate(white(0.12), Some((white(0.6), false)), RADIUS_UI),
        (false, true) => plate(white(0.06), Some((white(0.2), false)), RADIUS_UI),
        (false, false) => plate(white(0.0), Some((white(0.0), false)), RADIUS_UI),
    }
}

impl PickerTile {
    // Adds a game tile with its name as a hint below it and an empty icon slot.
    fn plant(cx: &mut Cx<'_>, parent: NodeId, id: GameId) -> Option<PickerTile> {
        let tip = HintProps { tip: Some(game(id).name.to_string()), placement: Placement::Bottom, wrap: None };
        let mut hint = Hint::plant(cx, parent, tip);
        let scene = cx.scene()?;
        scene.set_style(hint.node, Style { shrink: 0.0, ..flow() });
        let button = scene.add(hint.node, Content::Box(tile_box(false, false)));
        let middle = Align::Center;
        scene.set_style(
            button,
            Style { size: (Dim::Px(42.0), Dim::Px(42.0)), align: middle, justify: middle, ..flow() },
        );
        scene.set_input(button, pressable(Focus::Stop, false));
        let image = scene.add(button, Content::Group);
        scene.set_style(image, Style { size: (Dim::Px(30.0), Dim::Px(30.0)), ..flow() });
        scene.set_input(image, Input { hit: Hit::None, ..Input::default() });
        hint.focus_with(button);
        Some(PickerTile { id, hint, button, image, face: None, source: None, active: None })
    }

    // Swaps the tile's icon when it changes and updates its picked look, dimness and access state.
    fn dress(&mut self, scene: &mut Scene, active: bool, source: Option<Source>) {
        if source != self.source {
            if let Some(face) = self.face.take() {
                scene.remove(face);
            }
            self.face = source.clone().map(|source| {
                let radius = Corners::all(RADIUS_KEY_IMAGE);
                let look = ImageLook { fit: Fit::Cover, radius, ..ImageLook::of(source) };
                let face = scene.add(self.image, Content::Image(look));
                scene.set_style(face, Style { size: (Dim::Px(30.0), Dim::Px(30.0)), shrink: 0.0, ..flow() });
                scene.set_input(face, Input { hit: Hit::None, ..Input::default() });
                face
            });
            self.source = source;
        }
        if self.active == Some(active) {
            return;
        }
        self.active = Some(active);
        let rest = tile_box(active, false);
        let hover = if active { rest.clone() } else { tile_box(false, true) };
        scene.set_content(self.button, Content::Box(rest.clone()));
        scene.set_states(self.button, lit(&rest, hover, None));
        let name = game(self.id).name;
        scene.set_access(self.button, Access { selected: Some(active), ..Access::new(Role::Toggle, name) });
        scene.set(self.button, Property::Opacity, if active { 1.0 } else { 0.6 });
    }
}

const RADIUS_KEY_IMAGE: f32 = 7.0;

struct Picker {
    node: NodeId,
    tiles: Vec<PickerTile>,
}

impl Picker {
    // Adds the horizontally scrolling row the game tiles sit in.
    fn plant(cx: &mut Cx<'_>, parent: NodeId) -> Picker {
        let node = match cx.scene() {
            Some(scene) => {
                let look = ScrollLook { axis: Axis::Horizontal, bar: Bar::Always(8.0), fade: 0.0, contain: false };
                let scroll = scene.add(parent, Content::Scroll(look));
                let margin = Edges { bottom: Dim::Px(12.0), ..Edges::all(Dim::Px(0.0)) };
                scene.set_style(scroll, Style { margin, ..flow() });
                let row = scene.add(scroll, Content::Group);
                scene.set_style(row, Style { gap: (6.0, 0.0), padding: Edges::all(3.0), ..flow() });
                row
            }
            None => parent,
        };
        Picker { node, tiles: Vec::new() }
    }

    // Rebuilds the tiles when the listed games change and marks the picked game with its icon.
    fn update(&mut self, cx: &mut Cx<'_>, selected: GameId) {
        let listed = with_selected(sidebar_games(cx.stores), selected);
        if listed.iter().ne(self.tiles.iter().map(|tile| &tile.id)) {
            for tile in self.tiles.drain(..) {
                tile.hint.remove(cx);
            }
            for id in &listed {
                if let Some(tile) = PickerTile::plant(cx, self.node, *id) {
                    self.tiles.push(tile);
                }
            }
        }
        let sources: Vec<Option<Source>> =
            self.tiles.iter().map(|tile| icon_src_for(tile.id, &cx.stores.customization.game_icons)).collect();
        if let Some(scene) = cx.scene() {
            scene.set_access(self.node, Access::new(Role::Group, &t("settings.appearance.chooseGame")));
            for (tile, source) in self.tiles.iter_mut().zip(sources) {
                tile.dress(scene, tile.id == selected, source);
            }
        }
    }

    // Brightens unpicked tiles on hover and returns the game whose tile was pressed.
    fn event(&mut self, cx: &mut Cx<'_>, event: &Event) -> Option<GameId> {
        let mut picked = None;
        for tile in &mut self.tiles {
            tile.hint.event(cx, event);
            if let (Event::Hover { node, on }, Some(false)) = (event, tile.active) {
                if let (true, Some(scene)) = (*node == tile.button, cx.scene()) {
                    ink_to(scene, tile.button, Ink { rest: white(0.6), hover: white(1.0) }, *on);
                }
            }
            if activated(cx, tile.button, event) {
                picked = Some(tile.id);
            }
        }
        picked
    }
}

// Returns the crossfade settings for a stage's media, playing or still.
fn media(src: MediaSrc, playing: bool, takes_failures: bool) -> CrossfadeProps {
    CrossfadeProps { src, playing, instant: false, wave: None, mask: None, takes_failures, at: None, quick: false }
}

struct WallpaperCard {
    heading: (NodeId, NodeId),
    media: CrossfadeMedia,
    tag: StageTag,
    footer: Footer,
}

struct IconCard {
    heading: (NodeId, NodeId),
    stage: IconStage,
    icon: CrossfadeMedia,
    failed: Vec<MediaSrc>,
    footer: Footer,
}

// Returns the game's wallpaper, whether it may play now, and whether it is custom.
pub(super) fn wallpaper_shown(stores: &Stores, id: GameId) -> (MediaSrc, bool, bool) {
    let animated = stores.settings.value("animatedWallpaper") != "false";
    let slice = stores.customization.wallpaper.get(&id);
    let src = wallpaper_for(id, slice, stores.remote.media.get(&id), animated);
    let running = !stores.games.running.is_empty();
    let playing = !stores.ui.power_save && (stores.ui.focused || !running);
    (src, playing, slice.is_some_and(|slice| slice.kind == MediaType::Custom))
}

// Returns the game's custom icon unless it failed, else its built-in icon, else its gradient.
fn icon_shown(stores: &Stores, id: GameId, failed: &[MediaSrc]) -> MediaSrc {
    let custom = icon_src_for(id, &stores.customization.game_icons).map(MediaSrc::Image);
    let fallback = assets::source(game(id).icon).map(MediaSrc::Image);
    custom.filter(|src| !failed.contains(src)).or(fallback).unwrap_or_else(|| {
        let shown = game(id);
        MediaSrc::Gradient { wash: shown.wallpaper_fallback.wash(), glow: shown.wallpaper_fallback.glow() }
    })
}

// ------------ Artwork Pictures ------------
// The sizes the preload warms: both cards share the column by grow when they fit, else each takes it.
// The icon stage matches the wallpaper height, never under its least; a moving wallpaper warms by its first frame.

// Returns the wallpaper and icon stage sizes for a settings column of the given width.
pub(super) fn stage_sizes(column: f32) -> ((f32, f32), (f32, f32)) {
    let inner = |width: f32| (width - CARD_PADDING * 2.0).max(0.0);
    let spare = column - WALLPAPER_CARD.1 - ICON_CARD.1 - CARD_GAP;
    if spare < 0.0 {
        let width = inner(column);
        return ((width, width * 9.0 / 16.0), (width, ICON_STAGE_MIN));
    }
    let share = |(grow, basis): (f32, f32)| inner(basis + spare * grow / (WALLPAPER_CARD.0 + ICON_CARD.0));
    let wallpaper = share(WALLPAPER_CARD);
    let tall = wallpaper * 9.0 / 16.0;
    ((wallpaper, tall), (share(ICON_CARD), tall.max(ICON_STAGE_MIN)))
}

// Lists the pictures the artwork cards show for a game with the sizes they are drawn at.
pub fn artwork_pictures(stores: &Stores, id: GameId, column: f32) -> Vec<(ImageLook, (f32, f32))> {
    let (wallpaper, icon_stage) = stage_sizes(column);
    let shown = [
        (wallpaper_shown(stores, id).0, wallpaper),
        (still_of(id, stores), icon_stage),
        (icon_shown(stores, id, &[]), (ICON_SIDE, ICON_SIDE)),
    ];
    shown.into_iter().filter_map(|(src, area)| media_look(&src).map(|look| (look, area))).collect()
}

// Builds the wallpaper card with its heading, widescreen stage, tag and footer.
fn plant_wallpaper(cx: &mut Cx<'_>, row: NodeId) -> Option<WallpaperCard> {
    let id = cx.stores.session.settings_game;
    let (src, playing, _) = wallpaper_shown(cx.stores, id);
    let scene = cx.scene()?;
    let body = card(scene, row, WALLPAPER_CARD.0, WALLPAPER_CARD.1);
    let heading = head_lines(scene, body);
    let stage_node = stage(scene, body);
    scene.set_style(stage_node, Style { aspect: Some(16.0 / 9.0), ..flow() });
    let media_node = CrossfadeMedia::plant(cx, stage_node, media(src, playing, false));
    let tag = StageTag::plant(cx.scene()?, stage_node, false);
    let footer = Footer::plant(cx, body)?;
    Some(WallpaperCard { heading, media: media_node, tag, footer })
}

// Builds the icon card with its heading, icon stage and footer.
fn plant_icon_card(cx: &mut Cx<'_>, row: NodeId) -> Option<IconCard> {
    let id = cx.stores.session.settings_game;
    let (src, still) = (icon_shown(cx.stores, id, &[]), still_of(id, cx.stores));
    let scene = cx.scene()?;
    let body = card(scene, row, ICON_CARD.0, ICON_CARD.1);
    let heading = head_lines(scene, body);
    let stage = IconStage::plant(cx, body, still)?;
    let icon = CrossfadeMedia::plant(cx, stage.holder, media(src, false, true));
    let footer = Footer::plant(cx, body)?;
    Some(IconCard { heading, stage, icon, failed: Vec::new(), footer })
}

pub struct GameArtwork {
    pub node: NodeId,
    heading: GroupLabel,
    picker: Picker,
    cards: Option<(WallpaperCard, IconCard)>,
}

impl GameArtwork {
    // Tells the page which store changes the artwork section follows.
    pub fn reads() -> Changed {
        Changed::SESSION
            | Changed::CUSTOMIZATION
            | Changed::REMOTE
            | Changed::LIBRARY
            | Changed::SETTINGS
            | Changed::GAMES
            | Changed::UI
            | Changed::LANGUAGE
    }

    // Builds the artwork section with its heading, game picker and both cards for the picked game.
    pub fn plant(cx: &mut Cx<'_>, parent: NodeId) -> GameArtwork {
        let node = section_node(cx, parent);
        let heading = GroupLabel::plant(cx, node, LabelProps::default());
        let picker = Picker::plant(cx, node);
        let row = cx.scene().map(|scene| {
            let row = scene.add(node, Content::Group);
            scene.set_style(row, Style { wrap: true, align: Align::Stretch, gap: (CARD_GAP, CARD_GAP), ..flow() });
            row
        });
        let cards = row.and_then(|row| plant_wallpaper(cx, row).zip(plant_icon_card(cx, row)));
        let mut artwork = GameArtwork { node, heading, picker, cards };
        artwork.update(cx, Changed::NONE);
        artwork
    }

    // Refreshes the heading, the picker and both cards for the picked game.
    pub fn update(&mut self, cx: &mut Cx<'_>, _changed: Changed) {
        let id = cx.stores.session.settings_game;
        let words = format!("{} · {}", t("settings.appearance.wallpaperAndIcon"), game(id).name);
        self.heading.set(cx, LabelProps { label: words, ..LabelProps::default() });
        self.picker.update(cx, id);
        self.update_wallpaper(cx, id);
        self.update_icon(cx, id);
    }

    // Shows the game's wallpaper with its caption, heading and custom tag.
    fn update_wallpaper(&mut self, cx: &mut Cx<'_>, id: GameId) {
        let Some((card, _)) = self.cards.as_mut() else {
            return;
        };
        let (src, playing, custom) = wallpaper_shown(cx.stores, id);
        card.media.set(cx, media(src, playing, false));
        let name = [("game", Arg::Text(game(id).name.to_string()))];
        let key =
            if custom { "settings.appearance.customWallpaperFor" } else { "settings.appearance.defaultWallpaperFor" };
        card.footer.dress(cx, &tv(key, &name), "settings.appearance.selectFile", custom);
        if let Some(scene) = cx.scene() {
            let words = ("settings.appearance.wallpaper", "settings.appearance.customWallpaperDescription");
            dress_heading(scene, card.heading, words);
            card.tag.dress(scene, custom);
        }
    }

    // Shows the game's icon on its stage with the rail of nearby games, caption and heading.
    fn update_icon(&mut self, cx: &mut Cx<'_>, id: GameId) {
        let Some((_, card)) = self.cards.as_mut() else {
            return;
        };
        let src = icon_shown(cx.stores, id, &card.failed);
        card.icon.set(cx, media(src, false, true));
        let custom = cx.stores.customization.game_icons.get(&id).is_some_and(|slice| slice.kind == MediaType::Custom);
        let caption = t(if custom { "settings.appearance.customIcon" } else { "settings.appearance.defaultIcon" });
        card.footer.dress(cx, &caption, "settings.appearance.selectIcon", custom);
        let still = still_of(id, cx.stores);
        let listed = with_selected(sidebar_games(cx.stores), id);
        let icons = &cx.stores.customization.game_icons;
        let rail: Vec<(GameId, bool, Option<Source>)> = rail_window(&listed, id)
            .into_iter()
            .map(|shown| (shown, shown == id, icon_src_for(shown, icons)))
            .collect();
        card.stage.dress(cx, still, rail, game(id).name, custom);
        let Some(scene) = cx.scene() else {
            return;
        };
        dress_heading(scene, card.heading, ("settings.appearance.gameIcon", "settings.appearance.gameIconDescription"));
    }

    // Handles picking a game, failed icons, and the pick and reset buttons of both cards.
    pub fn event(&mut self, cx: &mut Cx<'_>, event: &Event) -> bool {
        let id = cx.stores.session.settings_game;
        if let Some(picked) = self.picker.event(cx, event) {
            set_settings_game(cx.stores, picked);
            return true;
        }
        let Some((wallpaper, icon)) = self.cards.as_mut() else {
            return false;
        };
        if wallpaper.media.event(cx, event).is_some() || icon.stage.event(cx, event) {
            return true;
        }
        match icon.icon.event(cx, event) {
            Some(MediaOut::Failed(src)) => {
                icon.failed.push(src);
                self.update_icon(cx, id);
                return true;
            }
            Some(MediaOut::Ready) => return true,
            None => {}
        }
        if wallpaper.footer.pick.event(cx, event).is_some() {
            select_wallpaper_file(cx, move |cx, _, path| {
                if let Some(path) = path {
                    set_wallpaper(cx, id, MediaSlice { kind: MediaType::Custom, path: Some(path) });
                }
            });
            return true;
        }
        if wallpaper.footer.reset.event(cx, event).is_some() {
            set_wallpaper(cx, id, MediaSlice::default());
            return true;
        }
        if icon.footer.pick.event(cx, event).is_some() {
            select_game_icon_file(cx, move |cx, _, path| {
                if let Some(path) = path {
                    set_game_icon(cx, id, MediaSlice { kind: MediaType::Custom, path: Some(path) });
                }
            });
            return true;
        }
        if icon.footer.reset.event(cx, event).is_some() {
            set_game_icon(cx, id, MediaSlice::default());
            return true;
        }
        false
    }

    // Removes both cards' media, the picker hints and the section.
    pub fn remove(self, cx: &mut Cx<'_>) {
        if let Some((wallpaper, icon)) = self.cards {
            wallpaper.media.remove(cx);
            icon.icon.remove(cx);
            icon.stage.remove(cx);
        }
        for tile in self.picker.tiles {
            tile.hint.remove(cx);
        }
        cx.drop_node(self.node);
    }
}

// ------------ Game Colors ------------
// The Appearance tab's playtime chart colours: a sample week of play in the sidebar games' colours, whose bars fade to
// a new colour, beside one row per game with its colour as text, a swatch for the colour picker and a reset.

const SAMPLE_WEEK_MINUTES: [&[f32]; 7] = [
    &[46.0, 22.0],
    &[30.0, 34.0, 12.0],
    &[40.0, 18.0],
    &[58.0, 18.0],
    &[26.0, 20.0, 16.0],
    &[48.0, 28.0, 10.0],
    &[44.0, 36.0],
];
const EXTRA_PRESETS: [&str; 4] = ["#ffffff", "#f472b6", "#34d399", "#60a5fa"];
const RESET_INK: Ink = Ink { rest: white(0.6), hover: white(1.0) };
const SWATCH_HOVER: f32 = 1.06;
const SWATCH_PRESS: f32 = 0.96;
const BAR_FADE_MS: u32 = 200;

// ------------ Colour Rules ------------
// A game's chart colour as text, the presets the colour picker offers and the weekday names under the sample chart.

// Writes a color as a lower case six digit hex code with its hash.
pub(super) fn hex(color: Color) -> String {
    format!("#{:02x}{:02x}{:02x}", color.r, color.g, color.b)
}

// Returns the game's chart color as hex, its custom one when valid, else its own.
pub(super) fn color_text(id: GameId, overrides: &HashMap<GameId, String>) -> String {
    let custom = overrides.get(&id).map(String::as_str);
    match custom.filter(|custom| is_game_color(Some(custom))) {
        Some(custom) => custom.to_string(),
        None => hex(game_color(id.as_str(), None)),
    }
}

// Returns up to sixteen distinct preset colors: every game's own, then a few extras.
pub(super) fn color_presets() -> Vec<String> {
    let mut presets: Vec<String> = Vec::new();
    for color in GAMES.iter().map(|shown| hex(shown.color)).chain(EXTRA_PRESETS.map(str::to_string)) {
        if !presets.contains(&color) {
            presets.push(color);
        }
    }
    presets.truncate(16);
    presets
}

// Returns the seven weekday names, Monday first, in the user's date format.
fn weekday_labels() -> Vec<String> {
    let parts = DateParts { weekday: true, day: false, month: false, year: false };
    (1..=7)
        .map(|day| {
            let noon = crate::backend::local_timestamp(jiff::civil::datetime(2024, 1, day, 12, 0, 0, 0));
            noon.map(|at| fmt_date(at.as_millisecond() as f64, parts)).unwrap_or_default()
        })
        .collect()
}

// ------------ Rows And Chart ------------
// A sample week of play drawn in the sidebar games' colours beside one row per game: its colour as text, a swatch
// that opens the colour picker, and a reset that rests until the colour is custom.

struct ColorRow {
    id: GameId,
    node: NodeId,
    image: NodeId,
    face: Option<NodeId>,
    source: Option<Source>,
    name: NodeId,
    value: NodeId,
    swatch: NodeId,
    hint: Hint,
    reset: NodeId,
    reset_icon: NodeId,
    popover: Option<ColorPopover>,
    drawn: Option<(String, bool, bool)>,
    reset_hovered: bool,
}

// Returns the swatch's look in the given color, ringed while its picker is open.
fn swatch_look(value: &str, open: bool) -> BoxLook {
    let color = crate::views::menus::color_of(value);
    let border = if open { white(0.7) } else { white(0.15) };
    let mut look = plate(color, Some((border, false)), RADIUS_SMALL);
    if open {
        look.shadows = vec![Shadow { dx: 0.0, dy: 0.0, blur: 0.0, spread: 2.0, color: white(0.25), inset: false }];
    }
    look
}

impl ColorRow {
    // Adds a game's color row with its icon slot, name, hex text, swatch and reset button.
    fn plant(cx: &mut Cx<'_>, parent: NodeId, id: GameId) -> Option<ColorRow> {
        let scene = cx.scene()?;
        let node = scene.add(parent, Content::Box(plate(white(0.0), None, RADIUS_TILE)));
        let padding = Edges { top: 7.0, right: 8.0, bottom: 7.0, left: 8.0 };
        scene.set_style(node, Style { align: Align::Center, gap: (12.0, 0.0), padding, ..flow() });
        let image = scene.add(node, Content::Group);
        scene.set_style(image, Style { size: (Dim::Px(22.0), Dim::Px(22.0)), shrink: 0.0, ..flow() });
        let name = scene.add(node, plain_text());
        scene.set_style(name, Style { grow: 1.0, min: (Dim::Px(0.0), Dim::Auto), ..flow() });
        let value = scene.add(node, plain_text());
        scene.set_style(value, Style { shrink: 0.0, ..flow() });
        let swatch = scene.add(node, Content::Box(swatch_look("#888888", false)));
        scene.set_style(swatch, Style { size: (Dim::Px(34.0), Dim::Px(24.0)), shrink: 0.0, ..flow() });
        scene.set_input(swatch, pressable(Focus::Stop, false));
        let mut hint = Hint::plant(cx, node, HintProps { placement: Placement::Left, ..HintProps::default() });
        let scene = cx.scene()?;
        scene.set_style(hint.node, Style { shrink: 0.0, ..flow() });
        let reset = scene.add(hint.node, Content::Box(plate(white(0.04), Some((white(0.08), false)), RADIUS_SMALL)));
        let (side, middle) = ((Dim::Px(24.0), Dim::Px(24.0)), Align::Center);
        scene.set_style(reset, Style { size: side, align: middle, justify: middle, ..flow() });
        let reset_icon = plant_icon(scene, reset, Icon { shape: ROTATE_CCW, size: 12.0, spin: false }, white(1.0));
        scene.set_input(reset_icon, Input { hit: Hit::None, ..Input::default() });
        hint.focus_with(reset);
        let row = ColorRow {
            id,
            node,
            image,
            face: None,
            source: None,
            name,
            value,
            swatch,
            hint,
            reset,
            reset_icon,
            popover: None,
            drawn: None,
            reset_hovered: false,
        };
        Some(row)
    }

    // Refreshes the row's icon, hex text, swatch and reset, redrawing only what changed.
    fn dress(&mut self, cx: &mut Cx<'_>, value: String, custom: bool) {
        let source = icon_src_for(self.id, &cx.stores.customization.game_icons);
        let open = self.popover.as_ref().is_some_and(|popover| !popover.closing());
        let name = game(self.id).name;
        let named = [("game", Arg::Text(name.to_string()))];
        let tip = custom.then(|| tv("settings.appearance.resetColorTip", &named));
        self.hint.set(cx, HintProps { tip, placement: Placement::Left, wrap: None });
        if let Some(popover) = self.popover.as_mut() {
            let label = tv("settings.appearance.colorFor", &named);
            popover.set(cx, ColorProps { anchor: self.swatch, value: value.clone(), presets: color_presets(), label });
        }
        let Some(scene) = cx.scene() else {
            return;
        };
        if source != self.source {
            if let Some(face) = self.face.take() {
                scene.remove(face);
            }
            self.face = source.clone().map(|source| {
                let look = ImageLook { radius: Corners::all(RADIUS_TINY), ..ImageLook::of(source) };
                let face = scene.add(self.image, Content::Image(look));
                scene.set_style(face, Style { size: (Dim::Px(22.0), Dim::Px(22.0)), shrink: 0.0, ..flow() });
                scene.set_input(face, Input { hit: Hit::None, ..Input::default() });
                face
            });
            self.source = source;
        }
        let drawn = (value.clone(), custom, open);
        if self.drawn.as_ref() == Some(&drawn) {
            return;
        }
        let rest = plate(white(if open { 0.04 } else { 0.0 }), None, RADIUS_TILE);
        scene.set_content(self.node, Content::Box(rest.clone()));
        scene.set_states(self.node, lit(&rest, plate(white(0.04), None, RADIUS_TILE), None));
        let mut words = label(name, crate::views::sans(13.0, 400), white(0.8));
        words.trim = Trim::Ellipsis;
        scene.set_content(self.name, Content::Text(words));
        let mut code = label(&value, crate::views::tailwind_mono(11.5, 400), white(0.55));
        code.upper = true;
        scene.set_content(self.value, Content::Text(code));
        let swatch = swatch_look(&value, open);
        scene.set_content(self.swatch, Content::Box(swatch.clone()));
        scene.set_states(self.swatch, lit(&swatch, swatch.clone(), Some(SWATCH_PRESS / SWATCH_HOVER)));
        let change = tv("settings.appearance.changeColor", &named);
        scene.set_access(self.swatch, Access { expanded: Some(open), ..Access::new(Role::Button, &change) });
        let input = pressable(Focus::Stop, !custom);
        scene.set_input(self.reset, Input { disabled: false, inert: !custom, ..input });
        scene.set_access(self.reset, Access::new(Role::Button, &tv("settings.appearance.resetColor", &named)));
        scene.set(self.reset, Property::Opacity, if custom { 1.0 } else { 0.25 });
        self.drawn = Some(drawn);
        self.shade(scene);
    }

    // Brightens the reset button and its icon while hovered.
    fn shade(&self, scene: &mut Scene) {
        let hovered = self.reset_hovered;
        let fill = if hovered { white(0.1) } else { white(0.04) };
        scene.set_content(self.reset, Content::Box(plate(fill, Some((white(0.08), false)), RADIUS_SMALL)));
        ink_to(scene, self.reset_icon, RESET_INK, hovered);
    }

    // Opens or closes the color picker, saves picked colors, and resets to the game's own color.
    fn event(&mut self, cx: &mut Cx<'_>, event: &Event) -> bool {
        if let Some(popover) = self.popover.as_mut() {
            match popover.event(cx, event) {
                Some(ColorOut::Changed(hex)) => {
                    set_playtime_color(cx, self.id, Some(&hex));
                    return true;
                }
                Some(ColorOut::Closed) => {
                    self.relook(cx);
                    return true;
                }
                Some(ColorOut::Gone) => {
                    self.popover = None;
                    self.relook(cx);
                    return true;
                }
                None => {}
            }
        }
        self.hint.event(cx, event);
        if let (Event::Hover { node, on }, Some(scene)) = (event, cx.scene()) {
            if *node == self.reset {
                self.reset_hovered = *on;
                self.shade(scene);
            }
            if *node == self.swatch {
                scene.animate(self.swatch, &[(Property::Scale, if *on { SWATCH_HOVER } else { 1.0 })], css(HOVER_MS));
            }
        }
        if activated(cx, self.swatch, event) {
            match self.popover.as_mut() {
                Some(popover) if !popover.closing() => popover.close(cx),
                Some(_) => {}
                None => {
                    let value = self.drawn.as_ref().map(|drawn| drawn.0.clone()).unwrap_or_default();
                    let label =
                        tv("settings.appearance.colorFor", &[("game", Arg::Text(game(self.id).name.to_string()))]);
                    let props = ColorProps { anchor: self.swatch, value, presets: color_presets(), label };
                    self.popover = ColorPopover::open(cx, props);
                }
            }
            self.relook(cx);
            return true;
        }
        let custom = self.drawn.as_ref().is_some_and(|drawn| drawn.1);
        if custom && activated(cx, self.reset, event) {
            set_playtime_color(cx, self.id, None);
            return true;
        }
        false
    }

    // Redraws the row with its current color, for when the picker opens or closes.
    fn relook(&mut self, cx: &mut Cx<'_>) {
        if let Some((value, custom, _)) = self.drawn.take() {
            self.dress(cx, value, custom);
        }
    }

    // Removes the row with its picker and hint.
    fn remove(self, cx: &mut Cx<'_>) {
        if let Some(popover) = self.popover {
            popover.remove(cx);
        }
        self.hint.remove(cx);
        cx.drop_node(self.node);
    }
}

pub struct GameColorsCard {
    pub node: NodeId,
    heading: GroupLabel,
    title: (NodeId, NodeId),
    chart: NodeId,
    pieces: Vec<Piece>,
    days: Vec<NodeId>,
    grid: NodeId,
    rows: Vec<ColorRow>,
}

struct Piece {
    slot: usize,
    base: NodeId,
    fresh: NodeId,
    color: Option<Color>,
}

impl Piece {
    // Adds one bar piece of the sample chart at the given height, still uncolored.
    fn plant(scene: &mut Scene, column: NodeId, slot: usize, minutes: f32) -> Piece {
        let base = scene.add(column, Content::Box(plate(white(0.0), None, 3.0)));
        scene.set_style(base, Style { size: (Dim::Auto, Dim::Px(minutes)), shrink: 0.0, ..flow() });
        let fresh = scene.add(base, Content::Box(plate(white(0.0), None, 3.0)));
        let cover = Style { position: Position::Absolute, inset: Edges::all(Dim::Px(0.0)), ..Style::default() };
        scene.set_style(fresh, cover);
        Piece { slot, base, fresh, color: None }
    }

    // Colors the bar piece, fading the new color in over the old one after the first time.
    fn tint(&mut self, scene: &mut Scene, color: Color) {
        match self.color.replace(color) {
            Some(was) if was == color => {}
            Some(was) => {
                scene.set_content(self.base, Content::Box(plate(was, None, 3.0)));
                scene.set_content(self.fresh, Content::Box(plate(color, None, 3.0)));
                scene.set(self.fresh, Property::Opacity, 0.0);
                scene.animate(self.fresh, &[(Property::Opacity, 1.0)], css(BAR_FADE_MS));
            }
            None => scene.set_content(self.fresh, Content::Box(plate(color, None, 3.0))),
        }
    }
}

// Adds the sample week's stacked bars and the weekday labels under them.
fn plant_week(scene: &mut Scene, chart: NodeId) -> (Vec<Piece>, Vec<NodeId>) {
    let (mut pieces, mut days) = (Vec::new(), Vec::new());
    for parts in sample_week() {
        let column = scene.add(chart, Content::Group);
        let stack = Style {
            direction: Direction::Column,
            justify: Align::End,
            gap: (0.0, 2.0),
            grow: 1.0,
            basis: Dim::Px(0.0),
            ..flow()
        };
        scene.set_style(column, stack);
        for (slot, minutes) in parts.into_iter().rev() {
            pieces.push(Piece::plant(scene, column, slot, minutes));
        }
        let day = scene.add(column, plain_text());
        let inset = Edges { top: Dim::Auto, right: Dim::Px(0.0), bottom: Dim::Px(-18.0), left: Dim::Px(0.0) };
        scene.set_style(day, Style { position: Position::Absolute, inset, ..Style::default() });
        days.push(day);
    }
    (pieces, days)
}

// Returns the sample week's play per day, each piece numbered by its color slot in order.
pub(super) fn sample_week() -> Vec<Vec<(usize, f32)>> {
    let mut slot = 0;
    SAMPLE_WEEK_MINUTES
        .iter()
        .map(|day| {
            day.iter()
                .map(|minutes| {
                    slot += 1;
                    (slot - 1, *minutes)
                })
                .collect()
        })
        .collect()
}

impl GameColorsCard {
    // Tells the page the card follows customization, library and language changes.
    pub fn reads() -> Changed {
        Changed::CUSTOMIZATION | Changed::LIBRARY | Changed::LANGUAGE
    }

    // Builds the chart colors card with its sample chart beside the grid of game rows.
    pub fn plant(cx: &mut Cx<'_>, parent: NodeId) -> GameColorsCard {
        let node = section_node(cx, parent);
        let heading = GroupLabel::plant(cx, node, LabelProps::default());
        let parts = cx.scene().map(|scene| {
            let body = card(scene, node, 0.0, 0.0);
            let row = Style { direction: Direction::Row, wrap: true, gap: (14.0, 14.0), ..flow() };
            scene.set_style(body, Style { padding: Edges::all(21.0), ..row });
            let left = scene.add(body, Content::Group);
            let left_style = Style {
                direction: Direction::Column,
                gap: (0.0, 10.0),
                grow: 0.0,
                shrink: 1.0,
                basis: Dim::Px(340.0),
                min: (Dim::Px(260.0), Dim::Auto),
                ..flow()
            };
            scene.set_style(left, left_style);
            let title = head_lines(scene, left);
            let chart = stage(scene, left);
            scene.set_content(chart, Content::Box(plate(black(0.3), Some((white(0.12), false)), RADIUS_UI)));
            let padding = Edges { top: 17.0, right: 17.0, bottom: 27.0, left: 17.0 };
            let bars_style =
                Style { size: (Dim::Auto, Dim::Px(170.0)), align: Align::End, gap: (10.0, 0.0), padding, ..flow() };
            scene.set_style(chart, bars_style);
            scene.set_clip(chart, Clip::None);
            let week = plant_week(scene, chart);
            let grid = scene.add(body, Content::Group);
            let grid_style = Style {
                display: Display::Grid,
                columns: Columns::Fill { min: 250.0 },
                gap: (16.0, 2.0),
                align: Align::Start,
                align_self: Some(Align::Start),
                grow: 1.0,
                basis: Dim::Px(360.0),
                min: (Dim::Px(0.0), Dim::Auto),
                ..flow()
            };
            scene.set_style(grid, grid_style);
            (title, chart, grid, week)
        });
        let none = ((node, node), node, node, (Vec::new(), Vec::new()));
        let (title, chart, grid, (pieces, days)) = parts.unwrap_or(none);
        let mut colors = GameColorsCard { node, heading, title, chart, pieces, days, grid, rows: Vec::new() };
        colors.update(cx, Changed::NONE);
        colors
    }

    // Rebuilds rows when the sidebar's games change, then recolors the rows, bars and day names.
    pub fn update(&mut self, cx: &mut Cx<'_>, _changed: Changed) {
        self.heading.set(cx, LabelProps { label: t("settings.appearance.gameColors"), ..LabelProps::default() });
        let listed = sidebar_games(cx.stores);
        let overrides = cx.stores.customization.playtime_color.clone();
        if listed.iter().ne(self.rows.iter().map(|row| &row.id)) {
            for row in self.rows.drain(..) {
                row.remove(cx);
            }
            for id in &listed {
                if let Some(row) = ColorRow::plant(cx, self.grid, *id) {
                    self.rows.push(row);
                }
            }
        }
        for row in &mut self.rows {
            let custom = is_game_color(overrides.get(&row.id).map(String::as_str));
            row.dress(cx, color_text(row.id, &overrides), custom);
        }
        let days = weekday_labels();
        let Some(scene) = cx.scene() else {
            return;
        };
        dress_heading(
            scene,
            self.title,
            ("settings.appearance.chartColors", "settings.appearance.gameColorsDescription"),
        );
        scene.set_access(self.chart, Access::new(Role::Image, &t("settings.appearance.chartPreviewLabel")));
        for piece in &mut self.pieces {
            let id = listed.get(piece.slot % listed.len().max(1)).copied().unwrap_or(GameId::ALL[0]);
            piece.tint(scene, game_color(id.as_str(), overrides.get(&id).map(String::as_str)));
        }
        for (node, day) in self.days.iter().zip(days) {
            let mut words = label(&day, crate::views::sans(10.0, 400), white(0.45));
            words.centered = true;
            scene.set_content(*node, Content::Text(words));
        }
    }

    // Passes the event to every color row, telling whether one took it.
    pub fn event(&mut self, cx: &mut Cx<'_>, event: &Event) -> bool {
        self.rows.iter_mut().any(|row| row.event(cx, event))
    }

    // Removes every color row and the card's section.
    pub fn remove(self, cx: &mut Cx<'_>) {
        for row in self.rows {
            row.remove(cx);
        }
        cx.drop_node(self.node);
    }
}

// ------------ Home Preview ------------
// The Appearance tab's previews: the Home screen drawn at the default window size and scaled down as a whole, with
// the Home screen switches applied, and the corner tags and the icon card's scene the Appearance cards draw.

pub(super) const WIN: (f32, f32) = (1280.0, 720.0);
const PREVIEW_W: f32 = 480.0;
pub(super) const NEWS_CARD: (f32, f32) = (414.0, 162.0);
const LOGO: f32 = 32.0;
pub(super) const RAIL_ICON: f32 = 34.0;
pub(super) const SCALE: f32 = PREVIEW_W / WIN.0;
const SHADE: Color = Color { r: 8, g: 8, b: 12, a: 0.0 };
const START_INK: Color = Color { r: 0x11, g: 0x11, b: 0x11, a: 1.0 };
const SOCIALS: [&[&str]; 3] = [BRAND_DISCORD, BRAND_YOUTUBE, BRAND_X];
const TITLE_WIDTHS: [f32; 3] = [72.0, 58.0, 66.0];

// ------------ What It Shows ------------
// A wallpaper that moves shows its still; the four switches hide their parts; the rail shows the page buttons the
// sidebar switches leave and the games it lists (every game while the list is empty).

// Returns the game's wallpaper as a still, using the default picture when the chosen one is a video.
pub fn still_of(id: GameId, stores: &Stores) -> MediaSrc {
    let remote = stores.remote.media.get(&id);
    match wallpaper_for(id, stores.customization.wallpaper.get(&id), remote, false) {
        MediaSrc::Video(_) => wallpaper_for(id, None, remote, false),
        chosen => chosen,
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Look {
    game: GameId,
    still: MediaSrc,
    socials: bool,
    actions: bool,
    news: Option<bool>,
    playtime: bool,
    nav: Vec<(View, &'static [&'static str])>,
    games: Vec<(GameId, Option<Source>)>,
    version: Option<(String, String)>,
    minutes: f64,
    words: [String; 5],
}

// Tells whether a Home part is shown, which is when its hide switch is not on.
pub(super) fn shown(stores: &Stores, key: &str) -> bool {
    stores.settings.value(key) != "true"
}

// Returns the rail's games with their icons, or every main game while the sidebar list is empty.
pub(super) fn rail_games(stores: &Stores) -> Vec<(GameId, Option<Source>)> {
    let library = &stores.library.visible;
    let visible = if library.is_empty() { GameId::BASE.to_vec() } else { library.clone() };
    visible.into_iter().map(|id| (id, icon_src_for(id, &stores.customization.game_icons))).collect()
}

// Gathers everything the preview draws for the game from the settings, library and playtime.
fn look_of(cx: &Cx<'_>, game: GameId) -> Look {
    let stores: &Stores = cx.stores;
    let games = rail_games(stores);
    let version = shown(stores, "hideSidebarVersion").then(|| {
        let app = &stores.ui.app_version;
        (channel_label(stores.ui.build_type), if app.is_empty() { String::new() } else { format!("v{app}") })
    });
    Look {
        game,
        still: still_of(game, stores),
        socials: shown(stores, "hideSocials"),
        actions: shown(stores, "hideBottomRightButtons"),
        news: shown(stores, "hideNewsPanel").then(news_open),
        playtime: shown(stores, "hidePlaytime"),
        nav: rail_nav(&stores.settings).into_iter().map(|(view, shape, ..)| (view, shape)).collect(),
        games,
        version,
        minutes: stores.playtime.data.pill.get(game.as_str()).map_or(0.0, |pill| pill.all_time_minutes),
        words: [
            t("home.news.title"),
            t("home.startBar.buttons.launch"),
            t("common.playtime"),
            t("home.communityTools.title"),
            t("home.quickSettings.title"),
        ],
    }
}

// ------------ Pictures ------------
// The preview's pictures with the looks and sizes it draws them at, which the page preload warms: the still at the
// window size it is scaled down from and in the news card's banner, the logo and the rail's game icons.

// Returns the launcher logo as the rail draws it, or nothing when the asset is missing.
fn logo() -> Option<ImageLook> {
    let look = |source| ImageLook { fit: Fit::Contain, radius: Corners::all(RADIUS_UI), ..ImageLook::of(source) };
    assets::source("/icons/app.png").map(look)
}

// Returns the look a rail game icon is drawn with, cover-fitted with rounded corners.
fn game_icon(source: Source) -> ImageLook {
    ImageLook { fit: Fit::Cover, radius: Corners::all(RADIUS_UI), ..ImageLook::of(source) }
}

// Lists the preview's pictures with the sizes it draws them at, for the page preload to warm.
pub fn pictures(stores: &Stores, game: GameId) -> Vec<(ImageLook, (f32, f32))> {
    let still = media_look(&still_of(game, stores));
    let mut pictures: Vec<(ImageLook, (f32, f32))> = still.iter().map(|look| (look.clone(), WIN)).collect();
    if shown(stores, "hideNewsPanel") {
        pictures.extend(still.map(|look| (look, NEWS_CARD)));
    }
    pictures.extend(logo().map(|look| (look, (LOGO, LOGO))));
    let icons = rail_games(stores).into_iter().filter_map(|(_, source)| source);
    pictures.extend(icons.map(|source| (game_icon(source), (RAIL_ICON, RAIL_ICON))));
    pictures
}

// ------------ Drawing Pieces ------------

// Returns a pixel dimension for the value.
pub(super) fn px(value: f32) -> Dim {
    Dim::Px(value)
}

// Builds the four edges from top, right, bottom and left values.
pub(super) fn edges(top: Dim, right: Dim, bottom: Dim, left: Dim) -> Edges<Dim> {
    Edges { top, right, bottom, left }
}

// Returns the panel glass scaled down for the preview, with the chosen sides and an optional shadow.
pub(super) fn glass(radius: Corners, sides: Sides, shadow: bool) -> Content {
    let mut look = crate::views::glass(Recipe::Panel);
    (look.radius, look.blur) = (radius, look.blur * SCALE);
    if let Some(border) = look.border.as_mut() {
        border.sides = sides;
        (border.width, border.color.a) = (border.width / SCALE, border.color.a * SCALE);
    }
    if shadow {
        look.shadows = vec![SHADOW_2XL];
    }
    Content::Glass(look)
}

// Plants an icon of the given shape, size and colour.
pub(super) fn icon(
    scene: &mut Scene,
    parent: NodeId,
    shape: &'static [&'static str],
    size: f32,
    color: Color,
) -> NodeId {
    plant_icon(scene, parent, Icon { shape, size, spin: false }, color)
}

// Plants a line of text at the given size, weight and colour.
pub(super) fn text(scene: &mut Scene, parent: NodeId, words: &str, size: f32, weight: u16, color: Color) -> NodeId {
    let node = scene.add(parent, Content::Text(label(words, crate::views::sans(size, weight), color)));
    scene.set_style(node, flow());
    node
}

// Plants a square tile of the given fill and corner radius that centres what it holds.
pub(super) fn tile(scene: &mut Scene, parent: NodeId, side: f32, fill: Color, radius: f32) -> NodeId {
    let node = scene.add(parent, Content::Box(plate(fill, None, radius)));
    let middle = Align::Center;
    scene.set_style(node, Style { size: (px(side), px(side)), align: middle, justify: middle, shrink: 0.0, ..flow() });
    node
}

// Returns a filled icon path in the given colour on a 24 px view box.
fn filled_path(shape: &'static [&'static str], color: Color) -> PathLook {
    PathLook {
        shape: Shape::Icon(shape),
        view: (24.0, 24.0),
        stroke: None,
        fill: Some(Fill::Solid(color)),
        round: true,
        fixed_stroke: false,
    }
}

// Plants a still wallpaper filling its parent, drawing nothing for a video.
pub fn plant_still(scene: &mut Scene, parent: NodeId, still: &MediaSrc, radius: Corners) {
    let fills = |scene: &mut Scene, fill: Fill| {
        let node = scene.add(parent, Content::Box(BoxLook { fill, radius, ..BoxLook::default() }));
        scene.set_style(node, absolute(Edges::all(px(0.0)), (Dim::Auto, Dim::Auto)));
    };
    match still {
        MediaSrc::Image(source) => {
            let look = ImageLook { fit: Fit::Cover, radius, ..ImageLook::of(source.clone()) };
            let node = scene.add(parent, Content::Image(look));
            scene.set_style(node, absolute(Edges::all(px(0.0)), (Dim::Auto, Dim::Auto)));
        }
        MediaSrc::Gradient { wash, glow } => {
            fills(scene, wash.clone());
            fills(scene, glow.clone());
        }
        MediaSrc::Video(_) => {}
    }
}

// ------------ The Preview ------------
// The wallpaper stays and crossfades; everything over it is planted again when what it shows changes. Nothing in it
// takes the pointer or the focus, and screen readers hear one image.

pub struct HomePreview {
    pub node: NodeId,
    wallpaper: CrossfadeMedia,
    chrome: Option<NodeId>,
    stage: NodeId,
    look: Option<Look>,
}

impl HomePreview {
    // Returns the stores whose changes can alter what the preview shows.
    pub fn reads() -> Changed {
        Changed::SETTINGS
            | Changed::CUSTOMIZATION
            | Changed::REMOTE
            | Changed::LIBRARY
            | Changed::UI
            | Changed::PLAYTIME
            | Changed::SESSION
            | Changed::LANGUAGE
    }

    // Plants the scaled-down Home preview with its crossfading wallpaper and the parts over it.
    pub fn plant(cx: &mut Cx<'_>, parent: NodeId, game: GameId) -> HomePreview {
        let look = look_of(cx, game);
        let (node, stage) = match cx.scene() {
            Some(scene) => {
                let node = scene.add(parent, Content::Box(plate(STAGE, Some((white(0.12), false)), RADIUS_UI)));
                let size = (px(PREVIEW_W + 2.0), px(WIN.1 * SCALE + 2.0));
                scene.set_style(node, Style { size, padding: Edges::all(1.0), shrink: 0.0, ..flow() });
                scene.set_clip(node, Clip::Rounded(Corners::all(RADIUS_UI)));
                scene.set_input(node, Input { hit: Hit::None, ..Input::default() });
                scene.set_access(node, Access::new(Role::Image, &t("settings.appearance.homePreviewLabel")));
                let stage = scene.add(node, Content::Group);
                scene.set_style(stage, absolute(edges(px(1.0), Dim::Auto, Dim::Auto, px(1.0)), (px(WIN.0), px(WIN.1))));
                scene.set_origin(stage, (0.0, 0.0));
                scene.set(stage, Property::Scale, SCALE);
                (node, stage)
            }
            None => (parent, parent),
        };
        let props = CrossfadeProps {
            src: look.still.clone(),
            playing: false,
            instant: false,
            wave: None,
            mask: None,
            takes_failures: false,
            at: None,
            quick: false,
        };
        let wallpaper = CrossfadeMedia::plant(cx, stage, props);
        let mut preview = HomePreview { node, wallpaper, chrome: None, stage, look: None };
        preview.update(cx, game);
        preview
    }

    // Crossfades the wallpaper and plants the parts again, doing nothing when the look is unchanged.
    pub fn update(&mut self, cx: &mut Cx<'_>, game: GameId) {
        let look = look_of(cx, game);
        if self.look.as_ref() == Some(&look) {
            return;
        }
        let props = CrossfadeProps {
            src: look.still.clone(),
            playing: false,
            instant: false,
            wave: None,
            mask: None,
            takes_failures: false,
            at: None,
            quick: false,
        };
        self.wallpaper.set(cx, props);
        let Some(scene) = cx.scene() else {
            return;
        };
        scene.set_access(self.node, Access::new(Role::Image, &t("settings.appearance.homePreviewLabel")));
        if let Some(chrome) = self.chrome.take() {
            scene.remove(chrome);
        }
        self.chrome = Some(chrome(scene, self.stage, &look));
        self.look = Some(look);
    }

    // Passes the event to the wallpaper crossfade and tells whether it took it.
    pub fn event(&mut self, cx: &mut Cx<'_>, event: &Event) -> bool {
        self.wallpaper.event(cx, event).is_some()
    }

    // Removes the preview and releases its wallpaper.
    pub fn remove(self, cx: &mut Cx<'_>) {
        self.wallpaper.remove(cx);
        cx.drop_node(self.node);
    }
}

// Plants the shade, rail and every Home part the switches leave over the wallpaper.
fn chrome(scene: &mut Scene, stage: NodeId, look: &Look) -> NodeId {
    let root = scene.add(stage, Content::Group);
    scene.set_style(root, absolute(Edges::all(px(0.0)), (Dim::Auto, Dim::Auto)));
    let stops = vec![(0.0, Color { a: 0.28, ..SHADE }), (0.3, SHADE), (1.0, Color { a: 0.45, ..SHADE })];
    let shade =
        scene.add(root, Content::Box(BoxLook { fill: Fill::Linear { angle: 180.0, stops }, ..BoxLook::default() }));
    scene.set_style(shade, absolute(Edges::all(px(0.0)), (Dim::Auto, Dim::Auto)));
    let row = scene.add(root, Content::Group);
    scene.set_style(row, absolute(Edges::all(px(0.0)), (Dim::Auto, Dim::Auto)));
    plant_rail(scene, row, look);
    let main = scene.add(row, Content::Group);
    scene.set_style(main, Style { grow: 1.0, min: (px(0.0), Dim::Auto), ..flow() });
    if look.socials {
        plant_socials(scene, main);
    }
    if look.actions {
        plant_actions(scene, main, look);
    }
    let corner = scene.add(main, Content::Group);
    let place = edges(Dim::Auto, Dim::Auto, px(22.0), px(18.0));
    let column = Style {
        direction: Direction::Column,
        align: Align::Start,
        gap: (0.0, 12.0),
        ..absolute(place, (Dim::Auto, Dim::Auto))
    };
    scene.set_style(corner, column);
    if let Some(open) = look.news {
        plant_news(scene, corner, look, open);
    }
    plant_start(scene, corner, look);
    plant_window_buttons(scene, root);
    root
}

// ------------ The Rail ------------

// Plants the rail with the logo, page buttons, game icons and the version block at its foot.
fn plant_rail(scene: &mut Scene, parent: NodeId, look: &Look) {
    let aside = scene.add(parent, Content::Group);
    scene.set_style(aside, Style { size: (px(60.0), Dim::Auto), direction: Direction::Column, shrink: 0.0, ..flow() });
    let mut rail_glass = crate::views::glass(Recipe::Rail);
    rail_glass.blur *= SCALE;
    let backdrop = scene.add(aside, Content::Glass(rail_glass));
    scene.set_style(backdrop, absolute(Edges::all(px(0.0)), (Dim::Auto, Dim::Auto)));
    let inner = scene.add(aside, Content::Group);
    let padding = Edges { top: 13.0, right: 0.0, bottom: 11.0, left: 0.0 };
    let column = Style {
        direction: Direction::Column,
        align: Align::Center,
        grow: 1.0,
        padding,
        min: (Dim::Auto, px(0.0)),
        ..flow()
    };
    scene.set_style(inner, column);
    let logo = scene.add(inner, logo().map_or(Content::Group, Content::Image));
    let below = Edges { bottom: px(14.0), ..Edges::all(px(0.0)) };
    scene.set_style(logo, Style { size: (px(LOGO), px(LOGO)), margin: below, shrink: 0.0, ..flow() });
    let nav = scene.add(inner, Content::Group);
    scene.set_style(
        nav,
        Style { direction: Direction::Column, align: Align::Center, gap: (0.0, 6.0), shrink: 0.0, ..flow() },
    );
    for (view, shape) in &look.nav {
        let active = *view == View::Home;
        let button = tile(scene, nav, 40.0, white(if active { 0.08 } else { 0.0 }), RADIUS_UI);
        if active {
            pill(scene, button, (3.0, 22.0, 9.0), 1.0);
        }
        icon(scene, button, shape, 18.0, white(if active { 1.0 } else { 0.6 }));
    }
    let rule = scene.add(inner, Content::Box(plate(white(0.1), None, 0.0)));
    let above = Edges { top: px(11.0), ..Edges::all(px(0.0)) };
    scene.set_style(rule, Style { size: (px(26.0), px(1.0)), margin: above, shrink: 0.0, ..flow() });
    let rail = ScrollLook { axis: Axis::Vertical, bar: Bar::None, fade: 12.0, contain: true };
    let list_scroll = scene.add(inner, Content::Scroll(rail));
    let (min, align_self) = ((Dim::Auto, px(0.0)), Some(Align::Stretch));
    scene.set_style(list_scroll, Style { grow: 1.0, min, align_self, direction: Direction::Column, ..flow() });
    let list = scene.add(list_scroll, Content::Group);
    let padding = Edges { top: 12.0, right: 0.0, bottom: 12.0, left: 0.0 };
    let rows = Style { direction: Direction::Column, align: Align::Center, gap: (0.0, 6.0), padding, ..flow() };
    scene.set_style(list, rows);
    for (id, source) in &look.games {
        let active = *id == look.game;
        let button = tile(scene, list, 40.0, white(if active { 0.08 } else { 0.0 }), RADIUS_UI);
        if active {
            pill(scene, button, (2.0, 18.0, 11.0), 0.8);
        }
        let image = source.clone().map_or(Content::Group, |source| Content::Image(game_icon(source)));
        let image = scene.add(button, image);
        scene.set_style(image, Style { size: (px(RAIL_ICON), px(RAIL_ICON)), ..flow() });
    }
    if let Some((channel, version)) = &look.version {
        let block = scene.add(inner, Content::Group);
        let auto_top = Edges { top: Dim::Auto, ..Edges::all(px(0.0)) };
        let style = Style {
            direction: Direction::Column,
            align: Align::Center,
            gap: (0.0, 5.0),
            margin: auto_top,
            shrink: 0.0,
            ..flow()
        };
        scene.set_style(block, style);
        let mut upper = label(channel, crate::views::sans(9.0, 500), white(0.5));
        (upper.upper, upper.tracking_em) = (true, 0.1);
        let node = scene.add(block, Content::Text(upper));
        scene.set_style(node, flow());
        if !version.is_empty() {
            let mut line = label(version, crate::views::sans(9.0, 400), white(0.5));
            line.tracking_em = 0.06;
            let node = scene.add(block, Content::Text(line));
            scene.set_style(node, flow());
        }
    }
}

// Plants the accent pill that marks the active rail button.
pub(super) fn pill(scene: &mut Scene, parent: NodeId, (width, height, top): (f32, f32, f32), opacity: f32) {
    let radius = Corners { tl: 0.0, tr: width, br: width, bl: 0.0 };
    let node = scene.add(parent, Content::Box(BoxLook { fill: accent_grad(), radius, ..BoxLook::default() }));
    scene.set_style(node, absolute(edges(px(top), Dim::Auto, Dim::Auto, px(-10.0)), (px(width), px(height))));
    scene.set(node, Property::Opacity, opacity);
}

// ------------ Home's Pieces ------------

// Plants the social links strip on the right edge.
fn plant_socials(scene: &mut Scene, parent: NodeId) {
    let height = SOCIALS.len() as f32 * 48.0 + 16.0;
    let radius = Corners { tl: 11.0, tr: 0.0, br: 0.0, bl: 11.0 };
    let sides = Sides { right: false, ..Sides::all() };
    let strip = scene.add(parent, glass(radius, sides, false));
    let place = edges(Dim::Pct(45.0), px(0.0), Dim::Auto, Dim::Auto);
    let margin = Edges { top: px(-height / 2.0), ..Edges::all(px(0.0)) };
    let style = Style {
        direction: Direction::Column,
        padding: Edges { top: 8.0, bottom: 8.0, ..Edges::all(0.0) },
        margin,
        ..absolute(place, (px(56.0), px(height)))
    };
    scene.set_style(strip, style);
    for mark in SOCIALS {
        let item = scene.add(strip, Content::Group);
        let margin = Edges { top: px(2.0), right: px(6.0), bottom: px(2.0), left: px(6.0) };
        let padding = Edges { left: 10.0, right: 10.0, ..Edges::all(0.0) };
        scene.set_style(
            item,
            Style { size: (Dim::Auto, px(44.0)), align: Align::Center, margin, padding, shrink: 0.0, ..flow() },
        );
        let holder = tile(scene, item, 24.0, white(0.0), 0.0);
        let path = scene.add(holder, Content::Path(filled_path(mark, white(0.9))));
        scene.set_style(path, Style { size: (px(22.0), px(22.0)), ..flow() });
    }
}

// Plants a glass pop-out button of the given width at the bottom of Home.
pub(super) fn pop(scene: &mut Scene, parent: NodeId, width: f32) -> NodeId {
    let node = scene.add(parent, glass(Corners::all(RADIUS_UI), Sides::all(), true));
    let rise = Edges { top: px(-2.0), ..Edges::all(px(0.0)) };
    let style = Style { size: (px(width), px(48.0)), align: Align::Center, margin: rise, shrink: 0.0, ..flow() };
    scene.set_style(node, style);
    scene.set_clip(node, Clip::Rounded(Corners::all(RADIUS_UI)));
    node
}

// Plants the community tools and quick settings buttons in the bottom right.
fn plant_actions(scene: &mut Scene, parent: NodeId, look: &Look) {
    let row = scene.add(parent, Content::Group);
    let place = edges(Dim::Auto, px(16.0), px(22.0), Dim::Auto);
    scene.set_style(row, Style { align: Align::End, gap: (10.0, 0.0), ..absolute(place, (Dim::Auto, Dim::Auto)) });
    for (shape, words) in [(USERS, &look.words[3]), (SETTINGS, &look.words[4])] {
        let holder = pop(scene, row, 236.0);
        let line = scene.add(holder, Content::Group);
        let padding = Edges { left: 13.0, right: 13.0, ..Edges::all(0.0) };
        scene.set_style(line, Style { align: Align::Center, gap: (10.0, 0.0), padding, grow: 1.0, ..flow() });
        let square = tile(scene, line, 28.0, white(0.07), RADIUS_TILE);
        icon(scene, square, shape, 15.0, white(0.7));
        let mut name = label(words, crate::views::sans(13.0, 500), white(1.0));
        name.trim = Trim::Ellipsis;
        let node = scene.add(line, Content::Text(name));
        scene.set_style(node, Style { grow: 1.0, min: (px(0.0), Dim::Auto), ..flow() });
        icon(scene, line, CHEVRON_UP, 16.0, white(0.45));
    }
}

// Plants the news card with the still as its banner and, when it was left open, placeholder title lines.
fn plant_news(scene: &mut Scene, parent: NodeId, look: &Look, open: bool) {
    let card = scene.add(parent, glass(Corners::all(11.0), Sides::all(), true));
    scene.set_style(card, Style { size: (px(NEWS_CARD.0), Dim::Auto), direction: Direction::Column, ..flow() });
    scene.set_clip(card, Clip::Rounded(Corners::all(11.0)));
    let banner = scene.add(card, Content::Box(plate(black(0.3), None, 0.0)));
    scene.set_style(banner, Style { size: (Dim::Auto, px(NEWS_CARD.1)), ..flow() });
    plant_still(scene, banner, &look.still, Corners::default());
    let dots = scene.add(banner, Content::Group);
    scene.set_style(dots, absolute(edges(Dim::Auto, px(6.0), px(4.0), Dim::Auto), (Dim::Auto, Dim::Auto)));
    for (index, width) in [14.0, 4.0, 4.0].into_iter().enumerate() {
        let holder = scene.add(dots, Content::Group);
        let padding = Edges { left: 4.0, right: 4.0, ..Edges::all(0.0) };
        scene.set_style(holder, Style { size: (Dim::Auto, px(12.0)), align: Align::Center, padding, ..flow() });
        let dot = scene.add(holder, Content::Box(plate(white(if index == 0 { 1.0 } else { 0.5 }), None, 2.0)));
        scene.set_style(dot, Style { size: (px(width), px(4.0)), ..flow() });
    }
    let head = scene.add(card, Content::Group);
    let padding = Edges { top: 10.0, right: 15.0, bottom: 10.0, left: 15.0 };
    scene.set_style(head, Style { align: Align::Center, gap: (8.0, 0.0), padding, ..flow() });
    icon(scene, head, NEWSPAPER, 14.0, white(0.45));
    let title = text(scene, head, &look.words[0], 12.5, 600, white(0.85));
    scene.set_style(title, Style { grow: 1.0, ..flow() });
    icon(scene, head, if open { CHEVRON_UP } else { CHEVRON_DOWN }, 14.0, white(0.7));
    if !open {
        return;
    }
    let body = scene.add(card, Content::Group);
    let padding = Edges { top: 4.0, right: 9.0, bottom: 10.0, left: 9.0 };
    let style = Style { direction: Direction::Column, padding, min: (Dim::Auto, px(106.0 + 14.0)), ..flow() };
    scene.set_style(body, style);
    for width in TITLE_WIDTHS {
        let line = scene.add(body, Content::Group);
        let padding = Edges { left: 7.0, right: 7.0, ..Edges::all(0.0) };
        let row = Style {
            size: (Dim::Auto, px(33.0)),
            align: Align::Center,
            justify: Align::Between,
            gap: (12.0, 0.0),
            padding,
            ..flow()
        };
        scene.set_style(line, row);
        let title = scene.add(line, Content::Box(plate(white(0.55), None, 3.0)));
        scene.set_style(title, Style { size: (Dim::Pct(width), px(10.0)), ..flow() });
        let date = scene.add(line, Content::Box(plate(white(0.3), None, 3.0)));
        scene.set_style(date, Style { size: (px(34.0), px(8.0)), shrink: 0.0, ..flow() });
    }
}

// Plants the Launch button and, when shown, the playtime pill beside it.
fn plant_start(scene: &mut Scene, parent: NodeId, look: &Look) {
    let row = scene.add(parent, Content::Group);
    scene.set_style(row, Style { align: Align::End, gap: (14.0, 0.0), ..flow() });
    let mut face = plate(white(1.0), None, 12.0);
    face.shadows = vec![START];
    let button = scene.add(row, Content::Box(face));
    let middle = Align::Center;
    scene.set_style(
        button,
        Style { size: (px(200.0), px(46.0)), align: middle, justify: middle, gap: (10.0, 0.0), ..flow() },
    );
    let play =
        scene.add(button, Content::Path(PathLook { stroke: Some((1.5, START_INK)), ..filled_path(PLAY, START_INK) }));
    scene.set_style(play, Style { size: (px(16.0), px(16.0)), ..flow() });
    let mut launch = label(&look.words[1], crate::views::sans(15.0, 600), START_INK);
    launch.tracking_em = -0.005;
    let node = scene.add(button, Content::Text(launch));
    scene.set_style(node, flow());
    if look.playtime {
        let holder = pop(scene, row, 200.0);
        let line = scene.add(holder, Content::Group);
        let padding = Edges { left: 16.0, right: 16.0, ..Edges::all(0.0) };
        scene.set_style(line, Style { align: Align::Center, gap: (8.0, 0.0), padding, grow: 1.0, ..flow() });
        let clock = icon(scene, line, CLOCK_4, 14.0, white(1.0));
        scene.set(clock, Property::Opacity, 0.75);
        text(scene, line, &look.words[2], 13.0, 500, white(0.7));
        let total = text(scene, line, &fmt_hm(look.minutes), 14.0, 600, white(1.0));
        let auto_left = Edges { left: Dim::Auto, ..Edges::all(px(0.0)) };
        scene.set_style(total, Style { margin: auto_left, ..flow() });
    }
}

// Plants the notification and window buttons strip in the top right.
fn plant_window_buttons(scene: &mut Scene, parent: NodeId) {
    let strip = scene.add(parent, glass(Corners::all(RADIUS_UI), Sides::all(), false));
    let place = edges(px(12.0), px(14.0), Dim::Auto, Dim::Auto);
    let padding = Edges { top: 3.0, right: 7.0, bottom: 3.0, left: 7.0 };
    scene.set_style(strip, Style { align: Align::Center, padding, ..absolute(place, (Dim::Auto, Dim::Auto)) });
    for (shape, size) in [(BELL, 15.0), (MINUS, 15.0), (SQUARE, 14.0), (X, 15.0)] {
        let holder = tile(scene, strip, 30.0, white(0.0), RADIUS_KEY);
        icon(scene, holder, shape, size, white(1.0));
    }
}

// ------------ Card Stages ------------
// The Appearance cards' stages: the Default or Custom tag in a top corner, and the icon card's scene.
// The icon card shows a blurred, dimmed still, a five-game slice of the rail and the big icon with its name.

const RAIL_WINDOW: usize = 5;
const ICON_SHADOW: Shadow = Shadow { dx: 0.0, dy: 10.0, blur: 24.0, spread: -8.0, color: black(0.7), inset: false };
const ICON_RING: Shadow = Shadow { dx: 0.0, dy: 0.0, blur: 0.0, spread: 1.0, color: white(0.12), inset: false };
const BACKDROP_ZOOM: f32 = 1.1;
const BACKDROP_BLUR: f32 = 6.0;
const BACKDROP_DIM: f32 = 0.45;
pub const ICON_STAGE_MIN: f32 = 200.0;
pub const ICON_SIDE: f32 = 84.0;

// Returns up to five games around the picked one, kept inside the list.
pub fn rail_window(games: &[GameId], selected: GameId) -> Vec<GameId> {
    let at = games.iter().position(|id| *id == selected).unwrap_or(0);
    let start = at.saturating_sub(RAIL_WINDOW / 2).min(games.len().saturating_sub(RAIL_WINDOW));
    games.iter().skip(start).take(RAIL_WINDOW).copied().collect()
}

// Returns the pill-shaped panel glass the stage tags sit on.
fn tag_glass() -> Content {
    Content::Glass(GlassLook { radius: crate::views::pill(22.0), ..crate::views::glass(Recipe::Panel) })
}

pub struct StageTag {
    text: NodeId,
}

impl StageTag {
    // Plants an empty tag in the stage's top right or top left corner.
    pub fn plant(scene: &mut Scene, parent: NodeId, right: bool) -> StageTag {
        let node = scene.add(parent, tag_glass());
        let (side, away) = (px(10.0), Dim::Auto);
        let inset = if right { edges(side, side, away, away) } else { edges(side, away, away, side) };
        let padding = Edges { top: 5.0, right: 10.0, bottom: 5.0, left: 10.0 };
        scene.set_style(node, Style { padding, ..absolute(inset, (Dim::Auto, Dim::Auto)) });
        let text = scene.add(node, Content::Text(label("", crate::views::sans(10.0, 600), white(0.85))));
        scene.set_style(text, flow());
        StageTag { text }
    }

    // Sets the tag's text to Custom or Default.
    pub fn dress(&self, scene: &mut Scene, custom: bool) {
        let key = if custom { "settings.appearance.customTag" } else { "settings.appearance.defaultTag" };
        let mut look = label(&t(key), crate::views::sans(10.0, 600), white(0.85));
        (look.upper, look.tracking_em) = (true, 0.08);
        scene.set_content(self.text, Content::Text(look));
    }
}

struct RailTile {
    id: GameId,
    node: NodeId,
    glow: NodeId,
    image: Option<(NodeId, Option<Source>)>,
    active: Option<bool>,
}

impl RailTile {
    // Plants an empty rail tile with its hidden highlight.
    fn plant(scene: &mut Scene, parent: NodeId, id: GameId) -> RailTile {
        let node = tile(scene, parent, 34.0, white(0.0), RADIUS_TILE);
        let glow = scene.add(node, Content::Box(plate(white(0.08), None, RADIUS_TILE)));
        scene.set_style(glow, absolute(Edges::all(px(0.0)), (Dim::Auto, Dim::Auto)));
        RailTile { id, node, glow, image: None, active: None }
    }

    // Fades the tile's highlight to its state and replaces its icon only when the icon changed.
    fn dress(&mut self, scene: &mut Scene, active: bool, source: Option<Source>) {
        if self.active != Some(active) {
            let opacity = if active { 1.0 } else { 0.0 };
            match self.active {
                Some(_) => scene.animate(self.glow, &[(Property::Opacity, opacity)], css(HOVER_MS)),
                None => scene.set(self.glow, Property::Opacity, opacity),
            }
            self.active = Some(active);
        }
        if self.image.as_ref().is_some_and(|(_, shown)| *shown == source) {
            return;
        }
        if let Some((node, _)) = self.image.take() {
            scene.remove(node);
        }
        let image = source.clone().map_or(Content::Group, |source| {
            Content::Image(ImageLook { radius: Corners::all(RADIUS_SMALL), ..ImageLook::of(source) })
        });
        let node = scene.add(self.node, image);
        scene.set_style(node, Style { size: (px(24.0), px(24.0)), ..flow() });
        self.image = Some((node, source));
    }
}

pub struct IconStage {
    pub holder: NodeId,
    backdrop: CrossfadeMedia,
    list: NodeId,
    tiles: Vec<RailTile>,
    name: NodeId,
    tag: StageTag,
}

// Returns the crossfade settings for a still backdrop that never plays.
fn backdrop_props(src: MediaSrc) -> CrossfadeProps {
    CrossfadeProps {
        src,
        playing: false,
        instant: false,
        wave: None,
        mask: None,
        takes_failures: false,
        at: None,
        quick: false,
    }
}

impl IconStage {
    // Plants the icon card's stage, or nothing when there is no scene.
    pub fn plant(cx: &mut Cx<'_>, parent: NodeId, still: MediaSrc) -> Option<IconStage> {
        let scene = cx.scene()?;
        let stage = scene.add(parent, Content::Box(plate(STAGE, Some((white(0.12), false)), RADIUS_UI)));
        scene.set_style(stage, Style { grow: 1.0, min: (Dim::Auto, px(ICON_STAGE_MIN)), ..flow() });
        scene.set_clip(stage, Clip::Rounded(Corners::all(RADIUS_UI)));
        let veil = scene.add(stage, Content::Group);
        scene.set_style(veil, absolute(Edges::all(px(0.0)), (Dim::Auto, Dim::Auto)));
        scene.set(veil, Property::Scale, BACKDROP_ZOOM);
        scene.set(veil, Property::Blur, BACKDROP_BLUR);
        let backdrop = CrossfadeMedia::plant(cx, veil, backdrop_props(still));
        let scene = cx.scene()?;
        let dim = scene.add(veil, Content::Box(plate(black(BACKDROP_DIM), None, 0.0)));
        scene.set_style(dim, absolute(Edges::all(px(0.0)), (Dim::Auto, Dim::Auto)));
        let rail = scene.add(stage, Content::Box(plate(RAIL, None, 0.0)));
        let padding = Edges { top: 12.0, bottom: 12.0, ..Edges::all(0.0) };
        let (middle, column) = (Align::Center, Direction::Column);
        let thin = (px(52.0), Dim::Auto);
        scene.set_style(
            rail,
            Style { size: thin, direction: column, align: middle, justify: middle, padding, ..flow() },
        );
        scene.set_clip(rail, Clip::Rounded(Corners::all(0.0)));
        scene.set_access(rail, Access { hidden: true, ..Access::new(Role::Group, "") });
        let list = scene.add(rail, Content::Group);
        scene.set_style(list, Style { direction: Direction::Column, gap: (0.0, 4.0), ..flow() });
        let center = scene.add(stage, Content::Group);
        let gap = (0.0, 10.0);
        let room = Edges::all(16.0);
        scene.set_style(
            center,
            Style { direction: column, align: middle, justify: middle, gap, padding: room, grow: 1.0, ..flow() },
        );
        let mut frame = plate(white(0.0), None, 18.0);
        frame.shadows = vec![ICON_RING, ICON_SHADOW];
        let holder = scene.add(center, Content::Box(frame));
        scene.set_style(holder, Style { size: (px(ICON_SIDE), px(ICON_SIDE)), shrink: 0.0, ..flow() });
        scene.set_clip(holder, Clip::Rounded(Corners::all(18.0)));
        let name = scene.add(center, Content::Text(label("", crate::views::sans(13.0, 500), white(1.0))));
        scene.set_style(name, flow());
        let tag = StageTag::plant(scene, stage, true);
        Some(IconStage { holder, backdrop, list, tiles: Vec::new(), name, tag })
    }

    // Updates the backdrop, tag, name and rail tiles, keeping tiles for games still shown.
    pub fn dress(
        &mut self,
        cx: &mut Cx<'_>,
        still: MediaSrc,
        rail: Vec<(GameId, bool, Option<Source>)>,
        name: &str,
        custom: bool,
    ) {
        self.backdrop.set(cx, backdrop_props(still));
        let Some(scene) = cx.scene() else {
            return;
        };
        self.tag.dress(scene, custom);
        let mut words = label(name, crate::views::sans(13.0, 500), white(1.0));
        words.centered = true;
        scene.set_content(self.name, Content::Text(words));
        if rail.iter().map(|shown| shown.0).ne(self.tiles.iter().map(|tile| tile.id)) {
            let (mut kept, gone): (Vec<RailTile>, Vec<RailTile>) =
                self.tiles.drain(..).partition(|tile| rail.iter().any(|shown| shown.0 == tile.id));
            for tile in gone {
                scene.remove(tile.node);
            }
            for (index, (id, ..)) in rail.iter().enumerate() {
                let tile = match kept.iter().position(|tile| tile.id == *id) {
                    Some(at) => kept.remove(at),
                    None => RailTile::plant(scene, self.list, *id),
                };
                scene.reorder(tile.node, index);
                self.tiles.push(tile);
            }
        }
        for (tile, (_, active, source)) in self.tiles.iter_mut().zip(rail) {
            tile.dress(scene, active, source);
        }
    }

    // Passes the event to the backdrop crossfade and tells whether it took it.
    pub fn event(&mut self, cx: &mut Cx<'_>, event: &Event) -> bool {
        self.backdrop.event(cx, event).is_some()
    }

    // Releases the backdrop crossfade, leaving the stage nodes to the owner.
    pub fn remove(self, cx: &mut Cx<'_>) {
        self.backdrop.remove(cx);
    }
}
