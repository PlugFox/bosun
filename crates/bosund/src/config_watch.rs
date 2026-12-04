//! Watching the configuration file (#4, #55, #62): an edit is read again and, when valid,
//! replaces the configuration the loops see; an invalid edit keeps the previous one in force
//! and is reported.
//!
//! The file is compared by content every [`INTERVAL`] (a poll, not a file-system watch: an
//! editor's save is often a rename, and a poll survives that on every platform).
//!
//! # What waits for the next daemon start (#186)
//!
//! A loop reads its repository's configuration live from the channel (`executor::lookup`), so
//! a repository's policy, model, verdict, worktree, landing, sweep and the rest (and
//! `[budget]` and an identity's `budget.reserve`, read at the loop's next usage read, #10) take
//! effect at the next item or the next check. The queue methods use live settings for lint
//! and explanation, including the identity's presets (#9), as the loop's lint and claim do.
//! Some state is built once at start, from the configuration as read then:
//!
//! - `state::open` builds one store and one ingest per identity (`bosun_ingest::plans`: its
//!   `database`, its `claude_config_dir`, the `path` of each of its repositories), the list of
//!   each identity's repositories (their `identity`), their commit reader (their `path`), their
//!   board (`executor::board::Board::of`: the repository's `queue`, its `path`, whose `origin`
//!   names the GitHub repository, and a clone of its whole identity, which the board's `gh`
//!   reads through `executor::identity::bundle`: `github_login`, `gh_config_dir`,
//!   `git_config`, `ssh_key`, `claude_config_dir`, `codex_home`, `github_host` and
//!   `remote_allowlist`; and `author_allowlist` in the Projects v2 binding), and each
//!   identity's `author_allowlist` and resource names.
//! - `loops::Loops::start_all` starts one loop per repository with a queue, as configured then.
//! - `leases::Leases::new` reads `[resource.<name>]`.
//! - The HTTP listener reads `daemon.web_port` and `daemon.web_token`.
//! - The Telegram poller reads `daemon.telegram_bot`.
//!
//! A repository added under an identity the daemon serves is served at the reload instead
//! (`loops::Loops::run`, #10): registered in the identity's store, its board built, scanned,
//! and its loop started, as at a start. The configuration the daemon serves ([`Baseline`]) is
//! the one it started with, with each repository a reload served put in as it was served.
//!
//! So [`restart_only`] names, against that baseline: a repository added under an identity the
//! daemon does not serve; a repository's `identity`, `queue` or `path` changed (the loop reads
//! `path` live, but its ingest, commit reader and board keep the old one, a mixed state that
//! only a start ends); an identity added or removed, or any of its fields changed (each is
//! read by one of the above); a resource added, removed or changed; the HTTP port changed.
//! Each line is logged once, after the reload line ([`Pending`]); an edit that puts a field
//! back clears its line, and a line that comes back is logged again.
//!
//! A repository removed from the configuration gives no line either: its loop claims nothing
//! new (its `lookup` fails), its item in flight goes to Needs you (`config_changed`: the
//! repository's hashes are gone, which counts as a change), and the loop stops once nothing of
//! it is in flight and its board writes are sent, or after `loops::REMOVED_GRACE_MS` with the
//! rest kept in the store (`loops::may_end`). The registry then stops serving it
//! (`loops::Step::Drop`: out of its identity's set, the commit scan, the blockers and the
//! baseline); its items and history stay in the store. Configured again before its loop
//! stopped, it goes on; after, it is added as any new repository.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use bosun_config::{Config, DiskProbe, Identity};
#[cfg(feature = "web")]
use sha2::Digest as _;
use tokio::sync::watch;
use tokio::task::JoinHandle;

/// How often the file is read.
pub(crate) const INTERVAL: Duration = Duration::from_secs(1);

/// The end of every line of [`restart_only`].
const NEXT_START: &str = "takes effect at the next daemon start";

/// What the watcher reports about the last version of the file it processed.
#[derive(Debug, Clone, Default)]
pub(crate) struct Reported(Arc<watch::Sender<Seen>>);

