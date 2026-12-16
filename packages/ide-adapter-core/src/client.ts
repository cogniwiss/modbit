/**
 * Node-side SurfaceProtocol client (docs/30, docs/32; the thin-client
 * contract of docs/29, PX-001). Mirrors crates/protocol: 4-byte big-endian
 * length + SurfaceFrame, 4 MiB ceiling enforced before allocation,
 * boot-secret handshake, commands with acks, and a subscription that
 * delivers stored events by offset.
 *
 * Electron main and every IDE adapter speak to the Core through this class
 * and nothing else; a renderer or an editor never sees the socket, the
 * secret, or Node. It owns no orchestration, context, Git state, policy or
 * tool execution and holds no provider credential: every mutation is a
 * command the Core decides, idempotent by the command id the caller keeps.
 */
import { connect, type Socket } from "node:net";
import { create, fromBinary, toBinary, type MessageInitShape } from "@bufbuild/protobuf";
import {
  AckTerminalSchema,
  AttachTerminalSchema,
  DetachTerminalSchema,
  ListTerminalsSchema,
  OpenTerminalSchema,
  TerminalOpenedSchema,
  type TerminalOpened,
  KillTerminalSchema,
  ListSkillsSchema,
  SkillListSchema,
  type SkillList,
  TerminalKilledSchema,
  type TerminalKilled,
  ResizeTerminalSchema,
  SetTerminalInputSchema,
  TerminalAckedSchema,
  TerminalAttachedSchema,
  TerminalDetachedSchema,
  TerminalInputSetSchema,
  TerminalListSchema,
  TerminalResizeDoneSchema,
  TerminalWrittenSchema,
  WriteTerminalSchema,
  type TerminalAttached,
  type TerminalDetached,
  type TerminalFrame,
  type TerminalInputSet,
  type TerminalList,
  type TerminalResizeDone,
  type TerminalWritten,
  AcquireSessionLeaseSchema,
  TaskIsolation,
  DiagnosticsExportedSchema,
  DiagnosticsVerifiedSchema,
  ExportDiagnosticsSchema,
  ExportHandoffSchema,
  HandoffExportedSchema,
  VerifyDiagnosticsSchema,
  AttachmentIngestedSchema,
  IngestAttachmentSchema,
  ClientKind,
  CodeViewModelSchema,
  GetEffectReceiptsSchema,
  EffectReceiptListSchema,
  type EffectReceiptList,
  ListWorkspaceDirSchema,
  WorkspaceDirListingSchema,
  ReadWorkspaceFileSchema,
  WorkspaceFileViewSchema,
  type WorkspaceDirListing,
  type WorkspaceFileView,
  CommandAckSchema,
  CommandEnvelopeSchema,
  CommandStatus,
  CreateSessionSchema,
  CreateTaskSchema,
  DecideReviewSchema,
  FixReviewFindingSchema,
  ReviewFindingFixQueuedSchema,
  DismissReviewFindingSchema,
  ReviewFindingDismissalSchema,
  ListApprovalsSchema,
  ApprovalListSchema,
  type ApprovalList,
  ResolveApprovalSchema,
  ApprovalResolvedAckSchema,
  type ApprovalResolvedAck,
  GetTaskAssuranceSchema,
  TaskAssuranceViewSchema,
  type TaskAssuranceView,
  GetTaskStatusSchema,
  SubmitExternalDiagnosticsSchema,
  QueueInputSchema,
  InputQueuedSchema,
  ExternalDiagnosticsAckSchema,
  type ExternalDiagnosticsAck,
  TaskStatusSchema,
  type TaskStatus,
  ApplyUserPatchSchema,
  UserPatchAppliedAckSchema,
  type UserPatchAppliedAck,
  GetCodeViewSchema,
  EndSessionSchema,
  GetRecoveryReportSchema,
  GetReviewBundleSchema,
  GetContextInspectorSchema,
  GetAttentionSchema,
  AttentionViewSchema,
  GetTranscriptSchema,
  TranscriptPageSchema,
  type TranscriptPage,
  GetWorkGraphSchema,
  WorkGraphViewSchema,
  type WorkGraphView,
  GetPlanSchema,
  PlanViewSchema,
  type PlanView,
  TranscriptDensity,
  GetAgentHeadersSchema,
  SearchConversationsSchema,
  ConversationSearchResultsSchema,
  type ConversationSearchResults,
  AgentHeadersSchema,
  type AgentHeaders,
  MarkReadSchema,
  ReadMarkedSchema,
  type ReadMarked,
  ArchiveTaskSchema,
  TaskArchivedSchema,
  type TaskArchived,
  type AttentionView,
  GetSessionSnapshotSchema,
  LanguageListSchema,
  ListLanguagesSchema,
  IdSchema,
  RecoveryReportSchema,
  SessionEndedViewSchema,
  ReviewBundleSchema,
  ReviewDecidedSchema,
  SessionCreatedSchema,
  SessionLeaseAcquiredSchema,
  SessionSnapshotSchema,
  StartTaskSchema,
  SubscribeEventsSchema,
  SurfaceFrameSchema,
  TaskCreatedSchema,
  TaskRunStartedSchema,
  type CodeViewModel,
  ContextInspectorViewSchema,
  type ContextInspectorView,
  GetTaskEconomicsSchema,
  GetDashboardSchema,
  DashboardViewSchema,
  InvoiceReconciliationViewSchema,
  ReconcileInvoiceSchema,
  SetTaskSelectionSchema,
  TaskSelectionRecordedSchema,
  TaskEconomicsViewSchema,
  ConfigureProviderSchema,
  ProviderConfiguredSchema,
  ListModelsSchema,
  ModelListSchema,
  ProbeModelSchema,
  ModelProbedSchema,
  TrustRepositorySchema,
  RepositoryTrustedSchema,
  ListStarterTasksSchema,
  StarterTaskListSchema,
  OpenPullRequestSchema,
  UpdatePullRequestSchema,
  PullRequestAckSchema,
  type PullRequestAck,
  IngestCiResultsSchema,
  CiResultsIngestedSchema,
  type CiResultsIngested,
  RefreshPullRequestSchema,
  PullRequestRefreshedSchema,
  type PullRequestRefreshed,
  GetPullRequestPreferencesSchema,
  SetPullRequestPreferencesSchema,
  PullRequestPreferencesSchema,
  type PullRequestPreferences,
  SetAutoFixSchema,
  AutoFixStateSchema,
  type AutoFixState,
  SetMergeWhenReadySchema,
  MergeWhenReadyStateSchema,
  type MergeWhenReadyState,
  IngestReviewCommentsSchema,
  ReviewCommentsIngestedViewSchema,
  type ReviewCommentsIngestedView,
  RespondToQuestionSchema,
  QuestionRespondedSchema,
  CancelTaskSchema,
  TaskCancelRequestedSchema,
  OpenBrowserSessionSchema,
  BrowserSessionOpenedSchema,
  AttachBrowserHostSchema,
  BrowserHostAttachedSchema,
  BrowserHostResponseSchema,
  BrowserHostNoticeSchema,
  BrowserHostNoticedSchema,
  GetBrowserRuntimeSchema,
  BrowserRuntimeViewSchema,
  type BrowserRuntimeView,
  BrowserHostRespondedSchema,
  GetBrowserSessionSchema,
  BrowserSessionViewSchema,
  CloseBrowserSessionSchema,
  BrowserSessionClosedSchema,
  SetBrowserControlSchema,
  EmergencyStopSchema,
  EmergencyStoppedSchema,
  RegisterBrowserCredentialSchema,
  BrowserCredentialRegisteredSchema,
  ForgetBrowserCredentialSchema,
  BrowserCredentialForgottenSchema,
  BrowserControlChangedSchema,
  SetTaskModeSchema,
  TaskModeChangedSchema,
  SetExecutionPreferenceSchema,
  ExecutionPreferenceSetSchema,
  GetTaskPostureSchema,
  TaskPostureViewSchema,
  type TaskMode,
  type ObjectiveProfile,
  type TaskModeChanged,
  type ExecutionPreferenceSet,
  type TaskPostureView,
  type BrowserHostRequest,
  type BrowserSessionView,
  type TaskEconomicsView,
  type DashboardView,
  type InvoiceReconciliationView,
  type LanguageList,
  type CommandAck,
  type RecoveryReport,
  type ReviewBundle,
  type ReviewDecided,
  type SessionSnapshot,
  type StoredEventFrame,
  type SurfaceFrame,
} from "@modbit/surface-protocol";
import {
  AskSideQuestionSchema,
  SuggestNextPromptSchema,
  NextPromptSuggestionSchema,
  type NextPromptSuggestion,
  type ReviewFindingFixQueued,
  type ReviewFindingDismissal,
  EditQueuedInputSchema,
  GetSendBehaviorSchema,
  InterruptAcceptedSchema,
  InterruptTaskSchema,
  ListModelVariantsSchema,
  ListQueuedInputsSchema,
  ModelVariantListSchema,
  QueuedInputChangedSchema,
  QueuedInputListSchema,
  RemoveQueuedInputSchema,
  ReorderQueuedInputSchema,
  SendBehaviorViewSchema,
  SendQueuedInputNowSchema,
  SetSendBehaviorSchema,
  SideAnswerSchema,
  type InterruptAccepted,
  type ModelVariantList,
  type QueuedInputChanged,
  type QueuedInputList,
  type SendBehaviorView,
  type SideAnswer,
} from "@modbit/surface-protocol";
import { randomBytes } from "node:crypto";

export const MAX_FRAME_BYTES = 4 * 1024 * 1024;

/** The user's execution preference (PX-053), as a patch: what is unset keeps what the Core recorded. */
export interface PreferenceOptions {
  objective?: ObjectiveProfile;
  /** `low` | `medium` | `high` | `default` */
  effort?: string;
  /** A service-tier name, or `default`. */
  serviceTier?: string;
  /** A manual pin; the Core refuses one the organization policy forbids. */
  pin?: { endpoint: string; model: string };
  clearPin?: boolean;
}

