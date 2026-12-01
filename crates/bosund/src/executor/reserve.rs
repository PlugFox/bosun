//! The account's reserve (#10, #2): the share of a provider window that runs leave for
//! interactive work.
//!
//! `[identity.<name>.budget] reserve = "20%"` keeps 20 % of each account window for interactive
//! work. Each loop of the identity reads the same store and writes one figure per account
//! (identity and provider) to [`crate::control::Control`]. A held reserve blocks new claims and
//! sessions for that account across the identity's repositories.
//!
//! - **Learned (Claude).** For `five_hour` (5 h) and `seven_day` (7 d), [`learn`] uses the
//!   stored window with the latest reset in the last [`LEARN_SPAN`], including a window still at
//!   its limit. Its size is the eqv of run and interactive sessions from `reset - length` to
//!   the refusal (`start_ms`), rounded down. An empty span or zero spend gives an unknown size
//!   and holds nothing. The current window starts at the later of `now - length` and the last
//!   reset at or before now ([`current_from`]). The trailing length can over-count when the
//!   actual start is unknown. [`judge`] holds when current spend reaches
//!   `size * (100 - share) / 100`; [`figure`] shows a held window or the one nearest its limit.
//!   The hold lifts as spend leaves the window or the window resets. The event has no deadline
//!   because the loop does not know when that will happen.
//! - **Reported (Codex).** [`judge_reported`] holds when any current sample reaches
//!   `100 - share` percent, across all buckets until the bucket-to-model mapping is known. The
//!   figure shows the held window with the latest reset, or the fullest window when none holds.
//!   A sample lapses at its reported reset, or one window length after observation if no reset
//!   was reported. The hold lifts when no sample in force reaches the limit. The sample is only
//!   as fresh as the identity's last Codex turn here: it cannot see use of the account elsewhere
//!   since the last rollout line on this machine. Status shows the sample's age.
//! - The daily cap (`[budget] daily_eqv` less `reserve_eqv`) applies independently.
//! - **During a session** (#10's live check): the check runs at every usage read of the loop,
//!   a session in flight included. A held reserve does not kill the session in flight: it
//!   finishes its attempt (its verdict runs), as under the daily cap, and the next session or
//!   claim parks (`ParkReason::Limit`). Killing it would lose the attempt's work, and its
//!   overshoot is bounded by the item's eqv cap. Interactive work is never limited by bosun.

use bosun_api::{EventBody, Wide};
use bosun_core::LimitSample;
use bosun_store::{LimitWindow, Spend};

use super::hold::whole;
use super::{DEFAULT_PROVIDER as CLAUDE, Loop};
use crate::control::{Reported, Reserve};

const CODEX: &str = "codex";

/// How far back a window at its limit teaches a size: 30 days.
pub(super) const LEARN_SPAN: i64 = 30 * 86_400_000;

/// The length of a window of `kind`, if it has a fixed one.
pub(super) fn length_ms(kind: &str) -> Option<i64> {
    match kind {
        "five_hour" => Some(5 * 3_600_000),
        "seven_day" => Some(7 * 86_400_000),
        _ => None,
    }
}

/// The span a window's size is learned from: `[from_ms, to_ms)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Learn {
    pub(super) kind: String,
    pub(super) length_ms: i64,
    pub(super) from_ms: i64,
    pub(super) to_ms: i64,
}

/// For each kind of `provider` with a length, the span of its stored window with the latest
/// reset: from the window's start to the provider's refusal. A row whose refusal comes before
/// its window's start gives an empty span (`from_ms >= to_ms`).
pub(super) fn learn(windows: &[LimitWindow], provider: &str, now_ms: i64) -> Vec<Learn> {
    let mut latest: Vec<&LimitWindow> = Vec::new();
    for w in windows {
        if w.provider != provider
            || length_ms(&w.kind).is_none()
            || w.reset_ms <= now_ms - LEARN_SPAN
        {
            continue;
        }
        match latest.iter_mut().find(|l| l.kind == w.kind) {
            Some(l) if l.reset_ms < w.reset_ms => *l = w,
            Some(_) => {}
            None => latest.push(w),
        }
    }
    latest
        .into_iter()
        .filter_map(|w| {
            let length_ms = length_ms(&w.kind)?;
            Some(Learn {
                kind: w.kind.clone(),
                length_ms,
                from_ms: w.reset_ms - length_ms,
                to_ms: w.start_ms,
            })
        })
        .collect()
}

