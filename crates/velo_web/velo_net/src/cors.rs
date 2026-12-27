//! WHATWG Fetch CORS enforcement, Preflight `OPTIONS` checks, and `Sec-Fetch-*` metadata headers.

use crate::url::Origin;
use thiserror::Error;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RequestMode {
    #[default]
    Navigate,
    Cors,
    NoCors,
    SameOrigin,
}

impl RequestMode {
    #[must_use]
    pub const fn as_sec_fetch_mode(self) -> &'static str {
        match self {
            Self::Navigate => "navigate",
            Self::Cors => "cors",
            Self::NoCors => "no-cors",
            Self::SameOrigin => "same-origin",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CredentialsMode {
    Omit,
    #[default]
    SameOrigin,
    Include,
}

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum CorsError {
    #[error("CORS policy blocked request from `{origin}`: missing Access-Control-Allow-Origin")]
    MissingAllowOrigin { origin: String },
    #[error("CORS policy blocked request: origin `{origin}` does not match `{allowed}`")]
    OriginMismatch { origin: String, allowed: String },
    #[error("CORS policy blocked wildcard `*` with credentials=include")]
    WildcardWithCredentials,
    #[error("CORS policy blocked credentials=include: Access-Control-Allow-Credentials != true")]
    MissingAllowCredentials,
    #[error("CORS preflight failed with HTTP status {0}")]
    PreflightStatus(u16),
    #[error("CORS preflight rejected method `{0}`")]
    MethodNotAllowed(String),
    #[error("CORS preflight rejected request header `{0}`")]
    HeaderNotAllowed(String),
}

/// Computes the `Sec-Fetch-Site` value (`same-origin`, `same-site`, `cross-site`, `none`).
#[must_use]
pub fn compute_sec_fetch_site(initiator: Option<&Origin>, target: &Origin) -> &'static str {
    let Some(init) = initiator else {
        return "none";
    };
    if init == target {
        "same-origin"
    } else if init.is_same_site(target) {
        "same-site"
    } else {
        "cross-site"
    }
}

/// Returns `true` if `method` is a CORS-safelisted method (`GET`, `HEAD`, `POST`).
#[must_use]
pub fn is_cors_safelisted_method(method: &str) -> bool {
    matches!(
        method.to_ascii_uppercase().as_str(),
        "GET" | "HEAD" | "POST"
    )
}

/// Returns `true` if `(name, value)` is a CORS-safelisted request header per Fetch §2.2.2.
#[must_use]
pub fn is_cors_safelisted_header(name: &str, value: &str) -> bool {
    match name.to_ascii_lowercase().as_str() {
        "accept" | "accept-language" | "content-language" | "range" => true,
        "content-type" => {
            let mime = value
                .split(';')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            matches!(
                mime.as_str(),
                "application/x-www-form-urlencoded" | "multipart/form-data" | "text/plain"
            )
        }
        _ => false,
    }
}

/// Returns `true` if a cross-origin CORS request requires an `OPTIONS` preflight check.
#[must_use]
pub fn needs_preflight(method: &str, headers: &[(String, String)]) -> bool {
    if !is_cors_safelisted_method(method) {
        return true;
    }
    headers
        .iter()
        .any(|(k, v)| !is_cors_safelisted_header(k, v))
}

/// Collects sorted, deduplicated lowercase non-safelisted header names for
/// `Access-Control-Request-Headers`.
#[must_use]
pub fn non_safelisted_header_names(headers: &[(String, String)]) -> Vec<String> {
    let mut names: Vec<String> = headers
        .iter()
        .filter(|(k, v)| !is_cors_safelisted_header(k, v))
        .map(|(k, _)| k.to_ascii_lowercase())
        .collect();
    names.sort();
    names.dedup();
    names
}

/// Validates a CORS response against `request_origin` and `credentials`.
pub fn validate_cors_response(
    request_origin: &Origin,
    credentials: CredentialsMode,
    response_headers: &[(String, String)],
) -> Result<(), CorsError> {
    let origin_str = request_origin.serialize();
    let allow_origin =
        find_header_ci(response_headers, "access-control-allow-origin").ok_or_else(|| {
            CorsError::MissingAllowOrigin {
                origin: origin_str.clone(),
            }
        })?;

    let allow_origin = allow_origin.trim();
    if credentials == CredentialsMode::Include {
        if allow_origin == "*" {
            return Err(CorsError::WildcardWithCredentials);
        }
        if allow_origin != origin_str {
            return Err(CorsError::OriginMismatch {
                origin: origin_str,
                allowed: allow_origin.to_owned(),
            });
        }
        let allow_creds = find_header_ci(response_headers, "access-control-allow-credentials")
            .is_some_and(|v| v.trim() == "true");
        if !allow_creds {
            return Err(CorsError::MissingAllowCredentials);
        }
    } else if allow_origin != "*" && allow_origin != origin_str {
        return Err(CorsError::OriginMismatch {
            origin: origin_str,
            allowed: allow_origin.to_owned(),
        });
    }

    Ok(())
}

/// Validates a CORS preflight `OPTIONS` response.
pub fn validate_preflight_response(
    request_origin: &Origin,
    credentials: CredentialsMode,
    method: &str,
    requested_headers: &[String],
    status: u16,
    response_headers: &[(String, String)],
) -> Result<(), CorsError> {
    if !(200..=299).contains(&status) {
        return Err(CorsError::PreflightStatus(status));
    }
    validate_cors_response(request_origin, credentials, response_headers)?;

    let upper_method = method.to_ascii_uppercase();
    if !is_cors_safelisted_method(&upper_method) {
        let allowed_methods =
            find_header_ci(response_headers, "access-control-allow-methods").unwrap_or("");
        let method_ok = allowed_methods.split(',').any(|m| {
            let t = m.trim();
            (t == "*" && credentials != CredentialsMode::Include)
                || t.eq_ignore_ascii_case(&upper_method)
        });
        if !method_ok {
            return Err(CorsError::MethodNotAllowed(upper_method));
        }
    }

    if !requested_headers.is_empty() {
        let allowed_hdrs =
            find_header_ci(response_headers, "access-control-allow-headers").unwrap_or("");
        for req_h in requested_headers {
            let ok = allowed_hdrs.split(',').any(|h| {
                let t = h.trim();
                (t == "*" && credentials != CredentialsMode::Include)
                    || t.eq_ignore_ascii_case(req_h)
            });
            if !ok {
                return Err(CorsError::HeaderNotAllowed(req_h.clone()));
            }
        }
    }

    Ok(())
}

#[must_use]
pub fn find_header_ci<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}
