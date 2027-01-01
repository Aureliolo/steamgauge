use std::{io, path::Path, pin::Pin, sync::LazyLock};

use base64::Engine as _;
use interprocess::local_socket::{
    ListenerOptions,
    tokio::{Listener, Stream},
    traits::tokio::Listener as _,
};
use rmcp::{
    ErrorData, RoleServer, ServerHandler, ServiceExt as _,
    handler::server::common::schema_for_type,
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock,
        GetPromptRequestParams, GetPromptResponse, Implementation, JsonObject, ListPromptsResult,
        ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool,
        ToolAnnotations,
    },
    service::RequestContext,
};
use schemars::JsonSchema;
use serde::{
    Deserialize, Serialize,
    de::{DeserializeOwned, Error as _},
};
use tauri::{AppHandle, Emitter as _, Manager as _};

use super::{
    LastSearch, Models, cockpit, data_export, game_updates, newer, settings, since, storage, text,
    update, who, work,
};
use crate::mcp::{rendezvous, socket_name};

const INSTRUCTIONS: &str = "SteamGauge downloads every Steam review of a game and reads each \
claim in them with a model on this machine, then shows what players praise and criticise, with \
the reviews behind every figure. Each tool here is something the SteamGauge window can do, and \
the person sees its effects there. A game is named by its Steam app id: find_games looks one up \
by name. Downloads, reads, updates and exports are jobs: queue starts them and returns at once \
(an export with no path first waits for the person to choose one), work shows where each stands. A game can be read only after its download finishes. Once it is \
read, reading gives its subjects and figures, and claims_behind and search_game the reviews \
behind them. show puts a \
page in front of the person. SteamGauge answers only while its window is open. When a tool says it \
is not open, ask the person to open it rather than trying to start it.";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Effect {
    Looks,
    Opens,
    Changes,
    Removes,
}

impl Effect {
    fn annotations(self) -> ToolAnnotations {
        ToolAnnotations::new()
            .read_only(self == Self::Looks)
            .destructive(self == Self::Removes)
    }

    const fn steers(self) -> bool {
        matches!(self, Self::Changes | Self::Removes)
    }
}

type Answer = Pin<Box<dyn Future<Output = Result<Vec<ContentBlock>, String>> + Send>>;

struct Entry {
    tool: Tool,
    effect: Effect,
    call: Box<dyn Fn(AppHandle, JsonObject) -> Answer + Send + Sync>,
}

fn answering<A, F, Fut>(
    name: &'static str,
    effect: Effect,
    description: &'static str,
    f: F,
) -> Entry
where
    A: DeserializeOwned + JsonSchema + Send + 'static,
    F: Fn(AppHandle, A) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<Vec<ContentBlock>, String>> + Send + 'static,
{
    Entry {
        tool: Tool::new(name, description, schema_for_type::<A>())
            .with_annotations(effect.annotations()),
        effect,
        call: Box::new(move |app, arguments| {
            match serde_json::from_value::<A>(serde_json::Value::Object(arguments)) {
                Ok(arguments) => Box::pin(f(app, arguments)),
                Err(error) => Box::pin(std::future::ready(Err(format!(
                    "the arguments do not fit {name}: {error}"
                )))),
            }
        }),
    }
}

fn tool<A, R, F, Fut>(name: &'static str, effect: Effect, description: &'static str, f: F) -> Entry
where
    A: DeserializeOwned + JsonSchema + Send + 'static,
    R: Serialize + 'static,
    F: Fn(AppHandle, A) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<R, String>> + Send + 'static,
{
    answering(name, effect, description, move |app, arguments| {
        let answer = f(app, arguments);
        async move {
            let answer = answer.await?;
            ContentBlock::json(answer)
                .map(|block| vec![block])
                .map_err(|error| error.message.into_owned())
        }
    })
}

async fn off_thread<R: Send + 'static>(
    work: impl FnOnce() -> R + Send + 'static,
) -> Result<R, String> {
    tauri::async_runtime::spawn_blocking(work)
        .await
        .map_err(text)
}

async fn off_thread_trying<R: Send + 'static>(
    work: impl FnOnce() -> Result<R, String> + Send + 'static,
) -> Result<R, String> {
    off_thread(work).await?
}

mod nothing {
    #![expect(
        clippy::empty_enums,
        reason = "serde's derive for a struct with no fields writes an enum with no variants"
    )]

    #[derive(serde::Deserialize, schemars::JsonSchema)]
    #[serde(deny_unknown_fields)]
    #[expect(
        clippy::empty_structs_with_brackets,
        reason = "a tool without arguments is sent the object {}, which a unit struct would not accept"
    )]
    pub(super) struct Nothing {}
}
use nothing::Nothing;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct OneClient {
    /// The client's id, as `settings` lists it under `clients`.
    client: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct OneGame {
    /// The game's Steam app id.
    app_id: u32,
}

/// What `reading` gives of a game. The whole game page is some 70,000 characters on a game with
/// many themes, more than a client can take in one answer, so the parts a question about the
/// game seldom needs come only when asked for.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ReadingAsked {
    /// The game's Steam app id.
    app_id: u32,
    /// How many themes on each side, the most widely said first, 10 by default.
    /// `claims_behind` with a theme gives the reviews behind one.
    themes: Option<usize>,
    /// Also how the figures move month by month.
    #[serde(default)]
    months: bool,
    /// Also the kinds of reviewer, and where each differs from the rest.
    #[serde(default)]
    who: bool,
    /// Also the languages the reviews are written in.
    #[serde(default)]
    languages: bool,
}

const THEMES_GIVEN: usize = 10;

fn as_asked(found: &impl Serialize, asked: &ReadingAsked) -> Result<serde_json::Value, String> {
    let mut reading = serde_json::to_value(found).map_err(text)?;
    let Some(fields) = reading.as_object_mut() else {
        return Ok(reading);
    };
    if let Some(sides) = fields
        .get_mut("themes")
        .and_then(serde_json::Value::as_object_mut)
    {
        for side in sides.values_mut() {
            if let Some(themes) = side.as_array_mut() {
                themes.truncate(asked.themes.unwrap_or(THEMES_GIVEN));
            }
        }
    }
    for (part, wanted) in [
        ("months", asked.months),
        ("who", asked.who),
        ("languages", asked.languages),
    ] {
        if !wanted {
            fields.remove(part);
        }
    }
    Ok(reading)
}

/// What `work` gives of the board. Two hundred queued jobs come to some 60,000 characters, more
/// than a client can take in one answer, so a state with many jobs gives its nearest few.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct WorkAsked {
    /// Only the jobs about this game, every one of them.
    app_id: Option<u32>,
    /// How many jobs of each other state: the next queued, the latest ended. The default is 10.
    jobs: Option<usize>,
}

const JOBS_GIVEN: usize = 10;

