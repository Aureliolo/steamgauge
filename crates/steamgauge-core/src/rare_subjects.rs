//! Finding claims about the subjects the labelled set has fewest labels for, by keyword or by
//! neighbours.
//!
//! A keyword list says where claims tend to be found, not what a subject means, so a loose one
//! costs only a labelled claim. Aim a draw at games that could hold the subject: `licensing` and
//! `vr` otherwise find film comparisons and "has no VR".

use std::path::Path;

use crate::{Error, Result};

type Near = (String, crate::claims::Span, f32);

#[derive(Debug)]
pub struct Keywords {
    pub subject: &'static str,
    /// Matched case-insensitively against the claim. An ASCII term must fall on a word
    /// boundary, so "mod" does not match "modern"; a term with non-ASCII characters matches
    /// as a bare substring, because the scripts that need it do not write word boundaries.
    pub terms: &'static [&'static str],
    /// A claim holding any of these is not this subject's, however many terms it matches: the
    /// word also names something another subject owns.
    pub unless: &'static [&'static str],
}

/// The draw fills its quotas in this order and a claim that matches two subjects is counted once,
/// for the first of them, so the rarer subject comes first.
pub const KEYWORDS: &[Keywords] = &[
    Keywords {
        // Real names, not licence agreements: a protest about an EULA is `policy`, and this
        // is the row that gets the sports and adaptation vocabulary.
        subject: "licensing",
        terms: &[
            // Not bare "licence": in a games corpus it is usually an in-game mechanic (a
            // mining licence, a pilot licence) or an end-user agreement, which is `policy`.
            "licensed",
            "unlicensed",
            "licensing",
            "official licence",
            "official license",
            "music licence",
            "music license",
            "lost the licence",
            "lost the license",
            "real names",
            "real teams",
            "real cars",
            // Not "real players": it means human opponents rather than bots, which is
            // `multiplayer`.
            "fake names",
            "official teams",
            "fictional",
            "faithful to the",
            "adaptation",
            "the books",
            "the comics",
            "the anime",
            "the manga",
            "the movie",
            "the film",
            "the show",
            "canon",
            "lore accurate",
            "lore-accurate",
        ],
        unless: &[],
    },
    Keywords {
        subject: "vr",
        terms: &[
            "vr",
            "pcvr",
            "steamvr",
            "openxr",
            "headset",
            "hmd",
            "oculus",
            "meta quest",
            "quest 2",
            "quest 3",
            // Not bare "vive": it is "long live" in French and Spanish, and a co-op game's
            // reviews are full of it.
            "htc vive",
            "the vive",
            "valve index",
            "psvr",
            "pimax",
            "pico 4",
            "wmr",
            "room scale",
            "roomscale",
            "room-scale",
            "6dof",
            "vr头显",
            "头显",
            // Not "motion sickness": a flat game induces it through camera shake and field of view,
            // which is `graphics` or `accessibility`.
        ],
        unless: &[],
    },
    Keywords {
        subject: "accessibility",
        terms: &[
            // Not bare "accessible": in a review it nearly always means easy to get into, which is
            // `difficulty` or `verdict`.
            "accessibility option",
            "accessibility setting",
            "accessibility feature",
            "accessibility menu",
            "accessibility support",
            "colorblind",
            "colourblind",
            "color blind",
            "colour blind",
            "subtitle",
            "subtitles",
            "closed caption",
            "text size",
            "font size",
            "remap",
            "remappable",
            "rebind",
            "keybind",
            "key binding",
            "key bindings",
            "screen reader",
            "photosensitiv",
            "epilepsy",
            "epileptic",
            "one handed",
            "one-handed",
            "deaf players",
            "for the deaf",
            "hard of hearing",
            // Not bare "deaf": "tone deaf" is a complaint about a publisher, not a subtitle.
        ],
        unless: &[],
    },
    Keywords {
        subject: "language",
        terms: &[
            "localization",
            "localisation",
            "localized",
            "localised",
            "translation",
            "translated",
            "mistranslat",
            "machine translat",
            "google translate",
            "no english",
            "english please",
            "english support",
            "add english",
            "中文",
            "简体",
            "繁體",
            "русский",
            "перевод",
            "日本語",
            "한국어",
            "português",
            "español",
            "deutsch",
            "français",
            "türkçe",
        ],
        unless: &[],
    },
    Keywords {
        subject: "community",
        terms: &[
            "community",
            "playerbase",
            "player base",
            "the players are",
            "other players are",
            "toxic",
            "toxicity",
            "elitist",
            "gatekeep",
            "welcoming",
            "friendly community",
            "helpful community",
            "griefer",
            "griefing",
            "discord",
            "the forums",
            "steam forums",
            "subreddit",
        ],
        // "The community" is most often the modding one or the one the developers listen to, which
        // a labeller files under `mods` and `updates`. These terms turn away claims that are not
        // `community`.
        unless: &[
            "mods",
            "modded",
            "modding",
            "modder",
            "moddable",
            "sdk",
            "workshop",
            "custom maps",
            "custom levels",
            "dev",
            "devs",
            "developer",
            "developers",
            "listen",
            "listens",
            "listened",
            "listening",
            "feedback",
        ],
    },
    Keywords {
        subject: "mods",
        terms: &[
            // Not bare "mod", "модов" or "模组": a great many games call their own weapon upgrades
            // mods. The forms below only name the user-made kind.
            "modded",
            "modding",
            "modder",
            "moddable",
            "workshop",
            "steam workshop",
            "nexusmods",
            "nexus mods",
            "script extender",
            "total conversion",
            "custom maps",
            "custom levels",
            "user created",
            "user-created",
            "мастерская",
            "创意工坊",
        ],
        unless: &[],
    },
    Keywords {
        subject: "compatibility",
        terms: &[
            "steam deck",
            "steamdeck",
            "deck verified",
            "proton",
            "linux",
            "steamos",
            "macos",
            "mac os",
            "macbook",
            "ultrawide",
            "ultra wide",
            "21:9",
            "32:9",
            "multi monitor",
            "multi-monitor",
            "system requirements",
            "minimum requirements",
            "won't launch",
            "wont launch",
            "will not launch",
            "won't start",
            "wont start",
            "console port",
            "switch port",
            "handheld",
            "rog ally",
        ],
        unless: &[],
    },
    Keywords {
        subject: "policy",
        terms: &[
            "denuvo",
            "drm",
            "anti-cheat",
            "anticheat",
            "anti cheat",
            "battleye",
            "easy anti-cheat",
            "kernel level",
            "kernel-level",
            "ring 0",
            // Not bare "launcher": a grenade launcher is not a games launcher, and in a
            // shooter it is most of what the word means.
            "game launcher",
            "another launcher",
            "separate launcher",
            "third party launcher",
            "third-party launcher",
            "launcher required",
            "requires a launcher",
            "epic games launcher",
            "epic games account",
            "ubisoft connect",
            "ea app",
            "rockstar social club",
            "second account",
            "separate account",
            "third party account",
            "region lock",
            "region-lock",
            "region locked",
            "delisted",
            "eula",
            "terms of service",
            "always online",
            "always-online",
            "requires an account",
        ],
        unless: &[],
    },
    Keywords {
        // Not bare "sound" or "music": "sounds fun" is a verdict, "sounds like Dark Souls" is
        // genre, and "the music of the setting" is atmosphere. The words that are about the
        // audio itself carry a maker, a track or an ear with them.
        subject: "audio",
        terms: &[
            "soundtrack",
            "soundtracks",
            "ost",
            "bgm",
            // Not "score": in a games corpus it is usually the review score, and the music sense is
            // already caught by "soundtrack".
            "sound design",
            "sound effects",
            "sound effect",
            "sfx",
            "voice acting",
            "voice actor",
            "voice actors",
            "voiceover",
            "voice over",
            "dub",
            "dubbing",
            "audio mixing",
            "audio bug",
            "音楽",
            "音效",
            "配音",
            "саундтрек",
            "озвучка",
            "musik",
            "vertonung",
            "banda sonora",
            "doblaje",
            "trilha sonora",
            "dublagem",
        ],
        unless: &[],
    },
    Keywords {
        // The row is about being taught the game. Not "learning curve": how hard a game is to learn
        // is difficulty by the sheet's rule.
        subject: "tutorial",
        terms: &[
            "tutorial",
            "tutorials",
            "tutoriel",
            "tutoriales",
            "onboarding",
            "no explanation",
            "never explains",
            "does not explain",
            "doesn't explain",
            "explains nothing",
            "without explaining",
            "figure it out yourself",
            "figure out how",
            "wiki to play",
            "read the wiki",
            "チュートリアル",
            "教程",
            "新手教学",
            "튜토리얼",
            "обучение",
            "туториал",
            "einführung",
            "erklärt nichts",
        ],
        unless: &[],
    },
];

