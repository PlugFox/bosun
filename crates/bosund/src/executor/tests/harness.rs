//! The harness of the scenario suite (#62, #297): `fake-agent` as the agent CLI (behind a
//! `.cmd` wrapper on Windows, as npm installs `claude`), the local-file queue, a real git
//! repository, a real store, the real verdict shell. Nothing touches the user's own
//! configuration, agent or daemon: every path is in a temporary directory and the login probe
//! is a fake.
//!
//! As the agent CLI does, `fake-agent` starts the session's MCP servers from `--mcp-config`:
//! the real `bosun-mcp`, which calls the scene's own endpoint, served with the scene's
//! credentials (#64).
//!
//! Every deadline of a scene (a wait for a file, a state, a drained outbox) is multiplied by
//! `BOSUN_TEST_SLOWDOWN` (#165), a positive integer, 1 when unset: a loaded machine or CI shard
//! sets `BOSUN_TEST_SLOWDOWN=3`. The sleeps that define a scene ("nothing happens within 2 s")
//! do not scale.
//!
//! - [`build`]: the helper binaries, built once per run, and the scene's endpoint and paths.
//! - [`fakes`]: the login, the spawner, the clock, the probe and the disk a scene plugs in.
//! - [`profile`]: opt-in timing for selected scenes.
//! - [`scene`]: the `Scene`, its root, its options and methods, and its cards.
//! - [`waits`]: the waits and deadlines.
//! - [`support`]: the bodies and checks the scenes of `tests.rs` share.

pub(super) mod build;
pub(super) mod fakes;
mod profile;
pub(super) mod scene;
pub(super) mod support;
pub(super) mod waits;
