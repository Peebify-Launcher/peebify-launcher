// ------------ The Library ------------
// The active profile's mods in two columns under the updates line; a GameBanana mod's name opens its page in Browse.
// Files dropped on the window go into the mods list. The list dims while the game's mods are off.

use super::*;

#[derive(Clone, Debug, PartialEq)]
pub(in crate::views) struct RowView {
    entry: ModEntry,
    update: bool,
    busy: bool,
    profile: String,
}

struct LibRow {
    node: NodeId,
    view: RowView,
    thumb: Thumb,
    name: NodeId,
    meta: NodeId,
    remove: IconButton,
    update: Option<ActionButton>,
    toggle: Toggle,
    compact: bool,
    pointed: bool,
}

pub(in crate::views) enum RowPress {
    Toggle(bool),
    Remove,
    Update,
    Open,
}

// Returns the row card's box: a faint fill with a hairline.
fn lib_row_look() -> BoxLook {
    plate(white(0.05), Some((white(0.08), false)), RADIUS_UI)
}

impl LibRow {
    // Plants a mod's row with its thumbnail, words, remove cross, Update and switch, smaller in the drawer.
    fn plant(cx: &mut Cx, parent: NodeId, view: RowView, compact: bool) -> LibRow {
        let padding = if compact {
            Edges { top: 8.0, right: 12.0, bottom: 8.0, left: 8.0 }
        } else {
            Edges { top: 10.0, right: 14.0, bottom: 10.0, left: 10.0 }
        };
        let style = Style { align: Align::Center, gap: (12.0, 0.0), padding, ..shrinking(0.0) };
        let node = put(cx, parent, Content::Box(lib_row_look()), style);
        if let Some(scene) = cx.scene() {
            scene.set_input(node, Input { hit: Hit::Box, ..Input::default() });
        }
        let side = if compact { 40.0 } else { 52.0 };
        let thumb = Thumb::sized(cx, node, view.entry.thumbnail_url.as_deref(), !view.entry.enabled, side);
        let words = column(cx, node, shrinking(1.0));
        let max = (Dim::Pct(100.0), Dim::Auto);
        let name = put(cx, words, plain_text(), Style { align_self: Some(Align::Start), max, ..shrinking(0.0) });
        let meta = put(cx, words, plain_text(), shrinking(0.0));
        let remove = IconButton::plant(cx, node, IconButtonProps::default());
        if let Some(scene) = cx.scene() {
            scene.set(remove.node, Property::Opacity, 0.0);
        }
        let toggle = Toggle::plant(cx, node, ToggleProps::default());
        let (update, pointed) = (None, false);
        let mut row = LibRow { node, view: view.clone(), thumb, name, meta, remove, update, toggle, compact, pointed };
        row.dress(cx, view);
        row
    }

    // Tells whether the row's name opens the mod's page, which only the Mods page does.
    fn opens(&self) -> bool {
        !self.compact && page_of(&self.view.entry).is_some()
    }

    // Writes the mod's name, underlined while the pointer is on one that opens a page.
    fn write_name(&self, cx: &mut Cx) {
        let entry = &self.view.entry;
        let (size, ink) = (if self.compact { 13.5 } else { 14.0 }, white(if entry.enabled { 1.0 } else { 0.6 }));
        let mut look = line_look(&entry.name, size, 500, ink);
        if self.pointed && self.opens() {
            look.runs = vec![Run { range: 0..look.text.len(), underline: true, ..Run::default() }];
        }
        write(cx, self.name, look);
    }

    // Draws the row for its mod, adding or dropping Update.
    fn dress(&mut self, cx: &mut Cx, view: RowView) {
        let entry = &view.entry;
        let meta_size = if self.compact { 12.0 } else { 12.5 };
        self.thumb.set(cx, entry.thumbnail_url.as_deref(), !entry.enabled);
        write(cx, self.meta, line_look(&row_meta(entry), meta_size, 400, white(0.55)));
        let vars = [("name", Arg::Text(entry.name.clone())), ("profile", Arg::Text(view.profile.clone()))];
        self.remove.set(cx, bin_props(tv("mods.library.remove", &vars), X));
        match (view.update, self.update.as_mut()) {
            (true, Some(button)) => button.set(cx, update_button(view.busy)),
            (true, None) => {
                let button = ActionButton::plant(cx, self.node, update_button(view.busy));
                if let Some(scene) = cx.scene() {
                    scene.reorder(button.node, 4);
                }
                self.update = Some(button);
            }
            (false, _) => {
                if let Some(button) = self.update.take() {
                    button.remove(cx);
                }
            }
        }
        let toggle =
            ToggleProps { checked: entry.enabled, disabled: view.busy, aria: Some(entry.name.clone()), compact: false };
        self.toggle.set(cx, toggle);
        self.view = view;
        self.write_name(cx);
        let (input, role) = match self.opens() {
            true => (pressable(Focus::Stop, false), Role::Link),
            false => (Input::default(), Role::Label),
        };
        if let Some(scene) = cx.scene() {
            scene.set_input(self.name, input);
            scene.set_access(self.name, Access::new(role, &self.view.entry.name));
        }
    }

