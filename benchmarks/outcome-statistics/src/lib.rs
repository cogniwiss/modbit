//! Outcome statistics (REQ-EPR-015, docs/27 and docs/38): immutable,
//! versioned snapshots of what actually happened, keyed exactly, and joined by
//! a pinned `stats_version`.
//!
//! This is the dataset the Model Registry deliberately does not hold. The
//! registry says what exists and what it costs today; this says what was
//! observed, and it is a separate version so that changing one cannot rewrite
//! the other. A compiler pins both and joins them independently.
//!
//! Three rules keep a snapshot honest.
//!
//! Counts are derived, never declared. A caller supplies attributable samples
//! and the snapshot counts them; a record that claims a sample count its
//! samples do not support is refused.
//!
//! The same outcome counted twice is still one outcome. Samples are identified
//! by the outcome they came from, so replaying events cannot inflate a mean.
//!
//! A sparse key stays low-confidence. The interval is a Wilson score interval,
//! which stays wide when `n` is small, and a key below the sample threshold is
//! marked low-confidence so nothing can qualify a cheap plan on three
//! observations.

#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// The schema a snapshot is written at.
pub const STATS_SCHEMA_VERSION: u32 = 1;

/// Observations below this count are low-confidence whatever their mean.
pub const MIN_CONFIDENT_SAMPLES: u32 = 30;

/// What this dataset is, carried with it.
pub const NOTE: &str = "Observations, not predictions. A mean with a wide interval is a wide interval: a key below the sample threshold is low-confidence and must not qualify a cheaper plan. The Model Registry holds no part of this, and a new registry generation does not rewrite an observation.";

/// The exact keys observations are grouped under (docs/38: solver, joint
/// escalation, reviewer family and revision finding).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum StatKey {
    /// What a solver did, with the Skill and harness it did it under.
    Solver {
        /// Model id.
        model: String,
        /// Skill that ran, or `none`.
        skill: String,
        /// Harness identity.
        harness: String,
    },
    /// What an escalation did: the joint key of where it came from, where it
    /// went, the gate that asked for it, the repository and the verification.
    Escalation {
        /// Model that was rejected.
        from_model: String,
        /// Model that was escalated to.
        to_model: String,
        /// Acceptance gate that rejected.
        gate: String,
        /// Repository the work was in.
        repository: String,
        /// Verification that judged it.
        verification: String,
    },
    /// What a reviewer family did.
    Reviewer {
        /// Model family.
        family: String,
    },
    /// What a revision did about one class of finding.
    Revision {
        /// Finding class.
        finding_class: String,
    },
}

impl StatKey {
    /// The stable id this key joins on.
    #[must_use]
    pub fn key_id(&self) -> String {
        match self {
            Self::Solver {
                model,
                skill,
                harness,
            } => format!("solver|{model}|{skill}|{harness}"),
            Self::Escalation {
                from_model,
                to_model,
                gate,
                repository,
                verification,
            } => format!("escalation|{from_model}|{to_model}|{gate}|{repository}|{verification}"),
            Self::Reviewer { family } => format!("reviewer|{family}"),
            Self::Revision { finding_class } => format!("revision|{finding_class}"),
        }
    }

    /// The components this key requires: a joint key with a missing gate or
    /// verification is not a key, it is a guess.
    fn missing_component(&self) -> Option<&'static str> {
        let empty = |s: &String| s.trim().is_empty();
        match self {
            Self::Solver {
                model,
                skill,
                harness,
            } => {
                if empty(model) {
                    Some("model")
                } else if empty(skill) {
                    Some("skill")
                } else if empty(harness) {
                    Some("harness")
                } else {
                    None
                }
            }
            Self::Escalation {
                from_model,
                to_model,
                gate,
                repository,
                verification,
            } => {
                if empty(from_model) {
                    Some("from_model")
                } else if empty(to_model) {
                    Some("to_model")
                } else if empty(gate) {
                    Some("gate")
                } else if empty(repository) {
                    Some("repository")
                } else if empty(verification) {
                    Some("verification")
                } else {
                    None
                }
            }
            Self::Reviewer { family } => empty(family).then_some("family"),
            Self::Revision { finding_class } => empty(finding_class).then_some("finding_class"),
        }
    }
}

/// What a leg that ended without an outcome spent (REQ-PX-133).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Spent {
    /// Its priced attempts, in minor units.
    pub priced_minor: u64,
    /// Held for its attempts whose usage the provider never reported.
    pub held_minor: u64,
}