/// First match wins, in [`KEYWORDS`] order, so the rarer subject gets a claim that matches two.
#[must_use]
pub fn keyword_subject(claim: &str) -> Option<&'static str> {
    keyword_subject_among(claim, &[])
}

/// Naming the subjects per draw keeps the vocabulary of a subject that has enough labels and aims
/// the draw where the evidence is.
#[must_use]
pub fn keyword_subject_among(claim: &str, only: &[String]) -> Option<&'static str> {
    let haystack = claim.to_lowercase();
    KEYWORDS
        .iter()
        .filter(|keywords| only.is_empty() || only.iter().any(|name| name == keywords.subject))
        .find(|keywords| {
            keywords
                .terms
                .iter()
                .any(|term| contains_term(&haystack, term))
                && !keywords
                    .unless
                    .iter()
                    .any(|term| contains_term(&haystack, term))
        })
        .map(|keywords| keywords.subject)
}

pub(crate) fn contains_term(haystack: &str, term: &str) -> bool {
    if !term.is_ascii() {
        return haystack.contains(term);
    }
    let bytes = haystack.as_bytes();
    let mut from = 0;
    while let Some(at) = haystack[from..].find(term) {
        let start = from + at;
        let end = start + term.len();
        let before_is_word = start > 0 && is_word_byte(bytes[start - 1]);
        let after_is_word = end < bytes.len() && is_word_byte(bytes[end]);
        if !before_is_word && !after_is_word {
            return true;
        }
        // Advance by one byte, not by the term, so overlapping positions are seen. `find` returns a
        // char boundary, so stepping one byte and letting it resynchronise is safe on multi-byte
        // text.
        from = start + 1;
        if from >= haystack.len() {
            break;
        }
    }
    false
}

