// ------------ Uninstall Window ------------
// Opens from Installed apps or uninstall.exe and runs from the temp copy setup makes of itself.
// Can also delete settings and games (Steam and protected folders are kept), ending on done, partial or Failed.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use peebify_ui::event::{Access, Role};
use peebify_ui::runs::Trim;
use peebify_ui::Rect;

use crate::install::{
    dir_size, game_dir_verdict, human_bytes, installed_game_dirs, perform_uninstall, respawn_for_uninstall,
    GameDirVerdict, InstallManifest, SecondStage, UninstallOptions,
};
use crate::msg::EngineEvent;
use crate::ui::{self, motion, Col, Kit, Sense};

pub enum Start {
    Choose,
    Remove(UninstallOptions),
}

pub struct Launch {
    pub install_dir: PathBuf,
    pub staged: bool,
    pub start: Start,
}

const TITLE: &str = "Uninstall Peebify Launcher";

// Returns the rail's version line, or a plain installed note when the manifest cannot be read.
fn identity_line(install_dir: &Path) -> String {
    match InstallManifest::load(install_dir) {
        Ok(manifest) => format!("Version {}", manifest.version),
        Err(_) => "Installed on this PC".to_string(),
    }
}

struct GameDir {
    path: PathBuf,
    verdict: GameDirVerdict,
}

impl GameDir {
    // Returns the game folder's own name, or its full path when it has none.
    fn name(&self) -> String {
        self.path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.path.display().to_string())
    }
}

// Measures each game folder on a background thread, filling its size slot and asking for a frame as it goes.
fn measure_games(dirs: Vec<PathBuf>, sizes: Arc<Mutex<Vec<Option<u64>>>>, waker: ui::Waker) {
    std::thread::spawn(move || {
        for (i, dir) in dirs.iter().enumerate() {
            let size = dir_size(dir);
            if let Ok(mut sizes) = sizes.lock() {
                sizes[i] = Some(size);
            }
            waker.wake();
        }
    });
}

// Opens the uninstall window, starting on the choices page or straight on removal when already chosen.
pub fn run(launch: Launch) -> Result<i32, String> {
    let identity = identity_line(&launch.install_dir);
    let games: Vec<GameDir> = match launch.start {
        Start::Choose => installed_game_dirs(&launch.install_dir)
            .into_iter()
            .map(|path| {
                let verdict = game_dir_verdict(&path);
                GameDir { path, verdict }
            })
            .collect(),
        Start::Remove(_) => Vec::new(),
    };
    ui::run_window(
        TITLE,
        ui::WINDOW,
        Box::new(move |thread| {
            let waker = ui::waker(thread);
            let sizes = Arc::new(Mutex::new(vec![None; games.len()]));
            measure_games(games.iter().map(|g| g.path.clone()).collect(), sizes.clone(), waker.clone());
            let mut app = UninstallApp {
                identity,
                install_dir: launch.install_dir,
                staged: launch.staged,
                games,
                sizes,
                remove_data: false,
                remove_games: false,
                screen: Screen::Choose,
                rx: None,
                pacer: ui::Pacer::new(""),
                warnings: Vec::new(),
                error: None,
                respawn_error: None,
                last_run: None,
                copied: ui::Copied::default(),
                code: crate::exit::OK,
                waker,
            };
            if let Start::Remove(opts) = launch.start {
                app.start_removal(opts);
            }
            Box::new(app)
        }),
    )
}

#[derive(Clone, Copy, PartialEq, Hash, Debug)]
enum Screen {
    Choose,
    Removing,
    Removed,
    Failed,
}

struct UninstallApp {
    identity: String,
    install_dir: PathBuf,
    staged: bool,
    games: Vec<GameDir>,
    sizes: Arc<Mutex<Vec<Option<u64>>>>,
    remove_data: bool,
    remove_games: bool,
    screen: Screen,
    rx: Option<std::sync::mpsc::Receiver<EngineEvent>>,
    pacer: ui::Pacer,
    warnings: Vec<String>,
    error: Option<String>,
    respawn_error: Option<String>,
    last_run: Option<UninstallOptions>,
    copied: ui::Copied,
    code: i32,
    waker: ui::Waker,
}

impl UninstallApp {
    // Tells whether any listed game folder may actually be deleted.
    fn any_removable(&self) -> bool {
        self.games.iter().any(|g| g.verdict == GameDirVerdict::Removable)
    }

    // Builds the uninstall options from the ticked boxes, dropping games when none are removable.
    fn options(&self) -> UninstallOptions {
        UninstallOptions {
            install_dir: self.install_dir.clone(),
            remove_data: self.remove_data,
            remove_games: self.remove_games && self.any_removable(),
        }
    }

