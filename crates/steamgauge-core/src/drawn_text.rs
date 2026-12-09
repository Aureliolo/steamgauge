//! A kept review put back to the text its labels were drawn on.
//!
//! A label names bytes, but the kept text can differ from the text drawn from: censor marks over
//! plain words, or a later edit. The draw's text is rebuilt from the samples and the kept text,
//! since no capture from the day of a draw is left.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use crate::Result;
use crate::capture::ReviewFacts;
use crate::claims::{censored_runs, holds_words, same_words, spans, words_at};
use crate::claimset::{
    ClaimLabel, Cut, CutSpans, DrawnClaim, DrawnReview, REVIEWS, kept_reviews, reads_at,
};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Restored {
    pub rebuilt: usize,
    /// Reviews whose kept text does not hold every claim and cannot be rebuilt whole.
    pub left_as_kept: usize,
    pub no_kept_text: usize,
    pub labels_moved: usize,
}

impl std::ops::AddAssign for Restored {
    fn add_assign(&mut self, rhs: Self) {
        self.rebuilt += rhs.rebuilt;
        self.left_as_kept += rhs.left_as_kept;
        self.no_kept_text += rhs.no_kept_text;
        self.labels_moved += rhs.labels_moved;
    }
}

pub(crate) struct LabelFile {
    pub path: PathBuf,
    pub labels: Vec<(ClaimLabel, Option<DrawnClaim>)>,
}

/// The claims written as bytes at their spans, joined where they touch or overlap. `None` where
/// a span ends before it starts or the joined bytes are not text.
fn runs_written(claims: &[DrawnClaim]) -> Option<Vec<(usize, String)>> {
    let mut written: Vec<(usize, &str)> = Vec::new();
    for claim in claims {
        let span = claim.end.checked_sub(claim.start)?;
        if !claim.text.is_empty() && usize::try_from(span).ok()? == claim.text.len() {
            written.push((usize::try_from(claim.start).ok()?, &claim.text));
        }
    }
    written.sort_by_key(|&(start, _)| start);
    let mut runs: Vec<(usize, Vec<u8>)> = Vec::new();
    for (start, text) in written {
        match runs.last_mut() {
            Some((from, bytes)) if start <= *from + bytes.len() => {
                // Where two claims hold other bytes at one place, the later claim is not held
                // at its span in the result, which `rebuilt` refuses.
                let covered = (*from + bytes.len() - start).min(text.len());
                bytes.extend_from_slice(&text.as_bytes()[covered..]);
            }
            _ => runs.push((start, text.as_bytes().to_vec())),
        }
    }
    runs.into_iter()
        .map(|(start, bytes)| Some((start, String::from_utf8(bytes).ok()?)))
        .collect()
}

/// The review as it read when `claims` were drawn: every claim's words at its bytes, the kept text
/// elsewhere.
///
/// Nothing is searched for: the kept text is read in step, a censor mark standing for any one
/// character. `None` where a run does not fit or a claim is not held at its span.
#[must_use]
pub fn rebuilt(kept: &str, claims: &[DrawnClaim]) -> Option<String> {
    let runs = runs_written(claims)?;
    if runs.is_empty() {
        return None;
    }
    let mut text = String::with_capacity(kept.len());
    let mut taken = 0_usize;
    for (start, words) in &runs {
        let gap = start.checked_sub(text.len())?;
        let stretch = kept.get(taken..taken.checked_add(gap)?)?;
        taken += gap;
        let end = kept[taken..]
            .char_indices()
            .nth(words.chars().count())
            .map_or(kept.len(), |(at, _)| taken + at);
        if !same_words(words, &kept[taken..end]) {
            return None;
        }
        text.push_str(stretch);
        text.push_str(words);
        taken = end;
    }
    text.push_str(&kept[taken..]);
    claims
        .iter()
        .all(|claim| holds_words(&text, claim.start, claim.end, &claim.text))
        .then_some(text)
}

fn files_named(game: &Path, name: &str) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut dirs = vec![game.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for path in entries
            .filter_map(std::result::Result::ok)
            .map(|entry| entry.path())
        {
            if path.is_dir() {
                dirs.push(path);
            } else if path.file_name().is_some_and(|own| own == name) {
                found.push(path);
            }
        }
    }
    found.sort();
    found
}

fn read_sample(path: &Path) -> Result<Vec<DrawnReview>> {
    Ok(serde_json::from_slice(&std::fs::read(path)?)?)
}

/// Every `labels.json` under `game`, each label beside the claim at its index in its set's sample.
/// A set with no `sample.json`, such as gold answers, takes the game's own sample.
pub(crate) fn label_files(game: &Path) -> Result<Vec<LabelFile>> {
    let own = game.join("sample.json");
    let mut files = Vec::new();
    for path in files_named(game, "labels.json") {
        let beside = path.with_file_name("sample.json");
        let sample = if beside.is_file() {
            Some(beside)
        } else {
            own.is_file().then(|| own.clone())
        };
        let mut claims: BTreeMap<(String, u16), DrawnClaim> = BTreeMap::new();
        if let Some(sample) = sample {
            for review in read_sample(&sample)? {
                for claim in review.claims {
                    claims.insert((review.id.clone(), claim.index), claim);
                }
            }
        }
        let labels: Vec<ClaimLabel> = serde_json::from_slice(&std::fs::read(&path)?)?;
        files.push(LabelFile {
            path,
            labels: labels
                .into_iter()
                .map(|label| {
                    let claim = claims.get(&(label.review_id.clone(), label.index)).cloned();
                    (label, claim)
                })
                .collect(),
        });
    }
    Ok(files)
}

