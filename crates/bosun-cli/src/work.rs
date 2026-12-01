//! The loop's commands (#4, #70): `status`, `queue`, `item`, `lint`, `explain` and `session tail`.
//!
//! - `status` and `queue` ask each identity (`--identity`, else every identity of the
//!   configuration) and show each in a section of its own (`status.overview`, `queue.get`).
//! - `item <id>`, `lint <card>`, `explain <card>` and `session tail <id>` name one item. The
//!   identity is the one that owns the repository (`--identity`, else the configuration's).
//! - `lint` and `explain` go through the daemon (`queue.lint` and `queue.explain`): the board,
//!   the checkout and the verdict shell are the daemon's. A card that fails exits 1, with its
//!   findings on stdout. `explain` also prints the settings of a new claim and their sources.
//! - `session tail` subscribes to the identity's events with the live tail of the item
//!   (`events.subscribe`), then asks which session to follow (`session.get`), so no line
//!   printed after the answer is missed; it ends when that session ends.

use std::fmt::Write as _;
use std::io::Write as _;

use bosun_api::rpc::code;
use bosun_api::{
    EventBody, EventFilter, ExplainResult, IdentityParams, ItemDetail, ItemParams, Items,
    LintFinding, LintParams, Overview, QueueParams, QueueView, ReportParams, SessionInfo,
    SessionParams, Tail, TokenSums, WaitingFor, method,
};
use bosun_client::{Client, Delivery, Error, Subscription};
use clap::{Args, Subcommand};

use crate::control::endpoint;
use crate::time;
use crate::{Failure, Format, Global, Section, connect, exit, identities, output};

#[derive(Debug, Args)]
pub(crate) struct QueueArgs {
    /// Only this repository (its name in the configuration); every repository otherwise.
    #[arg(long, value_name = "NAME")]
    repo: Option<String>,
}

#[derive(Debug, Args)]
pub(crate) struct ItemArgs {
    /// The item: `<repo>#<card>`, as `bosun queue` lists it.
    #[arg(value_name = "ITEM")]
    item: String,
}

#[derive(Debug, Args)]
pub(crate) struct LintArgs {
    /// The card: `<repo>#<card>`, or its number with --repo.
    #[arg(value_name = "CARD")]
    card: String,
    /// The repository of a card given by number.
    #[arg(long, value_name = "NAME")]
    repo: Option<String>,
}

#[derive(Debug, Subcommand)]
pub(crate) enum SessionCommand {
    /// Follows a running session's output until it ends.
    #[command(after_help = crate::EXIT_CODES)]
    Tail(TailArgs),
}

#[derive(Debug, Args)]
pub(crate) struct TailArgs {
    /// An item (`<repo>#<card>`: its latest session) or a provider session id.
    #[arg(value_name = "ID")]
    id: String,
}

/// The repository and card of an item id `<repo>#<card>`.
pub(crate) fn split_item(item: &str) -> Option<(&str, u64)> {
    let (repo, card) = item.rsplit_once('#')?;
    let card = card.parse().ok()?;
    (!repo.is_empty()).then_some((repo, card))
}

fn usage_item(item: &str) -> Failure {
    Failure::new(
        exit::USAGE,
        format!("{item:?} is not an item: an item is `<repo>#<card>`, as `bosun queue` lists it"),
    )
}

/// The one identity that owns the repository of `item`.
fn owner(global: &Global, repo: &str) -> Result<String, Failure> {
    identities(global, Some(repo))?
        .into_iter()
        .next()
        .ok_or_else(|| Failure::new(exit::CONFIG, "the configuration names no identity"))
}

pub(crate) fn json<T: serde::Serialize>(value: &T) -> String {
    let mut text = serde_json::to_string_pretty(value).unwrap_or_default();
    text.push('\n');
    text
}

fn ago(now_ms: i64, then_ms: i64) -> String {
    let s = (now_ms - then_ms).max(0) / 1000;
    match s {
        0..60 => format!("{s}s"),
        60..3600 => format!("{}m{}s", s / 60, s % 60),
        _ => format!("{}h{}m", s / 3600, s % 3600 / 60),
    }
}

/// `status`.
pub(crate) async fn status(global: &Global) -> Result<String, Failure> {
    let names = identities(global, None)?;
    let mut client = connect(global).await?;
    let mut sections = Vec::new();
    for name in names {
        let overview = client
            .call::<method::StatusOverview>(&IdentityParams { identity: name })
            .await?;
        sections.push(Section::of(
            &overview.identity.clone(),
            &overview,
            render_status,
        )?);
    }
    Ok(output(global, sections))
}

/// The identity's accounts with their window limits (#10).
fn render_accounts(accounts: &[bosun_api::AccountLimit], now_ms: i64, out: &mut String) {
    for account in accounts {
        if bosun_mutant::mutant!("mutant_cli_status_window_unshown") {
            // Mutant (`mutant_cli_status_window_unshown`): no account line is printed.
            break;
        }
        match account.held_until_ms {
            Some(until) => {
                let _ = writeln!(
                    out,
                    "account {}: the window limit holds every repository until {}",
                    account.provider,
                    time::format(until)
                );
            }
            None => {
                let _ = writeln!(out, "account {}: not held", account.provider);
            }
        }
        // Mutant (`mutant_cli_status_reserve_unshown`): no reserve line is printed.
        if let Some(r) = &account.reserve
            && !bosun_mutant::mutant!("mutant_cli_status_reserve_unshown")
        {
            render_reserve(r, &account.provider, now_ms, out);
        }
        for w in &account.windows {
            let _ = writeln!(
                out,
                "  window {} ({}): at its limit since {}, resets {}",
                w.kind,
                w.source,
                time::format(w.start_ms),
                time::format(w.reset_ms)
            );
        }
    }
}

