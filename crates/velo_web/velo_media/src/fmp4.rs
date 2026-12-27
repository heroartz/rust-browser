//! Pure-Rust ISO-BMFF / fragmented MP4 (fMP4) streaming demuxer supporting:
//! `ftyp`, `moov` (`mvhd`, `trak`, `tkhd`, `mdia`, `mdhd`, `hdlr`, `minf`, `stbl`, `stsd`, `mvex`, `trex`),
//! `sidx`, `moof` (`mfhd`, `traf`, `tfhd`, `tfdt`, `trun`), `mdat`, and `pssh`.

use crate::types::{
    CodecId, DemuxedChunk, InitSegment, MediaError, MediaSample, PsshBox, SidxReference, TrackInfo,
    TrackKind,
};
use std::collections::HashMap;

/// Compact set of ISO-BMFF 4CC box types processed by the fMP4 demuxer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoxKind {
    Ftyp,
    Moov,
    Mvhd,
    Trak,
    Tkhd,
    Mdia,
    Mdhd,
    Hdlr,
    Minf,
    Stbl,
    Stsd,
    Mvex,
    Trex,
    Sidx,
    Moof,
    Mfhd,
    Traf,
    Tfhd,
    Tfdt,
    Trun,
    Mdat,
    Pssh,
    Other([u8; 4]),
}

