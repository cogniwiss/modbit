import { useEffect, useLayoutEffect, useRef, type RefObject } from "react";
import { layers } from "./layers.ts";
import { isMacPlatform, keyScopes, type KeyScope } from "./keys.ts";

/** Keeps `onClose` current without re-registering the layer on every render. */
function useLatest<T>(value: T): RefObject<T> {
  const ref = useRef(value);
  ref.current = value;
  return ref;
}

/**
 * While `open`, this component is a layer: Escape closes the innermost one. The layer is pushed in a layout effect, in the
 * same commit that puts the component on screen: a passive effect can run a task later (always for a render that is not a
 * key's own, such as a dialog opened from another effect), and an Escape that arrived in between found no layer and fell
 * through to the shell's Back while the dialog stayed open (CI run 48987642602).
 */
export function useLayer(open: boolean, id: string, modal: boolean, onClose: () => void): void {
  const latest = useLatest(onClose);
  useLayoutEffect(() => {
    if (!open) return;
    return layers.push({ id, modal, onClose: () => latest.current() });
  }, [open, id, modal, latest]);
}

/** While `active`, the scope is on the key-scope stack; pushed at commit, like a layer, so a blocking scope blocks from the first frame it is shown. */
export function useKeyScope(active: boolean, scope: KeyScope | null): void {
  const latest = useLatest(scope);
  useLayoutEffect(() => {
    if (!active || !latest.current) return;
    const s = latest.current;
    return keyScopes.push({ id: s.id, blocking: s.blocking, priority: s.priority ?? 0, resolve: (e, mac) => latest.current?.resolve(e, mac) ?? null });
  }, [active, latest]);
}

/** The window-level Escape handler: closes the innermost layer and consumes the key. Install once at the root. */
export function useEscapeLayers(): void {
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== "Escape" || e.defaultPrevented) return;
      if (layers.escape()) {
        e.preventDefault();
        e.stopImmediatePropagation();
      }
    };
    window.addEventListener("keydown", onKey, true);
    return () => window.removeEventListener("keydown", onKey, true);
  }, []);
}

const FOCUSABLE = 'a[href], button:not(:disabled), input:not(:disabled):not([type="hidden"]), select:not(:disabled), textarea:not(:disabled), [tabindex]:not([tabindex="-1"])';

export function focusables(root: HTMLElement): HTMLElement[] {
  return [...root.querySelectorAll<HTMLElement>(FOCUSABLE)].filter((el) => !el.hasAttribute("hidden") && el.getAttribute("aria-hidden") !== "true");
}

/**
 * Focus moves into the container when it opens, Tab cycles inside it, focus that anything else moves out of it is
 * brought back, and focus returns to where it was when it closes.
 */
export function useFocusTrap(ref: RefObject<HTMLElement | null>, active: boolean, initial?: RefObject<HTMLElement | null>): void {
  useEffect(() => {
    const root = ref.current;
    if (!active || !root) return;
    const previous = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    const first = initial?.current ?? focusables(root)[0] ?? root;
    first.focus({ preventScroll: true });
    // A modal keeps focus: a deferred `.focus()` queued before it opened (the home composer's goal, a page's first
    // field) must not take the keyboard from it, or typing and Enter reach the screen behind it. Another modal opened
    // above this one keeps its own focus.
    let last: HTMLElement = root.contains(document.activeElement) ? (document.activeElement as HTMLElement) : first;
    const onFocusIn = (e: FocusEvent) => {
      const t = e.target;
      if (!(t instanceof HTMLElement)) return;
      if (root.contains(t)) {
        last = t;
        return;
      }
      if (t.closest('[aria-modal="true"]')) return;
      (last.isConnected && root.contains(last) ? last : first.isConnected ? first : root).focus({ preventScroll: true });
    };
    document.addEventListener("focusin", onFocusIn, true);
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== "Tab") return;
      const items = focusables(root);
      if (items.length === 0) {
        e.preventDefault();
        root.focus();
        return;
      }
      const first = items[0]!;
      const last = items[items.length - 1]!;
      const at = document.activeElement;
      if (e.shiftKey && (at === first || !root.contains(at))) {
        e.preventDefault();
        last.focus();
      } else if (!e.shiftKey && (at === last || !root.contains(at))) {
        e.preventDefault();
        first.focus();
      }
    };
    root.addEventListener("keydown", onKey);
    return () => {
      document.removeEventListener("focusin", onFocusIn, true);
      root.removeEventListener("keydown", onKey);
      if (previous && previous.isConnected) previous.focus({ preventScroll: true });
    };
  }, [active, ref, initial]);
}

/** Calls `cb` for a pointer press outside `ref` (and outside `also`, e.g. the trigger). */
export function useOutsidePress(ref: RefObject<HTMLElement | null>, active: boolean, cb: () => void, also?: RefObject<HTMLElement | null>): void {
  const latest = useLatest(cb);
  useEffect(() => {
    if (!active) return;
    const onDown = (e: PointerEvent) => {
      const t = e.target as Node | null;
      if (t && (ref.current?.contains(t) || also?.current?.contains(t))) return;
      latest.current();
    };
    document.addEventListener("pointerdown", onDown, true);
    return () => document.removeEventListener("pointerdown", onDown, true);
  }, [active, ref, also, latest]);
}

/**
 * The window-level key dispatcher (capture phase): the innermost scope with a
 * binding for the key runs it and consumes the key, so nothing below the scope
 * (the page's own handlers, the single-letter shortcuts) also acts. Install
 * once at the root, after `useEscapeLayers`.
 */
export function useKeyDispatch(): void {
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.defaultPrevented) return;
      if (keyScopes.dispatch(e, isMacPlatform())) {
        e.preventDefault();
        e.stopImmediatePropagation();
      }
    };
    window.addEventListener("keydown", onKey, true);
    return () => window.removeEventListener("keydown", onKey, true);
  }, []);
}
