//! A kept review put back to the text its labels were drawn on.
//!
//! A label names bytes, but the kept text can differ from the text drawn from: censor marks over
//! plain words, or a later edit. The draw's text is rebuilt from the samples and the kept text,
//! since no capture from the day of a draw is left.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use crate::Result;
use crate::capture::ReviewFacts;
use crate::claims::{
    censored_runs, claims_of, holds_words, is_not_a_claim, same_words, spans, words_at,
};
use crate::claimset::{
    ClaimLabel, Cut, CutSpans, DrawnClaim, DrawnReview, KeptReview, REVIEWS, kept_reviews, reads_at,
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

fn write_kept(game: &Path, kept: &HashMap<String, KeptReview>) -> Result<()> {
    let mut ordered: Vec<_> = kept.values().collect();
    ordered.sort_by(|left, right| left.review_id.cmp(&right.review_id));
    let mut body = Vec::new();
    for review in ordered {
        serde_json::to_writer(&mut body, review)?;
        body.push(b'\n');
    }
    crate::whole_file::write(&game.join(REVIEWS), &body)?;
    Ok(())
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

    write_kept(game, &kept)?;
    Ok(done)
}

/// Why a censored review keeps its kept text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Left {
    NoCopy,
    Edited,
    LabelOffCharacter,
}

impl Left {
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::NoCopy => "no copy in the library",
            Self::Edited => "edited since, beyond the marks",
            Self::LabelOffCharacter => "a label does not sit on characters of the kept text",
        }
    }
}

/// A claim of a recut review that no label of its set answers, and that its set asks about.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Unlabelled {
    /// The set's folder inside the game, `.` for the game's own set.
    pub set: String,
    pub review_id: String,
    pub index: u16,
    pub start: u32,
    pub end: u32,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Uncensored {
    pub uncensored: usize,
    /// Reviews whose claims are cut differently in the plain text.
    pub recut: usize,
    pub labels_moved: usize,
    pub labels_dropped: usize,
    pub left: Vec<(String, Left)>,
    pub unlabelled: Vec<Unlabelled>,
    /// Claim texts in a `sample.json` put over the kept text.
    pub samples: usize,
}

impl Uncensored {
    pub fn add(&mut self, other: Self) {
        self.uncensored += other.uncensored;
        self.recut += other.recut;
        self.labels_moved += other.labels_moved;
        self.labels_dropped += other.labels_dropped;
        self.left.extend(other.left);
        self.unlabelled.extend(other.unlabelled);
        self.samples += other.samples;
    }
}

/// Where the claim reads at `start..end` of the kept text, as `text`. Returns 1 where that moved it.
fn move_claim(claim: &mut DrawnClaim, start: u32, end: u32, text: &str) -> usize {
    if (claim.start, claim.end, claim.text.as_str()) == (start, end, text) {
        return 0;
    }
    (claim.start, claim.end) = (start, end);
    text.clone_into(&mut claim.text);
    1
}

/// Each claim's words found in the kept text, in order, for a sample cut other than this build
/// cuts. A claim whose words are not there is left as it is.
fn find_claims(kept: &str, claims: &mut [DrawnClaim]) -> usize {
    let mut changed = 0;
    let mut from = 0;
    let cut = claims_of(kept);
    for claim in claims {
        // Markup inside a claim is no part of its text, so a claim with marks is met against the
        // claims this build cuts.
        if claim.text.contains('\u{2665}')
            && let Some((range, text)) = cut
                .iter()
                .filter(|(range, _)| range.start >= from)
                .chain(&cut)
                .find(|(_, text)| same_words(&claim.text, text))
            && let (Ok(start), Ok(end)) = (u32::try_from(range.start), u32::try_from(range.end))
        {
            changed += move_claim(claim, start, end, text);
            from = range.end;
            continue;
        }
        let length = claim.text.chars().count();
        let look = |after: usize| {
            kept.char_indices()
                .filter(|(at, _)| *at >= after)
                .find_map(|(at, _)| {
                    let tail = kept.get(at..)?;
                    let end = tail
                        .char_indices()
                        .nth(length)
                        .map_or(tail.len(), |(offset, _)| offset);
                    let words = tail.get(..end)?;
                    same_words(&claim.text, words).then_some((at, at + end, words))
                })
        };
        // Claims of an older cut can overlap or come out of order, so one past the cursor is
        // looked for first.
        let found = look(from).or_else(|| look(0));
        if let Some((start, end, words)) = found
            && let (Ok(start), Ok(end)) = (u32::try_from(start), u32::try_from(end))
        {
            changed += move_claim(claim, start, end, words);
            from = end as usize;
        }
    }
    changed
}

