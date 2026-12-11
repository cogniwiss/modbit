//! Trusted Code Review Surface (M2.9; docs/20 "Trusted Code Surface",
//! "Stale reference handling"; REQ-EV-0036 per-hunk review; docs/83 "Agent
//! coding loop"). The Core serves immutable, revision-bound review bundles and
//! code view-models; the user's per-hunk decision is applied through the
//! Workspace File Service as a revision-bound change with provenance
//! `user_review` and, on accept, committed to the worktree branch.

// PX-168 lint policy: this file baselined expect/unwrap sites; new ones need review.
#![allow(clippy::expect_used)]
use std::sync::Arc;

use modbit_domain::event::{Actor, AggregateType};
use modbit_domain::task::{InputMode, Task, TaskEvent, TaskState, WaitReason};
use modbit_domain::{SessionId, TaskId, Timestamp};
use modbit_event_store::{AppendRequest, NewEvent};
use modbit_git::{FileDiff, Repo, apply_selected, parse_unified};
use modbit_protocol::v1 as wire;
use modbit_workspace::WritePrecondition;
use sha2::{Digest, Sha256};

use crate::server::Core;

/// Largest inline code view (docs/30 bounded payloads).
const INLINE_TEXT_LIMIT: usize = 256 * 1024;

fn typed<E: serde::Serialize>(event_type: &str, e: &E, actor: Actor) -> NewEvent {
    let mut ev = NewEvent::new(
        event_type,
        serde_json::to_value(e).expect("serializable"),
        actor,
    );
    ev.occurred_at = Some(Timestamp::now());
    ev
}

pub(crate) fn language_for(path: &str) -> &'static str {
    match path.rsplit('.').next().unwrap_or_default() {
        "rs" => "rust",
        "ts" | "tsx" => "typescript",
        "js" | "mjs" | "cjs" | "jsx" => "javascript",
        "py" => "python",
        "go" => "go",
        "md" => "markdown",
        "json" => "json",
        "toml" => "toml",
        "yml" | "yaml" => "yaml",
        "sh" => "shell",
        _ => "text",
    }
}

