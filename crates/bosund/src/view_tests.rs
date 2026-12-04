//! The read methods and restart-item of #70 over a served state: two identities, each with a
//! local-file board, their stores written as the loop writes them; and the same methods on a
//! fake Projects v2 board (#111) and on an own board (#300).

pub(crate) mod batch_check;
mod card_cost;

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use bosun_api::rpc::code;
use bosun_config::SystemProbe;
use bosun_core::{Ctx, Event, Item, ItemId, SpawnMode, Stepped, step};
use bosun_queue::{Card, Column, LocalFile, Queue};
use bosun_store::{
    CardActor, CardColumn, CardOrigin, LimitWindow, NewCard, NewItem, RunStart, Snapshot,
    WindowSource, Write,
};
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::api::{Answer, Connection, handle_line};
use crate::state::{self, State};

pub(crate) const TOKEN: &str = "bosun-operator-view-tests";
const T0: i64 = 1_800_000_000_000;

fn body(verdict: Option<&str>, prose: &str) -> String {
    match verdict {
        Some(v) => format!("{prose}\n\n```bosun\nverdict = \"{v}\"\n```\n"),
        None => prose.to_owned(),
    }
}

fn card(id: u64, column: Column, verdict: Option<&str>, prose: &str) -> Card {
    Card {
        id: bosun_queue::ItemId(id),
        title: format!("Card {id}"),
        column,
        body: body(verdict, prose),
        labels: Vec::new(),
        draft: false,
        closed: false,
        comments: Vec::new(),
        blocked_by: Vec::new(),
    }
}

pub(crate) struct World {
    dir: TempDir,
    pub(crate) state: State,
}

/// A machine-scope device: one holder at a time, shared by every identity.
const RIG: &str = "[resource.rig]\nkind = 'device'\n";

impl World {
    async fn new() -> Self {
        Self::with_config("").await
    }

    /// A world whose configuration also has `resources` (TOML): its lease manager has them,
    /// journalled in the world's directory. With none, it has a manager of no resource.
    pub(crate) async fn with_resources(resources: &str) -> Self {
        Self::with_config(resources).await
    }

    async fn with_config(extra: &str) -> Self {
        Self::with_queue(extra, false).await
    }

    async fn with_codex_presets(presets: &str, repo_keys: &str) -> Self {
        let world = Self::new().await;
        let home = world.dir.path().join("codex");
        std::fs::create_dir(&home).unwrap();
        let text = std::fs::read_to_string(world.dir.path().join("config.toml"))
            .unwrap()
            .replace(
                "[identity.a]\n",
                &format!("[identity.a]\ncodex_home = '{}'\n", home.display()),
            )
            .replace("[repo.alpha]\n", &format!("[repo.alpha]\n{repo_keys}"));
        let mut config =
            bosun_config::parse(&format!("{text}\n{presets}"), &SystemProbe::new()).unwrap();
        config.repos.get_mut("alpha").unwrap().worktree = Some(bosun_config::Worktree::at(
            world.dir.path().join("worktrees"),
        ));
        world.reload(config).await;
        world
    }

    pub(crate) fn config(&self) -> bosun_config::Config {
        bosun_config::load(&self.dir.path().join("config.toml"), &SystemProbe::new()).unwrap()
    }

    #[cfg(feature = "web")]
    pub(crate) fn config_path(&self) -> PathBuf {
        self.dir.path().join("config.toml")
    }

    pub(crate) async fn reload(&self, config: bosun_config::Config) {
        let (tx, mut rx) = tokio::sync::watch::channel(std::sync::Arc::new(config));
        rx.mark_changed();
        drop(tx);
        state::follow_config(&self.state, rx).await;
    }

    pub(crate) async fn with_queue(extra: &str, own_board: bool) -> Self {
        Self::with_repos(extra, own_board, &[("alpha", "a"), ("beta", "b")]).await
    }

    pub(crate) async fn with_repos(extra: &str, own_board: bool, repos: &[(&str, &str)]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        let mut config = String::new();
        for identity in ["a", "b"] {
            let claude = d.join(identity).join("claude");
            std::fs::create_dir_all(claude.join("projects")).unwrap();
            let _ = write!(
                config,
                "[identity.{identity}]\nclaude_config_dir = '{}'\ndatabase = '{}'\n\
                 author_allowlist = ['me']\n\n",
                claude.display(),
                d.join(identity).join("bosun.db").display(),
            );
        }
        for &(repo, identity) in repos {
            std::fs::create_dir_all(d.join(repo)).unwrap();
            let queue = if own_board {
                "{ kind = 'board' }".to_owned()
            } else {
                format!(
                    "{{ kind = 'local_file', file = '{}' }}",
                    d.join(format!("{repo}.toml")).display()
                )
            };
            let _ = write!(
                config,
                "[repo.{repo}]\npath = '{}'\nidentity = '{identity}'\n\
                 queue = {queue}\n\
                 model = 'opus'\n\n",
                d.join(repo).display(),
            );
        }
        config.push_str(extra);
        let path = d.join("config.toml");
        std::fs::write(&path, config).unwrap();
        let config = bosun_config::load(&path, &SystemProbe::new()).unwrap();
        let identities = state::open(&config, "view-epoch", crate::events::Options::default())
            .await
            .map_err(|(_, e)| e)
            .unwrap();
        let leases = if config.resources.is_empty() {
            crate::leases::Leases::none()
        } else {
            let journal = crate::leases::journal_path(&d.join("state").join("bosun.token"));
            crate::leases::Leases::new(&config, &journal).unwrap()
        };
        let world = Self {
            state: State {
                started_ms: T0,
                runners: crate::executor::provider::Runners::default(),
                identities,
                credentials: crate::agent::Credentials::default(),
                control: crate::control::Control::with_token(TOKEN, None),
                leases: std::sync::Arc::new(leases),
                gh: std::path::PathBuf::from("gh"),
                blockers: std::sync::Arc::default(),
            },
            dir,
        };
        if !own_board {
            world.board(
                "alpha",
                &[
                    card(1, Column::Ready, Some("true"), "Good."),
                    card(2, Column::Ready, None, "No contract block."),
                    card(3, Column::InProgress, Some("true"), "In flight."),
                ],
            );
            world.board(
                "beta",
                &[card(7, Column::Ready, Some("true"), "Beta's own.")],
            );
        }
        world
    }

    fn board_path(&self, repo: &str) -> PathBuf {
        self.dir.path().join(format!("{repo}.toml"))
    }

    fn board(&self, repo: &str, cards: &[Card]) {
        std::fs::write(self.board_path(repo), LocalFile::render(cards)).unwrap();
    }

    fn cards(&self, repo: &str) -> Vec<Card> {
        LocalFile::new(self.board_path(repo))
            .poll(None)
            .unwrap()
            .cards
    }

    /// Writes alpha#3 as the loop does: claimed, a snapshot of its card, running with a
    /// session.
    async fn claim_three(&self) -> String {
        self.claim_three_as("claude", true).await
    }

    async fn claim_three_as(&self, provider: &str, spawned: bool) -> String {
        let served = &self.state.identities["a"];
        let id = ItemId::new("alpha#3");
        let go =
            |item: &Item, event: &Event| -> Stepped { step(item, event, &Ctx::at(T0)).unwrap() };
        let claimed = go(&Item::new(id.clone()), &Event::Claim);
        let running = go(&claimed.item, &Event::ClaimConfirmed);
        let card = self
            .cards("alpha")
            .into_iter()
            .find(|c| c.id.0 == 3)
            .unwrap();
        let snapshot = bosun_queue::Snapshot::take(&card, |c| c.author == "me").unwrap();
        let transition = |stepped: &Stepped| Write::Transition {
            stepped: stepped.clone(),
            at_ms: T0 + i64::from(stepped.transition.key.seq),
        };
        let contract_json = if spawned {
            "{}".to_owned()
        } else {
            json!({"session_provider": provider}).to_string()
        };
        let mut writes = vec![
            Write::Item(NewItem {
                item: id.clone(),
                name: served.repos.snapshot().list[0].0.clone(),
                repo: served.repos.snapshot().list[0].1.key.clone(),
                card_key: Some("3".to_owned()),
                at_ms: T0,
            }),
            transition(&claimed),
            Write::Snapshot(Snapshot {
                item: id.clone(),
                key: "alpha#3/claim".to_owned(),
                taken_ms: T0,
                hash: snapshot.hash.clone(),
                body: snapshot.body,
                contract_json,
                comments_json: "[]".to_owned(),
                config_hash: None,
                policy_hash: None,
                base_sha: Some("base".to_owned()),
                branch: Some("main".to_owned()),
                base_refs_json: None,
                base_stash_json: None,
            }),
            transition(&running),
        ];
        if spawned {
            writes.push(Write::Run(RunStart {
                item: id,
                attempt: 1,
                spawn: 1,
                mode: SpawnMode::Fresh,
                provider: provider.to_owned(),
                session_key: "session-3".to_owned(),
                started_ms: T0 + 10,
                start_sha: None,
                effort: None,
                preset: None,
            }));
        }
        served.store.writer().write(writes).await.unwrap();
        snapshot.hash
    }

