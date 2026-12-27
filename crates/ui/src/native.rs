//! Win32 shell. All renderer and COM objects stay on the UI apartment.
use crate::app::LaunchOptions;
use std::{
    path::PathBuf,
    sync::{Arc, mpsc},
    time::Instant,
};
use velo_core::{MemoryPressure, TabId, WebColorScheme};
use velo_engine::{
    DrmEnvironmentBackend, DrmOriginCache, EngineBackendKind, EngineEvent, EngineInputSink,
    EngineResult, EngineStateSnapshot, MouseButton, NavigationRoute, RenderEngine, TabPressure,
    TabRestoreSnapshot, TransferredCookie, ViewportBounds, WebView2Pool, ZeroResidueDrmManager,
    tab_pressure,
};
use velo_paint::D2DCompositor;
use velo_runtime::VeloNativeEngine;
use velo_win_platform::memory::{MemoryPressureLevel, query_system_memory_status};
use windows::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM},
    Graphics::Gdi::{COLOR_WINDOW, GetSysColorBrush, InvalidateRect, ValidateRect},
    System::{
        Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize},
        LibraryLoader::GetModuleHandleW,
    },
    UI::WindowsAndMessaging::{
        CW_USEDEFAULT, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
        GetClientRect, GetMessageW, GetWindowTextW, HMENU, IDC_ARROW, IDNO, IDYES, KillTimer,
        LoadCursorW, MB_YESNOCANCEL, MSG, MessageBoxW, MoveWindow, PostMessageW, PostQuitMessage,
        RegisterClassW, SW_HIDE, SW_SHOW, SetTimer, SetWindowTextW, ShowWindow, TranslateMessage,
        WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_COMMAND, WM_DESTROY, WM_KEYDOWN, WM_LBUTTONDOWN,
        WM_MOUSEWHEEL, WM_PAINT, WM_SIZE, WM_TIMER, WNDCLASSW, WS_BORDER, WS_CHILD,
        WS_CLIPCHILDREN, WS_OVERLAPPEDWINDOW, WS_VISIBLE,
    },
};
use windows_core::{HSTRING, PCWSTR, w};

fn profile(opts: &LaunchOptions) -> Option<PathBuf> {
    opts.user_data_dir.clone().or_else(|| {
        velo_storage::StoragePaths::initialize_with_options(opts.portable, false)
            .ok()
            .map(|p| p.root)
    })
}
pub fn save_engine(opts: &LaunchOptions, name: &str) {
    if !opts.in_private
        && let Some(root) = profile(opts)
        && let Err(e) = std::fs::create_dir_all(&root)
            .and_then(|()| std::fs::write(root.join("engine.txt"), name))
    {
        tracing::error!(%e,"save engine setting");
    }
}
pub fn selected(opts: &LaunchOptions) -> bool {
    let cli = std::env::args()
        .rev()
        .find_map(|s| s.strip_prefix("--engine=").map(str::to_owned));
    cli.or_else(|| std::fs::read_to_string(profile(opts)?.join("engine.txt")).ok())
        .is_none_or(|v| v.trim() != "webview2")
}

struct Backend {
    pool: WebView2Pool,
    bounds: ViewportBounds,
}
impl DrmEnvironmentBackend for Backend {
    fn is_env_loaded(&self) -> bool {
        self.pool.has_shared_environment()
    }
    fn open_drm_tab(
        &mut self,
        id: TabId,
        url: &str,
        cookies: &[TransferredCookie],
    ) -> EngineResult<()> {
        self.pool
            .open_with_cookies(id, url, self.bounds, WebColorScheme::Auto, cookies)?;
        Ok(())
    }
    fn close_drm_tab(&mut self, id: TabId) -> bool {
        self.pool.discard(id)
    }
    fn release_environment(&mut self) {
        let _ = self.pool.release_environment_if_idle();
    }
}

