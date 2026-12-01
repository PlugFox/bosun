//! The loop's sections over a seeded store: items driven through the machine
//! ([`bosun_core::step`]) and recorded with the writer messages the loop uses, run sessions
//! whose transcripts are synthetic files ingested by `bosun-ingest`, and commits.
//!
//! The golden files `tests/golden/items-report.json` and `items-estimates.json` are the results
//! of `report.exact` and `report.estimates` over it. Run with `BOSUN_BLESS=1` to rewrite them
//! after a deliberate change, and read the diff.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use bosun_api::{CommitScan, Estimates, Evidence, Reflect, RepoRef, Report};
use bosun_core::{
    Commit, Ctx, Event, Exit, Guard, Item, ItemId, RunResult, SpawnMode, Stepped, step,
};
use bosun_ingest::{Ingest, Options as IngestOptions, claude, codex};
use bosun_store::{
    AgentCall, AgentCallKind, AttemptTiming, DenialSource, DeniedCall, NewItem, Options,
    RunCommits, RunDenials, RunEnd, RunStart, StepSum, Store, Write,
};
use serde_json::json;
use tempfile::TempDir;

use crate::Scope;

/// 2000-01-10T00:00:00Z.
const T0: i64 = 947_462_400_000;
const ROOT: &str = "/fixture/repo-a";
const PROVIDER: &str = "claude";

/// The run sessions and the interactive one.
const S1: &str = "00000000-0000-4000-8000-072000000001";
const S2: &str = "00000000-0000-4000-8000-072000000002";
const S3: &str = "00000000-0000-4000-8000-072000000003";
const I1: &str = "00000000-0000-4000-8000-072000000009";
const AGENT: &str = "a0000000072000001";
const TASK_CALL: &str = "toolu_000000000000000072000001";
const BASH_CALL: &str = "toolu_000000000000000072000002";

fn at(seconds: i64) -> i64 {
    T0 + seconds * 1000
}

fn item_a() -> ItemId {
    ItemId::new("local:demo#1")
}

fn item_b() -> ItemId {
    ItemId::new("local:demo#2")
}

fn sha(n: u32) -> String {
    format!("{n:02x}").repeat(20)
}

/// One synthetic assistant message.
#[derive(Debug, Clone, Copy)]
struct Msg {
    session: &'static str,
    agent: Option<&'static str>,
    n: u32,
    second: i64,
    model: &'static str,
    input: u64,
    write_5m: u64,
    read: u64,
    output: u64,
}

