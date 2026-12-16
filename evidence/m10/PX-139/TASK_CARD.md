# PX-139 task card - OpenTelemetry export, child-cost rollup, persisted health

Requirement: REQ-PX-139 (DR-PX-2026-10-05-013, ADC-J03). Qualification: QUAL-PX-139 / PX-E2E-139. Owner: observability. Tier: release-critical (evidence semantics, what leaves the machine, persisted operational state).

Graph status: NOT_STARTED when this work began and not changed here; `tools/graph.py` is the only status writer.

## Audit at start (main b8240349)

Classification: **IMPLEMENTED-PARTIAL**. The graph and the row say "no product caller", which is out of date: an exporter, a health store, the rollup and four tests landed with Wave 2 (#64, d10d46d7) and PX-159 added compaction spans. No card, evidence or status followed. The four tests passed at the start.

Traced: run end -> `RequestOutcomeRecorded` in the same append (`runtime.rs`, EPR-010) -> scanner (`telemetry.rs`) -> `spans_of_run` -> `ExportQueue` -> `run_sender` -> OTLP/HTTP+JSON; `accounting::derive` -> `rollup_children`; `HealthStore` -> `component-health.json` -> `GetComponentHealth`.

First missing link: after a restart, the first health sample wrote `UNKNOWN` over the provider state just read back, so the last known state lasted milliseconds. The existing restart test started its second Core with no provider configured, which hid it.

Other defects found in the existing code, each shown by a test that fails on it (`new-tests-on-the-old-source.txt`) unless marked:

1. `modbit.cost` and `modbit.tokens` added a request's whole record at every run end: a request that ran twice was counted about twice.
2. Cumulative sums had no start time.
3. Model-request spans paired the n-th invocation with the n-th usage row, so a summarizer's or specialist's row could take its place, and a failed, cancelled or interrupted request had no span. Costs were priced again from the usage ledger at the registry in force at export time instead of read from the record.
4. A partial success was counted as sent.
5. The log position was saved before delivery: a Core killed with undelivered spans lost them uncounted.
6. The endpoint came only from the environment; no policy layer could name it. An unreadable policy file was skipped, so a broken allow-list admitted every host.
7. `indexes` health was documented and never observed. An idle provider was restamped at every sample, so its age was the sampler's. A provider with a request still in flight read `OK` (from the code; not separately tested).
8. The attribute allow-list was a prefix (`modbit.*`): any new key would have left (from the code; now a unit test).
9. A run with more than 4,000 spans lost its run span, uncounted (from the code; the count is a unit test, the runaway run is not exercised end to end).
10. A subagent still open when its parent's run ended had no span, leaving the child's run an orphan.

## Built

- `crates/policy/src/config.rs`: `telemetry_export { endpoint, headers }`, set by the device or admin layer only.
- `services/modbit-core/src/config.rs`: `MODBIT_OTLP_*` folded into the admin layer (as `MODBIT_MCP_SERVERS` is); `core_policy` fails closed.
- `crates/observability/src/otlp.rs`: exact attribute list with value shapes; one lock over spans and counters; partial success; a header with no credential fails the request.
- `crates/observability/src/health.rs`: "nothing observed" never replaces an observation.
- `services/modbit-core/src/telemetry.rs`: costs and tokens read from the record written with the run's end; metrics count a request's latest record once; position kept when settled; open work closed as `OPEN`.
- `services/modbit-core/src/index_host.rs`: `indexes` health from each open.
- Docs 34 and 23; `tools/integrations.json`.

## Review (2026-12-16): 14 findings, all fixed

Finding numbers as reviewed. Seen failing on the reviewed source first (`review-tests-on-the-reviewed-source.txt`): 0, 1 (environment proxies), 2, 3, 6, 7, 8, 10, 11, 13 (a damaged position). Proven by a mutation instead, because the reviewed source stops the test earlier or cannot run it: 1 (the device's proxy, N6), 4 (N9), 9 (N12), 12 (N17). The sync of 13 has no test.

| # | Was | Now |
|---|---|---|
| 0, 5 | Work done while export was off left at the next start with it on | `otlp-cursor.json` carries the boot generation of the exporting Core and the off periods. A missing boot is an off period, so a disabled Core that writes nothing (or cannot) is still noticed. A request with anything in one, its subagents and reviews included, never leaves, whichever process finishes it. `MODBIT_OTLP_FROM_START` (undocumented, untested, "export all history") could not honour this and is removed |
| 1 | `HTTP_PROXY` carried telemetry and its token | Environment proxies ignored; the device policy's `proxy` used for every endpoint not on this machine; an unusable one disables export |
| 2 | Another tenant's imported run exported | Only this tenant's events are read, in the scan, the spans, the metrics and the task gauge |
| 3 | Credential header over plain http | Refused unless https or loopback |
| 4 | The policy error repeated the value it choked on | `config.rs` states kind, line and column only (health, stderr and the task refusal) |
| 6, 7 | A run cancelled with no loop alive wrote no accounting record: stale span cost, spend missing from the metrics | `runtime.rs::cancel_without_loop` writes it with the run's end, in one transaction |
| 8 | An invoice could not lower the metric after a restart | `modbit.cost` is a signed difference |
| 9 | A two-second hold per run passed the delay test | Store probe and fastest-of-three bound, both under the request timeout; the hold is mutation N12, killed |
| 10 | A long or broken answer read as "none refused" | 1 MiB read; unreadable is said to be unknown |
| 11 | One failed metrics export left `telemetry` degraded | Metric and span errors kept apart |
| 12 | The per-run cut dropped parents; one run could fill the queue | Turns and subagents cut last; 1,024 of 2,048 |
| 13 | Position written unsynced; a damaged one ignored in silence | Synced before the rename; damage is reported in health and treated as an off period |

Other readers of `RequestOutcomeRecorded`, checked for the new record: `accounting::latest_recorded` (shows the record of the cancel, as after a loop's cancel) and `statistics::request_samples` (a killed, then cancelled request is now a sample, as one cancelled in its loop already was). Nothing else reads the event.

## Second review (2026-12-16): no blocker, 7 minor items

Tests seen failing first: `second-review-tests-on-the-reviewed-source.txt`. Mutations: round 4 (P1 to P12, N12 again).

| # | Was | Now |
|---|---|---|
| 1 | A place kept for another, longer log kept its off periods, and withheld the new log's requests until it passed the old offset | A place beyond the log, or kept by a boot the log has not reached, is another log's: its periods go with it, and all of the log as found is one off period |
| 2 | `count_tasks` walked the session's events for every open task at every scan, store held | A yes is kept; after a no, only what was recorded since is walked. The first scan still walks once per open task (210 ms for 20 tasks behind 50,000 events, dev build) |
| 3 | A failed write of the place stayed a fault until the next span delivery | It is a fault of its own, ended by the next write that succeeds; a start's failed first write is tried again |
| 4 | `cancel_without_loop` named the oldest open run in the record | The newest. No path is known that leaves two open runs |
| 5 | A start that opened an off period, a boot that died early included, said nothing | It says so, with the log offsets, on stderr and in the `telemetry` detail. While fixing it: a start whose previous process left `telemetry` `OK` was not observed until a run was delivered; metrics a collector takes now count as an observation |
| 6 | No test had only a subagent or only a review in the off period | Unit test on the real store, both cases, asked for each part of the request. The code was right |
| 7 | A joined doc line | Wrapped |

## Review before CI (2026-12-16): 2 findings

Reproduced first: `pre-ci-tests-on-the-reviewed-source.txt`. Mutations: round 5. Both were run again on the test file as committed (4aeecd19).

| Was | Now |
|---|---|
| A subagent span was closed at the child's first envelope, so a parked child that was then cancelled, or resumed and completed, kept the status, end and cost of the parking | One span, from the last envelope in the parent's run. A child sent back after it completed is the same node with a second run: the span covers both. A child that ran again after its last envelope, and still runs when the parent's run ends, has no result: `OPEN` |
| A run span ended with whatever was last recorded on the run, the release of its capacity ticket included, so a child's run could end after its subagent span | It ends with the run's terminal event |
| The collector fault test compared times with fixed margins against a baseline taken earlier, and failed on a starved machine | Two tests. One keeps a single request in flight for longer than the test, so a run or the store that waited for it would never be done. The other runs each task at the same time on a Core that does not export, and fails when every run (or every wait for the store) is slower than the slowest on that Core by 1.5 s |

`MODBIT_OTLP_TIMEOUT_MS` sets the exporter's request timeout, read as `MODBIT_OTLP_INTERVAL_MS` is. Only the first of the two tests uses it; unset, the timeout is 2 s as before.

No new dependency, scheduler, store or policy engine. `tools/architecture-lint/rules.toml` is unchanged.

## Proof

Real: `modbit-core` and its socket, SQLite store, child tasks in real worktrees, priced signed registry, and a collector in its own process that decodes every request strictly as OTLP/JSON and is killed with a signal. Stand-in: the model (scripted). All in `services/modbit-core/tests/px_139_otel.rs`:

| Clause | Test (`qual_px_139_...`) |
|---|---|
| The OpenTelemetry project's own collector decodes the trace, links, costs and metrics, and no planted text (ignored; `otelcol-config.yaml`) | `the_opentelemetry_projects_collector_reads_the_same_trace_and_costs` |
| One trace, parent-child links, each span's cost; parent = own + children; equal to the EPR record | `a_parent_with_two_children_exports_one_trace_with_the_accounting_costs` |
| Links hold when the parent is cancelled or fails before its child | `a_cancelled_parent_leaves_no_orphan_spans`, `a_child_that_outlives_its_parents_run_still_has_a_parent_span` |
| Planted secret in the goal, a file body, a tool name, the provider key and the exporter's header; prompt text | the first test |
| Collector hung, refusing or killed mid-run: no delay or failure, loss counted | `a_hung_refusing_or_vanished_collector_costs_the_run_nothing_and_the_loss_is_counted`, `runs_end_and_the_store_answers_while_a_send_never_does` |
| A child parked then cancelled, parked then resumed, or sent back: one span, the last status, end and cost, its runs within it | `a_subagent_span_is_its_last_envelope_not_an_interim_one`, `a_child_brought_back_and_still_working_at_its_parents_end_is_open` |
| Spans refused in a partial success are counted | `spans_a_collector_rejects_in_a_partial_success_are_counted_lost` |
| Core `SIGKILL` with undelivered spans | `spans_undelivered_when_the_core_is_killed_are_sent_after_the_restart` |
| Export off: nothing sent | `with_export_off_nothing_is_sent` |
| Endpoint and headers from policy and broker, never the repository | `only_policy_names_the_endpoint_and_a_broken_policy_exports_nothing` |
| Health after a `SIGKILL` restart: previous state with its age; never healthy unobserved | `the_last_known_state_outlives_a_kill_until_the_component_is_observed_again`, `after_a_restart_health_reports_the_previous_state_with_its_age` |
| Cost metric equals the record across two runs and a restart | `a_request_that_ran_twice_is_counted_once_in_the_cost_metric` |
| The same after a cancel while suspended, after a kill and a cancel, after an invoice | `a_run_cancelled_while_suspended_exports_the_record_of_its_end`, `a_run_cut_off_by_a_kill_and_then_cancelled_is_in_the_metrics`, `an_invoice_lowers_the_cost_metric_also_across_a_restart` |
| On, off, on, on: nothing of the off period leaves, resumed runs and the undelivered backlog included | `what_was_recorded_while_the_device_said_off_never_leaves`, `what_was_recorded_while_the_host_was_not_admitted_never_leaves` |
| Only the device's proxy; no credential in the clear or in the health file | `only_the_devices_proxy_carries_telemetry`, `a_collector_credential_is_neither_sent_in_the_clear_nor_repeated` |
| Two Cores, two tenants: an imported run stays, a handed-off one leaves with this Core's part alone | `another_tenants_imported_run_is_not_exported` |
| The place: another log's, not writable for a while, lost to a start that died early | `an_off_period_of_a_log_that_is_gone_withholds_nothing`, `a_place_that_is_kept_again_is_no_longer_a_fault`, `a_start_that_died_before_its_exporter_began_is_said` |
| Unreadable answer, recovered metrics, damaged position | `a_long_or_broken_answer_hides_no_refused_span`, `a_recovered_metrics_export_is_not_reported_as_a_fault`, `a_place_in_the_log_that_cannot_be_read_is_said_and_the_export_goes_on` |

Mutation checks: `mutation-check-2026-12-16.txt`. Exporting the goal text fails the planted-secret test (M1, M1c). Without an allow-list entry the key is dropped and nothing leaves (M1b, survives by design).

Local gates: `local-gates-2026-12-16.txt`.

## Remaining gaps

- The OpenTelemetry project's collector (`otelcol-contrib` 0.166.0, from a container image already on this machine) was run for the parent with two children only, by an ignored test that no CI job starts. The collector faults, the off periods and the partial success were run against this repository's own collector process.
- Not run on Linux or Windows. `px_139_otel.rs` is `cfg(unix)`, as it was, so Windows compiles the code and runs only the unit tests.
- The policy is read at Core start. Setting device telemetry to `off` while a Core runs does not stop its export until it restarts.
- The two-Core comparison sees a delay only when it holds up every run of a phase; one that holds up some is left to the test with a send that never ends. On a starved machine chance alone can still order five runs after five others, at most once in 252 times, and must add 1.5 s to fail the test.
- An envelope recorded in a later run of the parent than the one that admitted the child changes no span: the first run's span of it was already sent, `OPEN` or with the envelope it had.
- A suspended run exports only once it is resumed and ends. A later invoice corrects the metric, not a span already sent.
- Metrics gathered but not delivered before a kill are not replayed (spans are).
- Context-specialist and compaction-summarizer calls are not attempts in the EPR-010 record, so they are in no run, turn or cost metric; a compaction span carries its own summarizer cost.
- An imported event of the same tenant cannot be told from this Core's own. If the Core that recorded it had telemetry off, the importing Core still exports it under its own policy; if both export, metrics count twice. Telling them apart needs an import marker in the event store, which is not this row's.
- A request with any part in an off period is withheld whole, so a long request resumed after one is missing from telemetry. That an off period was opened is said; how many requests it withholds is not counted. The same holds for a boot that failed before the exporter started, and for the first start after an upgrade from a Core that kept no boot generation.
- An `https` endpoint through the device's proxy (a CONNECT tunnel) was not exercised; a plain `http` one was. That a power loss leaves the old or the new position is by construction (`sync_all` before the rename), not simulated. The 1,024-span cut is a unit test, not run end to end.
- Spans are built under the Core's store lock, like the record itself, and so are the first look at each open task and the check of a request against the off periods. All three walk the session's events; only the second was measured (above). `events` has no index by task.
- Another log is recognised by its length or its boot generation. A replaced store that is longer than the old place and has been opened more often than the old one is not; what it holds before that place is then taken as settled.
- Landing with PX-220: that branch adds a field to `accounting::Pending`. Whichever lands second must set it where `runtime.rs::cancel_parts` builds one.
