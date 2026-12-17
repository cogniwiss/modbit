/**
 * Loaded with `electron -r` into the real app by browser-unwatched.spec.ts, in place of Playwright. Playwright's own DevTools session turns
 * focus emulation on for every page it finds, so a page in a view nobody has open believes it is visible: what happens to input in a hidden
 * view of the product cannot be seen from inside a Playwright run. This drives the app through the renderer's own typed API instead.
 */
const { app, BrowserWindow } = require("electron");
const { goal, repo, minimize } = JSON.parse(process.env.MODBIT_E2E_UNWATCHED);
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

app.whenReady().then(async () => {
  try {
    let win;
    while (!(win = BrowserWindow.getAllWindows()[0])) await sleep(50);
    const ui = (f, ...args) => win.webContents.executeJavaScript(`(${f})(...${JSON.stringify(args)})`);
    while (!(await ui(() => /Core connected/.test(document.querySelector('[data-testid="core-status"]')?.textContent ?? "")).catch(() => false))) await sleep(100);
    const made = await ui(async (g, r) => {
      const hex = Array.from(crypto.getRandomValues(new Uint8Array(16)), (x) => x.toString(16).padStart(2, "0")).join("");
      const s = (await window.modbit.localState()).sessionId ?? (await window.modbit.createSession());
      await window.modbit.trustRepository(s, r);
      const { taskId } = await window.modbit.createTask(s, g, hex, r);
      const { browserSessionId } = await window.modbit.openBrowser(s, taskId);
      return { s, taskId, browserSessionId };
    }, goal, repo);
    if (minimize) {
      win.minimize();
      await sleep(1_000);
    }
    const view = await ui((id) => window.modbit.describeBrowser(id), made.browserSessionId);
    process.stdout.write(`[unwatched] started shown=${view.shown}\n`);
    await ui((s, t) => window.modbit.startTask(s, t).then(() => null), made.s, made.taskId);
  } catch (e) {
    process.stdout.write(`[unwatched] failed ${e && e.stack}\n`);
  }
});
