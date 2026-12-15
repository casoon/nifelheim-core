mod support;

use support::have;

use nifelheim_video::*;
use serde_json::{Value, json};

fn request() -> SpeakRequest {
    SpeakRequest::parse(
        json!({
            "version": 1,
            "language": "de",
            "voice": "v1",
            "durationMs": 12000,
            "gapMs": 250,
            "autoRetime": true,
            "limits": {"maxTempoPermille": 1150, "minTempoPermille": 900, "minPauseMs": 200},
            "segments": [
                {"id": "a", "text": "Hallo Welt.", "startMs": 0, "targetEndMs": 2000},
                {"id": "b", "text": "Dieser Satz hat acht Wörter. [Pause: 600ms] Dann weiter.", "startMs": 1000, "targetEndMs": 3000},
                {"id": "c", "text": "Zwanzig Zeichen lang.", "startMs": 3500, "targetEndMs": 3900},
                {"id": "d", "text": "Folgt dem vorigen."}
            ]
        })
        .to_string()
        .as_bytes(),
    )
    .unwrap()
}

#[tokio::test]
async fn speak_returns_the_wav_and_the_actual_durations_and_marks() {
    // A tempo change runs through ffmpeg.
    if !have("ffmpeg") {
        return;
    }
    let (res, wav) = speak(&request(), &FakeSynth::new(50)).await.unwrap();
    let by_id = |id: &str| res.segments.iter().find(|s| s.id == id).unwrap();
    let a = by_id("a");
    assert_eq!((a.start_ms, a.end_ms, a.status), (0, 550, SpeakStatus::Ok));
    // b: 2000 ms of speech and a 600 ms pause in a 2000 ms window: the pause gives 400, the tempo the rest.
    let b = by_id("b");
    assert_eq!(
        (b.start_ms, b.speech_ms, b.budget_ms),
        (1_000, 2_600, Some(2_000))
    );
    assert_eq!(b.status, SpeakStatus::Retimed, "{b:?}");
    assert!(b.end_ms <= 3_000 && b.pause_cut_ms > 0);
    // c: 1050 ms of speech in 400 ms: stays overlong inside the limits.
    let c = by_id("c");
    assert_eq!(c.status, SpeakStatus::Overlong);
    assert_eq!(c.tempo_permille, 1150);
    assert!(c.over_ms.unwrap() > 0 && c.end_ms > 3_900);
    // d has no start: it follows c's actual end plus the gap.
    let d = by_id("d");
    assert_eq!(d.start_ms, c.end_ms + 250);
    assert_eq!(res.conflicts, 1);
    assert_eq!(res.duration_ms, 12_000);
    assert_eq!(wav.frames() * 1000 / u64::from(wav.sample_rate), 12_000);
    assert_eq!(res.sample_rate, 24_000);
}

#[tokio::test]
async fn without_auto_retime_an_overlong_segment_is_reported_as_it_is() {
    // A tempo change runs through ffmpeg.
    if !have("ffmpeg") {
        return;
    }
    let mut r = request();
    r.auto_retime = false;
    let (res, _) = speak(&r, &FakeSynth::new(50)).await.unwrap();
    let b = res.segments.iter().find(|s| s.id == "b").unwrap();
    assert_eq!(b.status, SpeakStatus::Overlong);
    assert_eq!(
        (b.tempo_permille, b.pause_cut_ms, b.over_ms),
        (1000, 0, Some(600))
    );
    assert_eq!(res.conflicts, 2);
}

#[tokio::test]
async fn segments_that_start_before_the_previous_one_ended_are_overlaps() {
    // A tempo change runs through ffmpeg.
    if !have("ffmpeg") {
        return;
    }
    let mut r = request();
    r.segments[0].target_end_ms = None;
    r.segments[0].text = "Ein längerer Satz, der bis über den Start des nächsten reicht.".into();
    let (res, _) = speak(&r, &FakeSynth::new(50)).await.unwrap();
    assert_eq!(res.segments[1].status, SpeakStatus::Overlap);
    assert!(res.segments[1].over_ms.unwrap() > 0);
}

