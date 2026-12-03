//! Does a drawn handout still name the claims this build cuts?
//!
//! A label carries the byte span of its claim. A span this build no longer cuts is dropped from
//! every measurement, so a handout of such spans is a labelling run that cannot be scored. Spans
//! are checked against the capture, not the `batches/` copy, whose claims are rejoined text and
//! make every markup-heavy review look moved.
//!
//!     cargo run --release -p steamgauge-core --example check-draws -- reference/claims data

use std::collections::HashMap;

use steamgauge_core::{figure_text::thousands, read::Depth};

#[derive(serde::Deserialize)]
struct Drawn {
    id: String,
    claims: Vec<Span>,
    /// Claims this draw asks about. A revisit hands over the whole review but asks about a few of
    /// its claims, and counting the rest would flag a draw that is not at risk.
    #[serde(default)]
    asked: Option<Vec<u16>>,
}

#[derive(serde::Deserialize)]
struct Span {
    index: u16,
    start: usize,
    end: usize,
    text: String,
}

#[derive(serde::Deserialize)]
struct Handed {
    review_id: String,
    review: String,
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let root = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "reference/claims".to_owned());
    let library =
        std::path::PathBuf::from(std::env::args().nth(2).unwrap_or_else(|| "data".to_owned()));
    // The random draw and the subsets drawn since are each a handout to label, so each is checked.
    let mut games: Vec<std::path::PathBuf> = Vec::new();
    for game in std::fs::read_dir(&root)?.filter_map(|entry| entry.ok().map(|found| found.path())) {
        if !game.is_dir() {
            continue;
        }
        for subset in std::fs::read_dir(&game)?.filter_map(|entry| entry.ok().map(|e| e.path())) {
            if subset.is_dir() && subset.join("sample.json").is_file() {
                games.push(subset);
            }
        }
        games.push(game);
    }
    games.sort();

    let mut total = 0_usize;
    let mut stale = 0_usize;
    let mut retidied = 0_usize;
    let mut unread = 0_usize;
    for game in games {
        let sample = game.join("sample.json");
        if !sample.is_file() {
            continue;
        }
        let drawn: Vec<Drawn> = serde_json::from_slice(&std::fs::read(&sample)?)?;
        // The capture, not the handout beside it: spans are ranges into the review as captured.
        let wanted: std::collections::HashSet<&str> =
            drawn.iter().map(|review| review.id.as_str()).collect();
        let texts = match captured(&library, &game, &wanted) {
            Ok(found) if !found.is_empty() => found,
            _ => handed_out(&game.join("batches"))?,
        };
        let mut held = 0_usize;
        let mut moved = 0_usize;
        let mut tidied = 0_usize;
        let mut missing = 0_usize;
        for review in &drawn {
            let Some(text) = texts.get(&review.id) else {
                missing += review.claims.len();
                continue;
            };
            // A span is a byte range into the captured review, which is what a label carries. The
            // claim's text is the tidied piece, so the two are checked apart: a span no longer cut
            // cannot be scored, a text that reads differently is only the tidying.
            let spans = Depth::Deep.spans_of(text);
            for claim in &review.claims {
                if review
                    .asked
                    .as_ref()
                    .is_some_and(|asked| !asked.contains(&claim.index))
                {
                    continue;
                }
                held += 1;
                if !spans
                    .iter()
                    .any(|span| span.start == claim.start && span.end == claim.end)
                {
                    moved += 1;
                } else if text.get(claim.start..claim.end) != Some(claim.text.as_str()) {
                    tidied += 1;
                }
            }
        }
        total += held;
        stale += moved;
        retidied += tidied;
        unread += missing;
        if moved > 0 {
            let subset = game.file_name().unwrap_or_default().to_string_lossy();
            let name = match app_of(&game) {
                Some(app) if subset != app.to_string() => format!("{app} {subset}"),
                Some(app) => app.to_string(),
                None => subset.into_owned(),
            };
            println!(
                "{name}: {} of {} claims are not what this build cuts there",
                thousands(moved as u64),
                thousands(held as u64)
            );
        }
    }

    println!(
        "\n{} drawn claims checked, {} the splitter no longer cuts as drawn",
        thousands(total as u64),
        thousands(stale as u64)
    );
    if retidied > 0 {
        println!(
            "{} are cut in the same place and tidied differently, which scores fine",
            thousands(retidied as u64)
        );
    }
    if unread > 0 {
        println!(
            "{} could not be checked: the text they index is not on this machine",
            thousands(unread as u64)
        );
    }
    Ok(())
}

fn app_of(dir: &std::path::Path) -> Option<u32> {
    let named = |path: &std::path::Path| {
        let name = path.file_name().and_then(|name| name.to_str())?;
        name.parse::<u32>().ok()
    };
    named(dir).or_else(|| dir.parent().and_then(named))
}

fn captured(
    library: &std::path::Path,
    game: &std::path::Path,
    wanted: &std::collections::HashSet<&str>,
) -> Result<HashMap<String, String>, Box<dyn std::error::Error>> {
    let app_id = app_of(game).ok_or("no app id in the path of this draw")?;
    let mut snapshots: Vec<std::path::PathBuf> =
        std::fs::read_dir(library.join(format!("appid={app_id}")))?
            .filter_map(|entry| entry.ok().map(|found| found.path()))
            .filter(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with("snapshot="))
            })
            .collect();
    snapshots.sort();
    let Some(snapshot) = snapshots.pop() else {
        return Ok(HashMap::new());
    };
    let mut texts = HashMap::new();
    steamgauge_core::capture::for_each_row(&snapshot, |row, text| {
        if wanted.contains(row.recommendationid.as_str()) {
            texts.insert(row.recommendationid, text.to_owned());
        }
        Ok(())
    })?;
    Ok(texts)
}

fn handed_out(
    batches: &std::path::Path,
) -> Result<HashMap<String, String>, Box<dyn std::error::Error>> {
    let mut texts = HashMap::new();
    let Ok(entries) = std::fs::read_dir(batches) else {
        return Ok(texts);
    };
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        if path.extension().is_none_or(|kind| kind != "json") {
            continue;
        }
        let handed: Vec<Handed> = serde_json::from_slice(&std::fs::read(&path)?)?;
        for review in handed {
            texts.insert(review.review_id, review.review);
        }
    }
    Ok(texts)
}
