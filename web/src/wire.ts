// Generated from schema/bosun-api.schema.json by cargo xtask web --gen-wire.

/**
 * Card rows in board order, with progress when filtered by issue.
 */
export type CardList =
  | CardListRow[]
  | {
      cards: CardListRow[];
      done: number;
      total: number;
      type: "issue";
    };
/**
 * The relationship of a card to its linked issue.
 */
export type CardLinkRole = "refs" | "closes";
/**
 * Why a reference already encountered in the chain was not expanded again.
 */
export type CardBlockerRevisit = "repeated" | "cycle";
/**
 * How the dependency reference resolved in the selected identity.
 */
export type CardBlockerStatus = "local" | "archived" | "missing" | "cross_repository";
/**
 * Safe Ready status labels shared with the Progress read.
 */
export type ReadyWaitReason =
  "manual_pause" | "hold" | "active" | "slot" | "dependencies" | "next_tick" | "no_candidate" | "stale" | "unavailable";
/**
 * The observed source column, using its board name.
 */
export type CardPlaceSource = "Backlog" | "Ready" | "Needs you";
/**
 * A position within the destination column.
 */
export type CardPlaceTarget =
  | {
      anchor: number;
      guard: string;
      type: "before";
    }
  | {
      anchor: number;
      guard: string;
      type: "after";
    }
  | {
      type: "top";
    }
  | {
      type: "bottom";
    };
/**
 * A 64-bit unsigned count that may exceed 2^53, as a decimal string.
 */
export type Wide = string;
export type TimelineAttemptState =
  "running" | "waiting" | "pending" | "passed" | "passed_on_repeat" | "failed" | "timed_out" | "stopped";
export type TimelineVerificationResult = "pass" | "fail" | "timeout" | "unready" | "pending" | "incomplete";
/**
 * Where the reference pace came from.
 */
export type PaceReference = {
  /**
   * A 64-bit unsigned count that may exceed 2^53, as a decimal string.
   */
  cap_eqv: string;
  /**
   * A 64-bit unsigned count that may exceed 2^53, as a decimal string.
   */
  daily_eqv: string;
  /**
   * `max(cap - today, 0)` per minute until `reset_ms`.
   */
  eqv_per_minute: number;
  /**
   * A 64-bit unsigned count that may exceed 2^53, as a decimal string.
   */
  reserve_eqv: string;
  type: "configured";
};
/**
 * Only a completed full check can publish a pass.
 */
export type BatchCheckState =
  | {
      type: "queued";
    }
  | {
      type: "in_progress";
    }
  | {
      type: "passed";
    }
  | {
      type: "failed";
    }
  | {
      type: "interrupted";
    };
/**
 * The selected or observed profile of a run. Null dimensions are unavailable.
 */
export type DeliveryProfile =
  | {
      effort?: string | null;
      model?: string | null;
      preset?: string | null;
      provider?: string | null;
      type: "run";
    }
  | {
      type: "mixed";
    };
export type CleanupKind = "worktree" | "verdict_checkout" | "quarantined_directory" | "git_admin" | "directory";
export type CleanupReason =
  | "clean_merged"
  | "stale_admin"
  | "empty_quarantine"
  | "active"
  | "retained"
  | "leased"
  | "dirty"
  | "unmerged"
  | "outside_root"
  | "unresolved";
/**
 * The outcome for the one selected artifact.
 */
export type CleanupApplyOutcome =
  | {
      /**
       * Whether the ledger also recorded the completed removal.
       */
      recorded: boolean;
      type: "removed";
    }
  | {
      reason: CleanupRefusal;
      type: "refused";
    };
export type CleanupRefusal =
  | {
      type: "confirmation_required";
    }
  | {
      type: "candidate_changed";
    }
  | {
      reason: CleanupReason;
      type: "protected";
    }
  | {
      type: "unsupported_platform";
    }
  | {
      type: "unavailable";
    };
/**
 * Allowlisted failure categories from local setup, polling or response attempts.
 */
export type TelegramHealthError =
  "startup" | "channel_unavailable" | "inbox" | "conflict" | "rate_limited" | "rejected" | "unavailable";
/**
 * Current lifecycle of the Telegram command worker.
 */
export type TelegramWorkerState = "disabled" | "unavailable" | "starting" | "backoff" | "healthy";
/**
 * A locally known reason a routable notice would have to wait.
 */
export type NotificationDeliveryHold = "paused" | "pending_mark" | "service_backoff" | "minimum_gap";
/**
 * Admission of a new event and presence of the credential used to deliver it.
 * Eligible routes match and have a credential. Routes missing a credential still match.
 * Successful delivery depends on the destination and current delivery conditions.
 */
export type NotificationRouteState = "eligible" | "not_subscribed" | "repo_opted_out" | "missing_credential";
/**
 * Delivery state recorded on an individual outbox entry.
 */
export type NotificationHistoryOutcome = "pending" | "sent" | "suppressed";
/**
 * A validated reference to the card or exact Git object named by the event.
 */
export type NotificationHistoryReference =
  | {
      card: Wide;
      type: "card";
    }
  | {
      sha: string;
      type: "commit";
    };
export type RepoSettingsLanding =
  | {
      type: "local";
    }
  | {
      type: "merge";
    }
  | {
      type: "pr";
    };
export type RepoSettingsReload =
  | {
      type: "effective";
    }
  | {
      type: "pending";
    }
  | {
      type: "refused";
    }
  | {
      type: "superseded";
    };
export type RepoSettingEdit5 =
  | {
      type: "set";
      value: boolean;
    }
  | {
      type: "inherit";
    };
export type RepoSettingEdit4 =
  | {
      type: "set";
      value: Wide;
    }
  | {
      type: "inherit";
    };
export type RepoSettingEdit =
  | {
      type: "set";
      value: string;
    }
  | {
      type: "inherit";
    };
export type RepoSettingEdit2 =
  | {
      type: "set";
      value: string[];
    }
  | {
      type: "inherit";
    };
export type RepoSettingEdit3 =
  | {
      type: "set";
      value: number;
    }
  | {
      type: "inherit";
    };
/**
 * Columns that admit guarded reordering.
 */
export type CardRankColumn = "Backlog" | "Ready";
/**
 * Placement relative to the anchor.
 */
export type CardRankPosition = "before" | "after";