/// One attributable observation.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Sample {
    /// The outcome this came from, unique within the dataset. The same
    /// outcome observed again is the same sample.
    pub outcome_id: String,
    /// The key it is counted under.
    pub key: StatKey,
    /// Whether the outcome succeeded, by the verification's own verdict.
    pub success: bool,
    /// Cost in minor units, when the provider reported enough to know it.
    pub cost_minor: Option<u64>,
    /// Wall time, in milliseconds.
    pub wall_ms: u64,
    /// The digest of the baseline bundle this outcome was attributed from.
    pub attributed_to: String,
    /// REQ-PX-133: the leg is over and nothing decided it, so it is neither a
    /// success nor a failure, and `success` is not read. What it spent is
    /// counted. `None` for an outcome, which is what every older sample is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub undecided: Option<Spent>,
}

/// The legs of a key that ended without an outcome (REQ-PX-133): a cost and
/// no observation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Undecided {
    /// How many.
    pub samples: u32,
    /// What is priced of them, summed, in minor units.
    pub cost_minor: u64,
    /// Held for their attempts of unknown usage, summed.
    pub held_minor: u64,
    /// Of them, the ones whose whole cost is not known.
    pub unknown_cost_samples: u32,
}

/// What a key's observations add up to.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Aggregate {
    /// Join id.
    pub key_id: String,
    /// The key.
    pub key: StatKey,
    /// Observations counted.
    pub samples: u32,
    /// Of those, the ones that succeeded.
    pub successes: u32,
    /// Success mean.
    pub mean: f64,
    /// Wilson score interval at 95%, which stays wide when `n` is small.
    pub interval: (f64, f64),
    /// Mean cost of the observations that had a known cost.
    pub mean_cost_minor: Option<u64>,
    /// Observations whose cost the provider never reported.
    pub unknown_cost_samples: u32,
    /// Mean wall time.
    pub mean_wall_ms: u64,
    /// Below the sample threshold: a prior, not evidence.
    pub low_confidence: bool,
    /// REQ-PX-133: the key's legs that ended without an outcome, counted in
    /// none of the fields above. Absent when there are none, so a snapshot
    /// without them is the one written before this field, digest included.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub undecided: Option<Undecided>,
}

impl Aggregate {
    /// Whether this observation may qualify a cheaper plan: enough samples,
    /// and a lower bound that clears the floor. A high mean over three
    /// observations qualifies nothing.
    #[must_use]
    pub fn qualifies(&self, floor: f64) -> bool {
        !self.low_confidence && self.interval.0 >= floor
    }
}

/// How far a snapshot travels (`modbit_domain::learning`, by label).
pub const LEARNING_SCOPE: &str = "TENANT";

/// An immutable snapshot, addressed by its own digest.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Snapshot {
    /// Schema.
    pub schema_version: u32,
    /// The version a compiler pins.
    pub stats_version: String,
    /// The tenant these observations belong to.
    pub tenant_id: String,
    /// REQ-PX-236: the learning scope, by label. Observations are of one
    /// tenant's sessions, so it is [`LEARNING_SCOPE`]; empty in a snapshot
    /// written before it, whose digest holds.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub learning_scope: String,
    /// The versions that produced the observations, as `(name, value)` pairs:
    /// build, repository revision, environment, registry generation.
    pub source_versions: Vec<(String, String)>,
    /// The digests of the baseline bundles it was derived from.
    pub source_digests: Vec<String>,
    /// When it was materialized.
    pub created_at_ms: i64,
    /// Observations counted, after deduplication.
    pub samples: u32,
    /// One aggregate per key, in key order.
    pub aggregates: Vec<Aggregate>,
    /// What this dataset is and is not.
    pub note: String,
    /// sha256 over every field above.
    pub digest: String,
}

