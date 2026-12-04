import { NOTIFICATION_HISTORY_LIMIT, type BoardRpc, type LintFinding } from "./wire";

const TEST_MUTANT = import.meta.env.MODE === "test" ? import.meta.env.VITE_BOSUN_WEB_MUTANT : undefined;

export type WriteMethod = "card.new" | "card.edit" | "card.move" | "card.rank" | "card.place" | "card.archive" | "repo.settings.apply" | "cleanup.apply"
  | "identity.model_default.preview" | "identity.model_default.apply" | "progress.pause" | "progress.resume";
export type UsageMethod = "tokens.usage" | "tokens.pace" | "status.overview";
export type ReadMethod = Exclude<keyof BoardRpc, WriteMethod | "hello">;

/** A new object is created for each dashboard connection, including reconnects with the same token. */
export interface DashboardConnection {
  readonly token: string;
  readonly identity: string;
}

export function readSubject(method: ReadMethod | "hello") {
  if (method === "card.blocker_chain") return "blocking chain";
  if (method === "card.attempt_timeline") return "attempt timeline";
  if (method === "reflect.get") return "run analysis";
  if (method === "cleanup.inventory") return "workspace cleanup";
  if (method === "repo.settings.get" || method === "repo.settings.preview") return "repository settings";
  if (method === "identity.model_default.get") return "model defaults";
  if (method === "notify.channel.status") return "outbound notifications";
  if (method === "notify.routing.preview") return "notification routing";
  if (method === "notify.history") return "notification history";
  if (method === "notify.telegram.health") return "Telegram command health";
  if (method === "tokens.by_model" || method === "tokens.usage" || method === "tokens.pace" || method === "status.overview") return "usage";
  return "board";
}

export class RpcFailure extends Error {
  constructor(message: string, readonly unauthorized = false) {
    super(message);
  }
}

export class PageChanged extends RpcFailure {
  constructor() {
    super("The board changed while loading more cards.");
  }
}

export class ReportRepositoryUnavailable extends RpcFailure {
  constructor(readonly repo: string) {
    super("The repository is unavailable in this identity.");
  }
}

export class RepoSettingsFailure extends RpcFailure {
  constructor(readonly kind: "changed" | "invalid" | "configuration", message: string) {
    super(message);
  }
}

function checkRepoSettingsError(code: unknown) {
  if (code === -32009) throw new RepoSettingsFailure("changed", "The configuration changed. Read settings again and review your edits.");
  if (code === -32010) throw new RepoSettingsFailure("configuration", "The configuration file failed validation.");
  if (code === -32602) throw new RepoSettingsFailure("invalid", "The daemon rejected these settings. Review the proposed values.");
}

function rejectedToken() {
  return new RpcFailure("The web token was rejected. Enter a valid token and retry.", true);
}

export class WriteFailure extends Error {
  constructor(message: string, readonly findings: LintFinding[] = [], readonly sessionExpired = false,
    readonly outcomeUnknown = false) {
    super(message);
  }
}

export class HistoryConflict extends WriteFailure {
  constructor() {
    super("The card changed before the action could be applied. History is refreshing.");
  }
}

const WRITE_UNKNOWN = "The write outcome is unknown. Refresh the board before submitting again.";
let nextId = 0;

function post(path: "/rpc" | "/session", token: string, body: object, signal: AbortSignal, session: boolean) {
  return fetch(path, {
    method: "POST",
    credentials: session ? "same-origin" : "omit",
    mode: "same-origin",
    redirect: "error",
    cache: "no-store",
    headers: {
      Authorization: `Bearer ${token}`,
      "Content-Type": "application/json",
    },
    body: JSON.stringify(body),
    signal,
  });
}

export async function openBoardSession(token: string, signal: AbortSignal): Promise<void> {
  const failure = new WriteFailure("Could not start a browser session.");
  const response = await post("/session", token, {}, signal, true).catch(() => { throw failure; });
  if (response.status === 401) {
    throw rejectedToken();
  }
  if (response.status !== 204) throw failure;
}

async function rpc<Method extends keyof BoardRpc>(
  token: string,
  method: Method,
  params: BoardRpc[Method]["params"],
  signal: AbortSignal,
  session: boolean,
) {
  const id = ++nextId;
  const response = await post("/rpc", token, { jsonrpc: "2.0", id, method, params }, signal, session);
  return { id, response };
}

interface RpcReply<Method extends keyof BoardRpc> {
  jsonrpc?: unknown;
  id?: unknown;
  error?: { code?: unknown; data?: unknown; message?: unknown };
  result?: BoardRpc[Method]["result"];
}

interface PendingRead<Result> {
  controller: AbortController;
  result: Promise<Result>;
  consumers: number;
}

