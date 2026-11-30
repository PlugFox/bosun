//! When an interactive session is worth a notice (#208, "interactive sessions"): pure.
//!
//! An interactive session is one a person runs in their own terminal, outside any run of
//! bosun. Its Claude Code hooks call `bosun hook`, which reduces each call to a [`Hook`] (the
//! prompt, the assistant's message and a tool's input never leave it) and hands it to the
//! daemon, which keeps one [`Turn`] per session and asks [`on_hook`] what to say.
//!
//! The rules, the whole policy:
//!
//! - **[`Hook::Prompt`]** (a person typed a prompt): the turn begins now, nothing is told yet
//!   and no wait is remembered; [`Outcome::Nothing`].
//! - **[`Hook::Waiting`]** (a `Notification`, or the `PreToolUse` of `AskUserQuestion`):
//!   - a kind of [`IGNORED`] is [`Outcome::Nothing`]: news about the tool, not a person being
//!     waited on;
//!   - any other kind is a "needs you", an unknown one too: Claude Code's list grows, and
//!     silence is the worse failure. It is [`Outcome::Nothing`] in two cases only:
//!     - `idle_prompt` after a done of the same prompt: the same news twice;
//!     - within [`WAIT_REPEAT`] of the session's last "needs you": a question's `PreToolUse`
//!       and the `permission_prompt` notification that may follow it are one prompt;
//!   - otherwise the wait is remembered and the outcome is [`Outcome::NeedsYou`].
//! - **[`Hook::Stopped`]** (the turn ended): [`Outcome::Done`], once per prompt, only when
//!   nothing is left running in the background, the turn's start is known and it took at
//!   least the threshold ([`DONE_AFTER`] in the daemon). Otherwise [`Outcome::Nothing`]; an
//!   unknown start (the daemon restarted during the prompt) sends no done.

use std::time::Duration;

/// The kinds of `Notification` that are news about the tool, not a person being waited on.
pub const IGNORED: &[&str] = &[
    "auth_success",
    "auth_storage_failure",
    "elicitation_complete",
    "elicitation_response",
    "agent_completed",
    "quota_auto_resume_fired",
    "plugin_notification",
];

/// The kind of an idle reminder, dropped after a done of the same prompt.
pub const IDLE_PROMPT: &str = "idle_prompt";

/// Two waits of one session closer than this are one "needs you".
pub const WAIT_REPEAT: Duration = Duration::from_secs(30);

/// The shortest prompt whose end is a done: the threshold the daemon passes.
pub const DONE_AFTER: Duration = Duration::from_secs(90);

/// What one hook call of an interactive session says, already reduced by `bosun hook`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Hook {
    /// `UserPromptSubmit`: a person typed a prompt.
    Prompt,
    /// `Notification` (its `notification_type`), or `PreToolUse` of `AskUserQuestion`
    /// (`question`).
    Waiting { kind: String },
    /// `Stop`: the turn ended; `background` counts the session's tasks still in flight.
    Stopped { background: u32 },
}

/// One session's state between hook calls.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Turn {
    /// When the current prompt was typed; `None` when no prompt was seen.
    pub began_ms: Option<i64>,
    /// Whether the current prompt's done was told.
    pub told: bool,
    /// When the session's last "needs you" was told.
    pub last_wait_ms: Option<i64>,
}

/// What a hook call is worth.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Nothing,
    /// A person is waited on, for `kind`.
    NeedsYou {
        kind: String,
    },
    /// The prompt ended after `elapsed_ms`, nothing left in the background.
    Done {
        elapsed_ms: i64,
    },
}

fn ms(d: Duration) -> i64 {
    i64::try_from(d.as_millis()).unwrap_or(i64::MAX)
}

