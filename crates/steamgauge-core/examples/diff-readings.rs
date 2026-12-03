//! Where two readings of the same corpus disagree, claim by claim.
//!
//! In half precision batch padding and fused kernels can move an answer a rate is too coarse to
//! show. Joins on the claim, not the row, so a claim in only one file is reported as such.
//!
//!     cargo run --release -p steamgauge-core --example diff-readings -- a.parquet b.parquet

use std::collections::HashMap;

use steamgauge_core::figure_text::thousands;

type Said = (Option<String>, f32, String);

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let (Some(left), Some(right)) = (args.next(), args.next()) else {
        eprintln!("usage: diff-readings <a.parquet> <b.parquet>");
        std::process::exit(2);
    };
    let show: usize = std::env::var("SHOW")
        .ok()
        .and_then(|n| n.parse().ok())
        .unwrap_or(0);

    let mut was: HashMap<(String, steamgauge_core::claims::Span), Said> = HashMap::new();
    steamgauge_core::read::for_each_reading(
        std::path::Path::new(&left),
        |id, at, subject, confidence, polarity| {
            was.insert(
                (id.to_owned(), at),
                (subject.map(str::to_owned), confidence, polarity.to_owned()),
            );
        },
    )?;

    let mut shared = 0_usize;
    let mut only_right = 0_usize;
    let mut subject_moved = 0_usize;
    let mut polarity_moved = 0_usize;
    let mut spoke_up = 0_usize;
    let mut fell_silent = 0_usize;
    let mut drift = 0.0_f64;
    let mut worst = 0.0_f32;
    let mut shown = 0_usize;
    let mut seen: Vec<(String, steamgauge_core::claims::Span)> = Vec::new();

    steamgauge_core::read::for_each_reading(
        std::path::Path::new(&right),
        |id, at, subject, confidence, polarity| {
            let key = (id.to_owned(), at);
            let Some((before, sure, was_polarity)) = was.get(&key) else {
                only_right += 1;
                return;
            };
            shared += 1;
            seen.push(key);
            drift += f64::from((confidence - sure).abs());
            worst = worst.max((confidence - sure).abs());
            if before.as_deref() != subject {
                subject_moved += 1;
                match (before.as_deref(), subject) {
                    (None, Some(_)) => spoke_up += 1,
                    (Some(_), None) => fell_silent += 1,
                    _ => {}
                }
                if shown < show {
                    shown += 1;
                    println!(
                        "{id}@{}..{}: {} -> {} ({sure:.3} -> {confidence:.3})",
                        at.0,
                        at.1,
                        before.as_deref().unwrap_or("declined"),
                        subject.unwrap_or("declined"),
                    );
                }
            }
            if was_polarity != polarity {
                polarity_moved += 1;
            }
        },
    )?;

    for key in seen {
        was.remove(&key);
    }
    let only_left = was.len();

    println!("\n{} claims in both", count(shared));
    say_unmatched(only_left, only_right);
    #[expect(
        clippy::cast_precision_loss,
        reason = "a library is tens of millions of claims, not quadrillions"
    )]
    let whole = shared.max(1) as f64;
    #[expect(
        clippy::cast_precision_loss,
        reason = "a library is tens of millions of claims, not quadrillions"
    )]
    let share = |count: usize| 100.0 * count as f64 / whole;
    println!(
        "{} answers moved ({:.2}%), of which {} were declined before and \
         {} are declined now",
        count(subject_moved),
        share(subject_moved),
        count(spoke_up),
        count(fell_silent)
    );
    println!(
        "{} polarities moved ({:.2}%)",
        count(polarity_moved),
        share(polarity_moved)
    );
    println!(
        "confidence drifted {:.2e} on average, {worst:.2e} at worst",
        drift / whole
    );
    Ok(())
}

fn count(claims: usize) -> String {
    thousands(claims as u64)
}

fn say_unmatched(only_first: usize, only_second: usize) {
    if only_first > 0 || only_second > 0 {
        println!(
            "{} only in the first, {} only in the second",
            count(only_first),
            count(only_second)
        );
    }
}
