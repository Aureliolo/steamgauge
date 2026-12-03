//! Reading times on this machine's processor, per size and language, so a choice between sizes can
//! say what each costs here.
//!
//! A published figure cannot say how fast this processor is, and a one-language reading takes only
//! a share of the whole capture's time.

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::Result;
use crate::reader::Size;

pub const FILE: &str = "reading-times.json";

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ReadingTimes {
    taken: Vec<Taken>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Taken {
    reader: String,
    /// `None` for a reading of every language.
    language: Option<String>,
    seconds: f64,
    /// Reviews in the captures read, whatever the language: all that is known before a game is
    /// read.
    reviews: u64,
}

impl ReadingTimes {
    /// A missing or unreadable file gives none: a reading must never wait on an estimate.
    #[must_use]
    pub fn load(dir: &Path) -> Self {
        std::fs::read(dir.join(FILE))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    /// # Errors
    ///
    /// Fails if the file cannot be written.
    pub fn save(&self, dir: &Path) -> Result<()> {
        crate::whole_file::write(&dir.join(FILE), &serde_json::to_vec_pretty(self)?)?;
        Ok(())
    }

    pub fn note(&mut self, size: &Size, language: Option<&str>, seconds: f64, reviews: u64) {
        if reviews == 0 || !seconds.is_finite() || seconds <= 0.0 {
            return;
        }
        if let Some(taken) = self
            .taken
            .iter_mut()
            .find(|taken| taken.reader == size.name && taken.language.as_deref() == language)
        {
            taken.seconds += seconds;
            taken.reviews += reviews;
        } else {
            self.taken.push(Taken {
                reader: size.name.to_owned(),
                language: language.map(str::to_owned),
                seconds,
                reviews,
            });
        }
    }

    /// From its own readings where it has any, else another size's in the same language scaled by
    /// the two sizes' processor seconds. `None` where nothing is read in that language: a ratio
    /// says how much longer, never how long.
    #[must_use]
    #[expect(
        clippy::cast_precision_loss,
        reason = "review counts are far below 2^53"
    )]
    pub fn seconds(&self, size: &Size, language: Option<&str>, reviews: u64) -> Option<f64> {
        let per_review = |taken: &Taken| taken.seconds / taken.reviews as f64;
        if let Some(taken) = self.find(size.name, language) {
            return Some(per_review(taken) * reviews as f64);
        }
        crate::reader::SIZES.iter().find_map(|other| {
            let taken = self.find(other.name, language)?;
            let scale = size.processor_seconds / other.processor_seconds;
            Some(per_review(taken) * scale * reviews as f64)
        })
    }

    fn find(&self, reader: &str, language: Option<&str>) -> Option<&Taken> {
        self.taken
            .iter()
            .find(|taken| taken.reader == reader && taken.language.as_deref() == language)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn size(name: &str) -> &'static Size {
        Size::named(name).unwrap()
    }

    #[test]
    fn a_size_read_here_is_timed_from_its_own_readings() {
        let mut times = ReadingTimes::default();
        times.note(size("small"), Some("english"), 60.0, 10_000);
        times.note(size("small"), Some("english"), 90.0, 5_000);

        assert_eq!(
            times.seconds(size("small"), Some("english"), 15_000),
            Some(150.0)
        );
    }

    #[test]
    fn a_reading_of_another_size_or_language_is_kept_apart() {
        let mut times = ReadingTimes::default();
        times.note(size("small"), Some("english"), 60.0, 10_000);
        times.note(size("small"), None, 90.0, 5_000);
        times.note(size("standard"), Some("english"), 300.0, 10_000);

        assert_eq!(
            times.seconds(size("small"), Some("english"), 10_000),
            Some(60.0)
        );
        assert_eq!(times.seconds(size("small"), None, 5_000), Some(90.0));
        assert_eq!(
            times.seconds(size("standard"), Some("english"), 10_000),
            Some(300.0)
        );
    }

    #[test]
    fn a_size_not_yet_read_here_is_scaled_from_one_that_was() {
        let mut times = ReadingTimes::default();
        times.note(size("small"), None, 36.0, 1_000);

        let standard = times.seconds(size("standard"), None, 1_000).unwrap();
        assert!((standard - 284.9).abs() < 1e-9, "{standard}");
    }

    #[test]
    fn nothing_read_in_a_language_says_nothing_about_how_long_it_takes() {
        let mut times = ReadingTimes::default();
        times.note(size("small"), None, 60.0, 10_000);

        assert_eq!(times.seconds(size("small"), Some("english"), 10_000), None);
        assert_eq!(
            ReadingTimes::default().seconds(size("standard"), None, 10_000),
            None
        );
    }

    #[test]
    fn a_reading_that_took_no_time_or_read_nothing_is_not_kept() {
        let mut times = ReadingTimes::default();
        times.note(size("small"), None, 0.0, 10_000);
        times.note(size("small"), None, 60.0, 0);
        times.note(size("small"), None, f64::NAN, 10_000);

        assert_eq!(times, ReadingTimes::default());
    }

    #[test]
    fn reading_times_that_cannot_be_written_whole_leave_the_ones_before() {
        let dir = crate::tempdir::Dir::new();
        let mut times = ReadingTimes::default();
        times.note(size("standard"), Some("english"), 90.0, 3_000);
        times.save(dir.path()).unwrap();
        let before = std::fs::read(dir.path().join(FILE)).unwrap();
        std::fs::create_dir(crate::whole_file::beside(&dir.path().join(FILE))).unwrap();
        times.note(size("small"), None, 60.0, 1_000);

        assert!(times.save(dir.path()).is_err());
        assert_eq!(std::fs::read(dir.path().join(FILE)).unwrap(), before);
    }

    #[test]
    fn the_times_survive_being_kept() {
        let dir = crate::tempdir::Dir::new();
        let mut times = ReadingTimes::default();
        times.note(size("standard"), Some("english"), 90.0, 3_000);
        times.save(dir.path()).unwrap();

        assert_eq!(ReadingTimes::load(dir.path()), times);
        assert_eq!(
            ReadingTimes::load(&dir.path().join("elsewhere")),
            ReadingTimes::default()
        );
    }
}
