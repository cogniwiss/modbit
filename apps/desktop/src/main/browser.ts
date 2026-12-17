/**
 * The browser host (M7.1, docs/22 "Local browser"): Electron main holds one
 * sandboxed `WebContentsView` per browser session — its own persisted
 * partition, Node disabled, strict context isolation, the renderer sandbox —
 * attaches it to the Core's session over the authenticated socket, and
 * answers the Core's typed requests through the Chrome DevTools Protocol
 * on that same `webContents`. The renderer only choreographs where the view
 * sits; the page never gets a privileged API, never opens windows, never
 * downloads, never gets a permission, and is never navigated anywhere but
 * http(s). The person sees exactly the session the agent drives.
 *
 * Hardening (PX-073, PX-120) lives here, inside the host, so neither the
 * Core nor the model can go around it: every DevTools-protocol command goes
 * through one funnel that refuses the deny list; every request the page
 * makes goes through a per-session proxy that checks the address it
 * connects to; every tool call looks at the page it would act on; a
 * certificate error waits for the person; a permission is denied and named;
 * a session's view is owned by its task and reclaimed when it is the least
 * recently used of the hidden; a device emulation the agent sets lasts for
 * its turn, is shown to the person with a Reset, and never replaces theirs.
 */
import { BrowserWindow, session as electronSession, WebContentsView, type WebContents } from "electron";
import type { CoreClient } from "@modbit/ide-adapter-core";
import { indexDom, mergeAx, type AxNode, type DomIndex, type DomNode, type RawNode } from "./browser-ax.ts";
import { CertHold, CertTrustStore, type CertInfo, type Trust } from "./browser-cert.ts";
import { afterTurn, agentMayEmulate, fitScale, parseDevice, type Device, type Emulation } from "./browser-emulation.ts";
import { PageFeedback } from "./browser-feedback.ts";
import { bringsBackReclaimed, NoticeBatcher, OBSERVER_BINDING, OBSERVER_SOURCE, OBSERVER_WORLD, type Notice } from "./browser-observer.ts";
import { CdpDenied, PolicyStore, checkOrigin, checkUrlLiteral, describeClass, guardCdp, listFromEnv, type AddressClass, type BrowserPolicy } from "./browser-policy.ts";
import { ALLOW_ONCE_MS, SiteStore, type SiteEntry } from "./browser-sites.ts";
import { admitsAgentInput, isHumanInput } from "./lease.ts";
import { StopRegistry } from "./stop.ts";
import { TargetProxy, resolverWithOverrides, type Denial, type Resolver } from "./target-proxy.ts";

/** A frame the last snapshot covered, as an action needs to find it again. */
interface FrameRec {
  key: string;
  frameId: string;
  /** The DevTools session of an out-of-process frame; undefined = the page's own session. */
  sessionId?: string;
  parentKey?: string;
  /** The element that holds the frame, in the document of `parentKey` (the page's when there is none); undefined when that document was not read. */
  ownerBackendId?: number;
  origin: string;
}

interface ChildTarget {
  targetId: string;
  type: string;
  url: string;
  parentFrameId?: string;
}

/** The question the pane shows when the agent navigates to an origin nobody has decided (PX-216). */
export interface SiteAsk {
  id: string;
  /** The origin the card shows and the decision belongs to. */
  origin: string;
  /** The address the agent asked for. */
  url: string;
  atMs: number;
}

/** How long an action waits for the page to draw before it gives up with nothing sent: well past the one frame a second Chromium grants a page whose picture is on no screen. */
const FRAME_WAIT_MS = 4_000;
/** How long the pointer may take to get to the element before a click is given up with nothing pressed: a page drawn once a second takes a move as seldom. With the wait for a frame it stays under the Core's 15 s. */
const POINTER_WAIT_MS = 3_000;
/**
 * What is at a point of the element's own viewport, run in the host's world: what is over the element there (null: nothing is), whether the
 * pointer is on it, and how many trusted events of `type` the document has had. The engine counts those itself: the page cannot add to them
 * or stop them, and they stand where a listener does not (after document.open(), or behind a listener of the page that ends the event).
 * (`:hover` carries the element's name because a page in quirks mode matches a bare one for links only.)
 */
const AT_POINT = "function(x, y, type) { const el = (this.ownerDocument || document).elementFromPoint(x, y); const over = !el ? 'nothing' : el === this || this.contains(el) || el.contains(this) ? null : el.tagName + (el.id ? '#' + el.id : ''); return { over, pointer: el !== null && el.matches(CSS.escape(el.localName) + ':hover'), count: performance.eventCounts.get(type) ?? 0 }; }";
/** From a point in a frame's viewport to the point in the viewport of the document that holds it, for a frame that is moved and scaled; and what covers the frame there. */
const FRAME_POINT = "function(x, y) { const r = this.getBoundingClientRect(); const s = getComputedStyle(this); const at = { x: r.left + (this.clientLeft + parseFloat(s.paddingLeft) + x) * (r.width / this.offsetWidth), y: r.top + (this.clientTop + parseFloat(s.paddingTop) + y) * (r.height / this.offsetHeight) }; const el = this.getRootNode().elementFromPoint(at.x, at.y); return { ...at, over: el === this ? null : el ? el.tagName + (el.id ? '#' + el.id : '') : 'nothing' }; }";

type Refusal = { kind: "error"; code: string; message: string };

export interface HostedSession {
  browserSessionId: string;
  taskId: string;
  sessionId: string;
  partition: string;
  view: WebContentsView;
  /** Bumped on every navigation and load the host observes. */
  stateVersion: number;
  attached: boolean;
  shown: boolean;
  /** The control lease generation this host last learned from the Core
   *  (M7.6): an agent input stamped with an older one is fenced here. */
  leaseGeneration: number;
  /** Who holds control, as last learned. */
  controller: "AGENT" | "USER";
  /** The bounds the view was last shown at (a hidden view keeps its layout). */
  lastBounds: { x: number; y: number; width: number; height: number };
  /** IMP-EV-0083: the exact web contents attached — verified before every request. */
  webContentsId: number;
  /** IMP-EV-0089: a JavaScript dialog the page opened is up (`MODAL_BLOCKING`). */
  dialogOpen: boolean;
  /** IMP-EV-0089: the dialog the page opened during the current action (type and message), if any. */
  dialogSeen: { type: string; message: string } | null;
  /** IMP-EV-0081: the view's process died and the host is bringing it back. */
  restarting?: boolean;
  /** IMP-EV-0089: permissions the page asked for during the current action (all denied). */
  permissionsAsked: string[];
  /** IMP-EV-0087: when the person last acted in the view (ms epoch), 0 = never. */
  humanInputAt: number;
  /** The workspace the session's task works in (what a certificate trust is remembered for). */
  workspace: string;
  /** The proxy every request of the page goes through (PX-120). */
  proxy: TargetProxy;
  feedback: PageFeedback;
  batcher: NoticeBatcher;
  /** The DevTools bridge is attached and its domains enabled. */
  cdpReady: boolean;
  /** The enabling of the current DevTools session: a request that needs the bridge waits for it. */
  cdpSetup: Promise<void> | null;
  /** Counts the DevTools sessions cut on this view: a setup begun on an earlier one stops. */
  cdpEpoch: number;
  /** Out-of-process frames attached to the page's DevTools session. */
  children: Map<string, ChildTarget>;
  /** The frames the last snapshot covered. */
  frames: Map<string, FrameRec>;
  /** Times the view's process died: an action that spans one has an unknown outcome. */
  goneCount: number;
  /** Trusted pointer and key presses the documents reported getting, by DevTools session ("" the page's, else an out-of-process frame's): what says an input arrived where it was meant to. */
  inputsSeen: Map<string, number>;
  /** Agent actions under way that keep the page awake. */
  awake: number;
  /** When the session last served a request or was shown (the LRU order). */
  lastUsedAt: number;
  /** The view was reclaimed to free memory; it is brought back on the next use. */
  reclaimed: { url: string; atMs: number } | null;
  /** The next request answers `VIEW_RESET` once, saying what was lost. */
  pendingReset: string | null;
  /** A revive in flight: a request that arrives meanwhile waits for the reset note to be set (PX-073). */
  reviving: Promise<void> | null;
  /** PX-216: a navigation the agent asked for to an origin nobody has decided, waiting for the person. */
  siteAsk: SiteAsk | null;
  /** PX-216: an Allow once the person gave, by origin; the next navigation to that origin uses it up. */
  siteOnce: Map<string, number>;
  /** PX-073: the device viewport in force and whose it is; null = the view's own. */
  emulation: Emulation | null;
  /** The scale the emulated page is painted at (1 without an emulation): CSS pixels of the page to pixels of the view. */
  emulationScale: number;
  /** Turns that ended: an emulation the agent asked for before one ended is not applied after it. */
  emulationTurn: number;
  /** Emulation changes are applied one at a time, in the order they were asked for. */
  emulationQueue: Promise<unknown>;
  /** A refit to the view's new size waits in that order already. */
  emulationRefit: boolean;
  /** A main-frame load of a real page is under way (the view still shows the page before it until it commits). */
  pageLoading: boolean;
  /** A certificate error waiting for the person. */
  certHold: CertHold | null;
  certCallbacks: ((trusted: boolean) => void)[];
  /** Called when a certificate hold appears (a navigation waiting on it gives up waiting). */
  onCertHold: (() => void) | null;
  /** Refusals of the target policy since the session began. */
  refusals: { atMs: number; host: string; address: string; class: AddressClass; reason: string; document: boolean; main: boolean; url: string }[];
  /** Document requests (main frame, sub-frame) seen lately, to tell a refused document from a refused script. */
  docRequests: { atMs: number; host: string; port: number; url: string; type: string }[];
}

interface PageState {
  url: string;
  title: string;
  ready: boolean;
  state_version: number;
}

type Clip = { x: number; y: number; width: number; height: number };

type HostRequest =
  | { kind: "navigate"; url: string }
  | { kind: "state" }
  | { kind: "snapshot"; max_nodes: number; observer?: boolean }
  | { kind: "capture"; clip: Clip | null; fit?: [number, number] }
  | { kind: "act"; backend_dom_node_id: number; action: "click" | "fill" | "select" | "check" | "uncheck" | "press" | "fill_credential"; value?: string; key?: string; at?: [number, number] | null; credential_handle?: string; frame?: string }
  | { kind: "scroll"; backend_dom_node_id?: number; frame?: string; mode: string; dx?: number; dy?: number }
  | { kind: "console"; since?: number; limit: number }
  | { kind: "network"; since?: number; limit: number; failed_only?: boolean }
  | { kind: "activity" }
  | { kind: "emulate"; device?: unknown }
  | { kind: "end_emulation" }
  | { kind: "isolation" }
  | { kind: "close" };

const HOST_KIND = "electron-main";

/** The requests that look at or act on the page: each is gated on the page's origin. */
const PAGE_GATED = new Set(["snapshot", "capture", "act", "scroll", "console", "network", "activity", "emulate"]);

/** The permissions a page may use (everything else is denied and named). */
const PERMISSIONS_ALLOWED = new Set(["clipboard-sanitized-write"]);

/**
 * How long a change of the emulation waits for the page. One not taken back by then is dropped with its DevTools session (unless a
 * dialog holds the page); one not taken on stays with the person as pending, and is withdrawn from the agent.
 */
const EMULATION_TAKE_MS = 3_000;

/** What a page asked for, in the words the agent and the person read: Electron says only "media" for a camera and a microphone. */
function permissionNames(permission: string, details: unknown): string[] {
  if (permission !== "media") return [permission];
  const types = (details as { mediaTypes?: unknown } | undefined)?.mediaTypes;
  const names = (Array.isArray(types) ? types : []).map((t) => (t === "video" ? "camera" : t === "audio" ? "microphone" : "")).filter((t) => t !== "");
  return names.length > 0 ? names : [permission];
}

/** Hidden views kept before the least recently used is reclaimed. */
function hiddenCap(): number {
  const n = Number(process.env.MODBIT_BROWSER_HIDDEN_VIEW_CAP);
  return process.env.MODBIT_BROWSER_HIDDEN_VIEW_CAP?.trim() && Number.isInteger(n) && n >= 0 ? n : 6;
}

/** IMP-EV-0089: what takes text — a text-like input, a textarea or an editable element, enabled and writable. */
const EDITABLE_CHECK = "function() { const t = this.tagName; const notText = ['button','submit','checkbox','radio','file','image','reset','range','color']; const ok = (t === 'INPUT' && !notText.includes((this.type || 'text').toLowerCase())) || t === 'TEXTAREA' || this.isContentEditable === true; if (!ok) return 'NOT_A_TEXT_FIELD:' + t + (this.type ? '/' + this.type : ''); if (this.disabled) return 'DISABLED'; if (this.readOnly) return 'READ_ONLY'; return 'ok'; }";

/** The nearest scrollable container of an element, or the page: scrolled as asked. */
const SCROLL_FN = `function(mode, dx, dy) {
  const doc = this.ownerDocument || document;
  const root = doc.scrollingElement || doc.documentElement;
  const scrollable = (el) => { if (!el || el === doc.body || el === doc.documentElement) return false; const s = getComputedStyle(el); const oy = /(auto|scroll|overlay)/.test(s.overflowY) && el.scrollHeight > el.clientHeight; const ox = /(auto|scroll|overlay)/.test(s.overflowX) && el.scrollWidth > el.clientWidth; return oy || ox; };
  let box = null;
  if (this.nodeType === 1 && this !== doc.documentElement && this !== doc.body) { for (let el = this; el; el = el.parentElement) { if (el !== this && scrollable(el)) { box = el; break; } if (el === this && scrollable(el)) { box = el; break; } } }
  const target = box || root;
  const read = () => [Math.round(target.scrollLeft), Math.round(target.scrollTop)];
  const before = read();
  if (mode === 'into_view') { this.scrollIntoView({ block: 'center', inline: 'nearest', behavior: 'instant' }); }
  else if (mode === 'to_top') { target.scrollTo({ top: 0, left: target.scrollLeft, behavior: 'instant' }); }
  else if (mode === 'to_bottom') { target.scrollTo({ top: target.scrollHeight, left: target.scrollLeft, behavior: 'instant' }); }
  else { target.scrollBy({ left: dx, top: dy, behavior: 'instant' }); }
  const after = read();
  const maxX = Math.max(0, Math.round(target.scrollWidth - target.clientWidth));
  const maxY = Math.max(0, Math.round(target.scrollHeight - target.clientHeight));
  const tag = target === root ? 'page' : (target.tagName.toLowerCase() + (target.id ? '#' + target.id : ''));
  const rect = mode === 'into_view' ? this.getBoundingClientRect() : null;
  return { x: after[0], y: after[1], maxX, maxY, moved: before[0] !== after[0] || before[1] !== after[1] || (rect ? rect.top >= 0 && rect.bottom <= innerHeight : false), container: tag };
}`;

function sleep(ms: number): Promise<void> {
  return new Promise<void>((r) => setTimeout(r, ms));
}

/** What `p` gives, or undefined when it fails or takes longer. */
function within<T>(p: Promise<T>, ms: number): Promise<T | undefined> {
  return Promise.race([p.catch(() => undefined), sleep(ms).then(() => undefined)]);
}

export interface HostOptions {
  /** The profile directory (policy and certificate trusts live under it). */
  dataDir: string;
  env: NodeJS.ProcessEnv;
}

