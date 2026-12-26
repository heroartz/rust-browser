//! Chrome Extension (Manifest V3 & WebView2-compatible MV2) domain model,
//! CRX3 / CRX2 header parser, safe pure-Rust ZIP extractor (zip-slip guarded),
//! Chrome Web Store URL/ID parser, and `manifest.json` (`_locales` `__MSG_` + action popup) loader.

use flate2::read::DeflateDecoder;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use thiserror::Error;

const MAX_ZIP_ENTRIES: usize = 2_000;
const MAX_UNPACKED_BYTES: u64 = 64 * 1024 * 1024;
const CHROMIUM_PROD_VERSION: &str = "131.0.6778.205";

#[derive(Debug, Error)]
pub enum ExtensionError {
    #[error("invalid CRX or ZIP archive: {0}")]
    InvalidArchive(String),
    #[error("unsafe path detected in extension archive: {0}")]
    ZipSlip(String),
    #[error("manifest.json missing or invalid: {0}")]
    InvalidManifest(String),
    #[error("unsupported ZIP compression method: {0}")]
    UnsupportedCompression(u16),
    #[error("extension package exceeds safety size/file limit")]
    SizeLimitExceeded,
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

pub type ExtensionResult<T> = Result<T, ExtensionError>;

/// Where an installed Chrome extension originated.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ExtensionInstallSource {
    ChromeWebStore { store_id: String },
    CrxFile,
    ZipFile,
    UnpackedFolder,
}

impl ExtensionInstallSource {
    #[must_use]
    pub const fn label(&self) -> &'static str {
        match self {
            Self::ChromeWebStore { .. } => "Chrome Web Store",
            Self::CrxFile => "CRX Package",
            Self::ZipFile => "ZIP Package",
            Self::UnpackedFolder => "Unpacked Folder",
        }
    }
}

/// Persisted metadata for an installed browser extension.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtensionRecord {
    /// Stable local identifier (Chrome Store 32-char ID or deterministic local slug).
    pub id: String,
    /// Actual runtime ID returned by WebView2 `ICoreWebView2BrowserExtension::Id()`
    /// used to open `chrome-extension://<runtime_id>/<popup_path>`.
    #[serde(default)]
    pub runtime_id: Option<String>,
    pub name: String,
    pub version: String,
    pub description: String,
    pub enabled: bool,
    pub pinned_to_toolbar: bool,
    pub allow_in_incognito: bool,
    pub install_source: ExtensionInstallSource,
    pub install_dir: PathBuf,
    pub popup_path: Option<String>,
    pub options_path: Option<String>,
    pub icon_path: Option<String>,
    #[serde(default)]
    pub permissions: Vec<String>,
    #[serde(default)]
    pub host_permissions: Vec<String>,
    #[serde(default)]
    pub runtime_warning: Option<String>,
}

impl ExtensionRecord {
    /// Resolves the `chrome-extension://<id>/<popup>` URL if this extension declares a popup.
    #[must_use]
    pub fn popup_url(&self) -> Option<String> {
        let popup = self.popup_path.as_deref()?.trim_start_matches('/');
        if popup.is_empty() {
            return None;
        }
        let ext_id = self.runtime_id.as_deref().unwrap_or(&self.id);
        Some(format!("chrome-extension://{ext_id}/{popup}"))
    }

    /// Resolves the `chrome-extension://<id>/<options>` URL if this extension declares an options page.
    #[must_use]
    pub fn options_url(&self) -> Option<String> {
        let opts = self.options_path.as_deref()?.trim_start_matches('/');
        if opts.is_empty() {
            return None;
        }
        let ext_id = self.runtime_id.as_deref().unwrap_or(&self.id);
        Some(format!("chrome-extension://{ext_id}/{opts}"))
    }

    /// Absolute filesystem path to the resolved extension icon if present on disk.
    #[must_use]
    pub fn resolved_icon_file(&self) -> Option<PathBuf> {
        let rel = self.icon_path.as_deref()?;
        let full = self.install_dir.join(rel);
        full.is_file().then_some(full)
    }
}

/// Parsed fields extracted from a Chrome extension's `manifest.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedManifest {
    pub manifest_version: u64,
    pub name: String,
    pub version: String,
    pub description: String,
    pub popup_path: Option<String>,
    pub options_path: Option<String>,
    pub icon_path: Option<String>,
    pub permissions: Vec<String>,
    pub host_permissions: Vec<String>,
}

