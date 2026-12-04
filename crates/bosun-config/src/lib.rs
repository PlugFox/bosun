//! Parsing and validation of the bosun configuration file (#4, #18, #55, #123).
//!
//! The file is TOML and is the registry of identities and repositories: there is no global
//! database (#3). The daemon reads it at start and again on change ([`reload`]); the CLI reads
//! it too, so `bosun doctor` works with the daemon down (#12). This crate only reads: it opens
//! no database and no credential store, and it never writes the file (`config.set` is deferred,
//! #7 D8).
//!
//! # Location
//!
//! [`default_path`]: the variable `BOSUN_CONFIG` when set, otherwise
//!
//! | Platform | File |
//! | --- | --- |
//! | Windows | `%LOCALAPPDATA%\bosun\config.toml` |
//! | macOS | `~/Library/Application Support/bosun/config.toml` |
//! | Linux and others | `$XDG_CONFIG_HOME/bosun/config.toml`, else `~/.config/bosun/config.toml` |
//!
//! On Windows the file is in the local, not the roaming, application data: it names paths of
//! this machine, and a roaming profile would copy it to others.
//!
//! # Format (stage 1)
//!
//! Only an identity's `claude_config_dir` and `database` and a repository's `path` and
//! `identity` are required; every other key has a default, so a stage-0 file is a valid
//! stage-1 file.
//!
//! ```toml
//! [daemon]
//! auto_pause = true             # pause a repository while an interactive session works in it
//! auto_pause_idle = "30m"       # ... until that session has been idle this long
//! question_grace = "30s"        # a session lives this long after a blocking question
//! kill_grace = "10s"            # between asking a child to stop and killing its tree
//! hello_timeout = "30s"         # bosun-mcp must say hello within this after spawn
//! park_cap = 5                  # uncounted parks and resumes per item, then Needs you
//! mcp_call_cap = 20             # calls of each agent tool per attempt
//! fast_death_sessions = 3       # this many sessions in a row of one repository that crash
//! fast_death_within = "60s"     # ... this soon after their spawn pause it until `bosun resume`
//! # web_port = 8055            # optional IPv4-loopback board HTTP; requires bosund's web feature
//!
//! [identity.personal]           # the identity bundle (#2)
//! claude_config_dir = 'C:\Users\me\.claude'               # CLAUDE_CONFIG_DIR of the identity
//! database = 'C:\Users\me\AppData\Local\bosun\personal.db' # its own SQLite file
//! github_host = "github.com"    # default
//! github_login = "me"           # the token must resolve to this login before any write
//! gh_config_dir = 'C:\Users\me\.config\gh-personal'        # GH_CONFIG_DIR of the daemon's gh
//! git_config = 'C:\Users\me\.gitconfig-personal'           # GIT_CONFIG_GLOBAL
//! ssh_key = 'C:\Users\me\.ssh\id_personal'                 # GIT_SSH_COMMAND -i
//! codex_home = 'C:\Users\me\.codex-personal'               # CODEX_HOME
//! codex_probe = ["typos"]                                 # extra tools for bosun doctor
//! remote_allowlist = ["me"]     # owners whose repositories this identity may touch
//! author_allowlist = ["me"]     # logins whose text is inlined into prompts
//! sessions = 1                  # items of the identity in flight at once; default 1
//!
//! [identity.personal.preset.high] # what a card labelled `high` runs with (#9)
//! provider = "claude"           # the identity's Claude account
//! model = "opus"
//! effort = "high"               # optional
//! fallback = ["night"]         # try this preset when the Claude account is held
//!
//! [identity.personal.preset.night]
//! provider = "codex"
//! model = "gpt-test"
//!
//! [identity.personal.budget]
//! reserve = "20%"           # share of each account's window runs leave for interactive work (#10)
//!
//! [repo.bosun]
//! path = 'C:\git\bosun'
//! identity = 'personal'
//! priority = 10                 # higher claims first; default 0; ties by name
//! build_dirs = ["target"]       # new ignored files are expected here only
//! queue = { kind = "projects", owner = "me", number = 7 }  # or kind = "local_file", file = '...'
//! preset = "high"               # preset of this identity for cards without a preset label
//! model = "opus"                # a queue needs a model, repo preset, or explicit identity default
//! effort = "high"               # the sessions' default effort level; default: none passed
//! budget = { eqv = "8M", wall = "2h" } # per-item caps, overridden by the card
//! verdict = { timeout = "30m", unready_exit = 75 } # and `shell`, default `sh` (from Git on
//!                               # Windows); `unready_exit` is off by default
//! landing = { mode = "merge", target = "main", merge = { method = "squash", push = false } }
//! auto_pause = false            # default: `daemon.auto_pause`; false with a `worktree`
//! publish_proposals = true      # heat's proposals as draft cards in Backlog; default false
//! worktree = { root = 'C:\wt\bosun', setup = "cargo fetch", disk_floor = "20GB", shared_build = { dir = 'C:\wt\bosun-target', resource = "target", env = "CARGO_TARGET_DIR" } }
//!
//! [repo.bosun.policy]
//! protected = ["tests/harness", "xtask/src/lint.rs"]  # `.gitignore` is always added
//! push = false                  # default
//!
//! [repo.bosun.policy.census]    # optional (#7): counted at an item's base and judged commit
//! glob = "tests/**"             # a git `:(glob)` pathspec, repository-relative
//! keep = { tests = "fn test_", assertions = "assert" }  # matching lines must not drop
//! cap = { ignored = '#\[ignore' }                      # matching lines must not rise
//!
//! [repo.bosun.mcp_servers.docs] # merged into the per-session MCP configuration
//! command = "docs-server"
//! args = ["--stdio"]
//! env = { LEVEL = "info" }
//!
//! [budget]                      # every cap is off by default
//! item_eqv = 5_000_000          # input-equivalent tokens per item
//! item_wall_clock = "2h"
//! daily_eqv = 40_000_000
//! reserve_eqv = 5_000_000       # headroom kept for interactive work
//!
//! [retention]
//! reingest_window = "30d"       # whole hours, days or weeks: "12h", "30d", "6w"; default 30d
//! device_samples = "7d"         # how long a device's samples are kept; default 7d
//!
//! [resource.target]             # a leasable resource (#8), leased in worktree mode
//! kind = "build-dir"            # free text: "build-dir", "gpu", "device", ...
//! capacity = 1                  # holders at once, at least 1; default 1 (exclusive)
//! scope = "machine"             # "machine", "identity" or "repository"; default "machine"
//!
//! [resource.phone]              # a synthetic device
//! kind = "device"
//! probe = "adb get-state"       # run before each claim of a card that needs it; 0 is healthy
//! probe_timeout = "10s"         # the probe's; default 10s, at most 60s
//! quarantine_grace = "60s"      # its probe must pass again this soon after a run; at most 10m
//!
//! [resource.phone.adb]          # an Android device sampled over adb (#11 B)
//! serial = "FIXTURE0001"        # passed to `adb -s`
//! every = "30s"                 # the sample period; default 30s, from 5s to 10m
//!
//! [resource.phone.adb.limit.battery_c] # no new lease at or above 42 C
//! hold = 42                     # degrees; "zone_c" too; "thermal_status" is a level, 1 to 6
//! hysteresis = 2                # cleared below 40 C; default 2 (1 for "thermal_status")
//!
//! [resource.phone.artifact.app] # a file the verdict builds and pushes to the device (#44 C)
//! local = "out/app"             # absolute, or relative to the verdict's working directory
//! device = "/data/local/tmp/app"
//! digest = 'adb shell sha256sum "$BOSUN_ARTIFACT_DEVICE"'
//! timeout = "2m"                # the digest command's; default 2m
//! ```
//!
//! - Paths are absolute; TOML literal strings (`'...'`) keep Windows backslashes as written.
//!   Protected paths and build directories are relative to the repository, `/`-separated,
//!   without wildcards ([`Policy::protected`]).
//! - Durations are a positive whole number and one of `s`, `m`, `h`, `d`, `w`.
//! - Identity, repository and MCP server names are ASCII letters, digits, `-` and `_`.
//! - `repo.<name>.policy.census` (#7): after a passing verdict, the lines matching each counter
//!   (git's extended regex, `git grep -E`) in the files of `glob` are counted in the tree of the
//!   item's base and of the judged commit; a `keep` counter that dropped or a `cap` counter that
//!   rose sends the item to Needs you, unless the card's `allow-census` names it. An unknown key,
//!   an empty or absolute `glob`, a census without counters and a name in both tables are
//!   refused. The policy hash covers the census only when it is set.
//! - `repo.<name>.verdict.unready_exit` (#204): the exit code by which a verdict says that a
//!   resource it needs (a lock, a device, a service) was not ready, which is not a failure: the
//!   verdict runs again after `unready_backoff` (default `5m`), with no session in between and
//!   nothing counted, up to `unready_cap` not-ready runs per item (a positive count, default 6);
//!   one more is Needs you with `resource_unready`. Off by default: no exit code is reserved
//!   across tools, and bosun cannot know which code a repository's tools use. A whole number from
//!   2 to 125, anything else is refused (0 is a pass, 1 is what most failing commands exit with,
//!   126 and 127 are the shell's own cannot-execute and not-found, 128 and above report a
//!   signal). The suggestion is 75, `EX_TEMPFAIL` of `sysexits.h`. `bosun with --wait` exits 75
//!   when its wait runs out, so with `unready_exit = 75` a verdict that waits too long on a lease
//!   is not ready, which is what it is; `bosun with --timeout` exits 124, a failure. A not-ready
//!   run cannot lead toward Done. The repository hash covers the three keys only when one is not
//!   at its default.
//! - `identity.<name>.budget.reserve` (#10): the share of each of the identity's accounts'
//!   windows (one account per provider) that runs may not consume, a whole percent from `"1%"`
//!   to `"99%"`; anything else is refused at its place, and so is an unknown key of the table.
//!   Until a window's size is learned the reserve holds nothing and `[budget] daily_eqv` (less
//!   `reserve_eqv`) is the limit. The loop reads it live: an edit takes effect without a restart.
//! - An unknown key of a `policy` is refused, so that a misspelt `protected` cannot leave paths
//!   unprotected; so is an unknown key of a `resource`, a `worktree`, a
//!   `worktree.shared_build`, a `landing.merge`, a `landing.pr` or a `sweep`.
//! - `repo.<name>.model` (#133) supplies the repository's model for `--model`. The key is
//!   required with a `queue` unless the repository has a `preset` or the identity has an
//!   explicit `default_preset`.
//! - `repo.<name>.preset` (#9) names a preset of the repository's identity to use for cards
//!   without a preset label. See [card settings][settings] for precedence.
//! - `repo.<name>.fallback` overrides the fallback list of the preset selected by default.
//!   It lists distinct
//!   other presets of the same identity in claim order. Omitting the key inherits the preset's
//!   list, and `[]` disables fallbacks. The key requires a default preset. A card with a preset
//!   label uses that preset's own list. Edits take effect at the next claim.
//! - `repo.<name>.effort` (#7, #9) supplies one of [`bosun_core::EFFORT_LEVELS`] for
//!   `--effort`. See [card settings][settings] for precedence.
//! - `repo.<name>.budget` (#10) sets per-item caps. `eqv` accepts a positive whole number or a
//!   suffixed string like `"500k"` or `"2M"`. `wall` accepts a duration like `"1h30m"` or whole
//!   seconds. Each cap defaults to its value in `[budget]`, and the card can override either.
//!   Unknown keys of this table are refused.
//! - `identity.<name>.preset.<label>` (#9) defines a preset whose label is matched exactly
//!   (case-sensitive). See [card settings][settings] for precedence.
//!   `provider` (required) is one of [`PRESET_PROVIDERS`], the providers that have a runner:
//!   `claude` (the identity's Claude account) or `codex` (its Codex account, which needs the
//!   identity's `codex_home`, #299); `model` (required) is a non-empty word;
//!   `effort` (optional) is one of [`bosun_core::EFFORT_LEVELS`]. `fallback` is an optional array
//!   of distinct labels of other presets of this identity. When the selected preset's account
//!   is held, its fallbacks are tried in the listed order. Only the selected preset's list is
//!   read, so two presets may list each other. A card may select a fallback by its label like
//!   any other preset. A card that names `model` or `runner` uses only its first candidate.
//!   Unknown keys are refused. Presets are read live. An edit takes effect
//!   at the next claim. An item in flight keeps what it was claimed with.
//! - `identity.<name>.default_preset` optionally selects an existing preset of that identity
//!   for repositories with neither `preset` nor `model`. Without the key, the implicit
//!   `medium` behavior still applies when that preset exists. The setting is read live at
//!   claim time.
//! - `identity.<name>.codex_probe`: additional program names for `bosun doctor` to run with
//!   `--version` in the Codex sandbox. `git` and `cargo` are always checked. Names consist of
//!   ASCII letters, digits, `.`, `_`, `+` or `-` and start with a letter or digit.
//! - `repo.<name>.landing` (#8): how an item's commits land. `mode` is `local` (the default),
//!   `merge` or `pr`. `local` is not "stage 1 only": it is the dogfood mode, `merge` with the
//!   method `ff` and no push onto the branch the item was claimed from (E6, E20); without a
//!   worktree the commits stay on the current branch, as in stage 1. `merge` and `pr` need
//!   `repo.<name>.worktree` (E19: every new path is gated on it, and without it stage 1 is
//!   unchanged). `pr` pushes the item's branch and opens a pull request into `target`.
//!   - `target`: the branch the item is claimed from and lands on, whatever the mode; default:
//!     the branch the item was claimed from. It is a bare name (no `refs/heads/`) that git
//!     accepts as a branch (`git check-ref-format --branch`, checked here without running git).
//!     Only worktree mode reads it: without `repo.<name>.worktree` it is ignored with a
//!     [`Notice`] (E19).
//!   - `merge.method`: `ff` (default), `squash` or `no-ff`; `merge.push`: default false, and
//!     `true` is not available yet. A `merge` table with `mode = "local"` is refused.
//!   - `pr.draft` (default true), `pr.reviewers` and `pr.labels` (default empty) are read for
//!     the `pr` mode; `pr.title` and `pr.describe_session` are a later card's, ignored with a
//!     [`Notice`].
//! - `repo.<name>.worktree` (#8): where the repository's item worktrees go. `root` is required
//!   and lies outside the repository's `path`; `setup` and `teardown` are shell commands run in a
//!   new worktree and before one is removed; `disk_floor` is the free space below which no new
//!   worktree is made. Sizes are a positive whole number and one of `B`, `KB`, `MB`, `GB`, `TB`
//!   (powers of 1000) or `KiB`, `MiB`, `GiB`, `TiB` (powers of 1024).
//!   - `shared_build` (E1): the one build directory the repository's worktrees share, behind an
//!     exclusive lease held from the session through the landing re-verdict, and injected as
//!     `env` (default `CARGO_TARGET_DIR`, an ASCII identifier). `dir` is absolute and `resource`
//!     names a `[resource.<name>]`; both are required. `dir` neither holds nor lies under the
//!     repository's `path` or `worktree.root`: cargo writes its own files into it, and a
//!     `cargo clean` deletes it whole. It is the default for Rust: per-worktree
//!     targets cost 12-15 GB each, and are the opt-in (no `shared_build`) of a repository that
//!     raises concurrency.
//! - `repo.<name>.sweep` (#8, E12): the process sweep, opt-in per repository. `processes` names
//!   the known strays of the repository: after each attempt's session has ended, every running
//!   process of the user with one of these executable file names that started at or after the
//!   attempt began is killed, logged and noted on the item. A name is a file name without a
//!   directory: ASCII letters, digits, `.`, `-` and `_`, not empty and not only dots; on
//!   Windows it matches with or without `.exe`, case-insensitively. Each match is killed alone,
//!   by its pid, never its process group. A process inside or descended from another live
//!   session, verdict or setup run of the daemon (any repository, any identity) or from a live
//!   `bosun with` command is spared. Anything else of the user with a listed name that started
//!   during the attempt is killed, so list only names nothing else of yours runs under: the
//!   sweep may kill a process of your own with that name that you started while the attempt
//!   ran. Default: no sweep. The key is its own opt-in, independent of `worktree`. (Not the
//!   worktree sweep, which closes item worktrees nobody owns.)
//! - `repo.<name>.auto_pause` (#7, #8): whether an interactive session in the repository's
//!   checkout pauses it ([`Repo::auto_pause`]). Default: `daemon.auto_pause` for a repository
//!   without `worktree`, and false for one with it: in worktree mode the items work in the
//!   daemon's own clone and worktrees, not in the user's checkout, so the user's interactive work
//!   and the items no longer share a tree; `true` keeps the pause. It decides when the loop
//!   claims, not how an item runs, so it is not part of [`Config::repo_hash`]: changing it while
//!   an item is in flight does not send that item to Needs you.
//! - `identity.<name>.sessions` and `repo.<name>.priority` (#9, #10): the strict repository
//!   priority. `sessions` (positive, default 1) is how many items of the identity's
//!   repositories may be in flight at once; a slot is held from an item's claim until it leaves
//!   the loop (parked, verifying and landing included), and nothing is preempted. `priority`
//!   (non-negative, default 0) orders the identity's repositories, higher first, ties by name:
//!   a lower one claims only when no higher one has a claimable card. Behaviour change: with
//!   the default, repositories of one identity that ran side by side run one item at a time,
//!   in priority order; `sessions = 2` lets two run at once. Neither key is part of
//!   [`Config::repo_hash`], and a change takes effect at the loop's next poll.
//! - `repo.<name>.publish_proposals` (#11 D, #252): whether heat writes each of the
//!   repository's proposals (a finding seen by two evaluations, never a sighting) to the
//!   repository's own board, under its identity, as one draft card in Backlog (never Ready) with
//!   its metric, numbers, window and evidence and a `Proposal: <key>` line; at most three a day
//!   per repository, after an evaluation of the daemon's timer ([`Repo::publish_proposals`]).
//!   Default false: the text is derived from transcripts and lands on a board others may read
//!   (an organisation's project of a work identity), the detectors' noise is not measured yet,
//!   and `bosun heat --format md` gives the planner every proposal anyway. Without `queue` it
//!   is a notice and ignored. It decides what heat writes, not how an item runs, so it is not
//!   part of [`Config::repo_hash`].
//! - `[resource.<name>]` (#8): a resource items may name in `needs`. `kind` is required. They
//!   are read at daemon start (an edit takes effect at the next start) and leased in worktree
//!   mode: a card of a repository with `repo.<name>.worktree` may need them, and holds them from
//!   before its first session until it leaves the loop. Without `repo.<name>.worktree` a card
//!   that needs one is refused by lint, as in stage 1 (E19).
//!   - `artifact.<artifact>` (#44 C): a file the verdict puts on the resource, a device the
//!     worktree snapshot does not cover. `local` (required) is the built file: absolute, or
//!     relative to the verdict's working directory (the run's own checkout), `/`-separated and
//!     with no `..` component. `device` (required, non-empty) is its path on the device.
//!     `digest` (required) is a shell command, run by the verdict's shell with
//!     `BOSUN_ARTIFACT_LOCAL` (the absolute local path) and `BOSUN_ARTIFACT_DEVICE` set, that
//!     prints the SHA-256 of the device's copy; `timeout` (default `2m`) bounds it. The verdict
//!     command builds and pushes the artifact itself (`build && push && run`); the daemon never
//!     pushes. After each verdict run of an item that leases the resource, the daemon asks the
//!     device for its copy's digest and compares it with the run's build: a pass against another
//!     copy is Needs you with `resource_unready`, a fail against one is a counted failure with
//!     the mismatch noted, and a device that does not answer is not ready (#204). Any other key
//!     (`push` among them) is refused.
//!   - `probe` (#8): a shell command that says whether the resource answers (a device attached,
//!     a service up, a network reachable), not only who holds it. It runs before each claim of a
//!     card that needs the resource, through the verdict's shell, in the identity's agent
//!     environment and in the identity's work directory, never the checkout. Exit 0 is healthy;
//!     any other exit, a timeout or a failure to start is unhealthy: the card stays in Ready with
//!     nothing written to it and no session spent, the next card that does not need the
//!     resource is claimed meanwhile, the failure is told once (an event and a
//!     `resource_unhealthy` notice), and the probe runs again after a backoff doubling from 30 s
//!     to 10 min. Each identity probes for itself and sees only its own probe's result, even of a
//!     machine-scope resource. Two loops may run a probe at the same moment, so it must be
//!     harmless to run twice at once. The health is kept in memory: a daemon restarted during an
//!     outage probes again before its first claim and tells the outage once more. `probe_timeout`
//!     (default `10s`, at most `60s`: a probe runs inside the loop's poll) bounds it; it is
//!     refused without `probe`, and an empty `probe` is refused.
//!     `quarantine_grace` (#206; default `60s`, at most `10m`, `0s` turns it off; refused
//!     without `probe`): how soon after an item's lease on the resource ends its probe has to
//!     pass again. Meanwhile the instance is watched: no card is claimed on it and no waiting
//!     request is granted it. A probe that does not pass within the grace quarantines the
//!     instance: it stays quarantined, for every identity of the daemon and across restarts,
//!     even when the device answers again, and is cleared only by an operator, with `bosun lease
//!     clear <instance>` (`lease.clear`). A retry on a
//!     device that vanished after a run is usually another hang.
//!   - `adb` (#11 B): the resource is an Android device, sampled over adb while an item holds
//!     it (thermal status, zone temperatures, CPU frequency, memory, battery), and after its
//!     release only while it is hot, until it cools; an idle cool phone is never woken. `serial` (required) is what
//!     `adb -s` names it by, 1 to 64 ASCII letters, digits, `.`, `:`, `-` and `_` (a USB serial
//!     or `host:port`); anything else is refused, since it is passed to adb. `every` (default
//!     `30s`, from `5s` to `10m`) is the sample period. It is refused without `probe` (which
//!     guards the device's claims), on a `scope` other than `machine` (a device is one thing on
//!     this machine), and with an unknown key. The samples are kept for `[retention]
//!     device_samples` (default `7d`, whole hours, days or weeks).
//!   - `adb.limit.<metric>` (#11 B): `<metric>` is `battery_c` (the battery's temperature),
//!     `zone_c` (the hottest thermal zone) or `thermal_status` (the thermal service's level, 0
//!     to 6); anything else is refused. While a reading is at or above `hold` (required, an
//!     integer or a float with at most one decimal: from 20 to 100 degrees; for
//!     `thermal_status` a whole level from 1 to 6, its `hysteresis` whole levels too, a
//!     fraction refused) the device is held: no new lease is granted on it (a card that needs it waits in
//!     Ready, a waiting request waits), and its holder in flight keeps it. A device released
//!     hot is sampled until it cools. The hold clears only once the metric that set it is
//!     below `hold - hysteresis` and no other limit is at or above its own `hold`;
//!     `hysteresis` (default 2 degrees, or 1 level; less when the hold is lower, so a
//!     `thermal_status` hold of 1 clears at status 0) is at least 0 and less than `hold`. An
//!     unavailable metric changes nothing. `suspend` is refused (not available yet), as is any
//!     other key.
//! - `notify`, and every other key of #4 that a later stage reads (`repo.<name>.report`,
//!   `daemon.http_port`, ...), is accepted and ignored with a [`Notice`]. Any other section is
//!   an error.
//!
//! # Validation
//!
//! - A repository binds an identity that is configured, and two repositories never share a
//!   path.
//! - Two identities never share a Claude configuration directory, a database file, a `gh`
//!   configuration directory, a git configuration file, an SSH key or a Codex home (#2). Paths
//!   are compared by their canonical key ([`bosun_core::canonical_path`]), so on Windows case
//!   and separators do not matter. Links and junctions are not resolved for this comparison.
//! - A repository's `worktree.root` is neither its `path` nor under it, compared the same way.
//! - A `worktree.shared_build.dir` neither holds nor lies under the repository's `path` or
//!   `worktree.root` (nor is either), compared the same way; its `resource` exists and has
//!   `capacity = 1`.
//! - A `landing.target` is a valid git branch name: no component begins with `.` or ends with
//!   `.lock`; no `..`, `@{`, `//`, control character, space, `~`, `^`, `:`, `?`, `*`, `[` or
//!   `\`; it does not begin or end with `/`, end with `.` or begin with `-`, and is not `@` or
//!   `HEAD`. A `refs/...` name is refused with a hint to write the bare name.
//! - A `landing.mode` of `merge` or `pr` has a `worktree`; `merge.push = true` is refused as
//!   not available yet.
//! - The directory of each database is on a local disk, as a [`DiskProbe`] sees it.
//! - `budget.reserve_eqv` is less than `budget.daily_eqv` when both are set.
//!
//! Every problem carries its line and column when it has a place in the file.
//!
//! # Hashes
//!
//! [`Policy::hash`] and [`Config::repo_hash`] fingerprint the parsed values, never the text:
//! the daemon records both at claim, and a change of either during a session sends the item to
//! Needs you (#2). Reordering keys or editing a comment changes neither.
//!
//! # Tools
//!
//! [`tools`] finds the programs the configuration relies on (`git`, `gh`, the agent CLI, the
//! verdict shell) on a given `PATH`, for `bosun doctor` and the daemon alike.

