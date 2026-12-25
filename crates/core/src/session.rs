use crate::tab::{TabId, TabMeta};
use serde::{Deserialize, Serialize};

/// Serializable browser session for crash/restart recovery with lazy tab restoration.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SessionSnapshot {
    pub active_tab: Option<TabId>,
    pub tabs: Vec<TabMeta>,
}

/// Saved bookmark record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bookmark {
    pub id: i64,
    pub url: String,
    pub title: String,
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
