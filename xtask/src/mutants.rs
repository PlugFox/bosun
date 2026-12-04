//! The mutant job of #12, with the runner rules of #15.
//!
//! A mutant is a check that must go red when a mechanism is disabled. Each one is a name, whose
//! build-time variable `BOSUN_MUTANT_<name>` switches it on (never a cargo feature; the code
//! tests it with `bosun_mutant::mutant!("mutant_<name>")`, see the crate `bosun-mutant`), the
//! package whose code it changes, and the check that must go red. For each mutant the runner,
//! both without and with the switch:
//!
//! 1. builds the package's tests (`cargo test -p <package> --no-run`), which must succeed: a
//!    mutant that merely breaks the build is not red, it is broken;
//! 2. runs the check, which must pass without the switch and fail with it.
//!
//! Every step removes the `BOSUN_MUTANT_*` variables it inherits, so none reaches the baseline;
//! the mutated steps then set their own (to `1`). Only the crates that switch that mutant read
//! the variable (rustc records the read in their dep-info), so every step shares one target
//! directory, `target/mutants/shared`: the dependencies are built once, and a mutant rebuilds
//! only the crates that switch it and those that depend on them (and the same again for the next
//! baseline). `RUSTFLAGS` from the environment passes through unchanged. Before #298 the switch
//! was a `--cfg` in `RUSTFLAGS`, which rebuilt every dependency for every mutant in a directory
//! of its own.
//!
//! One kind of mutant still needs a cfg: a switch in a manifest (a target-specific dependency,
//! `[target.'cfg(manifest_mutant = "mutant_<name>")'.dependencies]`), which no variable can
//! reach. Its mutated steps add `--cfg manifest_mutant="<name>"` to `RUSTFLAGS` and build in a
//! directory of their own, `target/mutants/<name>`, so the shared one is not rebuilt; once the
//! mutant is judged that directory is deleted (#264), unless `--keep`. A build that failed
//! because the disk is full says so (`no space left on device`) rather than calling the mutant
//! broken.
//!
//! # The registry
//!
//! The mutants are registered in `xtask/mutants/<issue>.toml`, one file per issue (#253): a
//! card registers its mutants by creating the file of its own number, so no two cards write the
//! same file. The file's stem is the `issue` of every entry in it. Each entry is one
//! `[[mutant]]` table:
//!
//! ```toml
//! [[mutant]]
//! name = "mutant_<what is broken>"   # `mutant_` and then a-z, 0-9 and _
//! breaks = "what the cfg breaks"
//! package = "the package whose code the cfg changes"
//! test = "module::tests::the_test_that_goes_red"
//! # instead of `test`, arguments to cargo: cargo = ["xtask", "check-deps"]
//! # optional, only for a check that can go red on one platform alone:
//! # platform = "windows"            # or "macos", "linux"
//! ```
//!
//! [`load`] reads the files in the order of their issue numbers and the entries in file order,
//! so the order, and with it the shards, is stable. It refuses, naming the file and the entry, a
//! stem that is not a number, a key it does not know, a missing key, both or neither of `test`
//! and `cargo`, an unknown `platform`, a malformed `name`, and the same entry (name, package and
//! check) twice; the same name with another package or check is allowed.
//! `cargo xtask mutants --list` prints the registry, one line an entry.
//!
//! The workspace's `unexpected_cfgs` lint declares the manifest key once,
//! `cfg(manifest_mutant, values(any()))`, and is never edited for a mutant. A test asserts that
//! the registry and the names switched in the source are the same set, so a misspelt name fails
//! `cargo test -p xtask`; others refuse a bare `mutant_<name>` cfg and a leftover
//! `cfg!(mutant = "mutant_<name>")`, which would compile with their mutant never switched on.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;

use toml_edit::{Document, Item};

mod warm_cache;

/// The check that must go red under a mutant.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Check {
    /// `cargo test -p <package> -- <test> --exact`: one named test.
    Test(String),
    /// Arguments to `cargo`, for checks that are commands rather than tests.
    Cargo(Vec<String>),
}

impl Check {
    fn describe(&self) -> String {
        match self {
            Self::Test(test) => test.clone(),
            Self::Cargo(args) => format!("cargo {}", args.join(" ")),
        }
    }
}

/// A host platform, for mutants whose check can only fail on one of them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Platform {
    Windows,
    Macos,
    Linux,
}

impl Platform {
    fn host() -> Option<Self> {
        if cfg!(windows) {
            Some(Self::Windows)
        } else if cfg!(target_os = "macos") {
            Some(Self::Macos)
        } else if cfg!(target_os = "linux") {
            Some(Self::Linux)
        } else {
            None
        }
    }

    fn parse(text: &str) -> Option<Self> {
        match text {
            "windows" => Some(Self::Windows),
            "macos" => Some(Self::Macos),
            "linux" => Some(Self::Linux),
            _ => None,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Windows => "windows",
            Self::Macos => "macos",
            Self::Linux => "linux",
        }
    }
}

#[derive(Debug)]
struct Mutant {
    /// The cfg name, `mutant_<what is broken>`.
    name: String,
    /// The issue whose acceptance list names this mutant: the stem of its registry file.
    issue: u32,
    /// What the cfg breaks.
    breaks: String,
    /// The package whose code the cfg changes; its tests are built first.
    package: String,
    /// The check that must go red.
    check: Check,
    /// The only platform where the check can go red; `None` for any.
    platform: Option<Platform>,
}

/// The keys of a `[[mutant]]` entry.
const KEYS: &[&str] = &["name", "breaks", "package", "test", "cargo", "platform"];

/// The registry under `dir`: every `<issue>.toml`, in the order of the issue numbers, and the
/// entries of each in file order.
fn load(dir: &Path) -> Result<Vec<Mutant>, String> {
    let entries =
        std::fs::read_dir(dir).map_err(|e| format!("cannot read {}: {e}", dir.display()))?;
    let mut files = Vec::new();
    for entry in entries {
        let path = entry
            .map_err(|e| format!("cannot read {}: {e}", dir.display()))?
            .path();
        if path.extension().is_none_or(|e| e != "toml") {
            continue;
        }
        let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
        let issue = stem
            .parse::<u32>()
            .ok()
            .filter(|n| n.to_string() == stem)
            .ok_or_else(|| format!("{}: the file's name is not an issue number", path.display()))?;
        files.push((issue, path));
    }
    files.sort();

    let mut all = Vec::new();
    let mut seen = BTreeSet::new();
    for (issue, path) in files {
        let text = std::fs::read_to_string(&path)
            .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        for mutant in read_file(issue, &text).map_err(|e| format!("{}: {e}", path.display()))? {
            let key = (
                mutant.name.clone(),
                mutant.package.clone(),
                mutant.check.clone(),
            );
            // Mutant (`mutant_xtask_registry_duplicate_allowed`): the same entry twice passes.
            if !seen.insert(key)
                && !bosun_mutant::mutant!("mutant_xtask_registry_duplicate_allowed")
            {
                return Err(format!(
                    "{}: {}: the same entry (name, package and check) is registered twice",
                    path.display(),
                    mutant.name
                ));
            }
            all.push(mutant);
        }
    }
    Ok(all)
}

