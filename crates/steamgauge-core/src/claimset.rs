//! Drawing claims to be labelled, and handing them out as batches.
//!
//! A batch is a review with its claims numbered, because a claim alone is often unreadable ("it
//! doesn't"). Selection is by hash of the review id, so a growing corpus does not renumber labelled
//! reviews and a seed draws the same sample on any machine.

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::{Result, figure_text::thousands};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DrawnClaim {
    pub index: u16,
    /// Byte offsets into [`DrawnReview::text`]. The published label set carries these rather than
    /// text, so no one's words are redistributed.
    pub start: u32,
    pub end: u32,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DrawnReview {
    pub id: String,
    pub app_id: u32,
    pub language: String,
    /// `stratified` is training data and `random` is held back.
    pub subset: String,
    pub claims: Vec<DrawnClaim>,
    /// Claims the labeller is asked about, where that is not all of them. The rest are shown as
    /// context, since a claim like "it doesn't" cannot be labelled without its review.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asked: Option<Vec<u16>>,
    /// The review as cut: the kept copy where the game keeps one, else the capture's. Every offset
    /// above counts in it. Empty for a review read back from a sample.
    #[serde(skip)]
    pub text: String,
}

impl DrawnReview {
    #[must_use]
    pub fn asks(&self, index: u16) -> bool {
        self.asked
            .as_ref()
            .is_none_or(|asked| asked.contains(&index))
    }

    #[must_use]
    pub fn asked_count(&self) -> usize {
        self.asked.as_ref().map_or(self.claims.len(), Vec::len)
    }
}

#[derive(Debug, Clone, Copy)]
pub struct DrawReport {
    pub reviews: usize,
    pub claims: usize,
    pub batches: usize,
}

impl DrawReport {
    #[must_use]
    #[expect(
        clippy::cast_precision_loss,
        reason = "a sample is thousands of claims, not 2^53 of them"
    )]
    pub fn per_review(&self) -> f64 {
        if self.reviews == 0 {
            return 0.0;
        }
        self.claims as f64 / self.reviews as f64
    }
}

/// Every claim of a drawn review is labelled, never a subset: a review labelled in part cannot
/// say what share of a corpus is contentless.
///
/// # Errors
///
/// Fails if there is no capture for the app, or the game's kept text cannot be read.
pub fn draw(
    out_dir: &Path,
    app_id: u32,
    wanted: usize,
    english_share: f64,
    seed: u64,
    subset: &str,
    game: &Path,
) -> Result<Vec<DrawnReview>> {
    draw_cut_from(
        out_dir,
        app_id,
        wanted,
        english_share,
        seed,
        subset,
        game,
        true,
    )
}

/// A review is cut from its kept copy where `under_kept_marks` is set and the kept copy holds the
/// capture's words under censor marks, so labels keep their bytes. Otherwise it is cut from the
/// capture, which holds the words as written.
#[expect(
    clippy::too_many_arguments,
    reason = "the arguments of draw, and whether to cut under kept marks"
)]
fn draw_cut_from(
    out_dir: &Path,
    app_id: u32,
    wanted: usize,
    english_share: f64,
    seed: u64,
    subset: &str,
    game: &Path,
    under_kept_marks: bool,
) -> Result<Vec<DrawnReview>> {
    let snapshot = crate::embed::latest_snapshot(out_dir, app_id)?;
    let kept = kept_if_any(game)?;
    // Two draws so the language mix is decided rather than inherited: the reports default to
    // English, and a corpus drawn straight would train mostly on whichever language dominates it.
    #[expect(
        clippy::cast_precision_loss,
        reason = "a sample is hundreds of reviews, not 2^53 of them"
    )]
    #[expect(
        clippy::cast_sign_loss,
        clippy::cast_possible_truncation,
        reason = "english_share is a share and wanted is a count"
    )]
    let english_wanted = (wanted as f64 * english_share.clamp(0.0, 1.0)).round() as usize;
    let mut english: crate::bounded::Smallest<[u8; 32], DrawnReview> =
        crate::bounded::Smallest::new(english_wanted);
    let mut rest: crate::bounded::Smallest<[u8; 32], DrawnReview> =
        crate::bounded::Smallest::new(wanted.saturating_sub(english_wanted));

    crate::capture::for_each_body(&snapshot, |id, language, captured| {
        let text = if under_kept_marks {
            text_to_cut(&kept, id, captured)
        } else {
            captured
        };
        let found = crate::claims::claims_of(text);
        if found.is_empty() {
            return Ok(());
        }
        let claims = found
            .into_iter()
            .enumerate()
            .map(|(index, (at, claim))| DrawnClaim {
                index: u16::try_from(index).unwrap_or(u16::MAX),
                start: u32::try_from(at.start).unwrap_or(u32::MAX),
                end: u32::try_from(at.end).unwrap_or(u32::MAX),
                text: claim.into_owned(),
            })
            .collect();
        let drawn = DrawnReview {
            id: id.to_owned(),
            app_id,
            language: language.to_owned(),
            subset: subset.to_owned(),
            claims,
            asked: None,
            text: text.to_owned(),
        };
        let key = crate::bounded::rank(seed, "claims", id);
        if language == "english" {
            english.offer(key, drawn);
        } else {
            rest.offer(key, drawn);
        }
        Ok(())
    })?;

    let mut drawn = english.take();
    drawn.extend(rest.take());
    drawn.sort_by(|left, right| left.id.cmp(&right.id));
    Ok(drawn)
}

/// No app id, rating, language name or prediction: a label made from more than the claim, its
/// review and the headset fact measures what the labeller was told. The fact is left out where
/// the store was never asked, rather than written as "no".
#[derive(Debug, Clone, Serialize)]
struct Handout<'a> {
    review_id: &'a str,
    review: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    headset_only: Option<bool>,
    claims: Vec<HandoutClaim<'a>>,
}

#[derive(Debug, Clone, Serialize)]
struct HandoutClaim<'a> {
    index: u16,
    text: &'a str,
}

/// # Errors
///
/// Fails if the directory cannot be created or a file cannot be written.
pub fn write_set(
    dir: &Path,
    drawn: &[DrawnReview],
    reviews_per_batch: usize,
) -> Result<DrawReport> {
    write_set_handing_out(
        dir,
        drawn,
        reviews_per_batch,
        &std::collections::HashSet::new(),
    )
}

/// A reading that grows keeps the whole draw in its sample, so labels already made stay in
/// question, and only the rest is handed out. The report counts what is handed out.
///
/// Review text is kept beside the game's sets first, so label offsets stay valid.
///
/// # Errors
///
/// Refuses a review whose kept copy reads differently from the one drawn. Fails if the
/// directory cannot be created or a file cannot be written.
pub fn write_set_handing_out<S: std::hash::BuildHasher>(
    dir: &Path,
    drawn: &[DrawnReview],
    reviews_per_batch: usize,
    answered: &std::collections::HashSet<String, S>,
) -> Result<DrawReport> {
    let captured: Vec<&DrawnReview> = drawn
        .iter()
        .filter(|review| !review.text.is_empty())
        .collect();
    if let Some(first) = captured.first() {
        keep_reviews(
            &game_of(dir, first.app_id),
            captured.iter().map(|review| KeptReview {
                review_id: review.id.clone(),
                language: review.language.clone(),
                text: review.text.clone(),
            }),
        )?;
    }
    std::fs::create_dir_all(dir)?;
    crate::whole_file::write(
        &dir.join("sample.json"),
        &serde_json::to_vec_pretty(&drawn)?,
    )?;
    let to_hand_out: Vec<&DrawnReview> = drawn
        .iter()
        .filter(|review| !answered.contains(&review.id))
        .collect();

    let batches = dir.join("batches");
    std::fs::create_dir_all(&batches)?;
    // A smaller draw than last time leaves the previous tail on disk, and those files look like
    // work to hand out.
    if let Ok(entries) = std::fs::read_dir(&batches) {
        for stale in entries.filter_map(std::result::Result::ok) {
            let path = stale.path();
            let named = path.extension().is_some_and(|kind| kind == "json")
                && path
                    .file_stem()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with("batch-"));
            if named {
                std::fs::remove_file(&path)?;
            }
        }
    }

    let headset_only = crate::facts::Facts::around(dir).map(|facts| facts.headset_only);
    let mut written = 0;
    if reviews_per_batch > 0 {
        for (index, chunk) in to_hand_out.chunks(reviews_per_batch).enumerate() {
            let items: Vec<Handout<'_>> = chunk
                .iter()
                .map(|&review| Handout {
                    review_id: &review.id,
                    review: rejoined(review),
                    headset_only,
                    claims: review
                        .claims
                        .iter()
                        .filter(|claim| review.asks(claim.index))
                        .map(|claim| HandoutClaim {
                            index: claim.index,
                            text: &claim.text,
                        })
                        .collect(),
                })
                .collect();
            crate::whole_file::write(
                &batches.join(format!("batch-{index:03}.json")),
                &serde_json::to_vec_pretty(&items)?,
            )?;
            written += 1;
        }
    }

    Ok(DrawReport {
        reviews: to_hand_out.len(),
        claims: to_hand_out.iter().map(|review| review.asked_count()).sum(),
        batches: written,
    })
}

/// A review with a skipped claim is not answered: it goes out again whole.
///
/// # Errors
///
/// Fails if the reading's labels cannot be read.
pub fn answered_reviews(
    dir: &Path,
    drawn: &[DrawnReview],
) -> Result<std::collections::HashSet<String>> {
    let Ok(bytes) = std::fs::read(dir.join("labels.json")) else {
        return Ok(std::collections::HashSet::new());
    };
    let labels: Vec<ClaimLabel> = serde_json::from_slice(&bytes)?;
    let labelled: std::collections::HashSet<(&str, u16)> = labels
        .iter()
        .map(|label| (label.review_id.as_str(), label.index))
        .collect();
    Ok(drawn
        .iter()
        .filter(|review| {
            review
                .claims
                .iter()
                .filter(|claim| review.asks(claim.index))
                .all(|claim| labelled.contains(&(review.id.as_str(), claim.index)))
        })
        .map(|review| review.id.clone())
        .collect())
}

/// Rebuilt rather than stored twice, so a claim that reads oddly is visibly the splitter's doing.
fn rejoined(review: &DrawnReview) -> String {
    review
        .claims
        .iter()
        .map(|claim| claim.text.as_str())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Not the versions this build holds: a revision that lands while a labeller works must not
/// reach back into what they were asked, or a set claims rules its labeller never saw.
#[derive(Debug, Clone)]
pub struct Sheet {
    pub taxonomy: String,
    /// Named rather than defaulted: a default is wrong exactly for the first set a second model
    /// writes, which nobody would think to check.
    pub produced_by: String,
}

impl Default for Sheet {
    /// What this build would hand out now, right for a set drawn and labelled without a revision
    /// between.
    fn default() -> Self {
        Self {
            taxonomy: crate::taxonomy::sheet(),
            produced_by: String::new(),
        }
    }
}

/// A second subject carries its own polarity: "Great music, awful controls" says opposite things
/// about two subjects.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Also {
    pub subject: String,
    pub polarity: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ReturnedClaimLabel {
    pub review_id: String,
    pub index: u16,
    pub subject: String,
    pub polarity: String,
    pub ironic: bool,
    pub confidence: String,
    pub ambiguous: bool,
    #[serde(default)]
    pub split_wrong: bool,
    /// Absent from a file written to a sheet that did not ask, which differs from an empty list.
    #[serde(default)]
    pub also: Option<Vec<Also>>,
}

impl ReturnedClaimLabel {
    /// Whether every word is one the sheet offers and the other subjects are possible: never the
    /// claim's own, never repeated, never beside `offtopic`, and none under `verdict` or
    /// `offtopic`.
    fn is_on_the_sheet(&self) -> bool {
        let known = |subject: &str| {
            crate::taxonomy::SHEET
                .iter()
                .any(|category| category.id == subject)
        };
        let row = crate::taxonomy::by_id;
        let also = self.also.as_deref().unwrap_or_default();
        let mut named = std::collections::HashSet::new();
        known(&self.subject)
            && crate::taxonomy::POLARITY.contains(&self.polarity.as_str())
            && crate::taxonomy::CONFIDENCE.contains(&self.confidence.as_str())
            && (also.is_empty() || !row(&self.subject).is_some_and(|first| first.alone))
            && also.iter().all(|other| {
                known(&other.subject)
                    && row(&other.subject).is_some_and(|beside| beside.beside)
                    && other.subject != self.subject
                    && crate::taxonomy::POLARITY.contains(&other.polarity.as_str())
                    && named.insert(other.subject.as_str())
            })
    }

    fn rejected(&self) -> String {
        let others: Vec<String> = self
            .also
            .iter()
            .flatten()
            .map(|other| format!("{} {}", other.subject, other.polarity))
            .collect();
        format!(
            "{}#{} {} / {} / {}{}",
            self.review_id,
            self.index,
            self.subject,
            self.polarity,
            self.confidence,
            if others.is_empty() {
                String::new()
            } else {
                format!(" / also {}", others.join(", "))
            }
        )
    }
}

impl ClaimLabel {
    /// Two labels are of one claim where these are equal. The index is the claim's place in the
    /// handout its labeller answered.
    #[must_use]
    pub const fn bytes_named(&self) -> (&str, crate::claims::Span) {
        (self.review_id.as_str(), (self.start, self.end))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaimLabel {
    pub review_id: String,
    pub index: u16,
    pub app_id: u32,
    pub language: String,
    pub subset: String,
    pub start: u32,
    pub end: u32,
    /// The wording the labeller read, as a fingerprint of the brief, so `revisit` can find labels
    /// predating a clarification. The splitter version is not recorded: whether this build still
    /// cuts there is answered by the corpus. Empty, and left out of the file, on older labels.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub taxonomy: String,
    /// Which labeller wrote it. Pooling two models without saying so turns a measurable
    /// disagreement into untraceable noise.
    #[serde(default)]
    pub produced_by: String,
    pub subject: String,
    pub polarity: String,
    pub ironic: bool,
    pub confidence: String,
    pub ambiguous: bool,
    pub split_wrong: bool,
    /// Every other subject the claim covers, each with its own polarity. Empty for a one-subject
    /// claim. None on a label from a sheet that did not ask: not flagging `split_wrong` was no
    /// answer, so what else the claim covers is unknown, not empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub also: Option<Vec<Also>>,
}

#[derive(Debug, Clone, Default)]
pub struct ClaimIngest {
    pub accepted: usize,
    /// Labels already in the set for claims the returned files do not answer: a set is labelled in
    /// sittings.
    pub kept: usize,
    /// Labels whose subject the revision moved. A rule that moves nothing was already understood,
    /// and one that moves everything was not a clarification.
    pub moved: u32,
    /// Claims drawn that came back with no label. A failure, not a gap: a partly labelled review
    /// cannot say what share names no aspect.
    pub missing: Vec<String>,
    pub unknown: Vec<String>,
    pub rejected: Vec<String>,
}

impl ClaimIngest {
    #[must_use]
    pub const fn is_clean(&self) -> bool {
        self.missing.is_empty() && self.unknown.is_empty() && self.rejected.is_empty()
    }
}

/// A set labelled once says nothing of its reliability, so a share is labelled again by another.
///
/// Drawn by hash, so a redrawn set asks about the same reviews, in an order unlike the first's.
///
/// # Errors
///
/// Fails if the set has no drawn sample, or the sample cannot be read.
pub fn draw_second(dir: &Path, share: f64, seed: u64) -> Result<Vec<DrawnReview>> {
    let drawn: Vec<DrawnReview> =
        serde_json::from_slice(&std::fs::read(dir.join("sample.json")).map_err(|error| {
            crate::Error::unless_missing(error, || crate::Error::NoReferenceSet {
                path: dir.join("sample.json"),
            })
        })?)?;

    #[expect(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "a reference set is a few hundred reviews"
    )]
    let wanted = ((drawn.len() as f64) * share.clamp(0.0, 1.0)).round() as usize;

    let mut ranked: Vec<([u8; 32], DrawnReview)> = drawn
        .into_iter()
        .map(|review| {
            (
                crate::bounded::rank(seed, "second-opinion", &review.id),
                review,
            )
        })
        .collect();
    ranked.sort_by_key(|(key, _)| *key);
    Ok(ranked
        .into_iter()
        .take(wanted)
        .map(|(_, review)| review)
        .collect())
}

/// A revision moves boundaries, and only claims near a moved one can change, so a question finds
/// them by what they say.
///
/// Words match whole words or phrases ("mod" finds neither "mods" nor "modern"). Subjects narrow it
/// to claims filed there, and with no words every claim under them is asked, for a rule that
/// narrows a whole row. Games narrow it likewise.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Question {
    #[serde(default)]
    pub words: Vec<String>,
    #[serde(default)]
    pub subjects: Vec<String>,
    #[serde(default)]
    pub apps: Vec<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub split_wrong: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ambiguous: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answered_also: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub one_in: Option<u32>,
    /// Claims named outright, as the labels store them. Only these are asked, and the other
    /// fields still narrow them.
    #[serde(default, skip_serializing_if = "std::collections::BTreeSet::is_empty")]
    pub claims: std::collections::BTreeSet<ClaimKey>,
}

/// A claim as its label stores it: the game, the review and the bytes the label covers.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct ClaimKey {
    pub app_id: u32,
    pub review_id: String,
    pub start: u32,
    pub end: u32,
}

impl ClaimKey {
    fn of(label: &ClaimLabel) -> Self {
        Self {
            app_id: label.app_id,
            review_id: label.review_id.clone(),
            start: label.start,
            end: label.end,
        }
    }
}

impl Question {
    fn names_claims(&self) -> bool {
        !self.claims.is_empty()
            || !self.words.is_empty()
            || !self.subjects.is_empty()
            || self.split_wrong.is_some()
            || self.ambiguous.is_some()
            || self.answered_also.is_some()
    }

