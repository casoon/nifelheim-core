//! Audio for video through the system `ffmpeg` (ADR 0013): pitch-preserving tempo
//! change of a speech segment, and muxing speech tracks and subtitles into an MP4 (the original
//! sound of the video is never part of the output). Like the other exports it needs the program, not a
//! linked library; without it the error is `EncoderMissing`.

use std::{ffi::OsString, fs, io::Write, path::Path};

use crate::{
    AudioBuffer, AudioError, decode_wav, encode_wav,
    export::{args, iso639_2, parent_of, publish, run_ffmpeg},
};

/// Tempo range of ffmpeg's `atempo` filter in a single stage (permille of normal speed).
pub const TEMPO_MIN_PERMILLE: u32 = 500;
pub const TEMPO_MAX_PERMILLE: u32 = 2000;

/// Gains outside this range are refused (dB).
pub const GAIN_MIN_DB: f64 = -60.0;
pub const GAIN_MAX_DB: f64 = 12.0;

/// Changes the speed of `buffer` without changing its pitch. `tempo_permille` 1000 returns the
/// input unchanged; 1150 is 15 % faster (and shorter).
pub fn time_stretch(buffer: &AudioBuffer, tempo_permille: u32) -> Result<AudioBuffer, AudioError> {
    if !(TEMPO_MIN_PERMILLE..=TEMPO_MAX_PERMILLE).contains(&tempo_permille) {
        return Err(AudioError::Invalid("tempo"));
    }
    if tempo_permille == 1000 {
        return Ok(buffer.clone());
    }
    let wav = encode_wav(buffer)?;
    let dir = tempfile::tempdir()?;
    let out = dir.path().join("stretched.wav");
    let mut a = args([
        "-nostdin",
        "-loglevel",
        "error",
        "-f",
        "wav",
        "-i",
        "pipe:0",
        "-filter:a",
    ]);
    a.push(format!("atempo={:.6}", f64::from(tempo_permille) / 1000.0).into());
    a.extend(args(["-c:a", "pcm_s16le", "-f", "wav", "-y"]));
    a.push(out.clone().into_os_string());
    run_ffmpeg(&a, Some(&wav))?;
    decode_wav(&fs::read(out)?)
}

#[derive(Debug, Clone, Copy)]
pub struct SubtitleInput<'a> {
    /// SRT file; stored as a `mov_text` track.
    pub srt: &'a Path,
    /// Language code of the track (`de`, `en`).
    pub language: &'a str,
}

/// One speaker track of a multi-language MP4 (`DUB-04`).
#[derive(Debug, Clone, Copy)]
pub struct SpeechTrack<'a> {
    /// The speaker track (WAV) on the time base of the video.
    pub speech: &'a Path,
    /// Language tag of the track (`de`, `en`, `pt-BR`).
    pub language: &'a str,
    /// Name shown by players (stored as the handler name of the track); at most 200 characters, no control characters.
    pub title: Option<&'a str>,
    pub speaker_gain_db: f64,
}

/// An MP4 with several speaker tracks (one per language) that share the video, and one
/// subtitle track per entry of `subtitles`. The first speaker track is the default one.
pub struct MultiMuxSpec<'a> {
    pub video: &'a Path,
    pub tracks: Vec<SpeechTrack<'a>>,
    pub subtitles: Vec<SubtitleInput<'a>>,
    /// The output ends here: the duration of the video.
    pub duration_ms: u64,
}

fn check_title(t: &str) -> Result<(), AudioError> {
    if !t.is_empty() && t.chars().count() <= 200 && !t.chars().any(char::is_control) {
        Ok(())
    } else {
        Err(AudioError::Invalid("title"))
    }
}

pub struct MuxSpec<'a> {
    pub video: &'a Path,
    /// The speaker track (WAV) on the time base of the video.
    pub speech: &'a Path,
    /// Gain of the speaker track.
    pub speaker_gain_db: f64,
    pub subtitles: Vec<SubtitleInput<'a>>,
    /// Language of the audio track.
    pub audio_language: Option<&'a str>,
    /// The output ends here: the duration of the video.
    pub duration_ms: u64,
}