/// Where the current window of `kind` starts: the later of `now_ms - length_ms` and the latest
/// stored reset of that kind at or before `now_ms`.
pub(super) fn current_from(
    windows: &[LimitWindow],
    provider: &str,
    kind: &str,
    length_ms: i64,
    now_ms: i64,
) -> i64 {
    let trailing = now_ms - length_ms;
    if bosun_mutant::mutant!("mutant_loop_reserve_trailing_only") {
        // Mutant (`mutant_loop_reserve_trailing_only`): the current window is always the
        // trailing length, a reset within it ignored.
        return trailing;
    }
    windows
        .iter()
        .filter(|w| w.provider == provider && w.kind == kind && w.reset_ms <= now_ms)
        .map(|w| w.reset_ms)
        .max()
        .map_or(trailing, |reset| reset.max(trailing))
}

/// The check of one window: `(used, limit, held)`. Runs may use the size less the share; every
/// session of the account counts toward it.
pub(super) fn judge(size_eqv: u64, spend: &Spend, share_pct: u8) -> (u64, u64, bool) {
    let keep = 100 - u128::from(share_pct.min(100));
    let limit = u64::try_from(u128::from(size_eqv) * keep / 100).unwrap_or(u64::MAX);
    // Mutant (`mutant_loop_reserve_runs_only`): only run sessions count toward the window.
    let used = if bosun_mutant::mutant!("mutant_loop_reserve_runs_only") {
        whole(spend.run.tokens())
    } else {
        whole(spend.run.tokens() + spend.interactive.tokens())
    };
    (used, limit, used >= limit)
}

/// Whether a reported window has yet to reset, using its length when the reset is unknown.
fn in_force(sample: &LimitSample, now_ms: i64) -> bool {
    if let Some(reset) = sample.reset_ms {
        // Mutant (`mutant_loop_reserve_stale_sample_holds`): a reported reset never expires.
        return bosun_mutant::mutant!("mutant_loop_reserve_stale_sample_holds") || reset > now_ms;
    }
    sample
        .observed_ms
        .saturating_add(i64::from(sample.window_minutes) * 60_000)
        > now_ms
}

/// The held window with the latest reported reset, or the fullest current window.
fn judge_reported(samples: &[LimitSample], share_pct: u8, now_ms: i64) -> Option<Reported> {
    // Mutant (`mutant_loop_reserve_reported_ignores_share`): runs may use the entire window.
    let limit_bp = if bosun_mutant::mutant!("mutant_loop_reserve_reported_ignores_share") {
        10_000
    } else {
        u32::from(100 - share_pct.min(100)) * 100
    };
    samples
        .iter()
        .filter(|sample| in_force(sample, now_ms))
        .map(|sample| Reported {
            window_minutes: sample.window_minutes,
            used_bp: sample.used_bp,
            limit_bp,
            reset_ms: sample.reset_ms,
            observed_ms: sample.observed_ms,
            held: sample.used_bp >= limit_bp,
        })
        .max_by_key(|r| (r.held, if r.held { r.reset_ms } else { None }, r.used_bp))
}

/// One learned window's check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Judged {
    pub(super) kind: String,
    pub(super) size_eqv: u64,
    pub(super) used_eqv: u64,
    pub(super) limit_eqv: u64,
    pub(super) held: bool,
}

/// The reserve's figure from the learned windows' checks: the held kind's, else the one with the
/// largest `used / limit`. No window learned: the reserve holds nothing.
pub(super) fn figure(share_pct: u8, judged: &[Judged]) -> Reserve {
    let pick = judged.iter().find(|j| j.held).or_else(|| {
        judged.iter().max_by(|a, b| {
            let left = u128::from(a.used_eqv) * u128::from(b.limit_eqv);
            let right = u128::from(b.used_eqv) * u128::from(a.limit_eqv);
            left.cmp(&right)
        })
    });
    match pick {
        Some(j) => Reserve {
            share_pct,
            kind: Some(j.kind.clone()),
            size_eqv: Some(j.size_eqv),
            used_eqv: j.used_eqv,
            limit_eqv: j.limit_eqv,
            reported: None,
            held: j.held,
        },
        None => Reserve {
            share_pct,
            kind: None,
            size_eqv: None,
            used_eqv: 0,
            limit_eqv: 0,
            reported: None,
            // Mutant (`mutant_loop_reserve_unknown_size_holds`): an unknown size holds.
            held: bosun_mutant::mutant!("mutant_loop_reserve_unknown_size_holds"),
        },
    }
}