mod disk;
mod error;
mod hash;
mod policy;
mod read;
pub mod settings;
pub mod tools;
mod validate;

#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub use bosun_core::Scope;
pub use disk::{Disk, DiskProbe, SystemProbe};
pub use error::{Error, Location, Notice, Problem};
pub use policy::{ALWAYS_PROTECTED, Census, CommandGuard, Policy};
pub use settings::{CardKeys, Picked, Place, Setting, Settings, Source, resolve};

/// The default of `identity.<name>.github_host`.
pub const DEFAULT_GITHUB_HOST: &str = "github.com";

/// The name of the daemon's own MCP server (`bosun-mcp`, #7); a repository cannot declare it.
pub const RESERVED_MCP_SERVER: &str = "bosun";

/// A valid configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Config {
    /// Identities by name.
    pub identities: BTreeMap<String, Identity>,
    /// Repositories by name.
    pub repos: BTreeMap<String, Repo>,
    /// `[retention]`.
    pub retention: Retention,
    /// `[budget]`.
    pub budget: Budget,
    /// `[daemon]`.
    pub daemon: Daemon,
    /// `[resource.<name>]`: leasable resources by name (#8).
    pub resources: BTreeMap<String, Resource>,
    /// What the file holds that this version does not read, in file order.
    pub notices: Vec<Notice>,
}