/** Options of a task's creation (PX-051, PX-100): its profile, mode and preference. The client names them; the Core derives and enforces the posture. */
export interface TaskOptions extends Omit<PreferenceOptions, "pin" | "clearPin"> {
  executionProfile?: string;
  mode?: TaskMode;
  /** PX-118: WORKTREE makes the task work in a worktree the Core manages; the checkout is untouched until an apply. */
  isolation?: "NONE" | "WORKTREE";
}

/** Options of a start (PX-100): the objective, effort and tier, and a manual pin as the endpoint and model. */
export interface StartOptions extends Omit<PreferenceOptions, "pin" | "clearPin"> {
  endpoint?: string;
  model?: string;
  /** Skills the person named explicitly (the slash menu); the Core still decides whether each may reach the model. */
  skills?: string[];
}

/** The wire preference of options that name any, `undefined` when none does. */
function preferenceInit(o: Omit<PreferenceOptions, "pin" | "clearPin">): { objective: ObjectiveProfile; effort: string; serviceTier: string } | undefined {
  if (o.objective === undefined && !o.effort && !o.serviceTier) return undefined;
  return { objective: o.objective ?? 0, effort: o.effort ?? "", serviceTier: o.serviceTier ?? "" };
}

/** The `preference` field of a message init: present only when options name one. */
function preferenceField(o: Omit<PreferenceOptions, "pin" | "clearPin">): { preference: { objective: ObjectiveProfile; effort: string; serviceTier: string } } | Record<string, never> {
  const p = preferenceInit(o);
  return p ? { preference: p } : {};
}
export const PROTOCOL_VERSION = { major: 1, minor: 0 };

export interface ReadyLine {
  endpoint: string;
  bootSecretHex: string;
  protocol: { major: number; minor: number };
}

/** Parse the single line a Core prints once it is listening. */
export function parseReadyLine(line: string): ReadyLine | null {
  const prefix = "MODBIT_CORE_READY ";
  if (!line.startsWith(prefix)) return null;
  const kv = new Map(line.slice(prefix.length).split(/\s+/).map((p) => p.split("=", 2) as [string, string]));
  const endpoint = kv.get("endpoint");
  const secret = kv.get("secret");
  const proto = kv.get("protocol")?.split(".");
  if (!endpoint || !secret || !proto || proto.length !== 2) return null;
  return { endpoint, bootSecretHex: secret, protocol: { major: Number(proto[0]), minor: Number(proto[1]) } };
}

export class ProtocolError extends Error {
  readonly code: string;
  constructor(code: string, message: string) {
    super(`${code}: ${message}`);
    this.code = code;
  }
}

export class RejectedError extends Error {
  readonly code: string;
  constructor(code: string, message: string) {
    super(`${code}: ${message}`);
    this.code = code;
  }
}

/** Incremental frame decoder over a byte stream. */
export class FrameDecoder {
  private buf: Buffer<ArrayBufferLike> = Buffer.alloc(0);
  push(chunk: Buffer): SurfaceFrame[] {
    this.buf = this.buf.length === 0 ? chunk : Buffer.concat([this.buf, chunk]);
    const out: SurfaceFrame[] = [];
    for (;;) {
      if (this.buf.length < 4) return out;
      const len = this.buf.readUInt32BE(0);
      if (len > MAX_FRAME_BYTES) throw new ProtocolError("FRAME_TOO_LARGE", `${len} bytes exceeds ${MAX_FRAME_BYTES}`);
      if (this.buf.length < 4 + len) return out;
      const body = this.buf.subarray(4, 4 + len);
      this.buf = this.buf.subarray(4 + len);
      const frame = fromBinary(SurfaceFrameSchema, body);
      if (frame.body.case === undefined) throw new ProtocolError("MALFORMED_FRAME", "empty frame body");
      out.push(frame);
    }
  }
}

export function encodeFrame(frame: MessageInitShape<typeof SurfaceFrameSchema>): Buffer {
  const bytes = toBinary(SurfaceFrameSchema, create(SurfaceFrameSchema, frame));
  if (bytes.length > MAX_FRAME_BYTES) throw new ProtocolError("FRAME_TOO_LARGE", `${bytes.length} bytes`);
  const len = Buffer.alloc(4);
  len.writeUInt32BE(bytes.length, 0);
  return Buffer.concat([len, Buffer.from(bytes)]);
}

export function freshId(): Uint8Array {
  return new Uint8Array(randomBytes(16));
}

export const hex = (b: Uint8Array): string => Buffer.from(b).toString("hex");
export const unhex = (s: string): Uint8Array => new Uint8Array(Buffer.from(s, "hex"));

type Pending = { resolve: (a: CommandAck) => void; reject: (e: Error) => void; id: string; type: string };

/** One authenticated connection to a Core. */
export class CoreClient {
  private socket!: Socket;
  private decoder = new FrameDecoder();
  private pending: Pending[] = [];
  private closed = false;
  /** The `CreateTask.origin` this client's kind implies (docs/30). */
  readonly origin: "desktop" | "cli" | "ide_adapter";
  onEvent: ((e: StoredEventFrame) => void) | null = null;
  /**
   * M7.1: a request the Core sends to the browser host this connection
   * attached (docs/22). The host answers with `respondBrowserHost`; a
   * request for a session this client did not attach is answered with an
   * error by the client itself so the Core never waits on it.
   */
  onBrowserRequest: ((r: BrowserHostRequest) => void) | null = null;
  /**
   * PX-043: a slice of a terminal stream this connection attached to
   * (`attachTerminal`). The Core sends at most the attach's window beyond what
   * `ackTerminal` acknowledged, so a handler that acknowledges what it has
   * consumed never holds more than the window.
   */
  onTerminalFrame: ((f: TerminalFrame) => void) | null = null;
  onClose: ((reason: string) => void) | null = null;

  private constructor(kind: ClientKind) {
    this.origin = kind === ClientKind.IDE_ADAPTER ? "ide_adapter" : kind === ClientKind.CLI ? "cli" : "desktop";
  }

  static async connect(ready: ReadyLine, kind: ClientKind, build: string): Promise<CoreClient> {
    if (ready.protocol.major !== PROTOCOL_VERSION.major) {
      throw new ProtocolError("PROTOCOL_MISMATCH", `core speaks ${ready.protocol.major}.x, client ${PROTOCOL_VERSION.major}.x`);
    }
    const c = new CoreClient(kind);
    await c.open(ready, kind, build);
    return c;
  }

  private open(ready: ReadyLine, kind: ClientKind, build: string): Promise<void> {
    return new Promise((resolve, reject) => {
      let handshake = true;
      this.socket = connect(ready.endpoint);
      this.socket.once("error", (e) => (handshake ? reject(e) : this.fail(e.message)));
      this.socket.on("close", () => this.fail("connection closed"));
      this.socket.on("data", (chunk: Buffer) => {
        let frames: SurfaceFrame[];
        try {
          frames = this.decoder.push(chunk);
        } catch (e) {
          this.fail((e as Error).message);
          return;
        }
        for (const f of frames) {
          if (handshake) {
            handshake = false;
            if (f.body.case === "helloAck" && f.body.value.compatible) resolve();
            else if (f.body.case === "helloAck") reject(new ProtocolError("INCOMPATIBLE", f.body.value.reason));
            else if (f.body.case === "error") reject(new ProtocolError(f.body.value.code, f.body.value.message));
            else reject(new ProtocolError("UNEXPECTED_FRAME", f.body.case ?? "none"));
            continue;
          }
          this.dispatch(f);
        }
      });
      this.socket.once("connect", () => {
        this.socket.write(
          encodeFrame({
            body: {
              case: "clientHello",
              value: {
                hello: { protocolVersion: PROTOCOL_VERSION, clientKind: kind, clientBuild: build, supportedCommandTypes: [] },
                auth: { bootSecret: unhex(ready.bootSecretHex) },
              },
            },
          }),
        );
      });
    });
  }

  private dispatch(f: SurfaceFrame): void {
    switch (f.body.case) {
      case "commandAck": {
        const ack = f.body.value;
        const p = this.takePending(ack);
        if (!p) return;
        if (ack.status === CommandStatus.REJECTED) p.reject(new RejectedError(ack.errorCode, ack.errorMessage));
        else p.resolve(ack);
        return;
      }
      case "event":
        this.onEvent?.(f.body.value);
        return;
      case "browserRequest": {
        const r = f.body.value;
        if (this.onBrowserRequest) this.onBrowserRequest(r);
        else void this.respondBrowserHost(r.requestId, { kind: "error", code: "NO_HOST", message: "this client hosts no browser" }).catch(() => {});
        return;
      }
      case "terminalFrame":
        this.onTerminalFrame?.(f.body.value);
        return;
      case "error":
        this.fail(`${f.body.value.code}: ${f.body.value.message}`);
        return;
      default:
        this.fail(`unexpected frame ${f.body.case}`);
    }
  }

  /**
   * The command an ack answers: the one it names (`command_id`), not merely the oldest. The Core answers most commands in the order it
   * read them, but one that waits on the terminal broker (`ListTerminals`) is answered beside that line, so a later read can be answered
   * first; and a client must not rest a result's type on order anyway: an ack taken by the wrong command decodes as another message (a lease generation
   * read from someone else's reply; a UTF-8 error in a string that was never one). An ack that names no pending command is not
   * given to any; an ack without an id (none today) falls back to the oldest.
   */
  private takePending(ack: CommandAck): Pending | undefined {
    const id = ack.commandId?.value && ack.commandId.value.length > 0 ? hex(ack.commandId.value) : "";
    // A closed client has answered its pending commands with DISCONNECTED; the acks still arriving in the frames already read are expected.
    if (this.closed) return undefined;
    if (id === "") return this.pending.shift();
    const at = this.pending.findIndex((p) => p.id === id);
    if (at < 0) {
      console.error(`modbit-client: an ack for command ${id.slice(0, 8)} matches no pending command (pending: ${this.pending.map((p) => p.type).join(", ") || "none"}); ignored`);
      return undefined;
    }
    return this.pending.splice(at, 1)[0];
  }

