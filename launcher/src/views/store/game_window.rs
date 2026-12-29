// ------------ Game Window Store ------------
// What a game's window shows: its notes, pulls and codes, or its saved game accounts. Each part is read when its tab
// opens, and an answer for a game that is no longer shown is dropped.

use std::time::Instant;

use super::*;

use crate::views::ipc::{
    change_game_accounts, game_codes, has_wishes, moves_wishes, vocab, wish_export, wish_import, wish_pictures,
    wish_players, wish_read, AccountChange, GameAccounts, GameCode, KuroView, WishPlayer,
};

const CODES_FRESH: Duration = Duration::from_secs(4 * 60);
// Every game with stamina Peebify can read.
pub const NOTED: [GameId; 2] = [GameId::Wuwa, GameId::Pgr];

vocab!(GameTab {
    #[default]
    Notes = "notes",
    Wishes = "wishes",
    Codes = "codes",
    All = "all",
    Accounts = "accounts",
});

#[derive(Clone, Debug, Default, PartialEq)]
pub enum Load<T> {
    #[default]
    Idle,
    Waiting,
    Here(T),
    Failed(String),
}

impl<T> Load<T> {
    // Tells whether this part should be read now, and marks it as being read when so.
    fn start(&mut self) -> bool {
        let start = matches!(self, Load::Idle | Load::Failed(_));
        if start {
            *self = Load::Waiting;
        }
        start
    }

