import { expect, test } from "@playwright/test";
import { type ChildProcess, spawn } from "node:child_process";
import { mkdtempSync } from "node:fs";
import { createServer, type Server } from "node:http";
import { createRequire } from "node:module";
import type { AddressInfo } from "node:net";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { fixtureRepo, refOf, scriptedModel, toolResults } from "./support/browser-harness.ts";

/**
 * PX-073: the agent's input in a view nobody has open, in the app as a person runs it. The other specs cannot show this: the driver they
 * run under makes every page believe it is focused and visible (support/unwatched-app.cjs), and the hosted packaged runs, where that
 * came too late, saw clicks answered SUCCESS that no page ever got. Here the pages' own requests are the witness.
 */
const here = dirname(fileURLToPath(import.meta.url));
const appDir = resolve(here, "..");
const electronBin = createRequire(import.meta.url)("electron") as unknown as string;
const coreBin = process.env.MODBIT_CORE_BIN ?? resolve(appDir, "..", "..", "target", "debug", process.platform === "win32" ? "modbit-core.exe" : "modbit-core");

async function pages(): Promise<{ server: Server; port: number; hits: string[] }> {
  const hits: string[] = [];
  const server = createServer((req, res) => {
    hits.push(req.url ?? "");
    res.setHeader("content-type", "text/html");
    const port = (server.address() as AddressInfo).port;
    const tell = (what: string) => `fetch('/${what}')`;
    if (req.url === "/") res.end(`<title>Unwatched</title><button type="button" onclick="${tell("clicked")}">Press me</button><label>Name <input type="text" onkeydown="${tell("key")}" oninput="if (this.value === 'ada') ${tell("typed")}"></label><iframe title="other" width="300" height="120" src="http://localhost:${port}/frame"></iframe>`);
    else if (req.url === "/covered") res.end(`<title>Covered</title><iframe title="other" width="300" height="120" src="http://localhost:${port}/frame"></iframe><div id="veil" style="position:fixed;inset:0;background:#fff8"></div>`);
    else if (req.url === "/frame") res.end(`<title>Frame</title><button type="button" onclick="${tell("frame-clicked")}">Inner</button>`);
    else res.end("ok");
  });
  await new Promise<void>((r) => server.listen(0, "127.0.0.1", r));
  return { server, port: (server.address() as AddressInfo).port, hits };
}

async function stop(child: ChildProcess): Promise<void> {
  if (child.exitCode !== null || child.signalCode !== null) return;
  const gone = new Promise<void>((r) => child.once("exit", () => r()));
  if (process.platform === "win32") spawn("taskkill", ["/PID", String(child.pid), "/T", "/F"], { stdio: "ignore" });
  else child.kill("SIGTERM");
  await Promise.race([gone, new Promise<void>((r) => setTimeout(r, 15_000))]);
  if (child.exitCode === null && child.signalCode === null) child.kill("SIGKILL");
}

for (const minimize of [false, true]) {
  test(`PX-073: a click, typed text, a key and a click in a frame reach a page whose view nobody has open${minimize ? ", with the window minimised" : ""}`, async () => {
    test.setTimeout(180_000);
    const site = await pages();
    const act = (role: string, name: string, args: Record<string, unknown>) => (texts: string[]) => ({ calls: [{ name: "browser.act", args: { ref: refOf(texts, role, name), ...args } }] });
    const model = await scriptedModel([
      { calls: [{ name: "plan.update", args: { outcome: "the page is used", expected_files: [] } }] },
      { calls: [{ name: "browser.navigate", args: { url: `http://127.0.0.1:${site.port}/` } }] },
      { calls: [{ name: "browser.snapshot", args: { mode: "full" } }] },
      act("button", "Press me", { action: "click" }),
      act("textbox", "Name", { action: "fill", value: "ada" }),
      act("textbox", "Name", { action: "press", key: "ArrowDown" }),
      act("button", "Inner", { action: "click" }),
      // Something in the page covers the frame: the frame's own document cannot see that, and nothing is clicked through it.
      { calls: [{ name: "browser.navigate", args: { url: `http://127.0.0.1:${site.port}/covered` } }] },
      { calls: [{ name: "browser.snapshot", args: { mode: "full" } }] },
      act("button", "Inner", { action: "click" }),
      { calls: [{ name: "task.complete", args: { summary: "used", self_review: { findings: [] } } }] },
    ]);
    let out = "";
    const child = spawn(electronBin, ["-r", join(here, "support", "unwatched-app.cjs"), join(appDir, "dist", "main", "main.cjs")], {
      env: {
        ...process.env,
        MODBIT_DATA_DIR: mkdtempSync(join(tmpdir(), "modbit-e2e-unwatched-")),
        MODBIT_CORE_BIN: coreBin,
        MODBIT_OPENAI_BASE_URL: model.url,
        OPENAI_API_KEY: "",
        ANTHROPIC_API_KEY: "",
        MODBIT_SUPPRESS_OS_NOTIFICATIONS: "1",
        MODBIT_QUIT_PROMPT: "off",
        MODBIT_BROWSER_ALLOW_TARGETS: "127.0.0.1,localhost",
        MODBIT_BROWSER_ALLOW_SITES: "http://127.0.0.1:*,http://localhost:*",
        MODBIT_E2E_UNWATCHED: JSON.stringify({ goal: "use the page", repo: fixtureRepo(), minimize }),
      },
      stdio: ["ignore", "pipe", "pipe"],
    });
    child.stdout!.on("data", (d: Buffer) => (out += d));
    child.stderr!.on("data", (d: Buffer) => (out += d));
    try {
      await toolResults(model, 10, 120_000).catch((e: Error) => {
        throw new Error(`${e.message}\nthe app said:\n${out.slice(-3_000)}`);
      });
      expect(out, "nobody has the view open").toContain("[unwatched] started shown=false");
      const said = model.toolTexts.slice(3, 7).map((t) => t.slice(0, 500)).join("\n");
      for (const what of ["/clicked", "/typed", "/key", "/frame-clicked"]) expect(site.hits.filter((x) => x === what), `${what} reached its page once; the agent was told:\n${said}`).toHaveLength(1);
      for (const t of model.toolTexts.slice(3, 7)) expect(t).toContain("status: SUCCESS");
      expect(model.toolTexts[9]).toContain("TARGET_OCCLUDED");
      expect(model.toolTexts[9]).toContain("DIV#veil is at the click point, over the frame the element is in");
    } finally {
      await stop(child);
      model.server.close();
      site.server.close();
    }
  });
}
