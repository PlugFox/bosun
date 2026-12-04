//! The session slots of an identity (#9, #10): the strict repository priority.
//!
//! `identity.<name>.sessions` (default 1) is how many items of the identity's repositories may
//! be in flight at once; `repo.<name>.priority` (default 0) orders its repositories, higher
//! first, equal priorities by the configured name, ascending (byte order). Only repositories of
//! the same identity are compared: nothing of one identity is consulted for another (the
//! cross-identity order is #2's).
//!
//! Each loop of a repository has a [`Seat`] here, from [`crate::control::Control::slot_join`].
//! A seat is in one of four states ([`SlotState`]):
//!
//! - `Starting`: unknown. The loop has joined, or has just given its slot back, and has not
//!   ended a poll since: it may be about to claim, so no other loop of the identity claims.
//! - `Idle`: its last poll did not want a slot (its cards are all blocked, held, refused by
//!   lint or waiting on a failing probe, or there are none), so it never starves a lower loop.
//! - `Wanting`: its last poll reached the claim and was refused only by the slots.
//! - `Held`: it holds a slot, from its claim (or from crash recovery making an item in flight
//!   current) until the item leaves the loop: claimed, running, parked, verifying and landing
//!   alike. No slot is given back while an item waits, so a resume never has to win one again,
//!   and nothing is ever preempted. A parked item keeps its slot (a window limit holds the
//!   whole identity anyway, #269); an item whose claim waits on a lease holds its slot while it
//!   waits; a `pr`-mode item that is Done and waits for its merge has left the loop and holds
//!   none.
//!
//! A claim of repository R ([`Seat::take`]) is granted only when (a) fewer than the limit's
//! slots of the identity are held, (b) every other seat of the identity is known (not
//! `Starting`), and (c) no seat ordered before R is `Wanting`. Refused, R is `Wanting` until
//! its next poll ends ([`Seat::polled`]). Recovery ([`Seat::recovered`]) takes a slot
//! unconditionally, even over the limit (a lowered limit, or a previous daemon without one); no
//! new claim is granted until the identity is under its limit again.
//!
//! Pure: no clock, no I/O. The limit and the priority are reported by the loops at every call,
//! from the live configuration, so a change takes effect at the loop's next poll.

use std::collections::BTreeMap;

use crate::control::Control;

/// Where a repository's loop stands with the slots.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SlotState {
    /// Unknown: joined, or released, and no poll ended since.
    Starting,
    /// Its last poll did not want a slot.
    Idle,
    /// Its last poll would have claimed, and was refused only by the slots.
    Wanting,
    /// It holds a slot: an item of it is in flight.
    Held,
}

/// One repository's seat.
#[derive(Debug)]
struct Entry {
    priority: u32,
    state: SlotState,
    number: u64,
    waiting_card: Option<u64>,
}

/// One identity's seats.
#[derive(Debug, Default)]
struct Seats {
    /// The limit last reported.
    limit: u32,
    /// By repository name.
    repos: BTreeMap<String, Entry>,
}

impl Seats {
    fn held(&self) -> u32 {
        let held = self
            .repos
            .values()
            .filter(|e| e.state == SlotState::Held)
            .count();
        u32::try_from(held).unwrap_or(u32::MAX)
    }

    fn can_take(&self, repo: &str, priority: u32, limit: u32) -> bool {
        // (a) under the limit.
        // Mutant (`mutant_slots_limit_ignored`): the count never refuses.
        let full = self.held() >= limit && !bosun_mutant::mutant!("mutant_slots_limit_ignored");
        let others = || self.repos.iter().filter(|(name, _)| name.as_str() != repo);
        // (b) every other loop of the identity is known.
        // Mutant (`mutant_slots_unknown_ignored`): a seat still starting holds nothing back.
        let unknown = !bosun_mutant::mutant!("mutant_slots_unknown_ignored")
            && others().any(|(_, e)| e.state == SlotState::Starting);
        // (c) no loop ordered before this one wants a slot.
        // Mutant (`mutant_slots_priority_ignored`): the wants of higher loops are ignored.
        let outranked = !bosun_mutant::mutant!("mutant_slots_priority_ignored")
            && others().any(|(name, e)| {
                e.state == SlotState::Wanting && before(e.priority, name, priority, repo)
            });
        !full && !unknown && !outranked
    }
}

