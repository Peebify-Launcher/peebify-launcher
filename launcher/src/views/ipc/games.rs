// ------------ Games Bridge ------------
// Typed calls and readers for games and launching, the download queue and where a job failure becomes a
// notification, the news panel and game upkeep, and everything the install dialog needs.

use super::*;

use crate::backend::library::launch;
pub(crate) use crate::backend::library::launch::{
    GameLinks, GameUpdate, GameUpdateVersions, PreDownload, Social, SteamCopy,
};
pub(crate) use crate::backend::library::news::{NewsData, NewsEntry, NewsList};
pub(crate) use crate::backend::system::config::GameEntry;

// ------------ Games and Launching ------------
// Listing games, launching them, and the events for a game starting, stopping, failing to launch, or having an update
// available.

#[derive(Clone, Debug, PartialEq)]
pub struct GameInfo {
    pub id: GameId,
    pub installed: bool,
    pub pending_install: Option<PendingInstall>,
    pub unfinished: bool,
    pub quality_switch: Option<ResourceQuality>,
}

// Turns the backend's game entries into the game list in the views' order, a game it left out reading as not installed.
pub fn game_infos(entries: Vec<GameEntry>) -> Vec<GameInfo> {
    let quality = |word: Option<&str>| word.and_then(|word| word.parse::<ResourceQuality>().ok());
    let mut entries: HashMap<&str, GameEntry> = entries.into_iter().map(|entry| (entry.game_id, entry)).collect();
    GameId::ALL
        .into_iter()
        .map(|id| {
            let Some(entry) = entries.remove(id.as_str()) else {
                return GameInfo {
                    id,
                    installed: false,
                    pending_install: None,
                    unfinished: false,
                    quality_switch: None,
                };
            };
            let chosen = quality(entry.resource_quality.as_deref());
            let switch_to = quality(entry.quality_switch.as_deref());
            GameInfo {
                id,
                installed: entry.installed,
                pending_install: entry.pending_install,
                unfinished: entry.update_incomplete,
                quality_switch: switch_to.filter(|target| chosen.is_none_or(|chosen| chosen == *target)),
            }
        })
        .collect()
}

// Reads every game's entry for the game list, handing the caller none when the read fails.
pub fn list_games(cx: &mut Cx<'_>, then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<Vec<GameInfo>>) + 'static) {
    use crate::backend::system::config;
    let work = |app: &App| Ok(config::game_infos(app));
    ask_blocking(cx, "get-config", work, move |cx, screens, entries| {
        then(cx, screens, quietly(entries).map(game_infos));
    });
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Launched {
    pub accepted: bool,
    pub via_steam: bool,
}

// Launches the game and tells the caller whether it was accepted and whether Steam runs it.
pub fn launch_game(cx: &mut Cx<'_>, id: GameId, then: impl FnOnce(&mut Cx<'_>, &mut Screens, Launched) + 'static) {
    let task = move |app: App| async move { launch::launch_game(&app, id.as_str()).await };
    act(cx, "launch-game", Some("actions.failed.launch"), task, move |cx, screens, launched| {
        let launched = match launched {
            Ok(launched) => Launched { accepted: true, via_steam: launched.via_steam },
            Err(_) => Launched { accepted: false, via_steam: false },
        };
        then(cx, screens, launched);
    });
}

// Returns which of the given games are among the running ones.
pub fn running_ids(running: &[String], ids: &[GameId]) -> Vec<GameId> {
    ids.iter().copied().filter(|id| running.iter().any(|on| on == id.as_str())).collect()
}

// Asks which of the given games are running and hands them to the caller.
pub fn get_running_game_ids(
    cx: &mut Cx<'_>,
    ids: Vec<GameId>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<Vec<GameId>>) + 'static,
) {
    let work = |app: &App| Ok(launch::get_running_game(app));
    ask_blocking(cx, "get-running-game", work, move |cx, screens, running| {
        then(cx, screens, running.ok().map(|running| running_ids(&running, &ids)));
    });
}

