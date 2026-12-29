// ------------ Game Window ------------
// A game's own window: its stamina and notes, its pulls, its codes and every game at once, each on a tab, or the
// game's saved accounts to switch between. The store reads what it shows, and Home's card says the same things.

use jiff::civil::Date;
use peebify_ui::event::{Access, Cursor, Event, Focus, Hit, Input, Role};
use peebify_ui::field::FieldLook;
use peebify_ui::image::{Fit, ImageLook, Source};
use peebify_ui::look::{Align, BoxLook, Columns, Content, Corners, Dim, Direction, Display, Edges, Style};
use peebify_ui::runs::Trim;
use peebify_ui::scene::{NodeId, Scene};
use peebify_ui::text::TextLook;
use peebify_ui::{clipboard, field, focus, layer, Color};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;

use crate::views::app::Cx;
use crate::views::assets::{self, ALERT_TRIANGLE, BELL, CHECK, PENCIL, REFRESH_CW, TRASH_2, X};
use crate::views::data::{game, GameId};
use crate::views::dialogs::{bone, card, column, title_look, words, wrapped};
use crate::views::ipc::{
    kuro_stamina, moves_wishes, set_stamina_alerts, stamina_alerts, top_rank, AccountChange, GameAccount, GameAccounts,
    GameCode, KuroNote, KuroView, Next, TopWish, WishCount, WishPlayer,
};
use crate::views::menus::{IconButton, IconButtonProps, Placement, Select, SelectProps};
use crate::views::store::{self, GameNote, GameTab, Load, Stores};
use crate::views::text::{
    fmt_clock_time, fmt_date, fmt_hm, fmt_number, fmt_rel_time, has, now_ms, percent_text, t, tv, Arg, DateParts,
    TimeFormat,
};
use crate::views::widgets::{
    activated, button_box, flow, label, lit, pad, plain_box, plant_icon, plate, pressable, ActionButton, ButtonProps,
    Icon, SegmentProps, SegmentedControl, Size, Toggle, ToggleProps, Variant,
};
use crate::views::{
    black, display, mono, sans, white, InputLook, RADIUS_CARD, RADIUS_SMALL, RADIUS_UI, RED_300, TEXT_INPUT,
};

pub const DONE: Color = Color { r: 110, g: 231, b: 183, a: 1.0 };
pub const DIM: f32 = 0.62;
const GOLD: Color = Color { r: 214, g: 168, b: 92, a: 0.26 };
const SELECTION: Color = Color { r: 0, g: 120, b: 215, a: 1.0 };
const INNER: f32 = 674.0;
const LEAST_HEIGHT: f32 = 300.0;
const MINUTE_MS: f64 = 60_000.0;
const DAY_MS: f64 = 24.0 * 60.0 * MINUTE_MS;
const SOON_MS: f64 = 20.0 * 60.0 * MINUTE_MS;

// ------------ What A Game Says ------------
// Stamina and notes in the words the window and Home's card share.

const FILLING: &str = "crystals";
const WEEKLY: [&str; 3] = ["podcast", "cage", "zone"];
const PERCENT_FROM: u32 = 1000;

// One line of a game's notes with its bar.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Item {
    pub icon: String,
    pub name: String,
    pub brief: String,
    pub done: bool,
    value: String,
    level: f32,
    weekly: bool,
}

// What is known of a game for the character it shows.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Known {
    pub unit: &'static str,
    pub stamina: (u32, u32),
    pub full: Option<String>,
    pub items: Vec<Item>,
    left: Option<String>,
}

impl Known {
    // Drops what only the window shows, so that Home's card is not drawn again every minute.
    pub fn briefly(self) -> Known {
        Known { left: None, ..self }
    }

    // Returns how full the stamina is, from 0 to 1.
    pub fn level(&self) -> f32 {
        share(self.stamina)
    }
}

// Returns how much of the most there is, from 0 to 1.
fn share((have, most): (u32, u32)) -> f32 {
    (have as f32 / most.max(1) as f32).clamp(0.0, 1.0)
}

// Returns the local day of a moment.
fn day_of(at: f64) -> Option<Date> {
    crate::backend::local_time(at as i64).map(|time| time.date())
}

// Says when something is full, naming the day when that is far away.
fn full_at_words(at: f64, now: f64, clock: TimeFormat) -> String {
    let time = ("time", Arg::Text(fmt_clock_time(at, clock)));
    if at - now < SOON_MS {
        return tv("home.stamina.fullAt", &[time]);
    }
    if day_of(at) == day_of(now + DAY_MS) {
        return tv("gameWindow.fullTomorrow", &[time]);
    }
    let day = fmt_date(at, DateParts { weekday: true, ..DateParts::default() });
    tv("gameWindow.fullOn", &[("day", Arg::Text(day)), time])
}

// Writes one line of a game's notes, or nothing for one this version doesn't know.
fn item(id: GameId, what: &str, amount: (u32, u32)) -> Option<Item> {
    let key = format!("gameWindow.facts.{what}");
    if !has(&key) {
        return None;
    }
    let ((have, most), level) = (amount, share(amount));
    let number = |n: u32| fmt_number(f64::from(n), 0, 0);
    let brief = if most < PERCENT_FROM {
        format!("{have}/{most}")
    } else {
        percent_text(fmt_number(f64::from(level) * 100.0, 0, 0))
    };
    Some(Item {
        icon: format!("icons/items/{}-{what}.webp", id.as_str()),
        name: t(&key),
        brief,
        done: have >= most && what != FILLING,
        value: format!("{} / {}", number(have), number(most)),
        level,
        weekly: WEEKLY.contains(&what),
    })
}

// Returns what Kuro tells of a character.
fn of_kuro(id: GameId, note: &KuroNote, now: f64, clock: TimeFormat) -> Option<Known> {
    let (have, most) = note.stamina;
    let filling = note.full_at.filter(|at| *at > now && have < most);
    let full = match filling {
        Some(at) => Some(full_at_words(at, now, clock)),
        None if have >= most || note.full_at.is_some() => Some(t("home.stamina.full")),
        None => None,
    };
    Some(Known {
        unit: kuro_stamina(id)?,
        stamina: note.stamina,
        full,
        items: note.facts.iter().filter_map(|fact| item(id, fact.what, (fact.have, fact.most))).collect(),
        left: filling.map(|at| fmt_hm((at - now) / MINUTE_MS)),
    })
}

// Returns what is known of a game, or nothing for one without a connected character.
pub fn known(stores: &Stores, id: GameId, now: f64) -> Option<Known> {
    match stores.kuro.views.get(&id) {
        Some(KuroView::Shown(note)) => of_kuro(id, note, now, stores.settings.time_format()),
        _ => None,
    }
}

// Returns a game's codes that work now, or nothing while Peebify online content is off.
fn codes(stores: &Stores, id: GameId) -> Option<Vec<GameCode>> {
    let of_game = |code: &&GameCode| code.game == id.as_str();
    store::codes_on(stores).then(|| stores.game_window.codes.iter().filter(of_game).cloned().collect())
}

// Returns every game something is known of, the fullest stamina first.
fn every(stores: &Stores, now: f64) -> Vec<(GameId, Known)> {
    let mut all: Vec<_> = store::NOTED.iter().filter_map(|id| Some((*id, known(stores, *id, now)?))).collect();
    all.sort_by(|(_, a), (_, b)| b.level().total_cmp(&a.level()));
    all
}

// ------------ What The Window Shows ------------

#[derive(Clone, Debug, PartialEq)]
enum Page {
    Waiting,
    Failed(String),
    Notes(Known),
    Wishes(Vec<WishPlayer>),
    Codes(Option<Vec<GameCode>>),
    All(Vec<(GameId, Known)>),
    Accounts(GameAccounts),
}

// What the player is doing to one saved account.
#[derive(Clone, Debug, Default, PartialEq)]
enum Row {
    #[default]
    None,
    Renaming(String),
    Removing(String),
}

// The servers or players to choose from, with what else can be done there.
#[derive(Clone, Debug, PartialEq)]
struct Picker {
    options: Vec<(String, String)>,
    value: String,
    aria: &'static str,
}

const LEAVE: &str = "leave";

