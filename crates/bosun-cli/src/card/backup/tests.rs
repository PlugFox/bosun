//! Exercise the CLI file boundary with synthetic card images and an isolated RPC stream.

use std::time::Duration;

use bosun_client::{Client, framing};
use clap::Parser as _;
use serde_json::{Value, json};
use tokio::io::BufReader;

use super::*;
use crate::card::{CardCommand, restore, run};
use crate::{Cli, Command};

fn parse(dir: &Path, command: &str, flags: &[&str]) -> Result<Cli, clap::Error> {
    Cli::try_parse_from(
        ["bosun", "card", command, "--dir", dir.to_str().unwrap()]
            .into_iter()
            .chain(flags.iter().copied()),
    )
}

fn export_fixture(dir: &Path, flags: &[&str], files: &[CardBackupFile]) {
    let cli = parse(dir, "export", flags).unwrap();
    let Command::Card(CardCommand::Export(args)) = cli.command else {
        panic!("expected card export");
    };
    let _lock = export_directory(dir).unwrap();
    write(&args, "source".into(), files).unwrap();
}

fn board() -> [CardBackupFile; 4] {
    [
        (1, 3, "Backlog", "", "Visible card.\r\nSecond line."),
        (2, 4, "Backlog", "archived_ms = 30\n", "Archived card."),
        (3, 1, "Done", "closed_ms = 20\n", "Done card."),
        (
            4,
            2,
            "Ready",
            "",
            "Dependent card.\n\n```bosun\nverdict = 'true'\nblocked-by = [3]\n```\n",
        ),
    ]
    .map(|(id, rank, column, state, body)| CardBackupFile {
        name: format!("C-{id}.md"),
        text: format!(
            "+++\nformat = 1\nid = {id}\nrepo = \"demo\"\ntitle = \"Synthetic card {id}\"\ncolumn = \"{column}\"\nrank = {rank}\nlabels = []\norigin = \"user\"\nrevision = 1\ncreated_ms = 10\nupdated_ms = 30\n{state}+++\n{body}"
        ),
    })
}

async fn offline(dir: &Path) -> Result<String, Failure> {
    let config = dir.join("unused-config.toml");
    let endpoint = if cfg!(windows) {
        format!(
            "bosun-offline-test-{}",
            dir.file_name().unwrap().to_string_lossy()
        )
    } else {
        dir.join("unused.sock").display().to_string()
    };
    let flags = [
        "--format",
        "json",
        "--config",
        config.to_str().unwrap(),
        "--endpoint",
        &endpoint,
    ];
    let cli = parse(dir, "verify", &flags).unwrap();
    let Command::Card(command) = &cli.command else {
        panic!("expected card verify");
    };
    run(&cli.global, command).await
}

async fn rejected_before_connecting(dir: &Path, flags: &[&str]) -> Failure {
    let cli = parse(dir, "restore", flags).unwrap();
    let Command::Card(CardCommand::Restore(args)) = &cli.command else {
        panic!("expected card restore");
    };
    restore(&cli.global, args, async || {
        panic!("validation connected to the destination")
    })
    .await
    .unwrap_err()
}

#[tokio::test]
async fn board_backup_integrity_rejects_a_same_size_card_edit() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let cards = board();
    export_fixture(dir, &["--manifest", "--repo", "demo"], &cards);
    assert_eq!(
        serde_json::from_str::<Value>(&offline(dir).await.unwrap()).unwrap(),
        json!({"cards": 4, "source": {"identity": "source", "repo": "demo"}})
    );
    let again = tempfile::tempdir().unwrap();
    let mut reordered = cards.clone();
    reordered.reverse();
    export_fixture(again.path(), &["--manifest", "--repo", "demo"], &reordered);
    assert_eq!(
        fs::read(dir.join(MANIFEST_NAME)).unwrap(),
        fs::read(again.path().join(MANIFEST_NAME)).unwrap()
    );
    let original = &cards[0];
    let path = dir.join(&original.name);
    assert_eq!(fs::read(&path).unwrap(), original.text.as_bytes());
    let edit = original.text.replace("Visible card.", "Altered card.");
    assert_ne!(edit, original.text);
    assert_eq!(edit.len(), original.text.len());
    fs::write(path, edit).unwrap();
    let error = offline(dir).await.unwrap_err();
    assert!(error.message.contains("changed C-1.md"), "{error:?}");
    for flags in [
        &["--identity", "source", "--dry-run"][..],
        &["--identity", "destination", "--allow-identity-mismatch"],
    ] {
        let error = rejected_before_connecting(dir, flags).await;
        assert!(error.message.contains("changed C-1.md"), "{error:?}");
    }
}

