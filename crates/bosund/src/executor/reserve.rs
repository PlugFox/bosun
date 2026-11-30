//! The account's reserve (#10, #2): the share of a provider window that runs leave for
//! interactive work.
//!
//! `[identity.<name>.budget] reserve = "20%"` keeps 20 % of each of the identity's accounts'
//! windows (one account per provider; only the default provider's, [`PROVIDER`], is learned now:
//! the windows of another arrive with its runner, #299) out of the runs' reach. The rules:
//!
//! - **A window's length** is its kind's ([`length_ms`]): `five_hour` 5 h, `seven_day` 7 d. Any
//!   other kind has no length, and so no size.
//! - **The size is learned.** The provider says nothing of a window's size, so bosun measures
//!   it: for each kind with a length, the stored `limit_window` row of the provider with the
//!   latest reset among those of the last [`LEARN_SPAN`] (whatever its reset: an open window at
//!   its limit has spent its size as well). Its span runs from the window's start (a window of
//!   fixed length starts its length before its reset) to the moment the provider refused a
//!   session (the row's `start_ms`). The size is the eqv of every session of the account in the
//!   span, run and interactive, rounded down ([`learn`]). An empty span or a size of 0 is no
//!   size. Its label is `learned`: the reset is the provider's (`reported`), the size bosun's own
//!   measure.
//! - **The current window** of a kind starts at the later of `now - length` and the latest
//!   stored reset of that kind at or before now ([`current_from`]). With a reset inside the last
//!   length it is exact (the next window started with the first message after the reset);
//!   without one it is the trailing length, which can only over-count: the window in force
//!   started within it.
//! - **The check** ([`judge`]): runs may use `size * (100 - share) / 100`; the used figure is the
//!   eqv of every session of the account in the current window, run and interactive, since
//!   interactive use spends the same window and the reserve exists so that runs do not starve
//!   it. Held when used reaches the limit. With several kinds learned the reserve holds when any
//!   of them holds; the figure kept is the held kind's, else the one nearest its limit
//!   ([`figure`]).
//! - **An unknown size** holds nothing: until a window's size is learned, the configured day
//!   budget (`[budget] daily_eqv` less `reserve_eqv`, the loop's daily cap) is the limit. The
//!   daily cap stays independent of the reserve once a size is learned.
//! - **During a session** (#10's live check): the check runs at every usage read of the loop,
//!   a session in flight included. A held reserve does not kill the session in flight: it
//!   finishes its attempt (its verdict runs), as under the daily cap, and the next session or
//!   claim parks (`ParkReason::Limit`). Killing it would lose the attempt's work, and its
//!   overshoot is bounded by the item's eqv cap. Interactive work is never limited by bosun.
//! - Every loop of the identity reads the same database and writes the same figure to
//!   [`crate::control::Control`], which holds every repository of the identity while it holds.
//!   The hold lifts by itself once the spend leaves the window or the window resets; bosun
//!   cannot date that, so the `budget_exceeded` event carries no `until_ms`.

use bosun_api::{EventBody, Wide};
use bosun_store::{LimitWindow, Spend};

use super::hold::whole;
use super::{DEFAULT_PROVIDER as PROVIDER, Loop};
use crate::control::Reserve;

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
            held: j.held,
        },
        None => Reserve {
            share_pct,
            kind: None,
            size_eqv: None,
            used_eqv: 0,
            limit_eqv: 0,
            // Mutant (`mutant_loop_reserve_unknown_size_holds`): an unknown size holds.
            held: bosun_mutant::mutant!("mutant_loop_reserve_unknown_size_holds"),
        },
    }
}

impl Loop {
    /// The account's reserve at `now`: learns the windows' sizes, checks the current windows'
    /// spend and writes the figure; logs and publishes when whether it holds changed. A read
    /// error leaves the figure as it was.
    pub(super) async fn reserve(&mut self, now: i64) {
        let Some(identity) = self.identity_name() else {
            return;
        };
        let config = self.config();
        let control = &self.shared.deps.control;
        let Some(share) = config.identities.get(&identity).and_then(|i| i.reserve_pct) else {
            control.set_reserve(&identity, PROVIDER, None);
            return;
        };
        let figure = match self.judge_windows(share, now).await {
            Ok(judged) => figure(share, &judged),
            Err(e) => {
                self.shared
                    .trouble(format!("the reserve's spend cannot be read: {e}"));
                return;
            }
        };
        let control = &self.shared.deps.control;
        if !control.set_reserve(&identity, PROVIDER, Some(figure.clone())) {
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

    /// The check of every window of [`PROVIDER`] whose size is learned.
    async fn judge_windows(&self, share: u8, now: i64) -> Result<Vec<Judged>, bosun_store::Error> {
        let reader = &self.shared.deps.reader;
        let windows = reader.limit_windows(now - LEARN_SPAN).await?;
        let mut judged = Vec::new();
        for span in learn(&windows, PROVIDER, now) {
            if span.from_ms >= span.to_ms {
                continue;
            }
            let spent = reader.spend(PROVIDER, span.from_ms, span.to_ms).await?;
            let size = whole(spent.run.tokens() + spent.interactive.tokens());
            if size == 0 {
                continue;
            }
            let from = current_from(&windows, PROVIDER, &span.kind, span.length_ms, now);
            let current = reader.spend(PROVIDER, from, now.saturating_add(1)).await?;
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
