//! Windows-native system diagnostics, low-hardware ("Patates PC" / Eco) detection,
//! WebView2 Runtime verification, CNG `BCrypt` SHA-256 file hashing, sanitized
//! crash-log panic hooks, and multi-monitor work-area window clamping.

use std::ffi::c_void;
use std::fs::{self, File};
use std::io::Read;
use std::mem::size_of;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromRect,
};
use windows::Win32::Security::Cryptography::{
    BCRYPT_ALG_HANDLE, BCRYPT_HASH_HANDLE, BCRYPT_OPEN_ALGORITHM_PROVIDER_FLAGS,
    BCRYPT_SHA256_ALGORITHM, BCryptCloseAlgorithmProvider, BCryptCreateHash, BCryptDestroyHash,
    BCryptFinishHash, BCryptHashData, BCryptOpenAlgorithmProvider,
};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW,
};
use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows::Win32::System::Threading::{
    GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN,
    THREAD_PRIORITY_BELOW_NORMAL, THREAD_PRIORITY_IDLE,
};
use windows::Win32::UI::HiDpi::{
    AreDpiAwarenessContextsEqual, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
    GetThreadDpiAwarenessContext, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::WindowsAndMessaging::{IDYES, MB_ICONWARNING, MB_YESNO, MessageBoxW};
use windows_core::{HSTRING, PCWSTR};

const WEBVIEW2_REG_64: &str =
    r"SOFTWARE\WOW6432Node\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}";
const WEBVIEW2_REG_32: &str =
    r"SOFTWARE\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}";
const WEBVIEW2_BOOTSTRAPPER_URL: &str = "https://go.microsoft.com/fwlink/p/?LinkId=2124703";

/// Thresholds for automatic Low-Hardware ("Patates PC" / Eco) detection.
pub const LOW_SPEC_RAM_THRESHOLD_MB: u64 = 8 * 1024;
pub const LOW_SPEC_CORES_THRESHOLD: usize = 4;
pub const ULTRA_LOW_SPEC_RAM_THRESHOLD_MB: u64 = 4 * 1024;
pub const ULTRA_LOW_SPEC_CORES_THRESHOLD: usize = 2;

/// Physical host hardware profile detected at startup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SystemHardwareProfile {
    pub total_ram_mb: u64,
    pub logical_cores: usize,
    pub is_low_spec: bool,
    /// True on 2–4 GB RAM or dual-core (<= 2 logical core) systems requiring tight process pacing.
    pub is_ultra_low_spec: bool,
}

impl SystemHardwareProfile {
    /// Detects installed physical RAM (`GlobalMemoryStatusEx`) and logical CPU thread count.
    #[must_use]
    pub fn detect() -> Self {
        let total_ram_mb = query_total_physical_ram_mb().unwrap_or(8192);
        let logical_cores =
            std::thread::available_parallelism().map_or(4, std::num::NonZeroUsize::get);
        let is_low_spec =
            total_ram_mb <= LOW_SPEC_RAM_THRESHOLD_MB || logical_cores <= LOW_SPEC_CORES_THRESHOLD;
        let is_ultra_low_spec = total_ram_mb <= ULTRA_LOW_SPEC_RAM_THRESHOLD_MB
            || logical_cores <= ULTRA_LOW_SPEC_CORES_THRESHOLD;

        Self {
            total_ram_mb,
            logical_cores,
            is_low_spec,
            is_ultra_low_spec,
        }
    }
}

/// Lowers the calling background worker thread's Windows scheduling priority so UI input
/// and active WebView2 rendering never stutter on 2-core CPUs.
pub fn set_current_thread_below_normal() {
    // SAFETY: `GetCurrentThread()` returns a valid pseudo-handle for the calling thread.
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
    }
}

/// Places a heavy background worker (adblock compile, Chrome import, CRX unzip) into
/// Windows background/idle scheduling priority (low CPU + low I/O priority).
pub fn set_current_thread_background() {
    // SAFETY: `GetCurrentThread()` returns a valid pseudo-handle for the calling thread.
    unsafe {
        if SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN).is_err() {
            let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_IDLE);
        }
    }
}

fn query_total_physical_ram_mb() -> Option<u64> {
    let mut status = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..MEMORYSTATUSEX::default()
    };
    // SAFETY: `dwLength` matches `MEMORYSTATUSEX` size as required by Win32.
    unsafe { GlobalMemoryStatusEx(&raw mut status).ok()? };
    Some(status.ullTotalPhys / (1024 * 1024))
}

/// Checks whether Microsoft Edge WebView2 Evergreen Runtime is installed via Windows Registry.
#[must_use]
pub fn is_webview2_runtime_installed() -> bool {
    has_non_empty_reg_version(HKEY_LOCAL_MACHINE, WEBVIEW2_REG_64)
        || has_non_empty_reg_version(HKEY_LOCAL_MACHINE, WEBVIEW2_REG_32)
        || has_non_empty_reg_version(HKEY_CURRENT_USER, WEBVIEW2_REG_32)
}

