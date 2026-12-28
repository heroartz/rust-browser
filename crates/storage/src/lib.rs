//! Local Windows storage (`%LOCALAPPDATA%\Velo\` in Release, `%LOCALAPPDATA%\Velo-Dev\`
//! in Debug, or `<exe_dir>\VeloData\` in explicit Portable mode) backed by bundled
//! SQLite in WAL mode (`velo.db`) + debounced background writer (`AsyncDbWriter`).

pub mod chrome_import;
pub mod writer;

pub use writer::{AsyncDbWriter, DbWriteOp};

use chrome_import::{RawAccountImport, RawBookmarkImport, RawEmailImport, RawHistoryImport};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use thiserror::Error;
use tracing::{info, warn};
use velo_core::{
    AppConfig, Bookmark, DownloadRecord, ExtensionRecord, HistoryEntry, ImportedEmail, PageTarget,
    SavedAccount, SearchEngine, TabGroupId, TabLifecycle, TabMeta, UpdateCache, WorkspaceId,
    WorkspaceSessionMeta, resolve_input,
};

const APP_DIR_RELEASE: &str = "Velo";
const APP_DIR_DEBUG: &str = "Velo-Dev";
const PORTABLE_FLAG_NAME: &str = "portable.flag";
const PORTABLE_DATA_DIR: &str = "VeloData";
/// Cookies of the velo-web engine, next to `velo.db` in the profile directory.
pub const COOKIES_FILE: &str = "cookies.db";
const KEY_APP_CONFIG: &str = "app_config_json";
const KEY_ADBLOCK_ALLOWLIST: &str = "adblock_allowlist_json";
const KEY_UPDATE_CACHE: &str = "update_cache_json";
const KEY_WORKSPACE_META: &str = "workspace_meta_json";
const KEY_EXTENSIONS: &str = "extensions_json";

#[derive(Debug, Error)]
pub enum StorageError {
    #[error("failed to create storage directory `{path}`: {source}")]
    CreateDir {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("I/O error on `{path}`: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("SQLite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("JSON serialization error: {0}")]
    Json(#[from] serde_json::Error),
}

pub type StorageResult<T> = Result<T, StorageError>;

/// Pure profile root resolver guaranteeing strict Debug vs. Release isolation and
/// opt-in Portable mode (`--portable` flag or `portable.flag` beside `velo.exe`).
#[must_use]
pub fn resolve_storage_root(
    local_app_data: &Path,
    exe_dir: Option<&Path>,
    is_debug_build: bool,
    force_portable: bool,
) -> PathBuf {
    let has_portable_flag = exe_dir.is_some_and(|dir| dir.join(PORTABLE_FLAG_NAME).exists());
    if (force_portable || has_portable_flag)
        && let Some(dir) = exe_dir
    {
        return dir.join(PORTABLE_DATA_DIR);
    }

    let folder_name = if is_debug_build {
        APP_DIR_DEBUG
    } else {
        APP_DIR_RELEASE
    };
    local_app_data.join(folder_name)
}

/// Resolved Windows user profile directory layout (isolated between Debug and Release).
#[derive(Debug, Clone)]
pub struct StoragePaths {
    pub root: PathBuf,
    pub webview2_data: PathBuf,
    pub database_file: PathBuf,
    pub custom_filters_file: PathBuf,
    pub adblock_cache_file: PathBuf,
    pub extensions_dir: PathBuf,
    pub logs_dir: PathBuf,
    /// True when this profile had no existing `velo.db` prior to launch (guaranteed clean first run).
    pub is_first_run: bool,
    /// True when running in explicit `--portable` / `portable.flag` mode.
    pub is_portable: bool,
}

impl StoragePaths {
    /// Resolves and ensures the profile directory exists using standard Debug/Release isolation.
    pub fn initialize() -> StorageResult<Self> {
        Self::initialize_with_options(false, false)
    }

    /// Resolves and initializes the profile directory, honoring `--portable` and `--reset-profile`.
    pub fn initialize_with_options(
        force_portable: bool,
        reset_profile: bool,
    ) -> StorageResult<Self> {
        let base = env::var_os("LOCALAPPDATA").map_or_else(env::temp_dir, PathBuf::from);

        let exe_dir = env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(Path::to_path_buf));

        let is_debug = cfg!(debug_assertions);
        let root = resolve_storage_root(&base, exe_dir.as_deref(), is_debug, force_portable);
        let is_portable = exe_dir
            .as_deref()
            .is_some_and(|dir| root == dir.join(PORTABLE_DATA_DIR));

        Self::initialize_at_root(root, reset_profile, is_portable)
    }

    /// Initializes an isolated profile directly at `custom_root` (used by `--user-data-dir=<path>`).
    pub fn initialize_custom(custom_root: PathBuf, reset_profile: bool) -> StorageResult<Self> {
        Self::initialize_at_root(custom_root, reset_profile, true)
    }

    fn initialize_at_root(
        root: PathBuf,
        reset_profile: bool,
        is_portable: bool,
    ) -> StorageResult<Self> {
        let webview2_data = root.join("WebView2");
        let database_file = root.join("velo.db");
        let custom_filters_file = root.join("filters.txt");
        let adblock_cache_file = root.join("adblock-cache.dat");
        let extensions_dir = root.join("extensions");
        let logs_dir = root.join("logs");

        if reset_profile && root.exists() {
            Self::wipe_profile_files(&root, &database_file, &adblock_cache_file, &webview2_data);
        }

        let is_first_run = !database_file.exists();

        for dir in [&root, &webview2_data, &extensions_dir, &logs_dir] {
            fs::create_dir_all(dir).map_err(|source| StorageError::CreateDir {
                path: dir.clone(),
                source,
            })?;
        }

        Ok(Self {
            root,
            webview2_data,
            database_file,
            custom_filters_file,
            adblock_cache_file,
            extensions_dir,
            logs_dir,
            is_first_run,
            is_portable,
        })
    }

    /// Locates an existing `velo.db` path without creating directories or modifying disk
    /// (used at startup for backend selection and by Private windows to inherit UI preferences read-only).
    #[must_use]
    pub fn existing_database_file(force_portable: bool) -> Option<PathBuf> {
        let base = env::var_os("LOCALAPPDATA").map_or_else(env::temp_dir, PathBuf::from);
        let exe_dir = env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(Path::to_path_buf));
        let root = resolve_storage_root(
            &base,
            exe_dir.as_deref(),
            cfg!(debug_assertions),
            force_portable,
        );
        let db = root.join("velo.db");
        db.is_file().then_some(db)
    }

