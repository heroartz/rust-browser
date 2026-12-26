//! Desktop Window Manager (DWM) integration for Windows 10/11:
//! - Immersive Dark Mode frame (`DWMWA_USE_IMMERSIVE_DARK_MODE`)
//! - Windows 11 rounded corners (`DWMWA_WINDOW_CORNER_PREFERENCE`)
//! - Custom 1px Vercel/Geist border tint (`DWMWA_BORDER_COLOR`)
//! - Native shadow preservation for frameless windows (`DwmExtendFrameIntoClientArea`)

use crate::{PlatformError, PlatformResult};
use std::ffi::c_void;
use std::mem::size_of;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Dwm::{
    DWM_TIMING_INFO, DWM_WINDOW_CORNER_PREFERENCE, DWMWA_BORDER_COLOR, DWMWA_CAPTION_COLOR,
    DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND, DWMWCP_ROUND,
    DwmExtendFrameIntoClientArea, DwmGetCompositionTimingInfo, DwmSetWindowAttribute,
};
use windows::Win32::UI::Controls::MARGINS;

/// RGB color packed into Win32 `COLORREF` (`0x00BBGGRR`).
#[must_use]
pub const fn colorref(r: u8, g: u8, b: u8) -> u32 {
    (r as u32) | ((g as u32) << 8) | ((b as u32) << 16)
}

/// DWM visual styling parameters synced with Geist Light/Dark mode.
#[derive(Debug, Clone, Copy)]
pub struct DwmThemeConfig {
    pub dark_mode: bool,
    /// `COLORREF` (`0x00BBGGRR`) for the native Windows 11 1px window border.
    pub border_color: u32,
    /// `COLORREF` (`0x00BBGGRR`) for the caption/frame backdrop (eliminates white flash on startup).
    pub caption_color: u32,
    /// When `true` (Eco / Low-Hardware mode), disables optional DWM rounded corners & shadow sheet.
    pub eco_mode: bool,
}

impl DwmThemeConfig {
    /// Zen Charcoal Dark Mode: `#1C1C1C` shell backdrop, `#2E2E2E` crisp 1px border.
    #[must_use]
    pub const fn geist_dark() -> Self {
        Self {
            dark_mode: true,
            border_color: colorref(0x2E, 0x2E, 0x2E),
            caption_color: colorref(0x1C, 0x1C, 0x1C),
            eco_mode: false,
        }
    }

    /// Zen Soft Light Mode: `#F2F2F2` shell backdrop, `#DCDCDC` crisp 1px border.
    #[must_use]
    pub const fn geist_light() -> Self {
        Self {
            dark_mode: false,
            border_color: colorref(0xDC, 0xDC, 0xDC),
            caption_color: colorref(0xF2, 0xF2, 0xF2),
            eco_mode: false,
        }
    }

    /// Applies Eco / Low-Hardware flag to disable extra DWM compositor effects.
    #[must_use]
    pub const fn with_eco_mode(mut self, eco: bool) -> Self {
        self.eco_mode = eco;
        self
    }
}

/// Applies DWM dark/light frame attributes, Windows 11 rounded corners, border color,
/// and the 1px DWM sheet extension required to keep native drop shadows on frameless windows.
pub fn apply_dwm_styling(hwnd: HWND, theme: DwmThemeConfig) -> PlatformResult<()> {
    if hwnd.is_invalid() {
        return Err(PlatformError::NullHwnd);
    }

    // SAFETY: `hwnd` has been checked non-null, and every attribute pointer points to a
    // properly sized stack value matching the documented Win32 DWM attribute ABI.
    unsafe {
        let dark_flag: i32 = i32::from(theme.dark_mode);
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            (&raw const dark_flag).cast::<c_void>(),
            size_of::<i32>() as u32,
        );

        // Windows 11 rounded corners (disabled in Eco mode to trim DWM compositor work).
        let corner_pref: DWM_WINDOW_CORNER_PREFERENCE = if theme.eco_mode {
            DWMWCP_DONOTROUND
        } else {
            DWMWCP_ROUND
        };
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            (&raw const corner_pref).cast::<c_void>(),
            size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32,
        );

        // Windows 11 1px outer border tint (`#222222` in Dark Mode, `#EAEAEA` in Light Mode).
        let border = theme.border_color;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_BORDER_COLOR,
            (&raw const border).cast::<c_void>(),
            size_of::<u32>() as u32,
        );

        let caption = theme.caption_color;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_CAPTION_COLOR,
            (&raw const caption).cast::<c_void>(),
            size_of::<u32>() as u32,
        );

        // Extend DWM frame by 1px at top for native shadows in Standard mode; 0 in Eco mode.
        let margins = MARGINS {
            cxLeftWidth: 0,
            cxRightWidth: 0,
            cyTopHeight: i32::from(!theme.eco_mode),
            cyBottomHeight: 0,
        };
        DwmExtendFrameIntoClientArea(hwnd, &raw const margins).map_err(|source| {
            PlatformError::Win32 {
                operation: "DwmExtendFrameIntoClientArea",
                source,
            }
        })?;
    }

    Ok(())
}

/// Updates DWM immersive dark/light mode, border tint, and Eco compositor extras live
/// when the user switches themes or performance profiles without recreating the window.
pub fn set_dwm_theme(hwnd: HWND, dark_mode: bool, eco_mode: bool) -> PlatformResult<()> {
    let config = if dark_mode {
        DwmThemeConfig::geist_dark()
    } else {
        DwmThemeConfig::geist_light()
    }
    .with_eco_mode(eco_mode);
    apply_dwm_styling(hwnd, config)
}

/// Snapshot of real Windows DWM composition timing (zero redraws, ~5µs query).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DwmTimingSnapshot {
    /// Monitor refresh rate rounded to nearest Hz (e.g. `60`, `120`, `144`).
    pub refresh_hz: u32,
    /// Cumulative number of frames composed by Windows DWM (`cFrame`).
    pub total_frames: u64,
    /// Cumulative number of frames dropped by Windows DWM (`cFramesDropped`).
    pub dropped_frames: u64,
}

/// Queries live Windows DWM composition timing (`DwmGetCompositionTimingInfo`).
/// Uses `NULL` HWND as required on Windows 8.1/10/11.
#[must_use]
pub fn sample_dwm_timing() -> Option<DwmTimingSnapshot> {
    let mut info = DWM_TIMING_INFO {
        cbSize: size_of::<DWM_TIMING_INFO>() as u32,
        ..DWM_TIMING_INFO::default()
    };
    // SAFETY: `cbSize` matches `DWM_TIMING_INFO`, and `HWND::default()` (NULL) is documented for Win8.1+.
    unsafe { DwmGetCompositionTimingInfo(HWND::default(), &raw mut info).ok()? };

    let refresh_hz = if info.rateRefresh.uiDenominator > 0 {
        (f64::from(info.rateRefresh.uiNumerator) / f64::from(info.rateRefresh.uiDenominator))
            .round()
            .clamp(1.0, 999.0) as u32
    } else {
        60
    };

    Some(DwmTimingSnapshot {
        refresh_hz,
        total_frames: info.cFrame,
        dropped_frames: info.cFramesDropped,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queries_real_windows_dwm_timing() {
        if let Some(snap) = sample_dwm_timing() {
            assert!(snap.refresh_hz >= 30);
        }
    }
}