/// What `status` shows of an identity's slots.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SlotsView {
    pub(crate) limit: u32,
    pub(crate) held: u32,
    /// Each seated repository's state, by name.
    pub(crate) repos: BTreeMap<String, SlotState>,
}

/// Every identity's seats; [`Control`] holds one behind a mutex.
#[derive(Debug, Default)]
pub(crate) struct Slots {
    identities: BTreeMap<String, Seats>,
    /// The number of the last seat given out.
    counter: u64,
}

/// Whether the seat `(priority, name)` is ordered before `(other_priority, other)`: a higher
/// priority first, then the name, ascending.
fn before(priority: u32, name: &str, other_priority: u32, other: &str) -> bool {
    (std::cmp::Reverse(priority), name) < (std::cmp::Reverse(other_priority), other)
}

impl Slots {
    fn join(&mut self, identity: &str, repo: &str, priority: u32, limit: u32) -> u64 {
        self.counter += 1;
        let number = self.counter;
        let seats = self.identities.entry(identity.to_owned()).or_default();
        seats.limit = limit;
        seats.repos.insert(
            repo.to_owned(),
            Entry {
                priority,
                state: SlotState::Starting,
                number,
                waiting_card: None,
            },
        );
        number
    }

    /// The entry of seat `number`, while it is still its own, with its identity's seats.
    fn own(&mut self, identity: &str, repo: &str, number: u64) -> Option<&mut Seats> {
        let seats = self.identities.get_mut(identity)?;
        let own = seats.repos.get(repo).is_some_and(|e| e.number == number);
        own.then_some(seats)
    }

    fn leave(&mut self, identity: &str, repo: &str, number: u64) {
        let Some(seats) = self.own(identity, repo, number) else {
            return;
        };
        seats.repos.remove(repo);
        if seats.repos.is_empty() {
            self.identities.remove(identity);
        }
    }

    fn recovered(&mut self, identity: &str, repo: &str, number: u64, limit: u32) {
        if let Some(seats) = self.own(identity, repo, number) {
            seats.limit = limit;
            if let Some(entry) = seats.repos.get_mut(repo) {
                entry.state = SlotState::Held;
            }
        }
    }

    fn take(
        &mut self,
        identity: &str,
        repo: &str,
        number: u64,
        priority: u32,
        limit: u32,
        card: u64,
    ) -> bool {
        let Some(seats) = self.own(identity, repo, number) else {
            return false;
        };
        seats.limit = limit;
        if let Some(entry) = seats.repos.get_mut(repo) {
            entry.priority = priority;
            if entry.state == SlotState::Held {
                return true;
            }
        }
        let granted = seats.can_take(repo, priority, limit);
        if let Some(entry) = seats.repos.get_mut(repo) {
            entry.waiting_card = (!granted).then_some(card);
            entry.state = if granted {
                SlotState::Held
            } else {
                SlotState::Wanting
            };
        }
        granted
    }

    fn polled(
        &mut self,
        identity: &str,
        repo: &str,
        number: u64,
        priority: u32,
        limit: u32,
        wanted: bool,
    ) {
        let Some(seats) = self.own(identity, repo, number) else {
            return;
        };
        seats.limit = limit;
        if let Some(entry) = seats.repos.get_mut(repo) {
            entry.priority = priority;
            if entry.state != SlotState::Held {
                if !wanted {
                    entry.waiting_card = None;
                }
                entry.state = if wanted {
                    SlotState::Wanting
                } else {
                    SlotState::Idle
                };
            }
        }
    }

    fn idle(&mut self, identity: &str, repo: &str, number: u64) {
        if let Some(seats) = self.own(identity, repo, number)
            && let Some(entry) = seats.repos.get_mut(repo)
            && entry.state != SlotState::Held
        {
            entry.state = SlotState::Idle;
        }
    }

