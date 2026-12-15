//! Peak envelopes of stored segment versions for the waveform view: computed on demand from the
//! stored file (FLAC or WAV, hash-checked by the store), never stored or cached, nothing written.

use nifelheim_audio::{PEAK_WINDOW_MS, peak_envelope};
use nifelheim_audiobook::{SegmentStore, Version};
use nifelheim_domain::ProjectId;
use nifelheim_onml::Document;
use serde::Serialize;

use super::{Core, CoreError, Engine, MontageOptions};

/// The envelope of one version: one value per `window_ms`, linear 0..=255 (255 is full scale).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SegmentPeaks {
    pub window_ms: u32,
    pub sample_rate: u32,
    pub duration_ms: u64,
    pub values: Vec<u8>,
}

/// A stored version of a segment: its number and length.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VersionLength {
    pub version: u32,
    pub duration_ms: u64,
}

/// One segment of the overview: its versions and the envelope of the selected one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SegmentPeaksEntry {
    pub segment: String,
    pub versions: Vec<VersionLength>,
    /// The selected version; absent without versions.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selected: Option<u32>,
    /// Envelope of the selected version; absent if there is none or its file is unreadable.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub peaks: Option<SegmentPeaks>,
}

fn duration_ms(v: &Version) -> u64 {
    u64::try_from(u128::from(v.frames) * 1000 / u128::from(v.sample_rate.max(1)))
        .unwrap_or(u64::MAX)
}

fn peaks_of(store: &SegmentStore, v: &Version) -> Result<SegmentPeaks, CoreError> {
    let audio = store.read(v)?;
    Ok(SegmentPeaks {
        window_ms: PEAK_WINDOW_MS,
        sample_rate: audio.sample_rate,
        duration_ms: duration_ms(v),
        values: peak_envelope(&audio),
    })
}

/// The envelope of `version` (default: the selected one) of `segment`.
pub(super) fn segment_peaks(
    store: &SegmentStore,
    segment: &str,
    version: Option<u32>,
) -> Result<SegmentPeaks, CoreError> {
    let record = store
        .record(segment)
        .ok_or(CoreError::NotFound("segment"))?;
    let v = match version.or(record.selected) {
        Some(n) => record.version(n).ok_or(CoreError::NotFound("version"))?,
        None => return Err(CoreError::NotFound("version")),
    };
    peaks_of(store, v)
}

/// The overview over `segments` (ids in document order).
pub(super) fn overview(store: &SegmentStore, segments: &[String]) -> Vec<SegmentPeaksEntry> {
    segments
        .iter()
        .map(|id| {
            let record = store.record(id);
            let selected = record.and_then(|r| r.selected_version());
            SegmentPeaksEntry {
                segment: id.clone(),
                versions: record
                    .map(|r| {
                        r.versions
                            .iter()
                            .map(|v| VersionLength {
                                version: v.n,
                                duration_ms: duration_ms(v),
                            })
                            .collect()
                    })
                    .unwrap_or_default(),
                selected: selected.map(|v| v.n),
                peaks: selected.and_then(|v| peaks_of(store, v).ok()),
            }
        })
        .collect()
}

impl<E: Engine + 'static> Core<E> {
    /// The peak envelope of a version of `segment` (default: the selected one), 50 ms windows.
    /// Read only: decodes the stored file, stores and caches nothing. Errors: `not_found`
    /// (segment is not in the book, or has no such version), or the store's error if the file
    /// is missing or corrupt.
    pub async fn audiobook_segment_peaks(
        &self,
        project: ProjectId,
        doc: &Document,
        segment: &str,
        version: Option<u32>,
    ) -> Result<SegmentPeaks, CoreError> {
        let plan = self
            .audiobook_plan(project, doc, MontageOptions::default())
            .await?;
        if !plan.speech_nodes().any(|n| n.segment == segment) {
            return Err(CoreError::NotFound("segment"));
        }
        let segment = segment.to_owned();
        self.with_store(project, move |s| segment_peaks(s, &segment, version))
            .await
    }

    /// Per segment of the book (document order): its versions with lengths and the envelope of
    /// the selected version. Read only, as [`audiobook_segment_peaks`](Self::audiobook_segment_peaks).
    pub async fn audiobook_peaks_overview(
        &self,
        project: ProjectId,
        doc: &Document,
    ) -> Result<Vec<SegmentPeaksEntry>, CoreError> {
        let plan = self
            .audiobook_plan(project, doc, MontageOptions::default())
            .await?;
        let ids: Vec<String> = plan.speech_nodes().map(|n| n.segment.clone()).collect();
        self.with_store(project, move |s| Ok(overview(s, &ids)))
            .await
    }
}

