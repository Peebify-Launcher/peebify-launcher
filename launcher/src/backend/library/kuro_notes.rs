// ------------ Kuro Notes ------------
// Stamina and daily progress in Kuro's games, from the service Kuro's own launcher asks. The sign-in a game saved on
// this PC is read each time, goes to Kuro and nowhere else, and is never kept or logged.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{json, Value};

use crate::backend::system::{host, http};

const TIMEOUT: Duration = Duration::from_secs(10);
const TRIES: u32 = 5;
const TRY_AGAIN: Duration = Duration::from_secs(1);
const MAX_FILE: u64 = 256 * 1024;
const MAX_REPLY: u64 = 2 * 1024 * 1024;
const NO_PLAYER: &str = "This account has no character in the game yet.";
const UNREADABLE: &str = "Kuro Games' answer could not be read.";
const SAVING: &str = "The game is saving its sign-in. Try again in a moment.";
// The games write each character of the sign-in code combined with this number.
const CODE_KEY: u8 = 5;

struct Service {
    game: &'static str,
    folder: &'static str,
    host: &'static str,
}

const SERVICES: [Service; 2] = [
    Service { game: "wuwa", folder: "KR_G153", host: "https://pc-launcher-sdk-api.kurogame.net" },
    Service { game: "pgr", folder: "KR_G143", host: "https://pc-launcher-sdk-haru-api.kurogames.net" },
];

// ------------ What It Tells ------------

#[derive(Clone, Debug, Default, PartialEq)]
pub enum KuroView {
    #[default]
    Nothing,
    Offer,
    SignedOut,
    Shown(KuroNote),
}

// One character's note, with the servers the account has a character on, the shown one among them.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct KuroNote {
    pub player: String,
    pub server: String,
    pub servers: Vec<String>,
    pub stamina: (u32, u32),
    pub full_at: Option<f64>,
    pub facts: Vec<KuroFact>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct KuroFact {
    pub what: &'static str,
    pub have: u32,
    pub most: u32,
}

#[derive(Debug, PartialEq)]
struct Player {
    server: String,
    id: String,
    name: String,
    level: u32,
}

#[derive(Debug, PartialEq)]
enum Refusal {
    SignedOut,
    Down(String),
}

// ------------ The Saved Sign-in ------------
// A game keeps two files in a folder for each of its releases, and each release has its own sign-in.

pub(crate) const SIGN_IN: [&str; 2] = ["KRSDKUserLauncherCache.json", "KRSDKUserCache.json"];

// Returns the folder a Kuro game keeps its sign-ins under, or nothing for other games.
pub(crate) fn sign_in_root(game: &str) -> Option<PathBuf> {
    let service = SERVICES.iter().find(|service| service.game == game)?;
    Some(host::roaming_app_data()?.join(service.folder))
}

// Returns the folders that hold a sign-in, the one used last at the end.
pub(crate) fn sign_in_folders(root: &Path) -> Vec<PathBuf> {
    let folders = std::fs::read_dir(root).into_iter().flatten().flatten().map(|entry| entry.path());
    let used = |path: PathBuf| Some((std::fs::metadata(path.join(SIGN_IN[0])).ok()?.modified().ok()?, path));
    let mut folders: Vec<_> = folders.filter_map(used).collect();
    folders.sort();
    folders.into_iter().map(|(_, path)| path).collect()
}

// Reads one of a sign-in's files, unless it is far larger than any should be.
fn sign_in_file(path: &Path) -> Option<Value> {
    let small = std::fs::metadata(path).is_ok_and(|file| file.len() <= MAX_FILE);
    serde_json::from_slice(&small.then(|| std::fs::read(path).ok())??).ok()
}

// Returns the id of the account that signed in to a game last, or nothing when it is signed out.
pub(crate) fn last_account(root: &Path) -> Option<String> {
    let cache = sign_in_file(&sign_in_folders(root).pop()?.join(SIGN_IN[1]))?;
    let id = &cache["last_login_cuid"];
    id.as_str().map(str::to_string).or_else(|| id.as_u64().map(|id| id.to_string())).filter(|id| !id.is_empty())
}

// Reads the account that signed in to a release last and its code, or fails while the game is writing them.
fn saved_account(folder: &Path) -> Result<Option<(Value, String)>, String> {
    let accounts = sign_in_file(&folder.join(SIGN_IN[0])).ok_or(SAVING)?;
    let last = sign_in_file(&folder.join(SIGN_IN[1])).map(|cache| cache["last_login_cuid"].clone());
    let of_last = |account: &&Value| Some(&account["cuid"]) == last.as_ref();
    let account = accounts.as_array().and_then(|all| all.iter().find(of_last).or(all.first()));
    let hidden = account.and_then(|account| Some((account["cuid"].clone(), account["oauthCode"].as_str()?)));
    let open = hidden.map(|(id, code)| (id, code.bytes().map(|b| char::from(b ^ CODE_KEY)).collect::<String>()));
    Ok(open.filter(|(_, code)| uuid::Uuid::parse_str(code).is_ok()))
}

