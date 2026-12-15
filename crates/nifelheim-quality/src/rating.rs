use serde::{Deserialize, Serialize};

pub const MAX_NOTE_CHARS: usize = 500;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    /// Release the segment.
    Approve,
    /// Render again.
    Rerender,
    /// Needs a change of text, voice or direction.
    Reject,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum RatingError {
    #[error("score must be between 1 and 5")]
    Score,
    #[error("note is too long")]
    Note,
}

/// Subjective rating of one segment version (`QA-05`): pronunciation, naturalness and voice
/// consistency on a scale of 1 (poor) to 5 (very good) and the verdict. The note is user
/// text and stays out of logs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ListeningRating {
    pub pronunciation: u8,
    pub naturalness: u8,
    pub voice_consistency: u8,
    pub verdict: Verdict,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

impl ListeningRating {
    pub fn validate(&self) -> Result<(), RatingError> {
        let ok = |s: u8| (1..=5).contains(&s);
        if !(ok(self.pronunciation) && ok(self.naturalness) && ok(self.voice_consistency)) {
            return Err(RatingError::Score);
        }
        if self
            .note
            .as_ref()
            .is_some_and(|n| n.chars().count() > MAX_NOTE_CHARS)
        {
            return Err(RatingError::Note);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rating(p: u8) -> ListeningRating {
        ListeningRating {
            pronunciation: p,
            naturalness: 4,
            voice_consistency: 5,
            verdict: Verdict::Approve,
            note: None,
        }
    }

    #[test]
    fn scores_are_one_to_five() {
        assert!(rating(1).validate().is_ok());
        assert!(rating(5).validate().is_ok());
        assert_eq!(rating(0).validate(), Err(RatingError::Score));
        assert_eq!(rating(6).validate(), Err(RatingError::Score));
    }

    #[test]
    fn note_is_bounded() {
        let mut r = rating(3);
        r.note = Some("x".repeat(MAX_NOTE_CHARS + 1));
        assert_eq!(r.validate(), Err(RatingError::Note));
    }
}