impl Msg {
    fn line(&self) -> String {
        let seconds = self.second;
        let time = format!(
            "2000-01-10T{:02}:{:02}:{:02}.000Z",
            seconds / 3600,
            seconds / 60 % 60,
            seconds % 60
        );
        let (sidechain, agent) = match self.agent {
            Some(id) => ("true", format!(r#""agentId":"{id}","#)),
            None => ("false", String::new()),
        };
        format!(
            concat!(
                r#"{{"parentUuid":null,"isSidechain":{sidechain},"userType":"external","#,
                r#""cwd":"{root}","sessionId":"{session}","version":"0.0.0","gitBranch":"main","#,
                r#"{agent}"type":"assistant","uuid":"00000000-0000-4000-8000-172{n:09}","#,
                r#""timestamp":"{time}","entrypoint":"cli","message":{{"id":"msg_072{n:021}","#,
                r#""type":"message","role":"assistant","model":"{model}","content":[{{"type":"text","#,
                r#""text":"Synthetic."}}],"stop_reason":"end_turn","stop_sequence":null,"#,
                r#""usage":{{"input_tokens":{input},"cache_creation_input_tokens":{write},"#,
                r#""cache_read_input_tokens":{read},"cache_creation":{{"ephemeral_5m_input_tokens":{write},"#,
                r#""ephemeral_1h_input_tokens":0}},"output_tokens":{output},"#,
                r#""service_tier":"standard"}}}},"requestId":"req_072{n:021}"}}"#,
                "\n"
            ),
            sidechain = sidechain,
            root = ROOT,
            session = self.session,
            agent = agent,
            n = self.n,
            time = time,
            model = self.model,
            input = self.input,
            write = self.write_5m,
            read = self.read,
            output = self.output,
        )
    }
}

/// Every message of the corpus: S1 (with a sub-agent) in two spans of attempt 1, S2 of
/// attempt 2, S3 of item B, and the interactive I1 inside S2's span.
fn messages() -> Vec<Msg> {
    let mut out = Vec::new();
    let mut n = 0;
    let mut add = |session, agent, second, model, base: u64| {
        n += 1;
        out.push(Msg {
            session,
            agent,
            n,
            second,
            model,
            input: base,
            write_5m: base * 10,
            read: base * 100,
            output: base * 3,
        });
    };
    for s in [2, 3, 4] {
        add(S1, None, s, "claude-opus-5-5", 5);
    }
    add(S1, Some(AGENT), 5, "claude-sonnet-5-5", 7);
    add(S1, Some(AGENT), 6, "claude-sonnet-5-5", 8);
    for s in [1001, 1002] {
        add(S1, None, s, "claude-opus-5-5", 11);
    }
    for s in [2001, 2002, 2003] {
        add(S2, None, s, "claude-sonnet-5-5", 13);
    }
    for s in [3002, 3003] {
        add(S3, None, s, "claude-opus-5-5", 17);
    }
    for s in [2020, 2040] {
        add(I1, None, s, "claude-opus-5-5", 19);
    }
    out
}

fn write_transcripts(projects: &Path, tool_calls: bool) {
    let dir = projects.join("-fixture-repo-a");
    std::fs::create_dir_all(&dir).unwrap();
    let mut files: BTreeMap<PathBuf, String> = BTreeMap::new();
    for m in messages() {
        let path = match m.agent {
            None => dir.join(format!("{}.jsonl", m.session)),
            Some(agent) => dir
                .join(m.session)
                .join("subagents")
                .join(format!("agent-{agent}.jsonl")),
        };
        let text = files.entry(path).or_default();
        let line = m.line();
        if tool_calls && m.session == S1 && m.second == 2 {
            let mut line: serde_json::Value = serde_json::from_str(&line).unwrap();
            line["message"]["content"] = json!([
                {"type": "tool_use", "id": BASH_CALL, "name": "Bash",
                 "input": {"command": "cargo test -p demo"}},
                {"type": "tool_use", "id": TASK_CALL, "name": "Task",
                 "input": {"description": "Synthetic task", "prompt": "Check the fixture."}}
            ]);
            text.push_str(&line.to_string());
            text.push('\n');
        } else {
            text.push_str(&line);
        }
        if tool_calls && m.session == S1 && m.second == 4 {
            for (id, timestamp) in [
                (BASH_CALL, "2000-01-10T00:00:07.000Z"),
                (TASK_CALL, "2000-01-10T00:00:08.000Z"),
            ] {
                let line = json!({
                    "type": "user", "sessionId": S1, "cwd": ROOT, "timestamp": timestamp,
                    "message": {"role": "user", "content": [
                        {"type": "tool_result", "tool_use_id": id, "content": "Synthetic result."}
                    ]}
                });
                text.push_str(&line.to_string());
                text.push('\n');
            }
        }
    }
    for (path, text) in files {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    let meta = dir
        .join(S1)
        .join("subagents")
        .join(format!("agent-{AGENT}.meta.json"));
    std::fs::write(
        meta,
        json!({
            "agentType": "general-purpose", "description": "Synthetic task",
            "model": "claude-sonnet-5-5", "requestNonInteractive": false,
            "spawnDepth": 1, "toolUseId": TASK_CALL, "isFork": false
        })
        .to_string(),
    )
    .unwrap();
}

/// An item as it goes through the machine, with its writes.
struct Machine {
    item: Item,
    writes: Vec<Write>,
}

impl Machine {
    fn new(id: ItemId) -> Self {
        let writes = vec![Write::Item(NewItem {
            item: id.clone(),
            name: "demo".to_owned(),
            repo: ROOT.to_owned(),
            card_key: None,
            at_ms: T0,
        })];
        Self {
            item: Item::new(id),
            writes,
        }
    }

    fn go(&mut self, second: i64, event: &Event) -> Stepped {
        let stepped = step(&self.item, event, &Ctx::at(at(second)))
            .unwrap_or_else(|| panic!("{event:?} ignored in {:?}", self.item.state));
        self.writes.push(Write::Transition {
            stepped: stepped.clone(),
            at_ms: at(second),
        });
        self.item = stepped.item.clone();
        stepped
    }

    fn attempt(&self) -> (u32, u32, u32) {
        let a = self.item.attempt.as_ref().unwrap();
        (a.number, a.spawn, a.run)
    }

    fn spawned(&mut self, second: i64, mode: SpawnMode, session: &str) {
        let (attempt, spawn, _) = self.attempt();
        self.writes.push(Write::Run(RunStart {
            item: self.item.id.clone(),
            attempt,
            spawn,
            mode,
            provider: PROVIDER.to_owned(),
            session_key: session.to_owned(),
            started_ms: at(second),
            start_sha: None,
            effort: None,
            preset: None,
        }));
    }

    /// The current session exits at `second` with its commit range.
    fn exit(&mut self, second: i64, exit: Exit, range: (u32, u32), commits: &[u32]) {
        let (attempt, spawn, _) = self.attempt();
        let id = self.item.id.clone();
        self.writes.push(Write::RunEnded(RunEnd {
            item: id.clone(),
            attempt,
            spawn,
            exit,
            head_sha: Some(sha(range.1)),
            ended_ms: at(second),
            background_out: None,
            reason: None,
            resume_note: None,
        }));
        self.writes.push(Write::RunCommits(RunCommits {
            item: id,
            attempt,
            spawn,
            base_sha: sha(range.0),
            head_sha: sha(range.1),
            commits: commits.iter().map(|&n| sha(n)).collect(),
        }));
        self.go(
            second,
            &Event::Exited {
                attempt,
                spawn,
                exit,
                text: String::new(),
            },
        );
    }

    fn verdict(&mut self, second: i64, result: RunResult) {
        let (attempt, _, run) = self.attempt();
        self.go(
            second,
            &Event::Verdict {
                attempt,
                run,
                result,
            },
        );
    }

    fn preconditions(&mut self, second: i64) {
        let attempt = self.attempt().0;
        self.go(
            second,
            &Event::Preconditions {
                attempt,
                passed: true,
            },
        );
    }
}

fn commit(n: u32, second: i64, trailers: &[(&str, &str)]) -> Write {
    let mut map: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (name, value) in trailers {
        map.entry((*name).to_owned())
            .or_default()
            .push((*value).to_owned());
    }
    Write::Commit {
        repo: ROOT.to_owned(),
        commit: Commit {
            sha: sha(n),
            ts_ms: at(second),
            author: "A U Thor <author@example.invalid>".to_owned(),
            lines_added: 1,
            lines_removed: 0,
            trailers: map,
        },
    }
}

fn trailers<'a>(item: &'a str, session: &'a str) -> [(&'a str, &'a str); 3] {
    [("Item", item), ("Run", "1"), ("Session", session)]
}

/// The writes of the two items.
///
/// Item A: attempt 1 runs S1, parks on a limit from 100 s to 1000 s, resumes S1, then fails
/// its verdict twice; attempt 2 runs S2 and its verdict is flaky; landed. Commits 1 and 2 are
/// attempt 1's (one per span of S1), 3 is attempt 2's. Item B runs S3, whose commit 4 has no
/// `Run:` or `Session:` trailer, and is refused for touching a protected path. Commit 5 is
/// made in the interactive session I1, inside S2's time span, and names item A. S2's CLI refused
/// one tool call, a push.
fn seed() -> Vec<Write> {
    let mut a = Machine::new(item_a());
    a.go(0, &Event::Claim);
    a.go(1, &Event::ClaimConfirmed);
    a.spawned(1, SpawnMode::Fresh, S1);
    a.exit(
        100,
        Exit::Limit {
            reset_ms: Some(at(1000)),
        },
        (0, 1),
        &[1],
    );
    a.go(1000, &Event::Tick);
    a.spawned(1000, SpawnMode::Resume, S1);
    a.exit(1100, Exit::Ok, (1, 2), &[2]);
    a.preconditions(1101);
    a.verdict(1110, RunResult::Fail);
    a.verdict(1120, RunResult::Fail);
    assert_eq!(
        a.attempt().0,
        2,
        "two fails are one failed attempt; a new one runs"
    );
    a.spawned(2000, SpawnMode::Fresh, S2);
    a.writes.push(Write::AgentCall(AgentCall {
        item: item_a(),
        attempt: 2,
        kind: AgentCallKind::Note,
        body: "synthetic".to_owned(),
        head_sha: None,
        refused: true,
        at_ms: at(2005),
    }));
    a.writes.push(Write::RunDenials(RunDenials {
        item: item_a(),
        attempt: 2,
        spawn: a.attempt().1,
        denials: vec![DeniedCall {
            source: DenialSource::Permission,
            tool: "Bash".to_owned(),
            target: Some("git push origin HEAD".to_owned()),
            reason: Some("rule".to_owned()),
        }],
    }));
    a.exit(2100, Exit::Ok, (2, 3), &[3]);
    a.preconditions(2101);
    a.verdict(2110, RunResult::Fail);
    a.verdict(2120, RunResult::Pass);
    a.writes.push(Write::FlakyTests {
        item: item_a(),
        attempt: 2,
        names: vec!["tests::shared_b".to_owned(), "tests::shared_a".to_owned()],
        at_ms: at(2120),
    });
    a.go(2130, &Event::Landed);

    let mut b = Machine::new(item_b());
    b.go(3000, &Event::Claim);
    b.go(3001, &Event::ClaimConfirmed);
    b.spawned(3001, SpawnMode::Fresh, S3);
    b.exit(3100, Exit::Ok, (3, 4), &[4]);
    let attempt = b.attempt().0;
    b.go(
        3101,
        &Event::Refused {
            attempt,
            guard: Guard::ProtectedPath,
        },
    );

    let mut writes = vec![
        commit(1, 50, &trailers("local:demo#1", S1)),
        commit(2, 1050, &trailers("local:demo#1", S1)),
        commit(3, 2050, &trailers("local:demo#1", S2)),
        commit(4, 3050, &[("Item", "local:demo#2")]),
        commit(5, 2030, &[("Item", "local:demo#1")]),
    ];
    writes.extend(a.writes);
    writes.extend(b.writes);
    writes.extend(leases_and_worktrees());
    writes
}

/// Two waits for `rig` (30 s and 1 s) and one for `cache` (never granted), and two worktrees:
/// one on disk and one quarantined.
fn leases_and_worktrees() -> Vec<Write> {
    let wait = |item: ItemId, resource: &str, filed: i64, granted: Option<i64>| {
        let holder = format!("item {item}");
        let mut writes = vec![Write::LeaseFiled {
            item: Some(item),
            holder: holder.clone(),
            resource: resource.to_owned(),
            filed_ms: at(filed),
        }];
        if let Some(granted) = granted {
            writes.push(Write::LeaseGranted {
                holder,
                resource: resource.to_owned(),
                filed_ms: at(filed),
                at_ms: at(granted),
            });
        }
        writes
    };
    let worktree = |item: ItemId, path: &str, second: i64| {
        Write::Worktree(bosun_store::NewWorktree {
            item,
            path: path.to_owned(),
            admin: None,
            branch: "bosun/synthetic".to_owned(),
            base_sha: sha(1),
            kind: bosun_store::WorktreeKind::Item,
            user_base_json: None,
            created_ms: at(second),
        })
    };
    let mut writes = Vec::new();
    writes.extend(wait(item_a(), "rig", 0, Some(30)));
    writes.extend(wait(item_b(), "rig", 3000, Some(3001)));
    writes.extend(wait(item_b(), "cache", 3002, None));
    writes.push(worktree(item_a(), "/synthetic/worktrees/demo-1", 1));
    writes.push(Write::WorktreeBytes {
        path: "/synthetic/worktrees/demo-1".to_owned(),
        bytes: 3 * 1024 * 1024,
    });
    writes.push(worktree(item_b(), "/synthetic/worktrees/demo-2", 3001));
    writes.push(Write::WorktreeEnded {
        path: "/synthetic/worktrees/demo-2".to_owned(),
        state: bosun_store::WorktreeState::Quarantined,
        blocking: Some("target/lock".to_owned()),
        error: Some("synthetic: the file is in use".to_owned()),
        bytes: Some(512),
        at_ms: at(3200),
    });
    writes
}

struct Seeded {
    _dir: TempDir,
    store: Store,
}

impl Seeded {
    async fn new() -> Self {
        Self::with_tool_calls(false).await
    }

    async fn with_tool_calls(tool_calls: bool) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let projects = dir.path().join("projects");
        write_transcripts(&projects, tool_calls);
        let store = Store::open(dir.path().join("bosun.db"), Options::default())
            .await
            .unwrap();
        // Half the run rows before the transcripts are ingested, half after: a run session is
        // one either way.
        let writes = seed();
        store.writer().write(writes).await.unwrap();
        let ingest = Ingest::new(claude::Parser, projects, &store, IngestOptions::default());
        ingest.register_repos(&[ROOT.to_owned()]).await.unwrap();
        let report = ingest.scan().await.unwrap();
        assert_eq!(report.failed, []);
        Self { _dir: dir, store }
    }

    fn scope() -> Scope<'static> {
        Scope {
            from_ms: T0,
            to_ms: T0 + 86_400_000,
            repo: None,
        }
    }

