import { batch, createEffect, createMemo, createSignal, For, on, onCleanup, Show } from "solid-js";
import { createRead, type ReadScope } from "./board-read";
import { DashboardDialog } from "./dialog";
import { boardRpc, boardWrite, openBoardSession, RpcFailure, WriteFailure } from "./rpc";
import type { BatchCheckView, CardPage, CardPageRow, Overview, ProgressBatchVerification, ReadyWait, RecentVerification, RepoOverview, RepoPauseState } from "./wire";

const TEST_MUTANT = import.meta.env.MODE === "test" ? import.meta.env.VITE_BOSUN_WEB_MUTANT : undefined;
const READY_LIMIT = 20;
const UNAVAILABLE = "Unavailable";
export const RECENT_VERIFICATIONS = "Recent verifications";
const verificationResult: Record<RecentVerification["result"], string> = {
  pass: "Passed", fail: "Failed", timeout: "Timed out", unready: "Not ready",
};
const batchState: Record<BatchCheckView["state"]["type"], string> = {
  queued: "Queued", in_progress: "Running", passed: "Passed", failed: "Failed", interrupted: "Interrupted",
};
export const waitLabel: Record<ReadyWait["reason"], string> = {
  manual_pause: "Manually paused",
  hold: "Held by the daemon",
  active: "Repository already has active work",
  slot: "Waiting for a run slot",
  dependencies: "Waiting on dependencies",
  next_tick: "Eligible at last check, awaiting a scheduler tick",
  no_candidate: "No eligible Ready card was observed",
  stale: "Ready observation is stale",
  unavailable: "Ready observation is unavailable",
};
const holdLabel: Record<string, string> = {
  kill: "Kill switch", limit: "Provider window limit", reserve: "Provider reserve",
  daily_cap: "Daily cap", breaker: "Fast-death breaker", interactive_pause: "Interactive session",
};

export function progressHash(repo?: string, card?: number, timeline = false) {
  const base = repo ? `#progress/${encodeURIComponent(repo)}` : "#progress";
  return card === undefined ? base : `${base}/card-${card}${timeline ? "/attempts" : ""}`;
}

export function parseProgressHash(hash: string) {
  const match = /^#progress(?:\/([^/]+)(?:\/card-([1-9][0-9]*)(\/attempts)?)?)?$/.exec(hash);
  if (!match) return;
  try {
    const card = Number(match[2]);
    return { repo: match[1] ? decodeURIComponent(match[1]) : undefined, card: Number.isSafeInteger(card) ? card : undefined, timeline: !!match[3] };
  } catch {
    return {};
  }
}

type FollowRoute = (event: MouseEvent & { currentTarget: HTMLAnchorElement }) => void;

interface ProgressBoard {
  active?: CardPageRow;
  candidate?: CardPageRow;
  ready: CardPage;
  attention: CardPage;
  done: CardPage;
}

interface ProgressObservation {
  overview: Overview;
  repo?: RepoOverview;
  receivedAt: number;
  board?: ProgressBoard;
}

export interface ObservedRepository {
  repo: string;
  state: "working" | "idle";
  at: number;
}

