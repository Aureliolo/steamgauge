//! Renders the report the website shows, of one invented game.
//!
//! ```text
//! cargo run -p steamgauge-core --example example-report -- page.html
//! ```

use std::{collections::BTreeMap, time::Duration};

use steamgauge_core::{
    before_after::{Dated, Updates, around},
    capture::CapturedReview,
    read::{Depth, Month, ReadReport, SubjectCount},
    reader::HeldOut,
    report::{AppReport, CrawlFacts, Example, Measurement, Report},
    said::{SaidAbout, Term},
    taxonomy::SHEET,
    themes::{Quote, SubjectThemes, Theme, Themes},
    updates::Update,
    who::{Membership, Reviewer, SEGMENTS, SegmentCount, SegmentMonth},
};

const APP: u32 = 7;
const NAME: &str = "Saltmarsh Ferry Company (an invented game)";
const DAY: i64 = 86_400;
const HOUR: u32 = 60;
const FIRST: i64 = 1_696_118_400;
const DAYS_IN: [i64; 24] = [
    31, 30, 31, 31, 29, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31, 31, 28, 31, 30, 31, 30, 31, 31, 30,
];
const RELEASED: usize = 8;
const BROKEN: usize = 14;
const MENDED: usize = 17;

const RAISED: [(&str, u64, u64); 18] = [
    ("gameplay", 330, 60),
    ("atmosphere", 240, 8),
    ("graphics", 210, 20),
    ("audio", 150, 12),
    ("story", 110, 45),
    ("price", 105, 40),
    ("content", 70, 95),
    ("bugs", 6, 80),
    ("performance", 25, 60),
    ("controls", 35, 90),
    ("difficulty", 40, 55),
    ("updates", 85, 30),
    ("tutorial", 20, 60),
    ("multiplayer", 30, 45),
    ("genre", 90, 10),
    ("verdict", 420, 60),
    ("compatibility", 30, 12),
    ("language", 5, 14),
];

struct Said {
    subject: &'static str,
    praise: bool,
    text: &'static str,
    rest: &'static str,
    hours: u32,
}

const fn said(
    subject: &'static str,
    praise: bool,
    text: &'static str,
    rest: &'static str,
    hours: u32,
) -> Said {
    Said {
        subject,
        praise,
        text,
        rest,
        hours,
    }
}

