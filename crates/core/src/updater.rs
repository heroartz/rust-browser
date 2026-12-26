//! Lightweight SemVer comparison, GitHub Releases API response parsing,
//! Windows asset selection, and local update-check cache models.

use serde::{Deserialize, Serialize};
use std::cmp::Ordering;

/// Default automatic update check interval (4 hours) — paired with `ETag` / `304 Not Modified`
/// so periodic background checks consume zero GitHub API quota when no new release exists.
pub const DEFAULT_UPDATE_CHECK_INTERVAL_SECS: i64 = 4 * 60 * 60;

/// Parsed Semantic Version (`MAJOR.MINOR.PATCH[-PRERELEASE]`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SemVer {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub pre: Option<String>,
}

impl SemVer {
    /// Parses a SemVer string with optional leading `v` / `V` and optional `+build` metadata.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        let without_v = trimmed
            .strip_prefix('v')
            .or_else(|| trimmed.strip_prefix('V'))
            .unwrap_or(trimmed);
        let without_build = without_v.split('+').next().unwrap_or(without_v);
        let (core, pre) = match without_build.split_once('-') {
            Some((c, p)) if !p.is_empty() => (c, Some(p.to_owned())),
            _ => (without_build, None),
        };

        let mut parts = core.split('.');
        let major = parts.next()?.parse::<u64>().ok()?;
        let minor = parts.next()?.parse::<u64>().ok()?;
        let patch = parts.next()?.parse::<u64>().ok()?;
        if parts.next().is_some() {
            return None;
        }

        Some(Self {
            major,
            minor,
            patch,
            pre,
        })
    }
}

impl Ord for SemVer {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.patch)
            .cmp(&(other.major, other.minor, other.patch))
            .then_with(|| match (&self.pre, &other.pre) {
                (None, None) => Ordering::Equal,
                // Stable release > pre-release with the same major.minor.patch
                (None, Some(_)) => Ordering::Greater,
                (Some(_), None) => Ordering::Less,
                (Some(a), Some(b)) => compare_prerelease(a, b),
            })
    }
}

impl PartialOrd for SemVer {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

fn compare_prerelease(a: &str, b: &str) -> Ordering {
    for (pa, pb) in a.split('.').zip(b.split('.')) {
        let ord = match (pa.parse::<u64>(), pb.parse::<u64>()) {
            (Ok(na), Ok(nb)) => na.cmp(&nb),
            (Ok(_), Err(_)) => Ordering::Less,
            (Err(_), Ok(_)) => Ordering::Greater,
            (Err(_), Err(_)) => pa.cmp(pb),
        };
        if ord != Ordering::Equal {
            return ord;
        }
    }
    a.split('.').count().cmp(&b.split('.').count())
}

/// Extracts `(owner, repo)` from a GitHub repository URL (`Cargo.toml` `repository` field).
#[must_use]
pub fn parse_github_owner_repo(repo_url: &str) -> Option<(String, String)> {
    let trimmed = repo_url.trim().trim_end_matches('/');
    let without_scheme = trimmed
        .strip_prefix("https://github.com/")
        .or_else(|| trimmed.strip_prefix("http://github.com/"))
        .or_else(|| trimmed.strip_prefix("git@github.com:"))?;
    let mut parts = without_scheme.split('/');
    let owner = parts.next()?.trim();
    let repo_raw = parts.next()?.trim();
    let repo = repo_raw.strip_suffix(".git").unwrap_or(repo_raw);
    if owner.is_empty() || repo.is_empty() {
        return None;
    }
    Some((owner.to_owned(), repo.to_owned()))
}

/// Information about a newer available GitHub Release.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateReleaseInfo {
    pub version: String,
    pub tag_name: String,
    pub download_url: String,
    pub release_page_url: String,
    pub asset_name: Option<String>,
    pub is_installer: bool,
    /// URL to `SHA256SUMS.txt` when published alongside the release assets.
    #[serde(default)]
    pub sha256sums_url: Option<String>,
}

/// Locally persisted update-check cache stored in `velo.db`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateCache {
    pub last_checked_unix: i64,
    pub dismissed_version: Option<String>,
    pub latest_release: Option<UpdateReleaseInfo>,
    /// HTTP `ETag` returned by GitHub Releases API (`If-None-Match` -> `304 Not Modified`).
    #[serde(default)]
    pub etag: Option<String>,
}