#[derive(Clone, Debug, PartialEq)]
struct Face {
    tab: GameTab,
    tabs: Vec<GameTab>,
    wishes: bool,
    page: Page,
    player: usize,
    pool: usize,
    row: Row,
    note: Option<GameNote>,
    busy: bool,
    copied: Option<i64>,
}

#[derive(Clone, Debug, PartialEq)]
enum Act {
    Again,
    Update,
    Import,
    Export(String),
    Pool(usize),
    Copy(i64),
    Open(GameId),
    Save,
    Another,
    Switch(String),
    Rename(String),
    Named(String),
    Ask(String),
    Remove(String),
    Cancel,
}

// Turns a part's read into its page.
fn page<T: Clone>(part: &Load<T>, shown: impl Fn(T) -> Page) -> Page {
    match part {
        Load::Idle | Load::Waiting => Page::Waiting,
        Load::Here(what) => shown(what.clone()),
        Load::Failed(why) => Page::Failed(why.clone()),
    }
}

// Names a rank the way the game does, like S-rank or 5★.
fn rank(id: GameId, rank: u8) -> String {
    match (id, rank) {
        (GameId::Zzz | GameId::ZzzCn, 4) => t("gameWindow.wishes.sRank"),
        (GameId::Zzz | GameId::ZzzCn, _) => t("gameWindow.wishes.aRank"),
        _ => format!("{rank}★"),
    }
}

// Says what a banner's next highest wish will be.
fn next_line(pool: &WishCount, top: &str) -> String {
    let top = ("rank", Arg::Text(top.to_string()));
    match pool.next {
        Next::Any => tv("gameWindow.wishes.any", &[top]),
        Next::Sure => tv("gameWindow.wishes.sure", &[top]),
        Next::Odds(odds) => tv("gameWindow.wishes.odds", &[top, ("odds", Arg::Text(odds.to_string()))]),
        Next::Untold => {
            let within = pool.limit.saturating_sub(pool.since_top).max(1);
            tv("gameWindow.wishes.within", &[top, ("n", Arg::Number(f64::from(within)))])
        }
    }
}

// Writes the day of a wish, whose time the game tells as text.
fn wish_day(time: &str) -> String {
    let day = time.get(..10).and_then(|day| day.parse::<Date>().ok());
    let noon = day.and_then(|day| crate::backend::local_timestamp(day.at(12, 0, 0, 0)));
    let parts = DateParts { weekday: false, day: true, month: true, year: true };
    noon.map_or_else(|| time.to_string(), |noon| fmt_date(noon.as_millisecond() as f64, parts))
}

// Returns a banner's numbers as names and values, the worth last with its currency.
fn numbers(pool: &WishCount, wishes: bool) -> Vec<(String, String, Option<&'static str>)> {
    let number = |n: u32| fmt_number(f64::from(n), 0, 0);
    let count = if wishes { "gameWindow.tabs.wishes" } else { "gameWindow.tabs.pulls" };
    let mut all = vec![(t(count), number(pool.total), None)];
    if let Some(average) = pool.average() {
        all.push((t("gameWindow.wishes.average"), fmt_number(f64::from(average), 0, 1), None));
    }
    if let Some(won) = pool.won {
        let of = [("won", Arg::Text(number(won.won))), ("of", Arg::Text(number(won.of)))];
        let name = tv("gameWindow.wishes.won", &[("odds", Arg::Text(won.odds.to_string()))]);
        all.push((name, tv("gameWindow.wishes.wonOf", &of), None));
    }
    if let Some((coin, worth)) = pool.worth {
        all.push((t("gameWindow.wishes.worth"), number(worth), Some(coin)));
    }
    all
}

// ------------ Parts ------------

// Plants a row that spreads its parts.
fn row(scene: &mut Scene, parent: NodeId, gap: f32) -> NodeId {
    let node = scene.add(parent, Content::Group);
    scene.set_style(node, Style { align: Align::Center, gap: (gap, 0.0), ..flow() });
    node
}

// Returns a column that takes its row's free width.
fn growing() -> Style {
    Style { grow: 1.0, shrink: 1.0, min: (Dim::Px(0.0), Dim::Auto), ..column(0.0) }
}

// Returns a margin above a part.
fn above(top: f32) -> Edges<Dim> {
    Edges { top: Dim::Px(top), ..Edges::all(Dim::Px(0.0)) }
}

// Plants a text that takes the row's free width and ends in dots when it is too long.
fn grown(scene: &mut Scene, parent: NodeId, mut look: TextLook) -> NodeId {
    look.trim = Trim::Ellipsis;
    let node = words(scene, parent, look);
    scene.set_style(node, Style { direction: Direction::Row, ..growing() });
    node
}

// Plants a text whose digits all take the same width and that never gives way.
fn plant_number(scene: &mut Scene, parent: NodeId, text: &str, size: f32, weight: u16, ink: f32) -> NodeId {
    let mut look = label(text, sans(size, weight), white(ink));
    look.tabular = true;
    let node = scene.add(parent, Content::Text(look));
    scene.set_style(node, Style { shrink: 0.0, ..flow() });
    node
}

// Plants an amount with the most it can be beside it, smaller and fainter.
pub fn plant_amount(scene: &mut Scene, parent: NodeId, (have, most): (u32, u32), (big, small): (f32, f32)) -> NodeId {
    let node = scene.add(parent, Content::Group);
    let gap = (small * 0.3, 0.0);
    scene.set_style(node, Style { align: Align::Baseline, gap, shrink: 0.0, ..flow() });
    let parts = [(have.to_string(), big, 600, 1.0), (format!("/ {most}"), small, 500, DIM)];
    for (text, size, weight, ink) in parts {
        let mut look = label(&text, display(size, weight), white(ink));
        (look.tabular, look.line_height) = (true, crate::views::LEADING_TIGHT);
        words(scene, node, look);
    }
    node
}

// Plants a picture at its size, leaving the place empty for one that isn't there.
pub fn plant_picture(scene: &mut Scene, parent: NodeId, source: Option<Source>, size: f32, radius: f32) -> NodeId {
    let look = |source| ImageLook { fit: Fit::Contain, radius: Corners::all(radius), ..ImageLook::of(source) };
    let node = scene.add(parent, source.map_or(Content::Group, |source| Content::Image(look(source))));
    scene.set_style(node, Style { size: (Dim::Px(size), Dim::Px(size)), shrink: 0.0, ..flow() });
    node
}

// Plants a bar filled to its level, placed and sized by the style.
pub fn plant_bar(scene: &mut Scene, parent: NodeId, level: f32, height: f32, style: Style) -> NodeId {
    let bar = scene.add(parent, Content::Box(plate(black(0.45), None, height / 2.0)));
    scene.set_style(bar, Style { size: (style.size.0, Dim::Px(height)), shrink: 0.0, ..style });
    let fill = scene.add(bar, Content::Box(plate(white(1.0), None, height / 2.0)));
    scene.set_style(fill, Style { size: (Dim::Pct(level * 100.0), Dim::Px(height)), ..flow() });
    bar
}

// Plants a hairline between two rows.
pub fn plant_line(scene: &mut Scene, parent: NodeId) -> NodeId {
    let line = scene.add(parent, Content::Box(plate(white(0.08), None, 0.0)));
    scene.set_style(line, Style { size: (Dim::Auto, Dim::Px(1.0)), shrink: 0.0, ..flow() });
    line
}

// Plants a green check, with words beside it when there are any.
pub fn plant_done(scene: &mut Scene, parent: NodeId, words: &str, size: f32) -> NodeId {
    let done = scene.add(parent, Content::Group);
    scene.set_style(done, Style { align: Align::Center, gap: (7.0, 0.0), shrink: 0.0, ..flow() });
    plant_icon(scene, done, Icon { shape: CHECK, size, spin: false }, DONE);
    if !words.is_empty() {
        let text = scene.add(done, Content::Text(label(words, sans(12.5, 400), white(0.85))));
        scene.set_style(text, flow());
    }
    done
}

// Returns the faint box the window's parts sit in.
fn panel() -> BoxLook {
    plate(white(0.045), Some((white(0.08), false)), RADIUS_CARD)
}

