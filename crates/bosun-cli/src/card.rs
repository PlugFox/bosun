//! The commands of the identity's own board. The daemon reads card contracts and applies writes.

use std::fmt::{self, Write as _};
use std::fs;
use std::io::{self, IsTerminal as _, Read, Write as _};
use std::path::{Path, PathBuf};
use std::process::Command as Process;
use std::str::FromStr;

use bosun_api::rpc::{ErrorObject, code};
use bosun_api::{
    CardArchiveParams, CardBackupFile, CardCloseParams, CardCommentParams, CardDetail,
    CardEditParams, CardExportParams, CardLinkParams, CardLinkRole, CardList, CardListParams,
    CardListRow, CardMigrateParams, CardMigration, CardMoveParams, CardNewParams, CardPlaceParams,
    CardPlaceSource, CardPlaceTarget, CardPlacement, CardRankColumn, CardRankParams, CardRestore,
    CardRestoreParams, CardShowParams, CardSyncParams, CardSyncStatus, CardUnlinkParams,
    IssueLocator, LintFinding, method,
};
use bosun_client::{Client, Error};
use clap::{ArgGroup, Args, Subcommand, ValueEnum};

use crate::control::connect_operator;
use crate::work::{json, render_findings};
use crate::{Failure, Format, Global, Section, connect, exit, identities, output};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CardId(u64);

impl fmt::Display for CardId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "C-{}", self.0)
    }
}

impl FromStr for CardId {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let number = value
            .strip_prefix("C-")
            .or_else(|| value.strip_prefix("c-"))
            .unwrap_or(value);
        if number.bytes().all(|b| b.is_ascii_digit())
            && let Ok(number) = number.parse()
        {
            return Ok(Self(number));
        }
        Err(format!("{value:?} is not a card id; use C-12 or 12"))
    }
}

#[derive(Debug, Subcommand)]
pub(crate) enum CardCommand {
    /// Create a card in a repository or in the identity's inbox.
    New(NewArgs),
    /// Change a card's fields, or open its body in the editor.
    Edit(EditArgs),
    /// Move a card to a column.
    Move(MoveArgs),
    /// Change a card's rank.
    Rank(RankArgs),
    /// Move and rank a card together in Backlog or Ready.
    Place(PlaceArgs),
    /// Add a journal entry.
    Comment(CommentArgs),
    /// Close or reopen a card.
    Close(CloseArgs),
    /// Archive or restore a card.
    Archive(ArchiveArgs),
    /// Show a card, including its journal and history.
    Show(IdArgs),
    /// List cards in board order.
    List(ListArgs),
    /// Read a GitHub issue and link it to a card.
    Link(LinkArgs),
    /// Unlink a card from its issue.
    Unlink(IdArgs),
    /// Refresh linked issues for one card or the active board.
    Sync(SyncArgs),
    /// Copy a legacy board into bosun's own board.
    Migrate(MigrateArgs),
    /// Write the identity's cards to a directory of Markdown files.
    Export(ExportArgs),
    /// Restore cards from a Markdown backup.
    Restore(RestoreArgs),
}

#[derive(Debug, Args)]
pub(crate) struct NewArgs {
    /// Repository name in the configuration. The default is the inbox.
    #[arg(long, value_name = "NAME")]
    repo: Option<String>,
    #[arg(long)]
    title: String,
    #[arg(long = "label")]
    labels: Vec<String>,
    /// Create the card in Ready.
    #[arg(long)]
    ready: bool,
    /// Read the body from a file, or from stdin with '-'. Otherwise open the editor.
    #[arg(long, value_name = "PATH")]
    file: Option<PathBuf>,
    /// Link a GitHub issue by URL or owner/repo#number.
    #[arg(long, value_parser = issue_reference)]
    issue: Option<String>,
    /// Record that this card closes the linked issue.
    #[arg(long, requires = "issue")]
    closes: bool,
}

fn issue_reference(value: &str) -> Result<String, String> {
    IssueLocator::parse(value)
        .map(|_| value.to_owned())
        .ok_or_else(|| "use an HTTPS issue URL or owner/repo#number".to_owned())
}

fn link_role(closes: bool) -> CardLinkRole {
    if closes {
        CardLinkRole::Closes
    } else {
        CardLinkRole::Refs
    }
}

#[derive(Debug, Args)]
pub(crate) struct EditArgs {
    #[arg(value_name = "CARD")]
    card: CardId,
    #[arg(long)]
    title: Option<String>,
    /// Replace the card's labels with the supplied labels.
    #[arg(long = "label")]
    labels: Vec<String>,
    /// Clear the card's labels.
    #[arg(long, conflicts_with = "labels")]
    no_labels: bool,
    /// Assign the card to a repository.
    #[arg(long, value_name = "NAME")]
    repo: Option<String>,
    /// Read the body from a file, or from stdin with '-'. With no changes, open the editor.
    #[arg(long, value_name = "PATH")]
    file: Option<PathBuf>,
}

#[derive(Debug, Args)]
pub(crate) struct MoveArgs {
    #[arg(value_name = "CARD")]
    card: CardId,
    column: String,
}