impl Loop {
    /// Checks each of the identity's accounts and writes its reserve figure at `now`.
    pub(super) async fn reserve(&self, now: i64) {
        let Some(identity) = self.identity_name() else {
            return;
        };
        let config = self.config();
        let control = &self.shared.deps.control;
        let Some((share, has_codex)) = config
            .identities
            .get(&identity)
            .and_then(|i| i.reserve_pct.map(|share| (share, i.codex_home.is_some())))
        else {
            control.set_reserve(&identity, CLAUDE, None);
            control.set_reserve(&identity, CODEX, None);
            return;
        };
        self.reserve_learned(&identity, share, now).await;
        if has_codex {
            self.reserve_reported(&identity, share, now).await;
        } else {
            control.set_reserve(&identity, CODEX, None);
        }
    }

    /// Checks Claude's learned windows. A read error leaves the previous figure in place.
    async fn reserve_learned(&self, identity: &str, share: u8, now: i64) {
        let figure = match self.judge_windows(share, now).await {
            Ok(judged) => figure(share, &judged),
            Err(e) => {
                self.shared
                    .trouble(format!("the reserve's spend cannot be read: {e}"));
                return;
            }
        };
        let control = &self.shared.deps.control;
        if !control.set_reserve(identity, CLAUDE, Some(figure.clone())) {
            return;
        }
        let kind = figure.kind.as_deref().unwrap_or("unknown");
        let (used, limit) = (figure.used_eqv, figure.limit_eqv);
        if figure.held {
            let size = figure.size_eqv.unwrap_or(0);
            crate::log::log!(
                "bosund: identity {identity}: every session of the account has used {used} of \
                 the {limit} eqv runs may use of the {kind} window ({share}% of its learned size \
                 {size} is kept for interactive work); nothing new starts until it frees"
            );
            self.shared.publish(EventBody::BudgetExceeded {
                cap: "window_reserve".to_owned(),
                item: None,
                used: Wide(used),
                limit: Wide(limit),
                until_ms: None,
            });
        } else {
            crate::log::log!(
                "bosund: identity {identity}: the reserve of the {kind} window is free again \
                 ({used} of {limit} eqv); the queue goes on"
            );
        }
    }

    /// Checks Codex's reported windows. A read error leaves the previous figure in place.
    async fn reserve_reported(&self, identity: &str, share: u8, now: i64) {
        let samples = match self.shared.deps.reader.limit_samples(CODEX).await {
            Ok(samples) => samples,
            Err(e) => {
                self.shared.trouble(format!(
                    "the reserve's Codex limit samples cannot be read: {e}"
                ));
                return;
            }
        };
        let reported = judge_reported(&samples, share, now);
        let figure = Reserve {
            share_pct: share,
            kind: reported.as_ref().map(|r| format!("{}m", r.window_minutes)),
            size_eqv: None,
            used_eqv: 0,
            limit_eqv: 0,
            held: reported.as_ref().is_some_and(|r| r.held),
            reported,
        };
        let control = &self.shared.deps.control;
        // Mutant (`mutant_loop_reserve_reported_under_claude`): the figure holds Claude cards.
        let provider = if bosun_mutant::mutant!("mutant_loop_reserve_reported_under_claude") {
            CLAUDE
        } else {
            CODEX
        };
        if !control.set_reserve(identity, provider, Some(figure.clone())) {
            return;
        }
        if let Some(r) = figure.reported.filter(|r| r.held) {
            let used = r.used_bp / 100;
            let limit = r.limit_bp / 100;
            let minutes = r.window_minutes;
            crate::log::log!(
                "bosund: identity {identity}: codex reported {used}% used of the {minutes}m \
                 window (runs stop at {limit}%, {share}% kept for interactive work); nothing \
                 new starts until it frees"
            );
            self.shared.publish(EventBody::BudgetExceeded {
                cap: "window_reserve_reported".to_owned(),
                item: None,
                used: Wide(u64::from(used)),
                limit: Wide(u64::from(limit)),
                until_ms: r.reset_ms,
            });
        } else {
            crate::log::log!(
                "bosund: identity {identity}: the codex reserve is free again; the queue goes on"
            );
        }
    }

