//! Compares stored readings with a claim reference set, per subject.
//!
//! Two things stay apart from the figure. Abstention: declined claims are counted, and agreement
//! says over how many. Contest: claims a labeller marked ambiguous say as much about the taxonomy
//! as the model, so they are reported apart, never averaged in.

use std::{collections::HashMap, path::Path};

use serde::Serialize;

use crate::{Result, claimset::ClaimLabel, taxonomy::SHEET};

#[derive(Debug, Clone, Serialize)]
pub struct SubjectAgreement {
    pub id: &'static str,
    pub label: &'static str,
    pub labelled: u64,
    pub read: u64,
    pub agreed: u64,
    /// Labelled claims the model saw at all, answered or declined: the denominator a corrected
    /// rate needs, since that rate is over every claim.
    pub seen: u64,
    pub mistaken_for: Option<(&'static str, u64)>,
}

impl SubjectAgreement {
    #[must_use]
    #[expect(clippy::cast_precision_loss, reason = "label counts are small")]
    pub fn precision(&self) -> Option<f64> {
        (self.read > 0).then(|| self.agreed as f64 / self.read as f64)
    }

    #[must_use]
    #[expect(clippy::cast_precision_loss, reason = "label counts are small")]
    pub fn recall(&self) -> Option<f64> {
        (self.labelled > 0).then(|| self.agreed as f64 / self.labelled as f64)
    }

    /// A subject the model never got right scores 0, as the trainer scores it: leaving it out
    /// would lift the macro mean.
    #[must_use]
    pub fn f1(&self) -> Option<f64> {
        let recall = self.recall()?;
        if self.agreed == 0 {
            return Some(0.0);
        }
        let precision = self.precision()?;
        Some(2.0 * precision * recall / (precision + recall))
    }

    /// Declined claims count against it, as they do against the corpus rate it corrects.
    #[must_use]
    #[expect(clippy::cast_precision_loss, reason = "label counts are small")]
    pub fn sensitivity(&self) -> Option<f64> {
        (self.labelled > 0).then(|| self.agreed as f64 / self.labelled as f64)
    }

    #[must_use]
    #[expect(clippy::cast_precision_loss, reason = "label counts are small")]
    pub fn false_positive_rate(&self) -> Option<f64> {
        let others = self.seen.saturating_sub(self.labelled);
        (others > 0).then(|| (self.read - self.agreed) as f64 / others as f64)
    }

    /// Subtracts the false-positive rate and divides by sensitivity less that rate.
    ///
    /// `None` when the model finds this subject hardly more often in claims about it than in others:
    /// the observed rate then says nothing about the true one.
    #[must_use]
    pub fn corrected(&self, observed: f64) -> Option<f64> {
        let (sensitivity, false_positives) = (self.sensitivity()?, self.false_positive_rate()?);
        let gap = sensitivity - false_positives;
        if gap <= CORRECTABLE_GAP {
            return None;
        }
        Some(((observed - false_positives) / gap).clamp(0.0, 1.0))
    }
}

/// Dividing by a gap near zero turns a rounding error in the measured rates into any prevalence.
const CORRECTABLE_GAP: f64 = 0.1;

/// Below this the interval is wider than any finding, so calling the row weak would read noise
/// as a warning.
pub const ENOUGH_TO_JUDGE_A_ROW: u64 = 10;

/// Below this sensitivity's interval is too wide for the corrected share to mean anything.
pub const ENOUGH_TO_CORRECT_A_ROW: u64 = 40;

#[derive(Debug, Clone, Serialize)]
pub struct ClaimAgreement {
    pub app_id: u32,
    pub matched: u64,
    /// No claim in the capture: the splitter no longer cuts it or the review changed. Counted,
    /// never scored against what sits at the old place.
    pub unjoined: u64,
    pub answered: u64,
    pub agreed: u64,
    pub declined: u64,
    pub polarity_answered: u64,
    pub polarity_agreed: u64,
    pub clear_answered: u64,
    pub clear_agreed: u64,
    pub contested_answered: u64,
    pub contested_agreed: u64,
    pub subjects: Vec<SubjectAgreement>,
    /// Subjects beyond each claim's first, over claims whose labels say what else they cover.
    pub beyond_the_first: Beyond,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, serde::Deserialize)]
pub struct Beyond {
    pub labelled: u64,
    pub read: u64,
    pub agreed: u64,
}

impl Beyond {
    #[must_use]
    #[expect(clippy::cast_precision_loss, reason = "label counts are small")]
    pub fn precision(&self) -> Option<f64> {
        (self.read > 0).then(|| self.agreed as f64 / self.read as f64)
    }

    #[must_use]
    #[expect(clippy::cast_precision_loss, reason = "label counts are small")]
    pub fn recall(&self) -> Option<f64> {
        (self.labelled > 0).then(|| self.agreed as f64 / self.labelled as f64)
    }
}

impl ClaimAgreement {
    #[must_use]
    #[expect(clippy::cast_precision_loss, reason = "label counts are small")]
    pub fn rate(&self) -> Option<f64> {
        (self.answered > 0).then(|| self.agreed as f64 / self.answered as f64)
    }

    #[must_use]
    #[expect(clippy::cast_precision_loss, reason = "label counts are small")]
    pub fn declined_share(&self) -> Option<f64> {
        (self.matched > 0).then(|| self.declined as f64 / self.matched as f64)
    }

    #[must_use]
    pub fn interval(&self) -> Option<(f64, f64)> {
        wilson(self.agreed, self.answered)
    }

    #[must_use]
    #[expect(clippy::cast_precision_loss, reason = "label counts are small")]
    pub fn polarity_rate(&self) -> Option<f64> {
        (self.polarity_answered > 0)
            .then(|| self.polarity_agreed as f64 / self.polarity_answered as f64)
    }

    /// Macro rather than weighted: a corpus is mostly `verdict`, and weighting by support would let
    /// one easy category carry the score.
    #[must_use]
    pub fn macro_f1(&self) -> Option<f64> {
        let scored: Vec<f64> = self
            .subjects
            .iter()
            .filter_map(SubjectAgreement::f1)
            .collect();
        #[expect(clippy::cast_precision_loss, reason = "at most a few dozen subjects")]
        (!scored.is_empty()).then(|| scored.iter().sum::<f64>() / scored.len() as f64)
    }

    fn subject(&self, id: &str) -> Option<&SubjectAgreement> {
        self.subjects.iter().find(|subject| subject.id == id)
    }

    /// `None` where too few are labelled for the figure to mean anything. Where the reader misses
    /// most of a subject the rate is a floor.
    #[must_use]
    pub fn found(&self, id: &str) -> Option<f64> {
        self.subject(id)
            .filter(|subject| subject.labelled >= ENOUGH_TO_JUDGE_A_ROW)
            .and_then(SubjectAgreement::recall)
    }