/// Puts the kept text, and the bytes it gives, over each sample claim holding censor marks.
///
/// A claim whose words the kept text does not hold is left. Returns the claims changed.
pub fn plain_claim_texts<S: std::hash::BuildHasher>(
    drawn: &mut [DrawnReview],
    kept: &HashMap<String, KeptReview, S>,
) -> usize {
    let mut changed = 0;
    for review in drawn {
        let Some(own) = kept.get(&review.id) else {
            continue;
        };
        if !review
            .claims
            .iter()
            .any(|claim| claim.text.contains('\u{2665}'))
        {
            continue;
        }
        let cut = claims_of(&own.text);
        let same = cut.len() == review.claims.len()
            && cut
                .iter()
                .zip(&review.claims)
                .all(|((_, text), claim)| same_words(&claim.text, text));
        if same {
            for ((range, text), claim) in cut.into_iter().zip(&mut review.claims) {
                let (Ok(start), Ok(end)) = (u32::try_from(range.start), u32::try_from(range.end))
                else {
                    continue;
                };
                changed += move_claim(claim, start, end, &text);
            }
        } else {
            changed += find_claims(&own.text, &mut review.claims);
        }
    }
    changed
}

/// Rewrites every `sample.json` of the game whose claims hold marks the kept text does not.
fn plain_samples(game: &Path, kept: &HashMap<String, KeptReview>) -> Result<usize> {
    let mut changed = 0;
    for path in files_named(game, "sample.json") {
        let mut sample = read_sample(&path)?;
        let here = plain_claim_texts(&mut sample, kept);
        if here > 0 {
            crate::whole_file::write(&path, &serde_json::to_vec_pretty(&sample)?)?;
            changed += here;
        }
    }
    Ok(changed)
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

/// A kept text under censor marks beside the plain text over it.
struct Plain {
    old: String,
    new: String,
    /// Each claim of the plain text as its characters, in cut order.
    claims: Vec<(usize, usize)>,
    same_cut: bool,
}

/// One label's place in the plain text, or none where its claim is no longer cut.
fn placed(label: &ClaimLabel, plain: &Plain) -> Option<(u16, u32, u32)> {
    let from = character_at(&plain.old, label.start)?;
    let to = character_at(&plain.old, label.end)?;
    let index = if plain.same_cut {
        label.index
    } else {
        u16::try_from(plain.claims.iter().position(|&span| span == (from, to))?).ok()?
    };
    Some((index, byte_of(&plain.new, from)?, byte_of(&plain.new, to)?))
}

/// `raw` with each label's `index`, `start` and `end` replaced, in order, and every other byte kept,
/// since files older builds wrote hold fields a rewrite would drop. A `None` drops the label.
/// `None` unless the labels are as many as `edits`.
fn with_labels(raw: &str, edits: &[Option<(u16, u32, u32)>]) -> Option<String> {
    let number = |block: &str, key: &str, value: u32| -> Option<String> {
        let marker = format!("\n    \"{key}\": ");
        let at = block.find(&marker)? + marker.len();
        let digits = block[at..].bytes().take_while(u8::is_ascii_digit).count();
        Some(format!("{}{value}{}", &block[..at], &block[at + digits..]))
    };
    let (list, after) = raw.split_at(raw.rfind(']').map_or(0, |end| end + 1));
    let blocks: Vec<&str> = if list == "[]" {
        Vec::new()
    } else {
        list.strip_prefix("[\n")?
            .strip_suffix("\n  }\n]")?
            .split("\n  },\n")
            .collect()
    };
    if blocks.len() != edits.len() {
        return None;
    }
    let mut kept = Vec::new();
    for (block, edit) in blocks.into_iter().zip(edits) {
        let Some((index, start, end)) = *edit else {
            continue;
        };
        let block = number(block, "index", u32::from(index))?;
        let block = number(&block, "start", start)?;
        let block = number(&block, "end", end)?;
        kept.push(format!("{block}\n  }}"));
    }
    let list = if kept.is_empty() {
        "[]".to_owned()
    } else {
        format!("[\n{}\n]", kept.join(",\n"))
    };
    Some(format!("{list}{after}"))
}

/// The plain text for a kept text holding censor marks, or why there is none.
fn plain_for(kept: &str, api: Option<&String>) -> std::result::Result<Plain, Left> {
    let api = api.ok_or(Left::NoCopy)?;
    if !same_words(kept, api) {
        return Err(Left::Edited);
    }
    let old = cut_at_characters(kept).ok_or(Left::Edited)?;
    let claims = cut_at_characters(api).ok_or(Left::Edited)?;
    Ok(Plain {
        old: kept.to_owned(),
        new: api.clone(),
        same_cut: old == claims,
        claims,
    })
}

fn invalid(what: String) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidData, what)
}

