//! Verification Engine binding (M2.8, docs/64): commands run through the
//! process broker, raw output and reports land in the object store, and
//! every stage is recorded on the agent Run as events.

// PX-168 lint policy: this file baselined expect/unwrap sites; new ones need review.
#![allow(clippy::expect_used)]
use std::path::Path;

use modbit_domain::event::Actor;
use modbit_domain::run::{CheckSummary, RunEvent};
use modbit_event_store::{EventStore, ObjectStore};
use modbit_protocol::v1::ExecRequest;
use modbit_terminal::{Event, ExecClient};
use modbit_tools::pipeline::ExecTarget;
use modbit_verification::engine::BoxFuture;
use modbit_verification::{
    ArtifactSink, ChangedFile, CommandRunner, Quarantine, RawRun, Stage, VerificationRun,
};

/// Runs verification commands through `modbit-execd`.
pub struct BrokerRunner {
    /// Broker target (`None` = no broker: every command is UNKNOWN).
    pub target: Option<ExecTarget>,
    /// Execution profile label carried on requests.
    pub execution_profile: String,
    /// The run's cancellation (docs/23 "Emergency stop", M9.5): a command
    /// still running when the run is cancelled is cancelled at the broker —
    /// its process group is killed — and reported cancelled, instead of
    /// running to its exit or timeout.
    pub cancel: Option<tokio_util::sync::CancellationToken>,
    /// What the Capability Kernel decides a repository-defined command
    /// under (FIX-03). `None` = nothing to decide it with: such a command
    /// is refused, never run unchecked.
    pub kernel: Option<KernelGate>,
}

/// The authority a repository-defined verification command is decided under:
/// the task's lease and execution profile, the session's emergency stop and
/// the configuration snapshot in force, exactly what a `test.run` call by the
/// model is decided under.
pub struct KernelGate {
    /// The task's lease, when it holds one.
    pub lease: Option<modbit_domain::lease::CapabilityLease>,
    /// Task execution profile.
    pub execution_profile: String,
    /// The task's mode posture in force (PX-051).
    pub mode: modbit_domain::mode::TaskMode,
    /// Session emergency stop is active.
    pub emergency_stopped: bool,
    /// Resolved configuration the task runs under.
    pub config: std::sync::Arc<modbit_policy::config::ResolvedConfig>,
}

impl KernelGate {
    /// The kernel's decision for running `argv` as check `check_id`: a
    /// shell effect (`shell.exec`, the class of `test.run`) under the task's
    /// lease. Anything but ALLOW refuses the command with the kernel's code.
    pub fn decide(&self, check_id: &str, argv: &[String]) -> Result<(), String> {
        use sha2::Digest;
        let mut h = sha2::Sha256::new();
        h.update(check_id.as_bytes());
        for a in argv {
            h.update([0]);
            h.update(a.as_bytes());
        }
        let intent_hash = hex::encode(h.finalize());
        let required = vec!["shell.exec".to_owned()];
        let decision =
            modbit_policy::CapabilityKernel::default().decide(&modbit_policy::KernelRequest {
                tool_name: "verification.configured_command",
                effect_class: modbit_domain::toolcall::EffectClass::ReversibleWrite,
                required_capabilities: &required,
                execution_profile: &self.execution_profile,
                mode: self.mode,
                lease: self.lease.as_ref(),
                // A configured check names no resource the host can resolve.
                targets: &[],
                approval: None,
                intent_hash: &intent_hash,
                config: Some(&self.config),
                // A configured check is the repository's own, decided by the
                // kernel and the person; no run mode approves it.
                run: None,
                emergency_stopped: self.emergency_stopped,
                now: modbit_domain::Timestamp::now(),
            });
        match decision {
            modbit_policy::KernelDecision::Allow { .. } => Ok(()),
            modbit_policy::KernelDecision::Deny { code, reason } => Err(format!(
                "capability kernel denied `{check_id}`: {code}: {reason}"
            )),
            modbit_policy::KernelDecision::ApprovalRequired { reason, .. } => Err(format!(
                "capability kernel requires an approval for `{check_id}` and a verification stage cannot ask: {reason}"
            )),
        }
    }
}

