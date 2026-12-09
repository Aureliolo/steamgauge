//! Core library for `SteamGauge`.
//!
//! Nothing here is stable yet. See the repository README for what is being built.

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

/// Anything that can go wrong while building a corpus.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The causes are in the message rather than behind `source`, so that a report walking the
    /// chain does not print them twice.
    #[error("http request failed: {}", crate::http::explained(.0))]
    Http(reqwest::Error),

    /// Valve answers an empty response for unknown app IDs and for apps whose reviews are
    /// not served, which is not an HTTP error and would otherwise look like an empty corpus.
    #[error("steam served no review data for app {app_id}")]
    NoSuchCorpus { app_id: u32 },

    #[error("steam rejected the crawl after {} attempts: {status}", figure_text::thousands(u64::from(*.attempts)))]
    Throttled { attempts: u32, status: u16 },

    #[error("review payload missing {field}")]
    MalformedPayload { field: &'static str },

    /// A shard task died rather than returning an error. Reporting a completed crawl here
    /// would claim coverage the corpus does not have.
    #[error("a shard task failed: {detail}")]
    ShardPanicked { detail: String },

    /// A write that would have destroyed work rather than adding to it. The reference sets are
    /// not in version control, so a merge that replaces a labelling with nothing is a loss
    /// with no undo, and refusing costs only the command being run again correctly.
    #[error("{0}")]
    Refused(String),

    /// Somebody asked a long job to stop, and it did. Not a failure: what it finished is kept.
    #[error("stopped before it finished")]
    Stopped,

    /// A model file that does not match its pinned hash would change every number the tool
    /// reports without anything appearing to go wrong, so it is refused rather than used.
    #[error("model file {file} failed verification: expected {expected}, got {actual}")]
    ModelChecksum {
        file: &'static str,
        expected: &'static str,
        actual: String,
    },

    /// A server sending a pinned file at another length is sending another file, and one
    /// sending more than the pin says could fill the disk before any hash is taken.
    #[error("model file {file} did not arrive at its pinned length of {} bytes", figure_text::thousands(*.expected))]
    ModelLength { file: &'static str, expected: u64 },

    #[error("no capture found at {path}; run `steamgauge crawl` first")]
    NoCapture { path: std::path::PathBuf },

    #[error(
        "no review text kept at {path}; the game's labels have no text to count their bytes in"
    )]
    NoKeptText { path: std::path::PathBuf },

    /// A review drawn again from a capture that holds an edited copy of it. Keeping the new copy
    /// would move every offset its labels name, so the draw is refused instead.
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

    /// Written by another build: a column this one reads is absent or of another type. The
    /// readings inside cannot be partly interpreted, so they are refused rather than joined
    /// to whatever the columns that are there happen to say. The bring is named before a read,
    /// since it mends an earlier release's file in place and a read answers every claim again.
    #[error(
        "{path} was written by another build and has no usable `{field}` column. Opening its \
         library in the app, or running any `steamgauge` command on it, brings it to this \
         build's format. If this still shows after that, read the game again."
    )]
    StaleClassifications {
        path: std::path::PathBuf,
        field: &'static str,
    },

    /// A model trained against a different taxonomy would move every subject boundary without
    /// anything appearing to go wrong, so it is refused.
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
    /// `missing()` where a read failed because the file is not there, and the I/O error itself
    /// otherwise, so a file that exists but cannot be read is not reported as absent.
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
