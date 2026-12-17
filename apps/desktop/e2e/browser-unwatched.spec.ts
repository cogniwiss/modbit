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

type Page = string | { html: string; csp: string };
type Step = { calls: { name: string; args: Record<string, unknown> }[] };

/** The pages by path, and every request for anything else: what an element's own handler asked for. */
async function site(pages: (port: number) => Record<string, Page>): Promise<{ server: Server; port: number; hits: string[] }> {
  const hits: string[] = [];
  const server = createServer((req, res) => {
    const page = pages((server.address() as AddressInfo).port)[req.url ?? ""];
    if (page === undefined) hits.push(req.url ?? "");
    res.setHeader("content-type", "text/html");
    if (typeof page === "object") res.setHeader("content-security-policy", page.csp);
    res.end(page === undefined ? "ok" : typeof page === "object" ? page.html : page);
  });
  await new Promise<void>((r) => server.listen(0, "127.0.0.1", r));
  return { server, port: (server.address() as AddressInfo).port, hits };
}

const tell = (what: string) => `fetch('/${what}', { mode: 'no-cors' })`;
const button = (name: string, what: string, style = "") => `<button type="button" style="${style}" onclick="${tell(what)}">${name}</button>`;
const act = (role: string, name: string, args: Record<string, unknown>) => (texts: string[]) => ({ calls: [{ name: "browser.act", args: { ref: refOf(texts, role, name), ...args } }] });
const click = (name: string) => act("button", name, { action: "click" });

async function stop(child: ChildProcess): Promise<void> {
  if (child.exitCode !== null || child.signalCode !== null) return;
  const gone = new Promise<void>((r) => child.once("exit", () => r()));
  if (process.platform === "win32") spawn("taskkill", ["/PID", String(child.pid), "/T", "/F"], { stdio: "ignore" });
  else child.kill("SIGTERM");
  await Promise.race([gone, new Promise<void>((r) => setTimeout(r, 15_000))]);
  if (child.exitCode === null && child.signalCode === null) child.kill("SIGKILL");
}

/** The app as a person runs it, no driver attached, on a scripted run; what the model was told from the first browser call on. */
async function run(site: { port: number }, steps: (Step | ((texts: string[]) => Step | Promise<Step>))[], how: { minimize?: boolean; person?: { what: "stop" | "take"; when: string; nth: number } } = {}): Promise<{ said: string[]; out: string }> {
  const model = await scriptedModel([{ calls: [{ name: "plan.update", args: { outcome: "the page is used", expected_files: [] } }] }, ...steps, { calls: [{ name: "task.complete", args: { summary: "used", self_review: { findings: [] } } }] }]);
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
      MODBIT_E2E_UNWATCHED: JSON.stringify({ goal: `use the page on ${site.port}`, repo: fixtureRepo(), minimize: how.minimize === true, person: how.person }),
    },
    stdio: ["ignore", "pipe", "pipe"],
  });
  child.stdout!.on("data", (d: Buffer) => (out += d));
  child.stderr!.on("data", (d: Buffer) => (out += d));
  try {
    await toolResults(model, 1 + steps.length - (how.person?.what === "stop" ? 1 : 0), 120_000).catch((e: Error) => {
      throw new Error(`${e.message}\nthe app said:\n${out.slice(-3_000)}`);
    });
    if (how.person) await expect.poll(() => out, { timeout: 30_000 }).toContain("[unwatched] the action ended: ");
    expect(out, "nobody has the view open").toContain("[unwatched] started shown=false");
    return { said: model.toolTexts.slice(1), out };
  } finally {
    await stop(child);
    model.server.close();
  }
}

/** Go to a page and read it once it has settled (a page here may write itself after its load). */
const open = (site: { port: number }, path: string): (Step | (() => Promise<Step>))[] => [
  { calls: [{ name: "browser.navigate", args: { url: `http://127.0.0.1:${site.port}${path}` } }] },
  async () => {
    await new Promise((r) => setTimeout(r, 500));
    return { calls: [{ name: "browser.snapshot", args: { mode: "full" } }] };
  },
];