fn has_non_empty_reg_version(root: HKEY, subkey: &str) -> bool {
    let subkey_w = HSTRING::from(subkey);
    let value_w = HSTRING::from("pv");
    let mut buf = [0_u16; 64];
    let mut size = (buf.len() * size_of::<u16>()) as u32;

    // SAFETY: Valid HKEY, null-terminated HSTRINGs, and properly sized output buffer.
    let status = unsafe {
        RegGetValueW(
            root,
            PCWSTR(subkey_w.as_ptr()),
            PCWSTR(value_w.as_ptr()),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast::<c_void>()),
            Some(&raw mut size),
        )
    };
    if status.is_err() {
        return false;
    }
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    let ver = String::from_utf16_lossy(&buf[..len]);
    !ver.trim().is_empty() && ver.trim() != "0.0.0.0"
}

/// Shows a native Windows dialog when WebView2 Runtime is missing and optionally opens
/// the official Microsoft Evergreen WebView2 Runtime download page.
pub fn show_webview2_missing_dialog() {
    let title = HSTRING::from("Velo — Microsoft Edge WebView2 Runtime Gerekli / Required");
    let body = HSTRING::from(
        "Velo'nun web sayfalarını açabilmesi için Microsoft Edge WebView2 Runtime gereklidir.\n\
         (Microsoft Edge WebView2 Runtime is required to render web pages in Velo.)\n\n\
         Resmi Microsoft indirme sayfasını şimdi açmak ister misiniz?\n\
         (Open the official Microsoft Evergreen Runtime download page now?)",
    );

    // SAFETY: Null parent HWND displays a top-level native Windows alert dialog.
    let choice = unsafe {
        MessageBoxW(
            None,
            PCWSTR(body.as_ptr()),
            PCWSTR(title.as_ptr()),
            MB_YESNO | MB_ICONWARNING,
        )
    };
    if choice == IDYES {
        let _ = std::process::Command::new("cmd")
            .args(["/C", "start", "", WEBVIEW2_BOOTSTRAPPER_URL])
            .spawn();
    }
}

/// Computes the lowercase 64-char hex SHA-256 digest of a file using native Windows CNG (`BCrypt`).
pub fn sha256_file_hex(path: &Path) -> Result<String, String> {
    let mut file = File::open(path).map_err(|e| format!("open failed: {e}"))?;

    let mut alg = BCRYPT_ALG_HANDLE::default();
    let mut hash = BCRYPT_HASH_HANDLE::default();

    // SAFETY: All CNG handles are opened and explicitly closed before returning.
    unsafe {
        BCryptOpenAlgorithmProvider(
            &raw mut alg,
            BCRYPT_SHA256_ALGORITHM,
            PCWSTR::null(),
            BCRYPT_OPEN_ALGORITHM_PROVIDER_FLAGS::default(),
        )
        .ok()
        .map_err(|e| format!("BCryptOpenAlgorithmProvider failed: {e}"))?;

        let create_res = BCryptCreateHash(alg, &raw mut hash, None, None, 0);
        if let Err(e) = create_res.ok() {
            let _ = BCryptCloseAlgorithmProvider(alg, 0);
            return Err(format!("BCryptCreateHash failed: {e}"));
        }

        let mut buf = vec![0_u8; 64 * 1024];
        loop {
            let n = match file.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) => {
                    let _ = BCryptDestroyHash(hash);
                    let _ = BCryptCloseAlgorithmProvider(alg, 0);
                    return Err(format!("file read failed: {e}"));
                }
            };
            if let Err(e) = BCryptHashData(hash, &buf[..n], 0).ok() {
                let _ = BCryptDestroyHash(hash);
                let _ = BCryptCloseAlgorithmProvider(alg, 0);
                return Err(format!("BCryptHashData failed: {e}"));
            }
        }

        let mut digest = [0_u8; 32];
        let finish_res = BCryptFinishHash(hash, &mut digest, 0).ok();
        let _ = BCryptDestroyHash(hash);
        let _ = BCryptCloseAlgorithmProvider(alg, 0);
        finish_res.map_err(|e| format!("BCryptFinishHash failed: {e}"))?;

        let mut hex = String::with_capacity(64);
        for byte in digest {
            use std::fmt::Write as _;
            let _ = write!(hex, "{byte:02x}");
        }
        Ok(hex)
    }
}