export interface BoardRpc {
  hello: {
    params: HelloParams;
    result: HelloResult;
  };
  "card.list": {
    params: CardListParams;
    result: CardList;
  };
  "card.page": {
    params: CardPageParams;
    result: CardPage;
  };
  "card.show": {
    params: CardShowParams;
    result: CardDetail;
  };
  "card.blocker_chain": {
    params: CardSummaryParams;
    result: CardBlockerChain;
  };
  "card.ready_preview": {
    params: CardReadyPreviewParams;
    result: CardReadyPreview;
  };
  "card.attempt_timeline": {
    params: AttemptTimelineParams;
    result: AttemptTimeline;
  };
  "tokens.by_model": {
    params: TokensParams;
    result: TokensByModel;
  };
  "tokens.usage": {
    params: UsageParams;
    result: UsageReport;
  };
  "tokens.pace": {
    params: PaceParams;
    result: Pace;
  };
  "status.overview": {
    params: {
      identity: string;
      progress_repo?: string;
    };
    result: Overview;
  };
  "reflect.get": {
    params: ReportParams;
    result: Reflect;
  };
  "cleanup.inventory": {
    params: CleanupParams;
    result: CleanupInventory;
  };
  "cleanup.apply": {
    params: CleanupApplyParams;
    result: CleanupApplyOutcome;
  };
  "notify.channel.status": {
    params: IdentityParams;
    result: NotifyStatus;
  };
  "notify.telegram.health": {
    params: IdentityParams;
    result: TelegramHealth;
  };
  "notify.routing.preview": {
    params: NotificationRoutingParams;
    result: NotificationRoutingPreview;
  };
  "notify.history": {
    params: NotificationHistoryParams;
    result: NotificationHistory;
  };
  "repo.settings.get": {
    params: RepoSettingsParams;
    result: RepoSettingsView;
  };
  "repo.settings.preview": {
    params: RepoSettingsEditParams;
    result: RepoSettingsPreview;
  };
  "repo.settings.apply": {
    params: RepoSettingsEditParams;
    result: RepoSettingsApplied;
  };
  "progress.pause": {
    params: RepoPauseParams;
    result: RepoPauseState;
  };
  "progress.resume": {
    params: RepoPauseParams;
    result: RepoPauseState;
  };
  "identity.model_default.get": {
    params: IdentityModelDefaultParams;
    result: IdentityModelDefaultView;
  };
  "identity.model_default.preview": {
    params: IdentityModelDefaultEditParams;
    result: IdentityModelDefaultPreview;
  };
  "identity.model_default.apply": {
    params: IdentityModelDefaultEditParams;
    result: IdentityModelDefaultApplied;
  };
  "card.new": {
    params: {
      identity: string;
      /**
       * A configured repository of this identity. Omit it to create an inbox card.
       */
      repo?: string | null;
      title: string;
      body: string;
      request_key?: string;
    };
    result: CardPlacement;
  };
  "card.edit": {
    params: {
      identity: string;
      card: number;
      title?: string | null;
      body?: string | null;
    };
    result: CardEdited;
  };
  "card.move": {
    params: {
      identity: string;
      card: number;
      column: "Backlog" | "Ready";
    };
    result: CardPlacement;
  };
  "card.rank": {
    params: {
      identity: string;
      card: number;
      guard: CardRankGuard;
    };
    result: CardChanged;
  };
  "card.place": {
    params: {
      identity: string;
      card: number;
      source: CardPlaceSource;
      source_guard: string;
      column: CardRankColumn;
      target: CardPlaceTarget;
      /**
       * The scoped Ready preview guard. Browser placements into Ready require it.
       */
      ready_preview_guard?: string | null;
    };
    result: CardPlacement;
  };
  "card.archive": {
    params: {
      identity: string;
      card: number;
      archived: boolean;
      guard: string;
    };
    result: CardChanged;
  };
}
/**
 * Params of `hello`: none yet.
 */
export interface HelloParams {}
/**
 * Result of `hello`.
 */
export interface HelloResult {
  /**
   * The API version of the daemon (`bosun_api::API_VERSION`).
   */
  api_version: number;
  /**
   * The daemon's package version.
   */
  daemon_version: string;
  /**
   * The daemon's process id.
   */
  pid: number;
}
/**
 * Params of `card.list`.
 */
export interface CardListParams {
  /**
   * List archived cards when true, visible cards otherwise.
   */
  archived?: boolean;
  /**
   * Filter by the column's name on the board. Omit it for every column.
   */
  column?: string | null;
  identity: string;
  /**
   * Filter by an issue URL or `owner/repo#number` on the identity's host.
   */
  issue?: string | null;
  /**
   * Filter by repository name. Omit it for all repositories and the inbox.
   */
  repo?: string | null;
}
/**
 * One row of `card.list`. Results are ordered by column, then rank.
 */
export interface CardListRow {
  card: number;
  column: string;
  /**
   * The linked issue's URL.
   */
  issue?: string | null;
  labels: string[];
  rank: number;
  /**
   * Absent for an inbox card.
   */
  repo?: string | null;
  title: string;
}
/**
 * Params of `card.page`. Start without a cursor and continue with the returned cursor
 * and the same filters and limit. An invalid or incompatible cursor returns `INVALID_PARAMS`.
 * A membership or order change anywhere on the identity's board returns `BOARD_PAGE_CHANGED`.
 * Discard earlier pages and start again in this case. Cursors expire on daemon restart.
 */
export interface CardPageParams {
  /**
   * Select archived cards when true, visible cards otherwise.
   */
  archived?: boolean;
  /**
   * The column's name on the board. Omit to search across all columns.
   */
  column?: string | null;
  /**
   * Opaque continuation of the same query. Omit for the first page.
   */
  cursor?: string | null;
  identity: string;
  /**
   * Include the identity's card repository names on the first page, independent of filters.
   */
  include_repositories?: boolean;
  /**
   * An exact, case-sensitive card label. Omit to include cards with any labels.
   */
  label?: string | null;
  /**
   * Rows per page, from 1 to 100. Defaults to 50.
   */
  limit?: number;
  /**
   * Filter by repository name. Omit for all repositories and the inbox.
   */
  repo?: string | null;
  /**
   * An exact ID (for example C-12 or 12), or a case-insensitive title substring.
   */
  search?: string | null;
}
/**
 * Result of `card.page`. Active cards come first by rank then ID, ascending. Done
 * follows by completion time then ID, descending. Done cards with unknown times
 * follow dated completions, ordered by descending ID.
 */
export interface CardPage {
  /**
   * Omitted on the last page.
   */
  next_cursor?: string | null;
  /**
   * Repository names across visible and archived cards. Only returned when requested.
   */
  repositories?: string[] | null;
  rows: CardPageRow[];
  /**
   * Number of cards matching the filters, including those before this page.
   */
  total: number;
}
/**
 * A lightweight row from `card.page`.
 */
export interface CardPageRow {
  /**
   * UTC milliseconds when the card was archived, absent for visible cards.
   */
  archived_ms?: number | null;
  card: number;
  column: string;
  /**
   * UTC milliseconds of the transition into Done. Null on an active card or when
   * a Done card has no recorded completion, such as a legacy import.
   */
  completed_ms?: number | null;
  /**
   * The linked issue's URL.
   */
  issue?: string | null;
  labels: string[];
  rank: number;
  /**
   * Absent for an inbox card.
   */
  repo?: string | null;
  title: string;
}
/**
 * Params of `card.show`.
 */
export interface CardShowParams {
  card: number;
  identity: string;
}
/**
 * Result of `card.show`.
 */
