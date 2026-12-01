import { readFile, writeFile } from "node:fs/promises";
import { resolve } from "node:path";
import { compile } from "json-schema-to-typescript";

const source = process.env.BOSUN_WEB_SOURCE ?? import.meta.dirname;
const schema = JSON.parse(
  await readFile(resolve(source, "../schema/bosun-api.schema.json"), "utf8"),
);
const methods = ["hello", "card.list", "card.show"];
const properties = Object.fromEntries(
  methods.map((name) => {
    const { params, result } = schema["x-methods"][name];
    return [
      name,
      {
        type: "object",
        required: ["params", "result"],
        additionalProperties: false,
        properties: { params, result },
      },
    ];
  }),
);
const types = await compile(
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
);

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