#[derive(Debug, Args)]
#[command(group(ArgGroup::new("position").args(["before", "top", "bottom"]).required(true)))]
pub(crate) struct RankArgs {
    #[arg(value_name = "CARD")]
    card: CardId,
    #[arg(long, value_name = "CARD")]
    before: Option<CardId>,
    #[arg(long)]
    top: bool,
    #[arg(long)]
    bottom: bool,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum PlaceColumn {
    Backlog,
    Ready,
}

#[derive(Debug, Args)]
#[command(group(ArgGroup::new("position").args(["before", "after", "top", "bottom"]).required(true)))]
pub(crate) struct PlaceArgs {
    #[arg(value_name = "CARD")]
    card: CardId,
    #[arg(value_enum, ignore_case = true)]
    column: PlaceColumn,
    /// Place the card immediately before this anchor.
    #[arg(long, value_name = "CARD")]
    before: Option<CardId>,
    /// Place the card immediately after this anchor.
    #[arg(long, value_name = "CARD")]
    after: Option<CardId>,
    /// Place the card at the top of the destination column.
    #[arg(long)]
    top: bool,
    /// Place the card at the bottom of the destination column.
    #[arg(long)]
    bottom: bool,
}

#[derive(Debug, Args)]
pub(crate) struct CommentArgs {
    #[arg(value_name = "CARD")]
    card: CardId,
    /// The journal entry's text.
    #[arg(short = 'm', conflicts_with = "file")]
    message: Option<String>,
    /// Read the entry from a file, or from stdin with '-'. Otherwise open the editor.
    #[arg(long, value_name = "PATH")]
    file: Option<PathBuf>,
}

#[derive(Debug, Args)]
pub(crate) struct CloseArgs {
    #[arg(value_name = "CARD")]
    card: CardId,
    #[arg(long)]
    reopen: bool,
}

#[derive(Debug, Args)]
pub(crate) struct ArchiveArgs {
    #[arg(value_name = "CARD")]
    card: CardId,
    #[arg(long)]
    restore: bool,
}

#[derive(Debug, Args)]
pub(crate) struct IdArgs {
    #[arg(value_name = "CARD")]
    card: CardId,
}

#[derive(Debug, Args)]
pub(crate) struct LinkArgs {
    #[arg(value_name = "CARD")]
    card: CardId,
    /// GitHub issue URL or owner/repo#number.
    #[arg(value_parser = issue_reference)]
    issue: String,
    /// Record that this card closes the issue.
    #[arg(long)]
    closes: bool,
}

#[derive(Debug, Args)]
pub(crate) struct SyncArgs {
    #[arg(value_name = "CARD")]
    card: Option<CardId>,
}

#[derive(Debug, Args)]
pub(crate) struct ListArgs {
    #[arg(long, value_name = "NAME")]
    repo: Option<String>,
    #[arg(long)]
    column: Option<String>,
    /// List archived cards.
    #[arg(long)]
    archived: bool,
    /// Filter by GitHub issue URL or owner/repo#number.
    #[arg(long, value_parser = issue_reference)]
    issue: Option<String>,
}

#[derive(Debug, Args)]
pub(crate) struct MigrateArgs {
    #[arg(value_name = "REPO")]
    repo: String,
    /// Read this absolute TOML path instead of the repository's served board.
    #[arg(long, value_name = "PATH")]
    file: Option<String>,
    /// Report what would be copied.
    #[arg(long)]
    dry_run: bool,
    /// Allocate fresh card ids and update blockers within the imported board.
    #[arg(long)]
    renumber: bool,
}

#[derive(Debug, Args)]
pub(crate) struct ExportArgs {
    #[arg(long, value_name = "PATH")]
    dir: PathBuf,
    /// Back up the cards of this repository only.
    #[arg(long, value_name = "NAME")]
    repo: Option<String>,
}

#[derive(Debug, Args)]
pub(crate) struct RestoreArgs {
    #[arg(long, value_name = "PATH")]
    dir: PathBuf,
    /// Validate the backup and report what would be restored.
    #[arg(long)]
    dry_run: bool,
}

pub(crate) async fn run(global: &Global, command: &CardCommand) -> Result<String, Failure> {
    match command {
        CardCommand::New(args) => new(global, args).await,
        CardCommand::Edit(args) => edit(global, args).await,
        CardCommand::Move(args) => move_card(global, args).await,
        CardCommand::Rank(args) => rank(global, args).await,
        CardCommand::Place(args) => place(global, args).await,
        CardCommand::Comment(args) => comment(global, args).await,
        CardCommand::Close(args) => close(global, args).await,
        CardCommand::Archive(args) => archive(global, args).await,
        CardCommand::Show(args) => show(global, args).await,
        CardCommand::List(args) => list(global, args).await,
        CardCommand::Link(args) => link(global, args).await,
        CardCommand::Unlink(args) => unlink(global, args).await,
        CardCommand::Sync(args) => sync(global, args).await,
        CardCommand::Migrate(args) => migrate(global, args).await,
        CardCommand::Export(args) => export(global, args).await,
        CardCommand::Restore(args) => restore(global, args).await,
    }
}

async fn export(global: &Global, args: &ExportArgs) -> Result<String, Failure> {
    let identity = new_identity(global, None)?;
    let _lock = export_directory(&args.dir)?;
    let mut client = connect(global).await?;
    let result = client
        .call::<method::CardExport>(&CardExportParams {
            identity,
            repo: args.repo.clone(),
            archived: true,
        })
        .await?;
    for file in &result.files {
        write_backup_file(&args.dir, file)?;
    }
    let count = result.files.len();
    if global.format == Format::Json {
        return Ok(json(&serde_json::json!({"files": count})));
    }
    Ok(format!(
        "Exported {count} card(s) to {}\n",
        args.dir.display()
    ))
}

async fn restore(global: &Global, args: &RestoreArgs) -> Result<String, Failure> {
    let identity = new_identity(global, None)?;
    let (files, ignored) = read_backup(&args.dir)?;
    let (mut client, operator) = connect_operator(global).await?;
    let result = client
        .call::<method::CardRestore>(&CardRestoreParams {
            identity,
            operator,
            files,
            dry_run: args.dry_run,
        })
        .await?;
    Ok(render_restore(global.format, &result, ignored))
}

fn render_restore(format: Format, result: &CardRestore, ignored: usize) -> String {
    if format == Format::Json {
        return json(&serde_json::json!({
            "cards": result.cards,
            "dry_run": result.dry_run,
            "unconfigured_repos": result.unconfigured_repos,
            "ignored_files": ignored,
        }));
    }
    let verb = if result.dry_run {
        "Would restore"
    } else {
        "Restored"
    };
    let mut out = format!(
        "{verb} {} card(s)\nIgnored {ignored} other file(s)\n",
        result.cards
    );
    if !result.unconfigured_repos.is_empty() {
        let _ = writeln!(
            out,
            "Unconfigured repositories: {}",
            result.unconfigured_repos.join(", ")
        );
    }
    out
}

fn backup_number(name: &str) -> Option<&str> {
    name.strip_prefix("C-")?.strip_suffix(".md")
}

fn backup_io(path: &Path, error: impl fmt::Display) -> Failure {
    Failure::new(exit::FAILED, format!("{}: {error}", path.display()))
}

fn export_directory(dir: &Path) -> Result<tempfile::TempPath, Failure> {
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
        if !kind.is_dir() && backup_number(&entry.file_name().to_string_lossy()).is_some() {
            return Err(Failure::new(
                exit::USAGE,
                format!(
                    "{} already holds a card file ({})",
                    dir.display(),
                    entry.file_name().display()
                ),
            ));
        }
    }
    Ok(lock)
}

fn write_backup_file(dir: &Path, file: &CardBackupFile) -> Result<(), Failure> {
    // Only accept numeric card names from the daemon before using them as paths.
    if backup_number(&file.name).is_none_or(|s| s.parse::<u64>().is_err()) {
        return Err(Failure::new(
            exit::FAILED,
            format!("invalid backup name {:?}", file.name),
        ));
    }
    let path = dir.join(&file.name);
    let mut temp = tempfile::NamedTempFile::new_in(dir).map_err(|e| backup_io(dir, e))?;
    temp.write_all(file.text.as_bytes())
        .map_err(|e| backup_io(&path, e))?;
    temp.persist_noclobber(&path)
        .map_err(|e| backup_io(&path, e.error))?;
    Ok(())
}

