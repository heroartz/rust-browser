//! Embedded zero-dependency local deterministic HTTP/1.1 fixture & beacon server
//! (`127.0.0.1:<ephemeral_port>`) eliminating CDN/internet variance across browsers.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// Single timestamped beacon event posted by a fixture page to `/beacon`.
#[derive(Debug, Clone)]
pub struct BeaconHit {
    pub received_at: Instant,
    pub params: HashMap<String, String>,
}

/// Thread-safe recorder for `/beacon` and ad-asset request counts.
#[derive(Debug, Default)]
pub struct BeaconStore {
    hits: Mutex<Vec<BeaconHit>>,
    ad_requests_served: Mutex<HashMap<String, (u32, u64)>>,
}

impl BeaconStore {
    pub fn clear(&self) {
        if let Ok(mut guard) = self.hits.lock() {
            guard.clear();
        }
        if let Ok(mut guard) = self.ad_requests_served.lock() {
            guard.clear();
        }
    }

    pub fn push_hit(&self, params: HashMap<String, String>) {
        if let Ok(mut guard) = self.hits.lock() {
            guard.push(BeaconHit {
                received_at: Instant::now(),
                params,
            });
        }
    }

    pub fn record_ad_served(&self, run_key: &str, bytes: u64) {
        if let Ok(mut guard) = self.ad_requests_served.lock() {
            let entry = guard.entry(run_key.to_owned()).or_insert((0, 0));
            entry.0 = entry.0.saturating_add(1);
            entry.1 = entry.1.saturating_add(bytes);
        }
    }

    #[must_use]
    pub fn ad_served_for_run(&self, run_key: &str) -> (u32, u64) {
        self.ad_requests_served
            .lock()
            .ok()
            .and_then(|g| g.get(run_key).copied())
            .unwrap_or((0, 0))
    }

    #[must_use]
    pub fn find_hit(&self, run_key: &str, stage: &str) -> Option<BeaconHit> {
        let guard = self.hits.lock().ok()?;
        guard
            .iter()
            .find(|h| {
                h.params.get("run").map(String::as_str) == Some(run_key)
                    && h.params.get("stage").map(String::as_str) == Some(stage)
            })
            .cloned()
    }

    /// Waits up to `timeout` until a beacon matching `(run_key, stage)` arrives.
    #[must_use]
    pub fn wait_for(&self, run_key: &str, stage: &str, timeout: Duration) -> Option<BeaconHit> {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if let Some(hit) = self.find_hit(run_key, stage) {
                return Some(hit);
            }
            thread::sleep(Duration::from_millis(8));
        }
        self.find_hit(run_key, stage)
    }
}

/// Running local HTTP fixture server shut down cleanly on drop.
pub struct FixtureServer {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    store: Arc<BeaconStore>,
    handle: Option<JoinHandle<()>>,
}

impl FixtureServer {
    /// Starts the local deterministic fixture server on an ephemeral loopback port.
    pub fn start() -> std::io::Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        listener.set_nonblocking(true)?;
        let addr = listener.local_addr()?;
        let stop = Arc::new(AtomicBool::new(false));
        let store = Arc::new(BeaconStore::default());

        let stop_bg = Arc::clone(&stop);
        let store_bg = Arc::clone(&store);
        let handle = thread::Builder::new()
            .name(String::from("velo-bench-http"))
            .spawn(move || {
                while !stop_bg.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            let st = Arc::clone(&store_bg);
                            let _ = thread::spawn(move || handle_connection(stream, &st));
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(2));
                        }
                        Err(_) => break,
                    }
                }
            })?;

        Ok(Self {
            addr,
            stop,
            store,
            handle: Some(handle),
        })
    }

    #[must_use]
    pub fn base_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.addr.port())
    }

    #[must_use]
    pub fn store(&self) -> &Arc<BeaconStore> {
        &self.store
    }

    #[must_use]
    pub fn coldstart_url(&self, run_key: &str) -> String {
        format!("{}/coldstart?run={run_key}", self.base_url())
    }

    #[must_use]
    pub fn spa_heavy_url(&self, idx: usize) -> String {
        format!("{}/fixtures/spa-heavy?tab={idx}", self.base_url())
    }

    #[must_use]
    pub fn ad_heavy_url(&self, run_key: &str) -> String {
        format!("{}/fixtures/ad-heavy?run={run_key}", self.base_url())
    }

    #[must_use]
    pub fn canvas_media_url(&self, idx: usize) -> String {
        format!("{}/fixtures/canvas-media?tab={idx}", self.base_url())
    }

    #[must_use]
    pub fn tab_page_url(&self, idx: usize) -> String {
        format!("{}/fixtures/page/{idx}", self.base_url())
    }
}

