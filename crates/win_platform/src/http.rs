//! Lightweight, zero-extra-crate Windows-native HTTPS GET client built directly on
//! `WinHTTP` (`winhttp.dll`) with OS TLS 1.3, automatic Windows proxy support, and
//! strict timeouts (for background GitHub Releases update checks).

use std::ffi::c_void;
use std::fs::File;
use std::io::Write;
use std::mem::size_of;
use std::path::Path;
use windows::Win32::Networking::WinHttp::{
    INTERNET_DEFAULT_HTTPS_PORT, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_ADDREQ_FLAG_ADD,
    WINHTTP_ADDREQ_FLAG_REPLACE, WINHTTP_FLAG_SECURE, WINHTTP_QUERY_FLAG_NUMBER,
    WINHTTP_QUERY_STATUS_CODE, WinHttpAddRequestHeaders, WinHttpCloseHandle, WinHttpConnect,
    WinHttpOpen, WinHttpOpenRequest, WinHttpQueryDataAvailable, WinHttpQueryHeaders,
    WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetTimeouts,
};
use windows_core::{HSTRING, PCWSTR};

const MAX_RESPONSE_BYTES: usize = 512 * 1024;
const MAX_DOWNLOAD_BYTES: u64 = 128 * 1024 * 1024;

struct WinHttpHandle(*mut c_void);

impl Drop for WinHttpHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: Handle was returned by a WinHttp* constructor and is closed once.
            unsafe {
                let _ = WinHttpCloseHandle(self.0);
            }
        }
    }
}

/// Performs a lightweight HTTPS `GET` to `https://<host><path>` using native Windows WinHTTP.
/// Returns `(http_status_code, utf8_body)` with a strict timeout and 512 KB cap.
pub fn https_get_json(
    host: &str,
    path: &str,
    user_agent: &str,
    timeout_ms: i32,
) -> Result<(u16, String), String> {
    let ua_w = HSTRING::from(user_agent);
    let host_w = HSTRING::from(host);
    let path_w = HSTRING::from(path);
    let verb_w = HSTRING::from("GET");
    let headers_wide: Vec<u16> =
        "Accept: application/vnd.github+json\r\nX-GitHub-Api-Version: 2022-11-28\r\n"
            .encode_utf16()
            .collect();

    // SAFETY: All HSTRING pointers remain valid for the duration of each WinHTTP call,
    // and every non-null handle is wrapped in `WinHttpHandle` for RAII cleanup.
    unsafe {
        let session_raw = WinHttpOpen(
            PCWSTR(ua_w.as_ptr()),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        );
        if session_raw.is_null() {
            return Err(String::from("WinHttpOpen failed"));
        }
        let session = WinHttpHandle(session_raw);

        let _ = WinHttpSetTimeouts(session.0, timeout_ms, timeout_ms, timeout_ms, timeout_ms);

        let connect_raw = WinHttpConnect(
            session.0,
            PCWSTR(host_w.as_ptr()),
            INTERNET_DEFAULT_HTTPS_PORT,
            0,
        );
        if connect_raw.is_null() {
            return Err(String::from("WinHttpConnect failed"));
        }
        let connect = WinHttpHandle(connect_raw);

        let request_raw = WinHttpOpenRequest(
            connect.0,
            PCWSTR(verb_w.as_ptr()),
            PCWSTR(path_w.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            WINHTTP_FLAG_SECURE,
        );
        if request_raw.is_null() {
            return Err(String::from("WinHttpOpenRequest failed"));
        }
        let request = WinHttpHandle(request_raw);

        let _ = WinHttpAddRequestHeaders(
            request.0,
            &headers_wide,
            WINHTTP_ADDREQ_FLAG_ADD | WINHTTP_ADDREQ_FLAG_REPLACE,
        );

        WinHttpSendRequest(request.0, None, None, 0, 0, 0)
            .map_err(|e| format!("WinHttpSendRequest failed: {e}"))?;

        WinHttpReceiveResponse(request.0, std::ptr::null_mut())
            .map_err(|e| format!("WinHttpReceiveResponse failed: {e}"))?;

        let mut status_code: u32 = 0;
        let mut status_size: u32 = size_of::<u32>() as u32;
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some((&raw mut status_code).cast::<c_void>()),
            &raw mut status_size,
            std::ptr::null_mut(),
        )
        .map_err(|e| format!("WinHttpQueryHeaders failed: {e}"))?;

        let mut body = Vec::new();
        loop {
            let mut avail: u32 = 0;
            if WinHttpQueryDataAvailable(request.0, &raw mut avail).is_err() || avail == 0 {
                break;
            }
            let to_read = (avail as usize).min(MAX_RESPONSE_BYTES.saturating_sub(body.len()));
            if to_read == 0 {
                break;
            }
            let start = body.len();
            body.resize(start + to_read, 0);
            let mut read: u32 = 0;
            if WinHttpReadData(
                request.0,
                body[start..].as_mut_ptr().cast::<c_void>(),
                to_read as u32,
                &raw mut read,
            )
            .is_err()
            {
                break;
            }
            body.truncate(start + read as usize);
            if read == 0 || body.len() >= MAX_RESPONSE_BYTES {
                break;
            }
        }

        let text = String::from_utf8_lossy(&body).into_owned();
        Ok((status_code as u16, text))
    }
}