// Plants a faint card whose parts sit in a row.
fn plant_panel(scene: &mut Scene, parent: NodeId, gap: f32, padding: Edges<f32>, top: f32) -> NodeId {
    let node = scene.add(parent, Content::Box(panel()));
    let style = Style { align: Align::Center, gap: (gap, 0.0), padding, margin: above(top), shrink: 0.0, ..flow() };
    scene.set_style(node, style);
    node
}

// Plants a faint card whose parts sit under each other.
fn plant_list(scene: &mut Scene, parent: NodeId) -> NodeId {
    let node = scene.add(parent, Content::Box(panel()));
    scene.set_style(node, Style { shrink: 0.0, ..column(0.0) });
    node
}

// Plants a part's heading with a quieter word at its right.
fn plant_heading(scene: &mut Scene, parent: NodeId, title: &str, side: Option<&str>) {
    let node = scene.add(parent, Content::Group);
    let edge = Dim::Px(4.0);
    let margin = Edges { top: Dim::Px(18.0), right: edge, bottom: Dim::Px(8.0), left: edge };
    scene.set_style(node, Style { align: Align::Baseline, margin, gap: (12.0, 0.0), ..flow() });
    let text = grown(scene, node, label(title, sans(13.5, 600), white(1.0)));
    scene.set_access(text, Access::new(Role::Heading(3), title));
    if let Some(side) = side {
        plant_number(scene, node, side, 12.0, 400, DIM);
    }
}

// Plants a paragraph in soft white.
fn quiet(scene: &mut Scene, parent: NodeId, text: &str) {
    let node = words(scene, parent, wrapped(text, 13.0, 400, white(0.65), 1.55));
    scene.set_style(node, flow());
}

// Plants a card of rows that can be changed.
fn plant_card(scene: &mut Scene, parent: NodeId, gap: f32) -> NodeId {
    let node = scene.add(parent, Content::Box(card()));
    scene.set_style(node, Style { padding: pad(14.0, 12.0), shrink: 0.0, ..column(gap) });
    node
}

enum Look {
    Button(ButtonProps),
    Icon(IconButtonProps),
    Area,
}

struct Want {
    act: Act,
    parent: NodeId,
    look: Look,
}

// Wants a small button with these words.
fn small(act: Act, parent: NodeId, words: &str, disabled: bool) -> Want {
    let props = ButtonProps { label: t(words), size: Size::Sm, disabled, ..ButtonProps::default() };
    Want { act, parent, look: Look::Button(props) }
}

// Wants an icon button named by its tip.
fn icon(act: Act, parent: NodeId, shape: &'static [&'static str], words: &str, disabled: bool) -> Want {
    Want { act, parent, look: Look::Icon(IconButtonProps { disabled, ..icon_props(shape, t(words)) }) }
}

// Returns the props of an icon button named by its tip.
fn icon_props(shape: &'static [&'static str], label: String) -> IconButtonProps {
    let icon = Some(Icon { shape, size: 14.0, spin: false });
    IconButtonProps { label, placement: Placement::Bottom, icon, ..IconButtonProps::default() }
}

// Makes a box a button that lightens under the pointer.
fn area(scene: &mut Scene, node: NodeId, act: Act, rest: BoxLook, hover: BoxLook, access: Access) -> Want {
    scene.set_content(node, Content::Box(rest.clone()));
    scene.set_input(node, pressable(Focus::Stop, false));
    scene.set_states(node, lit(&rest, hover, None));
    scene.set_access(node, access);
    Want { act, parent: node, look: Look::Area }
}

enum Button {
    Action(ActionButton),
    Icon(IconButton),
    Area(NodeId),
}

impl Button {
    // Returns the button's node.
    fn node(&self) -> NodeId {
        match self {
            Button::Action(button) => button.node,
            Button::Icon(button) => button.node,
            Button::Area(node) => *node,
        }
    }

    // Reports a press on the button.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<()> {
        match self {
            Button::Action(button) => button.event(cx, event),
            Button::Icon(button) => button.event(cx, event),
            Button::Area(node) => activated(cx, *node, event).then_some(()),
        }
    }

    // Removes the button.
    fn remove(self, cx: &mut Cx) {
        match self {
            Button::Action(button) => button.remove(cx),
            Button::Icon(button) => button.remove(cx),
            Button::Area(node) => cx.drop_node(node),
        }
    }
}

// Where a page's switch and name field go once it is planted.
#[derive(Default)]
struct Spots {
    switch: Option<NodeId>,
    naming: Option<NodeId>,
}

// ------------ Notes ------------

// Plants one line of the notes.
fn plant_item(scene: &mut Scene, parent: NodeId, item: &Item) {
    let line = scene.add(parent, Content::Group);
    let padding = Edges { top: 9.0, right: 16.0, bottom: 9.0, left: 12.0 };
    let style = Style { align: Align::Center, gap: (14.0, 0.0), padding, shrink: 0.0, ..flow() };
    scene.set_style(line, style);
    plant_picture(scene, line, assets::source(&item.icon), 36.0, RADIUS_UI);
    let names = scene.add(line, Content::Group);
    scene.set_style(names, growing());
    words(scene, names, label(&item.name, sans(13.5, 500), white(1.0)));
    plant_bar(scene, line, item.level, 5.0, Style { size: (Dim::Px(150.0), Dim::Auto), ..flow() });
    let value = row(scene, line, 7.0);
    let style = Style { min: (Dim::Px(128.0), Dim::Auto), justify: Align::End, align: Align::Center, ..flow() };
    scene.set_style(value, Style { gap: (7.0, 0.0), shrink: 0.0, ..style });
    if item.done {
        plant_done(scene, value, "", 14.0);
    }
    plant_number(scene, value, &item.value, 13.0, 500, 1.0);
}

// Plants the stamina, its alert's switch and what there is to do today and this week.
fn plant_notes(scene: &mut Scene, root: NodeId, id: GameId, known: &Known) -> Spots {
    let padding = Edges { top: 16.0, right: 18.0, bottom: 18.0, left: 14.0 };
    let holder = plant_panel(scene, root, 18.0, padding, 0.0);
    plant_picture(scene, holder, stamina_icon(id), 76.0, 0.0);
    let body = scene.add(holder, Content::Group);
    scene.set_style(body, Style { gap: (0.0, 12.0), ..growing() });
    let head = scene.add(body, Content::Group);
    scene.set_style(head, Style { align: Align::End, justify: Align::Between, gap: (16.0, 0.0), ..flow() });
    let amount = scene.add(head, Content::Group);
    scene.set_style(amount, column(1.0));
    words(scene, amount, label(&t(known.unit), sans(13.5, 600), white(1.0)));
    plant_amount(scene, amount, known.stamina, (34.0, 18.0));
    let time = scene.add(head, Content::Group);
    scene.set_style(time, Style { align: Align::End, ..column(0.0) });
    if let Some(full) = &known.full {
        plant_number(scene, time, full, 13.0, 500, 1.0);
    }
    if let Some(left) = &known.left {
        plant_number(scene, time, left, 13.0, 400, DIM);
    }
    plant_bar(scene, body, known.level(), 8.0, flow());
    let alert = plant_panel(scene, root, 12.0, pad(16.0, 10.0), 10.0);
    plant_icon(scene, alert, Icon { shape: BELL, size: 16.0, spin: false }, white(0.8));
    grown(scene, alert, label(&t("gameWindow.alert"), sans(13.0, 500), white(1.0)));
    for (weekly, title) in [(false, "gameWindow.today"), (true, "gameWindow.week")] {
        let items: Vec<&Item> = known.items.iter().filter(|item| item.weekly == weekly).collect();
        if items.is_empty() {
            continue;
        }
        plant_heading(scene, root, &t(title), None);
        let list = plant_list(scene, root);
        for (at, item) in items.into_iter().enumerate() {
            if at > 0 {
                plant_line(scene, list);
            }
            plant_item(scene, list, item);
        }
    }
    Spots { switch: Some(alert), ..Spots::default() }
}

// Returns the picture of a game's stamina.
pub fn stamina_icon(id: GameId) -> Option<Source> {
    assets::source(&format!("icons/items/{}-stamina.webp", id.as_str()))
}

// ------------ Wishes ------------