impl BoxKind {
    #[must_use]
    pub const fn from_fourcc(fourcc: [u8; 4]) -> Self {
        match &fourcc {
            b"ftyp" => Self::Ftyp,
            b"moov" => Self::Moov,
            b"mvhd" => Self::Mvhd,
            b"trak" => Self::Trak,
            b"tkhd" => Self::Tkhd,
            b"mdia" => Self::Mdia,
            b"mdhd" => Self::Mdhd,
            b"hdlr" => Self::Hdlr,
            b"minf" => Self::Minf,
            b"stbl" => Self::Stbl,
            b"stsd" => Self::Stsd,
            b"mvex" => Self::Mvex,
            b"trex" => Self::Trex,
            b"sidx" => Self::Sidx,
            b"moof" => Self::Moof,
            b"mfhd" => Self::Mfhd,
            b"traf" => Self::Traf,
            b"tfhd" => Self::Tfhd,
            b"tfdt" => Self::Tfdt,
            b"trun" => Self::Trun,
            b"mdat" => Self::Mdat,
            b"pssh" => Self::Pssh,
            _ => Self::Other(fourcc),
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct BoxHeader {
    kind: BoxKind,
    header_len: usize,
    total_len: usize,
}

#[derive(Debug, Clone)]
struct PendingRun {
    track_id: u32,
    base_decode_time: u64,
    data_offset: Option<i32>,
    samples: Vec<RunSampleEntry>,
}

#[derive(Debug, Clone, Copy)]
struct RunSampleEntry {
    duration: u32,
    size: u32,
    flags: u32,
    cts_offset: i32,
}

#[derive(Debug, Clone)]
struct PendingMoof {
    moof_size: usize,
    runs: Vec<PendingRun>,
}

/// Incremental ISO-BMFF / fMP4 demuxer retaining `moov` track metadata across appended fragments.
#[derive(Debug, Default)]
pub struct Fmp4Demuxer {
    buf: Vec<u8>,
    tracks: HashMap<u32, TrackInfo>,
    major_brand: Option<String>,
    pending_moof: Option<PendingMoof>,
    sidx_entries: Vec<SidxReference>,
}

impl Fmp4Demuxer {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn reset_buffer(&mut self) {
        self.buf.clear();
        self.pending_moof = None;
    }

    /// Feeds incoming bytes and extracts any complete initialization metadata, `pssh` boxes,
    /// and media samples from completed `moof` + `mdat` pairs.
    pub fn push_bytes(&mut self, data: &[u8]) -> Result<DemuxedChunk, MediaError> {
        self.buf.extend_from_slice(data);
        let mut out = DemuxedChunk::default();
        let mut cursor = 0usize;

        while cursor < self.buf.len() {
            let Some(hdr) = peek_box_header(&self.buf[cursor..])? else {
                break; // Wait for more bytes
            };
            if cursor + hdr.total_len > self.buf.len() {
                break; // Incomplete box
            }
            let box_slice = &self.buf[cursor..cursor + hdr.total_len];
            let payload = &box_slice[hdr.header_len..];

            match hdr.kind {
                BoxKind::Ftyp => {
                    if payload.len() >= 4 {
                        self.major_brand =
                            Some(String::from_utf8_lossy(&payload[..4]).into_owned());
                    }
                }
                BoxKind::Moov => {
                    let mut init = parse_moov(payload)?;
                    init.major_brand.clone_from(&self.major_brand);
                    init.sidx_entries.extend_from_slice(&self.sidx_entries);
                    for t in &init.tracks {
                        self.tracks.insert(t.track_id, t.clone());
                    }
                    out.pssh_boxes.extend(init.pssh_boxes.iter().cloned());
                    out.init = Some(init);
                }
                BoxKind::Sidx => {
                    let entries = parse_sidx(payload)?;
                    self.sidx_entries.extend_from_slice(&entries);
                    if let Some(init) = &mut out.init {
                        init.sidx_entries.extend_from_slice(&entries);
                    }
                }
                BoxKind::Pssh => {
                    let pssh = parse_pssh(payload, box_slice)?;
                    out.pssh_boxes.push(pssh);
                }
                BoxKind::Moof => {
                    let (runs, moof_pssh) = parse_moof(payload, &self.tracks)?;
                    out.pssh_boxes.extend(moof_pssh);
                    self.pending_moof = Some(PendingMoof {
                        moof_size: hdr.total_len,
                        runs,
                    });
                }
                BoxKind::Mdat => {
                    if let Some(moof) = self.pending_moof.take() {
                        let samples =
                            extract_mdat_samples(&moof, hdr.header_len, payload, &self.tracks)?;
                        out.samples.extend(samples);
                    }
                }
                _ => {}
            }

            cursor += hdr.total_len;
        }

        if cursor > 0 {
            self.buf.drain(..cursor);
        }
        Ok(out)
    }
}

fn peek_box_header(buf: &[u8]) -> Result<Option<BoxHeader>, MediaError> {
    if buf.len() < 8 {
        return Ok(None);
    }
    let size32 = read_u32_be(buf, 0) as usize;
    let fourcc = [buf[4], buf[5], buf[6], buf[7]];
    let kind = BoxKind::from_fourcc(fourcc);

    let (header_len, total_len) = match size32 {
        0 => (8, buf.len()),
        1 => {
            if buf.len() < 16 {
                return Ok(None);
            }
            let size64 = read_u64_be(buf, 8) as usize;
            if size64 < 16 {
                return Err(MediaError::Demux(String::from("invalid 64-bit box size")));
            }
            (16, size64)
        }
        n if n < 8 => {
            return Err(MediaError::Demux(format!("invalid box size {n} (< 8)")));
        }
        n => (8, n),
    };
    Ok(Some(BoxHeader {
        kind,
        header_len,
        total_len,
    }))
}

type ChildBox<'a> = (BoxKind, &'a [u8], &'a [u8]);

fn iter_child_boxes(data: &[u8]) -> Result<Vec<ChildBox<'_>>, MediaError> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos + 8 <= data.len() {
        let Some(hdr) = peek_box_header(&data[pos..])? else {
            break;
        };
        if pos + hdr.total_len > data.len() {
            return Err(MediaError::Demux(String::from(
                "truncated child ISO-BMFF box",
            )));
        }
        let raw = &data[pos..pos + hdr.total_len];
        out.push((hdr.kind, &raw[hdr.header_len..], raw));
        pos += hdr.total_len;
    }
    Ok(out)
}

fn parse_moov(payload: &[u8]) -> Result<InitSegment, MediaError> {
    let mut init = InitSegment::default();
    let mut trex_defaults: HashMap<u32, (u32, u32, u32)> = HashMap::new();

    for (kind, body, raw) in iter_child_boxes(payload)? {
        match kind {
            BoxKind::Mvhd => {
                init.duration_secs = parse_mvhd(body)?;
            }
            BoxKind::Trak => {
                if let Some(track) = parse_trak(body)? {
                    init.tracks.push(track);
                }
            }
            BoxKind::Mvex => {
                for (ck, cbody, _) in iter_child_boxes(body)? {
                    if ck == BoxKind::Trex && cbody.len() >= 24 {
                        // version(1) + flags(3) + track_id(4) + def_desc(4) + def_dur(4) + def_size(4) + def_flags(4)
                        let track_id = read_u32_be(cbody, 4);
                        let def_dur = read_u32_be(cbody, 12);
                        let def_size = read_u32_be(cbody, 16);
                        let def_flags = read_u32_be(cbody, 20);
                        trex_defaults.insert(track_id, (def_dur, def_size, def_flags));
                    }
                }
            }
            BoxKind::Pssh => {
                init.pssh_boxes.push(parse_pssh(body, raw)?);
            }
            _ => {}
        }
    }

    for track in &mut init.tracks {
        if let Some(&(dur, size, flags)) = trex_defaults.get(&track.track_id) {
            track.default_sample_duration = dur;
            track.default_sample_size = size;
            track.default_sample_flags = flags;
        }
    }
    Ok(init)
}

fn parse_mvhd(body: &[u8]) -> Result<Option<f64>, MediaError> {
    if body.len() < 4 {
        return Err(MediaError::Demux(String::from("truncated mvhd")));
    }
    let version = body[0];
    let (timescale, duration) = if version == 1 {
        if body.len() < 32 {
            return Err(MediaError::Demux(String::from("truncated mvhd v1")));
        }
        (read_u32_be(body, 20), read_u64_be(body, 24))
    } else {
        if body.len() < 20 {
            return Err(MediaError::Demux(String::from("truncated mvhd v0")));
        }
        (read_u32_be(body, 12), u64::from(read_u32_be(body, 16)))
    };
    if timescale == 0 || duration == 0 || duration == u64::MAX || duration == u64::from(u32::MAX) {
        Ok(None)
    } else {
        Ok(Some(duration as f64 / f64::from(timescale)))
    }
}

fn parse_trak(body: &[u8]) -> Result<Option<TrackInfo>, MediaError> {
    let mut track_id = 1_u32;
    let mut timescale = 90_000_u32;
    let mut kind = TrackKind::Video;
    let mut codec = CodecId::Unknown(String::new());
    let mut width = 0_u32;
    let mut height = 0_u32;
    let mut sample_rate = 0_u32;
    let mut channels = 0_u16;
    let mut codec_private = Vec::new();
    let mut found_mdia = false;

    for (ck, cbody, _) in iter_child_boxes(body)? {
        match ck {
            BoxKind::Tkhd => {
                if cbody.len() >= 20 {
                    let version = cbody[0];
                    track_id = if version == 1 && cbody.len() >= 24 {
                        read_u32_be(cbody, 20)
                    } else {
                        read_u32_be(cbody, 12)
                    };
                }
            }
            BoxKind::Mdia => {
                found_mdia = true;
                for (mk, mbody, _) in iter_child_boxes(cbody)? {
                    match mk {
                        BoxKind::Mdhd => {
                            if mbody.len() >= 16 {
                                let version = mbody[0];
                                timescale = if version == 1 && mbody.len() >= 24 {
                                    read_u32_be(mbody, 20)
                                } else {
                                    read_u32_be(mbody, 12)
                                };
                            }
                        }
                        BoxKind::Hdlr => {
                            if mbody.len() >= 12 {
                                kind = match &mbody[8..12] {
                                    b"vide" => TrackKind::Video,
                                    b"soun" => TrackKind::Audio,
                                    _ => TrackKind::Text,
                                };
                            }
                        }
                        BoxKind::Minf => {
                            for (ik, ibody, _) in iter_child_boxes(mbody)? {
                                if ik == BoxKind::Stbl {
                                    for (sk, sbody, _) in iter_child_boxes(ibody)? {
                                        if sk == BoxKind::Stsd {
                                            parse_stsd(
                                                sbody,
                                                kind,
                                                &mut codec,
                                                &mut width,
                                                &mut height,
                                                &mut sample_rate,
                                                &mut channels,
                                                &mut codec_private,
                                            );
                                        }
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }

    if !found_mdia {
        return Ok(None);
    }
    Ok(Some(TrackInfo {
        track_id,
        kind,
        codec,
        timescale: timescale.max(1),
        width,
        height,
        sample_rate,
        channels,
        codec_private,
        default_sample_duration: 0,
        default_sample_size: 0,
        default_sample_flags: 0,
    }))
}

fn parse_stsd(
    body: &[u8],
    kind: TrackKind,
    codec: &mut CodecId,
    width: &mut u32,
    height: &mut u32,
    sample_rate: &mut u32,
    channels: &mut u16,
    codec_private: &mut Vec<u8>,
) {
    // version(1) + flags(3) + entry_count(4) + first SampleEntry box(>=8)
    if body.len() < 16 {
        return;
    }
    let entry_size = read_u32_be(body, 8) as usize;
    let fourcc = &body[12..16];
    *codec = match fourcc {
        b"avc1" | b"avc3" => CodecId::Avc1,
        b"hev1" | b"hvc1" => CodecId::Hev1,
        b"av01" => CodecId::Av01,
        b"vp09" => CodecId::Vp9,
        b"mp4a" => CodecId::Mp4a,
        b"Opus" => CodecId::Opus,
        other => CodecId::Unknown(String::from_utf8_lossy(other).into_owned()),
    };

    let entry_end = (8 + entry_size).min(body.len());
    let entry = &body[8..entry_end];
    match kind {
        TrackKind::Video if entry.len() >= 36 => {
            *width = u32::from(read_u16_be(entry, 32));
            *height = u32::from(read_u16_be(entry, 34));
            if entry.len() > 86 {
                codec_private.extend_from_slice(&entry[86..]);
            }
        }
        TrackKind::Audio if entry.len() >= 36 => {
            *channels = read_u16_be(entry, 24);
            // Fixed-point 16.16 sample rate at offset 32
            *sample_rate = u32::from(read_u16_be(entry, 32));
            if entry.len() > 36 {
                codec_private.extend_from_slice(&entry[36..]);
            }
        }
        _ => {}
    }
}

fn parse_sidx(body: &[u8]) -> Result<Vec<SidxReference>, MediaError> {
    if body.len() < 24 {
        return Err(MediaError::Demux(String::from("truncated sidx box")));
    }
    let version = body[0];
    let mut pos = if version == 0 { 20 } else { 28 };
    if pos + 4 > body.len() {
        return Err(MediaError::Demux(String::from("truncated sidx header")));
    }
    // reserved(2) + reference_count(2)
    let ref_count = usize::from(read_u16_be(body, pos + 2));
    pos += 4;
    let mut entries = Vec::with_capacity(ref_count);
    for _ in 0..ref_count {
        if pos + 12 > body.len() {
            break;
        }
        let w0 = read_u32_be(body, pos);
        let subsegment_duration = read_u32_be(body, pos + 4);
        let w2 = read_u32_be(body, pos + 8);
        entries.push(SidxReference {
            referenced_size: w0 & 0x7FFF_FFFF,
            subsegment_duration,
            starts_with_sap: (w2 & 0x8000_0000) != 0,
        });
        pos += 12;
    }
    Ok(entries)
}

fn parse_pssh(body: &[u8], raw_box: &[u8]) -> Result<PsshBox, MediaError> {
    if body.len() < 24 {
        return Err(MediaError::Demux(String::from("truncated pssh box")));
    }
    let version = body[0];
    let mut system_id = [0_u8; 16];
    system_id.copy_from_slice(&body[4..20]);
    let mut pos = 20usize;
    let mut key_ids = Vec::new();
    if version > 0 {
        if pos + 4 > body.len() {
            return Err(MediaError::Demux(String::from(
                "truncated pssh v1 kid count",
            )));
        }
        let kid_count = read_u32_be(body, pos) as usize;
        pos += 4;
        for _ in 0..kid_count {
            if pos + 16 > body.len() {
                return Err(MediaError::Demux(String::from("truncated pssh v1 kid")));
            }
            let mut kid = [0_u8; 16];
            kid.copy_from_slice(&body[pos..pos + 16]);
            key_ids.push(kid);
            pos += 16;
        }
    }
    if pos + 4 > body.len() {
        return Err(MediaError::Demux(String::from("truncated pssh data size")));
    }
    let data_len = read_u32_be(body, pos) as usize;
    pos += 4;
    let end = pos.saturating_add(data_len).min(body.len());
    Ok(PsshBox {
        version,
        system_id,
        key_ids,
        data: body[pos..end].to_vec(),
        raw_box: raw_box.to_vec(),
    })
}

fn parse_moof(
    payload: &[u8],
    tracks: &HashMap<u32, TrackInfo>,
) -> Result<(Vec<PendingRun>, Vec<PsshBox>), MediaError> {
    let mut runs = Vec::new();
    let mut pssh_boxes = Vec::new();

    for (kind, body, raw) in iter_child_boxes(payload)? {
        match kind {
            BoxKind::Mfhd => {
                if body.len() < 8 {
                    return Err(MediaError::Demux(String::from("truncated mfhd box")));
                }
            }
            BoxKind::Traf => {
                runs.extend(parse_traf(body, tracks)?);
            }
            BoxKind::Pssh => {
                pssh_boxes.push(parse_pssh(body, raw)?);
            }
            _ => {}
        }
    }
    Ok((runs, pssh_boxes))
}

fn parse_traf(
    payload: &[u8],
    tracks: &HashMap<u32, TrackInfo>,
) -> Result<Vec<PendingRun>, MediaError> {
    let mut track_id = 1_u32;
    let mut default_dur = 0_u32;
    let mut default_size = 0_u32;
    let mut default_flags = 0_u32;
    let mut base_decode_time = 0_u64;
    let mut runs = Vec::new();

    for (kind, body, _) in iter_child_boxes(payload)? {
        match kind {
            BoxKind::Tfhd => {
                if body.len() < 8 {
                    return Err(MediaError::Demux(String::from("truncated tfhd box")));
                }
                let flags = read_u24_be(body, 1);
                track_id = read_u32_be(body, 4);
                if let Some(t) = tracks.get(&track_id) {
                    default_dur = t.default_sample_duration;
                    default_size = t.default_sample_size;
                    default_flags = t.default_sample_flags;
                }
                let mut pos = 8usize;
                if (flags & 0x00_0001) != 0 {
                    pos += 8; // base-data-offset
                }
                if (flags & 0x00_0002) != 0 {
                    pos += 4; // sample-description-index
                }
                if (flags & 0x00_0008) != 0 && pos + 4 <= body.len() {
                    default_dur = read_u32_be(body, pos);
                    pos += 4;
                }
                if (flags & 0x00_0010) != 0 && pos + 4 <= body.len() {
                    default_size = read_u32_be(body, pos);
                    pos += 4;
                }
                if (flags & 0x00_0020) != 0 && pos + 4 <= body.len() {
                    default_flags = read_u32_be(body, pos);
                }
            }
            BoxKind::Tfdt => {
                if body.len() < 8 {
                    return Err(MediaError::Demux(String::from("truncated tfdt box")));
                }
                let version = body[0];
                base_decode_time = if version == 1 {
                    if body.len() < 12 {
                        return Err(MediaError::Demux(String::from("truncated tfdt v1")));
                    }
                    read_u64_be(body, 4)
                } else {
                    u64::from(read_u32_be(body, 4))
                };
            }
            BoxKind::Trun => {
                let run = parse_trun(
                    body,
                    track_id,
                    base_decode_time,
                    default_dur,
                    default_size,
                    default_flags,
                )?;
                let run_dur: u64 = run.samples.iter().map(|s| u64::from(s.duration)).sum();
                base_decode_time = base_decode_time.saturating_add(run_dur);
                runs.push(run);
            }
            _ => {}
        }
    }
    Ok(runs)
}

fn parse_trun(
    body: &[u8],
    track_id: u32,
    base_decode_time: u64,
    default_dur: u32,
    default_size: u32,
    default_flags: u32,
) -> Result<PendingRun, MediaError> {
    if body.len() < 8 {
        return Err(MediaError::Demux(String::from("truncated trun box")));
    }
    let flags = read_u24_be(body, 1);
    let sample_count = read_u32_be(body, 4) as usize;
    let mut pos = 8usize;

    let data_offset = if (flags & 0x00_0001) != 0 {
        if pos + 4 > body.len() {
            return Err(MediaError::Demux(String::from(
                "truncated trun data_offset",
            )));
        }
        let v = read_u32_be(body, pos) as i32;
        pos += 4;
        Some(v)
    } else {
        None
    };

    let first_sample_flags = if (flags & 0x00_0004) != 0 {
        if pos + 4 > body.len() {
            return Err(MediaError::Demux(String::from(
                "truncated trun first_flags",
            )));
        }
        let v = read_u32_be(body, pos);
        pos += 4;
        Some(v)
    } else {
        None
    };

    let has_dur = (flags & 0x00_0100) != 0;
    let has_size = (flags & 0x00_0200) != 0;
    let has_flags = (flags & 0x00_0400) != 0;
    let has_cts = (flags & 0x00_0800) != 0;

    let mut samples = Vec::with_capacity(sample_count);
    for idx in 0..sample_count {
        let duration = if has_dur {
            if pos + 4 > body.len() {
                return Err(MediaError::Demux(String::from("truncated trun duration")));
            }
            let v = read_u32_be(body, pos);
            pos += 4;
            v
        } else {
            default_dur
        };
        let size = if has_size {
            if pos + 4 > body.len() {
                return Err(MediaError::Demux(String::from("truncated trun size")));
            }
            let v = read_u32_be(body, pos);
            pos += 4;
            v
        } else {
            default_size
        };
        let sample_flags = if has_flags {
            if pos + 4 > body.len() {
                return Err(MediaError::Demux(String::from("truncated trun flags")));
            }
            let v = read_u32_be(body, pos);
            pos += 4;
            v
        } else if idx == 0 {
            first_sample_flags.unwrap_or(default_flags)
        } else {
            default_flags
        };
        let cts_offset = if has_cts {
            if pos + 4 > body.len() {
                return Err(MediaError::Demux(String::from("truncated trun cts")));
            }
            let v = read_u32_be(body, pos) as i32;
            pos += 4;
            v
        } else {
            0
        };
        samples.push(RunSampleEntry {
            duration,
            size,
            flags: sample_flags,
            cts_offset,
        });
    }

    Ok(PendingRun {
        track_id,
        base_decode_time,
        data_offset,
        samples,
    })
}

fn extract_mdat_samples(
    moof: &PendingMoof,
    mdat_header_len: usize,
    mdat_payload: &[u8],
    tracks: &HashMap<u32, TrackInfo>,
) -> Result<Vec<MediaSample>, MediaError> {
    let mut out = Vec::new();
    let mut seq_cursor = 0usize;

    for run in &moof.runs {
        let timescale = tracks
            .get(&run.track_id)
            .map_or(90_000_u32, |t| t.timescale.max(1));
        let mut cursor = if let Some(rel_off) = run.data_offset {
            let moof_plus_hdr = (moof.moof_size + mdat_header_len) as isize;
            let adjusted = rel_off as isize - moof_plus_hdr;
            if adjusted >= 0 && (adjusted as usize) <= mdat_payload.len() {
                adjusted as usize
            } else {
                seq_cursor
            }
        } else {
            seq_cursor
        };

        let mut dts_ticks = run.base_decode_time;
        for entry in &run.samples {
            let sz = entry.size as usize;
            if cursor.saturating_add(sz) > mdat_payload.len() {
                return Err(MediaError::Demux(String::from(
                    "trun sample size exceeds mdat payload bounds",
                )));
            }
            let data = mdat_payload[cursor..cursor + sz].to_vec();
            cursor += sz;
            seq_cursor = cursor;

            let dts = dts_ticks as f64 / f64::from(timescale);
            let pts =
                (dts_ticks as i64 + i64::from(entry.cts_offset)) as f64 / f64::from(timescale);
            let duration = f64::from(entry.duration) / f64::from(timescale);
            // ISO-BMFF sample_is_non_sync_sample bit = bit 16 (0x0001_0000)
            let is_keyframe = (entry.flags & 0x0001_0000) == 0;

            out.push(MediaSample {
                track_id: run.track_id,
                pts,
                dts,
                duration,
                is_keyframe,
                data,
                key_id: None,
                iv: None,
            });
            dts_ticks = dts_ticks.saturating_add(u64::from(entry.duration));
        }
    }
    Ok(out)
}

fn read_u16_be(b: &[u8], off: usize) -> u16 {
    u16::from_be_bytes([b[off], b[off + 1]])
}

fn read_u24_be(b: &[u8], off: usize) -> u32 {
    (u32::from(b[off]) << 16) | (u32::from(b[off + 1]) << 8) | u32::from(b[off + 2])
}

fn read_u32_be(b: &[u8], off: usize) -> u32 {
    u32::from_be_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

fn read_u64_be(b: &[u8], off: usize) -> u64 {
    u64::from_be_bytes([
        b[off],
        b[off + 1],
        b[off + 2],
        b[off + 3],
        b[off + 4],
        b[off + 5],
        b[off + 6],
        b[off + 7],
    ])
}