export function Progress(props: Pick<ReadScope, "acceptToken" | "rejectToken" | "visible" | "connection"> & {
  repo?: string;
  chooseRepo: (repo: string, replace?: boolean) => void;
  disconnect: () => void;
  followRoute: FollowRoute;
  observeRepo: (observation?: ObservedRepository) => void;
}) {
  const { identity, token } = props.connection;
  const { followRoute } = props;
  const [online, setOnline] = createSignal(navigator.onLine);
  const [repositories, setRepositories] = createSignal<string[]>([]);
  const [tick, setTick] = createSignal(0);
  const [waitExpired, setWaitExpired] = createSignal(false);
  const [confirmation, setConfirmation] = createSignal<{ repo: string; pause: boolean; trigger: HTMLButtonElement }>();
  const [writing, setWriting] = createSignal(false);
  const [queueMessage, setQueueMessage] = createSignal<{ text: string; error: boolean }>();
  let pendingWrite: AbortController | undefined;
  let queueDialog: HTMLDialogElement | undefined;
  let view!: HTMLDivElement;
  let picker!: HTMLSelectElement;
  const updateOnline = () => setOnline(navigator.onLine);
  window.addEventListener("online", updateOnline);
  window.addEventListener("offline", updateOnline);
  onCleanup(() => {
    window.removeEventListener("online", updateOnline);
    window.removeEventListener("offline", updateOnline);
  });

  const visible = () => props.visible() && online();
  const read = createRead({
    connection: props.connection, visible, revision: () => 0, acceptToken: props.acceptToken, rejectToken: props.rejectToken,
  }, () => props.repo ?? "", async (name, signal): Promise<ProgressObservation> => {
    const overview = await boardRpc(props.connection, "status.overview", { identity, progress_repo: name }, signal);
    signal.throwIfAborted();
    const receivedAt = performance.now();
    if (!Array.isArray(overview.repos) || (overview.progress && overview.progress.repo !== name)) {
      throw new RpcFailure("The daemon returned progress outside the selected repository.");
    }
    const repo = overview.repos.find((repo) => repo.repo === name);
    if (repo?.queue !== "board") return { overview, repo, receivedAt };

    function page(column: string | undefined, limit: number, card?: number) {
      return boardRpc(props.connection, "card.page", { identity, repo: name, column, limit, search: card ? `C-${card}` : undefined }, signal).then((page) => {
        if (!Array.isArray(page.rows) || page.rows.length > limit || !Number.isSafeInteger(page.total)
          || page.total < page.rows.length || page.rows.some((row) => row.repo !== name
            || (column && row.column !== column) || (card && row.card !== card))) {
          throw new RpcFailure("The daemon returned an invalid progress board page.");
        }
        return page;
      });
    }
    const activeCard = itemNumber(name, repo.current?.item);
    const [ready, attention, done, active] = await Promise.all([
      page("Ready", READY_LIMIT), page("Needs you", 1), page("Done", 1),
      activeCard === undefined ? undefined : page(undefined, 1, activeCard),
    ]);
    const next = overview.progress?.ready_wait?.candidate;
    let candidate = ready.rows.find(({ card }) => card === next);
    if (!candidate && next != null && Number.isSafeInteger(next) && next > 0 && ready.total > ready.rows.length) {
      candidate = (await page("Ready", 1, next)).rows[0];
    }
    return { overview, repo, receivedAt, board: { ready, attention, done, candidate, active: active?.rows[0] } };
  }, "progress");

  const overview = () => read.data()?.overview;
  const repo = () => read.data()?.repo;
  const board = () => read.data()?.board;
  const current = () => repo()?.current;
  const waits = createMemo(() => new Map(repo()?.waiting?.map((wait) => [wait.item, wait])));
  const recent = () => overview()?.progress?.recent_verifications;
  const verifications = createMemo(() => {
    // Mutant (`mutant_next_progress_uses_live_verify_only`): lose history when live Verify ends.
    const runs = TEST_MUTANT === "mutant_next_progress_uses_live_verify_only" && current()?.state !== "verifying"
      ? [] : recent();
    return new Map(runs?.slice(0, 5).map((run) => [`${run.item}/${run.attempt}/${run.run}`, run]));
  });
  const elapsedAtObservation = createMemo(() => {
    const now = overview()?.now_ms;
    const since = current()?.since_ms;
    if (now != null && since != null && since > 0 && now >= since && Number.isFinite(now - since)) return now - since;
  });
  const stale = () => !online() || !!read.error();
  const wait = () => overview()?.progress?.ready_wait;
  createEffect(() => {
    const validFor = wait()?.valid_for_ms;
    const receivedAt = read.data()?.receivedAt;
    const remaining = validFor != null && receivedAt !== undefined ? validFor - (performance.now() - receivedAt) : undefined;
    setWaitExpired(remaining !== undefined && remaining <= 0);
    if (remaining !== undefined && remaining > 0) {
      const timer = window.setTimeout(() => setWaitExpired(true), remaining);
      onCleanup(() => window.clearTimeout(timer));
    }
  });

  createEffect(() => {
    const data = overview();
    if (!data) return;
    const names = data.repos.map(({ repo }) => repo);
    setRepositories(names);
    if (!props.repo && names.length) props.chooseRepo(names[0], true);
  });

  createEffect(() => {
    const repository = repo();
    const at = overview()?.now_ms;
    if (repository && repository.repo === props.repo && at != null
      && (repository.state === "working" || repository.state === "idle")) {
      props.observeRepo({ repo: repository.repo, state: repository.state, at });
    } else {
      props.observeRepo();
    }
  });

  createEffect(() => {
    if (!visible() || stale() || elapsedAtObservation() === undefined || !read.data()) return;
    const receivedAt = read.data()!.receivedAt;
    const update = () => setTick(Math.max(0, performance.now() - receivedAt));
    update();
    const timer = window.setInterval(update, 1000);
    onCleanup(() => window.clearInterval(timer));
  });

  const elapsed = () => {
    const observed = elapsedAtObservation();
    return observed === undefined ? undefined : Math.floor((observed + (stale() ? 0 : tick())) / 1000);
  };
  const observedAt = () => dateOf(overview()?.now_ms);
  const waitReason = (): ReadyWait["reason"] => {
    if (stale() || waitExpired()) return "stale";
    const observed = wait();
    if (observed?.reason === "slot" || observed?.reason === "next_tick") {
      const candidate = observed.candidate;
      if (candidate == null || !Number.isSafeInteger(candidate) || candidate <= 0
        || observed.valid_for_ms == null || !Number.isSafeInteger(observed.valid_for_ms)) return "unavailable";
      if (repo()?.queue === "board" && board()?.candidate?.card !== candidate) return "stale";
    }
    return observed?.reason ?? "unavailable";
  };
  const next = () => waitReason() === "slot" || waitReason() === "next_tick" ? wait()?.candidate : undefined;
  const dependency = (card: number) => waitReason() !== "stale" && wait()?.dependencies?.includes(card);
  const readyTitle = (card: number) => board()?.candidate?.card === card
    ? board()?.candidate?.title : board()?.ready.rows.find((row) => row.card === card)?.title;
  const selectedName = () => props.repo ?? "";
  const queueControl = () => {
    const control = overview()?.progress?.queue_control;
    if (control?.repo === selectedName() && control.identity === identity
      && typeof control.paused === "boolean" && typeof control.identity_paused === "boolean"
      && (control.hold == null || typeof control.hold === "string")) return control;
  };
  const queueDisabled = () => !visible() || stale() || read.loading() || writing();
  const actionLabel = (pause: boolean) => pause ? "Pause repository" : "Resume repository";
  const remainingHold = (control: RepoPauseState) => {
    if (control.hold === "kill") return holdLabel.kill;
    if (control.identity_paused) return "Identity-wide pause";
    if (control.hold && control.hold !== "pause") return holdLabel[control.hold] ?? label(control.hold);
  };
  const reportedHold = () => {
    const control = queueControl();
    if (control) return (remainingHold(control) ?? label(control.hold)) || "None reported";
    return label(repo()?.hold ?? repo()?.tripped) || "None reported";
  };

  function closeConfirmation(restoreFocus = true) {
    const action = confirmation();
    queueDialog?.close();
    setConfirmation(undefined);
    if (action && restoreFocus) {
      (action.repo === selectedName() && action.trigger.isConnected ? action.trigger : picker).focus();
    }
  }

  createEffect(on(() => [selectedName(), props.visible(), online()] as const,
    ([name, shown, connected], previous) => {
      if (previous && name !== previous[0]) setQueueMessage(undefined);
      const action = confirmation();
      if (!action || (action.repo === name && shown && connected)) return;
      if (pendingWrite && action.repo === name) {
        setQueueMessage({ error: true, text: "The queue change could not be confirmed. Check the refreshed state before trying again." });
      }
      pendingWrite?.abort();
      pendingWrite = undefined;
      setWriting(false);
      closeConfirmation(shown);
    },
  ));
  onCleanup(() => {
    pendingWrite?.abort();
    pendingWrite = undefined;
  });

  async function confirmQueueChange() {
    const action = confirmation();
    if (!action || queueDisabled() || action.repo !== selectedName()) return;
    const controller = new AbortController();
    const signal = AbortSignal.any([controller.signal, AbortSignal.timeout(10_000)]);
    pendingWrite = controller;
    setWriting(true);
    try {
      await openBoardSession(token, signal);
      signal.throwIfAborted();
      const confirmed = await boardWrite(props.connection, action.pause ? "progress.pause" : "progress.resume",
        { identity, repo: action.repo }, signal);
      if (pendingWrite !== controller) return;
      const reason = confirmed.hold === "kill" ? "hold"
        : confirmed.paused || confirmed.identity_paused ? "manual_pause"
        : confirmed.hold ? "hold" : undefined;
      read.updateData((data) => {
        const progress = data.overview.progress;
        if (progress?.repo !== confirmed.repo) return data;
        const ready_wait: ReadyWait | undefined = reason
          ? { reason, candidate: null, dependencies: [], valid_for_ms: null } : undefined;
        return { ...data, overview: { ...data.overview, progress: { ...progress, queue_control: confirmed, ready_wait } } };
      });
      setQueueMessage({ error: false, text: `${confirmed.repo} ${confirmed.paused ? "paused" : "resumed"}.` });
    } catch (failure) {
      if (pendingWrite !== controller) return;
      if (failure instanceof RpcFailure && failure.unauthorized) {
        props.rejectToken(failure.message);
        return;
      }
      setQueueMessage({ error: true, text: failure instanceof WriteFailure ? failure.message : "Could not change the repository queue." });
    } finally {
      if (pendingWrite === controller) {
        pendingWrite = undefined;
        batch(() => {
          setWriting(false);
          read.retry();
          closeConfirmation();
        });
      }
    }
  }

  function focusReadyCard(hash: string) {
    const readyLink = [...view.querySelectorAll<HTMLAnchorElement>("ol a")].find((link) => link.hash === hash);
    (readyLink ?? picker).focus();
  }

  function BoardCard(props: { card: number; title?: string }) {
    return <CardLink repo={selectedName()} card={props.card} title={props.title ?? readyTitle(props.card)}
      followRoute={followRoute} fallbackFocus={focusReadyCard} />;
  }

  function ItemLink(props: { item: string; title?: string }) {
    const card = () => repo()?.queue === "board" ? itemNumber(selectedName(), props.item) : undefined;
    return <Show when={card()} fallback={props.item}>{(found) => <BoardCard card={found()} title={props.title} />}</Show>;
  }

  function TimelineLink(props: { item: string }) {
    const card = () => repo()?.queue === "board" ? itemNumber(selectedName(), props.item) : undefined;
    return <Show when={card()}>{(found) => (
      <a href={progressHash(selectedName(), found(), true)} onClick={followRoute}
        aria-haspopup="dialog" aria-label={`Attempt timeline for card #${found()}`}>Attempt timeline</a>
    )}</Show>;
  }

  function ReportedWait(props: { item: string }) {
    const wait = () => waits().get(props.item);
    const blockers = createMemo(() => new Map(wait()?.blockers?.map((blocker) => [blocker.item, blocker])));
    return <li><ItemLink item={props.item} />
      <ul>
        <For each={[...blockers().keys()]}>{(item) => (
          <li>Waiting on <ItemLink item={item} /> · {label(blockers().get(item)?.state) || UNAVAILABLE}</li>
        )}</For>
        <For each={wait()?.unhealthy}>{(probe) => <li>Failing probe for {probe.resource} blocks admission for this card.</li>}</For>
      </ul>
    </li>;
  }

  return (
    <div ref={view} class="progress-view">
      <div class="toolbar progress-toolbar">
        <label>Repository
          <select ref={picker} value={selectedName()} onChange={(event) => props.chooseRepo(event.currentTarget.value)}>
            <Show when={!selectedName()}><option value="" disabled>Select a repository</option></Show>
            <Show when={selectedName() && !repositories().includes(selectedName())}>
              <option value={selectedName()} disabled>Select a repository</option>
            </Show>
            <For each={repositories()}>{(name) => <option value={name} selected={name === selectedName()}>{name}</option>}</For>
          </select>
        </label>
        <button type="button" onClick={read.retry}>Refresh progress</button>
        <span class="identity">Identity <strong>{identity}</strong></span>
        <button type="button" onClick={props.disconnect}>Change connection</button>
      </div>
      <p class="read-updated">Last observed <ObservedTime date={observedAt()} /></p>
      <Show when={!online() || read.error()}>
        <p class="read-error" role="alert">{online() ? read.error() : "Connection is offline."}{read.data() ? " Showing the last observation." : ""}</p>
      </Show>
      <Show when={!read.data() && !stale()}><p role="status">Loading progress…</p></Show>
      <Show when={overview()}>{(status) => (
        <p class="progress-slots">Run slots for {identity} <strong>{status().sessions
          ? `${status().sessions!.held} of ${status().sessions!.limit} in use` : UNAVAILABLE}</strong></p>
      )}</Show>
      <Show when={repo()} fallback={<Show when={read.data()}><p>{selectedName()
        ? "This repository is unavailable in this identity." : "No repositories are served for this identity."}</p></Show>}>
        {(repository) => (
          <div class="progress-grid">
            <section class="progress-panel progress-verifications" aria-labelledby="progress-verifications">
              <h2 id="progress-verifications">{RECENT_VERIFICATIONS}</h2>
              <Show when={verifications().size} fallback={<p>{recent() ? "No recent verifications." : UNAVAILABLE}</p>}>
                <ul class="progress-list"><For each={[...verifications().keys()]}>{(key) => (
                  <Show when={verifications().get(key)}>{(run) => (
                    <li><ItemLink item={run().item} /> · <strong>{verificationResult[run().result]}</strong>
                      {" · "}Attempt {run().attempt}, run {run().run}
                      {" · Ended "}<ObservedTime date={dateOf(run().ended_ms)} />
                      <Show when={run().duration_ms != null}>
                        {" · "}<Elapsed seconds={Math.floor(run().duration_ms! / 1000)} />
                      </Show>
                      {" "}<TimelineLink item={run().item} />
                    </li>
                  )}</Show>
                )}</For></ul>
              </Show>
            </section>
            <BatchVerification verification={overview()?.progress?.batch_verification} />
            <section class="progress-panel" aria-labelledby="progress-current">
              <h2 id="progress-current">Current work</h2>
              <Show when={current()} fallback={<p>{repository().state === "idle" ? "Idle" : UNAVAILABLE}</p>}>
                {(active) => (<>
                  <dl class="progress-facts">
                    <dt>Active card</dt><dd><ItemLink item={active().item} title={board()?.active?.title} /></dd>
                    <dt>Phase</dt><dd>{label(active().state)}</dd>
                    <dt>Elapsed in phase</dt><dd><Elapsed seconds={elapsed()} /></dd>
                    <dt>Attempt</dt><dd>{active().attempt > 0 ? active().attempt : UNAVAILABLE}</dd>
                    <dt>Effective model</dt><dd>{overview()?.progress?.model || UNAVAILABLE}</dd>
                    <Show when={active().detail}><dt>Reason</dt><dd>{label(active().detail!)}</dd></Show>
                    <Show when={active().waiting?.length}>
                      <dt>Waiting for resources</dt><dd>{active().waiting!.map(({ resource }) => resource).join(", ")}</dd>
                    </Show>
                  </dl>
                  <TimelineLink item={active().item} />
                </>)}
              </Show>
              <dl class="progress-facts">
                <dt>Repository slot</dt><dd>{repository().slot === "held" ? "Held"
                  : waitReason() === "slot" ? "Waiting for a run slot"
                  : waitReason() === "next_tick" ? "Available at last observation" : UNAVAILABLE}</dd>
                <dt>Latest verdict</dt>
                <dd><Show when={repository().last_verdict} fallback={UNAVAILABLE}>{(verdict) => (
                  <>{label(verdict().result)} · <ItemLink item={verdict().item} /> · attempt {verdict().attempt}, run {verdict().run}</>
                )}</Show></dd>
                <dt>Hold</dt><dd>{reportedHold()}</dd>
              </dl>
            </section>
            <section class="progress-panel" aria-labelledby="progress-queue">
              <h2 id="progress-queue">Queue</h2>
              <Show when={queueControl()}>{(control) => (
                <>
                  <p>{control().paused ? "Repository queue paused." : "Repository queue unpaused."}
                    <Show when={remainingHold(control())}>{(hold) => <> {hold()} still blocks admission.</>}</Show>
                  </p>
                  <button type="button" aria-disabled={queueDisabled()} onClick={(event) => {
                    if (queueDisabled()) return;
                    setQueueMessage(undefined);
                    setConfirmation({ repo: control().repo, pause: !control().paused, trigger: event.currentTarget });
                  }}>{actionLabel(!control().paused)}</button>
                </>
              )}</Show>
              <Show when={queueMessage()}>{(message) => (
                <p classList={{ "read-error": message().error }} role={message().error ? "alert" : "status"}>{message().text}</p>
              )}</Show>
              <dl class="progress-facts">
                <dt>Ready status</dt>
                <dd><For each={next() ? [next()!] : []}>{(card) => (
                  <><ItemLink item={`${selectedName()}#${card}`} /> · </>
                )}</For>{waitLabel[waitReason()]}</dd>
                <dt>Attention</dt><dd>{board()?.attention.total ?? UNAVAILABLE}</dd>
                <dt>Latest Done card</dt>
                <dd><Show when={board()?.done.rows[0]} fallback={board() ? "No Done cards" : UNAVAILABLE}>{(card) => (
                  <><BoardCard card={card().card} title={card().title} /> · <ObservedTime date={dateOf(card().completed_ms)} /></>
                )}</Show></dd>
              </dl>
              <h3>Last reported dependency and probe waits</h3>
              <Show when={waits().size} fallback={<p>None reported by the scheduler.</p>}>
                <ul class="progress-list"><For each={[...waits().keys()]}>{(item) => (
                  <ReportedWait item={item} />
                )}</For></ul>
              </Show>
              <h3>Ready rank</h3>
              <Show when={board()?.ready} fallback={<p>{UNAVAILABLE}</p>}>{(ready) => (
                <Show when={ready().total > 0} fallback={<p>No Ready cards.</p>}>
                  <p>{ready().rows.length} of {ready().total} in board order</p>
                  <ol class="progress-list"><For each={ready().rows.map(({ card }) => card)}>{(card) => (
                    <li><BoardCard card={card} /><Show when={dependency(card)}> · Waiting on dependencies</Show></li>
                  )}</For></ol>
                </Show>
              )}</Show>
            </section>
          </div>
        )}
      </Show>
      <Show when={confirmation()}>{(action) => {
        let cancel!: HTMLButtonElement;
        return <DashboardDialog label="progress-queue-confirm" description="progress-queue-description" element={(dialog) => queueDialog = dialog}
          initialFocus={() => cancel.focus()} dismiss={() => { if (!writing()) closeConfirmation(); }}>
          <h2 id="progress-queue-confirm">{actionLabel(action().pause)} {action().repo}?</h2>
          <p id="progress-queue-description">{action().pause
            ? "Any active attempt can finish. New work waits for this repository to be resumed."
            : "This clears the repository pause. Any other hold still blocks admission."}</p>
          <div class="card-actions">
            <button ref={cancel} type="button" aria-disabled={writing()} onClick={() => { if (!writing()) closeConfirmation(); }}>Cancel</button>
            <button type="button" aria-disabled={queueDisabled()} onClick={() => void confirmQueueChange()}>
              {writing() ? "Submitting…" : actionLabel(action().pause)}
            </button>
          </div>
        </DashboardDialog>;
      }}</Show>
    </div>
  );
}