    /// Calls `method` through the daemon's line handler.
    pub(crate) async fn call(&self, method: &str, params: Value) -> Result<Value, Value> {
        let line = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
        match handle_line(&self.state, &mut Connection::default(), &line.to_string()).await {
            Answer::Reply(Some(response)) => {
                let response = serde_json::to_value(response).unwrap();
                match response.get("result") {
                    Some(result) => Ok(result.clone()),
                    None => Err(response["error"].clone()),
                }
            }
            other => panic!("{other:?}"),
        }
    }

    pub(crate) async fn ok(&self, method: &str, params: Value) -> Value {
        self.call(method, params.clone())
            .await
            .unwrap_or_else(|e| panic!("{method} {params}: {e}"))
    }

    async fn refused(&self, method: &str, params: Value) -> i64 {
        let error = self.call(method, params).await.unwrap_err();
        error["code"].as_i64().unwrap()
    }

    pub(crate) async fn close(self) {
        state::shut_down(self.state.identities).await;
    }
}

fn repo_names(view: &Value) -> Vec<&str> {
    view["repos"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["repo"].as_str().unwrap())
        .collect()
}

/// #70: the queue of an identity holds its own repositories only; another identity's is
/// refused by name, for the board and for the lint (`mutant_api_queue_other_identity` lets
/// identity `a` read `beta`).
#[tokio::test]
async fn a_queue_holds_only_the_identitys_repositories() {
    let world = World::new().await;
    let view = world.ok("queue.get", json!({"identity": "a"})).await;
    assert_eq!(repo_names(&view), ["alpha"]);
    assert!(!view.to_string().contains("Beta's own"), "{view}");
    assert_eq!(
        world
            .refused("queue.get", json!({"identity": "a", "repo": "beta"}))
            .await,
        i64::from(code::INVALID_PARAMS)
    );
    assert_eq!(
        world
            .refused(
                "queue.lint",
                json!({"identity": "a", "repo": "beta", "card": 7})
            )
            .await,
        i64::from(code::INVALID_PARAMS)
    );
    let view = world.ok("queue.get", json!({"identity": "b"})).await;
    assert_eq!(repo_names(&view), ["beta"]);
    world.close().await;
}

#[tokio::test]
async fn the_queue_view_names_the_board_kind() {
    let world = World::with_queue("", true).await;
    for (identity, id, column, title) in [
        ("a", 1, CardColumn::Ready, "Ready to run"),
        ("a", 2, CardColumn::Done, "Already finished"),
        ("b", 1, CardColumn::Ready, "Another identity's card"),
    ] {
        world.state.identities[identity]
            .store
            .writer()
            .write(vec![Write::CardCreated(NewCard {
                key: format!("fixture:{id}"),
                id: Some(id),
                repo: "alpha".to_owned(),
                title: title.to_owned(),
                body: body(Some("true"), "A test card."),
                column,
                labels: Vec::new(),
                origin: CardOrigin::Import,
                origin_key: None,
                actor: CardActor::User,
                at_ms: T0,
            })])
            .await
            .unwrap();
    }

    let view = world
        .ok("queue.get", json!({"identity": "a", "repo": "alpha"}))
        .await;
    assert_eq!(view["repos"][0]["queue"], "board");
    assert_eq!(card_of(&view, "Ready", 1)["title"], "Ready to run");
    assert_eq!(card_of(&view, "Done", 2)["title"], "Already finished");
    let overview = world.ok("status.overview", json!({"identity": "a"})).await;
    assert_eq!(overview["repos"][0]["queue"], "board");
    assert!(overview["repos"][0].get("queue_source").is_none());
    world.close().await;
}

pub(crate) fn card_of<'a>(view: &'a Value, column: &str, card: u64) -> &'a Value {
    view["repos"][0]["columns"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["column"] == column)
        .and_then(|c| {
            c["cards"]
                .as_array()
                .unwrap()
                .iter()
                .find(|x| x["card"] == card)
        })
        .unwrap_or_else(|| panic!("no card {card} in {column}: {view}"))
}

/// A reload adds a second preset that the card names. Both queue reads report the lint error.
/// `mutant_api_presets_at_start` leaves the card claimable.
#[tokio::test]
async fn queue_lint_reads_the_presets_in_force() {
    use std::sync::Arc;

    let world =
        World::with_config("[identity.a.preset.medium]\nprovider = 'claude'\nmodel = 'sonnet'\n")
            .await;
    let mut cards = world.cards("alpha");
    cards[0].labels = vec!["high".into(), "medium".into()];
    world.board("alpha", &cards);
    let params = json!({"identity": "a", "repo": "alpha", "card": 1});
    let lint = world.ok("queue.lint", params.clone()).await;
    assert_eq!(lint["claimable"], true);
    assert_eq!(lint["findings"], json!([]));

    let config_path = world.dir.path().join("config.toml");
    let probe = SystemProbe::new();
    let start = bosun_config::load(&config_path, &probe).unwrap();
    let updated = format!(
        "{}\n[identity.a.preset.high]\nprovider = 'claude'\nmodel = 'opus'\n",
        std::fs::read_to_string(&config_path).unwrap()
    );
    std::fs::write(&config_path, updated).unwrap();
    let (tx, rx) = tokio::sync::watch::channel(Arc::new(start));
    tx.send(Arc::new(bosun_config::load(&config_path, &probe).unwrap()))
        .unwrap();
    drop(tx);
    state::follow_config(&world.state, rx).await;

    let lint = world.ok("queue.lint", params).await;
    assert_eq!(lint["claimable"], false);
    assert_eq!(
        lint["findings"],
        json!([{
            "severity": "error",
            "message": "the labels `high` and `medium` both name a preset; keep one"
        }])
    );
    let view = world.ok("queue.get", json!({"identity": "a"})).await;
    assert_eq!(card_of(&view, "Ready", 1)["lint"], lint["findings"]);
    world.close().await;
}

#[tokio::test]
async fn queue_explain_names_each_setting_and_its_source() {
    let world = World::with_config(
        "[repo.alpha.verdict]\ntimeout = '20m'\n\
         [identity.a.preset.medium]\nprovider = 'claude'\nmodel = 'sonnet'\neffort = 'medium'\n\
         [identity.a.preset.high]\nprovider = 'claude'\nmodel = 'preset-model'\neffort = 'high'\n\
         [budget]\nitem_eqv = 5_000_000\n",
    )
    .await;
    let mut config = world.config();
    let repo = config.repos.get_mut("alpha").unwrap();
    repo.effort = Some("low".into());
    repo.verdict.timeout = std::time::Duration::from_mins(45);
    world.reload(config).await;

    let mut cards = world.cards("alpha");
    cards[0].labels.push("high".into());
    cards[0].body = "Run a test.\n\n```bosun\nverdict = 'true'\nmodel = 'card-model'\n\
                     budget = { wall = '3h' }\n```"
        .into();
    world.board("alpha", &cards);
    let explain = world
        .ok(
            "queue.explain",
            json!({"identity": "a", "repo": "alpha", "card": 1}),
        )
        .await;
    assert_eq!(
        explain,
        json!({
            "repo": "alpha",
            "card": 1,
            "item": "alpha#1",
            "claimable": true,
            "findings": [],
            "settings": [
                {"key": "preset", "value": "high", "source": "`identity.a.preset.high` (the card's label)"},
                {"key": "provider", "value": "claude", "source": "`identity.a.preset.high.provider` (the card's label)"},
                {"key": "model", "value": "card-model", "source": "the card's `model`"},
                {"key": "effort", "value": "high", "source": "`identity.a.preset.high.effort` (the card's label)"},
                {"key": "verdict-timeout", "value": "45m", "source": "`repo.alpha.verdict.timeout`"},
                {"key": "budget.eqv", "value": "5000000", "source": "`[budget] item_eqv`"},
                {"key": "budget.wall", "value": "3h", "source": "the card's `budget.wall`"},
                {"key": "landing", "value": "local", "source": "`repo.alpha.landing.mode`"}
            ]
        })
    );
    world.close().await;
}

