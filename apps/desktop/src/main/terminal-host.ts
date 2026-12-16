/**
 * The terminal bridge of the apps panel (REQ-PX-048, PX-043, docs/21, docs/81):
 * Electron main relays one Core terminal stream per attachment to the renderer
 * and the renderer's acknowledgements, keystrokes and resizes back. It owns no
 * terminal state: the Core's broker holds the PTY, the replay window and the
 * person's input lease; main keeps only which attachments this window opened,
 * so a reload or a Core restart can end them.
 *
 * Backpressure is the Core's: it sends at most the attach's window beyond the
 * last acknowledgement, and this host acknowledges to the Core only what the
 * renderer says it has consumed, so a renderer that stops consuming stops the
 * stream and nothing here grows with it.
 */
import { readObjectRange, type CoreClient } from "@modbit/ide-adapter-core";
import type { TerminalFrame, TerminalView } from "@modbit/surface-protocol";

const MAX_EARLY_FRAMES = 512;
const MAX_EARLY_ATTACHMENTS = 16;
const toHex =(b: Uint8Array): string => Array.from(b, (x) => x.toString(16).padStart(2, "0")).join("");

export interface TerminalViewJson {
  terminalId: string;
  taskId: string;
  /** Whose it is: "agent" (the person reads it), "user" (the person types into it) or "host". */
  owner: string;
  title: string;
  state: string;
  exitCode: number | null;
  startedAtMs: number;
  elapsedMs: string;
  bytesSoFar: string;
  oldestCursor: string;
  replayWindowBytes: string;
  pty: boolean;
  rows: number;
  cols: number;
  inputLeaseHolder: string;
  cwd: string;
  timedOut: boolean;
  /** The process ended and the Core sealed its output: older output than the replay window can be read as ranges. */
  hasOutputRef: boolean;
}

export function viewJson(t: TerminalView): TerminalViewJson {
  return {
    terminalId: t.sessionId,
    taskId: t.taskId ? toHex(t.taskId.value) : "",
    owner: t.owner,
    title: t.title,
    state: t.state,
    exitCode: t.exitCode ?? null,
    startedAtMs: Number(t.startedAtMs),
    elapsedMs: t.elapsedMs.toString(),
    bytesSoFar: t.bytesSoFar.toString(),
    oldestCursor: t.oldestCursor.toString(),
    replayWindowBytes: t.replayWindowBytes.toString(),
    pty: t.pty,
    rows: t.rows,
    cols: t.cols,
    inputLeaseHolder: t.inputLeaseHolder,
    cwd: t.cwd,
    timedOut: t.timedOut,
    hasOutputRef: t.outputRef !== "",
  };
}

/** One frame as the renderer receives it. Cursors are decimal strings (64-bit on the wire). */
export type TerminalFrameJson =
  | { attachId: string; terminalId: string; kind: "output"; cursor: string; stream: string; data: Uint8Array }
  | { attachId: string; terminalId: string; kind: "exit"; exitCode: number | null; signal: number | null; durationMs: string; totalBytes: string; timedOut: boolean; cancelled: boolean }
  | { attachId: string; terminalId: string; kind: "ended"; reason: string; message: string; oldestCursor: string; resumeCursor: string }
  | { attachId: string; terminalId: string; kind: "lease"; held: boolean; holder: string };

export function frameJson(f: TerminalFrame): TerminalFrameJson | null {
  const base = { attachId: f.attachId, terminalId: f.sessionId };
  switch (f.body.case) {
    case "output":
      return { ...base, kind: "output", cursor: f.body.value.cursor.toString(), stream: f.body.value.stream, data: f.body.value.data };
    case "exited": {
      const x = f.body.value;
      return { ...base, kind: "exit", exitCode: x.exitCode ?? null, signal: x.signal ?? null, durationMs: x.durationMs.toString(), totalBytes: x.totalBytes.toString(), timedOut: x.timedOut, cancelled: x.cancelled };
    }
    case "ended":
      return { ...base, kind: "ended", reason: f.body.value.reason, message: f.body.value.message, oldestCursor: f.body.value.oldestCursor.toString(), resumeCursor: f.body.value.resumeCursor.toString() };
    case "lease":
      return { ...base, kind: "lease", held: f.body.value.held, holder: f.body.value.holder };
    default:
      return null;
  }
}

