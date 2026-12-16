/**
 * Electron main (docs/32 "Security settings"): the only process that talks to
 * the Core. It spawns/supervises `modbit-core`, holds the boot secret, and
 * exposes a narrow, validated IPC surface to the sandboxed renderer through the
 * preload bridge. The renderer gets durable ids and Core events; it never gets
 * the socket, the secret, Node, or the filesystem.
 */
import { app, BrowserWindow, dialog, ipcMain, nativeImage, Notification, safeStorage, session, shell, type IpcMainInvokeEvent } from "electron";
import { execFileSync } from "node:child_process";
import { existsSync, mkdirSync, readFileSync, statSync, writeFileSync } from "node:fs";
import { userInfo } from "node:os";
import { join, resolve } from "node:path";
import { CoreSupervisor, freshId, type CoreClient, type CoreStatus } from "@modbit/ide-adapter-core";
import { serializeEvent, type WireEvent } from "./events.js";
import { BrowserHost } from "./browser.js";
import { answerWithin, CredentialStore, type Decrypted } from "./credentials.js";
import { platformState } from "./platform.js";
import { headersView, observeStreamEvent, pullRequestView, registerConversationHandlers } from "./conversation-ipc.js";
import { notificationTarget, UpdatesRecord, withReadState, type HeaderFacts } from "./inbox-record.js";
import { registerComposerHandlers, requireSkillNames } from "./composer-ipc.js";
import { registerChangesHandlers } from "./changes-ipc.js";
import { registerReviewFindingsHandlers } from "./review-findings-ipc.js";
import { registerCustomizeHandlers } from "./customize-ipc.js";
import { registerProjectHandlers } from "./project-ipc.js";
import { registerControlHandlers } from "./control-ipc.js";
import { openedSettings, registerComputerHandlers } from "./computer-ipc.js";
import { registerAutomationHandlers } from "./automation-ipc.js";
import { optionalWindow, requireBool, requireCursor, requireDimension, requireHandle, requireKeystrokes, requireWorkspacePath } from "./apps-args.js";
import { noWork, quitChoice, quitPrompt, runShutdown, SESSION_END_DEADLINE_MS, sessionEndFailure, WINDOW_DEFAULT, WINDOW_MIN, type ActiveWork, type SessionEndRun, type ShutdownStep } from "./lifecycle.js";
import { TerminalHost } from "./terminal-host.js";
import { cleanShowRequest, cleanViewState, isPoppable, PANE_WINDOW_DEFAULT, PANE_WINDOW_MIN, PANE_WINDOW_OPEN_MIN, paneRefusal, paneWindowTitle, type PaneRef, type PaneViewState } from "./pane-windows.js";
import { UpdateService } from "./update/service.js";

const dataDir = process.env.MODBIT_DATA_DIR ?? join(app.getPath("userData"), "modbit");
// A profile named by MODBIT_DATA_DIR is a whole profile: the renderer's
// storage (preferences, caches) lives under it too, so two profiles — or
// two E2E runs — never share what one viewer stored (PX-024).
if (process.env.MODBIT_DATA_DIR) app.setPath("userData", join(dataDir, "electron"));
const coreName = process.platform === "win32" ? "modbit-core.exe" : "modbit-core";
// M10.2: a packaged app carries its own release Core and execd broker in the
// resources directory (electron-builder `extraResources`); from a checkout the
// debug build under target/ is used. MODBIT_CORE_BIN overrides both.
const coreBin = process.env.MODBIT_CORE_BIN ?? (app.isPackaged ? join(process.resourcesPath, coreName) : resolve(app.getAppPath(), "..", "..", "target", "debug", coreName));
mkdirSync(dataDir, { recursive: true });

/** Client-local convenience only: which session this window last used. The
 *  session itself is Core truth; losing this file loses nothing durable. */
const stateFile = join(dataDir, "desktop-state.json");
let cachedUserName: string | null = null;
/** The name the agent list shows for the person: the account's full name where the OS gives one, else its login name. Local display only. */
function localUserName(): string {
  if (cachedUserName !== null) return cachedUserName;
  let name = "";
  if (process.platform === "darwin") {
    try {
      name = execFileSync("/usr/bin/id", ["-F"], { encoding: "utf8", timeout: 1000 }).trim();
    } catch {
      // The login name below stands in.
    }
  }
  cachedUserName = name || userInfo().username;
  return cachedUserName;
}
function loadLocalState(): { sessionId?: string } {
  try {
    return existsSync(stateFile) ? (JSON.parse(readFileSync(stateFile, "utf8")) as { sessionId?: string }) : {};
  } catch {
    return {};
  }
}
function saveLocalState(s: { sessionId?: string }): void {
  writeFileSync(stateFile, JSON.stringify(s));
}

let win: BrowserWindow | null = null;
let subscription: { sessionId: string; cursor: bigint } | null = null;
/** What the Core reported it recovered at this start; a window that finishes loading after the report was sent is told again (REQ-PX-049). */
let lastRecovery: unknown = null;

/**
 * REQ-PX-022, docs/39 step 2: the provider credential lives in the OS
 * keychain's custody through Electron main. `safeStorage` encrypts it with a
 * key the operating system keeps (Keychain on macOS, DPAPI on Windows,
 * libsecret on Linux) and only the ciphertext touches disk; the renderer
 * never sees the value, and the Core receives it over the local socket and
 * holds it in memory. When the OS offers no encryption the key is not
 * persisted at all and the user is told so.
 */
const providerFile = join(dataDir, "provider.enc");
/**
 * PX-030 (docs/76 "keychain and secret storage"): the OS keychain is usable
 * only when `safeStorage` encrypts with a key the operating system keeps. On
 * Linux without a secret service Electron can fall back to `basic_text`, a
 * fixed key that is obfuscation, not custody: that counts as no keychain, so
 * nothing is persisted and the user is told.
 */
function keychainBackend(): string {
  if (process.platform === "darwin") return "keychain";
  if (process.platform === "win32") return "dpapi";
  return process.platform === "linux" ? safeStorage.getSelectedStorageBackend() : "unknown";
}
async function keychainUsable(): Promise<boolean> {
  return keychainBackend() !== "basic_text" && keychainBackend() !== "unknown" && (await safeStorage.isAsyncEncryptionAvailable().catch(() => false));
}
async function encryptSecret(plain: string): Promise<string> {
  return (await safeStorage.encryptStringAsync(plain)).toString("base64");
}
async function decryptSecret(cipher: string): Promise<Decrypted> {
  const d = await safeStorage.decryptStringAsync(Buffer.from(cipher, "base64"));
  return { plain: d.result, stale: d.shouldReEncrypt };
}
type ProviderRecord = { provider: string; baseUrl: string; keyCiphertext: string };
function loadProvider(): ProviderRecord | null {
  try {
    return existsSync(providerFile) ? (JSON.parse(readFileSync(providerFile, "utf8")) as ProviderRecord) : null;
  } catch {
    return null;
  }
}
/** The stored key as last read, with the ciphertext it came from. Read before the Core starts, so that a (re)started Core is
 *  handed the key ahead of anything the renderer asks it. */
let providerKey: { cipher: string; plain: string } | null = null;
async function storeProvider(provider: string, baseUrl: string, apiKey: string): Promise<{ persisted: boolean }> {
  if (!(await keychainUsable())) return { persisted: false };
  const keyCiphertext = await encryptSecret(apiKey);
  writeFileSync(providerFile, JSON.stringify({ provider, baseUrl, keyCiphertext } satisfies ProviderRecord), { mode: 0o600 });
  providerKey = { cipher: keyCiphertext, plain: apiKey };
  return { persisted: true };
}
async function recallProviderKey(rec: ProviderRecord): Promise<string | null> {
  try {
    if (!(await keychainUsable())) return null;
    const d = await decryptSecret(rec.keyCiphertext);
    providerKey = { cipher: rec.keyCiphertext, plain: d.plain };
    // The operating system's key was rotated: keep the record readable, unless it was replaced meanwhile.
    if (d.stale && loadProvider()?.keyCiphertext === rec.keyCiphertext) await storeProvider(rec.provider, rec.baseUrl, d.plain).catch(() => {});
    return d.plain;
  } catch {
    return null;
  }
}
/** Hand a stored credential to a (re)started Core, so a restart does not
 *  undo provider setup. Never logs the value. */
async function handProviderToCore(c: CoreClient): Promise<void> {
  const rec = loadProvider();
  if (!rec) return;
  const key = providerKey?.cipher === rec.keyCiphertext ? providerKey.plain : await recallProviderKey(rec);
  if (key === null) return;
  await c.configureProvider(rec.provider, key, rec.baseUrl).catch(() => {});
}

function send(channel: string, payload: unknown): void {
  if (win && !win.isDestroyed()) win.webContents.send(channel, payload);
}

/**
 * REQ-PX-203: the panes popped out of the dock, one window each, by the window's web contents id. Each shows one pane of one
 * task; the record is this process's (the renderer of a pane window learns its pane from here and cannot choose another one).
 */
interface PaneWindow {
  win: BrowserWindow;
  ref: PaneRef;
  title: string;
  /** What the pane last said it was showing (the terminal, the chosen file, the scroll), handed back to the dock when it closes. */
  state: PaneViewState;
}
const paneWindows = new Map<number, PaneWindow>();
const paneList = (): { taskId: string; kind: string }[] => [...paneWindows.values()].map((p) => ({ taskId: p.ref.taskId, kind: p.ref.kind }));
/** To the window that `owner` names, the app's window or a pane window, and to no other. */
function sendTo(owner: number, channel: string, payload: unknown): void {
  if (win && !win.isDestroyed() && win.webContents.id === owner) {
    win.webContents.send(channel, payload);
    return;
  }
  const p = paneWindows.get(owner);
  if (p && !p.win.isDestroyed()) p.win.webContents.send(channel, payload);
}
/** A pane window hears the Core's events of its own task only (a pane is a view of one task). */
function sendToPanes(channel: string, payload: unknown, taskId: string | null): void {
  for (const p of paneWindows.values()) if (!p.win.isDestroyed() && (taskId === null || p.ref.taskId === taskId)) p.win.webContents.send(channel, payload);
}

/**
 * REQ-PX-206 (DR-PX-2026-11-11-021 MWS-13): Inbox's record of updates, kept here under the data directory (inbox-record.ts).
 * It is noted from the Core's agent headers when the Core's events pass this process, whichever page the renderer shows, and
 * again when the Core connects; no renderer call adds to it. Its read state is the Core's read marker for each task.
 */
const updates = new UpdatesRecord(join(dataDir, "inbox-updates.json"));
let updatesTimer: ReturnType<typeof setTimeout> | null = null;
const updatesSession = (): string | null => subscription?.sessionId ?? loadLocalState().sessionId ?? null;
async function coreHeaders(c: CoreClient, sid: string): Promise<HeaderFacts[]> {
  return headersView(sid, await c.getAgentHeaders(sid, true)).headers.map((h) => ({ taskId: h.taskId, title: h.title, statusClass: h.statusClass, subagent: h.subagent, origin: h.origin, lastOffset: h.lastOffset, readOffset: h.readOffset, updatedAtMs: h.updatedAtMs }));
}
/** Notes what the Core's headers say now; tells the renderer when the record changed. */
async function noteUpdates(): Promise<HeaderFacts[] | null> {
  const c = supervisor.current();
  const sid = updatesSession();
  if (!c || !sid || !HEX32.test(sid)) return null;
  const headers = await coreHeaders(c, sid);
  if (updates.observe(headers)) {
    updates.save();
    send("inbox:changed", null);
  }
  return headers;
}
// The headers are read for the record at most once a second, one read at a time: a request while one is in flight or within the
// second is kept for one read after it (trailing edge), so a burst of events costs one read, not one per event.
const UPDATES_MIN_GAP_MS = 1000;
let updatesInFlight = false;
let updatesAgain = false;
let updatesLastMs = 0;
function scheduleUpdates(): void {
  if (updatesInFlight) {
    updatesAgain = true;
    return;
  }
  if (updatesTimer) return;
  updatesTimer = setTimeout(() => {
    updatesTimer = null;
    updatesInFlight = true;
    updatesLastMs = Date.now();
    void noteUpdates()
      .catch(() => {})
      .finally(() => {
        updatesInFlight = false;
        if (updatesAgain) {
          updatesAgain = false;
          scheduleUpdates();
        }
      });
  }, Math.max(250, UPDATES_MIN_GAP_MS - (Date.now() - updatesLastMs)));
}