  private fail(reason: string): void {
    if (this.closed) return;
    this.closed = true;
    for (const p of this.pending.splice(0)) p.reject(new ProtocolError("DISCONNECTED", reason));
    this.socket.destroy();
    this.onClose?.(reason);
  }

  close(): void {
    this.fail("closed by client");
  }

  /** Session lease generations this client holds (docs/13 fencing). */
  private leases = new Map<string, bigint>();

  command(commandType: string, payload: Uint8Array, commandId: Uint8Array = freshId(), expectedGeneration?: bigint, sessionId?: string): Promise<CommandAck> {
    if (this.closed) return Promise.reject(new ProtocolError("DISCONNECTED", "client closed"));
    // `sessionId` names the session the caller acts in: the Core refuses a command on a task of another session (WRONG_SESSION).
    const envelope = create(CommandEnvelopeSchema, { commandId: { value: commandId }, commandType, schemaVersion: 1, payload, ...(expectedGeneration !== undefined ? { expectedGeneration } : {}), ...(sessionId ? { sessionId: { value: unhex(sessionId) } } : {}) });
    return new Promise((resolve, reject) => {
      this.pending.push({ resolve, reject, id: hex(commandId), type: commandType });
      this.socket.write(encodeFrame({ body: { case: "command", value: envelope } }));
    });
  }

  async createSession(commandId?: Uint8Array): Promise<{ sessionId: string; offset: bigint }> {
    const ack = await this.command("CreateSession", toBinary(CreateSessionSchema, create(CreateSessionSchema, {})), commandId);
    const r = fromBinary(SessionCreatedSchema, ack.result);
    return { sessionId: hex(r.sessionId?.value ?? new Uint8Array()), offset: r.offset };
  }

  /** Become the session's single mutation owner; returns the new generation. */
  async acquireSessionLease(sessionId: string, owner: string): Promise<bigint> {
    const payload = toBinary(AcquireSessionLeaseSchema, create(AcquireSessionLeaseSchema, { sessionId: { value: unhex(sessionId) }, owner }));
    const ack = await this.command("AcquireSessionLease", payload);
    const r = fromBinary(SessionLeaseAcquiredSchema, ack.result);
    this.leases.set(sessionId, r.leaseGeneration);
    return r.leaseGeneration;
  }

  /**
   * Join the session's lease in force (docs/13 fencing; the CLI's reference
   * behavior): a reconnecting client presents the generation the Core
   * records, and acquires a new one only when none exists. Acquiring afresh
   * would fence out the run this same person is waiting on.
   */
  async joinSessionLease(sessionId: string, owner: string): Promise<bigint> {
    const snapshot = await this.getSessionSnapshot(sessionId);
    if (snapshot.leaseGeneration > 0n) {
      this.leases.set(sessionId, snapshot.leaseGeneration);
      return snapshot.leaseGeneration;
    }
    return this.acquireSessionLease(sessionId, owner);
  }

  leaseGeneration(sessionId: string): bigint | undefined {
    return this.leases.get(sessionId);
  }

  /** Create a task; with `issueUrl` (PX-010) the origin is `forge_issue` and the Core reads the issue first — an unreadable one is refused and no task exists. */
  async createTask(sessionId: string, goalText: string, commandId?: Uint8Array, workspaceRoot = "", issueUrl?: string, options: TaskOptions = {}): Promise<{ taskId: string; offset: bigint; replayed: boolean; goalText: string }> {
    const preference = preferenceInit(options);
    const payload = toBinary(
      CreateTaskSchema,
      create(CreateTaskSchema, {
        sessionId: { value: unhex(sessionId) },
        goalText,
        // PX-100: the caller's profile and mode, named; the Core derives the
        // posture. `local_trusted` is the default profile as it always was.
        executionProfile: options.executionProfile ?? "local_trusted",
        mode: options.mode ?? 0,
        isolation: options.isolation === "WORKTREE" ? TaskIsolation.WORKTREE : TaskIsolation.UNSPECIFIED,
        ...(preference ? { preference } : {}),
        origin: issueUrl ? "forge_issue" : this.origin,
        workspaceRoot,
        issueUrl: issueUrl ?? "",
      }),
    );
    const ack = await this.command("CreateTask", payload, commandId, this.leases.get(sessionId), sessionId);
    const r = fromBinary(TaskCreatedSchema, ack.result);
    return { taskId: hex(r.taskId?.value ?? new Uint8Array()), offset: r.offset, replayed: ack.status === CommandStatus.REPLAYED, goalText: r.goalText };
  }

  async getSessionSnapshot(sessionId: string): Promise<SessionSnapshot> {
    const ack = await this.command("GetSessionSnapshot", toBinary(GetSessionSnapshotSchema, create(GetSessionSnapshotSchema, { sessionId: { value: unhex(sessionId) } })));
    return fromBinary(SessionSnapshotSchema, ack.result);
  }

  /** REQ-EV-0151 / 0275: every open attention item of a session, derived by
   *  the Core from canonical unresolved state. */
  async attention(sessionId: string): Promise<AttentionView> {
    const ack = await this.command("GetAttention", toBinary(GetAttentionSchema, create(GetAttentionSchema, { sessionId: { value: unhex(sessionId) } })));
    return fromBinary(AttentionViewSchema, ack.result);
  }

  /** PX-042: one page of a task's conversation, projected by the Core from the
   *  log. `afterRow` is the cursor (the previous page's `nextAfterRow`); pass the
   *  first page's `asOfOffset` back as `asOfOffset` so every page sees one log.
   *  Assistant text still streaming arrives as `assistant_stream` events on the
   *  subscription; a row of phase COMPLETED is the finished message. */
  async getTranscript(
    taskId: string,
    opts: { density?: TranscriptDensity; afterRow?: number; limit?: number; asOfOffset?: bigint } = {},
  ): Promise<TranscriptPage> {
    const payload = toBinary(
      GetTranscriptSchema,
      create(GetTranscriptSchema, {
        taskId: { value: unhex(taskId) },
        density: opts.density ?? TranscriptDensity.COMPACT,
        afterRow: opts.afterRow ?? 0,
        limit: opts.limit ?? 0,
        asOfOffset: opts.asOfOffset ?? 0n,
      }),
    );
    const ack = await this.command("GetTranscript", payload);
    return fromBinary(TranscriptPageSchema, ack.result);
  }

  /**
   * The task's work graph (REQ-PX-200, DR-PX-2026-11-11-021 MWS-06): the steps of its plan with the state the Core holds for each
   * (PENDING, READY, ACTIVE, BLOCKED, DONE, FAILED, CANCELLED), a projection of the task's log. A read: nothing is leased or changed.
   */
  async getWorkGraph(taskId: string): Promise<WorkGraphView> {
    const payload = toBinary(GetWorkGraphSchema, create(GetWorkGraphSchema, { taskId: { value: unhex(taskId) } }));
    const ack = await this.command("GetWorkGraph", payload);
    return fromBinary(WorkGraphViewSchema, ack.result);
  }

  /** The task's plan versions as the Core recorded them (REQ-PX-200): the outcome each states, who wrote it and the versions turns ran under. A read. */
  async getPlan(taskId: string): Promise<PlanView> {
    const payload = toBinary(GetPlanSchema, create(GetPlanSchema, { taskId: { value: unhex(taskId) } }));
    const ack = await this.command("GetPlan", payload);
    return fromBinary(PlanViewSchema, ack.result);
  }

  /** PX-042: the header of every task of a session; the status class is the Core's. */
  async getAgentHeaders(sessionId: string, includeArchived = false): Promise<AgentHeaders> {
    const payload = toBinary(
      GetAgentHeadersSchema,
      create(GetAgentHeadersSchema, { sessionId: { value: unhex(sessionId) }, includeArchived }),
    );
    const ack = await this.command("GetAgentHeaders", payload);
    return fromBinary(AgentHeadersSchema, ack.result);
  }

  /** PX-042: full-text search over the conversations of one session. The Core's index is a projection of the
   *  log; a hit names the transcript row (`rowId`) the snippet came from. Snippets are plain text, never instructions. */
  async searchConversations(
    sessionId: string,
    query: string,
    opts: { limit?: number; maxSnippets?: number; includeArchived?: boolean; taskId?: string } = {},
  ): Promise<ConversationSearchResults> {
    const payload = toBinary(
      SearchConversationsSchema,
      create(SearchConversationsSchema, {
        sessionId: { value: unhex(sessionId) },
        query,
        limit: opts.limit ?? 0,
        maxSnippets: opts.maxSnippets ?? 0,
        includeArchived: opts.includeArchived ?? false,
        taskId: opts.taskId ? { value: unhex(opts.taskId) } : undefined,
      }),
    );
    const ack = await this.command("SearchConversations", payload);
    return fromBinary(ConversationSearchResultsSchema, ack.result);
  }

  /** PX-042: the person has seen the task's conversation up to `upToOffset` (0 = all of it). Idempotent by `commandId`. */
  async markRead(sessionId: string, taskId: string, upToOffset = 0n, commandId?: Uint8Array): Promise<ReadMarked> {
    const payload = toBinary(MarkReadSchema, create(MarkReadSchema, { taskId: { value: unhex(taskId) }, upToOffset }));
    const ack = await this.command("MarkRead", payload, commandId, this.leases.get(sessionId), sessionId);
    return fromBinary(ReadMarkedSchema, ack.result);
  }

  /** PX-042: archive (or, with `archived = false`, undo archiving) a task's conversation. A running task is refused with TASK_RUNNING. */
  async archiveTask(sessionId: string, taskId: string, archived = true, commandId?: Uint8Array): Promise<TaskArchived> {
    const payload = toBinary(ArchiveTaskSchema, create(ArchiveTaskSchema, { taskId: { value: unhex(taskId) }, archived }));
    const ack = await this.command("ArchiveTask", payload, commandId, this.leases.get(sessionId), sessionId);
    return fromBinary(TaskArchivedSchema, ack.result);
  }

