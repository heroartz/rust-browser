//! Native Win32 Open File Dialog (`GetOpenFileNameW`) for selecting user-exported
//! Chrome Passwords CSV files without extra UI crates.

use std::path::PathBuf;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Controls::Dialogs::{
    GetOpenFileNameW, OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR, OFN_PATHMUSTEXIST, OPENFILENAMEW,
};
use windows_core::{PCWSTR, PWSTR};

/// Opens a native Windows file picker filtered to `.csv` files.
/// Returns `None` if the user cancels the dialog.
#[must_use]
pub fn pick_csv_file(owner: Option<HWND>) -> Option<PathBuf> {
    // Double-NUL-terminated filter pair required by OPENFILENAMEW.
    let filter: Vec<u16> = "Chrome Passwords CSV (*.csv)\0*.csv\0All Files (*.*)\0*.*\0\0"
        .encode_utf16()
        .collect();
    let title: Vec<u16> = "Select Chrome Passwords CSV\0".encode_utf16().collect();
    let mut file_buf = vec![0u16; 4096];

    let mut ofn = OPENFILENAMEW {
        lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: owner.unwrap_or_default(),
        lpstrFilter: PCWSTR(filter.as_ptr()),
        nFilterIndex: 1,
        lpstrFile: PWSTR(file_buf.as_mut_ptr()),
        nMaxFile: file_buf.len() as u32,
        lpstrTitle: PCWSTR(title.as_ptr()),
        Flags: OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR,
        ..OPENFILENAMEW::default()
    };

    // SAFETY: All pointers inside `ofn` remain valid for the synchronous modal dialog call.
    let accepted = unsafe { GetOpenFileNameW(&raw mut ofn).as_bool() };
    if !accepted {
        return None;
    }

    let len = file_buf
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(file_buf.len());
    if len == 0 {
        return None;
    }

    let path_str = String::from_utf16_lossy(&file_buf[..len]);
    Some(PathBuf::from(path_str))
}
