//! Same-Origin Policy (SOP), registrable Site Keys (eTLD+1), COOP/COEP/CORP isolation
//! headers, Mixed Content enforcement, and W3C Subresource Integrity (SRI) verification.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64_STD;
use ring::digest::{SHA256, SHA384, SHA512, digest};
use std::fmt;
use std::net::IpAddr;
use thiserror::Error;
use velo_net::{Origin, ParsedUrl, Scheme};

/// Compact multi-label public suffixes for registrable site (eTLD+1) extraction
/// without embedding a massive external suffix database.
const MULTI_LABEL_PUBLIC_SUFFIXES: &[&str] = &[
    "co.uk", "org.uk", "gov.uk", "ac.uk", "com.tr", "org.tr", "gov.tr", "edu.tr", "net.tr",
    "com.au", "net.au", "org.au", "co.jp", "ne.jp", "or.jp", "com.br", "org.br", "co.kr", "com.cn",
    "co.in", "com.mx", "co.nz", "co.za",
];

/// Security principal representing either a network `(scheme, host, port)` tuple origin
/// or a unique opaque origin (e.g. `sandbox` iframe, `data:` URL, `about:blank` isolated).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum SecurityOrigin {
    Tuple(Origin),
    Opaque(u64),
}

impl SecurityOrigin {
    /// Parses a `http://` or `https://` URL string into a `Tuple` origin.
    pub fn from_url_str(raw: &str) -> Result<Self, PolicyViolation> {
        let parsed = ParsedUrl::parse(raw)
            .map_err(|e| PolicyViolation::InvalidOrigin(format!("{raw}: {e}")))?;
        Ok(Self::Tuple(parsed.origin()))
    }

    #[must_use]
    pub const fn from_origin(origin: Origin) -> Self {
        Self::Tuple(origin)
    }

    #[must_use]
    pub const fn opaque(nonce: u64) -> Self {
        Self::Opaque(nonce)
    }

    /// Strict RFC 6454 / HTML Same-Origin comparison (`Opaque` only equals itself).
    #[must_use]
    pub fn is_same_origin(&self, other: &Self) -> bool {
        self == other
    }

    /// Same-Site check comparing `(scheme, registrable_domain)` for tuple origins.
    #[must_use]
    pub fn is_same_site(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Tuple(_), Self::Tuple(_)) => self.site_key() == other.site_key(),
            (Self::Opaque(a), Self::Opaque(b)) => a == b,
            _ => false,
        }
    }

    /// Derives the canonical Site Isolation key (`scheme://eTLD+1` or `opaque:<nonce>`).
    #[must_use]
    pub fn site_key(&self) -> SiteKey {
        match self {
            Self::Opaque(nonce) => SiteKey::Opaque(*nonce),
            Self::Tuple(origin) => SiteKey::Registrable {
                scheme: origin.scheme,
                site: registrable_domain(&origin.host),
            },
        }
    }

    /// Returns `true` for potentially trustworthy origins (`https:`, `localhost`, loopback IP).
    #[must_use]
    pub fn is_potentially_trustworthy(&self) -> bool {
        match self {
            Self::Opaque(_) => false,
            Self::Tuple(o) => {
                if o.scheme.is_secure() {
                    return true;
                }
                let host = o.host.trim_matches(['[', ']']).to_ascii_lowercase();
                if host == "localhost" || host.ends_with(".localhost") {
                    return true;
                }
                host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
            }
        }
    }

    #[must_use]
    pub fn serialize(&self) -> String {
        match self {
            Self::Tuple(o) => o.serialize(),
            Self::Opaque(_) => String::from("null"),
        }
    }
}

/// Site Isolation grouping key (`scheme + eTLD+1` or unique opaque nonce).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum SiteKey {
    Registrable { scheme: Scheme, site: String },
    Opaque(u64),
}

impl fmt::Display for SiteKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Registrable { scheme, site } => write!(f, "{}://{site}", scheme.as_str()),
            Self::Opaque(nonce) => write!(f, "opaque:{nonce}"),
        }
    }
}

