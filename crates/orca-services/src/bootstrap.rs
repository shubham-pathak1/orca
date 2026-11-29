//! Database import and backend initialization; import never overwrites a library.
use super::{Backend, ScanState};
use orca_core::{audio_engine, audio_engine::PlaybackState, db};
use rusqlite::Connection;
use std::{
    cell::RefCell,
    fs,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};
mod artwork_migration;
mod profile_migration;
pub use profile_migration::migrate_profile_directory;
/// Import committed WAL pages without replacing an existing destination.
/// Referenced artwork is copied into the native profile on backend startup.
pub fn import_library(source_db: &Path, destination: &Path) -> Result<(), String> {
    fs::create_dir_all(destination).map_err(|e| e.to_string())?;
    let database = destination.join("orca.db");
    if database.exists() {
        return Ok(());
    }
    backup_library(source_db, &database)
}

pub fn prepare_data_dir(data_dir: &str) -> Result<(), String> {
    let directory = Path::new(data_dir);
    fs::create_dir_all(directory).map_err(|e| e.to_string())?;
    let database = directory.join("orca.db");
    let backup = directory.join("orca.pre-qt-backup.db");
    if !database.exists() || backup.exists() {
        return Ok(());
    }
    backup_library(&database, &backup)
}

fn backup_library(source_db: &Path, destination: &Path) -> Result<(), String> {
    let source = Connection::open_with_flags(source_db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|e| e.to_string())?;
    source
        .busy_timeout(Duration::from_secs(5))
        .map_err(|e| e.to_string())?;
    let temporary = tempfile::Builder::new()
        .prefix("orca-backup-")
        .suffix(".tmp")
        .tempfile_in(destination.parent().ok_or("Missing backup directory")?)
        .map_err(|e| e.to_string())?
        .into_temp_path();
    source
        .backup(rusqlite::DatabaseName::Main, &temporary, None)
        .map_err(|e| e.to_string())?;
    match temporary.persist_noclobber(destination) {
        Ok(()) => Ok(()),
        Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(error.to_string()),
    }
}

pub fn new_backend(data_dir: &str, audio: bool) -> Result<Box<Backend>, String> {
    let data_dir = PathBuf::from(data_dir);
    fs::create_dir_all(data_dir.join("artwork")).map_err(|e| e.to_string())?;
    let conn = db::init_db(data_dir.clone())?;
    conn.busy_timeout(Duration::from_secs(5))
        .map_err(|e| e.to_string())?;
    super::media::recover_metadata(&conn, &data_dir)?;
    artwork_migration::localize(&conn, &data_dir)?;
    let ended = Arc::new(AtomicU64::new(0));
    let transitioned = Arc::new(AtomicU64::new(0));
    let (audio_tx, playback, audio_thread) = if audio {
        let ended = ended.clone();
        let transitioned = transitioned.clone();
        let (tx, state, _, handle) =
            audio_engine::spawn_audio_thread_managed(Some(move |event: &str, _| match event {
                "playback-ended" => {
                    ended.fetch_add(1, Ordering::Relaxed);
                }
                "track-transitioned" => {
                    transitioned.fetch_add(1, Ordering::Relaxed);
                }
                _ => {}
            }));
        (Some(tx), state, Some(handle))
    } else {
        (None, Arc::new(Mutex::new(PlaybackState::default())), None)
    };
    Ok(Box::new(Backend {
        conn,
        data_dir,
        scan: Arc::new(ScanState::default()),
        scan_thread: None,
        audio_tx,
        playback,
        audio_thread,
        ended,
        transitioned,
        session_lyrics: Mutex::new(super::media::lyrics::SessionLyrics::default()),
        group_cache: RefCell::new(std::collections::HashMap::new()),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn concurrent_backups_preserve_the_database_already_published() {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("source.db");
        let destination = directory.path().join("orca.db");
        Connection::open(&source)
            .unwrap()
            .execute_batch(
                "CREATE TABLE library (title TEXT); INSERT INTO library VALUES ('source');",
            )
            .unwrap();
        Connection::open(&destination)
            .unwrap()
            .execute_batch(
                "CREATE TABLE library (title TEXT); INSERT INTO library VALUES ('existing');",
            )
            .unwrap();

        // Both callers have already passed the startup existence check.
        std::thread::scope(|scope| {
            let first = scope.spawn(|| backup_library(&source, &destination));
            let second = scope.spawn(|| backup_library(&source, &destination));
            first.join().unwrap().unwrap();
            second.join().unwrap().unwrap();
        });

        let title: String = Connection::open(&destination)
            .unwrap()
            .query_row("SELECT title FROM library", [], |row| row.get(0))
            .unwrap();
        assert_eq!(title, "existing");
        assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 2);
    }
}
