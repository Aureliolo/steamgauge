//! Writes the three committed briefs as `steamgauge brief reference` does. The app crate pulls in
//! Tauri, which cannot be built beside a training run, so this builds from the core alone.
//!
//!     tools/cargo-beside-training.sh run -p steamgauge-core --example write-briefs -- reference

use steamgauge_core::taxonomy::{Unit, induction_brief, labelling_brief};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let Some(to) = std::env::args().nth(1) else {
        eprintln!("usage: write-briefs <directory>");
        std::process::exit(2);
    };
    let to = std::path::Path::new(&to);
    std::fs::create_dir_all(to)?;
    for (name, text) in [
        ("labelling-brief.txt", labelling_brief(Unit::Review)),
        ("claim-brief.txt", labelling_brief(Unit::Claim)),
        ("induction-brief.txt", induction_brief()),
    ] {
        let path = to.join(name);
        std::fs::write(&path, text)?;
        println!("brief    {}", path.display());
    }
    Ok(())
}