    async fn report(&self) -> Report {
        crate::exact(
            self.store.reader(),
            "personal",
            Self::scope(),
            name,
            Vec::<CommitScan>::new(),
        )
        .await
        .unwrap()
    }

    async fn estimates(&self) -> Estimates {
        crate::estimates(self.store.reader(), "personal", Self::scope(), name)
            .await
            .unwrap()
    }
}

fn name(key: &str) -> RepoRef {
    assert_eq!(key, ROOT, "an unexpected repository key");
    RepoRef {
        name: Some("a".to_owned()),
        path: key.to_owned(),
    }
}

/// The raw sums of the generated messages of `sessions`, computed from the generator alone:
/// (messages, input, cache write, cache read, output).
fn expected(sessions: &[&str]) -> (u64, u64, u64, u64, u64) {
    let mut out = (0, 0, 0, 0, 0);
    for m in messages().iter().filter(|m| sessions.contains(&m.session)) {
        out.0 += 1;
        out.1 += m.input;
        out.2 += m.write_5m;
        out.3 += m.read;
        out.4 += m.output;
    }
    out
}

fn raw(sums: &bosun_api::TokenSums) -> (u64, u64, u64, u64, u64) {
    (
        sums.messages,
        sums.input,
        sums.cache_write_5m + sums.cache_write_1h,
        sums.cache_read,
        sums.output,
    )
}

