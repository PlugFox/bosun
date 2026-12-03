//! The waits and deadlines of a scene, stretched by `BOSUN_TEST_SLOWDOWN`.

use std::sync::OnceLock;

use super::super::*;

/// The factor of `BOSUN_TEST_SLOWDOWN` for a value of the variable: 1 when it is unset or
/// empty, else the positive integer it holds. Anything else panics, naming the variable and the
/// value.
pub(crate) fn slowdown_of(value: Option<&str>) -> u32 {
    match value {
        None | Some("") => 1,
        Some(text) => match text.parse::<u32>() {
            Ok(factor) if factor > 0 => factor,
            _ => panic!("BOSUN_TEST_SLOWDOWN must be a positive integer, not {text:?}"),
        },
    }
}

/// The factor every scene deadline is multiplied by: `BOSUN_TEST_SLOWDOWN`, read once.
pub(crate) fn slowdown() -> u32 {
    static FACTOR: OnceLock<u32> = OnceLock::new();
    *FACTOR.get_or_init(|| {
        let value = std::env::var_os("BOSUN_TEST_SLOWDOWN")
            .map(|v| v.into_string().expect("BOSUN_TEST_SLOWDOWN is not Unicode"));
        slowdown_of(value.as_deref())
    })
}

/// A scene deadline, stretched by `BOSUN_TEST_SLOWDOWN`.
pub(crate) fn scaled(limit: Duration) -> Duration {
    scaled_by(limit, slowdown())
}

/// `limit` stretched by `factor`: every scene deadline ([`scaled`], [`wait_until`]) is one.
pub(crate) fn scaled_by(limit: Duration, factor: u32) -> Duration {
    // Mutant (`mutant_test_slowdown_ignored`): the factor is ignored.
    if bosun_mutant::mutant!("mutant_test_slowdown_ignored") {
        return limit;
    }
    limit * factor
}

/// Waits until `check` holds; panics after `limit`, stretched by `BOSUN_TEST_SLOWDOWN`.
pub(crate) async fn wait_for(what: &str, limit: Duration, check: impl AsyncFnMut() -> bool) {
    wait_until(what, limit, slowdown(), check).await;
}

/// Waits until `check` holds; panics after `limit` times `factor`.
pub(crate) async fn wait_until(
    what: &str,
    limit: Duration,
    factor: u32,
    mut check: impl AsyncFnMut() -> bool,
) {
    let deadline = Instant::now() + scaled_by(limit, factor);
    while !check().await {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// One deadline for every wait of a scene (#255): a wait gets what is left of it, not a limit
/// of its own, so a scene whose early steps ran slowly on a loaded machine is not failed by a
/// later wait while its whole is still within its limit.
pub(crate) struct SceneDeadline {
    /// When the scene started.
    pub(crate) start: Instant,
    /// When its waits give up.
    pub(crate) at: Instant,
}

impl SceneDeadline {
    /// A deadline `limit` from now, stretched by `BOSUN_TEST_SLOWDOWN`.
    pub(crate) fn new(limit: Duration) -> Self {
        let start = Instant::now();
        Self {
            start,
            at: start + scaled(limit),
        }
    }

    /// When a wait that would end at `own` ends: at the deadline if that is sooner.
    pub(crate) fn cap(&self, own: Instant) -> Instant {
        own.min(self.at)
    }
}

/// Waits until `check` holds; panics, naming `what` and the seconds since the scene started,
/// once `deadline` has passed.
pub(crate) async fn wait_by(
    what: &str,
    deadline: &SceneDeadline,
    mut check: impl AsyncFnMut() -> bool,
) {
    // Mutant (`mutant_test_wait_own_limit`): the wait has a fixed 200 ms of its own instead of
    // what is left of the scene's deadline.
    let until = if bosun_mutant::mutant!("mutant_test_wait_own_limit") {
        Instant::now() + Duration::from_millis(200)
    } else {
        deadline.at
    };
    while !check().await {
        assert!(
            Instant::now() < until,
            "timed out waiting for {what}, {:.1} s into the scene",
            deadline.start.elapsed().as_secs_f64()
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Waits until `path` exists, by the scene's `deadline`.
pub(crate) async fn wait_file_by(path: &Path, deadline: &SceneDeadline) {
    wait_by(&path.display().to_string(), deadline, async || {
        path.exists()
    })
    .await;
}

/// Waits until `path` exists. The limit leaves room for a loaded machine: the whole suite runs
/// its scenes in parallel, and a scene of several items reaches its later ones slowly then.
pub(crate) async fn wait_file(path: &Path) {
    wait_for(
        &path.display().to_string(),
        Duration::from_secs(120),
        async || path.exists(),
    )
    .await;
}

pub(crate) fn terminal(state: Option<State>) -> bool {
    matches!(state, Some(State::Done(_) | State::NeedsYou(_)))
}

/// Waits until the outbox of the scene's repository is empty; names the rows left when it
/// times out.
pub(crate) async fn drained(scene: &Scene) {
    let deadline = Instant::now() + scaled(Duration::from_secs(60));
    loop {
        let rows = outbox::pending(scene.store.reader(), &scene.name)
            .await
            .unwrap();
        if rows.is_empty() {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for the outbox to drain; at {} ms: {rows:#?}",
            scene.clock.wall_ms()
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Waits for item `card` to end; at most `limit`.
pub(crate) async fn ended(scene: &Scene, card: u64, limit: Duration) -> State {
    let mut state = None;
    wait_for(&format!("item {card} to end"), limit, async || {
        state = scene.state(card).await;
        terminal(state)
    })
    .await;
    state.unwrap()
}

/// Waits for item `card` to end, by the scene's `deadline`.
pub(crate) async fn ended_by(scene: &Scene, card: u64, deadline: &SceneDeadline) -> State {
    let mut state = None;
    wait_by(&format!("item {card} to end"), deadline, async || {
        state = scene.state(card).await;
        terminal(state)
    })
    .await;
    state.unwrap()
}

pub(crate) fn modes(runs: &[bosun_store::RunRow]) -> Vec<(u32, SpawnMode)> {
    runs.iter().map(|r| (r.attempt, r.mode)).collect()
}
