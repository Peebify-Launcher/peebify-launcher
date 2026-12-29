// ------------ Dialogs ------------
// The page's own dialogs, one open at a time over the window: Advanced, Add mods, New profile and the question where
// new mods go. Each has a head with a close cross; closing plays the exit before its parts go.

use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::views) enum Which {
    Advanced,
    Add,
    Name,
    Place,
}

pub(in crate::views) enum SheetOut {
    Took,
    Close,
    Browse,
    Create(String),
    Place(Vec<String>, Vec<String>),
    Folder(bool),
    Changed(bool),
}

enum Body {
    Advanced(Box<Advanced>),
    Add(Box<AddMods>),
    Name(Box<NameProfile>),
    Place(Box<PlaceMods>),
}

struct Sheet {
    modal: Modal,
    body: Body,
}

impl Sheet {
    // Opens the dialog for the shown game and puts the focus on its first control.
    fn open(cx: &mut Cx, which: Which, facts: &Facts) -> Option<Sheet> {
        let width = if matches!(which, Which::Name | Which::Place) { NAME_WIDTH } else { DIALOG_WIDTH };
        let mut modal = Modal::open(cx, ModalProps { width, ..ModalProps::default() })?;
        let parent = column(
            cx,
            modal.body,
            Style { gap: (0.0, 14.0), padding: Edges { top: 22.0, right: 24.0, bottom: 20.0, left: 24.0 }, ..flow() },
        );
        let (body, first) = match which {
            Which::Advanced => {
                let body = Advanced::plant(cx, parent, facts);
                let first = body.head.close.node;
                (Body::Advanced(Box::new(body)), first)
            }
            Which::Add => {
                let body = AddMods::plant(cx, parent, facts);
                let first = body.search.node;
                (Body::Add(Box::new(body)), first)
            }
            Which::Name => {
                let body = NameProfile::plant(cx, parent, facts);
                let first = body.field;
                (Body::Name(Box::new(body)), first)
            }
            Which::Place => {
                let body = PlaceMods::plant(cx, parent, facts);
                let first = body.add.node;
                (Body::Place(Box::new(body)), first)
            }
        };
        modal.trap(cx, Some(first));
        Some(Sheet { modal, body })
    }

    // Redraws the dialog from the facts, giving back what it asks for when a call it waited on ended.
    fn set(&mut self, cx: &mut Cx, facts: &Facts) -> Option<SheetOut> {
        match &mut self.body {
            Body::Advanced(body) => body.set(cx, facts),
            Body::Add(body) => body.set(cx, facts),
            Body::Name(body) => body.set(cx, facts),
            Body::Place(body) => return body.set(cx, facts),
        }
        None
    }

    // Turns Escape and a press on the dim into Close, or a no to where new mods go, else passes the event on.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<SheetOut> {
        if self.modal.event(cx, event) == Some(ModalOut::Close) {
            return Some(match &self.body {
                Body::Place(body) => body.answer(false),
                _ => SheetOut::Close,
            });
        }
        match &mut self.body {
            Body::Advanced(body) => body.event(cx, event),
            Body::Add(body) => body.event(cx, event),
            Body::Name(body) => body.event(cx, event),
            Body::Place(body) => body.event(cx, event),
        }
    }

    // Starts the dialog's exit and hands it back to be kept until it is gone.
    fn close(mut self, cx: &mut Cx) -> Sheet {
        self.modal.close(cx);
        self
    }

    // Tells whether a closing dialog's exit has finished.
    fn gone(&mut self, cx: &mut Cx, event: &Event) -> bool {
        self.modal.event(cx, event) == Some(ModalOut::Gone)
    }

    // Removes the dialog's parts once its layer is gone.
    fn remove_body(self, cx: &mut Cx) {
        self.body.remove(cx);
    }

    // Removes the dialog's parts and its layer at once.
    fn remove(self, cx: &mut Cx) {
        self.body.remove(cx);
        self.modal.remove(cx);
    }
}

impl Body {
    // Removes the dialog's parts that keep their own layers.
    fn remove(self, cx: &mut Cx) {
        match self {
            Body::Advanced(body) => body.remove(cx),
            Body::Add(body) => body.remove(cx),
            Body::Name(body) => body.remove(cx),
            Body::Place(body) => body.remove(cx),
        }
    }
}

// ------------ The Dialog Host ------------
// The open dialog and the ones still playing their exit, for the page and the in-game drawer alike. A dialog that is
// done closes here; what else it asks for goes back to whoever hosts it.

#[derive(Default)]
pub(in crate::views) struct Dialogs {
    sheet: Option<Sheet>,
    gone: Vec<Sheet>,
}

impl Dialogs {
    // Opens a dialog for the shown game, closing any other one first.
    pub(in crate::views) fn open(&mut self, cx: &mut Cx, which: Which, facts: &Facts) {
        self.close(cx);
        self.sheet = Sheet::open(cx, which, facts);
    }

    // Starts closing the open dialog, keeping it until its exit has played.
    pub(in crate::views) fn close(&mut self, cx: &mut Cx) {
        if let Some(sheet) = self.sheet.take() {
            self.gone.push(sheet.close(cx));
        }
    }

    // Tells whether a dialog is open.
    pub(in crate::views) fn showing(&self) -> bool {
        self.sheet.is_some()
    }

    // Redraws the open dialog from the facts, giving back what it asks for once a call it waited on ended.
    pub(in crate::views) fn set(&mut self, cx: &mut Cx, facts: &Facts) -> Option<SheetOut> {
        let out = self.sheet.as_mut().and_then(|sheet| sheet.set(cx, facts))?;
        self.settle(cx, out)
    }

    // Lets a closing dialog finish, else passes the event to the open one and gives back what it asked for.
    pub(in crate::views) fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<SheetOut> {
        if let Some(at) = self.gone.iter_mut().position(|sheet| sheet.gone(cx, event)) {
            self.gone.remove(at).remove_body(cx);
            return Some(SheetOut::Took);
        }
        let out = self.sheet.as_mut().and_then(|sheet| sheet.event(cx, event))?;
        self.settle(cx, out).or(Some(SheetOut::Took))
    }

    // Removes every dialog and its layer at once.
    pub(in crate::views) fn remove(&mut self, cx: &mut Cx) {
        if let Some(sheet) = self.sheet.take() {
            sheet.remove(cx);
        }
        for sheet in std::mem::take(&mut self.gone) {
            sheet.remove(cx);
        }
    }