    /// Deletes local database, WAL sidecars, adblock cache, and WebView2 profile files cleanly.
    pub fn reset_profile_on_disk(&self) {
        Self::wipe_profile_files(
            &self.root,
            &self.database_file,
            &self.adblock_cache_file,
            &self.webview2_data,
        );
        let _ = fs::create_dir_all(&self.webview2_data);
        let _ = fs::create_dir_all(&self.logs_dir);
    }

    fn wipe_profile_files(root: &Path, db_file: &Path, adblock_cache: &Path, webview2_dir: &Path) {
        let _ = fs::remove_file(db_file);
        let _ = fs::remove_file(root.join("velo.db-wal"));
        let _ = fs::remove_file(root.join("velo.db-shm"));
        for name in [
            COOKIES_FILE,
            "cookies.db-wal",
            "cookies.db-shm",
            "engine.txt",
        ] {
            let _ = fs::remove_file(root.join(name));
        }
        let _ = fs::remove_file(adblock_cache);
        if webview2_dir.exists() {
            let _ = fs::remove_dir_all(webview2_dir);
        }
        info!(root = %root.display(), "Reset Velo profile data cleanly");
    }
}

/// Embedded SQLite WAL database managing history, bookmarks, sessions, and settings.
pub struct VeloDatabase {
    conn: Connection,
}

impl VeloDatabase {
    /// Opens or creates `velo.db` with WAL mode and initializes schema tables.
    pub fn open(path: &Path) -> StorageResult<Self> {
        let conn = Connection::open(path)?;
        let db = Self { conn };
        db.configure_and_migrate()?;
        info!(path = %path.display(), "Opened Velo SQLite WAL database");
        Ok(db)
    }

    /// Opens an existing `velo.db` strictly read-only (never creates files or mutates state).
    pub fn open_read_only(path: &Path) -> StorageResult<Self> {
        let conn = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        let _ = conn.execute_batch("PRAGMA busy_timeout = 1000;");
        Ok(Self { conn })
    }

    /// Opens an in-memory SQLite database (for unit tests).
    pub fn open_in_memory() -> StorageResult<Self> {
        let conn = Connection::open_in_memory()?;
        let db = Self { conn };
        db.configure_and_migrate()?;
        Ok(db)
    }