export class BrowserHost {
  private readonly sessions = new Map<string, HostedSession>();
  /** Delivery log of every request answered, for the renderer's Browser panel and the E2E. */
  readonly log: { browserSessionId: string; kind: string; ok: boolean; code: string; generation: number; atMs: number; detail?: string }[] = [];
  /** The person's policy: which local destinations and which origins the sessions may use (PX-073, PX-120). */
  readonly policy: PolicyStore;
  /** Certificates the person trusted, per workspace (PX-073). */
  readonly trusts: CertTrustStore;
  /** PX-216: the origins the person allowed or denied for the agent's navigation. */
  readonly sites: SiteStore;
  private readonly window: () => BrowserWindow | null;
  private readonly client: () => CoreClient | null;
  private readonly notify: (channel: string, payload: unknown) => void;
  /** M7.8: the broker's secret for a handle, only for a page at the bound origin; null otherwise. */
  private readonly secretFor: (handle: string, pageOrigin: string) => Promise<string | null>;
  /** Every secret value in the broker's custody (redacted from what the page logs). */
  private readonly secretValues: () => string[];
  /** Reads the stored secrets; awaited before a page exists, so `secretValues` is complete for everything a page logs. */
  private readonly unlockSecrets: () => Promise<void>;
  /** How the proxies resolve names (the system's, with the operator's static answers). */
  private readonly resolver: Resolver;

  constructor(
    window: () => BrowserWindow | null,
    client: () => CoreClient | null,
    notify: (channel: string, payload: unknown) => void,
    secretFor: (handle: string, pageOrigin: string) => Promise<string | null> = async () => null,
    options: HostOptions = { dataDir: "", env: process.env },
    secretValues: () => string[] = () => [],
    unlockSecrets: () => Promise<void> = async () => {},
  ) {
    this.window = window;
    this.client = client;
    this.notify = notify;
    this.secretFor = secretFor;
    this.secretValues = secretValues;
    this.unlockSecrets = unlockSecrets;
    this.resolver = resolverWithOverrides(options.env.MODBIT_BROWSER_HOSTS);
    const dir = options.dataDir;
    this.policy = new PolicyStore(dir ? join(dir, "browser-policy.json") : null, { targets: options.env.MODBIT_BROWSER_ALLOW_TARGETS, origins: options.env.MODBIT_BROWSER_ALLOW_ORIGINS });
    this.trusts = new CertTrustStore(dir ? join(dir, "browser-trusted-certs.json") : null);
    // The raw rung the deny list is written for does not exist in the product. The boundary spec sets this variable to send a method at
    // the same funnel as any other command; unset, nothing is installed. It reaches no renderer, page or model: only code that already
    // runs in this process can call it, and the deny list still holds for it.
    if (options.env.MODBIT_BROWSER_RAW_CDP_PROBE === "1") Object.defineProperty(globalThis, "__modbitRawCdp", { value: (id: string, method: string, params: Record<string, unknown>) => this.rawCdp(id, method, params) });
    this.sites = new SiteStore(dir ? join(dir, "browser-sites.json") : null, listFromEnv(options.env.MODBIT_BROWSER_ALLOW_SITES));
  }

  /** Open (or reuse) the task's session on the Core and attach a fresh view to it. */
  async open(sessionId: string, taskId: string): Promise<{ browserSessionId: string; partition: string; leaseGeneration: string }> {
    const c = this.client();
    if (!c) throw new Error("CORE_UNAVAILABLE: the local Core is restarting");
    await this.unlockSecrets();
    const opened = await c.openBrowserSession(sessionId, taskId);
    const existing = this.sessions.get(opened.browserSessionId);
    if (existing && !this.gone(existing)) {
      if (!existing.attached) await this.attach(existing);
      return { browserSessionId: opened.browserSessionId, partition: opened.partition, leaseGeneration: opened.leaseGeneration.toString() };
    }
    if (existing?.reclaimed) {
      await this.revive(existing);
      if (!existing.attached) await this.attach(existing);
      return { browserSessionId: opened.browserSessionId, partition: opened.partition, leaseGeneration: opened.leaseGeneration.toString() };
    }
    const lastBounds = { x: 0, y: 0, width: 1024, height: 768 };
    const view = this.makeView(opened.partition, lastBounds);
    const workspace = await this.workspaceOf(c, sessionId, taskId);
    const feedback = new PageFeedback();
    feedback.secrets = () => this.secretValues();
    const hosted: HostedSession = {
      browserSessionId: opened.browserSessionId,
      taskId,
      sessionId,
      partition: opened.partition,
      view,
      stateVersion: 0,
      attached: false,
      shown: false,
      leaseGeneration: Number(opened.leaseGeneration),
      controller: opened.controller === "USER" ? "USER" : "AGENT",
      lastBounds,
      webContentsId: view.webContents.id,
      dialogOpen: false,
      dialogSeen: null,
      permissionsAsked: [],
      humanInputAt: 0,
      workspace,
      proxy: undefined as unknown as TargetProxy,
      feedback,
      batcher: undefined as unknown as NoticeBatcher,
      cdpReady: false,
      cdpSetup: null,
      cdpEpoch: 0,
      children: new Map(),
      frames: new Map(),
      goneCount: 0,
      inputsSeen: new Map(),
      awake: 0,
      lastUsedAt: this.touchSeq(),
      reclaimed: null,
      pendingReset: null,
      reviving: null,
      siteAsk: null,
      siteOnce: new Map(),
      pageLoading: false,
      emulation: null,
      emulationScale: 1,
      emulationTurn: 0,
      emulationQueue: Promise.resolve(),
      emulationRefit: false,
      certHold: null,
      certCallbacks: [],
      onCertHold: null,
      refusals: [],
      docRequests: [],
    };
    hosted.proxy = new TargetProxy({ rules: () => this.policy.targetRules(), resolve: this.resolver, onDenied: (d) => this.onDenied(hosted, d) });
    feedback.blocked = (host) => {
      const d = hosted.proxy.denials.find((x) => `${x.host}:${x.port}` === host || x.host === host.split(":")[0]);
      return d ? "TARGET_NOT_ALLOWED" : null;
    };
    hosted.batcher = new NoticeBatcher((n) => this.sendNotice(hosted, n));
    await hosted.proxy.listen();
    // Every request the page makes goes through the proxy - loopback and link-local included.
    await electronSession.fromPartition(opened.partition).setProxy({ proxyRules: `http=127.0.0.1:${hosted.proxy.listening};https=127.0.0.1:${hosted.proxy.listening}`, proxyBypassRules: "<-loopback>" });
    this.harden(hosted);
    this.sessions.set(hosted.browserSessionId, hosted);
    // A document exists from the start (the CDP session needs a target);
    // nothing of the network is touched until the agent navigates.
    await view.webContents.loadURL("about:blank").catch(() => {});
    hosted.stateVersion = 0;
    await this.attach(hosted);
    await this.ensureCdp(hosted).catch(() => {});
    this.enforceHiddenCap();
    return { browserSessionId: opened.browserSessionId, partition: opened.partition, leaseGeneration: opened.leaseGeneration.toString() };
  }

  private makeView(partition: string, bounds: HostedSession["lastBounds"]): WebContentsView {
    const view = new WebContentsView({
      webPreferences: {
        partition,
        sandbox: true,
        contextIsolation: true,
        nodeIntegration: false,
        nodeIntegrationInWorker: false,
        nodeIntegrationInSubFrames: false,
        webSecurity: true,
        allowRunningInsecureContent: false,
        webviewTag: false,
        enableWebSQL: false,
      },
    });
    // A view nobody has opened yet has a size all the same: without one its page is laid out in nothing, and no element has a place to click.
    view.setBounds(bounds);
    return view;
  }

  /** The task's workspace root (what a certificate trust is remembered for); the session's id when none. */
  private async workspaceOf(c: CoreClient, sessionId: string, taskId: string): Promise<string> {
    try {
      const snap = await c.getSessionSnapshot(sessionId);
      const t = snap.tasks.find((x) => Buffer.from(x.taskId?.value ?? []).toString("hex") === taskId);
      if (t?.workspaceRoot) return t.workspaceRoot;
    } catch {
      // no snapshot: the session stands in
    }
    return `session:${sessionId}`;
  }

  /** A refusal of the target policy: recorded, and typed for whoever was waiting on the request. */
  private onDenied(h: HostedSession, d: Denial): void {
    const url = d.url || `${d.host}:${d.port}`;
    // Was it a document (a main frame or a sub-frame) or only a resource?
    // A document is told from a resource by the URL it asked for; a tunnel shows only host and port, so it must be a very recent document request to count.
    const doc = h.docRequests.find((r) => (d.url !== "" ? Date.now() - r.atMs < 60_000 && r.url === d.url : Date.now() - r.atMs < 3_000 && r.host === d.host && r.port === d.port));
    h.refusals.push({ atMs: d.atMs, host: d.host, address: d.address, class: d.class, reason: d.reason, document: doc !== undefined, main: doc?.type === "mainFrame", url });
    if (h.refusals.length > 100) h.refusals.splice(0, h.refusals.length - 100);
    this.log.push({ browserSessionId: h.browserSessionId, kind: "target-refused", ok: false, code: `TARGET_NOT_ALLOWED ${d.class} ${d.host}:${d.port}`, generation: h.leaseGeneration, atMs: d.atMs });
  }

  /** A refusal that was a main-frame document since `sinceMs`, if any. */
  private mainFrameRefusal(h: HostedSession, sinceMs: number) {
    return h.refusals.find((r) => r.atMs >= sinceMs && r.main);
  }

  /** The page never gains anything: no new windows, no downloads, no permissions, no non-http(s) navigation. */
  private harden(h: HostedSession): void {
    const wc = h.view.webContents;
    wc.setWindowOpenHandler(() => ({ action: "deny" }));
    // A destination the page asks for itself (a link, a script's location
    // change, a redirect): http(s) only, and a local or metadata address
    // only when the policy names it. The names that need resolving are
    // checked again by the proxy on the address connected to.
    const guardNavigation = (e: { preventDefault(): void }, url: string): void => {
      if (!/^https?:\/\//i.test(url)) {
        e.preventDefault();
        return;
      }
      const v = checkUrlLiteral(this.policy.targetRules(), url);
      if (!v.ok) {
        e.preventDefault();
        const u = new URL(url);
        const d: Denial = { host: u.hostname, port: Number(u.port) || (u.protocol === "https:" ? 443 : 80), url, class: v.class, address: v.address ?? "", reason: v.reason, atMs: Date.now() };
        h.docRequests.push({ atMs: d.atMs, host: d.host, port: d.port, url, type: "mainFrame" });
        h.proxy.denials.push(d);
        this.onDenied(h, d);
      }
    };
    wc.on("will-navigate", (e, url) => guardNavigation(e, url));
    wc.on("will-redirect", (e, url) => guardNavigation(e, url));
    h.pageLoading = false;
    wc.on("did-start-navigation", (d) => {
      if (d.isMainFrame && !d.isSameDocument && /^https?:/i.test(d.url)) h.pageLoading = true;
    });
    wc.on("did-stop-loading", () => {
      h.pageLoading = false;
    });
    wc.on("did-navigate", () => {
      this.bump(h);
      h.batcher.report({ kind: "navigation" });
    });
    wc.on("did-navigate-in-page", () => {
      this.bump(h);
      h.batcher.report({ kind: "navigation" });
    });
    wc.on("did-finish-load", () => {
      this.bump(h);
      h.batcher.report({ kind: "load" });
    });
    wc.on("render-process-gone", (_e, details) => {
      h.goneCount += 1;
      void this.restartView(h, details.reason);
    });
    // PX-073: a certificate error holds the request for the person.
    wc.on("certificate-error", (event, url, error, certificate, callback) => {
      event.preventDefault();
      let hostPort = url;
      try {
        const u = new URL(url);
        hostPort = `${u.hostname}:${u.port || (u.protocol === "https:" ? "443" : "80")}`;
      } catch {
        // an unparseable URL is held under its own text
      }
      if (this.trusts.has(h.workspace, hostPort, certificate.fingerprint)) {
        callback(true);
        return;
      }
      if (h.certHold && !h.certHold.isSettled && h.certHold.info.hostPort === hostPort && h.certHold.info.fingerprint === certificate.fingerprint) {
        h.certCallbacks.push(callback);
        return;
      }
      const info: CertInfo = { id: `${h.browserSessionId.slice(0, 8)}-${Date.now().toString(36)}`, hostPort, url, error, issuer: certificate.issuerName, subject: certificate.subjectName, validStart: certificate.validStart, validExpiry: certificate.validExpiry, fingerprint: certificate.fingerprint };
      const hold = new CertHold(info);
      h.certHold = hold;
      h.certCallbacks = [callback];
      this.log.push({ browserSessionId: h.browserSessionId, kind: "certificate-held", ok: false, code: `${error} ${hostPort}`, generation: h.leaseGeneration, atMs: Date.now() });
      this.notify("browser:state", { browserSessionId: h.browserSessionId, ...this.state(h), certPending: info });
      h.onCertHold?.();
      void hold.settled.then((d) => {
        const cbs = h.certCallbacks.splice(0);
        if (d === "trust") this.trusts.add(h.workspace, info);
        for (const cb of cbs) cb(d === "trust");
        // A rejection must not be carried by a connection or a cached verdict: the next load asks again.
        if (d !== "trust") void electronSession.fromPartition(h.partition).closeAllConnections();
        if (h.certHold === hold) h.certHold = null;
        this.log.push({ browserSessionId: h.browserSessionId, kind: d === "trust" ? "certificate-trusted" : "certificate-rejected", ok: d === "trust", code: `${d} ${hostPort}`, generation: h.leaseGeneration, atMs: Date.now() });
        this.notify("browser:state", { browserSessionId: h.browserSessionId, ...this.state(h), certPending: null, certDecision: d });
      });
    });
    // IMP-EV-0087: the person's own input into the view (a real key, not
    // the agent's CDP input, which never reaches this hook while the host
    // dispatches it) takes control for the person at once; the agent's
    // next input is refused (`HUMAN_ACTIVE`) until control is returned.
    wc.on("before-input-event", (_e, input) => {
      if (this.agentInputInFlight > 0 || Date.now() < this.agentInputUntil || !isHumanInput(input.type)) return;
      void this.preempt(h);
    });
    // FIX-19: a mouse press or a scroll is the person acting as much as a
    // key is. Electron reports pointer input on `input-event` (the
    // `before-input-event` hook only carries the keyboard); the same guards
    // keep the host's own dispatched input out.
    wc.on("input-event", (_e: unknown, input: { type: string }) => {
      if (this.agentInputInFlight > 0 || Date.now() < this.agentInputUntil || !isHumanInput(input.type)) return;
      void this.preempt(h);
    });
    const s = electronSession.fromPartition(h.partition);
    if (this.hardenedSessions.has(s)) return;
    this.hardenedSessions.add(s);
    s.setPermissionRequestHandler((_wc, permission, cb, details) => {
      // IMP-EV-0089: a permission the page asks for is denied and named
      // on the action that provoked it (`PERMISSION_REQUIRED`), except the
      // minimal allow-list (PX-073).
      if (PERMISSIONS_ALLOWED.has(permission)) {
        cb(true);
        return;
      }
      for (const name of permissionNames(permission, details)) if (!h.permissionsAsked.includes(name)) h.permissionsAsked.push(name);
      cb(false);
    });
    s.setPermissionCheckHandler((_wc, permission) => PERMISSIONS_ALLOWED.has(permission));
    s.on("will-download", (e) => e.preventDefault());
    s.setDevicePermissionHandler(() => false);
    // What kind of request each is, so a refused document is told from a refused script.
    s.webRequest.onBeforeRequest({ urls: ["http://*/*", "https://*/*"] }, (details, cb) => {
      if (details.resourceType === "mainFrame" || details.resourceType === "subFrame") {
        try {
          const u = new URL(details.url);
          h.docRequests.push({ atMs: Date.now(), host: u.hostname, port: Number(u.port) || (u.protocol === "https:" ? 443 : 80), url: details.url, type: details.resourceType });
          if (h.docRequests.length > 100) h.docRequests.splice(0, h.docRequests.length - 100);
        } catch {
          // not recorded
        }
      }
      cb({});
    });
  }