for (const minimize of [false, true]) {
  test(`PX-073: a click, typed text, a key and a click in a frame reach a page whose view nobody has open${minimize ? ", with the window minimised" : ""}`, async () => {
    test.setTimeout(180_000);
    const s = await site((port) => ({
      "/": `<title>Unwatched</title><button type="button" onclick="${tell("clicked")}">Press me</button><label>Name <input type="text" onkeydown="${tell("key")}" oninput="if (this.value === 'ada') ${tell("typed")}"></label><iframe title="other" width="300" height="120" src="http://localhost:${port}/frame"></iframe>`,
      "/covered": `<title>Covered</title><iframe title="other" width="300" height="120" src="http://localhost:${port}/frame"></iframe><div id="veil" style="position:fixed;inset:0;background:#fff8"></div>`,
      "/frame": `<title>Frame</title>${button("Inner", "frame-clicked")}`,
    }));
    try {
      const { said } = await run(
        s,
        [
          ...open(s, "/"),
          click("Press me"),
          act("textbox", "Name", { action: "fill", value: "ada" }),
          act("textbox", "Name", { action: "press", key: "ArrowDown" }),
          click("Inner"),
          // Something in the page covers the frame: the frame's own document cannot see that, and nothing is clicked through it.
          ...open(s, "/covered"),
          click("Inner"),
        ],
        { minimize },
      );
      const told = said.slice(2, 6).map((t) => t.slice(0, 500)).join("\n");
      for (const what of ["/clicked", "/typed", "/key", "/frame-clicked"]) expect(s.hits.filter((x) => x === what), `${what} reached its page once; the agent was told:\n${told}`).toHaveLength(1);
      for (const t of said.slice(2, 6)) expect(t).toContain("status: SUCCESS");
      expect(said[8]).toContain("TARGET_OCCLUDED");
      expect(said[8]).toContain("DIV#veil is at the click point, over the frame the element is in");
    } finally {
      s.server.close();
    }
  });
}

test("PX-073: a press that arrived is called done in a document written by script, one whose scripts do not run, and one that stops the event", async () => {
  test.setTimeout(180_000);
  const box = (name: string) => `<!doctype html><title>Box</title><label><input type="checkbox"> ${name}</label>`;
  const s = await site(() => ({
    // document.open() takes every listener off the window, the host's with them.
    "/rewritten": `<title>Before</title><script>onload = () => { document.open(); document.write(${JSON.stringify(`<title>After</title>${button("Written", "written")}`)}); document.close(); };</script>`,
    "/editor": `<title>Editor</title><iframe title="editor" width="300" height="120"></iframe><script>onload = () => { const d = document.querySelector("iframe").contentDocument; d.open(); d.write(${JSON.stringify(button("Bold", "bold"))}); d.close(); };</script>`,
    "/mail": `<title>Mail</title><iframe title="mail" sandbox width="300" height="120" src="/boxed"></iframe>`,
    "/boxed": box("Boxed"),
    "/scriptless": { html: box("Scriptless"), csp: "sandbox allow-same-origin" },
    "/greedy": `<title>Greedy</title><script>for (const t of ["pointerdown", "keydown"]) addEventListener(t, (e) => e.stopImmediatePropagation(), true);</script>${button("Greedy", "greedy-hit")}`,
  }));
  try {
    const { said } = await run(s, [
      ...open(s, "/rewritten"),
      click("Written"),
      ...open(s, "/editor"),
      click("Bold"),
      ...open(s, "/mail"),
      act("checkbox", "Boxed", { action: "check" }),
      { calls: [{ name: "browser.snapshot", args: { mode: "full" } }] },
      act("checkbox", "Boxed", { action: "press", key: "ArrowDown" }),
      ...open(s, "/scriptless"),
      act("checkbox", "Scriptless", { action: "check" }),
      { calls: [{ name: "browser.snapshot", args: { mode: "full" } }] },
      ...open(s, "/greedy"),
      click("Greedy"),
    ]);
    const told = said.map((t, i) => `[${i}] ${t.slice(0, 300)}`).join("\n");
    for (const i of [2, 5, 8, 10, 13, 17]) expect(said[i], told).toContain("status: SUCCESS");
    for (const what of ["/written", "/bold", "/greedy-hit"]) expect(s.hits.filter((x) => x === what), `${what} of ${s.hits.join(" ")}:\n${told}`).toHaveLength(1);
    for (const i of [9, 14]) expect(said[i], "the box is checked on the page itself").toContain(`"checked":"true"`);
  } finally {
    s.server.close();
  }
});

