/**
 * REQ-PX-048 / PX-043 on the real stack: a build that streams live into the
 * Terminal tab, and older output read as OutputRef ranges. The packaged
 * Electron app, a real Core, a real `modbit-execd` with a 1 MiB replay window
 * (so a 3 MiB build drops its head), real PTYs; the scripted model holds the
 * task Running at a gate while the specs use the panel.
 *
 * The live proof is a real build: the TypeScript compiler building a chain of
 * projects in the task's workspace, started by the agent. The history proof is
 * a Node program on a PTY that prints numbered lines in bulk: the lines are
 * numbered so a gap, a repeat or a reordering is visible in the bytes, whatever
 * the platform.
 * Nothing waits for a fixed time: every wait is for a condition the Core or the
 * page reports.
 */
import { expect, test, type ElectronApplication, type Page } from "@playwright/test";
import type { Server } from "node:http";
import { existsSync, mkdirSync, mkdtempSync, writeFileSync } from "node:fs";
import { createRequire } from "node:module";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { ECHO_LOOP, expectTerminals, gate, nodeTerminal, openOwnTerminal, readTerminal, runNodeInOwnTerminal, steppedModel, terminalBuffer, type Step } from "./support/apps-harness.ts";
import { expectTaskState, queueTask, soloPane } from "./support/new-task.ts";
import { accessible, closeApp, launch, makeRepo, MOD, setContentSize } from "./support/ui-harness.ts";

test.describe.configure({ mode: "serial" });

/** One numbered line: 7 digits, a space, 120 x, a line feed (the PTY adds the carriage return). */
const WIDTH = Number(process.env.TERM_HISTORY_WIDTH ?? 120);
const NUMBERED = `String(k).padStart(7,'0')+' '+'x'.repeat(${WIDTH})+'\\n'`;
const lineOf = (k: number) => `${String(k).padStart(7, "0")} ${"x".repeat(WIDTH)}`;
/** Prints `n` numbered lines in bulk, then exits (or, with `stay`, keeps running). */
const flood = (tag: string, n: number, stay: boolean, width = WIDTH) =>
  `const tag='${tag}'; const N=${n}; let i=0; const go=()=>{ let s=''; for(let c=0;c<500&&i<N;c++,i++){ const k=i; s+=${NUMBERED.replace(String(WIDTH), String(width))}; } process.stdout.write(s,()=>{ if(i<N) setImmediate(go); else ${stay ? "setInterval(()=>{},1000)" : "process.exit(0)"}; }); }; go();`;
const ENDED_LINES = 24_000; // about 3.1 MB through a 1 MiB replay window
const RUNNING_LINES = 16_000; // about 2.1 MB
const TALL_LINES = 14_000; // short lines: more than the view's 10 000 lines of scrollback, all inside the replay window (about 0.4 MB)

