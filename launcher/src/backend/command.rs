// ------------ Launcher Commands ------------
// Keeps the inputs of a download together, as the views ask for one or a saved queue job restores it.

use serde_json::Value;

#[derive(Default, Debug, PartialEq)]
pub(crate) struct Download {
    pub game_id: String,
    pub version_type: String,
    pub install_path: Option<String>,
    pub confirmed_full: bool,
    pub start_paused: bool,
    pub stage_update: bool,
    pub defer_if_busy: bool,
}

impl Download {
    // Reads the optional fields saved with a queued job or supplied by an update check.
    pub(super) fn from_options(opts: &Value) -> Self {
        let string = |key: &str| opts.get(key).and_then(Value::as_str).map(str::to_owned);
        let on = |key: &str| opts.get(key) == Some(&Value::Bool(true));
        Self {
            game_id: string("gameId").unwrap_or_default(),
            version_type: string("versionType").unwrap_or_default(),
            install_path: string("installPath"),
            confirmed_full: on("confirmedFull"),
            start_paused: on("startPaused"),
            stage_update: on("stageUpdate"),
            defer_if_busy: on("deferIfBusy"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn restored_downloads_keep_their_flags() {
        let request = Download::from_options(&json!({
            "gameId":"game", "versionType":"predownload", "installPath":"D:/game",
            "confirmedFull":true, "startPaused":true, "stageUpdate":true, "deferIfBusy":true
        }));
        assert_eq!(request.game_id, "game");
        assert_eq!(request.version_type, "predownload");
        assert_eq!(request.install_path.as_deref(), Some("D:/game"));
        assert!(request.confirmed_full && request.start_paused && request.stage_update && request.defer_if_busy);
    }
}