    // Closes the dialog for every ask but a press it handled or a change it stays open for.
    fn settle(&mut self, cx: &mut Cx, out: SheetOut) -> Option<SheetOut> {
        match out {
            SheetOut::Took | SheetOut::Changed(false) => Some(out),
            SheetOut::Close => {
                self.close(cx);
                None
            }
            _ => {
                self.close(cx);
                Some(out)
            }
        }
    }
}

struct Head {
    title: NodeId,
    subtitle: NodeId,
    close: IconButton,
}

// Returns the close button's props: a 32 px cross.
fn close_props() -> IconButtonProps {
    let look = IconLook { side: 32.0, ink: Ink { rest: white(0.7), hover: white(1.0) }, ..IconLook::default() };
    let icon = Some(Icon { shape: X, size: 16.0, spin: false });
    IconButtonProps { label: t("common.close"), icon, look, placement: Placement::Bottom, ..IconButtonProps::default() }
}

impl Head {
    // Plants a dialog's head: its title with the game under it, and the close cross.
    fn plant(cx: &mut Cx, parent: NodeId) -> Head {
        let row = put(
            cx,
            parent,
            Content::Group,
            Style { align: Align::Center, justify: Align::Between, gap: (12.0, 0.0), ..flow() },
        );
        let words = column(cx, row, shrinking(1.0));
        let title = put(cx, words, plain_text(), shrinking(0.0));
        let subtitle = put(cx, words, plain_text(), shrinking(0.0));
        let close = IconButton::plant(cx, row, close_props());
        Head { title, subtitle, close }
    }

    // Writes the title and the line under it.
    fn dress(&self, cx: &mut Cx, title: &str, subtitle: &str) {
        write(cx, self.title, line_look(title, 15.0, 600, white(1.0)));
        write(cx, self.subtitle, line_look(subtitle, 12.5, 400, white(0.55)));
    }

    // Tells whether the close cross was pressed.
    fn closed(&mut self, cx: &mut Cx, event: &Event) -> bool {
        self.close.event(cx, event).is_some()
    }

    // Hides the cross's tooltip and removes it.
    fn remove(self, cx: &mut Cx) {
        self.close.remove(cx);
    }
}

// Plants a dialog's footer under a hairline: a slot on the left and one on the right for the buttons.
fn plant_footer(cx: &mut Cx, parent: NodeId) -> (NodeId, NodeId) {
    divider(cx, parent);
    let row = put(cx, parent, Content::Group, Style { wrap: true, align: Align::Center, gap: (10.0, 10.0), ..flow() });
    let left = put(cx, row, Content::Group, Style { align: Align::Center, gap: (10.0, 0.0), ..flow() });
    put(cx, row, Content::Group, Style { grow: 1.0, basis: Dim::Px(20.0), ..flow() });
    let right = put(cx, row, Content::Group, Style { align: Align::Center, gap: (10.0, 0.0), ..flow() });
    (left, right)
}

// Returns a dialog button's props at the small size.
fn sm(label: String) -> ButtonProps {
    ButtonProps { label, size: Size::Sm, ..ButtonProps::default() }
}

// ------------ A Card With A Switch ------------

struct Switch {
    card: SettingCard,
    toggle: Toggle,
}

impl Switch {
    // Plants a setting card with a switch in its control slot.
    fn plant(cx: &mut Cx, parent: NodeId, card: CardProps, toggle: ToggleProps) -> Switch {
        let card = SettingCard::plant(cx, parent, card);
        let toggle = Toggle::plant(cx, card.control, toggle);
        Switch { card, toggle }
    }

    // Updates the card and its switch.
    fn set(&mut self, cx: &mut Cx, card: CardProps, toggle: ToggleProps) {
        self.card.set(cx, card);
        self.toggle.set(cx, toggle);
    }
}

// Returns full-size switch props with the given state and spoken label.
fn switch(checked: bool, disabled: bool, aria: &str) -> ToggleProps {
    ToggleProps { checked, disabled, aria: Some(aria.to_string()), compact: false }
}

// ------------ Loader Rows ------------
// One card per loader setting the dialog draws: a switch for on/off, segments for a choice, a millisecond box.

enum LoaderControl {
    Toggle(Toggle),
    Choice(SegmentedControl),
    Millis(NumberField),
}

struct LoaderRow {
    shape: (String, LoaderSettingKind, Vec<(String, String)>),
    card: SettingCard,
    control: LoaderControl,
}

// Returns what decides a loader row's control: its id, kind and choice options.
fn loader_shape(row: &LoaderSetting) -> (String, LoaderSettingKind, Vec<(String, String)>) {
    let options = row.options.iter().flatten().map(|option| (option.value.clone(), option.label.clone())).collect();
    (row.id.clone(), row.kind, options)
}

// Returns a loader setting's card, with an icon that matches its kind.
fn loader_card(row: &LoaderSetting) -> CardProps {
    let shape = match row.kind {
        LoaderSettingKind::Bool => EYE,
        LoaderSettingKind::Choice => SLIDERS_HORIZONTAL,
        LoaderSettingKind::Millis | LoaderSettingKind::Key => TIMER,
    };
    let description =
        tv("mods.page.setup.loaderSettingDescription", &[("description", Arg::Text(row.description.clone()))]);
    CardProps { title: row.label.clone(), description: Some(description), icon: icon(shape), ..CardProps::default() }
}

// Returns a millisecond box's props within the setting's bounds, off while the game is not loaded.
pub(super) fn millis_props(row: &LoaderSetting, current: bool) -> NumberProps {
    let bound = |value: Option<f64>, fallback: f64| value.unwrap_or(fallback).clamp(0.0, f64::from(u32::MAX)) as u32;
    NumberProps {
        value: row.value.clone(),
        min: bound(row.min, 0.0),
        max: bound(row.max, MILLIS_MAX),
        unit: t("mods.page.setup.msUnit"),
        zero_label: "0".to_string(),
        disabled: !current,
        aria: Some(row.label.clone()),
    }
}

impl LoaderRow {
    // Plants a loader setting's card with its switch, segments or millisecond box.
    fn plant(cx: &mut Cx, parent: NodeId, row: &LoaderSetting, current: bool) -> LoaderRow {
        let card = SettingCard::plant(cx, parent, loader_card(row));
        let shape = loader_shape(row);
        let slot = card.control;
        let control = match row.kind {
            LoaderSettingKind::Bool => LoaderControl::Toggle(Toggle::plant(cx, slot, switch(false, true, ""))),
            LoaderSettingKind::Choice => {
                LoaderControl::Choice(SegmentedControl::plant(cx, slot, SegmentProps::default()))
            }
            LoaderSettingKind::Millis | LoaderSettingKind::Key => {
                LoaderControl::Millis(NumberField::plant(cx, slot, millis_props(row, current)))
            }
        };
        let mut drawn = LoaderRow { shape, card, control };
        drawn.set(cx, row, current);
        drawn
    }