const fn is_word_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte >= 0x80
}

/// Every labelled claim is a query, not a centroid:
///
/// `policy` spans DRM, region locks and delistings, and their mean is near none of them. The common
/// subjects' claims are queries too, or one short query pulls in every short claim. A
/// nearest-neighbour vote, with every labelled claim voting.
#[derive(Debug)]
pub struct Neighbours {
    /// In [`KEYWORDS`] order.
    subjects: Vec<&'static str>,
    matrix: ndarray::Array2<f32>,
    /// `None` for a query of a common subject.
    owner: Vec<Option<usize>>,
}

impl Neighbours {
    /// `only` narrows the search to some rare subjects. The others keep voting, so a draw for
    /// `licensing` alone keeps `policy` claims about licence agreements out.
    ///
    /// # Errors
    ///
    /// Fails if the reference sets cannot be read or the forward pass fails.
    pub fn from_reference(
        embed: &mut impl FnMut(&[String]) -> Result<Vec<Vec<f32>>>,
        reference_root: &Path,
        batch_size: usize,
        only: Option<&[String]>,
    ) -> Result<Self> {
        let subjects: Vec<&'static str> = KEYWORDS
            .iter()
            .map(|keywords| keywords.subject)
            .filter(|subject| only.is_none_or(|wanted| wanted.iter().any(|w| w == subject)))
            .collect();
        if subjects.is_empty() {
            return Err(Error::NoReferenceSet {
                path: reference_root.to_path_buf(),
            });
        }
        let labelled = crate::claimset::labelled_claims(reference_root)?;

        let mut texts: Vec<String> = Vec::new();
        let mut owner: Vec<Option<usize>> = Vec::new();
        for claim in labelled {
            // A claim the labeller called contested is one two subjects fit, and a vote from
            // it is a vote for both.
            if claim.label.ambiguous || claim.text.trim().is_empty() {
                continue;
            }
            owner.push(
                subjects
                    .iter()
                    .position(|subject| *subject == claim.label.subject),
            );
            texts.push(claim.text);
        }
        if texts.is_empty() || owner.iter().all(Option::is_none) {
            return Err(Error::NoReferenceSet {
                path: reference_root.to_path_buf(),
            });
        }

        let mut rows: Vec<f32> = Vec::new();
        let mut dimensions = 0;
        for chunk in texts.chunks(batch_size.max(1)) {
            for vector in embed(chunk)? {
                dimensions = vector.len();
                rows.extend(vector);
            }
        }
        let matrix = ndarray::Array2::from_shape_vec((texts.len(), dimensions), rows)?;
        Ok(Self {
            subjects,
            matrix,
            owner,
        })
    }

