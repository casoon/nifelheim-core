use serde::{Deserialize, Serialize};

/// Strict upper limit for automatic re-renders of one segment (`QA-04`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RetryPolicy {
    /// Renders per segment and run, the first one included. At least 1.
    pub max_attempts: u32,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self { max_attempts: 3 }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    /// The checks passed.
    Accept,
    /// Render again; `attempt` is the number of the next render (2 for the first retry).
    Retry { attempt: u32 },
    /// The limit is reached: hand the segment over to manual review.
    Review,
}

/// Decides after a check. `attempts_made` counts the renders so far (at least 1).
pub fn decide(policy: RetryPolicy, attempts_made: u32, passed: bool) -> Decision {
    if passed {
        Decision::Accept
    } else if attempts_made < policy.max_attempts.max(1) {
        Decision::Retry {
            attempt: attempts_made + 1,
        }
    } else {
        Decision::Review
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retries_stop_at_the_limit() {
        let p = RetryPolicy { max_attempts: 3 };
        assert_eq!(decide(p, 1, true), Decision::Accept);
        assert_eq!(decide(p, 1, false), Decision::Retry { attempt: 2 });
        assert_eq!(decide(p, 2, false), Decision::Retry { attempt: 3 });
        assert_eq!(decide(p, 3, false), Decision::Review);
        assert_eq!(decide(p, 9, false), Decision::Review);
    }

    #[test]
    fn zero_means_one_attempt() {
        let p = RetryPolicy { max_attempts: 0 };
        assert_eq!(decide(p, 1, false), Decision::Review);
    }
}
