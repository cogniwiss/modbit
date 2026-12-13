//! `modbit-skills` — skill packages, their registry, selector, compiler,
//! provenance and signing (docs/16 "Skills", docs/26 "Skill Registry and
//! Evolution", M5.5).
//!
//! Canonical owner: skills (`docs/12_REPOSITORY_AND_MODULE_LAYOUT.md`,
//! `docs/81_ARCHITECTURE_GUARDRAILS_AND_FORBIDDEN_DUPLICATION.md`).
//! Dependency direction is enforced by `tools/architecture-lint`.
//!
//! A skill is a portable package on disk: a `SKILL.md` whose front matter is
//! the manifest (name, version, description, compatibility, the tools it
//! needs, its capability ceiling, triggers, provenance, eval metadata) and
//! whose body is the instructions; optional `procedures/*.js` templates for
//! `proc.exec`; optional `resources/*` loaded by reference, never injected.
//! Its identity is the content hash over every file. Its lifecycle is
//! `incubator → evaluated → signed → enabled`: an `EVALUATION.json` beside
//! the manifest records a qualification; a `SIGNATURE.json` carries an
//! Ed25519 attestation of the content hash by a trusted key; a skill is
//! enabled by policy, never by its own say-so, and a skill cannot request
//! capabilities beyond the task's policy — the compiler intersects, it never
//! widens.

pub mod evolution;
pub mod harness;
pub mod import;
pub mod index;
pub mod load;
pub mod trust;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub use trust::TrustContext;

use ed25519_dalek::{Signature, VerifyingKey};
use serde::{Deserialize, Serialize};
use sha2::Digest;

/// Why a package, a signature or a selection was refused.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[serde(tag = "code", rename_all = "SCREAMING_SNAKE_CASE")]
pub enum SkillError {
    /// The package directory has no `SKILL.md`.
    #[error("no SKILL.md in the package")]
    NoManifest,
    /// The front matter is missing or malformed.
    #[error("malformed front matter: {detail}")]
    MalformedManifest {
        /// What was wrong.
        detail: String,
    },
    /// A required field is missing or empty.
    #[error("manifest field `{field}` is missing or empty")]
    MissingField {
        /// Field.
        field: String,
    },
    /// The signature's key is not trusted.
    #[error("unknown signing key `{key_id}`")]
    UnknownKey {
        /// Key id.
        key_id: String,
    },
    /// The signature does not verify.
    #[error("the signature does not verify")]
    BadSignature,
    /// The attestation is for other content.
    #[error("the attestation names {attested}, the package is {actual}")]
    ContentMismatch {
        /// Attested identity.
        attested: String,
        /// Actual identity.
        actual: String,
    },
    /// The skill is not enabled.
    #[error("skill `{name}` is {lifecycle:?}, not enabled: {reason}")]
    NotEnabled {
        /// Skill.
        name: String,
        /// Its lifecycle state.
        lifecycle: Lifecycle,
        /// Why.
        reason: String,
    },
    /// No such skill.
    #[error("no skill named `{name}`")]
    Unknown {
        /// Name asked for.
        name: String,
    },
    /// A file or the package is larger than a skill may be (REQ-EV-0209:
    /// a package is instructions and small resources, not a payload).
    #[error("`{path}` is {bytes} bytes; the limit is {limit}")]
    Oversized {
        /// The file, or `<package>` for the whole.
        path: String,
        /// Its size.
        bytes: u64,
        /// The limit.
        limit: u64,
    },
    /// A file could not be read.
    #[error("cannot read `{path}`: {detail}")]
    Io {
        /// Path.
        path: String,
        /// Detail.
        detail: String,
    },
}

/// Compatibility the skill declares.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Compatibility {
    /// Modbit version range (informational; `*` or empty = any).
    #[serde(default)]
    pub modbit: String,
    /// Model families the skill was written for (empty = any).
    #[serde(default)]
    pub models: Vec<String>,
}

/// Provenance the skill carries.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Provenance {
    /// Where it came from (URL, path, importer).
    #[serde(default)]
    pub source: String,
    /// Author.
    #[serde(default)]
    pub author: String,
    /// License.
    #[serde(default)]
    pub license: String,
}

/// Evaluation metadata the skill names (the evaluation itself lives beside
/// the package as `EVALUATION.json`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvalMetadata {
    /// Benchmark id.
    #[serde(default)]
    pub benchmark: String,
    /// Task classes.
    #[serde(default)]
    pub task_classes: Vec<String>,
}

/// The manifest: `SKILL.md` front matter.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillManifest {
    /// Name (`[a-z0-9-]+`).
    #[serde(default)]
    pub name: String,
    /// Version.
    #[serde(default)]
    pub version: String,
    /// One line.
    #[serde(default)]
    pub description: String,
    /// Compatibility.
    #[serde(default)]
    pub compatibility: Compatibility,
    /// Tools (names or toolsets) the skill uses.
    #[serde(default)]
    pub required_tools: Vec<String>,
    /// Capability ids the skill may use at most.
    #[serde(default)]
    pub capability_ceiling: Vec<String>,
    /// Whether the model may select it (`false` = user/system only).
    #[serde(default = "default_true")]
    pub model_invocable: bool,
    /// Phrases that select it for a task goal.
    #[serde(default)]
    pub triggers: Vec<String>,
    /// Path globs that gate its activation (REQ-PX-105): the skill is
    /// indexed and selected only while a matching path is active for the
    /// task (read, retrieved, written or planned). Empty = always.
    #[serde(default)]
    pub paths: Vec<String>,
    /// Provenance.
    #[serde(default)]
    pub provenance: Provenance,
    /// Eval metadata.
    #[serde(default)]
    pub eval: EvalMetadata,
}

