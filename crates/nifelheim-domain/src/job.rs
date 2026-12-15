use serde::{Deserialize, Serialize};

use crate::error::DomainError;

/// Lifecycle state of a job. `Failed` records whether a resume is allowed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobState {
    Queued,
    Running,
    Paused,
    Cancelling,
    Cancelled,
    Failed { retryable: bool },
    Completed,
}

impl JobState {
    /// True if no further transition is possible.
    pub const fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Cancelled | Self::Completed | Self::Failed { retryable: false }
        )
    }

    /// Pure transition table. Resume (`-> Running`) is only allowed from
    /// `Paused` and `Failed { retryable: true }`; `Queued -> Running` is the start.
    pub const fn can_transition_to(self, to: JobState) -> bool {
        use JobState::*;
        matches!(
            (self, to),
            (Queued, Running | Cancelled)
                | (Running, Paused | Cancelling | Failed { .. } | Completed)
                | (Paused, Running | Cancelling | Cancelled)
                | (Cancelling, Cancelled | Failed { .. } | Completed)
                | (Failed { retryable: true }, Running)
        )
    }

    /// Returns `to` if the transition is allowed, else an `IllegalTransition` error.
    pub fn transition(self, to: JobState) -> Result<JobState, DomainError> {
        if self.can_transition_to(to) {
            Ok(to)
        } else {
            Err(DomainError::IllegalTransition { from: self, to })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use JobState::*;

    const ALL: [JobState; 8] = [
        Queued,
        Running,
        Paused,
        Cancelling,
        Cancelled,
        Failed { retryable: true },
        Failed { retryable: false },
        Completed,
    ];

    #[test]
    fn allowed_transitions_table() {
        let allowed: &[(JobState, JobState)] = &[
            (Queued, Running),
            (Queued, Cancelled),
            (Running, Paused),
            (Running, Cancelling),
            (Running, Failed { retryable: true }),
            (Running, Failed { retryable: false }),
            (Running, Completed),
            (Paused, Running),
            (Paused, Cancelling),
            (Paused, Cancelled),
            (Cancelling, Cancelled),
            (Cancelling, Failed { retryable: true }),
            (Cancelling, Failed { retryable: false }),
            (Cancelling, Completed),
            (Failed { retryable: true }, Running),
        ];
        for from in ALL {
            for to in ALL {
                assert_eq!(
                    from.can_transition_to(to),
                    allowed.contains(&(from, to)),
                    "{from:?} -> {to:?}"
                );
            }
        }
    }

    #[test]
    fn resume_only_from_paused_or_retryable_failed() {
        for from in ALL {
            let expected = matches!(from, Queued | Paused | Failed { retryable: true });
            assert_eq!(from.can_transition_to(Running), expected, "{from:?}");
        }
    }

    #[test]
    fn terminal_states_have_no_exits() {
        for from in ALL.into_iter().filter(|s| s.is_terminal()) {
            assert!(
                ALL.iter().all(|&to| !from.can_transition_to(to)),
                "{from:?}"
            );
        }
    }

    #[test]
    fn transition_returns_error_on_illegal() {
        assert_eq!(Queued.transition(Running), Ok(Running));
        assert_eq!(
            Completed.transition(Running),
            Err(DomainError::IllegalTransition {
                from: Completed,
                to: Running
            })
        );
    }

    #[test]
    fn serde_roundtrip() {
        for s in ALL {
            let json = serde_json::to_string(&s).unwrap();
            assert_eq!(serde_json::from_str::<JobState>(&json).unwrap(), s);
        }
    }
}