#[tokio::test]
async fn queue_explain_says_which_candidate_runs_now() {
    let mut world = World::with_codex_presets(
        "[identity.a.preset.night]\nprovider = 'codex'\nmodel = 'gpt'\nfallback = ['deep']\n\
         [identity.a.preset.deep]\nprovider = 'claude'\nmodel = 'opus'\n",
        "",
    )
    .await;
    world
        .state
        .runners
        .providers
        .insert("codex".to_owned(), PathBuf::from("fake-codex"));
    let mut cards = world.cards("alpha");
    cards[0].labels.push("night".into());
    world.board("alpha", &cards);

    let params = json!({"identity": "a", "repo": "alpha", "card": 1});
    let reset = crate::executor::now_ms() + 3_600_000;
    for (held, value, source) in [
        (None, "night (codex, gpt)", "the card's preset"),
        (
            Some("codex"),
            "deep (claude, opus)",
            "the first candidate whose account is free",
        ),
        (
            Some("claude"),
            "night (codex, gpt)",
            "every candidate's account is held",
        ),
    ] {
        if let Some(provider) = held {
            world.state.control.set_limit("a", provider, reset);
        }
        let explain = world.ok("queue.explain", params.clone()).await;
        assert_eq!(explain["claimable"], true, "{explain}");
        let rows = explain["settings"].as_array().unwrap();
        let fallback = rows
            .iter()
            .position(|row| row["key"] == "fallback")
            .unwrap();
        assert_eq!(rows[fallback]["value"], "deep (claude, opus)");
        assert_eq!(
            rows[fallback + 1],
            json!({"key": "runs-now", "value": value, "source": source})
        );
    }
    world.close().await;
}

#[tokio::test]
async fn queue_explain_uses_the_repository_priority_for_unlabelled_cards() {
    let mut world = World::with_codex_presets(
        "[identity.a.preset.night]\nprovider = 'codex'\nmodel = 'gpt'\nfallback = ['deep']\n\
         [identity.a.preset.deep]\nprovider = 'claude'\nmodel = 'opus'\n\
         [identity.a.preset.quick]\nprovider = 'claude'\nmodel = 'sonnet'\n",
        "preset = 'night'\nfallback = ['quick', 'deep']\n",
    )
    .await;
    world
        .state
        .runners
        .providers
        .insert("codex".to_owned(), PathBuf::from("fake-codex"));
    let params = json!({"identity": "a", "repo": "alpha", "card": 1});
    let explain = world.ok("queue.explain", params.clone()).await;
    assert_eq!(
        explain["settings"][5],
        json!({
            "key": "runs-now", "value": "night (codex, gpt)",
            "source": "`identity.a.preset.night` (`repo.alpha.preset`)"
        })
    );

    world
        .state
        .control
        .set_limit("a", "codex", crate::executor::now_ms() + 3_600_000);
    let mut cards = world.cards("alpha");
    for (label, fallback, source, selected) in [
        (
            None,
            "quick (claude, sonnet), deep (claude, opus)",
            "`repo.alpha.fallback`",
            "quick (claude, sonnet)",
        ),
        (
            Some("night"),
            "deep (claude, opus)",
            "`identity.a.preset.night.fallback`",
            "deep (claude, opus)",
        ),
    ] {
        cards[0].labels = label.into_iter().map(str::to_owned).collect();
        world.board("alpha", &cards);
        let explain = world.ok("queue.explain", params.clone()).await;
        assert_eq!(explain["claimable"], true, "{explain}");
        assert_eq!(
            explain["settings"][4],
            json!({"key": "fallback", "value": fallback, "source": source})
        );
        assert_eq!(
            explain["settings"][5],
            json!({
                "key": "runs-now", "value": selected,
                "source": "the first candidate whose account is free"
            })
        );
    }
    world.close().await;
}

#[tokio::test]
async fn queue_explain_warns_about_a_refused_fallback() {
    let world = World::with_codex_presets(
        "[identity.a.preset.deep]\nprovider = 'claude'\nmodel = 'opus'\nfallback = ['night']\n\
         [identity.a.preset.night]\nprovider = 'codex'\nmodel = 'gpt'\n",
        "",
    )
    .await;
    let mut cards = world.cards("alpha");
    cards[0].labels.push("deep".into());
    world.board("alpha", &cards);

    let explain = world
        .ok(
            "queue.explain",
            json!({"identity": "a", "repo": "alpha", "card": 1}),
        )
        .await;
    assert_eq!(explain["claimable"], true, "{explain}");
    let findings = explain["findings"].as_array().unwrap();
    assert_eq!(findings.len(), 1, "{findings:?}");
    assert_eq!(findings[0]["severity"], "warning");
    let message = findings[0]["message"].as_str().unwrap();
    assert!(
        message.contains("fallback preset `night`") && message.contains("was not found on PATH"),
        "{message}"
    );
    let rows = explain["settings"].as_array().unwrap();
    assert!(
        rows.iter()
            .all(|row| row["key"] != "fallback" && row["key"] != "runs-now")
    );
    world.close().await;
}

#[tokio::test]
async fn queue_lint_tells_the_providers_refusal() {
    let world =
        World::with_config("[identity.a.preset.medium]\nprovider = 'claude'\nmodel = 'sonnet'\n")
            .await;
    let mut cards = world.cards("alpha");
    cards[0].body = "Run a test.\n\n```bosun\nverdict = 'true'\nrunner = 'codex'\n```".into();
    world.board("alpha", &cards);
    let params = json!({"identity": "a", "repo": "alpha", "card": 1});
    let lint = world.ok("queue.lint", params.clone()).await;
    assert_eq!(lint["claimable"], false);
    assert_eq!(
        lint["findings"],
        json!([{
            "severity": "error",
            "message": "the preset `medium` runs under the provider `claude` and the card's `runner` \
                        names `codex` (the identity `a` has no preset of `codex`); label the card with \
                        a preset of `codex`, drop one, or make them name the same provider"
        }])
    );
    let explain = world.ok("queue.explain", params).await;
    assert_eq!(explain["claimable"], false);
    assert_eq!(explain["findings"], lint["findings"]);
    assert_eq!(explain["settings"][1]["value"], "claude");
    let view = world.ok("queue.get", json!({"identity": "a"})).await;
    assert_eq!(card_of(&view, "Ready", 1)["lint"], lint["findings"]);
    world.close().await;
}

#[tokio::test]
async fn queue_explain_of_a_card_without_a_contract_has_findings_and_no_settings() {
    let world = World::new().await;
    let mut cards = world.cards("alpha");
    cards[1].column = Column::Backlog;
    world.board("alpha", &cards);
    let explain = world
        .ok(
            "queue.explain",
            json!({"identity": "a", "repo": "alpha", "card": 2}),
        )
        .await;
    assert_eq!(explain["claimable"], false);
    assert_eq!(explain["settings"], json!([]));
    assert_eq!(
        explain["findings"],
        json!([{"severity": "error", "message": "the body has no ```bosun block"}])
    );
    world.close().await;
}

