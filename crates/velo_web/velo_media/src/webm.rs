//! Pure-Rust WebM / Matroska (EBML) streaming demuxer supporting:
//! `EBML`, `Segment`, `Info`, `Tracks`, `Cluster`, `SimpleBlock`, and `BlockGroup`.

use crate::types::{
    CodecId, DemuxedChunk, InitSegment, MediaError, MediaSample, TrackInfo, TrackKind,
};
use std::collections::HashMap;

/// Compact set of EBML / Matroska / WebM element IDs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EbmlId {
    Ebml,
    DocType,
    Segment,
    Info,
    TimestampScale,
    Duration,
    Tracks,
    TrackEntry,
    TrackNumber,
    TrackType,
    CodecId,
    CodecPrivate,
    DefaultDuration,
    Video,
    PixelWidth,
    PixelHeight,
    Audio,
    SamplingFrequency,
    Channels,
    Cluster,
    ClusterTimestamp,
    SimpleBlock,
    BlockGroup,
    Block,
    BlockDuration,
    Other(u32),
}

impl EbmlId {
    #[must_use]
    pub const fn from_raw(id: u32) -> Self {
        match id {
            0x1A45_DFA3 => Self::Ebml,
            0x4282 => Self::DocType,
            0x1853_8067 => Self::Segment,
            0x1549_A966 => Self::Info,
            0x002A_D7B1 => Self::TimestampScale,
            0x4489 => Self::Duration,
            0x1654_AE6B => Self::Tracks,
            0xAE => Self::TrackEntry,
            0xD7 => Self::TrackNumber,
            0x83 => Self::TrackType,
            0x86 => Self::CodecId,
            0x63A2 => Self::CodecPrivate,
            0x0023_E383 => Self::DefaultDuration,
            0xE0 => Self::Video,
            0xB0 => Self::PixelWidth,
            0xBA => Self::PixelHeight,
            0xE1 => Self::Audio,
            0xB5 => Self::SamplingFrequency,
            0x9F => Self::Channels,
            0x1F43_B675 => Self::Cluster,
            0xE7 => Self::ClusterTimestamp,
            0xA3 => Self::SimpleBlock,
            0xA0 => Self::BlockGroup,
            0xA1 => Self::Block,
            0x9B => Self::BlockDuration,
            other => Self::Other(other),
        }
    }
}

/// Incremental WebM / Matroska demuxer retaining `Info` + `Tracks` across appended `Cluster`s.
#[derive(Debug)]
pub struct WebmDemuxer {
    buf: Vec<u8>,
    doc_type: Option<String>,
    timestamp_scale_ns: u64,
    duration_secs: Option<f64>,
    tracks: HashMap<u32, TrackInfo>,
    default_durations_ns: HashMap<u32, u64>,
    init_emitted: bool,
}

impl Default for WebmDemuxer {
    fn default() -> Self {
        Self::new()
    }
}

impl WebmDemuxer {
    #[must_use]
    pub fn new() -> Self {
        Self {
            buf: Vec::new(),
            doc_type: None,
            timestamp_scale_ns: 1_000_000, // Matroska default: 1 ms per tick
            duration_secs: None,
            tracks: HashMap::new(),
            default_durations_ns: HashMap::new(),
            init_emitted: false,
        }
    }

    pub fn reset_buffer(&mut self) {
        self.buf.clear();
    }