// Force-stops the running game, telling a failure.
pub fn kill_game(cx: &mut Cx<'_>, id: GameId) {
    let task = move |app: App| async move { launch::kill_game(&app, id.as_str()).await };
    act(cx, "kill-game", Some("actions.failed.killGame"), task, |_, _, _| {});
}

// Adds the game to each Steam library and hands back how many took it, or none when it failed.
pub fn add_game_to_steam(
    cx: &mut Cx<'_>,
    id: GameId,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<usize>) + 'static,
) {
    let task = move |app: App| async move { crate::backend::library::steam::add_to_steam(&app, id.as_str()).await };
    act(cx, "add-to-steam", Some("actions.failed.addToSteam"), task, move |cx, screens, added| {
        then(cx, screens, added.ok());
    });
}

// Reads whether the game is a Steam copy and whether Steam is there, or none when the read fails.
pub fn read_steam_copy(
    cx: &mut Cx<'_>,
    id: GameId,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<SteamCopy>) + 'static,
) {
    let task = move |app: App| async move { launch::get_steam_install(&app, id.as_str()).await };
    ask(cx, "get-steam-install", task, move |cx, screens, copy| {
        if let Err(error) = &copy {
            log::warn!("[read] get-steam-install failed: {error}");
        }
        then(cx, screens, copy.ok());
    });
}

// Reads the id of the game that just started.
pub fn game_started(p: &Value) -> String {
    id_of(p)
}

// Reads the id of the game that just stopped.
pub fn game_stopped(p: &Value) -> String {
    id_of(p)
}

// Reads the game id and reason of a launch that failed.
pub fn game_launch_failed(p: &Value) -> (String, String) {
    (id_of(p), string(&p["reason"]))
}

// Reads the game id, error and message of mods that failed to load.
pub fn mods_load_failed(p: &Value) -> (String, String, String) {
    (string(&p["gameId"]), string(&p["error"]), string(&p["message"]))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModsNoticeKind {
    Tidied,
    Settings,
    CustomLauncher,
    Unconfirmed,
    GameUpdated,
    StillIn,
    StagedOnly,
    PakSyncFailed,
    Restarted { mods: bool, fps: bool },
}

// Reads a mods notice into its kind, game id and message, or none when there is nothing to tell.
pub fn mods_notice(p: &Value) -> Option<(ModsNoticeKind, String, String)> {
    let message = p.get("message").and_then(Value::as_str).unwrap_or_default().to_string();
    let flag = |name: &str| p.get(name).and_then(Value::as_bool).unwrap_or(false);
    let kind = match p.get("kind").and_then(Value::as_str) {
        Some("customLauncher") => ModsNoticeKind::CustomLauncher,
        Some("unconfirmed") => ModsNoticeKind::Unconfirmed,
        Some("gameUpdated") => ModsNoticeKind::GameUpdated,
        Some("stillIn") => ModsNoticeKind::StillIn,
        Some("stagedOnly") => ModsNoticeKind::StagedOnly,
        Some("pakSyncFailed") => ModsNoticeKind::PakSyncFailed,
        Some("restarted") => ModsNoticeKind::Restarted { mods: flag("mods"), fps: flag("fps") },
        Some("settings") if !message.is_empty() => ModsNoticeKind::Settings,
        _ if !message.is_empty() => ModsNoticeKind::Tidied,
        _ => return None,
    };
    Some((kind, id_of(p), message))
}

// Checks the game for an update, forcing a fresh check when asked, and hands the result back.
pub fn check_game_update(
    cx: &mut Cx<'_>,
    id: GameId,
    force: bool,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Result<GameUpdate, String>) + 'static,
) {
    let task = move |app: App| async move { launch::check_for_updates(&app, id.as_str(), force).await };
    ask(cx, "check-for-updates", task, then);
}

// Reads an update available event into the game id, whether an update is out and the versions, or none without an id.
pub fn update_available(p: &Value) -> Option<(String, bool, GameUpdateVersions)> {
    let id = p.get("gameId").filter(|id| is_set(id))?;
    let available = p.get("updateAvailable").is_none_or(is_set);
    Some((id.as_str().map_or_else(|| id.to_string(), str::to_string), available, launch::update_versions(p)))
}

