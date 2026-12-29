// ------------ Zipped Games ------------
// Games whose publisher ships the whole build as one zip: Aether Gazer from Yongshi and The Seven Deadly Sins: Grand
// Cross from Netmarble. Installs unpack the zip, updates and repairs read single files out of it.

use std::path::Path;

use futures_util::future::BoxFuture;
use serde_json::{json, Value};

use super::hypergryph::{packs_leftovers, packs_manifest, packs_preview};
use crate::backend::downloads::engine::archive_space;
use crate::backend::downloads::install::Preview;
use crate::backend::downloads::manifest::{json_u64, Before, Cx, Entry, Hash, Leftovers, Manifest, Policy, Publisher};
use crate::backend::downloads::validator::{Record, Triage};
use crate::backend::library::game_profiles::{
    self, required_endpoint, Endpoint, GameProfile, Install, ZipFeed, ZipMaker,
};
use crate::backend::library::news::{article, as_i64, as_str, envelope, local_month_day, slide, MAX_ITEMS, MAX_SLIDES};
use crate::backend::system::http;

const CHANNEL_HEADER: &str = "X-NM-LAUNCHER-CH";

// ------------ Build Feed ------------
// Each publisher's answer naming the current build. Yongshi gives no size and no checksum, so the download server is
// asked for the size and each file is checked against the zip's own index.

#[derive(Clone, Debug, PartialEq, Eq)]
struct Build {
    version: String,
    url: String,
    size: Option<u64>,
    hash: Hash,
}

// Returns the game's build feed, or an error when the game has none.
fn zip_feed(profile: &GameProfile) -> Result<ZipFeed, String> {
    match profile.install {
        Install::Zipped(feed) => Ok(feed),
        _ => Err(format!("{} has no build feed.", game_profiles::display_name(profile))),
    }
}

// Sends one feed request, naming Netmarble's launcher channel where it wants one, and returns the JSON answer.
async fn ask_once(url: &str, maker: ZipMaker) -> Result<Value, String> {
    let mut request = http::client().get(url);
    if let ZipMaker::Netmarble { channel } = maker {
        request = request.header(CHANNEL_HEADER, channel);
    }
    let response = request.send().await.map_err(|e| format!("Request error: {}", http::describe(&e)))?;
    let status = response.status().as_u16();
    http::note_reachable();
    if status != 200 {
        return Err(format!("HTTP {status} for {url}"));
    }
    let bytes = http::read_capped(response, url).await?;
    serde_json::from_slice(&bytes).map_err(|e| format!("Invalid JSON from {url}: {e}"))
}

// Returns a text or whole number field as trimmed text, empty when it is neither.
fn text(value: &Value) -> String {
    match value {
        Value::String(text) => text.trim().to_string(),
        Value::Number(number) => number.to_string(),
        _ => String::new(),
    }
}

// Reads the current build out of a publisher's answer, failing when it reports an error or names no build.
fn build_from(answer: &Value, maker: ZipMaker) -> Result<Build, String> {
    let (code, build) = match maker {
        ZipMaker::Yongshi { .. } => {
            let info = &answer["data"]["gameUpdateInfo"];
            let build = Build {
                version: text(&info["currentVersion"]),
                url: text(&info["downloadUrl"]),
                size: json_u64(info.get("zipFileSize")).filter(|size| *size > 0),
                hash: Hash::None,
            };
            (text(&answer["errorCode"]), build)
        }
        ZipMaker::Netmarble { .. } => {
            let info = &answer["data"];
            let build = Build {
                version: text(&info["buildVersion"]),
                url: text(&info["buildDownloadUrl"]),
                size: json_u64(info.get("buildFileSizeByte")).filter(|size| *size > 0),
                hash: Hash::parse(as_str(info.get("buildFileHash"))),
            };
            (text(&answer["code"]), build)
        }
    };
    if code != "0" {
        return Err(format!("The build feed answered code {code:?}."));
    }
    if build.version.is_empty() || !build.url.starts_with("https://") {
        return Err("The build feed did not name a current game build.".to_string());
    }
    Ok(build)
}

// Asks the publisher for the current build, trying up to three times.
async fn fetch_build(profile: &GameProfile) -> Result<Build, String> {
    let maker = zip_feed(profile)?.maker;
    let url = required_endpoint(profile, Endpoint::ZipFeedUrl)?;
    build_from(&http::with_retry(|| ask_once(&url, maker), 3, 1000, "Build feed").await?, maker)
}

// Turns a build into the one zip to download, named after its address.
fn zip_entry(build: &Build, size: u64) -> Entry {
    let path = build.url.split(['?', '#']).next().unwrap_or_default();
    Entry::new(path.rsplit('/').next().unwrap_or_default(), size, build.hash, build.url.as_str())
}

