//! One velo-web tab: a child window that shows frames and collects input, and a thread
//! that owns the engine.
//!
//! The engine never runs on the UI thread, so a slow page or network cannot freeze the
//! browser window, and a crash inside a page ends only that page's thread.

use std::cell::Cell;
use std::ffi::c_void;
use std::mem::size_of;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU8, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, Once};
use std::time::{Duration, Instant};
use tracing::{debug, error};
use velo_core::WebColorScheme;
use velo_engine::{
    BrowserShortcut, EngineError, EngineEvent, EngineInputSink, EngineResult, MouseButton,
    RenderEngine, ViewportBounds,
};
use velo_paint::{D2DCompositor, Framebuffer};
use velo_runtime::{CursorKind, NavigationGate, SharedNetwork, VeloNativeEngine};
use velo_win_platform::frameless::{logical_to_physical, window_dpi};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateSolidBrush, DeleteObject, EndPaint, FillRect, InvalidateRect, PAINTSTRUCT,
    ScreenToClient,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SetFocus, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA, GetClientRect, GetParent,
    GetWindowLongPtrW, HTCLIENT, HTTRANSPARENT, IDC_ARROW, IDC_HAND, IDC_IBEAM, IsZoomed,
    LoadCursorW, RegisterClassW, SW_HIDE, SW_SHOWNA, SWP_NOACTIVATE, SWP_NOZORDER, SetCursor,
    SetWindowLongPtrW, SetWindowPos, ShowWindow, WHEEL_DELTA, WINDOW_EX_STYLE,
    WM_DPICHANGED_AFTERPARENT, WM_ERASEBKGND, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN,
    WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCDESTROY, WM_NCHITTEST, WM_PAINT,
    WM_SETCURSOR, WM_SHOWWINDOW, WM_SIZE, WM_XBUTTONUP, WNDCLASSW, WS_CHILD, WS_CLIPSIBLINGS,
};
use windows_core::{PCWSTR, w};

const CLASS: PCWSTR = w!("VeloWebSurface");
/// CSS pixels one mouse wheel notch scrolls, the same as other browsers.
const WHEEL_STEP: f32 = 100.0;
/// Layout and script recursion on deep pages needs more than the default 2 MB. Only the
/// address range is reserved; memory is committed as it is used.
const ENGINE_STACK_BYTES: usize = 32 * 1024 * 1024;
const VIDEO_FRAME: Duration = Duration::from_millis(8);
const VISIBLE_TICK: Duration = Duration::from_millis(16);
const HIDDEN_TICK: Duration = Duration::from_millis(250);
const RESIZE_GRIP_LOGICAL: i32 = 6;
const COMPACT_REVEAL_LOGICAL: i32 = 10;

const MK_SHIFT: usize = 0x04;
const MK_CONTROL: usize = 0x08;
const XBUTTON_BACK: usize = 1;

pub type EventSink = Arc<dyn Fn(EngineEvent) + Send + Sync>;

/// How much of the parent's edge the surface leaves to the browser window.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct EdgePolicy {
    pub fullscreen: bool,
    pub compact_chrome_hidden: bool,
}

thread_local! {
    static EDGES: Cell<EdgePolicy> = const { Cell::new(EdgePolicy {
        fullscreen: false,
        compact_chrome_hidden: false,
    }) };
}

pub fn set_edge_policy(policy: EdgePolicy) {
    EDGES.set(policy);
}

/// Logical width of the parent's edge that stays resizable or reveals the hidden toolbar.
const fn edge_zone(policy: EdgePolicy, maximized: bool) -> i32 {
    if policy.fullscreen {
        0
    } else if policy.compact_chrome_hidden {
        COMPACT_REVEAL_LOGICAL
    } else if maximized {
        0
    } else {
        RESIZE_GRIP_LOGICAL
    }
}

/// Engine viewport for a child window: exactly its client area in physical pixels, and
/// the monitor's scale. `None` while the window has no area (minimized).
#[must_use]
pub fn engine_viewport(client: RECT, dpi: u32) -> Option<(ViewportBounds, f32)> {
    let width = u32::try_from(client.right - client.left).ok()?;
    let height = u32::try_from(client.bottom - client.top).ok()?;
    (width > 0 && height > 0).then(|| (ViewportBounds::new(0, 0, width, height), dpi as f32 / 96.0))
}

