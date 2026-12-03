//! Does every reading say what its own rows hold?
//!
//! `reading.json` holds the counts every rate is built from and `readings.parquet` one row per
//! claim, and nothing else checks that they agree. Rows, declines, order and reviews must
//! reconcile.
//!
//!     cargo run --release -p steamgauge-core --example check-readings -- data

use std::collections::HashMap;

use steamgauge_core::{figure_text::thousands, read::ReadReport};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let root = std::env::args().nth(1).unwrap_or_else(|| "data".to_owned());
    let mut checked = 0_usize;
    let mut complained = 0_usize;

    let mut games: Vec<std::path::PathBuf> = std::fs::read_dir(&root)?
        .filter_map(|entry| entry.ok().map(|found| found.path()))
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("appid="))
        })
        .collect();
    games.sort();

    for game in games {
        let Some(snapshot) = newest(&game)? else {
            continue;
        };
        let sidecar = snapshot.join("reading.json");
        if !sidecar.is_file() {
            continue;
        }
        let reading: ReadReport = serde_json::from_slice(&std::fs::read(&sidecar)?)?;
        let rows = snapshot.join("readings.parquet");
        if !rows.is_file() {
            println!("{}: a reading with no rows beside it", reading.app_id);
            complained += 1;
            continue;
        }
        // A read in flight has the file open and has written nothing yet, which is not corruption.
        if std::fs::metadata(&rows)?.len() == 0 {
            println!("{}: being read right now, skipped", reading.app_id);
            continue;
        }

        checked += 1;
        // A footer that will not parse is almost always a read still writing, so the walk reports
        // it per game and goes on, which still reports a genuinely damaged file.
        let said = match reconcile(&snapshot, &rows, &reading) {
            Ok(said) => said,
            Err(why) => {
                println!("{}: its rows could not be read ({why})", reading.app_id);
                complained += 1;
                continue;
            }
        };
        if said.is_empty() {
            continue;
        }
        complained += 1;
        println!("{}: {}", reading.app_id, said.join("; "));
    }

    println!(
        "\n{} readings checked, {} with something to say",
        thousands(checked as u64),
        thousands(complained as u64)
    );
    Ok(())
}

fn reconcile(
    snapshot: &std::path::Path,
    rows: &std::path::Path,
    reading: &ReadReport,
) -> Result<Vec<String>, Box<dyn std::error::Error>> {
    let mut said: Vec<String> = Vec::new();
    let mut counted = 0_u64;
    let mut unclassified = 0_u64;
    let mut runs = 0_u64;
    let mut out_of_order = 0_u64;
    let mut seen: HashMap<String, u32> = HashMap::new();
    let mut last: Option<String> = None;
    let mut began_at = 0_u32;

    steamgauge_core::read::for_each_reading(rows, |id, at, subject, _, _| {
        counted += 1;
        if subject.is_none() {
            unclassified += 1;
        }
        if last.as_deref() != Some(id) {
            runs += 1;
            *seen.entry(id.to_owned()).or_default() += 1;
            last = Some(id.to_owned());
            began_at = 0;
        }
        // Claims of a review start no earlier than the one before. Not no earlier than where it
        // ended: a filled-in template gives every answer a span back to its heading, so those
        // overlap.
        if at.0 < began_at {
            out_of_order += 1;
        }
        began_at = at.0;
    })?;

    if counted != reading.claims {
        said.push(format!(
            "{} rows against {} claims counted",
            thousands(counted),
            thousands(reading.claims)
        ));
    }
    if unclassified != reading.unclassified_claims {
        said.push(format!(
            "{} rows with no subject against {} counted",
            thousands(unclassified),
            thousands(reading.unclassified_claims)
        ));
    }
    let repeated = seen.values().filter(|count| **count > 1).count();
    if repeated > 0 {
        said.push(format!(
            "{} reviews written in more than one place",
            thousands(repeated as u64)
        ));
    }
    if out_of_order > 0 {
        said.push(format!(
            "{} claims written out of the order they were cut in",
            thousands(out_of_order)
        ));
    }
    // Counted from the capture, not read from the reading: an auditor that trusts the audited pass
    // for the number that reconciles it checks nothing.
    let walk = capture(snapshot, reading, &seen)?;
    if walk.walked != reading.reviews {
        said.push(format!(
            "the capture holds {} reviews to read where the reading counted {}",
            thousands(walk.walked),
            thousands(reading.reviews)
        ));
    }
    if runs + walk.claimless != reading.reviews {
        said.push(format!(
            "{} reviews in the rows and {} the splitter finds no point in, against {} \
                 counted",
            thousands(runs),
            thousands(walk.claimless),
            thousands(reading.reviews)
        ));
    }
    // Not arithmetic: a review with rows that this build finds nothing in was cut by a different
    // splitter, whatever version both claim to be.
    if walk.both > 0 {
        said.push(format!(
            "{} reviews hold rows in the reading and no claim in this build: the splitter \
                 has moved without its version moving, e.g. {:?}",
            thousands(walk.both),
            walk.example.as_deref().unwrap_or("")
        ));
    }
    if reading.claimless_reviews > 0 && reading.claimless_reviews != walk.claimless {
        said.push(format!(
            "the reading says {} reviews hold no point where this build finds {}",
            thousands(reading.claimless_reviews),
            thousands(walk.claimless)
        ));
    }

    Ok(said)
}

struct Walk {
    walked: u64,
    claimless: u64,
    both: u64,
    example: Option<String>,
}

fn capture(
    snapshot: &std::path::Path,
    reading: &ReadReport,
    with_rows: &HashMap<String, u32>,
) -> Result<Walk, Box<dyn std::error::Error>> {
    let mut walk = Walk {
        walked: 0,
        claimless: 0,
        both: 0,
        example: None,
    };
    steamgauge_core::capture::for_each_row(snapshot, |row, text| {
        if reading
            .language
            .as_ref()
            .is_some_and(|wanted| wanted != &row.language)
        {
            return Ok(());
        }
        walk.walked += 1;
        if !reading.depth.claims_of(text).is_empty() {
            return Ok(());
        }
        walk.claimless += 1;
        if with_rows.contains_key(&row.recommendationid) {
            walk.both += 1;
            if walk.example.is_none() {
                walk.example = Some(text.chars().take(80).collect());
            }
        }
        Ok(())
    })?;
    Ok(walk)
}

fn newest(game: &std::path::Path) -> std::io::Result<Option<std::path::PathBuf>> {
    let mut snapshots: Vec<std::path::PathBuf> = std::fs::read_dir(game)?
        .filter_map(|entry| entry.ok().map(|found| found.path()))
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("snapshot="))
        })
        .collect();
    snapshots.sort();
    Ok(snapshots.pop())
}
