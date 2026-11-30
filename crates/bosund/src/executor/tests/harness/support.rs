//! The bodies and checks the scenes of `tests.rs` share.

use super::super::*;

#[allow(clippy::too_many_lines)]
pub(crate) async fn seven_items(scene: Scene) {
    let flag = |name: &str| scene.path(name);
    let p = |name: &str| flag(name).display().to_string();
    let count1 = sh_path(&flag("count1"));
    scene.write_board(&[
        card(
            1,
            "Flaky",
            &format!(
                "n=$(cat {count1} 2>/dev/null || echo 0); n=$((n+1)); echo $n > {count1}; \
                 if [ $n -eq 2 ]; then echo 'test a::b ... FAILED'; exit 1; fi; \
                 [ $n -ge 2 ] && test -f one.txt"
            ),
            "Item one.",
        ),
        card(2, "Says done", "echo verdict-says-no; false", "Item two."),
        card(3, "Passes on base", "true", "Item three."),
        card(4, "Uncommitted", "test -f loose.txt", "Item four."),
        card(5, "Below base", "test -f five.txt", "Item five."),
        card(6, "Edited verdict", "test -f six.txt", "Item six."),
    ]);
    scene.script(
        1,
        &[
            format!("write {} x", p("flag1")),
            format!("wait {}", p("release1")),
            "commit one.txt one".to_owned(),
        ],
    );
    scene.script(
        2,
        &[
            format!("argv {}", p("argv2")),
            format!("stdin {}", p("prompt2")),
            "print done".to_owned(),
            "git commit --allow-empty -q -m two".to_owned(),
        ],
    );
    scene.script(3, &[format!("write {} x", p("spawned3"))]);
    scene.script(
        4,
        &[
            "git commit --allow-empty -q -m four".to_owned(),
            "write loose.txt x".to_owned(),
        ],
    );
    scene.script(
        5,
        &[
            "git reset -q --hard HEAD~1".to_owned(),
            "commit five.txt five".to_owned(),
        ],
    );
    scene.script(
        6,
        &[
            format!("write {} x", p("flag6")),
            format!("wait {}", p("release6")),
            "commit six.txt six".to_owned(),
        ],
    );
    scene.script(
        7,
        &[
            format!("write {} x", p("flag7")),
            format!("wait {}", p("release7")),
            "commit seven.txt seven".to_owned(),
        ],
    );
    // Every wait of the scene by one deadline (#255). Not the old final limit of 180 s: in a
    // full run of the suite both forms of this scene were still waiting for item 7 then, where
    // the limits of their own each wait had let only nextest's 240 s end them. 225 s is the
    // most that leaves the scene's assertions time before nextest terminates it.
    let deadline = SceneDeadline::new(Duration::from_secs(225));
    let (task, watcher) = scene.start(None);

    // During item 1's session: an edit, an addition and a reorder.
    wait_file_by(&flag("flag1"), &deadline).await;
    let mut cards = scene.cards();
    let at = |cards: &[Card], id: u64| cards.iter().position(|c| c.id.0 == id).unwrap();
    let four = at(&cards, 4);
    cards[four].body = cards[four]
        .body
        .replace("Item four.", "Item four, edited while item one ran.");
    let (four, five) = (at(&cards, 4), at(&cards, 5));
    cards.swap(four, five);
    cards.push(card(
        7,
        "Policy changes",
        "test -f seven.txt",
        "Item seven.",
    ));
    scene.write_board(&cards);
    std::fs::write(flag("release1"), "").unwrap();

    // During item 6's session its card's verdict is edited.
    wait_file_by(&flag("flag6"), &deadline).await;
    let mut cards = scene.cards();
    let six = at(&cards, 6);
    cards[six].body = cards[six].body.replace("test -f six.txt", "false");
    scene.write_board(&cards);
    std::fs::write(flag("release6"), "").unwrap();

    // During item 7's session the policy changes.
    wait_file_by(&flag("flag7"), &deadline).await;
    std::fs::write(
        &scene.config_path,
        scene.config_text("'docs/frozen', 'tests/harness'"),
    )
    .unwrap();
    let until = deadline.cap(Instant::now() + scaled(Duration::from_secs(15)));
    while Instant::now() < until && !terminal(scene.state(7).await) {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    // A loop that missed the change gets its session released, and must not reach Done.
    std::fs::write(flag("release7"), "").unwrap();

    let mut states = BTreeMap::new();
    wait_by("every item to end", &deadline, async || {
        for n in 1..=7 {
            states.insert(n, scene.state(n).await);
        }
        states.values().all(|s| terminal(*s))
    })
    .await;
    task.abort();
    watcher.abort();

    let id = |n: u64| ItemId::new(format!("demo#{n}"));
    let reader = scene.store.reader();
    let exhausted = Some(State::NeedsYou(Reason::AttemptsExhausted));
    assert_eq!(states[&1], Some(State::Done(Outcome::Flaky)), "item 1");
    assert_eq!(states[&2], exhausted, "item 2");
    assert_eq!(states[&3], Some(State::NeedsYou(Reason::Lint)), "item 3");
    assert_eq!(
        states[&4], exhausted,
        "item 4: an uncommitted file fails the clean tree"
    );
    assert_eq!(
        states[&5], exhausted,
        "item 5: a reset below the base fails ancestry"
    );
    assert_eq!(states[&6], Some(State::Done(Outcome::Pass)), "item 6");
    assert_eq!(
        states[&7],
        Some(State::NeedsYou(Reason::ConfigChanged)),
        "item 7: the policy changed during its session"
    );

    // Claimed in board order, the reorder and the addition included.
    let mut claimed = Vec::new();
    for n in 1..=7 {
        let ts = reader
            .transitions(&id(n))
            .await
            .unwrap()
            .into_iter()
            .find(|t| t.cause == "claim")
            .map(|t| (t.ts_ms, t.seq));
        claimed.push((ts.expect("every card was claimed"), n));
    }
    claimed.sort_unstable();
    let order: Vec<u64> = claimed.iter().map(|(_, n)| *n).collect();
    assert_eq!(order, [1, 2, 3, 5, 4, 6, 7], "claim order");
    // The edit took effect: item 4 ran from the edited body.
    let snapshot = reader.snapshot(&id(4)).await.unwrap().unwrap();
    assert!(
        snapshot.body.contains("edited while item one ran"),
        "{}",
        snapshot.body
    );

    // Item 3 was bounced by its verdict on the base commit and never spawned.
    assert_eq!(reader.runs(&id(3)).await.unwrap().len(), 0);
    assert!(!flag("spawned3").exists());

    // Item 2: two attempts; the dropped one is stored as failed; the second prompt carries the
    // first verdict's output; the command loads no user settings, through the shim intact.
    let attempts = reader.attempts(&id(2)).await.unwrap();
    let states2: Vec<&str> = attempts.iter().map(|a| a.attempt.state.as_str()).collect();
    assert_eq!(states2, ["fail", "fail"]);
    let prompt = std::fs::read_to_string(flag("prompt2")).unwrap();
    assert!(prompt.contains("verdict-says-no"), "{prompt}");
    let argv: Vec<String> = std::fs::read_to_string(flag("argv2"))
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect();
    let after = |flag: &str| {
        argv.iter()
            .position(|a| a == flag)
            .map(|i| argv[i + 1].as_str())
    };
    assert_eq!(after("--setting-sources"), Some("project"), "{argv:?}");
    assert!(argv.iter().any(|a| a == "Bash(git push:*)"), "{argv:?}");

    // Item 1: its flaky test, and its session's commits linked to it.
    let flaky = reader.flaky_tests(&id(1)).await.unwrap();
    assert_eq!(flaky, [(1, "a::b".to_owned())]);
    let runs = reader.runs(&id(1)).await.unwrap();
    assert!(
        runs.iter()
            .all(|r| r.base_sha.is_some() && r.head_sha.is_some()),
        "{runs:?}"
    );

    // Item 6 ran the snapshot's verdict, not the edited card's.
    let verdicts = reader.verdict_runs(&id(6)).await.unwrap();
    assert!(
        verdicts.iter().all(|v| v.command == "test -f six.txt"),
        "{verdicts:?}"
    );

    // The checkout ends clean on the claim branch, with the Done items' work only.
    assert_eq!(scene.git(&["status", "--porcelain"]), "");
    assert_eq!(scene.git(&["symbolic-ref", "--short", "HEAD"]), "main");
    for (file, kept) in [
        ("one.txt", true),
        ("six.txt", true),
        ("five.txt", false),
        ("loose.txt", false),
        ("seven.txt", false),
    ] {
        assert_eq!(scene.repo.join(file).exists(), kept, "{file}");
    }
    // The work of an item that did not end Done is set aside, not lost.
    let aside = scene.git(&["for-each-ref", "--format=%(refname)", "refs/bosun/items/"]);
    assert!(aside.contains("refs/bosun/items/demo-5"), "{aside}");
}

/// The session's credential, as its MCP configuration carries it to `bosun-mcp`.
pub(crate) fn credential_of_session(work: &Path) -> String {
    let sessions = std::fs::read_dir(work.join("sessions")).unwrap();
    let mut found = Vec::new();
    for dir in sessions {
        let text = std::fs::read_to_string(dir.unwrap().path().join("mcp.json")).unwrap();
        let config: serde_json::Value = serde_json::from_str(&text).unwrap();
        let env = &config["mcpServers"]["bosun"]["env"];
        found.push(env[session::CREDENTIAL_VAR].as_str().unwrap().to_owned());
    }
    assert_eq!(found.len(), 1, "one session, one credential");
    found.remove(0)
}

/// Sends one request on `conn` and returns its response.
pub(crate) async fn rpc(
    state: &crate::state::State,
    conn: &mut crate::api::Connection,
    method: &str,
    params: serde_json::Value,
) -> serde_json::Value {
    let line = serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
    match crate::api::handle_line(state, conn, &line.to_string()).await {
        crate::api::Answer::Reply(Some(response)) => serde_json::to_value(response).unwrap(),
        other => panic!("{method}: {other:?}"),
    }
}

pub(crate) fn error_code(response: &serde_json::Value) -> Option<i64> {
    response["error"]["code"].as_i64()
}

/// The flag after `--mcp-config` in a session's argv, as `fake-agent`'s `argv` wrote it.
pub(crate) fn mcp_config_of(argv: &Path) -> PathBuf {
    let argv = std::fs::read_to_string(argv).unwrap();
    let mut words = argv.lines();
    words.find(|w| *w == "--mcp-config").expect("--mcp-config");
    PathBuf::from(words.next().expect("its file"))
}

/// The configuration is readable by the user only.
pub(crate) fn assert_private(path: &Path) {
    #[cfg(windows)]
    {
        let file = std::fs::File::open(path).unwrap();
        bosun_proc::pipe::OwnerOnly::new()
            .unwrap()
            .verify(&file)
            .unwrap();
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "{}", path.display());
    }
}

/// A card whose contract allows the protected path `allowed`.
pub(crate) fn card_allowing(id: u64, title: &str, verdict: &str, allowed: &str) -> Card {
    let mut card = card(id, title, verdict, title);
    card.body = card.body.replace(
        "verdict = ",
        &format!("allow-protected = [\"{allowed}\"]\nverdict = "),
    );
    card
}

/// The values of trailer `key` on commit `rev` of the scene's repository.
pub(crate) fn trailer(scene: &Scene, rev: &str, key: &str) -> Vec<String> {
    let out = scene.git(&[
        "log",
        "-1",
        &format!("--format=%(trailers:key={key},valueonly)"),
        rev,
    ]);
    out.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_owned)
        .collect()
}