    fn asks(&self, app_id: u32, label: &ClaimLabel, text: &str) -> bool {
        if !self.apps.is_empty() && !self.apps.contains(&app_id) {
            return false;
        }
        if !self.subjects.is_empty() && !self.subjects.contains(&label.subject) {
            return false;
        }
        if !self.claims.is_empty() && !self.claims.contains(&ClaimKey::of(label)) {
            return false;
        }
        if self
            .split_wrong
            .is_some_and(|wanted| wanted != label.split_wrong)
            || self
                .ambiguous
                .is_some_and(|wanted| wanted != label.ambiguous)
            || self
                .answered_also
                .is_some_and(|wanted| wanted != label.also.is_some())
        {
            return false;
        }
        if let Some(one_in) = self.one_in.and_then(std::num::NonZeroU32::new) {
            use sha2::Digest as _;
            let digest = sha2::Sha256::digest(format!("{}/{}", label.review_id, label.index));
            let drawn = u32::from_le_bytes([digest[0], digest[1], digest[2], digest[3]]);
            if drawn % one_in != 0 {
                return false;
            }
        }
        // The term cut drops filler words and forms phrases of two (three after a modifier), so "if
        // you like" can never be a term. A phrase is also looked for as written.
        let plain = text.to_lowercase().replace('\u{2019}', "'");
        self.words.is_empty()
            || self.words.iter().any(|word| {
                crate::said::mentions(text, word)
                    || crate::rare_subjects::contains_term(
                        &plain,
                        &word.to_lowercase().replace('\u{2019}', "'"),
                    )
            })
    }
}

/// Only claims the reader could be handed are asked, by the training export's two tests: text that
/// is a claim, and a span this build still cuts, from `cut`.
///
/// An older cut's blank option or fragment would pay for a label the export throws away.
///
/// # Errors
///
/// Fails if the set has no drawn sample or labels, or they cannot be read.
pub fn draw_revisit(
    dir: &Path,
    questions: &[Question],
    cut: &CutSpans,
) -> Result<Vec<DrawnReview>> {
    let drawn: Vec<DrawnReview> =
        serde_json::from_slice(&std::fs::read(dir.join("sample.json")).map_err(|error| {
            crate::Error::unless_missing(error, || crate::Error::NoReferenceSet {
                path: dir.join("sample.json"),
            })
        })?)?;
    let labels: Vec<ClaimLabel> =
        serde_json::from_slice(&std::fs::read(dir.join("labels.json")).map_err(|error| {
            crate::Error::unless_missing(error, || crate::Error::NoReferenceSet {
                path: dir.join("labels.json"),
            })
        })?)?;
    let filed: std::collections::HashMap<(&str, u16), &ClaimLabel> = labels
        .iter()
        .map(|label| ((label.review_id.as_str(), label.index), label))
        .collect();

    Ok(drawn
        .iter()
        .filter_map(|review| {
            // The whole review goes out, but only claims in question are asked about: the rest keep
            // their labels.
            let asked: Vec<u16> = review
                .claims
                .iter()
                .filter(|claim| {
                    !crate::claims::is_not_a_claim(&claim.text)
                        && filed
                            .get(&(review.id.as_str(), claim.index))
                            .is_some_and(|label| {
                                cut_at(cut, label).is_some()
                                    && reads_at(cut, label, &claim.text, (claim.start, claim.end))
                                    && questions.iter().any(|question| {
                                        question.asks(review.app_id, label, &claim.text)
                                    })
                            })
                })
                .map(|claim| claim.index)
                .collect();
            (!asked.is_empty()).then(|| DrawnReview {
                asked: Some(asked),
                ..review.clone()
            })
        })
        .collect())
}

/// A game drawn only to teach a thin row has no random draw but its teaching sets are labelled
/// against the same sheet.
///
/// # Errors
///
/// Fails if the reference root cannot be listed.
pub fn labelled_games(reference: &Path) -> Result<Vec<u32>> {
    let mut found: Vec<u32> = std::fs::read_dir(reference)?
        .filter_map(std::result::Result::ok)
        .filter(|entry| {
            let game = entry.path();
            game.join("labels.json").is_file()
                || TEACHING_SETS
                    .iter()
                    .any(|set| game.join(set).join("labels.json").is_file())
        })
        .filter_map(|entry| entry.file_name().to_str()?.parse::<u32>().ok())
        .collect();
    found.sort_unstable();
    Ok(found)
}

#[derive(Debug)]
pub struct RevisitSet {
    pub app_id: u32,
    /// Empty for the random draw, otherwise the teaching set's name.
    pub set: String,
    pub report: DrawReport,
}

#[derive(Debug, Default)]
pub struct RevisitDraw {
    pub sets: Vec<RevisitSet>,
    pub cleared: usize,
    /// Named claims that no labelled set holds.
    pub unplaced: usize,
}

/// Every set of a game is asked, not only its random draw, since teaching sets are labelled against
/// the same sheet.
///
/// Where a question covers every game, the draw owns every set's handout and removes stale ones,
/// which look like work to hand out.
///
/// # Errors
///
/// Refuses a question with no words, subjects or flags, which asks the whole reference set again
/// and is never what a revision needs. Fails if a set cannot be read or its handout written, or
/// a game asked about keeps no review text.
pub fn draw_revisits(
    reference: &Path,
    questions: &[Question],
    reviews_per_batch: usize,
) -> Result<RevisitDraw> {
    if questions.is_empty() || !questions.iter().all(Question::names_claims) {
        return Err(crate::Error::Refused(
            "every question needs words, subjects or a flag: one with none of them asks the \
             whole reference set again"
                .to_owned(),
        ));
    }
    let sets_of = |app_id: u32| {
        let game = reference.join(app_id.to_string());
        std::iter::once((String::new(), game.clone())).chain(
            TEACHING_SETS
                .iter()
                .map(move |set| ((*set).to_owned(), game.join(set))),
        )
    };

    let mut draw = RevisitDraw::default();
    let mut drew_for = Vec::new();
    let named: std::collections::BTreeSet<&ClaimKey> = questions
        .iter()
        .flat_map(|question| &question.claims)
        .collect();
    let mut held = std::collections::HashSet::new();
    for app_id in labelled_games(reference)? {
        let asking: Vec<Question> = questions
            .iter()
            .filter(|question| question.apps.is_empty() || question.apps.contains(&app_id))
            .cloned()
            .collect();
        if asking.is_empty() {
            continue;
        }
        let mut reviews = std::collections::HashSet::new();
        for (_, dir) in sets_of(app_id) {
            if let Ok(bytes) = std::fs::read(dir.join("labels.json")) {
                let labels: Vec<ClaimLabel> = serde_json::from_slice(&bytes)?;
                held.extend(labels.iter().map(ClaimKey::of));
                reviews.extend(labels.into_iter().map(|label| label.review_id));
            }
        }
        let cut = spans_cut_in(&reference.join(app_id.to_string()), &reviews)?;
        for (set, dir) in sets_of(app_id) {
            if !dir.join("labels.json").is_file() {
                continue;
            }
            let drawn = draw_revisit(&dir, &asking, &cut)?;
            if drawn.is_empty() {
                continue;
            }
            let report = write_set(&dir.join("revisit"), &drawn, reviews_per_batch)?;
            drew_for.push(dir.join("revisit"));
            draw.sets.push(RevisitSet {
                app_id,
                set,
                report,
            });
        }
    }

    draw.unplaced = named.iter().filter(|key| !held.contains(**key)).count();

    if questions.iter().any(|question| question.apps.is_empty()) {
        for app_id in labelled_games(reference)? {
            for (_, dir) in sets_of(app_id) {
                let stale = dir.join("revisit");
                if stale.is_dir() && !drew_for.contains(&stale) {
                    std::fs::remove_dir_all(&stale)?;
                    draw.cleared += 1;
                }
            }
        }
    }
    Ok(draw)
}

/// Sets beside a game's random draw that add claims to train on. No prevalence figure counts
/// a row from any of them.
pub const TEACHING_SETS: &[&str] = &["declined", "keyword", "retrieved", "multilingual"];

/// Directories holding another labeller's answers to claims a set already has, newest first:
/// the first one holding a claim answers it. Both are blind readings of the same batches.
pub const SECOND_LABELS: &[&str] = &["second", "opus"];

/// A teaching draw of the claims the reader abstains on, marked `subset: "declined"`.
///
/// The mark keeps it out of prevalence figures and the validation and held-out games.
/// Drawn uniformly, not by least confidence, whose bottom is mostly empty text that teaches
/// `offtopic`.
///
/// # Errors
///
/// Fails if there is no capture, no reading, or the reading was cut by another splitter.
pub fn draw_declined(
    out_dir: &Path,
    app_id: u32,
    dir: &Path,
    wanted: usize,
    seed: u64,
) -> Result<Vec<DrawnReview>> {
    let snapshot = crate::embed::latest_snapshot(out_dir, app_id)?;
    let reading: crate::read::ReadReport = serde_json::from_slice(
        &std::fs::read(snapshot.join("reading.json")).map_err(|error| {
            crate::Error::unless_missing(error, || crate::Error::NoClassifications {
                path: snapshot.join("reading.json"),
            })
        })?,
    )?;

    let already = already_drawn(dir);

    let mut chosen: crate::bounded::Smallest<[u8; 32], (String, crate::claims::Span)> =
        crate::bounded::Smallest::new(wanted);
    crate::read::for_each_reading(
        &snapshot.join("readings.parquet"),
        |id, at, subject, _, _| {
            if subject.is_some() || already.contains(id) {
                return;
            }
            let key =
                crate::bounded::rank(seed, "declined", &format!("{id}\u{0}{}\u{0}{}", at.0, at.1));
            chosen.offer(key, (id.to_owned(), at));
        },
    )?;

    let mut picks: Picks = std::collections::HashMap::new();
    for (id, at) in chosen.take() {
        picks.entry(id).or_default().push(at);
    }

    handouts(&snapshot, app_id, reading.depth, &picks, "declined", dir)
}

/// The text travels with the spans because a label's span is met only against its words.
#[derive(Debug, Clone, Default)]
pub struct Cut {
    pub text: String,
    pub spans: std::collections::HashSet<crate::claims::Span>,
}

impl Cut {
    fn of(text: &str) -> Self {
        Self {
            text: text.to_owned(),
            spans: crate::claims::claims_of(text)
                .into_iter()
                .filter_map(|(at, _)| {
                    Some((u32::try_from(at.start).ok()?, u32::try_from(at.end).ok()?))
                })
                .collect(),
        }
    }
}

pub type CutSpans = std::collections::HashMap<String, Cut>;

/// The text of every review drawn from a game, one JSON object a line in review id order, because
/// an edit moves every offset a label names.
///
/// A review drawn before its text was kept is rebuilt from its samples ([`crate::drawn_text`]).
pub const REVIEWS: &str = "reviews.jsonl";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeptReview {
    pub review_id: String,
    pub language: String,
    pub text: String,
}

/// The nearest directory named by the game's id: the set itself for a random draw, else its
/// parent or grandparent.
pub(crate) fn game_of(dir: &Path, app_id: u32) -> std::path::PathBuf {
    let name = app_id.to_string();
    dir.ancestors()
        .find(|at| at.file_name().is_some_and(|own| own == name.as_str()))
        .unwrap_or(dir)
        .to_path_buf()
}

/// # Errors
///
/// Fails if the game keeps no review text, or the file cannot be read.
pub fn kept_reviews(game: &Path) -> Result<std::collections::HashMap<String, KeptReview>> {
    let path = game.join(REVIEWS);
    let raw = std::fs::read_to_string(&path).map_err(|error| {
        crate::Error::unless_missing(error, || crate::Error::NoKeptText { path: path.clone() })
    })?;
    raw.lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            let review: KeptReview = serde_json::from_str(line)?;
            Ok((review.review_id.clone(), review))
        })
        .collect()
}

/// No review where the game keeps no text yet.
fn kept_if_any(game: &Path) -> Result<std::collections::HashMap<String, KeptReview>> {
    match kept_reviews(game) {
        Err(crate::Error::NoKeptText { .. }) => Ok(std::collections::HashMap::new()),
        other => other,
    }
}

/// The kept copy where it holds the drawn copy's words under censor marks, so a sample's bytes
/// count in the kept text.
fn text_to_cut<'a>(
    kept: &'a std::collections::HashMap<String, KeptReview>,
    id: &str,
    drawn: &'a str,
) -> &'a str {
    kept.get(id)
        .map(|review| review.text.as_str())
        .filter(|was| crate::claims::same_words(was, drawn))
        .unwrap_or(drawn)
}

/// A review already kept stays as kept: its labels count bytes in that copy.
///
/// # Errors
///
/// Refuses a review whose kept copy reads differently. Fails if the file cannot be read or
/// written.
pub fn keep_reviews(game: &Path, reviews: impl IntoIterator<Item = KeptReview>) -> Result<usize> {
    let mut kept = kept_if_any(game)?;
    let mut new = 0;
    for review in reviews {
        match kept.get(&review.review_id) {
            Some(was) if was.text == review.text => {}
            Some(_) => {
                return Err(crate::Error::EditedSinceDrawn {
                    path: game.join(REVIEWS),
                    review_id: review.review_id,
                });
            }
            None => {
                kept.insert(review.review_id.clone(), review);
                new += 1;
            }
        }
    }
    if new == 0 {
        return Ok(0);
    }
    let mut ordered: Vec<&KeptReview> = kept.values().collect();
    ordered.sort_by(|left, right| left.review_id.cmp(&right.review_id));
    let mut body = Vec::new();
    for review in ordered {
        serde_json::to_writer(&mut body, review)?;
        body.push(b'\n');
    }
    std::fs::create_dir_all(game)?;
    crate::whole_file::write(&game.join(REVIEWS), &body)?;
    Ok(new)
}

/// A review with no kept text is left out, so every label on it reads as one this build cuts
/// no claim at.
///
/// # Errors
///
/// Fails if the game keeps no review text, or it cannot be read.
pub fn spans_cut_in<S: std::hash::BuildHasher>(
    game: &Path,
    ids: &std::collections::HashSet<String, S>,
) -> Result<CutSpans> {
    let kept = kept_reviews(game)?;
    Ok(ids
        .iter()
        .filter_map(|id| kept.get(id))
        .map(|review| (review.review_id.clone(), Cut::of(&review.text)))
        .collect())
}

pub(crate) type Picks = std::collections::HashMap<String, Vec<crate::claims::Span>>;

pub(crate) type Found = Vec<(String, crate::claims::Span)>;

/// For joining a reference label to a reading of the same capture, through [`claim_in_capture`].
///
/// Only the named reviews are split, since splitting a game of millions of claims for a few hundred
/// labels is not cheap.
///
/// # Errors
///
/// Fails if the capture cannot be read.
pub fn spans_cut_now<S: std::hash::BuildHasher>(
    out_dir: &Path,
    app_id: u32,
    ids: &std::collections::HashSet<String, S>,
) -> Result<CutSpans> {
    let snapshot = crate::embed::latest_snapshot(out_dir, app_id)?;
    let mut cut = CutSpans::new();
    crate::capture::for_each_body(&snapshot, |id, _, text| {
        if ids.contains(id) {
            cut.insert(id.to_owned(), Cut::of(text));
        }
        Ok(())
    })?;
    Ok(cut)
}

/// The words are what a claim is, so the label's span is first brought to them. This is the one
/// answer to whether a label still names a claim, and the measure joins by the same span.
#[must_use]
pub fn cut_at(cut: &CutSpans, label: &ClaimLabel) -> Option<crate::claims::Span> {
    let review = cut.get(label.review_id.as_str())?;
    let words = crate::claims::words_at(&review.text, label.start, label.end)?;
    review.spans.contains(&words).then_some(words)
}

/// False where the review has no kept text.
///
/// Words are compared as a labeller was handed them: markup skipped, a censor mark standing for any
/// one character. A claim drawn at other bytes is read against the label's words without an older
/// cut's end marks, and must hold exactly those.
#[must_use]
pub fn reads_at(
    cut: &CutSpans,
    label: &ClaimLabel,
    handed: &str,
    drawn_at: crate::claims::Span,
) -> bool {
    cut.get(label.review_id.as_str()).is_some_and(|review| {
        if drawn_at == (label.start, label.end) {
            return crate::claims::holds_words(&review.text, label.start, label.end, handed);
        }
        crate::claims::words_at(&review.text, label.start, label.end).is_some_and(|(start, end)| {
            crate::claims::holds_only_words(&review.text, start, end, handed)
        })
    })
}

/// The claim this build cuts the label at, or the stored bytes where it cuts none, so spans
/// with a different tag or bullet before the same words still meet.
#[must_use]
pub fn claim_span(cut: &CutSpans, label: &ClaimLabel) -> crate::claims::Span {
    cut_at(cut, label).unwrap_or((label.start, label.end))
}

/// Where the game keeps no text, or keeps the capture's byte for byte, the label is read by
/// [`cut_at`] on the capture.
///
/// Otherwise it belongs to the claim whose words are the kept words at its span. No such claim, or
/// two, gives nothing: a pick between two would score one under a label for the other.
#[must_use]
pub fn claim_in_capture(
    kept: &CutSpans,
    capture: &CutSpans,
    label: &ClaimLabel,
) -> Option<crate::claims::Span> {
    let now = capture.get(label.review_id.as_str())?;
    let Some(was) = kept
        .get(label.review_id.as_str())
        .filter(|was| was.text != now.text)
    else {
        return cut_at(capture, label);
    };
    let (start, end) = crate::claims::words_at(&was.text, label.start, label.end)?;
    let words = was.text.get(start as usize..end as usize)?;
    let mut holding = now.spans.iter().filter(|&&(from, to)| {
        now.text
            .get(from as usize..to as usize)
            .is_some_and(|claim| crate::claims::same_words(words, claim))
    });
    let found = *holding.next()?;
    holding.next().is_none().then_some(found)
}

