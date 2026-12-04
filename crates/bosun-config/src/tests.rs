use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::*;

struct Local;

impl DiskProbe for Local {
    fn probe(&self, _: &Path) -> Disk {
        Disk::Local
    }
}

fn abs(rest: &str) -> String {
    if cfg!(windows) {
        format!(r"C:\{}", rest.replace('/', "\\"))
    } else {
        format!("/{rest}")
    }
}

fn problems(text: &str) -> Vec<String> {
    match parse(text, &Local) {
        Ok(config) => panic!("accepted: {config:?}"),
        Err(Error::Invalid(problems)) => problems.iter().map(ToString::to_string).collect(),
        Err(e) => panic!("{e}"),
    }
}

/// One identity and one repository, with `rest` appended to the repository's table.
fn with_repo(rest: &str) -> String {
    format!(
        "[identity.personal]\n\
         claude_config_dir = '{}'\n\
         database = '{}'\n\
         [repo.bosun]\n\
         path = '{}'\n\
         identity = 'personal'\n\
         {rest}",
        abs("home/.claude"),
        abs("data/personal.db"),
        abs("git/bosun"),
    )
}

#[test]
fn a_malformed_file_is_refused_with_its_line_and_column() {
    let found = problems("[daemon]\n\n[identity.personal]\ndatabase = 'unterminated\n");
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].starts_with("line 4, column "), "{found:?}");

    let found = problems("[repo.a]\npath = 'x'\npath = 'y'\n");
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].starts_with("line 3, column 1:"), "{found:?}");
}

#[test]
fn post_batch_recipes_are_opt_in_and_have_a_bounded_timeout() {
    assert!(
        parse(&with_repo(""), &Local).unwrap().repos["bosun"]
            .post_batch
            .is_none()
    );
    let config = parse(&with_repo("post_batch = { command = 'exit 0' }"), &Local).unwrap();
    let recipe = config.repos["bosun"].post_batch.as_ref().unwrap();
    assert_eq!(recipe.command, "exit 0");
    assert_eq!(recipe.timeout, Duration::from_mins(30));

    for (rest, field) in [
        ("post_batch = {}", "command"),
        ("post_batch = { command = ' ' }", "command"),
        (
            "post_batch = { command = 'exit 0', timeout = '0s' }",
            "timeout",
        ),
        (
            "post_batch = { command = 'exit 0', timeout = '3h' }",
            "timeout",
        ),
    ] {
        assert!(problems(&with_repo(rest))[0].contains(field), "{rest}");
    }
}

#[test]
fn the_web_port_is_optional_and_must_fit_a_tcp_port() {
    let default = parse("", &Local).unwrap();
    assert_eq!(default.daemon.web_port, None);
    for port in [0, 8055, u16::MAX] {
        let config = parse(&format!("[daemon]\nweb_port = {port}"), &Local).unwrap();
        assert_eq!(config.daemon.web_port, Some(port));
        assert_eq!(config.notices, []);
    }
    for bad in ["-1", "65536", "'8765'", "true"] {
        let found = problems(&format!("[daemon]\nweb_port = {bad}"));
        assert_eq!(found.len(), 1);
        assert!(found[0].contains("`daemon.web_port` must be an integer"));
    }
}

#[test]
fn the_web_token_is_optional_validated_and_redacted() {
    assert_eq!(parse("", &Local).unwrap().daemon.web_token, None);
    let bearer = "synthetic-dash_token-0123456789abcdef";
    let config = parse(&format!("[daemon]\nweb_token = '{bearer}'"), &Local).unwrap();
    assert!(!format!("{config:?}").contains(bearer));
    assert_eq!(config.daemon.web_token.unwrap().as_str(), bearer);
    for bad in [
        "",
        "short",
        "synthetic token with whitespace-0123456789",
        "bosun-operator-synthetic-0123456789abcdef",
        "a\nb",
    ] {
        let found = problems(&format!("[daemon]\nweb_token = '''{bad}'''"));
        assert!(found[0].contains("`daemon.web_token`"));
        assert!(bad.is_empty() || !found[0].contains(bad));
    }
}

#[test]
fn telegram_commands_require_an_explicit_identity_channel_chat_and_sender() {
    assert_eq!(parse("", &Local).unwrap().daemon.telegram_bot, None);
    let text = with_repo(
        "[daemon.telegram_bot]\nidentity = 'personal'\nchannel = 'ops'\n\
         chat_id = 5000000001\nsender_id = 5000000002\n",
    );
    assert_eq!(
        parse(&text, &Local).unwrap().daemon.telegram_bot,
        Some(TelegramBot {
            identity: "personal".to_owned(),
            channel: "ops".to_owned(),
            access: TelegramAccess::Legacy {
                chat_id: 5_000_000_001,
                sender_id: 5_000_000_002,
            },
            report_include_titles: false,
            draft_enabled: false,
            draft_planner: TelegramDraftPlanner::Disabled,
            draft_include_titles: false,
        })
    );
    for (from, to, diagnostic) in [
        (
            "identity = 'personal'\nchannel",
            "identity = 'other'\nchannel",
            "unknown identity",
        ),
        ("sender_id = 5000000002", "", "sender_id` is required"),
        (
            "sender_id = 5000000002",
            "sender_id = '5'",
            "sender_id` must be a positive integer",
        ),
        (
            "chat_id = 5000000001",
            "chat_id = -5",
            "chat_id` must be a positive integer",
        ),
        (
            "chat_id = 5000000001",
            "chat_id = 5\noperator = 'synthetic'",
            "unknown key",
        ),
    ] {
        let found = problems(&text.replace(from, to));
        assert!(
            found.iter().any(|error| error.contains(diagnostic)),
            "{found:?}"
        );
    }
}

#[test]
fn telegram_commands_accept_distinct_csv_user_ids_without_a_chat_pair() {
    let config = |fields: &str| {
        with_repo(&format!(
            "[daemon.telegram_bot]\nidentity = 'personal'\nchannel = 'ops'\n{fields}",
        ))
    };
    let parsed = parse(&config("allowed_user_ids = '17, 5000000001'"), &Local).unwrap();
    assert_eq!(
        parsed.daemon.telegram_bot.unwrap().access,
        TelegramAccess::Users(BTreeSet::from([17, 5_000_000_001]))
    );
    for invalid in [
        "''", "'17, '", "'17,17'", "'17,0'", "'17,-2'", "'17,abc'", "17",
    ] {
        assert!(
            problems(&config(&format!("allowed_user_ids = {invalid}")))[0]
                .contains("distinct positive integer")
        );
    }
    assert!(
        problems(&config("allowed_user_ids = '17'\nsender_id = 17"))[0]
            .contains("cannot be combined")
    );
}

#[test]
fn telegram_reporting_and_draft_settings_require_explicit_booleans() {
    let text = with_repo(
        "[daemon.telegram_bot]\nidentity = 'personal'\nchannel = 'ops'\nchat_id = 1\nsender_id = 2\n",
    );
    let read = |settings: &str| {
        parse(&format!("{text}{settings}"), &Local)
            .unwrap()
            .daemon
            .telegram_bot
            .unwrap()
    };
    let pilot = read("draft_enabled = true\n");
    assert!(pilot.draft_enabled);
    assert!(!pilot.draft_include_titles);
    assert!(!pilot.report_include_titles);
    let titles = read("draft_enabled = false\ndraft_include_titles = true\n");
    assert!(!titles.draft_enabled);
    assert!(titles.draft_include_titles);
    assert!(!titles.report_include_titles);
    let reporting = read("report_include_titles = true\n");
    assert!(reporting.report_include_titles);
    assert!(!reporting.draft_include_titles);
    for key in [
        "draft_enabled",
        "draft_include_titles",
        "report_include_titles",
    ] {
        assert!(
            problems(&format!("{text}{key} = 'true'\n"))
                .iter()
                .any(|error| error.contains(&format!(
                    "`daemon.telegram_bot.{key}` must be true or false"
                )))
        );
    }
}

#[test]
fn telegram_draft_planner_defaults_to_disabled_and_accepts_only_the_local_fake() {
    let text = with_repo(
        "[daemon.telegram_bot]\nidentity = 'personal'\nchannel = 'ops'\nchat_id = 1\nsender_id = 2\n",
    );
    for (setting, expected) in [
        ("", TelegramDraftPlanner::Disabled),
        (
            "draft_planner = 'disabled'\n",
            TelegramDraftPlanner::Disabled,
        ),
        ("draft_planner = 'fake'\n", TelegramDraftPlanner::Fake),
    ] {
        let parsed = parse(&format!("{text}{setting}"), &Local).unwrap();
        assert_eq!(parsed.daemon.telegram_bot.unwrap().draft_planner, expected);
    }
    for invalid in ["true", "'codex'"] {
        assert!(
            problems(&format!("{text}draft_planner = {invalid}\n"))
                .iter()
                .any(|error| error.contains("must be 'disabled' or 'fake'"))
        );
    }
}

#[test]
fn the_stage_0_subset_is_read() {
    let text = format!(
        "[daemon]\n\
         [identity.personal]\n\
         claude_config_dir = '{}'\n\
         database = '{}'\n\
         [repo.bosun]\n\
         path = '{}'\n\
         identity = 'personal'\n\
         [retention]\n\
         reingest_window = \"2w\"\n",
        abs("home/.claude"),
        abs("data/personal.db"),
        abs("git/bosun"),
    );
    let config = parse(&text, &Local).unwrap();
    assert_eq!(config.notices, []);
    let personal = &config.identities["personal"];
    assert_eq!(
        personal.claude_config_dir,
        PathBuf::from(abs("home/.claude"))
    );
    assert_eq!(personal.database, PathBuf::from(abs("data/personal.db")));
    assert_eq!(config.repos["bosun"].identity, "personal");
    assert_eq!(
        config.retention.reingest_window,
        Duration::from_hours(14 * 24)
    );

    // Every stage-1 key has its default.
    assert_eq!(personal.github_host, DEFAULT_GITHUB_HOST);
    assert_eq!(personal.github_login, None);
    assert_eq!(personal.gh_config_dir, None);
    assert!(personal.remote_allowlist.is_empty());
    let repo = &config.repos["bosun"];
    assert_eq!(repo.queue, None);
    assert_eq!(repo.verdict, Verdict::default());
    assert_eq!(repo.policy, Policy::default());
    assert!(!repo.policy.push);
    assert!(repo.build_dirs.is_empty());
    assert_eq!(repo.landing.mode, LandingMode::Local);
    assert!(repo.mcp_servers.is_empty());
    assert_eq!(config.budget, Budget::default());
    assert_eq!(config.daemon, Daemon::default());

    let empty = parse("", &Local).unwrap();
    assert!(empty.identities.is_empty() && empty.repos.is_empty());
    assert_eq!(
        empty.retention.reingest_window,
        read::DEFAULT_REINGEST_WINDOW
    );
}

