//! RFC 6265bis Cookie Jar with `Domain`, `Path`, `Expires`, `Max-Age`, `Secure`,
//! `HttpOnly`, `SameSite=Strict|Lax|None`, `Partitioned` (CHIPS), and optional SQLite persistence.

use crate::url::ParsedUrl;
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum SameSite {
    Strict,
    #[default]
    Lax,
    None,
}

impl SameSite {
    #[must_use]
    const fn as_str(self) -> &'static str {
        match self {
            Self::Strict => "Strict",
            Self::Lax => "Lax",
            Self::None => "None",
        }
    }

    #[must_use]
    fn from_str_ci(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "strict" => Some(Self::Strict),
            "lax" => Some(Self::Lax),
            "none" => Some(Self::None),
            _ => None,
        }
    }
}

/// Stored RFC 6265bis HTTP cookie record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredCookie {
    pub name: String,
    pub value: String,
    pub domain: String,
    pub host_only: bool,
    pub path: String,
    pub expires_unix: Option<i64>,
    pub secure: bool,
    pub http_only: bool,
    pub same_site: SameSite,
    pub partitioned: bool,
    pub partition_site: Option<String>,
}

/// Request context controlling `SameSite` and `HttpOnly` cookie visibility.
#[derive(Debug, Clone, Copy)]
pub struct CookieContext {
    pub is_same_site: bool,
    pub is_top_level_safe_navigation: bool,
    pub include_http_only: bool,
}

impl CookieContext {
    #[must_use]
    pub const fn http_navigation(is_same_site: bool) -> Self {
        Self {
            is_same_site,
            is_top_level_safe_navigation: true,
            include_http_only: true,
        }
    }

    #[must_use]
    pub const fn subresource(is_same_site: bool) -> Self {
        Self {
            is_same_site,
            is_top_level_safe_navigation: false,
            include_http_only: true,
        }
    }

    #[must_use]
    pub const fn document_cookie() -> Self {
        Self {
            is_same_site: true,
            is_top_level_safe_navigation: true,
            include_http_only: false,
        }
    }
}

/// Thread-safe RFC 6265bis Cookie Jar (ephemeral for InPrivate or backed by SQLite WAL).
pub struct CookieJar {
    cookies: Mutex<Vec<StoredCookie>>,
    db: Option<Mutex<Connection>>,
}

impl Default for CookieJar {
    fn default() -> Self {
        Self::in_memory()
    }
}

impl CookieJar {
    /// Creates an isolated in-memory cookie jar (used for tests and InPrivate browsing).
    #[must_use]
    pub fn in_memory() -> Self {
        Self {
            cookies: Mutex::new(Vec::new()),
            db: None,
        }
    }

    /// Opens or creates a SQLite-persisted cookie jar at `path`.
    pub fn open_sqlite(path: &Path) -> Result<Self, rusqlite::Error> {
        let conn = Connection::open(path)?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             CREATE TABLE IF NOT EXISTS cookies (
                 name TEXT NOT NULL,
                 value TEXT NOT NULL,
                 domain TEXT NOT NULL,
                 host_only INTEGER NOT NULL,
                 path TEXT NOT NULL,
                 expires_unix INTEGER,
                 secure INTEGER NOT NULL,
                 http_only INTEGER NOT NULL,
                 same_site TEXT NOT NULL,
                 partitioned INTEGER NOT NULL,
                 partition_site TEXT,
                 PRIMARY KEY (name, domain, path, partitioned)
             );",
        )?;

        let mut loaded = Vec::new();
        {
            let mut stmt = conn.prepare(
                "SELECT name, value, domain, host_only, path, expires_unix, secure, http_only, same_site, partitioned, partition_site FROM cookies",
            )?;
            let rows = stmt.query_map([], |row| {
                let ss: String = row.get(8)?;
                Ok(StoredCookie {
                    name: row.get(0)?,
                    value: row.get(1)?,
                    domain: row.get(2)?,
                    host_only: row.get::<_, i64>(3)? != 0,
                    path: row.get(4)?,
                    expires_unix: row.get(5)?,
                    secure: row.get::<_, i64>(6)? != 0,
                    http_only: row.get::<_, i64>(7)? != 0,
                    same_site: SameSite::from_str_ci(&ss).unwrap_or(SameSite::Lax),
                    partitioned: row.get::<_, i64>(9)? != 0,
                    partition_site: row.get(10)?,
                })
            })?;
            for c in rows.flatten() {
                loaded.push(c);
            }
        }