/// What the Capability Kernel says of an effect a person asked for.
pub(crate) enum UserEffect {
    /// Allowed under this rule.
    Allowed(String),
    /// The policy asked for an approval and the person's own command, made
    /// under the session lease, stands for it.
    ApprovedByCommand(String),
    /// Never: the kernel's code and reason.
    Denied(String, String),
}

impl KernelGate {
    /// The kernel's decision for an effect a PERSON asked the Core to carry
    /// out on the task's behalf (`KillTerminal`): decided as the same tool
    /// call the agent would make — `shell.exec`, a reversible write — under
    /// the task's lease, profile, mode and configuration. A denial is final.
    /// An approval the policy would ask a person for is the person's own
    /// command, so it needs no second one.
    pub(crate) fn decide_user_effect(&self, tool_name: &str, intent: &str) -> UserEffect {
        use sha2::Digest;
        let intent_hash = hex::encode(sha2::Sha256::digest(intent.as_bytes()));
        let required = vec!["shell.exec".to_owned()];
        match modbit_policy::CapabilityKernel::default().decide(&modbit_policy::KernelRequest {
            tool_name,
            effect_class: modbit_domain::toolcall::EffectClass::ReversibleWrite,
            required_capabilities: &required,
            execution_profile: &self.execution_profile,
            mode: self.mode,
            lease: self.lease.as_ref(),
            targets: &[],
            approval: None,
            intent_hash: &intent_hash,
            config: Some(&self.config),
            run: None,
            emergency_stopped: self.emergency_stopped,
            now: modbit_domain::Timestamp::now(),
        }) {
            modbit_policy::KernelDecision::Allow { rule, .. } => UserEffect::Allowed(rule),
            modbit_policy::KernelDecision::Deny { code, reason } => {
                UserEffect::Denied(code, reason)
            }
            modbit_policy::KernelDecision::ApprovalRequired { reason, .. } => {
                UserEffect::ApprovedByCommand(reason)
            }
        }
    }
}

impl CommandRunner for BrokerRunner {
    fn authorize<'a>(
        &'a self,
        check_id: &'a str,
        argv: &'a [String],
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            match &self.kernel {
                Some(k) => k.decide(check_id, argv),
                None => Err(format!(
                    "`{check_id}` is defined by repository content and no capability kernel context was attached"
                )),
            }
        })
    }

    fn run<'a>(
        &'a self,
        argv: &'a [String],
        cwd: &'a Path,
        env: &'a [(String, String)],
        timeout_ms: u64,
    ) -> BoxFuture<'a, RawRun> {
        Box::pin(async move {
            let Some(target) = &self.target else {
                return RawRun {
                    exit_code: None,
                    stderr: "no terminal broker attached".into(),
                    ..Default::default()
                };
            };
            let req = ExecRequest {
                request_id: format!("verify-{}", modbit_domain::EventId::new()),
                argv: argv.to_vec(),
                cwd: cwd.to_string_lossy().into_owned(),
                env: env.iter().cloned().collect(),
                inherit_env: true,
                timeout_ms,
                pty: false,
                stdin_mode: "closed".into(),
                output_budget_bytes: 1 << 20,
                execution_profile: self.execution_profile.clone(),
                capability_lease_id: None,
                terminal_session_id: None,
                owner: String::new(),
                pty_rows: 0,
                pty_cols: 0,
            };
            let mut client = match ExecClient::connect(&target.endpoint, &target.boot_secret).await
            {
                Ok(c) => c,
                Err(e) => {
                    return RawRun {
                        exit_code: None,
                        stderr: format!("broker unavailable: {e}"),
                        ..Default::default()
                    };
                }
            };
            if let Err(e) = client.exec(req).await {
                return RawRun {
                    exit_code: None,
                    stderr: format!("broker send: {e}"),
                    ..Default::default()
                };
            }
            let (mut out, mut err) = (Vec::new(), Vec::new());
            let mut session_id: Option<String> = None;
            let mut cancel_sent = false;
            let cancel = self.cancel.clone().unwrap_or_default();
            loop {
                let next = tokio::select! {
                    n = client.next() => n,
                    () = cancel.cancelled(), if !cancel_sent => {
                        cancel_sent = true;
                        // The broker ends the process with its group and
                        // answers with an Exited that says cancelled; a
                        // cancel that arrives before Started is sent as soon
                        // as the session is known.
                        if let Some(sid) = &session_id {
                            let _ = client.cancel(sid).await;
                        }
                        continue;
                    }
                };
                match next {
                    Ok(Some(Event::Started(st))) => {
                        if cancel_sent {
                            let _ = client.cancel(&st.session_id).await;
                        }
                        session_id = Some(st.session_id);
                    }
                    Ok(Some(Event::Output(o))) => {
                        if o.stream == "stderr" {
                            err.extend(o.data);
                        } else {
                            out.extend(o.data);
                        }
                    }
                    Ok(Some(Event::Exited(x))) => {
                        return RawRun {
                            exit_code: x.exit_code,
                            stdout: String::from_utf8_lossy(&out).into_owned(),
                            stderr: String::from_utf8_lossy(&err).into_owned(),
                            reporter_file: None,
                            timed_out: x.timed_out,
                            cancelled: x.cancelled || cancel_sent,
                        };
                    }
                    Ok(Some(_)) => {}
                    Ok(None) | Err(_) => {
                        return RawRun {
                            exit_code: None,
                            stdout: String::from_utf8_lossy(&out).into_owned(),
                            stderr: format!(
                                "{}\nbroker connection ended before exit",
                                String::from_utf8_lossy(&err)
                            ),
                            ..Default::default()
                        };
                    }
                }
            }
        })
    }
}