/// Applies `hook`, at `now_ms`, to `turn`, with the threshold `done_after_ms`, and says what it
/// is worth.
#[must_use]
pub fn on_hook(turn: &mut Turn, hook: &Hook, done_after_ms: i64, now_ms: i64) -> Outcome {
    match hook {
        Hook::Prompt => {
            *turn = Turn {
                began_ms: Some(now_ms),
                told: false,
                last_wait_ms: None,
            };
            Outcome::Nothing
        }
        Hook::Waiting { kind } => {
            if IGNORED.contains(&kind.as_str()) {
                return Outcome::Nothing;
            }
            // Mutant (`mutant_session_idle_after_done`): an idle reminder after a done is
            // sent.
            if !bosun_mutant::mutant!("mutant_session_idle_after_done")
                && kind == IDLE_PROMPT
                && turn.told
            {
                return Outcome::Nothing;
            }
            if turn
                .last_wait_ms
                .is_some_and(|last| now_ms.saturating_sub(last) < ms(WAIT_REPEAT))
            {
                return Outcome::Nothing;
            }
            turn.last_wait_ms = Some(now_ms);
            Outcome::NeedsYou { kind: kind.clone() }
        }
        Hook::Stopped { background } => {
            // Mutant (`mutant_session_done_despite_background`): the background is ignored.
            let idle =
                bosun_mutant::mutant!("mutant_session_done_despite_background") || *background == 0;
            // Mutant (`mutant_session_done_twice_per_prompt`): `told` is not checked.
            let untold =
                bosun_mutant::mutant!("mutant_session_done_twice_per_prompt") || !turn.told;
            let Some(began) = turn.began_ms else {
                return Outcome::Nothing;
            };
            let elapsed_ms = now_ms.saturating_sub(began);
            // Mutant (`mutant_session_done_under_threshold`): the threshold is ignored.
            let long = bosun_mutant::mutant!("mutant_session_done_under_threshold")
                || elapsed_ms >= done_after_ms;
            if idle && untold && long {
                turn.told = true;
                Outcome::Done { elapsed_ms }
            } else {
                Outcome::Nothing
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AFTER: i64 = 90_000;

    fn waiting(kind: &str) -> Hook {
        Hook::Waiting {
            kind: kind.to_owned(),
        }
    }

    const IDLE: Hook = Hook::Stopped { background: 0 };

    #[test]
    fn a_long_prompt_ending_with_nothing_in_the_background_is_one_done() {
        let mut turn = Turn::default();
        assert_eq!(
            on_hook(&mut turn, &Hook::Prompt, AFTER, 1_000),
            Outcome::Nothing
        );
        assert_eq!(
            on_hook(&mut turn, &IDLE, AFTER, 101_000),
            Outcome::Done {
                elapsed_ms: 100_000
            }
        );
        assert_eq!(
            on_hook(&mut turn, &IDLE, AFTER, 102_000),
            Outcome::Nothing,
            "a second stop of the same prompt"
        );
        assert_eq!(
            on_hook(&mut turn, &Hook::Prompt, AFTER, 200_000),
            Outcome::Nothing
        );
        assert_eq!(
            on_hook(&mut turn, &IDLE, AFTER, 290_000),
            Outcome::Done { elapsed_ms: 90_000 }
        );
    }

    #[test]
    fn a_stop_with_a_task_in_the_background_is_not_done() {
        let mut turn = Turn::default();
        let _ = on_hook(&mut turn, &Hook::Prompt, AFTER, 0);
        assert_eq!(
            on_hook(&mut turn, &Hook::Stopped { background: 1 }, AFTER, 200_000),
            Outcome::Nothing
        );
        // The task ends and the next stop has nothing in flight: that one is the done.
        assert_eq!(
            on_hook(&mut turn, &IDLE, AFTER, 300_000),
            Outcome::Done {
                elapsed_ms: 300_000
            }
        );
    }

    #[test]
    fn a_prompt_shorter_than_the_threshold_is_not_done() {
        let mut turn = Turn::default();
        let _ = on_hook(&mut turn, &Hook::Prompt, AFTER, 0);
        assert_eq!(on_hook(&mut turn, &IDLE, AFTER, 89_999), Outcome::Nothing);
        // An unknown start (the daemon restarted during the prompt) is no done either.
        let mut restarted = Turn::default();
        assert_eq!(
            on_hook(&mut restarted, &IDLE, AFTER, 1_000_000),
            Outcome::Nothing
        );
    }

    #[test]
    fn a_question_and_a_permission_prompt_are_one_needs_you_and_an_idle_reminder_after_done_is_dropped()
     {
        let mut turn = Turn::default();
        let _ = on_hook(&mut turn, &Hook::Prompt, AFTER, 0);
        assert_eq!(
            on_hook(&mut turn, &waiting("question"), AFTER, 10_000),
            Outcome::NeedsYou {
                kind: "question".to_owned()
            }
        );
        assert_eq!(
            on_hook(&mut turn, &waiting("permission_prompt"), AFTER, 11_000),
            Outcome::Nothing,
            "the same prompt"
        );
        for ignored in IGNORED {
            assert_eq!(
                on_hook(&mut turn, &waiting(ignored), AFTER, 50_000),
                Outcome::Nothing,
                "{ignored}"
            );
        }
        assert_eq!(
            on_hook(&mut turn, &waiting("some_new_kind"), AFTER, 50_000),
            Outcome::NeedsYou {
                kind: "some_new_kind".to_owned()
            },
            "an unknown kind is a needs you"
        );
        assert_eq!(
            on_hook(&mut turn, &IDLE, AFTER, 120_000),
            Outcome::Done {
                elapsed_ms: 120_000
            }
        );
        assert_eq!(
            on_hook(&mut turn, &waiting(IDLE_PROMPT), AFTER, 180_000),
            Outcome::Nothing,
            "an idle reminder after the done"
        );
        assert_eq!(
            on_hook(&mut turn, &waiting("permission_prompt"), AFTER, 181_000),
            Outcome::NeedsYou {
                kind: "permission_prompt".to_owned()
            }
        );
        // A new prompt: its idle reminder, before any done, is a needs you.
        let _ = on_hook(&mut turn, &Hook::Prompt, AFTER, 300_000);
        assert_eq!(
            on_hook(&mut turn, &waiting(IDLE_PROMPT), AFTER, 301_000),
            Outcome::NeedsYou {
                kind: IDLE_PROMPT.to_owned()
            }
        );
    }
}