// Reads the codes of the account that signed in to a game last, one for each release, the one used last first.
fn saved_codes(root: &Path) -> Result<Vec<String>, String> {
    let mut folders = sign_in_folders(root).into_iter().rev();
    let newest = folders.next().map(|folder| saved_account(&folder)).transpose()?.flatten();
    let Some((player, code)) = newest else {
        return Ok(Vec::new());
    };
    let others = folders.filter_map(|folder| saved_account(&folder).ok()?);
    let same = others.filter(|(of, _)| *of == player).map(|(_, code)| code);
    Ok(std::iter::once(code).chain(same).collect())
}

// ------------ Asking Kuro ------------

// Asks one thing of a game's service, again while it is still checking the account or fetching the answer.
async fn ask(service: &Service, path: &str, body: &Value) -> Result<Value, Refusal> {
    let url = format!("{}{path}?_t={}", service.host, crate::backend::now_ms() / 1000);
    let down = |why: String| Refusal::Down(why);
    for left in (0..TRIES).rev() {
        let sent = http::client().post(&url).timeout(TIMEOUT).json(body).send().await;
        let response = sent.map_err(|e| down(http::describe(&e.without_url())))?;
        let text = http::read_text_capped(response, service.host, MAX_REPLY).await.map_err(down)?;
        match answer(&text) {
            Some(answer) => return answer,
            None if left > 0 => tokio::time::sleep(TRY_AGAIN).await,
            None => {}
        }
    }
    Err(down("Kuro Games didn't have the numbers ready. Try again in a moment.".to_string()))
}

// Reads a reply into its data or why Kuro refused, or nothing when it is worth asking again.
fn answer(text: &str) -> Option<Result<Value, Refusal>> {
    let Ok(mut reply) = serde_json::from_str::<Value>(text) else {
        return Some(Err(Refusal::Down(UNREADABLE.to_string())));
    };
    Some(match reply["code"].as_i64() {
        Some(0) => Ok(reply["data"].take()),
        // 1002 is a failed account check, which Kuro's own launcher only asks to try again.
        Some(1002 | 1005) => return None,
        Some(1001) => Err(Refusal::SignedOut),
        Some(1003 | 1004) => Err(Refusal::Down(NO_PLAYER.to_string())),
        Some(1006) => Err(Refusal::Down("Kuro Games' servers are down for maintenance.".to_string())),
        code => Err(Refusal::Down(format!("Kuro Games answered {}.", code.unwrap_or_default()))),
    })
}

// Tells what a game's card shows. Without a wanted server it only looks for a sign-in and asks Kuro nothing.
pub(crate) async fn look(game: &str, wanted: Option<&str>) -> Result<KuroView, String> {
    let Some(service) = SERVICES.iter().find(|service| service.game == game) else {
        return Ok(KuroView::Nothing);
    };
    let root = sign_in_root(game).ok_or("The Windows user's folder could not be found.")?;
    let codes = host::spawn_blocking(move || saved_codes(&root)).await.map_err(|e| e.to_string())??;
    let Some(wanted) = wanted.filter(|_| !codes.is_empty()) else {
        return Ok(if codes.is_empty() { KuroView::Nothing } else { KuroView::Offer });
    };
    let mut down = None;
    for code in &codes {
        match note(service, code, wanted).await {
            Ok(note) => return Ok(KuroView::Shown(note)),
            Err(Refusal::SignedOut) => log::info!("[kuro-notes] Kuro refused one of {game}'s saved sign-ins"),
            Err(Refusal::Down(why)) => down = Some(why),
        }
    }
    down.map_or(Ok(KuroView::SignedOut), Err)
}

// Reads the note of the account's character on the wanted server, else of its highest one.
async fn note(service: &Service, code: &str, wanted: &str) -> Result<KuroNote, Refusal> {
    let players = players(&ask(service, "/game/queryPlayerInfo", &json!({ "oauthCode": code })).await?);
    let wanted = players.iter().find(|player| player.server == wanted);
    let highest = || players.iter().max_by_key(|player| player.level);
    let player = wanted.or_else(highest).ok_or_else(|| Refusal::Down(NO_PLAYER.to_string()))?;
    let body = json!({ "oauthCode": code, "playerId": player.id, "region": player.server });
    let data = ask(service, "/game/queryRole", &body).await?;
    let role = data[&player.server].as_str().and_then(|text| serde_json::from_str::<Value>(text).ok());
    let numbers = role.and_then(|role| numbers(&role));
    let (stamina, full_at, facts) = numbers.ok_or_else(|| Refusal::Down(UNREADABLE.to_string()))?;
    let servers = players.iter().map(|player| player.server.clone()).collect();
    Ok(KuroNote { player: player.name.clone(), server: player.server.clone(), servers, stamina, full_at, facts })
}

