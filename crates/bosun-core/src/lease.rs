//! Resource leases of #8: a pure model of who holds what and who waits for what.
//!
//! A [`Resource`] has a name, a capacity (1 is exclusive) and a [`Scope`]. A holder is an
//! opaque key (the shim's process key later); the model compares holders and never interprets
//! them. The model performs no I/O and reads no clock: the caller passes the time (in its own
//! units) and, to [`Leases::release_stale`], the liveness of holders.
//!
//! - [`Leases::acquire`] files a request for a set of resources. A holder files at most one
//!   request and never acquires more while it holds something.
//! - [`Leases::step`] advances one holder's request by one resource, the unit of the real
//!   implementation (one row, one transaction). Resources are taken in one fixed global order,
//!   by name, whatever order the request listed them in; two requests for the same pair can
//!   therefore never each hold one of it, and never deadlock.
//! - The request is granted when it has taken every resource it needs: all or nothing. There is
//!   no hold-and-wait (#121): an attempt that finds one of its resources without a free slot
//!   returns everything it took in this attempt, takes none of the set, and queues on the whole
//!   set; its next attempt starts again from the first resource.
//! - Every resource's queue is ordered by filing, first come first served, and a request that
//!   was refused waits in the queue of every resource it needs, so a request needing two
//!   resources is not starved by a stream of one-resource requests: they queue behind it.
//!   [`Leases::serve`] runs one attempt for every request in arrival order.
//! - Each grant records the request's wait, from its filing to its grant, for every resource it
//!   needed ([`Leases::waits`]).
//! - A resource can be blocked ([`Leases::block`]: a device watched or quarantined after a run,
//!   #206): it has no free slot for anyone, so a request that needs it backs off and keeps its
//!   place in every queue, while the holders that hold it already keep it. Unblocking changes
//!   nothing by itself: the caller's next [`Leases::serve`] grants in filing order.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt;

/// What a resource is shared within.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Scope {
    /// The whole machine (a build cache, the CPU).
    Machine,
    /// One identity (a provider account and its quota).
    Identity,
    /// One repository (its working tree, its target branch).
    Repository,
}

/// A leasable resource.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resource {
    /// The name, unique in a [`Leases`]; it fixes the global order resources are taken in.
    pub name: String,
    /// How many holders may hold it at once; 1 is exclusive.
    pub capacity: usize,
    /// What it is shared within.
    pub scope: Scope,
}

impl Resource {
    /// A resource named `name`.
    #[must_use]
    pub fn new(name: impl Into<String>, capacity: usize, scope: Scope) -> Self {
        Self {
            name: name.into(),
            capacity,
            scope,
        }
    }
}

/// A request or a table the model refuses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LeaseError {
    /// Two resources share a name.
    DuplicateResource(String),
    /// A resource has capacity 0.
    ZeroCapacity(String),
    /// A request names a resource the table does not have.
    UnknownResource(String),
    /// A request needs nothing.
    NoNeeds,
    /// The holder already holds a lease or has a request pending.
    AlreadyHolding,
}

impl fmt::Display for LeaseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DuplicateResource(name) => write!(f, "resource `{name}` is declared twice"),
            Self::ZeroCapacity(name) => write!(f, "resource `{name}` has capacity 0"),
            Self::UnknownResource(name) => write!(f, "unknown resource `{name}`"),
            Self::NoNeeds => f.write_str("a request must need at least one resource"),
            Self::AlreadyHolding => {
                f.write_str("the holder already holds a lease or has a request pending")
            }
        }
    }
}

impl std::error::Error for LeaseError {}

/// What one [`Leases::step`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// The holder has no pending request (none filed, or already granted).
    Idle,
    /// The holder took this resource; the request needs more.
    Took(String),
    /// The holder took its last resource: the request is granted.
    Granted,
    /// This resource has no free slot for the holder yet: the attempt returned what it took and
    /// the holder queues on its whole set.
    Blocked(String),
}

/// A granted request's wait for one of the resources it needed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wait<H> {
    /// The holder.
    pub holder: H,
    /// One resource the request needed.
    pub resource: String,
    /// From the request's filing to its grant, in the caller's time units.
    pub waited: i64,
}