// Plants a banner as a button: its currency, how far it is from its next highest wish and what that will be.
fn plant_pool(scene: &mut Scene, grid: NodeId, at: usize, pool: &WishCount, picked: bool, top: &str) -> Want {
    let node = scene.add(grid, plain_box());
    let padding = Edges { top: 12.0, right: 14.0, bottom: 13.0, left: 12.0 };
    scene.set_style(node, Style { padding, min: (Dim::Px(0.0), Dim::Auto), ..column(0.0) });
    let head = row(scene, node, 9.0);
    scene.set_style(head, Style { grow: 1.0, align: Align::Center, gap: (9.0, 0.0), ..flow() });
    plant_picture(scene, head, assets::source(&format!("icons/items/{}.webp", pool.coin)), 34.0, 0.0);
    let name = t(&format!("gameWindow.wishes.pools.{}", pool.name));
    let title = words(scene, head, wrapped(&name, 13.0, 500, white(1.0), 1.3));
    scene.set_style(title, Style { direction: Direction::Row, ..growing() });
    plant_amount(scene, head, (pool.since_top, pool.limit), (20.0, 13.0));
    let level = share((pool.since_top, pool.limit));
    plant_bar(scene, node, level, 6.0, Style { margin: above(11.0), ..flow() });
    let next = next_line(pool, top);
    let line = words(scene, node, label(&next, sans(12.0, 400), white(0.75)));
    scene.set_style(line, Style { margin: above(7.0), ..flow() });
    let look = |fill: f32, edge: f32| plate(white(fill), Some((white(edge), false)), RADIUS_CARD);
    let (rest, hover) = if picked { (look(0.12, 0.5), look(0.12, 0.5)) } else { (look(0.04, 0.1), look(0.07, 0.18)) };
    let spoken = format!("{name}, {} / {}, {next}", pool.since_top, pool.limit);
    let access = Access { checked: Some(picked), ..Access::new(Role::Radio, &spoken) };
    area(scene, node, Act::Pool(at), rest, hover, access)
}

// Plants one of the highest wishes: who it was, when, how many it took and whether the chance was lost.
fn plant_top(scene: &mut Scene, parent: NodeId, top: &TopWish, pool: &WishCount) {
    let node = scene.add(parent, Content::Group);
    let padding = Edges { top: 6.0, right: 16.0, bottom: 6.0, left: 8.0 };
    scene.set_style(node, Style { align: Align::Center, gap: (14.0, 0.0), padding, shrink: 0.0, ..flow() });
    let tile = scene.add(node, Content::Box(plate(GOLD, None, RADIUS_UI)));
    scene.set_style(tile, Style { shrink: 0.0, ..flow() });
    plant_picture(scene, tile, top.picture.as_ref().and_then(assets::picture), 42.0, RADIUS_UI);
    let names = scene.add(node, Content::Group);
    scene.set_style(names, growing());
    let line = row(scene, names, 8.0);
    let mut name = label(&top.name, sans(13.5, 500), white(1.0));
    name.trim = Trim::Ellipsis;
    let name = words(scene, line, name);
    scene.set_style(name, Style { shrink: 1.0, min: (Dim::Px(0.0), Dim::Auto), ..flow() });
    if let Some(won) = pool.won.filter(|_| top.lost) {
        let chip = scene.add(line, Content::Box(plate(white(0.0), Some((white(0.2), false)), RADIUS_SMALL)));
        scene.set_style(chip, Style { padding: pad(7.0, 0.0), shrink: 0.0, ..flow() });
        let lost = tv("gameWindow.wishes.lost", &[("odds", Arg::Text(won.odds.to_string()))]);
        words(scene, chip, label(&lost, sans(11.5, 500), white(0.8)));
    }
    plant_number(scene, names, &wish_day(&top.time), 12.0, 400, DIM);
    if top.took == 0 {
        return;
    }
    let level = share((top.took, pool.limit));
    plant_bar(scene, node, level, 6.0, Style { size: (Dim::Px(250.0), Dim::Auto), ..flow() });
    let took = scene.add(node, Content::Group);
    let size = (Dim::Px(28.0), Dim::Auto);
    scene.set_style(took, Style { size, justify: Align::End, shrink: 0.0, ..flow() });
    plant_number(scene, took, &top.took.to_string(), 14.0, 600, 1.0);
}

// Plants a player's banners, the numbers of the picked one and every highest wish it gave.
fn plant_wishes(scene: &mut Scene, root: NodeId, id: GameId, face: &Face, player: &WishPlayer, wants: &mut Vec<Want>) {
    let top = rank(id, top_rank(id));
    let grid = scene.add(root, Content::Group);
    let columns = Columns::Count(3);
    scene.set_style(grid, Style { display: Display::Grid, columns, gap: (9.0, 9.0), ..flow() });
    let picked = face.pool.min(player.pools.len().saturating_sub(1));
    for (at, pool) in player.pools.iter().enumerate() {
        wants.push(plant_pool(scene, grid, at, pool, at == picked, &top));
    }
    let Some(pool) = player.pools.get(picked) else {
        return;
    };
    let cells = plant_panel(scene, root, 0.0, Edges::all(0.0), 10.0);
    for (at, (name, value, coin)) in numbers(pool, face.wishes).into_iter().enumerate() {
        if at > 0 {
            let line = scene.add(cells, Content::Box(plate(white(0.08), None, 0.0)));
            let size = (Dim::Px(1.0), Dim::Auto);
            scene.set_style(line, Style { size, align_self: Some(Align::Stretch), shrink: 0.0, ..flow() });
        }
        let cell = scene.add(cells, Content::Group);
        let style = Style { padding: pad(16.0, 10.0), basis: Dim::Pct(0.0), ..growing() };
        scene.set_style(cell, style);
        words(scene, cell, label(&name, sans(12.0, 400), white(DIM)));
        let line = row(scene, cell, 6.0);
        if let Some(coin) = coin {
            plant_picture(scene, line, assets::source(&format!("icons/items/{coin}.webp")), 22.0, 0.0);
        }
        let mut look = label(&value, display(18.0, 600), white(1.0));
        (look.tabular, look.line_height) = (true, crate::views::LEADING_SNUG);
        words(scene, line, look);
    }
    let second = Arg::Number(f64::from(pool.second_within()));
    let next = tv("gameWindow.wishes.within", &[("rank", Arg::Text(rank(id, top_rank(id) - 1))), ("n", second)]);
    if pool.tops.is_empty() {
        return;
    }
    plant_heading(scene, root, &tv("gameWindow.wishes.every", &[("rank", Arg::Text(top))]), Some(&next));
    let list = plant_list(scene, root);
    for (at, top) in pool.tops.iter().enumerate() {
        if at > 0 {
            plant_line(scene, list);
        }
        plant_top(scene, list, top, pool);
    }
}

// ------------ Codes ------------

// Plants each code with what it gives and the button that copies it.
fn plant_codes(
    scene: &mut Scene,
    root: NodeId,
    copied: Option<i64>,
    codes: Option<&[GameCode]>,
    wants: &mut Vec<Want>,
) {
    let Some(codes) = codes.filter(|codes| !codes.is_empty()) else {
        let why = if codes.is_some() { "gameWindow.codes.empty" } else { "gameWindow.codes.off" };
        return quiet(scene, root, &t(why));
    };
    let list = plant_list(scene, root);
    for (at, code) in codes.iter().enumerate() {
        if at > 0 {
            plant_line(scene, list);
        }
        let node = scene.add(list, Content::Group);
        let style = Style { min: (Dim::Auto, Dim::Px(58.0)), padding: pad(16.0, 9.0), shrink: 0.0, ..flow() };
        scene.set_style(node, Style { align: Align::Center, gap: (16.0, 0.0), ..style });
        let names = scene.add(node, Content::Group);
        scene.set_style(names, growing());
        words(scene, names, label(&code.code, mono(13.5, 500), white(1.0)));
        if !code.rewards.is_empty() {
            words(scene, names, wrapped(&code.rewards, 12.5, 400, white(DIM), 1.4));
        }
        let copy = if copied == Some(code.id) { "gameWindow.codes.copied" } else { "gameWindow.codes.copy" };
        wants.push(small(Act::Copy(code.id), node, copy, false));
    }
}

// ------------ All Games ------------

