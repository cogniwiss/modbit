/**
 * REQ-PX-048, per-task panel state, on the real stack: two real tasks (each a
 * real Git checkout, run to review by a scripted OpenAI-compatible model). The
 * panel remembers its tab for each task by the task's id; selecting another
 * task shows that task's tab, never the first one's, and the memory survives a
 * restart of the app.
 */
import { expect, test, type Page } from "@playwright/test";
import { mkdtempSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { expectTaskState, openPane, runTask, soloPane } from "./support/new-task.ts";
import { closeApp, launch, makeRepo, scriptedModel, setContentSize } from "./support/ui-harness.ts";

const SCRIPT = [
  { calls: [{ name: "plan.update", args: { outcome: "edit notes", expected_files: ["notes.txt"] } }] },
  { calls: [{ name: "fs.read", args: { path: "notes.txt" } }] },
  { calls: [{ name: "change.apply", args: { path: "notes.txt", op: "replace", content: "line 1\nline 2 changed\nline 3\n" } }] },
  { calls: [{ name: "task.complete", args: { summary: "edited", self_review: { findings: [] } } }] },
];

async function runToReview(page: Page, goal: string, repo: string): Promise<string> {
  const taskId = await runTask(page, goal, repo);
  await expectTaskState(page, taskId, "ReadyForReview");
  // Every TaskReadyForReview event opens the Review itself, and the event can
  // land after the state above is shown; wait for it, then leave it for the
  // conversation (checking once raced it on CI and left the Review open).
  await expect(page.getByTestId("review")).toBeVisible({ timeout: 15_000 });
  await page.keyboard.press("Escape");
  await expect(page.getByTestId("review")).toHaveCount(0);
  return taskId;
}

const row = (page: Page, taskId: string) => page.locator(`[data-testid="agent-row"][data-agent-id="${taskId}"]`);

test("the panel keeps its own tab for each task, by the task's id, across selection and a restart of the app", async () => {
  test.setTimeout(240_000);
  const { server, url } = await scriptedModel(SCRIPT);
  const dataDir = mkdtempSync(join(tmpdir(), "modbit-e2e-panel-state-"));
  const repoA = makeRepo(mkdtempSync(join(tmpdir(), "modbit-panel-a-")));
  const repoB = makeRepo(mkdtempSync(join(tmpdir(), "modbit-panel-b-")));
  let { app, page } = await launch(dataDir, { env: { MODBIT_OPENAI_BASE_URL: url } });
  try {
    await setContentSize(app, page, 1280, 800);
    const a = await runToReview(page, "Edit the notes A", repoA);
    const b = await runToReview(page, "Edit the notes B", repoB);
    expect(a).not.toBe(b);

    // Task A: Terminal. Task B: Evidence.
    await row(page, a).click();
    await openPane(page);
    await expect(page.getByTestId("apps-panel")).toHaveAttribute("data-task-id", a);
    await soloPane(page, "files");
    await expect(page.getByTestId("app-files")).toBeVisible();
    await row(page, b).click();
    await openPane(page);
    await expect(page.getByTestId("apps-panel")).toHaveAttribute("data-task-id", b);
    await expect(page.getByTestId("pane-files"), "task B starts with its own panes, not task A's").toHaveCount(0);
    await soloPane(page, "evidence");
    await expect(page.getByTestId("app-evidence")).toBeVisible();

    // Back to A: its tab, not B's.
    await row(page, a).click();
    await expect(page.getByTestId("apps-panel")).toHaveAttribute("data-task-id", a);
    await expect(page.getByTestId("pane-files")).toBeVisible();
    await expect(page.getByTestId("pane-evidence")).toHaveCount(0);

    const stored = await page.evaluate(() => JSON.parse(localStorage.getItem("modbit.ui.v1")!).panelByTask as Record<string, { panes: string[] }>);
    expect(stored[a]).toMatchObject({ panes: ["files"] });
    expect(stored[b]).toMatchObject({ panes: ["evidence"] });
    expect(Object.keys(stored).sort()).toEqual([a, b].sort());

    // A restart: each task comes back with its own tab.
    await closeApp(app);
    ({ app, page } = await launch(dataDir, { env: { MODBIT_OPENAI_BASE_URL: url } }));
    await setContentSize(app, page, 1280, 800);
    await expectTaskState(page, a, "ReadyForReview", 30_000);
    await expectTaskState(page, b, "ReadyForReview", 30_000);
    await row(page, b).click();
    await expect(page.getByTestId("apps-panel")).toHaveAttribute("data-task-id", b);
    await expect(page.getByTestId("pane-evidence")).toBeVisible();
    await expect(page.getByTestId("pane-files")).toHaveCount(0);
    await row(page, a).click();
    await expect(page.getByTestId("apps-panel")).toHaveAttribute("data-task-id", a);
    await expect(page.getByTestId("pane-files")).toBeVisible();
    await expect(page.getByTestId("pane-evidence")).toHaveCount(0);

    // A stored tab belongs to the task whose id it is stored under, and to no other. Task A's entry is taken away and its tab is
    // planted under an id no task has; B keeps its own. After a restart A must open with nothing restored: neither the planted
    // tab nor B's.
    const foreign = "c".repeat(32);
    await page.evaluate(([a, foreign]) => {
      const prefs = JSON.parse(localStorage.getItem("modbit.ui.v1")!);
      prefs.panelByTask[foreign!] = prefs.panelByTask[a!];
      delete prefs.panelByTask[a!];
      // The app writes its own copy when it closes or changes; this one is put back as the last word before the window goes.
      const planted = JSON.stringify(prefs);
      localStorage.setItem("modbit.ui.v1", planted);
      addEventListener("pagehide", () => localStorage.setItem("modbit.ui.v1", planted));
    }, [a, foreign]);
    await page.reload();
    await expect(page.getByTestId("core-status")).toContainText("Core connected", { timeout: 60_000 });
    const planted = await page.evaluate(() => JSON.parse(localStorage.getItem("modbit.ui.v1")!).panelByTask as Record<string, { panes: string[] }>);
    expect(planted[foreign], "the foreign entry was there to be restored").toMatchObject({ panes: ["files"] });
    expect(planted[a]?.panes ?? []).toEqual([]);
    await expectTaskState(page, a, "ReadyForReview", 30_000);
    await row(page, a).click();
    await expect(page.locator(`[data-testid="conversation"][data-task-id="${a}"]`)).toBeVisible();
    await expect(page.getByTestId("region-apps"), "task A restores no tab of another id").toHaveCount(0);
    await row(page, b).click();
    await expect(page.getByTestId("apps-panel")).toHaveAttribute("data-task-id", b);
    await expect(page.getByTestId("pane-evidence"), "task B still has its own").toBeVisible();
    await expect(page.getByTestId("pane-files")).toHaveCount(0);
  } finally {
    await closeApp(app);
    server.close();
  }
});