const supervisor = new CoreSupervisor(
  coreBin,
  dataDir,
  {
    status(s: CoreStatus) {
      send("core:status", s);
      sendToPanes("core:status", s, null);
    },
    client(c: CoreClient) {
      // REQ-PX-048: a new connection starts with no terminal attachments; the renderer reattaches from its cursors.
      terminalHost.connectionLost();
      c.onTerminalFrame = (f) => terminalHost.onFrame(f);
      c.onEvent = (e) => {
        const ev = serializeEvent(e);
        observeStreamEvent(ev);
        if (subscription) subscription.cursor = BigInt(ev.offset);
        // IMP-EV-0085: an emergency stop anyone raised on the session halts
        // the browser host's input at once, independent of the Core's loop.
        if (ev.eventType === "EmergencyStopActivated" && ev.sessionId) browserHost.emergencyStop(ev.sessionId, String((ev.payload as { reason?: unknown } | null)?.reason ?? "emergency stop"));
        // FIX-19: a new session lease lifts the host's stop on that session
        // (the Browser panel says it does); the Core's own stop is the Core's.
        if (ev.eventType === "SessionLeaseAcquired" && ev.sessionId) browserHost.sessionLeaseAcquired(ev.sessionId, Number((ev.payload as { lease_generation?: unknown } | null)?.lease_generation ?? 0));
        send("core:event", ev);
        if (ev.taskId) sendToPanes("core:event", ev, ev.taskId);
        // REQ-PX-206: a task's state may have moved (only a task's own lifecycle events move it); the record notes it from the Core's headers.
        if (ev.taskId && ev.eventType.startsWith("Task")) scheduleUpdates();
      };
      // Recovery: re-take the session lease (a new generation fences any stale
      // owner), re-attach the live subscription from the last cursor we delivered,
      // and tell the renderer exactly what the Core recovered (docs/39 PX-023).
      const local = loadLocalState();
      const providerHanded = handProviderToCore(c);
      void handCredentialsToCore(c);
      const leaseJoined = local.sessionId ? c.joinSessionLease(local.sessionId, `desktop ${app.getVersion()}`).then(() => undefined, () => undefined) : Promise.resolve();
      if (subscription) c.subscribe(subscription.sessionId, subscription.cursor);
      // REQ-PX-206: what happened while the Core was away is noted from its headers once it is back.
      scheduleUpdates();
      // M7.1: the views this process still holds attach again to their sessions.
      void browserHost.reattachAll();
      void c
        .getRecoveryReport()
        .then(async (r) => {
          lastRecovery = {
            bootGeneration: r.bootGeneration.toString(),
            lastOffset: r.lastOffset.toString(),
            eventsVerified: r.eventsVerified.toString(),
            aggregatesVerified: r.aggregatesVerified.toString(),
            projectionsRebuilt: r.projectionsRebuilt,
            sessions: r.sessions.toString(),
            tasks: r.tasks.toString(),
            notes: r.notes,
            recoveryMs: r.recoveryMs.toString(),
          };
          send("core:recovery", lastRecovery);
          // REQ-PX-049: tasks the person chose, when quitting, to have resumed on reopen, and (DR-PX-2026-10-25-017) the
          // AUTONOMOUS tasks a crash cut short. The Core names them (recovery has suspended them); resuming is the ordinary
          // StartTask, after the provider and the session lease are in place, and it judges every permission afresh.
          const resume = r.resumeRequestedTasks.map((t) => Buffer.from(t.value).toString("hex"));
          if (resume.length === 0 || !local.sessionId) return;
          await providerHanded;
          await leaseJoined;
          for (const taskId of resume) {
            await c.startTask(local.sessionId, taskId).catch((e: Error) => process.stderr.write(`modbit: resuming ${taskId} on reopen failed: ${e.message}\n`));
          }
        })
        .catch(() => {});
    },
  },
  app.getVersion(),
);

const HEX32 = /^[0-9a-f]{32}$/;

// M7.1: the browser host — one sandboxed WebContentsView per browser
// session, attached to the Core over this process's client connection.
// M7.8 (docs/22 "Credentials"): the credential broker — login secrets in
// safeStorage custody, bound to an origin; the Core learns handles only.
const credentials = new CredentialStore(join(dataDir, "credentials.enc"), {
  available: () => keychainUsable(),
  encrypt: encryptSecret,
  decrypt: decryptSecret,
});
/** Register every handle with a (re)started Core: handle, label, origin, account name. */
async function handCredentialsToCore(c: CoreClient): Promise<void> {
  for (const h of credentials.list()) await c.registerBrowserCredential({ handle: h.handle, label: h.label, origin: h.origin, username: h.username }).catch(() => {});
}
const browserHost = new BrowserHost(
  () => win,
  () => supervisor.current(),
  (channel, payload) => send(channel, payload),
  (handle, pageOrigin) => credentials.secretFor(handle, pageOrigin),
  { dataDir, env: process.env },
  () => credentials.secretValues(),
  () => credentials.unlock(),
);
/** The session lease the mutating terminal calls need: taken over for this desktop when the connection has none yet. */
async function ensureSessionLease(c: CoreClient, sessionId: string): Promise<void> {
  if (c.leaseGeneration(sessionId) === undefined) await c.joinSessionLease(sessionId, `desktop ${app.getVersion()}`);
}
const terminalHost = new TerminalHost(
  () => requireClient(),
  ensureSessionLease,
  (frame, owner) => sendTo(owner, "terminal:frame", frame),
);
function requireClient(): CoreClient {
  const c = supervisor.current();
  if (!c) throw new Error("CORE_UNAVAILABLE: the local Core is restarting; your last persisted state is shown");
  return c;
}
function requireSessionId(v: unknown): string {
  if (typeof v !== "string" || !HEX32.test(v)) throw new Error("BAD_ARGUMENT: session id must be 32 hex chars");
  return v;
}
function requireGoal(v: unknown): string {
  if (typeof v !== "string" || v.trim().length === 0 || v.length > 20_000) throw new Error("BAD_ARGUMENT: goal must be 1..20000 chars");
  return v.trim();
}
function requireTaskId(v: unknown): string {
  if (typeof v !== "string" || !HEX32.test(v)) throw new Error("BAD_ARGUMENT: task id must be 32 hex chars");
  return v;
}
function optionalWorkspaceRoot(v: unknown): string {
  if (v === undefined || v === null || v === "") return "";
  if (typeof v !== "string" || v.length > 4096 || v.includes("\0")) throw new Error("BAD_ARGUMENT: workspace root must be a path");
  return v;
}
function requireRelativePath(v: unknown): string {
  if (typeof v !== "string" || v.length === 0 || v.length > 4096 || v.startsWith("/") || v.includes("..") || v.includes("\0")) throw new Error("BAD_ARGUMENT: path must be workspace-relative");
  return v;
}

// Every handler validates its arguments (REQ-EV-0103: a malformed renderer
// message is rejected here, never forwarded).
//
// REQ-EV-0075 (docs/32 "Security settings"): every handler answers the app's
// own renderer only — the top frame of this window. A message from any other
// web contents or frame (a page in a browser view, a child frame, a window an
// attacker opened with the bridge) is refused before its arguments are read,
// and the refusal is on a bounded audit the renderer's diagnostics can show.
// The privileged effects themselves — the Core socket and its boot secret,
// the shell, the filesystem, credential values, the browser views' input —
// live in this process and the Core; the bridge names typed requests only.
const ipcRefusals: { channel: string; senderId: number; frameUrl: string; reason: string; atMs: number }[] = [];
function noteRefusal(channel: string, e: IpcMainInvokeEvent, reason: string): void {
  ipcRefusals.push({ channel, senderId: e.sender.id, frameUrl: e.senderFrame?.url ?? "", reason, atMs: Date.now() });
  if (ipcRefusals.length > 200) ipcRefusals.splice(0, ipcRefusals.length - 200);
}
//
// REQ-PX-203: a pane window runs the same renderer under the same preload, but what it may ask is narrower: only the channels
// its pane needs (pane-windows.ts), and only about its own task and session. Every channel that decides an approval, answers a
// question or changes what a task may do is refused to it here, whatever its renderer sends.
function handle(channel: string, fn: (e: IpcMainInvokeEvent, ...args: unknown[]) => unknown): void {
  ipcMain.handle(channel, (e: IpcMainInvokeEvent, ...args: unknown[]) => {
    const appContents = win?.webContents;
    const fromApp = !!appContents && !appContents.isDestroyed() && e.sender === appContents;
    const pane = fromApp ? undefined : paneWindows.get(e.sender.id);
    const contents = fromApp ? appContents : pane && !pane.win.isDestroyed() && e.sender === pane.win.webContents ? pane.win.webContents : undefined;
    if (!contents) {
      noteRefusal(channel, e, "not the app window");
      throw new Error("SENDER_REFUSED: only the app's own renderer may ask this");
    }
    if (!e.senderFrame || e.senderFrame !== contents.mainFrame) {
      noteRefusal(channel, e, "not the top frame");
      throw new Error("SENDER_REFUSED: only the app's top frame may ask this");
    }
    if (pane) {
      const why = paneRefusal(pane.ref, channel, args);
      if (why) {
        noteRefusal(channel, e, `pane window: ${why}`);
        throw new Error(`SENDER_REFUSED: ${why}`);
      }
    }
    return fn(e, ...args);
  });
}
handle("core:status", () => supervisor.status);
// M10.2 (docs/70 "Desktop update"): signed-manifest updates. Staging only until
// the person asks to install; a build with no pinned key verifies nothing and
// refuses every update. The person's "Restart to update" is the quit question's
// answer, so the install's own quit skips the prompt.
const updater = new UpdateService({
  version: app.getVersion(),
  platform: process.platform,
  arch: process.arch,
  isPackaged: app.isPackaged,
  resourcesPath: process.resourcesPath,
  execPath: process.execPath,
  dataDir,
  coreBin,
  quit: () => {
    quitConfirmed = true;
    app.quit();
  },
});
handle("update:view", () => updater.view());
handle("update:check", () => updater.check());
handle("update:install", () => updater.installPending());
handle("update:rollback", () => updater.rollback());
handle("core:localState", () => ({ ...loadLocalState(), platform: platformState(), userName: localUserName() }));
// Context Inspector (REQ-EV-0035 / 0131 / 0175): what the pack selected and
// excluded, and what the prompt envelope injected.
// Workspace context bridge (REQ-EV-0141 / 0160): what the reviewer has
// selected becomes context. Selection grants nothing; the Core enforces that.
handle(
  "task:select",
  async (_e: IpcMainInvokeEvent, sessionId: unknown, taskId: unknown, selection: unknown) => {
    const sid = requireSessionId(sessionId);
    const tid = requireTaskId(taskId);
    const s = selection as { paths?: unknown; symbol?: unknown; lineStart?: unknown; lineEnd?: unknown; reviewHunks?: unknown; source?: unknown };
    const strings = (v: unknown): string[] =>
      Array.isArray(v) ? v.filter((x): x is string => typeof x === "string" && x.length > 0 && x.length <= 4096) : [];
    const num = (v: unknown): number => (typeof v === "number" && Number.isInteger(v) && v >= 0 && v < 1_000_000 ? v : 0);
    const source = typeof s.source === "string" && ["review", "editor", "cli", "desktop"].includes(s.source) ? s.source : "desktop";
    return requireClient().setTaskSelection(sid, tid, {
      paths: strings(s.paths),
      symbol: typeof s.symbol === "string" && s.symbol.length <= 512 ? s.symbol : "",
      lineStart: num(s.lineStart),
      lineEnd: num(s.lineEnd),
      reviewHunks: strings(s.reviewHunks),
      source,
    });
  },
);

