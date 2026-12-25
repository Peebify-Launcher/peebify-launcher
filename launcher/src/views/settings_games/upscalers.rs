// ------------ Game Upscalers ------------
// The Upscalers group of Settings, Games: one row per DLSS, FSR or XeSS file the game ships, whose version picker swaps
// it for another version from DLSS Swapper's list or puts the game's own back. The group shows only when there are any.

use super::*;
use crate::views::assets::{FAST_FORWARD, SPARKLES, WAND_2};
use crate::views::ipc::{set_upscaler, UpscalerFile, Upscalers};

const ORIGINAL: &str = "original";
const PICKER_WIDTH: f32 = 150.0;

const KINDS: [(&str, &str, &[&str]); 9] = [
    ("dlss", "maintenance.upscalers.kinds.dlss", SPARKLES),
    ("dlss_g", "maintenance.upscalers.kinds.dlssG", FAST_FORWARD),
    ("dlss_d", "maintenance.upscalers.kinds.dlssD", WAND_2),
    ("fsr_31_dx12", "maintenance.upscalers.kinds.fsrDx12", SPARKLES),
    ("fsr_31_vk", "maintenance.upscalers.kinds.fsrVulkan", SPARKLES),
    ("xess", "maintenance.upscalers.kinds.xess", SPARKLES),
    ("xess_dx11", "maintenance.upscalers.kinds.xessDx11", SPARKLES),
    ("xell", "maintenance.upscalers.kinds.xell", ZAP),
    ("xess_fg", "maintenance.upscalers.kinds.xessFg", FAST_FORWARD),
];

#[derive(Default)]
struct Swapping(HashSet<(GameId, String)>);

// Returns a kind's row title and icon, or its list key and a plain icon for a kind this build doesn't name.
fn kind_look(kind: &str) -> (String, &'static [&'static str]) {
    match KINDS.iter().find(|(key, ..)| *key == kind) {
        Some((_, title, shape)) => (t(title), *shape),
        None => (kind.to_string(), SPARKLES),
    }
}

// Returns the picker's choices: the game's own version first, then the offered ones, keeping a pick the list dropped.
fn choices(file: &UpscalerFile) -> Vec<(String, String)> {
    let own = file.original.clone().or_else(|| file.version.clone().filter(|_| file.picked == ORIGINAL));
    let own = own.unwrap_or_else(|| t("maintenance.upscalers.gamesOwnPlain"));
    let mut options = vec![(ORIGINAL.to_string(), own)];
    options.extend(file.versions.iter().map(|version| (version.value.clone(), version.label.clone())));
    if !options.iter().any(|(value, _)| *value == file.picked) {
        options.push((file.picked.clone(), file.version.clone().unwrap_or_else(|| file.picked.clone())));
    }
    options
}

// Returns a row's line: swapping, why it waits, or whether the file is swapped.
fn row_description(file: &UpscalerFile, swapping: bool, blocker: Option<&String>) -> String {
    if swapping {
        return t("maintenance.upscalers.swapping");
    }
    if let Some(blocker) = blocker {
        return blocker.clone();
    }
    match file.picked == ORIGINAL {
        true => t("maintenance.upscalers.own"),
        false => t("maintenance.upscalers.swapped"),
    }
}

// Returns why the files can't be swapped right now: the game runs or has a job, or nothing.
fn blocker_of(facts: &Facts) -> Option<String> {
    let actions = &facts.actions;
    if actions.running {
        Some(tv("maintenance.closeGameFirst", &named(actions.game.name)))
    } else if actions.job_active {
        Some(job_active_blocker())
    } else {
        None
    }
}

pub struct GameUpscalers {
    node: NodeId,
    group: SettingsGroup,
    notice: CardRow,
    rows: Vec<(String, CardRow)>,
    shown: Option<bool>,
}

impl GameUpscalers {
    // Builds the hidden group with its notice slot; rows come with the game's files.
    pub fn plant(cx: &mut Cx<'_>, parent: NodeId) -> GameUpscalers {
        let node = match cx.scene() {
            Some(scene) => {
                let node = scene.add(parent, Content::Group);
                scene.set_style(node, Style { display: Display::None, direction: Direction::Column, ..flow() });
                node
            }
            None => parent,
        };
        let group = SettingsGroup::plant(cx, node, GroupProps::default());
        let notice = CardRow::plant(cx, group.body.node);
        GameUpscalers { node, group, notice, rows: Vec::new(), shown: None }
    }

