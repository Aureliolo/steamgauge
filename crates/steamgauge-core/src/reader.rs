//! Reading one claim with the trained model, which abstains below the threshold recorded beside it.
//!
//! A claim that gets no subject is counted as unclassified, never filed under whatever scored
//! highest: without abstention a rate is one of nearest matches, not of mentions, and a review
//! reading "gfg" would come back as graphics and art.

use std::{path::Path, sync::Arc};

use ndarray::Array2;
use ort::{session::Session, value::Tensor};
use serde::Deserialize;
use tokenizers::{PaddingParams, Tokenizer};

use crate::{Error, Result, figure_text::thousands};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Polarity {
    Praise,
    Complaint,
    #[default]
    Neutral,
}

impl Polarity {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Praise => "praise",
            Self::Complaint => "complaint",
            Self::Neutral => "neutral",
        }
    }

    const fn from_index(index: usize) -> Self {
        match index {
            0 => Self::Praise,
            1 => Self::Complaint,
            _ => Self::Neutral,
        }
    }

    #[must_use]
    pub fn from_name(name: &str) -> Self {
        match name {
            "praise" => Self::Praise,
            "complaint" => Self::Complaint,
            _ => Self::Neutral,
        }
    }
}

/// Kept as three masks so a reading stays a small copyable value. The sheet has fewer rows than the
/// masks have bits, which `the_masks_hold_every_row_of_the_sheet` checks.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Also {
    covered: u64,
    praised: u64,
    criticised: u64,
}

impl Also {
    pub const fn insert(&mut self, subject: usize, polarity: Polarity) {
        let bit = 1_u64 << subject;
        self.covered |= bit;
        match polarity {
            Polarity::Praise => self.praised |= bit,
            Polarity::Complaint => self.criticised |= bit,
            Polarity::Neutral => {}
        }
    }

    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.covered == 0
    }

    pub fn iter(&self) -> impl Iterator<Item = (usize, Polarity)> + '_ {
        (0..64)
            .filter(|at| (self.covered >> at) & 1 == 1)
            .map(|at| {
                let bit = 1_u64 << at;
                let polarity = if self.praised & bit != 0 {
                    Polarity::Praise
                } else if self.criticised & bit != 0 {
                    Polarity::Complaint
                } else {
                    Polarity::Neutral
                };
                (at, polarity)
            })
    }

    /// As a stored reading writes it: "audio:praise,controls:complaint".
    #[must_use]
    pub fn to_text(&self) -> Option<String> {
        (!self.is_empty()).then(|| {
            self.iter()
                .filter_map(|(at, polarity)| {
                    crate::taxonomy::SHEET
                        .get(at)
                        .map(|row| format!("{}:{}", row.id, polarity.as_str()))
                })
                .collect::<Vec<_>>()
                .join(",")
        })
    }

    /// A subject this build's sheet lacks is dropped, as a stored primary subject it lacks is.
    #[must_use]
    pub fn from_text(text: &str) -> Self {
        let mut also = Self::default();
        for (name, polarity) in text.split(',').filter_map(|pair| pair.split_once(':')) {
            if let Some(at) = crate::taxonomy::SHEET.iter().position(|row| row.id == name) {
                also.insert(at, Polarity::from_name(polarity));
            }
        }
        also
    }
}

/// The default is "no subject, no confidence", which is what a claim the model never reached counts
/// as.
#[derive(Debug, Clone, Copy, Default)]
pub struct Reading {
    /// Position in [`crate::taxonomy::SHEET`], or `None` when nothing cleared the threshold. `None`
    /// is an answer and is counted as one.
    pub subject: Option<usize>,
    /// How sure the model was of its best guess, whether or not it cleared the threshold.
    pub confidence: f32,
    pub polarity: Polarity,
    /// Other subjects the claim covers that cleared their own line. Empty on a reader that names a
    /// single subject per claim.
    pub also: Also,
}

/// What was trained, recorded beside the graph so a reader cannot be used blind.
#[derive(Debug, Clone, Deserialize)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each is a separate fact reader.json records about how the model was asked in \
              training, not states of one thing"
)]
pub struct Provenance {
    /// Which categories the model was trained against, so it cannot be read as
    /// answering a question it was never asked.
    pub subjects: Vec<String>,
    /// Below this the model says nothing. Chosen on validation claims, never the held-out ones.
    pub threshold: f32,
    /// One line per subject, in `subjects` order, because a single threshold keeps the promise only
    /// on average. `None` for a subject declines it outright, and `None` as a whole means the
    /// reader was exported without lines, so `threshold` governs.
    pub thresholds: Option<Vec<Option<f32>>>,
    /// One line per language, which a claim must clear as well as its subject's, since subject
    /// lines are drawn mostly from English claims. A language absent from the map declines every
    /// claim. `None` as a whole means no language lines, and the subject lines govern alone.
    pub language_thresholds: Option<std::collections::HashMap<String, Option<f32>>>,
    /// On a reader with an aspect head, how sure it must be that a claim covers each subject, in
    /// `subjects` order. `None` for a subject no line keeps the promise for, which is then never
    /// named beside another. Absent on a reader that names one subject per claim.
    #[serde(default)]
    pub aspect_thresholds: Option<Vec<Option<f32>>>,
    pub max_tokens: usize,
    /// The most claims the graph can be handed at once. `DirectML` refuses a batch tensor of 2^32
    /// elements or more: the 4B's MLP weights are 2560 by 9728, so 173 claims fail where 172 read.
    /// `None` on a graph with no weight large enough to come near it.
    pub max_batch: Option<usize>,
    /// Whether the model was trained on the claim with its review around it. Read the other way it
    /// still answers and nothing looks wrong, so the graph carries the answer.
    pub context: bool,
    /// Whether the claim is marked where it sits inside the window, as well as given as the first
    /// sequence. Carried for the same reason as `context`.
    pub mark: bool,
    /// Whether the pair is written as "query: " and "passage: ", as `multilingual-e5-*` was
    /// pre-trained on it. Carried for the same reason.
    pub prefix: bool,
    /// Whether the window of a headset-only game opens by saying so. Carried for the same reason.
    pub headset_marker: bool,
    pub trained_from: String,
    pub data_fingerprint: String,
    /// A hash of the rule this reader abstains by: the one threshold and every subject's and
    /// language's line. Lines can be redrawn without retraining, so two readers can share a
    /// `run_id` and weights and still answer differently.
    pub lines_fingerprint: String,
    /// The training run this reader came out of. Every candidate of one generation shares a
    /// backbone and a label set, so this alone tells two apart.
    pub run_id: String,
    /// What somebody downloads and cites, where a run id names weights for the index.
    pub name: String,
    /// The share of claims this model declined on games it never saw. A corpus declined far above
    /// this is about something the taxonomy lacks. `None` on a reader no held-out games measured.
    pub usual_declined: Option<f32>,
    /// What this model did on games it never saw, carried so a report of an unlabelled game can say
    /// what its rates are worth.
    pub held_out: Option<HeldOut>,
}

/// Small enough to hash whenever a window asks.
const RECORD: &str = "reader.json";

impl Provenance {
    /// Reads `reader.json` alone, for passes that need what the model promised and not the model.
    ///
    /// # Errors
    ///
    /// Fails if the file is missing or is not a reader's record.
    pub fn load(dir: &Path) -> Result<Self> {
        Ok(serde_json::from_slice(
            &std::fs::read(dir.join(RECORD)).map_err(|error| {
                Error::unless_missing(error, || Error::NoAnchors {
                    path: dir.join(RECORD),
                })
            })?,
        )?)
    }

    /// Infinity where a subject has a line of `None`, so it declines every claim rather than
    /// answering at a stray threshold.
    #[must_use]
    pub fn line_for(&self, class: usize) -> f32 {
        match self.thresholds.as_ref().and_then(|lines| lines.get(class)) {
            Some(Some(line)) => *line,
            Some(None) => f32::INFINITY,
            None => self.threshold,
        }
    }

    /// Zero where the reader carries no language lines. Infinity where it carries them and this
    /// language is not among them: too little evidence to draw a line is too little to promise
    /// with.
    #[must_use]
    pub fn line_for_language(&self, language: &str) -> f32 {
        match self.language_thresholds.as_ref() {
            None => 0.0,
            Some(lines) => match lines.get(language) {
                Some(Some(line)) => *line,
                _ => f32::INFINITY,
            },
        }
    }

    #[must_use]
    pub fn bar(&self, class: usize, language: &str) -> f32 {
        self.line_for(class).max(self.line_for_language(language))
    }

    /// Its own line and the language's, since a language the subject lines cannot promise for is
    /// one the aspect lines cannot either. Infinity where the subject has no aspect line or the
    /// language is declined.
    #[must_use]
    pub fn aspect_bar(&self, class: usize, language: &str) -> f32 {
        match self
            .aspect_thresholds
            .as_ref()
            .and_then(|lines| lines.get(class))
        {
            Some(Some(line)) => line.max(self.line_for_language(language)),
            _ => f32::INFINITY,
        }
    }
}

#[derive(Debug, Clone, Copy, Deserialize, serde::Serialize)]
pub struct HeldOut {
    pub games: u32,
    pub claims: u32,
    /// The share of claims it answered rather than declining.
    pub coverage: f64,
    /// How often it was right about the ones it answered.
    pub accuracy: f64,
    pub macro_f1: f64,
}

/// Every size reads the same claims under the same sheet. On a card, [`fits`] picks one. On a
/// processor how long somebody will wait is theirs to say.
#[derive(Debug, Clone, Copy)]
pub struct Size {
    /// How it is asked for, as in `--reader small`.
    pub name: &'static str,
    /// Its directory, under `models/` in a working tree and under the cache otherwise.
    pub dir: &'static str,
    /// The card memory it takes to read, in bytes: the peak over the largest held-out game,
    /// above what the card held before the read began.
    pub needs: u64,
    /// Agreement with the benchmark labels on the 80% of claims it is surest of, per
    /// `reference/reader-sizes.json`.
    pub agreement: f64,
    pub published: Published,
}