/** The most one history read returns: a page of the older output, never the whole object. */
export const MAX_HISTORY_BYTES = 256 * 1024;
const OBJECT_CHUNK = 1024n * 1024n;

/**
 * The cursor range of a sealed output that a read can serve. The object holds the bytes the broker retained: it ends at the
 * head and starts at `start`. A range wholly before `start` is gone (empty); one that straddles it is clamped to it.
 */
export function planHistoryRange(start: bigint, head: bigint, from: bigint, to: bigint): { from: bigint; to: bigint } {
  if (to > head) to = head;
  if (from < start) from = start;
  if (to <= from) return { from, to: from };
  if (to - from > BigInt(MAX_HISTORY_BYTES)) to = from + BigInt(MAX_HISTORY_BYTES);
  return { from, to };
}

export interface Attachment {
  attachId: string;
  terminalId: string;
  taskId: string;
  sessionId: string;
  /** The window (its web contents id) that opened the attachment: only it may use the attachment, and its frames go only to it. */
  owner: number;
}

export class TerminalHost {
  private readonly attachments = new Map<string, Attachment>();
  /** The highest cursor acknowledged to the Core per attachment: acknowledgements never go backwards. */
  private readonly acked = new Map<string, bigint>();
  private readonly early = new Map<string, TerminalFrame[]>();
  /**
   * The early frames of a registered attachment until their release, and every frame of it that arrives meanwhile: the
   * Core's next read can land between the registration and the release, and must follow the held frames, not overtake them.
   */
  private readonly held = new Map<string, TerminalFrame[]>();

  private readonly client: () => CoreClient;
  private readonly ensureLease: (c: CoreClient, sessionId: string) => Promise<void>;
  private readonly send: (frame: TerminalFrameJson, owner: number) => void;

  constructor(client: () => CoreClient, ensureLease: (c: CoreClient, sessionId: string) => Promise<void>, send: (frame: TerminalFrameJson, owner: number) => void) {
    this.client = client;
    this.ensureLease = ensureLease;
    this.send = send;
  }

  /** The attachments open now (for tests and the window-reload cleanup). */
  open(): Attachment[] {
    return [...this.attachments.values()];
  }

  async list(taskId?: string): Promise<{ terminals: TerminalViewJson[]; nowMs: number; defaultWindowBytes: string; stallMs: string }> {
    const l = await this.client().listTerminals(taskId);
    return { terminals: l.terminals.map(viewJson), nowMs: Number(l.nowMs), defaultWindowBytes: l.defaultWindowBytes.toString(), stallMs: l.stallMs.toString() };
  }

  /** Open a terminal of the person's own in the task's workspace: the Core picks the program and the policy decides. */
  async openOwn(sessionId: string, taskId: string, rows: number, cols: number): Promise<TerminalViewJson> {
    const c = this.client();
    await this.ensureLease(c, sessionId);
    const r = await c.openTerminal(sessionId, taskId, rows, cols);
    if (!r.terminal) throw new Error("CORE_PROTOCOL: the open answered without the terminal");
    return viewJson(r.terminal);
  }