    fn configure_and_migrate(&self) -> StorageResult<()> {
        self.conn.execute_batch(
            "
            PRAGMA busy_timeout = 5000;
            PRAGMA journal_mode = WAL;
            PRAGMA synchronous = NORMAL;
            PRAGMA foreign_keys = ON;
            PRAGMA temp_store = MEMORY;
            PRAGMA cache_size = -1024;
            PRAGMA mmap_size = 0;

            CREATE TABLE IF NOT EXISTS history (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                url TEXT UNIQUE NOT NULL,
                title TEXT NOT NULL,
                visit_count INTEGER NOT NULL DEFAULT 1,
                last_visited_unix INTEGER NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_history_last_visited
                ON history(last_visited_unix DESC);

            CREATE TABLE IF NOT EXISTS bookmarks (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                url TEXT UNIQUE NOT NULL,
                title TEXT NOT NULL,
                folder TEXT NOT NULL DEFAULT '',
                created_at_unix INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS session_tabs (
                position INTEGER PRIMARY KEY,
                url TEXT NOT NULL,
                title TEXT NOT NULL,
                pinned INTEGER NOT NULL DEFAULT 0,
                is_active INTEGER NOT NULL DEFAULT 0,
                essential INTEGER NOT NULL DEFAULT 0,
                workspace_id INTEGER NOT NULL DEFAULT 1,
                group_id INTEGER
            );

            CREATE TABLE IF NOT EXISTS settings (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS imported_emails (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                email TEXT UNIQUE NOT NULL,
                label TEXT NOT NULL DEFAULT '',
                source TEXT NOT NULL DEFAULT '',
                created_at_unix INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS saved_accounts (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                origin_url TEXT NOT NULL,
                username TEXT NOT NULL,
                encrypted_password BLOB,
                note TEXT NOT NULL DEFAULT '',
                source TEXT NOT NULL DEFAULT '',
                created_at_unix INTEGER NOT NULL,
                UNIQUE(origin_url, username)
            );

            CREATE INDEX IF NOT EXISTS idx_saved_accounts_url
                ON saved_accounts(origin_url);

            CREATE TABLE IF NOT EXISTS downloads (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                url TEXT NOT NULL DEFAULT '',
                filename TEXT NOT NULL,
                file_path TEXT UNIQUE NOT NULL,
                total_bytes INTEGER NOT NULL DEFAULT 0,
                status TEXT NOT NULL DEFAULT 'completed',
                created_at_unix INTEGER NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_downloads_created
                ON downloads(created_at_unix DESC);
            ",
        )?;

        // Idempotent schema upgrades for existing v0.1 / v1.0 databases.
        let _ = self.conn.execute(
            "ALTER TABLE bookmarks ADD COLUMN folder TEXT NOT NULL DEFAULT ''",
            [],
        );
        let _ = self.conn.execute(
            "ALTER TABLE session_tabs ADD COLUMN essential INTEGER NOT NULL DEFAULT 0",
            [],
        );
        let _ = self.conn.execute(
            "ALTER TABLE session_tabs ADD COLUMN workspace_id INTEGER NOT NULL DEFAULT 1",
            [],
        );
        let _ = self
            .conn
            .execute("ALTER TABLE session_tabs ADD COLUMN group_id INTEGER", []);
        Ok(())
    }

    // -------------------------------------------------------------------------
    // Browsing History
    // -------------------------------------------------------------------------

    /// Records or updates a visited web URL, incrementing its `visit_count`.
    pub fn record_visit(&self, url: &str, title: &str) -> StorageResult<()> {
        if url.is_empty() || url.starts_with("velo://") || url == "about:blank" {
            return Ok(());
        }
        let now = unix_now();
        let effective_title = if title.trim().is_empty() { url } else { title };
        self.conn.execute(
            "INSERT INTO history (url, title, visit_count, last_visited_unix)
             VALUES (?1, ?2, 1, ?3)
             ON CONFLICT(url) DO UPDATE SET
                title = CASE WHEN excluded.title != excluded.url THEN excluded.title ELSE history.title END,
                visit_count = history.visit_count + 1,
                last_visited_unix = excluded.last_visited_unix",
            params![url, effective_title, now],
        )?;
        Ok(())
    }

    /// Updates the stored title for an already-visited URL when `DocumentTitleChanged` arrives.
    pub fn update_history_title(&self, url: &str, title: &str) -> StorageResult<()> {
        if url.is_empty() || title.trim().is_empty() || url.starts_with("velo://") {
            return Ok(());
        }
        self.conn.execute(
            "UPDATE history SET title = ?1 WHERE url = ?2",
            params![title, url],
        )?;
        Ok(())
    }

    /// Fuzzy/substring search across browsing history, ranked by visit count & recency.
    pub fn search_history(&self, query: &str, limit: usize) -> StorageResult<Vec<HistoryEntry>> {
        let trimmed = query.trim();
        let limit_i64 = limit as i64;

        let mut entries = Vec::new();
        if trimmed.is_empty() {
            let mut stmt = self.conn.prepare(
                "SELECT id, url, title, visit_count, last_visited_unix
                 FROM history
                 ORDER BY last_visited_unix DESC
                 LIMIT ?1",
            )?;
            let rows = stmt.query_map(params![limit_i64], map_history_row)?;
            for row in rows {
                entries.push(row?);
            }
        } else {
            let pattern = format!("%{}%", trimmed.to_ascii_lowercase());
            let mut stmt = self.conn.prepare(
                "SELECT id, url, title, visit_count, last_visited_unix
                 FROM history
                 WHERE lower(url) LIKE ?1 OR lower(title) LIKE ?1
                 ORDER BY visit_count DESC, last_visited_unix DESC
                 LIMIT ?2",
            )?;
            let rows = stmt.query_map(params![pattern, limit_i64], map_history_row)?;
            for row in rows {
                entries.push(row?);
            }
        }
        Ok(entries)
    }

    /// Returns the most frequently visited URLs (for `velo://newtab` quick links).
    pub fn top_sites(&self, limit: usize) -> StorageResult<Vec<HistoryEntry>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, url, title, visit_count, last_visited_unix
             FROM history
             ORDER BY visit_count DESC, last_visited_unix DESC
             LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit as i64], map_history_row)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Clears all browsing history entries.
    pub fn clear_history(&self) -> StorageResult<()> {
        self.conn.execute("DELETE FROM history", [])?;
        Ok(())
    }

    /// Removes a single browsing history entry by its SQLite `id`.
    pub fn delete_history_entry(&self, id: i64) -> StorageResult<()> {
        self.conn
            .execute("DELETE FROM history WHERE id = ?1", params![id])?;
        Ok(())
    }

    /// Lists browsing history filtered by optional query & optional recency cutoff (`since_unix`)
    /// or ordered by most visited (`sort_by_visits`).
    pub fn query_history_filtered(
        &self,
        query: &str,
        since_unix: Option<i64>,
        sort_by_visits: bool,
        limit: usize,
    ) -> StorageResult<Vec<HistoryEntry>> {
        let trimmed = query.trim();
        let order = if sort_by_visits {
            "visit_count DESC, last_visited_unix DESC"
        } else {
            "last_visited_unix DESC"
        };
        let min_ts = since_unix.unwrap_or(0);
        let limit_i64 = limit as i64;
        let mut out = Vec::new();

        if trimmed.is_empty() {
            let sql = format!(
                "SELECT id, url, title, visit_count, last_visited_unix
                 FROM history
                 WHERE last_visited_unix >= ?1
                 ORDER BY {order}
                 LIMIT ?2"
            );
            let mut stmt = self.conn.prepare(&sql)?;
            for row in stmt.query_map(params![min_ts, limit_i64], map_history_row)? {
                out.push(row?);
            }
        } else {
            let pattern = format!("%{}%", trimmed.to_ascii_lowercase());
            let sql = format!(
                "SELECT id, url, title, visit_count, last_visited_unix
                 FROM history
                 WHERE last_visited_unix >= ?1
                   AND (lower(url) LIKE ?2 OR lower(title) LIKE ?2)
                 ORDER BY {order}
                 LIMIT ?3"
            );
            let mut stmt = self.conn.prepare(&sql)?;
            for row in stmt.query_map(params![min_ts, pattern, limit_i64], map_history_row)? {
                out.push(row?);
            }
        }
        Ok(out)
    }

    // -------------------------------------------------------------------------
    // Persistent Downloads History (`velo://downloads`)
    // -------------------------------------------------------------------------

    /// Inserts or updates a download record in SQLite so downloads persist across restarts.
    pub fn upsert_download_record(
        &self,
        url: &str,
        filename: &str,
        file_path: &Path,
        total_bytes: u64,
        status: &str,
    ) -> StorageResult<()> {
        let path_str = file_path.to_string_lossy();
        if path_str.is_empty() {
            return Ok(());
        }
        let now = unix_now();
        self.conn.execute(
            "INSERT INTO downloads (url, filename, file_path, total_bytes, status, created_at_unix)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(file_path) DO UPDATE SET
                url = CASE WHEN excluded.url != '' THEN excluded.url ELSE downloads.url END,
                filename = excluded.filename,
                total_bytes = MAX(downloads.total_bytes, excluded.total_bytes),
                status = excluded.status,
                created_at_unix = excluded.created_at_unix",
            params![
                url,
                filename,
                path_str.as_ref(),
                total_bytes as i64,
                status,
                now
            ],
        )?;
        Ok(())
    }

    /// Searches persisted downloads ordered newest-first.
    pub fn search_downloads(
        &self,
        query: &str,
        limit: usize,
    ) -> StorageResult<Vec<DownloadRecord>> {
        let trimmed = query.trim();
        let mut out = Vec::new();
        if trimmed.is_empty() {
            let mut stmt = self.conn.prepare(
                "SELECT id, url, filename, file_path, total_bytes, status, created_at_unix
                 FROM downloads
                 ORDER BY created_at_unix DESC
                 LIMIT ?1",
            )?;
            for row in stmt.query_map(params![limit as i64], map_download_row)? {
                out.push(row?);
            }
        } else {
            let pattern = format!("%{}%", trimmed.to_ascii_lowercase());
            let mut stmt = self.conn.prepare(
                "SELECT id, url, filename, file_path, total_bytes, status, created_at_unix
                 FROM downloads
                 WHERE lower(filename) LIKE ?1 OR lower(url) LIKE ?1
                 ORDER BY created_at_unix DESC
                 LIMIT ?2",
            )?;
            for row in stmt.query_map(params![pattern, limit as i64], map_download_row)? {
                out.push(row?);
            }
        }
        Ok(out)
    }

    /// Removes a single download record from history (does not delete the file on disk).
    pub fn delete_download_record(&self, id: i64) -> StorageResult<()> {
        self.conn
            .execute("DELETE FROM downloads WHERE id = ?1", params![id])?;
        Ok(())
    }

    /// Clears all download history records (does not delete files on disk).
    pub fn clear_downloads(&self) -> StorageResult<()> {
        self.conn.execute("DELETE FROM downloads", [])?;
        Ok(())
    }

    // -------------------------------------------------------------------------
    // Bookmarks
    // -------------------------------------------------------------------------

    /// Inserts or updates a bookmark for `url` in the root Bookmarks Bar (`""`).
    pub fn add_bookmark(&self, url: &str, title: &str) -> StorageResult<()> {
        self.add_bookmark_in_folder(url, title, "")
    }

    /// Inserts or updates a bookmark inside `folder` (`""` = Bookmarks Bar root).
    pub fn add_bookmark_in_folder(
        &self,
        url: &str,
        title: &str,
        folder: &str,
    ) -> StorageResult<()> {
        if url.is_empty() || url.starts_with("velo://") {
            return Ok(());
        }
        let now = unix_now();
        let effective_title = if title.trim().is_empty() { url } else { title };
        self.conn.execute(
            "INSERT INTO bookmarks (url, title, folder, created_at_unix)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(url) DO UPDATE SET
                title = excluded.title,
                folder = CASE WHEN excluded.folder != '' THEN excluded.folder ELSE bookmarks.folder END",
            params![url, effective_title, folder.trim(), now],
        )?;
        Ok(())
    }

    /// Updates a bookmark's folder assignment.
    pub fn set_bookmark_folder(&self, url: &str, folder: &str) -> StorageResult<()> {
        self.conn.execute(
            "UPDATE bookmarks SET folder = ?1 WHERE url = ?2",
            params![folder.trim(), url],
        )?;
        Ok(())
    }

    /// Lists distinct non-empty bookmark folder names sorted alphabetically.
    pub fn list_bookmark_folders(&self) -> StorageResult<Vec<String>> {
        let mut stmt = self.conn.prepare(
            "SELECT DISTINCT folder FROM bookmarks WHERE folder != '' ORDER BY folder ASC",
        )?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    /// Removes a bookmark by exact URL.
    pub fn remove_bookmark(&self, url: &str) -> StorageResult<()> {
        self.conn
            .execute("DELETE FROM bookmarks WHERE url = ?1", params![url])?;
        Ok(())
    }

    /// Returns whether `url` is currently bookmarked.
    pub fn is_bookmarked(&self, url: &str) -> StorageResult<bool> {
        let exists: Option<i64> = self
            .conn
            .query_row(
                "SELECT 1 FROM bookmarks WHERE url = ?1 LIMIT 1",
                params![url],
                |row| row.get(0),
            )
            .optional()?;
        Ok(exists.is_some())
    }

    /// Lists all bookmarks ordered newest-first.
    pub fn list_bookmarks(&self) -> StorageResult<Vec<Bookmark>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, url, title, folder, created_at_unix
             FROM bookmarks
             ORDER BY created_at_unix DESC",
        )?;
        let rows = stmt.query_map([], map_bookmark_row)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Searches bookmarks for `Ctrl+K` omnibox suggestions.
    pub fn search_bookmarks(&self, query: &str, limit: usize) -> StorageResult<Vec<Bookmark>> {
        let trimmed = query.trim();
        let mut out = Vec::new();
        if trimmed.is_empty() {
            let mut stmt = self.conn.prepare(
                "SELECT id, url, title, folder, created_at_unix
                 FROM bookmarks
                 ORDER BY created_at_unix DESC
                 LIMIT ?1",
            )?;
            for row in stmt.query_map(params![limit as i64], map_bookmark_row)? {
                out.push(row?);
            }
        } else {
            let pattern = format!("%{}%", trimmed.to_ascii_lowercase());
            let mut stmt = self.conn.prepare(
                "SELECT id, url, title, folder, created_at_unix
                 FROM bookmarks
                 WHERE lower(url) LIKE ?1 OR lower(title) LIKE ?1 OR lower(folder) LIKE ?1
                 ORDER BY created_at_unix DESC
                 LIMIT ?2",
            )?;
            for row in stmt.query_map(params![pattern, limit as i64], map_bookmark_row)? {
                out.push(row?);
            }
        }
        Ok(out)
    }

    // -------------------------------------------------------------------------
    // Crash / Restart Session Persistence (Lazy Restoration)
    // -------------------------------------------------------------------------

    /// Atomically persists the open tab list, Essentials, Workspaces, Groups, and active tab index.
    pub fn save_session(&mut self, tabs: &[TabMeta], active_index: usize) -> StorageResult<()> {
        let tx = self.conn.transaction()?;
        tx.execute("DELETE FROM session_tabs", [])?;
        for (pos, tab) in tabs.iter().enumerate() {
            tx.execute(
                "INSERT INTO session_tabs (position, url, title, pinned, is_active, essential, workspace_id, group_id)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    pos as i64,
                    tab.display_url(),
                    tab.title,
                    i64::from(tab.pinned),
                    i64::from(pos == active_index),
                    i64::from(tab.essential),
                    i64::from(tab.workspace_id.0),
                    tab.group_id.map(|g| i64::from(g.0)),
                ],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Loads the previous session. All restored tabs (including Essentials/Pinned) start in
    /// `TabLifecycle::Discarded` so startup initializes ONLY the active tab lazily (0 extra RAM).
    pub fn load_session(
        &self,
        search_engine: &SearchEngine,
    ) -> StorageResult<Option<(Vec<TabMeta>, usize)>> {
        let mut stmt = self.conn.prepare(
            "SELECT url, title, pinned, is_active, essential, workspace_id, group_id
             FROM session_tabs
             ORDER BY position ASC",
        )?;

        let mut tabs = Vec::new();
        let mut active_idx = 0_usize;

        let rows = stmt.query_map([], |row| {
            let url: String = row.get(0)?;
            let title: String = row.get(1)?;
            let pinned: i64 = row.get(2)?;
            let is_active: i64 = row.get(3)?;
            let essential: i64 = row.get::<_, Option<i64>>(4)?.unwrap_or(0);
            let workspace_id: i64 = row.get::<_, Option<i64>>(5)?.unwrap_or(1);
            let group_id: Option<i64> = row.get(6)?;
            Ok((
                url,
                title,
                pinned != 0,
                is_active != 0,
                essential != 0,
                workspace_id.max(1) as u32,
                group_id.map(|g| TabGroupId(g.max(1) as u32)),
            ))
        })?;

        for row in rows {
            let Ok((url, title, pinned, is_active, essential, ws_id, group_id)) = row else {
                warn!("Skipping corrupt session_tabs row during recovery");
                continue;
            };
            let trimmed_url = url.trim();
            if trimmed_url.is_empty() {
                continue;
            }
            let target =
                if trimmed_url.starts_with("http://") || trimmed_url.starts_with("https://") {
                    PageTarget::Web(trimmed_url.to_owned())
                } else {
                    resolve_input(trimmed_url, search_engine)
                };
            let mut tab = TabMeta::from_target(target);
            if !title.trim().is_empty() {
                tab.title = title;
            }
            tab.pinned = pinned;
            tab.essential = essential;
            tab.workspace_id = WorkspaceId(ws_id);
            tab.group_id = group_id;
            tab.memory_state = TabLifecycle::Discarded;
            if is_active {
                active_idx = tabs.len();
            }
            tabs.push(tab);
        }

        if tabs.is_empty() {
            Ok(None)
        } else {
            let clamped = active_idx.min(tabs.len() - 1);
            Ok(Some((tabs, clamped)))
        }
    }

    /// Clears saved session tabs from SQLite.
    pub fn clear_session(&self) -> StorageResult<()> {
        self.conn.execute("DELETE FROM session_tabs", [])?;
        Ok(())
    }

    /// Clears browsing history, saved session tabs, and download records atomically.
    pub fn clear_browsing_data(&mut self) -> StorageResult<()> {
        let tx = self.conn.transaction()?;
        tx.execute("DELETE FROM history", [])?;
        tx.execute("DELETE FROM session_tabs", [])?;
        tx.execute("DELETE FROM downloads", [])?;
        tx.commit()?;
        Ok(())
    }

    /// Resets all user tables and settings back to factory clean state.
    pub fn reset_all_tables(&mut self) -> StorageResult<()> {
        let tx = self.conn.transaction()?;
        tx.execute("DELETE FROM history", [])?;
        tx.execute("DELETE FROM bookmarks", [])?;
        tx.execute("DELETE FROM session_tabs", [])?;
        tx.execute("DELETE FROM downloads", [])?;
        tx.execute("DELETE FROM imported_emails", [])?;
        tx.execute("DELETE FROM saved_accounts", [])?;
        tx.execute("DELETE FROM settings", [])?;
        tx.commit()?;
        Ok(())
    }

    // -------------------------------------------------------------------------
    // Persistent Settings & Adblock Allowlist
    // -------------------------------------------------------------------------

    pub fn save_config(&self, config: &AppConfig) -> StorageResult<()> {
        let json = serde_json::to_string(config)?;
        self.conn.execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![KEY_APP_CONFIG, json],
        )?;
        Ok(())
    }

    pub fn load_config(&self) -> StorageResult<Option<AppConfig>> {
        let raw: Option<String> = self
            .conn
            .query_row(
                "SELECT value FROM settings WHERE key = ?1",
                params![KEY_APP_CONFIG],
                |row| row.get(0),
            )
            .optional()?;
        match raw {
            Some(json) => match serde_json::from_str(&json) {
                Ok(cfg) => Ok(Some(cfg)),
                Err(err) => {
                    warn!(
                        ?err,
                        "Corrupt AppConfig JSON detected; falling back to defaults"
                    );
                    Ok(None)
                }
            },
            None => Ok(None),
        }
    }

    pub fn save_adblock_allowlist(&self, hosts: &[String]) -> StorageResult<()> {
        let json = serde_json::to_string(hosts)?;
        self.conn.execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![KEY_ADBLOCK_ALLOWLIST, json],
        )?;
        Ok(())
    }

    pub fn load_adblock_allowlist(&self) -> StorageResult<Vec<String>> {
        let raw: Option<String> = self
            .conn
            .query_row(
                "SELECT value FROM settings WHERE key = ?1",
                params![KEY_ADBLOCK_ALLOWLIST],
                |row| row.get(0),
            )
            .optional()?;
        match raw {
            Some(json) => Ok(serde_json::from_str(&json)?),
            None => Ok(Vec::new()),
        }
    }

    pub fn save_update_cache(&self, cache: &UpdateCache) -> StorageResult<()> {
        let json = serde_json::to_string(cache)?;
        self.conn.execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![KEY_UPDATE_CACHE, json],
        )?;
        Ok(())
    }

    pub fn load_update_cache(&self) -> StorageResult<UpdateCache> {
        let raw: Option<String> = self
            .conn
            .query_row(
                "SELECT value FROM settings WHERE key = ?1",
                params![KEY_UPDATE_CACHE],
                |row| row.get(0),
            )
            .optional()?;
        match raw {
            Some(json) => Ok(serde_json::from_str(&json).unwrap_or_default()),
            None => Ok(UpdateCache::default()),
        }
    }

    pub fn save_workspace_meta(&self, meta: &WorkspaceSessionMeta) -> StorageResult<()> {
        let json = serde_json::to_string(meta)?;
        self.conn.execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![KEY_WORKSPACE_META, json],
        )?;
        Ok(())
    }

    pub fn save_extensions(&self, extensions: &[ExtensionRecord]) -> StorageResult<()> {
        let json = serde_json::to_string(extensions)?;
        self.conn.execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![KEY_EXTENSIONS, json],
        )?;
        Ok(())
    }