// PX-023: the typed status of one task (REQ-EV-0073) — what a fresh
// snapshot does not carry: the latest attention diagnostic, class, code,
// the user's action, the recovery path and the evidence refs.
handle("task:status", async (_e: IpcMainInvokeEvent, taskId: unknown) => {
  const tid = requireTaskId(taskId);
  const v = await requireClient().taskStatus(tid);
  return { state: v.state, waitReason: v.waitReason, runState: v.runState, loopAlive: v.loopAlive, lastOffset: v.lastOffset.toString(), attentionReason: v.attentionReason, failureClass: v.failureClass, failureCode: v.failureCode, retryable: v.retryable, userAction: v.userAction, recoveryPath: v.recoveryPath, evidenceRefs: v.evidenceRefs };
});
// M10.1: the session's telemetry, cost and SLO dashboard, as the Core
// aggregates it from its log; nothing is computed or sampled here.
handle("dashboard:get", async (_e: IpcMainInvokeEvent, sessionId: unknown) => {
  const sid = requireSessionId(sessionId);
  const v = await requireClient().dashboard(sid);
  const fig = (f: { starts: bigint; readyP50Ms: bigint; readyMaxMs: bigint; firstTokenP50Ms: bigint; firstTokenMaxMs: bigint } | undefined) => ({
    starts: (f?.starts ?? 0n).toString(),
    readyP50Ms: (f?.readyP50Ms ?? -1n).toString(),
    readyMaxMs: (f?.readyMaxMs ?? -1n).toString(),
    firstTokenP50Ms: (f?.firstTokenP50Ms ?? -1n).toString(),
    firstTokenMaxMs: (f?.firstTokenMaxMs ?? -1n).toString(),
  });
  return {
    generatedAtMs: v.generatedAtMs.toString(),
    tasksByState: { ...v.tasksByState },
    tools: { succeeded: v.toolSucceeded, failed: v.toolFailed, unknownOutcome: v.toolUnknownOutcome, cancelled: v.toolCancelled },
    cost: { minor: v.costMinor.toString(), currency: v.currency, scale: v.scale, priced: v.pricedCalls, unpriced: v.unpricedCalls, unreported: v.unreportedCalls },
    tokens: { input: v.inputTokens.toString(), cached: v.cachedInputTokens.toString(), output: v.outputTokens.toString() },
    models: v.models.map((m) => ({ model: m.model, calls: m.calls, inputTokens: m.inputTokens.toString(), outputTokens: m.outputTokens.toString(), costMinor: m.costMinor.toString(), unpricedCalls: m.unpricedCalls })),
    tasks: v.tasks.map((t) => ({ taskId: t.taskId, state: t.state, modelCalls: t.modelCalls, inputTokens: t.inputTokens.toString(), outputTokens: t.outputTokens.toString(), costMinor: t.costMinor.toString(), costComplete: t.costComplete, toolCalls: t.toolCalls, starts: t.starts })),
    slo: { cold: fig(v.sloCold), warm: fig(v.sloWarm) },
    failures: v.recentFailures.map((f) => ({ offset: f.offset.toString(), taskId: f.taskId, eventType: f.eventType, class: f.class, code: f.code })),
    providers: v.providers,
  };
});
// Context efficiency metrics (REQ-EV-0173): quality and economics together.
handle("task:economics", async (_e: IpcMainInvokeEvent, taskId: unknown) => {
  const tid = requireTaskId(taskId);
  const v = await requireClient().taskEconomics(tid);
  return {
    state: v.state,
    verified: v.verified,
    checksPassed: v.checksPassed,
    checksFailed: v.checksFailed,
    model: v.model,
    modelCalls: v.modelCalls,
    inputTokens: v.inputTokens.toString(),
    cachedInputTokens: v.cachedInputTokens.toString(),
    outputTokens: v.outputTokens.toString(),
    costUsd: v.costUsd,
    pricingKnown: v.pricingKnown === 1,
    toolCalls: v.toolCalls,
    wallMs: v.wallMs.toString(),
    modelMs: v.modelMs.toString(),
    toolMs: v.toolMs.toString(),
    prefixCacheHits: v.prefixCacheHits,
    prefixCacheMisses: v.prefixCacheMisses,
    compactionEpochs: v.compactionEpochs,
    contextTokensInjected: v.contextTokensInjected.toString(),
    suggestionCalls: v.suggestionCalls,
  };
});