    /// Feeds incoming WebM bytes and extracts `InitSegment` + `MediaSample`s from completed elements.
    pub fn push_bytes(&mut self, data: &[u8]) -> Result<DemuxedChunk, MediaError> {
        let mut buf = std::mem::take(&mut self.buf);
        buf.extend_from_slice(data);
        let mut out = DemuxedChunk::default();
        let mut cursor = 0usize;

        while cursor < buf.len() {
            let Some((raw_id, id_len)) = read_vint_id(&buf[cursor..])? else {
                break;
            };
            let Some((size_opt, sz_len)) = read_vint_size(&buf[cursor + id_len..])? else {
                break;
            };
            let hdr_len = id_len + sz_len;
            let elem_id = EbmlId::from_raw(raw_id);

            // `Segment` is a streaming top-level wrapper: descend directly into its children!
            if elem_id == EbmlId::Segment {
                cursor += hdr_len;
                continue;
            }

            let Some(payload_len) = size_opt else {
                self.buf = buf;
                return Err(MediaError::Demux(format!(
                    "unknown-size EBML element {elem_id:?} not supported outside Segment"
                )));
            };
            if cursor + hdr_len + payload_len > buf.len() {
                break; // Wait for rest of element
            }
            let payload = &buf[cursor + hdr_len..cursor + hdr_len + payload_len];

            match elem_id {
                EbmlId::Ebml => {
                    self.parse_ebml_header(payload)?;
                }
                EbmlId::Info => {
                    self.parse_info(payload)?;
                }
                EbmlId::Tracks => {
                    self.parse_tracks(payload)?;
                    if !self.init_emitted {
                        self.init_emitted = true;
                        out.init = Some(InitSegment {
                            major_brand: self.doc_type.clone(),
                            tracks: self.tracks.values().cloned().collect(),
                            duration_secs: self.duration_secs,
                            pssh_boxes: Vec::new(),
                            sidx_entries: Vec::new(),
                        });
                    }
                }
                EbmlId::Cluster => {
                    let samples = self.parse_cluster(payload)?;
                    out.samples.extend(samples);
                }
                _ => {}
            }

            cursor += hdr_len + payload_len;
        }

        if cursor > 0 {
            buf.drain(..cursor);
        }
        self.buf = buf;
        Ok(out)
    }

    fn parse_ebml_header(&mut self, payload: &[u8]) -> Result<(), MediaError> {
        for (id, body) in iter_ebml_children(payload)? {
            if id == EbmlId::DocType {
                self.doc_type = Some(String::from_utf8_lossy(body).into_owned());
            }
        }
        Ok(())
    }

    fn parse_info(&mut self, payload: &[u8]) -> Result<(), MediaError> {
        let mut raw_dur = None;
        for (id, body) in iter_ebml_children(payload)? {
            match id {
                EbmlId::TimestampScale => {
                    let v = read_ebml_uint(body);
                    if v > 0 {
                        self.timestamp_scale_ns = v;
                    }
                }
                EbmlId::Duration => {
                    raw_dur = Some(read_ebml_float(body)?);
                }
                _ => {}
            }
        }
        if let Some(d) = raw_dur {
            self.duration_secs = Some(d * (self.timestamp_scale_ns as f64) / 1_000_000_000.0);
        }
        Ok(())
    }

