# PX-109 task card: structured compaction summary, live-gateway legs

## Live legs (2026-11-29, live-core run 46300039266, branch px-118-live-leg at bafb5181)

- `px109/compaction` passed 16 of 16 for 1.78 USD:
  - an epoch at 76 percent of the 200k window;
  - the model summarizer named by policy, with its usage recorded under its role;
  - the threshold taken from the model window;
  - the pointer holds the exact earlier text;
  - the summary category is non-zero, the conversation falls, and the run finished with `task.complete`.
- `px109/fallback` passed 5 of 5 for 1.57 USD: an extractive epoch with the typed reason `SUMMARIZER_PROVIDER_REJECTED`, and the run finished.
- The records are in `benchmarks/live-results/live-core/46300039266/`. The 429 that failed this leg in run 45221342126 is gone, because the quota is back.

## Leg defect found

`model_fetches_through_the_pointer` filtered `ToolCallSucceeded` by `tool_name`. That event carries only its `result_ref` (`services/modbit-core/src/tools.rs`), so the count was always 0, and the 0 in both runs says nothing. The leg now counts successes through the call's `ToolCallProposed` on the same aggregate (`succeeded_calls_of`). The next dispatch measures it.

## Open

- The QUAL clause "the model fetches an earlier tool result through the transcript pointer" is not yet shown live. It waits on the next dispatch with the fixed count.
- The summarizer default (off unless policy names a model) is the owner's decision.
- Graph unchanged: REAL_TESTING.

## Rerun with the fixed count (2026-11-29, live-core run 46304044194 on ad26184e)

- Both legs passed again (compaction 16/16 for 1.78 USD, fallback 5/5 for 1.51 USD).
- `model_fetches_through_the_pointer` is now a real 0, and the final answer lacks the code word. The leg's goal said "call no other tool", which forbade `artifact.range`. The goal now names `artifact.range` as the one other tool, for an earlier read the context no longer holds. The next dispatch measures the clause.

## Pointer fetch with the tool allowed (2026-11-29, live-core run 46306909912 on 144ae0af)

- Both legs passed again (compaction 16/16 for 1.71 USD, fallback 5/5 for 1.67 USD).
- The goal named `artifact.range`, and the default `direct` projection offers it (`crates/core-runtime/src/projection.rs`). The model still made 0 pointer fetches, and the answer lacks the code word that the epoch summarised away. Three live runs agree.
- So the clause is not met on this model. The structured summary drops a fact the goal names, and the model does not page it back through the pointer.
- Owner question: should the summarizer keep goal-named facts, or should the post-epoch context point at the transcript ref more directly?
- No further dispatches are planned for this clause until that is decided. Graph unchanged: REAL_TESTING.

## A fork during a summary, and the validation mutation (2026-12-17)

Tests only, on branch `fix/px-133-leg-samples`. No product code was changed. macOS arm64, real Core over its socket, scripted provider; Windows and Linux were not run.

- `context_rules_pack.rs`, `px_109_a_fork_during_a_summary_never_gets_it_and_the_source_completes`: the task is forked while the summarizer's answer is held, once for the worker beside the loop and once for the bounded summary the loop waits for.
  - The late summary is refused on the log: `BRANCH_CHANGED` for the worker, `SOURCE_ADVANCED` for the bounded one.
  - No model request of the source or the fork carries it, and the fork opens no epoch.
  - The source still completes its task (`ReadyForReview` through `task.complete`, not a question).
- The mutation QUAL-PX-109 asks for: with citation validation skipped, `px_109_every_way_a_summarizer_can_fail_falls_back_to_the_extractive_epoch` fails on `SUMMARY_FABRICATED_CITATION`. Each of the two staleness checks removed makes the fork test fail. `mutation-check-2026-12-17.txt`: 3 of 3 caught.

Seen on the way, not tested and not changed: the bounded summary is checked against the head of the whole log, so from the code any event of another task during the call would refuse it, not only a fork. The run then asks for another at a later turn.

Still open: the live pointer fetch, the summarizer default, the meaning of "85 percent of the window", completion after a fallback (shown only live, for one reason), and docs 19 and 30, which say nothing of the model summarizer.