const QUOTES: [Said; 22] = [
    said(
        "gameplay",
        true,
        "Planning a crossing around the tide is the best idea in any transport game I have played.",
        "You read the tables, load the cars in the right order and still get it wrong the first ten times.",
        64,
    ),
    said(
        "gameplay",
        true,
        "Loading the deck so nothing shifts in a swell never got old.",
        "I meant to play for an hour and it was dark outside when I stopped.",
        38,
    ),
    said(
        "gameplay",
        false,
        "Once you own four ferries it turns into clicking through timetables.",
        "The first dozen hours are wonderful, though.",
        47,
    ),
    said(
        "atmosphere",
        true,
        "Fog rolling over the marsh at six in the morning made me stop and just listen.",
        "I play it after work with the lights off.",
        22,
    ),
    said(
        "atmosphere",
        true,
        "It feels like a real place that was there before you arrived.",
        "Every harbour has its regulars and they talk about each other.",
        71,
    ),
    said(
        "graphics",
        true,
        "The water alone is worth a look.",
        "Little boats, big weather, lovely colours.",
        9,
    ),
    said(
        "graphics",
        false,
        "Passengers all share the same three faces.",
        "You notice it on the second day and then you cannot stop noticing.",
        16,
    ),
    said(
        "audio",
        true,
        "The accordion theme has been in my head for a week.",
        "Bought the soundtrack as well.",
        30,
    ),
    said(
        "story",
        true,
        "The lighthouse keeper's letters are better written than most novels I read this year.",
        "No spoilers, but save the last one for a quiet evening.",
        52,
    ),
    said(
        "story",
        false,
        "The story stops just as it gets going.",
        "I hope the next chapter is on its way.",
        27,
    ),
    said(
        "price",
        true,
        "Fifty hours for the price of a pizza.",
        "Easy to recommend.",
        50,
    ),
    said(
        "content",
        false,
        "There are only three islands and I had seen all of them by the weekend.",
        "What is there is good, there is just not enough of it.",
        14,
    ),
    said(
        "content",
        true,
        "The winter season is nearly a second game.",
        "Ice changes every route you know.",
        88,
    ),
    said(
        "bugs",
        false,
        "My save would not load after the winter update.",
        "Forty hours gone. The developer did answer me, to be fair.",
        41,
    ),
    said(
        "bugs",
        false,
        "Cars fall through the deck if you dock too fast.",
        "Funny once.",
        12,
    ),
    said(
        "performance",
        false,
        "It drops to twenty frames whenever two ferries are in the harbour.",
        "My card runs much heavier games without trouble.",
        19,
    ),
    said(
        "performance",
        true,
        "The spring patch doubled my frame rate.",
        "Try it again if you gave up over the winter.",
        60,
    ),
    said(
        "controls",
        false,
        "Docking with a mouse is miserable and you cannot rebind the ropes.",
        "Get a controller or do not bother.",
        6,
    ),
    said(
        "difficulty",
        false,
        "The storm contracts are pure luck.",
        "I turned them off and had a better time.",
        33,
    ),
    said(
        "updates",
        true,
        "The developer reads the forum and fixes things within days.",
        "Rare these days.",
        95,
    ),
    said(
        "tutorial",
        false,
        "Nobody tells you what the ballast lever does and I sank twice finding out.",
        "The rest you can pick up as you go.",
        1,
    ),
    said(
        "multiplayer",
        false,
        "Playing with a friend loses the connection every hour or so.",
        "On our own we both love it.",
        21,
    ),
];

const THEMES: [(&str, bool, &str, u64); 9] = [
    ("gameplay", true, "Planning crossings around the tide", 340),
    ("gameplay", true, "Loading and balancing the deck", 220),
    ("atmosphere", true, "Fog, weather and quiet mornings", 380),
    ("audio", true, "The accordion theme", 310),
    ("content", false, "Too few islands", 460),
    ("bugs", false, "Saves that no longer load", 330),
    ("performance", false, "Low frame rates in the harbours", 410),
    ("controls", false, "Docking with a mouse", 350),
    ("tutorial", false, "The ballast is never explained", 280),
];

const TERMS: [(&str, bool, &str, u64); 12] = [
    ("gameplay", true, "tide", 210),
    ("gameplay", true, "relaxing", 160),
    ("gameplay", false, "repetitive", 240),
    ("atmosphere", true, "fog", 190),
    ("atmosphere", true, "cosy", 170),
    ("audio", true, "accordion", 260),
    ("content", false, "three islands", 280),
    ("bugs", false, "save", 310),
    ("bugs", false, "crash", 220),
    ("performance", false, "harbour", 230),
    ("performance", false, "frames", 210),
    ("controls", false, "docking", 330),
];

const POSTS: [(usize, i64, &str); 4] = [
    (RELEASED, 3, "Saltmarsh Ferry Company leaves early access"),
    (BROKEN, 4, "The Winter Season"),
    (MENDED, 6, "Spring patch: smoother harbours"),
    (21, 11, "Small fixes for summer"),
];

struct Chance(u64);

impl Chance {
    const fn below(&mut self, limit: u64) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut mixed = self.0;
        mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        (mixed ^ (mixed >> 31)) % limit
    }

    const fn of_a_thousand(&mut self, times: u64) -> bool {
        self.below(1_000) < times
    }
}

struct Reviewed {
    month: usize,
    created: i64,
    recommends: bool,
    praise: Vec<bool>,
    complaint: Vec<bool>,
    claims_about: Vec<u64>,
    declined: u64,
    kinds: Membership,
    language: &'static str,
    helpful: bool,
}

