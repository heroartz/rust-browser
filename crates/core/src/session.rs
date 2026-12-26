use crate::tab::{TabId, TabMeta};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Serializable browser session for crash/restart recovery with lazy tab restoration.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SessionSnapshot {
    pub active_tab: Option<TabId>,
    pub tabs: Vec<TabMeta>,
}

/// Saved bookmark record with optional folder organization (`""` = Bookmarks Bar root).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bookmark {
    pub id: i64,
    pub url: String,
    pub title: String,
    #[serde(default)]
    pub folder: String,
    pub created_at_unix: i64,
}

/// Browsing history record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub id: i64,
    pub url: String,
    pub title: String,
    pub visit_count: u32,
    pub last_visited_unix: i64,
}

/// Persisted download record stored in `velo.db` for `velo://downloads`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DownloadRecord {
    pub id: i64,
    pub url: String,
    pub filename: String,
    pub file_path: PathBuf,
    pub total_bytes: u64,
    pub status: String,
    pub created_at_unix: i64,
}

/// Imported email address discovered from a Chrome/Chromium profile, autofill, or CSV export.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportedEmail {
    pub id: i64,
    pub email: String,
    pub label: String,
    pub source: String,
    pub created_at_unix: i64,
}

/// Saved website account record (site + email/username + optional DPAPI-protected CSV password).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedAccount {
    pub id: i64,
    pub origin_url: String,
    pub username: String,
    pub has_password: bool,
    pub note: String,
    pub source: String,
    pub created_at_unix: i64,
}

/// Chromium-based desktop browser source detected on Windows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BrowserSourceKind {
    Chrome,
    Edge,
    Brave,
}

impl BrowserSourceKind {
    #[must_use]
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Chrome => "Google Chrome",
            Self::Edge => "Microsoft Edge",
            Self::Brave => "Brave",
        }
    }
}

/// A detected local browser profile ready for 1-click migration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectedBrowserProfile {
    pub browser: BrowserSourceKind,
    pub profile_dir: String,
    pub display_name: String,
    pub google_email: Option<String>,
    pub path: PathBuf,
    pub has_history: bool,
    pub has_bookmarks: bool,
    pub has_logins: bool,
    pub has_web_data: bool,
}

impl DetectedBrowserProfile {
    #[must_use]
    pub fn label(&self) -> String {
        match &self.google_email {
            Some(mail) if !mail.is_empty() => {
                format!(
                    "{} · {} ({mail})",
                    self.browser.display_name(),
                    self.display_name
                )
            }
            _ => format!("{} · {}", self.browser.display_name(), self.display_name),
        }
    }
}

/// User-selected categories for Chrome/Chromium data migration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImportOptions {
    pub history: bool,
    pub bookmarks: bool,
    pub emails_and_accounts: bool,
}

impl Default for ImportOptions {
    fn default() -> Self {
        Self {
            history: true,
            bookmarks: true,
            emails_and_accounts: true,
        }
    }
}

/// Summary returned after migrating data from Chrome or a Chrome Passwords CSV.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImportReport {
    pub source_label: String,
    pub history_imported: usize,
    pub bookmarks_imported: usize,
    pub emails_imported: usize,
    pub accounts_imported: usize,
    pub passwords_imported: usize,
    pub warnings: Vec<String>,
}
