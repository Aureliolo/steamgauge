//! The window.
//!
//! A thin front for the core the pipeline runs: a command here may read the library, start a stage
//! and report. It may not decide anything a number depends on.

mod cockpit;
mod current_format;
mod data_export;
mod game_updates;
mod kept;
mod mcp;
mod mcp_http;
mod newer;
mod settings;
mod since;
mod storage;
mod update;
mod who;
mod work;

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};

use serde::Serialize;
use steamgauge_core::{
    DEFAULT_PACE, Listing, SteamClient, embed, reading_time::ReadingTimes, report,
};
use tauri::{AppHandle, Manager as _};

use kept::Kept;

use current_format::library_dir;

fn text(error: impl std::fmt::Display) -> String {
    error.to_string()
}

fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| {
            i64::try_from(since.as_secs()).unwrap_or(i64::MAX)
        })
}

#[derive(Debug, Clone, Serialize)]
struct Game {
    app_id: u32,
    name: String,
    reviews: u64,
    valve_total: u64,
    coverage: Option<f64>,
    verdict: String,
    snapshot: i64,
    stage: &'static str,
}

#[derive(Debug, Clone, Serialize)]
struct Shelf {
    path: String,
    games: Vec<Game>,
}

#[derive(Debug, Clone, Serialize)]
struct Found {
    app_id: u32,
    name: String,
    reviews: u64,
    positive: u64,
    negative: u64,
    verdict: String,
    /// Lets the window offer to continue a crawl rather than silently start one that resumes.
    held: bool,
}

/// Named after what exists on disk, since an interrupted stage leaves the previous one intact.
fn stage_of(dir: &Path, app_id: u32) -> &'static str {
    let Ok(snapshot) = embed::latest_snapshot(dir, app_id) else {
        return "crawled";
    };
    if snapshot.join("reading.json").exists() {
        "read"
    } else if snapshot.join("embeddings.parquet").exists() {
        "embedded"
    } else {
        "crawled"
    }
}

fn shelf(dir: &Path) -> Shelf {
    let mut games = Vec::new();
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let Some(app_id) = entry
                .file_name()
                .to_str()
                .and_then(|name| name.strip_prefix("appid="))
                .and_then(|digits| digits.parse::<u32>().ok())
            else {
                continue;
            };
            let Ok(facts) = report::crawl_facts(dir, app_id) else {
                continue;
            };
            games.push(Game {
                app_id,
                name: facts.title(),
                reviews: facts.rows_unique,
                valve_total: facts.valve_total_reviews,
                coverage: facts.coverage,
                verdict: facts.review_score_desc.clone(),
                snapshot: facts.snapshot_unix,
                stage: stage_of(dir, app_id),
            });
        }
    }
    games.sort_by_key(|game| game.name.to_lowercase());
    Shelf {
        path: dir.display().to_string(),
        games,
    }
}

#[tauri::command]
#[expect(
    clippy::needless_pass_by_value,
    reason = "tauri hands a command its arguments by value"
)]
fn library(app: AppHandle) -> Shelf {
    shelf(&library_dir(&app))
}

#[tauri::command]
async fn look_up(app: AppHandle, app_id: u32) -> Result<Found, String> {
    // A search waits seconds, not the half hour a crawl will: whoever typed the id would rather
    // hear that Steam is refusing than watch the box wait.
    let client = SteamClient::new(DEFAULT_PACE)
        .map_err(text)?
        .with_patience(Duration::from_secs(30));
    let summary = client.summary(app_id).await.map_err(text)?;
    let held = embed::latest_snapshot(&library_dir(&app), app_id).is_ok();
    Ok(Found {
        app_id,
        name: client.name(app_id).await.unwrap_or_default(),
        reviews: summary.total_reviews,
        positive: summary.total_positive,
        negative: summary.total_negative,
        verdict: summary.review_score_desc,
        held,
    })
}

/// One shared client, so a library's worth of pictures and a typed search keep one pace.
fn store() -> Result<&'static SteamClient, String> {
    static STORE: OnceLock<SteamClient> = OnceLock::new();
    if let Some(client) = STORE.get() {
        return Ok(client);
    }
    let client = SteamClient::new(DEFAULT_PACE)
        .map_err(text)?
        .with_patience(Duration::from_secs(30));
    Ok(STORE.get_or_init(|| client))
}

#[tauri::command]
async fn find_games(words: String) -> Result<Vec<Listing>, String> {
    store()?.search(&words).await.map_err(text)
}

const ART_RETRY: Duration = Duration::from_hours(24 * 7);

/// Cached in the cache folder after the first fetch. An empty file means the store had none, and
/// is asked again after a week.
#[tauri::command]
async fn art(app: AppHandle, app_id: u32) -> Result<tauri::ipc::Response, String> {
    art_bytes(&app, app_id).await.map(tauri::ipc::Response::new)
}

async fn art_bytes(app: &AppHandle, app_id: u32) -> Result<Vec<u8>, String> {
    let folder = app.path().app_cache_dir().map_err(text)?.join("art");
    let kept = folder.join(app_id.to_string());
    if let Ok(found) = std::fs::metadata(&kept) {
        if found.len() > 0 {
            return std::fs::read(&kept).map_err(text);
        }
        let recent = found
            .modified()
            .ok()
            .and_then(|when| when.elapsed().ok())
            .is_some_and(|since| since < ART_RETRY);
        if recent {
            return Err(format!("the store has no picture of app {app_id}"));
        }
    }
    let picture = store()?.header_art(app_id).await;
    std::fs::create_dir_all(&folder).map_err(text)?;
    steamgauge_core::whole_file::write(&kept, picture.as_deref().unwrap_or_default())
        .map_err(text)?;
    picture.ok_or_else(|| format!("the store has no picture of app {app_id}"))
}

#[derive(Debug, Clone, Serialize)]
struct ReaderChoice {
    name: &'static str,
    /// Known only where some size has been read here in the language asked for, and a game is named.
    seconds: Option<f64>,
    /// Relative to the fastest size, and known before anything has been read here.
    times: f64,
}

#[derive(Debug, Clone, Serialize)]
struct ReadOffer {
    reader: &'static str,
    download_bytes: u64,
    published: bool,
    here: bool,
    /// The sizes to choose from, smallest first. Empty where a card is reached, because the card
    /// decides.
    choices: Vec<ReaderChoice>,
}

#[tauri::command]
#[expect(
    clippy::needless_pass_by_value,
    reason = "tauri hands a command its arguments by value"
)]
fn read_offer(
    app: AppHandle,
    app_id: Option<u32>,
    language: Option<String>,
) -> Result<ReadOffer, String> {
    use steamgauge_core::reader::{SIZES, on_the_processor};

    let dir = library_dir(&app);
    let size = work::reader_here(&settings::Settings::load(&app));
    let home = size.home();
    let published = size.published.is_pinned();
    let choices = if on_the_processor(
        steamgauge_core::card::largest(),
        steamgauge_core::model::REACHES_A_CARD,
    ) {
        let reviews = app_id
            .map(|app_id| report::crawl_facts(&dir, app_id).map(|facts| facts.rows_unique))
            .transpose()
            .map_err(text)?;
        let times = ReadingTimes::load(&dir);
        let fastest = SIZES[0].processor_seconds;
        SIZES
            .iter()
            .map(|size| ReaderChoice {
                name: size.name,
                seconds: reviews
                    .and_then(|reviews| times.seconds(size, language.as_deref(), reviews)),
                times: size.processor_seconds / fastest,
            })
            .collect()
    } else {
        Vec::new()
    };
    Ok(ReadOffer {
        reader: size.name,
        download_bytes: size.left_to_fetch(&home),
        published,
        here: size.here(&home),
        choices,
    })
}

#[derive(Debug, Clone, Serialize)]
struct Subject {
    id: String,
    label: String,
    reviews: u64,
    rate: Option<f64>,
    praised: u64,
    criticised: u64,
    mixed: u64,
    claims: u64,
    top_rate: Option<f64>,
    bias: Option<f64>,
    positive: Option<f64>,
    /// Present only where this game has labels and the model finds the subject better than chance.
    corrected: Option<f64>,
    /// A subject the model misses most of has a rate that is a floor, which the window marks.
    found: Option<f64>,
    /// Empty where nothing stands out, which is what a thin side shows.
    praised_terms: Vec<steamgauge_core::said::Term>,
    criticised_terms: Vec<steamgauge_core::said::Term>,
}

#[derive(Debug, Clone, Serialize)]
struct Measured {
    answered: u64,
    declined: u64,
    agreement: Option<f64>,
    low: Option<f64>,
    high: Option<f64>,
    /// Labelled claims with no claim in the download: cut differently by this build, or their
    /// review edited or removed. The figure beside them is over fewer claims than the set holds.
    unjoined: u64,
}

