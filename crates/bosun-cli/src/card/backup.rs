//! Local files for a Markdown board export. The manifest covers exact card bytes.

use std::collections::BTreeMap;
use std::fmt::{self, Write as _};
use std::fs;
use std::io::{self, Write as _};
use std::path::Path;

use bosun_api::CardBackupFile;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use super::ExportArgs;
use crate::work::json;
use crate::{Failure, Format, exit};

const MANIFEST_NAME: &str = "bosun-board-manifest.json";
const MANIFEST_VERSION: u32 = 1;

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Manifest {
    version: u32,
    source: Source,
    card_count: usize,
    files: Vec<FileEntry>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Source {
    identity: String,
    repo: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct FileEntry {
    name: String,
    bytes: usize,
    sha256: String,
}

impl Manifest {
    pub(super) fn check_destination(
        &self,
        identity: &str,
        allow_mismatch: bool,
    ) -> Result<(), Failure> {
        // Mutant (`mutant_expand_backup_ignores_identity_mismatch`): restore to any identity.
        if self.source.identity != identity
            && !allow_mismatch
            && !bosun_mutant::mutant!("mutant_expand_backup_ignores_identity_mismatch")
        {
            return Err(Failure::new(
                exit::USAGE,
                format!(
                    "export identity {:?} differs from destination {identity:?}. For an intentional transfer, use --identity {identity:?} --allow-identity-mismatch and preview with --dry-run",
                    self.source.identity
                ),
            ));
        }
        Ok(())
    }
}

fn hash(bytes: &[u8]) -> String {
    let mut hex = String::with_capacity(64);
    for byte in Sha256::digest(bytes) {
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

fn backup_number(name: &str) -> Option<&str> {
    name.strip_prefix("C-")?.strip_suffix(".md")
}

fn valid_name(name: &str) -> bool {
    backup_number(name)
        .and_then(|number| number.parse::<u64>().ok())
        .is_some_and(|number| number > 0 && name == format!("C-{number}.md"))
}

fn backup_io(path: &Path, error: impl fmt::Display) -> Failure {
    Failure::new(exit::FAILED, format!("{}: {error}", path.display()))
}

pub(super) fn export_directory(dir: &Path) -> Result<tempfile::TempPath, Failure> {
    fs::create_dir_all(dir).map_err(|e| backup_io(dir, e))?;
    // Keep concurrent exports from merging even if their sets of card ids are disjoint.
    let dir = fs::canonicalize(dir).map_err(|e| backup_io(dir, e))?;
    let lock_path = dir.join(".bosun-card-export");
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&lock_path)
        .map_err(|e| backup_io(&lock_path, e))?;
    let lock =
        tempfile::TempPath::try_from_path(&lock_path).map_err(|e| backup_io(&lock_path, e))?;
    for entry in fs::read_dir(&dir).map_err(|e| backup_io(&dir, e))? {
        let entry = entry.map_err(|e| backup_io(&dir, e))?;
        let kind = entry.file_type().map_err(|e| backup_io(&entry.path(), e))?;
        let name = entry.file_name();
        if name == MANIFEST_NAME
            || (!kind.is_dir() && backup_number(&name.to_string_lossy()).is_some())
        {
            return Err(Failure::new(
                exit::USAGE,
                format!(
                    "{} already holds a board export entry ({})",
                    dir.display(),
                    name.display()
                ),
            ));
        }
    }
    Ok(lock)
}

fn write_file(path: &Path, dir: &Path, bytes: &[u8]) -> Result<(), Failure> {
    let mut temp = tempfile::NamedTempFile::new_in(dir).map_err(|e| backup_io(dir, e))?;
    temp.write_all(bytes).map_err(|e| backup_io(path, e))?;
    temp.persist_noclobber(path)
        .map_err(|e| backup_io(path, e.error))?;
    Ok(())
}

pub(super) fn write(
    args: &ExportArgs,
    identity: String,
    files: &[CardBackupFile],
) -> Result<(), Failure> {
    for file in files {
        // Only accept canonical card names from the daemon before using them as paths.
        if !valid_name(&file.name) {
            return Err(Failure::new(
                exit::FAILED,
                format!("invalid backup name {:?}", file.name),
            ));
        }
    }
    let dir = &args.dir;
    if args.manifest {
        let mut entries: Vec<_> = files
            .iter()
            .map(|file| FileEntry {
                name: file.name.clone(),
                bytes: file.text.len(),
                sha256: hash(file.text.as_bytes()),
            })
            .collect();
        entries.sort_by(|a, b| a.name.cmp(&b.name));
        let manifest = Manifest {
            version: MANIFEST_VERSION,
            source: Source {
                identity,
                repo: args.repo.clone(),
            },
            card_count: entries.len(),
            files: entries,
        };
        let path = dir.join(MANIFEST_NAME);
        let mut bytes = serde_json::to_vec_pretty(&manifest).map_err(|e| backup_io(&path, e))?;
        bytes.push(b'\n');
        // Publish the full expectation first so an interrupted export fails verification.
        write_file(&path, dir, &bytes)?;
    }
    for file in files {
        write_file(&dir.join(&file.name), dir, file.text.as_bytes())?;
    }
    Ok(())
}

fn load_manifest(dir: &Path) -> Result<Option<Manifest>, Failure> {
    let path = dir.join(MANIFEST_NAME);
    match fs::symlink_metadata(&path) {
        Ok(meta) if meta.is_file() => {}
        Ok(_) => return Err(backup_io(&path, "expected a regular manifest file")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(backup_io(&path, e)),
    }
    let bytes = fs::read(&path).map_err(|e| backup_io(&path, e))?;
    let manifest: Manifest = serde_json::from_slice(&bytes).map_err(|e| backup_io(&path, e))?;
    if manifest.version != MANIFEST_VERSION {
        return Err(backup_io(
            &path,
            format!("unsupported manifest version {}", manifest.version),
        ));
    }
    Ok(Some(manifest))
}

pub(super) struct Backup {
    pub(super) manifest: Option<Manifest>,
    pub(super) files: Vec<CardBackupFile>,
    pub(super) ignored: usize,
}

pub(super) fn read(dir: &Path) -> Result<Backup, Failure> {
    let mut manifest = load_manifest(dir)?;
    let (files, ignored) = if let Some(manifest) = &manifest {
        read_verified(dir, manifest)
    } else {
        let legacy = read_legacy(dir);
        // An export may publish its manifest while the directory is being read.
        manifest = load_manifest(dir)?;
        match &manifest {
            Some(manifest) => read_verified(dir, manifest),
            None => legacy,
        }
    }?;
    Ok(Backup {
        manifest,
        files,
        ignored,
    })
}

pub(super) fn verify(dir: &Path, format: Format) -> Result<String, Failure> {
    let manifest = load_manifest(dir)?
        .ok_or_else(|| backup_io(&dir.join(MANIFEST_NAME), "integrity manifest is missing"))?;
    let (files, _) = read_verified(dir, &manifest)?;
    let count = files.len();
    if format == Format::Json {
        return Ok(json(
            &serde_json::json!({"cards": count, "source": manifest.source}),
        ));
    }
    let mut output = format!(
        "Verified {count} card(s) from identity {:?}",
        manifest.source.identity
    );
    if let Some(repo) = manifest.source.repo {
        let _ = write!(output, ", repository {repo:?}");
    }
    output.push('\n');
    Ok(output)
}

fn read_verified(dir: &Path, manifest: &Manifest) -> Result<(Vec<CardBackupFile>, usize), Failure> {
    let path = dir.join(MANIFEST_NAME);
    let mut expected = BTreeMap::new();
    for file in &manifest.files {
        if !valid_name(&file.name) {
            return Err(backup_io(
                &path,
                format!("invalid card name {:?}", file.name),
            ));
        }
        if expected.insert(file.name.as_str(), file).is_some() {
            return Err(backup_io(
                &path,
                format!("duplicate card entry {:?}", file.name),
            ));
        }
    }

    let mut errors = Vec::new();
    if manifest.card_count != expected.len() {
        errors.push(format!(
            "manifest declares {} card(s) but lists {}",
            manifest.card_count,
            expected.len()
        ));
    }
    let mut files = Vec::new();
    let mut ignored = 0;
    let entries = fs::read_dir(dir).map_err(|e| backup_io(dir, e))?;
    for entry in entries {
        let entry = entry.map_err(|e| backup_io(dir, e))?;
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        let kind = entry.file_type().map_err(|e| backup_io(&path, e))?;
        if let Some(file) = expected.remove(name.as_str()) {
            if !kind.is_file() {
                errors.push(format!("changed {name} (expected a regular file)"));
                continue;
            }
            let bytes = fs::read(&path).map_err(|e| backup_io(&path, e))?;
            // Mutant (`mutant_expand_backup_accepts_modified_card`): trust same-size edits.
            if bytes.len() != file.bytes
                || (!bosun_mutant::mutant!("mutant_expand_backup_accepts_modified_card")
                    && hash(&bytes) != file.sha256)
            {
                errors.push(format!("changed {name}"));
                continue;
            }
            let text = String::from_utf8(bytes).map_err(|e| backup_io(&path, e))?;
            files.push(CardBackupFile { name, text });
        } else if !kind.is_dir() && name != MANIFEST_NAME {
            if backup_number(&name).is_some() {
                errors.push(format!("extra {name}"));
            } else {
                ignored += 1;
            }
        }
    }
    errors.extend(expected.keys().map(|name| format!("missing {name}")));
    if !errors.is_empty() {
        errors.sort();
        return Err(backup_io(&path, errors.join("\n")));
    }
    files.sort_by(|a, b| a.name.cmp(&b.name));
    Ok((files, ignored))
}

fn read_legacy(dir: &Path) -> Result<(Vec<CardBackupFile>, usize), Failure> {
    let mut files = Vec::new();
    let mut ignored = 0;
    for entry in fs::read_dir(dir).map_err(|e| backup_io(dir, e))? {
        let entry = entry.map_err(|e| backup_io(dir, e))?;
        let path = entry.path();
        let kind = entry.file_type().map_err(|e| backup_io(&path, e))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if kind.is_file() && backup_number(&name).is_some() {
            let text = fs::read_to_string(&path).map_err(|e| backup_io(&path, e))?;
            files.push(CardBackupFile { name, text });
        } else if !kind.is_dir() {
            ignored += 1;
        }
    }
    files.sort_by(|a, b| a.name.cmp(&b.name));
    Ok((files, ignored))
}

#[cfg(test)]
mod tests;