handle("context:inspector", async (_e: IpcMainInvokeEvent, taskId: unknown) => {
  const tid = requireTaskId(taskId);
  const v = await requireClient().contextInspector(tid);
  return {
    packId: v.packId,
    workspaceRevision: v.workspaceRevision.toString(),
    tokenBudget: v.tokenBudget,
    tokenUsed: v.tokenUsed,
    complete: v.complete,
    injectedTokens: v.injectedTokens.toString(),
    injectedRefs: v.injectedRefs,
    rejectedRefs: v.rejectedRefs,
    omittedCount: v.omittedCount,
    omittedPaths: v.omittedPaths,
    compactionEpoch: v.compactionEpoch,
    compactionEpochs: v.compactionEpochs,
    compactedEntries: v.compactedEntries.toString(),
    manifestRef: v.manifestRef,
    prefixCacheHits: v.prefixCacheHits,
    prefixCacheMisses: v.prefixCacheMisses,
    // REQ-PX-107 / REQ-PX-207: the instruction layers of the task's newest RulesSelected, as the Core recorded them.
    instructions: v.instructions.map((l) => ({ layer: l.layer, id: l.id, source: l.source, contentHash: l.contentHash, reason: l.reason, loaded: l.loaded, notLoadedReason: l.notLoadedReason, bytes: l.bytes.toString(), truncated: l.truncated, scannerFindings: [...l.scannerFindings] })),
    // REQ-PX-059: the Core's breakdown of the last compiled request, by category.
    accounting: v.accounting?.available
      ? {
          totalTokens: v.accounting.totalTokens.toString(),
          totalSource: v.accounting.totalSource,
          windowTokens: v.accounting.windowTokens.toString(),
          windowSource: v.accounting.windowSource,
          usedBp: v.accounting.usedBp,
          model: v.accounting.model,
          categories: v.accounting.categories.map((c) => ({ category: c.category, tokens: c.tokens.toString(), shareBp: c.shareBp })),
        }
      : null,
    entries: v.entries.map((e) => ({
      entryId: e.entryId,
      sourceRef: e.sourceRef,
      path: e.path,
      lineStart: e.lineStart,
      lineEnd: e.lineEnd,
      reason: e.reason,
      sources: e.sources,
      freshness: e.freshness,
      tokenCost: e.tokenCost,
      injected: e.injected,
      used: e.used,
      stub: e.stub,
    })),
  };
});
// PX-026: honest language labels in every client (docs/76).
handle("languages:list", async () => {
  const r = await requireClient().listLanguages();
  return r.languages.map((l) => ({ language: l.language, tier: l.tier, label: l.label, fixture: l.fixture, proven: l.proven, provisional: l.provisional, notClaimed: l.notClaimed, note: l.note }));
});
// REQ-EV-0151 / 0275: attention items from the Core (canonical unresolved
// state only), rendered as the board's attention strip.
handle("attention:list", async (_e: IpcMainInvokeEvent, sessionId: unknown) => {
  const sid = requireSessionId(sessionId);
  const v = await requireClient().attention(sid);
  return {
    lastOffset: v.lastOffset.toString(),
    items: v.items.map((i) => ({ kind: i.kind, taskId: Buffer.from(i.taskId?.value ?? []).toString("hex"), reference: i.reference, reason: i.reason, action: i.action, sinceOffset: i.sinceOffset.toString() })),
  };
});
handle("session:create", async () => {
  const c = requireClient();
  const r = await c.createSession(freshId());
  await c.acquireSessionLease(r.sessionId, `desktop ${app.getVersion()}`);
  saveLocalState({ sessionId: r.sessionId });
  return r.sessionId;
});
handle("session:snapshot", async (_e: IpcMainInvokeEvent, sessionId: unknown) => {
  const sid = requireSessionId(sessionId);
  const s = await requireClient().getSessionSnapshot(sid);
  return {
    sessionId: sid,
    state: s.state,
    generation: Number(s.generation),
    lastOffset: s.lastOffset.toString(),
    tasks: s.tasks.map((t) => ({ taskId: Buffer.from(t.taskId?.value ?? []).toString("hex"), goalText: t.goalText, state: t.state, generation: Number(t.generation), createdAtMs: Number(t.createdAt?.seconds ?? 0n) * 1000, origin: t.origin, parentTaskId: t.parentTaskId ? Buffer.from(t.parentTaskId.value).toString("hex") : null })),
  };
});
handle("task:create", async (_e: IpcMainInvokeEvent, sessionId: unknown, goal: unknown, commandIdHex: unknown, workspaceRoot: unknown, issueUrl: unknown, options: unknown) => {
  const sid = requireSessionId(sessionId);
  // PX-118: the one creation option the Fleet form offers; the Core decides what isolation means.
  const isolation = (options as { isolation?: unknown } | null | undefined)?.isolation;
  if (isolation !== undefined && isolation !== "NONE" && isolation !== "WORKTREE") throw new Error("BAD_ARGUMENT: isolation must be NONE or WORKTREE");
  // PX-010: from an issue, the goal may be empty (the Core names the task after it).
  const issue = typeof issueUrl === "string" && issueUrl.trim().length > 0 ? issueUrl.trim() : undefined;
  if (issue !== undefined && (issue.length > 2_000 || !/^https:\/\/[^\s/]+\/[^\s/]+\/[^\s/]+\/issues\/\d+$/.test(issue))) throw new Error("BAD_ARGUMENT: issue URL must be https://<host>/<owner>/<repo>/issues/<number>");
  const g = issue !== undefined && (typeof goal !== "string" || goal.trim().length === 0) ? "" : requireGoal(goal);
  const root = optionalWorkspaceRoot(workspaceRoot);
  // The renderer supplies a stable command id so a retry after a crash replays instead of duplicating.
  const cid = typeof commandIdHex === "string" && HEX32.test(commandIdHex) ? new Uint8Array(Buffer.from(commandIdHex, "hex")) : freshId();
  const c = requireClient();
  if (c.leaseGeneration(sid) === undefined) await c.joinSessionLease(sid, `desktop ${app.getVersion()}`);
  return c.createTask(sid, g, cid, root, issue, isolation === "WORKTREE" ? { isolation } : {});
});
handle("task:start", async (_e: IpcMainInvokeEvent, sessionId: unknown, taskId: unknown, options: unknown) => {
  const sid = requireSessionId(sessionId);
  const tid = requireTaskId(taskId);
  // PX-054: skills the person named in the slash menu; the Core still decides whether each may reach the model.
  const skills = requireSkillNames((options as { skills?: unknown } | null | undefined)?.skills);
  const c = requireClient();
  if (c.leaseGeneration(sid) === undefined) await c.joinSessionLease(sid, `desktop ${app.getVersion()}`);
  return c.startTask(sid, tid, skills.length > 0 ? { skills } : {});
});
// PX-024: cancel and steer the focused task from the keyboard. Cancel is
// confirmed in the renderer before it reaches here; steering queues one
// line of input under the session lease (QueueInput STEER).
handle("task:cancel", async (_e: IpcMainInvokeEvent, sessionId: unknown, taskId: unknown) => {
  const sid = requireSessionId(sessionId);
  const tid = requireTaskId(taskId);
  const c = requireClient();
  if (c.leaseGeneration(sid) === undefined) await c.joinSessionLease(sid, `desktop ${app.getVersion()}`);
  return c.cancelTask(sid, tid);
});
handle("task:steer", async (_e: IpcMainInvokeEvent, sessionId: unknown, taskId: unknown, text: unknown) => {
  const sid = requireSessionId(sessionId);
  const tid = requireTaskId(taskId);
  if (typeof text !== "string" || text.trim().length === 0 || text.length > 20_000) throw new Error("BAD_ARGUMENT: text");
  const c = requireClient();
  if (c.leaseGeneration(sid) === undefined) await c.joinSessionLease(sid, `desktop ${app.getVersion()}`);
  const r = await c.queueInput(sid, tid, text, "STEER");
  return { sequence: r.sequence.toString(), offset: r.offset.toString() };
});
// REQ-EV-0190, REQ-PX-054: attaching a file is `composer:attachPath` and
// `composer:attachBytes` (composer-ipc.ts): main reads a chosen file (bounded),
// decides its type from its bytes, and the Core normalizes it; the renderer
// never sees a filesystem and the preload resolves a File's path itself.
// Review surface (docs/20): immutable, revision-bound payloads from the Core.
handle("review:bundle", async (_e: IpcMainInvokeEvent, taskId: unknown) => {
  const b = await requireClient().getReviewBundle(requireTaskId(taskId));
  return {
    taskId: Buffer.from(b.taskId?.value ?? []).toString("hex"),
    taskState: b.taskState,
    workspaceRevision: b.workspaceRevision.toString(),
    baseCommit: b.baseCommit,
    workspaceRoot: b.workspaceRoot,
    files: b.files.map((f) => ({ path: f.path, status: f.status, binary: f.binary, fileRevision: f.fileRevision, oldContentRef: f.oldContentRef, newContentRef: f.newContentRef, hunks: f.hunks.map((h) => ({ index: h.index, header: h.header, lines: h.lines, toolCallId: h.toolCallId, toolName: h.toolName, turnId: h.turnId, runId: h.runId, attributed: h.attributed, alsoCallIds: h.alsoCallIds, attributionBasis: h.attributionBasis, hunkDigest: h.hunkDigest, decision: h.decision, autoAcceptEligible: h.autoAcceptEligible })) })),
    planJson: b.planJson,
    selfReviewJson: b.selfReviewJson,
    verificationRuns: b.verificationRuns.map((v) => ({ id: v.verificationRunId, stage: v.stage, status: v.status, candidateRevision: v.candidateRevision, checks: v.checkIds.map((id, i) => ({ id, status: v.checkStatuses[i] ?? "" })) })),
    attributions: b.attributions,
    quarantined: b.quarantined,
    invariantFindings: b.invariantFindings,
    receipts: b.receipts,
    evidenceLinks: b.evidenceLinks,
    ciEvidence: b.ciEvidence.map((c) => ({ name: c.name, runId: c.runId.toString(), status: c.status, conclusion: c.conclusion, url: c.url, completedAt: c.completedAt, logRef: c.logRef, logTruncated: c.logTruncated, commit: c.commit, provenance: c.provenance })),
    ciRejected: b.ciRejected.map((c) => ({ name: c.name, headSha: c.headSha, reason: c.reason })),
    repairAttempts: b.repairAttempts.map((a) => ({ ordinal: a.ordinal, failureSignature: a.failureSignature, hypothesis: a.hypothesis, intendedFix: a.intendedFix, outcome: a.outcome, reverted: a.reverted, escalation: a.escalation })),
    reviewComments: b.reviewComments.map((t) => ({ commentId: t.commentId.toString(), kind: t.kind, author: t.author, url: t.url, path: t.path, line: t.line.toString(), body: t.body, trust: t.trust, disposition: t.disposition, reason: t.reason, inputId: t.inputId, answered: t.answered, reportedBack: t.reportedBack, createdAt: t.createdAt })),
    // PX-214: the isolated reviewer's latest recorded result, one finding at a time; `verified` is the Core's own check against the tree.
    reviewer: {
      state: b.reviewerState,
      verdict: b.reviewerVerdict,
      confidence: b.reviewerConfidence,
      summary: b.reviewerSummary,
      candidateRevision: b.reviewerCandidateRevision.toString(),
      resultDigest: b.reviewerResultDigest,
      findings: b.reviewerFindings.map((f) => ({ findingId: f.findingId, severity: f.severity, category: f.category, path: f.path, line: f.line, claim: f.claim, suggestedAction: f.suggestedAction, verified: f.verified, unsupportedReason: f.unsupportedReason, dismissed: f.dismissed, dismissedBy: f.dismissedBy, dismissedReason: f.dismissedReason, fixRequests: f.fixRequests })),
      questions: b.reviewerQuestions,
      note: b.reviewerNote,
    },
  };
});
// PX-127: the Core reads the forge (its token, the task's lease) and records
// what it read; this process makes no forge call.
handle("review:ingestCi", async (_e: IpcMainInvokeEvent, sessionId: unknown, taskId: unknown) => {
  const sid = requireSessionId(sessionId);
  const tid = requireTaskId(taskId);
  const c = requireClient();
  if (c.leaseGeneration(sid) === undefined) await c.joinSessionLease(sid, `desktop ${app.getVersion()}`);
  const r = await c.ingestCiResults(sid, tid);
  return { commit: r.commit, checks: r.checks.length, refused: r.rejected.length, evidenceClass: r.evidenceClass, offset: r.offset.toString() };
});
// PX-211: the Core reads the task's pull request again (state and checks) through the forge adapter and records what it said;
// this process makes no forge call.
handle("review:refreshPullRequest", async (_e: IpcMainInvokeEvent, sessionId: unknown, taskId: unknown) => {
  const sid = requireSessionId(sessionId);
  const tid = requireTaskId(taskId);
  const c = requireClient();
  if (c.leaseGeneration(sid) === undefined) await c.joinSessionLease(sid, `desktop ${app.getVersion()}`);
  const r = await c.refreshPullRequest(sid, tid);
  return { pullRequest: r.pullRequest ? pullRequestView(r.pullRequest) : null, offset: r.offset.toString(), archived: r.archived, archiveOffset: r.archiveOffset.toString(), autoFixQueued: r.autoFixQueued, autoFixStopped: r.autoFixStopped, mergePhase: r.mergePhase };
});
// PX-212: the task's auto-fix switch, held by the Core (its schedule acts on it with nobody connected). The Core asks for the repair
// turn through the ordinary start, under the task's own run mode; this process starts nothing.
handle("review:setAutoFix", async (_e: IpcMainInvokeEvent, sessionId: unknown, taskId: unknown, enabled: unknown) => {
  const sid = requireSessionId(sessionId);
  const tid = requireTaskId(taskId);
  if (typeof enabled !== "boolean") throw new Error("BAD_ARGUMENT: enabled must be a boolean");
  const c = requireClient();
  if (c.leaseGeneration(sid) === undefined) await c.joinSessionLease(sid, `desktop ${app.getVersion()}`);
  const r = await c.setAutoFix(sid, tid, enabled);
  return { enabled: r.enabled, attempts: r.attempts, cap: r.cap, stopped: r.stopped, offset: r.offset.toString() };
});
// PX-213: merge when ready, held by the Core. The Core raises the approval of the merge once the checks pass; the merge happens
// only on a person's decision on that approval (the docked approval card). This process merges nothing.
handle("review:setMergeWhenReady", async (_e: IpcMainInvokeEvent, sessionId: unknown, taskId: unknown, enabled: unknown, method: unknown) => {
  const sid = requireSessionId(sessionId);
  const tid = requireTaskId(taskId);
  if (typeof enabled !== "boolean") throw new Error("BAD_ARGUMENT: enabled must be a boolean");
  if (method !== "merge" && method !== "squash" && method !== "rebase") throw new Error("BAD_ARGUMENT: method must be merge, squash or rebase");
  const c = requireClient();
  if (c.leaseGeneration(sid) === undefined) await c.joinSessionLease(sid, `desktop ${app.getVersion()}`);
  const r = await c.setMergeWhenReady(sid, tid, enabled, method);
  return { enabled: r.enabled, method: r.method, phase: r.phase, detail: r.detail, approvalId: r.approvalId, headSha: r.headSha, mergeSha: r.mergeSha, offset: r.offset.toString() };
});
// PX-211: the session's archive-after-merge preference, held by the Core (its schedule archives with nobody connected).
handle("prefs:pullRequests", async (_e: IpcMainInvokeEvent, sessionId: unknown) => {
  const r = await requireClient().pullRequestPreferences(requireSessionId(sessionId));
  return { archiveAfterMerge: r.archiveAfterMerge, offset: r.offset.toString() };
});
handle("prefs:setPullRequests", async (_e: IpcMainInvokeEvent, sessionId: unknown, archiveAfterMerge: unknown) => {
  const sid = requireSessionId(sessionId);
  if (typeof archiveAfterMerge !== "boolean") throw new Error("BAD_ARGUMENT: archiveAfterMerge must be a boolean");
  const c = requireClient();
  if (c.leaseGeneration(sid) === undefined) await c.joinSessionLease(sid, `desktop ${app.getVersion()}`);
  const r = await c.setPullRequestPreferences(sid, archiveAfterMerge);
  return { archiveAfterMerge: r.archiveAfterMerge, offset: r.offset.toString() };
});
handle("review:ingestComments", async (_e: IpcMainInvokeEvent, sessionId: unknown, taskId: unknown) => {
  const sid = requireSessionId(sessionId);
  const tid = requireTaskId(taskId);
  const c = requireClient();
  if (c.leaseGeneration(sid) === undefined) await c.joinSessionLease(sid, `desktop ${app.getVersion()}`);
  const r = await c.ingestReviewComments(sid, tid);
  return { steered: r.steered.length, ignored: r.ignored.length, alreadyTaken: r.alreadyTaken, offset: r.offset.toString() };
});
handle("review:codeView", async (_e: IpcMainInvokeEvent, taskId: unknown, path: unknown, expectedFileRevision: unknown) => {
  const v = await requireClient().getCodeView(requireTaskId(taskId), requireRelativePath(path), typeof expectedFileRevision === "string" ? expectedFileRevision : "");
  return { workspaceRevision: v.workspaceRevision.toString(), fileRevision: v.fileRevision, path: v.path, contentRef: v.contentRef, syntaxLanguage: v.syntaxLanguage, changedRanges: v.changedRanges, evidenceLinks: v.evidenceLinks, stale: v.stale, text: v.text };
});
handle("review:decide", async (_e: IpcMainInvokeEvent, sessionId: unknown, taskId: unknown, decision: unknown, rejected: unknown, note: unknown, expectedWorkspaceRevision: unknown) => {
  const sid = requireSessionId(sessionId);
  const tid = requireTaskId(taskId);
  if (decision !== "ACCEPT" && decision !== "RETURN") throw new Error("BAD_ARGUMENT: decision must be ACCEPT or RETURN");
  if (!Array.isArray(rejected) || rejected.length > 10_000) throw new Error("BAD_ARGUMENT: rejected must be a list");
  const rej = rejected.map((r) => {
    const x = r as { path?: unknown; index?: unknown };
    if (typeof x.path !== "string" || typeof x.index !== "number" || !Number.isInteger(x.index) || x.index < 0) throw new Error("BAD_ARGUMENT: rejected hunk must be {path, index}");
    return { path: requireRelativePath(x.path), index: x.index };
  });
  const n = typeof note === "string" && note.length <= 20_000 ? note : "";
  const rev = typeof expectedWorkspaceRevision === "string" && /^\d+$/.test(expectedWorkspaceRevision) ? BigInt(expectedWorkspaceRevision) : 0n;
  const c = requireClient();
  if (c.leaseGeneration(sid) === undefined) await c.joinSessionLease(sid, `desktop ${app.getVersion()}`);
  const d = await c.decideReview(sid, tid, decision, rej, n, rev);
  return { taskState: d.taskState, commit: d.commit, reverted: d.reverted, workspaceRevision: d.workspaceRevision.toString() };
});
// PX-005 (docs/20, docs/29): a person's one-hunk edit goes to the Core's
// ChangeTransaction bound to the revisions the review showed; main holds
// nothing of it after the call.
handle("review:patch", async (_e: IpcMainInvokeEvent, sessionId: unknown, taskId: unknown, patch: unknown) => {
  const sid = requireSessionId(sessionId);
  const tid = requireTaskId(taskId);
  const x = (patch ?? {}) as { path?: unknown; old?: unknown; new?: unknown; expectedWorkspaceRevision?: unknown; expectedFileRevision?: unknown };
  if (typeof x.old !== "string" || typeof x.new !== "string" || x.old.length === 0 || x.old.length > 262_144 || x.new.length > 262_144) throw new Error("BAD_ARGUMENT: patch needs old (non-empty) and new text, at most 256 KiB each");
  if (typeof x.expectedWorkspaceRevision !== "string" || !/^\d+$/.test(x.expectedWorkspaceRevision)) throw new Error("BAD_ARGUMENT: expectedWorkspaceRevision must be the revision the review showed");
  const c = requireClient();
  if (c.leaseGeneration(sid) === undefined) await c.joinSessionLease(sid, `desktop ${app.getVersion()}`);
  const r = await c.applyUserPatch(sid, tid, {
    path: requireRelativePath(x.path),
    old: x.old,
    new: x.new,
    expectedWorkspaceRevision: BigInt(x.expectedWorkspaceRevision),
    expectedFileRevision: typeof x.expectedFileRevision === "string" ? x.expectedFileRevision : "",
  });
  return { workspaceRevision: r.workspaceRevision.toString(), previousRevision: r.previousRevision.toString(), fileRevision: r.fileRevision, beforeHash: r.beforeHash, matchTier: r.matchTier, offset: r.offset.toString(), replayed: r.replayed };
});
// PX-007: the pull request from the accepted candidate. The first call
// returns APPROVAL_PENDING (the push and the POST are one protected effect
// bound to an intent hash); the renderer decides it through
// `approval:resolve` and calls again for OPENED/UPDATED — or DENIED, which
// leaves the branch local. The forge token never leaves the Core.
handle("review:pullRequest", async (_e: IpcMainInvokeEvent, sessionId: unknown, taskId: unknown, expectedCandidateRevision: unknown, update: unknown) => {
  const sid = requireSessionId(sessionId);
  const tid = requireTaskId(taskId);
  if (typeof expectedCandidateRevision !== "string" || !/^\d+$/.test(expectedCandidateRevision)) throw new Error("BAD_ARGUMENT: expectedCandidateRevision must be the revision the review accepted");
  const c = requireClient();
  if (c.leaseGeneration(sid) === undefined) await c.joinSessionLease(sid, `desktop ${app.getVersion()}`);
  const a = await c.openPullRequest(sid, tid, BigInt(expectedCandidateRevision), { update: update === true });
  return { status: a.status, approvalId: a.approvalId, intentHash: a.intentHash, number: a.number.toString(), url: a.url, branch: a.branch, headSha: a.headSha, candidateRevision: a.candidateRevision.toString(), receipts: a.effectReceiptIds.length, replayed: a.replayed, detail: a.detail };
});
// PX-001/PX-023: a decision on a protected effect names the intent hash the
// person saw; the Core refuses any other (INTENT_MISMATCH).
handle("approval:resolve", async (_e: IpcMainInvokeEvent, sessionId: unknown, approvalId: unknown, approve: unknown, reason: unknown, intentHash: unknown) => {
  const sid = requireSessionId(sessionId);
  // The Core names an approval as a UUID (hyphenated); the wire wants its bytes.
  const aid = typeof approvalId === "string" ? approvalId.replace(/-/g, "") : "";
  if (!/^[0-9a-f]{32}$/.test(aid)) throw new Error("BAD_ARGUMENT: approvalId");
  if (typeof intentHash !== "string" || intentHash.length === 0 || intentHash.length > 128) throw new Error("BAD_ARGUMENT: intentHash must be the intent the approval showed");
  const c = requireClient();
  if (c.leaseGeneration(sid) === undefined) await c.joinSessionLease(sid, `desktop ${app.getVersion()}`);
  const r = await c.resolveApproval(sid, aid, approve === true, typeof reason === "string" ? reason.slice(0, 2000) : "", intentHash);
  return { approvalId: Buffer.from(r.approvalId?.value ?? []).toString("hex"), status: r.status, offset: r.offset.toString() };
});
// REQ-EV-0222 / PX-023: the person's answer to the agent's typed question
// (an option id, or free text when the question allows it).
handle("question:respond", async (_e: IpcMainInvokeEvent, sessionId: unknown, taskId: unknown, questionId: unknown, optionId: unknown, text: unknown) => {
  const sid = requireSessionId(sessionId);
  const tid = requireTaskId(taskId);
  if (typeof questionId !== "string" || questionId.length === 0 || questionId.length > 128) throw new Error("BAD_ARGUMENT: questionId");
  const c = requireClient();
  if (c.leaseGeneration(sid) === undefined) await c.joinSessionLease(sid, `desktop ${app.getVersion()}`);
  return c.respondToQuestion(sid, tid, questionId, typeof optionId === "string" ? optionId.slice(0, 128) : "", typeof text === "string" ? text.slice(0, 20_000) : "");
});
// ---- M7.1 browser sessions (docs/22): the renderer asks main to open a
// session for a task and to place the view; everything the page does stays
// in main's sandboxed view and the Core's log.
handle("browser:open", async (_e: IpcMainInvokeEvent, sessionId: unknown, taskId: unknown) => {
  const sid = requireSessionId(sessionId);
  const tid = requireTaskId(taskId);
  const c = requireClient();
  if (c.leaseGeneration(sid) === undefined) await c.joinSessionLease(sid, `desktop ${app.getVersion()}`);
  return browserHost.open(sid, tid);
});
handle("browser:show", (_e: IpcMainInvokeEvent, browserSessionId: unknown, bounds: unknown) => {
  if (typeof browserSessionId !== "string" || !HEX32.test(browserSessionId)) throw new Error("BAD_ARGUMENT: browserSessionId");
  const b = (bounds ?? {}) as { x?: unknown; y?: unknown; width?: unknown; height?: unknown };
  const n = (v: unknown) => (typeof v === "number" && Number.isFinite(v) && v >= 0 && v <= 20_000 ? v : null);
  const rect = { x: n(b.x), y: n(b.y), width: n(b.width), height: n(b.height) };
  if (rect.x === null || rect.y === null || rect.width === null || rect.height === null) throw new Error("BAD_ARGUMENT: bounds");
  return browserHost.show(browserSessionId, rect as { x: number; y: number; width: number; height: number });
});
handle("browser:hide", (_e: IpcMainInvokeEvent, browserSessionId: unknown) => {
  if (typeof browserSessionId !== "string" || !HEX32.test(browserSessionId)) throw new Error("BAD_ARGUMENT: browserSessionId");
  browserHost.hide(browserSessionId);
});
handle("browser:close", async (_e: IpcMainInvokeEvent, browserSessionId: unknown) => {
  if (typeof browserSessionId !== "string" || !HEX32.test(browserSessionId)) throw new Error("BAD_ARGUMENT: browserSessionId");
  await browserHost.close(browserSessionId);
});
handle("browser:describe", (_e: IpcMainInvokeEvent, browserSessionId: unknown, taskId: unknown) => {
  if (typeof browserSessionId !== "string" || !HEX32.test(browserSessionId)) throw new Error("BAD_ARGUMENT: browserSessionId");
  // A task asks only for the views it owns (PX-073); the shell's own panel names none.
  if (taskId !== undefined && taskId !== null && (typeof taskId !== "string" || !HEX32.test(taskId))) throw new Error("BAD_ARGUMENT: taskId");
  return browserHost.describe(browserSessionId, typeof taskId === "string" ? taskId : undefined);
});
handle("browser:session", async (_e: IpcMainInvokeEvent, browserSessionId: unknown, taskId: unknown) => {
  if (typeof browserSessionId !== "string" || !HEX32.test(browserSessionId)) throw new Error("BAD_ARGUMENT: browserSessionId");
  const tid = requireTaskId(taskId);
  const v = await requireClient().browserSession(browserSessionId, tid);
  return { browserSessionId, taskId: tid, partition: v.partition, controller: v.controller, leaseGeneration: v.leaseGeneration.toString(), hostAttached: v.hostAttached, hostKind: v.hostKind, url: v.url, title: v.title, stateVersion: v.stateVersion.toString(), fingerprint: v.fingerprint, closed: v.closed };
});
handle("browser:log", () => browserHost.log.slice());
// PX-073: a task lists and selects only the views it owns.
handle("browser:list", (_e: IpcMainInvokeEvent, taskId: unknown) => browserHost.listViews(requireTaskId(taskId)));
handle("browser:select", (_e: IpcMainInvokeEvent, taskId: unknown, browserSessionId: unknown) => {
  if (typeof browserSessionId !== "string" || !HEX32.test(browserSessionId)) throw new Error("BAD_ARGUMENT: browserSessionId");
  return browserHost.selectView(requireTaskId(taskId), browserSessionId);
});
// PX-073 / PX-120: the person's browser policy - which local destinations and
// which origins the sessions may use. Only this shell sets it; the Core and
// the model have no way to (the host takes no policy from a request).
handle("browser:policy", () => browserHost.getPolicy());
handle("browser:setPolicy", (_e: IpcMainInvokeEvent, next: unknown) => {
  const o = (next && typeof next === "object" ? next : {}) as { allowTargets?: unknown; allowOrigins?: unknown };
  const list = (v: unknown): string[] | undefined => (Array.isArray(v) && v.length <= 200 && v.every((x) => typeof x === "string" && x.length <= 200) ? (v as string[]) : undefined);
  return browserHost.setPolicy({ ...(list(o.allowTargets) ? { allowTargets: list(o.allowTargets)! } : {}), ...(list(o.allowOrigins) ? { allowOrigins: list(o.allowOrigins)! } : {}) });
});
handle("browser:refusals", (_e: IpcMainInvokeEvent, browserSessionId: unknown) => {
  if (typeof browserSessionId !== "string" || !HEX32.test(browserSessionId)) throw new Error("BAD_ARGUMENT: browserSessionId");
  return browserHost.refusals(browserSessionId);
});
// PX-073: a certificate error waits for the person (Reject or Trust, remembered per workspace, listable and clearable).
handle("browser:certDecide", (_e: IpcMainInvokeEvent, browserSessionId: unknown, id: unknown, decision: unknown) => {
  if (typeof browserSessionId !== "string" || !HEX32.test(browserSessionId)) throw new Error("BAD_ARGUMENT: browserSessionId");
  if (typeof id !== "string" || id.length > 64) throw new Error("BAD_ARGUMENT: id");
  if (decision !== "trust" && decision !== "reject") throw new Error("BAD_ARGUMENT: decision must be trust or reject");
  return browserHost.certDecide(browserSessionId, id, decision);
});
handle("browser:certTrusts", () => browserHost.certTrusts());
// PX-216: the agent's navigation to an origin nobody has decided asks in the pane: Allow once, Always allow or Deny. The decision
// belongs to the origin the card showed (main refuses any other); Always allow and Deny are listed in Settings and removable there.
handle("browser:siteDecide", (_e: IpcMainInvokeEvent, browserSessionId: unknown, id: unknown, origin: unknown, decision: unknown) => {
  if (typeof browserSessionId !== "string" || !HEX32.test(browserSessionId)) throw new Error("BAD_ARGUMENT: browserSessionId");
  if (typeof id !== "string" || id.length > 64) throw new Error("BAD_ARGUMENT: id");
  if (typeof origin !== "string" || origin.length > 300) throw new Error("BAD_ARGUMENT: origin");
  if (decision !== "allow_once" && decision !== "allow_always" && decision !== "deny") throw new Error("BAD_ARGUMENT: decision must be allow_once, allow_always or deny");
  return browserHost.siteDecide(browserSessionId, id, origin, decision);
});
handle("browser:sites", () => browserHost.siteList());
handle("browser:siteRemove", (_e: IpcMainInvokeEvent, origin: unknown) => {
  if (typeof origin !== "string" || origin.length === 0 || origin.length > 300) throw new Error("BAD_ARGUMENT: origin");
  return browserHost.siteRemove(origin);
});
handle("browser:certClear", () => browserHost.certClear());
// PX-073: the person sets the viewport a view emulates (null resets whichever stands, the agent's included); the host checks the bounds.
handle("browser:setEmulation", (_e: IpcMainInvokeEvent, browserSessionId: unknown, device: unknown) => {
  if (typeof browserSessionId !== "string" || !HEX32.test(browserSessionId)) throw new Error("BAD_ARGUMENT: browserSessionId");
  if (device !== null && typeof device !== "object") throw new Error("BAD_ARGUMENT: device");
  return browserHost.setEmulation(browserSessionId, device);
});
// PX-073: sign out of the sites a session visited (or every session): cookies, storage, service workers and caches.
handle("browser:clearData", async (_e: IpcMainInvokeEvent, browserSessionId: unknown) => {
  if (browserSessionId !== undefined && browserSessionId !== null && (typeof browserSessionId !== "string" || !HEX32.test(browserSessionId))) throw new Error("BAD_ARGUMENT: browserSessionId");
  return browserHost.clearData(typeof browserSessionId === "string" ? browserSessionId : undefined);
});
// IMP-EV-0085: the person's emergency stop — the host fences its input
// first (no model loop in the way), then the Core blocks every new effect.
handle("browser:emergencyStop", async (_e: IpcMainInvokeEvent, sessionId: unknown, reason: unknown) => {
  const sid = requireSessionId(sessionId);
  const why = typeof reason === "string" && reason.length <= 200 ? reason : "emergency stop";
  browserHost.emergencyStop(sid, why);
  const r = await requireClient().emergencyStop(sid, why);
  return { leasesRevoked: r.leasesRevoked, offset: r.offset.toString() };
});
// M7.6: the person takes or returns control of the session (the same
// session; the agent's input is blocked while they hold it).
handle("browser:control", (_e: IpcMainInvokeEvent, browserSessionId: unknown, controller: unknown) => {
  if (typeof browserSessionId !== "string" || !HEX32.test(browserSessionId)) throw new Error("BAD_ARGUMENT: browserSessionId");
  if (controller !== "AGENT" && controller !== "USER") throw new Error("BAD_ARGUMENT: controller must be AGENT or USER");
  return browserHost.setControl(browserSessionId, controller);
});
// The person's own typing into the view (what the E2E uses to type as the person while it holds control).
handle("browser:typeAsPerson", (_e: IpcMainInvokeEvent, browserSessionId: unknown, text: unknown) => {
  if (typeof browserSessionId !== "string" || !HEX32.test(browserSessionId)) throw new Error("BAD_ARGUMENT: browserSessionId");
  if (typeof text !== "string" || text.length > 200) throw new Error("BAD_ARGUMENT: text");
  return browserHost.typeAsPerson(browserSessionId, text);
});
handle("browser:probe", (_e: IpcMainInvokeEvent, browserSessionId: unknown) => {
  if (typeof browserSessionId !== "string" || !HEX32.test(browserSessionId)) throw new Error("BAD_ARGUMENT: browserSessionId");
  return browserHost.probe(browserSessionId);
});
// PX-023 notification delivery: the renderer decides what warrants an OS
// notification (opt-in per kind, quiet hours); main only hands the text to
// the OS and keeps a bounded log of what it delivered (what the E2E reads
// instead of watching the notification centre). No secret, no path, no
// Core payload is in a notification: title and one line.
const deliveredNotifications: { id: string; title: string; body: string; atMs: number; shown: boolean }[] = [];
// REQ-PX-206: a click on a notification opens what it is about (its task, or Inbox), the link an update opens. The shown
// notifications are held so their click handlers live as long as the OS may show them.
const shownNotifications: Notification[] = [];
function openFromNotification(id: string): void {
  if (win && !win.isDestroyed()) {
    if (win.isMinimized()) win.restore();
    win.show();
    win.focus();
  }
  send("notify:open", notificationTarget(id));
}
handle("notify:deliver", (_e: IpcMainInvokeEvent, id: unknown, title: unknown, body: unknown) => {
  if (typeof id !== "string" || id.length > 128 || typeof title !== "string" || title.length > 200 || typeof body !== "string" || body.length > 1000) throw new Error("BAD_ARGUMENT: notification");
  const shown = Notification.isSupported() && process.env.MODBIT_SUPPRESS_OS_NOTIFICATIONS !== "1";
  if (shown) {
    const n = new Notification({ title, body, silent: true });
    n.on("click", () => openFromNotification(id));
    shownNotifications.push(n);
    if (shownNotifications.length > 20) shownNotifications.splice(0, shownNotifications.length - 20);
    n.show();
  }
  deliveredNotifications.push({ id, title, body, atMs: Date.now(), shown });
  if (deliveredNotifications.length > 200) deliveredNotifications.splice(0, deliveredNotifications.length - 200);
  return { shown };
});
handle("notify:log", () => deliveredNotifications.slice());
// REQ-PX-206: Inbox's updates. List reads the Core's headers (and notes them), so every read state is the Core's; mark read
// moves the Core's read marker for the update's task to the update's offset; clear is the person's. Nothing here takes text.
async function updatesView(): Promise<{ updates: ReturnType<typeof withReadState>; unread: number; cap: number }> {
  const headers = (await noteUpdates().catch(() => null)) ?? [];
  const list = withReadState(updates.entries(), headers);
  return { updates: list, unread: list.filter((u) => !u.read).length, cap: updates.cap };
}
async function markTaskRead(taskId: string, offset: string): Promise<void> {
  const sid = updatesSession();
  if (!sid) throw new Error("CORE_UNAVAILABLE: no session");
  const c = requireClient();
  await ensureSessionLease(c, sid);
  await c.markRead(sid, taskId, BigInt(offset));
}
handle("inbox:updates", () => updatesView());
handle("inbox:markRead", async (_e: IpcMainInvokeEvent, id: unknown) => {
  if (typeof id !== "string" || !HEX32.test(id)) throw new Error("BAD_ARGUMENT: update id must be 32 hex chars");
  const u = updates.get(id);
  if (!u) throw new Error("UNKNOWN_UPDATE: that update is not in the record");
  await markTaskRead(u.taskId, u.offset);
  return updatesView();
});
handle("inbox:markAllRead", async () => {
  const unread = (await updatesView()).updates.filter((u) => !u.read);
  const upTo = new Map<string, bigint>();
  for (const u of unread) if ((upTo.get(u.taskId) ?? -1n) < BigInt(u.offset)) upTo.set(u.taskId, BigInt(u.offset));
  for (const [taskId, offset] of upTo) await markTaskRead(taskId, offset.toString());
  return updatesView();
});
handle("inbox:clear", async () => {
  updates.clear();
  updates.save();
  return updatesView();
});
// ---- Credentials (M7.8): the secret crosses main once, from the renderer's
// input to safeStorage; what comes back is a handle. The Core is told the
// handle, label, origin and account name.
handle("credential:add", async (_e: IpcMainInvokeEvent, label: unknown, origin: unknown, username: unknown, secret: unknown) => {
  if (typeof label !== "string" || label.length > 200) throw new Error("BAD_ARGUMENT: label");
  if (typeof origin !== "string" || origin.length > 2048) throw new Error("BAD_ARGUMENT: origin");
  if (typeof username !== "string" || username.length > 200) throw new Error("BAD_ARGUMENT: username");
  if (typeof secret !== "string" || secret.length === 0 || secret.length > 4096 || secret.includes("\0")) throw new Error("BAD_ARGUMENT: secret");
  const h = await credentials.add(label, origin, username, secret);
  await requireClient().registerBrowserCredential({ handle: h.handle, label: h.label, origin: h.origin, username: h.username });
  return h;
});
handle("credential:list", () => credentials.list());
handle("credential:remove", async (_e: IpcMainInvokeEvent, handle: unknown) => {
  if (typeof handle !== "string" || !/^cred_[0-9a-f]{12}$/.test(handle)) throw new Error("BAD_ARGUMENT: handle");
  const removed = credentials.remove(handle);
  await requireClient().forgetBrowserCredential(handle).catch(() => {});
  return { removed };
});
// ---- Onboarding (REQ-PX-022, docs/39): provider setup, repository trust,
// starter tasks. The credential crosses main once, from the renderer's input
// field to safeStorage and the Core; it is never returned to the renderer.
handle("onboarding:provider", async (_e: IpcMainInvokeEvent, provider: unknown, apiKey: unknown, baseUrl: unknown) => {
  if (typeof provider !== "string" || !["openai", "anthropic"].includes(provider)) throw new Error("BAD_ARGUMENT: provider must be openai or anthropic");
  if (typeof apiKey !== "string" || apiKey.length > 4096 || apiKey.includes("\0")) throw new Error("BAD_ARGUMENT: key");
  const url = typeof baseUrl === "string" && baseUrl.length <= 2048 && /^https?:\/\//.test(baseUrl) ? baseUrl : "";
  const c = requireClient();
  const configured = await c.configureProvider(provider, apiKey, url);
  const model = configured.models.find((m) => m.includes("mini")) ?? configured.models[0] ?? "";
  // The live test call: the provider answers, or the cause is named.
  const probe = await c.probeModel(configured.endpoint, model);
  const ok = probe.status === "COMPLETED";
  // What the live call could not confirm is not left registered: the Core
  // forgets the endpoint and the credential with it.
  if (!ok) await c.configureProvider(provider, "", "").catch(() => {});
  const stored = ok && apiKey.length > 0 ? await storeProvider(provider, url, apiKey) : { persisted: false };
  return {
    endpoint: configured.endpoint,
    model,
    ok,
    errorCode: probe.errorCode,
    errorMessage: probe.errorMessage,
    persisted: stored.persisted,
    keychainAvailable: await keychainUsable(),
  };
});
handle("onboarding:providerStatus", async () => {
  const rec = loadProvider();
  // What the Core actually has is the truth; the keychain record is only
  // what this profile will hand it on the next start.
  const endpoints = await requireClient().listProviders().catch(() => []);
  const ready = endpoints.filter((e) => e.credentialAvailable).map((e) => e.endpoint);
  // Run waits for this answer, and a provider the Core already has does not need the keychain.
  return { configured: ready.length > 0, endpoints: [...new Set(ready)], stored: rec !== null, provider: rec?.provider ?? "", keychainAvailable: await answerWithin(keychainUsable(), 2000, false), keychainBackend: keychainBackend() };
});
handle("onboarding:trust", async (_e: IpcMainInvokeEvent, sessionId: unknown, workspaceRoot: unknown) => {
  const sid = requireSessionId(sessionId);
  const root = optionalWorkspaceRoot(workspaceRoot);
  if (!root) throw new Error("BAD_ARGUMENT: workspace root required");
  const abs = resolve(root);
  if (!existsSync(abs)) throw new Error("REPOSITORY_MISSING: that folder does not exist on this machine");
  const c = requireClient();
  if (c.leaseGeneration(sid) === undefined) await c.joinSessionLease(sid, `desktop ${app.getVersion()}`);
  const r = await c.trustRepository(sid, abs);
  return { workspaceRoot: abs, offset: r.offset };
});
handle("onboarding:starters", async (_e: IpcMainInvokeEvent, workspaceRoot: unknown) => {
  const root = optionalWorkspaceRoot(workspaceRoot);
  if (!root) throw new Error("BAD_ARGUMENT: workspace root required");
  return requireClient().listStarterTasks(resolve(root));
});
// PX-046 / PX-047: the agent list and the conversation, over the Core's header, transcript and search projections.
const conversationRegistrar = {
  handle: (channel: string, fn: (...args: unknown[]) => unknown) => handle(channel, (_e, ...args) => fn(...args)),
  client: requireClient,
  sessionId: requireSessionId,
  taskId: requireTaskId,
  lease: async (c: CoreClient, sid: string) => {
    if (c.leaseGeneration(sid) === undefined) await c.joinSessionLease(sid, `desktop ${app.getVersion()}`);
  },
};
registerConversationHandlers(conversationRegistrar);
// REQ-PX-063 / 064 / 068: projects and the worktree surface (list, removal, cleanup, apply-back).
registerProjectHandlers(conversationRegistrar);
// REQ-PX-048: the Changes app's revert, stage and Commit and push, each a typed Core command named for its session.
registerChangesHandlers(conversationRegistrar);
// REQ-PX-106: the Customize view over the skills, hooks and extensions the Core already holds. The two OS acts it needs are the person's.
registerCustomizeHandlers(conversationRegistrar, {
  pickDirectory: async () => {
    const r = await dialog.showOpenDialog({ title: "Choose another agent's configuration to import", properties: ["openDirectory"] });
    return r.canceled || !r.filePaths[0] ? null : r.filePaths[0];
  },
  reveal: (path) => shell.showItemInFolder(path),
});
// REQ-PX-214: fix one of the isolated reviewer's findings, or set it aside with a reason. The findings themselves ride `review:bundle`.
registerReviewFindingsHandlers({
  handle: (channel, fn) => handle(channel, (_e, ...args) => fn(...args)),
  client: requireClient,
  sessionId: requireSessionId,
  taskId: requireTaskId,
  lease: async (c, sid) => {
    if (c.leaseGeneration(sid) === undefined) await c.joinSessionLease(sid, `desktop ${app.getVersion()}`);
  },
});
// REQ-PX-054..056: the composer's mode, preference, queue, interrupt, slash, model and attachment commands.
registerComposerHandlers({
  handle: (channel, fn) => handle(channel, (_e, ...args) => fn(...args)),
  client: requireClient,
  sessionId: requireSessionId,
  taskId: requireTaskId,
  lease: async (c, sid) => {
    if (c.leaseGeneration(sid) === undefined) await c.joinSessionLease(sid, `desktop ${app.getVersion()}`);
  },
  thumbnail: (bytes) => {
    try {
      const img = nativeImage.createFromBuffer(Buffer.from(bytes));
      if (img.isEmpty()) return null;
      const { width } = img.getSize();
      return (width > 96 ? img.resize({ width: 96, quality: "good" }) : img).toDataURL();
    } catch {
      return null;
    }
  },
  readFile: (path, maxBytes) => {
    const abs = resolve(path);
    const st = statSync(abs, { throwIfNoEntry: false });
    if (!st) throw new Error("BAD_ARGUMENT: file does not exist");
    if (!st.isFile()) throw new Error("ATTACHMENT_REFUSED: only a file can be attached, not a folder");
    if (st.size > maxBytes) throw new Error(`ATTACHMENT_REFUSED: The file is larger than ${Math.round(maxBytes / (1024 * 1024))} MB, the most one attachment may be.`);
    return { name: abs.split(/[\\/]/).pop() ?? "attachment", bytes: new Uint8Array(readFileSync(abs)) };
  },
});
// REQ-PX-057 / 058 / 060 / 062: the approval stack, run modes and allowlist rules, the context ring's accounting and the checkpoint surface.
registerControlHandlers(conversationRegistrar);
// PX-074: native computer control's desktop surface (presence, the permission window, Stop, the action cards). No capture and
// no input API lives in this process: the actuator is the Core's, and Stop is the Core's `ComputerStop`.
registerComputerHandlers(conversationRegistrar, {
  openExternal: (url) => shell.openExternal(url),
  suppressOpen: process.env.MODBIT_SUPPRESS_OPEN_SETTINGS === "1",
  platform: process.platform,
  thumbnail: (bytes, maxWidth) => {
    try {
      const img = nativeImage.createFromBuffer(Buffer.from(bytes));
      if (img.isEmpty()) return null;
      const { width, height } = img.getSize();
      const t = width > maxWidth ? img.resize({ width: maxWidth, quality: "good" }) : img;
      const sz = t.getSize();
      return { dataUrl: t.toDataURL(), width: sz.width || width, height: sz.height || height };
    } catch {
      return null;
    }
  },
  size: (bytes) => {
    try {
      const img = nativeImage.createFromBuffer(Buffer.from(bytes));
      return img.isEmpty() ? null : img.getSize();
    } catch {
      return null;
    }
  },
});
handle("debug:openedSettings", () => openedSettings.slice());
// REQ-PX-086: the automations surface (definitions, the enable approval, test and manual runs, history, pause and kill).
registerAutomationHandlers(conversationRegistrar);
// REQ-PX-048 (the apps panel): the Terminal, Files and Evidence apps. Every
// call validates its arguments here and goes to the Core through the one
// client; the renderer gets views, never a socket, a path outside the
// workspace or a buffer it owns.
handle("terminal:list", (_e: IpcMainInvokeEvent, taskId: unknown) => terminalHost.list(taskId === undefined || taskId === null || taskId === "" ? undefined : requireTaskId(taskId)));
handle("terminal:open", (_e: IpcMainInvokeEvent, sessionId: unknown, taskId: unknown, rows: unknown, cols: unknown) => terminalHost.openOwn(requireSessionId(sessionId), requireTaskId(taskId), requireDimension(rows, "rows"), requireDimension(cols, "cols")));
handle("terminal:attach", (_e: IpcMainInvokeEvent, sessionId: unknown, taskId: unknown, terminalId: unknown, afterCursor: unknown, opts: unknown) => {
  const o = (opts ?? {}) as { windowBytes?: unknown; takeInputLease?: unknown; stealInputLease?: unknown };
  return terminalHost.attach(requireSessionId(sessionId), requireTaskId(taskId), requireHandle(terminalId, "terminal id"), requireCursor(afterCursor), {
    windowBytes: optionalWindow(o.windowBytes),
    takeInputLease: o.takeInputLease === undefined ? false : requireBool(o.takeInputLease, "takeInputLease"),
    stealInputLease: o.stealInputLease === undefined ? false : requireBool(o.stealInputLease, "stealInputLease"),
    owner: _e.sender.id,
  });
});
// An attachment is the window's that opened it (REQ-PX-203): another window's handle is refused as unknown.
handle("terminal:ack", (_e: IpcMainInvokeEvent, attachId: unknown, cursor: unknown) => terminalHost.ack(requireHandle(attachId, "attach id"), requireCursor(cursor), _e.sender.id));
handle("terminal:detach", (_e: IpcMainInvokeEvent, attachId: unknown) => terminalHost.detach(requireHandle(attachId, "attach id"), _e.sender.id));
handle("terminal:input", (_e: IpcMainInvokeEvent, attachId: unknown, hold: unknown, steal: unknown) => terminalHost.input(requireHandle(attachId, "attach id"), requireBool(hold, "hold"), steal === undefined ? false : requireBool(steal, "steal"), _e.sender.id));
handle("terminal:resize", (_e: IpcMainInvokeEvent, attachId: unknown, rows: unknown, cols: unknown) => terminalHost.resize(requireHandle(attachId, "attach id"), requireDimension(rows, "rows"), requireDimension(cols, "cols"), _e.sender.id));
handle("terminal:write", (_e: IpcMainInvokeEvent, attachId: unknown, data: unknown) => terminalHost.write(requireHandle(attachId, "attach id"), requireKeystrokes(data), _e.sender.id));
handle("terminal:kill", (_e: IpcMainInvokeEvent, sessionId: unknown, taskId: unknown, terminalId: unknown) => terminalHost.kill(requireSessionId(sessionId), requireTaskId(taskId), requireHandle(terminalId, "terminal id")));
handle("terminal:history", (_e: IpcMainInvokeEvent, taskId: unknown, terminalId: unknown, from: unknown, to: unknown) => terminalHost.history(requireTaskId(taskId), requireHandle(terminalId, "terminal id"), requireCursor(from, "from"), requireCursor(to, "to")));
handle("files:list", async (_e: IpcMainInvokeEvent, taskId: unknown, path: unknown) => {
  const l = await requireClient().listWorkspaceDir(requireTaskId(taskId), requireWorkspacePath(path ?? "", true));
  return {
    path: l.path,
    workspaceRevision: l.workspaceRevision.toString(),
    truncated: l.truncated,
    entries: l.entries.map((x) => ({ path: x.path, name: x.name, kind: x.kind, size: x.size.toString(), protected: x.protected })),
  };
});
handle("files:read", async (_e: IpcMainInvokeEvent, taskId: unknown, path: unknown) => {
  const v = await requireClient().readWorkspaceFile(requireTaskId(taskId), requireWorkspacePath(path, false));
  return { path: v.path, status: v.status, size: v.size.toString(), text: v.text, fileRevision: v.fileRevision, workspaceRevision: v.workspaceRevision.toString(), language: v.language };
});
handle("evidence:receipts", async (_e: IpcMainInvokeEvent, taskId: unknown) => {
  const l = await requireClient().effectReceipts(requireTaskId(taskId));
  const hex = (id: { value: Uint8Array } | undefined) => (id ? Buffer.from(id.value).toString("hex") : "");
  return {
    chainValid: l.chainValid,
    detail: l.detail,
    receipts: l.receipts.map((r) => ({ effectId: hex(r.effectId), toolCallId: hex(r.toolCallId), intentHash: r.intentHash, policyDecision: r.policyDecision, executionTarget: r.executionTarget, evidenceRef: r.evidenceRef, status: r.status, occurredAtMs: Number(r.occurredAtMs), receiptHash: r.receiptHash, reversibility: r.reversibility })),
  };
});
handle("events:subscribe", (_e: IpcMainInvokeEvent, sessionId: unknown, afterOffset: unknown) => {
  const sid = requireSessionId(sessionId);
  const after = typeof afterOffset === "string" && /^\d+$/.test(afterOffset) ? BigInt(afterOffset) : 0n;
  subscription = { sessionId: sid, cursor: after };
  requireClient().subscribe(sid, after);
});
handle("debug:coreInfo", () => {
  // Test hook: pid/endpoint only; never the secret.
  const s = supervisor.status;
  return s.state === "connected" ? { pid: s.pid, endpoint: s.endpoint } : null;
});
// Diagnostics (REQ-EV-0075/0076): what this process refused and how it
// brought its renderer back — for the renderer's diagnostics and the E2E.
handle("debug:ipcRefusals", () => ipcRefusals.slice());
handle("debug:rendererLog", () => rendererLog.slice());

