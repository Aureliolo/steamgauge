use std::{collections::HashMap, path::Path, sync::Arc};

use crate::{Result, claims::Span, reader::Polarity, taxonomy::SHEET};

const PREFIX_FROM: usize = 4;

const FORMS_KEPT: usize = 12;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Phrase {
    words: Vec<String>,
    run: Option<String>,
}

impl Phrase {
    #[must_use]
    pub fn new(query: &str) -> Option<Self> {
        let lowered = query.trim().to_lowercase();
        if lowered.chars().any(spaceless) {
            let run: String = lowered.chars().filter(|c| !c.is_whitespace()).collect();
            return (!run.is_empty()).then_some(Self {
                words: Vec::new(),
                run: Some(run),
            });
        }
        let words: Vec<String> = words_of(&lowered).map(str::to_owned).collect();
        (!words.is_empty()).then_some(Self { words, run: None })
    }

    pub fn found_in(&self, text: &str, mut form: impl FnMut(&str)) -> bool {
        let lowered = text.to_lowercase();
        if let Some(run) = &self.run {
            let found = lowered.contains(run.as_str());
            if found {
                form(run);
            }
            return found;
        }
        if !lowered.contains(self.words[0].as_str()) {
            return false;
        }
        let words: Vec<&str> = words_of(&lowered).collect();
        let mut found = false;
        for start in 0..words.len().saturating_sub(self.words.len() - 1) {
            let window = &words[start..start + self.words.len()];
            if window
                .iter()
                .zip(&self.words)
                .all(|(word, wanted)| matches(word, wanted))
            {
                found = true;
                form(&window.join(" "));
            }
        }
        found
    }
}

fn words_of(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !c.is_alphanumeric() || spaceless(c))
        .filter(|word| !word.is_empty())
}

fn matches(word: &str, wanted: &str) -> bool {
    word == wanted || (wanted.chars().count() >= PREFIX_FROM && word.starts_with(wanted))
}

const fn spaceless(c: char) -> bool {
    matches!(c,
        '\u{3040}'..='\u{30FF}'   // hiragana and katakana
        | '\u{3400}'..='\u{4DBF}' // CJK extension A
        | '\u{4E00}'..='\u{9FFF}' // CJK unified ideographs
        | '\u{F900}'..='\u{FAFF}' // CJK compatibility ideographs
        | '\u{0E00}'..='\u{0E7F}' // Thai
    )
}

#[derive(Debug, Clone, PartialEq)]
pub struct Hit {
    pub review_id: Arc<str>,
    pub at: Span,
    pub polarity: &'static str,
    pub subject: &'static str,
    pub confidence: f32,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Said {
    pub reviews: u64,
    pub claims: u64,
    pub praise: u64,
    pub complaint: u64,
    pub neutral: u64,
    pub subjects: Vec<(&'static str, u64)>,
    pub forms: Vec<(String, u64)>,
    pub hits: Vec<Hit>,
}

impl Said {
    #[must_use]
    pub fn page(&self, narrow: Narrow<'_>, from: usize, count: usize) -> (u64, Vec<&Hit>) {
        let left: Vec<&Hit> = self
            .hits
            .iter()
            .filter(|hit| {
                narrow.side.is_none_or(|side| side == hit.polarity)
                    && narrow.subject.is_none_or(|subject| subject == hit.subject)
            })
            .collect();
        let total = left.len() as u64;
        (total, left.into_iter().skip(from).take(count).collect())
    }
}

pub const DECLINED: &str = "declined";

#[derive(Debug, Clone, Copy, Default)]
pub struct Narrow<'a> {
    pub side: Option<&'a str>,
    pub subject: Option<&'a str>,
}

struct Filed {
    at: Span,
    subject: Option<u16>,
    polarity: Polarity,
    confidence: f32,
}

pub struct Readings(Vec<(u64, Filed)>);

impl std::fmt::Debug for Readings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Readings({} claims)", self.0.len())
    }
}

impl Readings {
    /// # Errors
    pub fn load(snapshot: &Path) -> Result<Self> {
        let mut claims = Vec::new();
        let path = snapshot.join("readings.parquet");
        crate::read::for_each_full_reading(&path, |id, at, subject, confidence, polarity, _| {
            let Ok(id) = id.parse::<u64>() else {
                return;
            };
            let subject = subject
                .and_then(|name| SHEET.iter().position(|row| row.id == name))
                .and_then(|index| u16::try_from(index).ok());
            claims.push((
                id,
                Filed {
                    at,
                    subject,
                    polarity: Polarity::from_name(polarity),
                    confidence,
                },
            ));
        })?;
        claims.sort_by_key(|(id, _)| *id);
        Ok(Self(claims))
    }

