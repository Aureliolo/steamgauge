//! Takes reviews their writers deleted from Steam out of a game's labelled sets, and hands out
//! the next review of the same draw in place of each.
//!
//! The random and the multilingual set draw from the lost review's side of the language split,
//! and the keyword set from the lost claim's subject. A retrieved claim is found with an encoder,
//! so its place goes to the keyword set. A declined claim is known from a reading, so in a game
//! the library holds none of its place goes to the random set. No review on the list is drawn,
//! so a replacement Steam no longer holds as captured is added to it and the run repeated.
//!
//!     cargo run --release --locked -p steamgauge-core --example replace-deleted-reviews -- \
//!         data reference/claims deleted.json
//!
//! `deleted.json` maps an app id to the ids of its deleted reviews. The answers come back through
//! `steamgauge ingest-claims`, and a second reading through `steamgauge second-opinion`.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};

use steamgauge_core::claimset::{self, ClaimLabel, DrawnReview, KeptReview};
use steamgauge_core::rare_subjects::{KEYWORDS, keyword_subject};

type Outcome<T> = Result<T, Box<dyn std::error::Error>>;

/// The seed every reference draw is made with, so the next review here is the next of that draw.
const SEED: u64 = 1;
const REVIEWS_PER_BATCH: usize = 40;
/// Past this a game has no more reviews to give, and a draw is one pass over its capture.
const LARGEST_DRAW: usize = 1 << 16;

fn main() -> Outcome<()> {
    let mut named = std::env::args().skip(1);
    let (Some(library), Some(reference), Some(list)) = (named.next(), named.next(), named.next())
    else {
        return Err(
            "usage: replace-deleted-reviews <library> <reference folder> <deleted.json>".into(),
        );
    };
    let deleted: BTreeMap<u32, BTreeSet<String>> = serde_json::from_slice(&std::fs::read(list)?)?;
    for (&app_id, gone) in &deleted {
        let game = Path::new(&reference).join(app_id.to_string());
        replace(Path::new(&library), app_id, &game, gone)?;
    }
    Ok(())
}

fn replace(library: &Path, app_id: u32, game: &Path, gone: &BTreeSet<String>) -> Outcome<()> {
    if let Some(gold) = files_under(&game.join("gold"))
        .into_iter()
        .find(|path| std::fs::read(path).is_ok_and(|bytes| names_any(&bytes, gone)))
    {
        return Err(format!(
            "{} holds a person's answer on a deleted review",
            gold.display()
        )
        .into());
    }

    let mut sets: Vec<(&str, Vec<DrawnReview>)> = Vec::new();
    for name in std::iter::once("").chain(claimset::TEACHING_SETS.iter().copied()) {
        sets.push((name, sample_in(&set_dir(game, name))?));
    }
    let added = next_for(library, app_id, game, &sets, gone)?;

    for (file, removed) in remove(game, gone)? {
        println!("removed\t{app_id}\t{file}\t{removed}");
    }
    for (name, sample) in &sets {
        let new: Vec<&DrawnReview> = added
            .iter()
            .filter(|(into, _)| into == name)
            .map(|(_, review)| review)
            .collect();
        if new.is_empty() {
            continue;
        }
        let mut whole: Vec<DrawnReview> = sample
            .iter()
            .filter(|review| !gone.contains(&review.id))
            .chain(new.iter().copied())
            .cloned()
            .collect();
        whole.sort_by(|left, right| left.id.cmp(&right.id));
        let dir = set_dir(game, name);
        let answered = claimset::answered_reviews(&dir, &whole)?;
        claimset::write_set_handing_out(&dir, &whole, REVIEWS_PER_BATCH, &answered)?;
    }

    let snapshot = steamgauge_core::embed::latest_snapshot(library, app_id)?;
    let ids: HashSet<String> = added.iter().map(|(_, review)| review.id.clone()).collect();
    let captured = steamgauge_core::capture::reviews_for(&snapshot, &ids)?;
    for (into, review) in &added {
        println!(
            "drawn\t{app_id}\t{}\t{}\t{}\t{}\t{}",
            if into.is_empty() { "random" } else { into },
            review.id,
            review.language,
            captured.get(&review.id).map_or(0, |found| found.created),
            review.asked_count(),
        );
    }
    Ok(())
}