/// `[identity.<name>]`: an identity bundle (#2). Only the Claude configuration directory and
/// the database are required; a key left out is `None` or empty, and a check that needs it
/// (#54) refuses to act rather than guess.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Identity {
    /// `claude_config_dir`: the identity's `CLAUDE_CONFIG_DIR`, whose transcripts it owns.
    pub claude_config_dir: PathBuf,
    /// `database`: the identity's SQLite file (#3).
    pub database: PathBuf,
    /// `github_host`: the GitHub host of the identity's account. Default `github.com`.
    pub github_host: String,
    /// `github_login`: the login the identity's token must resolve to before any write.
    pub github_login: Option<String>,
    /// `gh_config_dir`: the `GH_CONFIG_DIR` of the `gh` the daemon runs for this identity.
    pub gh_config_dir: Option<PathBuf>,
    /// `git_config`: the file `GIT_CONFIG_GLOBAL` names (author, committer, signing key).
    pub git_config: Option<PathBuf>,
    /// `ssh_key`: the private key `GIT_SSH_COMMAND` passes with `-i`.
    pub ssh_key: Option<PathBuf>,
    /// `codex_home`: the identity's `CODEX_HOME`.
    pub codex_home: Option<PathBuf>,
    /// Additional programs for `bosun doctor` to check inside the Codex sandbox.
    pub codex_probe: BTreeSet<String>,
    /// `remote_allowlist`: owners or organisations whose repositories this identity may touch.
    pub remote_allowlist: BTreeSet<String>,
    /// `author_allowlist`: logins whose issue bodies and comments are inlined into prompts.
    pub author_allowlist: BTreeSet<String>,
    /// `preset.<label>`: the identity's presets by label (#9); empty when none.
    pub presets: BTreeMap<String, Preset>,
    /// `default_preset`: a preset of this identity for repositories without local model policy.
    pub default_preset: Option<String>,
    /// `sessions`: how many items of the identity's repositories may be in flight at once (#9,
    /// #10): the session slots of the strict repository priority. A positive whole number;
    /// default 1. A slot is held from an item's claim until it leaves the loop; a lower-priority
    /// loop of the identity claims only when no higher-priority loop of it wants a slot. Not
    /// part of [`Config::repo_hash`].
    pub sessions: u32,
    /// `budget.reserve`: the share, in percent (1 to 99), of each of the identity's accounts'
    /// windows (one account per provider; only `claude` now) that runs may not consume (#10),
    /// written `"20%"`. `None` (the default): no reserve. Until a window's size is learned the
    /// reserve holds nothing and `[budget] daily_eqv` (less `reserve_eqv`) is the limit. Read
    /// live by the loop; not part of [`Config::repo_hash`].
    pub reserve_pct: Option<u8>,
}