/// Object store as the artifact sink.
pub struct ObjectSinkAdapter(pub ObjectStore);

impl ArtifactSink for ObjectSinkAdapter {
    fn put(&self, bytes: &[u8]) -> String {
        self.0.put(bytes).unwrap_or_default()
    }
}

/// Check summaries for the log.
#[must_use]
pub fn summaries(run: &VerificationRun) -> Vec<CheckSummary> {
    run.checks()
        .into_iter()
        .map(|c| CheckSummary {
            check_id: c.check_id.clone(),
            kind: format!("{:?}", c.kind).to_lowercase(),
            status: format!("{:?}", c.status).to_uppercase(),
            duration_ms: c.duration_ms,
            error_class: c.error_class.clone(),
            message_fingerprint: c.message_fingerprint.clone(),
            path: c.location.path.clone(),
        })
        .collect()
}

/// Events recording a stage (and its quarantines) on the agent Run.
#[must_use]
pub fn stage_events(
    run: &VerificationRun,
    quarantines: &[Quarantine],
    actor: &Actor,
) -> Vec<modbit_event_store::NewEvent> {
    let typed = |t: &str, e: &RunEvent| {
        let mut ev = modbit_event_store::NewEvent::new(
            t,
            serde_json::to_value(e).expect("serializable"),
            actor.clone(),
        );
        ev.occurred_at = Some(modbit_domain::Timestamp::now());
        ev
    };
    let mut out = Vec::new();
    let status = format!("{:?}", run.status).to_uppercase();
    match run.stage {
        Stage::Baseline => out.push(typed(
            "VerificationBaselineRecorded",
            &RunEvent::VerificationBaselineRecorded {
                verification_run_id: run.verification_run_id.clone(),
                plan_ref: run.plan_ref.clone(),
                candidate_revision: run.candidate_revision.clone(),
                environment_digest: run.environment_digest.clone(),
                status,
                report_refs: run.report_refs.clone(),
                checks: summaries(run),
            },
        )),
        stage => out.push(typed(
            "VerificationRunRecorded",
            &RunEvent::VerificationRunRecorded {
                verification_run_id: run.verification_run_id.clone(),
                stage: format!("{stage:?}").to_uppercase(),
                plan_ref: run.plan_ref.clone(),
                candidate_revision: run.candidate_revision.clone(),
                environment_digest: run.environment_digest.clone(),
                status,
                report_refs: run.report_refs.clone(),
                checks: summaries(run),
            },
        )),
    }
    for q in quarantines {
        out.push(typed(
            "FlakyCheckQuarantined",
            &RunEvent::FlakyCheckQuarantined {
                check_id: q.check_id.clone(),
                first_run_id: q.first_run_id.clone(),
                rerun_id: q.rerun_id.clone(),
                candidate_revision: q.candidate_revision.clone(),
            },
        ));
    }
    out
}