/// The board in every column with each card's state, snapshot hash, pending edit and the lint
/// of Ready cards; the lint of one card; the item's detail and session; the Overview.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn the_read_methods_show_the_board_the_item_and_its_session() {
    let world = World::new().await;
    let hash = world.claim_three().await;

    let view = world
        .ok("queue.get", json!({"identity": "a", "repo": "alpha"}))
        .await;
    let columns: Vec<&str> = view["repos"][0]["columns"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["column"].as_str().unwrap())
        .collect();
    assert_eq!(
        columns,
        [
            "Backlog",
            "Ready",
            "In progress",
            "Verify",
            "Done",
            "Needs you"
        ]
    );
    assert!(view["repos"][0]["hash"].is_string());
    let three = card_of(&view, "In progress", 3);
    assert_eq!(three["state"], "running");
    assert_eq!(three["snapshot_hash"], hash.as_str());
    assert_eq!(three["edit_pending"], false);
    assert_eq!(card_of(&view, "Ready", 1)["lint"], json!([]));
    let bad = &card_of(&view, "Ready", 2)["lint"];
    assert_eq!(bad[0]["severity"], "error", "{bad}");

    // An edit of the card in flight waits for its next claim.
    let mut cards = world.cards("alpha");
    cards[2].body = body(Some("true"), "In flight, edited.");
    world.board("alpha", &cards);
    let view = world.ok("queue.get", json!({"identity": "a"})).await;
    assert_eq!(card_of(&view, "In progress", 3)["edit_pending"], true);

    let lint = world
        .ok(
            "queue.lint",
            json!({"identity": "a", "repo": "alpha", "card": 2}),
        )
        .await;
    assert_eq!(lint["claimable"], false);
    assert_eq!(lint["item"], "alpha#2");
    assert_eq!(
        world
            .refused(
                "queue.lint",
                json!({"identity": "a", "repo": "alpha", "card": 99})
            )
            .await,
        i64::from(code::NOT_FOUND)
    );

    let item = world
        .ok("item.get", json!({"identity": "a", "item": "alpha#3"}))
        .await;
    assert_eq!(item["state"], "running");
    assert_eq!(item["attempt"], 1);
    assert_eq!(item["snapshot"]["hash"], hash.as_str());
    assert_eq!(item["transitions"].as_array().unwrap().len(), 2);
    assert_eq!(item["attempts"][0]["sessions"][0]["session"], "session-3");
    // Another identity's store does not hold it.
    assert_eq!(
        world
            .refused("item.get", json!({"identity": "b", "item": "alpha#3"}))
            .await,
        i64::from(code::NOT_FOUND)
    );

    for ask in [
        json!({"identity": "a", "item": "alpha#3"}),
        json!({"identity": "a", "session": "session-3"}),
    ] {
        let session = world.ok("session.get", ask).await;
        assert_eq!(session["running"], true);
        assert_eq!(
            (session["attempt"].clone(), session["spawn"].clone()),
            (json!(1), json!(1))
        );
    }
    assert_eq!(
        world
            .refused(
                "session.get",
                json!({"identity": "b", "session": "session-3"})
            )
            .await,
        i64::from(code::NOT_FOUND)
    );
    assert_eq!(
        world.refused("session.get", json!({"identity": "a"})).await,
        i64::from(code::INVALID_PARAMS)
    );

    let overview = world.ok("status.overview", json!({"identity": "a"})).await;
    let alpha = &overview["repos"][0];
    assert_eq!(alpha["state"], "working");
    assert_eq!(alpha["current"]["item"], "alpha#3");
    assert_eq!(alpha["current"]["attempt"], 1);
    assert!(alpha.get("hold").is_none(), "{alpha}");
    assert_eq!(overview["events"]["epoch"], "view-epoch");
    world.state.control.pause("a", Some("alpha"));
    let overview = world.ok("status.overview", json!({"identity": "a"})).await;
    assert_eq!(overview["repos"][0]["hold"], "pause");
    let beta = world.ok("status.overview", json!({"identity": "b"})).await;
    assert_eq!(beta["repos"][0]["state"], "idle");
    world.close().await;
}

/// An account's windows ahead and its hold appear in its own identity's overview, in reset
/// order, and nowhere in another identity's (#10, #2).
#[tokio::test]
async fn the_overview_shows_an_accounts_windows_and_hold_to_its_own_identity_only() {
    let world = World::new().await;
    let now = crate::overview::now_ms();
    let window = |kind: &str, start_ms: i64, reset_ms: i64| {
        Write::LimitWindow(LimitWindow {
            provider: "claude".to_owned(),
            kind: kind.to_owned(),
            start_ms,
            reset_ms,
            source: WindowSource::Reported,
        })
    };
    let five = now + 3_600_000;
    let seven = now + 3 * 86_400_000;
    world.state.identities["a"]
        .store
        .writer()
        .write(vec![
            window("seven_day", now - 600_000, seven),
            window("five_hour", now - 600_000, five),
            window("five_hour", now - 7_200_000, now - 1_000),
        ])
        .await
        .unwrap();
    world.state.control.set_limit("a", "claude", seven);

    let overview = world.ok("status.overview", json!({"identity": "a"})).await;
    assert_eq!(
        overview["accounts"],
        json!([{
            "provider": "claude",
            "held_until_ms": seven,
            "windows": [
                {"kind": "five_hour", "start_ms": now - 600_000, "reset_ms": five, "source": "reported"},
                {"kind": "seven_day", "start_ms": now - 600_000, "reset_ms": seven, "source": "reported"},
            ],
        }]),
        "{overview}"
    );
    assert_eq!(overview["repos"][0]["hold"], "limit");

    let beta = world.ok("status.overview", json!({"identity": "b"})).await;
    assert!(beta.get("accounts").is_none(), "{beta}");
    assert!(beta["repos"][0].get("hold").is_none(), "{beta}");
    world.close().await;
}

/// An account's reserve figure appears in its own identity's overview, the account listed with
/// no window, and nowhere in another identity's (#10, #2).
#[tokio::test]
async fn the_overview_shows_an_accounts_reserve_to_its_own_identity_only() {
    let world = World::new().await;
    let held = crate::control::Reserve {
        share_pct: 20,
        kind: Some("five_hour".to_owned()),
        size_eqv: Some(10_000_000),
        used_eqv: 8_500_000,
        limit_eqv: 8_000_000,
        reported: None,
        held: true,
    };
    world.state.control.set_reserve("a", "claude", Some(held));
    let now = crate::overview::now_ms();
    let reported = crate::control::Reserve {
        share_pct: 20,
        kind: Some("10080m".to_owned()),
        size_eqv: None,
        used_eqv: 0,
        limit_eqv: 0,
        held: true,
        reported: Some(crate::control::Reported {
            window_minutes: 10_080,
            used_bp: 8_312,
            limit_bp: 8_000,
            reset_ms: Some(now + 3_600_000),
            observed_ms: now,
            held: true,
        }),
    };
    world
        .state
        .control
        .set_reserve("a", "codex", Some(reported));

    let overview = world.ok("status.overview", json!({"identity": "a"})).await;
    assert_eq!(
        overview["accounts"],
        json!([{
            "provider": "claude",
            "reserve": {
                "share_pct": 20,
                "kind": "five_hour",
                "size_eqv": "10000000",
                "used_eqv": "8500000",
                "limit_eqv": "8000000",
                "held": true,
            },
        }, {
            "provider": "codex",
            "reserve": {
                "share_pct": 20,
                "kind": "10080m",
                "used_eqv": "0",
                "limit_eqv": "0",
                "held": true,
                "reported": {
                    "window_minutes": 10080,
                    "used_pct": 83.12,
                    "limit_pct": 80,
                    "reset_ms": now + 3_600_000,
                    "observed_ms": now,
                },
            },
        }]),
        "{overview}"
    );
    assert_eq!(overview["repos"][0]["hold"], "reserve");

    let beta = world.ok("status.overview", json!({"identity": "b"})).await;
    assert!(beta.get("accounts").is_none(), "{beta}");
    assert!(beta["repos"][0].get("hold").is_none(), "{beta}");
    world.close().await;
}

fn labels(path: &Path, card: u64) -> Vec<String> {
    LocalFile::new(path)
        .lint_target(bosun_queue::ItemId(card))
        .unwrap()
        .labels
}

/// restart-item takes the operator token, restarts only an item in flight, puts the `restart`
/// label on its card, and writes nothing while the kill switch is thrown.
#[tokio::test]
async fn restart_item_puts_the_label_under_the_operator_token() {
    let world = World::new().await;
    world.claim_three().await;
    let ask =
        |operator: &str, item: &str| json!({"operator": operator, "identity": "a", "item": item});
    assert_eq!(
        world
            .refused("item.restart", json!({"identity": "a", "item": "alpha#3"}))
            .await,
        i64::from(code::UNAUTHORIZED)
    );
    assert_eq!(
        world
            .refused("item.restart", ask("forged", "alpha#3"))
            .await,
        i64::from(code::UNAUTHORIZED)
    );
    assert_eq!(labels(&world.board_path("alpha"), 3), Vec::<String>::new());

    world.state.control.set_killed(true);
    assert_eq!(
        world.refused("item.restart", ask(TOKEN, "alpha#3")).await,
        i64::from(code::FAILED)
    );
    assert_eq!(labels(&world.board_path("alpha"), 3), Vec::<String>::new());
    world.state.control.set_killed(false);

    let result = world.ok("item.restart", ask(TOKEN, "alpha#3")).await;
    assert_eq!(result, json!({"item": "alpha#3", "label": "restart"}));
    assert_eq!(labels(&world.board_path("alpha"), 3), ["restart"]);

    // Not recorded, or not in flight: nothing to restart.
    assert_eq!(
        world.refused("item.restart", ask(TOKEN, "alpha#1")).await,
        i64::from(code::NOT_FOUND)
    );
    assert_eq!(
        world
            .refused(
                "item.restart",
                json!({"operator": TOKEN, "identity": "b", "item": "alpha#3"})
            )
            .await,
        i64::from(code::NOT_FOUND)
    );
    world.close().await;
}

/// The repository the fake Projects v2 board of `alpha` holds the issues of.
const FAKE_REPO: &str = "synthetic-owner/alpha";

