//! End-to-End Standard SPA Regression Profiles (zero site-specific hacks):
//! 1. **Video SPA Profile**: Custom Elements v1 + Shadow DOM + JSON state hydration
//!    (`__INITIAL_DATA__`) + `MutationObserver` + MSE fMP4 streaming + A/V clock + seek +
//!    dirty-rect `velo-paint` pixel verification.
//! 2. **E2EE Messaging SPA Profile**: WebCrypto ECDH P-256 + HKDF + AES-GCM-256 +
//!    WebSocket loopback transport + SQLite WAL IndexedDB + WebAssembly 2.0 checksum +
//!    `contenteditable` composer editing + Canvas 2D QR code rasterization & PNG export.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::Arc;
use std::thread;
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpListener as AsyncTcpListener;
use velo_dom::parse_html;
use velo_engine::{EngineStateSnapshot, RenderEngine, ViewportBounds};
use velo_js::JsRuntime;
use velo_layout::Rect;
use velo_net::ws::{accept_plain_handshake, encode_server_frame, read_single_frame};
use velo_runtime::VeloNativeEngine;
use velo_webapi::helpers::get_prop_val;
use velo_webapi::{WebApiConfig, install_web_apis_on_runtime};

/// Report returned by an end-to-end SPA conformance profile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpaProfileReport {
    pub profile: &'static str,
    pub passed: bool,
    pub checks: Vec<String>,
    pub error: Option<String>,
}

fn mp4_box(fourcc: [u8; 4], payload: &[u8]) -> Vec<u8> {
    let size = (8 + payload.len()) as u32;
    let mut out = Vec::with_capacity(size as usize);
    out.extend_from_slice(&size.to_be_bytes());
    out.extend_from_slice(&fourcc);
    out.extend_from_slice(payload);
    out
}

fn mp4_full_box(fourcc: [u8; 4], version: u8, flags: u32, payload: &[u8]) -> Vec<u8> {
    let mut body = Vec::with_capacity(4 + payload.len());
    body.push(version);
    body.extend_from_slice(&flags.to_be_bytes()[1..4]);
    body.extend_from_slice(payload);
    mp4_box(fourcc, &body)
}

fn make_fmp4_init(timescale: u32, duration_ticks: u32) -> Vec<u8> {
    let mut ftyp_b = Vec::new();
    ftyp_b.extend_from_slice(b"isom");
    ftyp_b.extend_from_slice(&0_u32.to_be_bytes());
    ftyp_b.extend_from_slice(b"isommp41");
    let ftyp = mp4_box(*b"ftyp", &ftyp_b);

    let mut mvhd_b = vec![0_u8; 8];
    mvhd_b.extend_from_slice(&timescale.to_be_bytes());
    mvhd_b.extend_from_slice(&duration_ticks.to_be_bytes());
    let mvhd = mp4_full_box(*b"mvhd", 0, 0, &mvhd_b);

    let mut tkhd_b = vec![0_u8; 8];
    tkhd_b.extend_from_slice(&1_u32.to_be_bytes());
    let tkhd = mp4_full_box(*b"tkhd", 0, 3, &tkhd_b);

    let mut mdhd_b = vec![0_u8; 8];
    mdhd_b.extend_from_slice(&timescale.to_be_bytes());
    mdhd_b.extend_from_slice(&duration_ticks.to_be_bytes());
    let mdhd = mp4_full_box(*b"mdhd", 0, 0, &mdhd_b);

    let mut hdlr_b = vec![0_u8; 4];
    hdlr_b.extend_from_slice(b"vide");
    hdlr_b.extend_from_slice(&[0_u8; 12]);
    let hdlr = mp4_full_box(*b"hdlr", 0, 0, &hdlr_b);

    let mut avc1_b = vec![0_u8; 24];
    avc1_b.extend_from_slice(&2_u16.to_be_bytes());
    avc1_b.extend_from_slice(&2_u16.to_be_bytes());
    let avc1 = mp4_box(*b"avc1", &avc1_b);

    let mut stsd_b = Vec::new();
    stsd_b.extend_from_slice(&1_u32.to_be_bytes());
    stsd_b.extend_from_slice(&avc1);
    let stsd = mp4_full_box(*b"stsd", 0, 0, &stsd_b);

    let stbl = mp4_box(*b"stbl", &stsd);
    let minf = mp4_box(*b"minf", &stbl);
    let mut mdia_b = Vec::new();
    mdia_b.extend_from_slice(&mdhd);
    mdia_b.extend_from_slice(&hdlr);
    mdia_b.extend_from_slice(&minf);
    let mdia = mp4_box(*b"mdia", &mdia_b);

    let mut trak_b = Vec::new();
    trak_b.extend_from_slice(&tkhd);
    trak_b.extend_from_slice(&mdia);
    let trak = mp4_box(*b"trak", &trak_b);

    let mut moov_b = Vec::new();
    moov_b.extend_from_slice(&mvhd);
    moov_b.extend_from_slice(&trak);
    let moov = mp4_box(*b"moov", &moov_b);

    let mut out = ftyp;
    out.extend_from_slice(&moov);
    out
}