#[tokio::test]
async fn an_items_sums_are_its_run_sessions_messages() {
    let seeded = Seeded::new().await;
    let report = seeded.report().await;
    let rows = &report.items.rows;
    assert_eq!(
        rows.iter().map(|r| r.item.as_str()).collect::<Vec<_>>(),
        ["local:demo#1", "local:demo#2"]
    );
    let a = &rows[0];
    assert_eq!(raw(&a.runs), expected(&[S1, S2]), "every attempt is billed");
    assert_eq!(a.sessions, 2, "a resume keeps its session");
    assert_eq!(a.attempts.len(), 2);
    assert_eq!(raw(&a.attempts[0].sums), expected(&[S1]));
    assert_eq!(raw(&a.attempts[1].sums), expected(&[S2]));
    // The sub-agent's messages are its session's, and its model is listed.
    let models: Vec<&str> = a.attempts[0]
        .models
        .iter()
        .map(|m| m.model.as_str())
        .collect();
    assert_eq!(models, ["claude-opus-5-5", "claude-sonnet-5-5"]);
    let spawns: Vec<(u32, &str, u64)> = a.attempts[0]
        .sessions
        .iter()
        .map(|s| (s.spawn, s.mode.as_str(), s.sums.messages))
        .collect();
    assert_eq!(
        spawns,
        [(1, "fresh", expected(&[S1]).0), (2, "resume", 0)],
        "a resumed session counts once, under its first spawn"
    );
    assert_eq!(a.attempts[1].refused_calls, 1);
    // The machine goes from the second failing verdict run straight to attempt 2, so the
    // stored state of attempt 1 is the last one recorded for it; it has ended.
    assert_eq!(a.attempts[0].ended_ms, Some(at(1120)));
    assert_eq!(a.attempts[0].wall_clock_ms, Some(1_119_000));
    assert_eq!(a.attempts[1].state, "flaky");
    assert_eq!(a.attempts[1].wall_clock_ms, Some(1_000_000));
    assert_eq!(a.state, "done");
    assert_eq!(a.detail.as_deref(), Some("flaky"));
    assert_eq!(raw(&rows[1].runs), expected(&[S3]));
    assert_eq!(
        report.items.retried,
        [bosun_api::RetriedItem {
            item: "local:demo#1".to_owned(),
            attempts: 2,
            failed: 1,
        }]
    );
    seeded.store.close().await.unwrap();
}