/// Filters installed extensions for the active window mode:
/// - Normal window: all `enabled` extensions
/// - Incognito / Private window: ONLY `enabled && allow_in_incognito` extensions.
#[must_use]
pub fn filter_extensions_for_mode(
    extensions: &[ExtensionRecord],
    in_private: bool,
) -> Vec<&ExtensionRecord> {
    extensions
        .iter()
        .filter(|ext| ext.enabled && (!in_private || ext.allow_in_incognito))
        .collect()
}

/// Extracts a valid 32-character Chrome Web Store extension ID (`[a-p]{32}`) from either:
/// - a raw 32-char ID (`cjpalhdlnbpafiamejdnhcphjbkeiagm`)
/// - a Chrome Web Store URL (`https://chromewebstore.google.com/detail/.../<id>` or
///   `https://chrome.google.com/webstore/detail/.../<id>`).
#[must_use]
pub fn parse_chrome_web_store_id(input: &str) -> Option<String> {
    let trimmed = input.trim();
    if is_valid_chrome_ext_id(trimmed) {
        return Some(trimmed.to_ascii_lowercase());
    }

    let without_query = trimmed.split(['?', '#']).next().unwrap_or(trimmed);
    let lower = without_query.to_ascii_lowercase();
    let is_store_url = lower.contains("chromewebstore.google.com/")
        || lower.contains("chrome.google.com/webstore/");
    if !is_store_url {
        return None;
    }

    for seg in without_query.trim_end_matches('/').rsplit('/') {
        if is_valid_chrome_ext_id(seg) {
            return Some(seg.to_ascii_lowercase());
        }
    }
    None
}

/// Returns `true` when `s` is an exact 32-character Chrome extension ID (`a`..=`p`).
#[must_use]
pub fn is_valid_chrome_ext_id(s: &str) -> bool {
    s.len() == 32
        && s.bytes()
            .all(|b| matches!(b.to_ascii_lowercase(), b'a'..=b'p'))
}

/// Builds the official Chromium CRX3 download URL for a Chrome Web Store extension ID.
#[must_use]
pub fn chrome_web_store_crx_url(ext_id: &str) -> String {
    format!(
        "https://clients2.google.com/service/update2/crx?response=redirect&prodversion={CHROMIUM_PROD_VERSION}&acceptformat=crx2,crx3&x=id%3D{ext_id}%26uc"
    )
}

/// Strips a Chrome CRX3 or CRX2 header and returns the inner ZIP archive bytes.
/// Also accepts raw `.zip` archives starting with `PK\x03\x04`.
pub fn strip_crx_header(bytes: &[u8]) -> ExtensionResult<&[u8]> {
    if bytes.len() < 4 {
        return Err(ExtensionError::InvalidArchive(String::from(
            "file is shorter than 4 bytes",
        )));
    }
    if bytes.starts_with(b"PK\x03\x04") {
        return Ok(bytes);
    }
    if !bytes.starts_with(b"Cr24") {
        return Err(ExtensionError::InvalidArchive(String::from(
            "expected CRX (Cr24) or ZIP (PK) magic bytes",
        )));
    }
    if bytes.len() < 12 {
        return Err(ExtensionError::InvalidArchive(String::from(
            "truncated CRX header",
        )));
    }

    let version = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
    let zip_offset = match version {
        3 => {
            let header_size =
                u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]) as usize;
            12_usize.checked_add(header_size).ok_or_else(|| {
                ExtensionError::InvalidArchive(String::from("CRX3 header overflow"))
            })?
        }
        2 => {
            if bytes.len() < 16 {
                return Err(ExtensionError::InvalidArchive(String::from(
                    "truncated CRX2 header",
                )));
            }
            let pub_len = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]) as usize;
            let sig_len = u32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]) as usize;
            16_usize
                .checked_add(pub_len)
                .and_then(|n| n.checked_add(sig_len))
                .ok_or_else(|| {
                    ExtensionError::InvalidArchive(String::from("CRX2 header overflow"))
                })?
        }
        other => {
            return Err(ExtensionError::InvalidArchive(format!(
                "unsupported CRX version {other}"
            )));
        }
    };

    if zip_offset >= bytes.len() {
        return Err(ExtensionError::InvalidArchive(String::from(
            "CRX header size exceeds file length",
        )));
    }
    let payload = &bytes[zip_offset..];
    if !payload.starts_with(b"PK") {
        return Err(ExtensionError::InvalidArchive(String::from(
            "missing ZIP signature after CRX header",
        )));
    }
    Ok(payload)
}