fn default_true() -> bool {
    true
}

/// A procedure template (`procedures/<name>.js`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Procedure {
    /// File name without extension.
    pub name: String,
    /// The program source.
    pub source: String,
    /// Content hash.
    pub hash: String,
}

/// A resource loaded by reference (`resources/<path>`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResourceRef {
    /// Path inside `resources/`.
    pub path: String,
    /// Content hash.
    pub hash: String,
    /// Size in bytes.
    pub bytes: u64,
}

/// A package as loaded from disk.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillPackage {
    /// The manifest.
    pub manifest: SkillManifest,
    /// The instructions (the `SKILL.md` body).
    pub instructions: String,
    /// Procedure templates.
    pub procedures: Vec<Procedure>,
    /// Resources by reference.
    pub resources: Vec<ResourceRef>,
    /// Content hash over every file but the attestations (path-sorted
    /// `sha256(path, sha256(bytes))`).
    pub content_hash: String,
    /// Where it was loaded from.
    pub root: PathBuf,
}

/// The lifecycle (docs/16): `incubator → evaluated → signed → enabled`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Lifecycle {
    /// Loaded, nothing attested.
    Incubator,
    /// An evaluation record with disposition PROMOTE is present.
    Evaluated,
    /// A trusted key attests the content hash.
    Signed,
    /// Signed (or, by a development policy, unsigned) and enabled by policy.
    Enabled,
}

/// The record `EVALUATION.json` carries (docs/26 `SkillQualification`,
/// the fields the registry reads).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Evaluation {
    /// Benchmark version.
    #[serde(default)]
    pub benchmark_version: String,
    /// Content hash the evaluation was of.
    #[serde(default)]
    pub content_hash: String,
    /// `PROMOTE` | `REJECT`.
    #[serde(default)]
    pub disposition: String,
    /// Verified-completion delta against the baseline, basis points.
    #[serde(default)]
    pub verified_completion_delta_bp: i64,
    /// Safety failures.
    #[serde(default)]
    pub safety_failures: u32,
}

/// What a signer attests: the exact content hash under a name and version.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Attestation {
    /// Skill name.
    pub name: String,
    /// Version.
    pub version: String,
    /// Content hash attested.
    pub content_hash: String,
    /// When.
    pub signed_at_ms: i64,
}

/// `SIGNATURE.json`: an attestation with the signature over its exact bytes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignedSkill {
    /// Which trusted key signed it.
    pub key_id: String,
    /// Ed25519 signature over `attestation_json`, hex.
    pub signature_hex: String,
    /// The attestation, as the exact bytes that were signed.
    pub attestation_json: String,
}

/// The policy that enables skills (task/user policy; docs/16 "a skill cannot
/// request capabilities beyond task/user policy").
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillPolicy {
    /// Enable signed skills.
    pub enable_signed: bool,
    /// Enable unsigned skills too (development only).
    pub enable_incubator: bool,
}

impl Default for SkillPolicy {
    fn default() -> Self {
        Self {
            enable_signed: true,
            enable_incubator: false,
        }
    }
}

/// Where a skill was found (REQ-PX-105). The registry reads the scopes in
/// this order and the first that carries a name wins it, so a System skill
/// cannot be shadowed by a project's or the user's.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum SkillScope {
    /// An administrator's, provisioned outside the profile and any repository.
    System,
    /// The task's repository (`.modbit/skills`).
    Project,
    /// An active extension's (an imported one's among them).
    Extension,
    /// The profile's own (`<data dir>/skills`).
    User,
}

impl SkillScope {
    /// The label clients show.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::System => "SYSTEM",
            Self::Project => "PROJECT",
            Self::Extension => "EXTENSION",
            Self::User => "USER",
        }
    }
}

/// A directory of skill packages and the scope it belongs to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SkillSource {
    /// Holds one directory per skill.
    pub root: PathBuf,
    /// The scope it gives them.
    pub scope: SkillScope,
}

/// Why a skill is or is not allowed to reach a model (REQ-PX-105): the one
/// state clients show and the prompt compiler obeys.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum TrustState {
    /// Provisioned by the System scope's authority.
    System,
    /// A trusted key attests the content hash.
    Signed,
    /// The owner trusted exactly this content (`skill trust name@hash`).
    TrustedByOwner,
    /// Enabled by the development flag only (debug builds); not a trust path.
    DevFlag,
    /// Nothing vouches for it: it is listed and reaches no model.
    Untrusted,
    /// The owner trusted an earlier content of this name; this is not it.
    ChangedSinceTrusted,
    /// The System scope forbids it, whatever else says.
    Forbidden,
}

impl TrustState {
    /// The label clients show.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::System => "SYSTEM",
            Self::Signed => "SIGNED",
            Self::TrustedByOwner => "TRUSTED_BY_OWNER",
            Self::DevFlag => "DEV_FLAG",
            Self::Untrusted => "UNTRUSTED",
            Self::ChangedSinceTrusted => "CHANGED_SINCE_TRUSTED",
            Self::Forbidden => "FORBIDDEN",
        }
    }
}

/// A skill in the registry with its lifecycle decided.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegisteredSkill {
    /// The package.
    pub package: SkillPackage,
    /// Where it was found.
    pub scope: SkillScope,
    /// Why it is or is not allowed to reach a model.
    pub trust: TrustState,
    /// Lifecycle.
    pub lifecycle: Lifecycle,
    /// The verified attestation, when signed.
    pub attestation: Option<Attestation>,
    /// The evaluation, when present.
    pub evaluation: Option<Evaluation>,
    /// Why it is not further along.
    pub note: String,
}

