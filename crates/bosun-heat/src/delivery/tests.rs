//! Synthetic delivery histories and ingested usage.

use bosun_core::{
    Ctx, Event, Exit, Item, ItemId, Message, Origin, RunResult, SpawnMode, Usage, UserCommand,
    WindowKey, step,
};
use bosun_ingest::{Ingest, Options as IngestOptions, codex};
use bosun_store::{
    NewItem, Options, RunEnd, RunStart, Snapshot, SourceFile, Store, VerdictEnd, VerdictStart,
    Write,
};
use serde_json::json;

use crate::metrics::tests::{ALPHA, repo_ref, tokens};

use super::*;

const START: i64 = 947_808_000_000;
const CLAUDE: &str = "claude-opus-5-5";
const CODEX: &str = "gpt-6.2-sol";
const THREAD: &str = "00000000-0000-4000-8000-014100000000";

const fn at(seconds: i64) -> i64 {
    START + seconds * 1_000
}

struct Card {
    item: Item,
    writes: Vec<Write>,
}

impl Card {
    fn new(number: u64, repo: &str) -> Self {
        let id = ItemId::new(format!("demo#{number}"));
        let writes = vec![Write::Item(NewItem {
            item: id.clone(),
            name: repo_ref(repo).name.unwrap(),
            repo: repo.to_owned(),
            card_key: None,
            at_ms: at(-30),
        })];
        Self {
            item: Item::new(id),
            writes,
        }
    }

    fn apply(&mut self, at_ms: i64, event: &Event) {
        let mut ctx = Ctx::at(at_ms);
        ctx.rules.max_attempts = 1;
        let stepped = step(&self.item, event, &ctx)
            .unwrap_or_else(|| panic!("{event:?} ignored in {:?}", self.item.state));
        self.item = stepped.item.clone();
        self.writes.push(Write::Transition { stepped, at_ms });
    }

    fn claim(&mut self, at_ms: i64, contract: &serde_json::Value) {
        self.apply(at_ms - 1, &Event::Claim);
        self.writes.push(Write::Snapshot(Snapshot {
            item: self.item.id.clone(),
            key: format!("{}/{at_ms}", self.item.id),
            taken_ms: at_ms,
            hash: format!("snapshot-{at_ms}"),
            body: "## Acceptance\n\n- [ ] First\n- [ ] Second".to_owned(),
            contract_json: contract.to_string(),
            comments_json: "[]".to_owned(),
            config_hash: None,
            policy_hash: None,
            base_sha: None,
            branch: None,
            base_refs_json: None,
            base_stash_json: None,
        }));
        self.apply(at_ms, &Event::ClaimConfirmed);
    }

    fn spawn(
        &mut self,
        at_ms: i64,
        mode: SpawnMode,
        provider: &str,
        thread: &str,
        preset: Option<&str>,
    ) {
        let current = self.item.attempt.as_ref().unwrap();
        self.writes.push(Write::Run(RunStart {
            item: self.item.id.clone(),
            attempt: current.number,
            spawn: current.spawn,
            mode,
            provider: provider.to_owned(),
            session_key: format!("{}/{}", self.item.id, current.spawn),
            started_ms: at_ms,
            start_sha: None,
            effort: None,
            preset: preset.map(str::to_owned),
        }));
        self.writes.push(Write::RunProviderSession {
            item: self.item.id.clone(),
            attempt: current.number,
            spawn: current.spawn,
            provider_session: thread.to_owned(),
        });
    }

    fn exit(&mut self, at_ms: i64, exit: Exit) {
        let current = self.item.attempt.as_ref().unwrap();
        let (attempt, spawn) = (current.number, current.spawn);
        self.writes.push(Write::RunEnded(RunEnd {
            item: self.item.id.clone(),
            attempt,
            spawn,
            exit,
            ended_ms: at_ms,
            head_sha: None,
            background_out: None,
            reason: None,
            resume_note: None,
        }));
        self.apply(
            at_ms,
            &Event::Exited {
                attempt,
                spawn,
                exit,
                text: String::new(),
            },
        );
        if exit == Exit::Ok {
            self.apply(
                at_ms,
                &Event::Preconditions {
                    attempt,
                    passed: true,
                },
            );
        }
    }