/// The providers a preset may name (#9, #10, #299): `claude`, and `codex`, which needs the
/// identity's `codex_home`. Whether the daemon has a runner for one is the daemon's to say, at
/// claim.
pub const PRESET_PROVIDERS: &[&str] = &["claude", "codex"];

/// `[identity.<name>.preset.<label>]`: what a card's label picks (#9), a runner (a provider of
/// the identity), a model and an effort level.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Preset {
    /// `provider`: one of [`PRESET_PROVIDERS`], the identity's account of that provider.
    pub provider: String,
    /// `model`: the model the session asks for (`--model`).
    pub model: String,
    /// `effort`: the effort level the session asks for (`--effort`); `None`: none passed.
    pub effort: Option<String>,
    /// `fallback`: other presets of this identity, in order. Only this list is followed.
    pub fallback: Vec<String>,
}

/// `[repo.<name>]`.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Repo {
    /// `path`, as written.
    pub path: PathBuf,
    /// The canonical key of `path` on this platform ([`bosun_core::canonical_path`]): the form
    /// working directories are matched against.
    pub key: String,
    /// `identity`: the name of the one identity the repository binds.
    pub identity: String,
    /// `queue`: the board the repository's items come from; `None` for a repository whose
    /// sessions are only ingested.
    pub queue: Option<Queue>,
    /// The `model` name or alias the runner accepts, such as `opus`. Required when
    /// `queue` is set and neither a repository preset nor an explicit identity default
    /// supplies a model. See [card settings][settings] for precedence.
    pub model: Option<String>,
    /// The identity's preset for cards without a preset label. See [card settings][settings].
    pub preset: Option<String>,
    /// The default preset's ordered fallback override. `None` inherits the preset's list.
    pub fallback: Option<Vec<String>>,
    /// The `effort` level from [`bosun_core::EFFORT_LEVELS`]. See [card settings][settings]
    /// for precedence.
    pub effort: Option<String>,
    /// The repository's per-item caps. See [card settings][settings] for precedence.
    pub budget: Option<ItemBudget>,
    /// `verdict`: the defaults of the item contract's verdict.
    pub verdict: Verdict,
    /// Trusted post-batch recipe. Absent by default.
    pub post_batch: Option<PostBatch>,
    /// `policy`: the permission policy, effective.
    pub policy: Policy,
    /// `build_dirs`: repository-relative directories where new ignored files are expected
    /// (#7); anywhere else a new ignored file sends the item to Needs you.
    pub build_dirs: BTreeSet<String>,
    /// `landing`.
    pub landing: Landing,
    /// `mcp_servers.<name>`: servers merged into the per-session MCP configuration (#7).
    pub mcp_servers: BTreeMap<String, McpServer>,
    /// `worktree`: where the repository's item worktrees go (#8). Default `None`.
    pub worktree: Option<Worktree>,
    /// `sweep`: the process sweep after each attempt (#8, E12). Default `None`: no sweep.
    pub sweep: Option<Sweep>,
    /// `auto_pause`: whether an interactive session in the checkout pauses the repository
    /// (#7). Default `None`: see [`Repo::auto_pause`]. Not part of [`Config::repo_hash`].
    pub auto_pause: Option<bool>,
    /// `publish_proposals`: whether heat publishes the repository's proposals as draft cards
    /// on its board (#11 D, #252). Default false; false without a `queue` (a notice). Not
    /// part of [`Config::repo_hash`].
    pub publish_proposals: bool,
    /// `priority`: the repository's place in the strict order of claims among the repositories
    /// of its identity (#9, #10). Default 0; higher claims first; equal priorities are ordered
    /// by the repository's name, ascending. Not part of [`Config::repo_hash`].
    pub priority: u32,
    priority_configured: bool,
}