  async contextInspector(taskId: string): Promise<ContextInspectorView> {
    const ack = await this.command(
      "GetContextInspector",
      toBinary(GetContextInspectorSchema, create(GetContextInspectorSchema, { taskId: { value: unhex(taskId) } })),
    );
    return fromBinary(ContextInspectorViewSchema, ack.result);
  }

  async setTaskSelection(
    sessionId: string,
    taskId: string,
    sel: { paths: string[]; symbol: string; lineStart: number; lineEnd: number; reviewHunks: string[]; source: string },
  ): Promise<{ offset: string }> {
    const payload = toBinary(
      SetTaskSelectionSchema,
      create(SetTaskSelectionSchema, { taskId: { value: unhex(taskId) }, ...sel }),
    );
    const ack = await this.command("SetTaskSelection", payload, undefined, this.leases.get(sessionId), sessionId);
    const r = fromBinary(TaskSelectionRecordedSchema, ack.result);
    return { offset: r.offset.toString() };
  }

  async taskEconomics(taskId: string): Promise<TaskEconomicsView> {
    const ack = await this.command(
      "GetTaskEconomics",
      toBinary(GetTaskEconomicsSchema, create(GetTaskEconomicsSchema, { taskId: { value: unhex(taskId) } })),
    );
    return fromBinary(TaskEconomicsViewSchema, ack.result);
  }
  /**
   * One session's telemetry, cost and SLO picture, aggregated by the Core
   * from its log when asked (M10.1): task states, tool outcomes, the usage
   * ledger by model and task, cold and warm SLO figures, recent failures.
   */
  async dashboard(sessionId: string): Promise<DashboardView> {
    const ack = await this.command(
      "GetDashboard",
      toBinary(GetDashboardSchema, create(GetDashboardSchema, { sessionId: { value: unhex(sessionId) } })),
    );
    return fromBinary(DashboardViewSchema, ack.result);
  }

  /**
   * Compare a provider invoice sample (`modbit.invoice-sample/1`) with the
   * task's canonical usage, row by provider request id, within a tolerance
   * in basis points (IMP-EV-0032). Read-only.
   */
  async reconcileInvoice(taskId: string, invoiceJson: string, toleranceBp: number): Promise<InvoiceReconciliationView> {
    const ack = await this.command(
      "ReconcileInvoice",
      toBinary(ReconcileInvoiceSchema, create(ReconcileInvoiceSchema, { taskId: { value: unhex(taskId) }, invoiceJson, toleranceBp })),
    );
    return fromBinary(InvoiceReconciliationViewSchema, ack.result);
  }


  async listLanguages(): Promise<LanguageList> {
    const ack = await this.command("ListLanguages", toBinary(ListLanguagesSchema, create(ListLanguagesSchema, {})));
    return fromBinary(LanguageListSchema, ack.result);
  }

  async getRecoveryReport(): Promise<RecoveryReport> {
    const ack = await this.command("GetRecoveryReport", toBinary(GetRecoveryReportSchema, create(GetRecoveryReportSchema, {})));
    return fromBinary(RecoveryReportSchema, ack.result);
  }

  /** The endpoints the Core has, with whether each has a credential; never the credential. */
  async listProviders(): Promise<{ endpoint: string; model: string; credentialAvailable: boolean }[]> {
    const ack = await this.command("ListModels", toBinary(ListModelsSchema, create(ListModelsSchema, {})));
    const r = fromBinary(ModelListSchema, ack.result);
    return r.models.map((m) => ({ endpoint: m.endpoint, model: m.model, credentialAvailable: m.credentialAvailable }));
  }

  /** REQ-PX-022: hand the Core a provider credential. Main is the only
   *  process that ever holds it in the clear; the Core keeps it in memory. */
  async configureProvider(provider: string, apiKey: string, baseUrl = ""): Promise<{ endpoint: string; credentialAvailable: boolean; models: string[] }> {
    const payload = toBinary(ConfigureProviderSchema, create(ConfigureProviderSchema, { provider, apiKey, baseUrl }));
    const ack = await this.command("ConfigureProvider", payload);
    const r = fromBinary(ProviderConfiguredSchema, ack.result);
    return { endpoint: r.endpoint, credentialAvailable: r.credentialAvailable, models: r.models };
  }

  /** The live test call that confirms a provider (docs/39 step 2). */
  async probeModel(endpoint: string, model: string): Promise<{ status: string; text: string; errorCode: string; errorMessage: string }> {
    const payload = toBinary(ProbeModelSchema, create(ProbeModelSchema, { endpoint, model, prompt: "Reply with the single word pong.", withTools: false, timeoutMs: 20_000n }));
    const ack = await this.command("ProbeModel", payload);
    const r = fromBinary(ModelProbedSchema, ack.result);
    return { status: r.status, text: r.text, errorCode: r.errorCode, errorMessage: r.errorMessage };
  }

  /**
   * A diagnostics package for a session, narrowed to a task (IMP-EV-0142,
   * docs/71): build, health, integrity, event ranges and chain heads, a
   * metadata-only trace, recent error codes, provider health, lease states.
   * Redacted and sealed by the Core; payloads only with `includeContent`.
   */
  async exportDiagnostics(
    sessionId: string,
    taskId?: string,
    includeContent = false,
  ): Promise<{ packageJson: string; digest: string; redactions: number; aggregates: number; traceLines: number }> {
    const payload = toBinary(
      ExportDiagnosticsSchema,
      create(ExportDiagnosticsSchema, {
        sessionId: { value: unhex(sessionId) },
        taskId: taskId ? { value: unhex(taskId) } : undefined,
        includeContent,
      }),
    );
    const ack = await this.command("ExportDiagnostics", payload);
    const r = fromBinary(DiagnosticsExportedSchema, ack.result);
    return {
      packageJson: r.packageJson,
      digest: r.digest,
      redactions: Number(r.redactions),
      aggregates: Number(r.aggregates),
      traceLines: Number(r.traceLines),
    };
  }

  /** Replay a diagnostics package's evidence metadata against this Core's log. */
  async verifyDiagnostics(
    packageJson: string,
  ): Promise<{ verified: boolean; digestOk: boolean; aggregatesChecked: number; mismatches: string[] }> {
    const payload = toBinary(VerifyDiagnosticsSchema, create(VerifyDiagnosticsSchema, { packageJson }));
    const ack = await this.command("VerifyDiagnostics", payload);
    const r = fromBinary(DiagnosticsVerifiedSchema, ack.result);
    return { verified: r.verified, digestOk: r.digestOk, aggregatesChecked: Number(r.aggregatesChecked), mismatches: r.mismatches };
  }

  /** M8.7's handoff bundle for a task: the task parks; the bundle holds no secret value. */
  async exportHandoff(sessionId: string, taskId: string, outDir: string): Promise<{ bundleDir: string; manifestHash: string; parts: string[] }> {
    const payload = toBinary(ExportHandoffSchema, create(ExportHandoffSchema, { taskId: { value: unhex(taskId) }, outDir }));
    const ack = await this.command("ExportHandoff", payload, undefined, this.leases.get(sessionId), sessionId);
    const r = fromBinary(HandoffExportedSchema, ack.result);
    return { bundleDir: r.bundleDir, manifestHash: r.manifestHash, parts: r.parts };
  }

  /**
   * REQ-PX-049: the person is quitting. The Core runs the session's
   * `session_end` hooks to completion (each under its own timeout), journals
   * every run, and records whether the running tasks resume on reopen. The
   * answer lists each hook run, so the host can show a failure.
   */
  async endSession(sessionId: string, resumeOnReopen: boolean): Promise<{ hooks: { taskId: string; hook: string; outcome: string; durationMs: bigint; detail: string }[]; resumeTasks: string[]; offset: bigint }> {
    const payload = toBinary(EndSessionSchema, create(EndSessionSchema, { sessionId: { value: unhex(sessionId) }, resumeOnReopen }));
    const ack = await this.command("EndSession", payload, undefined, this.leases.get(sessionId), sessionId);
    const r = fromBinary(SessionEndedViewSchema, ack.result);
    return {
      hooks: r.hooks.map((h) => ({ taskId: hex(h.taskId?.value ?? new Uint8Array()), hook: h.hook, outcome: h.outcome, durationMs: h.durationMs, detail: h.detail })),
      resumeTasks: r.resumeTasks.map((t) => hex(t.value)),
      offset: r.offset,
    };
  }

  /** Explicit, scoped repository trust (docs/39 step 3). */
  async trustRepository(sessionId: string, workspaceRoot: string): Promise<{ offset: string }> {
    const payload = toBinary(TrustRepositorySchema, create(TrustRepositorySchema, { sessionId: { value: unhex(sessionId) }, workspaceRoot, scope: "repository" }));
    const ack = await this.command("TrustRepository", payload, undefined, this.leases.get(sessionId), sessionId);
    const r = fromBinary(RepositoryTrustedSchema, ack.result);
    return { offset: r.offset.toString() };
  }

  /** Starter tasks for the detected stack (docs/39 step 4). */
  async listStarterTasks(workspaceRoot: string): Promise<{ stacks: string[]; tasks: { id: string; title: string; goalText: string; stack: string }[] }> {
    const payload = toBinary(ListStarterTasksSchema, create(ListStarterTasksSchema, { workspaceRoot }));
    const ack = await this.command("ListStarterTasks", payload);
    const r = fromBinary(StarterTaskListSchema, ack.result);
    return { stacks: r.stacks, tasks: r.tasks.map((t) => ({ id: t.id, title: t.title, goalText: t.goalText, stack: t.stack })) };
  }