#[test]
#[allow(clippy::too_many_lines)] // one document, every stage-1 key
fn the_stage_1_keys_are_read() {
    let text = format!(
        "[daemon]\n\
         auto_pause = false\n\
         auto_pause_idle = '45m'\n\
         question_grace = '1m'\n\
         kill_grace = '5s'\n\
         hello_timeout = '20s'\n\
         park_cap = 3\n\
         mcp_call_cap = 10\n\
         fast_death_sessions = 4\n\
         fast_death_within = '90s'\n\
         [identity.personal]\n\
         claude_config_dir = '{}'\n\
         database = '{}'\n\
         github_host = 'github.example'\n\
         github_login = 'someone'\n\
         gh_config_dir = '{}'\n\
         git_config = '{}'\n\
         ssh_key = '{}'\n\
         codex_home = '{}'\n\
         remote_allowlist = ['someone', 'an-org', 'someone']\n\
         author_allowlist = ['someone']\n\
         [repo.bosun]\n\
         path = '{}'\n\
         identity = 'personal'\n\
         build_dirs = ['target/', 'out']\n\
         queue = {{ kind = 'projects', owner = 'someone', number = 7 }}\n\
         model = 'opus'\n\
         verdict = {{ timeout = '10m', shell = 'bash' }}\n\
         landing = {{ mode = 'local' }}\n\
         [repo.bosun.policy]\n\
         protected = ['tests/harness/', 'xtask/src/lint.rs']\n\
         push = true\n\
         [repo.bosun.mcp_servers.docs]\n\
         command = 'docs-server'\n\
         args = ['--stdio', '-v']\n\
         env = {{ LEVEL = 'info' }}\n\
         [repo.other]\n\
         path = '{}'\n\
         identity = 'personal'\n\
         queue = {{ kind = 'local_file', file = '{}' }}\n\
         model = 'claude-sonnet-4-5'\n\
         [budget]\n\
         item_eqv = 5_000_000\n\
         item_wall_clock = '2h'\n\
         daily_eqv = 40_000_000\n\
         reserve_eqv = 5_000_000\n",
        abs("home/.claude"),
        abs("data/personal.db"),
        abs("home/gh"),
        abs("home/gitconfig"),
        abs("home/ssh/id"),
        abs("home/codex"),
        abs("git/bosun"),
        abs("git/other"),
        abs("git/other/cards.toml"),
    );
    let config = parse(&text, &Local).unwrap();
    assert_eq!(config.notices, []);

    assert_eq!(
        config.daemon,
        Daemon {
            auto_pause: false,
            auto_pause_idle: Duration::from_mins(45),
            question_grace: Duration::from_mins(1),
            kill_grace: Duration::from_secs(5),
            hello_timeout: Duration::from_secs(20),
            park_cap: 3,
            mcp_call_cap: 10,
            fast_death_sessions: 4,
            fast_death_within: Duration::from_secs(90),
            web_port: None,
            web_token: None,
            telegram_bot: None,
        }
    );

    let personal = &config.identities["personal"];
    assert_eq!(personal.github_host, "github.example");
    assert_eq!(personal.github_login.as_deref(), Some("someone"));
    assert_eq!(personal.gh_config_dir, Some(PathBuf::from(abs("home/gh"))));
    assert_eq!(
        personal.git_config,
        Some(PathBuf::from(abs("home/gitconfig")))
    );
    assert_eq!(personal.ssh_key, Some(PathBuf::from(abs("home/ssh/id"))));
    assert_eq!(personal.codex_home, Some(PathBuf::from(abs("home/codex"))));
    assert_eq!(
        personal.remote_allowlist,
        BTreeSet::from(["an-org".to_owned(), "someone".to_owned()])
    );
    assert_eq!(
        personal.author_allowlist,
        BTreeSet::from(["someone".to_owned()])
    );

    let repo = &config.repos["bosun"];
    assert_eq!(
        repo.queue,
        Some(Queue::Projects {
            owner: "someone".to_owned(),
            number: 7
        })
    );
    assert_eq!(repo.model.as_deref(), Some("opus"));
    assert_eq!(repo.verdict.timeout, Duration::from_mins(10));
    assert_eq!(repo.verdict.shell.as_deref(), Some("bash"));
    assert_eq!(
        repo.build_dirs,
        BTreeSet::from(["out".to_owned(), "target".to_owned()])
    );
    assert_eq!(
        repo.policy.protected,
        BTreeSet::from([
            ".gitignore".to_owned(),
            "tests/harness".to_owned(),
            "xtask/src/lint.rs".to_owned(),
        ])
    );
    assert!(repo.policy.push);
    assert!(repo.policy.protects("tests/harness/run.rs"));
    let docs = &repo.mcp_servers["docs"];
    assert_eq!(docs.command, "docs-server");
    assert_eq!(docs.args, ["--stdio", "-v"]);
    assert_eq!(docs.env["LEVEL"], "info");

    assert_eq!(
        config.repos["other"].queue,
        Some(Queue::LocalFile {
            file: PathBuf::from(abs("git/other/cards.toml"))
        })
    );

    assert_eq!(
        config.budget,
        Budget {
            item_eqv: Some(5_000_000),
            item_wall_clock: Some(Duration::from_hours(2)),
            daily_eqv: Some(40_000_000),
            reserve_eqv: 5_000_000,
        }
    );
}

#[test]
fn a_board_queue_is_read() {
    let text = with_repo("queue = { kind = 'board' }\nmodel = 'opus'\n");
    let config = parse(&text, &Local).unwrap();
    assert_eq!(config.repos["bosun"].queue, Some(Queue::Board));
    assert!(config.notices.is_empty(), "{:?}", config.notices);

    let extra = text.replace("kind = 'board'", "kind = 'board', owner = 'someone'");
    let config = parse(&extra, &Local).unwrap();
    assert_eq!(config.repos["bosun"].queue, Some(Queue::Board));
    assert_eq!(config.notices.len(), 1);
    assert!(
        config.notices[0]
            .to_string()
            .contains("`repo.bosun.queue.owner` is not read in this version; ignored")
    );

    let found = problems(&text.replace("'board'", "'jira'"));
    assert_eq!(found.len(), 1, "{found:#?}");
    for kind in ["local_file", "projects", "board"] {
        assert!(found[0].contains(&format!("\"{kind}\"")), "{found:#?}");
    }
}

#[test]
fn the_board_kind_changes_the_hash() {
    let hash = |queue: &str| {
        parse(&with_repo(&format!("model = 'opus'\n{queue}")), &Local)
            .unwrap()
            .repo_hash("bosun")
            .unwrap()
    };
    let board = hash("queue = { kind = 'board' }\n");
    for other in [
        String::new(),
        format!(
            "queue = {{ kind = 'local_file', file = '{}' }}\n",
            abs("git/bosun/cards.toml")
        ),
        "queue = { kind = 'projects', owner = 'someone', number = 7 }\n".to_owned(),
    ] {
        assert_ne!(board, hash(&other), "{other:?}");
    }
}

#[test]
fn later_sections_and_keys_are_ignored_with_a_notice() {
    let text = format!(
        "[daemon]\nhttp_port = 8080\n\
         [identity.personal]\n\
         claude_config_dir = '{}'\n\
         database = '{}'\n\
         runners = []\n\
         [repo.bosun]\npath = '{}'\nidentity = 'personal'\n\
         report = {{ cost = true }}\n\
         landing = {{ mode = 'local', pr = {{ title = 'x' }} }}\n\
         [budget]\ndaily = 1\n\
         [notify.telegram]\nchat = 1\n",
        abs("home/.claude"),
        abs("data/personal.db"),
        abs("git/bosun"),
    );
    let config = parse(&text, &Local).unwrap();
    let notices: Vec<String> = config.notices.iter().map(ToString::to_string).collect();
    assert_eq!(
        notices,
        [
            "line 2, column 1: `daemon.http_port` is not read in this version; ignored",
            "line 6, column 1: `identity.personal.runners` is not read in this version; ignored",
            "line 10, column 1: `repo.bosun.report` is not read in this version; ignored",
            "line 11, column 36: `repo.bosun.landing.pr.title` is not read in this version; \
             ignored",
            "line 13, column 1: `budget.daily` is not read in this version; ignored",
            "line 14, column 2: section `notify` is not read in this version; ignored",
        ]
    );
}

#[test]
fn shapes_are_checked() {
    let found = problems(
        "[identity.personal]\nclaude_config_dir = 'relative/dir'\n\
         [repo.x]\npath = 1\n\
         [retention]\nreingest_window = '30 days'\n\
         [unknown]\n",
    );
    assert_eq!(found.len(), 6, "{found:?}");
    assert!(
        found[0].contains("`identity.personal` has no `database`"),
        "{found:?}"
    );
    assert!(found[1].contains("must be absolute"), "{found:?}");
    assert!(found[2].contains("`repo.x` has no `identity`"), "{found:?}");
    assert!(
        found[3].contains("`repo.x.path` must be a string"),
        "{found:?}"
    );
    assert!(
        found[4].contains("expected a positive whole number"),
        "{found:?}"
    );
    assert!(found[5].contains("unknown section `unknown`"), "{found:?}");
}

#[test]
fn stage_1_shapes_are_checked() {
    let found = problems(&with_repo(
        "build_dirs = ['C:/abs', 'a\\b']\n\
         queue = { kind = 'jira' }\n\
         model = 'opus'\n\
         verdict = { timeout = '0s' }\n\
         [repo.bosun.policy]\n\
         protect = ['tests']\n\
         protected = ['src/*.rs']\n\
         push = 'no'\n\
         [repo.bosun.mcp_servers.bosun]\n\
         command = 'x'\n\
         [repo.bosun.mcp_servers.docs]\n\
         args = []\n\
         [daemon]\n\
         park_cap = 0\n\
         [budget]\n\
         daily_eqv = 10\n\
         reserve_eqv = 10\n",
    ));
    let expected = [
        "`repo.bosun.build_dirs` holds \"C:/abs\": it must be relative",
        "`repo.bosun.build_dirs` holds \"a\\\\b\": use `/`",
        "`repo.bosun.queue.kind` is \"jira\"",
        "`repo.bosun.verdict.timeout` is \"0s\"",
        "unknown key `repo.bosun.policy.protect`",
        "`repo.bosun.policy.protected` holds \"src/*.rs\": wildcards are not supported",
        "`repo.bosun.policy.push` must be true or false",
        "the name `bosun` is the daemon's own server",
        "`repo.bosun.mcp_servers.docs` has no `command`",
        "`daemon.park_cap` must be a positive whole number",
        "`budget.reserve_eqv` is 10, not less than `budget.daily_eqv` (10)",
    ];
    assert_eq!(found.len(), expected.len(), "{found:#?}");
    for (found, expected) in found.iter().zip(expected) {
        assert!(found.contains(expected), "{found:?} lacks {expected:?}");
        assert!(found.starts_with("line "), "{found:?} has no location");
    }
}

#[test]
fn identities_never_share_a_bundle_path() {
    let identity = |name: &str, gh: &str| {
        format!(
            "[identity.{name}]\nclaude_config_dir = '{}'\ndatabase = '{}'\n\
             gh_config_dir = '{}'\n",
            abs(&format!("home/{name}/.claude")),
            abs(&format!("data/{name}.db")),
            abs(gh),
        )
    };
    let found = problems(&(identity("personal", "home/gh") + &identity("work", "home/gh")));
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(
        found[0].contains(
            "`identity.personal` and `identity.work` share the gh configuration directory"
        ),
        "{found:?}"
    );
    parse(
        &(identity("personal", "home/gh-1") + &identity("work", "home/gh-2")),
        &Local,
    )
    .unwrap();
}

#[test]
fn landing_shapes_are_checked() {
    let found = problems(&with_repo(
        "landing = { mode = 'push', target = 'refs/heads/main', merge = { method = 'rebase', \
         when = 'now' }, pr = { draft = 'yes', reviewers = [' x'], labels = [''], auto = 1 } }
",
    ));
    let expected = [
        "`repo.bosun.landing.mode` is \"push\"; it is \"local\", \"merge\" or \"pr\"",
        "`repo.bosun.landing.target` is \"refs/heads/main\"; write the bare branch name",
        "`repo.bosun.landing.merge.method` is \"rebase\"",
        "unknown key `repo.bosun.landing.merge.when`",
        "`repo.bosun.landing.pr.draft` must be true or false",
        "`repo.bosun.landing.pr.reviewers` holds \" x\"",
        "`repo.bosun.landing.pr.labels` holds \"\"",
        "unknown key `repo.bosun.landing.pr.auto`",
    ];
    assert_eq!(found.len(), expected.len(), "{found:#?}");
    for (found, expected) in found.iter().zip(expected) {
        assert!(found.contains(expected), "{found:?} lacks {expected:?}");
        assert!(found.starts_with("line 7, "), "{found:?} has no location");
    }
    for target in ["", "a b", "-x"] {
        let found = problems(&with_repo(&format!(
            "landing = {{ target = '{target}' }}
"
        )));
        assert_eq!(found.len(), 1, "{target:?}: {found:?}");
        assert!(
            found[0].contains("`repo.bosun.landing.target` is"),
            "{found:?}"
        );
    }
    // `merge` is read with `mode = "merge"` only.
    let found = problems(&with_repo(
        "landing = { mode = 'local', merge = { method = 'squash' } }
",
    ));
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(
        found[0].contains("`repo.bosun.landing.merge` is set with the mode \"local\""),
        "{found:?}"
    );
}

/// #133: a repository with a queue needs a `model` or `preset`; an ingest-only repository
/// needs neither. A model must be a non-empty word.
/// `mutant_config_queue_without_model` accepts the missing model.
#[test]
fn a_repository_with_a_queue_and_no_model_is_refused() {
    let queue = "queue = { kind = 'projects', owner = 'someone', number = 7 }\n";
    let found = problems(&with_repo(queue));
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(
        found[0].contains("`repo.bosun` has a `queue` and no `model` or `preset`"),
        "{found:?}"
    );
    assert!(found[0].starts_with("line "), "{found:?} has no location");

    let config = parse(&with_repo(&format!("{queue}model = 'opus'\n")), &Local).unwrap();
    assert_eq!(config.repos["bosun"].model.as_deref(), Some("opus"));
    let ingest_only = parse(&with_repo(""), &Local).unwrap();
    assert_eq!(ingest_only.repos["bosun"].model, None);

    let found = problems(&with_repo(&format!("{queue}model = ' '\n")));
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(
        found[0].contains("`repo.bosun.model` is \" \""),
        "{found:?}"
    );
}