impl Size {
    /// Beside the encoder in the platform cache, since an application opened from a menu has no
    /// working directory. A directory in the working tree wins, so a freshly trained model can be
    /// tried before it is published.
    #[must_use]
    pub fn home(&self) -> std::path::PathBuf {
        let local = std::path::PathBuf::from("models").join(self.dir);
        if local.join("model.onnx").is_file() {
            return local;
        }
        crate::model::default_cache_dir().join(self.dir)
    }

    /// In the size's own folder in the app's model folder that is the published reader with nothing
    /// left to fetch. A graph anywhere else is somebody's own and never fetched over.
    #[must_use]
    pub fn here(&self, dir: &Path) -> bool {
        self.state_in(dir, &crate::model::default_cache_dir()).0
    }

    /// Nothing where the size is here or nothing is published.
    #[must_use]
    pub fn left_to_fetch(&self, dir: &Path) -> u64 {
        self.state_in(dir, &crate::model::default_cache_dir()).1
    }

    fn state_in(&self, dir: &Path, cache: &Path) -> (bool, u64) {
        let graph = dir.join("model.onnx").is_file();
        let pinned = self.published.is_pinned();
        if graph && (!pinned || dir != cache.join(self.dir)) {
            return (true, 0);
        }
        let left = if pinned {
            self.published.bytes_left(dir)
        } else {
            0
        };
        (graph && left == 0, left)
    }

    #[must_use]
    pub fn named(name: &str) -> Option<&'static Self> {
        SIZES.iter().find(|size| size.name == name)
    }
}

const GIB: u64 = 1024 * 1024 * 1024;

const fn mib(count: u64) -> u64 {
    count * 1024 * 1024
}

/// Written by `publish.py` from the bytes it uploaded.
const SMALL_FILES: [crate::model::Asset; 3] = [
    crate::model::Asset {
        remote: "model.onnx",
        local: "model.onnx",
        sha256: "b2a330db5330ac2563d2f094ee9052034e88cf7c02fa63317f53f8e45d4e1e22",
        bytes: 555_190_020,
    },
    crate::model::Asset {
        remote: "tokenizer.json",
        local: "tokenizer.json",
        sha256: "917794ae198f6d09d709b56c8a1658a49136d0c6145b4b7fd0a4df27d37be952",
        bytes: 9_581_584,
    },
    crate::model::Asset {
        remote: "reader.json",
        local: "reader.json",
        sha256: "f71dd283c8bf2c38e43c871faacd0901f05e4bbb7a4350baa1f4a6128fc215e8",
        bytes: 2_169,
    },
];
const STANDARD_FILES: [crate::model::Asset; 3] = [
    crate::model::Asset {
        remote: "model.onnx",
        local: "model.onnx",
        sha256: "7e1276180c97b2c254ad612012a2d3eb59597a24374a71554a50fd50ceeba8c7",
        bytes: 1_118_206_465,
    },
    crate::model::Asset {
        remote: "tokenizer.json",
        local: "tokenizer.json",
        sha256: "917794ae198f6d09d709b56c8a1658a49136d0c6145b4b7fd0a4df27d37be952",
        bytes: 9_581_584,
    },
    crate::model::Asset {
        remote: "reader.json",
        local: "reader.json",
        sha256: "d4f0499d35189675009d6e7254fb3ab879d6665426fc46dfafbb79f92acf2d7f",
        bytes: 2_180,
    },
];

/// Games held out of training that `reference/frontier-key.json` labels, behind every size's
/// `agreement`.
pub const AGREEMENT_GAMES: usize = 10;

/// Smallest first. `needs` is measured with `steamgauge read 920210`, 117,664 claims, on `DirectML`
/// at the default batch: the card's peak during the read less what it held before.
pub const SIZES: &[Size] = &[
    Size {
        name: "small",
        dir: "game-review-reader-small",
        needs: mib(2_378),
        agreement: 0.7896,
        published: Published {
            repository: "Aureliolo/game-review-reader-small",
            revision: "0ae14518871c5aec95f50bac417400775401ccbf",
            release: "v3",
            run_id: "e5base-pool-uncensored",
            hub: crate::model::HUB,
            files: &SMALL_FILES,
        },
    },
    Size {
        name: "standard",
        dir: "game-review-reader",
        needs: mib(2_481),
        agreement: 0.8470,
        published: Published {
            repository: "Aureliolo/game-review-reader",
            revision: "437af49fbc2bf2e5be33d500d9941c117ce705b9",
            release: "v3",
            run_id: "e5inst-pool-uncensored",
            hub: crate::model::HUB,
            files: &STANDARD_FILES,
        },
    },
];

/// The largest size that fits, leaving room for what else uses the card: two gigabytes of its own
/// card, or half of a card shared with the processor.
///
/// The smallest where no card is reached, which is where a reading starts on a processor, not where
/// it has to stay: see [`on_the_processor`].
#[must_use]
pub fn fits(card: Option<crate::card::Card>, reaches_a_card: bool) -> &'static Size {
    let smallest = &SIZES[0];
    let Some(card) = card.filter(|_| reaches_a_card) else {
        return smallest;
    };
    let room = if card.shared {
        card.bytes / 2
    } else {
        card.bytes.saturating_sub(2 * GIB)
    };
    SIZES
        .iter()
        .rev()
        .find(|size| size.needs <= room)
        .unwrap_or(smallest)
}

/// Where the size stops being the card's decision: every size runs on a processor, and a person who
/// will wait for the largest can have it.
#[must_use]
pub fn on_the_processor(card: Option<crate::card::Card>, reaches_a_card: bool) -> bool {
    card.is_none_or(|_| !reaches_a_card)
}

/// Empty hashes mean nothing is published, and [`ensure`] refuses rather than fetch something
/// unverified: a file that does not match a pin would change every reported number silently.
#[derive(Debug, Clone, Copy)]
pub struct Published {
    pub repository: &'static str,
    pub revision: &'static str,
    /// The release tag that commit carries, to name it to a person. The commit is what is fetched,
    /// since a tag can be moved.
    pub release: &'static str,
    /// The `run_id` in that commit's `reader.json`, which a game's reading is compared with
    /// before the commit is fetched.
    pub run_id: &'static str,
    /// The Hub's origin: [`crate::model::HUB`] everywhere but a test.
    pub hub: &'static str,
    files: &'static [crate::model::Asset],
}

impl Published {
    const fn source(&self) -> crate::model::Source {
        crate::model::Source {
            hub: self.hub,
            repository: self.repository,
            revision: self.revision,
        }
    }

    #[must_use]
    pub fn is_pinned(&self) -> bool {
        self.source().is_pinned()
            && self
                .files
                .iter()
                .all(|file| !file.sha256.is_empty() && file.bytes > 0)
    }

    /// Only the files not there count. The record counts unless it hashes to its pin, since two
    /// releases can differ in nothing else.
    #[must_use]
    pub fn bytes_left(&self, dir: &Path) -> u64 {
        self.files
            .iter()
            .filter(|file| {
                if file.local == RECORD {
                    !file.matches_in(dir).unwrap_or(false)
                } else {
                    !file.present_in(dir)
                }
            })
            .map(|file| file.bytes)
            .sum()
    }

    pub(crate) fn settle(&self, dir: &Path) -> Result<()> {
        crate::model::settle(self.files, dir)
    }

    /// The whole download, whatever is already here.
    #[must_use]
    pub fn total_bytes(&self) -> u64 {
        self.files.iter().map(|file| file.bytes).sum()
    }
}

/// # Errors
///
/// Fails if that size has not been published, if a downloaded file does not match its pin, or
/// on transport and filesystem failures.
pub async fn ensure(
    size: &Size,
    dir: &Path,
    mut on_progress: impl FnMut(crate::model::DownloadProgress<'_>),
) -> Result<()> {
    if !size.published.is_pinned() {
        return Err(Error::NoAnchors {
            path: dir.to_path_buf(),
        });
    }
    std::fs::create_dir_all(dir)?;
    let http = crate::model::client()?;
    for file in size.published.files {
        crate::model::ensure_asset(&http, size.published.source(), *file, dir, &mut on_progress)
            .await?;
    }
    Ok(())
}

pub struct ClaimReader {
    session: Session,
    encoder: Arc<Encoder>,
    provenance: Arc<Provenance>,
    order: Vec<usize>,
    device: &'static str,
}

/// The half of a reading that runs on the processor, apart from the session so one batch is
/// prepared while the card works on the previous one. Tokenising is most of the processor's work.
pub struct Encoder {
    tokenizer: Tokenizer,
    /// The same tokenizer with nothing cut off, for reading a whole review's offsets.
    whole: Tokenizer,
    provenance: Arc<Provenance>,
}

pub struct Prepared {
    rows: usize,
    cols: usize,
    ids: Vec<i64>,
    mask: Vec<i64>,
    /// Each row's language, since the bar is drawn per language and the graph's output does not say
    /// which it read.
    languages: Vec<String>,
}

/// Written by hand: the tokenizers hold megabytes each.
impl std::fmt::Debug for Encoder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Encoder")
            .field("context", &self.provenance.context)
            .field("max_tokens", &self.provenance.max_tokens)
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for Prepared {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Prepared")
            .field("rows", &self.rows)
            .field("cols", &self.cols)
            .finish_non_exhaustive()
    }
}

/// Written by hand: the session and tokenizer hold megabytes each.
impl std::fmt::Debug for ClaimReader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClaimReader")
            .field("device", &self.device)
            .field("subjects", &self.provenance.subjects.len())
            .field("threshold", &self.provenance.threshold)
            .finish_non_exhaustive()
    }
}