// ------------ Reading The Answers ------------
// Each server's part comes as JSON inside a text. The two games name everything differently.

// Reads the account's characters, one for each server it plays on.
fn players(data: &Value) -> Vec<Player> {
    let one = |(server, text): (&String, &Value)| {
        let role: Value = serde_json::from_str(text.as_str()?).ok()?;
        let either = |names: [&str; 2]| names.into_iter().map(|name| &role[name]).find(|value| !value.is_null());
        let id = either(["roleId", "playerId"])?;
        Some(Player {
            server: server.clone(),
            id: id.as_str().map_or_else(|| id.to_string(), str::to_string),
            name: either(["roleName", "playerName"]).and_then(Value::as_str).unwrap_or_default().to_string(),
            level: either(["level", "playerLevel"]).and_then(number).unwrap_or_default(),
        })
    };
    data.as_object().into_iter().flatten().filter_map(one).collect()
}

// Reads a count written as a number or as text.
fn number(value: &Value) -> Option<u32> {
    let whole = value.as_u64().or_else(|| value.as_str()?.parse().ok())?;
    u32::try_from(whole).ok()
}

type Numbers = ((u32, u32), Option<f64>, Vec<KuroFact>);

// Reads a character's stamina, when it is full in Unix milliseconds, and what else it has open today and this week.
fn numbers(role: &Value) -> Option<Numbers> {
    let fact = |from: &Value, what, have: &str, most: &str, open: bool| {
        let (have, most) = (number(&from[have])?, number(&from[most])?);
        (open && most > 0).then_some(KuroFact { what, have, most })
    };
    let base = &role["Base"];
    if base.is_object() {
        let week = &role["BattlePass"];
        let facts = [
            fact(base, "activity", "Liveness", "LivenessMaxCount", base["LivenessUnlock"] == true),
            fact(base, "crystals", "StoreEnergy", "MaxStoreEnergy", true),
            fact(week, "podcast", "WeekExp", "WeekMaxExp", week["IsUnlock"] == true && week["IsOpen"] == true),
        ];
        let full_at = base["EnergyRecoverTime"].as_f64().filter(|at| *at > 0.0);
        let stamina = (number(&base["Energy"])?, number(&base["MaxEnergy"])?);
        return Some((stamina, full_at, facts.into_iter().flatten().collect()));
    }
    // A mode whose status is 1 is closed.
    let open = |unlocked: &str, status: &str| role[unlocked] == true && role[status] != 1;
    let cage = open("bossSingleUnlocked", "bossSingleStatus") && role["bossSingleLevelTypeSelected"] != false;
    let zone = open("arenaUnlocked", "arenaStatus");
    let facts = [
        fact(role, "activity", "activeness", "activenessTotal", role["activenessUnlocked"] == true),
        fact(role, "cage", "bossSingleRewardCount", "bossSingleRewardCountTotal", cage),
        fact(role, "zone", "arenaRewardCount", "arenaRewardCountTotal", zone),
    ];
    let full_at = role["actionPointFullTime"].as_f64().filter(|at| *at > 0.0).map(|at| at * 1000.0);
    let stamina = (number(&role["actionPoint"])?, number(&role["actionPointTotal"])?);
    Some((stamina, full_at, facts.into_iter().flatten().collect()))
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use super::*;

    const CODE: &str = "0a1b2c3d-0000-4000-8000-00000000abcd";

    fn hidden(code: &str) -> String {
        code.bytes().map(|b| char::from(b ^ CODE_KEY)).collect()
    }

    #[test]
    fn the_codes_are_the_last_signed_in_accounts_with_the_newest_folder_first() {
        let folder = std::env::temp_dir().join(format!("kuro-notes-{}", uuid::Uuid::new_v4()));
        assert_eq!(saved_codes(&folder), Ok(Vec::new()));
        std::fs::create_dir(&folder).unwrap();
        let other = "11111111-0000-4000-8000-00000000abcd";
        let write = |name: &str, last: &str, age: u64| {
            let place = folder.join(name);
            std::fs::create_dir(&place).unwrap();
            let accounts = json!([
                { "cuid": "1", "oauthCode": hidden(other) }, { "cuid": "2", "oauthCode": hidden(CODE) },
            ]);
            let path = place.join("KRSDKUserLauncherCache.json");
            std::fs::write(&path, accounts.to_string()).unwrap();
            let at = std::time::SystemTime::now() - Duration::from_secs(age);
            std::fs::File::options().write(true).open(&path).unwrap().set_modified(at).unwrap();
            let cache = json!({ "last_login_cuid": last }).to_string();
            std::fs::write(place.join("KRSDKUserCache.json"), cache).unwrap();
        };
        write("A1", "1", 0);
        write("A2", "2", 60);
        assert_eq!(saved_codes(&folder), Ok(vec![other.to_string()]), "another account's code is never tried");
        write("A3", "1", 120);
        assert_eq!(saved_codes(&folder), Ok(vec![other.to_string(); 2]), "each release has its own code");
        std::fs::write(folder.join("A3/KRSDKUserLauncherCache.json"), "[{").unwrap();
        assert_eq!(saved_codes(&folder), Err(SAVING.to_string()), "a file half written is not a sign-out");
        for gone in ["A1", "A3"] {
            std::fs::remove_dir_all(folder.join(gone)).unwrap();
        }
        assert_eq!(saved_codes(&folder), Ok(vec![CODE.to_string()]));
        let file = folder.join("A2/KRSDKUserLauncherCache.json");
        std::fs::write(&file, json!([{ "cuid": "2", "oauthCode": "https://example.com" }]).to_string()).unwrap();
        assert_eq!(saved_codes(&folder), Ok(Vec::new()), "only a code is ever sent");
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn a_reply_is_data_a_refusal_or_not_ready_yet() {
        assert_eq!(answer(r#"{"code":0,"data":{"Asia":"x"}}"#), Some(Ok(json!({ "Asia": "x" }))));
        assert_eq!(answer(r#"{"code":1005,"message":"retrying","data":null}"#), None);
        assert_eq!(answer(r#"{"code":1002}"#), None, "a failed account check is not a sign-out");
        assert_eq!(answer(r#"{"code":1001}"#), Some(Err(Refusal::SignedOut)));
        assert_eq!(answer(r#"{"code":1003}"#), Some(Err(Refusal::Down(NO_PLAYER.to_string()))));
        assert!(matches!(answer(r#"{"code":7}"#), Some(Err(Refusal::Down(_)))));
        assert!(matches!(answer("<html>"), Some(Err(Refusal::Down(_)))));
    }

    #[test]
    fn both_games_characters_are_read() {
        let waves = json!({ "roleId": "600000001", "roleName": "Rover", "level": 80 }).to_string();
        let raven = json!({ "playerId": 12345678, "playerName": "Lucia", "playerLevel": 120 }).to_string();
        let read = players(&json!({ "Asia": raven, "Europe": waves, "SEA": "broken" }));
        let player = |server: &str, id: &str, name: &str, level| Player {
            server: server.into(),
            id: id.into(),
            name: name.into(),
            level,
        };
        assert_eq!(read, [player("Asia", "12345678", "Lucia", 120), player("Europe", "600000001", "Rover", 80)]);
        assert!(players(&Value::Null).is_empty());
    }

    #[test]
    fn waveplates_come_with_what_is_unlocked() {
        let role = json!({
            "Base": { "Energy": 37, "MaxEnergy": 240, "EnergyRecoverTime": 1798204435692_u64, "StoreEnergy": 480,
                "MaxStoreEnergy": 480, "Liveness": 100, "LivenessMaxCount": 100, "LivenessUnlock": true },
            "BattlePass": { "WeekExp": 0, "WeekMaxExp": 12000, "IsUnlock": true, "IsOpen": false },
        });
        let (stamina, full_at, facts) = numbers(&role).unwrap();
        assert_eq!((stamina, full_at), ((37, 240), Some(1_798_204_435_692.0)));
        let fact = |what, have, most| KuroFact { what, have, most };
        assert_eq!(facts, [fact("activity", 100, 100), fact("crystals", 480, 480)]);
        assert_eq!(numbers(&json!({ "Base": {} })), None);
    }

    #[test]
    fn serum_leaves_out_closed_and_unchosen_modes() {
        let mut role = json!({ "actionPoint": 90, "actionPointTotal": 240, "actionPointFullTime": 1_798_204_435,
            "activeness": 40, "activenessTotal": 100, "activenessUnlocked": true, "bossSingleRewardCount": 2,
            "bossSingleRewardCountTotal": 6, "bossSingleUnlocked": true, "bossSingleStatus": 2,
            "bossSingleLevelTypeSelected": true, "arenaRewardCount": 0, "arenaRewardCountTotal": 3,
            "arenaUnlocked": true, "arenaStatus": 1 });
        let kinds = |role: &Value| numbers(role).unwrap().2.iter().map(|fact| fact.what).collect::<Vec<_>>();
        assert_eq!(numbers(&role).unwrap().1, Some(1_798_204_435_000.0));
        assert_eq!(kinds(&role), ["activity", "cage"]);
        role["bossSingleLevelTypeSelected"] = json!(false);
        assert_eq!(kinds(&role), ["activity"]);
        assert_eq!(numbers(&json!({})), None);
    }
}
