//! Win32 frameless window subclass (`SetWindowSubclass`) preserving full native
//! Windows 10/11 ergonomics:
//! - Pixel-accurate Maximize (`MONITORINFO::rcWork`, respecting taskbar on any monitor/DPI)
//! - True borderless Fullscreen (`F11` & HTML5 video fullscreen via `rcMonitor` + saved placement)
//! - Native edge resizing (`HTLEFT`/`HTRIGHT`/`HTTOP`/`HTBOTTOM` + corners)
//! - Native caption drag & double-click maximize (`HTCAPTION`)
//! - **Windows 11 Snap Layouts** flyout on hovering the Maximize button (`HTMAXBUTTON`)
//! - Synchronous `WM_SIZE` & `WM_MOVE` callbacks for zero-lag child WebView2 sync

use crate::system::clamp_window_bounds_to_monitor;
use crate::{PlatformError, PlatformResult};
use std::cell::RefCell;
use std::mem::size_of;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow, ScreenToClient,
};
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SetFocus, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent,
};
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    GWL_STYLE, GetClientRect, GetForegroundWindow, GetWindowLongPtrW, GetWindowPlacement, HTBOTTOM,
    HTBOTTOMLEFT, HTBOTTOMRIGHT, HTCAPTION, HTCLIENT, HTLEFT, HTMAXBUTTON, HTRIGHT, HTTOP,
    HTTOPLEFT, HTTOPRIGHT, HWND_TOP, IsIconic, IsZoomed, MINMAXINFO, NCCALCSIZE_PARAMS,
    SC_MAXIMIZE, SC_RESTORE, SW_MAXIMIZE, SW_MINIMIZE, SW_RESTORE, SW_SHOWMAXIMIZED,
    SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSIZE, SWP_NOZORDER,
    SendMessageW, SetForegroundWindow, SetWindowLongPtrW, SetWindowPlacement, SetWindowPos,
    ShowWindow, WINDOWPLACEMENT, WM_CLOSE, WM_DPICHANGED, WM_ENTERSIZEMOVE, WM_EXITSIZEMOVE,
    WM_GETMINMAXINFO, WM_MOUSEMOVE, WM_MOVE, WM_NCCALCSIZE, WM_NCDESTROY, WM_NCHITTEST,
    WM_NCLBUTTONDOWN, WM_NCLBUTTONUP, WM_SIZE, WM_SYSCOMMAND, WS_CAPTION, WS_CLIPCHILDREN,
    WS_MAXIMIZEBOX, WS_MINIMIZEBOX, WS_SYSMENU, WS_THICKFRAME,
};

const SUBCLASS_ID: usize = 0x5645_4C4F; // "VELO"
const STANDARD_DPI: u32 = 96;
/// Minimum interval between coalesced `WM_SIZE` / `WM_MOVE` WebView2 updates during live drags.
const DRAG_COALESCE_INTERVAL: Duration = Duration::from_millis(16);

