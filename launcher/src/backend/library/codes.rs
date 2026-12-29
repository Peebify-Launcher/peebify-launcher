// ------------ Redemption Codes ------------
// Every game's codes that work now, from peebify.net's public list while Peebify online content is on, and the alerts
// about new ones and ones that end soon. A code is used in the game or on its website, never from here.

use std::time::Duration;

use serde::Deserialize;
use serde_json::json;

use super::game_profiles;
use crate::backend::system::host::{self, App};
use crate::backend::system::{http, platform, remote_config, tray};
use crate::views::text::{tv, Arg};

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct GameCode {
    pub id: i64,
    pub game: String,
    pub code: String,
    pub rewards: String,
    pub expires_at: Option<f64>,
}

#[derive(Deserialize)]
struct Listed {
    codes: Vec<GameCode>,
}

// Reads every game's codes that work now, or none while Peebify online content is off.
pub(crate) async fn codes(app: &App) -> Result<Vec<GameCode>, String> {
    if !remote_config::peebify_content_on(app) {
        return Ok(Vec::new());
    }
    let url = format!("{}/api/codes", remote_config::api_origin().trim_end_matches('/'));
    let reply = http::client().get(&url).send().await.map_err(|e| http::describe(&e))?;
    if reply.status() != 200 {
        return Err(format!("The server answered {}.", reply.status().as_u16()));
    }
    let bytes = http::read_capped_to(reply, &url, http::MAX_FEED_RESPONSE).await?;
    let listed: Listed =
        serde_json::from_slice(&bytes).map_err(|_| "The server's answer could not be read.".to_string())?;
    Ok(listed.codes)
}

// ------------ Code Alerts ------------
// New codes, and ones that end soon, are each told once. The first look only notes what is there.

const FIRST_LOOK: Duration = Duration::from_secs(90);
const LOOK_AGAIN: Duration = Duration::from_secs(4 * 60 * 60);
const ENDS_SOON_MS: f64 = 24.0 * 60.0 * 60.0 * 1000.0;
const TOLD_KEY: &str = "codesTold";

#[derive(Debug, PartialEq)]
struct Alert {
    game: String,
    ending: bool,
    codes: Vec<GameCode>,
}

// Looks for codes now and then while the launcher runs and Peebify online content is on.
pub(crate) fn watch(app: &App) {
    let app = app.clone();
    host::spawn(async move {
        tokio::time::sleep(FIRST_LOOK).await;
        loop {
            if remote_config::peebify_content_on(&app) {
                match codes(&app).await {
                    Ok(codes) => tell(&app, &codes),
                    Err(e) => log::info!("[codes] the codes could not be read: {e}"),
                }
            }
            tokio::time::sleep(LOOK_AGAIN).await;
        }
    });
}

// Tells what is new about installed games' codes in the launcher, and in Windows while its window is hidden.
fn tell(app: &App, codes: &[GameCode]) {
    let told: Option<Vec<String>> = tray::get(TOLD_KEY).and_then(|told| serde_json::from_value(told).ok());
    let installed = |code: &GameCode| {
        let path = app.backend().config.get(&format!("games.{}.gamePath", code.game));
        path.as_str().is_some_and(|path| !path.is_empty())
    };
    let (alerts, told) = code_alerts(codes, told, crate::backend::now_ms() as f64, installed);
    tray::put(TOLD_KEY, json!(told));
    for alert in alerts {
        let name = game_profiles::display_name(game_profiles::profile(&alert.game)).to_string();
        let count = Arg::Number(alert.codes.len() as f64);
        let key = if alert.ending { "app.toast.codesEnding" } else { "app.toast.codesNew" };
        let title = tv(key, &[("game", Arg::Text(name)), ("count", count)]);
        let line = |code: &GameCode| match code.rewards.as_str() {
            "" => code.code.clone(),
            rewards => format!("{}: {rewards}", code.code),
        };
        let text = alert.codes.iter().map(line).collect::<Vec<_>>().join("\n");
        platform::tell_of_game(app, "codes", &alert.game, title, text);
    }
}

