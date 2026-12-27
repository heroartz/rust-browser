//! Full Media Source Extensions (MSE): `MediaSource`, `SourceBuffer`, `MediaObjectUrlRegistry`,
//! `MediaSource.isTypeSupported`, and fixed-RAM-ceiling GOP ring-buffer eviction.

use crate::fmp4::Fmp4Demuxer;
use crate::types::{InitSegment, MediaError, MediaSample, PsshBox, TimeRanges};
use crate::webm::WebmDemuxer;
use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;

/// Default per-`SourceBuffer` memory ceiling (32 MiB) when not explicitly configured.
pub const DEFAULT_SOURCE_BUFFER_BUDGET_BYTES: usize = 32 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppendMode {
    Segments,
    Sequence,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaSourceReadyState {
    Closed,
    Open,
    Ended,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SourceBufferEvent {
    UpdateStart,
    Update,
    UpdateEnd,
    Abort,
    Error(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ContainerKind {
    Fmp4,
    Webm,
}

#[derive(Debug)]
enum DemuxerBackend {
    Fmp4(Fmp4Demuxer),
    Webm(WebmDemuxer),
}

impl DemuxerBackend {
    fn push_bytes(&mut self, data: &[u8]) -> Result<crate::types::DemuxedChunk, MediaError> {
        match self {
            Self::Fmp4(d) => d.push_bytes(data),
            Self::Webm(d) => d.push_bytes(data),
        }
    }

    fn reset_buffer(&mut self) {
        match self {
            Self::Fmp4(d) => d.reset_buffer(),
            Self::Webm(d) => d.reset_buffer(),
        }
    }
}

/// Keyframe-anchored Group of Pictures (GOP) unit evicted atomically by the ring buffer.
#[derive(Debug, Clone)]
pub struct GopSegment {
    pub start_pts: f64,
    pub end_pts: f64,
    pub byte_size: usize,
    pub samples: Vec<MediaSample>,
}

/// MSE `SourceBuffer` with streaming demux, `TimeRanges` merging, `remove`/`abort`,
/// and automatic GOP ring-buffer eviction enforcing `memory_budget_bytes`.
#[derive(Debug)]
pub struct SourceBuffer {
    pub mime_type: String,
    pub mode: AppendMode,
    pub timestamp_offset: f64,
    pub updating: bool,
    pub buffered: TimeRanges,
    pub memory_budget_bytes: usize,
    pub buffered_bytes: usize,
    pub evicted_gops: usize,
    pub evicted_bytes: usize,
    pub init_segment: Option<InitSegment>,
    pub pending_pssh: Vec<PsshBox>,
    gops: Vec<GopSegment>,
    demuxer: DemuxerBackend,
    events: VecDeque<SourceBufferEvent>,
    sequence_cursor: f64,
}

impl SourceBuffer {
    pub fn new(mime_type: &str, memory_budget_bytes: usize) -> Result<Self, MediaError> {
        let container = parse_supported_mime(mime_type)?;
        let demuxer = match container {
            ContainerKind::Fmp4 => DemuxerBackend::Fmp4(Fmp4Demuxer::new()),
            ContainerKind::Webm => DemuxerBackend::Webm(WebmDemuxer::new()),
        };
        Ok(Self {
            mime_type: mime_type.to_owned(),
            mode: AppendMode::Segments,
            timestamp_offset: 0.0,
            updating: false,
            buffered: TimeRanges::new(),
            memory_budget_bytes: memory_budget_bytes.max(1),
            buffered_bytes: 0,
            evicted_gops: 0,
            evicted_bytes: 0,
            init_segment: None,
            pending_pssh: Vec::new(),
            gops: Vec::new(),
            demuxer,
            events: VecDeque::new(),
            sequence_cursor: 0.0,
        })
    }

    pub fn set_mode(&mut self, mode: AppendMode) -> Result<(), MediaError> {
        if self.updating {
            return Err(MediaError::InvalidState(String::from(
                "cannot change SourceBuffer.mode while updating",
            )));
        }
        self.mode = mode;
        Ok(())
    }

    pub fn set_timestamp_offset(&mut self, offset: f64) -> Result<(), MediaError> {
        if self.updating {
            return Err(MediaError::InvalidState(String::from(
                "cannot change timestampOffset while updating",
            )));
        }
        self.timestamp_offset = offset;
        Ok(())
    }

    /// Appends raw container bytes (init or media segments), demuxes samples, merges `TimeRanges`,
    /// and evicts already-played GOPs if `buffered_bytes > memory_budget_bytes`.
    pub fn append_buffer(&mut self, data: &[u8], playback_time: f64) -> Result<usize, MediaError> {
        if self.updating {
            return Err(MediaError::InvalidState(String::from(
                "SourceBuffer is already updating",
            )));
        }
        self.updating = true;
        self.events.push_back(SourceBufferEvent::UpdateStart);

        let chunk = match self.demuxer.push_bytes(data) {
            Ok(c) => c,
            Err(e) => {
                self.updating = false;
                self.events
                    .push_back(SourceBufferEvent::Error(e.to_string()));
                self.events.push_back(SourceBufferEvent::UpdateEnd);
                return Err(e);
            }
        };

        if let Some(init) = chunk.init {
            self.init_segment = Some(init);
        }
        self.pending_pssh.extend(chunk.pssh_boxes);

        let sample_count = chunk.samples.len();
        if !chunk.samples.is_empty() {
            let mut offset = self.timestamp_offset;
            if self.mode == AppendMode::Sequence {
                let first_pts = chunk.samples[0].pts;
                offset = self.sequence_cursor - first_pts;
                self.timestamp_offset = offset;
            }

            let mut adjusted: Vec<MediaSample> = chunk
                .samples
                .into_iter()
                .map(|mut s| {
                    s.pts += offset;
                    s.dts += offset;
                    s
                })
                .collect();

            if let Some(last) = adjusted.last() {
                self.sequence_cursor = last.pts + last.duration.max(0.0);
            }

            self.ingest_samples(&mut adjusted);
            self.evict_to_budget(playback_time);
            self.rebuild_time_ranges();
        }

        self.updating = false;
        self.events.push_back(SourceBufferEvent::Update);
        self.events.push_back(SourceBufferEvent::UpdateEnd);
        Ok(sample_count)
    }

    /// Removes buffered samples in `[start, end)` and updates `buffered` and RAM counters.
    pub fn remove(&mut self, start: f64, end: f64) -> Result<(), MediaError> {
        if !start.is_finite() || !end.is_finite() || start < 0.0 || end <= start {
            return Err(MediaError::InvalidState(String::from(
                "invalid SourceBuffer.remove range",
            )));
        }
        self.updating = true;
        self.events.push_back(SourceBufferEvent::UpdateStart);

        for gop in &mut self.gops {
            gop.samples.retain(|s| {
                let s_end = s.pts + s.duration.max(1e-6);
                s_end <= start || s.pts >= end
            });
            gop.recompute_bounds();
        }
        self.gops.retain(|g| !g.samples.is_empty());
        self.recompute_buffered_bytes();
        self.rebuild_time_ranges();

        self.updating = false;
        self.events.push_back(SourceBufferEvent::Update);
        self.events.push_back(SourceBufferEvent::UpdateEnd);
        Ok(())
    }

    /// Aborts any partial buffered stream state and resets the container demuxer input buffer.
    pub fn abort(&mut self) {
        self.demuxer.reset_buffer();
        self.updating = false;
        self.events.push_back(SourceBufferEvent::Abort);
    }

    /// Enforces `memory_budget_bytes` by evicting played GOPs behind `playback_time` first,
    /// then furthest future GOPs if still above the RAM ceiling.
    pub fn evict_to_budget(&mut self, playback_time: f64) -> usize {
        const SAFETY_MARGIN_BEHIND: f64 = 0.5;
        const SAFETY_MARGIN_AHEAD: f64 = 2.0;
        let mut evicted_now = 0usize;

        while self.buffered_bytes > self.memory_budget_bytes && self.gops.len() > 1 {
            // 1. Prefer oldest already-played GOP strictly behind `playback_time - margin`
            let played_idx = self
                .gops
                .iter()
                .enumerate()
                .filter(|(_, g)| g.end_pts <= playback_time - SAFETY_MARGIN_BEHIND)
                .min_by(|(_, a), (_, b)| a.start_pts.total_cmp(&b.start_pts))
                .map(|(i, _)| i);

            // 2. Otherwise evict the furthest future GOP strictly ahead of `playback_time + margin`
            let victim = played_idx.or_else(|| {
                self.gops
                    .iter()
                    .enumerate()
                    .filter(|(_, g)| g.start_pts >= playback_time + SAFETY_MARGIN_AHEAD)
                    .max_by(|(_, a), (_, b)| a.end_pts.total_cmp(&b.end_pts))
                    .map(|(i, _)| i)
            });

            // 3. Final fallback if single massive window: evict oldest GOP not covering `playback_time`
            let victim = victim.or_else(|| {
                self.gops
                    .iter()
                    .enumerate()
                    .find(|(_, g)| playback_time < g.start_pts || playback_time > g.end_pts)
                    .map(|(i, _)| i)
            });

            let Some(idx) = victim else {
                break;
            };
            let removed = self.gops.remove(idx);
            self.buffered_bytes = self.buffered_bytes.saturating_sub(removed.byte_size);
            self.evicted_gops += 1;
            self.evicted_bytes += removed.byte_size;
            evicted_now += 1;
        }

        if evicted_now > 0 {
            self.rebuild_time_ranges();
        }
        evicted_now
    }

    /// Returns the keyframe-anchored `GopSegment` covering `time_secs` (used for instant seek).
    #[must_use]
    pub fn seek_gop(&self, time_secs: f64) -> Option<&GopSegment> {
        self.gops
            .iter()
            .find(|g| time_secs + 1e-4 >= g.start_pts && time_secs <= g.end_pts + 1e-4)
    }

    /// Returns the first sample whose presentation window covers `time_secs`.
    #[must_use]
    pub fn sample_at(&self, time_secs: f64) -> Option<&MediaSample> {
        let gop = self.seek_gop(time_secs)?;
        gop.samples
            .iter()
            .find(|s| time_secs + 1e-4 >= s.pts && time_secs <= s.pts + s.duration.max(1e-4) + 1e-4)
            .or_else(|| gop.samples.first())
    }

    #[must_use]
    pub fn gop_count(&self) -> usize {
        self.gops.len()
    }

    pub fn drain_events(&mut self) -> Vec<SourceBufferEvent> {
        self.events.drain(..).collect()
    }

    pub fn drain_pssh(&mut self) -> Vec<PsshBox> {
        std::mem::take(&mut self.pending_pssh)
    }

    fn ingest_samples(&mut self, samples: &mut Vec<MediaSample>) {
        // Group incoming samples into keyframe-anchored GOP segments
        let mut current: Option<GopSegment> = None;
        let mut incoming_gops = Vec::new();
        for s in samples.drain(..) {
            if s.is_keyframe
                && let Some(mut finished) = current.take()
            {
                finished.recompute_bounds();
                incoming_gops.push(finished);
            }
            let entry = current.get_or_insert_with(|| GopSegment {
                start_pts: s.pts,
                end_pts: s.pts + s.duration,
                byte_size: 0,
                samples: Vec::new(),
            });
            entry.samples.push(s);
        }
        if let Some(mut last) = current {
            last.recompute_bounds();
            incoming_gops.push(last);
        }

        // Replace any existing GOPs that overlap newly appended GOP ranges (MSE coded frame replacement)
        for new_gop in incoming_gops {
            self.gops.retain(|old| {
                old.end_pts <= new_gop.start_pts + 1e-4 || old.start_pts >= new_gop.end_pts - 1e-4
            });
            self.gops.push(new_gop);
        }
        self.gops
            .sort_by(|a, b| a.start_pts.total_cmp(&b.start_pts));
        self.recompute_buffered_bytes();
    }

    fn recompute_buffered_bytes(&mut self) {
        self.buffered_bytes = self.gops.iter().map(|g| g.byte_size).sum();
    }

    fn rebuild_time_ranges(&mut self) {
        self.buffered.clear();
        for g in &self.gops {
            self.buffered.insert(g.start_pts, g.end_pts);
        }
    }
}

impl GopSegment {
    fn recompute_bounds(&mut self) {
        if self.samples.is_empty() {
            self.start_pts = 0.0;
            self.end_pts = 0.0;
            self.byte_size = 0;
            return;
        }
        let mut min_pts = f64::INFINITY;
        let mut max_end = f64::NEG_INFINITY;
        let mut bytes = 0usize;
        for s in &self.samples {
            if s.pts < min_pts {
                min_pts = s.pts;
            }
            let end = s.pts + s.duration.max(0.0);
            if end > max_end {
                max_end = end;
            }
            bytes += s.data.len();
        }
        self.start_pts = min_pts;
        self.end_pts = max_end;
        self.byte_size = bytes;
    }
}

/// W3C Media Source Extensions `MediaSource` container holding one or more `SourceBuffer`s.
#[derive(Debug)]
pub struct MediaSource {
    pub ready_state: MediaSourceReadyState,
    pub duration: f64,
    pub source_buffers: Vec<SourceBuffer>,
    pub default_budget_bytes: usize,
}

impl Default for MediaSource {
    fn default() -> Self {
        Self::new()
    }
}

impl MediaSource {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            ready_state: MediaSourceReadyState::Closed,
            duration: f64::NAN,
            source_buffers: Vec::new(),
            default_budget_bytes: DEFAULT_SOURCE_BUFFER_BUDGET_BYTES,
        }
    }

    #[must_use]
    pub const fn with_memory_budget(mut self, budget_bytes: usize) -> Self {
        self.default_budget_bytes = budget_bytes;
        self
    }

    /// `MediaSource.isTypeSupported(mime)` checking supported fMP4/WebM container + codecs.
    #[must_use]
    pub fn is_type_supported(mime: &str) -> bool {
        parse_supported_mime(mime).is_ok()
    }

    pub fn open(&mut self) {
        self.ready_state = MediaSourceReadyState::Open;
    }

    pub fn add_source_buffer(&mut self, mime: &str) -> Result<usize, MediaError> {
        if self.ready_state != MediaSourceReadyState::Open {
            return Err(MediaError::InvalidState(String::from(
                "MediaSource must be open before addSourceBuffer",
            )));
        }
        let sb = SourceBuffer::new(mime, self.default_budget_bytes)?;
        let idx = self.source_buffers.len();
        self.source_buffers.push(sb);
        Ok(idx)
    }

    pub fn remove_source_buffer(&mut self, index: usize) -> Result<(), MediaError> {
        if index >= self.source_buffers.len() {
            return Err(MediaError::InvalidState(String::from(
                "invalid SourceBuffer index",
            )));
        }
        let _ = self.source_buffers.remove(index);
        Ok(())
    }

    pub fn end_of_stream(&mut self) -> Result<(), MediaError> {
        if self.ready_state != MediaSourceReadyState::Open {
            return Err(MediaError::InvalidState(String::from(
                "MediaSource is not open",
            )));
        }
        self.ready_state = MediaSourceReadyState::Ended;
        if let Some(max_end) = self
            .source_buffers
            .iter()
            .filter_map(|sb| sb.buffered.max_end())
            .reduce(f64::max)
            && (!self.duration.is_finite() || max_end > self.duration)
        {
            self.duration = max_end;
        }
        Ok(())
    }

    /// Computes intersection of all active `SourceBuffer.buffered` ranges (per W3C MSE spec).
    #[must_use]
    pub fn buffered(&self) -> TimeRanges {
        let mut iter = self.source_buffers.iter();
        let Some(first) = iter.next() else {
            return TimeRanges::new();
        };
        let mut acc = first.buffered.clone();
        for sb in iter {
            acc = acc.intersect(&sb.buffered);
        }
        acc
    }

    /// Returns total buffered sample bytes across all attached `SourceBuffer`s.
    #[must_use]
    pub fn total_buffered_bytes(&self) -> usize {
        self.source_buffers.iter().map(|s| s.buffered_bytes).sum()
    }

    /// Runs ring-buffer eviction across all `SourceBuffer`s for `playback_time`.
    pub fn evict_all(&mut self, playback_time: f64) -> usize {
        self.source_buffers
            .iter_mut()
            .map(|sb| sb.evict_to_budget(playback_time))
            .sum()
    }
}

/// Registry bridging `URL.createObjectURL(mediaSource)` / `URL.revokeObjectURL(url)` to `HTMLMediaElement.src`.
#[derive(Debug, Default)]
pub struct MediaObjectUrlRegistry {
    next_id: u64,
    entries: HashMap<String, Rc<RefCell<MediaSource>>>,
}

impl MediaObjectUrlRegistry {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn create_object_url(&mut self, source: Rc<RefCell<MediaSource>>) -> String {
        self.next_id += 1;
        let url = format!("blob:velo-media/{}", self.next_id);
        self.entries.insert(url.clone(), source);
        url
    }

    #[must_use]
    pub fn resolve(&self, url: &str) -> Option<Rc<RefCell<MediaSource>>> {
        self.entries.get(url).cloned()
    }

    pub fn revoke_object_url(&mut self, url: &str) -> bool {
        self.entries.remove(url).is_some()
    }
}

fn parse_supported_mime(mime: &str) -> Result<ContainerKind, MediaError> {
    let trimmed = mime.trim();
    let mut parts = trimmed.split(';');
    let essence = parts.next().map_or("", str::trim).to_ascii_lowercase();
    let container = match essence.as_str() {
        "video/mp4" | "audio/mp4" => ContainerKind::Fmp4,
        "video/webm" | "audio/webm" => ContainerKind::Webm,
        _ => return Err(MediaError::InvalidMime(mime.to_owned())),
    };

    for param in parts {
        let p = param.trim();
        if let Some((k, v)) = p.split_once('=')
            && k.trim().eq_ignore_ascii_case("codecs")
        {
            let cleaned = v.trim().trim_matches('"').trim_matches('\'');
            if cleaned.is_empty() {
                return Err(MediaError::InvalidMime(mime.to_owned()));
            }
            for codec in cleaned.split(',').map(str::trim) {
                if !is_codec_supported(container, codec) {
                    return Err(MediaError::InvalidMime(mime.to_owned()));
                }
            }
        }
    }
    Ok(container)
}

fn is_codec_supported(container: ContainerKind, codec: &str) -> bool {
    let low = codec.to_ascii_lowercase();
    match container {
        ContainerKind::Fmp4 => {
            low.starts_with("avc1")
                || low.starts_with("avc3")
                || low.starts_with("hev1")
                || low.starts_with("hvc1")
                || low.starts_with("av01")
                || low.starts_with("vp09")
                || low.starts_with("mp4a")
                || low == "opus"
        }
        ContainerKind::Webm => {
            low == "vp8"
                || low == "vp9"
                || low.starts_with("vp09")
                || low.starts_with("av01")
                || low == "opus"
                || low == "vorbis"
        }
    }
}