fn read_backup(dir: &Path) -> Result<(Vec<CardBackupFile>, usize), Failure> {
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

async fn migrate(global: &Global, args: &MigrateArgs) -> Result<String, Failure> {
    let identity = new_identity(global, Some(&args.repo))?;
    let (mut client, operator) = connect_operator(global).await?;
    let report = client
        .call::<method::CardMigrate>(&CardMigrateParams {
            identity,
            operator,
            repo: args.repo.clone(),
            file: args.file.clone(),
            dry_run: args.dry_run,
            renumber: args.renumber,
        })
        .await?;
    Ok(render_migration(&report, args))
}

fn render_migration(report: &CardMigration, args: &MigrateArgs) -> String {
    let action = if args.dry_run { "Would copy" } else { "Copied" };
    let total: usize = report.columns.values().sum();
    let mut out = format!("{action} {total} cards.\n");
    for (column, count) in &report.columns {
        let _ = writeln!(out, "  {column}: {count}");
    }
    let _ = writeln!(out, "Already copied: {}", report.skipped);
    let _ = writeln!(
        out,
        "Dropped claim markers: {}",
        report.dropped_claim_markers
    );
    if let Some(id) = report.highest_id {
        let _ = writeln!(out, "Highest source id: {}", CardId(id));
    }
    if let Some(drafts) = report.drafts_left_behind {
        let _ = writeln!(out, "Unnumbered drafts staying on the old board: {drafts}");
    }
    for (old, new) in &report.renumbered {
        let _ = writeln!(out, "  {}#{old} -> {}", args.repo, CardId(*new));
    }
    for (old, blockers) in &report.dangling_blocked_by {
        let blockers = blockers
            .iter()
            .map(|&id| CardId(id).to_string())
            .collect::<Vec<_>>();
        let _ = writeln!(
            out,
            "Dangling blocked-by on {}#{old}: {}",
            args.repo,
            blockers.join(", ")
        );
    }
    for old in &report.unparsed_contracts {
        let _ = writeln!(out, "Could not parse the contract on {}#{old}", args.repo);
    }
    if !args.dry_run {
        let repo = &args.repo;
        let _ = writeln!(
            out,
            "\nIf the repository still uses its old queue, set repo.{repo}.queue = {{ kind = \"board\" }} \
             and restart bosund.\nCheck the board with bosun queue --repo {repo}.\n\
             Resume with bosun resume --repo {repo}."
        );
    }
    out
}

async fn ask_card(client: &mut Client, identity: &str, card: CardId) -> Result<CardDetail, Error> {
    client
        .call::<method::CardShow>(&CardShowParams {
            identity: identity.to_owned(),
            card: card.0,
        })
        .await
}

async fn find_card(
    client: &mut Client,
    global: &Global,
    card: CardId,
) -> Result<(String, CardDetail), Failure> {
    let mut answers = Vec::new();
    for identity in identities(global, None)? {
        let answer = ask_card(client, &identity, card).await;
        answers.push((identity, answer));
    }
    choose_card(card, answers)
}

fn choose_card(
    card: CardId,
    answers: Vec<(String, Result<CardDetail, Error>)>,
) -> Result<(String, CardDetail), Failure> {
    let mut matches = Vec::new();
    for (name, answer) in answers {
        match answer {
            Ok(detail) => matches.push((name, detail)),
            Err(Error::Rpc(e)) if e.code == code::NOT_FOUND => {}
            Err(e) => return Err(e.into()),
        }
    }
    match matches.len() {
        0 => Err(Error::Rpc(ErrorObject::new(code::NOT_FOUND, format!("no card {card}"))).into()),
        // Mutant (`mutant_cli_card_first_identity`): take the first match even when ambiguous.
        n if n == 1 || bosun_mutant::mutant!("mutant_cli_card_first_identity") => {
            Ok(matches.remove(0))
        }
        _ => {
            let names: Vec<_> = matches.iter().map(|(name, _)| name.as_str()).collect();
            Err(Failure::new(
                exit::USAGE,
                format!(
                    "{card} exists in {}. Pass --identity <name>",
                    names.join(", ")
                ),
            ))
        }
    }
}

async fn card_identity(
    client: &mut Client,
    global: &Global,
    card: CardId,
) -> Result<String, Failure> {
    match &global.identity {
        Some(name) => Ok(name.clone()),
        None => Ok(find_card(client, global, card).await?.0),
    }
}

fn new_identity(global: &Global, repo: Option<&str>) -> Result<String, Failure> {
    let mut names = identities(global, repo)?;
    match names.len() {
        0 => Err(Failure::new(
            exit::CONFIG,
            "the configuration names no identity",
        )),
        1 => Ok(names.remove(0)),
        _ => Err(Failure::new(
            exit::USAGE,
            format!(
                "choose an identity with --identity <name> ({})",
                names.join(", ")
            ),
        )),
    }
}

enum BodySource<'a> {
    File(&'a Path),
    Editor(Process),
}

impl<'a> BodySource<'a> {
    fn select(file: Option<&'a Path>) -> Result<Self, Failure> {
        if let Some(path) = file {
            return Ok(Self::File(path));
        }
        if !io::stdin().is_terminal() {
            return Err(Failure::new(
                exit::USAGE,
                "no terminal for the editor. Pass --file <path> or use --file - to read stdin",
            ));
        }
        Ok(Self::Editor(editor()?))
    }

    fn read(self, filename: &str, initial: &str) -> Result<Option<String>, Failure> {
        match self {
            Self::File(path) => read_file(path, io::stdin()).map(Some),
            Self::Editor(program) => edit_file(program, filename, initial),
        }
    }
}

fn read_file(path: &Path, mut stdin: impl Read) -> Result<String, Failure> {
    if path == Path::new("-") {
        let mut body = String::new();
        stdin
            .read_to_string(&mut body)
            .map_err(|e| Failure::new(exit::FAILED, format!("cannot read stdin: {e}")))?;
        Ok(body)
    } else {
        fs::read_to_string(path)
            .map_err(|e| Failure::new(exit::FAILED, format!("cannot read {}: {e}", path.display())))
    }
}

fn editor() -> Result<Process, Failure> {
    let setting = ["VISUAL", "EDITOR"]
        .into_iter()
        .filter_map(std::env::var_os)
        .find(|value| !value.is_empty());
    let default = if cfg!(windows) { "notepad" } else { "vi" };
    let setting = setting
        .as_deref()
        .map_or_else(|| default.into(), |s| s.to_string_lossy());
    let mut words = setting.split_whitespace();
    let program = words
        .next()
        .ok_or_else(|| Failure::new(exit::USAGE, "VISUAL or EDITOR must name an editor program"))?;
    #[allow(
        clippy::disallowed_methods,
        reason = "the CLI editor shares the terminal"
    )]
    let mut command = Process::new(program);
    command.args(words);
    Ok(command)
}

fn edit_file(
    mut program: Process,
    filename: &str,
    initial: &str,
) -> Result<Option<String>, Failure> {
    let dir = tempfile::tempdir().map_err(|e| {
        Failure::new(
            exit::FAILED,
            format!("cannot create an editor directory: {e}"),
        )
    })?;
    let path = dir.path().join(filename);
    fs::write(&path, initial).map_err(|e| {
        Failure::new(
            exit::FAILED,
            format!("cannot write {}: {e}", path.display()),
        )
    })?;
    let status = program.arg(&path).status().map_err(|e| {
        Failure::new(
            exit::FAILED,
            format!(
                "cannot run {}: {e}",
                Path::new(program.get_program()).display()
            ),
        )
    })?;
    if !status.success() {
        return Ok(None);
    }
    read_file(&path, io::empty()).map(Some)
}