impl Reviewed {
    fn raises(&self, slot: usize) -> bool {
        self.praise[slot] || self.complaint[slot]
    }

    fn claims(&self) -> u64 {
        self.claims_about.iter().sum::<u64>() + self.declined
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "example-report.html".to_owned());
    let report = Report {
        generated_unix: ended() + 9 * 3_600,
        apps: vec![game(&reviews())],
    };
    let page = steamgauge_core::html::render(&report).replacen(
        "</h1>\n",
        "</h1>\n<p><strong>An example: the game, its reviews and every count here are \
         invented.</strong></p>\n",
        1,
    );
    std::fs::write(&path, page)?;
    println!("{path}");
    Ok(())
}

fn ended() -> i64 {
    FIRST + DAYS_IN.iter().sum::<i64>() * DAY
}

fn starts(month: usize) -> i64 {
    FIRST + DAYS_IN[..month].iter().sum::<i64>() * DAY
}

fn slot(id: &str) -> usize {
    SHEET
        .iter()
        .position(|category| category.id == id)
        .expect("a subject on the sheet")
}

fn complains(id: &str, usual: u64, month: usize) -> u64 {
    let troubled = (BROKEN..MENDED).contains(&month);
    match id {
        "bugs" if troubled => usual * 3,
        "performance" if troubled => usual * 4,
        "performance" if month >= MENDED => usual / 3,
        "content" if month >= BROKEN => usual / 2,
        _ => usual,
    }
}

fn reviews() -> Vec<Reviewed> {
    let mut chance = Chance(7);
    let mut written = Vec::new();
    for (month, days) in DAYS_IN.iter().enumerate() {
        let many = match month {
            0 => 260,
            RELEASED => 420,
            BROKEN => 240,
            _ => 95 + chance.below(40),
        };
        for _ in 0..many {
            let within = chance.below(u64::try_from(days * DAY).expect("a month is not negative"));
            let created = starts(month) + i64::try_from(within).expect("a month fits");
            written.push(review(&mut chance, month, created));
        }
    }
    written.sort_by_key(|review| review.created);
    for review in written.iter_mut().step_by(61).take(50) {
        review.helpful = true;
    }
    written
}

fn review(chance: &mut Chance, month: usize, created: i64) -> Reviewed {
    let mut praise = vec![false; SHEET.len()];
    let mut complaint = vec![false; SHEET.len()];
    let mut claims_about = vec![0; SHEET.len()];
    let mut soured = 0;
    for (id, praised, criticised) in RAISED {
        let at = slot(id);
        praise[at] = chance.of_a_thousand(praised);
        complaint[at] = chance.of_a_thousand(complains(id, criticised, month));
        if praise[at] || complaint[at] {
            claims_about[at] = u64::from(praise[at]) + u64::from(complaint[at]) + chance.below(2);
        }
        soured += u64::from(complaint[at]) * 170;
    }
    let played = [70, 330, 1_050, 3_300, 8_400][usize::try_from(chance.below(5)).unwrap_or(0)];
    let reviewer = Reviewer {
        played_minutes: Some(played),
        deck: chance.of_a_thousand(120),
        early_access: month < RELEASED,
        free: chance.of_a_thousand(45),
    };
    if played < 2 * HOUR {
        soured += 120;
    }
    Reviewed {
        month,
        created,
        recommends: chance.of_a_thousand(960_u64.saturating_sub(soured)),
        praise,
        complaint,
        claims_about,
        declined: u64::from(chance.of_a_thousand(420)),
        kinds: Membership::of(&reviewer),
        language: match chance.below(100) {
            0..=61 => "english",
            62..=74 => "german",
            75..=87 => "schinese",
            _ => "french",
        },
        helpful: false,
    }
}

fn many(reviews: &[Reviewed], which: impl Fn(&Reviewed) -> bool) -> u64 {
    reviews.iter().filter(|review| which(review)).count() as u64
}