struct Tab {
    id: TabId,
    url: String,
    renderer: Option<VeloNativeEngine>,
    saved: Option<TabRestoreSnapshot>,
    last: Instant,
    pressure: TabPressure,
}
impl Tab {
    fn new() -> Self {
        Self {
            id: TabId::next(),
            url: String::new(),
            renderer: None,
            saved: None,
            last: Instant::now(),
            pressure: TabPressure::Normal,
        }
    }
    fn govern(&mut self, pressure: MemoryPressure, active: bool) -> EngineResult<()> {
        let Some(engine) = &self.renderer else {
            return Ok(());
        };
        let level = tab_pressure(pressure, active, engine.playing(), self.last.elapsed());
        if level == self.pressure {
            return Ok(());
        }
        if level == TabPressure::HardDiscard {
            self.saved = Some(engine.capture_snapshot()?);
            self.renderer = None;
        } else {
            engine.set_low_memory_mode(level == TabPressure::Low)?;
        }
        self.pressure = level;
        Ok(())
    }
}

const ACTION: u32 = WM_APP + 1;
const RESIZE: u32 = WM_APP + 2;
const SIGNAL: u32 = WM_APP + 3;
const HEADER: i32 = 76;
const FRAME: u32 = WM_APP + 4;
// SetTimer clamps intervals to 10 ms. Only request a new wakeup after the
// previous frame has been consumed, and park entirely when the page is idle.
fn frame_clock(hwnd: HWND) -> mpsc::SyncSender<Instant> {
    let raw = hwnd.0 as usize;
    let (tx, rx) = mpsc::sync_channel::<Instant>(1);
    std::thread::spawn(move || {
        while let Ok(start) = rx.recv() {
            let period = std::time::Duration::from_nanos(1_000_000_000 / 120);
            std::thread::sleep(period.saturating_sub(start.elapsed()));
            // SAFETY: this wakeup has no borrowed data. Posting fails after destruction.
            if unsafe { PostMessageW(Some(HWND(raw as *mut _)), FRAME, WPARAM(0), LPARAM(0)) }
                .is_err()
            {
                break;
            }
        }
    });
    tx
}
const MEMORY: usize = 2;

