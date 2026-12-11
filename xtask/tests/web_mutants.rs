//! Run individual DOM regressions with the mutant runner's compile-time switches.

use std::fs;
use std::path::Path;
use std::process::Command;

#[test]
#[ignore = "requires the pinned web toolchain"]
fn ids_match_exactly() {
    check(
        "searches imported cards by title or exact ID in board order",
        "mutant_web_search_partial_id",
        bosun_mutant::mutant!("mutant_web_search_partial_id"),
    );
}

#[test]
#[ignore = "requires the pinned web toolchain"]
fn batch_dashboard_keeps_the_pass_on_its_commit() {
    check(
        "keeps a full check pass on its exact commit and repository",
        "mutant_next_batch_dashboard_labels_old_pass_current",
        bosun_mutant::mutant!("mutant_next_batch_dashboard_labels_old_pass_current"),
    );
}

#[test]
#[ignore = "requires the pinned web toolchain"]
fn profile_verdict_coverage_uses_recorded_verdicts() {
    check(
        "displays profile verdict and cost coverage",
        "mutant_next_web_profile_uses_completion_denominator",
        bosun_mutant::mutant!("mutant_next_web_profile_uses_completion_denominator"),
    );
}

#[test]
#[ignore = "requires the pinned web toolchain"]
fn profile_cost_coverage_preserves_missing_samples() {
    check(
        "displays profile verdict and cost coverage",
        "mutant_next_web_profile_treats_missing_as_zero",
        bosun_mutant::mutant!("mutant_next_web_profile_treats_missing_as_zero"),
    );
}

#[test]
#[ignore = "requires the pinned web toolchain"]
fn dependencies_open_outside_filters() {
    check(
        "opens a dependency outside the current filter",
        "mutant_web_dependency_visible_only",
        bosun_mutant::mutant!("mutant_web_dependency_visible_only"),
    );
}

#[test]
#[ignore = "requires the pinned web toolchain"]
fn blocking_chain_keeps_the_board_filter() {
    check(
        "opens a bounded blocking chain without losing the board",
        "mutant_more_blocker_chain_drops_filter",
        bosun_mutant::mutant!("mutant_more_blocker_chain_drops_filter"),
    );
}

#[test]
#[ignore = "requires the pinned web toolchain"]
fn dashboard_columns_follow_the_display_order() {
    check(
        "shows the dashboard column order on desktop and in the status picker",
        "mutant_run_board_column_order",
        bosun_mutant::mutant!("mutant_run_board_column_order"),
    );
}

#[test]
#[ignore = "requires the pinned web toolchain"]
fn refresh_icon_has_an_accessible_name() {
    check(
        "names the refresh icon and retains the active filters on refresh and retry",
        "mutant_run_board_refresh_name",
        bosun_mutant::mutant!("mutant_run_board_refresh_name"),
    );
}

#[test]
#[ignore = "requires the pinned web toolchain"]
fn dirty_dialog_waits_for_discard() {
    check(
        "asks before discarding a dirty dialog and keeps the draft and focus",
        "mutant_run_dialog_discards_dirty",
        bosun_mutant::mutant!("mutant_run_dialog_discards_dirty"),
    );
}

#[test]
#[ignore = "requires the pinned web toolchain"]
fn direct_card_links_open_the_dialog() {
    check(
        "opens a direct card link and keeps its hash when declining navigation",
        "mutant_run_dialog_loses_card_hash",
        bosun_mutant::mutant!("mutant_run_dialog_loses_card_hash"),
    );
}

#[test]
#[ignore = "requires the pinned web toolchain"]
fn done_is_capped_and_history_is_paged() {
    check(
        "caps Done at fifty and finds older and archived cards in paged history",
        "mutant_run_board_done_unbounded",
        bosun_mutant::mutant!("mutant_run_board_done_unbounded"),
    );
}

#[test]
#[ignore = "requires the pinned web toolchain"]
fn stale_continuations_are_ignored() {
    check(
        "ignores a late continuation after repository and search changes",
        "mutant_run_board_accepts_stale_page",
        bosun_mutant::mutant!("mutant_run_board_accepts_stale_page"),
    );
}

#[test]
#[ignore = "requires the pinned web toolchain"]
fn drag_uses_the_last_visible_anchor() {
    check(
        "places after the last loaded card using its guard",
        "mutant_run_drag_uses_column_end",
        bosun_mutant::mutant!("mutant_run_drag_uses_column_end"),
    );
}