// REQ-EV-0076 (docs/32): the renderer is a view of the Core's session, not
// its owner. When its process dies — a crash, the OS killing it — this
// process keeps the Core connection, the session lease and the browser views,
// notes what happened, and opens a fresh window in the old one's place; the
// new renderer takes the session snapshot from the Core and subscribes from
// its cursor, as at any start. Nothing of the session lives in the renderer
// to lose.
const rendererLog: { reason: string; exitCode: number; reloaded: boolean; atMs: number }[] = [];
/**
 * What a window is for: the app's window, or one pane of one task popped out of the dock (REQ-PX-203). Both are made here, by
 * the one constructor in this file, with the same web preferences, preload and page; the session's Content-Security-Policy
 * (set once, for every page, at start) covers both. Navigation and new windows are refused in both. Only what a window may ask
 * differs, and that is decided in `handle` from this record, never by the window.
 */
type WindowRole = { kind: "app" } | { kind: "pane"; ref: PaneRef; title: string; state: PaneViewState };
function createAppWindow(role: WindowRole, bounds?: { width: number; height: number; x?: number; y?: number }): BrowserWindow {
  const min = role.kind === "app" ? WINDOW_MIN : PANE_WINDOW_MIN;
  const w = new BrowserWindow({
    ...(bounds ?? WINDOW_DEFAULT),
    // REQ-PX-049 / AFW-A02: the window never gets smaller than the shell's layout can use (a pane window: than a pane can).
    minWidth: min.width,
    minHeight: min.height,
    // The window controls sit in the agent list's own 40 px head on macOS; a pane window keeps the system's title bar and its title.
    ...(process.platform === "darwin" && role.kind === "app" ? { titleBarStyle: "hiddenInset" as const, trafficLightPosition: { x: 14, y: 13 } } : {}),
    ...(role.kind === "pane" ? { title: role.title } : {}),
    show: true,
    webPreferences: {
      preload: join(__dirname, "..", "preload", "preload.cjs"),
      contextIsolation: true,
      nodeIntegration: false,
      sandbox: true,
      webSecurity: true,
    },
  });
  const contentsId = w.webContents.id;
  w.webContents.on("will-navigate", (e) => e.preventDefault());
  w.webContents.setWindowOpenHandler(() => ({ action: "deny" }));
  // REQ-PX-048: a window that loads again (a reload, a crash's replacement) holds none of its old terminal attachments; another window's go on.
  w.webContents.on("did-start-loading", () => void terminalHost.detachAll(contentsId));
  // A window that is gone holds none either (a crashed renderer's input lease would otherwise outlive it).
  w.on("closed", () => void terminalHost.detachAll(contentsId));
  if (role.kind === "pane") {
    paneWindows.set(contentsId, { win: w, ref: role.ref, title: role.title, state: role.state });
    // The page keeps the title it was given, not the document's.
    w.on("page-title-updated", (e) => e.preventDefault());
    // A pane window whose renderer is gone closes, and its pane goes back to the dock as it last was.
    w.webContents.on("render-process-gone", (_e, details) => {
      rendererLog.push({ reason: `pane window: ${details.reason}`, exitCode: details.exitCode, reloaded: false, atMs: Date.now() });
      if (!w.isDestroyed()) w.destroy();
    });
    w.on("closed", () => {
      const p = paneWindows.get(contentsId);
      paneWindows.delete(contentsId);
      void terminalHost.detachAll(contentsId);
      if (p) send("pane:returned", { taskId: p.ref.taskId, kind: p.ref.kind, state: p.state });
      send("pane:windows", paneList());
    });
    void w.loadFile(join(__dirname, "..", "renderer", "index.html"), { hash: "pane" });
    return w;
  }
  win = w;
  // REQ-PX-049: closing the window asks first when work is running (the same question as quitting).
  w.on("close", (e) => {
    if (quitConfirmed || win !== w) return;
    e.preventDefault();
    void requestQuit();
  });
  // The report is sent once, when the Core connects; a renderer that was not listening yet would never see the counts. Sending it
  // again once the page has loaded is idempotent (the renderer takes the counts once per boot).
  w.webContents.on("did-finish-load", () => {
    for (const afterMs of [0, 600]) setTimeout(() => (lastRecovery !== null && !w.isDestroyed() ? w.webContents.send("core:recovery", lastRecovery) : undefined), afterMs);
  });
  // One path for "this window's renderer is gone", whoever notices first: Chromium's own report, or the liveness watch below.
  let gone = false;
  const rendererGone = (reason: string, exitCode: number, via: "event" | "watch") => {
    if (gone) return;
    const replace = reason !== "clean-exit" && win === w && !w.isDestroyed();
    if (replace) gone = true;
    rendererLog.push({ reason, exitCode, reloaded: replace, atMs: Date.now() });
    if (rendererLog.length > 50) rendererLog.splice(0, rendererLog.length - 50);
    console.error(`modbit-desktop: renderer gone: reason=${reason} exitCode=${exitCode} via=${via} replacing=${replace}`);
    if (!replace) return;
    // The views the dead renderer showed leave the old window first (they
    // are this process's, not the window's); the new renderer shows them
    // again when it opens its panel. Pane windows are not the app window's
    // and stay open; the new renderer reads which panes they hold.
    browserHost.windowReplaced(w);
    // Its terminal attachments end with it, before the new window attaches again (they were every attachment before PX-203).
    void terminalHost.detachAll(contentsId);
    createAppWindow({ kind: "app" }, w.getBounds());
    w.destroy();
  };
  w.webContents.on("render-process-gone", (_e, details) => rendererGone(details.reason, details.exitCode, "event"));
  // On Windows a renderer whose process was terminated from outside has been seen to stay unreported by Chromium for a minute or
  // more (the process is gone, `render-process-gone` never arrives, the window stays blank). The OS process is the truth: a
  // renderer whose pid no longer exists on two consecutive looks, while the page is not mid-navigation, is gone.
  let lastDeadPid = 0;
  const watch = setInterval(() => {
    if (gone || w.isDestroyed() || win !== w) {
      clearInterval(watch);
      return;
    }
    const pid = w.webContents.getOSProcessId();
    if (!pid || w.webContents.isLoading()) {
      lastDeadPid = 0;
      return;
    }
    let alive = true;
    try {
      process.kill(pid, 0);
    } catch (e) {
      alive = (e as NodeJS.ErrnoException).code === "EPERM";
    }
    if (alive) lastDeadPid = 0;
    else if (lastDeadPid === pid) {
      clearInterval(watch);
      rendererGone("killed", -1, "watch");
    } else lastDeadPid = pid;
  }, 1000);
  w.on("closed", () => clearInterval(watch));
  void w.loadFile(join(__dirname, "..", "renderer", "index.html"));
  return w;
}