/// The entries of one registry file, whose stem is `issue`.
fn read_file(issue: u32, text: &str) -> Result<Vec<Mutant>, String> {
    let document = Document::parse(text).map_err(|e| e.message().trim().to_owned())?;
    let mut mutants = Vec::new();
    for (key, item) in document.as_table() {
        if key != "mutant" {
            return Err(format!("unknown key {key:?}, expected [[mutant]] entries"));
        }
        let tables = item
            .as_array_of_tables()
            .ok_or("`mutant` must be [[mutant]] tables")?;
        for (index, table) in tables.iter().enumerate() {
            let label = table
                .get("name")
                .and_then(Item::as_str)
                .map_or_else(|| format!("entry {}", index + 1), str::to_owned);
            let entry = |key: &str| -> Result<Option<String>, String> {
                table
                    .get(key)
                    .map(|item| {
                        item.as_str()
                            .map(str::to_owned)
                            .ok_or_else(|| format!("{label}: `{key}` must be a string"))
                    })
                    .transpose()
            };
            let required = |key: &str| -> Result<String, String> {
                entry(key)?.ok_or_else(|| format!("{label}: `{key}` is missing"))
            };
            for (key, _) in table {
                // Mutant (`mutant_xtask_registry_unknown_key_allowed`): an unknown key is ignored.
                if !KEYS.contains(&key)
                    && !bosun_mutant::mutant!("mutant_xtask_registry_unknown_key_allowed")
                {
                    return Err(format!("{label}: unknown key {key:?}"));
                }
            }
            let name = required("name")?;
            let well_formed = name.strip_prefix("mutant_").is_some_and(|rest| {
                !rest.is_empty()
                    && rest
                        .chars()
                        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
            });
            if !well_formed {
                return Err(format!(
                    "{label}: the name is not `mutant_` followed by a-z, 0-9 and _"
                ));
            }
            let cargo = table
                .get("cargo")
                .map(|item| {
                    item.as_array()
                        .and_then(|array| {
                            array
                                .iter()
                                .map(|v| v.as_str().map(str::to_owned))
                                .collect::<Option<Vec<_>>>()
                        })
                        .filter(|args| !args.is_empty())
                        .ok_or_else(|| format!("{label}: `cargo` must be an array of strings"))
                })
                .transpose()?;
            let check = match (entry("test")?, cargo) {
                (Some(exact), None) => Check::Test(exact),
                (None, Some(args)) => Check::Cargo(args),
                (Some(_), Some(_)) => {
                    return Err(format!("{label}: both `test` and `cargo`, expected one"));
                }
                (None, None) => {
                    return Err(format!("{label}: neither `test` nor `cargo`, expected one"));
                }
            };
            let platform = entry("platform")?
                .map(|p| {
                    Platform::parse(&p).ok_or_else(|| {
                        format!("{label}: unknown platform {p:?}, expected windows, macos or linux")
                    })
                })
                .transpose()?;
            mutants.push(Mutant {
                breaks: required("breaks")?,
                package: required("package")?,
                name,
                issue,
                check,
                platform,
            });
        }
    }
    Ok(mutants)
}

/// The registry's directory in this workspace.
fn registry_dir() -> PathBuf {
    workspace_root().join("xtask").join("mutants")
}

/// One line an entry, tab-separated: name, issue, package, platform or `-`, the check.
fn list<'a>(mutants: impl IntoIterator<Item = &'a Mutant>) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    for m in mutants {
        let _ = writeln!(
            out,
            "{}\t{}\t{}\t{}\t{}",
            m.name,
            m.issue,
            m.package,
            m.platform.map_or("-", Platform::name),
            m.check.describe()
        );
    }
    out
}

/// What one side (without or with the cfg) of a mutant run produced.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    /// The package's tests did not build; the check never ran. `disk_full` when cargo's output
    /// says the disk is full.
    Unbuilt { disk_full: bool },
    /// Built, and the check failed.
    Red,
    /// Built, and the check passed.
    Green,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outcome {
    /// The baseline build failed; `disk_full` when the disk was full rather than the tree broken.
    BaselineBuildFailed {
        disk_full: bool,
    },
    BaselineRed,
    /// The mutated build failed; `disk_full` when the disk was full rather than the mutant broken.
    BuildFailed {
        disk_full: bool,
    },
    StaysGreen,
    RedAsExpected,
}

impl Outcome {
    fn describe(self) -> &'static str {
        match self {
            Self::BaselineBuildFailed { disk_full: true } => {
                "the tests do not build without the mutant: no space left on device"
            }
            Self::BaselineBuildFailed { disk_full: false } => {
                "the tests do not build without the mutant"
            }
            Self::BaselineRed => "the check is red without the mutant",
            Self::BuildFailed { disk_full: true } => {
                "build failed with the mutant: no space left on device"
            }
            Self::BuildFailed { disk_full: false } => {
                "build failed with the mutant (a broken build is not red)"
            }
            Self::StaysGreen => "the check stays green with the mutant",
            Self::RedAsExpected => "red as expected",
        }
    }
}

fn judge(baseline: Step, mutated: Step) -> Outcome {
    match (baseline, mutated) {
        (Step::Unbuilt { .. }, _)
            if bosun_mutant::mutant!("mutant_xtask_baseline_disk_full_unnamed") =>
        {
            // Mutant (`mutant_xtask_baseline_disk_full_unnamed`): an unbuilt baseline never
            // names a full disk.
            Outcome::BaselineBuildFailed { disk_full: false }
        }
        (Step::Unbuilt { disk_full }, _) => Outcome::BaselineBuildFailed { disk_full },
        (Step::Red, _) => Outcome::BaselineRed,
        (Step::Green, Step::Green) => Outcome::StaysGreen,
        (Step::Green, Step::Unbuilt { disk_full })
            if !bosun_mutant::mutant!("mutant_xtask_no_build_step") =>
        {
            Outcome::BuildFailed { disk_full }
        }
        (Step::Green, Step::Unbuilt { .. } | Step::Red) => Outcome::RedAsExpected,
    }
}

/// The words of a full disk in cargo's and rustc's output.
const DISK_FULL: &str = "No space left on device";

/// The last line of `output` that says the disk is full, if any.
fn disk_full_line(output: &str) -> Option<&str> {
    if bosun_mutant::mutant!("mutant_xtask_disk_full_unnamed") {
        // Mutant (`mutant_xtask_disk_full_unnamed`): the reason is never found.
        return None;
    }
    output.lines().rev().find(|line| line.contains(DISK_FULL))
}

/// How much of a child's stderr [`tee`] keeps: the end, where a build's error is.
const STDERR_TAIL: usize = 64 * 1024;

