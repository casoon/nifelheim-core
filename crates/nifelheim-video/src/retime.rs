//! Controlled, reversible retiming (`DUB-02`): an overlong segment is first brought down by
//! cutting its explicit pauses (never below the minimum pause), then by a faster tempo (never
//! above the configured maximum). The result is a plan the user sees before it is applied, and
//! an applied plan can be taken back: text, take and timing stay untouched.

use serde::Serialize;

use crate::{Basis, Need, Retime, RetimeLimits, VideoError, VideoProject, codes, need_in};

/// What retiming would do to a segment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RetimePlan {
    pub tempo_permille: u32,
    pub pause_cut_ms: u64,
    pub need_before_ms: u64,
    pub need_after_ms: u64,
    pub budget_ms: u64,
    /// What is still too long after the plan; 0 resolves the conflict.
    pub remaining_over_ms: u64,
    pub basis: Basis,
}

impl RetimePlan {
    pub fn resolves(&self) -> bool {
        self.remaining_over_ms == 0
    }

    pub fn retime(&self) -> Retime {
        Retime {
            tempo_permille: self.tempo_permille,
            pause_cut_ms: self.pause_cut_ms,
            need_before_ms: self.need_before_ms,
            need_after_ms: self.need_after_ms,
        }
    }
}

/// The most the pauses can be cut by without going under `min_pause_ms`.
pub fn max_cut(pauses_ms: &[u64], min_pause_ms: u64) -> u64 {
    pauses_ms
        .iter()
        .map(|p| p.saturating_sub(min_pause_ms))
        .sum()
}

/// Pause lengths after cutting `cut_ms` in total, spread over the pauses in proportion to what
/// each can give. The sum of the result is exactly `sum - min(cut_ms, max_cut)`.
pub fn cut_pauses(pauses_ms: &[u64], min_pause_ms: u64, cut_ms: u64) -> Vec<u64> {
    let room: Vec<u64> = pauses_ms
        .iter()
        .map(|p| p.saturating_sub(min_pause_ms))
        .collect();
    let total: u64 = room.iter().sum();
    let cut = cut_ms.min(total);
    if total == 0 || cut == 0 {
        return pauses_ms.to_vec();
    }
    let mut take: Vec<u64> = room
        .iter()
        .map(|r| (u128::from(cut) * u128::from(*r) / u128::from(total)) as u64)
        .collect();
    let mut rest = cut - take.iter().sum::<u64>();
    for (t, r) in take.iter_mut().zip(&room) {
        let more = rest.min(r - *t);
        *t += more;
        rest -= more;
    }
    pauses_ms.iter().zip(&take).map(|(p, t)| p - t).collect()
}

/// The plan for a need that has to fit `budget_ms`; `None` if it fits already.
pub fn plan_retime(need: &Need, budget_ms: u64, limits: &RetimeLimits) -> Option<RetimePlan> {
    let before = need.natural_ms();
    if before <= budget_ms || budget_ms == 0 {
        return None;
    }
    let cut = (before - budget_ms).min(max_cut(&need.pauses_ms, limits.min_pause_ms));
    let total = before - cut;
    let (tempo, after) = if total <= budget_ms {
        (1000, total)
    } else {
        let wanted = (u128::from(total) * 1000).div_ceil(u128::from(budget_ms));
        let tempo = u32::try_from(wanted)
            .unwrap_or(u32::MAX)
            .min(limits.max_tempo_permille);
        let after = (u128::from(total) * 1000).div_ceil(u128::from(tempo)) as u64;
        (tempo, after)
    };
    Some(RetimePlan {
        tempo_permille: tempo,
        pause_cut_ms: cut,
        need_before_ms: before,
        need_after_ms: after,
        budget_ms,
        remaining_over_ms: after.saturating_sub(budget_ms),
        basis: need.basis,
    })
}

impl VideoProject {
    /// The retiming that would fix an overlong segment, without applying it. `None`: it fits.
    pub fn propose_retime(
        &self,
        language: &str,
        segment: &str,
    ) -> Result<Option<RetimePlan>, VideoError> {
        let t = self.track(language)?;
        let s = t
            .segment(segment)
            .ok_or_else(|| VideoError::invalid(codes::UNKNOWN_SEGMENT))?;
        let need = need_in(s, t, &self.settings);
        Ok(plan_retime(&need, s.budget_ms(), &self.settings.limits))
    }