    fn release(&mut self, identity: &str, repo: &str, number: u64) {
        if let Some(seats) = self.own(identity, repo, number)
            && let Some(entry) = seats.repos.get_mut(repo)
        {
            // Unknown until its next poll ends, so a lower loop cannot slip in before this
            // loop has looked at its next card.
            // Mutant (`mutant_slots_release_known`): the seat is left idle.
            entry.state = if bosun_mutant::mutant!("mutant_slots_release_known") {
                SlotState::Idle
            } else {
                SlotState::Starting
            };
        }
    }

    pub(crate) fn view(&self, identity: &str) -> Option<SlotsView> {
        let seats = self.identities.get(identity)?;
        Some(SlotsView {
            limit: seats.limit,
            held: seats.held(),
            repos: seats
                .repos
                .iter()
                .map(|(name, e)| (name.clone(), e.state))
                .collect(),
        })
    }

    /// The card that passed the last poll's checks and was refused only by slot arbitration.
    #[cfg(feature = "web")]
    pub(crate) fn waiting_card(&self, identity: &str, repo: &str) -> Option<u64> {
        let entry = self.identities.get(identity)?.repos.get(repo)?;
        if entry.state == SlotState::Wanting {
            entry.waiting_card
        } else {
            None
        }
    }

    /// A read of current arbitration for the same candidate, without reserving a slot.
    #[cfg(feature = "web")]
    pub(crate) fn slot_available_for(
        &self,
        identity: &str,
        repo: &str,
        card: u64,
        limit: u32,
    ) -> Option<bool> {
        let seats = self.identities.get(identity)?;
        let entry = seats.repos.get(repo)?;
        (entry.state == SlotState::Wanting && entry.waiting_card == Some(card))
            .then(|| seats.can_take(repo, entry.priority, limit))
    }
}

/// A repository loop's seat in its identity's slots. Dropping it removes the seat, while it is
/// still its own: an aborted loop's late drop never removes its successor's.
#[derive(Debug)]
pub(crate) struct Seat {
    control: Control,
    identity: String,
    repo: String,
    number: u64,
}

impl Seat {
    pub(crate) fn join(
        control: &Control,
        identity: &str,
        repo: &str,
        priority: u32,
        limit: u32,
    ) -> Self {
        let number = control.slots().join(identity, repo, priority, limit);
        Self {
            control: control.clone(),
            identity: identity.to_owned(),
            repo: repo.to_owned(),
            number,
        }
    }

    /// Crash recovery made an item in flight current: the seat holds a slot, whatever the
    /// count.
    pub(crate) fn recovered(&self, limit: u32) {
        self.control
            .slots()
            .recovered(&self.identity, &self.repo, self.number, limit);
    }

    /// Asks for a slot for a claim: granted, the seat holds one; refused, it wants one.
    pub(crate) fn take_for(&self, priority: u32, limit: u32, card: u64) -> bool {
        self.control.slots().take(
            &self.identity,
            &self.repo,
            self.number,
            priority,
            limit,
            card,
        )
    }

    #[cfg(test)]
    fn take(&self, priority: u32, limit: u32) -> bool {
        self.take_for(priority, limit, 1)
    }

    /// A poll ended; `wanted`: it reached the claim and was refused only by the slots.
    pub(crate) fn polled(&self, priority: u32, limit: u32, wanted: bool) {
        self.control.slots().polled(
            &self.identity,
            &self.repo,
            self.number,
            priority,
            limit,
            wanted,
        );
    }

    /// The loop's repository is no longer configured (#10): a seat `Starting` or `Wanting` is
    /// `Idle`, with the priority and limit it last had, so it holds no claim of the identity
    /// back while its loop waits to end; a `Held` seat keeps its slot until its item leaves.
    pub(crate) fn idle(&self) {
        self.control
            .slots()
            .idle(&self.identity, &self.repo, self.number);
    }