    // Updates the loader row's card and control from the setting's current value.
    fn set(&mut self, cx: &mut Cx, row: &LoaderSetting, current: bool) {
        self.card.set(cx, loader_card(row));
        match &mut self.control {
            LoaderControl::Toggle(toggle) => toggle.set(cx, switch(row.value == "1", !current, &row.label)),
            LoaderControl::Choice(segments) => {
                let options = self.shape.2.clone();
                let props = SegmentProps {
                    options,
                    value: row.value.clone(),
                    aria: Some(row.label.clone()),
                    ..SegmentProps::default()
                };
                segments.set(cx, props);
            }
            LoaderControl::Millis(number) => number.set(cx, millis_props(row, current)),
        }
    }

    // Returns the new value the user set on the loader row, if any.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<String> {
        match &mut self.control {
            LoaderControl::Toggle(toggle) => toggle.event(cx, event).map(|on| if on { "1" } else { "0" }.to_string()),
            LoaderControl::Choice(segments) => segments.event(cx, event),
            LoaderControl::Millis(number) => number.event(cx, event),
        }
    }
}

// ------------ Advanced ------------
// The loader's settings, the game's mod settings with the DX11 lock, the 18+ switch, the mods folder, the loader roll
// back and turning mod support off everywhere. A pak game has no loader groups.

const ADVANCED_GAP: f32 = 24.0;

struct Advanced {
    id: GameId,
    head: Head,
    loader_section: NodeId,
    loader_group: GroupBox,
    loader: Vec<LoaderRow>,
    settings_section: NodeId,
    settings_group: GroupBox,
    dx11: Option<SettingCard>,
    settings: Vec<(String, Switch)>,
    gallery_section: NodeId,
    gallery_group: GroupBox,
    rows: Vec<SettingRow>,
    files_group: GroupBox,
    folder: SettingCard,
    open: ActionButton,
    change: ActionButton,
    reset: ActionButton,
    roll_back: Option<(SettingCard, ActionButton)>,
    off: ActionButton,
}

// Describes the game's loader or pak support in the Advanced dialog.
fn advanced_subtitle(facts: &Facts) -> String {
    let tail = if facts.status.staging_only {
        t("mods.advanced.stagingOnly")
    } else if facts.status.takes_paks() {
        t("mods.advanced.pakTail")
    } else if facts.status.toolchain_installed {
        version_label(&facts.status)
    } else {
        version_variant(&facts.status)
    };
    tv("mods.advanced.subtitle", &[("game", Arg::Text(facts.name.to_string())), ("tail", Arg::Text(tail))])
}

// Returns the mods folder card, saying when the folder is the default one.
fn folder_props(facts: &Facts) -> CardProps {
    let path = facts.status.mods_path.clone();
    let description = if facts.status.is_default {
        tv("mods.page.setup.folderDefault", &[("path", Arg::Text(path))]).trim().to_string()
    } else {
        path
    };
    CardProps {
        title: t("mods.advanced.folder"),
        description: Some(description),
        icon: icon(FOLDER_COG),
        ..CardProps::default()
    }
}

// Returns the folder's Open, Change and Reset buttons, with Reset off on the default folder.
fn folder_buttons(facts: &Facts) -> [ButtonProps; 3] {
    let open = ButtonProps {
        label: t("common.open"),
        icon: small_icon(FOLDER_OPEN),
        disabled: !facts.current,
        ..ButtonProps::default()
    };
    let change = ButtonProps { label: t("mods.page.setup.change"), ..ButtonProps::default() };
    let reset = ButtonProps { label: t("common.reset"), disabled: facts.status.is_default, ..ButtonProps::default() };
    [open, change, reset]
}

// Returns the loader roll back card and button when an earlier loader version is kept, or none.
fn roll_back_props(facts: &Facts) -> Option<(CardProps, ButtonProps)> {
    let status = &facts.status;
    let previous = status.previous_version.as_ref().filter(|_| status.toolchain_installed && !status.takes_paks())?;
    let version = format!("{} {previous}", version_variant(status));
    let card = CardProps {
        title: t("mods.page.setup.rollBackTitle"),
        description: Some(tv("mods.advanced.rollBackText", &[("version", Arg::Text(version))])),
        icon: icon(UNDO_2),
        ..CardProps::default()
    };
    let button = ButtonProps {
        label: t("mods.page.setup.rollBack"),
        disabled: !facts.current || status.tools_installing,
        ..ButtonProps::default()
    };
    Some((card, button))
}

// Returns the style of one group of the Advanced dialog: its heading over its box.
fn section_style() -> Style {
    Style { direction: Direction::Column, ..flow() }
}

// Plants one group of the Advanced dialog with its heading when it has one, so hiding it takes its spacing too.
fn plant_section(cx: &mut Cx, parent: NodeId, key: Option<&str>) -> (NodeId, GroupBox) {
    let section = column(cx, parent, section_style());
    if let Some(key) = key {
        GroupLabel::plant(cx, section, LabelProps { label: t(key), ..LabelProps::default() });
    }
    let group = GroupBox::plant(cx, section, BoxProps::default());
    (section, group)
}

impl Advanced {
    // Plants every group of the dialog, then fills them for the shown game.
    fn plant(cx: &mut Cx, parent: NodeId, facts: &Facts) -> Advanced {
        let head = Head::plant(cx, parent);
        let margin = Edges { top: Dim::Px(4.0), ..Edges::all(Dim::Px(0.0)) };
        let groups = column(cx, parent, Style { gap: (0.0, ADVANCED_GAP), margin, ..flow() });
        let (loader_section, loader_group) = plant_section(cx, groups, Some("mods.advanced.loader"));
        let (settings_section, settings_group) = plant_section(cx, groups, Some("mods.advanced.gameSettings"));
        let (gallery_section, gallery_group) = plant_section(cx, groups, Some("mods.advanced.gallery"));
        let rows = mods_settings().iter().map(|setting| SettingRow::plant(cx, gallery_group.node, setting)).collect();
        let (_, files_group) = plant_section(cx, groups, Some("mods.advanced.files"));
        let folder = SettingCard::plant(cx, files_group.node, folder_props(facts));
        let [open, change, reset] = folder_buttons(facts);
        let open = ActionButton::plant(cx, folder.control, open);
        let change = ActionButton::plant(cx, folder.control, change);
        let reset = ActionButton::plant(cx, folder.control, reset);
        let (_, off_group) = plant_section(cx, groups, None);
        let off_props = CardProps {
            title: t("mods.advanced.turnOffTitle"),
            description: Some(t("mods.advanced.turnOffText")),
            icon: icon(POWER),
            danger: true,
            ..CardProps::default()
        };
        let off_card = SettingCard::plant(cx, off_group.node, off_props);
        let off_button =
            ButtonProps { label: t("mods.advanced.turnOff"), variant: Variant::Danger, ..ButtonProps::default() };
        let off = ActionButton::plant(cx, off_card.control, off_button);
        let mut advanced = Advanced {
            id: facts.shown,
            head,
            loader_section,
            loader_group,
            loader: Vec::new(),
            settings_section,
            settings_group,
            dx11: None,
            settings: Vec::new(),
            gallery_section,
            gallery_group,
            rows,
            files_group,
            folder,
            open,
            change,
            reset,
            roll_back: None,
            off,
        };
        advanced.set(cx, facts);
        advanced
    }

