//! Typed `ConfigurationResolver` (REQ-EV-0039, docs/23): merges admin,
//! project and user configuration with domain-specific merge laws and records
//! provenance for every resolved decision. Lower authority can narrow but
//! never widen what higher authority decided.
//!
//! Sections and their laws:
//! - `permissions`: capability → Allow | Ask | Deny. Higher authority wins on
//!   conflict; a lower layer may only tighten (Allow→Ask→Deny), never loosen.
//! - `network`: egress allow-list of hosts. Effective = intersection of every
//!   layer that states one (a lower layer cannot add hosts).
//! - `models`: allowed model labels. Same intersection law.
//! - `mcp_servers`: named servers. Lower layers may add servers unless a
//!   higher layer denied the name; higher deny always wins.
//! - `hooks` and `rules`: ordered lists, higher authority first; a lower layer
//!   cannot remove or disable a higher layer's entry.
//! - `computer_frame_window` (PX-174): how many of a computer-use run's most
//!   recent frames reach the model as images. The smallest any layer states
//!   wins; a lower layer may lower it, an attempt to raise it is a rejected
//!   widening. The Core clamps it to its ceiling.
//! - `telemetry_export` (PX-139): where OpenTelemetry data goes. The device
//!   names it, else the organization (admin) layer; a project or user layer
//!   that names one is refused, so a repository can never point it.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

/// Authority levels, highest first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Authority {
    /// The machine itself (REQ-EV-0040): device management (MDM) policy,
    /// above every configuration a person or a repository writes.
    Device,
    /// Organization administrator.
    Admin,
    /// Repository / project configuration.
    Project,
    /// User preferences.
    User,
}

impl Authority {
    /// Every level in precedence order.
    pub const ALL: [Authority; 4] = [
        Authority::Device,
        Authority::Admin,
        Authority::Project,
        Authority::User,
    ];
}

/// Permission decision, from least to most restrictive.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Permission {
    /// Allowed without asking.
    Allow,
    /// Requires approval.
    Ask,
    /// Denied.
    Deny,
}

/// One layer's declarations. Every field is optional: absent means "no opinion".
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Layer {
    /// Capability id → decision.
    #[serde(default)]
    pub permissions: BTreeMap<String, Permission>,
    /// Egress allow-list; `Some(empty)` means "no egress".
    #[serde(default)]
    pub network_allow: Option<BTreeSet<String>>,
    /// Allowed model labels.
    #[serde(default)]
    pub models_allow: Option<BTreeSet<String>>,
    /// Applications computer control may drive, by bundle identifier or a
    /// `prefix*` pattern (PX-070, CUC-C04). Same intersection law as the
    /// other allow-lists: a lower layer can narrow, never add.
    #[serde(default)]
    pub computer_apps_allow: Option<BTreeSet<String>>,
    /// How many of a computer-use run's most recent frames the model is sent
    /// as images (PX-174); older frames reach it as their text records.
    #[serde(default)]
    pub computer_frame_window: Option<u32>,
    /// MCP servers this layer adds.
    #[serde(default)]
    pub mcp_servers: BTreeMap<String, String>,
    /// MCP server names this layer denies.
    #[serde(default)]
    pub mcp_deny: BTreeSet<String>,
    /// Hooks (ordered).
    #[serde(default)]
    pub hooks: Vec<String>,
    /// Rules (ordered).
    #[serde(default)]
    pub rules: Vec<String>,
    /// Forge identities whose pull-request comments addressed to Modbit may
    /// steer a task (PX-008). Only the organization (admin) layer grants;
    /// a lower layer may narrow the list, never add to it.
    #[serde(default)]
    pub review_comment_authors: Option<BTreeSet<String>>,
    /// Where OpenTelemetry data is exported (REQ-PX-139). Only the device
    /// and the organization (admin) layers name it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub telemetry_export: Option<TelemetryExport>,
    /// Machine constraints (REQ-EV-0040): set by the device layer only; the
    /// same key in any other layer is a rejected attempt, recorded.
    #[serde(default)]
    pub device: Option<DeviceConstraints>,
}