    // Reveals the cross on hover and reports what the user pressed.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<RowPress> {
        self.thumb.event(cx, event);
        match event {
            Event::Hover { node, on } if *node == self.node => reveal(cx, self.remove.node, *on),
            Event::Focus { node, .. } if *node == Some(self.remove.node) => reveal(cx, self.remove.node, true),
            Event::Hover { node, on } if *node == self.name => {
                self.pointed = *on;
                self.write_name(cx);
            }
            _ => {}
        }
        if self.opens() && activated(cx, self.name, event) {
            return Some(RowPress::Open);
        }
        if let Some(on) = self.toggle.event(cx, event) {
            return Some(RowPress::Toggle(on));
        }
        if self.remove.event(cx, event).is_some() {
            return Some(RowPress::Remove);
        }
        self.update.as_mut().and_then(|button| button.event(cx, event)).map(|_| RowPress::Update)
    }

    // Removes the row from the scene.
    fn remove(self, cx: &mut Cx) {
        self.remove.remove(cx);
        cx.drop_node(self.node);
    }
}

// Returns a row's Update button, off while the game is busy.
fn update_button(busy: bool) -> ButtonProps {
    ButtonProps { label: t("common.update"), size: Size::Compact, disabled: busy, ..ButtonProps::default() }
}

// ------------ Mod Rows ------------
// The rows of the active profile's mods: two columns on the page, one in the drawer. They are planted again only when
// the mods or their order change; a press is carried out the same way in both.

pub(in crate::views) struct Shelf {
    pub(in crate::views) views: Vec<RowView>,
    pub(in crate::views) members: usize,
    pub(in crate::views) missing: usize,
    pub(in crate::views) waiting: usize,
}

// Works out the active profile's rows for the search, with how many mods it holds, lacks and has updates for.
pub(in crate::views) fn shelf(
    cx: &mut Cx,
    id: GameId,
    profile: Option<&ModProfile>,
    query: &str,
    current: bool,
) -> Shelf {
    let now = work(cx, id);
    let store = &cx.stores.mods;
    let busy = now.busy || cx.stores.profiles.applying.is_some() || !current;
    let shown_updates = store.updates_game.as_deref() == Some(id.as_str());
    let updates: HashSet<String> = updates_for(&store.updates, shown_updates, &store.mods)
        .into_iter()
        .filter(|update| !update.removed)
        .map(|update| update.mod_id)
        .collect();
    let query = query.trim().to_lowercase();
    let members = profile_members(listed_mods(cx.stores), profile, &query);
    let profile_name = profile.map(|profile| profile.name.clone()).unwrap_or_default();
    let views = members
        .shown
        .iter()
        .map(|entry| RowView {
            update: updates.contains(&entry.mod_id),
            busy: busy
                || now.toggling.contains(&entry.mod_id)
                || now.updating.as_deref() == Some(entry.mod_id.as_str()),
            entry: entry.clone(),
            profile: profile_name.clone(),
        })
        .collect();
    let missing = profile.map_or(0, |p| p.mod_ids.len().saturating_sub(members.members.len()));
    let waiting = members.members.iter().filter(|entry| updates.contains(&entry.mod_id)).count();
    Shelf { views, members: members.members.len(), missing, waiting }
}

// Carries out a press on a mod's row: switching the mod, taking it out of the active profile or updating it.
pub(in crate::views) fn press_row(cx: &mut Cx, id: GameId, entry: ModEntry, press: RowPress) {
    match press {
        RowPress::Toggle(on) => toggle_enabled(cx, id, &entry, on),
        RowPress::Remove => {
            let profiles = &cx.stores.profiles;
            if let Some(profile) = profiles.profiles.iter().find(|p| p.id == profiles.active_id).cloned() {
                remove_member(cx, id, profile, entry);
            }
        }
        RowPress::Update => update_one(cx, id, entry),
        RowPress::Open => {}
    }
}