    // Redraws every group, hiding the ones the game has nothing for.
    fn set(&mut self, cx: &mut Cx, facts: &Facts) {
        self.head.dress(cx, &t("mods.advanced.title"), &advanced_subtitle(facts));
        let loader = !facts.status.takes_paks() && !facts.loader.is_empty();
        self.set_loader(cx, facts);
        show_node(cx, self.loader_section, section_style(), loader);
        show_node(
            cx,
            self.loader_group.node,
            Style { direction: Direction::Column, padding: Edges::all(1.0), ..flow() },
            loader,
        );
        let dx11 = facts.status.forces_dx11 && facts.status.loads_mods() && game(facts.shown).graphics_api_choice;
        let dx11_card = CardProps {
            title: t("mods.page.setup.dx11Title"),
            description: Some(tv("mods.page.setup.dx11Description", &facts.game_var())),
            icon: icon(LOCK),
            ..CardProps::default()
        };
        match (dx11, self.dx11.as_mut()) {
            (true, Some(card)) => card.set(cx, dx11_card),
            (true, None) => {
                let card = SettingCard::plant(cx, self.settings_group.node, dx11_card);
                if let Some(scene) = cx.scene() {
                    scene.reorder(card.node, 0);
                }
                self.dx11 = Some(card);
            }
            (false, _) => {
                if let Some(card) = self.dx11.take() {
                    card.remove(cx);
                }
            }
        }
        self.set_game_settings(cx, facts);
        let settings = dx11 || !facts.status.game_settings.is_empty();
        show_node(cx, self.settings_section, section_style(), settings);
        show_node(
            cx,
            self.settings_group.node,
            Style { direction: Direction::Column, padding: Edges::all(1.0), ..flow() },
            settings,
        );
        for row in &mut self.rows {
            row.update(cx);
        }
        let gallery = facts.gamebanana;
        show_node(cx, self.gallery_section, section_style(), gallery);
        show_node(
            cx,
            self.gallery_group.node,
            Style { direction: Direction::Column, padding: Edges::all(1.0), ..flow() },
            gallery,
        );
        self.folder.set(cx, folder_props(facts));
        let [open, change, reset] = folder_buttons(facts);
        self.open.set(cx, open);
        self.change.set(cx, change);
        self.reset.set(cx, reset);
        match (roll_back_props(facts), self.roll_back.as_mut()) {
            (Some((card, button)), Some((drawn, press))) => {
                drawn.set(cx, card);
                press.set(cx, button);
            }
            (Some((card, button)), None) => {
                let drawn = SettingCard::plant(cx, self.files_group.node, card);
                let press = ActionButton::plant(cx, drawn.control, button);
                self.roll_back = Some((drawn, press));
            }
            (None, _) => {
                if let Some((drawn, _)) = self.roll_back.take() {
                    drawn.remove(cx);
                }
            }
        }
    }

    // Keeps one switch per game mod setting, planting them all again when the keys change.
    fn set_game_settings(&mut self, cx: &mut Cx, facts: &Facts) {
        let rows = &facts.status.game_settings;
        let keys: Vec<&str> = rows.iter().map(|row| row.key.as_str()).collect();
        if keys != self.settings.iter().map(|(key, _)| key.as_str()).collect::<Vec<_>>() {
            for (_, row) in self.settings.drain(..) {
                row.card.remove(cx);
            }
        }
        for (at, row) in rows.iter().enumerate() {
            let card = CardProps {
                title: row.label.clone(),
                description: Some(row.description.clone()),
                icon: icon(WAND_2),
                ..CardProps::default()
            };
            let toggle = switch(row.value, !facts.current, &row.label);
            match self.settings.get_mut(at) {
                Some((_, drawn)) => drawn.set(cx, card, toggle),
                None => {
                    let drawn = Switch::plant(cx, self.settings_group.node, card, toggle);
                    self.settings.push((row.key.clone(), drawn));
                }
            }
        }
    }

    // Keeps one row per drawn loader setting, planting them all again when their shapes change.
    fn set_loader(&mut self, cx: &mut Cx, facts: &Facts) {
        let shapes: Vec<_> = facts.loader.iter().map(loader_shape).collect();
        if shapes != self.loader.iter().map(|row| row.shape.clone()).collect::<Vec<_>>() {
            for row in self.loader.drain(..) {
                row.card.remove(cx);
            }
            for row in &facts.loader {
                let drawn = LoaderRow::plant(cx, self.loader_group.node, row, facts.current);
                self.loader.push(drawn);
            }
            return;
        }
        for (drawn, row) in self.loader.iter_mut().zip(&facts.loader) {
            drawn.set(cx, row, facts.current);
        }
    }