    fn start_verdict(&mut self, at_ms: i64) -> (u32, u32) {
        let current = self.item.attempt.as_ref().unwrap();
        let (attempt, run) = (current.number, current.run);
        self.writes.push(Write::VerdictStarted(VerdictStart {
            item: self.item.id.clone(),
            attempt,
            run,
            command: "fixture-check".to_owned(),
            pid: 1,
            pid_started_ms: at_ms,
            started_ms: at_ms,
        }));
        (attempt, run)
    }

    fn verdict(&mut self, at_ms: i64, result: RunResult) {
        let (attempt, run) = self.start_verdict(at_ms - 10);
        self.writes.push(Write::VerdictEnded(VerdictEnd {
            item: self.item.id.clone(),
            attempt,
            run,
            result,
            exit_code: None,
            duration_ms: 10,
            verdict_line: None,
            tail: None,
            ended_ms: at_ms,
        }));
        self.apply(
            at_ms,
            &Event::Verdict {
                attempt,
                run,
                result,
            },
        );
    }
}

fn usage(
    provider: &str,
    thread: &str,
    model: &str,
    ts_ms: i64,
    input: u64,
    output: u64,
) -> [Write; 2] {
    let file = format!("file-{thread}-{ts_ms}");
    [
        Write::SourceFile(SourceFile {
            provider: provider.to_owned(),
            file_key: file.clone(),
            path: format!("fixture/{file}.jsonl"),
            size: 100,
            parsed_offset: 100,
            parser_version: 1,
            last_line_hash: None,
            parsed_lines: Some(1),
            unknown_lines: Some(0),
            usage_lines: Some(1),
            unbilled_lines: Some(0),
            last_ts_ms: Some(ts_ms),
            context: None,
        }),
        Write::Message {
            message: Message {
                provider: provider.to_owned(),
                id: format!("msg-{thread}-{ts_ms}"),
                model: model.to_owned(),
                origin: Origin {
                    ts_ms,
                    file,
                    window: WindowKey {
                        session_id: thread.to_owned(),
                        agent_id: None,
                    },
                },
                cwd: ALPHA.to_owned(),
                usage: Usage {
                    tokens: tokens(input, 0, 0, output),
                    raw: json!({}),
                },
                tool_calls: BTreeMap::new(),
            },
            parser_version: 1,
        },
    ]
}

async fn ingest_codex(store: &Store, dir: &std::path::Path) {
    let sessions = dir.join("sessions");
    let date = sessions.join("2000/01/14");
    std::fs::create_dir_all(&date).unwrap();
    let fixture = include_str!(concat!(
        "../../../../fixtures/codex/two-turns/sessions/2000/01/14/",
        "rollout-2000-01-14T00-00-00-00000000-0000-4000-8000-014100000000.jsonl"
    ));
    // The first turn has one usage record in each spawn of the resumed thread.
    let first_turn = fixture.lines().take(7).collect::<Vec<_>>().join("\n");
    let quota = json!({"timestamp": "2000-01-14T00:00:06.500Z", "ordinal": 7, "type": "event_msg",
        "payload": {"type": "token_count", "rate_limits": {"limit_id": "codex",
            "primary": {"used_percent": 84.5, "window_minutes": 300}}}});
    std::fs::write(
        date.join(format!("rollout-2000-01-14T00-00-00-{THREAD}.jsonl")),
        format!("{first_turn}\n{quota}\n"),
    )
    .unwrap();
    let ingest = Ingest::new(codex::Parser, sessions, store, IngestOptions::default());
    assert_eq!(ingest.scan().await.unwrap().failed, []);
    let limits = store.reader().limit_samples("codex").await.unwrap();
    assert_eq!(limits[0].used_bp, 8_450);
}

async fn read(store: &Store, from: i64, to: i64, repo: Option<&str>) -> Delivery {
    read_delivery(
        store.reader(),
        Scope {
            from_ms: from,
            to_ms: to,
            repo,
        },
        |_| 2,
    )
    .await
    .unwrap()
}