pub(in crate::views) struct ModRows {
    node: NodeId,
    rows: Vec<LibRow>,
    compact: bool,
}

impl ModRows {
    // Plants the empty grid, two columns wide on the page and one in the drawer.
    pub(in crate::views) fn plant(cx: &mut Cx, parent: NodeId, compact: bool) -> ModRows {
        let (count, gap) = if compact { (1, 8.0) } else { (2, 10.0) };
        let style = Style { display: Display::Grid, columns: Columns::Count(count), gap: (gap, gap), ..flow() };
        let node = put(cx, parent, Content::Group, style);
        ModRows { node, rows: Vec::new(), compact }
    }

    // Keeps one row per shown mod, planting them again only when the mods or their order changed.
    pub(in crate::views) fn fill(&mut self, cx: &mut Cx, views: Vec<RowView>) {
        let same = views.len() == self.rows.len()
            && views.iter().zip(&self.rows).all(|(view, row)| view.entry.mod_id == row.view.entry.mod_id);
        if !same {
            for row in self.rows.drain(..) {
                row.remove(cx);
            }
            for view in views {
                let row = LibRow::plant(cx, self.node, view, self.compact);
                self.rows.push(row);
            }
            return;
        }
        for (row, view) in self.rows.iter_mut().zip(views) {
            if row.view != view || row.thumb.waiting(cx) {
                row.dress(cx, view);
            }
        }
    }

    // Passes the event to the rows, giving back the mod pressed and what was pressed on it.
    pub(in crate::views) fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<(ModEntry, RowPress)> {
        self.rows.iter_mut().find_map(|row| row.event(cx, event).map(|press| (row.view.entry.clone(), press)))
    }

    // Removes every row.
    pub(in crate::views) fn remove(&mut self, cx: &mut Cx) {
        for row in self.rows.drain(..) {
            row.remove(cx);
        }
    }
}

// ------------ The Updates Line ------------
// "N mods have updates" with Update all, in the neutral box with the info tile, while the profile's mods have
// updates and nothing is searched. Update all waits while anything else installs.

pub(in crate::views) struct UpdatesLine {
    node: NodeId,
    text: NodeId,
    button: ActionButton,
}

// Returns the updates line's style, taking no room while hidden.
fn updates_style(shown: bool) -> Style {
    Style {
        display: if shown { Display::Flex } else { Display::None },
        align: Align::Center,
        gap: (12.0, 0.0),
        padding: Edges { top: 8.0, right: 12.0, bottom: 8.0, left: 8.0 },
        ..flow()
    }
}

// Plants a hidden line: the neutral box with a tile, its words and one button.
fn plant_line(cx: &mut Cx, parent: NodeId, kind: NotifType, label: String) -> (NodeId, NodeId, ActionButton) {
    let node = put(cx, parent, Content::Box(lib_row_look()), updates_style(false));
    if let Some(scene) = cx.scene() {
        crate::views::layout::plant_tile(scene, node, kind, false);
    }
    let text = put(cx, node, plain_text(), shrinking(1.0));
    let button = ActionButton::plant(cx, node, ButtonProps { label, size: Size::Compact, ..ButtonProps::default() });
    (node, text, button)
}

impl UpdatesLine {
    // Plants the line hidden.
    pub(in crate::views) fn plant(cx: &mut Cx, parent: NodeId) -> UpdatesLine {
        let (node, text, button) = plant_line(cx, parent, NotifType::Info, t("mods.library.updateAll"));
        UpdatesLine { node, text, button }
    }

    // Shows the line while the given count of mods has updates, with Update all off while anything else runs.
    pub(in crate::views) fn set(&mut self, cx: &mut Cx, id: GameId, waiting: usize, shown: bool, busy: bool) {
        let now = work(cx, id);
        let downloading = active_install_for(&cx.stores.mods.installing, id.as_str()).is_some();
        show_node(cx, self.node, updates_style(true), waiting > 0 && shown);
        write(cx, self.text, line_look(&tv("mods.library.updates", &count(waiting)), 13.0, 500, white(1.0)));
        let label_text = if now.updating_all { t("common.updating") } else { t("mods.library.updateAll") };
        let off = now.updating_all || now.updating.is_some() || downloading || busy;
        self.button
            .set(cx, ButtonProps { label: label_text, size: Size::Compact, disabled: off, ..ButtonProps::default() });
    }

