/**
 * The connected agent list (REQ-PX-046): the Core's header projection kept
 * current by events, search over conversations through the Core's index,
 * pins, archive with a confirmation for a running task and an undo that lasts
 * longer than the 8 s the spec asks for, and the selection that moves to the
 * nearest remaining sibling. Every effect is a typed preload call; the status
 * class of a row is the Core's and is never recomputed here.
 */
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { Button, Dialog, trays } from "@modbit/ui";
import type { AgentHeaderView, ConversationSearchView } from "../../shared/conversation-types.ts";
import { AgentListView } from "./agent-list-view.tsx";
import type { Density } from "@modbit/design-tokens";
import { deleteView, listItems, nearestSibling, passes, pin as pinTask, saveView, unpin as unpinTask, visibleTaskIds, type FactField, type Filters, type Grouping, type RowDetails, type RowFacts, type SortKey, type StoredView, type SubtitleField } from "./list-model.ts";
import { currentListPrefs, subscribeListPrefs, updateListPrefs, type ListPrefs } from "./prefs.ts";
import { useAgents } from "./use-agents.ts";
import { NewProjectDialog, RenameProjectDialog, SaveViewDialog } from "../projects/project-dialogs.tsx";
import { archiveProject as archiveProjectWithUndo } from "../projects/archive-project.ts";
import { newViewId, refusalSentence, workspaceChoices } from "../projects/project-model.ts";
import type { ProjectsState } from "../projects/use-projects.ts";
import { mergeArchiveWatcher } from "../apps/pull-request-model.ts";

/** The undo stays at least this long (AFW-B08: not less than 8 s). */
export const UNDO_MS = 12_000;
const SEARCH_DEBOUNCE_MS = 250;

/** What the open task's title menu can do through the list (MWS-05): the list owns pins, the archive confirmation and its undo. */
export interface TaskActions {
  pins: readonly string[];
  pin: (taskId: string) => void;
  unpin: (taskId: string) => void;
  archive: (taskId: string) => void;
}

export interface AgentListProps {
  sessionId: string | null;
  connected: boolean;
  selectedTaskId: string | null;
  /** Opens a task's conversation; `rowId` scrolls to the row a search hit came from. */
  onSelect: (taskId: string | null, rowId?: string) => void;
  /** Tells the shell the list's current numbers (for the summary line and the palette). */
  onHeaders?: ((n: { total: number; attention: number }) => void) | undefined;
  /** Tells the shell the headers themselves (the open task's worktree and where it runs). */
  onHeaderList?: ((headers: readonly AgentHeaderView[]) => void) | undefined;
  /** What each task is doing and needs, from its card and the Core's attention view. */
  facts?: ReadonlyMap<string, RowFacts> | undefined;
  /** The Core's projects (PX-063), read once by the shell and shared with the project page. */
  projects?: ProjectsState | undefined;
  selectedProjectId?: string | null | undefined;
  /** Opens a project's page in the centre region. */
  onOpenProject?: ((projectId: string) => void) | undefined;
  /** A project left the list (archived or renamed away): the page showing it is told. */
  onProjectArchived?: ((projectId: string, archived: boolean) => void) | undefined;
  /** Child task to parent task, as the session model learned it from the Core's events: a child is listed under its parent. */
  parents?: ReadonlyMap<string, string> | undefined;
  /** The shell's density: the rows are laid out with its heights. */
  density?: Density | undefined;
  /** Opens the search over tasks, commands and settings. */
  onSearch?: (() => void) | undefined;
  /** Starts a new task in a group's folder. */
  onNewTaskIn?: ((root: string) => void) | undefined;
  /** Hands the shell the list's pin and archive, for the open task's title menu; null when the list goes away. */
  onTaskActions?: ((actions: TaskActions | null) => void) | undefined;
  /** Opens a task in split view (MWS-11, REQ-PX-204): Alt+click on a row and the preview card. */
  onSplit?: ((taskId: string) => void) | undefined;
  /** The two tasks side by side while split view is open. */
  splitIds?: readonly string[] | undefined;
}

