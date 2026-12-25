//! Chrome / Edge / Brave local profile detector and data importer for Windows.
//!
//! Reads standard unencrypted Chromium profile artifacts (`Local State`, `History`,
//! `Bookmarks`, plaintext site+username directory in `Login Data`, and email autofill
//! entries in `Web Data`) using temporary file copies so importing succeeds even while
//! Chrome is open. Also parses official user-exported Chrome Passwords CSV files
//! (`chrome://password-manager/settings` -> Export passwords).
//!
//! Never reads or attempts to decrypt Chrome's encrypted `password_value` or
//! App-Bound encrypted `Cookies`.

use crate::{StorageError, StorageResult, VeloDatabase};
use rusqlite::{Connection, OpenFlags};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use tracing::warn;
use velo_core::{BrowserSourceKind, DetectedBrowserProfile, ImportOptions, ImportReport};

/// Seconds between Windows/WebKit epoch (1601-01-01) and Unix epoch (1970-01-01).
const WEBKIT_EPOCH_OFFSET_SECS: i64 = 11_644_473_600;
const MAX_HISTORY_IMPORT_ROWS: i64 = 15_000;

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone)]
pub struct RawHistoryImport {
    pub url: String,
    pub title: String,
    pub visit_count: u32,
    pub last_visited_unix: i64,
}

#[derive(Debug, Clone)]
pub struct RawBookmarkImport {
    pub url: String,
    pub title: String,
    pub created_at_unix: i64,
}

#[derive(Debug, Clone)]
pub struct RawEmailImport {
    pub email: String,
    pub label: String,
    pub source: String,
}

#[derive(Debug, Clone)]
pub struct RawAccountImport {
    pub origin_url: String,
    pub username: String,
    pub encrypted_password: Option<Vec<u8>>,
    pub note: String,
    pub source: String,
}

#[derive(Debug, Default)]
pub struct ExtractedProfileData {
    pub history: Vec<RawHistoryImport>,
    pub bookmarks: Vec<RawBookmarkImport>,
    pub emails: Vec<RawEmailImport>,
    pub accounts: Vec<RawAccountImport>,
    pub warnings: Vec<String>,
}

/// Scans `%LOCALAPPDATA%` for Google Chrome (primary), Microsoft Edge, and Brave profiles.
#[must_use]
pub fn discover_browser_profiles() -> Vec<DetectedBrowserProfile> {
    let Some(local_app_data) = env::var_os("LOCALAPPDATA").map(PathBuf::from) else {
        return Vec::new();
    };

    let roots = [
        (
            BrowserSourceKind::Chrome,
            local_app_data.join("Google").join("Chrome").join("User Data"),
        ),
        (
            BrowserSourceKind::Edge,
            local_app_data
                .join("Microsoft")
                .join("Edge")
                .join("User Data"),
        ),
        (
            BrowserSourceKind::Brave,
            local_app_data
                .join("BraveSoftware")
                .join("Brave-Browser")
                .join("User Data"),
        ),
    ];

    let mut profiles = Vec::new();
    for (browser, user_data_dir) in roots {
        if user_data_dir.is_dir() {
            profiles.extend(discover_profiles_in_user_data(browser, &user_data_dir));
        }
    }

    profiles.sort_by(|a, b| {
        let browser_rank = |k: BrowserSourceKind| match k {
            BrowserSourceKind::Chrome => 0u8,
            BrowserSourceKind::Edge => 1u8,
            BrowserSourceKind::Brave => 2u8,
        };
        let dir_rank = |d: &str| if d == "Default" { 0u8 } else { 1u8 };
        (browser_rank(a.browser), dir_rank(&a.profile_dir), &a.profile_dir).cmp(&(
            browser_rank(b.browser),
            dir_rank(&b.profile_dir),
            &b.profile_dir,
        ))
    });

    profiles
}

