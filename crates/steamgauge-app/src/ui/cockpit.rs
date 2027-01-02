use std::{collections::HashMap, path::Path};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager as _};

use super::{
    library_dir, library_facts, read_report,
    settings::{Settings, UpdateWhen},
    text, work,
};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(super) struct SteamTotals {
    pub checked: i64,
    pub games: HashMap<u32, u64>,
}

const TOTALS_FILE: &str = "steam-totals.json";

impl SteamTotals {
    pub(super) fn load(dir: &Path) -> Self {
        std::fs::read(dir.join(TOTALS_FILE))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    pub(super) fn save(&self, dir: &Path) -> std::io::Result<()> {
        steamgauge_core::whole_file::write(
            &dir.join(TOTALS_FILE),
            &serde_json::to_vec_pretty(self)?,
        )
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(super) struct Releases {
    pub checked: i64,
    pub newest: HashMap<String, String>,
}

fn published() -> Vec<&'static str> {
    use steamgauge_core::search_models::{ENCODER, RERANKER};

    steamgauge_core::reader::SIZES
        .iter()
        .map(|size| size.published.repository)
        .chain([
            ENCODER.repository,
            RERANKER.repository,
            steamgauge_core::writer::WRITER.repository,
        ])
        .filter(|repository| !repository.is_empty())
        .collect()
}

fn releases_file(app: &AppHandle) -> Option<std::path::PathBuf> {
    app.path()
        .app_config_dir()
        .ok()
        .map(|dir| dir.join("releases.json"))
}

impl Releases {
    pub(super) async fn asked_again(self, hub: &str) -> Self {
        let mut answers = Vec::new();
        for repository in published() {
            if let Ok(tag) = steamgauge_core::model::newest_release(hub, repository).await {
                answers.push((repository.to_owned(), tag));
            }
        }
        self.told(answers, super::now_unix())
    }

    fn told(mut self, answers: Vec<(String, Option<String>)>, at: i64) -> Self {
        for (repository, tag) in answers {
            self.checked = at;
            match tag {
                Some(tag) => self.newest.insert(repository, tag),
                None => self.newest.remove(&repository),
            };
        }
        self
    }

    pub(super) fn load(app: &AppHandle) -> Self {
        releases_file(app)
            .and_then(|path| std::fs::read(path).ok())
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    pub(super) fn save(&self, app: &AppHandle) -> std::io::Result<()> {
        let Some(path) = releases_file(app) else {
            return Ok(());
        };
        self.save_to(&path)
    }

    fn save_to(&self, path: &Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        steamgauge_core::whole_file::write(path, &serde_json::to_vec_pretty(self)?)
    }

    fn newer(&self, repository: &str, pinned: &str) -> Option<String> {
        let newest = self.newest.get(repository)?;
        let (newest_number, pinned_number) = (
            steamgauge_core::model::release_number(newest)?,
            steamgauge_core::model::release_number(pinned)?,
        );
        (newest_number > pinned_number).then(|| newest.clone())
    }
}

/// The groups a person sorts their games into.
#[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema, PartialEq, Eq)]
pub(super) struct Groups {
    pub groups: Vec<Group>,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, PartialEq, Eq)]
pub(super) struct Group {
    pub name: String,
    pub app_ids: Vec<u32>,
}

const GROUPS_FILE: &str = "groups.json";

impl Groups {
    fn load(dir: &Path) -> Self {
        std::fs::read(dir.join(GROUPS_FILE))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    fn tidied(self) -> Self {
        let mut seen = std::collections::HashSet::new();
        let groups = self
            .groups
            .into_iter()
            .filter_map(|group| {
                let name = group.name.trim().to_owned();
                if name.is_empty() || !seen.insert(name.to_lowercase()) {
                    return None;
                }
                let mut app_ids = group.app_ids;
                app_ids.sort_unstable();
                app_ids.dedup();
                Some(Group { name, app_ids })
            })
            .collect();
        Self { groups }
    }
}

pub(super) fn drop_from_groups(dir: &Path, app_id: u32) -> std::io::Result<()> {
    let mut groups = Groups::load(dir);
    let before = groups.clone();
    for group in &mut groups.groups {
        group.app_ids.retain(|&id| id != app_id);
    }
    if groups == before {
        return Ok(());
    }
    let bytes = serde_json::to_vec_pretty(&groups.tidied()).map_err(std::io::Error::other)?;
    steamgauge_core::whole_file::write(&dir.join(GROUPS_FILE), &bytes)
}

#[derive(Debug, Clone, Serialize)]
pub(super) struct Read {
    pub language: Option<String>,
    pub reviews: u64,
    pub claims: u64,
    pub current: bool,
    pub reader: String,
    pub recommended: Option<f64>,
}

#[derive(Debug, Clone, Serialize)]
pub(super) struct Row {
    pub app_id: u32,
    pub name: String,
    pub reviews: u64,
    pub valve_total: u64,
    pub coverage: Option<f64>,
    pub verdict: String,
    pub recommended: Option<f64>,
    pub downloaded: i64,
    pub updated: Option<i64>,
    pub new_on_steam: Option<u64>,
    pub read: Option<Read>,
    pub recent: Option<steamgauge_core::moves::Recent>,
    pub groups: Vec<String>,
    #[serde(skip)]
    pub report: Option<std::sync::Arc<steamgauge_core::read::ReadReport>>,
}

fn reader_run(settings: &Settings) -> Option<String> {
    let size = work::reader_here(settings);
    run_of(
        size,
        &size.home(),
        &steamgauge_core::model::default_cache_dir(),
    )
}

fn run_of(size: &steamgauge_core::reader::Size, home: &Path, cache: &Path) -> Option<String> {
    if size.published.is_pinned() && home == cache.join(size.dir) {
        return Some(size.published.run_id.to_owned());
    }
    run_in(home)
}

fn run_in(home: &Path) -> Option<String> {
    steamgauge_core::reader::Provenance::load(home)
        .ok()
        .map(|provenance| provenance.run_id)
}

#[expect(
    clippy::cast_precision_loss,
    reason = "review counts are far below 2^53"
)]
fn share(part: u64, whole: u64) -> Option<f64> {
    (whole > 0).then_some(part as f64 / whole as f64)
}

pub(super) fn rows(app: &AppHandle) -> Vec<Row> {
    rows_of(app, &library_facts::library(&library_dir(app)))
}

fn rows_of(app: &AppHandle, library: &library_facts::Library) -> Vec<Row> {
    let dir = library_dir(app);
    let settings = Settings::load(app);
    let current = reader_run(&settings);
    let totals = SteamTotals::load(&dir);
    let groups = Groups::load(&dir);
    library
        .games
        .iter()
        .map(|facts| {
            let reading = facts.reading.as_deref();
            Row {
                app_id: facts.app_id,
                name: facts.name.clone(),
                reviews: facts.crawl.rows_unique,
                valve_total: facts.crawl.valve_total_reviews,
                coverage: facts.crawl.coverage,
                verdict: facts.crawl.review_score_desc.clone(),
                recommended: share(
                    facts.crawl.valve_total_positive,
                    facts.crawl.valve_total_reviews,
                ),
                downloaded: facts.crawl.snapshot_unix,
                updated: facts.crawl.swept_unix,
                new_on_steam: totals
                    .games
                    .get(&facts.app_id)
                    .map(|now| now.saturating_sub(facts.crawl.valve_total_reviews)),
                recent: facts.recent.clone(),
                read: reading.map(|reading| Read {
                    current: current.as_deref() == Some(reading.read_with.as_str()),
                    reader: reading.reader.clone(),
                    recommended: share(reading.positive, reading.reviews),
                    language: reading.language.clone(),
                    reviews: reading.reviews,
                    claims: reading.claims,
                }),
                report: facts.reading.clone(),
                groups: groups
                    .groups
                    .iter()
                    .filter(|group| group.app_ids.contains(&facts.app_id))
                    .map(|group| group.name.clone())
                    .collect(),
            }
        })
        .collect()
}

#[tauri::command]
pub(super) async fn games(app: AppHandle) -> Result<Vec<Row>, String> {
    tauri::async_runtime::spawn_blocking(move || rows(&app))
        .await
        .map_err(text)
}

#[tauri::command(async)]
#[expect(
    clippy::needless_pass_by_value,
    reason = "tauri hands a command its arguments by value"
)]
pub(super) fn groups(app: AppHandle) -> Groups {
    Groups::load(&library_dir(&app))
}