/// Computes the registrable domain (`eTLD+1`) for `host`, keeping IP addresses and `localhost` intact.
#[must_use]
pub fn registrable_domain(host: &str) -> String {
    let normalized = host.trim().trim_end_matches('.').to_ascii_lowercase();
    let bare = normalized.trim_matches(['[', ']']);
    if bare == "localhost" || bare.parse::<IpAddr>().is_ok() {
        return normalized;
    }

    let labels: Vec<&str> = normalized.split('.').filter(|s| !s.is_empty()).collect();
    if labels.len() <= 2 {
        return normalized;
    }

    let last_two = format!("{}.{}", labels[labels.len() - 2], labels[labels.len() - 1]);
    if MULTI_LABEL_PUBLIC_SUFFIXES.contains(&last_two.as_str()) && labels.len() >= 3 {
        return format!("{}.{last_two}", labels[labels.len() - 3]);
    }
    last_two
}

/// `Cross-Origin-Opener-Policy` (COOP) header values.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum CoopPolicy {
    #[default]
    UnsafeNone,
    SameOriginAllowPopups,
    SameOrigin,
}

impl CoopPolicy {
    #[must_use]
    pub fn parse_header(raw: Option<&str>) -> Self {
        let Some(val) = raw else {
            return Self::UnsafeNone;
        };
        let token = val.split(';').next().unwrap_or("").trim();
        if token.eq_ignore_ascii_case("same-origin") {
            Self::SameOrigin
        } else if token.eq_ignore_ascii_case("same-origin-allow-popups") {
            Self::SameOriginAllowPopups
        } else {
            Self::UnsafeNone
        }
    }
}

/// `Cross-Origin-Embedder-Policy` (COEP) header values.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum CoepPolicy {
    #[default]
    UnsafeNone,
    RequireCorp,
    Credentialless,
}

impl CoepPolicy {
    #[must_use]
    pub fn parse_header(raw: Option<&str>) -> Self {
        let Some(val) = raw else {
            return Self::UnsafeNone;
        };
        let token = val.split(';').next().unwrap_or("").trim();
        if token.eq_ignore_ascii_case("require-corp") {
            Self::RequireCorp
        } else if token.eq_ignore_ascii_case("credentialless") {
            Self::Credentialless
        } else {
            Self::UnsafeNone
        }
    }

    #[must_use]
    pub const fn enforces_corp(self) -> bool {
        matches!(self, Self::RequireCorp | Self::Credentialless)
    }
}

/// `Cross-Origin-Resource-Policy` (CORP) header values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CorpPolicy {
    SameOrigin,
    SameSite,
    CrossOrigin,
}

impl CorpPolicy {
    #[must_use]
    pub fn parse_header(raw: Option<&str>) -> Option<Self> {
        let token = raw?.trim();
        if token.eq_ignore_ascii_case("same-origin") {
            Some(Self::SameOrigin)
        } else if token.eq_ignore_ascii_case("same-site") {
            Some(Self::SameSite)
        } else if token.eq_ignore_ascii_case("cross-origin") {
            Some(Self::CrossOrigin)
        } else {
            None
        }
    }
}

/// Returns `true` when `COOP: same-origin` AND an isolating `COEP` (`require-corp`/`credentialless`)
/// are active, enabling `crossOriginIsolated` (`SharedArrayBuffer` / high-res timers).
#[must_use]
pub const fn is_cross_origin_isolated(coop: CoopPolicy, coep: CoepPolicy) -> bool {
    matches!(coop, CoopPolicy::SameOrigin) && coep.enforces_corp()
}

/// Result of evaluating COOP/COEP transitions across a navigation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BrowsingContextDecision {
    pub swap_browsing_context_group: bool,
    pub clear_opener: bool,
    pub target_cross_origin_isolated: bool,
}

/// Evaluates whether navigating from `(current_origin, current_coop, current_coep)` to
/// `(target_origin, target_coop, target_coep)` requires swapping Browsing Context Groups
/// (and severing `window.opener`) per HTML COOP/COEP isolation rules.
#[must_use]
pub fn evaluate_coop_coep_navigation(
    current_origin: &SecurityOrigin,
    current_coop: CoopPolicy,
    current_coep: CoepPolicy,
    target_origin: &SecurityOrigin,
    target_coop: CoopPolicy,
    target_coep: CoepPolicy,
) -> BrowsingContextDecision {
    let current_coi = is_cross_origin_isolated(current_coop, current_coep);
    let target_coi = is_cross_origin_isolated(target_coop, target_coep);
    let same_origin = current_origin.is_same_origin(target_origin);

    let swap = if current_coi != target_coi || current_coop != target_coop {
        true
    } else {
        match target_coop {
            CoopPolicy::UnsafeNone => false,
            CoopPolicy::SameOrigin | CoopPolicy::SameOriginAllowPopups => !same_origin,
        }
    };

    BrowsingContextDecision {
        swap_browsing_context_group: swap,
        clear_opener: swap,
        target_cross_origin_isolated: target_coi,
    }
}