#[derive(Debug, Clone)]
struct Slot<H> {
    resource: Resource,
    holders: Vec<H>,
    /// Holders waiting for this resource, with their requests' filing numbers, in filing
    /// order: first come first served.
    queue: VecDeque<(u64, H)>,
    /// No one is granted it while it is blocked ([`Leases::block`]).
    blocked: bool,
}

impl<H: Clone + Eq> Slot<H> {
    /// Queues `holder` (filed as `seq`) in filing order, unless it is queued already.
    fn enqueue(&mut self, seq: u64, holder: &H) {
        if self.queue.iter().any(|(_, h)| h == holder) {
            return;
        }
        let at = self.queue.partition_point(|&(s, _)| s < seq);
        self.queue.insert(at, (seq, holder.clone()));
    }
}

#[derive(Debug, Clone)]
struct Request<H> {
    holder: H,
    /// The filing number: the order the queues serve requests in.
    seq: u64,
    /// The resources in the order they are taken.
    order: Vec<String>,
    /// How many of `order` this attempt has taken.
    taken: usize,
    filed: i64,
}

/// The lease table: resources, their holders and the pending requests.
#[derive(Debug, Clone)]
pub struct Leases<H> {
    slots: BTreeMap<String, Slot<H>>,
    /// Pending requests, in arrival order.
    pending: Vec<Request<H>>,
    /// The next request's filing number.
    next_seq: u64,
    waits: Vec<Wait<H>>,
}

impl<H: Clone + Eq> Leases<H> {
    /// A table of `resources`, none held.
    ///
    /// # Errors
    /// A duplicate name or a capacity of 0.
    pub fn new(resources: impl IntoIterator<Item = Resource>) -> Result<Self, LeaseError> {
        let mut slots = BTreeMap::new();
        for resource in resources {
            if resource.capacity == 0 {
                return Err(LeaseError::ZeroCapacity(resource.name));
            }
            if slots.contains_key(&resource.name) {
                return Err(LeaseError::DuplicateResource(resource.name));
            }
            slots.insert(
                resource.name.clone(),
                Slot {
                    resource,
                    holders: Vec::new(),
                    queue: VecDeque::new(),
                    blocked: false,
                },
            );
        }
        Ok(Self {
            slots,
            pending: Vec::new(),
            next_seq: 0,
            waits: Vec::new(),
        })
    }

    /// The resource named `name`.
    #[must_use]
    pub fn resource(&self, name: &str) -> Option<&Resource> {
        self.slots.get(name).map(|s| &s.resource)
    }

    /// Blocks the resource named `name` (`blocked`) or unblocks it: while it is blocked no
    /// request is granted it, and the requests that need it keep their places in its queue.
    /// Its holders keep it. Returns false for an unknown name.
    pub fn block(&mut self, name: &str, blocked: bool) -> bool {
        let Some(slot) = self.slots.get_mut(name) else {
            return false;
        };
        slot.blocked = blocked;
        true
    }

    /// Whether the resource named `name` is blocked ([`Leases::block`]).
    #[must_use]
    pub fn is_blocked(&self, name: &str) -> bool {
        self.slots.get(name).is_some_and(|s| s.blocked)
    }

