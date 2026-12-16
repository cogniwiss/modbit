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

No new dependency, scheduler, store or policy engine. `tools/architecture-lint/rules.toml` is unchanged.

## Proof

Real: `modbit-core` and its socket, SQLite store, child tasks in real worktrees, priced signed registry, and a collector in its own process that decodes every request strictly as OTLP/JSON and is killed with a signal. Stand-in: the model (scripted). All in `services/modbit-core/tests/px_139_otel.rs`:

| Clause | Test (`qual_px_139_...`) |
|---|---|
| One trace, parent-child links, each span's cost; parent = own + children; equal to the EPR record | `a_parent_with_two_children_exports_one_trace_with_the_accounting_costs` |
| Links hold when the parent is cancelled or fails before its child | `a_cancelled_parent_leaves_no_orphan_spans`, `a_child_that_outlives_its_parents_run_still_has_a_parent_span` |
| Planted secret in the goal, a file body, a tool name, the provider key and the exporter's header; prompt text | the first test |
| Collector hung, refusing or killed mid-run: no delay or failure, loss counted | `a_hung_refusing_or_vanished_collector_costs_the_run_nothing_and_the_loss_is_counted` |
| Spans refused in a partial success are counted | `spans_a_collector_rejects_in_a_partial_success_are_counted_lost` |
| Core `SIGKILL` with undelivered spans | `spans_undelivered_when_the_core_is_killed_are_sent_after_the_restart` |
| Export off: nothing sent | `with_export_off_nothing_is_sent` |
| Endpoint and headers from policy and broker, never the repository | `only_policy_names_the_endpoint_and_a_broken_policy_exports_nothing` |
| Health after a `SIGKILL` restart: previous state with its age; never healthy unobserved | `the_last_known_state_outlives_a_kill_until_the_component_is_observed_again`, `after_a_restart_health_reports_the_previous_state_with_its_age` |
| Cost metric equals the record across two runs and a restart | `a_request_that_ran_twice_is_counted_once_in_the_cost_metric` |

Mutation checks: `mutation-check-2026-12-16.txt`. Exporting the goal text fails the planted-secret test (M1, M1c). Without an allow-list entry the key is dropped and nothing leaves (M1b, survives by design).

Local gates: `local-gates-2026-12-16.txt`.

## Remaining gaps

- **The OpenTelemetry project's `otelcol` was not run.** It is not on this machine, the Docker daemon was not running, and nothing was downloaded. QUAL-PX-139 says "a real local OpenTelemetry collector". The collector here is a real process, but its decoder is this repository's own reading of the specification, so interoperability is unproven.
- Not run on Linux or Windows. `px_139_otel.rs` is `cfg(unix)`, as it was, so Windows compiles the code and runs only the unit tests.
- The policy is read at Core start. Setting device telemetry to `off` while a Core runs does not stop its export until it restarts.
- A suspended run exports only once it is resumed and ends. A later invoice corrects the metric, not a span already sent.
- Metrics gathered but not delivered before a kill are not replayed (spans are).
- Context-specialist and compaction-summarizer calls are not attempts in the EPR-010 record, so they are in no run, turn or cost metric; a compaction span carries its own summarizer cost.
- Spans are built under the Core's store lock, like the record itself. A very long session's effect on other tasks was not measured.
