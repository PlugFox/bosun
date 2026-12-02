use std::fs;
use std::path::{Path, PathBuf};

use sha2::{Digest as _, Sha256};
use tempfile::TempDir;

use super::{CheckedFile, STATUS, file};
use crate::lfs::{VERSION, hex, parse};
use crate::{Git, Reason, clean_tree};

const PATH: &str = "assets/[base] file.bin";
const CONTENT: &[u8] = b"base-content\n";

struct Fixture {
    dir: TempDir,
    git: Git,
    blob: String,
}

impl Fixture {
    fn new(size: usize, driver: &str) -> Self {
        let dir = crate::tests::repository();
        let git = Git::new(dir.path());
        fs::create_dir(dir.path().join("assets")).unwrap();
        fs::write(
            dir.path().join(".gitattributes"),
            format!("*.bin filter={driver} -text\n"),
        )
        .unwrap();
        fs::write(dir.path().join(PATH), pointer(size)).unwrap();
        git.run(&["add", "--", ".gitattributes", "assets"], None)
            .unwrap();
        commit(&git);
        let blob = git
            .run(&["rev-parse", &format!("HEAD:{PATH}")], None)
            .unwrap()
            .trim()
            .to_owned();
        let fixture = Self { dir, git, blob };
        fs::write(fixture.asset(), CONTENT).unwrap();
        cold_index(&fixture.git, PATH, &fixture.blob);
        fixture
    }

    fn asset(&self) -> PathBuf {
        self.dir.path().join(PATH)
    }

    fn dirty(&self) -> Vec<String> {
        dirty(&self.git)
    }

    fn hardened_status(&self) -> String {
        self.git.for_checkout().unwrap().run(STATUS, None).unwrap()
    }
}

fn dirty(git: &Git) -> Vec<String> {
    match clean_tree(git).unwrap().as_slice() {
        [] => Vec::new(),
        [Reason::Dirty { entries }] => entries.clone(),
        reasons => panic!("unexpected reasons: {reasons:?}"),
    }
}

fn commit(git: &Git) {
    git.run(
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "-qm",
            "Add fixture files",
        ],
        None,
    )
    .unwrap();
}

fn pointer(size: usize) -> String {
    let oid = hex(&Sha256::digest(CONTENT));
    format!("{VERSION}oid sha256:{oid}\nsize {size}\n")
}

/// Reinstall the same stage-zero entry with zeroed stat data, independent of timestamps.
fn cold_index(git: &Git, path: &str, blob: &str) {
    git.run(&["update-index", "--force-remove", "--", path], None)
        .unwrap();
    git.run(
        &["update-index", "--add", "--cacheinfo", "100644", blob, path],
        None,
    )
    .unwrap();
}

#[test]
fn lfs_clean_checkout_accepts_the_exact_materialized_file_with_a_cold_index() {
    let fixture = Fixture::new(CONTENT.len(), "lfs");
    // A synthetic clean filter reproduces the ordinary status result without requiring LFS.
    fs::write(
        fixture.dir.path().join(".git/fixture-pointer"),
        pointer(CONTENT.len()),
    )
    .unwrap();
    fixture
        .git
        .run(
            &["config", "filter.lfs.clean", "cat .git/fixture-pointer"],
            None,
        )
        .unwrap();
    assert_eq!(fixture.git.run(STATUS, None).unwrap(), "");
    let cold = fixture.hardened_status();
    assert!(cold.starts_with("1 .M N... "), "{cold:?}");
    assert!(cold.ends_with(&format!(" {PATH}\0")), "{cold:?}");
    assert_eq!(fixture.dirty(), Vec::<String>::new());
    assert_eq!(fixture.hardened_status(), cold);
}

#[test]
fn lfs_clean_checkout_rejects_same_size_corrupt_content() {
    let fixture = Fixture::new(CONTENT.len(), "lfs");
    assert_eq!(b"Base-content\n".len(), CONTENT.len());
    fs::write(fixture.asset(), b"Base-content\n").unwrap();
    assert_eq!(fixture.dirty(), [format!(" M {PATH}")]);
}

