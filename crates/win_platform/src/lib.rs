//! Windows-native (Win32 / DWM / Process API) platform integration.
//!
//! All `unsafe` Win32/FFI calls are isolated inside this crate behind safe,
//! ergonomic Rust abstractions.

pub mod dialog;
pub mod dwm;
pub mod frameless;
pub mod memory;
pub mod vault;

use thiserror::Error;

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