// Returns the current version and its zip, asking the download server for a size the publisher left out.
async fn latest_zip(profile: &GameProfile) -> Result<(String, Vec<Entry>), String> {
    let build = fetch_build(profile).await?;
    let size = match build.size {
        Some(size) => Some(size),
        None => http::content_length(&build.url).await,
    };
    let name = game_profiles::display_name(profile);
    let size = size.ok_or_else(|| format!("{name}'s download server did not say how large the game is."))?;
    let zip = zip_entry(&build, size);
    Ok((build.version, vec![zip]))
}

// ------------ Publisher ------------

pub(in crate::backend) struct Zipped;

impl Publisher for Zipped {
    // Builds the manifest from the install record, the zip's index, or the whole zip when its index cannot be read.
    fn manifest<'a>(&'a self, cx: &'a Cx<'a>) -> BoxFuture<'a, Result<Manifest, String>> {
        Box::pin(async move { packs_manifest(cx, latest_zip(cx.profile).await).await })
    }

    // Trusts the files the install record vouches for.
    fn triage(&self, record: &Record, dir: &Path, files: &[Entry]) -> Triage {
        Triage { trusted: record.vouches(dir, files), ..Triage::default() }
    }

    // Returns the version of the publisher's current build.
    fn latest<'a>(&'a self, profile: &'a GameProfile, _fresh: bool) -> BoxFuture<'a, Result<Value, String>> {
        Box::pin(async move { Ok(json!({ "version": fetch_build(profile).await?.version })) })
    }

    // Sizes the zip and what it unpacks to for the preview.
    fn preview<'a>(
        &'a self,
        profile: &'a GameProfile,
        _quality: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Preview, String>> {
        Box::pin(async move { Ok(packs_preview(latest_zip(profile).await?).await) })
    }

    // Returns the disk space the zip and its unpacked files need.
    fn write_space(&self, download: u64, install: u64) -> (u64, f64) {
        archive_space(download, install)
    }

    // Returns the version the install record names.
    fn installed_version(&self, dir: &Path) -> Option<String> {
        Record::version_at(dir)
    }

    // Checks checksums, keeps records and nested files, and wants the latest when nothing is recorded.
    fn policy(&self, dir: &Path) -> Policy {
        Policy { latest: Record::summary_at(dir).files == 0, checksums: true, records: true, nested: true }
    }

    // Names recorded files a zip downloaded whole no longer holds.
    fn leftovers<'a>(&'a self, cx: &'a Cx<'a>, manifest: &'a Manifest, before: &'a Before) -> BoxFuture<'a, Leftovers> {
        Box::pin(packs_leftovers(cx, manifest, before))
    }
}

// ------------ News ------------
// Aether Gazer's website lists its posts through the same service. Netmarble's board answers nobody without an
// account, so Grand Cross has none here and shows the Peebify feed.

// Tells whether the publisher has a news list the launcher can read.
pub fn has_news(profile: &GameProfile) -> bool {
    zip_feed(profile).is_ok_and(|feed| matches!(feed.maker, ZipMaker::Yongshi { .. }))
}

// Fetches the publisher's posts and builds the news panel.
pub async fn get_news(profile: &GameProfile) -> Result<Value, String> {
    let maker = zip_feed(profile)?.maker;
    let ZipMaker::Yongshi { news_api, article_url } = maker else {
        return Err(format!("{} has no news list.", game_profiles::display_name(profile)));
    };
    news_from(&http::with_retry(|| ask_once(news_api, maker), 3, 1000, "Yongshi news").await?, article_url)
}

