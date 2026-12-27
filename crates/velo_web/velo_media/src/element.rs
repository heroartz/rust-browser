//! WHATWG `HTMLMediaElement` playback state machine: `readyState`, `networkState`,
//! `play`/`pause`/`seek`, `currentTime`, `duration`, `buffered`/`seekable` `TimeRanges`,
//! `volume`/`muted`/`playbackRate`, subtitle tracks, EME `MediaKeys`, and event queue.

use crate::eme::{InitDataType, MediaKeys};
use crate::mse::{MediaObjectUrlRegistry, MediaSource, MediaSourceReadyState};
use crate::types::{MediaError, MediaSample, TimeRanges};
use crate::webvtt::{VttCue, WebVttTrack};
use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

/// HTML5 `HTMLMediaElement.readyState` constants (`0..=4`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u8)]
pub enum ReadyState {
    HaveNothing = 0,
    HaveMetadata = 1,
    HaveCurrentData = 2,
    HaveFutureData = 3,
    HaveEnoughData = 4,
}

/// HTML5 `HTMLMediaElement.networkState` constants (`0..=3`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum NetworkState {
    Empty = 0,
    Idle = 1,
    Loading = 2,
    NoSource = 3,
}

/// Ordered HTML5 media element events delivered to script listeners.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MediaEvent {
    LoadedMetadata,
    LoadedData,
    CanPlay,
    Playing,
    Pause,
    Waiting,
    Seeking,
    Seeked,
    TimeUpdate,
    Ended,
    Encrypted {
        init_data_type: InitDataType,
        init_data: Vec<u8>,
    },
    Error(String),
}

/// Stateful HTML5 `<video>` / `<audio>` playback controller.
#[derive(Debug)]
pub struct HtmlMediaElement {
    pub ready_state: ReadyState,
    pub network_state: NetworkState,
    pub paused: bool,
    pub ended: bool,
    pub seeking: bool,
    pub current_time: f64,
    pub duration: f64,
    pub volume: f64,
    pub muted: bool,
    pub playback_rate: f64,
    pub src: String,
    media_source: Option<Rc<RefCell<MediaSource>>>,
    media_keys: Option<Rc<RefCell<MediaKeys>>>,
    text_tracks: Vec<WebVttTrack>,
    events: VecDeque<MediaEvent>,
    waiting_for_data: bool,
}

impl Default for HtmlMediaElement {
    fn default() -> Self {
        Self::new()
    }
}