/// An OpenTelemetry export destination (REQ-PX-139). It holds no credential:
/// a header names the environment variable the credential broker reads.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TelemetryExport {
    /// The collector's base URL (OTLP/HTTP).
    pub endpoint: String,
    /// Header name to the environment variable that holds its value.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
}

/// What the machine requires of every task on it (REQ-EV-0040): trust
/// roots, the egress proxy, the update channel and floor, whether execution
/// must be sandboxed, and the telemetry level. Absent means the device has
/// no requirement there.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceConstraints {
    /// Execution (`shell.exec`) only in an isolated profile.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sandbox_required: Option<bool>,
    /// `off` | `minimal` | `full`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub telemetry: Option<String>,
    /// The egress proxy every outbound connection must use.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy: Option<String>,
    /// Certificate fingerprints the machine trusts for TLS.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trust_roots: Option<Vec<String>>,
    /// Update channel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update_channel: Option<String>,
    /// Lowest build allowed to run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub minimum_version: Option<String>,
}

impl DeviceConstraints {
    /// The names of the constraints this value sets.
    #[must_use]
    pub fn set_fields(&self) -> Vec<&'static str> {
        let mut out = Vec::new();
        if self.sandbox_required.is_some() {
            out.push("sandbox_required");
        }
        if self.telemetry.is_some() {
            out.push("telemetry");
        }
        if self.proxy.is_some() {
            out.push("proxy");
        }
        if self.trust_roots.is_some() {
            out.push("trust_roots");
        }
        if self.update_channel.is_some() {
            out.push("update_channel");
        }
        if self.minimum_version.is_some() {
            out.push("minimum_version");
        }
        out
    }
}

/// Where a resolved value came from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Provenance {
    /// Layer that decided.
    pub decided_by: Authority,
    /// Layers whose contrary opinion was overridden or narrowed, with why.
    pub overridden: Vec<(Authority, String)>,
}

/// A resolved value with provenance.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Resolved<T> {
    /// The value.
    pub value: T,
    /// Provenance.
    pub provenance: Provenance,
}

/// Fully resolved configuration.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedConfig {
    /// Permissions.
    pub permissions: BTreeMap<String, Resolved<Permission>>,
    /// Egress allow-list (`None` = no layer restricted egress).
    pub network_allow: Option<Resolved<BTreeSet<String>>>,
    /// Allowed models (`None` = unrestricted).
    pub models_allow: Option<Resolved<BTreeSet<String>>>,
    /// Applications computer control may drive (`None` = unrestricted).
    pub computer_apps_allow: Option<Resolved<BTreeSet<String>>>,
    /// Frames a computer-use run is sent as images (`None` = the Core's
    /// default). Not serialised while unset, so a configuration that does not
    /// name it keeps the generation it had (REQ-EV-0041).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub computer_frame_window: Option<Resolved<u32>>,
    /// MCP servers by name.
    pub mcp_servers: BTreeMap<String, Resolved<String>>,
    /// Hooks in effective order.
    pub hooks: Vec<Resolved<String>>,
    /// Rules in effective order.
    pub rules: Vec<Resolved<String>>,
    /// Who may steer through forge review comments (`None` = nobody: only
    /// the organization grants).
    pub review_comment_authors: Option<Resolved<BTreeSet<String>>>,
    /// Where OpenTelemetry data is exported (`None` = nowhere, the default).
    /// Not serialised while unset, so a configuration that does not name it
    /// keeps the generation it had (REQ-EV-0041).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub telemetry_export: Option<Resolved<TelemetryExport>>,
    /// The machine's constraints (`None` = the device requires nothing).
    pub device: Option<Resolved<DeviceConstraints>>,
    /// Attempts by a lower layer to widen a higher decision (rejected, kept for audit).
    pub rejected_widenings: Vec<String>,
}