    fn parse_tracks(&mut self, payload: &[u8]) -> Result<(), MediaError> {
        for (id, body) in iter_ebml_children(payload)? {
            if id != EbmlId::TrackEntry {
                continue;
            }
            let mut track_num = 1_u32;
            let mut kind = TrackKind::Video;
            let mut codec = CodecId::Unknown(String::new());
            let mut codec_private = Vec::new();
            let mut width = 0_u32;
            let mut height = 0_u32;
            let mut sample_rate = 0_u32;
            let mut channels = 0_u16;
            let mut def_dur_ns = 0_u64;

            for (ck, cbody) in iter_ebml_children(body)? {
                match ck {
                    EbmlId::TrackNumber => track_num = read_ebml_uint(cbody) as u32,
                    EbmlId::TrackType => {
                        kind = match read_ebml_uint(cbody) {
                            1 => TrackKind::Video,
                            2 => TrackKind::Audio,
                            _ => TrackKind::Text,
                        };
                    }
                    EbmlId::CodecId => {
                        let s = String::from_utf8_lossy(cbody);
                        codec = match s.as_ref() {
                            "V_VP8" => CodecId::Vp8,
                            "V_VP9" => CodecId::Vp9,
                            "V_AV1" => CodecId::Av01,
                            "V_MPEG4/ISO/AVC" => CodecId::Avc1,
                            "A_OPUS" => CodecId::Opus,
                            "A_VORBIS" => CodecId::Vorbis,
                            "A_AAC" => CodecId::Mp4a,
                            other => CodecId::Unknown(other.to_owned()),
                        };
                    }
                    EbmlId::CodecPrivate => codec_private = cbody.to_vec(),
                    EbmlId::DefaultDuration => def_dur_ns = read_ebml_uint(cbody),
                    EbmlId::Video => {
                        for (vk, vbody) in iter_ebml_children(cbody)? {
                            match vk {
                                EbmlId::PixelWidth => width = read_ebml_uint(vbody) as u32,
                                EbmlId::PixelHeight => height = read_ebml_uint(vbody) as u32,
                                _ => {}
                            }
                        }
                    }
                    EbmlId::Audio => {
                        for (ak, abody) in iter_ebml_children(cbody)? {
                            match ak {
                                EbmlId::SamplingFrequency => {
                                    sample_rate = read_ebml_float(abody)? as u32;
                                }
                                EbmlId::Channels => channels = read_ebml_uint(abody) as u16,
                                _ => {}
                            }
                        }
                    }
                    _ => {}
                }
            }

            if def_dur_ns > 0 {
                self.default_durations_ns.insert(track_num, def_dur_ns);
            }
            let timescale = (1_000_000_000_u64 / self.timestamp_scale_ns.max(1)).max(1) as u32;
            self.tracks.insert(
                track_num,
                TrackInfo {
                    track_id: track_num,
                    kind,
                    codec,
                    timescale,
                    width,
                    height,
                    sample_rate,
                    channels,
                    codec_private,
                    default_sample_duration: (def_dur_ns / self.timestamp_scale_ns.max(1)) as u32,
                    default_sample_size: 0,
                    default_sample_flags: 0,
                },
            );
        }
        Ok(())
    }

    fn parse_cluster(&self, payload: &[u8]) -> Result<Vec<MediaSample>, MediaError> {
        let mut cluster_ts = 0_u64;
        let mut samples = Vec::new();
        let tick_secs = (self.timestamp_scale_ns as f64) / 1_000_000_000.0;

        for (id, body) in iter_ebml_children(payload)? {
            match id {
                EbmlId::ClusterTimestamp => {
                    cluster_ts = read_ebml_uint(body);
                }
                EbmlId::SimpleBlock => {
                    let s = self.decode_block(body, cluster_ts, tick_secs, None, true)?;
                    samples.push(s);
                }
                EbmlId::BlockGroup => {
                    let mut block_body: Option<&[u8]> = None;
                    let mut block_dur: Option<u64> = None;
                    for (bk, bbody) in iter_ebml_children(body)? {
                        match bk {
                            EbmlId::Block => block_body = Some(bbody),
                            EbmlId::BlockDuration => block_dur = Some(read_ebml_uint(bbody)),
                            _ => {}
                        }
                    }
                    if let Some(bb) = block_body {
                        let s = self.decode_block(bb, cluster_ts, tick_secs, block_dur, false)?;
                        samples.push(s);
                    }
                }
                _ => {}
            }
        }
        Ok(samples)
    }

    fn decode_block(
        &self,
        body: &[u8],
        cluster_ts: u64,
        tick_secs: f64,
        explicit_dur_ticks: Option<u64>,
        is_simple_block: bool,
    ) -> Result<MediaSample, MediaError> {
        let Some((Some(track_num_u), tn_len)) = read_vint_size(body)? else {
            return Err(MediaError::Demux(String::from("invalid block track vint")));
        };
        if tn_len + 3 > body.len() {
            return Err(MediaError::Demux(String::from(
                "truncated WebM block header",
            )));
        }
        let rel_ts = i16::from_be_bytes([body[tn_len], body[tn_len + 1]]);
        let flags = body[tn_len + 2];
        let payload = body[tn_len + 3..].to_vec();

        let track_id = track_num_u as u32;
        let abs_ticks = (cluster_ts as i64) + i64::from(rel_ts);
        let pts = (abs_ticks.max(0) as f64) * tick_secs;
        let duration = if let Some(dt) = explicit_dur_ticks {
            (dt as f64) * tick_secs
        } else if let Some(&ns) = self.default_durations_ns.get(&track_id) {
            (ns as f64) / 1_000_000_000.0
        } else {
            0.033_333
        };
        // SimpleBlock bit 7 (0x80) signals keyframe; BlockGroup without reference defaults to keyframe
        let is_keyframe = if is_simple_block {
            (flags & 0x80) != 0
        } else {
            true
        };

        Ok(MediaSample {
            track_id,
            pts,
            dts: pts,
            duration,
            is_keyframe,
            data: payload,
            key_id: None,
            iv: None,
        })
    }
}