#[tokio::test]
async fn board_backup_integrity_reports_missing_and_extra_cards() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    export_fixture(dir, &["--manifest"], &board());
    fs::remove_file(dir.join("C-2.md")).unwrap();
    fs::write(dir.join("C-5.md"), "Added card.").unwrap();
    let error = offline(dir).await.unwrap_err();
    assert!(error.message.contains("missing C-2.md"), "{error:?}");
    assert!(error.message.contains("extra C-5.md"), "{error:?}");
    let error = rejected_before_connecting(dir, &["--identity", "source"]).await;
    assert!(error.message.contains("missing C-2.md"), "{error:?}");

    let path = dir.join(MANIFEST_NAME);
    let mut manifest = load_manifest(dir).unwrap().unwrap();
    manifest.files.retain(|entry| entry.name != "C-3.md");
    fs::write(&path, serde_json::to_vec(&manifest).unwrap()).unwrap();
    let error = rejected_before_connecting(dir, &["--identity", "source", "--dry-run"]).await;
    assert!(error.message.contains("extra C-3.md"), "{error:?}");
    assert!(
        error.message.contains("declares 4 card(s) but lists 3"),
        "{error:?}"
    );

    manifest.version += 1;
    fs::write(path, serde_json::to_vec(&manifest).unwrap()).unwrap();
    let error = rejected_before_connecting(dir, &["--identity", "source"]).await;
    assert!(
        error.message.contains("unsupported manifest version"),
        "{error:?}"
    );
}

#[tokio::test]
async fn board_backup_integrity_requires_an_explicit_cross_identity_restore() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let cards = board();
    export_fixture(dir, &["--manifest"], &cards);
    assert!(parse(dir, "restore", &["--allow-identity-mismatch"]).is_err());
    let error = rejected_before_connecting(dir, &["--identity", "destination"]).await;
    assert!(
        error.message.contains("differs from destination"),
        "{error:?}"
    );
    let error = rejected_before_connecting(dir, &["--identity", "destination", "--dry-run"]).await;
    assert!(
        error.message.contains("differs from destination"),
        "{error:?}"
    );

    let flags = ["--identity", "destination", "--allow-identity-mismatch"];
    let preview = [&flags[..], &["--dry-run"]].concat();
    restore_at_endpoint(dir, &preview, "destination", &cards, true).await;
    restore_at_endpoint(dir, &flags, "destination", &cards, false).await;
}

#[tokio::test]
async fn board_backup_integrity_keeps_legacy_restore_available() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let cards = board();
    export_fixture(dir, &[], &cards);
    assert!(!dir.join(MANIFEST_NAME).exists());
    assert!(
        offline(dir)
            .await
            .unwrap_err()
            .message
            .contains("manifest is missing")
    );
    fs::write(dir.join("notes.md"), [0xff]).unwrap();
    fs::write(dir.join("C-5.md.tmp"), [0xff]).unwrap();
    fs::create_dir(dir.join("C-6.md")).unwrap();
    let backup = read(dir).unwrap();
    assert_eq!(backup.ignored, 2);
    assert_eq!(backup.files, cards);
    restore_at_endpoint(
        dir,
        &["--identity", "destination"],
        "destination",
        &cards,
        false,
    )
    .await;
}

async fn restore_at_endpoint(
    dir: &Path,
    flags: &[&str],
    identity: &str,
    cards: &[CardBackupFile],
    dry_run: bool,
) {
    let cli = parse(dir, "restore", flags).unwrap();
    let Command::Card(CardCommand::Restore(args)) = &cli.command else {
        panic!("expected card restore");
    };
    let (client_stream, server_stream) = tokio::io::duplex(4096);
    let token = "bosun-operator-synthetic";
    let command = restore(&cli.global, args, async || {
        Ok((
            Client::over(Box::new(client_stream)).await.unwrap(),
            token.to_owned(),
        ))
    });
    let server = async {
        let (read, mut write) = tokio::io::split(server_stream);
        let mut read = BufReader::new(read);
        for (method, params, result) in [
            (
                "hello",
                json!({}),
                json!({"api_version": bosun_api::API_VERSION, "daemon_version": "test", "pid": 1}),
            ),
            (
                "card.restore",
                json!({"identity": identity, "operator": token, "files": cards, "dry_run": dry_run}),
                json!({"cards": cards.len(), "dry_run": dry_run, "unconfigured_repos": []}),
            ),
        ] {
            let line = framing::read_line(&mut read).await.unwrap().unwrap();
            let request: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(request["method"], method);
            assert_eq!(request["params"], params);
            framing::write_message(
                &mut write,
                &json!({"jsonrpc": "2.0", "id": request["id"], "result": result}),
            )
            .await
            .unwrap();
        }
    };
    let (output, ()) = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(command, server)
    })
    .await
    .unwrap();
    let verb = if dry_run { "Would restore" } else { "Restored" };
    assert!(
        output
            .unwrap()
            .starts_with(&format!("{verb} {} card(s)", cards.len()))
    );
}

#[test]
fn export_refuses_a_directory_that_holds_cards_or_a_manifest() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().join("backup");
    let lock = export_directory(&dir).unwrap();
    assert!(export_directory(&dir).is_err());
    write_file(&dir.join("C-1.md"), &dir, b"A body.\r\n+++").unwrap();
    drop(lock);
    let error = export_directory(&dir).unwrap_err();
    assert_eq!(error.code, exit::USAGE);
    assert!(error.message.contains("C-1.md"));
    assert_eq!(fs::read(dir.join("C-1.md")).unwrap(), b"A body.\r\n+++");
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);

    let empty = temp.path().join("empty");
    export_fixture(&empty, &["--manifest"], &[]);
    let error = export_directory(&empty).unwrap_err();
    assert!(error.message.contains(MANIFEST_NAME));
}
