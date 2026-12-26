//! What was played last, newest first. It stays on this computer.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::types::StreamKind;

const MAX_RECENTS: usize = 20;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Recent {
    pub kind: StreamKind,
    pub id: String,
}

fn recents_path() -> PathBuf {
    crate::config::config_file_path().with_file_name("native-recents.json")
}

fn load_from(path: &Path) -> Vec<Recent> {
    std::fs::read(path)
        .ok()
        .and_then(|raw| serde_json::from_slice(&raw).ok())
        .unwrap_or_default()
}

pub fn load() -> Vec<Recent> {
    load_from(&recents_path())
}

/// Moves `entry` to the front, without duplicates.
pub fn promote(recents: &mut Vec<Recent>, entry: Recent) {
    recents.retain(|known| *known != entry);
    recents.insert(0, entry);
    recents.truncate(MAX_RECENTS);
}

pub fn save(recents: &[Recent]) {
    if let Ok(json) = serde_json::to_vec(recents) {
        let _ = crate::atomic_file::write_atomic(&recents_path(), &json);
    }
}

pub fn forget() {
    let _ = std::fs::remove_file(recents_path());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn recent(id: &str) -> Recent {
        Recent {
            kind: StreamKind::Cloud,
            id: id.to_string(),
        }
    }

    #[test]
    fn promoting_moves_to_the_front_and_caps_the_list() {
        let mut list = vec![recent("a"), recent("b")];
        promote(&mut list, recent("b"));
        assert_eq!(list, [recent("b"), recent("a")]);
        for index in 0..40 {
            promote(&mut list, recent(&index.to_string()));
        }
        assert_eq!(list.len(), MAX_RECENTS);
        assert_eq!(list[0], recent("39"));
    }

    #[test]
    fn a_broken_file_is_an_empty_history() {
        let path = std::env::temp_dir().join(format!("the-box-recents-{}", std::process::id()));
        assert!(load_from(&path).is_empty());
        std::fs::write(&path, b"nope").unwrap();
        assert!(load_from(&path).is_empty());
        let _ = std::fs::remove_file(&path);
    }
}
