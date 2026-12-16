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
- (Not so until the next section.) A script keeps the flag only if every command in it is an install or known project work (`is_project_work`): the project's scripts, builds, tests and files, or a tool nobody classified that is not handed a program, a remover or a URL. An unknown tool is not refused outright because run_control.rs requires `npm ci && mytool build` to run without a card.

Proof: five tables in shell_class.rs; `qual_px_144_autonomous_asks_for_a_hidden_install_fetch_or_deletion` in px_144_run_modes.rs (real Core and broker, compiled `npm`, `pnpm`, `curl`, `go`). Mutations in mutation-check.txt.

Overblocks. Now without a card, because they are documented forms of an ordinary install: npm `--only=production`, `--omit=peer`, `--include=optional`, `--no-optional`, `--no-save`, `--no-package-lock`, `--package-lock-only`, `--strict-peer-deps`, `--foreground-scripts`, `--audit=false`, `--fund=false`, `--progress=false`, `--loglevel=error`; pnpm `-r`, `-P`, `-D`, `--dev`, `--lockfile-only`, `--reporter=append-only`; yarn `--pure-lockfile`, `--check-files`, `--ignore-engines`, `--inline-builds`, `--mode=skip-build`; bun `-p`, `--no-save`; `cargo fetch --target <triple>`, `cargo +1.80.0 fetch`; `go mod download all`; `/bin/sh -c`, `/bin/bash -c`, `/bin/zsh -c`. Still one card, on purpose: `--force`, a flag with a separate value (`--omit dev`), redirections and pipes (`npm ci 2>&1 | tail`), quotes and comments, any command in front of the install (`set -e`, `cd web`), `CI=1 npm ci`, `timeout`/`time`/`nice npm ci`, `npm.exe`.

## Corrected a third time 2026-12-16: what a script hides in an argument, an expansion or a path

Two further attacks on 388ada25 found that the section above claimed too much. "A script keeps the flag only if every command in it is an install or known project work" was not true: `is_project_work` accepted npm, pnpm, yarn, bun, cargo, go, make and cd whatever their arguments. And the parser threw away text it should have classified, so `curl`, a removal, a credential read and a write outside the workspace ran without a card in AUTONOMOUS, many in ASK too. Every reported form was put in a table first and failed there (the five tables below, red on 388ada25), but three that the existing tests or a decision settle (last paragraph). Now:

- **Beside an install, shapes and not refusals.** Each tool has its sub-commands, flags spelled exactly and operands that are names or paths inside the project. `--script-shell`, `--registry`, `--prefix`, `-exec`, `-toolexec`, `-vettool`, `-o`, `--config`, `--manifest-path`, `CC=`, `SHELL=`, `-f` and `cd` out of the project are simply not listed. A call with a `stdin` never has the flag. `bun -p install` is not an install.
- **Where the parser loses its place, the rest is still read.** For an unterminated or ambiguous quote or expansion, or nesting beyond the limits, the first word after every separator in the remaining text is classified as a program (`salvage`). It adds a class and never takes one away.
- **Text a shell expands is classified:** `${x:-$(…)}`, `$((…))`, `((…))` (two subshells to dash), here-document bodies whose delimiter is not quoted. `$'…'` is read with its escapes and again as dash reads it. `$(…)` is parsed as a script, so a here-document with an apostrophe in a commit message neither hides the `git push` after it nor costs a card.
- **A here-document, here-string, pipe from `echo`/`cat` or the call's `stdin`** goes to the command that reads it, also through a group, `.` and `/dev/stdin`.
- **Paths.** An expansion leaves its name in the word, so `$HOME/.zshrc` and `$HOME/.ssh` are recognised; a write to a path with any other variable is unresolved. `>& file`, `>! file`, `<> file` and the target of `<` are looked at. A `cd` moves what follows it, and ends with its subshell. Output options and operands are checked for `sed -i`, `cp -t`, `tar -C/x`, `find -fprint`, `-o`, `--output`, `git worktree add`, formatters, `venv`, `perl -pi`.
- **Commands.** `bun run X`, `bun X`, `pnpm X` and `pnpm|yarn exec -- X` are classified as X; `fd -x`, `cmake -E`, `deno run URL`, `python -m twine`, `dotnet restore`, `mix deps.get`, `rustup +x component add`, `yarn --cwd DIR`, `cargo --manifest-path F fetch`, `git rm -rf`, `git tag -fa`, `sudo A=1 X`, `$SUDO X` are read. `sudo`, `doas` and `su` now ask as a write outside the workspace.
- **Bounds.** 20,000 nested `{` overflowed the stack and ended the Core; that walk is a loop now, expansions nest at most 32 deep and one call has at most 4 MiB of shell text read. The worst of 25 repeated shapes takes about 0.3 s in an optimised build.