    /// Sets tempo and pause cut of a segment by hand, inside the limits. The segment becomes
    /// fixed by hand; its neighbours and its speech take stay as they are.
    pub fn set_retime(
        &mut self,
        language: &str,
        segment: &str,
        tempo_permille: u32,
        pause_cut_ms: u64,
    ) -> Result<Retime, VideoError> {
        let limits = self.settings.limits;
        let t = self.track(language)?;
        let s = t
            .segment(segment)
            .ok_or_else(|| VideoError::invalid(codes::UNKNOWN_SEGMENT))?;
        let need = need_in(s, t, &self.settings);
        if tempo_permille < limits.min_tempo_permille
            || tempo_permille > limits.max_tempo_permille
            || pause_cut_ms > max_cut(&need.pauses_ms, limits.min_pause_ms)
        {
            return Err(VideoError::invalid(codes::RETIME_LIMIT));
        }
        let mut r = Retime {
            tempo_permille,
            pause_cut_ms,
            need_before_ms: need.natural_ms(),
            need_after_ms: 0,
        };
        r.need_after_ms = need.with_retime(Some(&r));
        let seg = self.segment_mut(language, segment)?;
        seg.retime = Some(r);
        seg.pinned = true;
        seg.revision += 1;
        self.changed();
        Ok(r)
    }

    /// Applies the proposal for a segment as it is. `no_retime` if the segment fits.
    pub fn apply_retime(
        &mut self,
        language: &str,
        segment: &str,
    ) -> Result<RetimePlan, VideoError> {
        let plan = self
            .propose_retime(language, segment)?
            .ok_or_else(|| VideoError::invalid(codes::NO_RETIME))?;
        self.set_retime(language, segment, plan.tempo_permille, plan.pause_cut_ms)?;
        Ok(plan)
    }

    /// Takes a retiming back: tempo 1.0, no pause cut (`DUB-02`, reversible).
    pub fn undo_retime(&mut self, language: &str, segment: &str) -> Result<(), VideoError> {
        let seg = self.segment_mut(language, segment)?;
        if seg.retime.take().is_none() {
            return Err(VideoError::invalid(codes::NO_RETIME));
        }
        seg.revision += 1;
        self.changed();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn need(speech: u64, pauses: &[u64]) -> Need {
        Need {
            speech_ms: speech,
            pauses_ms: pauses.to_vec(),
            basis: Basis::Measured,
        }
    }

    #[test]
    fn pauses_give_first_then_tempo() {
        let limits = RetimeLimits::default();
        // 3000 speech + 1000 pause = 4000; budget 3500: cutting 500 of the pause is enough.
        let p = plan_retime(&need(3000, &[1000]), 3500, &limits).unwrap();
        assert_eq!(
            (p.tempo_permille, p.pause_cut_ms, p.need_after_ms),
            (1000, 500, 3500)
        );
        assert!(p.resolves());
        // Budget 3000: all 800 above the minimum pause go, then 3200 -> 3000 needs tempo 1067.
        let p = plan_retime(&need(3000, &[1000]), 3000, &limits).unwrap();
        assert_eq!(p.pause_cut_ms, 800);
        assert_eq!(p.tempo_permille, 1067);
        assert!(p.need_after_ms <= 3000);
        assert!(p.resolves());
    }

    #[test]
    fn the_limits_hold_and_the_rest_is_reported() {
        let limits = RetimeLimits::default();
        let p = plan_retime(&need(4000, &[]), 2000, &limits).unwrap();
        assert_eq!(p.tempo_permille, limits.max_tempo_permille);
        assert_eq!(p.pause_cut_ms, 0);
        assert!(!p.resolves());
        assert_eq!(p.remaining_over_ms, p.need_after_ms - 2000);
        // A segment that fits needs nothing.
        assert!(plan_retime(&need(1000, &[100]), 2000, &limits).is_none());
        // Pauses at the minimum are not cut.
        let p = plan_retime(&need(1000, &[200]), 1100, &limits).unwrap();
        assert_eq!(p.pause_cut_ms, 0);
    }

    #[test]
    fn cut_distributes_exactly_and_never_goes_below_the_minimum() {
        for (pauses, min, cut) in [
            (vec![1000, 500, 200], 200, 700),
            (vec![333, 777, 1001], 100, 1000),
            (vec![50, 60], 200, 10),
            (vec![], 200, 10),
            (vec![900], 200, 5_000),
        ] {
            let out = cut_pauses(&pauses, min, cut);
            let expected = pauses.iter().sum::<u64>() - cut.min(max_cut(&pauses, min));
            assert_eq!(out.iter().sum::<u64>(), expected, "{pauses:?}");
            for (a, b) in pauses.iter().zip(&out) {
                assert!(b <= a && (*b >= min || b == a), "{pauses:?} {out:?}");
            }
        }
    }
}
