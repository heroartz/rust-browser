//! Core media data structures: `TimeRanges`, `TrackInfo`, `MediaSample`, `PsshBox`,
//! `InitSegment`, and `MediaError`.

use thiserror::Error;

/// Errors emitted across `velo-media` demuxers, MSE buffers, WebVTT parser, and EME sessions.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum MediaError {
    #[error("container demux error: {0}")]
    Demux(String),
    #[error("unsupported or invalid MIME/codec string: `{0}`")]
    InvalidMime(String),
    #[error("invalid media state: {0}")]
    InvalidState(String),
    #[error("SourceBuffer quota exceeded: {0}")]
    QuotaExceeded(String),
    #[error("EME / CDM error: {0}")]
    Eme(String),
    #[error("WebVTT parse error: {0}")]
    Subtitle(String),
    #[error("unsupported media feature: {0}")]
    Unsupported(String),
}

/// Half-open or closed media timeline interval `[start, end]` in seconds.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TimeRange {
    pub start: f64,
    pub end: f64,
}

/// Normalized, sorted, non-overlapping list of `TimeRange` intervals (WHATWG `TimeRanges`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TimeRanges {
    ranges: Vec<TimeRange>,
}

const MERGE_EPSILON_SECS: f64 = 1e-4;

impl TimeRanges {
    #[must_use]
    pub const fn new() -> Self {
        Self { ranges: Vec::new() }
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.ranges.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.ranges.is_empty()
    }

    #[must_use]
    pub fn as_slice(&self) -> &[TimeRange] {
        &self.ranges
    }

    #[must_use]
    pub fn start(&self, index: usize) -> Option<f64> {
        self.ranges.get(index).map(|r| r.start)
    }

    #[must_use]
    pub fn end(&self, index: usize) -> Option<f64> {
        self.ranges.get(index).map(|r| r.end)
    }

    #[must_use]
    pub fn max_end(&self) -> Option<f64> {
        self.ranges.last().map(|r| r.end)
    }

    #[must_use]
    pub fn contains(&self, time_secs: f64) -> bool {
        self.ranges.iter().any(|r| {
            time_secs + MERGE_EPSILON_SECS >= r.start && time_secs <= r.end + MERGE_EPSILON_SECS
        })
    }

    /// Returns the buffered duration ahead of `time_secs` inside the range containing `time_secs`.
    #[must_use]
    pub fn buffered_ahead(&self, time_secs: f64) -> f64 {
        for r in &self.ranges {
            if time_secs + MERGE_EPSILON_SECS >= r.start && time_secs <= r.end + MERGE_EPSILON_SECS
            {
                return (r.end - time_secs).max(0.0);
            }
        }
        0.0
    }

    /// Inserts `[start, end]` and merges any overlapping or contiguous intervals.
    pub fn insert(&mut self, start: f64, end: f64) {
        if !start.is_finite() || !end.is_finite() || end <= start {
            return;
        }
        self.ranges.push(TimeRange { start, end });
        self.normalize();
    }

    /// Removes `[start, end)` from all existing intervals, splitting intervals when needed.
    pub fn remove(&mut self, start: f64, end: f64) {
        if !start.is_finite() || !end.is_finite() || end <= start {
            return;
        }
        let mut next = Vec::with_capacity(self.ranges.len());
        for r in &self.ranges {
            if r.end <= start || r.start >= end {
                next.push(*r);
            } else {
                if r.start < start {
                    next.push(TimeRange {
                        start: r.start,
                        end: start,
                    });
                }
                if r.end > end {
                    next.push(TimeRange {
                        start: end,
                        end: r.end,
                    });
                }
            }
        }
        self.ranges = next;
        self.normalize();
    }

    /// Computes the intersection of two `TimeRanges` (used by `MediaSource.buffered`).
    #[must_use]
    pub fn intersect(&self, other: &Self) -> Self {
        let mut out = Self::new();
        for a in &self.ranges {
            for b in &other.ranges {
                let s = a.start.max(b.start);
                let e = a.end.min(b.end);
                if e > s {
                    out.insert(s, e);
                }
            }
        }
        out
    }

    pub fn clear(&mut self) {
        self.ranges.clear();
    }

    fn normalize(&mut self) {
        if self.ranges.len() <= 1 {
            return;
        }
        self.ranges.sort_by(|a, b| {
            a.start
                .total_cmp(&b.start)
                .then_with(|| a.end.total_cmp(&b.end))
        });
        let mut merged: Vec<TimeRange> = Vec::with_capacity(self.ranges.len());
        for r in self.ranges.drain(..) {
            if let Some(last) = merged.last_mut()
                && r.start <= last.end + MERGE_EPSILON_SECS
            {
                if r.end > last.end {
                    last.end = r.end;
                }
                continue;
            }
            merged.push(r);
        }
        self.ranges = merged;
    }
}

/// Media track category.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TrackKind {
    Video,
    Audio,
    Text,
}

/// Recognized elementary stream codec identifier.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum CodecId {
    Avc1,
    Hev1,
    Av01,
    Vp8,
    Vp9,
    Mp4a,
    Opus,
    Vorbis,
    Unknown(String),
}

/// Decoded track metadata extracted from `moov`/`trak` (fMP4) or `Tracks` (WebM).
#[derive(Debug, Clone, PartialEq)]
pub struct TrackInfo {
    pub track_id: u32,
    pub kind: TrackKind,
    pub codec: CodecId,
    pub timescale: u32,
    pub width: u32,
    pub height: u32,
    pub sample_rate: u32,
    pub channels: u16,
    pub codec_private: Vec<u8>,
    pub default_sample_duration: u32,
    pub default_sample_size: u32,
    pub default_sample_flags: u32,
}

/// One demuxed compressed access unit (video frame or audio packet).
#[derive(Debug, Clone, PartialEq)]
pub struct MediaSample {
    pub track_id: u32,
    pub pts: f64,
    pub dts: f64,
    pub duration: f64,
    pub is_keyframe: bool,
    pub data: Vec<u8>,
    pub key_id: Option<[u8; 16]>,
    pub iv: Option<[u8; 16]>,
}

/// Protection System Specific Header (`pssh`) box extracted from ISO-BMFF streams.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PsshBox {
    pub version: u8,
    pub system_id: [u8; 16],
    pub key_ids: Vec<[u8; 16]>,
    pub data: Vec<u8>,
    pub raw_box: Vec<u8>,
}

/// Segment Index (`sidx`) subsegment reference entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SidxReference {
    pub referenced_size: u32,
    pub subsegment_duration: u32,
    pub starts_with_sap: bool,
}

/// Parsed container initialization segment metadata.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct InitSegment {
    pub major_brand: Option<String>,
    pub tracks: Vec<TrackInfo>,
    pub duration_secs: Option<f64>,
    pub pssh_boxes: Vec<PsshBox>,
    pub sidx_entries: Vec<SidxReference>,
}

/// Result of feeding a byte chunk into a container demuxer.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DemuxedChunk {
    pub init: Option<InitSegment>,
    pub samples: Vec<MediaSample>,
    pub pssh_boxes: Vec<PsshBox>,
}
