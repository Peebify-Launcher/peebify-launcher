// ------------ Game Maintenance ------------
// The per-game part of Settings, Games: the region on top, updates, repair, folders and removal, the voice packs. The
// launch options and the danger zone below them follow in Game Launch Options.

use super::*;

// Returns a card icon of the given shape at the settings card size.
pub(super) fn icon(shape: &'static [&'static str]) -> Option<Icon> {
    Some(Icon { shape, size: 18.0, spin: false })
}

// Returns plain button settings with the given label, enabled or not.
pub(super) fn button(label: String, disabled: bool) -> ButtonProps {
    ButtonProps { label, disabled, ..ButtonProps::default() }
}

// Returns the game name argument the translated strings take.
pub(super) fn named(name: &str) -> [(&'static str, Arg); 1] {
    [("game", Arg::Text(name.to_string()))]
}

// Marks the games as changed so the page redraws with a fresh answer.
pub(super) fn heard(cx: &mut Cx<'_>) {
    cx.stores.changed.insert(Changed::GAMES);
}

pub(super) const PATH_MEASURE: f32 = 56.0;

// Measures the width of one digit in the path font, never under one pixel.
pub(super) fn measure_of(cx: &mut Cx<'_>) -> f32 {
    Stage::of(cx.ui).measure(&label("0", crate::views::tailwind_mono(11.5, 400), white(1.0)), 1.0).width.max(1.0)
}

// ------------ The Game's Config ------------
// Auto update, launch arguments and the custom launcher, remembered per game: the page opens with the last answer and
// takes the fresh one; a change is written into the remembered answer as well as saved.

// Returns the game's remembered config, or nothing until it has been read.
pub fn config_of(cx: &mut Cx<'_>, id: GameId) -> Option<GameConfig> {
    recall_typed::<GameConfig>(cx.ui, &reads::game_config(id)).cloned()
}

// Applies a change to the game's remembered config and redraws, doing nothing until it is known.
pub fn remember_config(cx: &mut Cx<'_>, id: GameId, change: impl FnOnce(&mut GameConfig)) {
    let Some(mut config) = config_of(cx, id) else {
        return;
    };
    change(&mut config);
    remember_answer(cx.ui, &reads::game_config(id), config);
    heard(cx);
}

// ------------ What The Rows Know ------------
// One read of the game's state per update, shared with the launch options.

pub struct Facts {
    pub actions: GameActions,
    pub custom_launcher: String,
    pub mods_force_dx11: bool,
    pub quality: QualityState,
    pub server_region: String,
    prefs: Option<GameUpdatePrefs>,
    health: Option<InstallPathHealth>,
    voices: Option<Vec<String>>,
}

// Gathers what the rows need to know about the game in one read per update.
fn facts(cx: &mut Cx<'_>, actions: GameActions) -> Facts {
    let id = actions.id;
    let config = config_of(cx, id);
    let quality = quality_state(cx, id, actions.installed, true, None);
    let health = actions
        .installed
        .then(|| recall_typed::<InstallPathHealth>(cx.ui, &reads::install_path_health(id)).cloned())
        .flatten();
    let voices = voices_wanted(&actions)
        .then(|| recall_typed::<Option<Vec<String>>>(cx.ui, &reads::applied_voice_packs(id)).cloned().flatten())
        .flatten();
    Facts {
        custom_launcher: config.as_ref().map(|config| config.custom_launcher.clone()).unwrap_or_default(),
        mods_force_dx11: mods_force_dx11(cx.ui, id),
        quality,
        server_region: config.as_ref().map(|config| config.server_region.clone()).unwrap_or_default(),
        prefs: config.map(|config| config.prefs),
        health,
        voices,
        actions,
    }
}

// Tells whether to read the applied voice packs: installed, managed, offering them and idle.
fn voices_wanted(actions: &GameActions) -> bool {
    actions.installed && actions.managed && actions.game.voice_pack_choice && !actions.job_active
}

const SCHEDULES: [(UpdateSchedule, &str, Option<&str>); 3] = [
    (UpdateSchedule::Off, "maintenance.schedule.never", None),
    (UpdateSchedule::Daily, "maintenance.schedule.daily", Some("maintenance.autoUpdateSummary.dailyCheck")),
    (UpdateSchedule::Weekly, "maintenance.schedule.weekly", Some("maintenance.autoUpdateSummary.weeklyCheck")),
];

// Returns the auto update row's summary of what it checks and when, or why it is unavailable.
fn auto_update_summary(installed: bool, managed: bool, prefs: Option<&GameUpdatePrefs>) -> String {
    let Some(prefs) = prefs.filter(|_| installed && managed) else {
        return match (installed, managed) {
            (false, _) => t("maintenance.autoUpdateSummary.installFirst"),
            (true, false) => t("maintenance.autoUpdateSummary.ownLauncher"),
            (true, true) => "\u{a0}".to_string(),
        };
    };
    if !prefs.auto_update {
        return t("maintenance.autoUpdateSummary.off");
    }
    let check =
        SCHEDULES.iter().find(|(value, ..)| *value == prefs.auto_update_schedule).and_then(|(.., check)| *check);
    let parts: Vec<String> = [
        prefs.auto_update_on_startup.then(|| t("maintenance.autoUpdateSummary.checksOnStartup")),
        check.filter(|_| prefs.auto_update_schedule != UpdateSchedule::Off).map(t),
    ]
    .into_iter()
    .flatten()
    .collect();
    if parts.is_empty() {
        t("maintenance.autoUpdateSummary.on")
    } else {
        parts.join(" · ")
    }
}

// Returns why the game cannot be moved right now, or nothing when it can.
fn move_blocker(facts: &Facts) -> Option<String> {
    let actions = &facts.actions;
    if actions.job_active {
        Some(job_active_blocker())
    } else if actions.running && actions.installed && !actions.steam_copy {
        Some(tv("maintenance.closeGameFirst", &named(actions.game.name)))
    } else {
        None
    }
}

// Returns the repair row's quick, full and clean up buttons, quick only when the game supports it.
fn repair_controls(id: GameId, off: bool) -> Vec<Control> {
    let mut controls = Vec::new();
    if supports_quick_repair(id) {
        let tip = Some(t("maintenance.repair.quickTip"));
        controls.push(Control::Button { id: "quick", props: button(t("maintenance.repair.quick"), off), tip });
    }
    let tip = Some(t("maintenance.repair.fullTip"));
    controls.push(Control::Button { id: "full", props: button(t("maintenance.repair.full"), off), tip });
    let tip = Some(t("maintenance.repair.cleanUpTip"));
    controls.push(Control::Button { id: "cleanup", props: button(t("maintenance.repair.cleanUp"), off), tip });
    controls
}

// Returns the install folder's problem message when it is missing, too deep or not writable.
fn path_problem(health: Option<&InstallPathHealth>) -> Option<String> {
    health
        .filter(|health| health.missing || health.too_deep || health.not_writable)
        .map(|health| health.message.clone())
}

// ------------ Packs ------------
// The spoken languages or extra packs to install, for games that offer them; the next update makes a change.
// The answer is remembered per game, a game known to offer packs shows a loading row, and a failed read offers Retry.

#[derive(Default)]
struct Packs {
    game: Option<GameId>,
    seq: u64,
    packs: Option<Vec<ContentPack>>,
    loading: bool,
    failed: bool,
    busy: bool,
    support: HashMap<GameId, bool>,
}

// Returns the game's remembered content pack list unless that read failed.
fn known_packs(cx: &mut Cx<'_>, id: GameId) -> Option<ContentPackList> {
    let list = recall_typed::<ContentPacks>(cx.ui, &reads::content_packs(id)).map(|raw| content_packs(Some(raw)));
    list.filter(|list| !list.error)
}

// Shows the remembered packs at once and reads them again, ignoring answers to older reads.
fn load_packs(cx: &mut Cx<'_>, id: GameId) {
    let known = known_packs(cx, id);
    let packs = cx.ui.slot::<Packs>();
    packs.seq += 1;
    let seq = packs.seq;
    packs.game = Some(id);
    packs.loading = known.is_none();
    packs.packs = known.filter(|known| known.supported).map(|known| known.packs);
    packs.failed = false;
    fetch_typed::<ContentPacks>(cx, &reads::content_packs(id), move |cx, _, raw| {
        let read = content_packs(raw.as_ref());
        let packs = cx.ui.slot::<Packs>();
        if packs.seq != seq {
            return;
        }
        packs.support.insert(id, read.supported);
        let next = (read.supported && !read.error).then_some(read.packs);
        let changed = packs.loading || packs.failed != read.error || packs.packs != next;
        packs.packs = next;
        (packs.failed, packs.loading) = (read.error, false);
        if changed && game_of(cx) == id {
            heard(cx);
        }
    });
}

// Saves a new pack choice right away, remembering it on success and restoring the old one on failure.
fn apply_packs(cx: &mut Cx<'_>, id: GameId, next: Vec<ContentPack>) {
    let packs = cx.ui.slot::<Packs>();
    let previous = packs.packs.replace(next.clone());
    packs.busy = true;
    heard(cx);
    set_content_packs(cx, id, chosen_tags(id, &next), move |cx, _, saved| {
        if saved {
            let answer = ContentPacks { supported: true, packs: next };
            remember_answer(cx.ui, &reads::content_packs(id), answer);
        }
        let packs = cx.ui.slot::<Packs>();
        if !saved && packs.game == Some(id) {
            packs.packs = previous;
        }
        packs.busy = false;
        heard(cx);
    });
}

// Returns how many packs are chosen out of all and their total size, or that none are.
fn pack_summary(kind: PackKind, packs: &[ContentPack]) -> String {
    let selected: Vec<&ContentPack> = packs.iter().filter(|pack| pack.selected).collect();
    if selected.is_empty() {
        return t(match kind {
            PackKind::Voices => "settings.voicePacks.noneSelected",
            PackKind::Extras => "settings.extraPacks.noneSelected",
        });
    }
    let total: f64 = selected.iter().map(|pack| pack.bytes).sum();
    let vars = [
        ("selected", Arg::Number(selected.len() as f64)),
        ("total", Arg::Number(packs.len() as f64)),
        ("size", Arg::Text(fmt_bytes(total))),
    ];
    tv("settings.voicePacks.selectedSummary", &vars)
}

// Returns a pack's size and file count when it is known, with its tag when it has a language name.
fn pack_details(pack: &ContentPack) -> String {
    if pack.files == 0.0 {
        return fmt_bytes(pack.bytes);
    }
    let (size, count) = (Arg::Text(fmt_bytes(pack.bytes)), Arg::Number(pack.files));
    match pack.language {
        Some(_) => tv(
            "settings.voicePacks.packDetailsTagged",
            &[("tag", Arg::Text(pack.tag.clone())), ("size", size), ("count", count)],
        ),
        None => tv("settings.voicePacks.packDetails", &[("size", size), ("count", count)]),
    }
}

struct PackList {
    expander: SettingsExpander,
    select_all: ActionButton,
    rows: Vec<(String, CardRow)>,
}

struct VoicePacks {
    slot: NodeId,
    card: CardRow,
    list: Option<PackList>,
}

impl VoicePacks {
    // Shows the loading or Retry card, or the pack list with Select all and one switch per pack.
    fn update(&mut self, cx: &mut Cx<'_>, id: GameId) {
        let kind = game(id).packs.unwrap_or(PackKind::Voices);
        let (about, mark, row_mark) = match kind {
            PackKind::Voices => ("settings.voicePacks.description", LANGUAGES, VOLUME_2),
            PackKind::Extras => ("settings.extraPacks.description", LAYERS, PACKAGE),
        };
        let state = cx.ui.slot::<Packs>();
        let (loading, failed, busy) = (state.loading, state.failed, state.busy);
        let known = state.support.get(&id).copied().unwrap_or(false);
        let packs = state.packs.clone().filter(|packs| !packs.is_empty() && !loading && !failed);
        let card = |description: &str| CardProps {
            title: kind.title(),
            description: Some(t(description)),
            icon: icon(mark),
            ..CardProps::default()
        };
        let shown = match (loading, failed) {
            (true, _) => known.then(|| (card("settings.voicePacks.loading"), Vec::new())),
            (false, true) => {
                let retry = ButtonProps {
                    icon: Some(Icon { shape: REFRESH_CW, size: 13.0, spin: false }),
                    ..button(t("common.retry"), false)
                };
                Some((
                    card("settings.voicePacks.loadFailed"),
                    vec![Control::Button { id: "retry", props: retry, tip: None }],
                ))
            }
            _ => None,
        };
        self.card.set(cx, shown);
        let Some(packs) = packs else {
            if let Some(list) = self.list.take() {
                list.expander.remove(cx);
            }
            return;
        };
        let props = ExpanderProps {
            icon: Icon { shape: mark, size: 18.0, spin: false },
            title: kind.title(),
            summary: Some(pack_summary(kind, &packs)),
            description: Some(t(about)),
            disabled: false,
            open: None,
        };
        let list = match self.list.as_mut() {
            Some(list) => {
                list.expander.set(cx, props);
                list
            }
            None => {
                let expander = SettingsExpander::plant(cx, self.slot, props);
                let select_all = ActionButton::plant(cx, expander.control, ButtonProps::default());
                self.list.insert(PackList { expander, select_all, rows: Vec::new() })
            }
        };
        let all = packs.iter().all(|pack| pack.selected);
        let select = ButtonProps {
            icon: Some(Icon { shape: LIST_CHECKS, size: 13.0, spin: false }),
            ..button(t("settings.voicePacks.selectAll"), busy || all)
        };
        list.select_all.set(cx, select);
        if packs.iter().map(|pack| &pack.tag).ne(list.rows.iter().map(|(tag, _)| tag)) {
            for (_, row) in list.rows.drain(..) {
                row.remove(cx);
            }
            for pack in &packs {
                list.rows.push((pack.tag.clone(), CardRow::plant(cx, list.expander.body)));
            }
        }
        for ((_, row), pack) in list.rows.iter_mut().zip(&packs) {
            let name = pack_name(pack);
            let toggle =
                ToggleProps { checked: pack.selected, disabled: busy, aria: Some(name.clone()), compact: false };
            let card = CardProps {
                title: name,
                description: Some(pack_details(pack)),
                icon: icon(row_mark),
                ..CardProps::default()
            };
            row.set(cx, Some((card, vec![Control::Toggle { id: "pack", props: toggle }])));
        }
    }

    // Handles Retry, Select all and pack switches, saving the new choice.
    fn event(&mut self, cx: &mut Cx<'_>, event: &Event, id: GameId) -> bool {
        if self.card.event(cx, event) == Some(Picked::Pressed("retry")) {
            load_packs(cx, id);
            heard(cx);
            return true;
        }
        let Some(list) = self.list.as_mut() else {
            return false;
        };
        let packs = cx.ui.slot::<Packs>().packs.clone().unwrap_or_default();
        if list.select_all.event(cx, event).is_some() {
            let next = packs.into_iter().map(|pack| ContentPack { selected: true, ..pack }).collect();
            apply_packs(cx, id, next);
            return true;
        }
        let toggled = list.rows.iter_mut().find_map(|(tag, row)| match row.event(cx, event) {
            Some(Picked::Toggled(_, on)) => Some((tag.clone(), on)),
            _ => None,
        });
        if let Some((tag, on)) = toggled {
            let next =
                packs.into_iter().map(|pack| if pack.tag == tag { ContentPack { selected: on, ..pack } } else { pack });
            apply_packs(cx, id, next.collect());
            return true;
        }
        list.expander.event(cx, event).is_some()
    }
}

// ------------ The Region Group ------------
// Which of the game's entries its sidebar place shows, Global or a ready region, above the game's other settings. It
// shows only for a game with a ready region, and waits with the reason while the shown entry runs or has a job.

// Returns the region card for the shown entry, with the reason in place of its line while it is busy, or nothing.
fn region_card(stores: &Stores, actions: &GameActions) -> Option<(CardProps, Vec<Control>)> {
    let blocker = actions.uninstall_blocker.clone();
    let props = region_select(stores, actions.id, blocker.is_some())?;
    let card = CardProps {
        title: t("maintenance.region.title"),
        description: Some(blocker.unwrap_or_else(|| t("maintenance.region.description"))),
        icon: icon(GLOBE),
        ..CardProps::default()
    };
    Some((card, vec![Control::Select { id: "region", props }]))
}

pub struct GameRegion {
    node: NodeId,
    group: SettingsGroup,
    row: CardRow,
    game: Option<GameId>,
    shown: Option<bool>,
}

impl GameRegion {
    // Tells the page which store changes the region group follows.
    pub fn reads() -> Changed {
        Changed::SESSION | Changed::LIBRARY | Changed::GAMES | Changed::QUEUE | Changed::LANGUAGE
    }

    // Builds the region group with its one card, hidden until the game has a ready region.
    pub fn plant(cx: &mut Cx<'_>, parent: NodeId) -> GameRegion {
        let node = match cx.scene() {
            Some(scene) => {
                let node = scene.add(parent, Content::Group);
                scene.set_style(node, Style { display: Display::None, direction: Direction::Column, ..flow() });
                node
            }
            None => parent,
        };
        let group = SettingsGroup::plant(cx, node, GroupProps::default());
        let row = CardRow::plant(cx, group.body.node);
        let mut part = GameRegion { node, group, row, game: None, shown: None };
        part.update(cx, Changed::NONE);
        part
    }

    // Shows the region card for the game the page is on, reading the ready regions again for another game.
    pub fn update(&mut self, cx: &mut Cx<'_>, _changed: Changed) {
        let id = cx.stores.session.settings_game;
        if self.game.map(base_of) != Some(base_of(id)) {
            store::load_regions(cx);
        }
        self.game = Some(id);
        let actions = GameActions::of(cx, id);
        let card = region_card(cx.stores, &actions);
        let shown = card.is_some();
        self.row.set(cx, card);
        if self.shown == Some(shown) {
            return;
        }
        self.shown = Some(shown);
        if let Some(scene) = cx.scene() {
            let display = if shown { Display::Flex } else { Display::None };
            scene.set_style(self.node, Style { display, direction: Direction::Column, ..flow() });
        }
    }

    // Switches the game's sidebar place to the picked entry.
    pub fn event(&mut self, cx: &mut Cx<'_>, event: &Event) -> bool {
        match self.row.event(cx, event) {
            Some(Picked::Chosen("region", value)) => {
                pick_region(cx, &value);
                true
            }
            picked => picked.is_some(),
        }
    }

    // Removes the card, the group and the part itself.
    pub fn remove(self, cx: &mut Cx<'_>) {
        self.row.remove(cx);
        self.group.remove(cx);
        cx.drop_node(self.node);
    }
}

// ------------ The Maintenance Group ------------

struct Location {
    row: CardRow,
    path: Option<(Hint, NodeId)>,
}

pub struct GameMaintenance {
    pub node: NodeId,
    group: SettingsGroup,
    auto: SettingsExpander,
    auto_toggle: Toggle,
    startup: CardRow,
    schedule: CardRow,
    repair: CardRow,
    location: Location,
    voice: CardRow,
    packs: VoicePacks,
    shaders: NodeId,
    upscalers: GameUpscalers,
    launch: LaunchOptions,
    asked: Option<(GameId, bool, bool, bool)>,
}

impl GameMaintenance {
    // Tells the page which store changes the maintenance part follows.
    pub fn reads() -> Changed {
        Changed::SESSION | Changed::GAMES | Changed::QUEUE | Changed::MODS | Changed::CUSTOMIZATION | Changed::LANGUAGE
    }

    // Builds the Maintenance group, the voice packs, the Shaders slot, the upscalers and the launch options below.
    pub fn plant(cx: &mut Cx<'_>, parent: NodeId) -> GameMaintenance {
        let node = match cx.scene() {
            Some(scene) => {
                let node = scene.add(parent, Content::Group);
                scene.set_style(node, Style { direction: Direction::Column, gap: (0.0, 28.0), ..flow() });
                node
            }
            None => parent,
        };
        let group = SettingsGroup::plant(cx, node, GroupProps::default());
        let body = group.body.node;
        let empty = Icon { shape: REFRESH_CW, size: 18.0, spin: false };
        let props = ExpanderProps {
            icon: empty,
            title: String::new(),
            summary: None,
            description: None,
            disabled: false,
            open: None,
        };
        let auto = SettingsExpander::plant(cx, body, props);
        let auto_toggle = Toggle::plant(cx, auto.control, ToggleProps::default());
        let startup = CardRow::plant(cx, auto.body);
        let schedule = CardRow::plant(cx, auto.body);
        let repair = CardRow::plant(cx, body);
        let location = Location { row: CardRow::plant(cx, body), path: None };
        let voice = CardRow::plant(cx, body);
        let slot = CardRow::plant(cx, body).slot;
        let packs = VoicePacks { slot, card: CardRow::plant(cx, slot), list: None };
        let shaders = cx.scene().map_or(node, |scene| scene.add(node, Content::Group));
        let upscalers = GameUpscalers::plant(cx, node);
        let launch = LaunchOptions::plant(cx, node);
        let mut part = GameMaintenance {
            node,
            group,
            auto,
            auto_toggle,
            startup,
            schedule,
            repair,
            location,
            voice,
            packs,
            shaders,
            upscalers,
            launch,
            asked: None,
        };
        part.update(cx, Changed::NONE);
        part
    }

    // Gives the slots the shader views fill: the Shaders group's and the Clear row's in the Danger zone.
    pub fn shader_slots(&self) -> (NodeId, NodeId) {
        (self.shaders, self.launch.clear)
    }

    // Reads again only what changed for the game since the last update, or everything for a new game.
    fn ask(&mut self, cx: &mut Cx<'_>, actions: &GameActions) {
        let id = actions.id;
        let asked = (id, actions.installed, actions.job_active, voices_wanted(actions));
        let Some(was) = self.asked.replace(asked) else {
            return self.ask_all(cx, actions);
        };
        if was.0 != id {
            return self.ask_all(cx, actions);
        }
        if (was.1, was.2) != (asked.1, asked.2) {
            if actions.installed {
                refresh_detail(cx, id, reads::install_path_health(id));
                refresh_detail(cx, id, reads::upscalers(id, false));
            }
            load_quality(cx, id, true);
        }
        if was.1 != asked.1 {
            load_steam(cx, id);
        }
        if was.3 != asked.3 && asked.3 {
            refresh_detail(cx, id, reads::applied_voice_packs(id));
        }
    }

    // Reads everything the rows need for the game: config, path health, upscalers, packs, quality and Steam.
    fn ask_all(&mut self, cx: &mut Cx<'_>, actions: &GameActions) {
        let id = actions.id;
        refresh_detail(cx, id, reads::game_config(id));
        if actions.installed {
            refresh_detail(cx, id, reads::install_path_health(id));
            refresh_detail(cx, id, reads::upscalers(id, false));
        }
        if voices_wanted(actions) {
            refresh_detail(cx, id, reads::applied_voice_packs(id));
        }
        load_quality(cx, id, true);
        load_steam(cx, id);
        load_mods_force_dx11(cx, id);
        load_packs(cx, id);
    }

    // Reads what the game needs, then refreshes the maintenance rows, voice packs, upscalers and launch options.
    pub fn update(&mut self, cx: &mut Cx<'_>, _changed: Changed) {
        let id = cx.stores.session.settings_game;
        let actions = GameActions::of(cx, id);
        self.ask(cx, &actions);
        let facts = facts(cx, actions);
        self.update_maintenance(cx, &facts);
        self.packs.update(cx, id);
        self.upscalers.update(cx, &facts);
        self.launch.update(cx, &facts);
    }

    // Refreshes the auto update switch and its startup and schedule rows, then the other maintenance rows.
    fn update_maintenance(&mut self, cx: &mut Cx<'_>, facts: &Facts) {
        let actions = &facts.actions;
        let (game, installed) = (actions.game, actions.installed);
        let maintainable = installed && actions.managed;
        let ready = facts.prefs.is_some();
        let prefs = facts.prefs.clone().unwrap_or(GameUpdatePrefs {
            auto_update: false,
            auto_update_on_startup: false,
            auto_update_schedule: UpdateSchedule::Off,
        });
        self.group.set(cx, GroupProps { label: Some(t("maintenance.groups.maintenance")), ..GroupProps::default() });
        let props = ExpanderProps {
            icon: Icon { shape: REFRESH_CW, size: 18.0, spin: false },
            title: tv("maintenance.autoUpdate.title", &named(game.name)),
            summary: Some(auto_update_summary(installed, actions.managed, facts.prefs.as_ref())),
            description: Some(t("maintenance.autoUpdate.description")),
            disabled: !maintainable,
            open: None,
        };
        self.auto.set(cx, props);
        let auto = ToggleProps {
            checked: prefs.auto_update && maintainable,
            disabled: !maintainable || !ready,
            aria: Some(t("maintenance.autoUpdate.ariaLabel")),
            compact: false,
        };
        self.auto_toggle.set(cx, auto);
        let off = !prefs.auto_update || !ready;
        let startup = ToggleProps {
            checked: prefs.auto_update_on_startup,
            disabled: off,
            aria: Some(t("maintenance.checkOnStartup.title")),
            compact: false,
        };
        let card = |title: &str, description: &str, shape| CardProps {
            title: t(title),
            description: Some(t(description)),
            icon: icon(shape),
            disabled: off,
            ..CardProps::default()
        };
        let startup_card = card("maintenance.checkOnStartup.title", "maintenance.checkOnStartup.description", POWER);
        self.startup.set(cx, Some((startup_card, vec![Control::Toggle { id: "startup", props: startup }])));
        let options = SCHEDULES.iter().map(|(value, key, _)| (value.as_str().to_string(), t(key))).collect();
        let segments = SegmentProps {
            options,
            value: prefs.auto_update_schedule.as_str().to_string(),
            aria: Some(t("maintenance.scheduledCheck.title")),
            ..SegmentProps::default()
        };
        let schedule_card =
            card("maintenance.scheduledCheck.title", "maintenance.scheduledCheck.description", CALENDAR_CLOCK);
        self.schedule.set(cx, Some((schedule_card, vec![Control::Segments { id: "schedule", props: segments }])));
        self.update_repair(cx, facts, maintainable);
        self.update_location(cx, facts);
        self.update_voice(cx, facts);
    }

    // Refreshes the repair row, with its buttons off while a job runs or the game is not managed.
    fn update_repair(&mut self, cx: &mut Cx<'_>, facts: &Facts, maintainable: bool) {
        let job = facts.actions.job_active;
        let off = !maintainable || job;
        let description = if maintainable && job { job_active_blocker() } else { t("maintenance.repair.description") };
        let controls = repair_controls(facts.actions.id, off);
        let card = CardProps {
            title: t("maintenance.repair.title"),
            description: Some(description),
            icon: icon(WRENCH),
            disabled: !maintainable,
            ..CardProps::default()
        };
        self.repair.set(cx, Some((card, controls)));
    }

    // Refreshes the location row with any blocker or path problem and the install path under it.
    fn update_location(&mut self, cx: &mut Cx<'_>, facts: &Facts) {
        let actions = &facts.actions;
        let blocker = move_blocker(facts);
        let problem = path_problem(facts.health.as_ref());
        let leaving = actions.steam.as_ref().is_some_and(|steam| steam.takeover);
        let fallback = t(match (actions.installed && actions.steam_copy, leaving) {
            (true, true) => "maintenance.location.steamLeaving",
            (true, false) => "maintenance.location.steamCopy",
            (false, _) => "maintenance.location.description",
        });
        let description = blocker.clone().or(problem.clone()).unwrap_or(fallback);
        let missing = facts.health.as_ref().is_some_and(|health| health.missing);
        let off = !actions.installed || actions.steam_copy || blocker.is_some() || missing;
        let controls = vec![
            Control::Button { id: "move", props: button(t("maintenance.location.move"), off), tip: None },
            Control::Button {
                id: "locate",
                props: button(t("maintenance.location.locate"), actions.job_active),
                tip: None,
            },
        ];
        let card = CardProps {
            title: t("maintenance.location.title"),
            description: Some(description),
            icon: icon(FOLDER_INPUT),
            danger: problem.is_some() && blocker.is_none(),
            ..CardProps::default()
        };
        self.location.row.set(cx, Some((card, controls)));
        let path = facts.health.as_ref().map(|health| health.path.clone());
        let path = path.filter(|path| actions.installed && !path.is_empty());
        let detail = self.location.row.card.as_ref().map(|card| card.detail);
        let (Some(path), Some(detail)) = (path, detail) else {
            if let Some((hint, _)) = self.location.path.take() {
                hint.remove(cx);
            }
            return;
        };
        let room = PATH_MEASURE * measure_of(cx);
        let tip = HintProps { tip: Some(path.clone()), placement: Placement::Bottom, wrap: None };
        let text = match self.location.path.as_mut() {
            Some((hint, text)) => {
                hint.set(cx, tip);
                *text
            }
            None => {
                let hint = Hint::plant(cx, detail, tip);
                let Some(scene) = cx.scene() else {
                    return;
                };
                let text = scene.add(hint.node, plain_text());
                scene.set_input(text, Input { hit: Hit::None, ..Input::default() });
                let margin = Edges { top: Dim::Px(4.0), ..Edges::all(Dim::Px(0.0)) };
                scene.set_style(hint.node, Style { margin, min: (Dim::Px(0.0), Dim::Auto), ..flow() });
                self.location.path = Some((hint, text));
                text
            }
        };
        if let Some(scene) = cx.scene() {
            let mut look = label(&path, crate::views::tailwind_mono(11.5, 400), white(0.55));
            look.trim = Trim::Ellipsis;
            scene.set_content(text, Content::Text(look));
            let (max, min) = ((Dim::Px(room), Dim::Auto), (Dim::Px(0.0), Dim::Auto));
            scene.set_style(text, Style { max, min, ..flow() });
        }
    }

    // Refreshes the voice language row, offering Apply now when the installed voice differs.
    fn update_voice(&mut self, cx: &mut Cx<'_>, facts: &Facts) {
        let actions = &facts.actions;
        let id = actions.id;
        let shown = actions.game.voice_pack_choice.then(|| {
            let voice = cx.stores.customization.voice_pack.get(&id).copied().unwrap_or(DEFAULT_VOICE_PACK);
            let pending = facts
                .voices
                .as_ref()
                .is_some_and(|voices| !voices.is_empty() && !voices.iter().any(|v| v == voice.as_str()));
            let mut controls = Vec::new();
            if pending {
                let busy = actions.job_active || actions.running;
                controls.push(Control::Button {
                    id: "voiceApply",
                    props: button(t("maintenance.voiceLanguage.applyNow"), busy),
                    tip: None,
                });
            }
            let options =
                VOICE_PACK_OPTIONS.iter().map(|option| (option.value.as_str().to_string(), option.label())).collect();
            let segments = SegmentProps {
                options,
                value: voice.as_str().to_string(),
                aria: Some(t("maintenance.voiceLanguage.title")),
                ..SegmentProps::default()
            };
            controls.push(Control::Segments { id: "voice", props: segments });
            let key =
                if pending { "maintenance.voiceLanguage.pending" } else { "maintenance.voiceLanguage.description" };
            let card = CardProps {
                title: t("maintenance.voiceLanguage.title"),
                description: Some(t(key)),
                icon: icon(LANGUAGES),
                disabled: !actions.installed,
                ..CardProps::default()
            };
            (card, controls)
        });
        self.voice.set(cx, shown);
    }

    // Carries out a used maintenance control, then passes the event to the packs, upscalers and launch options.
    pub fn event(&mut self, cx: &mut Cx<'_>, event: &Event) -> bool {
        let id = cx.stores.session.settings_game;
        if let Some(on) = self.auto_toggle.event(cx, event) {
            self.update_pref(cx, id, "autoUpdate", json!(on), |prefs| prefs.auto_update = on);
            return true;
        }
        if let Some(Picked::Toggled(_, on)) = self.startup.event(cx, event) {
            self.update_pref(cx, id, "autoUpdateOnStartup", json!(on), |prefs| prefs.auto_update_on_startup = on);
            return true;
        }
        if let Some(Picked::Segment(_, value)) = self.schedule.event(cx, event) {
            if let Ok(schedule) = value.parse::<UpdateSchedule>() {
                let wire = json!(schedule.as_str());
                self.update_pref(cx, id, "autoUpdateSchedule", wire, |prefs| prefs.auto_update_schedule = schedule);
            }
            return true;
        }
        if self.auto.event(cx, event).is_some() {
            return true;
        }
        let picked = [&mut self.repair, &mut self.location.row, &mut self.voice]
            .into_iter()
            .find_map(|row| row.event(cx, event));
        if let Some(picked) = picked {
            let actions = GameActions::of(cx, id);
            match picked {
                Picked::Pressed("quick") => actions.quick_repair(cx),
                Picked::Pressed("full") => actions.confirm_full_repair(cx),
                Picked::Pressed("cleanup") => confirm_clean_up(cx, id),
                Picked::Pressed("move") => actions.confirm_move(cx),
                Picked::Pressed("locate") => actions.locate(cx),
                Picked::Pressed("voiceApply") => apply_voice(cx, id),
                Picked::Segment("voice", value) => {
                    if let Ok(language) = value.parse() {
                        set_voice_pack(cx, id, language);
                    }
                }
                _ => return false,
            }
            return true;
        }
        if let Some((hint, _)) = self.location.path.as_mut() {
            hint.event(cx, event);
        }
        if self.packs.event(cx, event, id) || self.upscalers.event(cx, event, id) {
            return true;
        }
        self.launch.event(cx, event, id)
    }

    // Saves one auto update setting for the game and writes it into the remembered config.
    fn update_pref(
        &mut self,
        cx: &mut Cx<'_>,
        id: GameId,
        key: &str,
        value: Value,
        change: impl FnOnce(&mut GameUpdatePrefs),
    ) {
        if config_of(cx, id).is_none() {
            return;
        }
        remember_config(cx, id, |config| change(&mut config.prefs));
        set_config_value(cx, &format!("games.{}.{key}", id.as_str()), value, |_, _, _| {});
    }

    // Removes every row, hint, expander, the upscalers and the launch options with the part itself.
    pub fn remove(self, cx: &mut Cx<'_>) {
        for row in [self.startup, self.schedule, self.repair, self.location.row, self.voice, self.packs.card] {
            row.remove(cx);
        }
        if let Some((hint, _)) = self.location.path {
            hint.remove(cx);
        }
        self.auto.remove(cx);
        if let Some(list) = self.packs.list {
            for (_, row) in list.rows {
                row.remove(cx);
            }
            list.expander.remove(cx);
        }
        self.upscalers.remove(cx);
        self.launch.remove(cx);
        cx.drop_node(self.node);
    }
}

// Queues a download of the chosen voice pack and tells the user it is being applied.
fn apply_voice(cx: &mut Cx<'_>, id: GameId) {
    let voice = cx.stores.customization.voice_pack.get(&id).copied().unwrap_or(DEFAULT_VOICE_PACK);
    let language = VOICE_PACK_OPTIONS
        .iter()
        .find(|option| option.value == voice)
        .map_or_else(|| voice.as_str().to_string(), |o| o.label());
    let queued = Box::new(move |cx: &mut Cx<'_>, _: &mut Screens| {
        let title = tv("maintenance.voicePack.applyingTitle", &[("language", Arg::Text(language))]);
        store::job_working(cx.stores, id, title, t("maintenance.voicePack.applyingText"));
    });
    download_enqueue(cx, id, Some(queued));
}