    /// The second figure counts the queries of common subjects, which vote against.
    #[must_use]
    pub fn queries_per_subject(&self) -> (Vec<(&'static str, usize)>, usize) {
        let mut counts = vec![0; self.subjects.len()];
        let mut against = 0;
        for owner in &self.owner {
            match owner {
                Some(subject) => counts[*subject] += 1,
                None => against += 1,
            }
        }
        (self.subjects.iter().copied().zip(counts).collect(), against)
    }

    /// The margin is positive where the claim is nearer a labelled claim of that rare subject than
    /// of any common one. The batch is cut across every core because a single-threaded product took
    /// longer than the forward pass.
    fn margins(&self, batch: &[Vec<f32>]) -> Result<Vec<Option<(usize, f32)>>> {
        if batch.is_empty() {
            return Ok(Vec::new());
        }
        let dimensions = self.matrix.ncols();
        let flat: Vec<f32> = batch.iter().flat_map(|row| row.iter().copied()).collect();
        let claims = ndarray::Array2::from_shape_vec((batch.len(), dimensions), flat)?;

        let workers = std::thread::available_parallelism().map_or(1, usize::from);
        let slice = batch.len().div_ceil(workers).max(1);
        let found: Vec<Vec<Option<(usize, f32)>>> = std::thread::scope(|scope| {
            let handles: Vec<_> = claims
                .axis_chunks_iter(ndarray::Axis(0), slice)
                .map(|rows| scope.spawn(move || self.margins_of(&rows)))
                .collect();
            // A slice that panicked would leave the batch's answers misaligned with its
            // claims, and every claim after it labelled by the wrong margin. A crash is the
            // honest outcome.
            handles
                .into_iter()
                .map(|handle| handle.join().expect("a margin slice panicked"))
                .collect()
        });
        Ok(found.into_iter().flatten().collect())
    }

    fn margins_of(&self, claims: &ndarray::ArrayView2<'_, f32>) -> Vec<Option<(usize, f32)>> {
        let similarities = claims.dot(&self.matrix.t());
        similarities
            .rows()
            .into_iter()
            .map(|row| {
                let mut best_rare: Vec<f32> = vec![f32::NEG_INFINITY; self.subjects.len()];
                let mut best_common = f32::NEG_INFINITY;
                for (similarity, owner) in row.iter().zip(&self.owner) {
                    match owner {
                        Some(subject) => {
                            best_rare[*subject] = best_rare[*subject].max(*similarity);
                        }
                        None => best_common = best_common.max(*similarity),
                    }
                }
                best_rare
                    .iter()
                    .enumerate()
                    .filter(|(_, near)| near.is_finite())
                    .max_by(|(_, a), (_, b)| a.total_cmp(b))
                    .map(|(subject, near)| (subject, near - best_common))
            })
            .collect()
    }
}

#[derive(Debug)]
pub struct Retrieved {
    pub drawn: Vec<crate::claimset::DrawnReview>,
    /// The narrowest is the figure to read: a negative margin on a subject's last claim means the
    /// corpus barely holds it, and those labels will mostly say `gameplay`.
    pub by_subject: Vec<(&'static str, usize, f32, f32)>,
    pub claims_seen: u64,
}

/// Embeds the corpus as it goes, because a stored vector file cut by another splitter names claims
/// this one does not.
///
/// There is deliberately no floor on the margin: [`Retrieved::by_subject`] says whether a subject
/// was worth drawing. Every review carries `subset: "retrieved"`, and no prevalence figure may
/// count one.
///
/// # Errors
///
/// Fails if there is no capture, no reading, a different splitter cut the reading, or the forward
/// pass fails.
#[expect(
    clippy::too_many_arguments,
    reason = "a draw is its corpus, its reference set and its budget, and each is a separate thing"
)]
pub fn draw_by_neighbour(
    embed: &mut impl FnMut(&[String]) -> Result<Vec<Vec<f32>>>,
    neighbours: &Neighbours,
    out_dir: &Path,
    app_id: u32,
    dir: &Path,
    wanted: usize,
    batch_size: usize,
    mut on_progress: impl FnMut(u64),
) -> Result<Retrieved> {
    let snapshot = crate::embed::latest_snapshot(out_dir, app_id)?;
    let reading: crate::read::ReadReport = serde_json::from_slice(
        &std::fs::read(snapshot.join("reading.json")).map_err(|error| {
            Error::unless_missing(error, || Error::NoClassifications {
                path: snapshot.join("reading.json"),
            })
        })?,
    )?;
    let depth = reading.depth;

    let already = crate::claimset::already_drawn(dir);

    // The key is the margin turned upside down and quantised, so the bounded keeper's
    // "smallest" is "widest".
    let mut kept: Vec<crate::bounded::Smallest<u32, Near>> = neighbours
        .subjects
        .iter()
        .map(|_| crate::bounded::Smallest::new(wanted))
        .collect();
    let mut claims_seen = 0_u64;

    // Claims are embedded shortest first, as in the embedding pass: a batch pads to its longest
    // member, and in review order one wall of text pads hundreds of short claims.
    let window = batch_size.saturating_mul(64).max(batch_size);
    let mut pending: Vec<(String, crate::claims::Span, String)> = Vec::with_capacity(window);
    let mut flush = |pending: &mut Vec<(String, crate::claims::Span, String)>,
                     kept: &mut Vec<crate::bounded::Smallest<u32, Near>>|
     -> Result<()> {
        if pending.is_empty() {
            return Ok(());
        }
        pending.sort_unstable_by_key(|(_, _, text)| text.len());
        for chunk in pending.chunks(batch_size.max(1)) {
            let texts: Vec<String> = chunk.iter().map(|(_, _, text)| text.clone()).collect();
            let vectors = embed(&texts)?;
            let margins = neighbours.margins(&vectors)?;
            for ((id, at, _), found) in chunk.iter().zip(margins) {
                let Some((subject, margin)) = found else {
                    continue;
                };
                kept[subject].offer(margin_key(margin), (id.clone(), *at, margin));
            }
        }
        pending.clear();
        Ok(())
    };

    crate::capture::for_each_body(&snapshot, |id, _, text| {
        if already.contains(id) {
            return Ok(());
        }
        for (claim, span) in depth.claims_of(text).into_iter().zip(depth.spans_of(text)) {
            let trimmed = claim.trim();
            if trimmed.is_empty() {
                continue;
            }
            claims_seen += 1;
            pending.push((
                id.to_owned(),
                (
                    u32::try_from(span.start).unwrap_or(u32::MAX),
                    u32::try_from(span.end).unwrap_or(u32::MAX),
                ),
                trimmed.to_owned(),
            ));
            if pending.len() >= window {
                flush(&mut pending, &mut kept)?;
                on_progress(claims_seen);
            }
        }
        Ok(())
    })?;
    flush(&mut pending, &mut kept)?;
    on_progress(claims_seen);

    let found: Vec<Vec<Near>> = kept
        .into_iter()
        .map(crate::bounded::Smallest::take)
        .collect();
    let by_subject = neighbours
        .subjects
        .iter()
        .zip(&found)
        .map(|(subject, claims)| {
            let nearest = claims.first().map_or(0.0, |(_, _, s)| *s);
            let furthest = claims.last().map_or(0.0, |(_, _, s)| *s);
            (*subject, claims.len(), nearest, furthest)
        })
        .collect();
    let picks: Vec<Vec<(String, (u32, u32))>> = found
        .into_iter()
        .map(|claims| claims.into_iter().map(|(id, at, _)| (id, at)).collect())
        .collect();
    let (picks, _) = crate::claimset::round_robin(&picks, wanted);
    Ok(Retrieved {
        drawn: crate::claimset::handouts(&snapshot, app_id, depth, &picks, "retrieved", dir)?,
        by_subject,
        claims_seen,
    })
}