  async attach(sessionId: string, taskId: string, terminalId: string, afterCursor: bigint, opts: { windowBytes: bigint; takeInputLease: boolean; stealInputLease: boolean; owner: number }): Promise<{ attachId: string; terminal: TerminalViewJson; afterCursor: string; windowBytes: string; inputLeaseHeld: boolean }> {
    const c = this.client();
    if (opts.takeInputLease) await this.ensureLease(c, sessionId);
    const a = await c.attachTerminal(sessionId, taskId, terminalId, afterCursor, { windowBytes: opts.windowBytes, takeInputLease: opts.takeInputLease, stealInputLease: opts.stealInputLease });
    this.attachments.set(a.attachId, { attachId: a.attachId, terminalId, taskId, sessionId, owner: opts.owner });
    this.acked.set(a.attachId, afterCursor);
    if (!a.terminal) throw new Error("CORE_PROTOCOL: the attach answered without the terminal");
    // Release what arrived before the id was registered, after the renderer has the attach's answer (it queues frames until then).
    const waiting = this.early.get(a.attachId);
    if (waiting) {
      this.early.delete(a.attachId);
      this.held.set(a.attachId, waiting);
      setImmediate(() => this.release(a.attachId));
    }
    return { attachId: a.attachId, terminal: viewJson(a.terminal), afterCursor: a.afterCursor.toString(), windowBytes: a.windowBytes.toString(), inputLeaseHeld: a.inputLeaseHeld };
  }

  /**
   * Frames of this window's attachments go to the renderer. The Core can send a
   * first frame in the same read as the attach's own answer, before `attach`
   * has registered the id, so frames of an id not known yet wait (bounded: the
   * Core's window already bounds what one attachment sends) and are released
   * when the attach registers. A frame of an attachment that never registers is
   * dropped when the wait is full.
   */
  onFrame(f: TerminalFrame): void {
    const held = this.held.get(f.attachId);
    if (held) {
      held.push(f);
      return;
    }
    if (!this.attachments.has(f.attachId)) {
      const waiting = this.early.get(f.attachId) ?? [];
      if (waiting.length < MAX_EARLY_FRAMES) waiting.push(f);
      this.early.set(f.attachId, waiting);
      if (this.early.size > MAX_EARLY_ATTACHMENTS) this.early.delete(this.early.keys().next().value as string);
      return;
    }
    const j = frameJson(f);
    if (j) this.send(j, this.attachments.get(f.attachId)!.owner);
  }

  /** Send an attachment's held frames in the order they arrived; nothing if it was detached meanwhile. */
  private release(attachId: string): void {
    const held = this.held.get(attachId) ?? [];
    this.held.delete(attachId);
    const a = this.attachments.get(attachId);
    if (!a) return;
    for (const f of held) {
      const j = frameJson(f);
      if (j) this.send(j, a.owner);
    }
  }

  async ack(attachId: string, cursor: bigint, owner: number): Promise<string> {
    this.owned(attachId, owner);
    const prev = this.acked.get(attachId) ?? 0n;
    if (cursor <= prev) return prev.toString();
    this.acked.set(attachId, cursor);
    return (await this.client().ackTerminal(attachId, cursor)).toString();
  }

  async detach(attachId: string, owner: number): Promise<{ wasAttached: boolean; ackedCursor: string }> {
    this.owned(attachId, owner);
    this.attachments.delete(attachId);
    this.acked.delete(attachId);
    this.held.delete(attachId);
    const d = await this.client().detachTerminal(attachId);
    return { wasAttached: d.wasAttached, ackedCursor: d.ackedCursor.toString() };
  }

  async input(attachId: string, hold: boolean, steal: boolean, owner: number): Promise<{ held: boolean; holder: string; offset: string }> {
    const a = this.owned(attachId, owner);
    const c = this.client();
    await this.ensureLease(c, a.sessionId);
    const r = await c.setTerminalInput(a.sessionId, attachId, hold, steal);
    return { held: r.held, holder: r.holder, offset: r.offset.toString() };
  }

  async resize(attachId: string, rows: number, cols: number, owner: number): Promise<{ rows: number; cols: number }> {
    const a = this.owned(attachId, owner);
    const c = this.client();
    await this.ensureLease(c, a.sessionId);
    const r = await c.resizeTerminal(a.sessionId, attachId, rows, cols);
    return { rows: r.rows, cols: r.cols };
  }

  async write(attachId: string, data: Uint8Array, owner: number): Promise<{ bytes: string; cursor: string }> {
    const a = this.owned(attachId, owner);
    const c = this.client();
    await this.ensureLease(c, a.sessionId);
    const r = await c.writeTerminal(a.sessionId, attachId, data);
    return { bytes: r.bytes.toString(), cursor: r.cursor.toString() };
  }

