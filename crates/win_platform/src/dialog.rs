//! Native Win32 File & Folder Picker Dialogs (`GetOpenFileNameW`, `SHBrowseForFolderW`)
//! for Chrome Passwords CSV, `.crx`/`.zip` extensions, and unpacked extension folders.

use std::path::PathBuf;
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Controls::Dialogs::{
    GetOpenFileNameW, OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR, OFN_PATHMUSTEXIST, OPENFILENAMEW,
};
use windows::Win32::UI::Shell::{
    BIF_NEWDIALOGSTYLE, BIF_RETURNONLYFSDIRS, BROWSEINFOW, SHBrowseForFolderW, SHGetPathFromIDListW,
};
use windows_core::{PCWSTR, PWSTR};

/// Opens a native Windows file picker filtered to `.csv` files.
/// Returns `None` if the user cancels the dialog.
#[must_use]
pub fn pick_csv_file(owner: Option<HWND>) -> Option<PathBuf> {
    pick_file_with_filter(
        owner,
        "Chrome Passwords CSV (*.csv)\0*.csv\0All Files (*.*)\0*.*\0\0",
        "Select Chrome Passwords CSV\0",
    )
}

/// Opens a native Windows file picker filtered to Chrome `.crx` / `.zip` extension packages.
#[must_use]
pub fn pick_extension_package_file(owner: Option<HWND>) -> Option<PathBuf> {
    pick_file_with_filter(
        owner,
        "Chrome Extensions (*.crx;*.zip)\0*.crx;*.zip\0All Files (*.*)\0*.*\0\0",
        "Select Chrome Extension Package (.crx / .zip)\0",
    )
}

/// Opens a native Windows folder picker for loading an unpacked Chrome extension directory.
#[must_use]
pub fn pick_extension_folder(owner: Option<HWND>) -> Option<PathBuf> {
    let title: Vec<u16> = "Select Unpacked Extension Folder (containing manifest.json)\0"
        .encode_utf16()
        .collect();
    let bi = BROWSEINFOW {
        hwndOwner: owner.unwrap_or_default(),
        lpszTitle: PCWSTR(title.as_ptr()),
        ulFlags: BIF_RETURNONLYFSDIRS | BIF_NEWDIALOGSTYLE,
        ..BROWSEINFOW::default()
    };

    // SAFETY: `bi` and `title` remain valid across the modal `SHBrowseForFolderW` call;
    // returned PIDL is freed with `CoTaskMemFree`.
    unsafe {
        let pidl = SHBrowseForFolderW(&raw const bi);
        if pidl.is_null() {
            return None;
        }
        let mut path_buf = [0_u16; 260];
        let ok = SHGetPathFromIDListW(pidl, &mut path_buf).as_bool();
        CoTaskMemFree(Some(pidl.cast()));
        if !ok {
            return None;
        }
        let len = path_buf
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(path_buf.len());
        if len == 0 {
            return None;
        }
        Some(PathBuf::from(String::from_utf16_lossy(&path_buf[..len])))
    }
}

fn pick_file_with_filter(
    owner: Option<HWND>,
    filter_str: &str,
    title_str: &str,
) -> Option<PathBuf> {
    let filter: Vec<u16> = filter_str.encode_utf16().collect();
    let title: Vec<u16> = title_str.encode_utf16().collect();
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
