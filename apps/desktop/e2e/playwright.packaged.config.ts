import { defineConfig } from "@playwright/test";

// The packaged-build suites (M10.2): they need `pnpm package:dir` (or `package`) first and are kept apart from the
// checkout E2E so that run does not depend on packaging. The package under test is UNSIGNED (no code-signing
// identity, no notarization; both are the owner's), so this leg proves the package runs, not that it is signed.
//
// Besides the packaged-only specs, a representative subset of the checkout suite runs against the packaged executable:
// ui-harness `launch` reads MODBIT_E2E_PACKAGED and starts the package's own executable with no MODBIT_CORE_BIN, so the
// Core that connects is the one the package carries. The subset covers the shell and its accessibility pass, a scripted
// task run end to end, approvals across a Core restart, supervision (Core kill and recovery), the render budgets and the apps panel.
process.env.MODBIT_E2E_PACKAGED = "1";
process.env.MODBIT_EXECD_ORPHAN_GRACE_SECS ??= "5";
// REQ-PX-210: the composer asks the Core for a suggested next message when a turn ends, which is one more model request per
// turn. The suite's scripted models answer by request order or count, so the Core's own switch turns the call off for
// every spec (the Core then refuses the request and calls no model); px-210-suggestion.spec.ts turns it back on.
process.env.MODBIT_NEXT_PROMPT_SUGGESTIONS ??= "off";

// PX-048: the typed apps panel (Changes, Terminal with a live build, its older output, the person's own terminal and a renderer crash, per-task panel state, the Browser app) runs on
// the packaged build too, against the execd and Core the package carries.
// PX-063: projects run on the package too. Comparing the desktop with modbit-cli is projects-cli.spec.ts, outside the subset: a package carries no CLI.
// PX-073: the browser host's boundary (hardening, the deny list and what surrounds it, device emulation) is proven on the packaged build too.
export const PACKAGED_SUBSET = ["conversation", "approvals", "supervision", "perf-budgets", "apps-panel", "terminal-history", "terminal-renderer-restart", "changes-app", "apps-panel-state", "apps-browser", "context", "browser-hardening", "browser-boundary", "browser-emulation", "projects"];

export default defineConfig({
  testDir: ".",
  testMatch: [/packaged.*\.spec\.ts/, ...PACKAGED_SUBSET.map((n) => new RegExp(`(^|[\\\\/])${n}\\.spec\\.ts$`))],
  timeout: 180_000,
  expect: { timeout: 15_000 },
  retries: 0,
  workers: 1,
  // at-close-reporter: closeApp records each window at the end of every test; the reporter keeps that only for a test that did not pass.
  reporter: [["list"], ["json", { outputFile: "../../target/desktop-packaged-report.json" }], ["./support/at-close-reporter.ts"]],
  use: { trace: "retain-on-failure" },
});