/// Logical (96-DPI) layout metrics for both `ZenSidebar`, `ClassicTop`, and `Fullscreen` modes.
#[derive(Debug, Clone, Copy)]
pub struct TitlebarMetrics {
    /// Height of the top `WM_NCHITTEST` drag/controls strip in logical pixels (`30` Zen, `38` Classic, `0` Fullscreen).
    pub titlebar_height_logical: i32,
    /// Exact Y offset where the WebView2 viewport begins (`32` Zen, `82` Classic, `0` Fullscreen).
    pub viewport_top_logical: i32,
    /// Current logical width of the left vertical sidebar (`236`/`52` Zen, `0` Classic/Fullscreen).
    pub sidebar_width_logical: i32,
    /// Outer frame padding around the content viewport (`6` Zen, `0` Classic/Fullscreen).
    pub frame_padding_logical: i32,
    /// Invisible resize grip thickness around edges in logical pixels.
    pub resize_border_logical: i32,
    /// Width of each custom window control button (`—`, `□`, `×`) in logical pixels.
    pub control_button_width_logical: i32,
    /// Total number of right-aligned window control buttons (`3`, or `0` in fullscreen).
    pub control_button_count: i32,
    /// Interactive left region width in the titlebar row excluded from `HTCAPTION`.
    pub interactive_left_width_logical: i32,
    /// Extra interactive width immediately left of the window controls excluded from `HTCAPTION`.
    pub interactive_right_extra_logical: i32,
    /// Extra right inset (logical px) reserved for docked panels (e.g. `[•••]` menu / Downloads)
    /// so the live WebView2 page stays visible right beside the panel instead of disappearing.
    pub panel_right_inset_logical: i32,
    /// Extra left inset (logical px) reserved for docked panels in Zen Sidebar mode.
    pub panel_left_inset_logical: i32,
    /// Bottom status-bar height (logical px) reserved for the bottom-right RAM/FPS badge (`24` when shown, `0` when hidden/fullscreen).
    pub status_bar_height_logical: i32,
    /// True when the window is in borderless `F11` / HTML5 video fullscreen mode.
    pub fullscreen: bool,
}

impl Default for TitlebarMetrics {
    fn default() -> Self {
        Self {
            titlebar_height_logical: 30,
            viewport_top_logical: 32,
            sidebar_width_logical: 236,
            frame_padding_logical: 6,
            resize_border_logical: 6,
            control_button_width_logical: 44,
            control_button_count: 3,
            interactive_left_width_logical: 236,
            interactive_right_extra_logical: 0,
            panel_right_inset_logical: 0,
            panel_left_inset_logical: 0,
            status_bar_height_logical: 0,
            fullscreen: false,
        }
    }
}

/// Physical client-area geometry passed to resize subscribers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClientGeometry {
    pub width: i32,
    pub height: i32,
    pub dpi: u32,
    pub viewport_top_physical: i32,
    pub sidebar_width_physical: i32,
    pub frame_padding_physical: i32,
    pub panel_left_inset_physical: i32,
    pub panel_right_inset_physical: i32,
    pub status_bar_height_physical: i32,
}

impl ClientGeometry {
    /// Physical rectangle for the WebView2 viewport.
    #[must_use]
    pub const fn viewport_rect(self) -> RECT {
        let left = self.sidebar_width_physical
            + self.frame_padding_physical
            + self.panel_left_inset_physical;
        let top = if self.viewport_top_physical < self.height {
            self.viewport_top_physical
        } else {
            self.height
        };
        let right_edge = self.width - self.frame_padding_physical - self.panel_right_inset_physical;
        let right = if right_edge > left { right_edge } else { left };
        let bottom_edge =
            self.height - self.frame_padding_physical - self.status_bar_height_physical;
        let bottom = if bottom_edge > top { bottom_edge } else { top };
        RECT {
            left,
            top,
            right,
            bottom,
        }
    }
}

type ResizeCallback = Box<dyn Fn(ClientGeometry)>;
type MoveCallback = Box<dyn Fn()>;
type EdgeHoverCallback = Box<dyn Fn(bool)>;

struct SavedFullscreenState {
    style: isize,
    placement: WINDOWPLACEMENT,
}

struct SubclassState {
    metrics: TitlebarMetrics,
    on_resize: Option<ResizeCallback>,
    on_move: Option<MoveCallback>,
    on_edge_hover: Option<EdgeHoverCallback>,
    tracking_mouse_leave: bool,
    edge_revealed: bool,
    saved_before_fullscreen: Option<SavedFullscreenState>,
    /// Between `WM_ENTERSIZEMOVE` and `WM_EXITSIZEMOVE`, while the user drags an edge.
    in_size_move: bool,
    last_resize_dispatch: Option<Instant>,
    last_move_dispatch: Option<Instant>,
}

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

