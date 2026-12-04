//! The `Scene`: its options, its board, its store and its loop, and the cards it puts up.

use bosun_queue::ProjectsV2;
use bosun_queue::projects_v2::fake::FakeItem;
use bosun_queue::projects_v2::{Binding, ProjectRef};
use bosun_store::{
    CachedIssue, CardActor, CardLinkRole, CardLinkTarget, CardOrigin, NewCard,
    Options as StoreOptions, Reader, Store, Write, Writer,
};
use tokio::runtime::Handle;
use tokio::task::block_in_place;

use super::super::*;
use super::profile::{Phase, SceneProfile};
use crate::executor::own_board::store_column;

/// Where a scene lives: a temporary directory it owns, or one a parent test process owns (the
/// child daemon of the crash tests, #68).
pub(crate) enum Root {
    Temp(tempfile::TempDir),
    Kept(PathBuf),
}

impl Root {
    pub(crate) fn path(&self) -> &Path {
        match self {
            Self::Temp(dir) => dir.path(),
            Self::Kept(path) => path,
        }
    }
}

pub(crate) struct SceneStore {
    reader: Reader,
    writer: Writer,
    owner: Option<Store>,
}

impl SceneStore {
    fn handles(store: &Store) -> Self {
        Self {
            reader: store.reader().clone(),
            writer: store.writer().clone(),
            owner: None,
        }
    }

    pub(crate) fn reader(&self) -> &Reader {
        &self.reader
    }

    pub(crate) fn writer(&self) -> &Writer {
        &self.writer
    }
}

/// One scenario's world.
pub(crate) struct Scene {
    /// Reports before fixture cleanup starts.
    profile: Option<SceneProfile>,
    pub(crate) dir: Root,
    pub(crate) repo: PathBuf,
    pub(crate) board: PathBuf,
    pub(crate) config_path: PathBuf,
    pub(crate) scripts: PathBuf,
    pub(crate) gitconfig: PathBuf,
    pub(crate) store: SceneStore,
    pub(crate) spawner: Arc<Counting>,
    pub(crate) credentials: crate::agent::Credentials,
    pub(crate) clock: Arc<TestClock>,
    pub(crate) probe: Arc<Probe>,
    /// The endpoint the scene's API is served on, for `bosun-mcp`.
    pub(crate) endpoint: bosun_client::Endpoint,
    /// The MCP server sessions get: the real `bosun-mcp` unless a scenario breaks it.
    pub(crate) mcp: PathBuf,
    /// The agent CLI the loop gets: [`Scene::agent`] unless a scenario breaks it.
    pub(crate) agent_program: Option<PathBuf>,
    /// Providers besides `claude` the loop has a runner for (#299): each is served by the fake
    /// agent through the Claude runner ([`Scene::agent_of`]). Empty: none.
    pub(crate) providers: Vec<String>,
    /// The providers whose sessions' `bosun-mcp` offers `commit` (`--commit-tool`, #299).
    /// Empty: none.
    pub(crate) commit_tool: Vec<String>,
    /// How long after spawn `bosun-mcp` has to say hello.
    pub(crate) handshake: Duration,
    /// The control state of #67, and the loop's events.
    pub(crate) control: crate::control::Control,
    pub(crate) events: Events,
    /// The fake GitHub of a scene on a Projects v2 board.
    pub(crate) projects: Option<Arc<FakeGitHub>>,
    /// Whether the scene uses the identity's database as its board.
    own_board: bool,
    /// Whether [`LOGIN`] is on the identity's author allowlist (#106).
    pub(crate) login_listed: bool,
    /// Worktree mode (#8): `repo.demo.worktree` with its root at `<scene>/wt`; `false`: stage 1.
    pub(crate) worktrees: bool,
    /// The worktree's `setup` command, in worktree mode.
    pub(crate) setup: Option<String>,
    /// The repository's name in the configuration: `demo` unless a scenario of two
    /// repositories names the second otherwise.
    pub(crate) name: String,
    /// More of `repo.<name>.worktree`, after its root and setup (`, shared_build = {...}`).
    pub(crate) worktree_more: String,
    /// More configuration after the repository's (`[resource.<name>]` sections).
    pub(crate) config_more: String,
    /// More lines at the end of `[identity.test]` (`sessions = 2\n`).
    pub(crate) identity_more: String,
    /// More lines of `[repo.<name>]`, after `build_dirs` (`priority = 10\n`).
    pub(crate) repo_more: String,
    /// The lease manager the loop gets; `None`: one of its own, built from the configuration.
    pub(crate) leases: Option<Arc<crate::leases::Leases>>,
    /// The loop's spawns through the session shim; `None`: [`Scene::spawner`].
    pub(crate) sessions: Option<Arc<dyn ShimSessions>>,
    /// The free space the disk floor reads.
    pub(crate) free_space: Arc<FakeSpace>,
    /// The forge of the `pr` landing mode; `None`: a fake of its own nobody looks at.
    pub(crate) forge: Option<Arc<dyn forge::Forge>>,
    /// The daemon's live trees, which the process sweep spares: the loop's, and any a scene
    /// guards as another repository's.
    pub(crate) live: Arc<crate::executor::Live>,
    /// The waiting cards the loop publishes (#5).
    pub(crate) blockers: Arc<crate::blockers::Blockers>,
    /// The timing of the loop's steps (#255).
    pub(crate) timings: Arc<crate::executor::timing::Timings>,
    /// The scene's place among those running in this process ([`SceneSlot`]).
    pub(crate) _slot: SceneSlot,
}