#[tauri::command(async)]
#[expect(
    clippy::needless_pass_by_value,
    reason = "tauri hands a command its arguments by value"
)]
pub(super) fn save_groups(app: AppHandle, groups: Groups) -> Result<Groups, String> {
    write_groups(&library_dir(&app), groups).map_err(text)
}

fn write_groups(dir: &Path, groups: Groups) -> std::io::Result<Groups> {
    std::fs::create_dir_all(dir)?;
    let groups = groups.tidied();
    steamgauge_core::whole_file::write(
        &dir.join(GROUPS_FILE),
        &serde_json::to_vec_pretty(&groups)?,
    )?;
    Ok(groups)
}

#[derive(Debug, Clone, Serialize)]
pub(super) struct Named {
    pub app_id: u32,
    pub name: String,
}

#[derive(Debug, Clone, Serialize)]
pub(super) struct GameMove {
    pub app_id: u32,
    pub name: String,
    pub from: String,
    pub to: String,
    pub since: String,
    #[serde(flatten)]
    pub moved: steamgauge_core::moves::Move,
}

#[derive(Debug, Clone, Serialize)]
pub(super) struct GameShift {
    pub app_id: u32,
    pub name: String,
    pub from: String,
    pub to: String,
    pub since: String,
    pub shift: steamgauge_core::moves::Shift,
}

