//! `velo-webapi` — Core Web Platform APIs bound directly onto `velo-js`'s global realm:
//! - Network & Streams: `fetch`, `Headers`, `Request`, `Response`, `ReadableStream`,
//!   `WritableStream`, `TransformStream`, `XMLHttpRequest`, `AbortController`, `AbortSignal`,
//!   `URL`, `URLSearchParams`, `Blob`, `File`, `TextEncoder`, `TextDecoder`, `atob`/`btoa`,
//!   `structuredClone`
//! - Navigation & Timing: `location`, `history` (`pushState`/`replaceState`/`back`/`forward`/`go`
//!   + `popstate`), `navigator`, `matchMedia`, `performance` (`now`/`mark`/`measure`)
//! - Origin-Isolated Storage: `localStorage`, `sessionStorage`, SQLite WAL-backed **IndexedDB**
//!   (`open`, `onupgradeneeded`, `transaction`, `objectStore`, `index`, `openCursor`, `IDBKeyRange`)
//! - WebCrypto: `crypto.getRandomValues`, `crypto.randomUUID`, `crypto.subtle`
//!   (`AES-GCM`, `AES-CBC`, `ECDH`/`ECDSA` P-256, `Ed25519`/`X25519`, `HMAC`, `SHA-256/384/512`,
//!   `HKDF`, `PBKDF2`) powered strictly by `ring` and RustCrypto `aes`/`cbc`
//! - Realtime & Parallelism: `WebSocket`, `EventSource`, Dedicated `Worker` (with Transferable
//!   `ArrayBuffer`), `MessageChannel`, `BroadcastChannel`

pub mod canvas2d;
pub mod crypto;
pub mod helpers;
pub mod media;
pub mod navigation;
pub mod realtime;
pub mod storage;
pub mod streams_fetch;
pub mod webaudio;
pub mod webgl;
pub mod webrtc_sys;

use canvas2d::CanvasHostHub;
pub use canvas2d::DirtyCanvasSurface;
use media::MediaHostHub;
pub use media::{DirtyVideoFrame, DrmFallbackRequest};
use realtime::RealtimeHub;
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};
use storage::OriginStorageBackend;
use streams_fetch::FetchHub;
use velo_js::{JsRuntime, Vm, VmError};
use velo_net::{HttpClient, ParsedUrl};
use velo_style::MediaContext;
use webaudio::WebAudioHub;
use webrtc_sys::RtcAndSystemHub;
pub use webrtc_sys::probe_windows_webauthn_api_version;

/// Configuration for binding Web Platform APIs onto a `velo-js` realm.
pub struct WebApiConfig {
    pub url: String,
    pub storage_path: Option<PathBuf>,
    pub media: MediaContext,
    pub http_client: Arc<HttpClient>,
    pub runtime: Arc<tokio::runtime::Runtime>,
}

impl WebApiConfig {
    /// Creates an in-memory default configuration for `url` using a freshly built Tokio runtime.
    #[must_use]
    pub fn for_url(url: impl Into<String>) -> Self {
        let runtime = Arc::new(
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .unwrap_or_else(|_| {
                    #[allow(clippy::expect_used)]
                    tokio::runtime::Runtime::new().expect("tokio runtime")
                }),
        );
        Self {
            url: url.into(),
            storage_path: None,
            media: MediaContext::default(),
            http_client: Arc::new(HttpClient::new()),
            runtime,
        }
    }
}

/// Live handle to drive async Web API completions (`fetch`, `XMLHttpRequest`, `WebSocket`,
/// `EventSource`, Dedicated `Worker`) into the `velo-js` Event Loop.
pub struct WebApiHandle {
    fetch_hub: Rc<RefCell<FetchHub>>,
    realtime_hub: Rc<RefCell<RealtimeHub>>,
    media_hub: Rc<RefCell<MediaHostHub>>,
    canvas_hub: Rc<RefCell<CanvasHostHub>>,
    _audio_hub: Rc<RefCell<WebAudioHub>>,
    rtc_sys_hub: Rc<RefCell<RtcAndSystemHub>>,
    current_url: Rc<RefCell<String>>,
    media: Rc<RefCell<MediaContext>>,
}

impl WebApiHandle {
    pub fn set_low_memory(&self, low: bool) {
        self.media_hub.borrow().set_low_memory(low);
    }
    #[must_use]
    pub fn playback_time(&self) -> Option<f64> {
        self.media_hub.borrow().playback_time()
    }
    #[must_use]
    pub fn playing(&self) -> bool {
        self.media_hub.borrow().playing()
    }
    /// Pumps all ready network/socket/SSE/worker/WebRTC completions into `vm` and drains microtasks.
    pub fn pump(&self, vm: &mut Vm) -> Result<usize, VmError> {
        let mut count = 0usize;
        count += FetchHub::pump(&self.fetch_hub, vm)?;
        count += RealtimeHub::pump(&self.realtime_hub, vm)?;
        count += RtcAndSystemHub::pump(&self.rtc_sys_hub, vm)?;
        if count > 0 || vm.event_loop.has_pending_work() {
            count += vm.run_microtasks()?;
        }
        Ok(count)
    }