    /// The check of every Claude window whose size is learned.
    async fn judge_windows(&self, share: u8, now: i64) -> Result<Vec<Judged>, bosun_store::Error> {
        let reader = &self.shared.deps.reader;
        let windows = reader.limit_windows(now - LEARN_SPAN).await?;
        let mut judged = Vec::new();
        for span in learn(&windows, CLAUDE, now) {
            if span.from_ms >= span.to_ms {
                continue;
            }
            let spent = reader.spend(CLAUDE, span.from_ms, span.to_ms).await?;
            let size = whole(spent.run.tokens() + spent.interactive.tokens());
            if size == 0 {
                continue;
            }
            let from = current_from(&windows, CLAUDE, &span.kind, span.length_ms, now);
            let current = reader.spend(CLAUDE, from, now.saturating_add(1)).await?;
            let (used_eqv, limit_eqv, held) = judge(size, &current, share);
            judged.push(Judged {
                kind: span.kind,
                size_eqv: size,
                used_eqv,
                limit_eqv,
                held,
            });
        }
        Ok(judged)
    }
}

#[cfg(test)]
mod tests {
    use bosun_core::{Cost, Eqv};
    use bosun_store::WindowSource;

    use super::*;

    const H: i64 = 3_600_000;
    const NOW: i64 = 1_800_000_000_000;

    fn window(provider: &str, kind: &str, start_ms: i64, reset_ms: i64) -> LimitWindow {
        LimitWindow {
            provider: provider.to_owned(),
            kind: kind.to_owned(),
            start_ms,
            reset_ms,
            source: WindowSource::Reported,
        }
    }

    fn sample(window_minutes: u32, used_bp: u32, reset_ms: Option<i64>) -> LimitSample {
        LimitSample {
            provider: CODEX.to_owned(),
            bucket: "codex".to_owned(),
            window_minutes,
            used_bp,
            reset_ms,
            observed_ms: NOW,
        }
    }

    #[test]
    fn a_reported_window_holds_once_its_used_share_reaches_the_limit() {
        let reset = Some(NOW + H);
        let free = judge_reported(&[sample(300, 7_999, reset)], 20, NOW).unwrap();
        assert_eq!(
            (free.used_bp, free.limit_bp, free.held),
            (7_999, 8_000, false)
        );
        let held = judge_reported(&[sample(300, 8_000, reset)], 20, NOW).unwrap();
        assert_eq!(
            (held.used_bp, held.limit_bp, held.held),
            (8_000, 8_000, true)
        );
    }

    #[test]
    fn a_window_past_its_reset_holds_nothing() {
        let samples = [sample(300, 8_500, Some(NOW + H))];
        assert!(judge_reported(&samples, 20, NOW + H - 1).unwrap().held);
        assert_eq!(judge_reported(&samples, 20, NOW + H), None);
        assert_eq!(judge_reported(&samples, 20, NOW + H + 1), None);
    }

    #[test]
    fn a_sample_without_a_reset_lapses_with_its_window() {
        let samples = [sample(300, 8_500, None)];
        assert!(judge_reported(&samples, 20, NOW + 5 * H - 1).unwrap().held);
        assert_eq!(judge_reported(&samples, 20, NOW + 5 * H), None);
    }

    #[test]
    fn of_several_windows_the_held_one_is_the_figure() {
        let mut samples = [
            sample(300, 3_000, Some(NOW + H)),
            LimitSample {
                bucket: "another-bucket".to_owned(),
                ..sample(10_080, 8_500, Some(NOW + 24 * H))
            },
        ];
        let held = judge_reported(&samples, 20, NOW).unwrap();
        assert_eq!((held.window_minutes, held.held), (10_080, true));

        samples[0].used_bp = 9_000;
        assert_eq!(judge_reported(&samples, 20, NOW).unwrap(), held);

        samples[0].used_bp = 7_000;
        samples[1].used_bp = 6_000;
        let free = judge_reported(&samples, 20, NOW).unwrap();
        assert_eq!((free.window_minutes, free.held), (300, false));
    }

    fn eqv(tokens: u64) -> Eqv {
        let table = bosun_core::default_table();
        let rate = table.eqv(Cost::ZERO).reference_input();
        table.eqv(Cost {
            picodollars: u128::from(tokens) * u128::from(rate),
        })
    }

    fn spend(run: u64, interactive: u64) -> Spend {
        Spend {
            run: eqv(run),
            interactive: eqv(interactive),
            messages: 2,
        }
    }