// Plants one game's stamina, its row opening the game's own notes.
fn plant_game(scene: &mut Scene, parent: NodeId, id: GameId, known: &Known, wants: &mut Vec<Want>) {
    let open = scene.add(parent, plain_box());
    let style = Style { align: Align::Center, gap: (12.0, 0.0), padding: pad(14.0, 13.0), ..flow() };
    scene.set_style(open, Style { shrink: 0.0, ..style });
    plant_picture(scene, open, assets::source(game(id).icon), 38.0, RADIUS_UI);
    let name = game(id).name;
    let mut look = label(name, sans(13.5, 500), white(1.0));
    look.trim = Trim::Ellipsis;
    let text = words(scene, open, look);
    scene.set_style(text, Style { size: (Dim::Px(170.0), Dim::Auto), shrink: 0.0, ..flow() });
    plant_picture(scene, open, stamina_icon(id), 36.0, 0.0);
    let body = scene.add(open, Content::Group);
    scene.set_style(body, Style { gap: (0.0, 5.0), ..growing() });
    let line = scene.add(body, Content::Group);
    scene.set_style(line, Style { align: Align::Baseline, justify: Align::Between, gap: (10.0, 0.0), ..flow() });
    plant_amount(scene, line, known.stamina, (17.0, 12.5));
    if let Some(full) = &known.full {
        plant_number(scene, line, full, 12.0, 400, 0.75);
    }
    plant_bar(scene, body, known.level(), 5.0, flow());
    let amount = format!("{} {} / {}", t(known.unit), known.stamina.0, known.stamina.1);
    let spoken: Vec<String> = [name.to_string(), amount].into_iter().chain(known.full.clone()).collect();
    let (rest, hover) = (plate(white(0.0), None, RADIUS_CARD), plate(white(0.05), None, RADIUS_CARD));
    wants.push(area(scene, open, Act::Open(id), rest, hover, Access::new(Role::Button, &spoken.join(", "))));
}

// ------------ Saved Accounts ------------

// Plants one saved account with what can be done to it, returning the row a new name is typed in.
fn plant_account(
    scene: &mut Scene,
    parent: NodeId,
    account: &GameAccount,
    face: &Face,
    current: bool,
    wants: &mut Vec<Want>,
) -> Option<NodeId> {
    let node = row(scene, parent, 8.0);
    let style = Style { min: (Dim::Auto, Dim::Px(38.0)), align: Align::Center, gap: (8.0, 0.0), ..flow() };
    scene.set_style(node, style);
    let id = || account.id.clone();
    if face.row == Row::Renaming(id()) {
        wants.push(small(Act::Named(id()), node, "common.done", face.busy));
        wants.push(small(Act::Cancel, node, "common.cancel", false));
        return Some(node);
    }
    let names = scene.add(node, Content::Group);
    let min = (Dim::Px(0.0), Dim::Auto);
    scene.set_style(names, Style { direction: Direction::Column, grow: 1.0, shrink: 1.0, min, ..flow() });
    let mut name = label(&account.name, sans(13.0, 500), white(1.0));
    name.trim = Trim::Ellipsis;
    words(scene, names, name);
    if let Some(player) = account.player.as_ref().filter(|player| **player != account.name) {
        words(scene, names, label(player, sans(12.0, 400), white(0.6)));
    }
    if face.row == Row::Removing(id()) {
        let ask = scene.add(node, Content::Text(label(&t("gameWindow.accounts.ask"), sans(12.5, 400), white(0.75))));
        scene.set_style(ask, Style { shrink: 0.0, ..flow() });
        let mut remove = small(Act::Remove(id()), node, "common.remove", face.busy);
        if let Look::Button(props) = &mut remove.look {
            props.variant = Variant::Danger;
        }
        wants.extend([remove, small(Act::Cancel, node, "common.cancel", false)]);
        return None;
    }
    if current {
        let mark = row(scene, node, 6.0);
        plant_icon(scene, mark, Icon { shape: CHECK, size: 14.0, spin: false }, white(0.85));
        words(scene, mark, label(&t("gameWindow.accounts.current"), sans(12.5, 400), white(0.85)));
    } else {
        wants.push(small(Act::Switch(id()), node, "gameWindow.accounts.switch", face.busy));
    }
    wants.push(icon(Act::Rename(id()), node, PENCIL, "gameWindow.accounts.rename", face.busy));
    wants.push(icon(Act::Ask(id()), node, TRASH_2, "common.remove", face.busy));
    None
}

// The field a saved account's new name is typed in.
struct NameField {
    frame: NodeId,
    field: NodeId,
}

const NAME_INPUT: InputLook = InputLook { border: white(0.15), ..TEXT_INPUT };

// Returns the name field's frame, its border turning to the accent while focused.
fn name_frame(focused: bool) -> BoxLook {
    let line = if focused { NAME_INPUT.focused } else { NAME_INPUT.border };
    plate(NAME_INPUT.fill, Some((line, false)), NAME_INPUT.radius)
}

impl NameField {
    // Plants the field first in its row, holding a name and the focus.
    fn plant(scene: &mut Scene, parent: NodeId, value: &str) -> NameField {
        let name = t("gameWindow.accounts.name");
        let frame = scene.add(parent, Content::Box(name_frame(true)));
        scene.set_style(frame, Style { grow: 1.0, padding: pad(NAME_INPUT.pad.0 + 1.0, 7.0), ..flow() });
        scene.set_input(frame, Input { hit: Hit::Box, cursor: Cursor::Text, ..Input::default() });
        let look = FieldLook {
            text: label("", sans(NAME_INPUT.size, 400), NAME_INPUT.text),
            placeholder: name.clone(),
            placeholder_color: NAME_INPUT.placeholder,
            caret: NAME_INPUT.text,
            selection: SELECTION,
            mask: false,
            max_len: None,
            digits: false,
            hidden: false,
        };
        let field = scene.add(frame, Content::Field(look));
        scene.set_input(field, field::INPUT);
        scene.set_style(field, Style { direction: Direction::Row, ..growing() });
        scene.set_access(field, Access::new(Role::TextInput, &name));
        scene.reorder(frame, 0);
        field::set_value(scene, field, value);
        layer::hold_escape(scene, field, true);
        focus::focus(scene, Some(field), true);
        NameField { frame, field }
    }
}

// ------------ The Page ------------

// Plants what can be done with the pulls, how the last of it went and the picked player's banners.
fn plant_history(
    scene: &mut Scene,
    root: NodeId,
    id: GameId,
    face: &Face,
    players: &[WishPlayer],
    wants: &mut Vec<Want>,
) {
    let player = players.get(face.player);
    let bar = row(scene, root, 8.0);
    let margin = Edges { bottom: Dim::Px(12.0), ..Edges::all(Dim::Px(0.0)) };
    scene.set_style(bar, Style { align: Align::Center, gap: (8.0, 0.0), margin, ..flow() });
    let updated = player.filter(|player| player.updated_at > 0).map(|player| {
        let time = fmt_rel_time(player.updated_at as f64, now_ms());
        tv("gameWindow.wishes.updated", &[("time", Arg::Text(time))])
    });
    let text = grown(scene, bar, label(&updated.unwrap_or_default(), sans(13.0, 400), white(DIM)));
    scene.set_style(text, Style { margin: Edges { left: Dim::Px(4.0), ..above(0.0) }, ..growing() });
    let update = if face.busy { "gameWindow.wishes.updating" } else { "gameWindow.wishes.update" };
    let mut update = small(Act::Update, bar, update, face.busy);
    if let Look::Button(props) = &mut update.look {
        props.icon = Some(Icon { shape: REFRESH_CW, size: 14.0, spin: face.busy });
    }
    wants.push(update);
    if face.wishes {
        wants.push(small(Act::Import, bar, "gameWindow.wishes.import", face.busy));
        if let Some(player) = player {
            wants.push(small(Act::Export(player.uid.clone()), bar, "gameWindow.wishes.export", face.busy));
        }
    }
    if let Some(note) = &face.note {
        let node = plant_note(scene, root, note);
        scene.set_style(node, Style { align: Align::Center, gap: (8.0, 0.0), margin, ..flow() });
    }
    match player {
        Some(player) => plant_wishes(scene, root, id, face, player, wants),
        None => quiet(scene, root, &t(&store::pull_key(face.wishes, "howTo"))),
    }
}

