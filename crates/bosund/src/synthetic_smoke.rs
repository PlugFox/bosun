//! Process-local notification fixture, selected only by the packaged smoke executable's flag.

use std::num::NonZeroU16;
use std::sync::{Arc, OnceLock};

use bosun_notify::secret::{MemorySecrets, Secrets};

static PORT: OnceLock<NonZeroU16> = OnceLock::new();

pub(crate) fn enable(port: NonZeroU16) {
    PORT.set(port).expect("one synthetic Bot API per process");
}

pub(crate) fn port() -> Option<u16> {
    PORT.get().map(|port| port.get())
}

pub(crate) fn secrets(port: u16) -> Arc<dyn Secrets> {
    let store = MemorySecrets::new();
    // Match the disposable channel seeded by board-smoke-seed.mjs. A port-specific
    // bot ID gives concurrent fixtures independent polling locks.
    store
        .put("board-smoke-fixture", &format!("{port}:{}", "a".repeat(35)))
        .expect("valid synthetic credential");
    Arc::new(store)
}