    /// Files `holder`'s request for every resource in `needs` (duplicates count once) at `now`.
    /// Nothing is taken yet: [`Leases::step`] or [`Leases::serve`] takes it.
    ///
    /// # Errors
    /// An unknown resource, an empty `needs`, or a holder that already holds a lease or has a
    /// request pending.
    pub fn acquire<S: AsRef<str>>(
        &mut self,
        holder: H,
        needs: &[S],
        now: i64,
    ) -> Result<(), LeaseError> {
        if needs.is_empty() {
            return Err(LeaseError::NoNeeds);
        }
        if let Some(unknown) = needs.iter().find(|n| !self.slots.contains_key(n.as_ref())) {
            return Err(LeaseError::UnknownResource(unknown.as_ref().to_owned()));
        }
        if self.is_pending(&holder) || !self.holds(&holder).is_empty() {
            return Err(LeaseError::AlreadyHolding);
        }
        let order: Vec<String> = if bosun_mutant::mutant!("mutant_lease_one_by_one") {
            // Mutant (`mutant_lease_one_by_one`): resources are taken one by one in the order
            // the request lists them, not in the global order.
            let mut seen = BTreeSet::new();
            needs
                .iter()
                .map(|n| n.as_ref().to_owned())
                .filter(|n| seen.insert(n.clone()))
                .collect()
        } else {
            needs
                .iter()
                .map(|n| n.as_ref().to_owned())
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect()
        };
        let seq = self.next_seq;
        self.next_seq += 1;
        self.pending.push(Request {
            holder,
            seq,
            order,
            taken: 0,
            filed: now,
        });
        Ok(())
    }

    /// Advances `holder`'s pending request by one resource at `now`.
    ///
    /// A resource without a free slot for the holder ends the attempt: the request returns
    /// every resource it took in this attempt and queues on its whole set ([`Step::Blocked`]).
    ///
    /// # Panics
    /// Never: [`Leases::acquire`] files only requests for resources the table has.
    pub fn step(&mut self, holder: &H, now: i64) -> Step {
        let Some(index) = self.pending.iter().position(|r| &r.holder == holder) else {
            return Step::Idle;
        };
        let request = &self.pending[index];
        let seq = request.seq;
        let name = request.order[request.taken].clone();
        let slot = self
            .slots
            .get_mut(&name)
            .expect("acquire checked every resource exists");
        slot.enqueue(seq, holder);
        // The first `free` holders in the queue may take a slot; the rest wait their turn. A
        // blocked resource has no free slot.
        // Mutant (`mutant_lease_blocked_still_grants`): `blocked` is ignored.
        let free = if slot.blocked && !bosun_mutant::mutant!("mutant_lease_blocked_still_grants") {
            0
        } else {
            slot.resource.capacity.saturating_sub(slot.holders.len())
        };
        let turn = slot.queue.iter().position(|(_, h)| h == holder);
        if turn.is_none_or(|t| t >= free) {
            self.back_off(index);
            return Step::Blocked(name);
        }
        slot.queue.retain(|(_, h)| h != holder);
        slot.holders.push(holder.clone());
        let request = &mut self.pending[index];
        request.taken += 1;
        if request.taken < request.order.len() {
            return Step::Took(name);
        }
        let request = self.pending.remove(index);
        let waited = now - request.filed;
        self.waits
            .extend(request.order.into_iter().map(|resource| Wait {
                holder: request.holder.clone(),
                resource,
                waited,
            }));
        Step::Granted
    }

    /// Ends the attempt of the pending request at `index`: it returns what it took in this
    /// attempt and waits in the queue of every resource it needs, in filing order.
    fn back_off(&mut self, index: usize) {
        let request = &mut self.pending[index];
        let returned = if bosun_mutant::mutant!("mutant_lease_hold_and_wait") {
            // Mutant (`mutant_lease_hold_and_wait`): the attempt keeps what it took and waits
            // for the rest.
            0
        } else {
            std::mem::take(&mut request.taken)
        };
        let request = &self.pending[index];
        for (i, name) in request.order.iter().enumerate() {
            let slot = self
                .slots
                .get_mut(name)
                .expect("acquire checked every resource exists");
            if i < returned {
                slot.holders.retain(|h| h != &request.holder);
            }
            if i >= request.taken {
                slot.enqueue(request.seq, &request.holder);
            }
        }
    }

    /// Runs one attempt for every pending request in arrival order, and again while any is
    /// granted; returns the holders granted, in grant order.
    pub fn serve(&mut self, now: i64) -> Vec<H> {
        let mut granted = Vec::new();
        loop {
            let mut moved = false;
            let holders: Vec<H> = self.pending.iter().map(|r| r.holder.clone()).collect();
            for holder in holders {
                // One attempt: step until the request is granted or refused.
                loop {
                    match self.step(&holder, now) {
                        Step::Took(_) => {}
                        Step::Granted => {
                            moved = true;
                            granted.push(holder);
                            break;
                        }
                        Step::Idle | Step::Blocked(_) => break,
                    }
                }
            }
            if !moved {
                return granted;
            }
        }
    }

