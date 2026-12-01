//! Cooperative scanning and its joined worker lifecycle.
use super::{Backend, ScanState};
use crate::folder_rules::FolderPolicy;
use orca_core::{db, library, scanner};
use rusqlite::OptionalExtension;
use std::{
    io::ErrorKind,
    path::{Path, PathBuf},
    sync::atomic::Ordering,
    thread,
    time::{Duration, Instant},
};
impl Backend {
    pub fn start_scan(&mut self, folder: &str) -> Result<(), String> {
        if self.scan.active.load(Ordering::Acquire) {
            return Err("A scan is already running".into());
        }
        let folder = PathBuf::from(folder).canonicalize().map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                "Library folder is unavailable. Reconnect it, or remove it in Settings > Library."
                    .to_string()
            } else {
                e.to_string()
            }
        })?;
        if !folder.is_dir() {
            return Err("Choose a music folder".into());
        }
        if let Some(handle) = self.scan_thread.take() {
            handle.join().map_err(|_| "Scanner thread panicked")?;
        }
        let mut roots = self.library_roots()?;
        let root = folder.to_string_lossy().to_string();
        let root_key = scanner::normalized_path_key(&folder);
        let current = roots.clone();
        roots.retain(|entry| {
            entry == &root || scanner::normalized_path_key(Path::new(entry)) != root_key
        });
        if !roots.contains(&root) {
            roots.push(root);
        }
        if roots != current {
            db::set_setting(
                &self.conn,
                "library_scan_roots",
                &serde_json::to_string(&roots).map_err(|e| e.to_string())?,
            )?;
        }
        self.scan.cancel.store(false, Ordering::Release);
        self.scan.active.store(true, Ordering::Release);
        self.scan.count.store(0, Ordering::Relaxed);
        *self.scan.error.lock().map_err(|e| e.to_string())? = String::new();
        let data_dir = self.data_dir.clone();
        let scan = self.scan.clone();
        self.scan_thread = Some(thread::spawn(move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                scan_folder(&data_dir, &folder, &scan)
            }))
            .unwrap_or_else(|_| Err("Scanner thread panicked".into()));
            if let Err(error) = result {
                if let Ok(mut value) = scan.error.lock() {
                    *value = error;
                }
            }
            scan.revision.fetch_add(1, Ordering::Relaxed);
            scan.active.store(false, Ordering::Release);
        }));
        Ok(())
    }

    pub fn cancel_scan(&self) {
        let _commit = self.scan.reconciliation_commit.lock();
        self.scan.cancel.store(true, Ordering::Release);
    }

    pub fn cancel_and_join_scan(&mut self) {
        self.cancel_scan();
        if let Some(handle) = self.scan_thread.take() {
            let _ = handle.join();
        }
    }
}