/// Why a snapshot was refused.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "refusal", rename_all = "snake_case")]
pub enum StatsRefused {
    /// A sample belongs to another tenant.
    WrongTenant {
        /// The tenant the snapshot is for.
        expected: String,
        /// The tenant a sample claimed.
        found: String,
    },
    /// A key is missing a component it requires.
    MissingKeyComponent {
        /// The key, as far as it goes.
        key_id: String,
        /// The component that is absent.
        component: String,
    },
    /// A caller declared a sample count its samples do not support.
    FabricatedSampleCount {
        /// What was claimed.
        claimed: u32,
        /// What the samples actually are.
        actual: u32,
    },
    /// A sample is not attributed to anything.
    Unattributed {
        /// The outcome that has no source.
        outcome_id: String,
    },
    /// The snapshot asked for is not the snapshot found.
    StaleStats {
        /// What the caller pinned.
        pinned: String,
        /// What it got.
        found: String,
    },
    /// The snapshot is written at a schema this build does not read.
    IncompatibleSchema {
        /// What it claims.
        found: u32,
        /// What this build reads.
        supported: u32,
    },
}

impl StatsRefused {
    /// The stable code a client sees.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::WrongTenant { .. } => "STATS_WRONG_TENANT",
            Self::MissingKeyComponent { .. } => "STATS_MISSING_KEY_COMPONENT",
            Self::FabricatedSampleCount { .. } => "STATS_FABRICATED_SAMPLE_COUNT",
            Self::Unattributed { .. } => "STATS_UNATTRIBUTED_SAMPLE",
            Self::StaleStats { .. } => "STATS_STALE",
            Self::IncompatibleSchema { .. } => "STATS_INCOMPATIBLE_SCHEMA",
        }
    }
}

/// What a caller says it is materializing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Materialization<'a> {
    /// The version to publish under.
    pub stats_version: &'a str,
    /// The tenant.
    pub tenant_id: &'a str,
    /// The versions that produced the observations.
    pub source_versions: Vec<(String, String)>,
    /// When.
    pub created_at_ms: i64,
    /// The count the caller believes it is publishing, when it wants that
    /// checked. `None` leaves the count to the samples, which is the usual
    /// case; `Some` is refused when it disagrees with them.
    pub declared_samples: Option<u32>,
}

/// The 95% Wilson score interval for `successes` out of `n`.
#[must_use]
pub fn wilson(successes: u32, n: u32) -> (f64, f64) {
    if n == 0 {
        return (0.0, 1.0);
    }
    let z = 1.959_963_984_540_054_f64;
    let n_f = f64::from(n);
    let p = f64::from(successes) / n_f;
    let denom = 1.0 + z * z / n_f;
    let centre = p + z * z / (2.0 * n_f);
    let spread = z * ((p * (1.0 - p) + z * z / (4.0 * n_f)) / n_f).sqrt();
    (
        ((centre - spread) / denom).clamp(0.0, 1.0),
        ((centre + spread) / denom).clamp(0.0, 1.0),
    )
}

fn mean(successes: u32, n: u32) -> f64 {
    if n == 0 {
        0.0
    } else {
        f64::from(successes) / f64::from(n)
    }
}

fn digest_of(parts: &[&str]) -> String {
    let mut h = Sha256::new();
    for p in parts {
        h.update(p.as_bytes());
        h.update([0]);
    }
    hex::encode(h.finalize())
}

/// What a key's undecided legs add up to; `None` when there are none.
fn undecided(legs: &[&&Sample]) -> Option<Undecided> {
    let mut sum = Undecided::default();
    for (leg, spent) in legs.iter().filter_map(|s| Some((s, s.undecided?))) {
        sum.samples += 1;
        sum.cost_minor += spent.priced_minor;
        sum.held_minor += spent.held_minor;
        sum.unknown_cost_samples += u32::from(leg.cost_minor.is_none());
    }
    (sum.samples > 0).then_some(sum)
}