fn iter_ebml_children(data: &[u8]) -> Result<Vec<(EbmlId, &[u8])>, MediaError> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos < data.len() {
        let Some((raw_id, id_len)) = read_vint_id(&data[pos..])? else {
            break;
        };
        let Some((size_opt, sz_len)) = read_vint_size(&data[pos + id_len..])? else {
            break;
        };
        let hdr = id_len + sz_len;
        let payload_len = size_opt.unwrap_or(data.len().saturating_sub(pos + hdr));
        if pos + hdr + payload_len > data.len() {
            return Err(MediaError::Demux(String::from(
                "truncated EBML child element",
            )));
        }
        out.push((
            EbmlId::from_raw(raw_id),
            &data[pos + hdr..pos + hdr + payload_len],
        ));
        pos += hdr + payload_len;
    }
    Ok(out)
}

/// Reads a 1..4 byte EBML Element ID (preserving the leading VINT marker bit).
pub fn read_vint_id(buf: &[u8]) -> Result<Option<(u32, usize)>, MediaError> {
    if buf.is_empty() {
        return Ok(None);
    }
    let first = buf[0];
    if first == 0 {
        return Err(MediaError::Demux(String::from(
            "invalid EBML VINT ID (0x00)",
        )));
    }
    let len = first.leading_zeros() as usize + 1;
    if len > 4 {
        return Err(MediaError::Demux(format!("EBML ID too wide ({len} bytes)")));
    }
    if buf.len() < len {
        return Ok(None);
    }
    let mut val = 0_u32;
    for &b in &buf[..len] {
        val = (val << 8) | u32::from(b);
    }
    Ok(Some((val, len)))
}

/// Reads a 1..8 byte EBML data size VINT (stripping the leading marker bit; returns `None` for unknown-size all-1s).
pub fn read_vint_size(buf: &[u8]) -> Result<Option<(Option<usize>, usize)>, MediaError> {
    if buf.is_empty() {
        return Ok(None);
    }
    let first = buf[0];
    if first == 0 {
        return Err(MediaError::Demux(String::from(
            "invalid EBML VINT size (0x00)",
        )));
    }
    let len = first.leading_zeros() as usize + 1;
    if len > 8 {
        return Err(MediaError::Demux(String::from("EBML VINT size too wide")));
    }
    if buf.len() < len {
        return Ok(None);
    }
    let mask = (1_u8 << (8 - len)).wrapping_sub(1);
    let mut val = u64::from(first & mask);
    let mut all_ones = (first & mask) == mask;
    for &b in &buf[1..len] {
        val = (val << 8) | u64::from(b);
        if b != 0xFF {
            all_ones = false;
        }
    }
    if all_ones {
        Ok(Some((None, len)))
    } else {
        Ok(Some((Some(val as usize), len)))
    }
}

fn read_ebml_uint(bytes: &[u8]) -> u64 {
    let mut v = 0_u64;
    for &b in bytes.iter().take(8) {
        v = (v << 8) | u64::from(b);
    }
    v
}

fn read_ebml_float(bytes: &[u8]) -> Result<f64, MediaError> {
    match bytes.len() {
        0 => Ok(0.0),
        4 => Ok(f64::from(f32::from_be_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3],
        ]))),
        8 => Ok(f64::from_be_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ])),
        n => Err(MediaError::Demux(format!("invalid EBML float width {n}"))),
    }
}