#[derive(Debug, Clone, Serialize)]
struct Reading {
    app_id: u32,
    name: String,
    reviews: u64,
    corpus_reviews: u64,
    language: Option<String>,
    claims: u64,
    unclassified_claims: u64,
    silent_reviews: u64,
    top_of_the_pile: u64,
    positive_baseline: Option<f64>,
    model: String,
    threshold: f32,
    /// What stands out, as the writer put it from the themes: `None` where it has not written
    /// for these themes, empty where it wrote nothing the themes bear out.
    paragraph: Option<String>,
    /// Needs the game prepared for search by meaning.
    themes: Option<SaidMost>,
    /// Lets the window say the counts describe the corpus as it was.
    swept_since: Option<i64>,
    subjects: Vec<Subject>,
    measured: Option<Measured>,
    /// True when this game's labels are in the model's weights, so it is not measured.
    learned: bool,
    /// The model's record on games it never saw, so the window can say what the rates of a game
    /// without labels are worth.
    held_out: Option<steamgauge_core::reader::HeldOut>,
    /// Fewer than two and there is no line to draw.
    months: Vec<MonthOut>,
    /// Over the whole capture rather than the counted language.
    languages: Vec<Language>,
    who: who::Overview,
}

#[derive(Debug, Clone, Serialize)]
struct SaidMost {
    praise: Vec<ThemeOut>,
    complaint: Vec<ThemeOut>,
}

#[derive(Debug, Clone, Serialize)]
struct ThemeOut {
    subject: &'static str,
    subject_label: &'static str,
    /// How `claims_behind` names it.
    theme: usize,
    label: String,
    /// The claim nearest its centre, where it says more than the label does.
    quote: Option<String>,
    reviews: u64,
    /// Of the reviews the reading counted.
    share: Option<f64>,
    also_in: Vec<&'static str>,
}

/// A point said under a handful of subjects is a pattern, past that the names are a list nobody
/// reads.
const ALSO_IN_SHOWN: usize = 3;

fn said_most(snapshot: &Path, reviews: u64) -> Option<SaidMost> {
    let found = steamgauge_core::themes::Themes::load(snapshot)?;
    let row = |id: &str| steamgauge_core::SHEET.iter().find(|row| row.id == id);
    let side = |side: &str| {
        found
            .ranked(side)
            .into_iter()
            .filter_map(|ranked| {
                let subject = row(ranked.subject)?;
                let said = ranked.said;
                Some(ThemeOut {
                    subject: subject.id,
                    subject_label: subject.label,
                    theme: ranked.theme,
                    quote: (said.quote.text != said.label).then(|| said.quote.text.clone()),
                    label: said.label.clone(),
                    reviews: said.reviews,
                    share: share_of(said.reviews, reviews),
                    also_in: said
                        .also_in
                        .iter()
                        .filter_map(|place| row(&place.subject).map(|other| other.label))
                        .take(ALSO_IN_SHOWN)
                        .collect(),
                })
            })
            .collect()
    };
    Some(SaidMost {
        praise: side("praise"),
        complaint: side("complaint"),
    })
}

#[derive(Debug, Clone, Serialize)]
struct MonthOut {
    /// `2024-02`, which sorts.
    label: String,
    /// `February 2024`, which reads.
    name: String,
    reviews: u64,
    /// Share recommending the game, or none for a month too small to carry a rate.
    positive: Option<f64>,
}

#[derive(Debug, Clone, Serialize)]
struct Language {
    name: String,
    reviews: u64,
    share: Option<f64>,
}

#[expect(
    clippy::cast_precision_loss,
    reason = "review counts are far below 2^53"
)]
fn share_of(part: u64, whole: u64) -> Option<f64> {
    (whole > 0).then(|| part as f64 / whole as f64)
}

fn subject_row(
    found: &steamgauge_core::read::ReadReport,
    subject: &steamgauge_core::read::SubjectCount,
    agreement: Option<&steamgauge_core::ClaimAgreement>,
) -> Subject {
    let rate = share_of(subject.mention_reviews, found.reviews);
    let top_rate = share_of(subject.top_mention_reviews, found.top_helpful);
    let said = found.said.iter().find(|said| said.subject == subject.id);
    Subject {
        id: subject.id.clone(),
        label: subject.label.clone(),
        reviews: subject.mention_reviews,
        rate,
        praised: subject.praised,
        criticised: subject.criticised,
        mixed: subject.mixed,
        claims: subject.claims,
        top_rate,
        bias: match (rate, top_rate) {
            (Some(overall), Some(top)) if overall > 0.0 => Some(top / overall),
            _ => None,
        },
        positive: share_of(subject.positive_mentions, subject.mention_reviews),
        corrected: corrected_share(agreement, &subject.id, subject.claims, found.claims),
        found: agreement.and_then(|measured| measured.found(&subject.id)),
        praised_terms: said.map_or_default(|said| said.praised.clone()),
        criticised_terms: said.map_or_default(|said| said.criticised.clone()),
    }
}

/// Needs labels enough to correct by, and a model that finds the subject better than chance.
fn corrected_share(
    agreement: Option<&steamgauge_core::ClaimAgreement>,
    subject: &str,
    claims: u64,
    of_claims: u64,
) -> Option<f64> {
    agreement?.corrected_share(subject, claims, of_claims)
}

/// A game the reader trained on would only recite its labels, so only a game it did not train on
/// gets an agreement. Without one the window says it cannot tell how often the model is wrong.
fn measurement(dir: &Path, app_id: u32) -> (bool, Option<steamgauge_core::ClaimAgreement>) {
    let reference = steamgauge_core::claimset::default_reference_dir(app_id);
    let labelled = reference.join("labels.json").is_file();
    measured(labelled, app_id, || {
        steamgauge_core::measure::agreement(dir, app_id, &reference).ok()
    })
}

fn measured<T>(
    labelled: bool,
    app_id: u32,
    agree: impl FnOnce() -> Option<T>,
) -> (bool, Option<T>) {
    let learned = labelled
        && steamgauge_core::measure::role(app_id, steamgauge_core::measure::SPLIT_SEED)
            == steamgauge_core::measure::Role::Train;
    let agreement = (labelled && !learned).then(agree).flatten();
    (learned, agreement)
}

fn read_report(snapshot: &Path) -> Result<steamgauge_core::read::ReadReport, String> {
    steamgauge_core::read::ReadReport::load(snapshot).map_err(|error| match error {
        steamgauge_core::Error::NoClassifications { .. } => {
            "this game has not been read yet; run the reading pass first".to_owned()
        }
        other => text(other),
    })
}

#[tauri::command]
#[expect(
    clippy::needless_pass_by_value,
    reason = "tauri hands a command its arguments by value"
)]
fn reading(app: AppHandle, app_id: u32) -> Result<Reading, String> {
    let dir = library_dir(&app);
    let snapshot = embed::latest_snapshot(&dir, app_id).map_err(text)?;
    let found = read_report(&snapshot)?;
    let facts = report::crawl_facts(&dir, app_id).map_err(text)?;

    let (learned, agreement) = measurement(&dir, app_id);
    let subjects = found
        .subjects
        .iter()
        .map(|subject| subject_row(&found, subject, agreement.as_ref()))
        .collect();

    let measured = agreement.as_ref().map(|found| {
        let interval = found.interval();
        Measured {
            answered: found.answered,
            declined: found.declined,
            agreement: found.rate(),
            low: interval.map(|(low, _)| low),
            high: interval.map(|(_, high)| high),
            unjoined: found.unjoined,
        }
    });

    Ok(Reading {
        app_id,
        name: facts.title(),
        reviews: found.reviews,
        corpus_reviews: found.corpus_reviews,
        language: found.language.clone(),
        claims: found.claims,
        unclassified_claims: found.unclassified_claims,
        silent_reviews: found.silent_reviews,
        top_of_the_pile: found.top_helpful,
        positive_baseline: share_of(found.positive, found.reviews),
        model: found.model.clone(),
        threshold: found.threshold,
        paragraph: steamgauge_core::writer::Paragraph::load(&snapshot).map(|written| written.text),
        themes: said_most(&snapshot, found.reviews),
        swept_since: facts
            .swept_unix
            .filter(|swept| found.captured_unix < *swept),
        subjects,
        measured,
        learned,
        held_out: found.held_out,
        months: found
            .months
            .iter()
            .map(|month| MonthOut {
                label: month.label.clone(),
                name: steamgauge_core::time::month_name(&month.label),
                reviews: month.reviews,
                positive: month.positive_share_if_enough(),
            })
            .collect(),
        languages: found
            .languages
            .iter()
            .map(|(name, reviews)| Language {
                name: name.clone(),
                reviews: *reviews,
                share: share_of(*reviews, found.corpus_reviews),
            })
            .collect(),
        who: who::overview(&found),
    })
}