fn discover_profiles_in_user_data(
    browser: BrowserSourceKind,
    user_data_dir: &Path,
) -> Vec<DetectedBrowserProfile> {
    let mut info_map: HashMap<String, (String, Option<String>)> = HashMap::new();

    let local_state_path = user_data_dir.join("Local State");
    if let Ok(raw) = fs::read_to_string(&local_state_path)
        && let Ok(json) = serde_json::from_str::<Value>(&raw)
        && let Some(cache) = json
            .get("profile")
            .and_then(|p| p.get("info_cache"))
            .and_then(Value::as_object)
    {
        for (dir_name, entry) in cache {
            let gaia_name = entry
                .get("gaia_name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let profile_name = entry
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let display_name = gaia_name
                .or(profile_name)
                .unwrap_or(dir_name.as_str())
                .to_owned();
            let google_email = entry
                .get("user_name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| looks_like_email(s))
                .map(ToOwned::to_owned);
            info_map.insert(dir_name.clone(), (display_name, google_email));
        }
    }

    let mut candidate_dirs: HashSet<String> = info_map.keys().cloned().collect();
    if let Ok(read_dir) = fs::read_dir(user_data_dir) {
        for entry in read_dir.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            if let Some(name) = path.file_name().and_then(|n| n.to_str())
                && (name == "Default" || name.starts_with("Profile "))
            {
                candidate_dirs.insert(name.to_owned());
            }
        }
    }

    let mut out = Vec::new();
    for dir_name in candidate_dirs {
        let profile_path = user_data_dir.join(&dir_name);
        if !profile_path.is_dir() {
            continue;
        }
        let has_history = profile_path.join("History").is_file();
        let has_bookmarks = profile_path.join("Bookmarks").is_file();
        let has_logins = profile_path.join("Login Data").is_file();
        let has_web_data = profile_path.join("Web Data").is_file();

        if !(has_history || has_bookmarks || has_logins || has_web_data) {
            continue;
        }

        let (display_name, google_email) = info_map
            .remove(&dir_name)
            .unwrap_or_else(|| (dir_name.clone(), None));

        out.push(DetectedBrowserProfile {
            browser,
            profile_dir: dir_name,
            display_name,
            google_email,
            path: profile_path,
            has_history,
            has_bookmarks,
            has_logins,
            has_web_data,
        });
    }

    out
}

/// Extracts requested unencrypted datasets from a Chromium profile folder.
#[must_use]
pub fn extract_profile_data(
    profile: &DetectedBrowserProfile,
    options: ImportOptions,
) -> ExtractedProfileData {
    let mut data = ExtractedProfileData::default();
    let source_tag = profile.browser.display_name().to_owned();

    if options.history {
        let history_path = profile.path.join("History");
        if history_path.is_file() {
            match read_chromium_history(&history_path) {
                Ok(rows) => data.history = rows,
                Err(err) => {
                    warn!(?err, path = %history_path.display(), "Failed reading Chrome History");
                    data.warnings.push(format!("History skipped: {err}"));
                }
            }
        }
    }

    if options.bookmarks {
        let bookmarks_path = profile.path.join("Bookmarks");
        if bookmarks_path.is_file() {
            match read_chromium_bookmarks(&bookmarks_path) {
                Ok(rows) => data.bookmarks = rows,
                Err(err) => {
                    warn!(?err, path = %bookmarks_path.display(), "Failed reading Chrome Bookmarks");
                    data.warnings.push(format!("Bookmarks skipped: {err}"));
                }
            }
        }
    }

    if options.emails_and_accounts {
        let mut seen_emails: HashSet<String> = HashSet::new();

        if let Some(mail) = &profile.google_email {
            let norm = mail.trim().to_ascii_lowercase();
            if looks_like_email(&norm) && seen_emails.insert(norm.clone()) {
                data.emails.push(RawEmailImport {
                    email: norm.clone(),
                    label: format!("{} Profile", profile.display_name),
                    source: source_tag.clone(),
                });
                data.accounts.push(RawAccountImport {
                    origin_url: String::from("https://mail.google.com"),
                    username: norm,
                    encrypted_password: None,
                    note: format!("{} signed-in Google account", profile.browser.display_name()),
                    source: source_tag.clone(),
                });
            }
        }

        let login_data_path = profile.path.join("Login Data");
        if login_data_path.is_file() {
            match read_chromium_login_directory(&login_data_path, &source_tag) {
                Ok((accounts, emails)) => {
                    data.accounts.extend(accounts);
                    for email in emails {
                        let norm = email.trim().to_ascii_lowercase();
                        if looks_like_email(&norm) && seen_emails.insert(norm.clone()) {
                            data.emails.push(RawEmailImport {
                                email: norm,
                                label: String::from("Saved Login"),
                                source: source_tag.clone(),
                            });
                        }
                    }
                }
                Err(err) => {
                    warn!(?err, path = %login_data_path.display(), "Failed reading Chrome Login Data");
                    data.warnings
                        .push(format!("Saved accounts directory skipped: {err}"));
                }
            }
        }

        let web_data_path = profile.path.join("Web Data");
        if web_data_path.is_file() {
            match read_chromium_web_data_emails(&web_data_path) {
                Ok(emails) => {
                    for email in emails {
                        let norm = email.trim().to_ascii_lowercase();
                        if looks_like_email(&norm) && seen_emails.insert(norm.clone()) {
                            data.emails.push(RawEmailImport {
                                email: norm,
                                label: String::from("Autofill"),
                                source: source_tag.clone(),
                            });
                        }
                    }
                }
                Err(err) => {
                    warn!(?err, path = %web_data_path.display(), "Failed reading Chrome Web Data");
                    data.warnings.push(format!("Autofill emails skipped: {err}"));
                }
            }
        }
    }

    data
}

/// Runs a full Chrome/Chromium profile migration into `db_path` (safe to run off-thread).
pub fn import_chrome_profile_into_db(
    db_path: &Path,
    profile: &DetectedBrowserProfile,
    options: ImportOptions,
) -> StorageResult<ImportReport> {
    let extracted = extract_profile_data(profile, options);
    let mut db = VeloDatabase::open(db_path)?;

    let history_imported = if extracted.history.is_empty() {
        0
    } else {
        db.import_history_batch(&extracted.history)?
    };
    let bookmarks_imported = if extracted.bookmarks.is_empty() {
        0
    } else {
        db.import_bookmarks_batch(&extracted.bookmarks)?
    };
    let emails_imported = if extracted.emails.is_empty() {
        0
    } else {
        db.import_emails_batch(&extracted.emails)?
    };
    let (accounts_imported, passwords_imported) = if extracted.accounts.is_empty() {
        (0, 0)
    } else {
        db.import_accounts_batch(&extracted.accounts)?
    };

    Ok(ImportReport {
        source_label: profile.label(),
        history_imported,
        bookmarks_imported,
        emails_imported,
        accounts_imported,
        passwords_imported,
        warnings: extracted.warnings,
    })
}

/// Imports a user-exported Chrome Passwords CSV (`name,url,username,password,note`),
/// encrypting any non-empty password via `encrypt_password` (Windows DPAPI) before storage.
pub fn import_chrome_csv_into_db<F>(
    db_path: &Path,
    csv_path: &Path,
    encrypt_password: F,
) -> StorageResult<ImportReport>
where
    F: Fn(&str) -> Option<Vec<u8>>,
{
    let content = fs::read_to_string(csv_path).map_err(|source| StorageError::Io {
        path: csv_path.to_path_buf(),
        source,
    })?;

    let (accounts, emails) = parse_chrome_passwords_csv(&content, encrypt_password);
    let mut db = VeloDatabase::open(db_path)?;

    let emails_imported = if emails.is_empty() {
        0
    } else {
        db.import_emails_batch(&emails)?
    };
    let (accounts_imported, passwords_imported) = if accounts.is_empty() {
        (0, 0)
    } else {
        db.import_accounts_batch(&accounts)?
    };

    let filename = csv_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("Chrome Passwords CSV");

    Ok(ImportReport {
        source_label: format!("CSV · {filename}"),
        history_imported: 0,
        bookmarks_imported: 0,
        emails_imported,
        accounts_imported,
        passwords_imported,
        warnings: Vec::new(),
    })
}

/// Parses Chrome's official `name,url,username,password,note` CSV format.
pub fn parse_chrome_passwords_csv<F>(
    raw: &str,
    encrypt_password: F,
) -> (Vec<RawAccountImport>, Vec<RawEmailImport>)
where
    F: Fn(&str) -> Option<Vec<u8>>,
{
    let trimmed = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    let rows = parse_csv_records(trimmed);
    let Some(header) = rows.first() else {
        return (Vec::new(), Vec::new());
    };

    let mut url_idx = None;
    let mut user_idx = None;
    let mut pass_idx = None;
    let mut note_idx = None;

    for (idx, col) in header.iter().enumerate() {
        match col.trim().to_ascii_lowercase().as_str() {
            "url" | "origin_url" | "website" => url_idx = Some(idx),
            "username" | "user" | "email" | "login" => user_idx = Some(idx),
            "password" => pass_idx = Some(idx),
            "note" | "notes" => note_idx = Some(idx),
            _ => {}
        }
    }

    let (Some(u_idx), Some(usr_idx)) = (url_idx, user_idx) else {
        return (Vec::new(), Vec::new());
    };

    let mut accounts = Vec::new();
    let mut emails = Vec::new();
    let mut seen_emails = HashSet::new();

    for row in rows.iter().skip(1) {
        let origin_url = row.get(u_idx).map_or("", String::as_str).trim();
        let username = row.get(usr_idx).map_or("", String::as_str).trim();
        if origin_url.is_empty() || username.is_empty() {
            continue;
        }
        let password_plain = pass_idx
            .and_then(|i| row.get(i))
            .map_or("", String::as_str);
        let encrypted_password = if password_plain.is_empty() {
            None
        } else {
            encrypt_password(password_plain)
        };
        let note = note_idx
            .and_then(|i| row.get(i))
            .map_or("", String::as_str)
            .trim()
            .to_owned();

        accounts.push(RawAccountImport {
            origin_url: origin_url.to_owned(),
            username: username.to_owned(),
            encrypted_password,
            note,
            source: String::from("Chrome CSV"),
        });

        let norm = username.to_ascii_lowercase();
        if looks_like_email(&norm) && seen_emails.insert(norm.clone()) {
            emails.push(RawEmailImport {
                email: norm,
                label: String::from("Chrome CSV"),
                source: String::from("Chrome CSV"),
            });
        }
    }

    (accounts, emails)
}

fn read_chromium_history(path: &Path) -> StorageResult<Vec<RawHistoryImport>> {
    let temp = TempFileCopy::copy_from(path, "history")?;
    let conn = Connection::open_with_flags(temp.path(), OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let mut stmt = conn.prepare(
        "SELECT url, title, visit_count, last_visit_time
         FROM urls
         WHERE hidden = 0
         ORDER BY last_visit_time DESC
         LIMIT ?1",
    )?;

    let mut out = Vec::new();
    let rows = stmt.query_map([MAX_HISTORY_IMPORT_ROWS], |row| {
        let url: String = row.get(0)?;
        let title: String = row.get::<_, Option<String>>(1)?.unwrap_or_default();
        let visit_count: i64 = row.get::<_, Option<i64>>(2)?.unwrap_or(1);
        let last_visit_webkit: i64 = row.get::<_, Option<i64>>(3)?.unwrap_or(0);
        Ok((url, title, visit_count, last_visit_webkit))
    })?;

    for row in rows {
        let (url, title, visit_count, last_visit_webkit) = row?;
        if !is_importable_web_url(&url) {
            continue;
        }
        out.push(RawHistoryImport {
            title: if title.trim().is_empty() {
                url.clone()
            } else {
                title
            },
            url,
            visit_count: visit_count.max(1) as u32,
            last_visited_unix: webkit_us_to_unix_secs(last_visit_webkit),
        });
    }
    Ok(out)
}

fn read_chromium_bookmarks(path: &Path) -> StorageResult<Vec<RawBookmarkImport>> {
    let raw = fs::read_to_string(path).map_err(|source| StorageError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    parse_chromium_bookmarks_json(&raw)
}

pub(crate) fn parse_chromium_bookmarks_json(raw: &str) -> StorageResult<Vec<RawBookmarkImport>> {
    let json: Value = serde_json::from_str(raw)?;
    let mut out = Vec::new();
    let mut seen_urls = HashSet::new();

    if let Some(roots) = json.get("roots").and_then(Value::as_object) {
        for root_node in roots.values() {
            collect_bookmark_nodes(root_node, &mut seen_urls, &mut out);
        }
    }
    Ok(out)
}

fn collect_bookmark_nodes(
    node: &Value,
    seen_urls: &mut HashSet<String>,
    out: &mut Vec<RawBookmarkImport>,
) {
    let kind = node.get("type").and_then(Value::as_str).unwrap_or("");
    if kind == "url" {
        if let Some(url) = node.get("url").and_then(Value::as_str)
            && is_importable_web_url(url)
            && seen_urls.insert(url.to_owned())
        {
            let title = node
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(url);
            let date_added = node
                .get("date_added")
                .and_then(Value::as_str)
                .and_then(|s| s.parse::<i64>().ok())
                .map_or(0, webkit_us_to_unix_secs);
            out.push(RawBookmarkImport {
                url: url.to_owned(),
                title: title.to_owned(),
                created_at_unix: date_added,
            });
        }
        return;
    }

    if let Some(children) = node.get("children").and_then(Value::as_array) {
        for child in children {
            collect_bookmark_nodes(child, seen_urls, out);
        }
    }
}

/// Reads ONLY plaintext `origin_url` and `username_value` from Chromium's `Login Data`.
/// Never accesses or decrypts `password_value`.
fn read_chromium_login_directory(
    path: &Path,
    source_tag: &str,
) -> StorageResult<(Vec<RawAccountImport>, Vec<String>)> {
    let temp = TempFileCopy::copy_from(path, "logins")?;
    let conn = Connection::open_with_flags(temp.path(), OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    if !sqlite_table_exists(&conn, "logins") {
        return Ok((Vec::new(), Vec::new()));
    }

    let mut stmt = conn.prepare(
        "SELECT origin_url, action_url, username_value
         FROM logins
         WHERE blacklisted_by_user = 0",
    )?;

    let mut accounts = Vec::new();
    let mut emails = Vec::new();

    let rows = stmt.query_map([], |row| {
        let origin_url: String = row.get::<_, Option<String>>(0)?.unwrap_or_default();
        let action_url: String = row.get::<_, Option<String>>(1)?.unwrap_or_default();
        let username: String = row.get::<_, Option<String>>(2)?.unwrap_or_default();
        Ok((origin_url, action_url, username))
    })?;

    for row in rows {
        let (origin_url, action_url, username) = row?;
        let user_trimmed = username.trim();
        if user_trimmed.is_empty() {
            continue;
        }
        let target_url = if is_importable_web_url(&origin_url) {
            origin_url
        } else if is_importable_web_url(&action_url) {
            action_url
        } else {
            continue;
        };

        if looks_like_email(user_trimmed) {
            emails.push(user_trimmed.to_owned());
        }

        accounts.push(RawAccountImport {
            origin_url: target_url,
            username: user_trimmed.to_owned(),
            encrypted_password: None,
            note: String::new(),
            source: source_tag.to_owned(),
        });
    }

    Ok((accounts, emails))
}

fn read_chromium_web_data_emails(path: &Path) -> StorageResult<Vec<String>> {
    let temp = TempFileCopy::copy_from(path, "webdata")?;
    let conn = Connection::open_with_flags(temp.path(), OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let mut emails = Vec::new();

    if sqlite_table_exists(&conn, "autofill")
        && let Ok(mut stmt) = conn.prepare("SELECT value FROM autofill WHERE value LIKE '%@%'")
        && let Ok(rows) = stmt.query_map([], |row| row.get::<_, String>(0))
    {
        for val in rows.flatten() {
            let trimmed = val.trim();
            if looks_like_email(trimmed) {
                emails.push(trimmed.to_owned());
            }
        }
    }

    if sqlite_table_exists(&conn, "autofill_profile_emails")
        && let Ok(mut stmt) = conn.prepare("SELECT email FROM autofill_profile_emails")
        && let Ok(rows) = stmt.query_map([], |row| row.get::<_, String>(0))
    {
        for val in rows.flatten() {
            let trimmed = val.trim();
            if looks_like_email(trimmed) {
                emails.push(trimmed.to_owned());
            }
        }
    }

    // Chrome 115+ stores contact email addresses under FieldType EMAIL_ADDRESS = 9.
    if sqlite_table_exists(&conn, "contact_info_type_tokens")
        && let Ok(mut stmt) =
            conn.prepare("SELECT value FROM contact_info_type_tokens WHERE type = 9")
        && let Ok(rows) = stmt.query_map([], |row| row.get::<_, String>(0))
    {
        for val in rows.flatten() {
            let trimmed = val.trim();
            if looks_like_email(trimmed) {
                emails.push(trimmed.to_owned());
            }
        }
    }

    Ok(emails)
}

fn sqlite_table_exists(conn: &Connection, table: &str) -> bool {
    conn.query_row(
        "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1 LIMIT 1",
        [table],
        |_| Ok(true),
    )
    .unwrap_or(false)
}

fn is_importable_web_url(url: &str) -> bool {
    let trimmed = url.trim();
    trimmed.starts_with("https://") || trimmed.starts_with("http://")
}

#[must_use]
pub fn looks_like_email(input: &str) -> bool {
    let trimmed = input.trim();
    if trimmed.len() < 5 || trimmed.len() > 254 || trimmed.contains(char::is_whitespace) {
        return false;
    }
    let Some((local, domain)) = trimmed.split_once('@') else {
        return false;
    };
    !local.is_empty()
        && !domain.is_empty()
        && !domain.contains('@')
        && domain.contains('.')
        && !domain.starts_with('.')
        && !domain.ends_with('.')
}

/// Converts Chrome/WebKit microseconds since `1601-01-01 00:00:00 UTC` to Unix seconds.
#[must_use]
pub fn webkit_us_to_unix_secs(webkit_us: i64) -> i64 {
    if webkit_us <= 0 {
        return 0;
    }
    let secs = (webkit_us / 1_000_000) - WEBKIT_EPOCH_OFFSET_SECS;
    secs.max(0)
}

/// Minimal RFC-4180 CSV record parser handling quoted fields and escaped `""`.
fn parse_csv_records(input: &str) -> Vec<Vec<String>> {
    let mut records = Vec::new();
    let mut row = Vec::new();
    let mut field = String::new();
    let mut in_quotes = false;
    let mut chars = input.chars().peekable();

    while let Some(ch) = chars.next() {
        if in_quotes {
            if ch == '"' {
                if chars.peek() == Some(&'"') {
                    let _ = chars.next();
                    field.push('"');
                } else {
                    in_quotes = false;
                }
            } else {
                field.push(ch);
            }
        } else {
            match ch {
                '"' if field.is_empty() => {
                    in_quotes = true;
                }
                ',' => {
                    row.push(std::mem::take(&mut field));
                }
                '\r' => {
                    if chars.peek() == Some(&'\n') {
                        let _ = chars.next();
                    }
                    row.push(std::mem::take(&mut field));
                    if !row.iter().all(String::is_empty) {
                        records.push(std::mem::take(&mut row));
                    } else {
                        row.clear();
                    }
                }
                '\n' => {
                    row.push(std::mem::take(&mut field));
                    if !row.iter().all(String::is_empty) {
                        records.push(std::mem::take(&mut row));
                    } else {
                        row.clear();
                    }
                }
                other => field.push(other),
            }
        }
    }

    if !field.is_empty() || !row.is_empty() {
        row.push(field);
        if !row.iter().all(String::is_empty) {
            records.push(row);
        }
    }

    records
}

/// RAII temporary copy of a Chromium SQLite file so locked files can be read safely.
struct TempFileCopy {
    path: PathBuf,
}

impl TempFileCopy {
    fn copy_from(src: &Path, label: &str) -> StorageResult<Self> {
        let id = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let dest = env::temp_dir().join(format!("velo_chrome_{label}_{pid}_{id}.sqlite"));
        fs::copy(src, &dest).map_err(|source| StorageError::Io {
            path: src.to_path_buf(),
            source,
        })?;
        Ok(Self { path: dest })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempFileCopy {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_webkit_microseconds_to_unix_epoch() {
        // 2024-01-01T00:00:00Z -> Unix 1704067200
        let webkit_2024 = (1_704_067_200_i64 + WEBKIT_EPOCH_OFFSET_SECS) * 1_000_000;
        assert_eq!(webkit_us_to_unix_secs(webkit_2024), 1_704_067_200);
        assert_eq!(webkit_us_to_unix_secs(0), 0);
    }

    #[test]
    fn parses_nested_chromium_bookmarks_json() {
        let sample = r#"{
            "roots": {
                "bookmark_bar": {
                    "type": "folder",
                    "children": [
                        { "type": "url", "name": "Gmail", "url": "https://mail.google.com", "date_added": "13348540800000000" },
                        {
                            "type": "folder",
                            "name": "Dev",
                            "children": [
                                { "type": "url", "name": "GitHub", "url": "https://github.com", "date_added": "0" },
                                { "type": "url", "name": "Internal", "url": "chrome://settings", "date_added": "0" }
                            ]
                        }
                    ]
                }
            }
        }"#;

        let parsed = parse_chromium_bookmarks_json(sample).expect("bookmarks should parse");
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].title, "Gmail");
        assert_eq!(parsed[1].url, "https://github.com");
    }

    #[test]
    fn parses_chrome_passwords_csv_with_quotes_and_extracts_emails() {
        let csv = "\u{feff}name,url,username,password,note\r\n\
            Google,https://accounts.google.com,berat@gmail.com,\"p@ss,with\"\"quote\",Primary mail\r\n\
            GitHub,https://github.com,heroartz,sec123,\r\n";

        let (accounts, emails) =
            parse_chrome_passwords_csv(csv, |pw| Some(pw.as_bytes().to_vec()));
        assert_eq!(accounts.len(), 2);
        assert_eq!(accounts[0].username, "berat@gmail.com");
        assert_eq!(
            accounts[0].encrypted_password.as_deref(),
            Some(b"p@ss,with\"quote".as_slice())
        );
        assert_eq!(accounts[0].note, "Primary mail");
        assert_eq!(emails.len(), 1);
        assert_eq!(emails[0].email, "berat@gmail.com");
    }

    #[test]
    fn extracts_history_logins_and_web_data_from_mock_chrome_profile() {
        let dir = env::temp_dir().join(format!("velo_mock_chrome_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create mock profile dir");

        // Create mock History SQLite
        let hist_conn = Connection::open(dir.join("History")).expect("create History");
        hist_conn
            .execute_batch(
                "CREATE TABLE urls (id INTEGER PRIMARY KEY, url TEXT, title TEXT, visit_count INTEGER, last_visit_time INTEGER, hidden INTEGER);
                 INSERT INTO urls VALUES (1, 'https://mail.google.com', 'Gmail', 42, 13348540800000000, 0);
                 INSERT INTO urls VALUES (2, 'chrome://settings', 'Settings', 1, 13348540800000000, 0);",
            )
            .expect("seed History");
        drop(hist_conn);

        // Create mock Login Data SQLite (password_value intentionally dummy, never read)
        let login_conn = Connection::open(dir.join("Login Data")).expect("create Login Data");
        login_conn
            .execute_batch(
                "CREATE TABLE logins (origin_url TEXT, action_url TEXT, username_value TEXT, password_value BLOB, blacklisted_by_user INTEGER);
                 INSERT INTO logins VALUES ('https://github.com/login', '', 'dev@example.com', X'00', 0);",
            )
            .expect("seed Login Data");
        drop(login_conn);

        // Create mock Web Data SQLite
        let web_conn = Connection::open(dir.join("Web Data")).expect("create Web Data");
        web_conn
            .execute_batch(
                "CREATE TABLE autofill (name TEXT, value TEXT);
                 INSERT INTO autofill VALUES ('email', 'work@company.org');",
            )
            .expect("seed Web Data");
        drop(web_conn);

        let profile = DetectedBrowserProfile {
            browser: BrowserSourceKind::Chrome,
            profile_dir: String::from("Default"),
            display_name: String::from("Person 1"),
            google_email: Some(String::from("primary@gmail.com")),
            path: dir.clone(),
            has_history: true,
            has_bookmarks: false,
            has_logins: true,
            has_web_data: true,
        };

        let extracted = extract_profile_data(&profile, ImportOptions::default());
        assert_eq!(extracted.history.len(), 1);
        assert_eq!(extracted.history[0].url, "https://mail.google.com");
        assert_eq!(extracted.accounts.len(), 2);
        assert_eq!(extracted.emails.len(), 3);

        let _ = fs::remove_dir_all(&dir);
    }
}