// SAFETY: only Windows calls this callback. Post commands instead of re-entering
// the renderer when WebView2 pumps a nested message loop.
unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    // SAFETY: parameters are unchanged from the system dispatcher.
    unsafe {
        match msg {
            WM_COMMAND if w.0 >> 16 == 0 => {
                let _ = PostMessageW(Some(hwnd), ACTION, w, l);
            }
            WM_SIZE => {
                let _ = PostMessageW(Some(hwnd), RESIZE, w, l);
            }
            WM_DESTROY => PostQuitMessage(0),
            _ => return DefWindowProcW(hwnd, msg, w, l),
        }
    }
    LRESULT(0)
}
fn label(hwnd: HWND, s: &str) {
    // SAFETY: synchronous text copy by a shell-owned control.
    unsafe {
        let _ = SetWindowTextW(hwnd, &HSTRING::from(s));
    }
}
fn control(
    parent: HWND,
    class: PCWSTR,
    text: &str,
    id: usize,
    x: i32,
    y: i32,
    width: i32,
) -> windows_core::Result<HWND> {
    // SAFETY: standard system classes copy the title before returning.
    unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            class,
            &HSTRING::from(text),
            WS_CHILD
                | WS_VISIBLE
                | if id == 11 {
                    WINDOW_STYLE(0x100)
                } else if id == 10 {
                    WS_BORDER | WINDOW_STYLE(0x80)
                } else {
                    WINDOW_STYLE::default()
                },
            x,
            y,
            width,
            32,
            Some(parent),
            Some(HMENU(id as *mut _)),
            None,
            None,
        )
    }
}
struct Shell {
    hwnd: HWND,
    address: HWND,
    view: HWND,
    badge: HWND,
    buttons: Vec<HWND>,
    tabs: Vec<Tab>,
    active: usize,
    drm: ZeroResidueDrmManager<Backend>,
    compositor: D2DCompositor,
    events: mpsc::Sender<(TabId, EngineEvent)>,
    blocker: Arc<velo_adblock::AdblockEngine>,
    cookies: Arc<velo_net::CookieJar>,
    clock: mpsc::SyncSender<Instant>,
    last_frame: Instant,
}
impl Shell {
    fn cookies_for(&self, url: &str) -> Vec<TransferredCookie> {
        use velo_engine::drm_fallback::CookiePolicy;
        let Ok(parsed) = velo_net::ParsedUrl::parse(url) else {
            return vec![];
        };
        self.cookies
            .navigation_cookies(&parsed)
            .into_iter()
            .map(|c| TransferredCookie {
                name: c.name,
                value: c.value,
                domain: if c.host_only {
                    c.domain
                } else {
                    format!(".{}", c.domain)
                },
                path: c.path,
                http_only: c.http_only,
                secure: c.secure,
                expires_unix: c.expires_unix,
                same_site: match c.same_site {
                    velo_net::SameSite::Strict => CookiePolicy::Strict,
                    velo_net::SameSite::Lax => CookiePolicy::Lax,
                    velo_net::SameSite::None => CookiePolicy::None,
                },
            })
            .collect()
    }
    fn renderer(&self, id: TabId) -> VeloNativeEngine {
        let tx = self.events.clone();
        let raw = self.hwnd.0 as usize;
        let mut bounds = self.drm.backend().bounds;
        bounds.y = 0;
        let net = velo_net::HttpClient::new()
            .with_adblock(self.blocker.clone())
            .with_cookie_jar(self.cookies.clone());
        VeloNativeEngine::new(
            bounds,
            Some(Arc::new(move |e| {
                let _ = tx.send((id, e));
                // SAFETY: only an integer wakeup is posted. Closed windows reject the message.
                unsafe {
                    let _ = PostMessageW(Some(HWND(raw as *mut _)), SIGNAL, WPARAM(0), LPARAM(0));
                }
            })),
        )
        .with_http_client(net)
    }
    fn navigate(&mut self, url: &str) -> EngineResult<()> {
        let id = self.tabs[self.active].id;
        let route = self.drm.route_navigation(id, url, self.cookies_for(url))?;
        if route == NavigationRoute::VeloNative {
            if self.tabs[self.active].renderer.is_none() {
                self.tabs[self.active].renderer = Some(self.renderer(id));
            }
            if let Some(engine) = &self.tabs[self.active].renderer {
                engine.navigate(url)?;
            }
        } else {
            self.tabs[self.active].renderer = None;
        }
        self.tabs[self.active].saved = None;
        self.tabs[self.active].url = url.into();
        self.show()
    }
    fn select(&mut self, index: usize) -> EngineResult<()> {
        if let Some(old) = self.tabs.get_mut(self.active) {
            old.last = Instant::now();
            if let Some(r) = &old.renderer {
                r.set_visible(false)?;
            }
        }
        self.active = index;
        if let Some(snap) = &self.tabs[index].saved {
            let engine = self.renderer(self.tabs[index].id);
            engine.restore_snapshot(snap)?;
            self.tabs[index].renderer = Some(engine);
            self.tabs[index].saved = None;
        }
        self.tabs[index].govern(MemoryPressure::Normal, true)?;
        self.show()
    }
    fn show(&mut self) -> EngineResult<()> {
        let tab = &self.tabs[self.active];
        let drm = self.drm.is_tab_in_drm(tab.id);
        let bounds = self.drm.backend().bounds;
        let _ = self
            .drm
            .backend()
            .pool
            .show_only(drm.then_some(tab.id), bounds);
        if let Some(r) = &tab.renderer {
            r.set_visible(true)?;
            r.set_bounds(ViewportBounds::new(0, 0, bounds.width, bounds.height))?;
        }
        label(self.address, &tab.url);
        label(self.badge, if drm { "DRM" } else { "Velo" });
        for (i, btn) in self.buttons.iter().enumerate() {
            let title = self.tabs[i].url.split('/').nth(2).unwrap_or("New tab");
            label(
                *btn,
                &format!("{}{title}", if i == self.active { "* " } else { "" }),
            );
        }
        // SAFETY: these child windows and timers belong to this thread.
        unsafe {
            let _ = ShowWindow(self.view, if drm { SW_HIDE } else { SW_SHOW });
            let _ = InvalidateRect(Some(self.view), None, true);
            if self.tabs.len() > 1 {
                SetTimer(Some(self.hwnd), MEMORY, 5000, None);
            } else {
                let _ = KillTimer(Some(self.hwnd), MEMORY);
            }
        }
        self.last_frame = Instant::now();
        self.schedule();
        Ok(())
    }
    fn schedule(&self) {
        if self.tabs.iter().any(|t| {
            t.renderer
                .as_ref()
                .is_some_and(VeloNativeEngine::needs_tick)
        }) {
            let _ = self.clock.try_send(self.last_frame);
        }
    }
    fn tick(&mut self) -> EngineResult<()> {
        let dt = self.last_frame.elapsed().as_secs_f64().min(0.25);
        self.last_frame = Instant::now();
        for (i, tab) in self.tabs.iter().enumerate() {
            if let Some(r) = &tab.renderer
                && r.needs_tick()
            {
                let turns = r.tick_event_loop(1)?;
                let media = r.playing() && !r.advance_media(dt)?.is_empty();
                if i == self.active && (turns > 0 || media) {
                    // SAFETY: invalidation only schedules WM_PAINT.
                    unsafe {
                        let _ = InvalidateRect(Some(self.view), None, false);
                    }
                }
            }
        }
        self.schedule();
        Ok(())
    }
    fn event(&mut self, id: TabId, event: EngineEvent) -> EngineResult<()> {
        let Some(i) = self.tabs.iter().position(|t| t.id == id) else {
            return Ok(());
        };
        match event {
            EngineEvent::DrmFallbackRequested {
                origin,
                url,
                key_system,
            } if self.tabs[i]
                .renderer
                .as_ref()
                .and_then(RenderEngine::current_url)
                .as_deref()
                == Some(url.as_str()) =>
            {
                self.drm.on_drm_fallback_requested(
                    id,
                    &origin,
                    &url,
                    &key_system,
                    self.cookies_for(&url),
                )?;
                self.tabs[i].renderer = None;
                self.show()?;
            }
            EngineEvent::UrlChanged(url) => {
                if self.drm.is_tab_in_drm(id)
                    && velo_engine::extract_origin_from_url(&url)
                        .is_some_and(|o| !self.drm.cache().contains(&o))
                {
                    self.drm.on_tab_closed(id);
                    let engine = self.renderer(id);
                    engine.navigate(&url)?;
                    self.tabs[i].renderer = Some(engine);
                }
                self.tabs[i].url = url;
                if i == self.active {
                    self.show()?;
                }
            }
            _ => {}
        }
        Ok(())
    }
    fn resize(&mut self) -> windows_core::Result<()> {
        let mut rect = RECT::default();
        // SAFETY: all handles are live children of this window.
        unsafe {
            GetClientRect(self.hwnd, &raw mut rect)?;
            let width = rect.right.max(1);
            let height = (rect.bottom - HEADER).max(1);
            MoveWindow(self.view, 0, HEADER, width, height, true)?;
            MoveWindow(self.address, 300, 4, (width - 310).max(80), 32, true)?;
            let w = (width / (self.buttons.len().max(1) as i32)).clamp(24, 200);
            for (i, b) in self.buttons.iter().enumerate() {
                MoveWindow(*b, i as i32 * w, 40, w, 32, true)?;
            }
            self.drm.backend_mut().bounds =
                ViewportBounds::new(0, HEADER, width as u32, height as u32);
        }
        Ok(())
    }
    fn add(&mut self) -> windows_core::Result<()> {
        self.buttons.push(control(
            self.hwnd,
            w!("BUTTON"),
            "New tab",
            100 + self.tabs.len(),
            0,
            40,
            120,
        )?);
        self.tabs.push(Tab::new());
        self.resize()
    }
    fn action(
        &mut self,
        id: usize,
        opts: &LaunchOptions,
    ) -> Result<(), Box<dyn std::error::Error>> {
        match id {
            1..=3 => {
                let tab = &self.tabs[self.active];
                let engine = tab
                    .renderer
                    .as_ref()
                    .map(|e| e as &dyn RenderEngine)
                    .or_else(|| {
                        self.drm
                            .backend()
                            .pool
                            .get(tab.id)
                            .map(|e| e as &dyn RenderEngine)
                    });
                if let Some(e) = engine {
                    match id {
                        1 => e.go_back()?,
                        2 => e.go_forward()?,
                        _ => e.reload()?,
                    }
                }
            }
            4 => {
                self.add()?;
                self.select(self.tabs.len() - 1)?;
            }
            5 => {
                let tab = self.tabs.remove(self.active);
                self.drm.on_tab_closed(tab.id);
                // SAFETY: destroy only the last tab control, keeping remaining control IDs stable.
                unsafe {
                    if let Some(b) = self.buttons.pop() {
                        DestroyWindow(b)?;
                    }
                }
                if self.tabs.is_empty() {
                    self.add()?;
                }
                self.resize()?;
                self.select(self.active.min(self.tabs.len() - 1))?;
            }
            6 => {
                let mut text = vec![0; 8192];
                // SAFETY: GetWindowTextW takes a bounded slice.
                let len = unsafe { GetWindowTextW(self.address, &mut text) };
                let raw = String::from_utf16_lossy(&text[..len as usize]);
                let url = raw.trim();
                if url.contains("://") {
                    self.navigate(url)?;
                } else if !url.is_empty() {
                    self.navigate(&format!("https://{url}"))?;
                }
            }
            7 => {
                // SAFETY: synchronous modal prompt with static UTF-16 strings.
                let result = unsafe {
                    MessageBoxW(
                        Some(self.hwnd),
                        w!(
                            "Select the default engine for the next launch.\nYes: velo-native\nNo: WebView2"
                        ),
                        w!("Velo settings"),
                        MB_YESNOCANCEL,
                    )
                };
                if result == IDYES || result == IDNO {
                    save_engine(
                        opts,
                        if result == IDYES {
                            "velo-native"
                        } else {
                            "webview2"
                        },
                    );
                }
            }
            n if n >= 100 && n - 100 < self.tabs.len() => self.select(n - 100)?,
            _ => {}
        }
        Ok(())
    }
}

