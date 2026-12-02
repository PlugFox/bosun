//! The fakes a scene plugs into the loop: the login, the spawner, the clock, the disk.

use std::sync::atomic::AtomicU64;

use bosun_identity::{Bundle, ProbeError, TokenLogin};

use super::super::*;
use super::profile::{Phase, PhaseTimes};

/// The token's login: [`LOGIN`], unless the file `login` of the scene says otherwise (a
/// verdict can write it, so the login changes between two checks).
#[derive(Debug)]
pub(crate) struct FixedLogin(pub(crate) PathBuf);

impl TokenLogin for FixedLogin {
    fn login(&self, _host: &str) -> Result<String, ProbeError> {
        Ok(std::fs::read_to_string(&self.0)
            .map_or_else(|_| LOGIN.to_owned(), |text| text.trim().to_owned()))
    }
}

#[derive(Debug)]
pub(crate) struct FixedLogins(pub(crate) PathBuf);

impl Logins for FixedLogins {
    fn probe(&self, _bundle: &Bundle) -> Box<dyn TokenLogin> {
        Box::new(FixedLogin(self.0.clone()))
    }
}

/// The native spawner, counting the agent sessions it spawns (not the verdict shells); in
/// worktree mode it counts those started through the session shim as well.
#[derive(Debug, Default)]
pub(crate) struct Counting {
    pub(crate) spawns: AtomicUsize,
    /// Of `spawns`, those through the shim.
    pub(crate) shimmed: AtomicUsize,
    pub(super) profile: Option<Arc<PhaseTimes>>,
}

impl Counting {
    pub(crate) fn count(&self, spec: &ChildSpec) {
        let agent = spec
            .program
            .file_stem()
            .is_some_and(|s| s.eq_ignore_ascii_case("claude"));
        if agent {
            self.spawns.fetch_add(1, Ordering::SeqCst);
        }
    }
}

impl Spawner for Counting {
    fn spawn(&self, spec: &ChildSpec) -> std::io::Result<Spawned> {
        self.count(spec);
        let Some(profile) = &self.profile else {
            return NativeSpawner.spawn(spec);
        };
        let spawned = {
            let _timer = profile.start(Phase::ChildSpawn);
            NativeSpawner.spawn(spec)?
        };
        Ok(profile.track_verdict_wait(spec, spawned))
    }
}

impl ShimSessions for Counting {
    fn spawn_in(
        &self,
        shim: &bosun_proc::shim::ShimSpawner,
        spec: &ChildSpec,
        dir: &Path,
    ) -> std::io::Result<Spawned> {
        self.count(spec);
        self.shimmed.fetch_add(1, Ordering::SeqCst);
        shim.spawn_in(spec, dir)
    }
}

/// The system's clocks, with a wall clock the test moves forward (a simulated sleep, a park
/// timer run out) while the monotonic clock goes on as it is.
#[derive(Debug)]
pub(crate) struct TestClock {
    pub(crate) system: SystemClock,
    pub(crate) ahead_ms: AtomicI64,
}

impl TestClock {
    pub(crate) fn advance(&self, by: Duration) {
        let ms = i64::try_from(by.as_millis()).unwrap();
        self.ahead_ms.fetch_add(ms, Ordering::SeqCst);
    }

    /// Moves the wall clock to `minutes` past the next local midnight after the real time
    /// (tomorrow at that local time), so a scene runs at a fixed local time of day and never
    /// behind the real clock (#165). Call it before anything is written at the scene's time.
    pub(crate) fn start_at_local(&self, minutes: i64) {
        let real = self.system.wall_ms();
        let target = bosun_proc::next_local_midnight(real) + minutes * 60_000;
        self.ahead_ms.store(target - real, Ordering::SeqCst);
    }
}

impl Clock for TestClock {
    fn wall_ms(&self) -> i64 {
        self.system.wall_ms() + self.ahead_ms.load(Ordering::SeqCst)
    }

    fn mono(&self) -> Duration {
        self.system.mono()
    }
}

/// The wake check's liveness probe: the real one, unless the test declares the child dead (it
/// died in the sleep); counts its calls.
#[derive(Debug, Default)]
pub(crate) struct Probe {
    pub(crate) dead: AtomicBool,
    pub(crate) calls: AtomicUsize,
}

/// The free space the disk floor of worktree mode reads (#8): what the test sets, on every
/// volume; plenty unless a scenario lowers it.
#[derive(Debug)]
pub(crate) struct FakeSpace(pub(crate) AtomicU64);

impl Default for FakeSpace {
    fn default() -> Self {
        Self(AtomicU64::new(u64::MAX))
    }
}

impl FakeSpace {
    pub(crate) fn set(&self, bytes: u64) {
        self.0.store(bytes, Ordering::SeqCst);
    }
}

impl bosun_git::worktree::FreeSpace for FakeSpace {
    fn free(&self, _: &Path) -> std::io::Result<u64> {
        Ok(self.0.load(Ordering::SeqCst))
    }
}
