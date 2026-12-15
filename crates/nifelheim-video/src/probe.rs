//! Media probe with the system `ffprobe` (`VID-01`): duration, frame rate and audio streams of
//! a video, and a clear refusal of containers and codecs the export cannot carry.
//!
//! MP4 and MOV are accepted (MUSS). MKV and WebM are accepted when the video codec can be
//! copied into the MP4 export; any other codec is `codec_unsupported`, any other container
//! `container_unsupported`. The check follows the export, not a wish list: video is copied,
//! never re-encoded.

use std::{
    io::{ErrorKind, Read},
    path::Path,
    process::{Command, Stdio},
};

use nifelheim_transcribe::FrameRate;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{VideoError, codes};

/// Video codecs the MP4 export can copy without re-encoding.
pub const COPYABLE_VIDEO_CODECS: &[&str] = &["h264", "hevc", "av1", "vp9", "mpeg4"];

/// Output of `ffprobe` is read up to this size.
const MAX_PROBE_BYTES: u64 = 4 << 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Container {
    Mp4,
    Mov,
    Matroska,
    Webm,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VideoStreamInfo {
    pub codec: String,
    pub width: u32,
    pub height: u32,
    pub frame_rate: Option<FrameRate>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioStreamInfo {
    /// Index among the audio streams (0 = first), as `-map 0:a:N` expects.
    pub index: u32,
    pub codec: String,
    pub channels: u32,
    pub sample_rate: u32,
    pub language: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaInfo {
    pub container: Container,
    pub duration_ms: u64,
    pub video: VideoStreamInfo,
    pub audio: Vec<AudioStreamInfo>,
    pub subtitle_streams: u32,
    /// Whether the video stream can be copied into an MP4.
    pub copy_to_mp4: bool,
}

/// Whether `ffprobe` can be started.
pub fn ffprobe_available() -> bool {
    Command::new("ffprobe")
        .arg("-version")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// Probes the video at `path`.
pub fn probe(path: &Path) -> Result<MediaInfo, VideoError> {
    let abs = std::path::absolute(path).map_err(|_| VideoError::invalid(codes::MEDIA_MISSING))?;
    if !abs.is_file() {
        return Err(VideoError::invalid(codes::MEDIA_MISSING));
    }
    let mut child = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-show_format",
            "-show_streams",
            "-of",
            "json",
        ])
        .arg(&abs)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| match e.kind() {
            ErrorKind::NotFound => VideoError::failure(codes::BINARY_MISSING),
            _ => VideoError::failure(codes::IO_ERROR),
        })?;
    let mut out = Vec::new();
    child
        .stdout
        .take()
        .expect("piped stdout")
        .take(MAX_PROBE_BYTES)
        .read_to_end(&mut out)?;
    if !child.wait()?.success() {
        return Err(VideoError::invalid(codes::MEDIA_UNREADABLE));
    }
    parse_probe(&out, abs.extension().and_then(|e| e.to_str()))
}

fn field<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key)?.as_str()
}

fn number(v: &Value, key: &str) -> u32 {
    v.get(key)
        .and_then(|x| {
            x.as_u64()
                .or_else(|| x.as_str().and_then(|s| s.parse().ok()))
        })
        .and_then(|n| u32::try_from(n).ok())
        .unwrap_or(0)
}

fn frame_rate(s: &str) -> Option<FrameRate> {
    let (n, d) = s.split_once('/')?;
    FrameRate::new(n.parse().ok()?, d.parse().ok()?).ok()
}