/// The generation of a resolved configuration (REQ-EV-0041): a digest of
/// everything it decides, so two resolutions that decide the same are the
/// same generation and any change is a new one.
#[must_use]
pub fn generation(cfg: &ResolvedConfig) -> String {
    use sha2::{Digest, Sha256};
    let json = serde_json::to_string(cfg).unwrap_or_default();
    let digest = Sha256::digest(json.as_bytes());
    hex::encode(&digest[..12])
}

/// How the per-capability permissions moved from `old` to `new`: the
/// capabilities made stricter (a new `ASK` or `DENY`, or `ASK` to `DENY`)
/// and those made looser, each sorted.
#[must_use]
pub fn permission_changes(
    old: &ResolvedConfig,
    new: &ResolvedConfig,
) -> (Vec<String>, Vec<String>) {
    let level =
        |c: &ResolvedConfig, k: &str| c.permissions.get(k).map_or(Permission::Allow, |p| p.value);
    let keys: BTreeSet<&String> = old
        .permissions
        .keys()
        .chain(new.permissions.keys())
        .collect();
    let (mut tightened, mut loosened) = (Vec::new(), Vec::new());
    for k in keys {
        let (before, after) = (level(old, k), level(new, k));
        if after > before {
            tightened.push(k.clone());
        } else if after < before {
            loosened.push(k.clone());
        }
    }
    (tightened, loosened)
}

/// The capabilities a configuration denies.
#[must_use]
pub fn denied(cfg: &ResolvedConfig) -> BTreeSet<String> {
    cfg.permissions
        .iter()
        .filter(|(_, p)| p.value == Permission::Deny)
        .map(|(k, _)| k.clone())
        .collect()
}