        Ok(Self {
            cookies: Mutex::new(loaded),
            db: Some(Mutex::new(conn)),
        })
    }

    /// Parses and stores a `Set-Cookie` header received from `request_url`.
    pub fn store_set_cookie(&self, request_url: &ParsedUrl, header_val: &str) {
        self.store_set_cookie_at(request_url, header_val, unix_now());
    }

    /// Deterministic timestamp variant of `store_set_cookie` for unit tests.
    pub fn store_set_cookie_at(&self, request_url: &ParsedUrl, header_val: &str, now_unix: i64) {
        let Some(cookie) = parse_set_cookie(request_url, header_val, now_unix) else {
            return;
        };

        let is_expired = cookie.expires_unix.is_some_and(|exp| exp <= now_unix);
        if let Ok(mut guard) = self.cookies.lock() {
            guard.retain(|c| {
                !(c.name == cookie.name
                    && c.domain == cookie.domain
                    && c.path == cookie.path
                    && c.partitioned == cookie.partitioned)
            });
            if !is_expired {
                guard.push(cookie.clone());
            }
        }

        if let Some(db_lock) = &self.db
            && let Ok(conn) = db_lock.lock()
        {
            if is_expired {
                let _ = conn.execute(
                    "DELETE FROM cookies WHERE name = ?1 AND domain = ?2 AND path = ?3 AND partitioned = ?4",
                    params![cookie.name, cookie.domain, cookie.path, i64::from(cookie.partitioned)],
                );
            } else if cookie.expires_unix.is_some() {
                let _ = conn.execute(
                    "INSERT OR REPLACE INTO cookies (name, value, domain, host_only, path, expires_unix, secure, http_only, same_site, partitioned, partition_site)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                    params![
                        cookie.name,
                        cookie.value,
                        cookie.domain,
                        i64::from(cookie.host_only),
                        cookie.path,
                        cookie.expires_unix,
                        i64::from(cookie.secure),
                        i64::from(cookie.http_only),
                        cookie.same_site.as_str(),
                        i64::from(cookie.partitioned),
                        cookie.partition_site,
                    ],
                );
            }
        }
    }

    /// Serializes all matching cookies into a `Cookie` request header (`a=1; b=2`).
    #[must_use]
    pub fn cookie_header_for(&self, request_url: &ParsedUrl, ctx: CookieContext) -> Option<String> {
        self.cookie_header_for_at(request_url, ctx, unix_now())
    }

    /// Deterministic timestamp variant of `cookie_header_for`.
    #[must_use]
    pub fn cookie_header_for_at(
        &self,
        request_url: &ParsedUrl,
        ctx: CookieContext,
        now_unix: i64,
    ) -> Option<String> {
        let mut guard = self.cookies.lock().ok()?;
        guard.retain(|c| c.expires_unix.is_none_or(|exp| exp > now_unix));

        let mut matching: Vec<&StoredCookie> = guard
            .iter()
            .filter(|c| cookie_matches_request(c, request_url, ctx))
            .collect();
        if matching.is_empty() {
            return None;
        }
        // RFC 6265 §5.4: longer paths appear first.
        matching.sort_by_key(|a| std::cmp::Reverse(a.path.len()));
        let joined: Vec<String> = matching
            .into_iter()
            .map(|c| format!("{}={}", c.name, c.value))
            .collect();
        Some(joined.join("; "))
    }

    /// Deletes every cookie a request to `url` would send, from memory and disk.
    pub fn remove_for_site(&self, url: &ParsedUrl) {
        for cookie in self.navigation_cookies(url) {
            if let Ok(mut guard) = self.cookies.lock() {
                guard.retain(|c| {
                    !(c.name == cookie.name && c.domain == cookie.domain && c.path == cookie.path)
                });
            }
            if let Some(db) = &self.db
                && let Ok(conn) = db.lock()
            {
                let _ = conn.execute(
                    "DELETE FROM cookies WHERE name = ?1 AND domain = ?2 AND path = ?3",
                    params![cookie.name, cookie.domain, cookie.path],
                );
            }
        }
    }

    /// Deletes all cookies from memory and disk.
    pub fn clear(&self) {
        if let Ok(mut guard) = self.cookies.lock() {
            guard.clear();
        }
        if let Some(db) = &self.db
            && let Ok(conn) = db.lock()
        {
            let _ = conn.execute("DELETE FROM cookies", []);
        }
    }

    #[must_use]
    pub fn navigation_cookies(&self, url: &ParsedUrl) -> Vec<StoredCookie> {
        let now = unix_now();
        let Ok(cookies) = self.cookies.lock() else {
            return Vec::new();
        };
        cookies
            .iter()
            .filter(|c| {
                !c.partitioned
                    && c.expires_unix.is_none_or(|expiry| expiry > now)
                    && cookie_matches_request(c, url, CookieContext::http_navigation(true))
            })
            .cloned()
            .collect()
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.cookies.lock().map_or(0, |g| g.len())
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

fn parse_set_cookie(request_url: &ParsedUrl, raw: &str, now_unix: i64) -> Option<StoredCookie> {
    let mut parts = raw.split(';');
    let name_val = parts.next()?.trim();
    let (name, value) = name_val.split_once('=')?;
    let name = name.trim();
    if name.is_empty() {
        return None;
    }
    let value = value.trim();

    let req_host = request_url.host.to_ascii_lowercase();
    let mut domain = req_host.clone();
    let mut host_only = true;
    let mut path = default_cookie_path(&request_url.path);
    let mut expires_unix: Option<i64> = None;
    let mut max_age_set = false;
    let mut secure = false;
    let mut http_only = false;
    let mut same_site = SameSite::Lax;
    let mut partitioned = false;

    for attr in parts {
        let attr = attr.trim();
        if attr.is_empty() {
            continue;
        }
        let (k, v) = match attr.split_once('=') {
            Some((k, v)) => (k.trim().to_ascii_lowercase(), Some(v.trim())),
            None => (attr.to_ascii_lowercase(), None),
        };
        match k.as_str() {
            "domain" => {
                if let Some(d) = v {
                    let norm = d.trim_start_matches('.').to_ascii_lowercase();
                    if !norm.is_empty() {
                        if !domain_matches(&req_host, &norm) {
                            // RFC 6265 §5.3: reject cookie for unrelated domain.
                            return None;
                        }
                        domain = norm;
                        host_only = false;
                    }
                }
            }
            "path" => {
                if let Some(p) = v
                    && p.starts_with('/')
                {
                    p.clone_into(&mut path);
                }
            }
            "max-age" => {
                if let Some(ma) = v
                    && let Ok(secs) = ma.parse::<i64>()
                {
                    expires_unix = Some(if secs <= 0 {
                        0
                    } else {
                        now_unix.saturating_add(secs)
                    });
                    max_age_set = true;
                }
            }
            "expires" => {
                if !max_age_set
                    && let Some(exp_str) = v
                    && let Some(ts) = parse_http_date(exp_str)
                {
                    expires_unix = Some(ts);
                }
            }
            "secure" => secure = true,
            "httponly" => http_only = true,
            "samesite" => {
                if let Some(ss) = v.and_then(SameSite::from_str_ci) {
                    same_site = ss;
                }
            }
            "partitioned" => partitioned = true,
            _ => {}
        }
    }

    // RFC 6265bis: `SameSite=None` requires `Secure`; `__Secure-` / `__Host-` prefixes enforced.
    if same_site == SameSite::None && !secure {
        return None;
    }
    if name.starts_with("__Secure-") && (!secure || !request_url.scheme.is_secure()) {
        return None;
    }
    if name.starts_with("__Host-")
        && (!secure || !request_url.scheme.is_secure() || !host_only || path != "/")
    {
        return None;
    }
    if partitioned && !secure {
        return None;
    }

    let partition_site = partitioned.then(|| request_url.origin().serialize());

    Some(StoredCookie {
        name: name.to_owned(),
        value: value.to_owned(),
        domain,
        host_only,
        path,
        expires_unix,
        secure,
        http_only,
        same_site,
        partitioned,
        partition_site,
    })
}

fn cookie_matches_request(c: &StoredCookie, url: &ParsedUrl, ctx: CookieContext) -> bool {
    if c.http_only && !ctx.include_http_only {
        return false;
    }
    if c.secure && !url.scheme.is_secure() {
        return false;
    }
    let req_host = url.host.to_ascii_lowercase();
    if c.host_only {
        if req_host != c.domain {
            return false;
        }
    } else if !domain_matches(&req_host, &c.domain) {
        return false;
    }
    if !path_matches(&url.path, &c.path) {
        return false;
    }
    match c.same_site {
        SameSite::Strict => {
            if !ctx.is_same_site {
                return false;
            }
        }
        SameSite::Lax => {
            if !ctx.is_same_site && !ctx.is_top_level_safe_navigation {
                return false;
            }
        }
        SameSite::None => {}
    }
    true
}

fn domain_matches(request_host: &str, cookie_domain: &str) -> bool {
    if request_host == cookie_domain {
        return true;
    }
    if request_host.ends_with(cookie_domain) {
        let prefix_len = request_host.len() - cookie_domain.len();
        return request_host.as_bytes().get(prefix_len.saturating_sub(1)) == Some(&b'.');
    }
    false
}

fn path_matches(request_path: &str, cookie_path: &str) -> bool {
    if request_path == cookie_path {
        return true;
    }
    if let Some(rest) = request_path.strip_prefix(cookie_path) {
        return cookie_path.ends_with('/') || rest.starts_with('/');
    }
    false
}

fn default_cookie_path(uri_path: &str) -> String {
    if !uri_path.starts_with('/') {
        return String::from("/");
    }
    match uri_path.rfind('/') {
        Some(0) | None => String::from("/"),
        Some(idx) => uri_path[..idx].to_owned(),
    }
}

/// Parses RFC 9110 IMF-fixdate (`Sun, 06 Nov 1994 08:49:37 GMT`) into Unix timestamp seconds.
#[must_use]
pub fn parse_http_date(raw: &str) -> Option<i64> {
    let cleaned = raw.replace('-', " ");
    let tokens: Vec<&str> = cleaned
        .split(|c: char| c.is_ascii_whitespace() || c == ',')
        .filter(|s| !s.is_empty())
        .collect();
    if tokens.len() < 5 {
        return None;
    }
    // Expected: [DayName, DD, Mon, YYYY, HH:MM:SS, GMT]
    let day: i64 = tokens.get(1)?.parse().ok()?;
    let month: i64 = match tokens.get(2)?.to_ascii_lowercase().as_str() {
        "jan" => 1,
        "feb" => 2,
        "mar" => 3,
        "apr" => 4,
        "may" => 5,
        "jun" => 6,
        "jul" => 7,
        "aug" => 8,
        "sep" => 9,
        "oct" => 10,
        "nov" => 11,
        "dec" => 12,
        _ => return None,
    };
    let mut year: i64 = tokens.get(3)?.parse().ok()?;
    if year < 100 {
        year += if year >= 70 { 1900 } else { 2000 };
    }
    let mut hms = tokens.get(4)?.split(':');
    let hour: i64 = hms.next()?.parse().ok()?;
    let min: i64 = hms.next()?.parse().ok()?;
    let sec: i64 = hms.next()?.parse().ok()?;

    let days = days_from_civil(year, month, day);
    Some(days * 86_400 + hour * 3600 + min * 60 + sec)
}

/// Howard Hinnant's civil-to-days algorithm (exact proleptic Gregorian days since 1970-01-01).
const fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = y - if m <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}