    // Carries out a change in the dialog, giving back what the page must do.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<SheetOut> {
        let id = self.id;
        if self.head.closed(cx, event) {
            return Some(SheetOut::Close);
        }
        for row in &mut self.loader {
            if let Some(value) = row.event(cx, event) {
                let setting = row.shape.0.clone();
                set_loader_setting(cx, Some(id.as_str()), &setting, &value, false, move |cx, _, saved| {
                    if saved.ok {
                        store::reload_loader(cx, id);
                    }
                });
                return Some(SheetOut::Took);
            }
        }
        for (key, row) in &mut self.settings {
            if let Some(on) = row.toggle.event(cx, event) {
                let path = format!("games.{}.{key}", id.as_str());
                set_config_value(cx, &path, json!(on), move |cx, _, _| store::refresh_if_current(cx, id.as_str()));
                return Some(SheetOut::Took);
            }
        }
        for row in &mut self.rows {
            if row.event(cx, event) {
                return Some(SheetOut::Took);
            }
        }
        if self.open.event(cx, event).is_some() {
            open_mods_folder(cx, id);
            return Some(SheetOut::Took);
        }
        if self.change.event(cx, event).is_some() {
            return Some(SheetOut::Folder(false));
        }
        if self.reset.event(cx, event).is_some() {
            return Some(SheetOut::Folder(true));
        }
        if self.roll_back.as_mut().is_some_and(|(_, press)| press.event(cx, event).is_some()) {
            let status = cx.stores.mods.status.clone().unwrap_or_default();
            let version =
                format!("{} {}", version_variant(&status), status.previous_version.clone().unwrap_or_default());
            roll_back_mod_tools(cx, id, move |cx, _, done| {
                if done {
                    let title = tv("mods.notice.rolledBack", &[("version", Arg::Text(version))]);
                    push(cx, NotifType::Success, title, String::new());
                }
                store::refresh_if_current(cx, id.as_str());
            });
            return Some(SheetOut::Took);
        }
        if self.off.event(cx, event).is_some() {
            set_config_value(cx, "behavior.modsEnabled", json!(false), move |cx, _, saved| {
                if saved {
                    store::edit(cx, |store| store.master_enabled = false);
                    store::refresh_if_current(cx, id.as_str());
                }
            });
            return Some(SheetOut::Close);
        }
        None
    }

    // Removes the parts that keep their own layers.
    fn remove(self, cx: &mut Cx) {
        self.head.remove(cx);
        for row in self.loader {
            row.card.remove(cx);
        }
        for row in self.rows {
            row.remove(cx);
        }
    }
}

// ------------ Add Mods ------------
// The mods installed on this PC for the game, searchable; picks are added to the profile together, and a row
// uninstalls on hover. Add from a file imports more and picks what it brought in.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PickState {
    Free(bool),
    Added,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct PickView {
    key: String,
    pub(super) name: String,
    pub(super) meta: String,
    thumb: Option<String>,
    plain: bool,
    pub(super) state: PickState,
    bin: Option<String>,
}

enum PickPress {
    Toggle,
    Bin,
}

struct PickRow {
    node: NodeId,
    view: PickView,
    main: NodeId,
    thumb: Option<Thumb>,
    bin: Option<IconButton>,
}

// Returns a pick row's resting look: clear, or faintly filled while checked.
fn pick_look(state: PickState) -> BoxLook {
    let fill = match state {
        PickState::Free(true) => white(0.08),
        PickState::Free(false) | PickState::Added => CLEAR,
    };
    plate(fill, None, RADIUS_UI)
}

// Plants the row's check box, ticked or dimmed for a mod already in the profile.
fn plant_box(scene: &mut Scene, parent: NodeId, state: PickState) {
    let (fill, line, ink) = match state {
        PickState::Free(true) => (white(1.0), white(1.0), Some(black(1.0))),
        PickState::Added => (white(0.08), white(0.15), Some(white(0.5))),
        _ => (CLEAR, white(0.3), None),
    };
    let node = scene.add(parent, Content::Box(plate(fill, Some((line, false)), 5.0)));
    let style = Style {
        size: (Dim::Px(18.0), Dim::Px(18.0)),
        align: Align::Center,
        justify: Align::Center,
        shrink: 0.0,
        ..flow()
    };
    scene.set_style(node, style);
    scene.set_input(node, Input { hit: Hit::None, ..Input::default() });
    if let Some(ink) = ink {
        plant_icon(scene, node, Icon { shape: CHECK, size: 12.0, spin: false }, ink);
    }
}

impl PickRow {
    // Plants a row as a check box row or an added row, with its hover bin if it has one.
    fn plant(cx: &mut Cx, parent: NodeId, view: PickView) -> PickRow {
        let node = put(cx, parent, Content::Group, Style { align: Align::Center, gap: (4.0, 0.0), ..flow() });
        if let Some(scene) = cx.scene() {
            scene.set_input(node, Input { hit: Hit::Box, ..Input::default() });
        }
        let main = put(
            cx,
            node,
            Content::Box(pick_look(view.state)),
            Style { align: Align::Center, gap: (12.0, 0.0), padding: pad(10.0, 7.0), ..shrinking(1.0) },
        );
        if let Some(scene) = cx.scene() {
            plant_box(scene, main, view.state);
            if let PickState::Free(checked) = view.state {
                let hover = plate(white(0.06), None, RADIUS_UI);
                scene.set_states(main, lit(&pick_look(view.state), hover, None));
                scene.set_input(main, pressable(Focus::Stop, false));
                scene.set_access(main, Access { checked: Some(checked), ..Access::new(Role::Checkbox, &view.name) });
            }
        }
        let thumb = (!view.plain).then(|| Thumb::sized(cx, main, view.thumb.as_deref(), false, 40.0));
        let words = column(cx, main, shrinking(1.0));
        let name = put(cx, words, plain_text(), shrinking(0.0));
        write(cx, name, line_look(&view.name, 13.5, 500, white(1.0)));
        let meta = put(cx, words, plain_text(), shrinking(0.0));
        write(cx, meta, line_look(&view.meta, 12.0, 400, white(0.55)));
        if view.state == PickState::Added {
            let tag =
                put(cx, main, Content::Group, Style { align: Align::Center, gap: (6.0, 0.0), shrink: 0.0, ..flow() });
            if let Some(scene) = cx.scene() {
                plant_icon(scene, tag, Icon { shape: CHECK, size: 13.0, spin: false }, white(0.7));
            }
            let words = put(cx, tag, plain_text(), flow());
            write(cx, words, label(&t("mods.add.inProfile"), crate::views::sans(12.0, 500), white(0.7)));
        }
        let bin = view.bin.clone().map(|words| IconButton::plant(cx, node, bin_props(words, TRASH_2)));
        if let (Some(bin), Some(scene)) = (&bin, cx.scene()) {
            scene.set(bin.node, Property::Opacity, 0.0);
        }
        PickRow { node, view, main, thumb, bin }
    }

    // Reveals the bin on hover and reports what the user pressed.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<PickPress> {
        if let Some(thumb) = self.thumb.as_mut() {
            thumb.event(cx, event);
        }
        if let Some(bin) = self.bin.as_ref().map(|bin| bin.node) {
            match event {
                Event::Hover { node, on } if *node == self.node => reveal(cx, bin, *on),
                Event::Focus { node, .. } if *node == Some(bin) => reveal(cx, bin, true),
                _ => {}
            }
        }
        if self.bin.as_mut().is_some_and(|bin| bin.event(cx, event).is_some()) {
            return Some(PickPress::Bin);
        }
        let free = matches!(self.view.state, PickState::Free(_));
        (free && activated(cx, self.main, event)).then_some(PickPress::Toggle)
    }

    // Removes the row from the scene.
    fn remove(self, cx: &mut Cx) {
        if let Some(bin) = self.bin {
            bin.remove(cx);
        }
        cx.drop_node(self.node);
    }
}