/// The untracked paths of a working tree right now: what a verification
/// stage is compared against before and after it runs, so the files it
/// creates can be told apart from the agent's writes.
#[must_use]
pub fn untracked_paths(root: &Path) -> std::collections::BTreeSet<String> {
    let Ok(repo) = modbit_git::Repo::open(root) else {
        return std::collections::BTreeSet::new();
    };
    repo.status()
        .unwrap_or_default()
        .into_iter()
        .filter(|e| e.code.starts_with('?'))
        .map(|e| e.path)
        .collect()
}

/// Whether a path is Modbit's own scratch in a working tree (the file
/// service's temporary files, a reporter's output, the guest's browser
/// profile): named `.modbit-*`, never the repository's `.modbit/` directory.
/// That directory holds the project's configuration, rules, skills and
/// verification commands, so a change under it is a change to be judged and
/// reviewed, not scratch to be left out of the candidate (FIX-04).
#[must_use]
pub fn is_scratch(path: &str) -> bool {
    path.starts_with(".modbit-")
}

/// Whether a path is inside a residue entry (a directory recorded as residue
/// covers everything under it).
#[must_use]
pub fn is_residue(path: &str, residue: &std::collections::BTreeSet<String>) -> bool {
    residue.iter().any(|r| {
        let r = r.trim_end_matches('/');
        path == r || path.starts_with(&format!("{r}/"))
    })
}

/// What Git would record for `rel` in the working tree at `root`.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Recorded {
    /// A regular file of this tree.
    File,
    /// A link: the name it points at, never what is there.
    Link(String),
    /// Nothing: absent, a directory, or only reachable through a directory
    /// that is a link (Git calls such a tracked file deleted).
    Nothing,
}

/// Classify `rel` without following a link at any hop.
pub(crate) fn recorded(root: &Path, rel: &str) -> Recorded {
    let at = root.join(rel);
    let linked = |p: &Path| std::fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_symlink());
    let parents_are_real = at
        .ancestors()
        .skip(1)
        .take_while(|p| *p != root && p.starts_with(root))
        .all(|p| !linked(p))
        && match (at.parent().map(Path::canonicalize), root.canonicalize()) {
            (Some(Ok(parent)), Ok(root)) => parent.starts_with(root),
            _ => false,
        };
    if !parents_are_real {
        return Recorded::Nothing;
    }
    if linked(&at) {
        return std::fs::read_link(&at).map_or(Recorded::Nothing, |t| {
            Recorded::Link(t.to_string_lossy().into_owned())
        });
    }
    if at.is_file() {
        Recorded::File
    } else {
        Recorded::Nothing
    }
}

/// The working tree's changes against HEAD as `ChangedFile`s (whole-diff
/// invariants), leaving out the residue verification stages produced: those
/// files are not the agent's writes and the invariants judge the agent.
#[must_use]
pub fn changed_files(
    root: &Path,
    residue: &std::collections::BTreeSet<String>,
) -> Vec<ChangedFile> {
    let Ok(repo) = modbit_git::Repo::open(root) else {
        return vec![];
    };
    let Ok(entries) = repo.status() else {
        return vec![];
    };
    entries
        .into_iter()
        .filter(|e| !is_scratch(&e.path))
        .filter(|e| !is_residue(&e.path, residue))
        .map(|e| {
            let old = repo
                .show("HEAD", &e.path)
                .ok()
                .map(|b| String::from_utf8_lossy(&b).into_owned());
            let new = match recorded(root, &e.path) {
                Recorded::File => std::fs::read(root.join(&e.path))
                    .ok()
                    .map(|b| String::from_utf8_lossy(&b).into_owned()),
                Recorded::Link(target) => Some(target),
                Recorded::Nothing => None,
            };
            ChangedFile {
                path: e.path,
                old,
                new,
            }
        })
        .collect()
}