type PendingReads = Map<string, PendingRead<BoardRpc[ReadMethod | "hello"]["result"]>>;
const pendingByConnection = new WeakMap<DashboardConnection, PendingReads>();
// Mutant (`mutant_more_dashboard_shares_across_scope`): share across authenticated connections.
const unscopedReads: PendingReads | undefined = TEST_MUTANT === "mutant_more_dashboard_shares_across_scope" ? new Map() : undefined;

export async function boardRpc<Method extends ReadMethod | "hello">(
  connection: DashboardConnection,
  method: Method,
  params: BoardRpc[Method]["params"],
  signal: AbortSignal,
): Promise<BoardRpc[Method]["result"]> {
  signal.throwIfAborted();
  if (method === "hello") return readRpc(connection.token, method, params, signal);

  let pending = unscopedReads ?? pendingByConnection.get(connection);
  if (!pending) pendingByConnection.set(connection, pending = new Map());

  // Use the full wire request. Object member order is immaterial, while array order and nulls are significant.
  const key = JSON.stringify([method, params], (_property, value) =>
    value && typeof value === "object" && !Array.isArray(value)
      ? Object.fromEntries(Object.keys(value).sort().map((name) => [name, value[name]])) : value);
  // The method in the key ties this entry to its typed RPC result.
  let read = pending.get(key) as PendingRead<BoardRpc[Method]["result"]> | undefined;
  const forget = () => {
    if (pending.get(key) === read) pending.delete(key);
  };
  if (!read) {
    const controller = new AbortController();
    const result = readRpc(connection.token, method, params, controller.signal).finally(forget);
    read = { controller, result, consumers: 0 };
    pending.set(key, read);
  }

  const entry = read;
  entry.consumers++;
  return new Promise((resolve, reject) => {
    const abort = () => {
      entry.consumers--;
      // Mutant (`mutant_more_dashboard_cancels_remaining_reader`): abort the shared fetch on the first departure.
      if (entry.consumers === 0 || TEST_MUTANT === "mutant_more_dashboard_cancels_remaining_reader") {
        forget();
        entry.controller.abort();
      }
      // The stale-response mutants also let a late transport reply reach the publication guards.
      if (!(method === "card.page" && (TEST_MUTANT === "mutant_run_board_accepts_stale_page"
        || TEST_MUTANT === "mutant_follow_progress_displays_stale_repo"))
        && !(method === "repo.settings.get" && TEST_MUTANT === "mutant_run_repo_ui_uses_stale_repo")) reject(signal.reason);
    };
    signal.addEventListener("abort", abort, { once: true });
    entry.result.then((result) => {
      signal.removeEventListener("abort", abort);
      resolve(result);
    }, (failure) => {
      signal.removeEventListener("abort", abort);
      reject(failure);
    });
  });
}