#[tokio::test]
async fn a_run_folds_the_messages_of_its_providers_session() {
    const THREAD: &str = "00000000-0000-4000-8000-014100000000";
    const SESSION: &str = "bosun-session";
    let dir = tempfile::tempdir().unwrap();
    let sessions = dir.path().join("sessions");
    let relative = format!("2000/01/14/rollout-2000-01-14T00-00-00-{THREAD}.jsonl");
    let rollout = sessions.join(&relative);
    std::fs::create_dir_all(rollout.parent().unwrap()).unwrap();
    std::fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/codex/two-turns/sessions")
            .join(relative),
        rollout,
    )
    .unwrap();
    let store = Store::open(dir.path().join("bosun.db"), Options::default())
        .await
        .unwrap();
    let ingest = Ingest::new(codex::Parser, sessions, &store, IngestOptions::default());
    assert_eq!(ingest.scan().await.unwrap().failed, []);

    let id = item_a();
    let mut run = Machine::new(id.clone());
    run.go(0, &Event::Claim);
    run.go(1, &Event::ClaimConfirmed);
    let (attempt, spawn, _) = run.attempt();
    run.writes.push(Write::Run(RunStart {
        item: id.clone(),
        attempt,
        spawn,
        mode: SpawnMode::Fresh,
        provider: codex::PROVIDER.to_owned(),
        session_key: SESSION.to_owned(),
        started_ms: at(1),
        start_sha: None,
        effort: None,
        preset: None,
    }));
    run.writes.push(Write::RunProviderSession {
        item: id.clone(),
        attempt,
        spawn,
        provider_session: THREAD.to_owned(),
    });
    store.writer().write(run.writes).await.unwrap();

    let reader = store.reader();
    let detail = super::item_row(reader, &id, name(ROOT))
        .await
        .unwrap()
        .unwrap();
    let items = super::items(reader, Seeded::scope(), &name).await.unwrap();
    assert_eq!(items.rows.len(), 1);
    for row in [&detail, &items.rows[0]] {
        assert_eq!(raw(&row.runs), (3, 58, 13, 26, 35));
        assert!(row.runs.eqv > 0.0);
        let attempt = &row.attempts[0];
        assert_eq!(attempt.models.len(), 2);
        assert_eq!(attempt.sessions[0].session, SESSION);
        assert_eq!(attempt.sessions[0].sums.messages, 3);
    }
    store.close().await.unwrap();
}

