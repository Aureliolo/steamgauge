//! Subjects a game's players raise that the fixed taxonomy has no row for.
//!
//! A language model names them from the diverse handout. Each must cite, by id, enough reviews
//! that are in the handout, so a hallucinated subject never reaches a report.

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::{Result, figure_text::thousands};

/// Distinct reviews a subject needs behind it: one is an anecdote, two a coincidence.
pub const ENOUGH_REVIEWS: usize = 3;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Induced {
    /// Short, lowercase, hyphenated.
    pub id: String,
    pub label: String,
    /// One sentence a labeller could work from: what belongs here, and what does not.
    pub description: String,
    /// The fixed subject this refines, so a report can show it under that row.
    #[serde(default)]
    pub refines: Option<String>,
    pub evidence: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InducedSet {
    pub app_id: u32,
    /// Which draw this was induced from, so the same seed can rebuild the handout.
    pub seed: u64,
    pub handout_size: usize,
    pub induced_by: String,
    pub subjects: Vec<Induced>,
}

/// Game, draw and review count come from the handout at ingest, not the model: a restated
/// seed can be mistyped and discard a good reading.
#[derive(Debug, Clone, Deserialize)]
pub struct Returned {
    pub induced_by: String,
    pub subjects: Vec<Induced>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Refused {
    pub id: String,
    pub reason: String,
}

/// A subject that breaks a rule is refused whole, never kept with a note or with its bad
/// evidence subtracted.
#[must_use]
pub fn check(returned: &Returned, handout_ids: &[String]) -> (Vec<Induced>, Vec<Refused>) {
    let known: std::collections::HashSet<&str> = handout_ids.iter().map(String::as_str).collect();
    let sheet: std::collections::HashSet<&str> =
        crate::taxonomy::SHEET.iter().map(|c| c.id).collect();

    let mut kept = Vec::new();
    let mut refused = Vec::new();
    let mut seen_ids: std::collections::HashSet<String> = std::collections::HashSet::new();

    for subject in &returned.subjects {
        let id = subject.id.trim().to_lowercase();
        if id.is_empty() || !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
            refused.push(Refused {
                id: subject.id.clone(),
                reason: "id must be lowercase letters, digits and hyphens".to_owned(),
            });
            continue;
        }
        if sheet.contains(id.as_str()) {
            refused.push(Refused {
                id,
                reason: "already a fixed subject; a refinement needs its own id".to_owned(),
            });
            continue;
        }
        if !seen_ids.insert(id.clone()) {
            refused.push(Refused {
                id,
                reason: "named twice".to_owned(),
            });
            continue;
        }
        if let Some(parent) = &subject.refines
            && !sheet.contains(parent.as_str())
        {
            refused.push(Refused {
                id,
                reason: format!("refines `{parent}`, which is not a fixed subject"),
            });
            continue;
        }

        // A review cited twice is one review, and citing it twice is untidy rather than
        // dishonest. Citing one the handout never held is the thing that refuses a subject.
        let mut cited: Vec<&String> = subject.evidence.iter().collect();
        cited.sort();
        cited.dedup();
        let evidence: Vec<String> = cited
            .iter()
            .filter(|review| known.contains(review.as_str()))
            .map(|review| (*review).clone())
            .collect();
        let invented = cited.len() - evidence.len();
        if invented > 0 {
            refused.push(Refused {
                id,
                reason: format!(
                    "{} of its evidence names reviews not in the handout",
                    thousands(invented as u64)
                ),
            });
            continue;
        }
        if evidence.len() < ENOUGH_REVIEWS {
            refused.push(Refused {
                id,
                reason: format!(
                    "{} review(s) is not enough; {} distinct ones are needed",
                    thousands(evidence.len() as u64),
                    thousands(ENOUGH_REVIEWS as u64)
                ),
            });
            continue;
        }

        kept.push(Induced {
            id,
            label: subject.label.trim().to_owned(),
            description: subject.description.trim().to_owned(),
            refines: subject.refines.clone(),
            evidence,
        });
    }
    (kept, refused)
}

#[must_use]
pub fn default_path(app_id: u32) -> std::path::PathBuf {
    std::path::PathBuf::from("reference")
        .join("induced")
        .join(format!("{app_id}.json"))
}

/// # Errors
///
/// Fails only if the file is read and is malformed. A file that cannot be read is `None`.
pub fn load(path: &Path) -> Result<Option<InducedSet>> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
        Err(_) => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn returned(subjects: Vec<Induced>) -> Returned {
        Returned {
            induced_by: "test".to_owned(),
            subjects,
        }
    }

    fn subject(id: &str, evidence: &[&str]) -> Induced {
        Induced {
            id: id.to_owned(),
            label: id.to_owned(),
            description: "a subject".to_owned(),
            refines: None,
            evidence: evidence.iter().map(|s| (*s).to_owned()).collect(),
        }
    }

    fn handout() -> Vec<String> {
        ["1", "2", "3", "4"]
            .iter()
            .map(|s| (*s).to_owned())
            .collect()
    }

    #[test]
    fn a_game_s_induced_subjects_live_under_reference_induced_by_its_app_id() {
        assert_eq!(
            default_path(620_980),
            Path::new("reference").join("induced").join("620980.json")
        );
    }

    #[test]
    fn a_subject_with_enough_real_evidence_is_kept() {
        let (kept, refused) = check(
            &returned(vec![subject("mud", &["1", "2", "3"])]),
            &handout(),
        );
        assert_eq!(kept.len(), 1);
        assert!(refused.is_empty());
    }

    #[test]
    fn evidence_the_handout_never_held_refuses_the_subject() {
        // A model that cites review 99 in a handout of four is making it up, and a subject
        // that rests on made-up reviews is not kept with the real ones subtracted.
        let (kept, refused) = check(
            &returned(vec![subject("mud", &["1", "2", "3", "99"])]),
            &handout(),
        );
        assert!(kept.is_empty());
        assert!(
            refused[0].reason.contains("not in the handout"),
            "{}",
            refused[0].reason
        );
    }

    #[test]
    fn two_reviews_are_a_coincidence_not_a_subject() {
        let (kept, refused) = check(
            &returned(vec![subject("mud", &["1", "2", "2"])]),
            &handout(),
        );
        assert!(kept.is_empty(), "a duplicated id is one review");
        assert!(refused[0].reason.contains("not enough"));
    }

    #[test]
    fn a_fixed_subject_cannot_be_induced_again() {
        let (kept, refused) = check(
            &returned(vec![subject("gameplay", &["1", "2", "3"])]),
            &handout(),
        );
        assert!(kept.is_empty());
        assert!(refused[0].reason.contains("already a fixed subject"));
    }

    #[test]
    fn a_refinement_must_refine_something_that_exists() {
        let mut fine = subject("mud-physics", &["1", "2", "3"]);
        fine.refines = Some("gameplay".to_owned());
        let mut broken = subject("jump-scares", &["1", "2", "3"]);
        broken.refines = Some("scariness".to_owned());
        let (kept, refused) = check(&returned(vec![fine, broken]), &handout());
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].id, "mud-physics");
        assert!(refused[0].reason.contains("not a fixed subject"));
    }

    #[test]
    fn ids_are_made_safe_for_a_table_and_a_url() {
        let (kept, refused) = check(
            &returned(vec![subject("Mud Physics", &["1", "2", "3"])]),
            &handout(),
        );
        assert!(kept.is_empty(), "a space is not allowed");
        assert_eq!(refused.len(), 1);

        let (kept, _) = check(
            &returned(vec![subject("Mud-Physics", &["1", "2", "3"])]),
            &handout(),
        );
        assert_eq!(
            kept[0].id, "mud-physics",
            "case is folded rather than refused"
        );

        let (kept, refused) = check(
            &returned(vec![
                subject("mud-physics", &["1", "2", "3"]),
                subject("MUD-PHYSICS", &["1", "2", "3"]),
            ]),
            &handout(),
        );
        assert_eq!(kept.len(), 1);
        assert!(refused[0].reason.contains("named twice"));
    }
}