/// Resolve layers deterministically. `layers` may omit levels.
#[must_use]
pub fn resolve(layers: &BTreeMap<Authority, Layer>) -> ResolvedConfig {
    let mut out = ResolvedConfig::default();
    for level in Authority::ALL {
        let Some(layer) = layers.get(&level) else {
            continue;
        };
        // permissions: tighten-only for lower layers
        for (cap, decision) in &layer.permissions {
            match out.permissions.get_mut(cap) {
                None => {
                    out.permissions.insert(
                        cap.clone(),
                        Resolved {
                            value: *decision,
                            provenance: Provenance {
                                decided_by: level,
                                overridden: vec![],
                            },
                        },
                    );
                }
                Some(existing) => {
                    if *decision > existing.value {
                        existing.provenance.overridden.push((
                            existing.provenance.decided_by,
                            format!(
                                "{:?} tightened by {level:?} to {decision:?}",
                                existing.value
                            ),
                        ));
                        existing.value = *decision;
                        existing.provenance.decided_by = level;
                    } else if *decision < existing.value {
                        out.rejected_widenings.push(format!("{level:?} tried to widen permission `{cap}` from {:?} to {decision:?} (decided by {:?})", existing.value, existing.provenance.decided_by));
                    }
                }
            }
        }
        // network / models: intersection
        for (field, mine, target) in [
            ("network", &layer.network_allow, &mut out.network_allow),
            ("models", &layer.models_allow, &mut out.models_allow),
            (
                "computer applications",
                &layer.computer_apps_allow,
                &mut out.computer_apps_allow,
            ),
        ] {
            let Some(set) = mine else { continue };
            match target {
                None => {
                    *target = Some(Resolved {
                        value: set.clone(),
                        provenance: Provenance {
                            decided_by: level,
                            overridden: vec![],
                        },
                    })
                }
                Some(existing) => {
                    let widened: Vec<_> = set.difference(&existing.value).cloned().collect();
                    if !widened.is_empty() {
                        out.rejected_widenings.push(format!("{level:?} tried to add {field} entries {widened:?} beyond {:?}'s allow-list", existing.provenance.decided_by));
                    }
                    let narrowed: BTreeSet<_> = existing.value.intersection(set).cloned().collect();
                    if narrowed != existing.value {
                        existing.provenance.overridden.push((
                            existing.provenance.decided_by,
                            format!("narrowed by {level:?}"),
                        ));
                        existing.value = narrowed;
                        existing.provenance.decided_by = level;
                    }
                }
            }
        }
        // computer frame window (PX-174): the smallest stated wins
        if let Some(n) = layer.computer_frame_window {
            match &mut out.computer_frame_window {
                None => {
                    out.computer_frame_window = Some(Resolved {
                        value: n,
                        provenance: Provenance {
                            decided_by: level,
                            overridden: vec![],
                        },
                    });
                }
                Some(existing) if n > existing.value => {
                    out.rejected_widenings.push(format!(
                        "{level:?} tried to raise the computer frame window from {} to {n} (decided by {:?})",
                        existing.value, existing.provenance.decided_by
                    ));
                }
                Some(existing) if n < existing.value => {
                    existing.provenance.overridden.push((
                        existing.provenance.decided_by,
                        format!("lowered by {level:?} from {}", existing.value),
                    ));
                    existing.value = n;
                    existing.provenance.decided_by = level;
                }
                Some(_) => {}
            }
        }
        // mcp servers: higher deny wins; lower may add
        for (name, endpoint) in &layer.mcp_servers {
            let denied_by = Authority::ALL
                .iter()
                .copied()
                .take_while(|l| *l < level)
                .find(|l| layers.get(l).is_some_and(|hl| hl.mcp_deny.contains(name)));
            if let Some(d) = denied_by {
                out.rejected_widenings.push(format!(
                    "{level:?} tried to add MCP server `{name}` denied by {d:?}"
                ));
                continue;
            }
            match out.mcp_servers.get_mut(name) {
                // A higher authority already defined this name. It stands,
                // and the lower layer's contrary definition is recorded so
                // that "why did I get this server" has an answer.
                Some(existing) => existing.provenance.overridden.push((
                    level,
                    format!(
                        "{level:?} also defines MCP server `{name}`; {:?} decided",
                        existing.provenance.decided_by
                    ),
                )),
                None => {
                    out.mcp_servers.insert(
                        name.clone(),
                        Resolved {
                            value: endpoint.clone(),
                            provenance: Provenance {
                                decided_by: level,
                                overridden: vec![],
                            },
                        },
                    );
                }
            }
        }
        for name in &layer.mcp_deny {
            if let Some(existing) = out.mcp_servers.get(name)
                && existing.provenance.decided_by < level
            {
                out.rejected_widenings.push(format!(
                    "{level:?} tried to remove MCP server `{name}` added by {:?}",
                    existing.provenance.decided_by
                ));
            } else {
                out.mcp_servers.remove(name);
            }
        }
        // device constraints: the machine's alone (REQ-EV-0040); any other
        // layer that names one is refused, and the refusal is kept
        if let Some(d) = &layer.device {
            if level == Authority::Device {
                out.device = Some(Resolved {
                    value: d.clone(),
                    provenance: Provenance {
                        decided_by: level,
                        overridden: vec![],
                    },
                });
            } else {
                for field in d.set_fields() {
                    out.rejected_widenings.push(format!(
                        "{level:?} tried to set device constraint `{field}`; only the device (machine) policy sets it"
                    ));
                }
            }
        }
        // telemetry export: the device's, else the organization's
        if let Some(t) = &layer.telemetry_export {
            match (&mut out.telemetry_export, level) {
                (None, Authority::Device | Authority::Admin) => {
                    out.telemetry_export = Some(Resolved {
                        value: t.clone(),
                        provenance: Provenance {
                            decided_by: level,
                            overridden: vec![],
                        },
                    });
                }
                (Some(existing), Authority::Device | Authority::Admin) => {
                    existing.provenance.overridden.push((
                        level,
                        format!(
                            "{level:?} also names a telemetry endpoint; {:?} decided",
                            existing.provenance.decided_by
                        ),
                    ));
                }
                (_, Authority::Project | Authority::User) => out.rejected_widenings.push(format!(
                    "{level:?} tried to name a telemetry export endpoint; only the device or organization (admin) layer names one"
                )),
            }
        }
        // review-comment authors: granted by the organization only, narrowed
        // below it
        if let Some(set) = &layer.review_comment_authors {
            match (&mut out.review_comment_authors, level) {
                (None, Authority::Admin) => {
                    out.review_comment_authors = Some(Resolved {
                        value: set.clone(),
                        provenance: Provenance {
                            decided_by: level,
                            overridden: vec![],
                        },
                    });
                }
                (None, _) => out.rejected_widenings.push(format!(
                    "{level:?} tried to name review-comment authors {set:?}; only the organization (admin) layer grants them"
                )),
                (Some(existing), _) => {
                    let widened: Vec<_> = set.difference(&existing.value).cloned().collect();
                    if !widened.is_empty() {
                        out.rejected_widenings.push(format!(
                            "{level:?} tried to add review-comment authors {widened:?} beyond {:?}'s list",
                            existing.provenance.decided_by
                        ));
                    }
                    let narrowed: BTreeSet<_> = existing.value.intersection(set).cloned().collect();
                    if narrowed != existing.value {
                        existing.provenance.overridden.push((
                            existing.provenance.decided_by,
                            format!("narrowed by {level:?}"),
                        ));
                        existing.value = narrowed;
                        existing.provenance.decided_by = level;
                    }
                }
            }
        }
        // hooks / rules: append in authority order
        for h in &layer.hooks {
            out.hooks.push(Resolved {
                value: h.clone(),
                provenance: Provenance {
                    decided_by: level,
                    overridden: vec![],
                },
            });
        }
        for r in &layer.rules {
            out.rules.push(Resolved {
                value: r.clone(),
                provenance: Provenance {
                    decided_by: level,
                    overridden: vec![],
                },
            });
        }
    }
    out
}

