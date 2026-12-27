//! Windows WASAPI shared-mode audio output sink, deterministic headless/CI capture sink,
//! and **Audio-Master A/V Sync Clock** (schedules video frames to audio clock, drops late
//! frames beyond tolerance, and flushes queues cleanly on seek).

use crate::decode::{DecodedVideoFrame, VideoDecoder};
use crate::types::{MediaError, MediaSample};
use std::collections::VecDeque;

/// Default late-frame drop threshold (45 ms behind audio master clock).
pub const DEFAULT_AV_DROP_THRESHOLD_SECS: f64 = 0.045;
/// Small early presentation lead window (8 ms).
pub const DEFAULT_AV_EARLY_LEAD_SECS: f64 = 0.008;

/// Interleaved 32-bit float PCM audio packet.
#[derive(Debug, Clone, PartialEq)]
pub struct AudioPcmBuffer {
    pub sample_rate: u32,
    pub channels: u16,
    pub pts: f64,
    pub samples: Vec<f32>,
}

impl AudioPcmBuffer {
    #[must_use]
    pub fn frame_count(&self) -> usize {
        let ch = usize::from(self.channels.max(1));
        self.samples.len() / ch
    }

    #[must_use]
    pub fn duration_secs(&self) -> f64 {
        if self.sample_rate == 0 {
            return 0.0;
        }
        (self.frame_count() as f64) / f64::from(self.sample_rate)
    }
}

/// Pluggable audio renderer sink providing the authoritative audio-master clock.
pub trait AudioSink {
    fn backend_name(&self) -> &'static str;
    fn write_pcm(&mut self, buf: &AudioPcmBuffer) -> Result<usize, MediaError>;
    fn clock_secs(&self) -> f64;
    fn advance_clock(&mut self, delta_secs: f64);
    fn set_volume(&mut self, volume: f64);
    fn set_muted(&mut self, muted: bool);
    fn play(&mut self);
    fn pause(&mut self);
    fn flush(&mut self, new_time_secs: f64);
}

/// Deterministic null/capture audio sink for headless tests and no-audio-device environments.
#[derive(Debug, Default)]
pub struct CaptureAudioSink {
    clock_secs: f64,
    playing: bool,
    volume: f64,
    muted: bool,
    pub written_frames: usize,
    pub captured_chunks: Vec<AudioPcmBuffer>,
}

impl CaptureAudioSink {
    #[must_use]
    pub fn new() -> Self {
        Self {
            clock_secs: 0.0,
            playing: false,
            volume: 1.0,
            muted: false,
            written_frames: 0,
            captured_chunks: Vec::new(),
        }
    }
}

impl AudioSink for CaptureAudioSink {
    fn backend_name(&self) -> &'static str {
        "capture-null"
    }

    fn write_pcm(&mut self, buf: &AudioPcmBuffer) -> Result<usize, MediaError> {
        let frames = buf.frame_count();
        self.written_frames += frames;
        let gain = if self.muted { 0.0 } else { self.volume as f32 };
        let scaled = AudioPcmBuffer {
            sample_rate: buf.sample_rate,
            channels: buf.channels,
            pts: buf.pts,
            samples: buf.samples.iter().map(|&s| s * gain).collect(),
        };
        self.captured_chunks.push(scaled);
        Ok(frames)
    }

    fn clock_secs(&self) -> f64 {
        self.clock_secs
    }

    fn advance_clock(&mut self, delta_secs: f64) {
        if self.playing && delta_secs > 0.0 {
            self.clock_secs += delta_secs;
        }
    }

    fn set_volume(&mut self, volume: f64) {
        self.volume = volume.clamp(0.0, 1.0);
    }

    fn set_muted(&mut self, muted: bool) {
        self.muted = muted;
    }

    fn play(&mut self) {
        self.playing = true;
    }

    fn pause(&mut self) {
        self.playing = false;
    }

    fn flush(&mut self, new_time_secs: f64) {
        self.captured_chunks.clear();
        self.clock_secs = new_time_secs.max(0.0);
    }
}