    pub fn load_extensions(&self) -> StorageResult<Vec<ExtensionRecord>> {
        let raw: Option<String> = self
            .conn
            .query_row(
                "SELECT value FROM settings WHERE key = ?1",
                params![KEY_EXTENSIONS],
                |row| row.get(0),
            )
            .optional()?;
        match raw {
            Some(json) => Ok(serde_json::from_str(&json).unwrap_or_default()),
            None => Ok(Vec::new()),
        }
    }

    pub fn load_workspace_meta(&self) -> StorageResult<Option<WorkspaceSessionMeta>> {
        let raw: Option<String> = self
            .conn
            .query_row(
                "SELECT value FROM settings WHERE key = ?1",
                params![KEY_WORKSPACE_META],
                |row| row.get(0),
            )
            .optional()?;
        match raw {
            Some(json) => Ok(serde_json::from_str(&json).ok()),
            None => Ok(None),
        }
    }

    // -------------------------------------------------------------------------
    // Chrome / Chromium Migration & Imported Emails / Saved Accounts
    // -------------------------------------------------------------------------

    /// Atomically imports a batch of history entries in a single SQLite transaction.
    pub fn import_history_batch(&mut self, items: &[RawHistoryImport]) -> StorageResult<usize> {
        let tx = self.conn.transaction()?;
        let mut count = 0_usize;
        {
            let mut stmt = tx.prepare(
                "INSERT INTO history (url, title, visit_count, last_visited_unix)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(url) DO UPDATE SET
                    title = CASE WHEN excluded.title != excluded.url THEN excluded.title ELSE history.title END,
                    visit_count = MAX(history.visit_count, excluded.visit_count),
                    last_visited_unix = MAX(history.last_visited_unix, excluded.last_visited_unix)",
            )?;
            let now = unix_now();
            for item in items {
                if item.url.is_empty() {
                    continue;
                }
                let ts = if item.last_visited_unix > 0 {
                    item.last_visited_unix
                } else {
                    now
                };
                stmt.execute(params![
                    item.url,
                    item.title,
                    i64::from(item.visit_count.max(1)),
                    ts
                ])?;
                count += 1;
            }
        }
        tx.commit()?;
        Ok(count)
    }

