//! Writes a training pool again with the words of each review whose store text carries censor marks.
//!
//! Takes them from the library and drops a review it cannot match that still holds a mark.
//!
//!     cargo run --release -p steamgauge-core --example uncensor-pool -- <pool.jsonl> <library> <out.jsonl>

use steamgauge_core::uncensored_pool::uncensor_pool;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let (Some(input), Some(library), Some(to)) = (args.next(), args.next(), args.next()) else {
        return Err("usage: uncensor-pool <pool.jsonl> <library> <out.jsonl>".into());
    };
    let mut out = std::io::BufWriter::new(std::fs::File::create(&to)?);
    let report = uncensor_pool(input.as_ref(), library.as_ref(), &mut out)?;
    println!("reviews {}", report.reviews);
    println!("rows {}", report.rows);
    println!("uncensored {}", report.uncensored);
    println!("missing_from_library {}", report.missing_from_library);
    println!("not_matching {}", report.not_matching);
    println!("dropped {}", report.dropped);
    println!("rows_still_marked {}", report.rows_still_marked);
    Ok(())
}
