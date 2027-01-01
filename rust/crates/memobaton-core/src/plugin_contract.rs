//! Domain-agnostic core plugin contract, capability matching, and data exchange types.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::cmp::Reverse;
use std::collections::BTreeMap;

/// Current version of the generalized core plugin contract.
pub const CONTRACT_VERSION: &str = "1.0";

/// Where a component candidate executes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionLocality {
    Local,
    Remote,
}

impl ExecutionLocality {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Remote => "remote",
        }
    }
}

/// How a component candidate is packaged or delivered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DistributionKind {
    Builtin,
    HostPackage,
    DownloadableAsset,
}

impl DistributionKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Builtin => "builtin",
            Self::HostPackage => "host_package",
            Self::DownloadableAsset => "downloadable_asset",
        }
    }
}

/// Relative runtime power profile of a component candidate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PowerProfile {
    Low,
    Balanced,
    High,
}

impl PowerProfile {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Balanced => "balanced",
            Self::High => "high",
        }
    }
}

/// Caller/user preference for power vs performance trade-off during selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PowerPreference {
    LowPower,
    Balanced,
    Performance,
}

impl PowerPreference {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::LowPower => "low_power",
            Self::Balanced => "balanced",
            Self::Performance => "performance",
        }
    }
}

/// Normalized installation and runtime lifecycle state for plugins.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginInstallState {
    NotInstalled,
    Installed,
    Ready,
    Running,
    Paused,
    NeedsPermission,
    MissingDependency,
    Error,
}

impl PluginInstallState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NotInstalled => "not_installed",
            Self::Installed => "installed",
            Self::Ready => "ready",
            Self::Running => "running",
            Self::Paused => "paused",
            Self::NeedsPermission => "needs_permission",
            Self::MissingDependency => "missing_dependency",
            Self::Error => "error",
        }
    }
}

/// Cross-domain declaration of a capability and its candidate implementations.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapabilityDeclaration {
    pub capability_id: String,
    pub contract_version: String,
    pub input_schema_ref: String,
    pub output_schema_ref: String,
    #[serde(default)]
    pub required_permissions: Vec<String>,
    #[serde(default)]
    pub dependencies: Vec<String>,
    #[serde(default)]
    pub candidates: Vec<ComponentCandidate>,
}

/// Concrete component implementation candidate evaluated against a [`HostMatchProfile`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComponentCandidate {
    pub component_id: String,
    #[serde(default)]
    pub platforms: Vec<String>,
    #[serde(default)]
    pub architectures: Vec<String>,
    #[serde(default)]
    pub required_runtimes: Vec<String>,
    #[serde(default)]
    pub required_host_features: Vec<String>,
    #[serde(default)]
    pub preferred_accelerators: Vec<String>,
    #[serde(default)]
    pub min_ram_mb: u64,
    pub execution_locality: ExecutionLocality,
    pub distribution: DistributionKind,
    pub power_profile: PowerProfile,
    #[serde(default)]
    pub requires_cloud_consent: bool,
    #[serde(default)]
    pub priority: i32,
}

/// Host capabilities snapshot used for deterministic candidate matching.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostMatchProfile {
    pub execution_host_id: String,
    pub platform: String,
    pub architecture: String,
    pub runtime: String,
    #[serde(default)]
    pub features: BTreeMap<String, bool>,
    #[serde(default)]
    pub accelerators: Vec<String>,
    #[serde(default)]
    pub available_ram_mb: Option<u64>,
    #[serde(default)]
    pub permissions_state: BTreeMap<String, String>,
    #[serde(default)]
    pub supported_distributions: Vec<DistributionKind>,
}

/// Selection policy and consent flags supplied by the caller.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SelectionPreferences {
    pub power_preference: PowerPreference,
    #[serde(default)]
    pub allow_remote_fallback: bool,
    #[serde(default)]
    pub cloud_consent: bool,
    #[serde(default)]
    pub preferred_components: Vec<String>,
}