/// #111: `queue.get`, `queue.lint` and `item.restart` on a Projects v2 board, through the
/// backend the loop uses (connected on first use, here the fake GitHub): the board in its
/// columns with the lint of Ready cards, one card's lint, and the `restart` label put on the
/// issue of the item in flight.
#[tokio::test]
async fn the_queue_methods_and_restart_item_work_on_a_projects_v2_board() {
    use std::sync::Arc;

    use bosun_queue::ProjectsV2;
    use bosun_queue::projects_v2::fake::{FakeGitHub, FakeItem};
    use bosun_queue::projects_v2::{Binding, ProjectRef};

    use crate::executor::board::{Board, Lazy, Shared, Visibility};

    let world = World::new().await;
    world.claim_three().await;
    let fake = Arc::new(FakeGitHub::new());
    fake.add_project(
        "synthetic-owner",
        1,
        &Column::ALL.map(bosun_queue::Column::name),
    );
    let cards = [
        card(1, Column::Ready, Some("true"), "Good."),
        card(2, Column::Ready, None, "No contract block."),
        card(3, Column::InProgress, Some("true"), "In flight."),
    ];
    for c in &cards {
        fake.issue(FAKE_REPO, c.id.0, |issue| {
            issue.title = format!("{} on GitHub", c.title);
            issue.body.clone_from(&c.body);
            issue.author = Some("me".to_owned());
        });
    }
    let items: Vec<FakeItem<'_>> = cards
        .iter()
        .map(|c| FakeItem::Issue(FAKE_REPO, c.id.0, Some(c.column.name())))
        .collect();
    fake.set_items(0, &items);
    fake.define_label(FAKE_REPO, "restart");
    let connect = fake.clone();
    let queue = Lazy::new(Box::new(move || {
        let binding = Binding::new(FAKE_REPO, [ProjectRef::new("synthetic-owner", 1)], ["me"]);
        Ok(Arc::new(ProjectsV2::connect(connect.clone(), binding)?) as Shared)
    }));
    let board = Board {
        queue: Arc::new(queue),
        idle_backoff: true,
        visibility: Arc::new(Visibility::fixed(false)),
    };
    let repos = &world.state.identities["a"].repos;
    let (_, alpha) = repos.snapshot().list[0].clone();
    repos.insert("alpha", alpha, Ok(board));

    let view = world
        .ok("queue.get", json!({"identity": "a", "repo": "alpha"}))
        .await;
    assert!(view["repos"][0]["error"].is_null(), "{view}");
    assert_eq!(card_of(&view, "Ready", 1)["title"], "Card 1 on GitHub");
    assert_eq!(card_of(&view, "In progress", 3)["state"], "running");
    assert_eq!(card_of(&view, "Ready", 1)["lint"], json!([]));
    assert_eq!(card_of(&view, "Ready", 2)["lint"][0]["severity"], "error");

    let lint = world
        .ok(
            "queue.lint",
            json!({"identity": "a", "repo": "alpha", "card": 2}),
        )
        .await;
    assert_eq!(lint["claimable"], false, "{lint}");
    let lint = world
        .ok(
            "queue.lint",
            json!({"identity": "a", "repo": "alpha", "card": 1}),
        )
        .await;
    assert_eq!(lint["claimable"], true, "{lint}");

    let ask = json!({"operator": TOKEN, "identity": "a", "item": "alpha#3"});
    let result = world.ok("item.restart", ask).await;
    assert_eq!(result, json!({"item": "alpha#3", "label": "restart"}));
    assert_eq!(fake.issue_now(FAKE_REPO, 3).labels, ["restart"]);
    // The local file of the configuration is not the board any more.
    assert_eq!(labels(&world.board_path("alpha"), 3), Vec::<String>::new());
    assert_eq!(
        fake.count("Resolve"),
        1,
        "connected once: {:?}",
        fake.requests()
    );
    world.close().await;
}

#[tokio::test]
async fn lint_warns_about_an_unread_providers_eqv_budget() {
    let world = World::new().await;
    let budget = "Item.\n\n```bosun\nverdict = 'true'\nrunner = 'codex'\nmodel = 'gpt'\n\
                  budget = { eqv = '2M', wall = '2h' }\n```";
    let agy_budget = budget.replace("runner = 'codex'", "runner = 'agy'");
    let agy = card(1, Column::Ready, None, &agy_budget);
    let claude = card(
        2,
        Column::Ready,
        None,
        &budget.replace("runner = 'codex'", "runner = 'claude'"),
    );
    let wall_only = card(
        3,
        Column::Ready,
        None,
        &agy_budget.replace("eqv = '2M', ", ""),
    );
    let codex = card(4, Column::Ready, None, budget);
    world.board("alpha", &[agy, claude, wall_only, codex]);

    for n in 1..=4 {
        let lint = world
            .ok(
                "queue.lint",
                json!({"identity": "a", "repo": "alpha", "card": n}),
            )
            .await;
        assert_eq!(lint["claimable"], n == 2, "{lint}");
        let warnings: Vec<_> = lint["findings"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|finding| finding["severity"] == "warning")
            .cloned()
            .collect();
        let expected = if n == 1 {
            vec![
                json!({"severity": "warning", "message": "the `eqv` budget is not enforced because there is no transcript reader for `agy`. The wall-clock cap still applies."}),
            ]
        } else {
            Vec::new()
        };
        assert_eq!(warnings, expected, "{lint}");
    }
    world.close().await;
}

#[tokio::test]
async fn an_items_unread_provider_is_visible_before_and_after_spawn() {
    for spawned in [false, true] {
        let world = World::new().await;
        world.claim_three_as("agy", spawned).await;
        let detail = world
            .ok("item.get", json!({"identity": "a", "item": "alpha#3"}))
            .await;
        assert_eq!(detail["attempts"][0]["unread_provider"], "agy", "{detail}");
        let facts = crate::executor::outbox::report_facts(
            world.state.identities["a"].store.reader(),
            &ItemId::new("alpha#3"),
            "Card 3".to_owned(),
            "alpha",
            None,
        )
        .await
        .unwrap();
        assert_eq!(facts.attempts[0].unread_provider.as_deref(), Some("agy"));
        world.close().await;
    }
}

/// A stored message of window `session` at `ts_ms`: `input` uncached and `cached` read from
/// the cache, of the reference model (one eqv per uncached input token).
pub(crate) fn message(n: u64, session: &str, ts_ms: i64, input: u64, cached: u64) -> Vec<Write> {
    let file = format!("file-{n}");
    vec![
        Write::SourceFile(bosun_store::SourceFile {
            provider: "claude".to_owned(),
            file_key: file.clone(),
            path: format!("projects/p/{file}.jsonl"),
            size: 100,
            parsed_offset: 100,
            parser_version: 1,
            last_line_hash: None,
            parsed_lines: Some(1),
            unknown_lines: Some(0),
            usage_lines: Some(0),
            unbilled_lines: Some(0),
            last_ts_ms: None,
            context: None,
        }),
        Write::Message {
            message: bosun_core::Message {
                provider: "claude".to_owned(),
                id: format!("msg-{n}"),
                origin: bosun_core::Origin {
                    ts_ms,
                    file,
                    window: bosun_core::WindowKey {
                        session_id: session.to_owned(),
                        agent_id: None,
                    },
                },
                model: bosun_core::DEFAULT_REFERENCE_MODEL.to_owned(),
                cwd: "/elsewhere".to_owned(),
                usage: bosun_core::Usage {
                    tokens: bosun_core::Tokens {
                        input,
                        cache_read: cached,
                        ..bosun_core::Tokens::default()
                    },
                    raw: json!({}),
                },
                tool_calls: std::collections::BTreeMap::new(),
            },
            parser_version: 1,
        },
    ]
}

fn output(item: &str, line: &str, tool: Option<&str>) -> bosun_api::EventBody {
    bosun_api::EventBody::SessionOutput {
        item: item.to_owned(),
        attempt: 1,
        spawn: 1,
        stream: bosun_api::OutputStream::Stdout,
        line: line.to_owned(),
        tool: tool.map(ToOwned::to_owned),
    }
}