/// The `facts` of the reviews `game` keeps text for, ordered by review id as text.
///
/// `other_words` are the bytes of labels [`reads_at`] refuses. `tidied` are labels it takes at other
/// bytes than drawn, with the words' own bytes: the training export writes those words, so a
/// published label should cut them.
///
/// # Errors
///
/// Fails if a sample, a label file or the kept text cannot be read.
pub fn kept_facts<S: std::hash::BuildHasher>(
    game: &Path,
    facts: HashMap<String, ReviewFacts, S>,
) -> Result<Vec<ReviewFacts>> {
    let kept = match kept_reviews(game) {
        Err(crate::Error::NoKeptText { .. }) => HashMap::new(),
        other => other?,
    };
    // The same test the training export and the gold draw use, so a label is published exactly
    // where they would use it.
    let cuts: CutSpans = kept
        .iter()
        .map(|(id, review)| {
            let cut = Cut {
                text: review.text.clone(),
                ..Cut::default()
            };
            (id.clone(), cut)
        })
        .collect();
    let mut listed: HashMap<String, BTreeSet<(u32, u32)>> = HashMap::new();
    let mut tidied: HashMap<String, BTreeSet<(u32, u32, u32, u32)>> = HashMap::new();
    for file in label_files(game)? {
        for (label, claim) in &file.labels {
            let (Some(claim), Some(review)) = (claim, kept.get(&label.review_id)) else {
                continue;
            };
            let drawn_at = (claim.start, claim.end);
            let at = (label.start, label.end);
            if !reads_at(&cuts, label, &claim.text, drawn_at) {
                listed
                    .entry(label.review_id.clone())
                    .or_default()
                    .insert(at);
            } else if drawn_at != at
                && let Some(words) = words_at(&review.text, label.start, label.end)
                && words != at
            {
                tidied
                    .entry(label.review_id.clone())
                    .or_default()
                    .insert((at.0, at.1, words.0, words.1));
            }
        }
    }
    let mut found: Vec<ReviewFacts> = facts
        .into_values()
        .filter_map(|mut fact| {
            let review = kept.get(&fact.review_id)?;
            fact.text_sha256 = crate::embed::sha256_hex(&review.text);
            fact.text_bytes = review.text.len();
            fact.censored = censored_runs(&review.text);
            fact.other_words = listed
                .remove(&fact.review_id)
                .map_or_default(|spans| spans.into_iter().collect());
            fact.tidied = tidied
                .remove(&fact.review_id)
                .map_or_default(|spans| spans.into_iter().collect());
            Some(fact)
        })
        .collect();
    found.sort_by(|left, right| left.review_id.cmp(&right.review_id));
    Ok(found)
}

/// Puts every review of `game` whose kept text does not hold its claims back to its drawn text.
///
/// Labels are written before `reviews.jsonl`, so a stop between leaves a game the next run
/// finishes. A second run changes nothing.
///
/// # Errors
///
/// Fails if a sample, a label file or the kept text cannot be read, or a file cannot be written.
pub fn restore(game: &Path) -> Result<Restored> {
    let mut claims: BTreeMap<String, Vec<DrawnClaim>> = BTreeMap::new();
    for path in files_named(game, "sample.json") {
        for review in read_sample(&path)? {
            claims.entry(review.id).or_default().extend(review.claims);
        }
    }
    let mut kept = match kept_reviews(game) {
        Err(crate::Error::NoKeptText { .. }) => HashMap::new(),
        other => other?,
    };

    let mut done = Restored::default();
    let mut rebuilt_ids = std::collections::HashSet::new();
    for (id, drawn) in &claims {
        let Some(review) = kept.get_mut(id) else {
            done.no_kept_text += 1;
            continue;
        };
        if drawn
            .iter()
            .all(|claim| holds_words(&review.text, claim.start, claim.end, &claim.text))
        {
            continue;
        }
        if let Some(text) = rebuilt(&review.text, drawn) {
            review.text = text;
            rebuilt_ids.insert(id.clone());
            done.rebuilt += 1;
        } else {
            done.left_as_kept += 1;
        }
    }
    if rebuilt_ids.is_empty() {
        return Ok(done);
    }

    for mut file in label_files(game)? {
        let mut moved = 0;
        for (label, claim) in &mut file.labels {
            if let Some(claim) = claim
                && rebuilt_ids.contains(&label.review_id)
                && (label.start, label.end) != (claim.start, claim.end)
            {
                label.start = claim.start;
                label.end = claim.end;
                moved += 1;
            }
        }
        if moved > 0 {
            let labels: Vec<&ClaimLabel> = file.labels.iter().map(|(label, _)| label).collect();
            crate::whole_file::write(&file.path, &serde_json::to_vec_pretty(&labels)?)?;
            done.labels_moved += moved;
        }
    }

    let mut ordered: Vec<_> = kept.values().collect();
    ordered.sort_by(|left, right| left.review_id.cmp(&right.review_id));
    let mut body = Vec::new();
    for review in ordered {
        serde_json::to_writer(&mut body, review)?;
        body.push(b'\n');
    }
    crate::whole_file::write(&game.join(REVIEWS), &body)?;
    Ok(done)
}