  async kill(sessionId: string, taskId: string, terminalId: string): Promise<{ outcome: string; exitCode: number | null }> {
    const c = this.client();
    await this.ensureLease(c, sessionId);
    const k = await c.killTerminal(sessionId, taskId, terminalId, "stopped from the apps panel");
    return { outcome: k.outcome, exitCode: k.exitCode ?? null };
  }

  /**
   * Older output than the replay window, as ranges of the sealed output (`output_ref`) the Core holds once the process ended.
   * The renderer names a terminal of its task and a cursor range; the object hash is read from the Core's own terminal view
   * here and never comes from the renderer. A range before the start of what the Core retained comes back empty (`exhausted`).
   */
  async history(taskId: string, terminalId: string, from: bigint, to: bigint): Promise<{ startCursor: string; from: string; data: Uint8Array; exhausted: boolean }> {
    const c = this.client();
    const t = (await c.listTerminals(taskId)).terminals.find((x) => x.sessionId === terminalId);
    if (!t) throw new Error("UNKNOWN_TERMINAL: this task has no such terminal");
    if (!t.outputRef) throw new Error("NO_OUTPUT_REF: the process is still running; its older output is sealed when it ends");
    // The sealed object is the log's segments from the oldest retained cursor to the head, and the broker freezes the log when it
    // seals, so for a finished terminal the listing and the object agree exactly. If they do not, a cursor cannot be placed in the
    // object, and nothing is read rather than bytes from the wrong place.
    const start = t.oldestCursor;
    const probe = await readObjectRange(c, t.outputRef, 0n, 1n);
    const end = start + probe.totalBytes;
    if (end !== t.bytesSoFar) throw new Error(`OBJECT_LENGTH_MISMATCH: the sealed output holds ${probe.totalBytes} bytes from cursor ${start} but the log head is ${t.bytesSoFar}`);
    const plan = planHistoryRange(start, end, from, to);
    const parts: Uint8Array[] = [];
    let at = plan.from;
    while (at < plan.to) {
      const want = plan.to - at < OBJECT_CHUNK ? plan.to - at : OBJECT_CHUNK;
      const chunk = await readObjectRange(c, t.outputRef, at - start, want);
      if (chunk.data.byteLength === 0) break;
      parts.push(chunk.data);
      at += BigInt(chunk.data.byteLength);
    }
    const data = parts.length === 1 ? parts[0]! : Buffer.concat(parts);
    return { startCursor: start.toString(), from: plan.from.toString(), data, exhausted: plan.from <= start };
  }

  /**
   * A window went away (a reload, a crash, a pane window closed): its attachments are over, and only its own; another window's
   * attachments go on. Best effort on the Core.
   */
  async detachAll(owner: number): Promise<void> {
    const open = this.open().filter((a) => a.owner === owner);
    for (const a of open) {
      this.attachments.delete(a.attachId);
      this.acked.delete(a.attachId);
      this.held.delete(a.attachId);
    }
    await Promise.all(open.map((a) => this.client().detachTerminal(a.attachId).catch(() => undefined)));
  }

  /** The Core connection was replaced: the old attachments died with it; tell the renderer to reattach from its cursors. */
  connectionLost(): void {
    const open = this.open();
    this.attachments.clear();
    this.acked.clear();
    this.held.clear();
    for (const a of open) this.send({ attachId: a.attachId, terminalId: a.terminalId, kind: "ended", reason: "CORE_RESTARTED", message: "the Core connection was replaced", oldestCursor: "0", resumeCursor: "0" }, a.owner);
  }

  private owned(attachId: string, owner: number): Attachment {
    const a = this.attachments.get(attachId);
    // Another window's attachment is refused as if it did not exist: a window learns nothing of what another one holds.
    if (!a || a.owner !== owner) throw new Error("UNKNOWN_ATTACHMENT: this window holds no such terminal attachment");
    return a;
  }
}
