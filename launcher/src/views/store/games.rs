// ------------ Game Stores ------------
// What each game is doing: installed, running or waiting, the live download queue and finished jobs, the shader
// jobs and overview, and the playtime totals and sessions.

use super::*;

// ------------ Games Store ------------
// Which games are installed, running, launching, waiting on an install, or have an update available, and what the
// FPS unlock is doing in each running game.

// ------------ The Store ------------
// Launching ends once a game runs; a game no longer installed drops its update state. A read of the running games
// answers for the moment it was asked, so a start or stop heard since then wins over it.

#[derive(Default)]
pub struct GamesStore {
    pub running: Vec<GameId>,
    pub launching: Vec<GameId>,
    pub launching_via_steam: Vec<GameId>,
    pub installed: Vec<GameId>,
    pub pending_installs: HashMap<GameId, PendingInstall>,
    pub quality_switches: HashMap<GameId, ResourceQuality>,
    pub unfinished: Vec<GameId>,
    pub updates: Vec<GameId>,
    pub update_versions: HashMap<GameId, GameUpdateVersions>,
    pub fps_unlock: HashMap<GameId, FpsUnlockStatus>,
    running_epoch: u64,
}

impl GamesStore {
    // Sets the running games, ending launching for any now running, and tells whether anything changed.
    pub fn set_running(&mut self, ids: Vec<GameId>) -> bool {
        let changed = self.running != ids
            || self.launching.iter().any(|id| ids.contains(id))
            || self.launching_via_steam.iter().any(|id| ids.contains(id));
        self.launching.retain(|id| !ids.contains(id));
        self.launching_via_steam.retain(|id| !ids.contains(id));
        self.running = ids;
        changed
    }

    // Marks a game as launching or not, and whether through Steam, and tells whether that changed.
    pub fn set_launching(&mut self, id: GameId, launching: bool, via_steam: bool) -> bool {
        let before = (self.launching.clone(), self.launching_via_steam.clone());
        if launching {
            if !self.launching.contains(&id) {
                self.launching.push(id);
            }
        } else {
            self.launching.retain(|known| *known != id);
        }
        if launching && via_steam {
            if !self.launching_via_steam.contains(&id) {
                self.launching_via_steam.push(id);
            }
        } else {
            self.launching_via_steam.retain(|known| *known != id);
        }
        before != (self.launching.clone(), self.launching_via_steam.clone())
    }

    // Sets the installed games, dropping the update state of games no longer installed.
    pub fn set_installed(&mut self, ids: Vec<GameId>) -> bool {
        let changed = self.installed != ids
            || self.updates.iter().any(|id| !ids.contains(id))
            || self.update_versions.keys().any(|id| !ids.contains(id));
        self.updates.retain(|id| ids.contains(id));
        self.update_versions.retain(|id, _| ids.contains(id));
        self.installed = ids;
        changed
    }

    // Sets whether a game has an update, keeping known versions until the update goes away.
    pub fn set_update(&mut self, id: GameId, available: bool, versions: Option<GameUpdateVersions>) -> bool {
        let before = (self.updates.clone(), self.update_versions.get(&id).cloned());
        match versions {
            Some(versions) => {
                self.update_versions.insert(id, versions);
            }
            None if !available => {
                self.update_versions.remove(&id);
            }
            None => {}
        }
        if available {
            if !self.updates.contains(&id) {
                self.updates.push(id);
            }
        } else {
            self.updates.retain(|known| *known != id);
        }
        before != (self.updates.clone(), self.update_versions.get(&id).cloned())
    }

    // Takes the listed games' installs, unfinished installs and updates, and quality switches, telling if any changed.
    pub fn apply_listed(&mut self, games: &[GameInfo]) -> bool {
        let installed: Vec<GameId> = games.iter().filter(|g| g.installed).map(|g| g.id).collect();
        let pending: HashMap<GameId, PendingInstall> =
            games.iter().filter_map(|g| Some((g.id, g.pending_install.clone()?))).collect();
        let switches: HashMap<GameId, ResourceQuality> =
            games.iter().filter(|g| g.installed).filter_map(|g| Some((g.id, g.quality_switch?))).collect();
        let unfinished: Vec<GameId> = games.iter().filter(|g| g.installed && g.unfinished).map(|g| g.id).collect();
        let mut changed = self.set_installed(installed);
        changed |= self.pending_installs != pending || self.quality_switches != switches;
        changed |= self.unfinished != unfinished;
        self.pending_installs = pending;
        self.quality_switches = switches;
        self.unfinished = unfinished;
        changed
    }

