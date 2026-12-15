mod support;

use nifelheim_video::{Container, codes, probe};
use support::*;

#[test]
fn mp4_mov_and_mkv_are_read_with_duration_rate_and_audio() {
    if !(have("ffmpeg") && have("ffprobe")) {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    for (name, audio, container) in [
        ("a.mp4", true, Container::Mp4),
        ("silent.mp4", false, Container::Mp4),
        ("a.mov", true, Container::Mov),
        ("a.mkv", true, Container::Matroska),
    ] {
        let p = dir.path().join(name);
        make_video(&p, 2, audio, H264);
        let info = probe(&p).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(info.container, container, "{name}");
        assert!(
            (1900..=2100).contains(&info.duration_ms),
            "{name} {}",
            info.duration_ms
        );
        assert_eq!(info.video.frame_rate.map(|f| (f.num, f.den)), Some((25, 1)));
        assert_eq!(info.audio.len(), usize::from(audio), "{name}");
        assert_eq!(info.video.codec, "h264");
        assert!(info.copy_to_mp4);
    }
}

#[test]
fn webm_and_mkv_with_an_unsupported_codec_are_refused_clearly() {
    if !(have("ffmpeg") && have("ffprobe")) {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    // VP8 cannot be copied into the MP4 export.
    let vp8 = dir.path().join("vp8.webm");
    make_video(&vp8, 1, true, &["-c:v", "libvpx", "-b:v", "200k"]);
    assert_eq!(probe(&vp8).unwrap_err().code(), codes::CODEC_UNSUPPORTED);
    let mkv = dir.path().join("vp8.mkv");
    make_video(&mkv, 1, false, &["-c:v", "libvpx", "-b:v", "200k"]);
    assert_eq!(probe(&mkv).unwrap_err().code(), codes::CODEC_UNSUPPORTED);
    // VP9 can.
    let vp9 = dir.path().join("vp9.webm");
    make_video(&vp9, 1, true, &["-c:v", "libvpx-vp9", "-b:v", "200k"]);
    let info = probe(&vp9).unwrap();
    assert_eq!(info.container, Container::Webm);
    assert!(info.copy_to_mp4);
}

#[test]
fn other_containers_and_garbage_are_refused() {
    if !(have("ffmpeg") && have("ffprobe")) {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let avi = dir.path().join("a.avi");
    make_video(&avi, 1, false, &["-c:v", "mpeg4"]);
    assert_eq!(
        probe(&avi).unwrap_err().code(),
        codes::CONTAINER_UNSUPPORTED
    );
    let junk = dir.path().join("junk.mp4");
    std::fs::write(&junk, b"this is not a video").unwrap();
    assert_eq!(probe(&junk).unwrap_err().code(), codes::MEDIA_UNREADABLE);
}