    /// Releases everything `holder` holds and withdraws its pending request. Returns whether
    /// there was anything to release.
    pub fn release(&mut self, holder: &H) -> bool {
        let mut released = false;
        let before = self.pending.len();
        self.pending.retain(|r| &r.holder != holder);
        released |= self.pending.len() != before;
        for slot in self.slots.values_mut() {
            let (holders, queue) = (slot.holders.len(), slot.queue.len());
            slot.holders.retain(|h| h != holder);
            slot.queue.retain(|(_, h)| h != holder);
            released |= slot.holders.len() != holders || slot.queue.len() != queue;
        }
        released
    }

    /// Releases every lease and request whose holder `alive` says is gone; returns those
    /// holders. A live holder's leases are kept.
    pub fn release_stale(&mut self, alive: impl Fn(&H) -> bool) -> Vec<H> {
        if bosun_mutant::mutant!("mutant_lease_keep_dead_holder") {
            // Mutant (`mutant_lease_keep_dead_holder`): a dead holder's leases are kept.
            return Vec::new();
        }
        let mut dead: Vec<H> = Vec::new();
        let known = self
            .slots
            .values()
            .flat_map(|s| s.holders.iter().chain(s.queue.iter().map(|(_, h)| h)))
            .chain(self.pending.iter().map(|r| &r.holder));
        for holder in known {
            if !dead.contains(holder) && !alive(holder) {
                dead.push(holder.clone());
            }
        }
        for holder in &dead {
            self.release(holder);
        }
        dead
    }

    /// The resources `holder` holds (granted or taken by its pending request), by name.
    #[must_use]
    pub fn holds(&self, holder: &H) -> Vec<&str> {
        self.slots
            .iter()
            .filter(|(_, s)| s.holders.contains(holder))
            .map(|(name, _)| name.as_str())
            .collect()
    }

    /// `holder` has a request pending (filed and not yet granted).
    #[must_use]
    pub fn is_pending(&self, holder: &H) -> bool {
        self.pending.iter().any(|r| &r.holder == holder)
    }

    /// `holder` holds a granted lease: it holds something and has no request pending.
    #[must_use]
    pub fn is_granted(&self, holder: &H) -> bool {
        !self.is_pending(holder) && !self.holds(holder).is_empty()
    }

    /// The holders of the resource named `name`.
    #[must_use]
    pub fn holders(&self, name: &str) -> &[H] {
        self.slots.get(name).map_or(&[], |s| s.holders.as_slice())
    }

    /// The holders whose requests wait in the queue of the resource named `name`, in filing
    /// order: a refused request waits in the queue of every resource it needs.
    pub fn queue(&self, name: &str) -> impl Iterator<Item = &H> {
        self.slots
            .get(name)
            .into_iter()
            .flat_map(|s| s.queue.iter().map(|(_, h)| h))
    }

    /// Every granted request's wait per resource, in grant order.
    #[must_use]
    pub fn waits(&self) -> &[Wait<H>] {
        &self.waits
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NONE: [&str; 0] = [];

    fn table(resources: &[(&str, usize)]) -> Leases<&'static str> {
        Leases::new(
            resources
                .iter()
                .map(|&(name, capacity)| Resource::new(name, capacity, Scope::Machine)),
        )
        .unwrap()
    }