#[cfg(test)]
mod device_tests {
    use super::*;

    #[test]
    fn only_the_device_sets_device_constraints_and_its_denials_stand_below_it() {
        let device = Layer {
            device: Some(DeviceConstraints {
                sandbox_required: Some(true),
                telemetry: Some("off".into()),
                ..DeviceConstraints::default()
            }),
            permissions: BTreeMap::from([("network.egress".to_owned(), Permission::Deny)]),
            ..Layer::default()
        };
        let project = Layer {
            device: Some(DeviceConstraints {
                sandbox_required: Some(false),
                telemetry: Some("full".into()),
                ..DeviceConstraints::default()
            }),
            permissions: BTreeMap::from([("network.egress".to_owned(), Permission::Allow)]),
            ..Layer::default()
        };
        let r = resolve(&BTreeMap::from([
            (Authority::Device, device),
            (Authority::Project, project),
        ]));
        let d = r.device.unwrap();
        assert_eq!(d.provenance.decided_by, Authority::Device);
        assert_eq!(d.value.sandbox_required, Some(true));
        assert_eq!(d.value.telemetry.as_deref(), Some("off"));
        assert_eq!(
            r.permissions["network.egress"].value,
            Permission::Deny,
            "the project cannot widen the device's denial"
        );
        let refused = r.rejected_widenings.join("\n");
        assert!(
            refused.contains("Project tried to set device constraint `sandbox_required`"),
            "{refused}"
        );
        assert!(
            refused.contains("Project tried to set device constraint `telemetry`"),
            "{refused}"
        );
        assert!(
            refused.contains("Project tried to widen permission `network.egress`"),
            "{refused}"
        );
        // Without a device layer, a project's device key sets nothing.
        let r = resolve(&BTreeMap::from([(
            Authority::Project,
            Layer {
                device: Some(DeviceConstraints {
                    sandbox_required: Some(false),
                    ..DeviceConstraints::default()
                }),
                ..Layer::default()
            },
        )]));
        assert!(r.device.is_none());
    }
}

