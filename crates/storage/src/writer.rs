//! Debounced, batched background SQLite writer thread so hot-path UI actions
//! (tab switches, URL navigations, document title updates, download progress,
//! config changes) NEVER block the main UI/render thread on disk I/O.

use crate::VeloDatabase;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use tracing::{debug, warn};
use velo_core::{AppConfig, ExtensionRecord, TabMeta, UpdateCache, WorkspaceSessionMeta};

const DEBOUNCE_WINDOW: Duration = Duration::from_millis(350);

/// Asynchronous write commands coalesced and flushed off the UI thread.
pub enum DbWriteOp {
    RecordVisit {
        url: String,
        title: String,
    },
    UpdateHistoryTitle {
        url: String,
        title: String,
    },
    SaveSession {
        tabs: Vec<TabMeta>,
        active_index: usize,
    },
    SaveConfig(Box<AppConfig>),
    SaveAdblockAllowlist(Vec<String>),
    SaveUpdateCache(UpdateCache),
    SaveWorkspaceMeta(WorkspaceSessionMeta),
    SaveExtensions(Vec<ExtensionRecord>),
    UpsertDownload {
        url: String,
        filename: String,
        file_path: PathBuf,
        total_bytes: u64,
        status: String,
    },
    FlushAndShutdown,
}

/// Non-blocking handle to the background SQLite writer thread.
pub struct AsyncDbWriter {
    tx: Option<Sender<DbWriteOp>>,
    handle: Option<JoinHandle<()>>,
}

impl AsyncDbWriter {
    /// Spawns the dedicated background SQLite WAL writer opening `db_path`.
    #[must_use]
    pub fn spawn(db_path: PathBuf) -> Self {
        let (tx, rx) = mpsc::channel::<DbWriteOp>();
        let handle = std::thread::Builder::new()
            .name(String::from("velo-db-writer"))
            .spawn(move || writer_loop(&db_path, &rx))
            .ok();

        Self {
            tx: Some(tx),
            handle,
        }
    }

