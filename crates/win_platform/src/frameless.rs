//! Win32 frameless window subclass (`SetWindowSubclass`) preserving full native
//! Windows 10/11 ergonomics:
//! - Zero native titlebar (`WM_NCCALCSIZE`) while keeping `WS_THICKFRAME | WS_CAPTION`
//! - Native edge resizing (`HTLEFT`/`HTRIGHT`/`HTTOP`/`HTBOTTOM` + corners)
//! - Native caption drag & double-click maximize (`HTCAPTION`)
//! - **Windows 11 Snap Layouts** flyout on hovering the custom Maximize button (`HTMAXBUTTON`)
//! - Synchronous `WM_SIZE` callback for zero-lag child WebView2 `HWND` resizing

use crate::{PlatformError, PlatformResult};
use std::cell::RefCell;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    GWL_STYLE, GetClientRect, GetWindowLongPtrW, HTBOTTOM, HTBOTTOMLEFT,
    HTBOTTOMRIGHT, HTCAPTION, HTCLIENT, HTLEFT, HTMAXBUTTON, HTRIGHT, HTTOP, HTTOPLEFT, HTTOPRIGHT,
    IsZoomed, NCCALCSIZE_PARAMS, SC_MAXIMIZE, SC_RESTORE, SM_CXFRAME, SM_CXPADDEDBORDER,
    SM_CYFRAME, SW_MAXIMIZE, SW_MINIMIZE, SW_RESTORE, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOSIZE, SWP_NOZORDER, SendMessageW, SetWindowLongPtrW, SetWindowPos, ShowWindow,
    WM_CLOSE, WM_DPICHANGED, WM_MOVE, WM_NCCALCSIZE, WM_NCHITTEST, WM_NCDESTROY,
    WM_NCLBUTTONDOWN, WM_NCLBUTTONUP, WM_SIZE, WM_SYSCOMMAND, WS_CAPTION, WS_CLIPCHILDREN,
    WS_MAXIMIZEBOX, WS_MINIMIZEBOX, WS_SYSMENU, WS_THICKFRAME,
};

const SUBCLASS_ID: usize = 0x5645_4C4F; // "VELO"
const STANDARD_DPI: u32 = 96;

/// Logical (96-DPI) layout metrics for custom titlebar hit-testing.
#[derive(Debug, Clone, Copy)]
pub struct TitlebarMetrics {
    /// Height of the top browser chrome strip in logical pixels (e.g. 38px).
    pub chrome_height_logical: i32,
    /// Invisible resize grip thickness around edges in logical pixels.
    pub resize_border_logical: i32,
    /// Width of each custom window control button (`—`, `□`, `×`) in logical pixels.
    pub control_button_width_logical: i32,
    /// Total number of right-aligned window control buttons (default: 3).
    pub control_button_count: i32,
    /// Interactive left region width (nav buttons + tabs + `+`) excluded from `HTCAPTION`.
    pub interactive_left_width_logical: i32,
    /// Extra interactive width immediately left of the window controls (e.g. address bar)
    /// excluded from `HTCAPTION` so clicks always focus the input cleanly.
    pub interactive_right_extra_logical: i32,
}

impl Default for TitlebarMetrics {
    fn default() -> Self {
        Self {
            chrome_height_logical: 38,
            resize_border_logical: 6,
            control_button_width_logical: 44,
            control_button_count: 3,
            interactive_left_width_logical: 0,
            interactive_right_extra_logical: 0,
        }
    }
}

/// Physical client-area geometry passed to resize subscribers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClientGeometry {
    pub width: i32,
    pub height: i32,
    pub dpi: u32,
    pub chrome_height_physical: i32,
}

impl ClientGeometry {
    /// Physical rectangle for the WebView2 viewport directly beneath the top chrome strip.
    #[must_use]
    pub const fn viewport_rect(self) -> RECT {
        let top = if self.chrome_height_physical < self.height {
            self.chrome_height_physical
        } else {
            self.height
        };
        RECT {
            left: 0,
            top,
            right: self.width,
            bottom: self.height,
        }
    }
}