#[test]
fn bad_requests_are_refused_with_one_code() {
    for body in [
        json!({"version": 2, "language": "de", "segments": [{"id": "a", "text": "x"}]}),
        json!({"version": 1, "language": "Deutsch", "segments": [{"id": "a", "text": "x"}]}),
        json!({"version": 1, "language": "de", "segments": []}),
        json!({"version": 1, "language": "de", "segments": [{"id": "a", "text": "x"}, {"id": "a", "text": "y"}]}),
        json!({"version": 1, "language": "de", "segments": [{"id": "a", "text": " "}]}),
        json!({"version": 1, "language": "de", "segments": [{"id": "a b", "text": "x"}]}),
        json!({"version": 1, "language": "de", "segments": [{"id": "a", "text": "x", "startMs": 5, "targetEndMs": 5}]}),
        json!({"version": 1, "language": "de", "extra": 1, "segments": [{"id": "a", "text": "x"}]}),
        json!({"version": 1, "language": "de", "limits": {"maxTempoPermille": 5000}, "segments": [{"id": "a", "text": "x"}]}),
    ] {
        let e = SpeakRequest::parse(body.to_string().as_bytes()).unwrap_err();
        assert_eq!(e.code(), codes::REQUEST_INVALID, "{body}");
    }
    assert!(SpeakRequest::parse(b"nope").is_err());
}

fn props(schema: &str, path: &[&str]) -> Vec<String> {
    let v: Value = serde_json::from_str(schema).unwrap();
    let mut node = &v;
    for p in path {
        node = &node[*p];
    }
    let mut keys: Vec<String> = node["properties"]
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect();
    keys.sort();
    keys
}

fn keys(v: &Value) -> Vec<String> {
    let mut k: Vec<String> = v.as_object().unwrap().keys().cloned().collect();
    k.sort();
    k
}

#[tokio::test]
async fn the_documented_schemas_match_what_the_code_reads_and_writes() {
    // The request: every field the schema lists is accepted, and the schema lists no other.
    let full = json!({
        "version": 1, "language": "de", "voice": "v", "model": "m", "durationMs": 1000,
        "gapMs": 1, "autoRetime": false,
        "limits": {"maxTempoPermille": 1100, "minTempoPermille": 900, "minPauseMs": 1},
        "segments": [{"id": "a", "text": "x", "startMs": 0, "targetEndMs": 500}]
    });
    SpeakRequest::parse(full.to_string().as_bytes()).unwrap();
    assert_eq!(props(REQUEST_SCHEMA, &[]), keys(&full));
    assert_eq!(
        props(REQUEST_SCHEMA, &["properties", "limits"]),
        keys(&full["limits"])
    );
    assert_eq!(
        props(REQUEST_SCHEMA, &["properties", "segments", "items"]),
        keys(&full["segments"][0])
    );
    for s in [REQUEST_SCHEMA, RESULT_SCHEMA] {
        let v: Value = serde_json::from_str(s).unwrap();
        assert_eq!(v["additionalProperties"], false);
    }
    // The result: the keys the code writes are the keys the schema lists. Producing a result
    // runs a tempo change through ffmpeg.
    if !have("ffmpeg") {
        return;
    }
    let (res, _) = speak(&request(), &FakeSynth::new(50)).await.unwrap();
    let out = serde_json::to_value(&res).unwrap();
    // `voiceApplied` is added by the CLI (video_cmd.rs), not by this crate.
    let mut documented = props(RESULT_SCHEMA, &[]);
    documented.retain(|k| k != "voiceApplied");
    assert_eq!(documented, keys(&out));
    let overlong = out["segments"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["status"] == "overlong")
        .unwrap();
    assert_eq!(
        props(RESULT_SCHEMA, &["properties", "segments", "items"]),
        keys(overlong)
    );
}