/// `repo.<name>.post_batch`: a local check of commits landed by the executor.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct PostBatch {
    /// Shell command from the operator's configuration.
    pub command: String,
    /// Maximum recipe runtime.
    pub timeout: Duration,
}

impl Repo {
    /// The priority explicitly set in the repository table.
    #[must_use]
    pub fn configured_priority(&self) -> Option<u32> {
        self.priority_configured.then_some(self.priority)
    }

    /// Whether an interactive session in the repository's checkout pauses it automatically:
    /// `repo.<name>.auto_pause` when set; otherwise `false` for a repository with `worktree`,
    /// whose items work in the daemon's own clone and never share a tree with the user (#8,
    /// E5); otherwise `daemon.auto_pause`.
    #[must_use]
    pub fn auto_pause(&self, daemon: &Daemon) -> bool {
        // Mutant (`mutant_config_auto_pause_worktree_default_on`): the worktree is ignored, and
        // the global value is the default everywhere.
        let worktree = self.worktree.is_some()
            && !bosun_mutant::mutant!("mutant_config_auto_pause_worktree_default_on");
        self.auto_pause
            .unwrap_or(if worktree { false } else { daemon.auto_pause })
    }
}

/// `repo.<name>.sweep` (#8, E12): what is killed after an attempt's session has ended.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct Sweep {
    /// `processes`: executable file names of known strays, without a directory: ASCII letters,
    /// digits, `.`, `-` and `_`. Order and duplicates do not matter. Default empty. The sweep
    /// may kill a process of the user's own with one of these names that the user started
    /// while an attempt ran (see the module documentation).
    pub processes: BTreeSet<String>,
}

/// `repo.<name>.worktree` (#8).
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Worktree {
    /// `root`: the directory item worktrees are made in; never the repository's path or under
    /// it.
    pub root: PathBuf,
    /// `setup`: a shell command run in a new worktree. Default `None`.
    pub setup: Option<String>,
    /// `teardown`: a shell command run in a worktree before it is removed. Default `None`.
    pub teardown: Option<String>,
    /// `disk_floor`: in bytes, the free space below which no new worktree is made. Default
    /// `None`: no floor.
    pub disk_floor: Option<u64>,
    /// `shared_build`: the build directory the worktrees share. Default `None`: each worktree
    /// builds in its own.
    pub shared_build: Option<SharedBuild>,
}

impl Worktree {
    /// A worktree configuration with `root` and every other key at its default: no `setup`,
    /// no `teardown`, no disk floor, no shared build. The daemon rebuilds one from what it
    /// recorded when the key is gone from the configuration (#8).
    #[must_use]
    pub fn at(root: PathBuf) -> Self {
        Self {
            root,
            setup: None,
            teardown: None,
            disk_floor: None,
            shared_build: None,
        }
    }
}

/// `[resource.<name>]`: a resource items lease (#8).
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Resource {
    /// `kind`: free text naming what it is (`build-dir`, `gpu`, `device`, ...).
    pub kind: String,
    /// `capacity`: how many holders may hold it at once, at least 1. Default 1: exclusive.
    pub capacity: u32,
    /// `scope`: what it is shared within. Default [`Scope::Machine`].
    pub scope: Scope,
    /// `[resource.<name>.artifact.<artifact>]` (#44 C): files a verdict puts on the resource (a
    /// device), by artifact name. After each verdict run that leases the resource, the daemon
    /// checks that the device's copy is the build the run made. Default: none.
    pub artifacts: BTreeMap<String, Artifact>,
    /// `probe` (#8): the shell command run before each claim of a card that needs the resource;
    /// exit 0 is healthy. Default: none, the resource is never probed.
    pub probe: Option<String>,
    /// `probe_timeout`: how long the probe may run. Default [`PROBE_TIMEOUT`], at most
    /// [`PROBE_TIMEOUT_MAX`].
    pub probe_timeout: Duration,
    /// `quarantine_grace` (#206): how long after an item's lease on the resource ends its
    /// probe has to pass again before the instance is quarantined. Default
    /// [`QUARANTINE_GRACE`], at most [`QUARANTINE_GRACE_MAX`]; zero: no watch. A quarantine
    /// ends only by `bosun lease clear <instance>`.
    pub quarantine_grace: Duration,
    /// `[resource.<name>.adb]` (#11 B): the resource is an Android device sampled over adb.
    /// Default: none, the resource is never sampled.
    pub adb: Option<AdbDevice>,
}

