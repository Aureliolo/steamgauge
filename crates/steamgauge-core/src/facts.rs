//! What the store says about a game that the reader and the labeller are both told.
//!
//! Only one fact, on purpose: a label must measure what the text says, not what the labeller was
//! told. A headset-only game changes how "get this" and motion-sickness claims read.
//! Kept as `game.json` beside a capture and its reference sets, so no read needs the network.

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::Result;

pub const FILE: &str = "game.json";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Facts {
    pub headset_only: bool,
}

impl Facts {
    #[must_use]
    pub fn load(dir: &Path) -> Option<Self> {
        serde_json::from_slice(&std::fs::read(dir.join(FILE)).ok()?).ok()
    }

    /// # Errors
    ///
    /// Fails if the file cannot be written.
    pub fn save(&self, dir: &Path) -> Result<()> {
        crate::whole_file::write(&dir.join(FILE), &serde_json::to_vec_pretty(self)?)?;
        Ok(())
    }

    /// The facts kept in `dir` or up to three directories above it: a set's handout sits that
    /// far below the game it was drawn from, and no further up is any game's.
    #[must_use]
    pub fn around(dir: &Path) -> Option<Self> {
        dir.ancestors().take(4).find_map(Self::load)
    }
}

#[must_use]
pub fn of_game(captures: &Path, reference_game: &Path, app_id: u32) -> Option<Facts> {
    Facts::load(&captures.join(format!("appid={app_id}"))).or_else(|| Facts::load(reference_game))
}

/// The store's category for a game played only in a VR headset. Matched by id, because the
/// store answers in the language of whoever asks.
pub const VR_ONLY: u64 = 54;

/// Whether an `appdetails` answer lists the game as VR Only. `None` where it holds no data for the
/// app: a delisted or region-locked game is not known to be played on a screen.
#[must_use]
pub fn headset_only_in(body: &serde_json::Value, app_id: u32) -> Option<bool> {
    let data = body.get(app_id.to_string())?.get("data")?;
    Some(
        data.get("categories")
            .and_then(serde_json::Value::as_array)
            .is_some_and(|categories| {
                categories.iter().any(|category| {
                    category.get("id").and_then(serde_json::Value::as_u64) == Some(VR_ONLY)
                })
            }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_store_says_headset_only_by_the_category_and_not_its_name() {
        // As the store answered for Beat Saber, asked from a machine set to Chinese.
        let beat_saber = serde_json::json!({
            "620980": {"success": true, "data": {"categories": [
                {"id": 2, "description": "单人"},
                {"id": 54, "description": "VR 独占"}
            ]}}
        });
        assert_eq!(headset_only_in(&beat_saber, 620_980), Some(true));
        let flat = serde_json::json!({"920210": {"success": true, "data": {"categories": [
            {"id": 53, "description": "VR Supported"}
        ]}}});
        assert_eq!(
            headset_only_in(&flat, 920_210),
            Some(false),
            "playable in a headset is not played only in one"
        );
        let delisted = serde_json::json!({"1": {"success": false}});
        assert_eq!(headset_only_in(&delisted, 1), None);
    }

    #[test]
    fn a_handout_finds_the_facts_of_the_game_it_was_drawn_from() {
        let dir = crate::tempdir::Dir::new();
        let game = dir.path();
        let handout = game.join("retrieved").join("revisit");
        std::fs::create_dir_all(&handout).unwrap();
        Facts { headset_only: true }.save(game).unwrap();
        assert_eq!(Facts::around(&handout), Some(Facts { headset_only: true }));
    }

    #[test]
    fn facts_that_cannot_be_written_whole_leave_the_ones_before() {
        let dir = crate::tempdir::Dir::new();
        Facts { headset_only: true }.save(dir.path()).unwrap();
        let before = std::fs::read(dir.path().join(FILE)).unwrap();
        std::fs::create_dir(crate::whole_file::beside(&dir.path().join(FILE))).unwrap();

        assert!(
            Facts {
                headset_only: false
            }
            .save(dir.path())
            .is_err()
        );
        assert_eq!(std::fs::read(dir.path().join(FILE)).unwrap(), before);
    }

    #[test]
    fn a_game_s_facts_come_from_beside_its_capture_and_else_beside_its_reference_sets() {
        let dir = crate::tempdir::Dir::new();
        let captures = dir.path().join("captures");
        let reference = dir.path().join("reference").join("620980");
        std::fs::create_dir_all(captures.join("appid=620980")).unwrap();
        std::fs::create_dir_all(&reference).unwrap();
        Facts {
            headset_only: false,
        }
        .save(&reference)
        .unwrap();
        assert_eq!(
            of_game(&captures, &reference, 620_980),
            Some(Facts {
                headset_only: false
            })
        );
        Facts { headset_only: true }
            .save(&captures.join("appid=620980"))
            .unwrap();
        assert_eq!(
            of_game(&captures, &reference, 620_980),
            Some(Facts { headset_only: true }),
            "the capture's own facts come first"
        );
        assert_eq!(of_game(&captures, &dir.path().join("none"), 1), None);
    }
}