fn new_body(source: BodySource<'_>, title: &str) -> Result<Option<String>, Failure> {
    let title = title.replace(['\r', '\n'], " ");
    let initial = format!("<!-- {title} -->\n\n```bosun\nverdict = \"\"\n```\n");
    // Mutant (`mutant_cli_card_empty_body_created`): send an empty body to card.new.
    Ok(source.read("card-new.md", &initial)?.filter(|body| {
        bosun_mutant::mutant!("mutant_cli_card_empty_body_created") || !body.trim().is_empty()
    }))
}

fn edit_body(
    source: BodySource<'_>,
    card: CardId,
    current: &str,
) -> Result<Option<String>, Failure> {
    let from_editor = matches!(source, BodySource::Editor(_));
    // Mutant (`mutant_cli_card_unchanged_edit_sent`): send the unmodified editor file to card.edit.
    Ok(source
        .read(&format!("card-{card}.md"), current)?
        .filter(|body| {
            bosun_mutant::mutant!("mutant_cli_card_unchanged_edit_sent")
                || !from_editor
                || body != current
        }))
}

async fn new(global: &Global, args: &NewArgs) -> Result<String, Failure> {
    let source = BodySource::select(args.file.as_deref())?;
    let identity = new_identity(global, args.repo.as_deref())?;
    let (mut client, operator) = connect_operator(global).await?;
    let Some(body) = new_body(source, &args.title)? else {
        return Ok("No body was saved. No card was created.\n".to_owned());
    };
    let result = client
        .call::<method::CardNew>(&CardNewParams {
            identity,
            operator,
            repo: args.repo.clone(),
            title: args.title.clone(),
            body,
            labels: args.labels.clone(),
            column: if args.ready { "Ready" } else { "Backlog" }.to_owned(),
            issue: args.issue.clone(),
            role: link_role(args.closes),
        })
        .await
        .map_err(placement_failure)?;
    Ok(render_placement(&result))
}

async fn edit(global: &Global, args: &EditArgs) -> Result<String, Failure> {
    let card = args.card;
    let labels = (args.no_labels || !args.labels.is_empty()).then(|| args.labels.clone());
    let has_fields = args.title.is_some() || args.repo.is_some() || labels.is_some();
    let source = if args.file.is_some() || !has_fields {
        Some(BodySource::select(args.file.as_deref())?)
    } else {
        None
    };
    let (mut client, operator) = connect_operator(global).await?;
    let (identity, current) = if matches!(source, Some(BodySource::Editor(_))) {
        let (identity, detail) = find_card(&mut client, global, card).await?;
        (identity, detail.body)
    } else {
        (
            card_identity(&mut client, global, card).await?,
            String::new(),
        )
    };
    let body = match source {
        Some(source) => {
            let Some(body) = edit_body(source, card, &current)? else {
                return Ok(format!("{card} was left unchanged.\n"));
            };
            Some(body)
        }
        None => None,
    };
    let result = client
        .call::<method::CardEdit>(&CardEditParams {
            identity,
            operator,
            card: card.0,
            title: args.title.clone(),
            body,
            labels,
            repo: args.repo.clone(),
        })
        .await?;
    let pending = if result.edit_pending {
        " (applies at the next claim)"
    } else {
        ""
    };
    Ok(format!("{}{pending}\n", CardId(result.card)))
}

async fn move_card(global: &Global, args: &MoveArgs) -> Result<String, Failure> {
    let (mut client, operator) = connect_operator(global).await?;
    let identity = card_identity(&mut client, global, args.card).await?;
    let result = client
        .call::<method::CardMove>(&CardMoveParams {
            identity,
            operator,
            card: args.card.0,
            column: args.column.clone(),
        })
        .await
        .map_err(placement_failure)?;
    Ok(render_placement(&result))
}

fn placement_failure(error: Error) -> Failure {
    let findings = match &error {
        Error::Rpc(rpc) if rpc.code == code::FAILED => rpc
            .data
            .clone()
            .and_then(|data| serde_json::from_value::<Vec<LintFinding>>(data).ok()),
        _ => None,
    };
    let mut out = String::new();
    if let Some(findings) = findings {
        render_findings(&findings, &mut out);
    }
    Failure::from(error).with_stdout(out)
}

fn render_placement(result: &CardPlacement) -> String {
    let mut out = CardId(result.card).to_string();
    if let Some(item) = &result.item {
        let _ = write!(out, " {item}");
    }
    out.push('\n');
    render_findings(&result.warnings, &mut out);
    out
}

async fn rank(global: &Global, args: &RankArgs) -> Result<String, Failure> {
    let (mut client, operator) = connect_operator(global).await?;
    let identity = card_identity(&mut client, global, args.card).await?;
    let before = if args.top {
        client
            .call::<method::CardList>(&CardListParams {
                identity: identity.clone(),
                repo: None,
                column: None,
                archived: false,
                issue: None,
            })
            .await?
            .rows()
            .first()
            .map(|row| row.card)
    } else {
        args.before.map(|card| card.0)
    };
    let result = client
        .call::<method::CardRank>(&CardRankParams {
            identity,
            operator,
            card: args.card.0,
            before,
            guard: None,
        })
        .await?;
    Ok(format!("{}\n", CardId(result.card)))
}

async fn place(global: &Global, args: &PlaceArgs) -> Result<String, Failure> {
    let (mut client, operator) = connect_operator(global).await?;
    place_on_board(&mut client, global, args, operator).await
}

async fn place_on_board(
    client: &mut Client,
    global: &Global,
    args: &PlaceArgs,
    operator: String,
) -> Result<String, Failure> {
    let (identity, detail) = match &global.identity {
        Some(name) => (name.clone(), ask_card(client, name, args.card).await?),
        None => find_card(client, global, args.card).await?,
    };
    let source = match detail.row.column.as_str() {
        "Backlog" => CardPlaceSource::Backlog,
        "Ready" => CardPlaceSource::Ready,
        "Needs you" => CardPlaceSource::NeedsYou,
        column => {
            return Err(Failure::new(
                exit::USAGE,
                format!("{} cannot be placed from {column}", args.card),
            ));
        }
    };
    let source_guard = placement_guard(detail)?;
    let target = if let Some(anchor) = args.before.or(args.after) {
        let guard = placement_guard(ask_card(client, &identity, anchor).await?)?;
        if args.after.is_some() {
            CardPlaceTarget::After {
                anchor: anchor.0,
                guard,
            }
        } else {
            CardPlaceTarget::Before {
                anchor: anchor.0,
                guard,
            }
        }
    } else if args.top {
        CardPlaceTarget::Top
    } else {
        CardPlaceTarget::Bottom
    };
    let result = client
        .call::<method::CardPlace>(&CardPlaceParams {
            identity,
            operator,
            card: args.card.0,
            source,
            source_guard,
            column: match args.column {
                PlaceColumn::Backlog => CardRankColumn::Backlog,
                PlaceColumn::Ready => CardRankColumn::Ready,
            },
            target,
        })
        .await
        .map_err(placement_failure)?;
    Ok(render_placement(&result))
}