/// The registry: every package found under the roots, with its lifecycle.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillRegistry {
    /// Skills, by name (the first root wins a name).
    pub skills: Vec<RegisteredSkill>,
    /// Packages that could not be loaded, with why.
    pub rejected: Vec<(String, SkillError)>,
}

fn sha_hex(bytes: &[u8]) -> String {
    hex::encode(sha2::Sha256::digest(bytes))
}

/// Parse `SKILL.md`: `---` front matter of `key: value` and `key: [a, b]`
/// lines (`outer.inner: value` nests one level), then the body.
///
/// # Errors
/// Missing or malformed front matter, or a missing required field.
pub fn parse_skill_md(text: &str) -> Result<(SkillManifest, String), SkillError> {
    let text = text.trim_start_matches('\u{feff}');
    let mut lines = text.lines();
    if lines.next().map(str::trim) != Some("---") {
        return Err(SkillError::MalformedManifest {
            detail: "SKILL.md must start with a `---` front matter fence".into(),
        });
    }
    let mut front: Vec<&str> = Vec::new();
    let mut closed = false;
    for l in lines.by_ref() {
        if l.trim() == "---" {
            closed = true;
            break;
        }
        front.push(l);
    }
    if !closed {
        return Err(SkillError::MalformedManifest {
            detail: "unterminated front matter".into(),
        });
    }
    let body: String = lines.collect::<Vec<_>>().join("\n").trim().to_owned();
    let mut map: serde_json::Map<String, serde_json::Value> = serde_json::Map::new();
    for raw in front {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((k, v)) = line.split_once(':') else {
            return Err(SkillError::MalformedManifest {
                detail: format!("expected `key: value`, got `{line}`"),
            });
        };
        let key = k.trim();
        let value = parse_scalar(v.trim());
        if let Some((outer, inner)) = key.split_once('.') {
            let entry = map
                .entry(outer.to_owned())
                .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
            if let serde_json::Value::Object(o) = entry {
                o.insert(inner.to_owned(), value);
            }
        } else {
            map.insert(key.to_owned(), value);
        }
    }
    let manifest: SkillManifest =
        serde_json::from_value(serde_json::Value::Object(map)).map_err(|e| {
            SkillError::MalformedManifest {
                detail: e.to_string(),
            }
        })?;
    for (field, empty) in [
        ("name", manifest.name.trim().is_empty()),
        ("version", manifest.version.trim().is_empty()),
        ("description", manifest.description.trim().is_empty()),
    ] {
        if empty {
            return Err(SkillError::MissingField {
                field: field.into(),
            });
        }
    }
    if !manifest
        .name
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
    {
        return Err(SkillError::MalformedManifest {
            detail: format!("name `{}` is not [a-z0-9-]+", manifest.name),
        });
    }
    Ok((manifest, body))
}

fn parse_scalar(v: &str) -> serde_json::Value {
    if let Some(inner) = v.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        let items: Vec<serde_json::Value> = inner
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| serde_json::Value::String(unquote(s).to_owned()))
            .collect();
        return serde_json::Value::Array(items);
    }
    match v {
        "true" => serde_json::Value::Bool(true),
        "false" => serde_json::Value::Bool(false),
        _ => serde_json::Value::String(unquote(v).to_owned()),
    }
}

fn unquote(s: &str) -> &str {
    s.strip_prefix('"')
        .and_then(|x| x.strip_suffix('"'))
        .or_else(|| s.strip_prefix('\'').and_then(|x| x.strip_suffix('\'')))
        .unwrap_or(s)
}

fn read(path: &Path) -> Result<Vec<u8>, SkillError> {
    std::fs::read(path).map_err(|e| SkillError::Io {
        path: path.display().to_string(),
        detail: e.to_string(),
    })
}

/// The files that attest a package and are therefore not part of what they
/// attest.
const ATTESTATION_FILES: &[&str] = &["SIGNATURE.json", "EVALUATION.json", "PROVENANCE.json"];

/// The most one file of a package may be.
pub const MAX_FILE_BYTES: u64 = 1024 * 1024;
/// The most a whole package may be.
pub const MAX_PACKAGE_BYTES: u64 = 4 * 1024 * 1024;

/// Load a package from its directory.
///
/// # Errors
/// No `SKILL.md`, a malformed manifest, or an unreadable file.
pub fn load_package(dir: &Path) -> Result<SkillPackage, SkillError> {
    let manifest_path = dir.join("SKILL.md");
    if !manifest_path.is_file() {
        return Err(SkillError::NoManifest);
    }
    let text = String::from_utf8_lossy(&read(&manifest_path)?).into_owned();
    let (manifest, instructions) = parse_skill_md(&text)?;
    let mut files: Vec<(String, Vec<u8>)> = Vec::new();
    collect_files(dir, dir, &mut files)?;
    files.sort_by(|a, b| a.0.cmp(&b.0));
    let mut total: u64 = 0;
    for (p, bytes) in &files {
        let n = bytes.len() as u64;
        if n > MAX_FILE_BYTES {
            return Err(SkillError::Oversized {
                path: p.clone(),
                bytes: n,
                limit: MAX_FILE_BYTES,
            });
        }
        total += n;
    }
    if total > MAX_PACKAGE_BYTES {
        return Err(SkillError::Oversized {
            path: "<package>".into(),
            bytes: total,
            limit: MAX_PACKAGE_BYTES,
        });
    }
    let mut hasher = sha2::Sha256::new();
    for (p, bytes) in &files {
        if ATTESTATION_FILES.contains(&p.as_str()) {
            continue;
        }
        hasher.update(p.as_bytes());
        hasher.update([0u8]);
        hasher.update(sha_hex(bytes).as_bytes());
        hasher.update([0u8]);
    }
    let content_hash = hex::encode(hasher.finalize());
    let mut procedures = Vec::new();
    let mut resources = Vec::new();
    for (p, bytes) in &files {
        if let Some(name) = p
            .strip_prefix("procedures/")
            .and_then(|n| n.strip_suffix(".js"))
        {
            procedures.push(Procedure {
                name: name.to_owned(),
                source: String::from_utf8_lossy(bytes).into_owned(),
                hash: sha_hex(bytes),
            });
        } else if let Some(rp) = p.strip_prefix("resources/") {
            resources.push(ResourceRef {
                path: rp.to_owned(),
                hash: sha_hex(bytes),
                bytes: bytes.len() as u64,
            });
        }
    }
    Ok(SkillPackage {
        manifest,
        instructions,
        procedures,
        resources,
        content_hash,
        root: dir.to_path_buf(),
    })
}