#[derive(Debug, Default)]
pub(crate) struct Seen {
    error: Option<String>,
    logged: Vec<String>,
    #[cfg(feature = "web")]
    pub(crate) observation: Option<Observation>,
}

#[cfg(feature = "web")]
#[derive(Debug, Clone, Copy)]
pub(crate) struct Observation {
    pub(crate) digest: [u8; 32],
    pub(crate) accepted: bool,
    pub(crate) last_successful_reload_ms: Option<i64>,
}

impl Reported {
    /// The error of the file as it is now, if its last edit was invalid.
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "the status methods (#70) report it")
    )]
    pub(crate) fn get(&self) -> Option<String> {
        self.0.borrow().error.clone()
    }

    /// The lines the last reload logged, in order.
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "the tests read what was logged")
    )]
    pub(crate) fn logged(&self) -> Vec<String> {
        self.0.borrow().logged.clone()
    }

    #[cfg(feature = "web")]
    pub(crate) fn subscribe(&self) -> watch::Receiver<Seen> {
        self.0.subscribe()
    }
}

/// One read of the file's new `text` over `previous`: the configuration now in force, and the
/// error when the edit was invalid (then it is `previous`).
pub(crate) fn reload(
    previous: &Config,
    text: &str,
    probe: &dyn DiskProbe,
) -> (Config, Option<String>) {
    let reload = bosun_config::reload(previous.clone(), text, probe);
    (reload.config, reload.error.map(|e| e.to_string()))
}

/// The configuration as the daemon serves it: the one it started with, with each repository a
/// reload served put in as it was served (#10). Clones share one.
#[derive(Debug, Clone)]
pub(crate) struct Baseline(Arc<Mutex<Arc<Config>>>);

impl Baseline {
    /// The baseline of a daemon started with `config`.
    pub(crate) fn new(config: Config) -> Self {
        Self(Arc::new(Mutex::new(Arc::new(config))))
    }

    /// The configuration as served now.
    pub(crate) fn get(&self) -> Arc<Config> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Records that the repository `name` is served as `repo`.
    pub(crate) fn serve(&self, name: &str, repo: &bosun_config::Repo) {
        let mut guard = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let mut next = Config::clone(&guard);
        next.repos.insert(name.to_owned(), repo.clone());
        *guard = Arc::new(next);
    }

    /// Records that the repository `name` is no longer served.
    pub(crate) fn unserve(&self, name: &str) {
        let mut guard = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let mut next = Config::clone(&guard);
        next.repos.remove(name);
        *guard = Arc::new(next);
    }
}