  /** Start a run; `options` carries the objective, effort and service tier (PX-100) and a manual pin as `endpoint` and `model`. */
  async startTask(sessionId: string, taskId: string, options: StartOptions = {}): Promise<{ runId: string; resumed: boolean; endpoint: string; model: string }> {
    const payload = toBinary(
      StartTaskSchema,
      create(StartTaskSchema, {
        taskId: { value: unhex(taskId) },
        endpoint: options.endpoint ?? "",
        model: options.model ?? "",
        skills: options.skills ?? [],
        ...preferenceField(options),
      }),
    );
    const ack = await this.command("StartTask", payload, undefined, this.leases.get(sessionId), sessionId);
    const r = fromBinary(TaskRunStartedSchema, ack.result);
    return { runId: hex(r.runId?.value ?? new Uint8Array()), resumed: r.resumed, endpoint: r.endpoint, model: r.model };
  }

  /**
   * PX-051: change the task's mode. The client names the mode and nothing
   * else; the Core derives the posture, enforces it at the Capability Kernel
   * from the run's next round boundary, and refuses an unknown mode, a task
   * that has ended and a stale lease with typed errors (a `RejectedError` here).
   */
  async setTaskMode(sessionId: string, taskId: string, mode: TaskMode, reason = ""): Promise<TaskModeChanged> {
    const payload = toBinary(SetTaskModeSchema, create(SetTaskModeSchema, { taskId: { value: unhex(taskId) }, mode, reason }));
    const ack = await this.command("SetTaskMode", payload, undefined, this.leases.get(sessionId), sessionId);
    return fromBinary(TaskModeChangedSchema, ack.result);
  }

  /**
   * PX-053: record the task's execution preference (objective, effort,
   * service tier, or a manual pin where the policy allows it) as a patch.
   * The answer says when the router reads it and what routing did with it —
   * with no signed registry, DIRECT and the typed reason.
   */
  async setExecutionPreference(sessionId: string, taskId: string, preference: PreferenceOptions): Promise<ExecutionPreferenceSet> {
    const payload = toBinary(
      SetExecutionPreferenceSchema,
      create(SetExecutionPreferenceSchema, {
        taskId: { value: unhex(taskId) },
        preference: {
          objective: preference.objective ?? 0,
          effort: preference.effort ?? "",
          serviceTier: preference.serviceTier ?? "",
          pinEndpoint: preference.pin?.endpoint ?? "",
          pinModel: preference.pin?.model ?? "",
          clearPin: preference.clearPin ?? false,
        },
      }),
    );
    const ack = await this.command("SetExecutionPreference", payload, undefined, this.leases.get(sessionId), sessionId);
    return fromBinary(ExecutionPreferenceSetSchema, ack.result);
  }

  /** The task's mode, the posture in force, its preference and what routing did with it. */
  async taskPosture(taskId: string): Promise<TaskPostureView> {
    const ack = await this.command("GetTaskPosture", toBinary(GetTaskPostureSchema, create(GetTaskPostureSchema, { taskId: { value: unhex(taskId) } })));
    return fromBinary(TaskPostureViewSchema, ack.result);
  }

  /** REQ-EV-0190: normalize a channel attachment through the Core's media pipeline (bytes stay in the Core by digest). */
  async ingestAttachment(sessionId: string, taskId: string, filename: string, data: Uint8Array): Promise<{ attachmentId: string; kind: string; mime: string; contentRef: string; offset: string; replayed: boolean }> {
    const payload = toBinary(IngestAttachmentSchema, create(IngestAttachmentSchema, { taskId: { value: unhex(taskId) }, filename, channel: "desktop", data }));
    const ack = await this.command("IngestAttachment", payload, undefined, this.leases.get(sessionId), sessionId);
    const r = fromBinary(AttachmentIngestedSchema, ack.result);
    return { attachmentId: r.attachmentId, kind: r.kind, mime: r.mime, contentRef: r.contentRef, offset: r.offset.toString(), replayed: r.replayed };
  }

  async getReviewBundle(taskId: string): Promise<ReviewBundle> {
    const ack = await this.command("GetReviewBundle", toBinary(GetReviewBundleSchema, create(GetReviewBundleSchema, { taskId: { value: unhex(taskId) } })));
    return fromBinary(ReviewBundleSchema, ack.result);
  }

  async getCodeView(taskId: string, path: string, expectedFileRevision = ""): Promise<CodeViewModel> {
    const ack = await this.command("GetCodeView", toBinary(GetCodeViewSchema, create(GetCodeViewSchema, { taskId: { value: unhex(taskId) }, path, expectedFileRevision })));
    return fromBinary(CodeViewModelSchema, ack.result);
  }

  /** REQ-PX-048: a directory of the task's workspace, read through the path policy (refused: OUTSIDE_ROOT, PROTECTED, NOT_FOUND). */
  async listWorkspaceDir(taskId: string, path = ""): Promise<WorkspaceDirListing> {
    const ack = await this.command("ListWorkspaceDir", toBinary(ListWorkspaceDirSchema, create(ListWorkspaceDirSchema, { taskId: { value: unhex(taskId) }, path })));
    return fromBinary(WorkspaceDirListingSchema, ack.result);
  }

  /** REQ-PX-048: one file of the task's workspace; binary and oversized files come back with a typed status and no content. */
  async readWorkspaceFile(taskId: string, path: string): Promise<WorkspaceFileView> {
    const ack = await this.command("ReadWorkspaceFile", toBinary(ReadWorkspaceFileSchema, create(ReadWorkspaceFileSchema, { taskId: { value: unhex(taskId) }, path })));
    return fromBinary(WorkspaceFileViewSchema, ack.result);
  }

  /** The effect receipts of one task (with the whole chain's validity). */
  async effectReceipts(taskId: string): Promise<EffectReceiptList> {
    const ack = await this.command("GetEffectReceipts", toBinary(GetEffectReceiptsSchema, create(GetEffectReceiptsSchema, { taskId: { value: unhex(taskId) } })));
    return fromBinary(EffectReceiptListSchema, ack.result);
  }

  async decideReview(sessionId: string, taskId: string, decision: "ACCEPT" | "RETURN", rejected: { path: string; index: number }[], note: string, expectedWorkspaceRevision: bigint): Promise<ReviewDecided> {
    const payload = toBinary(DecideReviewSchema, create(DecideReviewSchema, { taskId: { value: unhex(taskId) }, decision, rejected: rejected.map((r) => ({ path: r.path, index: r.index })), note, expectedWorkspaceRevision }));
    const ack = await this.command("DecideReview", payload, undefined, this.leases.get(sessionId), sessionId);
    return fromBinary(ReviewDecidedSchema, ack.result);
  }

  /**
   * Ask the agent to fix one finding of the isolated reviewer's latest result (REQ-PX-214). `resultDigest` is the digest of the result the
   * person was looking at; the Core refuses (RESULT_CHANGED) when the latest result is another. The Core queues one input that names this
   * finding only, and refuses an unknown or dismissed finding (UNKNOWN_FINDING, FINDING_DISMISSED) and an unreadable result (RESULT_UNREADABLE).
   */
  async fixReviewFinding(sessionId: string, taskId: string, findingId: string, resultDigest: string): Promise<ReviewFindingFixQueued> {
    const payload = toBinary(FixReviewFindingSchema, create(FixReviewFindingSchema, { taskId: { value: unhex(taskId) }, findingId, resultDigest }));
    const ack = await this.command("FixReviewFinding", payload, undefined, this.leases.get(sessionId), sessionId);
    return fromBinary(ReviewFindingFixQueuedSchema, ack.result);
  }

  /** Set one finding of the reviewer's latest result aside, recording who and why on the task's log (REQ-PX-214). The reason is required. */
  async dismissReviewFinding(sessionId: string, taskId: string, findingId: string, resultDigest: string, reason: string): Promise<ReviewFindingDismissal> {
    const payload = toBinary(DismissReviewFindingSchema, create(DismissReviewFindingSchema, { taskId: { value: unhex(taskId) }, findingId, resultDigest, reason }));
    const ack = await this.command("DismissReviewFinding", payload, undefined, this.leases.get(sessionId), sessionId);
    return fromBinary(ReviewFindingDismissalSchema, ack.result);
  }

  /** PX-005: a one-hunk direct edit through the Core's ChangeTransaction; the renderer keeps no buffer. */
  async applyUserPatch(sessionId: string, taskId: string, p: { path: string; old: string; new: string; expectedWorkspaceRevision: bigint; expectedFileRevision: string }): Promise<UserPatchAppliedAck> {
    const payload = toBinary(ApplyUserPatchSchema, create(ApplyUserPatchSchema, { taskId: { value: unhex(taskId) }, path: p.path, old: p.old, new: p.new, expectedWorkspaceRevision: p.expectedWorkspaceRevision, expectedFileRevision: p.expectedFileRevision, source: "review" }));
    const ack = await this.command("ApplyUserPatch", payload, undefined, this.leases.get(sessionId), sessionId);
    return fromBinary(UserPatchAppliedAckSchema, ack.result);
  }

  async listApprovals(sessionId: string): Promise<ApprovalList> {
    const ack = await this.command("ListApprovals", toBinary(ListApprovalsSchema, create(ListApprovalsSchema, { sessionId: { value: unhex(sessionId) } })));
    return fromBinary(ApprovalListSchema, ack.result);
  }

  /**
   * Decide a protected effect. The decision names the intent hash the person
   * saw (PX-001, docs/29): the Core refuses INTENT_MISMATCH for any other,
   * so a stale approval view can never approve a different effect.
   */
  async resolveApproval(sessionId: string, approvalId: string, approve: boolean, reason: string, intentHash: string, commandId?: Uint8Array): Promise<ApprovalResolvedAck> {
    const payload = toBinary(ResolveApprovalSchema, create(ResolveApprovalSchema, { approvalId: { value: unhex(approvalId) }, approve, reason, intentHash }));
    const ack = await this.command("ResolveApproval", payload, commandId, this.leases.get(sessionId), sessionId);
    return fromBinary(ApprovalResolvedAckSchema, ack.result);
  }