    /// Atomically imports a batch of bookmarks (preserving folder structure) in a single transaction.
    pub fn import_bookmarks_batch(&mut self, items: &[RawBookmarkImport]) -> StorageResult<usize> {
        let tx = self.conn.transaction()?;
        let mut count = 0_usize;
        {
            let mut stmt = tx.prepare(
                "INSERT INTO bookmarks (url, title, folder, created_at_unix)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(url) DO UPDATE SET
                    title = excluded.title,
                    folder = CASE WHEN excluded.folder != '' THEN excluded.folder ELSE bookmarks.folder END",
            )?;
            let now = unix_now();
            for item in items {
                if item.url.is_empty() {
                    continue;
                }
                let ts = if item.created_at_unix > 0 {
                    item.created_at_unix
                } else {
                    now
                };
                stmt.execute(params![item.url, item.title, item.folder, ts])?;
                count += 1;
            }
        }
        tx.commit()?;
        Ok(count)
    }

    /// Atomically imports discovered email addresses (`imported_emails`).
    pub fn import_emails_batch(&mut self, items: &[RawEmailImport]) -> StorageResult<usize> {
        let tx = self.conn.transaction()?;
        let mut count = 0_usize;
        {
            let mut stmt = tx.prepare(
                "INSERT INTO imported_emails (email, label, source, created_at_unix)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(email) DO UPDATE SET
                    label = CASE WHEN imported_emails.label = '' THEN excluded.label ELSE imported_emails.label END,
                    source = excluded.source",
            )?;
            let now = unix_now();
            for item in items {
                let norm = item.email.trim().to_ascii_lowercase();
                if norm.is_empty() {
                    continue;
                }
                stmt.execute(params![norm, item.label, item.source, now])?;
                count += 1;
            }
        }
        tx.commit()?;
        Ok(count)
    }