/// Security policy violation error returned by SOP, CORP, OriginLock, or Mixed Content checks.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum PolicyViolation {
    #[error("invalid origin: {0}")]
    InvalidOrigin(String),
    #[error("Same-Origin Policy denied access from `{requester}` to `{target}`")]
    CrossOriginDenied { requester: String, target: String },
    #[error("CORP `{policy}` blocked resource `{resource}` for requester `{requester}`")]
    CorpBlocked {
        policy: &'static str,
        requester: String,
        resource: String,
    },
    #[error("COEP blocked cross-origin resource `{resource}` lacking `CORP: cross-origin` or CORS")]
    CoepBlocked { resource: String },
    #[error(
        "OriginLock violation on renderer {renderer_id}: locked to `{locked}`, attempted `{attempted}`"
    )]
    OriginLockViolation {
        renderer_id: u64,
        locked: String,
        attempted: String,
    },
    #[error("Mixed Content blocked insecure active subresource `{url}` in secure context")]
    MixedContentBlocked { url: String },
}

/// Enforces Same-Origin Policy (SOP) for DOM/Storage/Credential access.
pub fn check_same_origin(
    requester: &SecurityOrigin,
    target: &SecurityOrigin,
) -> Result<(), PolicyViolation> {
    if requester.is_same_origin(target) {
        Ok(())
    } else {
        Err(PolicyViolation::CrossOriginDenied {
            requester: requester.serialize(),
            target: target.serialize(),
        })
    }
}

/// Enforces `Cross-Origin-Resource-Policy` (CORP) and `Cross-Origin-Embedder-Policy` (COEP)
/// before a response body may enter a renderer process.
pub fn check_corp_and_coep(
    requester_origin: &SecurityOrigin,
    resource_origin: &SecurityOrigin,
    resource_corp: Option<CorpPolicy>,
    requester_coep: CoepPolicy,
    cors_approved: bool,
) -> Result<(), PolicyViolation> {
    if requester_origin.is_same_origin(resource_origin) {
        return Ok(());
    }

    match resource_corp {
        Some(CorpPolicy::SameOrigin) => {
            return Err(PolicyViolation::CorpBlocked {
                policy: "same-origin",
                requester: requester_origin.serialize(),
                resource: resource_origin.serialize(),
            });
        }
        Some(CorpPolicy::SameSite) => {
            if !requester_origin.is_same_site(resource_origin) {
                return Err(PolicyViolation::CorpBlocked {
                    policy: "same-site",
                    requester: requester_origin.serialize(),
                    resource: resource_origin.serialize(),
                });
            }
        }
        Some(CorpPolicy::CrossOrigin) => return Ok(()),
        None => {}
    }

    if requester_coep == CoepPolicy::RequireCorp && !cors_approved {
        return Err(PolicyViolation::CoepBlocked {
            resource: resource_origin.serialize(),
        });
    }

    Ok(())
}

/// Subresource classification for W3C Mixed Content enforcement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MixedContentKind {
    /// Scripts, stylesheets, iframes, fetch/XHR, WebSockets, fonts — strictly blocked.
    BlockableActive,
    /// Passive images, audio, video — auto-upgraded to HTTPS.
    OptionallyBlockable,
}

/// Decision returned by `check_mixed_content`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MixedContentDecision {
    Allow,
    UpgradeToHttps,
    Block,
}