/// Validates and normalizes a ZIP entry relative path, rejecting any zip-slip / traversal attempt.
pub fn sanitize_zip_entry_path(raw: &str) -> ExtensionResult<PathBuf> {
    if raw.is_empty() || raw.contains('\0') {
        return Err(ExtensionError::ZipSlip(raw.to_owned()));
    }
    let normalized = raw.replace('\\', "/");
    if normalized.starts_with('/') || normalized.starts_with("//") {
        return Err(ExtensionError::ZipSlip(raw.to_owned()));
    }
    // Reject Windows drive-letter prefixes like `C:...`
    if normalized.len() >= 2 && normalized.as_bytes()[1] == b':' {
        return Err(ExtensionError::ZipSlip(raw.to_owned()));
    }

    let mut clean = PathBuf::new();
    for comp in Path::new(&normalized).components() {
        match comp {
            Component::Normal(seg) => {
                let s = seg.to_string_lossy();
                if s.is_empty() || s.contains(':') {
                    return Err(ExtensionError::ZipSlip(raw.to_owned()));
                }
                clean.push(seg);
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(ExtensionError::ZipSlip(raw.to_owned()));
            }
        }
    }

    if clean.as_os_str().is_empty() {
        return Err(ExtensionError::ZipSlip(raw.to_owned()));
    }
    Ok(clean)
}

/// Safely extracts a ZIP archive (Stored method 0 and Deflate method 8) into `dest_dir`
/// with strict zip-slip protection, entry-count limit, and decompressed-size ceiling.
pub fn extract_zip_safely(zip_bytes: &[u8], dest_dir: &Path) -> ExtensionResult<usize> {
    let eocd_pos = find_eocd(zip_bytes).ok_or_else(|| {
        ExtensionError::InvalidArchive(String::from("missing ZIP End-of-Central-Directory"))
    })?;
    if eocd_pos + 22 > zip_bytes.len() {
        return Err(ExtensionError::InvalidArchive(String::from(
            "truncated EOCD",
        )));
    }

    let total_entries = read_u16_le(zip_bytes, eocd_pos + 10) as usize;
    let cd_size = read_u32_le(zip_bytes, eocd_pos + 12) as usize;
    let cd_offset = read_u32_le(zip_bytes, eocd_pos + 16) as usize;

    if total_entries > MAX_ZIP_ENTRIES {
        return Err(ExtensionError::SizeLimitExceeded);
    }
    if cd_offset
        .checked_add(cd_size)
        .is_none_or(|end| end > zip_bytes.len())
    {
        return Err(ExtensionError::InvalidArchive(String::from(
            "central directory out of bounds",
        )));
    }

    fs::create_dir_all(dest_dir)?;
    let mut cursor = cd_offset;
    let mut extracted_files = 0_usize;
    let mut total_unpacked = 0_u64;

    for _ in 0..total_entries {
        if cursor + 46 > zip_bytes.len() || &zip_bytes[cursor..cursor + 4] != b"PK\x01\x02" {
            return Err(ExtensionError::InvalidArchive(String::from(
                "invalid central directory header",
            )));
        }
        let method = read_u16_le(zip_bytes, cursor + 10);
        let compressed_size = read_u32_le(zip_bytes, cursor + 20) as usize;
        let uncompressed_size = u64::from(read_u32_le(zip_bytes, cursor + 24));
        let name_len = read_u16_le(zip_bytes, cursor + 28) as usize;
        let extra_len = read_u16_le(zip_bytes, cursor + 30) as usize;
        let comment_len = read_u16_le(zip_bytes, cursor + 32) as usize;
        let local_offset = read_u32_le(zip_bytes, cursor + 42) as usize;

        let name_start = cursor + 46;
        let name_end = name_start + name_len;
        if name_end > zip_bytes.len() {
            return Err(ExtensionError::InvalidArchive(String::from(
                "truncated entry filename",
            )));
        }
        let raw_name = String::from_utf8_lossy(&zip_bytes[name_start..name_end]).into_owned();
        cursor = name_end + extra_len + comment_len;

        if raw_name.ends_with('/') || raw_name.ends_with('\\') {
            if let Ok(rel) = sanitize_zip_entry_path(raw_name.trim_end_matches(['/', '\\'])) {
                fs::create_dir_all(dest_dir.join(rel))?;
            }
            continue;
        }

        let rel_path = sanitize_zip_entry_path(&raw_name)?;
        total_unpacked = total_unpacked.saturating_add(uncompressed_size);
        if total_unpacked > MAX_UNPACKED_BYTES {
            return Err(ExtensionError::SizeLimitExceeded);
        }

        // Read local file header to locate compressed data payload.
        if local_offset + 30 > zip_bytes.len()
            || &zip_bytes[local_offset..local_offset + 4] != b"PK\x03\x04"
        {
            return Err(ExtensionError::InvalidArchive(String::from(
                "invalid local file header",
            )));
        }
        let l_name_len = read_u16_le(zip_bytes, local_offset + 26) as usize;
        let l_extra_len = read_u16_le(zip_bytes, local_offset + 28) as usize;
        let data_start = local_offset + 30 + l_name_len + l_extra_len;
        let data_end = data_start
            .checked_add(compressed_size)
            .ok_or_else(|| ExtensionError::InvalidArchive(String::from("data length overflow")))?;
        if data_end > zip_bytes.len() {
            return Err(ExtensionError::InvalidArchive(String::from(
                "entry data out of bounds",
            )));
        }
        let payload = &zip_bytes[data_start..data_end];

        let target_path = dest_dir.join(rel_path);
        if let Some(parent) = target_path.parent() {
            fs::create_dir_all(parent)?;
        }

        let mut out_file = File::create(&target_path)?;
        match method {
            0 => {
                out_file.write_all(payload)?;
            }
            8 => {
                let mut decoder = DeflateDecoder::new(payload);
                let mut limited = (&mut decoder).take(MAX_UNPACKED_BYTES + 1);
                let mut buf = Vec::new();
                limited.read_to_end(&mut buf)?;
                if buf.len() as u64 > MAX_UNPACKED_BYTES {
                    return Err(ExtensionError::SizeLimitExceeded);
                }
                out_file.write_all(&buf)?;
            }
            other => return Err(ExtensionError::UnsupportedCompression(other)),
        }
        extracted_files += 1;
    }

    Ok(extracted_files)
}

