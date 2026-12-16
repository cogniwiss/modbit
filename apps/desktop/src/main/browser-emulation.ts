/**
 * Device emulation of a browser view (PX-073, CUC-G04): whose it is and how it is applied. Pure logic with no Electron in it.
 *
 *  - The agent's emulation belongs to the turn it was set in. The Core says when the turn ends; a Core that went away ended it too.
 *  - The person's emulation is theirs: the agent neither replaces nor resets it, and no turn's end touches it.
 *  - The person sees either in the Browser panel and resets either there.
 *  - Metrics only (size, pixel ratio, touch). The user agent is never overridden: that method is on the deny list.
 */

export interface Device {
  width: number;
  height: number;
  device_scale_factor: number;
  mobile: boolean;
}

export interface Emulation extends Device {
  by: "AGENT" | "USER";
  /** The page has not taken it yet (it is busy, or a dialog holds it). */
  pending?: boolean;
}

/** A device as a caller sent it, or null when it is not one: the host does not take the Core's or the renderer's word for the bounds. */
export function parseDevice(v: unknown): Device | null {
  if (!v || typeof v !== "object") return null;
  const o = v as Record<string, unknown>;
  const int = (x: unknown, min: number, max: number): x is number => typeof x === "number" && Number.isInteger(x) && x >= min && x <= max;
  if (!int(o.width, 240, 2560) || !int(o.height, 240, 2560) || !int(o.device_scale_factor, 1, 3) || typeof o.mobile !== "boolean") return null;
  return { width: o.width, height: o.height, device_scale_factor: o.device_scale_factor, mobile: o.mobile };
}

export type EmulationVerdict = { ok: true } | { ok: false; code: "EMULATION_HELD_BY_USER"; message: string };

/** Whether the agent may set or drop an emulation over `current`. */
export function agentMayEmulate(current: Emulation | null): EmulationVerdict {
  if (current?.by !== "USER") return { ok: true };
  return { ok: false, code: "EMULATION_HELD_BY_USER", message: `the person set the viewport to ${current.width} by ${current.height}; nothing was changed` };
}

/** What stands once the turn is over: the agent's is gone, the person's stays. */
export function afterTurn(current: Emulation | null): Emulation | null {
  return current?.by === "USER" ? current : null;
}

/**
 * The scale the emulated page is painted at: it is fitted inside the view's own rectangle, never enlarged, so a page laid out for a
 * larger screen cannot be painted outside its place in the window.
 */
export function fitScale(d: Device, view: { width: number; height: number }): number {
  if (view.width < 1 || view.height < 1) return 1;
  return Math.min(1, view.width / d.width, view.height / d.height);
}