/// Windows WASAPI shared-mode audio renderer sink (`IAudioClient` + `IAudioRenderClient` + `IAudioClock`).
#[cfg(windows)]
pub struct WasapiAudioSink {
    audio_client: windows::Win32::Media::Audio::IAudioClient,
    render_client: windows::Win32::Media::Audio::IAudioRenderClient,
    audio_clock: Option<windows::Win32::Media::Audio::IAudioClock>,
    clock_freq: u64,
    buffer_frames: u32,
    channels: u16,
    base_time_secs: f64,
    volume: f64,
    muted: bool,
    playing: bool,
}

#[cfg(windows)]
impl WasapiAudioSink {
    /// Opens the default Windows console audio endpoint in WASAPI shared mode.
    pub fn try_open_default() -> Result<Self, MediaError> {
        use windows::Win32::Media::Audio::{
            AUDCLNT_SHAREMODE_SHARED, IAudioClient, IAudioClock, IAudioRenderClient,
            IMMDeviceEnumerator, MMDeviceEnumerator, eConsole, eRender,
        };
        use windows::Win32::System::Com::{
            CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
        };

        // SAFETY: Standard Win32 COM WASAPI shared-mode initialization on default render device;
        // frees `GetMixFormat` buffer via `CoTaskMemFree`.
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let enumerator: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).map_err(|e| {
                    MediaError::Unsupported(format!("MMDeviceEnumerator failed: {e}"))
                })?;
            let device = enumerator
                .GetDefaultAudioEndpoint(eRender, eConsole)
                .map_err(|e| MediaError::Unsupported(format!("no default WASAPI endpoint: {e}")))?;
            let audio_client: IAudioClient = device.Activate(CLSCTX_ALL, None).map_err(|e| {
                MediaError::Unsupported(format!("IAudioClient activate failed: {e}"))
            })?;
            let mix_fmt_ptr = audio_client
                .GetMixFormat()
                .map_err(|e| MediaError::Unsupported(format!("GetMixFormat failed: {e}")))?;
            let channels = (*mix_fmt_ptr).nChannels.max(1);
            // 100ms shared-mode buffer (1_000_000 in 100ns units)
            let init_res = audio_client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                0,
                1_000_000,
                0,
                mix_fmt_ptr,
                None,
            );
            CoTaskMemFree(Some(mix_fmt_ptr.cast()));
            init_res
                .map_err(|e| MediaError::Unsupported(format!("WASAPI Initialize failed: {e}")))?;

            let buffer_frames = audio_client.GetBufferSize().unwrap_or(4800);
            let render_client: IAudioRenderClient = audio_client
                .GetService()
                .map_err(|e| MediaError::Unsupported(format!("IAudioRenderClient failed: {e}")))?;
            let audio_clock: Option<IAudioClock> = audio_client.GetService().ok();
            let clock_freq = audio_clock
                .as_ref()
                .and_then(|c| c.GetFrequency().ok())
                .unwrap_or(0);

            Ok(Self {
                audio_client,
                render_client,
                audio_clock,
                clock_freq,
                buffer_frames,
                channels,
                base_time_secs: 0.0,
                volume: 1.0,
                muted: false,
                playing: false,
            })
        }
    }
}

#[cfg(windows)]
impl Drop for WasapiAudioSink {
    fn drop(&mut self) {
        // SAFETY: Stops shared-mode audio stream cleanly on drop.
        unsafe {
            let _ = self.audio_client.Stop();
        }
    }
}