/// Why a censored review keeps its kept text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Left {
    NoCopy,
    Edited,
    CutsDiffer,
    LabelOffCharacter,
}

impl Left {
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::NoCopy => "no copy in the library",
            Self::Edited => "edited since, beyond the marks",
            Self::CutsDiffer => "the splitter cuts the plain text differently",
            Self::LabelOffCharacter => "a label does not sit on characters of the kept text",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Uncensored {
    pub uncensored: usize,
    pub labels_moved: usize,
    pub left: Vec<(String, Left)>,
}

impl Uncensored {
    pub fn add(&mut self, other: Self) {
        self.uncensored += other.uncensored;
        self.labels_moved += other.labels_moved;
        self.left.extend(other.left);
    }
}

fn character_at(text: &str, byte: u32) -> Option<usize> {
    let byte = usize::try_from(byte).ok()?;
    text.is_char_boundary(byte)
        .then(|| text[..byte].chars().count())
}

fn byte_of(text: &str, character: usize) -> Option<u32> {
    let at = text
        .char_indices()
        .nth(character)
        .map_or(text.len(), |(at, _)| at);
    u32::try_from(at).ok()
}

/// Every claim's first and last character, so two texts of the same characters compare apart
/// from their byte lengths.
fn cut_at_characters(text: &str) -> Option<Vec<(usize, usize)>> {
    spans(text)
        .into_iter()
        .map(|span| {
            let start = character_at(text, u32::try_from(span.start).ok()?)?;
            let end = character_at(text, u32::try_from(span.end).ok()?)?;
            Some((start, end))
        })
        .collect()
}

/// The plain text for a kept text holding censor marks, or why there is none. The characters stay
/// where they are, so the plain text must cut into the same claims.
fn plain_for(kept: &str, api: Option<&String>) -> std::result::Result<String, Left> {
    let api = api.ok_or(Left::NoCopy)?;
    if !same_words(kept, api) {
        return Err(Left::Edited);
    }
    match (cut_at_characters(kept), cut_at_characters(api)) {
        (Some(before), Some(after)) if before == after => Ok(api.clone()),
        _ => Err(Left::CutsDiffer),
    }
}

/// `raw` with each label's `start` and `end` replaced in order and every other byte kept, since
/// files older builds wrote hold fields a rewrite would drop. `None` unless the labels are as many
/// as `spans`.
fn with_spans(raw: &str, spans: &[(u32, u32)]) -> Option<String> {
    const START: &str = "\n    \"start\": ";
    const END: &str = ",\n    \"end\": ";
    let digits = |text: &str| text.bytes().take_while(u8::is_ascii_digit).count();
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    for (start, end) in spans {
        let at = rest.find(START)? + START.len();
        out.push_str(&rest[..at]);
        rest = &rest[at + digits(&rest[at..])..];
        rest = rest.strip_prefix(END)?;
        out.push_str(&start.to_string());
        out.push_str(END);
        out.push_str(&end.to_string());
        rest = &rest[digits(rest)..];
    }
    (!rest.contains(START)).then(|| {
        out.push_str(rest);
        out
    })
}

/// Puts the web API's text over every kept review of `game` that holds censor marks, and moves
/// each label of such a review to its bytes in the new text. `api` maps review ids to that text.
///
/// Labels are written before `reviews.jsonl`, so a stop between leaves a game the next run
/// finishes. A second run changes nothing.
///
/// # Errors
///
/// Fails if a label file or the kept text cannot be read, or a file cannot be written.
pub fn uncensor<S: std::hash::BuildHasher>(
    game: &Path,
    api: &HashMap<String, String, S>,
) -> Result<Uncensored> {
    let mut kept = match kept_reviews(game) {
        Err(crate::Error::NoKeptText { .. }) => HashMap::new(),
        other => other?,
    };
    let mut done = Uncensored::default();
    let mut files = label_files(game)?;
    let mut plain: BTreeMap<String, (String, String)> = BTreeMap::new();
    let mut ids: Vec<&String> = kept.keys().collect();
    ids.sort();
    for id in ids {
        let review = &kept[id];
        // The writer's own hearts are in the web API's text too.
        if !review.text.contains('\u{2665}') || api.get(id) == Some(&review.text) {
            continue;
        }
        let found = plain_for(&review.text, api.get(id)).and_then(|text| {
            let reachable = files
                .iter()
                .flat_map(|file| &file.labels)
                .all(|(label, _)| {
                    label.review_id != *id
                        || (character_at(&review.text, label.start).is_some()
                            && character_at(&review.text, label.end).is_some())
                });
            if reachable {
                Ok(text)
            } else {
                Err(Left::LabelOffCharacter)
            }
        });
        match found {
            Ok(text) => {
                plain.insert(id.clone(), (review.text.clone(), text));
            }
            Err(why) => done.left.push((id.clone(), why)),
        }
    }
    done.left.sort();
    if plain.is_empty() {
        return Ok(done);
    }

    for file in &mut files {
        let mut moved = 0;
        let mut at: Vec<(u32, u32)> = Vec::new();
        for (label, _) in &file.labels {
            let new_at = plain.get(&label.review_id).and_then(|(old, new)| {
                Some((
                    character_at(old, label.start).and_then(|at| byte_of(new, at))?,
                    character_at(old, label.end).and_then(|at| byte_of(new, at))?,
                ))
            });
            let new_at = new_at.unwrap_or((label.start, label.end));
            moved += usize::from(new_at != (label.start, label.end));
            at.push(new_at);
        }
        if moved > 0 {
            let raw = std::fs::read_to_string(&file.path)?;
            let patched = with_spans(&raw, &at).ok_or_else(|| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!(
                        "{} is not a list of labels, one to a block",
                        file.path.display()
                    ),
                )
            })?;
            crate::whole_file::write(&file.path, patched.as_bytes())?;
            done.labels_moved += moved;
        }
    }

    for (id, (_, text)) in plain {
        if let Some(review) = kept.get_mut(&id) {
            review.text = text;
            done.uncensored += 1;
        }
    }
    let mut ordered: Vec<_> = kept.values().collect();
    ordered.sort_by(|left, right| left.review_id.cmp(&right.review_id));
    let mut body = Vec::new();
    for review in ordered {
        serde_json::to_writer(&mut body, review)?;
        body.push(b'\n');
    }
    crate::whole_file::write(&game.join(REVIEWS), &body)?;
    Ok(done)
}

