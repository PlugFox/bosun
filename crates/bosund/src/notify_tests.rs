//! The `notify.channel.*` methods (#9) over a served state of two identities, `a` and `b`, each
//! with its own store and its own credential store (in memory under `cfg(test)`).

use std::fmt::Write as _;

use bosun_api::rpc::code;
use bosun_config::SystemProbe;
use bosun_store::{NewNotice, Write};
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::api::{Answer, Connection, handle_line};
use crate::state::{self, State};

pub(crate) const TOKEN: &str = "bosun-operator-notify-tests";
const SECRET: &str = "synthetic-secret-4f1c9a";

/// A repository of [`World::with_boards`]: its name and, with a board, its `publish_proposals`.
pub(crate) type RepoBoard<'a> = (&'a str, Option<bool>);

/// Two identities, `a` (repository `alpha`) and `b` (`beta`), served from one configuration;
/// `notify_outbox_tests` shares it.
pub(crate) struct World {
    pub(crate) dir: TempDir,
    pub(crate) state: State,
}

impl World {
    pub(crate) async fn new() -> Self {
        Self::with(&[("a", &["alpha"]), ("b", &["beta"])]).await
    }

    /// The identities `identities`, each with its repositories, served from one configuration.
    pub(crate) async fn with(identities: &[(&str, &[&str])]) -> Self {
        let boardless: Vec<(&str, Vec<RepoBoard<'_>>)> = identities
            .iter()
            .map(|(identity, repos)| (*identity, repos.iter().map(|r| (*r, None)).collect()))
            .collect();
        let boardless: Vec<(&str, &[RepoBoard<'_>])> = boardless
            .iter()
            .map(|(identity, repos)| (*identity, repos.as_slice()))
            .collect();
        Self::with_boards(&boardless).await
    }

    /// The identities `identities`, each with its repositories, served from one configuration;
    /// a repository with `Some(publish)` has a local-file board (an empty file
    /// `<repo>-board.toml` in the temp dir, read by [`World::board`]), `model = "opus"` and
    /// `publish_proposals = publish`. The daemon's control is attached to heat (#252).
    pub(crate) async fn with_boards(identities: &[(&str, &[RepoBoard<'_>])]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        let mut config = String::new();
        for (identity, repos) in identities {
            let claude = d.join(identity).join("claude");
            std::fs::create_dir_all(claude.join("projects")).unwrap();
            let _ = write!(
                config,
                "[identity.{identity}]\nclaude_config_dir = '{}'\ndatabase = '{}'\n\n",
                claude.display(),
                d.join(identity).join("bosun.db").display(),
            );
            for (repo, publish) in *repos {
                std::fs::create_dir_all(d.join(repo)).unwrap();
                let _ = write!(
                    config,
                    "[repo.{repo}]\npath = '{}'\nidentity = '{identity}'\n",
                    d.join(repo).display(),
                );
                if let Some(publish) = publish {
                    let board = d.join(format!("{repo}-board.toml"));
                    std::fs::write(&board, "").unwrap();
                    let _ = write!(
                        config,
                        "queue = {{ kind = 'local_file', file = '{}' }}\nmodel = 'opus'\n\
                         publish_proposals = {publish}\n",
                        board.display(),
                    );
                }
                config.push('\n');
            }
        }
        let path = d.join("config.toml");
        std::fs::write(&path, config).unwrap();
        let identities = Self::open(&path).await;
        let control = crate::control::Control::with_token(TOKEN, None);
        for served in identities.values() {
            served.heat.attach(control.clone());
        }
        Self {
            state: State {
                started_ms: 0,
                runners: crate::executor::provider::Runners::default(),
                identities,
                credentials: crate::agent::Credentials::default(),
                control,
                leases: std::sync::Arc::new(crate::leases::Leases::none()),
                gh: std::path::PathBuf::from("gh"),
                blockers: std::sync::Arc::default(),
            },
            dir,
        }
    }

    /// Opens every identity of the configuration in `dir`.
    async fn open(path: &std::path::Path) -> std::collections::BTreeMap<String, state::Served> {
        let config = bosun_config::load(path, &SystemProbe::new()).unwrap();
        state::open(&config, "notify-epoch", crate::events::Options::default())
            .await
            .map_err(|(_, e)| e)
            .unwrap()
    }

    /// Shuts every identity down and opens them again on the same configuration: a daemon
    /// restart, as far as the stores and their drainers go.
    pub(crate) async fn restart(&mut self) {
        let identities = std::mem::take(&mut self.state.identities);
        state::shut_down(identities).await;
        self.state.identities = Self::open(&self.dir.path().join("config.toml")).await;
        for served in self.state.identities.values() {
            served.heat.attach(self.state.control.clone());
        }
    }

    /// The text of repository `repo`'s local-file board (see [`World::with_boards`]).
    pub(crate) fn board(&self, repo: &str) -> String {
        std::fs::read_to_string(self.dir.path().join(format!("{repo}-board.toml"))).unwrap()
    }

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

    pub(crate) async fn refused(&self, method: &str, params: Value) -> i64 {
        let error = self.call(method, params).await.unwrap_err();
        error["code"].as_i64().unwrap()
    }

    /// The secret `identity`'s credential store holds under `entry`.
    fn secret(&self, identity: &str, entry: &str) -> Option<String> {
        self.state.identities[identity]
            .notify
            .secrets()
            .get(entry)
            .unwrap()
    }

    /// The credential-store entry of `identity`'s live channel `name`, as its list shows it:
    /// `notify/<identity>/<name>/<id>`, the id random per row.
    async fn entry(&self, identity: &str, name: &str) -> String {
        let list = self.list(identity).await;
        let channel = list["channels"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["name"] == name)
            .unwrap_or_else(|| panic!("no channel {name} of {identity}: {list}"));
        let entry = channel["secret_entry"].as_str().unwrap().to_owned();
        let prefix = format!("notify/{identity}/{name}/");
        assert!(
            entry.len() > prefix.len() && entry.starts_with(&prefix),
            "{entry}"
        );
        entry
    }

    /// Adds a `fake` channel `name` writing to `sink` for `identity`.
    async fn add(&self, identity: &str, name: &str, sink: &str, secret: &str) -> Value {
        self.ok(
            "notify.channel.add",
            add_params(identity, name, sink, secret),
        )
        .await
    }

    async fn list(&self, identity: &str) -> Value {
        self.ok("notify.channel.list", json!({"identity": identity}))
            .await
    }

    pub(crate) async fn close(self) {
        state::shut_down(self.state.identities).await;
    }
}

fn add_params(identity: &str, name: &str, sink: &str, secret: &str) -> Value {
    json!({
        "operator": TOKEN,
        "identity": identity,
        "name": name,
        "kind": "fake",
        "params": {"sink": sink},
        "events": ["needs_you", "repo_paused"],
        "min_gap_s": 60,
        "secret": secret,
    })
}

fn names(list: &Value) -> Vec<&str> {
    list["channels"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["name"].as_str().unwrap())
        .collect()
}

fn status_notice(key: &str, event: &str, at_ms: i64) -> Write {
    Write::NoticeQueued(NewNotice {
        key: key.to_owned(),
        event: event.to_owned(),
        repo: "synthetic-repo".to_owned(),
        item: Some(SECRET.to_owned()),
        facts: [("reason".to_owned(), SECRET.to_owned())].into(),
        at_ms,
    })
}

fn delivery_counts(channel: &Value) -> [i64; 3] {
    ["pending", "sent", "dropped"].map(|field| channel[field].as_i64().unwrap())
}

/// Both identities can have an `ops`. Each channel only sees its own configuration and rows
/// (mutant `mutant_night_notify_cross_channel` counts the other channel's rows too).
#[tokio::test]
async fn notify_status_is_scoped_to_the_channel() {
    const OPS: &str = "notify-status-a-ops";
    const SPARE: &str = "notify-status-a-spare";
    const OTHER: &str = "notify-status-b-ops";
    const METHOD: &str = "notify.channel.status";
    let world = World::new().await;
    let a = &world.state.identities["a"];
    let b = &world.state.identities["b"];
    a.notify.stop().await;
    b.notify.stop().await;
    world.add("a", "ops", OPS, SECRET).await;
    assert_eq!(
        world.ok(METHOD, json!({"identity": "b"})).await,
        json!({"identity": "b", "channels": []})
    );
    world.add("b", "ops", OTHER, SECRET).await;
    b.notify
        .secrets()
        .delete(&world.entry("b", "ops").await)
        .unwrap();
    let mut spare = add_params("a", "spare", SPARE, SECRET);
    spare["events"] = json!(["ready_drained"]);
    world.ok("notify.channel.add", spare).await;

    let now = crate::executor::now_ms();
    let oldest = now - 60_000;
    let retry = now + 60_000;
    let writer = a.store.writer();
    writer
        .write(vec![
            status_notice("retry", "needs_you", oldest),
            status_notice("delivered", "needs_you", now - 3_000),
            status_notice("dropped", "needs_you", now - 2_000),
            status_notice("waiting", "ready_drained", now),
        ])
        .await
        .unwrap();
    let rows = a.store.reader().pending_notices("ops").await.unwrap();
    writer
        .write(vec![
            Write::NoticesFailed {
                ids: vec![rows[0].id],
                error: "POST https://example.invalid/bot<redacted>/sendMessage: 429 wait".into(),
                at_ms: now,
                retry_at_ms: retry,
            },
            Write::NoticesSent {
                ids: vec![rows[1].id],
                at_ms: now,
            },
            Write::NoticesDropped {
                ids: vec![rows[2].id],
                why: "refused: synthetic terminal failure".into(),
                at_ms: now - 1_000,
            },
        ])
        .await
        .unwrap();
    let writer = b.store.writer();
    writer
        .write(vec![
            status_notice("other-dropped", "needs_you", now - 2_000),
            status_notice("other-pending", "needs_you", now),
        ])
        .await
        .unwrap();
    let rows = b.store.reader().pending_notices("ops").await.unwrap();
    writer
        .write(vec![Write::NoticesDropped {
            ids: vec![rows[0].id],
            why: "refused: synthetic terminal failure".into(),
            at_ms: now,
        }])
        .await
        .unwrap();

    let summary = world.ok(METHOD, json!({"identity": "a"})).await;
    assert_eq!(summary["identity"], "a");
    assert_eq!(names(&summary), ["ops", "spare"]);
    let ops = &summary["channels"][0];
    assert_eq!(ops["kind"], "fake");
    assert_eq!(ops["secret_present"], true);
    assert_eq!(delivery_counts(ops), [1, 1, 1], "{summary}");
    assert_eq!(ops["next_retry_at_ms"], retry);
    assert_eq!(ops["last_failure"], "rate_limited");
    let age = ops["oldest_pending_age_ms"].as_i64().unwrap();
    assert!((60_000..=crate::executor::now_ms() - oldest).contains(&age));
    let spare = &summary["channels"][1];
    assert_eq!(delivery_counts(spare), [1, 0, 0]);
    assert_eq!(spare["next_retry_at_ms"], Value::Null);
    assert_eq!(spare["last_failure"], Value::Null);

    let summary = world.ok(METHOD, json!({"identity": "b"})).await;
    assert_eq!(summary["identity"], "b");
    assert_eq!(names(&summary), ["ops"]);
    let ops = &summary["channels"][0];
    assert_eq!(ops["secret_present"], false);
    assert_eq!(delivery_counts(ops), [1, 0, 1]);
    assert_eq!(ops["next_retry_at_ms"], Value::Null);
    assert_eq!(ops["last_failure"], "terminal");
    for sink in [OPS, SPARE, OTHER] {
        assert_eq!(bosun_notify::fake::sends(sink), 0);
    }
    world.close().await;
}

/// A failed fake send puts a synthetic secret in the stored diagnostic. Status leaves the
/// outbox alone and only returns a category (mutant `mutant_night_notify_raw_error`).
#[tokio::test]
async fn notify_status_does_not_return_raw_failure() {
    let world = World::new().await;
    let a = &world.state.identities["a"];
    let mut channel = add_params("a", "ops", SECRET, SECRET);
    channel["params"]["fail"] = json!("1");
    channel["params"]["retry_after_ms"] = json!("600000");
    world.ok("notify.channel.add", channel).await;
    a.store
        .writer()
        .write(vec![status_notice(
            "leak-fixture",
            "needs_you",
            crate::executor::now_ms(),
        )])
        .await
        .unwrap();

    let pending = || a.store.reader().pending_notices("ops");
    let before = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            let rows = pending().await.unwrap();
            if rows.iter().any(|row| row.last_error.is_some()) {
                break rows;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap();
    assert!(before[0].last_error.as_deref().unwrap().contains(SECRET));
    assert_eq!(bosun_notify::fake::sends(SECRET), 1);

    let status = world
        .ok("notify.channel.status", json!({"identity": "a"}))
        .await;
    let text = status.to_string();
    assert!(!text.contains(SECRET), "status leaked the synthetic secret");
    assert!(!text.contains("notify/a/") && !text.contains("leak-fixture"));
    assert_eq!(status["channels"][0]["last_failure"], "transient");
    assert_eq!(bosun_notify::fake::sends(SECRET), 1);
    assert_eq!(pending().await.unwrap(), before);
    world.close().await;
}

/// Whether `haystack` contains `needle`, as bytes.
fn contains(haystack: &[u8], needle: &str) -> bool {
    haystack
        .windows(needle.len())
        .any(|w| w == needle.as_bytes())
}

/// #9: a channel's secret is in the identity's credential store under `notify/a/<name>/<id>`
/// and nowhere in its database or in any result (`mutant_notify_secret_in_row` writes it into
/// the row's parameters).
#[tokio::test]
async fn a_channel_secret_goes_to_the_credential_store_not_the_database() {
    let world = World::new().await;
    let added = world.add("a", "ops", "notify-tests-secret", SECRET).await;
    assert!(!added.to_string().contains(SECRET), "{added}");
    let entry = world.entry("a", "ops").await;
    assert_eq!(added["channel"]["secret_entry"], entry, "{added}");
    assert_eq!(world.secret("a", &entry).as_deref(), Some(SECRET));

    // The row is in the file or in its WAL: both are read, and the row must be in one of them,
    // so the test reads where it was written.
    let database = world.dir.path().join("a").join("bosun.db");
    let wal = format!("{}-wal", database.display());
    let mut written = Vec::new();
    for file in [database.display().to_string(), wal] {
        let bytes = std::fs::read(&file).unwrap_or_default();
        assert!(!contains(&bytes, SECRET), "{file} holds the secret");
        written.extend(bytes);
    }
    assert!(contains(&written, &entry), "the row was not written");

    let list = world.list("a").await;
    assert_eq!(names(&list), ["ops"]);
    let ops = &list["channels"][0];
    assert_eq!(ops["secret_present"], true, "{list}");
    assert_eq!(ops["secret_entry"], entry, "{list}");
    assert_eq!(ops["kind"], "fake", "{list}");
    assert_eq!(ops["min_gap_s"], 60, "{list}");
    assert!(!list.to_string().contains(SECRET), "{list}");

    world
        .ok(
            "notify.channel.remove",
            json!({"operator": TOKEN, "identity": "a", "name": "ops"}),
        )
        .await;
    assert_eq!(world.secret("a", &entry), None);
    assert_eq!(names(&world.list("a").await), Vec::<&str>::new());

    // Added again, the channel gets an entry of its own: none of the removed row's.
    world.add("a", "ops", "notify-tests-secret", SECRET).await;
    let again = world.entry("a", "ops").await;
    assert_ne!(again, entry);
    assert_eq!(world.secret("a", &again).as_deref(), Some(SECRET));
    world.close().await;
}

/// #9, #2: identity `b` never sees, removes or overwrites a channel of `a`
/// (`mutant_notify_list_every_identity` lists every identity's channels).
#[tokio::test]
async fn another_identitys_channels_are_never_listed_or_removed() {
    let world = World::new().await;
    world.add("a", "ops", "notify-tests-a-ops", SECRET).await;
    let a_ops = world.entry("a", "ops").await;

    let list = world.list("b").await;
    assert_eq!(names(&list), Vec::<&str>::new(), "{list}");
    let text = list.to_string();
    assert!(
        !text.contains("ops") && !text.contains("notify/a/"),
        "{text}"
    );

    let code = world
        .refused(
            "notify.channel.remove",
            json!({"operator": TOKEN, "identity": "b", "name": "ops"}),
        )
        .await;
    assert_eq!(code, i64::from(code::INVALID_PARAMS));
    assert_eq!(names(&world.list("a").await), ["ops"]);
    assert_eq!(world.secret("a", &a_ops).as_deref(), Some(SECRET));

    let own = world
        .add(
            "b",
            "ops",
            "notify-tests-b-ops",
            "synthetic-secret-b-77e0b2",
        )
        .await;
    let b_ops = world.entry("b", "ops").await;
    assert_eq!(own["channel"]["secret_entry"], b_ops, "{own}");
    assert_eq!(
        world.secret("b", &b_ops).as_deref(),
        Some("synthetic-secret-b-77e0b2")
    );
    assert_eq!(world.secret("a", &a_ops).as_deref(), Some(SECRET));
    assert_eq!(world.secret("a", &b_ops), None);
    assert_eq!(world.secret("b", &a_ops), None);
    assert_eq!(world.entry("a", "ops").await, a_ops);
    world.close().await;
}

/// #9: `add`, `remove` and `test` take the operator token and change nothing without it;
/// `list` takes none (`mutant_notify_no_operator_token` skips the check).
#[tokio::test]
async fn the_channel_writes_take_the_operator_token() {
    let world = World::new().await;
    let unauthorized = i64::from(code::UNAUTHORIZED);
    let without = |mut params: Value, token: Option<&str>| {
        match token {
            Some(token) => params["operator"] = json!(token),
            None => {
                params.as_object_mut().unwrap().remove("operator");
            }
        }
        params
    };
    for token in [None, Some("not-the-token")] {
        let add = without(
            add_params("a", "ops", "notify-tests-token-ops", SECRET),
            token,
        );
        assert_eq!(
            world.refused("notify.channel.add", add).await,
            unauthorized,
            "{token:?}"
        );
    }
    assert_eq!(names(&world.list("a").await), Vec::<&str>::new());

    world
        .add("a", "kept", "notify-tests-token-kept", SECRET)
        .await;
    for token in [None, Some("not-the-token")] {
        for method in ["notify.channel.remove", "notify.channel.test"] {
            let params = without(
                json!({"operator": TOKEN, "identity": "a", "name": "kept"}),
                token,
            );
            assert_eq!(
                world.refused(method, params).await,
                unauthorized,
                "{method} {token:?}"
            );
        }
    }
    assert_eq!(names(&world.list("a").await), ["kept"]);
    let kept = world.entry("a", "kept").await;
    assert_eq!(world.secret("a", &kept).as_deref(), Some(SECRET));
    assert_eq!(
        bosun_notify::fake::sent("notify-tests-token-kept"),
        Vec::<String>::new()
    );
    assert_eq!(
        bosun_notify::fake::sent("notify-tests-token-ops"),
        Vec::<String>::new()
    );
    world.close().await;
}

/// #9: `notify.channel.test` sends exactly one message naming the channel, now; a send that
/// fails is a result that is not accepted, with the error.
#[tokio::test]
async fn notify_test_sends_one_message_on_the_channel() {
    let world = World::new().await;
    world.add("a", "ops", "notify-tests-send-ops", SECRET).await;
    let tested = world
        .ok(
            "notify.channel.test",
            json!({"operator": TOKEN, "identity": "a", "name": "ops"}),
        )
        .await;
    assert_eq!(tested["accepted"], true, "{tested}");
    let sent = bosun_notify::fake::sent("notify-tests-send-ops");
    assert_eq!(sent, ["bosun a: test message from channel ops"]);

    let mut failing = add_params("a", "pager", "notify-tests-send-pager", SECRET);
    failing["params"]["fail"] = json!("1");
    world.ok("notify.channel.add", failing).await;
    let tested = world
        .ok(
            "notify.channel.test",
            json!({"operator": TOKEN, "identity": "a", "name": "pager"}),
        )
        .await;
    assert_eq!(tested["accepted"], false, "{tested}");
    let error = tested["error"].as_str().unwrap();
    assert!(error.contains("fails send 1"), "{tested}");
    assert!(!tested.to_string().contains(SECRET), "{tested}");
    assert_eq!(
        bosun_notify::fake::sent("notify-tests-send-pager"),
        Vec::<String>::new()
    );
    assert_eq!(bosun_notify::fake::sent("notify-tests-send-ops").len(), 1);
    world.close().await;
}

/// #9: a `telegram` channel is added through the registry alone: its chat is a parameter, its
/// token (synthetic) goes to the credential store and into no result; a bad chat is refused.
/// Nothing is sent: no test reaches Telegram.
#[tokio::test]
async fn a_telegram_channel_is_added_with_its_token_in_the_credential_store() {
    let world = World::new().await;
    let token = format!("123456789:{}", "A".repeat(35));
    let mut params = add_params("a", "chat", "unused", &token);
    params["kind"] = json!("telegram");
    params["params"] = json!({"chat": "-1001234567890"});
    let added = world.ok("notify.channel.add", params.clone()).await;
    assert!(!added.to_string().contains(&token), "{added}");
    let chat = world.entry("a", "chat").await;
    assert_eq!(world.secret("a", &chat).as_deref(), Some(&*token));
    let list = world.list("a").await;
    assert_eq!(list["channels"][0]["kind"], "telegram", "{list}");
    assert!(!list.to_string().contains(&token), "{list}");

    params["name"] = json!("other");
    params["params"] = json!({"chat": "hello"});
    assert_eq!(
        world.refused("notify.channel.add", params).await,
        i64::from(code::INVALID_PARAMS)
    );
    world.close().await;
}

/// #9: a `webhook` channel keeps its full URL in its row, for the drainer, but its views show
/// the URL's query redacted and never the secret, which goes to the credential store; an `http`
/// URL to another host than a loopback address is refused (`mutant_notify_view_unredacted`:
/// the query is listed).
#[tokio::test]
async fn a_webhook_channel_is_listed_without_its_query_or_secret() {
    const QUERY: &str = "synthetic-query-91ab";
    let world = World::new().await;
    let secret = "synthetic-webhook-secret-7d2e";
    let mut params = add_params("a", "hook", "unused", secret);
    params["kind"] = json!("webhook");
    params["params"] = json!({"url": format!("https://hooks.example.com/bosun?token={QUERY}")});
    let added = world.ok("notify.channel.add", params.clone()).await;
    let list = world.list("a").await;
    for shown in [&added, &list] {
        assert!(!shown.to_string().contains(QUERY), "{shown}");
        assert!(!shown.to_string().contains(secret), "{shown}");
    }
    assert_eq!(
        added["channel"]["params"]["url"], "https://hooks.example.com/bosun?[redacted]",
        "{added}"
    );
    assert_eq!(
        list["channels"][0]["params"]["url"], "https://hooks.example.com/bosun?[redacted]",
        "{list}"
    );
    let hook = world.entry("a", "hook").await;
    assert_eq!(world.secret("a", &hook).as_deref(), Some(secret));

    params["name"] = json!("plain");
    params["params"] = json!({"url": "http://hooks.example.com/bosun"});
    assert_eq!(
        world.refused("notify.channel.add", params).await,
        i64::from(code::INVALID_PARAMS)
    );
    world.close().await;
}