    /// The item left the loop: the slot is given back, and the seat is unknown again.
    pub(crate) fn release(&self) {
        self.control
            .slots()
            .release(&self.identity, &self.repo, self.number);
    }
}

impl Drop for Seat {
    fn drop(&mut self) {
        self.control
            .slots()
            .leave(&self.identity, &self.repo, self.number);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seat(control: &Control, repo: &str, priority: u32, limit: u32) -> Seat {
        control.slot_join("me", repo, priority, limit)
    }

    fn state(control: &Control, repo: &str) -> Option<SlotState> {
        control
            .slots_of("me")
            .and_then(|view| view.repos.get(repo).copied())
    }

    #[test]
    fn a_claim_waits_for_a_free_slot_under_the_identitys_limit() {
        let control = Control::default();
        let hi = seat(&control, "hi", 10, 1);
        let lo = seat(&control, "lo", 0, 1);
        hi.polled(10, 1, false);
        lo.polled(0, 1, false);
        assert!(lo.take(0, 1));
        // Mutant (`mutant_slots_limit_ignored`) grants this one.
        assert!(!hi.take(10, 1));
        assert_eq!(state(&control, "hi"), Some(SlotState::Wanting));
        lo.release();
        assert!(!hi.take(10, 1), "lo is unknown until its next poll ends");
        lo.polled(0, 1, false);
        assert!(hi.take(10, 1));
        assert_eq!(control.slots_of("me").unwrap().held, 1);

        let control = Control::default();
        let hi = seat(&control, "hi", 10, 2);
        let lo = seat(&control, "lo", 0, 2);
        hi.polled(10, 2, false);
        lo.polled(0, 2, false);
        assert!(lo.take(0, 2));
        assert!(hi.take(10, 2));
        assert_eq!(control.slots_of("me").unwrap().held, 2);

        // Another identity's seats are not counted against this one's limit, nor this one's
        // against it.
        let control = Control::default();
        let mine = seat(&control, "mine", 0, 1);
        mine.polled(0, 1, false);
        assert!(mine.take(0, 1));
        let theirs = control.slot_join("other", "theirs", 10, 1);
        theirs.polled(10, 1, false);
        assert!(theirs.take(10, 1));
        assert_eq!(control.slots_of("me").unwrap().held, 1);
        assert_eq!(control.slots_of("other").unwrap().held, 1);
    }

    #[test]
    fn a_lower_repository_claims_only_when_no_higher_one_wants_a_slot() {
        let control = Control::default();
        let hi = seat(&control, "hi", 10, 1);
        let mid = seat(&control, "mid", 5, 1);
        let lo = seat(&control, "lo", 0, 1);
        for (s, p) in [(&hi, 10), (&mid, 5), (&lo, 0)] {
            s.polled(p, 1, false);
        }
        assert!(hi.take(10, 1));
        assert!(!mid.take(5, 1));
        assert!(!lo.take(0, 1));
        assert_eq!(state(&control, "mid"), Some(SlotState::Wanting));
        assert_eq!(state(&control, "lo"), Some(SlotState::Wanting));
        hi.release();
        hi.polled(10, 1, false);
        // Mutant (`mutant_slots_priority_ignored`) grants this one.
        assert!(!lo.take(0, 1), "mid wants a slot and comes first");
        assert!(mid.take(5, 1));
        mid.release();
        mid.polled(5, 1, false);
        // A higher loop with nothing claimable holds nothing back.
        assert!(lo.take(0, 1));

        // Ties go by name, ascending.
        let control = Control::default();
        let b = seat(&control, "b", 0, 1);
        let a = seat(&control, "a", 0, 1);
        a.polled(0, 1, true);
        b.polled(0, 1, true);
        assert!(!b.take(0, 1));
        assert!(a.take(0, 1));
    }

    #[test]
    fn a_repository_still_starting_or_just_released_holds_every_claim_back() {
        let control = Control::default();
        let a = seat(&control, "a", 0, 1);
        let b = seat(&control, "b", 0, 1);
        a.polled(0, 1, false);
        // Mutant (`mutant_slots_unknown_ignored`) grants this one.
        assert!(!a.take(0, 1), "b has not polled yet");
        b.recovered(1);
        assert!(!a.take(0, 1), "b's recovered item fills the identity");
        b.release();
        // Mutant (`mutant_slots_release_known`) grants this one.
        assert!(!a.take(0, 1), "b is unknown until its next poll ends");
        b.polled(0, 1, false);
        assert!(a.take(0, 1));
        drop((a, b));
        assert_eq!(control.slots_of("me"), None);

        // Sessions re-attached over the limit.
        let first = seat(&control, "x", 0, 1);
        let second = seat(&control, "y", 0, 1);
        let third = seat(&control, "z", 0, 1);
        first.recovered(1);
        second.recovered(1);
        third.polled(0, 1, false);
        assert_eq!(control.slots_of("me").unwrap().held, 2);
        assert!(!third.take(0, 1));
        first.release();
        first.polled(0, 1, false);
        assert!(!third.take(0, 1), "y still fills the identity");
        second.release();
        second.polled(0, 1, false);
        assert!(third.take(0, 1));
        drop((first, second, third));

        // A dropped seat no longer holds a claim back.
        let a = seat(&control, "a", 0, 1);
        let b = seat(&control, "b", 0, 1);
        a.polled(0, 1, false);
        assert!(!a.take(0, 1));
        drop(b);
        assert!(a.take(0, 1));
        // Dropping a replaced seat leaves its successor in place.
        let old = seat(&control, "c", 0, 1);
        let new = seat(&control, "c", 0, 1);
        drop(old);
        assert_eq!(state(&control, "c"), Some(SlotState::Starting));
        drop(new);
        assert_eq!(state(&control, "c"), None);
    }

    #[test]
    fn a_seat_told_idle_holds_no_claim_back() {
        let control = Control::default();
        let a = seat(&control, "a", 10, 1);
        let b = seat(&control, "b", 0, 1);
        a.polled(10, 1, false);
        b.polled(0, 1, false);
        assert!(a.take(10, 1));
        a.release();
        assert!(!b.take(0, 1), "a is unknown after its release");
        a.idle();
        assert_eq!(state(&control, "a"), Some(SlotState::Idle));
        assert!(b.take(0, 1));

        // A wanting seat told idle wants nothing; a held one keeps its slot.
        assert!(!a.take(10, 1), "b fills the identity");
        assert_eq!(state(&control, "a"), Some(SlotState::Wanting));
        a.idle();
        b.idle();
        assert_eq!(state(&control, "a"), Some(SlotState::Idle));
        assert_eq!(state(&control, "b"), Some(SlotState::Held));
        assert_eq!(control.slots_of("me").unwrap().held, 1);
    }

    #[test]
    fn the_view_shows_the_limit_the_slots_held_and_who_waits() {
        let control = Control::default();
        let held = seat(&control, "held", 10, 1);
        let wanting = seat(&control, "wanting", 5, 1);
        let idle = seat(&control, "idle", 0, 1);
        held.polled(10, 1, false);
        wanting.polled(5, 1, false);
        idle.polled(0, 1, false);
        assert!(held.take(10, 1));
        assert!(!wanting.take(5, 1));
        let _starting = seat(&control, "starting", 0, 1);
        let _theirs = control.slot_join("other", "theirs", 0, 3);
        let view = control.slots_of("me").unwrap();
        assert_eq!(view.limit, 1);
        assert_eq!(view.held, 1);
        assert_eq!(
            view.repos,
            BTreeMap::from([
                ("held".to_owned(), SlotState::Held),
                ("idle".to_owned(), SlotState::Idle),
                ("starting".to_owned(), SlotState::Starting),
                ("wanting".to_owned(), SlotState::Wanting),
            ])
        );
        assert_eq!(control.slots_of("nobody"), None);
        assert_eq!(control.slots_of("other").unwrap().limit, 3);
    }
}
