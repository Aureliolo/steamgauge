pub mod api;
pub mod before_after;
mod bounded;
pub mod capture;
pub mod card;
pub mod claims;
pub mod claimset;
pub mod crawl;
pub mod current_format;
pub mod diverse;
pub mod drawn_text;
pub mod embed;
pub mod export;
pub mod facts;
pub mod figure_text;
pub mod gold;
pub mod group;
pub mod html;
mod http;
pub mod induced;
mod lock_file;
pub mod meaning;
pub mod measure;
pub mod model;
pub mod moves;
pub mod newer_version;
pub mod query;
pub mod rare_subjects;
pub mod read;
pub mod reader;
pub mod reading_time;
pub mod release_notes;
pub mod reliability;
pub mod report;
pub mod said;
pub mod search;
pub mod search_models;
#[cfg(feature = "self-update")]
pub mod self_update;
pub mod serve;
pub mod shard;
pub mod since;
pub mod state;
pub mod taxonomy;
pub mod themes;
pub mod time;
pub mod uncensored_pool;
pub mod updates;
pub mod who;
pub mod whole_file;
pub mod writer;

#[cfg(test)]
use steamgauge_stand_ins::{stand_in, tempdir, tiny_model};

pub use api::{DEFAULT_PACE, Listing, Page, QuerySummary, SteamClient};
pub use capture::CaptureWriter;
pub use crawl::{CrawlOptions, CrawlReport, Progress, StopReason, crawl};
pub use embed::{DEFAULT_BATCH_SIZE, EmbedReport, Embedder, embed_corpus};
pub use lock_file::FileLock;
pub use measure::{ClaimAgreement, SubjectAgreement, agreement};
pub use model::{Encoder, Precision};
pub use query::{ReviewQuery, SortOrder};
pub use read::{ReadOptions, ReadReport, read_corpus};
pub use reader::ClaimReader;
pub use shard::{DEFAULT_SHARD_TARGET, Shard};
pub use state::CrawlState;
pub use taxonomy::{Category, SHEET};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("http request failed: {}", crate::http::explained(.0))]
    Http(reqwest::Error),

    #[error("steam served no review data for app {app_id}")]
    NoSuchCorpus { app_id: u32 },

    #[error("steam rejected the crawl after {} attempts: {status}", figure_text::thousands(u64::from(*.attempts)))]
    Throttled { attempts: u32, status: u16 },

    #[error("review payload missing {field}")]
    MalformedPayload { field: &'static str },

    #[error("a shard task failed: {detail}")]
    ShardPanicked { detail: String },

    #[error("{0}")]
    Refused(String),

    #[error("stopped before it finished")]
    Stopped,

    #[error("model file {file} failed verification: expected {expected}, got {actual}")]
    ModelChecksum {
        file: &'static str,
        expected: &'static str,
        actual: String,
    },

    #[error("model file {file} did not arrive at its pinned length of {} bytes", figure_text::thousands(*.expected))]
    ModelLength { file: &'static str, expected: u64 },

    #[error("GitHub did not name the newest release (it answered {status})")]
    NewestReleaseUnnamed { status: u16 },

    #[error("no capture found at {path}; run `steamgauge crawl` first")]
    NoCapture { path: std::path::PathBuf },

    #[error(
        "no review text kept at {path}; the game's labels have no text to count their bytes in"
    )]
    NoKeptText { path: std::path::PathBuf },

    #[error(
        "review {review_id} reads differently from the copy kept at {path}; it was edited after it was drawn"
    )]
    EditedSinceDrawn {
        path: std::path::PathBuf,
        review_id: String,
    },

    #[error("the capture at {path} is complete and holds no reviews; Valve serves none for it")]
    EmptyCapture { path: std::path::PathBuf },

    #[error("no embeddings found at {path}; run `steamgauge embed` first")]
    NoEmbeddings { path: std::path::PathBuf },

    #[error("no readings found at {path}; run `steamgauge read` first")]
    NoClassifications { path: std::path::PathBuf },

    #[error(
        "no reference set at {path}; run `steamgauge sample-claims` then `steamgauge ingest-claims`"
    )]
    NoReferenceSet { path: std::path::PathBuf },

    #[error("no claim reader at {path}; train one or fetch the published model")]
    NoAnchors { path: std::path::PathBuf },

    #[error(
        "{path} was written by another build and has no usable `{field}` column. Opening its \
         library in the app, or running any `steamgauge` command on it, brings it to this \
         build's format. If this still shows after that, read the game again."
    )]
    StaleClassifications {
        path: std::path::PathBuf,
        field: &'static str,
    },

    #[error("this was produced for a different {field}: expected {expected}, got {actual}")]
    StaleAnchors {
        field: &'static str,
        expected: String,
        actual: String,
    },

    #[error("tokenizer error: {0}")]
    Tokenizer(String),

    #[error(transparent)]
    Ort(#[from] ort::Error),

    #[error(transparent)]
    Shape(#[from] ndarray::ShapeError),

    #[error(transparent)]
    Parquet(#[from] parquet::errors::ParquetError),

    #[error(transparent)]
    Arrow(#[from] arrow::error::ArrowError),

    #[error(transparent)]
    Sqlite(#[from] rusqlite::Error),

    #[error(transparent)]
    Json(#[from] serde_json::Error),

    #[error(transparent)]
    Io(#[from] std::io::Error),
}

impl Error {
    pub(crate) fn unless_missing(error: std::io::Error, missing: impl FnOnce() -> Self) -> Self {
        if error.kind() == std::io::ErrorKind::NotFound {
            missing()
        } else {
            Self::Io(error)
        }
    }
}

impl From<reqwest::Error> for Error {
    fn from(failed: reqwest::Error) -> Self {
        Self::Http(failed)
    }
}

pub type Result<T> = std::result::Result<T, Error>;