/// The web API's text of each review in `ids`, from the newest snapshot of `app_id` that holds it.
///
/// # Errors
///
/// Fails if the game has no capture or a shard cannot be read.
pub fn api_texts<S: std::hash::BuildHasher>(
    library: &Path,
    app_id: u32,
    ids: &std::collections::HashSet<String, S>,
) -> Result<HashMap<String, String>> {
    let app_dir = library.join(format!("appid={app_id}"));
    let mut snapshots: Vec<(i64, PathBuf)> = std::fs::read_dir(&app_dir)?
        .filter_map(std::result::Result::ok)
        .filter_map(|entry| {
            let path = entry.path();
            let stamp = path
                .file_name()?
                .to_str()?
                .strip_prefix("snapshot=")?
                .parse()
                .ok()?;
            Some((stamp, path))
        })
        .collect();
    snapshots.sort_by_key(|snapshot| std::cmp::Reverse(snapshot.0));
    let mut found: HashMap<String, String> = HashMap::new();
    for (_, snapshot) in snapshots {
        let wanted: std::collections::HashSet<String> = ids
            .iter()
            .filter(|id| !found.contains_key(*id))
            .cloned()
            .collect();
        if wanted.is_empty() {
            break;
        }
        if !std::fs::read_dir(&snapshot)?
            .filter_map(std::result::Result::ok)
            .any(|entry| entry.file_name().to_string_lossy().starts_with("shard-"))
        {
            continue;
        }
        found.extend(crate::capture::texts_for(&snapshot, &wanted)?);
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn marks(count: usize) -> String {
        "\u{2665}".repeat(count)
    }

    fn claim(index: u16, start: u32, end: u32, text: &str) -> DrawnClaim {
        DrawnClaim {
            index,
            start,
            end,
            text: text.to_owned(),
        }
    }

    fn a_censored_pair() -> Vec<DrawnClaim> {
        vec![
            claim(0, 0, 33, &format!("{} incredible.", marks(7))),
            claim(1, 34, 53, "However, some bugs."),
        ]
    }

    #[test]
    fn a_censored_word_is_put_back_over_the_plain_one() {
        let text = rebuilt(
            "Fucking incredible. However, some bugs.",
            &a_censored_pair(),
        );
        assert_eq!(
            text,
            Some(format!("{} incredible. However, some bugs.", marks(7)))
        );
    }

    #[test]
    fn a_review_edited_since_it_was_drawn_is_left_as_kept() {
        let claims = [
            claim(0, 0, 11, "Great game."),
            claim(1, 12, 26, "Runs well now."),
        ];
        assert_eq!(rebuilt("Great game. Runs badly now.", &claims), None);
    }

    #[test]
    fn bytes_of_another_length_are_not_carried_over() {
        let claims = [claim(0, 0, 5, "Good."), claim(1, 6, 10, "Bad.")];
        assert_eq!(rebuilt("Good.\n\n\nBad.", &claims), None);
        assert_eq!(
            rebuilt("Wow!!\nGreat game.", &[claim(0, 4, 15, "Great game.")]),
            None
        );
    }

    #[test]
    fn a_first_claim_at_byte_0_is_read_at_the_kept_texts_first_byte() {
        let claims = [
            claim(0, 0, 11, "Great game."),
            claim(1, 12, 22, "Runs well."),
        ];
        assert_eq!(
            rebuilt("Edit: fixed.\nGreat game. Runs well.", &claims),
            None
        );
    }

    #[test]
    fn two_claims_holding_other_words_at_one_place_give_nothing() {
        let claims = [claim(0, 0, 5, "Good."), claim(1, 0, 5, "Fine.")];
        assert_eq!(rebuilt("Good.", &claims), None);
    }

    #[test]
    fn a_censored_claim_handed_out_without_its_markup_is_held_by_the_plain_words() {
        let claims = [
            claim(0, 0, 17, &format!("{} good.", marks(4))),
            claim(1, 18, 23, "Fine."),
        ];
        let kept = "[b]Damn[/b] good. Fine.";
        assert_eq!(rebuilt(kept, &claims).as_deref(), Some(kept));
    }

    #[test]
    fn the_kept_text_follows_the_last_claim_written() {
        let claims = [
            claim(0, 0, 33, &format!("{} incredible.", marks(7))),
            claim(1, 34, 50, "Fine end."),
        ];
        assert_eq!(
            rebuilt("Fucking incredible. [b]Fine[/b] end.", &claims),
            Some(format!("{} incredible. [b]Fine[/b] end.", marks(7)))
        );
    }

    #[test]
    fn claims_apart_stay_apart_and_overlapping_claims_join() {
        assert_eq!(
            runs_written(&[claim(0, 3, 8, "Good."), claim(1, 10, 15, "Fine.")]),
            Some(vec![(3, "Good.".to_owned()), (10, "Fine.".to_owned())])
        );
        assert_eq!(
            runs_written(&[claim(0, 3, 8, "Good."), claim(1, 6, 11, "d. Ok")]),
            Some(vec![(3, "Good. Ok".to_owned())])
        );
    }

    #[test]
    fn the_sums_of_two_games_add_field_by_field() {
        let mut total = Restored {
            rebuilt: 2,
            left_as_kept: 3,
            no_kept_text: 4,
            labels_moved: 5,
        };
        total += Restored {
            rebuilt: 3,
            left_as_kept: 4,
            no_kept_text: 5,
            labels_moved: 6,
        };
        assert_eq!(
            total,
            Restored {
                rebuilt: 5,
                left_as_kept: 7,
                no_kept_text: 9,
                labels_moved: 11,
            }
        );
    }

    fn a_label(review_id: &str, index: u16, start: u32, end: u32) -> ClaimLabel {
        ClaimLabel {
            review_id: review_id.to_owned(),
            index,
            app_id: 1,
            language: "english".to_owned(),
            subset: "random".to_owned(),
            start,
            end,
            taxonomy: String::new(),
            produced_by: "a-labeller".to_owned(),
            subject: "gameplay".to_owned(),
            polarity: "praise".to_owned(),
            ironic: false,
            confidence: "high".to_owned(),
            ambiguous: false,
            split_wrong: false,
            also: None,
        }
    }

    fn a_sample(reviews: &[(&str, Vec<DrawnClaim>)]) -> Vec<u8> {
        let drawn: Vec<DrawnReview> = reviews
            .iter()
            .map(|(id, claims)| DrawnReview {
                id: (*id).to_owned(),
                app_id: 1,
                language: "english".to_owned(),
                subset: "random".to_owned(),
                claims: claims.clone(),
                asked: None,
                text: String::new(),
            })
            .collect();
        serde_json::to_vec_pretty(&drawn).unwrap()
    }

    fn put(path: &Path, bytes: &[u8]) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    }

    fn kept_lines(game: &Path) -> Vec<String> {
        std::fs::read_to_string(game.join(REVIEWS))
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    fn labels_in(path: &Path) -> Vec<ClaimLabel> {
        serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
    }

    fn files_of(game: &Path) -> Vec<(PathBuf, Vec<u8>)> {
        let mut found: Vec<(PathBuf, Vec<u8>)> = ["labels.json", "sample.json", REVIEWS]
            .iter()
            .flat_map(|name| files_named(game, name))
            .map(|path| {
                let bytes = std::fs::read(&path).unwrap();
                (path, bytes)
            })
            .collect();
        found.sort();
        found
    }

    /// Five reviews: `1` and `3` censored, `2` as drawn, `4` without kept text, `5` edited since.
    fn a_game_to_restore() -> PathBuf {
        let game = std::env::temp_dir()
            .join(format!("steamgauge-restore-{}", std::process::id()))
            .join("1");
        let _ = std::fs::remove_dir_all(&game);

        let first = a_censored_pair();
        let third = vec![
            claim(0, 0, 5, "Fine."),
            claim(1, 6, 34, &format!("{} awful.", marks(7))),
        ];
        let second = vec![claim(0, 0, 5, "Fine.")];
        let fifth = vec![
            claim(0, 0, 11, "Great game."),
            claim(1, 12, 26, "Runs well now."),
        ];
        let samples = a_sample(&[
            ("1", first.clone()),
            ("2", second.clone()),
            ("3", third),
            ("4", vec![claim(0, 0, 5, "Hello")]),
            ("5", fifth),
        ]);
        put(&game.join("sample.json"), &samples);
        put(
            &game.join("second").join("sample.json"),
            &a_sample(&[("1", first), ("2", second.clone())]),
        );
        put(
            &game.join("keyword").join("sample.json"),
            &a_sample(&[("2", second)]),
        );

        let kept = [
            ("5", "Great game. Runs badly now."),
            ("3", "Fine. Fucking awful."),
            ("2", "Fine."),
            ("1", "Fucking incredible. However, some bugs."),
        ];
        let mut body = String::new();
        for (id, text) in kept {
            body.push_str(
                &serde_json::to_string(&crate::claimset::KeptReview {
                    review_id: id.to_owned(),
                    language: "english".to_owned(),
                    text: text.to_owned(),
                })
                .unwrap(),
            );
            body.push('\n');
        }
        put(&game.join(REVIEWS), body.as_bytes());

        let moved = a_label("1", 1, 20, 39);
        let mut sheet = moved.clone();
        sheet.taxonomy = "x".to_owned();
        let with_empty_key = serde_json::to_string_pretty(&[sheet, a_label("3", 0, 0, 5)])
            .unwrap()
            .replace("\"taxonomy\": \"x\"", "\"taxonomy\": \"\"");
        put(&game.join("labels.json"), with_empty_key.as_bytes());
        for set in ["second", "gold/ann"] {
            put(
                &game.join(set).join("labels.json"),
                &serde_json::to_vec_pretty(std::slice::from_ref(&moved)).unwrap(),
            );
        }
        // Not in the pretty form a restore writes, so a file rewritten with nothing moved shows.
        put(
            &game.join("keyword").join("labels.json"),
            &serde_json::to_vec(std::slice::from_ref(&moved)).unwrap(),
        );
        game
    }

    fn keep(game: &Path, texts: &[(&str, &str)]) {
        let mut body = String::new();
        for (id, text) in texts {
            let review = crate::claimset::KeptReview {
                review_id: (*id).to_owned(),
                language: "english".to_owned(),
                text: (*text).to_owned(),
            };
            body.push_str(&serde_json::to_string(&review).unwrap());
            body.push('\n');
        }
        put(&game.join(REVIEWS), body.as_bytes());
    }

    fn facts_of(ids: &[&str]) -> HashMap<String, ReviewFacts> {
        ids.iter()
            .map(|id| {
                let fact = ReviewFacts {
                    review_id: (*id).to_owned(),
                    text_sha256: crate::embed::sha256_hex("The story is damn boring."),
                    text_bytes: 25,
                    votes_up: 4,
                    ..ReviewFacts::default()
                };
                ((*id).to_owned(), fact)
            })
            .collect()
    }

    #[test]
    fn review_facts_take_their_fingerprint_from_the_kept_text() {
        let dir = crate::tempdir::Dir::new();
        let game = dir.path();
        let kept = format!("The story is {} boring.", marks(4));
        keep(game, &[("1", &kept), ("10", "Fine."), ("2", "Fine.")]);

        let found = kept_facts(game, facts_of(&["3", "2", "1", "10"])).unwrap();

        let ids: Vec<&str> = found.iter().map(|fact| fact.review_id.as_str()).collect();
        assert_eq!(ids, ["1", "10", "2"], "review ids ordered as text");
        let first = &found[0];
        assert_eq!(first.text_sha256, crate::embed::sha256_hex(&kept));
        assert_eq!(first.text_bytes, 33);
        assert_eq!(first.censored, [(13, 4)]);
        assert_eq!(first.votes_up, 4, "the rest of the facts stay");
        let plain = &found[1];
        assert_eq!(plain.text_sha256, crate::embed::sha256_hex("Fine."));
        assert_eq!(
            (
                plain.text_bytes,
                plain.censored.len(),
                plain.other_words.len()
            ),
            (5, 0, 0)
        );
    }

    #[test]
    fn review_facts_list_the_labels_whose_words_the_kept_text_does_not_hold() {
        let dir = crate::tempdir::Dir::new();
        let game = dir.path();
        keep(game, &[("1", "Good game. Bad port.")]);
        let claims = vec![claim(0, 0, 10, "Good game."), claim(1, 11, 20, "Bad port.")];
        put(
            &game.join("sample.json"),
            &a_sample(&[("1", claims.clone())]),
        );
        put(
            &game.join("second").join("sample.json"),
            &a_sample(&[("1", vec![claims[0].clone()])]),
        );
        let labels = [
            a_label("1", 1, 12, 20),
            a_label("1", 0, 5, 14),
            a_label("1", 7, 0, 4),
        ];
        put(
            &game.join("labels.json"),
            &serde_json::to_vec(&labels).unwrap(),
        );
        put(
            &game.join("second").join("labels.json"),
            &serde_json::to_vec(&[a_label("1", 0, 0, 10)]).unwrap(),
        );

        let found = kept_facts(game, facts_of(&["1"])).unwrap();

        assert_eq!(found[0].other_words, [(5, 14), (12, 20)]);
        assert_eq!(
            found[0].tidied,
            [],
            "labels drawn at their own bytes are not recut"
        );
    }

    /// A game keeping `kept` for review `1`, whose sample drew `handed` at `drawn` and whose one
    /// label names `label`.
    fn a_game_with_one_label(
        game: &Path,
        kept: &str,
        handed: &str,
        drawn: (u32, u32),
        label: (u32, u32),
    ) -> Vec<ReviewFacts> {
        keep(game, &[("1", kept)]);
        put(
            &game.join("sample.json"),
            &a_sample(&[("1", vec![claim(0, drawn.0, drawn.1, handed)])]),
        );
        put(
            &game.join("labels.json"),
            &serde_json::to_vec(&[a_label("1", 0, label.0, label.1)]).unwrap(),
        );
        kept_facts(game, facts_of(&["1"])).unwrap()
    }

    #[test]
    fn a_label_on_more_words_than_its_claim_was_drawn_with_is_listed() {
        let dir = crate::tempdir::Dir::new();
        let found = a_game_with_one_label(
            dir.path(),
            "Bugs everywhere and it crashes.",
            "Bugs everywhere",
            (0, 15),
            (0, 31),
        );
        assert_eq!(found[0].other_words, [(0, 31)]);
        assert_eq!(found[0].tidied, []);
    }

    #[test]
    fn a_label_with_a_comma_after_its_words_is_published_at_the_words() {
        let dir = crate::tempdir::Dir::new();
        let found =
            a_game_with_one_label(dir.path(), "Fun to Play,", "Fun to Play", (0, 11), (0, 12));
        assert_eq!(found[0].other_words, []);
        let (_, _, start, end) = found[0].tidied[0];
        assert_eq!(
            &"Fun to Play,"[usize::try_from(start).unwrap()..usize::try_from(end).unwrap()],
            "Fun to Play",
            "the published bytes cut the words the training export writes"
        );
        assert_eq!(found[0].tidied, [(0, 12, 0, 11)]);
    }

    #[test]
    fn restoring_a_game_rebuilds_its_censored_reviews_and_puts_their_labels_back() {
        let game = a_game_to_restore();
        let moved = a_label("1", 1, 20, 39);
        let staying = a_label("3", 0, 0, 5);
        let before = files_of(&game);
        let review_two = kept_lines(&game)[2].clone();
        let done = restore(&game).unwrap();
        assert_eq!(
            done,
            Restored {
                rebuilt: 2,
                left_as_kept: 1,
                no_kept_text: 1,
                labels_moved: 3,
            }
        );

        let lines = kept_lines(&game);
        let ids: Vec<&str> = lines
            .iter()
            .map(|line| line.split('"').nth(3).unwrap())
            .collect();
        assert_eq!(ids, ["1", "2", "3", "5"], "written in review id order");
        assert!(lines[0].contains(&format!("{} incredible. However, some bugs.", marks(7))));
        assert_eq!(lines[1], review_two, "a review not rebuilt keeps its line");
        assert!(lines[2].contains(&marks(7)));
        assert!(lines[3].contains("Great game. Runs badly now."));

        let after_moved = a_label("1", 1, 34, 53);
        assert_eq!(
            labels_in(&game.join("labels.json")),
            [after_moved.clone(), staying]
        );
        for set in ["second", "gold/ann"] {
            assert_eq!(
                labels_in(&game.join(set).join("labels.json")),
                std::slice::from_ref(&after_moved)
            );
        }
        assert_eq!(
            labels_in(&game.join("keyword").join("labels.json")),
            [moved],
            "a set whose sample does not hold the review keeps its label"
        );
        for set in ["", "second", "gold/ann"] {
            let text = std::fs::read_to_string(game.join(set).join("labels.json")).unwrap();
            assert!(!text.contains("taxonomy"), "{set}: {text}");
        }

        let rewritten = files_of(&game);
        let changed: Vec<&PathBuf> = rewritten
            .iter()
            .zip(&before)
            .filter(|(now, was)| now != was)
            .map(|(now, _)| &now.0)
            .collect();
        assert_eq!(changed.len(), 4, "{changed:?}");

        let again = restore(&game).unwrap();
        assert_eq!(
            again,
            Restored {
                rebuilt: 0,
                left_as_kept: 1,
                no_kept_text: 1,
                labels_moved: 0,
            }
        );
        assert_eq!(
            files_of(&game),
            rewritten,
            "a second restore changes nothing"
        );
        std::fs::remove_dir_all(game.parent().unwrap()).unwrap();
    }

    fn uncensor_game(name: &str, texts: &[(&str, &str)], labels: &[ClaimLabel]) -> PathBuf {
        let game = std::env::temp_dir()
            .join(format!(
                "steamgauge-uncensor-{}-{}",
                std::process::id(),
                name
            ))
            .join("1");
        let _ = std::fs::remove_dir_all(&game);
        keep(&game, texts);
        put(
            &game.join("labels.json"),
            &serde_json::to_vec_pretty(labels).unwrap(),
        );
        game
    }

    fn api_of(texts: &[(&str, &str)]) -> HashMap<String, String> {
        texts
            .iter()
            .map(|(id, text)| ((*id).to_owned(), (*text).to_owned()))
            .collect()
    }

    #[test]
    fn a_mark_is_replaced_and_labels_move_over_characters_of_other_widths() {
        let kept = format!("Caf\u{e9} {} good. Next \u{e9}\u{e9}.", marks(4));
        let plain = "Caf\u{e9} damn good. Next \u{e9}\u{e9}.";
        // "Next" begins after "Caf\u{e9} \u{2665}\u{2665}\u{2665}\u{2665} good. ": 5 + 12 + 1 + 5 + 1 bytes.
        let next = u32::try_from(kept.find("Next").unwrap()).unwrap();
        let whole = u32::try_from(kept.len()).unwrap();
        let game = uncensor_game(
            "moves",
            &[("9", &kept), ("8", "Fine.")],
            &[a_label("9", 0, 0, next - 1), a_label("9", 1, next, whole)],
        );
        let done = uncensor(&game, &api_of(&[("9", plain)])).unwrap();
        assert_eq!((done.uncensored, done.labels_moved), (1, 2));
        assert_eq!(done.left, []);
        let labels = labels_in(&game.join("labels.json"));
        let new_next = u32::try_from(plain.find("Next").unwrap()).unwrap();
        assert_eq!(
            (
                labels[0].start,
                labels[0].end,
                labels[1].start,
                labels[1].end
            ),
            (
                0,
                new_next - 1,
                new_next,
                u32::try_from(plain.len()).unwrap()
            )
        );
        assert!(kept_lines(&game)[1].contains("damn good"));
        let again = uncensor(&game, &api_of(&[("9", plain)])).unwrap();
        assert_eq!(again, Uncensored::default());
    }

    #[test]
    fn a_review_without_a_copy_or_edited_since_is_left_and_named() {
        let censored = format!("{} good. Fine.", marks(4));
        let game = uncensor_game(
            "left",
            &[("1", &censored), ("2", &censored), ("3", "Fine.")],
            &[a_label("1", 0, 0, 5)],
        );
        let before = std::fs::read(game.join(REVIEWS)).unwrap();
        let done = uncensor(&game, &api_of(&[("2", "damn bad. Fine.")])).unwrap();
        assert_eq!(
            done.left,
            [
                ("1".to_owned(), Left::NoCopy),
                ("2".to_owned(), Left::Edited)
            ]
        );
        assert_eq!((done.uncensored, done.labels_moved), (0, 0));
        assert_eq!(std::fs::read(game.join(REVIEWS)).unwrap(), before);
    }

    #[test]
    fn a_plain_text_the_splitter_cuts_differently_is_left() {
        let censored = marks(4);
        let game = uncensor_game("cuts", &[("1", &censored)], &[]);
        let before = std::fs::read(game.join(REVIEWS)).unwrap();
        let done = uncensor(&game, &api_of(&[("1", "damn")])).unwrap();
        assert_eq!(done.left, [("1".to_owned(), Left::CutsDiffer)]);
        assert_eq!(std::fs::read(game.join(REVIEWS)).unwrap(), before);
    }

    #[test]
    fn a_labels_file_keeps_every_byte_but_its_spans() {
        let block = |start: u32, end: u32| {
            format!(
                "  {{\n    \"index\": 0,\n    \"start\": {start},\n    \"end\": {end},\n    \"taxonomy\": \"\",\n    \"also\": []\n  }}"
            )
        };
        let file = |spans: &[(u32, u32)]| {
            let blocks: Vec<String> = spans.iter().map(|(s, e)| block(*s, *e)).collect();
            format!("[\n{}\n]", blocks.join(",\n"))
        };
        assert_eq!(
            with_spans(&file(&[(0, 9), (10, 120)]), &[(0, 5), (6, 7)]),
            Some(file(&[(0, 5), (6, 7)]))
        );
        assert_eq!(with_spans(&file(&[(0, 9)]), &[(0, 5), (6, 7)]), None);
        assert_eq!(with_spans(&file(&[(0, 9), (1, 2)]), &[(0, 5)]), None);
    }

    #[test]
    fn hearts_the_writer_typed_are_not_censor_marks() {
        let game = uncensor_game("hearts", &[("1", "I \u{2665}\u{2665} it.")], &[]);
        let before = std::fs::read(game.join(REVIEWS)).unwrap();
        let done = uncensor(&game, &api_of(&[("1", "I \u{2665}\u{2665} it.")])).unwrap();
        assert_eq!(done, Uncensored::default());
        assert_eq!(std::fs::read(game.join(REVIEWS)).unwrap(), before);
    }

    #[test]
    fn a_label_inside_a_character_leaves_the_review() {
        let censored = format!("{} good.", marks(2));
        let game = uncensor_game("off", &[("1", &censored)], &[a_label("1", 0, 1, 8)]);
        let done = uncensor(&game, &api_of(&[("1", "ab good.")])).unwrap();
        assert_eq!(done.left, [("1".to_owned(), Left::LabelOffCharacter)]);
    }
}
