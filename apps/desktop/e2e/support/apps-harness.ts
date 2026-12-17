/**
 * Helpers for the apps-panel specs (REQ-PX-048): a scripted OpenAI-compatible
 * model whose replies can wait on the test (so a task stays Running while the
 * test uses the panel), terminal commands that are cross-platform (the test
 * runner's own Node on a PTY, so no `sh` or `stty` is assumed), and the
 * renderer-side collectors the IPC-level specs use.
 */
import { expect, type Locator, type Page } from "@playwright/test";
import { mkdtempSync, writeFileSync } from "node:fs";
import { createServer, type Server } from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";

export interface ModelReply {
  text?: string;
  calls?: { name: string; args: unknown }[];
}
export interface RequestContext {
  /** How many tool results the request carries: the step of the script. */
  results: number;
  body: { messages?: { role: string; content?: unknown }[] };
}
export type Step = ModelReply | ((ctx: RequestContext) => ModelReply | Promise<ModelReply>);

/** The terminal handles the tool results in a request name, in the order they were started. */
export function handlesIn(body: RequestContext["body"]): string[] {
  const out: string[] = [];
  for (const m of body.messages ?? []) {
    if (m.role !== "tool" || typeof m.content !== "string") continue;
    const hit = /"session_id"\s*:\s*"([0-9A-Za-z_-]+)"/.exec(m.content);
    if (hit) out.push(hit[1]!);
  }
  return out;
}

export function toolResults(body: RequestContext["body"]): string[] {
  return (body.messages ?? []).filter((m) => m.role === "tool").map((m) => (typeof m.content === "string" ? m.content : JSON.stringify(m.content)));
}

/** A scripted model: step N answers the request that carries N tool results; a step may be a function that waits (a gate) before it answers. */
export function steppedModel(script: Step[]): Promise<{ server: Server; url: string }> {
  return new Promise((resolveServer) => {
    const server = createServer((req, res) => {
      let raw = "";
      req.on("data", (c) => (raw += c));
      req.on("end", () => {
        void (async () => {
          const body = JSON.parse(raw || "{}") as RequestContext["body"];
          const results = (body.messages ?? []).filter((m) => m.role === "tool").length;
          const step = script[results];
          const reply: ModelReply = step === undefined ? { text: "Nothing further." } : typeof step === "function" ? await step({ results, body }) : step;
          res.writeHead(200, { "content-type": "text/event-stream" });
          const send = (o: unknown) => res.write(`data: ${JSON.stringify(o)}\n\n`);
          if (reply.text) send({ id: "c", model: "scripted", choices: [{ index: 0, delta: { content: reply.text }, finish_reason: null }] });
          (reply.calls ?? []).forEach((c, i) => send({ id: "c", model: "scripted", choices: [{ index: 0, delta: { tool_calls: [{ index: i, id: `call_${results}_${i}`, type: "function", function: { name: c.name, arguments: JSON.stringify(c.args) } }] }, finish_reason: null }] }));
          send({ id: "c", model: "scripted", choices: [{ index: 0, delta: {}, finish_reason: reply.calls?.length ? "tool_calls" : "stop" }], usage: { prompt_tokens: 10, completion_tokens: 5 } });
          res.write("data: [DONE]\n\n");
          res.end();
        })();
      });
    });
    server.listen(0, "127.0.0.1", () => resolveServer({ server, url: `http://127.0.0.1:${(server.address() as { port: number }).port}` }));
  });
}

/** A promise the test resolves later, to hold the model's reply (and so the task) where the test wants it. */
export function gate(): { wait: Promise<void>; open: () => void } {
  let open!: () => void;
  const wait = new Promise<void>((r) => (open = r));
  return { wait, open };
}

/**
 * Waits until the task has `count` terminals. When it never does, the failure carries what the page shows
 * (the conversation holds the Core's tool results and any pending approval), so a terminal that was
 * refused or failed to spawn says why instead of only that the count stayed at zero.
 */
export async function expectTerminals(page: Page, taskId: string, count: number): Promise<void> {
  const deadline = Date.now() + 60_000;
  let seen = 0;
  while (Date.now() < deadline) {
    seen = await page.evaluate((t) => window.modbit.terminalList(t).then((l) => l.terminals.length), taskId);
    if (seen === count) return;
    await new Promise((r) => setTimeout(r, 250));
  }
  const shown = (await page.locator("body").innerText().catch(() => "")).replace(/\s+/g, " ").slice(0, 3000);
  throw new Error(`the task has ${seen} terminals, expected ${count}; the page shows: ${shown}`);
}

/** `node -e <script>` as a `shell.start` call on a PTY, using the runner's own Node. */
export function nodeTerminal(script: string): { name: string; args: unknown } {
  return { name: "shell.start", args: { argv: [process.execPath, "-e", script], inherit_env: true, pty: true, timeout_ms: 600_000 } };
}

/** Echoes each typed line back as `got:<line>`. */
export const ECHO_LOOP = "process.stdout.write('READY\\n'); process.stdin.setEncoding('utf8'); process.stdin.on('data', (d) => process.stdout.write('got:' + d.trim() + '\\n')); setInterval(() => {}, 1000)";
/**
 * Prints the PTY's size at start and whenever it changes. The child asks the console for its size itself, every 100 ms, besides
 * listening for 'resize': node on Windows learns of a pseudo-console resize only through its console event machinery, which a
 * child that never reads its stdin does not run, so the 'resize' event alone never fires there. The size printed is the console's own.
 */