/// An account's reserve (#10): its share and the reported or learned use of its window.
fn render_reserve(r: &bosun_api::ReserveView, provider: &str, now_ms: i64, out: &mut String) {
    if let Some(reported) = &r.reported {
        let age = now_ms.saturating_sub(reported.observed_ms).max(0) / 60_000;
        let reset = reported.reset_ms.map_or_else(
            || "reset unknown".to_owned(),
            |reset| format!("resets {}", time::format(reset)),
        );
        let runs = match (r.held, reported.reset_ms) {
            (true, Some(_)) => "runs wait until it resets",
            (true, None) => "runs wait until it frees",
            (false, _) => "runs go on",
        };
        let _ = writeln!(
            out,
            "  reserve {}% of the {}m window: {:.2}% used as {provider} reported {age} min ago \
             (runs stop at {}%), {reset}; {runs}",
            r.share_pct, reported.window_minutes, reported.used_pct, reported.limit_pct,
        );
        return;
    }
    if provider == "codex" {
        let _ = writeln!(
            out,
            "  reserve {}%: codex has reported no window yet; nothing is held",
            r.share_pct
        );
        return;
    }
    match (&r.kind, r.size_eqv) {
        (Some(kind), Some(size)) => {
            let _ = writeln!(
                out,
                "  reserve {}% of the {kind} window: {} of {} eqv used by every session (size {} \
                 eqv, learned); {}",
                r.share_pct,
                r.used_eqv.0,
                r.limit_eqv.0,
                size.0,
                if r.held {
                    "runs wait until it frees"
                } else {
                    "runs go on"
                }
            );
        }
        _ => {
            let _ = writeln!(
                out,
                "  reserve {}%: the window's size is not learned yet; the daily cap is the limit",
                r.share_pct
            );
        }
    }
}

fn render_status(o: &Overview, out: &mut String) {
    out.push_str(&crate::render::header(&o.identity));
    let _ = writeln!(
        out,
        "daemon {} since {}",
        o.daemon_version,
        time::format(o.started_ms)
    );
    if o.killed {
        let _ = writeln!(out, "the kill switch is thrown");
    }
    if o.paused {
        let _ = writeln!(out, "every repository is paused by hand");
    }
    if let Some(until) = o.daily_cap_until_ms {
        let _ = writeln!(
            out,
            "the daily cap holds the queue until {}",
            time::format(until)
        );
    }
    render_accounts(&o.accounts, o.now_ms, out);
    // The identity's session slots (#10).
    // Mutant (`mutant_cli_status_slots_unshown`): the line is not printed.
    if let Some(slots) = &o.sessions
        && !bosun_mutant::mutant!("mutant_cli_status_slots_unshown")
    {
        let _ = writeln!(out, "sessions: {} of {} in use", slots.held, slots.limit);
    }
    for repo in &o.repos {
        let hold = repo
            .hold
            .as_deref()
            .map_or_else(String::new, |h| format!(", hold {h}"));
        // Why the fast-death breaker paused it (#7).
        let tripped = repo
            .tripped
            .as_deref()
            .map_or_else(String::new, |why| format!(": {why}"));
        let priority = if repo.priority == 0 {
            String::new()
        } else {
            format!(" (priority {})", repo.priority)
        };
        let slot = if repo.slot.as_deref() == Some("waiting") {
            ", waits for a session slot"
        } else {
            ""
        };
        let _ = writeln!(
            out,
            "repo {}{priority}: {}{hold}{tripped}{slot}",
            repo.repo, repo.state
        );
        if let Some(item) = &repo.current {
            let detail = remark(item.detail.as_deref(), &item.waiting);
            let _ = writeln!(
                out,
                "  {} {}{detail}, attempt {}, {} in state",
                item.item,
                item.state,
                item.attempt,
                ago(o.now_ms, item.since_ms)
            );
        }
        if let Some(v) = &repo.last_verdict {
            let _ = writeln!(
                out,
                "  last verdict: {} attempt {} run {}: {}, {}",
                v.item,
                v.attempt,
                v.run,
                v.result,
                time::format(v.ended_ms)
            );
        }
        // The Ready cards waiting on an open blocker (#5) or a failing probe (#205).
        for w in &repo.waiting {
            let on: Vec<String> = (!w.blockers.is_empty())
                .then(|| blockers(&w.blockers))
                .into_iter()
                .chain(
                    unhealthy(&w.unhealthy)
                        .into_iter()
                        .map(|(resource, why)| format!("{resource} ({why})")),
                )
                .collect();
            let _ = writeln!(out, "  waiting: {} on {}", w.item, on.join(", "));
        }
    }
}

/// Each resource whose probe fails, with `probe failing since <time>: <detail>`.
fn unhealthy(list: &[bosun_api::UnhealthyResource]) -> Vec<(&str, String)> {
    if bosun_mutant::mutant!("mutant_cli_probe_wait_unprinted") {
        // Mutant (`mutant_cli_probe_wait_unprinted`): the failing probes are not printed.
        return Vec::new();
    }
    list.iter()
        .map(|u| {
            let why = format!(
                "probe failing since {}: {}",
                time::format(u.since_ms),
                u.detail
            );
            (u.resource.as_str(), why)
        })
        .collect()
}