#[cfg(windows)]
impl AudioSink for WasapiAudioSink {
    fn backend_name(&self) -> &'static str {
        "wasapi-shared"
    }

    fn write_pcm(&mut self, buf: &AudioPcmBuffer) -> Result<usize, MediaError> {
        // SAFETY: Checks available padding frames in WASAPI ring buffer, writes bounded float samples,
        // and releases buffer cleanly.
        unsafe {
            let padding = self
                .audio_client
                .GetCurrentPadding()
                .unwrap_or(self.buffer_frames);
            let avail = self.buffer_frames.saturating_sub(padding) as usize;
            let to_write = avail.min(buf.frame_count());
            if to_write == 0 {
                return Ok(0);
            }
            let ptr = self
                .render_client
                .GetBuffer(to_write as u32)
                .map_err(|e| MediaError::Unsupported(format!("WASAPI GetBuffer failed: {e}")))?;
            let gain = if self.muted { 0.0 } else { self.volume as f32 };
            let out_ch = usize::from(self.channels);
            let in_ch = usize::from(buf.channels.max(1));
            let dst_bytes = std::slice::from_raw_parts_mut(ptr, to_write * out_ch * 4);
            for frame_idx in 0..to_write {
                for ch_idx in 0..out_ch {
                    let src_c = ch_idx.min(in_ch - 1);
                    let sample = buf
                        .samples
                        .get(frame_idx * in_ch + src_c)
                        .copied()
                        .unwrap_or(0.0);
                    let out_off = (frame_idx * out_ch + ch_idx) * 4;
                    dst_bytes[out_off..out_off + 4].copy_from_slice(&(sample * gain).to_ne_bytes());
                }
            }
            let _ = self.render_client.ReleaseBuffer(to_write as u32, 0);
            Ok(to_write)
        }
    }

    fn clock_secs(&self) -> f64 {
        if let Some(clock) = &self.audio_clock
            && self.clock_freq > 0
        {
            let mut pos = 0_u64;
            // SAFETY: Queries hardware-smoothed WASAPI playback position.
            if unsafe { clock.GetPosition(&raw mut pos, None) }.is_ok() {
                return self.base_time_secs + (pos as f64) / (self.clock_freq as f64);
            }
        }
        self.base_time_secs
    }

    fn advance_clock(&mut self, delta_secs: f64) {
        if self.playing && delta_secs > 0.0 && self.clock_freq == 0 {
            self.base_time_secs += delta_secs;
        }
    }

    fn set_volume(&mut self, volume: f64) {
        self.volume = volume.clamp(0.0, 1.0);
    }

    fn set_muted(&mut self, muted: bool) {
        self.muted = muted;
    }

    fn play(&mut self) {
        if !self.playing {
            self.playing = true;
            // SAFETY: Starts shared-mode WASAPI render stream.
            unsafe {
                let _ = self.audio_client.Start();
            }
        }
    }

    fn pause(&mut self) {
        if self.playing {
            self.playing = false;
            // SAFETY: Pauses shared-mode WASAPI render stream.
            unsafe {
                let _ = self.audio_client.Stop();
            }
        }
    }

    fn flush(&mut self, new_time_secs: f64) {
        // SAFETY: Stops and resets WASAPI buffers on seek so stale audio never plays.
        unsafe {
            let _ = self.audio_client.Stop();
            let _ = self.audio_client.Reset();
            if self.playing {
                let _ = self.audio_client.Start();
            }
        }
        self.base_time_secs = new_time_secs.max(0.0);
    }
}

/// Opens the best available audio sink: WASAPI shared mode on Windows (when `prefer_hardware`
/// is true and an audio endpoint exists) or deterministic `CaptureAudioSink` fallback.
#[must_use]
pub fn open_audio_sink(prefer_hardware: bool) -> Box<dyn AudioSink> {
    #[cfg(windows)]
    if prefer_hardware && let Ok(wasapi) = WasapiAudioSink::try_open_default() {
        return Box::new(wasapi);
    }
    let _ = prefer_hardware;
    Box::new(CaptureAudioSink::new())
}

