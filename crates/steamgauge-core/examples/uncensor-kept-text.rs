//! Puts the web API's text over every kept review that holds Steam's censor marks.
//!
//! Moves the labels of such a review onto their claims in the new text. A review with no copy in
//! the library, or edited since, keeps its line and is listed. Where the plain text cuts other
//! claims, a label follows the claim of its own characters, and the claims no label answers are
//! written to the third argument. Every `sample.json` holding marks over words the kept text reads
//! plainly is rewritten with the plain claim text. A second run changes nothing.
//!
//!     cargo run --release --locked -p steamgauge-core --example uncensor-kept-text -- \
//!         data reference/claims [unlabelled.json]

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

use steamgauge_core::claimset::kept_reviews;
use steamgauge_core::drawn_text::{Uncensored, api_texts, uncensor};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut named = std::env::args().skip(1);
    let (Some(library), Some(root)) = (named.next(), named.next()) else {
        return Err(
            "usage: uncensor-kept-text <library> <reference folder> [unlabelled.json]".into(),
        );
    };
    let listing = named.next();
    let mut unlabelled: Vec<serde_json::Value> = Vec::new();
    let mut games: Vec<_> = std::fs::read_dir(Path::new(&root))?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect();
    games.sort();
    let mut total = Uncensored::default();
    for game in games {
        let Some(app_id) = game
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| name.parse::<u32>().ok())
        else {
            continue;
        };
        let censored: HashSet<String> = match kept_reviews(&game) {
            Ok(kept) => kept
                .into_values()
                .filter(|review| review.text.contains('\u{2665}'))
                .map(|review| review.review_id)
                .collect(),
            Err(steamgauge_core::Error::NoKeptText { .. }) => continue,
            Err(error) => return Err(error.into()),
        };
        let api = if censored.is_empty() {
            HashMap::new()
        } else {
            api_texts(Path::new(&library), app_id, &censored).unwrap_or_default()
        };
        let done = uncensor(&game, &api)?;
        for claim in &done.unlabelled {
            let mut entry = serde_json::to_value(claim)?;
            entry["app_id"] = app_id.into();
            unlabelled.push(entry);
        }
        total.add(Uncensored {
            unlabelled: Vec::new(),
            left: done
                .left
                .into_iter()
                .map(|(id, why)| (format!("{app_id}/{id}"), why))
                .collect(),
            ..done
        });
    }
    println!("uncensored {}", total.uncensored);
    println!("recut {}", total.recut);
    println!("sample_claims {}", total.samples);
    println!("labels_moved {}", total.labels_moved);
    println!("labels_dropped {}", total.labels_dropped);
    println!("unlabelled {}", unlabelled.len());
    if let Some(listing) = listing {
        std::fs::write(listing, serde_json::to_vec_pretty(&unlabelled)?)?;
    }
    let mut by_reason: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for (id, why) in &total.left {
        by_reason.entry(why.name()).or_default().push(id);
    }
    println!("left {}", total.left.len());
    for (why, ids) in by_reason {
        println!("  {why}: {}", ids.len());
        for id in ids {
            println!("    {id}");
        }
    }
    Ok(())
}
