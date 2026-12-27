//! Document loading helpers: the internal-page shield, cancellation, failure
//! classification, parallel subresource fetches and downloads.

use crate::VeloNativeEngine;
use std::collections::HashSet;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::Duration;
use tokio::sync::watch;
use tokio::task::JoinSet;
use velo_engine::{EngineError, EngineEvent, LoadErrorKind};
use velo_net::{HttpRequest, HttpResponse, NetError, ParsedUrl, RequestMode};
use velo_paint::{DecodedImage, decode_image};

/// Render-blocking CSS and scripts get this long before the page renders without them.
const SUBRESOURCE_DEADLINE: Duration = Duration::from_secs(12);
const MAX_PARALLEL_FETCHES: usize = 16;

/// `true` for addresses the browser UI renders itself (`velo://…`, `about:…`).
///
/// These never reach DNS or TCP: the shell routes them to its own pages, and the engine
/// refuses them as a second line of defence.
#[must_use]
pub fn is_internal_url(url: &str) -> bool {
    let url = url.trim_start();
    let scheme = url.split(':').next().unwrap_or_default();
    url.contains(':')
        && ["velo", "about", "app", "chrome"]
            .iter()
            .any(|s| scheme.eq_ignore_ascii_case(s))
}

/// Cancels loads that started before the most recent navigation.
///
/// The UI thread bumps the generation, then queues a navigation carrying it. A load
/// aborts as soon as the generation it was started with is no longer current.
#[derive(Clone, Debug)]
pub struct NavigationGate(watch::Sender<u64>);

impl Default for NavigationGate {
    fn default() -> Self {
        Self(watch::Sender::new(0))
    }
}

impl NavigationGate {
    /// Invalidates every earlier load and returns the generation for the next one.
    #[must_use]
    pub fn advance(&self) -> u64 {
        self.0.send_modify(|g| *g += 1);
        self.current()
    }

    #[must_use]
    pub fn current(&self) -> u64 {
        *self.0.borrow()
    }

    async fn left(&self, generation: u64) {
        let mut rx = self.0.subscribe();
        let _ = rx.wait_for(|g| *g != generation).await;
    }
}

pub(crate) enum LoadAbort {
    /// A newer navigation replaced this one. Not an error.
    Cancelled,
    Failed {
        kind: LoadErrorKind,
        detail: String,
    },
}

impl LoadAbort {
    pub(crate) fn from_net(error: &NetError) -> Self {
        Self::Failed {
            kind: classify(error),
            detail: error.to_string(),
        }
    }

    pub(crate) fn render(detail: impl Into<String>) -> Self {
        Self::Failed {
            kind: LoadErrorKind::Other,
            detail: detail.into(),
        }
    }

    pub(crate) fn into_engine_error(self, url: &str) -> EngineError {
        match self {
            Self::Cancelled => EngineError::NavigationFailed {
                url: url.to_owned(),
                reason: String::from("cancelled"),
            },
            Self::Failed { detail, .. } => EngineError::NavigationFailed {
                url: url.to_owned(),
                reason: detail,
            },
        }
    }
}

/// Maps a transport error to the reason shown on the error page.
fn classify(error: &NetError) -> LoadErrorKind {
    use std::io::ErrorKind;
    match error {
        NetError::Io(e) => match (e.raw_os_error(), e.kind()) {
            // WSAHOST_NOT_FOUND, WSATRY_AGAIN, WSANO_RECOVERY, WSANO_DATA
            (Some(11001..=11004), _) => LoadErrorKind::HostNotFound,
            // WSAENETDOWN, WSAENETUNREACH, WSAEHOSTUNREACH
            (Some(10050 | 10051 | 10065), _) => LoadErrorKind::Offline,
            (_, ErrorKind::TimedOut) => LoadErrorKind::Timeout,
            // rustls reports handshake and certificate problems as `InvalidData`.
            (_, ErrorKind::InvalidData) => LoadErrorKind::Tls,
            _ => LoadErrorKind::ConnectionFailed,
        },
        NetError::Tls(_) => LoadErrorKind::Tls,
        NetError::Timeout => LoadErrorKind::Timeout,
        NetError::BlockedByAdblock(_) => LoadErrorKind::Blocked,
        NetError::Url(_) => LoadErrorKind::InvalidUrl,
        NetError::TooManyRedirects(_) | NetError::RedirectLoop(_) => LoadErrorKind::RedirectLoop,
        NetError::Http1Protocol(_)
        | NetError::Http2Protocol(_)
        | NetError::Encoding(_)
        | NetError::Cors(_) => LoadErrorKind::Other,
    }
}