    // Takes a read's answer.
    fn take(&mut self, answer: Result<T, String>) {
        *self = answer.map_or_else(Load::Failed, Load::Here);
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct GameNote {
    pub text: String,
    pub bad: bool,
}

#[derive(Default)]
pub struct GameWindowStore {
    pub game: Option<GameId>,
    pub tab: GameTab,
    pub busy: Option<GameId>,
    pub note: Option<GameNote>,
    pub codes: Vec<GameCode>,
    codes_asked_at: Option<Instant>,
    pub wishes: Load<Vec<WishPlayer>>,
    pub(in crate::views) accounts: Load<GameAccounts>,
}

// Marks the window's store as changed.
fn mark(cx: &mut Cx<'_>) {
    cx.stores.changed.insert(Changed::GAME_WINDOW);
}

// ------------ The Window ------------

// Tells whether a game has a connected Kuro character.
fn connected(stores: &Stores, id: GameId) -> bool {
    matches!(stores.kuro.views.get(&id), Some(KuroView::Shown(_)))
}

// Returns a game's tabs: wishes where they are kept, codes for worldwide games, the rest for connected games.
pub fn game_tabs(stores: &Stores, id: GameId) -> Vec<GameTab> {
    let tabs = [
        (GameTab::Notes, connected(stores, id)),
        (GameTab::Wishes, has_wishes(id)),
        (GameTab::Codes, base_of(id) == id),
        (GameTab::All, NOTED.iter().filter(|id| connected(stores, **id)).count() > 1),
    ];
    tabs.into_iter().filter_map(|(tab, offered)| offered.then_some(tab)).collect()
}

// Opens a game's window on a tab, reading everything it shows anew.
pub fn open_game_window(cx: &mut Cx<'_>, id: GameId, tab: GameTab) {
    let (busy, codes) = (cx.stores.game_window.busy, std::mem::take(&mut cx.stores.game_window.codes));
    let codes_asked_at = cx.stores.game_window.codes_asked_at;
    let shown = GameWindowStore { game: Some(id), tab, busy, codes, codes_asked_at, ..GameWindowStore::default() };
    cx.stores.game_window = shown;
    open(cx.stores, Modal::Game(id));
    read_connected_kuro(cx, false);
    load(cx);
}

// Tells whether codes are read at all, which is part of Peebify online content.
pub fn codes_on(stores: &Stores) -> bool {
    stores.settings.value("peebifyContent") != "false"
}

// Reads every game's codes, unless that was done in the last few minutes, keeping the old ones when it fails.
fn read_codes(cx: &mut Cx<'_>) {
    let fresh = cx.stores.game_window.codes_asked_at.is_some_and(|at| at.elapsed() < CODES_FRESH);
    if fresh || !codes_on(cx.stores) {
        return;
    }
    cx.stores.game_window.codes_asked_at = Some(Instant::now());
    game_codes(cx, |cx, _, codes| {
        if let Some(codes) = codes.filter(|codes| *codes != cx.stores.game_window.codes) {
            cx.stores.game_window.codes = codes;
            mark(cx);
        }
    });
}

// Turns the open window to a tab, trying again when the tab's last read failed.
pub fn show_game_tab(cx: &mut Cx<'_>, tab: GameTab) {
    (cx.stores.game_window.tab, cx.stores.game_window.note) = (tab, None);
    load(cx);
}

// Reads what the shown tab needs and doesn't have.
fn load(cx: &mut Cx<'_>) {
    mark(cx);
    let Some(id) = cx.stores.game_window.game else {
        return;
    };
    let shown = &mut cx.stores.game_window;
    match shown.tab {
        GameTab::Wishes if shown.wishes.start() => {
            load_wishes(cx, id);
            wish_pictures(cx, id, move |cx, _, new| {
                if new {
                    load_wishes(cx, id);
                }
            });
        }
        GameTab::Codes => read_codes(cx),
        GameTab::All => read_connected_kuro(cx, true),
        GameTab::Accounts if shown.accounts.start() => {
            change_game_accounts(cx, id, AccountChange::Look, move |cx, _, answer| {
                if cx.stores.game_window.game == Some(id) {
                    cx.stores.game_window.accounts.take(answer);
                    mark(cx);
                }
            });
        }
        _ => {}
    }
}

// ------------ What The Player Does ------------
// One of these runs at a time. How it went is told in the window, or as a notice when the window was closed meanwhile.

// Marks the store busy with a game and tells whether nothing else was running.
fn begin(cx: &mut Cx<'_>, id: GameId) -> bool {
    let free = cx.stores.game_window.busy.is_none();
    if free {
        (cx.stores.game_window.busy, cx.stores.game_window.note) = (Some(id), None);
        mark(cx);
    }
    free
}

// Ends what was running and tells how it went, if there is anything to tell.
fn finish(cx: &mut Cx<'_>, id: GameId, title: &str, told: Result<Option<String>, String>) {
    cx.stores.game_window.busy = None;
    mark(cx);
    let (text, bad) = match told {
        Ok(None) => return,
        Ok(Some(text)) => (text, false),
        Err(error) => (if error.is_empty() { t("common.genericError") } else { error }, true),
    };
    if bad {
        log::warn!("[game window] {}: {text}", id.as_str());
    }
    if matches!(cx.stores.modal.modal, Some(Modal::Game(open)) if open == id) {
        cx.stores.game_window.note = Some(GameNote { text, bad });
        return;
    }
    let notice = if bad {
        Notice::new(NotifType::Error, t(title), text)
    } else {
        Notice::new(NotifType::Success, text, crate::views::data::game(id).name.to_string())
    };
    cx.stores.notifications.push(notice.target(View::Home, Some(id)), now_ms());
    cx.stores.changed.insert(Changed::NOTIFICATIONS);
}

// Returns the key of some words about pulls, which are called wishes in HoYoverse's games only.
pub fn pull_key(wishes: bool, what: &str) -> String {
    if wishes { format!("gameWindow.wishes.{what}") } else { format!("gameWindow.pulls.{what}") }
}

// Reads the kept wishes of a game into the store.
fn load_wishes(cx: &mut Cx<'_>, id: GameId) {
    wish_players(cx, id, move |cx, _, answer| {
        if cx.stores.game_window.game == Some(id) {
            cx.stores.game_window.wishes.take(answer);
            mark(cx);
        }
    });
}

// Tells how many wishes were new and shows them.
fn wishes_added(cx: &mut Cx<'_>, id: GameId, added: Result<Option<usize>, String>) {
    let key = |what| pull_key(moves_wishes(id), what);
    let told = added.map(|added| {
        added.map(|n| match n {
            0 => t(&key("none")),
            _ => tv(&key("added"), &[("count", Arg::Number(n as f64))]),
        })
    });
    let read = matches!(told, Ok(Some(_)));
    finish(cx, id, &key("failed"), told);
    if read {
        load_wishes(cx, id);
    }
}

// Reads a game's new wishes from its publisher.
pub fn read_wishes(cx: &mut Cx<'_>, id: GameId) {
    if begin(cx, id) {
        wish_read(cx, id, move |cx, _, added| wishes_added(cx, id, added.map(Some)));
    }
}

// Adds the wishes of a file the player picks.
pub fn import_wishes(cx: &mut Cx<'_>, id: GameId) {
    if begin(cx, id) {
        wish_import(cx, id, move |cx, _, added| wishes_added(cx, id, added));
    }
}

// Saves a player's wishes as a file.
pub fn export_wishes(cx: &mut Cx<'_>, id: GameId, uid: String) {
    if begin(cx, id) {
        wish_export(cx, id, uid, move |cx, _, saved| {
            finish(cx, id, "gameWindow.wishes.failed", saved.map(|()| None));
        });
    }
}

// Does one change to a game's saved accounts and shows how they stand.
pub(in crate::views) fn change_accounts(cx: &mut Cx<'_>, id: GameId, change: AccountChange) {
    let next = matches!(change, AccountChange::Another).then(|| t("gameWindow.accounts.anotherDone"));
    if begin(cx, id) {
        change_game_accounts(cx, id, change, move |cx, _, answer| {
            let told = answer.map(|accounts| {
                if cx.stores.game_window.game == Some(id) {
                    cx.stores.game_window.accounts = Load::Here(accounts);
                }
                next
            });
            if cx.stores.kuro.views.contains_key(&id) {
                read_kuro(cx, id, true);
            }
            finish(cx, id, "gameWindow.accounts.failed", told);
        });
    }
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_have_a_tab_in_worldwide_games_only() {
        let mut stores = Stores::default();
        assert_eq!(game_tabs(&stores, GameId::Nte), [GameTab::Codes]);
        assert_eq!(game_tabs(&stores, GameId::GenshinCn), [GameTab::Wishes]);
        assert_eq!(game_tabs(&stores, GameId::Wuwa), [GameTab::Wishes, GameTab::Codes]);
        stores.kuro.views.insert(GameId::Wuwa, KuroView::Shown(Default::default()));
        assert_eq!(game_tabs(&stores, GameId::Wuwa), [GameTab::Notes, GameTab::Wishes, GameTab::Codes]);
        stores.kuro.views.insert(GameId::Pgr, KuroView::Shown(Default::default()));
        assert_eq!(game_tabs(&stores, GameId::Pgr), [GameTab::Notes, GameTab::Codes, GameTab::All]);
    }

    #[test]
    fn a_part_is_read_once_and_again_after_a_failure() {
        let mut part: Load<u32> = Load::Idle;
        assert!(part.start() && !part.start());
        part.take(Err("no".to_string()));
        assert!(part.start());
        part.take(Ok(1));
        assert!(!part.start() && part == Load::Here(1));
    }
}
