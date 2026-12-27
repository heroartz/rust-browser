//! Windows-native (Win32 / DWM / Process API) platform integration.
//!
//! All `unsafe` Win32/FFI calls are isolated inside this crate behind safe,
//! ergonomic Rust abstractions.

pub mod dialog;
pub mod dwm;
pub mod frameless;
pub mod http;
pub mod memory;
pub mod single_instance;
pub mod system;
pub mod timer;
pub mod vault;

use thiserror::Error;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Shell::{FOLDERID_Downloads, KF_FLAG_DEFAULT, SHGetKnownFolderPath};

/// Errors returned by Windows platform operations.
#[derive(Debug, Error)]
pub enum PlatformError {
    #[error("invalid HWND handle (null)")]
    NullHwnd,
    #[error("Win32 call `{operation}` failed: {source}")]
    Win32 {
        operation: &'static str,
        #[source]
        source: windows_core::Error,
    },
    #[error("failed to install Win32 window subclass")]
    SubclassInstallFailed,
}

pub type PlatformResult<T> = Result<T, PlatformError>;

/// Opens Windows File Explorer with `path` selected (`/select,<path>`).
pub fn reveal_in_explorer(path: &std::path::Path) -> std::io::Result<()> {
    let mut cmd = std::process::Command::new("explorer.exe");
    if path.exists() {
        cmd.arg(format!("/select,{}", path.display()));
    } else if let Some(parent) = path.parent() {
        cmd.arg(parent);
    }
    cmd.spawn().map(|_| ())
}

/// Opens a file with its default Windows handler via Explorer.
pub fn open_path_default(path: &std::path::Path) -> std::io::Result<()> {
    std::process::Command::new("explorer.exe")
        .arg(path)
        .spawn()
        .map(|_| ())
}

/// The current user's Downloads folder, wherever they moved it.
#[must_use]
pub fn downloads_dir() -> Option<std::path::PathBuf> {
    // SAFETY: the returned string is copied, then freed once with the matching allocator.
    let known = unsafe {
        SHGetKnownFolderPath(&FOLDERID_Downloads, KF_FLAG_DEFAULT, None)
            .ok()
            .and_then(|path| {
                let copy = path.to_string().ok();
                CoTaskMemFree(Some(path.0.cast()));
                copy
            })
    };
    known.map(std::path::PathBuf::from).or_else(|| {
        std::env::var_os("USERPROFILE").map(|p| std::path::PathBuf::from(p).join("Downloads"))
    })
}

/// Opens the current Windows user's Downloads folder in File Explorer.
pub fn open_downloads_folder() -> std::io::Result<()> {
    std::process::Command::new("explorer.exe")
        .arg(downloads_dir().unwrap_or_else(std::env::temp_dir))
        .spawn()
        .map(|_| ())
}