impl UpdateCache {
    /// Returns `true` when enough time has elapsed since the previous check.
    #[must_use]
    pub const fn is_stale(&self, now_unix: i64, interval_secs: i64) -> bool {
        self.last_checked_unix <= 0
            || now_unix.saturating_sub(self.last_checked_unix) >= interval_secs
    }

    /// Returns the cached update ONLY if it is strictly newer than `current_version`
    /// and has not been dismissed by the user.
    #[must_use]
    pub fn active_update(&self, current_version: &str) -> Option<&UpdateReleaseInfo> {
        let release = self.latest_release.as_ref()?;
        if self
            .dismissed_version
            .as_deref()
            .is_some_and(|d| d == release.version)
        {
            return None;
        }
        let current = SemVer::parse(current_version)?;
        let latest = SemVer::parse(&release.version)?;
        (latest > current).then_some(release)
    }
}

/// Outcome of a GitHub Releases API check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateCheckOutcome {
    UpdateAvailable(UpdateReleaseInfo),
    UpToDate,
    /// HTTP `304 Not Modified` returned for a matching `If-None-Match` ETag (zero quota burn).
    NotModified,
    NoReleases,
    RateLimited,
    Failed(String),
}

#[derive(Debug, Deserialize)]
struct GithubReleasePayload {
    tag_name: String,
    html_url: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<GithubAssetPayload>,
}

#[derive(Debug, Deserialize)]
struct GithubAssetPayload {
    name: String,
    browser_download_url: String,
}

/// Parses an HTTP status + JSON body from `GET /repos/{owner}/{repo}/releases/latest`
/// and compares against `current_version` using SemVer.
#[must_use]
pub fn parse_github_release_response(
    status_code: u16,
    body: &str,
    current_version: &str,
) -> UpdateCheckOutcome {
    match status_code {
        304 => return UpdateCheckOutcome::NotModified,
        404 => return UpdateCheckOutcome::NoReleases,
        403 | 429 => return UpdateCheckOutcome::RateLimited,
        200 => {}
        other => return UpdateCheckOutcome::Failed(format!("HTTP {other}")),
    }

    let payload: GithubReleasePayload = match serde_json::from_str(body) {
        Ok(p) => p,
        Err(err) => return UpdateCheckOutcome::Failed(format!("Invalid JSON: {err}")),
    };

    if payload.draft || payload.prerelease {
        return UpdateCheckOutcome::UpToDate;
    }

    let Some(latest_ver) = SemVer::parse(&payload.tag_name) else {
        return UpdateCheckOutcome::Failed(format!(
            "Unparseable release tag: {}",
            payload.tag_name
        ));
    };
    let Some(current_ver) = SemVer::parse(current_version) else {
        return UpdateCheckOutcome::Failed(format!("Unparseable local version: {current_version}"));
    };

    if latest_ver <= current_ver {
        return UpdateCheckOutcome::UpToDate;
    }

    let normalized_version = payload
        .tag_name
        .trim()
        .strip_prefix('v')
        .or_else(|| payload.tag_name.trim().strip_prefix('V'))
        .unwrap_or(payload.tag_name.trim())
        .to_owned();

    let (download_url, asset_name, is_installer) =
        select_windows_asset(&payload.assets, &payload.html_url);

    let sha256sums_url = payload
        .assets
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case("SHA256SUMS.txt"))
        .map(|a| a.browser_download_url.clone());

    UpdateCheckOutcome::UpdateAvailable(UpdateReleaseInfo {
        version: normalized_version,
        tag_name: payload.tag_name,
        download_url,
        release_page_url: payload.html_url,
        asset_name,
        is_installer,
        sha256sums_url,
    })
}

