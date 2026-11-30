//! A repository removed from the configuration while its loop runs (#186, #10): it claims
//! nothing new, its item in flight goes to Needs you as a configuration change, and its loop
//! stops once nothing of it is in flight and its board writes are sent.

use std::sync::atomic::AtomicBool;

use bosun_queue::{Changes, Cursor, Owned, QueueError};

use crate::slots::SlotState;

use super::*;

/// How long the item may take.
const LIMIT: Duration = Duration::from_secs(180);

/// Two Ready cards; once card 1's session runs, `[repo.demo]` leaves the configuration (it is
/// renamed `alpha`, which has no loop). Card 1 ends Needs you (`config_changed`) with its
/// session killed before it was let go on; card 2 is never claimed over many polls; then the
/// loop ends, with card 1's Needs-you column sent to the board first
/// (`mutant_loop_removed_repo_keeps_item` takes the removal for no change, so card 1 runs on).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_removed_repository_claims_nothing_new_and_its_item_in_flight_needs_you() {
    let mut scene = Scene::new().await;
    let (started, go) = (scene.path("started"), scene.path("go"));
    scene.write_board(&[
        card(1, "First", "test -f done.txt", "Item 1."),
        card(2, "Second", "true", "Item 2."),
    ]);
    scene.script(
        1,
        &[
            format!("write {} x", started.display()),
            format!("wait {}", go.display()),
            "commit done.txt done".to_owned(),
        ],
    );
    let (task, watcher) = scene.start(None);

    wait_for("card 1's session to start", LIMIT, async || {
        started.exists() || terminal(scene.state(1).await)
    })
    .await;
    assert!(started.exists(), "{:?}", scene.state(1).await);

    // The configuration without `[repo.demo]`: the same repository named otherwise.
    scene.name = "alpha".to_owned();
    let without = scene.config_text("'docs/frozen'");
    scene.name = "demo".to_owned();
    std::fs::write(&scene.config_path, without).unwrap();

    // Not `ended`: the mutant keeps the item waiting for `go` forever.
    wait_for("card 1 to end", LIMIT, async || {
        terminal(scene.state(1).await)
    })
    .await;
    assert_eq!(
        scene.state(1).await,
        Some(State::NeedsYou(Reason::ConfigChanged))
    );
    assert!(!go.exists(), "the session was never let go on");

    // At least five of the loop's polls (50 ms each), with room to spare.
    for _ in 0..20 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        let claims: Vec<_> = scene
            .store
            .reader()
            .transitions(&ItemId::new("demo#2"))
            .await
            .unwrap()
            .into_iter()
            .filter(|t| t.cause == "claim")
            .collect();
        assert!(claims.is_empty(), "card 2 was claimed: {claims:?}");
    }
    wait_for("the loop to end", LIMIT, async || task.is_finished()).await;
    let cards = scene.cards();
    let first = cards
        .iter()
        .find(|c| c.id.0 == 1)
        .expect("card 1 is on the board");
    assert_eq!(first.column, Column::NeedsYou, "{cards:?}");
    task.await.unwrap();
    watcher.abort();
}

/// The scene's board, whose writes fail while `refuse` is set: the removed repository's board
/// writes wait in its outbox, so its loop does not end.
struct Refusing {
    inner: board::Shared,
    refuse: Arc<AtomicBool>,
}

impl Refusing {
    fn write(&self) -> Result<(), QueueError> {
        if self.refuse.load(Ordering::SeqCst) {
            return Err(QueueError::Remote("the board refuses writes".to_owned()));
        }
        Ok(())
    }
}

impl Queue for Refusing {
    fn poll(&self, cursor: Option<&Cursor>) -> Result<Changes, QueueError> {
        self.inner.poll(cursor)
    }

    fn project(
        &self,
        item: bosun_queue::ItemId,
        state: Owned,
        note: Option<&str>,
    ) -> Result<(), QueueError> {
        self.write()?;
        self.inner.project(item, state, note)
    }

    fn comment(&self, item: bosun_queue::ItemId, body: &str, key: &str) -> Result<(), QueueError> {
        self.write()?;
        self.inner.comment(item, body, key)
    }

    fn upsert_comment(
        &self,
        item: bosun_queue::ItemId,
        key: &str,
        body: &str,
    ) -> Result<(), QueueError> {
        self.write()?;
        self.inner.upsert_comment(item, key, body)
    }

    fn add_label(&self, item: bosun_queue::ItemId, label: &str) -> Result<(), QueueError> {
        self.write()?;
        self.inner.add_label(item, label)
    }

    fn remove_label(&self, item: bosun_queue::ItemId, label: &str) -> Result<(), QueueError> {
        self.write()?;
        self.inner.remove_label(item, label)
    }

    fn lint_target(&self, item: bosun_queue::ItemId) -> Result<Card, QueueError> {
        self.inner.lint_target(item)
    }
}

/// Two repositories of identity `test` (`sessions = 1`) sharing one `Control`: `demo`'s card 1
/// runs and waits; `[repo.demo]` leaves its configuration with `demo`'s board writes failing,
/// so its loop waits to end. `demo#1` ends Needs you, and `other`'s Ready card is claimed and
/// ends Done meanwhile, long before the grace. `mutant_loop_removed_seat_frozen` leaves
/// `demo`'s released seat `Starting`, and `other` claims nothing while `demo`'s loop runs on.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_removed_repository_does_not_hold_its_identitys_other_repositories_back() {
    let mut demo = Scene::new().await;
    let mut other = Scene::new().await;
    other.name = "other".to_owned();
    std::fs::write(&other.config_path, other.config_text("'docs/frozen'")).unwrap();
    other.control = demo.control.clone();
    let deadline = SceneDeadline::new(LIMIT);
    let (started, go) = (demo.path("started"), demo.path("go"));
    demo.write_board(&[card(1, "First", "test -f done.txt", "Item 1.")]);
    demo.script(
        1,
        &[
            format!("write {} x", started.display()),
            format!("wait {}", go.display()),
            "commit done.txt done".to_owned(),
        ],
    );
    other.write_board(&[]);
    other.script(1, &["commit one.txt one".to_owned()]);
    let refuse = Arc::new(AtomicBool::new(false));
    let queue = Arc::new(Refusing {
        inner: demo.queue(),
        refuse: refuse.clone(),
    });
    let mut tasks = vec![demo.start_with(None, queue), other.start(None)];

    wait_file_by(&started, &deadline).await;
    // `other`'s card comes once `demo#1` holds the identity's one slot.
    other.write_board(&[card(1, "Other", "test -f one.txt", "Item one.")]);

    // The configuration without `[repo.demo]`: the same repository named otherwise.
    refuse.store(true, Ordering::SeqCst);
    demo.name = "alpha".to_owned();
    let without = demo.config_text("'docs/frozen'");
    demo.name = "demo".to_owned();
    std::fs::write(&demo.config_path, without).unwrap();

    let state = ended_by(&demo, 1, &deadline).await;
    assert_eq!(state, State::NeedsYou(Reason::ConfigChanged));
    let state = ended_by(&other, 1, &deadline).await;
    assert!(matches!(state, State::Done(_)), "other#1: {state:?}");
    assert!(
        !tasks[0].0.is_finished(),
        "demo's loop waits to end: its board writes are refused"
    );
    assert_ne!(
        demo.control
            .slots_of("test")
            .and_then(|view| view.repos.get("demo").copied()),
        Some(SlotState::Starting)
    );
    for (task, watcher) in tasks.drain(..) {
        task.abort();
        watcher.abort();
        let _ = task.await;
        let _ = watcher.await;
    }
}