/// Returns the current physical client geometry for `hwnd` using `metrics`.
pub fn client_geometry(hwnd: HWND, metrics: TitlebarMetrics) -> PlatformResult<ClientGeometry> {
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
        viewport_top_physical: logical_to_physical(metrics.viewport_top_logical, dpi),
        sidebar_width_physical: logical_to_physical(metrics.sidebar_width_logical, dpi),
        frame_padding_physical: logical_to_physical(metrics.frame_padding_logical, dpi),
        panel_left_inset_physical: logical_to_physical(metrics.panel_left_inset_logical, dpi),
        panel_right_inset_physical: logical_to_physical(metrics.panel_right_inset_logical, dpi),
        status_bar_height_physical: logical_to_physical(metrics.status_bar_height_logical, dpi),
    })
}

/// Returns whether `hwnd` is currently maximized.
#[must_use]
pub fn is_window_maximized(hwnd: HWND) -> bool {
    if hwnd.is_invalid() {
        return false;
    }
    // SAFETY: Valid HWND.
    unsafe {
        if IsZoomed(hwnd).as_bool() {
            return true;
        }
        let mut wp = WINDOWPLACEMENT {
            length: size_of::<WINDOWPLACEMENT>() as u32,
            ..WINDOWPLACEMENT::default()
        };
        GetWindowPlacement(hwnd, &raw mut wp).is_ok() && wp.showCmd == SW_SHOWMAXIMIZED.0 as u32
    }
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

/// Enters or exits true borderless Windows fullscreen (`rcMonitor`), preserving and
/// restoring exact previous `WINDOWPLACEMENT` and window style bits cleanly.
pub fn set_window_fullscreen(hwnd: HWND, fullscreen: bool) {
    if hwnd.is_invalid() {
        return;
    }

    SUBCLASS_PTR.with(|slot| {
        let Some(ptr) = *slot.borrow() else {
            return;
        };

        // SAFETY: Accessed exclusively on the UI thread while subclass is alive.
        unsafe {
            let state = &mut *ptr;
            state.metrics.fullscreen = fullscreen;

            if fullscreen {
                if state.saved_before_fullscreen.is_none() {
                    let style = GetWindowLongPtrW(hwnd, GWL_STYLE);
                    let mut placement = WINDOWPLACEMENT {
                        length: size_of::<WINDOWPLACEMENT>() as u32,
                        ..WINDOWPLACEMENT::default()
                    };
                    let _ = GetWindowPlacement(hwnd, &raw mut placement);
                    state.saved_before_fullscreen = Some(SavedFullscreenState { style, placement });
                }

                let mut mi = MONITORINFO {
                    cbSize: size_of::<MONITORINFO>() as u32,
                    ..MONITORINFO::default()
                };
                let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
                if GetMonitorInfoW(monitor, &raw mut mi).as_bool() {
                    let style = GetWindowLongPtrW(hwnd, GWL_STYLE);
                    let frameless_mask =
                        !((WS_CAPTION.0 | WS_THICKFRAME.0 | WS_MINIMIZEBOX.0 | WS_MAXIMIZEBOX.0)
                            as isize);
                    let _ = SetWindowLongPtrW(hwnd, GWL_STYLE, style & frameless_mask);
                    let r = mi.rcMonitor;
                    let _ = SetWindowPos(
                        hwnd,
                        Some(HWND_TOP),
                        r.left,
                        r.top,
                        r.right - r.left,
                        r.bottom - r.top,
                        SWP_NOOWNERZORDER | SWP_FRAMECHANGED,
                    );
                }
            } else if let Some(saved) = state.saved_before_fullscreen.take() {
                let _ = SetWindowLongPtrW(hwnd, GWL_STYLE, saved.style);
                let _ = SetWindowPlacement(hwnd, &raw const saved.placement);
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOOWNERZORDER | SWP_FRAMECHANGED,
                );
            }
        }
    });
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

/// Returns Win32 keyboard focus to the parent `iced` window.
pub fn focus_window(hwnd: HWND) {
    if !hwnd.is_invalid() {
        // SAFETY: Valid HWND on the UI thread.
        unsafe {
            let _ = SetFocus(Some(hwnd));
        }
    }
}

/// Restores the window if minimized and brings it to the foreground (single-instance activation).
pub fn bring_window_to_foreground(hwnd: HWND) {
    if hwnd.is_invalid() {
        return;
    }
    // SAFETY: Valid HWND on the UI thread.
    unsafe {
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(Some(hwnd));
    }
}

/// Returns `true` when this window is currently minimized (`IsIconic`).
#[must_use]
pub fn is_window_minimized(hwnd: HWND) -> bool {
    if hwnd.is_invalid() {
        return false;
    }
    // SAFETY: Valid HWND.
    unsafe { IsIconic(hwnd).as_bool() }
}

/// Returns `true` when this window is currently the active foreground window.
#[must_use]
pub fn is_window_focused(hwnd: HWND) -> bool {
    if hwnd.is_invalid() {
        return false;
    }
    // SAFETY: Read-only Win32 query.
    unsafe { GetForegroundWindow() == hwnd }
}

/// Reads the normal (restored) window bounds and maximize state for session persistence.
#[must_use]
pub fn get_window_bounds(hwnd: HWND) -> Option<(i32, i32, u32, u32, bool)> {
    if hwnd.is_invalid() {
        return None;
    }
    let mut wp = WINDOWPLACEMENT {
        length: size_of::<WINDOWPLACEMENT>() as u32,
        ..WINDOWPLACEMENT::default()
    };
    // SAFETY: Valid HWND and initialized `WINDOWPLACEMENT::length`.
    unsafe { GetWindowPlacement(hwnd, &raw mut wp).ok()? };
    let r = wp.rcNormalPosition;
    let width = (r.right - r.left).max(760) as u32;
    let height = (r.bottom - r.top).max(480) as u32;
    let maximized = is_window_maximized(hwnd);
    Some((r.left, r.top, width, height, maximized))
}

/// Restores saved window position/size onto the nearest connected monitor work-area
/// (guaranteeing the window never opens off-screen after unplugging an external display).
pub fn restore_window_bounds(hwnd: HWND, x: i32, y: i32, width: u32, height: u32, maximized: bool) {
    if hwnd.is_invalid() {
        return;
    }
    let (cx, cy, cw, ch) = clamp_window_bounds_to_monitor(x, y, width, height);
    // SAFETY: Valid HWND on the UI thread.
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            None,
            cx,
            cy,
            cw as i32,
            ch as i32,
            SWP_NOZORDER | SWP_NOOWNERZORDER | SWP_NOACTIVATE,
        );
        if maximized {
            let _ = ShowWindow(hwnd, SW_MAXIMIZE);
        }
    }
}

