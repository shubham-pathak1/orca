//! Manage registered source availability, scan scheduling and library notifications.
use crate::{protocol::Event, watcher::LibraryWatcher};
use orca_services::{types::Snapshot, Backend};
use std::{
    collections::{HashSet, VecDeque},
    sync::mpsc::Sender,
    time::{Duration, Instant},
};

pub(super) struct ScanCoordinator {
    pending_scans: VecDeque<String>,
    active_scan: Option<String>,
    watcher: Option<LibraryWatcher>,
    available_roots: HashSet<String>,
    checked_roots: Instant,
    reconcile: bool,
    pending_source_removals: usize,
    last_revision: u64,
    library_change_pending: bool,
    initial_statistics: bool,
}
impl ScanCoordinator {
    pub(super) fn new(backend: &Backend, events: &Sender<Event>) -> Self {
        let mut watcher = crate::watcher::LibraryWatcher::new()
            .map_err(|error| {
                let _ = events.send(Event::Error(format!(
                    "Folder watching unavailable: {error}"
                )));
            })
            .ok();
        let roots = backend.library_roots().unwrap_or_default();
        if let Some(watcher) = watcher.as_mut() {
            for error in watcher.sync(&roots) {
                let _ = events.send(Event::Error(error));
            }
        }
        let available_roots: std::collections::HashSet<_> = roots
            .into_iter()
            .filter(|root| std::path::Path::new(root).is_dir())
            .collect();
        let pending_scans = available_roots.iter().cloned().collect();

        Self {
            pending_scans,
            active_scan: None,
            watcher,
            available_roots,
            checked_roots: Instant::now(),
            reconcile: true,
            pending_source_removals: 0,
            last_revision: 0,
            library_change_pending: false,
            initial_statistics: true,
        }
    }

    pub(super) fn enqueue(&mut self, folder: String) {
        if !self.pending_scans.contains(&folder) {
            self.pending_scans.push_back(folder);
        }
    }

    fn requeue_interrupted(&mut self) {
        if let Some(root) = self.active_scan.take() {
            self.enqueue(root);
        }
    }

    pub(super) fn source_edited(&mut self, root: String) {
        self.requeue_interrupted();
        self.enqueue(root);
        self.reconcile = true;
    }

    pub(super) fn source_removal_started(&mut self) {
        self.requeue_interrupted();
        self.pending_source_removals += 1;
    }

    pub(super) fn source_changed(&mut self) {
        self.reconcile = true;
        self.pending_source_removals = self.pending_source_removals.saturating_sub(1);
    }

    pub(super) fn request_reconcile(&mut self) {
        self.reconcile = true;
    }

    pub(super) fn library_changed(&mut self) {
        self.library_change_pending = true;
    }

    pub(super) fn poll_sources(&mut self, backend: &Backend) {
        if let Some(watcher) = self.watcher.as_mut() {
            for folder in watcher.due() {
                if !self.pending_scans.contains(&folder) {
                    self.pending_scans.push_back(folder);
                }
            }
        }
        if self.checked_roots.elapsed() >= Duration::from_secs(5) {
            self.checked_roots = Instant::now();
            if let Ok(roots) = backend.library_roots() {
                let present: std::collections::HashSet<_> = roots
                    .iter()
                    .filter(|root| std::path::Path::new(root).is_dir())
                    .cloned()
                    .collect();
                if present != self.available_roots {
                    for root in present.difference(&self.available_roots) {
                        if !self.pending_scans.contains(root)
                            && self.active_scan.as_ref() != Some(root)
                        {
                            self.pending_scans.push_back(root.clone());
                        }
                    }
                    self.available_roots = present;
                    self.reconcile = true;
                }
            }
        }
    }

    pub(super) fn take_reconcile(&mut self, backend: &Backend, events: &Sender<Event>) -> bool {
        if !self.reconcile {
            return false;
        }
        self.reconcile = false;
        let roots = backend.library_roots().unwrap_or_default();
        self.pending_scans.retain(|root| roots.contains(root));
        if let Some(watcher) = self.watcher.as_mut() {
            for error in watcher.sync(&roots) {
                let _ = events.send(Event::Error(error));
            }
        }
        true
    }

    pub(super) fn observe(
        &mut self,
        backend: &mut Backend,
        snapshot: &Snapshot,
        events: &Sender<Event>,
    ) {
        let finished_scan = !snapshot.scanning && self.active_scan.take().is_some();
        if snapshot.revision != self.last_revision {
            self.last_revision = snapshot.revision;
            self.library_change_pending = true;
        }
        if self.library_change_pending && !snapshot.scanning {
            self.library_change_pending = false;
            let _ = events.send(Event::Statistics(backend.statistics().unwrap_or_default()));
            if finished_scan {
                let _ = events.send(Event::LibraryScanned);
            }
            if !self.initial_statistics {
                let _ = events.send(Event::LibraryChanged);
            }
            self.initial_statistics = false;
        }
        if !snapshot.scanning && self.pending_source_removals == 0 {
            if finished_scan {
                self.reconcile = true;
            }
            if let Some(folder) = self.pending_scans.pop_front() {
                if let Err(error) = backend.start_scan(&folder) {
                    let _ = events.send(Event::Error(error));
                } else {
                    self.active_scan = Some(folder);
                    if let Some(watcher) = self.watcher.as_mut() {
                        let roots = backend.library_roots().unwrap_or_default();
                        for error in watcher.sync(&roots) {
                            let _ = events.send(Event::Error(error));
                        }
                    }
                }
            }
        }
    }

    pub(super) fn preview_folder(
        &mut self,
        backend: &mut Backend,
        events: &Sender<Event>,
        root: String,
        current: String,
        adding: bool,
        revision: i32,
    ) -> Result<(), String> {
        let root = std::path::Path::new(&root)
            .canonicalize()
            .map_err(|e| e.to_string())?
            .to_string_lossy()
            .into_owned();
        let current = std::path::Path::new(&current)
            .canonicalize()
            .map_err(|e| e.to_string())?
            .to_string_lossy()
            .into_owned();
        let adding = adding
            && !backend.library_roots()?.iter().any(|existing| {
                std::path::Path::new(existing).canonicalize().ok()
                    == std::path::Path::new(&root).canonicalize().ok()
            });
        let nodes = backend.folder_children(&current, adding.then_some(root.as_str()))?;
        if adding && root == current && nodes.is_empty() {
            let root = backend.add_folder_with_rules(&root, &[])?;
            self.source_edited(root);
        } else {
            let _ = events.send(Event::FolderChildren {
                root,
                current,
                adding,
                open: true,
                revision,
                nodes,
            });
        }
        Ok(())
    }

    pub(super) fn set_folder_rule(
        &mut self,
        backend: &mut Backend,
        events: &Sender<Event>,
        root: String,
        path: String,
        mode: String,
        revision: i32,
    ) -> Result<(), String> {
        backend.set_folder_rule(&path, &mode)?;
        self.source_edited(root.clone());
        let nodes = backend.folder_children(
            &std::path::Path::new(&path)
                .parent()
                .unwrap_or(std::path::Path::new(&root))
                .to_string_lossy(),
            None,
        )?;
        let current = std::path::Path::new(&path)
            .parent()
            .unwrap_or(std::path::Path::new(&root))
            .to_string_lossy()
            .into_owned();
        let _ = events.send(Event::FolderChildren {
            root,
            current,
            adding: false,
            open: false,
            revision,
            nodes,
        });
        Ok(())
    }
}