    /// Atomically imports saved site accounts (`origin_url`, `username`, optional DPAPI password blob).
    /// Returns `(accounts_imported, passwords_imported)`.
    pub fn import_accounts_batch(
        &mut self,
        items: &[RawAccountImport],
    ) -> StorageResult<(usize, usize)> {
        let tx = self.conn.transaction()?;
        let mut accounts = 0_usize;
        let mut passwords = 0_usize;
        {
            let mut stmt = tx.prepare(
                "INSERT INTO saved_accounts (origin_url, username, encrypted_password, note, source, created_at_unix)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(origin_url, username) DO UPDATE SET
                    encrypted_password = COALESCE(excluded.encrypted_password, saved_accounts.encrypted_password),
                    note = CASE WHEN excluded.note != '' THEN excluded.note ELSE saved_accounts.note END,
                    source = excluded.source",
            )?;
            let now = unix_now();
            for item in items {
                if item.origin_url.is_empty() || item.username.is_empty() {
                    continue;
                }
                if item.encrypted_password.is_some() {
                    passwords += 1;
                }
                stmt.execute(params![
                    item.origin_url,
                    item.username,
                    item.encrypted_password.as_deref(),
                    item.note,
                    item.source,
                    now
                ])?;
                accounts += 1;
            }
        }
        tx.commit()?;
        Ok((accounts, passwords))
    }