// ------------ News and Active Game ------------
// The news panel and game links, the active game, wiping launcher data, and game upkeep: repair, clean-up, move,
// uninstall.

#[derive(Default)]
struct ActiveGame {
    wanted: Option<String>,
    sending: bool,
}

impl ActiveGame {
    // Records the wanted active game and returns it when no send is already running.
    fn want(&mut self, id: &str) -> Option<String> {
        self.wanted = Some(id.to_string());
        if self.sending {
            return None;
        }
        self.sending = true;
        self.wanted.clone()
    }

    // Returns the newer wanted game after a send, or none once the backend has caught up.
    fn sent(&mut self, sent: &str) -> Option<String> {
        match &self.wanted {
            Some(wanted) if wanted != sent => Some(wanted.clone()),
            _ => {
                self.sending = false;
                None
            }
        }
    }
}

// Tells the backend which game is active, sending only the latest choice after a running send.
pub fn apply_active_game(cx: &mut Cx<'_>, id: GameId) {
    if let Some(first) = cx.ui.slot::<ActiveGame>().want(id.as_str()) {
        send_active_game(cx, first);
    }
}

// Sends the active game and follows up with any game chosen while it was sending.
fn send_active_game(cx: &mut Cx<'_>, id: String) {
    use crate::backend::system::config;
    let requested = id.clone();
    let task = move |app: App| async move { config::set_active_game(&app, requested).await };
    act(cx, "set-active-game", Some("actions.failed.switchGame"), task, move |cx, _, _| {
        if let Some(next) = cx.ui.slot::<ActiveGame>().sent(&id) {
            send_active_game(cx, next);
        }
    });
}

// Reads the game's news panel data, handing the caller none when the read fails or the news is malformed.
pub fn get_news_data(
    cx: &mut Cx<'_>,
    id: GameId,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<NewsData>) + 'static,
) {
    let task = move |app: App| async move { crate::backend::library::news::news_data(&app, id.as_str()).await };
    ask(cx, "get-news-data", task, move |cx, screens, news| {
        if let Err(error) = &news {
            log::warn!("[read] get-news-data failed: {error}");
        }
        then(cx, screens, news.ok());
    });
}

// Reads the game's last saved news panel data, or none when nothing is saved.
pub fn get_saved_news_data(
    cx: &mut Cx<'_>,
    id: GameId,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<NewsData>) + 'static,
) {
    let task = move |app: App| async move { crate::backend::library::news::saved_news_data(&app, id.as_str()).await };
    ask(cx, "get-news-data", task, move |cx, screens, news| {
        if let Err(error) = &news {
            log::warn!("[read] get-news-data failed: {error}");
        }
        then(cx, screens, news.ok().flatten());
    });
}

// Reads every game's social and community tool links.
pub fn get_game_links(
    cx: &mut Cx<'_>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, HashMap<String, GameLinks>) + 'static,
) {
    ask_blocking(cx, "get-game-links", |_| Ok(launch::get_game_links()), move |cx, screens, links| {
        then(cx, screens, links.unwrap_or_default());
    });
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sends_only_the_latest_game_after_the_one_in_flight() {
        let mut active = ActiveGame::default();
        let mut sent = Vec::new();
        sent.extend(active.want("genshin"));
        sent.extend(active.want("wuwa"));
        sent.extend(active.want("zzz"));
        let next = active.sent("genshin");
        sent.extend(next.clone());
        assert_eq!(active.sent(&next.unwrap()), None);
        assert_eq!(sent, ["genshin", "zzz"]);
        assert_eq!(active.want("hsr").as_deref(), Some("hsr"));
    }

    #[test]
    fn only_the_wanted_games_that_run_are_listed() {
        let running = ["wuwa".to_string(), "zzz".to_string(), "unknown".to_string()];
        let ids = [GameId::Genshin, GameId::Wuwa, GameId::Zzz];
        assert_eq!(running_ids(&running, &ids), vec![GameId::Wuwa, GameId::Zzz]);
        assert!(running_ids(&[], &ids).is_empty());
    }
}