async function readRpc<Method extends ReadMethod | "hello">(
  token: string,
  method: Method,
  params: BoardRpc[Method]["params"],
  signal: AbortSignal,
): Promise<BoardRpc[Method]["result"]> {
  const subject = method === "status.overview" && "progress_repo" in params ? "progress" : readSubject(method);
  const failed = subject === "board" ? "Could not read from the board." : `Could not read ${subject} from the daemon.`;
  const { id, response } = await rpc(token, method, params, signal, false);
  if (response.status === 401) {
    throw rejectedToken();
  }
  if (!response.ok) {
    throw new RpcFailure(failed);
  }

  const reply: RpcReply<Method> = await response.json();
  if (reply?.jsonrpc === "2.0" && reply.id === id) {
    // A cursor signed by a previous daemon instance is invalid after a restart.
    if (method === "card.page" && "cursor" in params && params.cursor
      && (reply.error?.code === -32008 || reply.error?.code === -32602)) {
      throw new PageChanged();
    }
    if (reply.error?.code === -32001) {
      throw new RpcFailure("The daemon does not serve this identity.");
    }
    if ((method === "tokens.usage" || method === "reflect.get") && reply.error?.code === -32602
      && "repo" in params && params.repo) {
      throw new ReportRepositoryUnavailable(params.repo);
    }
    if (reply.error?.code === -32005) {
      throw new RpcFailure(subject === "repository settings" || method === "notify.routing.preview" || method === "notify.history" ? "The repository is unavailable in this identity."
        : subject === "model defaults" ? "Model defaults are unavailable for this identity." : "The requested card could not be found.");
    }
    if (method === "repo.settings.preview") checkRepoSettingsError(reply.error?.code);
    if (method === "card.ready_preview" && reply.error?.code === -32007) {
      throw new RpcFailure("The card, anchor or settings changed.");
    }
    if (!reply.error && reply.result != null) {
      // Telegram health is scoped by the request and does not echo identity in its projection.
      if (subject !== "board" && method !== "notify.telegram.health" && "identity" in params) {
        const result = reply.result;
        const identity = "summary" in result ? result.summary.identity : "identity" in result ? result.identity : undefined;
        // Mutant (`mutant_follow_notify_displays_stale_identity`): accept a notification snapshot for a previous identity.
        if (identity !== params.identity
          && !(method === "notify.channel.status" && TEST_MUTANT === "mutant_follow_notify_displays_stale_identity")) {
          throw new RpcFailure(`The daemon returned ${subject} for a different identity.`);
        }
        if ("summary" in result && "from_ms" in params && "to_ms" in params
            && (result.summary.from_ms !== params.from_ms || result.summary.to_ms !== params.to_ms)) {
          throw new RpcFailure("The daemon returned usage for a different time range.");
        }
        if (method === "card.blocker_chain"
          && (!("blockers" in result) || !Array.isArray(result.blockers) || !("card" in params)
            || result.card !== params.card || (result.repo ?? undefined) !== (("repo" in params ? params.repo : undefined) ?? undefined))) {
          throw new RpcFailure("The daemon returned a blocking chain for a different card.");
        }
        if (method === "tokens.usage") {
          if (!("buckets" in result) || !("summary" in result) || !Array.isArray(result.buckets)) throw new RpcFailure(failed);
          const repo = "repo" in params ? params.repo : undefined;
          const provider = "provider" in params ? params.provider : undefined;
          if ((result.repo ?? undefined) !== (repo ?? undefined)) {
            throw new RpcFailure("The daemon returned usage for a different repository.");
          }
          if ((result.provider ?? undefined) !== (provider ?? undefined)
              || (provider && result.provider_rows?.some((row) => row.provider !== provider))) {
            throw new RpcFailure("The daemon returned usage for a different provider.");
          }
        }
        if (method === "reflect.get") {
          if (!("groups" in result) || !("from_ms" in params) || !("to_ms" in params)) throw new RpcFailure(failed);
          if (result.from_ms !== params.from_ms || result.to_ms !== params.to_ms) {
            throw new RpcFailure("The daemon returned run analysis for a different time range.");
          }
          const expectedRepo = "repo" in params ? params.repo : undefined;
          if (expectedRepo ? result.repo?.name !== expectedRepo : result.repo !== null) {
            throw new RpcFailure("The daemon returned run analysis for a different repository.");
          }
        }
        if ((method === "repo.settings.get" || method === "repo.settings.preview")
            && (!("repo" in result) || !("repo" in params) || result.repo !== params.repo)) {
          throw new RpcFailure("The daemon returned settings for a different repository.");
        }
        if (method === "cleanup.inventory" && (!("entries" in result) || !Array.isArray(result.entries)
          || ("repo" in params && result.entries.some((entry) => !("repo" in entry) || entry.repo !== params.repo)))) {
          throw new RpcFailure("The daemon returned inventory outside the selected repository.");
        }
        if (method === "notify.channel.status" && (!("channels" in result) || !Array.isArray(result.channels))) {
          throw new RpcFailure(failed);
        }
        if (method === "notify.routing.preview" && (!("repo" in result) || !("repo" in params) || result.repo !== params.repo
          || !("event" in result) || !("event" in params) || result.event !== params.event
          || !("channels" in result) || !Array.isArray(result.channels))) {
          throw new RpcFailure("The daemon returned routing outside the selected repository and event.");
        }
        if (method === "notify.history") {
          if (!("repo" in result) || !("repo" in params) || result.repo !== params.repo) {
            throw new RpcFailure("The daemon returned notification history for a different repository.");
          }
          if (!("entries" in result) || !Array.isArray(result.entries) || result.entries.length > NOTIFICATION_HISTORY_LIMIT) {
            throw new RpcFailure(failed);
          }
        }
        if (method === "repo.settings.preview" && (!("revision" in result) || !("revision" in params)
            || result.revision !== params.revision)) {
          throw new RpcFailure("The daemon returned a preview for a different revision.");
        }
      }
      return reply.result;
    }
  }
  throw new RpcFailure(failed);
}

export async function boardWrite<Method extends WriteMethod>(
  connection: DashboardConnection,
  method: Method,
  params: BoardRpc[Method]["params"],
  signal: AbortSignal,
): Promise<BoardRpc[Method]["result"]> {
  try {
    return await writeRpc(connection.token, method, params, signal);
  } finally {
    // Reads started before a write settled cannot supply its post-write refresh.
    pendingByConnection.delete(connection);
  }
}

