//! Hold an operating-system file lock for the lifetime of an open profile.
use std::{
    fs::{File, OpenOptions, TryLockError},
    path::Path,
};

fn lock(directory: &Path, name: impl AsRef<Path>) -> Result<File, String> {
    std::fs::create_dir_all(directory).map_err(|error| error.to_string())?;
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(directory.join(name))
        .map_err(|error| error.to_string())?;
    file.try_lock().map_err(|error| match error {
        TryLockError::WouldBlock => "Orca is already using this profile. Close the other window or use a different data directory.".into(),
        TryLockError::Error(error) => format!("Could not lock the Orca profile: {error}"),
    })?;
    Ok(file)
}

pub(crate) fn lock_profile(directory: &Path) -> Result<File, String> {
    let absolute = std::path::absolute(directory).map_err(|error| error.to_string())?;
    let resolved = absolute.canonicalize().unwrap_or(absolute);
    let parent = resolved
        .parent()
        .ok_or("Choose a profile directory below the drive root")?;
    let mut name = resolved
        .file_name()
        .ok_or("Invalid profile directory")?
        .to_os_string();
    name.push(".orca.lock");
    lock(parent, Path::new(&name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_lock_is_exclusive_and_released_on_close() {
        let directory =
            std::env::temp_dir().join(format!("orca-profile-lock-{}", std::process::id()));
        let first = lock(&directory, "profile.lock").unwrap();
        assert!(lock(&directory, "profile.lock").is_err());
        drop(first);
        assert!(lock(&directory, "profile.lock").is_ok());
        std::fs::remove_file(directory.join("profile.lock")).unwrap();
        std::fs::remove_dir(directory).unwrap();
    }
}