#[test]
fn lfs_clean_checkout_rejects_a_substituted_pointer_size() {
    let fixture = Fixture::new(CONTENT.len() + 1, "lfs");
    assert_eq!(fixture.dirty(), [format!(" M {PATH}")]);
}

#[test]
fn lfs_clean_checkout_never_executes_a_configured_filter() {
    let fixture = Fixture::new(CONTENT.len(), "canary");
    fixture
        .git
        .run(
            &[
                "config",
                "filter.canary.clean",
                "touch .git/filter-ran; cat",
            ],
            None,
        )
        .unwrap();
    let entries = fixture.dirty();
    assert!(!fixture.dir.path().join(".git/filter-ran").exists());
    assert_eq!(entries, [format!(" M {PATH}")]);
}

#[test]
fn lfs_clean_checkout_preserves_other_dirty_entries() {
    let fixture = Fixture::new(CONTENT.len(), "lfs");
    fs::write(fixture.dir.path().join("a.txt"), b"ordinary edit\n").unwrap();
    fs::write(fixture.dir.path().join("new.txt"), b"untracked\n").unwrap();
    assert_eq!(fixture.dirty(), [" M a.txt", "?? new.txt"]);

    let git = &fixture.git;
    git.run(&["add", "--", "a.txt"], None).unwrap();
    assert_eq!(fixture.dirty(), ["M  a.txt", "?? new.txt"]);

    fs::remove_file(fixture.asset()).unwrap();
    let dirty = fixture.dirty();
    assert!(dirty.contains(&format!(" D {PATH}")), "{dirty:?}");
}

#[test]
fn lfs_clean_checkout_preserves_staged_pointers_conflicts_and_renames() {
    let fixture = Fixture::new(CONTENT.len() + 1, "lfs");
    let git = &fixture.git;
    let good = pointer(CONTENT.len());
    let blob = git
        .run(&["hash-object", "-w", "--stdin"], Some(&good))
        .unwrap();
    let blob = blob.trim();
    cold_index(git, PATH, blob);
    assert_eq!(fixture.dirty(), [format!("MM {PATH}")]);

    // The staged ours/theirs blobs both match the contents, but no stage-zero entry exists.
    let zero = "0".repeat(blob.len());
    let stages = format!("0 {zero}\t{PATH}\n100644 {blob} 2\t{PATH}\n100644 {blob} 3\t{PATH}\n");
    git.run(&["update-index", "--index-info"], Some(&stages))
        .unwrap();
    assert_eq!(fixture.dirty(), [format!("AA {PATH}")]);

    cold_index(git, PATH, &fixture.blob);
    git.run(&["mv", "--", PATH, "assets/renamed.bin"], None)
        .unwrap();
    assert_eq!(
        fixture.dirty(),
        [format!("D  {PATH}"), "AM assets/renamed.bin".to_owned()]
    );
}

#[test]
fn lfs_clean_checkout_rejects_a_pointer_from_a_replace_ref() {
    let fixture = Fixture::new(CONTENT.len() + 1, "lfs");
    let git = &fixture.git;
    let replacement = git
        .run(
            &["hash-object", "-w", "--stdin"],
            Some(&pointer(CONTENT.len())),
        )
        .unwrap();
    git.run(&["replace", &fixture.blob, replacement.trim()], None)
        .unwrap();
    assert_eq!(fixture.dirty(), [format!(" M {PATH}")]);
}