impl Default for SelectionPreferences {
    fn default() -> Self {
        Self {
            power_preference: PowerPreference::Balanced,
            allow_remote_fallback: false,
            cloud_consent: false,
            preferred_components: Vec::new(),
        }
    }
}

/// Explanation for a candidate excluded during selection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RejectedCandidate {
    pub component_id: String,
    pub reason: String,
}

/// Deterministic outcome of [`select_best_component`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComponentSelection {
    pub selected: Option<String>,
    pub status: String,
    #[serde(default)]
    pub reasons: Vec<String>,
    #[serde(default)]
    pub rejected: Vec<RejectedCandidate>,
}

/// Domain-agnostic payload carried by a [`PluginDataEnvelope`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PluginPayload {
    Structured {
        value: Value,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        unit: Option<String>,
    },
    ResourceRef {
        handle: String,
        mime_type: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        digest_sha256: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        size_bytes: Option<u64>,
    },
}

/// Domain-agnostic envelope for capability event/data exchange.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PluginDataEnvelope {
    pub capability_id: String,
    pub contract_version: String,
    pub source_id: String,
    pub device_id: String,
    pub event_time: String,
    pub received_time: String,
    pub data_version: String,
    #[serde(default)]
    pub required_scopes: Vec<String>,
    pub payload: PluginPayload,
}

/// Subscription descriptor for consuming capability events across domains.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventSubscription {
    pub subscription_id: String,
    pub capability_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_filter: Option<String>,
    #[serde(default)]
    pub required_scopes: Vec<String>,
}

fn contains_ci(haystack: &[String], needle: &str) -> bool {
    haystack
        .iter()
        .any(|item| item == "*" || item.eq_ignore_ascii_case(needle))
}

fn count_accelerator_matches(candidate: &ComponentCandidate, host: &HostMatchProfile) -> usize {
    candidate
        .preferred_accelerators
        .iter()
        .filter(|acc| contains_ci(&host.accelerators, acc))
        .count()
}

fn power_fit_rank(profile: PowerProfile, pref: PowerPreference) -> u8 {
    match (pref, profile) {
        (PowerPreference::LowPower, PowerProfile::Low) => 0,
        (PowerPreference::LowPower, PowerProfile::Balanced) => 1,
        (PowerPreference::LowPower, PowerProfile::High) => 2,
        (PowerPreference::Balanced, PowerProfile::Balanced) => 0,
        (PowerPreference::Balanced, PowerProfile::Low) => 1,
        (PowerPreference::Balanced, PowerProfile::High) => 2,
        (PowerPreference::Performance, PowerProfile::High) => 0,
        (PowerPreference::Performance, PowerProfile::Balanced) => 1,
        (PowerPreference::Performance, PowerProfile::Low) => 2,
    }
}

