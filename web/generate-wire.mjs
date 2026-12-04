import { readFile, writeFile } from "node:fs/promises";
import { resolve } from "node:path";
import { compile } from "json-schema-to-typescript";

const source = process.env.BOSUN_WEB_SOURCE ?? import.meta.dirname;
const schema = JSON.parse(
  await readFile(resolve(source, "../schema/bosun-api.schema.json"), "utf8"),
);
const writeFields = {
  "card.new": ["identity", "repo", "title", "body"],
  "card.edit": ["identity", "card", "title", "body"],
  "card.move": ["identity", "card", "column"],
  "card.rank": ["identity", "card", "guard"],
  "card.place": ["identity", "card", "source", "source_guard", "column", "target", "ready_preview_guard"],
  "card.archive": ["identity", "card", "archived", "guard"],
};
const methods = [
  "hello", "card.list", "card.page", "card.show", "card.blocker_chain", "card.ready_preview", "card.attempt_timeline",
  "tokens.by_model", "tokens.usage", "tokens.pace", "status.overview", "reflect.get",
  "cleanup.inventory", "cleanup.apply",
  "notify.channel.status", "notify.telegram.health", "notify.routing.preview", "notify.history",
  "repo.settings.get", "repo.settings.preview", "repo.settings.apply",
  "progress.pause", "progress.resume",
  "identity.model_default.get", "identity.model_default.preview", "identity.model_default.apply",
  ...Object.keys(writeFields),
];
// Export the history cap for runtime checks while keeping the generated array type readable.
const historyEntries = schema.$defs.NotificationHistory.properties.entries;
const historyLimit = historyEntries.maxItems;
delete historyEntries.maxItems;
// The web reflection uses the same fields as the local API, with a smaller response shape.
const reflectFields = {
  ReflectGroup: [
    "repo", "provider", "items", "attempts", "timed_attempts", "wall_ms", "parked_ms", "other_ms",
    "steps", "session", "session_reason", "tokens", "slowest",
  ],
  ReflectStep: ["step", "attempts", "total_ms", "median_ms", "p90_ms"],
  ReflectSession: ["tools_ms", "model_ms", "subagent_ms", "untimed_calls"],
  ReflectTokens: ["eqv_per_attempt_median"],
};
for (const [name, fields] of Object.entries(reflectFields)) {
  const definition = schema.$defs[name];
  definition.properties = Object.fromEntries(fields.map((field) => [field, definition.properties[field]]));
  definition.required = definition.required.filter((field) => fields.includes(field));
  delete definition.description;
}
schema.$defs.Reflect.properties.repositories = { type: "array", items: { type: "string" } };
schema.$defs.Reflect.required.push("repositories");
// The web overview may include the observations for one selected repository.
schema.$defs.RecentVerification = {
  type: "object",
  description: "One completed verdict run, with the stored result and measured duration when available.",
  required: ["item", "attempt", "run", "result", "ended_ms", "duration_ms"],
  additionalProperties: false,
  properties: {
    item: { type: "string" },
    attempt: { type: "integer" },
    run: { type: "integer" },
    result: { enum: ["pass", "fail", "timeout", "unready"] },
    ended_ms: { type: "integer" },
    duration_ms: { type: ["integer", "null"] },
  },
};
schema.$defs.ProgressBatchVerification = {
  type: "object",
  description: "Full post-batch verification for the selected repository.",
  required: ["enabled", "current_commit", "check", "last_attempt", "last_successful_commit"],
  additionalProperties: false,
  properties: {
    enabled: { type: "boolean", description: "Whether the daemon has a recipe configured." },
    current_commit: { type: ["string", "null"], description: "Last observed local landing tip, or null when unavailable." },
    check: {
      description: "The attempt for the exact current commit, if any.",
      anyOf: [{ $ref: "#/$defs/BatchCheckView" }, { type: "null" }],
    },
    last_attempt: { anyOf: [{ $ref: "#/$defs/BatchCheckView" }, { type: "null" }] },
    last_successful_commit: { type: ["string", "null"] },
  },
};
schema.$defs.ReadyWait = {
  type: "object",
  description: "Ready work observed by the selected repository's scheduler.",
  required: ["reason", "candidate", "dependencies", "valid_for_ms"],
  additionalProperties: false,
  properties: {
    reason: { enum: ["manual_pause", "hold", "active", "slot", "dependencies", "next_tick", "no_candidate", "stale", "unavailable"] },
    candidate: { type: ["integer", "null"] },
    dependencies: { type: "array", description: "Up to 20 dependency-blocked card numbers, in board order.", items: { type: "integer" } },
    valid_for_ms: { type: ["integer", "null"], description: "Remaining freshness of a completed poll when the daemon answered." },
  },
};
schema.$defs.Overview.properties.progress = {
  title: "ProgressObservation",
  type: "object",
  required: ["repo"],
  additionalProperties: false,
  properties: {
    repo: { type: "string" },
    model: { type: ["string", "null"] },
    next_ready: { type: ["integer", "null"] },
    ready_wait: { $ref: "#/$defs/ReadyWait" },
    queue_control: { $ref: "#/$defs/RepoPauseState" },
    batch_verification: { $ref: "#/$defs/ProgressBatchVerification" },
    recent_verifications: {
      description: "The selected repository's completed verdict runs, newest first.",
      type: "array",
      maxItems: 5,
      items: { $ref: "#/$defs/RecentVerification" },
    },
  },
};
const properties = Object.fromEntries(
  methods.map((name) => {
    const { params, result } = schema["x-methods"][name];
    const fields = writeFields[name];
    let browserParams = params;
    if (name === "status.overview") {
      browserParams = {
        type: "object",
        required: ["identity"],
        additionalProperties: false,
        properties: { identity: { type: "string" }, progress_repo: { type: "string" } },
      };
    }
    if (fields) {
      const definition = schema.$defs[params.$ref.split("/").at(-1)];
      browserParams = {
        type: "object",
        required: definition.required.filter((field) => fields.includes(field)),
        additionalProperties: false,
        properties: Object.fromEntries(fields.map((field) => [field, definition.properties[field]])),
      };
      if (name === "card.new") {
        browserParams.properties.request_key = { type: "string" };
      }
      if (name === "card.move") {
        browserParams.properties.column = { enum: ["Backlog", "Ready"] };
      }
      if (name === "card.rank") {
        browserParams.required.push("guard");
        browserParams.properties.guard = { $ref: "#/$defs/CardRankGuard" };
      }
      if (name === "card.archive") {
        browserParams.required.push("guard");
        browserParams.properties.guard = { type: "string" };
      }
    }
    return [
      name,
      {
        type: "object",
        required: ["params", "result"],
        additionalProperties: false,
        properties: { params: browserParams, result },
      },
    ];
  }),
);
const types = (await compile(
  {
    $defs: schema.$defs,
    type: "object",
    required: methods,
    additionalProperties: false,
    properties,
  },
  "BoardRpc",
  {
    $refOptions: { resolve: { external: false } },
    additionalProperties: false,
    unreachableDefinitions: false,
    bannerComment: "// Generated from schema/bosun-api.schema.json by cargo xtask web --gen-wire.",
  },
)) + `\nexport const NOTIFICATION_HISTORY_LIMIT = ${historyLimit};\n`;

const output = resolve(source, "src/wire.ts");
if (process.argv.includes("--check")) {
  const committed = await readFile(output, "utf8").catch((error) => {
    if (error.code !== "ENOENT") throw error;
    return "";
  });
  if (committed.replaceAll("\r\n", "\n") !== types) {
    throw new Error("web/src/wire.ts has drifted; run cargo xtask web --gen-wire");
  }
} else {
  await writeFile(output, types);
}