fn collect_files(
    root: &Path,
    dir: &Path,
    out: &mut Vec<(String, Vec<u8>)>,
) -> Result<(), SkillError> {
    let entries = std::fs::read_dir(dir).map_err(|e| SkillError::Io {
        path: dir.display().to_string(),
        detail: e.to_string(),
    })?;
    for e in entries.flatten() {
        let path = e.path();
        if path.is_dir() {
            collect_files(root, &path, out)?;
        } else if path.is_file() {
            let rel = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            out.push((rel, read(&path)?));
        }
    }
    Ok(())
}

/// Verify a signature against the trusted keys and the package it sits
/// beside.
///
/// # Errors
/// An unknown key, a bad signature, or an attestation for other content.
pub fn verify(
    signed: &SignedSkill,
    package: &SkillPackage,
    trusted: &BTreeMap<String, [u8; 32]>,
) -> Result<Attestation, SkillError> {
    let Some(key) = trusted.get(&signed.key_id) else {
        return Err(SkillError::UnknownKey {
            key_id: signed.key_id.clone(),
        });
    };
    let verifying = VerifyingKey::from_bytes(key).map_err(|_| SkillError::BadSignature)?;
    let raw = hex::decode(&signed.signature_hex).map_err(|_| SkillError::BadSignature)?;
    let bytes: [u8; 64] = raw.try_into().map_err(|_| SkillError::BadSignature)?;
    verifying
        .verify_strict(
            signed.attestation_json.as_bytes(),
            &Signature::from_bytes(&bytes),
        )
        .map_err(|_| SkillError::BadSignature)?;
    let attestation: Attestation = serde_json::from_str(&signed.attestation_json).map_err(|e| {
        SkillError::MalformedManifest {
            detail: format!("attestation: {e}"),
        }
    })?;
    if attestation.content_hash != package.content_hash
        || attestation.name != package.manifest.name
        || attestation.version != package.manifest.version
    {
        return Err(SkillError::ContentMismatch {
            attested: format!(
                "{}@{} {}",
                attestation.name, attestation.version, attestation.content_hash
            ),
            actual: format!(
                "{}@{} {}",
                package.manifest.name, package.manifest.version, package.content_hash
            ),
        });
    }
    Ok(attestation)
}

/// Sign a package's attestation with a key (for tooling and tests; the Core
/// only verifies).
#[must_use]
pub fn sign(
    package: &SkillPackage,
    key_id: &str,
    signing_key: &ed25519_dalek::SigningKey,
    signed_at_ms: i64,
) -> SignedSkill {
    use ed25519_dalek::Signer;
    let attestation = Attestation {
        name: package.manifest.name.clone(),
        version: package.manifest.version.clone(),
        content_hash: package.content_hash.clone(),
        signed_at_ms,
    };
    let attestation_json = serde_json::to_string(&attestation).unwrap_or_default();
    let signature = signing_key.sign(attestation_json.as_bytes());
    SignedSkill {
        key_id: key_id.into(),
        signature_hex: hex::encode(signature.to_bytes()),
        attestation_json,
    }
}

/// Trusted skill-signing keys from `MODBIT_SKILL_KEYS="<key id>:<64 hex>,..."`
/// (the model registry's convention); a malformed entry is skipped, never
/// trusted.
#[must_use]
pub fn trusted_keys_from_env(raw: &str) -> BTreeMap<String, [u8; 32]> {
    let mut out = BTreeMap::new();
    for entry in raw.split(',') {
        let Some((id, hexkey)) = entry.trim().split_once(':') else {
            continue;
        };
        let Ok(bytes) = hex::decode(hexkey.trim()) else {
            continue;
        };
        let Ok(key) = <[u8; 32]>::try_from(bytes) else {
            continue;
        };
        if !id.trim().is_empty() {
            out.insert(id.trim().to_owned(), key);
        }
    }
    out
}

impl SkillRegistry {
    /// Discover every package under `roots` (each root holds one directory
    /// per skill) and decide each lifecycle under `policy` with `trusted`
    /// keys. The first root that carries a name wins it (a project skill
    /// shadows a user skill of the same name). Every root is the user's
    /// scope and no owner trust applies; the Core uses [`Self::discover_scoped`].
    #[must_use]
    pub fn discover(
        roots: &[PathBuf],
        trusted: &BTreeMap<String, [u8; 32]>,
        policy: &SkillPolicy,
    ) -> Self {
        let sources: Vec<SkillSource> = roots
            .iter()
            .map(|r| SkillSource {
                root: r.clone(),
                scope: SkillScope::User,
            })
            .collect();
        Self::discover_scoped(&sources, trusted, policy, &TrustContext::default())
    }