/// `[resource.<name>.adb]` (#11 B): an Android device sampled over adb by its serial, every
/// [`AdbDevice::every`] while an item holds it. A sampled device has a `probe` and the
/// `machine` scope.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct AdbDevice {
    /// `serial`: what `adb -s` names the device by: a USB serial, or `host:port` of adb over
    /// the network. 1 to 64 ASCII letters, digits, `.`, `:`, `-` and `_`. Required.
    pub serial: String,
    /// `every`: the sample period. Default [`ADB_EVERY`], from [`ADB_EVERY_MIN`] to
    /// [`ADB_EVERY_MAX`].
    pub every: Duration,
    /// `[resource.<name>.adb.limit.<metric>]`: the device's limits, in the file's order. Empty:
    /// the device is never held for its heat.
    pub limits: Vec<Limit>,
}

/// `[resource.<name>.adb.limit.<metric>]` (#11 B): at or above [`Limit::hold_tenths`] no new
/// lease is granted on the device; the hold clears only below `hold - hysteresis`. Values are in
/// tenths of the metric's unit (a degree Celsius, or one level of the thermal status), so that
/// [`Config`] keeps `Eq`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limit {
    /// The metric limited.
    pub metric: Metric,
    /// `hold`, in tenths: at or above it no new lease is granted.
    pub hold_tenths: i32,
    /// `hysteresis`, in tenths: the hold clears only below `hold - hysteresis`. At least 0 and
    /// less than `hold`.
    pub hysteresis_tenths: i32,
}

/// A metric a device limit reads (#11 B).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[non_exhaustive]
pub enum Metric {
    /// `battery_c`: the battery's temperature, in degrees Celsius.
    BatteryC,
    /// `zone_c`: the hottest thermal zone's temperature, in degrees Celsius.
    ZoneC,
    /// `thermal_status`: the thermal service's level, 0 (none) to 6 (shutdown).
    ThermalStatus,
}

impl Metric {
    /// The metric's key in `[resource.<name>.adb.limit.<metric>]`.
    #[must_use]
    pub fn key(self) -> &'static str {
        match self {
            Self::BatteryC => "battery_c",
            Self::ZoneC => "zone_c",
            Self::ThermalStatus => "thermal_status",
        }
    }

    /// Whether the metric is a temperature in degrees Celsius.
    #[must_use]
    pub fn is_temperature(self) -> bool {
        matches!(self, Self::BatteryC | Self::ZoneC)
    }
}

/// `[resource.<name>.adb] every`'s default.
pub const ADB_EVERY: Duration = Duration::from_secs(30);

/// The shortest `[resource.<name>.adb] every`: each sample costs host CPU and device wake time.
pub const ADB_EVERY_MIN: Duration = Duration::from_secs(5);

/// The longest `[resource.<name>.adb] every`: a disconnect is detected within one period.
pub const ADB_EVERY_MAX: Duration = Duration::from_mins(10);

/// `[retention] device_samples`'s default.
pub const DEFAULT_DEVICE_SAMPLES: Duration = Duration::from_hours(7 * 24);

/// `[resource.<name>] probe_timeout`'s default.
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(10);

/// The longest `[resource.<name>] probe_timeout`: a probe runs inside a repository's poll.
pub const PROBE_TIMEOUT_MAX: Duration = Duration::from_secs(60);

/// `[resource.<name>] quarantine_grace`'s default (#206).
pub const QUARANTINE_GRACE: Duration = Duration::from_secs(60);

/// The longest `[resource.<name>] quarantine_grace`.
pub const QUARANTINE_GRACE_MAX: Duration = Duration::from_mins(10);

/// `[resource.<name>.artifact.<artifact>]` (#44 C): a file the verdict builds and pushes to a
/// device. The daemon never pushes it; it asks the device for its copy's digest after the run.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Artifact {
    /// `local`: the built file, absolute, or relative to the verdict's working directory
    /// (`/`-separated, no `..` component). Required.
    pub local: String,
    /// `device`: the file's path on the device, passed to `digest` as `BOSUN_ARTIFACT_DEVICE`.
    /// Required, non-empty.
    pub device: String,
    /// `digest`: a shell command that prints the SHA-256 of the device's copy. Required.
    pub digest: String,
    /// `timeout`: how long `digest` may run. Default 2 minutes.
    pub timeout: Duration,
}

/// The default [`Artifact::timeout`].
pub const ARTIFACT_TIMEOUT: Duration = Duration::from_secs(120);

/// `repo.<name>.queue`: where the repository's items come from (#5).
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Queue {
    /// `kind = "local_file"`, `file = '<absolute path>'`: the local-file backend.
    LocalFile {
        /// The file holding the cards.
        file: PathBuf,
    },
    /// `kind = "projects"`, `owner`, `number`: a GitHub Projects v2 board.
    Projects {
        /// The user or organisation that owns the project.
        owner: String,
        /// The project's number.
        number: u64,
    },
    /// `kind = "board"`: cards in the identity's database.
    Board,
}

/// `repo.<name>.verdict`.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Verdict {
    /// The repository's `timeout` for verdicts. Defaults to 30 minutes.
    /// See [card settings][settings] for precedence.
    pub timeout: Duration,
    /// `shell`: the program that runs a verdict as `<shell> -c <verdict>`. Default `None`:
    /// `sh`, on Windows resolved from the Git installation (#7, D4).
    pub shell: Option<String>,
    /// `unready_exit` (#204): the exit code by which the verdict says a resource it needs was
    /// not ready, from 2 to 125. Default `None`: off, every non-zero code is a failure.
    pub unready_exit: Option<u8>,
    /// `unready_backoff`: how long a not-ready run parks the item before the verdict runs
    /// again. Default 5 minutes.
    pub unready_backoff: Duration,
    /// `unready_cap`: the not-ready runs allowed per item; one more is Needs you with
    /// `resource_unready`. Default 6.
    pub unready_cap: u32,
    timeout_configured: bool,
}

impl Verdict {
    /// The timeout explicitly set in the repository table.
    #[must_use]
    pub fn configured_timeout(&self) -> Option<Duration> {
        self.timeout_configured.then_some(self.timeout)
    }
}

/// The default of [`Verdict::unready_backoff`].
pub const DEFAULT_UNREADY_BACKOFF: Duration = Duration::from_mins(5);

/// The default of [`Verdict::unready_cap`].
pub const DEFAULT_UNREADY_CAP: u32 = 6;

impl Default for Verdict {
    fn default() -> Self {
        Self {
            timeout: Duration::from_mins(30),
            shell: None,
            unready_exit: None,
            unready_backoff: DEFAULT_UNREADY_BACKOFF,
            unready_cap: DEFAULT_UNREADY_CAP,
            timeout_configured: false,
        }
    }
}