fn game(reviews: &[Reviewed]) -> AppReport {
    let all = reviews.len() as u64;
    let positive = many(reviews, |review| review.recommends);
    let subjects = subjects(reviews);
    let themes = themes(&subjects);
    AppReport {
        crawl: CrawlFacts {
            app_id: APP,
            name: NAME.to_owned(),
            review_score_desc: match positive * 100 / all {
                80.. => "Very Positive",
                70.. => "Mostly Positive",
                _ => "Mixed",
            }
            .to_owned(),
            rows_unique: all,
            valve_total_reviews: all,
            valve_total_positive: positive,
            valve_total_negative: all - positive,
            coverage: Some(1.0),
            snapshot_unix: ended(),
            swept_unix: None,
            sweeps: 0,
            rows_swept: 0,
            shards: 4,
        },
        reading: ReadReport {
            app_id: APP,
            reviews: all,
            corpus_reviews: all,
            language: None,
            depth: Depth::Deep,
            batch_size: steamgauge_core::read::DEFAULT_READ_BATCH,
            claims: reviews.iter().map(Reviewed::claims).sum(),
            forward_passes: reviews.iter().map(Reviewed::claims).sum(),
            unclassified_claims: reviews.iter().map(|review| review.declined).sum(),
            silent_reviews: many(reviews, |review| review.claims() == review.declined),
            claimless_reviews: many(reviews, |review| review.claims() == 0),
            positive,
            top_helpful: many(reviews, |review| review.helpful),
            model: "Alibaba-NLP/gte-multilingual-base".to_owned(),
            trained_on: "0123456789abcdef".to_owned(),
            read_with: "example".to_owned(),
            reader: "Game Review Reader".to_owned(),
            read_by_rule: "fedcba9876543210".to_owned(),
            usual_declined: Some(0.128),
            held_out: Some(HELD_OUT),
            context: true,
            threshold: 0.43,
            device: "directml".to_owned(),
            captured_unix: ended(),
            read_unix: ended() + 3_600,
            said: said_about(&subjects),
            languages: languages(reviews),
            unread_languages: Vec::new(),
            strict_languages: Vec::new(),
            months: months(reviews),
            who: who(reviews),
            elapsed: Duration::from_secs(90),
            kept: 0,
            subjects,
        },
        examples: examples(),
        top: vec![quoted(18), quoted(3), quoted(13)],
        agreement: Measurement::Unlabelled,
        ceiling: None,
        induced: Vec::new(),
        updates: updates(reviews),
        paragraph: Some(paragraph(&themes)),
        themes: Some(themes),
    }
}

const HELD_OUT: HeldOut = HeldOut {
    games: 59,
    claims: 40_181,
    coverage: 0.872,
    accuracy: 0.794,
    macro_f1: 0.789,
};

fn subjects(reviews: &[Reviewed]) -> Vec<SubjectCount> {
    SHEET
        .iter()
        .enumerate()
        .map(|(at, category)| SubjectCount {
            id: category.id.to_owned(),
            label: category.label.to_owned(),
            mention_reviews: many(reviews, |review| review.raises(at)),
            primary_reviews: many(reviews, |review| {
                (0..SHEET.len()).find(|&other| review.raises(other)) == Some(at)
            }),
            claims: reviews.iter().map(|review| review.claims_about[at]).sum(),
            praised: many(reviews, |review| review.praise[at] && !review.complaint[at]),
            criticised: many(reviews, |review| review.complaint[at] && !review.praise[at]),
            mixed: many(reviews, |review| review.praise[at] && review.complaint[at]),
            top_mention_reviews: many(reviews, |review| review.helpful && review.raises(at)),
            positive_mentions: many(reviews, |review| review.recommends && review.raises(at)),
        })
        .collect()
}

fn on_side(subjects: &[SubjectCount], id: &str, praise: bool) -> u64 {
    let count = &subjects[slot(id)];
    count.mixed
        + if praise {
            count.praised
        } else {
            count.criticised
        }
}

