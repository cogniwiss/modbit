# Task Card — PX-073 Browser control hardening: the audited gaps

## Identity

- Task ID: PX-073 (REQ-PX-073; owner browser); qualification QUAL-PX-073 / PX-E2E-073; Decision Record DR-PX-2026-10-03-008 (accepted 2026-10-05), item 5 and its Browser security paragraph.
- Evidence tier: release-critical (security boundary, host protocol, tool surface).
- Branch `feat/px-073-browser-gaps`, from `main` at e603b16f (Electron 45.7.0).
- Authorisation: item 5 names the host deny list, the per-call origin gate, certificate trust, per-task view ownership and turn-scoped emulation; the Browser security paragraph names the 60 s hold, minimal permissions, the sign-out wipe and the hidden-view cap. Nothing audited is outside it. An earlier graph note said emulation needs a Decision Record; the accepted text covers it. No webPreferences, CSP, session or menu change was made (DR-PX-2026-10-03-012, proposed, is not used).

## Existing-code audit (before any edit)

- Deny list (`guardCdp` at the one `send` funnel), per-call origin gate, certificate hold, permission denial, partition wipe, view ownership and LRU reclaim: built by the first delivery of the row, PRODUCTION-WORKING, proven only in part (below).
- Device emulation (CUC-G04): NOT-FOUND (no tool, host request, control or revert).
- Proof gaps: the deny list was only unit-tested; not every tool was tried on a disallowed or `file:` page; no camera, no real 60 s expiry, no on-disk check of cookies, service workers or caches; the cap only at a test value; no loading view; no packaged run; no retained mutation logs and no task card.

## First missing link

No request between the Core and the host could set or end an emulation. The rest was a working boundary without its qualification.

## What was built

- `browser.emulate {width, height, device_scale_factor?, mobile?}` or `{reset: true}` (`crates/tools/src/browser_feedback.rs`): an agent input under the lease, the emergency stop, the unknown-outcome latch and the origin gate. `HostRequest::Emulate`, `HostRequest::EndEmulation`, `HostResponse::Emulated` (`crates/browser`); the new typed refusal `EMULATION_HELD_BY_USER` escalates to the person. The cloud browser answers `UNSUPPORTED`.
- The Core notes that a turn emulated before the request is sent and, at the one point every run's end passes (`runtime.rs`, beside the computer runtime's `end_run`), tells the host (`BrowserSessions::end_turn`, 5 s bound).
- The host (`browser-emulation.ts`, `browser.ts`): metrics and touch only, applied in order, painted at a scale that fits the view; input and captures follow the scale; the agent's is dropped at the turn's end and when the Core is replaced; the person's is never touched by either. A page that does not take it back within 3 s loses its DevTools session, and the emulation with it.
- The Browser panel: a viewport picker, whose viewport is in force, and Reset, over one new channel (`browser:setEmulation`; bounds checked by the host; preload pin, pinned bridge list and pane-window refusal updated).
- The deny list gains the device-metrics and touch methods (TypeScript and Rust), so a raw rung cannot replace the person's viewport.

## Defects found by the new tests and fixed

- A camera or microphone request was named to the agent only as "media"; it is now "camera" or "microphone".
- A view loading its first page (nothing committed yet) was not seen as loading and could be reclaimed; the host now tracks the main-frame navigation from its start.
- An empty `MODBIT_BROWSER_HIDDEN_VIEW_CAP` was read as a cap of 0 (every hidden view reclaimed); empty now means unset, the shipped six.

## Verification

macOS arm64, Node 26, Electron 45.7.0, Playwright. The model is the repository's scripted stand-in (no provider spend); Electron main, its `WebContentsView`, the Core, the pages and the TLS server are real.

- Failing first: `red-boundary-2026-12-16.txt` is `browser-boundary.spec.ts` on the untouched product: 6 of 7 fail. Four are product gaps (no `browser.emulate`, the camera's name, the empty cap, the loading view), one is the missing raw entry, and one was the test's own (next point). The 60 s expiry passed at once: that clause lacked proof, not code. `browser-emulation.spec.ts` and the Core test were written after the first draft of the implementation, so they have no red run of their own; mutations M7 to M10, M15 and M16 are their proof.
- The sign-out case first asserted that a cancelled download's body is in no file of the partition before sign-out. Chromium's HTTP cache holds the response it fetched, so that line was removed as a wrong expectation of the test. What stays: no file is kept as a download, and after sign-out nothing of the site, that body included, is in the partition.
- Final tree: hardening, boundary, emulation and workers specs (`browser-e2e-final-2026-12-16.txt`). Neighbours, before the last assertion was added, 24/24 (`neighbours-e2e-2026-12-16.txt`).
- Packaged build (unsigned, release Core and execd inside): hardening, boundary and emulation, 16/16 (`packaged-e2e-2026-12-16.txt`); all three are now in `PACKAGED_SUBSET`. `browser-hardening.spec.ts` gained one assertion after that run; the product did not change.
- Core: `qual_px_073_an_emulation_is_an_agent_input_the_host_is_told_to_revert_when_the_turn_ends_however_it_ends` (finished while the person holds control; cancelled inside the turn; a turn that emulated nothing).
- Mutations (`mutation-check-2026-12-16.txt`): all 19 caught. M6 (a task selects another task's view) survived the first pass: `describe` refuses it again, so only the reclaim order moved. `browser-hardening.spec.ts` now asserts that order, and M6, M6b and M6c are caught.
- Changed fixture: QUAL-PX-230 compares every default request with a recording, and registering a tool adds its name to the index of deferred tools in that text. The recording is untouched; `TOOLS_ADDED` in `px_230_harness_configuration.rs` names this one insertion and its record, and the comparison is still byte for byte.

## The raw entry

`MODBIT_BROWSER_RAW_CDP_PROBE=1` installs a function in the main process that sends one method through the same funnel and deny list. Unset, nothing is installed (asserted). It is not reachable from a renderer, a page or the model.

## Limitations

- Linux and Windows have not run; the specs are written for them and CI must show it. The package is unsigned.
- The host is told of a turn's end when the run ends; an app that is killed outright takes the emulation with its process.
- The person's viewport lives as long as the app's session; it is not stored.
- Docs 22 and 52 are updated, so the manifest is stale until the orchestrator's reseal.

## Status

REAL_TESTING; the graph was not touched by this work.