/// Finds claims by [`crate::rare_subjects::KEYWORDS`], since the reader is worthless on the rarest.
///
/// A claim goes to the first subject it matches, and the quota is filled round-robin. Every review
/// carries `subset: "keyword"`, kept out of prevalence figures.
///
/// The words are in the capture, so a game nobody has read is drawn too, cut as a reading cuts
/// one unless told otherwise.
///
/// # Errors
///
/// Fails if there is no capture, or its reading cannot be read.
pub fn draw_by_keyword(
    out_dir: &Path,
    app_id: u32,
    dir: &Path,
    wanted: usize,
    seed: u64,
    only: &[String],
) -> Result<KeywordDraw> {
    let snapshot = crate::embed::latest_snapshot(out_dir, app_id)?;
    let depth = match std::fs::read(snapshot.join("reading.json")) {
        Ok(reading) => serde_json::from_slice::<crate::read::ReadReport>(&reading)?.depth,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => crate::read::Depth::default(),
        Err(error) => return Err(error.into()),
    };

    let already = already_drawn(dir);

    let mut by_subject: Vec<crate::bounded::Smallest<[u8; 32], (String, crate::claims::Span)>> =
        crate::rare_subjects::KEYWORDS
            .iter()
            .map(|_| crate::bounded::Smallest::new(wanted))
            .collect();
    crate::capture::for_each_body(&snapshot, |id, _, text| {
        if already.contains(id) {
            return Ok(());
        }
        for ((index, claim), span) in depth
            .claims_of(text)
            .into_iter()
            .enumerate()
            .zip(depth.spans_of(text))
        {
            let Some(subject) = crate::rare_subjects::keyword_subject_among(&claim, only) else {
                continue;
            };
            let at = crate::rare_subjects::KEYWORDS
                .iter()
                .position(|keywords| keywords.subject == subject)
                .unwrap_or(0);
            let index = u16::try_from(index).unwrap_or(u16::MAX);
            let key = crate::bounded::rank(seed, "keyword", &format!("{id}\u{0}{index}"));
            by_subject[at].offer(
                key,
                (
                    id.to_owned(),
                    (
                        u32::try_from(span.start).unwrap_or(u32::MAX),
                        u32::try_from(span.end).unwrap_or(u32::MAX),
                    ),
                ),
            );
        }
        Ok(())
    })?;

    let found: Vec<Found> = by_subject
        .into_iter()
        .map(crate::bounded::Smallest::take)
        .collect();
    let (picks, taken) = round_robin(&found, wanted);
    Ok(KeywordDraw {
        drawn: handouts(&snapshot, app_id, depth, &picks, "keyword", dir)?,
        by_subject: crate::rare_subjects::KEYWORDS
            .iter()
            .zip(taken)
            .map(|(keywords, count)| (keywords.subject, count))
            .collect(),
    })
}

/// The counts tell a working keyword list from one that matches nothing, which is wrong or aimed
/// at a subject the corpus does not discuss.
#[derive(Debug)]
pub struct KeywordDraw {
    pub drawn: Vec<DrawnReview>,
    pub by_subject: Vec<(&'static str, usize)>,
}

/// Every teaching set counts, not only the random draw, so no review is labelled or trained on
/// twice, possibly under two answers.
pub(crate) fn already_drawn(dir: &Path) -> std::collections::HashSet<String> {
    std::iter::once(dir.to_path_buf())
        .chain(TEACHING_SETS.iter().map(|name| dir.join(name)))
        .filter_map(|set| std::fs::read(set.join("sample.json")).ok())
        .filter_map(|bytes| serde_json::from_slice::<Vec<DrawnReview>>(&bytes).ok())
        .flatten()
        .map(|review| review.id)
        .collect()
}

/// Round-robin spends what one subject cannot use on those that can, where taking a fixed share
/// from each would leave the draw short whenever a game lacks a subject.
pub(crate) fn round_robin(found: &[Found], wanted: usize) -> (Picks, Vec<usize>) {
    let mut picks: Picks = std::collections::HashMap::new();
    let mut taken = vec![0; found.len()];
    let deepest = found.iter().map(Vec::len).max().unwrap_or(0);
    for round in 0..deepest {
        for (claims, at) in found.iter().zip(0..) {
            if taken.iter().sum::<usize>() >= wanted {
                return (picks, taken);
            }
            let Some((id, index)) = claims.get(round) else {
                continue;
            };
            picks.entry(id.clone()).or_default().push(*index);
            taken[at] += 1;
        }
    }
    (picks, taken)
}

/// None for a range that starts or ends inside a character or past the text.
fn moved_onto(from: &str, onto: &str, at: crate::claims::Span) -> Option<crate::claims::Span> {
    use tokenizers::normalizer::{bytes_to_char, char_to_bytes};
    let chars = bytes_to_char(
        from,
        usize::try_from(at.0).ok()?..usize::try_from(at.1).ok()?,
    )?;
    let moved = char_to_bytes(onto, chars)?;
    Some((
        u32::try_from(moved.start).ok()?,
        u32::try_from(moved.end).ok()?,
    ))
}

/// A pick asks the claim with exactly its bytes, since a template review cuts nested claims.
/// Censor marks can cut the kept copy differently, so otherwise a pick asks the claims inside it,
/// then those sharing a byte with it. Touching only its edge shares none.
fn asked_by(claims: &[DrawnClaim], (start, end): crate::claims::Span) -> Vec<u16> {
    if let Some(same) = claims
        .iter()
        .find(|claim| claim.start == start && claim.end == end)
    {
        return vec![same.index];
    }
    let inside: Vec<u16> = claims
        .iter()
        .filter(|claim| start <= claim.start && claim.end <= end)
        .map(|claim| claim.index)
        .collect();
    if !inside.is_empty() {
        return inside;
    }
    claims
        .iter()
        .filter(|claim| start < claim.end && claim.start < end)
        .map(|claim| claim.index)
        .collect()
}

/// The review goes whole because a claim like "it doesn't" is unanswerable without it, and
/// `asked` stops the labeller being charged for the rest. An index the corpus has outgrown is
/// dropped: an edited review is cut differently and the index would name another sentence.
pub(crate) fn handouts(
    snapshot: &Path,
    app_id: u32,
    depth: crate::read::Depth,
    picks: &Picks,
    subset: &str,
    game: &Path,
) -> Result<Vec<DrawnReview>> {
    let kept = kept_if_any(game)?;
    let mut drawn = Vec::new();
    crate::capture::for_each_body(snapshot, |id, language, captured| {
        let Some(picked) = picks.get(id) else {
            return Ok(());
        };
        let text = text_to_cut(&kept, id, captured);
        // A pick naming no claim of the capture's copy as cut now (the review was edited, or the
        // row is stale) is dropped. The rest are moved onto the copy that is cut.
        let cut: Vec<crate::claims::Span> = depth
            .spans_of(captured)
            .into_iter()
            .map(|span| {
                (
                    u32::try_from(span.start).unwrap_or(u32::MAX),
                    u32::try_from(span.end).unwrap_or(u32::MAX),
                )
            })
            .collect();
        let wanted: Vec<crate::claims::Span> = picked
            .iter()
            .filter(|at| cut.contains(at))
            .filter_map(|&at| moved_onto(captured, text, at))
            .collect();
        let spans = depth.spans_of(text);
        let claims: Vec<DrawnClaim> = depth
            .claims_of(text)
            .into_iter()
            .enumerate()
            .zip(spans)
            .map(|((index, claim), span)| DrawnClaim {
                index: u16::try_from(index).unwrap_or(u16::MAX),
                start: u32::try_from(span.start).unwrap_or(u32::MAX),
                end: u32::try_from(span.end).unwrap_or(u32::MAX),
                text: claim.into_owned(),
            })
            .collect();
        // A pick names bytes rather than a place in the numbering, so the two are matched here.
        let mut asked: Vec<u16> = wanted
            .iter()
            .flat_map(|&pick| asked_by(&claims, pick))
            .collect();
        asked.sort_unstable();
        asked.dedup();
        if asked.is_empty() {
            return Ok(());
        }
        drawn.push(DrawnReview {
            id: id.to_owned(),
            app_id,
            language: language.to_owned(),
            subset: subset.to_owned(),
            claims,
            asked: Some(asked),
            text: text.to_owned(),
        });
        Ok(())
    })?;

    drawn.sort_by(|left, right| left.id.cmp(&right.id));
    Ok(drawn)
}

/// The returned labels carry the current taxonomy while the rest of the set keeps the one it was
/// labelled under, so the set does not quietly relabel itself.
///
/// # Errors
///
/// Fails if the set or the returned files cannot be read or written.
pub fn ingest_revisit(dir: &Path, from: &Path, by: &str) -> Result<ClaimIngest> {
    let mut labels: Vec<ClaimLabel> =
        serde_json::from_slice(&std::fs::read(dir.join("labels.json")).map_err(|error| {
            crate::Error::unless_missing(error, || crate::Error::NoReferenceSet {
                path: dir.join("labels.json"),
            })
        })?)?;
    let mut held: std::collections::HashMap<(String, u16), &mut ClaimLabel> = labels
        .iter_mut()
        .map(|label| ((label.review_id.clone(), label.index), label))
        .collect();

    let mut files: Vec<std::path::PathBuf> = std::fs::read_dir(from)?
        .filter_map(std::result::Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|kind| kind == "json"))
        .collect();
    files.sort();

    let mut report = ClaimIngest::default();
    let mut changed = 0;
    for file in files {
        let returned: Vec<ReturnedClaimLabel> = serde_json::from_slice(&std::fs::read(&file)?)?;
        for answer in returned {
            let Some(label) = held.get_mut(&(answer.review_id.clone(), answer.index)) else {
                report
                    .unknown
                    .push(format!("{}#{}", answer.review_id, answer.index));
                continue;
            };
            if !answer.is_on_the_sheet() {
                report.rejected.push(answer.rejected());
                continue;
            }
            changed += u32::from(label.subject != answer.subject);
            label.subject = answer.subject;
            label.polarity = answer.polarity;
            label.ironic = answer.ironic;
            label.confidence = answer.confidence;
            label.ambiguous = answer.ambiguous;
            label.split_wrong = answer.split_wrong;
            label.also = answer.also;
            crate::taxonomy::sheet().clone_into(&mut label.taxonomy);
            // A revisited label is a new answer, not a correction of the first labeller's, so it
            // carries the second labeller's name.
            by.clone_into(&mut label.produced_by);
            report.accepted += 1;
        }
    }

    crate::whole_file::write(
        &dir.join("labels.json"),
        &serde_json::to_vec_pretty(&labels)?,
    )?;
    report.moved = changed;
    Ok(report)
}

#[must_use]
pub fn reference_root() -> std::path::PathBuf {
    std::path::PathBuf::from("reference").join("claims")
}

#[must_use]
pub fn default_reference_dir(app_id: u32) -> std::path::PathBuf {
    reference_root().join(app_id.to_string())
}

/// # Errors
///
/// Fails if the sample or the returned files cannot be read.
pub fn ingest(dir: &Path, from: &Path, sheet: &Sheet) -> Result<(Vec<ClaimLabel>, ClaimIngest)> {
    let drawn: Vec<DrawnReview> =
        serde_json::from_slice(&std::fs::read(dir.join("sample.json")).map_err(|error| {
            crate::Error::unless_missing(error, || crate::Error::NoReferenceSet {
                path: dir.join("sample.json"),
            })
        })?)?;

    // Only claims the draw asks about: a label on a context claim answers a question nobody put.
    let mut wanted: std::collections::HashMap<(String, u16), (&DrawnReview, &DrawnClaim)> =
        std::collections::HashMap::new();
    for review in &drawn {
        for claim in review
            .claims
            .iter()
            .filter(|claim| review.asks(claim.index))
        {
            wanted.insert((review.id.clone(), claim.index), (review, claim));
        }
    }

    let mut files: Vec<std::path::PathBuf> = std::fs::read_dir(from)?
        .filter_map(std::result::Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|kind| kind == "json"))
        .collect();
    files.sort();

    let mut report = ClaimIngest::default();
    let mut labels: Vec<ClaimLabel> = Vec::new();
    let mut seen: std::collections::HashSet<(String, u16)> = std::collections::HashSet::new();

    for file in files {
        let returned: Vec<ReturnedClaimLabel> = serde_json::from_slice(&std::fs::read(&file)?)?;
        for label in returned {
            let key = (label.review_id.clone(), label.index);
            let Some((review, claim)) = wanted.get(&key) else {
                report
                    .unknown
                    .push(format!("{}#{}", label.review_id, label.index));
                continue;
            };
            if !label.is_on_the_sheet() {
                report.rejected.push(label.rejected());
                continue;
            }
            if !seen.insert(key) {
                continue;
            }
            labels.push(ClaimLabel {
                review_id: label.review_id,
                index: label.index,
                app_id: review.app_id,
                language: review.language.clone(),
                subset: review.subset.clone(),
                start: claim.start,
                end: claim.end,
                taxonomy: sheet.taxonomy.clone(),
                produced_by: sheet.produced_by.clone(),
                subject: label.subject,
                polarity: label.polarity,
                ironic: label.ironic,
                confidence: label.confidence,
                ambiguous: label.ambiguous,
                split_wrong: label.split_wrong,
                also: label.also,
            });
        }
    }

    report.accepted = labels.len();

    // The claims these files do not answer keep their label, sheet and labeller, since a label
    // written under an earlier wording is a fact about that wording.
    if let Ok(bytes) = std::fs::read(dir.join("labels.json")) {
        let earlier: Vec<ClaimLabel> = serde_json::from_slice(&bytes)?;
        for label in earlier {
            let key = (label.review_id.clone(), label.index);
            if wanted.contains_key(&key) && seen.insert(key) {
                labels.push(label);
                report.kept += 1;
            }
        }
    }

    #[expect(
        clippy::iter_over_hash_type,
        reason = "the missing list is sorted right after"
    )]
    for (id, index) in wanted.keys() {
        if !seen.contains(&(id.clone(), *index)) {
            report.missing.push(format!("{id}#{index}"));
        }
    }
    report.missing.sort();
    labels.sort_by(|left, right| {
        (left.review_id.as_str(), left.index).cmp(&(right.review_id.as_str(), right.index))
    });

    // A merge that placed nothing is aimed at the wrong set (the default `--to` is the set itself),
    // and writing it replaces the set's labelling with the empty intersection, which is
    // unrecoverable.
    if labels.is_empty() && !report.unknown.is_empty() {
        return Err(crate::Error::Refused(format!(
            "none of the {} labels name a claim {} drew, so this is another set's work: \
             nothing was written. Name the set they belong to with --to.",
            thousands(report.unknown.len() as u64),
            dir.display()
        )));
    }

    crate::whole_file::write(
        &dir.join("labels.json"),
        &serde_json::to_vec_pretty(&labels)?,
    )?;
    Ok((labels, report))
}

/// The text is joined from the drawn sample rather than re-sliced from the capture, so a reader
/// sees what the labeller read. Holds review text, so it never leaves the machine.
#[derive(Debug, Clone)]
pub struct LabelledClaim {
    pub label: ClaimLabel,
    /// The second labeller's answer to the same claim. Carried beside the first so a trainer sees
    /// where the sheet did not settle it.
    pub again: Option<ClaimLabel>,
    pub text: String,
    /// The review as the labeller was shown it, and where the claim starts in it: a model given
    /// the claim alone is asked what nobody could answer.
    pub review: String,
    pub review_offset: usize,
    pub drawn_at: crate::claims::Span,
}

/// [`SECOND_LABELS`] in order, first one wins: a claim read by both is answered by the newer
/// sheet's reading.
fn read_again(
    set: &Path,
    cut: &CutSpans,
) -> Result<std::collections::HashMap<(String, crate::claims::Span), ClaimLabel>> {
    let mut again = std::collections::HashMap::new();
    for reading in SECOND_LABELS {
        let Ok(bytes) = std::fs::read(set.join(reading).join("labels.json")) else {
            continue;
        };
        for label in serde_json::from_slice::<Vec<ClaimLabel>>(&bytes)? {
            let span = claim_span(cut, &label);
            again
                .entry((label.review_id.clone(), span))
                .or_insert(label);
        }
    }
    Ok(again)
}

/// Named sets rather than every subdirectory: `second/` holds second answers to claims the set
/// already has, which would give the same claim twice.
///
/// # Errors
///
/// Fails if a reference set cannot be read.
pub fn labelled_claims(reference_root: &Path) -> Result<Vec<LabelledClaim>> {
    Ok(labelled_claims_cut(reference_root)?.0)
}

/// Each game's reviews are cut once however many sets it holds.
fn labelled_claims_cut(
    reference_root: &Path,
) -> Result<(Vec<LabelledClaim>, std::collections::HashMap<u32, CutSpans>)> {
    let mut sets: Vec<std::path::PathBuf> = std::fs::read_dir(reference_root)
        .into_iter()
        .flatten()
        .filter_map(std::result::Result::ok)
        .map(|entry| entry.path())
        .flat_map(|game| {
            let teaching: Vec<std::path::PathBuf> =
                TEACHING_SETS.iter().map(|name| game.join(name)).collect();
            std::iter::once(game).chain(teaching)
        })
        .filter(|path| path.join("labels.json").exists() && path.join("sample.json").exists())
        .collect();
    sets.sort();

    let mut read = Vec::with_capacity(sets.len());
    let mut wanted: std::collections::BTreeMap<
        u32,
        (std::path::PathBuf, std::collections::HashSet<String>),
    > = std::collections::BTreeMap::new();
    for set in sets {
        let labels: Vec<ClaimLabel> =
            serde_json::from_slice(&std::fs::read(set.join("labels.json"))?)?;
        let mut drawn: Vec<DrawnReview> =
            serde_json::from_slice(&std::fs::read(set.join("sample.json"))?)?;
        if let Some(app_id) = drawn.first().map(|first| first.app_id) {
            // A sample drawn from the censored copy holds marks the kept text no longer has.
            let kept = kept_if_any(&game_of(&set, app_id))?;
            crate::drawn_text::plain_claim_texts(&mut drawn, &kept);
            let (_, ids) = wanted
                .entry(app_id)
                .or_insert_with(|| (game_of(&set, app_id), std::collections::HashSet::new()));
            ids.extend(labels.iter().map(|label| label.review_id.clone()));
        }
        read.push((set, labels, drawn));
    }
    // A game kept without its reviews' text is joined at the stored bytes.
    let mut cuts: std::collections::HashMap<u32, CutSpans> = std::collections::HashMap::new();
    for (app_id, (game, ids)) in wanted {
        match spans_cut_in(&game, &ids) {
            Ok(cut) => {
                cuts.insert(app_id, cut);
            }
            Err(crate::Error::NoKeptText { .. }) => {}
            Err(other) => return Err(other),
        }
    }

    let mut found = Vec::new();
    let none = CutSpans::new();
    for (set, labels, drawn) in read {
        let cut = drawn
            .first()
            .and_then(|first| cuts.get(&first.app_id))
            .unwrap_or(&none);
        let mut again = read_again(&set, cut)?;

        // The claim and where it starts in its review. Searching for the text would find the first
        // copy of a repeated sentence and centre the window on the wrong half.
        let mut text: std::collections::HashMap<(&str, u16), (&DrawnClaim, usize)> =
            std::collections::HashMap::new();
        let mut around: std::collections::HashMap<&str, String> = std::collections::HashMap::new();
        for review in &drawn {
            let mut at = 0;
            for claim in &review.claims {
                text.insert((review.id.as_str(), claim.index), (claim, at));
                at += claim.text.len() + 1;
            }
            around.insert(review.id.as_str(), rejoined(review));
        }

        for label in labels {
            let Some(&(claim, at)) = text.get(&(label.review_id.as_str(), label.index)) else {
                continue;
            };
            let second = again.remove(&(label.review_id.clone(), claim_span(cut, &label)));
            found.push(LabelledClaim {
                text: claim.text.clone(),
                drawn_at: (claim.start, claim.end),
                review: around
                    .get(label.review_id.as_str())
                    .cloned()
                    .unwrap_or_default(),
                review_offset: at,
                again: second,
                label,
            });
        }
    }
    Ok((found, cuts))
}

