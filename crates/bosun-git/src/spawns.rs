//! A watch of the git processes this crate starts (#255): [`watch_spawns`] counts every command
//! [`Git::command`](crate::Git::command) builds whose `-C` directory is under the watched one,
//! with its subcommand where the invoker knows it ([`Git::run`](crate::Git::run) and the other
//! runners; a caller that adds its own arguments to [`Git::command`](crate::Git::command) is
//! counted as [`UNKNOWN`]).
//!
//! The tests of a process run on many threads, each in a directory of its own, so a count of
//! every git process of the process would count the others' too: a watch is keyed by its
//! directory. Directories are compared by their path components, after both are made canonical
//! (a short 8.3 name, a verbatim prefix and the case Windows ignores all compare equal), never
//! as strings: a watch of `repo` does not count a command in `repo2`.
//!
//! Only a registered watch counts. The registry holds weak references; a dropped watch takes
//! itself out. With no watch registered (the daemon's case) a command costs one uncontended
//! lock, and nothing is kept.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

/// The subcommand of a counted command whose arguments the invoker did not see: one built with
/// [`Git::command`](crate::Git::command) and run by its caller.
pub const UNKNOWN: &str = "?";

/// One watched directory and the commands counted under it, in order.
#[derive(Debug)]
struct Watched {
    dir: PathBuf,
    commands: Mutex<Vec<String>>,
}

/// Every watch alive.
static WATCHES: Mutex<Vec<Weak<Watched>>> = Mutex::new(Vec::new());

thread_local! {
    /// The entries the last command built on this thread was counted as, to be named once its
    /// arguments are known ([`name`]).
    static PENDING: RefCell<Vec<(Weak<Watched>, usize)>> = const { RefCell::new(Vec::new()) };
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `path` as the watch compares it: canonical when it exists, else absolute.
fn canonical(path: &Path) -> PathBuf {
    std::fs::canonicalize(path)
        .or_else(|_| std::path::absolute(path))
        .unwrap_or_else(|_| path.to_owned())
}

/// Starts counting the git commands run under `dir` (the directory itself or one below it),
/// from now until the watch is dropped.
#[must_use]
pub fn watch_spawns(dir: impl AsRef<Path>) -> SpawnWatch {
    let watched = Arc::new(Watched {
        dir: canonical(dir.as_ref()),
        commands: Mutex::new(Vec::new()),
    });
    let mut registry = lock(&WATCHES);
    registry.retain(|w| w.strong_count() > 0);
    registry.push(Arc::downgrade(&watched));
    drop(registry);
    SpawnWatch { watched }
}

/// The git commands counted under one directory since [`watch_spawns`]; dropping it ends the
/// count.
#[derive(Debug)]
pub struct SpawnWatch {
    watched: Arc<Watched>,
}

impl SpawnWatch {
    /// How many git commands were started under the directory.
    #[must_use]
    pub fn count(&self) -> usize {
        lock(&self.watched.commands).len()
    }

    /// The subcommand of each one (`rev-parse`, `status`, ...), in the order they were built;
    /// [`UNKNOWN`] where the invoker did not see the arguments.
    #[must_use]
    pub fn commands(&self) -> Vec<String> {
        lock(&self.watched.commands).clone()
    }
}

impl Drop for SpawnWatch {
    fn drop(&mut self) {
        let own = Arc::as_ptr(&self.watched);
        lock(&WATCHES).retain(|w| w.strong_count() > 0 && !std::ptr::eq(w.as_ptr(), own));
    }
}

/// A git command is being built to run in `repo`: every watch whose directory holds it counts
/// it, as [`UNKNOWN`] until [`name`] names it.
pub(crate) fn note(repo: &Path) {
    let live: Vec<Arc<Watched>> = {
        let watches = lock(&WATCHES);
        if watches.is_empty() {
            return;
        }
        watches.iter().filter_map(Weak::upgrade).collect()
    };
    if live.is_empty() {
        return;
    }
    let repo = canonical(repo);
    let mut pending = Vec::new();
    for watched in live {
        // Mutant (`mutant_git_spawn_watch_counts_everything`): every git command of the
        // process counts, wherever it runs.
        if bosun_mutant::mutant!("mutant_git_spawn_watch_counts_everything")
            || repo.starts_with(&watched.dir)
        {
            let mut commands = lock(&watched.commands);
            commands.push(UNKNOWN.to_owned());
            pending.push((Arc::downgrade(&watched), commands.len() - 1));
        }
    }
    PENDING.with(|p| *p.borrow_mut() = pending);
}

/// The command last built on this thread runs `args`: its entries get their subcommand.
pub(crate) fn name(args: &[&str]) {
    let pending = PENDING.with(|p| std::mem::take(&mut *p.borrow_mut()));
    let Some(sub) = args.first() else {
        return;
    };
    for (watched, at) in pending {
        if let Some(watched) = watched.upgrade()
            && let Some(slot) = lock(&watched.commands).get_mut(at)
        {
            (*sub).clone_into(slot);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Git;

    /// How many live watches of `dir` the registry holds.
    fn registered(dir: &Path) -> usize {
        let dir = canonical(dir);
        lock(&WATCHES)
            .iter()
            .filter_map(Weak::upgrade)
            .filter(|w| w.dir == dir)
            .count()
    }

    /// Two repositories side by side, `repo` and `repo2` (a string prefix of the other's path,
    /// not a component prefix): the watch of `repo` counts its commands, one in a directory
    /// below it, and one its caller ran itself (as [`UNKNOWN`]), and none of `repo2`'s; once
    /// dropped it is out of the registry, and a new watch counts only what runs after it
    /// (`mutant_git_spawn_watch_counts_everything` counts `repo2`'s too).
    #[test]
    fn the_spawn_watch_counts_only_commands_under_its_directory() {
        let root = tempfile::tempdir().unwrap();
        let (one, two) = (root.path().join("repo"), root.path().join("repo2"));
        for dir in [&one, &two] {
            std::fs::create_dir(dir).unwrap();
            Git::new(dir).run(&["init", "-q"], None).unwrap();
        }
        let sub = one.join("sub");
        std::fs::create_dir(&sub).unwrap();

        let watch = watch_spawns(&one);
        assert_eq!(registered(&one), 1);
        Git::new(&one)
            .run(&["status", "--porcelain"], None)
            .unwrap();
        Git::new(&two)
            .run(&["status", "--porcelain"], None)
            .unwrap();
        Git::new(&sub)
            .optional(&["symbolic-ref", "--quiet", "HEAD"])
            .unwrap();
        Git::new(&two)
            .optional(&["symbolic-ref", "--quiet", "HEAD"])
            .unwrap();
        let out = Git::new(&one)
            .command()
            .args(["var", "GIT_COMMITTER_IDENT"])
            .output()
            .unwrap();
        assert!(out.status.code().is_some());
        Git::new(&two).run(&["stash", "list"], None).unwrap();
        assert_eq!(watch.commands(), ["status", "symbolic-ref", UNKNOWN]);
        assert_eq!(watch.count(), 3);

        drop(watch);
        assert_eq!(registered(&one), 0, "a dropped watch unregisters itself");
        Git::new(&one)
            .run(&["status", "--porcelain"], None)
            .unwrap();
        let again = watch_spawns(&one);
        assert_eq!(again.count(), 0, "nothing before the watch counts");
        Git::new(&one).run(&["stash", "list"], None).unwrap();
        assert_eq!(again.commands(), ["stash"]);
    }
}