fn check_gain(db: f64) -> Result<(), AudioError> {
    if db.is_finite() && (GAIN_MIN_DB..=GAIN_MAX_DB).contains(&db) {
        Ok(())
    } else {
        Err(AudioError::Invalid("gain"))
    }
}

fn check_language(lang: &str) -> Result<(), AudioError> {
    if (2..=16).contains(&lang.len())
        && lang.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        Ok(())
    } else {
        Err(AudioError::Invalid("language"))
    }
}

/// Muxes the video stream (copied, not re-encoded), the speaker track and subtitles into an MP4.
/// The original audio of the video is dropped. The result ends at `duration_ms`. Written to a
/// staged file and renamed, so a failed run leaves nothing at `target`.
pub fn mux_mp4(spec: &MuxSpec<'_>, target: &Path) -> Result<(), AudioError> {
    check_gain(spec.speaker_gain_db)?;
    if let Some(l) = spec.audio_language {
        check_language(l)?;
    }
    // A track without a language is written without a tag; the shared code wants a tag.
    mux(
        spec.video,
        &[(spec.speech, spec.audio_language, None, spec.speaker_gain_db)],
        &spec.subtitles,
        spec.duration_ms,
        target,
    )
}

/// Like [`mux_mp4`] with one speaker track per language, each tagged with its language and
/// title, the first one marked as default. A track and a subtitle track of the same language
/// share the tag, so players pair them.
pub fn mux_mp4_multi(spec: &MultiMuxSpec<'_>, target: &Path) -> Result<(), AudioError> {
    if spec.tracks.is_empty() {
        return Err(AudioError::Invalid("tracks"));
    }
    let mut tracks = Vec::with_capacity(spec.tracks.len());
    for t in &spec.tracks {
        check_gain(t.speaker_gain_db)?;
        check_language(t.language)?;
        if let Some(title) = t.title {
            check_title(title)?;
        }
        tracks.push((t.speech, Some(t.language), t.title, t.speaker_gain_db));
    }
    mux(
        spec.video,
        &tracks,
        &spec.subtitles,
        spec.duration_ms,
        target,
    )
}

type TrackArg<'a> = (&'a Path, Option<&'a str>, Option<&'a str>, f64);

