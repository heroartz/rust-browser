//! `velo-media` — Platform-independent core streaming media engine:
//! - `HTMLMediaElement` playback state machine (`readyState`, `networkState`, `play`/`pause`/`seek`,
//!   `TimeRanges`, `volume`/`muted`/`playbackRate`, event queue)
//! - Full Media Source Extensions (MSE): `MediaSource`, `SourceBuffer`, `MediaObjectUrlRegistry`,
//!   `MediaSource.isTypeSupported`, and fixed-RAM-ceiling GOP ring-buffer eviction
//! - Pure-Rust container demuxers: ISO-BMFF / fMP4 (`ftyp`/`moov`/`sidx`/`moof`/`mdat`/`pssh`)
//!   and WebM / Matroska (`EBML`/`Segment`/`Info`/`Tracks`/`Cluster`/`SimpleBlock`/`BlockGroup`)
//! - WebVTT subtitle parser & cue timing
//! - EME (`requestMediaKeySystemAccess`, `MediaKeys`, `MediaKeySession`), external `CdmAdapter`
//!   boundary, and built-in W3C `ClearKeyCdm`

pub mod audio;
pub mod decode;
pub mod element;
pub mod eme;
pub mod fmp4;
pub mod mse;
pub mod types;
pub mod webm;
pub mod webvtt;

#[cfg(windows)]
pub use audio::WasapiAudioSink;
pub use audio::{
    AudioPcmBuffer, AudioSink, AvSyncController, CaptureAudioSink, DEFAULT_AV_DROP_THRESHOLD_SECS,
    DEFAULT_AV_EARLY_LEAD_SECS, open_audio_sink,
};
#[cfg(windows)]
pub use decode::WindowsMftDxvaDecoder;
pub use decode::{
    AdaptiveVideoDecoder, DecodedVideoFrame, DecoderBackendKind, PixelFormat, SoftwareVideoDecoder,
    VideoDecoder, VideoDecoderConfig, WindowsHwDecodeCaps,
};
pub use element::{HtmlMediaElement, MediaEvent, NetworkState, ReadyState};
pub use eme::{
    CLEARKEY_KEY_SYSTEM, CdmAdapter, CdmSessionType, ClearKeyCdm, InitDataType, KeyStatus,
    MediaKeySession, MediaKeySessionEvent, MediaKeySystemAccess, MediaKeySystemConfiguration,
    MediaKeys, PLAYREADY_KEY_SYSTEM, WIDEVINE_KEY_SYSTEM, is_external_drm_key_system,
    request_media_key_system_access,
};
pub use fmp4::{BoxKind, Fmp4Demuxer};
pub use mse::{
    AppendMode, DEFAULT_SOURCE_BUFFER_BUDGET_BYTES, GopSegment, MediaObjectUrlRegistry,
    MediaSource, MediaSourceReadyState, SourceBuffer, SourceBufferEvent,
};
pub use types::{
    CodecId, DemuxedChunk, InitSegment, MediaError, MediaSample, PsshBox, SidxReference, TimeRange,
    TimeRanges, TrackInfo, TrackKind,
};
pub use webm::{EbmlId, WebmDemuxer};
pub use webvtt::{VttCue, WebVttTrack};