#[test]
fn a_policy_that_omits_gitignore_still_protects_it() {
    for rest in [
        "",
        "[repo.bosun.policy]\n",
        "[repo.bosun.policy]\nprotected = ['tests']\n",
    ] {
        let config = parse(&with_repo(rest), &Local).unwrap();
        let policy = &config.repos["bosun"].policy;
        assert!(policy.protects(".gitignore"), "{rest:?}: {policy:?}");
        assert!(policy.protects("crates/a/.gitignore"), "{rest:?}");
        assert!(!policy.protects("src/main.rs"), "{rest:?}");
    }
    // Listing it explicitly is the same policy as leaving it out.
    let implicit = parse(
        &with_repo("[repo.bosun.policy]\nprotected = ['tests']\n"),
        &Local,
    )
    .unwrap();
    let explicit = parse(
        &with_repo("[repo.bosun.policy]\nprotected = ['.gitignore', 'tests']\n"),
        &Local,
    )
    .unwrap();
    assert_eq!(
        implicit.repos["bosun"].policy,
        explicit.repos["bosun"].policy
    );
}

#[test]
fn the_policy_hash_follows_protected_paths_only() {
    let base = with_repo(
        "# the freeze list\n\
         build_dirs = ['target']\n\
         [repo.bosun.policy]\n\
         protected = ['tests/harness', 'xtask/src/lint.rs']\n\
         push = false\n",
    );
    // The same values: keys and entries reordered, comments and spacing edited.
    let reordered = format!(
        "[repo.bosun]  # moved first\n\
         identity = 'personal'\n\
         path = '{}'\n\
         build_dirs = [ 'target', ]\n\
         [repo.bosun.policy]\n\
         push = false # still denied\n\
         protected = [\n  'xtask/src/lint.rs',\n  'tests/harness',  # a comment\n]\n\
         [identity.personal]\n\
         database = '{}'\n\
         claude_config_dir = '{}'\n",
        abs("git/bosun"),
        abs("data/personal.db"),
        abs("home/.claude"),
    );
    let changed = base.replace("tests/harness", "tests/harness2");
    let push = base.replace("push = false", "push = true");

    let hashes = |text: &str| {
        let config = parse(text, &Local).unwrap();
        (
            config.repos["bosun"].policy.hash(),
            config.repo_hash("bosun").unwrap(),
        )
    };
    let (base_policy, base_repo) = hashes(&base);
    assert_eq!(base_policy.len(), 64);
    assert!(base_policy.bytes().all(|b| b.is_ascii_hexdigit()));
    assert_eq!(hashes(&reordered), (base_policy.clone(), base_repo.clone()));

    let (changed_policy, changed_repo) = hashes(&changed);
    assert_ne!(changed_policy, base_policy, "a protected path changed");
    assert_ne!(changed_repo, base_repo, "a protected path changed");

    let (push_policy, push_repo) = hashes(&push);
    assert_ne!(push_policy, base_policy, "push changed");
    assert_ne!(push_repo, base_repo, "push changed");
}

#[test]
fn a_command_guard_is_read_and_validated() {
    let config = |guard: &str| with_repo(&format!("[repo.bosun.policy]\n{guard}\n"));
    let valid =
        "command_guard = { run = ['python', '{file}'], file = '.claude/hooks/test_guard.py' }";
    let read = |guard: &str| parse(&config(guard), &Local).unwrap();
    let configured = read(valid);
    let policy = &configured.repos["bosun"].policy;
    let guard = policy.command_guard.as_ref().unwrap();
    assert_eq!(guard.run, ["python", "{file}"]);
    assert_eq!(guard.file, ".claude/hooks/test_guard.py");
    assert!(read("").repos["bosun"].policy.command_guard.is_none());
    for other in [
        String::new(),
        valid.replace("python", "python3"),
        valid.replace("test_guard.py", "guard.py"),
    ] {
        let other = read(&other);
        assert_ne!(policy.hash(), other.repos["bosun"].policy.hash());
        assert_ne!(configured.repo_hash("bosun"), other.repo_hash("bosun"));
    }
    for (bad, problem) in [
        (valid.replace("run =", "runs ="), "unknown key"),
        (valid.replace("'python', '{file}'", ""), "needs a program"),
        (valid.replace(", '{file}'", ""), "exactly one literal"),
        (
            valid.replace("'{file}'", "'{file}', '{file}'"),
            "exactly one literal",
        ),
        (valid.replace(".claude/hooks", "/hooks"), "relative"),
        (valid.replace(".claude/hooks", "C:/hooks"), "relative"),
        (valid.replace(".claude/hooks", "hooks/.."), "`..` segment"),
        (valid.replace(".claude/hooks", "hooks\\bin"), "use `/`"),
    ] {
        let found = problems(&config(&bad));
        assert!(
            found.iter().any(|line| line.contains(problem)),
            "{bad}: {found:?}"
        );
    }
}

#[test]
fn the_repository_hash_covers_what_governs_its_items() {
    let base = with_repo("")
        + &format!(
            "[repo.other]\npath = '{}'\nidentity = 'personal'\n",
            abs("git/other")
        );
    let hash = |text: &str| parse(text, &Local).unwrap().repo_hash("bosun").unwrap();
    let before = hash(&base);

    // Its own keys, its identity, the budget and the daemon section change it.
    for edit in [
        base.replace("[repo.other]", "verdict = { timeout = '5m' }\n[repo.other]"),
        base.replace(
            "identity = 'personal'\n[repo.other]",
            "identity = 'personal'\nqueue = { kind = 'projects', owner = 'o', number = 1 }\n\
             model = 'opus'\n[repo.other]",
        ),
        base.replace(
            "identity = 'personal'\n[repo.other]",
            "identity = 'personal'\nmodel = 'haiku'\n[repo.other]",
        ),
        base.replace("[repo.bosun]", "github_login = 'x'\n[repo.bosun]"),
        base.clone() + "[budget]\nitem_eqv = 1\n",
        base.clone() + "[daemon]\npark_cap = 1\n",
    ] {
        assert_ne!(hash(&edit), before, "{edit}");
    }
    // Another repository, retention and a later section do not.
    for edit in [
        base.clone() + "build_dirs = ['target']\n",
        base.clone() + "[retention]\nreingest_window = '1w'\n",
        base.clone() + "[notify.x]\n",
    ] {
        assert_eq!(hash(&edit), before, "{edit}");
    }
    assert_eq!(parse(&base, &Local).unwrap().repo_hash("missing"), None);
}

#[test]
fn a_broken_edit_keeps_the_previous_configuration() {
    let good = with_repo("[repo.bosun.policy]\nprotected = ['tests']\n");
    let previous = parse(&good, &Local).unwrap();

    // Malformed TOML, and well-formed TOML that fails validation.
    for (broken, at) in [
        (good.replace("['tests']", "['tests'"), "line 8, column "),
        (
            good.replace("identity = 'personal'", "identity = 'nobody'"),
            "line 6, column 12:",
        ),
        (
            with_repo("landing = { mode = 'merge' }\n"),
            "line 7, column 20:",
        ),
    ] {
        let reloaded = reload(previous.clone(), &broken, &Local);
        assert_eq!(reloaded.config, previous, "{broken}");
        let Some(Error::Invalid(problems)) = reloaded.error else {
            panic!("no error for {broken}");
        };
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].to_string().starts_with(at), "{problems:?}");
    }

    // A valid edit is adopted.
    let edited = good.replace("['tests']", "['tests', 'gate.sh']");
    let reloaded = reload(previous.clone(), &edited, &Local);
    assert!(reloaded.error.is_none());
    assert_ne!(reloaded.config, previous);
    assert!(reloaded.config.repos["bosun"].policy.protects("gate.sh"));
}

#[test]
fn load_reports_an_unreadable_file() {
    let missing = std::env::temp_dir().join("bosun-config-test-missing.toml");
    assert!(matches!(load(&missing, &Local), Err(Error::Read { .. })));
}

#[test]
fn the_default_location_follows_the_platform() {
    let root = PathBuf::from(abs("profile"));
    let env = |name: &str| -> Option<OsString> {
        match name {
            "LOCALAPPDATA" | "HOME" => Some(root.clone().into()),
            _ => None,
        }
    };
    let expected = if cfg!(windows) {
        root.join("bosun")
    } else if cfg!(target_os = "macos") {
        root.join("Library")
            .join("Application Support")
            .join("bosun")
    } else {
        root.join(".config").join("bosun")
    };
    assert_eq!(default_path_in(&env), Some(expected.join("config.toml")));

    let explicit = PathBuf::from(abs("elsewhere/bosun.toml"));
    let env = |name: &str| (name == "BOSUN_CONFIG").then(|| explicit.clone().into());
    assert_eq!(default_path_in(&env), Some(explicit.clone()));

    assert_eq!(default_path_in(&|_| None), None);
}

#[test]
fn a_resource_needs_a_positive_capacity_and_a_known_scope() {
    let found = problems(
        "[resource.target]\n\
         kind = 'build-dir'\n\
         capacity = 0\n\
         [resource.gpu]\n\
         kind = 'gpu'\n\
         scope = 'planet'\n\
         [resource.device]\n\
         capacity = 2\n\
         sharing = 'all'\n",
    );
    let expected = [
        "line 3, column 12: `resource.target.capacity` must be a positive whole number",
        "line 6, column 9: `resource.gpu.scope` is \"planet\"; it is \"machine\", \"identity\" \
         or \"repository\"",
        "line 7, column 11: `resource.device` has no `kind`",
        "line 9, column 1: unknown key `resource.device.sharing`",
    ];
    assert_eq!(found.len(), expected.len(), "{found:#?}");
    for (found, expected) in found.iter().zip(expected) {
        assert!(found.starts_with(expected), "{found:?} is not {expected:?}");
    }

    let config = parse(
        "[resource.target]\n\
         kind = 'build-dir'\n\
         [resource.gpu]\n\
         kind = 'gpu'\n\
         capacity = 2\n\
         scope = 'identity'\n",
        &Local,
    )
    .unwrap();
    assert_eq!(config.notices, []);
    let target = &config.resources["target"];
    assert_eq!(target.kind, "build-dir");
    assert_eq!(target.capacity, 1);
    assert_eq!(target.scope, Scope::Machine);
    let gpu = &config.resources["gpu"];
    assert_eq!((gpu.capacity, gpu.scope), (2, Scope::Identity));
    assert!(parse("", &Local).unwrap().resources.is_empty());
}

#[test]
fn a_resource_artifact_needs_a_local_path_a_device_path_and_a_digest_command() {
    let config = parse(
        "[resource.rig]\n\
         kind = 'device'\n\
         [resource.rig.artifact.app]\n\
         local = 'out/app'\n\
         device = '/tmp/app'\n\
         digest = 'sha256sum \"$BOSUN_ARTIFACT_DEVICE\"'\n\
         timeout = '30s'\n\
         [resource.rig.artifact.lib]\n\
         local = 'out/lib'\n\
         device = '/tmp/lib'\n\
         digest = 'sha256sum /tmp/lib'\n",
        &Local,
    )
    .unwrap();
    assert_eq!(config.notices, []);
    let rig = &config.resources["rig"];
    let app = &rig.artifacts["app"];
    assert_eq!(
        (app.local.as_str(), app.device.as_str(), app.digest.as_str()),
        (
            "out/app",
            "/tmp/app",
            "sha256sum \"$BOSUN_ARTIFACT_DEVICE\""
        )
    );
    assert_eq!(app.timeout, Duration::from_secs(30));
    assert_eq!(rig.artifacts["lib"].timeout, Duration::from_mins(2));
    assert!(
        parse("[resource.target]\nkind = 'build-dir'\n", &Local)
            .unwrap()
            .resources["target"]
            .artifacts
            .is_empty()
    );

    let found = problems(
        "[resource.rig]\n\
         kind = 'device'\n\
         [resource.rig.artifact.nodigest]\n\
         local = 'out/app'\n\
         device = '/tmp/app'\n\
         [resource.rig.artifact.nolocal]\n\
         device = '/tmp/app'\n\
         digest = 'true'\n\
         [resource.rig.artifact.up]\n\
         local = '../app'\n\
         device = '/tmp/app'\n\
         digest = 'true'\n\
         [resource.rig.artifact.pushing]\n\
         local = 'out/app'\n\
         device = '/tmp/app'\n\
         digest = 'true'\n\
         push = 'adb push out/app /tmp/app'\n\
         [resource.rig.artifact.'a b']\n\
         local = 'out/app'\n\
         device = '/tmp/app'\n\
         digest = 'true'\n",
    );
    let expected = [
        "`resource.rig.artifact.nodigest` has no `digest`",
        "`resource.rig.artifact.nolocal` has no `local`",
        "`resource.rig.artifact.up.local` is \"../app\"; a relative path has no `..` component",
        "unknown key `resource.rig.artifact.pushing.push`; an artifact has `local`, `device`, \
         `digest` and `timeout`",
        "`resource.rig.artifact.a b`: a name is ASCII letters, digits, `-` and `_`",
    ];
    assert_eq!(found.len(), expected.len(), "{found:#?}");
    for expected in expected {
        assert!(
            found.iter().any(|found| found.contains(expected)),
            "{expected:?} is not in {found:#?}"
        );
    }
}