fn make_vraw_frame(rgba: [u8; 4]) -> Vec<u8> {
    let mut out = Vec::with_capacity(24);
    out.extend_from_slice(b"VRAW");
    out.extend_from_slice(&2_u16.to_be_bytes());
    out.extend_from_slice(&2_u16.to_be_bytes());
    for _ in 0..4 {
        out.extend_from_slice(&rgba);
    }
    out
}

fn make_fmp4_seg(seq: u32, base_decode_time: u32, duration: u32, payload: &[u8]) -> Vec<u8> {
    let mfhd = mp4_full_box(*b"mfhd", 0, 0, &seq.to_be_bytes());
    let tfhd = mp4_full_box(*b"tfhd", 0, 0, &1_u32.to_be_bytes());
    let tfdt = mp4_full_box(*b"tfdt", 0, 0, &base_decode_time.to_be_bytes());
    let mut trun_b = Vec::new();
    trun_b.extend_from_slice(&1_u32.to_be_bytes());
    trun_b.extend_from_slice(&duration.to_be_bytes());
    trun_b.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    let trun = mp4_full_box(*b"trun", 0, 0x0000_0300, &trun_b);

    let mut traf_b = Vec::new();
    traf_b.extend_from_slice(&tfhd);
    traf_b.extend_from_slice(&tfdt);
    traf_b.extend_from_slice(&trun);
    let traf = mp4_box(*b"traf", &traf_b);

    let mut moof_b = Vec::new();
    moof_b.extend_from_slice(&mfhd);
    moof_b.extend_from_slice(&traf);
    let moof = mp4_box(*b"moof", &moof_b);
    let mdat = mp4_box(*b"mdat", payload);

    let mut out = moof;
    out.extend_from_slice(&mdat);
    out
}