/// Images still on their way for the current page. Dropping it aborts them.
#[derive(Default)]
pub(crate) struct ImageLoader {
    pub(crate) requested: HashSet<String>,
    pub(crate) pending: usize,
    tasks: JoinSet<()>,
    results: Option<(mpsc::Sender<ImageResult>, mpsc::Receiver<ImageResult>)>,
}

pub(crate) struct ImageResult {
    pub(crate) key: String,
    pub(crate) image: Option<DecodedImage>,
    pub(crate) blocked: bool,
}

impl ImageLoader {
    pub(crate) fn drain(&mut self) -> Vec<ImageResult> {
        let Some((_, rx)) = &self.results else {
            return Vec::new();
        };
        let done: Vec<ImageResult> = rx.try_iter().collect();
        self.pending = self.pending.saturating_sub(done.len());
        done
    }
}

fn subresource(url: &ParsedUrl, page: &ParsedUrl, kind: &str) -> Option<HttpRequest> {
    let mut request = HttpRequest::get(&url.to_string()).ok()?;
    kind.clone_into(&mut request.resource_type);
    request.initiator_origin = Some(page.origin());
    request.mode = RequestMode::NoCors;
    Some(request)
}

impl VeloNativeEngine {
    /// Runs `future` on the engine runtime unless a newer navigation starts first.
    pub(crate) fn run_cancellable<T>(
        &self,
        future: impl Future<Output = T>,
    ) -> Result<T, LoadAbort> {
        let generation = self.generation.get();
        self.rt.block_on(async {
            tokio::select! {
                biased;
                () = self.gate.left(generation) => Err(LoadAbort::Cancelled),
                value = future => Ok(value),
            }
        })
    }

    /// Number of HTTP requests this engine has started (used to prove isolation).
    #[must_use]
    pub fn requests_started(&self) -> u64 {
        self.requests.load(Ordering::Relaxed)
    }

    pub(crate) fn fetch_document(&self, request: HttpRequest) -> Result<HttpResponse, LoadAbort> {
        self.requests.fetch_add(1, Ordering::Relaxed);
        self.run_cancellable(self.net.fetch(request))?
            .map_err(|e| LoadAbort::from_net(&e))
    }