/// #74: `session.tail` returns the item's own output lines the ring holds, from `from_seq`
/// on, with its latest session and the context size of that session's last message.
#[tokio::test]
async fn session_tail_returns_the_items_held_lines_and_its_context() {
    let world = World::new().await;
    world.claim_three().await;
    let served = &world.state.identities["a"];
    served.events.publish(output("alpha#3", "started", None));
    served
        .events
        .publish(output("alpha#9", "another item", None));
    served
        .events
        .publish(output("alpha#3", "tool: Read", Some("Read")));
    let ask = json!({"identity": "a", "item": "alpha#3"});
    let tail = world.ok("session.tail", ask.clone()).await;
    let lines: Vec<&str> = tail["lines"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["body"]["line"].as_str().unwrap())
        .collect();
    assert_eq!(lines, ["started", "tool: Read"], "{tail}");
    assert_eq!(tail["lines"][1]["body"]["tool"], "Read");
    assert_eq!(tail["lines"][1]["seq"], 3);
    assert_eq!(tail["head"], 3);
    assert_eq!(tail["epoch"], "view-epoch");
    assert_eq!(tail["gap"], false);
    assert_eq!(tail["session"]["session"], "session-3");
    assert!(tail.get("context").is_none(), "{tail}");

    let from = world
        .ok(
            "session.tail",
            json!({"identity": "a", "item": "alpha#3", "from_seq": 2}),
        )
        .await;
    assert_eq!(from["lines"].as_array().unwrap().len(), 1, "{from}");

    // The last message of the session's main transcript is its context size.
    let mut writes = message(1, "session-3", T0 + 20, 1_000, 60_000);
    writes.extend(message(2, "session-3", T0 + 30, 500, 90_000));
    writes.extend(message(3, "session-3", T0 + 40, 10, 80_000));
    served.store.writer().write(writes).await.unwrap();
    let tail = world.ok("session.tail", ask).await;
    assert_eq!(tail["context"]["prompt"], 80_010, "{tail}");
    assert_eq!(tail["context"]["peak"], 90_500);
    assert_eq!(tail["context"]["window"], 200_000);

    assert_eq!(
        world
            .refused("session.tail", json!({"identity": "b", "item": "alpha#3"}))
            .await,
        i64::from(code::NOT_FOUND)
    );
    world.close().await;
}

/// #74: `tokens.pace` puts the identity's recent eqv in its buckets and odometers, and its
/// reference is the configured budget's, named so; without a daily budget there is none.
#[tokio::test]
async fn tokens_pace_measures_against_the_configured_budget() {
    let mut world = World::new().await;
    let now = crate::overview::now_ms();
    world.state.started_ms = now - 3_600_000;
    let ask = json!({"identity": "a"});
    let pace = world.ok("tokens.pace", ask.clone()).await;
    assert!(pace.get("reference").is_none(), "{pace}");
    assert_eq!(
        pace["buckets"].as_array().unwrap().len(),
        crate::pace::BUCKETS
    );
    assert_eq!(pace["bucket_ms"], crate::pace::BUCKET_MS);

    let served = &world.state.identities["a"];
    let mut writes = message(1, "s", now - 30_000, 1_000, 0);
    // Before the run, and so before the last hour too.
    writes.extend(message(2, "s", now - 2 * 3_600_000, 7_000, 0));
    served.store.writer().write(writes).await.unwrap();
    // Identity b's messages are b's alone.
    world.state.identities["b"]
        .store
        .writer()
        .write(message(3, "t", now - 10_000, 50_000, 0))
        .await
        .unwrap();
    let mut config = world.config();
    config.budget.daily_eqv = Some(2_000_000);
    config.budget.reserve_eqv = 500_000;
    world.reload(config).await;
    let pace = world.ok("tokens.pace", ask).await;
    let buckets: Vec<f64> = pace["buckets"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| b.as_f64().unwrap())
        .collect();
    assert!(
        (buckets.iter().sum::<f64>() - 1_000.0).abs() < 1e-6,
        "{pace}"
    );
    assert!(
        (buckets[buckets.len() - 1] - 1_000.0).abs() < 1e-6,
        "{pace}"
    );
    assert!((pace["run_eqv"].as_f64().unwrap() - 1_000.0).abs() < 1e-6);
    let today = pace["today_eqv"].as_f64().unwrap();
    let reference = &pace["reference"];
    assert_eq!(reference["type"], "configured", "{pace}");
    assert_eq!(reference["cap_eqv"], "1500000");
    let left_ms = pace["reset_ms"].as_i64().unwrap() - now;
    let minutes = f64::from(i32::try_from(left_ms / 1000).unwrap()) / 60.0;
    let want = (1_500_000.0 - today) / minutes;
    let got = reference["eqv_per_minute"].as_f64().unwrap();
    assert!((got - want).abs() / want < 0.01, "{got} vs {want}");
    world.close().await;
}

/// alpha#3's request for `rig`, as its loop files it: of repository `alpha` of identity `a`.
fn rig_for_three() -> crate::leases::Request {
    crate::leases::Request {
        holder: crate::leases::Holder::Item(ItemId::new("alpha#3")),
        names: vec!["rig".to_owned()],
        repo: "alpha".to_owned(),
        identity: "a".to_owned(),
        writer: None,
    }
}

/// #8: `lease.list` shows each identity the machine-scope `rig` with its holder, named to the
/// identity whose item holds it and only `busy` to the other, whose answer holds neither the
/// item's id nor its repository's name; the worktree of `a` is listed for `a` alone.
/// `mutant_api_lease_holder_across_identities` names the holder to both.
#[tokio::test]
async fn the_resource_list_shows_another_identitys_holder_only_as_busy() {
    let world = World::with_resources(RIG).await;
    world.claim_three().await;
    let leases = world.state.leases.clone();
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        leases.acquire(rig_for_three()),
    )
    .await
    .expect("rig is free")
    .unwrap();
    let path = world.dir.path().join("worktrees").join("three");
    world.state.identities["a"]
        .store
        .writer()
        .write(vec![
            Write::Worktree(bosun_store::NewWorktree {
                item: ItemId::new("alpha#3"),
                path: path.display().to_string(),
                admin: None,
                branch: "bosun/alpha-3".to_owned(),
                base_sha: "base".to_owned(),
                kind: bosun_store::WorktreeKind::Item,
                user_base_json: None,
                created_ms: T0,
            }),
            Write::WorktreeBytes {
                path: path.display().to_string(),
                bytes: 4096,
            },
        ])
        .await
        .unwrap();

    let mine = world.ok("lease.list", json!({"identity": "a"})).await;
    assert_eq!(
        mine["resources"],
        json!([{
            "name": "rig",
            "kind": "device",
            "capacity": 1,
            "scope": "machine",
            "holders": ["item alpha#3"],
            "waiting": 0,
        }]),
        "{mine}"
    );
    assert_eq!(mine["worktrees"].as_array().unwrap().len(), 1, "{mine}");
    assert_eq!(mine["worktrees"][0]["item"], "alpha#3");
    assert_eq!(mine["worktrees"][0]["state"], "created");
    assert_eq!(mine["worktrees"][0]["bytes"], 4096);

    let theirs = world.ok("lease.list", json!({"identity": "b"})).await;
    assert_eq!(theirs["resources"][0]["name"], "rig", "{theirs}");
    assert_eq!(
        theirs["resources"][0]["holders"],
        json!(["busy"]),
        "{theirs}"
    );
    assert_eq!(theirs["worktrees"], json!([]), "{theirs}");
    let text = theirs.to_string();
    assert!(!text.contains("alpha#3"), "{text}");
    assert!(!text.contains("alpha"), "{text}");

    leases.release(&rig_for_three().holder).await;
    world.close().await;
}

/// A probed machine-scope device (#206): a run's end watches it.
const PROBED_RIG: &str = "[resource.rig]\nkind = 'device'\nprobe = 'true'\n";

/// #206: `lease.list` shows `rig`, quarantined by identity `a` after alpha#3's lease ended,
/// with its state, word class, detail and item to `a`; `b` sees the state and the word class
/// only, and `b`'s whole answer holds neither the item nor the detail. While alpha#3 waits for
/// it, `status.overview` and `item.get` say it waits for a quarantined `rig`.
/// `mutant_api_quarantine_detail_across_identities` shows the detail and the item to `b`.
#[tokio::test]
async fn lease_list_shows_a_quarantine_and_its_detail_to_its_own_identity_only() {
    let world = World::with_resources(PROBED_RIG).await;
    world.claim_three().await;
    let leases = world.state.leases.clone();
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        leases.acquire(rig_for_three()),
    )
    .await
    .expect("rig is free")
    .unwrap();
    let three = rig_for_three().holder;
    assert_eq!(leases.release_watched(&three, "a", T0).await.len(), 1);
    let mine = world.ok("lease.list", json!({"identity": "a"})).await;
    assert_eq!(
        mine["resources"][0]["quarantine"],
        json!({"state": "watched", "since_ms": T0}),
        "{mine}"
    );
    let watch = crate::leases::Watch {
        item: ItemId::new("alpha#3"),
        identity: "a".to_owned(),
        since_ms: T0,
    };
    assert!(leases.quarantine("rig", &watch, T0 + 60_000, "exit 1: no device", "exit 1"));

    let mine = world.ok("lease.list", json!({"identity": "a"})).await;
    assert_eq!(
        mine["resources"][0]["quarantine"],
        json!({
            "state": "quarantined",
            "since_ms": T0,
            "failure": "exit 1",
            "detail": "exit 1: no device",
            "item": "alpha#3",
        }),
        "{mine}"
    );
    let theirs = world.ok("lease.list", json!({"identity": "b"})).await;
    assert_eq!(
        theirs["resources"][0]["quarantine"],
        json!({"state": "quarantined", "since_ms": T0, "failure": "exit 1"}),
        "{theirs}"
    );
    let text = theirs.to_string();
    assert!(!text.contains("alpha"), "{text}");
    assert!(!text.contains("no device"), "{text}");

    // alpha#3 asks again: it waits for a quarantined rig, which counts as full.
    let asked = tokio::spawn({
        let leases = leases.clone();
        async move { leases.acquire(rig_for_three()).await }
    });
    let (overview, item) = waiting_of_three(&world).await;
    let want = json!([{"resource": "rig", "holders": [], "quarantine": "quarantined"}]);
    assert_eq!(overview, want, "overview");
    assert_eq!(item, want, "item");
    asked.abort();
    let _ = asked.await;
    world.close().await;
}