/// Extracts the expected lowercase 64-char hex SHA-256 hash for `asset_name` from a
/// standard `SHA256SUMS.txt` file (`<hex>  <filename>`).
#[must_use]
pub fn parse_sha256_for_asset(sums_text: &str, asset_name: &str) -> Option<String> {
    let target = asset_name.trim();
    if target.is_empty() {
        return None;
    }
    for line in sums_text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let hash = parts.next()?;
        let file = parts.next()?.trim_start_matches('*');
        if file.eq_ignore_ascii_case(target)
            && hash.len() == 64
            && hash.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

/// Constant-time-style case-insensitive hex equality check for 64-char SHA-256 digests.
#[must_use]
pub fn verify_sha256_hex(actual_hex: &str, expected_hex: &str) -> bool {
    let a = actual_hex.trim();
    let e = expected_hex.trim();
    if a.len() != 64 || e.len() != 64 {
        return false;
    }
    let mut diff = 0_u8;
    for (ab, eb) in a.bytes().zip(e.bytes()) {
        diff |= ab.to_ascii_lowercase() ^ eb.to_ascii_lowercase();
    }
    diff == 0
}

/// Selects the preferred Windows download asset:
/// 1. Installer (`*-setup.exe` or `*installer*.exe`)
/// 2. Portable Windows x64 executable (`*-windows-x64.exe` or `*.exe`)
/// 3. Fallback to the GitHub Release `html_url` page.
fn has_exe_extension(name: &str) -> bool {
    std::path::Path::new(name)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
}

fn select_windows_asset(
    assets: &[GithubAssetPayload],
    fallback_html_url: &str,
) -> (String, Option<String>, bool) {
    if let Some(installer) = assets.iter().find(|a| {
        let lower = a.name.to_ascii_lowercase();
        has_exe_extension(&a.name) && (lower.contains("setup") || lower.contains("installer"))
    }) {
        return (
            installer.browser_download_url.clone(),
            Some(installer.name.clone()),
            true,
        );
    }

    if let Some(portable) = assets.iter().find(|a| {
        let lower = a.name.to_ascii_lowercase();
        has_exe_extension(&a.name) && lower.contains("windows")
    }) {
        return (
            portable.browser_download_url.clone(),
            Some(portable.name.clone()),
            false,
        );
    }

    if let Some(any_exe) = assets.iter().find(|a| has_exe_extension(&a.name)) {
        return (
            any_exe.browser_download_url.clone(),
            Some(any_exe.name.clone()),
            false,
        );
    }

    (fallback_html_url.to_owned(), None, false)
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn compares_semver_with_v_prefix_multi_digit_and_prerelease() {
        let v0_2_0 = SemVer::parse("v0.2.0").expect("v0.2.0");
        let v0_10_0 = SemVer::parse("v0.10.0").expect("v0.10.0");
        let v0_10_0_beta = SemVer::parse("0.10.0-beta.1").expect("beta");
        let v0_10_0_plain = SemVer::parse("0.10.0").expect("plain");

        assert!(
            v0_10_0 > v0_2_0,
            "multi-digit minor must compare numerically"
        );
        assert_eq!(v0_10_0, v0_10_0_plain);
        assert!(v0_10_0 > v0_10_0_beta, "stable release > prerelease");
        assert!(SemVer::parse("not-a-version").is_none());
    }

    #[test]
    fn parses_github_repository_urls() {
        assert_eq!(
            parse_github_owner_repo("https://github.com/heroartz/rust-browser"),
            Some((String::from("heroartz"), String::from("rust-browser")))
        );
        assert_eq!(
            parse_github_owner_repo("https://github.com/heroartz/rust-browser.git/"),
            Some((String::from("heroartz"), String::from("rust-browser")))
        );
        assert_eq!(parse_github_owner_repo("https://example.com/a/b"), None);
    }

    #[test]
    fn prefers_setup_installer_then_portable_then_html_url() {
        let body = r#"{
            "tag_name": "v0.12.0",
            "html_url": "https://github.com/heroartz/rust-browser/releases/tag/v0.12.0",
            "assets": [
                { "name": "SHA256SUMS.txt", "browser_download_url": "https://example.com/SHA256SUMS.txt" },
                { "name": "velo-v0.12.0-windows-x64.exe", "browser_download_url": "https://example.com/portable.exe" },
                { "name": "velo-v0.12.0-windows-x64-setup.exe", "browser_download_url": "https://example.com/setup.exe" }
            ]
        }"#;
        match parse_github_release_response(200, body, "0.2.9") {
            UpdateCheckOutcome::UpdateAvailable(info) => {
                assert_eq!(info.version, "0.12.0");
                assert_eq!(info.download_url, "https://example.com/setup.exe");
                assert!(info.is_installer);
            }
            other => panic!("expected UpdateAvailable, got {other:?}"),
        }

        // Fallback to html_url when no Windows .exe assets exist.
        let no_exe = r#"{
            "tag_name": "v0.2.0",
            "html_url": "https://github.com/heroartz/rust-browser/releases/tag/v0.2.0",
            "assets": [{ "name": "SHA256SUMS.txt", "browser_download_url": "https://example.com/sums" }]
        }"#;
        match parse_github_release_response(200, no_exe, "0.1.0") {
            UpdateCheckOutcome::UpdateAvailable(info) => {
                assert_eq!(
                    info.download_url,
                    "https://github.com/heroartz/rust-browser/releases/tag/v0.2.0"
                );
                assert!(!info.is_installer);
                assert!(info.asset_name.is_none());
            }
            other => panic!("expected fallback UpdateAvailable, got {other:?}"),
        }
    }

    #[test]
    fn handles_304_404_rate_limit_and_invalid_json_gracefully() {
        assert_eq!(
            parse_github_release_response(304, "", "1.1.0"),
            UpdateCheckOutcome::NotModified
        );
        assert_eq!(
            parse_github_release_response(404, "", "0.1.0"),
            UpdateCheckOutcome::NoReleases
        );
        assert_eq!(
            parse_github_release_response(403, "API rate limit exceeded", "0.1.0"),
            UpdateCheckOutcome::RateLimited
        );
        assert_eq!(
            parse_github_release_response(429, "Too many requests", "0.1.0"),
            UpdateCheckOutcome::RateLimited
        );
        assert!(matches!(
            parse_github_release_response(200, "{broken json", "0.1.0"),
            UpdateCheckOutcome::Failed(_)
        ));
    }

    #[test]
    fn cache_respects_dismissal_and_staleness() {
        let mut cache = UpdateCache {
            last_checked_unix: 1000,
            dismissed_version: None,
            etag: Some(String::from("W/\"abc123\"")),
            latest_release: Some(UpdateReleaseInfo {
                version: String::from("0.2.0"),
                tag_name: String::from("v0.2.0"),
                download_url: String::from("https://example.com/setup.exe"),
                release_page_url: String::from("https://example.com/release"),
                asset_name: Some(String::from("velo-v0.2.0-windows-x64-setup.exe")),
                is_installer: true,
                sha256sums_url: Some(String::from("https://example.com/SHA256SUMS.txt")),
            }),
        };
        assert!(!cache.is_stale(1000 + 3600, DEFAULT_UPDATE_CHECK_INTERVAL_SECS));
        assert!(cache.is_stale(
            1000 + DEFAULT_UPDATE_CHECK_INTERVAL_SECS,
            DEFAULT_UPDATE_CHECK_INTERVAL_SECS
        ));
        assert!(cache.active_update("0.1.0").is_some());
        assert!(cache.active_update("0.2.0").is_none());

        cache.dismissed_version = Some(String::from("0.2.0"));
        assert!(cache.active_update("0.1.0").is_none());
        // A newer release (0.3.0) automatically re-surfaces even though 0.2.0 was dismissed.
        cache.latest_release.as_mut().expect("rel").version = String::from("0.3.0");
        assert!(cache.active_update("0.1.0").is_some());
    }

    #[test]
    fn parses_and_verifies_sha256sums_manifest() {
        let sums = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef  velo-v1.0.0-windows-x64-setup.exe\n\
                    ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff  velo-v1.0.0-windows-x64.exe\n";
        let expected = parse_sha256_for_asset(sums, "velo-v1.0.0-windows-x64-setup.exe")
            .expect("should locate setup hash");
        assert!(verify_sha256_hex(
            "0123456789ABCDEF0123456789ABCDEF0123456789ABCDEF0123456789ABCDEF",
            &expected
        ));
        assert!(!verify_sha256_hex(
            "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff",
            &expected
        ));
        assert!(parse_sha256_for_asset(sums, "missing.exe").is_none());
    }
}