#[tokio::test]
async fn every_commit_of_the_runs_maps_to_one_session_and_item() {
    let seeded = Seeded::new().await;
    let report = seeded.report().await;
    let links: Vec<(String, &str, u32, &str)> = report
        .items
        .commits
        .iter()
        .map(|c| {
            (
                c.sha.clone(),
                c.item.as_str(),
                c.attempt,
                c.session.as_str(),
            )
        })
        .collect();
    assert_eq!(
        links,
        [
            (sha(1), "local:demo#1", 1, S1),
            (sha(2), "local:demo#1", 1, S1),
            (sha(3), "local:demo#1", 2, S2),
            (sha(4), "local:demo#2", 1, S3),
        ],
        "each commit of a run's range, once; the interactive commit made inside S2's span is \
         not S2's"
    );
    assert_eq!(report.items.outside_runs, 1);
    let missing: Vec<(String, Vec<String>)> = report
        .items
        .trailer_missing
        .iter()
        .map(|t| (t.sha.clone(), t.missing.clone()))
        .collect();
    assert_eq!(
        missing,
        [(sha(4), vec!["Run".to_owned(), "Session".to_owned()])]
    );
    assert!(report.items.commits[0].trailers.item && report.items.commits[0].trailers.session);
    seeded.store.close().await.unwrap();
}

