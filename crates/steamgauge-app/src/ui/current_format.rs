use std::{
    path::{Path, PathBuf},
    sync::{Once, OnceLock},
};

use tauri::{AppHandle, Manager as _};

use super::settings::{self, Settings};

static LIBRARY: OnceLock<PathBuf> = OnceLock::new();
static FORMAT: Once = Once::new();

const MARKER: &str = "current-format-version";

pub(super) fn library_path(app: &AppHandle) -> PathBuf {
    LIBRARY.get_or_init(|| bring(app)).clone()
}

pub(super) fn library_dir(app: &AppHandle) -> PathBuf {
    let library = library_path(app);
    FORMAT.call_once(|| {
        bring_once_per_version(&library, env!("CARGO_PKG_VERSION"), |library| {
            steamgauge_core::current_format::bring_library(library)
                .is_ok_and(|brought| brought.failed.is_empty())
        });
    });
    library
}

pub(super) fn bring_in_background(app: &AppHandle, then: impl FnOnce(&AppHandle) + Send + 'static) {
    let app = app.clone();
    std::thread::spawn(move || {
        library_dir(&app);
        then(&app);
    });
}

fn bring_once_per_version(library: &Path, version: &str, bring: impl FnOnce(&Path) -> bool) {
    let marker = library.join(MARKER);
    let done = std::fs::read_to_string(&marker).is_ok_and(|held| held.trim() == version);
    if !done && library.is_dir() && bring(library) {
        let _ = steamgauge_core::whole_file::write(&marker, version.as_bytes());
    }
}

fn bring(app: &AppHandle) -> PathBuf {
    if let Some(file) = settings::file(app) {
        bring_settings(&file);
    }
    place_library(app)
}

// Local app data, since the roaming folder travels with a roaming profile. An app opened from a
// menu has no working directory worth writing to.
fn place_library(app: &AppHandle) -> PathBuf {
    if let Some(chosen) = std::env::var_os("STEAMGAUGE_DATA") {
        return PathBuf::from(chosen);
    }
    let paths = app.path();
    match (paths.app_data_dir(), paths.app_local_data_dir()) {
        (Ok(roaming), Ok(local)) => settle_library(&roaming.join("data"), &local.join("data")),
        (_, Ok(local)) => local.join("data"),
        _ => PathBuf::from("data"),
    }
}

fn settle_library(roaming: &Path, local: &Path) -> PathBuf {
    if roaming == local || local.exists() || !roaming.is_dir() {
        return local.to_path_buf();
    }
    let moved = local
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| std::fs::rename(roaming, local));
    if moved.is_ok() {
        local.to_path_buf()
    } else {
        roaming.to_path_buf()
    }
}

fn bring_settings(file: &Path) {
    let Ok(bytes) = std::fs::read(file) else {
        return;
    };
    let Ok(serde_json::Value::Object(kept)) = serde_json::from_slice(&bytes) else {
        return;
    };
    let Ok(serde_json::Value::Object(mut whole)) = serde_json::to_value(Settings::default()) else {
        return;
    };
    if whole.keys().all(|key| kept.contains_key(key)) {
        return;
    }
    for (key, value) in kept {
        if whole.contains_key(&key) {
            whole.insert(key, value);
        }
    }
    if let Ok(settings) = serde_json::from_value::<Settings>(serde_json::Value::Object(whole)) {
        let _ = settings.write_to(file);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir()
                .join(format!("steamgauge-library-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn the_library_is_brought_to_the_current_format_once_per_version() {
        let scratch = Scratch::new("format-once");
        let mut runs = 0;
        for version in ["1.0.0", "1.0.0", "1.0.0", "1.0.1"] {
            bring_once_per_version(&scratch.0, version, |_| {
                runs += 1;
                true
            });
        }
        assert_eq!(runs, 2);
    }

    #[test]
    fn a_library_that_could_not_be_brought_is_tried_again_at_the_next_start() {
        let scratch = Scratch::new("format-failed");
        let mut runs = 0;
        for _ in 0..2 {
            bring_once_per_version(&scratch.0, "1.0.0", |_| {
                runs += 1;
                false
            });
        }
        assert_eq!(runs, 2);
    }

    #[test]
    fn a_first_start_keeps_the_library_in_the_local_folder() {
        let scratch = Scratch::new("first");
        let (roaming, local) = (scratch.0.join("Roaming/data"), scratch.0.join("Local/data"));
        assert_eq!(settle_library(&roaming, &local), local);
        assert!(!roaming.exists());
    }

    #[test]
    fn a_library_in_the_roaming_folder_moves_whole_to_the_local_one() {
        let scratch = Scratch::new("moves");
        let (roaming, local) = (scratch.0.join("Roaming/data"), scratch.0.join("Local/data"));
        std::fs::create_dir_all(roaming.join("appid=1")).unwrap();
        std::fs::write(roaming.join("appid=1/reviews.parquet"), b"held").unwrap();
        assert_eq!(settle_library(&roaming, &local), local);
        assert_eq!(
            std::fs::read(local.join("appid=1/reviews.parquet")).unwrap(),
            b"held"
        );
        assert!(!roaming.exists());
    }

    #[test]
    fn a_library_already_in_the_local_folder_is_left_beside_an_old_one() {
        let scratch = Scratch::new("both");
        let (roaming, local) = (scratch.0.join("Roaming/data"), scratch.0.join("Local/data"));
        std::fs::create_dir_all(&roaming).unwrap();
        std::fs::create_dir_all(&local).unwrap();
        assert_eq!(settle_library(&roaming, &local), local);
        assert!(roaming.exists());
    }

    #[test]
    fn a_library_that_cannot_move_is_used_where_it_is() {
        let scratch = Scratch::new("stuck");
        let roaming = scratch.0.join("Roaming/data");
        std::fs::create_dir_all(&roaming).unwrap();
        std::fs::write(scratch.0.join("Local"), b"").unwrap();
        assert_eq!(
            settle_library(&roaming, &scratch.0.join("Local/data")),
            roaming
        );
        assert!(roaming.exists());
    }

    #[test]
    fn one_folder_for_both_moves_nothing() {
        let scratch = Scratch::new("same");
        let both = scratch.0.join("data");
        std::fs::create_dir_all(&both).unwrap();
        assert_eq!(settle_library(&both, &both), both);
        assert!(both.exists());
    }

    #[test]
    fn settings_from_a_release_with_fewer_of_them_keep_every_choice_and_gain_the_rest() {
        let scratch = Scratch::new("fewer-settings");
        let file = scratch.0.join("settings.json");
        std::fs::write(
            &file,
            r#"{"gpu_share": 0.5, "reader": "small", "language": null, "check_steam": false}"#,
        )
        .unwrap();
        bring_settings(&file);
        let brought: Settings = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        assert_eq!(
            brought,
            Settings {
                gpu_share: 0.5,
                reader: Some("small".to_owned()),
                language: None,
                check_steam: false,
                ..Settings::default()
            }
        );
    }

    #[test]
    fn settings_in_the_current_format_or_not_settings_at_all_are_left_as_they_are() {
        let scratch = Scratch::new("current-settings");
        let file = scratch.0.join("settings.json");
        let current = serde_json::to_vec(&Settings {
            gpu_share: 0.25,
            ..Settings::default()
        })
        .unwrap();
        std::fs::write(&file, &current).unwrap();
        bring_settings(&file);
        assert_eq!(std::fs::read(&file).unwrap(), current);

        std::fs::write(&file, b"not settings").unwrap();
        bring_settings(&file);
        assert_eq!(std::fs::read(&file).unwrap(), b"not settings");
    }
}