/** The projects of the real build, each importing the one before it, so the compiler builds them one after another. */
const PROJECTS = 150;
const TSC = join(dirname(createRequire(import.meta.url).resolve("typescript-tsserver/package.json", { paths: [join(import.meta.dirname, "..", "..", "..")] })), "lib", "tsc.js");
const outputOf = (repo: string, i: number) => join(repo, "build", `p${i}`, "out", "index.js");
function writeProjects(repo: string): void {
  writeFileSync(join(repo, ".gitignore"), "out/\n");
  for (let i = 0; i < PROJECTS; i++) {
    const dir = join(repo, "build", `p${i}`);
    mkdirSync(dir, { recursive: true });
    writeFileSync(join(dir, "index.ts"), i === 0 ? "export const v0: number = 0;\n" : `import { v${i - 1} } from "../p${i - 1}/index.js";\nexport const v${i}: number = v${i - 1} + 1;\n`);
    writeFileSync(join(dir, "tsconfig.json"), JSON.stringify({ compilerOptions: { composite: true, module: "nodenext", target: "es2024", strict: true, types: [], outDir: "out" }, files: ["index.ts"], references: i === 0 ? [] : [{ path: `../p${i - 1}` }] }));
  }
}
/** The project numbers the compiler says it is building, in the order they stand in the view (a long line wraps, so line ends are dropped). */
const building = (text: string): number[] => [...text.replace(/\s*\n/g, "").matchAll(/Building project '[^']*\/p(\d+)\/tsconfig\.json'/g)].map((m) => Number(m[1]));

let app: ElectronApplication;
let page: Page;
let server: Server;
let sessionId = "";
let taskId = "";
const modelGate = gate();
const handle = { build: "", ended: "", running: "", tall: "", echo: "" };
let repo = "";

const terminalView = () => page.getByTestId("terminal-view");
const screen = () => page.getByTestId("terminal-screen");
const history = () => page.getByTestId("terminal-history");
const listTerminals = () => page.evaluate((t) => window.modbit.terminalList(t).then((l) => l.terminals), taskId);
const viewOf = async (id: string) => (await listTerminals()).find((t) => t.terminalId === id)!;
const pickTerminal = async (id: string) => {
  await page.locator(`[data-testid="terminal-row"][data-terminal-id="${id}"] [data-testid="terminal-pick"]`).click();
  await expect(terminalView()).toHaveAttribute("data-terminal-id", id);
};

test.beforeAll(async () => {
  repo = mkdtempSync(join(tmpdir(), "modbit-term-history-repo-"));
  writeProjects(repo);
  makeRepo(repo);
  const script: Step[] = [
    { calls: [{ name: "plan.update", args: { outcome: "run builds", expected_files: ["notes.txt"] } }] },
    {
      calls: [
        { name: "shell.start", args: { argv: [process.execPath, TSC, "-b", "--verbose", join("build", `p${PROJECTS - 1}`)], inherit_env: true, pty: true, timeout_ms: 600_000 } },
        nodeTerminal(flood("MARK_ENDED", ENDED_LINES, false)),
        nodeTerminal(flood("MARK_RUNNING", RUNNING_LINES, true)),
        nodeTerminal(flood("MARK_TALL", TALL_LINES, true, 20)),
        nodeTerminal(ECHO_LOOP),
      ],
    },
    async () => {
      await modelGate.wait;
      return { calls: [{ name: "task.complete", args: { summary: "builds ran", self_review: { findings: [] } } }] };
    },
  ];
  const m = await steppedModel(script);
  server = m.server;
  const dataDir = mkdtempSync(join(tmpdir(), "modbit-e2e-term-history-"));
  ({ app, page } = await launch(dataDir, { env: { MODBIT_OPENAI_BASE_URL: m.url, MODBIT_EXECD_REPLAY_WINDOW_BYTES: "1048576", MODBIT_EXECD_SEGMENT_BYTES: "65536" } }));
  await setContentSize(app, page, 1280, 800);
  taskId = await queueTask(page, "Run the builds", repo);
  sessionId = (await page.evaluate(() => window.modbit.localState()).then((s) => s.sessionId))!;
  // Started from the conversation. The scripted model's third step is never reached (the five terminals' results jump the step
  // count) and the Core suspends the task for no progress about half a second in, so the row is Running for well under a second:
  // a poll on a slow runner steps over it and then sees Waiting for the full timeout. The five terminals are what proves the start;
  // the row is then Running or already suspended to Waiting, never anything that means the task did not start.
  await page.getByTestId("conv-start").click();
  await expectTerminals(page, taskId, 5);
  await expectTaskState(page, taskId, /^(Running|Waiting)$/);
  const all = await listTerminals();
  const by = (needle: string) => all.find((t) => t.title.includes(needle))!.terminalId;
  handle.build = by("--verbose");
  handle.tall = by("MARK_TALL");
  handle.ended = by("MARK_ENDED");
  handle.running = by("MARK_RUNNING");
  handle.echo = by("READY");
  await page.keyboard.press(`${MOD}+e`);
  await expect(page.getByTestId("region-apps")).toBeVisible();
  await soloPane(page, "terminal");
});

test.afterAll(async () => {
  modelGate.open();
  if (app) await closeApp(app);
  server?.close();
});

test("a real build streams live into the Terminal tab: output arrives while the compiler runs, on one attachment, and the exit is shown when it ends", async () => {
  test.setTimeout(300_000);
  const last = PROJECTS - 1;
  const view = async () => building(await terminalBuffer(screen()));
  await pickTerminal(handle.build);
  await expect.poll(async () => (await view()).length, { timeout: 60_000 }).toBeGreaterThan(2);
  expect((await viewOf(handle.build)).state, "the build is still running while its output is on screen").toBe("RUNNING");
  const first = BigInt((await terminalView().getAttribute("data-cursor"))!);
  // The attach may replay a backlog that already holds later projects (a slow runner reaches this tab seconds after the build began):
  // wait for a project the compiler reached after the cursor was read, so the advance can only come from the live stream.
  const shown = Math.max(...(await view()));
  expect(shown, "the build still has projects to compile").toBeLessThan(last - 5);
  expect(existsSync(outputOf(repo, last)), "the last project's output does not exist yet").toBe(false);
  await expect.poll(async () => Math.max(...(await view())), { timeout: 60_000 }).toBeGreaterThanOrEqual(shown + 3);
  const second = BigInt((await terminalView().getAttribute("data-cursor"))!);
  expect(second, "the stream moved on without a reload or a reattach").toBeGreaterThan(first);
  await expect(terminalView()).toHaveAttribute("data-phase", "live");
  expect((await viewOf(handle.build)).state, "still running while it streams").toBe("RUNNING");
  expect(await terminalView().getAttribute("data-lease"), "watching a build takes no input lease").toBe("free");
  // The end of the build reaches the same view as a frame: the Core's exit, with its code.
  await expect(page.getByTestId("terminal-exit")).toContainText("Exited with code 0", { timeout: 200_000 });
  await expect(terminalView()).toHaveAttribute("data-phase", "exited");
  const done = await viewOf(handle.build);
  expect(done.state).toBe("EXITED");
  expect(done.exitCode).toBe(0);
  expect(await terminalView().getAttribute("data-cursor"), "the view stands at the Core's head").toBe(done.bytesSoFar);
  // It was a build: the compiler wrote every project's output.
  const all = Array.from({ length: PROJECTS }, (_, i) => i);
  expect(all.filter((i) => !existsSync(outputOf(repo, i)))).toEqual([]);
  const named = await view();
  if (process.platform === "win32") {
    // A Windows pseudo-console paints its own screen: it repaints lines already shown when the view attaches at another size, and can
    // drop one (see the next test). So the count is not the compiler's; what holds there is that the names come in build order, each
    // new one after the last, and reach the end.
    const firsts = [...new Set(named)];
    expect(firsts, "new projects only go forward").toEqual([...firsts].sort((a, b) => a - b));
    expect(firsts.at(-1)).toBe(last);
    return;
  }
  expect(named, "the view names every project once, in build order").toEqual(all);
});

test("scrolling above the view reads the older output as OutputRef ranges: in order, once, from the Core's retained start to the view", async () => {
  test.setTimeout(240_000);
  const row = (id: string) => page.locator(`[data-terminal-id="${id}"] [data-testid="terminal-state"]`);
  await expect(row(handle.ended)).toContainText("exited 0", { timeout: 150_000 });
  const ended = await viewOf(handle.ended);
  expect(ended.hasOutputRef, "the Core sealed the output when the process ended").toBe(true);
  const retainedFrom = BigInt(ended.oldestCursor);
  const head = BigInt(ended.bytesSoFar);
  expect(retainedFrom, "the 1 MiB replay window dropped the head of a 3 MB build").toBeGreaterThan(0n);
  expect(head - retainedFrom, "what the Core kept is larger than the view's tail").toBeGreaterThan(262_144n * 2n);

  await pickTerminal(handle.ended);
  // The view replays the tail of the ended build, not all of it.
  const origin = head - 262_144n;
  await expect(terminalView()).toHaveAttribute("data-cursor", head.toString(), { timeout: 60_000 });
  await expect(screen()).toContainText(String(ENDED_LINES - 1).padStart(7, "0"));
  await expect(history()).toHaveAttribute("data-origin", origin.toString());
  await expect(history(), "nothing older is read until the person scrolls there").toHaveAttribute("data-pages", "0");
  await expect(page.getByTestId("terminal-history-pane")).toHaveCount(0);

  // Scroll up in the terminal itself, past its first line: the first range arrives.
  await screen().hover();
  await expect
    .poll(async () => {
      await page.mouse.wheel(0, -100_000);
      return Number(await history().getAttribute("data-pages"));
    }, { timeout: 60_000, intervals: [100] })
    .toBeGreaterThanOrEqual(1);
  await expect(history()).toHaveAttribute("data-loading", "false");
  // A burst of wheel events can pass the top more than once: the ranges read are whole pages, each below the last.
  const snap = await history().evaluate((el) => ({ pages: Number(el.getAttribute("data-pages")), bytes: Number(el.getAttribute("data-bytes")), from: el.getAttribute("data-loaded-from") }));
  expect(snap.bytes, "ranges are whole pages").toBe(snap.pages * 65_536);
  expect(snap.from).toBe((origin - BigInt(snap.bytes)).toString());
  await accessible(page, "the earlier-output pane");

  // Scroll up through the pane: each time its top is passed, the range before it is read. Record every state seen.
  const pane = page.getByTestId("terminal-history-pane");
  await pane.hover();
  const seen: { pages: number; from: bigint }[] = [];
  await expect
    .poll(async () => {
      await page.mouse.wheel(0, -30_000);
      // One read of the attributes, so the pair belongs to one state of the pane.
      const now = await history().evaluate((el) => ({ pages: Number(el.getAttribute("data-pages")), from: el.getAttribute("data-loaded-from")!, exhausted: el.getAttribute("data-exhausted") }));
      if (seen.length === 0 || seen[seen.length - 1]!.pages !== now.pages) seen.push({ pages: now.pages, from: BigInt(now.from) });
      return now.exhausted;
    }, { timeout: 150_000, intervals: [100] })
    .toBe("true");
  await expect(history()).toHaveAttribute("data-loading", "false");

  // Each range was taken once, one after another, each ending where the loaded text began.
  for (let i = 1; i < seen.length; i++) {
    // The poll can miss a state between two samples, so a step is one or more ranges, never a range of more than a page.
    const added = seen[i]!.pages - seen[i - 1]!.pages;
    expect(added).toBeGreaterThan(0);
    expect(seen[i]!.from, "each range lies below the previous one").toBeLessThan(seen[i - 1]!.from);
    expect(seen[i - 1]!.from - seen[i]!.from <= BigInt(added) * 65_536n, "and is at most a page").toBe(true);
  }
  // Everything the Core retained before the view is in, and nothing else.
  const bytes = BigInt((await history().getAttribute("data-bytes"))!);
  expect(await history().getAttribute("data-loaded-from")).toBe(retainedFrom.toString());
  expect(bytes, "the pane holds exactly the retained bytes before the view").toBe(origin - retainedFrom);
  expect(Number(await history().getAttribute("data-pages"))).toBe(Math.ceil(Number(bytes) / 65_536));
  await expect(page.getByTestId("terminal-history-load")).toBeDisabled();
  await expect(page.getByTestId("terminal-history-status")).toContainText("all the output the Core retained");

  // The bytes: the pane's text followed by the Core's own replay from where the view begins is the build's output, line after line.
  const paneText = (await page.getByTestId("terminal-history-text").textContent()) ?? "";
  // The view's own bytes, from the sealed output too (the same object the pane was read from), so the junction is exact.
  const listed = await viewOf(handle.ended);
  const tail = await page.evaluate(({ taskId, id, from }) => window.modbit.terminalHistory(taskId, id, from, String(BigInt(from) + 262_144n)).then((r) => ({ from: r.from, startCursor: r.startCursor, bytes: Array.from(r.data) })), { taskId, id: handle.ended, from: origin.toString() });
  const replay = await readTerminal(page, { sessionId, taskId, terminalId: handle.ended, after: origin.toString(), windowBytes: 65_536 });
  const head16 = (u: number[]) => JSON.stringify(u.slice(0, 16));
  const cursors = `listing: oldestCursor=${listed.oldestCursor} bytesSoFar=${listed.bytesSoFar}; view origin=${origin}; object range starts at cursor ${tail.from} (retained from ${tail.startCursor}) and holds ${tail.bytes.length} bytes from there; stream from ${origin} holds ${replay.bytes.length} bytes (head ${replay.head}); object first bytes ${head16(tail.bytes)}, stream first bytes ${head16(replay.bytes)}`;
  expect(tail.from, `the object range starts at the view's cursor. ${cursors}`).toBe(origin.toString());
  // The Core's live stream from the same cursor is the same bytes as the sealed output, compared by cursor, not by the end.
  const common = Math.min(tail.bytes.length, replay.bytes.length);
  const firstDiff = replay.bytes.slice(0, common).findIndex((b, i) => b !== tail.bytes[i]);
  expect(firstDiff, `the stream and the sealed output differ at view byte ${firstDiff} (cursor ${origin + BigInt(firstDiff)}). ${cursors}`).toBe(-1);
  expect(tail.bytes.length, `the stream and the sealed output are the same length. ${cursors}`).toBe(replay.bytes.length);
  // A PTY's line end is CR LF; a doubled CR is seen at write boundaries on some platforms. Both are one line end, as in the pane.
  const norm = (u: number[]) => new TextDecoder().decode(Uint8Array.from(u)).replace(/\u001b\[[0-?]*[ -/]*[@-~]/g, "").replace(/\r+\n/g, "\n").replace(/\r/g, "\n");
  const whole = paneText + norm(tail.bytes);
  const lines = whole.split("\n");
  const last = lines.pop()!;
  expect(JSON.stringify(last), `the build ended with a line feed; what follows it is ${JSON.stringify(last)} (codes ${JSON.stringify(Array.from(last).map((ch) => ch.charCodeAt(0)))}). ${cursors}`).toBe('""');
  // On every platform: the pane followed by the view is exactly what the Core's live stream carries from the oldest retained cursor
  // to the head (a different path from the sealed object the pane was read from), whatever the platform's PTY does to the lines.
  const everything = await readTerminal(page, { sessionId, taskId, terminalId: handle.ended, after: retainedFrom.toString(), windowBytes: 65_536 });
  const streamText = norm(everything.bytes);
  // A finished process's log is final: its listing must not move between the first read and now (retention, a late write).
  const settled = await viewOf(handle.ended);
  expect({ oldestCursor: settled.oldestCursor, bytesSoFar: settled.bytesSoFar, outputRef: settled.hasOutputRef }, "the finished terminal's listing did not move after it was first read").toEqual({ oldestCursor: ended.oldestCursor, bytesSoFar: ended.bytesSoFar, outputRef: true });
  const joined = lines.join("\n") + "\n";
  const at = joined.length === streamText.length && joined === streamText ? -1 : Array.from(joined).findIndex((ch, i) => ch !== streamText[i]);
  expect(at, `the pane and the view differ from the Core's stream at text offset ${at} (pane+view ${joined.length} chars, stream ${streamText.length}): pane+view ${JSON.stringify(joined.slice(Math.max(0, at - 20), at + 40))}, stream ${JSON.stringify(streamText.slice(Math.max(0, at - 20), at + 40))}`).toBe(-1);
  if (process.platform === "win32") {
    // A Windows pseudo-console re-renders what the process printed (CI showed line 18752 missing from the Core's own stream), so what the
    // process printed cannot be recovered exactly there; the identity with the Core's stream above is the proof on this platform. What is
    // asserted of the numbers: they only go forward (no repeat, no reordering, so no range was taken twice) and they are the build's.
    const numbers = [...joined.matchAll(/(?<![0-9])(\d{7}) x/g)].map((m) => Number(m[1]));
    expect(numbers.length, `line numbers found in ${JSON.stringify(joined.slice(0, 300))}`).toBeGreaterThan(1000);
    const back = numbers.findIndex((n, i) => i > 0 && n <= numbers[i - 1]!);
    expect(back, `line numbers only go forward; around ${back}: ${JSON.stringify(numbers.slice(Math.max(0, back - 2), back + 3))}`).toBe(-1);
    const stream = [...streamText.matchAll(/(?<![0-9])(\d{7}) x/g)].length;
    expect(numbers.length, "the pane and the view show as many numbered lines as the Core's stream carries").toBe(stream);
    expect(numbers.at(-1)!).toBeLessThanOrEqual(ENDED_LINES - 1);
    expect(numbers.at(-1)!, "and it ends near the last line the build printed").toBeGreaterThan(ENDED_LINES - 50);
    return;
  }
  const firstFull = Number(/^(\d{7}) /.exec(lines[1]!)![1]);
  // The Core's retained start can fall inside a line: the first line is then the tail of the line before it.
  expect(lineOf(firstFull - 1).endsWith(lines[0]!), `first line ${JSON.stringify(lines[0])} is the tail of line ${firstFull - 1}`).toBe(true);
  let bad = -1;
  for (let i = 1; i < lines.length; i++) {
    if (lines[i] !== lineOf(firstFull + i - 1)) {
      bad = i;
      break;
    }
  }
  expect(bad, bad < 0 ? "" : `line ${bad} is ${JSON.stringify(lines[bad])}, expected ${lineOf(firstFull + bad - 1)}`).toBe(-1);
  expect(firstFull + lines.length - 2, "and it ends at the last line the build printed").toBe(ENDED_LINES - 1);
});

test("a build that is still running has no sealed output: the Core refuses a history read, and the view offers none", async () => {
  const running = handle.running;
  await expect.poll(async () => BigInt((await viewOf(running)).oldestCursor), { timeout: 150_000 }).toBeGreaterThan(0n);
  const v = await viewOf(running);
  expect(v.state).toBe("RUNNING");
  expect(v.hasOutputRef).toBe(false);
  await pickTerminal(running);
  await expect(terminalView()).toHaveAttribute("data-phase", "live");
  await expect(history()).toHaveCount(0);
  const refusals = await page.evaluate(
    async ({ taskId, running, ended }) => {
      const ask = (t: string, id: string) => window.modbit.terminalHistory(t, id, "0", "65536").then(() => "ALLOWED", (e: Error) => e.message);
      return [await ask(taskId, running), await ask("f".repeat(32), ended), await ask(taskId, "0123456789abcdef")];
    },
    { taskId, running, ended: handle.ended },
  );
  expect(refusals[0]).toMatch(/NO_OUTPUT_REF/);
  expect(refusals[1], "a task that does not own the terminal reads nothing").toMatch(/UNKNOWN_TERMINAL/);
  expect(refusals[2]).toMatch(/UNKNOWN_TERMINAL/);
  // Malformed ranges never leave main.
  const bad = await page.evaluate(async ({ taskId, ended }) => {
    const ask = (...a: [string, string, string, string]) => window.modbit.terminalHistory(...a).then(() => "ALLOWED", (e: Error) => e.message);
    return [await ask("short", ended, "0", "1"), await ask(taskId, "../x", "0", "1"), await ask(taskId, ended, "-1", "1"), await ask(taskId, ended, "0", "x")];
  }, { taskId, ended: handle.ended });
  for (const m of bad) expect(m).toMatch(/BAD_ARGUMENT/);
  // A range past the head, or wholly before what the Core kept, is empty rather than an error or someone else's bytes.
  const ranges = await page.evaluate(async ({ taskId, ended }) => {
    const before = await window.modbit.terminalHistory(taskId, ended, "0", "4096");
    return { before: before.data.length, exhausted: before.exhausted };
  }, { taskId, ended: handle.ended });
  expect(ranges).toEqual({ before: 0, exhausted: true });
});

test("a terminal watched while it printed more lines than the view holds: once it ends, the lines that fell off the top are read as ranges", async () => {
  await pickTerminal(handle.tall);
  const line = (k: number) => `${String(k).padStart(7, "0")} ${"x".repeat(20)}`;
  await expect.poll(async () => (await terminalBuffer(screen())).includes(line(TALL_LINES - 1)), { timeout: 60_000 }).toBe(true);
  expect(BigInt((await viewOf(handle.tall)).oldestCursor), "the Core still holds all of it").toBe(0n);
  expect((await terminalBuffer(screen())).includes(line(0)), "the first line fell off the top of the view").toBe(false);
  await expect(history(), "and nothing is sealed while it runs").toHaveCount(0);
  // The person stops it: an agent's running terminal is closed only after the warning.
  await page.locator(`[data-testid="terminal-row"][data-terminal-id="${handle.tall}"] [data-testid="terminal-kill"]`).click();
  await expect(page.getByTestId("terminal-kill-dialog")).toContainText("the agent is told it was stopped");
  expect((await viewOf(handle.tall)).state, "the warning alone ends nothing").toBe("RUNNING");
  await page.getByTestId("terminal-kill-confirm").click();
  await expect(history()).toHaveCount(1, { timeout: 30_000 });
  await screen().hover();
  await expect
    .poll(async () => {
      await page.mouse.wheel(0, -400_000);
      const load = page.getByTestId("terminal-history-load");
      if (await load.isEnabled()) await load.click({ timeout: 2_000 }).catch(() => undefined);
      return history().getAttribute("data-exhausted");
    }, { timeout: 60_000, intervals: [100] })
    .toBe("true");
  const text = `${(await page.getByTestId("terminal-history-text").textContent()) ?? ""}`;
  if (process.platform === "win32") return; // the pseudo-console re-renders lines (see the test above); the ranges reached the retained start
  for (const k of [0, 1, 2000, 3999]) expect(text.includes(line(k)), `line ${k} is read above the view`).toBe(true);
});

test("input policy: a finished terminal takes no keystroke; a write to an agent's terminal is refused by the Core, and to the person's own without the lease or where policy forbids it; none reaches a process", async () => {
  // A finished build: the view types nothing and holds no lease.
  await pickTerminal(handle.ended);
  const endedBefore = await viewOf(handle.ended);
  await screen().click();
  await page.keyboard.type("zzz");
  await page.keyboard.press("Enter");
  const endedAfter = await viewOf(handle.ended);
  expect(endedAfter.inputLeaseHolder).toBe("");
  expect(endedAfter.bytesSoFar, "nothing was written to a process that ended").toBe(endedBefore.bytesSoFar);
  expect(await terminalView().getAttribute("data-lease")).toBe("free");

  // An agent's running terminal: the Core refuses the write, with the input lease and without it, and the process never sees it.
  const echo = handle.echo;
  const write = (terminalId: string, data: string, takeInputLease: boolean) =>
    page.evaluate(
      async ({ sessionId, taskId, terminalId, data, takeInputLease }) => {
        const att = await window.modbit.terminalAttach(sessionId, taskId, terminalId, "0", { windowBytes: 4096, takeInputLease });
        try {
          await window.modbit.terminalWrite(att.attachId, data);
          return "ALLOWED";
        } catch (e) {
          return (e as Error).message;
        } finally {
          await window.modbit.terminalDetach(att.attachId).catch(() => undefined);
        }
      },
      { sessionId, taskId, terminalId, data, takeInputLease },
    );
  const logOf = async (terminalId: string) => new TextDecoder().decode(Uint8Array.from((await readTerminal(page, { sessionId, taskId, terminalId, after: "0", windowBytes: 65_536 })).bytes));
  expect(await write(echo, "unleased\n", false)).toMatch(/AGENT_TERMINAL_READ_ONLY/);
  expect(await write(echo, "leased\n", true)).toMatch(/AGENT_TERMINAL_READ_ONLY/);
  expect(await logOf(echo)).not.toContain("leased");
  await expect.poll(async () => (await viewOf(echo)).inputLeaseHolder).toBe("");

  // The person's own terminal: opened from the pane, refused without the lease, accepted with it (taken by typing in the view).
  const own = await openOwnTerminal(page, taskId);
  await runNodeInOwnTerminal(page, screen(), ECHO_LOOP);
  await expect(screen()).toContainText("READY", { timeout: 30_000 });
  await page.keyboard.type("with-lease");
  await page.keyboard.press("Enter");
  await expect(screen()).toContainText("got:with-lease", { timeout: 30_000 });
  await expect.poll(async () => (await viewOf(own)).inputLeaseHolder).toMatch(/^user:/);
  // Policy: the task goes to the read-only Ask mode. The Core refuses the next keystroke, the view says so, and no new terminal opens.
  await page.evaluate(([s, t]) => window.modbit.composerSetMode(s!, t!, "ASK"), [sessionId, taskId]);
  await page.keyboard.type("forbidden");
  await expect(page.getByTestId("terminal-notice")).toContainText("MODE_POSTURE");
  await page.getByTestId("terminal-open").click();
  await expect(page.getByTestId("terminal-error")).toContainText("MODE_POSTURE");
  expect((await listTerminals()).filter((t) => t.owner === "user").length).toBe(1);
  await page.evaluate(([s, t]) => window.modbit.composerSetMode(s!, t!, "AGENT"), [sessionId, taskId]);
  await page.getByTestId("terminal-leave").click();
  await expect.poll(async () => (await viewOf(own)).inputLeaseHolder).toBe("");
  expect(await write(own, "unleased\n", false)).toMatch(/LEASE_REQUIRED/);
  const text = await logOf(own);
  expect(text).not.toContain("unleased");
  expect(text).not.toContain("forbidden");
});