#[derive(Debug, PartialEq)]
enum Command {
    Navigate(u64, String),
    Reload(u64, bool),
    Back(u64),
    Forward(u64),
    Viewport(ViewportBounds, f32),
    Zoom(f32),
    Visible(bool),
    Scheme(WebColorScheme),
    LowMemory(bool),
    Suspend,
    Resume,
    PointerMove(f32, f32),
    PointerDown(f32, f32, MouseButton),
    PointerUp(f32, f32, MouseButton),
    Wheel(f32, f32),
    Key(&'static str),
    Text(String),
    Find(String, bool),
}

/// Merges queued input so a busy page catches up in one step instead of replaying it.
fn coalesce(commands: impl IntoIterator<Item = Command>) -> Vec<Command> {
    let mut merged: Vec<Command> = Vec::new();
    for command in commands {
        match (merged.last_mut(), command) {
            (Some(Command::Wheel(x, y)), Command::Wheel(dx, dy)) => {
                *x += dx;
                *y += dy;
            }
            (Some(last @ Command::PointerMove(..)), next @ Command::PointerMove(..))
            | (Some(last @ Command::Viewport(..)), next @ Command::Viewport(..)) => *last = next,
            (_, next) => merged.push(next),
        }
    }
    merged
}

/// State both the window and the engine thread touch.
#[derive(Default)]
struct Shared {
    frame: Mutex<Option<Arc<Framebuffer>>>,
    cursor: AtomicU8,
    window: AtomicIsize,
    /// The last navigation failed, so the browser shows an error screen instead of the page.
    failed: AtomicBool,
}

impl Shared {
    fn frame(&self) -> Option<Arc<Framebuffer>> {
        self.frame.lock().ok()?.clone()
    }

    fn present(&self, frame: Arc<Framebuffer>) {
        if let Ok(mut slot) = self.frame.lock() {
            *slot = Some(frame);
        }
        let window = self.window.load(Ordering::Acquire);
        if window != 0 {
            // SAFETY: only schedules a repaint on the window's own thread; a window that
            // was destroyed meanwhile rejects the call.
            unsafe {
                let _ = InvalidateRect(Some(HWND(window as *mut c_void)), None, false);
            }
        }
    }
}

struct Worker {
    engine: VeloNativeEngine,
    shared: Arc<Shared>,
    events: EventSink,
    bounds: ViewportBounds,
    monitor_scale: f32,
    zoom: f32,
    visible: bool,
    suspended: bool,
    presented: u64,
    last_tick: Instant,
}

impl Worker {
    fn run(&mut self, commands: &Receiver<Command>) {
        loop {
            let first = match self.tick_interval() {
                None => match commands.recv() {
                    Ok(command) => Some(command),
                    Err(_) => return,
                },
                Some(wait) => match commands.recv_timeout(wait) {
                    Ok(command) => Some(command),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => return,
                },
            };
            for command in coalesce(first.into_iter().chain(commands.try_iter())) {
                if let Err(err) = self.apply(command) {
                    debug!(%err, "velo-web command failed");
                }
            }
            if !self.suspended && self.engine.needs_tick() {
                self.tick();
            }
            self.publish();
        }
    }

    /// Time until the page needs attention, or `None` to sleep until the next command.
    fn tick_interval(&self) -> Option<Duration> {
        if self.suspended || !self.engine.needs_tick() {
            return None;
        }
        Some(if !self.visible {
            HIDDEN_TICK
        } else if self.engine.playing() {
            VIDEO_FRAME
        } else {
            VISIBLE_TICK
        })
    }

    fn tick(&mut self) {
        let elapsed = self.last_tick.elapsed().as_secs_f64().min(0.25);
        self.last_tick = Instant::now();
        if let Err(err) = self.engine.tick_event_loop(1) {
            debug!(%err, "velo-web event loop");
        }
        if self.engine.playing()
            && let Err(err) = self.engine.advance_media(elapsed)
        {
            debug!(%err, "velo-web media");
        }
    }

