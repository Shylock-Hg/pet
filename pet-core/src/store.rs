//! Small JSON persistence helpers used by the long-running frontends.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::Pet;

/// Default state file: `$XDG_STATE_HOME/pet/pet.json`, or
/// `~/.local/state/pet/pet.json` when XDG is not set.
pub fn default_state_path() -> PathBuf {
    if let Some(path) = std::env::var_os("PET_STATE_FILE") {
        return PathBuf::from(path);
    }
    let base = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/state")))
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("pet").join("pet.json")
}

pub fn load_pet(path: impl AsRef<Path>) -> io::Result<Option<Pet>> {
    let path = path.as_ref();
    match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// Open a save for a frontend that will write back to the same path.
/// Only a missing or successfully backed-up save may be replaced.
pub fn load_or_recover_pet(path: &Path) -> io::Result<Option<Pet>> {
    match load_pet(path) {
        Err(error) if error.get_ref().is_some_and(|e| e.is::<serde_json::Error>()) => {
            let mut backup = path.as_os_str().to_owned();
            backup.push(format!(".corrupt-{}", uuid::Uuid::new_v4()));
            let backup = PathBuf::from(backup);
            fs::rename(path, &backup)?;
            eprintln!(
                "pet: invalid state ({error}), moved to {}",
                backup.display()
            );
            Ok(None)
        }
        result => result,
    }
}

pub fn save_pet(path: impl AsRef<Path>, pet: &Pet) -> io::Result<()> {
    let path = path.as_ref();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let json = serde_json::to_vec_pretty(pet)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    let temporary = path.with_extension("json.tmp");
    fs::write(&temporary, json)?;
    fs::rename(&temporary, path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrips_and_creates_directories() {
        let dir = std::env::temp_dir().join(format!(
            "pet-store-test-{}-{}",
            std::process::id(),
            crate::unix_millis()
        ));
        let path = dir.join("nested/pet.json");
        let mut pet = Pet::new("Mochi", 0);
        pet.apply(crate::Action::Feed, 1_000);
        save_pet(&path, &pet).unwrap();
        let loaded = load_pet(&path).unwrap().unwrap();
        assert_eq!(loaded.name, "Mochi");
        assert_eq!(loaded.xp, pet.xp);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn recovery_preserves_invalid_data_and_propagates_io_errors() {
        let dir = std::env::temp_dir().join(format!("pet-recovery-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&dir).unwrap();
        assert!(load_or_recover_pet(&dir).is_err());
        let path = dir.join("pet.json");
        assert!(load_or_recover_pet(&path).unwrap().is_none());
        for bytes in ["{", "bad"] {
            fs::write(&path, bytes).unwrap();
            assert!(load_or_recover_pet(&path).unwrap().is_none());
            assert!(!path.exists());
        }
        let mut backups: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .map(|entry| fs::read_to_string(entry.unwrap().path()).unwrap())
            .collect();
        backups.sort();
        assert_eq!(backups, ["bad", "{"]);
        save_pet(&path, &Pet::new("Saved", 0)).unwrap();
        assert_eq!(load_or_recover_pet(&path).unwrap().unwrap().name, "Saved");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn missing_file_is_none() {
        let path = std::env::temp_dir().join(format!(
            "pet-store-missing-{}-{}.json",
            std::process::id(),
            crate::unix_millis()
        ));
        assert!(load_pet(path).unwrap().is_none());
    }
}