/// Probes and initializes the active Windows MFT/DXVA + WASAPI media pipeline capabilities.
#[must_use]
pub fn probe_windows_hw_pipeline() -> WindowsHwDecodeCaps {
    #[cfg(windows)]
    {
        WindowsMftDxvaDecoder::probe_capabilities()
    }
    #[cfg(not(windows))]
    {
        WindowsHwDecodeCaps::default()
    }
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;
    use aes::Aes128;
    use aes::cipher::{BlockCipherEncrypt, KeyInit};
    use base64::Engine as _;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use std::cell::RefCell;
    use std::rc::Rc;

    // -----------------------------------------------------------------------
    // Programmatic ISO-BMFF (fMP4) & WebM binary segment builders for testing
    // -----------------------------------------------------------------------

    fn mp4_box(fourcc: [u8; 4], payload: &[u8]) -> Vec<u8> {
        let len = (8 + payload.len()) as u32;
        let mut out = Vec::with_capacity(len as usize);
        out.extend_from_slice(&len.to_be_bytes());
        out.extend_from_slice(&fourcc);
        out.extend_from_slice(payload);
        out
    }

    fn mp4_full_box(fourcc: [u8; 4], version: u8, flags: u32, body: &[u8]) -> Vec<u8> {
        let mut payload = Vec::with_capacity(4 + body.len());
        payload.push(version);
        payload.push(((flags >> 16) & 0xFF) as u8);
        payload.push(((flags >> 8) & 0xFF) as u8);
        payload.push((flags & 0xFF) as u8);
        payload.extend_from_slice(body);
        mp4_box(fourcc, &payload)
    }

    fn build_pssh_v1(system_id: [u8; 16], kids: &[[u8; 16]], data: &[u8]) -> Vec<u8> {
        let mut body = Vec::new();
        body.extend_from_slice(&system_id);
        body.extend_from_slice(&(kids.len() as u32).to_be_bytes());
        for k in kids {
            body.extend_from_slice(k);
        }
        body.extend_from_slice(&(data.len() as u32).to_be_bytes());
        body.extend_from_slice(data);
        mp4_full_box(*b"pssh", 1, 0, &body)
    }

    fn build_fmp4_init(timescale: u32, duration_ticks: u32, kid: Option<[u8; 16]>) -> Vec<u8> {
        let ftyp = mp4_box(*b"ftyp", b"isom\x00\x00\x02\x00isomiso6mp41");

        // mvhd v0: creation(4)+mod(4)+timescale(4)+duration(4)+rest(80)
        let mut mvhd_body = vec![0_u8; 96];
        mvhd_body[8..12].copy_from_slice(&timescale.to_be_bytes());
        mvhd_body[12..16].copy_from_slice(&duration_ticks.to_be_bytes());
        let mvhd = mp4_full_box(*b"mvhd", 0, 0, &mvhd_body);

        // tkhd v0: creation(4)+mod(4)+track_id(4)+...
        let mut tkhd_body = vec![0_u8; 80];
        tkhd_body[8..12].copy_from_slice(&1_u32.to_be_bytes());
        let tkhd = mp4_full_box(*b"tkhd", 0, 3, &tkhd_body);

        // mdhd v0
        let mut mdhd_body = vec![0_u8; 20];
        mdhd_body[8..12].copy_from_slice(&timescale.to_be_bytes());
        let mdhd = mp4_full_box(*b"mdhd", 0, 0, &mdhd_body);

        // hdlr (vide)
        let mut hdlr_body = vec![0_u8; 24];
        hdlr_body[4..8].copy_from_slice(b"vide");
        let hdlr = mp4_full_box(*b"hdlr", 0, 0, &hdlr_body);

        // stsd -> avc1 visual sample entry (1280x720)
        let mut avc1_payload = vec![0_u8; 78];
        avc1_payload[24..26].copy_from_slice(&1280_u16.to_be_bytes());
        avc1_payload[26..28].copy_from_slice(&720_u16.to_be_bytes());
        let avc1 = mp4_box(*b"avc1", &avc1_payload);
        let mut stsd_body = Vec::new();
        stsd_body.extend_from_slice(&1_u32.to_be_bytes());
        stsd_body.extend_from_slice(&avc1);
        let stsd = mp4_full_box(*b"stsd", 0, 0, &stsd_body);

        let stbl = mp4_box(*b"stbl", &stsd);
        let minf = mp4_box(*b"minf", &stbl);
        let mut mdia_inner = Vec::new();
        mdia_inner.extend_from_slice(&mdhd);
        mdia_inner.extend_from_slice(&hdlr);
        mdia_inner.extend_from_slice(&minf);
        let mdia = mp4_box(*b"mdia", &mdia_inner);

        let mut trak_inner = Vec::new();
        trak_inner.extend_from_slice(&tkhd);
        trak_inner.extend_from_slice(&mdia);
        let trak = mp4_box(*b"trak", &trak_inner);

        // mvex -> trex
        let mut trex_body = Vec::new();
        trex_body.extend_from_slice(&1_u32.to_be_bytes()); // track_id
        trex_body.extend_from_slice(&1_u32.to_be_bytes()); // default_sample_description_index
        trex_body.extend_from_slice(&1000_u32.to_be_bytes()); // default_sample_duration
        trex_body.extend_from_slice(&0_u32.to_be_bytes());
        trex_body.extend_from_slice(&0x0001_0000_u32.to_be_bytes()); // non-sync default
        let trex = mp4_full_box(*b"trex", 0, 0, &trex_body);
        let mvex = mp4_box(*b"mvex", &trex);

        let mut moov_inner = Vec::new();
        moov_inner.extend_from_slice(&mvhd);
        moov_inner.extend_from_slice(&trak);
        moov_inner.extend_from_slice(&mvex);
        if let Some(k) = kid {
            let ck_sys = [
                0x10, 0x77, 0xEF, 0xEC, 0xC0, 0xB2, 0x4D, 0x02, 0xAC, 0xE3, 0x3C, 0x1E, 0x52, 0xE2,
                0xFB, 0x4B,
            ];
            moov_inner.extend_from_slice(&build_pssh_v1(ck_sys, &[k], &[]));
        }
        let moov = mp4_box(*b"moov", &moov_inner);

        // sidx v0 with 1 subsegment reference
        let mut sidx_body = Vec::new();
        sidx_body.extend_from_slice(&1_u32.to_be_bytes()); // ref_id
        sidx_body.extend_from_slice(&timescale.to_be_bytes());
        sidx_body.extend_from_slice(&0_u32.to_be_bytes()); // earliest_pts
        sidx_body.extend_from_slice(&0_u32.to_be_bytes()); // first_offset
        sidx_body.extend_from_slice(&0_u16.to_be_bytes()); // reserved
        sidx_body.extend_from_slice(&1_u16.to_be_bytes()); // ref_count
        sidx_body.extend_from_slice(&512_u32.to_be_bytes()); // ref_size
        sidx_body.extend_from_slice(&timescale.to_be_bytes()); // subsegment_duration
        sidx_body.extend_from_slice(&0x8000_0000_u32.to_be_bytes()); // starts_with_sap
        let sidx = mp4_full_box(*b"sidx", 0, 0, &sidx_body);

        let mut out = Vec::new();
        out.extend_from_slice(&ftyp);
        out.extend_from_slice(&moov);
        out.extend_from_slice(&sidx);
        out
    }

    /// Builds a valid fMP4 `moof` + `mdat` fragment containing `samples` (first sample is keyframe).
    fn build_fmp4_fragment(
        seq: u32,
        base_dts: u64,
        sample_dur: u32,
        sample_payloads: &[Vec<u8>],
    ) -> Vec<u8> {
        let mfhd = mp4_full_box(*b"mfhd", 0, 0, &seq.to_be_bytes());
        let tfhd = mp4_full_box(*b"tfhd", 0, 0, &1_u32.to_be_bytes());
        let tfdt = mp4_full_box(*b"tfdt", 1, 0, &base_dts.to_be_bytes());

        // trun flags: first_sample_flags(0x04) | sample_duration(0x100) | sample_size(0x200) | sample_flags(0x400)
        let mut trun_body = Vec::new();
        trun_body.extend_from_slice(&(sample_payloads.len() as u32).to_be_bytes());
        trun_body.extend_from_slice(&0_u32.to_be_bytes()); // first_sample_flags = sync (keyframe)
        for (idx, payload) in sample_payloads.iter().enumerate() {
            trun_body.extend_from_slice(&sample_dur.to_be_bytes());
            trun_body.extend_from_slice(&(payload.len() as u32).to_be_bytes());
            let flags = if idx == 0 { 0_u32 } else { 0x0001_0000_u32 };
            trun_body.extend_from_slice(&flags.to_be_bytes());
        }
        let trun = mp4_full_box(*b"trun", 0, 0x00_0704, &trun_body);

        let mut traf_inner = Vec::new();
        traf_inner.extend_from_slice(&tfhd);
        traf_inner.extend_from_slice(&tfdt);
        traf_inner.extend_from_slice(&trun);
        let traf = mp4_box(*b"traf", &traf_inner);

        let mut moof_inner = Vec::new();
        moof_inner.extend_from_slice(&mfhd);
        moof_inner.extend_from_slice(&traf);
        let moof = mp4_box(*b"moof", &moof_inner);

        let mut mdat_payload = Vec::new();
        for p in sample_payloads {
            mdat_payload.extend_from_slice(p);
        }
        let mdat = mp4_box(*b"mdat", &mdat_payload);

        let mut out = Vec::new();
        out.extend_from_slice(&moof);
        out.extend_from_slice(&mdat);
        out
    }

    fn ebml_vint_size(val: usize) -> Vec<u8> {
        if val < 0x7F {
            vec![0x80 | (val as u8)]
        } else if val < 0x3FFF {
            let v = 0x4000_u16 | (val as u16);
            v.to_be_bytes().to_vec()
        } else {
            let v = 0x1000_0000_u32 | (val as u32);
            v.to_be_bytes().to_vec()
        }
    }

    fn ebml_elem(id_bytes: &[u8], payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(id_bytes);
        out.extend_from_slice(&ebml_vint_size(payload.len()));
        out.extend_from_slice(payload);
        out
    }

    fn build_webm_init_and_clusters() -> (Vec<u8>, Vec<u8>) {
        // EBML header: DocType = "webm"
        let doctype = ebml_elem(&[0x42, 0x82], b"webm");
        let ebml_hdr = ebml_elem(&[0x1A, 0x45, 0xDF, 0xA3], &doctype);

        // Info: TimestampScale = 1_000_000 (1ms), Duration = 4000.0 (4.0s)
        let ts_scale = ebml_elem(&[0x2A, 0xD7, 0xB1], &1_000_000_u32.to_be_bytes());
        let dur = ebml_elem(&[0x44, 0x89], &4000.0_f64.to_be_bytes());
        let mut info_body = Vec::new();
        info_body.extend_from_slice(&ts_scale);
        info_body.extend_from_slice(&dur);
        let info = ebml_elem(&[0x15, 0x49, 0xA9, 0x66], &info_body);

        // TrackEntry: TrackNumber=1, TrackType=1(Video), CodecID="V_VP9", DefaultDuration=500ms, 1920x1080
        let mut video_body = Vec::new();
        video_body.extend_from_slice(&ebml_elem(&[0xB0], &1920_u16.to_be_bytes()));
        video_body.extend_from_slice(&ebml_elem(&[0xBA], &1080_u16.to_be_bytes()));
        let mut te_body = Vec::new();
        te_body.extend_from_slice(&ebml_elem(&[0xD7], &[1]));
        te_body.extend_from_slice(&ebml_elem(&[0x83], &[1]));
        te_body.extend_from_slice(&ebml_elem(&[0x86], b"V_VP9"));
        te_body.extend_from_slice(&ebml_elem(
            &[0x23, 0xE3, 0x83],
            &500_000_000_u64.to_be_bytes(),
        ));
        te_body.extend_from_slice(&ebml_elem(&[0xE0], &video_body));
        let track_entry = ebml_elem(&[0xAE], &te_body);
        let tracks = ebml_elem(&[0x16, 0x54, 0xAE, 0x6B], &track_entry);

        // Unknown-size Segment header (0x18538067 + 0x01FFFFFFFFFFFFFF)
        let mut init = Vec::new();
        init.extend_from_slice(&ebml_hdr);
        init.extend_from_slice(&[0x18, 0x53, 0x80, 0x67, 0xFF]);
        init.extend_from_slice(&info);
        init.extend_from_slice(&tracks);

        // Cluster at t=0ms with SimpleBlock (keyframe, rel=0ms) + BlockGroup (rel=500ms, dur=500ms)
        let mut sb_payload = vec![0x81, 0x00, 0x00, 0x80]; // track 1, rel=0, keyframe=0x80
        sb_payload.extend_from_slice(b"vp9-keyframe-0");
        let simple_block = ebml_elem(&[0xA3], &sb_payload);

        let mut bg_block = vec![0x81];
        bg_block.extend_from_slice(&500_i16.to_be_bytes());
        bg_block.push(0x00);
        bg_block.extend_from_slice(b"vp9-frame-1");
        let mut bg_inner = Vec::new();
        bg_inner.extend_from_slice(&ebml_elem(&[0xA1], &bg_block));
        bg_inner.extend_from_slice(&ebml_elem(&[0x9B], &500_u16.to_be_bytes()));
        let block_group = ebml_elem(&[0xA0], &bg_inner);

        let mut cluster_body = Vec::new();
        cluster_body.extend_from_slice(&ebml_elem(&[0xE7], &0_u16.to_be_bytes()));
        cluster_body.extend_from_slice(&simple_block);
        cluster_body.extend_from_slice(&block_group);
        let cluster = ebml_elem(&[0x1F, 0x43, 0xB6, 0x75], &cluster_body);

        (init, cluster)
    }

    #[test]
    fn fmp4_mse_append_timeranges_seek_and_ring_buffer_eviction() {
        assert!(MediaSource::is_type_supported(
            r#"video/mp4; codecs="avc1.640028, mp4a.40.2""#
        ));
        assert!(MediaSource::is_type_supported(
            r#"video/webm; codecs="vp9, opus""#
        ));
        assert!(!MediaSource::is_type_supported(
            "video/avi; codecs=\"divx\""
        ));

        let mut registry = MediaObjectUrlRegistry::new();
        // Tight 1200-byte RAM ceiling so appending 5 GOPs of 500 bytes forces automatic ring eviction
        let ms = Rc::new(RefCell::new(MediaSource::new().with_memory_budget(1200)));
        let url = registry.create_object_url(Rc::clone(&ms));

        let mut el = HtmlMediaElement::new();
        el.set_src_from_registry(&url, &registry)
            .expect("attach url");
        let sb_idx = ms
            .borrow_mut()
            .add_source_buffer(r#"video/mp4; codecs="avc1.42E01E""#)
            .expect("add sb");

        let init = build_fmp4_init(1000, 10_000, None);
        ms.borrow_mut().source_buffers[sb_idx]
            .append_buffer(&init, el.current_time)
            .expect("append init");
        el.sync_from_media_source();
        assert_eq!(el.ready_state, ReadyState::HaveMetadata);
        assert!((el.duration - 10.0).abs() < 1e-6);

        // Append 2 consecutive 1-second GOP fragments ([0..1s] and [1..2s]) -> merged into single [0..2s]
        let frag0 = build_fmp4_fragment(1, 0, 500, &[vec![0xAA; 250], vec![0xAB; 250]]);
        let frag1 = build_fmp4_fragment(2, 1000, 500, &[vec![0xBA; 250], vec![0xBB; 250]]);
        ms.borrow_mut().source_buffers[sb_idx]
            .append_buffer(&frag0, el.current_time)
            .expect("frag0");
        ms.borrow_mut().source_buffers[sb_idx]
            .append_buffer(&frag1, el.current_time)
            .expect("frag1");
        el.sync_from_media_source();

        let buffered = el.buffered();
        assert_eq!(buffered.len(), 1);
        assert!((buffered.start(0).expect("s") - 0.0).abs() < 1e-4);
        assert!((buffered.end(0).expect("e") - 2.0).abs() < 1e-4);
        assert_eq!(el.ready_state, ReadyState::HaveEnoughData);

        // Play, advance to 1.6s, verify playback events and seek
        el.play().expect("play");
        el.advance(1.6);
        assert!((el.current_time - 1.6).abs() < 1e-4);
        let events = el.drain_events();
        assert!(events.contains(&MediaEvent::LoadedMetadata));
        assert!(events.contains(&MediaEvent::LoadedData));
        assert!(events.contains(&MediaEvent::CanPlay));
        assert!(events.contains(&MediaEvent::Playing));
        assert!(events.contains(&MediaEvent::TimeUpdate));

        // Append 3 more GOPs ([2..3s], [3..4s], [4..5s]) while playing at 3.6s -> must evict played GOPs!
        let frag2 = build_fmp4_fragment(3, 2000, 500, &[vec![0xCA; 250], vec![0xCB; 250]]);
        let frag3 = build_fmp4_fragment(4, 3000, 500, &[vec![0xDA; 250], vec![0xDB; 250]]);
        let frag4 = build_fmp4_fragment(5, 4000, 500, &[vec![0xEA; 250], vec![0xEB; 250]]);
        ms.borrow_mut().source_buffers[sb_idx]
            .append_buffer(&frag2, el.current_time)
            .expect("frag2");
        el.advance(2.0); // current_time = 3.6s (Wait: frag3 not buffered yet -> seek after append)
        ms.borrow_mut().source_buffers[sb_idx]
            .append_buffer(&frag3, 3.6)
            .expect("frag3");
        el.seek(3.6).expect("seek 3.6");
        let seek_events = el.drain_events();
        assert!(seek_events.contains(&MediaEvent::Seeking));
        assert!(seek_events.contains(&MediaEvent::Seeked));

        ms.borrow_mut().source_buffers[sb_idx]
            .append_buffer(&frag4, el.current_time)
            .expect("frag4");

        // Verify strict RAM ceiling enforcement & played GOP eviction
        {
            let ms_ref = ms.borrow();
            let sb = &ms_ref.source_buffers[sb_idx];
            assert!(
                sb.buffered_bytes <= sb.memory_budget_bytes,
                "buffered_bytes {} exceeded budget {}",
                sb.buffered_bytes,
                sb.memory_budget_bytes
            );
            assert!(sb.evicted_gops >= 2, "expected oldest played GOPs evicted");
            assert!(
                !sb.buffered.contains(0.2),
                "played GOP [0..1s] should have been evicted"
            );
            assert!(
                sb.buffered.contains(3.6),
                "currently playing GOP [3..4s] must stay retained"
            );
        }

        // End of stream -> advance to end -> Ended event
        ms.borrow_mut().duration = 5.0;
        ms.borrow_mut().end_of_stream().expect("eos");
        el.sync_from_media_source();
        el.advance(2.0);
        assert!(el.ended);
        assert!(el.drain_events().contains(&MediaEvent::Ended));
        assert!(registry.revoke_object_url(&url));
    }

    #[test]
    fn webm_mse_demuxes_tracks_simpleblock_and_blockgroup() {
        let (init, cluster) = build_webm_init_and_clusters();
        let mut ms = MediaSource::new();
        ms.open();
        let sb_idx = ms
            .add_source_buffer(r#"video/webm; codecs="vp9""#)
            .expect("webm sb");

        ms.source_buffers[sb_idx]
            .append_buffer(&init, 0.0)
            .expect("webm init");
        let init_seg = ms.source_buffers[sb_idx]
            .init_segment
            .as_ref()
            .expect("init parsed");
        assert_eq!(init_seg.major_brand.as_deref(), Some("webm"));
        assert_eq!(init_seg.tracks.len(), 1);
        assert_eq!(init_seg.tracks[0].codec, CodecId::Vp9);
        assert_eq!(init_seg.tracks[0].width, 1920);
        assert_eq!(init_seg.tracks[0].height, 1080);

        let count = ms.source_buffers[sb_idx]
            .append_buffer(&cluster, 0.0)
            .expect("webm cluster");
        assert_eq!(count, 2);

        let sb = &ms.source_buffers[sb_idx];
        assert_eq!(sb.buffered.len(), 1);
        assert!((sb.buffered.start(0).expect("s") - 0.0).abs() < 1e-4);
        assert!((sb.buffered.end(0).expect("e") - 1.0).abs() < 1e-4);
        assert_eq!(
            sb.sample_at(0.1).expect("s0").data.as_slice(),
            b"vp9-keyframe-0"
        );
        assert_eq!(
            sb.sample_at(0.6).expect("s1").data.as_slice(),
            b"vp9-frame-1"
        );
    }

    #[test]
    fn webvtt_parses_cues_and_queries_active_subtitles() {
        let vtt_src = "\u{FEFF}WEBVTT - Velo Subtitles\n\n\
            NOTE ignored comment block\n\n\
            intro\n\
            00:00:01.000 --> 00:00:03.500 align:center\n\
            Hello Velo\nSecond line\n\n\
            00:05.000 --> 00:08.250\n\
            Compact minute timestamp\n";
        let track = WebVttTrack::parse(vtt_src).expect("parse vtt");
        assert_eq!(track.cues.len(), 2);
        assert_eq!(track.cues[0].id.as_deref(), Some("intro"));
        assert_eq!(track.cues[0].settings, "align:center");

        let mut el = HtmlMediaElement::new();
        el.add_text_track(track);
        el.current_time = 2.0;
        let active = el.active_cues();
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].text, "Hello Velo\nSecond line");

        el.current_time = 4.0;
        assert_eq!(el.active_cues().len(), 0);

        el.current_time = 6.5;
        let active2 = el.active_cues();
        assert_eq!(active2.len(), 1);
        assert_eq!(active2[0].text, "Compact minute timestamp");
    }

    #[test]
    fn eme_clearkey_end_to_end_pssh_license_exchange_and_aes128_ctr_decryption() {
        let kid: [u8; 16] = [
            0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0A, 0x0B, 0x0C, 0x0D, 0x0E,
            0x0F, 0x10,
        ];
        let key: [u8; 16] = [
            0xA1, 0xB2, 0xC3, 0xD4, 0xE5, 0xF6, 0x07, 0x18, 0x29, 0x3A, 0x4B, 0x5C, 0x6D, 0x7E,
            0x8F, 0x90,
        ];
        let iv: [u8; 16] = [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1];

        // 1. Feed fMP4 init segment with embedded `pssh` box -> element emits `Encrypted` event
        let ms = Rc::new(RefCell::new(MediaSource::new()));
        let mut el = HtmlMediaElement::new();
        el.attach_media_source(Rc::clone(&ms));
        let sb_idx = ms
            .borrow_mut()
            .add_source_buffer(r#"video/mp4; codecs="avc1.640028""#)
            .expect("sb");
        let init = build_fmp4_init(1000, 5000, Some(kid));
        ms.borrow_mut().source_buffers[sb_idx]
            .append_buffer(&init, 0.0)
            .expect("init");
        el.sync_from_media_source();

        let enc_ev = el
            .drain_events()
            .into_iter()
            .find_map(|e| match e {
                MediaEvent::Encrypted {
                    init_data_type,
                    init_data,
                } => Some((init_data_type, init_data)),
                _ => None,
            })
            .expect("expected Encrypted event from pssh");
        assert_eq!(enc_ev.0, InitDataType::Cenc);

        // 2. Request ClearKey access -> create MediaKeys & session -> generateRequest -> update(JWK)
        let cfg = MediaKeySystemConfiguration {
            init_data_types: vec![InitDataType::Cenc, InitDataType::KeyIds],
            video_content_types: vec![String::from(r#"video/mp4; codecs="avc1.640028""#)],
            audio_content_types: Vec::new(),
            session_types: vec![CdmSessionType::Temporary],
        };
        let access = request_media_key_system_access(CLEARKEY_KEY_SYSTEM, &[cfg], None)
            .expect("clearkey access");
        let media_keys = access.create_media_keys();
        el.set_media_keys(Some(Rc::clone(&media_keys)));

        let mut session =
            MediaKeys::create_session(&media_keys, CdmSessionType::Temporary).expect("session");
        let req_bytes = session
            .generate_request(enc_ev.0, &enc_ev.1)
            .expect("generateRequest");
        let req_json: serde_json::Value = serde_json::from_slice(&req_bytes).expect("req json");
        assert_eq!(req_json["kids"][0], URL_SAFE_NO_PAD.encode(kid));

        let jwk_license = serde_json::json!({
            "keys": [{
                "kty": "oct",
                "kid": URL_SAFE_NO_PAD.encode(kid),
                "k": URL_SAFE_NO_PAD.encode(key),
            }]
        });
        session
            .update(&serde_json::to_vec(&jwk_license).expect("license json"))
            .expect("session update");
        assert_eq!(session.key_statuses.get(&kid), Some(&KeyStatus::Usable));

        // 3. Encrypt a plaintext sample with AES-128-CTR and decrypt via `MediaKeys::decrypt_sample`
        let plaintext = b"Velo encrypted video frame payload 1234567890!";
        let cipher = Aes128::new_from_slice(&key).expect("aes");
        let mut ciphertext = Vec::with_capacity(plaintext.len());
        let mut ctr = iv;
        for chunk in plaintext.chunks(16) {
            let mut blk = aes::Block::from(ctr);
            cipher.encrypt_block(&mut blk);
            for (i, &b) in chunk.iter().enumerate() {
                ciphertext.push(b ^ blk[i]);
            }
            ctr = u128::from_be_bytes(ctr).wrapping_add(1).to_be_bytes();
        }
        assert_ne!(ciphertext.as_slice(), plaintext.as_slice());

        let decrypted = media_keys
            .borrow()
            .decrypt_sample(&kid, &iv, &ciphertext)
            .expect("decrypt");
        assert_eq!(decrypted.as_slice(), plaintext.as_slice());

        session.close().expect("close");
        assert_eq!(session.key_statuses.get(&kid), Some(&KeyStatus::Released));
    }

    #[test]
    fn av_sync_audio_master_clock_drops_late_frames_and_flushes_on_seek() {
        let decoder = Box::new(SoftwareVideoDecoder::new(4, 4));
        let audio = open_audio_sink(false); // headless CaptureAudioSink
        let mut sync = AvSyncController::new(decoder, audio);

        // Push 3 video frames at t=0.0s (red), t=0.1s (green), t=0.5s (blue)
        let mk_sample = |pts: f64, rgb: [u8; 3]| MediaSample {
            track_id: 1,
            pts,
            dts: pts,
            duration: 0.04,
            is_keyframe: true,
            data: vec![rgb[0], rgb[1], rgb[2], 0xFF],
            key_id: None,
            iv: None,
        };
        assert!(
            sync.push_video_sample(&mk_sample(0.0, [255, 0, 0]))
                .expect("f0")
        );
        assert!(
            sync.push_video_sample(&mk_sample(0.1, [0, 255, 0]))
                .expect("f1")
        );
        assert!(
            sync.push_video_sample(&mk_sample(0.5, [0, 0, 255]))
                .expect("f2")
        );

        // Write PCM audio and advance master audio clock directly to 0.12s ->
        // frame 0 (0.0s) is late and dropped; frame 1 (0.1s) is presented; frame 2 (0.5s) waits!
        sync.play();
        let pcm = AudioPcmBuffer {
            sample_rate: 48_000,
            channels: 2,
            pts: 0.0,
            samples: vec![0.25_f32; 960],
        };
        assert_eq!(sync.push_audio_pcm(&pcm).expect("pcm"), 480);
        sync.advance_audio_clock(0.12);

        let f_due = sync.pop_due_video_frame().expect("due frame");
        assert!((f_due.pts - 0.1).abs() < 1e-6);
        assert_eq!(&f_due.data[0..4], &[0, 255, 0, 255]);
        assert_eq!(sync.dropped_frames, 1);
        assert_eq!(sync.presented_frames, 1);
        assert_eq!(sync.queued_video_frames(), 1); // 0.5s frame still queued

        // Future frame must NOT present yet at t=0.12s
        assert!(sync.pop_due_video_frame().is_none());

        // Seek to 2.0s flushes queued future frames & moves audio clock cleanly
        sync.flush_on_seek(2.0);
        assert_eq!(sync.queued_video_frames(), 0);
        assert!((sync.audio_clock_secs() - 2.0).abs() < 1e-6);

        // Probe Windows MFT/DXVA capabilities cleanly without panicking
        let _caps = probe_windows_hw_pipeline();
    }
}