/// Open blockers as `demo#1 (needs_you), demo#3`: each with its state when the store has one.
fn blockers(list: &[bosun_api::OpenBlocker]) -> String {
    list.iter()
        .map(|b| match &b.state {
            Some(state) => format!("{} ({state})", b.item),
            None => b.item.clone(),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// `queue [--repo]`.
pub(crate) async fn queue(global: &Global, args: &QueueArgs) -> Result<String, Failure> {
    let names = identities(global, args.repo.as_deref())?;
    let mut client = connect(global).await?;
    let mut sections = Vec::new();
    for name in names {
        let view = client
            .call::<method::QueueGet>(&QueueParams {
                identity: name,
                repo: args.repo.clone(),
            })
            .await?;
        sections.push(Section::of(&view.identity.clone(), &view, render_queue)?);
    }
    Ok(output(global, sections))
}

fn render_queue(view: &QueueView, out: &mut String) {
    out.push_str(&crate::render::header(&view.identity));
    for repo in &view.repos {
        let hash = repo
            .hash
            .as_deref()
            .map_or_else(String::new, |h| format!(" (board {h})"));
        let _ = writeln!(out, "repo {}: {}{hash}", repo.repo, repo.queue);
        if let Some(error) = &repo.error {
            let _ = writeln!(out, "  cannot be read: {error}");
        }
        for column in repo.columns.iter().filter(|c| !c.cards.is_empty()) {
            let _ = writeln!(out, "  {}", column.column);
            for card in &column.cards {
                let mut marks = Vec::new();
                if let Some(state) = &card.state {
                    marks.push(state.clone());
                }
                if card.edit_pending {
                    marks.push("edit pending".to_owned());
                }
                if card.draft {
                    marks.push("draft".to_owned());
                }
                let marks = if marks.is_empty() {
                    String::new()
                } else {
                    format!(" [{}]", marks.join(", "))
                };
                let _ = writeln!(out, "    {} {}{marks}", card.item, card.title);
                for finding in &card.lint {
                    let _ = writeln!(out, "      {}: {}", finding.severity, finding.message);
                }
            }
        }
    }
}

/// `item <id>`: one document, of the identity that owns the item.
pub(crate) async fn item(global: &Global, args: &ItemArgs) -> Result<String, Failure> {
    let (repo, _) = split_item(&args.item).ok_or_else(|| usage_item(&args.item))?;
    let identity = owner(global, repo)?;
    let mut client = connect(global).await?;
    let detail = client
        .call::<method::ItemGet>(&ItemParams {
            identity,
            item: args.item.clone(),
        })
        .await?;
    if global.format == Format::Json {
        return Ok(json(&detail));
    }
    let items = if detail
        .attempts
        .iter()
        .any(|a| a.unread_provider.is_none() && !a.sessions.is_empty())
    {
        // The report folds an item's whole transcript history if a transition falls in scope.
        // Include the item's lifetime to pick up the commits of its attempts as well.
        let (from_ms, last_ms) = detail.transitions.iter().map(|t| t.ts_ms).fold(
            (detail.created_ms, detail.updated_ms),
            |(first, last), ts| (first.min(ts), last.max(ts)),
        );
        client
            .call::<method::ReportExact>(&ReportParams {
                identity: detail.identity.clone(),
                from_ms,
                to_ms: last_ms.max(from_ms).saturating_add(1),
                repo: detail.repo.name.clone(),
            })
            .await?
            .items
    } else {
        Items::default()
    };
    let mut out = String::new();
    render_item(&detail, &items, &mut out);
    Ok(out)
}

/// What an item waits for (#8): `waiting for rig: held by item demo#3`, each full resource
/// with its holders (`busy` for another identity's), `; ` between them.
fn waiting_for(waiting: &[WaitingFor]) -> Option<String> {
    if waiting.is_empty() {
        return None;
    }
    let each: Vec<String> = waiting
        .iter()
        .map(|w| {
            if w.holders.is_empty() {
                format!("{}: queued", w.resource)
            } else {
                format!("{}: held by {}", w.resource, w.holders.join(", "))
            }
        })
        .collect();
    Some(format!("waiting for {}", each.join("; ")))
}

/// The parenthesised remark after an item's state: its detail and what it waits for, if any.
fn remark(detail: Option<&str>, waiting: &[WaitingFor]) -> String {
    let parts: Vec<String> = detail
        .map(ToOwned::to_owned)
        .into_iter()
        .chain(waiting_for(waiting))
        .collect();
    if parts.is_empty() {
        String::new()
    } else {
        format!(" ({})", parts.join("; "))
    }
}

/// The most characters of one refusal reason `bosun item` prints; the rest is counted.
const REASON_CAP: usize = 2_000;

fn render_item(d: &ItemDetail, items: &Items, out: &mut String) {
    let detail = remark(d.detail.as_deref(), &d.waiting);
    let _ = writeln!(
        out,
        "{} in {}: {}{detail}, attempt {}, {} failed",
        d.item,
        d.repo.name.as_deref().unwrap_or(&d.repo.path),
        d.state,
        d.attempt,
        d.failed
    );
    if !d.blocked_by.is_empty() {
        let _ = writeln!(out, "waits on {}", blockers(&d.blocked_by));
    }
    for (resource, why) in unhealthy(&d.unhealthy) {
        let _ = writeln!(out, "waits on {resource}: {why}");
    }
    if let Some(s) = &d.snapshot {
        let model = s
            .model
            .as_deref()
            .map_or_else(String::new, |m| format!(", model {m}"));
        let _ = writeln!(
            out,
            "snapshot {} taken {}{model}",
            s.hash,
            time::format(s.taken_ms)
        );
    }
    let row = items.rows.iter().find(|row| row.item == d.item);
    for a in &d.attempts {
        let _ = writeln!(out, "attempt {}: {}", a.number, a.state);
        if let Some(provider) = &a.unread_provider {
            let _ = writeln!(
                out,
                "  cost: not counted (no transcript reader for `{provider}`)"
            );
        } else if let Some(attempt) = row.and_then(|row| {
            row.attempts
                .iter()
                .find(|attempt| attempt.number == a.number)
        }) {
            let commits = items
                .commits
                .iter()
                .filter(|commit| commit.item == d.item && commit.attempt == a.number)
                .count();
            render_attempt_cost(
                &attempt.sums,
                u32::try_from(commits).unwrap_or(u32::MAX),
                out,
            );
        }
        for s in &a.sessions {
            let exit = s.exit.as_deref().unwrap_or("running");
            let _ = writeln!(
                out,
                "  session {} ({}, spawn {}): {exit}",
                s.session, s.mode, s.spawn
            );
        }
        for v in &a.verdicts {
            let result = v.result.as_deref().unwrap_or("running");
            let _ = writeln!(out, "  verdict run {}: {result}", v.run);
        }
        for reason in &a.refusal {
            // The daemon's words; a quoted path or commit message stays on its line.
            let mut reason: String = reason
                .chars()
                .map(|c| if c.is_control() { ' ' } else { c })
                .collect();
            // A record written before the guard folded its list may hold thousands of paths.
            let length = reason.chars().count();
            // Mutant (`mutant_cli_item_refusal_uncut`): the reason is printed whole.
            if length > REASON_CAP && !bosun_mutant::mutant!("mutant_cli_item_refusal_uncut") {
                reason = reason.chars().take(REASON_CAP).collect();
                let _ = write!(reason, "... [{} more characters]", length - REASON_CAP);
            }
            let _ = writeln!(out, "  refused before its verdict: {reason}");
        }
    }
    for c in &d.calls {
        let refused = if c.refused { " (refused)" } else { "" };
        let _ = writeln!(
            out,
            "agent {} in attempt {}{refused}: {}",
            c.kind, c.attempt, c.body
        );
    }
    for t in &d.transitions {
        let detail = t
            .detail
            .as_deref()
            .map_or_else(String::new, |x| format!(" ({x})"));
        let _ = writeln!(
            out,
            "  {} {} -> {}{detail} on {}",
            time::format(t.ts_ms),
            t.from,
            t.to,
            t.cause
        );
    }
}

fn render_attempt_cost(sums: &TokenSums, commits: u32, out: &mut String) {
    let _ = write!(
        out,
        "  cost: eqv {:.0}; tokens {} in, {} out, {} cache read, {} cache write",
        sums.eqv,
        sums.input,
        sums.output,
        sums.cache_read,
        sums.cache_write_5m + sums.cache_write_1h
    );
    if commits > 0 {
        let _ = write!(out, "; eqv per commit {:.0}", sums.eqv / f64::from(commits));
    }
    out.push('\n');
}

fn lint_params(global: &Global, args: &LintArgs) -> Result<LintParams, Failure> {
    let (repo, card) = match (&args.repo, split_item(&args.card)) {
        (None, Some((repo, card))) => (repo.to_owned(), card),
        (Some(repo), None) => {
            let card = args
                .card
                .trim_start_matches('#')
                .parse()
                .map_err(|_| usage_item(&args.card))?;
            (repo.clone(), card)
        }
        (Some(_), Some(_)) => {
            return Err(Failure::new(
                exit::USAGE,
                "--repo is for a card given by number; `<repo>#<card>` names its repository",
            ));
        }
        (None, None) => return Err(usage_item(&args.card)),
    };
    Ok(LintParams {
        identity: owner(global, &repo)?,
        repo,
        card,
    })
}

/// `lint <card>`: exits 1 with the findings when the card is not claimable.
pub(crate) async fn lint(global: &Global, args: &LintArgs) -> Result<String, Failure> {
    let params = lint_params(global, args)?;
    let mut client = connect(global).await?;
    let result = client.call::<method::QueueLint>(&params).await?;
    let text = match global.format {
        Format::Json => json(&result),
        _ => render_lint(&result.item, result.claimable, &result.findings),
    };
    lint_exit(&result.item, result.claimable, text)
}

/// `explain <card>`: the lint and effective settings of a new claim.
pub(crate) async fn explain(global: &Global, args: &LintArgs) -> Result<String, Failure> {
    let params = lint_params(global, args)?;
    let mut client = connect(global).await?;
    let result = client.call::<method::QueueExplain>(&params).await?;
    let text = match global.format {
        Format::Json => json(&result),
        _ => render_explain(&result),
    };
    lint_exit(&result.item, result.claimable, text)
}

fn lint_exit(item: &str, claimable: bool, text: String) -> Result<String, Failure> {
    if claimable {
        Ok(text)
    } else {
        Err(Failure::new(
            exit::FAILED,
            format!("{item} fails lint: it is not claimable"),
        )
        .with_stdout(text))
    }
}

fn render_lint(item: &str, claimable: bool, findings: &[LintFinding]) -> String {
    let mut out = String::new();
    let verdict = if claimable {
        "claimable"
    } else {
        "not claimable"
    };
    let _ = writeln!(out, "{item}: {verdict}");
    render_findings(findings, &mut out);
    out
}

fn render_explain(result: &ExplainResult) -> String {
    let mut out = render_lint(&result.item, result.claimable, &result.findings);
    // Mutant (`mutant_cli_explain_none_as_empty`): a missing value has an empty cell.
    let missing = if bosun_mutant::mutant!("mutant_cli_explain_none_as_empty") {
        ""
    } else {
        "-"
    };
    let (key_width, value_width) = result.settings.iter().fold((0, 0), |(key, value), row| {
        (
            key.max(row.key.chars().count()),
            value.max(row.value.as_deref().unwrap_or(missing).chars().count()),
        )
    });
    for row in &result.settings {
        let key = &row.key;
        let value = row.value.as_deref().unwrap_or(missing);
        let _ = writeln!(
            out,
            "  {key:<key_width$}  {value:<value_width$}  {}",
            row.source
        );
    }
    out
}

pub(crate) fn render_findings(findings: &[bosun_api::LintFinding], out: &mut String) {
    for f in findings {
        let _ = writeln!(out, "  {}: {}", f.severity, f.message);
    }
}

/// Writes one line to stdout now: a tail is read while it runs.
fn print(line: &str) {
    let mut stdout = std::io::stdout().lock();
    let _ = writeln!(stdout, "{line}");
    let _ = stdout.flush();
}

/// `session tail <id>`: prints each output line of the session as it comes, and returns when
/// the session ends. Text prints the lines; JSON prints each event (`events.event`'s `Event`)
/// as one line.
pub(crate) async fn tail(global: &Global, args: &TailArgs) -> Result<String, Failure> {
    let by_item = split_item(&args.id);
    let names = match by_item {
        Some((repo, _)) => vec![owner(global, repo)?],
        None => identities(global, None)?,
    };
    let endpoint = endpoint(global)?;
    let mut client = Client::connect(&endpoint).await?;
    let ask = |identity: &str| SessionParams {
        identity: identity.to_owned(),
        session: by_item.is_none().then(|| args.id.clone()),
        item: by_item.is_some().then(|| args.id.clone()),
    };
    // The identity that has the session.
    let mut found = None;
    for (n, name) in names.iter().enumerate() {
        match client.call::<method::SessionGet>(&ask(name)).await {
            Ok(info) => {
                found = Some((name.clone(), info));
                break;
            }
            Err(Error::Rpc(e)) if e.code == code::NOT_FOUND && n + 1 < names.len() => {}
            Err(e) => return Err(e.into()),
        }
    }
    let Some((identity, first)) = found else {
        return Err(Failure::new(
            exit::FAILED,
            format!("no identity has a session {:?}", args.id),
        ));
    };
    let filter = EventFilter {
        kinds: Some(vec![
            "session_output".to_owned(),
            "session_ended".to_owned(),
        ]),
        tail: Some(Tail {
            item: Some(first.item.clone()),
        }),
    };
    let mut events = Subscription::open(endpoint, &identity, filter).await?;
    // Asked again once subscribed: a line printed after this answer reaches the stream.
    let mut session = client.call::<method::SessionGet>(&ask(&identity)).await?;
    if !session.running {
        ended(global, &session);
        return Ok(String::new());
    }
    loop {
        match events.next().await? {
            Delivery::Event(event) => match &event.body {
                EventBody::SessionOutput {
                    attempt,
                    spawn,
                    line,
                    ..
                } if (*attempt, *spawn) == (session.attempt, session.spawn) => {
                    match global.format {
                        Format::Json => print(&serde_json::to_string(&event).unwrap_or_default()),
                        _ => print(line),
                    }
                }
                EventBody::SessionEnded { attempt, spawn, .. }
                    if (*attempt, *spawn) == (session.attempt, session.spawn) =>
                {
                    if global.format == Format::Json {
                        print(&serde_json::to_string(&event).unwrap_or_default());
                    }
                    session = client.call::<method::SessionGet>(&ask(&identity)).await?;
                    ended(global, &session);
                    return Ok(String::new());
                }
                _ => {}
            },
            Delivery::Resync(_) => {
                eprintln!("bosun: the tail fell behind: some lines were not shown");
                let now = client.call::<method::SessionGet>(&ask(&identity)).await?;
                if !now.running && (now.attempt, now.spawn) == (session.attempt, session.spawn) {
                    ended(global, &now);
                    return Ok(String::new());
                }
            }
        }
    }
}

/// Says on stderr that the session ended, and how.
fn ended(global: &Global, session: &SessionInfo) {
    if global.format != Format::Json {
        eprintln!(
            "bosun: session {} of {} ended: {}",
            session.session,
            session.item,
            session.exit.as_deref().unwrap_or("killed")
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explain_prints_the_verdict_line_the_findings_and_aligned_settings() {
        let result = ExplainResult {
            repo: "demo".into(),
            card: 4,
            item: "demo#4".into(),
            claimable: false,
            findings: vec![LintFinding {
                severity: "error".into(),
                message: "the card names two providers".into(),
            }],
            settings: vec![
                bosun_api::SettingView {
                    key: "model".into(),
                    value: Some("opus".into()),
                    source: "the card's `model`".into(),
                },
                bosun_api::SettingView {
                    key: "budget.wall".into(),
                    value: None,
                    source: "the default".into(),
                },
            ],
        };
        assert_eq!(
            render_explain(&result),
            concat!(
                "demo#4: not claimable\n",
                "  error: the card names two providers\n",
                "  model        opus  the card's `model`\n",
                "  budget.wall  -     the default\n",
            )
        );
    }

    #[test]
    fn item_ids_are_split() {
        assert_eq!(split_item("demo#12"), Some(("demo", 12)));
        assert_eq!(split_item("a#b#3"), Some(("a#b", 3)));
        assert_eq!(split_item("#3"), None);
        assert_eq!(split_item("demo"), None);
        assert_eq!(split_item("demo#x"), None);
    }

    #[test]
    fn an_attempt_cost_shows_tokens_and_eqv_per_commit() {
        let sums = TokenSums {
            input: 58,
            cache_write_5m: 13,
            cache_read: 26,
            output: 35,
            eqv: 94.24,
            ..TokenSums::default()
        };
        let mut out = String::new();
        render_attempt_cost(&sums, 2, &mut out);
        assert_eq!(
            out,
            "  cost: eqv 94; tokens 58 in, 35 out, 26 cache read, 13 cache write; eqv per commit 47\n"
        );
    }

    /// #10: `bosun status` shows the identity's session slots in use, a repository's priority
    /// when it is not 0, and which repository waits for a slot.
    #[test]
    fn the_status_shows_the_session_slots_and_who_waits_for_one() {
        let mut json = serde_json::json!({
            "identity": "personal",
            "daemon_version": "0.0.0",
            "started_ms": 0,
            "now_ms": 0,
            "killed": false,
            "paused": false,
            "sessions": {"limit": 1, "held": 1},
            "events": {"epoch": "1-1", "head": 0, "subscribers": 0},
            "repos": [{
                "repo": "hi",
                "path": "/repos/hi",
                "queue": "local_file",
                "state": "working",
                "priority": 10,
                "slot": "held",
            }, {
                "repo": "lo",
                "path": "/repos/lo",
                "queue": "local_file",
                "state": "idle",
                "slot": "waiting",
            }],
        });
        let render = |json: &serde_json::Value| {
            let overview: Overview = serde_json::from_value(json.clone()).unwrap();
            let mut out = String::new();
            render_status(&overview, &mut out);
            out
        };
        let out = render(&json);
        // Mutant (`mutant_cli_status_slots_unshown`) drops the first line.
        for line in [
            "sessions: 1 of 1 in use\n",
            "repo hi (priority 10): working\n",
            "repo lo: idle, waits for a session slot\n",
        ] {
            assert!(out.contains(line), "{line}: {out}");
        }
        json.as_object_mut().unwrap().remove("sessions");
        let out = render(&json);
        assert!(!out.contains("sessions:"), "{out}");
    }

    /// #5: a card that waits on an open blocker says, in `bosun status` and `bosun item`,
    /// which blockers and their stored states.
    #[test]
    fn a_card_waiting_on_a_blocker_says_which_and_its_state() {
        let overview: Overview = serde_json::from_value(serde_json::json!({
            "identity": "personal",
            "daemon_version": "0.0.0",
            "started_ms": 0,
            "now_ms": 0,
            "killed": false,
            "paused": false,
            "events": {"epoch": "1-1", "head": 0, "subscribers": 0},
            "repos": [{
                "repo": "demo",
                "path": "/repos/demo",
                "queue": "local_file",
                "state": "idle",
                "waiting": [{"item": "demo#2", "blockers": [
                    {"item": "demo#1", "state": "needs_you"},
                    {"item": "demo#5"},
                ]}],
            }],
        }))
        .unwrap();
        let mut out = String::new();
        render_status(&overview, &mut out);
        assert!(
            out.contains(
                "repo demo: idle
  waiting: demo#2 on demo#1 (needs_you), demo#5
"
            ),
            "{out}"
        );

        let detail: ItemDetail = serde_json::from_value(serde_json::json!({
            "identity": "personal",
            "item": "demo#2",
            "repo": { "name": "demo", "path": "/repos/demo" },
            "state": "ready",
            "attempt": 0,
            "failed": 0,
            "created_ms": 0,
            "updated_ms": 0,
            "blocked_by": [{"item": "demo#1", "state": "needs_you"}],
            "transitions": [],
            "attempts": [],
            "calls": [],
        }))
        .unwrap();
        let mut out = String::new();
        render_item(&detail, &Items::default(), &mut out);
        assert!(
            out.contains(
                "
waits on demo#1 (needs_you)
"
            ),
            "{out}"
        );
    }

    /// #205: a card that waits on a failing resource probe says, in `bosun status` and
    /// `bosun item`, which instance, since when and what the probe said; one that also waits
    /// on a blocker says both.
    #[test]
    fn a_card_waiting_on_a_failing_probe_names_the_resource() {
        let rig =
            serde_json::json!({"resource": "rig", "since_ms": 0, "detail": "exit 1: no device"});
        let overview: Overview = serde_json::from_value(serde_json::json!({
            "identity": "personal",
            "daemon_version": "0.0.0",
            "started_ms": 0,
            "now_ms": 0,
            "killed": false,
            "paused": false,
            "events": {"epoch": "1-1", "head": 0, "subscribers": 0},
            "repos": [{
                "repo": "demo",
                "path": "/repos/demo",
                "queue": "local_file",
                "state": "idle",
                "waiting": [
                    {"item": "demo#2", "blockers": [{"item": "demo#1"}], "unhealthy": [rig]},
                    {"item": "demo#4", "blockers": [], "unhealthy": [rig]},
                ],
            }],
        }))
        .unwrap();
        let mut out = String::new();
        render_status(&overview, &mut out);
        let since = time::format(0);
        assert!(
            out.contains(&format!(
                "  waiting: demo#2 on demo#1, rig (probe failing since {since}: exit 1: no device)\n"
            )),
            "{out}"
        );
        assert!(
            out.contains("  waiting: demo#4 on rig (probe failing since "),
            "{out}"
        );
        assert!(out.contains("exit 1: no device)\n"), "{out}");

        let detail: ItemDetail = serde_json::from_value(serde_json::json!({
            "identity": "personal",
            "item": "demo#4",
            "repo": { "name": "demo", "path": "/repos/demo" },
            "state": "ready",
            "attempt": 0,
            "failed": 0,
            "created_ms": 0,
            "updated_ms": 0,
            "unhealthy": [rig],
            "transitions": [],
            "attempts": [],
            "calls": [],
        }))
        .unwrap();
        let mut out = String::new();
        render_item(&detail, &Items::default(), &mut out);
        assert!(
            out.contains(&format!(
                "\nwaits on rig: probe failing since {since}: exit 1: no device\n"
            )),
            "{out}"
        );
    }

    /// #8: an item whose lease request waits says, in `bosun status` and `bosun item`, which
    /// resource it waits for and who holds it.
    #[test]
    fn a_waiting_item_says_what_it_waits_for() {
        let waiting = serde_json::json!([{"resource": "rig", "holders": ["item demo#3"]}]);
        let overview: Overview = serde_json::from_value(serde_json::json!({
            "identity": "personal",
            "daemon_version": "0.0.0",
            "started_ms": 0,
            "now_ms": 120_000,
            "killed": false,
            "paused": false,
            "events": {"epoch": "1-1", "head": 0, "subscribers": 0},
            "repos": [{
                "repo": "demo",
                "path": "/repos/demo",
                "queue": "local_file",
                "state": "working",
                "current": {
                    "item": "demo#4",
                    "state": "claimed",
                    "attempt": 0,
                    "since_ms": 0,
                    "waiting": waiting,
                },
            }],
        }))
        .unwrap();
        let mut out = String::new();
        render_status(&overview, &mut out);
        assert!(
            out.contains("  demo#4 claimed (waiting for rig: held by item demo#3), attempt 0, "),
            "{out}"
        );

        let detail: ItemDetail = serde_json::from_value(serde_json::json!({
            "identity": "personal",
            "item": "demo#4",
            "repo": { "name": "demo", "path": "/repos/demo" },
            "state": "claimed",
            "attempt": 0,
            "failed": 0,
            "created_ms": 0,
            "updated_ms": 0,
            "waiting": [
                {"resource": "rig", "holders": ["busy"]},
                {"resource": "cache/demo", "holders": ["bosun with 42"]},
            ],
            "transitions": [],
            "attempts": [],
            "calls": [],
        }))
        .unwrap();
        let mut out = String::new();
        render_item(&detail, &Items::default(), &mut out);
        assert!(
            out.starts_with(
                "demo#4 in demo: claimed (waiting for rig: held by busy; cache/demo: held by \
                 bosun with 42), attempt 0, 0 failed\n"
            ),
            "{out}"
        );
    }

    /// #10: an account's hold says until when, and each window its kind, source, first
    /// sighting and reset.
    #[test]
    fn the_status_names_an_accounts_window_its_source_and_its_reset() {
        let mut value = serde_json::json!({
            "identity": "personal",
            "daemon_version": "0.0.0",
            "started_ms": 0,
            "now_ms": 0,
            "killed": false,
            "paused": false,
            "accounts": [{
                "provider": "claude",
                "held_until_ms": 1_800_003_600_000_i64,
                "windows": [{
                    "kind": "five_hour",
                    "start_ms": 1_800_000_000_000_i64,
                    "reset_ms": 1_800_003_600_000_i64,
                    "source": "reported",
                }],
            }],
            "events": {"epoch": "1-1", "head": 0, "subscribers": 0},
            "repos": [],
        });
        let render = |value: &serde_json::Value| {
            let overview: Overview = serde_json::from_value(value.clone()).unwrap();
            let mut out = String::new();
            render_status(&overview, &mut out);
            out
        };
        let out = render(&value);
        assert!(
            out.contains(&format!(
                "account claude: the window limit holds every repository until {}
",
                time::format(1_800_003_600_000)
            )),
            "{out}"
        );
        assert!(
            out.contains(&format!(
                "  window five_hour (reported): at its limit since {}, resets {}
",
                time::format(1_800_000_000_000),
                time::format(1_800_003_600_000)
            )),
            "{out}"
        );

        value["accounts"][0]
            .as_object_mut()
            .unwrap()
            .remove("held_until_ms");
        let out = render(&value);
        assert!(
            out.contains(
                "account claude: not held
"
            ),
            "{out}"
        );

        value.as_object_mut().unwrap().remove("accounts");
        let out = render(&value);
        assert!(!out.lines().any(|l| l.starts_with("account")), "{out}");
    }

    /// #10: an account's reserve names its share, the learned size, the spend of every session
    /// and whether runs wait; before a size is learned, that the daily cap is the limit.
    #[test]
    fn the_status_names_an_accounts_reserve_and_whether_it_holds_runs() {
        let render = |reserve: serde_json::Value| {
            let value = serde_json::json!({
                "identity": "personal",
                "daemon_version": "0.0.0",
                "started_ms": 0,
                "now_ms": 0,
                "killed": false,
                "paused": false,
                "accounts": [{"provider": "claude", "reserve": reserve}],
                "events": {"epoch": "1-1", "head": 0, "subscribers": 0},
                "repos": [],
            });
            let overview: Overview = serde_json::from_value(value).unwrap();
            let mut out = String::new();
            render_status(&overview, &mut out);
            out
        };
        let held = serde_json::json!({
            "share_pct": 20,
            "kind": "five_hour",
            "size_eqv": "10000000",
            "used_eqv": "8500000",
            "limit_eqv": "8000000",
            "held": true,
        });
        let out = render(held.clone());
        assert!(
            out.contains(
                "account claude: not held\n  reserve 20% of the five_hour window: 8500000 of \
                 8000000 eqv used by every session (size 10000000 eqv, learned); runs wait \
                 until it frees\n"
            ),
            "{out}"
        );

        let mut free = held;
        free["used_eqv"] = "7000000".into();
        free["held"] = false.into();
        let out = render(free);
        assert!(
            out.contains(
                "  reserve 20% of the five_hour window: 7000000 of 8000000 eqv used by every \
                 session (size 10000000 eqv, learned); runs go on\n"
            ),
            "{out}"
        );

        let unknown = serde_json::json!({
            "share_pct": 20,
            "used_eqv": "0",
            "limit_eqv": "0",
            "held": false,
        });
        let out = render(unknown);
        assert!(
            out.contains(
                "  reserve 20%: the window's size is not learned yet; the daily cap is the limit\n"
            ),
            "{out}"
        );
    }

    #[test]
    fn a_reported_reserve_reads_as_a_share_with_its_age() {
        let reset_ms = 3_600_000;
        let render = |reserve: serde_json::Value| {
            let overview: Overview = serde_json::from_value(serde_json::json!({
                "identity": "personal",
                "daemon_version": "0.0.0",
                "started_ms": 0,
                "now_ms": 780_000,
                "killed": false,
                "paused": false,
                "accounts": [{"provider": "codex", "reserve": reserve}],
                "events": {"epoch": "1-1", "head": 0, "subscribers": 0},
                "repos": [],
            }))
            .unwrap();
            let mut out = String::new();
            render_status(&overview, &mut out);
            out
        };
        let mut reserve = serde_json::json!({
            "share_pct": 20,
            "kind": "10080m",
            "used_eqv": "0",
            "limit_eqv": "0",
            "held": true,
            "reported": {
                "window_minutes": 10080,
                "used_pct": 83.0,
                "limit_pct": 80,
                "reset_ms": reset_ms,
                "observed_ms": 60_000,
            },
        });
        let reset = time::format(reset_ms);
        let out = render(reserve.clone());
        assert!(
            out.contains(&format!(
                "  reserve 20% of the 10080m window: 83.00% used as codex reported 12 min ago \
             (runs stop at 80%), resets {reset}; runs wait until it resets\n"
            )),
            "{out}"
        );

        reserve["reported"]["used_pct"] = 7.99.into();
        reserve["held"] = false.into();
        let out = render(reserve);
        assert!(
            out.contains(&format!(
                "  reserve 20% of the 10080m window: 7.99% used as codex reported 12 min ago \
             (runs stop at 80%), resets {reset}; runs go on\n"
            )),
            "{out}"
        );

        let out = render(serde_json::json!({
            "share_pct": 20,
            "used_eqv": "0",
            "limit_eqv": "0",
            "held": false,
        }));
        assert!(
            out.contains("  reserve 20%: codex has reported no window yet; nothing is held\n"),
            "{out}"
        );
    }

    /// #7: a repository the fast-death breaker paused says why on its line.
    #[test]
    fn a_tripped_repository_says_why_it_is_paused() {
        let why = "3 sessions in a row ended within 60 s of their spawn (the last: demo#1); \
                   bosun resume lifts it";
        let overview: Overview = serde_json::from_value(serde_json::json!({
            "identity": "personal",
            "daemon_version": "0.0.0",
            "started_ms": 0,
            "now_ms": 0,
            "killed": false,
            "paused": false,
            "events": {"epoch": "1-1", "head": 0, "subscribers": 0},
            "repos": [{
                "repo": "demo",
                "path": "/repos/demo",
                "queue": "local_file",
                "state": "idle",
                "hold": "pause",
                "tripped": why,
            }],
        }))
        .unwrap();
        let mut out = String::new();
        render_status(&overview, &mut out);
        assert!(
            out.contains(&format!("repo demo: idle, hold pause: {why}\n")),
            "{out}"
        );

        let status: bosun_api::ControlStatus = serde_json::from_value(serde_json::json!({
            "identity": "personal",
            "killed": false,
            "paused": false,
            "repos": [{"repo": "demo", "paused": false, "hold": "pause", "tripped": why}],
        }))
        .unwrap();
        let mut out = String::new();
        crate::control::render(&status, &mut out);
        assert!(
            out.contains(&format!("repo demo: hold pause: {why}\n")),
            "{out}"
        );
    }

    /// A reason of 100,000 characters (a record written before the guard folded its list) is
    /// cut to [`REASON_CAP`](super::REASON_CAP) and says how much is left out.
    /// `mutant_cli_item_refusal_uncut` prints it whole.
    #[test]
    fn a_huge_refusal_reason_is_cut_in_bosun_item() {
        let reason = "crates/demo/target/f.o, ".repeat(5_000)[..100_000].to_owned();
        let detail: ItemDetail = serde_json::from_value(serde_json::json!({
            "identity": "personal",
            "item": "demo#4",
            "repo": { "name": "demo", "path": "/repos/demo" },
            "state": "needs_you",
            "detail": "attempts_exhausted",
            "attempt": 1,
            "failed": 1,
            "created_ms": 0,
            "updated_ms": 0,
            "transitions": [],
            "attempts": [{
                "number": 1,
                "state": "fail",
                "started_ms": 0,
                "sessions": [],
                "verdicts": [],
                "refusal": [reason],
            }],
            "calls": [],
        }))
        .unwrap();
        let mut out = String::new();
        render_item(&detail, &Items::default(), &mut out);
        assert!(out.chars().count() < 2_200, "{} characters", out.len());
        assert!(
            out.contains(
                "... [98000 more characters]
"
            ),
            "{out}"
        );
    }

    #[test]
    fn an_attempt_refused_before_its_verdict_shows_the_reasons() {
        let detail: ItemDetail = serde_json::from_value(serde_json::json!({
            "identity": "personal",
            "item": "demo#4",
            "repo": { "name": "demo", "path": "/repos/demo" },
            "state": "needs_you",
            "detail": "attempts_exhausted",
            "attempt": 1,
            "failed": 1,
            "created_ms": 0,
            "updated_ms": 0,
            "transitions": [],
            "attempts": [{
                "number": 1,
                "state": "fail",
                "started_ms": 0,
                "sessions": [],
                "verdicts": [],
                "refusal": ["the working tree is not clean: ?? loose.txt\nsecond line"],
            }],
            "calls": [],
        }))
        .unwrap();
        let mut out = String::new();
        render_item(&detail, &Items::default(), &mut out);
        assert!(
            out.contains(
                "attempt 1: fail\n  refused before its verdict: the working tree is not clean: \
                 ?? loose.txt second line\n"
            ),
            "{out}"
        );
    }
}