// ---- REQ-PX-203 (DR-PX-2026-11-11-021 MWS-10): Pop out. The app's window asks for a pane of a task to have a window of its own;
// the pane window asks who it is, says what it shows, asks the app's window to show something, and goes back to the dock.
handle("pane:popOut", (e: IpcMainInvokeEvent, sessionId: unknown, taskId: unknown, kind: unknown, state: unknown, title: unknown, size: unknown) => {
  if (e.sender !== win?.webContents) throw new Error("SENDER_REFUSED: only the app's window pops a pane out");
  const sid = requireSessionId(sessionId);
  const tid = requireTaskId(taskId);
  if (!isPoppable(kind)) throw new Error("BAD_ARGUMENT: this pane cannot be popped out");
  const t = typeof title === "string" ? title.slice(0, 500) : "";
  const existing = [...paneWindows.values()].find((p) => p.ref.taskId === tid && p.ref.kind === kind);
  if (existing) {
    existing.win.show();
    existing.win.focus();
    return paneList();
  }
  const z = (size ?? {}) as { width?: unknown; height?: unknown };
  const dim = (v: unknown, lo: number, fallback: number) => (typeof v === "number" && Number.isFinite(v) ? Math.round(Math.min(4000, Math.max(lo, v))) : fallback);
  createAppWindow({ kind: "pane", ref: { sessionId: sid, taskId: tid, kind }, title: paneWindowTitle(kind, t), state: cleanViewState(state) }, { width: dim(z.width, PANE_WINDOW_OPEN_MIN.width, PANE_WINDOW_DEFAULT.width), height: dim(z.height, PANE_WINDOW_OPEN_MIN.height, PANE_WINDOW_DEFAULT.height) });
  send("pane:windows", paneList());
  return paneList();
});
handle("pane:windows", (e: IpcMainInvokeEvent) => {
  if (e.sender !== win?.webContents) throw new Error("SENDER_REFUSED: only the app's window lists the pane windows");
  return paneList();
});
handle("pane:focus", (e: IpcMainInvokeEvent, taskId: unknown, kind: unknown) => {
  if (e.sender !== win?.webContents) throw new Error("SENDER_REFUSED: only the app's window brings a pane window forward");
  const tid = requireTaskId(taskId);
  const p = [...paneWindows.values()].find((x) => x.ref.taskId === tid && x.ref.kind === kind);
  if (!p || p.win.isDestroyed()) return false;
  if (p.win.isMinimized()) p.win.restore();
  p.win.show();
  p.win.focus();
  return true;
});
/** The pane window that asks, or a refusal: these channels answer pane windows only. */
function askingPane(e: IpcMainInvokeEvent): PaneWindow {
  const p = paneWindows.get(e.sender.id);
  if (!p) throw new Error("SENDER_REFUSED: only a pane window asks this");
  return p;
}
handle("pane:context", (e: IpcMainInvokeEvent) => {
  const p = askingPane(e);
  return { sessionId: p.ref.sessionId, taskId: p.ref.taskId, kind: p.ref.kind, title: p.title, state: p.state };
});
handle("pane:state", (e: IpcMainInvokeEvent, state: unknown) => {
  const p = askingPane(e);
  p.state = cleanViewState(state);
});
handle("pane:show", (e: IpcMainInvokeEvent, request: unknown) => {
  const p = askingPane(e);
  const r = cleanShowRequest(request);
  if (!r) throw new Error("BAD_ARGUMENT: show what?");
  if (!win || win.isDestroyed()) return false;
  if (win.isMinimized()) win.restore();
  win.show();
  win.focus();
  send("pane:show", { taskId: p.ref.taskId, ...r });
  return true;
});
handle("pane:return", (e: IpcMainInvokeEvent, state: unknown) => {
  const p = askingPane(e);
  if (state !== undefined) p.state = cleanViewState(state);
  setImmediate(() => (p.win.isDestroyed() ? undefined : p.win.close()));
});

