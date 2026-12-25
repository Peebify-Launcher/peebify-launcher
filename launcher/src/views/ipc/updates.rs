// ------------ Launcher Update Bridge ------------
// The launcher's own update as the backend reports it: the update (or rollback) it has downloaded and checked, its
// release page, checking again, installing it now or on its own, and the events that announce or withdraw it.

use super::*;

use crate::backend::system::updater::{self, InstallStart};

// ------------ Update ------------
// What the backend has ready, and the answer to installing it: a failure without its own error uses the fallback
// text.

pub(crate) use crate::backend::system::updater::{UpdateOffer as UpdateInfo, UpdatePhase, UpdateSnapshot};

// Asks the backend to install the ready update and restart, logging a failure.
fn updater_call(
    cx: &mut Cx<'_>,
    label: &'static str,
    auto: bool,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Asked<InstallStart>) + 'static,
) {
    let task = move |app: App| async move { updater::restart_and_install_update(&app, auto).await };
    ask(cx, "restart-and-install-update", task, move |cx, screens, result| {
        if let Err(error) = &result {
            log::warn!("[action] {label} failed: {error}");
        }
        then(cx, screens, result);
    });
}

// Installs the ready launcher update and restarts, handing back the error if it could not.
pub fn updater_install_and_restart(
    cx: &mut Cx<'_>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Result<(), String>) + 'static,
) {
    updater_call(cx, "Update restart", false, move |cx, screens, result| {
        then(cx, screens, result.map(|_| ()).map_err(|error| failure_text(error, "ipc.restartFailed")));
    });
}

#[derive(Clone, Debug, PartialEq)]
pub enum AutoInstall {
    Started,
    Deferred { exhausted: bool },
    Failed(Option<String>),
}

// Reads an automatic install's answer as started, put off for now, or failed.
fn auto_install_result(result: Asked<InstallStart>) -> AutoInstall {
    match result {
        Ok(InstallStart::Started) => AutoInstall::Started,
        Ok(InstallStart::Deferred { exhausted }) => AutoInstall::Deferred { exhausted },
        Err(error) => AutoInstall::Failed(Some(error).filter(|error| !error.is_empty())),
    }
}

// Installs the ready update on its own, which the backend may put off until later.
pub fn updater_auto_install(cx: &mut Cx<'_>, then: impl FnOnce(&mut Cx<'_>, &mut Screens, AutoInstall) + 'static) {
    updater_call(cx, "Automatic update install", true, move |cx, screens, result| {
        then(cx, screens, auto_install_result(result));
    });
}

// Reads whether a launcher update is ready or failed, handing none when the read fails.
pub fn get_launcher_update_state(
    cx: &mut Cx<'_>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<UpdateSnapshot>) + 'static,
) {
    let work = |app: &App| Ok(updater::launcher_update_state(app));
    ask_blocking(cx, "get-launcher-update-state", work, move |cx, screens, state| then(cx, screens, quietly(state)));
}

// Takes what is new in this version once after an update, handing nothing when there is no note.
pub fn take_whats_new(
    cx: &mut Cx<'_>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<(String, String)>) + 'static,
) {
    let work = |app: &App| Ok(updater::take_whats_new(app));
    ask_blocking(cx, "take-whats-new", work, move |cx, screens, note| {
        then(cx, screens, quietly(note).flatten().map(|note| (note.version, note.notes)));
    });
}

// Asks the backend to check for a launcher update now and hands back the error if the check failed.
pub fn check_launcher_update(
    cx: &mut Cx<'_>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Result<(), String>) + 'static,
) {
    let task = |app: App| async move { updater::check_launcher_update(&app).await };
    act(cx, "check-launcher-update", Some("actions.failed.updateCheck"), task, move |cx, screens, result| {
        then(cx, screens, result.map_err(|error| failure_text(error, "ipc.updateCheckFailed")));
    });
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_install_answer_reads_as_started_put_off_or_failed_with_its_own_error() {
        assert_eq!(auto_install_result(Ok(InstallStart::Started)), AutoInstall::Started);
        let exhausted = auto_install_result(Ok(InstallStart::Deferred { exhausted: true }));
        assert_eq!(exhausted, AutoInstall::Deferred { exhausted: true });
        assert_eq!(auto_install_result(Err("No.".to_string())), AutoInstall::Failed(Some("No.".to_string())));
        assert_eq!(auto_install_result(Err(String::new())), AutoInstall::Failed(None));
        assert_eq!(failure_text(String::new(), "ipc.restartFailed"), t("ipc.restartFailed"));
        assert_eq!(failure_text("Busy.".to_string(), "ipc.restartFailed"), "Busy.");
    }
}