#[test]
#[ignore = "requires the pinned web toolchain"]
fn drag_requires_ready_intent() {
    check(
        "confirms pointer entry into Ready and sends no mutation when declined",
        "mutant_run_drag_bypasses_ready_intent",
        bosun_mutant::mutant!("mutant_run_drag_bypasses_ready_intent"),
    );
}

#[test]
#[ignore = "requires the pinned web toolchain"]
fn drag_rejects_a_removed_anchor_before_dispatch() {
    check(
        "recovers a paginated drop conflict when its observed anchor disappears before dispatch",
        "mutant_next_web_drag_places_against_stale_anchor",
        bosun_mutant::mutant!("mutant_next_web_drag_places_against_stale_anchor"),
    );
}

#[test]
#[ignore = "requires the pinned web toolchain"]
fn drag_restores_focus_after_conflict() {
    check(
        "recovers a paginated drop conflict when the source moves out of view",
        "mutant_next_web_drag_loses_focus_after_conflict",
        bosun_mutant::mutant!("mutant_next_web_drag_loses_focus_after_conflict"),
    );
}

#[test]
#[ignore = "requires the pinned web toolchain"]
fn repo_settings_stay_with_the_selected_repository() {
    check(
        "keeps settings and preview scoped to the selected repository",
        "mutant_run_repo_ui_uses_stale_repo",
        bosun_mutant::mutant!("mutant_run_repo_ui_uses_stale_repo"),
    );
}

#[test]
#[ignore = "requires the pinned web toolchain"]
fn repo_settings_save_the_reviewed_order() {
    check(
        "saves the fallback order reviewed after keyboard and pointer sorting",
        "mutant_run_repo_ui_saves_implicit_order",
        bosun_mutant::mutant!("mutant_run_repo_ui_saves_implicit_order"),
    );
}

#[test]
#[ignore = "requires the pinned web toolchain"]
fn model_defaults_preserve_repository_provenance() {
    check(
        "shows explicit repository model and preset alongside inherited claim values",
        "mutant_follow_defaults_displays_override_as_inherited",
        bosun_mutant::mutant!("mutant_follow_defaults_displays_override_as_inherited"),
    );
}

#[test]
#[ignore = "requires the pinned web toolchain"]
fn model_defaults_save_only_the_reviewed_selection() {
    check(
        "previews a scoped shared default before saving it",
        "mutant_follow_defaults_saves_without_preview",
        bosun_mutant::mutant!("mutant_follow_defaults_saves_without_preview"),
    );
}

#[test]
#[ignore = "requires the pinned web toolchain"]
fn progress_reports_only_observed_durations() {
    check(
        "follows idle, running, verifying and Done using observed progress",
        "mutant_follow_progress_invents_eta",
        bosun_mutant::mutant!("mutant_follow_progress_invents_eta"),
    );
}

#[test]
#[ignore = "requires the pinned web toolchain"]
fn progress_ignores_superseded_snapshots() {
    check(
        "ignores progress replies after a repository change, hide or disconnect",
        "mutant_follow_progress_displays_stale_repo",
        bosun_mutant::mutant!("mutant_follow_progress_displays_stale_repo"),
    );
}

#[test]
#[ignore = "requires the pinned web toolchain"]
fn progress_keeps_completed_verifications() {
    check(
        "shows stored verification results after Verify or when the browser misses it",
        "mutant_next_progress_uses_live_verify_only",
        bosun_mutant::mutant!("mutant_next_progress_uses_live_verify_only"),
    );
}

#[test]
#[ignore = "requires the pinned web toolchain"]
fn notification_reply_counts_are_independent_of_outbound_delivery() {
    check(
        "reports Telegram poll and reply health independently of outbound delivery",
        "mutant_follow_notify_inbound_equals_outbox",
        bosun_mutant::mutant!("mutant_follow_notify_inbound_equals_outbox"),
    );
}

#[test]
#[ignore = "requires the pinned web toolchain"]
fn notifications_refuse_superseded_identity_snapshots() {
    check(
        "keeps notification observations scoped across routes and connections",
        "mutant_follow_notify_displays_stale_identity",
        bosun_mutant::mutant!("mutant_follow_notify_displays_stale_identity"),
    );
}

#[test]
#[ignore = "requires the pinned web toolchain"]
fn filter_scope_survives_opening_a_card() {
    check(
        "keeps the board scope and loaded pages when opening a card",
        "mutant_follow_filter_drops_on_card_open",
        bosun_mutant::mutant!("mutant_follow_filter_drops_on_card_open"),
    );
}