    #[must_use]
    #[expect(
        clippy::cast_precision_loss,
        reason = "claim counts are far below 2^53"
    )]
    pub fn corrected_share(&self, id: &str, claims: u64, of_claims: u64) -> Option<f64> {
        let subject = self
            .subject(id)
            .filter(|subject| subject.labelled >= ENOUGH_TO_CORRECT_A_ROW)?;
        let observed = (of_claims > 0).then(|| claims as f64 / of_claims as f64)?;
        subject.corrected(observed)
    }
}

/// Wilson rather than the normal interval, which misbehaves at small counts and returns bounds
/// outside zero to one.
#[must_use]
pub fn wilson(part: u64, whole: u64) -> Option<(f64, f64)> {
    const Z: f64 = 1.959_963_985;
    let hits = rate(part, whole)?;
    #[expect(
        clippy::cast_precision_loss,
        reason = "reference sets are a few hundred claims"
    )]
    let n = whole as f64;
    let denominator = Z.mul_add(Z / n, 1.0);
    let centre = hits + Z * Z / (2.0 * n);
    let spread = Z * (hits * (1.0 - hits) / n + Z * Z / (4.0 * n * n)).sqrt();
    Some((
        ((centre - spread) / denominator).max(0.0),
        ((centre + spread) / denominator).min(1.0),
    ))
}

#[expect(clippy::cast_precision_loss, reason = "counts are far below 2^53")]
fn rate(part: u64, whole: u64) -> Option<f64> {
    (whole > 0).then(|| part as f64 / whole as f64)
}

/// Adds counts rather than averaging rates, so a game of forty labelled claims does not weigh
/// as much as one of six hundred.
#[must_use]
pub fn pooled(games: &[ClaimAgreement]) -> ClaimAgreement {
    let mut total = ClaimAgreement {
        app_id: 0,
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
        subjects: SHEET
            .iter()
            .map(|category| SubjectAgreement {
                id: category.id,
                label: category.label,
                labelled: 0,
                read: 0,
                agreed: 0,
                seen: 0,
                mistaken_for: None,
            })
            .collect(),
        beyond_the_first: Beyond::default(),
    };

    for game in games {
        total.beyond_the_first.labelled += game.beyond_the_first.labelled;
        total.beyond_the_first.read += game.beyond_the_first.read;
        total.beyond_the_first.agreed += game.beyond_the_first.agreed;
        total.matched += game.matched;
        total.unjoined += game.unjoined;
        total.answered += game.answered;
        total.agreed += game.agreed;
        total.declined += game.declined;
        total.polarity_answered += game.polarity_answered;
        total.polarity_agreed += game.polarity_agreed;
        total.clear_answered += game.clear_answered;
        total.clear_agreed += game.clear_agreed;
        total.contested_answered += game.contested_answered;
        total.contested_agreed += game.contested_agreed;
        // By id, not position: a game scored against an older sheet has its subjects in another
        // order, and slots would file claims under the wrong name without anything failing.
        for from in &game.subjects {
            if let Some(into) = total
                .subjects
                .iter_mut()
                .find(|subject| subject.id == from.id)
            {
                into.labelled += from.labelled;
                into.read += from.read;
                into.agreed += from.agreed;
                into.seen += from.seen;
            }
        }
    }

    // `mistaken_for` stays empty: summed over games with different mixes of subjects it would
    // name whichever subject was commonest.
    total
}

type Placed<'a> = HashMap<(&'a str, u16), crate::claims::Span>;

/// A label names a span of its kept text, so it joins whichever claim of the current split
/// covers exactly that span. Labels no claim covers are left out, for the caller to count.
fn join_by_span<'a>(
    out_dir: &Path,
    app_id: u32,
    reference: &Path,
    labels: &'a [ClaimLabel],
) -> Result<Placed<'a>> {
    Ok(join_each_by_span(out_dir, app_id, reference, &[labels])?.remove(0))
}

/// Walks the capture and kept text once for several labellings of one game.
fn join_each_by_span<'a>(
    out_dir: &Path,
    app_id: u32,
    reference: &Path,
    labellings: &[&'a [ClaimLabel]],
) -> Result<Vec<Placed<'a>>> {
    let ids: std::collections::HashSet<String> = labellings
        .iter()
        .flat_map(|labels| labels.iter())
        .map(|label| label.review_id.clone())
        .collect();
    let capture = crate::claimset::spans_cut_now(out_dir, app_id, &ids)?;
    let kept =
        match crate::claimset::spans_cut_in(&crate::claimset::game_of(reference, app_id), &ids) {
            Ok(kept) => kept,
            Err(crate::Error::NoKeptText { .. }) => crate::claimset::CutSpans::new(),
            Err(other) => return Err(other),
        };

    Ok(labellings
        .iter()
        .map(|labels| {
            labels
                .iter()
                .filter_map(|label| {
                    let words = crate::claimset::claim_in_capture(&kept, &capture, label)?;
                    Some(((label.review_id.as_str(), label.index), words))
                })
                .collect()
        })
        .collect())
}

type Said = (Option<String>, String, crate::reader::Also);

fn readings_at(
    snapshot: &Path,
    wanted: &std::collections::HashSet<(&str, crate::claims::Span)>,
) -> Result<HashMap<(String, crate::claims::Span), Said>> {
    let mut read = HashMap::new();
    crate::read::for_each_full_reading(
        &snapshot.join("readings.parquet"),
        |id, at, subject, _, polarity, also| {
            if wanted.contains(&(id, at)) {
                read.insert(
                    (id.to_owned(), at),
                    (subject.map(ToOwned::to_owned), polarity.to_owned(), also),
                );
            }
        },
    )?;
    Ok(read)
}

/// None where the label comes from a sheet that asked for a single subject: its silence on the
/// others is not an answer. The reader's first subject counts when it is one of the label's
/// others, so a pair in opposite order agrees.
fn beyond_the_first(
    label: &ClaimLabel,
    truth: usize,
    subject: Option<&str>,
    also: crate::reader::Also,
) -> Option<Beyond> {
    let position = |id: &str| SHEET.iter().position(|category| category.id == id);
    let labelled: Vec<usize> = label
        .also
        .as_ref()?
        .iter()
        .filter_map(|other| position(&other.subject))
        .collect();
    let named: Vec<usize> = subject
        .and_then(position)
        .into_iter()
        .chain(also.iter().map(|(at, _)| at))
        .filter(|&at| at != truth)
        .collect();
    Some(Beyond {
        labelled: labelled.len() as u64,
        read: named.len() as u64,
        agreed: named.iter().filter(|at| labelled.contains(at)).count() as u64,
    })
}

/// # Errors
///
/// Fails if the labels or the readings are missing or unreadable.
pub fn agreement(out_dir: &Path, app_id: u32, reference: &Path) -> Result<ClaimAgreement> {
    agreement_in(out_dir, app_id, reference, None)
}