/// `repo.<name>.worktree.shared_build` (#8, E1): the one build directory the repository's
/// worktrees share, behind an exclusive lease.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct SharedBuild {
    /// `dir`: the directory; never the repository's path, under it, or under the worktree
    /// root.
    pub dir: PathBuf,
    /// `resource`: the name of the `[resource.<name>]` that guards it; it exists and has
    /// `capacity = 1`.
    pub resource: String,
    /// `env`: the variable the directory is injected as. Default [`DEFAULT_SHARED_BUILD_ENV`].
    pub env: String,
}

/// The default of `repo.<name>.worktree.shared_build.env`.
pub const DEFAULT_SHARED_BUILD_ENV: &str = "CARGO_TARGET_DIR";

/// `repo.<name>.landing` (#8).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct Landing {
    /// `mode`. Default `local`.
    pub mode: LandingMode,
    /// `target`: the branch the item is claimed from and lands on, a valid bare branch name.
    /// Default `None`: the branch the item was claimed from. Always `None` without
    /// `repo.<name>.worktree` (E19).
    pub target: Option<String>,
    /// `merge`: how `mode = "merge"` lands.
    pub merge: Merge,
    /// `pr`: the pull request `mode = "pr"` opens.
    pub pr: PullRequest,
}

/// `repo.<name>.landing.mode`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum LandingMode {
    /// `local`: the dogfood mode (E6, E20): `merge` with the method `ff` and no push, onto the
    /// branch the item was claimed from. Without a worktree the commits stay on the current
    /// branch, as in stage 1.
    #[default]
    Local,
    /// `merge`: the run branch is merged into the target with [`Merge::method`]. Needs
    /// `repo.<name>.worktree`.
    Merge,
    /// `pr`: the item's branch is pushed and a pull request into the target is opened. Needs
    /// `repo.<name>.worktree`.
    Pr,
}

impl LandingMode {
    fn parse(text: &str) -> Option<Self> {
        match text {
            "local" => Some(Self::Local),
            "merge" => Some(Self::Merge),
            "pr" => Some(Self::Pr),
            _ => None,
        }
    }
}

/// `repo.<name>.landing.merge`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct Merge {
    /// `method`. Default `ff`.
    pub method: MergeMethod,
    /// `push`: push the target after the merge. Default false; `true` is refused in this
    /// version.
    pub push: bool,
}

/// `repo.<name>.landing.merge.method`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum MergeMethod {
    /// `ff`: the target is fast-forwarded to the run branch.
    #[default]
    Ff,
    /// `squash`: the run branch becomes one commit on the target.
    Squash,
    /// `no-ff`: a merge commit, even when a fast-forward is possible.
    NoFf,
}

impl MergeMethod {
    fn parse(text: &str) -> Option<Self> {
        match text {
            "ff" => Some(Self::Ff),
            "squash" => Some(Self::Squash),
            "no-ff" => Some(Self::NoFf),
            _ => None,
        }
    }
}

/// `repo.<name>.landing.pr`.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct PullRequest {
    /// `draft`: open the pull request as a draft. Default true.
    pub draft: bool,
    /// `reviewers`: logins asked for a review. Default empty.
    pub reviewers: Vec<String>,
    /// `labels`: labels put on it. Default empty.
    pub labels: Vec<String>,
}

impl Default for PullRequest {
    fn default() -> Self {
        Self {
            draft: true,
            reviewers: Vec::new(),
            labels: Vec::new(),
        }
    }
}

/// `repo.<name>.mcp_servers.<name>`: one stdio MCP server.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct McpServer {
    /// `command`: the program.
    pub command: String,
    /// `args`. Default empty.
    pub args: Vec<String>,
    /// `env`: variables for the server. Default empty. Secrets never go here (#4).
    pub env: BTreeMap<String, String>,
}

/// `repo.<name>.budget`: the repository's per-item caps (#10).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct ItemBudget {
    /// Input-equivalent tokens.
    pub eqv: Option<u64>,
    /// Wall-clock time.
    pub wall: Option<Duration>,
}

/// `[budget]`: configured caps, in input-equivalent tokens (eqv) and wall-clock time (#7).
/// Measured limit windows replace the daily cap in #10.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct Budget {
    /// `item_eqv`: per item for providers with a transcript reader. Exceeding it kills the
    /// session and sends the item to Needs you. Default `None`: no cap.
    pub item_eqv: Option<u64>,
    /// `item_wall_clock`: per item, the same. Default `None`.
    pub item_wall_clock: Option<Duration>,
    /// `daily_eqv`: reaching it parks the queue until local midnight. Default `None`.
    pub daily_eqv: Option<u64>,
    /// `reserve_eqv`: headroom kept for interactive work, subtracted from the daily cap.
    /// Default 0; less than `daily_eqv` when both are set.
    pub reserve_eqv: u64,
}

/// `[daemon]`.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Daemon {
    /// `auto_pause`: pause a repository while an interactive session works in its checkout.
    /// Default true.
    pub auto_pause: bool,
    /// `auto_pause_idle`: how long an interactive session stays idle before the automatic
    /// pause clears. Default 30 minutes.
    pub auto_pause_idle: Duration,
    /// `question_grace`: how long a session lives after a blocking question. Default 30 s.
    pub question_grace: Duration,
    /// `kill_grace`: between asking a child to stop and killing its tree. Default 10 s.
    pub kill_grace: Duration,
    /// `hello_timeout`: how long `bosun-mcp` has to say hello after spawn. Default 30 s.
    pub hello_timeout: Duration,
    /// `park_cap`: uncounted parks and resumes per item before it goes to Needs you. Default 5.
    pub park_cap: u32,
    /// `mcp_call_cap`: calls of each agent tool per attempt. Default 20.
    pub mcp_call_cap: u32,
    /// `fast_death_sessions`: the fast-death breaker (#7) pauses a repository after this many
    /// sessions in a row, across its items, crashed by themselves within
    /// [`Daemon::fast_death_within`] of their spawn. Default 3. Daemon-wide.
    pub fast_death_sessions: u32,
    /// `fast_death_within`: how soon after its spawn a crash counts toward the breaker.
    /// Default 60 s. Daemon-wide.
    pub fast_death_within: Duration,
    /// `web_port`: IPv4-loopback board HTTP port at startup. Default `None`: disabled.
    /// Zero selects an ephemeral port. Requires a daemon built with the `web` feature.
    pub web_port: Option<u16>,
    /// Stable bearer for the loopback dashboard. If unset, each start generates one.
    pub web_token: Option<WebToken>,
    /// `[daemon.telegram_bot]`: opt-in Telegram commands at startup.
    pub telegram_bot: Option<TelegramBot>,
}

/// A web credential kept out of debug output.
#[derive(Clone, PartialEq, Eq)]
pub struct WebToken(String);

impl WebToken {
    /// The token to use as the web bearer.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for WebToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("[redacted]")
    }
}

/// One notification channel and its allowlisted users.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TelegramBot {
    pub identity: String,
    pub channel: String,
    pub access: TelegramAccess,
    /// Include redacted, truncated card titles in command replies. Defaults to false.
    pub report_include_titles: bool,
    /// Enable local Telegram draft previews and confirmations. Defaults to false.
    pub draft_enabled: bool,
    /// Select the optional draft planner adapter. Defaults to the local template.
    pub draft_planner: TelegramDraftPlanner,
    /// Include truncated board titles in the planner's context. Defaults to false.
    pub draft_include_titles: bool,
}

/// Adapter used for Telegram draft previews when drafting is enabled.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum TelegramDraftPlanner {
    #[default]
    Disabled,
    Fake,
}

