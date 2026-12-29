// ------------ Game Pictures ------------
// Each game's characters and weapons, found by the names they go by in any language. What came out after this version
// comes from peebify.net while Peebify online content is on, and is kept in the launcher's data folder.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use serde::de::DeserializeOwned;
use serde::Deserialize;

use crate::backend::system::host::App;
use crate::backend::system::{fs_util, http, remote_config};
use crate::views::assets;

const FOLDER: &str = "pictures";
const INDEX: &str = "index.json";
const MAX_PICTURE: u64 = 1024 * 1024;
const ASK_AGAIN: Duration = Duration::from_secs(12 * 60 * 60);

// Where a picture is: built into the launcher, or fetched later and kept as a file.
#[derive(Clone, Debug, PartialEq)]
pub enum Picture {
    Built(String),
    Kept(PathBuf),
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize, serde::Serialize)]
#[serde(default)]
struct Entry {
    kind: String,
    file: String,
    names: Vec<String>,
}

impl Entry {
    // Returns what stays the same when the wiki changes the picture.
    fn key(&self) -> (&str, &str) {
        (&self.kind, self.file.split('-').next().unwrap_or_default())
    }

    // Tells whether this goes by exactly this name, whatever its capitals.
    fn is(&self, name: &str) -> bool {
        self.names.iter().any(|own| own.to_lowercase() == name)
    }

    // Tells whether a longer name of this has the name as whole words, or anywhere in writing without spaces.
    fn holds(&self, name: &str) -> bool {
        self.names.iter().any(|own| {
            let own = own.to_lowercase();
            if name.is_ascii() { format!(" {own} ").contains(&format!(" {name} ")) } else { own.contains(name) }
        })
    }
}

// A game's built-in entries and the ones fetched later, with the folder that keeps those.
#[derive(Default)]
pub(crate) struct Book {
    game: String,
    built: Vec<Entry>,
    kept: Vec<Entry>,
    folder: PathBuf,
}

static BOOKS: LazyLock<Mutex<HashMap<String, Arc<Book>>>> = LazyLock::new(Default::default);
static ASKED: LazyLock<Mutex<HashMap<String, Instant>>> = LazyLock::new(Default::default);

// Tells whether a name the server gave is a plain picture's, as it names a file.
fn is_picture(file: &str) -> bool {
    let stem = file.strip_suffix(".webp").unwrap_or_default();
    (1..=64).contains(&stem.len()) && stem.bytes().all(|b| b.is_ascii_digit() || b.is_ascii_lowercase() || b == b'-')
}

// Reads a kept index, or an empty one when there is none or it can't be read.
fn kept_index<T: DeserializeOwned + Default>(folder: &Path) -> T {
    let read = std::fs::read(folder.join(INDEX)).ok();
    read.and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default()
}

impl Book {
    // Reads a game's built-in index and the one kept beside the pictures fetched later.
    pub(crate) fn open(game: &str, folder: PathBuf) -> Book {
        let built = assets::get(&format!("icons/games/{game}/{INDEX}"));
        let built = built.and_then(|bytes| serde_json::from_slice(bytes).ok()).unwrap_or_default();
        Book { game: game.to_string(), built, kept: kept_index(&folder), folder }
    }

    // Finds what goes by one of the names, of the wanted kind when two share it, trying the names in their order.
    fn entry(&self, kind: &str, names: &[&str]) -> Option<(&Entry, bool)> {
        let all = || self.built.iter().map(|one| (one, true)).chain(self.kept.iter().map(|one| (one, false)));
        let names: Vec<String> = names.iter().filter(|name| !name.is_empty()).map(|name| name.to_lowercase()).collect();
        let first = |fits: &dyn Fn(&Entry, &str) -> bool| {
            names.iter().find_map(|name| {
                let found: Vec<(&Entry, bool)> = all().filter(|(one, _)| fits(one, name)).collect();
                found.iter().find(|(one, _)| one.kind == kind).or(found.first()).copied()
            })
        };
        first(&Entry::is).or_else(|| first(&Entry::holds))
    }