/// The granted waits per resource, longest first (a wait never granted is not counted), and
/// the worktrees on disk or quarantined with their sizes and the quarantined one's blocking
/// file.
#[tokio::test]
async fn lease_waits_and_worktrees_are_listed() {
    let seeded = Seeded::new().await;
    let items = seeded.report().await.items;
    assert_eq!(
        items.lease_waits,
        [bosun_api::LeaseWaits {
            resource: "rig".to_owned(),
            requests: 2,
            total_ms: 31_000,
            longest_ms: 30_000,
        }]
    );
    let worktrees: Vec<(&str, &str, Option<u64>, Option<&str>)> = items
        .worktrees
        .iter()
        .map(|w| {
            (
                w.item.as_str(),
                w.state.as_str(),
                w.bytes,
                w.blocking.as_deref(),
            )
        })
        .collect();
    assert_eq!(
        worktrees,
        [
            ("local:demo#1", "created", Some(3 * 1024 * 1024), None),
            (
                "local:demo#2",
                "quarantined",
                Some(512),
                Some("target/lock")
            ),
        ]
    );
    seeded.store.close().await.unwrap();
}

#[tokio::test]
async fn flaky_verdicts_refusals_and_parked_time_are_listed() {
    let seeded = Seeded::new().await;
    let items = seeded.report().await.items;
    assert_eq!(
        items.flaky,
        [bosun_api::FlakyVerdict {
            item: "local:demo#1".to_owned(),
            attempt: 2,
            tests: vec!["tests::shared_a".to_owned(), "tests::shared_b".to_owned()],
        }]
    );
    assert_eq!(
        items.refused_edits,
        [bosun_api::RefusedEdit {
            item: "local:demo#2".to_owned(),
            attempt: 1,
            ts_ms: at(3101),
        }]
    );
    let parked = bosun_api::ParkedTime {
        reason: "limit".to_owned(),
        parks: 1,
        ms: 900_000,
        ongoing: false,
    };
    assert_eq!(items.rows[0].parked, std::slice::from_ref(&parked));
    assert_eq!(items.rows[1].parked, []);
    assert_eq!(items.parked, [parked]);
    assert_eq!(
        items.rows[1].detail.as_deref(),
        Some("guard_protected_path")
    );
    seeded.store.close().await.unwrap();
}

#[tokio::test]
async fn an_inferred_session_is_an_estimate_only() {
    let seeded = Seeded::new().await;
    let report = seeded.report().await;
    let estimates = seeded.estimates().await;

    // The exact side: the item's runs only.
    let a = &report.items.rows[0];
    assert_eq!(raw(&a.runs), expected(&[S1, S2]));
    assert!(
        a.attempts
            .iter()
            .flat_map(|t| &t.sessions)
            .all(|s| s.session != I1),
        "the interactive session is no run of the item"
    );

    // The estimate side: I1, by the commit that names the item; S2, whose span also holds
    // that commit, is a run and is never inferred.
    let inferred = &estimates.items;
    assert!(inferred.estimate);
    assert_eq!(inferred.rows.len(), 1);
    let row = &inferred.rows[0];
    assert_eq!(row.item, "local:demo#1");
    let sessions: Vec<&str> = row.sessions.iter().map(|s| s.session.as_str()).collect();
    assert_eq!(sessions, [I1]);
    assert_eq!(
        row.sessions[0].evidence,
        [Evidence::CommitTrailer { sha: sha(5) }]
    );
    assert_eq!(raw(&row.sums), expected(&[I1]));
    seeded.store.close().await.unwrap();
}