impl ClaimReader {
    /// # Errors
    ///
    /// Fails if a file is missing, the graph loads on no backend, or the taxonomy differs from this
    /// build's, which is refused, never worked around.
    pub fn load(dir: &Path) -> Result<Self> {
        let provenance = Provenance::load(dir)?;

        if !crate::taxonomy::categories_still_mean(&provenance.subjects) {
            return Err(Error::StaleAnchors {
                field: "taxonomy",
                expected: "the categories this build has".to_owned(),
                actual: crate::taxonomy::categories_differ(&provenance.subjects),
            });
        }

        // Taxonomy order, so nothing downstream has to know the model's class order differs.
        let order = provenance
            .subjects
            .iter()
            .map(|id| {
                crate::taxonomy::SHEET
                    .iter()
                    .position(|category| category.id == id)
                    .ok_or_else(|| Error::StaleAnchors {
                        field: "category",
                        expected: "a category this build has".to_owned(),
                        actual: id.clone(),
                    })
            })
            .collect::<Result<Vec<usize>>>()?;

        let (session, device) = crate::model::session_at(&dir.join("model.onnx"))?;
        let mut tokenizer = Tokenizer::from_file(dir.join("tokenizer.json"))
            .map_err(|e| Error::Tokenizer(e.to_string()))?;
        // Offsets come from a tokenizer that cuts nothing and the pair from one that cuts to the
        // budget. A trainer-saved tokenizer pads and truncates, so its offsets would be one entry
        // per budget token whatever the review says, and the claim would not be found among them.
        let mut whole = tokenizer.clone();
        whole.with_padding(None);
        whole
            .with_truncation(None)
            .map_err(|e| Error::Tokenizer(e.to_string()))?;
        // The default pads each batch to its longest member, in place of the trainer's padding.
        tokenizer.with_padding(Some(PaddingParams::default()));
        tokenizer
            .with_truncation(Some(crate::model::cut_at(provenance.max_tokens)))
            .map_err(|e| Error::Tokenizer(e.to_string()))?;

        // Proved once rather than trusted: a tokenizer that pads or truncates hands back offsets that
        // do not describe the text, and every answer still looks like one. The probe is short since
        // padding shows only on text under the budget, yet several tokens long.
        let probe = "the quick brown fox jumps over the lazy dog";
        let covered = whole
            .encode(probe, false)
            .map_err(|e| Error::Tokenizer(e.to_string()))?;
        let offsets = covered.get_offsets();
        if offsets.last().is_none_or(|&(_, end)| end < probe.len() - 1) {
            return Err(Error::Tokenizer(format!(
                "the tokenizer beside this model does not report where its tokens are: {} bytes \
                 of text came back as {} offsets ending at {:?}. A tokenizer file saved by a \
                 trainer carries that trainer's padding and truncation, and reading a review's \
                 offsets through it gives padding rather than the review.",
                thousands(probe.len() as u64),
                thousands(offsets.len() as u64),
                offsets.last(),
            )));
        }

        let provenance = Arc::new(provenance);
        Ok(Self {
            session,
            encoder: Arc::new(Encoder {
                tokenizer,
                whole,
                provenance: Arc::clone(&provenance),
            }),
            provenance,
            order,
            device,
        })
    }