/// Access to a bot's commands in private chats.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TelegramAccess {
    Users(BTreeSet<i64>),
    Legacy { chat_id: i64, sender_id: i64 },
}

impl Default for Daemon {
    fn default() -> Self {
        Self {
            auto_pause: true,
            auto_pause_idle: Duration::from_mins(30),
            question_grace: Duration::from_secs(30),
            kill_grace: Duration::from_secs(10),
            hello_timeout: Duration::from_secs(30),
            park_cap: 5,
            mcp_call_cap: 20,
            fast_death_sessions: 3,
            fast_death_within: Duration::from_mins(1),
            web_port: None,
            web_token: None,
            telegram_bot: None,
        }
    }
}

/// `[retention]`.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Retention {
    /// `reingest_window`: how far back `bosun reingest` is expected to reach; `bosun doctor`
    /// warns when a provider deletes transcripts sooner (#3).
    pub reingest_window: Duration,
    /// `device_samples` (#11 B): how long `device_sample` keeps a sample. Default
    /// [`DEFAULT_DEVICE_SAMPLES`]; whole hours, days or weeks.
    pub device_samples: Duration,
}

/// Parses and validates the text of a configuration file. `probe` tells whether each
/// database directory is on a local disk; [`SystemProbe`] is the real one.
///
/// # Errors
///
/// [`Error::Invalid`] with every problem found: malformed TOML (one problem, with its line
/// and column), a value of the wrong shape, or a failed validation.
pub fn parse(text: &str, probe: &dyn DiskProbe) -> Result<Config, Error> {
    let mut problems = Vec::new();
    let Some(draft) = read::read(text, &mut problems) else {
        return Err(Error::Invalid(problems));
    };
    validate::validate(&draft, probe, &mut problems);
    if !problems.is_empty() {
        problems.sort_by_key(|p| p.location.map(|at| (at.line, at.column)));
        return Err(Error::Invalid(problems));
    }

    let path = |value: Option<read::PathValue>| value.map(|v| v.path);
    let identities = draft
        .identities
        .into_iter()
        .filter_map(|i| {
            Some((
                i.name,
                Identity {
                    claude_config_dir: i.claude_config_dir?.path,
                    database: i.database?.path,
                    github_host: i.github_host,
                    github_login: i.github_login,
                    gh_config_dir: path(i.gh_config_dir),
                    git_config: path(i.git_config),
                    ssh_key: path(i.ssh_key),
                    codex_home: path(i.codex_home),
                    codex_probe: i.codex_probe,
                    remote_allowlist: i.remote_allowlist,
                    author_allowlist: i.author_allowlist,
                    presets: i.presets,
                    default_preset: i.default_preset.map(|(label, _)| label),
                    sessions: i.sessions,
                    reserve_pct: i.reserve_pct,
                },
            ))
        })
        .collect();
    let repos = draft
        .repos
        .into_iter()
        .filter_map(|r| {
            let path = r.path?;
            Some((
                r.name,
                Repo {
                    path: path.path,
                    key: path.key,
                    identity: r.identity?.0,
                    queue: r.queue,
                    model: r.model,
                    preset: r.preset.map(|(label, _)| label),
                    fallback: r.fallback.map(|(labels, _)| labels),
                    effort: r.effort,
                    budget: r.budget,
                    verdict: r.verdict,
                    post_batch: r.post_batch,
                    policy: r.policy,
                    build_dirs: r.build_dirs,
                    landing: r.landing.landing,
                    mcp_servers: r.mcp_servers,
                    worktree: r.worktree.and_then(|w| {
                        Some(Worktree {
                            root: w.root?.path,
                            setup: w.setup,
                            teardown: w.teardown,
                            disk_floor: w.disk_floor,
                            shared_build: w.shared_build.and_then(|s| {
                                Some(SharedBuild {
                                    dir: s.dir?.path,
                                    resource: s.resource?.0,
                                    env: s.env,
                                })
                            }),
                        })
                    }),
                    sweep: r.sweep,
                    auto_pause: r.auto_pause,
                    // Mutant (`mutant_config_publish_proposals_default_on`): absent reads as on.
                    publish_proposals: r.publish_proposals.map_or(
                        bosun_mutant::mutant!("mutant_config_publish_proposals_default_on"),
                        |(on, _)| on,
                    ),
                    priority: r.priority.unwrap_or_default(),
                    priority_configured: r.priority.is_some(),
                },
            ))
        })
        .collect();
    Ok(Config {
        identities,
        repos,
        retention: Retention {
            reingest_window: draft.reingest_window,
            device_samples: draft.device_samples,
        },
        budget: draft.budget,
        daemon: draft.daemon,
        resources: draft.resources,
        notices: draft.notices,
    })
}

/// Reads and parses the file at `path`; see [`parse`].
///
/// # Errors
///
/// [`Error::Read`] when the file cannot be read, otherwise as [`parse`].
pub fn load(path: &Path, probe: &dyn DiskProbe) -> Result<Config, Error> {
    let text = std::fs::read_to_string(path).map_err(|source| Error::Read {
        path: path.to_owned(),
        source,
    })?;
    parse(&text, probe)
}

/// The outcome of [`reload`]: the configuration in force afterwards, and why the new text was
/// refused, if it was.
#[derive(Debug)]
#[non_exhaustive]
pub struct Reload {
    /// The new configuration when the text is valid; otherwise the previous one, unchanged.
    pub config: Config,
    /// Why the text was refused: every problem, each with its line and column where it has
    /// one. The daemon reports it as an event and a status line (#4).
    pub error: Option<Error>,
}

/// Re-reads the configuration after the file changed. An invalid edit never replaces a valid
/// configuration: a broken hand edit leaves `previous` in force and returns the error (#4).
#[must_use]
pub fn reload(previous: Config, text: &str, probe: &dyn DiskProbe) -> Reload {
    match parse(text, probe) {
        Ok(config) => Reload {
            config,
            error: None,
        },
        Err(error) => {
            let config = if bosun_mutant::mutant!("mutant_config_reload_adopts_invalid") {
                // Mutant: the refused edit is adopted, as if it named nothing.
                drop(previous);
                Config {
                    identities: BTreeMap::new(),
                    repos: BTreeMap::new(),
                    retention: Retention {
                        reingest_window: read::DEFAULT_REINGEST_WINDOW,
                        device_samples: DEFAULT_DEVICE_SAMPLES,
                    },
                    budget: Budget::default(),
                    daemon: Daemon::default(),
                    resources: BTreeMap::new(),
                    notices: Vec::new(),
                }
            } else {
                previous
            };
            Reload {
                config,
                error: Some(error),
            }
        }
    }
}

/// Where the configuration file is on this platform (see the crate documentation), or `None`
/// when the environment names no home directory.
#[must_use]
pub fn default_path() -> Option<PathBuf> {
    default_path_in(&|name| std::env::var_os(name))
}

fn default_path_in(env: &dyn Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    let var = |name: &str| {
        env(name)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
    };
    if let Some(path) = var("BOSUN_CONFIG") {
        return Some(path);
    }
    let absolute = |name: &str| var(name).filter(|path| path.is_absolute());
    let dir = if cfg!(windows) {
        absolute("LOCALAPPDATA")?
    } else if cfg!(target_os = "macos") {
        absolute("HOME")?
            .join("Library")
            .join("Application Support")
    } else {
        absolute("XDG_CONFIG_HOME").or_else(|| Some(absolute("HOME")?.join(".config")))?
    };
    Some(dir.join("bosun").join("config.toml"))
}