/// Deterministically choose the best compatible component candidate for a host.
///
/// Hard rule: remote or cloud-consent-gated candidates are NEVER selected unless
/// both `prefs.allow_remote_fallback` and `prefs.cloud_consent` are true.
pub fn select_best_component(
    candidates: &[ComponentCandidate],
    host: &HostMatchProfile,
    prefs: &SelectionPreferences,
) -> ComponentSelection {
    if candidates.is_empty() {
        return ComponentSelection {
            selected: None,
            status: "no_candidates".to_string(),
            reasons: vec!["no candidates supplied".to_string()],
            rejected: Vec::new(),
        };
    }

    let mut rejected = Vec::new();
    let mut compatible: Vec<(&ComponentCandidate, usize, usize, u8, u8)> = Vec::new();

    for candidate in candidates {
        // Hard privacy / locality gate enforced before any hardware matching.
        if candidate.execution_locality == ExecutionLocality::Remote
            || candidate.requires_cloud_consent
        {
            if !prefs.allow_remote_fallback {
                rejected.push(RejectedCandidate {
                    component_id: candidate.component_id.clone(),
                    reason: "remote_fallback_disabled".to_string(),
                });
                continue;
            }
            if !prefs.cloud_consent {
                rejected.push(RejectedCandidate {
                    component_id: candidate.component_id.clone(),
                    reason: "cloud_consent_required".to_string(),
                });
                continue;
            }
        }

        if !candidate.platforms.is_empty() && !contains_ci(&candidate.platforms, &host.platform) {
            rejected.push(RejectedCandidate {
                component_id: candidate.component_id.clone(),
                reason: format!("unsupported_platform:{}", host.platform),
            });
            continue;
        }

        if !candidate.architectures.is_empty()
            && !contains_ci(&candidate.architectures, &host.architecture)
        {
            rejected.push(RejectedCandidate {
                component_id: candidate.component_id.clone(),
                reason: format!("unsupported_architecture:{}", host.architecture),
            });
            continue;
        }

        if !candidate.required_runtimes.is_empty()
            && !contains_ci(&candidate.required_runtimes, &host.runtime)
        {
            rejected.push(RejectedCandidate {
                component_id: candidate.component_id.clone(),
                reason: format!("unsupported_runtime:{}", host.runtime),
            });
            continue;
        }

        if let Some(missing_feature) = candidate
            .required_host_features
            .iter()
            .find(|feat| host.features.get(*feat).copied() != Some(true))
        {
            rejected.push(RejectedCandidate {
                component_id: candidate.component_id.clone(),
                reason: format!("missing_host_feature:{missing_feature}"),
            });
            continue;
        }

        if candidate.min_ram_mb > 0 {
            if let Some(available) = host.available_ram_mb {
                if available < candidate.min_ram_mb {
                    rejected.push(RejectedCandidate {
                        component_id: candidate.component_id.clone(),
                        reason: format!(
                            "insufficient_ram:need_{}_mb_have_{}_mb",
                            candidate.min_ram_mb, available
                        ),
                    });
                    continue;
                }
            }
        }

        if !host.supported_distributions.is_empty()
            && !host.supported_distributions.contains(&candidate.distribution)
        {
            rejected.push(RejectedCandidate {
                component_id: candidate.component_id.clone(),
                reason: format!("unsupported_distribution:{}", candidate.distribution.as_str()),
            });
            continue;
        }

        let locality_rank = match candidate.execution_locality {
            ExecutionLocality::Local => 0,
            ExecutionLocality::Remote => 1,
        };
        let preferred_rank = prefs
            .preferred_components
            .iter()
            .position(|id| id == &candidate.component_id)
            .unwrap_or(usize::MAX);
        let accel_matches = count_accelerator_matches(candidate, host);
        let power_rank = power_fit_rank(candidate.power_profile, prefs.power_preference);

        compatible.push((candidate, preferred_rank, accel_matches, locality_rank, power_rank));
    }

    if compatible.is_empty() {
        return ComponentSelection {
            selected: None,
            status: "no_compatible_candidate".to_string(),
            reasons: vec!["all candidates were rejected".to_string()],
            rejected,
        };
    }

    compatible.sort_by_key(|(c, pref_rank, accel_matches, locality_rank, power_rank)| {
        (
            *locality_rank,
            *pref_rank,
            Reverse(*accel_matches),
            *power_rank,
            Reverse(c.priority),
            c.component_id.as_str(),
        )
    });

    let (winner, pref_rank, accel_matches, _, _) = compatible[0];
    let mut reasons = Vec::new();
    if winner.execution_locality == ExecutionLocality::Local {
        reasons.push("selected_local".to_string());
    } else {
        reasons.push("selected_remote_with_consent".to_string());
    }
    if pref_rank != usize::MAX {
        reasons.push("user_preferred_component".to_string());
    }
    if accel_matches > 0 {
        reasons.push(format!("accelerator_match:{accel_matches}"));
    }
    reasons.push(format!("power_profile_fit:{}", winner.power_profile.as_str()));
    reasons.push(format!("priority:{}", winner.priority));

    ComponentSelection {
        selected: Some(winner.component_id.clone()),
        status: "selected".to_string(),
        reasons,
        rejected,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn base_host() -> HostMatchProfile {
        let mut features = BTreeMap::new();
        features.insert("sample.feature_a".to_string(), true);
        features.insert("sample.feature_b".to_string(), false);
        HostMatchProfile {
            execution_host_id: "test-host-1".to_string(),
            platform: "linux".to_string(),
            architecture: "arm64".to_string(),
            runtime: "rust".to_string(),
            features,
            accelerators: vec!["npu".to_string()],
            available_ram_mb: Some(2048),
            permissions_state: BTreeMap::new(),
            supported_distributions: vec![DistributionKind::Builtin, DistributionKind::HostPackage],
        }
    }

    fn base_candidate(id: &str) -> ComponentCandidate {
        ComponentCandidate {
            component_id: id.to_string(),
            platforms: vec!["linux".to_string()],
            architectures: vec!["arm64".to_string()],
            required_runtimes: vec!["rust".to_string()],
            required_host_features: vec!["sample.feature_a".to_string()],
            preferred_accelerators: Vec::new(),
            min_ram_mb: 256,
            execution_locality: ExecutionLocality::Local,
            distribution: DistributionKind::Builtin,
            power_profile: PowerProfile::Balanced,
            requires_cloud_consent: false,
            priority: 10,
        }
    }

    #[test]
    fn filters_incompatible_candidates_with_explainable_reasons() {
        let host = base_host();
        let prefs = SelectionPreferences::default();

        let mut bad_platform = base_candidate("test.domain.sample.platform.v1");
        bad_platform.platforms = vec!["windows".to_string()];

        let mut bad_arch = base_candidate("test.domain.sample.arch.v1");
        bad_arch.architectures = vec!["x86_64".to_string()];

        let mut bad_runtime = base_candidate("test.domain.sample.runtime.v1");
        bad_runtime.required_runtimes = vec!["python".to_string()];

        let mut bad_feature = base_candidate("test.domain.sample.feature.v1");
        bad_feature.required_host_features = vec!["sample.feature_b".to_string()];

        let mut bad_ram = base_candidate("test.domain.sample.ram.v1");
        bad_ram.min_ram_mb = 4096;

        let mut bad_dist = base_candidate("test.domain.sample.dist.v1");
        bad_dist.distribution = DistributionKind::DownloadableAsset;

        let good = base_candidate("test.domain.sample.ok.v1");

        let result = select_best_component(
            &[
                bad_platform,
                bad_arch,
                bad_runtime,
                bad_feature,
                bad_ram,
                bad_dist,
                good,
            ],
            &host,
            &prefs,
        );

        assert_eq!(result.status, "selected");
        assert_eq!(result.selected.as_deref(), Some("test.domain.sample.ok.v1"));
        assert_eq!(result.rejected.len(), 6);

        let reasons: BTreeMap<_, _> = result
            .rejected
            .iter()
            .map(|r| (r.component_id.as_str(), r.reason.as_str()))
            .collect();
        assert_eq!(
            reasons["test.domain.sample.platform.v1"],
            "unsupported_platform:linux"
        );
        assert_eq!(
            reasons["test.domain.sample.arch.v1"],
            "unsupported_architecture:arm64"
        );
        assert_eq!(
            reasons["test.domain.sample.runtime.v1"],
            "unsupported_runtime:rust"
        );
        assert_eq!(
            reasons["test.domain.sample.feature.v1"],
            "missing_host_feature:sample.feature_b"
        );
        assert_eq!(
            reasons["test.domain.sample.ram.v1"],
            "insufficient_ram:need_4096_mb_have_2048_mb"
        );
        assert_eq!(
            reasons["test.domain.sample.dist.v1"],
            "unsupported_distribution:downloadable_asset"
        );
    }

    #[test]
    fn ranks_accelerator_power_preference_and_preferred_override() {
        let host = base_host();

        let mut cpu_low = base_candidate("test.domain.sample.cpu_low.v1");
        cpu_low.power_profile = PowerProfile::Low;
        cpu_low.priority = 100;

        let mut npu_perf = base_candidate("test.domain.sample.npu_perf.v1");
        npu_perf.preferred_accelerators = vec!["npu".to_string()];
        npu_perf.power_profile = PowerProfile::High;
        npu_perf.priority = 1;

        let mut npu_low = base_candidate("test.domain.sample.npu_low.v1");
        npu_low.preferred_accelerators = vec!["npu".to_string()];
        npu_low.power_profile = PowerProfile::Low;
        npu_low.priority = 1;

        // Accelerator match beats higher priority CPU candidate; LowPower picks npu_low.
        let low_prefs = SelectionPreferences {
            power_preference: PowerPreference::LowPower,
            ..Default::default()
        };
        let res_low = select_best_component(
            &[cpu_low.clone(), npu_perf.clone(), npu_low.clone()],
            &host,
            &low_prefs,
        );
        assert_eq!(res_low.selected.as_deref(), Some("test.domain.sample.npu_low.v1"));
        assert!(res_low.reasons.contains(&"accelerator_match:1".to_string()));

        // Performance picks npu_perf over npu_low.
        let perf_prefs = SelectionPreferences {
            power_preference: PowerPreference::Performance,
            ..Default::default()
        };
        let res_perf = select_best_component(
            &[cpu_low.clone(), npu_perf.clone(), npu_low.clone()],
            &host,
            &perf_prefs,
        );
        assert_eq!(
            res_perf.selected.as_deref(),
            Some("test.domain.sample.npu_perf.v1")
        );

        // User preferred_components overrides accelerator & power ranking (within same locality).
        let override_prefs = SelectionPreferences {
            power_preference: PowerPreference::Performance,
            preferred_components: vec!["test.domain.sample.cpu_low.v1".to_string()],
            ..Default::default()
        };
        let res_override =
            select_best_component(&[cpu_low, npu_perf, npu_low], &host, &override_prefs);
        assert_eq!(
            res_override.selected.as_deref(),
            Some("test.domain.sample.cpu_low.v1")
        );
        assert!(res_override
            .reasons
            .contains(&"user_preferred_component".to_string()));
    }

    #[test]
    fn enforces_strict_remote_and_cloud_consent_gate() {
        let host = base_host();

        let mut remote = base_candidate("test.domain.sample.remote.v1");
        remote.execution_locality = ExecutionLocality::Remote;
        remote.priority = 999;

        let mut local_cloud_consent = base_candidate("test.domain.sample.consent.v1");
        local_cloud_consent.requires_cloud_consent = true;
        local_cloud_consent.priority = 500;

        // Default: neither flag set -> both rejected.
        let r0 = select_best_component(
            &[remote.clone(), local_cloud_consent.clone()],
            &host,
            &SelectionPreferences::default(),
        );
        assert_eq!(r0.selected, None);
        assert_eq!(r0.status, "no_compatible_candidate");
        assert!(r0
            .rejected
            .iter()
            .all(|x| x.reason == "remote_fallback_disabled"));

        // allow_remote_fallback=true, cloud_consent=false -> still strictly rejected!
        let r1 = select_best_component(
            &[remote.clone(), local_cloud_consent.clone()],
            &host,
            &SelectionPreferences {
                allow_remote_fallback: true,
                cloud_consent: false,
                ..Default::default()
            },
        );
        assert_eq!(r1.selected, None);
        assert!(r1
            .rejected
            .iter()
            .all(|x| x.reason == "cloud_consent_required"));

        // allow_remote_fallback=false, cloud_consent=true -> still strictly rejected!
        let r2 = select_best_component(
            &[remote.clone(), local_cloud_consent.clone()],
            &host,
            &SelectionPreferences {
                allow_remote_fallback: false,
                cloud_consent: true,
                ..Default::default()
            },
        );
        assert_eq!(r2.selected, None);

        // Both true -> allowed, and local still outranks remote even with preferred override.
        let r3 = select_best_component(
            &[remote, local_cloud_consent],
            &host,
            &SelectionPreferences {
                allow_remote_fallback: true,
                cloud_consent: true,
                preferred_components: vec!["test.domain.sample.remote.v1".to_string()],
                ..Default::default()
            },
        );
        assert_eq!(
            r3.selected.as_deref(),
            Some("test.domain.sample.consent.v1")
        );
    }

    #[test]
    fn payload_envelopes_and_subscription_round_trip() {
        let structured_env = PluginDataEnvelope {
            capability_id: "test.domain.sample.v1".to_string(),
            contract_version: CONTRACT_VERSION.to_string(),
            source_id: "source-01".to_string(),
            device_id: "device-01".to_string(),
            event_time: "2026-12-24T09:00:00Z".to_string(),
            received_time: "2026-12-24T09:00:01Z".to_string(),
            data_version: "1".to_string(),
            required_scopes: vec!["sample:read".to_string()],
            payload: PluginPayload::Structured {
                value: json!({"reading": 42.5, "tags": ["a", "b"]}),
                unit: Some("unit_x".to_string()),
            },
        };
        let s_json = serde_json::to_string(&structured_env).unwrap();
        assert!(s_json.contains(r#""type":"structured""#));
        let s_back: PluginDataEnvelope = serde_json::from_str(&s_json).unwrap();
        assert_eq!(s_back, structured_env);

        let resource_env = PluginDataEnvelope {
            capability_id: "test.domain.sample.v1".to_string(),
            contract_version: CONTRACT_VERSION.to_string(),
            source_id: "source-02".to_string(),
            device_id: "device-02".to_string(),
            event_time: "2026-12-24T09:00:02Z".to_string(),
            received_time: "2026-12-24T09:00:03Z".to_string(),
            data_version: "2".to_string(),
            required_scopes: vec!["sample:blob".to_string()],
            payload: PluginPayload::ResourceRef {
                handle: "blob://sample/abc123".to_string(),
                mime_type: "application/octet-stream".to_string(),
                digest_sha256: Some("deadbeef".to_string()),
                size_bytes: Some(1024),
            },
        };
        let r_json = serde_json::to_string(&resource_env).unwrap();
        assert!(r_json.contains(r#""type":"resource_ref""#));
        let r_back: PluginDataEnvelope = serde_json::from_str(&r_json).unwrap();
        assert_eq!(r_back, resource_env);

        let sub = EventSubscription {
            subscription_id: "sub-01".to_string(),
            capability_id: "test.domain.sample.v1".to_string(),
            source_filter: Some("source-01".to_string()),
            required_scopes: vec!["sample:read".to_string()],
        };
        let sub_json = serde_json::to_string(&sub).unwrap();
        let sub_back: EventSubscription = serde_json::from_str(&sub_json).unwrap();
        assert_eq!(sub_back, sub);
    }

    #[test]
    fn deterministic_tie_breaking_by_component_id() {
        let host = base_host();
        let prefs = SelectionPreferences::default();
        let a = base_candidate("test.domain.sample.alpha.v1");
        let b = base_candidate("test.domain.sample.beta.v1");

        let r1 = select_best_component(&[b.clone(), a.clone()], &host, &prefs);
        let r2 = select_best_component(&[a, b], &host, &prefs);
        assert_eq!(r1.selected.as_deref(), Some("test.domain.sample.alpha.v1"));
        assert_eq!(r1.selected, r2.selected);
    }
}