fn mux(
    video: &Path,
    tracks: &[TrackArg<'_>],
    subtitles: &[SubtitleInput<'_>],
    duration_ms: u64,
    target: &Path,
) -> Result<(), AudioError> {
    subtitles
        .iter()
        .try_for_each(|s| check_language(s.language))?;
    if duration_ms == 0 {
        return Err(AudioError::Invalid("duration"));
    }
    let abs = |p: &Path| std::path::absolute(p).map(OsString::from);
    let mut a = args(["-nostdin", "-loglevel", "error", "-y", "-i"]);
    a.push(abs(video)?);
    for (speech, ..) in tracks {
        a.extend(args(["-i"]));
        a.push(abs(speech)?);
    }
    for s in subtitles {
        a.extend(args(["-i"]));
        a.push(abs(s.srt)?);
    }
    let n = tracks.len();
    let mut filter = String::new();
    for (i, (_, _, _, gain)) in tracks.iter().enumerate() {
        if i > 0 {
            filter.push(';');
        }
        if n == 1 {
            filter.push_str(&format!("[1:a]volume={gain:.3}dB[a]"));
        } else {
            filter.push_str(&format!("[{}:a]volume={gain:.3}dB[a{i}]", i + 1));
        }
    }
    a.extend(args(["-filter_complex"]));
    a.push(filter.into());
    a.extend(args(["-map", "0:v:0"]));
    for i in 0..n {
        a.extend(args(["-map"]));
        a.push(
            if n == 1 {
                "[a]".to_owned()
            } else {
                format!("[a{i}]")
            }
            .into(),
        );
    }
    for i in 0..subtitles.len() {
        a.extend(args(["-map"]));
        a.push(format!("{}:0", i + 1 + n).into());
    }
    // The native AAC encoder in FFmpeg 9.1 can stall at 192k on mono speech.
    a.extend(args(["-c:v", "copy", "-c:a", "aac", "-b:a", "128k"]));
    if !subtitles.is_empty() {
        a.extend(args(["-c:s", "mov_text"]));
    }
    for (i, (_, lang, title, _)) in tracks.iter().enumerate() {
        if let Some(l) = lang.and_then(iso639_2) {
            a.push(format!("-metadata:s:a:{i}").into());
            a.push(format!("language={l}").into());
        }
        if let Some(t) = title {
            a.push(format!("-metadata:s:a:{i}").into());
            // The MP4 muxer keeps no `title` per stream; the handler name is what players and
            // ffprobe show as the name of a track.
            a.push(format!("handler_name={t}").into());
        }
        if n > 1 {
            a.push(format!("-disposition:a:{i}").into());
            a.push(if i == 0 { "default" } else { "0" }.into());
        }
    }
    for (i, s) in subtitles.iter().enumerate() {
        if let Some(l) = iso639_2(s.language) {
            a.push(format!("-metadata:s:s:{i}").into());
            a.push(format!("language={l}").into());
        }
    }
    a.extend(args(["-t"]));
    a.push(format!("{:.3}", duration_ms as f64 / 1000.0).into());
    a.extend(args(["-movflags", "+faststart", "-f", "mp4"]));
    let mut staged = tempfile::NamedTempFile::new_in(parent_of(target))?;
    staged.flush()?;
    a.push(abs(staged.path())?);
    run_ffmpeg(&a, None)?;
    publish(staged, target)
}

#[cfg(test)]
mod tests {
    use std::process::{Command, Stdio};

    use super::*;
    use crate::{Samples, encoder_available};

    fn tone(rate: u32, ms: u64) -> AudioBuffer {
        let frames = u64::from(rate) * ms / 1000;
        AudioBuffer {
            sample_rate: rate,
            channels: 1,
            samples: Samples::Pcm16(
                (0..frames)
                    .map(|i| {
                        let t = i as f32 / rate as f32;
                        ((2.0 * std::f32::consts::PI * 220.0 * t).sin() * 8000.0) as i16
                    })
                    .collect(),
            ),
        }
    }

    /// Synthetic test video from ffmpeg's sources; never checked in.
    fn make_video(path: &Path, seconds: u32, with_audio: bool) {
        let mut c = Command::new("ffmpeg");
        c.args(["-nostdin", "-loglevel", "error", "-y", "-f", "lavfi", "-i"])
            .arg(format!("testsrc=duration={seconds}:size=160x120:rate=25"));
        if with_audio {
            c.args(["-f", "lavfi", "-i"])
                .arg(format!("sine=frequency=440:duration={seconds}"));
        }
        c.args(["-c:v", "libx264", "-pix_fmt", "yuv420p"]);
        if with_audio {
            c.args(["-c:a", "aac", "-shortest"]);
        }
        let ok = c
            .arg(path)
            .stdout(Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        assert!(ok, "ffmpeg could not make the test video");
    }

    fn probe(path: &Path) -> serde_json::Value {
        let out = Command::new("ffprobe")
            .args([
                "-v",
                "error",
                "-show_format",
                "-show_streams",
                "-of",
                "json",
            ])
            .arg(path)
            .output()
            .expect("ffprobe");
        serde_json::from_slice(&out.stdout).expect("ffprobe json")
    }

    fn streams_of(v: &serde_json::Value, kind: &str) -> Vec<serde_json::Value> {
        v["streams"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|s| s["codec_type"] == kind)
            .cloned()
            .collect()
    }

    fn duration(v: &serde_json::Value) -> f64 {
        v["format"]["duration"].as_str().unwrap().parse().unwrap()
    }

    #[test]
    fn gains_and_tempo_are_checked_without_ffmpeg() {
        assert!(check_gain(0.0).is_ok());
        assert!(check_gain(-61.0).is_err());
        assert!(check_gain(f64::NAN).is_err());
        assert!(matches!(
            time_stretch(&tone(8000, 100), 100),
            Err(AudioError::Invalid("tempo"))
        ));
        assert_eq!(
            time_stretch(&tone(8000, 100), 1000).unwrap(),
            tone(8000, 100)
        );
        let dir = tempfile::tempdir().unwrap();
        let spec = MuxSpec {
            video: &dir.path().join("v.mp4"),
            speech: &dir.path().join("s.wav"),
            speaker_gain_db: 99.0,
            subtitles: vec![],
            audio_language: None,
            duration_ms: 1000,
        };
        assert!(matches!(
            mux_mp4(&spec, &dir.path().join("o.mp4")),
            Err(AudioError::Invalid("gain"))
        ));
    }

    #[test]
    fn stretch_changes_the_length_by_the_tempo() {
        if !encoder_available() {
            return;
        }
        let out = time_stretch(&tone(24_000, 2000), 1250).unwrap();
        let ms = out.frames() * 1000 / u64::from(out.sample_rate);
        // 2000 ms at 1.25x is 1600 ms; the filter pads a few ms at the edges.
        assert!((1560..=1650).contains(&ms), "{ms}");
    }

    #[test]
    fn mux_keeps_video_adds_audio_and_subtitles_inside_the_duration() {
        if !encoder_available() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let video = dir.path().join("v.mp4");
        make_video(&video, 2, true);
        let speech = dir.path().join("speech.wav");
        fs::write(&speech, encode_wav(&tone(24_000, 2000)).unwrap()).unwrap();
        let srt = dir.path().join("s.srt");
        fs::write(&srt, "1\n00:00:00,200 --> 00:00:01,800\nHallo\n\n").unwrap();
        let out = dir.path().join("out.mp4");
        mux_mp4(
            &MuxSpec {
                video: &video,
                speech: &speech,
                speaker_gain_db: 0.0,
                subtitles: vec![SubtitleInput {
                    srt: &srt,
                    language: "de",
                }],
                audio_language: Some("de"),
                duration_ms: 2000,
            },
            &out,
        )
        .unwrap();
        let p = probe(&out);
        assert_eq!(streams_of(&p, "video").len(), 1);
        assert_eq!(streams_of(&p, "video")[0]["codec_name"], "h264");
        let audio = streams_of(&p, "audio");
        assert_eq!(audio.len(), 1);
        assert_eq!(audio[0]["tags"]["language"], "deu");
        assert_eq!(iso639_2("pt-BR"), Some("por"));
        assert_eq!(streams_of(&p, "subtitle").len(), 1);
        assert!((1.9..=2.1).contains(&duration(&p)), "{}", duration(&p));
    }

    #[test]
    fn the_original_sound_is_never_in_the_output() {
        if !encoder_available() {
            return;
        }
        // The video has a loud 440 Hz audio stream; the output holds exactly one audio stream
        // (the speaker track), and its level follows the speaker gain alone.
        let dir = tempfile::tempdir().unwrap();
        let video = dir.path().join("v.mp4");
        make_video(&video, 1, true);
        assert_eq!(streams_of(&probe(&video), "audio").len(), 1);
        let speech = dir.path().join("speech.wav");
        fs::write(&speech, encode_wav(&tone(24_000, 1000)).unwrap()).unwrap();
        let mean = |spk: f64| -> f64 {
            let out = dir.path().join(format!("o{spk}.mp4"));
            mux_mp4(
                &MuxSpec {
                    video: &video,
                    speech: &speech,
                    speaker_gain_db: spk,
                    subtitles: vec![],
                    audio_language: None,
                    duration_ms: 1000,
                },
                &out,
            )
            .unwrap();
            assert_eq!(streams_of(&probe(&out), "audio").len(), 1);
            let o = Command::new("ffmpeg")
                .args(["-nostdin", "-i"])
                .arg(&out)
                .args(["-af", "volumedetect", "-f", "null", "-"])
                .output()
                .unwrap();
            let log = String::from_utf8_lossy(&o.stderr).into_owned();
            let line = log.lines().find(|l| l.contains("mean_volume")).unwrap();
            line.split("mean_volume:")
                .nth(1)
                .unwrap()
                .trim()
                .trim_end_matches(" dB")
                .parse()
                .unwrap()
        };
        // A mixed-in original would keep the output loud at -60 dB speaker gain.
        let muted = mean(-60.0);
        let loud = mean(0.0);
        assert!(muted < loud - 30.0, "{muted} {loud}");
    }

    #[test]
    fn a_silent_video_gets_the_speaker_track_alone() {
        if !encoder_available() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let video = dir.path().join("silent.mp4");
        make_video(&video, 1, false);
        let speech = dir.path().join("speech.wav");
        fs::write(&speech, encode_wav(&tone(24_000, 1000)).unwrap()).unwrap();
        let out = dir.path().join("out.mp4");
        mux_mp4(
            &MuxSpec {
                video: &video,
                speech: &speech,
                speaker_gain_db: -3.0,
                subtitles: vec![],
                audio_language: None,
                duration_ms: 1000,
            },
            &out,
        )
        .unwrap();
        let p = probe(&out);
        assert_eq!(streams_of(&p, "audio").len(), 1);
        assert!((0.9..=1.1).contains(&duration(&p)));
    }

    #[test]
    fn several_speaker_tracks_carry_language_and_title_and_the_first_is_default() {
        if !encoder_available() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        for with_audio in [false, true] {
            let video = dir.path().join(format!("v{with_audio}.mp4"));
            make_video(&video, 2, with_audio);
            let de = dir.path().join("de.wav");
            let en = dir.path().join("en.wav");
            fs::write(&de, encode_wav(&tone(24_000, 2000)).unwrap()).unwrap();
            fs::write(&en, encode_wav(&tone(24_000, 1500)).unwrap()).unwrap();
            let srt_de = dir.path().join("de.srt");
            let srt_en = dir.path().join("en.srt");
            fs::write(&srt_de, "1\n00:00:00,200 --> 00:00:01,800\nHallo\n\n").unwrap();
            fs::write(&srt_en, "1\n00:00:00,200 --> 00:00:01,800\nHello\n\n").unwrap();
            let out = dir.path().join(format!("multi{with_audio}.mp4"));
            mux_mp4_multi(
                &MultiMuxSpec {
                    video: &video,
                    tracks: vec![
                        SpeechTrack {
                            speech: &de,
                            language: "de",
                            title: Some("Deutsch"),
                            speaker_gain_db: 0.0,
                        },
                        SpeechTrack {
                            speech: &en,
                            language: "en",
                            title: Some("English"),
                            speaker_gain_db: -3.0,
                        },
                    ],
                    subtitles: vec![
                        SubtitleInput {
                            srt: &srt_de,
                            language: "de",
                        },
                        SubtitleInput {
                            srt: &srt_en,
                            language: "en",
                        },
                    ],
                    duration_ms: 2000,
                },
                &out,
            )
            .unwrap();
            let p = probe(&out);
            assert_eq!(streams_of(&p, "video").len(), 1);
            let audio = streams_of(&p, "audio");
            assert_eq!(audio.len(), 2, "original dropped: {with_audio}");
            assert_eq!(audio[0]["tags"]["language"], "deu");
            assert_eq!(audio[1]["tags"]["language"], "eng");
            assert_eq!(audio[0]["tags"]["handler_name"], "Deutsch");
            assert_eq!(audio[1]["tags"]["handler_name"], "English");
            assert_eq!(audio[0]["disposition"]["default"], 1);
            assert_eq!(audio[1]["disposition"]["default"], 0);
            let subs = streams_of(&p, "subtitle");
            assert_eq!(subs.len(), 2);
            assert_eq!(subs[1]["tags"]["language"], "eng");
            assert!((1.9..=2.1).contains(&duration(&p)), "{}", duration(&p));
        }
    }

    #[test]
    fn multi_track_input_is_checked_without_ffmpeg() {
        let dir = tempfile::tempdir().unwrap();
        let wav = dir.path().join("s.wav");
        let track = |title| SpeechTrack {
            speech: &wav,
            language: "de",
            title,
            speaker_gain_db: 0.0,
        };
        fn spec<'a>(wav: &'a Path, tracks: Vec<SpeechTrack<'a>>) -> MultiMuxSpec<'a> {
            MultiMuxSpec {
                video: wav,
                tracks,
                subtitles: vec![],
                duration_ms: 1000,
            }
        }
        let out = dir.path().join("o.mp4");
        assert!(matches!(
            mux_mp4_multi(&spec(&wav, vec![]), &out),
            Err(AudioError::Invalid("tracks"))
        ));
        assert!(matches!(
            mux_mp4_multi(&spec(&wav, vec![track(Some("a\nb"))]), &out),
            Err(AudioError::Invalid("title"))
        ));
        assert!(matches!(
            mux_mp4_multi(&spec(&wav, vec![track(Some(""))]), &out),
            Err(AudioError::Invalid("title"))
        ));
    }
}