/// Carries no polarity or confidence, because the reader that counts the table never classified
/// these reviews under the subject.
#[derive(Debug, Clone, Serialize)]
struct Quoted {
    review_id: String,
    voted_up: bool,
    votes_up: u32,
    created: i64,
    language: String,
    url: Option<String>,
    review: String,
}

#[derive(Debug, Clone, Serialize)]
struct InducedOut {
    id: String,
    label: String,
    description: String,
    refines: Option<String>,
    /// Can be more than are quoted.
    found_in: usize,
    reviews: Vec<Quoted>,
}

/// Separate from the reading because it walks the capture for the quoted reviews, and a game is
/// selected far more often than this is read.
#[tauri::command]
#[expect(
    clippy::needless_pass_by_value,
    reason = "tauri hands a command its arguments by value"
)]
fn induced(app: AppHandle, app_id: u32) -> Result<Vec<InducedOut>, String> {
    let dir = library_dir(&app);
    let snapshot = embed::latest_snapshot(&dir, app_id).map_err(text)?;
    let found = report::induced_for(
        &steamgauge_core::induced::default_path(app_id),
        &snapshot,
        report::DEFAULT_EXAMPLES,
    )
    .map_err(text)?;
    Ok(found
        .into_iter()
        .map(|evidence| InducedOut {
            refines: evidence.subject.refines.as_deref().and_then(|id| {
                steamgauge_core::SHEET
                    .iter()
                    .find(|category| category.id == id)
                    .map(|category| category.label.to_owned())
            }),
            found_in: evidence.subject.evidence.len(),
            id: evidence.subject.id,
            label: evidence.subject.label,
            description: evidence.subject.description,
            reviews: evidence
                .reviews
                .into_iter()
                .map(|review| Quoted {
                    url: (!review.author_steamid.is_empty()).then(|| {
                        format!(
                            "https://steamcommunity.com/profiles/{}/recommended/{app_id}/",
                            review.author_steamid
                        )
                    }),
                    review_id: review.id,
                    voted_up: review.voted_up,
                    votes_up: review.votes_up,
                    created: review.created,
                    language: review.language,
                    review: review.text,
                })
                .collect(),
        })
        .collect())
}

#[derive(Debug, Clone, Serialize)]
struct Evidence {
    review_id: String,
    claim: String,
    polarity: String,
    confidence: f32,
    voted_up: bool,
    votes_up: u32,
    created: i64,
    language: String,
    url: Option<String>,
    review: String,
}

#[derive(Debug, Clone, Serialize)]
struct ClaimsBehind {
    subject: String,
    total: u64,
    from: usize,
    claims: Vec<Evidence>,
}

type Wanted = (String, steamgauge_core::claims::Span, String, f32);

type Filed = (steamgauge_core::claims::Span, String, f32);

/// Off the window's thread, because a term or a kind of reviewer is found by walking the whole
/// capture, and a window that stops answering for that long is a window a person force-quits.
#[tauri::command]
#[expect(
    clippy::too_many_arguments,
    reason = "a tauri command takes the window's arguments one by one"
)]
async fn claims_behind(
    app: AppHandle,
    app_id: u32,
    subject: String,
    side: Option<String>,
    term: Option<String>,
    who: Option<String>,
    theme: Option<usize>,
    from: usize,
    count: usize,
) -> Result<ClaimsBehind, String> {
    let dir = library_dir(&app);
    tauri::async_runtime::spawn_blocking(move || {
        let snapshot = embed::latest_snapshot(&dir, app_id).map_err(text)?;
        let _ = read_report(&snapshot)?;
        let only = who
            .as_deref()
            .map(|kind| who::written_by(&snapshot, kind))
            .transpose()?;
        let within = theme
            .map(|theme| theme_members(&snapshot, &subject, side.as_deref(), theme))
            .transpose()?;
        let narrowed = Narrowed {
            subject: &subject,
            side: side.as_deref(),
            only: only.as_ref(),
            within: within.as_ref(),
        };

        let (total, wanted) = match term
            .as_deref()
            .map(str::trim)
            .filter(|term| !term.is_empty())
        {
            Some(term) => claims_using(&snapshot, &narrowed, term, from, count),
            None => claims_under(&snapshot, &narrowed, from, count),
        }
        .map_err(text)?;

        Ok(ClaimsBehind {
            subject,
            total,
            from,
            claims: evidence(&snapshot, app_id, wanted)?,
        })
    })
    .await
    .map_err(text)?
}

fn evidence(snapshot: &Path, app_id: u32, wanted: Vec<Wanted>) -> Result<Vec<Evidence>, String> {
    let ids: std::collections::HashSet<String> =
        wanted.iter().map(|(id, _, _, _)| id.clone()).collect();
    let fetched = steamgauge_core::capture::reviews_for(snapshot, &ids).map_err(text)?;

    Ok(wanted
        .into_iter()
        .filter_map(|(id, at, polarity, confidence)| {
            let review = fetched.get(&id)?;
            let claim = review.text.get(at.0 as usize..at.1 as usize)?.to_owned();
            let url = (!review.author_steamid.is_empty()).then(|| {
                format!(
                    "https://steamcommunity.com/profiles/{}/recommended/{app_id}/",
                    review.author_steamid
                )
            });
            Some(Evidence {
                review_id: id,
                claim,
                polarity,
                confidence,
                voted_up: review.voted_up,
                votes_up: review.votes_up,
                created: review.created,
                language: review.language.clone(),
                url,
                review: review.text.clone(),
            })
        })
        .collect())
}

#[derive(Debug, Clone, Serialize)]
struct SaidUnder {
    /// `declined` for the claims the reader put no subject on.
    id: &'static str,
    label: &'static str,
    claims: u64,
}

#[derive(Debug, Clone, Serialize)]
struct Searched {
    query: String,
    reviews: u64,
    /// Of the reviews the reading counted, like every other rate on the page.
    share: Option<f64>,
    claims: u64,
    praise: u64,
    complaint: u64,
    neutral: u64,
    subjects: Vec<SaidUnder>,
    forms: Vec<(String, u64)>,
    narrowed: u64,
    from: usize,
    page: Vec<Evidence>,
}

/// `side` and `subject` narrow the page and nothing else: the counts are always of every claim that
/// says it.
#[tauri::command]
#[expect(
    clippy::too_many_arguments,
    reason = "tauri hands a command its arguments one by one"
)]
async fn search_game(
    app: AppHandle,
    last: tauri::State<'_, LastSearch>,
    app_id: u32,
    query: String,
    side: Option<String>,
    subject: Option<String>,
    from: usize,
    count: usize,
) -> Result<Searched, String> {
    use steamgauge_core::search::{Narrow, Phrase};

    let phrase = Phrase::new(&query).ok_or_else(|| "type a word to look for".to_owned())?;
    let dir = library_dir(&app);
    let last = Arc::clone(&last.0);
    tauri::async_runtime::spawn_blocking(move || {
        let snapshot = embed::latest_snapshot(&dir, app_id).map_err(text)?;
        let report = read_report(&snapshot)?;
        let said = words_found(&last, &snapshot, &phrase)?;

        let narrow = Narrow {
            side: side.as_deref(),
            subject: subject.as_deref(),
        };
        let (narrowed, page) = said.page(narrow, from, count);
        let wanted = page
            .into_iter()
            .map(|hit| {
                (
                    hit.review_id.to_string(),
                    hit.at,
                    hit.polarity.to_owned(),
                    hit.confidence,
                )
            })
            .collect();
        Ok(Searched {
            query,
            reviews: said.reviews,
            share: share_of(said.reviews, report.reviews),
            claims: said.claims,
            praise: said.praise,
            complaint: said.complaint,
            neutral: said.neutral,
            subjects: said
                .subjects
                .iter()
                .map(|&(id, claims)| SaidUnder {
                    id,
                    label: steamgauge_core::taxonomy::SHEET
                        .iter()
                        .find(|row| row.id == id)
                        .map_or("No subject the reader would name", |row| row.label),
                    claims,
                })
                .collect(),
            forms: said.forms.clone(),
            narrowed,
            from,
            page: evidence(&snapshot, app_id, wanted)?,
        })
    })
    .await
    .map_err(text)?
}

/// Holds the readings file's time, so a game read again since is searched again.
type ReadingsKey = (PathBuf, Option<std::time::SystemTime>);

type SearchKey = (ReadingsKey, steamgauge_core::search::Phrase);

/// One of each, not a history. Loading readings is most of a search, and a search is asked again as
/// pages turn, but a game's every hit for a common word is tens of megabytes.
#[derive(Default)]
struct Searching {
    readings: Option<(ReadingsKey, Arc<steamgauge_core::search::Readings>)>,
    said: Option<(SearchKey, Arc<steamgauge_core::search::Said>)>,
}

#[derive(Default)]
struct LastSearch(Arc<Mutex<Searching>>);