/// Installs the frameless Win32 subclass on `hwnd`, ensuring native resize,
/// Aero Snap, Windows 11 Snap Layouts, and accurate maximize/fullscreen bounds.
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
        on_edge_hover: None,
        tracking_mouse_leave: false,
        edge_revealed: false,
        saved_before_fullscreen: None,
        in_size_move: false,
        last_resize_dispatch: None,
        last_move_dispatch: None,
    });
    let state_ptr = Box::into_raw(state);

    // SAFETY: `hwnd` is validated non-null, `frameless_wnd_proc` matches `SUBCLASSPROC`,
    // and `state_ptr` lives until `WM_NCDESTROY` frees it.
    unsafe {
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
            // SAFETY: Accessed solely on the UI thread while subclass is alive.
            unsafe {
                (*ptr).on_resize = Some(callback);
            }
        }
    });
}

/// Registers a synchronous `WM_MOVE` callback.
pub fn set_move_callback(callback: MoveCallback) {
    SUBCLASS_PTR.with(|slot| {
        if let Some(ptr) = *slot.borrow() {
            // SAFETY: Accessed solely on the UI thread while subclass is alive.
            unsafe {
                (*ptr).on_move = Some(callback);
            }
        }
    });
}

/// Registers an event-driven (`WM_MOUSEMOVE` + `TrackMouseEvent`) edge-hover callback
/// for Compact Mode (`Alt+C`) — zero polling timers, 0% idle CPU.
pub fn set_edge_hover_callback(callback: EdgeHoverCallback) {
    SUBCLASS_PTR.with(|slot| {
        if let Some(ptr) = *slot.borrow() {
            // SAFETY: Accessed solely on the UI thread while subclass is alive.
            unsafe {
                (*ptr).on_edge_hover = Some(callback);
            }
        }
    });
}