export interface CardDetail {
  archived_ms?: number | null;
  /**
   * The card numbers named by the contract's `blocked-by`. Empty on a parse error.
   */
  blocked_by: number[];
  body: string;
  card: number;
  closed_ms?: number | null;
  column: string;
  created_ms: number;
  /**
   * Keyed comments written by the daemon.
   */
  daemon_comments: CardDaemonComment[];
  /**
   * Changes to the card, oldest first.
   */
  history: CardHistoryEntry[];
  /**
   * The linked issue's URL.
   */
  issue?: string | null;
  /**
   * `<repo>#<card>`, absent for an inbox card.
   */
  item?: string | null;
  /**
   * Unkeyed comments, oldest first.
   */
  journal: CardJournalEntry[];
  labels: string[];
  link?: CardLinkDetail | null;
  /**
   * The old `<repo>#<number>` of a card imported with renumbering.
   */
  migrated_from?: string | null;
  note?: string | null;
  origin: string;
  origin_key?: string | null;
  /**
   * Opaque observation of this card for `card.place` and guarded `card.archive`.
   */
  placement_guard?: string | null;
  rank: number;
  /**
   * Absent for an inbox card.
   */
  repo?: string | null;
  revision: number;
  /**
   * Current attempt and latest verdict, when an item has been recorded.
   */
  run?: CardRunSummary | null;
  /**
   * The item's recorded state, if it has one.
   */
  state?: string | null;
  title: string;
  updated_ms: number;
}
/**
 * A keyed comment such as the sticky report.
 */
export interface CardDaemonComment {
  body: string;
  key: string;
}
/**
 * One entry in the card's history.
 */
export interface CardHistoryEntry {
  actor: string;
  at_ms: number;
  detail_json: string;
  id: number;
  kind: string;
}
/**
 * One entry in the card's journal.
 */
export interface CardJournalEntry {
  author: string;
  body: string;
  created_ms: number;
  id: number;
  updated_ms: number;
}
/**
 * The linked issue's metadata, with provenance counts for the retained comments.
 */
export interface CardLinkDetail {
  body_off_allowlist: boolean;
  comments_cut: number;
  comments_off_allowlist: number;
  fetched_ms: number;
  issue: string;
  role: CardLinkRole;
  state: string;
  title: string;
  updated_at: string;
}
/**
 * Compact execution status for a card.
 */
export interface CardRunSummary {
  attempt: number;
  last_verdict?: CardVerdictSummary | null;
  needs_you_reason?: string | null;
}
/**
 * The most recent verdict for an item across its attempts.
 */
export interface CardVerdictSummary {
  attempt: number;
  /**
   * "running" until the verdict has a result.
   */
  result: string;
}
/**
 * Exact card read params for `card.summary` and `card.blocker_chain`.
 */
export interface CardSummaryParams {
  card: number;
  identity: string;
  /**
   * When supplied, the exact card must belong to this repository.
   */
  repo?: string | null;
}
/**
 * Result of `card.blocker_chain`. Lists follow contract order and omit the selected card.
 */
export interface CardBlockerChain {
  blockers: CardBlockerNode[];
  card: number;
  identity: string;
  repo?: string | null;
  /**
   * More references exist beyond the depth or row limit.
   */
  truncated: boolean;
}
/**
 * One dependency reference in the selected card's repository.
 */
export interface CardBlockerNode {
  /**
   * Dependencies of a first-visited, non-archived local card.
   */
  blockers: CardBlockerNode[];
  card: number;
  revisit?: CardBlockerRevisit | null;
  status: CardBlockerStatus;
  /**
   * Visible details for cards on this board, including archived cards.
   */
  target?: CardBlockerTarget | null;
}
/**
 * Compact details for a dependency on the selected card's board.
 */
export interface CardBlockerTarget {
  column: string;
  title: string;
  /**
   * The observed wait at the time of the read, when available for this card.
   */
  wait?: ReadyWaitReason | null;
}
/**
 * Params of `card.ready_preview`. Use the same observations for the preview and the place.
 */
export interface CardReadyPreviewParams {
  card: number;
  identity: string;
  source: CardPlaceSource;
  source_guard: string;
  target: CardPlaceTarget;
}
/**
 * Configured admission for one observed placement into Ready.
 */
export interface CardReadyPreview {
  card: number;
  effort?: string | null;
  findings: LintFinding[];
  guard: string;
  model?: string | null;
  preset?: string | null;
  provider?: string | null;
  /**
   * Some findings or dependencies fell outside the preview's limits.
   */
  reasons_truncated: boolean;
  repo: string;
  title: string;
  token_eqv?: Wide | null;
  unresolved_dependencies: number[];
  wall_seconds?: Wide | null;
}
/**
 * One lint finding.
 */
export interface LintFinding {
  message: string;
  /**
   * `error` or `warning`.
   */
  severity: string;
}
export interface AttemptTimelineParams {
  card: number;
  identity: string;
  repo: string;
}
export interface AttemptTimeline {
  /**
   * Up to 20 attempts, newest first.
   */
  attempts: AttemptTimelineEntry[];
  card: number;
  identity: string;
  older_attempts: boolean;
  repo: string;
}
export interface AttemptTimelineEntry {
  attempt: number;
  older_verifications: boolean;
  /**
   * Recorded outermost parked time, when available.
   */
  parked_ms?: number | null;
  /**
   * Completed lease waits observed during the attempt. This can overlap the other timings.
   */
  resource_wait_ms?: number | null;
  /**
   * Recorded outermost session time, when available.
   */
  session_ms?: number | null;
  started_ms: number;
  state: TimelineAttemptState;
  /**
   * Recorded outermost short verification time across all runs, when available.
   */
  verdict_ms?: number | null;
  /**
   * The latest 10 recorded verification runs, in run order.
   */
  verifications: TimelineVerification[];
}
export interface TimelineVerification {
  duration_ms?: number | null;
  result: TimelineVerificationResult;
  run: number;
}
/**
 * Params of `tokens.*`: an identity and a half-open time range of message timestamps.
 */
export interface TokensParams {
  /**
   * Messages at or after this time; unbounded when absent.
   */
  from_ms?: number | null;
  identity: string;
  /**
   * Messages before this time; unbounded when absent.
   */
  to_ms?: number | null;
}
/**
 * Result of `tokens.by_model`. Rows are sorted by model.
 */
export interface TokensByModel {
  /**
   * A second breakdown of the same messages, sorted by provider, then model.
   * Absent on daemons that only provide the model totals.
   */
  provider_rows?: ProviderModelRow[] | null;
  rows: ModelRow[];
  summary: TokensSummary;
  /**
   * The identity's configured transcript ingests, including providers without a row in the range.
   */
  transcript_providers?: string[];
}
/**
 * Local transcript usage for one model of one provider.
 */
export interface ProviderModelRow {
  model: string;
  provider: string;
  sums: TokenSums;
}
/**
 * Sums over a set of messages. Raw token counts are exact whatever the prices; the cost and
 * eqv cover the priced messages only.
 */
export interface TokenSums {
  /**
   * Input read from the cache.
   */
  cache_read: number;
  /**
   * Input written to the 1-hour cache.
   */
  cache_write_1h: number;
  /**
   * Input written to the 5-minute cache.
   */
  cache_write_5m: number;
  /**
   * The cost of the priced messages, each at the price valid at its time.
   */
  cost: string;
  /**
   * `cost` in input-equivalent tokens of the reference model, rounded for display.
   */
  eqv: number;
  /**
   * Uncached input.
   */
  input: number;
  /**
   * API messages (distinct message ids), not transcript records.
   */
  messages: number;
  output: number;
  /**
   * Messages of a model with no price at their time: in the token counts, not in the cost.
   */
  unpriced_messages: number;
}
/**
 * One model of `tokens.by_model`.
 */