fn placement_guard(detail: CardDetail) -> Result<String, Failure> {
    detail
        .placement_guard
        .ok_or_else(|| Failure::new(exit::FAILED, "this daemon does not support card placement"))
}

async fn comment(global: &Global, args: &CommentArgs) -> Result<String, Failure> {
    let source = if args.message.is_none() {
        Some(BodySource::select(args.file.as_deref())?)
    } else {
        None
    };
    let card = args.card;
    let (mut client, operator) = connect_operator(global).await?;
    let identity = card_identity(&mut client, global, card).await?;
    let body = match source {
        Some(source) => edit_body(source, card, "")?,
        None => args.message.clone(),
    };
    let Some(body) = body else {
        return Ok(format!("No comment was saved for {card}.\n"));
    };
    let result = client
        .call::<method::CardComment>(&CardCommentParams {
            identity,
            operator,
            card: card.0,
            body,
        })
        .await?;
    Ok(format!("{}\n", CardId(result.card)))
}

async fn close(global: &Global, args: &CloseArgs) -> Result<String, Failure> {
    let (mut client, operator) = connect_operator(global).await?;
    let identity = card_identity(&mut client, global, args.card).await?;
    let result = client
        .call::<method::CardClose>(&CardCloseParams {
            identity,
            operator,
            card: args.card.0,
            closed: !args.reopen,
        })
        .await?;
    Ok(format!("{}\n", CardId(result.card)))
}

async fn archive(global: &Global, args: &ArchiveArgs) -> Result<String, Failure> {
    let (mut client, operator) = connect_operator(global).await?;
    let identity = card_identity(&mut client, global, args.card).await?;
    let result = client
        .call::<method::CardArchive>(&CardArchiveParams {
            identity,
            operator,
            card: args.card.0,
            archived: !args.restore,
        })
        .await?;
    Ok(format!("{}\n", CardId(result.card)))
}

async fn show(global: &Global, args: &IdArgs) -> Result<String, Failure> {
    let mut client = connect(global).await?;
    let (_, detail) = find_card(&mut client, global, args.card).await?;
    Ok(match global.format {
        Format::Json => json(&detail),
        format => render_show(&detail, format),
    })
}

async fn link(global: &Global, args: &LinkArgs) -> Result<String, Failure> {
    let (mut client, operator) = connect_operator(global).await?;
    let identity = card_identity(&mut client, global, args.card).await?;
    let result = client
        .call::<method::CardLink>(&CardLinkParams {
            identity,
            operator,
            card: args.card.0,
            issue: args.issue.clone(),
            role: link_role(args.closes),
        })
        .await?;
    Ok(format!("{}\n", CardId(result.card)))
}

async fn unlink(global: &Global, args: &IdArgs) -> Result<String, Failure> {
    let (mut client, operator) = connect_operator(global).await?;
    let identity = card_identity(&mut client, global, args.card).await?;
    let result = client
        .call::<method::CardUnlink>(&CardUnlinkParams {
            identity,
            operator,
            card: args.card.0,
        })
        .await?;
    Ok(format!("{}\n", CardId(result.card)))
}

async fn sync(global: &Global, args: &SyncArgs) -> Result<String, Failure> {
    let (mut client, operator) = connect_operator(global).await?;
    let identity = match args.card {
        Some(card) => card_identity(&mut client, global, card).await?,
        None => new_identity(global, None)?,
    };
    let result = client
        .call::<method::CardSync>(&CardSyncParams {
            identity,
            operator,
            card: args.card.map(|card| card.0),
        })
        .await?;
    if global.format == Format::Json {
        return Ok(json(&result));
    }
    let mut out = String::new();
    for entry in result.issues {
        let status = match entry.status {
            CardSyncStatus::Unchanged => "unchanged",
            CardSyncStatus::Updated => "updated",
            CardSyncStatus::NowClosed => "now closed",
            CardSyncStatus::Failed => "failed",
        };
        let _ = write!(out, "{}  {status}", entry.issue);
        if let Some(reason) = entry.reason {
            let _ = write!(out, " ({reason})");
        }
        out.push('\n');
    }
    if result.rate_limited {
        out.push_str("Sync stopped at the GitHub rate limit.\n");
    }
    Ok(out)
}

fn render_show(detail: &CardDetail, format: Format) -> String {
    let row = &detail.row;
    let (title, field, section, entry) = if format == Format::Md {
        ("# ", "- ", "## ", "### ")
    } else {
        ("", "", "", "")
    };
    let repo = row.repo.as_deref().unwrap_or("inbox");
    let state = detail.state.as_deref().unwrap_or("-");
    let blockers: Vec<_> = detail
        .blocked_by
        .iter()
        .map(|&n| CardId(n).to_string())
        .collect();
    let mut out = format!(
        "{title}{} {}\n\n{field}Repository: {repo}\n{field}Column: {}\n\
         {field}Labels: {}\n{field}Item state: {state}\n{field}Blocked-by: {}\n",
        CardId(row.card),
        row.title,
        row.column,
        row.labels.join(", "),
        blockers.join(", "),
    );
    if let Some(source) = &detail.migrated_from {
        let _ = writeln!(out, "{field}Migrated from: {source}");
    }
    if let Some(link) = &detail.link {
        let role = match link.role {
            CardLinkRole::Refs => "refs",
            CardLinkRole::Closes => "closes",
        };
        let body = if link.body_off_allowlist {
            "off allowlist"
        } else {
            "on allowlist"
        };
        let _ = writeln!(
            out,
            "\n{section}Linked issue\n\n{field}{role} {}\n{field}Title: {}\n\
             {field}State: {}\n{field}Updated: {}\n{field}Fetched: {}\n\
             {field}Body: {body}\n{field}Comments off allowlist: {}\n{field}Comments cut: {}",
            link.issue,
            link.title,
            link.state,
            link.updated_at,
            crate::time::format(link.fetched_ms),
            link.comments_off_allowlist,
            link.comments_cut,
        );
        if link.state == "closed" && matches!(row.column.as_str(), "Backlog" | "Ready") {
            let _ = writeln!(out, "{field}held: the linked issue is closed");
        }
    }
    let _ = writeln!(
        out,
        "\n{section}Body\n\n{}",
        detail.body.trim_end_matches('\n')
    );
    let _ = writeln!(out, "\n{section}Journal");
    for comment in &detail.journal {
        let time = crate::time::format(comment.created_ms);
        let _ = writeln!(
            out,
            "\n{entry}{time} {}\n\n{}",
            comment.author, comment.body
        );
    }
    let _ = writeln!(out, "\n{section}Daemon comments");
    for comment in &detail.daemon_comments {
        let _ = writeln!(out, "\n{entry}{}\n\n{}", comment.key, comment.body);
    }
    let _ = writeln!(out, "\n{section}History\n");
    for event in &detail.history {
        let time = crate::time::format(event.at_ms);
        let _ = writeln!(out, "{field}{time} {} {}", event.actor, event.kind);
    }
    out
}

