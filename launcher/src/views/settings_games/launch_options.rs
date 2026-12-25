// ------------ Game Launch Options ------------
// The "Launch options" and "Danger zone" groups of Settings, Games: DirectX, download quality and server, Steam, launch
// arguments, a custom launcher, and uninstalling. Also the card and text rows the parts draw with.

use super::*;

const SELECTION: Color = Color { r: 0, g: 120, b: 215, a: 1.0 };
const ARGS_WIDTH: f32 = 220.0;

// ------------ Card Rows ------------
// A setting card that comes and goes in its own slot, so it keeps its place in the box, with a row of controls:
// buttons (each with an optional tip), segments, dropdowns and switches. Each control has an id; the event says which.

#[derive(Clone, Debug, PartialEq)]
pub enum Control {
    Button { id: &'static str, props: ButtonProps, tip: Option<String> },
    Segments { id: &'static str, props: SegmentProps },
    Select { id: &'static str, props: SelectProps },
    Toggle { id: &'static str, props: ToggleProps },
}

impl Control {
    // Returns the control's id and kind, so a change of kind or tip plants it again.
    fn key(&self) -> (&'static str, u8) {
        match self {
            Control::Button { id, tip, .. } => (id, if tip.is_some() { 1 } else { 0 }),
            Control::Segments { id, .. } => (id, 2),
            Control::Toggle { id, .. } => (id, 3),
            Control::Select { id, .. } => (id, 4),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Picked {
    Pressed(&'static str),
    Segment(&'static str, String),
    Chosen(&'static str, String),
    Toggled(&'static str, bool),
}

enum Planted {
    Button(Option<Hint>, ActionButton),
    Segments(SegmentedControl),
    Select(Select),
    Toggle(Toggle),
}

pub struct CardRow {
    pub slot: NodeId,
    pub card: Option<SettingCard>,
    planted: Vec<((&'static str, u8), Planted)>,
}

impl CardRow {
    // Adds the empty slot a setting card comes and goes in, keeping its place in the box.
    pub fn plant(cx: &mut Cx<'_>, parent: NodeId) -> CardRow {
        let slot = match cx.scene() {
            Some(scene) => {
                let slot = scene.add(parent, Content::Group);
                scene.set_style(slot, Style { direction: Direction::Column, ..flow() });
                slot
            }
            None => parent,
        };
        CardRow { slot, card: None, planted: Vec::new() }
    }

    // Shows the card with its controls, planting them again only when their kinds change, or removes it.
    pub fn set(&mut self, cx: &mut Cx<'_>, shown: Option<(CardProps, Vec<Control>)>) {
        let Some((props, controls)) = shown else {
            self.unplant(cx);
            if let Some(card) = self.card.take() {
                card.remove(cx);
            }
            return;
        };
        let card = match self.card.as_mut() {
            Some(card) => {
                card.set(cx, props);
                card
            }
            None => self.card.insert(SettingCard::plant(cx, self.slot, props)),
        };
        let control = card.control;
        if controls.iter().map(Control::key).ne(self.planted.iter().map(|(key, _)| *key)) {
            self.unplant(cx);
            for wanted in &controls {
                let planted = match wanted {
                    Control::Button { props, tip, .. } => match tip {
                        Some(tip) => {
                            let shown = HintProps { tip: Some(tip.clone()), placement: Placement::Bottom, wrap: None };
                            let mut hint = Hint::plant(cx, control, shown);
                            let button = ActionButton::plant(cx, hint.node, props.clone());
                            hint.focus_with(button.node);
                            Planted::Button(Some(hint), button)
                        }
                        None => Planted::Button(None, ActionButton::plant(cx, control, props.clone())),
                    },
                    Control::Segments { props, .. } => {
                        Planted::Segments(SegmentedControl::plant(cx, control, props.clone()))
                    }
                    Control::Select { props, .. } => Planted::Select(Select::plant(cx, control, props.clone())),
                    Control::Toggle { props, .. } => Planted::Toggle(Toggle::plant(cx, control, props.clone())),
                };
                self.planted.push((wanted.key(), planted));
            }
        }
        for ((_, planted), wanted) in self.planted.iter_mut().zip(controls) {
            match (planted, wanted) {
                (Planted::Button(hint, button), Control::Button { props, tip, .. }) => {
                    if let Some(hint) = hint.as_mut() {
                        hint.set(cx, HintProps { tip, placement: Placement::Bottom, wrap: None });
                    }
                    button.set(cx, props);
                }
                (Planted::Segments(segments), Control::Segments { props, .. }) => segments.set(cx, props),
                (Planted::Select(select), Control::Select { props, .. }) => select.set(cx, props),
                (Planted::Toggle(toggle), Control::Toggle { props, .. }) => toggle.set(cx, props),
                _ => {}
            }
        }
    }

    // Gives every dropdown on the card the same width, or sizes them to their options again.
    pub fn fix_select_width(&mut self, cx: &mut Cx<'_>, width: Option<f32>) {
        for (_, planted) in &mut self.planted {
            if let Planted::Select(select) = planted {
                select.fix_width(cx, width);
            }
        }
    }

    // Removes the card and its controls.
    pub fn remove(mut self, cx: &mut Cx<'_>) {
        self.set(cx, None);
    }

    // Removes every control from the card, leaving the card itself.
    fn unplant(&mut self, cx: &mut Cx<'_>) {
        for (_, planted) in self.planted.drain(..) {
            match planted {
                Planted::Button(hint, button) => match hint {
                    Some(hint) => hint.remove(cx),
                    None => button.remove(cx),
                },
                Planted::Segments(segments) => segments.remove(cx),
                Planted::Select(select) => select.remove(cx),
                Planted::Toggle(toggle) => toggle.remove(cx),
            }
        }
    }

    // Returns which control was pressed, switched or set to a new segment or option, or nothing.
    pub fn event(&mut self, cx: &mut Cx<'_>, event: &Event) -> Option<Picked> {
        for ((id, _), planted) in &mut self.planted {
            match planted {
                Planted::Button(hint, button) => {
                    if let Some(hint) = hint.as_mut() {
                        hint.event(cx, event);
                    }
                    if button.event(cx, event).is_some() {
                        return Some(Picked::Pressed(id));
                    }
                }
                Planted::Segments(segments) => {
                    if let Some(value) = segments.event(cx, event) {
                        return Some(Picked::Segment(id, value));
                    }
                }
                Planted::Select(select) => {
                    if let Some(value) = select.event(cx, event) {
                        return Some(Picked::Chosen(id, value));
                    }
                }
                Planted::Toggle(toggle) => {
                    if let Some(on) = toggle.event(cx, event) {
                        return Some(Picked::Toggled(id, on));
                    }
                }
            }
        }
        None
    }
}

// ------------ Text Rows ------------
// A card with a one-line box 220 px wide, saved to its config key when it loses the focus or on Enter (never
// mid-composition). The launch arguments box is dimmed while a custom launcher takes over.

// Returns the text box's frame, outlined in the focus color while focused.
fn args_frame(look: InputLook, focused: bool) -> BoxLook {
    plate(look.fill, Some((if focused { look.focused } else { look.border }, false)), look.radius)
}

// Returns the text field's look with the given placeholder: its text, caret and selection colors.
fn args_look(placeholder: String) -> FieldLook {
    FieldLook {
        text: label("", crate::views::sans(12.5, 400), TEXT_INPUT.text),
        placeholder,
        placeholder_color: TEXT_INPUT.placeholder,
        caret: TEXT_INPUT.text,
        selection: SELECTION,
        mask: false,
        max_len: None,
        digits: false,
        hidden: false,
    }
}

type TextAccess = (fn(&GameConfig) -> String, fn(&mut GameConfig, String));

pub(in crate::views) struct TextRow {
    pub(in crate::views) row: CardRow,
    key: &'static str,
    placeholder: &'static str,
    read: fn(&GameConfig) -> String,
    write: fn(&mut GameConfig, String),
    frame: Option<(NodeId, NodeId)>,
    loaded: Option<GameId>,
    saved: String,
    focused: bool,
    worded: String,
    wide: bool,
}

impl TextRow {
    // Adds an empty text row for a game config key, with the strings key of its placeholder.
    pub(in crate::views) fn plant(
        cx: &mut Cx<'_>,
        parent: NodeId,
        key: &'static str,
        placeholder: &'static str,
        read: fn(&GameConfig) -> String,
        write: fn(&mut GameConfig, String),
    ) -> TextRow {
        let row = CardRow::plant(cx, parent);
        let (frame, loaded, saved, focused, worded) = (None, None, String::new(), false, String::new());
        TextRow { row, key, placeholder, read, write, frame, loaded, saved, focused, worded, wide: false }
    }

    // Lets the box take the card's spare width instead of its fixed one.
    pub(in crate::views) fn widen(mut self) -> TextRow {
        self.wide = true;
        self
    }

    // Shows the card and its box, loading the game's saved text when the game changes, or removes them.
    pub(in crate::views) fn dress(&mut self, cx: &mut Cx<'_>, props: Option<CardProps>, disabled: bool, id: GameId) {
        let Some(props) = props else {
            self.row.set(cx, None);
            (self.frame, self.loaded, self.focused) = (None, None, false);
            self.saved.clear();
            return;
        };
        let title = props.title.clone();
        self.row.set(cx, Some((props, Vec::new())));
        let control = self.row.card.as_ref().map(|card| card.control);
        let read = self.read;
        let saved = config_of(cx, id).map(|config| read(&config));
        let (Some(control), Some(scene)) = (control, cx.scene()) else {
            return;
        };
        let (placeholder, wide) = (t(self.placeholder), self.wide);
        let (frame, input) = *self.frame.get_or_insert_with(|| {
            let frame = scene.add(control, Content::Box(args_frame(TEXT_INPUT, false)));
            let padding = Edges { top: 9.0, right: 13.0, bottom: 9.0, left: 13.0 };
            let (width, grow) = if wide { (Dim::Auto, 1.0) } else { (Dim::Px(ARGS_WIDTH), 0.0) };
            let min = (Dim::Px(ARGS_WIDTH), Dim::Auto);
            scene.set_style(frame, Style { size: (width, Dim::Auto), min, padding, shrink: 0.0, grow, ..flow() });
            if wide {
                let spread = Style { align: Align::Center, grow: 1.0, shrink: 0.0, ..flow() };
                scene.set_style(control, spread);
            }
            let input = scene.add(frame, Content::Field(args_look(placeholder.clone())));
            let size = (Dim::Auto, Dim::Px(18.75));
            scene.set_style(input, Style { grow: 1.0, min: (Dim::Px(0.0), Dim::Auto), size, ..flow() });
            (frame, input)
        });
        let cursor = if disabled { Cursor::NotAllowed } else { Cursor::Text };
        scene.set_input(frame, Input { hit: Hit::Box, cursor, disabled, ..Input::default() });
        scene.set_input(input, Input { disabled, ..field::INPUT });
        if placeholder != self.worded {
            self.worded = placeholder.clone();
            scene.set_content(input, Content::Field(args_look(placeholder)));
        }
        scene.set_access(input, Access::new(Role::TextInput, &title));
        if self.loaded == Some(id) {
            return;
        }
        match saved {
            Some(saved) => {
                field::set_value(scene, input, &saved);
                (self.saved, self.loaded) = (saved, Some(id));
            }
            None if self.loaded.is_some() => {
                field::set_value(scene, input, "");
                (self.saved, self.loaded) = (String::new(), None);
            }
            None => {}
        }
    }

    // Saves the text on Enter or when the box loses focus, never mid-composition, unless unchanged.
    pub(in crate::views) fn event(&mut self, cx: &mut Cx<'_>, event: &Event, id: GameId) -> bool {
        let Some((frame, input)) = self.frame else {
            return false;
        };
        let save = match event {
            Event::Submit { node } if *node == input => true,
            Event::Focus { node, .. } => {
                let focused = *node == Some(input);
                let left = self.focused && !focused;
                self.focused = focused;
                if let Some(scene) = cx.scene() {
                    scene.set_content(frame, Content::Box(args_frame(TEXT_INPUT, focused)));
                }
                left
            }
            Event::Click { node, .. } if *node == frame => {
                if let Some(scene) = cx.scene() {
                    peebify_ui::focus::focus(scene, Some(input), false);
                }
                return true;
            }
            _ => false,
        };
        if !save {
            return false;
        }
        let Some(scene) = cx.scene() else {
            return false;
        };
        if field::composing(scene, input) {
            return false;
        }
        let trimmed = field::value(scene, input).trim().to_string();
        if trimmed == self.saved {
            return false;
        }
        self.saved = trimmed.clone();
        let (write, kept) = (self.write, trimmed.clone());
        remember_config(cx, id, move |config| write(config, kept));
        set_config_value(cx, &format!("games.{}.{}", id.as_str(), self.key), json!(trimmed), |_, _, _| {});
        matches!(event, Event::Submit { .. })
    }
}

// ------------ The Groups ------------

pub struct LaunchOptions {
    launch: SettingsGroup,
    danger: SettingsGroup,
    directx: CardRow,
    quality: CardRow,
    server: CardRow,
    steam: CardRow,
    args: TextRow,
    program: Program,
    pub(super) clear: NodeId,
    uninstall: CardRow,
}

// Returns the quality row's description: custom launcher, Steam locked, pending change or the sizes.
fn quality_description(facts: &Facts, quality: &QualityState, custom: bool) -> String {
    let name = facts.actions.game.name;
    let label = quality_label(quality.quality);
    if custom {
        return t("maintenance.customLauncherOverrides");
    }
    if quality.steam_locked {
        let locked = [("game", Arg::Text(name.to_string())), ("quality", Arg::Text(label.clone()))];
        let mut text = tv("maintenance.resourceQuality.steamLocked", &locked);
        if quality.pending {
            text.push(' ');
            text.push_str(&tv("maintenance.resourceQuality.steamMissing", &[("quality", Arg::Text(label))]));
        }
        return text;
    }
    if quality.pending {
        let vars = [("installed", Arg::Text(quality.installed_label.clone())), ("quality", Arg::Text(label))];
        return tv("maintenance.resourceQuality.pending", &vars);
    }
    let key = if facts.actions.installed {
        "maintenance.resourceQuality.description"
    } else {
        "maintenance.resourceQuality.descriptionNotInstalled"
    };
    t(key) + &quality_sizes(quality)
}

// Returns the install size of each quality the game reports, or an empty string when unknown.
pub fn quality_sizes(quality: &QualityState) -> String {
    let Some(sizes) = quality.sizes.as_ref() else {
        return String::new();
    };
    let parts: Vec<String> = RESOURCE_QUALITY_OPTIONS
        .iter()
        .filter_map(|option| {
            let size = sizes.get(&option.value)?;
            let vars = [
                ("quality", Arg::Text(quality_label(option.value))),
                ("size", Arg::Text(fmt_bytes(size.install_bytes))),
            ];
            Some(tv("maintenance.qualitySize", &vars))
        })
        .collect();
    if parts.is_empty() {
        String::new()
    } else {
        format!(" {}.", parts.join(" · "))
    }
}

// Returns the download server card of an entry that offers more than one server, locked once anything is installed.
fn server_card(facts: &Facts, busy: bool) -> Option<(CardProps, Vec<Control>)> {
    let servers = region(facts.actions.id).map(|entry| entry.servers).filter(|servers| !servers.is_empty())?;
    let locked = facts.actions.installed || facts.actions.partial;
    let chosen = servers.iter().find(|(server, _)| *server == facts.server_region).unwrap_or(&servers[0]).0;
    let segments = SegmentProps {
        options: servers.iter().map(|(server, key)| (server.to_string(), t(key))).collect(),
        value: chosen.to_string(),
        disabled: locked || busy,
        aria: Some(t("maintenance.serverRegion.title")),
        ..SegmentProps::default()
    };
    let key = if locked { "maintenance.serverRegion.locked" } else { "maintenance.serverRegion.description" };
    let card = CardProps {
        title: t("maintenance.serverRegion.title"),
        description: Some(t(key)),
        icon: icon(GLOBE),
        ..CardProps::default()
    };
    Some((card, vec![Control::Segments { id: "server", props: segments }]))
}

impl LaunchOptions {
    // Builds the Launch options and Danger zone groups with an empty slot for each card.
    pub fn plant(cx: &mut Cx<'_>, parent: NodeId) -> LaunchOptions {
        let launch = SettingsGroup::plant(cx, parent, GroupProps::default());
        let body = launch.body.node;
        let directx = CardRow::plant(cx, body);
        let quality = CardRow::plant(cx, body);
        let server = CardRow::plant(cx, body);
        let steam = CardRow::plant(cx, body);
        let (read, write): TextAccess = (|config| config.launch_args.clone(), |config, text| config.launch_args = text);
        let args = TextRow::plant(cx, body, "launchArgs", "maintenance.launchArgs.placeholder", read, write);
        let program = Program::plant(cx, body);
        let danger = SettingsGroup::plant(cx, parent, GroupProps::default());
        let clear = CardRow::plant(cx, danger.body.node).slot;
        let uninstall = CardRow::plant(cx, danger.body.node);
        LaunchOptions { launch, danger, directx, quality, server, steam, args, program, clear, uninstall }
    }

    // Refreshes the DirectX, quality, server, Steam, arguments and custom launcher cards for the game.
    pub fn update(&mut self, cx: &mut Cx<'_>, facts: &Facts) {
        let id = facts.actions.id;
        let shown = facts.actions.game;
        let installed = facts.actions.installed;
        let custom = !facts.custom_launcher.is_empty();
        let busy = facts.actions.job_active || facts.actions.running;
        let label = Some(t("maintenance.groups.launchOptions"));
        self.launch.set(cx, GroupProps { label, ..GroupProps::default() });
        let directx = shown.graphics_api_choice.then(|| {
            let description = if custom {
                t("maintenance.customLauncherOverrides")
            } else if facts.mods_force_dx11 {
                tv("maintenance.directx.modsForceDx11", &named(shown.name))
            } else {
                t("maintenance.directx.description")
            };
            let api =
                cx.stores.customization.graphics_api.get(&id).copied().unwrap_or_else(|| default_graphics_api(id));
            let value = if facts.mods_force_dx11 { "dx11" } else { api.as_str() };
            let options =
                GRAPHICS_APIS.iter().map(|(api, name)| (api.as_str().to_string(), name.to_string())).collect();
            let segments = SegmentProps {
                options,
                value: value.to_string(),
                aria: Some(t("maintenance.directx.ariaLabel")),
                ..SegmentProps::default()
            };
            let card = CardProps {
                title: "DirectX".to_string(),
                description: Some(description),
                icon: icon(CPU),
                disabled: !installed || facts.mods_force_dx11 || custom,
                ..CardProps::default()
            };
            (card, vec![Control::Segments { id: "api", props: segments }])
        });
        self.directx.set(cx, directx);
        let quality = shown.resource_quality_choice.then(|| {
            let state = &facts.quality;
            let mut controls = Vec::new();
            if state.pending {
                let props = button(t("maintenance.voiceLanguage.applyNow"), busy);
                controls.push(Control::Button { id: "apply", props, tip: None });
            }
            if installed {
                let props = button(t("maintenance.resourceQuality.checkButton"), busy || state.checking);
                controls.push(Control::Button {
                    id: "check",
                    props,
                    tip: Some(t("maintenance.resourceQuality.checkTip")),
                });
            }
            let options = RESOURCE_QUALITY_OPTIONS
                .iter()
                .map(|option| (option.value.as_str().to_string(), option.label()))
                .collect();
            let segments = SegmentProps {
                options,
                value: state.quality.as_str().to_string(),
                disabled: state.steam_locked,
                aria: Some(t("maintenance.resourceQuality.title")),
                ..SegmentProps::default()
            };
            controls.push(Control::Segments { id: "quality", props: segments });
            let card = CardProps {
                title: t("maintenance.resourceQuality.title"),
                description: Some(quality_description(facts, state, custom)),
                icon: icon(LAYERS),
                disabled: custom,
                ..CardProps::default()
            };
            (card, controls)
        });
        self.quality.set(cx, quality);
        self.server.set(cx, server_card(facts, busy));
        let steam = facts.actions.steam.as_ref().map(|steam| {
            let add = || {
                let props = button(t("maintenance.addToSteam.add"), !installed);
                Control::Button { id: "addToSteam", props, tip: None }
            };
            if !steam.is_steam_install {
                let card = CardProps {
                    title: t("maintenance.addToSteam.title"),
                    description: Some(tv("maintenance.addToSteam.description", &named(shown.name))),
                    icon: icon(GAMEPAD_2),
                    disabled: !installed,
                    ..CardProps::default()
                };
                return (card, vec![add()]);
            }
            let key = match (steam.steam_found, steam.takeover) {
                (false, _) => "maintenance.steam.notFound",
                (true, true) => "maintenance.steam.direct",
                (true, false) => "maintenance.steam.found",
            };
            let toggle = ToggleProps {
                checked: steam.launch_via_steam && steam.steam_found,
                disabled: !steam.steam_found,
                aria: Some(t("maintenance.steam.title")),
                compact: false,
            };
            let card = CardProps {
                title: t("maintenance.steam.title"),
                description: Some(tv(key, &named(shown.name))),
                icon: icon(GAMEPAD_2),
                disabled: !steam.steam_found,
                ..CardProps::default()
            };
            let left = (steam.takeover && !steam.in_library).then(add);
            (card, left.into_iter().chain([Control::Toggle { id: "steam", props: toggle }]).collect())
        });
        self.steam.set(cx, steam);
        let args_key =
            if custom { "maintenance.customLauncherOverrides" } else { "maintenance.launchArgs.description" };
        let args = CardProps {
            title: t("maintenance.launchArgs.title"),
            description: Some(t(args_key)),
            icon: icon(TERMINAL_SQUARE),
            disabled: custom,
            ..CardProps::default()
        };
        self.args.dress(cx, Some(args), custom, id);
        self.program.update(cx, id, &facts.custom_launcher);
        self.update_danger(cx, facts);
    }

    // Refreshes the uninstall card, switching to discard for a partial install and showing any blocker.
    fn update_danger(&mut self, cx: &mut Cx<'_>, facts: &Facts) {
        let actions = &facts.actions;
        let label = Some(t("maintenance.groups.dangerZone"));
        self.danger.set(cx, GroupProps { label, ..GroupProps::default() });
        let blocker = actions.uninstall_blocker.clone().filter(|_| actions.installed || actions.partial);
        let description = blocker.clone().unwrap_or_else(|| {
            t(match (actions.partial, actions.steam_copy) {
                (true, _) => "maintenance.uninstall.partial",
                (false, true) => "maintenance.uninstall.steamCopy",
                (false, false) => "maintenance.uninstall.description",
            })
        });
        let (title, word) = if actions.partial {
            ("maintenance.uninstall.discardTitle", "maintenance.uninstall.discard")
        } else {
            ("maintenance.uninstall.uninstallTitle", "common.uninstall")
        };
        let card =
            CardProps { title: t(title), description: Some(description), icon: icon(TRASH_2), ..CardProps::default() };
        let disabled = (!actions.installed && !actions.partial) || actions.uninstall_blocker.is_some();
        let props = button(t(word), disabled);
        self.uninstall.set(cx, Some((card, vec![Control::Button { id: "uninstall", props, tip: None }])));
    }

    // Carries out a used control, such as saving DirectX, quality, Steam, a launcher or uninstalling.
    pub fn event(&mut self, cx: &mut Cx<'_>, event: &Event, id: GameId) -> bool {
        if self.args.event(cx, event, id) || self.program.event(cx, event, id) {
            return true;
        }
        let rows = [&mut self.directx, &mut self.quality, &mut self.server, &mut self.steam];
        let picked = rows.into_iter().chain([&mut self.uninstall]).find_map(|row| row.event(cx, event));
        let Some(picked) = picked else {
            return false;
        };
        match picked {
            Picked::Segment("api", value) => {
                if let Some((api, _)) = GRAPHICS_APIS.iter().find(|(api, _)| api.as_str() == value) {
                    set_graphics_api(cx, id, *api);
                }
            }
            Picked::Segment("quality", value) => {
                if let Ok(quality) = value.parse() {
                    set_quality(cx, id, quality, true);
                }
            }
            Picked::Segment("server", value) => {
                let key = format!("games.{}.serverRegion", id.as_str());
                set_config_value(cx, &key, json!(value.clone()), move |cx, _, saved| {
                    if saved {
                        remember_config(cx, id, |config| config.server_region = value);
                    }
                });
            }
            Picked::Pressed("apply") => apply_quality(cx, id, true),
            Picked::Pressed("check") => check_quality(cx, id, true),
            Picked::Toggled("steam", on) => {
                if let Some(steam) = GameActions::of(cx, id).steam {
                    set_steam(cx, id, SteamInstall { launch_via_steam: on, ..steam });
                }
                let key = format!("games.{}.launchViaSteam", id.as_str());
                set_config_value(cx, &key, json!(on), move |cx, _, _| load_quality(cx, id, true));
            }
            Picked::Pressed("addToSteam") => add_to_steam(cx, id),
            Picked::Pressed("uninstall") => GameActions::of(cx, id).confirm_uninstall(cx),
            _ => return false,
        }
        true
    }

    // Removes every card row and both groups.
    pub fn remove(self, cx: &mut Cx<'_>) {
        for row in [self.directx, self.quality, self.server, self.steam, self.args.row, self.uninstall] {
            row.remove(cx);
        }
        self.program.remove(cx);
        self.launch.remove(cx);
        self.danger.remove(cx);
    }
}

// ------------ Another Program ------------
// The card that hands the start to another program: Choose… alone until one is picked, then the program's name and
// folder under the title and a nested row for the arguments it is started with, such as a switch that skips its window.

struct Program {
    row: CardRow,
    chip: Option<(Hint, NodeId, NodeId)>,
    args: TextRow,
}

impl Program {
    // Builds the program card and the empty arguments row under it.
    fn plant(cx: &mut Cx<'_>, parent: NodeId) -> Program {
        let row = CardRow::plant(cx, parent);
        let (read, write): TextAccess =
            (|config| config.custom_launcher_args.clone(), |config, text| config.custom_launcher_args = text);
        let placeholder = "maintenance.customLauncher.argsPlaceholder";
        let args = TextRow::plant(cx, parent, "customLauncherArgs", placeholder, read, write).widen();
        Program { row, chip: None, args }
    }

    // Refreshes the card for the chosen program, or shows the bare card with Choose… when there is none.
    fn update(&mut self, cx: &mut Cx<'_>, id: GameId, path: &str) {
        let chosen = !path.is_empty();
        let card = CardProps {
            title: t("maintenance.customLauncher.title"),
            description: (!chosen).then(|| t("maintenance.customLauncher.description")),
            icon: icon(ROCKET),
            ..CardProps::default()
        };
        let pick = if chosen { "maintenance.customLauncher.change" } else { "maintenance.customLauncher.choose" };
        let mut controls = vec![Control::Button { id: "choose", props: button(t(pick), false), tip: None }];
        if chosen {
            let clear = t("maintenance.customLauncher.clear");
            let cross = Some(Icon { shape: X, size: 16.0, spin: false });
            let props = ButtonProps { icon: cross, aria: Some(clear.clone()), ..ButtonProps::default() };
            controls.push(Control::Button { id: "clear", props, tip: Some(clear) });
        }
        self.row.set(cx, Some((card, controls)));
        self.show_chip(cx, chosen.then_some(path));
        let args = chosen.then(|| CardProps {
            title: t("maintenance.customLauncher.argsTitle"),
            description: Some(t("maintenance.customLauncher.argsDescription")),
            nested: true,
            ..CardProps::default()
        });
        self.args.dress(cx, args, false, id);
    }

    // Shows the program's name and folder under the card's title, with the full path on hover, or takes them away.
    fn show_chip(&mut self, cx: &mut Cx<'_>, path: Option<&str>) {
        let detail = self.row.card.as_ref().map(|card| card.detail);
        let (Some(path), Some(detail)) = (path, detail) else {
            if let Some((hint, _, _)) = self.chip.take() {
                hint.remove(cx);
            }
            return;
        };
        let room = PATH_MEASURE * measure_of(cx);
        let tip = HintProps { tip: Some(path.to_string()), placement: Placement::Bottom, wrap: None };
        let (name, folder) = match self.chip.as_mut() {
            Some((hint, name, folder)) => {
                hint.set(cx, tip);
                (*name, *folder)
            }
            None => {
                let hint = Hint::plant(cx, detail, tip);
                let Some(scene) = cx.scene() else {
                    return;
                };
                let margin = Edges { top: Dim::Px(6.0), ..Edges::all(Dim::Px(0.0)) };
                let shrinks = (Dim::Px(0.0), Dim::Auto);
                scene.set_style(hint.node, Style { margin, align_self: Some(Align::Start), min: shrinks, ..flow() });
                let look = plate(white(0.05), Some((white(0.1), false)), RADIUS_TILE);
                let chip = scene.add(hint.node, Content::Box(look));
                let padding = Edges { top: 5.0, right: 10.0, bottom: 5.0, left: 10.0 };
                scene.set_style(chip, Style { align: Align::Center, gap: (8.0, 0.0), padding, min: shrinks, ..flow() });
                plant_icon(scene, chip, Icon { shape: APP_WINDOW, size: 14.0, spin: false }, white(0.6));
                let name = scene.add(chip, plain_text());
                scene.set_style(name, Style { shrink: 0.0, ..flow() });
                let folder = scene.add(chip, plain_text());
                for text in [name, folder] {
                    scene.set_input(text, Input { hit: Hit::None, ..Input::default() });
                }
                self.chip = Some((hint, name, folder));
                (name, folder)
            }
        };
        let file = std::path::Path::new(path);
        let file_name = file.file_name().map_or_else(|| path.to_string(), |name| name.to_string_lossy().into_owned());
        let parent = file.parent().map(|parent| parent.display().to_string()).unwrap_or_default();
        if let Some(scene) = cx.scene() {
            scene.set_content(name, Content::Text(label(&file_name, crate::views::sans(12.5, 500), white(0.9))));
            let mut look = label(&parent, crate::views::tailwind_mono(11.5, 400), white(0.45));
            look.trim = Trim::Ellipsis;
            scene.set_content(folder, Content::Text(look));
            let (max, min) = ((Dim::Px(room), Dim::Auto), (Dim::Px(0.0), Dim::Auto));
            scene.set_style(folder, Style { max, min, ..flow() });
        }
    }

    // Saves the arguments or carries out Choose… and Clear, telling whether it took the event.
    fn event(&mut self, cx: &mut Cx<'_>, event: &Event, id: GameId) -> bool {
        if let Some((hint, _, _)) = self.chip.as_mut() {
            hint.event(cx, event);
        }
        if self.args.event(cx, event, id) {
            return true;
        }
        let Some(Picked::Pressed(which @ ("choose" | "clear"))) = self.row.event(cx, event) else {
            return false;
        };
        set_custom_launcher(cx, id, which == "choose", move |cx, _, path| {
            if let Some(path) = path {
                remember_config(cx, id, |config| config.custom_launcher = path.clone());
            }
        });
        true
    }

    // Removes the card, its chip and the arguments row.
    fn remove(mut self, cx: &mut Cx<'_>) {
        self.show_chip(cx, None);
        self.row.remove(cx);
        self.args.row.remove(cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::views::data::ResourceQuality;
    use crate::views::ipc::QualitySize;
    use std::collections::HashMap;

    // ------------ Game Launch Options Tests ------------
    // The download sizes line under the quality row, and a control's identity, which replants when a tip comes or goes.

    fn state(sizes: Option<HashMap<ResourceQuality, QualitySize>>) -> QualityState {
        QualityState {
            quality: ResourceQuality::Hd,
            steam_locked: false,
            installed_label: String::new(),
            loaded: true,
            sizes,
            pending: false,
            checking: false,
            on_disk: Vec::new(),
        }
    }

    #[test]
    fn the_sizes_line_lists_each_quality_it_knows_in_order() {
        assert_eq!(quality_sizes(&state(None)), "");
        let size = |bytes: f64| QualitySize { download_bytes: bytes, install_bytes: bytes };
        let sizes = HashMap::from([(ResourceQuality::Uhd, size(2e9)), (ResourceQuality::Sd, size(1e9))]);
        let line = quality_sizes(&state(Some(sizes)));
        assert!(line.starts_with(' ') && line.ends_with('.'), "{line}");
        let (sd, uhd) = (line.find("SD"), line.find("UHD"));
        assert!(sd.is_some() && uhd.is_some() && sd < uhd, "{line}");
        assert!(line.contains(" · "));
    }

    #[test]
    fn a_control_replants_when_its_kind_or_tip_changes() {
        let plain = Control::Button { id: "a", props: ButtonProps::default(), tip: None };
        let tipped = Control::Button { id: "a", props: ButtonProps::default(), tip: Some("tip".into()) };
        assert_ne!(plain.key(), tipped.key());
        let toggle = Control::Toggle { id: "a", props: ToggleProps::default() };
        assert_ne!(plain.key(), toggle.key());
        assert_eq!(plain.key(), Control::Button { id: "a", props: button("x".into(), true), tip: None }.key());
    }
}