#[derive(Debug, Clone, Serialize)]
pub(super) struct NewOnSteam {
    pub app_id: u32,
    pub name: String,
    pub new: u64,
}

#[derive(Debug, Clone, Serialize)]
pub(super) struct ModelState {
    pub name: String,
    pub key: &'static str,
    pub role: String,
    pub here: bool,
    pub bytes_left: u64,
    pub release: Option<&'static str>,
    pub newer: Option<String>,
    pub used: bool,
}

#[derive(Debug, Clone, Serialize)]
pub(super) struct Machine {
    pub card: Option<String>,
    pub card_bytes: Option<u64>,
    pub reaches_card: bool,
    pub on_processor: bool,
    pub reader: &'static str,
    pub gpu_share: f64,
    pub models: Vec<ModelState>,
    pub releases_checked: i64,
}

const fn nothing_to_fetch(left: u64) -> bool {
    left == 0
}

fn machine(app: &AppHandle) -> Machine {
    use steamgauge_core::{
        reader::{SIZES, on_the_processor},
        search_models::{ENCODER, RERANKER},
    };

    let settings = Settings::load(app);
    let card = steamgauge_core::card::largest();
    let reaches = steamgauge_core::model::REACHES_A_CARD;
    let reader = work::reader_here(&settings);
    let releases = Releases::load(app);
    let release = |pinned: &'static str| (!pinned.is_empty()).then_some(pinned);
    let cache = steamgauge_core::model::default_cache_dir();
    let mut models: Vec<ModelState> = SIZES
        .iter()
        .map(|size| {
            let home = size.home();
            ModelState {
                name: super::settings::reader_name(size),
                key: size.name,
                role: super::settings::reader_role(size),
                here: size.here(&home),
                bytes_left: size.left_to_fetch(&home),
                release: release(size.published.release),
                newer: releases.newer(size.published.repository, size.published.release),
                used: size.name == reader.name,
            }
        })
        .collect();
    models.extend(
        [
            (ENCODER, "finds what was said in other words"),
            (RERANKER, "orders search results by meaning"),
        ]
        .map(|(model, role)| ModelState {
            name: format!("SteamGauge {}", model.name.replace('-', " ")),
            key: model.name,
            role: role.to_owned(),
            here: nothing_to_fetch(model.bytes_left(&cache)),
            bytes_left: model.bytes_left(&cache),
            release: release(model.release),
            newer: releases.newer(model.repository, model.release),
            used: true,
        }),
    );
    let writer = steamgauge_core::writer::WRITER;
    models.push(ModelState {
        name: "SteamGauge writer".to_owned(),
        key: writer.name,
        role: "writes what stands out about a game".to_owned(),
        here: nothing_to_fetch(writer.bytes_left(&cache)),
        bytes_left: writer.bytes_left(&cache),
        release: release(writer.release),
        newer: releases.newer(writer.repository, writer.release),
        used: steamgauge_core::writer::Choice::load(&library_dir(app)).write,
    });
    Machine {
        card: steamgauge_core::card::name(),
        card_bytes: card.map(|card| card.bytes),
        reaches_card: reaches,
        on_processor: on_the_processor(card, reaches),
        reader: reader.name,
        gpu_share: settings.gpu_share,
        models,
        releases_checked: releases.checked,
    }
}