    // Clears the last result and starts the removal engine with the given options.
    fn start_removal(&mut self, opts: UninstallOptions) {
        self.error = None;
        self.warnings.clear();
        self.code = crate::exit::OK;
        self.pacer = ui::Pacer::new("Closing the launcher…");
        self.screen = Screen::Removing;
        self.last_run = Some(opts.clone());
        let rx = ui::spawn_engine(move |sink| perform_uninstall(&opts, sink));
        self.rx = Some(ui::forward(rx, self.waker.clone()));
    }

    // Takes the engine's events, collecting warnings and switching to Failed or back to Choose.
    fn drain_events(&mut self) {
        while let Some(event) = ui::next_event(&mut self.rx, &mut self.pacer) {
            match event {
                EngineEvent::Warning(w) => self.warnings.push(w),
                EngineEvent::Finished => self.pacer.finish_as("Cleaning up…"),
                EngineEvent::Cancelled => {
                    self.code = crate::exit::CANCELLED;
                    self.screen = Screen::Choose;
                }
                EngineEvent::Failed(e) => {
                    self.code = crate::exit::FAILED;
                    self.error = Some(e);
                    self.screen = Screen::Failed;
                }
                _ => {}
            }
        }
    }

    // Starts removal here when already staged, otherwise relaunches from a temp copy and closes.
    fn begin(&mut self, k: &mut Kit) {
        let opts = self.options();
        if self.staged {
            self.start_removal(opts);
            return;
        }
        match respawn_for_uninstall(&opts, SecondStage::Run) {
            Ok(()) => k.close(),
            Err(e) => self.respawn_error = Some(e),
        }
    }
}

// Returns the rail and backdrop mood for a screen, with the warnings deciding the finished badge.
fn rail_and_mood(screen: Screen, partial: bool, identity: &str) -> (ui::Rail, ui::Mood) {
    let rail = ui::Rail { identity: identity.to_string(), muted: true, ..Default::default() };
    let rail = match screen {
        Screen::Failed => ui::Rail { error: true, badge: ui::Badge::Failed, ..rail },
        Screen::Removed if !partial => ui::Rail { badge: ui::Badge::Done, ..rail },
        Screen::Removed => ui::Rail { badge: ui::Badge::Warnings, ..rail },
        Screen::Choose | Screen::Removing => rail,
    };
    let mood = match screen {
        Screen::Choose => ui::Mood::UNINSTALL,
        Screen::Removing => ui::Mood::REMOVING,
        Screen::Removed => ui::Mood::REMOVED,
        Screen::Failed => ui::Mood::FAILED,
    };
    (rail, mood)
}

impl ui::View for UninstallApp {
    // Draws the current page in the split layout and keeps the window open while removal runs.
    fn frame(&mut self, k: &mut Kit) {
        self.drain_events();
        if self.screen == Screen::Removing {
            self.pacer.tick();
            if self.rx.is_none() && self.pacer.settled() {
                self.screen = Screen::Removed;
            }
            self.pacer.keep_time(k);
        }
        if k.escape() && self.screen != Screen::Removing {
            k.close();
        }

        let screen = self.screen;
        let (rail, mood) = rail_and_mood(screen, !self.warnings.is_empty(), &self.identity);
        let closable = screen != Screen::Removing;
        let mut c = ui::split(k, mood, closable, &rail);
        k.set_closable(closable && self.rx.is_none());
        match screen {
            Screen::Choose => self.page_choose(k, &mut c),
            Screen::Removing => self.page_removing(k, &mut c),
            Screen::Removed => self.page_removed(k, &mut c),
            Screen::Failed => self.page_failed(k, &mut c),
        }
    }

    // Returns the exit code the last removal set.
    fn code(&self) -> i32 {
        self.code
    }
}