/// Clamps a saved window rectangle onto the nearest currently-connected monitor's work area
/// (`rcWork`) so unplugging a secondary monitor never leaves Velo stranded off-screen.
#[must_use]
pub fn clamp_window_bounds_to_monitor(
    x: i32,
    y: i32,
    width: u32,
    height: u32,
) -> (i32, i32, u32, u32) {
    let w = width.clamp(760, 7680) as i32;
    let h = height.clamp(480, 4320) as i32;
    let desired = RECT {
        left: x,
        top: y,
        right: x.saturating_add(w),
        bottom: y.saturating_add(h),
    };

    let mut mi = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..MONITORINFO::default()
    };
    // SAFETY: `MONITOR_DEFAULTTONEAREST` always returns a valid HMONITOR on Windows desktops.
    let ok = unsafe {
        let monitor = MonitorFromRect(&raw const desired, MONITOR_DEFAULTTONEAREST);
        GetMonitorInfoW(monitor, &raw mut mi).as_bool()
    };
    if !ok {
        return (x.max(0), y.max(0), w as u32, h as u32);
    }

    let work = mi.rcWork;
    let work_w = (work.right - work.left).max(760);
    let work_h = (work.bottom - work.top).max(480);

    let clamped_w = w.min(work_w);
    let clamped_h = h.min(work_h);
    let max_x = work.right - clamped_w;
    let max_y = work.bottom - clamped_h;
    let clamped_x = x.clamp(work.left, max_x.max(work.left));
    let clamped_y = y.clamp(work.top, max_y.max(work.top));

    (clamped_x, clamped_y, clamped_w as u32, clamped_h as u32)
}

/// Strips URLs (`http://`, `https://`, `file://`) and Windows user profile paths from
/// panic messages so crash logs never leak personal browsing history or usernames.
#[must_use]
pub fn sanitize_crash_text(raw: &str) -> String {
    let mut tokens = Vec::new();
    for part in raw.split_whitespace() {
        let lower = part.to_ascii_lowercase();
        if lower.contains("http://")
            || lower.contains("https://")
            || lower.contains("file://")
            || lower.contains(r"c:\users\")
        {
            tokens.push("[REDACTED]");
        } else {
            tokens.push(part);
        }
    }
    let joined = tokens.join(" ");
    if joined.len() > 1024 {
        format!("{}...", &joined[..1024])
    } else {
        joined
    }
}

/// Makes the process per-monitor DPI aware (v2), so Windows never scales its windows and
/// client sizes are physical pixels. Returns whether that mode is active.
#[must_use]
pub fn enable_per_monitor_dpi() -> bool {
    // SAFETY: plain process and thread settings, called before the first window exists.
    unsafe {
        // Fails when a manifest already set it; the check below covers both cases.
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        AreDpiAwarenessContextsEqual(
            GetThreadDpiAwarenessContext(),
            DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        )
        .as_bool()
    }
}

/// Installs a release-safe panic hook that writes rotated PII-free crash logs
/// (max 3 files) under `log_dir` (e.g. `%LOCALAPPDATA%\Velo\logs\`).
pub fn install_crash_log_panic_hook(log_dir: PathBuf) {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = fs::create_dir_all(&log_dir);
        rotate_crash_logs(&log_dir, 3);

        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let location = info.location().map_or_else(
            || String::from("unknown"),
            |l| format!("{}:{}:{}", l.file(), l.line(), l.column()),
        );
        let payload = if let Some(s) = info.payload().downcast_ref::<&str>() {
            (*s).to_owned()
        } else if let Some(s) = info.payload().downcast_ref::<String>() {
            s.clone()
        } else {
            String::from("<non-string panic>")
        };

        let sanitized = sanitize_crash_text(&payload);
        let report = format!(
            "Velo Crash Report\nTimestamp: {ts}\nLocation: {location}\nMessage: {sanitized}\n"
        );
        let path = log_dir.join(format!("crash-{ts}.log"));
        let _ = fs::write(path, report);

        prev(info);
    }));
}

fn rotate_crash_logs(log_dir: &Path, max_keep: usize) {
    let Ok(entries) = fs::read_dir(log_dir) else {
        return;
    };
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "log"))
        .collect();
    files.sort();
    while files.len() >= max_keep {
        if let Some(oldest) = files.first().cloned() {
            let _ = fs::remove_file(oldest);
            files.remove(0);
        } else {
            break;
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn detects_valid_windows_hardware_profile() {
        let hw = SystemHardwareProfile::detect();
        assert!(hw.total_ram_mb >= 512);
        assert!(hw.logical_cores >= 1);
    }

    #[test]
    fn computes_exact_sha256_via_windows_bcrypt() {
        let tmp = std::env::temp_dir().join("velo_bcrypt_sha256_test.bin");
        fs::write(&tmp, b"abc").expect("write temp file");
        let digest = sha256_file_hex(&tmp).expect("BCrypt SHA-256 should succeed");
        let _ = fs::remove_file(&tmp);
        // Official NIST SHA-256("abc") test vector.
        assert_eq!(
            digest,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn redacts_urls_and_user_paths_from_crash_logs() {
        let raw =
            r"panic at https://secret.example.com/token=123 in C:\Users\Alice\AppData\velo.db";
        let clean = sanitize_crash_text(raw);
        assert!(!clean.contains("secret.example.com"));
        assert!(!clean.contains("Alice"));
        assert!(clean.contains("[REDACTED]"));
    }

    #[test]
    fn clamps_offscreen_window_back_onto_connected_monitor() {
        let (x, y, w, h) = clamp_window_bounds_to_monitor(50_000, -10_000, 1280, 720);
        assert!(x < 20_000);
        assert!(y > -5_000);
        assert!(w >= 760 && h >= 480);
    }
}