    // Shows a row per upscaler file of the installed game with its picker, and a Retry card when the list failed.
    pub fn update(&mut self, cx: &mut Cx<'_>, facts: &Facts) {
        let id = facts.actions.id;
        let read = reads::upscalers(id, false);
        let answer = facts.actions.installed.then(|| recall_typed::<Upscalers>(cx.ui, &read).cloned());
        let answer = answer.flatten().unwrap_or_default();
        let blocker = blocker_of(facts);
        let label = Some(t("maintenance.upscalers.title"));
        self.group.set(cx, GroupProps { label, ..GroupProps::default() });
        let notice = (answer.list_failed && !answer.files.is_empty()).then(|| {
            let retry = ButtonProps {
                icon: Some(Icon { shape: REFRESH_CW, size: 13.0, spin: false }),
                ..button(t("common.retry"), false)
            };
            let card = CardProps {
                title: t("maintenance.upscalers.listFailed"),
                icon: icon(ALERT_TRIANGLE),
                ..CardProps::default()
            };
            (card, vec![Control::Button { id: "retry", props: retry, tip: None }])
        });
        self.notice.set(cx, notice);
        if answer.files.iter().map(|file| &file.kind).ne(self.rows.iter().map(|(kind, _)| kind)) {
            for (_, row) in self.rows.drain(..) {
                row.remove(cx);
            }
            for file in &answer.files {
                self.rows.push((file.kind.clone(), CardRow::plant(cx, self.group.body.node)));
            }
        }
        for ((kind, row), file) in self.rows.iter_mut().zip(&answer.files) {
            let swapping = cx.ui.slot::<Swapping>().0.contains(&(id, kind.clone()));
            let (title, shape) = kind_look(kind);
            let select = SelectProps {
                value: file.picked.clone(),
                options: choices(file),
                disabled: swapping || blocker.is_some(),
                aria: Some(title.clone()),
            };
            let card = CardProps {
                title,
                description: Some(row_description(file, swapping, blocker.as_ref())),
                icon: icon(shape),
                ..CardProps::default()
            };
            row.set(cx, Some((card, vec![Control::Select { id: "version", props: select }])));
            row.fix_select_width(cx, Some(PICKER_WIDTH));
        }
        let shown = !answer.files.is_empty();
        if self.shown == Some(shown) {
            return;
        }
        self.shown = Some(shown);
        if let Some(scene) = cx.scene() {
            let display = if shown { Display::Flex } else { Display::None };
            scene.set_style(self.node, Style { display, direction: Direction::Column, ..flow() });
        }
    }

    // Reads the list again on Retry, or swaps the file whose picker changed and keeps the answer it hands back.
    pub fn event(&mut self, cx: &mut Cx<'_>, event: &Event, id: GameId) -> bool {
        if self.notice.event(cx, event) == Some(Picked::Pressed("retry")) {
            fetch_typed::<Upscalers>(cx, &reads::upscalers(id, true), |cx, _, _| heard(cx));
            return true;
        }
        let chosen = self.rows.iter_mut().find_map(|(kind, row)| match row.event(cx, event) {
            Some(Picked::Chosen(_, value)) => Some(Some((kind.clone(), value))),
            Some(_) => Some(None),
            None => None,
        });
        let Some(chosen) = chosen else {
            return false;
        };
        let Some((kind, value)) = chosen else {
            return true;
        };
        let picked = recall_typed::<Upscalers>(cx.ui, &reads::upscalers(id, false))
            .and_then(|answer| answer.files.iter().find(|file| file.kind == kind))
            .map(|file| file.picked.clone());
        if picked.as_deref() == Some(value.as_str()) {
            return true;
        }
        cx.ui.slot::<Swapping>().0.insert((id, kind.clone()));
        heard(cx);
        set_upscaler(cx, id, &kind.clone(), &value, move |cx, _, answer| {
            cx.ui.slot::<Swapping>().0.remove(&(id, kind));
            if let Some(answer) = answer {
                remember_answer(cx.ui, &reads::upscalers(id, false), answer);
            }
            heard(cx);
        });
        true
    }

    // Removes every row, the notice, the group and the part itself.
    pub fn remove(self, cx: &mut Cx<'_>) {
        for (_, row) in self.rows {
            row.remove(cx);
        }
        self.notice.remove(cx);
        self.group.remove(cx);
        cx.drop_node(self.node);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::mods::upscalers::UpscalerVersion;

    // ------------ Game Upscalers Tests ------------
    // The picker's choices and each row's line.

    fn file(picked: &str, version: Option<&str>, original: Option<&str>) -> UpscalerFile {
        UpscalerFile {
            kind: "dlss".into(),
            version: version.map(str::to_string),
            original: original.map(str::to_string),
            picked: picked.into(),
            versions: vec![UpscalerVersion { value: "a".into(), label: "3.8.0.0".into() }],
        }
    }

    #[test]
    fn the_games_own_comes_first_and_a_dropped_pick_stays_choosable() {
        let own = choices(&file(ORIGINAL, Some("3.5.0.0"), None));
        assert_eq!(own, [(ORIGINAL.to_string(), "3.5.0.0".to_string()), ("a".to_string(), "3.8.0.0".to_string())]);
        let dropped = choices(&file("b", Some("3.1.0.0"), None));
        assert_eq!(dropped[0], (ORIGINAL.to_string(), t("maintenance.upscalers.gamesOwnPlain")));
        assert_eq!(dropped.last(), Some(&("b".to_string(), "3.1.0.0".to_string())));
    }

    #[test]
    fn a_row_says_swapping_then_why_it_waits_then_whether_it_is_swapped() {
        let swapped = file("a", Some("3.8.0.0"), Some("3.5.0.0"));
        let waiting = "Close it first.".to_string();
        assert_eq!(row_description(&swapped, true, Some(&waiting)), t("maintenance.upscalers.swapping"));
        assert_eq!(row_description(&swapped, false, Some(&waiting)), waiting);
        assert_eq!(row_description(&swapped, false, None), t("maintenance.upscalers.swapped"));
        assert_eq!(row_description(&file(ORIGINAL, None, None), false, None), t("maintenance.upscalers.own"));
        assert_eq!(kind_look("dlss_g").0, t("maintenance.upscalers.kinds.dlssG"));
    }
}