pub fn run(opts: &LaunchOptions) -> Result<(), Box<dyn std::error::Error>> {
    // SAFETY: this thread owns the apartment and releases its COM objects before teardown.
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
    }
    let result = message_loop(opts);
    // SAFETY: matching successful initialization above.
    unsafe {
        CoUninitialize();
    }
    result
}
fn message_loop(opts: &LaunchOptions) -> Result<(), Box<dyn std::error::Error>> {
    let class = w!("VeloNativeShell");
    // SAFETY: the registered callback and class strings have static lifetime.
    let hwnd = unsafe {
        let instance = GetModuleHandleW(None)?;
        let wc = WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            hInstance: instance.into(),
            lpszClassName: class,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            hbrBackground: GetSysColorBrush(COLOR_WINDOW),
            ..Default::default()
        };
        if RegisterClassW(&raw const wc) == 0 {
            return Err(windows_core::Error::from_thread().into());
        }
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            class,
            w!("Velo Browser"),
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN | WS_VISIBLE,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            1280,
            820,
            None,
            None,
            Some(instance.into()),
            None,
        )?
    };
    for (i, text) in ["<", ">", "Reload", "+", "Close", "Go", "Menu"]
        .iter()
        .enumerate()
    {
        control(
            hwnd,
            w!("BUTTON"),
            text,
            i + 1,
            [0, 30, 60, 116, 146, 194, 226][i],
            4,
            [30, 30, 56, 30, 48, 32, 42][i],
        )?;
    }
    let badge = control(hwnd, w!("STATIC"), "Velo", 9, 269, 10, 31)?;
    let address = control(hwnd, w!("EDIT"), "", 10, 300, 4, 600)?;
    let view = control(hwnd, w!("STATIC"), "", 11, 0, HEADER, 1100)?;
    let (events, rx) = mpsc::channel();
    let tx = events.clone();
    let raw = hwnd.0 as usize;
    let blocker = Arc::new(velo_adblock::AdblockEngine::initialize(
        true,
        None,
        Vec::new(),
    ));
    let dir = profile(opts)
        .ok_or("profile unavailable")?
        .join("DrmWebView2");
    let pool = WebView2Pool::new(
        hwnd,
        dir,
        false,
        2,
        false,
        opts.in_private,
        blocker.clone(),
        Arc::new(move |event| {
            let _ = tx.send((event.tab_id, event.event));
            // SAFETY: the queue owns the event, the message carries no pointers.
            unsafe {
                let _ = PostMessageW(Some(HWND(raw as *mut _)), SIGNAL, WPARAM(0), LPARAM(0));
            }
        }),
    );
    let drm = ZeroResidueDrmManager::new(
        EngineBackendKind::VeloNative,
        Backend {
            pool,
            bounds: ViewportBounds::new(0, HEADER, 1000, 700),
        },
        DrmOriginCache::new(),
    );
    let mut shell = Shell {
        hwnd,
        address,
        view,
        badge,
        buttons: vec![],
        tabs: vec![],
        active: 0,
        drm,
        events,
        blocker,
        cookies: Arc::new(velo_net::CookieJar::in_memory()),
        compositor: D2DCompositor::new(),
        clock: frame_clock(hwnd),
        last_frame: Instant::now(),
    };
    shell.add()?;
    shell.show()?;
    for (i, url) in opts.initial_urls.iter().enumerate() {
        if i > 0 {
            shell.add()?;
            shell.select(i)?;
        }
        if let Err(err) = shell.navigate(url) {
            label(hwnd, &err.to_string());
        }
    }
    let mut msg = MSG::default();
    loop {
        // SAFETY: blocking queue read with a writable MSG on the window's owning thread.
        let status = unsafe { GetMessageW(&raw mut msg, None, 0, 0) }.0;
        if status <= 0 {
            break;
        }
        let handled = match (msg.hwnd, msg.message) {
            (h, WM_KEYDOWN) if h == address && msg.wParam.0 == 13 => {
                if let Err(e) = shell.action(6, opts) {
                    label(hwnd, &e.to_string());
                }
                true
            }
            (h, ACTION) if h == hwnd => {
                if let Err(e) = shell.action(msg.wParam.0, opts) {
                    label(hwnd, &e.to_string());
                }
                true
            }
            (h, RESIZE) if h == hwnd => {
                shell.resize()?;
                shell.show()?;
                true
            }
            (h, SIGNAL) if h == hwnd => {
                for (id, event) in rx.try_iter() {
                    if let Err(e) = shell.event(id, event) {
                        label(hwnd, &e.to_string());
                    }
                }
                true
            }
            (h, WM_TIMER) if h == hwnd && msg.wParam.0 == MEMORY => {
                let pressure = match query_system_memory_status().pressure {
                    MemoryPressureLevel::Normal => MemoryPressure::Normal,
                    MemoryPressureLevel::Moderate => MemoryPressure::Moderate,
                    MemoryPressureLevel::Critical => MemoryPressure::Critical,
                };
                for (i, t) in shell.tabs.iter_mut().enumerate() {
                    t.govern(pressure, i == shell.active)?;
                }
                true
            }
            (h, FRAME) if h == hwnd => {
                if let Err(e) = shell.tick() {
                    label(hwnd, &e.to_string());
                }
                true
            }
            (h, WM_PAINT) if h == view => {
                if let Some(fb) = shell.tabs[shell.active]
                    .renderer
                    .as_ref()
                    .and_then(VeloNativeEngine::framebuffer)
                {
                    // SAFETY: Direct2D paints the validated client area of this child.
                    unsafe {
                        let _ = ValidateRect(Some(view), None);
                    }
                    shell.compositor.present(view, &fb)?;
                    true
                } else {
                    false
                }
            }
            (h, WM_LBUTTONDOWN | WM_MOUSEWHEEL) if h == view || msg.message == WM_MOUSEWHEEL => {
                if let Some(r) = &shell.tabs[shell.active].renderer {
                    if msg.message == WM_MOUSEWHEEL {
                        r.on_wheel(0.0, -f32::from((msg.wParam.0 >> 16) as i16))?;
                    } else {
                        r.on_pointer_down(
                            f32::from(msg.lParam.0 as i16),
                            f32::from((msg.lParam.0 >> 16) as i16),
                            MouseButton::Primary,
                        )?;
                    }
                    shell.schedule();
                    // SAFETY: the view belongs to the active window.
                    unsafe {
                        let _ = InvalidateRect(Some(view), None, false);
                    }
                }
                true
            }
            _ => false,
        };
        if !handled {
            // SAFETY: message was returned by GetMessageW on this thread.
            unsafe {
                let _ = TranslateMessage(&raw const msg);
                DispatchMessageW(&raw const msg);
            }
        }
    }
    for tab in &shell.tabs {
        shell.drm.on_tab_closed(tab.id);
    }
    Ok(())
}