async fn seed_verdicts(store: &Store) {
    let mut first = Card::new(1, ALPHA);
    first.claim(at(-2), &json!({}));
    first.spawn(at(-2), SpawnMode::Fresh, "claude", "first", None);
    first.exit(at(0), Exit::Ok);
    first.verdict(at(2), RunResult::Pass);
    first.apply(at(3), &Event::Landed);
    first
        .writes
        .extend(usage("claude", "first", CLAUDE, at(-1), 100, 4));

    let mut retried = Card::new(2, ALPHA);
    let settings = json!({"session_model": CODEX, "session_effort": "high", "preset": "steady"});
    retried.claim(at(-5), &settings);
    retried.spawn(at(-5), SpawnMode::Fresh, "codex", "failed", Some("steady"));
    retried.exit(at(0), Exit::Ok);
    retried.verdict(at(1), RunResult::Fail);
    retried.verdict(at(1) + 100, RunResult::Fail);
    retried.apply(at(1) + 101, &Event::User(UserCommand::Requeue));
    retried.claim(at(1) + 200, &settings);
    retried.spawn(
        at(1) + 200,
        SpawnMode::Fresh,
        "codex",
        THREAD,
        Some("steady"),
    );
    retried.exit(
        at(3),
        Exit::Limit {
            reset_ms: Some(at(5)),
        },
    );
    retried.apply(at(5), &Event::Tick);
    retried.spawn(at(5), SpawnMode::Resume, "codex", THREAD, Some("steady"));
    retried.exit(at(6) + 100, Exit::Ok);
    retried.verdict(at(7), RunResult::Pass);
    retried.apply(at(8), &Event::Landed);
    retried
        .writes
        .extend(usage("codex", "failed", CODEX, at(-1), 40, 0));
    retried
        .writes
        .extend(usage("codex", THREAD, CODEX, at(9), 1000, 0));

    let mut unsuccessful = Card::new(3, ALPHA);
    unsuccessful.claim(at(8), &json!({}));
    unsuccessful.spawn(at(8), SpawnMode::Fresh, "claude", "unsuccessful", None);
    unsuccessful.exit(at(9), Exit::Ok);
    unsuccessful.verdict(at(10), RunResult::Fail);
    unsuccessful.verdict(at(11), RunResult::Timeout);
    unsuccessful
        .writes
        .extend(usage("claude", "unsuccessful", CLAUDE, at(8), 900, 0));

    let mut missing = Card::new(4, ALPHA);
    missing.claim(at(9), &json!({}));
    missing.spawn(at(9), SpawnMode::Fresh, "claude", "missing", None);
    missing.exit(at(10), Exit::Ok);
    missing.verdict(at(12), RunResult::Pass);
    missing.apply(at(13), &Event::Landed);

    let mut unfinished = Card::new(5, ALPHA);
    unfinished.claim(at(12), &json!({}));
    unfinished.spawn(at(12), SpawnMode::Fresh, "codex", "unfinished", None);
    unfinished.exit(at(13), Exit::Ok);
    unfinished.start_verdict(at(13));

    let mut boundary = Card::new(6, ALPHA);
    boundary.claim(at(12), &json!({}));
    boundary.spawn(at(12), SpawnMode::Fresh, "claude", "boundary", None);
    boundary.exit(at(13), Exit::Ok);
    boundary.verdict(at(15), RunResult::Pass);
    boundary.apply(at(15), &Event::Landed);
    store
        .writer()
        .write(
            [first, retried, unsuccessful, missing, unfinished, boundary]
                .into_iter()
                .flat_map(|card| card.writes)
                .collect(),
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn preset_delivery_counts_first_verdicts_and_bills_completed_cards() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path().join("fixture.db"), Options::default())
        .await
        .unwrap();
    seed_verdicts(&store).await;
    ingest_codex(&store, dir.path()).await;

    let range = at(1)..at(15);
    let data = read(&store, range.start, range.end, Some(ALPHA)).await;
    let summary = data.summary(range.clone());
    assert_eq!(
        summary.first_verdicts,
        FirstVerdicts {
            total: 4,
            passed: 2
        }
    );
    assert_eq!((summary.completed, summary.retried), (3, 1));
    // Claude costs 100 + 4 * 5. The Codex card costs 40 / 2 for the failure and
    // (32 + 7) / 2 + 13 / 40 + 18 * 2.5 for the resumed thread, floored after summing.
    assert_eq!(
        summary.eqv_per_completed_card,
        DeliveryCost {
            median: Some(102),
            total: Some(204),
            samples: 2
        }
    );
    assert_eq!(
        summary.eqv_per_acceptance_item,
        DeliverySample {
            median: Some(51),
            samples: 2
        }
    );
    let groups = data.groups(repo_ref);
    let codex = groups.iter().find(|row| matches!(&row.profile, DeliveryProfile::Run { provider: Some(p), .. } if p == "codex")).unwrap();
    assert_eq!(
        codex.first_verdicts,
        FirstVerdicts {
            total: 1,
            passed: 0
        }
    );
    assert_eq!(
        codex.eqv_per_completed_card,
        DeliveryCost {
            median: Some(84),
            total: Some(84),
            samples: 1
        }
    );
    let missing = groups
        .iter()
        .find(|row| matches!(&row.profile, DeliveryProfile::Run { model: None, .. }))
        .unwrap();
    assert_eq!(missing.completed, 1);
    assert_eq!(missing.eqv_per_completed_card, DeliveryCost::default());

    // The retry's pass cannot enter a later verdict cohort. Its verified Done can.
    let later = at(2)..at(15);
    let later_summary = read(&store, later.start, later.end, None)
        .await
        .summary(later);
    assert_eq!(
        later_summary.first_verdicts,
        FirstVerdicts {
            total: 3,
            passed: 2
        }
    );
    assert_eq!(
        later_summary.eqv_per_completed_card,
        summary.eqv_per_completed_card
    );
    let early = at(1)..at(8);
    let early_summary = read(&store, early.start, early.end, None)
        .await
        .summary(early);
    assert_eq!(
        early_summary.first_verdicts,
        FirstVerdicts {
            total: 2,
            passed: 1
        }
    );
    assert_eq!(early_summary.completed, 1);
    assert_eq!(early_summary.eqv_per_completed_card.total, Some(120));
    store.close().await.unwrap();
}