fn said_about(subjects: &[SubjectCount]) -> Vec<SaidAbout> {
    subjects
        .iter()
        .filter(|subject| TERMS.iter().any(|(id, ..)| *id == subject.id))
        .map(|subject| {
            let words = |wanted: bool| {
                TERMS
                    .iter()
                    .filter(|(id, praise, ..)| *id == subject.id && *praise == wanted)
                    .map(|(id, praise, text, share)| Term {
                        text: (*text).to_owned(),
                        reviews: on_side(subjects, id, *praise) * share / 1_000,
                    })
                    .collect()
            };
            SaidAbout {
                subject: subject.id.clone(),
                praising: on_side(subjects, &subject.id, true),
                complaining: on_side(subjects, &subject.id, false),
                praised: words(true),
                criticised: words(false),
            }
        })
        .collect()
}

fn themes(subjects: &[SubjectCount]) -> Themes {
    let mut found: Vec<SubjectThemes> = Vec::new();
    for (id, praise, label, share) in THEMES {
        let side = if praise { "praise" } else { "complaint" };
        let reviews = on_side(subjects, id, praise) * share / 1_000;
        let quote = QUOTES
            .iter()
            .filter(|quote| quote.subject == id && quote.praise == praise)
            .nth(usize::from(label.starts_with("Loading")))
            .expect("every theme has something said about it");
        let theme = Theme {
            label: label.to_owned(),
            quote: Quote {
                review_id: "1".to_owned(),
                at: (0, 0),
                text: quote.text.to_owned(),
            },
            reviews,
            claims: reviews + reviews / 10,
            also_in: Vec::new(),
            members: Vec::new(),
        };
        match found
            .iter_mut()
            .find(|entry| entry.subject == id && entry.side == side)
        {
            Some(entry) => entry.themes.push(theme),
            None => found.push(SubjectThemes {
                subject: id.to_owned(),
                side: side.to_owned(),
                reviews: on_side(subjects, id, praise),
                themes: vec![theme],
            }),
        }
    }
    Themes {
        encoder: "example".to_owned(),
        readings: None,
        subjects: found,
    }
}

fn paragraph(themes: &Themes) -> String {
    let of = |label: &str| {
        themes
            .subjects
            .iter()
            .flat_map(|subject| &subject.themes)
            .find(|theme| theme.label == label)
            .map_or(0, |theme| theme.reviews)
    };
    format!(
        "Players love planning crossings around the tide, which {} reviews praise, and {} describe \
         the fog, the weather and the quiet mornings. The clearest complaint is that three islands \
         are too few, raised in {} reviews. Others found the harbours slow or lost a save.",
        of("Planning crossings around the tide"),
        of("Fog, weather and quiet mornings"),
        of("Too few islands"),
    )
}

fn languages(reviews: &[Reviewed]) -> Vec<(String, u64)> {
    let mut held: Vec<(String, u64)> = ["english", "german", "schinese", "french"]
        .iter()
        .map(|language| {
            (
                (*language).to_owned(),
                many(reviews, |review| review.language == *language),
            )
        })
        .collect();
    held.sort_by_key(|(_, reviews)| std::cmp::Reverse(*reviews));
    held
}

fn label(month: usize) -> String {
    let counted = 9 + month;
    format!("{}-{:02}", 2023 + counted / 12, counted % 12 + 1)
}

fn months(reviews: &[Reviewed]) -> Vec<Month> {
    (0..DAYS_IN.len())
        .map(|month| {
            let each = |which: &dyn Fn(&Reviewed, usize) -> bool| -> Vec<u64> {
                (0..SHEET.len())
                    .map(|at| many(reviews, |review| review.month == month && which(review, at)))
                    .collect()
            };
            Month {
                label: label(month),
                reviews: many(reviews, |review| review.month == month),
                positive: many(reviews, |review| review.month == month && review.recommends),
                subjects: each(&Reviewed::raises),
                praising: each(&|review, at| review.praise[at]),
                complaining: each(&|review, at| review.complaint[at]),
            }
        })
        .collect()
}