fn work_as_asked(board: Vec<work::Job>, asked: &WorkAsked) -> serde_json::Value {
    let board: Vec<work::Job> = board
        .into_iter()
        .filter(|job| {
            asked
                .app_id
                .is_none_or(|app_id| job.task.games().contains(&app_id))
        })
        .collect();
    let given = if asked.app_id.is_some() {
        usize::MAX
    } else {
        asked.jobs.unwrap_or(JOBS_GIVEN)
    };
    let mut jobs = Vec::new();
    let mut left_out = serde_json::Map::new();
    for state in [
        work::State::Running,
        work::State::Queued,
        work::State::Failed,
        work::State::Stopped,
        work::State::Done,
    ] {
        let mut these: Vec<&work::Job> = board.iter().filter(|job| job.state == state).collect();
        let keep = if state == work::State::Running {
            these.len()
        } else {
            given
        };
        if state != work::State::Queued {
            these.sort_by_key(|job| std::cmp::Reverse(job.ended));
        }
        if these.len() > keep {
            left_out.insert(
                serde_json::to_value(state)
                    .ok()
                    .and_then(|name| name.as_str().map(str::to_owned))
                    .unwrap_or_default(),
                (these.len() - keep).into(),
            );
            these.truncate(keep);
        }
        jobs.extend(these.into_iter().cloned());
    }
    serde_json::json!({ "jobs": jobs, "left_out": left_out })
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SomeGames {
    /// Steam app ids.
    app_ids: Vec<u32>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct MaybeGame {
    /// A game's Steam app id, or none.
    app_id: Option<u32>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Words {
    /// A game's name, or part of it.
    words: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct OneJob {
    /// The job's id, from `queue` or `work`.
    id: u64,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Tasks {
    /// The jobs to start. Jobs that share the network, the graphics card or the disk run one
    /// after another, in the order given.
    tasks: Vec<Asked>,
}

#[derive(JsonSchema)]
#[serde(untagged)]
enum Asked {
    Task(work::Task),
    FilledIn(FilledIn),
}

const KINDS: [&str; 11] = [
    "download",
    "update",
    "read",
    "read_as_before",
    "recount",
    "prepare",
    "write",
    "check",
    "export",
    "export_data",
    "fetch_model",
];

impl<'de> Deserialize<'de> for Asked {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let task = serde_json::Value::deserialize(deserializer)?;
        let kinds = KINDS.join(", ");
        let Some(kind) = task.get("kind").and_then(serde_json::Value::as_str) else {
            return Err(D::Error::custom(format!(
                "a task needs a `kind`, one of {kinds}"
            )));
        };
        if !KINDS.contains(&kind) {
            return Err(D::Error::custom(format!(
                "there is no kind of task called `{kind}`, only {kinds}"
            )));
        }
        let whole = work::Task::deserialize(&task);
        let filled_in = FilledIn::deserialize(&task);
        match (whole, filled_in) {
            (Ok(whole), _) => Ok(Self::Task(whole)),
            (_, Ok(filled_in)) => Ok(Self::FilledIn(filled_in)),
            (Err(whole), Err(filled_in)) => {
                if let Some(why) = misnamed(kind, &task) {
                    return Err(D::Error::custom(format!("the {kind} task: {why}")));
                }
                let meant_whole = task.get("to").is_some()
                    || (kind == "update" && task.get("app_id").is_some())
                    || !matches!(kind, "read_as_before" | "update" | "export" | "export_data");
                let why = if meant_whole { whole } else { filled_in };
                Err(D::Error::custom(format!("the {kind} task: {why}")))
            }
        }
    }
}

fn misnamed(kind: &str, task: &serde_json::Value) -> Option<String> {
    match kind {
        "update" if task.get("app_id").is_none() => {
            let field = task.as_object()?.keys().find(|field| *field != "kind")?;
            Some(format!(
                "unknown field `{field}`. Give `app_id` for one game, one task each, or only `kind` to update every game in the library"
            ))
        }
        "export" | "export_data" if task.get("path").is_some() => {
            Some("unknown field `path`, the field for a path is `to`".to_owned())
        }
        _ => None,
    }
}

mod filled_in {
    #![expect(
        clippy::empty_enums,
        reason = "serde's derive for a variant with no fields writes an enum with no variants"
    )]

    /// A job whose missing part `SteamGauge` fills in.
    #[derive(serde::Deserialize, schemars::JsonSchema)]
    #[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
    pub(super) enum FilledIn {
        /// A read in the language the game was last read in, or the one set for first readings.
        ReadAsBefore { app_id: u32 },
        /// An update of every game in the library.
        #[expect(
            clippy::empty_enum_variants_with_brackets,
            reason = "a unit variant would let a misspelt field through"
        )]
        Update {},
        /// A report of these games. The person is asked where to save it.
        Export { app_ids: Vec<u32> },
        /// A read game's figures and claims. The person is asked where to save them.
        ExportData { app_id: u32 },
    }
}
use filled_in::FilledIn;

fn may_be_queued(tasks: &[Asked]) -> Result<(), String> {
    for asked in tasks {
        match asked {
            Asked::Task(work::Task::Export { app_ids, .. })
            | Asked::FilledIn(FilledIn::Export { app_ids })
                if app_ids.is_empty() =>
            {
                return Err(
                    "an export needs at least one game, so nothing was queued. Give its \
                            app id in `app_ids`."
                        .to_owned(),
                );
            }
            Asked::Task(task) => work::full_paths(std::slice::from_ref(task))?,
            Asked::FilledIn(_) => {}
        }
    }
    Ok(())
}

fn with_the_step(why: String) -> String {
    let step = [
        ("Download them first.", "download"),
        ("Read it first.", "read"),
        ("Prepare it first.", "prepare"),
    ]
    .into_iter()
    .find(|(said, _)| why.ends_with(said));
    match step {
        Some((_, kind)) => format!("{why} To do so, call queue with a {kind} task."),
        None => why,
    }
}

fn stopped(why: String, queued: &[Option<u64>]) -> String {
    let ids: Vec<String> = queued.iter().flatten().map(u64::to_string).collect();
    if ids.is_empty() {
        why
    } else {
        format!(
            "{}. Queued before it: {}",
            why.trim_end_matches('.'),
            ids.join(", ")
        )
    }
}

async fn queue(app: AppHandle, tasks: Vec<Asked>) -> Result<Vec<Option<u64>>, String> {
    may_be_queued(&tasks)?;
    let mut ids = Vec::new();
    for asked in tasks {
        let app = app.clone();
        let queued = match asked {
            Asked::Task(task) => off_thread_trying(move || work::queue(app, vec![task])).await,
            Asked::FilledIn(FilledIn::ReadAsBefore { app_id }) => {
                off_thread(move || cockpit::queue_reads(app, vec![app_id])).await
            }
            Asked::FilledIn(FilledIn::Update {}) => {
                off_thread(move || cockpit::queue_updates(app, None)).await
            }
            Asked::FilledIn(FilledIn::Export { app_ids }) => {
                cockpit::export_report(app, app_ids).await.map(|id| {
                    ids.push(id);
                    Vec::new()
                })
            }
            Asked::FilledIn(FilledIn::ExportData { app_id }) => {
                data_export::export_data(app, app_id).await.map(|id| {
                    ids.push(id);
                    Vec::new()
                })
            }
        };
        match queued {
            Ok(queued) => ids.extend(queued.into_iter().map(Some)),
            Err(why) => return Err(stopped(why, &ids)),
        }
    }
    Ok(ids)
}

async fn library(app: AppHandle) -> Result<serde_json::Value, String> {
    let rows = cockpit::games(app.clone()).await?;
    let shelf = off_thread(move || super::library(app)).await?;
    with_stages(
        serde_json::to_value(shelf).map_err(text)?,
        serde_json::to_value(rows).map_err(text)?,
    )
}