/// Holds the lock while searching. The words and the meaning are asked at once and the meaning
/// leaves out what the words found, so whichever comes second waits for the first one's search.
fn words_found(
    last: &Mutex<Searching>,
    snapshot: &Path,
    phrase: &steamgauge_core::search::Phrase,
) -> Result<Arc<steamgauge_core::search::Said>, String> {
    use steamgauge_core::search::{Readings, search};

    let mut held = last.lock().map_err(text)?;
    let game: ReadingsKey = (
        snapshot.to_path_buf(),
        std::fs::metadata(snapshot.join("readings.parquet"))
            .and_then(|file| file.modified())
            .ok(),
    );
    let key: SearchKey = (game.clone(), phrase.clone());
    if let Some((asked, said)) = &held.said
        && *asked == key
    {
        return Ok(Arc::clone(said));
    }
    let readings = match &held.readings {
        Some((loaded, readings)) if *loaded == game => Arc::clone(readings),
        _ => {
            let readings = Arc::new(Readings::load(snapshot).map_err(text)?);
            held.readings = Some((game, Arc::clone(&readings)));
            readings
        }
    };
    let said = Arc::new(search(snapshot, &readings, phrase).map_err(text)?);
    held.said = Some((key, Arc::clone(&said)));
    Ok(said)
}

/// Each takes seconds to load, which a search or a queue of games would otherwise spend every time.
#[derive(Default)]
struct Models {
    encoder: Kept<steamgauge_core::search_models::SearchEncoder>,
    reranker: Kept<steamgauge_core::search_models::SearchReranker>,
    reader: Kept<steamgauge_core::reader::ClaimReader>,
}

impl Models {
    fn let_go_if_idle(&self) {
        self.encoder.let_go_if_idle();
        self.reranker.let_go_if_idle();
        self.reader.let_go_if_idle();
    }

    /// Waits for whoever is using one, so the next use loads what a fetch just put on disk.
    fn let_go_of_search(&self) {
        self.encoder.let_go();
        self.reranker.let_go();
    }

    fn let_go(&self) {
        self.let_go_of_search();
        self.reader.let_go();
    }
}

fn meaning_on_card() -> bool {
    !steamgauge_core::reader::on_the_processor(
        steamgauge_core::card::largest(),
        steamgauge_core::model::REACHES_A_CARD,
    )
}

#[derive(Debug, Clone, Serialize)]
struct MeaningOffer {
    status: steamgauge_core::meaning::Status,
    on_card: bool,
    seconds: f64,
    disk_bytes: u64,
    download_bytes: u64,
    every_game: bool,
    job: Option<u64>,
    /// `prepare` on a card, where it is minutes. `wait` on a processor, where it is hours.
    recommended: &'static str,
}

#[tauri::command]
#[expect(
    clippy::needless_pass_by_value,
    reason = "tauri hands a command its arguments by value"
)]
fn meaning_offer(
    app: AppHandle,
    work: tauri::State<'_, work::Work>,
    app_id: u32,
) -> Result<MeaningOffer, String> {
    use steamgauge_core::{
        meaning::{BYTES_PER_CLAIM, Choice, Times, held, status},
        search_models::{ENCODER, RERANKER},
    };

    let dir = library_dir(&app);
    let snapshot = embed::latest_snapshot(&dir, app_id).map_err(text)?;
    let report = read_report(&snapshot)?;
    let on_card = meaning_on_card();
    let left = report.claims.saturating_sub(held(&snapshot).0);
    let cache = steamgauge_core::model::default_cache_dir();
    Ok(MeaningOffer {
        status: status(&snapshot),
        on_card,
        seconds: Times::load(&dir).estimate(on_card, left),
        disk_bytes: left.saturating_mul(BYTES_PER_CLAIM),
        download_bytes: ENCODER.bytes_left(&cache) + RERANKER.bytes_left(&cache),
        every_game: Choice::load(&dir).every_game,
        job: work.jobs().into_iter().find_map(|job| {
            (job.task == work::Task::Prepare { app_id }
                && matches!(job.state, work::State::Queued | work::State::Running))
            .then_some(job.id)
        }),
        recommended: if on_card { "prepare" } else { "wait" },
    })
}

#[tauri::command]
#[expect(
    clippy::needless_pass_by_value,
    reason = "tauri hands a command its arguments by value"
)]
fn choose_meaning(app: AppHandle, every_game: bool) -> Result<(), String> {
    steamgauge_core::meaning::Choice { every_game }
        .save(&library_dir(&app))
        .map_err(text)
}

#[derive(Debug, Clone, Serialize)]
struct WriterOffer {
    write: bool,
    download_bytes: u64,
    seconds: f64,
}

#[tauri::command]
#[expect(
    clippy::needless_pass_by_value,
    reason = "tauri hands a command its arguments by value"
)]
fn writer_offer(app: AppHandle) -> WriterOffer {
    use steamgauge_core::writer::{Choice, SECONDS, WRITER};

    WriterOffer {
        write: Choice::load(&library_dir(&app)).write,
        download_bytes: WRITER.bytes_left(&steamgauge_core::model::default_cache_dir()),
        seconds: SECONDS,
    }
}

#[tauri::command]
#[expect(
    clippy::needless_pass_by_value,
    reason = "tauri hands a command its arguments by value"
)]
fn choose_writer(app: AppHandle, write: bool) -> Result<(), String> {
    steamgauge_core::writer::Choice { write }
        .save(&library_dir(&app))
        .map_err(text)
}

#[derive(Debug, Clone, Serialize)]
struct NearClaim {
    similarity: f32,
    #[serde(flatten)]
    evidence: Evidence,
}

/// Refuses a search while any byte of the pinned search models is still to fetch. The vectors
/// were made by the pinned encoder, and a query embedded by another release lands elsewhere.
fn search_models_are_here(bytes_left: u64) -> Result<(), String> {
    if bytes_left > 0 {
        return Err(
            "The search models are not all on this computer, or are of another \
                    release. Preparing a game fetches them."
                .to_owned(),
        );
    }
    Ok(())
}

#[tauri::command]
async fn search_by_meaning(
    app: AppHandle,
    models: tauri::State<'_, Models>,
    last: tauri::State<'_, LastSearch>,
    app_id: u32,
    query: String,
) -> Result<Vec<NearClaim>, String> {
    use steamgauge_core::{
        meaning::nearest,
        search_models::{ENCODER, RERANKER, SHOWN_FROM, SearchEncoder, SearchReranker, candidates},
    };

    /// Past this the claims are the least near of the near.
    const MOST: usize = 50;

    let dir = library_dir(&app);
    let encoder = models.encoder.clone();
    let reranker = models.reranker.clone();
    let last = Arc::clone(&last.0);
    tauri::async_runtime::spawn_blocking(move || {
        let snapshot = embed::latest_snapshot(&dir, app_id).map_err(text)?;
        let cache = steamgauge_core::model::default_cache_dir();
        search_models_are_here(ENCODER.bytes_left(&cache) + RERANKER.bytes_left(&cache))?;
        let mut reranking = reranker.lock()?;
        let reranker = reranking.get(&cache, SearchReranker::load)?;
        let wanted = {
            // A preparation holds the encoder for as long as it runs, which on a processor is
            // hours, and a search that waited for it would look like one that had hung.
            let mut slot = encoder.try_lock()?.ok_or_else(|| {
                "a game is being prepared; search by meaning is back when it finishes or is \
                 stopped"
                    .to_owned()
            })?;
            slot.get(&cache, SearchEncoder::load)?
                .search(&query)
                .map_err(text)?
        };
        let mut found: HashMap<String, Vec<steamgauge_core::claims::Span>> = HashMap::new();
        if let Some(phrase) = steamgauge_core::search::Phrase::new(&query) {
            let said = words_found(&last, &snapshot, &phrase)?;
            for hit in &said.hits {
                found
                    .entry(hit.review_id.to_string())
                    .or_default()
                    .push(hit.at);
            }
        }
        let near = nearest(
            &snapshot,
            &wanted,
            candidates(reranker.device()),
            |review, at| found.get(review).is_some_and(|spans| spans.contains(&at)),
        )
        .map_err(text)?;

        let similarity: HashMap<(String, [u8; 32]), f32> = near
            .iter()
            .map(|claim| ((claim.review_id.clone(), claim.key), claim.similarity))
            .collect();
        let wanted = near
            .into_iter()
            .map(|claim| (claim.review_id, claim.at, claim.polarity, claim.confidence))
            .collect();
        // A review edited since its vectors were made may no longer say at those bytes what
        // was embedded, and a claim quoted from the wrong bytes is worse than one not shown.
        let near: Vec<NearClaim> = evidence(&snapshot, app_id, wanted)?
            .into_iter()
            .filter_map(|found| {
                let key = steamgauge_core::meaning::key_of(&found.claim);
                Some(NearClaim {
                    similarity: *similarity.get(&(found.review_id.clone(), key))?,
                    evidence: found,
                })
            })
            .collect();

        let claims: Vec<String> = near.iter().map(|one| one.evidence.claim.clone()).collect();
        let scores = reranker.score(&query, &claims).map_err(text)?;
        let mut ranked: Vec<(f32, NearClaim)> = scores
            .into_iter()
            .zip(near)
            .filter(|(score, _)| *score >= SHOWN_FROM)
            .collect();
        // Stable, so claims the reranker scores alike keep the embedding's order.
        ranked.sort_by(|a, b| b.0.total_cmp(&a.0));
        Ok(ranked.into_iter().take(MOST).map(|(_, one)| one).collect())
    })
    .await
    .map_err(text)?
}