#[derive(Debug, Clone, Default)]
pub struct ExportReport {
    pub written: usize,
    pub no_claim: usize,
    pub measured_on: usize,
    pub measured_on_games: std::collections::BTreeSet<u32>,
    pub recut: usize,
    /// Rows whose words the kept text does not hold at the label's bytes: a review edited after its
    /// draw, or a set drawn again under another cut. A censor mark stands for any one character.
    pub other_words: usize,
    /// Rows whose exported text still holds censor marks the kept review does not: the sample
    /// could not be read against the kept text.
    pub still_marked: usize,
    pub twice: usize,
}

/// A teaching draw skips reviews the game's sets already hold, but earlier draws did not, so a
/// claim can sit in two sets under different subjects. Exported as two rows it would teach both
/// answers in one pass. Two labels are one claim where they name the same bytes this build cuts
/// at ([`claim_span`]), not the same index.
///
/// The random draw's row is kept, since every figure is measured on it. The teaching label
/// becomes the second answer where the kept row has none.
fn read_once(
    found: Vec<LabelledClaim>,
    report: &mut ExportReport,
    cuts: &std::collections::HashMap<u32, CutSpans>,
) -> Vec<LabelledClaim> {
    let teaching = |one: &LabelledClaim| TEACHING_SETS.contains(&one.label.subset.as_str());
    let mut place: std::collections::HashMap<(u32, String, crate::claims::Span), usize> =
        std::collections::HashMap::new();
    let mut kept: Vec<LabelledClaim> = Vec::with_capacity(found.len());

    for mut claim in found {
        let span = cuts.get(&claim.label.app_id).map_or_else(
            || claim.label.bytes_named().1,
            |cut| claim_span(cut, &claim.label),
        );
        let key = (claim.label.app_id, claim.label.review_id.clone(), span);
        let Some(&at) = place.get(&key) else {
            place.insert(key, kept.len());
            kept.push(claim);
            continue;
        };
        report.twice += 1;
        if teaching(&kept[at]) && !teaching(&claim) {
            std::mem::swap(&mut kept[at], &mut claim);
        }
        // Where the kept row already has a second answer, this third is dropped: the column holds
        // one.
        if kept[at].again.is_none() {
            kept[at].again = Some(claim.label);
        }
    }
    kept
}

/// The file holds review text and never leaves the machine: the published label set carries ids and
/// offsets only.
///
/// Each review is cut again from its kept text ([`REVIEWS`]), because the sets were cut by several
/// splitters, and a row whose span this build cuts no claim at is not a label of any claim the
/// reader will be handed. A row is written only where the kept text reads the labeller's words at
/// the label's bytes.
///
/// # Errors
///
/// Fails if a reference set cannot be read, a labelled game keeps no review text, or the
/// destination cannot be written.
pub fn export_training(reference_root: &Path, to: &Path) -> Result<ExportReport> {
    use std::io::Write as _;

    let mut report = ExportReport::default();
    let (found, mut cuts) = labelled_claims_cut(reference_root)?;
    let mut wanted: std::collections::BTreeMap<u32, std::collections::HashSet<String>> =
        std::collections::BTreeMap::new();
    for claim in &found {
        if !cuts.contains_key(&claim.label.app_id) {
            wanted
                .entry(claim.label.app_id)
                .or_default()
                .insert(claim.label.review_id.clone());
        }
    }
    // A labelled game that keeps no review text fails here, naming the game.
    for (app_id, ids) in wanted {
        let cut = spans_cut_in(&reference_root.join(app_id.to_string()), &ids)?;
        cuts.insert(app_id, cut);
    }
    let found = read_once(found, &mut report, &cuts);

    if let Some(parent) = to.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut out = std::io::BufWriter::new(std::fs::File::create(to)?);
    let mut facts: std::collections::HashMap<u32, Option<bool>> = std::collections::HashMap::new();

    for claim in found {
        // Most of the set predates the rules that recognise these. A row whose text carries no
        // proposition has a label that could not be right.
        if crate::claims::is_not_a_claim(&claim.text) {
            report.no_claim += 1;
            continue;
        }
        let label = &claim.label;
        // A teaching set is drawn for being hard or holding a word, so on a validation or held-out
        // game it would make the coverage figure meaningless. Draw commands refuse such a game, but
        // older sets are still on disk.
        if TEACHING_SETS.contains(&label.subset.as_str())
            && crate::measure::role(label.app_id, crate::measure::SPLIT_SEED)
                != crate::measure::Role::Train
        {
            report.measured_on += 1;
            report.measured_on_games.insert(label.app_id);
            continue;
        }
        if cuts
            .get(&label.app_id)
            .is_none_or(|cut| cut_at(cut, label).is_none())
        {
            report.recut += 1;
            continue;
        }
        if !cuts
            .get(&label.app_id)
            .is_some_and(|cut| reads_at(cut, label, &claim.text, claim.drawn_at))
        {
            report.other_words += 1;
            continue;
        }
        let censored = |text: &str| text.contains('\u{2665}');
        if (censored(&claim.text) || censored(&claim.review))
            && cuts
                .get(&label.app_id)
                .and_then(|cut| cut.get(label.review_id.as_str()))
                .is_some_and(|kept| !censored(&kept.text))
        {
            report.still_marked += 1;
            continue;
        }
        let headset_only = *facts.entry(label.app_id).or_insert_with(|| {
            crate::facts::Facts::load(&reference_root.join(label.app_id.to_string()))
                .map(|facts| facts.headset_only)
        });
        let row = serde_json::json!({
            "text": claim.text,
            "review": claim.review,
            "review_offset": claim.review_offset,
            "headset_only": headset_only,
            "subject": label.subject,
            "polarity": label.polarity,
            "confidence": label.confidence,
            "ambiguous": label.ambiguous,
            "ironic": label.ironic,
            "split_wrong": label.split_wrong,
            "also": label.also,
            "produced_by": label.produced_by,
            "language": label.language,
            "app_id": label.app_id,
            "review_id": label.review_id,
            "claim_index": label.index,
            "subset": label.subset,
            "second_subject": claim.again.as_ref().map(|again| &again.subject),
            "second_polarity": claim.again.as_ref().map(|again| &again.polarity),
            "second_confidence": claim.again.as_ref().map(|again| &again.confidence),
            "second_by": claim.again.as_ref().map(|again| &again.produced_by),
        });
        writeln!(out, "{row}")?;
        report.written += 1;
    }
    out.flush()?;
    Ok(report)
}

#[derive(Debug, Clone, Copy, Default)]
pub struct PoolReport {
    pub reviews: usize,
    pub claims: usize,
    pub labelled: usize,
}

/// Walks every `sample.json` under the game's directory, not only the named sets, so a second
/// reading and a revisit count: the pool is for reviews nobody has read.
fn reviews_in_sets(game: &Path) -> Result<std::collections::HashSet<String>> {
    let mut ids = std::collections::HashSet::new();
    let mut dirs = vec![game.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.filter_map(std::result::Result::ok) {
            let path = entry.path();
            if path.is_dir() {
                dirs.push(path);
            } else if path.file_name().is_some_and(|name| name == "sample.json") {
                let drawn: Vec<DrawnReview> = serde_json::from_slice(&std::fs::read(&path)?)?;
                ids.extend(drawn.into_iter().map(|review| review.id));
            }
        }
    }
    Ok(ids)
}