fn golden(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/golden")
        .join(name)
}

pub(crate) fn check_golden(name: &str, text: &str) {
    let path = golden(name);
    if std::env::var_os("BOSUN_BLESS").is_some() {
        std::fs::write(&path, text).unwrap();
    }
    let expected = std::fs::read_to_string(&path)
        .unwrap_or_default()
        .replace("\r\n", "\n");
    assert!(
        text == expected,
        "the result differs from {}; rerun with BOSUN_BLESS=1 and review the diff:\n{text}",
        path.display()
    );
}

/// The same store with timing rows, over the full range and over the first attempt's start.
pub(crate) async fn seeded_reflections() -> (Reflect, Reflect) {
    let seeded = Seeded::with_tool_calls(true).await;
    let timing = |item, attempt, total_ms, seconds, steps: &[(&str, bool, u32, u64, u64)]| {
        Write::AttemptTiming(AttemptTiming {
            item,
            attempt,
            total_ms,
            steps: steps
                .iter()
                .map(|&(step, nested, spans, elapsed_ms, git)| StepSum {
                    step: step.to_owned(),
                    nested,
                    spans,
                    elapsed_ms,
                    git,
                })
                .collect(),
            at_ms: at(seconds),
        })
    };
    seeded
        .store
        .writer()
        .write(vec![
            timing(
                item_a(),
                1,
                1_120_000,
                1120,
                &[
                    ("claim", false, 1, 1_000, 5),
                    ("base verdict", true, 1, 500, 2),
                    ("parked", false, 1, 900_000, 0),
                    ("session", false, 2, 199_000, 0),
                    ("verdict", false, 2, 19_000, 3),
                ],
            ),
            timing(
                item_a(),
                2,
                1_010_000,
                2130,
                &[
                    ("session", false, 1, 100_000, 0),
                    ("verdict", false, 2, 19_000, 3),
                    ("landing", false, 1, 10_000, 4),
                ],
            ),
            timing(
                item_b(),
                1,
                101_000,
                3101,
                &[
                    ("claim", false, 1, 1_000, 5),
                    ("session", false, 1, 99_000, 0),
                ],
            ),
        ])
        .await
        .unwrap();
    let reader = seeded.store.reader();
    let full = crate::reflect(reader, "personal", Seeded::scope(), name)
        .await
        .unwrap();
    // A run can record its commit range before the commit scanner sees all its SHAs.
    seeded
        .store
        .writer()
        .write(vec![Write::RunCommits(RunCommits {
            item: item_a(),
            attempt: 1,
            spawn: 2,
            base_sha: sha(1),
            head_sha: sha(6),
            commits: vec![sha(2), sha(6)],
        })])
        .await
        .unwrap();
    let narrow_scope = Scope {
        from_ms: at(1),
        to_ms: at(2),
        repo: Some(ROOT),
    };
    let narrow = crate::reflect(reader, "personal", narrow_scope, name)
        .await
        .unwrap();
    seeded.store.close().await.unwrap();
    (full, narrow)
}

#[tokio::test]
async fn the_seeded_report_matches_the_golden_files() {
    let seeded = Seeded::new().await;
    let report = seeded.report().await;
    let estimates = seeded.estimates().await;
    check_golden(
        "items-report.json",
        &(serde_json::to_string_pretty(&report).unwrap() + "\n"),
    );
    check_golden(
        "items-estimates.json",
        &(serde_json::to_string_pretty(&estimates).unwrap() + "\n"),
    );
    seeded.store.close().await.unwrap();
}