/// The model's bounded view of a run: failing checks first, then references (REQ-EV-0107).
#[must_use]
pub fn observation(run: &VerificationRun, store: &EventStore) -> String {
    let _ = store;
    let mut text = format!(
        "verification_run: {}\nstage: {:?}\nstatus: {:?}\ncandidate_revision: {}\n",
        run.verification_run_id, run.stage, run.status, run.candidate_revision
    );
    let failing = run
        .checks()
        .into_iter()
        .filter(|c| {
            matches!(
                c.status,
                modbit_verification::CheckStatus::Fail
                    | modbit_verification::CheckStatus::Error
                    | modbit_verification::CheckStatus::Timeout
                    | modbit_verification::CheckStatus::Unknown
            )
        })
        .collect::<Vec<_>>();
    text.push_str(&format!(
        "checks: {} failing / {} total\n",
        failing.len(),
        run.checks().len()
    ));
    for c in &failing {
        text.push_str(&format!(
            "- {} [{:?}] {}{}{}\n",
            c.check_id,
            c.status,
            c.error_class.as_deref().unwrap_or("-"),
            c.location
                .path
                .as_ref()
                .map(|p| format!(
                    " at {p}{}",
                    c.location.line.map(|l| format!(":{l}")).unwrap_or_default()
                ))
                .unwrap_or_default(),
            c.message_excerpt
                .as_ref()
                .map(|m| format!(
                    "\n    {}",
                    m.lines().take(6).collect::<Vec<_>>().join("\n    ")
                ))
                .unwrap_or_default()
        ));
    }
    let flaky: Vec<&str> = run
        .checks()
        .into_iter()
        .filter(|c| c.status == modbit_verification::CheckStatus::Flaky)
        .map(|c| c.check_id.as_str())
        .collect();
    if !flaky.is_empty() {
        text.push_str(&format!(
            "quarantined (FLAKY, excluded from failure signatures): {}\n",
            flaky.join(", ")
        ));
    }
    for r in &run.reports {
        text.push_str(&format!(
            "report {:?} {} parser={} confidence={:?} raw_output_ref={}\n",
            r.stage, r.report_id, r.parser.adapter, r.parser.confidence, r.raw_output_ref
        ));
    }
    text.push_str("(page any raw log with artifact.range on its raw_output_ref)\n");
    text
}

/// The generated adversarial checks of a COMPLETION candidate (PX-135,
/// REQ-EPR-017), derived by the Verification Engine's own module and judged
/// by the one Acceptance Gate like any other check. Static checks read the
/// candidate files and the tree; the boundary check re-runs the plan's own
/// mandatory check commands over mutants in a scratch copy through `runner`
/// (a repository-defined command is first decided by the Capability Kernel;
/// a refusal means no mutant runs and the check is UNKNOWN, never a pass).
pub async fn adversarial_checks(
    runner: &BrokerRunner,
    plan: &modbit_verification::VerificationPlan,
    root: &Path,
    scratch: &Path,
    env: &[(String, String)],
    files: &[ChangedFile],
) -> Vec<modbit_verification::adversarial::GeneratedCheck> {
    use modbit_verification::adversarial::{
        Class, GeneratedCheck, MutationOptions, Status, boundary_check, static_checks,
    };
    let declared: Vec<String> = plan
        .declared_changes
        .iter()
        .map(|(c, _)| c.clone())
        .collect();
    let mut out = static_checks(root, files, &declared);
    let mut commands: Vec<Vec<String>> = Vec::new();
    let mut refused: Option<String> = None;
    for c in plan
        .commands
        .iter()
        .filter(|c| c.mandatory && (c.id.starts_with("suite:") || c.is_repo_defined()))
    {
        if c.is_repo_defined()
            && let Err(e) = runner.authorize(&c.id, &c.argv).await
        {
            refused = Some(e);
            break;
        }
        // A boundary is pinned by a test that runs. A check that is only an
        // exit code (`git --version`, a grep) cannot kill a mutant, so it is
        // not a candidate for the check: a repository whose mandatory checks
        // run no test gets the static checks and no mutation evidence.
        if modbit_verification::detect(&c.argv)
            != modbit_verification::RunnerFamily::ConfiguredCommand
            || c.argv.iter().any(|a| a == "test" || a == "--test")
        {
            commands.push(c.argv.clone());
        }
    }
    out.push(match refused {
        Some(why) => GeneratedCheck {
            class: Class::BoundaryNotPinned,
            status: Status::Unknown,
            findings: vec![why],
        },
        None if commands.is_empty() => GeneratedCheck {
            class: Class::BoundaryNotPinned,
            status: Status::Skip,
            findings: vec![
                "no mandatory check command runs tests; a boundary cannot be pinned by it".into(),
            ],
        },
        None => {
            boundary_check(
                runner,
                &commands,
                root,
                scratch,
                env,
                files,
                &MutationOptions::default(),
            )
            .await
        }
    });
    out
}