export interface ModelRow {
  /**
   * The model id as transcripts name it.
   */
  model: string;
  sums: TokenSums;
}
/**
 * What every `tokens.*` result holds besides its rows.
 */
export interface TokensSummary {
  /**
   * The range asked for.
   */
  from_ms?: number | null;
  identity: string;
  /**
   * The model every eqv is measured against.
   */
  reference_model: string;
  to_ms?: number | null;
  total: TokenSums1;
  /**
   * Models with no price at the time of some of their messages, by name.
   */
  unpriced: UnpricedModel[];
}
/**
 * Sums over a set of messages. Raw token counts are exact whatever the prices; the cost and
 * eqv cover the priced messages only.
 */
export interface TokenSums1 {
  /**
   * Input read from the cache.
   */
  cache_read: number;
  /**
   * Input written to the 1-hour cache.
   */
  cache_write_1h: number;
  /**
   * Input written to the 5-minute cache.
   */
  cache_write_5m: number;
  /**
   * The cost of the priced messages, each at the price valid at its time.
   */
  cost: string;
  /**
   * `cost` in input-equivalent tokens of the reference model, rounded for display.
   */
  eqv: number;
  /**
   * Uncached input.
   */
  input: number;
  /**
   * API messages (distinct message ids), not transcript records.
   */
  messages: number;
  output: number;
  /**
   * Messages of a model with no price at their time: in the token counts, not in the cost.
   */
  unpriced_messages: number;
}
/**
 * A model with no price at the time of some messages.
 */
export interface UnpricedModel {
  messages: number;
  model: string;
}
/**
 * A bounded transcript range, optionally scoped to a configured repository and a provider.
 */
export interface UsageParams {
  /**
   * Messages at or after this time. The previous period of the per-commit trend is the
   * range of the same length that ends here.
   */
  from_ms: number;
  identity: string;
  provider?: string | null;
  /**
   * A repository's name in the configuration: the sections of the range and repository
   * scope count its messages and commits only.
   */
  repo?: string | null;
  /**
   * Messages before this time. Must be after `from_ms`.
   */
  to_ms: number;
}
/**
 * Transcript totals and trend bins from the same messages and price snapshot.
 */
export interface UsageReport {
  /**
   * Ordered half-open UTC bins, including empty bins.
   */
  buckets: UsageBucket[];
  provider?: string | null;
  /**
   * A second breakdown of the same messages, sorted by provider, then model.
   * Absent on daemons that only provide the model totals.
   */
  provider_rows?: ProviderModelRow[] | null;
  repo?: string | null;
  /**
   * All configured repositories of the served identity, including ones with no usage.
   */
  repositories: string[];
  rows: ModelRow[];
  summary: TokensSummary;
  /**
   * The identity's configured transcript ingests, including providers without a row in the range.
   */
  transcript_providers?: string[];
}
/**
 * Token sums of the recorded messages in one half-open interval.
 */
export interface UsageBucket {
  from_ms: number;
  sums: TokenSums;
  to_ms: number;
}
/**
 * Params of `tokens.pace`.
 */
export interface PaceParams {
  identity: string;
}
/**
 * Result of `tokens.pace`. Every eqv is of the identity's messages only (#2).
 */
export interface Pace {
  /**
   * The width of each of [`Pace::buckets`].
   */
  bucket_ms: number;
  /**
   * Eqv per half-open bucket, oldest first; the last bucket includes `now_ms`.
   */
  buckets: number[];
  /**
   * The last local midnight: where today's odometer starts.
   */
  day_start_ms: number;
  identity: string;
  /**
   * The daemon's clock when it answered.
   */
  now_ms: number;
  /**
   * The pace the speed is measured against; absent when none is configured.
   */
  reference?: PaceReference | null;
  /**
   * The model every eqv is measured against.
   */
  reference_model: string;
  /**
   * The next local midnight: when the daily cap resets.
   */
  reset_ms: number;
  /**
   * Eqv since `run_start_ms`.
   */
  run_eqv: number;
  /**
   * When the daemon started: where this run's odometer starts.
   */
  run_start_ms: number;
  /**
   * Eqv since `day_start_ms`.
   */
  today_eqv: number;
}
/**
 * Result of `status.overview`.
 */
export interface Overview {
  /**
   * The identity's accounts (one per provider) with a known limit window, a limit hold in
   * force, or a reserve (#10); absent when none. Only this identity's own accounts (#2).
   */
  accounts?: AccountLimit[];
  daemon_version: string;
  /**
   * The daily cap parks the identity's queue until this time (local midnight).
   */
  daily_cap_until_ms?: number | null;
  events: StreamStatus;
  identity: string;
  /**
   * The kill switch is thrown (daemon-wide).
   */
  killed: boolean;
  /**
   * The daemon's clock when it answered: the `since_ms` of each item is against it.
   */
  now_ms: number;
  /**
   * Every repository of the identity is paused by hand.
   */
  paused: boolean;
  /**
   * Each repository of the identity, by name.
   */
  repos: RepoOverview[];
  /**
   * The identity's session slots (#10): how many items of its repositories may be in
   * flight at once and how many are. Absent before any loop of the identity runs.
   */
  sessions?: SessionSlots | null;
  /**
   * When the daemon started.
   */
  started_ms: number;
  progress?: ProgressObservation;
}
/**
 * An account of the identity (one provider) with a limit window, a limit hold, or a reserve.
 */
export interface AccountLimit {
  /**
   * The window limit holds every repository of the identity that runs this provider until
   * this time; absent when it holds nothing.
   */
  held_until_ms?: number | null;
  /**
   * The runner's provider, such as `claude` or `codex`.
   */
  provider: string;
  /**
   * The account's reserve (#10), when the identity configures one: the share of its window
   * runs leave for interactive work; absent without a reserve.
   */
  reserve?: ReserveView | null;
  /**
   * Its windows seen at their limit that reset after `now_ms`, by reset, then kind.
   */
  windows?: LimitWindowView[];
}
/**
 * The reserve of an account (#10): runs stop once every session of the account has used the
 * window's size less the share.
 */
export interface ReserveView {
  /**
   * The reserve holds every repository of the identity that runs this provider.
   */
  held: boolean;
  /**
   * The kind of the window the figure is of (`five_hour`, `seven_day`, or e.g. `300m`);
   * absent while no window is known.
   */
  kind?: string | null;
  /**
   * What runs may reach: the size less the share; 0 while the size is not learned.
   */
  limit_eqv: string;
  /**
   * The current figure for a window whose used share Codex reported.
   */
  reported?: ReportedReserve | null;
  /**
   * The share of the window, in percent, that runs may not consume, as configured.
   */
  share_pct: number;
  /**
   * The window's size in eqv, learned by bosun from the spend between a window's start and
   * the provider's refusal; present once learned for Claude.
   */
  size_eqv?: Wide | null;
  /**
   * A 64-bit unsigned count that may exceed 2^53, as a decimal string.
   */
  used_eqv: string;
}
/**
 * A reserve figure based on the provider's reported used share.
 */