/// What one `cargo` run gave: whether it succeeded, and the last [`STDERR_TAIL`] bytes of its
/// stderr.
struct Ran {
    success: bool,
    stderr: String,
}

/// How long [`tee`] waits for the rest of the child's stderr once the child has exited: long
/// enough for what it wrote before it exited, which is already in the pipe.
const STDERR_GRACE: std::time::Duration = std::time::Duration::from_secs(2);

/// Runs `cargo` with the mutant's cfg when `mutated`, through [`tee`].
fn cargo(mutant: &Mutant, mutated: bool, args: &[&str]) -> Result<Ran, String> {
    tee(command(mutant, mutated, args)?)
}

/// Runs `command` with its stderr piped: the stderr still reaches the terminal as it comes, and
/// the last [`STDERR_TAIL`] bytes are kept for [`disk_full_line`].
///
/// The child's exit ends the run; the pipe does not. Every process the child starts inherits
/// the pipe's write end (each test binary of `cargo test`, and each helper a test starts), and
/// some tests leave a helper running on purpose, which may outlive cargo. So a thread reads the
/// pipe while this one waits on the child; after the exit it waits for the reader at most
/// [`STDERR_GRACE`] and takes what was read. A reader still blocked on a pipe that a grandchild
/// holds open is left behind: it ends when the pipe closes, or when xtask exits.
fn tee(mut command: Command) -> Result<Ran, String> {
    use std::io::{Read as _, Write as _};
    use std::sync::{Arc, Mutex};
    let mut child = command
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot run {}: {e}", command.get_program().display()))?;
    let mut pipe = child.stderr.take().ok_or("the child has no stderr")?;
    let tail = Arc::new(Mutex::new(Vec::new()));
    let (done, finished) = std::sync::mpsc::channel::<()>();
    let reader = {
        let tail = Arc::clone(&tail);
        std::thread::spawn(move || {
            let mut buffer = [0u8; 8192];
            loop {
                match pipe.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(n) => {
                        let chunk = &buffer[..n];
                        let mut terminal = std::io::stderr().lock();
                        let _ = terminal.write_all(chunk);
                        let _ = terminal.flush();
                        let mut tail = tail
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        tail.extend_from_slice(chunk);
                        if tail.len() > STDERR_TAIL {
                            let excess = tail.len() - STDERR_TAIL;
                            tail.drain(..excess);
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(_) => break,
                }
            }
            let _ = done.send(());
        })
    };
    let status = child
        .wait()
        .map_err(|e| format!("cannot run {}: {e}", command.get_program().display()))?;
    if bosun_mutant::mutant!("mutant_xtask_stderr_awaited") {
        // Mutant (`mutant_xtask_stderr_awaited`): the runner waits for the pipe to close, which
        // a helper the child left running holds open.
        let _ = reader.join();
    } else {
        let _ = finished.recv_timeout(STDERR_GRACE);
        drop(reader);
    }
    let stderr = String::from_utf8_lossy(
        &tail
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
    )
    .into_owned();
    Ok(Ran {
        success: status.success(),
        stderr,
    })
}

/// Deletes the target directory of the judged mutant `name` under the workspace `root`, unless
/// `keep`: only a manifest mutant has one. The shared directory and the empty git config stay.
/// Returns the warning of a failed delete.
fn cleanup(root: &Path, name: &str, keep: bool) -> Option<String> {
    if keep || name == SHARED || bosun_mutant::mutant!("mutant_xtask_mutant_dir_kept") {
        // Mutant (`mutant_xtask_mutant_dir_kept`): the cleanup deletes nothing.
        return None;
    }
    let dir = root.join("target").join("mutants").join(name);
    match std::fs::remove_dir_all(&dir) {
        Ok(()) => None,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => Some(format!("warning: cannot delete {}: {e}", dir.display())),
    }
}

/// The `cargo` command of [`cargo`], in the verdict's git environment (E26): an empty global
/// git configuration and no system one, so that a developer's `filter.lfs.process` or colour
/// cannot do the work a mutated line no longer does and keep its check green.
fn command(mutant: &Mutant, mutated: bool, args: &[&str]) -> Result<Command, String> {
    let root = workspace_root();
    let mutants = root.join("target").join("mutants");
    command_in(&root, &mutants, &mutant.name, mutated, args)
}

fn command_in(
    root: &Path,
    targets: &Path,
    name: &str,
    mutated: bool,
    args: &[&str],
) -> Result<Command, String> {
    let git_config = empty_git_config(targets)?;
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
    let mut command = Command::new(cargo);
    command
        .args(args)
        .current_dir(root)
        .env("GIT_CONFIG_GLOBAL", git_config)
        .env("GIT_CONFIG_NOSYSTEM", "1");
    let own = switch(name);
    if !bosun_mutant::mutant!("mutant_xtask_baseline_inherits_mutant") {
        // Mutant (`mutant_xtask_baseline_inherits_mutant`): the steps keep every mutant's
        // variable inherited from the runner's environment, so the baseline builds with that
        // mutant switched on.
        command.env_remove(&own);
        for (key, _) in std::env::vars_os() {
            if key.to_string_lossy().starts_with(bosun_mutant::PREFIX) {
                command.env_remove(key);
            }
        }
    }
    let mut target_dir = targets.join(SHARED);
    if mutated {
        if bosun_mutant::mutant!("mutant_xtask_runner_bare_cfg") {
            // Mutant (`mutant_xtask_runner_bare_cfg`): the runner sets the variable of the name
            // without its `mutant_` prefix, which no switch reads.
            command.env(switch(name.trim_start_matches("mutant_")), "1");
        } else {
            command.env(&own, "1");
        }
        if in_manifest(root, name) {
            // `RUSTFLAGS` is split on spaces and never passes through a shell: the quotes are
            // part of the argument rustc reads. A changed `RUSTFLAGS` rebuilds every crate, so
            // these steps build in a directory of their own and leave the shared one as it is.
            let mut flags = std::env::var("RUSTFLAGS").unwrap_or_default();
            flags.push_str(" --cfg manifest_mutant=\"");
            flags.push_str(name);
            flags.push('"');
            command.env("RUSTFLAGS", flags.trim());
            target_dir = targets.join(name);
        }
    }
    command.env("CARGO_TARGET_DIR", target_dir);
    Ok(command)
}

/// The build-time variable that switches the mutant `name` on, `BOSUN_MUTANT_<name>` (the
/// crate `bosun-mutant`).
fn switch(name: &str) -> String {
    format!("{}{name}", bosun_mutant::PREFIX)
}

/// The target directory under `target/mutants` that every step shares, but a manifest mutant's.
const SHARED: &str = "shared";

/// The workspace's manifests: the root's, `xtask`'s and every crate's under `crates/`.
fn manifests(root: &Path) -> Vec<PathBuf> {
    let mut found = vec![
        root.join("Cargo.toml"),
        root.join("xtask").join("Cargo.toml"),
    ];
    if let Ok(entries) = std::fs::read_dir(root.join("crates")) {
        found.extend(entries.flatten().map(|e| e.path().join("Cargo.toml")));
    }
    found
}

/// The key of a manifest mutant's cfg, `cfg(manifest_mutant = "mutant_<name>")`.
const MANIFEST_KEY: &str = concat!("manifest_", "mutant = \"");

/// The names switched in `text` as manifest mutants: `manifest_mutant = "<name>"`.
fn manifest_names(text: &str) -> BTreeSet<String> {
    text.match_indices(MANIFEST_KEY)
        .filter_map(|(at, _)| {
            let rest = &text[at + MANIFEST_KEY.len()..];
            let name = &rest[..rest.find('"')?];
            is_name(name).then(|| name.to_owned())
        })
        .collect()
}

/// Whether the mutant `name` is switched in one of the workspace's manifests under `root`.
fn in_manifest(root: &Path, name: &str) -> bool {
    manifests(root).iter().any(|path| {
        std::fs::read_to_string(path).is_ok_and(|text| manifest_names(&text).contains(name))
    })
}

/// Whether `name` is `mutant_` and then at least one of a-z, 0-9 and _.
fn is_name(name: &str) -> bool {
    name.strip_prefix("mutant_").is_some_and(|rest| {
        !rest.is_empty()
            && rest
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
    })
}

/// An empty file under `dir` to stand for the global git configuration, emptied again if
/// something wrote to it.
fn empty_git_config(dir: &Path) -> Result<PathBuf, String> {
    let path = dir.join("empty.gitconfig");
    std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    if std::fs::metadata(&path).map_or(true, |m| m.len() != 0) {
        std::fs::write(&path, "").map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    }
    Ok(path)
}

/// Builds the package's tests: `Ok(None)` when they built, else whether the disk was full.
fn builds(mutant: &Mutant, mutated: bool) -> Result<Option<bool>, String> {
    let ran = cargo(
        mutant,
        mutated,
        &["test", "--package", &mutant.package, "--no-run", "--locked"],
    )?;
    Ok((!ran.success).then(|| disk_full_line(&ran.stderr).is_some()))
}

fn check_passes(mutant: &Mutant, mutated: bool) -> Result<bool, String> {
    let ran = match &mutant.check {
        Check::Test(test) => cargo(
            mutant,
            mutated,
            &[
                "test",
                "--package",
                &mutant.package,
                "--locked",
                "--",
                test,
                "--exact",
            ],
        ),
        Check::Cargo(args) => {
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            cargo(mutant, mutated, &args)
        }
    }?;
    Ok(ran.success)
}

/// Builds and checks one side of a mutant, and prints how long each part took.
fn step(mutant: &Mutant, mutated: bool) -> Result<Step, String> {
    let label = if mutated { "mutant" } else { "baseline" };
    let started = std::time::Instant::now();
    let unbuilt = builds(mutant, mutated)?;
    let built = started.elapsed();
    if let Some(disk_full) = unbuilt {
        println!("== {label}: build {:.0} s (failed)", built.as_secs_f64());
        return Ok(Step::Unbuilt { disk_full });
    }
    let started = std::time::Instant::now();
    let passes = check_passes(mutant, mutated)?;
    println!(
        "== {label}: build {:.0} s, check {:.0} s",
        built.as_secs_f64(),
        started.elapsed().as_secs_f64()
    );
    Ok(if passes { Step::Green } else { Step::Red })
}

pub(crate) fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf)
}

