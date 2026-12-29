// ------------ Stamina ------------
// Which games' stamina Peebify can read, and the alert an hour before it is full in the games the player turned it on
// for. It comes from Kuro itself.

use std::time::Duration;

use serde_json::json;
use tokio::sync::Notify;

use super::kuro_notes::{self, KuroView};
use super::game_profiles;
use crate::backend::system::host::{self, App};
use crate::backend::system::{platform, tray};
use crate::views::text::{fmt_hm, t, tv, Arg};

const KURO_GAMES: [(&str, &str); 2] = [("wuwa", "home.kuro.waveplates"), ("pgr", "home.kuro.serum")];

// Returns the key of what a Kuro game calls its stamina, or nothing for any other game.
pub fn of_kuro(game: &str) -> Option<&'static str> {
    KURO_GAMES.iter().find(|(id, _)| *id == game).map(|(_, words)| *words)
}

// ------------ The Alert's Switch ------------

const ALERTS_KEY: &str = "staminaAlerts";
const TOLD_KEY: &str = "staminaTold";

static SWITCHED: Notify = Notify::const_new();

// Reads a kept list of words.
fn lines(key: &str) -> Vec<String> {
    tray::get(key).and_then(|kept| serde_json::from_value(kept).ok()).unwrap_or_default()
}

// Tells whether the player wants to be told before a game's stamina is full.
pub fn alerts(game: &str) -> bool {
    lines(ALERTS_KEY).iter().any(|on| on == game)
}

// Turns a game's alert on or off.
pub fn set_alerts(game: &str, on: bool) {
    let mut games = lines(ALERTS_KEY);
    games.retain(|other| other != game);
    if on {
        games.push(game.to_string());
    }
    tray::put(ALERTS_KEY, json!(games));
    SWITCHED.notify_one();
}

// ------------ Telling It In Time ------------
// Every fill is told once. Spending stamina moves the moment it is full, which makes it a new fill.

const FIRST_LOOK: Duration = Duration::from_secs(60);
const LONGEST_WAIT: Duration = Duration::from_secs(30 * 60);
const SHORTEST_WAIT: Duration = Duration::from_secs(60);
const LEAD_MS: f64 = 60.0 * 60.0 * 1000.0;
const SAME_FILL_MS: f64 = 30.0 * 60.0 * 1000.0;

#[derive(Clone, Debug, PartialEq)]
struct Fill {
    game: String,
    player: String,
    full_at: f64,
}

impl Fill {
    // Returns what tells one player's stamina apart.
    fn key(&self) -> String {
        format!("{}:{}", self.game, self.player)
    }
}

// Looks at the stamina of the games with an alert while the launcher runs.
pub(crate) fn watch(app: &App) {
    let app = app.clone();
    host::spawn(async move {
        tokio::time::sleep(FIRST_LOOK).await;
        loop {
            let games = lines(ALERTS_KEY);
            if games.is_empty() {
                SWITCHED.notified().await;
                continue;
            }
            let (soon, told, wait) =
                due(fills(&games).await, lines(TOLD_KEY), crate::backend::now_ms() as f64);
            tray::put(TOLD_KEY, json!(told));
            for fill in soon {
                tell(&app, &fill);
            }
            tokio::select! {
                () = SWITCHED.notified() => {}
                () = tokio::time::sleep(wait) => {}
            }
        }
    });
}

// Reads when each of the games' stamina is full, leaving out what is full already or can't be read.
async fn fills(games: &[String]) -> Vec<Fill> {
    let mut found = Vec::new();
    let connected = lines("kuroNotes");
    let servers = connected.iter().filter_map(|line| line.split_once(':'));
    for (game, server) in servers.filter(|(game, _)| games.iter().any(|on| on == game)) {
        match kuro_notes::look(game, Some(server)).await {
            Ok(KuroView::Shown(note)) => found.extend(note.full_at.map(|full_at| Fill {
                game: game.to_string(),
                player: note.server,
                full_at,
            })),
            Ok(_) => {}
            Err(e) => log::info!("[stamina] {game} could not be read: {e}"),
        }
    }
    found
}

