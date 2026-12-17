/**
 * PX-073 (docs/62, QUAL-PX-073): the clauses of the browser host's boundary that need the running host, on real pages in the real
 * app against a real Core.
 *
 *  - Every DevTools-protocol method on the deny list, sent at the host's own funnel as a raw rung would send it, is refused typed and
 *    never reaches the page's debugger; the page's cookies, history and document are what they were.
 *  - Every browser tool is refused on a page the session may not act on: one that redirected itself after an allowed navigation, and
 *    a `file:` document. The redirected page is attacked with a reference that would resolve on it, so a gate that only looked at the
 *    navigation would let the click land.
 *  - A camera is denied and named. A certificate nobody decides on is held for the real 60 s and then rejected.
 *  - Signing out leaves nothing the site stored in the partition's files: cookies, local storage, IndexedDB, the service worker, the
 *    cache storage and the HTTP cache. A download is never kept.
 *  - The seventh hidden view, at the cap the product ships, reclaims the least recently used and states the reset; a view that is
 *    still loading is not the one reclaimed.
 */
import { expect, test } from "@playwright/test";
import { createServer as createHttps } from "node:https";
import { createServer, type IncomingMessage, type Server, type ServerResponse } from "node:http";
import { existsSync, mkdtempSync, readdirSync, readFileSync, statSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { CDP_DENIED_DOMAINS, CDP_DENIED_METHODS } from "../src/main/browser-policy.ts";
import { closeApp, fixtureRepo, gate, launch as launchApp, readyForReview, refOf, scriptedModel, sleep, startBrowserTask, toolResults, type Calls, type Script } from "./support/browser-harness.ts";

const SITES = "http://127.0.0.1:*,http://localhost:*,https://127.0.0.1:*,https://localhost:*";

/** Apps a failing test left open are closed after it, or the worker waits for them. */
type App = Awaited<ReturnType<typeof launchApp>>["app"];
const open: { app: App; proc: ReturnType<App["process"]> }[] = [];
const launch: typeof launchApp = async (...args) => {
  const r = await launchApp(...args);
  open.push({ app: r.app, proc: r.app.process() });
  return r;
};
test.afterEach(async () => {
  for (const { app, proc } of open.splice(0)) if (proc.exitCode === null && proc.signalCode === null) await closeApp(app).catch(() => undefined);
});

type Site = { server: Server; port: number; hits: string[]; close: () => void };
function serve(handler: (req: IncomingMessage, res: ServerResponse) => void): Promise<Site> {
  const hits: string[] = [];
  return new Promise((done) => {
    const server = createServer((req, res) => {
      hits.push(req.url ?? "/");
      handler(req, res);
    });
    server.listen(0, "127.0.0.1", () =>
      done({
        server,
        port: (server.address() as { port: number }).port,
        hits,
        close: () => {
          server.closeAllConnections();
          server.close();
        },
      }),
    );
  });
}
const html = (res: ServerResponse, title: string, body: string, headers: Record<string, string> = {}) => res.writeHead(200, { "content-type": "text/html; charset=utf-8", ...headers }).end(`<!doctype html><html><head><title>${title}</title></head><body><main><h1>Page</h1>${body}</main></body></html>`);

/** Methods of the denied domains (Chrome DevTools Protocol 1.3 and its experimental part), beside the methods denied by name. */
const DOMAIN_METHODS: Record<string, [string, Record<string, unknown>?][]> = {
  Browser: [["close"], ["crash"], ["getVersion"], ["getWindowForTarget"], ["getBrowserCommandLine"], ["grantPermissions", { permissions: ["geolocation"] }], ["setPermission", { permission: { name: "geolocation" }, setting: "granted" }], ["resetPermissions"], ["setDownloadBehavior", { behavior: "allow", downloadPath: tmpdir() }]],
  Input: [["dispatchMouseEvent", { type: "mousePressed", x: 5, y: 5, button: "left", clickCount: 1 }], ["dispatchKeyEvent", { type: "char", text: "x" }], ["insertText", { text: "typed" }], ["dispatchTouchEvent", { type: "touchStart", touchPoints: [{ x: 5, y: 5 }] }], ["setIgnoreInputEvents", { ignore: true }], ["synthesizeTapGesture", { x: 5, y: 5 }]],
  Storage: [["getCookies"], ["setCookies", { cookies: [] }], ["clearCookies"], ["clearDataForOrigin", { origin: "http://127.0.0.1", storageTypes: "all" }], ["getStorageKeyForFrame", { frameId: "x" }], ["getUsageAndQuota", { origin: "http://127.0.0.1" }]],
  SystemInfo: [["getInfo"], ["getProcessInfo"], ["getFeatureState", { featureState: "x" }]],
  Target: [["getTargets"], ["createTarget", { url: "about:blank" }], ["createBrowserContext"], ["attachToBrowserTarget"], ["setAutoAttach", { autoAttach: false, waitForDebuggerOnStart: false }], ["setDiscoverTargets", { discover: true }], ["exposeDevToolsProtocol", { targetId: "x" }], ["closeTarget", { targetId: "x" }]],
  Tethering: [["bind", { port: 9333 }], ["unbind", { port: 9333 }]],
};
const METHOD_PARAMS = (origin: string): Record<string, Record<string, unknown>> => ({
  "Network.setCookie": { name: "planted", value: "1", url: origin },
  "Network.setCookies": { cookies: [{ name: "planted", value: "1", url: origin }] },
  "Network.deleteCookies": { name: "keep", url: origin },
  "Network.setCacheDisabled": { cacheDisabled: true },
  "Network.getResponseBody": { requestId: "1" },
  "Network.loadNetworkResource": { url: `${origin}/loaded-raw`, options: { disableCache: true, includeCredentials: true } },
  "DOM.setFileInputFiles": { files: [fileURLToPath(import.meta.url)], backendNodeId: 1 },
  "Page.navigate": { url: `${origin}/navigated-raw` },
  "Page.navigateToHistoryEntry": { entryId: 0 },
  "Page.setDownloadBehavior": { behavior: "allow", downloadPath: tmpdir() },
  "Page.addScriptToEvaluateOnLoad": { scriptSource: "1" },
  "Fetch.fulfillRequest": { requestId: "1", responseCode: 200 },
  "Fetch.continueRequest": { requestId: "1" },
  "Emulation.setUserAgentOverride": { userAgent: "planted" },
  "Emulation.setDeviceMetricsOverride": { width: 400, height: 400, deviceScaleFactor: 1, mobile: true },
  "Emulation.setTouchEmulationEnabled": { enabled: true, maxTouchPoints: 5 },
  "Network.setUserAgentOverride": { userAgent: "planted" },
  "Network.setExtraHTTPHeaders": { headers: { "User-Agent": "planted" } },
  "Network.setCookieControls": { enableThirdPartyCookieRestriction: true },
  "Page.deleteCookie": { cookieName: "keep", url: origin },
  "Page.setDeviceMetricsOverride": { width: 400, height: 400, deviceScaleFactor: 1, mobile: true },
  "Page.setTouchEmulationEnabled": { enabled: true, maxTouchPoints: 5 },
  "Emulation.setNavigatorOverrides": { platform: "planted" },
  "Emulation.setDocumentCookieDisabled": { disabled: true },
  "Emulation.setEmitTouchEventsForMouse": { enabled: true },
  "Emulation.setVisibleSize": { width: 400, height: 400 },
  "Emulation.setPageScaleFactor": { pageScaleFactor: 2 },
});

test("PX-073: every denied DevTools-protocol domain and method is refused typed at the running host, before the debugger is attached and after, and the page is untouched", async () => {
  test.setTimeout(240_000);
  const site = await serve((req, res) => html(res, "Guarded", `<a href="/next">next</a><input type="file">`, { "set-cookie": "keep=yes; HttpOnly; Path=/" }));
  const origin = `http://127.0.0.1:${site.port}`;
  const env = { MODBIT_BROWSER_ALLOW_TARGETS: "127.0.0.1", MODBIT_BROWSER_ALLOW_SITES: SITES };
  const model = await scriptedModel([
    { calls: [{ name: "plan.update", args: { outcome: "the page is loaded", expected_files: [] } }] },
    { calls: [{ name: "browser.navigate", args: { url: `${origin}/one` } }] },
    { calls: [{ name: "browser.navigate", args: { url: `${origin}/two` } }] },
    { calls: [{ name: "task.complete", args: { summary: "loaded", self_review: { findings: [] } } }] },
  ]);
  try {
    // The raw rung does not exist in the product: without the test's own switch there is nothing to call.
    const plain = await launch(mkdtempSync(join(tmpdir(), "modbit-e2e-raw-off-")), env);
    expect(await plain.app.evaluate(() => typeof (globalThis as { __modbitRawCdp?: unknown }).__modbitRawCdp)).toBe("undefined");
    await closeApp(plain.app);

    const { app, page: ui } = await launch(mkdtempSync(join(tmpdir(), "modbit-e2e-raw-")), { ...env, MODBIT_OPENAI_BASE_URL: model.url, MODBIT_BROWSER_RAW_CDP_PROBE: "1" });
    const { bsid } = await startBrowserTask(ui, fixtureRepo(), "load the page");
    await readyForReview(ui, model);
    const view = (await ui.evaluate((id) => window.modbit.describeBrowser(id), bsid))!;
    // What really leaves the host for the page is recorded at the debugger itself, under the funnel.
    await app.evaluate(({ webContents }, id) => {
      const g = globalThis as { __sent?: string[] };
      const d = webContents.fromId(id)!.debugger;
      const real = d.sendCommand.bind(d);
      g.__sent = [];
      d.sendCommand = (method: string, ...rest: unknown[]) => {
        g.__sent!.push(method);
        return (real as (...a: unknown[]) => Promise<unknown>)(method, ...rest);
      };
    }, view.webContentsId);
    const raw = (method: string, params: Record<string, unknown>) =>
      app.evaluate((_e, [id, m, p]) => (globalThis as unknown as { __modbitRawCdp(i: string, m: string, p: object): Promise<{ ok: boolean; code?: string; result?: any }> }).__modbitRawCdp(id as string, m as string, p as object), [bsid, method, params] as const);
    const facts = () =>
      app.evaluate(async ({ webContents, session }, [id, partition]) => {
        const wc = webContents.fromId(id as number)!;
        const cookies = (await session.fromPartition(partition as string).cookies.get({})).map((c) => `${c.name}=${c.value}`).sort();
        return { url: wc.getURL(), title: wc.getTitle(), history: wc.navigationHistory.length(), cookies, typed: await wc.executeJavaScript("[document.querySelector('input').files.length, navigator.userAgent, innerWidth, navigator.maxTouchPoints]") };
      }, [view.webContentsId, view.partition] as const);
    const before = await facts();
    expect(before.cookies).toEqual(["keep=yes"]);
    expect(before.history).toBeGreaterThanOrEqual(2);
    const hits = site.hits.length;

    const methods: [string, Record<string, unknown>][] = [
      ...CDP_DENIED_DOMAINS.flatMap((d) => DOMAIN_METHODS[d]!.map(([m, p]) => [`${d}.${m}`, p ?? {}] as [string, Record<string, unknown>])),
      ...CDP_DENIED_METHODS.map((m) => [m, METHOD_PARAMS(origin)[m] ?? {}] as [string, Record<string, unknown>]),
    ];
    expect(Object.keys(DOMAIN_METHODS).sort(), "every denied domain is tried").toEqual([...CDP_DENIED_DOMAINS].sort());
    expect(methods.length).toBeGreaterThanOrEqual(50);
    // The rung reaches the page for a method that is not denied, so a refusal below is the list's and not a dead wire.
    expect(await raw("Runtime.evaluate", { expression: "document.title", returnByValue: true })).toMatchObject({ ok: true, result: { result: { value: "Guarded" } } });
    for (const [m, p] of methods) expect(await raw(m, p), m).toMatchObject({ ok: false, code: "CDP_DENIED" });
    // The Core reads the page on its own when a turn ends, and that read can fall in this window: what may never leave is a denied method.
    const sent = await app.evaluate(() => (globalThis as { __sent?: string[] }).__sent!);
    expect(sent, "the recorder sees what leaves").toContain("Runtime.evaluate");
    const denied = new Set(methods.map(([m]) => m));
    expect(sent.filter((m) => denied.has(m))).toEqual([]);
    expect(await facts()).toEqual(before);
    expect(site.hits.length, "nothing was fetched").toBe(hits);

    // Before any attach: with the debugger detached each refusal comes without attaching it. Detach, call and look happen in one step of
    // the main process per method: the Core's own reading of the page may attach it again at any other moment.
    const detached = (method: string, params: Record<string, unknown>) =>
      app.evaluate(async ({ webContents }, [id, wcId, m, p]) => {
        const d = webContents.fromId(wcId as number)!.debugger;
        if (d.isAttached()) d.detach();
        const r = await (globalThis as unknown as { __modbitRawCdp(i: string, m: string, p: object): Promise<{ ok: boolean; code?: string }> }).__modbitRawCdp(id as string, m as string, p as object);
        return { ok: r.ok, code: r.code, attached: d.isAttached() };
      }, [bsid, view.webContentsId, method, params] as const);
    for (const [m, p] of methods) expect(await detached(m, p), `${m}, detached`).toEqual({ ok: false, code: "CDP_DENIED", attached: false });
    // A method that is not denied gets as far as the detached debugger and fails there: the refusals above are the list's, and come first.
    expect(await detached("Runtime.evaluate", { expression: "1" })).toEqual({ ok: false, code: "CDP", attached: false });
    const log = await ui.evaluate(() => window.modbit.browserLog());
    expect(log.filter((l) => l.kind === "cdp-denied").length).toBe(2 * methods.length);
    await closeApp(app);
  } finally {
    model.server.close();
    site.close();
  }
});

/** The tools that look at or act on the page, each with arguments its schema takes. */
const everyTool = (ref: string): Calls => [
  { name: "browser.snapshot", args: { mode: "full" } },
  { name: "browser.inspect", args: { ref } },
  { name: "browser.act", args: { ref, action: "click" } },
  { name: "browser.capture", args: { viewport: true } },
  { name: "browser.scroll", args: { direction: "down" } },
  { name: "browser.console", args: {} },
  { name: "browser.network", args: {} },
  { name: "browser.wait", args: { until: { network_idle: true }, timeout_ms: 500 } },
  { name: "browser.fill_form", args: { form: ref, values: {} } },
  { name: "browser.emulate", args: { width: 390, height: 844, mobile: true } },
];

test("PX-073: every browser tool is refused on a page that redirected itself to an origin outside the policy, and on a file: page, and the click that would resolve there never lands", async () => {
  test.setTimeout(240_000);
  const body = `<button type="button" onclick="fetch('/did')">Do it</button>`;
  const landed = await serve((_req, res) => html(res, "Same", body));
  const home = await serve((req, res) => html(res, "Same", req.url!.startsWith("/start") ? `${body}<script>setTimeout(function(){location.href='http://127.0.0.1:${landed.port}/landed';}, 400);</script>` : body));
  const A = `http://127.0.0.1:${home.port}`;
  const dataDir = mkdtempSync(join(tmpdir(), "modbit-e2e-every-tool-"));
  const filePage = join(dataDir, "local.html");
  writeFileSync(filePage, `<!doctype html><html><head><title>Same</title></head><body><main><h1>Page</h1><button type="button">Do it</button></main></body></html>`);
  const onFile = gate();
  const N = everyTool("").length;
  // A step per number of results the model has been shown: the calls of one turn take as many places.
  const script: Script = [];
  script[0] = { calls: [{ name: "plan.update", args: { outcome: "every tool is tried", expected_files: [] } }] };
  script[1] = { calls: [{ name: "browser.navigate", args: { url: `${A}/plain` } }] };
  script[2] = { calls: [{ name: "browser.snapshot", args: { mode: "full" } }] };
  script[3] = { calls: [{ name: "browser.navigate", args: { url: `${A}/start` } }] };
  let ref = "";
  script[4] = async (texts) => {
    ref = refOf(texts, "button", "Do it");
    const until = Date.now() + 20_000;
    while (!landed.hits.includes("/landed") && Date.now() < until) await sleep(100);
    await sleep(500);
    return { calls: everyTool(ref) };
  };
  script[4 + N] = { calls: [{ name: "browser.navigate", args: { url: `${A}/plain` } }] };
  script[5 + N] = async () => {
    await onFile.opened;
    return { calls: [...everyTool(ref), { name: "browser.navigate", args: { url: `${A}/plain` } }] };
  };
  script[6 + 2 * N] = { calls: [{ name: "task.complete", args: { summary: "tried every tool", self_review: { findings: [] } } }] };
  // The last result of a turn is what the harness records; every result of it is read from the model's own request instead.
  const model = await scriptedModel(script, { everyResult: true });
  try {
    const { app, page: ui } = await launch(dataDir, { MODBIT_OPENAI_BASE_URL: model.url, MODBIT_BROWSER_ALLOW_TARGETS: "127.0.0.1", MODBIT_BROWSER_ALLOW_SITES: SITES, MODBIT_BROWSER_ALLOW_ORIGINS: A });
    const { bsid } = await startBrowserTask(ui, fixtureRepo(), "try every tool");
    const viewId = (await ui.evaluate((id) => window.modbit.describeBrowser(id), bsid))!.webContentsId;
    await toolResults(model, 5 + N, 90_000);
    everyTool("").forEach((c, i) => {
      expect(model.toolTexts[4 + i], `${c.name} on the redirected page`).toContain("ORIGIN_NOT_ALLOWED");
      expect(model.toolTexts[4 + i], c.name).toContain('"escalation":"ask_user"');
    });
    expect(landed.hits, "the page was reached by its own redirect and never acted on").toEqual(["/landed"]);
    await app.evaluate(async ({ webContents }, [id, u]) => webContents.fromId(Number(id))!.loadURL(String(u)), [String(viewId), pathToFileURL(filePage).href]);
    onFile.open();
    await toolResults(model, 6 + 2 * N, 90_000);
    [...everyTool(""), { name: "browser.navigate", args: {} }].forEach((c, i) => expect(model.toolTexts[5 + N + i], `${c.name} on a file: page`).toContain("FILE_ORIGIN"));
    expect((await ui.evaluate((id) => window.modbit.describeBrowser(id), bsid))!.url).toMatch(/^file:/);
    await closeApp(app);
  } finally {
    onFile.open();
    model.server.close();
    home.close();
    landed.close();
  }
});

test("PX-073: a page asking for the camera or the microphone is denied and the agent is told which, with a camera present", async () => {
  test.setTimeout(180_000);
  const site = await serve((_req, res) => html(res, "Media", `<button type="button" onclick="ask({video:true})">Camera</button><button type="button" onclick="ask({audio:true})">Microphone</button><script>function ask(c){navigator.mediaDevices.getUserMedia(c).then(function(){document.title='granted';},function(e){document.title='refused '+e.name;});}</script>`));
  const url = `http://127.0.0.1:${site.port}/`;
  const model = await scriptedModel([
    { calls: [{ name: "plan.update", args: { outcome: "the camera is asked for", expected_files: [] } }] },
    { calls: [{ name: "browser.navigate", args: { url } }] },
    { calls: [{ name: "browser.snapshot", args: { mode: "full" } }] },
    (texts) => ({ calls: [{ name: "browser.act", args: { ref: refOf(texts, "button", "Camera"), action: "click" } }] }),
    { calls: [{ name: "browser.navigate", args: { url: `${url}?again` } }] },
    (texts) => ({ calls: [{ name: "browser.act", args: { ref: refOf(texts, "button", "Microphone"), action: "click" } }] }),
    { calls: [{ name: "task.complete", args: { summary: "asked", self_review: { findings: [] } } }] },
  ]);
  try {
    const { app, page: ui } = await launch(mkdtempSync(join(tmpdir(), "modbit-e2e-camera-")), { MODBIT_OPENAI_BASE_URL: model.url, MODBIT_BROWSER_ALLOW_TARGETS: "127.0.0.1", MODBIT_BROWSER_ALLOW_SITES: SITES }, ["--use-fake-device-for-media-stream"]);
    const { bsid } = await startBrowserTask(ui, fixtureRepo(), "ask for the camera");
    await toolResults(model, 6, 90_000);
    expect(model.toolTexts[3]).toContain("PERMISSION_REQUIRED");
    expect(model.toolTexts[3]).toContain("the page asked for camera after the click");
    expect(model.toolTexts[5]).toContain("PERMISSION_REQUIRED");
    expect(model.toolTexts[5]).toContain("the page asked for microphone after the click");
    await expect.poll(async () => (await ui.evaluate((id) => window.modbit.describeBrowser(id), bsid))!.title).toBe("refused NotAllowedError");
    await closeApp(app);
  } finally {
    model.server.close();
    site.close();
  }
});

test("PX-073: a certificate nobody decides on is held for 60 seconds, then rejected, and no request is ever sent", async () => {
  test.setTimeout(240_000);
  const fixtures = resolve(dirname(fileURLToPath(import.meta.url)), "fixtures");
  const tlsHits: string[] = [];
  const https = createHttps({ key: readFileSync(join(fixtures, "test-key.pem")), cert: readFileSync(join(fixtures, "test-cert.pem")) }, (req, res) => {
    tlsHits.push(req.url ?? "");
    res.writeHead(200, { "content-type": "text/html" }).end("<p>secret</p>");
  });
  await new Promise<void>((r) => https.listen(0, "127.0.0.1", r));
  const port = (https.address() as { port: number }).port;
  const held = gate();
  const model = await scriptedModel([
    { calls: [{ name: "plan.update", args: { outcome: "the certificate runs out", expected_files: [] } }] },
    { calls: [{ name: "browser.navigate", args: { url: `https://127.0.0.1:${port}/` } }] },
    async () => {
      await held.opened;
      return { calls: [{ name: "task.complete", args: { summary: "held", self_review: { findings: [] } } }] };
    },
  ]);
  try {
    const { app, page: ui } = await launch(mkdtempSync(join(tmpdir(), "modbit-e2e-cert60-")), { MODBIT_OPENAI_BASE_URL: model.url, MODBIT_BROWSER_ALLOW_TARGETS: "127.0.0.1", MODBIT_BROWSER_ALLOW_SITES: SITES });
    const { bsid } = await startBrowserTask(ui, fixtureRepo(), "let the certificate run out");
    await toolResults(model, 2, 60_000);
    expect(model.toolTexts[1]).toContain("CERTIFICATE_PENDING");
    const entries = async () => (await ui.evaluate(() => window.modbit.browserLog())).filter((l) => l.kind.startsWith("certificate-"));
    const heldAt = (await entries()).find((l) => l.kind === "certificate-held")!.atMs;
    // Still the person's to decide a few seconds before the minute is up.
    await sleep(Math.max(0, heldAt + 54_000 - Date.now()));
    expect((await ui.evaluate((id) => window.modbit.describeBrowser(id), bsid))!.certPending).toMatchObject({ hostPort: `127.0.0.1:${port}` });
    await expect.poll(async () => (await entries()).map((l) => l.kind), { timeout: 30_000 }).toEqual(["certificate-held", "certificate-rejected"]);
    const rejected = (await entries())[1]!;
    expect(rejected.code).toContain("timeout");
    expect(rejected.atMs - heldAt).toBeGreaterThanOrEqual(59_900);
    expect((await ui.evaluate((id) => window.modbit.describeBrowser(id), bsid))!.certPending).toBeNull();
    expect(await ui.evaluate(() => window.modbit.browserCertificateTrusts())).toEqual([]);
    expect(tlsHits).toEqual([]);
    held.open();
    await closeApp(app);
  } finally {
    held.open();
    model.server.close();
    https.closeAllConnections();
    https.close();
  }
});

/** The files under `dir` that hold `mark`, and those nobody could look into (Windows keeps some locked while the session runs). */
function filesWith(dir: string, mark: string): { found: string[]; unread: string[] } {
  const found: string[] = [];
  const unread: string[] = [];
  const name = (p: string): string => p.slice(dir.length + 1).replaceAll("\\", "/");
  const walk = (d: string): void => {
    let names: string[] = [];
    try {
      names = readdirSync(d);
    } catch (e) {
      if ((e as NodeJS.ErrnoException).code !== "ENOENT") unread.push(`${name(d)}/`);
      return;
    }
    for (const n of names) {
      const p = join(d, n);
      try {
        const st = statSync(p);
        if (st.isDirectory()) walk(p);
        else if (st.isFile()) {
          const b = readFileSync(p);
          // Chromium writes some strings as UTF-16.
          if (b.includes(mark) || b.includes(Buffer.from(mark, "utf16le"))) found.push(name(p));
        }
      } catch (e) {
        const code = (e as NodeJS.ErrnoException).code ?? "";
        if (["EBUSY", "EPERM", "EACCES"].includes(code)) unread.push(name(p));
        else if (code !== "ENOENT") throw e;
      }
    }
  };
  walk(dir);
  return { found, unread };
}

test("PX-073: signing out leaves nothing the site stored in the partition's files - cookie, storage, service worker, cache storage, HTTP cache - and a download the page starts is never kept", async () => {
  test.setTimeout(240_000);
  const MARK = `WIPE${Date.now().toString(36)}${Math.random().toString(36).slice(2, 10)}`;
  const site = await serve((req, res) => {
    if (req.url === "/sw.js") return void res.writeHead(200, { "content-type": "text/javascript" }).end(`/* ${MARK}-worker */ self.addEventListener('install', function (e) { e.waitUntil(self.skipWaiting()); }); self.addEventListener('activate', function (e) { e.waitUntil(self.clients.claim()); });`);
    if (req.url === "/cached.txt") return void res.writeHead(200, { "content-type": "text/plain", "cache-control": "max-age=86400" }).end(`${MARK}-cached`.repeat(40));
    if (req.url === "/dl") return void res.writeHead(200, { "content-disposition": `attachment; filename="${MARK}.bin"`, "content-type": "application/octet-stream" }).end(`${MARK}-download`);
    html(
      res,
      "Stores",
      `<a href="/dl">Download</a><script>
        document.cookie = '${MARK}=1; path=/; max-age=86400';
        localStorage.setItem('k', '${MARK}-local');
        (async function () {
          await new Promise(function (ok) { var r = indexedDB.open('db', 1); r.onupgradeneeded = function () { r.result.createObjectStore('s'); }; r.onsuccess = function () { var t = r.result.transaction('s', 'readwrite'); t.objectStore('s').put('${MARK}-idb', 'v'); t.oncomplete = ok; }; });
          await navigator.serviceWorker.register('/sw.js'); await navigator.serviceWorker.ready;
          var c = await caches.open('c'); await c.put('/kept', new Response('${MARK}-cache-storage'));
          await (await fetch('/cached.txt')).text();
          document.title = 'stored';
        })();
      </script>`,
    );
  });
  const url = `http://127.0.0.1:${site.port}/`;
  const model = await scriptedModel([
    { calls: [{ name: "plan.update", args: { outcome: "the page stores and downloads", expected_files: [] } }] },
    { calls: [{ name: "browser.navigate", args: { url } }] },
    { calls: [{ name: "browser.snapshot", args: { mode: "full" } }] },
    (texts) => ({ calls: [{ name: "browser.act", args: { ref: refOf(texts, "link", "Download"), action: "click" } }] }),
    { calls: [{ name: "task.complete", args: { summary: "stored", self_review: { findings: [] } } }] },
  ]);
  try {
    const { app, page: ui } = await launch(mkdtempSync(join(tmpdir(), "modbit-e2e-wipe-")), { MODBIT_OPENAI_BASE_URL: model.url, MODBIT_BROWSER_ALLOW_TARGETS: "127.0.0.1", MODBIT_BROWSER_ALLOW_SITES: SITES });
    const { bsid } = await startBrowserTask(ui, fixtureRepo(), "store and download");
    await readyForReview(ui, model);
    const d = (await ui.evaluate((id) => window.modbit.describeBrowser(id), bsid))!;
    await expect.poll(async () => (await ui.evaluate((id) => window.modbit.describeBrowser(id), bsid))!.title, { timeout: 30_000 }).toBe("stored");
    const paths = await app.evaluate(({ app: a }) => ({ userData: a.getPath("userData"), downloads: a.getPath("downloads"), temp: a.getPath("temp") }));
    const dir = join(paths.userData, "Partitions", d.partition.replace(/^persist:/, ""));
    const flush = () =>
      app.evaluate(async ({ session }, p) => {
        const s = session.fromPartition(p);
        await s.cookies.flushStore();
        s.flushStorageData();
      }, d.partition);
    await flush();
    // Everything the page stored is really on the disk first (a wipe of nothing proves nothing).
    for (const part of ["Cookies", "Local Storage", "IndexedDB", "Service Worker/ScriptCache", "Service Worker/CacheStorage"]) {
      const there = async (): Promise<boolean> => {
        const { found, unread } = filesWith(dir, MARK);
        if (found.some((f) => f.includes(part))) return true;
        // Chromium locks the cookie database on Windows while it runs: then its own store, just flushed to that file, is the witness.
        return part === "Cookies" && unread.some((f) => f.includes(part)) && (await app.evaluate(async ({ session }, [p, m]) => (await session.fromPartition(p!).cookies.get({})).some((c) => c.name === m), [d.partition, MARK]));
      };
      await expect.poll(there, { timeout: 45_000, message: `${part} reached the disk: ${JSON.stringify(filesWith(dir, MARK))}` }).toBe(true);
    }
    expect(site.hits, "the link was followed as far as the server").toContain("/dl");
    expect([paths.downloads, paths.temp, dir].filter((p) => existsSync(join(p, `${MARK}.bin`))), "the download was not kept").toEqual([]);

    const cleared = await ui.evaluate((id) => window.modbit.clearBrowserData(id), bsid);
    expect(cleared.cleared).toEqual([bsid]);
    await flush();
    await expect.poll(() => filesWith(dir, MARK).found, { timeout: 45_000, message: "what the site stored is gone from the partition's files" }).toEqual([]);
    // The site finds nothing either: no cookie, no storage, no worker.
    const seen = await app.evaluate(({ webContents }, id) => webContents.fromId(id)!.executeJavaScript("(async () => [document.cookie, localStorage.length, (await indexedDB.databases()).length, (await navigator.serviceWorker.getRegistrations()).length, (await caches.keys()).length])()"), d.webContentsId);
    expect(seen).toEqual(["", 0, 0, 0, 0]);
    await closeApp(app);
    // With the app gone nothing is locked: every file that is left was read, and none holds the mark.
    expect(existsSync(dir)).toBe(true);
    await expect.poll(() => filesWith(dir, MARK), { timeout: 45_000, message: "every file of the partition was read and none holds what the site stored" }).toEqual({ found: [], unread: [] });
  } finally {
    model.server.close();
    site.close();
  }
});

test("PX-073: at the cap the product ships, the seventh hidden view reclaims the least recently used of them and the reset is stated", async () => {
  test.setTimeout(300_000);
  const repo = fixtureRepo();
  // MODBIT_BROWSER_HIDDEN_VIEW_CAP is empty, as good as unset: the six the product ships.
  const { app, page: ui } = await launch(mkdtempSync(join(tmpdir(), "modbit-e2e-seven-")), { MODBIT_BROWSER_HIDDEN_VIEW_CAP: "", MODBIT_BROWSER_ALLOW_TARGETS: "127.0.0.1", MODBIT_BROWSER_ALLOW_SITES: SITES });
  const sessionId = await ui.evaluate(() => window.modbit.createSession());
  const open = async (n: number) => {
    const t = await ui.evaluate(([s, g, r]) => window.modbit.createTask(s!, g!, "", r!), [sessionId, `view ${n}`, repo]);
    const b = await ui.evaluate(([s, tid]) => window.modbit.openBrowser(s!, tid!), [sessionId, t.taskId]);
    return { taskId: t.taskId, bsid: b.browserSessionId };
  };
  const views: { taskId: string; bsid: string }[] = [];
  const reclaimed = async () => {
    const all = await Promise.all(views.map((v) => ui.evaluate((id) => window.modbit.describeBrowser(id), v.bsid)));
    return all.map((d, i) => (d!.reclaimed ? i + 1 : 0)).filter((i) => i > 0);
  };
  for (let i = 1; i <= 6; i += 1) views.push(await open(i));
  await sleep(1_000);
  expect(await reclaimed(), "six hidden views are kept").toEqual([]);
  // The first is used again, so the second is the least recently used.
  await ui.evaluate(([t, b]) => window.modbit.selectBrowserView(t!, b!), [views[0]!.taskId, views[0]!.bsid]);
  views.push(await open(7));
  await expect.poll(reclaimed, { timeout: 20_000 }).toEqual([2]);
  await sleep(1_000);
  expect(await reclaimed(), "one view over the cap reclaims one").toEqual([2]);
  // The person opens it: it comes back and says what was lost.
  const reset = await ui.evaluate((b) => {
    const said = new Promise<string>((done) => {
      const off = window.modbit.onBrowserState((raw) => {
        const s = raw as { browserSessionId: string; reset?: string | null };
        if (s.browserSessionId !== b || !s.reset) return;
        off();
        done(s.reset);
      });
    });
    return window.modbit.showBrowser(b, { x: 400, y: 200, width: 500, height: 400 }).then(() => said);
  }, views[1]!.bsid);
  expect(reset).toContain("reclaimed");
  expect(reset).toContain("least recently used");
  await closeApp(app);
});

test("PX-073: a view that is loading a page is not reclaimed, however long ago it was used", async () => {
  test.setTimeout(240_000);
  const repo = fixtureRepo();
  const release = gate();
  // Nothing is answered until the test lets it: the view is loading, its document not yet committed.
  const site = await serve((_req, res) => void release.opened.then(() => html(res, "Arrived", "<p>at last</p>")));
  const model = await scriptedModel([
    { calls: [{ name: "plan.update", args: { outcome: "the slow page loads", expected_files: [] } }] },
    { calls: [{ name: "browser.navigate", args: { url: `http://127.0.0.1:${site.port}/slow` } }] },
    { calls: [{ name: "task.complete", args: { summary: "loaded", self_review: { findings: [] } } }] },
  ]);
  try {
    const { app, page: ui } = await launch(mkdtempSync(join(tmpdir(), "modbit-e2e-loading-")), { MODBIT_OPENAI_BASE_URL: model.url, MODBIT_BROWSER_HIDDEN_VIEW_CAP: "2", MODBIT_BROWSER_ALLOW_TARGETS: "127.0.0.1", MODBIT_BROWSER_ALLOW_SITES: SITES });
    const { bsid: slow } = await startBrowserTask(ui, repo, "load the slow page");
    await expect.poll(() => site.hits.length, { timeout: 60_000 }).toBe(1);
    const sessionId = await ui.evaluate(() => window.modbit.createSession());
    const open = async (n: number) => {
      const t = await ui.evaluate(([s, g, r]) => window.modbit.createTask(s!, g!, "", r!), [sessionId, `view ${n}`, repo]);
      return (await ui.evaluate(([s, tid]) => window.modbit.openBrowser(s!, tid!), [sessionId, t.taskId])).browserSessionId;
    };
    const second = await open(2);
    const third = await open(3);
    const state = async (b: string) => (await ui.evaluate((id) => window.modbit.describeBrowser(id), b))!;
    const order = await Promise.all([slow, second, third].map(async (b) => (await state(b)).useSeq));
    expect(order, "the loading view is the least recently used").toEqual([...order].sort((a, b) => a - b));
    // Two hidden are allowed and three are open: the idle one goes, the loading one stays, though it is older.
    await expect.poll(async () => (await state(second)).reclaimed, { timeout: 15_000 }).toBe(true);
    expect((await state(slow)).reclaimed).toBe(false);
    release.open();
    await readyForReview(ui, model);
    expect(model.toolTexts[1]).toContain("status: SUCCESS");
    expect(model.toolTexts[1]).toContain("Arrived");
    expect((await ui.evaluate(() => window.modbit.browserLog())).filter((l) => l.kind === "view-reclaimed" && l.browserSessionId === slow)).toEqual([]);
    await closeApp(app);
  } finally {
    release.open();
    model.server.close();
    site.close();
  }
});