/// Audio-Master A/V Synchronizer coordinating a `VideoDecoder`, decoded video frame queue,
/// and authoritative `AudioSink` clock.
pub struct AvSyncController {
    decoder: Box<dyn VideoDecoder>,
    audio: Box<dyn AudioSink>,
    video_queue: VecDeque<DecodedVideoFrame>,
    pub drop_threshold_secs: f64,
    pub dropped_frames: u64,
    pub presented_frames: u64,
}

impl AvSyncController {
    #[must_use]
    pub fn new(decoder: Box<dyn VideoDecoder>, audio: Box<dyn AudioSink>) -> Self {
        Self {
            decoder,
            audio,
            video_queue: VecDeque::new(),
            drop_threshold_secs: DEFAULT_AV_DROP_THRESHOLD_SECS,
            dropped_frames: 0,
            presented_frames: 0,
        }
    }

    /// Decodes a compressed video `sample` and enqueues the output frame sorted by PTS.
    pub fn push_video_sample(&mut self, sample: &MediaSample) -> Result<bool, MediaError> {
        let Some(frame) = self.decoder.decode(sample)? else {
            return Ok(false);
        };
        let insert_idx = self
            .video_queue
            .iter()
            .position(|f| f.pts > frame.pts)
            .unwrap_or(self.video_queue.len());
        self.video_queue.insert(insert_idx, frame);
        Ok(true)
    }

    pub fn push_audio_pcm(&mut self, buf: &AudioPcmBuffer) -> Result<usize, MediaError> {
        self.audio.write_pcm(buf)
    }

    #[must_use]
    pub fn audio_clock_secs(&self) -> f64 {
        self.audio.clock_secs()
    }

    pub fn advance_audio_clock(&mut self, delta_secs: f64) {
        self.audio.advance_clock(delta_secs);
    }

    pub fn play(&mut self) {
        self.audio.play();
    }

    pub fn pause(&mut self) {
        self.audio.pause();
    }

    pub fn set_volume(&mut self, volume: f64) {
        self.audio.set_volume(volume);
    }

    pub fn set_muted(&mut self, muted: bool) {
        self.audio.set_muted(muted);
    }

    #[must_use]
    pub fn queued_video_frames(&self) -> usize {
        self.video_queue.len()
    }

    /// Flushes decoder, pending video frames, and audio sink immediately on seek.
    pub fn flush_on_seek(&mut self, target_secs: f64) {
        self.decoder.flush();
        self.video_queue.clear();
        self.audio.flush(target_secs);
    }

    /// Selects the video frame aligned to the authoritative audio-master clock:
    /// - Drops frames that fell behind `audio_clock - drop_threshold_secs` (when a newer frame exists)
    /// - Presents the latest frame whose `pts <= audio_clock + early_lead`
    /// - Holds future frames until the audio clock advances to them
    pub fn pop_due_video_frame(&mut self) -> Option<DecodedVideoFrame> {
        let clock = self.audio.clock_secs();
        let mut chosen: Option<DecodedVideoFrame> = None;

        while let Some(front) = self.video_queue.front() {
            if front.pts > clock + DEFAULT_AV_EARLY_LEAD_SECS {
                break; // Future frame — wait for audio clock
            }
            let Some(frame) = self.video_queue.pop_front() else {
                break;
            };
            let is_late = frame.pts + frame.duration < clock - self.drop_threshold_secs;
            if let Some(prev) = chosen.replace(frame) {
                // Superseded by a more recent due frame -> previous frame was late/dropped
                let _ = prev;
                self.dropped_frames += 1;
            } else if is_late
                && self
                    .video_queue
                    .front()
                    .is_some_and(|n| n.pts <= clock + DEFAULT_AV_EARLY_LEAD_SECS)
            {
                // Drop this late frame immediately since a newer due frame is already queued
                chosen = None;
                self.dropped_frames += 1;
            }
        }

        if chosen.is_some() {
            self.presented_frames += 1;
        }
        chosen
    }
}
