use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{
        Arc, LazyLock, Mutex, PoisonError,
        atomic::{AtomicUsize, Ordering},
    },
    time::SystemTime,
};

use steamgauge_core::{embed, moves::Recent, read::ReadReport, report::CrawlFacts};
use tauri::AppHandle;

use super::{library_dir, read_report, storage::bytes_under};

const WORKERS: usize = 4;

#[derive(Debug)]
pub(super) struct Facts {
    pub app_id: u32,
    pub name: String,
    pub crawl: CrawlFacts,
    pub reading: Option<Arc<ReadReport>>,
    pub recent: Option<Recent>,
    pub stage: &'static str,
    pub bytes: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Stamp {
    snapshot: Option<PathBuf>,
    crawl: Option<SystemTime>,
    embeddings: Option<SystemTime>,
    reading: Option<SystemTime>,
}

#[derive(Debug)]
struct Entry {
    stamp: Stamp,
    facts: Option<Arc<Facts>>,
}

#[derive(Debug, Default)]
struct Held {
    dir: PathBuf,
    entries: HashMap<u32, Entry>,
    root_bytes: u64,
    #[cfg(test)]
    loads: usize,
}

pub(super) struct Library {
    pub games: Vec<Arc<Facts>>,
    pub bytes: u64,
}

static HELD: LazyLock<Mutex<Held>> = LazyLock::new(Mutex::default);

pub(super) fn library(dir: &Path) -> Library {
    HELD.lock()
        .unwrap_or_else(PoisonError::into_inner)
        .refresh(dir)
}

pub(super) fn game(dir: &Path, app_id: u32) -> Option<Arc<Facts>> {
    HELD.lock()
        .unwrap_or_else(PoisonError::into_inner)
        .refresh_one(dir, app_id)
}

pub(super) fn warm(app: &AppHandle) {
    let _ = library(&library_dir(app));
}

pub(super) fn refresh_game(app: &AppHandle, app_id: u32) {
    let _ = game(&library_dir(app), app_id);
}

fn modified(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path)
        .and_then(|found| found.modified())
        .ok()
}

fn stamp_of(dir: &Path, app_id: u32) -> Stamp {
    let Ok(snapshot) = embed::latest_snapshot(dir, app_id) else {
        return Stamp::default();
    };
    Stamp {
        crawl: modified(&snapshot.join("crawl.json")),
        embeddings: modified(&snapshot.join("embeddings.parquet")),
        reading: modified(&snapshot.join("reading.json")),
        snapshot: Some(snapshot),
    }
}

fn load(dir: &Path, app_id: u32, stamp: &Stamp) -> Option<Facts> {
    let snapshot = stamp.snapshot.as_deref()?;
    let crawl: CrawlFacts =
        serde_json::from_slice(&std::fs::read(snapshot.join("crawl.json")).ok()?).ok()?;
    let reading = read_report(snapshot).ok().map(Arc::new);
    let stage = if stamp.reading.is_some() {
        "read"
    } else if stamp.embeddings.is_some() {
        "embedded"
    } else {
        "crawled"
    };
    Some(Facts {
        app_id,
        name: crawl.title(),
        recent: reading.as_deref().and_then(steamgauge_core::moves::recent),
        bytes: bytes_under(&dir.join(format!("appid={app_id}"))),
        crawl,
        reading,
        stage,
    })
}

fn load_each(dir: &Path, stale: &[(u32, Stamp)]) -> Vec<(u32, Entry)> {
    let next = AtomicUsize::new(0);
    let done = Mutex::new(Vec::with_capacity(stale.len()));
    std::thread::scope(|scope| {
        for _ in 0..WORKERS.min(stale.len()) {
            scope.spawn(|| {
                while let Some((app_id, stamp)) = stale.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let entry = Entry {
                        stamp: stamp.clone(),
                        facts: load(dir, *app_id, stamp).map(Arc::new),
                    };
                    done.lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .push((*app_id, entry));
                }
            });
        }
    });
    done.into_inner().unwrap_or_else(PoisonError::into_inner)
}

fn listing(dir: &Path) -> (HashSet<u32>, u64) {
    let mut games = HashSet::new();
    let mut bytes = 0_u64;
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let app_id = entry
            .file_name()
            .to_str()
            .and_then(|name| name.strip_prefix("appid="))
            .and_then(|digits| digits.parse::<u32>().ok());
        match app_id {
            Some(app_id) => {
                games.insert(app_id);
            }
            None => {
                if entry.file_type().is_ok_and(|kind| !kind.is_dir()) {
                    bytes = bytes.saturating_add(entry.metadata().map_or(0, |found| found.len()));
                }
            }
        }
    }
    (games, bytes)
}

impl Held {
    fn follow(&mut self, dir: &Path) {
        if self.dir != dir {
            *self = Self {
                dir: dir.to_owned(),
                ..Self::default()
            };
        }
    }

    #[cfg(test)]
    const fn count(&mut self, loaded: usize) {
        self.loads += loaded;
    }

    fn reload(&mut self, dir: &Path, stale: &[(u32, Stamp)]) {
        #[cfg(test)]
        self.count(stale.len());
        self.entries.extend(load_each(dir, stale));
    }

