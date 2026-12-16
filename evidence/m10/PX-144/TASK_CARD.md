# PX-144 task card — Autonomy presets on the policy kernel

Record: docs/decisions/DR-PX-2026-10-25-017-autonomous-coding-engine.md. Rows, qualification and scenario: docs/62 (PX-144). Evidence tier: release-critical.

Audit classification at start: finding(s) confirmed in the record, section 1. First missing link: see the record.

## Proof by clause

- Default mode, a rule that takes effect, ASK ignoring it, AUTONOMOUS with its acknowledgement, its receipt, its always-ask classes and its survival of a killed Core, RUN_EVERYTHING asking for the install: `qual_px_144_*` in services/modbit-core/tests/run_control.rs (Unix) and, since 2026-12-16, services/modbit-core/tests/px_144_run_modes.rs, which has no platform gate. Both run compiled stand-ins in a contained environment (below).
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

More asks than before, on purpose: `npm ci 2>&1 | tail`, `timeout 300 npm ci`, `cd web && npm ci` (the call's `cwd` does that without a card), `npm run build && npm ci`, and any flag not listed (the list was extended the same day, next section).

Other readers of the fact (`CallFacts`, `PolicyRequest`, `RunPolicy::decide`, the receipt) only carry the classifier's answer. Allow rules do not read it: each command of a script needs its own rule, and a script the rules cannot split is covered by none. A rule is a literal argv prefix, so a rule `npm ci` a person made with "covers always-ask" also covers `npm ci --registry=<url>`; that is the rule's documented meaning and is unchanged.

## Corrected again 2026-12-16: commands the classifier did not see

The fix above held for the install command itself, but an attack on it found commands the classifier misread. On the real Core in AUTONOMOUS the forms of the Core test ran without a card (listed in mutation-check.txt), several with the receipt `run_mode:AUTONOMOUS:dependency_install` behind a leading `npm ci`. The reported forms were reproduced first by failing tests, on the Core or by classifier call; all were real, and all are fixed but the command word built at run time (Not proven, below). Now:

- Shell options are read as the shells read them (checked against bash, zsh, dash and ksh here): `bash -euo pipefail -c S`, `-ceuo pipefail S`, `-c -- S`, `-c -x S`, zsh's and ksh's `-oname`, `zsh --emulate sh`, `bash -s arg` and `/dev/stdin` fed on standard input, `busybox sh -c S`, `fish --command`/`-C`.
- `command -v` is a lookup only among `command`'s own options; `env -S` is classified as the command it is, `env -P`, `env -` and option clusters (`xargs -0n 1`) are skipped correctly; `cmd /c`, `powershell -Command` and `corepack` are launchers, `npm.cmd` and `pip3.12` are npm and pip.
- `time -p`, `for i do`, `for i {`, `function f {`, `coproc N {`, zsh's `repeat`, `noglob`, `if [[ … ]] {` and `always {` no longer hide what follows them.
- npm: any sub-command but a known local one is a network reach, so every abbreviation is. Added: `pnpm fetch`, `it`, `install-test` and others, `yarn set`, `yarn workspaces focus`, `bun a`, `python -mpip`, abbreviated Composer, RubyGems and Bundler verbs, bare `bundle`, `go run pkg@version`.
- `npm config set` (`npm c set`, `npm set`), `pnpm`/`yarn`/`pip config set`, `go env -w`, `bundle`/`composer`/`poetry config KEY VALUE` and `gem sources --add` write the tool's configuration and ask as PROTECTED_PATH. This closes the two-call gap recorded here before: the first call asks.
- A script keeps the flag only if every command in it is an install or known project work (`is_project_work`): the project's scripts, builds, tests and files, or a tool nobody classified that is not handed a program, a remover or a URL. An unknown tool is not refused outright because run_control.rs requires `npm ci && mytool build` to run without a card.

Proof: five tables in shell_class.rs; `qual_px_144_autonomous_asks_for_a_hidden_install_fetch_or_deletion` in px_144_run_modes.rs (real Core and broker, compiled `npm`, `pnpm`, `curl`, `go`). Mutations in mutation-check.txt.

Overblocks. Now without a card, because they are documented forms of an ordinary install: npm `--only=production`, `--omit=peer`, `--include=optional`, `--no-optional`, `--no-save`, `--no-package-lock`, `--package-lock-only`, `--strict-peer-deps`, `--foreground-scripts`, `--audit=false`, `--fund=false`, `--progress=false`, `--loglevel=error`; pnpm `-r`, `-P`, `-D`, `--dev`, `--lockfile-only`, `--reporter=append-only`; yarn `--pure-lockfile`, `--check-files`, `--ignore-engines`, `--inline-builds`, `--mode=skip-build`; bun `-p`, `--no-save`; `cargo fetch --target <triple>`, `cargo +1.80.0 fetch`; `go mod download all`; `/bin/sh -c`, `/bin/bash -c`, `/bin/zsh -c`. Still one card, on purpose: `--force`, a flag with a separate value (`--omit dev`), redirections and pipes (`npm ci 2>&1 | tail`), quotes and comments, any command in front of the install (`set -e`, `cd web`), `CI=1 npm ci`, `timeout`/`time`/`nice npm ci`, `npm.exe`.

## The tests can no longer change the person's settings (2026-12-16)

An earlier attack on the classifier ran an unshimmed `go env -w` and changed the real Go settings of the person whose machine it was. The harness now had stand-ins for seven programs, but still kept the person's whole `PATH` behind them and passed the person's `HOME`, so any other program, with the settings it keeps, was one regression away.

`Contained` (services/modbit-core/tests/px_common/contained.rs) now starts the Core in every test of px_144_run_modes.rs and in every test of run_control.rs that runs `mytool`, `npm` or `curl`:

- The Core's environment is built from nothing: the temp directory and what Windows needs to start a process are passed, no other variable.
- `HOME`, `USERPROFILE`, the XDG directories, `APPDATA`, `GOENV`, `npm_config_userconfig`, `CARGO_HOME`, `GIT_CONFIG_GLOBAL` and the like for pnpm, Corepack, Bun, pip, Poetry, Composer, RubyGems and Bundler name files in the test's temp directory.
- npm, pnpm, yarn, bun, curl, go and mytool are compiled stand-ins. On Unix the `PATH` is one directory: them and links to sh, bash, git, env, cat, rm, touch, sleep, true and false. A stand-in keeps a setting in the file the real program would choose from its environment, and refuses a file outside the test's directory.
- Registries and proxies name a loopback port where nothing listens. The repository is in the same directory, so `touch ../x` stays there too.
- The three PX-145 tests that run a real `npm run build` have the same environment with the real node and npm linked in; before, they wrote logs to the person's `~/.npm`.

Proof: `qual_px_144_a_command_that_does_run_here_changes_only_the_tests_own_files` approves `npm config set`, `go env -w` and `curl`, so that they do run through the real Core and broker, and finds the two settings in the test's files, the whole contained environment in each program and nothing inherited. With the classifier made to pass `npm config set`, then `go env -w`, the hidden-command test fails, names the one file in its temp directory each wrote, and the person's own settings files are unchanged (mutation-check.txt). No assertion was removed or weakened.

Limits: it is containment by environment, not a sandbox. A command that names a real program by absolute path gets that program. On Windows a program in `System32` is found before the `PATH`, so there `curl` would be the real one, with a proxy where nothing listens. The ignored live test in live_core.rs that asks about `curl http://127.0.0.1:9/` is not contained; it names no configuration command.

## Not proven

- The classifier is a tripwire, not a sandbox. A command word built at run time (`$(echo npm) ci`, `$X`, `{curl,URL}`) is unclassified, and AUTONOMOUS runs an unclassified command without a card by design (QUAL-PX-144, "an unknown project tool"); it never carries the dependency_install receipt. The same holds for a program nobody listed that wraps another, run alone, and for runners that start a program by name (`bundle exec curl`, `poetry run curl`, `uv run curl`).
- A `.npmrc` (or `.yarnrc`, `.cargo/config.toml`) written in the repository redirects a later, separate install without a card; it is in the diff. The classifier judges one call.
- yarn, bun, fish, busybox, Composer, PowerShell and `cmd` are not on the machine used: their forms are classified from their documentation, by argv only. The Core test covers npm, pnpm, curl, go and the shells.
- The new platform-neutral tests have run on macOS only until a hosted run executes them on Linux and Windows. `npm` there is a compiled stand-in, not the real `npm.cmd`.
- A larger repository, other models, a cost-capped run.

Status ceiling: E2E_PROVEN. COMPLETE needs a hosted run of this commit green on the three platforms.