#[test]
fn background_discard_releases_renderer() -> EngineResult<()> {
    let mut t = Tab::new();
    t.renderer = Some(VeloNativeEngine::default());
    t.last -= std::time::Duration::from_secs(61);
    t.govern(MemoryPressure::Moderate, false)?;
    assert_eq!(t.pressure, TabPressure::Low);
    t.govern(MemoryPressure::Critical, true)?;
    assert!(t.renderer.is_some());
    t.govern(MemoryPressure::Critical, false)?;
    assert!(t.renderer.is_none() && t.saved.is_some());
    Ok(())
}

#[test]
fn live_drm_handoff_releases_browser_process() -> Result<(), Box<dyn std::error::Error>> {
    use velo_win_platform::memory::measure_browser_memory_tree;
    use windows::Win32::UI::WindowsAndMessaging::{PM_REMOVE, PeekMessageW};
    if !velo_win_platform::system::is_webview2_runtime_installed() {
        return Ok(());
    }
    // SAFETY: this test thread owns a hidden, standalone parent window and STA.
    let hwnd = unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            w!("STATIC"),
            w!("Velo DRM integration"),
            WS_OVERLAPPEDWINDOW,
            0,
            0,
            640,
            480,
            None,
            None,
            None,
            None,
        )?
    };
    let profile = std::env::temp_dir().join(format!("velo-drm-test-{}", std::process::id()));
    let pool = WebView2Pool::new(
        hwnd,
        profile.clone(),
        false,
        2,
        false,
        true,
        Arc::new(velo_adblock::AdblockEngine::initialize(false, None, vec![])),
        Arc::new(|_| {}),
    );
    let mut manager = ZeroResidueDrmManager::new(
        EngineBackendKind::VeloNative,
        Backend {
            pool,
            bounds: ViewportBounds::new(0, 0, 640, 480),
        },
        DrmOriginCache::new(),
    );
    assert!(!manager.env_loaded());
    let a = TabId::next();
    let b = TabId::next();
    let origin = "http://127.0.0.1:1";
    manager.on_drm_fallback_requested(a, origin, origin, "com.widevine.alpha", vec![])?;
    manager.route_navigation(b, origin, vec![])?;
    assert_eq!(manager.active_drm_tabs(), 2);
    let pid = manager
        .backend()
        .pool
        .browser_process_id()
        .ok_or("no WebView2 process")?;
    manager.on_tab_closed(b);
    assert!(manager.env_loaded());
    manager.route_navigation(a, "https://example.org/", vec![])?;
    assert!(!manager.env_loaded());
    assert_eq!(manager.backend().pool.live_count(), 0);
    let start = Instant::now();
    loop {
        let snapshot = measure_browser_memory_tree(Some(pid));
        if snapshot.engine_process_count == 0 && snapshot.engine_working_set_bytes == 0 {
            break;
        }
        assert!(
            start.elapsed().as_secs() < 15,
            "WebView2 remained: {snapshot:?}"
        );
        // SAFETY: drain WebView2 teardown callbacks on the owning apartment.
        unsafe {
            let mut msg = MSG::default();
            while PeekMessageW(&raw mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&raw const msg);
                DispatchMessageW(&raw const msg);
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    drop(manager);
    // SAFETY: all controllers have been dropped and the window belongs to this test.
    unsafe {
        DestroyWindow(hwnd)?;
        CoUninitialize();
    }
    let _ = std::fs::remove_dir_all(profile);
    Ok(())
}