/// The `waiting` of alpha#3 in `status.overview` and `item.get` for identity `a`, once its
/// request waits (within 5 s).
async fn waiting_of_three(world: &World) -> (Value, Value) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let overview = world.ok("status.overview", json!({"identity": "a"})).await;
        let waiting = overview["repos"][0]["current"]["waiting"].clone();
        if !waiting.is_null() || std::time::Instant::now() > deadline {
            let item = world
                .ok("item.get", json!({"identity": "a", "item": "alpha#3"}))
                .await;
            return (waiting, item["waiting"].clone());
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
}

/// #8: while alpha#3's request for `rig` waits behind a `bosun with` command (this test's own
/// process), `status.overview` and `item.get` say it waits for `rig` and that the command
/// holds it, when the command named identity `a`; when it named `b`, the holder is `busy` and
/// its pid is not shown. Once the request is withdrawn, neither says it waits.
/// `mutant_api_wait_unnamed` leaves `waiting` out.
#[tokio::test]
async fn a_waiting_item_names_the_resource_and_its_holder() {
    let world = World::with_resources(RIG).await;
    world.claim_three().await;
    let pid = std::process::id();
    for (named, shown) in [("a", format!("bosun with {pid}")), ("b", "busy".to_owned())] {
        let granted = world
            .ok(
                "lease.acquire",
                json!({"operator": TOKEN, "identity": named, "resources": ["rig"], "pid": pid}),
            )
            .await;
        assert_eq!(granted, json!({"granted": true}), "{named}");
        let leases = world.state.leases.clone();
        let asked = tokio::spawn(async move { leases.acquire(rig_for_three()).await });

        let (overview, item) = waiting_of_three(&world).await;
        let want = json!([{"resource": "rig", "holders": [shown]}]);
        assert_eq!(overview, want, "command named {named}: overview");
        assert_eq!(item, want, "command named {named}: item");
        if named == "b" {
            for waiting in [&overview, &item] {
                assert!(!waiting.to_string().contains(&pid.to_string()), "{waiting}");
            }
        }

        // The request is withdrawn with its future; the command's lease is released.
        asked.abort();
        assert!(asked.await.unwrap_err().is_cancelled());
        let overview = world.ok("status.overview", json!({"identity": "a"})).await;
        assert!(
            overview["repos"][0]["current"].get("waiting").is_none(),
            "{overview}"
        );
        let released = world
            .ok("lease.release", json!({"operator": TOKEN, "pid": pid}))
            .await;
        assert_eq!(released, json!({"released": true}));
    }
    world.close().await;
}