struct Narrowed<'a> {
    subject: &'a str,
    side: Option<&'a str>,
    only: Option<&'a std::collections::HashSet<String>>,
    within: Option<&'a Members>,
}

type Members = HashMap<String, std::collections::HashSet<steamgauge_core::claims::Span>>;

fn theme_members(
    snapshot: &Path,
    subject: &str,
    side: Option<&str>,
    theme: usize,
) -> Result<Members, String> {
    let side = side.ok_or_else(|| "a theme is of one side; name the side".to_owned())?;
    let found = steamgauge_core::themes::Themes::load(snapshot).ok_or_else(|| {
        "this game's themes were found for an earlier reading; prepare it again".to_owned()
    })?;
    let said = found
        .subjects
        .iter()
        .find(|one| one.subject == subject && one.side == side)
        .and_then(|one| one.themes.get(theme))
        .ok_or_else(|| format!("{subject} has no theme {theme} on the {side} side"))?;
    let mut members = Members::new();
    for (id, start, end) in &said.members {
        members
            .entry(id.clone())
            .or_default()
            .insert((*start, *end));
    }
    Ok(members)
}

impl Narrowed<'_> {
    fn polarity(
        &self,
        id: &str,
        at: steamgauge_core::claims::Span,
        found: Option<&str>,
        polarity: &str,
        also: steamgauge_core::reader::Also,
    ) -> Option<&'static str> {
        if self.only.is_some_and(|only| !only.contains(id)) {
            return None;
        }
        if self
            .within
            .is_some_and(|within| within.get(id).is_none_or(|spans| !spans.contains(&at)))
        {
            return None;
        }
        let polarity = steamgauge_core::read::polarity_on(self.subject, found, polarity, also)?;
        self.side
            .is_none_or(|side| side == polarity)
            .then_some(polarity)
    }
}

fn claims_under(
    snapshot: &Path,
    narrowed: &Narrowed<'_>,
    from: usize,
    count: usize,
) -> steamgauge_core::Result<(u64, Vec<Wanted>)> {
    let mut total: u64 = 0;
    let mut wanted: Vec<Wanted> = Vec::new();
    steamgauge_core::read::for_each_full_reading(
        &snapshot.join("readings.parquet"),
        |id, at, found, confidence, polarity, also| {
            let Some(polarity) = narrowed.polarity(id, at, found, polarity, also) else {
                return;
            };
            total += 1;
            if total > from as u64 && wanted.len() < count {
                wanted.push((id.to_owned(), at, polarity.to_owned(), confidence));
            }
        },
    )?;
    Ok((total, wanted))
}

/// Only the capture says what a claim says, so it is walked once per page rather than once per
/// review, which on a million reviews is the difference between a click and a wait.
fn claims_using(
    snapshot: &Path,
    narrowed: &Narrowed<'_>,
    term: &str,
    from: usize,
    count: usize,
) -> steamgauge_core::Result<(u64, Vec<Wanted>)> {
    let mut filed: HashMap<String, Vec<Filed>> = HashMap::new();
    steamgauge_core::read::for_each_full_reading(
        &snapshot.join("readings.parquet"),
        |id, at, found, confidence, polarity, also| {
            let Some(polarity) = narrowed.polarity(id, at, found, polarity, also) else {
                return;
            };
            filed
                .entry(id.to_owned())
                .or_default()
                .push((at, polarity.to_owned(), confidence));
        },
    )?;

    let mut total: u64 = 0;
    let mut wanted: Vec<Wanted> = Vec::new();
    steamgauge_core::capture::for_each_row(snapshot, |row, text| {
        let Some(claims) = filed.get(&row.recommendationid) else {
            return Ok(());
        };
        for (at, polarity, confidence) in claims {
            let uses = text
                .get(at.0 as usize..at.1 as usize)
                .is_some_and(|claim| steamgauge_core::said::mentions(claim, term));
            if !uses {
                continue;
            }
            total += 1;
            if total > from as u64 && wanted.len() < count {
                wanted.push((
                    row.recommendationid.clone(),
                    *at,
                    polarity.clone(),
                    *confidence,
                ));
            }
        }
        Ok(())
    })?;
    Ok((total, wanted))
}

pub(crate) fn tool_reference() -> Vec<crate::reference::Tool> {
    mcp::reference()
}

pub(crate) fn mcp_server_config() -> rmcp::model::ServerConfig {
    mcp::server_config()
}

pub(crate) fn mcp_tool_list() -> rmcp::model::ListToolsResult {
    mcp::tool_list()
}