#[derive(Debug, Clone, Serialize)]
pub(super) struct Overview {
    pub games: usize,
    pub read: usize,
    pub reviews: u64,
    pub claims: u64,
    pub disk_bytes: u64,
    pub library: String,
    pub not_read: Vec<Named>,
    pub older_reader: Vec<Named>,
    pub new_on_steam: Vec<NewOnSteam>,
    pub checked: i64,
    pub moves: Vec<GameMove>,
    pub moves_total: usize,
    pub recommended: Vec<GameShift>,
    pub since: super::since::Lately,
    pub machine: Machine,
    pub jobs: Vec<work::Job>,
}

const MOVES_SHOWN: usize = 12;

fn biggest(mut moves: Vec<GameMove>) -> (Vec<GameMove>, usize) {
    moves.sort_by(|left, right| {
        right
            .moved
            .shift
            .z
            .abs()
            .total_cmp(&left.moved.shift.z.abs())
    });
    let total = moves.len();
    moves.truncate(MOVES_SHOWN);
    (moves, total)
}

fn overview_of(app: &AppHandle) -> Overview {
    let library = library_facts::library(&library_dir(app));
    let rows = rows_of(app, &library);
    let named = |row: &Row| Named {
        app_id: row.app_id,
        name: row.name.clone(),
    };
    let moves: Vec<GameMove> = rows
        .iter()
        .filter_map(|row| row.recent.as_ref().map(|recent| (row, recent)))
        .flat_map(|(row, recent)| {
            recent.moves.iter().map(move |moved| GameMove {
                app_id: row.app_id,
                name: row.name.clone(),
                from: recent.from.clone(),
                to: recent.to.clone(),
                since: recent.since.clone(),
                moved: moved.clone(),
            })
        })
        .collect();
    let (moves, moves_total) = biggest(moves);
    let mut recommended: Vec<GameShift> = rows
        .iter()
        .filter_map(|row| {
            let recent = row.recent.as_ref()?;
            let shift = recent
                .recommended
                .filter(steamgauge_core::moves::Shift::clear)?;
            Some(GameShift {
                app_id: row.app_id,
                name: row.name.clone(),
                from: recent.from.clone(),
                to: recent.to.clone(),
                since: recent.since.clone(),
                shift,
            })
        })
        .collect();
    recommended.sort_by(|left, right| right.shift.z.abs().total_cmp(&left.shift.z.abs()));
    let mut new_on_steam: Vec<NewOnSteam> = rows
        .iter()
        .filter_map(|row| {
            Some(NewOnSteam {
                app_id: row.app_id,
                name: row.name.clone(),
                new: row.new_on_steam.filter(|new| *new > 0)?,
            })
        })
        .collect();
    new_on_steam.sort_by_key(|game| std::cmp::Reverse(game.new));
    Overview {
        games: rows.len(),
        read: rows.iter().filter(|row| row.read.is_some()).count(),
        reviews: rows.iter().map(|row| row.reviews).sum(),
        claims: rows
            .iter()
            .filter_map(|row| row.read.as_ref().map(|read| read.claims))
            .sum(),
        disk_bytes: library.bytes,
        library: library_dir(app).display().to_string(),
        not_read: rows
            .iter()
            .filter(|row| row.read.is_none())
            .map(named)
            .collect(),
        older_reader: rows
            .iter()
            .filter(|row| row.read.as_ref().is_some_and(|read| !read.current))
            .map(named)
            .collect(),
        new_on_steam,
        checked: SteamTotals::load(&library_dir(app)).checked,
        moves,
        moves_total,
        recommended,
        since: super::since::lately(app, &rows),
        machine: machine(app),
        jobs: app.state::<work::Work>().jobs(),
    }
}

#[tauri::command]
pub(super) async fn overview(app: AppHandle) -> Result<Overview, String> {
    tauri::async_runtime::spawn_blocking(move || overview_of(&app))
        .await
        .map_err(text)
}

pub(super) const LOOK_AGAIN_EVERY: std::time::Duration = std::time::Duration::from_mins(10);

pub(super) fn check_when_due(app: &AppHandle) {
    let dir = library_dir(app);
    let settings = Settings::load(app);
    if settings.check_steam
        && super::now_unix() - SteamTotals::load(&dir).checked
            > i64::from(settings.check_every_hours) * 60 * 60
        && !super::shelf(&dir).games.is_empty()
    {
        app.state::<work::Work>()
            .queue_background(app, work::Task::Check);
    }
}