#[derive(Default)]
struct Imports {
    folders: Vec<String>,
}

struct AddMods {
    id: GameId,
    head: Head,
    count: NodeId,
    search: SearchField,
    list: NodeId,
    rows: Vec<PickRow>,
    empty: NodeId,
    empty_title: NodeId,
    empty_browse: ActionButton,
    browse_slot: NodeId,
    from_file: ActionButton,
    cancel: ActionButton,
    add: ActionButton,
    query: String,
    picked: HashSet<String>,
    imports: Rc<RefCell<Imports>>,
}

// Returns the empty state's style.
fn pick_empty_style() -> Style {
    Style {
        direction: Direction::Column,
        align: Align::Center,
        justify: Align::Center,
        gap: (0.0, 12.0),
        padding: Edges::all(24.0),
        ..flow()
    }
}

impl AddMods {
    // Plants the dialog's head, the installed count with the search, the list, the empty state and the footer.
    fn plant(cx: &mut Cx, parent: NodeId, facts: &Facts) -> AddMods {
        let head = Head::plant(cx, parent);
        let bar =
            put(cx, parent, Content::Group, Style { wrap: true, align: Align::Center, gap: (12.0, 12.0), ..flow() });
        let heading = put(cx, bar, Content::Group, Style { align: Align::Center, gap: (6.0, 0.0), ..flow() });
        let installed = put(cx, heading, plain_text(), flow());
        write(cx, installed, label(&t("mods.add.installed"), crate::views::sans(13.0, 500), white(0.7)));
        let count = put(cx, heading, plain_text(), flow());
        put(cx, bar, Content::Group, Style { grow: 1.0, basis: Dim::Px(20.0), ..flow() });
        let words = t("mods.add.search");
        let search = SearchField::plant(
            cx,
            bar,
            SearchProps { value: String::new(), placeholder: words.clone(), aria: words, min_width: 220.0 },
        );
        let list = column(
            cx,
            parent,
            Style {
                gap: (0.0, 2.0),
                min: (Dim::Auto, Dim::Px(200.0)),
                margin: Edges { left: Dim::Px(-8.0), right: Dim::Px(-8.0), ..Edges::all(Dim::Px(0.0)) },
                padding: pad(8.0, 0.0),
                ..flow()
            },
        );
        let empty = put(cx, list, Content::Group, pick_empty_style());
        let empty_title = put(cx, empty, plain_text(), flow());
        let browse_slot = slot(cx, empty);
        let empty_browse = ActionButton::plant(cx, browse_slot, sm(t("mods.library.browse")));
        let (left, right) = plant_footer(cx, parent);
        let file = ButtonProps {
            label: t("mods.add.fromFile"),
            variant: Variant::Dashed,
            size: Size::Sm,
            icon: small_icon(UPLOAD),
            ..ButtonProps::default()
        };
        let from_file = ActionButton::plant(cx, left, file);
        let cancel = ActionButton::plant(cx, right, sm(t("common.cancel")));
        let add = ActionButton::plant(cx, right, sm(add_label(0)));
        let mut dialog = AddMods {
            id: facts.shown,
            head,
            count,
            search,
            list,
            rows: Vec::new(),
            empty,
            empty_title,
            empty_browse,
            browse_slot,
            from_file,
            cancel,
            add,
            query: String::new(),
            picked: HashSet::new(),
            imports: Rc::new(RefCell::new(Imports::default())),
        };
        dialog.set(cx, facts);
        dialog
    }

    // Returns the rows for the game's installed mods, filtered by the search.
    fn views(&self, cx: &mut Cx, facts: &Facts) -> Vec<PickView> {
        let members: HashSet<String> =
            facts.profile.as_ref().map(|p| p.mod_ids.iter().cloned().collect()).unwrap_or_default();
        let query = self.query.trim().to_lowercase();
        let shows = |name: &str| query.is_empty() || name.to_lowercase().contains(&query);
        let state = |key: &str| match (members.contains(key), self.picked.contains(key)) {
            (true, _) => PickState::Added,
            (false, checked) => PickState::Free(checked),
        };
        listed_mods(cx.stores)
            .into_iter()
            .filter(|entry| shows(&entry.name))
            .map(|entry| PickView {
                key: entry.mod_id.clone(),
                state: state(&entry.mod_id),
                meta: row_meta(&entry),
                thumb: entry.thumbnail_url.clone(),
                plain: false,
                bin: Some(tv("mods.add.uninstall", &[("name", Arg::Text(entry.name.clone()))])),
                name: entry.name.clone(),
            })
            .collect()
    }

    // Returns the picked mods on this PC that are not yet in the profile.
    fn chosen(&self, cx: &mut Cx, profile: Option<&ModProfile>) -> Vec<String> {
        let members: HashSet<String> = profile.map(|p| p.mod_ids.iter().cloned().collect()).unwrap_or_default();
        cx.stores
            .mods
            .mods
            .iter()
            .filter(|entry| self.picked.contains(&entry.mod_id) && !members.contains(&entry.mod_id))
            .map(|entry| entry.mod_id.clone())
            .collect()
    }

