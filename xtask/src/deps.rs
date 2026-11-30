//! The workspace dependency rules of #12, enforced on the resolved graph.
//!
//! The graph comes from `cargo metadata --filter-platform <host>`, so a target-specific
//! dependency counts only when it is active, and `RUSTFLAGS=--cfg manifest_mutant="..."` is honoured: that is how
//! the mutant `mutant_core_async_runtime` reaches this check.

use std::collections::{BTreeMap, BTreeSet};
use std::process::Command;

use cargo_metadata::{DependencyKind, MetadataCommand};

/// Crates that perform I/O. `bosun-core` may not reach any of them, directly or transitively.
const IO_CRATES: &[&str] = &[
    "async-std",
    "hyper",
    "mio",
    "reqwest",
    "rusqlite",
    "smol",
    "sqlx",
    "tokio",
    "ureq",
];

/// Clients of the local API (#4) and the only workspace crates they may depend on directly:
/// `bosun-config` so that `bosun doctor` works with the daemon down.
const CLIENTS: &[&str] = if bosun_mutant::mutant!("mutant_xtask_mcp_not_client") {
    // Mutant (`mutant_xtask_mcp_not_client`): bosun-mcp is not a client.
    &["bosun-cli", "bosun-tui"]
} else {
    &["bosun-cli", "bosun-tui", "bosun-mcp"]
};
const CLIENT_ALLOWED: &[&str] = &["bosun-client", "bosun-api", "bosun-config"];

/// The one edge between clients: `bosun tui` is a subcommand of `bosun` (#73). `bosun-tui` is
/// itself a client, so what it may not reach `bosun-cli` may not reach through it either.
const CLIENT_EDGES: &[(&str, &str)] = &[("bosun-cli", "bosun-tui")];

/// Crates a client may not reach even transitively: a client that can open the database is not
/// a client.
const CLIENT_FORBIDDEN: &[&str] = &["bosun-store", "bosun-queue", "bosun-runner", "bosund"];

/// The side-effect crates of stage 1 (#7, #12) and stage 3's notifier (#9): none of them
/// reaches `bosun-store` or another of them, except [`SIDE_EFFECT_ALLOWED`]. `bosund` composes
/// them.
const SIDE_EFFECT: &[&str] = &[
    "bosun-queue",
    "bosun-runner",
    "bosun-git",
    "bosun-proc",
    "bosun-identity",
    "bosun-notify",
];

/// The one edge between side-effect crates: the runner spawns through `bosun-proc`.
const SIDE_EFFECT_ALLOWED: &[(&str, &str)] = &[("bosun-runner", "bosun-proc")];

/// Crates that may reach no workspace crate at all: the independent recount (#16) shares no
/// code with the parser it checks.
const STANDALONE: &[&str] = &["recount"];

/// Workspace crates every crate may depend on, which the rules above do not count: the switch
/// of the mutants (#15), a macro and a `const fn` with no dependencies of its own.
const ANYWHERE: &[&str] = &["bosun-mutant"];

/// The dependency graph of the workspace, normal and build edges only: dev-dependencies never
/// end up in a binary.
#[derive(Debug, Default)]
pub(crate) struct Graph {
    /// Package name to the names of its direct dependencies.
    pub(crate) edges: BTreeMap<String, BTreeSet<String>>,
    /// Names of the workspace members.
    pub(crate) members: BTreeSet<String>,
}

impl Graph {
    fn direct(&self, name: &str) -> impl Iterator<Item = &str> {
        self.edges
            .get(name)
            .into_iter()
            .flatten()
            .map(String::as_str)
    }

    fn reachable(&self, name: &str) -> BTreeSet<&str> {
        let mut seen = BTreeSet::new();
        let mut stack: Vec<&str> = self.direct(name).collect();
        while let Some(next) = stack.pop() {
            if seen.insert(next) {
                stack.extend(self.direct(next));
            }
        }
        seen
    }

    fn direct_members(&self, name: &str) -> impl Iterator<Item = &str> {
        self.direct(name).filter(|dep| self.is_ruled(dep))
    }

    /// Whether `name` is a workspace crate the rules count: not one of [`ANYWHERE`].
    fn is_ruled(&self, name: &str) -> bool {
        self.members.contains(name) && !ANYWHERE.contains(&name)
    }
}