  /**
   * PX-007: open (or update) the task's pull request from the accepted
   * candidate. The first call returns APPROVAL_PENDING with the approval
   * that binds the push and the POST; after the approval is resolved the
   * same call (same revision) returns OPENED/UPDATED — or DENIED, which
   * leaves the branch local. Every attempt is a receipt in the log.
   */
  async openPullRequest(sessionId: string, taskId: string, expectedCandidateRevision: bigint, opts: { base?: string; title?: string; remote?: string; update?: boolean } = {}): Promise<PullRequestAck> {
    const fields = { taskId: { value: unhex(taskId) }, expectedCandidateRevision, base: opts.base ?? "", title: opts.title ?? "", remote: opts.remote ?? "" };
    const payload = opts.update ? toBinary(UpdatePullRequestSchema, create(UpdatePullRequestSchema, fields)) : toBinary(OpenPullRequestSchema, create(OpenPullRequestSchema, fields));
    const ack = await this.command(opts.update ? "UpdatePullRequest" : "OpenPullRequest", payload, undefined, this.leases.get(sessionId), sessionId);
    return fromBinary(PullRequestAckSchema, ack.result);
  }

  /**
   * PX-127: ask the Core to read the forge's check runs for the commit its
   * pull request carries and record them as evidence with provenance `ci`
   * (never a verification result). The client makes no forge call: the
   * Core reads with its own token under the task's lease.
   */
  async ingestCiResults(sessionId: string, taskId: string): Promise<CiResultsIngested> {
    const payload = toBinary(IngestCiResultsSchema, create(IngestCiResultsSchema, { taskId: { value: unhex(taskId) } }));
    const ack = await this.command("IngestCiResults", payload, undefined, this.leases.get(sessionId), sessionId);
    return fromBinary(CiResultsIngestedSchema, ack.result);
  }

  /**
   * PX-211: ask the Core to read the task's pull request again (state and
   * checks) through the forge adapter and record what it said. The client
   * makes no forge call. With the session's archive-after-merge preference
   * on, the read that first finds the request merged archives the task.
   */
  async refreshPullRequest(sessionId: string, taskId: string): Promise<PullRequestRefreshed> {
    const payload = toBinary(RefreshPullRequestSchema, create(RefreshPullRequestSchema, { taskId: { value: unhex(taskId) } }));
    const ack = await this.command("RefreshPullRequest", payload, undefined, this.leases.get(sessionId), sessionId);
    return fromBinary(PullRequestRefreshedSchema, ack.result);
  }

  /**
   * PX-212: turn auto-fix on or off for one task. With it on, a failing check
   * the Core reads or a review comment its ingestion accepts queues one repair
   * input and asks for the task's turn through the ordinary start; the task's
   * run mode decides as for any turn. The same value again records nothing.
   */
  async setAutoFix(sessionId: string, taskId: string, enabled: boolean): Promise<AutoFixState> {
    const payload = toBinary(SetAutoFixSchema, create(SetAutoFixSchema, { taskId: { value: unhex(taskId) }, enabled }));
    const ack = await this.command("SetAutoFix", payload, undefined, this.leases.get(sessionId), sessionId);
    return fromBinary(AutoFixStateSchema, ack.result);
  }

  /**
   * PX-213: ask for (or withdraw) merge when ready on a task's pull request.
   * Once a read finds its checks passed, the Core raises the approval of
   * `forge.pr.merge` bound to that head and method; only a person's decision
   * on that approval merges. The same request again records nothing.
   */
  async setMergeWhenReady(sessionId: string, taskId: string, enabled: boolean, method: string): Promise<MergeWhenReadyState> {
    const payload = toBinary(SetMergeWhenReadySchema, create(SetMergeWhenReadySchema, { taskId: { value: unhex(taskId) }, enabled, method }));
    const ack = await this.command("SetMergeWhenReady", payload, undefined, this.leases.get(sessionId), sessionId);
    return fromBinary(MergeWhenReadyStateSchema, ack.result);
  }

  /** PX-211: the session's archive-after-merge preference (off until set). */
  async pullRequestPreferences(sessionId: string): Promise<PullRequestPreferences> {
    const payload = toBinary(GetPullRequestPreferencesSchema, create(GetPullRequestPreferencesSchema, { sessionId: { value: unhex(sessionId) } }));
    const ack = await this.command("GetPullRequestPreferences", payload);
    return fromBinary(PullRequestPreferencesSchema, ack.result);
  }

  /** PX-211: set the session's archive-after-merge preference; the same value again records nothing. */
  async setPullRequestPreferences(sessionId: string, archiveAfterMerge: boolean): Promise<PullRequestPreferences> {
    const payload = toBinary(SetPullRequestPreferencesSchema, create(SetPullRequestPreferencesSchema, { sessionId: { value: unhex(sessionId) }, archiveAfterMerge }));
    const ack = await this.command("SetPullRequestPreferences", payload, undefined, this.leases.get(sessionId), sessionId);
    return fromBinary(PullRequestPreferencesSchema, ack.result);
  }

  /** PX-127: ask the Core to read the pull request's comments; allowed authors' comments addressed to Modbit become untrusted steering. */
  async ingestReviewComments(sessionId: string, taskId: string): Promise<ReviewCommentsIngestedView> {
    const payload = toBinary(IngestReviewCommentsSchema, create(IngestReviewCommentsSchema, { taskId: { value: unhex(taskId) } }));
    const ack = await this.command("IngestReviewComments", payload, undefined, this.leases.get(sessionId), sessionId);
    return fromBinary(ReviewCommentsIngestedViewSchema, ack.result);
  }

  async taskAssurance(taskId: string): Promise<TaskAssuranceView> {
    const ack = await this.command("GetTaskAssurance", toBinary(GetTaskAssuranceSchema, create(GetTaskAssuranceSchema, { taskId: { value: unhex(taskId) } })));
    return fromBinary(TaskAssuranceViewSchema, ack.result);
  }

  /**
   * PX-004: hand the Core what the editor's language services see, bound to
   * the workspace revision and the per-file content hashes they were computed
   * on. Evidence for context and the verification plan's inputs — never a
   * verification result. The Core refuses another revision (STALE_REVISION)
   * and a malformed batch (MALFORMED).
   */
  async submitExternalDiagnostics(
    sessionId: string,
    taskId: string,
    batch: {
      source: string;
      sourceVersion: string;
      workspaceRevision: bigint;
      diagnostics: { path: string; lineStart: number; charStart: number; lineEnd: number; charEnd: number; severity: "error" | "warning" | "information" | "hint"; code?: string; message: string; fileRevision: string }[];
    },
    commandId?: Uint8Array,
  ): Promise<ExternalDiagnosticsAck> {
    const payload = toBinary(
      SubmitExternalDiagnosticsSchema,
      create(SubmitExternalDiagnosticsSchema, {
        taskId: { value: unhex(taskId) },
        source: batch.source,
        sourceVersion: batch.sourceVersion,
        workspaceRevision: batch.workspaceRevision,
        diagnostics: batch.diagnostics.map((d) => ({ path: d.path, lineStart: d.lineStart, charStart: d.charStart, lineEnd: d.lineEnd, charEnd: d.charEnd, severity: d.severity, code: d.code ?? "", message: d.message, fileRevision: d.fileRevision })),
      }),
    );
    const ack = await this.command("SubmitExternalDiagnostics", payload, commandId, this.leases.get(sessionId), sessionId);
    return fromBinary(ExternalDiagnosticsAckSchema, ack.result);
  }

  /** Steer, collect for, or follow up a task (REQ-EV-0191): durable input the loop applies at its next boundary. */
  async queueInput(sessionId: string, taskId: string, text: string, mode: "STEER" | "COLLECT" | "FOLLOW_UP" | "DEFAULT" = "STEER", inputId = hex(freshId()), commandId?: Uint8Array): Promise<{ sequence: bigint; offset: bigint }> {
    const payload = toBinary(QueueInputSchema, create(QueueInputSchema, { taskId: { value: unhex(taskId) }, inputId, mode, text }));
    // A caller that keeps the command id (derived from the input id) makes a retry replay instead of writing the record twice.
    const ack = await this.command("QueueInput", payload, commandId, this.leases.get(sessionId), sessionId);
    const r = fromBinary(InputQueuedSchema, ack.result);
    return { sequence: r.sequence, offset: r.offset };
  }

  // ---- PX-050 / PX-054..056: the composer's typed reads and commands ----

  /** The task's queue in dispatch order, with whether a loop is draining it. */
  async listQueuedInputs(taskId: string, includeSettled = false): Promise<QueuedInputList> {
    const ack = await this.command("ListQueuedInputs", toBinary(ListQueuedInputsSchema, create(ListQueuedInputsSchema, { taskId: { value: unhex(taskId) }, includeSettled })));
    return fromBinary(QueuedInputListSchema, ack.result);
  }

  /** Change a queued input's text, mode or model before it is dispatched; an empty field keeps what is recorded. */
  async editQueuedInput(sessionId: string, taskId: string, inputId: string, change: { text?: string; mode?: string; model?: string }): Promise<QueuedInputChanged> {
    const payload = toBinary(EditQueuedInputSchema, create(EditQueuedInputSchema, { taskId: { value: unhex(taskId) }, inputId, text: change.text ?? "", mode: change.mode ?? "", model: change.model ?? "" }));
    const ack = await this.command("EditQueuedInput", payload, undefined, this.leases.get(sessionId), sessionId);
    return fromBinary(QueuedInputChangedSchema, ack.result);
  }

  async removeQueuedInput(sessionId: string, taskId: string, inputId: string, reason = ""): Promise<QueuedInputChanged> {
    const payload = toBinary(RemoveQueuedInputSchema, create(RemoveQueuedInputSchema, { taskId: { value: unhex(taskId) }, inputId, reason }));
    const ack = await this.command("RemoveQueuedInput", payload, undefined, this.leases.get(sessionId), sessionId);
    return fromBinary(QueuedInputChangedSchema, ack.result);
  }