export interface ReportedReserve {
  /**
   * The percentage of the window that runs may use.
   */
  limit_pct: number;
  /**
   * The time of the rollout line that reported the used share.
   */
  observed_ms: number;
  /**
   * The time at which the window resets, if reported.
   */
  reset_ms?: number | null;
  /**
   * The used share in percent, to two decimal places.
   */
  used_pct: number;
  /**
   * The length of the window, in minutes.
   */
  window_minutes: number;
}
/**
 * A provider window seen at its limit (#10).
 */
export interface LimitWindowView {
  /**
   * The window's kind as stored: `five_hour`, `seven_day`, `other`.
   */
  kind: string;
  /**
   * When the window resets.
   */
  reset_ms: number;
  /**
   * `reported` (parsed from the provider's output) or `inferred`.
   */
  source: string;
  /**
   * When bosun first saw the window at its limit (the provider reports only the reset).
   */
  start_ms: number;
}
/**
 * The identity's event stream: a client that subscribes with this epoch and
 * `from_seq = head + 1` misses nothing published after this answer.
 */
export interface StreamStatus {
  /**
   * The daemon's epoch (#69).
   */
  epoch: string;
  /**
   * The sequence of the last event published; 0 before the first.
   */
  head: number;
  /**
   * Subscribers connected now.
   */
  subscribers: number;
}
/**
 * One repository of the Overview.
 */
export interface RepoOverview {
  /**
   * The item in flight (claimed, running, parked, verifying or landing), if any.
   */
  current?: CurrentItem | null;
  /**
   * The hold in force on the repository, strongest first: `kill`, `pause`, `limit`,
   * `reserve`, `daily_cap`; absent when none.
   */
  hold?: string | null;
  /**
   * The last verdict run that finished in the repository: of the item in flight, else of
   * the item updated last.
   */
  last_verdict?: LastVerdict | null;
  /**
   * Its checkout as configured.
   */
  path: string;
  /**
   * `repo.<name>.priority` (#9, #10): higher claims first among the identity's
   * repositories; ties by name. Default 0.
   */
  priority?: number;
  /**
   * Its queue's kind: `local_file`, `projects_v2`, `board`, or `none` when it has no queue.
   */
  queue: string;
  /**
   * Where its queue is, as the daemon read it at start: the local file's path as
   * configured, or `<owner>/<number>` of a Projects v2 board. The identity's own board
   * has no source. `bosun doctor` compares it with the configuration (#186).
   */
  queue_source?: string | null;
  /**
   * Its name in the configuration.
   */
  repo: string;
  /**
   * Its session slot (#10): `held` while its loop holds one, `waiting` while it would
   * claim but a slot is not granted; absent otherwise.
   */
  slot?: string | null;
  /**
   * `working` while an item of the repository is in flight, else `idle`.
   */
  state: string;
  /**
   * Paused by the fast-death breaker (#7): why, until `bosun resume`. Absent when not
   * tripped; a daemon restart lifts it.
   */
  tripped?: string | null;
  /**
   * The Ready cards that wait on an open blocker (#5) or a failing resource probe (#205),
   * as the loop's last plan left them: the blocked ones in board order, then the ones that
   * wait on a probe, in board order. Absent when none waits.
   */
  waiting?: WaitingCard[];
}
/**
 * The item a repository is working on.
 */
export interface CurrentItem {
  /**
   * The current attempt; 0 before the first.
   */
  attempt: number;
  /**
   * The park reason, for `parked`.
   */
  detail?: string | null;
  item: string;
  /**
   * When it entered its state: the time in state is `now_ms - since_ms`.
   */
  since_ms: number;
  /**
   * Its state (`claimed`, `running`, `parked`, `verifying`, `landing`).
   */
  state: string;
  /**
   * While its lease request is not granted: the full resource instances it waits for, each
   * with its holders (another identity's holder is `busy`, see [`crate::lease`]). Absent
   * when it waits for nothing.
   */
  waiting?: WaitingFor[];
}
/**
 * A full resource instance an item's request waits for, in `status.overview` and `item.get`.
 */
export interface WaitingFor {
  /**
   * Its holders, as in [`ResourceView::holders`].
   */
  holders: string[];
  /**
   * `watched` or `quarantined` when the instance is (#206), or `hot` for a device held for
   * its heat (#11 B): it counts as full.
   */
  quarantine?: string | null;
  /**
   * The instance, as in [`ResourceView::name`].
   */
  resource: string;
}
/**
 * A verdict run that finished.
 */
export interface LastVerdict {
  attempt: number;
  ended_ms: number;
  item: string;
  /**
   * `pass`, `fail` or `timeout`.
   */
  result: string;
  run: number;
}
/**
 * A Ready card that is not claimed because a blocker of it is open (#5) or a resource it
 * would lease fails its probe (#205).
 */
export interface WaitingCard {
  /**
   * Its open blockers, in its `blocked-by` order; empty when it waits only on a probe.
   */
  blockers: OpenBlocker[];
  /**
   * The waiting card's item id, `<repo>#<card>`.
   */
  item: string;
  /**
   * The resources it would lease whose probe fails, as its own identity probed them.
   * Absent when it waits on no probe.
   */
  unhealthy?: UnhealthyResource[];
}
/**
 * An open `blocked-by` blocker of a waiting card.
 */
export interface OpenBlocker {
  /**
   * The blocker's item id, `<repo>#<card>`.
   */
  item: string;
  /**
   * Its state in the store (`needs_you`, `running`, ...); absent when the store has none.
   */
  state?: string | null;
}
/**
 * A resource instance whose probe fails, as one identity probed it (#205): another
 * identity's result is never shown (#2).
 */
export interface UnhealthyResource {
  /**
   * What the last failing probe said.
   */
  detail: string;
  /**
   * The instance the identity leases: `<name>`, `<name>/<identity>` or `<name>/<repo>`.
   */
  resource: string;
  /**
   * When the first probe of its failing streak ended.
   */
  since_ms: number;
}
/**
 * An identity's session slots (#9, #10): the strict repository priority's limit.
 */
export interface SessionSlots {
  /**
   * The slots held now: items of the identity in flight. It can exceed `limit` after a
   * restart under a lowered limit, until enough of them have left their loops.
   */
  held: number;
  /**
   * `identity.<name>.sessions`, as the identity's loops last reported it.
   */
  limit: number;
}
export interface ProgressObservation {
  repo: string;
  model?: string | null;
  next_ready?: number | null;
  ready_wait?: ReadyWait;
  queue_control?: RepoPauseState;
  batch_verification?: ProgressBatchVerification;
  /**
   * The selected repository's completed verdict runs, newest first.
   *
   * @maxItems 5
   */
  recent_verifications?:
    | []
    | [RecentVerification]
    | [RecentVerification, RecentVerification]
    | [RecentVerification, RecentVerification, RecentVerification]
    | [RecentVerification, RecentVerification, RecentVerification, RecentVerification]
    | [RecentVerification, RecentVerification, RecentVerification, RecentVerification, RecentVerification];
}
/**
 * Ready work observed by the selected repository's scheduler.
 */