    #[test]
    fn two_items_wanting_the_same_pair_never_deadlock() {
        const BOUND: usize = 100;
        let mut leases = table(&[("a", 1), ("b", 1)]);
        leases.acquire("one", &["a", "b"], 0).unwrap();
        leases.acquire("two", &["b", "a"], 0).unwrap();
        let mut done: Vec<&str> = Vec::new();
        let mut steps = 0;
        // The first step that found each holder holding one of the pair.
        let mut split: Option<usize> = None;
        // The holders take turns; a granted holder does its work and releases on its next turn.
        while done.len() < 2 {
            assert!(
                steps < BOUND,
                "no grant for both within {BOUND} steps: deadlock"
            );
            let holder = ["one", "two"][steps % 2];
            let now = i64::try_from(steps).unwrap();
            steps += 1;
            if done.contains(&holder) {
                continue;
            }
            if leases.is_granted(&holder) {
                leases.release(&holder);
                done.push(holder);
                continue;
            }
            leases.step(&holder, now);
            assert!(
                !(leases.is_granted(&"one") && leases.is_granted(&"two")),
                "both granted at once"
            );
            let (one, two) = (leases.holds(&"one"), leases.holds(&"two"));
            if one.len() == 1 && two.len() == 1 {
                split.get_or_insert(steps);
            }
        }
        assert_eq!(split, None, "a step found each holding one of the pair");
        assert_eq!(done, ["one", "two"]);
    }

    #[test]
    fn an_attempt_that_finds_one_resource_held_takes_none_of_the_set() {
        let mut leases = table(&[("a", 1), ("b", 1)]);
        leases.acquire("g", &["b"], 0).unwrap();
        assert_eq!(leases.serve(0), ["g"]);
        leases.acquire("x", &["b", "a"], 1).unwrap();
        assert_eq!(leases.step(&"x", 1), Step::Took("a".to_owned()));
        // `b` is held: the attempt returns `a` rather than hold it while it waits.
        assert_eq!(leases.step(&"x", 1), Step::Blocked("b".to_owned()));
        assert_eq!(leases.holds(&"x"), NONE);
        assert_eq!(leases.holders("a"), NONE);
        // It queues on the whole set: a later request for `a` alone waits behind it.
        leases.acquire("y", &["a"], 2).unwrap();
        assert_eq!(leases.serve(2), NONE);
        assert_eq!(leases.queue("a").copied().collect::<Vec<_>>(), ["x", "y"]);
        assert_eq!(leases.queue("b").copied().collect::<Vec<_>>(), ["x"]);
        assert_eq!(leases.queue("none").count(), 0);
        assert_eq!(leases.holds(&"x"), NONE);
        assert_eq!(leases.holds(&"y"), NONE);
        leases.release(&"g");
        assert_eq!(leases.serve(3), ["x"]);
        assert_eq!(leases.holds(&"x"), ["a", "b"]);
        leases.release(&"x");
        assert_eq!(leases.serve(4), ["y"]);
    }

    #[test]
    fn a_lease_whose_holder_is_gone_is_released() {
        let mut leases = table(&[("a", 1), ("b", 1)]);
        leases.acquire("dead", &["a"], 0).unwrap();
        leases.acquire("live", &["b"], 0).unwrap();
        assert_eq!(leases.serve(0), ["dead", "live"]);
        leases.acquire("waiting", &["a"], 1).unwrap();
        assert_eq!(leases.serve(1), NONE);

        let released = leases.release_stale(|h| *h != "dead");
        assert_eq!(released, ["dead"]);
        assert_eq!(leases.holds(&"dead"), NONE);
        assert_eq!(leases.holds(&"live"), ["b"]);
        assert_eq!(leases.serve(5), ["waiting"]);
        assert_eq!(leases.holders("a"), ["waiting"]);
        assert!(leases.is_granted(&"live"));
    }

    /// A blocked resource is granted to no one; its queue keeps its filing order, and once it is
    /// unblocked the next `serve` grants the first filed. `mutant_lease_blocked_still_grants`
    /// grants B while `r` is blocked.
    #[test]
    fn a_blocked_resource_grants_no_one_and_keeps_its_queue() {
        let mut leases = table(&[("r", 1)]);
        leases.acquire("A", &["r"], 0).unwrap();
        assert_eq!(leases.serve(0), ["A"]);
        leases.acquire("B", &["r"], 1).unwrap();
        leases.acquire("C", &["r"], 2).unwrap();
        assert_eq!(leases.serve(2), NONE);
        assert!(leases.block("r", true));
        assert!(!leases.block("none", true));
        assert!(leases.is_blocked("r"));
        // Its holder keeps it while it is blocked.
        assert_eq!(leases.holders("r"), ["A"]);
        leases.release(&"A");
        assert_eq!(leases.serve(3), NONE);
        assert_eq!(leases.holders("r"), NONE);
        assert_eq!(leases.queue("r").copied().collect::<Vec<_>>(), ["B", "C"]);
        assert!(leases.is_pending(&"B") && leases.is_pending(&"C"));
        assert!(leases.block("r", false));
        assert_eq!(leases.serve(4), ["B"]);
        assert_eq!(leases.holders("r"), ["B"]);
        assert_eq!(leases.queue("r").copied().collect::<Vec<_>>(), ["C"]);
    }

