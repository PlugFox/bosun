//! The allowlisted TOML edits and guarded replacement of the configured file.

use std::fs;
use std::io::{self, Write as _};
use std::path::Path;

use bosun_api::{RepoSettingEdit, RepoSettingsEdits, Wide};
use tempfile::TempPath;
use toml_edit::{Array, DocumentMut, InlineTable, Item, TableLike, value};

use super::{ErrorObject, changed, invalid, unavailable};

pub(super) fn read(path: &Path) -> io::Result<Vec<u8>> {
    if !fs::symlink_metadata(path)?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected a regular file",
        ));
    }
    fs::read(path)
}

pub(super) fn stage(path: &Path, next: &[u8]) -> io::Result<TempPath> {
    let dir = path.parent().filter(|dir| !dir.as_os_str().is_empty());
    let mut temp = tempfile::Builder::new()
        .prefix(".bosun-config-")
        .make_in(dir.unwrap_or(Path::new(".")), crate::private_file::create)?;
    temp.write_all(next)?;
    temp.as_file().sync_all()?;
    Ok(temp.into_temp_path())
}

/// Check again after the temp file is ready, immediately before replacing the original.
pub(super) fn persist(
    temp: Option<TempPath>,
    path: &Path,
    original: &[u8],
) -> Result<(), ErrorObject> {
    match read(path) {
        Ok(current) if current == original => (),
        Ok(_) => return Err(changed()),
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::InvalidInput
            ) =>
        {
            return Err(changed());
        }
        Err(_) => return Err(unavailable()),
    }
    if let Some(temp) = temp {
        temp.persist(path).map_err(|_| unavailable())?;
    }
    Ok(())
}

pub(super) fn patch(
    doc: &mut DocumentMut,
    name: &str,
    edits: RepoSettingsEdits,
) -> Result<(), ErrorObject> {
    let repo = doc
        .get_mut("repo")
        .and_then(Item::as_table_like_mut)
        .and_then(|table| table.get_mut(name))
        .and_then(Item::as_table_like_mut)
        .expect("a validated repository has a table");
    if let Some(RepoSettingEdit::Set { value: model }) = &edits.model
        && !model_id(model)
    {
        return Err(invalid());
    }
    field(repo, "preset", edits.preset, value);
    field(repo, "model", edits.model, value);
    field(repo, "effort", edits.effort, value);
    field(repo, "fallback", edits.fallback, |labels| {
        value(labels.into_iter().collect::<Array>())
    });
    field(repo, "priority", edits.priority, |priority| {
        value(i64::from(priority))
    });
    field(repo, "auto_pause", edits.auto_pause, value);
    nested(repo, "budget", "eqv", edits.budget_eqv, |count| {
        value(count.to_string())
    });
    nested(repo, "budget", "wall", edits.budget_wall_s, seconds);
    nested(repo, "verdict", "timeout", edits.verdict_timeout_s, seconds);
    Ok(())
}

pub(super) fn patch_identity_default(
    doc: &mut DocumentMut,
    name: &str,
    edit: RepoSettingEdit<String>,
) {
    let identity = doc
        .get_mut("identity")
        .and_then(Item::as_table_like_mut)
        .and_then(|table| table.get_mut(name))
        .and_then(Item::as_table_like_mut)
        .expect("a validated identity has a table");
    field(identity, "default_preset", Some(edit), value);
}

/// Model IDs are passed as a provider argument. Admit IDs, without shell or path syntax.
fn model_id(model: &str) -> bool {
    model
        .as_bytes()
        .first()
        .is_some_and(u8::is_ascii_alphanumeric)
        && model
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_.@+-[]".contains(&byte))
}

fn seconds(duration: Wide) -> Item {
    value(format!("{duration}s"))
}

fn nested<T>(
    repo: &mut dyn TableLike,
    parent: &str,
    key: &str,
    edit: Option<RepoSettingEdit<T>>,
    encode: impl FnOnce(T) -> Item,
) {
    if matches!(edit, Some(RepoSettingEdit::Set { .. })) && !repo.contains_key(parent) {
        repo.insert(parent, value(InlineTable::new()));
    }
    if let Some(table) = repo.get_mut(parent).and_then(Item::as_table_like_mut) {
        field(table, key, edit, encode);
    }
}

fn field<T>(
    table: &mut dyn TableLike,
    key: &str,
    edit: Option<RepoSettingEdit<T>>,
    encode: impl FnOnce(T) -> Item,
) {
    match edit {
        Some(RepoSettingEdit::Set { value }) => {
            let mut next = encode(value);
            if let Some(slot) = table.get_mut(key) {
                // Replace only the value, keeping the key's formatting and the old comment.
                if let (Some(old), Some(next)) = (slot.as_value(), next.as_value_mut()) {
                    *next.decor_mut() = old.decor().clone();
                }
                *slot = next;
            } else {
                table.insert(key, next);
            }
        }
        Some(RepoSettingEdit::Inherit {}) => {
            table.remove(key);
        }
        None => (),
    }
}

#[cfg(test)]
mod tests {
    use bosun_api::rpc::code;

    use super::*;

    #[test]
    fn repo_settings_preserves_an_external_write_between_staging_and_replacement() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let original = b"priority = 1\n";
        fs::write(&path, original).unwrap();
        let temp = stage(&path, b"priority = 2\n").unwrap();
        let external = b"priority = 3 # external edit\n";
        fs::write(&path, external).unwrap();
        assert_eq!(
            persist(Some(temp), &path, original).unwrap_err().code,
            code::REPO_SETTINGS_CHANGED
        );
        assert_eq!(fs::read(path).unwrap(), external);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn repo_settings_keeps_the_original_when_replacement_fails() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let original = b"priority = 1\n";
        fs::write(&path, original).unwrap();
        let temp = stage(&path, b"priority = 2\n").unwrap();
        fs::remove_file(&temp).unwrap();
        assert_eq!(
            persist(Some(temp), &path, original).unwrap_err().code,
            code::FAILED
        );
        assert_eq!(fs::read(path).unwrap(), original);
    }
}