  /** Debuggers whose event handler is installed (a re-attach must not add a second). */
  private readonly boundDebuggers = new WeakSet<Electron.Debugger>();
  /** Sessions whose handlers are installed. */
  private readonly hardenedSessions = new WeakSet<Electron.Session>();
  /** Agent CDP input being dispatched right now (the person's hook ignores it). */
  private agentInputInFlight = 0;
  /** IMP-EV-0085: sessions under an emergency stop, enforced by the host itself, independent of the Core's loop. It holds until a new session lease is acquired (FIX-19: what the panel says); the Core's own stop is the Core's. */
  private readonly stops = new StopRegistry();
  /** Agent input dispatched by this host in the last moments (the person's hook ignores what arrives inside it). */
  private agentInputUntil = 0;

  /**
   * IMP-EV-0087: the person acted in the view - control moves to them on the Core and here. The host's own fence holds at once; the
   * Core's record follows. A hand-over the Core did not take (a slow or briefly unavailable Core) is asked again, because the Core
   * answers a repeated hand-over to the holder with `changed: false`: the host and the Core must not stay apart until the person
   * happens to press a button.
   */
  private async preempt(h: HostedSession): Promise<void> {
    h.humanInputAt = Date.now();
    if (h.controller === "USER") return;
    h.controller = "USER";
    // Every attempt and the Core's answer to it is on the host's log (`browserLog`): when the host stands at USER and the Core's lease
    // did not move, the log says whether the Core was asked, what it answered, or that nothing came back.
    const note = (ok: boolean, code: string, generation: number): void => {
      this.log.push({ browserSessionId: h.browserSessionId, kind: "human-takeover", ok, code, generation, atMs: Date.now() });
    };
    for (const waitMs of [0, 250, 1_000, 3_000]) {
      if (waitMs > 0) await new Promise((r) => setTimeout(r, waitMs));
      // The person may have handed control back meanwhile; that hand-over is the Core's by then.
      if (h.controller !== "USER") return;
      const c = this.client();
      if (!c) {
        note(false, "no Core client", h.leaseGeneration);
        continue;
      }
      try {
        note(true, `asked the Core for USER (host at generation ${h.leaseGeneration})`, h.leaseGeneration);
        const r = await c.setBrowserControl(h.sessionId, h.browserSessionId, h.taskId, "USER");
        note(true, `Core answered ${r.controller} generation ${r.leaseGeneration} changed=${r.changed}`, Number(r.leaseGeneration));
        // An answer that does not say USER at a generation above zero is not the answer to this hand-over: the host does not take it for one.
        if (r.controller !== "USER" || r.leaseGeneration === 0n) throw new Error(`the Core's answer is not a hand-over to USER (controller "${r.controller}", generation ${r.leaseGeneration})`);
        h.leaseGeneration = Math.max(h.leaseGeneration, Number(r.leaseGeneration));
        this.notify("browser:state", { browserSessionId: h.browserSessionId, ...this.state(h), controller: "USER", leaseGeneration: h.leaseGeneration, preempted: true });
        return;
      } catch (e) {
        note(false, `refused: ${(e as Error).message.slice(0, 120)}`, h.leaseGeneration);
        console.error(`modbit-desktop: browser preemption: SetBrowserControl USER refused (${(e as Error).message}); the host's fence holds, asking again`);
      }
    }
  }

  /** IMP-EV-0085: halt every agent input this host would deliver for the session, at once, with the reason on record. */
  emergencyStop(sessionId: string, reason: string): void {
    this.stops.stop(sessionId, reason);
    this.log.push({ browserSessionId: sessionId, kind: "emergency-stop", ok: true, code: reason || "emergency stop", generation: 0, atMs: Date.now() });
    this.announceStop(sessionId);
  }

  /**
   * FIX-19: a session lease was acquired on the session (`SessionLeaseAcquired`
   * on the log). A new lease above the one the stop was raised under lifts the
   * host's fence, as the Browser panel tells the person it does; the views of
   * the session learn it at once. Whatever the Core still refuses stays refused.
   */
  sessionLeaseAcquired(sessionId: string, generation: number): void {
    if (!this.stops.leaseAcquired(sessionId, generation)) return;
    this.log.push({ browserSessionId: sessionId, kind: "emergency-stop-lifted", ok: true, code: `session lease ${generation}`, generation, atMs: Date.now() });
    this.announceStop(sessionId);
  }

  /** The views of `sessionId` learn that its stop was raised or lifted. */
  private announceStop(sessionId: string): void {
    for (const h of this.sessions.values()) if (h.sessionId === sessionId) this.notify("browser:state", { browserSessionId: h.browserSessionId, ...this.state(h) });
  }

  private bump(h: HostedSession): void {
    h.stateVersion += 1;
    this.notify("browser:state", { browserSessionId: h.browserSessionId, ...this.state(h) });
  }

  /** The observer's notice, folded and bounded, to the Core (observation only: nothing is acted on). */
  private sendNotice(h: HostedSession, n: Notice): void {
    const c = this.client();
    if (!c || !h.attached) return;
    void c.browserHostNotice(h.browserSessionId, n).catch(() => {});
    this.notify("browser:state", { browserSessionId: h.browserSessionId, ...this.state(h), observer: { changeSeq: n.change_seq, kind: n.kind } });
  }

  private async attach(h: HostedSession): Promise<void> {
    const c = this.client();
    if (!c) throw new Error("CORE_UNAVAILABLE: the local Core is restarting");
    c.onBrowserRequest = (r) => void this.handle(r);
    const a = await c.attachBrowserHost(h.browserSessionId, { hostKind: HOST_KIND, partition: h.partition, sandboxed: true, contextIsolated: true, nodeIntegration: false, taskId: h.taskId });
    h.leaseGeneration = Math.max(h.leaseGeneration, Number(a.leaseGeneration));
    h.attached = true;
  }

