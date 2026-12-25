// ------------ Playtime ------------
// Playtime totals, sessions and daily minutes, and removing a session.

use super::*;

use crate::backend::library::playtime as tracker;
pub use crate::playtime::*;

// Reads the playtime totals, sessions and daily minutes and hands them to the caller.
pub fn get_playtime(cx: &mut Cx<'_>, then: impl FnOnce(&mut Cx<'_>, &mut Screens, PlaytimeData) + 'static) {
    let work = |app: &App| Ok(tracker::get_playtime_data(app));
    ask_blocking(cx, "get-playtime-data", work, move |cx, screens, data| then(cx, screens, data.unwrap_or_default()));
}

// Loads the sessions played before a given time, handing the caller none only if the read's task died.
pub fn get_older_sessions(
    cx: &mut Cx<'_>,
    before: f64,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<OlderSessions>) + 'static,
) {
    let work = move |app: &App| Ok(tracker::get_playtime_sessions(app, before));
    ask_blocking(cx, "get-playtime-sessions", work, move |cx, screens, older| then(cx, screens, older.ok()));
}

// Removes one playtime session of a game and tells the caller whether it was removed.
pub fn delete_playtime_session(
    cx: &mut Cx<'_>,
    game_id: &str,
    start: f64,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static,
) {
    let game_id = game_id.to_string();
    let task = move |app: App| async move { tracker::delete_session(&app, game_id, start).await };
    act(cx, "playtime-delete-session", Some("actions.failed.removeSession"), task, move |cx, screens, removed| {
        then(cx, screens, removed.is_ok());
    });
}