    // Updates every mod of the active profile that has one waiting when Update all is pressed, telling whether it was.
    pub(in crate::views) fn event(&mut self, cx: &mut Cx, id: GameId, event: &Event) -> bool {
        if self.button.event(cx, event).is_none() {
            return false;
        }
        let store = &cx.stores.mods;
        let shown = store.updates_game.as_deref() == Some(id.as_str());
        let profile = cx.stores.profiles.profiles.iter().find(|p| p.id == cx.stores.profiles.active_id);
        let members: HashSet<&String> = profile.map(|p| p.mod_ids.iter().collect()).unwrap_or_default();
        let listed = updates_for(&store.updates, shown, &store.mods);
        let queue =
            listed.into_iter().filter(|u| !u.removed && members.contains(&u.mod_id)).map(|u| u.mod_id).collect();
        update_all(cx, id, queue);
        true
    }
}

// ------------ The RabbitFX Line ------------
// "N mods need RabbitFX" while switched-on mods call that helper and no copy of it is on. Its button opens RabbitFX's
// page in Browse, or turns on a copy that is already installed.

struct RabbitFxLine {
    node: NodeId,
    text: NodeId,
    button: ActionButton,
    copy: Option<ModEntry>,
}

impl RabbitFxLine {
    // Plants the line hidden.
    fn plant(cx: &mut Cx, parent: NodeId) -> RabbitFxLine {
        let (node, text, button) = plant_line(cx, parent, NotifType::Warning, t("mods.library.getRabbitfx"));
        RabbitFxLine { node, text, button, copy: None }
    }

    // Shows the line while mods miss RabbitFX, its button off while busy or while a copy has no profile to go into.
    fn set(&mut self, cx: &mut Cx, id: GameId, shown: bool, busy: bool) {
        let (calling, copy) = missing_rabbitfx(&cx.stores.mods.mods);
        let profiles = &cx.stores.profiles;
        let ready = profiles.loaded_game.as_deref() == Some(id.as_str())
            && profiles.profiles.iter().any(|profile| profile.id == profiles.active_id);
        let disabled = busy || (copy.is_some() && !ready);
        show_node(cx, self.node, updates_style(true), calling > 0 && shown);
        write(cx, self.text, line_look(&tv("mods.library.rabbitfx", &count(calling)), 13.0, 500, white(1.0)));
        let label = if copy.is_some() { t("mods.library.turnOnRabbitfx") } else { t("mods.library.getRabbitfx") };
        self.button.set(cx, ButtonProps { label, size: Size::Compact, disabled, ..ButtonProps::default() });
        self.copy = copy;
    }

    // Turns the installed copy on in the active profile when pressed, or asks for RabbitFX's page when there is none.
    fn event(&mut self, cx: &mut Cx, id: GameId, event: &Event) -> Option<PartOut> {
        self.button.event(cx, event)?;
        let Some(copy) = self.copy.clone() else {
            return Some(PartOut::RabbitFx);
        };
        let profiles = &cx.stores.profiles;
        let active = profiles.profiles.iter().find(|p| p.id == profiles.active_id).cloned();
        match active.filter(|profile| !profile.mod_ids.contains(&copy.mod_id)) {
            Some(profile) => add_picked(cx, id, profile, vec![copy.mod_id]),
            None => toggle_enabled(cx, id, &copy, true),
        }
        Some(PartOut::Took)
    }
}

// ------------ The Library View ------------
// The missing note, the RabbitFX and updates lines, the install progress, the rows and the empty state, with files
// dropped on it.

pub struct Library {
    node: NodeId,
    id: GameId,
    missing: NodeId,
    rabbitfx: RabbitFxLine,
    updates: UpdatesLine,
    progress: ModProgressRow,
    rows: ModRows,
    empty: NodeId,
    empty_title: NodeId,
    empty_text: NodeId,
    empty_buttons: NodeId,
    empty_add: ActionButton,
    empty_browse: ActionButton,
    browse_slot: NodeId,
    ring: Option<NodeId>,
    drop: Option<DropLabel>,
}

// Returns the empty state's style.
fn empty_style() -> Style {
    Style { direction: Direction::Column, align: Align::Center, gap: (0.0, 12.0), padding: pad(20.0, 44.0), ..flow() }
}