export interface ReadyWait {
  reason:
    | "manual_pause"
    | "hold"
    | "active"
    | "slot"
    | "dependencies"
    | "next_tick"
    | "no_candidate"
    | "stale"
    | "unavailable";
  candidate: number | null;
  /**
   * Up to 20 dependency-blocked card numbers, in board order.
   */
  dependencies: number[];
  /**
   * Remaining freshness of a completed poll when the daemon answered.
   */
  valid_for_ms: number | null;
}
/**
 * The confirmed pause and admission state of the selected repository.
 */
export interface RepoPauseState {
  /**
   * The effective admission hold, including interactive pauses and breaker trips.
   */
  hold?: string | null;
  identity: string;
  /**
   * An independent operator pause of the identity.
   */
  identity_paused: boolean;
  /**
   * The repository's own durable operator pause.
   */
  paused: boolean;
  repo: string;
}
/**
 * Full post-batch verification for the selected repository.
 */
export interface ProgressBatchVerification {
  /**
   * Whether the daemon has a recipe configured.
   */
  enabled: boolean;
  /**
   * Last observed local landing tip, or null when unavailable.
   */
  current_commit: string | null;
  /**
   * The attempt for the exact current commit, if any.
   */
  check: BatchCheckView | null;
  last_attempt: BatchCheckView | null;
  last_successful_commit: string | null;
}
/**
 * One full post-batch check attempt with its lifecycle and timestamps.
 */
export interface BatchCheckView {
  commit: string;
  /**
   * Bounded diagnostic from the check's outcome.
   */
  diagnostic?: string | null;
  ended_ms?: number | null;
  queued_ms: number;
  started_ms?: number | null;
  state: BatchCheckState;
}
/**
 * One completed verdict run, with the stored result and measured duration when available.
 */
export interface RecentVerification {
  item: string;
  attempt: number;
  run: number;
  result: "pass" | "fail" | "timeout" | "unready";
  ended_ms: number;
  duration_ms: number | null;
}
/**
 * Params of `report.exact`: an identity, a half-open time range and an optional repository.
 */
export interface ReportParams {
  /**
   * Messages at or after this time. The previous period of the per-commit trend is the
   * range of the same length that ends here.
   */
  from_ms: number;
  identity: string;
  /**
   * A repository's name in the configuration: the sections of the range and repository
   * scope count its messages and commits only.
   */
  repo?: string | null;
  /**
   * Messages before this time. Must be after `from_ms`.
   */
  to_ms: number;
}
/**
 * Result of `reflect.get` ([`crate::ReportParams`]). Attempts are selected by start time.
 */
export interface Reflect {
  /**
   * Delivery metrics for the first-verdict and verified completion cohorts.
   */
  delivery?: ReflectDelivery | null;
  /**
   * Delivery cohorts partitioned by UTC time, including empty bins.
   */
  delivery_buckets?: DeliveryBucket[] | null;
  /**
   * Delivery metrics by repository and recorded execution profile within this identity.
   */
  delivery_groups?: ReflectDeliveryGroup[];
  from_ms: number;
  /**
   * By repository path key, then provider.
   */
  groups: ReflectGroup[];
  identity: string;
  /**
   * The repository asked for; `null` for every repository of the identity.
   */
  repo?: RepoRef | null;
  to_ms: number;
  repositories: string[];
}
/**
 * Per-card delivery metrics in the selected half-open range.
 *
 * Cost per acceptance item uses one sample per item's last successful Done transition
 * (`pass` or `flaky`) in the half-open range. The denominator is the top-level Acceptance
 * count of the attempt's snapshot. The numerator bills the recorded main and sub-agent messages
 * through the completion timestamp, at each message's model rates and then in input-equivalent
 * tokens of the price table's reference model. Only tracked run sessions of that attempt and
 * earlier attempts that ended by completion are eligible, including retries. A provider and
 * transcript ID pair is billed once per card, including on resume. Heat groups all of a card's
 * cost under the accepted attempt's last spawn provider and the card's repository.
 *
 * A missing snapshot, a zero count, a run without a main usage message by completion, a source
 * file with unread bytes or parser-reported unbilled usage, or an unpriced message leaves out
 * the card's sample. Reports give the number of measured cards and display an absent median as
 * unavailable. Heat returns no row for a group without a measurement.
 */
export interface ReflectDelivery {
  agent_ms: DeliverySample;
  checks_ms: DeliverySample;
  completed: number;
  eqv_per_acceptance_item?: DeliverySample1;
  eqv_per_completed_card?: DeliveryCost;
  first_verdicts?: FirstVerdicts;
  queue_ms: DeliverySample;
  retried: number;
  tokens: DeliverySample;
}
/**
 * The median over the completions with recorded values, with its sample count.
 */
export interface DeliverySample {
  median?: number | null;
  samples: number;
}
/**
 * The median over the completions with recorded values, with its sample count.
 */
export interface DeliverySample1 {
  median?: number | null;
  samples: number;
}
/**
 * Whole input-equivalent tokens billed through verified Done, using the price table's
 * reference model. The same transcript and pricing coverage rules apply as for cost per
 * acceptance item. Cards can be measured regardless of the accepted snapshot's checklist.
 */
export interface DeliveryCost {
  median?: number | null;
  samples: number;
  /**
   * Sum over the measured cards, unavailable when none were measured.
   */
  total?: number | null;
}
/**
 * One outcome per card whose earliest completed verdict ended in the range.
 */
export interface FirstVerdicts {
  /**
   * Cards whose first verdict exited successfully.
   */
  passed: number;
  total: number;
}
/**
 * Delivery metrics in one half-open interval.
 */
export interface DeliveryBucket {
  delivery: ReflectDelivery;
  from_ms: number;
  to_ms: number;
}
/**
 * The two delivery cohorts for one repository and profile.
 */
export interface ReflectDeliveryGroup {
  completed: number;
  eqv_per_completed_card: DeliveryCost1;
  first_verdicts: FirstVerdicts1;
  profile: DeliveryProfile;
  repo: RepoRef;
}
/**
 * Whole input-equivalent tokens billed through verified Done, using the price table's
 * reference model. The same transcript and pricing coverage rules apply as for cost per
 * acceptance item. Cards can be measured regardless of the accepted snapshot's checklist.
 */
export interface DeliveryCost1 {
  median?: number | null;
  samples: number;
  /**
   * Sum over the measured cards, unavailable when none were measured.
   */
  total?: number | null;
}
/**
 * One outcome per card whose earliest completed verdict ended in the range.
 */
export interface FirstVerdicts1 {
  /**
   * Cards whose first verdict exited successfully.
   */
  passed: number;
  total: number;
}
/**
 * A repository as configured.
 */