impl HtmlMediaElement {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            ready_state: ReadyState::HaveNothing,
            network_state: NetworkState::Empty,
            paused: true,
            ended: false,
            seeking: false,
            current_time: 0.0,
            duration: f64::NAN,
            volume: 1.0,
            muted: false,
            playback_rate: 1.0,
            src: String::new(),
            media_source: None,
            media_keys: None,
            text_tracks: Vec::new(),
            events: VecDeque::new(),
            waiting_for_data: false,
        }
    }

    /// Attaches a `MediaSource` via its `URL.createObjectURL` blob URL.
    pub fn set_src_from_registry(
        &mut self,
        url: &str,
        registry: &MediaObjectUrlRegistry,
    ) -> Result<(), MediaError> {
        let Some(ms) = registry.resolve(url) else {
            self.network_state = NetworkState::NoSource;
            self.events
                .push_back(MediaEvent::Error(format!("unregistered media URL `{url}`")));
            return Err(MediaError::InvalidState(format!(
                "unknown MediaSource URL `{url}`"
            )));
        };
        url.clone_into(&mut self.src);
        self.attach_media_source(ms);
        Ok(())
    }

    /// Directly binds a `MediaSource` to this element and opens it.
    pub fn attach_media_source(&mut self, source: Rc<RefCell<MediaSource>>) {
        source.borrow_mut().open();
        self.media_source = Some(source);
        self.network_state = NetworkState::Loading;
        self.ready_state = ReadyState::HaveNothing;
        self.ended = false;
        self.current_time = 0.0;
    }

    pub fn set_media_keys(&mut self, keys: Option<Rc<RefCell<MediaKeys>>>) {
        self.media_keys = keys;
    }

    #[must_use]
    pub fn media_keys(&self) -> Option<Rc<RefCell<MediaKeys>>> {
        self.media_keys.clone()
    }

    pub fn add_text_track(&mut self, track: WebVttTrack) {
        self.text_tracks.push(track);
    }

    #[must_use]
    pub fn active_cues(&self) -> Vec<&VttCue> {
        let mut out = Vec::new();
        for t in &self.text_tracks {
            out.extend(t.active_cues_at(self.current_time));
        }
        out
    }

    pub fn set_volume(&mut self, volume: f64) -> Result<(), MediaError> {
        if !(0.0..=1.0).contains(&volume) {
            return Err(MediaError::InvalidState(String::from(
                "volume must be within [0.0, 1.0]",
            )));
        }
        self.volume = volume;
        Ok(())
    }

    pub const fn set_muted(&mut self, muted: bool) {
        self.muted = muted;
    }

    pub fn set_playback_rate(&mut self, rate: f64) -> Result<(), MediaError> {
        if !rate.is_finite() || rate < 0.0 {
            return Err(MediaError::InvalidState(String::from(
                "invalid playbackRate",
            )));
        }
        self.playback_rate = rate;
        Ok(())
    }

    #[must_use]
    pub fn buffered(&self) -> TimeRanges {
        self.media_source
            .as_ref()
            .map_or_else(TimeRanges::new, |ms| ms.borrow().buffered())
    }

    #[must_use]
    pub fn seekable(&self) -> TimeRanges {
        if self.duration.is_finite() && self.duration > 0.0 {
            let mut tr = TimeRanges::new();
            tr.insert(0.0, self.duration);
            tr
        } else {
            self.buffered()
        }
    }

    /// Synchronizes element `readyState`, `duration`, and `encrypted` events after `SourceBuffer.appendBuffer`.
    pub fn sync_from_media_source(&mut self) {
        let Some(ms_rc) = self.media_source.clone() else {
            return;
        };

        let (has_init, init_dur, ms_dur, ms_ended, buffered, pssh_list) = {
            let mut ms = ms_rc.borrow_mut();
            let has_init = ms.source_buffers.iter().any(|sb| sb.init_segment.is_some());
            let init_dur = ms
                .source_buffers
                .iter()
                .filter_map(|sb| sb.init_segment.as_ref().and_then(|i| i.duration_secs))
                .reduce(f64::max);
            let mut pssh_all = Vec::new();
            for sb in &mut ms.source_buffers {
                pssh_all.extend(sb.drain_pssh());
            }
            (
                has_init,
                init_dur,
                ms.duration,
                ms.ready_state == MediaSourceReadyState::Ended,
                ms.buffered(),
                pssh_all,
            )
        };

        for pssh in pssh_list {
            self.events.push_back(MediaEvent::Encrypted {
                init_data_type: InitDataType::Cenc,
                init_data: pssh.raw_box,
            });
        }

        if ms_dur.is_finite() {
            self.duration = ms_dur;
        } else if let Some(d) = init_dur {
            self.duration = d;
        } else if let Some(max_end) = buffered.max_end()
            && !self.duration.is_finite()
        {
            self.duration = max_end;
        }

        if ms_ended {
            self.network_state = NetworkState::Idle;
        }

        let prev = self.ready_state;
        let new_state = if !has_init {
            ReadyState::HaveNothing
        } else if !buffered.contains(self.current_time) {
            ReadyState::HaveMetadata
        } else {
            let ahead = buffered.buffered_ahead(self.current_time);
            if ahead >= 0.5 || ms_ended {
                ReadyState::HaveEnoughData
            } else if ahead > 0.05 {
                ReadyState::HaveFutureData
            } else {
                ReadyState::HaveCurrentData
            }
        };

        self.ready_state = new_state;
        if prev < ReadyState::HaveMetadata && new_state >= ReadyState::HaveMetadata {
            self.events.push_back(MediaEvent::LoadedMetadata);
        }
        if prev < ReadyState::HaveCurrentData && new_state >= ReadyState::HaveCurrentData {
            self.events.push_back(MediaEvent::LoadedData);
        }
        if prev < ReadyState::HaveFutureData && new_state >= ReadyState::HaveFutureData {
            self.events.push_back(MediaEvent::CanPlay);
        }

        if self.seeking && new_state >= ReadyState::HaveCurrentData {
            self.seeking = false;
            self.events.push_back(MediaEvent::Seeked);
        }

        if !self.paused && self.waiting_for_data && new_state >= ReadyState::HaveFutureData {
            self.waiting_for_data = false;
            self.events.push_back(MediaEvent::Playing);
        }
    }

    pub fn play(&mut self) -> Result<(), MediaError> {
        self.sync_from_media_source();
        if self.ended {
            self.current_time = 0.0;
            self.ended = false;
        }
        self.paused = false;
        if self.ready_state >= ReadyState::HaveFutureData {
            self.waiting_for_data = false;
            self.events.push_back(MediaEvent::Playing);
        } else {
            self.waiting_for_data = true;
            self.events.push_back(MediaEvent::Waiting);
        }
        Ok(())
    }

    pub fn pause(&mut self) {
        if !self.paused {
            self.paused = true;
            self.waiting_for_data = false;
            self.events.push_back(MediaEvent::Pause);
        }
    }

    /// Seeks to `target_secs`, emitting `Seeking` (and `Seeked` immediately when buffered).
    pub fn seek(&mut self, target_secs: f64) -> Result<(), MediaError> {
        if !target_secs.is_finite() {
            return Err(MediaError::InvalidState(String::from(
                "non-finite seek time",
            )));
        }
        let clamped = if self.duration.is_finite() {
            target_secs.clamp(0.0, self.duration)
        } else {
            target_secs.max(0.0)
        };
        self.current_time = clamped;
        self.ended = false;
        self.seeking = true;
        self.events.push_back(MediaEvent::Seeking);

        let is_buffered = self.buffered().contains(clamped);
        if is_buffered {
            self.seeking = false;
            self.events.push_back(MediaEvent::Seeked);
            self.sync_from_media_source();
        } else {
            self.ready_state = self.ready_state.min(ReadyState::HaveMetadata);
            if !self.paused {
                self.waiting_for_data = true;
                self.events.push_back(MediaEvent::Waiting);
            }
        }
        Ok(())
    }

    /// Advances media playback clock by `delta_secs * playback_rate`, triggers MSE ring-buffer
    /// eviction, and emits `TimeUpdate`, `Waiting`, or `Ended`.
    pub fn advance(&mut self, delta_secs: f64) {
        if self.paused || self.ended || delta_secs <= 0.0 {
            return;
        }
        let step = delta_secs * self.playback_rate;
        let next_time = self.current_time + step;
        let buffered = self.buffered();

        let ms_ended = self
            .media_source
            .as_ref()
            .is_some_and(|ms| ms.borrow().ready_state == MediaSourceReadyState::Ended);

        if self.duration.is_finite() && ms_ended && next_time >= self.duration {
            self.current_time = self.duration;
            self.ended = true;
            self.paused = true;
            self.events.push_back(MediaEvent::TimeUpdate);
            self.events.push_back(MediaEvent::Ended);
            return;
        }

        if buffered.contains(next_time) {
            self.current_time = next_time;
            if self.waiting_for_data {
                self.waiting_for_data = false;
                self.events.push_back(MediaEvent::Playing);
            }
            self.events.push_back(MediaEvent::TimeUpdate);
            if let Some(ms) = &self.media_source {
                let _ = ms.borrow_mut().evict_all(self.current_time);
            }
        } else if !self.waiting_for_data {
            self.waiting_for_data = true;
            self.ready_state = self.ready_state.min(ReadyState::HaveCurrentData);
            self.events.push_back(MediaEvent::Waiting);
        }
    }

    /// Returns a cloned sample at `current_time` from source buffer `sb_index`, decrypting via
    /// attached `MediaKeys` if the sample carries encryption metadata (`key_id` + `iv`).
    pub fn current_sample(&self, sb_index: usize) -> Result<Option<MediaSample>, MediaError> {
        let Some(ms_rc) = &self.media_source else {
            return Ok(None);
        };
        let sample = {
            let ms = ms_rc.borrow();
            ms.source_buffers
                .get(sb_index)
                .and_then(|sb| sb.sample_at(self.current_time))
                .cloned()
        };
        let Some(mut s) = sample else {
            return Ok(None);
        };
        if let (Some(kid), Some(iv)) = (s.key_id, s.iv) {
            let keys_rc = self.media_keys.as_ref().ok_or_else(|| {
                MediaError::Eme(String::from("encrypted sample but no MediaKeys attached"))
            })?;
            s.data = keys_rc.borrow().decrypt_sample(&kid, &iv, &s.data)?;
        }
        Ok(Some(s))
    }

    pub fn drain_events(&mut self) -> Vec<MediaEvent> {
        self.events.drain(..).collect()
    }
}
