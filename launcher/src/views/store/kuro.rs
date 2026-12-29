// ------------ Kuro Store ------------
// The notes Home's card shows in Kuro's games, for the games the player connected. Only the game and the server picked
// for it are kept, as "game:server".

use super::*;

use crate::views::ipc::{kuro_connect, kuro_look, KuroView};

const CONNECTED_KEY: &str = "kuroNotes";
const LOOK_AGAIN: Duration = Duration::from_secs(20);

#[derive(Default)]
pub struct KuroStore {
    pub views: HashMap<GameId, KuroView>,
    pub busy: Option<GameId>,
    turns: HashMap<GameId, u64>,
}

// Returns the kept lines of the other games, and the server kept for this one when it is connected.
fn kept(id: GameId) -> (Vec<String>, Option<String>) {
    let lines = tray::get(CONNECTED_KEY).and_then(|kept| serde_json::from_value(kept).ok()).unwrap_or_default();
    split(lines, id.as_str())
}

// Takes one game's line out of the kept ones and returns the rest with the server it named.
fn split(lines: Vec<String>, game: &str) -> (Vec<String>, Option<String>) {
    let own = |line: &String| line.split_once(':').is_some_and(|(of, _)| of == game);
    let (own, others): (Vec<_>, Vec<_>) = lines.into_iter().partition(own);
    let server = own.first().and_then(|line| line.split_once(':')).map(|(_, server)| server.to_string());
    (others, server)
}

// Keeps what a game's card shows and redraws it.
fn take(cx: &mut Cx<'_>, id: GameId, view: KuroView) {
    cx.stores.kuro.views.insert(id, view);
    cx.stores.changed.insert(Changed::STAMINA);
}

// Starts a read whose answer counts only until the game's next one starts, and returns its number.
fn asked(cx: &mut Cx<'_>, id: GameId) -> u64 {
    let turn = cx.stores.kuro.turns.entry(id).or_default();
    *turn += 1;
    *turn
}

// Tells whether a read is still the game's last one.
fn counts(cx: &Cx<'_>, id: GameId, turn: u64) -> bool {
    cx.stores.kuro.turns.get(&id) == Some(&turn)
}

// Tells whether a read deserves a second look: it failed, or it would take away the numbers a card shows.
fn doubtful(shown: Option<&KuroView>, view: Option<&KuroView>) -> bool {
    match view {
        None => true,
        Some(KuroView::SignedOut | KuroView::Nothing) => matches!(shown, Some(KuroView::Shown(_))),
        Some(_) => false,
    }
}

// Reads a game's note, keeping the last one when Kuro can't be reached. Unless `sure`, a doubtful read is done again.
pub fn read_kuro(cx: &mut Cx<'_>, id: GameId, sure: bool) {
    if cx.stores.kuro.busy == Some(id) {
        return;
    }
    let turn = asked(cx, id);
    kuro_look(cx, id, kept(id).1, move |cx, _, view| {
        if !counts(cx, id, turn) {
            return;
        }
        if !sure && doubtful(cx.stores.kuro.views.get(&id), view.as_ref()) {
            cx.after(LOOK_AGAIN, move |cx, _| {
                if counts(cx, id, turn) {
                    read_kuro(cx, id, true);
                }
            });
        } else if let Some(view) = view {
            take(cx, id, view);
        }
    });
}

// Reads every connected game, or only those that nothing is known of yet.
pub(super) fn read_connected_kuro(cx: &mut Cx<'_>, all: bool) {
    for id in NOTED.into_iter().filter(|id| kept(*id).1.is_some()) {
        if all || !cx.stores.kuro.views.contains_key(&id) {
            read_kuro(cx, id, false);
        }
    }
}

// Connects a game, on the server it was last shown for when it was connected before.
pub fn connect_kuro(cx: &mut Cx<'_>, id: GameId) {
    show_kuro(cx, id, kept(id).1.unwrap_or_default());
}

// Reads a server's note and keeps the game connected to it, telling when Kuro can't be reached.
pub fn show_kuro(cx: &mut Cx<'_>, id: GameId, server: String) {
    if cx.stores.kuro.busy.is_some() {
        return;
    }
    cx.stores.kuro.busy = Some(id);
    let turn = asked(cx, id);
    cx.stores.changed.insert(Changed::STAMINA);
    kuro_connect(cx, id, server.clone(), move |cx, _, view| {
        cx.stores.kuro.busy = None;
        cx.stores.changed.insert(Changed::STAMINA);
        if let Some(view) = view.filter(|_| counts(cx, id, turn)) {
            let mut lines = kept(id).0;
            lines.push(format!("{}:{server}", id.as_str()));
            tray::put(CONNECTED_KEY, json!(lines));
            take(cx, id, view);
        }
    });
}

// Stops asking Kuro about a game.
pub fn disconnect_kuro(cx: &mut Cx<'_>, id: GameId) {
    asked(cx, id);
    tray::put(CONNECTED_KEY, json!(kept(id).0));
    take(cx, id, KuroView::Offer);
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_game_keeps_its_own_server() {
        let lines = || vec!["wuwa:Europe".to_string(), "pgr:".to_string()];
        assert_eq!(split(lines(), "wuwa"), (vec!["pgr:".to_string()], Some("Europe".to_string())));
        assert_eq!(split(lines(), "pgr").1.as_deref(), Some(""), "connected with no server picked");
        assert_eq!(split(lines(), "genshin"), (lines(), None));
    }

    #[test]
    fn a_card_never_loses_its_numbers_on_one_read() {
        let shown = KuroView::Shown(Default::default());
        for gone in [KuroView::SignedOut, KuroView::Nothing] {
            assert!(doubtful(Some(&shown), Some(&gone)));
            assert!(!doubtful(Some(&KuroView::Offer), Some(&gone)) && !doubtful(None, Some(&gone)));
        }
        assert!(!doubtful(Some(&shown), Some(&shown)) && !doubtful(None, Some(&shown)));
        assert!(doubtful(Some(&shown), None) && doubtful(None, None), "a failed read is tried once more");
    }
}
