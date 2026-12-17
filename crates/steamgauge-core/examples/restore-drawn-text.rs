use std::path::Path;

use steamgauge_core::drawn_text::{Restored, restore};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let root = std::env::args()
        .nth(1)
        .ok_or("usage: restore-drawn-text <reference folder>")?;
    let mut games: Vec<_> = std::fs::read_dir(Path::new(&root))?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect();
    games.sort();
    let mut total = Restored::default();
    for game in games {
        total += restore(&game)?;
    }
    println!("rebuilt {}", total.rebuilt);
    println!("left_as_kept {}", total.left_as_kept);
    println!("no_kept_text {}", total.no_kept_text);
    println!("labels_moved {}", total.labels_moved);
    Ok(())
}
