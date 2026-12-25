// ------------ Download mirrors ------------
// Picks a game's download mirror from the publisher's own and the extras its profile lists with the same layout.
// Every file is still checked against the manifest, so a mirror decides only where the bytes come from.

use std::collections::HashMap;
use std::future::Future;
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use parking_lot::Mutex;
use peebify_transfer::net::url_host;
use serde_json::json;

use crate::backend::downloads::engine::{mirror_covers, mirror_rebase, url_origin};
use crate::backend::downloads::install::GameDownloadManager;
use crate::backend::downloads::manifest::Entry;
use crate::backend::downloads::queue::Phase;

pub const PROBE_BYTES: u64 = 4 << 20;
pub const PROBE_MIN_DOWNLOAD: u64 = 64 << 20;
const PROBE_TIMEOUT: Duration = Duration::from_secs(8);
const LATENCY_SAMPLES: usize = 3;
pub const START_MARGIN: f64 = 1.25;
pub const SWITCH_MARGIN: f64 = 2.0;

const WATCH_INTERVAL: Duration = Duration::from_secs(5);
const SLOW_FRACTION: f64 = 0.5;
const SLOW_FOR: Duration = Duration::from_secs(30);
const SWITCH_COOLDOWN: Duration = Duration::from_secs(120);
const MAX_SPEED_SWITCHES: u32 = 3;
const WATCH_MIN_LEFT: f64 = (256u64 << 20) as f64;

// Rewrites a publisher URL onto another origin, keeping its path.
fn swap_origin(template: &str, to: &str) -> Option<String> {
    let rest = template.strip_prefix(&url_origin(template)?)?;
    Some(format!("{}{rest}", to.trim_end_matches('/')))
}

// Lists the mirror bases once each per host, the publisher's first and then the extras with its layout.
pub fn expand(publisher: &[String], extras: &[&str]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let push = |base: String, out: &mut Vec<String>| {
        let has_host = reqwest::Url::parse(&base).is_ok_and(|u| u.host_str().is_some_and(|h| !h.is_empty()));
        if has_host && !out.iter().any(|seen| url_host(seen) == url_host(&base)) {
            out.push(base);
        }
    };
    for base in publisher {
        push(base.trim_end_matches('/').to_string(), &mut out);
    }
    if let Some(template) = publisher.first() {
        for extra in extras {
            if let Some(base) = swap_origin(template.trim_end_matches('/'), extra) {
                push(base, &mut out);
            }
        }
    }
    out
}

#[derive(Debug, Clone, PartialEq)]
pub struct Probe {
    pub base: String,
    pub speed: Option<f64>,
}

#[derive(Debug, Clone, PartialEq)]
enum Sample {
    Speed(String),
    Latency(Vec<String>),
}

// Times a short download of the sample file from every mirror at once.
async fn probe(sample: &str, bases: &[String]) -> Vec<Probe> {
    let transfer = crate::backend::system::http::shared_transfer();
    let runs =
        bases.iter().filter_map(|base| mirror_rebase(sample, bases, base).map(|url| (base, url))).map(|(base, url)| {
            let transfer = &transfer;
            async move { Probe { base: base.clone(), speed: probe_one(transfer, &url, PROBE_BYTES).await } }
        });
    futures_util::future::join_all(runs).await
}

// Times how soon every mirror answers a few small files, scored as answers per second so faster still ranks higher.
async fn probe_latency(samples: &[String], bases: &[String]) -> Vec<Probe> {
    let transfer = crate::backend::system::http::shared_transfer();
    let runs = bases.iter().map(|base| {
        let transfer = &transfer;
        async move {
            let mut waited = Duration::ZERO;
            for sample in samples {
                let Some(url) = mirror_rebase(sample, bases, base) else {
                    return Probe { base: base.clone(), speed: None };
                };
                match first_answer(transfer, &url).await {
                    Some(took) => waited += took,
                    None => return Probe { base: base.clone(), speed: None },
                }
            }
            let each = waited.as_secs_f64().max(0.001) / samples.len().max(1) as f64;
            Probe { base: base.clone(), speed: Some(1.0 / each) }
        }
    });
    futures_util::future::join_all(runs).await
}