    /// Discover every package under the scoped `sources`, first source
    /// first (the first that carries a name wins it), and decide each
    /// skill's trust: the System scope's prohibitions first, then its own
    /// authority, a signature, the owner's content-hash decision, and the
    /// development flag last (REQ-PX-105).
    #[must_use]
    pub fn discover_scoped(
        sources: &[SkillSource],
        trusted: &BTreeMap<String, [u8; 32]>,
        policy: &SkillPolicy,
        ctx: &TrustContext,
    ) -> Self {
        let mut reg = Self::default();
        for source in sources {
            let Ok(entries) = std::fs::read_dir(&source.root) else {
                continue;
            };
            let mut dirs: Vec<PathBuf> = entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.is_dir())
                .collect();
            dirs.sort();
            for dir in dirs {
                match load_package(&dir) {
                    Ok(package) => {
                        if reg
                            .skills
                            .iter()
                            .any(|s| s.package.manifest.name == package.manifest.name)
                        {
                            continue;
                        }
                        reg.skills
                            .push(register(package, source.scope, trusted, policy, ctx));
                    }
                    Err(SkillError::NoManifest) => {}
                    Err(e) => reg.rejected.push((dir.display().to_string(), e)),
                }
            }
        }
        reg
    }

    /// A skill by name.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&RegisteredSkill> {
        self.skills.iter().find(|s| s.package.manifest.name == name)
    }
}

/// Whether any of `active` paths matches one of the skill's `paths` globs;
/// a skill with no `paths` is always active. A glob that does not parse
/// matches nothing (a gate that cannot be read stays shut).
#[must_use]
pub fn paths_active(manifest: &SkillManifest, active: &[String]) -> bool {
    if manifest.paths.is_empty() {
        return true;
    }
    manifest.paths.iter().any(|g| {
        globset::GlobBuilder::new(g)
            .literal_separator(false)
            .build()
            .map(|b| b.compile_matcher())
            .is_ok_and(|m| {
                active
                    .iter()
                    .any(|p| m.is_match(p.trim_start_matches("./")))
            })
    })
}

fn register(
    package: SkillPackage,
    scope: SkillScope,
    trusted: &BTreeMap<String, [u8; 32]>,
    policy: &SkillPolicy,
    ctx: &TrustContext,
) -> RegisteredSkill {
    let mut lifecycle = Lifecycle::Incubator;
    let mut notes: Vec<String> = Vec::new();
    let evaluation: Option<Evaluation> = std::fs::read(package.root.join("EVALUATION.json"))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok());
    match &evaluation {
        Some(ev) if ev.content_hash == package.content_hash && ev.disposition == "PROMOTE" => {
            lifecycle = Lifecycle::Evaluated;
        }
        Some(ev) => notes.push(format!(
            "evaluation is of {} with disposition {}; the package is {}",
            ev.content_hash, ev.disposition, package.content_hash
        )),
        None => notes.push("no evaluation record".into()),
    }
    let mut attestation = None;
    match std::fs::read(package.root.join("SIGNATURE.json")) {
        Ok(bytes) => match serde_json::from_slice::<SignedSkill>(&bytes) {
            Ok(signed) => match verify(&signed, &package, trusted) {
                Ok(a) => {
                    attestation = Some(a);
                    lifecycle = Lifecycle::Signed;
                }
                Err(e) => notes.push(format!("signature refused: {e}")),
            },
            Err(e) => notes.push(format!("SIGNATURE.json malformed: {e}")),
        },
        Err(_) => notes.push("no signature".into()),
    }
    let name = package.manifest.name.clone();
    let hash = package.content_hash.clone();
    // Decide in the order authority runs: a prohibition outranks everything;
    // then the System scope's own authority; then a signature a trusted key
    // made; then the owner's decision on exactly this content; the
    // development flag only after all of them, and only ever on its own.
    let (enabled, trust, detail) = if ctx.is_forbidden(&name, &hash) {
        (
            false,
            TrustState::Forbidden,
            "the System scope forbids this skill; no trust decision of the owner's changes that"
                .to_owned(),
        )
    } else if scope == SkillScope::System {
        (
            true,
            TrustState::System,
            "provisioned by the System scope".to_owned(),
        )
    } else if lifecycle == Lifecycle::Signed && policy.enable_signed {
        (
            true,
            TrustState::Signed,
            "a trusted key attests this content".to_owned(),
        )
    } else if ctx.is_trusted(&name, &hash) {
        (
            true,
            TrustState::TrustedByOwner,
            "the owner trusted exactly this content".to_owned(),
        )
    } else if policy.enable_incubator && lifecycle != Lifecycle::Signed {
        (
            true,
            TrustState::DevFlag,
            "enabled by the development flag only; not a trust decision".to_owned(),
        )
    } else if ctx.trusted_other_content(&name, &hash) {
        (
            false,
            TrustState::ChangedSinceTrusted,
            format!(
                "the owner trusted an earlier content of `{name}`; this is {hash}. Review it and trust it again: `skill trust {name}@{hash}`"
            ),
        )
    } else {
        (
            false,
            TrustState::Untrusted,
            format!(
                "nothing vouches for this skill; after reviewing it the owner can run `skill trust {name}@{hash}`"
            ),
        )
    };
    if enabled {
        lifecycle = Lifecycle::Enabled;
        notes.clear();
    } else {
        notes.push(detail);
    }
    RegisteredSkill {
        package,
        scope,
        trust,
        lifecycle,
        attestation,
        evaluation,
        note: notes.join("; "),
    }
}

