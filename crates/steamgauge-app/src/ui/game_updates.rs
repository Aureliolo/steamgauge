use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::SystemTime,
};

use serde::Serialize;
use steamgauge_core::{
    before_after::{self, Around, Dated},
    embed, updates,
    who::SEGMENTS,
};
use tauri::AppHandle;

use super::{library_dir, read_report, text};

#[derive(Debug, Clone, Serialize)]
pub(super) struct UpdateOut {
    gid: String,
    title: String,
    posted: i64,
    link: String,
    month: String,
    through: f64,
}

#[derive(Debug, Clone, Serialize)]
pub(super) struct GameUpdates {
    asked: Option<i64>,
    updates: Vec<UpdateOut>,
    window_days: i64,
    enough: u64,
}

#[tauri::command(async)]
#[expect(
    clippy::needless_pass_by_value,
    reason = "tauri hands a command its arguments by value"
)]
pub(super) fn game_updates(app: AppHandle, app_id: u32) -> GameUpdates {
    let kept = updates::kept(&library_dir(&app), app_id);
    GameUpdates {
        asked: kept.as_ref().map(|kept| kept.asked),
        updates: kept
            .map_or_default(|kept| kept.updates())
            .into_iter()
            .map(|update| UpdateOut {
                month: steamgauge_core::time::year_month(update.posted),
                through: before_after::through_month(update.posted),
                gid: update.gid,
                title: update.title,
                posted: update.posted,
                link: update.link,
            })
            .collect(),
        window_days: before_after::WINDOW_DAYS,
        enough: before_after::ENOUGH,
    }
}

type Walked = (PathBuf, Option<SystemTime>, Arc<[Dated]>);

static WALKED: Mutex<Option<Walked>> = Mutex::new(None);

fn dated(snapshot: &Path, language: Option<&str>) -> Result<Arc<[Dated]>, String> {
    let reading = snapshot.join("reading.json");
    let written = std::fs::metadata(&reading)
        .and_then(|found| found.modified())
        .ok();
    let mut walked = WALKED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some((path, when, reviews)) = walked.as_ref()
        && *path == reading
        && *when == written
    {
        return Ok(Arc::clone(reviews));
    }
    let reviews: Arc<[Dated]> = before_after::dated_reviews(snapshot, language)
        .map_err(text)?
        .into();
    *walked = Some((reading, written, Arc::clone(&reviews)));
    Ok(reviews)
}

#[tauri::command]
pub(super) async fn before_after(
    app: AppHandle,
    app_id: u32,
    gid: String,
    kind: Option<String>,
) -> Result<Around, String> {
    let dir = library_dir(&app);
    tauri::async_runtime::spawn_blocking(move || {
        let snapshot = embed::latest_snapshot(&dir, app_id).map_err(text)?;
        let reading = read_report(&snapshot)?;
        let all = updates::kept(&dir, app_id).map_or_default(|kept| kept.updates());
        let update = all
            .iter()
            .find(|update| update.gid == gid)
            .ok_or_else(|| format!("no update {gid} is kept for app {app_id}"))?;
        let reviews = dated(&snapshot, reading.language.as_deref())?;
        let held = before_after::held_until(&reading, &reviews);
        Ok(match kind.filter(|kind| !kind.is_empty()) {
            None => before_after::around(update, &reviews, held, &all),
            Some(kind) => {
                let at = SEGMENTS
                    .iter()
                    .position(|segment| segment.id == kind)
                    .ok_or_else(|| format!("no kind of reviewer is called {kind}"))?;
                let theirs = before_after::written_by(&reviews, at);
                before_after::around(update, &theirs, held, &all)
            }
        })
    })
    .await
    .map_err(text)?
}

#[cfg(test)]
mod tests {
    use super::*;

    static TURN: Mutex<()> = Mutex::new(());

    fn kept_walk(
        kept_for: impl FnOnce(&Path) -> (PathBuf, Option<SystemTime>),
    ) -> (steamgauge_stand_ins::tempdir::Dir, Arc<[Dated]>) {
        let dir = steamgauge_stand_ins::tempdir::Dir::new();
        std::fs::write(dir.path().join("reading.json"), "{}").unwrap();
        let held: Arc<[Dated]> = Vec::new().into();
        let (path, when) = kept_for(dir.path());
        *WALKED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            Some((path, when, Arc::clone(&held)));
        (dir, held)
    }

    fn written(snapshot: &Path) -> Option<SystemTime> {
        std::fs::metadata(snapshot.join("reading.json"))
            .unwrap()
            .modified()
            .ok()
    }

    fn served_from_the_kept_walk(
        kept_for: impl FnOnce(&Path) -> (PathBuf, Option<SystemTime>),
    ) -> bool {
        let _turn = TURN
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (dir, held) = kept_walk(kept_for);
        dated(dir.path(), None).is_ok_and(|walk| Arc::ptr_eq(&walk, &held))
    }

    #[test]
    fn a_game_asked_again_with_its_reading_unchanged_is_not_walked_again() {
        assert!(served_from_the_kept_walk(|snapshot| (
            snapshot.join("reading.json"),
            written(snapshot)
        )));
    }

    #[test]
    fn a_game_whose_reading_was_written_since_is_walked_again() {
        assert!(!served_from_the_kept_walk(|snapshot| (
            snapshot.join("reading.json"),
            Some(SystemTime::UNIX_EPOCH)
        )));
    }

    #[test]
    fn another_game_is_walked_rather_than_served_from_the_last() {
        assert!(!served_from_the_kept_walk(|snapshot| (
            snapshot.join("elsewhere.json"),
            written(snapshot)
        )));
    }
}
