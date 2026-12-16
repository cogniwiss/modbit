# PX-144 task card — Autonomy presets on the policy kernel

Record: docs/decisions/DR-PX-2026-10-25-017-autonomous-coding-engine.md. Rows, qualification and scenario: docs/62 (PX-144). Evidence tier: release-critical.

Audit classification at start: finding(s) confirmed in the record, section 1. First missing link: see the record.

## Proof by clause

- Default mode, a rule that takes effect, ASK ignoring it, AUTONOMOUS with its acknowledgement, its receipt, its always-ask classes and its survival of a killed Core, RUN_EVERYTHING asking for the install: `qual_px_144_*` in services/modbit-core/tests/run_control.rs (Unix, shell scripts) and, since 2026-12-16, services/modbit-core/tests/px_144_run_modes.rs, which compiles its two programs and has no platform gate.
- Kernel and classifier: crates/policy/tests/run_modes.rs, crates/tools/src/shell_class.rs.
- Unattended origins start in ASK: every origin in a table test beside `default_mode_for`; read back from a real Core for a forge issue, a review and a replay (surface_protocol.rs), a webhook task beside a person's rule (px_144_run_modes.rs), a subagent (run_control.rs); an automation by its effect, a person's rule not approving it (automations_px.rs).
- Desktop, in the real renderer with a real Core (apps/desktop/e2e/approvals.spec.ts): an Ask card withholds Always with the reason and main refuses a rule for it with ALWAYS_INEFFECTIVE, no rule made and the effect still waiting; a repository rule is stored by the Core with a 30-day expiry and a task rule with none; the Autonomous warning, its disabled button until acknowledged, and the mode it sets.
- Live: live-approvals-run-1.json, live-approvals-run-2-prefix-too-broad.json and live-approvals-run-3.json (a real model at the real deck in the default Supervised mode; run 3 shows Always making a rule that applied to the next command, its receipt naming the rule).

Mutations: mutation-check.txt. The classifier's flag ignored fails the kernel and the Core tests, as the QUAL requires; also every always-ask class passing in AUTONOMOUS, every origin starting in ALLOWLIST, no acknowledgement, main's refusal removed, the card offering Always in Ask mode, and no expiry.

The graph's evidence entry `test:qual_px_144_run_modes_core_real` names no test that exists; it should name the files above.

## Corrected 2026-12-16: an install with an override ran without a card

`is_dependency_install` refused a list of exact flag spellings and accepted every other flag, and only a call's `env`, an `env` wrapper or a leading assignment disqualified an install. On the real Core in AUTONOMOUS, `npm ci --reg=<url>`, `npm ci --@acme:registry=<url>`, `npm install -gf` and `export npm_config_registry=<url>; npm ci` ran with the receipt `run_mode:AUTONOMOUS:dependency_install`. The clause "no package, global, prefix, registry or environment override" was therefore not met by the earlier evidence.

Now, in crates/tools/src/shell_class.rs:

- Per package manager (npm, pnpm, yarn, bun, `cargo fetch`, `go mod download`), the install sub-command and exact flags of an allow-list, nothing else: no abbreviation, cluster, value, `--` or positional.
- In `sh|bash|zsh|dash|ksh -c`, only installs the script starts with, in a script of plain words joined by `&&`, `||`, `;` or a newline. An install after any other command, under a wrapper (`env`, `sudo`, `timeout`, `xargs`, `pnpm exec`), in a nested shell, fed on stdin, by a qualified path or typed into a terminal is not one.
- `npm inst`, `npm isntall`, `npm install-clean`, `npm cit`, `cargo --config <x> fetch` and `go -C <dir> mod download` were not classed as a network reach at all and now are.

Proof: two tables in shell_class.rs; `qual_px_144_autonomous_asks_for_an_install_that_is_redirected_in_any_spelling` in px_144_run_modes.rs (real Core and broker; every redirected form raises an `ALWAYS_ASK:NETWORK` card and nothing runs; the plain npm, pnpm, yarn and bun installs run without one).

More asks than before, on purpose: `npm ci 2>&1 | tail`, `timeout 300 npm ci`, `cd web && npm ci` (the call's `cwd` does that without a card), `npm run build && npm ci`, and any flag not listed.

Other readers of the fact (`CallFacts`, `PolicyRequest`, `RunPolicy::decide`, the receipt) only carry the classifier's answer. Allow rules do not read it: each command of a script needs its own rule, and a script the rules cannot split is covered by none. A rule is a literal argv prefix, so a rule `npm ci` a person made with "covers always-ask" also covers `npm ci --registry=<url>`; that is the rule's documented meaning and is unchanged.

## Not proven

- Two calls, not one: `npm config set registry <url>` (it writes the user's `~/.npmrc`) and `go env -w GOPROXY=<url>` are still classed as plain workspace writes, so in AUTONOMOUS one can run without a card and a later, separate `npm ci` then follows it. A `.npmrc` written in the repository has the same effect but is in the diff. The classifier judges one call; not fixed here.

- The new platform-neutral tests have run on macOS only until a hosted run executes them on Linux and Windows. `npm` there is a compiled stand-in, not the real `npm.cmd`.
- A larger repository, other models, a cost-capped run.

Status ceiling: E2E_PROVEN. COMPLETE needs a hosted run of this commit green on the three platforms.
