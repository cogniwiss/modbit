/**
 * PX-043 / PX-048 on the real stack: a long-running agent terminal and the
 * person's own one survive the renderer's death. The packaged Electron app, a
 * real Core, a real `modbit-execd` and real PTYs; the scripted model holds the
 * task Running. The renderer's process is crashed under them; main opens a
 * replacement window; each terminal is the same handle in the same Core (same
 * pid), still running. No output is missing: the log read before the crash is
 * byte for byte the beginning of the log after it, and the agent's program,
 * which counts aloud the whole time, is on the new screen without a gap over
 * the crash. The new view types into the person's same live shell.
 */
import { expect, test, type Page } from "@playwright/test";
import { mkdtempSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { ECHO_LOOP, expectTerminals, gate, nodeTerminal, openOwnTerminal, readTerminal, runNodeInOwnTerminal, steppedModel, terminalBuffer, type Step } from "./support/apps-harness.ts";
import { expectTaskState, openTask, runTask, soloPane } from "./support/new-task.ts";
import { closeApp, launch, makeRepo, MOD, setContentSize } from "./support/ui-harness.ts";

/** Counts aloud ten times a second: a number missing from the log or the screen is output that was lost. */
const COUNTER = "let n = 0; setInterval(() => process.stdout.write('count ' + (++n) + '\\n'), 100)";
const counts = (text: string): number[] => [...text.matchAll(/count (\d+)/g)].map((m) => Number(m[1]));
const gapIn = (seen: number[]): string | null => {
  const at = seen.findIndex((n, i) => i > 0 && n !== seen[i - 1]! + 1);
  return at < 0 ? null : `${seen[at - 1]} is followed by ${seen[at]}`;
};

test("a background terminal survives a crashed renderer: same handle, same Core, replayed screen, live input", async () => {
  const modelGate = gate();
  const script: Step[] = [
    { calls: [{ name: "plan.update", args: { outcome: "keep a terminal", expected_files: ["notes.txt"] } }] },
    { calls: [nodeTerminal(COUNTER)] },
    async () => {
      await modelGate.wait;
      return { calls: [{ name: "task.complete", args: { summary: "done", self_review: { findings: [] } } }] };
    },
  ];
  const model = await steppedModel(script);
  const repo = mkdtempSync(join(tmpdir(), "modbit-term-restart-repo-"));
  makeRepo(repo);
  const dataDir = mkdtempSync(join(tmpdir(), "modbit-e2e-term-restart-"));
  const { app, page: page1 } = await launch(dataDir, { env: { MODBIT_OPENAI_BASE_URL: model.url } });
  try {
    // A narrow window has no room for the apps panel; the hosted runners' default window is narrow.
    await setContentSize(app, page1, 1280, 800);
    const taskId = await runTask(page1, "Keep a terminal running", repo);
    const sessionId = (await page1.evaluate(() => window.modbit.localState()).then((st) => st.sessionId))!;
    await expectTaskState(page1, taskId, "Running");
    await expectTerminals(page1, taskId, 1);
    const agents = (await page1.evaluate((t) => window.modbit.terminalList(t).then((l) => l.terminals), taskId))[0]!;
    const listed = (p: Page, id: string) => p.evaluate(([t, x]) => window.modbit.terminalList(t!).then((l) => l.terminals.find((y) => y.terminalId === x)!), [taskId, id] as const);
    const bytesOf = async (p: Page, id: string) => Buffer.from((await readTerminal(p, { sessionId, taskId, terminalId: id, after: "0", windowBytes: 65536 })).bytes);
    const coreBefore = await page1.evaluate(() => window.modbit.debugCoreInfo());

    // Open the terminal, wait for the child's banner, then type once so the log holds a line the new view can only get from the Core.
    await page1.keyboard.press(`${MOD}+e`);
    await soloPane(page1, "terminal");
    const own = await openOwnTerminal(page1, taskId);
    await runNodeInOwnTerminal(page1, page1.getByTestId("terminal-screen"), ECHO_LOOP);
    await expect(page1.getByTestId("terminal-screen")).toContainText("READY", { timeout: 30_000 });
    await page1.keyboard.type("before-crash");
    await page1.keyboard.press("Enter");
    await expect(page1.getByTestId("terminal-screen")).toContainText("got:before-crash", { timeout: 30_000 });

    const before = await listed(page1, own);
    const ownLog = await bytesOf(page1, own);
    const agentLog = await bytesOf(page1, agents.terminalId);
    expect(counts(agentLog.toString()).length, "the agent's program was counting before the crash").toBeGreaterThan(0);

    // The renderer's process is killed under it.
    const old = await app.evaluate(({ BrowserWindow }) => {
      const wc = BrowserWindow.getAllWindows()[0]!.webContents;
      return { webContentsId: wc.id, pid: wc.getOSProcessId() };
    });
    expect(old.pid).toBeGreaterThan(0);
    if (process.platform === "win32") process.kill(old.pid);
    else await app.evaluate(({ BrowserWindow }) => BrowserWindow.getAllWindows()[0]!.webContents.forcefullyCrashRenderer());
    await expect
      .poll(() => app.evaluate(({ BrowserWindow }, id) => BrowserWindow.getAllWindows().filter((w) => !w.isDestroyed() && w.webContents.id !== id).length, old.webContentsId), { timeout: 60_000, message: "main never opened a replacement window" })
      .toBe(1);
    const handedOver = () => app.windows().filter((p) => p !== page1 && !p.isClosed());
    await expect.poll(() => handedOver().length, { timeout: 60_000, message: "Playwright never exposed the replacement page" }).toBe(1);
    const page: Page = handedOver()[0]!;
    await expect(page.getByTestId("core-status")).toContainText("Core connected", { timeout: 60_000 });
    await setContentSize(app, page, 1280, 800);

    // The same Core, the same terminal handle, still running, nothing lost from its log.
    const coreAfter = await page.evaluate(() => window.modbit.debugCoreInfo());
    expect(coreAfter?.pid).toBe(coreBefore?.pid);
    const after = await listed(page, own);
    expect(after.owner).toBe("user");
    expect(after.state).toBe("RUNNING");
    expect(after.startedAtMs, "the same process, not one started again").toBe(before.startedAtMs);
    // Byte identity, not only a length: what was read before the crash is the beginning of the log now, for both terminals.
    for (const [id, was] of [[own, ownLog], [agents.terminalId, agentLog]] as const) {
      const now = await bytesOf(page, id);
      expect(now.length).toBeGreaterThanOrEqual(was.length);
      expect(now.subarray(0, was.length).equals(was), `the log of ${id} read before the crash is unchanged after it`).toBe(true);
    }

    // The new view: reopen the panel if the crash closed it, pick the terminal; the screen is rebuilt from the Core's replay.
    if ((await page.getByTestId("region-apps").count()) === 0) {
      if ((await page.locator(`[data-testid="conversation"][data-task-id="${taskId}"]`).count()) === 0) await openTask(page, taskId);
      await page.keyboard.press(`${MOD}+e`);
    }
    await soloPane(page, "terminal");
    // The agent's counter first: what it printed while no renderer was there is on the new screen too.
    const pick = async (id: string) => {
      await page.locator(`[data-testid="terminal-row"][data-terminal-id="${id}"] [data-testid="terminal-pick"]`).click();
      await expect(page.getByTestId("terminal-view")).toHaveAttribute("data-terminal-id", id);
    };
    const screen = page.getByTestId("terminal-screen");
    await pick(agents.terminalId);
    const lastBefore = counts(agentLog.toString()).at(-1)!;
    await expect.poll(async () => counts(await terminalBuffer(screen)).at(-1) ?? 0, { timeout: 30_000 }).toBeGreaterThan(lastBefore + 10);
    // A Windows pseudo-console repaints the screen when a viewer attaches at another size, which repeats lines: there the Core's log
    // prefix above is the proof; elsewhere the count on the screen has neither a gap nor a repeat, from 1 to past the crash.
    if (process.platform !== "win32") {
      const seen = counts(await terminalBuffer(screen));
      expect(seen[0]).toBe(1);
      expect(gapIn(seen), "the count on the new screen").toBeNull();
      expect(gapIn([1, 2, 4]), "the check sees a lost line").not.toBeNull();
    }
    await pick(own);
    await expect(screen).toContainText("got:before-crash", { timeout: 30_000 });
    await expect(screen).toContainText("READY");

    // And it is the same live process: typing in the new view reaches it.
    await screen.click();
    await page.keyboard.type("after-crash");
    await page.keyboard.press("Enter");
    // The proof is the process's own output in the Core's log. A Windows pseudo-console repaints the screen when a viewer attaches, so the
    // screen's rows are not a reliable witness of the order of lines there.
    await expect
      .poll(async () => {
        const log = await readTerminal(page, { sessionId, taskId, terminalId: own, after: "0", windowBytes: 65536 });
        return new TextDecoder().decode(Uint8Array.from(log.bytes)).includes("got:after-crash");
      }, { timeout: 60_000, message: "the child never answered the new view's input" })
      .toBe(true)
      .catch(async (e: Error) => {
        // What tells a lost keystroke from a lost line: the PTY's own echo of the typed text, who holds the input lease, and any notice the view showed.
        const log = await readTerminal(page, { sessionId, taskId, terminalId: own, after: "0", windowBytes: 65536 });
        const text = new TextDecoder().decode(Uint8Array.from(log.bytes));
        const row = (await page.evaluate((t) => window.modbit.terminalList(t).then((l) => l.terminals), taskId)).find((t) => t.terminalId === own);
        const notice = await page.getByTestId("terminal-notice").textContent().catch(() => null);
        const lease = await page.getByTestId("terminal-view").getAttribute("data-lease").catch(() => null);
        throw new Error(
          `${e.message}\nthe PTY echoed the typed text: ${text.includes("after-crash")}; view lease: ${lease}; Core lease holder: ${JSON.stringify(row?.inputLeaseHolder)}; size ${row?.rows}x${row?.cols}; notice: ${JSON.stringify(notice)}\nlog tail: ${JSON.stringify(text.slice(-600))}`,
        );
      });
  } finally {
    modelGate.open();
    await closeApp(app);
    model.server.close();
  }
});