pub(super) const fn due(held: u64, new: u64, when: UpdateWhen) -> bool {
    new > 0
        && match when {
            UpdateWhen::AnyNew => true,
            UpdateWhen::Hundredth => new >= held / 100,
        }
}

pub(super) fn keep_up_to_date(app: &AppHandle) {
    let settings = Settings::load(app);
    if !(settings.check_steam && settings.keep_up_to_date) {
        return;
    }
    let dir = library_dir(app);
    let totals = SteamTotals::load(&dir);
    let work = app.state::<work::Work>();
    for game in super::shelf(&dir).games {
        let new = totals
            .games
            .get(&game.app_id)
            .map_or(0, |now| now.saturating_sub(game.valve_total));
        if due(game.reviews, new, settings.update_when) {
            work.queue_background(
                app,
                work::Task::Update {
                    app_id: game.app_id,
                },
            );
        }
    }
}

#[tauri::command(async)]
#[expect(
    clippy::needless_pass_by_value,
    reason = "tauri hands a command its arguments by value"
)]
pub(super) fn queue_reads(app: AppHandle, app_ids: Vec<u32>) -> Vec<u64> {
    let dir = library_dir(&app);
    let first = Settings::load(&app).language;
    let work = app.state::<work::Work>();
    app_ids
        .into_iter()
        .map(|app_id| {
            let language = library_facts::game(&dir, app_id)
                .and_then(|facts| {
                    facts
                        .reading
                        .as_ref()
                        .map(|reading| reading.language.clone())
                })
                .unwrap_or_else(|| first.clone());
            work.queue(&app, work::Task::Read { app_id, language }, None)
        })
        .collect()
}

#[tauri::command(async)]
#[expect(
    clippy::needless_pass_by_value,
    reason = "tauri hands a command its arguments by value"
)]
pub(super) fn queue_updates(app: AppHandle, app_ids: Option<Vec<u32>>) -> Vec<u64> {
    let app_ids = app_ids.unwrap_or_else(|| {
        super::shelf(&library_dir(&app))
            .games
            .into_iter()
            .map(|game| game.app_id)
            .collect()
    });
    let work = app.state::<work::Work>();
    app_ids
        .into_iter()
        .map(|app_id| work.queue(&app, work::Task::Update { app_id }, None))
        .collect()
}

#[derive(Debug, Clone, Serialize)]
pub(super) struct Compared {
    pub app_id: u32,
    pub name: String,
    pub reviews: u64,
    pub language: Option<String>,
    pub recommended: Option<f64>,
    pub subjects: Vec<steamgauge_core::read::SubjectCount>,
}

#[tauri::command]
pub(super) async fn compare(app: AppHandle, app_ids: Vec<u32>) -> Result<Vec<Compared>, String> {
    tauri::async_runtime::spawn_blocking(move || compared(&library_dir(&app), app_ids))
        .await
        .map_err(text)?
}

fn compared(dir: &Path, app_ids: Vec<u32>) -> Result<Vec<Compared>, String> {
    app_ids
        .into_iter()
        .map(|app_id| {
            let said = |said| work::of_game(dir, app_id, said);
            let snapshot = steamgauge_core::embed::latest_snapshot(dir, app_id)
                .map_err(text)
                .map_err(said)?;
            let reading = read_report(&snapshot).map_err(said)?;
            let facts = steamgauge_core::report::crawl_facts(dir, app_id).map_err(text)?;
            Ok(Compared {
                app_id,
                name: facts.title(),
                reviews: reading.reviews,
                language: reading.language.clone(),
                recommended: share(reading.positive, reading.reviews),
                subjects: reading.subjects,
            })
        })
        .collect()
}

#[derive(Debug, Clone, Serialize)]
pub(super) struct GroupReading {
    pub name: String,
    pub games: Vec<Compared>,
    pub unread: Vec<Named>,
    pub subjects: Vec<steamgauge_core::group::Across>,
}