function BatchVerification(props: { verification?: ProgressBatchVerification }) {
  const currentState = (status: ProgressBatchVerification) => {
    // Mutant (`mutant_next_batch_dashboard_labels_old_pass_current`): a historical pass certifies the current tip.
    if (TEST_MUTANT === "mutant_next_batch_dashboard_labels_old_pass_current" && status.last_successful_commit) return "Passed";
    return status.check && status.check.commit === status.current_commit ? batchState[status.check.state.type] : "Unverified";
  };
  const duration = (attempt: BatchCheckView) => {
    if (attempt.started_ms != null && attempt.ended_ms != null && attempt.ended_ms >= attempt.started_ms) {
      return Math.floor((attempt.ended_ms - attempt.started_ms) / 1000);
    }
  };
  return (
    <section class="progress-panel progress-batch" aria-labelledby="progress-batch">
      <h2 id="progress-batch">Full post-batch check</h2>
      <Show when={props.verification} fallback={<p>{UNAVAILABLE}</p>}>{(status) => (
        <dl class="progress-facts">
          <dt>Recipe</dt><dd>{status().enabled ? "Enabled" : "Disabled"}</dd>
          <dt>Last observed local tip</dt>
          <dd><span role="status"><Show when={status().current_commit} fallback={UNAVAILABLE}>{(commit) => (
            <><CommitId commit={commit()} /> · {currentState(status())}</>
          )}</Show></span></dd>
          <dt>Latest attempt</dt>
          <dd><span role="status"><Show when={status().last_attempt} fallback="No full check recorded">{(attempt) => (
            <><CommitId commit={attempt().commit} /> · {batchState[attempt().state.type]}</>
          )}</Show></span></dd>
          <Show when={status().last_attempt}>{(attempt) => (
            <>
              <dt>Queued at</dt><dd><ObservedTime date={dateOf(attempt().queued_ms)} /></dd>
              <Show when={dateOf(attempt().started_ms)}>{(date) => (
                <><dt>Started at</dt><dd><ObservedTime date={date()} /></dd></>
              )}</Show>
              <Show when={dateOf(attempt().ended_ms)}>{(date) => (
                <><dt>Ended at</dt><dd><ObservedTime date={date()} /></dd></>
              )}</Show>
              <Show when={duration(attempt()) !== undefined}>
                <dt>Duration</dt><dd><Elapsed seconds={duration(attempt())} /></dd>
              </Show>
              <Show when={attempt().diagnostic}>{(diagnostic) => (
                <><dt>Check diagnostic</dt><dd>{diagnostic()}</dd></>
              )}</Show>
            </>
          )}</Show>
          <Show when={status().last_successful_commit && status().last_successful_commit !== status().current_commit
            ? status().last_successful_commit : undefined}>{(commit) => (
            <><dt>Last passed commit</dt><dd><CommitId commit={commit()} /></dd></>
          )}</Show>
        </dl>
      )}</Show>
    </section>
  );
}