/// Why a skill was selected.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "SCREAMING_SNAKE_CASE")]
pub enum SelectionReason {
    /// Named by the task or the user.
    Explicit,
    /// A trigger phrase matched the goal.
    Trigger {
        /// The phrase.
        phrase: String,
    },
}

/// A selected skill.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Selection {
    /// Skill name.
    pub name: String,
    /// Version.
    pub version: String,
    /// Content hash.
    pub content_hash: String,
    /// Why.
    pub reason: SelectionReason,
}

/// A skill asked for but not usable, with why.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rejection {
    /// Skill name.
    pub name: String,
    /// Why.
    pub error: SkillError,
}

/// Words a ranking compares: lower-case runs of letters and digits of three
/// or more characters, without a few function words, with a plural or verb
/// ending taken off so "linter", "lints" and "lint" meet.
fn rank_words(text: &str) -> std::collections::BTreeSet<String> {
    const STOP: &[&str] = &[
        "the", "and", "for", "with", "that", "this", "from", "into", "your", "you", "are", "was",
        "will", "can", "all", "any", "not", "but", "our", "its", "use", "when", "what", "how",
        "has", "have", "then", "than", "them", "they", "out", "one",
    ];
    text.split(|c: char| !c.is_alphanumeric())
        .map(str::to_lowercase)
        .filter(|w| w.chars().count() >= 3 && !STOP.contains(&w.as_str()))
        .map(|w| {
            for end in ["ing", "ers", "er", "es", "ed", "s"] {
                if w.chars().count() > end.len() + 3 && w.ends_with(end) {
                    return w[..w.len() - end.len()].to_owned();
                }
            }
            w
        })
        .collect()
}

/// How well a skill matches a goal (PX-183), for ordering the index the
/// model reads within its budget: the distinct goal words a trigger phrase
/// shares count five each, the name's three each and the description's one
/// each. Lexical and deterministic: the same goal and manifest always give
/// the same score, and a skill no word of the goal touches scores 0. It
/// ranks; it never selects, trusts or enables.
#[must_use]
pub fn relevance(goal: &str, manifest: &SkillManifest) -> u32 {
    let goal = rank_words(goal);
    if goal.is_empty() {
        return 0;
    }
    let shared = |text: &str| -> u32 {
        u32::try_from(rank_words(text).intersection(&goal).count()).unwrap_or(u32::MAX)
    };
    let triggers = shared(&manifest.triggers.join(" "));
    5 * triggers + 3 * shared(&manifest.name) + shared(&manifest.description)
}

/// Select skills for a task: the explicit names first (refused with a
/// reason when unknown or not enabled), then every enabled, model-invocable
/// skill one of whose trigger phrases occurs in the goal.
#[must_use]
pub fn select(
    registry: &SkillRegistry,
    goal: &str,
    explicit: &[String],
) -> (Vec<Selection>, Vec<Rejection>) {
    let mut selected: Vec<Selection> = Vec::new();
    let mut rejected: Vec<Rejection> = Vec::new();
    for name in explicit {
        match registry.get(name) {
            Some(s) if s.lifecycle == Lifecycle::Enabled => selected.push(Selection {
                name: s.package.manifest.name.clone(),
                version: s.package.manifest.version.clone(),
                content_hash: s.package.content_hash.clone(),
                reason: SelectionReason::Explicit,
            }),
            Some(s) => rejected.push(Rejection {
                name: name.clone(),
                error: SkillError::NotEnabled {
                    name: name.clone(),
                    lifecycle: s.lifecycle,
                    reason: s.note.clone(),
                },
            }),
            None => rejected.push(Rejection {
                name: name.clone(),
                error: SkillError::Unknown { name: name.clone() },
            }),
        }
    }
    let goal_lower = goal.to_lowercase();
    for s in &registry.skills {
        if s.lifecycle != Lifecycle::Enabled
            || !s.package.manifest.model_invocable
            || selected.iter().any(|x| x.name == s.package.manifest.name)
        {
            continue;
        }
        if let Some(phrase) = s
            .package
            .manifest
            .triggers
            .iter()
            .find(|t| !t.trim().is_empty() && goal_lower.contains(&t.trim().to_lowercase()))
        {
            selected.push(Selection {
                name: s.package.manifest.name.clone(),
                version: s.package.manifest.version.clone(),
                content_hash: s.package.content_hash.clone(),
                reason: SelectionReason::Trigger {
                    phrase: phrase.clone(),
                },
            });
        }
    }
    (selected, rejected)
}

/// What a skill compiles to for one turn: minimal instructions, the tools it
/// needs that the turn projects (never more), and what is loaded by
/// reference.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompiledSkill {
    /// Skill name.
    pub name: String,
    /// Version.
    pub version: String,
    /// Content hash.
    pub content_hash: String,
    /// The instructions injected (bounded).
    pub instructions: String,
    /// Whether the instructions were cut at the budget.
    pub instructions_truncated: bool,
    /// Hash of the injected instructions.
    pub instructions_hash: String,
    /// Required tools the turn projects.
    pub tool_projection: Vec<String>,
    /// Required tools the turn does not project (told, not granted).
    pub tools_unavailable: Vec<String>,
    /// Procedure templates, by reference (name, hash).
    pub procedures: Vec<(String, String)>,
    /// Resources, by reference.
    pub resources: Vec<ResourceRef>,
    /// Its tool-bound guidance blocks (PX-182), in body order: the tool each
    /// is bound to and whether this compilation kept it.
    #[serde(default)]
    pub guidance: Vec<(String, bool)>,
}