/// As [`agreement`], scoring only labels written in this Steam language.
///
/// # Errors
///
/// Fails if the labels or the readings are missing or unreadable.
pub fn agreement_in(
    out_dir: &Path,
    app_id: u32,
    reference: &Path,
    language: Option<&str>,
) -> Result<ClaimAgreement> {
    let mut labels: Vec<ClaimLabel> = serde_json::from_slice(
        &std::fs::read(reference.join("labels.json")).map_err(|error| {
            crate::Error::unless_missing(error, || crate::Error::NoReferenceSet {
                path: reference.join("labels.json"),
            })
        })?,
    )?;

    labels.retain(|label| language.is_none_or(|only| label.language == only));

    let snapshot = crate::embed::latest_snapshot(out_dir, app_id)?;
    let joined = join_by_span(out_dir, app_id, reference, &labels)?;
    let wanted: std::collections::HashSet<(&str, crate::claims::Span)> = labels
        .iter()
        .filter_map(|label| {
            let now = joined.get(&(label.review_id.as_str(), label.index))?;
            Some((label.review_id.as_str(), *now))
        })
        .collect();
    let read = readings_at(&snapshot, &wanted)?;

    let position = |id: &str| SHEET.iter().position(|category| category.id == id);
    let mut labelled = vec![0_u64; SHEET.len()];
    let mut said = vec![0_u64; SHEET.len()];
    let mut agreed_per = vec![0_u64; SHEET.len()];
    let mut confused: Vec<HashMap<usize, u64>> = vec![HashMap::new(); SHEET.len()];

    let mut found = ClaimAgreement {
        app_id,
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
        subjects: Vec::new(),
        beyond_the_first: Beyond::default(),
    };

    for label in &labels {
        let Some(&now) = joined.get(&(label.review_id.as_str(), label.index)) else {
            found.unjoined += 1;
            continue;
        };
        // No row covering those bytes is the same finding as a span that cannot be tidied: the
        // claim the label was written about is not one this build cuts, so nothing read it.
        // Counted rather than skipped, because a score over an unknown denominator is not one.
        let Some((subject, polarity, also)) = read.get(&(label.review_id.clone(), now)) else {
            found.unjoined += 1;
            continue;
        };
        found.matched += 1;
        let Some(truth) = position(&label.subject) else {
            continue;
        };
        labelled[truth] += 1;

        if let Some(beyond) = beyond_the_first(label, truth, subject.as_deref(), *also) {
            found.beyond_the_first.labelled += beyond.labelled;
            found.beyond_the_first.read += beyond.read;
            found.beyond_the_first.agreed += beyond.agreed;
        }

        let Some(guessed) = subject.as_deref().and_then(position) else {
            found.declined += 1;
            continue;
        };
        found.answered += 1;
        said[guessed] += 1;

        if guessed == truth {
            found.agreed += 1;
            agreed_per[truth] += 1;
        } else {
            *confused[truth].entry(guessed).or_default() += 1;
        }

        if label.ambiguous {
            found.contested_answered += 1;
            found.contested_agreed += u64::from(guessed == truth);
        } else {
            found.clear_answered += 1;
            found.clear_agreed += u64::from(guessed == truth);
        }

        found.polarity_answered += 1;
        found.polarity_agreed += u64::from(polarity == &label.polarity);
    }

    // Every labelled claim with a known subject, which is what a subject's false-positive rate
    // is measured over: the claims about anything else that the model could have filed here.
    let seen: u64 = labelled.iter().sum();
    found.subjects = SHEET
        .iter()
        .enumerate()
        .map(|(index, category)| SubjectAgreement {
            id: category.id,
            label: category.label,
            labelled: labelled[index],
            read: said[index],
            agreed: agreed_per[index],
            seen,
            // The subject it was taken for most often. Two taken for equally often: the one
            // listed first on the sheet, so the same data names the same one every time.
            mistaken_for: confused[index]
                .iter()
                .max_by_key(|(other, count)| (**count, std::cmp::Reverse(**other)))
                .and_then(|(other, count)| SHEET.get(*other).map(|named| (named.label, *count))),
        })
        .collect();

    Ok(found)
}

/// A figure pooled over games the model trained on is a recital, so nothing may report one
/// without saying which games it is over.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum Role {
    /// Never seen: neither trained on nor consulted when the threshold was chosen.
    HeldOut,
    /// Chose the threshold. Scoring on these flatters by however much the threshold overfits.
    Validation,
    Train,
}

impl Role {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::HeldOut => "held-out",
            Self::Validation => "validation",
            Self::Train => "train",
        }
    }
}

/// Share of games held back entirely, and share consulted only for the threshold. Both are
/// thresholds on a hash, so adding a game never moves another.
const HELD_OUT_SHARE: f64 = 0.2;
const VALIDATION_SHARE: f64 = 0.15;

/// A game's role comes from its own id and the split seed alone, matching the trainer's split,
/// so adding a game never reassigns another and the tool and trainer agree on the games seen.
#[must_use]
pub fn role(app_id: u32, seed: u64) -> Role {
    use sha2::{Digest as _, Sha256};

    let digest = Sha256::digest(format!("{seed}:{app_id}").as_bytes());
    let head = u64::from_be_bytes(digest[..8].try_into().unwrap_or_default());
    #[expect(
        clippy::cast_precision_loss,
        reason = "the top bits are what places a game; the low ones cannot move it a bucket"
    )]
    let at = head as f64 / 2.0_f64.powi(64);
    if at < HELD_OUT_SHARE {
        Role::HeldOut
    } else if at < HELD_OUT_SHARE + VALIDATION_SHARE {
        Role::Validation
    } else {
        Role::Train
    }
}

/// Changing it reassigns every game's role.
pub const SPLIT_SEED: u64 = 1;

/// A model cannot be more right than its labels: two labellers agree only so often, so what is left
/// to win is the difference.
///
/// Every count is over one set of claims: read twice, joined to a reading, and answered rather than
/// declined.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Ceiling {
    pub compared: u64,
    pub labellers_agreed: u64,
    pub model_agreed_where_they_did: u64,
    pub labellers_split: u64,
    pub model_matched_either: u64,
    pub model_agreed_with_first: u64,
    pub model_agreed_with_second: u64,
    pub settled_and_clear: u64,
    pub model_agreed_on_the_clear: u64,
}

impl Ceiling {
    /// As high as a model trained on one labeller can honestly be asked to score.
    #[must_use]
    #[expect(clippy::cast_precision_loss, reason = "label counts are small")]
    pub fn between_labellers(&self) -> Option<f64> {
        (self.compared > 0).then(|| self.labellers_agreed as f64 / self.compared as f64)
    }

