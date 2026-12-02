//! Opt-in monotonic timings from fixture construction through the scene's assertions.

use std::fmt;
use std::io;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use bosun_proc::{ChildSpec, ContainerId, ProcessKey, Spawned, Tree, WaitFuture};

#[derive(Clone, Copy)]
pub(super) enum Phase {
    FixtureInit,
    ChildSpawn,
    VerdictWait,
}

#[derive(Clone, Copy, Debug, Default)]
struct Sample {
    elapsed: Duration,
    count: usize,
}

#[derive(Debug, Default)]
pub(super) struct PhaseTimes(Mutex<[Sample; 3]>);

impl PhaseTimes {
    pub(super) fn start(&self, phase: Phase) -> Timer<'_> {
        Timer {
            times: self,
            phase,
            started: Instant::now(),
        }
    }

    fn record(&self, phase: Phase, started: Instant, ended: Instant) {
        // Mutant (`mutant_follow_scene_profile_counts_wrong_phase`): a verdict wait
        // contributes to child spawn time instead.
        let phase = if bosun_mutant::mutant!("mutant_follow_scene_profile_counts_wrong_phase")
            && matches!(phase, Phase::VerdictWait)
        {
            Phase::ChildSpawn
        } else {
            phase
        };
        let mut samples = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let sample = &mut samples[phase as usize];
        sample.elapsed += ended.duration_since(started);
        sample.count += 1;
    }

    /// The profiled scenes use `sh -c <command>` only for base and attempt verdicts.
    pub(super) fn track_verdict_wait(
        self: &Arc<Self>,
        spec: &ChildSpec,
        mut spawned: Spawned,
    ) -> Spawned {
        if spec.stdin.is_none() && matches!(spec.args.as_slice(), [flag, _] if flag == "-c") {
            spawned.tree = Box::new(VerdictTree {
                inner: spawned.tree,
                times: self.clone(),
            });
        }
        spawned
    }
}

impl fmt::Display for PhaseTimes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let [init, spawn, verdict] = *self.0.lock().unwrap_or_else(PoisonError::into_inner);
        write!(
            f,
            "fixture_init_ms={:.1} ({}) child_spawn_ms={:.1} ({}) verdict_wait_ms={:.1} ({})",
            init.elapsed.as_secs_f64() * 1_000.0,
            init.count,
            spawn.elapsed.as_secs_f64() * 1_000.0,
            spawn.count,
            verdict.elapsed.as_secs_f64() * 1_000.0,
            verdict.count,
        )
    }
}

pub(super) struct Timer<'a> {
    times: &'a PhaseTimes,
    phase: Phase,
    started: Instant,
}

impl Drop for Timer<'_> {
    fn drop(&mut self) {
        self.times.record(self.phase, self.started, Instant::now());
    }
}

pub(super) struct SceneProfile {
    started: Instant,
    pub(super) times: Arc<PhaseTimes>,
}

impl SceneProfile {
    pub(super) fn enabled() -> Option<Self> {
        (std::env::var("BOSUN_TEST_SCENE_PROFILE").as_deref() == Ok("1")).then(|| Self {
            started: Instant::now(),
            times: Arc::default(),
        })
    }
}

impl Drop for SceneProfile {
    fn drop(&mut self) {
        eprintln!(
            "scene profile: elapsed_ms={:.1} {}",
            self.started.elapsed().as_secs_f64() * 1_000.0,
            self.times,
        );
    }
}

#[derive(Debug)]
struct VerdictTree {
    inner: Box<dyn Tree>,
    times: Arc<PhaseTimes>,
}

impl Tree for VerdictTree {
    fn key(&self) -> ProcessKey {
        self.inner.key()
    }

    fn kill_tree(&mut self) -> io::Result<()> {
        self.inner.kill_tree()
    }

    fn members(&self) -> io::Result<Vec<u32>> {
        self.inner.members()
    }

    fn wait(&mut self) -> WaitFuture<'_> {
        let wait = self.inner.wait();
        let times = &self.times;
        Box::pin(async move {
            let _timer = times.start(Phase::VerdictWait);
            wait.await
        })
    }

    fn container(&self) -> Option<ContainerId> {
        self.inner.container()
    }
}

#[test]
fn scene_fixture_reports_phase_timing() {
    let times = PhaseTimes::default();
    let zero = Instant::now();
    let at = |ms| zero + Duration::from_millis(ms);
    times.record(Phase::FixtureInit, at(0), at(50));
    times.record(Phase::ChildSpawn, at(60), at(67));
    times.record(Phase::VerdictWait, at(67), at(105));
    times.record(Phase::ChildSpawn, at(140), at(151));
    times.record(Phase::VerdictWait, at(151), at(168));
    assert_eq!(
        times.to_string(),
        "fixture_init_ms=50.0 (1) child_spawn_ms=18.0 (2) verdict_wait_ms=55.0 (2)"
    );
}