    #[test]
    fn a_window_is_learned_from_its_start_to_the_refusal() {
        let r = NOW - H;
        let five = learn(
            &[window("claude", "five_hour", r - H / 2, r)],
            "claude",
            NOW,
        );
        assert_eq!(
            five,
            vec![Learn {
                kind: "five_hour".to_owned(),
                length_ms: 5 * H,
                from_ms: r - 5 * H,
                to_ms: r - H / 2,
            }]
        );

        let two = learn(
            &[
                window("claude", "five_hour", r - 2 * H, r),
                window("claude", "five_hour", NOW - H / 4, NOW + H),
                window("claude", "five_hour", r - 30 * H, r - 24 * H),
            ],
            "claude",
            NOW,
        );
        assert_eq!(two.len(), 1, "{two:?}");
        assert_eq!(
            (two[0].from_ms, two[0].to_ms),
            (NOW - 4 * H, NOW - H / 4),
            "the later reset wins, an open window included"
        );

        let seven_reset = NOW + 24 * H;
        let seven = learn(
            &[window("claude", "seven_day", NOW - H, seven_reset)],
            "claude",
            NOW,
        );
        assert_eq!(
            seven,
            vec![Learn {
                kind: "seven_day".to_owned(),
                length_ms: 7 * 24 * H,
                from_ms: seven_reset - 7 * 24 * H,
                to_ms: NOW - H,
            }]
        );

        assert_eq!(
            learn(&[window("claude", "other", r - H, r)], "claude", NOW),
            Vec::new()
        );
        assert_eq!(
            learn(&[window("codex", "five_hour", r - H, r)], "claude", NOW),
            Vec::new()
        );

        let early = learn(
            &[window("claude", "five_hour", r - 6 * H, r)],
            "claude",
            NOW,
        );
        assert_eq!(early.len(), 1);
        assert!(early[0].from_ms >= early[0].to_ms, "an empty span: no size");
    }

    #[test]
    fn the_current_window_starts_at_the_last_reset_within_its_length() {
        let five = 5 * H;
        let at = |reset: i64| [window("claude", "five_hour", reset - H, reset)];
        assert_eq!(
            current_from(&at(NOW - H), "claude", "five_hour", five, NOW),
            NOW - H
        );
        assert_eq!(
            current_from(&at(NOW - 6 * H), "claude", "five_hour", five, NOW),
            NOW - five
        );
        assert_eq!(
            current_from(&[], "claude", "five_hour", five, NOW),
            NOW - five
        );
        assert_eq!(
            current_from(&at(NOW + H), "claude", "five_hour", five, NOW),
            NOW - five,
            "a reset ahead is not a start"
        );
        assert_eq!(
            current_from(
                &[window("claude", "seven_day", NOW - 2 * H, NOW - H)],
                "claude",
                "five_hour",
                five,
                NOW
            ),
            NOW - five,
            "another kind's reset is not this window's start"
        );
    }

    #[test]
    fn the_reserve_counts_every_session_of_the_account_against_its_share() {
        assert_eq!(
            judge(10_000_000, &spend(5_000_000, 3_500_000), 20),
            (8_500_000, 8_000_000, true)
        );
        assert_eq!(
            judge(10_000_000, &spend(5_000_000, 2_000_000), 20),
            (7_000_000, 8_000_000, false)
        );
        assert_eq!(
            judge(10_000_000, &spend(8_000_000, 0), 20),
            (8_000_000, 8_000_000, true)
        );
    }

    #[test]
    fn an_unknown_size_holds_nothing_and_leaves_the_day_budget() {
        let none = figure(20, &[]);
        assert_eq!(
            none,
            Reserve {
                share_pct: 20,
                kind: None,
                size_eqv: None,
                used_eqv: 0,
                limit_eqv: 0,
                reported: None,
                held: false,
            }
        );

        let judged = |kind: &str, used: u64, limit: u64, held: bool| Judged {
            kind: kind.to_owned(),
            size_eqv: limit * 5 / 4,
            used_eqv: used,
            limit_eqv: limit,
            held,
        };
        let held = figure(
            20,
            &[
                judged("five_hour", 10, 100, false),
                judged("seven_day", 900, 800, true),
            ],
        );
        assert!(held.held);
        assert_eq!(held.kind.as_deref(), Some("seven_day"));
        assert_eq!((held.used_eqv, held.limit_eqv), (900, 800));

        let nearest = figure(
            20,
            &[
                judged("five_hour", 90, 100, false),
                judged("seven_day", 500, 800, false),
            ],
        );
        assert!(!nearest.held);
        assert_eq!(nearest.kind.as_deref(), Some("five_hour"));
    }
}
