//! Bounded LRU HTTP RAM cache supporting `Cache-Control`, `ETag`/`If-None-Match`,
//! `Last-Modified`/`If-Modified-Since`, `Vary`, and `206 Partial Content` range segments.

use crate::cors::find_header_ci;
use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::{Duration, Instant};

const DEFAULT_MAX_BYTES: usize = 32 * 1024 * 1024; // 32 MB bounded RAM cache

#[derive(Debug, Clone)]
pub struct CachedResponse {
    pub key: String,
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub vary_headers: Vec<(String, String)>,
    pub stored_at: Instant,
    pub max_age: Option<Duration>,
    pub must_revalidate: bool,
    pub no_cache: bool,
}

impl CachedResponse {
    #[must_use]
    pub fn is_fresh(&self, now: Instant) -> bool {
        if self.no_cache {
            return false;
        }
        let Some(max_age) = self.max_age else {
            return false;
        };
        now.saturating_duration_since(self.stored_at) < max_age
    }
}

#[derive(Debug, Clone)]
pub enum CacheLookup {
    Fresh(CachedResponse),
    Stale(CachedResponse),
    Miss,
}

/// Thread-safe bounded LRU HTTP cache.
pub struct HttpCache {
    max_bytes: usize,
    inner: Mutex<CacheInner>,
}

#[derive(Default)]
struct CacheInner {
    entries: VecDeque<CachedResponse>,
    current_bytes: usize,
}

impl Default for HttpCache {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_BYTES)
    }
}

impl HttpCache {
    #[must_use]
    pub fn new(max_bytes: usize) -> Self {
        Self {
            max_bytes: max_bytes.max(64 * 1024),
            inner: Mutex::new(CacheInner::default()),
        }
    }

    /// Forgets every stored response.
    pub fn clear(&self) {
        if let Ok(mut inner) = self.inner.lock() {
            *inner = CacheInner::default();
        }
    }

    /// Looks up a GET response by URL key + optional range header.
    #[must_use]
    pub fn lookup(
        &self,
        url_key: &str,
        request_headers: &[(String, String)],
        range_key: Option<&str>,
    ) -> CacheLookup {
        let full_key = make_key(url_key, range_key);
        let Ok(mut guard) = self.inner.lock() else {
            return CacheLookup::Miss;
        };
        let Some(pos) = guard
            .entries
            .iter()
            .position(|e| e.key == full_key && vary_matches(&e.vary_headers, request_headers))
        else {
            return CacheLookup::Miss;
        };
        let Some(entry) = guard.entries.remove(pos) else {
            return CacheLookup::Miss;
        };
        let cloned = entry.clone();
        guard.entries.push_back(entry);

        if cloned.is_fresh(Instant::now()) {
            CacheLookup::Fresh(cloned)
        } else {
            CacheLookup::Stale(cloned)
        }
    }

    /// Stores a cacheable HTTP response (`200` or `206`), honoring `Cache-Control: no-store`.
    pub fn store(
        &self,
        url_key: &str,
        request_headers: &[(String, String)],
        range_key: Option<&str>,
        status: u16,
        headers: &[(String, String)],
        body: &[u8],
    ) {
        if status != 200 && status != 206 {
            return;
        }
        let cc = parse_cache_control(find_header_ci(headers, "cache-control"));
        if cc.no_store || body.len() > self.max_bytes / 2 {
            return;
        }
        let etag = find_header_ci(headers, "etag").map(str::to_owned);
        let last_modified = find_header_ci(headers, "last-modified").map(str::to_owned);
        if cc.max_age.is_none() && etag.is_none() && last_modified.is_none() {
            return;
        }

        let vary_headers = extract_vary_snapshot(headers, request_headers);
        let full_key = make_key(url_key, range_key);
        let entry = CachedResponse {
            key: full_key.clone(),
            status,
            headers: headers.to_vec(),
            body: body.to_vec(),
            etag,
            last_modified,
            vary_headers,
            stored_at: Instant::now(),
            max_age: cc.max_age,
            must_revalidate: cc.must_revalidate,
            no_cache: cc.no_cache,
        };

        if let Ok(mut guard) = self.inner.lock() {
            if let Some(pos) = guard.entries.iter().position(|e| e.key == full_key)
                && let Some(old) = guard.entries.remove(pos)
            {
                guard.current_bytes = guard.current_bytes.saturating_sub(old.body.len());
            }
            guard.current_bytes = guard.current_bytes.saturating_add(entry.body.len());
            guard.entries.push_back(entry);

            while guard.current_bytes > self.max_bytes {
                if let Some(evicted) = guard.entries.pop_front() {
                    guard.current_bytes = guard.current_bytes.saturating_sub(evicted.body.len());
                } else {
                    break;
                }
            }
        }
    }

