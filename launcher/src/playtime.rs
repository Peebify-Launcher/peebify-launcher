// ------------ Playtime Reports ------------
// Owned values passed straight from the tracker to the UI thread.

use std::collections::HashMap;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct PillStats {
    pub all_time_minutes: f64,
    pub sessions: f64,
    pub last_played: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct GameStat {
    pub id: String,
    pub minutes: f64,
    pub sessions: f64,
    pub longest_session_minutes: f64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SessionEntry {
    pub game_id: String,
    pub start: f64,
    pub minutes: f64,
    pub local: bool,
    pub end: Option<f64>,
    pub live: bool,
}

pub type DailyMap = HashMap<String, HashMap<String, f64>>;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct PlaytimeDashboard {
    pub games: Vec<GameStat>,
    pub daily: DailyMap,
    pub recent_sessions: Vec<SessionEntry>,
    pub sessions_truncated: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct PlaytimeData {
    pub pill: HashMap<String, PillStats>,
    pub dashboard: PlaytimeDashboard,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct OlderSessions {
    pub sessions: Vec<SessionEntry>,
    pub has_more: bool,
}
