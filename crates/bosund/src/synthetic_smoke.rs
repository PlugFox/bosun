//! Process-local fixtures for the packaged smoke test and isolated daemon tests.

use std::num::NonZeroU16;
use std::sync::{Arc, OnceLock};

use bosun_identity::{Bundle, ProbeError, TokenLogin};
#[cfg(feature = "synthetic-smoke")]
use bosun_notify::secret::{MemorySecrets, Secrets};

use crate::executor::{GhLogins, Logins};

static PORT: OnceLock<NonZeroU16> = OnceLock::new();

pub(crate) fn enable(port: NonZeroU16) {
    PORT.set(port).expect("one synthetic Bot API per process");
}

pub(crate) fn port() -> Option<u16> {
    PORT.get().map(|port| port.get())
}

/// Keep the real remote and Git author checks, with an offline login probe for the fixture.
pub(crate) fn logins() -> Arc<dyn Logins> {
    if port().is_some() {
        Arc::new(FixtureLogin)
    } else {
        Arc::new(GhLogins)
    }
}

#[derive(Debug, Clone, Copy)]
struct FixtureLogin;

impl Logins for FixtureLogin {
    fn probe(&self, _: &Bundle) -> Box<dyn TokenLogin> {
        Box::new(*self)
    }
}

impl TokenLogin for FixtureLogin {
    fn login(&self, host: &str) -> Result<String, ProbeError> {
        if host == "board-smoke.invalid" {
            Ok("board-fixture".to_owned())
        } else {
            Err(ProbeError(
                "expected the synthetic board smoke host".to_owned(),
            ))
        }
    }
}

#[cfg(feature = "synthetic-smoke")]
pub(crate) fn secrets(port: u16) -> Arc<dyn Secrets> {
    let store = MemorySecrets::new();
    // Match the disposable channel seeded by board-smoke-seed.mjs. A port-specific
    // bot ID gives concurrent fixtures independent polling locks.
    store
        .put("board-smoke-fixture", &format!("{port}:{}", "a".repeat(35)))
        .expect("valid synthetic credential");
    Arc::new(store)
}