/// Materialize a snapshot from attributable samples.
///
/// Samples are deduplicated by `outcome_id`, so the same outcome arriving
/// twice is counted once. Counts and intervals are derived from what is left.
/// A sample nothing decided adds its cost to its key and nothing else.
///
/// # Errors
/// A sample is unattributed, a key is missing a required component, or a
/// declared sample count disagrees with the samples.
pub fn materialize(m: &Materialization<'_>, samples: &[Sample]) -> Result<Snapshot, StatsRefused> {
    let mut seen: Vec<&Sample> = Vec::new();
    for s in samples {
        if s.attributed_to.trim().is_empty() {
            return Err(StatsRefused::Unattributed {
                outcome_id: s.outcome_id.clone(),
            });
        }
        if let Some(component) = s.key.missing_component() {
            return Err(StatsRefused::MissingKeyComponent {
                key_id: s.key.key_id(),
                component: component.to_owned(),
            });
        }
        // The same outcome observed twice is one outcome.
        if !seen.iter().any(|k| k.outcome_id == s.outcome_id) {
            seen.push(s);
        }
    }
    // A leg nothing decided has a cost and is not an observation.
    let counted =
        u32::try_from(seen.iter().filter(|s| s.undecided.is_none()).count()).unwrap_or(u32::MAX);
    if let Some(claimed) = m.declared_samples
        && claimed != counted
    {
        return Err(StatsRefused::FabricatedSampleCount {
            claimed,
            actual: counted,
        });
    }
    let mut key_ids: Vec<String> = seen.iter().map(|s| s.key.key_id()).collect();
    key_ids.sort();
    key_ids.dedup();
    let mut aggregates = Vec::new();
    for key_id in key_ids {
        let all: Vec<&&Sample> = seen.iter().filter(|s| s.key.key_id() == key_id).collect();
        let (group, over): (Vec<&&Sample>, Vec<&&Sample>) =
            all.iter().partition(|s| s.undecided.is_none());
        let n = u32::try_from(group.len()).unwrap_or(u32::MAX);
        let successes =
            u32::try_from(group.iter().filter(|s| s.success).count()).unwrap_or(u32::MAX);
        let known: Vec<u64> = group.iter().filter_map(|s| s.cost_minor).collect();
        let mean_cost_minor = if known.is_empty() {
            None
        } else {
            Some(known.iter().sum::<u64>() / known.len() as u64)
        };
        let wall: u64 = group.iter().map(|s| s.wall_ms).sum();
        aggregates.push(Aggregate {
            key: all[0].key.clone(),
            key_id,
            samples: n,
            successes,
            mean: mean(successes, n),
            interval: wilson(successes, n),
            mean_cost_minor,
            unknown_cost_samples: n - u32::try_from(known.len()).unwrap_or(0),
            mean_wall_ms: if n == 0 { 0 } else { wall / u64::from(n) },
            low_confidence: n < MIN_CONFIDENT_SAMPLES,
            undecided: undecided(&over),
        });
    }
    let mut source_digests: Vec<String> = seen.iter().map(|s| s.attributed_to.clone()).collect();
    source_digests.sort();
    source_digests.dedup();
    let mut snapshot = Snapshot {
        schema_version: STATS_SCHEMA_VERSION,
        stats_version: m.stats_version.to_owned(),
        tenant_id: m.tenant_id.to_owned(),
        learning_scope: LEARNING_SCOPE.to_owned(),
        source_versions: m.source_versions.clone(),
        source_digests,
        created_at_ms: m.created_at_ms,
        samples: counted,
        aggregates,
        note: NOTE.to_owned(),
        digest: String::new(),
    };
    snapshot.digest = snapshot.content_digest();
    Ok(snapshot)
}

impl Snapshot {
    /// What [`Self::digest`] must be for this content.
    fn content_digest(&self) -> String {
        let schema = self.schema_version.to_string();
        let versions = serde_json::to_string(&self.source_versions).unwrap_or_default();
        let sources = self.source_digests.join(",");
        let samples = self.samples.to_string();
        let aggregates = serde_json::to_string(&self.aggregates).unwrap_or_default();
        let mut parts: Vec<&str> = vec![
            &schema,
            &self.stats_version,
            &self.tenant_id,
            &versions,
            &sources,
            &samples,
            &aggregates,
        ];
        if !self.learning_scope.is_empty() {
            parts.push(&self.learning_scope);
        }
        digest_of(&parts)
    }

    /// Whether the content is what the digest names; one written before the
    /// learning scope verifies as it did. The means and intervals follow from
    /// the counts, and are taken from them: read back from JSON, a fraction
    /// may be the neighbouring one.
    #[must_use]
    pub fn verifies(&self) -> bool {
        let near = |a: f64, b: f64| (a - b).abs() < 1e-12;
        let mut derived = self.clone();
        for (d, a) in derived.aggregates.iter_mut().zip(&self.aggregates) {
            d.mean = mean(a.successes, a.samples);
            d.interval = wilson(a.successes, a.samples);
            if !near(d.mean, a.mean)
                || !near(d.interval.0, a.interval.0)
                || !near(d.interval.1, a.interval.1)
            {
                return false;
            }
        }
        self.digest == derived.content_digest()
    }

    /// The keys something was observed under. One that holds only the cost of
    /// undecided legs is not among them: a reader that weighs evidence must
    /// find none there, not an observation of nothing (REQ-PX-133).
    pub fn observed(&self) -> impl Iterator<Item = &Aggregate> {
        self.aggregates.iter().filter(|a| a.samples > 0)
    }