/// Profile 1: Video SPA (Shadow DOM + Custom Elements + JSON hydration + MutationObserver + MSE fMP4 + seek).
#[must_use]
pub fn run_video_spa_profile() -> SpaProfileReport {
    let mut checks = Vec::new();
    let Ok(listener) = TcpListener::bind("127.0.0.1:0") else {
        return SpaProfileReport {
            profile: "video-spa",
            passed: false,
            checks,
            error: Some(String::from("failed to bind local HTTP server")),
        };
    };
    let Ok(local_addr) = listener.local_addr() else {
        return SpaProfileReport {
            profile: "video-spa",
            passed: false,
            checks,
            error: Some(String::from("failed to inspect local address")),
        };
    };
    let port = local_addr.port();

    let init_seg = make_fmp4_init(1000, 3000);
    let seg0 = make_fmp4_seg(1, 0, 1000, &make_vraw_frame([220, 40, 40, 255]));
    let seg1 = make_fmp4_seg(2, 1000, 1000, &make_vraw_frame([40, 210, 80, 255]));
    let seg2 = make_fmp4_seg(3, 2000, 1000, &make_vraw_frame([40, 100, 230, 255]));

    let html = r#"<!DOCTYPE html>
<html>
<head><title>Video SPA Conformance</title></head>
<body style="margin: 0px;">
  <velo-player id="player">
    <span slot="meta" id="title-slot">Loading...</span>
  </velo-player>
  <video id="stream" style="position: absolute; left: 10px; top: 10px; width: 80px; height: 60px;"></video>
  <script>
    window.__INITIAL_DATA__ = JSON.parse('{"videoTitle":"Rust Engine Demo","segments":["/init.mp4","/s0.m4s","/s1.m4s","/s2.m4s"]}');
    var spaState = { upgraded: false, hydratedTitle: "", mutations: 0, ready: false, events: [] };

    class VeloPlayerElement extends HTMLElement {
      connectedCallback() {
        const sr = this.attachShadow({ mode: "open" });
        const slot = document.createElement("slot");
        slot.setAttribute("name", "meta");
        sr.appendChild(slot);
        spaState.upgraded = (sr.mode === "open");
      }
    }
    customElements.define("velo-player", VeloPlayerElement);

    const titleEl = document.getElementById("title-slot");
    const mo = new MutationObserver(recs => { spaState.mutations += recs.length; });
    mo.observe(titleEl, { childList: true, characterData: true, subtree: true });
    titleEl.textContent = window.__INITIAL_DATA__.videoTitle;
    spaState.hydratedTitle = titleEl.textContent;

    const v = document.getElementById("stream");
    v.addEventListener("loadedmetadata", () => spaState.events.push("loadedmetadata"));
    v.addEventListener("canplay", () => spaState.events.push("canplay"));
    v.addEventListener("seeked", () => spaState.events.push("seeked"));

    const ms = new MediaSource();
    ms.addEventListener("sourceopen", async () => {
      const sb = ms.addSourceBuffer('video/mp4; codecs="avc1.42E01E"');
      for (const path of window.__INITIAL_DATA__.segments) {
        const resp = await fetch(path);
        const buf = await resp.arrayBuffer();
        sb.appendBuffer(buf);
      }
      ms.endOfStream();
      await v.play();
      spaState.ready = true;
    });
    v.src = URL.createObjectURL(ms);
  </script>
</body>
</html>"#;

    let server = thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut stream = stream;
            let mut buf = [0_u8; 2048];
            let Ok(n) = stream.read(&mut buf) else {
                continue;
            };
            if n == 0 {
                continue;
            }
            let req = String::from_utf8_lossy(&buf[..n]);
            let path = req
                .lines()
                .next()
                .and_then(|l| l.split_whitespace().nth(1))
                .unwrap_or("/");
            let (ctype, body): (&str, &[u8]) = match path {
                "/init.mp4" => ("video/mp4", &init_seg),
                "/s0.m4s" => ("video/mp4", &seg0),
                "/s1.m4s" => ("video/mp4", &seg1),
                "/s2.m4s" => ("video/mp4", &seg2),
                "/quit" => {
                    let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
                    break;
                }
                _ => ("text/html; charset=utf-8", html.as_bytes()),
            };
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(body);
            let _ = stream.flush();
        }
    });

    let base = format!("http://127.0.0.1:{port}");
    let engine =
        VeloNativeEngine::new(ViewportBounds::new(0, 0, 120, 80), None).with_deterministic_text();

    let run_res: Result<(), String> = (|| {
        engine
            .navigate(&format!("{base}/watch"))
            .map_err(|e| e.to_string())?;
        for _ in 0..200 {
            let _ = engine.tick_event_loop(16).map_err(|e| e.to_string())?;
            if engine.eval_script("spaState.ready").unwrap_or_default() == "true" {
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
        let errs = engine.script_errors();
        if !errs.is_empty() {
            return Err(format!("script errors: {errs:?}"));
        }
        if engine
            .eval_script("spaState.upgraded")
            .map_err(|e| e.to_string())?
            != "true"
        {
            return Err(String::from("custom element did not upgrade Shadow DOM"));
        }
        checks.push(String::from("custom-element-shadow-dom-upgraded"));

        let hydrated = engine
            .eval_script("spaState.hydratedTitle + ':' + spaState.mutations")
            .map_err(|e| e.to_string())?;
        if !hydrated.starts_with("Rust Engine Demo:") || hydrated.ends_with(":0") {
            return Err(format!(
                "JSON hydration/MutationObserver failed: {hydrated}"
            ));
        }
        checks.push(String::from("json-hydration-and-mutation-observer"));

        let fb0 = engine
            .framebuffer()
            .ok_or_else(|| String::from("missing fb0"))?;
        if fb0.pixel(40, 40) != [220, 40, 40, 255] {
            return Err(format!("unexpected frame0 pixel: {:?}", fb0.pixel(40, 40)));
        }
        checks.push(String::from("mse-fmp4-frame0-painted"));

        let dirty1 = engine.advance_media(1.1).map_err(|e| e.to_string())?;
        if dirty1 != vec![Rect::new(10.0, 10.0, 80.0, 60.0)] {
            return Err(format!("expected video-only dirty rect, got {dirty1:?}"));
        }
        let fb1 = engine
            .framebuffer()
            .ok_or_else(|| String::from("missing fb1"))?;
        if fb1.pixel(40, 40) != [40, 210, 80, 255] {
            return Err(format!("unexpected frame1 pixel: {:?}", fb1.pixel(40, 40)));
        }
        checks.push(String::from("av-clock-frame1-dirty-rect"));

        let _ = engine
            .eval_script("document.getElementById('stream').currentTime = 2.1")
            .map_err(|e| e.to_string())?;
        let evs = engine
            .eval_script("spaState.events.join(',')")
            .map_err(|e| e.to_string())?;
        if !evs.contains("loadedmetadata") || !evs.contains("canplay") || !evs.contains("seeked") {
            return Err(format!("missing media lifecycle events: {evs}"));
        }
        let fb2 = engine
            .framebuffer()
            .ok_or_else(|| String::from("missing fb2"))?;
        if fb2.pixel(40, 40) != [40, 100, 230, 255] {
            return Err(format!(
                "unexpected seek frame2 pixel: {:?}",
                fb2.pixel(40, 40)
            ));
        }
        checks.push(String::from("seek-frame2-and-events"));
        let snapshot = engine.capture_snapshot().map_err(|e| e.to_string())?;
        if snapshot
            .media_time_secs
            .is_none_or(|t| (t - 2.1).abs() > 1e-6)
        {
            return Err("missing media position in snapshot".into());
        }
        let restored = VeloNativeEngine::new(ViewportBounds::new(0, 0, 120, 80), None)
            .with_deterministic_text();
        restored
            .restore_snapshot(&snapshot)
            .map_err(|e| e.to_string())?;
        for _ in 0..200 {
            restored.tick_event_loop(16).map_err(|e| e.to_string())?;
            if restored
                .eval_script("spaState.ready")
                .map_err(|e| e.to_string())?
                == "true"
            {
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
        let position = restored
            .eval_script("document.getElementById('stream').currentTime")
            .map_err(|e| e.to_string())?;
        if position != "2.1"
            || restored
                .eval_script("spaState.ready")
                .map_err(|e| e.to_string())?
                != "true"
        {
            return Err(format!("media position after reload: {position}"));
        }
        checks.push(String::from("media-position-restored"));
        Ok(())
    })();

    if let Ok(mut stream) = std::net::TcpStream::connect(local_addr) {
        let _ = stream.write_all(b"GET /quit HTTP/1.0\r\n\r\n");
    } else {
        return SpaProfileReport {
            profile: "video-spa",
            passed: false,
            checks,
            error: Some("relay shutdown failed".into()),
        };
    }
    let _ = server.join();

    match run_res {
        Ok(()) => SpaProfileReport {
            profile: "video-spa",
            passed: true,
            checks,
            error: None,
        },
        Err(err) => SpaProfileReport {
            profile: "video-spa",
            passed: false,
            checks,
            error: Some(err),
        },
    }
}

/// Minimal valid WebAssembly binary module exporting `fn checksum(len: i32) -> i32`
/// summing bytes `[0..len)` of exported linear `memory`.
fn build_wasm_checksum_module() -> Vec<u8> {
    // Module:
    // (module
    //   (memory (export "memory") 1)
    //   (func (export "checksum") (param i32) (result i32)
    //     (local i32 i32) ;; local 1 = i, local 2 = acc
    //     (block
    //       (loop
    //         (br_if 1 (i32.ge_u (local.get 1) (local.get 0)))
    //         (local.set 2 (i32.add (local.get 2) (i32.load8_u (local.get 1))))
    //         (local.set 1 (i32.add (local.get 1) (i32.const 1)))
    //         (br 0)))
    //     (local.get 2)))
    vec![
        0x00, 0x61, 0x73, 0x6d, // magic
        0x01, 0x00, 0x00, 0x00, // version 1
        // Type section (id=1): 1 func type (i32)->(i32)
        0x01, 0x06, 0x01, 0x60, 0x01, 0x7f, 0x01, 0x7f,
        // Function section (id=3): 1 func using type 0
        0x03, 0x02, 0x01, 0x00, // Memory section (id=5): 1 memory min=1 page
        0x05, 0x03, 0x01, 0x00, 0x01,
        // Export section (id=7): "memory" (mem 0), "checksum" (func 0)
        0x07, 0x15, 0x02, 0x06, b'm', b'e', b'm', b'o', b'r', b'y', 0x02, 0x00, 0x08, b'c', b'h',
        b'e', b'c', b'k', b's', b'u', b'm', 0x00, 0x00, // Code section (id=10)
        0x0a, 0x28, 0x01, 0x26, // 1 body, 38 bytes
        0x01, 0x02, 0x7f, // 2 i32 locals (idx 1=i, idx 2=acc)
        0x02, 0x40, // block
        0x03, 0x40, //   loop
        0x20, 0x01, //     local.get 1
        0x20, 0x00, //     local.get 0
        0x4f, //     i32.ge_u
        0x0d, 0x01, //     br_if 1
        0x20, 0x02, //     local.get 2
        0x20, 0x01, //     local.get 1
        0x2d, 0x00, 0x00, //     i32.load8_u align=0 offset=0
        0x6a, //     i32.add
        0x21, 0x02, //     local.set 2
        0x20, 0x01, //     local.get 1
        0x41, 0x01, //     i32.const 1
        0x6a, //     i32.add
        0x21, 0x01, //     local.set 1
        0x0c, 0x00, //     br 0
        0x0b, //   end loop
        0x0b, // end block
        0x20, 0x02, // local.get 2
        0x0b, // end func
    ]
}

/// Profile 2: E2EE Messaging SPA (WebSocket + WebCrypto ECDH/HKDF/AES-GCM + IndexedDB +
/// WebAssembly + `contenteditable` composer + Canvas 2D QR code).
#[must_use]
pub fn run_e2ee_messaging_spa_profile() -> SpaProfileReport {
    let mut checks = Vec::new();
    let cfg = WebApiConfig::for_url("https://chat.velo.test/");
    let rt = Arc::clone(&cfg.runtime);

    let ws_addr = rt.block_on(async {
        let Ok(listener) = AsyncTcpListener::bind("127.0.0.1:0").await else {
            return None;
        };
        let Ok(addr) = listener.local_addr() else {
            return None;
        };
        tokio::spawn(async move {
            let Ok((mut sock, _)) = listener.accept().await else {
                return;
            };
            if accept_plain_handshake(&mut sock).await.is_err() {
                return;
            }
            if let Ok((_, op, payload)) = read_single_frame(&mut sock).await {
                let relay = encode_server_frame(true, op, &payload);
                let _ = sock.write_all(&relay).await;
            }
            let close = encode_server_frame(true, 0x8, &1000_u16.to_be_bytes());
            let _ = sock.write_all(&close).await;
        });
        Some(addr)
    });
    let Some(ws_addr) = ws_addr else {
        return SpaProfileReport {
            profile: "e2ee-messaging-spa",
            passed: false,
            checks,
            error: Some(String::from("failed to bind local WebSocket relay")),
        };
    };

    let mut js = JsRuntime::new();
    let doc = parse_html(
        r#"<div id="composer" contenteditable="true"></div><canvas id="qr" width="29" height="29"></canvas>"#,
    )
    .document;
    js.attach_dom(doc);
    let Ok(handle) = install_web_apis_on_runtime(&mut js, cfg) else {
        return SpaProfileReport {
            profile: "e2ee-messaging-spa",
            passed: false,
            checks,
            error: Some(String::from("failed to install web APIs")),
        };
    };

    let wasm_bytes_literal = build_wasm_checksum_module()
        .iter()
        .map(u8::to_string)
        .collect::<Vec<_>>()
        .join(",");

    let setup = r#"
        var e2eeDone = false; var failure = "";
        var decryptedMsg = "";
        var idbStoredMsg = "";
        var wasmSum = 0;
        var qrPixel = false;
        var qrDataUrl = "";
        var inputFired = false;

        // 1. contenteditable composer input
        const composer = document.getElementById("composer");
        composer.addEventListener("input", () => { inputFired = true; });
        window.getSelection().collapse(composer, 0);
        "#;
    let send = format!(
        r##"
        const composed = composer.textContent;

        // 2. Canvas 2D pairing QR matrix
        const qrCanvas = document.getElementById("qr");
        const qctx = qrCanvas.getContext("2d");
        qctx.fillStyle = "#ffffff";
        qctx.fillRect(0, 0, 29, 29);
        qctx.fillStyle = "#000000";
        // Version 1-L QR encoding "velo-pair", with a four-module quiet zone.
        const modules = "111111101011101111111100000100011001000001101110101101001011101101110101100101011101101110101001001011101100000100111101000001111111101010101111111000000000001100000000111100101111110011101111100011001101111101110001110001011100011011011001111000111011111111101000111100010000000001011001010110111111100101111110000100000100000000101110101110100000101001100101110101011001101110101110101100101001000100000101000010101001111111101110010100100";
        for (let y = 0; y < 21; y++) {{
            for (let x = 0; x < 21; x++) {{
                if (modules[y*21+x] === "1") qctx.fillRect(x+4, y+4, 1, 1);
            }}
        }}
        const qd = qctx.getImageData(0, 0, 29, 29).data;
        qrPixel = true;
        for (let row = 0; row < 29; row++) {{
            for (let col = 0; col < 29; col++) {{
                const inside = row >= 4 && row < 25 && col >= 4 && col < 25;
                const shade = inside && modules[(row-4)*21+col-4] === "1" ? 0 : 255;
                const i = (row*29+col)*4;
                if (qd[i] !== shade || qd[i+1] !== shade || qd[i+2] !== shade || qd[i+3] !== 255) qrPixel = false;
            }}
        }}
        qrDataUrl = qrCanvas.toDataURL("image/png");

        // 3. WebAssembly checksum + WebCrypto ECDH/HKDF/AES-GCM + WebSocket + IndexedDB
        (async function() {{
            const enc = new TextEncoder();
            const dec = new TextDecoder();
            const wasmBytes = new Uint8Array([{wasm_bytes_literal}]);
            const inst = (await WebAssembly.instantiate(wasmBytes)).instance;
            const mem = new Uint8Array(inst.exports.memory.buffer);
            const plainBytes = enc.encode(composed);
            for (let i = 0; i < plainBytes.length; i++) mem[i] = plainBytes[i];
            wasmSum = inst.exports.checksum(plainBytes.length);

            const alice = await crypto.subtle.generateKey({{ name: "ECDH", namedCurve: "P-256" }}, true, ["deriveBits"]);
            const bob = await crypto.subtle.generateKey({{ name: "ECDH", namedCurve: "P-256" }}, true, ["deriveBits"]);
            const sharedA = await crypto.subtle.deriveBits({{ name: "ECDH", public: bob.publicKey }}, alice.privateKey, 256);
            const sharedB = await crypto.subtle.deriveBits({{ name: "ECDH", public: alice.publicKey }}, bob.privateKey, 256);
            const salt = new Uint8Array(16);
            const baseA = await crypto.subtle.importKey("raw", sharedA, "HKDF", false, ["deriveKey"]);
            const baseB = await crypto.subtle.importKey("raw", sharedB, "HKDF", false, ["deriveKey"]);
            const keyA = await crypto.subtle.deriveKey(
                {{ name: "HKDF", hash: "SHA-256", salt: salt, info: enc.encode("velo-chat") }},
                baseA, {{ name: "AES-GCM", length: 256 }}, false, ["encrypt", "decrypt"]
            );
            const keyB = await crypto.subtle.deriveKey(
                {{ name: "HKDF", hash: "SHA-256", salt: salt, info: enc.encode("velo-chat") }},
                baseB, {{ name: "AES-GCM", length: 256 }}, false, ["encrypt", "decrypt"]
            );
            const iv = crypto.getRandomValues(new Uint8Array(12));
            const ct = await crypto.subtle.encrypt({{ name: "AES-GCM", iv: iv }}, keyA, plainBytes);

            const ws = new WebSocket("ws://{ws_addr}/relay");
            ws.binaryType = "arraybuffer";
            ws.onopen = function() {{
                ws.send(ct);
            }};
            ws.onmessage = async function(ev) {{
                const pt = await crypto.subtle.decrypt({{ name: "AES-GCM", iv: iv }}, keyB, ev.data);
                decryptedMsg = dec.decode(pt);

                const req = indexedDB.open("velo_e2ee_db", 1);
                req.onupgradeneeded = function(e) {{
                    e.target.result.createObjectStore("inbox", {{ keyPath: "id" }});
                }};
                req.onsuccess = function(e) {{
                    const db = e.target.result;
                    const tx = db.transaction("inbox", "readwrite");
                    const store = tx.objectStore("inbox");
                    store.put({{ id: 1, body: decryptedMsg, checksum: wasmSum }});
                    const g = store.get(1);
                    g.onsuccess = function() {{
                        idbStoredMsg = g.result.body + "#" + g.result.checksum;
                        e2eeDone = true;
                    }};
                }};
            }};
        }})().catch(e => {{ failure = String(e); e2eeDone = true; }});
        "##
    );

    if let Err(err) = js
        .eval_script(setup)
        .and_then(|_| js.edit_insert_text("hello-e2ee"))
        .and_then(|_| js.eval_script(&send))
    {
        return SpaProfileReport {
            profile: "e2ee-messaging-spa",
            passed: false,
            checks,
            error: Some(err.to_string()),
        };
    }

    let settled = handle
        .pump_until(js.vm_mut(), Duration::from_secs(5), |vm| {
            get_prop_val(vm, vm.global, "e2eeDone").and_then(velo_js::JsVal::as_bool) == Some(true)
        })
        .unwrap_or(false);

    let detail = js
        .eval_script("failure")
        .map(|v| js.format_val(v))
        .unwrap_or_default();
    if !settled || !detail.is_empty() {
        return SpaProfileReport {
            profile: "e2ee-messaging-spa",
            passed: false,
            checks,
            error: Some(if settled {
                format!("E2EE SPA failed: {detail}")
            } else {
                "E2EE SPA timed out".into()
            }),
        };
    }

    let expected_sum: u32 = b"hello-e2ee".iter().map(|&b| u32::from(b)).sum();
    let eval_s = |js: &mut JsRuntime, expr: &str| {
        js.eval_script(expr)
            .map(|v| js.format_val(v))
            .unwrap_or_default()
    };

    if eval_s(&mut js, "inputFired") != "true" {
        return SpaProfileReport {
            profile: "e2ee-messaging-spa",
            passed: false,
            checks,
            error: Some(String::from("contenteditable input event did not fire")),
        };
    }
    checks.push(String::from("contenteditable-composer"));

    if eval_s(&mut js, "qrPixel") != "true"
        || !eval_s(&mut js, "qrDataUrl").starts_with("data:image/png;base64,")
    {
        return SpaProfileReport {
            profile: "e2ee-messaging-spa",
            passed: false,
            checks,
            error: Some(String::from("Canvas 2D QR render/export failed")),
        };
    }
    checks.push(String::from("canvas2d-qr-and-png"));

    if eval_s(&mut js, "decryptedMsg") != "hello-e2ee" {
        return SpaProfileReport {
            profile: "e2ee-messaging-spa",
            passed: false,
            checks,
            error: Some(String::from("WebCrypto+WebSocket E2EE decrypt mismatch")),
        };
    }
    checks.push(String::from("webcrypto-ecdh-hkdf-aesgcm-over-websocket"));

    let expected_idb = format!("hello-e2ee#{expected_sum}");
    if eval_s(&mut js, "idbStoredMsg") != expected_idb {
        return SpaProfileReport {
            profile: "e2ee-messaging-spa",
            passed: false,
            checks,
            error: Some(format!(
                "IndexedDB/Wasm mismatch: expected `{expected_idb}`, got `{}`",
                eval_s(&mut js, "idbStoredMsg")
            )),
        };
    }
    checks.push(String::from("wasm-checksum-and-indexeddb-wal"));

    SpaProfileReport {
        profile: "e2ee-messaging-spa",
        passed: true,
        checks,
        error: None,
    }
}