    fn of(&self, review: &str) -> impl Iterator<Item = &Filed> {
        let id = review.parse::<u64>().ok();
        let from = id.map_or(self.0.len(), |id| {
            self.0.partition_point(|(held, _)| *held < id)
        });
        self.0[from..]
            .iter()
            .take_while(move |(held, _)| Some(*held) == id)
            .map(|(_, claim)| claim)
    }
}

/// # Errors
pub fn search(snapshot: &Path, filed: &Readings, phrase: &Phrase) -> Result<Said> {
    let name_of = |subject: Option<u16>| {
        subject
            .and_then(|index| SHEET.get(usize::from(index)))
            .map_or(DECLINED, |row| row.id)
    };
    let reviews = crate::capture::rows_kept(snapshot, |row, text| {
        let mut claims = filed.of(&row.recommendationid).peekable();
        claims.peek()?;
        if !phrase.found_in(text, |_| {}) {
            return None;
        }
        let review_id: Arc<str> = Arc::from(row.recommendationid.as_str());
        let mut hits = Vec::new();
        for claim in claims {
            let Some(words) = text.get(claim.at.0 as usize..claim.at.1 as usize) else {
                continue;
            };
            let mut first_form: Option<String> = None;
            if !phrase.found_in(words, |form| {
                first_form.get_or_insert_with(|| form.to_owned());
            }) {
                continue;
            }
            let hit = Hit {
                review_id: Arc::clone(&review_id),
                at: claim.at,
                polarity: claim.polarity.as_str(),
                subject: name_of(claim.subject),
                confidence: claim.confidence,
            };
            hits.push((hit, claim.polarity, first_form));
        }
        (!hits.is_empty()).then_some((row.helpfulness, hits))
    })?;

    let mut said = Said::default();
    let mut subjects: HashMap<&'static str, u64> = HashMap::new();
    let mut forms: HashMap<String, u64> = HashMap::new();
    let mut hits: Vec<(f64, Hit)> = Vec::new();
    for (helpfulness, found) in reviews {
        said.reviews += 1;
        for (hit, polarity, form) in found {
            said.claims += 1;
            match polarity {
                Polarity::Praise => said.praise += 1,
                Polarity::Complaint => said.complaint += 1,
                Polarity::Neutral => said.neutral += 1,
            }
            *subjects.entry(hit.subject).or_default() += 1;
            if let Some(form) = form {
                *forms.entry(form).or_default() += 1;
            }
            hits.push((helpfulness, hit));
        }
    }

    hits.sort_by(|a, b| b.0.total_cmp(&a.0));
    said.hits = hits.into_iter().map(|(_, hit)| hit).collect();
    said.subjects = commonest(subjects);
    said.forms = commonest(forms);
    said.forms.truncate(FORMS_KEPT);
    Ok(said)
}

fn commonest<K: Ord>(counts: HashMap<K, u64>) -> Vec<(K, u64)> {
    let mut ranked: Vec<(K, u64)> = counts.into_iter().collect();
    ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    ranked
}

#[cfg(test)]
pub(crate) mod tests {
    use serde_json::json;

    use super::*;

    fn forms_of(query: &str, text: &str) -> Option<Vec<String>> {
        let mut forms = Vec::new();
        Phrase::new(query)?
            .found_in(text, |form| forms.push(form.to_owned()))
            .then_some(forms)
    }

    #[test]
    fn a_phrase_is_found_as_the_words_in_order_whatever_their_case() {
        assert_eq!(
            forms_of("Steam Deck", "Runs great on the STEAM deck, honestly."),
            Some(vec!["steam deck".to_owned()])
        );
        assert_eq!(forms_of("steam deck", "the deck of cards on steam"), None);
        assert_eq!(
            forms_of("steam deck", "steam, deck"),
            Some(vec!["steam deck".to_owned()])
        );
    }

    #[test]
    fn a_long_word_finds_the_words_it_begins_and_a_short_one_only_itself() {
        assert_eq!(
            forms_of("stutter", "it stutters, and the stuttering is constant"),
            Some(vec!["stutters".to_owned(), "stuttering".to_owned()])
        );
        assert_eq!(forms_of("art", "the artist clearly cared"), None);
        assert_eq!(
            forms_of("art", "the art is lovely"),
            Some(vec!["art".to_owned()])
        );
    }

