//! Filter-disabled status can report a materialized LFS file as modified when its index
//! stat cache is cold. Reconcile only ordinary worktree modifications against the index.

mod file;
#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};

use crate::{Error, Git};

use super::{MAX_POINTER, Pointer, parse};
use file::CheckedFile;

// Include untracked files even when the config hides them. Disable rename detection so
// each NUL-delimited record names exactly one path. V2 names the index blob and modes.
const STATUS: &[&str] = &[
    "status",
    "--porcelain=v2",
    "-z",
    "--untracked-files=all",
    "--no-renames",
];

struct Entry<'a> {
    xy: [u8; 2],
    path: &'a [u8],
    index_blob: Option<&'a str>,
}

impl<'a> Entry<'a> {
    fn read(record: &'a [u8]) -> Option<Self> {
        let (xy, path, index_blob) = if let Some(path) = record.strip_prefix(b"? ") {
            (b"??".as_slice(), path, None)
        } else if record.starts_with(b"u ") {
            let mut fields = record.splitn(11, |&b| b == b' ');
            (fields.nth(1)?, fields.nth(8)?, None)
        } else {
            let mut fields = record.splitn(9, |&b| b == b' ');
            let [
                kind,
                xy,
                sub,
                head_mode,
                index_mode,
                worktree_mode,
                head,
                index,
                path,
            ] = std::array::from_fn(|_| fields.next());
            if kind? != b"1" {
                return None;
            }
            let index_blob = if xy? == b".M"
                && sub? == b"N..."
                && matches!(index_mode?, b"100644" | b"100755")
                && head_mode? == index_mode?
                && worktree_mode? == index_mode?
                && head? == index?
            {
                std::str::from_utf8(index?).ok().filter(|oid| git_oid(oid))
            } else {
                None
            };
            (xy?, path?, index_blob)
        };
        Some(Self {
            xy: xy.try_into().ok()?,
            path,
            index_blob,
        })
    }

    /// Keep the porcelain v1 spelling used in dirty reasons.
    fn report(self) -> String {
        let [x, y] = self.xy.map(|b| if b == b'.' { ' ' } else { char::from(b) });
        format!("{x}{y} {}", String::from_utf8_lossy(self.path))
    }
}

fn git_oid(oid: &str) -> bool {
    matches!(oid.len(), 40 | 64)
        && oid
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub(crate) fn dirty_entries(git: &Git) -> Result<Vec<String>, Error> {
    // Mutant (`mutant_follow_lfs_executes_status_filter`): status uses the configured filters.
    let checkout = if bosun_mutant::mutant!("mutant_follow_lfs_executes_status_filter") {
        git.clone()
    } else {
        git.for_checkout()?
    };
    let status = checkout.run_bytes(STATUS, None)?;
    let mut entries = status
        .split(|&b| b == 0)
        .filter(|record| !record.is_empty())
        .map(|record| {
            Entry::read(record)
                .map(Some)
                .ok_or_else(|| git.unexpected("an invalid porcelain v2 status record".to_owned()))
        })
        .collect::<Result<Vec<_>, _>>()?;
    reconcile(&checkout, &status, &mut entries)?;
    Ok(entries.into_iter().flatten().map(Entry::report).collect())
}

fn reconcile(
    checkout: &Git,
    status: &[u8],
    entries: &mut [Option<Entry<'_>>],
) -> Result<(), Error> {
    if entries
        .iter()
        .flatten()
        .any(|entry| entry.index_blob.is_some())
        && let Some(root) = checkout_root(checkout)?
    {
        let mut verified = Vec::new();
        for (i, entry) in entries.iter().enumerate() {
            let Some(entry) = entry else { continue };
            if let Some(oid) = entry.index_blob
                && let Some(relative) = file::relative_path(entry.path)
                && lfs_attribute(checkout, entry.path)?
                && let Some(pointer) = index_pointer(checkout, oid)?
                && let Some(file) = CheckedFile::matching(&root, &relative, &pointer)
            {
                verified.push((i, relative, file));
            }
        }
        // The status record binds the pointer to this path, its modes, and the HEAD and
        // index blobs. Recheck it after reading the content, then check the opened file is
        // still current. Keep the original dirty record if either observation changed.
        let mut unchanged = Vec::new();
        for (i, relative, file) in verified {
            if let Some(entry) = &entries[i]
                && lfs_attribute(checkout, entry.path)?
            {
                unchanged.push((i, relative, file));
            }
        }
        if !unchanged.is_empty()
            && checkout_root(checkout)?.as_ref() == Some(&root)
            && checkout.run_bytes(STATUS, None)? == status
        {
            for (i, relative, file) in unchanged {
                if file.is_current(&root, &relative) {
                    entries[i] = None;
                }
            }
        }
    }
    Ok(())
}

/// Require Git to be examining exactly the checkout designated by the caller.
fn checkout_root(git: &Git) -> Result<Option<PathBuf>, Error> {
    let top = git.run_bytes(&["rev-parse", "--show-toplevel"], None)?;
    let root = file::plain_directory(git.repo())
        .then(|| git.repo().canonicalize().ok())
        .flatten();
    let reported = top
        .strip_suffix(b"\n")
        .and_then(file::os_path)
        .and_then(|path| Path::new(path).canonicalize().ok());
    Ok(root.filter(|root| Some(root) == reported.as_ref()))
}

fn lfs_attribute(git: &Git, path: &[u8]) -> Result<bool, Error> {
    // Use the index's attributes, without opening working-tree .gitattributes files.
    let mut input = path.to_vec();
    input.push(0);
    let out = git.run_bytes(
        &["check-attr", "--cached", "-z", "--stdin", "filter"],
        Some(&input),
    )?;
    Ok(out.strip_prefix(&*input) == Some(b"filter\0lfs\0"))
}

fn index_pointer(git: &Git, oid: &str) -> Result<Option<Pointer>, Error> {
    // Use the raw immutable blob id, without path/revision syntax, conversion or replace
    // refs. Only fetch blob contents within the strict parser's bound.
    let info = git.run(
        &[
            "--no-replace-objects",
            "cat-file",
            "--batch-check=%(objecttype) %(objectsize)",
        ],
        Some(&format!("{oid}\n")),
    )?;
    if info
        .trim_end()
        .strip_prefix("blob ")
        .and_then(|size| size.parse::<u64>().ok())
        .is_none_or(|size| size > MAX_POINTER)
    {
        return Ok(None);
    }
    let blob = git.run_bytes(&["--no-replace-objects", "cat-file", "blob", oid], None)?;
    let Some(pointer) = parse(&blob) else {
        return Ok(None);
    };
    let actual = git.run_bytes(&["hash-object", "--no-filters", "--stdin"], Some(&blob))?;
    Ok((actual.strip_suffix(b"\n") == Some(oid.as_bytes())).then_some(pointer))
}
