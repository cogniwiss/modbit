/**
 * PX-073 (CUC-G04, QUAL-PX-073): device emulation of the task's browser, on a real page in the real app against a real Core.
 *
 *  - The agent's viewport is what the page itself reports; the person sees it, named as the agent's, with a Reset; input and captures
 *    stay on the page at the scale it is painted; it is gone when the turn ends.
 *  - The person's viewport is theirs: the agent's attempt is refused typed, and neither that nor the end of the turn changes it.
 *  - A Core killed inside the turn takes the agent's viewport with it and leaves nothing emulated.
 *  - A page that does not answer holds nothing up. Behind an open dialog the viewport goes once the person answers, and the agent works
 *    on afterwards; on a page whose script never yields, the person's set and Reset and the agent's own request end while it still hangs.
 */
import { expect, test, type Dialog, type ElectronApplication, type Page } from "@playwright/test";
import { createServer, type Server } from "node:http";
import { mkdtempSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { openTaskMore } from "./support/new-task.ts";
import { closeApp, fixtureRepo, gate, launch, lastJson, readyForReview, refOf, scriptedModel, sleep, startBrowserTask, toolResults } from "./support/browser-harness.ts";

const ENV = { MODBIT_BROWSER_ALLOW_TARGETS: "127.0.0.1", MODBIT_BROWSER_ALLOW_SITES: "http://127.0.0.1:*" };
const PHONE = { width: 390, height: 844, device_scale_factor: 3, mobile: true };

let site: { server: Server; url: string; pressed: number };
test.beforeAll(async () => {
  site = { server: undefined as unknown as Server, url: "", pressed: 0 };
  site.server = createServer((req, res) => {
    if (req.url === "/pressed") site.pressed += 1;
    res.writeHead(200, { "content-type": "text/html; charset=utf-8" }).end(`<!doctype html><html><head><title>Layout</title><meta name="viewport" content="width=device-width, initial-scale=1"></head><body style="margin:0"><main><h1>Layout</h1><button type="button" style="position:absolute;right:0;top:760px;width:70px;height:84px;background:#00c000;border:0" onclick="fetch('/pressed')">Far corner</button><button type="button" onclick="document.title='answered:'+confirm('Sure?')">Ask</button></main></body></html>`);
  });
  await new Promise<void>((r) => site.server.listen(0, "127.0.0.1", r));
  site.url = `http://127.0.0.1:${(site.server.address() as { port: number }).port}/`;
});
test.afterAll(() => {
  site.server.closeAllConnections();
  site.server.close();
});

const apps: ElectronApplication[] = [];
test.afterEach(async () => {
  for (const app of apps.splice(0)) await closeApp(app).catch(() => undefined);
});
async function start(url: string): Promise<{ app: ElectronApplication; ui: Page }> {
  const { app, page } = await launch(mkdtempSync(join(tmpdir(), "modbit-e2e-emulation-")), { ...ENV, MODBIT_OPENAI_BASE_URL: url });
  apps.push(app);
  return { app, ui: page };
}

const describeView = async (ui: Page, bsid: string) => (await ui.evaluate((id) => window.modbit.describeBrowser(id), bsid))!;
/** What the page itself says of its viewport. */
async function reported(app: ElectronApplication, ui: Page, bsid: string): Promise<{ width: number; height: number; ratio: number; touch: number; agent: string }> {
  const d = await describeView(ui, bsid);
  return app.evaluate(({ webContents }, id) => webContents.fromId(id)!.executeJavaScript("({ width: innerWidth, height: innerHeight, ratio: devicePixelRatio, touch: navigator.maxTouchPoints, agent: navigator.userAgent })"), d.webContentsId);
}
const emulationLog = async (ui: Page) => (await ui.evaluate(() => window.modbit.browserLog())).filter((l) => l.kind.startsWith("emulation-")).map((l) => `${l.kind}: ${l.code}`);
/** The Browser panel, opened when it is not there (a task that reaches review shows its changes in the panel's place). */
async function openPanel(ui: Page): Promise<void> {
  if (await ui.getByTestId("browser").isVisible()) return;
  if (!(await ui.getByTestId("conversation").isVisible())) await ui.getByTestId("agent-open").first().click();
  await openTaskMore(ui);
  await ui.getByTestId("task-browser").click();
  await expect(ui.getByTestId("browser")).toBeVisible();
}

test("PX-073: the agent's viewport is what the page reports, is shown to the person as the agent's, takes clicks and captures at its own size, and is reverted when the turn ends", async () => {
  test.setTimeout(180_000);
  const looked = gate();
  const model = await scriptedModel([
    { calls: [{ name: "plan.update", args: { outcome: "the phone layout is checked", expected_files: [] } }] },
    { calls: [{ name: "browser.navigate", args: { url: site.url } }] },
    { calls: [{ name: "browser.emulate", args: PHONE }] },
    { calls: [{ name: "browser.snapshot", args: { mode: "full" } }] },
    async (texts) => {
      await looked.opened;
      return { calls: [{ name: "browser.act", args: { ref: refOf(texts, "button", "Far corner"), action: "click" } }] };
    },
    { calls: [{ name: "browser.capture", args: { viewport: true } }] },
    { calls: [{ name: "task.complete", args: { summary: "the phone layout was checked", self_review: { findings: [] } } }] },
  ]);
  try {
    const { app, ui } = await start(model.url);
    const { bsid } = await startBrowserTask(ui, fixtureRepo(), "check the phone layout");
    await toolResults(model, 4, 90_000);
    expect(lastJson(model.toolTexts.slice(0, 3), '"emulation"').emulation).toEqual(PHONE);
    const phone = await reported(app, ui, bsid);
    expect(phone).toMatchObject({ width: 390, height: 844, ratio: 3, touch: 5 });
    expect(phone.agent, "the user agent is never overridden").toContain("Electron/");
    // The person sees whose it is, and that it ends by itself.
    await openPanel(ui);
    const shown = ui.getByTestId("browser-emulation");
    await expect(shown).toHaveAttribute("data-by", "AGENT");
    await expect(shown).toContainText("390 by 844");
    await expect(shown).toContainText("the agent for this turn");
    await expect(ui.getByTestId("browser-emulation-reset")).toBeVisible();
    if (process.env.MODBIT_E2E_SHOTS) await ui.screenshot({ path: join(process.env.MODBIT_E2E_SHOTS, "emulation-panel.png") });
    // In the panel the page is painted smaller than its own pixels: it still reports the phone, and a click lands on its far corner.
    expect(await reported(app, ui, bsid)).toMatchObject({ width: 390, height: 844 });
    const before = site.pressed;
    looked.open();
    await readyForReview(ui, model);
    expect(site.pressed, `the click landed on the button: ${model.toolTexts[4]?.slice(0, 400)}`).toBe(before + 1);
    // The picture is the whole emulated viewport (a viewport capture is fitted to 1280 by 800), with the button in its far corner.
    expect(lastJson(model.toolTexts.slice(0, 6), '"bounds"').bounds).toMatchObject({ width: 369, height: 800 });
    const corner = await app.evaluate(({ nativeImage }, url) => {
      const img = nativeImage.createFromDataURL(url);
      const { width, height } = img.getSize();
      const px = (x: number, y: number) => [...img.toBitmap().subarray((Math.round(y * height) * width + Math.round(x * width)) * 4).subarray(0, 3)];
      return { far: px(0.95, 0.95), left: px(0.5, 0.95) };
    }, model.images.at(-1)!);
    expect(corner.far[1]! - Math.max(corner.far[0]!, corner.far[2]!), JSON.stringify(corner)).toBeGreaterThan(100);
    expect(Math.min(...corner.left), JSON.stringify(corner)).toBeGreaterThan(240);
    // The turn is over: the page is laid out for its own view again, and nothing in the panel says otherwise.
    await expect.poll(async () => (await describeView(ui, bsid)).emulation, { timeout: 15_000 }).toBeNull();
    const after = await reported(app, ui, bsid);
    expect(after.width).not.toBe(390);
    expect(after.touch).toBe(0);
    expect(after.ratio).not.toBe(3);
    await openPanel(ui);
    await expect(ui.getByTestId("browser-viewport-select")).toHaveValue("own");
    await expect(ui.getByTestId("browser-emulation")).toHaveCount(0);
    expect(await emulationLog(ui)).toEqual(["emulation-set: AGENT 390x844", "emulation-reverted: the turn ended"]);
  } finally {
    looked.open();
    model.server.close();
  }
});

test("PX-073: the person resets the agent's viewport; one the person sets refuses the agent, outlives the turn, and is theirs to reset", async () => {
  test.setTimeout(180_000);
  const step = gate();
  const model = await scriptedModel([
    { calls: [{ name: "plan.update", args: { outcome: "two layouts are checked", expected_files: [] } }] },
    { calls: [{ name: "browser.navigate", args: { url: site.url } }] },
    { calls: [{ name: "browser.emulate", args: PHONE }] },
    async () => {
      await step.opened;
      return { calls: [{ name: "browser.emulate", args: { width: 800, height: 600 } }, { name: "browser.emulate", args: { reset: true } }] };
    },
    {},
    { calls: [{ name: "task.complete", args: { summary: "asked", self_review: { findings: [] } } }] },
  ], { everyResult: true });
  try {
    const { app, ui } = await start(model.url);
    const { bsid } = await startBrowserTask(ui, fixtureRepo(), "check two layouts");
    await toolResults(model, 3, 90_000);
    await openPanel(ui);
    await expect(ui.getByTestId("browser-emulation")).toHaveAttribute("data-by", "AGENT");
    await ui.getByTestId("browser-emulation-reset").click();
    await expect(ui.getByTestId("browser-emulation")).toHaveCount(0);
    await expect.poll(async () => (await reported(app, ui, bsid)).width).not.toBe(390);
    // The person picks the tablet.
    await ui.getByTestId("browser-viewport-select").selectOption({ label: "Tablet, 768 by 1024" });
    await expect(ui.getByTestId("browser-emulation")).toHaveAttribute("data-by", "USER");
    const tablet = { width: 768, height: 1024, ratio: 2, touch: 5 };
    expect(await reported(app, ui, bsid)).toMatchObject(tablet);
    step.open();
    await toolResults(model, 5, 60_000);
    expect(model.toolTexts[3]).toContain("EMULATION_HELD_BY_USER");
    expect(model.toolTexts[3]).toContain('"escalation":"ask_user"');
    await readyForReview(ui, model);
    expect(model.toolTexts[4], "the agent cannot reset it either").toContain("EMULATION_HELD_BY_USER");
    await new Promise((r) => setTimeout(r, 1_500));
    expect((await describeView(ui, bsid)).emulation).toMatchObject({ by: "USER", width: 768, height: 1024 });
    expect(await reported(app, ui, bsid), "the end of the turn leaves the person's viewport").toMatchObject(tablet);
    await openPanel(ui);
    await expect(ui.getByTestId("browser-emulation")).toHaveAttribute("data-by", "USER");
    await ui.getByTestId("browser-emulation-reset").click();
    await expect(ui.getByTestId("browser-emulation")).toHaveCount(0);
    await expect.poll(async () => (await reported(app, ui, bsid)).touch).toBe(0);
    expect((await reported(app, ui, bsid)).width).not.toBe(768);
    expect(await emulationLog(ui)).toEqual(["emulation-set: AGENT 390x844", "emulation-reverted: the person reset it", "emulation-set: USER 768x1024", "emulation-reverted: the person reset it"]);
    // The host takes neither a size outside its bounds nor a user agent from the renderer.
    expect(await ui.evaluate((id) => window.modbit.setBrowserEmulation(id, { width: 99_999, height: 600, device_scale_factor: 1, mobile: false }).then(() => "taken", (e: Error) => e.message), bsid)).toContain("BAD_ARGUMENT: device");
  } finally {
    step.open();
    model.server.close();
  }
});

test("PX-073: a Core killed inside the turn leaves no emulation behind", async () => {
  test.setTimeout(240_000);
  const held = gate();
  const model = await scriptedModel([
    { calls: [{ name: "plan.update", args: { outcome: "the phone layout is checked", expected_files: [] } }] },
    { calls: [{ name: "browser.navigate", args: { url: site.url } }] },
    { calls: [{ name: "browser.emulate", args: PHONE }] },
    async () => {
      await held.opened;
      return {};
    },
  ]);
  try {
    const { app, ui } = await start(model.url);
    const { bsid } = await startBrowserTask(ui, fixtureRepo(), "check the phone layout until the Core dies");
    await toolResults(model, 3, 90_000);
    expect(await reported(app, ui, bsid)).toMatchObject({ width: 390, height: 844 });
    const info = (await ui.evaluate(() => window.modbit.debugCoreInfo()))!;
    process.kill(info.pid, "SIGKILL");
    await expect(ui.getByTestId("core-status")).not.toContainText(`pid ${info.pid}`, { timeout: 90_000 });
    await expect(ui.getByTestId("core-status")).toContainText("Core connected", { timeout: 90_000 });
    await expect.poll(async () => (await describeView(ui, bsid)).emulation, { timeout: 30_000 }).toBeNull();
    expect(await reported(app, ui, bsid)).toMatchObject({ touch: 0 });
    expect((await reported(app, ui, bsid)).width).not.toBe(390);
    expect(await emulationLog(ui)).toEqual(["emulation-set: AGENT 390x844", "emulation-reverted: the Core restarted"]);
  } finally {
    held.open();
    model.server.close();
  }
});

const debuggerAttached = (app: ElectronApplication, id: number) => app.evaluate(({ webContents }, i) => webContents.fromId(i)!.debugger.isAttached(), id);
const titleOf = (app: ElectronApplication, id: number) => app.evaluate(({ webContents }, i) => webContents.fromId(i)!.getTitle(), id);
/** The page's script takes the renderer for `ms` and says so in the title when it lets go. */
const hang = (app: ElectronApplication, id: number, ms: number) =>
  app.evaluate(({ webContents }, [i, n]) => webContents.fromId(i!)!.executeJavaScript(`document.title = 'busy'; setTimeout(() => { const until = Date.now() + ${n}; while (Date.now() < until); document.title = 'woke'; }, 300); 0`), [id, ms]);

test("PX-073: a turn that ends while the page has a dialog open gives the viewport back when the person answers, and the agent reads the page afterwards", async () => {
  test.setTimeout(240_000);
  const ready = gate();
  const answered = gate();
  const model = await scriptedModel([
    { calls: [{ name: "plan.update", args: { outcome: "the question is asked", expected_files: [] } }] },
    { calls: [{ name: "browser.navigate", args: { url: site.url } }] },
    { calls: [{ name: "browser.emulate", args: PHONE }] },
    { calls: [{ name: "browser.snapshot", args: { mode: "full" } }] },
    async (texts) => {
      await ready.opened;
      return { calls: [{ name: "browser.act", args: { ref: refOf(texts, "button", "Ask"), action: "click" } }] };
    },
    { calls: [{ name: "browser.snapshot", args: { mode: "full" } }] },
    async () => {
      await answered.opened;
      return { calls: [{ name: "browser.snapshot", args: { mode: "full" } }] };
    },
    { calls: [{ name: "browser.emulate", args: { width: 800, height: 600 } }] },
    { calls: [{ name: "task.complete", args: { summary: "asked", self_review: { findings: [] } } }] },
  ]);
  try {
    const { app, ui } = await start(model.url);
    const { bsid, taskId } = await startBrowserTask(ui, fixtureRepo(), "ask the question");
    await toolResults(model, 4, 90_000);
    await openPanel(ui);
    // The dialog stays up until the person answers it below.
    const open: Dialog[] = [];
    app.context().on("dialog", (d) => open.push(d));
    const { webContentsId } = await describeView(ui, bsid);
    ready.open();
    await expect.poll(() => open.length, { timeout: 30_000 }).toBe(1);
    await expect.poll(() => emulationLog(ui), { timeout: 60_000 }).toEqual(["emulation-set: AGENT 390x844", "emulation-reverted: the turn ended"]);
    // Well past the time a page is given, the host still watches the page, so it will hear the answer.
    await sleep(5_000);
    expect(await titleOf(app, webContentsId)).toBe("Layout");
    expect(await debuggerAttached(app, webContentsId), "the DevTools session outlives the wait").toBe(true);
    expect((await describeView(ui, bsid)).emulation).toBeNull();
    // It also still knows the dialog: the task goes on, and the agent is told what blocks the page instead of waiting on it.
    const sessionId = (await ui.evaluate(() => window.modbit.localState())).sessionId!;
    await ui.evaluate(([s, t]) => window.modbit.startTask(s!, t!), [sessionId, taskId]);
    await toolResults(model, 6, 30_000);
    expect(model.toolTexts[5]).toContain("MODAL_BLOCKING");
    await open[0]!.accept();
    await expect.poll(() => titleOf(app, webContentsId), { timeout: 15_000 }).toBe("answered:true");
    await expect.poll(async () => (await reported(app, ui, bsid)).touch, { timeout: 15_000 }).toBe(0);
    expect((await reported(app, ui, bsid)).width).not.toBe(390);
    // No dialog is open, so nothing says one is.
    answered.open();
    await toolResults(model, 7, 90_000);
    expect(model.toolTexts[6]).toContain("status: SUCCESS");
    expect(model.toolTexts[6]).toContain("answered:true");
    // It may emulate again too (read from the host: the Core's own guard against turns without progress may end the run at this one).
    await expect.poll(async () => (await emulationLog(ui))[2], { timeout: 30_000 }).toBe("emulation-set: AGENT 800x600");
  } finally {
    ready.open();
    answered.open();
    model.server.close();
  }
});

test("PX-073: on a page whose script does not yield, the person's viewport and Reset and the agent's request end while it still hangs, and the host keeps watching the page", async () => {
  test.setTimeout(300_000);
  const asked = gate();
  const model = await scriptedModel([
    { calls: [{ name: "plan.update", args: { outcome: "a busy page is looked at", expected_files: [] } }] },
    { calls: [{ name: "browser.navigate", args: { url: site.url } }] },
    { calls: [{ name: "browser.emulate", args: PHONE }] },
    async () => {
      await asked.opened;
      return { calls: [{ name: "browser.emulate", args: { width: 800, height: 600 } }] };
    },
    { calls: [{ name: "task.complete", args: { summary: "looked", self_review: { findings: [] } } }] },
  ]);
  try {
    const { app, ui } = await start(model.url);
    const { bsid } = await startBrowserTask(ui, fixtureRepo(), "look at the busy page");
    await toolResults(model, 3, 90_000);
    await openPanel(ui);
    await expect(ui.getByTestId("browser-emulation")).toHaveAttribute("data-by", "AGENT");
    const { webContentsId } = await describeView(ui, bsid);

    // The person, while the page hangs: each change ends, and the page is still hanging when both have.
    await hang(app, webContentsId, 30_000);
    await sleep(600);
    await ui.getByTestId("browser-viewport-select").selectOption({ label: "Tablet, 768 by 1024" });
    await expect(ui.getByTestId("browser-emulation"), "the panel does not claim the page took it").toContainText("has not taken it yet", { timeout: 15_000 });
    // The window is dragged to another size meanwhile: the Reset does not wait behind a refit for every step of it.
    const steps = await app.evaluate(async ({ BrowserWindow }) => {
      const w = BrowserWindow.getAllWindows().find((x) => x.webContents.getURL().includes("index.html")) ?? BrowserWindow.getAllWindows()[0]!;
      const [width, height] = w.getSize() as [number, number];
      let seen = 0;
      for (let i = 1; i <= 8; i++) {
        w.setSize(width - i * 12, height - i * 12);
        await new Promise((r) => setTimeout(r, 120));
        if (w.getSize()[0] !== width) seen += 1;
      }
      return seen;
    });
    expect(steps, "the window did change its size").toBeGreaterThan(0);
    await ui.getByTestId("browser-emulation-reset").click();
    await expect.poll(() => emulationLog(ui), { timeout: 15_000 }).toEqual(["emulation-set: AGENT 390x844", "emulation-set: USER 768x1024", "emulation-reverted: the person reset it"]);
    await expect(ui.getByTestId("browser-emulation")).toHaveCount(0);
    expect(await titleOf(app, webContentsId), "the page still hangs").toBe("busy");
    expect(await debuggerAttached(app, webContentsId), "a new DevTools session took the place of the one cut").toBe(true);
    await expect.poll(() => titleOf(app, webContentsId), { timeout: 45_000 }).toBe("woke");
    await expect.poll(async () => (await reported(app, ui, bsid)).touch, { timeout: 15_000 }).toBe(0);
    const own = await reported(app, ui, bsid);
    expect([390, 768]).not.toContain(own.width);

    // The new session hears the page: a dialog is known opened and answered, with no request of the agent in between.
    const dialogs: Dialog[] = [];
    app.context().on("dialog", (d) => dialogs.push(d));
    const heard = async () => (await ui.evaluate(() => window.modbit.browserLog())).filter((l) => l.kind === "dialog").length;
    expect(await heard()).toBe(0);
    await app.evaluate(({ webContents }, i) => void webContents.fromId(i)!.executeJavaScript("setTimeout(() => confirm('Still there?'), 0); 0"), webContentsId);
    await expect.poll(heard, { timeout: 15_000 }).toBe(1);
    await expect.poll(() => dialogs.length, { timeout: 15_000 }).toBe(1);
    await dialogs[0]!.accept();

    // The agent, while the page hangs: told no, in time, and the viewport does not turn up later.
    await hang(app, webContentsId, 30_000);
    await sleep(600);
    asked.open();
    await toolResults(model, 4, 25_000);
    expect(model.toolTexts[3]).toContain("BROWSER_TIMEOUT");
    expect(await titleOf(app, webContentsId), "the page still hangs").toBe("busy");
    expect((await describeView(ui, bsid)).emulation).toBeNull();
    await expect.poll(() => titleOf(app, webContentsId), { timeout: 45_000 }).toBe("woke");
    await sleep(1_000);
    expect(await reported(app, ui, bsid)).toMatchObject({ width: own.width, touch: 0 });
  } finally {
    asked.open();
    model.server.close();
  }
});