#[test]
fn lfs_clean_checkout_rejects_an_injected_worktree_attribute_and_a_wrong_root() {
    let fixture = Fixture::new(CONTENT.len(), "canary");
    fs::write(
        fixture.dir.path().join(".gitattributes"),
        b"*.bin filter=lfs -text\n",
    )
    .unwrap();
    assert_eq!(
        fixture.dirty(),
        [" M .gitattributes".to_owned(), format!(" M {PATH}")]
    );

    let fixture = Fixture::new(CONTENT.len(), "lfs");
    assert_eq!(
        dirty(&Git::new(fixture.dir.path().join("assets"))),
        [format!(" M {PATH}")]
    );
    assert!(file::relative_path(b"assets/../outside.bin").is_none());
    assert!(file::relative_path(b"/outside.bin").is_none());
}

#[test]
fn lfs_clean_checkout_rejects_an_escaping_directory() {
    let fixture = Fixture::new(CONTENT.len(), "lfs");
    let outside = tempfile::tempdir().unwrap();
    let parent = fixture.asset().parent().unwrap().to_owned();
    let name = Path::new(PATH).file_name().unwrap();
    fs::rename(fixture.asset(), outside.path().join(name)).unwrap();
    fs::remove_dir(&parent).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(outside.path(), &parent).unwrap();
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        let out = std::process::Command::new("cmd.exe")
            .creation_flags(0x0800_0000)
            .args(["/D", "/C", "mklink", "/J"])
            .arg(&parent)
            .arg(outside.path())
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
    }
    let root = fixture.dir.path().canonicalize().unwrap();
    let pointer = parse(pointer(CONTENT.len()).as_bytes()).unwrap();
    assert!(CheckedFile::matching(&root, Path::new(PATH), &pointer).is_none());
    assert_ne!(fixture.dirty(), Vec::<String>::new());
    #[cfg(unix)]
    fs::remove_file(parent).unwrap();
    #[cfg(windows)]
    fs::remove_dir(parent).unwrap();
    assert_eq!(fs::read(outside.path().join(name)).unwrap(), CONTENT);
}

#[test]
fn lfs_clean_checkout_keeps_the_dirty_entry_if_the_index_changes() {
    let fixture = Fixture::new(CONTENT.len(), "lfs");
    let git = fixture.git.for_checkout().unwrap();
    let before = git.run_bytes(STATUS, None).unwrap();
    let mut entries = [super::Entry::read(before.strip_suffix(b"\0").unwrap())];
    assert_eq!(
        entries[0].as_ref().unwrap().index_blob,
        Some(fixture.blob.as_str())
    );
    let other = git
        .run(
            &["hash-object", "-w", "--stdin"],
            Some("different staged blob\n"),
        )
        .unwrap();
    cold_index(&git, PATH, other.trim());

    // The old blob will still match the file. The second status must veto it.
    super::reconcile(&git, &before, &mut entries).unwrap();
    assert_eq!(entries[0].take().unwrap().report(), format!(" M {PATH}"));
    assert_eq!(fixture.dirty(), [format!("MM {PATH}")]);
}

#[test]
fn lfs_clean_checkout_guards_the_file_after_hashing() {
    let temp = tempfile::tempdir().unwrap();
    let parent = temp.path().join("checkouts");
    let root = parent.join("repo");
    fs::create_dir_all(root.join("assets")).unwrap();
    fs::write(root.join(PATH), CONTENT).unwrap();
    let relative = Path::new(PATH);
    let canonical = root.canonicalize().unwrap();
    let pointer = parse(pointer(CONTENT.len()).as_bytes()).unwrap();
    let checked = CheckedFile::matching(&canonical, relative, &pointer).unwrap();
    assert!(checked.is_current(&canonical, relative));

    #[cfg(unix)]
    {
        let replacement = root.join("replacement.bin");
        fs::write(&replacement, CONTENT).unwrap();
        fs::rename(replacement, root.join(relative)).unwrap();
        assert!(!checked.is_current(&canonical, relative));
    }
    #[cfg(windows)]
    {
        assert!(fs::write(root.join(relative), CONTENT).is_err());
        assert!(fs::rename(root.join("assets"), root.join("renamed")).is_err());
        assert!(fs::rename(parent, temp.path().join("moved")).is_err());
        assert!(checked.is_current(&canonical, relative));
    }
}
