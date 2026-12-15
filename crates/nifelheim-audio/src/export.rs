//! Export through the system `ffmpeg`: WAV (written here), MP3, M4A, FLAC, M4B with chapter
//! marks and cover, MP3 per chapter with tags (`AUD-01`, `AUD-02`, `AUD-04`; encoder choice in
//! ADR 0010). The encoder is a program, not a linked library: without it only WAV works and
//! the error `EncoderMissing` says so.

use std::{
    ffi::OsString,
    fs,
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use crate::{
    AudioBuffer, AudioError, encode_wav,
    mp4tags::{SeriesTags, embed_series_tags},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportProfile {
    Wav,
    Mp3,
    M4a,
    Flac,
}

impl ExportProfile {
    pub fn sample_rate(self, source_rate: u32) -> u32 {
        match self {
            Self::Wav | Self::Flac => source_rate,
            Self::Mp3 | Self::M4a => 48_000,
        }
    }

    pub fn from_path(path: &Path) -> Option<Self> {
        match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
            "wav" => Some(Self::Wav),
            "mp3" => Some(Self::Mp3),
            "m4a" => Some(Self::M4a),
            "flac" => Some(Self::Flac),
            _ => None,
        }
    }
}

/// Whether `ffmpeg` can be started.
pub fn encoder_available() -> bool {
    Command::new("ffmpeg")
        .arg("-version")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// The version of `ffmpeg` as its first `-version` line says (for example `ffmpeg version
/// 7.1.1 Copyright ...` reduced to `7.1.1`); `None` if it cannot be started or read.
pub fn encoder_version() -> Option<String> {
    let out = Command::new("ffmpeg")
        .arg("-version")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()
        .filter(|o| o.status.success())?;
    let text = String::from_utf8(out.stdout).ok()?;
    let line = text.lines().next()?;
    let version = line
        .strip_prefix("ffmpeg version ")?
        .split_whitespace()
        .next()?;
    Some(version.to_owned())
}

/// Publish a complete local audio export. FFmpeg needs a seekable output for M4A.
pub fn export_audio(
    buffer: &AudioBuffer,
    profile: ExportProfile,
    target: &Path,
) -> Result<(), AudioError> {
    let wav = encode_wav(buffer)?;
    let mut staged = tempfile::NamedTempFile::new_in(parent_of(target))?;
    match profile {
        ExportProfile::Wav => staged.write_all(&wav)?,
        _ => {
            let rate = profile.sample_rate(buffer.sample_rate).to_string();
            let (codec, muxer) = match profile {
                ExportProfile::Mp3 => ("libmp3lame", "mp3"),
                ExportProfile::M4a => ("aac", "ipod"),
                ExportProfile::Flac => ("flac", "flac"),
                ExportProfile::Wav => unreachable!(),
            };
            let mut args = args([
                "-nostdin",
                "-loglevel",
                "error",
                "-f",
                "wav",
                "-i",
                "pipe:0",
            ]);
            args.extend(self::args(["-c:a", codec, "-ar", &rate]));
            if profile != ExportProfile::Flac {
                args.extend(self::args(["-b:a", "128k"]));
            }
            args.extend(self::args(["-f", muxer, "-y"]));
            args.push(std::path::absolute(staged.path())?.into_os_string());
            run_ffmpeg(&args, Some(&wav))?;
        }
    }
    publish(staged, target)
}

/// Encodes the WAV file at `wav` (a master on disk, possibly hours long) to MP3, M4A or FLAC
/// without reading it into memory. `sample_rate` is the rate of the source.
pub fn export_from_wav(
    wav: &Path,
    profile: ExportProfile,
    sample_rate: u32,
    target: &Path,
) -> Result<(), AudioError> {
    let mut staged = tempfile::NamedTempFile::new_in(parent_of(target))?;
    if profile == ExportProfile::Wav {
        fs::copy(wav, staged.path())?;
    } else {
        let (codec, muxer) = match profile {
            ExportProfile::Mp3 => ("libmp3lame", "mp3"),
            ExportProfile::M4a => ("aac", "ipod"),
            _ => ("flac", "flac"),
        };
        let mut a = base_args(wav)?;
        a.extend(args(BITEXACT));
        a.extend(args(["-c:a", codec, "-ar"]));
        a.push(profile.sample_rate(sample_rate).to_string().into());
        if profile != ExportProfile::Flac {
            a.extend(args(["-b:a", "128k"]));
        }
        a.extend(args(["-f", muxer]));
        a.push(std::path::absolute(staged.path())?.into_os_string());
        run_ffmpeg(&a, None)?;
    }
    staged.flush()?;
    publish(staged, target)
}

/// Descriptive tags of a book. User text: control characters, line breaks and invisible
/// formatting characters are replaced by spaces, runs of spaces collapse, and every value is
/// cut to [`MAX_TAG_CHARS`] characters, so a value can neither start a second tag nor grow
/// without bound. Nothing here is a path or manuscript text; the caller passes only what the
/// user entered as a tag.
#[derive(Debug, Clone, Default)]
pub struct BookMeta {
    pub title: String,
    pub author: Option<String>,
    /// Name of the series; M4A/M4B: `grouping` plus the atoms `©mvn` and `----:com.apple.iTunes:
    /// series` (ADR 0022); MP3 and FLAC: `series`.
    pub series: Option<String>,
    /// Position in the series; `series-part` (MP3, FLAC); M4A/M4B: after the name in
    /// `grouping` (`Name #3`) plus the atoms `©mvi` and `----:com.apple.iTunes:series-part`.
    pub series_index: Option<u32>,
    /// Narrator; written as `composer`, the audiobook convention.
    pub narrator: Option<String>,
    /// BCP 47 tag of the language; MP3 and MP4 store the three-letter code, a language
    /// outside the table gets no tag there. FLAC keeps the tag as given.
    pub language: Option<String>,
    /// Free comment (the AI disclosure); written as `comment`.
    pub comment: Option<String>,
    /// Cover image (PNG or JPEG, at most 20 MiB), checked by content, not by extension.
    pub cover: Option<PathBuf>,
}

/// One chapter mark of an M4B.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChapterMark {
    pub title: String,
    pub start_ms: u64,
    pub end_ms: u64,
}

/// Tags of one MP3 file of a chapter-wise export.
#[derive(Debug, Clone)]
pub struct ChapterTrack {
    pub title: String,
    /// 1-based track number and number of tracks.
    pub number: u32,
    pub total: u32,
}

const MAX_COVER_BYTES: u64 = 20 << 20;

pub(crate) fn args<const N: usize>(a: [&str; N]) -> Vec<OsString> {
    a.iter().map(OsString::from).collect()
}

pub(crate) fn parent_of(target: &Path) -> &Path {
    target
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

pub(crate) fn publish(staged: tempfile::NamedTempFile, target: &Path) -> Result<(), AudioError> {
    staged.as_file().sync_all()?;
    staged.persist(target).map_err(|error| error.error)?;
    Ok(())
}

/// Longest tag value in characters.
pub const MAX_TAG_CHARS: usize = 256;

/// Invisible formatting characters that could hide or reorder text (zero-width, bidi
/// controls, word joiner, BOM).
fn is_invisible(c: char) -> bool {
    matches!(c,
        '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{2064}'
        | '\u{2066}'..='\u{2069}' | '\u{FEFF}')
}

/// A tag value: control and invisible characters and line breaks become spaces, whitespace
/// collapses, at most [`MAX_TAG_CHARS`] characters.
pub fn clean(text: &str) -> String {
    let spaced: String = text
        .chars()
        .map(|c| {
            if c.is_control() || is_invisible(c) {
                ' '
            } else {
                c
            }
        })
        .collect();
    let joined = spaced.split_whitespace().collect::<Vec<_>>().join(" ");
    joined.chars().take(MAX_TAG_CHARS).collect()
}

fn present(text: &Option<String>) -> Option<String> {
    text.as_deref().map(clean).filter(|t| !t.is_empty())
}

/// The three-letter code MP3 (`TLAN`) and MP4 store for a language (`de` -> `deu`); `None`
/// for a language outside the table, which then gets no tag.
pub(crate) fn iso639_2(lang: &str) -> Option<&'static str> {
    let primary = lang.split('-').next().unwrap_or(lang).to_ascii_lowercase();
    Some(match primary.as_str() {
        "de" | "deu" => "deu",
        "en" | "eng" => "eng",
        "fr" | "fra" => "fra",
        "es" | "spa" => "spa",
        "it" | "ita" => "ita",
        "pt" | "por" => "por",
        "nl" | "nld" => "nld",
        "pl" | "pol" => "pol",
        "ru" | "rus" => "rus",
        "ja" | "jpn" => "jpn",
        "zh" | "zho" => "zho",
        "tr" | "tur" => "tur",
        "sv" | "swe" => "swe",
        "da" | "dan" => "dan",
        "cs" | "ces" => "ces",
        "fi" | "fin" => "fin",
        "no" | "nb" | "nor" => "nor",
        "hu" | "hun" => "hun",
        "uk" | "ukr" => "ukr",
        "el" | "ell" => "ell",
        "ko" | "kor" => "kor",
        "ar" | "ara" => "ara",
        "he" | "heb" => "heb",
        _ => return None,
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TagFlavor {
    /// MP4 (`ipod` muxer): only the standard atoms survive.
    Mp4,
    Mp3,
    Flac,
}

impl BookMeta {
    /// The tags of the book as `-metadata` pairs for the container, cleaned and limited.
    /// `title` is the title tag; chapter and track titles are the caller's.
    fn tags(&self, flavor: TagFlavor) -> Vec<(&'static str, String)> {
        let mut out: Vec<(&'static str, String)> = Vec::new();
        let album = clean(&self.title);
        if !album.is_empty() {
            out.push(("album", album));
        }
        if let Some(a) = present(&self.author) {
            out.push(("artist", a));
        }
        if let Some(n) = present(&self.narrator) {
            out.push(("composer", n));
        }
        if let Some(series) = present(&self.series) {
            match flavor {
                TagFlavor::Mp4 => out.push((
                    "grouping",
                    match self.series_index {
                        Some(i) => clean(&format!("{series} #{i}")),
                        None => series,
                    },
                )),
                TagFlavor::Mp3 | TagFlavor::Flac => {
                    if flavor == TagFlavor::Mp3 {
                        out.push(("grouping", series.clone()));
                    }
                    out.push(("series", series));
                    if let Some(i) = self.series_index {
                        out.push(("series-part", i.to_string()));
                    }
                }
            }
        }
        if let Some(lang) = present(&self.language) {
            match flavor {
                TagFlavor::Flac => out.push(("language", lang)),
                TagFlavor::Mp3 => {
                    if let Some(code) = iso639_2(&lang) {
                        out.push(("language", code.to_owned()));
                    }
                }
                TagFlavor::Mp4 => {}
            }
        }
        if let Some(c) = present(&self.comment) {
            out.push(("comment", c));
        }
        out
    }
}

/// Escapes a value for FFMETADATA1: `=`, `;`, `#`, `\` and newline.
fn escape_meta(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in clean(text).chars() {
        if matches!(c, '=' | ';' | '#' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

fn check_cover(path: &Path) -> Result<PathBuf, AudioError> {
    let meta = fs::metadata(path)?;
    if !meta.is_file() || meta.len() > MAX_COVER_BYTES {
        return Err(AudioError::Invalid("cover"));
    }
    let mut head = [0u8; 8];
    let n = std::io::Read::read(&mut fs::File::open(path)?, &mut head)?;
    let png = head[..n].starts_with(&[0x89, b'P', b'N', b'G']);
    let jpeg = head[..n].starts_with(&[0xFF, 0xD8, 0xFF]);
    if !(png || jpeg) {
        return Err(AudioError::Invalid("cover"));
    }
    Ok(std::path::absolute(path)?)
}

pub(crate) fn run_ffmpeg(args: &[OsString], stdin: Option<&[u8]>) -> Result<(), AudioError> {
    let mut encoder = Command::new("ffmpeg")
        .args(args)
        .stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| match error.kind() {
            ErrorKind::NotFound => AudioError::EncoderMissing,
            _ => error.into(),
        })?;
    let written = stdin.map(|bytes| encoder.stdin.take().expect("piped stdin").write_all(bytes));
    if !encoder.wait()?.success() {
        return Err(AudioError::EncodingFailed);
    }
    written.transpose()?;
    Ok(())
}

fn base_args(wav: &Path) -> Result<Vec<OsString>, AudioError> {
    let mut a = args(["-nostdin", "-loglevel", "error", "-y", "-i"]);
    a.push(std::path::absolute(wav)?.into_os_string());
    Ok(a)
}

/// Flags that keep ffmpeg from writing its version or the time into the file.
const BITEXACT: [&str; 4] = ["-fflags", "+bitexact", "-flags:a", "+bitexact"];

/// M4B (AAC in an MP4 container) from the WAV master at `wav`, with chapter marks, title and
/// author tags and an optional cover. Chapter marks must be ascending and non-overlapping.
pub fn export_m4b(
    wav: &Path,
    meta: &BookMeta,
    chapters: &[ChapterMark],
    sample_rate: u32,
    target: &Path,
) -> Result<(), AudioError> {
    export_chaptered_aac(wav, meta, chapters, sample_rate, "64k", target)
}

/// M4A (AAC at 48 000 Hz, 128 kbit/s, as the plain M4A export) with the same chapter marks,
/// tags and cover as the M4B, so players can jump without the viewer (ADR 0018, point 4).
pub fn export_m4a_chaptered(
    wav: &Path,
    meta: &BookMeta,
    chapters: &[ChapterMark],
    target: &Path,
) -> Result<(), AudioError> {
    export_chaptered_aac(
        wav,
        meta,
        chapters,
        ExportProfile::M4a.sample_rate(0),
        "128k",
        target,
    )
}

fn export_chaptered_aac(
    wav: &Path,
    meta: &BookMeta,
    chapters: &[ChapterMark],
    sample_rate: u32,
    bitrate: &str,
    target: &Path,
) -> Result<(), AudioError> {
    if chapters.windows(2).any(|w| w[1].start_ms < w[0].end_ms)
        || chapters.iter().any(|c| c.end_ms < c.start_ms)
    {
        return Err(AudioError::Invalid("chapter marks"));
    }
    let mut ffmeta = String::from(";FFMETADATA1\n");
    ffmeta.push_str(&format!("title={}\n", escape_meta(&meta.title)));
    ffmeta.push_str("genre=Audiobook\n");
    for (k, v) in meta.tags(TagFlavor::Mp4) {
        ffmeta.push_str(&format!("{k}={}\n", escape_meta(&v)));
    }
    for c in chapters {
        ffmeta.push_str(&format!(
            "[CHAPTER]\nTIMEBASE=1/1000\nSTART={}\nEND={}\ntitle={}\n",
            c.start_ms,
            c.end_ms,
            escape_meta(&c.title)
        ));
    }
    let dir = tempfile::tempdir()?;
    let meta_file = dir.path().join("chapters.ffmetadata");
    fs::write(&meta_file, ffmeta)?;
    let cover = meta.cover.as_deref().map(check_cover).transpose()?;
    let mut staged = tempfile::NamedTempFile::new_in(parent_of(target))?;
    staged.flush()?;

    let mut a = base_args(wav)?;
    a.extend(args(["-i"]));
    a.push(meta_file.into_os_string());
    if let Some(cover) = &cover {
        a.extend(args(["-i"]));
        a.push(cover.clone().into_os_string());
    }
    a.extend(args([
        "-map",
        "0:a",
        "-map_metadata",
        "1",
        "-map_chapters",
        "1",
    ]));
    if cover.is_some() {
        a.extend(args([
            "-map",
            "2:v",
            "-c:v",
            "copy",
            "-disposition:v:0",
            "attached_pic",
        ]));
    }
    a.extend(args(BITEXACT));
    a.extend(args(["-c:a", "aac", "-b:a", bitrate, "-ar"]));
    a.push(sample_rate.to_string().into());
    if let Some(code) = present(&meta.language).and_then(|l| iso639_2(&l)) {
        a.extend(args(["-metadata:s:a:0"]));
        a.push(format!("language={code}").into());
    }
    a.extend(args(["-f", "ipod"]));
    a.push(std::path::absolute(staged.path())?.into_os_string());
    run_ffmpeg(&a, None)?;
    // The ffmpeg MP4 muxer drops the series keys; the atoms are added here, before the file is
    // published, so every later hash and measurement sees the final bytes (ADR 0022).
    if let Some(name) = present(&meta.series) {
        let mut tagged = tempfile::NamedTempFile::new_in(parent_of(target))?;
        let tags = SeriesTags {
            name: &name,
            index: meta.series_index,
            count: None,
        };
        embed_series_tags(staged.path(), tagged.as_file_mut(), &tags)?;
        return publish(tagged, target);
    }
    publish(staged, target)
}

/// MP3 of one chapter from the WAV at `wav`, with title, track, album and author tags and an
/// optional cover.
pub fn export_chapter_mp3(
    wav: &Path,
    meta: &BookMeta,
    track: &ChapterTrack,
    sample_rate: u32,
    target: &Path,
) -> Result<(), AudioError> {
    let cover = meta.cover.as_deref().map(check_cover).transpose()?;
    let mut staged = tempfile::NamedTempFile::new_in(parent_of(target))?;
    staged.flush()?;
    let mut a = base_args(wav)?;
    if let Some(cover) = &cover {
        a.extend(args(["-i"]));
        a.push(cover.clone().into_os_string());
    }
    a.extend(args(["-map", "0:a"]));
    if cover.is_some() {
        a.extend(args([
            "-map",
            "1:v",
            "-c:v",
            "copy",
            "-disposition:v:0",
            "attached_pic",
        ]));
    }
    let mut tag = |k: &str, v: String| {
        a.extend(args(["-metadata"]));
        a.push(format!("{k}={v}").into());
    };
    tag("title", clean(&track.title));
    tag("track", format!("{}/{}", track.number, track.total));
    for (k, v) in meta.tags(TagFlavor::Mp3) {
        tag(k, v);
    }
    a.extend(args([
        "-c:a",
        "libmp3lame",
        "-b:a",
        "96k",
        "-id3v2_version",
        "3",
        "-ar",
    ]));
    a.push(sample_rate.to_string().into());
    a.extend(args(["-f", "mp3"]));
    a.push(std::path::absolute(staged.path())?.into_os_string());
    run_ffmpeg(&a, None)?;
    publish(staged, target)
}

/// FLAC from the WAV master at `wav` with the tags of the book (Vorbis comments: title,
/// album, artist, composer, series, series-part, language, comment). No cover.
pub fn export_flac_tagged(
    wav: &Path,
    meta: &BookMeta,
    sample_rate: u32,
    target: &Path,
) -> Result<(), AudioError> {
    let mut staged = tempfile::NamedTempFile::new_in(parent_of(target))?;
    staged.flush()?;
    let mut a = base_args(wav)?;
    a.extend(args(BITEXACT));
    a.extend(args(["-map", "0:a", "-map_metadata", "-1"]));
    let mut tag = |k: &str, v: String| {
        a.extend(args(["-metadata"]));
        a.push(format!("{k}={v}").into());
    };
    tag("title", clean(&meta.title));
    for (k, v) in meta.tags(TagFlavor::Flac) {
        tag(k, v);
    }
    a.extend(args(["-c:a", "flac", "-ar"]));
    a.push(sample_rate.to_string().into());
    a.extend(args(["-f", "flac"]));
    a.push(std::path::absolute(staged.path())?.into_os_string());
    run_ffmpeg(&a, None)?;
    publish(staged, target)
}

/// What [`measure_encoded`] found on an encoded file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EncodedMeasurement {
    /// Frames the file decodes to with its edit list applied (what a player plays).
    pub frames: u64,
    /// Priming the edit list removes, in frames of the file's rate; `None` if it could not be
    /// determined unambiguously (silent start, no match).
    pub delay_frames: Option<u64>,
}

const MEASURE_SECONDS: u32 = 10;
const MEASURE_WINDOW: usize = 512;
const MEASURE_MAX_DELAY: usize = 4096;
/// Samples below this magnitude count as silence when looking for the match window.
const MEASURE_FLOOR: i16 = 256;

/// Decodes `path` to mono s16 at `rate`. With `limit` the first seconds are kept in memory;
/// without it the stream is only counted. Returns the frame count and the kept samples.
fn decode_s16(
    path: &Path,
    rate: u32,
    ignore_editlist: bool,
    limit: Option<u32>,
) -> Result<(u64, Vec<i16>), AudioError> {
    use std::io::Read as _;
    let mut a = args(["-nostdin", "-loglevel", "error"]);
    // Only the MP4 demuxer has an edit list (and the option); for other files both decodes
    // are the same.
    let mp4 = matches!(
        path.extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase)
            .as_deref(),
        Some("m4a" | "m4b" | "mp4")
    );
    if ignore_editlist && mp4 {
        a.extend(args(["-ignore_editlist", "1"]));
    }
    a.extend(args(["-i"]));
    a.push(std::path::absolute(path)?.into_os_string());
    a.extend(args(["-map", "0:a:0", "-vn", "-ac", "1", "-ar"]));
    a.push(rate.to_string().into());
    if let Some(s) = limit {
        a.extend(args(["-t"]));
        a.push(s.to_string().into());
    }
    a.extend(args(["-f", "s16le", "pipe:1"]));
    let mut child = Command::new("ffmpeg")
        .args(&a)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| match error.kind() {
            ErrorKind::NotFound => AudioError::EncoderMissing,
            _ => error.into(),
        })?;
    let mut out = child.stdout.take().expect("piped stdout");
    let mut samples = Vec::new();
    let mut bytes = 0u64;
    let mut buf = vec![0u8; 64 * 1024];
    let mut odd: Option<u8> = None;
    loop {
        let n = out.read(&mut buf)?;
        if n == 0 {
            break;
        }
        bytes += n as u64;
        if limit.is_some() {
            let mut chunk = &buf[..n];
            if let Some(lo) = odd.take() {
                samples.push(i16::from_le_bytes([lo, chunk[0]]));
                chunk = &chunk[1..];
            }
            let (pairs, rest) = chunk.as_chunks::<2>();
            if let [b] = rest {
                odd = Some(*b);
            }
            samples.extend(pairs.iter().map(|p| i16::from_le_bytes(*p)));
        }
    }
    if !child.wait()?.success() {
        return Err(AudioError::EncodingFailed);
    }
    Ok((bytes / 2, samples))
}

/// Measures an encoded file (M4A, M4B, FLAC) without assuming anything about the encoder:
/// `frames` is the length of the decode with the edit list; `delay_frames` is the shift at
/// which the first non-silent stretch of that decode reappears in the decode that ignores the
/// edit list, accepted only if the match is exact and unique. `rate` is the file's rate.
pub fn measure_encoded(path: &Path, rate: u32) -> Result<EncodedMeasurement, AudioError> {
    let (frames, _) = decode_s16(path, rate, false, None)?;
    let (_, played) = decode_s16(path, rate, false, Some(MEASURE_SECONDS))?;
    let (_, raw) = decode_s16(path, rate, true, Some(MEASURE_SECONDS))?;
    Ok(EncodedMeasurement {
        frames,
        delay_frames: find_delay(&played, &raw),
    })
}

fn find_delay(played: &[i16], raw: &[i16]) -> Option<u64> {
    let k = played.iter().position(|s| s.abs() >= MEASURE_FLOOR)?;
    let window = played.get(k..k + MEASURE_WINDOW)?;
    let mut found = None;
    for d in 0..=MEASURE_MAX_DELAY {
        if raw.get(k + d..k + d + MEASURE_WINDOW) == Some(window) {
            if found.is_some() {
                return None;
            }
            found = Some(d as u64);
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metadata_values_are_escaped() {
        assert_eq!(escape_meta("A=B;C#D\\E\nF"), r"A\=B\;C\#D\\E F");
    }

    #[test]
    fn profiles_follow_the_extension() {
        for (name, p) in [
            ("a.wav", ExportProfile::Wav),
            ("a.MP3", ExportProfile::Mp3),
            ("a.m4a", ExportProfile::M4a),
            ("a.flac", ExportProfile::Flac),
        ] {
            assert_eq!(ExportProfile::from_path(Path::new(name)), Some(p));
        }
        assert_eq!(ExportProfile::from_path(Path::new("a.ogg")), None);
    }

    #[test]
    fn covers_are_checked_by_content() {
        let dir = tempfile::tempdir().unwrap();
        let bad = dir.path().join("c.png");
        fs::write(&bad, b"not an image").unwrap();
        assert!(matches!(
            check_cover(&bad),
            Err(AudioError::Invalid("cover"))
        ));
        let good = dir.path().join("c.bin");
        fs::write(&good, [0x89, b'P', b'N', b'G', 1, 2, 3, 4]).unwrap();
        assert!(check_cover(&good).is_ok());
    }
}