/// One review for each a set lost, with the set it goes to. What the reader declines is known
/// only from a reading of the game, so where the library holds none the place goes to the
/// random set, on the lost review's side of the language split.
fn next_for<'set>(
    library: &Path,
    app_id: u32,
    game: &Path,
    sets: &[(&'set str, Vec<DrawnReview>)],
    gone: &BTreeSet<String>,
) -> Outcome<Vec<(&'set str, DrawnReview)>> {
    let read = steamgauge_core::embed::latest_snapshot(library, app_id)?
        .join("readings.parquet")
        .is_file();
    let random = sets
        .first()
        .map_or(&[][..], |(_, sample)| sample.as_slice());
    let mut taken: HashSet<String> = gone.iter().cloned().collect();
    taken.extend(
        sets.iter()
            .flat_map(|(_, sample)| sample.iter().map(|review| review.id.clone())),
    );

    let mut added: Vec<(&str, DrawnReview)> = Vec::new();
    for (name, sample) in sets {
        let lost: Vec<&DrawnReview> = sample
            .iter()
            .filter(|review| gone.contains(&review.id))
            .collect();
        if lost.is_empty() {
            continue;
        }
        let (into, drawn) = match *name {
            "" | "multilingual" => (
                *name,
                next_by_language(library, app_id, game, sample, &lost, &taken)?,
            ),
            "declined" if read => (
                *name,
                next_of(
                    |claims| {
                        Ok(claimset::draw_declined(
                            library, app_id, game, claims, SEED,
                        )?)
                    },
                    lost.len(),
                    lost.len(),
                    &taken,
                )?,
            ),
            "declined" => (
                "",
                next_by_language(library, app_id, game, random, &lost, &taken)?,
            ),
            _ => (
                "keyword",
                next_by_keyword(library, app_id, game, &lost, &taken)?,
            ),
        };
        // A set carries one mark, and some were drawn under an earlier name for it.
        let mark = sets
            .iter()
            .find(|(set, _)| *set == into)
            .and_then(|(_, sample)| sample.first())
            .map(|review| review.subset.clone());
        for mut review in drawn {
            if let Some(mark) = &mark {
                review.subset.clone_from(mark);
            }
            taken.insert(review.id.clone());
            added.push((into, review));
        }
    }
    Ok(added)
}

fn set_dir(game: &Path, name: &str) -> PathBuf {
    if name.is_empty() {
        game.to_path_buf()
    } else {
        game.join(name)
    }
}

fn sample_in(dir: &Path) -> Outcome<Vec<DrawnReview>> {
    match std::fs::read(dir.join("sample.json")) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(error.into()),
    }
}

/// The next `wanted` reviews of a ranked draw that nobody has read. A draw of more holds every
/// draw of fewer and at most one review more for each one asked, so the smallest draw holding
/// that many unread reviews holds the ones the draw itself would have taken next.
fn next_of(
    mut draw: impl FnMut(usize) -> Outcome<Vec<DrawnReview>>,
    first: usize,
    wanted: usize,
    taken: &HashSet<String>,
) -> Outcome<Vec<DrawnReview>> {
    let mut unread = |asked: usize| -> Outcome<Vec<DrawnReview>> {
        Ok(draw(asked)?
            .into_iter()
            .filter(|review| !taken.contains(&review.id))
            .collect())
    };
    let (mut short, mut enough) = (0, first.max(1));
    let mut found = unread(enough)?;
    while found.len() < wanted {
        if enough > LARGEST_DRAW {
            return Err(format!("no {wanted} unread reviews in a draw of {enough}").into());
        }
        (short, enough) = (enough, enough * 2);
        found = unread(enough)?;
    }
    while enough - short > 1 {
        let middle = short + (enough - short) / 2;
        let fewer = unread(middle)?;
        if fewer.len() < wanted {
            short = middle;
        } else {
            (enough, found) = (middle, fewer);
        }
    }
    Ok(found)
}

/// English and the rest are two draws, so each side replaces its own. `sample` is the set drawn
/// for, which gives the mark and says how far down the ranking its side has been taken.
fn next_by_language(
    library: &Path,
    app_id: u32,
    game: &Path,
    sample: &[DrawnReview],
    lost: &[&DrawnReview],
    taken: &HashSet<String>,
) -> Outcome<Vec<DrawnReview>> {
    let Some(subset) = sample.first().map(|review| review.subset.as_str()) else {
        return Err(format!("{} has no random set to draw for", game.display()).into());
    };
    let mut drawn = Vec::new();
    for (english, share) in [(true, 1.0), (false, 0.0)] {
        let wanted = lost
            .iter()
            .filter(|review| (review.language == "english") == english)
            .count();
        if wanted == 0 {
            continue;
        }
        let held = sample
            .iter()
            .filter(|review| (review.language == "english") == english)
            .count();
        let mut unread = taken.clone();
        unread.extend(drawn.iter().map(|review: &DrawnReview| review.id.clone()));
        drawn.extend(next_of(
            |reviews| {
                Ok(claimset::draw(
                    library, app_id, reviews, share, SEED, subset, game,
                )?)
            },
            held + wanted,
            wanted,
            &unread,
        )?);
    }
    Ok(drawn)
}

