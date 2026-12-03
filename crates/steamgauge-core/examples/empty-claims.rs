//! What share of the claims this build emits say nothing a reader could judge.
//!
//! Such a claim costs as much as a real one and returns noise. Causes are counted apart because
//! the fixes differ. Also reports repeated claims: a template phrase used 500 times is 500 votes.
//!
//!     cargo run --release -p steamgauge-core --example empty-claims -- 1091500 1222670

use std::collections::HashMap;

use steamgauge_core::figure_text::thousands;

/// Steam's replacement for a word its filter objected to, so the reviewer's own words are gone.
const CENSORED: char = '\u{2665}';

/// The marks a template offers, ticked or blank. Kept apart from the splitter's list so this
/// measures the splitter, and a disagreement between the two shows.
const BOXES: [char; 10] = [
    '\u{2610}',
    '\u{2611}',
    '\u{2612}',
    '\u{25A1}',
    '\u{2713}',
    '\u{2714}',
    '\u{2705}',
    '\u{1F532}',
    '\u{1F533}',
    '\u{2B1C}',
];
const BLANK: [char; 5] = ['\u{2610}', '\u{25A1}', '\u{1F532}', '\u{1F533}', '\u{2B1C}'];

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Empty {
    /// An option the reviewer was offered and did not take. Its text means the opposite of what it
    /// says.
    Declined,
    /// An option taken, cut from the heading it answers. "Graphics" under "What I enjoy" is a
    /// claim, alone it is a word.
    Orphaned,
    Censored,
    Markup,
    Wordless,
    BareNumber,
}

impl Empty {
    const fn why(self) -> &'static str {
        match self {
            Self::Declined => "an option the reviewer left blank",
            Self::Orphaned => "a ticked option, cut off from its heading",
            Self::Censored => "nothing but Steam's censorship hearts",
            Self::Markup => "markup that survived stripping",
            Self::Wordless => "no letter or digit in it",
            Self::BareNumber => "digits with nothing said about them",
        }
    }
}

fn option(claim: &str) -> Option<bool> {
    let mut chars = claim.trim_start().chars();
    let first = chars.next()?;
    // A bar of marks showing a score out of ten, not a column of boxes to choose from.
    if chars.next().is_some_and(|after| BOXES.contains(&after)) {
        return None;
    }
    BOXES.contains(&first).then(|| !BLANK.contains(&first))
}

/// Whether a ticked option brought its heading, which supplies the polarity and sits on its own
/// line above the group.
fn kept_its_heading(claim: &str) -> bool {
    claim
        .lines()
        .any(|line| !line.trim().is_empty() && !line.trim_start().starts_with(BOXES))
}

fn why_empty(claim: &str) -> Option<Empty> {
    let text = claim.trim();
    if text.is_empty() {
        return Some(Empty::Wordless);
    }
    match option(text) {
        Some(false) => return Some(Empty::Declined),
        Some(true) if !kept_its_heading(text) => return Some(Empty::Orphaned),
        _ => {}
    }
    let bare: String = text.chars().filter(|c| *c != CENSORED).collect();
    if bare.trim().is_empty() {
        return Some(Empty::Censored);
    }
    let stripped = bare.trim();
    // A tag, not a bracketed aside: Chinese has no spaces, so "no space inside the brackets" alone
    // called every bracketed Chinese sentence markup.
    let tag = stripped
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'));
    if tag.is_some_and(|name| {
        !name.is_empty()
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '=' | '*' | '"' | '.'))
    }) {
        return Some(Empty::Markup);
    }
    if !stripped.chars().any(char::is_alphanumeric) {
        return Some(Empty::Wordless);
    }
    if !stripped.chars().any(char::is_alphabetic) {
        return Some(Empty::BareNumber);
    }
    None
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let app_ids: Vec<u32> = std::env::args()
        .skip(1)
        .filter_map(|one| one.parse().ok())
        .collect();
    if app_ids.is_empty() {
        return Err("usage: empty-claims <app id> [app id...]".into());
    }
    let out = std::env::var("OUT_DIR_DATA").unwrap_or_else(|_| "data".to_owned());
    let show: usize = std::env::var("SHOW")
        .ok()
        .and_then(|one| one.parse().ok())
        .unwrap_or(4);

    let mut all: HashMap<Empty, (usize, Vec<String>)> = HashMap::new();
    let mut claims = 0_usize;
    let mut repeats: HashMap<String, usize> = HashMap::new();

    for app_id in app_ids {
        let snapshot = steamgauge_core::embed::latest_snapshot(std::path::Path::new(&out), app_id)?;
        let mut here = 0_usize;
        let mut empty_here = 0_usize;
        steamgauge_core::capture::for_each_body(&snapshot, |_, _, text| {
            for claim in steamgauge_core::claims::split(text) {
                here += 1;
                *repeats.entry(claim.trim().to_lowercase()).or_default() += 1;
                if let Some(cause) = why_empty(&claim) {
                    empty_here += 1;
                    let slot = all.entry(cause).or_insert_with(|| (0, Vec::new()));
                    slot.0 += 1;
                    if slot.1.len() < show {
                        slot.1.push(claim.trim().replace('\n', " / "));
                    }
                }
            }
            Ok(())
        })?;
        #[expect(clippy::cast_precision_loss, reason = "counts, not measurements")]
        let share = empty_here as f64 / here.max(1) as f64 * 100.0;
        println!(
            "{app_id:>9}  {:>9} claims, {} of them empty ({share:.3}%)",
            thousands(here as u64),
            thousands(empty_here as u64)
        );
        claims += here;
    }

    println!("\n{} claims in all", thousands(claims as u64));
    let mut causes: Vec<(&Empty, &(usize, Vec<String>))> = all.iter().collect();
    causes.sort_by_key(|(_, (n, _))| std::cmp::Reverse(*n));
    for (cause, (n, examples)) in causes {
        #[expect(clippy::cast_precision_loss, reason = "counts, not measurements")]
        let share = *n as f64 / claims.max(1) as f64 * 100.0;
        println!(
            "\n{:>8} ({share:.3}%)  {}",
            thousands(*n as u64),
            cause.why()
        );
        for one in examples {
            println!("           {:?}", one.chars().take(64).collect::<String>());
        }
    }

    let mut common: Vec<(&String, &usize)> = repeats.iter().filter(|(_, n)| **n > 1).collect();
    common.sort_by_key(|(text, n)| (std::cmp::Reverse(**n), text.len()));
    let duplicated: usize = common.iter().map(|(_, n)| **n - 1).sum();
    #[expect(clippy::cast_precision_loss, reason = "counts, not measurements")]
    let share = duplicated as f64 / claims.max(1) as f64 * 100.0;
    println!(
        "\n{} claims ({share:.1}%) repeat text another claim already carries",
        thousands(duplicated as u64)
    );
    for (text, n) in common.iter().take(12) {
        println!(
            "    {:>6}x  {:?}",
            thousands(**n as u64),
            text.chars().take(58).collect::<String>()
        );
    }
    Ok(())
}
