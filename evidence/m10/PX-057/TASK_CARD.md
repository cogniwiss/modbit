# PX-057 task card: the classes, origins and CLI no test covered (2026-12-17)

- Task: PX-057, REQ-PX-057, QUAL-PX-057 (docs/62), owner effects-security, M10. Release-critical.
- Branch `fix/px-133-leg-samples`. **Tests only: no product code was changed, and no fault was found.** The graph was not changed.
- Platform: macOS arm64, real Core over its socket, scripted provider. Windows, Linux and a live gateway were not run.

## Added

| Gap | Test | Result |
| --- | --- | --- |
| `SECRET` and `DELETION` under Run everything | `run_control.rs`, `qual_px_057_a_secret_and_a_deletion_ask_under_run_everything` | Each asks with `ALWAYS_ASK:<class>` and that class alone. Denied; no receipt is authorized. |
| `PUSH` under Run everything | `px_048_changes.rs`, `qual_px_057_a_push_asks_under_run_everything` | Asks, with the classes `NETWORK` and `PUSH`. Denied; the repository and the local bare remote are as they were. The same push then asks again. |
| A rule for a subagent's task | `run_control.rs`, `qual_px_146_a_subagent_does_not_inherit_autonomous_or_a_budget_window` (extended) | `RULE_NOT_ALLOWED` at each of the three scopes. The same rule for the person's own task is accepted. |
| `run-mode` and `allow` from the CLI | `apps/cli/tests/px_057_run_mode.rs` | One script, done by the real `modbit-cli` and by a Desktop client: the same modes, refusals, rules, policy events, asks and receipt decisions. |

The commands the secret and deletion tests name are harmless if they ran: the file and the directory do not exist. None ran, because each was denied.

With the four classes tested before (protected path, outside write, network, escalation), all seven always-ask classes now have a test on the real Core.

## What the push test shows about the reason

`ask_reason` is never `ALWAYS_ASK:PUSH` in the product. The only tool with the push capability also reaches the network, and the reason names the first class. `PUSH` is in `ask_classes`. A `git push` typed in the shell asks as `NETWORK` alone, because the shell classifier states no push capability. Both ask; only the label differs. Nothing was changed.

## Mutations

`mutation-check-2026-12-17.txt`: 9 changes undone one at a time, 9 caught. The classes were removed for real except deletion, which was put under another class so that the command would not run.

## Still open

- "Allowlist with sandbox runs a contained command silently" is not reachable in the product (`FINDING-2026-12-02.md`). The owner chooses between its options A, B and C.
- Docs 23 and 30 do not describe run modes, although the row asks the implementing task for it.
- `RULE_NOT_ALLOWED` for a `local_autonomous` task has no test.