export interface RepoRef {
  /**
   * Its name in the configuration; `null` when the store knows a root the configuration no
   * longer names.
   */
  name?: string | null;
  /**
   * Its root as configured, or the store's key of it when the configuration no longer
   * names it.
   */
  path: string;
}
export interface ReflectGroup {
  repo: RepoRef;
  provider: string;
  /**
   * Distinct items with an attempt in this group.
   */
  items: number;
  attempts: number;
  /**
   * Attempts with a stored timing row.
   */
  timed_attempts: number;
  /**
   * Total time of the timed attempts, less their outermost parked time.
   */
  wall_ms: number;
  parked_ms: number;
  /**
   * Wall time outside every outermost step.
   */
  other_ms: number;
  /**
   * Descending by total time, then by step name and nesting.
   */
  steps: ReflectStep[];
  /**
   * `null` when the group's tool figures are unavailable.
   */
  session?: ReflectSession | null;
  /**
   * Why the group's tool figures are unavailable, if they are.
   */
  session_reason?: string | null;
  /**
   * `null` when none of the group's run sessions has a stored message.
   */
  tokens?: ReflectTokens | null;
  /**
   * Up to five timed attempts, longest wall time first, then by item and attempt.
   */
  slowest: ReflectAttempt[];
}
export interface ReflectStep {
  step: string;
  attempts: number;
  total_ms: number;
  median_ms: number;
  p90_ms: number;
}
export interface ReflectSession {
  /**
   * The union of tool call intervals per run session, bounded by `session_ms`.
   */
  tools_ms: number;
  /**
   * Session time outside the tool call intervals counted in `tools_ms`.
   */
  model_ms: number;
  /**
   * The union of subagent run intervals per session, measured separately from `tools_ms`
   * and bounded by `session_ms`. It can overlap other calls.
   */
  subagent_ms: number;
  /**
   * Calls whose result time is missing, or the total of the group's tool gaps when present.
   */
  untimed_calls: number;
}
export interface ReflectTokens {
  /**
   * The lower median over attempts with stored messages.
   */
  eqv_per_attempt_median: number;
}
/**
 * One timed attempt among the group's slowest.
 */
export interface ReflectAttempt {
  attempt: number;
  /**
   * `null` when none of this attempt's run sessions has a stored message.
   */
  eqv?: number | null;
  item: string;
  session_ms: number;
  verdict_ms: number;
  /**
   * Its total time less outermost parked time.
   */
  wall_ms: number;
}
/**
 * Params of `cleanup.inventory`.
 */
export interface CleanupParams {
  identity: string;
  /**
   * A configured repository name. With no name, inspect this identity's repositories.
   */
  repo?: string | null;
}
/**
 * Result of `cleanup.inventory`, ordered by repository and path.
 */
export interface CleanupInventory {
  /**
   * Whether this daemon supports applying eligible cleanup candidates.
   */
  apply_supported?: boolean;
  entries: CleanupEntry[];
  identity: string;
}
/**
 * One observed path and the inventory's assessment at the time of the read.
 */
export interface CleanupEntry {
  /**
   * Time since the recorded end or creation, or since the last modification when unrecorded.
   */
  age_ms?: number | null;
  /**
   * The last size recorded by Bosun, when known.
   */
  bytes?: number | null;
  /**
   * Selects this exact observation for `cleanup.apply`, when supported.
   */
  candidate_id?: string | null;
  kind: CleanupKind;
  path: string;
  protected: boolean;
  reason: CleanupReason;
  repo: string;
}
/**
 * Params of `cleanup.apply`. A missing confirmation defaults to refusal.
 */
export interface CleanupApplyParams {
  candidate_id: string;
  confirm?: boolean;
  identity: string;
  repo: string;
}
/**
 * Params of a method that names only an identity.
 */
export interface IdentityParams {
  /**
   * The identity's name in the configuration.
   */
  identity: string;
}
/**
 * Result of `notify.channel.status`.
 */
export interface NotifyStatus {
  /**
   * Its live channels, by name. An empty list means no channel is configured.
   */
  channels: ChannelStatus[];
  identity: string;
}
/**
 * A live channel and its outbox summary.
 */
export interface ChannelStatus {
  dropped: number;
  kind: string;
  /**
   * Most recent recorded failure category: `rate_limited`, `transient`, `expired`,
   * or `terminal`. It can describe a retry on a notice that has since been sent.
   */
  last_failure?: string | null;
  name: string;
  /**
   * Earliest stored retry deadline among pending notices, in Unix milliseconds.
   */
  next_retry_at_ms?: number | null;
  /**
   * Age in milliseconds of the oldest pending notice, if any.
   */
  oldest_pending_age_ms?: number | null;
  pending: number;
  secret_present: boolean;
  sent: number;
}
/**
 * In-memory observations of the identity's Telegram command worker.
 */
export interface TelegramHealth {
  /**
   * Start of the observation window, in Unix milliseconds.
   */
  daemon_started_ms: number;
  /**
   * Most recent failure category in this runtime. Successful calls leave it intact.
   */
  last_error?: TelegramHealthError | null;
  /**
   * Last valid update batch, including an empty batch, in Unix milliseconds.
   */
  last_poll_ok_ms?: number | null;
  /**
   * Last successful command response, in Unix milliseconds.
   */
  last_reply_ok_ms?: number | null;
  /**
   * Explicit rate limits observed across polls, replies and callback acknowledgements.
   */
  rate_limits: number;
  /**
   * Failed command response attempts, including attempts later retried.
   */
  reply_failures: number;
  /**
   * Successful command response attempts (including menu sends and edits).
   */
  reply_successes: number;
  state: TelegramWorkerState;
}
/**
 * Selects one event in a repository served by the identity.
 */
export interface NotificationRoutingParams {
  /**
   * One of the outbound notification events.
   */
  event: string;
  identity: string;
  repo: string;
}
/**
 * Read-only routing projection for a hypothetical event, in channel name order.
 */
export interface NotificationRoutingPreview {
  channels: NotificationRoute[];
  event: string;
  identity: string;
  repo: string;
}
/**
 * Routing and known delivery conditions of one live channel.
 */
export interface NotificationRoute {
  hold?: NotificationDeliveryHold | null;
  kind: string;
  name: string;
  state: NotificationRouteState;
}
/**
 * Selects a repository served by the identity.
 */
export interface NotificationHistoryParams {
  identity: string;
  repo: string;
}
/**
 * Retained delivery evidence for the selected repository and supported outbound events.
 */
export interface NotificationHistory {
  /**
   * One entry per retained notice and channel, newest first with a stable tie break.
   * An empty list means there is no retained evidence for this scope.
   */
  entries: NotificationHistoryEntry[];
  identity: string;
  repo: string;
}
/**
 * The safe projection of one outbox entry.
 */
export interface NotificationHistoryEntry {
  /**
   * Time of sending or suppression, or queue time while pending, in Unix milliseconds.
   */
  at_ms: number;
  /**
   * One of the supported outbound notification events.
   */
  event: string;
  outcome: NotificationHistoryOutcome;
  reference?: NotificationHistoryReference | null;
  /**
   * The recorded earliest retry for a pending entry, in Unix milliseconds.
   */
  retry_at_ms?: number | null;
}
export interface RepoSettingsParams {
  identity: string;
  repo: string;
}
export interface RepoSettingsView {
  /**
   * Absent while the file fails validation.
   */
  configured?: RepoSettingsConfigured | null;
  effective: RepoSettingsEffective;
  identity: string;
  identity_default: RepoSetting1;
  landing: RepoSettingsLanding;
  notification_channels_configured: boolean;
  post_batch: RepoSettingsPostBatch;
  presets: RepoSettingsCandidate[];
  reload: RepoSettingsReload;
  repo: string;
  /**
   * Restart-only changes in this repository's binding or identity.
   */
  restart_pending: boolean;
  revision: string;
  worktree_enabled: boolean;
}
/**
 * Repository keys explicitly present in the file.
 */