// Plants a page's content and returns where its switch and name field go.
fn plant_page(scene: &mut Scene, root: NodeId, id: GameId, face: &Face, wants: &mut Vec<Want>) -> Spots {
    match &face.page {
        Page::Waiting => {
            for width in [240.0, 320.0, 200.0] {
                bone(scene, root, width, 14.0, 0.0);
            }
        }
        Page::Failed(why) => {
            quiet(scene, root, why);
            let node = row(scene, root, 8.0);
            wants.push(small(Act::Again, node, "common.tryAgain", false));
        }
        Page::Notes(known) => return plant_notes(scene, root, id, known),
        Page::Wishes(players) => plant_history(scene, root, id, face, players, wants),
        Page::Codes(codes) => plant_codes(scene, root, face.copied, codes.as_deref(), wants),
        Page::All(games) => {
            let list = plant_list(scene, root);
            for (at, (game, known)) in games.iter().enumerate() {
                if at > 0 {
                    plant_line(scene, list);
                }
                plant_game(scene, list, *game, known, wants);
            }
        }
        Page::Accounts(kept) => {
            let known = kept.signed_in || !kept.accounts.is_empty();
            quiet(scene, root, &t(if known { "gameWindow.accounts.about" } else { "gameWindow.accounts.howTo" }));
            let mut naming = None;
            if !kept.accounts.is_empty() {
                let holder = plant_card(scene, root, 4.0);
                for account in &kept.accounts {
                    let current = kept.current.as_ref() == Some(&account.id);
                    naming = plant_account(scene, holder, account, face, current, wants).or(naming);
                }
            }
            if kept.signed_in {
                let bar = row(scene, root, 8.0);
                if kept.current.is_none() {
                    wants.push(small(Act::Save, bar, "gameWindow.accounts.save", face.busy));
                }
                wants.push(small(Act::Another, bar, "gameWindow.accounts.another", face.busy));
            }
            return Spots { naming, ..Spots::default() };
        }
    }
    Spots::default()
}

// Plants how the last thing the player did went.
fn plant_note(scene: &mut Scene, parent: NodeId, note: &GameNote) -> NodeId {
    let node = row(scene, parent, 8.0);
    let (shape, ink) = if note.bad { (ALERT_TRIANGLE, RED_300) } else { (CHECK, white(0.85)) };
    plant_icon(scene, node, Icon { shape, size: 14.0, spin: false }, ink);
    let text = words(scene, node, wrapped(&note.text, 12.5, 400, ink, 1.5));
    scene.set_style(text, Style { shrink: 1.0, min: (Dim::Px(0.0), Dim::Auto), ..flow() });
    node
}

// ------------ The Window ------------

pub struct GameWindowBody {
    pub title: NodeId,
    node: NodeId,
    id: GameId,
    mark: NodeId,
    icon: Option<NodeId>,
    who: NodeId,
    bar: NodeId,
    page: NodeId,
    close: IconButton,
    picker: Option<Select>,
    tabs: Option<SegmentedControl>,
    inner: Option<NodeId>,
    switch: Option<Toggle>,
    entry: Option<NameField>,
    buttons: Vec<(Act, Button)>,
    player: Option<String>,
    pool: usize,
    row: Row,
    copied: Option<i64>,
    face: Option<Face>,
}

impl GameWindowBody {
    // Plants the window's heading, its tabs and the page of the open tab.
    pub fn plant(cx: &mut Cx, parent: NodeId, id: GameId) -> GameWindowBody {
        let [node, head, mark, title, who, bar, page] = match cx.scene() {
            Some(scene) => {
                let node = scene.add(parent, Content::Group);
                let room = Edges { top: 18.0, right: 22.0, bottom: 22.0, left: 22.0 };
                scene.set_style(node, Style { padding: room, ..column(0.0) });
                let head = row(scene, node, 12.0);
                let mark = scene.add(head, Content::Group);
                let title = scene.add(head, title_look(""));
                scene.set_style(title, Style { direction: Direction::Row, ..growing() });
                let who = row(scene, head, 4.0);
                let bar = scene.add(node, Content::Group);
                let page = scene.add(node, Content::Group);
                [node, head, mark, title, who, bar, page]
            }
            None => [parent; 7],
        };
        let close = IconButton::plant(cx, head, icon_props(X, t("common.close")));
        let alone = cx.stores.game_window.tab == GameTab::Accounts;
        if let Some(scene) = cx.scene().filter(|_| !alone) {
            let ((rest, states), side) = (button_box(), Dim::Px(34.0));
            scene.set_content(close.node, Content::Box(rest));
            scene.set_states(close.node, states);
            let middle = Align::Center;
            let style = Style { size: (side, side), align: middle, justify: middle, shrink: 0.0, ..flow() };
            scene.set_style(close.node, style);
        }
        let mut body = GameWindowBody {
            title,
            node,
            id,
            mark,
            icon: None,
            who,
            bar,
            page,
            close,
            picker: None,
            tabs: None,
            inner: None,
            switch: None,
            entry: None,
            buttons: Vec::new(),
            player: None,
            pool: 0,
            row: Row::None,
            copied: None,
            face: None,
        };
        body.update(cx);
        body
    }

    // Returns what the window should show now.
    fn wanted(&self, cx: &Cx) -> Face {
        let stores = &*cx.stores;
        let (shown, id, now) = (&stores.game_window, self.id, now_ms());
        let tabs = store::game_tabs(stores, id);
        let tab = match shown.tab {
            GameTab::Accounts => GameTab::Accounts,
            tab if tabs.contains(&tab) => tab,
            _ => tabs.first().copied().unwrap_or(GameTab::Accounts),
        };
        let page = match tab {
            GameTab::Notes => Page::Notes(known(stores, id, now).unwrap_or_default()),
            GameTab::Wishes => page(&shown.wishes, Page::Wishes),
            GameTab::Codes => Page::Codes(codes(stores, id)),
            GameTab::All => Page::All(every(stores, now)),
            GameTab::Accounts => page(&shown.accounts, Page::Accounts),
        };
        let player = match (&page, &self.player) {
            (Page::Wishes(players), Some(uid)) => players.iter().position(|player| player.uid == *uid),
            _ => None,
        };
        Face {
            tab,
            tabs,
            wishes: moves_wishes(id),
            page,
            player: player.unwrap_or_default(),
            pool: self.pool,
            row: self.row.clone(),
            note: shown.note.clone(),
            busy: shown.busy.is_some(),
            copied: self.copied,
        }
    }

    // Returns what the heading lets the player choose from on this page, if there is a choice.
    fn choices(&self, stores: &Stores, face: &Face) -> Option<Picker> {
        if let Page::Wishes(players) = &face.page {
            let options = players.iter().map(|player| (player.uid.clone(), player.uid.clone())).collect();
            let value = players.get(face.player)?.uid.clone();
            return (players.len() > 1).then_some(Picker { options, value, aria: "gameWindow.wishes.player" });
        }
        let Some(KuroView::Shown(note)) = stores.kuro.views.get(&self.id).filter(|_| face.tab == GameTab::Notes) else {
            return None;
        };
        let named = |server: &String| {
            let own = *server == note.server && !note.player.is_empty();
            if own { format!("{} · {server}", note.player) } else { server.clone() }
        };
        let mut options: Vec<_> = note.servers.iter().map(|server| (server.clone(), named(server))).collect();
        options.push((LEAVE.to_string(), t("home.kuro.disconnect")));
        Some(Picker { options, value: note.server.clone(), aria: "gameWindow.server" })
    }

    // Redraws the window when what it shows changed, turning to another tab when the open one is gone.
    pub fn update(&mut self, cx: &mut Cx) {
        if let Some(id) = cx.stores.game_window.game.filter(|id| *id != self.id) {
            (self.id, self.player, self.pool, self.row, self.face) = (id, None, 0, Row::None, None);
            self.copied = None;
        }
        let mut face = self.wanted(cx);
        if face.tab != cx.stores.game_window.tab {
            store::show_game_tab(cx, face.tab);
            face = self.wanted(cx);
        }
        let picker = self.choices(cx.stores, &face);
        self.draw_picker(cx, picker);
        if self.face.as_ref() == Some(&face) {
            if let Some(toggle) = &mut self.switch {
                toggle.set(cx, alert_props(stamina_alerts(self.id)));
            }
            return;
        }
        self.draw_head(cx, &face);
        self.draw_page(cx, &face);
        self.face = Some(face);
    }