    // Redraws the count, the rows, the empty state and the Add button, picking mods just imported from a file.
    fn set(&mut self, cx: &mut Cx, facts: &Facts) {
        let folders = std::mem::take(&mut self.imports.borrow_mut().folders);
        if !folders.is_empty() {
            let names: Vec<String> = imported_names(&folders);
            let found: Vec<String> = cx
                .stores
                .mods
                .mods
                .iter()
                .filter(|entry| {
                    let plain = entry.folder_name.strip_prefix("DISABLED ").unwrap_or(&entry.folder_name);
                    names.iter().any(|name| name == plain)
                })
                .map(|entry| entry.mod_id.clone())
                .collect();
            if found.is_empty() {
                self.imports.borrow_mut().folders = folders;
            }
            self.picked.extend(found);
        }
        let profile = facts.profile_name();
        self.head.dress(cx, &tv("mods.add.title", &[("profile", Arg::Text(profile))]), facts.name);
        let listed = cx.stores.mods.mods.len();
        write(cx, self.count, label(&listed.to_string(), crate::views::sans(13.0, 500), white(0.55)));
        let views = self.views(cx, facts);
        if views != self.rows.iter().map(|row| row.view.clone()).collect::<Vec<_>>() {
            for row in self.rows.drain(..) {
                row.remove(cx);
            }
            for view in views.clone() {
                let row = PickRow::plant(cx, self.list, view);
                self.rows.push(row);
            }
        } else {
            for row in &mut self.rows {
                if let Some(thumb) = row.thumb.as_mut().filter(|thumb| thumb.waiting(cx)) {
                    thumb.set(cx, row.view.thumb.as_deref(), false);
                }
            }
        }
        let title = if listed == 0 { t("mods.add.noneLocal") } else { t("mods.library.noMatchTitle") };
        show_node(cx, self.empty, pick_empty_style(), views.is_empty());
        write(cx, self.empty_title, label(&title, crate::views::sans(14.0, 500), white(1.0)));
        show_node(cx, self.browse_slot, flow(), listed == 0 && facts.gamebanana);
        let picked = self.chosen(cx, facts.profile.as_ref()).len();
        let busy = !facts.current || facts.profile.is_none();
        self.add.set(
            cx,
            ButtonProps {
                label: add_label(picked),
                size: Size::Sm,
                disabled: picked == 0 || busy,
                ..ButtonProps::default()
            },
        );
    }

    // Carries out a press in the dialog, giving back what the page must do.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<SheetOut> {
        let id = self.id;
        if self.head.closed(cx, event) || self.cancel.event(cx, event).is_some() {
            return Some(SheetOut::Close);
        }
        match self.search.event(cx, event) {
            Some(SearchOut::Changed(query)) => {
                self.query = query;
                cx.stores.changed.insert(Changed::MODS);
                return Some(SheetOut::Took);
            }
            Some(SearchOut::Cleared) => {
                self.query.clear();
                cx.stores.changed.insert(Changed::MODS);
                return Some(SheetOut::Took);
            }
            None => {}
        }
        if self.empty_browse.event(cx, event).is_some() {
            return Some(SheetOut::Browse);
        }
        if self.from_file.event(cx, event).is_some() {
            let imports = Rc::downgrade(&self.imports);
            run_import(cx, id, None, move |_, installed| {
                if let Some(imports) = imports.upgrade() {
                    imports.borrow_mut().folders.extend(installed);
                }
            });
            return Some(SheetOut::Took);
        }
        if self.add.event(cx, event).is_some() {
            let profiles = &cx.stores.profiles;
            let active = profiles.profiles.iter().find(|p| p.id == profiles.active_id).cloned();
            if let Some(profile) = active {
                let local = self.chosen(cx, Some(&profile));
                add_picked(cx, id, profile, local);
            }
            return Some(SheetOut::Changed(true));
        }
        let mut pressed = None;
        for row in &mut self.rows {
            if let Some(press) = row.event(cx, event) {
                pressed = Some((row.view.key.clone(), press));
                break;
            }
        }
        let (key, press) = pressed?;
        match press {
            PickPress::Toggle => {
                if !self.picked.remove(&key) {
                    self.picked.insert(key);
                }
            }
            PickPress::Bin => {
                self.picked.remove(&key);
                if let Some(entry) = cx.stores.mods.mods.iter().find(|entry| entry.mod_id == key).cloned() {
                    let on = entry.enabled;
                    uninstall(cx, id, entry);
                    if on {
                        cx.stores.changed.insert(Changed::MODS);
                        return Some(SheetOut::Changed(false));
                    }
                }
            }
        }
        cx.stores.changed.insert(Changed::MODS);
        Some(SheetOut::Took)
    }

    // Removes the parts that keep their own layers.
    fn remove(self, cx: &mut Cx) {
        self.head.remove(cx);
        self.search.remove(cx);
        for row in self.rows {
            row.remove(cx);
        }
    }
}

// ------------ Where New Mods Go ------------
// Asks which profiles the mods that just came in go in, with the one in use picked. Any answer but Add leaves them in
// the mods list only, and they aren't asked about again.

struct PlaceMods {
    head: Head,
    list: NodeId,
    rows: Vec<PickRow>,
    later: ActionButton,
    add: ActionButton,
    mods: Vec<String>,
    picked: HashSet<String>,
}

// Returns the line under the question: the new mod's name, or how many there are.
pub(super) fn place_subtitle(mods: &[&ModEntry]) -> String {
    match mods {
        [one] => one.name.clone(),
        many => tv("mods.place.many", &count(many.len())),
    }
}

// Returns a row per profile with how many mods it holds, ticked while picked.
pub(super) fn place_views(stores: &Stores, picked: &HashSet<String>) -> Vec<PickView> {
    let profiles = &stores.profiles;
    let view = |profile: &ModProfile| PickView {
        key: profile.id.clone(),
        name: profile.name.clone(),
        meta: match profile.id == profiles.active_id {
            true => tv("mods.place.inUse", &count(profile.mod_ids.len())),
            false => tv("mods.place.mods", &count(profile.mod_ids.len())),
        },
        thumb: None,
        plain: true,
        state: PickState::Free(picked.contains(&profile.id)),
        bin: None,
    };
    profiles.profiles.iter().map(view).collect()
}

impl PlaceMods {
    // Plants the question with the profile in use picked.
    fn plant(cx: &mut Cx, parent: NodeId, facts: &Facts) -> PlaceMods {
        let head = Head::plant(cx, parent);
        let margin = Edges { left: Dim::Px(-8.0), right: Dim::Px(-8.0), ..Edges::all(Dim::Px(0.0)) };
        let list = column(cx, parent, Style { gap: (0.0, 2.0), margin, ..flow() });
        let (_, right) = plant_footer(cx, parent);
        let later = ActionButton::plant(cx, right, sm(t("common.notNow")));
        let add = ActionButton::plant(cx, right, sm(t("mods.place.add")));
        let picked = facts.profile.iter().map(|profile| profile.id.clone()).collect();
        let mut dialog = PlaceMods { head, list, rows: Vec::new(), later, add, mods: Vec::new(), picked };
        dialog.set(cx, facts);
        dialog
    }

    // Redraws the question for the mods still new, closing it when none are left.
    fn set(&mut self, cx: &mut Cx, facts: &Facts) -> Option<SheetOut> {
        if !facts.current {
            return None;
        }
        let new = cx.stores.mods.new_mods();
        if new.is_empty() {
            return Some(SheetOut::Close);
        }
        let subtitle = place_subtitle(&new);
        self.mods = new.iter().map(|entry| entry.mod_id.clone()).collect();
        self.head.dress(cx, &t("mods.place.title"), &subtitle);
        let views = place_views(cx.stores, &self.picked);
        if !views.iter().eq(self.rows.iter().map(|row| &row.view)) {
            for row in self.rows.drain(..) {
                row.remove(cx);
            }
            for view in views {
                let row = PickRow::plant(cx, self.list, view);
                self.rows.push(row);
            }
        }
        self.add.set(cx, ButtonProps { disabled: self.picked.is_empty(), ..sm(t("mods.place.add")) });
        None
    }