  /** Move a queued input before another; an empty `beforeInputId` moves it to the end. */
  async reorderQueuedInput(sessionId: string, taskId: string, inputId: string, beforeInputId = ""): Promise<QueuedInputChanged> {
    const payload = toBinary(ReorderQueuedInputSchema, create(ReorderQueuedInputSchema, { taskId: { value: unhex(taskId) }, inputId, beforeInputId }));
    const ack = await this.command("ReorderQueuedInput", payload, undefined, this.leases.get(sessionId), sessionId);
    return fromBinary(QueuedInputChangedSchema, ack.result);
  }

  /** Send one queued input now: a typed interrupt-and-replace. The same `interruptId` interrupts once. */
  async sendQueuedInputNow(sessionId: string, taskId: string, inputId: string, interruptId = "", reason = ""): Promise<InterruptAccepted> {
    const payload = toBinary(SendQueuedInputNowSchema, create(SendQueuedInputNowSchema, { taskId: { value: unhex(taskId) }, inputId, interruptId, reason }));
    const ack = await this.command("SendQueuedInputNow", payload, undefined, this.leases.get(sessionId), sessionId);
    return fromBinary(InterruptAcceptedSchema, ack.result);
  }

  /** Stop: end the current turn at the next safe point and pause the run. Nothing is dispatched. */
  async interruptTask(sessionId: string, taskId: string, interruptId = "", reason = ""): Promise<InterruptAccepted> {
    const payload = toBinary(InterruptTaskSchema, create(InterruptTaskSchema, { taskId: { value: unhex(taskId) }, interruptId, reason }));
    const ack = await this.command("InterruptTask", payload, undefined, this.leases.get(sessionId), sessionId);
    return fromBinary(InterruptAcceptedSchema, ack.result);
  }

  /** What plain Enter does while a turn runs and what Send now does, in the Core's words. An empty field keeps what is recorded. */
  async setSendBehavior(sessionId: string, taskId: string, whileRunning = "", sendNow = ""): Promise<SendBehaviorView> {
    const payload = toBinary(SetSendBehaviorSchema, create(SetSendBehaviorSchema, { taskId: { value: unhex(taskId) }, whileRunning, sendNow }));
    const ack = await this.command("SetSendBehavior", payload, undefined, this.leases.get(sessionId), sessionId);
    return fromBinary(SendBehaviorViewSchema, ack.result);
  }

  async sendBehavior(taskId: string): Promise<SendBehaviorView> {
    const ack = await this.command("GetSendBehavior", toBinary(GetSendBehaviorSchema, create(GetSendBehaviorSchema, { taskId: { value: unhex(taskId) } })));
    return fromBinary(SendBehaviorViewSchema, ack.result);
  }

  /** An ephemeral question answered from a bounded snapshot of the task; it touches neither the task's state nor its log. */
  async askSideQuestion(taskId: string, text: string): Promise<SideAnswer> {
    const ack = await this.command("AskSideQuestion", toBinary(AskSideQuestionSchema, create(AskSideQuestionSchema, { taskId: { value: unhex(taskId) }, text })));
    return fromBinary(SideAnswerSchema, ack.result);
  }

  /**
   * One suggested next message for a task whose turn has ended with nothing queued (REQ-PX-210): one bounded model call over a snapshot,
   * charged to the task, that appends nothing to the task's log. The Core refuses with a typed code (TURN_RUNNING, INPUT_QUEUED,
   * BUDGET_EXHAUSTED, BUDGET_WOULD_EXCEED, COST_UNMETERED, SUGGESTIONS_OFF, ...) instead of calling when one is not wanted or not affordable.
   * Each call is a new command: a suggestion is kept nowhere, so a repeated command id is refused rather than replayed.
   */
  async suggestNextPrompt(sessionId: string, taskId: string): Promise<NextPromptSuggestion> {
    const payload = toBinary(SuggestNextPromptSchema, create(SuggestNextPromptSchema, { taskId: { value: unhex(taskId) } }));
    const ack = await this.command("SuggestNextPrompt", payload, undefined, this.leases.get(sessionId), sessionId);
    return fromBinary(NextPromptSuggestionSchema, ack.result);
  }

  /** The variants each model offers and whether it may be pinned (PX-056); the picker lists them and computes nothing. */
  async listModelVariants(taskId?: string): Promise<ModelVariantList> {
    const payload = toBinary(ListModelVariantsSchema, create(ListModelVariantsSchema, taskId ? { taskId: { value: unhex(taskId) } } : {}));
    const ack = await this.command("ListModelVariants", payload);
    return fromBinary(ModelVariantListSchema, ack.result);
  }

  // ---- M7.1 browser session and host bridge (docs/22) ----

  /** Open a browser session for a task (its control lease starts with the agent). Requires the session lease. */
  async openBrowserSession(sessionId: string, taskId: string): Promise<{ browserSessionId: string; partition: string; controller: string; leaseGeneration: bigint; offset: bigint }> {
    const ack = await this.command("OpenBrowserSession", toBinary(OpenBrowserSessionSchema, create(OpenBrowserSessionSchema, { taskId: { value: unhex(taskId) } })), undefined, this.leases.get(sessionId), sessionId);
    const r = fromBinary(BrowserSessionOpenedSchema, ack.result);
    return { browserSessionId: hex(r.browserSessionId?.value ?? new Uint8Array()), partition: r.partition, controller: r.controller, leaseGeneration: r.leaseGeneration, offset: r.offset };
  }

  /** Attach this connection as the session's host: BrowserHostRequest frames arrive on `onBrowserRequest` from now on. */
  async attachBrowserHost(browserSessionId: string, host: { hostKind: string; partition: string; sandboxed: boolean; contextIsolated: boolean; nodeIntegration: boolean; taskId: string }): Promise<{ leaseGeneration: bigint; offset: bigint }> {
    const { taskId, ...rest } = host;
    const ack = await this.command("AttachBrowserHost", toBinary(AttachBrowserHostSchema, create(AttachBrowserHostSchema, { browserSessionId: { value: unhex(browserSessionId) }, taskId: { value: unhex(taskId) }, ...rest })));
    const r = fromBinary(BrowserHostAttachedSchema, ack.result);
    return { leaseGeneration: r.leaseGeneration, offset: r.offset };
  }

  /** Answer one BrowserHostRequest (the response is modbit-browser's HostResponse as JSON). */
  async respondBrowserHost(requestId: string, response: unknown): Promise<{ delivered: boolean }> {
    const ack = await this.command("BrowserHostResponse", toBinary(BrowserHostResponseSchema, create(BrowserHostResponseSchema, { requestId, responseJson: JSON.stringify(response) })));
    return { delivered: fromBinary(BrowserHostRespondedSchema, ack.result).delivered };
  }

  /**
   * PX-122: tell the Core the page changed on its own (the host's mutation
   * observer, already folded into one bounded notice). The Core reads the
   * page again and journals the delta; nothing is acted on.
   */
  async browserHostNotice(browserSessionId: string, notice: { change_seq: number; kind: string; added?: number; removed?: number; attributes?: number; text?: number; focus?: boolean; frame?: string | null; coalesced?: number }): Promise<{ accepted: boolean; changeSeq: bigint; notices: bigint }> {
    const ack = await this.command("BrowserHostNotice", toBinary(BrowserHostNoticeSchema, create(BrowserHostNoticeSchema, { browserSessionId: { value: unhex(browserSessionId) }, noticeJson: JSON.stringify(notice) })));
    const r = fromBinary(BrowserHostNoticedSchema, ack.result);
    return { accepted: r.accepted, changeSeq: r.changeSeq, notices: r.notices };
  }

  /** PX-121, PX-122: the runtime state of a browser session (the unknown-outcome latch, the page kind, the observer's counters, the known-state map). */
  async browserRuntime(browserSessionId: string, taskId?: string): Promise<BrowserRuntimeView> {
    const ack = await this.command("GetBrowserRuntime", toBinary(GetBrowserRuntimeSchema, create(GetBrowserRuntimeSchema, { browserSessionId: { value: unhex(browserSessionId) }, ...(taskId ? { taskId: { value: unhex(taskId) } } : {}) })));
    return fromBinary(BrowserRuntimeViewSchema, ack.result);
  }

  async browserSession(browserSessionId: string, taskId?: string): Promise<BrowserSessionView> {
    const ack = await this.command("GetBrowserSession", toBinary(GetBrowserSessionSchema, create(GetBrowserSessionSchema, { browserSessionId: { value: unhex(browserSessionId) }, ...(taskId ? { taskId: { value: unhex(taskId) } } : {}) })));
    return fromBinary(BrowserSessionViewSchema, ack.result);
  }

  /** M7.6: hand control of the session to the person (`USER`) or back to the agent (`AGENT`); the lease generation moves on every hand-over. */
  async setBrowserControl(sessionId: string, browserSessionId: string, taskId: string, controller: "AGENT" | "USER"): Promise<{ controller: string; leaseGeneration: bigint; changed: boolean; offset: bigint }> {
    const ack = await this.command("SetBrowserControl", toBinary(SetBrowserControlSchema, create(SetBrowserControlSchema, { browserSessionId: { value: unhex(browserSessionId) }, controller, taskId: { value: unhex(taskId) } })), undefined, this.leases.get(sessionId), sessionId);
    const r = fromBinary(BrowserControlChangedSchema, ack.result);
    return { controller: r.controller, leaseGeneration: r.leaseGeneration, changed: r.changed, offset: r.offset };
  }

  /** M7.8 (docs/22 "Credentials"): register a credential the host holds —
   *  handle, label, origin, account name; never the secret — so the Core can
   *  offer it to the agent by handle and bind a fill to its origin. */
  async registerBrowserCredential(c: { handle: string; label: string; origin: string; username: string }): Promise<{ handle: string; origin: string }> {
    const ack = await this.command("RegisterBrowserCredential", toBinary(RegisterBrowserCredentialSchema, create(RegisterBrowserCredentialSchema, c)));
    const r = fromBinary(BrowserCredentialRegisteredSchema, ack.result);
    return { handle: r.handle, origin: r.origin };
  }

