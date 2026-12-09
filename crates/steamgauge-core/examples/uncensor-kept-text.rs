//! Puts the web API's text over every kept review that holds Steam's censor marks.
//!
//! Moves the labels of such a review onto their bytes in the new text. A review with no copy in
//! the library, edited since, or cut into other claims by the plain text keeps its line and is
//! listed. A second run changes nothing.
//!
//!     cargo run --release --locked -p steamgauge-core --example uncensor-kept-text -- \
//!         data reference/claims

use std::collections::{BTreeMap, HashSet};
use std::path::Path;

use steamgauge_core::claimset::kept_reviews;
use steamgauge_core::drawn_text::{Uncensored, api_texts, uncensor};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut named = std::env::args().skip(1);
    let (Some(library), Some(root)) = (named.next(), named.next()) else {
        return Err("usage: uncensor-kept-text <library> <reference folder>".into());
    };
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
        if censored.is_empty() {
            continue;
        }
        let api = api_texts(Path::new(&library), app_id, &censored).unwrap_or_default();
        let done = uncensor(&game, &api)?;
        total.add(Uncensored {
            left: done
                .left
                .into_iter()
                .map(|(id, why)| (format!("{app_id}/{id}"), why))
                .collect(),
            ..done
        });
    }
    println!("uncensored {}", total.uncensored);
    println!("labels_moved {}", total.labels_moved);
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