async fn seed_profiles(work: &Store, personal: &Store) {
    let fallback = json!({"preset_first": "priority", "preset": "economy", "session_model": CLAUDE, "session_effort": "low"});

    let mut selected = Card::new(1, ALPHA);
    selected.claim(at(0), &fallback);
    selected.spawn(
        at(0),
        SpawnMode::Fresh,
        "claude",
        "shared-id",
        Some("economy"),
    );
    selected.exit(at(1), Exit::Ok);
    selected.verdict(at(2), RunResult::Pass);
    selected.apply(at(3), &Event::Landed);
    selected
        .writes
        .extend(usage("claude", "shared-id", CLAUDE, at(0), 40, 0));

    let mut mixed = Card::new(2, ALPHA);
    mixed.claim(at(0), &fallback);
    mixed.spawn(at(0), SpawnMode::Fresh, "claude", "mixed", Some("economy"));
    mixed.exit(at(1), Exit::Ok);
    mixed.verdict(at(2), RunResult::Fail);
    mixed.verdict(at(3), RunResult::Fail);
    mixed.apply(at(4), &Event::User(UserCommand::Requeue));
    mixed.claim(
        at(5),
        &json!({"preset": "alternate", "session_effort": "medium"}),
    );
    mixed.spawn(at(5), SpawnMode::Fresh, "codex", "mixed", Some("alternate"));
    mixed.exit(at(6), Exit::Ok);
    mixed.verdict(at(7), RunResult::Pass);
    mixed.apply(at(8), &Event::Landed);
    mixed
        .writes
        .extend(usage("claude", "mixed", CLAUDE, at(0), 30, 0));
    mixed
        .writes
        .extend(usage("codex", "mixed", CODEX, at(5), 40, 0));
    work.writer()
        .write([selected.writes, mixed.writes].concat())
        .await
        .unwrap();

    // The other identity can have the same repository, card and transcript keys.
    let mut other = Card::new(1, ALPHA);
    other.claim(at(0), &json!({"session_model": CLAUDE}));
    other.spawn(
        at(0),
        SpawnMode::Fresh,
        "claude",
        "shared-id",
        Some("personal"),
    );
    other.exit(at(1), Exit::Ok);
    other.verdict(at(2), RunResult::Pass);
    other.apply(at(3), &Event::Landed);
    other
        .writes
        .extend(usage("claude", "shared-id", CLAUDE, at(0), 777, 0));
    personal.writer().write(other.writes).await.unwrap();
}