fn who(reviews: &[Reviewed]) -> Vec<SegmentCount> {
    SEGMENTS
        .iter()
        .enumerate()
        .map(|(kind, segment)| {
            let these: Vec<&Reviewed> = reviews
                .iter()
                .filter(|review| review.kinds.positions().any(|at| at == kind))
                .collect();
            let each = |which: &dyn Fn(&Reviewed, usize) -> bool| -> Vec<u64> {
                (0..SHEET.len())
                    .map(|at| these.iter().filter(|review| which(review, at)).count() as u64)
                    .collect()
            };
            let mut by_month: BTreeMap<usize, (u64, u64)> = BTreeMap::new();
            for review in &these {
                let month = by_month.entry(review.month).or_default();
                month.0 += 1;
                month.1 += u64::from(review.recommends);
            }
            SegmentCount {
                id: segment.id.to_owned(),
                reviews: these.len() as u64,
                positive: these.iter().filter(|review| review.recommends).count() as u64,
                claims: these.iter().map(|review| review.claims()).sum(),
                raised: each(&Reviewed::raises),
                praised: each(&|review, at| review.praise[at] && !review.complaint[at]),
                criticised: each(&|review, at| review.complaint[at] && !review.praise[at]),
                mixed: each(&|review, at| review.praise[at] && review.complaint[at]),
                recommending: each(&|review, at| review.recommends && review.raises(at)),
                claims_about: (0..SHEET.len())
                    .map(|at| these.iter().map(|review| review.claims_about[at]).sum())
                    .collect(),
                months: by_month
                    .into_iter()
                    .map(|(month, (reviews, positive))| SegmentMonth {
                        label: label(month),
                        reviews,
                        positive,
                    })
                    .collect(),
            }
        })
        .collect()
}

fn quoted(which: usize) -> Example {
    let said = &QUOTES[which];
    let number = u16::try_from(which).expect("a short list");
    Example {
        review: CapturedReview {
            id: (which + 1).to_string(),
            text: format!("{} {}", said.text, said.rest),
            language: "english".to_owned(),
            author_steamid: String::new(),
            voted_up: said.praise || said.hours > 15,
            votes_up: 240 - u32::from(number) * 9,
            votes_funny: u32::from(number) % 5,
            playtime_at_review_minutes: said.hours * HOUR,
            created: starts(which) + 12 * DAY,
        },
        claim: said.text.to_owned(),
        at: (0, u32::try_from(said.text.len()).expect("a short sentence")),
        polarity: if said.praise { "praise" } else { "complaint" }.to_owned(),
        confidence: 0.97 - f32::from(number) / 100.0,
        also: Vec::new(),
        most_helpful: which.is_multiple_of(4),
    }
}

fn examples() -> Vec<(String, Vec<Example>)> {
    SHEET
        .iter()
        .map(|category| {
            let quotes = (0..QUOTES.len())
                .filter(|&which| QUOTES[which].subject == category.id)
                .map(quoted)
                .collect();
            (category.id.to_owned(), quotes)
        })
        .collect()
}

fn updates(reviews: &[Reviewed]) -> Updates {
    let posted: Vec<Update> = POSTS
        .iter()
        .map(|(month, day, title)| Update {
            gid: format!("{month}"),
            link: format!("#app-{APP}"),
            title: (*title).to_owned(),
            posted: starts(*month) + day * DAY + 15 * 3_600,
        })
        .collect();
    let bits = |sides: &[bool]| {
        sides
            .iter()
            .enumerate()
            .filter(|(_, side)| **side)
            .map(|(at, _)| 1_u64 << at)
            .sum()
    };
    let dated: Vec<Dated> = reviews
        .iter()
        .map(|review| Dated {
            created: review.created,
            recommends: review.recommends,
            praise: bits(&review.praise),
            complaint: bits(&review.complaint),
            kinds: review.kinds,
        })
        .collect();
    Updates {
        asked: Some(ended()),
        around: posted
            .iter()
            .map(|update| around(update, &dated, ended(), &posted))
            .collect(),
    }
}
