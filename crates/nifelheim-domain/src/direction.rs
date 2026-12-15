use serde::{Deserialize, Serialize};

/// An abstract director parameter. Names the intent, never its XML spelling.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DirectionParam {
    Style,
    Intensity,
    Rate,
    Pitch,
    Gain,
    Pause,
}

impl DirectionParam {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Style => "style",
            Self::Intensity => "intensity",
            Self::Rate => "rate",
            Self::Pitch => "pitch",
            Self::Gain => "gain",
            Self::Pause => "pause",
        }
    }
}

/// What one model revision can do with director parameters and voices. Only documented facts
/// are `true`; everything not documented is `false` (never a guess, VTEST-03).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirectionSupport {
    /// Clones a voice from a reference recording.
    pub voice_cloning: bool,
    /// Creates a voice from a description.
    pub voice_design: bool,
    /// Accepts a style prompt together with a fixed voice.
    pub style_prompt: bool,
    pub intensity: bool,
    pub rate: bool,
    pub pitch: bool,
    pub gain: bool,
    /// Pauses are silence inserted by the montage, not a model feature.
    pub pause: bool,
}

impl DirectionSupport {
    pub const fn supports(&self, param: DirectionParam) -> bool {
        match param {
            DirectionParam::Style => self.style_prompt,
            DirectionParam::Intensity => self.intensity,
            DirectionParam::Rate => self.rate,
            DirectionParam::Pitch => self.pitch,
            DirectionParam::Gain => self.gain,
            DirectionParam::Pause => self.pause,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn supports_maps_every_param() {
        let s = DirectionSupport {
            voice_cloning: false,
            voice_design: false,
            style_prompt: true,
            intensity: false,
            rate: true,
            pitch: false,
            gain: false,
            pause: true,
        };
        assert!(s.supports(DirectionParam::Style));
        assert!(s.supports(DirectionParam::Rate));
        assert!(s.supports(DirectionParam::Pause));
        assert!(!s.supports(DirectionParam::Gain));
        assert_eq!(DirectionParam::Pitch.as_str(), "pitch");
    }
}