fn scan_folder(data_dir: &Path, folder: &Path, state: &ScanState) -> Result<(), String> {
    let conn = db::init_db(data_dir.to_path_buf())?;
    conn.busy_timeout(Duration::from_secs(5))
        .map_err(|e| e.to_string())?;
    let artwork = data_dir.join("artwork");
    let policy = FolderPolicy::load(&conn)?;
    // Amortize durable commits on large libraries while still publishing small
    // or slow scans promptly. Every committed batch remains transactional.
    const BATCH_SIZE: usize = 256;
    let mut batch = Vec::with_capacity(BATCH_SIZE);
    let mut identities = Vec::new();
    let mut last_commit = Instant::now();
    // New rows inserted during this scan have IDs above this boundary. That
    // lets deletion reconciliation retain them without storing every new path.
    let initial_max_id: i64 = conn
        .query_row("SELECT COALESCE(MAX(id),0) FROM songs", [], |row| {
            row.get(0)
        })
        .map_err(|error| error.to_string())?;
    let mut seen_ids = std::collections::HashSet::<i64>::new();
    let mut existing_song = conn
        .prepare_cached(
            "SELECT id,modified_at,file_size,file_identity,scan_missing FROM songs WHERE path=?1",
        )
        .map_err(|error| error.to_string())?;
    for entry in walkdir::WalkDir::new(folder)
        .follow_links(false)
        .into_iter()
        .filter_entry(|entry| {
            !entry.file_type().is_dir()
                || policy.included(entry.path())
                || policy.has_included_descendant(entry.path())
        })
    {
        if state.cancel.load(Ordering::Acquire) {
            break;
        }
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) if error.depth() > 0 && entry_disappeared(&error) => continue,
            Err(error) => return Err(error.to_string()),
        };
        if !entry.file_type().is_file()
            || !policy.included(entry.path())
            || !scanner::is_supported_audio_file(entry.path())
        {
            continue;
        }
        let path = entry.path().to_string_lossy().to_string();
        let metadata = match entry.metadata() {
            Ok(metadata) => metadata,
            Err(error) if entry_disappeared(&error) => continue,
            Err(error) => return Err(error.to_string()),
        };
        let modified = scanner::modification_time(&metadata);
        let existing = existing_song
            .query_row([&path], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, Option<i64>>(1)?,
                    row.get::<_, Option<i64>>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, bool>(4)?,
                ))
            })
            .optional()
            .map_err(|e| e.to_string())?;
        if let Some((id, _, _, _, _)) = &existing {
            seen_ids.insert(*id);
        }
        let identity = scanner::file_identity(entry.path(), &metadata);
        let unchanged =
            existing
                .as_ref()
                .is_some_and(|(_, old_modified, old_size, old_identity, missing)| {
                    !*missing
                        && modified.is_some()
                        && *old_modified == modified
                        && *old_size == Some(metadata.len() as i64)
                        && (old_identity.is_none() || old_identity == &identity)
                });
        if !unchanged {
            match library::scan_music_file(entry.path(), &artwork) {
                Ok(song)
                    if song.modified_at == modified && song.file_size == Some(metadata.len()) =>
                {
                    batch.push((song, identity));
                }
                Ok(_) => {}
                Err(error) => {
                    if let Ok(mut value) = state.error.lock() {
                        *value = format!("Skipped {path}: {error}");
                    }
                }
            }
        } else if existing.is_some_and(|(_, _, _, old_identity, _)| old_identity.is_none()) {
            if let Some(identity) = identity {
                identities.push((path, identity));
            }
        }
        state.count.fetch_add(1, Ordering::Relaxed);
        let pending = batch.len() + identities.len();
        if pending >= BATCH_SIZE
            || (pending > 0 && last_commit.elapsed() >= Duration::from_millis(500))
        {
            let changed = !batch.is_empty();
            seen_ids.extend(db::save_scanned_songs(&conn, &batch, &identities)?);
            batch.clear();
            identities.clear();
            last_commit = Instant::now();
            if changed {
                state.revision.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
    if !batch.is_empty() || !identities.is_empty() {
        seen_ids.extend(db::save_scanned_songs(&conn, &batch, &identities)?);
    }
    if !state.cancel.load(Ordering::Acquire) {
        if !folder.is_dir() {
            return Err("Library folder became unavailable during the scan".into());
        }
        let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
        let missing = {
            let mut statement = tx
                .prepare("SELECT path,id FROM songs WHERE scan_missing=0")
                .map_err(|error| error.to_string())?;
            let rows = statement
                .query_map([], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
                })
                .map_err(|error| error.to_string())?;
            let mut missing = Vec::new();
            for row in rows {
                if state.cancel.load(Ordering::Acquire) {
                    return Ok(());
                }
                let (path, id) = row.map_err(|error| error.to_string())?;
                if id <= initial_max_id
                    && !seen_ids.contains(&id)
                    && Path::new(&path).starts_with(folder)
                    && policy.included(Path::new(&path))
                    && matches!(Path::new(&path).try_exists(), Ok(false))
                {
                    missing.push((id, path));
                }
            }
            missing
        };
        for (id, path) in missing {
            if state.cancel.load(Ordering::Acquire) {
                return Ok(());
            }
            if matches!(Path::new(&path).try_exists(), Ok(false)) {
                db::reconcile_missing_song(&tx, id)?;
            }
        }
        // Serialize the final cancellation check with the commit decision.
        let _commit = state
            .reconciliation_commit
            .lock()
            .map_err(|e| e.to_string())?;
        if !state.cancel.load(Ordering::Acquire) {
            tx.commit().map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

fn entry_disappeared(error: &walkdir::Error) -> bool {
    error
        .io_error()
        .is_some_and(|e| e.kind() == ErrorKind::NotFound)
}