/// Command-line selection: `[--list] [--shard K/N] [--platform-only] [--keep] [NAME...]`.
#[derive(Debug, Default, PartialEq, Eq)]
struct Selection {
    /// Keep a manifest mutant's target directory `target/mutants/<name>` after it is judged,
    /// for a session that reruns it while it fixes its check; without it the directory is
    /// deleted. Every other mutant builds in the shared directory, which always stays.
    keep: bool,
    /// One-based shard index and shard count.
    shard: Option<(usize, usize)>,
    /// Run only the mutants bound to the host platform.
    platform_only: bool,
    /// Print the registry instead of running it; builds and runs nothing.
    list: bool,
    names: Vec<String>,
}

fn parse(args: &[String]) -> Result<Selection, String> {
    let mut selection = Selection::default();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--shard" => {
                let value = args.next().ok_or("--shard needs K/N")?;
                let (k, n) = value
                    .split_once('/')
                    .and_then(|(k, n)| Some((k.parse().ok()?, n.parse().ok()?)))
                    .filter(|&(k, n)| n > 0 && (1..=n).contains(&k))
                    .ok_or_else(|| format!("bad shard {value:?}, expected K/N with 1 <= K <= N"))?;
                selection.shard = Some((k, n));
            }
            "--platform-only" => selection.platform_only = true,
            "--list" => selection.list = true,
            "--keep" => selection.keep = true,
            flag if flag.starts_with("--") => return Err(format!("unknown flag {flag}")),
            name => selection.names.push(name.to_owned()),
        }
    }
    Ok(selection)
}

/// The mutants this host runs. Platform-bound mutants run only on their platform; with
/// `--platform-only`, nothing else runs. Shards split the selection round-robin.
fn select<'a>(all: &'a [Mutant], selection: &Selection, host: Option<Platform>) -> Vec<&'a Mutant> {
    all.iter()
        .filter(|m| selection.names.is_empty() || selection.names.contains(&m.name))
        .filter(|m| match m.platform {
            Some(platform) => Some(platform) == host,
            None => !selection.platform_only,
        })
        .enumerate()
        .filter(|(i, _)| selection.shard.is_none_or(|(k, n)| i % n == k - 1))
        .map(|(_, m)| m)
        .collect()
}