fn split_https_url(url: &str) -> Result<(&str, &str), String> {
    let rest = url
        .trim()
        .strip_prefix("https://")
        .ok_or_else(|| String::from("Only HTTPS URLs are permitted for update downloads"))?;
    match rest.find('/') {
        Some(idx) => {
            let host = &rest[..idx];
            let path = &rest[idx..];
            if host.is_empty() {
                Err(String::from("Empty HTTPS host"))
            } else {
                Ok((host, path))
            }
        }
        None if !rest.is_empty() => Ok((rest, "/")),
        None => Err(String::from("Invalid HTTPS URL")),
    }
}

/// Downloads a small HTTPS text file (such as `SHA256SUMS.txt`) from any `https://` URL.
pub fn https_get_url_text(
    url: &str,
    user_agent: &str,
    timeout_ms: i32,
) -> Result<(u16, String), String> {
    let (host, path) = split_https_url(url)?;
    https_get_json(host, path, user_agent, timeout_ms)
}

/// Streams a binary file from an `https://` URL directly to `dest_path` using WinHTTP
/// (automatically follows HTTPS redirects such as GitHub Releases -> CDN, enforces TLS & 128 MB cap).
pub fn https_download_to_file(
    url: &str,
    dest_path: &Path,
    user_agent: &str,
    timeout_ms: i32,
) -> Result<u64, String> {
    let (host, path) = split_https_url(url)?;
    let ua_w = HSTRING::from(user_agent);
    let host_w = HSTRING::from(host);
    let path_w = HSTRING::from(path);
    let verb_w = HSTRING::from("GET");

    // SAFETY: All HSTRINGs remain alive during WinHTTP calls; handles are RAII-wrapped.
    unsafe {
        let session_raw = WinHttpOpen(
            PCWSTR(ua_w.as_ptr()),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        );
        if session_raw.is_null() {
            return Err(String::from("WinHttpOpen failed"));
        }
        let session = WinHttpHandle(session_raw);
        let _ = WinHttpSetTimeouts(session.0, timeout_ms, timeout_ms, timeout_ms, timeout_ms);

        let connect_raw = WinHttpConnect(
            session.0,
            PCWSTR(host_w.as_ptr()),
            INTERNET_DEFAULT_HTTPS_PORT,
            0,
        );
        if connect_raw.is_null() {
            return Err(String::from("WinHttpConnect failed"));
        }
        let connect = WinHttpHandle(connect_raw);

        let request_raw = WinHttpOpenRequest(
            connect.0,
            PCWSTR(verb_w.as_ptr()),
            PCWSTR(path_w.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            WINHTTP_FLAG_SECURE,
        );
        if request_raw.is_null() {
            return Err(String::from("WinHttpOpenRequest failed"));
        }
        let request = WinHttpHandle(request_raw);

        WinHttpSendRequest(request.0, None, None, 0, 0, 0)
            .map_err(|e| format!("WinHttpSendRequest failed: {e}"))?;

        WinHttpReceiveResponse(request.0, std::ptr::null_mut())
            .map_err(|e| format!("WinHttpReceiveResponse failed: {e}"))?;

        let mut status_code: u32 = 0;
        let mut status_size: u32 = size_of::<u32>() as u32;
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some((&raw mut status_code).cast::<c_void>()),
            &raw mut status_size,
            std::ptr::null_mut(),
        )
        .map_err(|e| format!("WinHttpQueryHeaders failed: {e}"))?;

        if status_code != 200 {
            return Err(format!("Unexpected HTTP status {status_code}"));
        }

        let mut file = File::create(dest_path).map_err(|e| format!("create file failed: {e}"))?;
        let mut total_written = 0_u64;
        let mut chunk = vec![0_u8; 64 * 1024];

        loop {
            let mut avail: u32 = 0;
            if WinHttpQueryDataAvailable(request.0, &raw mut avail).is_err() || avail == 0 {
                break;
            }
            let to_read = (avail as usize).min(chunk.len());
            let mut read: u32 = 0;
            if WinHttpReadData(
                request.0,
                chunk.as_mut_ptr().cast::<c_void>(),
                to_read as u32,
                &raw mut read,
            )
            .is_err()
            {
                return Err(String::from("WinHttpReadData failed during download"));
            }
            if read == 0 {
                break;
            }
            total_written = total_written.saturating_add(u64::from(read));
            if total_written > MAX_DOWNLOAD_BYTES {
                return Err(String::from("Download exceeded 128 MB safety limit"));
            }
            file.write_all(&chunk[..read as usize])
                .map_err(|e| format!("disk write failed: {e}"))?;
        }

        file.flush()
            .map_err(|e| format!("disk flush failed: {e}"))?;
        Ok(total_written)
    }
}