Overblocks removed: beside an install `eslint .`, `prettier --check .`, `tsc -p .`, `mytool .`, `jest --env=node`, `pnpm build`, `yarn build`, `cargo run`, `go run .`, `cat`, `git status`; alone `yarn --version`, `npm --script-shell bash run x`, `npm --scope @x run x`, `composer --ansi test a`, `bundle --gemfile x exec y`, `go run pkg a@b`, `go -C web test -run install`, `echo { a }`, `for ((…))`. New cards, on purpose and only in the modes that ask for what is unresolved (not AUTONOMOUS): a write to a path built from a variable (`mkdir -p "$OUT"`), also after `cd "$(dirname "$0")"`. New in every mode: a removal after such a `cd`, and any command that names `$HOME/.ssh`.

Proof: five tables and a bounds test in shell_class.rs; `qual_px_144_autonomous_asks_for_what_a_script_hides_in_an_argument_or_an_expansion` (real Core and broker: 29 forms ask with the typed class and nothing has run; five ordinary scripts run without a card; the 20,000-fold nesting does not end the Core). The contained harness has compiled stand-ins for `make`, `cp`, `sed`, `fd` and `deno` too. The other programs of the tables were only classified, never started. No assertion was removed or weakened. Mutations in mutation-check.txt.

Not changed: `cargo +1.50.0 fetch` (`+stable`, `+beta`, `+nightly`) keeps the flag, as the existing tests require. With rustup's automatic install it can also download a toolchain the manifest does not name into `~/.rustup`. That is the owner's decision. `npm start` beside an install still asks (existing test). `poetry config` and `bundle config` writes still ask.

## The tests can no longer change the person's settings (2026-12-16)

An earlier attack on the classifier ran an unshimmed `go env -w` and changed the real Go settings of the person whose machine it was. The harness now had stand-ins for seven programs, but still kept the person's whole `PATH` behind them and passed the person's `HOME`, so any other program, with the settings it keeps, was one regression away.

`Contained` (services/modbit-core/tests/px_common/contained.rs) now starts the Core in every test of px_144_run_modes.rs and in every test of run_control.rs that runs `mytool`, `npm` or `curl`:

- The Core's environment is built from nothing: the temp directory and what Windows needs to start a process are passed, no other variable.
- `HOME`, `USERPROFILE`, the XDG directories, `APPDATA`, `GOENV`, `npm_config_userconfig`, `CARGO_HOME`, `GIT_CONFIG_GLOBAL` and the like for pnpm, Corepack, Bun, pip, Poetry, Composer, RubyGems and Bundler name files in the test's temp directory.
- npm, pnpm, yarn, bun, curl, go and mytool are compiled stand-ins. On Unix the `PATH` is one directory: them and links to sh, bash, git, env, cat, rm, touch, sleep, true and false. A stand-in keeps a setting in the file the real program would choose from its environment, and refuses a file outside the test's directory.
- Registries and proxies name a loopback port where nothing listens. The repository is in the same directory, so `touch ../x` stays there too.
- The three PX-145 tests that run a real `npm run build` have the same environment with the real node and npm linked in; before, they wrote logs to the person's `~/.npm`.

Proof: `qual_px_144_a_command_that_does_run_here_changes_only_the_tests_own_files` approves `npm config set`, `go env -w` and `curl`, so that they do run through the real Core and broker, and finds the two settings in the test's files, the whole contained environment in each program and nothing inherited. With the classifier made to pass `npm config set`, then `go env -w`, the hidden-command test fails, names the one file in its temp directory each wrote, and the person's own settings files are unchanged (mutation-check.txt). No assertion was removed or weakened.

Limits: it is containment by environment, not a sandbox. A command that names a real program by absolute path gets that program. On Windows a program that no stand-in replaces is still found in `System32` when the `PATH` does not hold it, with a proxy where nothing listens (corrected below). The ignored live test in live_core.rs that asks about `curl http://127.0.0.1:9/` is not contained; it names no configuration command.

## What runs on Windows is what was resolved (2026-12-16)