#[tauri::command]
pub(super) async fn group_reading(app: AppHandle, name: String) -> Result<GroupReading, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let dir = library_dir(&app);
        let group = Groups::load(&dir)
            .groups
            .into_iter()
            .find(|group| group.name == name)
            .ok_or_else(|| format!("no group is called {name}"))?;
        let mut read = Vec::new();
        let mut unread = Vec::new();
        for app_id in group.app_ids {
            let name = steamgauge_core::report::crawl_facts(&dir, app_id)
                .map_or_else(|_| format!("App {app_id}"), |facts| facts.title());
            let reading = steamgauge_core::embed::latest_snapshot(&dir, app_id)
                .ok()
                .and_then(|snapshot| read_report(&snapshot).ok());
            match reading {
                Some(reading) => read.push((name, reading)),
                None => unread.push(Named { app_id, name }),
            }
        }
        let counted: Vec<steamgauge_core::group::Counted<'_>> = read
            .iter()
            .map(|(_, reading)| steamgauge_core::group::Counted {
                app_id: reading.app_id,
                reviews: reading.reviews,
                subjects: &reading.subjects,
            })
            .collect();
        let subjects = steamgauge_core::group::across(&counted);
        let games = read
            .iter()
            .map(|(name, reading)| Compared {
                app_id: reading.app_id,
                name: name.clone(),
                reviews: reading.reviews,
                language: reading.language.clone(),
                recommended: share(reading.positive, reading.reviews),
                subjects: Vec::new(),
            })
            .collect();
        Ok(GroupReading {
            name: group.name,
            games,
            unread,
            subjects,
        })
    })
    .await
    .map_err(text)?
}

#[tauri::command]
pub(super) async fn export_report(
    app: AppHandle,
    app_ids: Vec<u32>,
) -> Result<Option<u64>, String> {
    if app_ids.is_empty() {
        return Err("choose at least one game to report on".to_owned());
    }
    let dir = library_dir(&app);
    let suggested = match app_ids.as_slice() {
        [one] => steamgauge_core::report::crawl_facts(&dir, *one)
            .map_or_else(|_| format!("app-{one}"), |facts| facts.title()),
        several => format!(
            "{} games compared",
            steamgauge_core::figure_text::thousands(several.len() as u64)
        ),
    };
    let mut asking = rfd::AsyncFileDialog::new()
        .set_title("Save the report")
        .add_filter("Web page", &["html"])
        .set_file_name(format!("{} - SteamGauge.html", file_safe(&suggested)));
    if let Some(window) = app.get_webview_window("main") {
        asking = asking.set_parent(&window);
    }
    let Some(chosen) = asking.save_file().await else {
        return Ok(None);
    };
    let to = chosen.path().to_path_buf();
    let name = if app_ids.len() == 1 {
        None
    } else {
        Some(format!(
            "Report on {} games",
            steamgauge_core::figure_text::thousands(app_ids.len() as u64)
        ))
    };
    Ok(Some(app.state::<work::Work>().queue(
        &app,
        work::Task::Export { app_ids, to },
        name,
    )))
}