    fn publish(&mut self) {
        if let Some((serial, frame)) = self.engine.shared_frame()
            && serial != self.presented
        {
            self.presented = serial;
            self.shared.present(frame);
        }
    }

    fn apply(&mut self, command: Command) -> EngineResult<()> {
        let engine = &self.engine;
        match command {
            Command::Navigate(generation, url) => {
                engine.begin_generation(generation);
                engine.navigate(&url)
            }
            Command::Reload(generation, hard) => {
                engine.begin_generation(generation);
                if hard {
                    engine.hard_reload()
                } else {
                    engine.reload()
                }
            }
            Command::Back(generation) => {
                engine.begin_generation(generation);
                // Back from an error screen returns to the page that is still loaded.
                if self.shared.failed.swap(false, Ordering::Relaxed) && engine.announce_page() {
                    return Ok(());
                }
                engine.go_back()
            }
            Command::Forward(generation) => {
                engine.begin_generation(generation);
                engine.go_forward()
            }
            Command::Viewport(bounds, scale) => {
                self.bounds = bounds;
                self.monitor_scale = scale;
                engine.set_viewport(bounds, scale * self.zoom)
            }
            Command::Zoom(zoom) => {
                self.zoom = zoom;
                engine.set_viewport(self.bounds, self.monitor_scale * zoom)
            }
            Command::Visible(visible) => {
                self.visible = visible;
                engine.set_visible(visible)
            }
            Command::Scheme(scheme) => engine.set_color_scheme(scheme),
            Command::LowMemory(low) => engine.set_low_memory_mode(low),
            Command::Suspend => {
                self.suspended = true;
                engine.try_suspend()
            }
            Command::Resume => {
                self.suspended = false;
                engine.resume()
            }
            Command::PointerMove(x, y) => {
                engine.on_pointer_move(x, y)?;
                let cursor = match engine.cursor_at(x, y) {
                    CursorKind::Arrow => 0,
                    CursorKind::Hand => 1,
                    CursorKind::Text => 2,
                };
                self.shared.cursor.store(cursor, Ordering::Relaxed);
                Ok(())
            }
            Command::PointerDown(x, y, button) => engine.on_pointer_down(x, y, button),
            Command::PointerUp(x, y, button) => engine.on_pointer_up(x, y, button),
            Command::Wheel(x, y) => engine.on_wheel(x, y),
            Command::Key(key) => engine.on_key(key, true),
            Command::Text(text) => {
                if engine.insert_text(&text)? {
                    Ok(())
                } else {
                    engine.on_key(&text, true)
                }
            }
            Command::Find(query, forward) => {
                let (active_match, total_matches) = engine.find_text(&query, forward);
                (self.events)(EngineEvent::FindResult {
                    active_match,
                    total_matches,
                });
                Ok(())
            }
        }
    }
}

/// Everything the window procedure needs, owned by the window itself.
struct Surface {
    commands: Sender<Command>,
    shared: Arc<Shared>,
    events: EventSink,
    compositor: D2DCompositor,
    background: COLORREF,
    tracking_leave: Cell<bool>,
}

impl Surface {
    fn send(&self, command: Command) {
        let _ = self.commands.send(command);
    }

    fn sync_viewport(&self, hwnd: HWND) {
        let mut client = RECT::default();
        // SAFETY: called on the thread that owns `hwnd`; `client` is a valid out-pointer.
        if unsafe { GetClientRect(hwnd, &raw mut client) }.is_ok()
            && let Some((bounds, scale)) = engine_viewport(client, window_dpi(hwnd))
        {
            self.send(Command::Viewport(bounds, scale));
        }
    }

