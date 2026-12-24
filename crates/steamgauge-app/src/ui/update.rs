use std::{path::PathBuf, sync::Mutex, time::Instant};

use serde::Serialize;
use steamgauge_core::{
    newer_version::{Asked, LATEST},
    self_update::Version,
};
use tauri::{AppHandle, Emitter as _, Manager as _};

use super::work::{EVERY, Meter, Work, left};
use crate::update::{self as updater, Folders, Step, Stop, Then};

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(super) enum Progress {
    Idle {
        why: Option<String>,
    },
    Downloading {
        done: f64,
        total: Option<f64>,
        rate: Option<f64>,
        left: Option<f64>,
    },
    Verifying,
    Installing,
    Failed {
        why: String,
        file: bool,
    },
}

#[derive(Debug, Default)]
pub(super) struct Updating {
    now: Mutex<Option<Progress>>,
    file: Mutex<Option<PathBuf>>,
}

impl Updating {
    fn set(&self, app: &AppHandle, progress: Progress) {
        *self
            .now
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(progress.clone());
        let _ = app.emit("update", progress);
    }

    fn current(&self) -> Option<Progress> {
        self.now
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

#[tauri::command(async)]
#[expect(
    clippy::needless_pass_by_value,
    reason = "tauri hands a command its arguments by value"
)]
pub(super) fn update_state(app: AppHandle) -> Progress {
    app.state::<Updating>()
        .current()
        .unwrap_or_else(|| Progress::Idle {
            why: updater::installed().err(),
        })
}

#[tauri::command(async)]
pub(super) fn update_now(app: AppHandle) {
    let updating = app.state::<Updating>();
    {
        let mut now = updating
            .now
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if matches!(
            *now,
            Some(Progress::Downloading { .. } | Progress::Verifying | Progress::Installing)
        ) {
            return;
        }
        *now = Some(Progress::Downloading {
            done: 0.0,
            total: None,
            rate: None,
            left: None,
        });
    };
    tauri::async_runtime::spawn(async move {
        let updating = app.state::<Updating>();
        if let Err(stop) = update(&app, &updating).await {
            let file = stop.file.is_some();
            *updating
                .file
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = stop.file;
            updating.set(
                &app,
                Progress::Failed {
                    why: stop.why,
                    file,
                },
            );
        }
    });
}

#[tauri::command(async)]
#[expect(
    clippy::needless_pass_by_value,
    reason = "tauri hands a command its arguments by value"
)]
pub(super) fn show_update_file(app: AppHandle) -> Result<(), String> {
    let file = app
        .state::<Updating>()
        .file
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
        .ok_or("no update has been downloaded")?;
    tauri_plugin_opener::reveal_item_in_dir(file).map_err(super::text)
}

fn folders(app: &AppHandle) -> Option<Folders> {
    app.path()
        .app_local_data_dir()
        .ok()
        .map(|local| Folders::under(&local))
}

pub(super) fn tidy(app: &AppHandle) {
    if let Some(folders) = folders(app) {
        let _ = std::fs::remove_dir_all(folders.download);
    }
}

async fn update(app: &AppHandle, updating: &Updating) -> Result<(), Stop> {
    let held_up = || app.state::<Work>().holds_up_an_update();
    if let Some(why) = held_up() {
        return Err(Stop::new(why));
    }
    let config = app.path().app_config_dir().map_err(Stop::new)?;
    let asked = Asked::load(&config).ask(LATEST, super::now_unix()).await;
    let _ = asked.save(&config);
    let release = asked
        .newer_than(env!("CARGO_PKG_VERSION"))
        .ok_or_else(|| Stop::new("no newer release is known"))?;
    let _ = app.emit("newer-version", &release);
    let version = Version::parse(&release.version).map_err(Stop::new)?;
    let folders = folders(app).ok_or_else(|| Stop::new("there is no folder to download into"))?;

    let mut meter = Meter::new("download", 0.0, Instant::now());
    let mut sent = Instant::now()
        .checked_sub(EVERY)
        .unwrap_or_else(Instant::now);
    let mut tell = |step: Step| match step {
        Step::Downloading { done, total } => {
            let (done, total) = (bytes(done), total.map(bytes));
            let now = Instant::now();
            let rate = meter.note("download", done, now);
            if now.duration_since(sent) >= EVERY || total == Some(done) {
                sent = now;
                updating.set(
                    app,
                    Progress::Downloading {
                        done,
                        total,
                        rate,
                        left: left(done, total, rate),
                    },
                );
            }
        }
        Step::Verifying => updating.set(app, Progress::Verifying),
        Step::Installing => updating.set(app, Progress::Installing),
    };
    match updater::run(&folders, &version, true, &held_up, &mut tell).await? {
        Then::Exit => app.exit(0),
        Then::Restart => app.restart(),
    }
    Ok(())
}

#[expect(
    clippy::cast_precision_loss,
    reason = "a byte count is shown, and a file of 2^53 bytes is not downloaded"
)]
const fn bytes(count: u64) -> f64 {
    count as f64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_byte_count_is_shown_as_the_number_it_is() {
        assert!((bytes(1_234_567) - 1_234_567.0).abs() < f64::EPSILON);
    }

    #[test]
    fn the_update_under_way_is_the_one_told() {
        let updating = Updating::default();
        assert_eq!(updating.current(), None);
        *updating.now.lock().unwrap() = Some(Progress::Verifying);
        assert_eq!(updating.current(), Some(Progress::Verifying));
    }
}