    /// Pumps the event loop and async hubs until `done(vm)` returns `true` or `timeout` elapses.
    pub fn pump_until<F>(
        &self,
        vm: &mut Vm,
        timeout: Duration,
        mut done: F,
    ) -> Result<bool, VmError>
    where
        F: FnMut(&mut Vm) -> bool,
    {
        let start = Instant::now();
        loop {
            let _ = self.pump(vm)?;
            let _ = vm.run_event_loop_until_idle(32)?;
            if done(vm) {
                return Ok(true);
            }
            if start.elapsed() >= timeout {
                return Ok(false);
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// Returns the live current URL (reflecting `history.pushState`/`replaceState`).
    #[must_use]
    pub fn current_url(&self) -> String {
        self.current_url.borrow().clone()
    }

    /// Updates the live viewport/color-scheme `MediaContext` consulted by `matchMedia()`.
    pub fn set_media_context(&self, media: MediaContext) {
        *self.media.borrow_mut() = media;
    }

    /// Returns `true` if any async fetch/XHR/socket/SSE/worker/WebRTC is still active.
    #[must_use]
    pub fn has_active_io(&self) -> bool {
        self.fetch_hub.borrow().has_pending()
            || self.realtime_hub.borrow().has_active()
            || self.rtc_sys_hub.borrow().has_pending()
    }

    /// Advances all playing `<video>`/`<audio>` elements by `delta_secs` and returns newly
    /// decoded A/V-synced video frames for dirty-rect painting.
    pub fn advance_media(
        &self,
        vm: &mut Vm,
        delta_secs: f64,
    ) -> Result<Vec<DirtyVideoFrame>, VmError> {
        MediaHostHub::advance_all(&self.media_hub, vm, delta_secs)
    }

    /// Takes any video frames decoded during `appendBuffer` or `seek` since the last paint.
    #[must_use]
    pub fn take_dirty_video_frames(&self) -> Vec<DirtyVideoFrame> {
        self.media_hub.borrow_mut().take_dirty_frames()
    }

    /// Takes any `<canvas>` (2D or WebGL) surfaces updated since the last paint.
    #[must_use]
    pub fn take_dirty_canvas_surfaces(&self) -> Vec<DirtyCanvasSurface> {
        self.canvas_hub.borrow_mut().take_dirty_surfaces()
    }

    /// Takes any pending external DRM fallback requests (`Widevine` / `PlayReady`).
    #[must_use]
    pub fn take_drm_fallback_requests(&self) -> Vec<DrmFallbackRequest> {
        self.media_hub.borrow_mut().take_drm_fallback_requests()
    }

    /// Updates `document.visibilityState` / `document.hidden` and dispatches `visibilitychange`.
    pub fn set_visibility(&self, vm: &mut Vm, visible: bool) -> Result<(), VmError> {
        RtcAndSystemHub::set_visibility(&self.rtc_sys_hub, vm, visible)
    }

    /// Drains pending Fullscreen API state transitions (`true` = entered, `false` = exited).
    #[must_use]
    pub fn take_fullscreen_changes(&self) -> Vec<bool> {
        self.rtc_sys_hub.borrow_mut().take_fullscreen_changes()
    }

    /// Returns `(presented_frames, dropped_frames, audio_clock_secs)` for a DOM `<video>`/`<audio>` node.
    #[must_use]
    pub fn media_av_stats(&self, nid: velo_dom::NodeId) -> Option<(u64, u64, f64)> {
        self.media_hub.borrow().av_stats(nid)
    }
}

/// Cooperative HTML5 Event Loop driver binding `velo-js` and `WebApiHandle`.
#[derive(Default)]
pub struct EventLoop;

impl EventLoop {
    #[must_use]
    pub const fn new() -> Self {
        Self
    }

    /// Drives one turn of async Web API completions + microtasks + macrotasks on `vm`.
    pub fn tick(&mut self, vm: &mut Vm, webapi: &WebApiHandle) -> Result<usize, VmError> {
        let mut work = webapi.pump(vm)?;
        work += vm.run_event_loop_until_idle(32)?;
        Ok(work)
    }
}

/// Installs all M3 Web Platform APIs onto `vm` and returns a `WebApiHandle` for driving async I/O.
pub fn install_web_apis(
    vm: &mut Vm,
    config: WebApiConfig,
) -> Result<WebApiHandle, rusqlite::Error> {
    let origin = ParsedUrl::parse(&config.url)
        .map_or_else(|_| String::from("null"), |u| u.origin().serialize());
    let current_url = Rc::new(RefCell::new(config.url));
    let media = Rc::new(RefCell::new(config.media));

    let fetch_hub = streams_fetch::install_streams_and_fetch(
        vm,
        Arc::clone(&config.runtime),
        Arc::clone(&config.http_client),
        Rc::clone(&current_url),
    );
    navigation::install_navigation_and_timing(vm, &current_url, Rc::clone(&media));

    let storage_backend = OriginStorageBackend::open(&origin, config.storage_path.as_deref())?;
    let storage_rc = Rc::new(RefCell::new(storage_backend));
    storage::install_storage_and_idb(vm, &storage_rc);

    crypto::install_crypto(vm);
    velo_wasm::install_webassembly(vm);
    let media_hub = media::install_media_apis(vm, false, &current_url);
    let canvas_hub = canvas2d::install_canvas_and_webgl(vm);
    let audio_hub = webaudio::install_web_audio(vm, false);
    let rtc_sys_hub = webrtc_sys::install_rtc_and_system_apis(vm, &current_url);

    let realtime_hub = realtime::install_realtime_and_workers(
        vm,
        config.runtime,
        config.http_client,
        Rc::clone(&current_url),
        origin,
    );

    Ok(WebApiHandle {
        fetch_hub,
        realtime_hub,
        media_hub,
        canvas_hub,
        _audio_hub: audio_hub,
        rtc_sys_hub,
        current_url,
        media,
    })
}

/// Convenience wrapper installing Web Platform APIs directly onto a `JsRuntime`.
pub fn install_web_apis_on_runtime(
    js: &mut JsRuntime,
    config: WebApiConfig,
) -> Result<WebApiHandle, rusqlite::Error> {
    install_web_apis(js.vm_mut(), config)
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;
    use base64::Engine as _;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use velo_net::ws::{accept_plain_handshake, encode_server_frame, read_single_frame};

    fn eval_str(js: &mut JsRuntime, src: &str) -> String {
        let v = js.eval_script(src).expect("eval");
        js.format_val(v)
    }

    #[test]
    fn fetch_streams_transform_and_abort_controller_with_mock_server() {
        let mut cfg = WebApiConfig::for_url("http://127.0.0.1/");
        let rt = Arc::clone(&cfg.runtime);

        let addr = rt.block_on(async {
            let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
            let addr = listener.local_addr().expect("addr");
            tokio::spawn(async move {
                for _ in 0..6 {
                    let Ok((mut sock, _)) = listener.accept().await else {
                        break;
                    };
                    tokio::spawn(async move {
                        let mut buf = vec![0_u8; 4096];
                        let Ok(n) = sock.read(&mut buf).await else {
                            return;
                        };
                        let req = String::from_utf8_lossy(&buf[..n]);
                        let path = req
                            .lines()
                            .next()
                            .and_then(|l| l.split_whitespace().nth(1))
                            .unwrap_or("/");
                        match path {
                            "/hello" => {
                                let body = r#"{"msg":"velo-fetch-ok"}"#;
                                let resp = format!(
                                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nX-Velo: yes\r\nContent-Length: {}\r\n\r\n{}",
                                    body.len(),
                                    body
                                );
                                let _ = sock.write_all(resp.as_bytes()).await;
                            }
                            "/slow" => {
                                tokio::time::sleep(Duration::from_secs(5)).await;
                                let _ = sock
                                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\nslow")
                                    .await;
                            }
                            _ => {
                                let _ = sock
                                    .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n")
                                    .await;
                            }
                        }
                    });
                }
            });
            addr
        });

        cfg.url = format!("http://{addr}/");
        let mut js = JsRuntime::new();
        let handle = install_web_apis_on_runtime(&mut js, cfg).expect("install");

        js.eval_script(&format!(
            r#"
            var fetchResult = "";
            var streamResult = "";
            var abortResult = "";
            var xhrResult = "";
            var doneCount = 0;

            fetch("http://{addr}/hello").then(async function(resp) {{
                let hdr = resp.headers.get("x-velo");
                let decoder = new TextDecoder();
                let upper = new TransformStream({{
                    transform(chunk, controller) {{
                        controller.enqueue(decoder.decode(chunk).toUpperCase());
                    }}
                }});
                let reader = resp.body.pipeThrough(upper).getReader();
                let chunks = "";
                while (true) {{
                    let r = await reader.read();
                    if (r.done) break;
                    chunks += r.value;
                }}
                streamResult = chunks;
                let j = await resp.json();
                fetchResult = resp.status + ":" + hdr + ":" + j.msg;
                doneCount++;
            }});

            let ac = new AbortController();
            fetch("http://{addr}/slow", {{ signal: ac.signal }}).catch(function(err) {{
                abortResult = err.name;
                doneCount++;
            }});
            ac.abort();

            let xhr = new XMLHttpRequest();
            xhr.open("GET", "http://{addr}/hello");
            xhr.onload = function() {{
                xhrResult = xhr.status + ":" + xhr.getResponseHeader("x-velo");
                doneCount++;
            }};
            xhr.send();
            "#
        ))
        .expect("run fetch script");

        let finished = handle
            .pump_until(js.vm_mut(), Duration::from_secs(5), |vm| {
                helpers::get_prop_val(vm, vm.global, "doneCount").and_then(velo_js::JsVal::as_i32)
                    == Some(3)
            })
            .expect("pump");
        assert!(finished, "fetch/abort/xhr did not settle in time");

        assert_eq!(eval_str(&mut js, "fetchResult"), "200:yes:velo-fetch-ok");
        assert_eq!(
            eval_str(&mut js, "streamResult"),
            r#"{"MSG":"VELO-FETCH-OK"}"#
        );
        assert_eq!(eval_str(&mut js, "abortResult"), "AbortError");
        assert_eq!(eval_str(&mut js, "xhrResult"), "200:yes");
    }

    #[test]
    fn websocket_text_and_binary_echo_via_js_global() {
        let cfg = WebApiConfig::for_url("http://127.0.0.1/");
        let rt = Arc::clone(&cfg.runtime);

        let addr = rt.block_on(async {
            let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
            let addr = listener.local_addr().expect("addr");
            tokio::spawn(async move {
                let (mut sock, _) = listener.accept().await.expect("accept");
                accept_plain_handshake(&mut sock).await.expect("handshake");

                // Echo 1 text + 1 binary frame, then close
                for _ in 0..2 {
                    let (_, op, payload) = read_single_frame(&mut sock).await.expect("read");
                    let reply = encode_server_frame(true, op, &payload);
                    sock.write_all(&reply).await.expect("write");
                }
                let close = encode_server_frame(true, 0x8, &1000_u16.to_be_bytes());
                let _ = sock.write_all(&close).await;
            });
            addr
        });

        let mut js = JsRuntime::new();
        let handle = install_web_apis_on_runtime(&mut js, cfg).expect("install");

        js.eval_script(&format!(
            r#"
            var wsText = "";
            var wsBinLen = 0;
            var wsBinSum = 0;
            var wsClosed = 0;

            let ws = new WebSocket("ws://{addr}/echo");
            ws.onopen = function() {{
                ws.send("hello-velo-ws");
                ws.send(new Uint8Array([10, 20, 30, 40]));
            }};
            ws.onmessage = function(ev) {{
                if (typeof ev.data === "string") {{
                    wsText = ev.data;
                }} else {{
                    let u = new Uint8Array(ev.data);
                    wsBinLen = u.length;
                    wsBinSum = u[0] + u[1] + u[2] + u[3];
                }}
            }};
            ws.onclose = function(ev) {{
                wsClosed = ev.code;
            }};
            "#
        ))
        .expect("ws script");

        let ok = handle
            .pump_until(js.vm_mut(), Duration::from_secs(5), |vm| {
                helpers::get_prop_val(vm, vm.global, "wsClosed").and_then(velo_js::JsVal::as_i32)
                    == Some(1000)
            })
            .expect("pump ws");
        assert!(ok, "WebSocket echo did not complete");

        assert_eq!(eval_str(&mut js, "wsText"), "hello-velo-ws");
        assert_eq!(eval_str(&mut js, "wsBinLen"), "4");
        assert_eq!(eval_str(&mut js, "wsBinSum"), "100");
        assert_eq!(eval_str(&mut js, "wsClosed"), "1000");
    }

    #[test]
    fn sse_eventsource_receives_named_and_default_events() {
        let cfg = WebApiConfig::for_url("http://127.0.0.1/");
        let rt = Arc::clone(&cfg.runtime);

        let addr = rt.block_on(async {
            let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
            let addr = listener.local_addr().expect("addr");
            tokio::spawn(async move {
                let (mut sock, _) = listener.accept().await.expect("accept");
                let mut buf = vec![0_u8; 2048];
                let _ = sock.read(&mut buf).await;
                let resp = concat!(
                    "HTTP/1.1 200 OK\r\n",
                    "Content-Type: text/event-stream\r\n",
                    "Connection: close\r\n\r\n",
                    "id: 1\n",
                    "data: first-msg\n\n",
                    "id: 2\n",
                    "event: ping\n",
                    "data: custom-payload\n\n"
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            });
            addr
        });

        let mut js = JsRuntime::new();
        let handle = install_web_apis_on_runtime(&mut js, cfg).expect("install");

        js.eval_script(&format!(
            r#"
            var sseLog = [];
            var sseDone = false;
            let es = new EventSource("http://{addr}/events");
            es.onmessage = function(e) {{
                sseLog.push("msg:" + e.lastEventId + ":" + e.data);
            }};
            es.addEventListener("ping", function(e) {{
                sseLog.push("ping:" + e.lastEventId + ":" + e.data);
                sseDone = true;
                es.close();
            }});
            "#
        ))
        .expect("sse script");

        let ok = handle
            .pump_until(js.vm_mut(), Duration::from_secs(5), |vm| {
                helpers::get_prop_val(vm, vm.global, "sseDone").and_then(velo_js::JsVal::as_bool)
                    == Some(true)
            })
            .expect("pump sse");
        assert!(ok, "SSE events did not arrive");

        assert_eq!(
            eval_str(&mut js, "sseLog.join('|')"),
            "msg:1:first-msg|ping:2:custom-payload"
        );
    }

    #[test]
    fn indexeddb_sqlite_wal_crud_index_cursor_and_web_storage() {
        let cfg = WebApiConfig::for_url("https://app.velo.test/");
        let mut js = JsRuntime::new();
        let handle = install_web_apis_on_runtime(&mut js, cfg).expect("install");

        js.eval_script(
            r#"
            localStorage.setItem("theme", "dark");
            sessionStorage.setItem("tab", "42");
            var lsVal = localStorage.getItem("theme");
            var ssVal = sessionStorage.getItem("tab");

            var idbResult = "";
            var idbDone = false;

            let openReq = indexedDB.open("velo_chat", 1);
            openReq.onupgradeneeded = function(e) {
                let db = e.target.result;
                let store = db.createObjectStore("messages", { keyPath: "id" });
                store.createIndex("by_room", "room", { unique: false });
            };
            openReq.onsuccess = function(e) {
                let db = e.target.result;
                let tx = db.transaction("messages", "readwrite");
                let store = tx.objectStore("messages");
                store.put({ id: 1, room: "general", text: "alpha" });
                store.put({ id: 2, room: "dev", text: "beta" });
                store.put({ id: 3, room: "general", text: "gamma" });

                let getReq = store.get(2);
                getReq.onsuccess = function() {
                    let single = getReq.result.text;
                    let idx = store.index("by_room");
                    let range = IDBKeyRange.only("general");
                    let cursorReq = idx.openCursor(range);
                    let collected = [];
                    cursorReq.onsuccess = function(ce) {
                        let cur = ce.target.result;
                        if (cur) {
                            collected.push(cur.value.id + ":" + cur.value.text);
                            cur.continue();
                        } else {
                            let delReq = store.delete(2);
                            delReq.onsuccess = function() {
                                let cntReq = store.count();
                                cntReq.onsuccess = function() {
                                    idbResult = single + "|" + collected.join(",") + "|count=" + cntReq.result;
                                    idbDone = true;
                                };
                            };
                        }
                    };
                };
            };
            "#,
        )
        .expect("idb script");

        let ok = handle
            .pump_until(js.vm_mut(), Duration::from_secs(2), |vm| {
                helpers::get_prop_val(vm, vm.global, "idbDone").and_then(velo_js::JsVal::as_bool)
                    == Some(true)
            })
            .expect("pump idb");
        assert!(ok, "IndexedDB callbacks did not finish");

        assert_eq!(eval_str(&mut js, "lsVal"), "dark");
        assert_eq!(eval_str(&mut js, "ssVal"), "42");
        assert_eq!(
            eval_str(&mut js, "idbResult"),
            "beta|1:alpha,3:gamma|count=2"
        );
    }

    #[test]
    fn webcrypto_aes_gcm_cbc_ecdh_ecdsa_ed25519_hkdf_pbkdf2_hmac_sha() {
        let cfg = WebApiConfig::for_url("https://crypto.velo.test/");
        let mut js = JsRuntime::new();
        let handle = install_web_apis_on_runtime(&mut js, cfg).expect("install");

        js.eval_script(
            r#"
            var cryptoSummary = "";
            var cryptoDone = false;

            (async function() {
                let rnd = crypto.getRandomValues(new Uint8Array(16));
                let uuid = crypto.randomUUID();

                // SHA-256
                let enc = new TextEncoder();
                let dec = new TextDecoder();
                let sha = await crypto.subtle.digest("SHA-256", enc.encode("velo"));
                let shaLen = new Uint8Array(sha).length;

                // ECDH P-256 key agreement -> HKDF -> AES-GCM roundtrip
                let alice = await crypto.subtle.generateKey({ name: "ECDH", namedCurve: "P-256" }, true, ["deriveBits"]);
                let bob = await crypto.subtle.generateKey({ name: "ECDH", namedCurve: "P-256" }, true, ["deriveBits"]);
                let sharedA = await crypto.subtle.deriveBits({ name: "ECDH", public: bob.publicKey }, alice.privateKey, 256);
                let sharedB = await crypto.subtle.deriveBits({ name: "ECDH", public: alice.publicKey }, bob.privateKey, 256);
                let aBytes = new Uint8Array(sharedA);
                let bBytes = new Uint8Array(sharedB);
                let ecdhMatch = aBytes.length === 32 && aBytes[0] === bBytes[0] && aBytes[31] === bBytes[31];

                // HKDF derive AES-GCM key
                let hkdfBase = await crypto.subtle.importKey("raw", sharedA, "HKDF", false, ["deriveKey"]);
                let salt = new Uint8Array(16);
                let gcmKey = await crypto.subtle.deriveKey(
                    { name: "HKDF", hash: "SHA-256", salt: salt, info: enc.encode("velo-e2ee") },
                    hkdfBase,
                    { name: "AES-GCM", length: 256 },
                    false,
                    ["encrypt", "decrypt"]
                );
                let iv = crypto.getRandomValues(new Uint8Array(12));
                let ct = await crypto.subtle.encrypt({ name: "AES-GCM", iv: iv }, gcmKey, enc.encode("secret-msg"));
                let pt = await crypto.subtle.decrypt({ name: "AES-GCM", iv: iv }, gcmKey, ct);
                let gcmText = dec.decode(pt);

                // AES-CBC roundtrip
                let cbcKey = await crypto.subtle.generateKey({ name: "AES-CBC", length: 128 }, true, ["encrypt", "decrypt"]);
                let cbcIv = crypto.getRandomValues(new Uint8Array(16));
                let cbcCt = await crypto.subtle.encrypt({ name: "AES-CBC", iv: cbcIv }, cbcKey, enc.encode("cbc-ok"));
                let cbcPt = await crypto.subtle.decrypt({ name: "AES-CBC", iv: cbcIv }, cbcKey, cbcCt);
                let cbcText = dec.decode(cbcPt);

                // ECDSA P-256 sign/verify + Ed25519 sign/verify + HMAC + PBKDF2
                let ecdsa = await crypto.subtle.generateKey({ name: "ECDSA", namedCurve: "P-256" }, true, ["sign", "verify"]);
                let sig = await crypto.subtle.sign({ name: "ECDSA", hash: "SHA-256" }, ecdsa.privateKey, enc.encode("doc"));
                let ecdsaOk = await crypto.subtle.verify({ name: "ECDSA", hash: "SHA-256" }, ecdsa.publicKey, sig, enc.encode("doc"));

                let ed = await crypto.subtle.generateKey("Ed25519", true, ["sign", "verify"]);
                let edSig = await crypto.subtle.sign("Ed25519", ed.privateKey, enc.encode("ed-doc"));
                let edOk = await crypto.subtle.verify("Ed25519", ed.publicKey, edSig, enc.encode("ed-doc"));

                let hmacKey = await crypto.subtle.generateKey({ name: "HMAC", hash: "SHA-256" }, true, ["sign", "verify"]);
                let mac = await crypto.subtle.sign("HMAC", hmacKey, enc.encode("mac-data"));
                let macOk = await crypto.subtle.verify("HMAC", hmacKey, mac, enc.encode("mac-data"));

                let pbBase = await crypto.subtle.importKey("raw", enc.encode("passphrase"), "PBKDF2", false, ["deriveBits"]);
                let pbBits = await crypto.subtle.deriveBits({ name: "PBKDF2", salt: salt, iterations: 1000, hash: "SHA-256" }, pbBase, 256);

                cryptoSummary = [
                    rnd.length,
                    uuid.length,
                    shaLen,
                    ecdhMatch,
                    gcmText,
                    cbcText,
                    ecdsaOk,
                    edOk,
                    macOk,
                    new Uint8Array(pbBits).length
                ].join("|");
                cryptoDone = true;
            })();
            "#,
        )
        .expect("crypto script");

        let ok = handle
            .pump_until(js.vm_mut(), Duration::from_secs(5), |vm| {
                helpers::get_prop_val(vm, vm.global, "cryptoDone").and_then(velo_js::JsVal::as_bool)
                    == Some(true)
            })
            .expect("pump crypto");
        assert!(ok, "WebCrypto async pipeline did not finish");

        assert_eq!(
            eval_str(&mut js, "cryptoSummary"),
            "16|36|32|true|secret-msg|cbc-ok|true|true|true|32"
        );
    }

    #[test]
    fn dedicated_worker_postmessage_transferable_arraybuffer_and_channels() {
        let cfg = WebApiConfig::for_url("https://workers.velo.test/");
        let mut js = JsRuntime::new();
        let handle = install_web_apis_on_runtime(&mut js, cfg).expect("install");

        js.eval_script(
            r#"
            var workerOut = "";
            var detachedLen = -1;
            var mcOut = "";
            var bcOut = "";
            var allDone = false;

            // Worker with Transferable ArrayBuffer
            let src = "self.onmessage = function(e) { let u = new Uint8Array(e.data.buf); for (let i = 0; i < u.length; i++) u[i] *= 2; self.postMessage({ tag: e.data.tag, buf: e.data.buf }, [e.data.buf]); };";
            let w = new Worker("data:text/javascript," + src);
            let ab = new ArrayBuffer(4);
            let view = new Uint8Array(ab);
            view[0] = 3; view[1] = 5; view[2] = 7; view[3] = 9;

            w.onmessage = function(e) {
                let r = new Uint8Array(e.data.buf);
                workerOut = e.data.tag + ":" + r[0] + "," + r[1] + "," + r[2] + "," + r[3];
                w.terminate();
                allDone = true;
            };
            w.postMessage({ tag: "doubled", buf: ab }, [ab]);
            detachedLen = ab.byteLength;

            // MessageChannel
            let mc = new MessageChannel();
            mc.port2.onmessage = function(e) { mcOut = e.data; };
            mc.port1.postMessage("ping-port");

            // BroadcastChannel
            let bc1 = new BroadcastChannel("sync");
            let bc2 = new BroadcastChannel("sync");
            bc2.onmessage = function(e) { bcOut = e.data; };
            bc1.postMessage("hello-bc");
            "#,
        )
        .expect("worker script");

        let ok = handle
            .pump_until(js.vm_mut(), Duration::from_secs(5), |vm| {
                helpers::get_prop_val(vm, vm.global, "allDone").and_then(velo_js::JsVal::as_bool)
                    == Some(true)
            })
            .expect("pump worker");
        assert!(ok, "Worker did not reply");

        assert_eq!(eval_str(&mut js, "detachedLen"), "0");
        assert_eq!(eval_str(&mut js, "workerOut"), "doubled:6,10,14,18");
        assert_eq!(eval_str(&mut js, "mcOut"), "ping-port");
        assert_eq!(eval_str(&mut js, "bcOut"), "hello-bc");
    }

    #[test]
    fn navigation_history_location_matchmedia_performance_url_blob_structured_clone() {
        let mut cfg = WebApiConfig::for_url("https://velo.dev/docs?tab=api&v=1#top");
        cfg.media = MediaContext {
            viewport_width: 1280.0,
            viewport_height: 720.0,
            prefers_dark: true,
        };
        let mut js = JsRuntime::new();
        let handle = install_web_apis_on_runtime(&mut js, cfg).expect("install");

        js.eval_script(
            r#"
            var popStateVal = "";
            var blobText = "";
            window.addEventListener("popstate", function(e) {
                popStateVal = e.state ? e.state.page : "null";
            });

            let u = new URL("/search?q=rust+browser&k=1", "https://velo.dev:443/base/");
            u.searchParams.append("k", "2");
            var urlCheck = u.hostname + "|" + u.pathname + "|" + u.searchParams.get("q") + "|" + u.searchParams.getAll("k").join(",");

            history.pushState({ page: "p1" }, "", "/page1");
            history.pushState({ page: "p2" }, "", "/page2");
            history.back();

            var darkMatch = matchMedia("(prefers-color-scheme: dark)").matches;
            var wideMatch = matchMedia("(min-width: 1000px)").matches;
            var narrowMatch = matchMedia("(max-width: 500px)").matches;

            performance.mark("start");
            let b64 = atob(btoa("VeloBrowser"));
            let obj = { a: 1, nested: [2, 3] };
            obj.self = obj;
            let cloned = structuredClone(obj);
            var cloneOk = (cloned !== obj) && (cloned.self === cloned) && (cloned.nested[1] === 3);
            performance.mark("end");
            let m = performance.measure("work", "start", "end");
            var perfOk = (typeof performance.now() === "number") && (m.duration >= 0) && (performance.getEntriesByType("mark").length === 2);

            let blob = new Blob(["Hello ", "Velo!"], { type: "text/plain" });
            var blobSize = blob.size;
            blob.slice(6, 11).text().then(function(t) { blobText = t; });
            var b64Check = b64;
            "#,
        )
        .expect("nav script");

        let _ = handle.pump(js.vm_mut()).expect("pump");
        let _ = js.run_event_loop_until_idle(32).expect("loop");

        assert_eq!(
            eval_str(&mut js, "urlCheck"),
            "velo.dev|/search|rust browser|1,2"
        );
        assert_eq!(eval_str(&mut js, "location.pathname"), "/page1");
        assert_eq!(eval_str(&mut js, "popStateVal"), "p1");
        assert_eq!(eval_str(&mut js, "darkMatch"), "true");
        assert_eq!(eval_str(&mut js, "wideMatch"), "true");
        assert_eq!(eval_str(&mut js, "narrowMatch"), "false");
        assert_eq!(eval_str(&mut js, "cloneOk"), "true");
        assert_eq!(eval_str(&mut js, "perfOk"), "true");
        assert_eq!(eval_str(&mut js, "b64Check"), "VeloBrowser");
        assert_eq!(eval_str(&mut js, "blobSize"), "11");
        assert_eq!(eval_str(&mut js, "blobText"), "Velo!");
        assert_eq!(handle.current_url(), "https://velo.dev/page1");
    }

    #[test]
    fn canvas2d_fillrect_transforms_gradient_imagedata_todataurl_and_offscreen() {
        let cfg = WebApiConfig::for_url("https://canvas.velo.test/");
        let mut js = JsRuntime::new();
        let doc =
            velo_dom::parse_html(r#"<canvas id="c" width="20" height="20"></canvas>"#).document;
        js.attach_dom(doc);
        let handle = install_web_apis_on_runtime(&mut js, cfg).expect("install");

        js.eval_script(
            r##"
            let c = document.getElementById("c");
            let ctx = c.getContext("2d");
            ctx.fillStyle = "#ff0000";
            ctx.fillRect(0, 0, 10, 10);

            ctx.save();
            ctx.translate(10, 10);
            ctx.fillStyle = "#00ff00";
            ctx.fillRect(0, 0, 10, 10);
            ctx.restore();

            let img = ctx.getImageData(2, 2, 1, 1);
            let img2 = ctx.getImageData(12, 12, 1, 1);
            var pxRed = img.data[0] + "," + img.data[1] + "," + img.data[2] + "," + img.data[3];
            var pxGreen = img2.data[0] + "," + img2.data[1] + "," + img2.data[2] + "," + img2.data[3];

            // putImageData roundtrip
            let custom = ctx.createImageData(2, 2);
            custom.data[0] = 10; custom.data[1] = 20; custom.data[2] = 200; custom.data[3] = 255;
            ctx.putImageData(custom, 0, 12);
            let readBack = ctx.getImageData(0, 12, 1, 1);
            var pxPut = readBack.data[0] + "," + readBack.data[1] + "," + readBack.data[2];

            // Gradient + arc + text
            let grad = ctx.createLinearGradient(0, 0, 20, 0);
            grad.addColorStop(0, "#000000");
            grad.addColorStop(1, "#ffffff");
            ctx.fillStyle = grad;
            ctx.beginPath();
            ctx.arc(15, 5, 3, 0, Math.PI * 2);
            ctx.fill();
            ctx.fillText("Hi", 2, 18);

            var dataUrl = c.toDataURL("image/png");

            // OffscreenCanvas + convertToBlob
            var offBlobSize = 0;
            let off = new OffscreenCanvas(8, 8);
            let octx = off.getContext("2d");
            octx.fillStyle = "#0000ff";
            octx.fillRect(0, 0, 8, 8);
            off.convertToBlob().then(function(b) { offBlobSize = b.size; });
            "##,
        )
        .expect("canvas2d script");

        let _ = handle.pump(js.vm_mut()).expect("pump");
        let _ = js.run_event_loop_until_idle(16).expect("loop");

        assert_eq!(eval_str(&mut js, "pxRed"), "255,0,0,255");
        assert_eq!(eval_str(&mut js, "pxGreen"), "0,255,0,255");
        assert_eq!(eval_str(&mut js, "pxPut"), "10,20,200");
        let url = eval_str(&mut js, "dataUrl");
        assert!(url.starts_with("data:image/png;base64,"));
        // Verify valid PNG magic header after base64 decoding
        let b64_part = url.trim_start_matches("data:image/png;base64,");
        let png_bytes = base64::engine::general_purpose::STANDARD
            .decode(b64_part)
            .expect("valid base64");
        assert_eq!(&png_bytes[0..8], &[137, 80, 78, 71, 13, 10, 26, 10]);
        assert!(
            eval_str(&mut js, "offBlobSize")
                .parse::<usize>()
                .unwrap_or(0)
                > 20
        );
        assert_eq!(handle.take_dirty_canvas_surfaces().len(), 1);
    }

    #[test]
    fn webgl_draws_triangle_and_readpixels_verifies_rasterized_color() {
        let cfg = WebApiConfig::for_url("https://gl.velo.test/");
        let mut js = JsRuntime::new();
        let doc =
            velo_dom::parse_html(r#"<canvas id="glc" width="32" height="32"></canvas>"#).document;
        js.attach_dom(doc);
        let _handle = install_web_apis_on_runtime(&mut js, cfg).expect("install");

        js.eval_script(
            r#"
            let c = document.getElementById("glc");
            let gl = c.getContext("webgl2");
            gl.viewport(0, 0, 32, 32);
            gl.clearColor(0.0, 0.0, 0.0, 1.0);
            gl.clear(gl.COLOR_BUFFER_BIT);

            let vs = gl.createShader(gl.VERTEX_SHADER);
            gl.shaderSource(vs, "attribute vec2 aPos; void main() { gl_Position = vec4(aPos, 0.0, 1.0); }");
            gl.compileShader(vs);
            var vsOk = gl.getShaderParameter(vs, gl.COMPILE_STATUS);

            let fs = gl.createShader(gl.FRAGMENT_SHADER);
            gl.shaderSource(fs, "precision mediump float; uniform vec4 uColor; void main() { gl_FragColor = uColor; }");
            gl.compileShader(fs);
            var fsOk = gl.getShaderParameter(fs, gl.COMPILE_STATUS);

            let prog = gl.createProgram();
            gl.attachShader(prog, vs);
            gl.attachShader(prog, fs);
            gl.linkProgram(prog);
            var linkOk = gl.getProgramParameter(prog, gl.LINK_STATUS);
            gl.useProgram(prog);

            let buf = gl.createBuffer();
            gl.bindBuffer(gl.ARRAY_BUFFER, buf);
            let verts = new Float32Array([
                 0.0,  0.8,
                -0.8, -0.8,
                 0.8, -0.8
            ]);
            gl.bufferData(gl.ARRAY_BUFFER, verts, gl.STATIC_DRAW);

            let loc = gl.getAttribLocation(prog, "aPos");
            gl.enableVertexAttribArray(loc);
            gl.vertexAttribPointer(loc, 2, gl.FLOAT, false, 0, 0);

            let uCol = gl.getUniformLocation(prog, "uColor");
            gl.uniform4f(uCol, 0.0, 1.0, 0.5, 1.0);
            gl.drawArrays(gl.TRIANGLES, 0, 3);

            let center = new Uint8Array(4);
            gl.readPixels(16, 16, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, center);
            var centerPx = center[0] + "," + center[1] + "," + center[2] + "," + center[3];

            let corner = new Uint8Array(4);
            gl.readPixels(0, 31, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, corner);
            var cornerPx = corner[0] + "," + corner[1] + "," + corner[2] + "," + corner[3];
            "#,
        )
        .expect("webgl script");

        assert_eq!(eval_str(&mut js, "vsOk"), "true");
        assert_eq!(eval_str(&mut js, "fsOk"), "true");
        assert_eq!(eval_str(&mut js, "linkOk"), "true");
        assert_eq!(eval_str(&mut js, "centerPx"), "0,255,128,255");
        assert_eq!(eval_str(&mut js, "cornerPx"), "0,0,0,255");
    }

    #[test]
    fn offline_audio_context_renders_oscillator_gain_biquad_analyser_graph() {
        let cfg = WebApiConfig::for_url("https://audio.velo.test/");
        let mut js = JsRuntime::new();
        let handle = install_web_apis_on_runtime(&mut js, cfg).expect("install");

        js.eval_script(
            r#"
            var audioDone = false;
            var peakSample = 0;
            var renderedLen = 0;
            var analyserEnergy = 0;

            let offline = new OfflineAudioContext(1, 256, 8000);
            let osc = offline.createOscillator();
            osc.type = "sine";
            osc.frequency.value = 400;

            let gain = offline.createGain();
            gain.gain.value = 0.5;

            let filt = offline.createBiquadFilter();
            filt.type = "lowpass";
            filt.frequency.value = 2000;

            let analyser = offline.createAnalyser();
            osc.connect(gain);
            gain.connect(filt);
            filt.connect(analyser);
            analyser.connect(offline.destination);
            osc.start(0);

            offline.startRendering().then(function(buf) {
                renderedLen = buf.length;
                let ch = buf.getChannelData(0);
                let mx = 0;
                for (let i = 0; i < ch.length; i++) {
                    let a = Math.abs(ch[i]);
                    if (a > mx) mx = a;
                }
                peakSample = mx;
                let freq = new Uint8Array(16);
                analyser.getByteFrequencyData(freq);
                analyserEnergy = freq[0];
                audioDone = true;
            });
            "#,
        )
        .expect("webaudio script");

        let ok = handle
            .pump_until(js.vm_mut(), Duration::from_secs(2), |vm| {
                helpers::get_prop_val(vm, vm.global, "audioDone").and_then(velo_js::JsVal::as_bool)
                    == Some(true)
            })
            .expect("pump audio");
        assert!(ok, "OfflineAudioContext did not resolve");
        assert_eq!(eval_str(&mut js, "renderedLen"), "256");
        let peak: f64 = eval_str(&mut js, "peakSample").parse().expect("peak f64");
        assert!(
            peak > 0.25 && peak <= 0.65,
            "expected ~0.5 attenuated sine peak, got {peak}"
        );
        let energy: i32 = eval_str(&mut js, "analyserEnergy").parse().expect("energy");
        assert!(
            energy > 20,
            "expected non-zero analyser RMS energy, got {energy}"
        );
    }

    #[test]
    fn webrtc_loopback_datachannel_webauthn_fullscreen_and_page_visibility() {
        let cfg = WebApiConfig::for_url("https://rtc.velo.test/call");
        let mut js = JsRuntime::new();
        let doc = velo_dom::parse_html(r#"<div id="stage"></div>"#).document;
        js.attach_dom(doc);
        let handle = install_web_apis_on_runtime(&mut js, cfg).expect("install");

        js.eval_script(
            r#"
            var rtcLog = [];
            var rtcDone = false;
            var webauthnOk = false;
            var mediaTracks = 0;
            var visChanges = [];

            document.addEventListener("visibilitychange", function() {
                visChanges.push(document.visibilityState + ":" + document.hidden);
            });

            (async function() {
                // 1. WebRTC loopback peer-to-peer RTCDataChannel
                let pc1 = new RTCPeerConnection();
                let pc2 = new RTCPeerConnection();

                let dc1 = pc1.createDataChannel("chat");
                dc1.onmessage = function(e) {
                    rtcLog.push("pc1:" + e.data);
                    rtcDone = true;
                };
                pc2.ondatachannel = function(ev) {
                    let dc2 = ev.channel;
                    dc2.onmessage = function(me) {
                        rtcLog.push("pc2:" + me.data);
                        dc2.send("pong-from-pc2");
                    };
                };

                let offer = await pc1.createOffer();
                await pc1.setLocalDescription(offer);
                await pc2.setRemoteDescription(offer);
                let answer = await pc2.createAnswer();
                await pc2.setLocalDescription(answer);
                await pc1.setRemoteDescription(answer);

                dc1.onopen = function() {
                    dc1.send("ping-from-pc1");
                };

                // 2. getUserMedia
                let stream = await navigator.mediaDevices.getUserMedia({ audio: true, video: true });
                mediaTracks = stream.getTracks().length;

                // 3. WebAuthn create + get
                let ch = new Uint8Array([1, 2, 3, 4, 5, 6, 7, 8]);
                let created = await navigator.credentials.create({
                    publicKey: { rp: { id: "rtc.velo.test", name: "Velo" }, user: { id: ch, name: "u" }, challenge: ch }
                });
                let asserted = await navigator.credentials.get({
                    publicKey: { rpId: "rtc.velo.test", challenge: ch }
                });
                webauthnOk = (created.type === "public-key")
                    && (asserted.id === created.id)
                    && (asserted.response.signature.byteLength > 32);

                // 4. Fullscreen API
                let el = document.getElementById("stage");
                await el.requestFullscreen();
            })();
            "#,
        )
        .expect("rtc+sys script");

        let ok = handle
            .pump_until(js.vm_mut(), Duration::from_secs(2), |vm| {
                helpers::get_prop_val(vm, vm.global, "rtcDone").and_then(velo_js::JsVal::as_bool)
                    == Some(true)
            })
            .expect("pump rtc");
        assert!(ok, "WebRTC loopback DataChannel did not complete");

        assert_eq!(
            eval_str(&mut js, "rtcLog.join('|')"),
            "pc2:ping-from-pc1|pc1:pong-from-pc2"
        );
        assert_eq!(eval_str(&mut js, "mediaTracks"), "2");
        assert_eq!(eval_str(&mut js, "webauthnOk"), "true");
        assert_eq!(handle.take_fullscreen_changes(), vec![true]);

        // Page Visibility transition
        handle.set_visibility(js.vm_mut(), false).expect("hide");
        handle.set_visibility(js.vm_mut(), true).expect("show");
        assert_eq!(
            eval_str(&mut js, "visChanges.join(',')"),
            "hidden:true,visible:false"
        );
    }
}