    // Adds a game to the running ones and moves the epoch on so older running reads lose.
    pub fn started(&mut self, id: GameId) -> bool {
        self.running_epoch += 1;
        let mut running = self.running.clone();
        if !running.contains(&id) {
            running.push(id);
        }
        self.set_running(running)
    }

    // Takes one game or every game off the running list and drops its FPS unlock state.
    pub fn stopped(&mut self, id: Option<GameId>) -> bool {
        self.running_epoch += 1;
        let running = match id {
            Some(id) => self.running.iter().copied().filter(|known| *known != id).collect(),
            None => Vec::new(),
        };
        let fps = id.is_some_and(|id| self.fps_unlock.remove(&id).is_some());
        self.set_running(running) | fps
    }

    // Takes a game off both the running and launching lists after its launch failed.
    pub fn launch_failed(&mut self, id: GameId) -> bool {
        self.running_epoch += 1;
        let running = self.running.iter().copied().filter(|known| *known != id).collect();
        self.set_running(running) | self.set_launching(id, false, false)
    }

    // Returns the running epoch to pass along with a read of the running games.
    pub fn seed_epoch(&self) -> u64 {
        self.running_epoch
    }

    // Takes a read of the running games only if no start or stop was heard since it was asked.
    pub fn seeded(&mut self, epoch: u64, ids: Vec<GameId>) -> bool {
        epoch == self.running_epoch && self.set_running(ids)
    }

    // Keeps a running game's FPS unlock status, ignoring an unknown game.
    pub fn set_fps_unlock(&mut self, status: FpsUnlockStatus) -> bool {
        let Ok(id) = status.game_id.parse::<GameId>() else {
            return false;
        };
        let changed = self.fps_unlock.get(&id) != Some(&status);
        self.fps_unlock.insert(id, status);
        changed
    }
}

// ------------ Changes ------------
// The writes the events and the launch button make, each marking the games bit (and the FPS bit) when it changed.

// Marks the games as changed when something changed.
fn mark_games(stores: &mut Stores, changed: bool) {
    if changed {
        stores.changed.insert(Changed::GAMES);
    }
}

// Records that a game started and marks the games changed.
pub fn game_started(stores: &mut Stores, id: GameId) {
    let changed = stores.games.started(id);
    mark_games(stores, changed);
}

// Records that a game or every game stopped, marking the FPS unlock changed when it had one.
pub fn game_stopped(stores: &mut Stores, id: Option<GameId>) {
    let had_fps = id.is_some_and(|id| stores.games.fps_unlock.contains_key(&id));
    let changed = stores.games.stopped(id);
    mark_games(stores, changed);
    if had_fps {
        stores.changed.insert(Changed::FPS);
    }
}

// Records that a game's launch failed and marks the games changed.
pub fn launch_failed(stores: &mut Stores, id: GameId) {
    let changed = stores.games.launch_failed(id);
    mark_games(stores, changed);
}

// Marks a game as launching or not and marks the games changed.
pub fn set_launching(stores: &mut Stores, id: GameId, launching: bool, via_steam: bool) {
    let changed = stores.games.set_launching(id, launching, via_steam);
    mark_games(stores, changed);
}

// Sets whether a game has an update and marks the games changed.
pub fn set_update(stores: &mut Stores, id: GameId, available: bool, versions: Option<GameUpdateVersions>) {
    let changed = stores.games.set_update(id, available, versions);
    mark_games(stores, changed);
}

// Takes the listed games from the backend and marks the games changed.
pub fn apply_listed(stores: &mut Stores, games: &[GameInfo]) {
    let changed = stores.games.apply_listed(games);
    mark_games(stores, changed);
}

// Takes a read of the running games unless a newer start or stop already won.
pub fn seed_running(stores: &mut Stores, epoch: u64, ids: Vec<GameId>) {
    let changed = stores.games.seeded(epoch, ids);
    mark_games(stores, changed);
}