/// Parses `manifest.json` from an extracted extension directory, resolving `__MSG_key__`
/// placeholders from `_locales/<lang>/messages.json` (`tr`, `en`, `en_US`, or `default_locale`).
pub fn parse_manifest_from_dir(ext_dir: &Path) -> ExtensionResult<ParsedManifest> {
    let manifest_path = ext_dir.join("manifest.json");
    let raw = fs::read_to_string(&manifest_path)
        .map_err(|e| ExtensionError::InvalidManifest(format!("cannot read manifest.json: {e}")))?;
    let json: Value = serde_json::from_str(raw.trim_start_matches('\u{feff}'))
        .map_err(|e| ExtensionError::InvalidManifest(format!("invalid JSON: {e}")))?;

    let default_locale = json
        .get("default_locale")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let messages = load_locale_messages(ext_dir, default_locale);

    parse_manifest_value(&json, &messages)
}

/// Pure `manifest.json` parser with optional localized messages map (also used in unit tests).
pub fn parse_manifest_value<S: std::hash::BuildHasher>(
    json: &Value,
    messages: &HashMap<String, String, S>,
) -> ExtensionResult<ParsedManifest> {
    let manifest_version = json
        .get("manifest_version")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    if manifest_version != 2 && manifest_version != 3 {
        return Err(ExtensionError::InvalidManifest(format!(
            "unsupported manifest_version {manifest_version} (expected 2 or 3)"
        )));
    }

    let raw_name = json
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ExtensionError::InvalidManifest(String::from("missing `name`")))?;
    let name = resolve_i18n_message(raw_name, messages);

    let version = json
        .get("version")
        .and_then(Value::as_str)
        .map_or("0.0.0", str::trim)
        .to_owned();

    let description = json
        .get("description")
        .and_then(Value::as_str)
        .map(|s| resolve_i18n_message(s.trim(), messages))
        .unwrap_or_default();

    let action_obj = json.get("action").or_else(|| json.get("browser_action"));
    let popup_path = action_obj
        .and_then(|a| a.get("default_popup"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    let action_icon = action_obj
        .and_then(|a| a.get("default_icon"))
        .and_then(pick_icon_from_value);
    let root_icon = json.get("icons").and_then(pick_icon_from_value);
    let icon_path = action_icon.or(root_icon);

    let options_path = json
        .get("options_page")
        .and_then(Value::as_str)
        .or_else(|| {
            json.get("options_ui")
                .and_then(|o| o.get("page"))
                .and_then(Value::as_str)
        })
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    let permissions = extract_string_array(json.get("permissions"));
    let host_permissions = extract_string_array(json.get("host_permissions"));

    Ok(ParsedManifest {
        manifest_version,
        name,
        version,
        description,
        popup_path,
        options_path,
        icon_path,
        permissions,
        host_permissions,
    })
}

/// Resolves Chrome `__MSG_key__` tokens using a case-insensitive messages table.
#[must_use]
pub fn resolve_i18n_message<S: std::hash::BuildHasher>(
    raw: &str,
    messages: &HashMap<String, String, S>,
) -> String {
    if !raw.contains("__MSG_") {
        return raw.to_owned();
    }
    let mut result = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(start) = rest.find("__MSG_") {
        result.push_str(&rest[..start]);
        let after_prefix = &rest[start + 6..];
        if let Some(end) = after_prefix.find("__") {
            let key = &after_prefix[..end];
            if let Some(val) = messages.get(&key.to_ascii_lowercase()) {
                result.push_str(val);
            } else {
                result.push_str("__MSG_");
                result.push_str(key);
                result.push_str("__");
            }
            rest = &after_prefix[end + 2..];
        } else {
            result.push_str(&rest[start..]);
            rest = "";
            break;
        }
    }
    result.push_str(rest);
    result
}

/// Copies an unpacked extension directory safely into `dest_dir` after validating `manifest.json`.
pub fn install_unpacked_extension(
    src_dir: &Path,
    extensions_root: &Path,
) -> ExtensionResult<ExtensionRecord> {
    let manifest = parse_manifest_from_dir(src_dir)?;
    let local_id = generate_local_extension_id(&manifest.name, &manifest.version);
    let dest_dir = extensions_root.join(&local_id);
    if dest_dir.exists() {
        let _ = fs::remove_dir_all(&dest_dir);
    }
    copy_dir_recursive(src_dir, &dest_dir, &mut 0, &mut 0)?;

    Ok(ExtensionRecord {
        id: local_id,
        runtime_id: None,
        name: manifest.name,
        version: manifest.version,
        description: manifest.description,
        enabled: true,
        pinned_to_toolbar: true,
        allow_in_incognito: false,
        install_source: ExtensionInstallSource::UnpackedFolder,
        install_dir: dest_dir,
        popup_path: manifest.popup_path,
        options_path: manifest.options_path,
        icon_path: manifest.icon_path,
        permissions: manifest.permissions,
        host_permissions: manifest.host_permissions,
        runtime_warning: None,
    })
}

/// Unpacks CRX3/CRX2/ZIP bytes into `extensions_root/<id>/`, parses `manifest.json`, and
/// returns a ready-to-register `ExtensionRecord`.
pub fn install_extension_from_archive_bytes(
    archive_bytes: &[u8],
    extensions_root: &Path,
    preferred_id: Option<&str>,
    source: ExtensionInstallSource,
) -> ExtensionResult<ExtensionRecord> {
    let zip_bytes = strip_crx_header(archive_bytes)?;
    let staging = extensions_root.join(format!(
        "_staging_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos())
    ));
    if let Err(err) = extract_zip_safely(zip_bytes, &staging) {
        let _ = fs::remove_dir_all(&staging);
        return Err(err);
    }

    // Handle ZIPs that wrap all extension files in a single top-level folder.
    let manifest_root = if staging.join("manifest.json").is_file() {
        staging.clone()
    } else if let Some(nested) = find_single_nested_manifest_dir(&staging) {
        nested
    } else {
        let _ = fs::remove_dir_all(&staging);
        return Err(ExtensionError::InvalidManifest(String::from(
            "manifest.json not found in archive root",
        )));
    };

    let manifest = match parse_manifest_from_dir(&manifest_root) {
        Ok(m) => m,
        Err(err) => {
            let _ = fs::remove_dir_all(&staging);
            return Err(err);
        }
    };

    let ext_id = preferred_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map_or_else(
            || generate_local_extension_id(&manifest.name, &manifest.version),
            ToOwned::to_owned,
        );
    let final_dir = extensions_root.join(&ext_id);
    if final_dir.exists() {
        let _ = fs::remove_dir_all(&final_dir);
    }

    if manifest_root == staging {
        fs::rename(&staging, &final_dir)?;
    } else {
        copy_dir_recursive(&manifest_root, &final_dir, &mut 0, &mut 0)?;
        let _ = fs::remove_dir_all(&staging);
    }

    Ok(ExtensionRecord {
        id: ext_id,
        runtime_id: None,
        name: manifest.name,
        version: manifest.version,
        description: manifest.description,
        enabled: true,
        pinned_to_toolbar: true,
        allow_in_incognito: false,
        install_source: source,
        install_dir: final_dir,
        popup_path: manifest.popup_path,
        options_path: manifest.options_path,
        icon_path: manifest.icon_path,
        permissions: manifest.permissions,
        host_permissions: manifest.host_permissions,
        runtime_warning: None,
    })
}

fn find_single_nested_manifest_dir(dir: &Path) -> Option<PathBuf> {
    let mut subdirs = Vec::new();
    for entry in fs::read_dir(dir).ok()?.flatten() {
        let p = entry.path();
        if p.is_dir() {
            subdirs.push(p);
        }
    }
    if subdirs.len() == 1 && subdirs[0].join("manifest.json").is_file() {
        Some(subdirs.remove(0))
    } else {
        None
    }
}

fn generate_local_extension_id(name: &str, version: &str) -> String {
    let slug: String = name
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .take(18)
        .collect::<String>()
        .to_ascii_lowercase();
    let v_slug: String = version
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .take(8)
        .collect();
    let base = if slug.is_empty() {
        String::from("ext")
    } else {
        slug
    };
    if v_slug.is_empty() {
        format!("local-{base}")
    } else {
        format!("local-{base}-{v_slug}")
    }
}

fn copy_dir_recursive(
    src: &Path,
    dst: &Path,
    file_count: &mut usize,
    total_bytes: &mut u64,
) -> ExtensionResult<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let path = entry.path();
        let target = dst.join(entry.file_name());
        if path.is_dir() {
            copy_dir_recursive(&path, &target, file_count, total_bytes)?;
        } else if path.is_file() {
            *file_count += 1;
            let len = entry.metadata()?.len();
            *total_bytes = total_bytes.saturating_add(len);
            if *file_count > MAX_ZIP_ENTRIES || *total_bytes > MAX_UNPACKED_BYTES {
                return Err(ExtensionError::SizeLimitExceeded);
            }
            fs::copy(&path, &target)?;
        }
    }
    Ok(())
}