    fn refresh(&mut self, dir: &Path) -> Library {
        self.follow(dir);
        let (ids, root_bytes) = listing(dir);
        self.root_bytes = root_bytes;
        self.entries.retain(|app_id, _| ids.contains(app_id));
        let stale: Vec<(u32, Stamp)> = ids
            .into_iter()
            .filter_map(|app_id| {
                let stamp = stamp_of(dir, app_id);
                self.entries
                    .get(&app_id)
                    .is_none_or(|held| held.stamp != stamp)
                    .then_some((app_id, stamp))
            })
            .collect();
        self.reload(dir, &stale);
        let mut games: Vec<Arc<Facts>> = self
            .entries
            .values()
            .filter_map(|entry| entry.facts.clone())
            .collect();
        games.sort_by_key(|facts| facts.name.to_lowercase());
        let bytes = games.iter().fold(self.root_bytes, |sum, facts| {
            sum.saturating_add(facts.bytes)
        });
        Library { games, bytes }
    }

    fn refresh_one(&mut self, dir: &Path, app_id: u32) -> Option<Arc<Facts>> {
        self.follow(dir);
        let stamp = stamp_of(dir, app_id);
        if self
            .entries
            .get(&app_id)
            .is_none_or(|held| held.stamp != stamp)
        {
            self.reload(dir, &[(app_id, stamp)]);
        }
        self.entries.get(&app_id)?.facts.clone()
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use steamgauge_stand_ins::tempdir::Dir;

    use super::*;

    fn crawled(dir: &Path, app_id: u32, name: &str) -> PathBuf {
        let snapshot = dir.join(format!("appid={app_id}/snapshot=5"));
        std::fs::create_dir_all(&snapshot).unwrap();
        std::fs::write(snapshot.join("shard-0000.parquet"), b"x").unwrap();
        std::fs::write(
            snapshot.join("crawl.json"),
            serde_json::json!({
                "app_id": app_id,
                "name": name,
                "review_score_desc": "Positive",
                "rows_unique": 10,
                "valve_total_reviews": 12,
                "valve_total_positive": 9,
                "valve_total_negative": 3,
                "snapshot_unix": 5,
                "shards": 1,
            })
            .to_string(),
        )
        .unwrap();
        snapshot
    }

    fn touched(path: &Path) {
        std::fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(SystemTime::now() + Duration::from_mins(1))
            .unwrap();
    }

    #[test]
    fn a_second_look_at_an_unchanged_library_reads_no_game() {
        let dir = Dir::new();
        crawled(dir.path(), 1, "Beta");
        crawled(dir.path(), 2, "alpha");
        let mut held = Held::default();
        let first = held.refresh(dir.path());
        assert_eq!(held.loads, 2);
        assert_eq!(
            first
                .games
                .iter()
                .map(|facts| facts.app_id)
                .collect::<Vec<_>>(),
            [2, 1]
        );
        let second = held.refresh(dir.path());
        assert_eq!(held.loads, 2);
        assert_eq!(second.bytes, first.bytes);
        assert!(held.refresh_one(dir.path(), 1).is_some());
        assert_eq!(held.loads, 2);
    }

    #[test]
    fn only_the_game_whose_files_changed_is_read_again() {
        let dir = Dir::new();
        let changed = crawled(dir.path(), 1, "Beta");
        crawled(dir.path(), 2, "Alpha");
        let mut held = Held::default();
        let before = held.refresh(dir.path());
        assert_eq!(before.games[1].stage, "crawled");

        std::fs::write(changed.join("embeddings.parquet"), b"x").unwrap();
        assert_eq!(held.refresh(dir.path()).games[1].stage, "embedded");
        std::fs::write(changed.join("reading.json"), b"{}").unwrap();
        let after = held.refresh(dir.path());
        assert_eq!(held.loads, 4);
        assert_eq!(after.games[1].stage, "read");

        touched(&changed.join("crawl.json"));
        held.refresh(dir.path());
        assert_eq!(held.loads, 5);
    }

    #[test]
    fn a_new_snapshot_a_new_game_and_a_removed_game_are_all_seen() {
        let dir = Dir::new();
        crawled(dir.path(), 1, "Beta");
        let mut held = Held::default();
        held.refresh(dir.path());

        let newer = dir.path().join("appid=1/snapshot=9");
        std::fs::create_dir_all(&newer).unwrap();
        std::fs::copy(
            dir.path().join("appid=1/snapshot=5/crawl.json"),
            newer.join("crawl.json"),
        )
        .unwrap();
        std::fs::write(newer.join("shard-0000.parquet"), b"x").unwrap();
        crawled(dir.path(), 2, "Alpha");
        assert_eq!(held.refresh(dir.path()).games.len(), 2);
        assert_eq!(held.loads, 3);

        std::fs::remove_dir_all(dir.path().join("appid=2")).unwrap();
        assert_eq!(held.refresh(dir.path()).games.len(), 1);
        assert_eq!(held.loads, 3);
    }

    #[test]
    fn the_bytes_on_disk_are_the_games_and_the_files_beside_them() {
        let dir = Dir::new();
        crawled(dir.path(), 1, "Beta");
        std::fs::write(dir.path().join("groups.json"), [0; 40]).unwrap();
        let mut held = Held::default();
        let library = held.refresh(dir.path());
        assert_eq!(library.bytes, bytes_under(dir.path()));
    }
}