    /// Lists all imported email addresses ordered newest-first.
    pub fn list_imported_emails(&self) -> StorageResult<Vec<ImportedEmail>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, email, label, source, created_at_unix
             FROM imported_emails
             ORDER BY created_at_unix DESC, email ASC",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(ImportedEmail {
                id: row.get(0)?,
                email: row.get(1)?,
                label: row.get(2)?,
                source: row.get(3)?,
                created_at_unix: row.get(4)?,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Searches saved site accounts by site URL, username/email, or note.
    pub fn search_saved_accounts(
        &self,
        query: &str,
        limit: usize,
    ) -> StorageResult<Vec<SavedAccount>> {
        let trimmed = query.trim();
        let mut out = Vec::new();
        if trimmed.is_empty() {
            let mut stmt = self.conn.prepare(
                "SELECT id, origin_url, username, encrypted_password IS NOT NULL, note, source, created_at_unix
                 FROM saved_accounts
                 ORDER BY (encrypted_password IS NOT NULL) DESC, created_at_unix DESC, origin_url ASC
                 LIMIT ?1",
            )?;
            for row in stmt.query_map(params![limit as i64], map_saved_account_row)? {
                out.push(row?);
            }
        } else {
            let pattern = format!("%{}%", trimmed.to_ascii_lowercase());
            let mut stmt = self.conn.prepare(
                "SELECT id, origin_url, username, encrypted_password IS NOT NULL, note, source, created_at_unix
                 FROM saved_accounts
                 WHERE lower(origin_url) LIKE ?1 OR lower(username) LIKE ?1 OR lower(note) LIKE ?1
                 ORDER BY (encrypted_password IS NOT NULL) DESC, created_at_unix DESC
                 LIMIT ?2",
            )?;
            for row in stmt.query_map(params![pattern, limit as i64], map_saved_account_row)? {
                out.push(row?);
            }
        }
        Ok(out)
    }

    /// Returns the DPAPI-encrypted password bytes for a saved account, if imported via CSV.
    pub fn get_saved_account_password(&self, account_id: i64) -> StorageResult<Option<Vec<u8>>> {
        let blob: Option<Option<Vec<u8>>> = self
            .conn
            .query_row(
                "SELECT encrypted_password FROM saved_accounts WHERE id = ?1",
                params![account_id],
                |row| row.get(0),
            )
            .optional()?;
        Ok(blob.flatten())
    }

    /// Deletes a single imported email record.
    pub fn delete_imported_email(&self, email_id: i64) -> StorageResult<()> {
        self.conn.execute(
            "DELETE FROM imported_emails WHERE id = ?1",
            params![email_id],
        )?;
        Ok(())
    }

    /// Deletes a single saved account record.
    pub fn delete_saved_account(&self, account_id: i64) -> StorageResult<()> {
        self.conn.execute(
            "DELETE FROM saved_accounts WHERE id = ?1",
            params![account_id],
        )?;
        Ok(())
    }

    /// Clears all imported emails and saved accounts from `velo.db`.
    pub fn clear_imported_accounts(&self) -> StorageResult<()> {
        self.conn.execute("DELETE FROM imported_emails", [])?;
        self.conn.execute("DELETE FROM saved_accounts", [])?;
        Ok(())
    }
}

fn map_saved_account_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<SavedAccount> {
    Ok(SavedAccount {
        id: row.get(0)?,
        origin_url: row.get(1)?,
        username: row.get(2)?,
        has_password: row.get::<_, i64>(3)? != 0,
        note: row.get(4)?,
        source: row.get(5)?,
        created_at_unix: row.get(6)?,
    })
}

fn map_history_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<HistoryEntry> {
    Ok(HistoryEntry {
        id: row.get(0)?,
        url: row.get(1)?,
        title: row.get(2)?,
        visit_count: row.get(3)?,
        last_visited_unix: row.get(4)?,
    })
}

fn map_bookmark_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Bookmark> {
    Ok(Bookmark {
        id: row.get(0)?,
        url: row.get(1)?,
        title: row.get(2)?,
        folder: row.get::<_, Option<String>>(3)?.unwrap_or_default(),
        created_at_unix: row.get(4)?,
    })
}

