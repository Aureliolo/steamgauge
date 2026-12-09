//! A training pool's censored reviews put back to the words their writers wrote.
//!
//! Steam's store text holds a censor mark for each character of a swear word. The web API's
//! text in the library holds the word. A review is rewritten only where the library text, cut as a
//! pool is cut, holds the pool's words with each mark standing for any one character.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::{BufRead as _, Write};
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::Result;

const CENSORED: char = '\u{2665}';

/// The pool's fields in the order `steamgauge export-pool` and its headset join wrote them.
#[derive(Debug, Serialize, Deserialize)]
struct Row {
    app_id: u32,
    claim_index: u16,
    language: String,
    review: String,
    review_id: String,
    review_offset: usize,
    subset: String,
    text: String,
    headset_only: serde_json::Value,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Uncensored {
    pub reviews: usize,
    pub rows: usize,
    pub uncensored: usize,
    pub missing_from_library: usize,
    pub not_matching: usize,
    pub dropped: usize,
    pub rows_still_marked: usize,
}

fn same_words(marked: &str, plain: &str) -> bool {
    let mut plain = plain.chars();
    marked.chars().all(|ch| {
        plain
            .next()
            .is_some_and(|other| ch == other || ch == CENSORED)
    }) && plain.next().is_none()
}

/// The claims the library text is cut into, or `None` where they do not hold the marked review's
/// words.
#[must_use]
pub fn plain_claims(marked_review: &str, library_text: &str) -> Option<Vec<String>> {
    let claims: Vec<String> = crate::claims::split(library_text)
        .into_iter()
        .map(std::borrow::Cow::into_owned)
        .collect();
    same_words(marked_review, &claims.join(" ")).then_some(claims)
}

fn rows_of(first: &Row, claims: &[String]) -> Vec<Row> {
    let around = claims.join(" ");
    let mut at = 0;
    claims
        .iter()
        .enumerate()
        .map(|(index, claim)| {
            let offset = at;
            at += claim.len() + 1;
            Row {
                app_id: first.app_id,
                claim_index: u16::try_from(index).unwrap_or(u16::MAX),
                language: first.language.clone(),
                review: around.clone(),
                review_id: first.review_id.clone(),
                review_offset: offset,
                subset: first.subset.clone(),
                text: claim.clone(),
                headset_only: first.headset_only.clone(),
            }
        })
        .collect()
}

/// Writes the pool at `input` to `out`, each censored review from the library under `library`.
///
/// A review it cannot match is dropped where its rows hold a mark, and keeps its rows otherwise.
///
/// # Errors
///
/// Fails if the pool cannot be read or written, or a game's capture cannot be read. A game with
/// no capture leaves its reviews as they are.
pub fn uncensor_pool(input: &Path, library: &Path, out: &mut impl Write) -> Result<Uncensored> {
    let mut groups: Vec<Vec<(String, Row)>> = Vec::new();
    for line in std::io::BufReader::new(std::fs::File::open(input)?).lines() {
        let line = line?;
        let row: Row = serde_json::from_str(&line)?;
        match groups.last_mut() {
            Some(group)
                if group[0].1.app_id == row.app_id && group[0].1.review_id == row.review_id =>
            {
                group.push((line, row));
            }
            _ => groups.push(vec![(line, row)]),
        }
    }

    let mut wanted: BTreeMap<u32, BTreeSet<&str>> = BTreeMap::new();
    for group in &groups {
        if group.iter().any(|(_, row)| row.review.contains(CENSORED)) {
            wanted
                .entry(group[0].1.app_id)
                .or_default()
                .insert(group[0].1.review_id.as_str());
        }
    }
    let mut texts: HashMap<(u32, String), String> = HashMap::new();
    for (&app_id, ids) in &wanted {
        let snapshot = match crate::embed::latest_snapshot(library, app_id) {
            Ok(snapshot) => snapshot,
            Err(crate::Error::NoCapture { .. }) => continue,
            Err(error) => return Err(error),
        };
        crate::capture::for_each_body(&snapshot, |id, _, body| {
            if ids.contains(id) {
                texts.insert((app_id, id.to_owned()), body.to_owned());
            }
            Ok(())
        })?;
    }

    let mut report = Uncensored::default();
    for group in &groups {
        let first = &group[0].1;
        let mut replaced: Option<Vec<Row>> = None;
        if group.iter().any(|(_, row)| row.review.contains(CENSORED)) {
            match texts.get(&(first.app_id, first.review_id.clone())) {
                None => report.missing_from_library += 1,
                Some(text) => match plain_claims(&first.review, text) {
                    None => report.not_matching += 1,
                    Some(claims) => {
                        // Marks the writer typed are in the library text too and change nothing.
                        report.uncensored += usize::from(claims.join(" ") != first.review);
                        replaced = Some(rows_of(first, &claims));
                    }
                },
            }
        }
        if let Some(rows) = replaced {
            report.reviews += 1;
            for row in rows {
                report.rows += 1;
                report.rows_still_marked += usize::from(row.text.contains(CENSORED));
                writeln!(out, "{}", serde_json::to_string(&row)?)?;
            }
        } else if group
            .iter()
            .any(|(_, row)| row.review.contains(CENSORED) || row.text.contains(CENSORED))
        {
            // Left under marks that no library text confirms as the writer's own.
            report.dropped += 1;
        } else {
            report.reviews += 1;
            for (line, row) in group {
                report.rows += 1;
                report.rows_still_marked += usize::from(row.text.contains(CENSORED));
                writeln!(out, "{line}")?;
            }
        }
    }
    out.flush()?;
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEARTS: &str = "\u{2665}\u{2665}\u{2665}\u{2665}";

    #[test]
    fn a_review_cut_from_the_library_text_holds_the_marked_words() {
        let marked = format!("This game is {HEARTS} good. The music is far too loud.");
        let plain = "This game is damn good. The music is far too loud.";
        let claims = plain_claims(&marked, plain).unwrap();
        assert_eq!(claims.join(" "), plain);
        assert!(claims.iter().all(|claim| !claim.contains(CENSORED)));
    }

    #[test]
    fn a_writers_own_heart_is_not_a_mark() {
        let text = "I love this game \u{2665} so much.";
        assert!(plain_claims(text, text).is_some());
        assert!(plain_claims(text, "I love this game x so much.").is_some());
        assert!(plain_claims("I love this game x so much.", text).is_none());
    }

    #[test]
    fn a_review_whose_library_text_differs_is_left_alone() {
        let marked = format!("This game is {HEARTS} good.");
        assert!(plain_claims(&marked, "This game is damn good!").is_none());
        assert!(plain_claims(&marked, "This game is da good.").is_none());
    }

    #[test]
    fn a_pool_row_is_written_with_its_fields_in_their_order() {
        let first = Row {
            app_id: 7,
            claim_index: 0,
            language: "english".to_owned(),
            review: String::new(),
            review_id: "9".to_owned(),
            subset: "pool".to_owned(),
            review_offset: 0,
            text: String::new(),
            headset_only: serde_json::json!(false),
        };
        let claims = vec![
            "It is damn good.".to_owned(),
            "The music is fine.".to_owned(),
        ];
        let rows = rows_of(&first, &claims);
        assert_eq!(rows[1].review_offset, claims[0].len() + 1);
        assert_eq!(
            serde_json::to_string(&rows[0]).unwrap(),
            "{\"app_id\":7,\"claim_index\":0,\"language\":\"english\",\"review\":\"It is damn good. The music is fine.\",\"review_id\":\"9\",\"review_offset\":0,\"subset\":\"pool\",\"text\":\"It is damn good.\",\"headset_only\":false}"
        );
    }
}