/// Where a person's answer or the frontier key names a review whose claims are renumbered. Those
/// are the owner's to settle, so nothing is written while there are any.
fn answers_naming(game: &Path, ids: &BTreeSet<&String>) -> Vec<String> {
    let mut answers = files_named(&game.join("gold"), "labels.json");
    answers.extend(files_named(&game.join("gold"), "acceptable.json"));
    if let Some(reference) = game.parent().and_then(Path::parent) {
        answers.push(reference.join("frontier-key.json"));
    }
    let mut named = Vec::new();
    for path in answers {
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        for id in ids {
            if text.contains(&format!("\"{id}\"")) {
                named.push(format!("{} names {id}", path.display()));
            }
        }
    }
    named
}

/// Writes the new cut of each recut review to every `sample.json` that holds it, and lists the
/// claims its set asks about that no label answers.
fn write_recut_samples(
    game: &Path,
    plain: &BTreeMap<String, Plain>,
    answered: &BTreeMap<PathBuf, BTreeSet<(String, u16)>>,
    unlabelled: &mut Vec<Unlabelled>,
) -> Result<()> {
    for path in files_named(game, "sample.json") {
        let dir = path.with_file_name("");
        let set = dir
            .strip_prefix(game)
            .ok()
            .and_then(|set| set.to_str())
            .map(|set| set.replace('\\', "/"))
            .filter(|set| !set.is_empty())
            .unwrap_or_else(|| ".".to_owned());
        let mut sample = read_sample(&path)?;
        let mut changed = false;
        for review in &mut sample {
            let Some(found) = plain.get(&review.id).filter(|found| !found.same_cut) else {
                continue;
            };
            let old_asked = |span: (usize, usize)| {
                review
                    .claims
                    .iter()
                    .find(|claim| {
                        character_at(&found.old, claim.start)
                            .zip(character_at(&found.old, claim.end))
                            == Some(span)
                    })
                    .map(|claim| review.asks(claim.index))
            };
            let mut claims = Vec::new();
            let mut asked = Vec::new();
            for (index, (range, text)) in claims_of(&found.new).into_iter().enumerate() {
                let (Ok(index), Ok(start), Ok(end)) = (
                    u16::try_from(index),
                    u32::try_from(range.start),
                    u32::try_from(range.end),
                ) else {
                    continue;
                };
                let was_asked = old_asked(found.claims[usize::from(index)]);
                if was_asked != Some(false) {
                    asked.push(index);
                }
                let labelled = answered
                    .get(&dir)
                    .is_some_and(|labels| labels.contains(&(review.id.clone(), index)));
                if !labelled && was_asked != Some(false) && !is_not_a_claim(&text) {
                    unlabelled.push(Unlabelled {
                        set: set.clone(),
                        review_id: review.id.clone(),
                        index,
                        start,
                        end,
                        text: text.to_string(),
                    });
                }
                claims.push(DrawnClaim {
                    index,
                    start,
                    end,
                    text: text.into_owned(),
                });
            }
            review.asked = review.asked.is_some().then_some(asked);
            review.claims = claims;
            changed = true;
        }
        if changed {
            crate::whole_file::write(&path, &serde_json::to_vec_pretty(&sample)?)?;
        }
    }

    Ok(())
}