/// Updates titlebar hit-test & viewport metrics dynamically (sidebar toggle, layout switch, fullscreen).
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
        WM_GETMINMAXINFO => {
            // Clamp maximized frameless bounds strictly to `rcWork` so Windows never
            // adds the classic 7-8px off-screen frame overhang when maximized.
            let is_fullscreen = !state_ptr.is_null() && unsafe { (*state_ptr).metrics.fullscreen };
            if !is_fullscreen && lparam.0 != 0 {
                // SAFETY: `lparam` points to `MINMAXINFO` on `WM_GETMINMAXINFO`.
                unsafe {
                    let mut mi = MONITORINFO {
                        cbSize: size_of::<MONITORINFO>() as u32,
                        ..MONITORINFO::default()
                    };
                    let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
                    if GetMonitorInfoW(monitor, &raw mut mi).as_bool() {
                        let mmi = &mut *(lparam.0 as *mut MINMAXINFO);
                        let work = mi.rcWork;
                        let mon = mi.rcMonitor;
                        mmi.ptMaxPosition.x = work.left - mon.left;
                        mmi.ptMaxPosition.y = work.top - mon.top;
                        mmi.ptMaxSize.x = work.right - work.left;
                        mmi.ptMaxSize.y = work.bottom - work.top;
                    }
                }
                return LRESULT(0);
            }
        }

        WM_MOUSEMOVE => {
            if !state_ptr.is_null() {
                // SAFETY: Event-driven Compact Mode edge reveal (`WM_MOUSEMOVE` + `TrackMouseEvent`).
                unsafe {
                    let state = &mut *state_ptr;
                    if let Some(cb) = &state.on_edge_hover {
                        if !state.tracking_mouse_leave {
                            let mut tme = TRACKMOUSEEVENT {
                                cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                                dwFlags: TME_LEAVE,
                                hwndTrack: hwnd,
                                dwHoverTime: 0,
                            };
                            if TrackMouseEvent(&raw mut tme).is_ok() {
                                state.tracking_mouse_leave = true;
                            }
                        }
                        let (x, y) = unpack_lparam_coords(lparam);
                        let dpi = window_dpi(hwnd);
                        let trigger_zone = logical_to_physical(10, dpi);
                        let hide_zone_x = logical_to_physical(
                            state.metrics.sidebar_width_logical.max(240) + 12,
                            dpi,
                        );
                        let hide_zone_y = logical_to_physical(96, dpi);
                        if !state.edge_revealed && (x <= trigger_zone || y <= trigger_zone) {
                            state.edge_revealed = true;
                            cb(true);
                        } else if state.edge_revealed && x > hide_zone_x && y > hide_zone_y {
                            state.edge_revealed = false;
                            cb(false);
                        }
                    }
                }
            }
        }

        WM_MOUSELEAVE => {
            if !state_ptr.is_null() {
                // SAFETY: Reset mouse-leave tracker cleanly without polling.
                unsafe {
                    let state = &mut *state_ptr;
                    state.tracking_mouse_leave = false;
                    if state.edge_revealed
                        && let Some(cb) = &state.on_edge_hover
                    {
                        state.edge_revealed = false;
                        cb(false);
                    }
                }
            }
        }

        WM_NCCALCSIZE if wparam.0 != 0 => {
            // SAFETY: `lparam` points to `NCCALCSIZE_PARAMS` whenever `wparam != 0`.
            unsafe {
                let is_fullscreen = !state_ptr.is_null() && (*state_ptr).metrics.fullscreen;
                let params = &mut *(lparam.0 as *mut NCCALCSIZE_PARAMS);

                if is_fullscreen {
                    // True borderless fullscreen: cover the entire monitor (`rcMonitor`).
                    let mut mi = MONITORINFO {
                        cbSize: size_of::<MONITORINFO>() as u32,
                        ..MONITORINFO::default()
                    };
                    let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
                    if GetMonitorInfoW(monitor, &raw mut mi).as_bool() {
                        params.rgrc[0] = mi.rcMonitor;
                    }
                } else if is_window_maximized(hwnd) {
                    // Maximized: snap cleanly to the monitor's taskbar-aware work area (`rcWork`).
                    let mut mi = MONITORINFO {
                        cbSize: size_of::<MONITORINFO>() as u32,
                        ..MONITORINFO::default()
                    };
                    let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
                    if GetMonitorInfoW(monitor, &raw mut mi).as_bool() {
                        params.rgrc[0] = mi.rcWork;
                    }
                }
            }
            return LRESULT(0);
        }

        WM_NCHITTEST => {
            if let Some(hit) = unsafe { hit_test_frameless(hwnd, lparam, state_ptr) } {
                return LRESULT(hit as isize);
            }
        }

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
                let _ = SendMessageW(
                    hwnd,
                    WM_SYSCOMMAND,
                    Some(WPARAM(cmd as usize)),
                    Some(LPARAM(0)),
                );
            }
            return LRESULT(0);
        }

        WM_MOVE => {
            let res = unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) };
            if !state_ptr.is_null() {
                // SAFETY: `state_ptr` is alive until `WM_NCDESTROY`.
                unsafe {
                    let state = &mut *state_ptr;
                    let now = Instant::now();
                    let due = state
                        .last_move_dispatch
                        .is_none_or(|t| now.saturating_duration_since(t) >= DRAG_COALESCE_INTERVAL);
                    if due && let Some(cb) = &state.on_move {
                        state.last_move_dispatch = Some(now);
                        cb();
                    }
                }
            }
            return res;
        }

        WM_SIZE | WM_DPICHANGED => {
            let res = unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) };
            if !state_ptr.is_null() {
                // SAFETY: `state_ptr` is alive until `WM_NCDESTROY`.
                unsafe {
                    let state = &mut *state_ptr;
                    let now = Instant::now();
                    // Only a live drag may skip a size, because `WM_EXITSIZEMOVE` follows it.
                    // Maximize, restore and fullscreen send their final size just once.
                    let due = msg == WM_DPICHANGED
                        || !state.in_size_move
                        || state.last_resize_dispatch.is_none_or(|t| {
                            now.saturating_duration_since(t) >= DRAG_COALESCE_INTERVAL
                        });
                    if due
                        && !IsIconic(hwnd).as_bool()
                        && let (Some(cb), Ok(geom)) =
                            (&state.on_resize, client_geometry(hwnd, state.metrics))
                    {
                        state.last_resize_dispatch = Some(now);
                        cb(geom);
                    }
                }
            }
            return res;
        }

        WM_ENTERSIZEMOVE => {
            if !state_ptr.is_null() {
                // SAFETY: `state_ptr` is alive until `WM_NCDESTROY`.
                unsafe {
                    (*state_ptr).in_size_move = true;
                }
            }
        }

        WM_EXITSIZEMOVE => {
            let res = unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) };
            if !state_ptr.is_null() {
                // SAFETY: Final exact flush after interactive window move/resize finishes.
                unsafe {
                    let state = &mut *state_ptr;
                    state.in_size_move = false;
                    if let (Some(cb), Ok(geom)) =
                        (&state.on_resize, client_geometry(hwnd, state.metrics))
                    {
                        state.last_resize_dispatch = Some(Instant::now());
                        cb(geom);
                    }
                    if let Some(cb) = &state.on_move {
                        state.last_move_dispatch = Some(Instant::now());
                        cb();
                    }
                }
            }
            return res;
        }

        WM_NCDESTROY => {
            SUBCLASS_PTR.with(|slot| {
                *slot.borrow_mut() = None;
            });
            // SAFETY: Removing our subclass and reclaiming `Box<SubclassState>` exactly once.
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
    if metrics.fullscreen {
        return Some(HTCLIENT);
    }

    let (screen_x, screen_y) = unpack_lparam_coords(lparam);
    let mut pt = POINT {
        x: screen_x,
        y: screen_y,
    };

    if unsafe { !ScreenToClient(hwnd, &raw mut pt).as_bool() } {
        return None;
    }

    let mut client = RECT::default();
    if unsafe { GetClientRect(hwnd, &raw mut client) }.is_err() {
        return None;
    }

    let width = client.right - client.left;
    let height = client.bottom - client.top;
    let dpi = window_dpi(hwnd);
    let maximized = is_window_maximized(hwnd);

    let border = logical_to_physical(metrics.resize_border_logical, dpi);
    let titlebar_h = logical_to_physical(metrics.titlebar_height_logical, dpi);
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

    // 2. Top titlebar row hit-testing (window controls & draggable caption).
    if pt.y >= 0 && pt.y < titlebar_h {
        if metrics.control_button_count >= 3 {
            let max_left = width - (btn_w * 2);
            let max_right = width - btn_w;
            if pt.x >= max_left && pt.x < max_right {
                // Triggers Windows 11 Snap Layouts flyout on hover!
                return Some(HTMAXBUTTON);
            }
        }

        if pt.x >= width - interactive_right_w {
            return Some(HTCLIENT);
        }

        if pt.x < interactive_left_w {
            return Some(HTCLIENT);
        }

        return Some(HTCAPTION);
    }

    Some(HTCLIENT)
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WS_OVERLAPPEDWINDOW,
    };
    use windows_core::w;

    /// Maximize, restore and fullscreen change the size once, often within a few
    /// milliseconds. Dropping the last one left a strip of the window without content.
    #[test]
    fn every_size_change_outside_a_drag_reaches_the_viewport() {
        let seen = Rc::new(RefCell::new(Vec::new()));
        let sink = Rc::clone(&seen);
        let metrics = TitlebarMetrics {
            titlebar_height_logical: 0,
            viewport_top_logical: 0,
            sidebar_width_logical: 0,
            frame_padding_logical: 0,
            resize_border_logical: 6,
            control_button_width_logical: 0,
            control_button_count: 0,
            interactive_left_width_logical: 0,
            interactive_right_extra_logical: 0,
            panel_right_inset_logical: 0,
            panel_left_inset_logical: 0,
            status_bar_height_logical: 0,
            fullscreen: false,
        };
        // SAFETY: a hidden system-class window created, used and destroyed on this thread.
        unsafe {
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("STATIC"),
                None,
                WS_OVERLAPPEDWINDOW,
                0,
                0,
                800,
                600,
                None,
                None,
                None,
                None,
            )
            .expect("window");
            install_frameless_subclass(
                hwnd,
                metrics,
                Some(Box::new(move |geom| sink.borrow_mut().push(geom))),
            )
            .expect("subclass");

            for (width, height) in [(1400, 900), (800, 600), (1233, 777)] {
                SetWindowPos(
                    hwnd,
                    None,
                    0,
                    0,
                    width,
                    height,
                    SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
                )
                .expect("resize");
                let mut client = RECT::default();
                GetClientRect(hwnd, &raw mut client).expect("client size");
                let last = *seen.borrow().last().expect("resize callback");
                assert_eq!(last.viewport_rect(), client);
            }
            DestroyWindow(hwnd).expect("destroy");
        }
    }
}
