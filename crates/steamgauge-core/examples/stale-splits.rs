//! How much of what labellers called a bad split this build still splits that way.
//!
//! Re-cuts each flagged claim's review with this build's splitter. Broken out by draw subset,
//! because the published rate covers random draws alone and a teaching draw is chosen for being
//! hard.
//!
//!     cargo run --release -p steamgauge-core --example stale-splits -- training/data/claims.jsonl

use std::collections::HashMap;

use steamgauge_core::{figure_text::thousands, read::Depth};

#[derive(serde::Deserialize)]
struct Row {
    text: String,
    review: Option<String>,
    split_wrong: Option<bool>,
    app_id: u32,
    subset: Option<String>,
    language: Option<String>,
}

/// Whether a claim holds nothing a splitter could have cut on: no line break and at most one comma
/// of any script, so it is a sentence carrying two subjects in ordinary grammar, not a missing
/// rule.
fn no_punctuation_to_cut_on(text: &str) -> bool {
    !text.contains('\n')
        && text
            .chars()
            .filter(|c| matches!(c, ',' | '\u{FF0C}' | '\u{3001}'))
            .count()
            <= 1
}

/// Whether a claim's two halves are joined by a word rather than a mark. Cutting on the word
/// would shred every ordinary sentence using it, so this counts the shape and proposes no rule.
fn joined_by_a_conjunction(text: &str) -> bool {
    let lower = text.to_lowercase();
    ["and", "but", "although"].iter().any(|word| {
        lower
            .split(|c: char| !c.is_alphanumeric())
            .any(|part| part == *word)
    })
}

#[derive(Default)]
struct Tally {
    seen: usize,
    flagged: usize,
    still: usize,
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "training/data/claims.jsonl".to_owned());
    let show: usize = std::env::var("SHOW")
        .ok()
        .and_then(|n| n.parse().ok())
        .unwrap_or(0);

    let mut flagged = 0_usize;
    let mut still = 0_usize;
    let mut gone = 0_usize;
    let mut missing = 0_usize;
    let mut by_game: HashMap<u32, (usize, usize)> = HashMap::new();
    let mut by_subset: HashMap<String, Tally> = HashMap::new();
    let mut by_language: HashMap<String, Tally> = HashMap::new();
    let mut unreachable_by_punctuation = 0_usize;
    let mut joined = 0_usize;
    let mut shown = 0_usize;

    for line in std::fs::read_to_string(&path)?.lines() {
        let row: Row = serde_json::from_str(line)?;
        let subset = by_subset
            .entry(row.subset.clone().unwrap_or_else(|| "unsaid".to_owned()))
            .or_default();
        subset.seen += 1;
        let tongue = by_language
            .entry(row.language.clone().unwrap_or_else(|| "unsaid".to_owned()))
            .or_default();
        tongue.seen += 1;
        if row.split_wrong != Some(true) {
            continue;
        }
        subset.flagged += 1;
        tongue.flagged += 1;
        flagged += 1;
        let Some(review) = row.review.as_deref() else {
            missing += 1;
            continue;
        };
        let pieces = Depth::Deep.claims_of(review);
        let entry = by_game.entry(row.app_id).or_default();
        if pieces.iter().any(|piece| piece.as_ref() == row.text) {
            still += 1;
            entry.0 += 1;
            subset.still += 1;
            tongue.still += 1;
            if no_punctuation_to_cut_on(&row.text) {
                unreachable_by_punctuation += 1;
            }
            if joined_by_a_conjunction(&row.text) {
                joined += 1;
            }
            if shown < show {
                shown += 1;
                println!("still one piece: {:?}", row.text);
            }
        } else {
            gone += 1;
            entry.1 += 1;
        }
    }

    println!("{} claims a labeller called badly split", count(flagged));
    if missing > 0 {
        println!(
            "  {} carry no review text, so this build cannot re-cut them",
            count(missing)
        );
    }
    say_judged(still, gone);
    if still > 0 {
        #[expect(
            clippy::cast_precision_loss,
            reason = "a reference set is thousands of claims, not quadrillions"
        )]
        let share = |n: usize| 100.0 * n as f64 / still as f64;
        println!(
            "  of the ones still cut that way, {} ({:.1}%) hold no \
             line break and at most one comma, and {} ({:.1}%) join their clauses with a \
             word",
            count(unreachable_by_punctuation),
            share(unreachable_by_punctuation),
            count(joined),
            share(joined)
        );
    }
    breakdown(by_subset, by_game);
    // A splitter written for one language's punctuation can be much worse in another, and the
    // pooled rate is mostly a statement about English.
    table("\nby language", by_language, 100);
    Ok(())
}

fn count(claims: usize) -> String {
    thousands(claims as u64)
}

fn say_judged(still: usize, gone: usize) {
    let judged = still + gone;
    if judged > 0 {
        #[expect(
            clippy::cast_precision_loss,
            reason = "a reference set is thousands of claims, not quadrillions"
        )]
        let share = |n: usize| 100.0 * n as f64 / judged as f64;
        println!(
            "  {} are still one piece ({:.1}%)",
            count(still),
            share(still)
        );
        println!(
            "  {} are cut differently now ({:.1}%)",
            count(gone),
            share(gone)
        );
    }
}

fn breakdown(by_subset: HashMap<String, Tally>, by_game: HashMap<u32, (usize, usize)>) {
    table("", by_subset, 0);

    let mut worst: Vec<(u32, (usize, usize))> = by_game.into_iter().collect();
    worst.sort_by_key(|(_, (still, _))| std::cmp::Reverse(*still));
    for (app_id, (still, gone)) in worst.into_iter().take(8) {
        println!(
            "  app {app_id}: {} still, {} fixed",
            count(still),
            count(gone)
        );
    }
}

fn table(title: &str, tallies: HashMap<String, Tally>, floor: usize) {
    let mut draws: Vec<(String, Tally)> = tallies
        .into_iter()
        .filter(|(_, tally)| tally.seen >= floor)
        .collect();
    draws.sort_by_key(|(_, tally)| std::cmp::Reverse(tally.seen));
    if !title.is_empty() {
        println!("{title}");
    }
    println!("\n            claims  called badly split  still cut that way");
    for (name, tally) in draws {
        #[expect(
            clippy::cast_precision_loss,
            reason = "a reference set is thousands of claims, not quadrillions"
        )]
        let share = |n: usize| 100.0 * n as f64 / tally.seen.max(1) as f64;
        println!(
            "{name:>12} {:>7} {:>9} ({:>4.1}%) {:>9} ({:>4.1}%)",
            count(tally.seen),
            count(tally.flagged),
            share(tally.flagged),
            count(tally.still),
            share(tally.still),
        );
    }
}