/// `quarantine_grace` (#206): `60s` by default, `0s` turns the watch off, at most `10m`, and
/// refused without `probe` as `probe_timeout` is. `mutant_config_quarantine_grace_without_probe`
/// accepts it without one.
#[test]
fn a_quarantine_grace_needs_a_probe_and_at_most_ten_minutes() {
    let config = parse(
        "[resource.rig]\n\
         kind = 'device'\n\
         probe = 'true'\n\
         quarantine_grace = '10m'\n\
         [resource.off]\n\
         kind = 'device'\n\
         probe = 'true'\n\
         quarantine_grace = '0s'\n\
         [resource.plain]\n\
         kind = 'device'\n\
         probe = 'true'\n",
        &Local,
    )
    .unwrap();
    assert_eq!(config.notices, []);
    assert_eq!(
        config.resources["rig"].quarantine_grace,
        Duration::from_mins(10)
    );
    assert_eq!(config.resources["off"].quarantine_grace, Duration::ZERO);
    assert_eq!(config.resources["plain"].quarantine_grace, QUARANTINE_GRACE);
    assert_eq!(QUARANTINE_GRACE, Duration::from_secs(60));

    let found = problems(
        "[resource.a]\n\
         kind = 'device'\n\
         quarantine_grace = '30s'\n\
         [resource.b]\n\
         kind = 'device'\n\
         probe = 'true'\n\
         quarantine_grace = '11m'\n\
         [resource.c]\n\
         kind = 'device'\n\
         probe = 'true'\n\
         quarantine_grace = 'soon'\n",
    );
    let expected = [
        "line 3, column 1: `resource.a.quarantine_grace` without `probe`",
        "line 7, column 1: `resource.b.quarantine_grace` is 660s; at most 600s",
        "line 11, column 20: `resource.c.quarantine_grace` is \"soon\"",
    ];
    assert_eq!(found.len(), expected.len(), "{found:#?}");
    for (found, expected) in found.iter().zip(expected) {
        assert!(found.starts_with(expected), "{found:?} is not {expected:?}");
    }
}

#[test]
fn a_resource_probe_has_a_command_and_a_timeout() {
    let config = parse(
        "[resource.rig]\n\
         kind = 'device'\n\
         probe = 'adb get-state'\n\
         probe_timeout = '5s'\n\
         [resource.slow]\n\
         kind = 'device'\n\
         probe = 'true'\n\
         probe_timeout = '60s'\n\
         [resource.plain]\n\
         kind = 'device'\n\
         probe = 'true'\n\
         [resource.none]\n\
         kind = 'gpu'\n",
        &Local,
    )
    .unwrap();
    assert_eq!(config.notices, []);
    let rig = &config.resources["rig"];
    assert_eq!(rig.probe.as_deref(), Some("adb get-state"));
    assert_eq!(rig.probe_timeout, Duration::from_secs(5));
    assert_eq!(
        config.resources["slow"].probe_timeout,
        Duration::from_secs(60)
    );
    assert_eq!(
        config.resources["plain"].probe_timeout,
        Duration::from_secs(10)
    );
    assert_eq!(config.resources["none"].probe, None);

    let both = parse(
        "[resource.rig]\n\
         kind = 'device'\n\
         probe = 'adb get-state'\n\
         [resource.rig.artifact.app]\n\
         local = 'out/app'\n\
         device = '/tmp/app'\n\
         digest = 'true'\n",
        &Local,
    )
    .unwrap();
    let rig = &both.resources["rig"];
    assert_eq!(rig.probe.as_deref(), Some("adb get-state"));
    assert_eq!(rig.artifacts["app"].device, "/tmp/app");

    let found = problems(
        "[resource.a]\n\
         kind = 'device'\n\
         probe_timeout = '5s'\n\
         [resource.b]\n\
         kind = 'device'\n\
         probe = ''\n\
         [resource.c]\n\
         kind = 'device'\n\
         probe = 'true'\n\
         probe_timeout = '2m'\n",
    );
    let expected = [
        "line 3, column 1: `resource.a.probe_timeout` without `probe`",
        "line 6, column 1: `resource.b.probe` is empty",
        "line 10, column 1: `resource.c.probe_timeout` is 120s",
    ];
    assert_eq!(found.len(), expected.len(), "{found:#?}");
    for (found, expected) in found.iter().zip(expected) {
        assert!(found.starts_with(expected), "{found:?} is not {expected:?}");
    }
}

#[test]
fn a_sampled_device_has_a_serial_a_period_and_a_probe() {
    let device = |adb: &str| {
        format!(
            "[resource.phone]\nkind = 'device'\nprobe = 'adb get-state'\n[resource.phone.adb]\n{adb}"
        )
    };
    let config = parse(&device("serial = 'FIXTURE0001'\n"), &Local).unwrap();
    assert_eq!(config.notices, []);
    let adb = config.resources["phone"].adb.as_ref().unwrap();
    assert_eq!(adb.serial, "FIXTURE0001");
    assert_eq!(adb.every, Duration::from_secs(30));
    assert_eq!(
        config.retention.device_samples,
        Duration::from_hours(7 * 24)
    );

    for (adb, serial, every) in [
        ("serial = '127.0.0.1:5555'\n", "127.0.0.1:5555", 30),
        ("serial = 'FIXTURE0001'\nevery = '5s'\n", "FIXTURE0001", 5),
        (
            "serial = 'FIXTURE0001'\nevery = '10m'\n",
            "FIXTURE0001",
            600,
        ),
    ] {
        let config = parse(&device(adb), &Local).unwrap();
        let read = config.resources["phone"].adb.as_ref().unwrap();
        assert_eq!(read.serial, serial, "{adb}");
        assert_eq!(read.every, Duration::from_secs(every), "{adb}");
    }
    assert_eq!(
        parse(TARGET_RESOURCE, &Local).unwrap().resources["target"].adb,
        None
    );

    let long = "F".repeat(65);
    for serial in ["FIXTURE 0001", "FIXTURE0001;reboot", "", long.as_str()] {
        let found = problems(&device(&format!("serial = '{serial}'\n")));
        let expected = format!(
            "line 5, column 10: `resource.phone.adb.serial` is {serial:?}; expected an adb \
             serial: letters, digits, `.`, `:`, `-`, `_`"
        );
        assert_eq!(found, [expected], "{serial:?}");
    }
    for every in ["4s", "11m"] {
        let found = problems(&device(&format!(
            "serial = 'FIXTURE0001'\nevery = '{every}'\n"
        )));
        assert_eq!(found.len(), 1, "{found:#?}");
        assert!(
            found[0].starts_with("line 6, column 1: `resource.phone.adb.every` is"),
            "{found:?}"
        );
    }

    let found = problems(
        "[resource.a]\n\
         kind = 'device'\n\
         [resource.a.adb]\n\
         serial = 'FIXTURE0001'\n\
         [resource.b]\n\
         kind = 'device'\n\
         probe = 'true'\n\
         scope = 'identity'\n\
         [resource.b.adb]\n\
         serial = 'FIXTURE0001'\n\
         [resource.c]\n\
         kind = 'device'\n\
         probe = 'true'\n\
         [resource.c.adb]\n\
         every = '30s'\n\
         [resource.d]\n\
         kind = 'device'\n\
         probe = 'true'\n\
         [resource.d.adb]\n\
         serial = 'FIXTURE0001'\n\
         push = 'app'\n",
    );
    let expected = [
        "line 3, column 13: `resource.a.adb` without `probe`: a sampled device has a `probe`, \
         which guards its claims",
        "line 9, column 13: `resource.b.adb` on another scope: a device is one thing on this \
         machine: `scope` is `machine`",
        "line 14, column 13: `resource.c.adb` has no `serial`",
        "line 21, column 1: unknown key `resource.d.adb.push`",
    ];
    assert_eq!(found.len(), expected.len(), "{found:#?}");
    for (found, expected) in found.iter().zip(expected) {
        assert!(found.starts_with(expected), "{found:?} is not {expected:?}");
    }

    let config = parse("[retention]\ndevice_samples = '2w'\n", &Local).unwrap();
    assert_eq!(
        config.retention.device_samples,
        Duration::from_hours(14 * 24)
    );
    let found = problems("[retention]\ndevice_samples = '90m'\n");
    assert_eq!(
        found,
        [
            "line 2, column 18: `retention.device_samples` is \"90m\"; expected a positive whole \
          number of hours, days or weeks, such as \"7d\""
        ]
    );
}

/// #11 B: `[resource.<name>.adb.limit.<metric>]` reads a metric, a `hold` and a `hysteresis` in
/// tenths, in the file's order, with the metric's default hysteresis; a value with two
/// decimals, out of range, a hysteresis not below the hold, an unknown metric and `suspend`
/// (not available yet) are each refused at their line.
#[test]
fn a_device_limit_has_a_metric_a_threshold_and_a_hysteresis() {
    let device = |limits: &str| {
        format!(
            "[resource.phone]\nkind = 'device'\nprobe = 'adb get-state'\n[resource.phone.adb]\n\
             serial = 'FIXTURE0001'\n{limits}"
        )
    };
    let config = parse(
        &device(
            "[resource.phone.adb.limit.battery_c]\nhold = 42\n\
             [resource.phone.adb.limit.zone_c]\nhold = 45.5\nhysteresis = 3\n\
             [resource.phone.adb.limit.thermal_status]\nhold = 3\n",
        ),
        &Local,
    )
    .unwrap();
    assert_eq!(config.notices, []);
    let adb = config.resources["phone"].adb.as_ref().unwrap();
    assert_eq!(
        adb.limits,
        [
            Limit {
                metric: Metric::BatteryC,
                hold_tenths: 420,
                hysteresis_tenths: 20
            },
            Limit {
                metric: Metric::ZoneC,
                hold_tenths: 455,
                hysteresis_tenths: 30
            },
            Limit {
                metric: Metric::ThermalStatus,
                hold_tenths: 30,
                hysteresis_tenths: 10
            },
        ]
    );
    let plain = parse(&device(""), &Local).unwrap();
    assert_eq!(plain.resources["phone"].adb.as_ref().unwrap().limits, []);

    for (limit, expected) in [
        (
            "[resource.phone.adb.limit.battery_c]\nhold = 42.25\n",
            "line 7, column 8: `resource.phone.adb.limit.battery_c.hold` must be a number with \
             at most one decimal",
        ),
        (
            "[resource.phone.adb.limit.battery_c]\nhold = 101\n",
            "line 7, column 1: `resource.phone.adb.limit.battery_c.hold` is out of range: from \
             20 C to 100 C",
        ),
        (
            "[resource.phone.adb.limit.thermal_status]\nhold = 7\n",
            "line 7, column 1: `resource.phone.adb.limit.thermal_status.hold` is out of range: \
             from 1 to 6",
        ),
        (
            "[resource.phone.adb.limit.battery_c]\nhold = 42\nhysteresis = 50\n",
            "line 8, column 1: `resource.phone.adb.limit.battery_c.hysteresis` is not less than \
             `resource.phone.adb.limit.battery_c.hold`",
        ),
        (
            "[resource.phone.adb.limit.cpu_c]\nhold = 42\n",
            "line 6, column 27: unknown metric `resource.phone.adb.limit.cpu_c`",
        ),
        (
            "[resource.phone.adb.limit.battery_c]\nhold = 42\nsuspend = 48\n",
            "line 8, column 1: `resource.phone.adb.limit.battery_c.suspend` is not available \
             yet: whether a suspended session survives its network timeouts is open (#11)",
        ),
    ] {
        let found = problems(&device(limit));
        assert_eq!(found.len(), 1, "{limit}: {found:#?}");
        assert!(
            found[0].starts_with(expected),
            "{limit}: {:?} is not {expected:?}",
            found[0]
        );
    }
}

