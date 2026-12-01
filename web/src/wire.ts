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

export interface BoardRpc {
  hello: {
    params: HelloParams;
    result: HelloResult;
  };
  "card.list": {
    params: CardListParams;
    result: CardList;
  };
  "card.show": {
    params: CardShowParams;
    result: CardDetail;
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
  rank: number;
  /**
   * Absent for an inbox card.
   */
  repo?: string | null;
  revision: number;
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
 * Result of `card.new` and `card.move`.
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
 * One lint finding.
 */
export interface LintFinding {
  message: string;
  /**
   * `error` or `warning`.
   */
  severity: string;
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