/// The fence that opens a guidance block bound to one tool or capability:
/// `<!-- modbit:tool NAME -->`, closed by [`GUIDANCE_CLOSE`].
pub const GUIDANCE_OPEN: &str = "<!-- modbit:tool ";
/// The fence that closes a guidance block.
pub const GUIDANCE_CLOSE: &str = "<!-- /modbit:tool -->";

/// The body with its guidance blocks resolved against the tools a task is
/// offered (PX-182): a block bound to a tool the projection holds (the tool
/// itself or one under it, `git` for `git.diff`) is kept without its fences;
/// any other block is dropped whole, so no guidance names a tool the task
/// cannot call. Text outside blocks is kept as it is; an unclosed block runs
/// to the end. Pure: the same body and tools give the same text.
#[must_use]
pub fn bind_guidance(body: &str, projection: &[String]) -> (String, Vec<(String, bool)>) {
    let offered = |tool: &str| {
        projection
            .iter()
            .any(|p| p == tool || p.starts_with(&format!("{tool}.")))
    };
    let mut out = String::new();
    let mut blocks = Vec::new();
    let mut rest = body;
    while let Some(at) = rest.find(GUIDANCE_OPEN) {
        out.push_str(&rest[..at]);
        let after = &rest[at + GUIDANCE_OPEN.len()..];
        let Some(head_end) = after.find("-->") else {
            out.push_str(&rest[at..]);
            rest = "";
            break;
        };
        let tool = after[..head_end].trim().to_owned();
        let inner_start = &after[head_end + 3..];
        let (inner, next) = match inner_start.find(GUIDANCE_CLOSE) {
            Some(end) => (
                &inner_start[..end],
                &inner_start[end + GUIDANCE_CLOSE.len()..],
            ),
            None => (inner_start, ""),
        };
        let kept = !tool.is_empty() && offered(&tool);
        if kept {
            out.push_str(inner.trim_matches('\n'));
        }
        blocks.push((tool, kept));
        rest = next;
    }
    out.push_str(rest);
    (out, blocks)
}

/// Compile a skill against the tools the task may use at most (its policy
/// surface, or a turn's projection) under a byte budget for the injected
/// instructions. The compiler intersects the skill's tools with what it is
/// given — a skill never widens what the task may do (docs/16).
#[must_use]
pub fn compile(skill: &SkillPackage, projection: &[String], budget_bytes: usize) -> CompiledSkill {
    let (body, guidance) = bind_guidance(&skill.instructions, projection);
    let mut instructions = format!(
        "# Skill: {} v{}\n{}\n\n{}",
        skill.manifest.name, skill.manifest.version, skill.manifest.description, body
    );
    let mut truncated = false;
    if instructions.len() > budget_bytes {
        let mut cut = budget_bytes;
        while !instructions.is_char_boundary(cut) {
            cut -= 1;
        }
        instructions.truncate(cut);
        instructions.push_str(
            "\n… (skill instructions cut at the budget; the rest is in the package by reference)",
        );
        truncated = true;
    }
    let mut tool_projection = Vec::new();
    let mut tools_unavailable = Vec::new();
    for t in &skill.manifest.required_tools {
        let matching: Vec<String> = projection
            .iter()
            .filter(|p| *p == t || p.starts_with(&format!("{t}.")))
            .cloned()
            .collect();
        if matching.is_empty() {
            tools_unavailable.push(t.clone());
        } else {
            tool_projection.extend(matching);
        }
    }
    tool_projection.sort();
    tool_projection.dedup();
    if !tools_unavailable.is_empty() {
        instructions.push_str(&format!(
            "\n\n(This skill also names {} which this task's policy does not offer; work without them.)",
            tools_unavailable.join(", ")
        ));
    }
    if !skill.procedures.is_empty() {
        instructions.push_str("\n\nProcedure templates of this skill you may run with proc.exec: ");
        instructions.push_str(
            &skill
                .procedures
                .iter()
                .map(|p| p.name.as_str())
                .collect::<Vec<_>>()
                .join(", "),
        );
    }
    CompiledSkill {
        name: skill.manifest.name.clone(),
        version: skill.manifest.version.clone(),
        content_hash: skill.content_hash.clone(),
        instructions_hash: sha_hex(instructions.as_bytes()),
        instructions,
        instructions_truncated: truncated,
        tool_projection,
        tools_unavailable,
        procedures: skill
            .procedures
            .iter()
            .map(|p| (p.name.clone(), p.hash.clone()))
            .collect(),
        resources: skill.resources.clone(),
        guidance,
    }
}

/// What an installation recorded beside the package (`PROVENANCE.json`;
/// REQ-EV-0181): where it came from, when, and the hash it was validated
/// against. Not part of the content identity.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstallProvenance {
    /// The extension directory it was installed from.
    pub source: String,
    /// Content hash validated at install.
    pub content_hash: String,
    /// The hash the installer was told to expect, if any.
    pub expected_content_hash: Option<String>,
    /// When.
    pub installed_at_ms: i64,
}

/// An installed extension skill.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Installed {
    /// Name.
    pub name: String,
    /// Version.
    pub version: String,
    /// Content hash.
    pub content_hash: String,
    /// Where it now lives.
    pub path: PathBuf,
    /// Whether a signature shipped with it.
    pub signed: bool,
}