impl UninstallApp {
    // Draws the choices page with the delete boxes and the Uninstall and Keep Peebify buttons.
    fn page_choose(&mut self, k: &mut Kit, c: &mut Col) {
        ui::page_title(k, c, "Uninstall");

        let removable = self.any_removable();
        let mut g = *c;
        g.space(22.0);
        ui::card(k, &mut g, ("choices", 0), ui::Tone::Plain, 16.0, 0.0, |k, card| {
            let label = "Delete local launcher data and mods";
            let height = ui::checkbox(k, ("remove-data", 0), (card.x, card.y), &mut self.remove_data, label);
            card.space(height);
            if removable {
                card.space(14.0);
                let label = "Delete installed game files";
                let height = ui::checkbox(k, ("remove-games", 0), (card.x, card.y), &mut self.remove_games, label);
                card.space(height);
                self.game_list(k, card);
            }
        });
        if let Some(err) = &self.respawn_error {
            g.space(10.0);
            ui::paragraph(k, &mut g, ("respawn-error", 0), err, ui::text::XS, ui::DANGER_TEXT, 400.0);
        }

        let top = ui::action_top(c);
        let remove = ui::pill_button(k, ("uninstall", 0), (c.x, top), "Uninstall", ui::danger(), Sense::Click).clicked;
        let keep_x = c.x + ui::pill_width(k, "Uninstall", ui::danger()) + 8.0 + 10.0;
        let keep =
            ui::pill_button(k, ("keep", 0), (keep_x, top), "Keep Peebify", ui::secondary(), Sense::Click).clicked;

        if keep {
            k.close();
        } else if remove {
            self.begin(k);
        }
    }

    // Draws the sliding list of game folders with their sizes, or a kept tag for Steam and protected ones.
    fn game_list(&mut self, k: &mut Kit, card: &mut Col) {
        let open = k.tween(
            ("uninstall-games", 0, 0),
            motion::flag(self.remove_games),
            motion::Spec::new(460, motion::Curve::Out),
        );
        let fade = k.tween(
            ("uninstall-games", 0, 1),
            motion::flag(self.remove_games),
            motion::Spec::new(300, motion::Curve::Ease),
        );
        if open <= 0.001 {
            return;
        }
        let sizes = self.sizes.lock().map(|s| s.clone()).unwrap_or_default();
        let row_h = k.measure(&ui::line("Ag", ui::sans(ui::text::SM), ui::WHITE)).1;
        let count = self.games.len() as f32;
        let content = count * row_h + 7.0 * (count - 1.0).max(0.0);
        let view_h = content.min(132.0);
        let full = 11.0 + 11.0 + view_h + 11.0;
        let shown = (full * open).max(0.0);
        let top = card.y;
        let clip = Rect { x: card.x, y: top, w: card.w, h: shown };
        let games = &self.games;
        k.group(("games-clip", 0, 0), clip, Some(0.0), |k, _| {
            k.faded(fade, |k| {
                let panel = Rect { x: card.x + 32.0, y: top + 11.0, w: card.w - 32.0, h: 11.0 + view_h + 11.0 };
                k.rect(("games-panel", 0, 0), panel, ui::with_alpha(ui::rgb(0, 0, 0), 31.0 / 255.0), 8.0);
                let view = Rect { x: panel.x + 12.0, y: panel.y + 11.0, w: panel.w - 24.0, h: view_h };
                k.scroll(("games-scroll", 0, 0), view, content, |k| {
                    for (i, game) in games.iter().enumerate() {
                        let y = view.y + i as f32 * (row_h + 7.0);
                        game_row(k, i as u32, game, sizes.get(i).copied().flatten(), view, y);
                    }
                });
            });
        });
        card.space(shown);
    }

    // Draws the removing page with its current phase, a large percent and the paced bar.
    fn page_removing(&mut self, k: &mut Kit, c: &mut Col) {
        ui::page_title(k, c, "Uninstalling");
        let percent = self.pacer.percent();
        let label = self.pacer.phase().to_string();
        c.space(ui::float_space(c, 34.0, 1.0, ui::progress_block_height()));
        ui::progress_block(k, c, "uninstall-progress", &label, percent);
    }

    // Draws the finished page, showing the warnings and an Open logs link when some items stayed.
    fn page_removed(&mut self, k: &mut Kit, c: &mut Col) {
        let partial = !self.warnings.is_empty();
        let title = if partial { "Uninstall incomplete" } else { "All done" };
        ui::page_title(k, c, title);
        let mut g = *c;
        g.space(12.0);
        let body = if partial {
            "Setup couldn't remove everything, open the logs for details"
        } else {
            "Thanks for using Peebify"
        };
        ui::paragraph(k, &mut g, ("removed-text", 0), body, ui::text::BODY, ui::tx(0.68), 380.0);
        if partial {
            g.space(20.0);
            ui::warnings_card(k, &mut g, "removed-warnings", &self.warnings, 180.0);
        }

        let top = ui::action_top(c);
        let mut open_log = false;
        let close = if partial {
            let (_, link_h) = ui::link_size(k, "Open logs");
            open_log = ui::link(k, ("removed-log", 0), (c.x, ui::action_center(c, link_h)), "Open logs").clicked;
            let w = ui::pill_width(k, "Close", ui::secondary());
            ui::pill_button(k, ("removed-close", 0), (c.x + c.w - w, top), "Close", ui::secondary(), Sense::Click)
        } else {
            ui::pill_button(k, ("removed-close", 0), (c.x, top), "Close", ui::secondary(), Sense::Click)
        }
        .clicked;
        if open_log {
            ui::open_log_folder();
        } else if close {
            k.close();
        }
    }