app.whenReady().then(async () => {
  session.defaultSession.webRequest.onHeadersReceived((details, cb) => {
    cb({ responseHeaders: { ...details.responseHeaders, "Content-Security-Policy": ["default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; connect-src 'none'; object-src 'none'; base-uri 'none'; form-action 'none'"] } });
  });
  createAppWindow({ kind: "app" });
  updater.start();
  const provider = loadProvider();
  if (provider) await recallProviderKey(provider);
  await supervisor.start();
});

app.on("window-all-closed", () => {
  app.quit();
});

// REQ-PX-049 quit protection. Quitting stops the Core (the desktop supervises
// it with a parent tether), so with tasks or background terminals running the
// person is asked first, and the question says exactly what quitting does
// (lifecycle.ts). `MODBIT_QUIT_PROMPT=off` is the automation switch: a harness
// that closes the app mid-run answers the question once, for every run.
let quitConfirmed = false;
let quitPrompting = false;
/** The person chose "Quit and resume on reopen" (a Core input, recorded by EndSession). */
let quitResume = false;
let shutdownStarted = false;

async function activeWork(): Promise<ActiveWork> {
  const panes = { paneWindows: paneWindows.size, tasksInPaneWindows: 0, terminalsInPaneWindows: 0 };
  const c = supervisor.current();
  if (!c) return { runningTasks: 0, runningTerminals: 0, ...panes };
  const sid = loadLocalState().sessionId;
  const within = <T,>(p: Promise<T>, fallback: T): Promise<T> => Promise.race([p.catch(() => fallback), new Promise<T>((r) => setTimeout(() => r(fallback), 2000))]);
  const hex = (id: { value: Uint8Array } | undefined) => (id ? Buffer.from(id.value).toString("hex") : "");
  const [tasks, terminals] = await Promise.all([
    sid ? within(c.getSessionSnapshot(sid).then((s) => s.tasks.filter((t) => t.state === "Running").map((t) => hex(t.taskId))), []) : Promise.resolve([] as string[]),
    within(c.listTerminals().then((l) => l.terminals.filter((t) => t.state === "RUNNING").map((t) => t.sessionId)), []),
  ]);
  // REQ-PX-203: the work a pane window shows is counted where it is: a running task one of them shows, a running terminal one of them is attached to.
  const paneTasks = new Set([...paneWindows.values()].map((p) => p.ref.taskId));
  const paneTerminals = new Set(terminalHost.open().filter((a) => paneWindows.has(a.owner)).map((a) => a.terminalId));
  panes.tasksInPaneWindows = tasks.filter((t) => paneTasks.has(t)).length;
  panes.terminalsInPaneWindows = terminals.filter((t) => paneTerminals.has(t)).length;
  return { runningTasks: tasks.length, runningTerminals: terminals.length, ...panes };
}