    fn paint(&self, hwnd: HWND) {
        let mut paint = PAINTSTRUCT::default();
        // SAFETY: standard paint cycle on the owning thread; the brush is freed after use.
        unsafe {
            let dc = BeginPaint(hwnd, &raw mut paint);
            let presented = self.shared.frame().is_some_and(|frame| {
                self.compositor
                    .present(hwnd, &frame)
                    .inspect_err(|err| debug!(%err, "present"))
                    .is_ok()
            });
            if !presented {
                let mut client = RECT::default();
                if GetClientRect(hwnd, &raw mut client).is_ok() {
                    let brush = CreateSolidBrush(self.background);
                    FillRect(dc, &raw const client, brush);
                    let _ = DeleteObject(brush.into());
                }
            }
            let _ = EndPaint(hwnd, &raw const paint);
        }
    }

    fn pointer_down(&self, hwnd: HWND, lparam: LPARAM, button: MouseButton) {
        // Keyboard input keeps going through the main window, which owns the shortcuts.
        // SAFETY: `hwnd` is a live child on this thread.
        unsafe {
            if let Ok(parent) = GetParent(hwnd) {
                let _ = SetFocus(Some(parent));
            }
        }
        (self.events)(EngineEvent::WebViewFocused);
        let (x, y) = point(lparam);
        self.send(Command::PointerDown(x as f32, y as f32, button));
    }