    /// Refreshes metadata on an existing entry when the server returns `304 Not Modified`.
    pub fn refresh_on_304(
        &self,
        url_key: &str,
        range_key: Option<&str>,
        new_headers: &[(String, String)],
    ) -> Option<CachedResponse> {
        let full_key = make_key(url_key, range_key);
        let mut guard = self.inner.lock().ok()?;
        let pos = guard.entries.iter().position(|e| e.key == full_key)?;
        let mut entry = guard.entries.remove(pos)?;
        entry.stored_at = Instant::now();
        let cc = parse_cache_control(find_header_ci(new_headers, "cache-control"));
        if cc.max_age.is_some() {
            entry.max_age = cc.max_age;
        }
        entry.no_cache = cc.no_cache;
        if let Some(etag) = find_header_ci(new_headers, "etag") {
            entry.etag = Some(etag.to_owned());
        }
        if let Some(lm) = find_header_ci(new_headers, "last-modified") {
            entry.last_modified = Some(lm.to_owned());
        }
        let cloned = entry.clone();
        guard.entries.push_back(entry);
        Some(cloned)
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.inner.lock().map_or(0, |g| g.entries.len())
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[derive(Default)]
struct CacheControlDirectives {
    no_store: bool,
    no_cache: bool,
    must_revalidate: bool,
    max_age: Option<Duration>,
}

fn parse_cache_control(raw: Option<&str>) -> CacheControlDirectives {
    let mut out = CacheControlDirectives::default();
    let Some(val) = raw else {
        return out;
    };
    for part in val.split(',') {
        let trimmed = part.trim().to_ascii_lowercase();
        if trimmed == "no-store" {
            out.no_store = true;
        } else if trimmed == "no-cache" {
            out.no_cache = true;
        } else if trimmed == "must-revalidate" {
            out.must_revalidate = true;
        } else if let Some(secs_str) = trimmed.strip_prefix("max-age=")
            && let Ok(secs) = secs_str.trim_matches('"').parse::<u64>()
        {
            out.max_age = Some(Duration::from_secs(secs));
        }
    }
    out
}

fn make_key(url_key: &str, range_key: Option<&str>) -> String {
    match range_key {
        Some(r) => format!("{url_key}::range={r}"),
        None => url_key.to_owned(),
    }
}

fn extract_vary_snapshot(
    response_headers: &[(String, String)],
    request_headers: &[(String, String)],
) -> Vec<(String, String)> {
    let Some(vary) = find_header_ci(response_headers, "vary") else {
        return Vec::new();
    };
    vary.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "*")
        .map(|name| {
            let val = find_header_ci(request_headers, name)
                .unwrap_or("")
                .to_owned();
            (name.to_ascii_lowercase(), val)
        })
        .collect()
}

fn vary_matches(vary: &[(String, String)], request_headers: &[(String, String)]) -> bool {
    vary.iter()
        .all(|(k, expected)| find_header_ci(request_headers, k).unwrap_or("") == expected.as_str())
}