function CommitId(props: { commit: string }) {
  return <code title={props.commit}>{props.commit.slice(0, 12)}</code>;
}

function itemNumber(repo: string, item?: string) {
  if (!item) return;
  const card = Number(item.slice(repo.length + 1));
  if (item === `${repo}#${card}` && Number.isSafeInteger(card) && card > 0) return card;
}

function CardLink(props: { repo: string; card: number; title?: string; followRoute: FollowRoute; fallbackFocus: (hash: string) => void }) {
  let link!: HTMLAnchorElement;
  onCleanup(() => {
    if (document.activeElement === link) queueMicrotask(() => {
      if (document.activeElement === document.body) props.fallbackFocus(link.hash);
    });
  });
  return <a ref={link} href={progressHash(props.repo, props.card)} onClick={props.followRoute}
    aria-haspopup="dialog">#{props.card}{props.title ? ` ${props.title}` : ""}</a>;
}

function label(value?: string | null) {
  return value ? value[0].toUpperCase() + value.slice(1).replaceAll("_", " ") : "";
}

export function dateOf(ms?: number | null) {
  if (ms == null || ms <= 0) return;
  const date = new Date(ms);
  if (Number.isFinite(date.getTime())) return date;
}

export function ObservedTime(props: { date?: Date; fallback?: string }) {
  return <Show when={props.date} fallback={props.fallback ?? UNAVAILABLE}>{(date) => (
    <time datetime={date().toISOString()}>{date().toLocaleString()}</time>
  )}</Show>;
}

function Elapsed(props: { seconds?: number }) {
  const seconds = () => props.seconds ?? 0;
  // Mutant (`mutant_follow_progress_invents_eta`): invent an ETA when elapsed time is unavailable.
  const fallback = TEST_MUTANT === "mutant_follow_progress_invents_eta" ? "About 10 min remaining" : UNAVAILABLE;
  return <Show when={props.seconds !== undefined} fallback={fallback}>
    <time datetime={`PT${seconds()}S`}>{elapsedLabel(seconds())}</time>
  </Show>;
}

function elapsedLabel(seconds: number) {
  const hours = Math.floor(seconds / 3600);
  const minutes = Math.floor(seconds / 60) % 60;
  const secs = seconds % 60;
  return `${hours ? `${hours} h ` : ""}${hours || minutes ? `${minutes} min ` : ""}${secs} s`;
}