    fn wheel(&self, wparam: WPARAM, horizontal: bool) {
        let notches = f32::from((wparam.0 >> 16) as u16 as i16) / WHEEL_DELTA as f32;
        if wparam.0 & MK_CONTROL != 0 {
            (self.events)(EngineEvent::Shortcut(if notches > 0.0 {
                BrowserShortcut::ZoomIn
            } else {
                BrowserShortcut::ZoomOut
            }));
        } else if horizontal {
            self.send(Command::Wheel(notches * WHEEL_STEP, 0.0));
        } else if wparam.0 & MK_SHIFT != 0 {
            self.send(Command::Wheel(-notches * WHEEL_STEP, 0.0));
        } else {
            self.send(Command::Wheel(0.0, -notches * WHEEL_STEP));
        }
    }
}

const fn point(lparam: LPARAM) -> (i32, i32) {
    (
        lparam.0 as u16 as i16 as i32,
        (lparam.0 >> 16) as u16 as i16 as i32,
    )
}

/// Whether a screen position belongs to the parent's resize or reveal edge.
fn over_parent_edge(hwnd: HWND, lparam: LPARAM) -> bool {
    let (x, y) = point(lparam);
    let mut at = POINT { x, y };
    let mut client = RECT::default();
    // SAFETY: plain geometry queries on live windows of this thread.
    unsafe {
        let Ok(parent) = GetParent(hwnd) else {
            return false;
        };
        let zone = logical_to_physical(
            edge_zone(EDGES.get(), IsZoomed(parent).as_bool()),
            window_dpi(parent),
        );
        ScreenToClient(parent, &raw mut at).as_bool()
            && GetClientRect(parent, &raw mut client).is_ok()
            && (at.x < zone
                || at.y < zone
                || at.x >= client.right - zone
                || at.y >= client.bottom - zone)
    }
}

// SAFETY: registered only for `CLASS` windows, whose user data is null or a `Surface`
// owned by the window until `WM_NCDESTROY`.
unsafe extern "system" fn surface_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: see above; every message arrives on the thread that created the window.
    let surface = unsafe { (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Surface).as_ref() };
    let Some(surface) = surface else {
        // SAFETY: default handling with the unchanged arguments.
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    };
    match msg {
        WM_SIZE | WM_DPICHANGED_AFTERPARENT => {
            surface.sync_viewport(hwnd);
            // SAFETY: schedules a repaint of our own window.
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
        }
        WM_PAINT => surface.paint(hwnd),
        WM_ERASEBKGND => return LRESULT(1),
        WM_SHOWWINDOW if wparam.0 == 0 => surface.compositor.release(),
        WM_NCHITTEST if over_parent_edge(hwnd, lparam) => {
            return LRESULT(HTTRANSPARENT as isize);
        }
        WM_SETCURSOR if (lparam.0 & 0xFFFF) as u32 == HTCLIENT => {
            let cursor = match surface.shared.cursor.load(Ordering::Relaxed) {
                1 => IDC_HAND,
                2 => IDC_IBEAM,
                _ => IDC_ARROW,
            };
            // SAFETY: loads a shared system cursor.
            unsafe {
                if let Ok(cursor) = LoadCursorW(None, cursor) {
                    SetCursor(Some(cursor));
                }
            }
            return LRESULT(1);
        }
        WM_MOUSEMOVE => {
            if !surface.tracking_leave.replace(true) {
                let mut track = TRACKMOUSEEVENT {
                    cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                // SAFETY: `track` is fully initialized and outlives the call.
                unsafe {
                    let _ = TrackMouseEvent(&raw mut track);
                }
            }
            let (x, y) = point(lparam);
            surface.send(Command::PointerMove(x as f32, y as f32));
        }
        WM_MOUSELEAVE => {
            surface.tracking_leave.set(false);
            surface.send(Command::PointerMove(-1.0, -1.0));
        }
        WM_LBUTTONDOWN => surface.pointer_down(hwnd, lparam, MouseButton::Primary),
        WM_MBUTTONDOWN => surface.pointer_down(hwnd, lparam, MouseButton::Middle),
        WM_LBUTTONUP => {
            let (x, y) = point(lparam);
            surface.send(Command::PointerUp(x as f32, y as f32, MouseButton::Primary));
        }
        WM_XBUTTONUP => {
            (surface.events)(EngineEvent::Shortcut(
                if (wparam.0 >> 16) & 0xFFFF == XBUTTON_BACK {
                    BrowserShortcut::GoBack
                } else {
                    BrowserShortcut::GoForward
                },
            ));
            return LRESULT(1);
        }
        WM_MOUSEWHEEL => surface.wheel(wparam, false),
        WM_MOUSEHWHEEL => surface.wheel(wparam, true),
        WM_NCDESTROY => {
            surface.shared.window.store(0, Ordering::Release);
            // SAFETY: takes back the box stored in `create_window`, exactly once.
            unsafe {
                let owned = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) as *mut Surface;
                drop(Box::from_raw(owned));
                return DefWindowProcW(hwnd, msg, wparam, lparam);
            }
        }
        // SAFETY: default handling with the unchanged arguments.
        _ => return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
    LRESULT(0)
}

fn create_window(parent: HWND, rect: RECT, surface: Surface) -> EngineResult<HWND> {
    static REGISTER: Once = Once::new();
    let shared = Arc::clone(&surface.shared);
    // SAFETY: registers one process-wide class, then creates a child of a window on this
    // thread. The boxed `Surface` belongs to the window until `WM_NCDESTROY`.
    unsafe {
        let module =
            GetModuleHandleW(None).map_err(|e| EngineError::backend("GetModuleHandleW", e))?;
        REGISTER.call_once(|| {
            RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(surface_proc),
                hInstance: module.into(),
                lpszClassName: CLASS,
                ..Default::default()
            });
        });
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            CLASS,
            None,
            WS_CHILD | WS_CLIPSIBLINGS,
            rect.left,
            rect.top,
            rect.right - rect.left,
            rect.bottom - rect.top,
            Some(parent),
            None,
            Some(module.into()),
            None,
        )
        .map_err(|e| EngineError::backend("CreateWindowExW", e))?;
        shared.window.store(hwnd.0 as isize, Ordering::Release);
        let surface = Box::into_raw(Box::new(surface));
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, surface as isize);
        (*surface).sync_viewport(hwnd);
        Ok(hwnd)
    }
}

/// UI-thread handle of one velo-web tab. Dropping it closes the window, cancels loading
/// and lets the engine thread finish on its own.
pub struct NativeTab {
    hwnd: HWND,
    commands: Sender<Command>,
    shared: Arc<Shared>,
    gate: NavigationGate,
    zoom: Cell<f64>,
    visible: Cell<bool>,
    low_memory: Cell<bool>,
    suspended: Cell<bool>,
}

pub struct TabSetup<'a> {
    pub parent: HWND,
    pub bounds: ViewportBounds,
    pub scheme: WebColorScheme,
    pub network: &'a SharedNetwork,
    pub download_dir: Option<PathBuf>,
    pub events: EventSink,
}