/// Every difference between the configuration the daemon serves (`served`, its [`Baseline`])
/// and `now` that takes effect only at the next daemon start (see the module docs):
/// repositories by name, then identities by name, then resources by name. Each line ends in
/// "takes effect at the next daemon start".
pub(crate) fn restart_only(served: &Config, now: &Config) -> Vec<String> {
    let mut lines = Vec::new();
    if served.daemon.web_port != now.daemon.web_port {
        lines.push(format!("daemon.web_port: the HTTP listener {NEXT_START}"));
    }
    if served.daemon.web_token != now.daemon.web_token {
        lines.push(format!(
            "daemon.web_token: the dashboard credential {NEXT_START}"
        ));
    }
    if served.daemon.telegram_bot != now.daemon.telegram_bot {
        lines.push(format!(
            "daemon.telegram_bot: the Telegram poller {NEXT_START}"
        ));
    }
    for (name, before, after) in pairs(&served.repos, &now.repos) {
        match (before, after) {
            (None, Some(after)) => {
                // Mutant (`mutant_reload_add_still_restart_only`): a repository of a served
                // identity waits for the next start as well.
                if bosun_mutant::mutant!("mutant_reload_add_still_restart_only") {
                    lines.push(format!("repository {name} is added: its loop {NEXT_START}"));
                } else if !served.identities.contains_key(&after.identity) {
                    lines.push(format!(
                        "repository {name} is added: its identity {} is not served; its loop \
                         {NEXT_START}",
                        after.identity
                    ));
                }
            }
            (Some(before), Some(after)) => {
                for field in repo_changes(before, after) {
                    lines.push(format!(
                        "repository {name}: its {field} changed: {NEXT_START}"
                    ));
                }
            }
            // A repository removed: the reload stops its loop and stops serving it
            // (`loops::Loops::run`).
            (Some(_) | None, None) => {}
        }
    }
    for (name, before, after) in pairs(&served.identities, &now.identities) {
        match (before, after) {
            (None, Some(_)) => lines.push(format!(
                "identity {name} is added: its store, ingest and loops take effect at the \
                 next daemon start"
            )),
            (Some(_), None) => lines.push(format!(
                "identity {name} is removed: it is served until its removal {NEXT_START}"
            )),
            (Some(before), Some(after)) => {
                for field in identity_changes(before, after) {
                    lines.push(format!(
                        "identity {name}: its {field} changed: {NEXT_START}"
                    ));
                }
            }
            (None, None) => {}
        }
    }
    for (name, before, after) in pairs(&served.resources, &now.resources) {
        match (before, after) {
            (None, Some(_)) => lines.push(format!("resource {name} is added: {NEXT_START}")),
            (Some(_), None) => lines.push(format!("resource {name} is removed: {NEXT_START}")),
            (Some(before), Some(after)) => {
                // Its kind, capacity or scope.
                if before != after {
                    lines.push(format!("resource {name} changed: {NEXT_START}"));
                }
            }
            (None, None) => {}
        }
    }
    lines
}

/// Whether the repository or its identity has a changed binding that waits for a restart.
#[cfg(feature = "web")]
pub(crate) fn repo_restart_pending(served: &Config, now: &Config, name: &str) -> bool {
    let Some(after) = now.repos.get(name) else {
        return false;
    };
    if let Some(before) = served.repos.get(name)
        && repo_changes(before, after).next().is_some()
    {
        return true;
    }
    identity_restart_pending(served, now, &after.identity)
}

/// Whether this identity's binding differs from the one the daemon serves.
#[cfg(feature = "web")]
pub(crate) fn identity_restart_pending(served: &Config, now: &Config, name: &str) -> bool {
    match (served.identities.get(name), now.identities.get(name)) {
        (Some(before), Some(after)) => !identity_changes(before, after).is_empty(),
        _ => true,
    }
}

fn repo_changes(
    before: &bosun_config::Repo,
    after: &bosun_config::Repo,
) -> impl Iterator<Item = &'static str> + use<> {
    // Mutant (`mutant_reload_misses_queue_change`): the queue is not compared.
    let queue =
        before.queue != after.queue && !bosun_mutant::mutant!("mutant_reload_misses_queue_change");
    [
        ("identity", before.identity != after.identity),
        ("queue", queue),
        ("path", before.path != after.path),
    ]
    .into_iter()
    .filter_map(|(field, changed)| changed.then_some(field))
}

/// The names of either map, in order, with each one's value in `start` and in `now`.
fn pairs<'a, V>(
    start: &'a BTreeMap<String, V>,
    now: &'a BTreeMap<String, V>,
) -> Vec<(&'a str, Option<&'a V>, Option<&'a V>)> {
    let names: BTreeSet<&String> = start.keys().chain(now.keys()).collect();
    names
        .into_iter()
        .map(|name| (name.as_str(), start.get(name), now.get(name)))
        .collect()
}