/// How many scenes run at once in one test process: the bound nextest's group `scenes` sets
/// across processes (`.config/nextest.toml`), for a plain `cargo test`, which runs one test
/// per logical CPU in one process and whose scenes then time out on their waits (measured on
/// the 24-thread development machine: 9 of the 15 `executor::tests::worktrees` scenes).
const SCENES_AT_ONCE: usize = 4;

/// The scenes running in this process, bounded by [`SCENES_AT_ONCE`].
static SCENES_RUNNING: std::sync::Mutex<usize> = std::sync::Mutex::new(0);
static SCENE_FREED: std::sync::Condvar = std::sync::Condvar::new();

thread_local! {
    /// Whether a scene of this test's thread holds a slot: a test's second scene shares it, so
    /// a test of two scenes never waits for itself.
    static HOLDS_SLOT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// A scene's slot among the [`SCENES_AT_ONCE`] of the process, taken when the scene is built
/// (before any of its deadlines starts) and given back when it is dropped.
pub(crate) struct SceneSlot {
    owner: bool,
}

impl SceneSlot {
    /// Waits for a free slot, unless this thread's test already holds one.
    fn take() -> Self {
        if HOLDS_SLOT.with(std::cell::Cell::get) {
            return Self { owner: false };
        }
        let mut running = SCENES_RUNNING
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        while *running >= SCENES_AT_ONCE {
            running = SCENE_FREED
                .wait(running)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
        *running += 1;
        HOLDS_SLOT.with(|h| h.set(true));
        Self { owner: true }
    }
}

impl Drop for SceneSlot {
    fn drop(&mut self) {
        if !self.owner {
            return;
        }
        HOLDS_SLOT.with(|h| h.set(false));
        let mut running = SCENES_RUNNING
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *running -= 1;
        SCENE_FREED.notify_one();
    }
}

impl Scene {
    pub(crate) fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    pub(crate) fn git(&self, args: &[&str]) -> String {
        let out = without_session(&mut Command::new("git"))
            .arg("-C")
            .arg(&self.repo)
            .args(args)
            .env("GIT_CONFIG_GLOBAL", &self.gitconfig)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {out:?}");
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    /// The configuration file's text, with `protected` as the policy's list.
    pub(crate) fn config_text(&self, protected: &str) -> String {
        let d = self.dir.path();
        format!(
            "[identity.test]\n\
             claude_config_dir = '{claude}'\n\
             database = '{db}'\n\
             github_login = '{LOGIN}'\n\
             gh_config_dir = '{gh}'\n\
             git_config = '{gitconfig}'\n\
             remote_allowlist = ['synthetic-owner']\n\
             author_allowlist = [{authors}]\n\
             {identity_more}\n\
             {repo_config}{more}",
            more = self.config_more,
            identity_more = self.identity_more,
            claude = d.join("claude").display(),
            db = d.join("db").join("bosun.db").display(),
            gh = d.join("gh").display(),
            gitconfig = self.gitconfig.display(),
            authors = self
                .authors()
                .iter()
                .map(|a| format!("'{a}'"))
                .collect::<Vec<_>>()
                .join(", "),
            repo_config = self.repo_config_text(protected),
        )
    }

    /// A repository entry that can also be added to another scene's identity configuration.
    pub(crate) fn repo_config_text(&self, protected: &str) -> String {
        let queue = if self.own_board {
            "{ kind = 'board' }".to_owned()
        } else {
            format!(
                "{{ kind = 'local_file', file = '{}' }}",
                self.board.display()
            )
        };
        format!(
            "[repo.{name}]\n\
             path = '{repo}'\n\
             identity = 'test'\n\
             queue = {queue}\n\
             model = 'opus'\n\
             verdict = {{ timeout = '60s' }}\n\
             build_dirs = ['target']\n\
             {repo_more}{worktree}\n\
             [repo.{name}.policy]\n\
             protected = [{protected}]\n",
            name = self.name,
            repo_more = self.repo_more,
            repo = self.repo.display(),
            worktree = self.worktree_line(),
        )
    }

    /// The `worktree` line of `[repo.demo]` in worktree mode, else nothing.
    pub(crate) fn worktree_line(&self) -> String {
        if !self.worktrees {
            return String::new();
        }
        let setup = self
            .setup
            .as_deref()
            .map_or_else(String::new, |s| format!(", setup = '{s}'"));
        format!(
            "worktree = {{ root = '{}'{setup}{} }}\n",
            self.worktree_root().display(),
            self.worktree_more
        )
    }

    /// The worktree root of a scene in worktree mode.
    pub(crate) fn worktree_root(&self) -> PathBuf {
        self.path("wt")
    }

    pub(crate) async fn new() -> Self {
        Self::on(None).await
    }

    /// A local-file scene with phase timings when `BOSUN_TEST_SCENE_PROFILE=1`.
    pub(crate) async fn profiled() -> Self {
        let Some(profile) = SceneProfile::enabled() else {
            return Self::new().await;
        };
        let mut scene = {
            let _timer = profile.times.start(Phase::FixtureInit);
            Self::new().await
        };
        Arc::get_mut(&mut scene.spawner).unwrap().profile = Some(profile.times.clone());
        scene.profile = Some(profile);
        scene
    }

    /// A scene whose board is in its own store. Use a multi-thread Tokio runtime.
    pub(crate) async fn on_own_board() -> Self {
        let mut scene = Self::new().await;
        scene.own_board = true;
        std::fs::write(&scene.config_path, scene.config_text("'docs/frozen'")).unwrap();
        scene
    }

    /// Open the scene's stores through the daemon. The scene, API and loop share the same
    /// writer. A test can reopen them after shutting down the previous daemon state.
    pub(crate) async fn open_api(&mut self) -> crate::state::State {
        self.close_owned_store().await;
        let mut api = crate::state::State::empty();
        api.identities = crate::state::open(&self.config(), "scene-queue", EventOptions::default())
            .await
            .map_err(|(_, error)| error)
            .unwrap();
        self.store = SceneStore::handles(&api.identities["test"].store);
        api
    }

    /// Use the daemon's store for a second repository served by the same identity.
    pub(crate) async fn use_store(&mut self, store: &Store) {
        self.close_owned_store().await;
        self.store = SceneStore::handles(store);
    }

    pub(crate) async fn close_owned_store(&mut self) {
        if let Some(store) = self.store.owner.take() {
            store.close().await.unwrap();
        }
    }

    /// A scene in worktree mode (#8): the same configuration plus `repo.demo.worktree`, its
    /// root at `<scene>/wt`, with `setup` as its setup command.
    ///
    /// The scene's repository names its own committer, the identity file's, so the test's own
    /// commits there (a setup script's included) need no global git identity (E26). The
    /// daemon's clone does not inherit it: its commits carry the identity only if the daemon
    /// gives them it.
    pub(crate) async fn with_worktrees(setup: Option<&str>) -> Self {
        let mut scene = Self::new().await;
        scene.enable_worktrees();
        scene.setup = setup.map(str::to_owned);
        std::fs::write(&scene.config_path, scene.config_text("'docs/frozen'")).unwrap();
        scene
    }

    pub(crate) fn enable_worktrees(&mut self) {
        self.git(&["config", "user.name", "Synthetic Agent"]);
        self.git(&["config", "user.email", "agent@example.com"]);
        self.worktrees = true;
    }

    /// A scene whose board is a fake Projects v2 board: one project with the six columns,
    /// holding issues of [`BOARD_REPO`] written by an allowed author.
    pub(crate) async fn on_projects() -> Self {
        let fake = FakeGitHub::new();
        fake.set_viewer(LOGIN);
        fake.add_project(
            "synthetic-owner",
            1,
            &Column::ALL.map(bosun_queue::Column::name),
        );
        Self::on(Some(Arc::new(fake))).await
    }

    pub(crate) async fn on(projects: Option<Arc<FakeGitHub>>) -> Self {
        let scene = Self::build(Root::Temp(tempfile::tempdir().unwrap()), projects).await;
        scene.git(&["init", "-q", "-b", "main"]);
        // The daemon under test runs in this process and its git reads the machine's system
        // and global configuration, which the scene's own git ([`Scene::git`]) does not; the
        // repository's line-ending policy is pinned here, where both read it, so a checkout
        // the daemon writes is compared with the policy it was written with (a runner's
        // system `core.autocrlf=true` would otherwise reach only the daemon's side). A scene
        // that tests a policy sets its own after this.
        scene.git(&["config", "core.autocrlf", "false"]);
        scene.git(&[
            "remote",
            "add",
            "origin",
            "https://github.com/synthetic-owner/demo.git",
        ]);
        std::fs::write(scene.repo.join("README.md"), "demo\n").unwrap();
        scene.git(&["add", "README.md"]);
        scene.git(&["commit", "-q", "-m", "Start"]);
        std::fs::write(&scene.config_path, scene.config_text("'docs/frozen'")).unwrap();
        scene
    }

    /// The scene another test process set up at `root` (#68: the child daemon), with an API
    /// and a store connection of its own.
    pub(crate) async fn reopen(root: PathBuf) -> Self {
        Self::build(Root::Kept(root), None).await
    }

    pub(crate) async fn build(dir: Root, projects: Option<Arc<FakeGitHub>>) -> Self {
        let slot = SceneSlot::take();
        let d = dir.path();
        for sub in ["claude", "db", "gh", "repo", "scripts", "bin", "work"] {
            std::fs::create_dir_all(d.join(sub)).unwrap();
        }
        let gitconfig = d.join("gitconfig");
        std::fs::write(
            &gitconfig,
            "[user]\n\tname = Synthetic Agent\n\temail = agent@example.com\n",
        )
        .unwrap();
        let store = Store::open(d.join("db").join("bosun.db"), StoreOptions::default())
            .await
            .unwrap();
        // The scene's API, holding only the credentials: what `bosun-mcp` calls.
        let credentials = crate::agent::Credentials::default();
        let endpoint = scene_endpoint(d);
        let listener = crate::listen::claim(&endpoint).await.unwrap();
        let control = crate::control::Control::with_token(control::TOKEN, None);
        let api = Arc::new(crate::state::State {
            started_ms: 0,
            runners: crate::executor::provider::Runners::default(),
            identities: BTreeMap::new(),
            credentials: credentials.clone(),
            control: control.clone(),
            leases: Arc::new(crate::leases::Leases::none()),
            gh: std::path::PathBuf::from("gh"),
            blockers: std::sync::Arc::default(),
        });
        tokio::spawn(async move {
            crate::state::serve(listener, &api, std::future::pending()).await;
        });
        let mut store_handles = SceneStore::handles(&store);
        store_handles.owner = Some(store);
        Self {
            profile: None,
            repo: d.join("repo"),
            board: d.join("board.toml"),
            config_path: d.join("config.toml"),
            scripts: d.join("scripts"),
            gitconfig,
            store: store_handles,
            spawner: Arc::new(Counting::default()),
            clock: Arc::new(TestClock {
                system: SystemClock::new(),
                ahead_ms: AtomicI64::new(0),
            }),
            probe: Arc::new(Probe::default()),
            credentials,
            endpoint,
            mcp: bosun_mcp().to_owned(),
            agent_program: None,
            providers: Vec::new(),
            commit_tool: Vec::new(),
            handshake: Duration::from_secs(30),
            control,
            events: Events::new("test", EventOptions::default()),
            projects,
            own_board: false,
            login_listed: true,
            worktrees: false,
            setup: None,
            name: "demo".to_owned(),
            worktree_more: String::new(),
            config_more: String::new(),
            identity_more: String::new(),
            repo_more: String::new(),
            leases: None,
            sessions: None,
            free_space: Arc::new(FakeSpace::default()),
            forge: None,
            live: Arc::default(),
            blockers: Arc::default(),
            timings: Arc::default(),
            _slot: slot,
            dir,
        }
    }

    /// The agent CLI: `fake-agent` picking each item's script, behind a `.cmd` shim on Windows.
    pub(crate) fn agent(&self) -> PathBuf {
        self.agent_named("claude", "")
    }

    /// The program of the second provider `provider` (#299): the same fake agent behind a shim
    /// of its own name, which passes `--fake-provider <provider>` first (the fake agent ignores
    /// it), so the argv a script writes shows which provider's program ran.
    pub(crate) fn agent_of(&self, provider: &str) -> PathBuf {
        self.agent_named(provider, &format!("--fake-provider {provider} "))
    }

    fn agent_named(&self, name: &str, extra: &str) -> PathBuf {
        let bin = self.path("bin");
        if cfg!(windows) {
            let shim = bin.join(format!("{name}.cmd"));
            std::fs::write(
                &shim,
                format!(
                    "@echo off\r\n\"{}\" --fake-script-dir \"{}\" {extra}%*\r\nexit /b %ERRORLEVEL%\r\n",
                    fake_agent().display(),
                    self.scripts.display()
                ),
            )
            .unwrap();
            shim
        } else {
            let shim = bin.join(name);
            write_executable(
                &shim,
                &format!(
                    "#!/bin/sh\nexec '{}' --fake-script-dir '{}' {extra}\"$@\"\n",
                    fake_agent().display(),
                    self.scripts.display()
                ),
            );
            shim
        }
    }

    pub(crate) fn script(&self, card: u64, lines: &[String]) {
        let replay = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/claude-stream/normal-end.jsonl");
        let mut text = lines.join("\n");
        let _ = writeln!(text, "\nreplay {}", replay.display());
        std::fs::write(
            self.scripts.join(format!("{}_{card}.script", self.name)),
            text,
        )
        .unwrap();
    }

    /// Put `cards` on the board in this order. Rewrite the local file atomically, update the
    /// fake project's issues and items, or seed the own board with explicit ids. In an own-board
    /// scene, subsequent edits use the store directly.
    pub(crate) fn write_board(&self, cards: &[Card]) {
        if self.own_board {
            let at_ms = self.clock.wall_ms();
            let writes = cards
                .iter()
                .map(|card| {
                    Write::CardCreated(NewCard {
                        key: format!("fixture:{}", card.id.0),
                        id: Some(card.id.0),
                        repo: self.name.clone(),
                        title: card.title.clone(),
                        body: card.body.clone(),
                        column: store_column(card.column),
                        labels: card.labels.clone(),
                        origin: CardOrigin::Import,
                        origin_key: None,
                        actor: CardActor::User,
                        at_ms,
                    })
                })
                .collect();
            block_in_place(|| Handle::current().block_on(self.store.writer().write(writes)))
                .unwrap();
            return;
        }
        let Some(fake) = &self.projects else {
            let temp = self.board.with_extension("toml.saving");
            std::fs::write(&temp, LocalFile::render(cards)).unwrap();
            // On Windows a rename over a file being read is refused for a moment.
            let mut tries = 0;
            while let Err(e) = std::fs::rename(&temp, &self.board) {
                tries += 1;
                assert!(tries < 100, "the board cannot be replaced: {e}");
                std::thread::sleep(Duration::from_millis(20));
            }
            return;
        };
        for card in cards {
            fake.issue(BOARD_REPO, card.id.0, |issue| {
                issue.title.clone_from(&card.title);
                issue.body.clone_from(&card.body);
                issue.author = Some("local".to_owned());
            });
        }
        let items: Vec<FakeItem<'_>> = cards
            .iter()
            .map(|c| FakeItem::Issue(BOARD_REPO, c.id.0, Some(c.column.name())))
            .collect();
        fake.set_items(0, &items);
    }

    /// Link an own-board card and seed the issue cache without contacting GitHub.
    pub(crate) async fn link_issue(&self, card: u64, issue: CachedIssue) {
        assert!(self.own_board);
        let link = Write::CardLinked {
            card: CardLinkTarget::Id(card),
            issue: issue.reference.clone(),
            role: CardLinkRole::Refs,
            inline: true,
            at_ms: issue.fetched_ms,
        };
        self.store
            .writer()
            .write(vec![
                Write::IssueCached {
                    issue: Box::new(issue),
                    require_link: false,
                },
                link,
            ])
            .await
            .unwrap();
    }

    /// Takes [`LOGIN`] off the identity's author allowlist (#106), in the configuration and the
    /// board's binding; before [`Scene::start`].
    pub(crate) fn unlist_login(&mut self) {
        self.login_listed = false;
        std::fs::write(&self.config_path, self.config_text("'docs/frozen'")).unwrap();
    }

    /// The identity's author allowlist.
    pub(crate) fn authors(&self) -> Vec<&'static str> {
        if self.login_listed {
            vec!["local", LOGIN]
        } else {
            vec!["local"]
        }
    }

    /// The fake's binding, as the loop's backend connects with it.
    pub(crate) fn binding(&self) -> Binding {
        Binding::new(
            BOARD_REPO,
            [ProjectRef::new("synthetic-owner", 1)],
            self.authors(),
        )
    }

    pub(crate) fn cards(&self) -> Vec<Card> {
        if self.own_board {
            return block_in_place(|| self.queue().poll(None).unwrap().cards);
        }
        match &self.projects {
            None => LocalFile::new(&self.board).poll(None).unwrap().cards,
            Some(fake) => {
                ProjectsV2::connect(fake.clone(), self.binding())
                    .unwrap()
                    .poll(None)
                    .unwrap()
                    .cards
            }
        }
    }

    /// The repository's visibility: the fake's answer for a Projects v2 scene (private unless
    /// a scenario makes it public); scenes on local boards count as public.
    pub(crate) fn visibility(&self) -> board::Visibility {
        match &self.projects {
            None => board::Visibility::fixed(true),
            Some(fake) => {
                let fake = fake.clone();
                board::Visibility::new(Box::new(move || {
                    bosun_queue::projects_v2::is_public(&fake, BOARD_REPO)
                        .map_err(|e| e.to_string())
                }))
            }
        }
    }

    /// The loop's board. The fake connects at the loop's first poll.
    pub(crate) fn queue(&self) -> board::Shared {
        if self.own_board {
            let config = self.config();
            return board::Board::of(
                &config,
                &self.name,
                &config.repos[&self.name],
                Some((self.store.reader(), self.store.writer())),
            )
            .unwrap()
            .queue;
        }
        match &self.projects {
            None => Arc::new(LocalFile::new(&self.board)),
            Some(fake) => {
                let (fake, binding) = (fake.clone(), self.binding());
                Arc::new(board::Lazy::new(Box::new(move || {
                    Ok(
                        Arc::new(ProjectsV2::connect(fake.clone(), binding.clone())?)
                            as board::Shared,
                    )
                })))
            }
        }
    }

    pub(crate) fn config(&self) -> Config {
        bosun_config::load(&self.config_path, &SystemProbe::new()).unwrap()
    }

    /// Starts the loop and the configuration watcher.
    pub(crate) fn start(&self, failpoint: Option<Failpoint>) -> (JoinHandle<()>, JoinHandle<()>) {
        self.start_with(failpoint, self.queue())
    }

    /// Starts the loop on `queue` and the configuration watcher.
    pub(crate) fn start_with(
        &self,
        failpoint: Option<Failpoint>,
        queue: Arc<dyn Queue + Send + Sync>,
    ) -> (JoinHandle<()>, JoinHandle<()>) {
        let (tx, rx) = watch::channel(Arc::new(self.config()));
        let probe: Arc<dyn DiskProbe + Send + Sync> = Arc::new(SystemProbe::new());
        let watcher = config_watch::spawn(
            self.config_path.clone(),
            tx,
            probe,
            Duration::from_millis(50),
            config_watch::Reported::default(),
            config_watch::Baseline::new(self.config()),
        );
        let (options, deps) = self.options_and_deps(failpoint, queue);
        let task = tokio::spawn(Loop::new(options, deps, rx).run());
        (task, watcher)
    }

    /// What a loop of the scene shares, on its own: for a test that acts as an earlier daemon
    /// did (a worktree it made) before the loop starts.
    pub(crate) fn shared(&self) -> Shared {
        let (options, deps) = self.options_and_deps(None, self.queue());
        Shared {
            options,
            deps,
            worktrees: Arc::default(),
            presets_at_start: None,
        }
    }

    /// The options and dependencies of the scene's loop.
    pub(crate) fn options_and_deps(
        &self,
        failpoint: Option<Failpoint>,
        queue: Arc<dyn Queue + Send + Sync>,
    ) -> (Options, Deps) {
        let options = Options {
            repo: self.name.clone(),
            daemon_id: "test-host/test-user".to_owned(),
            agent: Some(self.agent_program.clone().unwrap_or_else(|| self.agent())),
            // The scenes never run the real `codex`: a Codex card's sessions are served by
            // `providers` ([`Scene::providers`]), and without it Codex has no program.
            runners: crate::executor::provider::Runners {
                codex: None,
                providers: self
                    .providers
                    .iter()
                    .map(|provider| (provider.clone(), self.agent_of(provider)))
                    .collect(),
            },
            work_dir: self.path("work"),
            poll: Duration::from_millis(50),
            idle_backoff: false,
            recheck: Duration::from_hours(1),
            question_grace: GRACE,
            pr_poll: Duration::from_millis(100),
            mcp: self.mcp.clone(),
            commit_tool: self.commit_tool.iter().cloned().collect(),
            shim: bosun_shim().to_owned(),
            daemon_dir: self.path("state"),
            endpoint: self.endpoint.clone(),
            handshake: self.handshake,
            boot: None,
            watch_every: Duration::from_millis(50),
            failpoint,
            before_agent_command: None,
        };
        let deps = Deps {
            reader: self.store.reader().clone(),
            writer: self.store.writer().clone(),
            events: self.events.clone(),
            queue,
            visibility: Arc::new(self.visibility()),
            spawner: self.spawner.clone(),
            sessions: self
                .sessions
                .clone()
                .unwrap_or_else(|| self.spawner.clone()),
            power: Arc::new(bosun_proc::FakePower::default()),
            logins: Arc::new(FixedLogins(self.path("login"))),
            credentials: self.credentials.clone(),
            clock: self.clock.clone(),
            alive: {
                let probe = self.probe.clone();
                Arc::new(move |key| {
                    probe.calls.fetch_add(1, Ordering::SeqCst);
                    !probe.dead.load(Ordering::SeqCst) && bosun_proc::is_running(key)
                })
            },
            control: self.control.clone(),
            leases: self.leases.clone().unwrap_or_else(|| {
                Arc::new(
                    crate::leases::Leases::new(
                        &self.config(),
                        &crate::leases::journal_path(&self.path("state").join("bosun.token")),
                    )
                    .unwrap(),
                )
            }),
            live: self.live.clone(),
            blockers: self.blockers.clone(),
            free_space: self.free_space.clone(),
            forge: self
                .forge
                .clone()
                .unwrap_or_else(|| Arc::new(landing::FakeForge::default())),
            timings: self.timings.clone(),
        };
        (options, deps)
    }

    pub(crate) async fn state(&self, card: u64) -> Option<State> {
        self.item(card).await.map(|i| i.state)
    }

    pub(crate) async fn item(&self, card: u64) -> Option<Item> {
        self.store
            .reader()
            .item(&ItemId::new(format!("{}#{card}", self.name)))
            .await
            .unwrap()
            .map(|s| s.item)
    }

    pub(crate) async fn runs(&self, card: u64) -> Vec<bosun_store::RunRow> {
        self.store
            .reader()
            .runs(&ItemId::new(format!("{}#{card}", self.name)))
            .await
            .unwrap()
    }

    /// A stream fixture of `fixtures/claude-stream`.
    pub(crate) fn stream(name: &str) -> String {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/claude-stream")
            .join(name)
            .display()
            .to_string()
    }
}

pub(crate) fn card(id: u64, title: &str, verdict: &str, prose: &str) -> Card {
    Card {
        id: bosun_queue::ItemId(id),
        title: title.to_owned(),
        column: Column::Ready,
        body: format!("{prose}\n\n```bosun\nverdict = \"{verdict}\"\n```\n"),
        labels: Vec::new(),
        draft: false,
        closed: false,
        comments: Vec::new(),
        blocked_by: Vec::new(),
    }
}