// Keeps a game's FPS unlock status and marks it changed.
pub fn fps_unlock_status(stores: &mut Stores, status: FpsUnlockStatus) {
    if stores.games.set_fps_unlock(status) {
        stores.changed.insert(Changed::FPS);
    }
}

// ------------ Queue Store ------------
// The live download queue as last sent by the backend, minus updates that changed nothing, and the watches that tell
// whether a job a call asked for has reached the queue.

pub type OnQueued = Box<dyn FnOnce(&mut Cx<'_>, &mut Screens)>;

// Tells whether two queue jobs match in every field a screen shows.
pub fn job_equals(a: &QueueJob, b: &QueueJob) -> bool {
    a.id == b.id
        && a.game_id == b.game_id
        && a.kind == b.kind
        && a.base_kind == b.base_kind
        && a.phase == b.phase
        && a.total == b.total
        && a.downloaded == b.downloaded
        && a.percent == b.percent
        && a.speed == b.speed
        && a.network_speed == b.network_speed
        && a.disk_speed == b.disk_speed
        && a.eta_secs == b.eta_secs
        && a.paused == b.paused
        && a.parked == b.parked
        && a.waiting_network == b.waiting_network
        && a.network_parked == b.network_parked
        && a.held_for_game == b.held_for_game
        && a.checking == b.checking
        && a.message == b.message
        && a.warning == b.warning
        && a.error == b.error
        && a.error_code == b.error_code
        && a.freed_bytes == b.freed_bytes
        && a.freed_files == b.freed_files
}

// Tells whether two job lists hold equal jobs in the same order.
fn jobs_equal(a: &[QueueJob], b: &[QueueJob]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(a, b)| job_equals(a, b))
}

// Tells whether the queue holds an unfinished job of the game and one of the given kinds.
fn ours(jobs: &[QueueJob], game_id: &str, kinds: &[&str]) -> bool {
    jobs.iter().any(|job| {
        job.game_id == game_id
            && kinds.contains(&job.base_kind_or_kind())
            && !ENDED_PHASES.contains(&job.phase.as_str())
    })
}

// ------------ Watches ------------
// Set before a call that queues a job, taken (handing back its callback) when a job of that game and kind first shows
// up unfinished. A job already queued when the watch began is not the call's own, so no watch is kept for it.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WatchId(u64);

struct Watch {
    id: u64,
    game_id: String,
    kinds: &'static [&'static str],
    taken: bool,
    on_queued: Option<OnQueued>,
}

pub struct JobsSet {
    pub changed: bool,
    pub queued: Vec<OnQueued>,
}

#[derive(Default)]
pub struct QueueStore {
    pub jobs: Vec<QueueJob>,
    pub hydrated: bool,
    watches: Vec<Watch>,
    made: u64,
}

impl QueueStore {
    // Stores a new job list unless it changed nothing, and hands back the callbacks of watches it took.
    pub fn set_jobs(&mut self, jobs: &[QueueJob]) -> JobsSet {
        if self.hydrated && jobs_equal(&self.jobs, jobs) {
            return JobsSet { changed: false, queued: Vec::new() };
        }
        self.jobs = jobs.to_vec();
        self.hydrated = true;
        let mut queued = Vec::new();
        for watch in &mut self.watches {
            if watch.taken || !ours(&self.jobs, &watch.game_id, watch.kinds) {
                continue;
            }
            watch.taken = true;
            queued.extend(watch.on_queued.take());
        }
        JobsSet { changed: true, queued }
    }

    // Starts watching for the game's next job of the given kinds, skipped when one is already queued.
    pub fn watch(&mut self, game_id: &str, kinds: &'static [&'static str], on_queued: Option<OnQueued>) -> WatchId {
        self.made += 1;
        let id = WatchId(self.made);
        if !ours(&self.jobs, game_id, kinds) {
            self.watches.push(Watch { id: id.0, game_id: game_id.to_string(), kinds, taken: false, on_queued });
        }
        id
    }

    // Tells whether the watched job has reached the queue.
    pub fn taken(&self, watch: WatchId) -> bool {
        self.watches.iter().any(|kept| kept.id == watch.0 && kept.taken)
    }

    // Stops a watch and tells whether its job had reached the queue.
    pub fn stop(&mut self, watch: WatchId) -> bool {
        let taken = self.taken(watch);
        self.watches.retain(|kept| kept.id != watch.0);
        taken
    }
}