    // Draws the picker of servers or players, only where there is something to choose.
    fn draw_picker(&mut self, cx: &mut Cx, wanted: Option<Picker>) {
        let Some(Picker { options, value, aria }) = wanted else {
            if let Some(picker) = self.picker.take() {
                picker.remove(cx);
            }
            return;
        };
        let props = SelectProps { value, options, disabled: cx.stores.kuro.busy.is_some(), aria: Some(t(aria)) };
        match &mut self.picker {
            Some(picker) => picker.set(cx, props),
            None => self.picker = Some(Select::plant_among_buttons(cx, self.who, props)),
        }
    }

    // Draws the game's icon and name and the tabs, or the saved accounts' heading.
    fn draw_head(&mut self, cx: &mut Cx, face: &Face) {
        let alone = face.tab == GameTab::Accounts;
        let name = if alone { t("home.quickSettings.gameAccounts") } else { game(self.id).name.to_string() };
        let tabbed = !alone && face.tabs.len() > 1;
        if let Some(scene) = cx.scene() {
            let icon = assets::source(game(self.id).icon).filter(|_| !alone);
            let shown = |yes: bool| if yes { Display::Flex } else { Display::None };
            scene.set_style(self.mark, Style { display: shown(icon.is_some()), shrink: 0.0, ..flow() });
            if let Some(old) = self.icon.take() {
                scene.remove(old);
            }
            self.icon = Some(plant_picture(scene, self.mark, icon, 34.0, RADIUS_UI));
            let mut look = label(&name, display(19.0, 600), white(1.0));
            look.trim = Trim::Ellipsis;
            scene.set_content(self.title, if alone { title_look(&name) } else { Content::Text(look) });
            scene.set_access(self.title, Access::new(Role::Heading(2), &name));
            scene.set_style(self.bar, Style { display: shown(tabbed), margin: above(14.0), ..flow() });
            let least = if alone { Dim::Auto } else { Dim::Px(LEAST_HEIGHT) };
            scene.set_style(self.page, Style { min: (Dim::Auto, least), margin: above(16.0), ..column(0.0) });
        }
        if tabbed {
            let option = |tab: &GameTab| {
                let words = if *tab == GameTab::Wishes && !face.wishes { "pulls" } else { tab.as_str() };
                (tab.as_str().to_string(), t(&format!("gameWindow.tabs.{words}")))
            };
            let (options, value) = (face.tabs.iter().map(option).collect(), face.tab.as_str().to_string());
            let props = SegmentProps { options, value, width: Some(INNER), ..SegmentProps::default() };
            match &mut self.tabs {
                Some(tabs) => tabs.set(cx, props),
                None => self.tabs = Some(SegmentedControl::plant(cx, self.bar, props)),
            }
        } else if let Some(tabs) = self.tabs.take() {
            tabs.remove(cx);
        }
    }

    // Draws the open tab's page anew, keeping the focus on the same button and what is typed.
    fn draw_page(&mut self, cx: &mut Cx, face: &Face) {
        let typed = self.typed(cx);
        let held = cx.scene().and_then(|scene| focus::focused(scene));
        let on_switch = self.switch.as_ref().is_some_and(|toggle| Some(toggle.node) == held);
        let held = self.buttons.iter().find(|(_, button)| Some(button.node()) == held).map(|(act, _)| act.clone());
        self.clear(cx);
        let mut wants = Vec::new();
        let Some(scene) = cx.scene() else {
            return;
        };
        let spaced = matches!(face.page, Page::Waiting | Page::Failed(_) | Page::Accounts(_));
        let inner = scene.add(self.page, Content::Group);
        scene.set_style(inner, column(if spaced { 12.0 } else { 0.0 }));
        self.inner = Some(inner);
        let spots = plant_page(scene, inner, self.id, face, &mut wants);
        if let Some(note) = face.note.as_ref().filter(|_| !matches!(face.page, Page::Wishes(_))) {
            plant_note(scene, inner, note);
        }
        if let (Some(node), Row::Renaming(id), Page::Accounts(kept)) = (spots.naming, &face.row, &face.page) {
            let name = kept.accounts.iter().find(|account| account.id == *id).map(|account| account.name.clone());
            self.entry = Some(NameField::plant(scene, node, &typed.or(name).unwrap_or_default()));
        }
        for want in wants {
            let button = match want.look {
                Look::Button(props) => Button::Action(ActionButton::plant(cx, want.parent, props)),
                Look::Icon(props) => Button::Icon(IconButton::plant(cx, want.parent, props)),
                Look::Area => Button::Area(want.parent),
            };
            self.buttons.push((want.act, button));
        }
        self.switch = spots.switch.map(|node| Toggle::plant(cx, node, alert_props(stamina_alerts(self.id))));
        let again = self.buttons.iter().find(|(act, _)| Some(act) == held.as_ref()).map(|(_, button)| button.node());
        let again = again.or(self.switch.as_ref().filter(|_| on_switch).map(|toggle| toggle.node));
        if let (Some(node), None, Some(scene)) = (again, &self.entry, cx.scene()) {
            let keyboard = focus::keyboard_driven(scene);
            focus::focus(scene, Some(node), keyboard);
        }
    }

    // Returns the name being typed, if any.
    fn typed(&self, cx: &mut Cx) -> Option<String> {
        let field = self.entry.as_ref()?.field;
        cx.scene().map(|scene| field::value(scene, field))
    }

    // Takes away what the page holds.
    fn clear(&mut self, cx: &mut Cx) {
        for (_, button) in self.buttons.drain(..) {
            button.remove(cx);
        }
        if let Some(toggle) = self.switch.take() {
            toggle.remove(cx);
        }
        self.entry = None;
        if let Some(inner) = self.inner.take() {
            cx.drop_node(inner);
        }
    }

    // Handles the window's controls, telling when it should close.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<()> {
        if self.close.event(cx, event).is_some() {
            return Some(());
        }
        if let Some(value) = self.picker.as_mut().and_then(|picker| picker.event(cx, event)) {
            return self.pick(cx, value);
        }
        if let Some(tab) = self.tabs.as_mut().and_then(|tabs| tabs.event(cx, event)) {
            if let Ok(tab) = tab.parse() {
                store::show_game_tab(cx, tab);
            }
            return None;
        }
        if let Some(on) = self.switch.as_mut().and_then(|toggle| toggle.event(cx, event)) {
            set_stamina_alerts(self.id, on);
            self.update(cx);
            return None;
        }
        let act = self.typing(cx, event).or_else(|| {
            let pressed = |(act, button): &mut (Act, Button)| button.event(cx, event).map(|()| act.clone());
            self.buttons.iter_mut().find_map(pressed)
        });
        if let Some(act) = act {
            self.act(cx, act);
        }
        None
    }

    // Does what was picked in the heading, telling when the window should close as its game was disconnected.
    fn pick(&mut self, cx: &mut Cx, value: String) -> Option<()> {
        let id = self.id;
        if self.face.as_ref().is_some_and(|face| face.tab == GameTab::Wishes) {
            (self.player, self.pool) = (Some(value), 0);
            self.update(cx);
        } else if value == LEAVE {
            store::disconnect_kuro(cx, id);
            return Some(());
        } else {
            store::show_kuro(cx, id, value);
        }
        None
    }

    // Follows the name being typed: Enter saves it and Escape lets it be.
    fn typing(&mut self, cx: &mut Cx, event: &Event) -> Option<Act> {
        let entry = self.entry.as_ref()?;
        match event {
            Event::Focus { node, .. } => {
                let look = name_frame(*node == Some(entry.field));
                cx.scene()?.set_content(entry.frame, Content::Box(look));
                None
            }
            Event::Submit { node } if *node == entry.field => match &self.row {
                Row::Renaming(id) => Some(Act::Named(id.clone())),
                _ => None,
            },
            Event::Key(key) if key.vk == VK_ESCAPE && key.down => {
                (focus::focused(cx.scene()?) == Some(entry.field)).then_some(Act::Cancel)
            }
            _ => None,
        }
    }

    // Does what a button says.
    fn act(&mut self, cx: &mut Cx, act: Act) {
        let id = self.id;
        let typed = self.typed(cx);
        self.row = match &act {
            Act::Rename(account) => Row::Renaming(account.clone()),
            Act::Ask(account) => Row::Removing(account.clone()),
            _ => Row::None,
        };
        match act {
            Act::Again => store::show_game_tab(cx, cx.stores.game_window.tab),
            Act::Update => store::read_wishes(cx, id),
            Act::Import => store::import_wishes(cx, id),
            Act::Export(uid) => store::export_wishes(cx, id, uid),
            Act::Pool(pool) => self.pool = pool,
            Act::Copy(code) => {
                let kept = codes(cx.stores, id).into_iter().flatten().find(|kept| kept.id == code);
                let copied = kept.is_some_and(|kept| clipboard::copy_text(cx.ui, cx.window, &kept.code));
                self.copied = copied.then_some(code);
            }
            Act::Open(game) => store::open_game_window(cx, game, GameTab::Notes),
            Act::Save => store::change_accounts(cx, id, AccountChange::Save(String::new())),
            Act::Another => store::change_accounts(cx, id, AccountChange::Another),
            Act::Switch(account) => store::change_accounts(cx, id, AccountChange::Switch(account)),
            Act::Named(account) => {
                store::change_accounts(cx, id, AccountChange::Rename(account, typed.unwrap_or_default()));
            }
            Act::Remove(account) => store::change_accounts(cx, id, AccountChange::Remove(account)),
            Act::Rename(_) | Act::Ask(_) | Act::Cancel => {}
        }
        self.update(cx);
    }

    // Removes the window's parts.
    pub fn remove(mut self, cx: &mut Cx) {
        self.clear(cx);
        self.close.remove(cx);
        if let Some(picker) = self.picker {
            picker.remove(cx);
        }
        cx.drop_node(self.node);
    }
}