    /// The observation for a key, when there is one.
    #[must_use]
    pub fn get(&self, key: &StatKey) -> Option<&Aggregate> {
        let id = key.key_id();
        self.observed().find(|a| a.key_id == id)
    }

    /// Read a snapshot for a pinned version: the compiler joins the registry
    /// and the statistics independently, so the registry generation is not
    /// part of this lookup and cannot change what was observed.
    ///
    /// # Errors
    /// The snapshot is a different version from the one pinned, or is written
    /// at a schema this build does not read.
    pub fn joined(&self, pinned_stats_version: &str) -> Result<&Self, StatsRefused> {
        if self.schema_version != STATS_SCHEMA_VERSION {
            return Err(StatsRefused::IncompatibleSchema {
                found: self.schema_version,
                supported: STATS_SCHEMA_VERSION,
            });
        }
        if self.stats_version != pinned_stats_version {
            return Err(StatsRefused::StaleStats {
                pinned: pinned_stats_version.to_owned(),
                found: self.stats_version.clone(),
            });
        }
        Ok(self)
    }

    /// Whether these observations belong to a tenant.
    ///
    /// # Errors
    /// The snapshot belongs to another tenant, or to none.
    pub fn for_tenant(&self, tenant_id: &str) -> Result<&Self, StatsRefused> {
        let own_scope = ["", LEARNING_SCOPE].contains(&self.learning_scope.as_str());
        if self.tenant_id != tenant_id || tenant_id.is_empty() || !own_scope {
            return Err(StatsRefused::WrongTenant {
                expected: tenant_id.to_owned(),
                found: self.tenant_id.clone(),
            });
        }
        Ok(self)
    }
}

/// The skill set a key names (EPR-013): `none`, or every skill as
/// `name@<content hash prefix>`, sorted and joined by `+`. A changed skill is
/// a different set, so the statistics of the old one never qualify it.
#[must_use]
pub fn skill_set(skills: &[(String, String)]) -> String {
    if skills.is_empty() {
        return "none".into();
    }
    let mut v: Vec<String> = skills
        .iter()
        .map(|(n, h)| format!("{n}@{}", &h[..h.len().min(12)]))
        .collect();
    v.sort();
    v.dedup();
    v.join("+")
}

/// The model configuration a key names (EPR-013): the model, and the
/// reasoning effort when one other than the provider's default was asked
/// for, so outcomes at different efforts never pool.
#[must_use]
pub fn model_config(model: &str, effort: &str) -> String {
    if effort.is_empty() || effort == "default" {
        model.to_owned()
    } else {
        format!("{model}@effort={effort}")
    }
}

/// Derive samples from a published baseline bundle (REQ-EPR-000 → EPR-015,
/// EPR-013).
///
/// Every task in the bundle is one attributable observation of the solver
/// that ran it, keyed on its model configuration, the skill set it ran with
/// and the harness version it ran under. A task that ran any skill that was
/// not evaluation-qualified is not an observation of a qualified
/// combination, so it is left out rather than pooled.
#[must_use]
pub fn samples_from_baseline(
    bundle: &modbit_observability::baseline::BaselineBundle,
) -> Vec<Sample> {
    let harness = if bundle.harness_version.is_empty() {
        bundle.build_digest.clone()
    } else {
        bundle.harness_version.clone()
    };
    bundle
        .tasks
        .iter()
        .filter(|t| t.skills.iter().all(|s| s.qualified))
        .map(|t| Sample {
            outcome_id: format!("{}:{}", bundle.bundle_digest, t.task_id),
            key: StatKey::Solver {
                model: model_config(&t.model, &t.effort),
                skill: skill_set(
                    &t.skills
                        .iter()
                        .map(|s| (s.name.clone(), s.content_hash.clone()))
                        .collect::<Vec<_>>(),
                ),
                harness: if t.harness_version.is_empty() {
                    harness.clone()
                } else {
                    t.harness_version.clone()
                },
            },
            success: t.verified,
            // Cost stays unknown unless the provider reported the usage it was
            // computed from: an unknown cost is never averaged as zero.
            cost_minor: None,
            wall_ms: t.wall_ms,
            attributed_to: bundle.bundle_digest.clone(),
            undecided: None,
        })
        .collect()
}
