---
id: DR-PX-2026-12-17-024
title: A project command is one transaction, so QUAL-PX-063 has no pending phase to report; the imported-task clause waits for a session import to exist
status: proposed
date: 2026-12-17
supersedes: none
approved_by: none yet (proposed; the owner decides)
---

# DR-PX-2026-12-17-024: project commands are atomic, and imported tasks are not here yet

> **Proposed, not accepted.** An agent drafted this record for the owner to accept, change or reject. Until it is accepted, docs/62 stands as written, and no status, requirement or qualification moves because of this text.

## 1. Trigger and evidence

PX-063 (project records and membership) is built, and the graph holds it at REAL_TESTING. Two clauses of its card and qualification do not describe the product.

- **A pending operation.** The card says: "Add and remove are two-phase, recoverable operations". QUAL-PX-063 asks that a `SIGKILL` "between the two phases of an add is reconciled at startup to one consistent state and the pending operation is reported once". QUAL-PX-064 asks that "a project with a pending two-phase operation shows the pending state". The code has no second phase, so nothing is ever pending. docs/97 records this reading as the reason the row is held.
- **An imported task.** QUAL-PX-063 asks that an imported task is refused. Modbit cannot import a session: no `TaskOrigin`, command, event or screen for it exists. The refusal cannot be exercised.

A third point is only a name. The wiring lines of the PX-063 and PX-064 cards name a `SetTaskProject` message in `surface.proto`. The product has `AddProjectMember` and `RemoveProjectMember` in `projects.proto`.

## 2. Current behavior

- **One transaction.** Each project command appends one event through `execute_command`. The checked event, its rows in `projects` and `project_members` and the command record commit together (`services/modbit-core/src/projects.rs`, `append`).
- **A kill leaves the old state or the new one.** `services/modbit-core/tests/projects_px.rs` aborts the real Core before the append, inside the transaction and after the commit, for every project command. It compares the tables with the log on disk before any recovery runs. A move between two projects and a batch of adds are covered too.
- **The client learns the outcome from its retry.** The same command id is answered as a replay when the first attempt committed, and is applied when it did not. The event is in the log once.
- **Startup still checks.** Recovery compares the tables with the log, rebuilds them when they differ and reports it in the recovery notes.
- **Origins.** `is_top_level` (`crates/domain/src/project.rs`) names every `TaskOrigin` with no wildcard. An import origin added later does not compile until someone decides whether it may join.

## 3. Proposed replacement

**Decision 1: accept the single-transaction reading.** Three texts in docs/62 change.

1. PX-063 card, scope. Replace "Add and remove are two-phase, recoverable operations: a Core killed between phases is reconciled at startup to either the old or the new membership, never a mixture." with "Every project command is one transaction: a Core killed at any point of it leaves either the old or the new state, never a mixture, and no operation is ever pending."
2. QUAL-PX-063. Replace "`SIGKILL` between the two phases of an add is reconciled at startup to one consistent state and the pending operation is reported once" with "a Core killed before, inside or after the transaction of any project command leaves the old or the new state on disk, the event is in the log at most once, and the client's retry of the same command id is answered as a replay when the first attempt committed".
3. QUAL-PX-064. Replace "a project with a pending two-phase operation shows the pending state" with "a project command whose answer was lost shows the Core's state after the reconnect, never a guess". PX-064 proves the new clause; this record claims no proof of it.

**Decision 2: the imported-task clause is not applicable until a session import exists.** It stays in QUAL-PX-063 with the words "(applies when a session import exists)". The row that adds an import also adds the refusal and its test. AFW-J03 in docs/65 is unchanged: imported sessions may not join.

**Decision 3: correct the message names.** In the wiring lines of PX-063 and PX-064, `SetTaskProject` becomes `AddProjectMember` and `RemoveProjectMember`, and for PX-063 `surface.proto` becomes `projects.proto`.

**Alternatives considered:**

- **B. Build the two phases**: a durable intent, then a commit, with a startup pass and a pending state in the protocol and the desktop. Not recommended. It adds a state in which membership is undecided, and the code to leave that state, where today there is none. A membership change touches one store, so a second phase has nothing to coordinate.
- **C. Leave the texts as they are.** The row then stays at REAL_TESTING for good, since no test can observe a pending state that cannot occur.

**Owner and tier.** `core-runtime` and `desktop` keep their rows. The tier stays release-critical for PX-063 and iteration for PX-064.

## 4. Migration

None. No event, table or message changes.

## 5. Compatibility

No wire or storage change. Clients already handle a replayed answer.

## 6. Security impact

None to a boundary. The lease, the guards and the refusal codes stay as they are. The exhaustive match fails closed at build time for a new origin.

## 7. Test impact

- **No assertion is weakened or removed.** The kill tests named in section 2 are the proof of decision 1 and already exist.
- **Decision 2** leaves one clause with no test until an import exists. The unit test `every_origin_is_top_level_or_part_of_another_tasks_work` pins the answer for each origin that exists today.
- **On acceptance**, docs/62 changes, and its commit carries this record's trailer. The README ledger row and the docs/97 entry are written, and the dossier is resealed.

## 8. Rollback

Reject the record, or supersede it. docs/62 then keeps or regains its present words, and alternative B becomes the open work of PX-063. No data is affected.

## 9. Approval

Not given. The owner may accept the decisions together or separately.