fn load_locale_messages(ext_dir: &Path, default_locale: Option<&str>) -> HashMap<String, String> {
    let mut candidates = Vec::new();
    candidates.push("tr");
    candidates.push("en");
    candidates.push("en_US");
    if let Some(def) = default_locale {
        candidates.push(def);
    }

    for loc in candidates {
        let path = ext_dir.join("_locales").join(loc).join("messages.json");
        if let Ok(raw) = fs::read_to_string(&path)
            && let Ok(Value::Object(map)) = serde_json::from_str(raw.trim_start_matches('\u{feff}'))
        {
            let mut out = HashMap::with_capacity(map.len());
            for (k, v) in map {
                if let Some(msg) = v.get("message").and_then(Value::as_str) {
                    out.insert(k.to_ascii_lowercase(), msg.to_owned());
                }
            }
            if !out.is_empty() {
                return out;
            }
        }
    }
    HashMap::new()
}

fn pick_icon_from_value(val: &Value) -> Option<String> {
    match val {
        Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_owned()),
        Value::Object(map) => {
            for preferred in ["48", "32", "64", "128", "16"] {
                if let Some(s) = map.get(preferred).and_then(Value::as_str)
                    && !s.trim().is_empty()
                {
                    return Some(s.trim().to_owned());
                }
            }
            map.values()
                .find_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
        }
        _ => None,
    }
}