impl Library {
    // Plants the Library for the shown game and lets files be dropped on the window.
    pub(super) fn plant(cx: &mut Cx, parent: NodeId, facts: &Facts) -> Library {
        let id = facts.shown;
        restart_work(cx, id);
        let node = column(cx, parent, Style { gap: (0.0, 18.0), ..flow() });
        let missing = put(cx, node, plain_text(), flow());
        let rabbitfx = RabbitFxLine::plant(cx, node);
        let updates = UpdatesLine::plant(cx, node);
        let progress = ModProgressRow::plant(cx, node, id.as_str());
        let rows = ModRows::plant(cx, node, false);
        let empty = put(cx, node, Content::Box(plate(CLEAR, Some((white(0.2), true)), RADIUS_UI)), empty_style());
        let empty_title = put(cx, empty, plain_text(), flow());
        let empty_text = put(cx, empty, plain_text(), Style { max: (Dim::Px(420.0), Dim::Auto), ..flow() });
        let empty_buttons =
            put(cx, empty, Content::Group, Style { wrap: true, justify: Align::Center, gap: (8.0, 8.0), ..flow() });
        let add = ButtonProps {
            label: t("mods.library.addMod"),
            size: Size::Sm,
            icon: small_icon(PLUS),
            ..ButtonProps::default()
        };
        let empty_add = ActionButton::plant(cx, empty_buttons, add);
        let browse = ButtonProps { label: t("mods.library.browse"), size: Size::Sm, ..ButtonProps::default() };
        let browse_slot = slot(cx, empty_buttons);
        let empty_browse = ActionButton::plant(cx, browse_slot, browse);
        input::accept_files(cx.ui, cx.window, true);
        let mut library = Library {
            node,
            id,
            missing,
            rabbitfx,
            updates,
            progress,
            rows,
            empty,
            empty_title,
            empty_text,
            empty_buttons,
            empty_add,
            empty_browse,
            browse_slot,
            ring: None,
            drop: None,
        };
        library.set(cx, facts, Changed::NONE);
        library
    }

    // Redraws the notes, the RabbitFX and updates lines, the rows and the empty state from the stores.
    pub(super) fn set(&mut self, cx: &mut Cx, facts: &Facts, _changed: Changed) {
        let id = self.id;
        let busy = work(cx, id).busy || cx.stores.profiles.applying.is_some() || !facts.current;
        let shelf = shelf(cx, id, facts.profile.as_ref(), &facts.query, facts.current);
        let empty = shelf.views.is_empty() && facts.profile.is_some();
        self.rows.fill(cx, shelf.views);
        let profile_name = facts.profile_name();
        let note = (shelf.missing > 0).then(|| tv("mods.profiles.missing", &count(shelf.missing)));
        write(cx, self.missing, wrapped_look(note.as_deref().unwrap_or_default(), 12.5, 400, white(0.55)));
        show_node(cx, self.missing, flow(), note.is_some());
        let unsearched = facts.query.trim().is_empty();
        self.rabbitfx.set(cx, id, unsearched && facts.status.rabbitfx_page.is_some(), busy);
        self.updates.set(cx, id, shelf.waiting, unsearched, busy);
        self.progress.update(cx, id.as_str());
        let none = shelf.members == 0;
        show_node(cx, self.empty, empty_style(), empty);
        let (title, text) = if none {
            (
                tv("mods.library.emptyTitle", &[("profile", Arg::Text(profile_name.clone()))]),
                t("mods.library.emptyText"),
            )
        } else {
            (t("mods.library.noMatchTitle"), t("mods.library.noMatchText"))
        };
        write(cx, self.empty_title, label(&title, crate::views::sans(14.0, 500), white(1.0)));
        let mut text = wrapped_look(&text, 12.5, 400, white(0.55));
        text.centered = true;
        write(cx, self.empty_text, text);
        show_node(
            cx,
            self.empty_buttons,
            Style { wrap: true, justify: Align::Center, gap: (8.0, 8.0), ..flow() },
            none,
        );
        show_node(cx, self.browse_slot, flow(), facts.gamebanana);
        if let Some(scene) = cx.scene() {
            let opacity = if facts.status.game_enabled { 1.0 } else { 0.5 };
            scene.animate(self.node, &[(Property::Opacity, opacity)], assets::css(HOVER_MS));
        }
    }

