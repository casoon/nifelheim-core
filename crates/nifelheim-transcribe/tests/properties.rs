//! Properties of the editable transcript and the subtitle files (`ASR-03`): whatever the user
//! does, the transcript stays valid or the edit is refused untouched, and every export reads
//! back as monotone cues inside the source.

use nifelheim_transcribe::{
    DocSegment, SubtitleFormat, TRANSCRIPT_DOC_VERSION, TranscriptDoc, check_cues,
    export_subtitles, parse_srt, parse_vtt,
};
use proptest::prelude::*;

#[derive(Debug, Clone)]
enum Op {
    Times(usize, u64, u64),
    Text(usize, String),
    Split(usize, u64),
    Merge(usize),
    Delete(usize),
    Insert(u64, u64, String),
}

fn op() -> impl Strategy<Value = Op> {
    let text = "[a-zA-Z0-9äöü <>&.,\\-]{0,12}";
    prop_oneof![
        (0usize..8, 0u64..70_000, 0u64..70_000).prop_map(|(i, a, b)| Op::Times(i, a, b)),
        (0usize..8, text).prop_map(|(i, t)| Op::Text(i, t)),
        (0usize..8, 0u64..70_000).prop_map(|(i, a)| Op::Split(i, a)),
        (0usize..8).prop_map(Op::Merge),
        (0usize..8).prop_map(Op::Delete),
        (0u64..70_000, 0u64..70_000, text).prop_map(|(a, b, t)| Op::Insert(a, b, t)),
    ]
}

fn start() -> TranscriptDoc {
    TranscriptDoc {
        version: TRANSCRIPT_DOC_VERSION,
        revision: 0,
        duration_ms: 60_000,
        detected_language: "de".into(),
        language_override: None,
        segments: (0..4)
            .map(|i| DocSegment {
                start_ms: i * 10_000,
                end_ms: i * 10_000 + 8_000,
                text: format!("Satz {i}"),
                speaker: None,
            })
            .collect(),
    }
}

proptest! {
    #[test]
    fn edits_keep_the_transcript_valid_or_change_nothing(ops in proptest::collection::vec(op(), 0..40)) {
        let mut doc = start();
        for op in ops {
            let before = doc.clone();
            let result = match op {
                Op::Times(i, a, b) => doc.set_times(i, a, b),
                Op::Text(i, t) => doc.set_text(i, &t),
                Op::Split(i, at) => doc.split(i, at, "a", "b"),
                Op::Merge(i) => doc.merge(i),
                Op::Delete(i) => doc.delete(i),
                Op::Insert(a, b, t) => doc.insert(a, b, &t).map(|_| ()),
            };
            match result {
                Ok(()) => prop_assert_eq!(doc.revision, before.revision + 1),
                Err(_) => prop_assert_eq!(&doc, &before),
            }
            prop_assert!(doc.validate().is_empty());
            // Text may be edited to be empty only by being refused; no empty cue exists.
            prop_assert!(doc.segments.iter().all(|s| !s.text.trim().is_empty()));
        }
        for format in [SubtitleFormat::Srt, SubtitleFormat::Vtt] {
            let file = export_subtitles(&doc, format).unwrap();
            let cues = match format {
                SubtitleFormat::Srt => parse_srt(&file),
                SubtitleFormat::Vtt => parse_vtt(&file),
            }.unwrap();
            prop_assert_eq!(cues.len(), doc.segments.len());
            prop_assert!(check_cues(&cues, doc.duration_ms).is_empty());
            for (c, s) in cues.iter().zip(&doc.segments) {
                prop_assert_eq!((c.start_ms, c.end_ms, &c.text), (s.start_ms, s.end_ms, &s.text));
            }
        }
    }
}