fn extract_string_array(val: Option<&Value>) -> Vec<String> {
    val.and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn find_eocd(bytes: &[u8]) -> Option<usize> {
    if bytes.len() < 22 {
        return None;
    }
    let min_pos = bytes.len().saturating_sub(22 + 65_535);
    let mut i = bytes.len() - 22;
    loop {
        if &bytes[i..i + 4] == b"PK\x05\x06" {
            return Some(i);
        }
        if i == min_pos {
            return None;
        }
        i -= 1;
    }
}

const fn read_u16_le(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([bytes[offset], bytes[offset + 1]])
}

const fn read_u32_le(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
    ])
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;

    fn build_minimal_stored_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut cd = Vec::new();
        for (name, data) in entries {
            let local_off = out.len() as u32;
            let name_b = name.as_bytes();
            let len = data.len() as u32;
            // Local file header
            out.extend_from_slice(b"PK\x03\x04");
            out.extend_from_slice(&20_u16.to_le_bytes()); // version
            out.extend_from_slice(&0_u16.to_le_bytes()); // flags
            out.extend_from_slice(&0_u16.to_le_bytes()); // method 0 = stored
            out.extend_from_slice(&0_u32.to_le_bytes()); // time/date
            out.extend_from_slice(&0_u32.to_le_bytes()); // crc
            out.extend_from_slice(&len.to_le_bytes()); // comp size
            out.extend_from_slice(&len.to_le_bytes()); // uncomp size
            out.extend_from_slice(&(name_b.len() as u16).to_le_bytes());
            out.extend_from_slice(&0_u16.to_le_bytes()); // extra len
            out.extend_from_slice(name_b);
            out.extend_from_slice(data);

            // Central directory header
            cd.extend_from_slice(b"PK\x01\x02");
            cd.extend_from_slice(&20_u16.to_le_bytes());
            cd.extend_from_slice(&20_u16.to_le_bytes());
            cd.extend_from_slice(&0_u16.to_le_bytes());
            cd.extend_from_slice(&0_u16.to_le_bytes());
            cd.extend_from_slice(&0_u32.to_le_bytes());
            cd.extend_from_slice(&0_u32.to_le_bytes());
            cd.extend_from_slice(&len.to_le_bytes());
            cd.extend_from_slice(&len.to_le_bytes());
            cd.extend_from_slice(&(name_b.len() as u16).to_le_bytes());
            cd.extend_from_slice(&0_u16.to_le_bytes());
            cd.extend_from_slice(&0_u16.to_le_bytes());
            cd.extend_from_slice(&0_u16.to_le_bytes());
            cd.extend_from_slice(&0_u16.to_le_bytes());
            cd.extend_from_slice(&0_u32.to_le_bytes());
            cd.extend_from_slice(&local_off.to_le_bytes());
            cd.extend_from_slice(name_b);
        }
        let cd_off = out.len() as u32;
        let cd_size = cd.len() as u32;
        out.extend_from_slice(&cd);
        // EOCD
        out.extend_from_slice(b"PK\x05\x06");
        out.extend_from_slice(&0_u16.to_le_bytes());
        out.extend_from_slice(&0_u16.to_le_bytes());
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&cd_size.to_le_bytes());
        out.extend_from_slice(&cd_off.to_le_bytes());
        out.extend_from_slice(&0_u16.to_le_bytes());
        out
    }

    #[test]
    fn parses_crx3_and_crx2_headers_and_extracts_zip_payload() {
        let zip = build_minimal_stored_zip(&[(
            "manifest.json",
            br#"{"manifest_version":3,"name":"Demo","version":"1.0"}"#,
        )]);

        // CRX3 wrapper
        let mut crx3 = Vec::new();
        crx3.extend_from_slice(b"Cr24");
        crx3.extend_from_slice(&3_u32.to_le_bytes());
        crx3.extend_from_slice(&6_u32.to_le_bytes());
        crx3.extend_from_slice(&[0xAA; 6]);
        crx3.extend_from_slice(&zip);
        assert_eq!(strip_crx_header(&crx3).expect("crx3"), zip.as_slice());

        // CRX2 wrapper
        let mut crx2 = Vec::new();
        crx2.extend_from_slice(b"Cr24");
        crx2.extend_from_slice(&2_u32.to_le_bytes());
        crx2.extend_from_slice(&4_u32.to_le_bytes());
        crx2.extend_from_slice(&5_u32.to_le_bytes());
        crx2.extend_from_slice(&[0x11; 4]);
        crx2.extend_from_slice(&[0x22; 5]);
        crx2.extend_from_slice(&zip);
        assert_eq!(strip_crx_header(&crx2).expect("crx2"), zip.as_slice());
    }

    #[test]
    fn rejects_zip_slip_traversal_paths() {
        assert!(sanitize_zip_entry_path("../evil.exe").is_err());
        assert!(sanitize_zip_entry_path("sub/../../evil.dll").is_err());
        assert!(sanitize_zip_entry_path("/etc/passwd").is_err());
        assert!(sanitize_zip_entry_path("C:\\Windows\\system.ini").is_err());
        assert!(sanitize_zip_entry_path("popup/index.html").is_ok());

        let malicious_zip = build_minimal_stored_zip(&[("../escape.txt", b"boom")]);
        let dst = std::env::temp_dir().join(format!("velo_zipslip_{}", std::process::id()));
        let res = extract_zip_safely(&malicious_zip, &dst);
        let _ = fs::remove_dir_all(&dst);
        assert!(matches!(res, Err(ExtensionError::ZipSlip(_))));
    }

    #[test]
    fn parses_chrome_web_store_urls_and_extension_ids() {
        let id = "cjpalhdlnbpafiamejdnhcphjbkeiagm";
        assert_eq!(parse_chrome_web_store_id(id), Some(id.to_owned()));
        assert_eq!(
            parse_chrome_web_store_id(
                "https://chromewebstore.google.com/detail/ublock-origin/cjpalhdlnbpafiamejdnhcphjbkeiagm?hl=tr"
            ),
            Some(id.to_owned())
        );
        assert_eq!(
            parse_chrome_web_store_id(
                "https://chrome.google.com/webstore/detail/dark-reader/eimadpbcbfnmbkopoojfekhnkhdbieeh"
            ),
            Some(String::from("eimadpbcbfnmbkopoojfekhnkhdbieeh"))
        );
        assert_eq!(
            parse_chrome_web_store_id("https://example.com/not-cws"),
            None
        );
        assert!(chrome_web_store_crx_url(id).contains("acceptformat=crx2,crx3"));
    }

    #[test]
    fn parses_manifest_with_i18n_messages_and_action_popup() {
        let manifest_json: Value = serde_json::from_str(
            r#"{
                "manifest_version": 3,
                "name": "__MSG_extName__",
                "version": "2.4.1",
                "description": "__MSG_extDesc__",
                "action": {
                    "default_popup": "popup.html",
                    "default_icon": { "16": "icons/16.png", "48": "icons/48.png" }
                },
                "options_ui": { "page": "options.html" },
                "permissions": ["storage", "activeTab"],
                "host_permissions": ["<all_urls>"]
            }"#,
        )
        .expect("json");

        let mut msgs = HashMap::new();
        msgs.insert(String::from("extname"), String::from("Dark Reader"));
        msgs.insert(
            String::from("extdesc"),
            String::from("Dark mode for every website"),
        );

        let parsed = parse_manifest_value(&manifest_json, &msgs).expect("manifest");
        assert_eq!(parsed.name, "Dark Reader");
        assert_eq!(parsed.description, "Dark mode for every website");
        assert_eq!(parsed.popup_path.as_deref(), Some("popup.html"));
        assert_eq!(parsed.icon_path.as_deref(), Some("icons/48.png"));
        assert_eq!(parsed.options_path.as_deref(), Some("options.html"));
        assert_eq!(parsed.permissions, vec!["storage", "activeTab"]);
    }

    #[test]
    fn filters_extensions_by_enabled_and_incognito_permission() {
        let mk = |id: &str, enabled: bool, incog: bool| ExtensionRecord {
            id: id.to_owned(),
            runtime_id: None,
            name: id.to_owned(),
            version: String::from("1.0"),
            description: String::new(),
            enabled,
            pinned_to_toolbar: true,
            allow_in_incognito: incog,
            install_source: ExtensionInstallSource::CrxFile,
            install_dir: PathBuf::from("ext"),
            popup_path: None,
            options_path: None,
            icon_path: None,
            permissions: Vec::new(),
            host_permissions: Vec::new(),
            runtime_warning: None,
        };
        let list = vec![
            mk("normal_only", true, false),
            mk("both", true, true),
            mk("disabled_incog", false, true),
        ];
        assert_eq!(filter_extensions_for_mode(&list, false).len(), 2);
        let incog = filter_extensions_for_mode(&list, true);
        assert_eq!(incog.len(), 1);
        assert_eq!(incog[0].id, "both");
    }
}