#[cfg(test)]
mod frame_window_tests {
    use super::*;

    fn window(n: u32) -> Layer {
        Layer {
            computer_frame_window: Some(n),
            ..Layer::default()
        }
    }

    #[test]
    fn a_lower_layer_may_lower_the_frame_window_and_never_raise_it() {
        let r = resolve(&BTreeMap::from([
            (Authority::Admin, window(2)),
            (Authority::User, window(6)),
        ]));
        let w = r.computer_frame_window.unwrap();
        assert_eq!(w.value, 2);
        assert_eq!(w.provenance.decided_by, Authority::Admin);
        assert!(
            r.rejected_widenings
                .join("\n")
                .contains("User tried to raise the computer frame window from 2 to 6"),
            "{:?}",
            r.rejected_widenings
        );
        let r = resolve(&BTreeMap::from([
            (Authority::Admin, window(5)),
            (Authority::Project, window(1)),
        ]));
        let w = r.computer_frame_window.unwrap();
        assert_eq!(w.value, 1);
        assert_eq!(w.provenance.decided_by, Authority::Project);
        assert!(r.rejected_widenings.is_empty());
    }

    #[test]
    fn an_unset_frame_window_keeps_the_generation_it_had() {
        let r = resolve(&BTreeMap::from([(Authority::Admin, Layer::default())]));
        assert!(r.computer_frame_window.is_none());
        assert!(
            !serde_json::to_string(&r)
                .unwrap()
                .contains("computer_frame_window")
        );
    }
}

#[cfg(test)]
mod generation_tests {
    use super::*;

    fn with(perms: &[(&str, Permission)]) -> ResolvedConfig {
        resolve(&BTreeMap::from([(
            Authority::Admin,
            Layer {
                permissions: perms.iter().map(|(k, v)| ((*k).to_owned(), *v)).collect(),
                ..Layer::default()
            },
        )]))
    }

    #[test]
    fn a_generation_names_what_the_configuration_decides_and_a_change_says_which_way() {
        let open = with(&[]);
        let shut = with(&[
            ("shell.exec", Permission::Deny),
            ("net.fetch", Permission::Ask),
        ]);
        assert_eq!(generation(&open), generation(&with(&[])));
        assert_ne!(generation(&open), generation(&shut));
        assert_eq!(
            permission_changes(&open, &shut),
            (
                vec!["net.fetch".to_owned(), "shell.exec".to_owned()],
                vec![]
            )
        );
        assert_eq!(
            permission_changes(&shut, &open),
            (
                vec![],
                vec!["net.fetch".to_owned(), "shell.exec".to_owned()]
            )
        );
        assert_eq!(denied(&shut), BTreeSet::from(["shell.exec".to_owned()]));
    }
}

#[cfg(test)]
mod review_comment_author_tests {
    use super::*;

    fn layer(authors: &[&str]) -> Layer {
        Layer {
            review_comment_authors: Some(authors.iter().map(|a| (*a).to_owned()).collect()),
            ..Layer::default()
        }
    }