/// #11 B: the thermal status is an integer level, so its `hold` and `hysteresis` take whole
/// levels: a fraction is refused; a whole hold gets a hysteresis of 1 level (3 clears below
/// 2), and a hold of 1 one that clears at status 0. `mutant_config_thermal_status_fraction`
/// reads tenths, so `hold = 3.5` passes.
#[test]
fn a_thermal_status_limit_takes_whole_levels_only() {
    let device = |limits: &str| {
        format!(
            "[resource.phone]\nkind = 'device'\nprobe = 'adb get-state'\n[resource.phone.adb]\n\
             serial = 'FIXTURE0001'\n[resource.phone.adb.limit.thermal_status]\n{limits}"
        )
    };
    let limits = |text: &str| {
        let config = parse(&device(text), &Local).unwrap();
        assert_eq!(config.notices, []);
        config.resources["phone"]
            .adb
            .as_ref()
            .unwrap()
            .limits
            .clone()
    };
    let status = |hold_tenths, hysteresis_tenths| Limit {
        metric: Metric::ThermalStatus,
        hold_tenths,
        hysteresis_tenths,
    };
    for (limit, expected) in [
        (
            "hold = 3.5\n",
            "line 7, column 1: `resource.phone.adb.limit.thermal_status.hold`: the thermal \
             status is a whole level 0-6",
        ),
        (
            "hold = 3\nhysteresis = 0.5\n",
            "line 8, column 1: `resource.phone.adb.limit.thermal_status.hysteresis`: the \
             thermal status is a whole level 0-6",
        ),
    ] {
        let found = problems(&device(limit));
        assert_eq!(found.len(), 1, "{limit}: {found:#?}");
        assert!(
            found[0].starts_with(expected),
            "{limit}: {:?} is not {expected:?}",
            found[0]
        );
    }
    assert_eq!(limits("hold = 3\n"), [status(30, 10)]);
    assert_eq!(limits("hold = 1\n"), [status(10, 0)]);
    assert_eq!(limits("hold = 4\nhysteresis = 2\n"), [status(40, 20)]);
}

#[test]
fn a_worktree_root_inside_the_repository_is_refused() {
    // The repository is `git/bosun`; on Windows the root is matched whatever its case.
    let inside = if cfg!(windows) {
        "GIT/Bosun/.worktrees/"
    } else {
        "git/bosun/.worktrees/"
    };
    for root in [inside, "git/bosun"] {
        let found = problems(&with_repo(&format!(
            "worktree = {{ root = '{}' }}\n",
            abs(root)
        )));
        assert_eq!(found.len(), 1, "{root}: {found:?}");
        assert!(
            found[0].starts_with("line 7, column 21: `repo.bosun.worktree.root`")
                && found[0].contains("is inside the repository's path"),
            "{found:?}"
        );
    }

    // A sibling directory, even one whose name starts with the repository's, is outside.
    for root in ["git/bosun-worktrees", "wt/bosun"] {
        let text = with_repo(&format!(
            "worktree = {{ root = '{}', setup = 'cargo fetch', teardown = 'cargo clean', \
             disk_floor = '20GB' }}\n",
            abs(root)
        ));
        let config = parse(&text, &Local).unwrap();
        assert_eq!(config.notices, []);
        assert_eq!(
            config.repos["bosun"].worktree,
            Some(Worktree {
                root: PathBuf::from(abs(root)),
                setup: Some("cargo fetch".to_owned()),
                teardown: Some("cargo clean".to_owned()),
                disk_floor: Some(20_000_000_000),
                shared_build: None,
            })
        );
    }
    assert_eq!(
        parse(&with_repo(""), &Local).unwrap().repos["bosun"].worktree,
        None
    );

    // The worktree's other keys are checked too, each named.
    let found = problems(&with_repo(&format!(
        "worktree = {{ root = '{}', disk_floor = '20', rot = 'x' }}\n",
        abs("wt/bosun")
    )));
    let expected = [
        "`repo.bosun.worktree.disk_floor` is \"20\"",
        "unknown key `repo.bosun.worktree.rot`",
    ];
    assert_eq!(found.len(), expected.len(), "{found:#?}");
    for (found, expected) in found.iter().zip(expected) {
        assert!(found.contains(expected), "{found:?} lacks {expected:?}");
    }
    let found = problems(&with_repo("worktree = { setup = 'x' }\n"));
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(
        found[0].contains("`repo.bosun.worktree` has no `root`"),
        "{found:?}"
    );
}

/// `[resource.target]`, exclusive, for the repository's shared build directory.
const TARGET_RESOURCE: &str = "[resource.target]\nkind = 'build-dir'\n";

#[test]
fn landing_keys_are_read() {
    let text = with_repo(&format!(
        "landing = {{ mode = \"merge\", target = \"main\", merge = {{ method = \"squash\", \
         push = false }}, pr = {{ draft = false, reviewers = ['someone'], \
         labels = ['bosun', 'needs review'] }} }}\n\
         worktree = {{ root = '{}', setup = \"cargo fetch\", disk_floor = \"20GB\", \
         shared_build = {{ dir = '{}', resource = \"target\", env = \"CARGO_TARGET_DIR\" }} }}\n\
         {TARGET_RESOURCE}",
        abs("wt/demo"),
        abs("wt/demo-target"),
    ));
    let config = parse(&text, &Local).unwrap();
    assert_eq!(config.notices, []);
    let repo = &config.repos["bosun"];
    assert_eq!(
        repo.landing,
        Landing {
            mode: LandingMode::Merge,
            target: Some("main".to_owned()),
            merge: Merge {
                method: MergeMethod::Squash,
                push: false,
            },
            pr: PullRequest {
                draft: false,
                reviewers: vec!["someone".to_owned()],
                labels: vec!["bosun".to_owned(), "needs review".to_owned()],
            },
        }
    );
    assert_eq!(
        repo.worktree,
        Some(Worktree {
            root: PathBuf::from(abs("wt/demo")),
            setup: Some("cargo fetch".to_owned()),
            teardown: None,
            disk_floor: Some(20_000_000_000),
            shared_build: Some(SharedBuild {
                dir: PathBuf::from(abs("wt/demo-target")),
                resource: "target".to_owned(),
                env: "CARGO_TARGET_DIR".to_owned(),
            }),
        })
    );
    for (method, expected) in [("ff", MergeMethod::Ff), ("no-ff", MergeMethod::NoFf)] {
        let text = with_repo(&format!(
            "landing = {{ mode = 'merge', merge = {{ method = '{method}' }} }}\n\
             worktree = {{ root = '{}' }}\n",
            abs("wt/demo")
        ));
        let config = parse(&text, &Local).unwrap();
        assert_eq!(config.repos["bosun"].landing.merge.method, expected);
    }

    // The defaults, with no `landing` at all and with an empty one.
    for rest in ["", "landing = {}\n"] {
        let config = parse(&with_repo(rest), &Local).unwrap();
        let landing = &config.repos["bosun"].landing;
        assert_eq!(landing.mode, LandingMode::Local, "{rest:?}");
        assert_eq!(landing.target, None);
        assert_eq!(landing.merge.method, MergeMethod::Ff);
        assert!(!landing.merge.push);
        assert!(landing.pr.draft);
        assert!(landing.pr.reviewers.is_empty() && landing.pr.labels.is_empty());
        assert_eq!(*landing, Landing::default());
    }
    let text = with_repo(&format!(
        "worktree = {{ root = '{}', shared_build = {{ dir = '{}', resource = 'target' }} }}\n\
         {TARGET_RESOURCE}",
        abs("wt/demo"),
        abs("wt/demo-target"),
    ));
    let config = parse(&text, &Local).unwrap();
    let worktree = config.repos["bosun"].worktree.as_ref().unwrap();
    let shared = worktree.shared_build.as_ref().unwrap();
    assert_eq!(shared.env, "CARGO_TARGET_DIR");
    assert_eq!(shared.env, DEFAULT_SHARED_BUILD_ENV);
}

/// E19: every new landing path is gated on `repo.<name>.worktree`. `pr` is accepted with one;
/// `merge.push` is read and refused until a later card. `mutant_config_landing_without_worktree`
/// accepts `merge` without a worktree.
#[test]
fn merge_and_pr_need_a_worktree() {
    let worktree = format!("worktree = {{ root = '{}' }}\n", abs("wt/bosun"));

    let found = problems(&with_repo("landing = { mode = 'merge' }\n"));
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(
        found[0].starts_with("line 7, column 20: `repo.bosun.landing.mode` is \"merge\"")
            && found[0].contains("needs `repo.bosun.worktree`"),
        "{found:?}"
    );
    let config = parse(
        &with_repo(&format!("landing = {{ mode = 'merge' }}\n{worktree}")),
        &Local,
    )
    .unwrap();
    assert_eq!(config.repos["bosun"].landing.mode, LandingMode::Merge);
    // `local` needs none: stage 1 is unchanged.
    parse(&with_repo("landing = { mode = 'local' }\n"), &Local).unwrap();

    let config = parse(
        &with_repo(&format!("landing = {{ mode = 'pr' }}\n{worktree}")),
        &Local,
    )
    .unwrap();
    assert_eq!(config.repos["bosun"].landing.mode, LandingMode::Pr);
    let found = problems(&with_repo("landing = { mode = 'pr' }\n"));
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(
        found
            .iter()
            .any(|f| f.contains("needs `repo.bosun.worktree`")),
        "{found:?}"
    );

    let found = problems(&with_repo(&format!(
        "landing = {{ mode = 'merge', merge = {{ push = true }} }}\n{worktree}"
    )));
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(
        found[0].starts_with("line 7, column 46: `repo.bosun.landing.merge.push` is true")
            && found[0].contains("not available yet"),
        "{found:?}"
    );
}

/// E1: the shared build directory is guarded by an exclusive lease and lies outside the
/// checkout and the worktrees. `mutant_config_shared_build_any_resource` skips the resource.
#[test]
fn a_shared_build_names_an_exclusive_resource_and_a_directory_outside_the_repository() {
    let text = |dir: &str, resource: &str, resources: &str| {
        with_repo(&format!(
            "worktree = {{ root = '{}', shared_build = {{ dir = '{}', resource = '{resource}' \
             }} }}\n{resources}",
            abs("wt/bosun"),
            abs(dir),
        ))
    };
    let outside = "wt/bosun-target";

    let config = parse(&text(outside, "target", TARGET_RESOURCE), &Local).unwrap();
    let worktree = config.repos["bosun"].worktree.as_ref().unwrap();
    assert_eq!(
        worktree.shared_build.as_ref().map(|s| s.resource.as_str()),
        Some("target")
    );

    let found = problems(&text(outside, "missing", TARGET_RESOURCE));
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(
        found[0].contains(
            "`repo.bosun.worktree.shared_build.resource` names `resource.missing`, which is \
             not configured"
        ),
        "{found:?}"
    );
    let found = problems(&text(
        outside,
        "target",
        "[resource.target]\nkind = 'build-dir'\ncapacity = 2\n",
    ));
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(
        found[0].contains("names `resource.target`, whose capacity is 2")
            && found[0].contains("`capacity = 1`"),
        "{found:?}"
    );

    // Under the repository (whatever the case on Windows), the repository itself, and under
    // the worktree root.
    let in_repo = if cfg!(windows) {
        "GIT/Bosun/target"
    } else {
        "git/bosun/target"
    };
    for (dir, owner) in [
        (in_repo, "inside the repository's path"),
        ("git/bosun", "inside the repository's path"),
        ("wt/bosun/target", "inside `worktree.root`"),
    ] {
        let found = problems(&text(dir, "target", TARGET_RESOURCE));
        assert_eq!(found.len(), 1, "{dir}: {found:?}");
        assert!(
            found[0].contains("`repo.bosun.worktree.shared_build.dir`") && found[0].contains(owner),
            "{dir}: {found:?}"
        );
    }

    // Its own keys are checked too.
    let found = problems(&with_repo(&format!(
        "worktree = {{ root = '{}', shared_build = {{ env = '1X', dirs = 'x' }} }}\n",
        abs("wt/bosun"),
    )));
    let expected = [
        "`repo.bosun.worktree.shared_build.env` is \"1X\"",
        "unknown key `repo.bosun.worktree.shared_build.dirs`",
        "`repo.bosun.worktree.shared_build` has no `dir`",
        "`repo.bosun.worktree.shared_build` has no `resource`",
    ];
    assert_eq!(found.len(), expected.len(), "{found:#?}");
    for expected in expected {
        assert!(
            found.iter().any(|f| f.contains(expected)),
            "{found:#?} lacks {expected:?}"
        );
    }
}

/// E1: a shared build directory that holds the checkout or the worktrees gets cargo's files
/// next to them, and a `cargo clean` there deletes them. `mutant_config_shared_build_holder_allowed`
/// checks only the "under" direction.
#[test]
fn a_shared_build_holding_the_repository_or_the_worktree_root_is_refused() {
    let text = |dir: &str| {
        with_repo(&format!(
            "worktree = {{ root = '{}', shared_build = {{ dir = '{}', resource = 'target' }} \
             }}\n{TARGET_RESOURCE}",
            abs("wt/bosun"),
            abs(dir),
        ))
    };
    for (dir, holds) in [
        ("wt", "holds `worktree.root`"),
        ("git", "holds the repository's path"),
    ] {
        let found = problems(&text(dir));
        assert_eq!(found.len(), 1, "{dir}: {found:?}");
        assert!(
            found[0].contains("`repo.bosun.worktree.shared_build.dir`") && found[0].contains(holds),
            "{dir}: {found:?}"
        );
    }
    let config = parse(&text("wt/bosun-target"), &Local).unwrap();
    let worktree = config.repos["bosun"].worktree.as_ref().unwrap();
    assert_eq!(
        worktree.shared_build.as_ref().map(|s| s.dir.clone()),
        Some(PathBuf::from(abs("wt/bosun-target")))
    );
}