    // Draws the failure page and retries the last removal or closes, as the user picks.
    fn page_failed(&mut self, k: &mut Kit, c: &mut Col) {
        let err = self.error.clone().unwrap_or_default();
        let can_retry = self.last_run.is_some();
        match ui::failure_page(k, c, &mut self.copied, &err, "Uninstall failed", None, can_retry) {
            Some(ui::Failure::Retry) => {
                if let Some(opts) = self.last_run.clone() {
                    self.start_removal(opts);
                }
            }
            Some(ui::Failure::Close) => k.close(),
            None => {}
        }
    }
}

// Returns a game row's detail and colours: its size, or the tag that says why it is kept.
fn row_detail(verdict: GameDirVerdict, size: Option<u64>) -> (peebify_ui::Color, String, peebify_ui::Color) {
    let kept = match verdict {
        GameDirVerdict::Removable => None,
        GameDirVerdict::Steam => Some("Kept by Steam"),
        GameDirVerdict::Guarded => Some("Kept"),
    };
    match kept {
        Some(tag) => (ui::tx(0.45), tag.to_string(), ui::tx(0.45)),
        None => (ui::tx(0.75), size.map(human_bytes).unwrap_or_else(|| "…".to_string()), ui::tx(0.56)),
    }
}

// Draws one game folder row with its name, truncated with the full path on hover, and its detail on the right.
fn game_row(k: &mut Kit, i: u32, game: &GameDir, size: Option<u64>, view: Rect, y: f32) {
    let (name_color, detail, detail_color) = row_detail(game.verdict, size);
    let detail_look = ui::line(&detail, ui::sans(ui::text::SM), detail_color);
    let (detail_w, _) = k.measure(&detail_look);
    k.text(("game-detail", i, 0), view.x + view.w - detail_w, y, detail_look, true);
    let room = (view.w - detail_w - 8.0 - 12.0).max(1.0);
    let name = game.name();
    let name_look = peebify_ui::text::TextLook {
        wrap: Some(room),
        trim: Trim::Ellipsis,
        ..ui::line(&name, ui::sans(ui::text::SM), name_color)
    };
    let (name_w, name_h) = k.measure(&name_look);
    k.text(("game-name", i, 0), view.x, y, name_look, true);
    let anchor = Rect { x: view.x, y, w: name_w.min(room), h: name_h };
    let path = game.path.display().to_string();
    let hover = k.hit(("game-name", i, 1), anchor, 0.0, Sense::Hover, Access::new(Role::Label, &name));
    k.tooltip(("game-name", i, 1), anchor, hover.hovered, &path);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_screen_has_its_rail_badge_and_mood() {
        let (rail, mood) = rail_and_mood(Screen::Choose, false, "Version 5.4.0");
        assert!(rail.muted && !rail.error && rail.badge == ui::Badge::None && rail.step.is_none());
        assert_eq!(mood, ui::Mood::UNINSTALL);
        assert_eq!(rail_and_mood(Screen::Removing, false, "").1, ui::Mood::REMOVING);
        let (done, mood) = rail_and_mood(Screen::Removed, false, "");
        assert!(done.badge == ui::Badge::Done && mood == ui::Mood::REMOVED);
        assert!(rail_and_mood(Screen::Removed, true, "").0.badge == ui::Badge::Warnings);
        let (failed, mood) = rail_and_mood(Screen::Failed, false, "");
        assert!(failed.error && failed.badge == ui::Badge::Failed && mood == ui::Mood::FAILED);
    }

    #[test]
    fn game_rows_show_a_size_or_why_the_folder_stays() {
        let (_, measuring, _) = row_detail(GameDirVerdict::Removable, None);
        assert_eq!(measuring, "…");
        let (_, sized, color) = row_detail(GameDirVerdict::Removable, Some(3 << 30));
        assert_eq!((sized, color), (human_bytes(3 << 30), ui::tx(0.56)));
        assert_eq!(row_detail(GameDirVerdict::Steam, Some(1)).1, "Kept by Steam");
        assert_eq!(row_detail(GameDirVerdict::Guarded, None).1, "Kept");
    }

    #[test]
    fn the_identity_line_falls_back_when_there_is_no_manifest() {
        let missing = std::env::temp_dir().join("peebify-no-such-install-dir");
        assert_eq!(identity_line(&missing), "Installed on this PC");
    }
}
