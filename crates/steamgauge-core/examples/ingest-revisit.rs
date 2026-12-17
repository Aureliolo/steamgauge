use steamgauge_core::figure_text::thousands;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [dir, from, by] = &*args else {
        eprintln!("usage: ingest-revisit <set dir> <returned dir> <labeller>");
        std::process::exit(2);
    };
    let report = steamgauge_core::claimset::ingest_revisit(
        std::path::Path::new(dir),
        std::path::Path::new(from),
        by,
    )?;
    println!(
        "revisited {} moved {} unknown {} rejected {}",
        thousands(report.accepted as u64),
        thousands(u64::from(report.moved)),
        thousands(report.unknown.len() as u64),
        thousands(report.rejected.len() as u64)
    );
    Ok(())
}