    #[test]
    fn a_resource_of_capacity_two_admits_two_holders_and_queues_the_third() {
        let mut leases = table(&[("cpu", 2)]);
        for holder in ["x", "y", "z"] {
            leases.acquire(holder, &["cpu"], 0).unwrap();
        }
        assert_eq!(leases.serve(0), ["x", "y"]);
        assert!(leases.is_pending(&"z"));
        leases.release(&"x");
        assert_eq!(leases.serve(1), ["z"]);
        assert_eq!(leases.holders("cpu"), ["y", "z"]);
    }

    #[test]
    fn each_grant_records_its_wait_per_resource() {
        let mut leases = table(&[("a", 1), ("b", 1)]);
        leases.acquire("first", &["a"], 10).unwrap();
        assert_eq!(leases.serve(10), ["first"]);
        leases.acquire("second", &["b", "a"], 12).unwrap();
        assert_eq!(leases.serve(12), NONE);
        leases.release(&"first");
        assert_eq!(leases.serve(19), ["second"]);
        let waits: Vec<(&str, &str, i64)> = leases
            .waits()
            .iter()
            .map(|w| (w.holder, w.resource.as_str(), w.waited))
            .collect();
        assert_eq!(
            waits,
            [("first", "a", 0), ("second", "a", 7), ("second", "b", 7)]
        );
    }

    #[test]
    fn a_request_for_two_is_not_starved_by_requests_for_one() {
        let mut leases = table(&[("a", 1), ("b", 1)]);
        leases.acquire("blocker", &["b"], 0).unwrap();
        assert_eq!(leases.serve(0), ["blocker"]);
        leases.acquire("pair", &["a", "b"], 1).unwrap();
        assert_eq!(leases.serve(1), NONE);
        // A stream of one-resource requests for `b` arrives while `pair` waits for it.
        leases.acquire("single", &["b"], 2).unwrap();
        assert_eq!(leases.serve(2), NONE);
        leases.release(&"blocker");
        assert_eq!(leases.serve(3), ["pair"]);
        assert!(leases.is_pending(&"single"));
    }

    #[test]
    fn a_holder_never_acquires_more_while_it_holds_something() {
        let mut leases = table(&[("a", 1), ("b", 1)]);
        leases.acquire("h", &["a"], 0).unwrap();
        assert_eq!(
            leases.acquire("h", &["b"], 0),
            Err(LeaseError::AlreadyHolding)
        );
        leases.serve(0);
        assert_eq!(
            leases.acquire("h", &["b"], 0),
            Err(LeaseError::AlreadyHolding)
        );
        assert_eq!(
            leases.acquire("g", &["c"], 0),
            Err(LeaseError::UnknownResource("c".to_owned()))
        );
        assert_eq!(leases.acquire("g", &NONE, 0), Err(LeaseError::NoNeeds));
    }

    #[test]
    fn a_table_refuses_duplicate_names_and_zero_capacity() {
        let dup = Leases::<u32>::new([
            Resource::new("a", 1, Scope::Identity),
            Resource::new("a", 1, Scope::Repository),
        ]);
        assert_eq!(
            dup.unwrap_err(),
            LeaseError::DuplicateResource("a".to_owned())
        );
        let zero = Leases::<u32>::new([Resource::new("a", 0, Scope::Machine)]);
        assert_eq!(zero.unwrap_err(), LeaseError::ZeroCapacity("a".to_owned()));
    }
}
