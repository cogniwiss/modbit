# Task Card — PX-045 Agent-first shell: three regions, top bar, apps-panel host, status row, palette and shortcut registry

## Identity

- Task ID: PX-045 (REQ-PX-045; owner desktop); qualification QUAL-PX-045
- Evidence tier: release-critical
- Closed to COMPLETE on 2026-10-24 after the tests below ran in CI.

## Existing-code audit

- classification now: PRODUCTION-WORKING
- new in this closing: #126 added the 1000 x 700 / 900 x 600 geometry test and the Settings-with-a-running-task test; the full desktop suite then ran green on main

## Verification

- tests: `apps/desktop/e2e/shell.spec.ts::PX-045: geometry at 1280 x 800, keyboard-resizable splits inside 210..400, persisted across a restart`, `apps/desktop/e2e/shell.spec.ts::PX-045: below a 448 centre the shell is single-pane with the 40 px rail; the list can also be collapsed`, `apps/desktop/e2e/shell.spec.ts::PX-045: at 1000 x 700 and 900 x 600 the list keeps 260, the top bar 40 and the centre stays above the single-pane threshold with nothing overflowing`, `apps/desktop/e2e/shell.spec.ts::PX-045: opening Settings with a running task neither stops nor alters the task`, `apps/desktop/e2e/shell.spec.ts::PX-045: the command palette and the shortcut registry by keyboard alone; Escape closes the innermost layer; focus returns`, `apps/desktop/e2e/shell.spec.ts::PX-045: the apps panel appears for a task with an artifact, within the geometry; per-task state and width persist; it stacks when it cannot fit`, `apps/desktop/e2e/states.spec.ts (PX-023 screen states, same suite and run)`, `apps/desktop/src/renderer/shell/shell.test.ts (layout clamp, registry conflicts)`
- re-run: CI run 40018683027.

## Limitations

- The suite drives the built Electron app against a real Core with a scripted model, not a signed packaged installer (M10.2 owns signing). The QUAL mutation checks (double-registered shortcut, unclamped panel ratio) rely on shell.test.ts and the existing conflict test; no new mutation run was retained. No gate attested.

## Evidence

- `evidence.json` and `ci-run-40018683027.json` in this directory

## Correction 2026-12-12: an open modal closes on Escape from its first commit

- Finding: QUAL-PX-208's Shortcuts sweep failed on hosted Windows (CI run 48987642602, PR #277, which does not touch this code). `/` opened the command palette and three Escapes 3–4 ms later all left it open.
- Cause: a race in the product. `/` opens the palette through the shell's navigation request, which is acted on in a passive effect, so the palette's render is a non-urgent one and its own passive effects run a task after its commit. `Dialog` pushed its layer (`useLayer`) and its blocking key scope (`useKeyScope`) in those passive effects. An Escape in that window found an empty layer stack and fell through to the shell's `back` shortcut, which consumed it without closing the palette. Hypothesis (a) holds; no stale layer (b); the consuming listener (c) only acts because the stack was empty.
- Classification before: BROKEN-DRIFTED (AFW-H01: Escape closes the innermost open layer). First missing link: the layer is registered after the layer is on screen.
- Evidence tier: release-critical (key routing of a modal). Canonical owner: the layer stack and its hooks in `packages/ui` (PX-044/045); no second key path was added.

### Built

- `packages/ui/src/hooks.ts`: `useLayer` and `useKeyScope` push in `useLayoutEffect`, in the same commit that shows the component. This applies to every dialog, menu, tray, tooltip and popover that uses them.
- `apps/desktop/e2e/layer-escape.spec.ts`: on the real app and Core, an Escape dispatched from a mutation observer at the palette's first commit closes it, for `/` and for ⌘/Ctrl+K.

### Proof (local, macOS arm64; real Core, built Electron app)

- Before: the new spec fails on the base code; a diagnostic run showed the stack `[]` and the Escape consumed by the key dispatcher.
- Mutation: `useLayer` back on `useEffect` fails the spec with the CI symptom. With the fix it passes 5 runs out of 5.
- The PX-208, PX-045 (shell), keyboard, search, inbox, review-escape and gallery-controls e2e specs pass (17 tests), as do the `packages/ui` and desktop unit suites. Logs: `escape-race-2026-12-12.txt`.

### Remaining gaps

- Hosted: PR #283 passed all 19 checks in CI run 49092067465 (desktop E2E on Windows, macOS and Ubuntu included) and was squash-merged as a60fe6d9 on 2026-12-14. `useFocusTrap` still moves focus in a passive effect: a key other than Escape typed in that window goes to the element that had focus, as before.