fn map_download_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<DownloadRecord> {
    let path_str: String = row.get(3)?;
    Ok(DownloadRecord {
        id: row.get(0)?,
        url: row.get(1)?,
        filename: row.get(2)?,
        file_path: PathBuf::from(path_str),
        total_bytes: row.get::<_, i64>(4)?.max(0) as u64,
        status: row.get(5)?,
        created_at_unix: row.get(6)?,
    })
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn persists_history_bookmarks_config_and_lazy_session() {
        let mut db = VeloDatabase::open_in_memory().expect("in-memory sqlite should open");

        db.record_visit("https://vercel.com", "Vercel")
            .expect("visit 1");
        db.record_visit("https://vercel.com", "Vercel: Build and deploy")
            .expect("visit 2");
        let hits = db.search_history("vercel", 10).expect("search");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].visit_count, 2);

        db.add_bookmark_in_folder("https://github.com", "GitHub", "Dev")
            .expect("bookmark in folder");
        assert!(db.is_bookmarked("https://github.com").expect("check"));
        let bm_hits = db.search_bookmarks("git", 5).expect("bm search");
        assert_eq!(bm_hits.len(), 1);
        assert_eq!(bm_hits[0].folder, "Dev");
        assert_eq!(
            db.list_bookmark_folders().expect("folders"),
            vec![String::from("Dev")]
        );

        let mut tab1 = TabMeta::new("https://vercel.com");
        tab1.pinned = true;
        let tab2 = TabMeta::new("https://github.com");
        db.save_session(&[tab1, tab2], 1).expect("save session");

        let (restored, active_idx) = db
            .load_session(&SearchEngine::Google)
            .expect("load session")
            .expect("session should exist");
        assert_eq!(restored.len(), 2);
        assert_eq!(active_idx, 1);
        assert!(restored[0].pinned);
        assert_eq!(restored[0].memory_state, TabLifecycle::Discarded);
        assert_eq!(restored[1].memory_state, TabLifecycle::Discarded);

        let cfg = AppConfig::default();
        db.save_config(&cfg).expect("save cfg");
        assert_eq!(db.load_config().expect("load cfg"), Some(cfg));
    }

    #[test]
    fn isolates_debug_release_and_portable_profile_paths() {
        let local = PathBuf::from(r"C:\Users\Test\AppData\Local");
        let exe = PathBuf::from(r"C:\Apps\Velo");

        assert_eq!(
            resolve_storage_root(&local, Some(&exe), true, false),
            local.join("Velo-Dev")
        );
        assert_eq!(
            resolve_storage_root(&local, Some(&exe), false, false),
            local.join("Velo")
        );
        assert_eq!(
            resolve_storage_root(&local, Some(&exe), false, true),
            exe.join("VeloData")
        );
    }

    #[test]
    fn recovers_gracefully_from_corrupt_config_and_empty_or_broken_session() {
        let db = VeloDatabase::open_in_memory().expect("in-memory sqlite");
        // Corrupt JSON in settings must not crash startup
        db.conn
            .execute(
                "INSERT INTO settings (key, value) VALUES (?1, ?2)",
                params![KEY_APP_CONFIG, "{broken json"],
            )
            .expect("insert corrupt config");
        assert_eq!(db.load_config().expect("corrupt config fallback"), None);

        // Blank/corrupt session rows must fall back cleanly to None -> single velo://newtab
        db.conn
            .execute(
                "INSERT INTO session_tabs (position, url, title, pinned, is_active) VALUES (0, '   ', '', 0, 1)",
                [],
            )
            .expect("insert blank session row");
        assert!(
            db.load_session(&SearchEngine::Google)
                .expect("session load")
                .is_none()
        );
    }

    #[test]
    fn imports_chrome_bookmarks_and_history_into_velo_db_and_preserves_private_readonly_config() {
        let root = env::temp_dir().join(format!("velo_e2e_import_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let chrome_dir = root.join("ChromeDefault");
        fs::create_dir_all(&chrome_dir).expect("create mock chrome dir");

        // 1. Seed mock Chrome Bookmarks JSON with nested folder
        let bookmarks_json = r#"{
            "roots": {
                "bookmark_bar": {
                    "type": "folder",
                    "children": [
                        { "type": "url", "name": "Vercel", "url": "https://vercel.com", "date_added": "13348540800000000" },
                        {
                            "type": "folder",
                            "name": "Rust",
                            "children": [
                                { "type": "url", "name": "Docs.rs", "url": "https://docs.rs", "date_added": "13348540800000000" }
                            ]
                        }
                    ]
                }
            }
        }"#;
        fs::write(chrome_dir.join("Bookmarks"), bookmarks_json).expect("write Bookmarks");

        // 2. Seed mock Chrome History SQLite
        let hist_conn = Connection::open(chrome_dir.join("History")).expect("create History");
        hist_conn
            .execute_batch(
                "CREATE TABLE urls (id INTEGER PRIMARY KEY, url TEXT, title TEXT, visit_count INTEGER, last_visit_time INTEGER, hidden INTEGER);
                 INSERT INTO urls VALUES (1, 'https://github.com/heroartz/rust-browser', 'Velo Repo', 12, 13348540800000000, 0);",
            )
            .expect("seed History");
        drop(hist_conn);

        let velo_db_path = root.join("velo.db");
        {
            let db = VeloDatabase::open(&velo_db_path).expect("open velo.db");
            let cfg = AppConfig {
                layout: velo_core::LayoutMode::ClassicTop,
                ..AppConfig::default()
            };
            db.save_config(&cfg).expect("save ClassicTop config");
        }

        let profile = velo_core::DetectedBrowserProfile {
            browser: velo_core::BrowserSourceKind::Chrome,
            profile_dir: String::from("Default"),
            display_name: String::from("Person 1"),
            google_email: None,
            path: chrome_dir,
            has_history: true,
            has_bookmarks: true,
            has_logins: false,
            has_web_data: false,
        };

        let report = chrome_import::import_chrome_profile_into_db(
            &velo_db_path,
            &profile,
            velo_core::ImportOptions {
                history: true,
                bookmarks: true,
                emails_and_accounts: false,
            },
        )
        .expect("import into velo.db");
        assert_eq!(report.bookmarks_imported, 2);
        assert_eq!(report.history_imported, 1);

        // Verify persistence across reopen AND read-only Private config inheritance!
        let ro = VeloDatabase::open_read_only(&velo_db_path).expect("open read-only");
        let inherited = ro
            .load_config()
            .expect("load cfg")
            .expect("cfg exists")
            .inherit_for_private();
        assert_eq!(inherited.layout, velo_core::LayoutMode::ClassicTop);
        assert!(
            ro.is_bookmarked("https://docs.rs")
                .expect("docs.rs bookmarked")
        );
        assert_eq!(ro.list_bookmark_folders().expect("folders"), vec!["Rust"]);
        assert_eq!(ro.search_history("heroartz", 5).expect("history").len(), 1);

        drop(ro);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn persists_extension_metadata_and_incognito_flags() {
        let db = VeloDatabase::open_in_memory().expect("in-memory sqlite");
        let rec = ExtensionRecord {
            id: String::from("cjpalhdlnbpafiamejdnhcphjbkeiagm"),
            runtime_id: Some(String::from("runtime-ext-1")),
            name: String::from("uBlock Origin Lite"),
            version: String::from("1.2.3"),
            description: String::from("Content blocker"),
            enabled: true,
            pinned_to_toolbar: true,
            allow_in_incognito: true,
            install_source: velo_core::ExtensionInstallSource::ChromeWebStore {
                store_id: String::from("cjpalhdlnbpafiamejdnhcphjbkeiagm"),
            },
            install_dir: PathBuf::from("C:\\Velo\\extensions\\ublock"),
            popup_path: Some(String::from("popup.html")),
            options_path: Some(String::from("options.html")),
            icon_path: Some(String::from("icon48.png")),
            permissions: vec![String::from("storage")],
            host_permissions: vec![String::from("<all_urls>")],
            runtime_warning: None,
        };
        db.save_extensions(std::slice::from_ref(&rec))
            .expect("save exts");
        let loaded = db.load_extensions().expect("load exts");
        assert_eq!(loaded, vec![rec]);
    }
}