impl Drop for FixtureServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn handle_connection(mut stream: TcpStream, store: &BeaconStore) {
    let _ = stream.set_read_timeout(Some(Duration::from_millis(800)));
    let mut buf = [0_u8; 4096];
    let Ok(n) = stream.read(&mut buf) else {
        return;
    };
    if n == 0 {
        return;
    }
    let req = String::from_utf8_lossy(&buf[..n]);
    let first_line = req.lines().next().unwrap_or("");
    let target = first_line.split_whitespace().nth(1).unwrap_or("/");
    let (path, query_str) = target.split_once('?').unwrap_or((target, ""));
    let params = parse_query(query_str);

    let (status, content_type, body): (&str, &str, Vec<u8>) = match path {
        "/beacon" => {
            store.push_hit(params);
            ("204 No Content", "text/plain", Vec::new())
        }
        "/coldstart" => {
            let run = params.get("run").cloned().unwrap_or_default();
            (
                "200 OK",
                "text/html; charset=utf-8",
                coldstart_html(&run).into_bytes(),
            )
        }
        "/fixtures/spa-heavy" => (
            "200 OK",
            "text/html; charset=utf-8",
            spa_heavy_html().into_bytes(),
        ),
        "/fixtures/ad-heavy" => {
            let run = params.get("run").cloned().unwrap_or_default();
            (
                "200 OK",
                "text/html; charset=utf-8",
                ad_heavy_html(&run).into_bytes(),
            )
        }
        "/fixtures/canvas-media" => (
            "200 OK",
            "text/html; charset=utf-8",
            canvas_media_html().into_bytes(),
        ),
        p if p.starts_with("/fixtures/page/") => {
            let id = p.trim_start_matches("/fixtures/page/");
            (
                "200 OK",
                "text/html; charset=utf-8",
                generic_article_html(id).into_bytes(),
            )
        }
        // Simulated 3rd-party ad & tracker payloads (matching EasyList/EasyPrivacy path rules)
        p if p.starts_with("/ads/")
            || p.starts_with("/adserver/")
            || p.starts_with("/pagead/")
            || p.starts_with("/tracker/")
            || p == "/prebid.js" =>
        {
            let run = params.get("run").cloned().unwrap_or_default();
            let is_gif = std::path::Path::new(p)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("gif"));
            let payload_bytes = if is_gif {
                vec![0x47_u8; 256]
            } else if p.contains("iframe") {
                format!(
                    "<!doctype html><html><body><div class='ad-banner'>Ad Slot {p}</div><!-- {} --></body></html>",
                    "X".repeat(6 * 1024)
                )
                .into_bytes()
            } else {
                format!(
                    "/* simulated tracker payload {p} */\nwindow.__veloAdLoaded=(window.__veloAdLoaded||0)+1;\n/* {} */\n",
                    "A".repeat(12 * 1024)
                )
                .into_bytes()
            };
            store.record_ad_served(&run, payload_bytes.len() as u64);
            let ct = if is_gif {
                "image/gif"
            } else if p.contains("iframe") {
                "text/html; charset=utf-8"
            } else {
                "application/javascript"
            };
            ("200 OK", ct, payload_bytes)
        }
        _ => ("404 Not Found", "text/plain", b"Not Found".to_vec()),
    };

    let header = format!(
        "HTTP/1.1 {status}\r\n\
         Content-Type: {content_type}\r\n\
         Content-Length: {}\r\n\
         Cache-Control: no-store, no-cache\r\n\
         Connection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(header.as_bytes());
    if !body.is_empty() {
        let _ = stream.write_all(&body);
    }
    let _ = stream.flush();
}

fn parse_query(q: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for pair in q.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            map.insert(k.to_owned(), v.to_owned());
        }
    }
    map
}