export function AgentList({ onSplit, splitIds, sessionId, connected, selectedTaskId, onSelect, onHeaders, onHeaderList, facts, projects, selectedProjectId = null, onOpenProject, onProjectArchived, parents, density, onSearch, onNewTaskIn, onTaskActions }: AgentListProps) {
  // REQ-PX-208: the window's one copy of the list's preferences, shared with Settings' Appearance (agents/prefs.ts).
  const [prefs, setPrefs] = useState<ListPrefs>(currentListPrefs);
  useEffect(() => {
    setPrefs(currentListPrefs());
    return subscribeListPrefs(setPrefs);
  }, []);
  const update = useCallback((f: (p: ListPrefs) => ListPrefs) => updateListPrefs(f), []);
  const agents = useAgents(sessionId, prefs.filters.showArchived, connected);
  const [note, setNote] = useState<string | null>(null);
  const [query, setQuery] = useState("");
  const [search, setSearch] = useState<{ state: "idle" | "searching" | "done" | "error"; results: ConversationSearchView | null; error: string | null }>({ state: "idle", results: null, error: null });
  const [confirmStop, setConfirmStop] = useState<{ taskId: string; title: string } | null>(null);
  const [newProject, setNewProject] = useState(false);
  const [renaming, setRenaming] = useState<string | null>(null);
  const [savingView, setSavingView] = useState(false);
  const [focusRequest, setFocusRequest] = useState<{ taskId: string; n: number } | null>(null);
  const [nowMs, setNowMs] = useState(() => Date.now());
  const undoTimers = useRef(new Map<string, ReturnType<typeof setTimeout>>());

  // Relative ages move on; the list does not need to be exact to the second.
  useEffect(() => {
    const t = setInterval(() => setNowMs(Date.now()), 30_000);
    return () => clearInterval(t);
  }, []);
  useEffect(() => setNowMs(Date.now()), [agents.refreshedAt]);

  useEffect(() => {
    onHeaders?.({ total: agents.headers.length, attention: agents.headers.filter((h) => h.statusClass === "NEEDS_ATTENTION").length });
  }, [agents.headers, onHeaders]);
  useEffect(() => onHeaderList?.(agents.headers), [agents.headers, onHeaderList]);
  // A list that is not on screen reads nothing: the shell must not go on showing what it last read (the details rail then reads the header itself).
  useEffect(() => () => onHeaderList?.([]), [onHeaderList]);

  useEffect(() => {
    if (!note) return;
    const t = setTimeout(() => setNote(null), 7000);
    return () => clearTimeout(t);
  }, [note]);

  // Search: the Core's index serves headers and bodies; a newer query supersedes an older one.
  const seq = useRef(0);
  useEffect(() => {
    const q = query.trim();
    if (!q || !sessionId) {
      seq.current++;
      setSearch({ state: "idle", results: null, error: null });
      return;
    }
    setSearch((s) => ({ ...s, state: "searching" }));
    const mine = ++seq.current;
    const t = setTimeout(() => {
      window.modbit
        .searchConversations(sessionId, q, { limit: 30, maxSnippets: 3, includeArchived: prefs.filters.showArchived })
        .then((results) => {
          if (mine === seq.current) setSearch({ state: "done", results, error: null });
        })
        .catch((e: Error) => {
          if (mine === seq.current) setSearch({ state: "error", results: null, error: e.message.replace(/^Error invoking remote method '[^']*': (Error: )?/, "") });
        });
    }, SEARCH_DEBOUNCE_MS);
    return () => clearTimeout(t);
  }, [query, sessionId, prefs.filters.showArchived]);

  const collapsed = useMemo(() => new Set(prefs.collapsed[prefs.grouping] ?? []), [prefs.collapsed, prefs.grouping]);

  /** The rows as the person sees them, for the sibling an archive hands the selection to. */
  const order = useCallback(() => {
    const visible = agents.headers.filter((h) => passes(h, prefs.filters));
    return visibleTaskIds(listItems({ headers: visible, projects: projects?.projects ?? [], grouping: prefs.grouping, pins: prefs.pins, collapsed, nowMs: Date.now(), sort: prefs.sort, showArchived: prefs.filters.showArchived, parents }));
  }, [agents.headers, projects?.projects, prefs.filters, prefs.grouping, prefs.pins, prefs.sort, collapsed, parents]);

  const dismissUndo = useCallback((taskId: string) => {
    const id = `archive:${taskId}`;
    const t = undoTimers.current.get(id);
    if (t) clearTimeout(t);
    undoTimers.current.delete(id);
    trays.dismiss(id);
  }, []);
  useEffect(() => {
    const timers = undoTimers.current;
    return () => {
      for (const t of timers.values()) clearTimeout(t);
      timers.clear();
    };
  }, []);

  // REQ-PX-211: the Core archived a task because its pull request merged and the preference is on: the same notice and Undo as an
  // archive made here (the Core's record is the archive; Undo is the ordinary ArchiveTask with archived = false).
  // One watcher for the window's life: it must remember the read that came before the archive across re-renders.
  const headersRef = useRef(agents.headers);
  headersRef.current = agents.headers;
  const agentsRef = useRef(agents);
  agentsRef.current = agents;
  const mergedRef = useRef<ReturnType<typeof mergeArchiveWatcher> | null>(null);
  useEffect(() => {
    if (!sessionId) return;
    const merged = (mergedRef.current ??= mergeArchiveWatcher());
    return window.modbit.onEvent((raw) => {
      const taskId = merged(raw);
      if (!taskId) return;
      const id = `archive:${taskId}`;
      if (undoTimers.current.has(id)) return;
      const title = headersRef.current.find((h) => h.taskId === taskId)?.title || "the task";
      trays.present({
        id,
        tone: "info",
        title: `Archived “${title}”`,
        body: "Its pull request merged and archive after merge is on. It is hidden from the list, not deleted.",
        actions: [
          {
            id: "undo",
            label: "Undo",
            primary: true,
            run: () => {
              void agentsRef.current.restore(taskId).then((u) => {
                if (u.ok) dismissUndo(taskId);
                else setNote(`Could not undo: ${u.message}`);
              });
            },
          },
        ],
      });
      undoTimers.current.set(id, setTimeout(() => dismissUndo(taskId), UNDO_MS));
    });
  }, [sessionId, dismissUndo]);

  const doArchive = useCallback(
    async (taskId: string, title: string, stopFirst: boolean) => {
      if (!sessionId) return;
      const sibling = nearestSibling(order(), taskId);
      try {
        // A running task is cancelled first, as its own recorded event; the Core then archives it.
        if (stopFirst) await window.modbit.cancelTask(sessionId, taskId);
      } catch (e) {
        setNote(`Could not stop “${title}”: ${(e as Error).message.replace(/^Error invoking remote method '[^']*': (Error: )?/, "")}`);
        return;
      }
      const r = await agents.archive(taskId);
      if (!r.ok) {
        setNote(`Could not archive “${title}”: ${r.message}`);
        return;
      }
      if (selectedTaskId === taskId) onSelect(sibling);
      if (sibling) setFocusRequest((f) => ({ taskId: sibling, n: (f?.n ?? 0) + 1 }));
      const id = `archive:${taskId}`;
      trays.present({
        id,
        tone: "info",
        title: `Archived “${title}”`,
        body: stopFirst ? "The run was stopped first. Undo restores the conversation; it does not restart the run." : "It is hidden from the list, not deleted.",
        actions: [
          {
            id: "undo",
            label: "Undo",
            primary: true,
            run: () => {
              void agents.restore(taskId).then((u) => {
                if (u.ok) {
                  dismissUndo(taskId);
                  setFocusRequest((f) => ({ taskId, n: (f?.n ?? 0) + 1 }));
                } else setNote(`Could not undo: ${u.message}`);
              });
            },
          },
        ],
      });
      undoTimers.current.set(id, setTimeout(() => dismissUndo(taskId), UNDO_MS));
    },
    [sessionId, order, agents, selectedTaskId, onSelect, dismissUndo],
  );

  const requestArchive = useCallback(
    (taskId: string) => {
      const h = agents.headers.find((x) => x.taskId === taskId);
      if (!h) return;
      if (h.taskState.toLowerCase() === "running") setConfirmStop({ taskId, title: h.title || "this task" });
      else void doArchive(taskId, h.title || "task", false);
    },
    [agents.headers, doArchive],
  );

  // ---- projects (PX-063/064): every change is a Core command; the list shows what the Core's next read says.
  const projectName = (id: string) => projects?.projects.find((x) => x.projectId === id)?.name ?? "the project";
  const addToProject = useCallback(
    async (taskId: string, projectId: string) => {
      if (!sessionId || !projects) return;
      const title = agents.headers.find((h) => h.taskId === taskId)?.title || "the task";
      try {
        await projects.addMember(sessionId, projectId, taskId);
        setNote(null);
        agents.refresh();
      } catch (e) {
        // The Core's typed refusal, as it said it; nothing on the list changed.
        setNote(refusalSentence(`Could not add “${title}” to “${projectName(projectId)}”`, e));
      }
    },
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [sessionId, projects, agents],
  );
  const removeFromProject = useCallback(
    async (taskId: string, projectId: string) => {
      if (!sessionId || !projects) return;
      const title = agents.headers.find((h) => h.taskId === taskId)?.title || "the task";
      try {
        await projects.removeMember(sessionId, projectId, taskId);
        setNote(null);
        agents.refresh();
      } catch (e) {
        setNote(refusalSentence(`Could not remove “${title}” from “${projectName(projectId)}”`, e));
      }
    },
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [sessionId, projects, agents],
  );
  const archiveProject = useCallback(
    async (projectId: string, archived: boolean) => {
      if (!sessionId || !projects) return;
      await archiveProjectWithUndo(projects, sessionId, projectId, projectName(projectId), archived, {
        onError: setNote,
        onChanged: (id, a) => {
          onProjectArchived?.(id, a);
          agents.refresh();
        },
      });
    },
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [sessionId, projects, agents, onProjectArchived],
  );
  const renamingProject = renaming ? (projects?.projects.find((x) => x.projectId === renaming) ?? null) : null;
  const workspaces = useMemo(() => workspaceChoices(agents.headers, projects?.projects ?? [], agents.headers.find((h) => h.taskId === selectedTaskId)), [agents.headers, projects?.projects, selectedTaskId]);

  // ---- stored views: a per-viewer saved query (grouping, chips, sort).
  const applyView = useCallback((v: StoredView) => update((p) => ({ ...p, grouping: v.grouping, filters: { ...v.filters }, sort: v.sort })), [update]);
  const onSaveView = (name: string): string | null => {
    const r = saveView(prefs.views, name, { grouping: prefs.grouping, filters: prefs.filters, sort: prefs.sort }, newViewId);
    if (!r.ok) return r.message;
    update((p) => ({ ...p, views: r.views }));
    setSavingView(false);
    return null;
  };

  // A pin moves the row to another group: focus follows it there, so the keyboard is never left on a row that is gone.
  const follow = (taskId: string) => setFocusRequest((f) => ({ taskId, n: (f?.n ?? 0) + 1 }));
  const onPin = (taskId: string) => {
    const r = pinTask(prefs.pins, taskId);
    setNote(r.message);
    if (r.message) return;
    update((p) => ({ ...p, pins: r.pins }));
    follow(taskId);
  };
  const onUnpin = (taskId: string) => {
    update((p) => ({ ...p, pins: unpinTask(p.pins, taskId) }));
    follow(taskId);
  };

  // The title menu of the open task pins and archives through the same functions the rows use.
  const rowActions = useRef({ onPin, onUnpin, requestArchive });
  rowActions.current = { onPin, onUnpin, requestArchive };
  useEffect(() => {
    onTaskActions?.({ pins: prefs.pins, pin: (id) => rowActions.current.onPin(id), unpin: (id) => rowActions.current.onUnpin(id), archive: (id) => rowActions.current.requestArchive(id) });
  }, [prefs.pins, onTaskActions]);
  useEffect(() => () => onTaskActions?.(null), [onTaskActions]);

  return (
    <>
      <AgentListView
        headers={agents.headers}
        loaded={agents.loaded || !sessionId}
        error={agents.error}
        selectedId={selectedTaskId}
        pins={prefs.pins}
        grouping={prefs.grouping}
        filters={prefs.filters}
        subtitleFields={prefs.subtitle}
        facts={facts}
        factFields={prefs.facts}
        onFactFields={(f: FactField[]) => update((p) => ({ ...p, facts: f }))}
        collapsed={collapsed}
        nowMs={nowMs}
        query={query}
        search={search}
        note={note}
        focusRequest={focusRequest}
        onQuery={setQuery}
        onSelect={(id, rowId) => onSelect(id, rowId)}
        onSplit={onSplit}
        splitIds={splitIds}
        onPin={onPin}
        onUnpin={onUnpin}
        onArchive={requestArchive}
        onToggleSection={(key) => update((p) => ({ ...p, collapsed: { ...p.collapsed, [p.grouping]: (p.collapsed[p.grouping] ?? []).includes(key) ? (p.collapsed[p.grouping] ?? []).filter((k) => k !== key) : [...(p.collapsed[p.grouping] ?? []), key] } }))}
        onGrouping={(g: Grouping) => update((p) => ({ ...p, grouping: g }))}
        onFilters={(f: Filters) => update((p) => ({ ...p, filters: f }))}
        onSubtitleFields={(s: SubtitleField[]) => update((p) => ({ ...p, subtitle: s }))}
        sort={prefs.sort}
        onSort={(s: SortKey) => update((p) => ({ ...p, sort: s }))}
        viewActions={{ views: prefs.views, onApply: applyView, onSaveRequest: () => setSavingView(true), onDelete: (id) => update((p) => ({ ...p, views: deleteView(p.views, id) })) }}
        rowDetails={prefs.rowDetails}
        onRowDetails={(d: RowDetails) => update((p) => ({ ...p, rowDetails: d }))}
        parents={parents}
        density={density}
        onSearch={onSearch}
        onNewTaskIn={onNewTaskIn}
        projects={projects?.projects}
        projectActions={
          projects
            ? {
                selectedId: selectedProjectId,
                onNew: () => setNewProject(true),
                onOpen: (id) => onOpenProject?.(id),
                onRename: (id) => setRenaming(id),
                onArchive: (id) => void archiveProject(id, true),
                onRestore: (id) => void archiveProject(id, false),
                onAdd: (t, p) => void addToProject(t, p),
                onRemove: (t, p) => void removeFromProject(t, p),
              }
            : undefined
        }
      />
      {projects && (
        <>
          <NewProjectDialog
            open={newProject}
            workspaces={workspaces}
            onClose={() => setNewProject(false)}
            onCreate={async (input) => {
              if (!sessionId) throw new Error("NO_SESSION: there is no session to make the project in");
              const r = await projects.create(sessionId, input);
              setNewProject(false);
              onOpenProject?.(r.project.projectId);
            }}
          />
          <RenameProjectDialog
            project={renamingProject}
            onClose={() => setRenaming(null)}
            onRename={async (patch) => {
              if (!sessionId || !renaming) return;
              await projects.rename(sessionId, renaming, patch);
              setRenaming(null);
            }}
          />
        </>
      )}
      <SaveViewDialog open={savingView} onSave={onSaveView} onClose={() => setSavingView(false)} />
      <Dialog open={confirmStop !== null} title="Archive a running task?" role="alertdialog" onClose={() => setConfirmStop(null)} testId="archive-confirm">
        <p>
          “{confirmStop?.title}” is still running. Archiving it stops the run first, as a recorded cancellation. You can restore the conversation afterwards, but the run does not restart.
        </p>
        <div className="dialog-actions">
          <Button onClick={() => setConfirmStop(null)} data-testid="archive-confirm-cancel">
            Keep running
          </Button>
          <Button
            variant="danger"
            data-testid="archive-confirm-stop"
            onClick={() => {
              const c = confirmStop;
              setConfirmStop(null);
              if (c) void doArchive(c.taskId, c.title, true);
            }}
          >
            Stop and archive
          </Button>
        </div>
      </Dialog>
    </>
  );
}