impl NativeTab {
    pub fn open(setup: TabSetup<'_>) -> EngineResult<Self> {
        let (commands, queue) = mpsc::channel();
        let shared = Arc::new(Shared::default());
        let gate = NavigationGate::default();
        let hwnd = create_window(
            setup.parent,
            to_rect(setup.bounds),
            Surface {
                commands: commands.clone(),
                shared: Arc::clone(&shared),
                events: Arc::clone(&setup.events),
                compositor: D2DCompositor::new(),
                background: match setup.scheme {
                    WebColorScheme::Dark => COLORREF(0x0A_0A_0A),
                    _ => COLORREF(0xFF_FF_FF),
                },
                tracking_leave: Cell::new(false),
            },
        )?;
        let tab = Self {
            hwnd,
            commands,
            shared: Arc::clone(&shared),
            gate: gate.clone(),
            zoom: Cell::new(1.0),
            visible: Cell::new(false),
            low_memory: Cell::new(false),
            suspended: Cell::new(false),
        };
        let TabSetup {
            bounds,
            scheme,
            network,
            download_dir,
            events,
            ..
        } = setup;
        let network = network.clone();
        std::thread::Builder::new()
            .name(String::from("velo-web"))
            .stack_size(ENGINE_STACK_BYTES)
            .spawn(move || {
                let crashed = Arc::clone(&events);
                let outcome = catch_unwind(AssertUnwindSafe(move || {
                    let sink = Arc::clone(&events);
                    let state = Arc::clone(&shared);
                    let mut engine = VeloNativeEngine::with_network(
                        bounds,
                        Some(Arc::new(move |event| {
                            match event {
                                EngineEvent::LoadFailed { .. } => {
                                    state.failed.store(true, Ordering::Relaxed);
                                }
                                EngineEvent::UrlChanged(_) => {
                                    state.failed.store(false, Ordering::Relaxed);
                                }
                                _ => {}
                            }
                            sink(event);
                        })),
                        &network,
                    )
                    .with_deferred_images()
                    .with_navigation_gate(gate);
                    if let Some(dir) = download_dir {
                        engine = engine.with_download_dir(dir);
                    }
                    let _ = engine.set_color_scheme(scheme);
                    Worker {
                        engine,
                        shared,
                        events,
                        bounds,
                        monitor_scale: 1.0,
                        zoom: 1.0,
                        visible: false,
                        suspended: false,
                        presented: 0,
                        last_tick: Instant::now(),
                    }
                    .run(&queue);
                }));
                if outcome.is_err() {
                    error!("velo-web tab crashed");
                    crashed(EngineEvent::ProcessFailed);
                }
            })
            .map_err(|e| EngineError::backend("spawn engine thread", e))?;
        Ok(tab)
    }

    fn send(&self, command: Command) {
        let _ = self.commands.send(command);
    }

    #[must_use]
    pub const fn window(&self) -> HWND {
        self.hwnd
    }

    pub fn navigate(&self, url: &str) {
        self.wake();
        self.send(Command::Navigate(self.gate.advance(), url.to_owned()));
    }

    pub fn reload(&self, bypass_cache: bool) {
        self.send(Command::Reload(self.gate.advance(), bypass_cache));
    }

    pub fn go_back(&self) {
        self.send(Command::Back(self.gate.advance()));
    }

    pub fn go_forward(&self) {
        self.send(Command::Forward(self.gate.advance()));
    }

    fn wake(&self) {
        if self.suspended.replace(false) {
            self.send(Command::Resume);
        }
    }

