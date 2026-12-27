//! W3C WebVTT subtitle parser and cue timeline query engine.

use crate::types::MediaError;

/// One timed WebVTT caption cue.
#[derive(Debug, Clone, PartialEq)]
pub struct VttCue {
    pub id: Option<String>,
    pub start_secs: f64,
    pub end_secs: f64,
    pub settings: String,
    pub text: String,
}

/// Parsed WebVTT text track with ordered cues.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct WebVttTrack {
    pub cues: Vec<VttCue>,
}

impl WebVttTrack {
    /// Parses a WebVTT document (`WEBVTT` header, `NOTE` blocks, `HH:MM:SS.mmm` / `MM:SS.mmm` cues).
    pub fn parse(input: &str) -> Result<Self, MediaError> {
        let cleaned = input.strip_prefix('\u{FEFF}').unwrap_or(input);
        let normalized = cleaned.replace("\r\n", "\n").replace('\r', "\n");
        let mut blocks = normalized.split("\n\n");

        let first = blocks
            .next()
            .ok_or_else(|| MediaError::Subtitle(String::from("empty WebVTT input")))?
            .trim_start();
        if !first.starts_with("WEBVTT") {
            return Err(MediaError::Subtitle(String::from(
                "WebVTT stream must begin with `WEBVTT`",
            )));
        }

        let mut cues = Vec::new();
        for raw_block in blocks {
            let block = raw_block.trim();
            if block.is_empty()
                || block.starts_with("NOTE")
                || block.starts_with("STYLE")
                || block.starts_with("REGION")
            {
                continue;
            }

            let mut lines = block.lines();
            let Some(first_line) = lines.next() else {
                continue;
            };
            let (id, timing_line) = if first_line.contains("-->") {
                (None, first_line)
            } else {
                let Some(next_line) = lines.next() else {
                    continue;
                };
                (Some(first_line.trim().to_owned()), next_line)
            };

            let (start_secs, end_secs, settings) = parse_timing_line(timing_line)?;
            let text = lines.collect::<Vec<_>>().join("\n");
            cues.push(VttCue {
                id,
                start_secs,
                end_secs,
                settings,
                text,
            });
        }

        cues.sort_by(|a, b| a.start_secs.total_cmp(&b.start_secs));
        Ok(Self { cues })
    }

    /// Returns all cues active at `time_secs` (`start_secs <= time_secs < end_secs`).
    #[must_use]
    pub fn active_cues_at(&self, time_secs: f64) -> Vec<&VttCue> {
        self.cues
            .iter()
            .filter(|c| time_secs >= c.start_secs && time_secs < c.end_secs)
            .collect()
    }
}

fn parse_timing_line(line: &str) -> Result<(f64, f64, String), MediaError> {
    let Some((left, right)) = line.split_once("-->") else {
        return Err(MediaError::Subtitle(format!(
            "missing `-->` in WebVTT cue timing `{line}`"
        )));
    };
    let start = parse_vtt_timestamp(left.trim())?;
    let mut right_parts = right.trim().splitn(2, char::is_whitespace);
    let end_tok = right_parts.next().unwrap_or("");
    let end = parse_vtt_timestamp(end_tok)?;
    let settings = right_parts.next().unwrap_or("").trim().to_owned();
    if end < start {
        return Err(MediaError::Subtitle(String::from(
            "WebVTT cue end timestamp precedes start",
        )));
    }
    Ok((start, end, settings))
}

fn parse_vtt_timestamp(tok: &str) -> Result<f64, MediaError> {
    let parts: Vec<&str> = tok.split(':').collect();
    let (hours, minutes, sec_part) = match parts.as_slice() {
        [m, s] => (0_u64, parse_u64(m)?, *s),
        [h, m, s] => (parse_u64(h)?, parse_u64(m)?, *s),
        _ => {
            return Err(MediaError::Subtitle(format!(
                "invalid WebVTT timestamp `{tok}`"
            )));
        }
    };
    let (sec_str, ms_str) = sec_part.split_once('.').ok_or_else(|| {
        MediaError::Subtitle(format!("missing milliseconds in WebVTT timestamp `{tok}`"))
    })?;
    let secs = parse_u64(sec_str)?;
    let ms = parse_u64(ms_str)?;
    if minutes >= 60 || secs >= 60 || ms >= 1000 {
        return Err(MediaError::Subtitle(format!(
            "out-of-range WebVTT timestamp `{tok}`"
        )));
    }
    Ok((hours * 3600 + minutes * 60 + secs) as f64 + (ms as f64) / 1000.0)
}

fn parse_u64(s: &str) -> Result<u64, MediaError> {
    s.parse::<u64>()
        .map_err(|_| MediaError::Subtitle(format!("invalid numeric component `{s}`")))
}