// Returns how long a mirror takes to start answering a request for the URL, or nothing on failure.
async fn first_answer(transfer: &peebify_transfer::TransferRuntime, url: &str) -> Option<Duration> {
    let started = Instant::now();
    let request = transfer.client_for(&url_host(url)).get(url).header("Range", "bytes=0-0").send();
    let response = tokio::time::timeout(PROBE_TIMEOUT, request).await.ok()?.ok()?;
    if !matches!(response.status().as_u16(), 200 | 206) {
        log::info!("mirror probe: {} answered HTTP {}.", url_host(url), response.status().as_u16());
        return None;
    }
    Some(started.elapsed())
}

// Downloads the first bytes of a URL within the time limit and returns the speed, or nothing on failure.
async fn probe_one(transfer: &peebify_transfer::TransferRuntime, url: &str, bytes: u64) -> Option<f64> {
    let started = Instant::now();
    let deadline = started + PROBE_TIMEOUT;
    let response = tokio::time::timeout(
        PROBE_TIMEOUT,
        transfer
            .client_for(&url_host(url))
            .get(url)
            .header("Range", format!("bytes=0-{}", bytes.saturating_sub(1)))
            .send(),
    )
    .await
    .ok()?
    .ok()?;
    if !matches!(response.status().as_u16(), 200 | 206) {
        log::info!("mirror probe: {} answered HTTP {}.", url_host(url), response.status().as_u16());
        return None;
    }
    let mut stream = response.bytes_stream();
    let mut got = 0u64;
    while got < bytes {
        let left = deadline.saturating_duration_since(Instant::now());
        match tokio::time::timeout(left, stream.next()).await {
            Ok(Some(Ok(chunk))) => got += chunk.len() as u64,
            Ok(Some(Err(_))) | Ok(None) | Err(_) => break,
        }
    }
    let seconds = started.elapsed().as_secs_f64().max(0.001);
    (got > 0).then(|| got as f64 / seconds)
}

// Returns the fastest mirror, but keeps the current one unless the best beats it by the margin.
pub fn pick(probes: &[Probe], current: usize, margin: f64) -> usize {
    let speed_of = |i: usize| probes.get(i).and_then(|p| p.speed).unwrap_or(0.0);
    let best = (0..probes.len()).max_by(|a, b| speed_of(*a).total_cmp(&speed_of(*b))).unwrap_or(current);
    let current_speed = speed_of(current);
    if best != current && speed_of(best) > 0.0 && speed_of(best) >= current_speed * margin {
        best
    } else {
        current
    }
}