type ResizeCallback = Box<dyn Fn(ClientGeometry)>;
type MoveCallback = Box<dyn Fn()>;

struct SubclassState {
    metrics: TitlebarMetrics,
    on_resize: Option<ResizeCallback>,
    on_move: Option<MoveCallback>,
}

// Keep a thread-local handle to the active subclass state so the UI thread can update
// hit-test metrics or register a synchronous WebView2 resize callback without unsafe globals.
thread_local! {
    static SUBCLASS_PTR: RefCell<Option<*mut SubclassState>> = const { RefCell::new(None) };
}

/// Converts logical pixels (96 DPI) to physical pixels for a given window DPI.
#[must_use]
pub const fn logical_to_physical(logical: i32, dpi: u32) -> i32 {
    ((logical as i64 * dpi as i64) + (STANDARD_DPI as i64 / 2)) as i32 / STANDARD_DPI as i32
}

/// Returns the current DPI for `hwnd` (falling back to 96 if unavailable).
#[must_use]
pub fn window_dpi(hwnd: HWND) -> u32 {
    if hwnd.is_invalid() {
        return STANDARD_DPI;
    }
    // SAFETY: `GetDpiForWindow` is safe to call on a valid HWND.
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    if dpi == 0 { STANDARD_DPI } else { dpi }
}

/// Returns the current physical client geometry for `hwnd`.
pub fn client_geometry(hwnd: HWND, chrome_height_logical: i32) -> PlatformResult<ClientGeometry> {
    if hwnd.is_invalid() {
        return Err(PlatformError::NullHwnd);
    }

    let mut rect = RECT::default();
    // SAFETY: `hwnd` is non-null and `rect` is a valid out-pointer.
    unsafe {
        GetClientRect(hwnd, &raw mut rect).map_err(|source| PlatformError::Win32 {
            operation: "GetClientRect",
            source,
        })?;
    }

    let dpi = window_dpi(hwnd);
    Ok(ClientGeometry {
        width: (rect.right - rect.left).max(0),
        height: (rect.bottom - rect.top).max(0),
        dpi,
        chrome_height_physical: logical_to_physical(chrome_height_logical, dpi),
    })
}

/// Returns whether `hwnd` is currently maximized.
#[must_use]
pub fn is_window_maximized(hwnd: HWND) -> bool {
    if hwnd.is_invalid() {
        return false;
    }
    // SAFETY: `IsZoomed` accepts any valid window handle.
    unsafe { IsZoomed(hwnd).as_bool() }
}

/// Minimizes the native Win32 window.
pub fn minimize_window(hwnd: HWND) {
    if !hwnd.is_invalid() {
        // SAFETY: Valid HWND.
        unsafe {
            let _ = ShowWindow(hwnd, SW_MINIMIZE);
        }
    }
}

/// Toggles maximize/restore state on the native Win32 window.
pub fn toggle_maximize_window(hwnd: HWND) {
    if !hwnd.is_invalid() {
        // SAFETY: Valid HWND.
        unsafe {
            if IsZoomed(hwnd).as_bool() {
                let _ = ShowWindow(hwnd, SW_RESTORE);
            } else {
                let _ = ShowWindow(hwnd, SW_MAXIMIZE);
            }
        }
    }
}

/// Sends `WM_CLOSE` to cleanly close the native Win32 window.
pub fn close_window(hwnd: HWND) {
    if !hwnd.is_invalid() {
        // SAFETY: Valid HWND.
        unsafe {
            let _ = SendMessageW(hwnd, WM_CLOSE, Some(WPARAM(0)), Some(LPARAM(0)));
        }
    }
}