    #[test]
    fn a_word_ends_where_a_script_without_spaces_begins() {
        assert_eq!(
            forms_of("steam deck", "steam deck不能玩"),
            Some(vec!["steam deck".to_owned()])
        );
    }

    #[test]
    fn a_word_is_not_found_inside_another() {
        assert_eq!(forms_of("lag", "the flag was captured"), None);
    }

    #[test]
    fn a_script_without_spaces_is_looked_for_as_a_run() {
        assert_eq!(
            forms_of("卡顿", "这游戏卡顿太严重了"),
            Some(vec!["卡顿".to_owned()])
        );
        assert_eq!(forms_of("卡顿", "这游戏很好玩"), None);
    }

    #[test]
    fn a_query_with_nothing_to_look_for_is_no_phrase() {
        assert_eq!(Phrase::new("  "), None);
        assert_eq!(Phrase::new("?!"), None);
    }

    pub(crate) fn snapshot(dir: &Path) {
        let reviews = [
            json!({"recommendationid": "1", "review": "Runs badly on Steam Deck. Great story.",
                   "language": "english", "timestamp_created": 1, "timestamp_updated": 1,
                   "voted_up": false, "votes_up": 3, "weighted_vote_score": "0.5"}),
            json!({"recommendationid": "2", "review": "Perfect on my Steam Deck!",
                   "language": "english", "timestamp_created": 2, "timestamp_updated": 2,
                   "voted_up": true, "votes_up": 1, "weighted_vote_score": "0.1"}),
            json!({"recommendationid": "3", "review": "Steam deck? No idea. Fun though.",
                   "language": "english", "timestamp_created": 3, "timestamp_updated": 3,
                   "voted_up": true, "votes_up": 0, "weighted_vote_score": "0.9"}),
        ];
        let mut writer =
            crate::capture::CaptureWriter::create(&dir.join("shard-0000.parquet"), 1).unwrap();
        writer.write(&reviews.iter().collect::<Vec<_>>()).unwrap();
        writer.close().unwrap();

        let text = |at: usize| reviews[at]["review"].as_str().unwrap();
        crate::read::tests::write_readings(
            &dir.join("readings.parquet"),
            &[
                (
                    "1",
                    text(0),
                    (0, 25),
                    Some("performance"),
                    "complaint",
                    None,
                ),
                ("1", text(0), (26, 38), Some("story"), "praise", None),
                ("2", text(1), (0, 25), Some("performance"), "praise", None),
                ("3", text(2), (0, 20), None, "neutral", None),
                ("3", text(2), (21, 32), Some("verdict"), "praise", None),
            ],
        );
    }

    #[test]
    fn a_search_counts_the_claims_that_say_it_by_review_side_and_subject() {
        let dir = crate::tempdir::Dir::new();
        snapshot(dir.path());
        let phrase = Phrase::new("steam deck").unwrap();

        let said = search(dir.path(), &Readings::load(dir.path()).unwrap(), &phrase).unwrap();

        assert_eq!((said.reviews, said.claims), (3, 3));
        assert_eq!((said.praise, said.complaint, said.neutral), (1, 1, 1));
        assert_eq!(
            said.subjects,
            vec![("performance", 2), (DECLINED, 1)],
            "the claims that do not say it, the story and the verdict, are not counted"
        );
        assert_eq!(said.forms, vec![("steam deck".to_owned(), 3)]);
        let order: Vec<&str> = said.hits.iter().map(|hit| &*hit.review_id).collect();
        assert_eq!(order, ["3", "1", "2"], "most helpful review first");
    }

    #[test]
    fn a_narrowing_narrows_the_page_and_leaves_the_counts_whole() {
        let dir = crate::tempdir::Dir::new();
        snapshot(dir.path());
        let readings = Readings::load(dir.path()).unwrap();
        let said = search(dir.path(), &readings, &Phrase::new("steam deck").unwrap()).unwrap();
        let narrow = |side, subject| Narrow { side, subject };

        let (total, page) = said.page(narrow(Some("complaint"), None), 0, 10);
        assert_eq!(total, 1);
        assert_eq!((&*page[0].review_id, page[0].at), ("1", (0, 25)));
        assert_eq!(
            said.claims, 3,
            "the counts are of every claim, whatever the page"
        );

        assert_eq!(said.page(narrow(None, Some("performance")), 0, 10).0, 2);
        let (_, declined) = said.page(narrow(None, Some(DECLINED)), 0, 10);
        assert_eq!(&*declined[0].review_id, "3");

        let (total, later) = said.page(Narrow::default(), 2, 10);
        assert_eq!((total, later.len()), (3, 1), "the page starts at `from`");
    }
}