#[cfg(test)]
mod tests {

    use super::*;

    // ------------ Game Maintenance Tests ------------
    // The auto-update summary, the config written back into the remembered answer, what blocks a move, which tags a
    // pack change saves, the region card, and the repair row's buttons.

    fn prefs(auto: bool, startup: bool, schedule: UpdateSchedule) -> GameUpdatePrefs {
        GameUpdatePrefs { auto_update: auto, auto_update_on_startup: startup, auto_update_schedule: schedule }
    }

    #[test]
    fn the_summary_says_what_auto_update_does() {
        assert_eq!(auto_update_summary(false, true, None), t("maintenance.autoUpdateSummary.installFirst"));
        assert_eq!(auto_update_summary(true, false, None), t("maintenance.autoUpdateSummary.ownLauncher"));
        assert_eq!(auto_update_summary(true, true, None), "\u{a0}");
        let off = prefs(false, true, UpdateSchedule::Daily);
        assert_eq!(auto_update_summary(true, true, Some(&off)), t("maintenance.autoUpdateSummary.off"));
        let both = prefs(true, true, UpdateSchedule::Weekly);
        let said = auto_update_summary(true, true, Some(&both));
        assert_eq!(
            said,
            format!(
                "{} · {}",
                t("maintenance.autoUpdateSummary.checksOnStartup"),
                t("maintenance.autoUpdateSummary.weeklyCheck")
            )
        );
        let bare = prefs(true, false, UpdateSchedule::Off);
        assert_eq!(auto_update_summary(true, true, Some(&bare)), t("maintenance.autoUpdateSummary.on"));
    }