    /// Enqueues a write operation without blocking the UI thread.
    pub fn send(&self, op: DbWriteOp) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(op);
        }
    }

    /// Flushes all pending debounced writes synchronously and shuts down the worker cleanly.
    pub fn flush_and_stop(&mut self) {
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(DbWriteOp::FlushAndShutdown);
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for AsyncDbWriter {
    fn drop(&mut self) {
        self.flush_and_stop();
    }
}

#[derive(Default)]
struct PendingBatch {
    visits: Vec<(String, String)>,
    titles: Vec<(String, String)>,
    session: Option<(Vec<TabMeta>, usize)>,
    config: Option<Box<AppConfig>>,
    allowlist: Option<Vec<String>>,
    update_cache: Option<UpdateCache>,
    workspace_meta: Option<WorkspaceSessionMeta>,
    extensions: Option<Vec<ExtensionRecord>>,
    downloads: Vec<(String, String, PathBuf, u64, String)>,
}

impl PendingBatch {
    fn is_empty(&self) -> bool {
        self.visits.is_empty()
            && self.titles.is_empty()
            && self.session.is_none()
            && self.config.is_none()
            && self.allowlist.is_none()
            && self.update_cache.is_none()
            && self.workspace_meta.is_none()
            && self.extensions.is_none()
            && self.downloads.is_empty()
    }

    fn push(&mut self, op: DbWriteOp) -> bool {
        match op {
            DbWriteOp::RecordVisit { url, title } => self.visits.push((url, title)),
            DbWriteOp::UpdateHistoryTitle { url, title } => self.titles.push((url, title)),
            DbWriteOp::SaveSession { tabs, active_index } => {
                // Coalesce rapid tab changes: keep only the latest snapshot!
                self.session = Some((tabs, active_index));
            }
            DbWriteOp::SaveConfig(cfg) => {
                self.config = Some(cfg);
            }
            DbWriteOp::SaveAdblockAllowlist(hosts) => {
                self.allowlist = Some(hosts);
            }
            DbWriteOp::SaveUpdateCache(cache) => {
                self.update_cache = Some(cache);
            }
            DbWriteOp::SaveWorkspaceMeta(meta) => {
                self.workspace_meta = Some(meta);
            }
            DbWriteOp::SaveExtensions(exts) => {
                self.extensions = Some(exts);
            }
            DbWriteOp::UpsertDownload {
                url,
                filename,
                file_path,
                total_bytes,
                status,
            } => {
                if let Some(existing) = self.downloads.iter_mut().find(|d| d.2 == file_path) {
                    existing.0 = url;
                    existing.1 = filename;
                    existing.3 = existing.3.max(total_bytes);
                    existing.4 = status;
                } else {
                    self.downloads
                        .push((url, filename, file_path, total_bytes, status));
                }
            }
            DbWriteOp::FlushAndShutdown => return true,
        }
        false
    }

    fn flush_into(&mut self, db: &mut VeloDatabase) {
        if self.is_empty() {
            return;
        }
        for (url, title) in self.visits.drain(..) {
            if let Err(err) = db.record_visit(&url, &title) {
                warn!(?err, "Async DB record_visit failed");
            }
        }
        for (url, title) in self.titles.drain(..) {
            if let Err(err) = db.update_history_title(&url, &title) {
                warn!(?err, "Async DB update_history_title failed");
            }
        }
        if let Some((tabs, active_index)) = self.session.take()
            && let Err(err) = db.save_session(&tabs, active_index)
        {
            warn!(?err, "Async DB save_session failed");
        }
        if let Some(cfg) = self.config.take()
            && let Err(err) = db.save_config(&cfg)
        {
            warn!(?err, "Async DB save_config failed");
        }
        if let Some(hosts) = self.allowlist.take()
            && let Err(err) = db.save_adblock_allowlist(&hosts)
        {
            warn!(?err, "Async DB save_adblock_allowlist failed");
        }
        if let Some(cache) = self.update_cache.take()
            && let Err(err) = db.save_update_cache(&cache)
        {
            warn!(?err, "Async DB save_update_cache failed");
        }
        if let Some(meta) = self.workspace_meta.take()
            && let Err(err) = db.save_workspace_meta(&meta)
        {
            warn!(?err, "Async DB save_workspace_meta failed");
        }
        if let Some(exts) = self.extensions.take()
            && let Err(err) = db.save_extensions(&exts)
        {
            warn!(?err, "Async DB save_extensions failed");
        }
        for (url, filename, file_path, total_bytes, status) in self.downloads.drain(..) {
            if let Err(err) =
                db.upsert_download_record(&url, &filename, &file_path, total_bytes, &status)
            {
                warn!(?err, "Async DB upsert_download_record failed");
            }
        }
    }
}

fn writer_loop(db_path: &Path, rx: &Receiver<DbWriteOp>) {
    velo_win_platform::system::set_current_thread_below_normal();
    let mut db = match VeloDatabase::open(db_path) {
        Ok(db) => db,
        Err(err) => {
            warn!(?err, "Background AsyncDbWriter could not open SQLite DB");
            return;
        }
    };

    let mut batch = PendingBatch::default();

    loop {
        let Ok(first) = rx.recv() else {
            batch.flush_into(&mut db);
            return;
        };

        if batch.push(first) {
            batch.flush_into(&mut db);
            debug!("AsyncDbWriter flushed and stopped cleanly");
            return;
        }

        // Coalesce rapid bursts over a short 350ms window before committing to SQLite WAL.
        let deadline = Instant::now() + DEBOUNCE_WINDOW;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            match rx.recv_timeout(remaining) {
                Ok(op) => {
                    if batch.push(op) {
                        batch.flush_into(&mut db);
                        debug!("AsyncDbWriter flushed and stopped cleanly");
                        return;
                    }
                }
                Err(RecvTimeoutError::Timeout) => break,
                Err(RecvTimeoutError::Disconnected) => {
                    batch.flush_into(&mut db);
                    return;
                }
            }
        }

        batch.flush_into(&mut db);
    }
}