    #[must_use]
    #[expect(clippy::cast_precision_loss, reason = "label counts are small")]
    pub fn against_the_settled(&self) -> Option<f64> {
        (self.labellers_agreed > 0)
            .then(|| self.model_agreed_where_they_did as f64 / self.labellers_agreed as f64)
    }

    /// Neither answer is wrong there, so this is a floor rather than a score.
    #[must_use]
    #[expect(clippy::cast_precision_loss, reason = "label counts are small")]
    pub fn where_they_split(&self) -> Option<f64> {
        (self.labellers_split > 0)
            .then(|| self.model_matched_either as f64 / self.labellers_split as f64)
    }

    #[must_use]
    pub fn interval(&self) -> Option<(f64, f64)> {
        wilson(self.model_agreed_where_they_did, self.labellers_agreed)
    }

    #[must_use]
    #[expect(clippy::cast_precision_loss, reason = "label counts are small")]
    pub fn on_the_clear(&self) -> Option<f64> {
        (self.settled_and_clear > 0)
            .then(|| self.model_agreed_on_the_clear as f64 / self.settled_and_clear as f64)
    }

    pub const fn extend(&mut self, other: &Self) {
        self.compared += other.compared;
        self.labellers_agreed += other.labellers_agreed;
        self.model_agreed_where_they_did += other.model_agreed_where_they_did;
        self.labellers_split += other.labellers_split;
        self.model_matched_either += other.model_matched_either;
        self.model_agreed_with_first += other.model_agreed_with_first;
        self.model_agreed_with_second += other.model_agreed_with_second;
        self.settled_and_clear += other.settled_and_clear;
        self.model_agreed_on_the_clear += other.model_agreed_on_the_clear;
    }
}