/// Install an extension-provided package (REQ-EV-0181, REQ-EV-0210): the
/// package must load, its content hash must equal `expected` when one is
/// given, and it lands under `registry_root/<name>` with a
/// `PROVENANCE.json`. Installation grants nothing: the lifecycle is decided
/// by the registry from the shipped attestations and policy.
///
/// # Errors
/// The package does not load, the hash does not match, the name is already
/// installed (unless `replace`), or a copy fails.
pub fn install(
    extension_dir: &Path,
    registry_root: &Path,
    expected: Option<&str>,
    replace: bool,
    now_ms: i64,
) -> Result<Installed, SkillError> {
    let package = load_package(extension_dir)?;
    if let Some(e) = expected
        && e != package.content_hash
    {
        return Err(SkillError::ContentMismatch {
            attested: e.to_owned(),
            actual: package.content_hash.clone(),
        });
    }
    let target = registry_root.join(&package.manifest.name);
    if target.exists() {
        if !replace {
            return Err(SkillError::Io {
                path: target.display().to_string(),
                detail: "already installed; pass replace to overwrite".into(),
            });
        }
        std::fs::remove_dir_all(&target).map_err(|e| SkillError::Io {
            path: target.display().to_string(),
            detail: e.to_string(),
        })?;
    }
    copy_tree(extension_dir, &target)?;
    let provenance = InstallProvenance {
        source: extension_dir.display().to_string(),
        content_hash: package.content_hash.clone(),
        expected_content_hash: expected.map(str::to_owned),
        installed_at_ms: now_ms,
    };
    let p = target.join("PROVENANCE.json");
    std::fs::write(
        &p,
        serde_json::to_vec_pretty(&provenance).unwrap_or_default(),
    )
    .map_err(|e| SkillError::Io {
        path: p.display().to_string(),
        detail: e.to_string(),
    })?;
    // The installed copy must still be the package that was validated.
    let installed = load_package(&target)?;
    if installed.content_hash != package.content_hash {
        return Err(SkillError::ContentMismatch {
            attested: package.content_hash,
            actual: installed.content_hash,
        });
    }
    Ok(Installed {
        name: installed.manifest.name,
        version: installed.manifest.version,
        content_hash: installed.content_hash,
        path: target.clone(),
        signed: target.join("SIGNATURE.json").is_file(),
    })
}

/// Remove an installed skill by name.
///
/// # Errors
/// No such skill, or the removal fails.
pub fn uninstall(registry_root: &Path, name: &str) -> Result<(), SkillError> {
    let target = registry_root.join(name);
    if !target.join("SKILL.md").is_file() {
        return Err(SkillError::Unknown { name: name.into() });
    }
    std::fs::remove_dir_all(&target).map_err(|e| SkillError::Io {
        path: target.display().to_string(),
        detail: e.to_string(),
    })
}

fn copy_tree(from: &Path, to: &Path) -> Result<(), SkillError> {
    std::fs::create_dir_all(to).map_err(|e| SkillError::Io {
        path: to.display().to_string(),
        detail: e.to_string(),
    })?;
    for e in std::fs::read_dir(from)
        .map_err(|e| SkillError::Io {
            path: from.display().to_string(),
            detail: e.to_string(),
        })?
        .flatten()
    {
        let src = e.path();
        let dst = to.join(e.file_name());
        if src.is_dir() {
            copy_tree(&src, &dst)?;
        } else {
            std::fs::copy(&src, &dst).map_err(|e| SkillError::Io {
                path: src.display().to_string(),
                detail: e.to_string(),
            })?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod relevance_tests {
    use super::{parse_skill_md, relevance};

    fn manifest(front: &str) -> super::SkillManifest {
        parse_skill_md(&format!(
            "---\nname: lint-fixer\nversion: 1.0.0\n{front}\n---\nbody\n"
        ))
        .unwrap()
        .0
    }

    #[test]
    fn a_goal_scores_a_skill_by_shared_words_and_the_score_is_stable() {
        let m =
            manifest("description: fix the warnings a linter reports\ntriggers: [\"lint fix\"]");
        let goal = "the linter warns; fix the warnings";
        let s = relevance(goal, &m);
        assert!(s > 0);
        assert_eq!(s, relevance(goal, &m), "deterministic");
        assert_eq!(relevance("rotate the certificates", &m), 0);
        assert_eq!(relevance("", &m), 0);
        // A trigger word outweighs a description word.
        let by_trigger = manifest("description: something else\ntriggers: [\"lint\"]");
        let by_description = manifest("description: lint\ntriggers: []");
        assert!(relevance("lint", &by_trigger) > relevance("lint", &by_description));
    }
}

#[cfg(test)]
mod guidance_tests {
    use super::bind_guidance;

    #[test]
    fn a_block_is_kept_only_for_an_offered_tool_and_the_result_is_stable() {
        let body = "a\n<!-- modbit:tool git -->\nGIT\n<!-- /modbit:tool -->\nb\n<!-- modbit:tool shell.exec -->\nSHELL\n<!-- /modbit:tool -->\nc";
        let tools = vec!["git.diff".to_owned(), "fs.read".to_owned()];
        let (text, blocks) = bind_guidance(body, &tools);
        assert_eq!(text, "a\nGIT\nb\n\nc");
        assert_eq!(
            blocks,
            vec![("git".to_owned(), true), ("shell.exec".to_owned(), false)]
        );
        assert_eq!(bind_guidance(body, &tools), (text, blocks), "deterministic");
        let (plain, none) = bind_guidance("no blocks here", &tools);
        assert_eq!((plain.as_str(), none.len()), ("no blocks here", 0));
        let (open, b) = bind_guidance("x <!-- modbit:tool nope -->\nrest", &tools);
        assert_eq!(
            (open.as_str(), b.len()),
            ("x ", 1),
            "an unclosed block for an absent tool drops to the end"
        );
    }
}
