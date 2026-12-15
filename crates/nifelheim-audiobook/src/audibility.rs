//! Audible or muted source classes (`REGIE-03`): headings, directories, speaker labels and
//! stage directions. Data model only; muted source stays visible in the review list, nothing
//! is shortened silently.

use nifelheim_onml::{Block, Document};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Voicing {
    Audible,
    Muted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceClass {
    Headings,
    /// Tables of contents and similar directories.
    Directories,
    SpeakerLabels,
    Directions,
}

impl SourceClass {
    pub const ALL: [Self; 4] = [
        Self::Headings,
        Self::Directories,
        Self::SpeakerLabels,
        Self::Directions,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Headings => "headings",
            Self::Directories => "directories",
            Self::SpeakerLabels => "speaker_labels",
            Self::Directions => "directions",
        }
    }
}

/// Default: headings are audible, everything else is muted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Audibility {
    pub headings: Voicing,
    pub directories: Voicing,
    pub speaker_labels: Voicing,
    pub directions: Voicing,
}

impl Default for Audibility {
    fn default() -> Self {
        Self {
            headings: Voicing::Audible,
            directories: Voicing::Muted,
            speaker_labels: Voicing::Muted,
            directions: Voicing::Muted,
        }
    }
}

impl Audibility {
    pub const fn get(&self, class: SourceClass) -> Voicing {
        match class {
            SourceClass::Headings => self.headings,
            SourceClass::Directories => self.directories,
            SourceClass::SpeakerLabels => self.speaker_labels,
            SourceClass::Directions => self.directions,
        }
    }

    pub fn set(&mut self, class: SourceClass, value: Voicing) {
        match class {
            SourceClass::Headings => self.headings = value,
            SourceClass::Directories => self.directories = value,
            SourceClass::SpeakerLabels => self.speaker_labels = value,
            SourceClass::Directions => self.directions = value,
        }
    }
}

/// Class of a block. `skip` types `toc` and `directory` are directories, `speaker` and
/// `speaker-label` are speaker labels; other skip types belong to no class.
pub fn class_of(block: &Block) -> Option<SourceClass> {
    match block {
        Block::Heading(_) => Some(SourceClass::Headings),
        Block::Direction(_) => Some(SourceClass::Directions),
        Block::Skip(s) => match s.kind.as_str() {
            "toc" | "directory" => Some(SourceClass::Directories),
            "speaker" | "speaker-label" => Some(SourceClass::SpeakerLabels),
            _ => None,
        },
        Block::Scene(_) | Block::Say(_) | Block::Pause(_) => None,
    }
}

fn count(blocks: &[Block], class: SourceClass) -> usize {
    blocks
        .iter()
        .map(|b| match b {
            Block::Scene(s) => count(&s.blocks, class),
            other => usize::from(class_of(other) == Some(class)),
        })
        .sum()
}

/// Muted classes that have source elements in `doc`, with their element count.
pub fn muted_summary(doc: &Document, audibility: &Audibility) -> Vec<(SourceClass, usize)> {
    SourceClass::ALL
        .into_iter()
        .filter(|c| audibility.get(*c) == Voicing::Muted)
        .filter_map(|c| {
            let n: usize = doc.chapters.iter().map(|ch| count(&ch.blocks, c)).sum();
            (n > 0).then_some((c, n))
        })
        .collect()
}
