/**
 * REQ-PX-063 (QUAL-PX-063, "the CLI and the desktop client give the same
 * results"): `modbit-cli project` and the desktop change and read one running
 * Core, and agree. The desktop starts the Core; the CLI attaches to it through
 * the profile's `core.ready` and starts none. Each client makes changes the
 * other then shows, every record is compared whole, and each guard refuses both
 * clients with the same code.
 *
 * It is a spec of its own, not part of projects.spec.ts, because a package
 * carries no CLI: projects.spec.ts runs on the packaged build, this does not.
 */
import { expect, test, type Page } from "@playwright/test";
import { execFile } from "node:child_process";
import { mkdtempSync, readFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { closeApp, coreBin, launch, makeRepo, setContentSize } from "./support/ui-harness.ts";
import { queueTask } from "./support/new-task.ts";

const cliBin = process.env.MODBIT_CLI_BIN ?? resolve(dirname(coreBin), process.platform === "win32" ? "modbit-cli.exe" : "modbit-cli");
const hex32 = () => Array.from(crypto.getRandomValues(new Uint8Array(16)), (x) => x.toString(16).padStart(2, "0")).join("");

interface Run {
  status: number;
  stdout: string;
  stderr: string;
}

function cli(dataDir: string, ...args: string[]): Promise<Run> {
  return new Promise((done) => {
    execFile(cliBin, ["--data-dir", dataDir, "project", ...args], { encoding: "utf8", env: { ...process.env, MODBIT_CORE_BIN: coreBin, OPENAI_API_KEY: "", ANTHROPIC_API_KEY: "" } }, (error, stdout, stderr) => {
      const code = (error as { code?: unknown } | null)?.code;
      done({ status: typeof code === "number" ? code : error ? 1 : 0, stdout, stderr });
    });
  });
}

async function cliJson<T>(dataDir: string, ...args: string[]): Promise<T> {
  const r = await cli(dataDir, ...args, "--json");
  expect(r.status, `${args.join(" ")}: ${r.stderr}`).toBe(0);
  return JSON.parse(r.stdout) as T;
}

/** The typed code a refused command carries, in either client's words. */
const codeIn = (text: string): string => /\b([A-Z]+(?:_[A-Z]+)+)\b/.exec(text.replaceAll(/MODBIT_[A-Z_]+/g, ""))?.[1] ?? `no code in: ${text}`;

/** One project as both clients print it. */
interface Seen {
  id: string;
  name: string;
  color: string;
  icon: string;
  root: string;
  archived: boolean;
  created: number;
  updated: number;
  rollup: Record<string, unknown>;
  members: { id: string; title: string; status: string; attention: number; archived: boolean }[];
}

const byId = <T extends { id: string }>(v: T[]): T[] => [...v].sort((a, b) => (a.id < b.id ? -1 : 1));

/** Every project, archived ones too, as the desktop's bridge reads them. */
async function desktopSees(page: Page): Promise<Seen[]> {
  const { projects } = await page.evaluate(() => window.modbit.listProjects({ includeArchived: true }));
  return byId(
    projects.map((p) => ({
      id: p.projectId,
      name: p.name,
      color: p.color,
      icon: p.icon,
      root: p.workspaceRoot,
      archived: p.archived,
      created: p.createdAtMs,
      updated: p.updatedAtMs,
      rollup: {
        members: p.rollup.members,
        by_status: p.rollup.byStatus.map((s) => ({ label: s.label, count: s.count })),
        attention_tasks: p.rollup.attentionTasks,
        attention_items: p.rollup.attentionItems,
        pending_approvals: p.rollup.pendingApprovals,
        unread: p.rollup.unread,
        pull_requests: p.rollup.pullRequests,
        ci_passing: p.rollup.ciPassing,
        ci_failing: p.rollup.ciFailing,
        ci_pending: p.rollup.ciPending,
      },
      members: byId(p.members.map((m) => ({ id: m.taskId, title: m.title, status: m.statusLabel, attention: m.attentionItems, archived: m.archived }))),
    })),
  );
}

interface CliProject {
  project_id: string;
  name: string;
  color: string;
  icon: string;
  workspace_root: string;
  archived: boolean;
  created_at_ms: number;
  updated_at_ms: number;
  rollup: Record<string, unknown>;
  members: { task_id: string; title: string; status: string; attention_items: number; archived: boolean }[];
}

/** The same, as `modbit-cli project list --archived --json` prints them. */
async function cliSees(dataDir: string): Promise<Seen[]> {
  const { projects } = await cliJson<{ projects: CliProject[] }>(dataDir, "list", "--archived");
  return byId(
    projects.map((p) => ({
      id: p.project_id,
      name: p.name,
      color: p.color,
      icon: p.icon,
      root: p.workspace_root,
      archived: p.archived,
      created: p.created_at_ms,
      updated: p.updated_at_ms,
      rollup: p.rollup,
      members: byId(p.members.map((m) => ({ id: m.task_id, title: m.title, status: m.status, attention: m.attention_items, archived: m.archived }))),
    })),
  );
}

test("PX-063: modbit-cli and the desktop change and read one Core and agree on every record and every refusal", async () => {
  test.setTimeout(180_000);
  const repoA = makeRepo(mkdtempSync(join(tmpdir(), "modbit-proj-cli-a-")));
  const repoB = makeRepo(mkdtempSync(join(tmpdir(), "modbit-proj-cli-b-")));
  const dataDir = mkdtempSync(join(tmpdir(), "modbit-e2e-projcli-"));
  const { app, page } = await launch(dataDir);
  const row = (id: string) => page.locator(`[data-testid="project-row"][data-project-id="${id}"]`);
  const taskRow = (id: string) => page.locator(`[data-testid="agent-row"][data-agent-id="${id}"]`);
  /** Both clients say the same, and say what is expected of the one project. */
  const agree = async (id: string, want: Partial<Seen> & { tasks?: string[] }) => {
    const { tasks, ...fields } = want;
    const desktop = await desktopSees(page);
    expect(await cliSees(dataDir)).toEqual(desktop);
    const p = desktop.find((x) => x.id === id)!;
    expect(p).toMatchObject(fields);
    if (tasks) expect(p.members.map((m) => m.id)).toEqual([...tasks].sort());
  };
  try {
    await setContentSize(app, page, 1280, 800);
    const t1 = await queueTask(page, "One", repoA);
    const sid = (await page.evaluate(() => window.modbit.localState())).sessionId!;
    const make = async (goal: string, repo: string, stop: boolean) => {
      const t = await page.evaluate(([s, g, c, r]) => window.modbit.createTask(s!, g!, c!, r!), [sid, goal, hex32(), repo]);
      if (stop) await page.evaluate(([s, id]) => window.modbit.cancelTask(s!, id!), [sid, t.taskId]);
      return t.taskId;
    };
    await page.evaluate(([s, id]) => window.modbit.cancelTask(s!, id!), [sid, t1]);
    const t2 = await make("Two", repoA, true);
    const draft = await make("Draft", repoA, false);
    const foreign = await make("Foreign", repoB, true);
    // One Core: the file the CLI attaches through names the Core the desktop started, and nothing below replaces it.
    const ready = () => readFileSync(join(dataDir, "core.ready"), "utf8");
    const core = ready();

    // ---- The CLI makes a project; the desktop shows it without being asked to.
    const made = await cliJson<CliProject>(dataDir, "create", "--session", sid, "--workspace", repoA, "--color", "warn", "--icon", "rocket", "Shared");
    const pid = made.project_id;
    await expect(row(pid).getByTestId("project-name-text")).toHaveText("Shared");
    await agree(pid, { name: "Shared", color: "warn", icon: "rocket", archived: false, tasks: [] });

    // ---- The CLI adds a task, the desktop adds another; each sees both.
    await cliJson(dataDir, "add", "--session", sid, "--project", pid, "--task", t1);
    await expect(taskRow(t1)).toHaveAttribute("data-project-id", pid);
    await taskRow(t2).hover();
    await taskRow(t2).getByTestId("agent-project-menu").click();
    await page.getByRole("menuitemcheckbox", { name: "Add to Shared" }).click();
    await expect(taskRow(t2)).toHaveAttribute("data-project-id", pid);
    await agree(pid, { tasks: [t1, t2] });

    // ---- The desktop renames it, the CLI reads the new name; the CLI takes a task out, the desktop follows.
    await page.evaluate(([s, p]) => window.modbit.renameProject(s!, p!, { name: "Shared two", icon: "bug" }), [sid, pid]);
    expect(await cliJson<CliProject>(dataDir, "show", pid)).toMatchObject({ name: "Shared two", color: "warn", icon: "bug" });
    await cliJson(dataDir, "remove", "--session", sid, "--project", pid, "--task", t1);
    await expect(taskRow(t1)).not.toHaveAttribute("data-project-id", /./);
    await agree(pid, { name: "Shared two", tasks: [t2] });

    // ---- Each guard answers both clients with one code, and nothing changes.
    const other = (await page.evaluate(([s, r]) => window.modbit.createProject(s!, { name: "Other", workspaceRoot: r! }), [sid, repoA])).project.projectId;
    const before = await desktopSees(page);
    const refusals: [string, string[], string][] = [
      ["TASK_IS_DRAFT", ["add", "--session", sid, "--project", pid, "--task", draft], `addProjectMember("${sid}", "${pid}", "${draft}")`],
      ["WORKSPACE_MISMATCH", ["add", "--session", sid, "--project", pid, "--task", foreign], `addProjectMember("${sid}", "${pid}", "${foreign}")`],
      ["IN_ANOTHER_PROJECT", ["add", "--session", sid, "--project", other, "--task", t2], `addProjectMember("${sid}", "${other}", "${t2}")`],
      ["NOT_A_MEMBER", ["remove", "--session", sid, "--project", other, "--task", t2], `removeProjectMember("${sid}", "${other}", "${t2}")`],
      ["PROJECT_NAME_TAKEN", ["rename", "--session", sid, "--project", other, "shared TWO"], `renameProject("${sid}", "${other}", { name: "shared TWO" })`],
      ["UNKNOWN_PROJECT", ["show", "a".repeat(32)], `getProject("${"a".repeat(32)}")`],
    ];
    for (const [code, args, call] of refusals) {
      const fromCli = await cli(dataDir, ...args);
      expect(fromCli.status, `${code}: ${fromCli.stdout}`).not.toBe(0);
      expect(codeIn(fromCli.stderr)).toBe(code);
      const fromDesktop = (await page.evaluate(`window.modbit.${call}.then(() => "accepted", (e) => e.message)`)) as string;
      expect(codeIn(fromDesktop)).toBe(code);
    }
    expect(await desktopSees(page)).toEqual(before);
    expect(await cliSees(dataDir)).toEqual(before);

    // ---- The CLI archives it: it leaves the desktop's list, its task stays. The desktop brings it back for the CLI.
    await cliJson(dataDir, "archive", "--session", sid, "--project", pid);
    await expect(row(pid)).toHaveCount(0);
    await expect(taskRow(t2)).toBeVisible();
    await agree(pid, { archived: true, tasks: [t2] });
    await page.evaluate(([s, p]) => window.modbit.archiveProject(s!, p!, false), [sid, pid]);
    await expect(row(pid)).toBeVisible();
    expect((await cliJson<{ projects: CliProject[] }>(dataDir, "list")).projects.map((p) => p.project_id)).toContain(pid);
    await agree(pid, { archived: false, tasks: [t2] });

    expect(ready(), "one Core answered both clients throughout").toBe(core);
  } finally {
    await closeApp(app);
  }
});