    #[must_use]
    pub const fn device(&self) -> &'static str {
        self.device
    }

    #[must_use]
    pub fn provenance(&self) -> &Provenance {
        &self.provenance
    }

    /// The half of this reader that runs on the processor, to be used while the card is busy.
    #[must_use]
    pub fn encoder(&self) -> Arc<Encoder> {
        Arc::clone(&self.encoder)
    }

    /// # Errors
    ///
    /// Fails if tokenisation or the forward pass fails.
    pub fn read(&mut self, asked: &[Asked<'_>]) -> Result<Vec<Reading>> {
        if asked.is_empty() {
            return Ok(Vec::new());
        }
        let prepared = self.encoder.prepare(asked)?;
        self.run(prepared)
    }

    /// # Errors
    ///
    /// Fails if the forward pass does.
    pub fn run(&mut self, prepared: Prepared) -> Result<Vec<Reading>> {
        let Prepared {
            rows,
            cols,
            ids,
            mask,
            languages,
        } = prepared;
        let mut readings = Vec::with_capacity(rows);
        for part in pieces(rows, self.provenance.max_batch) {
            readings.extend(self.run_rows(
                part.len(),
                cols,
                ids[part.start * cols..part.end * cols].to_vec(),
                mask[part.start * cols..part.end * cols].to_vec(),
                languages.get(part).unwrap_or(&[]),
            )?);
        }
        Ok(readings)
    }

    fn run_rows(
        &mut self,
        rows: usize,
        cols: usize,
        ids: Vec<i64>,
        mask: Vec<i64>,
        languages: &[String],
    ) -> Result<Vec<Reading>> {
        let outputs = self.session.run(ort::inputs![
            "input_ids" => Tensor::from_array(Array2::from_shape_vec((rows, cols), ids)?)?,
            "attention_mask" => Tensor::from_array(Array2::from_shape_vec((rows, cols), mask)?)?,
        ])?;

        let subject = outputs["subject_logits"]
            .try_extract_array::<f32>()?
            .into_dimensionality::<ndarray::Ix2>()?;
        let polarity = outputs["polarity_logits"]
            .try_extract_array::<f32>()?
            .into_dimensionality::<ndarray::Ix2>()?;
        // Subjects by answers, where answer 0 is absent and 1 + i is polarity i, as the trainer
        // writes it. Only on a graph with the head.
        let aspects = match outputs.get("aspect_logits") {
            Some(found) => Some(
                found
                    .try_extract_array::<f32>()?
                    .into_dimensionality::<ndarray::Ix3>()?,
            ),
            None => None,
        };

        Ok((0..rows)
            .map(|row| {
                let language = languages.get(row).map_or("", String::as_str);
                let (best, confidence) = softmax_best(subject.row(row).as_slice().unwrap_or(&[]));
                let (polar, _) = softmax_best(polarity.row(row).as_slice().unwrap_or(&[]));
                let also = aspects.as_ref().map_or_else(Also::default, |aspects| {
                    also_named(
                        &aspects.index_axis(ndarray::Axis(0), row),
                        best,
                        language,
                        &self.provenance,
                        &self.order,
                    )
                });
                Reading {
                    subject: (confidence >= self.provenance.bar(best, language))
                        .then(|| self.order.get(best).copied().unwrap_or(best)),
                    confidence,
                    polarity: Polarity::from_index(polar),
                    also,
                }
            })
            .collect())
    }

    #[must_use]
    pub fn windows_for(&self, asked: &[Asked<'_>]) -> Vec<String> {
        self.encoder.windows_for(asked)
    }
}

impl Encoder {
    /// # Errors
    ///
    /// Fails if tokenisation does.
    pub fn prepare(&self, asked: &[Asked<'_>]) -> Result<Prepared> {
        let encodings = if self.provenance.context {
            let windows = self.windows(asked);
            let pairs: Vec<(String, String)> = asked
                .iter()
                .zip(windows)
                .map(|(one, window)| (self.claim(one.claim), self.window_text(&window)))
                .collect();
            self.tokenizer.encode_batch(pairs, true)
        } else {
            let alone: Vec<String> = asked.iter().map(|one| self.claim(one.claim)).collect();
            self.tokenizer.encode_batch(alone, true)
        }
        .map_err(|e| Error::Tokenizer(e.to_string()))?;

        Ok(Prepared {
            rows: encodings.len(),
            cols: encodings.first().map_or(0, |e| e.get_ids().len()),
            ids: encodings
                .iter()
                .flat_map(|e| e.get_ids().iter().map(|&id| i64::from(id)))
                .collect(),
            mask: encodings
                .iter()
                .flat_map(|e| e.get_attention_mask().iter().map(|&m| i64::from(m)))
                .collect(),
            languages: asked.iter().map(|one| one.language.to_owned()).collect(),
        })
    }

    #[must_use]
    pub fn windows_for(&self, asked: &[Asked<'_>]) -> Vec<String> {
        self.windows(asked)
    }

    fn claim(&self, text: &str) -> String {
        as_query(self.provenance.prefix, text)
    }

    fn window_text(&self, window: &str) -> String {
        as_passage(self.provenance.prefix, window)
    }

    /// Each review is tokenised once however many claims it holds, since the offsets are the same
    /// for every claim of a review.
    fn windows(&self, asked: &[Asked<'_>]) -> Vec<String> {
        let owners = same_review(asked);
        let mut offsets: Vec<Vec<(usize, usize)>> = vec![Vec::new(); asked.len()];
        for (at, &owner) in owners.iter().enumerate() {
            if owner == at {
                offsets[at] = self
                    .whole
                    .encode(asked[at].review, false)
                    .map_or_default(|encoded| encoded.get_offsets().to_vec());
            }
        }
        asked
            .iter()
            .enumerate()
            .map(|(at, one)| self.window(one, &offsets[owners[at]]))
            .collect()
    }

    /// Truncating a pair from the end spends the whole budget on the opening of the review, so a
    /// claim at the foot of a long one would be read beside paragraphs it is nowhere near.
    fn window(&self, asked: &Asked<'_>, offsets: &[(usize, usize)]) -> String {
        let cut = window_around(
            asked,
            offsets,
            self.provenance.max_tokens,
            self.provenance.mark,
        );
        if self.provenance.headset_marker && asked.headset_only {
            format!("{HEADSET} {cut}")
        } else {
            cut
        }
    }
}

/// A review with no offsets is kept whole. The review is a stranger's text and a panic ends the
/// reading of a whole library, so no offsets or text may make it index out of bounds or off a
/// character.
#[must_use]
pub fn window_around(
    asked: &Asked<'_>,
    offsets: &[(usize, usize)],
    budget: usize,
    mark: bool,
) -> String {
    let Some((opens, closes)) = centred(offsets, asked.at, asked.claim.len(), budget) else {
        return asked.review.to_owned();
    };
    let kept = asked.review.get(opens..closes).unwrap_or(asked.review);
    if !mark {
        return kept.to_owned();
    }
    let ends = asked.at.saturating_add(asked.claim.len());
    let (Some(before), Some(claim), Some(after)) = (
        asked.review.get(opens..asked.at),
        asked.review.get(asked.at..ends),
        asked.review.get(ends..closes),
    ) else {
        return kept.to_owned();
    };
    format!("{before}{MARK} {claim} {MARK}{after}")
}

/// Two live string slices are one review exactly when they start at the same byte and have the same
/// length, and every claim of a review gets the same slice of the same text.
fn same_review(asked: &[Asked<'_>]) -> Vec<usize> {
    let mut first: std::collections::HashMap<(usize, usize), usize> =
        std::collections::HashMap::new();
    asked
        .iter()
        .enumerate()
        .map(|(at, one)| {
            *first
                .entry((one.review.as_ptr() as usize, one.review.len()))
                .or_insert(at)
        })
        .collect()
}

/// `multilingual-e5-*` was pre-trained on "query: " and "passage: ", and a model fine-tuned that
/// way answers a differently shaped question without them. Matches `Claims.pair` in
/// `training/train.py`.
fn as_query(prefix: bool, text: &str) -> String {
    let text = plain(text);
    if prefix {
        format!("query: {text}")
    } else {
        text.into_owned()
    }
}

fn as_passage(prefix: bool, window: &str) -> String {
    let window = plain(window);
    if prefix {
        format!("passage: {window}")
    } else {
        window.into_owned()
    }
}

/// The tokenizer folds bold and fullwidth letters but leaves small capitals alone, so they reached
/// the reader as symbols it had never learned. Read from the same file `training/train.py` folds
/// with.
static SMALL_CAPITALS: std::sync::LazyLock<std::collections::HashMap<char, char>> =
    std::sync::LazyLock::new(|| {
        serde_json::from_str::<std::collections::HashMap<String, String>>(include_str!(
            "small-capitals.json"
        ))
        .unwrap_or_default()
        .into_iter()
        .filter_map(|(from, to)| Some((from.chars().next()?, to.chars().next()?)))
        .collect()
    });

/// Offsets into the review are taken before this, from the text as written, so nothing that points
/// into a review moves.
fn plain(text: &str) -> std::borrow::Cow<'_, str> {
    if !text
        .chars()
        .any(|letter| SMALL_CAPITALS.contains_key(&letter))
    {
        return std::borrow::Cow::Borrowed(text);
    }
    text.chars()
        .map(|letter| SMALL_CAPITALS.get(&letter).copied().unwrap_or(letter))
        .collect()
}

/// Two characters no reviewer writes and the tokenizer already knows: a token added to the
/// vocabulary starts from noise. Matches `training/train.py`.
pub const MARK: &str = "**";

/// What opens the review's window when the game is played only in a headset, matching
/// `training/train.py`. A game played on a screen gets nothing.
const HEADSET: &str = "Played in a VR headset.";

#[must_use]
pub fn centred(
    offsets: &[(usize, usize)],
    at: usize,
    length: usize,
    budget: usize,
) -> Option<(usize, usize)> {
    if offsets.is_empty() {
        return None;
    }
    let ends = at.saturating_add(length);
    let first = offsets.iter().position(|&(_, end)| end > at).unwrap_or(0);
    let last = offsets
        .iter()
        .position(|&(start, _)| start >= ends)
        .unwrap_or(offsets.len());
    // Four special tokens on a pair, and the claim is spent twice: once as the first
    // sequence, and again where it sits inside the window.
    let spare = budget.saturating_sub(2 * last.saturating_sub(first) + 4) / 2;
    Some((
        offsets[first.saturating_sub(spare)].0,
        offsets[last.saturating_add(spare).clamp(1, offsets.len()) - 1].1,
    ))
}

#[derive(Debug, Clone, Copy)]
pub struct Asked<'a> {
    pub claim: &'a str,
    /// The review's language as the capture reports it. The abstention line is drawn per language,
    /// so a claim asked without one cannot hold its promise.
    pub language: &'a str,
    /// The claims of the review joined back together: what the labeller read and the model was
    /// trained on, since the capture's own text carries markup the splitter removed. Ignored by a
    /// model that reads claims alone.
    pub review: &'a str,
    pub at: usize,
    /// The game is played only in a headset, as the store says. Read only by a reader trained
    /// to be told it.
    pub headset_only: bool,
}

/// From the aspect head's answers `[subjects, answers]`, where answer 0 is absent and 1 + i
/// polarity i. A subject the sheet never lets stand beside another is never named beside one,
/// however sure the head is: a line fitted on the folds only approximates that rule.
fn also_named(
    answers: &ndarray::ArrayView2<'_, f32>,
    best: usize,
    language: &str,
    provenance: &Provenance,
    order: &[usize],
) -> Also {
    let mut also = Also::default();
    for (class, answers) in answers.outer_iter().enumerate() {
        let row_of_sheet = order.get(class).copied().unwrap_or(class);
        let may_stand_beside = crate::taxonomy::SHEET
            .get(row_of_sheet)
            .is_some_and(|row| row.beside);
        if class == best || !may_stand_beside {
            continue;
        }
        let answers: Vec<f32> = answers.to_vec();
        // Covered is every answer but absent, which is the line's measure. The polarity is the
        // likeliest of the three, however absent compares.
        let covered = 1.0 - softmax_at(&answers, 0);
        if covered >= provenance.aspect_bar(class, language) {
            let (said, _) = softmax_best(answers.get(1..).unwrap_or(&[]));
            also.insert(row_of_sheet, Polarity::from_index(said));
        }
    }
    also
}

fn softmax_at(logits: &[f32], class: usize) -> f32 {
    let highest = logits.iter().copied().fold(f32::NEG_INFINITY, f32::max);
    let total: f32 = logits.iter().map(|value| (value - highest).exp()).sum();
    logits
        .get(class)
        .map_or(0.0, |value| (value - highest).exp() / total)
}

/// The maximum is subtracted before exponentiating: a logit of 90 is entirely possible and
/// `exp(90)` is not.
fn softmax_best(logits: &[f32]) -> (usize, f32) {
    let mut best = 0;
    let mut highest = f32::NEG_INFINITY;
    for (index, value) in logits.iter().enumerate() {
        if *value > highest {
            highest = *value;
            best = index;
        }
    }
    if logits.is_empty() {
        return (0, 0.0);
    }
    let total: f32 = logits.iter().map(|value| (value - highest).exp()).sum();
    // The best class contributes one to the total, so it is at least one unless a logit was
    // infinite or not a number. The NaN that leaves reads as no confidence, which `max` gives.
    (best, (1.0 / total).max(0.0))
}

fn pieces(rows: usize, most: Option<usize>) -> Vec<std::ops::Range<usize>> {
    let most = most.unwrap_or(rows).max(1);
    (0..rows)
        .step_by(most)
        .map(|start| start..(start + most).min(rows))
        .collect()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::stand_in;

    #[test]
    fn each_size_carries_the_agreement_the_sizes_table_records() {
        let table: serde_json::Value =
            serde_json::from_str(include_str!("../../../reference/reader-sizes.json")).unwrap();
        for size in SIZES {
            let row = table["sizes"]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["name"] == size.name)
                .unwrap_or_else(|| panic!("{} is not in the sizes table", size.name));
            assert!(
                (row["right_at_80"].as_f64().unwrap() - size.agreement).abs() < 1e-9,
                "{}",
                size.name
            );
        }
    }

    #[test]
    fn the_agreement_games_are_the_games_the_benchmark_labels() {
        let key: Vec<serde_json::Value> =
            serde_json::from_str(include_str!("../../../reference/frontier-key.json")).unwrap();
        let games: std::collections::BTreeSet<u64> = key
            .iter()
            .map(|claim| claim["app_id"].as_u64().unwrap())
            .collect();
        assert_eq!(games.len(), AGREEMENT_GAMES);
    }

    #[test]
    fn the_pages_name_as_many_held_out_games_as_the_benchmark_labels() {
        const WORDS: [&str; 21] = [
            "no",
            "one",
            "two",
            "three",
            "four",
            "five",
            "six",
            "seven",
            "eight",
            "nine",
            "ten",
            "eleven",
            "twelve",
            "thirteen",
            "fourteen",
            "fifteen",
            "sixteen",
            "seventeen",
            "eighteen",
            "nineteen",
            "twenty",
        ];
        let count = WORDS
            .get(AGREEMENT_GAMES)
            .expect("the pages write the count of held-out games in words");
        for (page, text) in [
            (
                "docs/accuracy.md",
                include_str!("../../../docs/accuracy.md"),
            ),
            (
                "docs/how-it-works.md",
                include_str!("../../../docs/how-it-works.md"),
            ),
            (
                "reference/reader-sizes.json",
                include_str!("../../../reference/reader-sizes.json"),
            ),
        ] {
            let words: Vec<&str> = text.split_whitespace().collect();
            let named: Vec<&str> = words
                .windows(3)
                .filter_map(|three| match three {
                    [word, "held-out", games] if games.starts_with("games") => Some(*word),
                    [word, "games", "held"] => Some(*word),
                    _ => None,
                })
                .filter(|word| WORDS.contains(word) || word.parse::<usize>().is_ok())
                .collect();
            assert!(!named.is_empty(), "{page} names no count of held-out games");
            for word in named {
                assert!(
                    word == *count || word.parse() == Ok(AGREEMENT_GAMES),
                    "{page} names {word} held-out games"
                );
            }
        }
    }

    #[test]
    fn small_capitals_are_read_as_the_letters_they_are() {
        assert_eq!(
            SMALL_CAPITALS.len(),
            25,
            "every letter but x, which has no small capital"
        );
        assert_eq!(
            as_query(true, "ᴏᴄᴄᴀꜱɪᴏɴᴀʟ ʙᴜɢꜱ ᴀɴᴅ ɢʟɪᴛᴄʜᴇꜱ"),
            "query: occasional bugs and glitches"
        );
        assert_eq!(as_passage(false, "ʀᴇɢᴜʟᴀʀ ᴜᴘᴅᴀᴛᴇꜱ"), "regular updates");
        assert!(
            matches!(
                plain("nothing to fold, ünïcödé"),
                std::borrow::Cow::Borrowed(_)
            ),
            "a claim with no small capital is not copied"
        );
    }

    #[test]
    fn a_batch_goes_through_in_pieces_no_larger_than_the_graph_takes() {
        // 256 claims through the 4B, which takes 172 at once, and every row exactly once.
        assert_eq!(pieces(256, Some(172)), vec![0..172, 172..256]);
        assert_eq!(pieces(172, Some(172)), vec![0..172]);
        assert_eq!(pieces(5, Some(2)), vec![0..2, 2..4, 4..5]);
        // A reader that names no limit, and one naming zero, which is no answer to divide by.
        assert_eq!(pieces(256, None), vec![0..256]);
        assert_eq!(pieces(3, Some(0)), vec![0..1, 1..2, 2..3]);
        assert_eq!(
            pieces(0, Some(172)),
            <[std::ops::Range<usize>; 0]>::default()
        );
    }

    #[test]
    fn a_reader_is_checked_against_the_categories_it_names_rather_than_a_word_for_them() {
        // The list of categories a model answered is in the file. Anything else is a word somebody
        // has to keep in step by hand.
        let ids: Vec<String> = crate::taxonomy::SHEET
            .iter()
            .map(|category| category.id.to_owned())
            .collect();
        assert!(crate::taxonomy::categories_still_mean(&ids));

        let mut shuffled = ids.clone();
        shuffled.reverse();
        assert!(
            crate::taxonomy::categories_still_mean(&shuffled),
            "a model numbers its classes however its training data did, and the order is not              what a category means"
        );

        let short: Vec<String> = ids.iter().skip(1).cloned().collect();
        assert!(!crate::taxonomy::categories_still_mean(&short));
        assert!(
            crate::taxonomy::categories_differ(&short).contains(&ids[0]),
            "a refusal has to name the category that differs, or it is the same opaque              mismatch under another spelling"
        );
    }

    pub(crate) use steamgauge_stand_ins::tiny_model::reader_record;

    pub(crate) fn provenance_from(given: &serde_json::Value) -> serde_json::Result<Provenance> {
        serde_json::from_value(reader_record(given))
    }

    fn provenance(lines: Option<Vec<Option<f32>>>) -> Provenance {
        let mut given = serde_json::json!({
            "subjects": ["verdict", "vr", "licensing"],
            "threshold": 0.69,
        });
        given["thresholds"] = serde_json::to_value(lines).expect("lines are values");
        provenance_from(&given).expect("a provenance")
    }

    #[test]
    fn a_reader_exported_without_lines_keeps_its_one_line() {
        let found = provenance(None);
        assert!((found.line_for(0) - 0.69).abs() < f32::EPSILON);
        assert!((found.line_for(2) - 0.69).abs() < f32::EPSILON);
    }

    #[test]
    fn a_subject_no_threshold_can_make_reliable_answers_nothing() {
        // Not a high line but no line: the export writes `null` where no threshold keeps the
        // promise for that subject, and its claims must be declined.
        let found = provenance(Some(vec![Some(0.55), Some(0.94), None]));
        assert!((found.line_for(0) - 0.55).abs() < f32::EPSILON);
        assert!((found.line_for(1) - 0.94).abs() < f32::EPSILON);
        assert!(found.line_for(2).is_infinite());
        assert!(1.0_f32 < found.line_for(2), "certainty must not clear it");
    }

    #[test]
    fn a_class_the_lines_do_not_reach_falls_back_rather_than_answering_everything() {
        let found = provenance(Some(vec![Some(0.55)]));
        assert!((found.line_for(2) - 0.69).abs() < f32::EPSILON);
    }

    fn speaking(lines: &[Option<f32>], spoken: serde_json::Value) -> Provenance {
        let mut given = serde_json::json!({
            "subjects": ["verdict", "vr", "licensing"],
            "threshold": 0.69,
            "thresholds": lines,
        });
        given["language_thresholds"] = spoken;
        provenance_from(&given).expect("a provenance")
    }

    #[test]
    fn a_reader_with_no_language_lines_answers_by_its_subject_lines_alone() {
        let found = provenance(Some(vec![Some(0.55), Some(0.94), None]));
        assert!(
            found.line_for_language("koreana").abs() < f32::EPSILON,
            "a reader without language lines declines nothing for its language"
        );
        assert!((found.bar(0, "koreana") - 0.55).abs() < f32::EPSILON);
    }

    #[test]
    fn a_claim_clears_the_stricter_of_its_two_lines() {
        let found = speaking(
            &[Some(0.55), Some(0.94), None],
            serde_json::json!({"english": 0.51, "koreana": 0.88}),
        );
        // The subject binds in English and the language in Korean: one line drawn mostly from
        // English claims does not hold for a language that is 1% of the set.
        assert!((found.bar(0, "english") - 0.55).abs() < f32::EPSILON);
        assert!((found.bar(0, "koreana") - 0.88).abs() < f32::EPSILON);
        assert!(
            found.bar(2, "english").is_infinite(),
            "a silenced subject stays silent however well its language reads"
        );
    }

    #[test]
    fn a_language_with_too_little_evidence_declines_rather_than_borrowing_a_line() {
        let found = speaking(
            &[Some(0.55)],
            serde_json::json!({"english": 0.51, "indonesian": null}),
        );
        assert!(
            found.bar(0, "indonesian").is_infinite(),
            "a language the export could not draw a line for answered eight claims at a third \
             right when it borrowed one"
        );
        assert!(
            found.bar(0, "swahili").is_infinite(),
            "a language absent from the map has no evidence at all, which is less than too \
             little, so it cannot be answered either"
        );
    }

    #[test]
    fn a_reader_whose_languages_all_declined_says_nothing_rather_than_everything() {
        // No map at all is a reader exported before the axis existed, and it reads as it always did.
        // An empty map is a reader that found no language it could keep a promise in. Answering
        // anyway is the failure the axis exists to stop, so it costs every answer, as wanted.
        let silent = speaking(&[Some(0.55)], serde_json::json!({}));
        assert!(silent.bar(0, "english").is_infinite());

        let unlined = speaking(&[Some(0.55)], serde_json::Value::Null);
        assert!((unlined.bar(0, "english") - 0.55).abs() < f32::EPSILON);
    }

    #[test]
    fn offsets_that_do_not_describe_the_review_give_a_window_of_nothing() {
        // A trainer-saved tokenizer pads and truncates, so a review read through it gives exactly
        // `max_tokens` entries, the tail padding at (0, 0). The claim is then looked for among
        // offsets that describe nothing, and the window still comes back a string.
        let real: Vec<(usize, usize)> = (0..10).map(|token| (token * 5, token * 5 + 4)).collect();
        let padded: Vec<(usize, usize)> = real
            .iter()
            .copied()
            .chain(std::iter::repeat_n((0, 0), 118))
            .collect();

        assert_eq!(
            centred(&padded, 0, 20, 128),
            Some((0, 0)),
            "padding at the end closes the window onto nothing"
        );
        assert_eq!(
            centred(&real, 0, 20, 128),
            Some((0, 49)),
            "the same claim, through offsets that are the review's"
        );
        // A claim past the offsets given is read from the start of the review instead, which is
        // the shape the same mistake takes when the tokenizer truncates rather than pads.
        assert_eq!(centred(&real, 500, 10, 128), Some((0, 49)));
        assert_eq!(
            centred(&[], 0, 20, 128),
            None,
            "a review with no tokens has nothing to centre on"
        );
    }

    #[test]
    fn a_window_with_no_room_to_spare_starts_at_the_claim_and_not_at_the_token_before_it() {
        let touching: Vec<(usize, usize)> =
            (0..6).map(|token| (token * 5, token * 5 + 5)).collect();
        assert_eq!(centred(&touching, 10, 5, 6), Some((10, 15)));
    }

    /// Offsets are whatever a tokenizer hands back for a stranger's text, and the first panic stops
    /// the reading of a whole library. Each case has to come back as a string.
    #[test]
    fn offsets_of_any_shape_give_a_window_rather_than_a_panic() {
        let review = "Ça tourne mal. 画面が綺麗です。";
        let claim = "画面が綺麗です。";
        let at = review.find(claim).unwrap();
        let asked = Asked {
            claim,
            language: "japanese",
            review,
            at,
            headset_only: false,
        };
        for offsets in [
            vec![(1, 2)],
            vec![(0, usize::MAX), (usize::MAX, 0)],
            vec![(20, 3), (2, 1), (0, 0)],
            vec![(review.len() + 7, review.len() + 9)],
        ] {
            for budget in [0, 1, 4, 128, usize::MAX] {
                for mark in [false, true] {
                    let window = window_around(&asked, &offsets, budget, mark);
                    assert!(
                        mark || review.contains(&window),
                        "an unmarked window is a piece of the review, got {window:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn the_claims_of_one_review_share_the_tokens_of_that_review_and_no_other() {
        let first: Arc<str> = Arc::from("It runs badly. Worth the money.");
        let second: Arc<str> = Arc::from("It runs badly. Worth the money.");
        let asked = vec![
            Asked {
                claim: "It runs badly.",
                review: &first,
                at: 0,
                language: "english",
                headset_only: false,
            },
            Asked {
                claim: "Worth the money.",
                review: &second,
                at: 0,
                language: "english",
                headset_only: false,
            },
            Asked {
                claim: "Worth the money.",
                review: &first,
                at: 15,
                language: "english",
                headset_only: false,
            },
        ];

        // The second review reads the same and is a different review: a copy of a text is
        // tokenised again rather than sharing an answer with something it only resembles.
        assert_eq!(same_review(&asked), vec![0, 1, 0]);
    }

    #[test]
    fn the_best_class_comes_back_with_a_probability_rather_than_a_logit() {
        let (best, confidence) = softmax_best(&[0.0, 4.0, 1.0]);
        assert_eq!(best, 1);
        assert!(
            (confidence - 0.936).abs() < 0.01,
            "expected roughly 0.94, got {confidence}"
        );
    }

    #[test]
    fn a_flat_answer_is_reported_as_unsure_rather_than_as_a_choice() {
        let (_, confidence) = softmax_best(&[1.0; 24]);
        assert!(
            (confidence - 1.0 / 24.0).abs() < 1e-5,
            "twenty-four equal logits is one twenty-fourth, not a decision"
        );
    }

    #[test]
    fn enormous_logits_do_not_overflow_into_nothing() {
        let (best, confidence) = softmax_best(&[90.0, 10.0]);
        assert_eq!(best, 0);
        assert!(confidence.is_finite() && confidence > 0.99);
        assert!((softmax_at(&[90.0, 10.0], 1)).is_finite());
    }

    #[test]
    fn the_masks_hold_every_row_of_the_sheet() {
        assert!(crate::taxonomy::SHEET.len() <= 64);
        let mut also = Also::default();
        let last = crate::taxonomy::SHEET.len() - 1;
        also.insert(last, Polarity::Complaint);
        assert_eq!(
            also.iter().collect::<Vec<_>>(),
            vec![(last, Polarity::Complaint)]
        );
    }

    #[test]
    fn every_other_subject_is_stored_and_read_back_with_its_polarity() {
        let at = |id: &str| {
            crate::taxonomy::SHEET
                .iter()
                .position(|row| row.id == id)
                .unwrap()
        };
        let mut also = Also::default();
        also.insert(at("controls"), Polarity::Complaint);
        also.insert(at("audio"), Polarity::Praise);
        also.insert(at("story"), Polarity::Neutral);
        let text = also.to_text().unwrap();
        assert!(text.contains("controls:complaint") && text.contains("audio:praise"));
        assert_eq!(Also::from_text(&text), also);
        assert_eq!(
            Also::default().to_text(),
            None,
            "nothing else is stored as nothing"
        );
        assert!(
            Also::from_text("no-such-row:praise").is_empty(),
            "a row this build lacks is dropped, not guessed at"
        );
    }

    #[test]
    fn a_subject_the_sheet_keeps_alone_is_never_named_beside_another() {
        let at = |id: &str| {
            crate::taxonomy::SHEET
                .iter()
                .position(|row| row.id == id)
                .unwrap()
        };
        let provenance = provenance_from(&serde_json::json!({
            "subjects": ["audio", "offtopic", "controls"],
            "threshold": 0.5,
            "aspect_thresholds": [0.5, 0.5, 0.5],
            "max_tokens": 64,
        }))
        .unwrap();
        let order = [at("audio"), at("offtopic"), at("controls")];
        // Every subject called covered and praised with near certainty.
        let sure =
            Array2::from_shape_fn((3, 4), |(_, answer)| if answer == 1 { 10.0 } else { -10.0 });
        let also = also_named(&sure.view(), 0, "english", &provenance, &order);
        let named = also.to_text().unwrap();
        assert_eq!(
            named, "controls:praise",
            "the first subject is not repeated and offtopic never stands beside another"
        );
    }

    #[test]
    fn a_reader_says_what_it_scored_on_the_held_out_games() {
        let provenance = provenance_from(&serde_json::json!({
            "subjects": ["audio"],
            "threshold": 0.5,
            "max_tokens": 64,
            "held_out": {
                "games": 59, "claims": 40_327, "coverage": 0.68, "accuracy": 0.8,
                "macro_f1": 0.78,
            },
        }))
        .unwrap();
        assert_eq!(
            provenance.held_out.map(|held_out| held_out.claims),
            Some(40_327)
        );
    }

    #[test]
    fn a_subject_below_its_line_is_not_named_beside_another() {
        let provenance = provenance_from(&serde_json::json!({
            "subjects": ["audio", "controls"],
            "threshold": 0.5,
            "aspect_thresholds": [0.5, 0.99],
            "max_tokens": 64,
        }))
        .unwrap();
        let order: Vec<usize> = ["audio", "controls"]
            .iter()
            .map(|id| {
                crate::taxonomy::SHEET
                    .iter()
                    .position(|row| row.id == *id)
                    .unwrap()
            })
            .collect();
        // Covered at about 0.95: absent at 0 against praise at 3.
        let answers = ndarray::array![[0.0, 3.0, -9.0, -9.0], [0.0, 3.0, -9.0, -9.0]];
        assert!(also_named(&answers.view(), 0, "english", &provenance, &order).is_empty());
    }

    #[test]
    fn a_subject_is_named_beside_another_only_above_its_own_line() {
        let provenance = provenance_from(&serde_json::json!({
            "subjects": ["audio", "controls"],
            "threshold": 0.5,
            "aspect_thresholds": [0.7, null],
            "max_tokens": 64,
        }))
        .unwrap();
        assert!((provenance.aspect_bar(0, "english") - 0.7).abs() < 1e-6);
        assert!(
            provenance.aspect_bar(1, "english").is_infinite(),
            "a subject with no line is never named beside another"
        );
        let headless = provenance_from(&serde_json::json!({
            "subjects": ["audio"], "threshold": 0.5, "max_tokens": 64,
        }))
        .unwrap();
        assert!(
            headless.aspect_bar(0, "english").is_infinite(),
            "a reader without the head names one subject per claim"
        );
    }

    const COMMIT: &str = "614241f622f53c4eeff9890bdc4f31cfecc418b3";

    fn pinned(revision: &'static str, hashes: [&'static str; 3]) -> Published {
        let files: Vec<crate::model::Asset> = STANDARD_FILES
            .iter()
            .zip(hashes)
            .map(|(file, sha256)| crate::model::Asset {
                sha256,
                bytes: 1,
                ..*file
            })
            .collect();
        Published {
            hub: crate::model::HUB,
            repository: "someone/game-review-reader",
            revision,
            release: "v1",
            run_id: "run-1",
            files: files.leak(),
        }
    }

    #[test]
    fn the_whole_download_counts_every_file() {
        let files: Vec<crate::model::Asset> = STANDARD_FILES
            .iter()
            .zip([700, 40, 3])
            .map(|(file, bytes)| crate::model::Asset { bytes, ..*file })
            .collect();
        let published = Published {
            files: files.leak(),
            ..pinned(COMMIT, ["", "", ""])
        };
        assert_eq!(published.total_bytes(), 743);
    }

    #[test]
    fn a_pin_with_any_hash_missing_is_no_pin_at_all() {
        let hash: &'static str = "0".repeat(64).leak();
        assert!(
            !pinned(COMMIT, [hash, hash, ""]).is_pinned(),
            "two of three files pinned would fetch the third unverified"
        );
        assert!(pinned(COMMIT, [hash, hash, hash]).is_pinned());
    }

    #[test]
    fn a_pin_with_any_length_missing_is_no_pin_at_all() {
        let hash: &'static str = "0".repeat(64).leak();
        let mut found = pinned(COMMIT, [hash, hash, hash]);
        let mut files = found.files.to_vec();
        files[2].bytes = 0;
        found.files = files.leak();
        assert!(
            !found.is_pinned(),
            "a file of unknown length cannot be counted towards a download or cut off at it"
        );
    }

    #[test]
    fn a_pin_fetches_from_a_full_commit_and_never_a_name_that_moves() {
        let hash: &'static str = "0".repeat(64).leak();
        for moving in ["", "main", "v1", "614241f"] {
            assert!(
                !pinned(moving, [hash, hash, hash]).is_pinned(),
                "{moving:?} is not a commit the files can be fetched from unchanged"
            );
        }
    }

    #[test]
    fn every_size_is_fetched_from_a_pinned_commit() {
        assert!(SIZES.iter().all(|size| size.published.is_pinned()));
    }

    #[test]
    fn a_machine_reads_with_the_largest_size_its_card_has_room_for() {
        let card = |gib: u64, shared: bool| {
            Some(crate::card::Card {
                bytes: gib * GIB,
                shared,
            })
        };
        let largest = SIZES.last().unwrap().name;
        assert_eq!(fits(card(24, false), true).name, largest);
        assert_eq!(fits(card(16, true), true).name, largest);
        assert_eq!(
            fits(card(4, false), true).name,
            "small",
            "two gigabytes of a four-gigabyte card are the desktop's"
        );
        assert_eq!(
            fits(card(24, false), false).name,
            "small",
            "a card the build cannot reach reads nothing faster"
        );
        assert_eq!(fits(None, true).name, "small");
    }

    #[test]
    fn only_a_machine_that_reaches_no_card_is_offered_a_choice_of_size() {
        let card = Some(crate::card::Card {
            bytes: 4 * GIB,
            shared: false,
        });
        assert!(
            !on_the_processor(card, true),
            "a small card still reads on the card, where a larger size would not fit"
        );
        assert!(on_the_processor(card, false));
        assert!(on_the_processor(None, true));
    }

    #[test]
    fn the_sizes_run_smallest_first_and_the_standard_one_is_where_it_always_was() {
        assert!(SIZES.windows(2).all(|pair| pair[0].needs < pair[1].needs));
        // Earlier installs hold the standard reader in this directory, so a move would make
        // each of them fetch it again.
        assert_eq!(Size::named("standard").unwrap().dir, "game-review-reader");
        assert!(Size::named("enormous").is_none());
    }

    /// One token a word, which is close enough to make the arithmetic readable.
    fn words(review: &str) -> Vec<(usize, usize)> {
        let mut offsets = Vec::new();
        let mut at = 0;
        for word in review.split(' ') {
            offsets.push((at, at + word.len()));
            at += word.len() + 1;
        }
        offsets
    }

    /// The trainer writes the pair one way and the reader has to write it the same way.
    #[test]
    fn a_pair_is_written_the_way_the_model_was_trained_on_it() {
        assert_eq!(as_query(false, "it crashes"), "it crashes");
        assert_eq!(as_passage(false, "the review"), "the review");
        assert_eq!(as_query(true, "it crashes"), "query: it crashes");
        assert_eq!(as_passage(true, "the review"), "passage: the review");
    }

    #[test]
    fn the_window_is_centred_on_the_claim_not_the_start_of_the_review() {
        let review = (0..40)
            .map(|n| format!("w{n}"))
            .collect::<Vec<_>>()
            .join(" ");
        let offsets = words(&review);
        let (at, length) = (offsets[30].0, offsets[30].1 - offsets[30].0);

        let (opens, closes) = centred(&offsets, at, length, 12).unwrap();
        let kept = &review[opens..closes];
        assert!(
            kept.contains("w30"),
            "the claim itself must be in its own window"
        );
        assert!(
            kept.contains("w28") && kept.contains("w32"),
            "a budget of twelve tokens should reach either side, got {kept:?}"
        );
        assert!(
            !kept.contains("w0 ") && !kept.contains("w39"),
            "the window must not run to the ends of the review, got {kept:?}"
        );
    }

    #[test]
    fn the_headset_is_said_in_the_words_the_trainer_writes() {
        // Written out rather than shared: `HEADSET` in training/train.py holds the same string,
        // and training/test_headset.py checks it the same way from the other side.
        assert_eq!(HEADSET, "Played in a VR headset.");
    }

    #[test]
    fn the_mark_goes_round_the_claim_and_nothing_else() {
        // Written out rather than computed, because the one thing this has to match is a
        // string built by `training/train.py`, and a test that computes it the same way the
        // code does would agree with a mistake.
        let review = "before it. the claim itself. after it.";
        let claim = "the claim itself.";
        let asked = Asked {
            claim,
            language: "english",
            review,
            at: review.find(claim).unwrap(),
            headset_only: false,
        };
        assert_eq!(
            window_around(&asked, &words(review), 512, true),
            "before it. ** the claim itself. ** after it."
        );
        assert_eq!(window_around(&asked, &words(review), 512, false), review);
    }

    #[test]
    fn a_budget_that_fits_the_whole_review_keeps_all_of_it() {
        let review = "one two three four five";
        let offsets = words(review);
        let (opens, closes) = centred(&offsets, offsets[2].0, 5, 512).unwrap();
        assert_eq!(&review[opens..closes], review);
    }

    #[test]
    fn a_claim_longer_than_the_budget_still_yields_a_window() {
        // The spare is zero here and the arithmetic must not run off either end.
        let review = "one two three four five";
        let offsets = words(review);
        let (opens, closes) = centred(&offsets, 0, review.len(), 4).unwrap();
        assert!(opens < closes && closes <= review.len());
    }

    /// The trainer cuts the same window in `training/train.py`, and `training/test_window.py`
    /// holds it to these same cases. A model read a window other than the one it was trained on
    /// still answers, so only the two tests side by side show the drift.
    #[test]
    fn every_window_case_is_cut_as_the_trainer_cuts_it() {
        #[derive(serde::Deserialize)]
        struct Case {
            name: String,
            review: String,
            offsets: Vec<(usize, usize)>,
            at: usize,
            length: usize,
            budget: usize,
            window: String,
        }
        #[derive(serde::Deserialize)]
        struct Cases {
            cases: Vec<Case>,
        }
        let cases: Cases =
            serde_json::from_str(include_str!("../../../reference/window-cases.json")).unwrap();
        assert_eq!(cases.cases.len(), 8);
        for case in cases.cases {
            let asked = Asked {
                claim: &case.review[case.at..case.at + case.length],
                language: "english",
                review: &case.review,
                at: case.at,
                headset_only: false,
            };
            assert_eq!(
                window_around(&asked, &case.offsets, case.budget, false),
                case.window,
                "{}",
                case.name
            );
        }
    }

    /// A size published on a stand-in Hub, whose files hold `contents` and are pinned to them,
    /// or to nothing where `pin` is false.
    fn published_on(hub: &stand_in::Server, contents: [&[u8]; 3], pin: bool) -> Size {
        let files: Vec<crate::model::Asset> = STANDARD_FILES
            .iter()
            .zip(contents)
            .map(|(file, content)| crate::model::Asset {
                sha256: if pin {
                    crate::embed::sha256_hex(std::str::from_utf8(content).unwrap()).leak()
                } else {
                    ""
                },
                bytes: content.len() as u64,
                ..*file
            })
            .collect();
        Size {
            published: Published {
                hub: hub.origin().leak(),
                repository: "someone/game-review-reader",
                revision: COMMIT,
                release: "v1",
                run_id: "run-1",
                files: files.leak(),
            },
            ..SIZES[0]
        }
    }

    const CONTENTS: [&[u8]; 3] = [b"the graph", b"the tokenizer", b"the record"];

    fn hub_with_contents() -> stand_in::Server {
        stand_in::Server::new(|asked| {
            let name = asked.path().rsplit('/').next().unwrap_or_default();
            STANDARD_FILES
                .iter()
                .zip(CONTENTS)
                .find(|(file, _)| file.remote == name)
                .map_or_else(
                    || stand_in::Answer::status(404),
                    |(_, content)| stand_in::Answer::body(content),
                )
        })
    }

    #[tokio::test]
    async fn nothing_is_fetched_until_something_is_published() {
        // The empty pin must refuse rather than reach for the network. A refusal that names
        // the directory is what the CLI turns into advice to train one or pass --model.
        let hub = hub_with_contents();
        let unpublished = published_on(&hub, CONTENTS, false);
        let dir = crate::tempdir::Dir::new();
        let target = dir.path().join("reader");
        let refused = ensure(&unpublished, &target, |_| {}).await;
        assert!(
            matches!(refused, Err(Error::NoAnchors { .. })),
            "{refused:?}"
        );
        assert!(
            !target.exists(),
            "a refused fetch must leave nothing behind"
        );
        assert!(hub.asked().is_empty());
    }

    #[tokio::test]
    async fn a_published_size_is_fetched_file_by_file_from_its_commit() {
        let hub = hub_with_contents();
        let size = published_on(&hub, CONTENTS, true);
        let dir = crate::tempdir::Dir::new();
        let target = dir.path().join("reader");
        assert_eq!(size.published.bytes_left(&target), 9 + 13 + 10);

        ensure(&size, &target, |_| {}).await.unwrap();
        for (file, content) in STANDARD_FILES.iter().zip(CONTENTS) {
            assert_eq!(std::fs::read(target.join(file.local)).unwrap(), content);
        }
        assert_eq!(size.published.bytes_left(&target), 0);
        let asked: Vec<String> = hub
            .asked()
            .iter()
            .map(|one| one.path().to_owned())
            .collect();
        assert_eq!(
            asked,
            ["model.onnx", "tokenizer.json", "reader.json"]
                .map(|name| format!("/someone/game-review-reader/resolve/{COMMIT}/{name}"))
        );
    }

    #[test]
    fn a_size_nobody_has_put_in_the_working_tree_lives_in_the_cache() {
        for size in SIZES {
            assert_eq!(
                size.home(),
                crate::model::default_cache_dir().join(size.dir)
            );
        }
    }

    #[test]
    fn a_reader_is_here_by_its_pins_in_the_apps_folder_and_by_its_graph_anywhere_else() {
        let hub = hub_with_contents();
        let size = published_on(&hub, CONTENTS, true);
        let root = crate::tempdir::Dir::new();
        let cache = root.path().join("cache");
        let elsewhere = root.path().join("elsewhere");
        let folder = cache.join(size.dir);
        let write = |dir: &Path, name: &str, content: &[u8]| {
            std::fs::create_dir_all(dir).unwrap();
            std::fs::write(dir.join(name), content).unwrap();
        };

        write(&folder, "model.onnx", CONTENTS[0]);
        assert_eq!(size.state_in(&folder, &cache), (false, 32));
        size.published.settle(&folder).unwrap();
        assert_eq!(size.state_in(&folder, &cache), (false, 23));

        write(&folder, "tokenizer.json", CONTENTS[1]);
        write(&folder, "reader.json", CONTENTS[2]);
        size.published.settle(&folder).unwrap();
        assert_eq!(size.state_in(&folder, &cache), (true, 0));

        write(&folder, "reader.json", b"THE RECORD");
        assert_eq!(size.state_in(&folder, &cache), (false, 10));
        assert_eq!(size.published.bytes_left(&folder), 10);

        write(&folder, "reader.json", CONTENTS[2]);
        std::fs::remove_file(folder.join("tokenizer.json")).unwrap();
        std::fs::remove_file(folder.join("reader.json")).unwrap();
        assert_eq!(size.state_in(&folder, &elsewhere), (true, 0));

        let other = cache.join(SIZES[1].dir);
        write(&other, "model.onnx", CONTENTS[0]);
        write(&cache, "model.onnx", CONTENTS[0]);
        assert_eq!(size.state_in(&other, &cache), (true, 0));
        assert_eq!(size.state_in(&cache, &cache), (true, 0));

        let unpublished = published_on(&hub, CONTENTS, false);
        assert_eq!(unpublished.state_in(&folder, &cache), (true, 0));

        let without_graph = cache.join("without graph");
        write(&without_graph, "tokenizer.json", CONTENTS[1]);
        write(&without_graph, "reader.json", CONTENTS[2]);
        let own = cache.join(size.dir);
        std::fs::remove_file(own.join("model.onnx")).unwrap();
        write(&own, "tokenizer.json", CONTENTS[1]);
        write(&own, "reader.json", CONTENTS[2]);
        size.published.settle(&own).unwrap();
        size.published.settle(&without_graph).unwrap();
        assert_eq!(size.state_in(&own, &cache), (false, 9));
        assert_eq!(size.state_in(&without_graph, &cache), (false, 9));
    }

    #[test]
    fn a_stale_graph_counts_its_whole_download() {
        let hub = hub_with_contents();
        let size = published_on(&hub, CONTENTS, true);
        let root = crate::tempdir::Dir::new();
        let cache = root.path().join("cache");
        let folder = cache.join(size.dir);
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("model.onnx"), b"the stale").unwrap();
        std::fs::write(folder.join("tokenizer.json"), CONTENTS[1]).unwrap();
        std::fs::write(folder.join("reader.json"), CONTENTS[2]).unwrap();
        size.published.settle(&folder).unwrap();
        assert_eq!(size.state_in(&folder, &cache), (false, 9));
    }

    #[test]
    fn a_folder_that_is_not_the_apps_holds_a_reader_by_its_graph_alone() {
        let hub = hub_with_contents();
        let size = published_on(&hub, CONTENTS, true);
        let root = crate::tempdir::Dir::new();
        assert!(!root.path().starts_with(crate::model::default_cache_dir()));

        let empty = root.path().join("empty");
        std::fs::create_dir_all(&empty).unwrap();
        assert!(!size.here(&empty));
        assert_eq!(size.left_to_fetch(&empty), 9 + 13 + 10);

        let tried = root.path().join("tried");
        std::fs::create_dir_all(&tried).unwrap();
        std::fs::write(tried.join("model.onnx"), CONTENTS[0]).unwrap();
        assert!(size.here(&tried));
        assert_eq!(size.left_to_fetch(&tried), 0);
    }

    #[test]
    fn half_of_memory_a_card_shares_with_the_processor_is_the_cards() {
        let shared = |gib: u64| {
            Some(crate::card::Card {
                bytes: gib * GIB,
                shared: true,
            })
        };
        assert_eq!(fits(shared(4), true).name, "small");
        assert_eq!(fits(shared(8), true).name, "standard");
    }

    #[test]
    fn one_class_s_probability_is_its_share_of_the_softmax() {
        let logits = [0.0, 4.0, 1.0];
        let (best, confidence) = softmax_best(&logits);
        assert!((softmax_at(&logits, best) - confidence).abs() < 1e-6);
        assert!((softmax_at(&logits, 0) - 0.017_148).abs() < 1e-5);
        let total: f32 = (0..3).map(|class| softmax_at(&logits, class)).sum();
        assert!((total - 1.0).abs() < 1e-6);
        assert!(softmax_at(&logits, 3).abs() < f32::EPSILON, "no such class");
    }

    #[test]
    fn a_tie_goes_to_the_first_class_as_the_trainers_argmax_gives_it() {
        assert_eq!(softmax_best(&[2.0, 2.0, 1.0]).0, 0);
        assert_eq!(softmax_best(&[1.0, 3.0, 3.0]).0, 1);
    }

    #[test]
    fn the_budget_spends_the_claim_twice_and_four_special_tokens_and_splits_what_is_left() {
        let review = (0..40)
            .map(|n| format!("w{n}"))
            .collect::<Vec<_>>()
            .join(" ");
        let offsets = words(&review);
        let at = offsets[20].0;
        let length = offsets[22].1 - at;
        // Twenty-one tokens less three twice and four is eleven, five either side.
        let (opens, closes) = centred(&offsets, at, length, 21).unwrap();
        assert_eq!(
            &review[opens..closes],
            "w15 w16 w17 w18 w19 w20 w21 w22 w23 w24 w25 w26 w27"
        );
    }

    fn sheet_row(id: &str) -> usize {
        crate::taxonomy::SHEET
            .iter()
            .position(|category| category.id == id)
            .unwrap()
    }

    /// A tiny reader in `dir`, trained, as far as `reader.json` says, on the sheet's subjects in
    /// reverse: "crashes" argues for bugs and "pretty" for graphics, five each a time it appears,
    /// "love" for praise and "hate" for complaint. `settings` is laid over its record.
    fn tiny_reader(dir: &Path, settings: &serde_json::Value) {
        let subjects: Vec<&str> = crate::taxonomy::SHEET
            .iter()
            .rev()
            .map(|category| category.id)
            .collect();
        crate::tiny_model::reader(dir, &subjects, settings);
    }

    fn alone(claim: &str) -> Asked<'_> {
        Asked {
            claim,
            language: "english",
            review: claim,
            at: 0,
            headset_only: false,
        }
    }

    fn in_review<'a>(review: &'a str, claim: &'a str, headset_only: bool) -> Asked<'a> {
        Asked {
            claim,
            language: "english",
            review,
            at: review.find(claim).unwrap(),
            headset_only,
        }
    }

    fn said(reading: &Reading) -> (Option<usize>, Polarity, u32) {
        (
            reading.subject,
            reading.polarity,
            reading.confidence.to_bits(),
        )
    }

    #[test]
    fn a_reader_answers_in_the_sheet_s_order_whatever_order_it_was_trained_in() {
        let dir = crate::tempdir::Dir::new();
        tiny_reader(dir.path(), &serde_json::json!({"prefix": true}));
        let mut reader = ClaimReader::load(dir.path()).unwrap();
        assert_eq!(reader.device(), "cpu");

        let readings = reader
            .read(&[
                alone("it crashes and i hate it"),
                alone("so pretty i love it"),
                alone("nothing to see"),
            ])
            .unwrap();
        assert_eq!(readings.len(), 3);
        assert_eq!(readings[0].subject, Some(sheet_row("bugs")));
        assert_eq!(readings[0].polarity, Polarity::Complaint);
        let sure = 5.0_f32.exp() / (5.0_f32.exp() + 25.0);
        assert!(
            (readings[0].confidence - sure).abs() < 1e-5,
            "{}",
            readings[0].confidence
        );
        assert_eq!(readings[1].subject, Some(sheet_row("graphics")));
        assert_eq!(readings[1].polarity, Polarity::Praise);
        assert_eq!(
            readings[2].subject, None,
            "one in twenty-six is under the line"
        );
        assert!(reader.read(&[]).unwrap().is_empty());
    }

    #[test]
    fn a_claim_whose_confidence_sits_exactly_on_its_line_is_answered() {
        let dir = crate::tempdir::Dir::new();
        tiny_reader(dir.path(), &serde_json::json!({"prefix": true}));
        let claim = "it crashes and i hate it";
        let sure = ClaimReader::load(dir.path())
            .unwrap()
            .read(&[alone(claim)])
            .unwrap()[0]
            .confidence;

        let on_the_line = dir.path().join("on-the-line");
        tiny_reader(
            &on_the_line,
            &serde_json::json!({"prefix": true, "threshold": sure}),
        );
        let mut reader = ClaimReader::load(&on_the_line).unwrap();
        assert_eq!(
            reader.provenance.bar(0, "english").to_bits(),
            sure.to_bits(),
            "the line is the confidence itself"
        );
        let read = reader.read(&[alone(claim)]).unwrap();
        assert_eq!(read[0].confidence.to_bits(), sure.to_bits());
        assert_eq!(read[0].subject, Some(sheet_row("bugs")));
    }

    #[test]
    fn a_claim_is_read_only_as_far_as_the_reader_was_trained_to_read() {
        let dir = crate::tempdir::Dir::new();
        tiny_reader(dir.path(), &serde_json::json!({"max_tokens": 3}));
        let mut reader = ClaimReader::load(dir.path()).unwrap();
        let readings = reader
            .read(&[alone("it is crashes"), alone("it is really crashes")])
            .unwrap();
        assert_eq!(readings[0].subject, Some(sheet_row("bugs")));
        assert_eq!(readings[1].subject, None);
    }

    #[test]
    fn a_batch_read_in_pieces_reads_every_claim_as_it_reads_it_alone() {
        let dir = crate::tempdir::Dir::new();
        tiny_reader(dir.path(), &serde_json::json!({"max_batch": 2}));
        let mut reader = ClaimReader::load(dir.path()).unwrap();
        let claims = [
            "it crashes",
            "pretty",
            "nothing much to say here at all",
            "i hate how it crashes",
            "love it",
        ];
        let together = reader
            .read(&claims.map(alone))
            .unwrap()
            .iter()
            .map(said)
            .collect::<Vec<_>>();
        let apart = claims
            .iter()
            .map(|claim| said(&reader.read(&[alone(claim)]).unwrap()[0]))
            .collect::<Vec<_>>();
        assert_eq!(together, apart);
    }

    #[test]
    fn a_reader_trained_on_context_reads_the_claim_beside_its_window() {
        let dir = crate::tempdir::Dir::new();
        tiny_reader(
            dir.path(),
            &serde_json::json!({"context": true, "prefix": true}),
        );
        let mut reader = ClaimReader::load(dir.path()).unwrap();
        let review = "it crashes. great";
        let read = reader.read(&[in_review(review, "great", false)]).unwrap();
        assert_eq!(read[0].subject, Some(sheet_row("bugs")), "from its window");

        let alone_dir = dir.path().join("alone");
        tiny_reader(&alone_dir, &serde_json::json!({"prefix": true}));
        let mut alone_reader = ClaimReader::load(&alone_dir).unwrap();
        let read = alone_reader
            .read(&[in_review(review, "great", false)])
            .unwrap();
        assert_eq!(read[0].subject, None);
    }

    #[test]
    fn the_window_is_marked_and_told_of_the_headset_as_the_reader_was_trained() {
        let dir = crate::tempdir::Dir::new();
        tiny_reader(
            dir.path(),
            &serde_json::json!({"context": true, "mark": true, "headset_marker": true}),
        );
        let reader = ClaimReader::load(dir.path()).unwrap();
        let review = "before it. the claim itself. after it.";
        let asked = [
            in_review(review, "the claim itself.", true),
            in_review(review, "after it.", false),
        ];
        let expected = [
            "Played in a VR headset. before it. ** the claim itself. ** after it.",
            "before it. the claim itself. ** after it. **",
        ];
        assert_eq!(reader.windows_for(&asked), expected);
        assert_eq!(reader.encoder().windows_for(&asked), expected);

        let unmarked = dir.path().join("unmarked");
        tiny_reader(&unmarked, &serde_json::json!({"context": true}));
        let reader = ClaimReader::load(&unmarked).unwrap();
        assert_eq!(
            reader.windows_for(&asked[..1]),
            [review],
            "a reader never told of headsets is told nothing"
        );
    }

    #[test]
    fn every_claim_of_a_review_is_centred_on_itself() {
        let dir = crate::tempdir::Dir::new();
        tiny_reader(
            dir.path(),
            &serde_json::json!({"context": true, "max_tokens": 8}),
        );
        let reader = ClaimReader::load(dir.path()).unwrap();
        let review = (0..20)
            .map(|n| format!("w{n}"))
            .collect::<Vec<_>>()
            .join(" ");
        let asked = [
            in_review(&review, "w5", false),
            in_review(&review, "w15", false),
        ];
        assert_eq!(reader.windows_for(&asked), ["w4 w5 w6", "w14 w15 w16"]);
    }

    #[test]
    fn a_tokenizer_whose_offsets_stop_short_of_the_text_is_refused() {
        let dir = crate::tempdir::Dir::new();
        tiny_reader(dir.path(), &serde_json::json!({}));
        let letters = |dropped: &str| {
            let kept: String = ('a'..='z')
                .filter(|letter| !dropped.contains(*letter))
                .collect();
            crate::tiny_model::letter_tokenizer(&kept)
        };
        // The probe ends "dog": without a "g" the offsets stop a byte short, which is allowed.
        crate::tiny_model::write_json(&dir.path().join("tokenizer.json"), &letters("g"));
        ClaimReader::load(dir.path()).unwrap();
        // Without "o" either they stop two short, as a tokenizer reporting padding does.
        crate::tiny_model::write_json(&dir.path().join("tokenizer.json"), &letters("og"));
        let refused = ClaimReader::load(dir.path());
        assert!(matches!(refused, Err(Error::Tokenizer(_))), "{refused:?}");
    }

    #[test]
    fn the_polarity_heads_answers_are_in_the_trainers_order() {
        assert_eq!(Polarity::from_index(0), Polarity::Praise);
        assert_eq!(Polarity::from_index(1), Polarity::Complaint);
        assert_eq!(Polarity::from_index(2), Polarity::Neutral);
    }
}