#[cfg(test)]
mod tests {
    use nifelheim_audio::{AudioBuffer, Samples};

    use super::*;

    fn buf(rate: u32, amp: i16, frames: usize) -> AudioBuffer {
        AudioBuffer {
            sample_rate: rate,
            channels: 1,
            samples: Samples::Pcm16(vec![amp; frames]),
        }
    }

    fn store_with_two_versions(dir: &std::path::Path) -> SegmentStore {
        let mut s = SegmentStore::open(dir).unwrap();
        // v1: 1 s at half scale; v2: 500 ms at full scale. v2 becomes the selection.
        s.add_version("s1", "fp1", &buf(8_000, 16_384, 8_000), 1, false)
            .unwrap();
        s.add_version("s1", "fp2", &buf(8_000, 32_767, 4_000), 1, false)
            .unwrap();
        s
    }

    #[test]
    fn the_selected_version_is_the_default_and_an_older_one_can_be_named() {
        let dir = tempfile::tempdir().unwrap();
        let s = store_with_two_versions(dir.path());
        let sel = segment_peaks(&s, "s1", None).unwrap();
        assert_eq!(
            (sel.window_ms, sel.sample_rate, sel.duration_ms),
            (50, 8_000, 500)
        );
        assert_eq!(sel.values.len(), 10);
        assert!(sel.values.iter().all(|v| *v == 255));
        let old = segment_peaks(&s, "s1", Some(1)).unwrap();
        assert_eq!((old.duration_ms, old.values.len()), (1_000, 20));
        assert!(old.values.iter().all(|v| *v == 128));
        s.record("s1").unwrap().versions.iter().for_each(|v| {
            assert!(v.file.as_str().ends_with(".flac"), "stored as FLAC");
        });
    }

    #[test]
    fn unknown_segment_or_version_is_not_found() {
        let dir = tempfile::tempdir().unwrap();
        let s = store_with_two_versions(dir.path());
        assert!(matches!(
            segment_peaks(&s, "nope", None),
            Err(CoreError::NotFound("segment"))
        ));
        assert!(matches!(
            segment_peaks(&s, "s1", Some(9)),
            Err(CoreError::NotFound("version"))
        ));
    }

    #[test]
    fn the_overview_lists_versions_and_the_selected_envelope() {
        let dir = tempfile::tempdir().unwrap();
        let s = store_with_two_versions(dir.path());
        let ids = ["s1".to_owned(), "s2".to_owned()];
        let o = overview(&s, &ids);
        assert_eq!(o.len(), 2);
        assert_eq!(
            o[0].versions,
            vec![
                VersionLength {
                    version: 1,
                    duration_ms: 1_000
                },
                VersionLength {
                    version: 2,
                    duration_ms: 500
                }
            ]
        );
        assert_eq!(o[0].selected, Some(2));
        assert_eq!(o[0].peaks.as_ref().unwrap().values.len(), 10);
        // A segment that was never rendered: no versions, no envelope.
        assert!(o[1].versions.is_empty() && o[1].peaks.is_none() && o[1].selected.is_none());
    }

    #[test]
    fn reading_writes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let s = store_with_two_versions(dir.path());
        let snapshot = |p: &std::path::Path| {
            let mut v: Vec<_> = walk(p);
            v.sort();
            v
        };
        fn walk(p: &std::path::Path) -> Vec<(std::path::PathBuf, u64)> {
            let mut out = Vec::new();
            for e in std::fs::read_dir(p).unwrap().flatten() {
                let m = e.metadata().unwrap();
                if m.is_dir() {
                    out.extend(walk(&e.path()));
                } else {
                    out.push((e.path(), m.len()));
                }
            }
            out
        }
        let before = snapshot(dir.path());
        segment_peaks(&s, "s1", None).unwrap();
        overview(&s, &["s1".to_owned()]);
        assert_eq!(before, snapshot(dir.path()));
    }
}