/// Writes a stand-in for `gh` into `dir` that prints `line` (to standard error when `fail`,
/// then exits 3; else to standard output, then exits 0); its path.
fn stand_in_gh(dir: &Path, name: &str, line: &str, fail: bool) -> PathBuf {
    let dir = dir.join(name);
    std::fs::create_dir_all(&dir).unwrap();
    if cfg!(windows) {
        let path = dir.join("gh.cmd");
        let (redirect, exit) = if fail { (" 1>&2", 3) } else { ("", 0) };
        std::fs::write(
            &path,
            format!("@echo off\r\necho {line}{redirect}\r\nexit /b {exit}\r\n"),
        )
        .unwrap();
        path
    } else {
        let path = dir.join("gh");
        let (redirect, exit) = if fail { (" 1>&2", 3) } else { ("", 0) };
        std::fs::write(
            &path,
            format!("#!/bin/sh\necho '{line}'{redirect}\nexit {exit}\n"),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        path
    }
}

/// #131: `doctor.probe` starts the daemon's `gh` and says whether it ran, with why not when it
/// did not; only an identity the daemon does not serve is an error
/// (`mutant_api_probe_always_ok` reports the failing stand-in as ok).
#[tokio::test]
async fn the_doctor_probe_fails_when_the_daemon_cannot_start_gh() {
    async fn probe(world: &World) -> Value {
        world.ok("doctor.probe", json!({"identity": "a"})).await
    }
    let mut world = World::new().await;

    world.state.gh = stand_in_gh(
        world.dir.path(),
        "failing",
        "the stand-in cannot start",
        true,
    );
    let failed = probe(&world).await;
    assert_eq!(failed["identity"], "a");
    assert_eq!(failed["ok"], false, "{failed}");
    let detail = failed["detail"].as_str().unwrap();
    assert!(detail.contains("exit code 3"), "{detail}");
    assert!(detail.contains("the stand-in cannot start"), "{detail}");
    assert_eq!(failed["program"], world.state.gh.display().to_string());

    world.state.gh = stand_in_gh(
        world.dir.path(),
        "working",
        "gh version 0.0.0 (demo)",
        false,
    );
    let ran = probe(&world).await;
    assert_eq!(ran["ok"], true, "{ran}");
    assert_eq!(ran["detail"], "gh version 0.0.0 (demo)");

    world.state.gh = world
        .dir
        .path()
        .join("nowhere")
        .join("gh-that-is-not-there");
    let missing = probe(&world).await;
    assert_eq!(missing["ok"], false, "{missing}");
    assert!(!missing["detail"].as_str().unwrap().is_empty(), "{missing}");

    assert_eq!(
        world
            .refused("doctor.probe", json!({"identity": "nobody"}))
            .await,
        i64::from(code::UNKNOWN_IDENTITY)
    );
    world.close().await;
}

/// #5: alpha#1 is stored Needs you, alpha#2 stored ready and on the board, and the loop's list
/// says alpha#2 waits on alpha#1. `status.overview` lists it with its blocker's state,
/// `item.get` names the blocker, `queue.get` marks the card; identity `b` sees none of it
/// (`mutant_api_waiting_across_identities` lists alpha#2 under `beta`).
#[tokio::test]
async fn status_item_and_queue_show_a_waiting_card_and_its_open_blocker() {
    let world = World::new().await;
    let served = &world.state.identities["a"];
    let (one, two) = (ItemId::new("alpha#1"), ItemId::new("alpha#2"));
    let new = |id: &ItemId, card: &str| {
        Write::Item(NewItem {
            item: id.clone(),
            name: served.repos.snapshot().list[0].0.clone(),
            repo: served.repos.snapshot().list[0].1.key.clone(),
            card_key: Some(card.to_owned()),
            at_ms: T0,
        })
    };
    let bounced = step(&Item::new(one.clone()), &Event::LintFailed, &Ctx::at(T0)).unwrap();
    served
        .store
        .writer()
        .write(vec![
            new(&one, "1"),
            Write::Transition {
                stepped: bounced,
                at_ms: T0 + 1,
            },
            new(&two, "2"),
        ])
        .await
        .unwrap();
    world.state.blockers.set(
        "alpha",
        vec![bosun_core::Blocked {
            item: two.clone(),
            open: vec![one.clone()],
        }],
    );

    let view = world.ok("status.overview", json!({"identity": "a"})).await;
    assert_eq!(
        view["repos"][0]["waiting"],
        json!([{"item": "alpha#2", "blockers": [{"item": "alpha#1", "state": "needs_you"}]}]),
        "{view}"
    );
    let detail = world
        .ok("item.get", json!({"identity": "a", "item": "alpha#2"}))
        .await;
    assert_eq!(
        detail["blocked_by"],
        json!([{"item": "alpha#1", "state": "needs_you"}]),
        "{detail}"
    );
    let queue = world.ok("queue.get", json!({"identity": "a"})).await;
    assert_eq!(
        card_of(&queue, "Ready", 2)["waiting_on"],
        json!(["alpha#1"]),
        "{queue}"
    );

    let other = world.ok("status.overview", json!({"identity": "b"})).await;
    assert!(
        other["repos"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r.get("waiting").is_none()),
        "{other}"
    );
    assert!(!other.to_string().contains("alpha#2"), "{other}");
    world.close().await;
}

/// #205: alpha#4 is stored ready and the loop's probe list of `alpha` says it waits on `rig`,
/// whose probe (as identity `a` ran it) fails. `status.overview` and `item.get` name the
/// instance, since when and what the probe said (`mutant_api_probe_wait_unnamed` leaves it
/// out); identity `b` sees none of it (#2).
#[tokio::test]
async fn a_card_waiting_on_a_failing_probe_is_shown_to_its_own_identity() {
    let world = World::new().await;
    let served = &world.state.identities["a"];
    let four = ItemId::new("alpha#4");
    served
        .store
        .writer()
        .write(vec![Write::Item(NewItem {
            item: four.clone(),
            name: served.repos.snapshot().list[0].0.clone(),
            repo: served.repos.snapshot().list[0].1.key.clone(),
            card_key: Some("4".to_owned()),
            at_ms: T0,
        })])
        .await
        .unwrap();
    world.state.blockers.set_probing(
        "alpha",
        vec![crate::blockers::ProbeWait {
            item: four.clone(),
            resource: "rig".to_owned(),
            streak: crate::health::Streak {
                since_ms: T0,
                failures: 1,
                next_ms: T0 + 30_000,
                detail: "exit 1: no device".to_owned(),
                told: true,
            },
        }],
    );
    let unhealthy = json!([{"resource": "rig", "since_ms": T0, "detail": "exit 1: no device"}]);

    let view = world.ok("status.overview", json!({"identity": "a"})).await;
    assert_eq!(
        view["repos"][0]["waiting"],
        json!([{"item": "alpha#4", "blockers": [], "unhealthy": unhealthy}]),
        "{view}"
    );
    let detail = world
        .ok("item.get", json!({"identity": "a", "item": "alpha#4"}))
        .await;
    assert_eq!(detail["unhealthy"], unhealthy, "{detail}");
    assert!(detail.get("blocked_by").is_none(), "{detail}");

    let other = world.ok("status.overview", json!({"identity": "b"})).await;
    assert!(
        other["repos"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r.get("waiting").is_none()),
        "{other}"
    );
    let text = other.to_string();
    assert!(!text.contains("alpha#4"), "{other}");
    assert!(!text.contains("no device"), "{other}");
    world.close().await;
}

/// A transcript row of identity `a`'s store with `lines` parsed and the drift counters
/// `(unknown, usage, unbilled)`, or none of them counted.
fn counted_file(key: &str, lines: Option<u64>, drift: Option<(u64, u64, u64)>) -> Write {
    Write::SourceFile(bosun_store::SourceFile {
        provider: "claude".to_owned(),
        file_key: key.to_owned(),
        path: format!("projects/p/{key}.jsonl"),
        size: 100,
        parsed_offset: 100,
        parser_version: 1,
        last_line_hash: None,
        parsed_lines: lines,
        unknown_lines: drift.map(|d| d.0),
        usage_lines: drift.map(|d| d.1),
        unbilled_lines: drift.map(|d| d.2),
        last_ts_ms: None,
        context: None,
    })
}

/// #6: `ingest.status` sums the lines of unknown record types and the unbilled usage lines
/// over the counted files, counts the files parsed before the counts existed, and names the
/// files that drifted.
#[tokio::test]
async fn ingest_status_sums_the_drift_counts_and_names_the_drifted_files() {
    let world = World::new().await;
    let served = &world.state.identities["a"];
    served
        .store
        .writer()
        .write(vec![
            counted_file("clean", Some(10), Some((0, 4, 0))),
            counted_file("drifted", Some(6), Some((1, 4, 4))),
            counted_file("old", None, None),
        ])
        .await
        .unwrap();
    let status = world.ok("ingest.status", json!({"identity": "a"})).await;
    let drift = &status["drift"];
    assert_eq!(drift["counted_files"], 2, "{status}");
    assert_eq!(drift["uncounted_files"], 1);
    assert_eq!(drift["lines"], 16);
    assert_eq!(drift["unknown"], 1);
    assert_eq!(drift["usage"], 8);
    assert_eq!(drift["unbilled"], 4);
    assert_eq!(drift["more_files"], 0);
    assert_eq!(
        drift["files"],
        json!([{"path": "projects/p/drifted.jsonl", "unknown": 1, "usage": 4, "unbilled": 4}])
    );
    // Identity b's files are b's alone.
    let other = world.ok("ingest.status", json!({"identity": "b"})).await;
    assert_eq!(other["drift"]["counted_files"], 0, "{other}");
    world.close().await;
}

/// A sampled machine-scope phone (#11 B).
pub(crate) const PHONE: &str = "[resource.phone]\nkind = 'device'\nprobe = 'true'\n\n\
                     [resource.phone.adb]\nserial = 'FIXTURE0001'\n";

/// #11 B, #2: a phone lost while alpha#1 of `a` holds it pauses `alpha` (its reason in `a`'s
/// overview) and not `beta` of `b`; the lost sample lands in `a`'s store only, `device_lost`
/// reaches `a`'s events only, and `lease.list` shows the reading. The lease is kept. Once it
/// is released, a period runs no `adb` command.
#[tokio::test]
async fn a_lost_device_pauses_its_holders_repository_and_tells_only_its_identity() {
    let world = World::with_resources(PHONE).await;
    let state = &world.state;
    let holder = crate::leases::Holder::Item(ItemId::new("alpha#1"));
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        state.leases.acquire(crate::leases::Request {
            holder: holder.clone(),
            names: vec!["phone".to_owned()],
            repo: "alpha".to_owned(),
            identity: "a".to_owned(),
            writer: None,
        }),
    )
    .await
    .expect("phone is free")
    .unwrap();
    let devices = state.leases.sampled();
    assert_eq!(devices.len(), 1);
    let (instance, device) = &devices[0];
    let mut sampler = crate::devices::Sampler::new(instance, device);
    let fake = std::sync::Arc::new(crate::adb::FakeAdb::default());
    let adb: std::sync::Arc<dyn crate::adb::Adb> = fake.clone();
    let now = T0 + 60_000;
    let retention = std::time::Duration::from_hours(7 * 24);
    // Nothing queued: the fake answers as a device that is not attached.
    crate::devices::step(state, &mut sampler, &adb, now, retention).await;
    assert_eq!(fake.calls().len(), 1);

    let reason = "device phone (adb FIXTURE0001) was lost while alpha#1 held it: error: device \
                  'FIXTURE0001' not found";
    assert_eq!(
        state.control.hold("a", "alpha", now),
        Some(bosun_core::Hold::Pause)
    );
    assert_eq!(state.control.hold("b", "beta", now), None);
    let overview = world.ok("status.overview", json!({"identity": "a"})).await;
    assert_eq!(overview["repos"][0]["tripped"], reason, "{overview}");
    let beta = world.ok("status.overview", json!({"identity": "b"})).await;
    assert!(beta["repos"][0].get("tripped").is_none(), "{beta}");

    let rows_of = |identity: &str| {
        let reader = state.identities[identity].store.reader().clone();
        async move { reader.device_samples("phone", 0).await.unwrap() }
    };
    let mine = rows_of("a").await;
    assert_eq!(mine.len(), 1, "{mine:?}");
    assert_eq!(mine[0].item_key, "alpha#1");
    assert_eq!(mine[0].state, bosun_store::DeviceState::Lost);
    assert_eq!(rows_of("b").await.len(), 0, "b holds no item of the phone");

    let kinds = |identity: &str| {
        let filter = bosun_api::EventFilter {
            kinds: Some(vec!["device_lost".to_owned()]),
            tail: None,
        };
        let (_, mut subscriber) = state.identities[identity].events.subscribe(
            identity,
            Some("view-epoch"),
            Some(1),
            filter,
        );
        match subscriber.take(100) {
            crate::events::Batch::Events(events) => events.len(),
            crate::events::Batch::Lagged(_) => panic!("lagged"),
        }
    };
    assert_eq!(kinds("a"), 1);
    assert_eq!(kinds("b"), 0);

    let list = world.ok("lease.list", json!({"identity": "a"})).await;
    let phone = &list["resources"][0];
    assert_eq!(phone["holders"], json!(["item alpha#1"]), "{list}");
    assert_eq!(phone["reading"]["state"], "lost", "{list}");
    assert_eq!(phone["reading"]["every_ms"], 30_000, "{list}");

    state.leases.release(&holder).await;
    crate::devices::step(state, &mut sampler, &adb, now + 30_000, retention).await;
    assert_eq!(fake.calls().len(), 1, "an unheld device is sampled");
    world.close().await;
}