async function writeRpc<Method extends WriteMethod>(
  token: string,
  method: Method,
  params: BoardRpc[Method]["params"],
  signal: AbortSignal,
): Promise<BoardRpc[Method]["result"]> {
  const preview = method === "identity.model_default.preview";
  const settings = method === "repo.settings.apply" || method === "identity.model_default.apply";
  const queue = method === "progress.pause" || method === "progress.resume";
  const refused = preview ? "The daemon refused the model default preview."
    : settings ? "The daemon refused the settings change."
    : queue ? "The daemon refused the repository queue change."
    : method === "cleanup.apply" ? "The daemon refused the removal." : "The daemon refused the board change.";
  const unknown = new WriteFailure(method === "card.rank"
    ? "The write outcome is unknown. Check the refreshed order before trying again."
    : method === "card.new"
      ? "The write outcome is unknown. Submit this draft again to finish creating the card."
      : settings
      ? "The write outcome is unknown. Read the settings before submitting again."
      : method === "cleanup.apply"
      ? "The removal outcome is unknown. Refresh the inventory before submitting again."
      : method === "card.archive"
      ? "The archive or restore outcome is unknown. Check the refreshed history before trying again."
      : queue
      ? "The queue change could not be confirmed. Check the refreshed state before trying again."
      : WRITE_UNKNOWN, [], false, true);
  const failed = preview ? new WriteFailure("Could not preview the model default.") : unknown;
  const { id, response } = await rpc(token, method, params, signal, true).catch(() => { throw failed; });
  if (response.status === 401) {
    if (response.headers.has("WWW-Authenticate")) {
      throw rejectedToken();
    }
    throw new WriteFailure("The browser session expired. Submit again to start a new session.", [], true);
  }
  if (response.status >= 500) throw failed;
  if (!response.ok) throw new WriteFailure(refused);
  const reply: RpcReply<Method> = await response.json().catch(() => { throw failed; });
  if (reply?.jsonrpc !== "2.0" || reply.id !== id) throw failed;
  if (reply.error) {
    const data = reply.error.data;
    if (method === "card.new" && (reply.error.code === -32002 || reply.error.code === -32603)) throw unknown;
    if (settings || preview) checkRepoSettingsError(reply.error.code);
    if (method === "card.rank" && reply.error.code === -32007) {
      throw new WriteFailure("The card or anchor changed columns or is no longer available. The board is refreshing.");
    }
    if (method === "card.place" && reply.error.code === -32007) {
      const reason = "ready_preview_guard" in params && params.ready_preview_guard
        ? "The card, anchor or settings changed." : "The card or anchor changed.";
      throw new WriteFailure(`${reason} Wait for the board to refresh, then start the move again.`);
    }
    if (method === "card.archive" && reply.error.code === -32007) throw new HistoryConflict();
    if (queue && reply.error.code === -32007) {
      throw new WriteFailure("The repository pause changed. Progress is refreshing.");
    }
    if (queue && reply.error.code === -32603) throw unknown;
    if ((method === "card.move" || method === "card.place") && reply.error.code === -32002 && Array.isArray(data)
        && data.every((finding) => (finding?.severity === "error" || finding?.severity === "warning")
          && typeof finding.message === "string")) {
      throw new WriteFailure("The card failed Ready lint.", data);
    }
    throw new WriteFailure(refused);
  }
  if (reply.result == null || typeof reply.result !== "object") throw failed;
  if ((method === "card.new" || method === "card.place") && (!("card" in reply.result) || !Number.isSafeInteger(reply.result.card)
    || reply.result.card < 1 || !("warnings" in reply.result) || !Array.isArray(reply.result.warnings))) throw unknown;
  if (method === "card.archive" && (!("card" in reply.result) || !("card" in params) || reply.result.card !== params.card)) {
    throw unknown;
  }
  if ((settings || preview) && (!("identity" in reply.result) || !("identity" in params)
    || reply.result.identity !== params.identity)) throw failed;
  if (method === "repo.settings.apply" && (!("repo" in reply.result) || !("repo" in params)
    || reply.result.repo !== params.repo)) throw failed;
  if (queue && (!("identity" in reply.result) || reply.result.identity !== params.identity
    || !("repo" in reply.result) || !("repo" in params) || reply.result.repo !== params.repo
    || !("paused" in reply.result) || reply.result.paused !== (method === "progress.pause")
    || !("identity_paused" in reply.result) || typeof reply.result.identity_paused !== "boolean"
    || ("hold" in reply.result && reply.result.hold != null && typeof reply.result.hold !== "string"))) throw unknown;
  if (preview && (!("revision" in reply.result) || !("revision" in params)
    || reply.result.revision !== params.revision)) throw failed;
  if (method === "cleanup.apply" && (!("type" in reply.result) || (reply.result.type === "removed"
    ? typeof reply.result.recorded !== "boolean"
    : reply.result.type !== "refused" || !reply.result.reason || typeof reply.result.reason.type !== "string"))) throw unknown;
  return reply.result;
}