/// Every rule violation in the graph, one line each. Empty means the rules hold.
pub(crate) fn violations(graph: &Graph) -> Vec<String> {
    let mut out = Vec::new();

    if graph.members.contains("bosun-core") {
        for dep in graph.direct_members("bosun-core") {
            out.push(format!(
                "bosun-core depends on workspace crate {dep}; it may depend on none"
            ));
        }
        for dep in graph.reachable("bosun-core") {
            if IO_CRATES.contains(&dep) {
                out.push(format!(
                    "bosun-core reaches the I/O crate {dep}; bosun-core does no I/O"
                ));
            }
        }
    }

    if graph.members.contains("bosun-api") {
        for dep in graph.direct_members("bosun-api") {
            if dep != "bosun-core" {
                out.push(format!(
                    "bosun-api depends on workspace crate {dep}; it may depend on bosun-core only"
                ));
            }
        }
    }

    for client in CLIENTS
        .iter()
        .copied()
        .filter(|c| graph.members.contains(*c))
    {
        for dep in graph.direct_members(client) {
            if !CLIENT_ALLOWED.contains(&dep) && !CLIENT_EDGES.contains(&(client, dep)) {
                out.push(format!(
                    "{client} depends on workspace crate {dep}; a client may depend on {} only",
                    CLIENT_ALLOWED.join(", ")
                ));
            }
        }
        for dep in graph.reachable(client) {
            if CLIENT_FORBIDDEN.contains(&dep) {
                out.push(format!("{client} reaches {dep}; a client never links it"));
            }
        }
    }

    for standalone in STANDALONE
        .iter()
        .copied()
        .filter(|c| graph.members.contains(*c))
    {
        for dep in graph.reachable(standalone) {
            if graph.is_ruled(dep) {
                out.push(format!(
                    "{standalone} reaches workspace crate {dep}; it may share no code with the \
                     workspace"
                ));
            }
        }
    }

    for krate in SIDE_EFFECT
        .iter()
        .copied()
        .filter(|c| graph.members.contains(*c))
    {
        for dep in graph.reachable(krate) {
            if dep == "bosun-store" {
                out.push(format!(
                    "{krate} reaches bosun-store; only bosund composes the store with it"
                ));
            } else if SIDE_EFFECT.contains(&dep) && !SIDE_EFFECT_ALLOWED.contains(&(krate, dep)) {
                out.push(format!(
                    "{krate} reaches {dep}; side-effect crates do not reach each other"
                ));
            }
        }
    }

    // Clients link `bosun-config`, so it may not reach what a client may not.
    if graph.members.contains("bosun-config") {
        for dep in graph.reachable("bosun-config") {
            if CLIENT_FORBIDDEN.contains(&dep) {
                out.push(format!(
                    "bosun-config reaches {dep}; clients link bosun-config, so it never links {dep}"
                ));
            }
        }
    }

    for member in &graph.members {
        if member != "bosund" && graph.direct(member).any(|dep| dep == "bosund") {
            out.push(format!(
                "{member} depends on bosund; only bosund links everything"
            ));
        }
    }

    out
}

fn host_triple() -> Result<String, String> {
    let output = Command::new("rustc")
        .arg("-vV")
        .output()
        .map_err(|e| format!("cannot run rustc: {e}"))?;
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .find_map(|line| line.strip_prefix("host: "))
        .map(str::to_owned)
        .ok_or_else(|| "rustc -vV printed no host triple".to_owned())
}

fn load() -> Result<Graph, String> {
    let metadata = MetadataCommand::new()
        .other_options(vec!["--filter-platform".to_owned(), host_triple()?])
        .exec()
        .map_err(|e| format!("cargo metadata failed: {e}"))?;
    let resolve = metadata
        .resolve
        .as_ref()
        .ok_or("cargo metadata returned no resolve graph")?;

    let name_of: BTreeMap<_, _> = metadata
        .packages
        .iter()
        .map(|p| (&p.id, p.name.to_string()))
        .collect();
    let mut graph = Graph {
        members: metadata
            .workspace_members
            .iter()
            .map(|id| name_of[id].clone())
            .collect(),
        ..Graph::default()
    };
    for node in &resolve.nodes {
        let deps = node
            .deps
            .iter()
            .filter(|dep| {
                dep.dep_kinds
                    .iter()
                    .any(|k| matches!(k.kind, DependencyKind::Normal | DependencyKind::Build))
            })
            .map(|dep| name_of[&dep.pkg].clone())
            .collect();
        graph.edges.insert(name_of[&node.id].clone(), deps);
    }
    Ok(graph)
}

pub(crate) fn run() -> Result<(), String> {
    crate::unsafe_code::run()?;
    let graph = load()?;
    let found = violations(&graph);
    if found.is_empty() {
        println!(
            "dependency rules hold ({} workspace crates)",
            graph.members.len()
        );
        return Ok(());
    }
    for line in &found {
        eprintln!("  {line}");
    }
    Err(format!("{} dependency rule violation(s)", found.len()))
}

#[cfg(test)]
mod tests {
    use super::{Graph, violations};