/// What a pool adds is claims nobody has read, for a student to learn a teacher's answers on.
///
/// Rows hold review text, so the file never leaves the machine. The caller keeps the draw to games
/// the model trains on: a held-out game's reviews would carry the teacher's knowledge of it into
/// the student.
///
/// # Errors
///
/// Fails if there is no capture for the app, a reference set cannot be read, or the
/// destination cannot be written.
pub fn export_pool(
    out_dir: &Path,
    app_id: u32,
    game_sets: &Path,
    wanted: usize,
    english_share: f64,
    seed: u64,
    out: &mut impl std::io::Write,
) -> Result<PoolReport> {
    let labelled = reviews_in_sets(game_sets)?;
    let headset_only =
        crate::facts::of_game(out_dir, game_sets, app_id).map(|facts| facts.headset_only);
    // A pool is never censored: its text is the capture's, not a kept copy under marks.
    let drawn = draw_cut_from(
        out_dir,
        app_id,
        wanted,
        english_share,
        seed,
        "pool",
        game_sets,
        false,
    )?;
    let mut report = PoolReport::default();
    for review in drawn {
        if labelled.contains(&review.id) {
            report.labelled += 1;
            continue;
        }
        let around = rejoined(&review);
        let mut at = 0;
        // Drawn by this build's splitter, which hands out nothing that carries no claim.
        for claim in &review.claims {
            let offset = at;
            at += claim.text.len() + 1;
            let row = serde_json::json!({
                "text": claim.text,
                "review": around,
                "review_offset": offset,
                "headset_only": headset_only,
                "language": review.language,
                "app_id": review.app_id,
                "review_id": review.id,
                "claim_index": claim.index,
                "subset": review.subset,
            });
            writeln!(out, "{row}")?;
            report.claims += 1;
        }
        report.reviews += 1;
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn a_label(
        app_id: u32,
        review_id: &str,
        index: u16,
        subset: &str,
        subject: &str,
    ) -> ClaimLabel {
        ClaimLabel {
            review_id: review_id.to_owned(),
            index,
            app_id,
            language: "english".to_owned(),
            subset: subset.to_owned(),
            start: 0,
            end: 0,
            taxonomy: crate::taxonomy::sheet(),
            produced_by: "a-labeller".to_owned(),
            subject: subject.to_owned(),
            polarity: "praise".to_owned(),
            ironic: false,
            confidence: "high".to_owned(),
            ambiguous: false,
            split_wrong: false,
            also: None,
        }
    }

    fn review(id: &str, claims: &[&str]) -> DrawnReview {
        DrawnReview {
            text: String::new(),
            id: id.to_owned(),
            app_id: 1,
            language: "english".to_owned(),
            subset: "random".to_owned(),
            claims: claims
                .iter()
                .enumerate()
                .map(|(index, text)| DrawnClaim {
                    index: u16::try_from(index).unwrap(),
                    start: 0,
                    end: 0,
                    text: (*text).to_owned(),
                })
                .collect(),
            asked: None,
        }
    }

    #[test]
    fn a_label_with_no_sheet_is_written_without_a_taxonomy_key() {
        let mut label = a_label(1, "1", 0, "random", "gameplay");
        label.taxonomy = String::new();
        let written = serde_json::to_string(&label).unwrap();
        assert!(!written.contains("taxonomy"), "{written}");
        assert_eq!(serde_json::from_str::<ClaimLabel>(&written).unwrap(), label);

        label.taxonomy = "a-sheet".to_owned();
        let written = serde_json::to_string(&label).unwrap();
        assert!(written.contains("\"taxonomy\":\"a-sheet\""), "{written}");
        assert_eq!(serde_json::from_str::<ClaimLabel>(&written).unwrap(), label);
    }

    #[test]
    fn a_claim_only_the_older_reading_answered_still_has_a_second_answer() {
        let dir = std::env::temp_dir().join(format!("steamgauge-again-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let label = |id: &str, subject: &str| ClaimLabel {
            review_id: id.to_owned(),
            index: 0,
            app_id: 1,
            language: "english".to_owned(),
            subset: "random".to_owned(),
            start: 0,
            end: 0,
            taxonomy: crate::taxonomy::sheet(),
            produced_by: "a-labeller".to_owned(),
            subject: subject.to_owned(),
            polarity: "praise".to_owned(),
            ironic: false,
            confidence: "high".to_owned(),
            ambiguous: false,
            split_wrong: false,
            also: None,
        };
        for (reading, labels) in [
            ("second", vec![label("a", "gameplay")]),
            ("opus", vec![label("a", "story"), label("b", "performance")]),
        ] {
            std::fs::create_dir_all(dir.join(reading)).unwrap();
            std::fs::write(
                dir.join(reading).join("labels.json"),
                serde_json::to_vec(&labels).unwrap(),
            )
            .unwrap();
        }

        let again = read_again(&dir, &CutSpans::new()).unwrap();
        // The newer reading answers the claim both hold, and the older one is kept for claims it
        // alone read.
        assert_eq!(again[&("a".to_owned(), (0, 0))].subject, "gameplay");
        assert_eq!(again[&("b".to_owned(), (0, 0))].subject, "performance");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_teaching_set_on_a_game_the_model_is_measured_on_never_reaches_the_export() {
        let role_of = |app_id| crate::measure::role(app_id, crate::measure::SPLIT_SEED);
        let first = |wanted| {
            (1..u32::MAX)
                .find(|&app_id| role_of(app_id) == wanted)
                .unwrap()
        };
        let (trains_on, held_back) = (
            first(crate::measure::Role::Train),
            first(crate::measure::Role::Validation),
        );

        let root = std::env::temp_dir().join(format!("steamgauge-export-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for (app_id, set, subset) in [
            (trains_on, "", "random"),
            (trains_on, "keyword", "keyword"),
            (held_back, "", "random"),
            (held_back, "keyword", "keyword"),
        ] {
            let dir = root.join(app_id.to_string()).join(set);
            std::fs::create_dir_all(&dir).unwrap();
            let id = format!("{app_id}-{subset}");
            let drawn = DrawnReview {
                id: id.clone(),
                app_id,
                subset: subset.to_owned(),
                ..review(&id, &["The combat is superb."])
            };
            std::fs::write(
                dir.join("sample.json"),
                serde_json::to_vec(&[drawn]).unwrap(),
            )
            .unwrap();
            std::fs::write(
                dir.join("labels.json"),
                serde_json::json!([{
                    "review_id": id, "index": 0, "app_id": app_id, "language": "english",
                    "subset": subset, "start": 0, "end": 21, "subject": "gameplay",
                    "polarity": "praise", "ironic": false, "confidence": "high",
                    "ambiguous": false, "split_wrong": false
                }])
                .to_string(),
            )
            .unwrap();
        }
        let to = root.join("claims.jsonl");
        assert!(
            matches!(
                export_training(&root, &to),
                Err(crate::Error::NoKeptText { .. })
            ),
            "without the reviews' text nothing says which rows sit on a span this build still cuts"
        );
        assert!(!to.exists(), "a refused export left a file behind");
        for app_id in [trains_on, held_back] {
            let ids = ["random", "keyword"].map(|subset| format!("{app_id}-{subset}"));
            kept(
                &root.join(app_id.to_string()),
                &ids.each_ref()
                    .map(|id| (id.as_str(), "The combat is superb.")),
            );
        }
        let report = export_training(&root, &to).unwrap();
        let written = std::fs::read_to_string(&to).unwrap();

        assert_eq!(report.measured_on, 1, "the held-back game's keyword row");
        assert_eq!(
            report.measured_on_games,
            std::iter::once(held_back).collect()
        );
        assert_eq!(report.written, 3);
        assert!(
            written.contains(&format!("{trains_on}-keyword")),
            "a teaching row on a game the model trains on is what teaching sets are for"
        );
        // The random draw is the measurement, so it stays whatever else the game carries.
        assert!(written.contains(&format!("{held_back}-random")));
        assert!(!written.contains(&format!("{held_back}-keyword")));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_claim_two_draws_both_handed_out_is_one_row_holding_both_answers() {
        let claim = |subset: &str, subject: &str, again: Option<&str>| LabelledClaim {
            text: "The combat is superb.".to_owned(),
            review: "The combat is superb.".to_owned(),
            review_offset: 0,
            drawn_at: (0, 21),
            again: again.map(|subject| ClaimLabel {
                subject: subject.to_owned(),
                ..a_label(1, "r1", 0, "second", subject)
            }),
            label: a_label(1, "r1", 0, subset, subject),
        };

        let mut report = ExportReport::default();
        let kept = read_once(
            vec![
                claim("multilingual", "audio", None),
                claim("random", "gameplay", None),
            ],
            &mut report,
            &std::collections::HashMap::new(),
        );
        assert_eq!(report.twice, 1);
        assert_eq!(kept.len(), 1, "one claim, one row");
        // The random draw is what every figure is measured on, whichever order the sets were read
        // in.
        assert_eq!(kept[0].label.subject, "gameplay");
        assert_eq!(kept[0].label.subset, "random");
        assert_eq!(
            kept[0].again.as_ref().map(|a| a.subject.as_str()),
            Some("audio")
        );

        let mut report = ExportReport::default();
        let kept = read_once(
            vec![
                claim("random", "gameplay", Some("story")),
                claim("multilingual", "audio", None),
            ],
            &mut report,
            &std::collections::HashMap::new(),
        );
        assert_eq!(
            kept[0].again.as_ref().map(|a| a.subject.as_str()),
            Some("story"),
            "a blind reading of the whole set outranks a teaching draw's copy"
        );
    }

    fn kept(game: &Path, reviews: &[(&str, &str)]) {
        keep_reviews(
            game,
            reviews.iter().map(|(id, text)| KeptReview {
                review_id: (*id).to_owned(),
                language: "english".to_owned(),
                text: (*text).to_owned(),
            }),
        )
        .unwrap();
    }

    fn cut_as_drawn(id: &str, claims: &[&str]) -> (CutSpans, Vec<(u32, u32)>) {
        let mut text = String::new();
        let mut spans = Vec::new();
        for claim in claims {
            if !text.is_empty() {
                text.push(' ');
            }
            let start = u32::try_from(text.len()).unwrap();
            text.push_str(claim);
            spans.push((start, u32::try_from(text.len()).unwrap()));
        }
        let cut = spans
            .iter()
            .filter_map(|&(start, end)| crate::claims::words_at(&text, start, end))
            .collect();
        (
            std::iter::once((id.to_owned(), Cut { text, spans: cut })).collect(),
            spans,
        )
    }

    #[test]
    fn a_revisit_with_no_words_asks_about_every_claim_under_the_subjects() {
        let dir = std::env::temp_dir().join(format!("steamgauge-revisit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let claims = [
            "No subtitle size setting.",
            "The combat is superb.",
            "It runs at nine frames.",
        ];
        let drawn = DrawnReview {
            app_id: 1,
            ..review("r1", &claims)
        };
        std::fs::write(
            dir.join("sample.json"),
            serde_json::to_vec(&[drawn]).unwrap(),
        )
        .unwrap();
        let (cut, spans) = cut_as_drawn("r1", &claims);
        let at = |index: u16, subject: &str| {
            let (start, end) = spans[usize::from(index)];
            ClaimLabel {
                start,
                end,
                ..a_label(1, "r1", index, "random", subject)
            }
        };
        std::fs::write(
            dir.join("labels.json"),
            serde_json::to_vec(&[
                at(0, "accessibility"),
                at(1, "accessibility"),
                at(2, "performance"),
            ])
            .unwrap(),
        )
        .unwrap();

        let words = |words: &[&str]| Question {
            words: words.iter().map(|word| (*word).to_owned()).collect(),
            ..Question::default()
        };
        let by_word = draw_revisit(&dir, &[words(&["subtitle"])], &cut).unwrap();
        assert_eq!(by_word[0].asked, Some(vec![0]));

        // A phrase made of filler words is still a phrase somebody wrote.
        let by_phrase = draw_revisit(&dir, &[words(&["it runs at"])], &cut).unwrap();
        assert_eq!(by_phrase[0].asked, Some(vec![2]));

        // A redefined row puts every claim under it back in question, including ones that never say
        // the new wording.
        let row = Question {
            subjects: vec!["accessibility".to_owned()],
            ..Question::default()
        };
        let whole_row = draw_revisit(&dir, std::slice::from_ref(&row), &cut).unwrap();
        assert_eq!(whole_row[0].asked, Some(vec![0, 1]));

        // Two rules revised at once ask a claim if either does.
        let both =
            draw_revisit(&dir, &[words(&["subtitle"]), words(&["it runs at"])], &cut).unwrap();
        assert_eq!(both[0].asked, Some(vec![0, 2]));
        let elsewhere = Question {
            apps: vec![2],
            ..row
        };
        assert!(draw_revisit(&dir, &[elsewhere], &cut).unwrap().is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_revisit_asks_only_claims_the_reader_is_handed() {
        // An older splitter's cut still holds a blank ballot option and a fragment now read inside
        // a larger claim, which would pay for labels the export throws away.
        let dir = std::env::temp_dir().join(format!("steamgauge-handed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let text = "The combat is superb. It runs at nine frames.";
        std::fs::write(
            dir.join("sample.json"),
            serde_json::to_vec(&[review(
                "r1",
                &[
                    "\u{2610} Worth the price",
                    "The combat is superb.",
                    "It runs at nine frames.",
                ],
            )])
            .unwrap(),
        )
        .unwrap();
        let at = |index: u16, start: u32, end: u32| ClaimLabel {
            start,
            end,
            ..a_label(1, "r1", index, "random", "performance")
        };
        std::fs::write(
            dir.join("labels.json"),
            serde_json::to_vec(&[at(0, 0, 0), at(1, 0, 21), at(2, 22, 45)]).unwrap(),
        )
        .unwrap();
        let row = Question {
            subjects: vec!["performance".to_owned()],
            ..Question::default()
        };

        let every_span = |spans: &[(u32, u32)]| -> CutSpans {
            std::iter::once((
                "r1".to_owned(),
                Cut {
                    text: text.to_owned(),
                    spans: spans
                        .iter()
                        .filter_map(|&(start, end)| crate::claims::words_at(text, start, end))
                        .collect(),
                },
            ))
            .collect()
        };
        let all_cut = draw_revisit(
            &dir,
            std::slice::from_ref(&row),
            &every_span(&[(0, 21), (22, 45)]),
        )
        .unwrap();
        assert_eq!(
            all_cut[0].asked,
            Some(vec![1, 2]),
            "a blank option is never asked, wherever this build cuts"
        );

        let cut = every_span(&[(22, 45)]);
        let handed = draw_revisit(&dir, std::slice::from_ref(&row), &cut).unwrap();
        assert_eq!(
            handed[0].asked,
            Some(vec![2]),
            "a span this build cuts no claim at is not asked"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_revisit_asked_by_the_labellers_flags_draws_those_claims_and_the_same_share_every_time() {
        let dir = std::env::temp_dir().join(format!("steamgauge-flags-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let texts: Vec<String> = (0..400).map(|n| format!("Point {n}.")).collect();
        let texts: Vec<&str> = texts.iter().map(String::as_str).collect();
        std::fs::write(
            dir.join("sample.json"),
            serde_json::to_vec(&[review("r1", &texts)]).unwrap(),
        )
        .unwrap();
        let (cut, spans) = cut_as_drawn("r1", &texts);
        let labels: Vec<ClaimLabel> = (0..400)
            .map(|index| ClaimLabel {
                start: spans[usize::from(index)].0,
                end: spans[usize::from(index)].1,
                split_wrong: index % 2 == 0,
                ambiguous: index % 4 == 0,
                also: (index % 3 == 0).then(Vec::new),
                ..a_label(1, "r1", index, "random", "verdict")
            })
            .collect();
        std::fs::write(
            dir.join("labels.json"),
            serde_json::to_vec(&labels).unwrap(),
        )
        .unwrap();

        let flagged = Question {
            split_wrong: Some(true),
            ambiguous: Some(true),
            ..Question::default()
        };
        let asked = |question: &Question| {
            draw_revisit(&dir, std::slice::from_ref(question), &cut).unwrap()[0]
                .asked
                .clone()
                .unwrap()
        };
        let every = asked(&flagged);
        assert_eq!(every.len(), 100);
        assert!(every.iter().all(|index| index % 4 == 0));

        // A label that already answers every subject its claim covers is not asked again.
        let unanswered = asked(&Question {
            split_wrong: Some(false),
            answered_also: Some(false),
            ..Question::default()
        });
        assert!(
            unanswered
                .iter()
                .all(|index| index % 2 == 1 && index % 3 != 0)
        );
        assert_eq!(unanswered.len(), 133);

        let sampled = Question {
            one_in: Some(5),
            ..flagged
        };
        let share = asked(&sampled);
        assert!(share.iter().all(|index| every.contains(index)));
        assert!(
            (10..=30).contains(&share.len()),
            "about one in five of 100, drew {}",
            share.len()
        );
        assert_eq!(
            asked(&sampled),
            share,
            "the same claims every time it is drawn"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_revisit_of_named_claims_draws_only_those_and_counts_the_ones_nobody_holds() {
        let root = std::env::temp_dir().join(format!("steamgauge-named-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for app_id in [1_u32, 2] {
            let dir = root.join(app_id.to_string());
            std::fs::create_dir_all(&dir).unwrap();
            let drawn = DrawnReview {
                app_id,
                ..review("r1", &["You cannot remap the keys."])
            };
            std::fs::write(
                dir.join("sample.json"),
                serde_json::to_vec(&[drawn]).unwrap(),
            )
            .unwrap();
            let label = ClaimLabel {
                end: 26,
                ..a_label(app_id, "r1", 0, "random", "controls")
            };
            std::fs::write(
                dir.join("labels.json"),
                serde_json::to_vec(&[label]).unwrap(),
            )
            .unwrap();
            kept(&dir, &[("r1", "You cannot remap the keys.")]);
        }
        let key = |app_id: u32, review_id: &str, end: u32| ClaimKey {
            app_id,
            review_id: review_id.to_owned(),
            start: 0,
            end,
        };
        let named = |keys: &[ClaimKey]| Question {
            claims: keys.iter().cloned().collect(),
            ..Question::default()
        };

        let drawn = draw_revisits(&root, &[named(&[key(1, "r1", 26)])], 40).unwrap();
        let drew: Vec<u32> = drawn.sets.iter().map(|set| set.app_id).collect();
        assert_eq!(drew, vec![1], "a claim nobody named is not asked");
        assert_eq!(drawn.unplaced, 0, "a claim a set holds is placed");

        let drawn = draw_revisits(
            &root,
            &[named(&[
                key(1, "r1", 26),
                key(1, "r9", 26),
                key(2, "r1", 99),
            ])],
            40,
        )
        .unwrap();
        assert_eq!(drawn.unplaced, 2);
        assert_eq!(drawn.sets.len(), 1);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_revisit_reaches_games_labelled_only_to_teach_and_clears_what_it_replaced() {
        let root = std::env::temp_dir().join(format!("steamgauge-revisits-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let set = |app_id: u32, dir: &Path, subject: &str| {
            std::fs::create_dir_all(dir).unwrap();
            let drawn = DrawnReview {
                app_id,
                ..review("r1", &["You cannot remap the keys."])
            };
            std::fs::write(
                dir.join("sample.json"),
                serde_json::to_vec(&[drawn]).unwrap(),
            )
            .unwrap();
            let label = ClaimLabel {
                end: 26,
                ..a_label(app_id, "r1", 0, "random", subject)
            };
            std::fs::write(
                dir.join("labels.json"),
                serde_json::to_vec(&[label]).unwrap(),
            )
            .unwrap();
        };
        set(1, &root.join("1"), "controls");
        set(2, &root.join("2").join("retrieved"), "controls");
        let stale = root.join("1").join("keyword").join("revisit");
        std::fs::create_dir_all(&stale).unwrap();

        let remap = Question {
            words: vec!["remap".to_owned()],
            subjects: vec!["controls".to_owned()],
            ..Question::default()
        };
        assert!(
            matches!(
                draw_revisits(&root, std::slice::from_ref(&remap), 40),
                Err(crate::Error::NoKeptText { .. })
            ),
            "without the reviews' text nothing says which labels sit on a claim this build cuts"
        );
        for app_id in [1, 2] {
            kept(
                &root.join(app_id.to_string()),
                &[("r1", "You cannot remap the keys.")],
            );
        }
        let drawn = draw_revisits(&root, std::slice::from_ref(&remap), 40).unwrap();
        let drew: Vec<(u32, &str)> = drawn
            .sets
            .iter()
            .map(|set| (set.app_id, set.set.as_str()))
            .collect();
        assert_eq!(drew, vec![(1, ""), (2, "retrieved")]);
        assert!(root.join("2").join("retrieved").join("revisit").is_dir());
        assert_eq!(
            drawn.cleared, 1,
            "a handout nobody is asking for any more is removed"
        );
        assert!(!stale.exists());

        // Questions that name their games leave every other game's handout where it is.
        std::fs::create_dir_all(&stale).unwrap();
        let named = Question {
            apps: vec![2],
            ..remap
        };
        let drawn = draw_revisits(&root, &[named], 40).unwrap();
        assert_eq!(drawn.sets.len(), 1);
        assert_eq!(drawn.cleared, 0);
        assert!(stale.is_dir());

        draw_revisits(&root, &[Question::default()], 40).unwrap_err();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_draw_keeps_the_text_it_cut_and_refuses_a_copy_edited_since() {
        let dir = crate::tempdir::Dir::new();
        let game = dir.path().join("7");
        let text = "The combat is superb. It runs badly.";
        let drawn = DrawnReview {
            app_id: 7,
            text: text.to_owned(),
            ..review("r1", &["The combat is superb.", "It runs badly."])
        };
        write_set(&game.join("keyword"), std::slice::from_ref(&drawn), 40).unwrap();
        assert_eq!(
            kept_reviews(&game).unwrap()["r1"].text,
            text,
            "a teaching set keeps its text beside the game's other sets, not inside its own"
        );
        let sample: serde_json::Value = serde_json::from_slice(
            &std::fs::read(game.join("keyword").join("sample.json")).unwrap(),
        )
        .unwrap();
        assert!(
            sample[0].get("text").is_none(),
            "the review's text is kept once, not in every sample that draws it"
        );

        write_set(&game, std::slice::from_ref(&drawn), 40).unwrap();
        assert_eq!(kept_reviews(&game).unwrap().len(), 1);

        let edited = DrawnReview {
            text: "The combat is superb. It runs well now.".to_owned(),
            ..drawn
        };
        assert!(
            matches!(
                write_set(&game.join("declined"), &[edited], 40),
                Err(crate::Error::EditedSinceDrawn { .. })
            ),
            "an edited copy would move every offset the review's labels name"
        );
        assert!(
            !game.join("declined").exists(),
            "a refused draw left a set behind"
        );
        assert_eq!(kept_reviews(&game).unwrap()["r1"].text, text);
    }

    #[test]
    fn a_review_with_no_kept_text_cuts_no_claim_its_labels_could_name() {
        let dir = crate::tempdir::Dir::new();
        kept(
            dir.path(),
            &[("r1", "The combat is superb. It runs badly.")],
        );
        let asked: std::collections::HashSet<String> =
            ["r1", "r2"].map(str::to_owned).into_iter().collect();
        let cut = spans_cut_in(dir.path(), &asked).unwrap();
        assert_eq!(cut["r1"].spans.len(), 2);
        assert!(!cut.contains_key("r2"));
        assert!(cut_at(&cut, &a_label(1, "r2", 0, "random", "bugs")).is_none());
    }

    #[test]
    fn a_handout_says_whether_the_game_is_played_in_a_headset_only_where_the_store_was_asked() {
        let game = std::env::temp_dir().join(format!("steamgauge-handout-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&game);
        let set = game.join("retrieved");
        let handed = |set: &Path| -> serde_json::Value {
            write_set(set, &[review("r1", &["It made me sick."])], 40).unwrap();
            serde_json::from_slice(&std::fs::read(set.join("batches/batch-000.json")).unwrap())
                .unwrap()
        };

        assert!(
            handed(&set)[0].get("headset_only").is_none(),
            "nobody asked the store, so nothing is said, not \"no\""
        );
        crate::facts::Facts { headset_only: true }
            .save(&game)
            .unwrap();
        assert_eq!(handed(&set)[0]["headset_only"], serde_json::json!(true));
        let _ = std::fs::remove_dir_all(&game);
    }

    #[test]
    fn a_merge_that_places_nothing_writes_nothing() {
        // The default target is the set itself, so a returned batch pointed at the wrong set is one
        // missing flag away, and writing the empty intersection replaces an unversioned labelling.
        let dir = std::env::temp_dir().join(format!("steamgauge-refuse-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        write_set(&dir, &[review("a", &["The combat is superb."])], 1).unwrap();

        let sheet = Sheet {
            taxonomy: crate::taxonomy::sheet(),
            produced_by: "a-labeller".to_owned(),
        };
        let mine = dir.join("returned");
        std::fs::create_dir_all(&mine).unwrap();
        std::fs::write(
            mine.join("batch-000.json"),
            serde_json::json!([{
                "review_id": "somebody-elses-review", "index": 0, "subject": "gameplay",
                "polarity": "praise", "ironic": false, "confidence": "high",
                "ambiguous": false, "split_wrong": false
            }])
            .to_string(),
        )
        .unwrap();

        let refused = ingest(&dir, &mine, &sheet);
        assert!(
            refused.is_err(),
            "a merge naming only another set's claims was accepted"
        );
        let held: Vec<ClaimLabel> =
            serde_json::from_slice(&std::fs::read(dir.join("labels.json")).unwrap_or_default())
                .unwrap_or_default();
        assert!(
            held.is_empty(),
            "the set had no labels to lose here, but the file was written anyway"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_batch_holds_whole_reviews_so_a_claim_is_never_shown_alone() {
        let dir = std::env::temp_dir().join(format!("steamgauge-claimset-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let drawn = vec![
            review("a", &["The combat is superb.", "It runs badly."]),
            review("b", &["gg"]),
        ];
        let report = write_set(&dir, &drawn, 1).unwrap();

        assert_eq!(report.reviews, 2);
        assert_eq!(report.claims, 3);
        assert_eq!(report.batches, 2);

        let first = std::fs::read_to_string(dir.join("batches").join("batch-000.json")).unwrap();
        assert!(first.contains("The combat is superb."));
        assert!(
            first.contains("It runs badly."),
            "a review's other claims are what make the first one readable"
        );
        assert!(
            !first.contains("app_id"),
            "a labeller told which game it is can infer what the model cannot"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_reading_that_grows_hands_out_only_what_nobody_has_read() {
        let dir = std::env::temp_dir().join(format!("steamgauge-grows-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let drawn = vec![
            review("a", &["The combat is superb.", "It runs badly."]),
            review("b", &["gg"]),
            review("c", &["The story drags."]),
        ];
        // "a" is answered in full, "b" had its one claim skipped: it goes out again whole.
        let label = |id: &str, index: u16| ClaimLabel {
            review_id: id.to_owned(),
            index,
            app_id: 1,
            language: "english".to_owned(),
            subset: "random".to_owned(),
            start: 0,
            end: 0,
            taxonomy: crate::taxonomy::sheet(),
            produced_by: "a-labeller".to_owned(),
            subject: "gameplay".to_owned(),
            polarity: "praise".to_owned(),
            ironic: false,
            confidence: "high".to_owned(),
            ambiguous: false,
            split_wrong: false,
            also: None,
        };
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("labels.json"),
            serde_json::to_vec(&[label("a", 0), label("a", 1)]).unwrap(),
        )
        .unwrap();

        let answered = answered_reviews(&dir, &drawn).unwrap();
        assert_eq!(answered.len(), 1);
        assert!(answered.contains("a"));

        let report = write_set_handing_out(&dir, &drawn, 1, &answered).unwrap();
        assert_eq!(report.reviews, 2);
        assert_eq!(report.claims, 2);
        assert_eq!(report.batches, 2);
        let handed: String = ["batch-000.json", "batch-001.json"]
            .iter()
            .map(|name| std::fs::read_to_string(dir.join("batches").join(name)).unwrap())
            .collect();
        assert!(!handed.contains("The combat is superb."));
        assert!(handed.contains("gg"));
        assert!(handed.contains("The story drags."));
        assert!(
            !dir.join("batches").join("batch-002.json").exists(),
            "the answered review still took a batch"
        );
        let sample: Vec<DrawnReview> =
            serde_json::from_slice(&std::fs::read(dir.join("sample.json")).unwrap()).unwrap();
        assert_eq!(
            sample.len(),
            3,
            "the sample must keep the answered review, or the ingest drops its labels"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_draw_that_asks_about_one_claim_still_hands_over_the_whole_review() {
        let dir = std::env::temp_dir().join(format!("steamgauge-asked-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut drawn = review("a", &["Bought it for the mod support.", "It doesn't."]);
        drawn.asked = Some(vec![1]);
        let report = write_set(&dir, &[drawn], 8).unwrap();

        assert_eq!(report.claims, 1, "one claim was asked about, not two");
        let batch = std::fs::read_to_string(dir.join("batches").join("batch-000.json")).unwrap();
        assert!(
            batch.contains("Bought it for the mod support. It doesn't."),
            "the claim nobody is asked about is the only thing that makes the other readable"
        );
        let handed: serde_json::Value = serde_json::from_str(&batch).unwrap();
        let claims = handed[0]["claims"].as_array().unwrap();
        assert_eq!(claims.len(), 1);
        assert_eq!(claims[0]["index"], 1, "the index is the one in the review");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_label_on_a_claim_nobody_asked_about_does_not_join_the_set() {
        let dir = std::env::temp_dir().join(format!("steamgauge-unasked-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut drawn = review("a", &["Bought it for the mod support.", "It doesn't."]);
        drawn.asked = Some(vec![1]);
        write_set(&dir, &[drawn], 8).unwrap();

        let returned = dir.join("returned");
        std::fs::create_dir_all(&returned).unwrap();
        std::fs::write(
            returned.join("batch-000.json"),
            serde_json::to_vec(&serde_json::json!([
                {"review_id": "a", "index": 1, "subject": "mods", "polarity": "complaint",
                 "ironic": false, "confidence": "high", "ambiguous": false, "split_wrong": false},
                {"review_id": "a", "index": 0, "subject": "mods", "polarity": "praise",
                 "ironic": false, "confidence": "high", "ambiguous": false, "split_wrong": false},
            ]))
            .unwrap(),
        )
        .unwrap();

        let sheet = Sheet {
            produced_by: "a test".to_owned(),
            ..Default::default()
        };
        let (labels, report) = ingest(&dir, &returned, &sheet).unwrap();

        assert_eq!(labels.len(), 1, "only the claim that was asked about");
        assert_eq!(labels[0].index, 1);
        assert_eq!(report.unknown, vec!["a#0".to_owned()]);
        assert!(
            report.missing.is_empty(),
            "a claim shown for context is not a claim that came back unlabelled"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_claim_keeps_every_subject_it_covers_and_a_malformed_list_is_refused() {
        let dir = std::env::temp_dir().join(format!("steamgauge-also-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let claims = [
            "Great music, awful controls.",
            "Great game.",
            "Great music.",
            "Great music, a must buy.",
            "Great music and more music.",
            "It crashes.",
            "Great music, see you all tonight.",
        ];
        write_set(&dir, &[review("a", &claims)], 8).unwrap();
        let returned = dir.join("returned");
        std::fs::create_dir_all(&returned).unwrap();
        let label = |index: u16, subject: &str, also: serde_json::Value| {
            let mut label = serde_json::json!({
                "review_id": "a", "index": index, "subject": subject, "polarity": "praise",
                "ironic": false, "confidence": "high", "ambiguous": false, "split_wrong": false,
            });
            if !also.is_null() {
                label["also"] = also;
            }
            label
        };
        std::fs::write(
            returned.join("batch-000.json"),
            serde_json::to_vec(&serde_json::json!([
                label(
                    0,
                    "audio",
                    serde_json::json!([{"subject": "controls", "polarity": "complaint"}])
                ),
                // A verdict names no aspect, so it has no other subject to name.
                label(
                    1,
                    "verdict",
                    serde_json::json!([{"subject": "audio", "polarity": "praise"}])
                ),
                label(
                    2,
                    "audio",
                    serde_json::json!([{"subject": "audio", "polarity": "praise"}])
                ),
                // A recommendation beside an aspect is kept. Saying nothing about the game cannot
                // be beside anything.
                label(
                    3,
                    "audio",
                    serde_json::json!([{"subject": "verdict", "polarity": "praise"}])
                ),
                label(
                    6,
                    "audio",
                    serde_json::json!([{"subject": "offtopic", "polarity": "neutral"}])
                ),
                label(
                    4,
                    "story",
                    serde_json::json!([
                        {"subject": "audio", "polarity": "praise"},
                        {"subject": "audio", "polarity": "praise"},
                    ])
                ),
                label(5, "bugs", serde_json::Value::Null),
            ]))
            .unwrap(),
        )
        .unwrap();

        let (labels, report) = ingest(&dir, &returned, &Sheet::default()).unwrap();

        assert_eq!(report.rejected.len(), 4, "{:?}", report.rejected);
        let kept: Vec<(u16, Option<Vec<Also>>)> = labels
            .into_iter()
            .map(|label| (label.index, label.also))
            .collect();
        assert!(kept.contains(&(
            0,
            Some(vec![Also {
                subject: "controls".to_owned(),
                polarity: "complaint".to_owned(),
            }])
        )));
        assert!(kept.contains(&(
            3,
            Some(vec![Also {
                subject: "verdict".to_owned(),
                polarity: "praise".to_owned(),
            }])
        )));
        assert!(
            report
                .rejected
                .iter()
                .any(|refused| refused.contains("offtopic")),
            "{:?}",
            report.rejected
        );
        assert!(
            kept.contains(&(5, None)),
            "a file written to a sheet that did not ask says nothing, not \"nothing else\""
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_later_sitting_files_beside_the_earlier_one_rather_than_over_it() {
        // The second sitting's files do not hold the first's answers, so ingest must keep them.
        let dir = std::env::temp_dir().join(format!("steamgauge-sittings-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        write_set(
            &dir,
            &[
                review("a", &["The combat is superb."]),
                review("b", &["It runs badly."]),
            ],
            1,
        )
        .unwrap();
        let answer = |id: &str, subject: &str| {
            serde_json::json!([{
                "review_id": id, "index": 0, "subject": subject, "polarity": "praise",
                "ironic": false, "confidence": "high", "ambiguous": false, "split_wrong": false
            }])
            .to_string()
        };

        let first = dir.join("first");
        std::fs::create_dir_all(&first).unwrap();
        std::fs::write(first.join("batch-000.json"), answer("a", "gameplay")).unwrap();
        let earlier = Sheet {
            taxonomy: "an-earlier-wording".to_owned(),
            produced_by: "the-first-labeller".to_owned(),
        };
        let (_, report) = ingest(&dir, &first, &earlier).unwrap();
        assert_eq!(report.missing, vec!["b#0".to_owned()]);

        let second = dir.join("second");
        std::fs::create_dir_all(&second).unwrap();
        std::fs::write(second.join("batch-001.json"), answer("b", "performance")).unwrap();
        let later = Sheet {
            taxonomy: crate::taxonomy::sheet(),
            produced_by: "the-second-labeller".to_owned(),
        };
        let (labels, report) = ingest(&dir, &second, &later).unwrap();

        assert_eq!(report.accepted, 1);
        assert_eq!(report.kept, 1);
        assert!(
            report.missing.is_empty(),
            "both sittings together answer the whole draw"
        );
        assert_eq!(labels.len(), 2);
        let first_again = labels.iter().find(|label| label.review_id == "a").unwrap();
        assert_eq!(first_again.subject, "gameplay");
        assert_eq!(
            (
                first_again.taxonomy.as_str(),
                first_again.produced_by.as_str()
            ),
            ("an-earlier-wording", "the-first-labeller"),
            "a label kept from an earlier sitting keeps the sheet and labeller it answered"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_drawn_sample_records_the_offsets_rather_than_only_the_text() {
        let dir = std::env::temp_dir().join(format!("steamgauge-offsets-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut drawn = review("a", &["Great port.", "Runs at 4k60."]);
        drawn.claims[1].start = 12;
        drawn.claims[1].end = 25;
        write_set(&dir, &[drawn], 8).unwrap();

        let sample = std::fs::read_to_string(dir.join("sample.json")).unwrap();
        assert!(sample.contains("\"start\": 12") && sample.contains("\"end\": 25"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_question_names_claims_by_any_one_of_the_fields_that_can() {
        let by_words = Question {
            words: vec!["deck".to_owned()],
            ..Question::default()
        };
        assert!(by_words.names_claims());
        let by_subjects = Question {
            subjects: vec!["bugs".to_owned()],
            ..Question::default()
        };
        assert!(by_subjects.names_claims());
        let only_games = Question {
            apps: vec![1],
            ..Question::default()
        };
        assert!(!only_games.names_claims());
    }

    #[test]
    fn a_question_names_claims_by_either_flag_or_by_whether_a_label_says_what_else() {
        for asked in [
            Question {
                split_wrong: Some(true),
                ..Question::default()
            },
            Question {
                ambiguous: Some(false),
                ..Question::default()
            },
            Question {
                answered_also: Some(false),
                ..Question::default()
            },
        ] {
            assert!(asked.names_claims(), "{asked:?}");
        }
        assert!(!Question::default().names_claims());
    }

    #[test]
    fn a_question_asked_of_one_claim_in_one_or_in_none_asks_every_claim() {
        let label = a_label(1, "r1", 0, "random", "bugs");
        for one_in in [Some(0), Some(1), None] {
            let asked = Question {
                one_in,
                ..Question::default()
            };
            assert!(asked.asks(1, &label, "Bugs everywhere."), "{one_in:?}");
        }
    }

    #[test]
    fn a_draw_reports_claims_per_review_handed_out() {
        let report = DrawReport {
            reviews: 4,
            claims: 10,
            batches: 1,
        };
        assert!((report.per_review() - 2.5).abs() < f64::EPSILON);
        let nothing = DrawReport {
            reviews: 0,
            claims: 0,
            batches: 0,
        };
        assert!(nothing.per_review().abs() < f64::EPSILON);
    }

    #[test]
    fn an_ingest_is_clean_only_with_nothing_missing_unknown_or_rejected() {
        assert!(ClaimIngest::default().is_clean());
        for (missing, unknown, rejected) in [(1, 0, 0), (0, 1, 0), (0, 0, 1)] {
            let found = ClaimIngest {
                missing: vec!["a#0".to_owned(); missing],
                unknown: vec!["b#0".to_owned(); unknown],
                rejected: vec!["c#0".to_owned(); rejected],
                ..ClaimIngest::default()
            };
            assert!(!found.is_clean(), "{found:?}");
        }
    }

    #[test]
    fn an_answer_off_the_sheet_is_not_taken() {
        let answer = |subject: &str| ReturnedClaimLabel {
            review_id: "r1".to_owned(),
            index: 0,
            subject: subject.to_owned(),
            polarity: "praise".to_owned(),
            ironic: false,
            confidence: "high".to_owned(),
            ambiguous: false,
            split_wrong: false,
            also: None,
        };
        assert!(answer("bugs").is_on_the_sheet());
        assert!(!answer("weather").is_on_the_sheet());
    }

    #[test]
    fn the_reference_sets_live_under_reference_claims_a_directory_a_game() {
        assert_eq!(reference_root(), Path::new("reference").join("claims"));
        assert_eq!(
            default_reference_dir(42),
            Path::new("reference").join("claims").join("42")
        );
    }

    #[test]
    fn a_draw_takes_its_share_of_english_and_the_rest_from_every_other_language() {
        let out = crate::tempdir::Dir::new();
        crate::read::tests::corpus(out.path());
        let drawn = draw(
            out.path(),
            1,
            3,
            2.0 / 3.0,
            1,
            "random",
            &out.path().join("reference").join("1"),
        )
        .unwrap();
        let english = drawn.iter().filter(|r| r.language == "english").count();
        assert_eq!((drawn.len(), english), (3, 2));
        assert!(drawn.iter().all(|review| review.subset == "random"));
        assert!(
            !drawn.iter().any(|review| review.id == "5"),
            "a review with no claim in it is not drawn"
        );
    }

    #[test]
    fn a_second_opinion_is_asked_on_the_share_named_and_the_same_reviews_each_time() {
        let dir = crate::tempdir::Dir::new();
        let drawn: Vec<DrawnReview> = (0..10)
            .map(|id| review(&id.to_string(), &["Fine."]))
            .collect();
        write_set(dir.path(), &drawn, 0).unwrap();
        let again = draw_second(dir.path(), 0.3, 1).unwrap();
        assert_eq!(again.len(), 3);
        let ids: Vec<String> = again.into_iter().map(|review| review.id).collect();
        let same: Vec<String> = draw_second(dir.path(), 0.3, 1)
            .unwrap()
            .into_iter()
            .map(|review| review.id)
            .collect();
        assert_eq!(ids, same);
    }

    #[test]
    fn a_set_written_again_clears_the_batches_it_left_and_nothing_else() {
        let dir = crate::tempdir::Dir::new();
        let batches = dir.path().join("batches");
        std::fs::create_dir_all(&batches).unwrap();
        for name in ["batch-009.json", "batch-009.txt", "notes.json"] {
            std::fs::write(batches.join(name), "{}").unwrap();
        }
        let report = write_set(dir.path(), &[review("a", &["Fine."])], 8).unwrap();
        assert_eq!((report.reviews, report.batches), (1, 1));
        let mut left: Vec<String> = std::fs::read_dir(&batches)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        left.sort();
        assert_eq!(left, ["batch-000.json", "batch-009.txt", "notes.json"]);

        let none = write_set(dir.path(), &[review("a", &["Fine."])], 0).unwrap();
        assert_eq!(
            (none.reviews, none.batches),
            (1, 0),
            "no batch size, no batches"
        );
    }

    #[test]
    fn the_subjects_take_turns_until_the_draw_is_full() {
        let claim = |id: &str, n: u32| (id.to_owned(), (n, n + 1));
        let found: Vec<Found> = vec![
            vec![claim("a", 0), claim("a", 1), claim("b", 0)],
            vec![claim("c", 0)],
            Vec::new(),
        ];
        let (picks, taken) = round_robin(&found, 3);
        assert_eq!(taken, [2, 1, 0]);
        assert_eq!(picks["a"], [(0, 1), (1, 2)]);
        assert_eq!(picks["c"], [(0, 1)]);
        assert!(!picks.contains_key("b"));
        let (_, all) = round_robin(&found, 10);
        assert_eq!(all, [3, 1, 0]);
    }

    #[test]
    fn a_keyword_claim_is_counted_under_the_subject_whose_keywords_it_matched() {
        let out = crate::tempdir::Dir::new();
        let snapshot = out.path().join("appid=1").join("snapshot=1");
        let texts = [
            "(VR) is unplayable",
            "DENUVO. again.",
            "the steam workshop is full of them",
            "no Steam Deck support",
            "the combat feels weightless",
        ];
        let rows: Vec<serde_json::Value> = texts
            .iter()
            .enumerate()
            .map(|(id, text)| {
                serde_json::json!({"recommendationid": id.to_string(), "review": text,
                                   "language": "english"})
            })
            .collect();
        let mut writer =
            crate::capture::CaptureWriter::create(&snapshot.join("shard-0000.parquet"), 1).unwrap();
        writer.write(&rows.iter().collect::<Vec<_>>()).unwrap();
        writer.close().unwrap();
        std::fs::write(
            snapshot.join("reading.json"),
            serde_json::to_string(&crate::read::tests::reading_with(&serde_json::json!({
                "reviews": 5, "corpus_reviews": 5, "claims": 5,
            })))
            .unwrap(),
        )
        .unwrap();

        let draw = draw_by_keyword(out.path(), 1, &out.path().join("set"), 4, 1, &[]).unwrap();
        let mut matched: Vec<&str> = draw
            .drawn
            .iter()
            .flat_map(|review| {
                review
                    .claims
                    .iter()
                    .filter(|claim| review.asks(claim.index))
                    .filter_map(|claim| crate::rare_subjects::keyword_subject(&claim.text))
            })
            .collect();
        matched.sort_unstable();
        let mut counted: Vec<&str> = draw
            .by_subject
            .iter()
            .flat_map(|&(subject, count)| std::iter::repeat_n(subject, count))
            .collect();
        counted.sort_unstable();
        assert_eq!(matched, ["compatibility", "mods", "policy", "vr"]);
        assert_eq!(counted, matched);
    }

    #[test]
    fn a_keyword_draw_cuts_a_game_as_its_reading_did_and_an_unread_one_as_a_reading_would() {
        let out = crate::tempdir::Dir::new();
        let snapshot = out.path().join("appid=1").join("snapshot=1");
        let row = serde_json::json!({"recommendationid": "0", "language": "english",
                                     "review": "The combat is fine. DENUVO again."});
        let mut writer =
            crate::capture::CaptureWriter::create(&snapshot.join("shard-0000.parquet"), 1).unwrap();
        writer.write(&[&row]).unwrap();
        writer.close().unwrap();
        let claims = || {
            draw_by_keyword(out.path(), 1, &out.path().join("set"), 1, 1, &[]).map(|draw| {
                draw.drawn
                    .iter()
                    .map(|review| review.claims.len())
                    .sum::<usize>()
            })
        };

        assert_eq!(claims().unwrap(), 2, "no reading, so a sentence is a claim");

        std::fs::write(
            snapshot.join("reading.json"),
            serde_json::to_string(&crate::read::tests::reading_with(
                &serde_json::json!({"depth": "shallow"}),
            ))
            .unwrap(),
        )
        .unwrap();
        assert_eq!(
            claims().unwrap(),
            1,
            "read whole, so the review is the claim"
        );

        std::fs::remove_file(snapshot.join("reading.json")).unwrap();
        std::fs::create_dir(snapshot.join("reading.json")).unwrap();
        assert!(
            claims().is_err(),
            "a reading that cannot be read is not taken for none"
        );
    }

    #[test]
    fn a_revisit_replaces_the_answers_it_was_given_and_says_what_it_could_not_place() {
        let dir = crate::tempdir::Dir::new();
        let set = dir.path().join("set");
        let returned = dir.path().join("returned");
        std::fs::create_dir_all(&set).unwrap();
        std::fs::create_dir_all(&returned).unwrap();
        let labels = vec![
            a_label(1, "r1", 0, "random", "bugs"),
            a_label(1, "r1", 1, "random", "story"),
            a_label(1, "r2", 0, "random", "audio"),
            a_label(1, "r3", 0, "random", "price"),
        ];
        std::fs::write(
            set.join("labels.json"),
            serde_json::to_vec(&labels).unwrap(),
        )
        .unwrap();
        let answer = |review: &str, index: u16, subject: &str| {
            serde_json::json!({"review_id": review, "index": index, "subject": subject,
                               "polarity": "complaint", "ironic": false, "confidence": "high",
                               "ambiguous": false})
        };
        std::fs::write(
            returned.join("a.json"),
            serde_json::json!([
                answer("r1", 0, "performance"),
                answer("r1", 1, "gameplay"),
                answer("r2", 0, "audio"),
                answer("r3", 0, "weather"),
                answer("r9", 0, "bugs"),
            ])
            .to_string(),
        )
        .unwrap();
        std::fs::write(returned.join("notes.txt"), "not a label file").unwrap();

        let report = ingest_revisit(&set, &returned, "a second labeller").unwrap();
        assert_eq!((report.accepted, report.moved), (3, 2));
        assert_eq!(report.unknown, ["r9#0"]);
        assert_eq!(report.rejected.len(), 1);
        assert!(report.rejected[0].starts_with("r3#0 weather"));

        let stored: Vec<ClaimLabel> =
            serde_json::from_slice(&std::fs::read(set.join("labels.json")).unwrap()).unwrap();
        let first = &stored[0];
        assert_eq!(
            (
                first.subject.as_str(),
                first.polarity.as_str(),
                first.produced_by.as_str()
            ),
            ("performance", "complaint", "a second labeller")
        );
        assert_eq!(
            stored[3].subject, "price",
            "a refused answer leaves the label as it was"
        );
        assert_eq!(stored[3].produced_by, "a-labeller");
    }

    fn labelled_set(dir: &Path, subset: &str) {
        let mut second = review("r2", &["Runs well.", "Looks great.", "Sounds great."]);
        second.subset = subset.to_owned();
        let mut first = review("r1", &["Bugs everywhere."]);
        first.subset = subset.to_owned();
        write_set(dir, &[first, second], 0).unwrap();
        let labels = vec![
            a_label(1, "r1", 0, subset, "bugs"),
            a_label(1, "r2", 1, subset, "graphics"),
            a_label(1, "r2", 2, subset, "audio"),
        ];
        std::fs::write(
            dir.join("labels.json"),
            serde_json::to_vec(&labels).unwrap(),
        )
        .unwrap();
    }

    #[test]
    fn every_labelled_claim_comes_with_its_text_and_where_it_sits_in_its_review() {
        let root = crate::tempdir::Dir::new();
        labelled_set(&root.path().join("1"), "random");
        labelled_set(&root.path().join("1").join("declined"), "declined");
        // Drawn and never labelled, so nothing to learn from yet.
        write_set(&root.path().join("2"), &[review("r5", &["Fine."])], 0).unwrap();
        let mut again = a_label(1, "r2", 1, "second", "gameplay");
        again.produced_by = "another labeller".to_owned();
        std::fs::create_dir_all(root.path().join("1").join("second")).unwrap();
        std::fs::write(
            root.path().join("1").join("second").join("labels.json"),
            serde_json::to_vec(&[again]).unwrap(),
        )
        .unwrap();

        let found = labelled_claims(root.path()).unwrap();
        assert_eq!(
            found.len(),
            6,
            "three labels in each of the two sets of game 1"
        );
        let looks = found
            .iter()
            .find(|claim| claim.label.subset == "random" && claim.label.index == 1)
            .unwrap();
        assert_eq!(looks.text, "Looks great.");
        assert_eq!(looks.review, "Runs well. Looks great. Sounds great.");
        assert_eq!(looks.review_offset, 11);
        assert_eq!(
            looks.again.as_ref().map(|again| again.subject.as_str()),
            Some("gameplay")
        );
        let sounds = found
            .iter()
            .find(|claim| claim.label.subset == "random" && claim.label.index == 2)
            .unwrap();
        assert_eq!(sounds.review_offset, 24);
    }

    fn drawn_at(id: &str, subset: &str, claims: &[(&str, u32, u32)]) -> DrawnReview {
        let mut drawn = review(id, &claims.iter().map(|c| c.0).collect::<Vec<_>>());
        drawn.subset = subset.to_owned();
        for (claim, &(_, start, end)) in drawn.claims.iter_mut().zip(claims) {
            claim.start = start;
            claim.end = end;
        }
        drawn
    }

    fn label_at(
        app_id: u32,
        index: u16,
        subset: &str,
        subject: &str,
        span: (u32, u32),
    ) -> ClaimLabel {
        ClaimLabel {
            start: span.0,
            end: span.1,
            ..a_label(app_id, "r1", index, subset, subject)
        }
    }

    #[test]
    fn the_export_writes_the_kept_text_where_the_sample_holds_censor_marks() {
        let train = (1..u32::MAX)
            .find(|&app_id| {
                crate::measure::role(app_id, crate::measure::SPLIT_SEED)
                    == crate::measure::Role::Train
            })
            .unwrap();
        let dir = crate::tempdir::Dir::new();
        let root = dir.path().join("reference");
        let game = root.join(train.to_string());
        kept(
            &game,
            &[("r1", "Fuck the gun, it is broken.\nThe music is lovely.")],
        );
        let marked = "\u{2665}\u{2665}\u{2665}\u{2665} the gun, it is broken.";
        let mut drawn = drawn_at(
            "r1",
            "random",
            &[
                ("Fuck the gun, it is broken.", 0, 27),
                ("The music is lovely.", 28, 48),
            ],
        );
        drawn.claims[0].text = marked.to_owned();
        std::fs::write(
            game.join("sample.json"),
            serde_json::to_vec(&[drawn]).unwrap(),
        )
        .unwrap();
        std::fs::write(
            game.join("labels.json"),
            serde_json::to_vec(&[label_at(train, 0, "random", "gameplay", (0, 27))]).unwrap(),
        )
        .unwrap();

        let to = dir.path().join("train.jsonl");
        let report = export_training(&root, &to).unwrap();
        assert_eq!(report.written, 1, "{report:?}");
        let row: serde_json::Value =
            serde_json::from_str(std::fs::read_to_string(&to).unwrap().trim()).unwrap();
        assert_eq!(row["text"], "Fuck the gun, it is broken.");
        assert_eq!(
            row["review"],
            "Fuck the gun, it is broken. The music is lovely."
        );
    }

    #[test]
    fn a_row_whose_review_still_holds_marks_the_kept_text_does_not_is_held_back() {
        let train = (1..u32::MAX)
            .find(|&app_id| {
                crate::measure::role(app_id, crate::measure::SPLIT_SEED)
                    == crate::measure::Role::Train
            })
            .unwrap();
        let dir = crate::tempdir::Dir::new();
        let root = dir.path().join("reference");
        let game = root.join(train.to_string());
        kept(
            &game,
            &[("r1", "Fuck the gun, it is broken.\nThe music is lovely.")],
        );
        let mut drawn = drawn_at(
            "r1",
            "random",
            &[
                ("Fuck the gun, it is broken.", 0, 27),
                (
                    "The sound is \u{2665}\u{2665}\u{2665}\u{2665}\u{2665}\u{2665}.",
                    28,
                    48,
                ),
            ],
        );
        drawn.claims[1].text =
            "The sound is \u{2665}\u{2665}\u{2665}\u{2665}\u{2665}\u{2665}.".to_owned();
        std::fs::write(
            game.join("sample.json"),
            serde_json::to_vec(&[drawn]).unwrap(),
        )
        .unwrap();
        std::fs::write(
            game.join("labels.json"),
            serde_json::to_vec(&[label_at(train, 0, "random", "gameplay", (0, 27))]).unwrap(),
        )
        .unwrap();

        let report = export_training(&root, &dir.path().join("train.jsonl")).unwrap();
        assert_eq!((report.written, report.still_marked), (0, 1), "{report:?}");
    }

    #[test]
    fn two_draws_are_folded_only_where_they_name_the_same_bytes() {
        let train = (1..u32::MAX)
            .find(|&app_id| {
                crate::measure::role(app_id, crate::measure::SPLIT_SEED)
                    == crate::measure::Role::Train
            })
            .unwrap();
        let dir = crate::tempdir::Dir::new();
        let root = dir.path().join("reference");
        let game = root.join(train.to_string());
        kept(
            &game,
            &[(
                "r1",
                "Good game. I like it.\nThe music is lovely.\nBugs everywhere.",
            )],
        );
        let keyword = game.join("keyword");
        std::fs::create_dir_all(&keyword).unwrap();
        let write = |dir: &Path, drawn: DrawnReview, labels: &[ClaimLabel]| {
            std::fs::write(
                dir.join("sample.json"),
                serde_json::to_vec(&[drawn]).unwrap(),
            )
            .unwrap();
            std::fs::write(dir.join("labels.json"), serde_json::to_vec(labels).unwrap()).unwrap();
        };
        write(
            &game,
            drawn_at(
                "r1",
                "random",
                &[
                    ("Good game. I like it.", 0, 21),
                    ("The music is lovely.", 22, 42),
                    ("Bugs everywhere.", 43, 59),
                ],
            ),
            &[
                label_at(train, 1, "random", "graphics", (22, 42)),
                label_at(train, 2, "random", "bugs", (43, 59)),
            ],
        );
        write(
            &keyword,
            drawn_at(
                "r1",
                "keyword",
                &[
                    ("Good game.", 0, 10),
                    ("I like it.", 11, 21),
                    ("The music is lovely.", 22, 42),
                ],
            ),
            &[
                label_at(train, 1, "keyword", "verdict", (11, 21)),
                label_at(train, 2, "keyword", "audio", (22, 42)),
            ],
        );

        let to = dir.path().join("train.jsonl");
        let report = export_training(&root, &to).unwrap();
        assert_eq!(
            (report.written, report.twice, report.recut),
            (2, 1, 1),
            "{report:?}"
        );
        let rows: Vec<serde_json::Value> = std::fs::read_to_string(&to)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let row = |text: &str| rows.iter().find(|row| row["text"] == text).unwrap();
        assert_eq!(row("The music is lovely.")["second_subject"], "audio");
        assert_eq!(
            row("Bugs everywhere.")["second_subject"],
            serde_json::Value::Null
        );
    }

    #[test]
    fn two_draws_that_store_one_claim_with_other_leading_bytes_are_one_row() {
        let train = (1..u32::MAX)
            .find(|&app_id| {
                crate::measure::role(app_id, crate::measure::SPLIT_SEED)
                    == crate::measure::Role::Train
            })
            .unwrap();
        let dir = crate::tempdir::Dir::new();
        let root = dir.path().join("reference");
        let game = root.join(train.to_string());
        kept(
            &game,
            &[(
                "r1",
                "Good game. I like it.\nThe music is lovely.\nBugs everywhere.",
            )],
        );
        let keyword = game.join("keyword");
        std::fs::create_dir_all(&keyword).unwrap();
        let write = |dir: &Path, drawn: DrawnReview, labels: &[ClaimLabel]| {
            std::fs::write(
                dir.join("sample.json"),
                serde_json::to_vec(&[drawn]).unwrap(),
            )
            .unwrap();
            std::fs::write(dir.join("labels.json"), serde_json::to_vec(labels).unwrap()).unwrap();
        };
        write(
            &game,
            drawn_at("r1", "random", &[("The music is lovely.", 22, 42)]),
            &[label_at(train, 0, "random", "graphics", (22, 42))],
        );
        // The teaching draw stored the same claim from the line break in front of it.
        write(
            &keyword,
            drawn_at("r1", "keyword", &[("The music is lovely.", 21, 42)]),
            &[label_at(train, 0, "keyword", "audio", (21, 42))],
        );

        let to = dir.path().join("train.jsonl");
        let report = export_training(&root, &to).unwrap();
        assert_eq!(
            (report.written, report.twice, report.recut),
            (1, 1, 0),
            "{report:?}"
        );
        let row: serde_json::Value =
            serde_json::from_str(std::fs::read_to_string(&to).unwrap().trim()).unwrap();
        assert_eq!(
            (row["subject"].as_str(), row["second_subject"].as_str()),
            (Some("graphics"), Some("audio"))
        );
    }

    #[test]
    fn a_second_answer_stored_with_other_leading_bytes_is_found_for_the_same_claim() {
        let dir = crate::tempdir::Dir::new();
        let game = dir.path().join("1");
        let second = game.join("second");
        std::fs::create_dir_all(&second).unwrap();
        kept(&game, &[("r1", "The music is lovely.\nBugs everywhere.")]);
        std::fs::write(
            game.join("sample.json"),
            serde_json::to_vec(&[drawn_at(
                "r1",
                "random",
                &[
                    ("The music is lovely.", 0, 20),
                    ("Bugs everywhere.", 21, 37),
                ],
            )])
            .unwrap(),
        )
        .unwrap();
        std::fs::write(
            game.join("labels.json"),
            serde_json::to_vec(&[label_at(1, 1, "random", "bugs", (21, 37))]).unwrap(),
        )
        .unwrap();
        std::fs::write(
            second.join("labels.json"),
            serde_json::to_vec(&[label_at(1, 1, "second", "price", (20, 37))]).unwrap(),
        )
        .unwrap();

        let found = labelled_claims(dir.path()).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(
            found[0].again.as_ref().map(|again| again.subject.as_str()),
            Some("price")
        );
    }

    #[test]
    fn a_second_answer_is_found_by_the_bytes_its_label_names() {
        let dir = crate::tempdir::Dir::new();
        let game = dir.path().join("1");
        let second = game.join("second");
        std::fs::create_dir_all(&second).unwrap();
        let write = |dir: &Path, labels: &[ClaimLabel]| {
            std::fs::write(dir.join("labels.json"), serde_json::to_vec(labels).unwrap()).unwrap();
        };
        std::fs::write(
            game.join("sample.json"),
            serde_json::to_vec(&[drawn_at(
                "r1",
                "random",
                &[
                    ("The music is lovely.", 0, 20),
                    ("Bugs everywhere.", 21, 37),
                ],
            )])
            .unwrap(),
        )
        .unwrap();
        write(&game, &[label_at(1, 1, "random", "bugs", (21, 37))]);
        write(
            &second,
            &[
                label_at(1, 0, "second", "price", (21, 37)),
                label_at(1, 1, "second", "audio", (0, 20)),
            ],
        );

        let found = labelled_claims(dir.path()).unwrap();
        assert_eq!(found.len(), 1);
        let again = found[0].again.as_ref().unwrap();
        assert_eq!((again.index, again.subject.as_str()), (0, "price"));
    }

    #[test]
    fn of_two_rows_of_one_claim_from_draws_of_the_same_kind_the_first_is_kept() {
        let claim = |subset: &str, subject: &str| LabelledClaim {
            text: "The combat is superb.".to_owned(),
            review: "The combat is superb.".to_owned(),
            review_offset: 0,
            drawn_at: (0, 21),
            again: None,
            label: a_label(1, "r1", 0, subset, subject),
        };
        for subset in ["random", "declined"] {
            let mut report = ExportReport::default();
            let kept = read_once(
                vec![claim(subset, "gameplay"), claim(subset, "audio")],
                &mut report,
                &std::collections::HashMap::new(),
            );
            assert_eq!(kept[0].label.subject, "gameplay", "{subset}");
            assert_eq!(
                kept[0].again.as_ref().map(|a| a.subject.as_str()),
                Some("audio")
            );
        }
    }

    #[test]
    fn the_export_holds_back_a_row_with_no_claim_in_it_and_one_this_build_does_not_cut() {
        let dir = crate::tempdir::Dir::new();
        let set = dir.path().join("reference").join("1");
        kept(
            &set,
            &[
                ("1", "Bugs everywhere. The music is lovely."),
                ("3", "Bugs everywhere."),
            ],
        );
        let mut drawn = review("1", &["Bugs everywhere.", "."]);
        drawn.claims[0].end = 16;
        let mut whole = review("3", &["Bugs everywhere."]);
        whole.claims[0].end = 16;
        write_set(&set, &[drawn, whole], 0).unwrap();
        let mut labels = vec![
            a_label(1, "1", 0, "random", "bugs"),
            a_label(1, "1", 1, "random", "bugs"),
            a_label(1, "3", 0, "random", "bugs"),
        ];
        labels[0].end = 16;
        labels[2].start = 5;
        labels[2].end = 16;
        std::fs::write(
            set.join("labels.json"),
            serde_json::to_vec(&labels).unwrap(),
        )
        .unwrap();

        let to = dir.path().join("train.jsonl");
        let report = export_training(&dir.path().join("reference"), &to).unwrap();
        assert_eq!((report.written, report.no_claim, report.recut), (1, 1, 1));
        assert_eq!(std::fs::read_to_string(&to).unwrap().lines().count(), 1);
    }

    fn a_set_whose_label_names_the_other_sentence(dir: &Path) -> std::path::PathBuf {
        let set = dir.join("reference").join("1");
        kept(&set, &[("1", "The music is lovely. Bugs everywhere.")]);
        write_set(
            &set,
            &[review("1", &["The music is lovely.", "Bugs everywhere."])],
            0,
        )
        .unwrap();
        let mut label = a_label(1, "1", 1, "random", "audio");
        label.end = 20;
        std::fs::write(
            set.join("labels.json"),
            serde_json::to_vec(&[label]).unwrap(),
        )
        .unwrap();
        set
    }

    #[test]
    fn the_export_holds_back_a_label_whose_words_are_not_at_its_bytes() {
        let dir = crate::tempdir::Dir::new();
        a_set_whose_label_names_the_other_sentence(dir.path());

        let to = dir.path().join("train.jsonl");
        let report = export_training(&dir.path().join("reference"), &to).unwrap();

        assert_eq!(
            (report.written, report.other_words, report.recut),
            (0, 1, 0)
        );
        assert_eq!(std::fs::read_to_string(&to).unwrap(), "");
    }

    #[test]
    fn words_handed_out_without_their_markup_still_read_at_their_bytes() {
        let cut = cut_of("[b]Great[/b] game.");
        assert!(reads_at(&cut, &on(0, 18), "Great game.", (0, 18)));
        assert!(!reads_at(&cut, &on(0, 18), "Great fun.", (0, 18)));
        assert!(!reads_at(&cut, &on(0, 40), "Great game.", (0, 40)));
        assert!(!reads_at(
            &CutSpans::new(),
            &on(0, 18),
            "Great game.",
            (0, 18)
        ));
    }

    #[test]
    fn a_censored_claim_handed_out_without_its_markup_reads_at_plain_words() {
        let cut = cut_of("Damn [i]good[/i].");
        let hearts = "\u{2665}\u{2665}\u{2665}\u{2665}";
        assert!(reads_at(
            &cut,
            &on(0, 17),
            &format!("{hearts} good."),
            (0, 17)
        ));
        assert!(!reads_at(
            &cut,
            &on(0, 17),
            &format!("{hearts} fine."),
            (0, 17)
        ));
    }

    #[test]
    fn a_claim_drawn_again_as_the_first_words_of_a_label_does_not_read_at_its_bytes() {
        let cut = cut_of("Bugs everywhere and it crashes. The music is lovely.");
        let bugs = on(0, 31);
        assert!(
            !reads_at(&cut, &bugs, "Bugs everywhere", (0, 15)),
            "a finer cut drew the first words alone"
        );
        assert!(
            reads_at(&cut, &bugs, "Bugs everywhere", (0, 31)),
            "a claim drawn at the label's bytes may leave words out, as a form's does"
        );
        assert!(
            reads_at(&cut, &bugs, "Bugs everywhere and it crashes.", (0, 33)),
            "a claim drawn at other bytes that holds every word is the label's"
        );
    }

    #[test]
    fn a_label_whose_older_cut_kept_a_bullet_or_a_mark_reads_at_its_words() {
        assert!(
            reads_at(
                &cut_of("\u{2022} Great combat"),
                &on(0, 16),
                "Great combat",
                (4, 16)
            ),
            "a bullet in front of the words is no word"
        );
        assert!(
            reads_at(
                &cut_of("1. The interface is unusable"),
                &on(0, 28),
                "The interface is unusable",
                (3, 28)
            ),
            "nor is a list number"
        );
        assert!(
            reads_at(&cut_of("Fun to Play,"), &on(0, 12), "Fun to Play", (0, 11)),
            "nor a comma after the last word"
        );
        assert!(
            !reads_at(
                &cut_of("\u{2022} Great combat"),
                &on(0, 16),
                "Great",
                (4, 9)
            ),
            "the words still have to be all the label's"
        );
    }

    #[test]
    fn a_revisit_asks_no_label_whose_words_are_not_at_its_bytes() {
        let dir = crate::tempdir::Dir::new();
        let set = a_set_whose_label_names_the_other_sentence(dir.path());
        let cut = cut_of("The music is lovely. Bugs everywhere.");
        let bugs = Question {
            words: vec!["bugs".to_owned()],
            ..Question::default()
        };

        assert!(
            draw_revisit(&set, std::slice::from_ref(&bugs), &cut)
                .unwrap()
                .is_empty()
        );

        let mut label = a_label(1, "1", 1, "random", "audio");
        label.start = 21;
        label.end = 37;
        std::fs::write(
            set.join("labels.json"),
            serde_json::to_vec(&[label]).unwrap(),
        )
        .unwrap();
        let asked = draw_revisit(&set, &[bugs], &cut).unwrap();
        assert_eq!(asked[0].asked, Some(vec![1]));
    }

    #[test]
    fn a_pool_holds_every_claim_of_every_review_no_set_has_read() {
        let dir = crate::tempdir::Dir::new();
        crate::read::tests::corpus(dir.path());
        let sets = dir.path().join("reference");
        write_set(&sets, &[review("3", &["Bugs everywhere."])], 0).unwrap();
        write_set(
            &sets.join("second"),
            &[review("6", &["Bugs everywhere."])],
            0,
        )
        .unwrap();
        std::fs::write(sets.join("labels.json"), "[]").unwrap();

        let mut rows = Vec::new();
        let report = export_pool(dir.path(), 1, &sets, 6, 5.0 / 6.0, 1, &mut rows).unwrap();
        assert_eq!((report.reviews, report.claims, report.labelled), (4, 7, 2));
        let rows: Vec<serde_json::Value> = String::from_utf8(rows)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(rows.len(), 7);
        let lovely = rows
            .iter()
            .find(|row| row["text"] == "The music is lovely.")
            .unwrap();
        assert_eq!(lovely["review"], "Bugs everywhere. The music is lovely.");
        assert_eq!(lovely["review_offset"], 17);
        assert_eq!(lovely["subset"], "pool");
    }

    #[test]
    fn only_the_reviews_asked_about_are_cut() {
        let out = crate::tempdir::Dir::new();
        let snapshot = out.path().join("appid=1").join("snapshot=5");
        std::fs::create_dir_all(&snapshot).unwrap();
        crate::search::tests::snapshot(&snapshot);
        let asked = std::collections::HashSet::from(["2".to_owned()]);
        let cut = spans_cut_now(out.path(), 1, &asked).unwrap();
        assert_eq!(cut.keys().collect::<Vec<_>>(), ["2"]);
        assert_eq!(cut["2"].text, "Perfect on my Steam Deck!");
    }

    fn cut_of(text: &str) -> CutSpans {
        CutSpans::from([("1".to_owned(), Cut::of(text))])
    }

    fn on(start: u32, end: u32) -> ClaimLabel {
        ClaimLabel {
            start,
            end,
            ..a_label(1, "1", 0, "random", "story")
        }
    }

    const FUN_AND_LOUD: &str = "The story is great fun. The music is far too loud.";

    #[test]
    fn a_label_is_found_where_an_edit_moved_its_words() {
        let kept = cut_of(FUN_AND_LOUD);
        let capture = cut_of(&format!("I love it. {FUN_AND_LOUD}"));
        assert_eq!(
            claim_in_capture(&kept, &capture, &on(24, 50)),
            Some((35, 61))
        );
        assert_eq!(
            claim_in_capture(&kept, &capture, &on(0, 23)),
            None,
            "this build cuts the first sentence together with the one added before it"
        );
    }

    #[test]
    fn a_label_on_censored_words_is_found_on_the_plain_ones() {
        let kept = cut_of(
            "The story is \u{2665}\u{2665}\u{2665}\u{2665} boring. The music is far too loud.",
        );
        let capture = cut_of("The story is damn boring. The music is far too loud.");
        assert_eq!(claim_in_capture(&kept, &capture, &on(0, 33)), Some((0, 25)));
        assert_eq!(
            claim_in_capture(&kept, &capture, &on(34, 60)),
            Some((26, 52))
        );
    }

    #[test]
    fn a_label_whose_review_left_the_capture_is_on_no_claim() {
        let kept = cut_of(FUN_AND_LOUD);
        let capture = CutSpans::from([("2".to_owned(), Cut::of(FUN_AND_LOUD))]);
        assert_eq!(claim_in_capture(&kept, &capture, &on(24, 50)), None);
    }

    #[test]
    fn a_label_whose_words_were_edited_away_is_on_no_claim() {
        let kept = cut_of(FUN_AND_LOUD);
        let capture = cut_of("The story is great fun. The music is far too calm.");
        assert_eq!(claim_in_capture(&kept, &capture, &on(24, 50)), None);
    }

    #[test]
    fn a_label_whose_words_two_claims_hold_is_on_neither() {
        let kept =
            cut_of("The combat feels good. The music is far too loud. The combat feels good.");
        let capture = cut_of(
            "The story is great fun. The combat feels good. The music is far too loud. The combat feels good.",
        );
        assert_eq!(claim_in_capture(&kept, &capture, &on(0, 22)), None);
        assert_eq!(
            claim_in_capture(&kept, &capture, &on(23, 49)),
            Some((47, 73))
        );
    }

    #[test]
    fn a_label_is_read_at_its_own_bytes_where_the_capture_is_the_kept_text_or_none_is_kept() {
        let capture = cut_of(FUN_AND_LOUD);
        for kept in [CutSpans::new(), cut_of(FUN_AND_LOUD)] {
            assert_eq!(
                claim_in_capture(&kept, &capture, &on(24, 50)),
                Some((24, 50))
            );
        }
    }

    #[test]
    fn a_label_on_words_two_claims_hold_is_read_at_its_bytes_where_the_text_is_the_same() {
        let text = "The combat feels good. The music is far too loud. The combat feels good.";
        let capture = cut_of(text);
        assert_eq!(
            claim_in_capture(&cut_of(text), &capture, &on(0, 22)),
            Some((0, 22))
        );
    }

    const PLAIN: &str = "The story is damn good fun. The music is far too loud.";
    const MARKED: &str =
        "The story is \u{2665}\u{2665}\u{2665}\u{2665} good fun. The music is far too loud.";

    fn captured(out: &Path, reviews: &[(&str, &str)]) -> std::path::PathBuf {
        let rows: Vec<serde_json::Value> = reviews
            .iter()
            .map(|(id, text)| {
                serde_json::json!({
                    "recommendationid": id, "review": text, "language": "english",
                    "voted_up": true, "weighted_vote_score": "0.5", "votes_up": 3,
                    "timestamp_created": 1_700_000_000,
                    "author": {"steamid": format!("7656{id}"), "playtime_at_review": 3_000},
                })
            })
            .collect();
        crate::read::tests::capture_these(out, 1, &rows);
        out.join("reference").join("1")
    }

    fn spans(review: &DrawnReview) -> Vec<(u32, u32)> {
        review.claims.iter().map(|c| (c.start, c.end)).collect()
    }

    #[test]
    fn a_review_kept_under_censor_marks_is_cut_from_its_kept_copy() {
        let out = crate::tempdir::Dir::new();
        let game = captured(out.path(), &[("1", PLAIN)]);
        kept(&game, &[("1", MARKED)]);
        let drawn = draw(out.path(), 1, 5, 1.0, 1, "random", &game).unwrap();
        assert_eq!(drawn[0].text, MARKED);
        assert_eq!(spans(&drawn[0]), [(0, 35), (36, 62)]);
        assert!(drawn[0].claims[0].text.contains('\u{2665}'));
        write_set(&game, &drawn, 40).unwrap();
        let sample: Vec<DrawnReview> =
            serde_json::from_slice(&std::fs::read(game.join("sample.json")).unwrap()).unwrap();
        assert_eq!(spans(&sample[0]), [(0, 35), (36, 62)]);
    }

    #[test]
    fn a_pool_is_cut_from_the_captured_words_never_from_a_copy_under_censor_marks() {
        let out = crate::tempdir::Dir::new();
        let game = captured(out.path(), &[("1", PLAIN)]);
        kept(&game, &[("1", MARKED)]);
        let mut rows = Vec::new();
        export_pool(out.path(), 1, &game, 5, 1.0, 1, &mut rows).unwrap();
        let written = String::from_utf8(rows).unwrap();
        assert!(!written.contains('\u{2665}'), "{written}");
        assert!(written.contains("damn"), "{written}");
    }

    #[test]
    fn a_review_with_no_kept_copy_is_cut_as_captured() {
        let out = crate::tempdir::Dir::new();
        let game = captured(out.path(), &[("1", PLAIN)]);
        let drawn = draw(out.path(), 1, 5, 1.0, 1, "random", &game).unwrap();
        assert_eq!(drawn[0].text, PLAIN);
        assert_eq!(spans(&drawn[0]), [(0, 27), (28, 54)]);
    }

    #[test]
    fn an_edited_review_is_cut_as_the_capture_holds_it_and_refused() {
        for (at, text) in [
            (
                "other words",
                "The story is damn poor fun. The music is far too loud.".to_owned(),
            ),
            ("added words", format!("{PLAIN} More.")),
        ] {
            let out = crate::tempdir::Dir::new();
            let game = captured(out.path(), &[("1", &text)]);
            kept(&game, &[("1", MARKED)]);
            let drawn = draw(out.path(), 1, 5, 1.0, 1, "random", &game).unwrap();
            assert_eq!(drawn[0].text, text, "{at}");
            assert!(
                matches!(
                    write_set(&game, &drawn, 40),
                    Err(crate::Error::EditedSinceDrawn { .. })
                ),
                "{at}"
            );
            assert!(!game.join("sample.json").exists(), "{at}");
        }
    }

    #[test]
    fn a_drawn_copy_with_censor_marks_is_not_a_plain_kept_one() {
        let out = crate::tempdir::Dir::new();
        let game = captured(out.path(), &[("1", MARKED)]);
        kept(&game, &[("1", PLAIN)]);
        let drawn = draw(out.path(), 1, 5, 1.0, 1, "random", &game).unwrap();
        assert_eq!(drawn[0].text, MARKED);
        assert!(matches!(
            write_set(&game, &drawn, 40),
            Err(crate::Error::EditedSinceDrawn { .. })
        ));
    }

    fn handed(picks: &[(&str, &[(u32, u32)])], reviews: &[(&str, &str)]) -> Vec<DrawnReview> {
        let out = crate::tempdir::Dir::new();
        let game = captured(out.path(), reviews);
        kept(&game, &[("1", MARKED)]);
        let picks: Picks = picks
            .iter()
            .map(|(id, spans)| ((*id).to_owned(), spans.to_vec()))
            .collect();
        let snapshot = crate::embed::latest_snapshot(out.path(), 1).unwrap();
        handouts(
            &snapshot,
            1,
            crate::read::Depth::Deep,
            &picks,
            "keyword",
            &game,
        )
        .unwrap()
    }

    #[test]
    fn a_pick_is_moved_onto_the_kept_copy() {
        let handed = handed(&[("1", &[(28, 54), (0, 27)])], &[("1", PLAIN)]);
        assert_eq!(handed.len(), 1);
        assert_eq!(spans(&handed[0]), [(0, 35), (36, 62)]);
        assert_eq!(handed[0].asked, Some(vec![0, 1]));
        let second = handed_only(&[("1", &[(28, 54)])]);
        assert_eq!(second[0].asked, Some(vec![1]));
    }

    #[test]
    fn a_pick_past_the_end_of_the_capture_is_dropped() {
        let handed = handed(&[("1", &[(28, 54), (28, 60)])], &[("1", PLAIN)]);
        assert_eq!(handed.len(), 1);
        assert_eq!(handed[0].asked, Some(vec![1]));
        let none = handed_only(&[("1", &[(28, 60)])]);
        assert!(none.is_empty());
    }

    fn handed_only(picks: &[(&str, &[(u32, u32)])]) -> Vec<DrawnReview> {
        handed(picks, &[("1", PLAIN)])
    }

    #[test]
    fn a_pick_inside_a_character_is_dropped() {
        let handed = handed(
            &[("1", &[(28, 54)]), ("2", &[(1, 9)])],
            &[("1", PLAIN), ("2", "\u{fc}n\u{ef} good.")],
        );
        assert_eq!(handed.len(), 1);
        assert_eq!(handed[0].id, "1");
    }

    #[test]
    fn a_pick_on_a_template_asks_only_its_own_claim() {
        // Each claim of a template runs from the heading to its own ticked box, so the second holds
        // the first.
        let template = "Graphics:\n\u{2610} Bad\n\u{2611} Good\n\u{2611} Great\n";
        let cut = crate::claims::spans(template);
        assert_eq!(cut.len(), 2, "{cut:?}");
        assert!(
            cut[0].start >= cut[1].start && cut[0].end <= cut[1].end,
            "{cut:?}"
        );
        let pick = (
            u32::try_from(cut[1].start).unwrap(),
            u32::try_from(cut[1].end).unwrap(),
        );
        let handed = handed(&[("2", &[pick])], &[("2", template)]);
        assert_eq!(handed.len(), 1);
        assert_eq!(handed[0].asked, Some(vec![1]));
    }

    #[test]
    fn a_claim_that_only_touches_a_pick_is_not_asked() {
        let claims: Vec<DrawnClaim> = [(0, 10), (10, 20), (20, 30)]
            .into_iter()
            .enumerate()
            .map(|(index, (start, end))| DrawnClaim {
                index: u16::try_from(index).unwrap(),
                start,
                end,
                text: String::new(),
            })
            .collect();
        assert_eq!(asked_by(&claims, (10, 20)), [1], "the claim with its bytes");
        assert_eq!(
            asked_by(&claims, (0, 30)),
            [0, 1, 2],
            "the claims inside it"
        );
        assert_eq!(
            asked_by(&claims, (12, 20)),
            [1],
            "not the claim starting at its end"
        );
        assert_eq!(
            asked_by(&claims, (10, 18)),
            [1],
            "not the claim ending at its start"
        );
        assert_eq!(
            asked_by(&claims, (8, 12)),
            [0, 1],
            "the claims it shares a byte with"
        );
    }

    #[test]
    fn a_pick_the_kept_copy_cuts_otherwise_asks_the_claims_holding_its_words() {
        // The capture cuts the question and its answer as one claim. Under the marks, the splitter
        // ends the first claim after them, so "yes." opens the next one.
        let plain = "Is the vr mode good? Hell yes. The combat is great and deep.";
        let marked = "Is the vr mode good? \u{2665}\u{2665}\u{2665}\u{2665} yes. \
                      The combat is great and deep.";
        let asked_for = |pick: (u32, u32)| {
            let out = crate::tempdir::Dir::new();
            let game = captured(out.path(), &[("1", plain)]);
            kept(&game, &[("1", marked)]);
            let picks: Picks = std::iter::once(("1".to_owned(), vec![pick])).collect();
            let snapshot = crate::embed::latest_snapshot(out.path(), 1).unwrap();
            let handed = handouts(
                &snapshot,
                1,
                crate::read::Depth::Deep,
                &picks,
                "keyword",
                &game,
            )
            .unwrap();
            assert_eq!(handed.len(), 1, "the review is handed out, not left out");
            assert_eq!(handed[0].text, marked);
            handed[0]
                .asked
                .clone()
                .unwrap()
                .iter()
                .map(|&at| handed[0].claims[usize::from(at)].text.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            asked_for((0, 30)),
            ["Is the vr mode good? \u{2665}\u{2665}\u{2665}\u{2665}"],
            "the claim inside the pick, and not the one that only shares its last word"
        );
        assert_eq!(
            asked_for((31, 60)),
            ["yes. The combat is great and deep."],
            "no claim lies inside this pick, so the one holding its words is asked"
        );
    }
}