  async forgetBrowserCredential(handle: string): Promise<{ existed: boolean }> {
    const ack = await this.command("ForgetBrowserCredential", toBinary(ForgetBrowserCredentialSchema, create(ForgetBrowserCredentialSchema, { handle })));
    return { existed: fromBinary(BrowserCredentialForgottenSchema, ack.result).existed };
  }

  async closeBrowserSession(sessionId: string, browserSessionId: string): Promise<{ offset: bigint }> {
    const ack = await this.command("CloseBrowserSession", toBinary(CloseBrowserSessionSchema, create(CloseBrowserSessionSchema, { browserSessionId: { value: unhex(browserSessionId) } })), undefined, this.leases.get(sessionId), sessionId);
    return { offset: fromBinary(BrowserSessionClosedSchema, ack.result).offset };
  }

  /** IMP-EV-0085 (session.control): block every new effect in the session and revoke its leases; the reason is on the log. */
  async emergencyStop(sessionId: string, reason: string): Promise<{ leasesRevoked: number; offset: bigint }> {
    const ack = await this.command("EmergencyStop", toBinary(EmergencyStopSchema, create(EmergencyStopSchema, { sessionId: { value: unhex(sessionId) }, reason })), undefined, this.leases.get(sessionId), sessionId);
    const r = fromBinary(EmergencyStoppedSchema, ack.result);
    return { leasesRevoked: r.leasesRevoked, offset: r.offset };
  }

  /** Cancel a task: the run stops at its next safe boundary; the task's events record it. Requires the session lease. */
  async cancelTask(sessionId: string, taskId: string): Promise<{ wasRunning: boolean }> {
    const ack = await this.command("CancelTask", toBinary(CancelTaskSchema, create(CancelTaskSchema, { taskId: { value: unhex(taskId) } })), undefined, this.leases.get(sessionId), sessionId);
    return { wasRunning: fromBinary(TaskCancelRequestedSchema, ack.result).wasRunning };
  }

  /** REQ-EV-0222: answer the agent's typed question; the run resumes with StartTask. */
  async respondToQuestion(sessionId: string, taskId: string, questionId: string, optionId: string, text: string): Promise<{ questionId: string; alreadyAnswered: boolean }> {
    const payload = toBinary(RespondToQuestionSchema, create(RespondToQuestionSchema, { taskId: { value: unhex(taskId) }, questionId, optionId, text }));
    const ack = await this.command("RespondToQuestion", payload, undefined, this.leases.get(sessionId), sessionId);
    const r = fromBinary(QuestionRespondedSchema, ack.result);
    return { questionId: r.questionId, alreadyAnswered: r.alreadyAnswered };
  }

  async taskStatus(taskId: string): Promise<TaskStatus> {
    const ack = await this.command("GetTaskStatus", toBinary(GetTaskStatusSchema, create(GetTaskStatusSchema, { taskId: { value: unhex(taskId) } })));
    return fromBinary(TaskStatusSchema, ack.result);
  }

  // ---- PX-043 / PX-099 terminal stream and registry (docs/21) ----

  /** The background terminals of every task (or one): owner, state, start, running timer, replay window. The same for every client. */
  async listTerminals(taskId?: string): Promise<TerminalList> {
    const payload = toBinary(ListTerminalsSchema, create(ListTerminalsSchema, taskId ? { taskId: { value: unhex(taskId) } } : {}));
    const ack = await this.command("ListTerminals", payload);
    return fromBinary(TerminalListSchema, ack.result);
  }

  /**
   * Attach to a terminal from a cursor: frames follow on `onTerminalFrame`.
   * Rejections are typed: SESSION_NOT_OWNED, CURSOR_EXPIRED (message names
   * oldest_cursor), CURSOR_BEYOND_HEAD, LEASE_HELD. With `takeInputLease` the
   * person holds the terminal's input lease (the agent's shell.input is then
   * refused INPUT_LEASED); that needs the session lease.
   */
  async attachTerminal(sessionId: string, taskId: string, terminalId: string, afterCursor: bigint, opts: { windowBytes?: bigint; takeInputLease?: boolean; stealInputLease?: boolean } = {}): Promise<TerminalAttached> {
    const payload = toBinary(
      AttachTerminalSchema,
      create(AttachTerminalSchema, { taskId: { value: unhex(taskId) }, sessionId: terminalId, afterCursor, windowBytes: opts.windowBytes ?? 0n, takeInputLease: opts.takeInputLease ?? false, stealInputLease: opts.stealInputLease ?? false }),
    );
    const ack = await this.command("AttachTerminal", payload, undefined, opts.takeInputLease ? this.leases.get(sessionId) : undefined);
    return fromBinary(TerminalAttachedSchema, ack.result);
  }

  /** Tell the Core the output up to `cursor` was consumed; it may send that much more. */
  async ackTerminal(attachId: string, cursor: bigint): Promise<bigint> {
    const ack = await this.command("AckTerminal", toBinary(AckTerminalSchema, create(AckTerminalSchema, { attachId, cursor })));
    return fromBinary(TerminalAckedSchema, ack.result).ackedCursor;
  }

  /** End the attachment (the process is untouched); returns the cursor to resume from. */
  async detachTerminal(attachId: string): Promise<TerminalDetached> {
    const ack = await this.command("DetachTerminal", toBinary(DetachTerminalSchema, create(DetachTerminalSchema, { attachId })));
    return fromBinary(TerminalDetachedSchema, ack.result);
  }

  /** Take or give back the input lease of an attachment. Requires the session lease. */
  async setTerminalInput(sessionId: string, attachId: string, hold: boolean, steal = false): Promise<TerminalInputSet> {
    const ack = await this.command("SetTerminalInput", toBinary(SetTerminalInputSchema, create(SetTerminalInputSchema, { attachId, hold, steal })), undefined, this.leases.get(sessionId), sessionId);
    return fromBinary(TerminalInputSetSchema, ack.result);
  }

  /** Resize the terminal to the viewer's size. Requires the session lease. */
  async resizeTerminal(sessionId: string, attachId: string, rows: number, cols: number): Promise<TerminalResizeDone> {
    const ack = await this.command("ResizeTerminal", toBinary(ResizeTerminalSchema, create(ResizeTerminalSchema, { attachId, rows, cols })), undefined, this.leases.get(sessionId), sessionId);
    return fromBinary(TerminalResizeDoneSchema, ack.result);
  }

  /**
   * Open a terminal of the person's own in the task's workspace (PX-048): the Core picks the shell, has the Capability Kernel
   * decide it, and starts it on a PTY in the broker. The same `commandId` opens one terminal. Typed refusals: NO_WORKSPACE,
   * PROFILE_UNSUPPORTED, TOO_MANY_TERMINALS, STALE_LEASE, and the kernel's own code (MODE_POSTURE, EMERGENCY_STOP, ...).
   */
  async openTerminal(sessionId: string, taskId: string, rows: number, cols: number, commandId?: Uint8Array): Promise<TerminalOpened> {
    const payload = toBinary(OpenTerminalSchema, create(OpenTerminalSchema, { taskId: { value: unhex(taskId) }, rows, cols }));
    const ack = await this.command("OpenTerminal", payload, commandId, this.leases.get(sessionId), sessionId);
    return fromBinary(TerminalOpenedSchema, ack.result);
  }

  /**
   * A person's keystrokes (at most 64 KiB) into a terminal of their own: the kernel decides each write, and the attachment must
   * hold the input lease (LEASE_REQUIRED otherwise). An agent's terminal refuses them, AGENT_TERMINAL_READ_ONLY, whoever holds
   * its lease (DR-PX-2026-10-03-007). Requires the session lease.
   */
  async writeTerminal(sessionId: string, attachId: string, data: Uint8Array): Promise<TerminalWritten> {
    const ack = await this.command("WriteTerminal", toBinary(WriteTerminalSchema, create(WriteTerminalSchema, { attachId, data })), undefined, this.leases.get(sessionId), sessionId);
    return fromBinary(TerminalWrittenSchema, ack.result);
  }

  /**
   * PX-052: the slash menu's inventory. `skills` is the skill registry with
   * trust and provenance; `slash` is the typed union (skills, extension
   * commands, subagent profiles) in menu order — built-in entries, then
   * `slashDividerAt` marks the divider, then the rest alphabetically. With a
   * task, its project and extension scopes are included. Metadata only.
   */
  async listSkills(taskId?: string, sessionId?: string): Promise<SkillList> {
    const payload = toBinary(ListSkillsSchema, create(ListSkillsSchema, taskId ? { taskId: { value: unhex(taskId) } } : {}));
    const ack = await this.command("ListSkills", payload);
    void sessionId;
    return fromBinary(SkillListSchema, ack.result);
  }

  /**
   * PX-043: stop a task's background terminal (the tray's kill control). The
   * Core fences it by the session lease, has the Capability Kernel decide it
   * under the task's lease, ends the process, and records who and why on the
   * task as a typed event that wakes the agent once. The same `commandId`
   * kills once. Typed refusals: SESSION_NOT_OWNED, UNKNOWN_SESSION,
   * STALE_LEASE, and the kernel's own code (MODE_POSTURE, EMERGENCY_STOP, ...).
   */
  async killTerminal(sessionId: string, taskId: string, terminalId: string, reason = "", commandId?: Uint8Array): Promise<TerminalKilled> {
    const payload = toBinary(KillTerminalSchema, create(KillTerminalSchema, { taskId: { value: unhex(taskId) }, sessionId: terminalId, reason }));
    const ack = await this.command("KillTerminal", payload, commandId, this.leases.get(sessionId), sessionId);
    return fromBinary(TerminalKilledSchema, ack.result);
  }

  subscribe(sessionId: string, afterOffset: bigint): void {
    this.socket.write(encodeFrame({ body: { case: "subscribe", value: create(SubscribeEventsSchema, { sessionId: { value: unhex(sessionId) }, afterOffset }) } }));
  }
}

// Re-exported for callers that build ids without importing the schema package.
export { ClientKind, CommandAckSchema, IdSchema };
