//! Two labellers on the same claims, and how far apart they are.
//!
//! Raw agreement is not enough on its own, since most claims share one subject and habit alone
//! would agree often: Cohen's kappa subtracts that. Fields are reported apart because they fail
//! differently, and `ambiguous` is a judgement about the taxonomy.

use std::{
    cmp::Reverse,
    collections::{BTreeMap, HashMap},
};

use serde::Serialize;

use crate::{Result, claimset::ClaimLabel};

#[derive(Debug, Clone, Serialize)]
pub struct FieldAgreement {
    pub field: &'static str,
    pub compared: u64,
    pub agreed: u64,
    /// Agreement beyond chance. Below zero means less agreement than two labellers drawing at
    /// random from their own distributions.
    pub kappa: Option<f64>,
    pub commonest_split: Option<(String, String, u64)>,
}

impl FieldAgreement {
    #[must_use]
    #[expect(clippy::cast_precision_loss, reason = "label counts are small")]
    pub fn rate(&self) -> Option<f64> {
        (self.compared > 0).then(|| self.agreed as f64 / self.compared as f64)
    }

    #[must_use]
    pub fn interval(&self) -> Option<(f64, f64)> {
        crate::measure::wilson(self.agreed, self.compared)
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Reliability {
    /// Claims both labellers judged. A claim only one reached is counted in `only_first` or
    /// `only_second`, never scored.
    pub overlap: u64,
    pub only_first: u64,
    pub only_second: u64,
    pub fields: Vec<FieldAgreement>,
    pub contested: Contested,
}

impl Reliability {
    #[must_use]
    pub fn subject(&self) -> Option<&FieldAgreement> {
        self.fields.iter().find(|field| field.field == "subject")
    }
}

#[derive(Debug, Clone, Default)]
pub struct Paired {
    pub both: Vec<(ClaimLabel, ClaimLabel)>,
    pub only_first: u64,
    pub only_second: u64,
}

impl Paired {
    /// Pools by adding claims, not averaging games, so a game with few claims weighs less than one
    /// with many.
    pub fn extend(&mut self, other: Self) {
        self.both.extend(other.both);
        self.only_first += other.only_first;
        self.only_second += other.only_second;
    }
}

/// # Errors
///
/// Fails if either file is missing or is not a list of labels.
pub fn paired(first: &std::path::Path, second: &std::path::Path) -> Result<Paired> {
    paired_in(first, second, None)
}

/// As [`paired`], counting only labels written in this Steam language, on both sides.
///
/// # Errors
///
/// Fails if either file is missing or is not a list of labels.
pub fn paired_in(
    first: &std::path::Path,
    second: &std::path::Path,
    language: Option<&str>,
) -> Result<Paired> {
    let read = |path: &std::path::Path| -> Result<Vec<ClaimLabel>> {
        let bytes = std::fs::read(path).map_err(|error| {
            crate::Error::unless_missing(error, || crate::Error::NoReferenceSet {
                path: path.to_path_buf(),
            })
        })?;
        let mut labels: Vec<ClaimLabel> = serde_json::from_slice(&bytes)?;
        labels.retain(|label| language.is_none_or(|only| label.language == only));
        Ok(labels)
    };

    let (left, right) = (read(first)?, read(second)?);
    let mut theirs: HashMap<(String, crate::claims::Span), ClaimLabel> = right
        .into_iter()
        .map(|label| {
            let (review, span) = label.bytes_named();
            ((review.to_owned(), span), label)
        })
        .collect();

    let mut found = Paired::default();
    for label in left {
        let (review, span) = label.bytes_named();
        match theirs.remove(&(review.to_owned(), span)) {
            Some(other) => found.both.push((label, other)),
            None => found.only_first += 1,
        }
    }
    found.only_second = theirs.len() as u64;
    Ok(found)
}

/// # Errors
///
/// Fails if either file is missing or is not a list of labels.
pub fn compare(first: &std::path::Path, second: &std::path::Path) -> Result<Reliability> {
    Ok(over(&paired(first, second)?))
}

type Field = (&'static str, fn(&ClaimLabel) -> String);

#[must_use]
pub fn over(paired: &Paired) -> Reliability {
    let pairs: Vec<(&ClaimLabel, &ClaimLabel)> = paired.both.iter().map(|(a, b)| (a, b)).collect();
    let fields: [Field; 6] = [
        ("subject", |label| label.subject.clone()),
        ("polarity", |label| label.polarity.clone()),
        ("ironic", |label| label.ironic.to_string()),
        ("ambiguous", |label| label.ambiguous.to_string()),
        ("split_wrong", |label| label.split_wrong.to_string()),
        ("confidence", |label| label.confidence.clone()),
    ];

    Reliability {
        overlap: pairs.len() as u64,
        only_first: paired.only_first,
        only_second: paired.only_second,
        fields: fields
            .iter()
            .map(|(name, of)| score(name, &pairs, *of))
            .collect(),
        contested: Contested::over(&pairs),
    }
}

/// Whether `ambiguous` means what the sheet says: if so, a claim neither labeller flagged is one
/// the rules settle, and its subject should almost always agree.
///
/// If not, the reports cannot read the field as they do.
#[derive(Debug, Clone, Serialize)]
pub struct Contested {
    pub first_share: Option<f64>,
    pub second_share: Option<f64>,
    /// Claims neither labeller called contested, and how often they agreed on the subject.
    pub clear: u64,
    pub clear_agreed: u64,
    /// Claims either labeller called contested, and the same.
    pub flagged: u64,
    pub flagged_agreed: u64,
}

impl Contested {
    #[expect(clippy::cast_precision_loss, reason = "label counts are small")]
    fn over(pairs: &[(&ClaimLabel, &ClaimLabel)]) -> Self {
        let total = pairs.len() as f64;
        let mut found = Self {
            first_share: (!pairs.is_empty())
                .then(|| pairs.iter().filter(|(a, _)| a.ambiguous).count() as f64 / total),
            second_share: (!pairs.is_empty())
                .then(|| pairs.iter().filter(|(_, b)| b.ambiguous).count() as f64 / total),
            clear: 0,
            clear_agreed: 0,
            flagged: 0,
            flagged_agreed: 0,
        };
        for (a, b) in pairs {
            let same = u64::from(a.subject == b.subject);
            if a.ambiguous || b.ambiguous {
                found.flagged += 1;
                found.flagged_agreed += same;
            } else {
                found.clear += 1;
                found.clear_agreed += same;
            }
        }
        found
    }

    #[must_use]
    #[expect(clippy::cast_precision_loss, reason = "label counts are small")]
    pub fn clear_rate(&self) -> Option<f64> {
        (self.clear > 0).then(|| self.clear_agreed as f64 / self.clear as f64)
    }

    #[must_use]
    #[expect(clippy::cast_precision_loss, reason = "label counts are small")]
    pub fn flagged_rate(&self) -> Option<f64> {
        (self.flagged > 0).then(|| self.flagged_agreed as f64 / self.flagged as f64)
    }
}

fn score(
    field: &'static str,
    both: &[(&ClaimLabel, &ClaimLabel)],
    of: fn(&ClaimLabel) -> String,
) -> FieldAgreement {
    let mut agreed = 0_u64;
    let mut mine: BTreeMap<String, u64> = BTreeMap::new();
    let mut theirs: BTreeMap<String, u64> = BTreeMap::new();
    let mut splits: HashMap<(String, String), u64> = HashMap::new();

    for (left, right) in both {
        let (a, b) = (of(left), of(right));
        *mine.entry(a.clone()).or_default() += 1;
        *theirs.entry(b.clone()).or_default() += 1;
        if a == b {
            agreed += 1;
        } else {
            // Ordered, so "story read as gameplay" and the reverse are one disagreement
            // rather than two halves of one.
            let (low, high) = if a <= b { (a, b) } else { (b, a) };
            *splits.entry((low, high)).or_default() += 1;
        }
    }

    let compared = both.len() as u64;
    FieldAgreement {
        field,
        compared,
        agreed,
        kappa: kappa(agreed, compared, &mine, &theirs),
        commonest_split: commonest(splits),
    }
}

/// The split seen most often. Two seen equally often: the one that sorts first, so the same
/// labels name the same split every time.
fn commonest(splits: HashMap<(String, String), u64>) -> Option<(String, String, u64)> {
    splits
        .into_iter()
        .max_by(|(left, left_count), (right, right_count)| {
            left_count
                .cmp(right_count)
                .then_with(|| Reverse(left).cmp(&Reverse(right)))
        })
        .map(|((a, b), count)| (a, b, count))
}

/// 1 is perfect and 0 is no better than chance. `None` when undefined: nothing compared, or both
/// labellers used one and the same value throughout.
#[must_use]
#[expect(clippy::cast_precision_loss, reason = "label counts are small")]
fn kappa(
    agreed: u64,
    compared: u64,
    mine: &BTreeMap<String, u64>,
    theirs: &BTreeMap<String, u64>,
) -> Option<f64> {
    if compared == 0 {
        return None;
    }
    let total = compared as f64;
    let observed = agreed as f64 / total;
    let expected: f64 = mine
        .iter()
        .map(|(value, count)| {
            let other = theirs.get(value).copied().unwrap_or(0);
            (*count as f64 / total) * (other as f64 / total)
        })
        .sum();
    // Chance agreement is exactly one only when both labellers used one value and the same
    // one, and then this is nought over nought.
    let kappa = (observed - expected) / (1.0 - expected);
    kappa.is_finite().then_some(kappa)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn label(id: &str, index: u16, subject: &str, ambiguous: bool) -> ClaimLabel {
        ClaimLabel {
            review_id: id.to_owned(),
            index,
            app_id: 1,
            language: "english".to_owned(),
            subset: "random".to_owned(),
            produced_by: "a test".to_owned(),
            start: u32::from(index) * 10,
            end: u32::from(index) * 10 + 5,
            taxonomy: crate::taxonomy::sheet(),
            subject: subject.to_owned(),
            polarity: "praise".to_owned(),
            ironic: false,
            confidence: "high".to_owned(),
            ambiguous,
            split_wrong: false,
            also: None,
        }
    }

    fn pairs(rows: &[(ClaimLabel, ClaimLabel)]) -> Vec<(&ClaimLabel, &ClaimLabel)> {
        rows.iter().map(|(a, b)| (a, b)).collect()
    }

    #[test]
    fn two_labellers_who_always_agree_score_one() {
        let rows: Vec<(ClaimLabel, ClaimLabel)> = ["bugs", "story", "bugs", "price"]
            .iter()
            .enumerate()
            .map(|(index, subject)| {
                (
                    label("1", u16::try_from(index).unwrap_or(0), subject, false),
                    label("1", u16::try_from(index).unwrap_or(0), subject, false),
                )
            })
            .collect();
        let scored = score("subject", &pairs(&rows), |label| label.subject.clone());
        assert_eq!(scored.rate(), Some(1.0));
        assert!(scored.kappa.unwrap() > 0.999);
        assert!(scored.commonest_split.is_none());
    }

    #[test]
    fn agreeing_only_as_often_as_chance_scores_zero_rather_than_well() {
        // Both call three in four claims `verdict`, independently. They agree half the time,
        // no more than the 62.5% their habit alone would give.
        let mut rows = Vec::new();
        for (index, (a, b)) in [
            ("verdict", "verdict"),
            ("verdict", "verdict"),
            ("verdict", "bugs"),
            ("bugs", "verdict"),
        ]
        .iter()
        .enumerate()
        {
            let index = u16::try_from(index).unwrap_or(0);
            rows.push((label("1", index, a, false), label("1", index, b, false)));
        }
        let scored = score("subject", &pairs(&rows), |label| label.subject.clone());
        assert_eq!(scored.agreed, 2);
        let kappa = scored.kappa.expect("two values in play");
        assert!(
            kappa.abs() < 0.35,
            "agreement this close to chance should not score well, got {kappa}"
        );
    }

    #[test]
    fn the_commonest_disagreement_is_named_once_rather_than_twice() {
        let rows = vec![
            (
                label("1", 0, "story", false),
                label("1", 0, "gameplay", false),
            ),
            (
                label("1", 1, "gameplay", false),
                label("1", 1, "story", false),
            ),
            (label("1", 2, "bugs", false), label("1", 2, "price", false)),
        ];
        let scored = score("subject", &pairs(&rows), |label| label.subject.clone());
        let (a, b, count) = scored.commonest_split.expect("they disagreed");
        assert_eq!((a.as_str(), b.as_str(), count), ("gameplay", "story", 2));
    }

    #[test]
    fn two_splits_seen_equally_often_name_the_one_that_sorts_first() {
        // A fresh map per round draws a fresh hash seed, so a pick that follows hash order
        // lands on the wrong split in some round.
        for _ in 0..200 {
            let splits: HashMap<(String, String), u64> = ["a", "b", "c", "d", "e", "f"]
                .iter()
                .map(|name| (((*name).to_owned(), "z".to_owned()), 2))
                .collect();
            let (a, b, count) = commonest(splits).expect("there are splits");
            assert_eq!((a.as_str(), b.as_str(), count), ("a", "z", 2));
        }
    }

    #[test]
    fn the_contested_flag_is_checked_against_what_it_claims_to_mean() {
        // Two claims neither labeller flagged, agreed on. Two that one of them flagged, one
        // agreed and one not. If the flag means what the sheet says, the unflagged ones are
        // the ones the rules settle, and 100% on them is what "settled" looks like.
        let rows = vec![
            (label("1", 0, "bugs", false), label("1", 0, "bugs", false)),
            (label("1", 1, "story", false), label("1", 1, "story", false)),
            (label("1", 2, "genre", true), label("1", 2, "genre", false)),
            (
                label("1", 3, "verdict", false),
                label("1", 3, "genre", true),
            ),
        ];
        let found = over(&Paired {
            both: rows,
            only_first: 0,
            only_second: 0,
        });
        let contested = &found.contested;
        assert_eq!((contested.clear, contested.clear_agreed), (2, 2));
        assert_eq!((contested.flagged, contested.flagged_agreed), (2, 1));
        assert!((contested.first_share.unwrap() - 0.25).abs() < 1e-9);
        assert!((contested.second_share.unwrap() - 0.25).abs() < 1e-9);
    }

    #[test]
    fn a_language_pairs_only_the_labels_in_it() {
        let dir = crate::tempdir::Dir::new();
        let (first, second) = (
            dir.path().join("first.json"),
            dir.path().join("second.json"),
        );
        let labels = [
            label("1", 0, "bugs", false),
            ClaimLabel {
                language: "russian".to_owned(),
                ..label("1", 1, "story", false)
            },
        ];
        for path in [&first, &second] {
            std::fs::write(path, serde_json::to_vec(&labels).unwrap()).unwrap();
        }

        let found = paired_in(&first, &second, Some("russian")).unwrap();
        let subjects: Vec<&str> = found.both.iter().map(|(a, _)| a.subject.as_str()).collect();
        assert_eq!(subjects, ["story"]);
        assert_eq!((found.only_first, found.only_second), (0, 0));
    }

    #[test]
    fn two_labellings_are_paired_by_the_bytes_their_labels_name() {
        let dir = crate::tempdir::Dir::new();
        let (first, second) = (
            dir.path().join("first.json"),
            dir.path().join("second.json"),
        );
        let at = |index: u16, span: (u32, u32), subject: &str| ClaimLabel {
            start: span.0,
            end: span.1,
            ..label("r1", index, subject, false)
        };
        std::fs::write(
            &first,
            serde_json::to_vec(&[at(0, (0, 20), "audio"), at(1, (21, 37), "bugs")]).unwrap(),
        )
        .unwrap();
        std::fs::write(
            &second,
            serde_json::to_vec(&[
                at(1, (0, 20), "audio"),
                at(2, (21, 37), "bugs"),
                at(0, (40, 50), "price"),
            ])
            .unwrap(),
        )
        .unwrap();

        let found = paired(&first, &second).unwrap();
        let joined: Vec<(u32, u32, &str, &str)> = found
            .both
            .iter()
            .map(|(a, b)| {
                assert_eq!((a.start, a.end), (b.start, b.end));
                (a.start, a.end, a.subject.as_str(), b.subject.as_str())
            })
            .collect();
        assert_eq!(
            joined,
            [(0, 20, "audio", "audio"), (21, 37, "bugs", "bugs")]
        );
        assert_eq!((found.only_first, found.only_second), (0, 1));
    }

    #[test]
    fn two_labellings_are_joined_by_review_and_claim_and_the_rest_counted_to_their_side() {
        let dir = crate::tempdir::Dir::new();
        let (first, second) = (
            dir.path().join("first.json"),
            dir.path().join("second.json"),
        );
        let write = |path: &std::path::Path, labels: &[ClaimLabel]| {
            std::fs::write(path, serde_json::to_vec(labels).unwrap()).unwrap();
        };
        write(
            &first,
            &[
                label("1", 0, "bugs", false),
                label("1", 1, "story", false),
                label("2", 0, "price", false),
                label("3", 0, "genre", false),
            ],
        );
        write(
            &second,
            &[
                label("1", 1, "gameplay", false),
                label("1", 0, "bugs", false),
                label("2", 1, "price", false),
            ],
        );
        let found = paired(&first, &second).unwrap();
        let joined: Vec<(&str, u16, &str, &str)> = found
            .both
            .iter()
            .map(|(a, b)| {
                assert_eq!((&a.review_id, a.index), (&b.review_id, b.index));
                (
                    a.review_id.as_str(),
                    a.index,
                    a.subject.as_str(),
                    b.subject.as_str(),
                )
            })
            .collect();
        assert_eq!(
            joined,
            [("1", 0, "bugs", "bugs"), ("1", 1, "story", "gameplay")]
        );
        assert_eq!((found.only_first, found.only_second), (2, 1));
        assert!(matches!(
            paired(&first, &dir.path().join("missing.json")),
            Err(crate::Error::NoReferenceSet { .. })
        ));
    }

    #[test]
    fn pooling_two_games_adds_their_claims() {
        let mut every = Paired {
            both: vec![(label("1", 0, "bugs", false), label("1", 0, "bugs", false))],
            only_first: 1,
            only_second: 0,
        };
        every.extend(Paired {
            both: vec![
                (label("2", 0, "story", false), label("2", 0, "story", false)),
                (label("2", 1, "story", false), label("2", 1, "price", false)),
            ],
            only_first: 3,
            only_second: 2,
        });
        let found = over(&every);
        assert_eq!(found.overlap, 3);
        assert_eq!((found.only_first, found.only_second), (4, 2));
        let subject = found.subject().expect("subject is always scored");
        assert_eq!((subject.compared, subject.agreed), (3, 2));
        assert!((subject.rate().unwrap() - 2.0 / 3.0).abs() < 1e-9);
        assert_eq!(subject.interval(), crate::measure::wilson(2, 3));
        let nothing = FieldAgreement {
            compared: 0,
            agreed: 0,
            ..subject.clone()
        };
        assert_eq!((nothing.rate(), nothing.interval()), (None, None));
    }

    #[test]
    fn the_flag_is_scored_apart_on_the_claims_it_marks_and_the_ones_it_does_not() {
        let rows = vec![
            (label("1", 0, "bugs", false), label("1", 0, "bugs", false)),
            (label("1", 1, "story", false), label("1", 1, "price", false)),
            (label("1", 2, "genre", true), label("1", 2, "genre", false)),
            (label("1", 3, "verdict", true), label("1", 3, "genre", true)),
            (label("1", 4, "bugs", false), label("1", 4, "bugs", true)),
        ];
        let contested = over(&Paired {
            both: rows,
            only_first: 0,
            only_second: 0,
        })
        .contested;
        assert!((contested.clear_rate().unwrap() - 0.5).abs() < 1e-9);
        assert!((contested.flagged_rate().unwrap() - 2.0 / 3.0).abs() < 1e-9);
        let none = Contested::over(&[]);
        assert_eq!((none.clear_rate(), none.flagged_rate()), (None, None));
    }

    #[test]
    fn a_field_nobody_varies_has_no_kappa_rather_than_a_perfect_one() {
        let rows: Vec<(ClaimLabel, ClaimLabel)> = (0..4)
            .map(|index| {
                (
                    label("1", index, "verdict", false),
                    label("1", index, "verdict", false),
                )
            })
            .collect();
        let scored = score("ambiguous", &pairs(&rows), |label| {
            label.ambiguous.to_string()
        });
        assert_eq!(scored.rate(), Some(1.0));
        assert_eq!(
            scored.kappa, None,
            "a field with one value in it cannot have agreement beyond chance"
        );
    }
}