export const SIZE_REPORTER = "let last = ''; const p = () => { const w = [0, 0]; process.stdout._handle.getWindowSize(w); const s = 'SIZE ' + w[0] + ' ' + w[1]; if (s !== last) { last = s; process.stdout.write(s + '\\n'); } }; p(); process.stdout.on('resize', p); setInterval(p, 100)";
/** About 400 KiB of numbered 1 KiB lines, then stays alive. */
export const BIG_OUTPUT = "const l = 'x'.repeat(1019) + '\\n'; for (let i = 0; i < 400; i++) process.stdout.write(String(i).padStart(4, '0') + l); setInterval(() => {}, 1000)";
/** Prints a line and exits with code 3. */
export const EXIT_THREE = "console.log('finished'); process.exit(3)";

/**
 * Opens a terminal of the person's own with the pane's New terminal button, and waits until it is the one shown and its shell has
 * printed its prompt. Returns the Core's handle. `scope` is the page, or the pane that holds the Terminal app.
 */
export async function openOwnTerminal(page: Page, taskId: string, scope: Page | Locator = page): Promise<string> {
  const ids = () => page.evaluate((t) => window.modbit.terminalList(t).then((l) => l.terminals.filter((x) => x.owner === "user").map((x) => x.terminalId)), taskId);
  const had = new Set(await ids());
  await scope.getByTestId("terminal-open").click();
  let id = "";
  await expect.poll(async () => (id = (await ids()).find((x) => !had.has(x)) ?? ""), { timeout: 30_000, message: "the Core lists a new terminal owned by the person" }).not.toBe("");
  await expect(scope.getByTestId("terminal-view")).toHaveAttribute("data-terminal-id", id, { timeout: 30_000 });
  await expect(scope.getByTestId("terminal-view")).toHaveAttribute("data-phase", "live", { timeout: 30_000 });
  await expect.poll(async () => (await terminalBuffer(scope.getByTestId("terminal-screen"))).trim(), { timeout: 30_000, message: "the shell printed its prompt" }).not.toBe("");
  return id;
}

/** Types a command into the shown terminal of the person's that runs a Node program in it (the runner's own Node; the line works in `sh` and `cmd.exe`). */
export async function runNodeInOwnTerminal(page: Page, screen: Locator, script: string): Promise<void> {
  const file = join(mkdtempSync(join(tmpdir(), "modbit-own-")), "p.cjs");
  writeFileSync(file, script);
  await screen.click();
  await page.keyboard.type(`"${process.execPath}" "${file}"`);
  await page.keyboard.press("Enter");
}

/**
 * In the renderer: attach to a terminal over the bridge and read its output up to the head it had when asked,
 * acknowledging as it goes. Returns the bytes and whether the stream stayed within its window.
 */
export async function readTerminal(page: Page, a: { sessionId: string; taskId: string; terminalId: string; after: string; windowBytes: number }): Promise<{ bytes: number[]; head: string; maxInFlight: number; window: string }> {
  return page.evaluate(async ({ sessionId, taskId, terminalId, after, windowBytes }) => {
    const listed = await window.modbit.terminalList(taskId);
    const head = BigInt(listed.terminals.find((t) => t.terminalId === terminalId)!.bytesSoFar);
    const chunks: { cursor: bigint; data: Uint8Array }[] = [];
    let attachId = "";
    let done: () => void = () => undefined;
    const finished = new Promise<void>((r) => (done = r));
    let acked = BigInt(after);
    let maxInFlight = 0n;
    /** Each frame must start where the previous one ended: a gap or an overlap is the stream's fault, reported as such. */
    const breaks: string[] = [];
    const queue: { attachId: string; cursor: string; data: Uint8Array; kind: string }[] = [];
    const off = window.modbit.onTerminalFrame((f) => {
      if (f.kind === "output") queue.push({ attachId: f.attachId, cursor: f.cursor, data: f.data, kind: f.kind });
      void drain();
    });
    let draining = false;
    async function drain() {
      if (draining || !attachId) return;
      draining = true;
      try {
        while (queue.length) {
          const f = queue.shift()!;
          if (f.attachId !== attachId) continue;
          const at = BigInt(f.cursor);
          if (at !== acked) breaks.push(`frame at cursor ${at} after the stream reached ${acked}`);
          chunks.push({ cursor: at, data: f.data });
          const end = at + BigInt(f.data.length);
          if (end - acked > maxInFlight) maxInFlight = end - acked;
          acked = end;
          await window.modbit.terminalAck(attachId, end.toString());
          if (end >= head) done();
        }
      } finally {
        draining = false;
      }
    }
    const att = await window.modbit.terminalAttach(sessionId, taskId, terminalId, after, { windowBytes });
    attachId = att.attachId;
    if (BigInt(after) >= head) done();
    void drain();
    await finished;
    off();
    await window.modbit.terminalDetach(attachId);
    const all: number[] = [];
    for (const c of chunks) for (const b of c.data) all.push(b);
    return { bytes: all, head: head.toString(), maxInFlight: maxInFlight.toString(), window: att.windowBytes, breaks };
  }, a).then((r) => {
    if (r.breaks.length) throw new Error(`the terminal stream was not contiguous from ${a.after}: ${r.breaks.slice(0, 5).join("; ")}`);
    return { bytes: r.bytes, head: r.head, maxInFlight: Number(r.maxInFlight), window: r.window };
  });
}

/**
 * Everything a terminal view holds, scrollback included (`terminal-screen`'s text is only the rows on screen, so a line can
 * scroll out of it while the view still holds it). Read through the view's own buffer (xterm-view.tsx `modbitBufferText`).
 */
export async function terminalBuffer(screen: Locator): Promise<string> {
  const text = await screen.evaluate((el) => {
    const read = (el as unknown as { modbitBufferText?: () => string }).modbitBufferText;
    return typeof read === "function" ? read() : null;
  });
  if (text === null) throw new Error("the terminal view offers no buffer read (modbitBufferText)");
  return text;
}