    // Returns the picture of what goes by one of the names.
    pub(crate) fn picture(&self, kind: &str, names: &[&str]) -> Option<Picture> {
        let (entry, built) = self.entry(kind, names)?;
        Some(if built {
            Picture::Built(format!("icons/games/{}/{}", self.game, entry.file))
        } else {
            Picture::Kept(self.folder.join(&entry.file))
        })
    }

    // Tells whether some names and some other names are of the same thing, in whichever languages they are.
    pub(crate) fn same(&self, kind: &str, names: &[&str], others: &[&str]) -> bool {
        let known = self.entry(kind, names).map(|(entry, _)| entry);
        others.iter().any(|other| {
            names.iter().any(|name| name.eq_ignore_ascii_case(other))
                || known.is_some_and(|entry| entry.is(&other.to_lowercase()))
        })
    }

    // Returns what the server has and this doesn't, each at the picture the server names.
    fn lacking(&self, told: Vec<Entry>) -> Vec<Entry> {
        let have: HashSet<(&str, &str)> = self.built.iter().map(Entry::key).collect();
        told.into_iter().filter(|one| is_picture(&one.file) && !have.contains(&one.key())).collect()
    }
}

// Returns where a game's pictures fetched later are kept.
fn folder(app: &App, name: &str) -> PathBuf {
    app.backend().user_data.join(FOLDER).join(name)
}

// Returns a game's pictures, reading their index once.
pub(crate) fn book(app: &App, game: &str) -> Arc<Book> {
    let mut books = BOOKS.lock();
    let open = || Arc::new(Book::open(game, folder(app, game)));
    books.entry(game.to_string()).or_insert_with(open).clone()
}

// ------------ What Came Out Later ------------

// Fetches a file of a pictures folder from the server.
async fn fetch(name: &str, file: &str, most: u64) -> Result<bytes::Bytes, String> {
    let url = format!("{}/{FOLDER}/{name}/{file}", remote_config::api_origin().trim_end_matches('/'));
    let reply = http::client().get(&url).send().await.map_err(|e| http::describe(&e))?;
    if reply.status() != 200 {
        return Err(format!("{url} answered {}", reply.status()));
    }
    http::read_capped_to(reply, &url, most).await
}

// Fetches a folder's index from the server.
async fn told<T: DeserializeOwned>(name: &str) -> Result<T, String> {
    let bytes = fetch(name, INDEX, http::MAX_FEED_RESPONSE).await?;
    serde_json::from_slice(&bytes).map_err(|e| format!("the {name} pictures could not be read: {e}"))
}

// Fetches a picture unless the folder has it already.
async fn keep(folder: &Path, name: &str, file: &str) -> Result<(), String> {
    let path = folder.join(file);
    if path.is_file() {
        return Ok(());
    }
    let bytes = fetch(name, file, MAX_PICTURE).await?;
    fs_util::write_atomic(&path, &bytes).map_err(|e| format!("{file} could not be kept: {e}"))
}

// Fetches the pictures a game got after this version, twice a day at most, and tells whether there are new ones.
pub(crate) async fn refresh(app: &App, game: &str) -> Result<bool, String> {
    if !remote_config::peebify_content_on(app)
        || ASKED.lock().get(game).is_some_and(|asked| asked.elapsed() < ASK_AGAIN)
    {
        return Ok(false);
    }
    ASKED.lock().insert(game.to_string(), Instant::now());
    let found = later(&book(app, game)).await;
    match found {
        Ok(Some(book)) => {
            BOOKS.lock().insert(game.to_string(), Arc::new(book));
            Ok(true)
        }
        Ok(None) => Ok(false),
        Err(why) => {
            ASKED.lock().remove(game);
            Err(why)
        }
    }
}