    pub fn show(&self, bounds: ViewportBounds) {
        self.wake();
        self.set_low_memory(false);
        place_window(self.hwnd, to_rect(bounds));
        if !self.visible.replace(true) {
            self.send(Command::Visible(true));
            // SAFETY: `hwnd` lives as long as `self`, on this thread.
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_SHOWNA);
            }
        }
    }

    pub fn hide(&self) {
        if self.visible.replace(false) {
            self.send(Command::Visible(false));
            // SAFETY: `hwnd` lives as long as `self`, on this thread.
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_HIDE);
            }
        }
    }

    pub fn set_low_memory(&self, low: bool) {
        if self.low_memory.replace(low) != low {
            self.send(Command::LowMemory(low));
        }
    }

    pub fn suspend(&self) {
        self.hide();
        if !self.suspended.replace(true) {
            self.send(Command::Suspend);
            // The frame is the largest allocation of a sleeping tab.
            if let Ok(mut frame) = self.shared.frame.lock() {
                *frame = None;
            }
        }
    }

    pub fn set_color_scheme(&self, scheme: WebColorScheme) {
        self.send(Command::Scheme(scheme));
    }

    /// Changes the zoom by `delta`, or resets it, and returns the new percentage.
    pub fn adjust_zoom(&self, delta: Option<f64>) -> u16 {
        self.set_zoom(delta.map_or(1.0, |step| self.zoom.get() + step));
        (self.zoom.get() * 100.0).round() as u16
    }

    pub fn set_zoom(&self, factor: f64) {
        let factor = factor.clamp(0.5, 3.0);
        if (self.zoom.replace(factor) - factor).abs() > f64::EPSILON {
            self.send(Command::Zoom(factor as f32));
        }
    }

    pub fn find(&self, query: &str, forward: bool) {
        self.send(Command::Find(query.trim().to_owned(), forward));
    }

    pub fn key(&self, key: &'static str) {
        self.send(Command::Key(key));
    }

    pub fn insert_text(&self, text: String) {
        self.send(Command::Text(text));
    }

    #[cfg(test)]
    pub fn frame_size(&self) -> Option<(u32, u32)> {
        self.shared.frame().map(|f| (f.width, f.height))
    }
}

impl Drop for NativeTab {
    fn drop(&mut self) {
        let _ = self.gate.advance();
        // SAFETY: created by `create_window` on this thread and destroyed once.
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

/// Moves a surface. `WM_SIZE` then reports the new client area to the engine.
pub fn place_window(hwnd: HWND, rect: RECT) {
    // SAFETY: a stale handle only makes the call fail.
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            None,
            rect.left,
            rect.top,
            (rect.right - rect.left).max(0),
            (rect.bottom - rect.top).max(0),
            SWP_NOACTIVATE | SWP_NOZORDER,
        );
    }
}

pub const fn to_rect(bounds: ViewportBounds) -> RECT {
    RECT {
        left: bounds.x,
        top: bounds.y,
        right: bounds.x + bounds.width as i32,
        bottom: bounds.y + bounds.height as i32,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn viewport_is_the_whole_client_area_at_the_monitor_scale() {
        let client = RECT {
            left: 0,
            top: 0,
            right: 1911,
            bottom: 1033,
        };
        assert_eq!(
            engine_viewport(client, 144),
            Some((ViewportBounds::new(0, 0, 1911, 1033), 1.5))
        );
        assert_eq!(engine_viewport(RECT::default(), 96), None);
    }

    #[test]
    fn queued_input_is_merged_without_reordering_it() {
        let merged = coalesce([
            Command::PointerMove(1.0, 1.0),
            Command::PointerMove(5.0, 6.0),
            Command::Wheel(0.0, 100.0),
            Command::Wheel(0.0, 50.0),
            Command::PointerDown(5.0, 6.0, MouseButton::Primary),
            Command::Wheel(0.0, 10.0),
        ]);
        assert_eq!(
            merged,
            [
                Command::PointerMove(5.0, 6.0),
                Command::Wheel(0.0, 150.0),
                Command::PointerDown(5.0, 6.0, MouseButton::Primary),
                Command::Wheel(0.0, 10.0),
            ]
        );
    }

    #[test]
    fn window_edges_stay_with_the_browser_window() {
        let normal = EdgePolicy::default();
        let compact = EdgePolicy {
            compact_chrome_hidden: true,
            ..normal
        };
        let fullscreen = EdgePolicy {
            fullscreen: true,
            compact_chrome_hidden: true,
        };
        assert_eq!(edge_zone(normal, false), RESIZE_GRIP_LOGICAL);
        assert_eq!(edge_zone(normal, true), 0);
        assert_eq!(edge_zone(compact, true), COMPACT_REVEAL_LOGICAL);
        assert_eq!(edge_zone(fullscreen, false), 0);
    }
}
