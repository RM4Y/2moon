//! The real screens a session switched off (Simple), written down so a host that
//! died with them off switches them back on when it starts again.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

fn file(dir: &Path) -> PathBuf {
    dir.join("screens-off.json")
}

/// Write down the screens about to be switched off (ids or output names).
pub fn record(dir: &Path, ids: &[String]) -> Result<()> {
    let path = file(dir);
    std::fs::write(&path, serde_json::to_string(ids)?).with_context(|| format!("cannot write {}", path.display()))
}

/// The screens written down; forgotten only by [`clear`], once they are back on.
pub fn read(dir: &Path) -> Vec<String> {
    std::fs::read_to_string(file(dir)).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

/// They are back on: nothing to do at the next start.
pub fn clear(dir: &Path) {
    let _ = std::fs::remove_file(file(dir));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn screens_off_file_roundtrip() {
        let dir = std::env::temp_dir().join(format!("moon-screens-off-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        record(&dir, &["1".to_string(), "2".to_string()]).unwrap();
        // Kept until they are really back on.
        assert_eq!(read(&dir), vec!["1".to_string(), "2".to_string()]);
        assert_eq!(read(&dir), vec!["1".to_string(), "2".to_string()]);
        clear(&dir);
        assert!(read(&dir).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