  /**
   * IMP-EV-0081: the view's process died — a crash, the OS. The session is
   * the Core's and this host's record of it stands (the same id, partition,
   * lease and controller); the view is loaded again at the page it was on,
   * the CDP bridge re-established, and the host attaches again to the same
   * session (the Core journals the attach). A request arriving meanwhile
   * answers `VIEW_RESTARTING`; the agent's next observation reads the
   * restarted page. The Core, its log and the task are untouched.
   */
  private async restartView(h: HostedSession, reason: string): Promise<void> {
    const wc = h.view.webContents;
    this.log.push({ browserSessionId: h.browserSessionId, kind: "view-gone", ok: false, code: reason, generation: h.leaseGeneration, atMs: Date.now() });
    this.notify("browser:state", { browserSessionId: h.browserSessionId, gone: reason });
    if (wc.isDestroyed() || reason === "clean-exit" || !this.sessions.has(h.browserSessionId)) return;
    h.restarting = true;
    h.attached = false;
    this.dropCdp(h);
    const url = wc.getURL();
    try {
      await wc.loadURL(/^https?:\/\//i.test(url) ? url : "about:blank");
    } catch {
      // the page may be unreachable now; the view is up at whatever loaded
    }
    // The person's emulation, and the agent's while its turn lasts, stand over the restarted page too.
    if (h.emulation) await this.ensureCdp(h).catch(() => {});
    try {
      await this.attach(h);
      this.bump(h);
      this.log.push({ browserSessionId: h.browserSessionId, kind: "view-restarted", ok: true, code: reason, generation: h.leaseGeneration, atMs: Date.now() });
      this.notify("browser:state", { browserSessionId: h.browserSessionId, ...this.state(h), restarted: reason, controller: h.controller, leaseGeneration: h.leaseGeneration });
    } catch (e) {
      this.log.push({ browserSessionId: h.browserSessionId, kind: "view-restarted", ok: false, code: (e as Error).message.slice(0, 80), generation: h.leaseGeneration, atMs: Date.now() });
      this.notify("browser:state", { browserSessionId: h.browserSessionId, error: (e as Error).message });
    } finally {
      h.restarting = false;
    }
  }

  /** After a Core restart every live view attaches again to its session (the same partition). */
  async reattachAll(): Promise<void> {
    for (const h of this.sessions.values()) {
      // The turn the agent set an emulation in went with the Core that ran it.
      void this.endTurnEmulation(h, "the Core restarted").catch(() => {});
      if (this.gone(h)) continue;
      h.attached = false;
      try {
        await this.attach(h);
      } catch (e) {
        this.notify("browser:state", { browserSessionId: h.browserSessionId, error: (e as Error).message });
      }
    }
  }

  /** The view's web contents are gone: destroyed, or reclaimed and closed. */
  private gone(h: HostedSession): boolean {
    const wc = h.view.webContents as WebContents | undefined;
    return wc === undefined || wc.isDestroyed();
  }

  private state(h: HostedSession): PageState {
    if (this.gone(h)) return { url: h.reclaimed?.url ?? "", title: "", ready: false, state_version: h.stateVersion };
    const wc = h.view.webContents;
    if (wc.isDestroyed()) return { url: h.reclaimed?.url ?? "", title: "", ready: false, state_version: h.stateVersion };
    return { url: wc.getURL(), title: wc.getTitle(), ready: !wc.isLoading(), state_version: h.stateVersion };
  }

  /** Place the view over the renderer's placeholder (the renderer reports the rectangle). */
  show(browserSessionId: string, bounds: { x: number; y: number; width: number; height: number }): boolean {
    const h = this.sessions.get(browserSessionId);
    const win = this.window();
    if (!h || !win) return false;
    if (h.reclaimed) {
      // The person opened a view that was reclaimed: it comes back, reloaded, and the panel says so.
      void this.revive(h).then(() => {
        this.show(browserSessionId, bounds);
        this.notify("browser:state", { browserSessionId, ...this.state(h), reset: h.pendingReset });
      });
      return true;
    }
    if (this.gone(h)) return false;
    h.lastUsedAt = this.touchSeq();
    if (!h.shown) {
      win.contentView.addChildView(h.view);
      h.shown = true;
    }
    const was = h.lastBounds;
    h.lastBounds = { x: Math.round(bounds.x), y: Math.round(bounds.y), width: Math.max(0, Math.round(bounds.width)), height: Math.max(0, Math.round(bounds.height)) };
    h.view.setBounds(h.lastBounds);
    // An emulated page is fitted to its place in the window: a new size is a new scale.
    if (h.emulation && !h.emulationRefit && (was.width !== h.lastBounds.width || was.height !== h.lastBounds.height)) {
      // One waiting refit is enough, it reads the size when it runs: a window dragged over a page that hangs must not put Reset behind a wait per step.
      h.emulationRefit = true;
      void this.inEmulationOrder(h, () => {
        h.emulationRefit = false;
        return this.paintEmulation(h);
      }).catch(() => {});
    }
    return true;
  }

  /** REQ-EV-0076: the app window is being replaced; the views it showed leave it (they are this process's) and are shown again on request. */
  windowReplaced(old: BrowserWindow): void {
    for (const h of this.sessions.values()) {
      if (!h.shown) continue;
      if (!old.isDestroyed()) old.contentView.removeChildView(h.view);
      h.shown = false;
    }
  }

  hide(browserSessionId: string): void {
    const h = this.sessions.get(browserSessionId);
    const win = this.window();
    if (!h || !win || !h.shown) return;
    win.contentView.removeChildView(h.view);
    h.shown = false;
    h.lastUsedAt = this.touchSeq();
    this.enforceHiddenCap();
  }

  /**
   * PX-073: hidden views are capped; the least recently used that is not
   * held by the person, not loading and not waiting on a certificate is
   * reclaimed (its process freed), and the session says it was reset the
   * next time it is used.
   */
  enforceHiddenCap(): void {
    const cap = hiddenCap();
    const hidden = [...this.sessions.values()].filter((h) => !h.shown && !h.reclaimed && !this.gone(h));
    let over = hidden.length - cap;
    if (over <= 0) return;
    const candidates = hidden.filter((h) => h.controller !== "USER" && !this.loadingPage(h) && !(h.certHold && !h.certHold.isSettled)).sort((a, b) => a.lastUsedAt - b.lastUsedAt);
    for (const h of candidates) {
      if (over <= 0) break;
      this.reclaim(h);
      over -= 1;
    }
    // What could not be reclaimed yet (a view still loading its first page) is looked at again: the cap is a promise, not a hope.
    if (over > 0 && this.capRetry === null) {
      this.capRetry = setTimeout(() => {
        this.capRetry = null;
        this.enforceHiddenCap();
      }, 250);
    }
  }
  private capRetry: ReturnType<typeof setTimeout> | null = null;
  private useCounter = 0;
  /** The next recency stamp: strictly increasing, so the least recently used view is never a tie. */
  private touchSeq(): number {
    this.useCounter += 1;
    return this.useCounter;
  }

  /** A real page is being loaded, its document arrived or not (a view idle on its blank start page is not "loading" for the cap, whatever the platform reports). */
  private loadingPage(h: HostedSession): boolean {
    const wc = h.view.webContents;
    return wc.isLoading() && (h.pageLoading || /^https?:/i.test(wc.getURL()));
  }

  private reclaim(h: HostedSession): void {
    const wc = h.view.webContents;
    const url = wc.getURL();
    h.reclaimed = { url: /^https?:\/\//i.test(url) ? url : "about:blank", atMs: Date.now() };
    this.dropCdp(h);
    wc.close();
    this.log.push({ browserSessionId: h.browserSessionId, kind: "view-reclaimed", ok: true, code: "least recently used", generation: h.leaseGeneration, atMs: Date.now() });
    this.notify("browser:state", { browserSessionId: h.browserSessionId, ...this.state(h), reclaimed: true });
  }

  /** Bring a reclaimed view back: a new view in the same partition at the URL it had; the loss is stated on the next request. */
  private async revive(h: HostedSession): Promise<void> {
    if (h.reviving) return h.reviving;
    if (!h.reclaimed) return;
    h.reviving = this.reviveNow(h).finally(() => {
      h.reviving = null;
    });
    return h.reviving;
  }

  private async reviveNow(h: HostedSession): Promise<void> {
    const was = h.reclaimed;
    if (!was) return;
    const view = this.makeView(h.partition, h.lastBounds);
    h.view = view;
    h.webContentsId = view.webContents.id;
    h.shown = false;
    h.reclaimed = null;
    h.cdpReady = false;
    h.lastUsedAt = this.touchSeq();
    this.harden(h);
    await view.webContents.loadURL("about:blank").catch(() => {});
    let loaded = "about:blank";
    if (/^https?:\/\//i.test(was.url) && checkUrlLiteral(this.policy.targetRules(), was.url).ok) {
      await view.webContents.loadURL(was.url).then(() => (loaded = was.url)).catch(() => {});
    }
    h.stateVersion += 1;
    h.pendingReset = `the view was reclaimed (least recently used of the hidden) and reloaded at ${loaded}; whatever was in the page's memory is gone`;
    this.log.push({ browserSessionId: h.browserSessionId, kind: "view-revived", ok: true, code: loaded, generation: h.leaseGeneration, atMs: Date.now() });
    await this.ensureCdp(h).catch(() => {});
  }

  /** What this host holds (for the renderer and the E2E). */
  describe(browserSessionId: string, taskId?: string): { browserSessionId: string; taskId: string; partition: string; attached: boolean; shown: boolean; url: string; title: string; stateVersion: number; leaseGeneration: number; controller: "AGENT" | "USER"; webContentsId: number; osProcessId: number; humanInputAt: number; stopped: string | null; reclaimed: boolean; certPending: CertInfo | null; siteAsk: SiteAsk | null; changeSeq: number; refusals: number; useSeq: number; emulation: Emulation | null } | null {
    const h = this.sessions.get(browserSessionId);
    if (!h) return null;
    // A task sees only the views it owns (PX-073).
    if (taskId !== undefined && h.taskId !== taskId) return null;
    const destroyed = this.gone(h);
    if (destroyed && !h.reclaimed) return null;
    const s = this.state(h);
    return { browserSessionId: h.browserSessionId, taskId: h.taskId, partition: h.partition, attached: h.attached, shown: h.shown, url: s.url, title: s.title, stateVersion: h.stateVersion, leaseGeneration: h.leaseGeneration, controller: h.controller, webContentsId: h.webContentsId, osProcessId: destroyed ? 0 : h.view.webContents.getOSProcessId(), humanInputAt: h.humanInputAt, stopped: this.stops.reason(h.sessionId), reclaimed: h.reclaimed !== null, certPending: h.certHold && !h.certHold.isSettled ? h.certHold.info : null, siteAsk: h.siteAsk, changeSeq: h.batcher.changeSeq, refusals: h.refusals.length, useSeq: h.lastUsedAt, emulation: h.emulation };
  }

  /** The views a task owns, and nobody else's (PX-073). */
  listViews(taskId: string): { browserSessionId: string; url: string; shown: boolean; reclaimed: boolean }[] {
    return [...this.sessions.values()]
      .filter((h) => h.taskId === taskId)
      .map((h) => ({ browserSessionId: h.browserSessionId, url: this.state(h).url, shown: h.shown, reclaimed: h.reclaimed !== null }));
  }

  /** Select a view for a task: only one it owns. */
  selectView(taskId: string, browserSessionId: string): ReturnType<BrowserHost["describe"]> {
    const h = this.sessions.get(browserSessionId);
    if (!h || h.taskId !== taskId) return null;
    h.lastUsedAt = this.touchSeq();
    return this.describe(browserSessionId, taskId);
  }

  /** The refusals the target policy made in a session (for the panel and the E2E). */
  refusals(browserSessionId: string): HostedSession["refusals"] {
    return this.sessions.get(browserSessionId)?.refusals.slice() ?? [];
  }

  // ---- the person's controls over certificates, data and policy ----

  certDecide(browserSessionId: string, id: string, decision: "trust" | "reject"): boolean {
    const h = this.sessions.get(browserSessionId);
    if (!h?.certHold || h.certHold.info.id !== id) return false;
    return h.certHold.decide(decision);
  }

  certTrusts(): Trust[] {
    return this.trusts.list();
  }

  certClear(): number {
    const n = this.trusts.clear();
    // Connections made under a trust are closed: the next handshake is verified again, and the
    // error reaches the hold (a kept-alive connection would carry on without asking).
    for (const h of this.sessions.values()) void electronSession.fromPartition(h.partition).closeAllConnections();
    return n;
  }

  /**
   * PX-073: sign out of every site a session visited - cookies, storage,
   * service workers, caches, saved authentication and resolved hosts of the
   * partition are wiped, and the session's own console and network record
   * with them. Downloads are never kept (the host refuses every one).
   */
  async clearData(browserSessionId?: string): Promise<{ cleared: string[] }> {
    const targets = browserSessionId ? [this.sessions.get(browserSessionId)].filter((h): h is HostedSession => h !== undefined) : [...this.sessions.values()];
    const cleared: string[] = [];
    for (const h of targets) {
      const s = electronSession.fromPartition(h.partition);
      await s.clearStorageData();
      await s.clearCache();
      await s.clearAuthCache();
      await s.clearHostResolverCache();
      await s.cookies.flushStore();
      s.flushStorageData();
      h.feedback.console.clear();
      h.feedback.network.clear();
      cleared.push(h.browserSessionId);
      this.log.push({ browserSessionId: h.browserSessionId, kind: "data-cleared", ok: true, code: "partition wiped", generation: h.leaseGeneration, atMs: Date.now() });
    }
    return { cleared };
  }

  // ---- device emulation (PX-073, CUC-G04) ----

  private inEmulationOrder<T>(h: HostedSession, fn: () => Promise<T>): Promise<T> {
    const next = h.emulationQueue.then(fn);
    h.emulationQueue = next.catch(() => {});
    return next;
  }

  private noteEmulation(h: HostedSession, kind: string, code: string, ok = true): void {
    this.log.push({ browserSessionId: h.browserSessionId, kind, ok, code, generation: h.leaseGeneration, atMs: Date.now() });
    this.notify("browser:state", { browserSessionId: h.browserSessionId, ...this.state(h), emulation: h.emulation });
  }

  /**
   * Put what `h.emulation` says over the page: the metrics, fitted to the view, or the view's own again. True once that is so. A page
   * that does not answer (hung, or held by a dialog) is waited for no longer than `EMULATION_TAKE_MS`, so nothing behind this in the
   * order - the person's Reset, the end of the turn - waits longer either.
   */
  private async paintEmulation(h: HostedSession): Promise<boolean> {
    const e = h.emulation;
    const sent = this.sendEmulation(h);
    const taken = await Promise.race([sent.then(() => true), sleep(EMULATION_TAKE_MS).then(() => false)]).catch((err: unknown) => {
      if (e) throw err;
      return false;
    });
    if (taken) return true;
    if (e) {
      // It is in the session, behind whatever the page is doing: a later change follows it there, and the last one asked for stands.
      e.pending = true;
      const settled = (): void => {
        delete e.pending;
        if (h.emulation === e) this.notify("browser:state", { browserSessionId: h.browserSessionId, ...this.state(h), emulation: e });
      };
      void sent.then(settled, () => {});
      return false;
    }
    // A dialog holds the page, not a fault: cutting the session would lose sight of the dialog while it is the person's to answer.
    // What was sent waits in the session and is taken as soon as the dialog closes.
    if (h.dialogOpen) return false;
    // A page that does not take it back otherwise is not waited for: the emulation lives in the DevTools session and goes with it. The
    // next session is attached at once, so a dialog, a console line or a request of the page is not missed in between.
    this.dropCdp(h);
    void this.ensureCdp(h).catch(() => {});
    return true;
  }

  /** Both commands go out together, in the order their changes were asked for: what the page ends at is the last of them. */
  private async sendEmulation(h: HostedSession): Promise<void> {
    if (!h.emulation) h.emulationScale = 1;
    if (this.gone(h)) return;
    if (!h.view.webContents.debugger.isAttached()) {
      // Nothing emulates without a DevTools session.
      if (!h.emulation) return;
      await this.ensureCdp(h);
      if (this.gone(h)) return;
    }
    // Read after any wait: what stands now is what is sent.
    const e = h.emulation;
    h.emulationScale = e ? fitScale(e, h.lastBounds) : 1;
    const own = { structural: true };
    await Promise.all(
      e
        ? [
            // `dontSetVisibleSize`: the view keeps its place in the window whatever size the page is told; the page is scaled into it.
            this.send(h, "Emulation.setDeviceMetricsOverride", { width: e.width, height: e.height, deviceScaleFactor: e.device_scale_factor, mobile: e.mobile, scale: h.emulationScale, screenWidth: e.width, screenHeight: e.height, dontSetVisibleSize: true }, own),
            this.send(h, "Emulation.setTouchEmulationEnabled", { enabled: e.mobile, maxTouchPoints: e.mobile ? 5 : 1 }, own),
          ]
        : [this.send(h, "Emulation.clearDeviceMetricsOverride", {}, own), this.send(h, "Emulation.setTouchEmulationEnabled", { enabled: false }, own)],
    );
  }

  /** The agent asks for a viewport, or for the view's own: refused over the person's, and once the turn it asked in is over. */
  private async emulate(h: HostedSession, asked: unknown, turn: number): Promise<unknown> {
    const device = asked === undefined || asked === null ? null : parseDevice(asked);
    if (device === null && asked !== undefined && asked !== null) return { kind: "error", code: "UNSUPPORTED", message: "the viewport is not one this host emulates (240 to 2560 CSS pixels a side, a pixel ratio of 1 to 3)" };
    return this.inEmulationOrder(h, async () => {
      if (h.emulationTurn !== turn) return { kind: "error", code: "UNSUPPORTED", message: "the turn this was asked in is over; nothing was changed" };
      const may = agentMayEmulate(h.emulation);
      if (!may.ok) return { kind: "error", code: may.code, message: may.message };
      const before = h.emulation;
      h.emulation = device ? { ...device, by: "AGENT" } : null;
      try {
        if (!(await this.paintEmulation(h)) && device) {
          // The agent is told no, so the viewport may not turn up later either.
          const blocked = h.dialogOpen;
          h.emulation = null;
          await this.paintEmulation(h);
          this.noteEmulation(h, "emulation-not-taken", `AGENT ${device.width}x${device.height}`, false);
          return blocked
            ? { kind: "error", code: "MODAL_BLOCKING", message: "the page opened a dialog before it took the viewport; nothing is emulated, and the dialog is the person's to answer" }
            : { kind: "error", code: "BROWSER_TIMEOUT", message: `the page did not take the viewport within ${EMULATION_TAKE_MS / 1000} s; nothing is emulated` };
        }
      } catch (e) {
        h.emulation = null;
        await this.paintEmulation(h);
        throw e;
      }
      this.noteEmulation(h, device ? "emulation-set" : "emulation-reverted", device ? `AGENT ${device.width}x${device.height}` : "the agent reset it");
      return { kind: "emulated", state: this.state(h), device, reverted: before !== null && device === null };
    });
  }

  /** The turn is over: the agent's emulation goes, the person's stays. True when one was dropped. */
  private async endTurnEmulation(h: HostedSession, why: string): Promise<boolean> {
    h.emulationTurn += 1;
    return this.inEmulationOrder(h, async () => {
      const left = afterTurn(h.emulation);
      if (left === h.emulation) return false;
      h.emulation = left;
      await this.paintEmulation(h);
      this.noteEmulation(h, "emulation-reverted", why);
      return true;
    });
  }

  /** The person sets a viewport (it replaces the agent's and is theirs from then on) or resets whichever stands. */
  async setEmulation(browserSessionId: string, asked: unknown): Promise<Emulation | null> {
    const h = this.sessions.get(browserSessionId);
    if (!h) throw new Error("NO_SUCH_SESSION: this host holds no view for the session");
    const device: Device | null = asked === null ? null : parseDevice(asked);
    if (asked !== null && device === null) throw new Error("BAD_ARGUMENT: device");
    return this.inEmulationOrder(h, async () => {
      h.emulation = device ? { ...device, by: "USER" } : null;
      await this.paintEmulation(h);
      this.noteEmulation(h, device ? "emulation-set" : "emulation-reverted", device ? `USER ${device.width}x${device.height}` : "the person reset it");
      return h.emulation;
    });
  }

  /** The boundary spec's raw rung (see the constructor): one method, through the funnel every command takes. */
  private async rawCdp(browserSessionId: string, method: string, params: Record<string, unknown>): Promise<{ ok: boolean; code?: string; message?: string; result?: unknown }> {
    const h = this.sessions.get(browserSessionId);
    if (!h || this.gone(h)) return { ok: false, code: "NO_SUCH_SESSION" };
    try {
      return { ok: true, result: await this.send(h, method, params) };
    } catch (e) {
      return { ok: false, code: e instanceof CdpDenied ? e.code : "CDP", message: (e as Error).message };
    }
  }

  getPolicy(): BrowserPolicy {
    return this.policy.get();
  }

  setPolicy(next: { allowTargets?: string[]; allowOrigins?: string[] }): BrowserPolicy {
    return this.policy.set(next);
  }

  /**
   * M7.6: the person takes or returns control. The Core moves the lease
   * (a new generation), and this host learns it before answering — so an
   * agent input already on its way, stamped with the old generation, is
   * fenced the moment it arrives. The view keeps running: taking control
   * blocks the agent's input, never the person's or the observation.
   */
  async setControl(browserSessionId: string, controller: "AGENT" | "USER"): Promise<{ controller: string; leaseGeneration: number; changed: boolean }> {
    const h = this.sessions.get(browserSessionId);
    if (!h) throw new Error("NO_SUCH_SESSION: this host holds no view for the session");
    const c = this.client();
    if (!c) throw new Error("CORE_UNAVAILABLE: the local Core is restarting");
    const r = await c.setBrowserControl(h.sessionId, h.browserSessionId, h.taskId, controller);
    h.leaseGeneration = Number(r.leaseGeneration);
    h.controller = r.controller === "USER" ? "USER" : "AGENT";
    this.notify("browser:state", { browserSessionId, ...this.state(h), controller: h.controller, leaseGeneration: h.leaseGeneration });
    return { controller: r.controller, leaseGeneration: Number(r.leaseGeneration), changed: r.changed };
  }

  /** The person's own input into the view (the same session): what a takeover is for. Used by the E2E to type as the person. */
  typeAsPerson(browserSessionId: string, text: string): boolean {
    const h = this.sessions.get(browserSessionId);
    if (!h || this.gone(h)) return false;
    for (const ch of text) h.view.webContents.sendInputEvent({ type: "char", keyCode: ch });
    return true;
  }

  async close(browserSessionId: string): Promise<void> {
    const h = this.sessions.get(browserSessionId);
    if (!h) return;
    this.hide(browserSessionId);
    const c = this.client();
    if (c && h.attached) await c.closeBrowserSession(h.sessionId, h.browserSessionId).catch(() => {});
    this.release(h);
  }

  private release(h: HostedSession): void {
    this.hide(h.browserSessionId);
    h.batcher.stop();
    h.proxy.close();
    if (!this.gone(h)) {
      try {
        if (h.view.webContents.debugger.isAttached()) h.view.webContents.debugger.detach();
      } catch {
        // already gone
      }
      h.view.webContents.close();
    }
    this.sessions.delete(h.browserSessionId);
  }

  closeAll(): void {
    for (const h of [...this.sessions.values()]) this.release(h);
  }

  /** One request from the Core: answered on the same connection, always. */
  private async handle(r: { requestId: string; browserSessionId?: { value: Uint8Array } | undefined; leaseGeneration: bigint; requestJson: string }): Promise<void> {
    const c = this.client();
    if (!c) return;
    const bsid = Buffer.from(r.browserSessionId?.value ?? new Uint8Array()).toString("hex");
    const h = this.sessions.get(bsid);
    let req: HostRequest;
    try {
      req = JSON.parse(r.requestJson) as HostRequest;
    } catch {
      await c.respondBrowserHost(r.requestId, { kind: "error", code: "MALFORMED", message: "request_json" }).catch(() => {});
      return;
    }
    // The Core reading the page on its own account (after a change notice) is not a request the agent made.
    const background = req.kind === "snapshot" && req.observer === true;
    const turn = h?.emulationTurn ?? 0;
    const answer = async (): Promise<unknown> => {
      // PX-073: the Core says the turn is over. Not an input: whoever holds control, whatever page the view is on and whether or not it was reclaimed, the agent's emulation goes.
      if (h && req.kind === "end_emulation") {
        const reverted = await this.endTurnEmulation(h, "the turn ended");
        return { kind: "emulated", state: this.state(h), device: null, reverted };
      }
      // Diagnostic: every request answered while a reset is pending is logged with its kind and origin,
      // so a failure dump shows which request received the reset note (or consumed it).
      if (h && h.pendingReset !== null) this.log.push({ browserSessionId: h.browserSessionId, kind: "request-while-reset-pending", ok: true, code: `${req.kind}${(req as { observer?: boolean }).observer === true ? ":observer" : ""}${background ? ":background" : ""}`, generation: h.leaseGeneration, atMs: Date.now() });
      if (!h || (this.gone(h) && !h.reclaimed)) return { kind: "error", code: "NO_SUCH_SESSION", message: `this host holds no view for ${bsid}` };
      // The Core reading a page it was told changed, after the view was reclaimed, is not use: the view stays reclaimed (and the Core reads again at the next notice).
      if (h.reclaimed && background) {
        this.log.push({ browserSessionId: h.browserSessionId, kind: "background-read-declined", ok: true, code: "view reclaimed", generation: h.leaseGeneration, atMs: Date.now() });
        return { kind: "error", code: "VIEW_RECLAIMED", message: "the view was reclaimed; the Core's own reading of the page does not bring it back" };
      }
      if (h.reclaimed && bringsBackReclaimed(req)) await this.revive(h);
      // A revive started by another request (the panel's show) may still be loading: its reset note is not set until it is done.
      if (h.reviving) await h.reviving;
      // Recency counts use, not observation: a read of the view's state, or the Core
      // reading a page on its own account, must not make an idle view look fresh (PX-073).
      if (req.kind !== "state" && !background) h.lastUsedAt = this.touchSeq();
      // IMP-EV-0083: the view answering is exactly the one attached — the
      // same web contents, alive; a page's title or URL never stands in for it.
      if (this.gone(h) || h.view.webContents.id !== h.webContentsId) return { kind: "error", code: "WINDOW_UNVERIFIABLE", message: `the session's view is not the web contents attached (${h.webContentsId})` };
      // IMP-EV-0081: the view is coming back from a dead process; nothing is read or done until it is.
      if (h.restarting) return { kind: "error", code: "VIEW_RESTARTING", message: "the view's process died and is being restarted; retry the observation" };
      // PX-073: a view that was reclaimed says so once, instead of letting the agent act on a page that is not the one it left.
      if (h.pendingReset && !background && req.kind !== "state" && req.kind !== "close") {
        const why = h.pendingReset;
        h.pendingReset = null;
        return { kind: "error", code: "VIEW_RESET", message: why };
      }
      if (req.kind === "navigate" || req.kind === "act" || req.kind === "scroll" || req.kind === "emulate") {
        const refused = this.agentInputRefusal(h, Number(r.leaseGeneration));
        if (refused) return refused;
      }
      // PX-073: every call looks at the page it would act on, not only the navigation that brought it there.
      if (PAGE_GATED.has(req.kind) || req.kind === "navigate") {
        const v = checkOrigin(this.policy.originRules(), this.policy.get().allowOrigins, h.view.webContents.getURL());
        if (!v.ok && (req.kind !== "navigate" || v.code === "FILE_ORIGIN")) {
          return { kind: "error", code: v.code, message: `${v.reason}${v.allowed.length > 0 ? `; allowed: ${v.allowed.join(", ")}` : ""}; nothing was done` };
        }
      }
      switch (req.kind) {
        case "navigate":
          return this.navigate(h, req.url);
        case "state":
          return { kind: "state", state: this.state(h) };
        case "snapshot":
          // IMP-EV-0089: a JavaScript dialog holds the renderer; no tree can
          // be read until the person answers it.
          if (h.dialogOpen) return { kind: "error", code: "MODAL_BLOCKING", message: "the page has a dialog open (alert, confirm or prompt); it is the person's to answer" };
          return this.snapshot(h, req.max_nodes);
        case "capture":
          return this.capture(h, req.clip, req.fit ?? null);
        case "act":
          return this.drivable(h, () => this.act(h, req.backend_dom_node_id, req.action, req.value ?? "", req.key ?? "", req.at ?? null, req.credential_handle ?? null, req.frame ?? null, () => this.agentInputRefusal(h, Number(r.leaseGeneration))));
        case "scroll":
          return this.scroll(h, req.backend_dom_node_id ?? null, req.frame ?? null, req.mode, req.dx ?? 0, req.dy ?? 0);
        case "console": {
          const read = h.feedback.console.read(req.since ?? 0, Math.min(Math.max(req.limit, 1), 200));
          return { kind: "console", entries: read.entries, next_seq: read.nextSeq, dropped: read.dropped };
        }
        case "network": {
          const read = h.feedback.network.read(req.since ?? 0, Math.min(Math.max(req.limit, 1), 300));
          const entries = req.failed_only ? read.entries.filter((e) => e.failed !== undefined || e.status >= 400) : read.entries;
          return { kind: "network", entries, next_seq: read.nextSeq, dropped: read.dropped };
        }
        case "activity":
          return { kind: "activity", inflight: h.feedback.inflight, quiet_ms: h.feedback.quietMs(), change_seq: h.batcher.changeSeq, loading: h.view.webContents.isLoading() };
        case "emulate":
          return this.emulate(h, req.device, turn);
        case "isolation":
          return this.isolation(h);
        case "close": {
          const state = this.state(h);
          this.release(h);
          return { kind: "state", state };
        }
        default:
          return { kind: "error", code: "UNSUPPORTED", message: (req as { kind: string }).kind };
      }
    };
    let response: unknown;
    try {
      response = await answer();
    } catch (e) {
      response = e instanceof CdpDenied ? { kind: "error", code: "CDP_DENIED", message: e.message } : { kind: "error", code: "CDP", message: (e as Error).message.slice(0, 500) };
    }
    const rr = response as { kind: string; code?: string; message?: string };
    if (!background) {
      this.log.push({ browserSessionId: bsid, kind: req.kind, ok: rr.kind !== "error", code: rr.code ?? "", generation: Number(r.leaseGeneration), atMs: Date.now(), ...(rr.kind === "error" && rr.message ? { detail: rr.message.slice(0, 200) } : {}) });
      if (this.log.length > 500) this.log.splice(0, this.log.length - 500);
      if (h && rr.kind !== "error") this.notify("browser:state", { browserSessionId: bsid, ...this.state(h), lastRequest: req.kind });
    }
    await c.respondBrowserHost(r.requestId, response).catch(() => {});
  }

  /** Why the agent's input stamped with `generation` may not run now, or null. Asked when the request arrives, and again right before anything is sent: the person may have acted while the action waited. */
  private agentInputRefusal(h: HostedSession, generation: number): Refusal | null {
    // IMP-EV-0085: under an emergency stop no input runs, whatever the Core's loop does.
    const stop = this.stops.reason(h.sessionId);
    if (stop !== null) return { kind: "error", code: "EMERGENCY_STOPPED", message: stop };
    // Agent input under the control lease (M7.6): the generation the Core
    // stamped must be the one this host holds, and the agent must hold control.
    const verdict = admitsAgentInput(generation, h.leaseGeneration, h.controller);
    if (!verdict.ok) return { kind: "error", code: verdict.code, message: verdict.code === "HUMAN_ACTIVE" ? `the person holds control (lease generation ${h.leaseGeneration}); agent input is blocked, observation is not` : `input stamped with lease generation ${generation} is fenced: the session is at ${h.leaseGeneration}` };
    // IMP-EV-0089: a modal dialog the page opened is the person's to answer.
    if (h.dialogOpen) return { kind: "error", code: "MODAL_BLOCKING", message: "the page has a dialog open (alert, confirm or prompt); it is the person's to answer" };
    return null;
  }

  private async navigate(h: HostedSession, url: string): Promise<unknown> {
    if (!/^https?:\/\/\S+$/i.test(url)) return { kind: "error", code: "NAVIGATION_BLOCKED", message: `${url} is not an http(s) URL` };
    const rules = this.policy.targetRules();
    // PX-120: the destination, before anything is sent - what the URL says, then what its name resolves to.
    const literal = checkUrlLiteral(rules, url);
    const refuse = (reason: string, cls: string): unknown => ({ kind: "error", code: "TARGET_NOT_ALLOWED", message: `${reason} (${cls}); nothing was loaded` });
    if (!literal.ok) {
      this.onDenied(h, { host: new URL(url).hostname, port: Number(new URL(url).port) || 0, url, class: literal.class, address: literal.address ?? "", reason: literal.reason, atMs: Date.now() });
      return refuse(literal.reason, describeClass(literal.class));
    }
    const u = new URL(url);
    const pinned = await h.proxy.pin(u.hostname, Number(u.port) || (u.protocol === "https:" ? 443 : 80));
    if (!pinned.ok && pinned.denial) return refuse(pinned.denial.reason, describeClass(pinned.denial.class));
    // PX-216: the destination policy has passed; now the origin must be one the person has decided, or the person is asked.
    const asked = this.siteGate(h, u.origin, url);
    if (asked !== null) return asked;
    const wc = h.view.webContents;
    const started = Date.now();
    h.docRequests.push({ atMs: started, host: u.hostname, port: Number(u.port) || (u.protocol === "https:" ? 443 : 80), url, type: "mainFrame" });
    // A certificate error holds the load for the person; the Core hears at once that it is waiting, not after its own deadline.
    const certWaiting = new Promise<"cert">((res) => {
      h.onCertHold = () => res("cert");
    });
    let failedLoad: { code: number; desc: string } | null = null;
    const onFail = (_e: unknown, code: number, desc: string, _url: string, isMain: boolean) => {
      if (isMain && code !== -3) failedLoad = { code, desc };
    };
    wc.on("did-fail-load", onFail);
    const loading = wc.loadURL(url).then(
      () => "loaded" as const,
      (e: Error) => e,
    );
    const first = await Promise.race([loading, certWaiting]);
    h.onCertHold = null;
    wc.removeListener("did-fail-load", onFail);
    if (first === "cert") {
      void loading.catch(() => {});
      const info = h.certHold?.info;
      return { kind: "error", code: "CERTIFICATE_PENDING", message: `the certificate of ${info?.hostPort ?? u.host} is not trusted (${info?.error ?? "certificate error"}); issuer ${info?.issuer ?? "?"}, subject ${info?.subject ?? "?"}, fingerprint ${info?.fingerprint ?? "?"}: the person decides in the Browser panel` };
    }
    // A hop of the navigation the proxy or a redirect check refused.
    const refused = this.mainFrameRefusal(h, started);
    if (refused) return refuse(`${refused.reason}; the page now shows the policy's refusal`, describeClass(refused.class));
    // A load aborted by another navigation of the same page (a held load the person just let through
    // finishing as this one started) is not a failure of this one: what the page settles on is the answer.
    if (first !== "loaded" && /\(-3\)/.test(first.message)) {
      const until = Date.now() + 8_000;
      while (wc.isLoading() && Date.now() < until) await sleep(50);
      if (!wc.isLoading() && wc.getURL().startsWith(u.origin)) return { kind: "state", state: this.state(h) };
    }
    if (first === "loaded") {
      const until = Date.now() + 4_000;
      while (wc.isLoading() && failedLoad === null && !(h.certHold && !h.certHold.isSettled) && Date.now() < until) await sleep(50);
    }
    if (first === "loaded" && h.certHold && !h.certHold.isSettled && h.certHold.atMs >= started) {
      const info = h.certHold.info;
      return { kind: "error", code: "CERTIFICATE_PENDING", message: `the certificate of ${info.hostPort} is not trusted (${info.error}); issuer ${info.issuer}, subject ${info.subject}, fingerprint ${info.fingerprint}: the person decides in the Browser panel` };
    }
    if (first === "loaded" && failedLoad !== null) {
      const f = failedLoad as { code: number; desc: string };
      if (f.code <= -200 && f.code > -300) return { kind: "error", code: "CERTIFICATE_REJECTED", message: `the certificate of ${u.host} was not accepted (${f.desc}); the person decides` };
      return { kind: "error", code: "NAVIGATION_FAILED", message: `${f.desc} (${f.code}) loading ${u.host}${f.code === -130 ? ` (the proxy: ${h.proxy.describe()})` : ""}` };
    }
    if (first !== "loaded") {
      // Chromium can fail the load with the certificate error (-2xx) in the same turn as, or just before, it raises
      // `certificate-error`: the hold that follows is still this navigation's, and the person still decides.
      if (/\(-2\d\d\)/.test(first.message)) {
        const until = Date.now() + 1_000;
        while (!(h.certHold && !h.certHold.isSettled) && Date.now() < until) await sleep(25);
      }
      if (h.certHold && !h.certHold.isSettled && h.certHold.atMs >= started) {
        const info = h.certHold.info;
        return { kind: "error", code: "CERTIFICATE_PENDING", message: `the certificate of ${info.hostPort} is not trusted (${info.error}); issuer ${info.issuer}, subject ${info.subject}, fingerprint ${info.fingerprint}: the person decides in the Browser panel` };
      }
      const rejected = h.certHold && h.certHold.isSettled ? "CERTIFICATE_REJECTED" : null;
      if (rejected) return { kind: "error", code: "CERTIFICATE_REJECTED", message: `the person did not trust the certificate (${first.message.slice(0, 120)})` };
      // A load that failed still leaves the page where it is: report it, do not guess.
      return { kind: "error", code: "NAVIGATION_FAILED", message: `${first.message.slice(0, 300)}${/ERR_PROXY_CONNECTION_FAILED/.test(first.message) ? ` (the proxy: ${h.proxy.describe()})` : ""}` };
    }
    return { kind: "state", state: this.state(h) };
  }

  /**
   * PX-216: whether the agent may navigate to this origin. Null = it may (decided Allow, an Allow once used up now, or named by the
   * person's own origin policy); otherwise the error the agent is given. An undecided origin raises the ask in the pane and is
   * refused with SITE_PENDING until the person answers; a denied one is refused again on every retry and never asks twice.
   */
  private siteGate(h: HostedSession, origin: string, url: string): { kind: "error"; code: string; message: string } | null {
    const now = Date.now();
    for (const [o, until] of h.siteOnce) if (until <= now) h.siteOnce.delete(o);
    const decided = this.sites.get(origin);
    if (decided?.decision === "deny") {
      this.log.push({ browserSessionId: h.browserSessionId, kind: "site-denied", ok: false, code: origin, generation: h.leaseGeneration, atMs: now });
      return { kind: "error", code: "SITE_DENIED", message: `the person denied ${origin}; the agent may not open it, and asking again changes nothing (the person can remove the entry in Settings); nothing was loaded` };
    }
    if (decided?.decision === "allow") return null;
    if (h.siteOnce.delete(origin)) {
      this.log.push({ browserSessionId: h.browserSessionId, kind: "site-allowed-once", ok: true, code: origin, generation: h.leaseGeneration, atMs: now });
      return null;
    }
    // An origin the person's own policy names is theirs already: the pattern list that limits where tools act.
    const named = this.policy.originRules().length > 0 && checkOrigin(this.policy.originRules(), this.policy.get().allowOrigins, url).ok;
    if (named) return null;
    if (!h.siteAsk || h.siteAsk.origin !== origin) {
      h.siteAsk = { id: `${h.browserSessionId.slice(0, 8)}-${now.toString(36)}`, origin, url, atMs: now };
      this.log.push({ browserSessionId: h.browserSessionId, kind: "site-asked", ok: false, code: origin, generation: h.leaseGeneration, atMs: now });
      this.notify("browser:state", { browserSessionId: h.browserSessionId, ...this.state(h), siteAsk: h.siteAsk });
    }
    return { kind: "error", code: "SITE_PENDING", message: `the person has not decided whether the agent may open ${origin}; the browser pane is asking them (Allow once, Always allow or Deny); try again after they answer; nothing was loaded` };
  }

  // ---- the person's decisions about sites (PX-216) ----

  /** The person answers the ask the pane shows. The decision belongs to the origin on the card; any other is refused. */
  siteDecide(browserSessionId: string, id: string, origin: string, decision: "allow_once" | "allow_always" | "deny"): boolean {
    const h = this.sessions.get(browserSessionId);
    const ask = h?.siteAsk;
    if (!h || !ask || ask.id !== id || ask.origin !== origin) return false;
    const now = Date.now();
    if (decision === "allow_once") h.siteOnce.set(ask.origin, now + ALLOW_ONCE_MS);
    else this.sites.set(ask.origin, decision === "allow_always" ? "allow" : "deny", now);
    h.siteAsk = null;
    this.log.push({ browserSessionId: h.browserSessionId, kind: `site-${decision.replace("_", "-")}`, ok: decision !== "deny", code: ask.origin, generation: h.leaseGeneration, atMs: now });
    this.notify("browser:state", { browserSessionId: h.browserSessionId, ...this.state(h), siteAsk: null, siteDecision: decision });
    return true;
  }

  siteList(): SiteEntry[] {
    return this.sites.list();
  }

  /** Forget a decision: the origin asks again. A grant for it that was already given once is withdrawn too. */
  siteRemove(origin: string): boolean {
    const removed = this.sites.remove(origin);
    for (const h of this.sessions.values()) h.siteOnce.delete(origin);
    return removed;
  }

  /** The funnel every DevTools-protocol command passes through (PX-073): the deny list is applied before anything is sent. */
  private async send(h: HostedSession, method: string, params: Record<string, unknown> = {}, opts: { sessionId?: string; structural?: boolean } = {}): Promise<any> {
    try {
      guardCdp(method, opts.structural === true);
    } catch (e) {
      this.log.push({ browserSessionId: h.browserSessionId, kind: "cdp-denied", ok: false, code: method, generation: h.leaseGeneration, atMs: Date.now() });
      throw e;
    }
    const d = h.view.webContents.debugger;
    return opts.sessionId ? d.sendCommand(method, params, opts.sessionId) : d.sendCommand(method, params);
  }

  /** Let go of the DevTools session with all that was known only through it: the next `ensureCdp` starts a new one. */
  private dropCdp(h: HostedSession): void {
    h.cdpEpoch += 1;
    h.cdpReady = false;
    h.cdpSetup = null;
    // Its closing would have been told to this session: nobody would clear it.
    h.dialogOpen = false;
    h.children.clear();
    h.frames.clear();
    try {
      const d = h.view.webContents.debugger;
      if (d.isAttached()) d.detach();
    } catch {
      // it went with the view or its process
    }
  }

  /** Attach the DevTools bridge (once) and enable what the host reads: events, the observer, out-of-process frames. */
  private async ensureCdp(h: HostedSession): Promise<void> {
    const wc = h.view.webContents;
    const d = wc.debugger;
    if (d.isAttached() && h.cdpReady) return h.cdpSetup ?? undefined;
    if (!d.isAttached()) {
      d.attach("1.3");
      if (!this.boundDebuggers.has(d)) {
        this.boundDebuggers.add(d);
        d.on("message", (_e, method, params, sessionId) => this.onCdpEvent(h, method, params as Record<string, unknown>, sessionId));
      }
    }
    h.cdpReady = true;
    const setup = this.enableCdp(h);
    h.cdpSetup = setup;
    await setup;
  }

  private async enableCdp(h: HostedSession): Promise<void> {
    const epoch = h.cdpEpoch;
    const ok = (p: Promise<unknown>) => p.catch(() => {});
    // IMP-EV-0089: a JavaScript dialog is a modal the agent cannot act
    // around; the host records it open and closed.
    await ok(this.send(h, "Page.enable"));
    await this.enableObservation(h);
    if (h.cdpEpoch !== epoch) return;
    await ok(this.send(h, "Target.setAutoAttach", { autoAttach: true, waitForDebuggerOnStart: false, flatten: true }, { structural: true }));
    if (h.cdpEpoch !== epoch) return;
    // An emulation lives in the DevTools session: a new one (a restarted or revived view) takes up what stands.
    if (h.emulation) await ok(this.paintEmulation(h));
  }

  /** The domains the host reads, and the observer script, on one DevTools session (the page's or a frame's). */
  private async enableObservation(h: HostedSession, sessionId?: string): Promise<void> {
    const opts = sessionId ? { sessionId } : {};
    const epoch = h.cdpEpoch;
    const step = async (method: string, params: Record<string, unknown> = {}): Promise<void> => {
      if (h.cdpEpoch === epoch) await this.send(h, method, params, opts).catch(() => {});
    };
    await step("DOM.enable");
    await step("Accessibility.enable");
    await step("Runtime.enable");
    await step("Log.enable");
    await step("Network.enable");
    await step("Runtime.addBinding", { name: OBSERVER_BINDING, executionContextName: OBSERVER_WORLD });
    await step("Page.addScriptToEvaluateOnNewDocument", { source: OBSERVER_SOURCE, worldName: OBSERVER_WORLD, runImmediately: true });
  }

  private onCdpEvent(h: HostedSession, method: string, params: Record<string, unknown>, sessionId?: string): void {
    if (method === "Page.javascriptDialogOpening" && !sessionId) {
      const p = params as { type?: unknown; message?: unknown } | undefined;
      h.dialogOpen = true;
      h.dialogSeen = { type: String(p?.type ?? "dialog"), message: String(p?.message ?? "").slice(0, 200) };
      this.log.push({ browserSessionId: h.browserSessionId, kind: "dialog", ok: true, code: String(p?.type ?? "open"), generation: h.leaseGeneration, atMs: Date.now() });
      return;
    }
    if (method === "Page.javascriptDialogClosed" && !sessionId) {
      h.dialogOpen = false;
      return;
    }
    if (method === "Runtime.bindingCalled") {
      const p = params as { name?: string; payload?: string };
      if (p.name !== OBSERVER_BINDING) return;
      try {
        const r = JSON.parse(String(p.payload)) as { kind?: string; added?: number; removed?: number; attributes?: number; text?: number; focus?: boolean; coalesced?: number };
        if (r.kind === "input") {
          h.inputsSeen.set(sessionId ?? "", (h.inputsSeen.get(sessionId ?? "") ?? 0) + 1);
          return;
        }
        h.batcher.report({ ...r, frame: sessionId ? (h.children.get(sessionId)?.targetId ?? null) : null });
      } catch {
        // a report the host cannot read is no notice
      }
      return;
    }
    if (method === "Target.attachedToTarget") {
      const p = params as { sessionId?: string; targetInfo?: { targetId: string; type: string; url: string; parentFrameId?: string } };
      if (!p.sessionId || !p.targetInfo) return;
      const info = p.targetInfo;
      if (info.type === "iframe" || info.type === "page") {
        h.children.set(p.sessionId, { targetId: info.targetId, type: info.type, url: info.url, ...(info.parentFrameId ? { parentFrameId: info.parentFrameId } : {}) });
        void this.enableObservation(h, p.sessionId).then(() => this.send(h, "Target.setAutoAttach", { autoAttach: true, waitForDebuggerOnStart: false, flatten: true }, { sessionId: p.sessionId!, structural: true })).catch(() => {});
      }
      return;
    }
    if (method === "Target.detachedFromTarget") {
      const p = params as { sessionId?: string };
      if (p.sessionId) h.children.delete(p.sessionId);
      return;
    }
    if (method === "Target.targetInfoChanged") {
      const p = params as { targetInfo?: { targetId: string; url: string } };
      for (const c of h.children.values()) if (c.targetId === p.targetInfo?.targetId) c.url = p.targetInfo.url;
      return;
    }
    h.feedback.ingest(method, params, sessionId);
  }

  private async snapshot(h: HostedSession, maxNodes: number): Promise<unknown> {
    await this.ensureCdp(h);
    const limit = Math.max(1, Math.min(maxNodes || 400, 400));
    const changeSeq = h.batcher.changeSeq;
    // The frames: the page's own (same-process frames included) and the
    // out-of-process ones the DevTools session auto-attached.
    const tree = (await this.send(h, "Page.getFrameTree")) as { frameTree: FrameTree };
    const topFrame = tree.frameTree.frame;
    const sameProcess: { frame: FrameTree["frame"]; parentId?: string }[] = [];
    const walk = (t: FrameTree, parentId?: string) => {
      if (parentId !== undefined) sameProcess.push({ frame: t.frame, parentId });
      for (const c of t.childFrames ?? []) walk(c, t.frame.id);
    };
    walk(tree.frameTree);
    const doc = (await this.send(h, "DOM.getDocument", { depth: -1, pierce: true }).catch(() => null)) as { root: DomNode } | null;
    const topDom: DomIndex = doc ? indexDom(doc.root, topFrame.id) : { byBackend: new Map(), owners: new Map(), walked: 0 };
    const topAx = (await this.send(h, "Accessibility.getFullAXTree")) as { nodes: AxNode[] };
    const top = mergeAx(topAx.nodes, { prefix: "", limit, dom: topDom });
    const nodes: RawNode[] = [...top.nodes];
    const frames: { key: string; origin: string; url: string; name: string; parent: string | null; oopif: boolean }[] = [];
    const recs = new Map<string, FrameRec>();
    const axByBackend = (list: RawNode[]) => new Map(list.filter((n) => n.backend_dom_node_id !== null).map((n) => [n.backend_dom_node_id as number, n.id]));
    const topByBackend = axByBackend(top.nodes);
    // The element that holds each frame, in whatever document read here it is in.
    const owners = new Map(topDom.owners);
    const frameRoots = new Map<string, { rootId: string | null; byBackend: Map<number, string>; key: string | undefined; sessionId?: string }>();
    frameRoots.set(topFrame.id, { rootId: top.rootId, byBackend: topByBackend, key: undefined });
    let truncated = top.truncated;
    let n = 0;
    const frameLimit = Math.min(100, Math.max(20, Math.floor(limit / 2)));
    const originOf = (u: string): string => {
      try {
        const x = new URL(u);
        return x.protocol === "http:" || x.protocol === "https:" ? x.origin.toLowerCase() : "";
      } catch {
        return "";
      }
    };
    // Same-process child frames, in the order the page lists them.
    for (const { frame, parentId } of sameProcess) {
      if (n >= 8) break;
      n += 1;
      const key = `f${n}`;
      const parentRoot = frameRoots.get(parentId ?? topFrame.id);
      const owner = topDom.owners.get(frame.id);
      let ax: { nodes: AxNode[] };
      try {
        ax = (await this.send(h, "Accessibility.getFullAXTree", { frameId: frame.id })) as { nodes: AxNode[] };
      } catch {
        continue;
      }
      const rootParent = (owner && parentRoot?.byBackend.get(owner.ownerBackendId)) ?? parentRoot?.rootId ?? null;
      const origin = frame.securityOrigin && frame.securityOrigin !== "://" ? frame.securityOrigin.toLowerCase() : originOf(frame.url);
      const merged = mergeAx(ax.nodes, { prefix: `${key}:`, frame: key, limit: frameLimit, dom: topDom, rootParent, rootRole: "iframe", rootName: frame.name || origin || frame.url });
      nodes.push(...merged.nodes);
      truncated ||= merged.truncated;
      frameRoots.set(frame.id, { rootId: merged.rootId, byBackend: axByBackend(merged.nodes), key });
      frames.push({ key, origin, url: frame.url, name: frame.name ?? "", parent: parentRoot?.key ?? null, oopif: false });
      recs.set(key, { key, frameId: frame.id, ...(parentRoot?.key ? { parentKey: parentRoot.key } : {}), ...(owner ? { ownerBackendId: owner.ownerBackendId } : {}), origin });
    }
    // Out-of-process frames: each its own DevTools session.
    for (const [sid, child] of h.children) {
      if (n >= 8) break;
      if (child.type !== "iframe") continue;
      n += 1;
      const key = `f${n}`;
      try {
        const [axr, ft, cdoc] = await Promise.all([
          this.send(h, "Accessibility.getFullAXTree", {}, { sessionId: sid }) as Promise<{ nodes: AxNode[] }>,
          this.send(h, "Page.getFrameTree", {}, { sessionId: sid }) as Promise<{ frameTree: FrameTree }>,
          this.send(h, "DOM.getDocument", { depth: -1, pierce: true }, { sessionId: sid }).catch(() => null) as Promise<{ root: DomNode } | null>,
        ]);
        const frame = ft.frameTree.frame;
        const dom = cdoc ? indexDom(cdoc.root, frame.id) : { byBackend: new Map(), owners: new Map(), walked: 0 };
        for (const [id, o] of dom.owners) owners.set(id, o);
        // A frame's session is attached through its parent's, so the parent was read before it.
        const owner = owners.get(child.targetId) ?? owners.get(frame.id);
        const holder = owner && frameRoots.get(owner.inFrameId);
        const parentRoot = holder ?? frameRoots.get(child.parentFrameId ?? topFrame.id) ?? frameRoots.get(topFrame.id);
        const rootParent = (owner && parentRoot?.byBackend.get(owner.ownerBackendId)) ?? parentRoot?.rootId ?? null;
        const origin = originOf(frame.url) || originOf(child.url);
        const merged = mergeAx(axr.nodes, { prefix: `${key}:`, frame: key, limit: frameLimit, dom, rootParent, rootRole: "iframe", rootName: frame.name || origin || frame.url });
        nodes.push(...merged.nodes);
        truncated ||= merged.truncated;
        frameRoots.set(frame.id, { rootId: merged.rootId, byBackend: axByBackend(merged.nodes), key, sessionId: sid });
        frames.push({ key, origin, url: frame.url || child.url, name: frame.name ?? "", parent: parentRoot?.key ?? null, oopif: true });
        recs.set(key, { key, frameId: frame.id, sessionId: sid, ...(parentRoot?.key ? { parentKey: parentRoot.key } : {}), ...(owner && holder ? { ownerBackendId: owner.ownerBackendId } : {}), origin });
      } catch {
        // a frame that went away while it was read is not on the page now
      }
    }
    h.frames = recs;
    // The layout box of what can be acted on (bounded: the first 80
    // actionable nodes of the page's own frame), in CSS pixels of the view.
    const actionable = new Set(["button", "link", "textbox", "searchbox", "combobox", "checkbox", "radio", "slider", "spinbutton", "listbox", "menuitem", "tab", "option", "switch", "canvas", "image", "img", "figure", "graphics-document"]);
    const targets = top.nodes.filter((x) => x.backend_dom_node_id !== null && actionable.has(x.role.toLowerCase())).slice(0, 80);
    for (let i = 0; i < targets.length; i += 20) {
      await Promise.all(
        targets.slice(i, i + 20).map(async (t) => {
          try {
            const bm = (await this.send(h, "DOM.getBoxModel", { backendNodeId: t.backend_dom_node_id })) as { model: { border: number[] } };
            const q = bm.model.border;
            const xs = [q[0]!, q[2]!, q[4]!, q[6]!];
            const ys = [q[1]!, q[3]!, q[5]!, q[7]!];
            const x = Math.min(...xs);
            const y = Math.min(...ys);
            t.bounds = { x: Math.max(0, Math.round(x)), y: Math.max(0, Math.round(y)), width: Math.max(0, Math.round(Math.max(...xs) - x)), height: Math.max(0, Math.round(Math.max(...ys) - y)) };
          } catch {
            // no box (detached or hidden): the entity stays, unlocated
          }
        }),
      );
    }
    return { kind: "snapshot", state: this.state(h), nodes, truncated, frames: frames.map((f) => ({ key: f.key, origin: f.origin, url: f.url, name: f.name, parent: f.parent, oopif: f.oopif })), change_seq: changeSeq };
  }

  /** Whether the page's process still answers (a crash is found by asking, not by the platform's timing of its event). */
  private async alive(h: HostedSession): Promise<boolean> {
    try {
      const probe = this.send(h, "Runtime.evaluate", { expression: "1", returnByValue: true });
      const r = await Promise.race([probe, sleep(2_000).then(() => null)]);
      return r !== null;
    } catch {
      return false;
    }
  }

  /** Run `fn` with the view in the window (beside it, out of sight) when it is not shown. */
  private async parked<T>(h: HostedSession, fn: () => Promise<T>): Promise<T> {
    const win = this.window();
    if (h.shown || !win) return fn();
    const width = win.getContentSize()[0] ?? 1024;
    win.contentView.addChildView(h.view);
    try {
      h.view.setBounds({ ...h.lastBounds, x: width + 64 });
      return await fn();
    } finally {
      this.unpark(h, win);
    }
  }

  /** The view leaves the window again, unless the person opened it meanwhile: then it is theirs, where `show` put it. */
  private unpark(h: HostedSession, win: BrowserWindow): void {
    if (!h.shown && !win.isDestroyed()) win.contentView.removeChildView(h.view);
  }

  /**
   * Run an agent's action on a page that can take input. Chromium drops a click or a key meant for a page it considers hidden - in a view
   * nobody has open, or in a window that is minimised or covered - and it routes a click by the last frame drawn. So for the action the view
   * is in the window (beside it when it is not shown) and kept awake; `drawn` then waits for the frame.
   */
  private async drivable<T>(h: HostedSession, fn: () => Promise<T>): Promise<T> {
    const wc = h.view.webContents;
    h.awake += 1;
    wc.setBackgroundThrottling(false);
    try {
      return await this.parked(h, fn);
    } finally {
      h.awake -= 1;
      if (h.awake === 0 && !wc.isDestroyed()) wc.setBackgroundThrottling(true);
    }
  }

  /** Whether the page drew within the bound: one frame, asked for in the host's own world, where the page's script cannot answer for it. */
  private async drawn(h: HostedSession, frameSession?: string): Promise<boolean> {
    // A frame in another process draws on its own, and a click is routed to it only once it has.
    if (frameSession && !(await this.drawnIn(h))) return false;
    return this.drawnIn(h, frameSession);
  }

  private async drawnIn(h: HostedSession, sessionId?: string): Promise<boolean> {
    const opts = sessionId ? { sessionId } : {};
    const asked = (async () => {
      const contextId = await this.ownWorld(h, sessionId);
      const ask = async (expression: string) => ((await this.send(h, "Runtime.evaluate", { contextId, expression, awaitPromise: true, returnByValue: true }, opts)) as { result: { value?: unknown } }).result.value === true;
      // The second question is answered once the frame's work is done. A timer would not do: none runs in a document whose scripts are off.
      return (await ask("new Promise((done) => requestAnimationFrame(() => done(true)))")) && (await ask("true"));
    })();
    return (await within(asked, FRAME_WAIT_MS)) === true;
  }

  /** The host's own world in a frame (a session's own frame when none is named), which no script of the page reaches. */
  private async ownWorld(h: HostedSession, sessionId?: string, frameId?: string): Promise<number> {
    const opts = sessionId ? { sessionId } : {};
    const id = frameId ?? ((await this.send(h, "Page.getFrameTree", {}, opts)) as { frameTree: FrameTree }).frameTree.frame.id;
    return ((await this.send(h, "Page.createIsolatedWorld", { frameId: id, worldName: OBSERVER_WORLD }, opts)) as { executionContextId: number }).executionContextId;
  }

  /** Ask an element something in the host's own world: the page's script cannot answer for it. */
  private async inOwnWorld<T>(h: HostedSession, backendNodeId: number, rec: FrameRec | undefined, fn: string, args: unknown[] = []): Promise<T | undefined> {
    const opts = rec?.sessionId ? { sessionId: rec.sessionId } : {};
    const executionContextId = await this.ownWorld(h, rec?.sessionId, rec?.frameId);
    const node = (await this.send(h, "DOM.resolveNode", { backendNodeId, executionContextId }, opts)) as { object: { objectId: string } };
    const r = (await this.send(h, "Runtime.callFunctionOn", { objectId: node.object.objectId, functionDeclaration: fn, arguments: args.map((value) => ({ value })), returnByValue: true }, opts)) as { result: { value?: T }; exceptionDetails?: unknown };
    return r.exceptionDetails ? undefined : r.result.value;
  }

  /** How many trusted events of `type` the document of a host's world has had, by the engine's own count (see `AT_POINT`). */
  private async trustedEvents(h: HostedSession, contextId: number, type: string, sessionId?: string): Promise<number> {
    const r = (await this.send(h, "Runtime.evaluate", { contextId, expression: `performance.eventCounts.get("${type}") ?? 0`, returnByValue: true }, sessionId ? { sessionId } : {})) as { result: { value: number } };
    return r.result.value;
  }

  private async capture(h: HostedSession, clip: Clip | null, fit: [number, number] | null): Promise<unknown> {
    // A view hidden with the panel is off the window, and off the window
    // Chromium composites no frame on Linux and Windows: neither CDP's
    // `Page.captureScreenshot` nor `capturePage` ever answers (hosted CI).
    // For the capture the view is parked back in the window — first beside
    // it (out of sight, same layout), and only if that yields no frame
    // either, in place for the instant the capture takes — then hidden
    // again. The image is normalized to CSS pixels (the clip's size, or
    // the view's) so a HiDPI display does not double it, then scaled down
    // to fit the budget; a capture that takes too long is an error the
    // Core hears, never a request left unanswered.
    const wc = h.view.webContents;
    // What the caller asked for, in CSS pixels of the page; an emulated page is painted at a scale, at the view's top left corner.
    const css = clip ? { x: Math.round(clip.x), y: Math.round(clip.y), width: Math.max(1, Math.round(clip.width)), height: Math.max(1, Math.round(clip.height)) } : h.emulation ? { x: 0, y: 0, width: h.emulation.width, height: h.emulation.height } : undefined;
    const k = h.emulationScale;
    const rect = css && { x: Math.round(css.x * k), y: Math.round(css.y * k), width: Math.max(1, Math.round(css.width * k)), height: Math.max(1, Math.round(css.height * k)) };
    const attempt = async (): Promise<Electron.NativeImage> => {
      const timeout = new Promise<never>((_, reject) => setTimeout(() => reject(new Error("CAPTURE_TIMEOUT")), 7_000));
      return Promise.race([wc.capturePage(rect, { stayHidden: true, stayAwake: true }), timeout]);
    };
    const win = this.window();
    let image: Electron.NativeImage | null = null;
    let code = "CAPTURE_FAILED";
    let message = "";
    try {
      if (h.shown || !win) {
        image = await attempt();
      } else {
        const width = win.getContentSize()[0] ?? 1024;
        win.contentView.addChildView(h.view);
        try {
          h.view.setBounds({ ...h.lastBounds, x: width + 64 });
          try {
            image = await attempt();
          } catch (e) {
            if ((e as Error).message !== "CAPTURE_TIMEOUT") throw e;
            h.view.setBounds(h.lastBounds);
            image = await attempt();
          }
        } finally {
          this.unpark(h, win);
        }
      }
    } catch (e) {
      code = (e as Error).message === "CAPTURE_TIMEOUT" ? "CAPTURE_TIMEOUT" : "CAPTURE_FAILED";
      message = (e as Error).message.slice(0, 300);
    }
    if (!image) return { kind: "error", code, message };
    if (image.isEmpty()) return { kind: "error", code: "CAPTURE_EMPTY", message: "the page produced no frame" };
    // The size in CSS pixels: the clip's, or the view's own.
    const want = css ? { width: css.width, height: css.height } : { width: Math.max(1, h.lastBounds.width), height: Math.max(1, h.lastBounds.height) };
    let size = image.getSize();
    if (size.width !== want.width || size.height !== want.height) image = image.resize({ width: want.width, height: want.height });
    size = image.getSize();
    if (fit && (size.width > fit[0] || size.height > fit[1])) {
      const k = Math.min(fit[0] / size.width, fit[1] / size.height);
      image = image.resize({ width: Math.max(1, Math.floor(size.width * k)), height: Math.max(1, Math.floor(size.height * k)) });
      size = image.getSize();
    }
    return { kind: "capture", state: this.state(h), png_base64: image.toPNG().toString("base64"), clip, width: size.width, height: size.height };
  }

  /** The DevTools session and frame record an action on `frameKey` goes through. */
  private frameCtx(h: HostedSession, frameKey: string | null): { sessionId?: string; rec?: FrameRec } {
    if (!frameKey) return {};
    const rec = h.frames.get(frameKey);
    if (!rec) return {};
    return { ...(rec.sessionId ? { sessionId: rec.sessionId } : {}), rec };
  }

  /**
   * From a point in a frame's viewport up to the page's, every document above the frame asked on the way: the point in the page, or why the
   * frame cannot be pressed there. A step that cannot be made is a refusal: a point of one document means nothing in another.
   */
  private async frameRoute(h: HostedSession, rec: FrameRec, atX: number, atY: number): Promise<{ x: number; y: number } | Refusal> {
    const lost = (why: string): Refusal => ({ kind: "error", code: "FRAME_NOT_ACTIONABLE", message: `the element's place in the page cannot be told: ${why}; nothing was pressed` });
    let at = { x: atX, y: atY };
    let cur = rec;
    for (let depth = 0; depth < 8; depth++) {
      const parent = cur.parentKey ? h.frames.get(cur.parentKey) : undefined;
      if (cur.ownerBackendId === undefined || (cur.parentKey && !parent)) return lost("a document that holds its frame was not read");
      const box = (await this.send(h, "DOM.getBoxModel", { backendNodeId: cur.ownerBackendId }, parent?.sessionId ? { sessionId: parent.sessionId } : {})) as { model: { border: number[] } };
      const [x0, y0, x1, y1, , , x3, y3] = box.model.border as [number, number, number, number, number, number, number, number];
      if (Math.abs(y1 - y0) > 0.5 || Math.abs(x3 - x0) > 0.5 || x1 <= x0 || y3 <= y0) return lost("its frame is turned, skewed or mirrored");
      const up = await this.inOwnWorld<{ x: number; y: number; over: string | null }>(h, cur.ownerBackendId, parent, FRAME_POINT, [at.x, at.y]);
      if (!up) return lost("a document that holds its frame did not answer");
      if (up.over !== null) return { kind: "error", code: "TARGET_OCCLUDED", message: `${up.over} is at the click point, over the frame the element is in` };
      at = { x: up.x, y: up.y };
      if (!parent) return at;
      cur = parent;
    }
    return lost("it is too many frames deep");
  }

  /**
   * PX-121: scroll an element into view, the page, or the nearest scrollable
   * container of an element - by script in the element's own frame, never by
   * input the person's hook would mistake for theirs - and report where it
   * is now. Lazy content gets a short quiet period to load.
   */
  private async scroll(h: HostedSession, backendNodeId: number | null, frameKey: string | null, mode: string, dx: number, dy: number): Promise<unknown> {
    await this.ensureCdp(h);
    const { sessionId } = this.frameCtx(h, frameKey);
    const opts = sessionId ? { sessionId } : {};
    const goneBefore = h.goneCount;
    let objectId: string;
    try {
      if (backendNodeId !== null) {
        const r = (await this.send(h, "DOM.resolveNode", { backendNodeId }, opts)) as { object: { objectId: string } };
        objectId = r.object.objectId;
      } else {
        const r = (await this.send(h, "Runtime.evaluate", { expression: "document.documentElement" })) as { result: { objectId: string } };
        objectId = r.result.objectId;
      }
    } catch (e) {
      return { kind: "error", code: "TARGET_GONE", message: `the element is no longer in the document (${(e as Error).message.slice(0, 120)})` };
    }
    const clampedX = Math.max(-5000, Math.min(5000, Math.round(dx)));
    const clampedY = Math.max(-5000, Math.min(5000, Math.round(dy)));
    let value: { x: number; y: number; maxX: number; maxY: number; moved: boolean; container: string } | undefined;
    try {
      const r = (await this.send(h, "Runtime.callFunctionOn", { objectId, functionDeclaration: SCROLL_FN, arguments: [{ value: mode }, { value: clampedX }, { value: clampedY }], returnByValue: true }, opts)) as { result: { value?: typeof value }; exceptionDetails?: { text?: string } };
      if (r.exceptionDetails) return { kind: "error", code: "SCROLL_NOT_POSSIBLE", message: `the element cannot be scrolled (${r.exceptionDetails.text ?? "script error"})` };
      value = r.result.value;
    } catch (e) {
      if (h.goneCount !== goneBefore || h.view.webContents.isCrashed()) return { kind: "error", code: "OUTCOME_UNKNOWN", message: "the page's process failed during the scroll" };
      throw e;
    }
    if (!value) return { kind: "error", code: "SCROLL_NOT_POSSIBLE", message: "the scroll reported nothing" };
    // Lazy content: a short quiet period for what the scroll triggers.
    await sleep(250);
    if (h.goneCount !== goneBefore || h.view.webContents.isCrashed()) return { kind: "error", code: "OUTCOME_UNKNOWN", message: "the page's process failed during the scroll" };
    return { kind: "scrolled", state: this.state(h), x: value.x, y: value.y, max_x: value.maxX, max_y: value.maxY, moved: value.moved, container: value.container };
  }

  /**
   * M7.4: act on the DOM node the compiler resolved, as a person would — a
   * real click at the element's box, text insertion after a focus, real key
   * events — then wait for the page to settle (a navigation it started, or
   * a short quiet period) and report the state. The node id is the one the
   * Core resolved at the current version; a node that is gone is an error,
   * never a click elsewhere.
   */
  private async act(h: HostedSession, backendNodeId: number, action: string, value: string, key: string, at: [number, number] | null, credentialHandle: string | null, frameKey: string | null, refusedNow: () => Refusal | null): Promise<unknown> {
    const wc = h.view.webContents;
    await this.ensureCdp(h);
    const { sessionId, rec } = this.frameCtx(h, frameKey);
    if (frameKey && !rec) return { kind: "error", code: "TARGET_STALE", message: `frame ${frameKey} is not part of the page last read` };
    const sopts = sessionId ? { sessionId } : {};
    await this.send(h, "DOM.enable", {}, sopts).catch(() => {});
    let objectId: string;
    try {
      const r = (await this.send(h, "DOM.resolveNode", { backendNodeId }, sopts)) as { object: { objectId: string } };
      objectId = r.object.objectId;
    } catch (e) {
      return { kind: "error", code: "TARGET_GONE", message: `the element is no longer in the document (${(e as Error).message.slice(0, 120)})` };
    }
    const versionBefore = h.stateVersion;
    const goneBefore = h.goneCount;
    const started = Date.now();
    h.permissionsAsked.length = 0;
    h.dialogSeen = null;
    const call = async (fn: string, args: unknown[] = []) => (await this.send(h, "Runtime.callFunctionOn", { objectId, functionDeclaration: fn, arguments: args.map((a) => ({ value: a })), returnByValue: true }, sopts)) as { result: { value?: unknown }; exceptionDetails?: { text?: string } };
    // A navigation the action starts is watched from before the action is
    // dispatched: a local page can start and finish its load between the
    // click and a listener attached afterwards, and a settle that then
    // waits for a load already done outlives the Core's deadline (hosted
    // Windows: the approved sign-in never answered, the outcome unknown).
    let navStarted = false;
    let navDone = false;
    let onNavDone: (() => void) | null = null;
    const onStart = () => {
      navStarted = true;
    };
    const onDone = () => {
      navDone = true;
      onNavDone?.();
    };
    wc.on("did-start-navigation", onStart);
    wc.on("did-finish-load", onDone);
    wc.on("did-fail-load", onDone);
    const settle = async (): Promise<boolean> => {
      // A navigation the action started settles at its load (bounded well
      // under the Core's deadline); otherwise the page gets a short quiet
      // period for its own updates.
      const t0 = Date.now();
      while (!navStarted && Date.now() - t0 < 400) await sleep(25);
      if (navStarted) {
        if (!navDone) await Promise.race([new Promise<void>((r) => (onNavDone = r)), sleep(8_000)]);
      } else {
        await sleep(250);
      }
      return navStarted || h.stateVersion !== versionBefore;
    };
    const st: Dispatch = { dispatched: false, refusedNow };
    const seen = () => h.inputsSeen.get(sessionId ?? "") ?? 0;
    const seenBefore = seen();
    try {
      const out = await this.perform(h, call, action, value, key, at, credentialHandle, backendNodeId, settle, sessionId, rec, st);
      // IMP-EV-0081 / PX-121: the page's process died while the input was in
      // flight - whatever came back, nobody knows what the input did.
      if (st.dispatched && (h.goneCount !== goneBefore || wc.isCrashed() || !(await this.alive(h)))) return { kind: "error", code: "OUTCOME_UNKNOWN", message: `the page's process failed during the ${action}; the input may have been delivered` };
      // PX-120: the action led the page to a destination the policy refuses.
      const refused = this.mainFrameRefusal(h, started);
      // A press no document got, and that led nowhere, is not a press that happened: it is said, never answered as done. The observer reports
      // one at once, so it stands when the press takes the document away; the document's own count stands when the report does not come.
      if (st.arrived && (out as { kind?: string }).kind === "acted" && !navStarted && !refused && seen() === seenBefore && !(await st.arrived())) {
        return { kind: "error", code: "OUTCOME_UNKNOWN", message: `the ${action} was sent and ${sessionId ? "the frame" : "the page"} never reported getting it` };
      }
      if (refused && (out as { kind?: string }).kind === "acted") return { kind: "error", code: "TARGET_NOT_ALLOWED", message: `${refused.reason} (${describeClass(refused.class)}); the action led the page to a destination the policy refuses` };
      return out;
    } catch (e) {
      if (e instanceof CdpDenied) throw e;
      if (st.dispatched) return { kind: "error", code: "OUTCOME_UNKNOWN", message: `the ${action} failed after the input was delivered (${(e as Error).message.slice(0, 160)}); its effect is unknown` };
      throw e;
    } finally {
      wc.removeListener("did-start-navigation", onStart);
      wc.removeListener("did-finish-load", onDone);
      wc.removeListener("did-fail-load", onDone);
    }
  }

  private notDrawn(action: string): unknown {
    return { kind: "error", code: "BROWSER_TIMEOUT", message: `the page drew nothing within ${FRAME_WAIT_MS / 1000} s, so a ${action} could not reach it; nothing was sent` };
  }

  private async perform(h: HostedSession, call: (fn: string, args?: unknown[]) => Promise<{ result: { value?: unknown }; exceptionDetails?: { text?: string } }>, action: string, value: string, key: string, at: [number, number] | null, credentialHandle: string | null, backendNodeId: number, settle: () => Promise<boolean>, sessionId: string | undefined, rec: FrameRec | undefined, st: Dispatch): Promise<unknown> {
    const wc = h.view.webContents;
    const sopts = sessionId ? { sessionId } : {};
    let detail = "";
    switch (action) {
      case "click":
      case "check":
      case "uncheck": {
        if (action !== "click") {
          const checked = await call("function() { return this.checked === true; }");
          if ((checked.result.value === true) === (action === "check")) {
            return { kind: "acted", state: this.state(h), navigated: false, detail: `already ${action}ed` };
          }
        }
        await this.send(h, "DOM.scrollIntoViewIfNeeded", { backendNodeId }, sopts).catch(() => {});
        if (!(await this.drawn(h, sessionId))) return this.notDrawn(action);
        // The element's box in viewport coordinates (what a click and a
        // hit test both use); the centre, or the point the model chose
        // inside it (a visual region, M7.5) — clamped to the box, never outside it.
        const b = await this.inOwnWorld<{ left: number; top: number; right: number; bottom: number }>(h, backendNodeId, rec, "function() { const r = this.getBoundingClientRect(); return { left: r.left, top: r.top, right: r.right, bottom: r.bottom }; }");
        if (!b || b.right - b.left <= 0 || b.bottom - b.top <= 0) return { kind: "error", code: "TARGET_OCCLUDED", message: "the element has no visible box (hidden or collapsed)" };
        const lx = at ? Math.min(b.right - 1, Math.max(b.left, b.left + at[0])) : (b.left + b.right) / 2;
        const ly = at ? Math.min(b.bottom - 1, Math.max(b.top, b.top + at[1])) : (b.top + b.bottom) / 2;
        // IMP-EV-0089: what is at the point must be the element or inside it —
        // an overlay, a menu or a dialog over it makes the click TARGET_OCCLUDED.
        const look = () => this.inOwnWorld<{ over: string | null; pointer: boolean; count: number }>(h, backendNodeId, rec, AT_POINT, [lx, ly, "pointerdown"]);
        const occluded = (over: string): Refusal => ({ kind: "error", code: "TARGET_OCCLUDED", message: `${over} is at the click point, over the element` });
        const first = await look();
        if (!first || first.over !== null) return occluded(first?.over ?? "nothing readable");
        // A frame's element is in its frame's viewport; its place in the page's is what every document above the frame must leave free.
        const route = rec ? await this.frameRoute(h, rec, lx, ly) : { x: lx, y: ly };
        if ("kind" in route) return route;
        // A frame in another process gets the press in its own session, at the frame's own point whatever the page is scaled by: by way of the
        // page it goes wherever the last composited surface says, which is the page itself while nothing of the window is on a screen.
        // An emulated page is painted at a scale: the input goes where the element is painted in the view.
        const x = sessionId ? lx : route.x * h.emulationScale;
        const y = sessionId ? ly : route.y * h.emulationScale;
        // A click whose handler opens a dialog holds the renderer, and the
        // input's acknowledgement with it: the dispatch is not waited for
        // past a bound — the dialog is reported on the next request.
        const bounded = <T,>(p: Promise<T>) => Promise.race([p, new Promise<void>((r) => setTimeout(r, 1_500))]);
        // The pointer goes first, and nothing is pressed until the element's own document says the pointer is on it: a point reckoned wrong, or
        // something the pointer brought up over the element, is found out here. Moving is not acting, so the person's hook stays open.
        const world = await this.ownWorld(h, sessionId, rec?.frameId);
        const until = Date.now() + POINTER_WAIT_MS;
        let before: number;
        for (;;) {
          const early = st.refusedNow();
          if (early) return early;
          await bounded(this.send(h, "Input.dispatchMouseEvent", { type: "mouseMoved", x, y }, { ...sopts, structural: true }));
          const there = await within(look(), 2_000);
          const held = st.refusedNow();
          if (held) return held;
          if (there && there.over !== null) return occluded(there.over);
          if (there?.pointer) {
            before = there.count;
            break;
          }
          if (Date.now() >= until) return { kind: "error", code: "BROWSER_TIMEOUT", message: `the pointer did not get to the element within ${POINTER_WAIT_MS / 1000} s; nothing was pressed` };
          await sleep(50);
        }
        st.arrived = async () => ((await within(this.trustedEvents(h, world, "pointerdown", sessionId), 2_000)) ?? before) > before;
        this.agentInputInFlight += 1;
        try {
          st.dispatched = true;
          await bounded(this.send(h, "Input.dispatchMouseEvent", { type: "mousePressed", x, y, button: "left", clickCount: 1 }, { ...sopts, structural: true }));
          await bounded(this.send(h, "Input.dispatchMouseEvent", { type: "mouseReleased", x, y, button: "left", clickCount: 1 }, { ...sopts, structural: true }));
        } finally {
          this.agentInputInFlight -= 1;
          this.agentInputUntil = Date.now() + 250;
        }
        detail = `${action} at ${Math.round(route.x * h.emulationScale)},${Math.round(route.y * h.emulationScale)}`;
        break;
      }
      case "fill": {
        // IMP-EV-0089 / IMP-EV-0090: the destination is verified as a text
        // entry before anything is replaced (never a button, a checkbox, a
        // read-only or disabled field); text goes in as typed input, never
        // through the clipboard.
        const editable = await call(EDITABLE_CHECK);
        if (editable.result.value !== "ok") return { kind: "error", code: "TARGET_NOT_EDITABLE", message: `the element does not take text (${String(editable.result.value)})` };
        const held = st.refusedNow();
        if (held) return held;
        this.agentInputInFlight += 1;
        try {
          await this.send(h, "DOM.focus", { backendNodeId }, sopts);
          st.dispatched = true;
          await call("function() { if ('value' in this) { this.value = ''; this.dispatchEvent(new Event('input', {bubbles:true})); } else if (this.isContentEditable) { this.textContent = ''; } }");
          if (value.length > 0) await this.send(h, "Input.insertText", { text: value }, { structural: true });
          await call("function() { this.dispatchEvent(new Event('change', {bubbles:true})); }");
        } finally {
          this.agentInputInFlight -= 1;
          this.agentInputUntil = Date.now() + 250;
        }
        detail = `inserted ${value.length} chars`;
        break;
      }
      case "fill_credential": {
        // M7.8 (docs/22 "Credentials"): the value comes from the broker's
        // custody for this page's origin only, goes into the field through
        // the same path a typed value takes, and is never returned or logged.
        const originNow = () => {
          try {
            const u = new URL(rec?.origin ? rec.origin : wc.getURL());
            return `${u.protocol}//${u.host}`.toLowerCase();
          } catch {
            return "";
          }
        };
        const pageOrigin = originNow();
        const secret = credentialHandle ? await this.secretFor(credentialHandle, pageOrigin) : null;
        // Reading the secret takes time; a page that moved to another origin meanwhile gets nothing.
        if (secret === null || originNow() !== pageOrigin) return { kind: "error", code: "CREDENTIAL_UNAVAILABLE", message: `no credential ${credentialHandle ?? ""} for ${pageOrigin || "this page"}` };
        const tag = await call(EDITABLE_CHECK);
        if (tag.result.value !== "ok") return { kind: "error", code: "TARGET_NOT_EDITABLE", message: `a credential is filled into a text field (${String(tag.result.value)})` };
        const held = st.refusedNow();
        if (held) return held;
        this.agentInputInFlight += 1;
        try {
          await this.send(h, "DOM.focus", { backendNodeId }, sopts);
          st.dispatched = true;
          await call("function() { this.value = ''; this.dispatchEvent(new Event('input', {bubbles:true})); }");
          await this.send(h, "Input.insertText", { text: secret }, { structural: true });
          await call("function() { this.dispatchEvent(new Event('change', {bubbles:true})); }");
        } finally {
          this.agentInputInFlight -= 1;
          this.agentInputUntil = Date.now() + 250;
        }
        detail = `filled credential ${credentialHandle}`;
        break;
      }
      case "select": {
        const held = st.refusedNow();
        if (held) return held;
        st.dispatched = true;
        const r = await call("function(v) { if (this.tagName !== 'SELECT') return 'NOT_SELECT'; const o = [...this.options].find(o => o.value === v || o.textContent.trim() === v); if (!o) return 'NO_OPTION'; this.value = o.value; this.dispatchEvent(new Event('input', {bubbles:true})); this.dispatchEvent(new Event('change', {bubbles:true})); return 'ok'; }", [value]);
        if (r.result.value !== "ok") return { kind: "error", code: String(r.result.value ?? "SELECT_FAILED"), message: `select ${JSON.stringify(value)}` };
        detail = `selected ${JSON.stringify(value)}`;
        break;
      }
      case "press": {
        // A frame of another site draws nothing while it is out of view.
        await this.send(h, "DOM.scrollIntoViewIfNeeded", { backendNodeId }, sopts).catch(() => {});
        if (!(await this.drawn(h, sessionId))) return this.notDrawn(action);
        await this.send(h, "DOM.focus", { backendNodeId }, sopts).catch(() => {});
        const codes: Record<string, number> = { Enter: 13, Tab: 9, Escape: 27, Backspace: 8, ArrowDown: 40, ArrowUp: 38, ArrowLeft: 37, ArrowRight: 39, Space: 32 };
        const code = codes[key];
        if (code === undefined) return { kind: "error", code: "UNSUPPORTED_KEY", message: key };
        const text = key === "Enter" ? "\r" : key === "Space" ? " " : undefined;
        const world = await this.ownWorld(h, sessionId, rec?.frameId);
        const before = await this.trustedEvents(h, world, "keydown", sessionId);
        st.arrived = async () => ((await within(this.trustedEvents(h, world, "keydown", sessionId), 2_000)) ?? before) > before;
        const held = st.refusedNow();
        if (held) return held;
        this.agentInputInFlight += 1;
        try {
          st.dispatched = true;
          await this.send(h, "Input.dispatchKeyEvent", { type: text ? "keyDown" : "rawKeyDown", key, code: key, windowsVirtualKeyCode: code, nativeVirtualKeyCode: code, ...(text ? { text } : {}) }, { structural: true });
          await this.send(h, "Input.dispatchKeyEvent", { type: "keyUp", key, code: key, windowsVirtualKeyCode: code, nativeVirtualKeyCode: code }, { structural: true });
        } finally {
          this.agentInputInFlight -= 1;
          this.agentInputUntil = Date.now() + 250;
        }
        detail = `pressed ${key}`;
        break;
      }
      default:
        return { kind: "error", code: "UNSUPPORTED_ACTION", message: action };
    }
    const navigated = await settle();
    // IMP-EV-0089: a permission the action provoked was denied; the action
    // is reported as needing it, so the model does not chase a feature the
    // session never grants.
    if (h.permissionsAsked.length > 0) {
      const asked = h.permissionsAsked.splice(0);
      return { kind: "error", code: "PERMISSION_REQUIRED", message: `the page asked for ${asked.join(", ")} after the ${action}; the session grants no permission` };
    }
    // IMP-EV-0089: a dialog the action opened is the person's to answer —
    // it stays up in the view when the page has one; a view without a
    // window to show it in has it dismissed unanswered by Chromium (a
    // confirm answers "no", a prompt nothing). Either way the action is
    // reported as blocked by the modal, with what it asked.
    if (h.dialogSeen) {
      const d = h.dialogSeen;
      h.dialogSeen = null;
      return { kind: "error", code: "MODAL_BLOCKING", message: `the ${action} opened a ${d.type} dialog (${JSON.stringify(d.message)}); it is the person's to answer${h.dialogOpen ? " and is still open" : " and was dismissed unanswered"}` };
    }
    return { kind: "acted", state: this.state(h), navigated, detail };
  }

  /** The isolation report of a hosted view, for the renderer's Browser panel and the E2E. */
  async probe(browserSessionId: string): Promise<unknown> {
    const h = this.sessions.get(browserSessionId);
    if (!h || this.gone(h)) return null;
    return this.isolation(h);
  }

  /** Asked of the page itself: nothing privileged is reachable from the document. */
  private async isolation(h: HostedSession): Promise<unknown> {
    await this.ensureCdp(h);
    const r = (await this.send(h, "Runtime.evaluate", { expression: "typeof process !== 'undefined' || typeof require !== 'undefined' || typeof window.electron !== 'undefined' || typeof window.modbit !== 'undefined'", returnByValue: true })) as { result: { value?: unknown } };
    return { kind: "isolation", node_reachable: r.result.value === true, partition: h.partition, sandboxed: true, context_isolated: true };
  }
}

/** How far an action got. */
interface Dispatch {
  /** Input that can have an effect was sent. */
  dispatched: boolean;
  /** Why the agent's input may not run now, or null: the person may have stopped it or taken over since the request was admitted. */
  refusedNow: () => Refusal | null;
  /** For a press: whether the document of the element has had one since. */
  arrived?: () => Promise<boolean>;
}

interface FrameTree {
  frame: { id: string; parentId?: string; url: string; name?: string; securityOrigin?: string };
  childFrames?: FrameTree[];
}

import { join } from "node:path";