fn coldstart_html(run: &str) -> String {
    format!(
        r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<title>Velo Bench — Cold Start</title>
<style>
  html,body{{margin:0;background:#09090b;color:#fafafa;font:14px/1.5 -apple-system,Segoe UI,sans-serif}}
  main{{max-width:720px;margin:48px auto;padding:24px;border:1px solid #27272a;border-radius:8px;background:#111113}}
</style>
</head>
<body>
<main><h1>Velo Benchmark Cold Start</h1><p id="status">Measuring paint &amp; navigation timing...</p></main>
<script>
  var run = {run:?};
  function send(stage, extra) {{
    var qs = '/beacon?run=' + encodeURIComponent(run) + '&stage=' + stage + (extra || '');
    if (navigator.sendBeacon) {{ navigator.sendBeacon(qs); }} else {{ fetch(qs).catch(function(){{}}); }}
  }}
  send('dom');
  requestAnimationFrame(function() {{
    requestAnimationFrame(function() {{
      send('first_paint');
    }});
  }});
  window.addEventListener('load', function() {{
    var nav = performance.getEntriesByType && performance.getEntriesByType('navigation')[0];
    var navMs = nav ? Math.round(nav.loadEventEnd || nav.domComplete || 0) : 0;
    send('load', '&nav_ms=' + navMs);
  }});
</script>
</body>
</html>"#
    )
}

fn spa_heavy_html() -> String {
    String::from(
        r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<title>Velo Bench — Heavy SPA (5,000+ DOM Nodes)</title>
<style>
  body{margin:0;background:#09090b;color:#ededed;font:12px/1.4 Segoe UI,sans-serif}
  .grid{display:grid;grid-template-columns:repeat(6,minmax(0,1fr));gap:6px;padding:12px}
  .card{border:1px solid #27272a;border-radius:6px;padding:8px;background:#111113;display:flex;flex-direction:column;gap:4px}
  .meta{color:#a1a1aa;font-family:Consolas,monospace;font-size:11px}
</style>
</head>
<body>
<div id="root" class="grid"></div>
<script>
  const root = document.getElementById('root');
  const frag = document.createDocumentFragment();
  const state = new Float64Array(65536);
  for (let i = 0; i < 1250; i++) {
    const card = document.createElement('div');
    card.className = 'card';
    const h = document.createElement('strong');
    h.textContent = 'Module #' + i;
    const m = document.createElement('span');
    m.className = 'meta';
    m.textContent = 'alloc=' + ((i * 37) % 997) + 'KB';
    const b = document.createElement('div');
    b.textContent = 'Deterministic SPA workload node row ' + i;
    const f = document.createElement('small');
    f.textContent = 'status=ready';
    card.append(h, m, b, f);
    frag.appendChild(card);
  }
  root.appendChild(frag);
  let tick = 0;
  setInterval(() => {
    tick++;
    for (let i = 0; i < 4096; i++) { state[(i + tick) & 65535] = Math.sin(i * 0.01 + tick); }
    const el = root.children[tick % root.children.length];
    if (el && el.lastChild) el.lastChild.textContent = 'tick=' + tick;
  }, 250);
</script>
</body>
</html>"#,
    )
}

/// Total ad/tracker subresources requested by `/fixtures/ad-heavy`.
pub const AD_HEAVY_TOTAL_REQUESTS: u32 = 42;

fn ad_heavy_html(run: &str) -> String {
    let mut scripts = String::new();
    for i in 0..14 {
        let _ = writeln!(
            scripts,
            "<script src='/ads/banner.js?slot={i}&run={run}' onerror='window.__blocked++'></script>"
        );
    }
    for i in 0..12 {
        let _ = writeln!(
            scripts,
            "<script src='/ads/track.js?id={i}&run={run}' onerror='window.__blocked++'></script>"
        );
    }
    for i in 0..6 {
        let _ = writeln!(
            scripts,
            "<script src='/pagead/js/adsbygoogle.js?n={i}&run={run}' onerror='window.__blocked++'></script>"
        );
    }
    for i in 0..6 {
        let _ = writeln!(
            scripts,
            "<img src='/ads/pixel.gif?p={i}&run={run}' width='1' height='1' onerror='window.__blocked++'>"
        );
    }
    for i in 0..4 {
        let _ = writeln!(
            scripts,
            "<div class='ad-banner ad-slot' data-ad-slot='slot-{i}'><iframe src='/ads/ad-iframe?f={i}&run={run}' width='300' height='90'></iframe></div>"
        );
    }

    format!(
        r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<title>Velo Bench — Ad-Heavy Determinism Test</title>
<script>window.__blocked = 0; window.__start = performance.now();</script>
</head>
<body style="background:#09090b;color:#ededed;font:14px Segoe UI,sans-serif;padding:24px">
<h1>Ad-Heavy Article Fixture</h1>
<ins class="adsbygoogle" style="display:block;width:728px;height:90px">Banner</ins>
<div id="ad-leaderboard" class="ad-container" style="height:90px">Leaderboard Ad</div>
{scripts}
<script>
  window.addEventListener('load', function() {{
    setTimeout(function() {{
      var loadMs = Math.round(performance.now() - window.__start);
      var slots = document.querySelectorAll('.ad-banner, .ad-container, ins.adsbygoogle');
      var hidden = 0;
      for (var i = 0; i < slots.length; i++) {{
        var cs = getComputedStyle(slots[i]);
        if (cs.display === 'none' || cs.visibility === 'hidden' || slots[i].offsetHeight === 0) hidden++;
      }}
      var qs = '/beacon?run=' + encodeURIComponent({run:?})
        + '&stage=ad_report&blocked=' + window.__blocked
        + '&cosmetic_hidden=' + hidden
        + '&cosmetic_total=' + slots.length
        + '&load_ms=' + loadMs;
      fetch(qs).catch(function(){{}});
    }}, 120);
  }});
</script>
</body>
</html>"#
    )
}

fn canvas_media_html() -> String {
    String::from(
        r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<title>Velo Bench — Canvas & Compositing</title>
<style>
  html,body{margin:0;background:#09090b;overflow:hidden}
  canvas{display:block;width:100vw;height:100vh}
</style>
</head>
<body>
<canvas id="c" width="1280" height="720"></canvas>
<script>
  const c = document.getElementById('c');
  const ctx = c.getContext('2d');
  let frame = 0;
  function draw() {
    frame++;
    ctx.fillStyle = '#09090b';
    ctx.fillRect(0, 0, c.width, c.height);
    for (let i = 0; i < 48; i++) {
      const x = ((i * 97 + frame * 3) % 1200) + 40;
      const y = 360 + Math.sin(frame * 0.04 + i * 0.35) * 220;
      ctx.fillStyle = i % 3 === 0 ? '#3b82f6' : '#27272a';
      ctx.fillRect(x, y, 48, 28);
    }
    requestAnimationFrame(draw);
  }
  requestAnimationFrame(draw);
</script>
</body>
</html>"#,
    )
}

fn generic_article_html(id: &str) -> String {
    let mut paragraphs = String::new();
    for i in 0..80 {
        let _ = write!(
            paragraphs,
            "<p>Fixture tab {id} paragraph {i}: deterministic layout &amp; text shaping block for realistic multi-tab memory measurement.</p>"
        );
    }
    format!(
        r#"<!doctype html>
<html lang="en">
<head><meta charset="utf-8"><title>Velo Bench Tab {id}</title></head>
<body style="background:#09090b;color:#ededed;font:14px/1.6 Segoe UI,sans-serif;max-width:760px;margin:24px auto">
<h1>Benchmark Document #{id}</h1>
{paragraphs}
<script>window.__tabBuffer = new Uint8Array(1024 * 512); window.__tabBuffer.fill(42);</script>
</body></html>"#
    )
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;

    fn http_get(addr: &str, path: &str) -> String {
        let mut s = TcpStream::connect(addr).expect("connect to fixture server");
        let req = format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n");
        s.write_all(req.as_bytes()).expect("write request");
        let mut resp = String::new();
        s.read_to_string(&mut resp).expect("read response");
        resp
    }

    #[test]
    fn serves_all_deterministic_fixtures_and_records_beacons() {
        let server = FixtureServer::start().expect("start fixture server");
        let host = server.addr.to_string();

        let cold = http_get(&host, "/coldstart?run=r1");
        assert!(cold.starts_with("HTTP/1.1 200 OK"));
        assert!(cold.contains("first_paint"));

        let spa = http_get(&host, "/fixtures/spa-heavy");
        assert!(spa.contains("1250"));

        let ads = http_get(&host, "/fixtures/ad-heavy?run=r1");
        assert!(ads.contains("/ads/banner.js"));
        assert!(ads.contains("/pagead/js/adsbygoogle.js"));

        let canvas = http_get(&host, "/fixtures/canvas-media");
        assert!(canvas.contains("requestAnimationFrame"));

        let ad_asset = http_get(&host, "/ads/banner.js?slot=0&run=r1");
        assert!(ad_asset.starts_with("HTTP/1.1 200 OK"));
        assert_eq!(server.store().ad_served_for_run("r1").0, 1);

        let beacon = http_get(&host, "/beacon?run=r1&stage=first_paint&ms=142");
        assert!(beacon.starts_with("HTTP/1.1 204 No Content"));
        let hit = server
            .store()
            .find_hit("r1", "first_paint")
            .expect("beacon recorded");
        assert_eq!(hit.params.get("ms").map(String::as_str), Some("142"));
    }
}