fn with_stages(
    mut shelf: serde_json::Value,
    mut rows: serde_json::Value,
) -> Result<serde_json::Value, String> {
    for row in rows.as_array_mut().into_iter().flatten() {
        let stage = shelf["games"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|game| game["app_id"] == row["app_id"])
            .map(|game| game["stage"].clone());
        if let (Some(row), Some(stage)) = (row.as_object_mut(), stage) {
            row.insert("stage".to_owned(), stage);
        }
    }
    let games = shelf.get_mut("games").ok_or("the library lists no games")?;
    *games = rows;
    Ok(shelf)
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct WhoWrote {
    /// The game's Steam app id.
    app_id: u32,
    /// The kind of reviewer to look at, one of the kinds `reading` lists under `who`.
    these: String,
    /// The kind to set them beside, or none for everyone else.
    others: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ClaimsBehind {
    /// The game's Steam app id.
    app_id: u32,
    /// The subject's id, as `reading` gives it.
    subject: String,
    /// "praise", "complaint" or "neutral", for one side only.
    side: Option<String>,
    /// Only the claims using this term, as `reading` lists under the subject.
    term: Option<String>,
    /// Only one kind of reviewer's claims.
    who: Option<String>,
    /// Only the claims of one theme, by its place among the subject's themes on `side`, as
    /// `reading` gives it.
    theme: Option<usize>,
    /// How many claims to skip, for the next page.
    from: usize,
    /// How many claims to give.
    count: usize,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ReadOffer {
    /// The game to price a read of. With none, no time is estimated.
    app_id: Option<u32>,
    /// The Steam tag of the language to read, such as english or schinese, or none for every
    /// language.
    language: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SearchGame {
    /// The game's Steam app id.
    app_id: u32,
    /// The words to find.
    query: String,
    /// "praise", "complaint" or "neutral", to page through one side only.
    side: Option<String>,
    /// A subject's id, to page through the claims filed under it only.
    subject: Option<String>,
    /// How many claims to skip, for the next page.
    from: usize,
    /// How many claims to give.
    count: usize,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ByMeaning {
    /// A prepared game's Steam app id.
    app_id: u32,
    /// The meaning to find claims for.
    query: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ChooseMeaning {
    /// True to prepare every game read from now on.
    every_game: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ChooseWriter {
    /// Whether preparing a game also writes its paragraph.
    write: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct BeforeAfter {
    /// The game's Steam app id.
    app_id: u32,
    /// The update's id, as `game_updates` gives it.
    gid: String,
    /// One kind of reviewer only, one of the kinds `reading` lists under `who`, or none for
    /// every reviewer.
    kind: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SaveSettings {
    /// Every setting, as `settings` gives them.
    settings: settings::Settings,
    /// Whether every game read is prepared for search by meaning too.
    search_every_game: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct FreeRoom {
    /// The game to remove from, or none to remove that part from every game.
    app_id: Option<u32>,
    /// What to remove.
    what: storage::Removal,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RemoveModel {
    /// The model's key, as `storage` lists it.
    key: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct OneGroup {
    /// The group's name, as `groups` gives it.
    name: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SaveGroups {
    /// Every group, as `groups` gives them. A group left out is deleted.
    groups: cockpit::Groups,
}

/// A page of the window.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Page {
    /// What moved, what is running and what needs a look.
    Cockpit,
    /// Every game kept.
    Library,
    /// Finding a game on Steam to add.
    Finder,
    /// How the app runs.
    Settings,
    /// The AI assistants it is added to, and the HTTP server.
    Assistants,
    /// What the library and the models take on disk.
    Storage,
    /// This copy's version and the newest release.
    About,
    /// One game's page. Needs `app_id`.
    Game,
    /// Games side by side. Needs `app_ids`.
    Compare,
    /// What players say across one group of games. Needs `group`.
    Group,
    /// The reviews behind one subject of a read game. Needs `app_id` and `subject`.
    Subject,
    /// A search of a read game's claims. Needs `app_id` and `query`.
    Search,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Show {
    /// Which page of the window to show.
    page: Page,
    /// The game, for a game's page, a subject or a search.
    app_id: Option<u32>,
    /// The games to compare.
    app_ids: Option<Vec<u32>>,
    /// The group's name, as `groups` gives it.
    group: Option<String>,
    /// The subject's id, as `reading` gives it.
    subject: Option<String>,
    /// "praise", "complaint" or "neutral", to open a subject on one side.
    side: Option<String>,
    /// The words to search a game for.
    query: Option<String>,
}

impl Show {
    fn missing(&self) -> Option<&'static str> {
        match self.page {
            Page::Game | Page::Subject | Page::Search if self.app_id.is_none() => Some("app_id"),
            Page::Compare if self.app_ids.as_ref().is_none_or(Vec::is_empty) => Some("app_ids"),
            Page::Group if self.group.is_none() => Some("group"),
            Page::Subject if self.subject.is_none() => Some("subject"),
            Page::Search if self.query.is_none() => Some("query"),
            _ => None,
        }
    }
}

const fn picture_type(bytes: &[u8]) -> &'static str {
    match bytes {
        [0x89, b'P', b'N', b'G', ..] => "image/png",
        [
            b'R',
            b'I',
            b'F',
            b'F',
            _,
            _,
            _,
            _,
            b'W',
            b'E',
            b'B',
            b'P',
            ..,
        ] => "image/webp",
        _ => "image/jpeg",
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "one entry per window command, each a few lines; split up, the list stops being one to check"
)]
fn entries() -> Vec<Entry> {
    use Effect::{Changes, Looks, Opens, Removes};
    vec![
        tool(
            "library",
            Looks,
            "Lists every game kept, with the library folder: how far each has got (downloaded, read), its figures, its latest change, its groups and whether Steam has new reviews. Use it for games already here, and find_games for games on the store.",
            |app, Nothing {}| library(app),
        ),
        tool(
            "overview",
            Looks,
            "Sums up the whole library: what changed since the person last looked, running jobs, games not read or with new reviews, and what this machine reads with. Start here for news across games. library lists every game, and since_last_look covers one.",
            |app, Nothing {}| cockpit::overview(app),
        ),
        tool(
            "look_up",
            Looks,
            "What the Steam store says about a game now: its name, how many reviews it has and their verdict.",
            |app, OneGame { app_id }| super::look_up(app, app_id),
        ),
        tool(
            "find_games",
            Looks,
            "Searches the Steam store by name and gives matching games with their app ids. Use it to get the app id other tools need. library lists the games already kept.",
            |_, Words { words }| super::find_games(words),
        ),
        answering(
            "art",
            Looks,
            "Gets a game's header picture from the Steam store, as an image, and keeps it on this machine. Use look_up for the store's figures instead.",
            |app, OneGame { app_id }| async move {
                let bytes = super::art_bytes(&app, app_id).await?;
                let kind = picture_type(&bytes);
                Ok(vec![ContentBlock::image(
                    base64::engine::general_purpose::STANDARD.encode(bytes),
                    kind,
                )])
            },
        ),
        tool(
            "reading",
            Looks,
            "A read game's figures: every subject, how often players raise, praise and criticise it, and the terms that stand out. Where the game is prepared for search by meaning, also the writer's paragraph and the themes said most widely on each side. Monthly figures, kinds of reviewer and languages come when asked for.",
            |app, asked: ReadingAsked| {
                off_thread_trying(move || {
                    let found = super::reading(app, asked.app_id)?;
                    as_asked(&found, &asked)
                })
            },
        ),
        tool(
            "induced",
            Looks,
            "Lists things players of a downloaded game talk about that the fixed subjects of reading do not name, with quoted reviews. An empty list means this copy has none for the game, which is usual.",
            |app, OneGame { app_id }| off_thread_trying(move || super::induced(app, app_id)),
        ),
        tool(
            "who_wrote",
            Looks,
            "Compares how two kinds of reviewer of one read game write about each subject, or one kind against everyone else. Take the kinds from reading with who set to true. Use compare to set games side by side instead.",
            |app,
             WhoWrote {
                 app_id,
                 these,
                 others,
             }| off_thread_trying(move || who::who_wrote(app, app_id, these, others)),
        ),
        tool(
            "claims_behind",
            Looks,
            "A page of the claims behind one subject of a read game, each with its review. It can narrow to one side, term, kind of reviewer or theme. Use it to read what players say on a subject that reading lists, search_game to find a word or phrase, and who_wrote for figures that compare kinds of reviewer.",
            |app, a: ClaimsBehind| {
                super::claims_behind(
                    app, a.app_id, a.subject, a.side, a.term, a.who, a.theme, a.from, a.count,
                )
            },
        ),
        tool(
            "search_game",
            Looks,
            "Finds the claims of a read game that contain the words given, counted by side and subject, and gives one page of them. Use it for a particular word or phrase, search_by_meaning for an idea worded differently, and claims_behind for a whole subject.",
            |app, a: SearchGame| async move {
                let last = app.state::<LastSearch>();
                super::search_game(
                    app.clone(),
                    last,
                    a.app_id,
                    a.query,
                    a.side,
                    a.subject,
                    a.from,
                    a.count,
                )
                .await
            },
        ),
        tool(
            "meaning_offer",
            Looks,
            "Says whether a read game is ready for search_by_meaning and what preparing it would take on this machine: time, disk, download, and any job already doing it. It gives a time only once this machine has timed a preparation. It starts nothing. To prepare it, call queue with a prepare task.",
            |app, OneGame { app_id }| {
                off_thread_trying(move || {
                    let work = app.state::<work::Work>();
                    super::meaning_offer(app.clone(), work, app_id)
                })
            },
        ),
        tool(
            "choose_meaning",
            Changes,
            "Sets whether every game read from now on is also prepared for search by meaning.",
            |app, ChooseMeaning { every_game }| {
                off_thread_trying(move || super::choose_meaning(app, every_game))
            },
        ),
        tool(
            "writer_offer",
            Looks,
            "Says whether preparing a game also writes a paragraph of what stands out, and how much of the writer model is still to download. choose_writer changes it. meaning_offer prices one game's preparation.",
            |app, Nothing {}| off_thread(move || super::writer_offer(app)),
        ),
        tool(
            "choose_writer",
            Changes,
            "Sets whether preparing a game for search by meaning also writes a paragraph of what stands out, with a model on this machine.",
            |app, ChooseWriter { write }| {
                off_thread_trying(move || super::choose_writer(app, write))
            },
        ),
        tool(
            "search_by_meaning",
            Looks,
            "Finds up to 50 claims of a prepared game closest in meaning to the query, best first, leaving out those search_game finds by its words. The game must be prepared first: queue a prepare task and wait until work shows it done. This fails while another game is being prepared.",
            |app, a: ByMeaning| async move {
                let models = app.state::<Models>();
                let last = app.state::<LastSearch>();
                super::search_by_meaning(app.clone(), models, last, a.app_id, a.query).await
            },
        ),
        tool(
            "read_offer",
            Looks,
            "Says which reader this machine reads with, whether it is here and how much is left to download. On a machine reading on the processor it also estimates a game's reading time for each reader size it has timed here, and gives none for the others. reader_options compares the sizes themselves.",
            |app, ReadOffer { app_id, language }| {
                off_thread_trying(move || super::read_offer(app, app_id, language))
            },
        ),
        tool(
            "game_updates",
            Looks,
            "Lists the updates a game's developer has posted on Steam, as fetched by the game's last download or update job, with each update's id, title, date and link. Pass an id to before_after to see what moved in the reviews around it.",
            |app, OneGame { app_id }| off_thread(move || game_updates::game_updates(app, app_id)),
        ),
        tool(
            "before_after",
            Looks,
            "Compares each subject's figures in a read game's reviews from the four weeks before one developer update with the four weeks after. Get the update's id from game_updates. Use since_last_look for what is new to the person instead.",
            |app, BeforeAfter { app_id, gid, kind }| {
                game_updates::before_after(app, app_id, gid, kind)
            },
        ),
        tool(
            "since_last_look",
            Looks,
            "What moved in one game since the person's last look at its page, or at the cockpit if they never opened the page, as it stood when the app started. A look during this run, theirs or by looked, counts from the next start. Gives the reviews downloaded and read since and the figures that clearly moved, or null if there was no look. Use it for what is new to them in one game, overview for every game, before_after for the weeks around a developer update, and game_updates to list those updates.",
            |app, OneGame { app_id }| since::since_last_look(app, app_id),
        ),
        tool(
            "looked",
            Changes,
            "Marks a game's page, or the cockpit when no game is named, as seen now. Notifications count from this look at once, but overview, since_last_look and the cockpit only from the next app start.",
            |app, MaybeGame { app_id }| since::looked(app, app_id),
        ),
        tool(
            "compare",
            Looks,
            "Sets read games side by side and gives, for each, its reviews, the share recommending it and every subject's counts. Use it for games you name, group_reading for a saved group, and who_wrote for kinds of reviewer within one game.",
            |app, SomeGames { app_ids }| cockpit::compare(app, app_ids),
        ),
        tool(
            "groups",
            Looks,
            "Lists the person's saved groups of games, each with its name and app ids. group_reading gives what players of one group say, and save_groups changes the groups.",
            |app, Nothing {}| off_thread(move || cockpit::groups(app)),
        ),
        tool(
            "group_reading",
            Looks,
            "Adds up what players say across the read games of one saved group: each subject's share, praise and complaint, and which games raise it most, with unread games listed. Take the name from groups, and use compare for games not in a group.",
            |app, OneGroup { name }| cockpit::group_reading(app, name),
        ),
        tool(
            "save_groups",
            Removes,
            "Replaces all the person's groups of games with the ones given, so a group left out is deleted. Read them with groups first. Nameless and repeated names are dropped.",
            |app, SaveGroups { groups }| {
                off_thread_trying(move || cockpit::save_groups(app, groups))
            },
        ),
        tool(
            "work",
            Looks,
            "Shows the jobs already queued: what each is, its state, progress and time left. It starts nothing, which queue does. Without app_id it gives every running job and a few of each other state, counting those left out.",
            |app, asked: WorkAsked| {
                off_thread(move || work_as_asked(work::work(app.state::<work::Work>()), &asked))
            },
        ),
        tool(
            "queue",
            Changes,
            "Starts jobs: downloads, updates, reads, recounts, preparations for search by meaning, checks, model downloads and exports. An export takes a full path, or with none the person is asked where to save and the call waits. Returns the ids in order, one per game for an update of every game, with null for an export the person cancelled. Follow them with work.",
            |app, Tasks { tasks }| queue(app, tasks),
        ),
        tool(
            "stop_job",
            Changes,
            "Stops a job, or takes it off the board if it has not started.",
            |app, OneJob { id }| off_thread_trying(move || work::stop_job(app.clone(), id)),
        ),
        tool(
            "clear_finished",
            Changes,
            "Takes every done, failed and stopped job off the board. Their messages go, and open_report can no longer open their reports. Queued and running jobs stay, as do games and saved files. Use it to tidy the board once work has shown what you need.",
            |app, Nothing {}| off_thread(move || work::clear_finished(app)),
        ),
        tool(
            "open_report",
            Changes,
            "Opens a finished report job's page in the person's browser.",
            |app, OneJob { id }| off_thread_trying(move || work::open_report(app.clone(), id)),
        ),
        tool(
            "settings",
            Looks,
            "Returns the app's settings, such as reader size, graphics card share, first-reading language and checks, plus the library folder, the MCP clients on this computer and the HTTP server's address. save_settings changes them.",
            |app, Nothing {}| off_thread(move || settings::settings(app)),
        ),
        tool(
            "save_settings",
            Changes,
            "Replaces every setting at once, so give all of them.",
            |app,
             SaveSettings {
                 settings: chosen,
                 search_every_game,
             }| {
                off_thread_trying(move || settings::save_settings(app, chosen, search_every_game))
            },
        ),
        tool(
            "new_http_token",
            Changes,
            "Draws a new token for the HTTP server and returns the settings with it. Clients holding the old token are shut out.",
            |app, Nothing {}| off_thread_trying(move || settings::new_http_token(app)),
        ),
        tool(
            "connect_client",
            Changes,
            "Adds this copy of the app to an MCP client's configuration and returns the settings. The client can reach the open app from then on.",
            |app, OneClient { client }| {
                off_thread_trying(move || settings::connect_client(app, client))
            },
        ),
        tool(
            "disconnect_client",
            Changes,
            "Removes the steamgauge entry from one MCP client's configuration file, which settings names, and returns the settings. Other entries stay. Restart the client so that it drops the server. connect_client adds it back. Use it when the person no longer wants that assistant to reach the app.",
            |app, OneClient { client }| {
                off_thread_trying(move || settings::disconnect_client(app, client))
            },
        ),
        tool(
            "reader_options",
            Looks,
            "Lists the reader sizes, how accurate each is, what it needs and has left to download, whether it runs on this machine, and the free room. read_offer is about reading one game.",
            |app, Nothing {}| off_thread(move || settings::reader_options(app)),
        ),
        tool(
            "storage",
            Looks,
            "Measures what the library and the models take on disk, per game and per part, with the free room on each drive. It removes nothing: free_room and remove_model do.",
            |app, Nothing {}| async move { Ok::<_, String>(storage::storage(app).await) },
        ),
        tool(
            "free_room",
            Removes,
            "Deletes one part of a game's files, or the whole game, to free disk space. Without app_id it does so for every game. Check storage first and ask the person. Reads and search preparations can be made again and reviews downloaded again as Steam has them then, but removed earlier downloads cannot be got back.",
            |app, FreeRoom { app_id, what }| async move {
                let work = app.state::<work::Work>();
                storage::free_room(app.clone(), work, app_id, what).await
            },
        ),
        tool(
            "remove_model",
            Removes,
            "Deletes one downloaded model, named by its key from storage, to free disk space. It refuses while a job may need the model, a job that needs it later downloads it again, and removing the writer turns paragraphs off.",
            |app, RemoveModel { key }| async move {
                let work = app.state::<work::Work>();
                storage::remove_model(app.clone(), work, key).await
            },
        ),
        tool(
            "about",
            Looks,
            "Tells this copy's version, how it was installed and checked, the newer release last heard of, the version it was updated from, and who makes it and where. It asks nothing online: check_for_updates asks GitHub, and whats_new lists the changes.",
            |app, Nothing {}| off_thread(move || newer::about(app)),
        ),
        tool(
            "whats_new",
            Looks,
            "Lists what changed in each release, from this version to a newer one, or else since the version this copy was updated from, asking GitHub's releases API. It gives nothing where there is neither. about gives the versions alone.",
            |app, Nothing {}| newer::whats_new(app),
        ),
        tool(
            "saw_what_changed",
            Changes,
            "Records that the person has seen what changed in the last update, so the sidebar stops pointing at it.",
            |app, Nothing {}| off_thread_trying(move || newer::saw_what_changed(app)),
        ),
        tool(
            "open_notices",
            Opens,
            "Opens the licences and notices of the open-source software SteamGauge is built on, in the system's text viewer.",
            |app, Nothing {}| off_thread_trying(move || newer::open_notices(app)),
        ),
        tool(
            "check_for_updates",
            Changes,
            "Asks GitHub now for the newest SteamGauge release and returns what `about` returns.",
            |app, Nothing {}| newer::check_for_updates(app),
        ),
        tool(
            "update_state",
            Looks,
            "Says where an update of SteamGauge stands (idle, downloading, verifying, installing or failed) and, when idle, what keeps this copy from updating itself. Check it after update_now. about says whether a newer release exists.",
            |app, Nothing {}| off_thread(move || update::update_state(app)),
        ),
        tool(
            "update_now",
            Changes,
            "Updates SteamGauge to the newest release once its build provenance verifies, then restarts it. The next call reaches the new version. While work someone started is queued or running it installs nothing, and update_state says why.",
            |app, Nothing {}| off_thread(move || update::update_now(app)),
        ),
        tool(
            "show_update_file",
            Changes,
            "Opens the system's file manager at a verified update the app could not install, so the person can install it by hand.",
            |app, Nothing {}| off_thread_trying(move || update::show_update_file(app)),
        ),
        tool(
            "show",
            Opens,
            "Brings the app's window to the front on one page, so the person sees it. Use it to put a result in front of them. game, subject and search need app_id. subject also needs subject, and search needs query. compare needs app_ids, and group needs group. Other pages need only page.",
            |app, page: Show| async move {
                if let Some(missing) = page.missing() {
                    return Err(format!("that page needs {missing}"));
                }
                bring_forward(&app);
                app.emit("show", &page).map_err(text)
            },
        ),
    ]
}

static TOOLS: LazyLock<Vec<Entry>> = LazyLock::new(entries);

fn tool_called(name: &str) -> Option<&'static Entry> {
    TOOLS.iter().find(|entry| entry.tool.name == name)
}

#[derive(Clone)]
pub(super) struct Server {
    app: AppHandle,
}

impl Server {
    pub(super) const fn new(app: AppHandle) -> Self {
        Self { app }
    }
}

pub(crate) fn reference() -> Vec<crate::reference::Tool> {
    entries()
        .into_iter()
        .map(|entry| crate::reference::Tool {
            name: entry.tool.name.to_string(),
            description: entry
                .tool
                .description
                .as_deref()
                .unwrap_or_default()
                .to_owned(),
            read_only: entry.effect == Effect::Looks,
            destructive: entry.effect == Effect::Removes,
            input: serde_json::Value::Object((*entry.tool.input_schema).clone()),
        })
        .collect()
}

pub(super) fn server_config() -> ServerConfig {
    ServerConfig::new(
        ServerCapabilities::builder()
            .enable_tools()
            .enable_prompts()
            .build(),
    )
    .with_server_info(Implementation::new("steamgauge", env!("CARGO_PKG_VERSION")))
    .with_instructions(INSTRUCTIONS)
}

pub(super) fn tool_list() -> ListToolsResult {
    ListToolsResult::with_all_items(TOOLS.iter().map(|entry| entry.tool.clone()).collect())
}

impl ServerHandler for Server {
    fn get_info(&self) -> ServerConfig {
        server_config()
    }

    fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> impl Future<Output = Result<ListToolsResult, ErrorData>> + Send + '_ {
        std::future::ready(Ok(tool_list()))
    }

    fn list_prompts(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> impl Future<Output = Result<ListPromptsResult, ErrorData>> + Send + '_ {
        std::future::ready(Ok(crate::prompts::list()))
    }

    fn get_prompt(
        &self,
        request: GetPromptRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> impl Future<Output = Result<GetPromptResponse, ErrorData>> + Send + '_ {
        std::future::ready(
            crate::prompts::get(&request.name, request.arguments.as_ref()).map(Into::into),
        )
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let Some(entry) = tool_called(&request.name) else {
            return Err(ErrorData::invalid_params(
                format!("SteamGauge has no tool called {}", request.name),
                None,
            ));
        };
        let answer = (entry.call)(self.app.clone(), request.arguments.unwrap_or_default()).await;
        if entry.effect.steers() {
            let _ = self.app.emit("steered", ());
        }
        Ok(match answer {
            Ok(content) => CallToolResult::success(content),
            Err(why) => CallToolResult::error(vec![ContentBlock::text(with_the_step(why))]),
        }
        .into())
    }
}

pub(super) fn bring_forward(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
    }
}

pub(super) fn start(app: &AppHandle) {
    bring_forward(app);
    let listening = app.clone();
    tauri::async_runtime::spawn(async move {
        if let Err(error) = listen(&listening).await {
            eprintln!("the MCP server could not start: {error}");
        }
    });
}

pub(super) fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::new(), |mut spelled, byte| {
        let _ = write!(spelled, "{byte:02x}");
        spelled
    })
}

#[cfg(windows)]
fn bind(_local: &Path) -> io::Result<(Listener, String)> {
    let mut drawn = [0_u8; 16];
    getrandom::fill(&mut drawn).map_err(io::Error::other)?;
    let written = format!("steamgauge-mcp-{}", hex(&drawn));
    let listener = ListenerOptions::new()
        .name(socket_name(&written)?)
        .create_tokio()?;
    Ok((listener, written))
}

#[cfg(unix)]
fn bind(local: &Path) -> io::Result<(Listener, String)> {
    use std::os::unix::fs::PermissionsExt as _;
    let folder = local.join("mcp");
    std::fs::create_dir_all(&folder)?;
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o700))?;
    let written = folder.join("socket").to_string_lossy().into_owned();
    let listener = ListenerOptions::new()
        .name(socket_name(&written)?)
        .try_overwrite(true)
        .create_tokio()?;
    Ok((listener, written))
}

async fn listen(app: &AppHandle) -> io::Result<()> {
    let local = app.path().app_local_data_dir().map_err(io::Error::other)?;
    std::fs::create_dir_all(&local)?;
    let (listener, written) = bind(&local)?;
    let file = rendezvous(&local);
    steamgauge_core::whole_file::write(&file, written.as_bytes())?;
    loop {
        let stream = listener.accept().await?;
        tauri::async_runtime::spawn(serve(app.clone(), stream));
    }
}

async fn serve(app: AppHandle, stream: Stream) {
    if let Ok(running) = Server::new(app).serve(stream).await {
        let _ = running.waiting().await;
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    fn window_commands() -> Vec<String> {
        let source = include_str!("mod.rs");
        let list = source
            .split("generate_handler![")
            .nth(1)
            .and_then(|rest| rest.split(']').next())
            .expect("the window registers its commands");
        list.split(',')
            .map(|path| {
                path.trim()
                    .rsplit("::")
                    .next()
                    .unwrap_or_default()
                    .to_owned()
            })
            .filter(|name| !name.is_empty())
            .collect()
    }

    #[test]
    fn a_reading_gives_ten_themes_a_side_and_the_rest_only_when_asked() {
        let found = serde_json::json!({
            "app_id": 1,
            "subjects": [{ "id": "price" }],
            "themes": {
                "praise": (0..15).collect::<Vec<u32>>(),
                "complaint": (0..3).collect::<Vec<u32>>(),
            },
            "months": [1],
            "who": { "kinds": [] },
            "languages": [1],
        });
        let asked = |themes, months, who, languages| ReadingAsked {
            app_id: 1,
            themes,
            months,
            who,
            languages,
        };

        let brief = as_asked(&found, &asked(None, false, false, false)).unwrap();
        assert_eq!(brief["themes"]["praise"].as_array().unwrap().len(), 10);
        assert_eq!(brief["themes"]["complaint"].as_array().unwrap().len(), 3);
        assert_eq!(brief["subjects"], found["subjects"]);
        for part in ["months", "who", "languages"] {
            assert!(brief.get(part).is_none(), "{part} given unasked");
        }

        let whole = as_asked(&found, &asked(Some(100), true, true, true)).unwrap();
        assert_eq!(whole, found);
        let one = as_asked(&found, &asked(Some(1), false, true, false)).unwrap();
        assert_eq!(one["themes"]["praise"], serde_json::json!([0]));
        assert!(one.get("who").is_some() && one.get("months").is_none());
    }

    fn board_job(id: u64, task: work::Task, state: work::State, ended: Option<i64>) -> work::Job {
        work::Job {
            id,
            task,
            name: String::new(),
            state,
            step: String::new(),
            unit: work::Unit::Reviews,
            done: 0.0,
            total: None,
            rate: None,
            left: None,
            note: None,
            queued: 0,
            started: None,
            ended,
            background: false,
        }
    }

    #[test]
    fn the_board_asked_about_a_game_gives_a_report_that_lists_it() {
        let report = board_job(
            1,
            work::Task::Export {
                app_ids: vec![3, 4],
                to: std::path::PathBuf::from("report.html"),
            },
            work::State::Queued,
            None,
        );
        let download = board_job(
            2,
            work::Task::Download { app_id: 4 },
            work::State::Queued,
            None,
        );
        let ids_for = |app_id| -> Vec<u64> {
            let asked = WorkAsked {
                app_id: Some(app_id),
                jobs: None,
            };
            work_as_asked(vec![report.clone(), download.clone()], &asked)["jobs"]
                .as_array()
                .unwrap()
                .iter()
                .map(|job| job["id"].as_u64().unwrap())
                .collect()
        };
        assert_eq!(ids_for(3), [1]);
        assert_eq!(ids_for(4), [1, 2]);
        assert_eq!(ids_for(5), Vec::<u64>::new());
    }

    #[test]
    fn the_board_gives_every_running_job_and_ten_of_each_other_state_unless_asked() {
        let job = |id: u64, app_id: u32, state: work::State, ended: Option<i64>| {
            board_job(id, work::Task::Download { app_id }, state, ended)
        };
        let mut board: Vec<work::Job> = (0..12)
            .map(|id| job(id, 1, work::State::Running, None))
            .collect();
        board.extend((12..42).map(|id| job(id, 2, work::State::Queued, None)));
        board.extend((42..57).map(|id| {
            let ended = i64::try_from(id).unwrap();
            job(id, 3, work::State::Done, Some(ended))
        }));
        board.push(job(57, 3, work::State::Failed, Some(1)));
        let ids = |given: &serde_json::Value| -> Vec<u64> {
            given["jobs"]
                .as_array()
                .unwrap()
                .iter()
                .map(|job| job["id"].as_u64().unwrap())
                .collect()
        };
        let asked = |app_id, jobs| WorkAsked { app_id, jobs };

        let brief = work_as_asked(board.clone(), &asked(None, None));
        let mut wanted: Vec<u64> = (0..22).collect();
        wanted.push(57);
        wanted.extend((47..57).rev());
        assert_eq!(ids(&brief), wanted);
        assert_eq!(
            brief["left_out"],
            serde_json::json!({ "queued": 20, "done": 5 })
        );

        let one_game = work_as_asked(board.clone(), &asked(Some(3), Some(1)));
        assert_eq!(ids(&one_game).len(), 16);
        assert_eq!(one_game["left_out"], serde_json::json!({}));

        let fewer = work_as_asked(board, &asked(None, Some(2)));
        assert_eq!(ids(&fewer).len(), 12 + 2 + 1 + 2);
    }

    const ANSWERED_BY: [(&str, &str); 6] = [
        ("games", "library"),
        ("newer_version", "about"),
        ("queue_reads", "queue"),
        ("queue_updates", "queue"),
        ("export_data", "queue"),
        ("export_report", "queue"),
    ];

    #[test]
    fn a_library_game_keeps_how_far_it_has_got() {
        let shelf = serde_json::json!({
            "path": "kept",
            "games": [{ "app_id": 1, "stage": "read" }],
        });
        let rows = serde_json::json!([{ "app_id": 1, "reviews": 3 }]);
        assert_eq!(
            with_stages(shelf, rows).unwrap(),
            serde_json::json!({
                "path": "kept",
                "games": [{ "app_id": 1, "reviews": 3, "stage": "read" }],
            })
        );
    }

    #[test]
    fn a_request_is_refused_whole_before_anything_is_queued() {
        let refusal = |tasks: serde_json::Value| {
            may_be_queued(&serde_json::from_value::<Vec<Asked>>(tasks).unwrap()).err()
        };
        assert_eq!(
            refusal(serde_json::json!([
                { "kind": "read", "app_id": 1 },
                { "kind": "export", "app_ids": [1] },
                { "kind": "update" },
            ])),
            None
        );
        let to = std::env::temp_dir().join("report.html");
        for export in [
            serde_json::json!({ "kind": "export", "app_ids": [] }),
            serde_json::json!({ "kind": "export", "app_ids": [], "to": to }),
        ] {
            assert_eq!(
                refusal(serde_json::json!([{ "kind": "read", "app_id": 1 }, export])).as_deref(),
                Some(
                    "an export needs at least one game, so nothing was queued. Give its app id \
                     in `app_ids`."
                )
            );
        }
        assert!(
            refusal(serde_json::json!([{ "kind": "export_data", "app_id": 1, "to": "x" }]))
                .is_some_and(|why| why.starts_with("x is not a full path"))
        );
    }

    #[test]
    fn a_job_that_fails_to_queue_names_the_ones_queued_before_it() {
        assert_eq!(stopped("no room".to_owned(), &[]), "no room");
        assert_eq!(
            stopped("no room".to_owned(), &[Some(4), None]),
            "no room. Queued before it: 4"
        );
        assert_eq!(stopped("no room".to_owned(), &[None]), "no room");
        assert_eq!(
            stopped("No room.".to_owned(), &[Some(4), None, Some(7)]),
            "No room. Queued before it: 4, 7"
        );
    }

    #[test]
    fn an_assistant_is_told_which_task_brings_what_is_missing() {
        for (why, kind) in [
            ("Download them first.", "download"),
            ("Read it first.", "read"),
            ("Prepare it first.", "prepare"),
        ] {
            assert_eq!(
                with_the_step(why.to_owned()),
                format!("{why} To do so, call queue with a {kind} task.")
            );
        }
        assert_eq!(with_the_step("no room".to_owned()), "no room");
    }

    #[test]
    fn queue_takes_a_whole_task_or_one_to_fill_in() {
        let asked = |task: serde_json::Value| serde_json::from_value::<Asked>(task);
        for whole in [
            serde_json::json!({ "kind": "read", "app_id": 1 }),
            serde_json::json!({ "kind": "update", "app_id": 1 }),
            serde_json::json!({ "kind": "export_data", "app_id": 1, "to": "x" }),
        ] {
            assert!(matches!(asked(whole), Ok(Asked::Task(_))));
        }
        for part in [
            serde_json::json!({ "kind": "read_as_before", "app_id": 1 }),
            serde_json::json!({ "kind": "update" }),
            serde_json::json!({ "kind": "export", "app_ids": [1] }),
            serde_json::json!({ "kind": "export_data", "app_id": 1 }),
        ] {
            assert!(matches!(asked(part), Ok(Asked::FilledIn(_))));
        }
        for wrong in [
            serde_json::json!({ "kind": "update", "appid": 1 }),
            serde_json::json!({ "kind": "export", "app_ids": [1], "path": "x" }),
        ] {
            assert!(asked(wrong).is_err());
        }
    }

    #[test]
    fn a_task_that_does_not_fit_says_what_is_wrong() {
        let why = |task: serde_json::Value| {
            serde_json::from_value::<Asked>(task)
                .err()
                .expect("the task is refused")
                .to_string()
        };
        let kinds = KINDS.join(", ");
        assert_eq!(
            why(serde_json::json!({ "kind": "dance", "app_id": 1 })),
            format!("there is no kind of task called `dance`, only {kinds}")
        );
        for unnamed in [serde_json::json!({ "app_id": 1 }), serde_json::json!(7)] {
            assert_eq!(
                why(unnamed),
                format!("a task needs a `kind`, one of {kinds}")
            );
        }
        for (task, said) in [
            (
                serde_json::json!({ "kind": "download" }),
                "the download task: missing field `app_id`",
            ),
            (
                serde_json::json!({ "kind": "export" }),
                "the export task: missing field `app_ids`",
            ),
            (
                serde_json::json!({ "kind": "export", "to": "x" }),
                "the export task: missing field `app_ids`",
            ),
            (
                serde_json::json!({ "kind": "update", "appid": 1 }),
                "the update task: unknown field `appid`. Give `app_id` for one game, one task each, or only `kind` to update every game in the library",
            ),
            (
                serde_json::json!({ "kind": "update", "app_ids": [1] }),
                "the update task: unknown field `app_ids`. Give `app_id` for one game, one task each, or only `kind` to update every game in the library",
            ),
            (
                serde_json::json!({ "kind": "update", "app_id": "x" }),
                "the update task: invalid type: string \"x\", expected u32",
            ),
            (
                serde_json::json!({ "kind": "export", "app_ids": [1], "path": "x" }),
                "the export task: unknown field `path`, the field for a path is `to`",
            ),
            (
                serde_json::json!({ "kind": "export_data", "app_id": 1, "path": "x" }),
                "the export_data task: unknown field `path`, the field for a path is `to`",
            ),
        ] {
            assert_eq!(why(task), said);
        }
    }

    #[test]
    fn the_kinds_named_are_the_kinds_the_schema_takes() {
        fn kinds(schema: &serde_json::Value, found: &mut BTreeSet<String>) {
            if let Some(kind) = schema["properties"]["kind"]["const"].as_str() {
                found.insert(kind.to_owned());
            }
            match schema {
                serde_json::Value::Object(fields) => {
                    for field in fields.values() {
                        kinds(field, found);
                    }
                }
                serde_json::Value::Array(items) => {
                    for item in items {
                        kinds(item, found);
                    }
                }
                _ => {}
            }
        }
        let schema = serde_json::to_value(schema_for_type::<Tasks>()).unwrap();
        let mut found = BTreeSet::new();
        kinds(&schema, &mut found);
        assert_eq!(found, KINDS.iter().map(|&kind| kind.to_owned()).collect());
    }

    #[test]
    fn every_window_command_is_a_tool_or_answered_by_one() {
        let tools: Vec<String> = entries()
            .iter()
            .map(|entry| entry.tool.name.to_string())
            .collect();
        let missing: Vec<String> = window_commands()
            .into_iter()
            .filter(|command| {
                let answering = ANSWERED_BY
                    .iter()
                    .find(|(answered, _)| answered == command)
                    .map_or(command.as_str(), |(_, tool)| tool);
                !tools.iter().any(|tool| tool == answering)
            })
            .collect();
        assert!(missing.is_empty(), "no tool for {missing:?}");
    }

    #[test]
    fn tool_names_are_unique_and_every_input_is_an_object() {
        let mut seen = std::collections::HashSet::new();
        for entry in entries() {
            assert!(
                seen.insert(entry.tool.name.clone()),
                "{} twice",
                entry.tool.name
            );
            assert_eq!(
                entry.tool.input_schema.get("type"),
                Some(&serde_json::json!("object")),
                "{}",
                entry.tool.name
            );
        }
    }

    #[test]
    fn a_tool_without_arguments_offers_the_empty_object_alone() {
        let entries = entries();
        let library = entries
            .iter()
            .find(|entry| entry.tool.name == "library")
            .expect("the library tool");
        assert_eq!(
            serde_json::Value::Object((*library.tool.input_schema).clone()),
            serde_json::json!({
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "additionalProperties": false,
                "title": "Nothing",
                "type": "object",
            })
        );
    }

    #[test]
    fn only_removals_are_marked_destructive_and_only_looks_read_only() {
        for entry in entries() {
            let notes = entry
                .tool
                .annotations
                .expect("every tool says what it does");
            assert_eq!(notes.read_only_hint, Some(entry.effect == Effect::Looks));
            assert_eq!(
                notes.destructive_hint,
                Some(entry.effect == Effect::Removes)
            );
        }
    }

    #[test]
    fn a_page_that_needs_a_game_says_so() {
        let show = |page| Show {
            page,
            app_id: None,
            app_ids: None,
            group: None,
            subject: None,
            side: None,
            query: None,
        };
        assert_eq!(show(Page::Game).missing(), Some("app_id"));
        assert_eq!(show(Page::Compare).missing(), Some("app_ids"));
        assert_eq!(show(Page::Group).missing(), Some("group"));
        assert_eq!(show(Page::Library).missing(), None);
        let subject = Show {
            app_id: Some(10),
            ..show(Page::Subject)
        };
        assert_eq!(subject.missing(), Some("subject"));
        let search = Show {
            app_id: Some(10),
            ..show(Page::Search)
        };
        assert_eq!(search.missing(), Some("query"));
        let empty = Show {
            app_ids: Some(Vec::new()),
            ..show(Page::Compare)
        };
        assert_eq!(empty.missing(), Some("app_ids"));
    }

    #[test]
    fn a_page_given_what_it_needs_misses_nothing() {
        let show = |page| Show {
            page,
            app_id: Some(10),
            app_ids: Some(vec![10, 20]),
            group: Some("Co-op".to_owned()),
            subject: Some("story".to_owned()),
            side: None,
            query: Some("dragons".to_owned()),
        };
        for page in [
            Page::Game,
            Page::Compare,
            Page::Group,
            Page::Subject,
            Page::Search,
        ] {
            assert_eq!(show(page).missing(), None);
        }
    }

    #[test]
    fn the_reference_marks_each_tool_as_the_server_does() {
        let marked = reference();
        for entry in entries() {
            let tool = marked
                .iter()
                .find(|tool| tool.name == entry.tool.name)
                .expect("every tool is in the reference");
            assert_eq!(tool.read_only, entry.effect == Effect::Looks);
            assert_eq!(tool.destructive, entry.effect == Effect::Removes);
        }
    }

    #[test]
    fn the_server_introduces_itself_with_its_tools_prompts_and_instructions() {
        let config = server_config();
        assert_eq!(config.server_info.name, "steamgauge");
        assert_eq!(config.instructions.as_deref(), Some(INSTRUCTIONS));
        assert!(config.capabilities.tools.is_some());
        assert!(config.capabilities.prompts.is_some());
    }

    #[test]
    fn a_call_finds_the_tool_it_names_and_none_it_does_not() {
        let first = entries()
            .first()
            .map(|entry| entry.tool.name.to_string())
            .unwrap();
        let last = entries()
            .last()
            .map(|entry| entry.tool.name.to_string())
            .unwrap();
        assert_eq!(tool_called(&first).unwrap().tool.name, first);
        assert_eq!(tool_called(&last).unwrap().tool.name, last);
        assert!(tool_called("no such tool").is_none());
        for (name, said) in [
            ("read_offer", "has timed here"),
            ("meaning_offer", "has timed a preparation"),
        ] {
            let tool = &tool_called(name).unwrap().tool;
            assert!(
                tool.description.as_deref().unwrap().contains(said),
                "{name}"
            );
        }
    }

    #[test]
    fn only_a_tool_that_looks_leaves_the_page_as_it_was() {
        assert!(!Effect::Looks.steers());
        assert!(!Effect::Opens.steers());
        assert!(Effect::Changes.steers());
        assert!(Effect::Removes.steers());
    }

    #[test]
    fn a_picture_is_named_by_its_first_bytes() {
        assert_eq!(picture_type(&[0xff, 0xd8, 0xff]), "image/jpeg");
        assert_eq!(picture_type(b"\x89PNG\r\n"), "image/png");
        assert_eq!(picture_type(b"RIFF\0\0\0\0WEBPVP8"), "image/webp");
    }

    #[test]
    fn a_drawn_name_is_spelled_in_hex() {
        assert_eq!(hex(&[0, 15, 255]), "000fff");
    }

    fn folder() -> std::path::PathBuf {
        let mut drawn = [0_u8; 8];
        getrandom::fill(&mut drawn).unwrap();
        let folder = std::env::temp_dir().join(format!("steamgauge-bridge-{}", hex(&drawn)));
        std::fs::create_dir_all(&folder).unwrap();
        folder
    }

    async fn tools_seen_by(lifecycle: rmcp::service::ClientLifecycleMode) -> Vec<String> {
        let (server_end, client_end) = tokio::io::duplex(1 << 16);
        let local = folder();
        let server = tokio::spawn(async move {
            let running = crate::mcp::Bridge::new(local)
                .serve(server_end)
                .await
                .expect("the server starts");
            let _ = running.waiting().await;
        });
        let client = rmcp::service::serve_client_with_lifecycle((), client_end, lifecycle)
            .await
            .expect("the handshake succeeds");
        let tools = client.list_all_tools().await.expect("the tools are listed");
        client.cancel().await.expect("the client closes");
        server.await.expect("the server ends");
        tools
            .into_iter()
            .map(|tool| tool.name.to_string())
            .collect()
    }

    fn every_tool() -> Vec<String> {
        entries()
            .iter()
            .map(|entry| entry.tool.name.to_string())
            .collect()
    }

    #[tokio::test]
    async fn a_client_of_the_discover_protocol_sees_every_tool() {
        let seen = tools_seen_by(rmcp::service::ClientLifecycleMode::Discover {
            preferred_versions: vec![rmcp::model::ProtocolVersion::V_2026_07_28],
        })
        .await;
        assert_eq!(seen, every_tool());
    }

    #[tokio::test]
    async fn a_client_of_the_earlier_handshake_sees_every_tool() {
        let seen = tools_seen_by(rmcp::service::ClientLifecycleMode::Initialize).await;
        assert_eq!(seen, every_tool());
    }

    struct Open;

    impl ServerHandler for Open {
        fn get_info(&self) -> ServerConfig {
            server_config()
        }

        fn call_tool(
            &self,
            request: CallToolRequestParams,
            _context: RequestContext<RoleServer>,
        ) -> impl Future<Output = Result<CallToolResponse, ErrorData>> + Send + '_ {
            std::future::ready(Ok(CallToolResult::success(vec![ContentBlock::text(
                request.name.to_string(),
            )])
            .into()))
        }
    }

    fn open_app(local: &Path) -> tokio::task::JoinHandle<()> {
        let (listener, written) = bind(local).unwrap();
        std::fs::write(rendezvous(local), written).unwrap();
        tokio::spawn(async move {
            let stream = listener.accept().await.unwrap();
            let running = Open.serve(stream).await.unwrap();
            let _ = running.waiting().await;
        })
    }

    fn asking(name: &'static str) -> CallToolRequestParams {
        CallToolRequestParams::new(name)
    }

    fn said(answer: CallToolResponse) -> (bool, String) {
        let CallToolResponse::Complete(result) = answer else {
            panic!("the call asked for more input");
        };
        let text = result
            .content
            .iter()
            .filter_map(|block| block.as_text().map(|text| text.text.clone()))
            .collect();
        (result.is_error.unwrap_or(false), text)
    }

    #[tokio::test]
    async fn a_call_while_the_app_is_closed_says_to_ask_the_person() {
        let bridge = crate::mcp::Bridge::new(folder());
        let (failed, text) = said(bridge.call(asking("library")).await.unwrap());
        assert!(failed);
        assert_eq!(text, crate::mcp::CLOSED);
    }

    #[tokio::test]
    async fn a_call_reaches_the_open_app_and_a_closed_one_is_said() {
        let local = folder();
        let app = open_app(&local);
        let bridge = crate::mcp::Bridge::new(local.clone());
        assert_eq!(
            said(bridge.call(asking("library")).await.unwrap()),
            (false, "library".to_owned())
        );
        app.abort();
        let _ = app.await;
        let (failed, text) = said(bridge.call(asking("library")).await.unwrap());
        assert!(failed);
        assert!(
            text == crate::mcp::CLOSED || text == crate::mcp::CLOSED_DURING,
            "{text}"
        );
        let (_, text) = said(bridge.call(asking("library")).await.unwrap());
        assert_eq!(text, crate::mcp::CLOSED);
    }

    async fn call_seen_by(lifecycle: rmcp::service::ClientLifecycleMode) -> CallToolResult {
        let local = folder();
        let _app = open_app(&local);
        let (server_end, client_end) = tokio::io::duplex(1 << 16);
        let server = tokio::spawn(async move {
            let running = crate::mcp::Bridge::new(local)
                .serve(server_end)
                .await
                .expect("the server starts");
            let _ = running.waiting().await;
        });
        let client = rmcp::service::serve_client_with_lifecycle((), client_end, lifecycle)
            .await
            .expect("the handshake succeeds");
        let answer = client
            .call_tool_once(asking("library"))
            .await
            .expect("the call is answered");
        client.cancel().await.expect("the client closes");
        server.await.expect("the server ends");
        let CallToolResponse::Complete(result) = answer else {
            panic!("the call asked for more input");
        };
        result
    }

    #[tokio::test]
    async fn a_client_of_the_discover_protocol_is_told_a_call_through_the_bridge_is_complete() {
        let result = call_seen_by(rmcp::service::ClientLifecycleMode::Discover {
            preferred_versions: vec![rmcp::model::ProtocolVersion::V_2026_07_28],
        })
        .await;
        assert_eq!(result.result_type, Some(rmcp::model::ResultType::COMPLETE));
        assert_eq!(said(result.into()), (false, "library".to_owned()));
    }

    #[tokio::test]
    async fn a_client_of_the_earlier_handshake_gets_a_call_through_the_bridge_in_its_shape() {
        let result = call_seen_by(rmcp::service::ClientLifecycleMode::Initialize).await;
        assert_eq!(result.result_type, None);
        assert_eq!(said(result.into()), (false, "library".to_owned()));
    }

    #[tokio::test]
    async fn an_app_opened_again_is_reached_again() {
        let local = folder();
        let first = open_app(&local);
        let bridge = crate::mcp::Bridge::new(local.clone());
        assert!(!said(bridge.call(asking("library")).await.unwrap()).0);
        first.abort();
        let _ = first.await;
        let _ = bridge.call(asking("library")).await;
        let _second = open_app(&local);
        assert_eq!(
            said(bridge.call(asking("work")).await.unwrap()),
            (false, "work".to_owned())
        );
    }
}