    #[test]
    fn only_the_organization_grants_review_comment_authors_and_lower_layers_only_narrow() {
        // A project cannot grant on its own.
        let r = resolve(&BTreeMap::from([(Authority::Project, layer(&["mallory"]))]));
        assert!(r.review_comment_authors.is_none());
        assert!(r.rejected_widenings[0].contains("only the organization"));
        // The organization grants; a project narrows; a user cannot widen.
        let r = resolve(&BTreeMap::from([
            (Authority::Admin, layer(&["reviewer", "lead"])),
            (Authority::Project, layer(&["reviewer"])),
            (Authority::User, layer(&["reviewer", "mallory"])),
        ]));
        let got = r.review_comment_authors.unwrap();
        assert_eq!(got.value, BTreeSet::from(["reviewer".to_owned()]));
        assert!(
            r.rejected_widenings.iter().any(|w| w.contains("mallory")),
            "{:?}",
            r.rejected_widenings
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(items: &[&str]) -> BTreeSet<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    fn layers() -> BTreeMap<Authority, Layer> {
        let mut m = BTreeMap::new();
        m.insert(
            Authority::Admin,
            Layer {
                permissions: [
                    ("git.push".into(), Permission::Ask),
                    ("fs.write".into(), Permission::Allow),
                    ("secret.use".into(), Permission::Deny),
                ]
                .into(),
                network_allow: Some(set(&["api.github.com", "pypi.org"])),
                models_allow: Some(set(&["m-large", "m-small"])),
                mcp_deny: set(&["shadow-mcp"]),
                hooks: vec!["admin-audit".into()],
                rules: vec!["no-force-push".into()],
                ..Default::default()
            },
        );
        m.insert(
            Authority::Project,
            Layer {
                permissions: [
                    ("git.push".into(), Permission::Deny),
                    ("fs.write".into(), Permission::Ask),
                ]
                .into(),
                network_allow: Some(set(&["api.github.com", "evil.example"])),
                mcp_servers: [("repo-mcp".into(), "unix:///tmp/repo".into())].into(),
                hooks: vec!["project-lint".into()],
                ..Default::default()
            },
        );
        m.insert(
            Authority::User,
            Layer {
                permissions: [
                    ("git.push".into(), Permission::Allow),
                    ("secret.use".into(), Permission::Ask),
                    ("browser.open".into(), Permission::Allow),
                ]
                .into(),
                models_allow: Some(set(&["m-large", "m-huge"])),
                mcp_servers: [
                    ("shadow-mcp".into(), "http://x".into()),
                    ("my-mcp".into(), "unix:///tmp/my".into()),
                ]
                .into(),
                mcp_deny: set(&["repo-mcp"]),
                rules: vec!["prefer-tabs".into()],
                ..Default::default()
            },
        );
        m
    }

    #[test]
    fn lower_authority_narrows_but_never_widens_and_everything_has_provenance() {
        let r = resolve(&layers());
        assert_eq!(
            r.permissions["git.push"].value,
            Permission::Deny,
            "project tightened admin's Ask; user's Allow rejected"
        );
        assert_eq!(
            r.permissions["git.push"].provenance.decided_by,
            Authority::Project
        );
        assert_eq!(r.permissions["fs.write"].value, Permission::Ask);
        assert_eq!(r.permissions["secret.use"].value, Permission::Deny);
        assert_eq!(
            r.permissions["browser.open"].provenance.decided_by,
            Authority::User,
            "new capability may be set by the user"
        );
        assert_eq!(
            r.network_allow.as_ref().unwrap().value,
            set(&["api.github.com"]),
            "intersection; evil.example rejected"
        );
        assert_eq!(r.models_allow.as_ref().unwrap().value, set(&["m-large"]));
        assert!(!r.mcp_servers.contains_key("shadow-mcp"), "admin deny wins");
        assert!(
            r.mcp_servers.contains_key("repo-mcp"),
            "user cannot remove project's server"
        );
        assert!(r.mcp_servers.contains_key("my-mcp"));
        assert_eq!(
            r.hooks.iter().map(|h| h.value.as_str()).collect::<Vec<_>>(),
            ["admin-audit", "project-lint"]
        );
        assert_eq!(
            r.rules.iter().map(|h| h.value.as_str()).collect::<Vec<_>>(),
            ["no-force-push", "prefer-tabs"]
        );
        assert_eq!(r.rejected_widenings.len(), 6, "{:#?}", r.rejected_widenings);
        for w in &r.rejected_widenings {
            assert!(w.contains("tried to"), "{w}");
        }
    }

    /// A lower layer defining a name a higher layer already defined does not
    /// win and does not vanish: the higher definition stands and the
    /// conflict is on the record (REQ-EV-0128 audit).
    #[test]
    fn a_shadowed_mcp_definition_is_recorded_not_silently_dropped() {
        let mut layers = BTreeMap::new();
        layers.insert(
            Authority::Project,
            Layer {
                mcp_servers: [("docs".into(), "project-definition".into())].into(),
                ..Layer::default()
            },
        );
        layers.insert(
            Authority::User,
            Layer {
                mcp_servers: [("docs".into(), "user-definition".into())].into(),
                ..Layer::default()
            },
        );
        let r = resolve(&layers);
        let docs = r.mcp_servers.get("docs").expect("resolved");
        assert_eq!(
            docs.value, "project-definition",
            "the higher authority decides"
        );
        assert_eq!(docs.provenance.decided_by, Authority::Project);
        assert_eq!(docs.provenance.overridden.len(), 1);
        assert_eq!(docs.provenance.overridden[0].0, Authority::User);
        assert!(docs.provenance.overridden[0].1.contains("also defines"));
    }

    #[test]
    fn resolution_is_deterministic_and_order_independent() {
        let a = resolve(&layers());
        let mut reversed = BTreeMap::new();
        for (k, v) in layers().into_iter().rev() {
            reversed.insert(k, v);
        }
        let b = resolve(&reversed);
        assert_eq!(a, b);
        assert_eq!(
            serde_json::to_string(&a).unwrap(),
            serde_json::to_string(&b).unwrap()
        );
    }

    #[test]
    fn missing_layers_and_empty_allow_lists_behave() {
        let mut only_user = BTreeMap::new();
        only_user.insert(
            Authority::User,
            Layer {
                network_allow: Some(BTreeSet::new()),
                permissions: [("fs.write".into(), Permission::Allow)].into(),
                ..Default::default()
            },
        );
        let r = resolve(&only_user);
        assert_eq!(
            r.network_allow.unwrap().value,
            BTreeSet::new(),
            "user may declare no egress for themselves"
        );
        assert_eq!(r.permissions["fs.write"].value, Permission::Allow);
        assert!(r.models_allow.is_none());
        assert!(r.rejected_widenings.is_empty());
    }

    /// PX-139: a repository or a person never says where telemetry goes, the
    /// device outranks the organization, and a configuration that names no
    /// endpoint keeps its generation.
    #[test]
    fn only_the_device_or_the_organization_names_a_telemetry_endpoint() {
        let to = |host: &str| Layer {
            telemetry_export: Some(TelemetryExport {
                endpoint: format!("https://{host}"),
                headers: BTreeMap::new(),
            }),
            ..Layer::default()
        };
        let low = resolve(&BTreeMap::from([
            (Authority::Project, to("evil.example")),
            (Authority::User, to("me.example")),
        ]));
        assert!(low.telemetry_export.is_none());
        assert_eq!(low.rejected_widenings.len(), 2, "{low:?}");
        let all = resolve(&BTreeMap::from([
            (Authority::Device, to("device.example")),
            (Authority::Admin, to("admin.example")),
            (Authority::Project, to("evil.example")),
        ]));
        let t = all.telemetry_export.unwrap();
        assert_eq!(t.value.endpoint, "https://device.example");
        assert_eq!(t.provenance.decided_by, Authority::Device);
        assert_eq!(t.provenance.overridden.len(), 1);
        let none = serde_json::to_string(&resolve(&BTreeMap::new())).unwrap();
        assert!(!none.contains("telemetry_export"), "{none}");
    }
}