/// Puts the web API's text over every kept review of `game` that holds censor marks, and moves
/// each label of such a review to its claim in the new text. `api` maps review ids to that text.
///
/// Where the plain text cuts other claims, a label follows the claim of its own characters under
/// the new number, and is dropped where there is none. The review's claims are written to each
/// `sample.json` that holds it, and the claims no label answers are listed.
///
/// A stop between the label files and `reviews.jsonl` leaves labels for the new text over the old,
/// so the label files are put back from git before another run.
///
/// # Errors
///
/// Fails if a label file or the kept text cannot be read, a file cannot be written, or a person's
/// answer or the frontier key names a review whose claims are renumbered.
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
    let mut plain: BTreeMap<String, Plain> = BTreeMap::new();
    let mut ids: Vec<&String> = kept.keys().collect();
    ids.sort();
    for id in ids {
        let review = &kept[id];
        // The writer's own hearts are in the web API's text too.
        if !review.text.contains('\u{2665}') || api.get(id) == Some(&review.text) {
            continue;
        }
        let found = plain_for(&review.text, api.get(id)).and_then(|found| {
            let reachable = files
                .iter()
                .flat_map(|file| &file.labels)
                .all(|(label, _)| {
                    label.review_id != *id
                        || (character_at(&review.text, label.start).is_some()
                            && character_at(&review.text, label.end).is_some())
                });
            if reachable {
                Ok(found)
            } else {
                Err(Left::LabelOffCharacter)
            }
        });
        match found {
            Ok(found) => {
                plain.insert(id.clone(), found);
            }
            Err(why) => done.left.push((id.clone(), why)),
        }
    }
    done.left.sort();
    if plain.is_empty() {
        done.samples = plain_samples(game, &kept)?;
        return Ok(done);
    }
    let recut: BTreeSet<&String> = plain
        .iter()
        .filter(|(_, found)| !found.same_cut)
        .map(|(id, _)| id)
        .collect();
    let named = answers_naming(game, &recut);
    if !named.is_empty() {
        return Err(invalid(named.join("; ")).into());
    }

    // The labels each set keeps, by the claim numbers of the new text.
    let mut answered: BTreeMap<PathBuf, BTreeSet<(String, u16)>> = BTreeMap::new();
    for file in &mut files {
        let mut edits = Vec::new();
        let mut moved = 0;
        let mut dropped = 0;
        for (label, _) in &file.labels {
            let at = (label.index, label.start, label.end);
            let edit = match plain.get(&label.review_id) {
                Some(found) => placed(label, found),
                None => Some(at),
            };
            match edit {
                Some(to) => {
                    moved += usize::from(to != at);
                    answered
                        .entry(file.path.with_file_name(""))
                        .or_default()
                        .insert((label.review_id.clone(), to.0));
                }
                None => dropped += 1,
            }
            edits.push(edit);
        }
        if moved + dropped > 0 {
            let raw = std::fs::read_to_string(&file.path)?;
            let patched = with_labels(&raw, &edits).ok_or_else(|| {
                invalid(format!(
                    "{} is not a list of labels, one to a block",
                    file.path.display()
                ))
            })?;
            crate::whole_file::write(&file.path, patched.as_bytes())?;
            done.labels_moved += moved;
            done.labels_dropped += dropped;
        }
    }

    write_recut_samples(game, &plain, &answered, &mut done.unlabelled)?;

    for (id, found) in plain {
        if let Some(review) = kept.get_mut(&id) {
            review.text = found.new;
            done.uncensored += 1;
            done.recut += usize::from(!found.same_cut);
        }
    }
    write_kept(game, &kept)?;
    done.samples = plain_samples(game, &kept)?;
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
                &serde_json::to_string(&KeptReview {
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
            let review = KeptReview {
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
    fn a_sample_over_a_plain_kept_review_is_written_with_the_plain_claims() {
        let game = uncensor_game(
            "samples",
            &[("1", "Damn it, the gun is broken.\nThe music is lovely.")],
            &[],
        );
        let marked = format!("{} it, the gun is broken.", marks(4));
        put(
            &game.join("keyword").join("sample.json"),
            &a_sample(&[(
                "1",
                vec![
                    claim(0, 0, 33, &marked),
                    claim(1, 34, 54, "The music is lovely."),
                ],
            )]),
        );
        let done = uncensor(&game, &HashMap::new()).unwrap();
        assert_eq!(done.samples, 2);
        let sample = read_sample(&game.join("keyword").join("sample.json")).unwrap();
        assert_eq!(sample[0].claims[0].text, "Damn it, the gun is broken.");
        assert_eq!(sample[0].claims[1].start, 28);
        assert_eq!(uncensor(&game, &HashMap::new()).unwrap().samples, 0);
    }

    #[test]
    fn a_sample_cut_otherwise_than_this_build_is_found_in_the_kept_text_claim_by_claim() {
        let game = uncensor_game(
            "samples-found",
            &[("1", "Damn it, the gun is broken.\nThe music is lovely.")],
            &[],
        );
        let first = format!("{} it,", marks(4));
        put(
            &game.join("sample.json"),
            &a_sample(&[(
                "1",
                vec![
                    claim(0, 0, 15, &first),
                    claim(1, 16, 34, "the gun is broken."),
                    claim(2, 35, 55, "The music is lovely."),
                ],
            )]),
        );
        assert_eq!(uncensor(&game, &HashMap::new()).unwrap().samples, 3);
        let sample = read_sample(&game.join("sample.json")).unwrap();
        let held: Vec<_> = sample[0]
            .claims
            .iter()
            .map(|claim| (claim.start, claim.end, claim.text.as_str()))
            .collect();
        assert_eq!(
            held,
            [
                (0, 8, "Damn it,"),
                (9, 27, "the gun is broken."),
                (28, 48, "The music is lovely.")
            ]
        );
    }

    #[test]
    fn a_mark_is_replaced_and_labels_move_over_characters_of_other_widths() {
        let kept = format!("Nai\u{e9} {} good. Next \u{e9}\u{e9}.", marks(4));
        let plain = "Nai\u{e9} damn good. Next \u{e9}\u{e9}.";
        let next = u32::try_from(kept.find("Next").unwrap()).unwrap();
        let whole = u32::try_from(kept.len()).unwrap();
        let game = uncensor_game(
            "moves",
            &[("9", &kept), ("8", "Fine.")],
            &[a_label("9", 0, 0, next - 1), a_label("9", 1, next, whole)],
        );
        let done = uncensor(&game, &api_of(&[("9", plain)])).unwrap();
        assert_eq!((done.uncensored, done.recut, done.labels_moved), (1, 0, 2));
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

    const FIRST: &str =
        "Into the radius is one of the most intense and fun VR games I have played.";
    const REST: &str = "hits the fan quick and you will fear for you life when it does.";

    /// The marks and the word under them make the splitter cut the first two claims apart.
    fn a_recut_review() -> (String, String) {
        let censored = format!("{FIRST} {} {REST}", marks(4));
        let plain = format!("{FIRST} Shit {REST}");
        assert_ne!(
            cut_at_characters(&censored).unwrap(),
            cut_at_characters(&plain).unwrap(),
            "the example must be cut differently"
        );
        (censored, plain)
    }

    fn a_recut_game(name: &str) -> (PathBuf, String) {
        let (censored, plain) = a_recut_review();
        let second = u32::try_from(censored.find("hits").unwrap()).unwrap();
        let whole = u32::try_from(censored.len()).unwrap();
        let game = uncensor_game(
            name,
            &[("1", &censored)],
            &[
                a_label("1", 0, 0, second - 1),
                a_label("1", 1, second, whole),
            ],
        );
        put(
            &game.join("sample.json"),
            &a_sample(&[(
                "1",
                vec![claim(0, 0, second - 1, "a"), claim(1, second, whole, "b")],
            )]),
        );
        (game, plain)
    }

    #[test]
    fn labels_on_claims_the_plain_text_cuts_otherwise_are_dropped_and_the_new_claims_listed() {
        let (game, plain) = a_recut_game("recut");
        let done = uncensor(&game, &api_of(&[("1", &plain)])).unwrap();
        assert_eq!(
            (
                done.uncensored,
                done.recut,
                done.labels_moved,
                done.labels_dropped
            ),
            (1, 1, 0, 2)
        );
        assert_eq!(labels_in(&game.join("labels.json")), []);
        assert_eq!(
            done.unlabelled
                .iter()
                .map(|claim| (claim.set.as_str(), claim.index, claim.text.as_str()))
                .collect::<Vec<_>>(),
            [
                (".", 0, FIRST),
                (
                    ".",
                    1,
                    "Shit hits the fan quick and you will fear for you life when it does."
                )
            ]
        );
        let sample = read_sample(&game.join("sample.json")).unwrap();
        assert_eq!(sample[0].claims.len(), 2);
        assert_eq!(sample[0].claims[1].start, 75);
        assert_eq!(
            uncensor(&game, &api_of(&[("1", &plain)])).unwrap(),
            Uncensored::default(),
            "a second run changes nothing"
        );
    }

    #[test]
    fn a_label_follows_its_claim_to_the_number_the_new_cut_gives_it() {
        let found = Plain {
            old: "Aa. Bb. Cc.".to_owned(),
            new: "Aa. Bb. Cc.".to_owned(),
            claims: vec![(0, 3), (4, 7), (8, 11)],
            same_cut: false,
        };
        assert_eq!(placed(&a_label("1", 5, 8, 11), &found), Some((2, 8, 11)));
        assert_eq!(placed(&a_label("1", 0, 0, 7), &found), None);
    }

    #[test]
    fn a_persons_answer_on_a_recut_review_stops_the_run_before_anything_is_written() {
        let (game, plain) = a_recut_game("answer");
        put(
            &game.join("gold").join("ann").join("acceptable.json"),
            br#"[{"review_id": "1", "index": 0}]"#,
        );
        let before = std::fs::read(game.join(REVIEWS)).unwrap();
        let error = uncensor(&game, &api_of(&[("1", &plain)])).unwrap_err();
        assert!(error.to_string().contains("acceptable.json names 1"));
        assert_eq!(std::fs::read(game.join(REVIEWS)).unwrap(), before);
    }

    #[test]
    fn a_labels_file_keeps_every_byte_but_the_numbers_and_the_labels_dropped() {
        let block = |index: u16, start: u32, end: u32| {
            format!(
                "  {{\n    \"index\": {index},\n    \"start\": {start},\n    \"end\": {end},\n    \"taxonomy\": \"\",\n    \"also\": []\n  }}"
            )
        };
        let file = |labels: &[(u16, u32, u32)]| {
            let blocks: Vec<String> = labels.iter().map(|&(i, s, e)| block(i, s, e)).collect();
            if blocks.is_empty() {
                "[]".to_owned()
            } else {
                format!("[\n{}\n]", blocks.join(",\n"))
            }
        };
        assert_eq!(
            with_labels(
                &file(&[(0, 0, 9), (3, 10, 120), (4, 1, 2)]),
                &[Some((7, 0, 5)), None, Some((2, 6, 7))]
            ),
            Some(file(&[(7, 0, 5), (2, 6, 7)]))
        );
        assert_eq!(
            with_labels(&file(&[(0, 0, 9)]), &[None]),
            Some("[]".to_owned())
        );
        assert_eq!(with_labels(&file(&[(0, 0, 9)]), &[None, None]), None);
        assert_eq!(with_labels(&file(&[(0, 0, 9), (1, 1, 2)]), &[None]), None);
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

    #[test]
    fn a_reason_a_review_keeps_its_marks_is_named_in_words() {
        assert_eq!(Left::NoCopy.name(), "no copy in the library");
        assert_eq!(Left::Edited.name(), "edited since, beyond the marks");
        assert_eq!(
            Left::LabelOffCharacter.name(),
            "a label does not sit on characters of the kept text"
        );
    }

    fn unlabelled(set: &str, index: u16) -> Unlabelled {
        Unlabelled {
            set: set.to_owned(),
            review_id: "1".to_owned(),
            index,
            start: 1,
            end: 2,
            text: "x".to_owned(),
        }
    }

    #[test]
    fn the_sums_of_two_games_uncensored_add_field_by_field() {
        let mut total = Uncensored {
            uncensored: 2,
            recut: 3,
            labels_moved: 5,
            labels_dropped: 7,
            left: vec![("1".to_owned(), Left::NoCopy)],
            unlabelled: vec![unlabelled(".", 0)],
            samples: 11,
        };
        total.add(Uncensored {
            uncensored: 13,
            recut: 17,
            labels_moved: 19,
            labels_dropped: 23,
            left: vec![("2".to_owned(), Left::Edited)],
            unlabelled: vec![unlabelled("keyword", 1)],
            samples: 29,
        });
        assert_eq!(
            total,
            Uncensored {
                uncensored: 15,
                recut: 20,
                labels_moved: 24,
                labels_dropped: 30,
                left: vec![
                    ("1".to_owned(), Left::NoCopy),
                    ("2".to_owned(), Left::Edited)
                ],
                unlabelled: vec![unlabelled(".", 0), unlabelled("keyword", 1)],
                samples: 40,
            }
        );
    }

    fn captured(id: &str, text: &str) -> serde_json::Value {
        serde_json::json!({
            "recommendationid": id,
            "review": text,
            "language": "english",
            "timestamp_created": 1,
            "timestamp_updated": 1,
            "voted_up": true,
            "votes_up": 1,
        })
    }

    fn shard_in(snapshot: &Path, reviews: &[serde_json::Value]) {
        std::fs::create_dir_all(snapshot).unwrap();
        let mut writer =
            crate::capture::CaptureWriter::create(&snapshot.join("shard-0000.parquet"), 7).unwrap();
        let borrowed: Vec<&serde_json::Value> = reviews.iter().collect();
        writer.write(&borrowed).unwrap();
        writer.close().unwrap();
    }

    #[test]
    fn the_api_text_of_a_review_comes_from_the_newest_snapshot_that_holds_it() {
        let dir = crate::tempdir::Dir::new();
        let app = dir.path().join("appid=7");
        shard_in(
            &app.join("snapshot=100"),
            &[captured("1", "old one"), captured("2", "two")],
        );
        shard_in(&app.join("snapshot=200"), &[captured("1", "new one")]);
        // An interrupted crawl and a stray folder are no snapshots to read.
        std::fs::create_dir_all(app.join("snapshot=300")).unwrap();
        std::fs::create_dir_all(app.join("notes")).unwrap();
        let ids: std::collections::HashSet<String> =
            ["1", "2", "3"].iter().map(|id| (*id).to_owned()).collect();
        assert_eq!(
            api_texts(dir.path(), 7, &ids).unwrap(),
            api_of(&[("1", "new one"), ("2", "two")])
        );
    }

    #[test]
    fn older_snapshots_are_not_read_once_every_review_is_found() {
        let dir = crate::tempdir::Dir::new();
        let app = dir.path().join("appid=7");
        shard_in(&app.join("snapshot=200"), &[captured("1", "new one")]);
        put(
            &app.join("snapshot=100").join("shard-0000.parquet"),
            b"not parquet",
        );
        let ids: std::collections::HashSet<String> = ["1".to_owned()].into();
        assert_eq!(
            api_texts(dir.path(), 7, &ids).unwrap(),
            api_of(&[("1", "new one")])
        );
        api_texts(dir.path(), 8, &ids).unwrap_err();
    }

    fn drawn(id: &str, claims: Vec<DrawnClaim>) -> DrawnReview {
        DrawnReview {
            id: id.to_owned(),
            app_id: 1,
            language: "english".to_owned(),
            subset: "random".to_owned(),
            claims,
            asked: None,
            text: String::new(),
        }
    }

    fn kept_of(texts: &[(&str, &str)]) -> HashMap<String, KeptReview> {
        texts
            .iter()
            .map(|(id, text)| {
                let review = KeptReview {
                    review_id: (*id).to_owned(),
                    language: "english".to_owned(),
                    text: (*text).to_owned(),
                };
                ((*id).to_owned(), review)
            })
            .collect()
    }

    fn held(review: &DrawnReview) -> Vec<(u32, u32, &str)> {
        review
            .claims
            .iter()
            .map(|claim| (claim.start, claim.end, claim.text.as_str()))
            .collect()
    }

    #[test]
    fn claims_cut_as_this_build_cuts_them_take_the_kept_text_and_its_bytes() {
        let kept = kept_of(&[
            ("1", "Damn it, the gun is broken.\nThe music is lovely."),
            ("3", "Damn it."),
        ]);
        let marked = format!("{} it, the gun is broken.", marks(4));
        let mut reviews = vec![
            drawn(
                "1",
                vec![
                    claim(0, 0, 33, &marked),
                    claim(1, 34, 54, "The music is lovely."),
                ],
            ),
            drawn("2", vec![claim(0, 0, 8, &format!("{} it.", marks(4)))]),
            drawn("3", vec![claim(0, 0, 8, "Damn it.")]),
        ];
        assert_eq!(plain_claim_texts(&mut reviews, &kept), 2);
        assert_eq!(
            held(&reviews[0]),
            [
                (0, 27, "Damn it, the gun is broken."),
                (28, 48, "The music is lovely.")
            ]
        );
        assert_eq!(
            held(&reviews[1]),
            [(0, 8, format!("{} it.", marks(4)).as_str())]
        );
        assert_eq!(held(&reviews[2]), [(0, 8, "Damn it.")]);
        assert_eq!(plain_claim_texts(&mut reviews, &kept), 0);
    }

    #[test]
    fn a_claim_found_in_the_kept_text_is_looked_for_after_the_one_before_it() {
        let first = "Damn it, the gun is broken.";
        let second = "The music is lovely.";
        let kept = kept_of(&[("1", &format!("{first}\n{second}\n{first}"))]);
        let marked = format!("{} it, the gun is broken.", marks(4));
        let mut reviews = vec![drawn(
            "1",
            vec![
                claim(0, 0, 1, &marked),
                claim(1, 0, 1, second),
                claim(2, 0, 1, &marked),
                claim(3, 0, 1, "Not in the text."),
            ],
        )];
        // One claim more than the text holds, so the claims are met one by one.
        assert_eq!(plain_claim_texts(&mut reviews, &kept), 3);
        assert_eq!(
            held(&reviews[0]),
            [
                (0, 27, first),
                (28, 48, second),
                (49, 76, first),
                (0, 1, "Not in the text.")
            ]
        );
    }

    #[test]
    fn claims_beyond_the_kept_texts_own_cut_are_still_found() {
        let second = "The music is lovely.";
        let kept = kept_of(&[("1", &format!("Damn it, the gun is broken.\n{second}"))]);
        let mut reviews = vec![drawn(
            "1",
            vec![
                claim(0, 0, 1, &format!("{} it, the gun is broken.", marks(4))),
                claim(1, 0, 1, second),
                claim(2, 0, 1, second),
            ],
        )];
        assert_eq!(plain_claim_texts(&mut reviews, &kept), 3);
        assert_eq!(
            held(&reviews[0]),
            [
                (0, 27, "Damn it, the gun is broken."),
                (28, 48, second),
                (28, 48, second)
            ]
        );
    }

    #[test]
    fn claims_out_of_order_are_found_from_the_start_of_the_kept_text() {
        let kept = kept_of(&[("1", "Damn good.\nFine.")]);
        let mut reviews = vec![drawn(
            "1",
            vec![
                claim(0, 0, 1, "Fine."),
                claim(1, 0, 1, &format!("{} good.", marks(4))),
                claim(2, 0, 1, "Damn good."),
            ],
        )];
        assert_eq!(plain_claim_texts(&mut reviews, &kept), 3);
        assert_eq!(
            held(&reviews[0]),
            [
                (11, 16, "Fine."),
                (0, 10, "Damn good."),
                (0, 10, "Damn good.")
            ]
        );
    }

    #[test]
    fn a_sample_file_with_nothing_to_put_back_is_not_rewritten() {
        let game = uncensor_game("samples-same", &[("1", "Fine.")], &[]);
        let path = game.join("sample.json");
        let compact = serde_json::to_vec(&[drawn("1", vec![claim(0, 0, 5, "Fine.")])]).unwrap();
        put(&path, &compact);
        assert_eq!(uncensor(&game, &HashMap::new()).unwrap().samples, 0);
        assert_eq!(std::fs::read(&path).unwrap(), compact);
    }

    #[test]
    fn the_samples_of_every_set_put_back_are_counted_together() {
        let game = uncensor_game("samples-sets", &[("1", "Damn it.")], &[]);
        for set in ["keyword", "second"] {
            put(
                &game.join(set).join("sample.json"),
                &a_sample(&[("1", vec![claim(0, 0, 8, &format!("{} it.", marks(4)))])]),
            );
        }
        assert_eq!(uncensor(&game, &HashMap::new()).unwrap().samples, 2);
    }

    #[test]
    fn a_recut_review_is_written_to_each_set_with_its_own_asked_claims() {
        let (game, plain) = a_recut_game("recut-sets");
        let cut = claims_of(&plain);
        let at = |index: usize| {
            (
                u32::try_from(cut[index].0.start).unwrap(),
                u32::try_from(cut[index].0.end).unwrap(),
            )
        };
        let own = |asked: Vec<u16>| {
            let mut review = drawn(
                "1",
                (0..2_u16)
                    .map(|index| {
                        claim(
                            index,
                            at(usize::from(index)).0,
                            at(usize::from(index)).1,
                            "x",
                        )
                    })
                    .collect(),
            );
            review.asked = Some(asked);
            serde_json::to_vec_pretty(&[review]).unwrap()
        };
        put(&game.join("keyword").join("sample.json"), &own(vec![0, 1]));
        put(&game.join("second").join("sample.json"), &own(vec![1]));
        let censored = a_recut_review().0;
        let in_kept = |character: u32| byte_of(&censored, character as usize).unwrap();
        put(
            &game.join("keyword").join("labels.json"),
            &serde_json::to_vec_pretty(&[a_label("1", 1, in_kept(at(1).0), in_kept(at(1).1))])
                .unwrap(),
        );
        let done = uncensor(&game, &api_of(&[("1", &plain)])).unwrap();
        assert_eq!((done.labels_moved, done.labels_dropped), (1, 2));
        let mut listed: Vec<(&str, u16, u32, u32)> = done
            .unlabelled
            .iter()
            .map(|claim| (claim.set.as_str(), claim.index, claim.start, claim.end))
            .collect();
        listed.sort_unstable();
        assert_eq!(
            listed,
            [
                (".", 0, at(0).0, at(0).1),
                (".", 1, at(1).0, at(1).1),
                ("keyword", 0, at(0).0, at(0).1),
                ("second", 1, at(1).0, at(1).1),
            ]
        );
        let asked_in = |set: &str| {
            let sample = read_sample(&game.join(set).join("sample.json")).unwrap();
            (sample[0].asked.clone(), held(&sample[0]).len())
        };
        assert_eq!(asked_in("keyword"), (Some(vec![0, 1]), 2));
        assert_eq!(asked_in("second"), (Some(vec![1]), 2));
        let root = read_sample(&game.join("sample.json")).unwrap();
        assert_eq!(root[0].asked, None);
        assert_eq!(
            held(&root[0]),
            [
                (at(0).0, at(0).1, cut[0].1.as_ref()),
                (at(1).0, at(1).1, cut[1].1.as_ref())
            ]
        );
    }

    #[test]
    fn a_labels_file_without_a_label_to_change_is_not_touched() {
        let kept = format!("{} it.", marks(4));
        let game = uncensor_game("labels-untouched", &[("1", &kept), ("2", "Fine.")], &[]);
        let compact = serde_json::to_vec(&[a_label("2", 0, 0, 5)]).unwrap();
        put(&game.join("labels.json"), &compact);
        let done = uncensor(&game, &api_of(&[("1", "Damn it.")])).unwrap();
        assert_eq!(
            (done.uncensored, done.labels_moved, done.labels_dropped),
            (1, 0, 0)
        );
        assert_eq!(std::fs::read(game.join("labels.json")).unwrap(), compact);
    }
}