    #[test]
    fn a_pack_list_says_what_none_chosen_means_and_a_bad_path_shows() {
        let pack = |tag: &str, selected: bool| ContentPack { tag: tag.into(), selected, ..ContentPack::default() };
        let none = [pack("en", false)];
        assert_eq!(pack_summary(PackKind::Voices, &none), t("settings.voicePacks.noneSelected"));
        assert_eq!(pack_summary(PackKind::Extras, &none), t("settings.extraPacks.noneSelected"));
        assert_eq!(pack_details(&ContentPack { bytes: 2e9, ..pack("pvp", true) }), fmt_bytes(2e9));
        assert!(path_problem(Some(&InstallPathHealth {
            missing: true,
            message: "Gone".into(),
            ..InstallPathHealth::default()
        }))
        .is_some());
        assert!(path_problem(Some(&InstallPathHealth::default())).is_none());
    }

    #[test]
    fn the_region_card_shows_for_a_game_with_a_ready_region_and_waits_while_busy() {
        let mut stores = Stores::default();
        stores.library.ready_regions = vec![GameId::GenshinCn];
        let shown = |id: GameId, blocker: Option<String>| GameActions {
            id,
            game: crate::views::data::game(id),
            managed: true,
            installed: false,
            partial: false,
            running: false,
            job_active: blocker.is_some(),
            steam: None,
            steam_copy: false,
            uninstall_blocker: blocker,
        };
        assert!(region_card(&stores, &shown(GameId::Wuwa, None)).is_none());
        let select = |card: Option<(CardProps, Vec<Control>)>| {
            let (card, controls) = card?;
            match controls.first()? {
                Control::Select { props, .. } => Some((card.description, props.value.clone(), props.disabled)),
                _ => None,
            }
        };
        let free = select(region_card(&stores, &shown(GameId::Genshin, None)));
        assert_eq!(free, Some((Some(t("maintenance.region.description")), "genshin".to_string(), false)));
        let busy = select(region_card(&stores, &shown(GameId::GenshinCn, Some(job_active_blocker()))));
        assert_eq!(busy, Some((Some(job_active_blocker()), "genshin-cn".to_string(), true)));
    }

    #[test]
    fn the_repair_row_offers_quick_full_and_clean_up_all_off_together() {
        let ids = |controls: &[Control]| -> Vec<(&'static str, bool)> {
            controls
                .iter()
                .filter_map(|control| match control {
                    Control::Button { id, props, .. } => Some((*id, props.disabled)),
                    _ => None,
                })
                .collect()
        };
        let quick = GameId::Wuwa;
        assert!(supports_quick_repair(quick));
        assert_eq!(ids(&repair_controls(quick, false)), [("quick", false), ("full", false), ("cleanup", false)]);
        assert_eq!(ids(&repair_controls(quick, true)), [("quick", true), ("full", true), ("cleanup", true)]);
        let tip = match repair_controls(quick, false).pop() {
            Some(Control::Button { tip, props, .. }) => (tip, props.label),
            _ => (None, String::new()),
        };
        let said = "Removes files left over from older versions".to_string();
        assert_eq!(tip, (Some(said), t("maintenance.repair.cleanUp")));
    }
}