    /// Fetches render-blocking resources at the same time, keeping their document order.
    pub(crate) fn fetch_blocking_resources(
        &self,
        page: &ParsedUrl,
        urls: &[(ParsedUrl, &'static str)],
    ) -> Result<Vec<Result<HttpResponse, String>>, LoadAbort> {
        let mut results: Vec<Result<HttpResponse, String>> = urls
            .iter()
            .map(|(url, _)| Err(format!("fetching `{url}` timed out")))
            .collect();
        let mut queue = urls.iter().enumerate();
        let mut blocked = 0;
        let work = async {
            let mut running = JoinSet::new();
            loop {
                while running.len() < MAX_PARALLEL_FETCHES
                    && let Some((index, (url, kind))) = queue.next()
                {
                    if let Some(request) = subresource(url, page, kind) {
                        let net = Arc::clone(&self.net);
                        self.requests.fetch_add(1, Ordering::Relaxed);
                        running.spawn(async move { (index, net.fetch(request).await) });
                    }
                }
                let Some(done) = running.join_next().await else {
                    break;
                };
                if let Ok((index, outcome)) = done {
                    blocked += usize::from(matches!(outcome, Err(NetError::BlockedByAdblock(_))));
                    results[index] = outcome.map_err(|e| e.to_string());
                }
            }
        };
        self.run_cancellable(async {
            let _ = tokio::time::timeout(SUBRESOURCE_DEADLINE, work).await;
        })?;
        for _ in 0..blocked {
            self.emit(EngineEvent::AdBlocked);
        }
        Ok(results)
    }

    /// Starts fetching page images that were not requested yet.
    pub(crate) fn request_images(&self, page: &ParsedUrl, sources: Vec<String>) {
        let mut images = self.images.borrow_mut();
        for key in sources {
            if !images.requested.insert(key.clone()) {
                continue;
            }
            let Some(request) = page
                .resolve(&key)
                .ok()
                .and_then(|url| subresource(&url, page, "image"))
            else {
                continue;
            };
            let tx = images.results.get_or_insert_with(mpsc::channel).0.clone();
            let net = Arc::clone(&self.net);
            self.requests.fetch_add(1, Ordering::Relaxed);
            images.pending += 1;
            images.tasks.spawn_on(
                async move {
                    let outcome = net.fetch(request).await;
                    let blocked = matches!(outcome, Err(NetError::BlockedByAdblock(_)));
                    let image = outcome.ok().and_then(|r| decode_image(&r.body).ok());
                    let _ = tx.send(ImageResult {
                        key,
                        image,
                        blocked,
                    });
                },
                self.rt.handle(),
            );
        }
    }

    /// Waits until every requested image has arrived or the deadline passes.
    pub(crate) fn wait_for_images(&self) -> Result<(), LoadAbort> {
        let mut tasks = std::mem::take(&mut self.images.borrow_mut().tasks);
        self.run_cancellable(async {
            let _ = tokio::time::timeout(SUBRESOURCE_DEADLINE, async {
                while tasks.join_next().await.is_some() {}
            })
            .await;
        })
    }

    /// Saves `response` when it is a file rather than a page. Returns whether it was.
    pub(crate) fn save_download(&self, response: &HttpResponse) -> Result<bool, LoadAbort> {
        static NEXT_ID: AtomicU64 = AtomicU64::new(1 << 40);
        if !is_download(response) {
            return Ok(false);
        }
        let Some(dir) = &self.download_dir else {
            return Err(LoadAbort::Failed {
                kind: LoadErrorKind::UnsupportedContent,
                detail: response
                    .header("content-type")
                    .unwrap_or("unknown content type")
                    .to_owned(),
            });
        };
        let path = std::fs::create_dir_all(dir)
            .and_then(|()| write_unique(dir, &download_name(response), &response.body))
            .map_err(|e| LoadAbort::render(format!("could not save the download: {e}")))?;
        let size = response.body.len() as u64;
        self.emit(EngineEvent::Download(velo_engine::DownloadUpdate {
            download_id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            url: response.final_url.to_string(),
            file_path: path,
            received_bytes: size,
            total_bytes: Some(size),
            status: velo_engine::DownloadStatus::Completed,
        }));
        Ok(true)
    }
}

fn media_type(response: &HttpResponse) -> String {
    response
        .header("content-type")
        .and_then(|v| v.split(';').next())
        .unwrap_or("text/html")
        .trim()
        .to_ascii_lowercase()
}

fn is_download(response: &HttpResponse) -> bool {
    let attached = response.header("content-disposition").is_some_and(|v| {
        v.trim_start()
            .to_ascii_lowercase()
            .starts_with("attachment")
    });
    let kind = media_type(response);
    let renders = kind.is_empty()
        || kind.starts_with("text/")
        || kind.starts_with("image/")
        || kind.ends_with("json")
        || kind.ends_with("xml")
        || kind.ends_with("javascript");
    attached || !renders
}

/// Turns the response into HTML: images and plain text get a minimal wrapper document.
pub(crate) fn document_source(response: &HttpResponse, view_source: bool) -> String {
    let text = || String::from_utf8_lossy(&response.body).into_owned();
    let escape = |s: &str| {
        s.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('"', "&quot;")
    };
    let kind = media_type(response);
    if view_source {
        return format!("<body><pre>{}</pre></body>", escape(&text()));
    }
    if kind.starts_with("image/") {
        let url = escape(&response.final_url.to_string());
        return format!("<title>{url}</title><body style=\"margin:0\"><img src=\"{url}\"></body>");
    }
    if kind == "text/plain" || kind.ends_with("json") || kind.ends_with("javascript") {
        return format!("<body><pre>{}</pre></body>", escape(&text()));
    }
    text()
}

/// Server-provided name reduced to a plain file name that Windows accepts.
fn download_name(response: &HttpResponse) -> String {
    let header = response.header("content-disposition").and_then(|v| {
        v.split(';').find_map(|part| {
            let (key, value) = part.split_once('=')?;
            key.trim()
                .eq_ignore_ascii_case("filename")
                .then(|| value.trim().trim_matches('"').to_owned())
        })
    });
    let raw = header.unwrap_or_else(|| {
        let path = response.final_url.path_and_query();
        let path = path.split('?').next().unwrap_or_default();
        path.rsplit('/').next().unwrap_or_default().to_owned()
    });
    velo_core::sanitize_download_filename(&raw)
}

/// Writes without ever replacing an existing file (`name (1).ext`, `name (2).ext`, …).
fn write_unique(dir: &Path, name: &str, body: &[u8]) -> std::io::Result<PathBuf> {
    use std::io::Write;
    let path = Path::new(name);
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    let extension = path
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();
    for attempt in 0..1000 {
        let candidate = if attempt == 0 {
            dir.join(name)
        } else {
            dir.join(format!("{stem} ({attempt}){extension}"))
        };
        match std::fs::File::create_new(&candidate) {
            Ok(mut file) => {
                file.write_all(body)?;
                return Ok(candidate);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::from(std::io::ErrorKind::AlreadyExists))
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn internal_addresses_are_recognised_without_parsing_them_as_web_urls() {
        for url in [
            "velo://newtab",
            "VELO://settings",
            "about:blank",
            " about:config",
            "chrome://version",
        ] {
            assert!(is_internal_url(url), "{url}");
        }
        for url in [
            "https://velo.dev/about",
            "http://about.com",
            "velo",
            "aboutme.com",
        ] {
            assert!(!is_internal_url(url), "{url}");
        }
    }

    #[test]
    fn dns_and_connection_errors_map_to_readable_kinds() {
        let io = |code| NetError::Io(std::io::Error::from_raw_os_error(code));
        assert_eq!(classify(&io(11001)), LoadErrorKind::HostNotFound);
        assert_eq!(classify(&io(10061)), LoadErrorKind::ConnectionFailed);
        assert_eq!(classify(&io(10065)), LoadErrorKind::Offline);
        assert_eq!(classify(&NetError::Timeout), LoadErrorKind::Timeout);
        assert_eq!(
            classify(&NetError::Tls(String::from("bad certificate"))),
            LoadErrorKind::Tls
        );
    }

    #[test]
    fn a_newer_navigation_invalidates_the_running_one() {
        let gate = NavigationGate::default();
        let first = gate.advance();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        rt.block_on(async {
            let waiting = gate.clone();
            let task = tokio::spawn(async move { waiting.left(first).await });
            tokio::task::yield_now().await;
            assert!(!task.is_finished());
            let _ = gate.advance();
            tokio::time::timeout(Duration::from_secs(5), task)
                .await
                .expect("the old load is released")
                .expect("join");
        });
    }
}