/// A generated check as the run record carries it: the check id, kind
/// `adversarial`, its status and the typed class
/// (`ADVERSARIAL_TEST_WEAKENING`, ...); the fingerprint is the digest of the
/// findings, which `report_ref` holds in full.
#[must_use]
pub fn adversarial_summary(c: &modbit_verification::adversarial::GeneratedCheck) -> CheckSummary {
    let e = c.to_evidence();
    CheckSummary {
        check_id: e.check_id,
        kind: e.kind,
        status: e.status,
        duration_ms: 0,
        error_class: (c.status != modbit_verification::adversarial::Status::Pass).then(|| {
            match c.class {
                modbit_verification::adversarial::Class::TestWeakening => {
                    "ADVERSARIAL_TEST_WEAKENING"
                }
                modbit_verification::adversarial::Class::VacuousPass => "ADVERSARIAL_VACUOUS_PASS",
                modbit_verification::adversarial::Class::OverfitLiteral => {
                    "ADVERSARIAL_OVERFIT_LITERAL"
                }
                modbit_verification::adversarial::Class::BoundaryNotPinned => {
                    "ADVERSARIAL_BOUNDARY_NOT_PINNED"
                }
            }
            .to_owned()
        }),
        message_fingerprint: Some(c.digest()),
        path: None,
    }
}

#[cfg(test)]
mod linked_path_tests {
    use super::*;

    /// A link among the candidate's changes is judged as what Git records for
    /// it, its target's name: the file it points at is not the candidate's,
    /// and its lines must not come back in a finding.
    #[cfg(unix)]
    #[test]
    fn a_changed_link_is_its_target_and_never_the_file_it_points_at() {
        let outside = tempfile::tempdir().unwrap();
        for f in ["secret.ts", "own.ts"] {
            std::fs::write(outside.path().join(f), "console.log(\"OUTSIDE\")\n").unwrap();
        }
        let d = tempfile::tempdir().unwrap();
        let root = d.path();
        let git = |args: &[&str]| {
            assert!(modbit_git::output(root, args).unwrap().status.success());
        };
        std::fs::create_dir(root.join("src")).unwrap();
        std::fs::write(root.join("src/own.ts"), "one\n").unwrap();
        std::fs::write(root.join("kept.ts"), "one\n").unwrap();
        git(&["init", "-q", "-b", "main"]);
        git(&["add", "-A"]);
        git(&[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@e",
            "commit",
            "-q",
            "-m",
            "base",
        ]);
        std::fs::write(root.join("kept.ts"), "two\n").unwrap();
        let target = outside.path().join("secret.ts");
        std::os::unix::fs::symlink(&target, root.join("link.ts")).unwrap();
        // A tracked directory replaced by a link: Git says its file is gone.
        std::fs::remove_dir_all(root.join("src")).unwrap();
        std::os::unix::fs::symlink(outside.path(), root.join("src")).unwrap();

        let files = changed_files(root, &std::collections::BTreeSet::new());
        let new = |p: &str| files.iter().find(|f| f.path == p).map(|f| f.new.clone());
        assert_eq!(new("kept.ts"), Some(Some("two\n".into())), "{files:?}");
        assert_eq!(
            new("link.ts"),
            Some(Some(target.to_string_lossy().into_owned())),
            "{files:?}"
        );
        assert_eq!(new("src/own.ts"), Some(None), "{files:?}");
        assert!(
            files
                .iter()
                .all(|f| !f.new.as_deref().unwrap_or("").contains("OUTSIDE")),
            "{files:?}"
        );
    }
}