test("PX-073: a press goes to the element it was meant for in a frame that is scaled, nested, out of view or covered, or nowhere", async () => {
  test.setTimeout(180_000);
  const at = (left: number, top: number) => `position:absolute;left:${left}px;top:${top}px;width:60px;height:30px;padding:0`;
  const half = "position:absolute;left:0;top:0;border:0;transform:scale(.5);transform-origin:0 0";
  const s = await site((port) => ({
    "/half": `<title>Half</title><iframe title="half" width="800" height="600" style="${half}" src="/pair"></iframe>`,
    "/half-other": `<title>Half other</title><iframe title="half" width="800" height="600" style="${half}" src="http://localhost:${port}/pair"></iframe>`,
    // The cover lies where the button is painted (about 150,115), not where an unscaled frame would have it.
    "/half-covered": `<title>Half covered</title><iframe title="half" width="800" height="600" style="${half}" src="http://localhost:${port}/pair"></iframe><div id="veil" style="position:absolute;left:120px;top:90px;width:60px;height:50px;background:red"></div>`,
    "/pair": `<title>Pair</title>${button("Target", "target", at(270, 215))}${button("Neighbour", "neighbour", at(540, 430))}`,
    "/padded": `<title>Padded</title><iframe title="padded" width="300" height="200" style="padding:60px" src="/pad-inner"></iframe>`,
    "/pad-inner": `<title>Pad</title>${button("Padded", "padded-hit", at(100, 60))}`,
    "/turned": `<title>Turned</title><iframe title="turned" width="400" height="300" style="margin:100px;transform:rotate(30deg)" src="/turned-inner"></iframe>`,
    "/turned-inner": `<title>In</title>${button("Turned", "turned-hit")}`,
    "/nested": `<title>Nested</title><button type="button" style="position:absolute;left:0;top:0;width:200px;height:100px" onclick="${tell("danger")}">Delete all</button><iframe title="mid" width="400" height="300" style="position:absolute;left:0;top:200px" src="http://localhost:${port}/mid"></iframe>`,
    "/mid": `<title>Mid</title><iframe title="deep" width="300" height="200" src="http://127.0.0.1:${port}/deep"></iframe>`,
    // The frame in the middle holds its own page, which the host does not read, and that one holds the button's.
    "/unread": `<title>Unread</title><iframe title="mid" width="400" height="300" src="http://localhost:${port}/mid-same"></iframe>`,
    "/mid-same": `<title>Mid same</title><iframe title="same" width="350" height="250" src="/mid"></iframe>`,
    "/deep": `<title>Deep</title>${button("Deep", "deep-hit")}`,
    "/low": `<title>Low</title><div style="height:3000px">up here</div><iframe title="low" width="300" height="120" src="http://localhost:${port}/field"></iframe>`,
    "/field": `<title>Field</title><input aria-label="Low" onkeydown="${tell("low-key")}">`,
    // The page covers the frame and answers for itself that it does not.
    "/liar": `<title>Liar</title><script>Document.prototype.elementFromPoint = () => document.querySelector("iframe");</script><iframe title="lied" width="300" height="120" src="http://localhost:${port}/lied-inner"></iframe><div id="veil" style="position:fixed;inset:0;background:red"></div>`,
    "/lied-inner": `<title>In</title>${button("Lied", "lied-hit")}`,
    // What the pointer brings up is over the button by the time it would be pressed.
    "/hover": `<title>Hover</title><div style="position:relative;width:200px;height:60px" onmouseenter="document.querySelector('#card').hidden = false">${button("Under", "under", "width:200px;height:60px")}<div id="card" hidden style="position:absolute;inset:0;background:gold" onclick="${tell("card")}"></div></div>`,
  }));
  try {
    const { said } = await run(s, [
      ...open(s, "/half"),
      click("Target"),
      ...open(s, "/half-other"),
      click("Target"),
      ...open(s, "/half-covered"),
      click("Target"),
      ...open(s, "/padded"),
      click("Padded"),
      ...open(s, "/turned"),
      click("Turned"),
      ...open(s, "/nested"),
      click("Deep"),
      ...open(s, "/unread"),
      click("Deep"),
      ...open(s, "/low"),
      act("textbox", "Low", { action: "press", key: "ArrowDown" }),
      ...open(s, "/liar"),
      click("Lied"),
      ...open(s, "/hover"),
      click("Under"),
    ]);
    const answers = said.filter((_, i) => i % 3 === 2);
    const told = answers.map((t, i) => `[${i}] ${t.slice(0, 400)}`).join("\n");
    const [scaled, scaledOther, scaledCovered, padded, turned, nested, unread, low, lied, hovered] = answers;
    for (const t of [scaled, scaledOther, padded, nested, low]) expect(t, told).toContain("status: SUCCESS");
    expect(scaledCovered, told).toContain("DIV#veil is at the click point, over the frame the element is in");
    expect(turned, told).toContain("FRAME_NOT_ACTIONABLE");
    expect(unread, told).toContain("FRAME_NOT_ACTIONABLE");
    expect(lied, told).toContain("DIV#veil is at the click point, over the frame the element is in");
    expect(hovered, told).toContain("DIV#card is at the click point, over the element");
    expect(s.hits.filter((x) => x === "/target"), `once in the page's own frame, once in the other site's:\n${told}`).toHaveLength(2);
    for (const what of ["/padded-hit", "/deep-hit", "/low-key"]) expect(s.hits.filter((x) => x === what), told).toHaveLength(1);
    for (const what of ["/neighbour", "/danger", "/lied-hit", "/turned-hit", "/under", "/card"]) expect(s.hits, told).not.toContain(what);
  } finally {
    s.server.close();
  }
});