    fn graph(members: &[&str], edges: &[(&str, &str)]) -> Graph {
        let mut g = Graph {
            members: members.iter().map(|m| (*m).to_owned()).collect(),
            ..Graph::default()
        };
        for (from, to) in edges {
            g.edges
                .entry((*from).to_owned())
                .or_default()
                .insert((*to).to_owned());
        }
        g
    }

    #[test]
    fn a_clean_layout_passes() {
        let g = graph(
            &[
                "bosun-core",
                "bosun-api",
                "bosun-client",
                "bosun-cli",
                "bosun-store",
                "bosund",
            ],
            &[
                ("bosun-api", "bosun-core"),
                ("bosun-api", "serde"),
                ("bosun-client", "bosun-api"),
                ("bosun-client", "tokio"),
                ("bosun-cli", "bosun-client"),
                ("bosun-cli", "bosun-api"),
                ("bosund", "bosun-store"),
                ("bosun-store", "sqlx"),
            ],
        );
        assert_eq!(violations(&g), Vec::<String>::new());
    }

    #[test]
    fn every_crate_may_depend_on_the_mutant_switch() {
        let crates = [
            "bosun-core",
            "bosun-api",
            "bosun-cli",
            "recount",
            "bosun-git",
        ];
        let mut members = crates.to_vec();
        members.push("bosun-mutant");
        let edges: Vec<(&str, &str)> = crates.iter().map(|c| (*c, "bosun-mutant")).collect();
        let g = graph(&members, &edges);
        assert_eq!(violations(&g), Vec::<String>::new());
    }

    #[test]
    fn core_may_not_reach_io_even_transitively() {
        let g = graph(
            &["bosun-core"],
            &[("bosun-core", "helper"), ("helper", "tokio")],
        );
        assert_eq!(violations(&g).len(), 1);
    }

    #[test]
    fn core_may_not_depend_on_a_workspace_crate() {
        let g = graph(&["bosun-core", "bosun-api"], &[("bosun-core", "bosun-api")]);
        let found = violations(&g);
        assert_eq!(found.len(), 1, "{found:?}");
    }

    #[test]
    fn api_may_depend_on_core_only() {
        let g = graph(
            &["bosun-core", "bosun-api", "bosun-store"],
            &[("bosun-api", "bosun-store")],
        );
        assert_eq!(violations(&g).len(), 1);
    }