/// Reads the JSON of `ffprobe -show_format -show_streams`. `extension` tells MKV from WebM and
/// MP4 from MOV where the container does not.
pub fn parse_probe(json: &[u8], extension: Option<&str>) -> Result<MediaInfo, VideoError> {
    let v: Value =
        serde_json::from_slice(json).map_err(|_| VideoError::invalid(codes::MEDIA_UNREADABLE))?;
    let format = v
        .get("format")
        .ok_or(VideoError::invalid(codes::MEDIA_UNREADABLE))?;
    let names = field(format, "format_name").unwrap_or_default();
    let ext = extension.map(str::to_ascii_lowercase);
    let container = if names.contains("matroska") || names.contains("webm") {
        if ext.as_deref() == Some("webm") {
            Container::Webm
        } else {
            Container::Matroska
        }
    } else if names.contains("mp4") || names.contains("mov") {
        let brand = format
            .get("tags")
            .and_then(|t| field(t, "major_brand"))
            .map(str::trim);
        if ext.as_deref() == Some("mov") || brand == Some("qt") {
            Container::Mov
        } else {
            Container::Mp4
        }
    } else {
        return Err(VideoError::invalid(codes::CONTAINER_UNSUPPORTED));
    };
    let streams = v
        .get("streams")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    let video = streams
        .iter()
        .find(|s| {
            field(s, "codec_type") == Some("video")
                && s.pointer("/disposition/attached_pic")
                    .and_then(Value::as_u64)
                    != Some(1)
        })
        .ok_or(VideoError::invalid(codes::NO_VIDEO_STREAM))?;
    let codec = field(video, "codec_name").unwrap_or("unknown").to_owned();
    let copy_to_mp4 = COPYABLE_VIDEO_CODECS.contains(&codec.as_str());
    if matches!(container, Container::Matroska | Container::Webm) && !copy_to_mp4 {
        return Err(VideoError::invalid(codes::CODEC_UNSUPPORTED));
    }
    let seconds = field(format, "duration")
        .or_else(|| field(video, "duration"))
        .and_then(|d| d.parse::<f64>().ok())
        .filter(|d| d.is_finite() && *d > 0.0)
        .ok_or(VideoError::invalid(codes::DURATION_UNKNOWN))?;
    let rate = field(video, "avg_frame_rate")
        .and_then(frame_rate)
        .or_else(|| field(video, "r_frame_rate").and_then(frame_rate));
    let audio = streams
        .iter()
        .filter(|s| field(s, "codec_type") == Some("audio"))
        .enumerate()
        .map(|(i, s)| AudioStreamInfo {
            index: u32::try_from(i).unwrap_or(u32::MAX),
            codec: field(s, "codec_name").unwrap_or("unknown").to_owned(),
            channels: number(s, "channels"),
            sample_rate: number(s, "sample_rate"),
            language: s
                .pointer("/tags/language")
                .and_then(Value::as_str)
                .map(str::to_owned),
        })
        .collect();
    Ok(MediaInfo {
        container,
        duration_ms: (seconds * 1000.0).round() as u64,
        video: VideoStreamInfo {
            codec,
            width: number(video, "width"),
            height: number(video, "height"),
            frame_rate: rate,
        },
        audio,
        subtitle_streams: streams
            .iter()
            .filter(|s| field(s, "codec_type") == Some("subtitle"))
            .count() as u32,
        copy_to_mp4,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn json(format: &str, brand: Option<&str>, vcodec: &str, extra: &str) -> Vec<u8> {
        let tags = brand.map_or(String::new(), |b| {
            format!(r#","tags":{{"major_brand":"{b}"}}"#)
        });
        format!(
            r#"{{"streams":[{{"codec_type":"video","codec_name":"{vcodec}","width":1920,"height":1080,
            "avg_frame_rate":"30000/1001"}}{extra}],"format":{{"format_name":"{format}","duration":"12.345"{tags}}}}}"#
        )
        .into_bytes()
    }

    const AUDIO: &str = r#",{"codec_type":"audio","codec_name":"aac","channels":2,"sample_rate":"48000","tags":{"language":"deu"}}"#;

    #[test]
    fn mp4_and_mov_are_told_apart_and_read() {
        let mp4 = parse_probe(
            &json("mov,mp4,m4a,3gp,3g2,mj2", Some("isom"), "h264", AUDIO),
            None,
        )
        .unwrap();
        assert_eq!(mp4.container, Container::Mp4);
        assert_eq!(mp4.duration_ms, 12_345);
        assert_eq!(mp4.video.frame_rate, FrameRate::new(30_000, 1_001).ok());
        assert_eq!(mp4.audio.len(), 1);
        assert_eq!(mp4.audio[0].language.as_deref(), Some("deu"));
        assert_eq!(mp4.audio[0].sample_rate, 48_000);
        assert!(mp4.copy_to_mp4);
        let mov = parse_probe(
            &json("mov,mp4,m4a,3gp,3g2,mj2", Some("qt  "), "h264", ""),
            None,
        )
        .unwrap();
        assert_eq!(mov.container, Container::Mov);
        assert!(mov.audio.is_empty());
        // A ProRes MOV is read, but flagged: the MP4 export cannot copy it.
        let prores = parse_probe(&json("mov,mp4", Some("qt  "), "prores", ""), None).unwrap();
        assert!(!prores.copy_to_mp4);
    }

    #[test]
    fn matroska_and_webm_need_a_copyable_codec() {
        let mkv = parse_probe(&json("matroska,webm", None, "h264", AUDIO), Some("mkv")).unwrap();
        assert_eq!(mkv.container, Container::Matroska);
        let webm = parse_probe(&json("matroska,webm", None, "vp9", AUDIO), Some("WEBM")).unwrap();
        assert_eq!(webm.container, Container::Webm);
        for codec in ["vp8", "theora", "ffv1"] {
            let e = parse_probe(&json("matroska,webm", None, codec, ""), Some("mkv")).unwrap_err();
            assert_eq!(e.code(), codes::CODEC_UNSUPPORTED, "{codec}");
        }
    }

    #[test]
    fn other_containers_and_broken_output_are_refused() {
        assert_eq!(
            parse_probe(&json("avi", None, "h264", ""), None)
                .unwrap_err()
                .code(),
            codes::CONTAINER_UNSUPPORTED
        );
        assert_eq!(
            parse_probe(b"not json", None).unwrap_err().code(),
            codes::MEDIA_UNREADABLE
        );
        let audio_only = br#"{"streams":[{"codec_type":"audio","codec_name":"aac"}],
            "format":{"format_name":"mov,mp4","duration":"1.0"}}"#;
        assert_eq!(
            parse_probe(audio_only, None).unwrap_err().code(),
            codes::NO_VIDEO_STREAM
        );
        let no_duration = br#"{"streams":[{"codec_type":"video","codec_name":"h264"}],
            "format":{"format_name":"mov,mp4"}}"#;
        assert_eq!(
            parse_probe(no_duration, None).unwrap_err().code(),
            codes::DURATION_UNKNOWN
        );
    }

    #[test]
    fn a_missing_file_is_named_without_its_path() {
        let e = probe(Path::new("/nonexistent/secret-name.mp4")).unwrap_err();
        assert_eq!(e.code(), codes::MEDIA_MISSING);
        assert!(!format!("{e} {e:?}").contains("secret"));
    }
}