export interface RepoSettingsConfigured {
  auto_pause?: boolean | null;
  budget_eqv?: Wide | null;
  budget_wall_s?: Wide | null;
  effort?: string | null;
  fallback?: string[] | null;
  model?: string | null;
  preset?: string | null;
  priority?: number | null;
  verdict_timeout_s?: Wide | null;
}
/**
 * The claim defaults for a card without preset labels or contract overrides.
 */
export interface RepoSettingsEffective {
  auto_pause: RepoSetting7;
  budget_eqv: RepoSetting5;
  budget_wall_s: RepoSetting5;
  effort: RepoSetting;
  fallback: RepoSetting3;
  model: RepoSetting;
  preset: RepoSetting;
  priority: RepoSetting4;
  provider: RepoSetting2;
  verdict_timeout_s: RepoSetting6;
}
export interface RepoSetting7 {
  /**
   * The key or default that supplied the value.
   */
  source: string;
  value: boolean;
}
export interface RepoSetting5 {
  /**
   * The key or default that supplied the value.
   */
  source: string;
  value?: Wide | null;
}
export interface RepoSetting {
  /**
   * The key or default that supplied the value.
   */
  source: string;
  value?: string | null;
}
export interface RepoSetting3 {
  /**
   * The key or default that supplied the value.
   */
  source: string;
  value: RepoSettingsCandidate[];
}
export interface RepoSettingsCandidate {
  effort?: string | null;
  model: string;
  preset: string;
  provider: string;
}
export interface RepoSetting4 {
  /**
   * The key or default that supplied the value.
   */
  source: string;
  value: number;
}
export interface RepoSetting2 {
  /**
   * The key or default that supplied the value.
   */
  source: string;
  value: string;
}
export interface RepoSetting6 {
  /**
   * The key or default that supplied the value.
   */
  source: string;
  value: Wide;
}
/**
 * The active identity preset that a repository without local model policy would use.
 */
export interface RepoSetting1 {
  /**
   * The key or default that supplied the value.
   */
  source: string;
  value?: string | null;
}
/**
 * Read-only post-batch settings observed on disk and in the daemon.
 */
export interface RepoSettingsPostBatch {
  /**
   * The active configuration enables the recipe on a served queue.
   */
  active: boolean;
  active_timeout_s?: Wide | null;
  /**
   * Absent while the file fails validation.
   */
  configured?: boolean | null;
  configured_timeout_s?: Wide | null;
  /**
   * Unix milliseconds of the watcher's latest accepted settings, if observed.
   */
  last_successful_reload_ms?: number | null;
}
export interface RepoSettingsEditParams {
  edits: RepoSettingsEdits;
  identity: string;
  repo: string;
  /**
   * Opaque revision from `repo.settings.get`, for this identity and repository.
   */
  revision: string;
}
/**
 * Only supplied edits are applied. `inherit` removes the repository's key.
 */
export interface RepoSettingsEdits {
  auto_pause?: RepoSettingEdit5 | null;
  budget_eqv?: RepoSettingEdit4 | null;
  budget_wall_s?: RepoSettingEdit4 | null;
  effort?: RepoSettingEdit | null;
  fallback?: RepoSettingEdit2 | null;
  model?: RepoSettingEdit | null;
  preset?: RepoSettingEdit | null;
  priority?: RepoSettingEdit3 | null;
  verdict_timeout_s?: RepoSettingEdit4 | null;
}
export interface RepoSettingsPreview {
  configured: RepoSettingsConfigured;
  effective: RepoSettingsEffective;
  identity: string;
  repo: string;
  restart_pending: boolean;
  /**
   * Revision the preview was based on. Send it with the same edits to apply.
   */
  revision: string;
}
export interface RepoSettingsApplied {
  identity: string;
  reload: RepoSettingsReload;
  repo: string;
  restart_pending: boolean;
  /**
   * The revision saved by this call.
   */
  revision: string;
}
/**
 * The explicit repository scope of a dashboard pause or resume.
 */
export interface RepoPauseParams {
  identity: string;
  repo: string;
}
export interface IdentityModelDefaultParams {
  identity: string;
}
export interface IdentityModelDefaultView {
  /**
   * Whether the file is valid and still contains this identity.
   */
  config_valid: boolean;
  /**
   * The explicit selection on disk, when the file is valid and the key is set.
   */
  configured?: string | null;
  effective: RepoSetting8;
  /**
   * The active catalog's directly configured fallback candidates, in order.
   */
  fallbacks: {
    [k: string]: RepoSettingsCandidate[];
  };
  identity: string;
  presets: RepoSettingsCandidate[];
  reload: RepoSettingsReload;
  restart_pending: boolean;
  revision: string;
}
/**
 * The baseline preset for an inheriting repository and where it came from.
 */
export interface RepoSetting8 {
  /**
   * The key or default that supplied the value.
   */
  source: string;
  value?: string | null;
}
export interface IdentityModelDefaultEditParams {
  default_preset: RepoSettingEdit;
  identity: string;
  /**
   * Opaque revision obtained by reading this identity's catalog.
   */
  revision: string;
}
export interface IdentityModelDefaultPreview {
  /**
   * Served repositories whose default claim values change relative to the file being edited.
   */
  affected_repositories: string[];
  candidate?: RepoSettingsCandidate | null;
  configured?: string | null;
  effective: RepoSetting;
  fallbacks: RepoSettingsCandidate[];
  identity: string;
  restart_pending: boolean;
  /**
   * Send this base revision and the same selection to apply.
   */
  revision: string;
}
export interface IdentityModelDefaultApplied {
  identity: string;
  reload: RepoSettingsReload;
  restart_pending: boolean;
  revision: string;
}
/**
 * Result of `card.new`, `card.move` and `card.place`.
 */
export interface CardPlacement {
  card: number;
  /**
   * `<repo>#<card>`, absent for an inbox card.
   */
  item?: string | null;
  /**
   * Warnings from lint on entry to Ready. On failure the RPC error data is the list of
   * findings, including errors.
   */
  warnings: LintFinding[];
}
/**
 * Result of `card.edit`.
 */
export interface CardEdited {
  card: number;
  /**
   * The card is in flight and the loop will use the edit at its next claim.
   */
  edit_pending: boolean;
}
/**
 * Reorder relative to a live card in the expected administrative column.
 */
export interface CardRankGuard {
  anchor: number;
  column: CardRankColumn;
  position: CardRankPosition;
}
/**
 * Result of `card.rank`, `card.comment`, `card.close` and `card.archive`.
 */
export interface CardChanged {
  card: number;
}

export const NOTIFICATION_HISTORY_LIMIT = 20;