/// E19: only worktree mode reads `landing.target`; without a worktree it is ignored with a
/// notice, as before #149. `mutant_config_target_kept_without_worktree` keeps it silently.
#[test]
fn a_target_without_a_worktree_is_ignored_with_a_notice() {
    let config = parse(&with_repo("landing = { target = 'main' }\n"), &Local).unwrap();
    assert_eq!(config.repos["bosun"].landing.target, None);
    let notices: Vec<String> = config
        .notices
        .iter()
        .map(ToString::to_string)
        .filter(|n| n.contains("`repo.bosun.landing.target`"))
        .collect();
    assert_eq!(notices.len(), 1, "{:?}", config.notices);
    assert!(notices[0].contains("worktree"), "{notices:?}");

    let worktree = format!("worktree = {{ root = '{}' }}\n", abs("wt/bosun"));
    for landing in [
        "landing = { target = 'main' }\n",
        "landing = { mode = 'local', target = 'main' }\n",
    ] {
        for text in [
            with_repo(&format!("{landing}{worktree}")),
            with_repo(&format!("{worktree}{landing}")),
        ] {
            let config = parse(&text, &Local).unwrap();
            assert_eq!(
                config.repos["bosun"].landing.target.as_deref(),
                Some("main"),
                "{text}"
            );
            assert!(
                !config
                    .notices
                    .iter()
                    .any(|n| n.to_string().contains("target")),
                "{text}: {:?}",
                config.notices
            );
        }
    }
}

/// A target git would refuse at landing time is refused when the file is read, by the rules of
/// `git check-ref-format --branch`. `mutant_config_target_loose_branch_rules` checks the old few.
#[test]
fn a_landing_target_follows_gits_branch_name_rules() {
    let text = |target: &str| {
        with_repo(&format!(
            "landing = {{ target = \"{}\" }}\nworktree = {{ root = '{}' }}\n",
            target
                .chars()
                .map(|c| match c {
                    '\\' | '"' => format!("\\{c}"),
                    c if c.is_control() => format!("\\u{:04X}", u32::from(c)),
                    c => c.to_string(),
                })
                .collect::<String>(),
            abs("wt/bosun"),
        ))
    };
    for bad in [
        "a..b",
        "x.lock",
        "a~1",
        "a^",
        "a:b",
        "a?b",
        "a*b",
        "a[b",
        r"a\b",
        "a//b",
        "/a",
        "a/",
        ".a",
        "a/.b",
        "a.",
        "@",
        "a@{b",
        "a\u{1}b",
        "HEAD",
        "-x",
        "refs/heads/x",
        "",
        "a b",
        "a\u{7f}b",
    ] {
        let found = problems(&text(bad));
        assert_eq!(found.len(), 1, "{bad:?}: {found:?}");
        assert!(
            found[0].contains("`repo.bosun.landing.target`"),
            "{bad:?}: {found:?}"
        );
    }
    for good in ["main", "feature/x", "release-1.2", "user@host", "a.b/c_d"] {
        let config = parse(&text(good), &Local).unwrap();
        assert_eq!(config.repos["bosun"].landing.target.as_deref(), Some(good));
    }
}

#[test]
fn the_repository_hash_covers_landing_and_the_worktree() {
    let base = with_repo(&format!(
        "landing = {{ mode = 'merge', merge = {{ method = 'ff' }} }}\n\
         worktree = {{ root = '{}', shared_build = {{ dir = '{}', resource = 'target' }} }}\n\
         {TARGET_RESOURCE}",
        abs("wt/bosun"),
        abs("wt/bosun-target"),
    ));
    let hash = |text: &str| parse(text, &Local).unwrap().repo_hash("bosun").unwrap();
    let before = hash(&base);
    assert_eq!(hash(&base.replace("method = 'ff'", "method='ff'")), before);
    for edit in [
        base.replace("method = 'ff'", "method = 'squash'"),
        base.replace("method = 'ff'", "method = 'no-ff'"),
        base.replace("mode = 'merge',", "mode = 'merge', target = 'main',"),
        base.replace("mode = 'merge',", "mode = 'merge', pr = { draft = false },"),
        base.replace(
            "mode = 'merge',",
            "mode = 'merge', pr = { labels = ['x'] },",
        ),
        base.replace("resource = 'target'", "resource = 'target', env = 'TARGET'"),
        base.replace("bosun-target", "bosun-build"),
        base.replace("root = '", "setup = 'cargo fetch', root = '"),
    ] {
        assert_ne!(hash(&edit), before, "{edit}");
    }
}

#[test]
fn a_stage_1_repository_keeps_its_hash() {
    let hash = |text: &str| parse(text, &Local).unwrap().repo_hash("bosun").unwrap();
    let bare = hash(&with_repo(""));
    // Both literals were computed with the encoding before #149 (commit `fd4be74`); `abs`
    // makes the paths, and so the hashes, platform-specific.
    #[cfg(windows)]
    {
        assert_eq!(
            bare,
            "91cb6c9e80fc5851def90d18c246486871b762bc2f72605426c7eadc93425733"
        );
        assert_eq!(
            hash(&with_repo(
                "landing = { mode = 'local' }
model = 'opus'
verdict = { timeout = '5m' }
"
            )),
            "c77dbbb84a1535669de33ac3b620ed866a8548cfdbe1767cb36364b41adeb8bd"
        );
    }
    for same in [
        "landing = { mode = 'local' }
",
        // Ignored without a worktree (E19).
        "landing = { target = 'main' }
",
        "landing = { pr = { draft = true, reviewers = [], labels = [] } }
",
    ] {
        assert_eq!(hash(&with_repo(same)), bare, "{same}");
    }
    let worktree = with_repo(&format!(
        "worktree = {{ root = '{}' }}
",
        abs("wt/bosun")
    ));
    assert_ne!(hash(&worktree), bare);
}

/// [`with_repo`], with `identity` appended to the identity's table.
fn with_identity(identity: &str, repo: &str) -> String {
    with_repo(repo).replace("[repo.bosun]", &format!("{identity}[repo.bosun]"))
}

#[test]
fn the_session_limit_and_the_priority_are_read_with_their_defaults() {
    let config = parse(&with_repo(""), &Local).unwrap();
    assert_eq!(config.identities["personal"].sessions, 1);
    assert_eq!(config.repos["bosun"].priority, 0);

    let config = parse(&with_identity("sessions = 3\n", "priority = 10\n"), &Local).unwrap();
    assert_eq!(config.notices, []);
    assert_eq!(config.identities["personal"].sessions, 3);
    assert_eq!(config.repos["bosun"].priority, 10);
    let config = parse(&with_repo("priority = 0\n"), &Local).unwrap();
    assert_eq!(config.repos["bosun"].priority, 0);

    // 0 is refused: to stop an identity, pause it (mutant_config_sessions_zero_accepted).
    for (identity, repo, key) in [
        ("sessions = 0\n", "", "identity.personal.sessions"),
        ("sessions = -1\n", "", "identity.personal.sessions"),
        ("sessions = 4294967296\n", "", "identity.personal.sessions"),
        ("", "priority = -1\n", "repo.bosun.priority"),
        ("", "priority = 'high'\n", "repo.bosun.priority"),
        ("", "priority = 4294967296\n", "repo.bosun.priority"),
    ] {
        let found = problems(&with_identity(identity, repo));
        assert!(
            found.iter().any(|p| p.contains(key)),
            "{identity}{repo}: {found:?}"
        );
    }
}

#[test]
fn the_session_limit_and_the_priority_leave_the_repository_hash_alone() {
    let hash = |text: &str| parse(text, &Local).unwrap().repo_hash("bosun").unwrap();
    let bare = hash(&with_repo(""));
    // Mutant (`mutant_config_session_keys_hashed`) makes each of these differ.
    assert_eq!(
        hash(&with_identity("sessions = 3\n", "priority = 10\n")),
        bare
    );
    assert_eq!(hash(&with_identity("sessions = 3\n", "")), bare);
    assert_eq!(hash(&with_identity("", "priority = 10\n")), bare);
    assert_eq!(
        hash(&with_identity("sessions = 1\n", "priority = 0\n")),
        bare
    );
}

#[test]
fn a_sweep_lists_process_names_and_refuses_anything_else() {
    let text =
        with_repo("sweep = { processes = ['devserver', 'emu-1.exe', 'a_b', 'devserver'] }\n");
    let config = parse(&text, &Local).unwrap();
    let sweep = config.repos["bosun"].sweep.as_ref().expect("a sweep");
    assert_eq!(
        sweep.processes,
        BTreeSet::from(["a_b", "devserver", "emu-1.exe"].map(String::from))
    );
    let bare = parse(&with_repo(""), &Local).unwrap();
    assert_eq!(bare.repos["bosun"].sweep, None);
    let name = "a process name is a file name";
    for (rest, expected) in [
        (
            "sweep = { process = ['x'] }\n",
            "unknown key `repo.bosun.sweep.process`",
        ),
        ("sweep = { processes = [''] }\n", name),
        ("sweep = { processes = ['bin/x'] }\n", name),
        ("sweep = { processes = ['a\\b'] }\n", name),
        ("sweep = { processes = ['..'] }\n", name),
        ("sweep = { processes = ['dev server'] }\n", name),
        ("sweep = { processes = [1] }\n", "must hold strings only"),
        (
            "sweep = { processes = 'x' }\n",
            "must be an array of strings",
        ),
        ("sweep = 'x'\n", "repo.bosun.sweep"),
    ] {
        let found = problems(&with_repo(rest));
        assert!(
            found.iter().any(|p| p.contains(expected)),
            "{rest}: {found:?}"
        );
    }
}

#[test]
fn the_repository_hash_covers_the_sweep_only_when_it_is_set() {
    let hash = |text: &str| parse(text, &Local).unwrap().repo_hash("bosun").unwrap();
    let bare = hash(&with_repo(""));
    let swept = hash(&with_repo("sweep = { processes = ['devserver'] }\n"));
    assert_ne!(swept, bare);
    let twice = with_repo("sweep = { processes = ['devserver', 'devserver'] }\n");
    assert_eq!(hash(&twice), swept);
    let other = with_repo("sweep = { processes = ['emulator'] }\n");
    assert_ne!(hash(&other), swept);
    assert_ne!(hash(&with_repo("sweep = {}\n")), bare);
    let worktree = format!("worktree = {{ root = '{}' }}\n", abs("wt/bosun"));
    let both = format!("{worktree}sweep = {{ processes = ['devserver'] }}\n");
    assert_ne!(hash(&with_repo(&both)), hash(&with_repo(&worktree)));
}

#[test]
fn an_unknown_repository_effort_level_is_refused() {
    let found = problems(&with_repo("effort = 'ultra'\n"));
    assert!(
        found.iter().any(|p| p.contains("repo.bosun.effort")
            && p.contains("ultra")
            && bosun_core::EFFORT_LEVELS.iter().all(|l| p.contains(l))),
        "{found:?}"
    );
    for rest in ["effort = ''\n", "effort = 'High'\n", "effort = 3\n"] {
        let found = problems(&with_repo(rest));
        assert!(
            found.iter().any(|p| p.contains("repo.bosun.effort")),
            "{rest}: {found:?}"
        );
    }
    let config = parse(&with_repo("effort = 'max'\n"), &Local).unwrap();
    assert_eq!(config.repos["bosun"].effort.as_deref(), Some("max"));
    let bare = parse(&with_repo(""), &Local).unwrap();
    assert_eq!(bare.repos["bosun"].effort, None);

    let hash = |text: &str| parse(text, &Local).unwrap().repo_hash("bosun").unwrap();
    let plain = hash(&with_repo(""));
    let high = hash(&with_repo("effort = 'high'\n"));
    assert_ne!(high, plain);
    assert_ne!(hash(&with_repo("effort = 'low'\n")), high);
    let sweep = "sweep = { processes = ['devserver'] }\n";
    assert_ne!(
        hash(&with_repo(&format!("{sweep}effort = 'high'\n"))),
        hash(&with_repo(sweep))
    );
}