/// # Errors
///
/// Fails if the webview cannot be created.
pub(crate) fn run() -> anyhow::Result<()> {
    tauri::Builder::default()
        // First, so a second copy brings this one's window forward before it starts anything of
        // its own.
        .plugin(tauri_plugin_single_instance::init(|app, _, _| {
            mcp::bring_forward(app);
        }))
        .plugin(tauri_plugin_opener::init())
        .manage(LastSearch::default())
        .manage(Models::default())
        .manage(work::Work::default())
        .manage(update::Updating::default())
        .manage(since::Baseline::default())
        .manage(mcp_http::Http::default())
        .setup(|app| {
            mcp::start(app.handle());
            mcp_http::follow(app.handle());
            update::tidy(app.handle());
            since::remember(app.handle());
            work::start(app.handle());
            cockpit::check_when_due(app.handle());
            newer::remember_opening(app.handle());
            newer::check_on_opening(app.handle());
            // The library is kept up to date only while the app is open. It may stay open for days,
            // so the check for a newer release runs here too.
            let open = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                loop {
                    tokio::time::sleep(cockpit::LOOK_AGAIN_EVERY).await;
                    cockpit::check_when_due(&open);
                    newer::check_when_due(&open);
                }
            });
            let idle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                loop {
                    tokio::time::sleep(kept::LOOK_EVERY).await;
                    idle.state::<Models>().let_go_if_idle();
                }
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            library,
            look_up,
            find_games,
            art,
            reading,
            who::who_wrote,
            claims_behind,
            induced,
            read_offer,
            search_game,
            meaning_offer,
            choose_meaning,
            writer_offer,
            choose_writer,
            search_by_meaning,
            game_updates::game_updates,
            game_updates::before_after,
            data_export::export_data,
            work::work,
            work::queue,
            work::stop_job,
            work::clear_finished,
            work::open_report,
            settings::settings,
            settings::save_settings,
            settings::reader_options,
            settings::new_http_token,
            settings::connect_client,
            settings::disconnect_client,
            storage::storage,
            storage::free_room,
            storage::remove_model,
            newer::newer_version,
            newer::about,
            newer::check_for_updates,
            newer::whats_new,
            newer::saw_what_changed,
            newer::open_notices,
            update::update_state,
            update::update_now,
            update::show_update_file,
            cockpit::overview,
            cockpit::games,
            cockpit::groups,
            cockpit::save_groups,
            cockpit::compare,
            cockpit::group_reading,
            cockpit::export_report,
            cockpit::queue_reads,
            cockpit::queue_updates,
            since::looked,
            since::since_last_look
        ])
        .run(tauri::generate_context!())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{
        collections::HashSet,
        path::{Path, PathBuf},
        sync::{Arc, Mutex},
        time::{Duration, SystemTime, UNIX_EPOCH},
    };

    use steamgauge_core::{
        ClaimAgreement, SHEET,
        measure::{Role, SPLIT_SEED, SubjectAgreement, role},
        reader::{Also, Polarity},
        search::Phrase,
        themes::{Elsewhere, Quote, SubjectThemes, Theme, Themes},
    };
    use steamgauge_stand_ins::tempdir::Dir;

    use super::{
        ART_RETRY, Members, Narrowed, Searching, claims_under, claims_using, evidence, measured,
        measurement, now_unix, said_most, search_models_are_here, share_of, stage_of, subject_row,
        text, theme_members, words_found,
    };

    #[test]
    fn a_search_waits_for_every_byte_of_its_pinned_models() {
        assert_eq!(search_models_are_here(0), Ok(()));
        let refused = search_models_are_here(1).unwrap_err();
        assert!(
            refused.contains("Preparing a game fetches them"),
            "{refused}"
        );
    }

    #[test]
    fn an_error_is_shown_as_its_own_words() {
        assert_eq!(text("no capture"), "no capture");
        assert_eq!(text(42), "42");
    }

    #[test]
    fn the_clock_is_read_in_seconds_since_the_epoch() {
        let seconds =
            |at: SystemTime| i64::try_from(at.duration_since(UNIX_EPOCH).unwrap().as_secs());
        let before = seconds(SystemTime::now()).unwrap();
        let now = now_unix();
        let after = seconds(SystemTime::now()).unwrap();
        assert!((before..=after).contains(&now), "{before} {now} {after}");
        assert!(now > 1_700_000_000);
    }

    #[test]
    fn a_game_without_a_picture_is_asked_again_after_a_week() {
        assert_eq!(ART_RETRY, Duration::from_hours(7 * 24));
    }

    #[test]
    fn a_game_is_as_far_along_as_the_files_it_holds() {
        let dir = Dir::new();
        let snapshot = |app_id: u32| {
            let snapshot = dir.path().join(format!("appid={app_id}/snapshot=5"));
            std::fs::create_dir_all(&snapshot).unwrap();
            std::fs::write(snapshot.join("shard-0000.parquet"), b"x").unwrap();
            snapshot
        };
        assert_eq!(stage_of(dir.path(), 1), "crawled");
        let crawled = snapshot(2);
        assert_eq!(stage_of(dir.path(), 2), "crawled");
        std::fs::write(crawled.join("embeddings.parquet"), b"x").unwrap();
        assert_eq!(stage_of(dir.path(), 2), "embedded");
        std::fs::write(crawled.join("reading.json"), b"{}").unwrap();
        assert_eq!(stage_of(dir.path(), 2), "read");
        let read = snapshot(3);
        std::fs::write(read.join("reading.json"), b"{}").unwrap();
        assert_eq!(stage_of(dir.path(), 3), "read");
    }

    #[test]
    fn a_share_of_nothing_is_no_share() {
        assert_eq!(share_of(0, 0), None);
        assert_eq!(share_of(3, 0), None);
        assert_eq!(share_of(1, 4), Some(0.25));
    }

    fn label_of(id: &str) -> &'static str {
        SHEET.iter().find(|row| row.id == id).unwrap().label
    }

    fn theme(
        label: &str,
        quote: &str,
        reviews: u64,
        also_in: &[&str],
        members: &[(&str, u32, u32)],
    ) -> Theme {
        Theme {
            label: label.to_owned(),
            quote: Quote {
                review_id: "1".to_owned(),
                at: (0, 1),
                text: quote.to_owned(),
            },
            reviews,
            claims: reviews,
            also_in: also_in
                .iter()
                .map(|subject| Elsewhere {
                    subject: (*subject).to_owned(),
                    theme: 0,
                })
                .collect(),
            members: members
                .iter()
                .map(|(id, start, end)| ((*id).to_owned(), *start, *end))
                .collect(),
        }
    }

    fn write_themes(snapshot: &Path, subjects: Vec<SubjectThemes>) {
        std::fs::create_dir_all(snapshot).unwrap();
        let themes = Themes {
            encoder: steamgauge_core::search_models::ENCODER.pins(),
            readings: None,
            subjects,
        };
        std::fs::write(
            snapshot.join("themes.json"),
            serde_json::to_vec(&themes).unwrap(),
        )
        .unwrap();
    }

    fn subject_themes(subject: &str, side: &str, themes: Vec<Theme>) -> SubjectThemes {
        SubjectThemes {
            subject: subject.to_owned(),
            side: side.to_owned(),
            reviews: 0,
            themes,
        }
    }

    #[test]
    fn what_players_say_is_listed_by_side_with_each_ones_share_of_the_reviews() {
        let dir = Dir::new();
        let snapshot = dir.path().join("snapshot");
        assert!(said_most(&snapshot, 100).is_none());
        write_themes(
            &snapshot,
            vec![
                subject_themes(
                    "performance",
                    "praise",
                    vec![
                        theme("runs smooth", "runs smooth", 40, &[], &[]),
                        theme("fast loads", "Loads are fast.", 10, &[], &[]),
                    ],
                ),
                subject_themes(
                    "bugs",
                    "complaint",
                    vec![theme(
                        "crashes",
                        "It crashes.",
                        20,
                        &["nonsense", "performance", "gameplay", "story", "atmosphere"],
                        &[],
                    )],
                ),
            ],
        );

        let said = said_most(&snapshot, 100).unwrap();
        let praise: Vec<_> = said
            .praise
            .iter()
            .map(|one| {
                (
                    one.subject,
                    one.subject_label,
                    one.label.as_str(),
                    one.quote.as_deref(),
                    one.reviews,
                    one.share,
                )
            })
            .collect();
        assert_eq!(
            praise,
            [
                (
                    "performance",
                    label_of("performance"),
                    "runs smooth",
                    None,
                    40,
                    Some(0.4)
                ),
                (
                    "performance",
                    label_of("performance"),
                    "fast loads",
                    Some("Loads are fast."),
                    10,
                    Some(0.1)
                ),
            ]
        );
        assert_eq!(said.praise[1].theme, 1);
        assert_eq!(said.complaint.len(), 1);
        assert_eq!(said.complaint[0].subject, "bugs");
        assert_eq!(said.complaint[0].theme, 0);
        assert_eq!(
            said.complaint[0].also_in,
            [
                label_of("performance"),
                label_of("gameplay"),
                label_of("story")
            ]
        );
        assert_eq!(said_most(&snapshot, 0).unwrap().praise[0].share, None);
    }

    fn read_report(given: &serde_json::Value) -> steamgauge_core::read::ReadReport {
        let mut fields = serde_json::json!({
            "app_id": 1, "reviews": 0, "corpus_reviews": 0, "language": null, "depth": "deep",
            "batch_size": 8, "claims": 0, "forward_passes": 0, "unclassified_claims": 0,
            "silent_reviews": 0, "claimless_reviews": 0, "positive": 0, "top_helpful": 0,
            "model": "m", "trained_on": "labels-a", "read_with": "run-a", "reader": "Reader",
            "read_by_rule": "lines-a", "usual_declined": null, "held_out": null,
            "context": false, "threshold": 0.5, "device": "cpu", "captured_unix": 0,
            "read_unix": 0, "subjects": [], "said": [], "languages": [], "unread_languages": [],
            "strict_languages": [], "months": [], "who": [],
        });
        for (key, value) in given.as_object().unwrap() {
            fields[key] = value.clone();
        }
        serde_json::from_value(fields).unwrap()
    }

    fn counted(
        id: &str,
        mention: u64,
        top: u64,
        claims: u64,
    ) -> steamgauge_core::read::SubjectCount {
        serde_json::from_value(serde_json::json!({
            "id": id, "label": id, "mention_reviews": mention, "primary_reviews": 0,
            "claims": claims, "praised": 1, "criticised": 2, "mixed": 3,
            "top_mention_reviews": top, "positive_mentions": 40,
        }))
        .unwrap()
    }

    fn term(text: &str) -> serde_json::Value {
        serde_json::json!({"text": text, "reviews": 5})
    }

    fn agreeing() -> ClaimAgreement {
        ClaimAgreement {
            app_id: 1,
            matched: 0,
            unjoined: 0,
            answered: 0,
            agreed: 0,
            declined: 0,
            polarity_answered: 0,
            polarity_agreed: 0,
            clear_answered: 0,
            clear_agreed: 0,
            contested_answered: 0,
            contested_agreed: 0,
            subjects: vec![SubjectAgreement {
                id: "bugs",
                label: "Bugs",
                labelled: 50,
                read: 40,
                agreed: 30,
                seen: 100,
                mistaken_for: None,
            }],
            beyond_the_first: steamgauge_core::measure::Beyond::default(),
        }
    }

    #[test]
    fn a_subjects_row_carries_its_rates_its_bias_and_its_own_terms() {
        let found = read_report(&serde_json::json!({
            "reviews": 200, "top_helpful": 20, "claims": 1000,
            "said": [
                {"subject": "gameplay", "praising": 1, "complaining": 1,
                 "praised": [term("fun")], "criticised": []},
                {"subject": "bugs", "praising": 1, "complaining": 1,
                 "praised": [term("patched")], "criticised": [term("crash")]},
            ],
        }));
        let row = subject_row(&found, &counted("bugs", 100, 5, 300), None);
        assert_eq!(row.id, "bugs");
        assert_eq!((row.reviews, row.claims), (100, 300));
        assert_eq!((row.praised, row.criticised, row.mixed), (1, 2, 3));
        assert_eq!(row.rate, Some(0.5));
        assert_eq!(row.top_rate, Some(0.25));
        assert_eq!(row.bias, Some(0.5));
        assert_eq!(row.positive, Some(0.4));
        assert_eq!(row.corrected, None);
        assert_eq!(row.found, None);
        let texts = |terms: &[steamgauge_core::said::Term]| -> Vec<String> {
            terms.iter().map(|one| one.text.clone()).collect()
        };
        assert_eq!(texts(&row.praised_terms), ["patched"]);
        assert_eq!(texts(&row.criticised_terms), ["crash"]);

        let unsaid = subject_row(&found, &counted("story", 100, 5, 300), None);
        assert!(unsaid.praised_terms.is_empty() && unsaid.criticised_terms.is_empty());
    }

    #[test]
    fn a_subject_nobody_raised_has_no_bias() {
        let found = read_report(&serde_json::json!({"reviews": 200, "top_helpful": 20}));
        let row = subject_row(&found, &counted("bugs", 0, 5, 0), None);
        assert_eq!(row.rate, Some(0.0));
        assert_eq!(row.top_rate, Some(0.25));
        assert_eq!(row.bias, None);
        assert_eq!(row.positive, None);
    }

    #[test]
    fn a_measured_subject_is_corrected_by_what_the_labels_show() {
        let found =
            read_report(&serde_json::json!({"reviews": 200, "top_helpful": 20, "claims": 1000}));
        let agreement = agreeing();
        let row = subject_row(&found, &counted("bugs", 100, 5, 300), Some(&agreement));
        // Observed 0.3, false positives 0.2 and sensitivity 0.6: (0.3 - 0.2) / (0.6 - 0.2).
        assert!(
            (row.corrected.unwrap() - 0.25).abs() < 1e-9,
            "{:?}",
            row.corrected
        );
        assert_eq!(row.found, Some(0.6));
    }

    #[test]
    fn a_game_is_measured_only_where_the_reader_did_not_learn_from_its_labels() {
        let train = (1..1000_u32)
            .find(|id| role(*id, SPLIT_SEED) == Role::Train)
            .unwrap();
        let held = (1..1000_u32)
            .find(|id| role(*id, SPLIT_SEED) != Role::Train)
            .unwrap();
        assert_eq!(measured(true, train, || Some(1)), (true, None));
        assert_eq!(measured(true, held, || Some(1)), (false, Some(1)));
        assert_eq!(measured(true, held, || None::<u8>), (false, None));
        assert_eq!(measured(false, train, || Some(1)), (false, None));
        assert_eq!(measured(false, held, || Some(1)), (false, None));
        let only_when_asked = std::cell::Cell::new(false);
        let _ = measured(false, held, || {
            only_when_asked.set(true);
            Some(1)
        });
        assert!(!only_when_asked.get());
    }

    #[test]
    fn a_game_with_no_reference_set_is_not_one_the_reader_learned_from() {
        let dir = Dir::new();
        let (learned, agreement) = measurement(dir.path(), 1);
        assert!(!learned);
        assert!(agreement.is_none());
    }

    fn members(of: &[(&str, &[(u32, u32)])]) -> Members {
        of.iter()
            .map(|(id, spans)| ((*id).to_owned(), spans.iter().copied().collect()))
            .collect()
    }

    #[test]
    fn a_themes_claims_are_found_by_subject_side_and_place() {
        let dir = Dir::new();
        let snapshot = dir.path().join("snapshot");
        let _ = theme_members(&snapshot, "performance", Some("praise"), 0).unwrap_err();
        write_themes(
            &snapshot,
            vec![
                subject_themes(
                    "performance",
                    "praise",
                    vec![
                        theme("a", "a", 1, &[], &[("1", 0, 5), ("1", 6, 9), ("2", 0, 3)]),
                        theme("b", "b", 1, &[], &[("3", 0, 1)]),
                    ],
                ),
                subject_themes(
                    "bugs",
                    "complaint",
                    vec![theme("c", "c", 1, &[], &[("9", 0, 1)])],
                ),
            ],
        );
        assert_eq!(
            theme_members(&snapshot, "performance", Some("praise"), 0).unwrap(),
            members(&[("1", &[(0, 5), (6, 9)]), ("2", &[(0, 3)])])
        );
        assert_eq!(
            theme_members(&snapshot, "performance", Some("praise"), 1).unwrap(),
            members(&[("3", &[(0, 1)])])
        );
        assert_eq!(
            theme_members(&snapshot, "bugs", Some("complaint"), 0).unwrap(),
            members(&[("9", &[(0, 1)])])
        );
        for (subject, side, at) in [
            ("performance", Some("complaint"), 0),
            ("bugs", Some("praise"), 0),
            ("performance", Some("praise"), 2),
            ("story", Some("praise"), 0),
        ] {
            let refused = theme_members(&snapshot, subject, side, at).unwrap_err();
            assert!(refused.contains("has no theme"), "{refused}");
        }
        let refused = theme_members(&snapshot, "performance", None, 0).unwrap_err();
        assert!(refused.contains("name the side"), "{refused}");
    }

    #[test]
    fn a_claim_is_wanted_on_the_side_and_in_the_reviews_a_page_names() {
        let ids: HashSet<String> = ["1".to_owned()].into();
        let within = members(&[("1", &[(0, 5)])]);
        let plain = Narrowed {
            subject: "bugs",
            side: None,
            only: None,
            within: None,
        };
        let polarity = |narrowed: &Narrowed<'_>, id, at, found, polarity| {
            narrowed.polarity(id, at, found, polarity, Also::default())
        };
        assert_eq!(
            polarity(&plain, "1", (0, 5), Some("bugs"), "complaint"),
            Some("complaint")
        );
        assert_eq!(
            polarity(&plain, "1", (0, 5), Some("gameplay"), "complaint"),
            None
        );

        let only = Narrowed {
            only: Some(&ids),
            ..plain
        };
        assert_eq!(
            polarity(&only, "1", (0, 5), Some("bugs"), "praise"),
            Some("praise")
        );
        assert_eq!(polarity(&only, "2", (0, 5), Some("bugs"), "praise"), None);

        let inside = Narrowed {
            within: Some(&within),
            ..plain
        };
        assert_eq!(
            polarity(&inside, "1", (0, 5), Some("bugs"), "praise"),
            Some("praise")
        );
        assert_eq!(polarity(&inside, "1", (6, 9), Some("bugs"), "praise"), None);
        assert_eq!(polarity(&inside, "2", (0, 5), Some("bugs"), "praise"), None);

        let praised = Narrowed {
            side: Some("praise"),
            ..plain
        };
        assert_eq!(
            polarity(&praised, "1", (0, 5), Some("bugs"), "praise"),
            Some("praise")
        );
        assert_eq!(
            polarity(&praised, "1", (0, 5), Some("bugs"), "complaint"),
            None
        );
    }

    #[test]
    fn a_claim_covering_another_subject_beside_its_first_is_wanted_under_that_one_too() {
        let bugs = SHEET.iter().position(|row| row.id == "bugs").unwrap();
        let mut also = Also::default();
        also.insert(bugs, Polarity::Praise);
        let plain = Narrowed {
            subject: "bugs",
            side: None,
            only: None,
            within: None,
        };
        assert_eq!(
            plain.polarity("1", (0, 5), Some("gameplay"), "complaint", also),
            Some("praise")
        );
        assert_eq!(
            plain.polarity("1", (0, 5), None, "complaint", also),
            Some("praise")
        );
    }

    type Row = (
        &'static str,
        &'static str,
        Option<&'static str>,
        &'static str,
        Option<&'static str>,
    );

    fn snapshot_of(snapshot: &Path, reviews: &[(&str, &str, &str)], rows: &[Row]) {
        use arrow::{
            array::{ArrayRef, Float32Builder, StringBuilder, UInt32Builder, UInt64Builder},
            datatypes::{DataType, Field, Schema},
            record_batch::RecordBatch,
        };

        let mut writer = steamgauge_core::capture::CaptureWriter::create(
            &snapshot.join("shard-0000.parquet"),
            1,
        )
        .unwrap();
        for (id, review, author) in reviews {
            let review = serde_json::json!({
                "recommendationid": id, "review": review, "language": "english",
                "voted_up": true, "weighted_vote_score": "0.5", "votes_up": 3,
                "timestamp_created": 1_700_000_000,
                "author": {"steamid": author, "playtime_at_review": 3_000},
            });
            writer.write(&[&review]).unwrap();
        }
        writer.close().unwrap();

        let mut ids = StringBuilder::new();
        let mut starts = UInt32Builder::new();
        let mut ends = UInt32Builder::new();
        let mut subjects = StringBuilder::new();
        let mut confidences = Float32Builder::new();
        let mut polarities = StringBuilder::new();
        let mut also = StringBuilder::new();
        let mut keys = UInt64Builder::new();
        for (id, claim, subject, polarity, other) in rows {
            let review = reviews.iter().find(|(held, _, _)| held == id).unwrap().1;
            let start = review.find(claim).unwrap();
            ids.append_value(id);
            starts.append_value(u32::try_from(start).unwrap());
            ends.append_value(u32::try_from(start + claim.len()).unwrap());
            subjects.append_option(*subject);
            confidences.append_value(0.9);
            polarities.append_value(polarity);
            also.append_option(*other);
            keys.append_value(0);
        }
        let schema = Arc::new(Schema::new(vec![
            Field::new("recommendationid", DataType::Utf8, false),
            Field::new("start", DataType::UInt32, false),
            Field::new("end", DataType::UInt32, false),
            Field::new("subject", DataType::Utf8, true),
            Field::new("confidence", DataType::Float32, false),
            Field::new("polarity", DataType::Utf8, false),
            Field::new("also", DataType::Utf8, true),
            Field::new("text_key", DataType::UInt64, false),
        ]));
        let columns: Vec<ArrayRef> = vec![
            Arc::new(ids.finish()),
            Arc::new(starts.finish()),
            Arc::new(ends.finish()),
            Arc::new(subjects.finish()),
            Arc::new(confidences.finish()),
            Arc::new(polarities.finish()),
            Arc::new(also.finish()),
            Arc::new(keys.finish()),
        ];
        let batch = RecordBatch::try_new(Arc::clone(&schema), columns).unwrap();
        let mut file = parquet::arrow::ArrowWriter::try_new(
            std::fs::File::create(snapshot.join("readings.parquet")).unwrap(),
            schema,
            None,
        )
        .unwrap();
        file.write(&batch).unwrap();
        file.close().unwrap();
    }

    const REVIEWS: [(&str, &str, &str); 3] = [
        (
            "100",
            "crash on start. crash again. fine otherwise.",
            "76561",
        ),
        ("200", "a crash here. nothing else.", ""),
        ("300", "smooth and fast. no crash.", "76562"),
    ];

    const ROWS: [Row; 7] = [
        ("100", "crash on start.", Some("bugs"), "complaint", None),
        (
            "100",
            "crash again.",
            Some("gameplay"),
            "complaint",
            Some("bugs:complaint"),
        ),
        ("100", "fine otherwise.", Some("bugs"), "praise", None),
        ("200", "a crash here.", Some("bugs"), "complaint", None),
        ("200", "nothing else.", Some("performance"), "neutral", None),
        (
            "300",
            "smooth and fast.",
            Some("performance"),
            "praise",
            None,
        ),
        ("300", "no crash.", Some("bugs"), "praise", None),
    ];

    fn under_bugs() -> Narrowed<'static> {
        Narrowed {
            subject: "bugs",
            side: None,
            only: None,
            within: None,
        }
    }

    fn ids_of(page: &[(String, (u32, u32), String, f32)]) -> Vec<(&str, &str)> {
        page.iter()
            .map(|(id, _, polarity, _)| (id.as_str(), polarity.as_str()))
            .collect()
    }

    #[test]
    fn a_page_of_claims_under_a_subject_counts_every_claim_filed_there() {
        let dir = Dir::new();
        snapshot_of(dir.path(), &REVIEWS, &ROWS);
        let (total, all) = claims_under(dir.path(), &under_bugs(), 0, 10).unwrap();
        assert_eq!(total, 5);
        assert_eq!(
            ids_of(&all),
            [
                ("100", "complaint"),
                ("100", "complaint"),
                ("100", "praise"),
                ("200", "complaint"),
                ("300", "praise")
            ]
        );
        assert!((all[0].3 - 0.9).abs() < 1e-6);

        let (total, page) = claims_under(dir.path(), &under_bugs(), 1, 2).unwrap();
        assert_eq!(total, 5);
        assert_eq!(ids_of(&page), [("100", "complaint"), ("100", "praise")]);
        let (total, page) = claims_under(dir.path(), &under_bugs(), 4, 2).unwrap();
        assert_eq!((total, ids_of(&page)), (5, vec![("300", "praise")]));
        let (total, page) = claims_under(dir.path(), &under_bugs(), 0, 0).unwrap();
        assert_eq!((total, page.len()), (5, 0));
        let _ = claims_under(&dir.path().join("none"), &under_bugs(), 0, 1).unwrap_err();
    }

    #[test]
    fn a_page_of_claims_using_a_term_counts_only_those_that_say_it() {
        let dir = Dir::new();
        snapshot_of(dir.path(), &REVIEWS, &ROWS);
        let (total, all) = claims_using(dir.path(), &under_bugs(), "crash", 0, 10).unwrap();
        assert_eq!(
            ids_of(&all),
            [
                ("100", "complaint"),
                ("100", "complaint"),
                ("200", "complaint"),
                ("300", "praise")
            ]
        );
        assert_eq!(total, 4);
        assert!((all[0].3 - 0.9).abs() < 1e-6);

        let (total, page) = claims_using(dir.path(), &under_bugs(), "crash", 1, 2).unwrap();
        assert_eq!(
            (total, ids_of(&page)),
            (4, vec![("100", "complaint"), ("200", "complaint")])
        );
        let (total, page) = claims_using(dir.path(), &under_bugs(), "crash", 3, 2).unwrap();
        assert_eq!((total, ids_of(&page)), (4, vec![("300", "praise")]));
        let (total, page) = claims_using(dir.path(), &under_bugs(), "crash", 0, 0).unwrap();
        assert_eq!((total, page.len()), (4, 0));
        let (total, _) = claims_using(dir.path(), &under_bugs(), "otherwise", 0, 10).unwrap();
        assert_eq!(total, 1);
        let _ = claims_using(&dir.path().join("none"), &under_bugs(), "crash", 0, 1).unwrap_err();
    }

    #[test]
    fn a_claim_is_shown_with_the_review_it_was_written_in() {
        let dir = Dir::new();
        snapshot_of(dir.path(), &REVIEWS, &ROWS);
        let wanted = vec![
            ("100".to_owned(), (0, 15), "complaint".to_owned(), 0.9),
            ("200".to_owned(), (0, 13), "praise".to_owned(), 0.8),
            ("404".to_owned(), (0, 3), "praise".to_owned(), 0.7),
            ("300".to_owned(), (0, 999), "praise".to_owned(), 0.7),
        ];
        let shown = evidence(dir.path(), 1, wanted).unwrap();
        let shown = serde_json::to_value(&shown).unwrap();
        assert_eq!(shown.as_array().unwrap().len(), 2);
        assert_eq!(shown[0]["review_id"], "100");
        assert_eq!(shown[0]["claim"], "crash on start.");
        assert_eq!(shown[0]["polarity"], "complaint");
        assert_eq!(shown[0]["voted_up"], true);
        assert_eq!(shown[0]["votes_up"], 3);
        assert_eq!(shown[0]["created"], 1_700_000_000);
        assert_eq!(shown[0]["language"], "english");
        assert_eq!(shown[0]["review"], REVIEWS[0].1);
        assert_eq!(
            shown[0]["url"],
            "https://steamcommunity.com/profiles/76561/recommended/1/"
        );
        assert_eq!(shown[1]["claim"], "a crash here.");
        assert!(shown[1]["url"].is_null());
    }

    fn found_by(
        last: &Mutex<Searching>,
        snapshot: &Path,
        words: &str,
    ) -> Arc<steamgauge_core::search::Said> {
        words_found(last, snapshot, &Phrase::new(words).unwrap()).unwrap()
    }

    #[test]
    fn a_search_keeps_the_readings_and_the_answer_it_last_used() {
        let dir = Dir::new();
        let first: PathBuf = dir.path().join("first");
        let second = dir.path().join("second");
        snapshot_of(&first, &REVIEWS, &ROWS);
        snapshot_of(
            &second,
            &REVIEWS,
            &[("200", "a crash here.", Some("bugs"), "complaint", None)],
        );
        let last = Mutex::new(Searching::default());
        let _ = words_found(&last, &first, &Phrase::new("crash").unwrap()).unwrap();

        let crash = found_by(&last, &first, "crash");
        assert_eq!((crash.reviews, crash.claims), (3, 4));
        assert!(Arc::ptr_eq(&crash, &found_by(&last, &first, "crash")));
        let loaded = Arc::clone(&last.lock().unwrap().readings.as_ref().unwrap().1);

        let fine = found_by(&last, &first, "fine");
        assert_eq!((fine.reviews, fine.claims), (1, 1));
        assert!(!Arc::ptr_eq(&crash, &fine));
        assert!(Arc::ptr_eq(
            &loaded,
            &last.lock().unwrap().readings.as_ref().unwrap().1
        ));

        let other = found_by(&last, &second, "fine");
        assert_eq!(other.claims, 0);
        let again = found_by(&last, &second, "crash");
        assert_eq!((again.reviews, again.claims), (1, 1));
        assert!(!Arc::ptr_eq(
            &loaded,
            &last.lock().unwrap().readings.as_ref().unwrap().1
        ));
        let _ = words_found(
            &last,
            &dir.path().join("none"),
            &Phrase::new("crash").unwrap(),
        )
        .unwrap_err();
    }
}