async function requestQuit(): Promise<void> {
  if (quitConfirmed) {
    app.quit();
    return;
  }
  if (quitPrompting) return;
  quitPrompting = true;
  try {
    const work = process.env.MODBIT_QUIT_PROMPT === "off" ? { runningTasks: 0, runningTerminals: 0 } : await activeWork();
    if (!noWork(work)) {
      const p = quitPrompt(work);
      const options = { type: "warning" as const, message: p.message, detail: p.detail, buttons: [...p.buttons], defaultId: 0, cancelId: 0, noLink: true };
      const r = win && !win.isDestroyed() ? await dialog.showMessageBox(win, options) : await dialog.showMessageBox(options);
      const choice = quitChoice(work, r.response);
      if (choice === "stay") return;
      quitResume = choice === "quit-resume";
    }
    quitConfirmed = true;
    app.quit();
  } finally {
    quitPrompting = false;
  }
}

// Shutdown never waits on anything past a short deadline: a step that fails or
// hangs is reported (stderr and the profile's shutdown log) and the quit goes on.
const SHUTDOWN_DEADLINE_MS = 2000;
app.on("before-quit", (e) => {
  if (!quitConfirmed) {
    e.preventDefault();
    void requestQuit();
    return;
  }
  if (shutdownStarted) return;
  shutdownStarted = true;
  e.preventDefault();
  // Quitting (window close, Cmd+Q, or a harness closing the app) must stop the
  // Core child and the socket, or the main process lingers.
  // First the session ends, in the Core, while it is still there: its session-end hooks run to completion (AFW-J11)
  // and the person's resume choice is recorded. Only then are the views closed and the Core stopped.
  const hookRuns: SessionEndRun[] = [];
  const sessionEnd: ShutdownStep = {
    name: "session-end",
    run: async () => {
      const sessionId = loadLocalState().sessionId;
      if (!sessionId) return;
      const c = supervisor.current();
      if (!c) throw new Error("the Core was not reachable, so the session-end hooks did not run");
      const ended = await c.endSession(sessionId, quitResume).catch((e: Error) => {
        throw new Error(`the Core did not end the session (${e.message}), so the session-end hooks may not have run`);
      });
      hookRuns.push(...ended.hooks.map((h) => ({ hook: h.hook, outcome: h.outcome, detail: h.detail })));
      const failure = sessionEndFailure(hookRuns);
      if (failure) throw new Error(failure);
    },
  };
  const steps: ShutdownStep[] = [
    { name: "browser-views", run: () => browserHost.closeAll() },
    { name: "updater", run: () => updater.stop() },
    { name: "core", run: () => supervisor.stop() },
  ];
  void runShutdown([sessionEnd], SESSION_END_DEADLINE_MS)
    .then(async (first) => {
      const rest = await runShutdown(steps, SHUTDOWN_DEADLINE_MS);
      return { completed: [...first.completed, ...rest.completed], failed: [...first.failed, ...rest.failed], timedOut: [...first.timedOut, ...rest.timedOut] };
    })
    .then(async (report) => {
      if (report.failed.length > 0 || report.timedOut.length > 0) {
        process.stderr.write(`modbit: shutdown did not finish cleanly: ${JSON.stringify(report)}\n`);
        try {
          writeFileSync(join(dataDir, "shutdown-log.json"), JSON.stringify({ atMs: Date.now(), ...report, hooks: hookRuns }));
        } catch {
          // the log is a courtesy; the quit goes on
        }
        // The failure is shown, not just logged: the person is told what did not finish before the app goes.
        // (`MODBIT_QUIT_PROMPT=off` is the automation switch for every question at quit, this one included.)
        if (process.env.MODBIT_QUIT_PROMPT !== "off") {
          const why = [...report.failed.map((f) => (f.name === "session-end" ? f.reason : `${f.name}: ${f.reason}`)), ...report.timedOut.map((n) => `${n} was still running when Modbit gave up waiting for it`)];
          await dialog.showMessageBox({ type: "warning", message: "Modbit did not finish closing cleanly.", detail: `${why.join("\n")}\n\nEverything the Core had accepted is saved. The details are in shutdown-log.json in your Modbit data folder.`, buttons: ["OK"], noLink: true }).catch(() => undefined);
        }
      }
    })
    .finally(() => app.quit());
});
export type { WireEvent };