/// The keys of an identity that differ, in the order of the file's documentation.
fn identity_changes(before: &Identity, after: &Identity) -> Vec<&'static str> {
    [
        (
            "claude_config_dir",
            before.claude_config_dir != after.claude_config_dir,
        ),
        ("database", before.database != after.database),
        ("github_host", before.github_host != after.github_host),
        ("github_login", before.github_login != after.github_login),
        ("gh_config_dir", before.gh_config_dir != after.gh_config_dir),
        ("git_config", before.git_config != after.git_config),
        ("ssh_key", before.ssh_key != after.ssh_key),
        ("codex_home", before.codex_home != after.codex_home),
        (
            "remote_allowlist",
            before.remote_allowlist != after.remote_allowlist,
        ),
        (
            "author_allowlist",
            before.author_allowlist != after.author_allowlist,
        ),
        // Mutant (`mutant_reload_preset_named`): a preset edit is named as waiting for a restart.
        (
            "preset",
            bosun_mutant::mutant!("mutant_reload_preset_named") && before.presets != after.presets,
        ),
        // Mutant (`mutant_reload_reserve_named`): the reserve, which the loop reads live, is
        // named as waiting for a restart.
        (
            "budget",
            bosun_mutant::mutant!("mutant_reload_reserve_named")
                && before.reserve_pct != after.reserve_pct,
        ),
    ]
    .into_iter()
    .filter_map(|(field, changed)| changed.then_some(field))
    .collect()
}

/// The lines of [`restart_only`] the previous valid reload gave: a reload logs only the lines
/// not among them.
#[derive(Debug, Default)]
pub(crate) struct Pending(BTreeSet<String>);

impl Pending {
    /// The lines of `now` not given by the previous reload, in `now`'s order; `now` becomes
    /// the previous reload's.
    pub(crate) fn update(&mut self, now: &[String]) -> Vec<String> {
        let new = now
            .iter()
            // Mutant (`mutant_reload_relogs_pending`): every line is new at every reload.
            .filter(|line| {
                bosun_mutant::mutant!("mutant_reload_relogs_pending") || !self.0.contains(*line)
            })
            .cloned()
            .collect();
        self.0 = now.iter().cloned().collect();
        new
    }
}

/// The lines one reload of `path` logs: the reload line (with `error` when the edit was
/// invalid, else the count of `pending` changes that wait for the next start), then each of
/// `new` (the pending lines not logged before).
pub(crate) fn report(
    path: &std::path::Path,
    error: Option<&str>,
    pending: usize,
    new: &[String],
) -> Vec<String> {
    let path = path.display();
    let first = match (error, pending) {
        (Some(e), _) => {
            format!("bosund: {path}: the edit is invalid, the previous configuration stays: {e}")
        }
        (None, 0) => format!("bosund: {path}: configuration reloaded"),
        (None, 1) => {
            format!("bosund: {path}: configuration reloaded; 1 change {NEXT_START}")
        }
        (None, n) => format!(
            "bosund: {path}: configuration reloaded; {n} changes take effect at the next \
             daemon start"
        ),
    };
    std::iter::once(first)
        .chain(new.iter().map(|line| format!("bosund: {path}: {line}")))
        .collect()
}

