use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, TryLockError},
    time::{Duration, Instant},
};

use super::text;

const IDLE: Duration = Duration::from_secs(120);

pub(super) const LOOK_EVERY: Duration = Duration::from_secs(30);

pub(super) struct Kept<T>(Arc<Mutex<Slot<T>>>);

struct Slot<T> {
    model: Option<(PathBuf, T)>,
    used: Instant,
}

impl<T> Default for Kept<T> {
    fn default() -> Self {
        Self(Arc::new(Mutex::new(Slot {
            model: None,
            used: Instant::now(),
        })))
    }
}

impl<T> Clone for Kept<T> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<T> Kept<T> {
    pub(super) fn lock(&self) -> Result<Held<'_, T>, String> {
        self.0
            .lock()
            .map(Held)
            .map_err(|poisoned| poisoned.to_string())
    }

    pub(super) fn try_lock(&self) -> Result<Option<Held<'_, T>>, String> {
        match self.0.try_lock() {
            Ok(slot) => Ok(Some(Held(slot))),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Poisoned(poisoned)) => Err(poisoned.to_string()),
        }
    }

    pub(super) fn let_go_if_idle(&self) {
        if let Ok(mut slot) = self.0.try_lock()
            && slot.used.elapsed() >= IDLE
        {
            slot.model = None;
        }
    }

    pub(super) fn let_go(&self) {
        if let Ok(mut slot) = self.0.lock() {
            slot.model = None;
        }
    }
}

pub(super) struct Held<'a, T>(MutexGuard<'a, Slot<T>>);

impl<T> Drop for Held<'_, T> {
    fn drop(&mut self) {
        self.0.used = Instant::now();
    }
}

impl<T> Held<'_, T> {
    pub(super) fn get(
        &mut self,
        from: &Path,
        load: impl FnOnce(&Path) -> steamgauge_core::Result<T>,
    ) -> Result<&mut T, String> {
        if self
            .0
            .model
            .as_ref()
            .is_none_or(|(loaded, _)| loaded != from)
        {
            self.0.model = None;
            self.0.model = Some((from.to_owned(), load(from).map_err(text)?));
        }
        self.0
            .model
            .as_mut()
            .map(|(_, model)| model)
            .ok_or_else(|| "the model did not load".to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_model_is_loaded_once_while_it_is_used() {
        let kept: Kept<u32> = Kept::default();
        let mut loads = 0;
        for _ in 0..3 {
            let mut held = kept.lock().unwrap();
            let model = held
                .get(Path::new("a"), |_| {
                    loads += 1;
                    Ok(7)
                })
                .unwrap();
            assert_eq!(*model, 7);
        }
        assert_eq!(loads, 1);
    }

    #[test]
    fn a_model_from_another_path_replaces_the_one_kept() {
        let kept: Kept<&str> = Kept::default();
        let mut held = kept.lock().unwrap();
        assert_eq!(
            *held.get(Path::new("small"), |_| Ok("small")).unwrap(),
            "small"
        );
        assert_eq!(
            *held.get(Path::new("standard"), |_| Ok("standard")).unwrap(),
            "standard"
        );
    }

    #[test]
    fn a_model_in_use_is_not_let_go_and_a_recent_one_is_kept() {
        let kept: Kept<u32> = Kept::default();
        let mut held = kept.lock().unwrap();
        held.get(Path::new("a"), |_| Ok(1)).unwrap();
        kept.let_go_if_idle();
        assert!(held.0.model.is_some());
        drop(held);
        kept.let_go_if_idle();
        assert!(kept.lock().unwrap().0.model.is_some());
    }

    #[test]
    fn a_model_unused_for_the_idle_time_is_let_go() {
        let kept: Kept<u32> = Kept::default();
        kept.lock().unwrap().get(Path::new("a"), |_| Ok(1)).unwrap();
        kept.0.lock().unwrap().used = Instant::now().checked_sub(IDLE).unwrap();
        kept.let_go_if_idle();
        assert!(kept.0.lock().unwrap().model.is_none());
    }

    #[test]
    fn a_copy_of_a_kept_model_shares_its_slot() {
        let kept: Kept<u32> = Kept::default();
        let copy = kept.clone();
        copy.lock().unwrap().get(Path::new("a"), |_| Ok(1)).unwrap();
        assert!(kept.lock().unwrap().0.model.is_some());
    }

    #[test]
    fn a_free_slot_is_handed_over_without_waiting() {
        let kept: Kept<u32> = Kept::default();
        assert!(kept.try_lock().unwrap().is_some());
    }

    #[test]
    fn a_model_let_go_is_gone() {
        let kept: Kept<u32> = Kept::default();
        kept.lock().unwrap().get(Path::new("a"), |_| Ok(1)).unwrap();
        kept.let_go();
        assert!(kept.0.lock().unwrap().model.is_none());
    }

    #[test]
    fn a_model_is_idle_from_when_its_use_ends() {
        let kept: Kept<u32> = Kept::default();
        kept.0.lock().unwrap().used = Instant::now().checked_sub(IDLE).unwrap();
        drop(kept.lock().unwrap());
        assert!(kept.0.lock().unwrap().used.elapsed() < IDLE);
    }

    #[test]
    fn somebody_else_holding_it_is_told_rather_than_waited_for() {
        let kept: Kept<u32> = Kept::default();
        let _held = kept.lock().unwrap();
        assert!(kept.try_lock().unwrap().is_none());
    }
}