#[test]
#[ignore = "requires the pinned web toolchain"]
fn card_urls_keep_sensitive_scope_in_the_tab() {
    check(
        "copies only shareable scope into the card URL",
        "mutant_follow_filter_persists_sensitive_scope",
        bosun_mutant::mutant!("mutant_follow_filter_persists_sensitive_scope"),
    );
}

#[test]
#[ignore = "requires the pinned web toolchain"]
fn cleanup_only_offers_eligible_plan_selections() {
    check(
        "cleanup shows protected and unsupported entries but only offers eligible plan selections",
        "mutant_follow_cleanup_includes_protected",
        bosun_mutant::mutant!("mutant_follow_cleanup_includes_protected"),
    );
}

#[test]
#[ignore = "requires the pinned web toolchain"]
fn cleanup_counts_unknown_sizes_separately() {
    check(
        "cleanup totals only selected known bytes and counts unknown sizes separately",
        "mutant_follow_cleanup_sums_unknown",
        bosun_mutant::mutant!("mutant_follow_cleanup_sums_unknown"),
    );
}

#[test]
#[ignore = "requires the pinned web toolchain"]
fn cleanup_requires_reinspection_after_refusal() {
    check(
        "refreshes cleanup after a refused removal",
        "mutant_next_cleanup_reuses_rejected_preview",
        bosun_mutant::mutant!("mutant_next_cleanup_reuses_rejected_preview"),
    );
}

#[test]
#[ignore = "requires the pinned web toolchain"]
fn cleanup_repository_counts_unknown_sizes_separately() {
    check(
        "cleanup shows repository reclaimable bytes and unknown sizes outside the inventory table",
        "mutant_next_cleanup_counts_unknown_bytes",
        bosun_mutant::mutant!("mutant_next_cleanup_counts_unknown_bytes"),
    );
}

#[test]
#[ignore = "requires the pinned web toolchain"]
fn dashboard_reads_stay_in_scope() {
    check(
        "coalesces identical dashboard reads without crossing scope",
        "mutant_more_dashboard_shares_across_scope",
        bosun_mutant::mutant!("mutant_more_dashboard_shares_across_scope"),
    );
}

#[test]
#[ignore = "requires the pinned web toolchain"]
fn dashboard_reads_keep_remaining_consumers() {
    check(
        "keeps the shared dashboard read alive for its remaining consumer",
        "mutant_more_dashboard_cancels_remaining_reader",
        bosun_mutant::mutant!("mutant_more_dashboard_cancels_remaining_reader"),
    );
}

#[allow(
    clippy::disallowed_methods,
    reason = "a developer test, never a child of the daemon"
)]
fn check(title: &str, mutant: &str, enabled: bool) {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let source = root.join("web");
    let stage = tempfile::tempdir().unwrap();
    for file in [
        "package.json",
        "package-lock.json",
        "tsconfig.json",
        "vite.config.ts",
        "src/analytics-charts.tsx",
        "src/board-drag.ts",
        "src/board-read.ts",
        "src/board.tsx",
        "src/dashboard.css",
        "src/dashboard.tsx",
        "src/dialog.tsx",
        "src/drag.ts",
        "src/fallback-order.tsx",
        "src/model-defaults.tsx",
        "src/notifications.tsx",
        "src/progress.tsx",
        "src/repo-policy.tsx",
        "src/repositories.tsx",
        "src/routes.ts",
        "src/rpc.ts",
        "src/wire.ts",
        "tests/board.test.tsx",
    ] {
        let destination = stage.path().join(file);
        fs::create_dir_all(destination.parent().unwrap()).unwrap();
        fs::copy(source.join(file), destination).unwrap();
    }

    let npm = if cfg!(windows) { "npm.cmd" } else { "npm" };
    let mut command = Command::new(npm);
    command
        .current_dir(stage.path())
        .env("NPM_CONFIG_CACHE", stage.path().join("npm-cache"))
        .env("NPM_CONFIG_UPDATE_NOTIFIER", "false");
    let install = command
        .args([
            "ci",
            "--include=dev",
            "--ignore-scripts",
            "--no-audit",
            "--no-fund",
        ])
        .status()
        .unwrap();
    assert!(
        install.success(),
        "installing web test dependencies: {install}"
    );

    let test = Command::new("node")
        .current_dir(stage.path())
        .env("VITE_BOSUN_WEB_MUTANT", if enabled { mutant } else { "" })
        .args([
            "node_modules/vitest/vitest.mjs",
            "run",
            "--environment",
            "jsdom",
            "tests/board.test.tsx",
            "-t",
            title,
        ])
        .status()
        .unwrap();
    assert!(test.success(), "DOM regression {title:?}: {test}");
}