    // Returns the answer for the mods asked about: the picked profiles, or none of them.
    fn answer(&self, add: bool) -> SheetOut {
        let profiles = if add { self.picked.iter().cloned().collect() } else { Vec::new() };
        SheetOut::Place(self.mods.clone(), profiles)
    }

    // Ticks the pressed profile, or gives back the answer.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<SheetOut> {
        if self.head.closed(cx, event) || self.later.event(cx, event).is_some() {
            return Some(self.answer(false));
        }
        if self.add.event(cx, event).is_some() {
            return Some(self.answer(true));
        }
        let key = self.rows.iter_mut().find_map(|row| row.event(cx, event).map(|_| row.view.key.clone()))?;
        if !self.picked.remove(&key) {
            self.picked.insert(key);
        }
        cx.stores.changed.insert(Changed::MODS);
        Some(SheetOut::Took)
    }

    // Removes the parts that keep their own layers.
    fn remove(self, cx: &mut Cx) {
        self.head.remove(cx);
        for row in self.rows {
            row.remove(cx);
        }
    }
}

// ------------ New Profile ------------
// A name for a new, empty profile; Enter or Create makes it and puts it in use. A name already taken says so.

struct NameProfile {
    head: Head,
    frame: NodeId,
    field: NodeId,
    error: NodeId,
    cancel: ActionButton,
    create: ActionButton,
    focused: bool,
    taken: Vec<ModProfile>,
}

// Returns the name field's frame, its border turning to the accent while focused.
fn name_frame(focused: bool) -> BoxLook {
    let line = if focused { Color { a: 0.6, ..ACCENT_B } } else { white(0.15) };
    plate(black(0.3), Some((line, false)), RADIUS_UI)
}

impl NameProfile {
    // Plants the head, the labelled name field, the hidden taken line and the footer.
    fn plant(cx: &mut Cx, parent: NodeId, facts: &Facts) -> NameProfile {
        let head = Head::plant(cx, parent);
        head.dress(cx, &t("mods.newProfile.title"), facts.name);
        let spot = column(cx, parent, Style { gap: (0.0, 6.0), ..flow() });
        let words = put(cx, spot, plain_text(), flow());
        write(cx, words, label(&t("mods.newProfile.label"), crate::views::sans(12.5, 500), white(0.7)));
        let frame = put(cx, spot, Content::Box(name_frame(false)), Style { padding: pad(13.0, 10.0), ..flow() });
        let placeholder = t("mods.newProfile.placeholder");
        let look = FieldLook {
            text: label("", crate::views::sans(13.0, 400), white(1.0)),
            placeholder: placeholder.clone(),
            placeholder_color: white(0.35),
            caret: white(1.0),
            selection: SELECTION,
            mask: false,
            max_len: Some(NAME_LIMIT),
            digits: false,
            hidden: false,
        };
        let field = put(cx, frame, Content::Field(look), shrinking(1.0));
        let error = put(cx, spot, plain_text(), flow());
        if let Some(scene) = cx.scene() {
            scene.set_input(frame, Input { hit: Hit::Box, cursor: Cursor::Text, ..Input::default() });
            scene.set_input(field, field::INPUT);
            scene.set_access(field, Access::new(Role::TextInput, &t("mods.newProfile.label")));
        }
        let (_, right) = plant_footer(cx, parent);
        let cancel = ActionButton::plant(cx, right, sm(t("common.cancel")));
        let create = ActionButton::plant(cx, right, sm(t("mods.newProfile.create")));
        let mut dialog = NameProfile { head, frame, field, error, cancel, create, focused: false, taken: Vec::new() };
        dialog.set(cx, facts);
        dialog
    }

    // Returns the typed name.
    fn typed(&self, cx: &mut Cx) -> String {
        cx.scene().map(|scene| field::value(scene, self.field)).unwrap_or_default()
    }

    // Redraws the taken line and Create from the typed name.
    fn set(&mut self, cx: &mut Cx, _facts: &Facts) {
        self.taken = cx.stores.profiles.profiles.clone();
        self.check(cx);
    }

    // Shows whether the typed name is taken and whether Create can run.
    fn check(&mut self, cx: &mut Cx) {
        let name = self.typed(cx);
        let taken = name_taken(&self.taken, &name);
        write(cx, self.error, label(&t("mods.newProfile.taken"), crate::views::sans(12.0, 400), DANGER_SOFT));
        show_node(cx, self.error, flow(), taken);
        let props = ButtonProps {
            label: t("mods.newProfile.create"),
            size: Size::Sm,
            disabled: name.trim().is_empty() || taken,
            ..ButtonProps::default()
        };
        self.create.set(cx, props);
    }

    // Gives back the name to create when it can be made.
    fn submit(&mut self, cx: &mut Cx) -> Option<SheetOut> {
        let name = self.typed(cx).trim().to_string();
        if name.is_empty() || name_taken(&self.taken, &name) {
            return Some(SheetOut::Took);
        }
        Some(SheetOut::Create(name))
    }

    // Follows typing, Enter, focus and the buttons.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<SheetOut> {
        if self.head.closed(cx, event) || self.cancel.event(cx, event).is_some() {
            return Some(SheetOut::Close);
        }
        if self.create.event(cx, event).is_some() {
            return self.submit(cx);
        }
        match event {
            Event::Submit { node } if *node == self.field => self.submit(cx),
            Event::Edited { node } if *node == self.field => {
                self.check(cx);
                Some(SheetOut::Took)
            }
            Event::Focus { node, .. } => {
                let focused = *node == Some(self.field);
                if focused != self.focused {
                    self.focused = focused;
                    if let Some(scene) = cx.scene() {
                        scene.set_content(self.frame, Content::Box(name_frame(focused)));
                    }
                }
                None
            }
            Event::Click { node, .. } if *node == self.frame => {
                if let Some(scene) = cx.scene() {
                    focus::focus(scene, Some(self.field), false);
                }
                Some(SheetOut::Took)
            }
            _ => None,
        }
    }

    // Removes the parts that keep their own layers.
    fn remove(self, cx: &mut Cx) {
        self.head.remove(cx);
    }
}