/// # Errors
///
/// Fails if either labelling, the readings, or the capture is missing or unreadable.
pub fn ceiling(out_dir: &Path, app_id: u32, reference: &Path) -> Result<Ceiling> {
    let read_labels = |path: std::path::PathBuf| -> Result<Vec<ClaimLabel>> {
        let bytes = std::fs::read(&path).map_err(|error| {
            crate::Error::unless_missing(error, || crate::Error::NoReferenceSet {
                path: path.clone(),
            })
        })?;
        Ok(serde_json::from_slice(&bytes)?)
    };
    let first = read_labels(reference.join("labels.json"))?;
    // Newest sheet first: a game read twice by one exercise and again by another has two second
    // opinions.
    let mut theirs: HashMap<(&str, crate::claims::Span), &ClaimLabel> = HashMap::new();
    let readings: Vec<Vec<ClaimLabel>> = crate::claimset::SECOND_LABELS
        .iter()
        .map(|reading| read_labels(reference.join(reading).join("labels.json")).unwrap_or_default())
        .collect();
    // Keyed by the claim this build reads each label at, so two readings that stored one claim
    // with different leading bytes still meet.
    let labellings: Vec<&[ClaimLabel]> = std::iter::once(first.as_slice())
        .chain(readings.iter().map(Vec::as_slice))
        .collect();
    let mut placed = join_each_by_span(out_dir, app_id, reference, &labellings)?.into_iter();
    let joined = placed.next().unwrap_or_default();
    for (reading, at) in readings.iter().zip(placed) {
        for label in reading {
            if let Some(&now) = at.get(&(label.review_id.as_str(), label.index)) {
                theirs
                    .entry((label.review_id.as_str(), now))
                    .or_insert(label);
            }
        }
    }

    let snapshot = crate::embed::latest_snapshot(out_dir, app_id)?;
    let wanted: std::collections::HashSet<(&str, crate::claims::Span)> = first
        .iter()
        .filter_map(|label| {
            let now = joined.get(&(label.review_id.as_str(), label.index))?;
            theirs
                .contains_key(&(label.review_id.as_str(), *now))
                .then_some((label.review_id.as_str(), *now))
        })
        .collect();
    let read = readings_at(&snapshot, &wanted)?;

    let mut found = Ceiling::default();
    for label in &first {
        let Some(&now) = joined.get(&(label.review_id.as_str(), label.index)) else {
            continue;
        };
        let Some(other) = theirs.get(&(label.review_id.as_str(), now)) else {
            continue;
        };
        // Only what the model answered: a declined claim is not a wrong answer, and counting
        // it as one would make abstention look like error, which is the whole point of it.
        let Some((Some(said), _, _)) = read.get(&(label.review_id.clone(), now)) else {
            continue;
        };
        found.compared += 1;
        found.model_agreed_with_first += u64::from(said == &label.subject);
        found.model_agreed_with_second += u64::from(said == &other.subject);

        if label.subject == other.subject {
            found.labellers_agreed += 1;
            found.model_agreed_where_they_did += u64::from(said == &label.subject);
            if !label.ambiguous && !other.ambiguous {
                found.settled_and_clear += 1;
                found.model_agreed_on_the_clear += u64::from(said == &label.subject);
            }
        } else {
            found.labellers_split += 1;
            found.model_matched_either +=
                u64::from(said == &label.subject || said == &other.subject);
        }
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn subject(labelled: u64, read: u64, agreed: u64) -> SubjectAgreement {
        SubjectAgreement {
            id: "gameplay",
            label: "Gameplay",
            labelled,
            read,
            agreed,
            seen: labelled * 5,
            mistaken_for: None,
        }
    }

    /// If this fails, the tool and the trainer disagree about which games the model has seen.
    #[test]
    fn the_tool_places_a_game_where_the_trainer_places_it() {
        for app_id in [
            214_490, 620_980, 774_361, 1_057_090, 1_274_570, 1_466_860, 1_809_540, 2_881_650,
        ] {
            assert_eq!(
                role(app_id, SPLIT_SEED),
                Role::HeldOut,
                "{app_id} is held out"
            );
        }
        for app_id in [275_850, 1_295_660, 1_465_360, 1_601_580] {
            assert_eq!(
                role(app_id, SPLIT_SEED),
                Role::Validation,
                "{app_id} validates"
            );
        }
        for app_id in [228_380, 245_170, 296_970, 1_062_090, 3_551_340] {
            assert_eq!(role(app_id, SPLIT_SEED), Role::Train, "{app_id} trains");
        }
    }

    #[test]
    fn a_rate_is_corrected_by_the_errors_the_model_is_measured_to_make() {
        // A hundred labelled about gameplay of five hundred seen. The model found seventy of
        // them and filed forty claims about other things here too, so it reads gameplay at
        // 22% of claims when the truth is 20%. Sensitivity 0.7, false positives 0.1.
        let scored = SubjectAgreement {
            id: "gameplay",
            label: "Gameplay",
            labelled: 100,
            read: 110,
            agreed: 70,
            seen: 500,
            mistaken_for: None,
        };
        let corrected = scored.corrected(0.22).expect("a gap of 0.6 is correctable");
        assert!(
            (corrected - 0.2).abs() < 1e-9,
            "(0.22 - 0.1) / (0.7 - 0.1) is the true rate, got {corrected}"
        );
    }

    #[test]
    fn a_subject_the_model_cannot_find_gets_no_corrected_rate_rather_than_a_wild_one() {
        // Finds it in 12% of claims about it and files 10% of everything else here: barely
        // better than chance. Dividing by the 0.02 gap would turn 0.11 observed into 50%.
        let scored = SubjectAgreement {
            id: "gameplay",
            label: "Gameplay",
            labelled: 100,
            read: 52,
            agreed: 12,
            seen: 500,
            mistaken_for: None,
        };
        assert_eq!(scored.corrected(0.11), None);
    }

    #[test]
    fn a_corrected_rate_stays_a_rate() {
        // Observed below the false-positive rate, which a small corpus can produce by chance.
        // The arithmetic says negative. A rate cannot be.
        let scored = subject(100, 90, 80);
        assert_eq!(scored.corrected(0.0), Some(0.0));
        assert_eq!(scored.corrected(1.0), Some(1.0));
    }

    #[test]
    fn a_subject_nobody_labelled_scores_nothing_rather_than_perfectly() {
        let empty = subject(0, 0, 0);
        assert_eq!(empty.recall(), None);
        assert_eq!(empty.f1(), None);
    }

    #[test]
    fn precision_and_recall_are_the_two_ways_of_being_wrong() {
        // Twenty labelled, the model said forty, thirty of which were something else.
        let eager = subject(20, 40, 10);
        assert!((eager.precision().unwrap() - 0.25).abs() < 1e-9);
        assert!((eager.recall().unwrap() - 0.5).abs() < 1e-9);
        assert!((eager.f1().unwrap() - 1.0 / 3.0).abs() < 1e-9);
    }

    #[test]
    fn declining_is_neither_agreement_nor_disagreement() {
        let found = ClaimAgreement {
            app_id: 1,
            matched: 100,
            unjoined: 0,
            answered: 60,
            agreed: 45,
            declined: 40,
            polarity_answered: 60,
            polarity_agreed: 48,
            clear_answered: 50,
            clear_agreed: 40,
            contested_answered: 10,
            contested_agreed: 5,
            subjects: Vec::new(),
            beyond_the_first: Beyond::default(),
        };
        assert!((found.rate().unwrap() - 0.75).abs() < 1e-9);
        assert!(
            (found.declined_share().unwrap() - 0.4).abs() < 1e-9,
            "a score that hides what it refused to answer is not a score"
        );
    }

    #[test]
    fn a_rate_from_few_claims_admits_how_wide_it_is() {
        let (low, high) = wilson(9, 10).expect("ten claims is a proportion");
        assert!(low > 0.55 && low < 0.60, "lower bound was {low}");
        assert!(high > 0.97 && high < 0.99, "upper bound was {high}");

        let (tight_low, tight_high) = wilson(900, 1000).expect("a thousand claims too");
        assert!(
            tight_high - tight_low < high - low,
            "a hundred times the claims must narrow the range"
        );
    }

    #[test]
    fn an_interval_never_leaves_zero_to_one() {
        let (low, high) = wilson(0, 5).expect("nothing agreed is still a proportion");
        assert!(low >= 0.0 && high <= 1.0);
        let (low, high) = wilson(5, 5).expect("everything agreed too");
        assert!(low >= 0.0 && high <= 1.0);
    }

    #[test]
    fn nothing_measured_has_no_interval_rather_than_a_wide_one() {
        assert_eq!(wilson(0, 0), None);
    }

    #[test]
    fn pooling_adds_the_claims_rather_than_averaging_the_rates() {
        let small = ClaimAgreement {
            app_id: 1,
            matched: 10,
            unjoined: 0,
            answered: 10,
            agreed: 10,
            declined: 0,
            polarity_answered: 10,
            polarity_agreed: 10,
            clear_answered: 10,
            clear_agreed: 10,
            contested_answered: 0,
            contested_agreed: 0,
            subjects: vec![subject(10, 10, 10)],
            beyond_the_first: Beyond {
                labelled: 4,
                read: 2,
                agreed: 2,
            },
        };
        let large = ClaimAgreement {
            app_id: 2,
            matched: 990,
            unjoined: 0,
            answered: 990,
            agreed: 495,
            declined: 0,
            polarity_answered: 990,
            polarity_agreed: 495,
            clear_answered: 990,
            clear_agreed: 495,
            contested_answered: 0,
            contested_agreed: 0,
            subjects: vec![subject(990, 990, 495)],
            beyond_the_first: Beyond {
                labelled: 6,
                read: 8,
                agreed: 4,
            },
        };

        let both = pooled(&[small, large]);
        let rate = both.rate().expect("a thousand answered claims");
        assert!(
            (rate - 0.505).abs() < 1e-9,
            "pooling gave {rate}; averaging the two games' rates would have given 0.75, which \
             is a game of ten claims outvoting one of nine hundred and ninety"
        );
        assert_eq!(
            both.beyond_the_first,
            Beyond {
                labelled: 10,
                read: 10,
                agreed: 6,
            }
        );
        assert!((both.beyond_the_first.recall().unwrap() - 0.6).abs() < 1e-9);
    }

    #[test]
    fn pooling_nothing_is_empty_rather_than_a_panic() {
        let none = pooled(&[]);
        assert_eq!(none.rate(), None);
        assert_eq!(none.declined_share(), None);
        assert_eq!(none.subjects.len(), SHEET.len());
    }

    #[test]
    fn pooling_finds_a_subject_by_name_wherever_it_sits() {
        let last = SHEET.last().expect("the sheet is not empty");
        let odd = ClaimAgreement {
            app_id: 3,
            matched: 4,
            unjoined: 0,
            answered: 4,
            agreed: 3,
            declined: 0,
            polarity_answered: 4,
            polarity_agreed: 4,
            clear_answered: 4,
            clear_agreed: 3,
            contested_answered: 0,
            contested_agreed: 0,
            subjects: vec![SubjectAgreement {
                id: last.id,
                label: last.label,
                labelled: 4,
                read: 4,
                agreed: 3,
                seen: 4,
                mistaken_for: None,
            }],
            beyond_the_first: Beyond::default(),
        };

        let both = pooled(&[odd]);
        let landed = both
            .subjects
            .iter()
            .find(|subject| subject.id == last.id)
            .expect("the sheet has this subject");
        assert_eq!(
            (landed.labelled, landed.agreed),
            (4, 3),
            "a subject given on its own must land under its own name, not in the first slot"
        );
        assert!(
            both.subjects
                .iter()
                .filter(|subject| subject.id != last.id)
                .all(|subject| subject.labelled == 0),
            "and nowhere else"
        );
    }

    fn game(subjects: Vec<SubjectAgreement>) -> ClaimAgreement {
        ClaimAgreement {
            app_id: 1,
            matched: 50,
            unjoined: 0,
            answered: 40,
            agreed: 30,
            declined: 10,
            polarity_answered: 40,
            polarity_agreed: 32,
            clear_answered: 30,
            clear_agreed: 25,
            contested_answered: 10,
            contested_agreed: 5,
            subjects,
            beyond_the_first: Beyond::default(),
        }
    }

    #[test]
    fn a_subject_is_judged_and_corrected_only_where_enough_of_it_is_labelled() {
        let labelled = |labelled| SubjectAgreement {
            seen: 500,
            ..subject(labelled, labelled, labelled * 7 / 10)
        };
        let judged = game(vec![labelled(ENOUGH_TO_JUDGE_A_ROW)]);
        assert_eq!(judged.found("gameplay"), Some(0.7));
        assert_eq!(judged.found("story"), None, "a subject nobody labelled");
        let thin = game(vec![labelled(ENOUGH_TO_JUDGE_A_ROW - 1)]);
        assert_eq!(thin.found("gameplay"), None);

        // Seventy found of a hundred, and a tenth of the four hundred about anything else filed
        // here: 22% observed is 20% corrected, as above.
        let corrected = |labelled| {
            game(vec![SubjectAgreement {
                id: "gameplay",
                label: "Gameplay",
                labelled,
                read: labelled * 7 / 10 + (500 - labelled) / 10,
                agreed: labelled * 7 / 10,
                seen: 500,
                mistaken_for: None,
            }])
        };
        let enough = corrected(100);
        let share = enough.corrected_share("gameplay", 22, 100).unwrap();
        assert!((share - 0.2).abs() < 1e-9, "got {share}");
        assert_eq!(enough.corrected_share("gameplay", 22, 0), None);
        assert_eq!(enough.corrected_share("story", 22, 100), None);
        assert!(
            corrected(ENOUGH_TO_CORRECT_A_ROW)
                .corrected_share("gameplay", 22, 100)
                .is_some()
        );
        assert_eq!(
            corrected(ENOUGH_TO_CORRECT_A_ROW - 1).corrected_share("gameplay", 22, 100),
            None
        );
    }

    #[test]
    fn a_game_reports_its_polarity_rate_and_the_interval_of_its_agreement() {
        let found = game(Vec::new());
        assert!((found.polarity_rate().unwrap() - 0.8).abs() < 1e-9);
        assert_eq!(found.interval(), wilson(30, 40));
        let silent = ClaimAgreement {
            polarity_answered: 0,
            polarity_agreed: 0,
            ..game(Vec::new())
        };
        assert_eq!(silent.polarity_rate(), None);
    }

    #[test]
    fn macro_f1_is_the_plain_mean_over_the_subjects_somebody_labelled() {
        // F1s of 1/3, 1 and 0, the last labelled and never found, and a subject with no labels,
        // which has no F1 to count.
        let found = game(vec![
            subject(20, 40, 10),
            subject(10, 10, 10),
            subject(6, 0, 0),
            subject(0, 5, 0),
        ]);
        let expected = (1.0 / 3.0 + 1.0) / 3.0;
        assert!((found.macro_f1().unwrap() - expected).abs() < 1e-9);
        assert_eq!(game(vec![subject(0, 5, 0)]).macro_f1(), None);
    }

    #[test]
    fn sensitivity_and_the_rates_beyond_the_first_subject_need_something_to_divide_by() {
        assert!((subject(20, 40, 10).sensitivity().unwrap() - 0.5).abs() < 1e-9);
        assert_eq!(subject(0, 4, 0).sensitivity(), None);
        let beyond = Beyond {
            labelled: 0,
            read: 4,
            agreed: 1,
        };
        assert!((beyond.precision().unwrap() - 0.25).abs() < 1e-9);
        assert_eq!(beyond.recall(), None);
        let unread = Beyond {
            labelled: 2,
            read: 0,
            agreed: 0,
        };
        assert_eq!(unread.precision(), None);
        assert!(unread.recall().unwrap().abs() < f64::EPSILON);
    }

    #[test]
    fn pooling_adds_what_each_game_declined() {
        let both = pooled(&[game(Vec::new()), game(Vec::new())]);
        assert_eq!((both.matched, both.declined), (100, 20));
        assert!((both.declined_share().unwrap() - 0.2).abs() < 1e-9);
    }

    #[test]
    fn a_role_is_written_as_the_trainer_writes_it() {
        assert_eq!(Role::HeldOut.as_str(), "held-out");
        assert_eq!(Role::Validation.as_str(), "validation");
        assert_eq!(Role::Train.as_str(), "train");
    }

    #[test]
    fn ceilings_add_every_count_and_take_their_interval_from_the_settled_claims() {
        let one = Ceiling {
            compared: 10,
            labellers_agreed: 8,
            model_agreed_where_they_did: 6,
            labellers_split: 3,
            model_matched_either: 1,
            model_agreed_with_first: 7,
            model_agreed_with_second: 5,
            settled_and_clear: 4,
            model_agreed_on_the_clear: 3,
        };
        let mut both = one.clone();
        both.extend(&one);
        assert_eq!(
            [
                both.compared,
                both.labellers_agreed,
                both.model_agreed_where_they_did,
                both.labellers_split,
                both.model_matched_either,
                both.model_agreed_with_first,
                both.model_agreed_with_second,
                both.settled_and_clear,
                both.model_agreed_on_the_clear,
            ],
            [20, 16, 12, 6, 2, 14, 10, 8, 6]
        );
        assert_eq!(both.interval(), wilson(12, 16));
        assert_eq!(Ceiling::default().interval(), None);
    }

    #[test]
    fn a_ceiling_over_no_claims_has_no_rates_rather_than_undefined_ones() {
        let none = Ceiling::default();
        assert_eq!(
            [
                none.between_labellers(),
                none.against_the_settled(),
                none.where_they_split(),
                none.on_the_clear()
            ],
            [None; 4]
        );
    }

    #[test]
    fn pooling_adds_every_count_of_every_game() {
        let one = |scale: u64| ClaimAgreement {
            app_id: 1,
            matched: 20 * scale,
            unjoined: 3 * scale,
            answered: 15 * scale,
            agreed: 11 * scale,
            declined: 5 * scale,
            polarity_answered: 14 * scale,
            polarity_agreed: 9 * scale,
            clear_answered: 12 * scale,
            clear_agreed: 8 * scale,
            contested_answered: 3 * scale,
            contested_agreed: 2 * scale,
            subjects: vec![SubjectAgreement {
                seen: 20 * scale,
                ..subject(6 * scale, 7 * scale, 4 * scale)
            }],
            beyond_the_first: Beyond::default(),
        };
        let both = pooled(&[one(2), one(3)]);
        assert_eq!(
            [
                both.matched,
                both.unjoined,
                both.answered,
                both.agreed,
                both.declined,
                both.polarity_answered,
                both.polarity_agreed,
                both.clear_answered,
                both.clear_agreed,
                both.contested_answered,
                both.contested_agreed,
            ],
            [100, 15, 75, 55, 25, 70, 45, 60, 40, 15, 10]
        );
        let gameplay = both.subjects.iter().find(|s| s.id == "gameplay").unwrap();
        assert_eq!(
            (
                gameplay.labelled,
                gameplay.read,
                gameplay.agreed,
                gameplay.seen
            ),
            (30, 35, 20, 100)
        );
    }

    #[test]
    fn a_subject_scores_only_what_it_has_something_to_divide_by() {
        let never_read = subject(4, 0, 0);
        assert_eq!(never_read.precision(), None);
        assert_eq!(
            never_read.f1(),
            Some(0.0),
            "labelled and never found scores 0"
        );
        let never_right = subject(4, 3, 0);
        assert_eq!(never_right.precision(), Some(0.0));
        assert_eq!(
            never_right.f1(),
            Some(0.0),
            "labelled and never right scores 0"
        );
        assert!((subject(4, 4, 2).f1().unwrap() - 0.5).abs() < 1e-9);
        let everything_labelled_here = SubjectAgreement {
            seen: 4,
            ..subject(4, 4, 2)
        };
        assert_eq!(everything_labelled_here.false_positive_rate(), None);
        let some_elsewhere = SubjectAgreement {
            seen: 10,
            ..subject(4, 5, 2)
        };
        assert!((some_elsewhere.false_positive_rate().unwrap() - 0.5).abs() < 1e-9);
    }

    fn label(
        review: &str,
        index: u16,
        (start, end): (u32, u32),
        subject: &str,
        polarity: &str,
        ambiguous: bool,
    ) -> ClaimLabel {
        ClaimLabel {
            review_id: review.to_owned(),
            index,
            app_id: 1,
            language: "english".to_owned(),
            subset: "random".to_owned(),
            start,
            end,
            taxonomy: String::new(),
            produced_by: "a test".to_owned(),
            subject: subject.to_owned(),
            polarity: polarity.to_owned(),
            ironic: false,
            confidence: "high".to_owned(),
            ambiguous,
            split_wrong: false,
            also: None,
        }
    }

    fn write_labels(dir: &Path, labels: &[ClaimLabel]) {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join("labels.json"), serde_json::to_vec(labels).unwrap()).unwrap();
    }

    #[test]
    fn a_games_readings_are_scored_against_its_labels_claim_by_claim() {
        let out = crate::tempdir::Dir::new();
        crate::read::tests::read_corpus_of(out.path(), 1);
        let reference = out.path().join("reference");
        let mut story = label("2", 0, (0, 22), "story", "praise", false);
        story.also = Some(vec![
            crate::claimset::Also {
                subject: "controls".to_owned(),
                polarity: "complaint".to_owned(),
            },
            crate::claimset::Also {
                subject: "audio".to_owned(),
                polarity: "praise".to_owned(),
            },
        ]);
        write_labels(
            &reference,
            &[
                label("1", 0, (0, 16), "bugs", "complaint", false),
                label("1", 1, (17, 37), "audio", "complaint", true),
                story,
                label("2", 1, (23, 35), "verdict", "praise", false),
                label("3", 0, (0, 16), "performance", "complaint", false),
                label("6", 1, (17, 37), "bugs", "praise", false),
                // A span no claim of this cut covers, a review the capture lacks, and a subject
                // the sheet does not have.
                label("7", 0, (4, 9), "audio", "praise", false),
                label("9", 0, (0, 5), "audio", "praise", false),
                label("4", 0, (0, 6), "weather", "neutral", false),
            ],
        );

        let found = agreement(out.path(), 1, &reference).unwrap();
        assert_eq!((found.matched, found.unjoined), (7, 2));
        assert_eq!((found.answered, found.agreed, found.declined), (5, 4, 1));
        assert_eq!((found.contested_answered, found.contested_agreed), (1, 1));
        assert_eq!((found.clear_answered, found.clear_agreed), (4, 3));
        assert_eq!((found.polarity_answered, found.polarity_agreed), (5, 4));
        assert_eq!(
            found.beyond_the_first,
            Beyond {
                labelled: 2,
                read: 1,
                agreed: 1
            }
        );
        let row = |id: &str| found.subjects.iter().find(|s| s.id == id).unwrap();
        let counts = |id: &str| {
            let one = row(id);
            (one.labelled, one.read, one.agreed, one.seen)
        };
        assert_eq!(counts("bugs"), (2, 3, 2, 6));
        assert_eq!(counts("audio"), (1, 1, 1, 6));
        assert_eq!(counts("story"), (1, 1, 1, 6));
        assert_eq!(counts("verdict"), (1, 0, 0, 6));
        assert_eq!(counts("performance"), (1, 0, 0, 6));
        assert_eq!(
            row("performance").mistaken_for,
            Some(("Bugs and crashes", 1))
        );
        assert_eq!(row("bugs").mistaken_for, None);
    }

    #[test]
    fn a_language_scores_only_the_labels_in_it() {
        let out = crate::tempdir::Dir::new();
        let snapshot = crate::read::tests::read_corpus_of(out.path(), 1);
        crate::read::tests::write_readings(
            &snapshot.join("readings.parquet"),
            &[(
                "1",
                "Bugs everywhere.",
                (0, 16),
                Some("bugs"),
                "complaint",
                None,
            )],
        );
        let reference = out.path().join("reference");
        write_labels(
            &reference,
            &[
                label("1", 0, (0, 16), "bugs", "complaint", false),
                ClaimLabel {
                    language: "russian".to_owned(),
                    ..label("1", 1, (17, 37), "audio", "complaint", false)
                },
            ],
        );

        let found = agreement_in(out.path(), 1, &reference, Some("english")).unwrap();
        assert_eq!((found.matched, found.unjoined), (1, 0));
        assert_eq!((found.answered, found.agreed), (1, 1));
    }

    #[test]
    fn a_claim_the_readings_hold_no_row_for_is_counted_unjoined() {
        let out = crate::tempdir::Dir::new();
        let snapshot = crate::read::tests::read_corpus_of(out.path(), 1);
        crate::read::tests::write_readings(
            &snapshot.join("readings.parquet"),
            &[(
                "1",
                "Bugs everywhere.",
                (0, 16),
                Some("bugs"),
                "complaint",
                None,
            )],
        );
        let reference = out.path().join("reference");
        write_labels(
            &reference,
            &[
                label("1", 0, (0, 16), "bugs", "complaint", false),
                label("1", 1, (17, 37), "audio", "complaint", false),
            ],
        );

        let found = agreement(out.path(), 1, &reference).unwrap();
        assert_eq!((found.matched, found.unjoined), (1, 1));
        assert_eq!((found.answered, found.agreed), (1, 1));
    }

    #[test]
    fn a_label_is_scored_against_the_reading_of_its_words_in_an_edited_capture() {
        let out = crate::tempdir::Dir::new();
        crate::read::tests::read_corpus_of(out.path(), 1);
        let reference = out.path().join("reference");
        // Review 1 was kept with "Dropped later. " in front, which the capture no longer holds,
        // so every byte the labels count is 15 further on than in the capture.
        crate::claimset::keep_reviews(
            &reference,
            [crate::claimset::KeptReview {
                review_id: "1".to_owned(),
                language: "english".to_owned(),
                text: "Dropped later. Bugs everywhere. The music is lovely.".to_owned(),
            }],
        )
        .unwrap();
        let labels = [
            label("1", 0, (15, 31), "bugs", "complaint", false),
            label("1", 1, (32, 52), "audio", "complaint", true),
        ];
        write_labels(&reference, &labels);

        let ids = std::collections::HashSet::from(["1".to_owned()]);
        let capture = crate::claimset::spans_cut_now(out.path(), 1, &ids).unwrap();
        for one in &labels {
            assert_eq!(
                crate::claimset::cut_at(&capture, one),
                None,
                "the bytes of the kept text hold no claim of the capture"
            );
        }

        let found = agreement(out.path(), 1, &reference).unwrap();
        assert_eq!((found.matched, found.unjoined), (2, 0));
        assert_eq!((found.answered, found.agreed), (2, 2));
    }

    #[test]
    fn a_subject_mistaken_for_two_others_equally_often_names_the_same_one_every_time() {
        let out = crate::tempdir::Dir::new();
        crate::read::tests::read_corpus_of(out.path(), 1);
        let reference = out.path().join("reference");
        // The corpus reads the first of these as audio and the second as bugs.
        write_labels(
            &reference,
            &[
                label("1", 1, (17, 37), "performance", "complaint", false),
                label("3", 0, (0, 16), "performance", "complaint", false),
            ],
        );

        // Each call builds its maps afresh, and std seeds every new map differently.
        let named: std::collections::BTreeSet<Option<(&str, u64)>> = std::iter::repeat_with(|| {
            agreement(out.path(), 1, &reference)
                .unwrap()
                .subjects
                .iter()
                .find(|subject| subject.id == "performance")
                .unwrap()
                .mistaken_for
        })
        .take(32)
        .collect();
        assert_eq!(named.len(), 1, "{named:?}");
    }

    #[test]
    fn a_claim_two_labellers_read_is_scored_against_what_each_of_them_said() {
        let out = crate::tempdir::Dir::new();
        crate::read::tests::read_corpus_of(out.path(), 1);
        let reference = out.path().join("reference");
        let both = |review, index, span, first: &str, second: &str, ambiguous: (bool, bool)| {
            (
                label(review, index, span, first, "praise", ambiguous.0),
                label(review, index, span, second, "praise", ambiguous.1),
            )
        };
        let pairs = [
            both("1", 0, (0, 16), "bugs", "bugs", (false, false)),
            both("1", 1, (17, 37), "audio", "audio", (true, false)),
            both("2", 0, (0, 22), "story", "story", (false, false)),
            both("3", 0, (0, 16), "performance", "bugs", (false, false)),
            both("6", 1, (17, 37), "bugs", "gameplay", (false, false)),
            both("6", 0, (0, 16), "story", "story", (false, true)),
            // Declined by the model, so in nobody's figure.
            both("2", 1, (23, 35), "verdict", "verdict", (false, false)),
        ];
        let (first, second): (Vec<ClaimLabel>, Vec<ClaimLabel>) = pairs.into_iter().unzip();
        let mut first = first;
        first.push(label("7", 0, (0, 17), "audio", "praise", false));
        write_labels(&reference, &first);
        write_labels(&reference.join(crate::claimset::SECOND_LABELS[0]), &second);

        let found = ceiling(out.path(), 1, &reference).unwrap();
        assert_eq!(
            [
                found.compared,
                found.labellers_agreed,
                found.model_agreed_where_they_did,
                found.labellers_split,
                found.model_matched_either,
                found.model_agreed_with_first,
                found.model_agreed_with_second,
                found.settled_and_clear,
                found.model_agreed_on_the_clear,
            ],
            [6, 4, 3, 2, 2, 4, 4, 2, 2]
        );
    }

    #[test]
    fn a_second_answer_is_scored_by_the_bytes_its_label_names() {
        let out = crate::tempdir::Dir::new();
        crate::read::tests::read_corpus_of(out.path(), 1);
        let reference = out.path().join("reference");
        let both = |review, index, span, first: &str, second: &str, ambiguous: (bool, bool)| {
            (
                label(review, index, span, first, "praise", ambiguous.0),
                ClaimLabel {
                    index: index + 1,
                    ..label(review, index, span, second, "praise", ambiguous.1)
                },
            )
        };
        let pairs = [
            both("1", 0, (0, 16), "bugs", "bugs", (false, false)),
            both("1", 1, (17, 37), "audio", "audio", (true, false)),
            both("2", 0, (0, 22), "story", "story", (false, false)),
            both("3", 0, (0, 16), "performance", "bugs", (false, false)),
            both("6", 1, (17, 37), "bugs", "gameplay", (false, false)),
            both("6", 0, (0, 16), "story", "story", (false, true)),
            both("2", 1, (23, 35), "verdict", "verdict", (false, false)),
        ];
        let (first, second): (Vec<ClaimLabel>, Vec<ClaimLabel>) = pairs.into_iter().unzip();
        write_labels(&reference, &first);
        write_labels(&reference.join(crate::claimset::SECOND_LABELS[0]), &second);

        let found = ceiling(out.path(), 1, &reference).unwrap();
        assert_eq!(
            [
                found.compared,
                found.labellers_agreed,
                found.model_agreed_where_they_did,
                found.labellers_split,
                found.model_matched_either,
                found.model_agreed_with_first,
                found.model_agreed_with_second,
                found.settled_and_clear,
                found.model_agreed_on_the_clear,
            ],
            [6, 4, 3, 2, 2, 4, 4, 2, 2]
        );
    }

    #[test]
    fn a_second_answer_stored_with_other_leading_bytes_is_scored_for_the_same_claim() {
        let out = crate::tempdir::Dir::new();
        crate::read::tests::read_corpus_of(out.path(), 1);
        let reference = out.path().join("reference");
        write_labels(
            &reference,
            &[label("1", 1, (17, 37), "audio", "praise", false)],
        );
        // The second reading stored the claim from the space in front of its words.
        write_labels(
            &reference.join(crate::claimset::SECOND_LABELS[0]),
            &[label("1", 1, (16, 37), "bugs", "praise", false)],
        );

        let found = ceiling(out.path(), 1, &reference).unwrap();
        assert_eq!((found.compared, found.labellers_split), (1, 1));
    }
}