/// A margin lies in [-2, 2]. Quantised to a millionth, finer than an fp16 pass can tell apart, so
/// the ordering loses nothing.
fn margin_key(margin: f32) -> u32 {
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "clamped to [0, 4] and scaled to fit"
    )]
    let key = ((2.0 - margin.clamp(-2.0, 2.0)) * 1_000_000.0) as u32;
    key
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{
        Error, KEYWORDS, Neighbours, contains_term, draw_by_neighbour, keyword_subject,
        keyword_subject_among, margin_key,
    };

    /// A term listed twice is a term that was edited twice and reconciled neither time, and
    /// nothing else in the file would notice.
    #[test]
    fn no_term_is_listed_twice() {
        let mut seen = std::collections::HashSet::new();
        for keywords in KEYWORDS {
            for term in keywords.terms {
                assert!(seen.insert(*term), "{term:?} is listed twice");
                assert_eq!(
                    *term,
                    term.to_lowercase(),
                    "{term:?} is matched against lowercase and will never fire"
                );
            }
        }
    }

    #[test]
    fn every_keyword_list_names_a_subject_the_sheet_has() {
        for keywords in KEYWORDS {
            assert!(
                crate::taxonomy::SHEET
                    .iter()
                    .any(|category| category.id == keywords.subject),
                "{} is not a subject",
                keywords.subject
            );
        }
    }

    #[test]
    fn a_term_inside_a_longer_word_is_not_a_match() {
        assert_eq!(keyword_subject("a thoroughly modern shooter"), None);
        assert_eq!(keyword_subject("the workshopping of ideas"), None);
        assert_eq!(
            keyword_subject("the steam workshop is full of them"),
            Some("mods")
        );
    }

    #[test]
    fn the_rarer_subject_wins_a_claim_that_matches_two() {
        assert_eq!(
            keyword_subject("the VR modding scene is incredible"),
            Some("vr")
        );
    }

    #[test]
    fn a_draw_aimed_at_one_subject_matches_its_keywords_and_not_the_ones_above_it() {
        let only = |name: &str| vec![name.to_owned()];
        // `vr` comes before `mods` in the list, so without narrowing it takes the claim.
        assert_eq!(
            keyword_subject_among("the VR modding scene is incredible", &only("mods")),
            Some("mods")
        );
        // A claim only another subject's keywords match is not offered under the one asked for.
        assert_eq!(
            keyword_subject_among("no Steam Deck support", &only("licensing")),
            None
        );
        assert_eq!(
            keyword_subject_among("no Steam Deck support", &[]),
            Some("compatibility")
        );
    }

    #[test]
    fn the_modding_community_is_not_offered_as_community() {
        let only = |name: &str| vec![name.to_owned()];
        assert_eq!(
            keyword_subject_among(
                "cant wait for the modding community to take it somewhere",
                &only("community")
            ),
            None
        );
        assert_eq!(
            keyword_subject_among(
                "I hope that the community makes some cool mods",
                &only("community")
            ),
            None
        );
        assert_eq!(
            keyword_subject("the modding community keeps it alive"),
            Some("mods")
        );
        assert_eq!(
            keyword_subject_among("the devs never listen to the community", &only("community")),
            None
        );
        assert_eq!(
            keyword_subject_among("the community is toxic and elitist", &only("community")),
            Some("community")
        );
    }

    #[test]
    fn a_term_that_is_not_ascii_matches_without_a_boundary() {
        assert_eq!(keyword_subject("求求你们加个中文吧"), Some("language"));
        assert_eq!(keyword_subject("创意工坊的模组很多"), Some("mods"));
    }

    /// Each is the commonest wrong sense of a word on a list: a shooter's "launcher" is a weapon,
    /// an upgrade tree's "mods", "accessible" means easy to get into, and a publisher is tone deaf.
    #[test]
    fn the_wrong_sense_of_a_word_does_not_match() {
        assert_eq!(keyword_subject("the grenade launcher is devastating"), None);
        assert_eq!(keyword_subject("interesting weapon mods to unlock"), None);
        assert_eq!(
            keyword_subject("I found it entertaining and accessible"),
            None
        );
        assert_eq!(
            keyword_subject("way more fun against real players than bots"),
            None
        );
        assert_eq!(
            keyword_subject("a tone deaf announcement from the publisher"),
            None
        );
        assert_eq!(
            keyword_subject("upgrade your bear license, drink beer"),
            None
        );
        assert_eq!(keyword_subject("vive la DRG, longue vie a eux"), None);
        // "sounds like" is a comparison and "the score" is the review's, four times in six.
        assert_eq!(keyword_subject("it sounds like Dark Souls with guns"), None);
        assert_eq!(
            keyword_subject("its 97% review score is here for a reason"),
            None
        );
        // How hard a game is to learn is difficulty by the sheet's rule, not tutorial.
        assert_eq!(keyword_subject("the learning curve is brutal"), None);
    }

    #[test]
    fn audio_and_tutorial_have_keywords_that_reach_them() {
        assert_eq!(
            keyword_subject("the soundtrack is unbelievable"),
            Some("audio")
        );
        assert_eq!(
            keyword_subject("the voice acting carries the whole thing"),
            Some("audio")
        );
        assert_eq!(keyword_subject("音楽が最高"), Some("audio"));
        assert_eq!(
            keyword_subject("the tutorial teaches you nothing"),
            Some("tutorial")
        );
        assert_eq!(
            keyword_subject("the game never explains its systems"),
            Some("tutorial")
        );
        assert_eq!(
            keyword_subject("you have to read the wiki to play it"),
            Some("tutorial")
        );
    }

    #[test]
    fn punctuation_and_case_do_not_hide_a_term() {
        assert_eq!(keyword_subject("(VR) is unplayable"), Some("vr"));
        assert_eq!(keyword_subject("DENUVO. again."), Some("policy"));
        assert_eq!(
            keyword_subject("no Steam Deck support"),
            Some("compatibility")
        );
    }

    #[test]
    fn a_claim_about_nothing_on_the_lists_matches_no_subject() {
        assert_eq!(keyword_subject("the combat feels weightless"), None);
    }

    #[test]
    fn a_term_is_matched_only_where_a_word_begins_and_ends() {
        assert!(contains_term("mod list", "mod"));
        assert!(!contains_term("a xmod here", "mod"));
        assert!(
            contains_term("modern mod", "mod"),
            "a whole word after a part of one is still found"
        );
        assert!(!contains_term("mod_list", "mod"));
        assert!(!contains_term("mod\u{e9}", "mod"));
        assert!(!contains_term("\u{e9}mod", "mod"));
    }

    fn embedded(texts: &[String]) -> Vec<Vec<f32>> {
        texts
            .iter()
            .map(|text| {
                let text = text.to_lowercase();
                if text.contains("headset") {
                    vec![1.0, 0.0, 0.0]
                } else if text.contains("licence") {
                    vec![0.0, 1.0, 0.0]
                } else {
                    vec![0.0, 0.0, 1.0]
                }
            })
            .collect()
    }

    /// The verdict is review 3 of the corpus `read::tests` writes.
    fn reference(root: &Path) {
        let game = root.join("1");
        std::fs::create_dir_all(&game).unwrap();
        let claims = [
            ("10", "The headset tracking is great.", "vr", false),
            ("11", "The licence agreement is absurd.", "licensing", false),
            ("3", "It is fun.", "verdict", false),
            ("12", "The headset feels heavy.", "vr", true),
            ("13", "   ", "gameplay", false),
        ];
        let drawn: Vec<serde_json::Value> = claims
            .iter()
            .map(|(id, text, _, _)| {
                serde_json::json!({
                    "id": id, "app_id": 1, "language": "english", "subset": "random",
                    "claims": [{"index": 0, "start": 0, "end": text.len(), "text": text}],
                })
            })
            .collect();
        let labels: Vec<serde_json::Value> = claims
            .iter()
            .map(|(id, text, subject, ambiguous)| {
                serde_json::json!({
                    "review_id": id, "index": 0, "app_id": 1,
                    "language": "english", "subset": "random", "start": 0, "end": text.len(),
                    "subject": subject, "polarity": "praise", "ironic": false,
                    "confidence": "high", "ambiguous": ambiguous, "split_wrong": false,
                })
            })
            .collect();
        std::fs::write(
            game.join("sample.json"),
            serde_json::to_vec(&drawn).unwrap(),
        )
        .unwrap();
        std::fs::write(
            game.join("labels.json"),
            serde_json::to_vec(&labels).unwrap(),
        )
        .unwrap();
    }

    fn neighbours(root: &Path, only: Option<&[String]>) -> crate::Result<Neighbours> {
        Neighbours::from_reference(&mut |texts: &[String]| Ok(embedded(texts)), root, 2, only)
    }

    #[test]
    fn every_clear_labelled_claim_is_a_query_for_its_subject_or_against_every_rare_one() {
        let dir = crate::tempdir::Dir::new();
        reference(dir.path());

        let (queries, against) = neighbours(dir.path(), None).unwrap().queries_per_subject();
        let held = |subject: &str| queries.iter().find(|(id, _)| *id == subject).unwrap().1;
        assert_eq!(queries.len(), KEYWORDS.len());
        assert_eq!((held("vr"), held("licensing"), held("mods")), (1, 1, 0));
        assert_eq!(
            against, 1,
            "the verdict votes against; the contested and empty do not vote"
        );

        let only = ["vr".to_owned()];
        assert_eq!(
            neighbours(dir.path(), Some(&only))
                .unwrap()
                .queries_per_subject(),
            (vec![("vr", 1)], 2),
            "a rare subject not drawn for joins the common subjects in voting against"
        );

        let nothing_labelled = ["tutorial".to_owned()];
        assert!(matches!(
            neighbours(dir.path(), Some(&nothing_labelled)),
            Err(Error::NoReferenceSet { .. })
        ));
        let empty = crate::tempdir::Dir::new();
        assert!(matches!(
            neighbours(empty.path(), None),
            Err(Error::NoReferenceSet { .. })
        ));
    }

    #[test]
    fn a_claim_goes_to_its_nearest_rare_subject_by_its_margin_over_the_nearest_common_one() {
        let dir = crate::tempdir::Dir::new();
        reference(dir.path());
        let only = ["vr".to_owned(), "licensing".to_owned()];
        let neighbours = neighbours(dir.path(), Some(&only)).unwrap();
        let vr = neighbours.subjects.iter().position(|s| *s == "vr").unwrap();
        let licensing = neighbours
            .subjects
            .iter()
            .position(|s| *s == "licensing")
            .unwrap();

        assert_eq!(
            neighbours.margins(&[]).unwrap(),
            <[Option<(usize, f32)>; 0]>::default()
        );
        let found = neighbours
            .margins(&[vec![0.8, 0.0, 0.6], vec![0.0, 0.28, 0.96]])
            .unwrap();
        let [Some((first, near)), Some((second, far))] = found[..] else {
            panic!("every claim sits nearest some rare subject: {found:?}");
        };
        assert_eq!((first, second), (vr, licensing));
        assert!((near - 0.2).abs() < 1e-6, "{near}");
        assert!((far + 0.68).abs() < 1e-6, "{far}");
    }

    #[test]
    fn a_wider_margin_is_a_smaller_key_and_a_margin_past_the_ends_is_held_at_them() {
        assert_eq!(margin_key(2.0), 0);
        assert_eq!(margin_key(0.5), 1_500_000);
        assert_eq!(margin_key(-2.0), 4_000_000);
        assert_eq!(margin_key(-3.0), margin_key(-2.0));
        assert!(margin_key(0.3) < margin_key(0.2));
    }

    #[test]
    fn a_retrieval_draw_looks_at_every_claim_of_every_review_not_already_drawn() {
        let dir = crate::tempdir::Dir::new();
        reference(&dir.path().join("reference"));
        let snapshot = crate::read::tests::read_corpus_of(dir.path(), 1);
        let neighbours = neighbours(&dir.path().join("reference"), None).unwrap();
        let mut told = Vec::new();
        let found = draw_by_neighbour(
            &mut |texts: &[String]| Ok(embedded(texts)),
            &neighbours,
            dir.path(),
            1,
            &dir.path().join("reference").join("1"),
            2,
            4,
            |seen| told.push(seen),
        )
        .unwrap();
        assert!(snapshot.exists());
        // Ten claims in the corpus, less the one of review 3, which the set already holds.
        assert_eq!(found.claims_seen, 9);
        assert_eq!(
            told,
            [9],
            "nine claims are one window of a batch of four, embedded and told once"
        );
    }
}