/// Watches `path`, publishing each valid edit on `tx`, until the task is aborted. Each valid
/// edit is compared with `baseline`, the configuration the daemon serves.
pub(crate) fn spawn(
    path: PathBuf,
    tx: watch::Sender<Arc<Config>>,
    probe: Arc<dyn DiskProbe + Send + Sync>,
    every: Duration,
    reported: Reported,
    baseline: Baseline,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        // Validate even the first observed bytes. The file may have changed since startup read it.
        let mut last = None;
        let mut pending = Pending::default();
        let mut waiting = 0;
        loop {
            tokio::time::sleep(every).await;
            let Ok(now) = tokio::fs::read(&path).await else {
                // Mid-save, or removed: the configuration in force stays.
                continue;
            };
            if last.as_ref() == Some(&now) {
                continue;
            }
            let previous = tx.borrow().clone();
            let (config, error) = match std::str::from_utf8(&now) {
                Ok(text) => reload(&previous, text, probe.as_ref()),
                Err(_) => (
                    Config::clone(&previous),
                    Some("expected UTF-8 TOML".to_owned()),
                ),
            };
            // An invalid edit leaves what is pending as it is.
            let new = if error.is_none() {
                let lines = restart_only(&baseline.get(), &config);
                waiting = lines.len();
                pending.update(&lines)
            } else {
                Vec::new()
            };
            let logged = if last.is_none() && error.is_none() && config == *previous && waiting == 0
            {
                Vec::new()
            } else {
                report(&path, error.as_deref(), waiting, &new)
            };
            for line in &logged {
                crate::log::log!("{line}");
            }
            // Readers of the report and live config see the same publication.
            reported.0.send_modify(|seen| {
                #[cfg(feature = "web")]
                let observation = Some(Observation {
                    digest: sha2::Sha256::digest(&now).into(),
                    accepted: error.is_none(),
                    last_successful_reload_ms: if error.is_none() {
                        Some(crate::overview::now_ms())
                    } else {
                        seen.observation
                            .and_then(|last| last.last_successful_reload_ms)
                    },
                });
                if config != *previous {
                    tx.send_replace(Arc::new(config));
                }
                *seen = Seen {
                    error,
                    logged,
                    #[cfg(feature = "web")]
                    observation,
                };
            });
            last = Some(now);
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A configuration of identity `test` and repository `demo` (its board at `board`, its
    /// checkout at `repo`), `protected` as its policy's list, then `more`.
    fn text_of(
        dir: &std::path::Path,
        repo: &str,
        board: &str,
        protected: &str,
        more: &str,
    ) -> String {
        let db = dir.join("db").join("bosun.db");
        format!(
            "[identity.test]\nclaude_config_dir = '{}'\ndatabase = '{}'\n\n\
             [repo.demo]\npath = '{}'\nidentity = 'test'\n\
             queue = {{ kind = 'local_file', file = '{}' }}\nmodel = 'opus'\n\n\
             [repo.demo.policy]\nprotected = [{protected}]\n\n{more}",
            dir.join("claude").display(),
            db.display(),
            dir.join(repo).display(),
            dir.join(board).display(),
        )
    }

    fn text(dir: &std::path::Path, protected: &str) -> String {
        text_of(dir, "repo", "board.toml", protected, "")
    }

    /// `[repo.beta]` of identity `test`, at `<dir>/beta`.
    fn beta(dir: &std::path::Path) -> String {
        beta_of(dir, "beta", "test")
    }

    /// `[repo.beta]` of `identity`, at `<dir>/<sub>`.
    fn beta_of(dir: &std::path::Path, sub: &str, identity: &str) -> String {
        format!(
            "[repo.beta]\npath = '{}'\nidentity = '{identity}'\n",
            dir.join(sub).display()
        )
    }

    /// `[identity.gamma]`, of its own directories.
    fn gamma(dir: &std::path::Path) -> String {
        format!(
            "[identity.gamma]\nclaude_config_dir = '{}'\ndatabase = '{}'\n",
            dir.join("claude-gamma").display(),
            dir.join("db-gamma").join("bosun.db").display(),
        )
    }

    fn scene() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for sub in [
            "claude",
            "db",
            "repo",
            "beta",
            "moved",
            "claude-gamma",
            "db-gamma",
        ] {
            std::fs::create_dir_all(dir.path().join(sub)).unwrap();
        }
        dir
    }

    fn parse(text: &str) -> Config {
        bosun_config::parse(text, &bosun_config::SystemProbe::new()).unwrap()
    }

    #[tokio::test]
    async fn an_invalid_edit_keeps_the_previous_configuration_and_is_reported() {
        let dir = scene();
        let path = dir.path().join("config.toml");
        let probe: Arc<dyn DiskProbe + Send + Sync> = Arc::new(bosun_config::SystemProbe::new());
        std::fs::write(&path, text(dir.path(), "'a'")).unwrap();
        let first = bosun_config::load(&path, probe.as_ref()).unwrap();
        let (tx, mut rx) = watch::channel(Arc::new(first.clone()));
        let reported = Reported::default();
        let task = spawn(
            path.clone(),
            tx,
            probe,
            Duration::from_millis(20),
            reported.clone(),
            Baseline::new(first.clone()),
        );

        std::fs::write(&path, "[identity.test\nbroken").unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while reported.get().is_none() {
            assert!(std::time::Instant::now() < deadline, "no error reported");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(**rx.borrow(), first, "the previous configuration stays");
        assert!(!rx.has_changed().unwrap());

        std::fs::write(&path, text(dir.path(), "'a', 'b'")).unwrap();
        tokio::time::timeout(Duration::from_secs(10), rx.changed())
            .await
            .expect("a valid edit is published")
            .unwrap();
        assert!(rx.borrow().repos["demo"].policy.protects("b"));
        assert_eq!(reported.get(), None, "the error clears with the fix");
        task.abort();
    }

    /// #186, #10: what a reload cannot apply is named, one line per difference; a field the
    /// loops read live gives none, and so does a repository added under a served identity (the
    /// reload serves it); one added under an identity the daemon does not serve waits.
    #[test]
    fn a_reload_names_each_change_that_waits_for_the_next_daemon_start() {
        let dir = scene();
        let d = dir.path();
        let start = parse(&text(d, "'a'"));
        let rig = "[resource.rig]\nkind = 'device'\n";
        let now = parse(&text_of(
            d,
            "moved",
            "other-board.toml",
            "'a'",
            &format!("{}\n{rig}", beta(d)),
        ));
        let lines = restart_only(&start, &now);
        assert_eq!(
            lines,
            [
                "repository demo: its queue changed: takes effect at the next daemon start",
                "repository demo: its path changed: takes effect at the next daemon start",
                "resource rig is added: takes effect at the next daemon start",
            ],
        );
        for line in &lines {
            assert!(
                line.ends_with("takes effect at the next daemon start"),
                "{line}"
            );
        }

        let protected = parse(&text(d, "'a', 'b'"));
        assert_ne!(protected, start);
        assert_eq!(restart_only(&start, &protected), Vec::<String>::new());

        let unserved = parse(&text_of(
            d,
            "repo",
            "board.toml",
            "'a'",
            &format!("{}\n{}", gamma(d), beta_of(d, "beta", "gamma")),
        ));
        assert_eq!(
            restart_only(&start, &unserved),
            [
                "repository beta is added: its identity gamma is not served; its loop takes \
                 effect at the next daemon start",
                "identity gamma is added: its store, ingest and loops take effect at the next \
                 daemon start",
            ],
        );

        let without = parse(&format!(
            "[identity.test]\nclaude_config_dir = '{}'\ndatabase = '{}'\n",
            d.join("claude").display(),
            d.join("db").join("bosun.db").display(),
        ));
        assert_eq!(restart_only(&start, &without), Vec::<String>::new());
    }

    /// #9: the presets are read live, so preset edits give no restart line.
    #[test]
    fn a_preset_change_takes_effect_without_a_restart() {
        let dir = scene();
        let d = dir.path();
        let high = |model: &str| {
            format!("[identity.test.preset.high]\nprovider = 'claude'\nmodel = '{model}'\n")
        };
        let of = |more: &str| parse(&text_of(d, "repo", "board.toml", "'a'", more));
        let start = of(&high("opus"));
        let low = "[identity.test.preset.low]\nprovider = 'claude'\nmodel = 'haiku'\n";
        for after in [
            of(&high("sonnet")),
            of(""),
            of(&format!("{}{low}", high("opus"))),
        ] {
            assert_ne!(
                start.identities["test"].presets,
                after.identities["test"].presets
            );
            assert_eq!(restart_only(&start, &after), Vec::<String>::new());
        }
    }

    /// #10: the loop reads the reserve live, so a change of it waits for nothing.
    #[test]
    fn a_reserve_change_takes_effect_without_a_restart() {
        let dir = scene();
        let d = dir.path();
        let of = |more: &str| parse(&text_of(d, "repo", "board.toml", "'a'", more));
        let without = of("");
        let with = of("[identity.test.budget]\nreserve = '20%'\n");
        assert_eq!(with.identities["test"].reserve_pct, Some(20));
        assert_eq!(restart_only(&without, &with), Vec::<String>::new());
        assert_eq!(restart_only(&with, &without), Vec::<String>::new());
    }

    /// #186: a pending change is logged at the reload that makes it, not at every reload
    /// after; one that went away and comes back is logged again.
    #[tokio::test]
    async fn a_change_that_waits_for_the_next_start_is_logged_once() {
        let line = |s: &str| s.to_owned();
        let (a, b) = (
            line("repository beta is added"),
            line("resource rig is added"),
        );
        let mut pending = Pending::default();
        assert_eq!(
            pending.update(&[a.clone(), b.clone()]),
            [a.clone(), b.clone()]
        );
        assert_eq!(
            pending.update(&[a.clone(), b.clone()]),
            Vec::<String>::new()
        );
        assert_eq!(
            pending.update(std::slice::from_ref(&b)),
            Vec::<String>::new()
        );
        assert_eq!(pending.update(&[a.clone(), b.clone()]), [a]);

        let dir = scene();
        let d = dir.path();
        let path = d.join("config.toml");
        let probe: Arc<dyn DiskProbe + Send + Sync> = Arc::new(bosun_config::SystemProbe::new());
        std::fs::write(&path, text(d, "'a'")).unwrap();
        let first = bosun_config::load(&path, probe.as_ref()).unwrap();
        let (tx, mut rx) = watch::channel(Arc::new(first.clone()));
        let reported = Reported::default();
        let task = spawn(
            path.clone(),
            tx,
            probe,
            Duration::from_millis(20),
            reported.clone(),
            Baseline::new(first),
        );
        let shown = path.display().to_string();
        let rig = "[resource.rig]\nkind = 'device'\n";
        let one = format!(
            "bosund: {shown}: configuration reloaded; 1 change takes effect at the next daemon \
             start"
        );

        std::fs::write(&path, text_of(d, "repo", "board.toml", "'a'", rig)).unwrap();
        tokio::time::timeout(Duration::from_secs(10), rx.changed())
            .await
            .expect("the edit adding rig is published")
            .unwrap();
        assert_eq!(
            reported.logged(),
            [
                one.clone(),
                format!(
                    "bosund: {shown}: resource rig is added: takes effect at the next daemon start"
                ),
            ],
        );

        let with_beta = format!("{rig}\n{}", beta(d));
        std::fs::write(&path, text_of(d, "repo", "board.toml", "'a'", &with_beta)).unwrap();
        tokio::time::timeout(Duration::from_secs(10), rx.changed())
            .await
            .expect("the edit adding beta is published")
            .unwrap();
        assert!(rx.borrow().repos.contains_key("beta"));
        assert_eq!(
            reported.logged(),
            std::slice::from_ref(&one),
            "beta of a served identity is served by the reload, not named",
        );

        std::fs::write(
            &path,
            text_of(d, "repo", "board.toml", "'a', 'b'", &with_beta),
        )
        .unwrap();
        tokio::time::timeout(Duration::from_secs(10), rx.changed())
            .await
            .expect("the policy edit is published")
            .unwrap();
        assert!(rx.borrow().repos["demo"].policy.protects("b"));
        assert_eq!(reported.logged(), [one], "rig's line is not logged again");
        task.abort();
    }

    /// #10: a repository a reload served is compared with what it was served as, so a later
    /// change of its `path` waits for the next start, and no change gives no line.
    #[test]
    fn a_repository_served_by_a_reload_is_compared_with_what_it_was_served_as() {
        let dir = scene();
        let d = dir.path();
        let start = parse(&text(d, "'a'"));
        let added = parse(&text_of(d, "repo", "board.toml", "'a'", &beta(d)));
        let baseline = Baseline::new(start);
        baseline.serve("beta", &added.repos["beta"]);
        let moved = parse(&text_of(
            d,
            "repo",
            "board.toml",
            "'a'",
            &beta_of(d, "moved", "test"),
        ));
        assert_eq!(
            restart_only(&baseline.get(), &moved),
            ["repository beta: its path changed: takes effect at the next daemon start"],
        );
        assert_eq!(restart_only(&baseline.get(), &added), Vec::<String>::new());
    }
}