// Writes each mirror's host and probed speed on one line for the log.
pub fn describe(probes: &[Probe]) -> String {
    probes
        .iter()
        .map(|p| match p.speed {
            Some(speed) => format!("{} {:.1} MB/s", url_host(&p.base), speed / 1_000_000.0),
            None => format!("{} failed", url_host(&p.base)),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

// Writes each mirror's host and how soon it answered on one line for the log.
fn describe_latency(probes: &[Probe]) -> String {
    probes
        .iter()
        .map(|p| match p.speed {
            Some(answers) => format!("{} {:.0} ms", url_host(&p.base), 1000.0 / answers),
            None => format!("{} failed", url_host(&p.base)),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

// Returns the extra mirrors listed in the game's profile.
fn profile_extras(game_id: &str) -> &'static [&'static str] {
    crate::backend::library::game_profiles::known_profile(game_id).map_or(&[], |profile| profile.extra_mirrors)
}

// Returns the first URL big enough for a speed reading, else a few small ones to time how soon mirrors answer.
fn sample_of(candidates: impl Iterator<Item = (u64, String)>) -> Option<Sample> {
    let mut small = Vec::new();
    for (size, url) in candidates {
        if size >= PROBE_BYTES {
            return Some(Sample::Speed(url));
        }
        if small.len() < LATENCY_SAMPLES {
            small.push(url);
        }
    }
    (!small.is_empty()).then_some(Sample::Latency(small))
}

// Tells whether most of the bytes are in files big enough that the job's speed says how fast the server is.
fn mostly_big(files: &[Entry]) -> bool {
    let (mut big, mut total) = (0u64, 0u64);
    for size in files.iter().map(Entry::fetch_size) {
        total += size;
        if size >= PROBE_BYTES {
            big += size;
        }
    }
    big * 2 >= total
}

// ------------ Install mirrors ------------
// The download engine's side: the profile's extras join the publisher's, a big download starts on the fastest,
// and a watcher moves it when the active mirror turns slow.

#[derive(Default)]
pub(crate) struct Ranking(Mutex<RankingState>);

#[derive(Default)]
struct RankingState {
    probed: bool,
    speeds: HashMap<String, f64>,
    speed_switches: u32,
}

impl Ranking {
    // Forgets the probed speeds and switch count so the next download ranks the mirrors again.
    pub(crate) fn reset(&self) {
        *self.0.lock() = RankingState::default();
    }
}

pub(crate) struct Watch(Option<String>);

// Returns the publisher's mirrors joined by the extras its profile lists.
pub(crate) fn extend(game_id: &str, publisher: &[String]) -> Vec<String> {
    let bases = expand(publisher, profile_extras(game_id));
    if bases.len() > publisher.len() {
        log::info!(
            "{game_id}: {} download mirror(s), {} added by Peebify.",
            bases.len(),
            bases.len() - publisher.len()
        );
    }
    bases
}

// Ranks the mirrors before a big download and returns what the speed watcher should sample, if anything.
pub(crate) async fn before_download(mgr: &GameDownloadManager, files: &[Entry]) -> Watch {
    let total: u64 = files.iter().map(Entry::fetch_size).sum();
    if total >= PROBE_MIN_DOWNLOAD {
        let bases = mgr.mirrors.bases();
        if let Some(sample) = probe_sample(files, &bases) {
            rank(mgr, &sample).await;
        }
    }
    let sample = {
        let bases = mgr.mirrors.bases();
        let watched = bases.len() >= 2 && !mgr.mirror_ranking.0.lock().speeds.is_empty() && mostly_big(files);
        match watched.then(|| probe_sample(files, &bases)).flatten() {
            Some(Sample::Speed(url)) => Some(url),
            _ => None,
        }
    };
    mgr.report_transfer();
    Watch(sample)
}

// Runs the transfer while watching mirror speed, and keeps the transfer going after the watcher stops.
pub(crate) async fn watch_while<T>(mgr: &GameDownloadManager, watch: Watch, transfer: impl Future<Output = T>) -> T {
    tokio::pin!(transfer);
    match watch.0 {
        Some(sample) => {
            let watcher = watch_speed(mgr, sample);
            tokio::pin!(watcher);
            tokio::select! {
                outcome = &mut transfer => outcome,
                () = &mut watcher => transfer.await,
            }
        }
        None => transfer.await,
    }
}

// Probes the mirrors once per download and moves to the fastest when it clearly beats the current one.
async fn rank(mgr: &GameDownloadManager, sample: &Sample) {
    let bases = {
        let bases = mgr.mirrors.bases();
        let mut ranking = mgr.mirror_ranking.0.lock();
        if bases.len() < 2 || ranking.probed {
            return;
        }
        ranking.probed = true;
        bases
    };
    let current = mgr.mirrors.active_or_first();
    mgr.send_progress(Phase::Downloading, "Finding the fastest download server...", json!({}));
    let probes = match sample {
        Sample::Speed(url) => probe_mirrors(mgr, url, &bases).await,
        Sample::Latency(urls) => probe_latency(urls, &bases).await,
    };
    let current_index = current.and_then(|c| bases.iter().position(|b| *b == c)).unwrap_or(0);
    let best = pick(&probes, current_index, START_MARGIN);
    log::info!("{}: {}.", mgr.profile_id(), reading(sample, &probes));
    if best != current_index {
        log::info!("{}: starting on {}, the fastest mirror.", mgr.profile_id(), url_host(&bases[best]));
        mgr.mirrors.move_to(best);
    }
}

// Picks what every mirror serves to time them with: a file big enough for a speed reading, else a few small ones.
fn probe_sample(files: &[Entry], bases: &[String]) -> Option<Sample> {
    sample_of(files.iter().filter_map(Entry::sample).filter(|(size, url)| *size > 0 && mirror_covers(url, bases)))
}

// Words the probe results for the log as speeds or as answer times, by what was timed.
fn reading(sample: &Sample, probes: &[Probe]) -> String {
    match sample {
        Sample::Speed(_) => format!("mirror speeds: {}", describe(probes)),
        Sample::Latency(_) => format!("small files only, mirror answer times: {}", describe_latency(probes)),
    }
}

// Probes the mirrors and saves each speed, forgetting the ones that failed.
async fn probe_mirrors(mgr: &GameDownloadManager, sample: &str, bases: &[String]) -> Vec<Probe> {
    let probes = probe(sample, bases).await;
    let mut ranking = mgr.mirror_ranking.0.lock();
    for probe in &probes {
        match probe.speed {
            Some(speed) => ranking.speeds.insert(probe.base.clone(), speed),
            None => ranking.speeds.remove(&probe.base),
        };
    }
    probes
}

// Watches download speed and moves to a faster mirror when the active one stays slow.
async fn watch_speed(mgr: &GameDownloadManager, sample: String) {
    let mut last_bytes = mgr.tracker.transfer_bytes().0;
    let mut slow_since: Option<Instant> = None;
    let mut last_switch: Option<Instant> = None;
    let mut ticker = tokio::time::interval(WATCH_INTERVAL);
    ticker.tick().await;
    loop {
        ticker.tick().await;
        if mgr.is_cancelled() {
            return;
        }
        let (bytes, total) = mgr.tracker.transfer_bytes();
        let rate = (bytes - last_bytes).max(0.0) / WATCH_INTERVAL.as_secs_f64();
        last_bytes = bytes;
        let bases = mgr.mirrors.bases();
        let active = mgr.mirrors.active_or_first();
        let (expected, switches) = {
            let ranking = mgr.mirror_ranking.0.lock();
            (active.as_ref().and_then(|a| ranking.speeds.get(a).copied()), ranking.speed_switches)
        };
        let (Some(expected), Some(active)) = (expected, active) else {
            return;
        };
        if switches >= MAX_SPEED_SWITCHES {
            return;
        }
        let interrupted = mgr.gate.is_stopped() || crate::backend::system::http::shared_transfer().outage.is_waiting();
        if interrupted || total - bytes < WATCH_MIN_LEFT || rate >= expected * SLOW_FRACTION {
            slow_since = None;
            continue;
        }
        let since = *slow_since.get_or_insert_with(Instant::now);
        let cooling = last_switch.is_some_and(|at| at.elapsed() < SWITCH_COOLDOWN);
        if since.elapsed() < SLOW_FOR || cooling {
            continue;
        }
        slow_since = None;
        last_switch = Some(Instant::now());
        log::info!(
            "{}: {} is down to {:.1} MB/s (it probed {:.1} MB/s), ranking the mirrors again.",
            mgr.profile_id(),
            url_host(&active),
            rate / 1_000_000.0,
            expected / 1_000_000.0
        );
        let probes = probe_mirrors(mgr, &sample, &bases).await;
        log::info!("{}: mirror speeds: {}.", mgr.profile_id(), describe(&probes));
        let current = bases.iter().position(|b| *b == active).unwrap_or(0);
        let best = pick(&probes, current, SWITCH_MARGIN);
        if best == current {
            continue;
        }
        log::warn!(
            "{}: switching the download from {} to {}, which ranks clearly faster.",
            mgr.profile_id(),
            url_host(&active),
            url_host(&bases[best])
        );
        mgr.mirror_ranking.0.lock().speed_switches += 1;
        mgr.mirrors.move_to(best);
        mgr.tracker.reset_speed_baseline();
        mgr.report_transfer();
    }
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use crate::backend::downloads::manifest::Hash;

    use super::*;

    // ------------ Download mirrors Tests ------------

    fn strings(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn extras_take_the_publisher_layout_and_never_repeat_a_host() {
        let publisher = strings(&["https://a.example.com/game/1.0", "https://b.example.com/game/1.0/"]);
        assert_eq!(
            expand(&publisher, &["https://c.example.com", "https://a.example.com"]),
            strings(&[
                "https://a.example.com/game/1.0",
                "https://b.example.com/game/1.0",
                "https://c.example.com/game/1.0"
            ])
        );
        assert!(expand(&[], &["https://c.example.com"]).is_empty());
    }

    #[test]
    fn every_profile_extra_mirror_is_a_plain_https_origin() {
        use crate::backend::library::game_profiles;
        for id in game_profiles::GAME_IDS {
            for extra in game_profiles::profile(id).extra_mirrors {
                let plain = extra.starts_with("https://") && url_origin(extra).as_deref() == Some(*extra);
                assert!(plain, "{id} lists {extra}, which is not a plain https origin");
            }
        }
    }

    #[test]
    fn pick_keeps_the_current_mirror_unless_another_is_clearly_faster() {
        let probe = |speed: Option<f64>| Probe { base: String::new(), speed };
        let probes = vec![probe(Some(10.0)), probe(Some(12.0)), probe(None)];
        assert_eq!(pick(&probes, 0, START_MARGIN), 0);
        let probes = vec![probe(Some(10.0)), probe(Some(30.0)), probe(None)];
        assert_eq!(pick(&probes, 0, START_MARGIN), 1);
        let probes = vec![probe(None), probe(Some(1.0))];
        assert_eq!(pick(&probes, 0, START_MARGIN), 1);
        let probes = vec![probe(None), probe(None)];
        assert_eq!(pick(&probes, 1, START_MARGIN), 1);
    }

    #[test]
    fn small_files_rank_mirrors_by_answer_time_and_never_feed_the_speed_watcher() {
        let urls = |sizes: &[u64]| -> Vec<(u64, String)> {
            sizes.iter().enumerate().map(|(i, size)| (*size, format!("https://a.example/f{i}"))).collect()
        };
        let big = sample_of(urls(&[10, PROBE_BYTES, 20]).into_iter());
        assert_eq!(big, Some(Sample::Speed("https://a.example/f1".to_string())));
        let small = sample_of(urls(&[10, 20, 30, 40, 50]).into_iter());
        let first_three = strings(&["https://a.example/f0", "https://a.example/f1", "https://a.example/f2"]);
        assert_eq!(small, Some(Sample::Latency(first_three)));
        assert_eq!(sample_of(std::iter::empty()), None);

        let quick = vec![
            Probe { base: "https://a.example".into(), speed: Some(1.0 / 0.300) },
            Probe { base: "https://b.example".into(), speed: Some(1.0 / 0.100) },
            Probe { base: "https://c.example".into(), speed: None },
        ];
        assert_eq!(pick(&quick, 0, START_MARGIN), 1, "the mirror that answers three times sooner wins");
        assert_eq!(describe_latency(&quick), "a.example 300 ms, b.example 100 ms, c.example failed");

        let entry = |size: u64| Entry::new("f", size, Hash::None, "https://a.example/f");
        assert!(mostly_big(&[entry(PROBE_BYTES * 4), entry(1), entry(2)]));
        let tiny: Vec<Entry> = std::iter::once(entry(PROBE_BYTES)).chain((0..9000).map(|_| entry(1000))).collect();
        assert!(!mostly_big(&tiny), "a job of mostly small files says nothing about a server's speed");
    }
}