// Reads the server's index and fetches what the book lacks, returning the fuller book when that changed it.
async fn later(book: &Book) -> Result<Option<Book>, String> {
    let lacking = book.lacking(told(&book.game).await?);
    if lacking == book.kept {
        return Ok(None);
    }
    std::fs::create_dir_all(&book.folder).map_err(|e| e.to_string())?;
    let mut kept = Vec::new();
    for entry in lacking {
        match keep(&book.folder, &book.game, &entry.file).await {
            Ok(()) => kept.push(entry),
            Err(why) => log::info!("[pictures] {}: {why}", book.game),
        }
    }
    let index = serde_json::to_vec(&kept).map_err(|e| e.to_string())?;
    fs_util::write_atomic(&book.folder.join(INDEX), &index).map_err(|e| e.to_string())?;
    log::info!("[pictures] {} has {} newer pictures", book.game, kept.len());
    let (game, built, folder) = (book.game.clone(), book.built.clone(), book.folder.clone());
    Ok((kept != book.kept).then_some(Book { game, built, kept, folder }))
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(kind: &str, file: &str, names: &[&str]) -> Entry {
        Entry { kind: kind.into(), file: file.into(), names: names.iter().map(|name| name.to_string()).collect() }
    }

    fn built(path: &str) -> Option<Picture> {
        Some(Picture::Built(path.to_string()))
    }

    #[test]
    fn a_name_in_any_language_finds_its_picture() {
        let built_in = vec![
            entry("character", "27-a.webp", &["Grace Howard", "格莉丝·霍华德"]),
            entry("bangboo", "9-b.webp", &["Robin"]),
            entry("character", "8-c.webp", &["Robin"]),
        ];
        let kept = vec![entry("character", "90-d.webp", &["Newcomer"])];
        let book = Book { game: "zzz".into(), built: built_in, kept, folder: PathBuf::from("later") };
        let face = |kind: &str, name: &str| book.picture(kind, &[name]);
        assert_eq!(face("character", "grace howard"), built("icons/games/zzz/27-a.webp"));
        assert_eq!(face("character", "Grace"), built("icons/games/zzz/27-a.webp"), "a pull may say the first name");
        assert_eq!(face("character", "Gra"), None, "part of a word is another name");
        assert_eq!(face("character", "格莉丝"), built("icons/games/zzz/27-a.webp"));
        assert_eq!(face("bangboo", "Robin"), built("icons/games/zzz/9-b.webp"));
        assert_eq!(face("character", "Robin"), built("icons/games/zzz/8-c.webp"));
        assert_eq!(face("weapon", "Newcomer"), Some(Picture::Kept(PathBuf::from("later").join("90-d.webp"))));
        assert_eq!(book.picture("character", &["", "nobody", "Newcomer"]), face("character", "Newcomer"));
        assert!(book.same("character", &["格莉丝·霍华德"], &["Koleda Belobog", "Grace Howard"]));
        assert!(book.same("character", &["Unknown"], &["unknown"]) && !book.same("character", &["Robin"], &["Grace"]));
    }

    #[test]
    fn only_what_is_new_is_fetched() {
        let own = vec![entry("character", "27-a.webp", &["Old"])];
        let book = Book { built: own, ..Book::default() };
        let told = vec![
            entry("character", "27-ff.webp", &["Old"]),
            entry("weapon", "27-a.webp", &["Sword"]),
            entry("character", "28-b.webp", &["New"]),
            entry("character", "../../up.webp", &["Bad"]),
            entry("character", "29.exe", &["Bad"]),
        ];
        let files: Vec<String> = book.lacking(told).into_iter().map(|one| one.file).collect();
        assert_eq!(files, ["27-a.webp", "28-b.webp"], "a new picture of an old character isn't needed");
    }

    #[test]
    fn every_built_in_picture_is_there() {
        for (game, least) in [("genshin", 390), ("hsr", 260), ("zzz", 200), ("wuwa", 190), ("endfield", 120)] {
            let book = Book::open(game, PathBuf::new());
            assert!(book.built.len() >= least, "{game} has only {}", book.built.len());
            for entry in &book.built {
                assert!(is_picture(&entry.file) && !entry.names.is_empty(), "{game}: {}", entry.file);
                let path = format!("icons/games/{game}/{}", entry.file);
                assert!(assets::get(&path).is_some_and(|bytes| bytes.starts_with(b"RIFF")), "{path}");
            }
        }
    }

    #[test]
    fn everything_wuthering_waves_gives_goes_by_its_english_name_and_number() {
        for entry in Book::open("wuwa", PathBuf::new()).built {
            let number = |name: &String| name.bytes().all(|b| b.is_ascii_digit());
            let english = |name: &String| name.is_ascii() && !number(name);
            let free = entry.names[0].starts_with("漂泊者");
            assert!(free || entry.names.iter().any(number) && entry.names.iter().any(english), "{:?}", entry.names);
        }
    }
}