/// The subject whose keywords the lost claim holds, else the subject its label names where that
/// one has keywords, else any: the round-robin order then decides.
fn next_by_keyword(
    library: &Path,
    app_id: u32,
    game: &Path,
    lost: &[&DrawnReview],
    taken: &HashSet<String>,
) -> Outcome<Vec<DrawnReview>> {
    let mut labels: Vec<ClaimLabel> = Vec::new();
    for name in claimset::TEACHING_SETS {
        if let Ok(bytes) = std::fs::read(game.join(name).join("labels.json")) {
            labels.extend(serde_json::from_slice::<Vec<ClaimLabel>>(&bytes)?);
        }
    }
    let mut by_subject: BTreeMap<Vec<String>, usize> = BTreeMap::new();
    for review in lost {
        let held = review
            .claims
            .iter()
            .filter(|claim| review.asks(claim.index))
            .find_map(|claim| keyword_subject(&claim.text));
        let labelled = || {
            labels
                .iter()
                .filter(|label| label.review_id == review.id)
                .find_map(|label| {
                    KEYWORDS
                        .iter()
                        .find(|keywords| keywords.subject == label.subject)
                })
                .map(|keywords| keywords.subject)
        };
        let only: Vec<String> = held
            .or_else(labelled)
            .map(str::to_owned)
            .into_iter()
            .collect();
        *by_subject.entry(only).or_default() += 1;
    }

    let mut taken = taken.clone();
    let mut drawn = Vec::new();
    for (only, wanted) in by_subject {
        let next = next_of(
            |claims| {
                Ok(claimset::draw_by_keyword(library, app_id, game, claims, SEED, &only)?.drawn)
            },
            wanted,
            wanted,
            &taken,
        )?;
        taken.extend(next.iter().map(|review| review.id.clone()));
        drawn.extend(next);
    }
    Ok(drawn)
}

fn files_under(dir: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut dirs = vec![dir.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for path in entries.filter_map(Result::ok).map(|entry| entry.path()) {
            if path.is_dir() {
                dirs.push(path);
            } else {
                files.push(path);
            }
        }
    }
    files.sort();
    files
}

fn names_any(bytes: &[u8], gone: &BTreeSet<String>) -> bool {
    let text = String::from_utf8_lossy(bytes);
    gone.iter().any(|id| text.contains(&format!("\"{id}\"")))
}

/// A labels file without the labels of deleted reviews, and how many it lost. The file is what is
/// published and older builds wrote fields this one leaves out, so the labels that stay keep
/// their bytes.
fn labels_without(bytes: &[u8], gone: &BTreeSet<String>) -> Outcome<(Vec<u8>, usize)> {
    let text = std::str::from_utf8(bytes)?;
    let (list, after) = text.split_at(text.rfind(']').map_or(0, |end| end + 1));
    let labels = list
        .strip_prefix("[\n")
        .and_then(|rest| rest.strip_suffix("\n  }\n]"))
        .ok_or("not a list of labels, one to a block")?;
    let mut left = Vec::new();
    let mut removed = 0;
    for label in labels.split("\n  },\n") {
        let whole = format!("{label}\n  }}");
        if gone.contains(&serde_json::from_str::<ClaimLabel>(&whole)?.review_id) {
            removed += 1;
        } else {
            left.push(whole);
        }
    }
    let list = if left.is_empty() {
        "[]".to_owned()
    } else {
        format!("[\n{}\n]", left.join(",\n"))
    };
    Ok((format!("{list}{after}").into_bytes(), removed))
}