A review read in the Rust 1.97.1 standard library (the pinned toolchain's own source, sys/process/windows.rs `search_paths`) that a Windows command whose `PATH` was not set on it is searched for in the broker's own directory, `System32` and the Windows directory before the inherited `PATH`. With `inherit_env` the broker did not set it. So a person's rule could be held to one program (PX-149 resolves in the `PATH`) and another could start, `curl` in the contained tests was the real one and not the stand-in, and a bare `bash` was WSL's launcher. A terminal took the registry's `PATH` instead (portable-pty 0.9.0). Now:

- The broker sets `PATH` on every command, piped or in a terminal, inherited or not (`child_env`, broker.rs).
- On Windows it starts the path `resolve_program` gives for the command's own `PATH` and directory, so one function answers both questions. Before, the system's search took only `.exe`, and a relative path against the broker's directory.
- `resolve_program` on Windows takes `npm.cmd` before the `npm` beside it, which is a script for a POSIX shell, and skips an empty `PATH` entry (a `;` at the end), as Windows does; it took the repository's directory for it.
- That made `npm`, `npx`, `pnpm` and `yarn` start as batch files in a terminal too, where an argument such as `a&calc.exe` could start a second command: Windows runs a batch file with `cmd.exe`, and portable-pty quotes an argument only for a space, a tab, a newline or a quote. The classifier and a rule see one harmless argument. The broker now refuses such a call with `BATCH_ARGUMENT_REFUSED` and starts nothing (`terminal_refusal`, broker.rs). A piped command is escaped by the standard library and is not affected.
- In a terminal a name that stands for no file is an error. portable-pty searched on with another extension in place of the name's own, so `tool.v2` could start `tool.cmd`.
- `Contained` leaves the system's directories out of its Windows `PATH`: of the programs it needs they hold only that `bash`. The hidden-install test now also asserts that `mytool` ran.

Proof on macOS: unit tests of the parts, red first (mutation-check.txt); `px_149_what_starts_is_the_first_program_on_the_commands_path` (the real broker, piped and terminal); `px_144_an_argument_of_a_batch_file_never_becomes_a_second_command` (real broker; here the file is a shell script and the argument arrives whole); the broker's suite, px_144_run_modes and run_control also with the Windows branch switched on; clippy for x86_64-pc-windows-msvc, with a stub C compiler. Only a hosted Windows run shows that the stand-in `curl` and Git's `bash` are what start there, that `npm.cmd` does, and that a real batch file in a terminal is refused that argument and run without it. That Windows gives a batch file to `cmd.exe` is from knowledge, not from a run.

What can still differ on Windows:

- A bare name the `PATH` does not hold: no rule covers it (PROGRAM_NOT_FOUND), but approved by a person, or run in a mode that does not ask, it still starts from the broker's directory, `System32` or the Windows directory when piped. In a terminal it is an error.
- A batch file in a terminal takes no argument with any of `& | < > ^ % ! " ( )` or a line break, also where it would be harmless (`npm run x -- "a (b)"`), and does not start from a path with one of these but the parentheses, or with `,`, `;` or `=` and no space. The same call without a terminal works, but for a line break, which the standard library refuses.
- A name whose first match is a file Windows cannot start (a script without an extension, or a `.js`) is an error; before, a later `.exe` of that name ran, which is not the one the rule named.
- Inside a script the shell searches by its own rules: Git's `bash` does not take `.cmd`, and a launcher of Git's may put its own directories first.

## Not proven

- The classifier is a tripwire, not a sandbox. What it does not see:
  - A command word built at run time: `$(echo npm) ci`, `X=curl; $X URL`, `eval "$X"`, a script from `<(…)`, a pipe through anything but `echo`, `printf` or `cat`, a glob or a partial brace in a program's name, zsh's `=curl`. It is unclassified, and AUTONOMOUS runs an unclassified command without a card by design (QUAL-PX-144, "an unknown project tool"). It never carries the dependency_install receipt.
  - A program nobody listed, also one that starts another (`watch`, `parallel`, `uv run curl`, `poetry run curl`, `bundle exec curl`). Beside an install an unknown tool keeps the flag (`npm ci && mytool build`, required by run_control.rs), so an unlisted downloader given a bare host name does too.
  - What a project's own script, makefile, test or configuration does, and code on an interpreter's standard input (`python3 - <<EOF`), which is unclassified and not scanned.
  - Programs written in another program's language: awk beyond `system(`, sed's `w` and `e`, sqlite, jq, vim.
  - Where the workspace is. `/tmp/x`, `/Users/me/other/x`, `~/notes.txt` and a `cd` to such a place are not stated as outside it; a path that climbs out, a system location, a home dotfile and a credential store are. A link inside the workspace is not followed.
  - The operands of `xargs` (`… | xargs sed -i`), a shell function's use of its own standard input or arguments, `CDPATH`, aliases.
  - One bash 3.2 quirk (macOS `/bin/bash`): it ends a `$(…)` at the first `)` of a here-document body inside it. Text written to use that runs there and is read here as the body.
  - `npm run ci`, `npm run setup` and the like are called a network reach because any word of the line is matched: an overblock older than this work.
- A `.npmrc` (or `.yarnrc`, `.cargo/config.toml`) written in the repository redirects a later, separate install without a card; it is in the diff. The classifier judges one call.
- yarn, bun, fish, busybox, Composer, PowerShell and `cmd` are not on the machine used: their forms are classified from their documentation, by argv only. The Core tests cover npm, pnpm, yarn, bun, curl, go, make, cp, sed, fd and deno as stand-ins, and the real bash. How dash, ksh and zsh differ is by the reports and by argv.
- The new platform-neutral tests have run on macOS only until a hosted run executes them on Linux and Windows. `npm` there is a compiled stand-in, not the real `npm.cmd`.
- A larger repository, other models, a cost-capped run.

Status ceiling: E2E_PROVEN. COMPLETE needs a hosted run of this commit green on the three platforms.