// Builds the news panel from the posts, newest first, with a slide for each cover.
fn news_from(answer: &Value, article_url: &str) -> Result<Value, String> {
    let posts = answer["data"]["records"].as_array().filter(|_| text(&answer["errorCode"]) == "0");
    let mut posts: Vec<&Value> = posts.ok_or("The news list did not answer with any posts.")?.iter().collect();
    posts.sort_by_key(|post| std::cmp::Reverse(as_i64(post.get("pubDate"))));
    let (mut notices, mut news, mut slides) = (Vec::new(), Vec::new(), Vec::new());
    for post in posts {
        let (title, id) = (as_str(post.get("title")).trim(), text(&post["id"]));
        if title.is_empty() || id.is_empty() {
            continue;
        }
        let link = format!("{article_url}{id}");
        let list = if as_str(post.get("type")) == "notice" { &mut notices } else { &mut news };
        if list.len() < MAX_ITEMS {
            let at = as_i64(post.get("pubDate"));
            list.push(article(title, &link, if at > 0 { local_month_day(at) } else { String::new() }));
        }
        let cover = as_str(post.get("coverUrl")).trim();
        if cover.starts_with("https://") && slides.len() < MAX_SLIDES {
            slides.push(slide(cover, &link));
        }
    }
    Ok(envelope(notices, news, slides))
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use super::*;

    fn maker(id: &str) -> ZipMaker {
        zip_feed(game_profiles::profile(id)).unwrap().maker
    }

    #[test]
    fn yongshi_names_a_build_without_a_size_or_a_checksum() {
        let answer = json!({ "errorCode": "0", "data": { "gameUpdateInfo": {
            "zipFileSize": 0, "currentVersion": "293", "downloadUrl": "https://cdn.example/293/pc/AetherGazer_293.zip",
        }}});
        let build = build_from(&answer, maker("aethergazer")).unwrap();
        assert_eq!((build.version.as_str(), build.size, build.hash), ("293", None, Hash::None));
        let zip = zip_entry(&build, 8_888_424_428);
        assert_eq!((&*zip.path, zip.size), ("AetherGazer_293.zip", 8_888_424_428));
        assert_eq!(zip.url(), "https://cdn.example/293/pc/AetherGazer_293.zip");
    }

    #[test]
    fn netmarble_names_a_build_with_its_size_and_md5() {
        let answer = json!({ "code": 0, "msg": "SUCCESS", "data": {
            "buildVersion": "2.120.0.0",
            "buildDownloadUrl": "https://cdn.example/2.120.0.0/a_1.zip?x=1",
            "buildFileHash": "F78B48EFE1CDAA3276D17BF6B0EA19B9",
            "buildFileSizeByte": 229798670,
        }});
        let build = build_from(&answer, maker("grandcross")).unwrap();
        assert_eq!((build.version.as_str(), build.size), ("2.120.0.0", Some(229_798_670)));
        assert_eq!(build.hash.expected(), "f78b48efe1cdaa3276d17bf6b0ea19b9");
        assert_eq!(&*zip_entry(&build, 1).path, "a_1.zip");
    }

    #[test]
    fn an_answer_without_a_whole_build_is_an_error() {
        let build = |version: &str, url: &str| {
            json!({ "errorCode": "0", "data": { "gameUpdateInfo": { "currentVersion": version, "downloadUrl": url } } })
        };
        let yongshi = maker("aethergazer");
        assert!(build_from(&build("293", "https://cdn.example/a.zip"), yongshi).is_ok());
        assert!(build_from(&build("", "https://cdn.example/a.zip"), yongshi).is_err());
        assert!(build_from(&build("293", ""), yongshi).is_err());
        assert!(build_from(&build("293", "http://cdn.example/a.zip"), yongshi).is_err());
        let refused = json!({ "errorCode": "500", "data": null });
        assert!(build_from(&refused, yongshi).is_err_and(|e| e.contains("500")));
        let unknown = json!({ "code": 401, "msg": "Unauthorized" });
        assert!(build_from(&unknown, maker("grandcross")).is_err_and(|e| e.contains("401")));
        assert!(build_from(&json!({}), maker("grandcross")).is_err());
    }

    #[test]
    fn posts_are_split_into_notices_and_news_newest_first() {
        let answer = json!({ "errorCode": "0", "data": { "records": [
            { "id": 16, "title": "Contest", "type": "act", "pubDate": 1783317600000i64, "coverUrl": "" },
            { "id": 18, "title": "Maintenance", "type": "notice", "pubDate": 1785746284000i64,
              "coverUrl": "https://img.example/18.jpg" },
            { "id": 10, "title": "Old news", "type": "news", "pubDate": 1773046800000i64,
              "coverUrl": "http://img.example/10.jpg" },
            { "id": 9, "title": " ", "type": "news", "pubDate": 1773046800000i64 },
        ]}});
        let news = news_from(&answer, "https://site.example/article/?id=").unwrap();
        let list = |kind: &str| news["guidance"][kind]["contents"].as_array().unwrap().clone();
        assert_eq!(list("notice").len(), 1);
        assert_eq!(list("notice")[0]["jumpUrl"], "https://site.example/article/?id=18");
        let titles: Vec<String> = list("news").iter().map(|row| row["content"].as_str().unwrap().to_string()).collect();
        assert_eq!(titles, ["Contest", "Old news"]);
        let slides = news["slideshow"].as_array().unwrap();
        assert_eq!(slides.len(), 1, "only a secure cover becomes a slide");
        assert_eq!(slides[0]["jumpUrl"], "https://site.example/article/?id=18");
        assert!(news_from(&json!({ "errorCode": "1" }), "").is_err());
    }

    #[test]
    fn only_a_publisher_with_a_public_list_has_news() {
        assert!(has_news(game_profiles::profile("aethergazer")));
        assert!(!has_news(game_profiles::profile("grandcross")));
        assert!(!has_news(game_profiles::profile("wuwa")));
    }
}