// Returns what to tell by game and what counts as told after it: every code, so later installs start quietly.
fn code_alerts(
    codes: &[GameCode],
    told: Option<Vec<String>>,
    now: f64,
    wanted: impl Fn(&GameCode) -> bool,
) -> (Vec<Alert>, Vec<String>) {
    let mut alerts: Vec<Alert> = Vec::new();
    let mut kept = Vec::new();
    let was = |mark: &String| told.as_ref().is_none_or(|told| told.contains(mark));
    for code in codes {
        let (new, last) = (code.id.to_string(), format!("{} ends", code.id));
        let ends_soon = code.expires_at.is_some_and(|at| at > now && at - now <= ENDS_SOON_MS);
        let fresh = !was(&new);
        let ending = !fresh && ends_soon && !was(&last);
        if (fresh || ending) && wanted(code) {
            match alerts.iter_mut().find(|alert| alert.game == code.game && alert.ending == ending) {
                Some(alert) => alert.codes.push(code.clone()),
                None => alerts.push(Alert { game: code.game.clone(), ending, codes: vec![code.clone()] }),
            }
        }
        kept.push(new);
        if ends_soon {
            kept.push(last);
        }
    }
    (alerts, kept)
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_public_list_is_read_and_missing_parts_stay_empty() {
        let answer = r#"{ "codes": [{ "id": 3, "game": "wuwa", "code": "ABC", "redeemed": false }], "more": 1 }"#;
        let listed: Listed = serde_json::from_str(answer).unwrap();
        assert_eq!(listed.codes, [GameCode { id: 3, game: "wuwa".into(), code: "ABC".into(), ..GameCode::default() }]);
    }

    fn code(id: i64, game: &str, expires_at: Option<f64>) -> GameCode {
        GameCode { id, game: game.into(), expires_at, ..GameCode::default() }
    }

    #[test]
    fn codes_are_told_once_when_new_and_once_before_they_end() {
        let codes = [code(1, "genshin", None), code(2, "genshin", Some(ENDS_SOON_MS * 3.0))];
        let (alerts, told) = code_alerts(&codes, None, 0.0, |_| true);
        assert!(alerts.is_empty(), "the first look tells nothing");
        let codes = [codes[0].clone(), codes[1].clone(), code(3, "genshin", None), code(4, "hsr", Some(10.0))];
        let (alerts, told) = code_alerts(&codes, Some(told), 0.0, |_| true);
        let shown = |alerts: &[Alert]| -> Vec<(String, bool, usize)> {
            alerts.iter().map(|alert| (alert.game.clone(), alert.ending, alert.codes.len())).collect()
        };
        assert_eq!(shown(&alerts), [("genshin".into(), false, 1), ("hsr".into(), false, 1)]);
        let later = ENDS_SOON_MS * 2.5;
        let (alerts, told) = code_alerts(&codes[..3], Some(told), later, |_| true);
        assert_eq!(shown(&alerts), [("genshin".into(), true, 1)]);
        let (alerts, told) = code_alerts(&codes[..3], Some(told), later, |_| true);
        assert!(alerts.is_empty() && !told.contains(&"4".to_string()), "a code that is gone is forgotten");
    }

    #[test]
    fn a_game_installed_later_starts_quietly() {
        let codes = [code(1, "wuwa", None), code(2, "nte", None)];
        let nte = |code: &GameCode| code.game == "nte";
        let (alerts, told) = code_alerts(&codes, Some(Vec::new()), 0.0, nte);
        assert_eq!(alerts.iter().map(|alert| alert.game.as_str()).collect::<Vec<_>>(), ["nte"]);
        assert!(code_alerts(&codes, Some(told), 0.0, |_| true).0.is_empty());
    }
}