// Returns the props of the stamina alert's switch.
fn alert_props(checked: bool) -> ToggleProps {
    ToggleProps { checked, aria: Some(t("gameWindow.alert")), compact: true, ..ToggleProps::default() }
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use crate::backend::library::kuro_notes::KuroFact;
    use crate::backend::library::wishes::Won;

    use super::*;

    const NOW: f64 = 1_000_000_000_000.0;
    const HOUR_MS: f64 = 60.0 * MINUTE_MS;

    fn clock() -> TimeFormat {
        TimeFormat::parse("24h")
    }

    #[test]
    fn a_note_says_how_much_is_done() {
        let told = |what, amount| {
            let item = item(GameId::Wuwa, what, amount).unwrap();
            (item.value, item.brief, item.done)
        };
        let line = |value: &str, brief: &str, done| (value.to_string(), brief.to_string(), done);
        assert_eq!(told("activity", (60, 100)), line("60 / 100", "60/100", false));
        assert_eq!(told("activity", (100, 100)), line("100 / 100", "100/100", true));
        assert_eq!(told("podcast", (6000, 12000)), line("6,000 / 12,000", "50%", false));
        assert_eq!(told("crystals", (480, 480)), line("480 / 480", "480/480", false), "a full store is not a task");
        assert!(item(GameId::Wuwa, "somethingNew", (1, 2)).is_none());
    }

    #[test]
    fn a_time_far_away_names_its_day() {
        let full = |wait| full_at_words(NOW + wait, NOW, clock());
        assert!(full(HOUR_MS).starts_with("Full at "));
        assert!(full(DAY_MS).starts_with("Full tomorrow at "));
        assert!(!full(3.0 * DAY_MS).contains("tomorrow"));
    }

    #[test]
    fn every_line_a_game_can_tell_has_its_words_and_icon() {
        for (id, whats) in [
            (GameId::Wuwa, ["activity", "crystals", "podcast"]),
            (GameId::Pgr, ["activity", "cage", "zone"]),
        ] {
            assert!(stamina_icon(id).is_some(), "{id:?}");
            for what in whats {
                let item = item(id, what, (1, 2)).unwrap();
                assert!(assets::source(&item.icon).is_some(), "{}", item.icon);
            }
        }
        for id in GameId::ALL {
            let feed = crate::backend::library::game_profiles::profile(id.as_str()).wishes.as_ref();
            for pool in feed.iter().flat_map(|feed| feed.pools) {
                let price = pool.price.unwrap_or(feed.unwrap().price);
                for coin in [Some(pool.coin), (price.each > 0).then_some(price.coin)].into_iter().flatten() {
                    assert!(assets::source(&format!("icons/items/{coin}.webp")).is_some(), "{coin}");
                }
                assert!(has(&format!("gameWindow.wishes.pools.{}", pool.name)), "{}", pool.name);
            }
        }
    }

    #[test]
    fn stamina_says_when_it_is_full() {
        let note = KuroNote {
            stamina: (37, 240),
            full_at: Some(NOW + 2.0 * HOUR_MS),
            facts: vec![KuroFact { what: "podcast", have: 0, most: 12000 }],
            ..KuroNote::default()
        };
        let waves = of_kuro(GameId::Wuwa, &note, NOW, clock()).unwrap();
        assert_eq!((t(waves.unit).as_str(), waves.left.as_deref()), ("Waveplates", Some("2h 0m")));
        assert!(waves.full.as_deref().unwrap().starts_with("Full at "));
        assert_eq!((waves.items[0].name.as_str(), waves.items[0].brief.as_str()), ("Weekly Pioneer Podcast", "0%"));
        let full = KuroNote { stamina: (240, 240), full_at: None, ..note.clone() };
        let raven = of_kuro(GameId::Pgr, &full, NOW, clock()).unwrap();
        assert_eq!((raven.full.as_deref(), raven.left, raven.stamina), (Some("Full"), None, (240, 240)));
        assert!(of_kuro(GameId::WuwaCn, &note, NOW, clock()).is_none());
    }

    #[test]
    fn a_game_lists_its_own_codes_and_says_when_they_are_switched_off() {
        let code = |id: i64, game: &str| GameCode { id, game: game.into(), ..GameCode::default() };
        let mut stores = Stores::default();
        stores.game_window.codes = vec![code(1, "genshin"), code(4, "hi3"), code(7, "nte")];
        let shown = |stores: &Stores, id| {
            codes(stores, id).map(|codes| codes.iter().map(|code| code.id).collect::<Vec<_>>())
        };
        assert_eq!(shown(&stores, GameId::Genshin), Some(vec![1]));
        assert_eq!(shown(&stores, GameId::Pgr), Some(vec![]));
        assert_eq!(shown(&stores, GameId::GenshinCn), Some(vec![]), "codes are for the worldwide game");
        stores.settings.values.insert("peebifyContent".to_string(), "false".to_string());
        assert_eq!(shown(&stores, GameId::Genshin), None);
    }

    #[test]
    fn a_banner_says_what_comes_next_and_how_it_went() {
        let mut pool = WishCount { total: 1638, since_top: 52, limit: 90, ..WishCount::default() };
        let next = |pool: &WishCount| next_line(pool, "5★");
        assert_eq!(next(&pool), "Next 5★ within 38");
        pool.next = Next::Sure;
        assert_eq!(next(&pool), "Next 5★ is guaranteed");
        pool.next = Next::Odds("50/50");
        assert_eq!(next(&pool), "Next 5★ is a 50/50");
        let names = |pool: &WishCount, wishes| {
            numbers(pool, wishes).into_iter().map(|(name, value, _)| format!("{name} {value}")).collect::<Vec<_>>()
        };
        assert_eq!(names(&pool, false), ["Pulls 1,638"]);
        pool.tops = vec![TopWish { took: 15, ..TopWish::default() }, TopWish { took: 16, ..TopWish::default() }];
        (pool.won, pool.worth) = (Some(Won { odds: "50/50", won: 5, of: 7 }), Some(("genshin-coin", 102_080)));
        assert_eq!(names(&pool, true), ["Wishes 1,638", "Average 15.5", "50/50 won 5 of 7", "Worth 102,080"]);
        assert_eq!((rank(GameId::Zzz, 4), rank(GameId::Zzz, 3), rank(GameId::Endfield, 6)), {
            ("S-rank".to_string(), "A-rank".to_string(), "6★".to_string())
        });
        assert!(wish_day("2026-12-09 12:00:00").contains("2026") && wish_day("soon") == "soon");
    }
}
