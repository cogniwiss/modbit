/**
 * PX-230 (PX-E2E-230) on the packaged app: the Core it carries takes the harness configuration its operator names. The
 * built-in one; one that changes a single segment, which reaches the model and changes nothing else that is fixed; and one
 * with an entry outside the surface, under which that Core does not start. The byte comparison with the build before the
 * configuration is the Core's own suite (px_230_harness_configuration.rs); only the model is scripted here.
 */
import { expect, test } from "@playwright/test";
import { spawnSync } from "node:child_process";
import { mkdtempSync, readdirSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import type { AddressInfo } from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { packagedExecutable } from "./packaged-app.js";
import { runTask } from "./support/new-task.ts";
import { closeApp, launch, makeRepo } from "./support/ui-harness.ts";

type Body = { tools: unknown; messages: { role: string; content: string }[] };

/** A model that records each request and completes the task. */
async function recordingModel() {
  const seen: Body[] = [];
  const server = createServer((req, res) => {
    let text = "";
    req.on("data", (d: Buffer) => (text += d.toString("utf8")));
    req.on("end", () => {
      const n = seen.push(JSON.parse(text) as Body);
      const call =
        n === 1
          ? { name: "plan.update", args: { outcome: "answered", expected_files: [], protected_effects: [] } }
          : { name: "task.complete", args: { summary: "answered", self_review: { findings: [] } } };
      const frame = (delta: unknown, finish: string | null, usage?: unknown) =>
        `data: ${JSON.stringify({ id: "c", model: "scripted-1", choices: [{ index: 0, delta, finish_reason: finish }], ...(usage ? { usage } : {}) })}\n\n`;
      res.writeHead(200, { "content-type": "text/event-stream" });
      res.write(frame({ tool_calls: [{ index: 0, id: `call_${n}`, type: "function", function: { name: call.name, arguments: JSON.stringify(call.args) } }] }, null));
      res.write(frame({}, "tool_calls", { prompt_tokens: 1000, completion_tokens: 10 }));
      res.end("data: [DONE]\n\n");
    });
  });
  await new Promise<void>((done) => server.listen(0, "127.0.0.1", done));
  return { seen, server, url: `http://127.0.0.1:${(server.address() as AddressInfo).port}` };
}

function configuration(entries: object): string {
  const path = join(mkdtempSync(join(tmpdir(), "modbit-harness-")), "harness.json");
  writeFileSync(path, JSON.stringify({ schema_version: 1, version: "t", ...entries }));
  return path;
}

/** The first request the packaged app's Core sends for a task. */
async function firstRequest(env: Record<string, string>): Promise<Body> {
  const model = await recordingModel();
  const repo = makeRepo(mkdtempSync(join(tmpdir(), "modbit-harness-repo-")));
  const { app, page } = await launch(mkdtempSync(join(tmpdir(), "modbit-harness-data-")), { env: { MODBIT_OPENAI_BASE_URL: model.url, ...env } });
  try {
    // Not startAndOpen: a fast task is under review, its conversation gone, before that has seen it load (hosted Linux).
    await runTask(page, "Explain the repository", repo);
    await expect.poll(() => model.seen.length, { timeout: 60_000 }).toBeGreaterThan(0);
    return model.seen[0]!;
  } finally {
    await closeApp(app);
    model.server.close();
  }
}

test("PX-230: the packaged Core runs under the built-in harness, and a changed segment reaches the model alone", async () => {
  const builtIn = await firstRequest({});
  const changed = await firstRequest({ MODBIT_HARNESS_CONFIG: configuration({ prompt: { state_heading: "State now:" } }) });
  expect(builtIn.messages.at(-1)!.content).toContain("Current run state (it changes every turn; the conversation above is the stable record):");
  expect(changed.messages.at(-1)!.content.startsWith("State now:")).toBe(true);
  expect(changed.tools).toEqual(builtIn.tools);
  expect(changed.messages.length).toBe(builtIn.messages.length);
  expect(changed.messages.slice(0, 2)).toEqual(builtIn.messages.slice(0, 2));
});

test("PX-230: the packaged Core does not start under a configuration with an entry outside the surface", async () => {
  const { resources } = packagedExecutable();
  const data = mkdtempSync(join(tmpdir(), "modbit-harness-refused-"));
  const core = spawnSync(join(resources, process.platform === "win32" ? "modbit-core.exe" : "modbit-core"), ["--data-dir", data], {
    encoding: "utf8",
    timeout: 60_000,
    env: { ...process.env, MODBIT_HARNESS_CONFIG: configuration({ prompt: { state_heading: "Taken:" }, policy: { shell: "allow" } }) },
  });
  expect(core.error, "it exits by itself").toBeUndefined();
  expect(core.status).not.toBe(0);
  expect(core.stderr).toContain("is refused");
  expect(core.stderr).toContain("policy");
  expect(core.stdout).not.toContain("endpoint");
  expect(readdirSync(data), "nothing was opened").toEqual([]);
});