#[test]
fn the_fast_death_keys_change_the_hash_only_when_not_default() {
    let hash = |text: &str| parse(text, &Local).unwrap().repo_hash("bosun").unwrap();
    let with = |daemon: &str| format!("[daemon]\npark_cap = 4\n{daemon}{}", with_repo(""));
    let bare = hash(&with(""));
    // At their defaults the keys leave the hash what the encoding before them gives, computed
    // here from the same configuration, so this holds on every platform.
    let before = parse(&with(""), &Local)
        .unwrap()
        .repo_hash_without_fast_death("bosun")
        .unwrap();
    assert_eq!(bare, before, "the encoding before the fast-death keys");
    // And pinned, as an extra: `abs` makes the paths, and so the value, platform-specific.
    #[cfg(windows)]
    assert_eq!(
        bare,
        "3d65afa11d6cf33ee8b6f6dfb843c2a55f836f9b4fe9e0d0e4fc342883f68500"
    );
    assert_eq!(
        hash(&with(
            "fast_death_sessions = 3\nfast_death_within = '60s'\n"
        )),
        bare,
        "the defaults written out"
    );
    assert_eq!(hash(&with("fast_death_within = '1m'\n")), bare);
    let sessions = hash(&with("fast_death_sessions = 4\n"));
    let within = hash(&with("fast_death_within = '90s'\n"));
    assert_ne!(sessions, bare);
    assert_ne!(within, bare);
    assert_ne!(sessions, within);
}

#[test]
fn a_census_policy_reads_its_glob_and_counters() {
    let policy = "[repo.bosun.policy]\nprotected = ['tests/harness']\n";
    let census = "[repo.bosun.policy.census]\n\
                  glob = 'tests/**'\n\
                  keep = { tests = 'fn test_', assertions = 'assert' }\n\
                  cap = { ignored = '#\\[ignore' }\n";
    let with = parse(&with_repo(&format!("{policy}{census}")), &Local).unwrap();
    let read = with.repos["bosun"].policy.census.clone().expect("a census");
    let map = |pairs: &[(&str, &str)]| -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|&(k, v)| (k.to_owned(), v.to_owned()))
            .collect()
    };
    assert_eq!(
        read,
        Census::new(
            "tests/**".to_owned(),
            map(&[("tests", "fn test_"), ("assertions", "assert")]),
            map(&[("ignored", r"#\[ignore")]),
        )
    );

    for (bad, what) in [
        (
            "glob = 'tests/**'\nkeep = { a = 'x' }\nskip = 1\n",
            "unknown key",
        ),
        ("glob = ''\nkeep = { a = 'x' }\n", "glob"),
        (
            "glob = 'tests/**'\nkeep = { a = 'x' }\ncap = { a = 'y' }\n",
            "both",
        ),
        ("glob = 'tests/**'\n", "no counter"),
    ] {
        let found = problems(&with_repo(&format!(
            "{policy}[repo.bosun.policy.census]\n{bad}"
        )));
        assert_eq!(found.len(), 1, "{bad:?}: {found:?}");
        assert!(found[0].contains("census"), "{bad:?}: {found:?}");
        assert!(found[0].contains(what), "{bad:?}: {found:?}");
    }

    // A policy without a census keeps the hash it had before the census existed (pinned), and
    // a census changes it.
    let without = parse(&with_repo(policy), &Local).unwrap();
    let without = without.repos["bosun"].policy.hash();
    assert_eq!(
        without,
        "6b58c1cfd201e82a3efcb3e28d636bb72f3e388a6d40fbfa7aedb08473d9260d"
    );
    assert_ne!(with.repos["bosun"].policy.hash(), without);
}

#[test]
fn a_repository_auto_pause_defaults_to_the_global_value_without_a_worktree_and_off_with_one() {
    let worktree = format!("worktree = {{ root = '{}' }}\n", abs("wt/bosun"));
    let resolved = |daemon: &str, rest: &str| {
        let config = parse(&format!("{daemon}{}", with_repo(rest)), &Local).unwrap();
        config.repos["bosun"].auto_pause(&config.daemon)
    };
    let off = "[daemon]\nauto_pause = false\n";
    // Without a worktree: the global value.
    assert!(resolved("", ""));
    assert!(!resolved(off, ""));
    // With one: off, whatever the global value (mutant_config_auto_pause_worktree_default_on).
    assert!(!resolved("", &worktree));
    assert!(!resolved(off, &worktree));
    // The repository's own value wins.
    assert!(resolved("", &format!("{worktree}auto_pause = true\n")));
    assert!(resolved(off, &format!("{worktree}auto_pause = true\n")));
    assert!(!resolved("", "auto_pause = false\n"));
    assert!(resolved(off, "auto_pause = true\n"));
    let config = parse(&with_repo("auto_pause = false\n"), &Local).unwrap();
    assert_eq!(config.repos["bosun"].auto_pause, Some(false));
    assert!(config.notices.is_empty(), "{:?}", config.notices);

    let found = problems(&with_repo("auto_pause = 'yes'\n"));
    assert!(
        found.iter().any(|p| p.contains("repo.bosun.auto_pause")),
        "{found:?}"
    );

    // Not part of the configuration hash (mutant_config_auto_pause_hashed).
    let hash = |text: &str| parse(text, &Local).unwrap().repo_hash("bosun").unwrap();
    for base in [String::new(), worktree] {
        let bare = hash(&with_repo(&base));
        for value in ["true", "false"] {
            let set = with_repo(&format!("{base}auto_pause = {value}\n"));
            assert_eq!(hash(&set), bare, "{set}");
        }
    }
}

/// #252: `publish_proposals` is off unless set; set with a `queue` it is on; set without one it
/// is off with a notice, since heat's drafts have no board to go to. It is not part of the
/// repository hash (`mutant_config_publish_proposals_default_on` reads an absent key as on).
#[test]
fn publish_proposals_is_off_by_default_and_needs_a_queue() {
    let queue = format!(
        "queue = {{ kind = 'local_file', file = '{}' }}
model = 'opus'
",
        abs("board.toml")
    );
    let absent = parse(&with_repo(&queue), &Local).unwrap();
    assert!(!absent.repos["bosun"].publish_proposals);
    assert!(absent.notices.is_empty(), "{:?}", absent.notices);
    let bare = parse(&with_repo(""), &Local).unwrap();
    assert!(!bare.repos["bosun"].publish_proposals);

    let on = parse(
        &with_repo(&format!(
            "{queue}publish_proposals = true
"
        )),
        &Local,
    )
    .unwrap();
    assert!(on.repos["bosun"].publish_proposals);
    assert!(on.notices.is_empty(), "{:?}", on.notices);
    assert_eq!(
        on.repo_hash("bosun"),
        absent.repo_hash("bosun"),
        "not part of the hash"
    );

    let without = parse(
        &with_repo(
            "publish_proposals = true
",
        ),
        &Local,
    )
    .unwrap();
    assert!(!without.repos["bosun"].publish_proposals);
    let notices: Vec<String> = without.notices.iter().map(ToString::to_string).collect();
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(
        notices[0].contains(
            "`repo.bosun.publish_proposals` takes effect with `repo.bosun.queue`; ignored"
        ),
        "{notices:?}"
    );

    let found = problems(&with_repo(
        "publish_proposals = 'yes'
",
    ));
    assert!(
        found
            .iter()
            .any(|p| p.contains("repo.bosun.publish_proposals")),
        "{found:?}"
    );
}

/// #204: the not-ready keys of a verdict are off by default, a code that means something else
/// is refused, and the repository hash covers them only when one is not at its default.
#[test]
fn the_verdict_unready_keys_are_read_checked_and_hashed_only_when_set() {
    let set = "verdict = { unready_exit = 75, unready_backoff = \"10m\", unready_cap = 3 }\n";
    let config = parse(&with_repo(set), &Local).unwrap();
    let verdict = &config.repos["bosun"].verdict;
    assert_eq!(verdict.unready_exit, Some(75));
    assert_eq!(verdict.unready_backoff, Duration::from_mins(10));
    assert_eq!(verdict.unready_cap, 3);

    let bare = parse(&with_repo(""), &Local).unwrap();
    let verdict = &bare.repos["bosun"].verdict;
    assert_eq!(verdict.unready_exit, None);
    assert_eq!(verdict.unready_backoff, Duration::from_mins(5));
    assert_eq!(verdict.unready_cap, 6);

    for code in ["0", "1", "126", "127", "128", "300", "-75", "'75'"] {
        let found = problems(&with_repo(&format!(
            "verdict = {{ unready_exit = {code} }}\n"
        )));
        assert!(
            found
                .iter()
                .any(|p| p.contains("repo.bosun.verdict.unready_exit")),
            "{code}: {found:?}"
        );
    }
    for code in [2, 75, 125] {
        let text = with_repo(&format!("verdict = {{ unready_exit = {code} }}\n"));
        let config = parse(&text, &Local).unwrap();
        assert_eq!(config.repos["bosun"].verdict.unready_exit, Some(code));
    }
    let found = problems(&with_repo("verdict = { unready_cap = 0 }\n"));
    assert!(
        found
            .iter()
            .any(|p| p.contains("repo.bosun.verdict.unready_cap")),
        "{found:?}"
    );

    let hash = |text: &str| parse(text, &Local).unwrap().repo_hash("bosun").unwrap();
    let plain = hash(&with_repo(""));
    assert_eq!(
        hash(&with_repo("verdict = { unready_backoff = \"5m\" }\n")),
        plain
    );
    assert_eq!(hash(&with_repo("verdict = { unready_cap = 6 }\n")), plain);
    let on = hash(&with_repo("verdict = { unready_exit = 75 }\n"));
    assert_ne!(on, plain);
    assert_ne!(hash(&with_repo("verdict = { unready_exit = 76 }\n")), on);
    assert_ne!(hash(&with_repo("verdict = { unready_cap = 3 }\n")), plain);
}

/// `with_repo("")` with `preset` appended: tables of identity `personal`.
fn with_preset(preset: &str) -> String {
    format!("{}{preset}", with_repo(""))
}

const REPO_PRESETS: &str = "[identity.personal.preset.medium]\nprovider = 'claude'\nmodel = 'sonnet'\n\
                            [identity.personal.preset.night]\nprovider = 'claude'\nmodel = 'opus'\n";

#[test]
fn a_repositorys_preset_names_a_preset_of_its_identity() {
    let queue = "queue = { kind = 'board' }\n";
    let other = format!(
        "[identity.work]\nclaude_config_dir = '{}'\ndatabase = '{}'\n\
         [identity.work.preset.work]\nprovider = 'claude'\nmodel = 'opus'\n",
        abs("work/.claude"),
        abs("data/work.db"),
    );
    for label in ["unknown", "work"] {
        let found = problems(&with_repo(&format!(
            "  preset = '{label}'\n{queue}{REPO_PRESETS}{other}"
        )));
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(
            found[0].starts_with(&format!(
                "line 7, column 3: `repo.bosun.preset` names `{label}`"
            )),
            "{found:?}"
        );
        assert!(
            found[0].contains("identity `personal` has preset labels `medium`, `night`"),
            "{found:?}"
        );
    }

    let config = parse(
        &with_repo(&format!("preset = 'night'\n{queue}{REPO_PRESETS}")),
        &Local,
    )
    .unwrap();
    assert_eq!(config.repos["bosun"].preset.as_deref(), Some("night"));
    assert_eq!(config.repos["bosun"].model, None);
    let found = problems(&with_repo(&format!("{queue}{REPO_PRESETS}")));
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].contains("no `model` or `preset`"), "{found:?}");
}

#[test]
fn repo_model_priority_fallback_names_other_presets_of_the_same_identity() {
    let other = format!(
        "[identity.work]\nclaude_config_dir = '{}'\ndatabase = '{}'\n\
         [identity.work.preset.work]\nprovider = 'claude'\nmodel = 'opus'\n",
        abs("work/.claude"),
        abs("data/work.db"),
    );
    let available = "identity `personal` has preset labels `medium`, `night`";
    for (value, message) in [
        ("['unknown']", format!("names `unknown`; {available}")),
        ("['work']", format!("names `work`; {available}")),
        ("['night']", "names its own preset `night`".to_owned()),
        (
            "['medium', 'medium']",
            "names `medium` more than once".to_owned(),
        ),
        ("'medium'", "must be an array of strings".to_owned()),
        ("['medium', 1]", "must be an array of strings".to_owned()),
    ] {
        let text = with_repo(&format!(
            "preset = 'night'\n  fallback = {value}\n{REPO_PRESETS}{other}"
        ));
        assert_eq!(
            problems(&text),
            [format!("line 8, column 3: `repo.bosun.fallback` {message}")],
            "{value}"
        );
    }

    let no_default = problems(&with_repo("model = 'opus'\nfallback = []\n"));
    assert_eq!(no_default.len(), 1);
    assert!(no_default[0].contains("`repo.bosun.fallback` needs a default preset"));
    let implicit_self = problems(&with_repo(&format!(
        "fallback = ['medium']\n{REPO_PRESETS}"
    )));
    assert_eq!(implicit_self.len(), 1);
    assert!(implicit_self[0].contains("`repo.bosun.fallback` names its own preset `medium`"));
}

