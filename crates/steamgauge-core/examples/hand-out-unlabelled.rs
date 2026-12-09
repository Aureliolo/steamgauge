//! Hands out again the reviews whose labels an uncensoring dropped, in each set's own layout, so
//! `steamgauge ingest-claims --to <set>` takes the answers back as it does for any labeller.
//!
//! A review goes out whole, since ingest keeps a label only for a claim the sample asks about and
//! a narrowed sample would drop the set's other labels. Where the game has a second reading
//! (`second/`) holding a pending review without labels for it, that review is handed out there too.
//!
//!     cargo run --release --locked -p steamgauge-core --example hand-out-unlabelled -- \
//!         reference/claims unlabelled.json

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::Path;

use steamgauge_core::claimset::{self, DrawnReview};

const REVIEWS_PER_BATCH: usize = 40;

type Outcome<T> = Result<T, Box<dyn std::error::Error>>;

#[derive(serde::Deserialize)]
struct Pending {
    app_id: u32,
    set: String,
    review_id: String,
}

fn main() -> Outcome<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [reference, unlabelled] = args.as_slice() else {
        eprintln!("usage: hand-out-unlabelled <reference claims folder> <unlabelled.json>");
        std::process::exit(2);
    };
    let pending: Vec<Pending> = serde_json::from_slice(&std::fs::read(unlabelled)?)?;
    let mut by_set: BTreeMap<(u32, String), BTreeSet<String>> = BTreeMap::new();
    for claim in pending {
        by_set
            .entry((claim.app_id, claim.set))
            .or_default()
            .insert(claim.review_id);
    }
    for ((app_id, set), ids) in by_set {
        let game = Path::new(reference).join(app_id.to_string());
        let dir = if set == "." {
            game.clone()
        } else {
            game.join(&set)
        };
        hand_out(&dir, &ids)?;
        if set == "." && game.join("second").join("sample.json").exists() {
            hand_out_second(&game.join("second"), &ids)?;
        }
    }
    Ok(())
}

fn sample(dir: &Path) -> Outcome<Vec<DrawnReview>> {
    Ok(serde_json::from_slice(&std::fs::read(
        dir.join("sample.json"),
    )?)?)
}

fn hand_out(dir: &Path, ids: &BTreeSet<String>) -> Outcome<()> {
    let drawn = sample(dir)?;
    let answered: HashSet<String> = drawn
        .iter()
        .filter(|review| !ids.contains(&review.id))
        .map(|review| review.id.clone())
        .collect();
    let report = claimset::write_set_handing_out(dir, &drawn, REVIEWS_PER_BATCH, &answered)?;
    println!(
        "{}  {} reviews  {} claims  {} batches",
        dir.display(),
        report.reviews,
        report.claims,
        report.batches
    );
    Ok(())
}

/// Only reviews the second reading has not fully labelled go out: the rest need nothing.
fn hand_out_second(dir: &Path, ids: &BTreeSet<String>) -> Outcome<()> {
    let drawn = sample(dir)?;
    let read = claimset::answered_reviews(dir, &drawn)?;
    let wanted: BTreeSet<String> = drawn
        .iter()
        .filter(|review| ids.contains(&review.id) && !read.contains(&review.id))
        .map(|review| review.id.clone())
        .collect();
    if wanted.is_empty() {
        return Ok(());
    }
    hand_out(dir, &wanted)
}