pub(super) fn file_safe(name: &str) -> String {
    let kept: String = name
        .chars()
        .filter(|c| {
            !matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') && !c.is_control()
        })
        .collect();
    let trimmed = kept.trim().trim_end_matches('.').to_owned();
    if trimmed.is_empty() {
        "report".to_owned()
    } else {
        trimmed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_comparison_names_the_game_that_is_missing_something() {
        let dir = steamgauge_stand_ins::tempdir::Dir::new();
        let snapshot = dir.path().join("appid=4000000021").join("snapshot=1");
        std::fs::create_dir_all(&snapshot).unwrap();
        std::fs::write(snapshot.join("shard-0000.parquet"), b"x").unwrap();
        let why = |app_id| compared(dir.path(), vec![app_id]).unwrap_err();
        assert_eq!(
            why(4_000_000_021),
            "App 4000000021 has not been read yet. Read it first."
        );
        assert_eq!(
            why(4_000_000_022),
            "App 4000000022's reviews are not downloaded yet. Download them first."
        );
    }

    #[test]
    fn the_subjects_that_moved_are_all_counted_though_only_the_biggest_are_sent() {
        let moved = (1..=20)
            .map(|at| GameMove {
                app_id: at,
                name: String::new(),
                from: String::new(),
                to: String::new(),
                since: String::new(),
                moved: steamgauge_core::moves::Move {
                    subject: "bugs",
                    label: "Bugs",
                    side: steamgauge_core::moves::Side::Complaint,
                    shift: steamgauge_core::moves::Shift {
                        before: 0.1,
                        recent: 0.2,
                        before_reviews: 300,
                        recent_reviews: 100,
                        z: -f64::from(at),
                    },
                },
            })
            .collect();
        let (sent, total) = biggest(moved);
        assert_eq!(total, 20);
        assert_eq!(sent.len(), MOVES_SHOWN);
        assert_eq!(sent[0].app_id, 20);
    }

    #[test]
    fn a_model_is_on_this_computer_only_when_nothing_is_left_to_fetch() {
        assert!(nothing_to_fetch(0));
        assert!(!nothing_to_fetch(1));
    }

    fn scratch(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("steamgauge-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[tokio::test]
    async fn a_question_nobody_answered_leaves_the_releases_known_before() {
        let before = || Releases {
            checked: 7,
            newest: HashMap::from([
                ("owner/reader".to_owned(), "v2".to_owned()),
                ("owner/writer".to_owned(), "v1".to_owned()),
            ]),
        };
        let silent = steamgauge_stand_ins::stand_in::Server::new(|_| {
            steamgauge_stand_ins::stand_in::Answer::status(503)
        });
        let unanswered = before().asked_again(&silent.origin()).await;
        assert_eq!(
            (unanswered.checked, unanswered.newest),
            (7, before().newest)
        );

        let answered = before().told(vec![("owner/reader".to_owned(), Some("v3".to_owned()))], 90);
        assert_eq!(answered.checked, 90);
        assert_eq!(answered.newest["owner/reader"], "v3");
        assert_eq!(answered.newest["owner/writer"], "v1");
    }

    #[test]
    fn releases_are_kept_in_a_folder_made_for_them_and_read_back() {
        let dir = scratch("releases");
        let file = dir.join("config").join("releases.json");
        let releases = Releases {
            checked: 7,
            newest: HashMap::from([("owner/model".to_owned(), "v2".to_owned())]),
        };
        releases.save_to(&file).unwrap();
        let kept: Releases = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        assert_eq!((kept.checked, kept.newest), (7, releases.newest));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn groups_are_kept_tidied_and_given_back_as_kept() {
        let dir = scratch("groups-kept");
        let kept = write_groups(
            &dir,
            Groups {
                groups: vec![
                    Group {
                        name: " Tried ".to_owned(),
                        app_ids: vec![9, 3, 9],
                    },
                    Group {
                        name: "tried".to_owned(),
                        app_ids: vec![1],
                    },
                ],
            },
        )
        .unwrap();
        let tidied = Groups {
            groups: vec![Group {
                name: "Tried".to_owned(),
                app_ids: vec![3, 9],
            }],
        };
        assert_eq!(kept, tidied);
        assert_eq!(Groups::load(&dir), tidied);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_removed_game_leaves_every_group() {
        let dir = scratch("groups-dropped");
        let group = |name: &str, app_ids: Vec<u32>| Group {
            name: name.to_owned(),
            app_ids,
        };
        write_groups(
            &dir,
            Groups {
                groups: vec![group("Tried", vec![3, 9]), group("Liked", vec![9])],
            },
        )
        .unwrap();
        drop_from_groups(&dir, 9).unwrap();
        assert_eq!(
            Groups::load(&dir),
            Groups {
                groups: vec![group("Tried", vec![3]), group("Liked", vec![])],
            }
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn totals_that_cannot_be_written_whole_leave_the_ones_before() {
        let dir = std::env::temp_dir().join(format!("steamgauge-totals-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let before = SteamTotals {
            checked: 5,
            games: HashMap::from([(7, 100)]),
        };
        before.save(&dir).unwrap();
        let file = dir.join(TOTALS_FILE);
        let held = std::fs::read(&file).unwrap();
        std::fs::create_dir(steamgauge_core::whole_file::beside(&file)).unwrap();
        let after = SteamTotals {
            checked: 9,
            games: HashMap::new(),
        };

        assert!(after.save(&dir).is_err());
        assert_eq!(std::fs::read(&file).unwrap(), held);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn groups_keep_one_of_each_name_and_each_game_once() {
        let tidied = Groups {
            groups: vec![
                Group {
                    name: "  Rivals ".to_owned(),
                    app_ids: vec![3, 1, 3],
                },
                Group {
                    name: "rivals".to_owned(),
                    app_ids: vec![9],
                },
                Group {
                    name: "   ".to_owned(),
                    app_ids: vec![2],
                },
            ],
        }
        .tidied();
        assert_eq!(
            tidied.groups,
            vec![Group {
                name: "Rivals".to_owned(),
                app_ids: vec![1, 3],
            }]
        );
    }

    #[test]
    fn a_newer_release_is_one_numbered_past_the_pin() {
        let releases = Releases {
            checked: 0,
            newest: HashMap::from([("someone/reader".to_owned(), "v3".to_owned())]),
        };
        assert_eq!(
            releases.newer("someone/reader", "v2"),
            Some("v3".to_owned())
        );
        assert_eq!(releases.newer("someone/reader", "v3"), None);
        assert_eq!(
            releases.newer("someone/reader", ""),
            None,
            "nothing pinned, nothing newer"
        );
        assert_eq!(releases.newer("someone/else", "v1"), None);
    }

    #[test]
    fn a_game_is_brought_up_to_date_once_steam_has_a_hundredth_more() {
        let due = |held, new| due(held, new, UpdateWhen::Hundredth);
        assert!(!due(0, 0));
        assert!(!due(50_000, 0));
        assert!(due(0, 1));
        assert!(
            due(150, 1),
            "a small game is kept up to date review by review"
        );
        assert!(!due(50_000, 499));
        assert!(due(50_000, 500));
        assert!(due(50_000, 4_000));
    }

    #[test]
    fn asked_to_take_any_new_review_a_game_is_brought_up_to_date_for_one() {
        assert!(due(50_000, 1, UpdateWhen::AnyNew));
        assert!(!due(50_000, 0, UpdateWhen::AnyNew));
    }

    #[test]
    fn a_name_becomes_a_file_name_on_every_system() {
        assert_eq!(file_safe("Half-Life: Alyx"), "Half-Life Alyx");
        assert_eq!(file_safe("What?*"), "What");
        assert_eq!(file_safe("..."), "report");
    }

    #[test]
    fn the_totals_kept_for_a_library_are_read_back_and_none_kept_is_none_counted() {
        let dir = scratch("totals-back");
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(SteamTotals::load(&dir).checked, 0);
        SteamTotals {
            checked: 5,
            games: HashMap::from([(7, 100)]),
        }
        .save(&dir)
        .unwrap();
        let kept = SteamTotals::load(&dir);
        assert_eq!((kept.checked, kept.games), (5, HashMap::from([(7, 100)])));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn every_published_model_repository_is_asked_after_and_no_empty_one() {
        use steamgauge_core::search_models::{ENCODER, RERANKER};

        let asked = published();
        assert!(asked.iter().all(|repository| !repository.is_empty()));
        for repository in steamgauge_core::reader::SIZES
            .iter()
            .map(|size| size.published.repository)
            .chain([
                ENCODER.repository,
                RERANKER.repository,
                steamgauge_core::writer::WRITER.repository,
            ])
            .filter(|repository| !repository.is_empty())
        {
            assert!(asked.contains(&repository), "{repository}");
        }
        assert!(
            asked.contains(&steamgauge_core::reader::SIZES[0].published.repository),
            "the smallest reader is published"
        );
    }

    #[test]
    fn the_run_of_the_reader_in_a_folder_is_its_run_id_and_a_folder_without_one_has_none() {
        let dir = scratch("run-in");
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(run_in(&dir), None);
        std::fs::write(
            dir.join("reader.json"),
            serde_json::json!({
                "subjects": [], "threshold": 0.5, "max_tokens": 8, "context": false,
                "mark": false, "prefix": false, "headset_marker": false, "trained_from": "",
                "data_fingerprint": "", "lines_fingerprint": "", "run_id": "run-7", "name": "n",
            })
            .to_string(),
        )
        .unwrap();
        assert_eq!(run_in(&dir).as_deref(), Some("run-7"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_app_folders_reader_is_compared_by_the_pinned_run_and_another_folders_by_its_own() {
        let size = &steamgauge_core::reader::SIZES[0];
        let cache = scratch("run-of");
        let own = cache.join(size.dir);
        std::fs::create_dir_all(&own).unwrap();
        assert_eq!(
            run_of(size, &own, &cache).as_deref(),
            Some(size.published.run_id)
        );
        let elsewhere = cache.join("elsewhere");
        std::fs::create_dir_all(&elsewhere).unwrap();
        assert_eq!(run_of(size, &elsewhere, &cache), None);
        let _ = std::fs::remove_dir_all(cache);
    }

    #[test]
    fn a_share_is_the_part_over_the_whole_and_nothing_where_there_is_no_whole() {
        let close = |share: Option<f64>, to: f64| (share.unwrap() - to).abs() < 1e-12;
        assert!(close(share(1, 4), 0.25));
        assert!(close(share(3, 4), 0.75));
        assert!(close(share(4, 4), 1.0));
        assert!(close(share(0, 5), 0.0));
        assert_eq!(share(3, 0), None);
        assert_eq!(share(0, 0), None);
    }
}