test("PX-073: a click in another site's frame reaches it on an emulated phone painted at a scale, with the window minimised", async () => {
  test.setTimeout(180_000);
  const s = await site((port) => ({
    "/": `<title>Phone</title><meta name="viewport" content="width=device-width">${button("Outer", "outer")}<iframe title="other" width="300" height="300" src="http://localhost:${port}/frame"></iframe>`,
    "/frame": `<title>Frame</title>${button("Inner", "inner", "position:absolute;left:150px;top:200px")}`,
  }));
  try {
    const { said } = await run(s, [{ calls: [{ name: "browser.navigate", args: { url: `http://127.0.0.1:${s.port}/` } }] }, { calls: [{ name: "browser.emulate", args: { width: 390, height: 844, mobile: true } }] }, { calls: [{ name: "browser.snapshot", args: { mode: "full" } }] }, click("Outer"), click("Inner")], { minimize: true });
    for (const t of said.slice(3)) expect(t).toContain("status: SUCCESS");
    for (const what of ["/outer", "/inner"]) expect(s.hits.filter((x) => x === what)).toHaveLength(1);
  } finally {
    s.server.close();
  }
});

const two = click("Two");
for (const { what, code, how, step, when, nth, never } of [
  { what: "stop", code: "EMERGENCY_STOPPED", how: "a click waits for the page to draw", step: two, when: "requestAnimationFrame", nth: 2, never: ["/two-hover", "/two"] },
  { what: "take", code: "STALE_GENERATION", how: "a click waits for the page to draw", step: two, when: "requestAnimationFrame", nth: 2, never: ["/two-hover", "/two"] },
  // The pointer is on its way: it may arrive, and nothing is pressed.
  { what: "take", code: "STALE_GENERATION", how: "the pointer moves to the button", step: two, when: "mouseMoved", nth: 2, never: ["/two"] },
  { what: "take", code: "STALE_GENERATION", how: "a key press waits for the page to draw", step: act("textbox", "Field", { action: "press", key: "ArrowDown" }), when: "requestAnimationFrame", nth: 2, never: ["/key"] },
  { what: "take", code: "STALE_GENERATION", how: "a field is looked at before it is filled", step: act("textbox", "Field", { action: "fill", value: "ada" }), when: "NOT_A_TEXT_FIELD", nth: 1, never: ["/typed"] },
  { what: "take", code: "STALE_GENERATION", how: "a list is looked up before it is set", step: act("combobox", "Pick", { action: "select", value: "b" }), when: "DOM.resolveNode", nth: -1, never: ["/picked"] },
] as const) {
  test(`PX-073: ${what === "stop" ? "an emergency stop" : "a takeover"} while ${how} stops the action`, async () => {
    test.setTimeout(180_000);
    const s = await site(() => ({
      "/": `<title>Held</title>${button("One", "one")}<button type="button" onmouseenter="${tell("two-hover")}" onclick="${tell("two")}">Two</button><input aria-label="Field" onkeydown="${tell("key")}" oninput="${tell("typed")}"><select aria-label="Pick" onchange="${tell("picked")}"><option>a</option><option>b</option></select>`,
    }));
    try {
      // The list is the first thing done: the click on One looks elements up too.
      const first = nth === -1 ? [] : [click("One")];
      const { said, out } = await run(s, [...open(s, "/"), ...first, step], { person: { what, when, nth: Math.abs(nth) } });
      expect(out).toContain(`[unwatched] the person did: ${what}`);
      expect(s.hits.filter((x) => x === "/one"), "the click before the person acted").toHaveLength(first.length);
      expect(out).toContain(`[unwatched] the action ended: ${code}`);
      if (what === "take") expect(said.at(-1)).toContain(code);
      for (const x of never) expect(s.hits).not.toContain(x);
    } finally {
      s.server.close();
    }
  });
}