#[tokio::test]
async fn preset_delivery_uses_recorded_fallbacks_and_groups_mixed_cards_once() {
    let dir = tempfile::tempdir().unwrap();
    let work = Store::open(dir.path().join("work.db"), Options::default())
        .await
        .unwrap();
    let personal = Store::open(dir.path().join("personal.db"), Options::default())
        .await
        .unwrap();
    seed_profiles(&work, &personal).await;

    let range = at(0)..at(10);
    let data = read(&work, range.start, range.end, Some(ALPHA)).await;
    let groups = data.groups(repo_ref);
    assert_eq!(
        groups,
        [
            ReflectDeliveryGroup {
                repo: repo_ref(ALPHA),
                profile: DeliveryProfile::Run {
                    provider: Some("claude".to_owned()),
                    model: Some(CLAUDE.to_owned()),
                    effort: Some("low".to_owned()),
                    preset: Some("economy".to_owned())
                },
                first_verdicts: FirstVerdicts {
                    total: 2,
                    passed: 1
                },
                completed: 1,
                eqv_per_completed_card: DeliveryCost {
                    median: Some(40),
                    total: Some(40),
                    samples: 1
                },
            },
            ReflectDeliveryGroup {
                repo: repo_ref(ALPHA),
                profile: DeliveryProfile::Mixed,
                first_verdicts: FirstVerdicts::default(),
                completed: 1,
                eqv_per_completed_card: DeliveryCost {
                    median: Some(50),
                    total: Some(50),
                    samples: 1
                },
            },
        ]
    );
    let total = data.summary(range.clone());
    assert_eq!(total.completed, 2);
    assert_eq!(
        total.eqv_per_completed_card,
        DeliveryCost {
            median: Some(45),
            total: Some(90),
            samples: 2
        }
    );
    let other = read(&personal, range.start, range.end, Some(ALPHA))
        .await
        .summary(range);
    assert_eq!(
        other.first_verdicts,
        FirstVerdicts {
            total: 1,
            passed: 1
        }
    );
    assert_eq!(other.completed, 1);
    assert_eq!(
        other.eqv_per_completed_card,
        DeliveryCost {
            median: Some(777),
            total: Some(777),
            samples: 1
        }
    );
    work.close().await.unwrap();
    personal.close().await.unwrap();
}

#[test]
fn delivery_bins_keep_missing_phase_samples_out_of_the_median() {
    let data = Delivery {
        completions: vec![
            Completion {
                row: CompletionSample {
                    item: "first".to_owned(),
                    repo: ALPHA.to_owned(),
                    completed_ms: at(0),
                    attempts: 2,
                    queue_ms: Some(0),
                    agent_ms: None,
                    checks_ms: Some(30),
                    tokens: None,
                },
                profile: unavailable_profile(),
                eqv: Some(1600),
                acceptance_eqv: Some(800),
            },
            Completion {
                row: CompletionSample {
                    item: "second".to_owned(),
                    repo: ALPHA.to_owned(),
                    completed_ms: at(1),
                    attempts: 1,
                    queue_ms: None,
                    agent_ms: Some(20),
                    checks_ms: None,
                    tokens: None,
                },
                profile: unavailable_profile(),
                eqv: None,
                acceptance_eqv: None,
            },
        ],
        verdicts: Vec::new(),
    };
    let first = data.summary(at(0)..at(1));
    let second = data.summary(at(1)..at(2));
    let empty = data.summary(at(2)..at(3));
    assert_eq!((first.completed, first.retried), (1, 1));
    assert_eq!((second.completed, second.retried), (1, 0));
    assert_eq!(empty.completed, 0);
    assert_eq!(
        first.queue_ms,
        DeliverySample {
            median: Some(0),
            samples: 1
        }
    );
    assert_eq!(first.agent_ms, DeliverySample::default());
    assert_eq!(
        second.agent_ms,
        DeliverySample {
            median: Some(20),
            samples: 1
        }
    );
    let total = data.summary(at(0)..at(3));
    assert_eq!(
        total.completed,
        first.completed + second.completed + empty.completed
    );
    assert_eq!(
        total.checks_ms,
        DeliverySample {
            median: Some(30),
            samples: 1
        }
    );
    assert_eq!(total.queue_ms, first.queue_ms);
    assert_eq!(
        total.eqv_per_acceptance_item,
        DeliverySample {
            median: Some(800),
            samples: 1
        }
    );
    assert_eq!(first.eqv_per_acceptance_item, total.eqv_per_acceptance_item);
    assert_eq!(second.eqv_per_acceptance_item, DeliverySample::default());
}