pub(crate) fn run(args: &[String]) -> Result<(), String> {
    if args == ["--warm-cache"] {
        return warm_cache::run();
    }
    let selection = parse(args)?;
    let all = load(&registry_dir())?;
    if let Some(unknown) = selection
        .names
        .iter()
        .find(|n| !all.iter().any(|m| m.name == **n))
    {
        return Err(format!("no mutant named {unknown}"));
    }
    if selection.list {
        // The named entries (every platform's), or all of them.
        let named = all
            .iter()
            .filter(|m| selection.names.is_empty() || selection.names.contains(&m.name));
        print!("{}", list(named));
        return Ok(());
    }
    let selected = select(&all, &selection, Platform::host());
    if selected.is_empty() {
        println!("no mutant selected for this host and shard");
        return Ok(());
    }

    let mut failures = Vec::new();
    for mutant in selected {
        println!("== {} (#{}): {}", mutant.name, mutant.issue, mutant.breaks);
        let judged =
            step(mutant, false).and_then(|baseline| Ok(judge(baseline, step(mutant, true)?)));
        if let Some(warning) = cleanup(&workspace_root(), &mutant.name, selection.keep) {
            eprintln!("{warning}");
        }
        let outcome = judged?;
        if outcome == Outcome::RedAsExpected {
            println!("== {}: {}", mutant.name, outcome.describe());
        } else {
            failures.push(format!("{}: {}", mutant.name, outcome.describe()));
        }
    }

    if failures.is_empty() {
        return Ok(());
    }
    for line in &failures {
        eprintln!("  {line}");
    }
    Err(format!("{} mutant(s) failed", failures.len()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{BTreeMap, BTreeSet};

    #[test]
    fn a_build_failure_is_not_red() {
        assert_eq!(
            judge(Step::Green, Step::Unbuilt { disk_full: false }),
            Outcome::BuildFailed { disk_full: false }
        );
    }

    #[test]
    fn a_full_disk_is_named_in_the_outcome() {
        let full = "   Compiling bosund v0.1.0\n\
                    rustc-LLVM ERROR: IO failure on output stream: No space left on device\n\
                    error: could not compile `bosund` (lib test)\n";
        assert_eq!(
            disk_full_line(full),
            Some("rustc-LLVM ERROR: IO failure on output stream: No space left on device")
        );
        let broken = "   Compiling bosund v0.1.0\n\
                      error[E0425]: cannot find value `x` in this scope\n\
                      error: could not compile `bosund` (lib test)\n";
        assert_eq!(disk_full_line(broken), None);

        let outcome = judge(Step::Green, Step::Unbuilt { disk_full: true });
        assert_eq!(outcome, Outcome::BuildFailed { disk_full: true });
        assert!(
            outcome.describe().contains("no space left on device"),
            "{}",
            outcome.describe()
        );
        let broken = Outcome::BuildFailed { disk_full: false }.describe();
        assert!(!broken.contains("no space left on device"), "{broken}");
    }

    #[test]
    fn a_judged_mutant_leaves_no_target_directory() {
        let root = tempfile::tempdir().unwrap();
        let mutants = root.path().join("target").join("mutants");
        let make = || {
            for (dir, file) in [("mutant_a", "x"), (SHARED, "y")] {
                std::fs::create_dir_all(mutants.join(dir)).unwrap();
                std::fs::write(mutants.join(dir).join(file), "built").unwrap();
            }
        };
        make();
        assert_eq!(cleanup(root.path(), "mutant_a", false), None);
        assert!(!mutants.join("mutant_a").exists());
        assert!(mutants.join(SHARED).join("y").exists());
        // A mutant whose directory is already gone (every mutant but a manifest one) is not
        // a warning.
        assert_eq!(cleanup(root.path(), "mutant_a", false), None);

        make();
        assert_eq!(cleanup(root.path(), "mutant_a", true), None);
        assert!(mutants.join("mutant_a").join("x").exists());
        assert!(mutants.join(SHARED).join("y").exists());
    }

    #[test]
    fn the_flags_are_parsed() {
        let args =
            |list: &[&str]| -> Vec<String> { list.iter().map(|s| (*s).to_owned()).collect() };
        let selection = parse(&args(&[
            "--keep",
            "--platform-only",
            "--shard",
            "2/3",
            "mutant_a",
        ]))
        .unwrap();
        assert_eq!(
            selection,
            Selection {
                keep: true,
                shard: Some((2, 3)),
                platform_only: true,
                list: false,
                names: vec!["mutant_a".to_owned()],
            }
        );
        assert!(!parse(&[]).unwrap().keep);
    }

    #[test]
    fn judge_covers_every_outcome() {
        assert_eq!(judge(Step::Green, Step::Red), Outcome::RedAsExpected);
        assert_eq!(judge(Step::Green, Step::Green), Outcome::StaysGreen);
        assert_eq!(judge(Step::Red, Step::Red), Outcome::BaselineRed);
        assert_eq!(
            judge(Step::Unbuilt { disk_full: false }, Step::Red),
            Outcome::BaselineBuildFailed { disk_full: false }
        );
        assert_eq!(
            judge(Step::Unbuilt { disk_full: true }, Step::Red),
            Outcome::BaselineBuildFailed { disk_full: true }
        );
    }

    #[test]
    fn a_full_disk_is_named_when_the_baseline_does_not_build() {
        let full = judge(Step::Unbuilt { disk_full: true }, Step::Green);
        assert_eq!(full, Outcome::BaselineBuildFailed { disk_full: true });
        assert!(
            full.describe().contains("no space left on device"),
            "{}",
            full.describe()
        );
        let broken = judge(Step::Unbuilt { disk_full: false }, Step::Green);
        assert_eq!(broken, Outcome::BaselineBuildFailed { disk_full: false });
        assert!(
            !broken.describe().contains("no space left on device"),
            "{}",
            broken.describe()
        );
    }

    #[test]
    fn a_helper_left_running_does_not_hold_the_runner() {
        // A child that writes to stderr, leaves a grandchild holding the pipe for 30 s, and
        // exits 0. The grandchild is not killed: its pid is not known to the test (the shell
        // starts it), so it ends by itself after 30 s.
        let mut child = if cfg!(windows) {
            let mut command = Command::new("cmd");
            command.args(["/c", "echo early 1>&2 & start /b ping -n 31 127.0.0.1 >nul"]);
            command
        } else {
            let mut command = Command::new("sh");
            command.args(["-c", "echo early >&2; sleep 30 & exit 0"]);
            command
        };
        child.stdout(std::process::Stdio::null());
        let started = std::time::Instant::now();
        let ran = tee(child).unwrap();
        let took = started.elapsed();
        assert!(
            took < std::time::Duration::from_secs(10),
            "tee took {took:?}"
        );
        assert!(ran.success);
        assert!(ran.stderr.contains("early"), "{:?}", ran.stderr);
    }

    fn mutant(name: &str, platform: Option<Platform>) -> Mutant {
        Mutant {
            name: name.to_owned(),
            issue: 0,
            breaks: String::new(),
            package: "p".to_owned(),
            check: Check::Cargo(Vec::new()),
            platform,
        }
    }

    #[test]
    fn mutant_children_run_without_the_developers_git_config() {
        let m = mutant("mutant_a", None);
        for mutated in [false, true] {
            let command = command(&m, mutated, &["test"]).unwrap();
            let env: BTreeMap<_, _> = command
                .get_envs()
                .map(|(k, v)| (k.to_os_string(), v.map(std::ffi::OsStr::to_os_string)))
                .collect();
            let global = env
                .get(std::ffi::OsStr::new("GIT_CONFIG_GLOBAL"))
                .cloned()
                .flatten()
                .expect("GIT_CONFIG_GLOBAL is set");
            let global = PathBuf::from(global);
            assert!(
                global.starts_with(workspace_root().join("target").join("mutants")),
                "{}",
                global.display()
            );
            assert_eq!(std::fs::read(&global).unwrap(), b"", "{}", global.display());
            assert_eq!(
                env.get(std::ffi::OsStr::new("GIT_CONFIG_NOSYSTEM")),
                Some(&Some("1".into()))
            );
        }
    }

    fn names<'a>(selected: &[&'a Mutant]) -> Vec<&'a str> {
        selected.iter().map(|m| m.name.as_str()).collect()
    }

    #[test]
    fn selection_by_platform_and_shard() {
        let all = [
            mutant("mutant_a", None),
            mutant("mutant_b", Some(Platform::Windows)),
            mutant("mutant_c", None),
            mutant("mutant_d", None),
        ];
        let linux = Some(Platform::Linux);
        let windows = Some(Platform::Windows);
        let all_on = |s: &Selection, host| names(&select(&all, s, host));

        let any = Selection::default();
        assert_eq!(all_on(&any, linux), ["mutant_a", "mutant_c", "mutant_d"]);
        assert_eq!(
            all_on(&any, windows),
            ["mutant_a", "mutant_b", "mutant_c", "mutant_d"]
        );

        let platform_only = parse(&["--platform-only".to_owned()]).unwrap();
        assert_eq!(all_on(&platform_only, linux), Vec::<&str>::new());
        assert_eq!(all_on(&platform_only, windows), ["mutant_b"]);

        let first = parse(&["--shard".to_owned(), "1/2".to_owned()]).unwrap();
        let second = parse(&["--shard".to_owned(), "2/2".to_owned()]).unwrap();
        assert_eq!(all_on(&first, linux), ["mutant_a", "mutant_d"]);
        assert_eq!(all_on(&second, linux), ["mutant_c"]);
    }

    #[test]
    fn bad_arguments_are_refused() {
        for bad in [
            &["--shard", "0/2"][..],
            &["--shard", "3/2"],
            &["--shard"],
            &["--x"],
        ] {
            let args: Vec<String> = bad.iter().map(|s| (*s).to_owned()).collect();
            assert!(parse(&args).is_err(), "{bad:?}");
        }
    }

    /// The names of the form `mutant_<a-z0-9_>` that follow `prefix` in `text`, up to a `"`.
    fn names_after(text: &str, prefix: &str) -> BTreeSet<String> {
        let mut found = BTreeSet::new();
        for (at, _) in text.match_indices(prefix) {
            let rest = &text[at + prefix.len()..];
            let Some(len) = rest.find('"') else {
                continue;
            };
            let name = &rest[..len];
            if is_name(name) {
                found.insert(name.to_owned());
            }
        }
        found
    }

    /// The names switched in `text`: `mutant!("<name>")` in code, `manifest_mutant = "<name>"`
    /// in a manifest.
    fn switch_names(text: &str) -> BTreeSet<String> {
        let mut found = names_after(text, concat!("mutant", "!(\""));
        found.extend(manifest_names(text));
        found
    }

    /// The names of the form `mutant_<a-z0-9_>` that `text` tests as a value of the cfg key
    /// `mutant`, `mutant = "<name>"`, right after `cfg(`, `cfg!(` or `not(`: the switch before
    /// #298, which compiles but is never on, since the runner sets no such cfg.
    fn leftover_cfg_names(text: &str) -> BTreeSet<String> {
        let mut found = BTreeSet::new();
        if bosun_mutant::mutant!("mutant_xtask_leftover_cfg_allowed") {
            // Mutant (`mutant_xtask_leftover_cfg_allowed`): the scan finds nothing.
            return found;
        }
        let key = concat!("mutant", " = \"");
        for prefix in ["cfg(", "cfg!(", "not("] {
            found.extend(names_after(text, &format!("{prefix}{key}")));
        }
        found
    }

    /// Names of the form `mutant_<a-z0-9_>` used as a bare cfg in `text`: right after `cfg(`,
    /// `cfg!(`, `not(`, `any(`, `all(` or `,` and followed by `)` or `,`, the form that
    /// compiles but is never switched on.
    fn bare_cfg_names(text: &str) -> BTreeSet<String> {
        let mut found = BTreeSet::new();
        if bosun_mutant::mutant!("mutant_xtask_bare_cfg_allowed") {
            // Mutant (`mutant_xtask_bare_cfg_allowed`): the scan finds nothing.
            return found;
        }
        for prefix in ["cfg(", "cfg!(", "not(", "any(", "all(", ","] {
            for (at, _) in text.match_indices(prefix) {
                let rest = text[at + prefix.len()..].trim_start();
                let len = rest
                    .find(|c: char| !(c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_'))
                    .unwrap_or(rest.len());
                let name = &rest[..len];
                let after = rest[len..].trim_start();
                if is_name(name) && (after.starts_with(')') || after.starts_with(',')) {
                    found.insert(name.to_owned());
                }
            }
        }
        found
    }

    /// The `.rs` and `.toml` files under `crates/` and `xtask/`.
    fn workspace_sources() -> Vec<PathBuf> {
        let root = workspace_root();
        let mut files = Vec::new();
        sources(&root.join("crates"), &mut files);
        sources(&root.join("xtask"), &mut files);
        files
    }

    fn sources(dir: &Path, out: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                if path.file_name().is_some_and(|n| n == "target") {
                    continue;
                }
                sources(&path, out);
            } else if path.extension().is_some_and(|e| e == "rs" || e == "toml") {
                out.push(path);
            }
        }
    }

    #[test]
    fn registry_lint_list_and_source_agree() {
        let root = workspace_root();
        let registered: BTreeSet<String> = load(&registry_dir())
            .unwrap()
            .into_iter()
            .map(|m| m.name)
            .collect();

        let manifest = std::fs::read_to_string(root.join("Cargo.toml")).unwrap();
        assert!(
            manifest.contains("'cfg(manifest_mutant, values(any()))'"),
            "the root manifest declares the key `manifest_mutant` with any value"
        );
        assert!(
            !manifest.contains("'cfg(mutant,"),
            "the root manifest declares no cfg `mutant`: no switch tests it"
        );
        assert!(
            !manifest.contains(concat!("cfg(", "mutant_")),
            "the root manifest declares no mutant by name"
        );

        let mut used = BTreeSet::new();
        for file in workspace_sources() {
            used.extend(switch_names(&std::fs::read_to_string(file).unwrap()));
        }
        let unused: Vec<_> = registered.difference(&used).collect();
        let unregistered: Vec<_> = used.difference(&registered).collect();
        assert!(
            unused.is_empty() && unregistered.is_empty(),
            "registered but switched nowhere: {unused:?}; switched but not registered: \
             {unregistered:?}"
        );
    }

    #[test]
    fn a_leftover_mutant_cfg_is_refused() {
        // The scan itself, on text built at run time (see `switch_names_ignore_placeholders`).
        let (c, m) = ("cfg", "mutant");
        let sample = format!(
            "{c}!({m} = \"{m}_a\") #[{c}(not({m} = \"{m}_b\"))] #[{c}({m} = \"{m}_c\")] \
             #[{c}_attr(not({m} = \"{m}_d\"), allow(x))] {m}!(\"{m}_e\") {c}!({m} = \"{m}_<name>\")"
        );
        let expected: BTreeSet<String> = ["mutant_a", "mutant_b", "mutant_c", "mutant_d"]
            .map(str::to_owned)
            .into();
        assert_eq!(leftover_cfg_names(&sample), expected);

        let mut leftover = BTreeMap::new();
        for file in workspace_sources() {
            let names = leftover_cfg_names(&std::fs::read_to_string(&file).unwrap());
            if !names.is_empty() {
                leftover.insert(file, names);
            }
        }
        assert!(
            leftover.is_empty(),
            "a mutant is switched by `bosun_mutant::mutant!(\"<name>\")`; a cfg of the key \
             `mutant` is never on: {leftover:?}"
        );
    }

    #[test]
    fn a_bare_mutant_cfg_is_refused() {
        // The scan itself, on text built at run time (see `cfg_names_ignores_placeholders`).
        let (c, m) = ("cfg", "mutant");
        let sample = format!(
            "#[{c}({m}_a)] {c}!({m}_b) #[{c}(not({m}_c))] #[{c}(any(windows, {m}_d))] \
             #[{c}_attr(not({m}_e), allow(x))] {c}!({m} = \"{m}_f\") {m}_<name> ({m}_g is)"
        );
        let expected: BTreeSet<String> =
            ["mutant_a", "mutant_b", "mutant_c", "mutant_d", "mutant_e"]
                .map(str::to_owned)
                .into();
        assert_eq!(bare_cfg_names(&sample), expected);

        let mut bare = BTreeMap::new();
        for file in workspace_sources() {
            let names = bare_cfg_names(&std::fs::read_to_string(&file).unwrap());
            if !names.is_empty() {
                bare.insert(file, names);
            }
        }
        assert!(
            bare.is_empty(),
            "a mutant is `mutant = \"<name>\"`, never a bare cfg: {bare:?}"
        );
    }

    /// A registry directory holding `files`, each a file name and its text.
    fn registry(files: &[(&str, &str)]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for (name, text) in files {
            std::fs::write(dir.path().join(name), text).unwrap();
        }
        dir
    }

    fn entry(name: &str, package: &str, check: &str) -> String {
        format!("[[mutant]]\nname = \"{name}\"\nbreaks = \"b\"\npackage = \"{package}\"\n{check}\n")
    }

    #[test]
    fn a_registry_file_gives_its_entries_the_issue_of_its_name() {
        let twelve = format!(
            "{}\n{}platform = \"windows\"\n",
            entry("mutant_b", "p", "test = \"t::b\""),
            entry("mutant_a", "q", "cargo = [\"xtask\", \"check-deps\"]"),
        );
        let dir = registry(&[
            ("100.toml", &entry("mutant_c", "p", "test = \"t::c\"")),
            ("12.toml", &twelve),
            ("README.md", "not an entry"),
        ]);
        let all = load(dir.path()).unwrap();
        let got: Vec<(&str, u32)> = all.iter().map(|m| (m.name.as_str(), m.issue)).collect();
        // Issue order (12 before 100), then file order.
        assert_eq!(got, [("mutant_b", 12), ("mutant_a", 12), ("mutant_c", 100)]);
        assert_eq!(all[0].check, Check::Test("t::b".to_owned()));
        assert_eq!(all[0].platform, None);
        assert_eq!(
            all[1].check,
            Check::Cargo(vec!["xtask".to_owned(), "check-deps".to_owned()])
        );
        assert_eq!(all[1].platform, Some(Platform::Windows));
        assert_eq!(all[1].package, "q");
        assert_eq!(all[1].breaks, "b");

        for stem in ["twelve", "012", "-1"] {
            let dir = registry(&[(
                &format!("{stem}.toml"),
                &entry("mutant_a", "p", "test = \"t\""),
            )]);
            let error = load(dir.path()).unwrap_err();
            assert!(error.contains(&format!("{stem}.toml")), "{error}");
        }
    }

    #[test]
    fn the_same_entry_twice_is_refused_and_the_same_name_in_another_package_is_not() {
        let twice = entry("mutant_a", "p", "test = \"t\"");
        let dir = registry(&[("1.toml", &twice), ("2.toml", &twice)]);
        let error = load(dir.path()).unwrap_err();
        assert!(
            error.contains("2.toml") && error.contains("mutant_a"),
            "{error}"
        );

        let in_one = format!("{twice}\n{twice}");
        let dir = registry(&[("1.toml", &in_one)]);
        let error = load(dir.path()).unwrap_err();
        assert!(
            error.contains("1.toml") && error.contains("mutant_a"),
            "{error}"
        );

        let dir = registry(&[
            ("1.toml", &twice),
            ("2.toml", &entry("mutant_a", "q", "test = \"t\"")),
            ("3.toml", &entry("mutant_a", "p", "test = \"u\"")),
        ]);
        assert_eq!(load(dir.path()).unwrap().len(), 3);
    }

    #[test]
    fn an_unknown_key_or_a_check_of_two_kinds_is_refused() {
        let good = entry("mutant_a", "p", "test = \"t\"");
        let bad = [
            (format!("{good}target_os = \"linux\"\n"), "target_os"),
            (format!("{good}cargo = [\"xtask\"]\n"), "both"),
            (entry("mutant_a", "p", ""), "neither"),
            (format!("{good}platform = \"beos\"\n"), "beos"),
            (good.replace("package = \"p\"\n", ""), "package"),
            (entry("mutant_A", "p", "test = \"t\""), "mutant_A"),
            (entry("Mutant_a", "p", "test = \"t\""), "Mutant_a"),
            (entry("mutant_", "p", "test = \"t\""), "mutant_"),
            (format!("other = 1\n{good}"), "other"),
            ("[mutant]\nname = \"mutant_a\"\n".to_owned(), "[[mutant]]"),
            ("[[mutant]\n".to_owned(), "7.toml"),
        ];
        for (text, said) in bad {
            let dir = registry(&[("7.toml", &text)]);
            let error = load(dir.path()).expect_err(&text);
            assert!(error.contains("7.toml"), "{error}");
            assert!(error.contains(said), "{said}: {error}");
        }
        // An entry is named by its name, or by its place when it has none.
        let dir = registry(&[("7.toml", &format!("{good}target_os = \"linux\"\n"))]);
        assert!(load(dir.path()).unwrap_err().contains("mutant_a"));
        let dir = registry(&[("7.toml", "[[mutant]]\nbreaks = \"b\"\n")]);
        assert!(load(dir.path()).unwrap_err().contains("entry 1"));
    }

    #[test]
    fn the_registry_is_listed_one_line_an_entry() {
        let dir = registry(&[
            ("3.toml", &entry("mutant_a", "p", "test = \"m::tests::t\"")),
            (
                "4.toml",
                &format!(
                    "{}platform = \"macos\"\n",
                    entry(
                        "mutant_b",
                        "q",
                        "cargo = [\"xtask\", \"gen-api\", \"--check\"]"
                    )
                ),
            ),
        ]);
        assert_eq!(
            list(&load(dir.path()).unwrap()),
            "mutant_a\t3\tp\t-\tm::tests::t\n\
             mutant_b\t4\tq\tmacos\tcargo xtask gen-api --check\n"
        );
        let selection = parse(&["--list".to_owned()]).unwrap();
        assert!(selection.list);
        // The registry of this workspace lists every entry.
        let all = load(&registry_dir()).unwrap();
        assert_eq!(list(&all).lines().count(), all.len());
    }

    #[test]
    fn switch_names_ignore_placeholders() {
        // Built at run time so this file does not itself contain the names it tests with,
        // which would trip `registry_lint_list_and_source_agree`.
        let (c, m) = ("cfg", "mutant");
        let text = format!(
            "{m}!(\"{m}_<name>\") {m}!(\"{m}_a\") if !bosun_{m}::{m}!(\"{m}_b_2\") \
             [target.'{c}(manifest_{m} = \"{m}_c\")'.dependencies] {m}!(\"{m}_\") \
             {m}!(\"other\") manifest_{m} = \"{m}_<name>\""
        );
        let expected: BTreeSet<String> = ["mutant_a", "mutant_b_2", "mutant_c"]
            .map(str::to_owned)
            .into();
        assert_eq!(switch_names(&text), expected);
    }

    /// The value `command` gives the variable `key`: `None` when it leaves it as inherited,
    /// `Some(None)` when it removes it.
    #[allow(clippy::option_option, reason = "the shape of `Command::get_envs`")]
    fn env_of(command: &Command, key: &str) -> Option<Option<String>> {
        command
            .get_envs()
            .find(|(k, _)| *k == key)
            .map(|(_, v)| v.map(|v| v.to_string_lossy().into_owned()))
    }

    #[test]
    fn the_mutated_command_carries_the_mutant_as_a_value_of_one_key() {
        let m = mutant("mutant_a", None);
        let mutated = command(&m, true, &["test"]).unwrap();
        // The variable the switch of `mutant_a` reads, and no other mutant's.
        assert_eq!(
            env_of(&mutated, "BOSUN_MUTANT_mutant_a"),
            Some(Some("1".to_owned()))
        );
        let set: Vec<_> = mutated
            .get_envs()
            .filter(|(k, v)| v.is_some() && k.to_string_lossy().starts_with(bosun_mutant::PREFIX))
            .collect();
        assert_eq!(set.len(), 1, "{set:?}");
        // RUSTFLAGS passes through as inherited, so the dependencies stay built.
        assert_eq!(env_of(&mutated, "RUSTFLAGS"), None);

        // A manifest mutant is a cfg as well, in a directory of its own.
        let manifest = mutant("mutant_core_async_runtime", None);
        let mutated = command(&manifest, true, &["test"]).unwrap();
        let flags = env_of(&mutated, "RUSTFLAGS")
            .flatten()
            .expect("RUSTFLAGS is set");
        assert!(
            flags.ends_with(r#"--cfg manifest_mutant="mutant_core_async_runtime""#),
            "{flags}"
        );
        assert_eq!(
            env_of(&mutated, "CARGO_TARGET_DIR")
                .flatten()
                .map(PathBuf::from),
            Some(
                workspace_root()
                    .join("target")
                    .join("mutants")
                    .join("mutant_core_async_runtime")
            )
        );
        let baseline = command(&manifest, false, &["test"]).unwrap();
        assert_eq!(env_of(&baseline, "RUSTFLAGS"), None);
    }

    #[test]
    fn the_baseline_never_builds_with_a_mutant_switched_on() {
        // The mutant's own variable is removed whatever the runner's environment holds, which
        // `get_envs` shows as `Some(None)`.
        let m = mutant("mutant_a", None);
        let baseline = command(&m, false, &["test"]).unwrap();
        assert_eq!(env_of(&baseline, "BOSUN_MUTANT_mutant_a"), Some(None));

        // Another mutant's variable in the runner's environment: this test cannot set one in
        // its own (`set_var` is unsafe, and the workspace denies unsafe code), so it runs the
        // helper below in a child of this test binary that inherits one.
        let ran = Command::new(std::env::current_exe().unwrap())
            .args([
                "mutants::tests::inherited_switches_are_removed_from_a_step",
                "--exact",
                "--ignored",
            ])
            .env("BOSUN_MUTANT_mutant_b", "1")
            .output()
            .unwrap();
        assert!(
            ran.status.success() && String::from_utf8_lossy(&ran.stdout).contains("1 passed"),
            "{}\n{}",
            String::from_utf8_lossy(&ran.stdout),
            String::from_utf8_lossy(&ran.stderr)
        );
    }

    #[test]
    #[ignore = "run by the_baseline_never_builds_with_a_mutant_switched_on, with a switch set"]
    fn inherited_switches_are_removed_from_a_step() {
        assert!(
            std::env::var_os("BOSUN_MUTANT_mutant_b").is_some(),
            "run with BOSUN_MUTANT_mutant_b set"
        );
        let m = mutant("mutant_a", None);
        for mutated in [false, true] {
            let step = command(&m, mutated, &["test"]).unwrap();
            assert_eq!(env_of(&step, "BOSUN_MUTANT_mutant_b"), Some(None));
        }
    }

    #[test]
    fn every_step_but_a_manifest_mutants_shares_one_target_directory() {
        let shared = Some(workspace_root().join("target").join("mutants").join(SHARED));
        let target_dir = |m: &Mutant, mutated| {
            env_of(&command(m, mutated, &["test"]).unwrap(), "CARGO_TARGET_DIR")
                .flatten()
                .map(PathBuf::from)
        };
        let (a, b) = (mutant("mutant_a", None), mutant("mutant_b", None));
        for mutated in [false, true] {
            assert_eq!(target_dir(&a, mutated), shared);
            assert_eq!(target_dir(&b, mutated), shared);
        }
        assert_eq!(
            target_dir(&mutant("mutant_core_async_runtime", None), false),
            shared
        );
    }

    #[test]
    fn a_manifest_mutant_is_found_in_its_manifest() {
        let root = tempfile::tempdir().unwrap();
        let krate = root.path().join("crates").join("c");
        std::fs::create_dir_all(&krate).unwrap();
        let (c, m) = ("cfg", "mutant");
        std::fs::write(
            krate.join("Cargo.toml"),
            format!("[target.'{c}(manifest_{m} = \"{m}_x\")'.dependencies]\ntokio = \"1\"\n"),
        )
        .unwrap();
        assert!(in_manifest(root.path(), "mutant_x"));
        assert!(!in_manifest(root.path(), "mutant_y"));
        assert!(in_manifest(&workspace_root(), "mutant_core_async_runtime"));
        assert!(!in_manifest(
            &workspace_root(),
            "mutant_xtask_no_build_step"
        ));
    }
}