/// Evaluates W3C Mixed Content rules for a subresource requested from `document_origin`.
#[must_use]
pub fn check_mixed_content(
    document_origin: &SecurityOrigin,
    subresource_url: &ParsedUrl,
    kind: MixedContentKind,
) -> MixedContentDecision {
    if !document_origin.is_potentially_trustworthy() {
        return MixedContentDecision::Allow;
    }
    let sub_origin = SecurityOrigin::from_origin(subresource_url.origin());
    if sub_origin.is_potentially_trustworthy() {
        return MixedContentDecision::Allow;
    }
    match kind {
        MixedContentKind::BlockableActive => MixedContentDecision::Block,
        MixedContentKind::OptionallyBlockable => MixedContentDecision::UpgradeToHttps,
    }
}

/// Subresource Integrity (SRI) verification errors.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum SriError {
    #[error("SRI digest mismatch for strongest algorithm `{algorithm}`")]
    DigestMismatch { algorithm: &'static str },
    #[error("SRI metadata contained no valid digest entries")]
    MalformedMetadata,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum SriAlgo {
    Sha256 = 1,
    Sha384 = 2,
    Sha512 = 3,
}

impl SriAlgo {
    const fn name(self) -> &'static str {
        match self {
            Self::Sha256 => "sha256",
            Self::Sha384 => "sha384",
            Self::Sha512 => "sha512",
        }
    }

    fn compute(self, data: &[u8]) -> Vec<u8> {
        match self {
            Self::Sha256 => digest(&SHA256, data).as_ref().to_vec(),
            Self::Sha384 => digest(&SHA384, data).as_ref().to_vec(),
            Self::Sha512 => digest(&SHA512, data).as_ref().to_vec(),
        }
    }
}

/// Verifies W3C Subresource Integrity (`integrity="sha256-... sha384-... sha512-..."`)
/// using constant-time digest comparison against the strongest supported hash algorithm present.
pub fn verify_sri(integrity_attr: &str, payload: &[u8]) -> Result<(), SriError> {
    let trimmed = integrity_attr.trim();
    if trimmed.is_empty() {
        return Ok(());
    }

    let mut parsed: Vec<(SriAlgo, Vec<u8>)> = Vec::new();
    let mut saw_any_token = false;

    for token in trimmed.split_ascii_whitespace() {
        saw_any_token = true;
        // Strip optional `?options` suffix per W3C SRI §3.2
        let core = token.split('?').next().unwrap_or(token);
        let Some((algo_str, b64_hash)) = core.split_once('-') else {
            continue;
        };
        let algo = if algo_str.eq_ignore_ascii_case("sha256") {
            SriAlgo::Sha256
        } else if algo_str.eq_ignore_ascii_case("sha384") {
            SriAlgo::Sha384
        } else if algo_str.eq_ignore_ascii_case("sha512") {
            SriAlgo::Sha512
        } else {
            continue;
        };
        if let Ok(decoded) = B64_STD.decode(b64_hash) {
            parsed.push((algo, decoded));
        }
    }

    if !saw_any_token {
        return Ok(());
    }
    let Some(strongest) = parsed.iter().map(|(a, _)| *a).max() else {
        return Err(SriError::MalformedMetadata);
    };

    let actual = strongest.compute(payload);
    let matched = parsed
        .iter()
        .filter(|(a, _)| *a == strongest)
        .any(|(_, expected)| ct_eq(&actual, expected));

    if matched {
        Ok(())
    } else {
        Err(SriError::DigestMismatch {
            algorithm: strongest.name(),
        })
    }
}

/// Constant-time slice equality for SRI hash verification.
fn ct_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut diff = 0_u8;
    for (&lhs, &rhs) in left.iter().zip(right.iter()) {
        diff |= lhs ^ rhs;
    }
    diff == 0
}

/// Computes an SRI token (`sha256-<base64>`) for test or manifest generation.
#[must_use]
pub fn compute_sri_sha256(payload: &[u8]) -> String {
    let hash = digest(&SHA256, payload);
    format!("sha256-{}", B64_STD.encode(hash.as_ref()))
}

/// Computes an SRI token (`sha384-<base64>`).
#[must_use]
pub fn compute_sri_sha384(payload: &[u8]) -> String {
    let hash = digest(&SHA384, payload);
    format!("sha384-{}", B64_STD.encode(hash.as_ref()))
}

/// Computes an SRI token (`sha512-<base64>`).
#[must_use]
pub fn compute_sri_sha512(payload: &[u8]) -> String {
    let hash = digest(&SHA512, payload);
    format!("sha512-{}", B64_STD.encode(hash.as_ref()))
}