// Returns which fills to tell now, what counts as told after it, and how long to wait before looking again.
fn due(fills: Vec<Fill>, mut told: Vec<String>, now: f64) -> (Vec<Fill>, Vec<String>, Duration) {
    let mut wait = LONGEST_WAIT;
    let mut soon = Vec::new();
    for fill in fills {
        let left = fill.full_at - now;
        if left > LEAD_MS {
            wait = wait.min(Duration::from_millis((left - LEAD_MS) as u64));
            continue;
        }
        let own = format!("{}@", fill.key());
        let last = told.iter().find_map(|line| line.strip_prefix(&own)?.parse::<f64>().ok());
        let same = last.is_some_and(|last| (last - fill.full_at).abs() < SAME_FILL_MS);
        if left > 0.0 && !same {
            told.retain(|line| !line.starts_with(&own));
            told.push(format!("{own}{}", fill.full_at));
            soon.push(fill);
        }
    }
    (soon, told, wait.max(SHORTEST_WAIT))
}

// Tells that a game's stamina is almost full.
fn tell(app: &App, fill: &Fill) {
    let Some(words) = of_kuro(&fill.game) else {
        return;
    };
    let title = tv("app.toast.staminaSoon", &[("stamina", Arg::Text(t(words)))]);
    let left = fmt_hm((fill.full_at - crate::backend::now_ms() as f64) / 60_000.0);
    let game = game_profiles::display_name(game_profiles::profile(&fill.game)).to_string();
    let text = tv("app.toast.staminaLeft", &[("game", Arg::Text(game)), ("time", Arg::Text(left))]);
    platform::tell_of_game(app, "stamina", &fill.game, title, text);
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use super::*;

    const MINUTE: f64 = 60_000.0;

    fn fill(game: &str, minutes: f64) -> Fill {
        Fill { game: game.into(), player: "1".into(), full_at: minutes * MINUTE }
    }

    #[test]
    fn a_fill_is_told_once_an_hour_before() {
        let games = |soon: &[Fill]| soon.iter().map(|fill| fill.game.clone()).collect::<Vec<_>>();
        let (soon, told, wait) = due(vec![fill("wuwa", 59.0), fill("pgr", 70.0)], Vec::new(), 0.0);
        assert_eq!((games(&soon), wait), (vec!["wuwa".to_string()], Duration::from_secs(600)));
        let (soon, told, _) = due(vec![fill("wuwa", 59.5), fill("pgr", 59.0)], told, MINUTE);
        assert_eq!(games(&soon), ["pgr"], "a fill that moved a little is the same one");
        let (soon, told, wait) = due(vec![fill("wuwa", 219.0)], told, 2.0 * MINUTE);
        assert!(soon.is_empty() && wait == LONGEST_WAIT, "spending stamina puts it off");
        let (soon, _, _) = due(vec![fill("wuwa", 219.0)], told, 160.0 * MINUTE);
        assert_eq!(games(&soon), ["wuwa"], "and it is told again before the new time");
    }

    #[test]
    fn a_fill_that_is_over_is_not_told() {
        let (soon, told, wait) = due(vec![fill("wuwa", 5.0)], Vec::new(), 6.0 * MINUTE);
        assert!(soon.is_empty() && told.is_empty() && wait == LONGEST_WAIT);
        assert_eq!(due(vec![fill("pgr", 60.01)], Vec::new(), 0.0).2, SHORTEST_WAIT);
    }

    #[test]
    fn every_game_with_stamina_has_words_for_it() {
        for (game, words) in KURO_GAMES {
            assert!(game_profiles::known_profile(game).is_some() && crate::views::text::has(words), "{game}");
        }
        assert!(of_kuro("genshin").is_none());
    }
}