    // Routes dropped files, the rows, the lines' buttons and the empty state's buttons.
    pub(super) fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<PartOut> {
        let id = self.id;
        if let Event::Files { over, paths, .. } = event {
            self.files(cx, *over, paths);
            return Some(PartOut::Took);
        }
        if self.progress.event(cx, event) || self.updates.event(cx, id, event) {
            return Some(PartOut::Took);
        }
        if let Some(out) = self.rabbitfx.event(cx, id, event) {
            return Some(out);
        }
        if self.empty_add.event(cx, event).is_some() {
            return Some(PartOut::AddMod);
        }
        if self.empty_browse.event(cx, event).is_some() {
            return Some(PartOut::Browse);
        }
        let (entry, press) = self.rows.event(cx, event)?;
        if let (RowPress::Open, Some(page)) = (&press, page_of(&entry)) {
            return Some(PartOut::Page(page));
        }
        press_row(cx, id, entry, press);
        Some(PartOut::Took)
    }

    // Removes the Library, closing the drop label and no longer accepting dropped files.
    pub(super) fn remove(mut self, cx: &mut Cx) {
        input::accept_files(cx.ui, cx.window, false);
        if let Some(drop) = self.drop.take() {
            drop.close(cx);
        }
        self.rows.remove(cx);
        self.progress.remove(cx);
        cx.drop_node(self.node);
    }

    // Outlines the Library while files are held over it and imports the archives and folders dropped.
    fn files(&mut self, cx: &mut Cx, over: bool, paths: &[PathBuf]) {
        self.dragging(cx, over);
        if over || paths.is_empty() {
            return;
        }
        let importable = |path: &&PathBuf| path.is_dir() || is_archive(&path.to_string_lossy());
        let archives: Vec<String> =
            paths.iter().filter(importable).map(|path| path.to_string_lossy().into_owned()).collect();
        if archives.is_empty() {
            push(cx, NotifType::Warning, t("mods.hub.notModFileTitle"), t("mods.hub.notModFileText"));
            return;
        }
        run_import(cx, self.id, Some(archives), |_, _| {});
    }

    // Shows or hides the drop outline and label.
    fn dragging(&mut self, cx: &mut Cx, on: bool) {
        match (on, self.ring) {
            (true, None) => {
                self.ring = cx.scene().map(|scene| drop_outline(scene, self.node));
                self.drop = DropLabel::open(cx);
            }
            (false, Some(ring)) => {
                cx.drop_node(ring);
                self.ring = None;
                if let Some(drop) = self.drop.take() {
                    drop.close(cx);
                }
            }
            _ => {}
        }
    }
}

// ------------ Dropping Files ------------
// While files are held over the window the Library is outlined in the accent and a glass label in the middle of the
// window says to drop them.

struct DropLabel {
    layer: LayerId,
}

impl DropLabel {
    // Opens the glass Drop to import label in the middle of the window.
    fn open(cx: &mut Cx) -> Option<DropLabel> {
        let look = menu_surface();
        let scene = cx.scene()?;
        let (layer, group) = layer::open_layer(scene, Z_BANNER, Dismiss::default());
        scene.set_style(group, Style { align: Align::Center, justify: Align::Center, ..filled() });
        scene.set_input(group, inert());
        let card = scene.add(group, Content::Glass(look));
        scene.set_style(card, Style { padding: pad(33.0, 21.0), ..flow() });
        let text = label(&t("mods.hub.dropToImport"), crate::views::sans(15.0, 500), white(1.0));
        let text = scene.add(card, Content::Text(text));
        scene.set_style(text, flow());
        Some(DropLabel { layer })
    }

    // Closes the drop label's layer.
    fn close(self, cx: &mut Cx) {
        if let Some(scene) = cx.scene() {
            layer::close_layer(scene, self.layer);
        }
    }
}

// Adds the accent ring drawn around the Library while files are held over it.
fn drop_outline(scene: &mut Scene, parent: NodeId) -> NodeId {
    let ring = Border { width: 2.0, ..hairline(Color { a: 0.6, ..ACCENT_B }) };
    let radius = Corners::all(RADIUS_UI + 2.0);
    let look = BoxLook { fill: Fill::None, border: Some(ring), radius, shadows: Vec::new() };
    let node = scene.add(parent, Content::Box(look));
    scene.set_style(node, Style { inset: Edges::all(Dim::Px(-2.0)), ..filled() });
    scene.set_input(node, inert());
    node
}