fn sha(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// Everything the review needs about the candidate diff.
pub(crate) struct Candidate {
    pub(crate) root: String,
    pub(crate) repo: Repo,
    pub(crate) base_commit: String,
    pub(crate) files: Vec<FileDiff>,
}

/// The verification residue of the task's workspace, when it has one.
pub(crate) async fn residue_of(core: &Core, task: &Task) -> std::collections::BTreeSet<String> {
    match task.workspace_root.as_deref() {
        Some(root) => crate::runtime::candidate_exclusions(core, task, root).await,
        None => std::collections::BTreeSet::new(),
    }
}

pub(crate) fn candidate(
    task: &Task,
    residue: &std::collections::BTreeSet<String>,
) -> Result<Candidate, (String, String)> {
    let root = task.workspace_root.clone().ok_or_else(|| {
        (
            "NO_WORKSPACE".to_owned(),
            "task has no workspace root".to_owned(),
        )
    })?;
    let repo =
        Repo::open(std::path::Path::new(&root)).map_err(|e| ("GIT".to_owned(), e.to_string()))?;
    let base_commit = repo.head().map_err(|e| ("GIT".to_owned(), e.to_string()))?;
    // Untracked files are part of the candidate, as additions in its diff. This
    // is a read behind every Changes and review view, so the person's index
    // stays as it is: a file marked intent-to-add here is one `git clean` then
    // leaves behind. Residue a verification stage produced (bytecode caches,
    // reporter files) is not the agent's work and stays out of the candidate.
    let status = repo
        .status()
        .map_err(|e| ("GIT".to_owned(), e.to_string()))?;
    let untracked: Vec<&str> = status
        .iter()
        .filter(|e| e.code.starts_with('?') && !crate::verify::is_scratch(&e.path))
        .filter(|e| !crate::verify::is_residue(&e.path, residue))
        .map(|e| e.path.as_str())
        .collect();
    let diff = repo
        .diff_worktree_with_untracked(&untracked)
        .map_err(|e| ("GIT".to_owned(), e.to_string()))?;
    let files = parse_unified(&diff.unified)
        .into_iter()
        .filter(|f| !crate::verify::is_scratch(&f.path))
        .filter(|f| !crate::verify::is_residue(&f.path, residue))
        .collect();
    Ok(Candidate {
        root,
        repo,
        base_commit,
        files,
    })
}

async fn load_task(core: &Core, id: &wire::Id) -> Result<Task, (String, String)> {
    let bytes: [u8; 16] = id.value.as_slice().try_into().map_err(|_| {
        (
            "BAD_PAYLOAD".to_owned(),
            "task_id must be 16 bytes".to_owned(),
        )
    })?;
    let task_id = TaskId::from_bytes(bytes);
    core.store
        .lock()
        .await
        .task(&task_id)
        .map_err(|e| ("STORE".to_owned(), e.to_string()))?
        .ok_or_else(|| ("UNKNOWN_TASK".to_owned(), task_id.to_string()))
}

/// `GetReviewBundle`.
pub async fn bundle(
    core: &Core,
    p: &wire::GetReviewBundle,
) -> Result<wire::ReviewBundle, (String, String)> {
    let Some(id) = &p.task_id else {
        return Err(("BAD_PAYLOAD".into(), "task_id required".into()));
    };
    let task = load_task(core, id).await?;
    let residue = residue_of(core, &task).await;
    let cand = candidate(&task, &residue)?;
    // PX-103: where each hunk came from, and which a person accepted. Read
    // from the log before the store is held for the rest of the bundle.
    let attribution = crate::hunks::attribute_candidate(core, &cand).await;
    let accepted = crate::hunks::accepted(core, &task).await;
    let store = core.store.lock().await;
    let mut files = Vec::new();
    for f in &cand.files {
        let old = if f.status == 'A' {
            None
        } else {
            cand.repo
                .show(&cand.base_commit, f.old_path.as_deref().unwrap_or(&f.path))
                .ok()
        };
        let new = if f.status == 'D' {
            None
        } else {
            std::fs::read(std::path::Path::new(&cand.root).join(&f.path)).ok()
        };
        let old_ref = old
            .as_deref()
            .map(|b| store.objects().put(b).unwrap_or_default())
            .unwrap_or_default();
        let new_ref = new
            .as_deref()
            .map(|b| store.objects().put(b).unwrap_or_default())
            .unwrap_or_default();
        files.push(wire::ReviewFile {
            path: f.path.clone(),
            status: f.status.to_string(),
            binary: f.binary,
            old_content_ref: old_ref,
            new_content_ref: new_ref,
            file_revision: new.as_deref().map(sha).unwrap_or_default(),
            hunks: f
                .hunks
                .iter()
                .map(|h| {
                    let info = attribution
                        .get(&f.path)
                        .and_then(|v| v.get(h.index as usize))
                        .cloned()
                        .unwrap_or_default();
                    let digest = crate::hunks::hunk_digest(h);
                    wire::HunkView {
                        index: h.index,
                        header: h.header.clone(),
                        old_start: h.old_start,
                        old_lines: h.old_lines,
                        new_start: h.new_start,
                        new_lines: h.new_lines,
                        lines: h.lines.clone(),
                        tool_call_id: info.call.clone(),
                        tool_name: info.tool.clone(),
                        turn_id: info.turn.clone(),
                        run_id: info.run.clone(),
                        attributed: info.attributed,
                        also_call_ids: info.also.clone(),
                        attribution_basis: if info.basis.is_empty() {
                            "UNATTRIBUTED".to_owned()
                        } else {
                            info.basis.to_owned()
                        },
                        decision: if accepted.contains(&(f.path.clone(), digest.clone())) {
                            "ACCEPTED".to_owned()
                        } else {
                            String::new()
                        },
                        auto_accept_eligible: info.attributed && !f.binary,
                        hunk_digest: digest,
                    }
                })
                .collect(),
        });
    }
    // Competence and verification evidence from the log (task-scoped events).
    let events = store
        .read_session(&task.session_id, 0, usize::MAX)
        .unwrap_or_default();
    let mut plan_json = String::new();
    let mut self_review_json = String::new();
    let mut attributions = Vec::new();
    let mut quarantined = Vec::new();
    let mut invariant_findings = Vec::new();
    let mut evidence_links = Vec::new();
    let mut receipts = 0u32;
    let mut run_ids = Vec::new();
    let mut repair_attempts: Vec<wire::RepairAttemptView> = Vec::new();
    for ev in events
        .iter()
        .filter(|e| e.envelope.task_id == Some(task.task_id))
    {
        let p = store.payload(&ev.envelope).unwrap_or_default();
        match ev.envelope.event_type.as_str() {
            "PlanRecorded" | "PlanRevised" => {
                if let Some(r) = p["plan_ref"].as_str()
                    && let Ok(b) = store.objects().get(r)
                {
                    plan_json = String::from_utf8_lossy(&b).into_owned();
                    evidence_links.push(format!("plan:{r}"));
                }
            }
            "SelfReviewRecorded" => {
                if let Some(r) = p["review_ref"].as_str()
                    && let Ok(b) = store.objects().get(r)
                {
                    self_review_json = String::from_utf8_lossy(&b).into_owned();
                    evidence_links.push(format!("self_review:{r}"));
                }
            }
            "RegressionAttributed" => attributions.push(format!(
                "{}={}",
                p["check_id"].as_str().unwrap_or_default(),
                p["attribution"].as_str().unwrap_or_default()
            )),
            "FlakyCheckQuarantined" => {
                quarantined.push(p["check_id"].as_str().unwrap_or_default().to_owned())
            }
            "DiffInvariantViolated" => invariant_findings.push(format!(
                "{} {} {}: {}",
                p["invariant"].as_str().unwrap_or_default(),
                p["class"].as_str().unwrap_or_default(),
                p["paths"][0].as_str().unwrap_or_default(),
                p["evidence"].as_str().unwrap_or_default()
            )),
            "EffectReceiptAppended" => {
                receipts += 1;
                if let Some(h) = p["receipt"]["receipt_hash"].as_str() {
                    evidence_links.push(format!("receipt:{h}"));
                }
            }
            "RunCreated" => {
                run_ids.push(modbit_domain::RunId::from_bytes(ev.envelope.aggregate_id))
            }
            "RepairAttemptRecorded" => repair_attempts.push(wire::RepairAttemptView {
                ordinal: p["attempt_ordinal"].as_u64().unwrap_or_default() as u32,
                failure_signature: p["failure_signature"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
                hypothesis: p["hypothesis"].as_str().unwrap_or_default().to_owned(),
                intended_fix: p["intended_fix"].as_str().unwrap_or_default().to_owned(),
                ..Default::default()
            }),
            "RepairAttemptConcluded" => {
                let ordinal = p["attempt_ordinal"].as_u64().unwrap_or_default() as u32;
                if let Some(a) = repair_attempts
                    .iter_mut()
                    .rev()
                    .find(|a| a.ordinal == ordinal && a.outcome.is_empty())
                {
                    a.outcome = p["outcome"].as_str().unwrap_or_default().to_owned();
                    a.reverted = p["reverted"].as_bool().unwrap_or_default();
                }
            }
            "RepairEscalated" => repair_attempts.push(wire::RepairAttemptView {
                ordinal: p["attempts"].as_u64().unwrap_or_default() as u32,
                failure_signature: p["failure_signature"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
                outcome: "ESCALATED".into(),
                escalation: p["reason"].as_str().unwrap_or_default().to_owned(),
                ..Default::default()
            }),
            "ToolCallSucceeded" | "ToolCallFailed" => {
                if let Some(r) = p["result_ref"].as_str() {
                    evidence_links.push(format!("tool_result:{r}"));
                }
            }
            _ => {}
        }
    }
    // PX-009: CI results for the pushed commit, as external evidence.
    let ci_evidence = crate::ci_evidence::views(&store, task.task_id);
    let ci_rejected = crate::ci_evidence::rejected_views(&store, task.task_id);
    // PX-127: the pull request's comments the task has seen, untrusted.
    let review_comments = crate::review_comments::threads(&store, task.task_id);
    for c in &ci_evidence {
        if !c.log_ref.is_empty() {
            evidence_links.push(format!("ci_log:{}", c.log_ref));
        }
    }
    let mut verification_runs = Vec::new();
    for run_id in &run_ids {
        for v in store.verification_runs(run_id).unwrap_or_default() {
            for r in &v.report_refs {
                evidence_links.push(format!("report:{r}"));
            }
            verification_runs.push(wire::VerificationRunView {
                verification_run_id: v.verification_run_id.clone(),
                stage: v.stage.clone(),
                status: v.status.clone(),
                candidate_revision: v.candidate_revision.clone(),
                report_refs: v.report_refs.clone(),
                check_ids: v.checks.iter().map(|(c, _)| c.clone()).collect(),
                check_statuses: v.checks.iter().map(|(_, s)| s.clone()).collect(),
            });
        }
    }
    // PX-214: the isolated reviewer's latest result, read back and re-hashed.
    let reviewer = crate::review_findings::bundle_fields(&store, &task);
    drop(store);
    let workspace_revision = match core.tools.workspace(&cand.root).await {
        Ok((ws, _)) => ws.lock().await.revision().number,
        Err(_) => 0,
    };
    Ok(wire::ReviewBundle {
        task_id: Some(id.clone()),
        task_state: format!("{:?}", task.state),
        workspace_revision,
        base_commit: cand.base_commit,
        workspace_root: cand.root,
        files,
        plan_json,
        self_review_json,
        verification_runs,
        attributions,
        quarantined,
        invariant_findings,
        receipts,
        evidence_links,
        ci_evidence,
        review_comments,
        ci_rejected,
        repair_attempts,
        ..reviewer
    })
}

/// `GetCodeView`.
pub async fn code_view(
    core: &Core,
    p: &wire::GetCodeView,
) -> Result<wire::CodeViewModel, (String, String)> {
    let Some(id) = &p.task_id else {
        return Err(("BAD_PAYLOAD".into(), "task_id required".into()));
    };
    let task = load_task(core, id).await?;
    let root = task.workspace_root.clone().ok_or_else(|| {
        (
            "NO_WORKSPACE".to_owned(),
            "task has no workspace root".to_owned(),
        )
    })?;
    let (ws, _) = core
        .tools
        .workspace(&root)
        .await
        .map_err(|e| ("WORKSPACE".to_owned(), e.to_string()))?;
    let read = ws
        .lock()
        .await
        .read(&p.path)
        .map_err(|e| ("PATH".to_owned(), e.to_string()))?;
    let content_ref = core
        .store
        .lock()
        .await
        .objects()
        .put(&read.bytes)
        .map_err(|e| ("STORE".to_owned(), e.to_string()))?;
    let stale =
        !p.expected_file_revision.is_empty() && p.expected_file_revision != read.content_hash;
    let mut changed_ranges = Vec::new();
    let residue = residue_of(core, &task).await;
    if let Ok(cand) = candidate(&task, &residue)
        && let Some(f) = cand.files.iter().find(|f| f.path == p.path)
    {
        for h in &f.hunks {
            let mut line = h.new_start;
            let mut start: Option<u32> = None;
            for l in &h.lines {
                match l.as_bytes().first() {
                    Some(b'+') => {
                        start.get_or_insert(line);
                        line += 1;
                    }
                    Some(b' ') => {
                        if let Some(s) = start.take() {
                            changed_ranges.push(s);
                            changed_ranges.push(line - 1);
                        }
                        line += 1;
                    }
                    _ => {}
                }
            }
            if let Some(s) = start.take() {
                changed_ranges.push(s);
                changed_ranges.push(line - 1);
            }
        }
    }
    let text = if read.bytes.len() <= INLINE_TEXT_LIMIT {
        String::from_utf8_lossy(&read.bytes).into_owned()
    } else {
        String::new()
    };
    Ok(wire::CodeViewModel {
        workspace_revision: read.workspace_revision,
        file_revision: read.content_hash,
        path: p.path.clone(),
        content_ref,
        syntax_language: language_for(&p.path).into(),
        changed_ranges,
        evidence_links: vec![format!("workspace_revision:{}", read.workspace_revision)],
        stale,
        text,
    })
}

/// `DecideReview` (the caller has checked the session lease).
pub async fn decide(
    core: &Core,
    p: &wire::DecideReview,
    actor: Actor,
) -> Result<wire::ReviewDecided, (String, String)> {
    let Some(id) = &p.task_id else {
        return Err(("BAD_PAYLOAD".into(), "task_id required".into()));
    };
    let task = load_task(core, id).await?;
    if task.state != TaskState::ReadyForReview {
        return Err((
            "NOT_REVIEWABLE".into(),
            format!(
                "task is {:?}; only ReadyForReview tasks take a review decision",
                task.state
            ),
        ));
    }
    let residue = residue_of(core, &task).await;
    let cand = candidate(&task, &residue)?;
    let (ws, _) = core
        .tools
        .workspace(&cand.root)
        .await
        .map_err(|e| ("WORKSPACE".to_owned(), e.to_string()))?;
    let current_revision = ws.lock().await.revision().number;
    if p.expected_workspace_revision != 0 && p.expected_workspace_revision != current_revision {
        return Err((
            "STALE_REVIEW".into(),
            format!(
                "review was built at workspace revision {}, the workspace is at {current_revision}; reload the review",
                p.expected_workspace_revision
            ),
        ));
    }
    let decision = match p.decision.as_str() {
        "ACCEPT" => "ACCEPT",
        "RETURN" => "RETURN",
        other => return Err(("BAD_PAYLOAD".into(), format!("unknown decision `{other}`"))),
    };
    // Validate hunk references against the candidate.
    for r in &p.rejected {
        let Some(f) = cand.files.iter().find(|f| f.path == r.path) else {
            return Err((
                "UNKNOWN_HUNK".into(),
                format!("{} is not in the candidate diff", r.path),
            ));
        };
        if r.index as usize >= f.hunks.len() {
            return Err((
                "UNKNOWN_HUNK".into(),
                format!("{}#{} does not exist", r.path, r.index),
            ));
        }
    }
    // REQ-EPR-017 (docs/27 §9.4): an accept is the human decision the
    // gate may be waiting for — and only that. The gate is evaluated at
    // this revision with the decision counted as evidence; unless every
    // other required evidence is present, current and passing, the accept
    // is refused with what is missing. Correct tests never erase this
    // step; this step never erases failed or stale tests.
    let gate_at_accept = if decision == "ACCEPT" {
        let (policy, _) =
            crate::assurance::policy_for(&core.assurance_policy, std::path::Path::new(&cand.root));
        let store = core.store.lock().await;
        let (gate, gate_ref) = crate::gate::evaluate(
            &store,
            &task,
            &policy,
            current_revision,
            &[],
            &[modbit_verification::ReviewEvidence {
                decision: "ACCEPT".into(),
                candidate_revision: current_revision,
                provenance: "user_review".into(),
                reference: "this decision".into(),
            }],
        );
        if gate.verdict != modbit_verification::Verdict::Accept {
            return Err((
                "ACCEPTANCE_NOT_MET".into(),
                format!(
                    "the acceptance gate is {} at revision {current_revision}: {}{}",
                    gate.verdict.label(),
                    if gate.reject_reasons.is_empty() {
                        String::new()
                    } else {
                        format!("rejected ({}) ", gate.reject_reasons.join("; "))
                    },
                    if gate.missing_evidence.is_empty() {
                        String::new()
                    } else {
                        format!("missing {}", gate.missing_evidence.join(", "))
                    }
                ),
            ));
        }
        Some((gate, gate_ref))
    } else {
        None
    };
    let mut accepted = Vec::new();
    let mut rejected = Vec::new();
    let mut reverted = Vec::new();
    let mut touched: Vec<String> = Vec::new();
    let mut commit = None;
    if decision == "ACCEPT" {
        for f in &cand.files {
            let rej: Vec<u32> = p
                .rejected
                .iter()
                .filter(|r| r.path == f.path)
                .map(|r| r.index)
                .collect();
            let acc: Vec<u32> = f
                .hunks
                .iter()
                .map(|h| h.index)
                .filter(|i| !rej.contains(i))
                .collect();
            for i in &acc {
                accepted.push(format!("{}#{i}", f.path));
            }
            for i in &rej {
                rejected.push(format!("{}#{i}", f.path));
            }
            touched.push(f.path.clone());
            if rej.is_empty() || f.binary {
                continue;
            }
            // Rebuild the file from the base text plus the accepted hunks only,
            // through the Workspace File Service (revision-bound, provenance user_review).
            let base = if f.status == 'A' {
                String::new()
            } else {
                String::from_utf8_lossy(
                    &cand
                        .repo
                        .show(&cand.base_commit, f.old_path.as_deref().unwrap_or(&f.path))
                        .unwrap_or_default(),
                )
                .into_owned()
            };
            let rebuilt = apply_selected(&base, &f.hunks, &acc);
            let mut svc = ws.lock().await;
            let current = svc.read(&f.path).ok();
            let pre = WritePrecondition {
                expected_content_hash: current.as_ref().map(|c| c.content_hash.clone()),
                expected_workspace_revision: None,
                expect_absent: false,
            };
            let result = if f.status == 'A' && acc.is_empty() {
                svc.delete(&f.path, pre).map(|_| ())
            } else if current.is_none() {
                svc.create(&f.path, rebuilt.as_bytes(), WritePrecondition::default())
                    .map(|_| ())
            } else {
                svc.atomic_replace(&f.path, rebuilt.as_bytes(), pre)
                    .map(|_| ())
            };
            result.map_err(|e| ("WORKSPACE".to_owned(), format!("{}: {e}", f.path)))?;
            for i in &rej {
                reverted.push(format!("{}#{i}", f.path));
            }
        }
        // Git history reflects the accepted change (docs/51 E2E-001). A new file
        // whose every hunk was rejected is gone and was never in the index, so
        // git has nothing to stage for it and refuses a path that matches
        // nothing.
        let listed: std::collections::HashSet<String> = cand
            .repo
            .status()
            .map_err(|e| ("GIT".to_owned(), e.to_string()))?
            .into_iter()
            .map(|e| e.path)
            .collect();
        let paths: Vec<&str> = touched
            .iter()
            .filter(|p| listed.contains(*p) || std::path::Path::new(&cand.root).join(p).exists())
            .map(String::as_str)
            .collect();
        let message = format!(
            "{}\n\nModbit task {} reviewed: {} hunk(s) accepted, {} rejected\nCandidate workspace revision {}",
            if p.note.trim().is_empty() {
                task.goal_text.clone()
            } else {
                p.note.trim().to_owned()
            },
            task.task_id,
            accepted.len(),
            rejected.len(),
            current_revision
        );
        if !paths.is_empty() {
            let sha = cand
                .repo
                .commit(&message, &paths)
                .map_err(|e| ("GIT".to_owned(), e.to_string()))?;
            commit = Some(sha);
        }
    } else {
        for f in &cand.files {
            for h in &f.hunks {
                accepted.push(format!("{}#{}", f.path, h.index));
            }
        }
    }
    let workspace_revision = ws.lock().await.revision().number;
    let mut events = vec![typed(
        "ReviewDecisionRecorded",
        &TaskEvent::ReviewDecisionRecorded {
            decision: decision.into(),
            candidate_revision: current_revision,
            accepted: accepted.clone(),
            rejected: rejected.clone(),
            commit: commit.clone(),
            note: p.note.clone(),
            provenance: "user_review".into(),
        },
        actor.clone(),
    )];
    if decision == "ACCEPT" {
        events.push(typed(
            "TaskCompleted",
            &TaskEvent::TaskCompleted,
            actor.clone(),
        ));
    } else {
        events.push(typed(
            "TaskReturnedToWork",
            &TaskEvent::TaskReturnedToWork,
            actor.clone(),
        ));
        events.push(typed(
            "TaskWaiting",
            &TaskEvent::TaskWaiting {
                reason: WaitReason::UserInput,
            },
            actor.clone(),
        ));
        if !p.note.trim().is_empty() {
            events.push(typed(
                "TaskInputQueued",
                &TaskEvent::TaskInputQueued {
                    provenance: String::new(),
                    untrusted: false,
                    input_id: format!("review-{}", Timestamp::now().0),
                    mode: InputMode::FollowUp,
                    text: format!("Review feedback: {}", p.note.trim()),
                },
                actor.clone(),
            ));
        }
    }
    let offset = {
        let mut store = core.store.lock().await;
        // REQ-PX-223: the decision is the recorded outcome of the task, and
        // each curated memory item its prompts carried takes it, in the
        // transaction that records the decision.
        let mut reqs = vec![AppendRequest {
            tenant_id: core.tenant_id,
            session_id: task.session_id,
            task_id: Some(task.task_id),
            run_id: None,
            turn_id: None,
            step_id: None,
            aggregate_type: AggregateType::Task,
            aggregate_id: *task.task_id.as_bytes(),
            expected_sequence: None,
            events,
        }];
        reqs.extend(crate::memory::outcome_requests(
            &store,
            core.tenant_id,
            task.session_id,
            task.task_id,
            decision == "ACCEPT",
        ));
        let stored = store
            .append_all(reqs, None)
            .map_err(|e| ("STORE".to_owned(), e.to_string()))?;
        let mut offset = stored.last().map(|e| e.offset).unwrap_or(0);
        // The gate's ACCEPT, with the human decision now on the log as its
        // evidence, recorded on the run it decided for.
        if let Some((gate, gate_ref)) = gate_at_accept
            && let Some(run) = store
                .runs_for_task(&task.task_id)
                .ok()
                .and_then(|r| r.into_iter().next())
        {
            let ev = typed(
                "AcceptanceGateEvaluated",
                &crate::gate::event(&gate, &gate_ref, "", "REVIEW_DECISION"),
                actor.clone(),
            );
            if let Ok(st) = store.append(AppendRequest {
                tenant_id: core.tenant_id,
                session_id: task.session_id,
                task_id: Some(task.task_id),
                run_id: Some(run.run_id),
                turn_id: None,
                step_id: None,
                aggregate_type: AggregateType::Run,
                aggregate_id: *run.run_id.as_bytes(),
                expected_sequence: None,
                events: vec![ev],
            }) && let Some(last) = st.last()
            {
                offset = last.offset;
            }
        }
        offset
    };
    core.last_offset.send_replace(offset);
    // REQ-EPR-010: a person's decision is the request's explicit signal;
    // the record as of it is on the log beside it.
    crate::accounting::append_record(core, task.task_id, "REVIEW_DECIDED", &actor).await;
    let task_state = if decision == "ACCEPT" {
        "Completed"
    } else {
        "Waiting"
    };
    let _ = Arc::new(());
    let _: Option<SessionId> = None;
    Ok(wire::ReviewDecided {
        task_state: task_state.into(),
        commit: commit.unwrap_or_default(),
        reverted,
        workspace_revision,
        offset,
    })
}