    #[test]
    fn a_client_may_not_reach_the_store() {
        let g = graph(
            &["bosun-client", "bosun-api", "bosun-tui", "bosun-store"],
            &[
                ("bosun-tui", "bosun-client"),
                ("bosun-client", "bosun-store"),
            ],
        );
        let found = violations(&g);
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].contains("bosun-tui reaches bosun-store"));
    }

    #[test]
    fn a_client_may_not_depend_on_other_workspace_crates() {
        let g = graph(&["bosun-cli", "bosun-heat"], &[("bosun-cli", "bosun-heat")]);
        assert_eq!(violations(&g).len(), 1);
    }

    #[test]
    fn recount_may_not_depend_on_a_workspace_crate() {
        let clean = graph(
            &["recount", "bosun-core"],
            &[("recount", "serde_json"), ("serde_json", "serde_core")],
        );
        assert_eq!(violations(&clean), Vec::<String>::new());

        let g = graph(
            &["recount", "bosun-core", "bosun-ingest"],
            &[("recount", "bosun-ingest"), ("bosun-ingest", "bosun-core")],
        );
        let found = violations(&g);
        assert_eq!(found.len(), 2, "{found:?}");
        assert!(found[0].contains("recount reaches workspace crate bosun-core"));
    }

    #[test]
    fn a_client_may_depend_on_the_configuration() {
        let g = graph(
            &["bosun-core", "bosun-config", "bosun-cli", "bosun-tui"],
            &[
                ("bosun-config", "bosun-core"),
                ("bosun-config", "toml_edit"),
                ("bosun-cli", "bosun-config"),
                ("bosun-tui", "bosun-config"),
            ],
        );
        assert_eq!(violations(&g), Vec::<String>::new());
    }

    #[test]
    fn the_configuration_may_not_reach_what_a_client_may_not() {
        for forbidden in ["bosun-store", "bosun-queue", "bosun-runner", "bosund"] {
            let g = graph(
                &["bosun-config", "bosun-heat", forbidden],
                &[("bosun-config", "bosun-heat"), ("bosun-heat", forbidden)],
            );
            let found = violations(&g);
            assert!(
                found
                    .iter()
                    .any(|v| v.starts_with(&format!("bosun-config reaches {forbidden}"))),
                "{forbidden}: {found:?}"
            );
        }
    }

    #[test]
    fn nothing_depends_on_the_daemon() {
        let g = graph(&["bosund", "bosun-heat"], &[("bosun-heat", "bosund")]);
        assert_eq!(violations(&g).len(), 1);
    }

    #[test]
    fn mcp_is_a_client() {
        let clean = graph(
            &["bosun-mcp", "bosun-client", "bosun-api", "bosun-config"],
            &[
                ("bosun-mcp", "bosun-client"),
                ("bosun-mcp", "bosun-api"),
                ("bosun-mcp", "bosun-config"),
            ],
        );
        assert_eq!(violations(&clean), Vec::<String>::new());

        let g = graph(
            &["bosun-mcp", "bosun-store"],
            &[("bosun-mcp", "bosun-store")],
        );
        let found = violations(&g);
        assert_eq!(found.len(), 2, "{found:?}");
        assert!(found[0].starts_with("bosun-mcp depends on workspace crate bosun-store"));
        assert!(found[1].starts_with("bosun-mcp reaches bosun-store"));
    }

    #[test]
    fn the_cli_may_link_the_tui_and_no_other_client_may() {
        let members = [
            "bosun-cli",
            "bosun-tui",
            "bosun-mcp",
            "bosun-client",
            "bosun-api",
            "bosun-store",
        ];
        let clean = graph(
            &members,
            &[
                ("bosun-cli", "bosun-tui"),
                ("bosun-cli", "bosun-client"),
                ("bosun-tui", "bosun-client"),
                ("bosun-tui", "bosun-api"),
            ],
        );
        assert_eq!(violations(&clean), Vec::<String>::new());

        // The edge is one way, and the CLI's only one.
        for (from, to) in [
            ("bosun-tui", "bosun-cli"),
            ("bosun-mcp", "bosun-tui"),
            ("bosun-cli", "bosun-mcp"),
        ] {
            let found = violations(&graph(&members, &[(from, to)]));
            assert_eq!(found.len(), 1, "{from} -> {to}: {found:?}");
            assert!(
                found[0].starts_with(&format!("{from} depends on workspace crate {to}")),
                "{found:?}"
            );
        }

        // What the TUI may not reach, the CLI may not reach through it.
        let found = violations(&graph(
            &members,
            &[("bosun-cli", "bosun-tui"), ("bosun-tui", "bosun-store")],
        ));
        for client in ["bosun-cli", "bosun-tui"] {
            let want = format!("{client} reaches bosun-store; a client never links it");
            assert!(found.contains(&want), "{found:?}");
        }
    }

    const SIDE_EFFECT: [&str; 6] = [
        "bosun-queue",
        "bosun-runner",
        "bosun-git",
        "bosun-proc",
        "bosun-identity",
        "bosun-notify",
    ];

    #[test]
    fn side_effect_crates_never_reach_the_store() {
        for krate in SIDE_EFFECT {
            let g = graph(
                &[krate, "bosun-core", "bosun-heat", "bosun-store"],
                &[
                    (krate, "bosun-core"),
                    (krate, "bosun-heat"),
                    ("bosun-heat", "bosun-store"),
                ],
            );
            let found = violations(&g);
            assert_eq!(found.len(), 1, "{krate}: {found:?}");
            assert!(
                found[0].starts_with(&format!("{krate} reaches bosun-store")),
                "{found:?}"
            );
        }
    }

    #[test]
    fn side_effect_crates_reach_each_other_only_runner_to_proc() {
        let mut members = SIDE_EFFECT.to_vec();
        members.push("bosund");
        let clean = graph(
            &members,
            &[
                ("bosun-runner", "bosun-proc"),
                ("bosund", "bosun-runner"),
                ("bosund", "bosun-queue"),
                ("bosund", "bosun-git"),
                ("bosund", "bosun-identity"),
            ],
        );
        assert_eq!(violations(&clean), Vec::<String>::new());

        for from in SIDE_EFFECT {
            for to in SIDE_EFFECT {
                if from == to || (from, to) == ("bosun-runner", "bosun-proc") {
                    continue;
                }
                let found = violations(&graph(&SIDE_EFFECT, &[(from, to)]));
                assert_eq!(found.len(), 1, "{from} -> {to}: {found:?}");
                assert!(found[0].starts_with(&format!("{from} reaches {to}")));
            }
        }

        // Transitively too: the runner reaches the queue through bosun-proc.
        let found = violations(&graph(
            &SIDE_EFFECT,
            &[
                ("bosun-runner", "bosun-proc"),
                ("bosun-proc", "bosun-queue"),
            ],
        ));
        assert_eq!(found.len(), 2, "{found:?}");
    }
}