/// Every file of the game that names a deleted review, with how many entries it loses. A person's
/// answers are never rewritten, and nothing is written unless every file can be.
fn remove(game: &Path, gone: &BTreeSet<String>) -> Outcome<Vec<(String, usize)>> {
    let mut rewritten: Vec<(PathBuf, Vec<u8>, usize)> = Vec::new();
    let answers = game.join("gold");
    for path in files_under(game) {
        let bytes = std::fs::read(&path)?;
        if path.starts_with(&answers) || !names_any(&bytes, gone) {
            continue;
        }
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("");
        let (left, removed) = match name {
            "sample.json" => {
                let mut sample: Vec<DrawnReview> = serde_json::from_slice(&bytes)?;
                let before = sample.len();
                sample.retain(|review| !gone.contains(&review.id));
                (serde_json::to_vec_pretty(&sample)?, before - sample.len())
            }
            "labels.json" => labels_without(&bytes, gone)
                .map_err(|error| format!("{}: {error}", path.display()))?,
            claimset::REVIEWS => {
                let text = String::from_utf8(bytes)?;
                let mut left = String::new();
                let mut removed = 0;
                for line in text.lines().filter(|line| !line.trim().is_empty()) {
                    if gone.contains(&serde_json::from_str::<KeptReview>(line)?.review_id) {
                        removed += 1;
                    } else {
                        left.push_str(line);
                        left.push('\n');
                    }
                }
                (left.into_bytes(), removed)
            }
            _ => {
                let mut entries: Vec<serde_json::Value> = serde_json::from_slice(&bytes)?;
                let before = entries.len();
                entries.retain(|entry| {
                    !entry
                        .get("review_id")
                        .and_then(serde_json::Value::as_str)
                        .is_some_and(|id| gone.contains(id))
                });
                (serde_json::to_vec_pretty(&entries)?, before - entries.len())
            }
        };
        if removed == 0 {
            return Err(format!(
                "{} names a deleted review where none is looked for",
                path.display()
            )
            .into());
        }
        rewritten.push((path, left, removed));
    }

    let mut report = Vec::new();
    for (path, left, removed) in rewritten {
        steamgauge_core::whole_file::write(&path, &left)?;
        let file = path.strip_prefix(game).unwrap_or(&path);
        report.push((file.to_string_lossy().replace('\\', "/"), removed));
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn review(id: &str) -> DrawnReview {
        DrawnReview {
            id: id.to_owned(),
            app_id: 7,
            language: "english".to_owned(),
            subset: "random".to_owned(),
            claims: Vec::new(),
            asked: None,
            text: String::new(),
        }
    }

    fn label(id: &str) -> ClaimLabel {
        ClaimLabel {
            review_id: id.to_owned(),
            index: 0,
            app_id: 7,
            language: "english".to_owned(),
            subset: "random".to_owned(),
            start: 0,
            end: 4,
            taxonomy: "sheet".to_owned(),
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

    #[test]
    fn the_next_reviews_are_the_first_unread_ones_of_the_ranking_from_either_side() {
        let ranked = ["a", "gone", "b", "c", "d", "e"];
        let draw = |wanted: usize| -> Outcome<Vec<DrawnReview>> {
            Ok(ranked.iter().take(wanted).map(|id| review(id)).collect())
        };
        let taken: HashSet<String> = ["a", "gone", "b"].map(str::to_owned).into();
        for first in [1, 4, 6] {
            let next = next_of(draw, first, 2, &taken).unwrap();
            let ids: Vec<&str> = next.iter().map(|review| review.id.as_str()).collect();
            assert_eq!(ids, ["c", "d"], "starting from a draw of {first}");
        }
        assert!(
            next_of(draw, 1, 4, &taken).is_err(),
            "a ranking with three unread reviews has no four to give"
        );
    }

    #[test]
    fn a_deleted_review_leaves_every_file_of_its_game_but_a_persons_answers() {
        let root = steamgauge_stand_ins::tempdir::Dir::new();
        let game = root.path().join("7");
        for set in [game.clone(), game.join("opus")] {
            std::fs::create_dir_all(set.join("batches")).unwrap();
            std::fs::write(
                set.join("sample.json"),
                serde_json::to_vec_pretty(&[review("gone"), review("kept")]).unwrap(),
            )
            .unwrap();
            std::fs::write(
                set.join("labels.json"),
                serde_json::to_vec_pretty(&[label("gone"), label("kept"), label("gone")]).unwrap(),
            )
            .unwrap();
            std::fs::write(
                set.join("batches").join("batch-000.json"),
                r#"[{"review_id": "gone", "review": "Fine."}, {"review_id": "kept", "review": "Good."}]"#,
            )
            .unwrap();
        }
        std::fs::write(
            game.join(claimset::REVIEWS),
            "{\"review_id\":\"gone\",\"language\":\"english\",\"text\":\"Fine.\"}\n\
             {\"review_id\":\"kept\",\"language\":\"english\",\"text\":\"Good.\"}\n",
        )
        .unwrap();
        std::fs::write(game.join("game.json"), r#"{"headset_only": false}"#).unwrap();
        let answer = game.join("gold").join("someone").join("labels.json");
        std::fs::create_dir_all(answer.parent().unwrap()).unwrap();
        std::fs::write(
            &answer,
            serde_json::to_vec_pretty(&[label("gone")]).unwrap(),
        )
        .unwrap();
        let gone: BTreeSet<String> = ["gone".to_owned()].into();

        let report = remove(&game, &gone).unwrap();
        assert_eq!(
            report,
            [
                ("batches/batch-000.json", 1),
                ("labels.json", 2),
                ("opus/batches/batch-000.json", 1),
                ("opus/labels.json", 2),
                ("opus/sample.json", 1),
                ("reviews.jsonl", 1),
                ("sample.json", 1),
            ]
            .map(|(file, removed)| (file.to_owned(), removed))
        );
        for file in files_under(&game)
            .into_iter()
            .filter(|file| *file != answer)
        {
            let left = std::fs::read(&file).unwrap();
            assert!(
                !names_any(&left, &gone),
                "{} still names it",
                file.display()
            );
            assert!(
                file.ends_with("game.json") || names_any(&left, &["kept".to_owned()].into()),
                "{} lost a review nobody deleted",
                file.display()
            );
        }
        assert_eq!(
            std::fs::read(game.join("labels.json")).unwrap(),
            serde_json::to_vec_pretty(&[label("kept")]).unwrap()
        );
        assert!(
            remove(&game, &gone).unwrap().is_empty(),
            "a second run finds nothing"
        );
        assert!(
            names_any(&std::fs::read(&answer).unwrap(), &gone),
            "a person's answer is nobody's to take out"
        );

        let kept: BTreeSet<String> = ["kept".to_owned()].into();
        std::fs::write(
            game.join("labels.json"),
            serde_json::to_vec(&[label("kept")]).unwrap(),
        )
        .unwrap();
        assert!(
            remove(&game, &kept).is_err(),
            "labels written another way would be rewritten whole"
        );
        assert!(
            names_any(&std::fs::read(game.join(claimset::REVIEWS)).unwrap(), &kept),
            "a refused run wrote a file"
        );
    }

    #[test]
    fn the_labels_that_stay_keep_their_bytes() {
        let block = |id: &str, also: &str| {
            format!(
                "  {{\n    \"review_id\": \"{id}\",\n    \"index\": 0,\n    \"app_id\": 7,\n    \
                 \"language\": \"english\",\n    \"subset\": \"random\",\n    \"start\": 0,\n    \
                 \"end\": 4,\n    \"taxonomy\": \"\",\n    \"produced_by\": \"a-labeller\",\n    \
                 \"subject\": \"gameplay\",\n    \"polarity\": \"praise\",\n    \"ironic\": false,\n    \
                 \"confidence\": \"high\",\n    \"ambiguous\": false,\n    \"split_wrong\": false{also}\n  }}"
            )
        };
        let also = ",\n    \"also\": [\n      {\n        \"subject\": \"audio\",\n        \
                    \"polarity\": \"praise\"\n      },\n      {\n        \"subject\": \"story\",\n        \
                    \"polarity\": \"complaint\"\n      }\n    ]";
        let gone: BTreeSet<String> = ["gone".to_owned()].into();
        let file = format!(
            "[\n{},\n{},\n{},\n{}\n]\n",
            block("first", also),
            block("gone", also),
            block("gone", ""),
            block("last", "")
        );
        let (left, removed) = labels_without(file.as_bytes(), &gone).unwrap();
        assert_eq!(removed, 2);
        assert_eq!(
            String::from_utf8(left).unwrap(),
            format!("[\n{},\n{}\n]\n", block("first", also), block("last", "")),
            "an empty field an older build wrote, and the line the file ends on, stay"
        );
        let none = format!("[\n{}\n]", block("gone", ""));
        assert_eq!(
            labels_without(none.as_bytes(), &gone).unwrap(),
            (b"[]".to_vec(), 1),
            "the last label of a set leaves a list"
        );
    }
}