async fn list(global: &Global, args: &ListArgs) -> Result<String, Failure> {
    let names = identities(global, args.repo.as_deref())?;
    let mut client = connect(global).await?;
    let mut sections = Vec::new();
    for identity in &names {
        let result = client
            .call::<method::CardList>(&CardListParams {
                identity: identity.clone(),
                repo: args.repo.clone(),
                column: args.column.clone(),
                archived: args.archived,
                issue: args.issue.clone(),
            })
            .await?;
        sections.push(Section::of(identity, &result, |result, out| {
            if names.len() > 1 {
                if global.format == Format::Md {
                    let _ = writeln!(out, "## {identity}\n");
                } else {
                    out.push_str(&crate::render::header(identity));
                }
            }
            render_list(result.rows(), global.format, out);
            if let CardList::Issue { done, total, .. } = result {
                let _ = writeln!(out, "{done} of {total} cards Done");
            }
        })?);
    }
    if global.format == Format::Json
        && let [section] = sections.as_slice()
    {
        return Ok(json(&section.json));
    }
    Ok(output(global, sections))
}

fn render_list(rows: &[CardListRow], format: Format, out: &mut String) {
    let prefix = if format == Format::Md { "- " } else { "" };
    for row in rows {
        let _ = write!(
            out,
            "{prefix}{}  {}  {}  {}",
            CardId(row.card),
            row.column,
            row.repo.as_deref().unwrap_or("inbox"),
            row.title.replace(['\r', '\n'], " "),
        );
        if let Some(issue) = &row.issue {
            let _ = write!(out, "  {issue}");
        }
        out.push('\n');
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use bosun_api::{CardDaemonComment, CardHistoryEntry, CardJournalEntry};
    use bosun_client::framing;
    use clap::{CommandFactory as _, Parser as _};
    use serde_json::{Value, json};
    use tokio::io::BufReader;

    use super::*;
    use crate::Cli;

    #[tokio::test]
    async fn card_place_sends_the_observed_source_and_anchor_to_the_local_daemon() {
        let (client_stream, server_stream) = tokio::io::duplex(4096);
        let cli = Cli::try_parse_from([
            "bosun",
            "card",
            "place",
            "C-12",
            "Ready",
            "--after",
            "C-13",
            "--identity",
            "team",
        ])
        .unwrap();
        let crate::Command::Card(CardCommand::Place(args)) = &cli.command else {
            panic!("expected card place");
        };
        let operator = "bosun-operator-synthetic";
        let command = async {
            let mut client = Client::over(Box::new(client_stream)).await.unwrap();
            place_on_board(&mut client, &cli.global, args, operator.to_owned()).await
        };
        let server = async {
            let (read, mut write) = tokio::io::split(server_stream);
            let mut read = BufReader::new(read);
            let mut source = detail();
            source.row.column = "Backlog".to_owned();
            source.placement_guard = Some("source-at-read".to_owned());
            let mut anchor = detail();
            anchor.row.card = 13;
            anchor.placement_guard = Some("anchor-at-read".to_owned());
            for (method, params, result) in [
                (
                    "hello",
                    json!({}),
                    json!({"api_version": bosun_api::API_VERSION, "daemon_version": "test", "pid": 1}),
                ),
                (
                    "card.show",
                    json!({"identity": "team", "card": 12}),
                    json!(source),
                ),
                (
                    "card.show",
                    json!({"identity": "team", "card": 13}),
                    json!(anchor),
                ),
                (
                    "card.place",
                    json!({
                        "identity": "team", "operator": operator, "card": 12,
                        "source": "Backlog", "source_guard": "source-at-read", "column": "Ready",
                        "target": {"type": "after", "anchor": 13, "guard": "anchor-at-read"},
                    }),
                    json!({"card": 12, "item": "demo#12", "warnings": []}),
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
        let (output, ()) = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            tokio::join!(command, server)
        })
        .await
        .unwrap();
        assert_eq!(output.unwrap(), "C-12 demo#12\n");
    }

    #[test]
    fn an_issue_is_read_as_a_url_or_a_short_reference() {
        for issue in [
            "https://github.example/synthetic-owner/synthetic-repo/issues/7",
            "synthetic-owner/synthetic-repo#7",
        ] {
            let cli = Cli::try_parse_from([
                "bosun", "card", "new", "--title", "A card", "--issue", issue, "--closes",
            ])
            .unwrap();
            let crate::Command::Card(CardCommand::New(args)) = cli.command else {
                panic!("expected card new");
            };
            assert_eq!(args.issue.as_deref(), Some(issue));
            assert!(args.closes);
            assert_eq!(IssueLocator::parse(issue).unwrap().number, 7);
            let cli = Cli::try_parse_from(["bosun", "card", "list", "--issue", issue]).unwrap();
            let crate::Command::Card(CardCommand::List(args)) = cli.command else {
                panic!("expected card list");
            };
            assert_eq!(args.issue.as_deref(), Some(issue));
        }
        for invalid in [
            "http://github.example/synthetic-owner/synthetic-repo/issues/7",
            "https://github.example/synthetic-owner/synthetic-repo/pull/7",
            "https://github.example/synthetic-owner/synthetic-repo/issues/7#comment",
            "https://someone@github.example/synthetic-owner/synthetic-repo/issues/7",
            "synthetic-owner/synthetic-repo#0",
            "synthetic-owner/synthetic-repo#2147483648",
        ] {
            assert!(issue_reference(invalid).is_err(), "{invalid}");
        }
    }

    #[test]
    fn link_and_sync_parse() {
        let cli = Cli::try_parse_from([
            "bosun",
            "card",
            "link",
            "C-12",
            "synthetic-owner/synthetic-repo#7",
            "--closes",
        ])
        .unwrap();
        let crate::Command::Card(CardCommand::Link(args)) = cli.command else {
            panic!("expected card link");
        };
        assert_eq!(args.card, CardId(12));
        assert_eq!(args.issue, "synthetic-owner/synthetic-repo#7");
        assert_eq!(link_role(args.closes), CardLinkRole::Closes);
        let cli = Cli::try_parse_from(["bosun", "card", "unlink", "C-12"]).unwrap();
        assert!(matches!(
            cli.command,
            crate::Command::Card(CardCommand::Unlink(IdArgs { card: CardId(12) }))
        ));
        for (arg, expected) in [(Some("C-12"), Some(CardId(12))), (None, None)] {
            let cli =
                Cli::try_parse_from(["bosun", "card", "sync"].into_iter().chain(arg)).unwrap();
            let crate::Command::Card(CardCommand::Sync(args)) = cli.command else {
                panic!("expected card sync");
            };
            assert_eq!(args.card, expected);
        }
    }

    #[test]
    fn export_refuses_a_directory_that_holds_cards() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("backup");
        let lock = export_directory(&dir).unwrap();
        assert!(dir.is_dir());
        assert!(export_directory(&dir).is_err());
        write_backup_file(
            &dir,
            &CardBackupFile {
                name: "C-1.md".into(),
                text: "A body.\r\n+++".into(),
            },
        )
        .unwrap();
        drop(lock);
        let error = export_directory(&dir).unwrap_err();
        assert_eq!(error.code, exit::USAGE);
        assert!(error.message.contains("C-1.md"));
        assert_eq!(fs::read(dir.join("C-1.md")).unwrap(), b"A body.\r\n+++");
        assert_eq!(fs::read_dir(dir).unwrap().count(), 1);
    }

    #[test]
    fn restore_reads_only_card_files() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        fs::write(dir.join("C-4.md"), "Two\r\nlines.").unwrap();
        fs::write(dir.join("C-2.md"), "A draft.").unwrap();
        fs::write(dir.join("notes.md"), [0xff]).unwrap();
        fs::write(dir.join("C-5.md.tmp"), [0xff]).unwrap();
        fs::create_dir(dir.join("C-6.md")).unwrap();

        let (files, ignored) = read_backup(dir).unwrap();
        assert_eq!(ignored, 2);
        assert_eq!(
            files,
            [
                CardBackupFile {
                    name: "C-2.md".into(),
                    text: "A draft.".into()
                },
                CardBackupFile {
                    name: "C-4.md".into(),
                    text: "Two\r\nlines.".into()
                },
            ]
        );
    }

    #[test]
    fn migrate_parses_and_prints_the_next_steps() {
        let parse = |flags: &[&str]| {
            let cli = Cli::try_parse_from(
                ["bosun", "card", "migrate", "demo"]
                    .into_iter()
                    .chain(flags.iter().copied()),
            )
            .unwrap();
            let crate::Command::Card(CardCommand::Migrate(args)) = cli.command else {
                panic!("expected card migrate");
            };
            args
        };
        let report = CardMigration {
            columns: [("Ready".to_owned(), 2)].into(),
            skipped: 1,
            dropped_claim_markers: 1,
            highest_id: Some(12),
            drafts_left_behind: Some(3),
            renumbered: BTreeMap::from([(12, 20)]),
            dangling_blocked_by: BTreeMap::from([(12, vec![13])]),
            unparsed_contracts: vec![2],
        };
        let dry = parse(&["--file", "legacy-board.toml", "--dry-run"]);
        assert_eq!(dry.repo, "demo");
        assert_eq!(dry.file.as_deref(), Some("legacy-board.toml"));
        assert!(dry.dry_run);
        let preview = render_migration(&report, &dry);
        assert!(preview.contains("Would copy 2 cards"));
        assert!(!preview.contains("bosun resume"));
        let real = parse(&[]);
        assert!(real.file.is_none());
        assert!(!real.dry_run);
        let output = render_migration(&report, &real);
        for expected in [
            "Copied 2 cards",
            "Ready: 2",
            "Already copied: 1",
            "Dropped claim markers: 1",
            "Highest source id: C-12",
            "Unnumbered drafts staying on the old board: 3",
            "demo#12 -> C-20",
            "Dangling blocked-by on demo#12: C-13",
            "Could not parse the contract on demo#2",
            "repo.demo.queue = { kind = \"board\" }",
            "restart bosund",
            "bosun queue --repo demo",
            "bosun resume --repo demo",
        ] {
            assert!(output.contains(expected), "{output}");
        }
    }

    #[test]
    fn migrate_reads_renumber() {
        let cli = Cli::try_parse_from(["bosun", "card", "migrate", "demo", "--renumber"]).unwrap();
        let crate::Command::Card(CardCommand::Migrate(args)) = cli.command else {
            panic!("expected card migrate");
        };
        assert!(args.renumber);
    }

    #[test]
    fn a_card_id_is_read_in_three_spellings() {
        for spelling in ["C-12", "c-12", "12"] {
            let card: CardId = spelling.parse().unwrap();
            assert_eq!(card, CardId(12));
            assert_eq!(card.to_string(), "C-12");
        }
    }

    #[test]
    fn anything_else_is_refused() {
        for bad in [
            "",
            "C-",
            "C12",
            "D-12",
            "C--12",
            "C-+12",
            "+12",
            "-12",
            "#12",
            "１２",
            " 12",
            "12 ",
            "C-1.2",
            "demo#12",
            "18446744073709551616",
        ] {
            assert!(bad.parse::<CardId>().is_err(), "{bad:?}");
        }
    }

    #[test]
    fn the_subcommands_parse() {
        let parse = |args: &str| {
            Cli::try_parse_from(["bosun", "card"].into_iter().chain(args.split_whitespace()))
        };
        let command = Cli::command();
        let card = command.find_subcommand("card").unwrap();
        assert!(card.find_subcommand("place").is_some());
        for command in [
            "new --repo demo --title Work --label a --label b --ready --file -",
            "edit C-12",
            "edit C-12 --title Work --no-labels --repo demo --file -",
            "move c-12 Ready",
            "rank 12 --before c-13",
            "rank 12 --top",
            "rank 12 --bottom",
            "place C-12 Ready --before C-13",
            "place C-12 ready --after C-13",
            "place C-12 backlog --top",
            "place C-12 backlog --bottom",
            "comment C-12 -m Updated",
            "comment C-12 --file -",
            "comment C-12",
            "close C-12 --reopen",
            "archive C-12 --restore",
            "show C-12 --format md",
            "list --repo demo --column Ready --archived --format md",
        ] {
            let cli = parse(&format!("{command} --identity team")).unwrap();
            assert_eq!(cli.global.identity.as_deref(), Some("team"), "{command}");
            assert!(crate::check_report_args(&cli, 0).is_ok(), "{command}");
        }
        for bad in [
            "show demo#12",
            "place C-12 Ready",
            "place C-12 Ready --before C-13 --bottom",
            "place C-12 Done --top",
            "new --file -",
            "edit C-12 --label a --no-labels",
            "comment 12 --file - -m conflict",
            "rank 12",
            "rank 12 --top --bottom",
            "rank 12 --before 13 --top",
            "rank 12 --before 13 --bottom",
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_body_comes_from_a_file_or_stdin() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("body.md");
        let body = "Keep the contract.\n\n```bosun\nblocked-by = [\"C-3\"]\n```\n";
        fs::write(&path, body).unwrap();
        assert_eq!(read_file(&path, &b"unused stdin"[..]).unwrap(), body);
        assert_eq!(read_file(Path::new("-"), body.as_bytes()).unwrap(), body);
    }

    fn stand_in(dir: &Path, shell: &str, batch: &str) -> BodySource<'static> {
        let program = if cfg!(windows) {
            let path = dir.join("editor.cmd");
            fs::write(&path, batch.replace('\n', "\r\n")).unwrap();
            let mut command = Process::new("cmd.exe");
            command.args(["/D", "/C", "call"]).arg(path);
            command
        } else {
            let path = dir.join("editor.sh");
            fs::write(&path, shell).unwrap();
            let mut command = Process::new("sh");
            command.arg(path);
            command
        };
        BodySource::Editor(program)
    }

    #[test]
    fn the_editor_gets_the_current_body_and_its_result_is_the_new_one() {
        let dir = tempfile::tempdir().unwrap();
        let source = stand_in(
            dir.path(),
            concat!(
                "set -e\n",
                "test \"${1##*/}\" = card-C-12.md\n",
                "test \"$(cat \"$1\")\" = 'Current body'\n",
                "printf '%s' 'New body' > \"$1\"\n",
            ),
            concat!(
                "@echo off\n",
                "if not \"%~nx1\"==\"card-C-12.md\" exit /b 8\n",
                "set /p body=<\"%~1\"\n",
                "if not \"%body%\"==\"Current body\" exit /b 9\n",
                ">\"%~1\" <nul set /p \"=New body\"\n",
                "exit /b 0\n",
            ),
        );
        assert_eq!(
            edit_body(source, CardId(12), "Current body\n")
                .unwrap()
                .as_deref(),
            Some("New body")
        );
    }

    #[test]
    fn an_unchanged_or_failed_edit_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let unchanged = stand_in(dir.path(), "exit 0\n", "@exit /b 0\n");
        assert_eq!(
            edit_body(unchanged, CardId(12), "Current body").unwrap(),
            None
        );

        let failed = stand_in(
            dir.path(),
            "printf '%s' 'Discard this' > \"$1\"\nexit 1\n",
            "@echo off\n> \"%~1\" echo Discard this\nexit /b 1\n",
        );
        assert_eq!(edit_body(failed, CardId(12), "Current body").unwrap(), None);
    }

    #[test]
    fn an_empty_new_body_creates_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let empty = stand_in(dir.path(), ": > \"$1\"\n", "@type nul > \"%~1\"\n");
        assert_eq!(new_body(empty, "First card").unwrap(), None);

        let template = stand_in(
            dir.path(),
            "test \"${1##*/}\" = card-new.md\n",
            "@if not \"%~nx1\"==\"card-new.md\" exit /b 8\n@exit /b 0\n",
        );
        let body = new_body(template, "First card").unwrap().unwrap();
        assert_eq!(
            body,
            "<!-- First card -->\n\n```bosun\nverdict = \"\"\n```\n"
        );
    }

    fn detail() -> CardDetail {
        CardDetail {
            row: CardListRow {
                card: 12,
                repo: Some("demo".to_owned()),
                title: "First card".to_owned(),
                column: "Ready".to_owned(),
                labels: vec!["urgent".to_owned()],
                rank: 1,
                issue: None,
            },
            body: "The body of the card.\n".to_owned(),
            link: None,
            item: Some("demo#12".to_owned()),
            state: Some("waiting".to_owned()),
            run: None,
            note: None,
            origin: "user".to_owned(),
            origin_key: None,
            migrated_from: None,
            revision: 1,
            placement_guard: None,
            created_ms: 0,
            updated_ms: 1,
            closed_ms: None,
            archived_ms: None,
            journal: vec![CardJournalEntry {
                id: 1,
                author: "operator".to_owned(),
                body: "A journal entry.".to_owned(),
                created_ms: 1,
                updated_ms: 1,
            }],
            daemon_comments: vec![CardDaemonComment {
                key: "sticky-report".to_owned(),
                body: "A daemon report.".to_owned(),
            }],
            history: vec![CardHistoryEntry {
                id: 1,
                kind: "created".to_owned(),
                actor: "user".to_owned(),
                detail_json: "{}".to_owned(),
                at_ms: 0,
            }],
            blocked_by: vec![3, 9],
        }
    }

    #[test]
    fn show_renders_the_journal_the_history_and_the_blockers() {
        let detail = CardDetail {
            migrated_from: Some("demo#5".to_owned()),
            ..detail()
        };
        for format in [Format::Text, Format::Md] {
            let shown = render_show(&detail, format);
            for text in [
                "C-12 First card",
                "Repository: demo",
                "Column: Ready",
                "Labels: urgent",
                "Item state: waiting",
                "Blocked-by: C-3, C-9",
                "Migrated from: demo#5",
                "The body of the card.",
                "Journal",
                "operator\n\nA journal entry.",
                "sticky-report\n\nA daemon report.",
                "History",
                "1970-01-01T00:00:00Z user created",
            ] {
                assert!(shown.contains(text), "{text:?} missing from {shown:?}");
            }
        }
        let md = render_show(&detail, Format::Md);
        assert!(md.starts_with("# C-12 First card\n"));
        assert!(md.contains("\n## Journal\n"));
        assert!(md.contains("\n### sticky-report\n"));
        assert!(md.contains("\n## History\n"));
    }

    #[test]
    fn show_reports_the_hold_for_a_closed_linked_issue() {
        let mut detail = detail();
        detail.link = Some(bosun_api::CardLinkDetail {
            role: CardLinkRole::Refs,
            issue: "https://github.com/synthetic-owner/upstream/issues/42".into(),
            title: "Keep an audit trail".into(),
            state: "closed".into(),
            updated_at: "2030-01-01T00:00:00Z".into(),
            fetched_ms: 0,
            body_off_allowlist: false,
            comments_off_allowlist: 0,
            comments_cut: 0,
        });
        let hold = "held: the linked issue is closed";
        for (column, state, held) in [
            ("Backlog", "closed", true),
            ("Ready", "closed", true),
            ("In progress", "closed", false),
            ("Ready", "open", false),
        ] {
            detail.row.column = column.into();
            detail.link.as_mut().unwrap().state = state.into();
            for format in [Format::Text, Format::Md] {
                let shown = render_show(&detail, format);
                assert_eq!(shown.contains(hold), held, "{shown}");
            }
        }
    }

    #[test]
    fn a_refused_move_prints_its_findings() {
        let error = Error::Rpc(ErrorObject {
            code: code::FAILED,
            message: "the card failed static lint".to_owned(),
            data: Some(serde_json::json!([
                {"severity": "error", "message": "a verdict is required"},
                {"severity": "warning", "message": "check the scope"},
            ])),
        });
        let failure = placement_failure(error);
        assert_eq!(failure.code, exit::FAILED);
        assert!(failure.message.contains("static lint"));
        assert_eq!(
            failure.stdout,
            "  error: a verdict is required\n  warning: check the scope\n"
        );
    }

    #[test]
    fn a_card_in_two_identities_asks_for_the_identity() {
        let card = CardId(12);
        let missing = || {
            Err(Error::Rpc(ErrorObject::new(
                code::NOT_FOUND,
                "no card C-12",
            )))
        };
        let failure = choose_card(
            card,
            vec![
                ("alpha".to_owned(), Ok(detail())),
                ("beta".to_owned(), missing()),
                ("gamma".to_owned(), Ok(detail())),
            ],
        )
        .unwrap_err();
        assert_eq!(failure.code, exit::USAGE);
        assert!(failure.message.contains("C-12 exists in alpha, gamma"));
        assert!(failure.message.contains("--identity"));

        let (name, _) = choose_card(
            card,
            vec![
                ("alpha".to_owned(), missing()),
                ("gamma".to_owned(), Ok(detail())),
            ],
        )
        .unwrap();
        assert_eq!(name, "gamma");

        let failure = choose_card(card, vec![("alpha".to_owned(), missing())]).unwrap_err();
        assert_eq!(failure.code, exit::FAILED);
        assert!(failure.message.contains("no card C-12"));
    }
}