/// Returns Win32 keyboard focus to the parent `iced` window (essential when
/// reclaiming focus from a child WebView2 `HWND` on `Ctrl+K` / `Ctrl+L` / `Ctrl+T`).
pub fn focus_window(hwnd: HWND) {
    if !hwnd.is_invalid() {
        // SAFETY: Valid HWND on the UI thread.
        unsafe {
            let _ = SetFocus(Some(hwnd));
        }
    }
}

/// Installs the frameless Win32 subclass on `hwnd`, ensuring native resize,
/// Aero Snap, and Windows 11 Snap Layouts remain intact.
pub fn install_frameless_subclass(
    hwnd: HWND,
    metrics: TitlebarMetrics,
    on_resize: Option<ResizeCallback>,
) -> PlatformResult<()> {
    if hwnd.is_invalid() {
        return Err(PlatformError::NullHwnd);
    }

    let state = Box::new(SubclassState {
        metrics,
        on_resize,
        on_move: None,
    });
    let state_ptr = Box::into_raw(state);

    // SAFETY: `hwnd` is validated non-null, `frameless_wnd_proc` matches `SUBCLASSPROC`,
    // and `state_ptr` lives until `WM_NCDESTROY` frees it.
    unsafe {
        // Ensure standard window chrome flags + `WS_CLIPCHILDREN` exist:
        // - `WS_CAPTION | WS_THICKFRAME | WS_MAXIMIZEBOX` preserves Win11 Snap Layouts & shadows
        // - `WS_CLIPCHILDREN` prevents iced's DX12 swapchain from painting over child WebView2 HWNDs
        let current_style = GetWindowLongPtrW(hwnd, GWL_STYLE);
        let required_style = (WS_CAPTION.0
            | WS_THICKFRAME.0
            | WS_MINIMIZEBOX.0
            | WS_MAXIMIZEBOX.0
            | WS_SYSMENU.0
            | WS_CLIPCHILDREN.0) as isize;
        let _ = SetWindowLongPtrW(hwnd, GWL_STYLE, current_style | required_style);

        let installed = SetWindowSubclass(
            hwnd,
            Some(frameless_wnd_proc),
            SUBCLASS_ID,
            state_ptr as usize,
        );

        if !installed.as_bool() {
            drop(Box::from_raw(state_ptr));
            return Err(PlatformError::SubclassInstallFailed);
        }

        SUBCLASS_PTR.with(|slot| {
            *slot.borrow_mut() = Some(state_ptr);
        });

        // Trigger immediate `WM_NCCALCSIZE` recalculation without moving/resizing.
        let _ = SetWindowPos(
            hwnd,
            None,
            0,
            0,
            0,
            0,
            SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }

    Ok(())
}

/// Updates the synchronous `WM_SIZE` resize callback on the UI thread.
pub fn set_resize_callback(callback: ResizeCallback) {
    SUBCLASS_PTR.with(|slot| {
        if let Some(ptr) = *slot.borrow() {
            // SAFETY: `SUBCLASS_PTR` is exclusively written and dereferenced on the UI thread,
            // and cleared during `WM_NCDESTROY` before freeing the allocation.
            unsafe {
                (*ptr).on_resize = Some(callback);
            }
        }
    });
}

/// Registers a synchronous `WM_MOVE` callback (used to notify WebView2 of parent position changes).
pub fn set_move_callback(callback: MoveCallback) {
    SUBCLASS_PTR.with(|slot| {
        if let Some(ptr) = *slot.borrow() {
            // SAFETY: Exclusively accessed on the UI thread while subclass is alive.
            unsafe {
                (*ptr).on_move = Some(callback);
            }
        }
    });
}

/// Updates titlebar hit-test metrics dynamically (e.g. as tab count changes in Stage 2).
pub fn update_titlebar_metrics(metrics: TitlebarMetrics) {
    SUBCLASS_PTR.with(|slot| {
        if let Some(ptr) = *slot.borrow() {
            // SAFETY: Accessed solely on the UI thread while subclass is alive.
            unsafe {
                (*ptr).metrics = metrics;
            }
        }
    });
}

/// Extracts signed 16-bit `(x, y)` coordinates from a Win32 `LPARAM`.
#[inline]
const fn unpack_lparam_coords(lparam: LPARAM) -> (i32, i32) {
    let raw = lparam.0 as u32;
    let x = (raw & 0xFFFF) as u16 as i16 as i32;
    let y = ((raw >> 16) & 0xFFFF) as u16 as i16 as i32;
    (x, y)
}

unsafe extern "system" fn frameless_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _uid_subclass: usize,
    ref_data: usize,
) -> LRESULT {
    let state_ptr = ref_data as *mut SubclassState;

    match msg {
        WM_NCCALCSIZE if wparam.0 != 0 => {
            // Returning 0 removes the standard Windows titlebar while preserving
            // native borders/shadows/animations. When maximized, inset by the OS
            // frame thickness so client content does not clip past monitor edges.
            // SAFETY: `lparam` points to `NCCALCSIZE_PARAMS` whenever `wparam != 0`.
            unsafe {
                if IsZoomed(hwnd).as_bool() {
                    let params = &mut *(lparam.0 as *mut NCCALCSIZE_PARAMS);
                    let dpi = window_dpi(hwnd);
                    let pad = GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi);
                    let frame_x = GetSystemMetricsForDpi(SM_CXFRAME, dpi) + pad;
                    let frame_y = GetSystemMetricsForDpi(SM_CYFRAME, dpi) + pad;
                    params.rgrc[0].left += frame_x;
                    params.rgrc[0].top += frame_y;
                    params.rgrc[0].right -= frame_x;
                    params.rgrc[0].bottom -= frame_y;
                }
            }
            return LRESULT(0);
        }

        WM_NCHITTEST => {
            if let Some(hit) = unsafe { hit_test_frameless(hwnd, lparam, state_ptr) } {
                return LRESULT(hit as isize);
            }
        }

        // Because we return `HTMAXBUTTON` on the custom Maximize button to trigger
        // Windows 11 Snap Layouts on hover, intercept left-clicks on `HTMAXBUTTON`
        // so Windows doesn't paint a legacy classic titlebar button artifact.
        WM_NCLBUTTONDOWN if wparam.0 as u32 == HTMAXBUTTON => {
            return LRESULT(0);
        }
        WM_NCLBUTTONUP if wparam.0 as u32 == HTMAXBUTTON => {
            // SAFETY: Valid HWND; toggle maximize/restore via standard system command.
            unsafe {
                let cmd = if IsZoomed(hwnd).as_bool() {
                    SC_RESTORE
                } else {
                    SC_MAXIMIZE
                };
                let _ = SendMessageW(hwnd, WM_SYSCOMMAND, Some(WPARAM(cmd as usize)), Some(LPARAM(0)));
            }
            return LRESULT(0);
        }

        WM_MOVE => {
            let res = unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) };
            if !state_ptr.is_null() {
                // SAFETY: `state_ptr` is alive until `WM_NCDESTROY`.
                unsafe {
                    if let Some(cb) = &(*state_ptr).on_move {
                        cb();
                    }
                }
            }
            return res;
        }

        WM_SIZE | WM_DPICHANGED => {
            // Let the base window proc process resize first, then sync child WebView2 bounds.
            // SAFETY: Forwarding to `DefSubclassProc` with original parameters.
            let res = unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) };
            if !state_ptr.is_null() {
                // SAFETY: `state_ptr` is alive until `WM_NCDESTROY`.
                unsafe {
                    let state = &*state_ptr;
                    if let (Some(cb), Ok(geom)) =
                        (&state.on_resize, client_geometry(hwnd, state.metrics.chrome_height_logical))
                    {
                        cb(geom);
                    }
                }
            }
            return res;
        }

        WM_NCDESTROY => {
            SUBCLASS_PTR.with(|slot| {
                *slot.borrow_mut() = None;
            });
            // SAFETY: Removing our subclass and reclaiming the `Box<SubclassState>` exactly once.
            unsafe {
                let _ = RemoveWindowSubclass(hwnd, Some(frameless_wnd_proc), SUBCLASS_ID);
                if !state_ptr.is_null() {
                    drop(Box::from_raw(state_ptr));
                }
                return DefSubclassProc(hwnd, msg, wparam, lparam);
            }
        }

        _ => {}
    }

    // SAFETY: Standard Win32 subclass chain forwarding.
    unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
}