#[test]
fn repo_model_priority_fallback_edits_reload_without_changing_the_repository_hash() {
    let config_text = |line: &str| with_repo(&format!("preset = 'night'\n{line}\n{REPO_PRESETS}"));
    let start = parse(&config_text(""), &Local).unwrap();
    assert_eq!(start.repos["bosun"].fallback, None);
    let hash = start.repo_hash("bosun");
    let changed = reload(start, &config_text("fallback = ['medium']"), &Local);
    assert!(changed.error.is_none());
    let edited = changed.config;
    assert_eq!(
        edited.repos["bosun"].fallback.as_deref().unwrap(),
        ["medium"]
    );
    assert_eq!(edited.repo_hash("bosun"), hash);

    let refused = reload(edited, &config_text("fallback = ['night']"), &Local);
    assert!(refused.error.is_some());
    assert_eq!(
        refused.config.repos["bosun"].fallback.as_deref().unwrap(),
        ["medium"]
    );
    let disabled = reload(refused.config, &config_text("fallback = []"), &Local);
    assert!(disabled.error.is_none());
    assert_eq!(disabled.config.repos["bosun"].fallback, Some(Vec::new()));
    assert_eq!(disabled.config.repo_hash("bosun"), hash);
}

#[test]
fn a_repositorys_budget_is_read_and_checked() {
    let budget = |keys: &str| with_repo(&format!("budget = {{ {keys} }}\n"));
    for (keys, eqv, wall) in [
        ("eqv = 42", Some(42), None),
        ("eqv = '500k', wall = 60", Some(500_000), Some(60)),
        ("eqv = '8M', wall = '1h30m'", Some(8_000_000), Some(5_400)),
        ("wall = '2h'", None, Some(7_200)),
        ("", None, None),
    ] {
        let config = parse(&budget(keys), &Local).unwrap();
        let caps = config.repos["bosun"].budget.unwrap();
        assert_eq!(caps.eqv, eqv, "{keys}");
        assert_eq!(caps.wall, wall.map(Duration::from_secs), "{keys}");
    }
    for (keys, message) in [
        ("walls = '2h'", "unknown key `repo.bosun.budget.walls`"),
        (
            "eqv = 0",
            "`repo.bosun.budget.eqv` must be a positive token count",
        ),
        (
            "eqv = '0M'",
            "`repo.bosun.budget.eqv` must be a positive token count",
        ),
        (
            "eqv = '18446744073710M'",
            "`repo.bosun.budget.eqv` must be a positive token count",
        ),
        (
            "wall = 0",
            "`repo.bosun.budget.wall` must be a positive duration",
        ),
        (
            "wall = '0h0m'",
            "`repo.bosun.budget.wall` must be a positive duration",
        ),
        (
            "wall = '30m1h'",
            "`repo.bosun.budget.wall` must be a positive duration",
        ),
    ] {
        let found = problems(&budget(keys));
        assert_eq!(found.len(), 1, "{keys}: {found:?}");
        assert!(found[0].contains(message), "{keys}: {found:?}");
    }
}

#[test]
fn a_repositorys_budget_changes_the_hash_only_when_set_and_its_preset_never() {
    let hash = |keys: &str| {
        parse(&with_repo(&format!("{keys}{REPO_PRESETS}")), &Local)
            .unwrap()
            .repo_hash("bosun")
            .unwrap()
    };
    let bare = hash("");
    assert_eq!(
        bare,
        parse(&with_repo(""), &Local)
            .unwrap()
            .repo_hash("bosun")
            .unwrap()
    );
    assert_eq!(hash("preset = 'night'\n"), bare);
    assert_eq!(hash("preset = 'medium'\n"), bare);

    let budget = "budget = { eqv = '8M', wall = '2h' }\n";
    let capped = hash(budget);
    assert_ne!(capped, bare);
    assert_ne!(hash(&budget.replace("'8M'", "'7M'")), capped);
    assert_ne!(hash(&budget.replace("'2h'", "'3h'")), capped);
    assert_eq!(hash(&budget.replace("'8M'", "8_000_000")), capped);
    assert_eq!(hash(&format!("preset = 'night'\n{budget}")), capped);
}

#[test]
fn a_preset_is_read_per_identity_and_checked() {
    let high =
        "[identity.personal.preset.high]\nprovider = 'claude'\nmodel = 'opus'\neffort = 'high'\n";
    let config = parse(&with_preset(high), &Local).unwrap();
    let preset = &config.identities["personal"].presets["high"];
    assert_eq!(preset.provider, "claude");
    assert_eq!(preset.model, "opus");
    assert_eq!(preset.effort.as_deref(), Some("high"));
    assert_eq!(config.identities["personal"].presets.len(), 1);

    let bare = "[identity.personal.preset.low]\nprovider = 'claude'\nmodel = 'sonnet'\n";
    let config = parse(&with_preset(bare), &Local).unwrap();
    assert_eq!(config.identities["personal"].presets["low"].effort, None);
    assert_eq!(config.identities["personal"].presets["low"].model, "sonnet");
    assert_eq!(
        config.identities["personal"].presets["low"].fallback,
        [] as [String; 0]
    );

    let none = parse(&with_repo(""), &Local).unwrap();
    assert!(none.identities["personal"].presets.is_empty());

    let path = "identity.personal.preset.high";
    let agy = problems(&with_preset(
        "[identity.personal.preset.high]\nprovider = 'agy'\nmodel = 'opus'\n",
    ));
    assert!(
        agy.iter().any(|p| p.contains(&format!("{path}.provider"))
            && p.contains("agy")
            && p.contains("claude")
            && p.contains("codex")),
        "{agy:?}"
    );
    for (table, key) in [
        ("model = 'opus'\n", "provider"),
        ("provider = 'claude'\n", "model"),
    ] {
        let found = problems(&with_preset(&format!("[{path}]\n{table}")));
        assert!(
            found
                .iter()
                .any(|p| p.contains(&format!("`{path}` has no `{key}`"))),
            "{table}: {found:?}"
        );
    }
    let ultra = problems(&with_preset(&format!(
        "[{path}]\nprovider = 'claude'\nmodel = 'opus'\neffort = 'ultra'\n"
    )));
    assert!(
        ultra
            .iter()
            .any(|p| p.contains(&format!("{path}.effort")) && p.contains("ultra")),
        "{ultra:?}"
    );
    let misspelt = problems(&with_preset(&format!(
        "[{path}]\nprovider = 'claude'\nmodel = 'opus'\nefforts = 'high'\n"
    )));
    assert!(
        misspelt
            .iter()
            .any(|p| p.contains(&format!("{path}.efforts"))),
        "{misspelt:?}"
    );
    let spaced = problems(&with_preset(
        "[identity.personal.preset.'two words']\nprovider = 'claude'\nmodel = 'opus'\n",
    ));
    assert!(
        spaced
            .iter()
            .any(|p| p.contains("identity.personal.preset.two words")),
        "{spaced:?}"
    );
}

#[test]
fn a_presets_fallback_names_other_presets_of_its_identity() {
    let presets = with_preset(REPO_PRESETS);
    let deep = "[identity.personal.preset.deep]\nprovider = 'claude'\nmodel = 'opus'\n\
                fallback = ['night']\n";
    let config = parse(
        &format!("{presets}fallback = ['medium', 'deep']\n{deep}"),
        &Local,
    )
    .unwrap();
    let read = &config.identities["personal"].presets;
    assert_eq!(read["night"].fallback, ["medium", "deep"]);
    assert_eq!(read["deep"].fallback, ["night"]);

    let other = format!(
        "[identity.work]\nclaude_config_dir = '{}'\ndatabase = '{}'\n\
         [identity.work.preset.work]\nprovider = 'claude'\nmodel = 'opus'\n",
        abs("work/.claude"),
        abs("data/work.db"),
    );
    let line = presets.lines().count() + 1;
    let unknown = "identity `personal` has preset labels `deep`, `medium`, `night`";
    let invalid: [(&str, &str); 6] = [
        ("['unknown']", &format!("names `unknown`; {unknown}")),
        ("['work']", &format!("names `work`; {unknown}")),
        ("['night']", "names its own preset `night`"),
        ("['medium', 'medium']", "names `medium` more than once"),
        ("'medium'", "must be an array of strings"),
        ("['medium', 1]", "must be an array of strings"),
    ];
    for (value, message) in invalid {
        let found = problems(&format!("{presets}  fallback = {value}\n{deep}{other}"));
        assert_eq!(
            found,
            [format!(
                "line {line}, column 3: `identity.personal.preset.night.fallback` {message}"
            )],
            "{value}"
        );
    }
}

#[test]
fn a_codex_preset_needs_the_identitys_codex_home() {
    let codex = "[identity.personal.preset.fast]\nprovider = 'codex'\nmodel = 'gpt'\n";
    let found = problems(&with_preset(codex));
    assert!(
        found
            .iter()
            .any(|p| p.contains("identity.personal.preset.fast")
                && p.contains("codex")
                && p.contains("codex_home")),
        "{found:?}"
    );

    let text = format!(
        "[identity.personal]\n\
         claude_config_dir = '{}'\n\
         database = '{}'\n\
         codex_home = '{}'\n\
         [repo.bosun]\n\
         path = '{}'\n\
         identity = 'personal'\n\
         {codex}",
        abs("home/.claude"),
        abs("data/personal.db"),
        abs("home/.codex"),
        abs("git/bosun"),
    );
    let config = parse(&text, &Local).unwrap();
    assert_eq!(
        config.identities["personal"].presets["fast"].provider,
        "codex"
    );
}

#[test]
fn a_reserve_is_a_whole_percent_of_the_window() {
    let budget = |body: &str| with_preset(&format!("[identity.personal.budget]\n{body}\n"));
    let reserve =
        |body: &str| parse(&budget(body), &Local).unwrap().identities["personal"].reserve_pct;
    assert_eq!(reserve("reserve = '20%'"), Some(20));
    assert_eq!(reserve("reserve = '1%'"), Some(1));
    assert_eq!(reserve("reserve = '99%'"), Some(99));
    let none = parse(&with_repo(""), &Local).unwrap();
    assert_eq!(none.identities["personal"].reserve_pct, None);

    // `[identity.personal.budget]` is line 7, `reserve` line 8.
    for (value, text) in [
        ("'0%'", "0%"),
        ("'100%'", "100%"),
        ("'20'", "20"),
        ("'2.5%'", "2.5%"),
        ("' 20%'", " 20%"),
        ("20", "20"),
        ("'-5%'", "-5%"),
        ("'%'", "%"),
        ("'20 %'", "20 %"),
    ] {
        let found = problems(&budget(&format!("reserve = {value}")));
        let expected = format!(
            "line 8, column 11: `identity.personal.budget.reserve` is {text:?}; expected a whole \
             percent from 1% to 99% of the account's window, such as \"20%\""
        );
        assert_eq!(found, [expected], "{value}");
    }
    let daily = problems(&budget("daily = 5"));
    assert_eq!(
        daily,
        ["line 8, column 1: unknown key `identity.personal.budget.daily`; it has `reserve`"]
    );

    let hash = |text: &str| parse(text, &Local).unwrap().repo_hash("bosun").unwrap();
    assert_eq!(hash(&budget("reserve = '20%'")), hash(&with_repo("")));
}

#[test]
fn a_preset_edit_does_not_change_the_repository_hash() {
    let hash = |text: &str| parse(text, &Local).unwrap().repo_hash("bosun").unwrap();
    let plain = hash(&with_repo(""));
    assert_eq!(hash(&with_preset("[identity.personal.preset]\n")), plain);

    let preset = |name: &str, model: &str, effort: &str| {
        format!(
            "[identity.personal.preset.{name}]\nprovider = 'claude'\nmodel = '{model}'\n{effort}"
        )
    };
    let high = hash(&with_preset(&preset("high", "opus", "effort = 'high'\n")));
    assert_eq!(
        hash(&with_preset(&preset("high", "sonnet", "effort = 'high'\n"))),
        high
    );
    assert_eq!(
        hash(&with_preset(&preset("high", "opus", "effort = 'max'\n"))),
        high
    );
    assert_eq!(hash(&with_preset(&preset("high", "opus", ""))), high);
    assert_eq!(
        hash(&with_preset(&preset("top", "opus", "effort = 'high'\n"))),
        high
    );
    assert_eq!(high, plain);
    assert_eq!(
        hash(&with_preset(&format!(
            "{REPO_PRESETS}fallback = ['medium']\n"
        ))),
        plain
    );

    let work = format!(
        "[identity.work]\nclaude_config_dir = '{}'\ndatabase = '{}'\n\
         [identity.work.preset.high]\nprovider = 'claude'\nmodel = 'opus'\n",
        abs("home/.claude-work"),
        abs("data/work.db"),
    );
    assert_eq!(hash(&with_preset(&work)), plain);
}