unsafe fn hit_test_frameless(
    hwnd: HWND,
    lparam: LPARAM,
    state_ptr: *mut SubclassState,
) -> Option<u32> {
    if state_ptr.is_null() {
        return None;
    }

    // SAFETY: Caller guarantees `hwnd` is valid and `state_ptr` is alive.
    let metrics = unsafe { (*state_ptr).metrics };
    let (screen_x, screen_y) = unpack_lparam_coords(lparam);
    let mut pt = POINT {
        x: screen_x,
        y: screen_y,
    };

    // SAFETY: Valid HWND and POINT pointer.
    if unsafe { !ScreenToClient(hwnd, &raw mut pt).as_bool() } {
        return None;
    }

    let mut client = RECT::default();
    // SAFETY: Valid HWND and RECT pointer.
    if unsafe { GetClientRect(hwnd, &raw mut client) }.is_err() {
        return None;
    }

    let width = client.right - client.left;
    let height = client.bottom - client.top;
    let dpi = window_dpi(hwnd);
    let maximized = is_window_maximized(hwnd);

    let border = logical_to_physical(metrics.resize_border_logical, dpi);
    let chrome_h = logical_to_physical(metrics.chrome_height_logical, dpi);
    let btn_w = logical_to_physical(metrics.control_button_width_logical, dpi);
    let controls_total_w = btn_w * metrics.control_button_count;
    let interactive_left_w = logical_to_physical(metrics.interactive_left_width_logical, dpi);
    let interactive_right_w =
        controls_total_w + logical_to_physical(metrics.interactive_right_extra_logical, dpi);

    // 1. Edge and corner resize grips when not maximized.
    if !maximized {
        let on_left = pt.x < border;
        let on_right = pt.x >= width - border;
        let on_top = pt.y < border;
        let on_bottom = pt.y >= height - border;

        match (on_left, on_right, on_top, on_bottom) {
            (true, _, true, _) => return Some(HTTOPLEFT),
            (_, true, true, _) => return Some(HTTOPRIGHT),
            (true, _, _, true) => return Some(HTBOTTOMLEFT),
            (_, true, _, true) => return Some(HTBOTTOMRIGHT),
            (true, _, _, _) => return Some(HTLEFT),
            (_, true, _, _) => return Some(HTRIGHT),
            (_, _, true, _) => return Some(HTTOP),
            (_, _, _, true) => return Some(HTBOTTOM),
            _ => {}
        }
    }

    // 2. Top chrome bar hit-testing (window controls & draggable caption).
    if pt.y >= 0 && pt.y < chrome_h {
        // Right-aligned window controls layout: [Minimize][Maximize][Close]
        if metrics.control_button_count >= 3 {
            let max_left = width - (btn_w * 2);
            let max_right = width - btn_w;
            if pt.x >= max_left && pt.x < max_right {
                // Returning `HTMAXBUTTON` activates Windows 11 Snap Layouts flyout on hover!
                return Some(HTMAXBUTTON);
            }
        }

        // Let Minimize, Close, and any right-side interactive controls (address bar)
        // pass through to iced for crisp hover/click/focus handling.
        if pt.x >= width - interactive_right_w {
            return Some(HTCLIENT);
        }

        // Interactive nav buttons + tabs on the left pass through to iced;
        // remaining empty strip drags the window via native Win32 HTCAPTION.
        if pt.x < interactive_left_w {
            return Some(HTCLIENT);
        }

        return Some(HTCAPTION);
    }

    Some(HTCLIENT)
}
