use serde::{Deserialize, Serialize};
use std::collections::HashMap;

use super::blocks::*;
use super::error::ProtocolError;
use super::types::*;
use crate::semantic::FactSource;

// === OccurrenceType ===

/// Hierarchical occurrence type: "domain.action" (e.g., "kernel.oom_kill").
///
/// Stored as a string for extensibility but has well-known constants.
/// Format: `^[a-z0-9]+(\.[a-z0-9_]+)+$`
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct OccurrenceType(String);

impl OccurrenceType {
    pub fn new(s: impl Into<String>) -> Self {
        Self(s.into())
    }

    /// Domain prefix (before the dot): "kernel" from "kernel.oom_kill"
    pub fn domain(&self) -> &str {
        self.0.split('.').next().unwrap_or("")
    }

    /// Action suffix (after the dot): "oom_kill" from "kernel.oom_kill"
    pub fn action(&self) -> &str {
        self.0.split_once('.').map_or("", |x| x.1)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    fn is_valid(&self) -> bool {
        let word = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
        !self.domain().is_empty()
            && self.domain().bytes().all(word)
            && self
                .action()
                .split('.')
                .all(|part| !part.is_empty() && part.bytes().all(|b| word(b) || b == b'_'))
    }
}

/// Prefix-to-category mapping. Checked in order; first match wins.
/// Specific prefixes before general ones.
const CATEGORY_PREFIXES: &[(&str, OccurrenceCategory)] = &[
    ("kernel.oom", OccurrenceCategory::ResourceExhaustion),
    ("container.oom", OccurrenceCategory::ResourceExhaustion),
    (
        "node.memory_pressure",
        OccurrenceCategory::ResourceExhaustion,
    ),
    ("node.disk_pressure", OccurrenceCategory::ResourceExhaustion),
    ("node.cpu_pressure", OccurrenceCategory::ResourceExhaustion),
    ("pod.restart", OccurrenceCategory::Lifecycle),
    ("pod.scheduled", OccurrenceCategory::Lifecycle),
    ("pod.failed", OccurrenceCategory::Lifecycle),
    ("container.terminated", OccurrenceCategory::Lifecycle),
    ("container.started", OccurrenceCategory::Lifecycle),
    ("network.", OccurrenceCategory::Network),
    ("deployment.", OccurrenceCategory::ConfigChange),
    ("config.", OccurrenceCategory::ConfigChange),
    ("service.", OccurrenceCategory::ServiceDegradation),
    ("scheduling.", OccurrenceCategory::Scaling),
    ("node.not_ready", OccurrenceCategory::Scaling),
    ("hpa.", OccurrenceCategory::Scaling),
    ("security.", OccurrenceCategory::Security),
    ("policy.", OccurrenceCategory::Security),
    // Work, Knowledge, Verification, Trace and SelfObservability have no fixed
    // prefix here: a product maps its own types to them, in its own repository.
];

impl OccurrenceType {
    /// Semantic category for this occurrence type.
    /// Uses prefix matching — new occurrence types from source tools
    /// get categorized automatically if they follow naming conventions.
    /// Returns None for types with no matching prefix.
    pub fn category(&self) -> Option<OccurrenceCategory> {
        let s = self.as_str();
        CATEGORY_PREFIXES
            .iter()
            .find(|(prefix, _)| s.starts_with(prefix))
            .map(|(_, cat)| *cat)
    }
}

// Well-known occurrence types
impl OccurrenceType {
    pub const KERNEL_OOM_KILL: &'static str = "kernel.oom_kill";
    pub const CONTAINER_TERMINATED: &'static str = "container.terminated";
    pub const CONTAINER_OOM_KILLED: &'static str = "container.oom_killed";
    pub const POD_RESTART: &'static str = "pod.restart";
    pub const POD_SCHEDULED: &'static str = "pod.scheduled";
    pub const POD_FAILED: &'static str = "pod.failed";
    pub const DEPLOYMENT_UPDATE: &'static str = "deployment.update";
    pub const DEPLOYMENT_ROLLBACK: &'static str = "deployment.rollback";
    pub const SERVICE_DISRUPTION: &'static str = "service.disruption";
    pub const SERVICE_ERROR: &'static str = "service.error";
    pub const SERVICE_TIMEOUT: &'static str = "service.timeout";
    pub const NETWORK_TIMEOUT: &'static str = "network.timeout";
    pub const NETWORK_LATENCY_SPIKE: &'static str = "network.latency_spike";
    pub const NODE_MEMORY_PRESSURE: &'static str = "node.memory_pressure";
    pub const NODE_DISK_PRESSURE: &'static str = "node.disk_pressure";
    pub const NODE_NOT_READY: &'static str = "node.not_ready";
    pub const CONFIG_CHANGED: &'static str = "config.changed";
    pub const SCHEDULING_FAILED: &'static str = "scheduling.failed";
}

// === Occurrence ===

// Share the field list without exposing the unchecked decoder as a public
// Occurrence::deserialize method. Only the trait implementation calls it.
macro_rules! occurrence_fields {
    ($($fields:tt)*) => {
        /// The event shared by all sources. Build and decode both validate it.
        #[derive(Debug, Clone, Serialize)]
        pub struct Occurrence { $($fields)* }

        #[derive(Deserialize)]
        #[serde(remote = "Occurrence", deny_unknown_fields)]
        struct WireOccurrence { $($fields)* }
    };
}

occurrence_fields! {
    pub id: String,
    /// Producer-supplied event time (RFC 3339). Advisory; causal ordering uses
    /// `received_at` when present.
    pub timestamp: String,
    /// Ingest moment set by the store at append. Authoritative for causal ordering.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub received_at: Option<String>,
    pub source: String,
    /// Typed provenance (which product, which source entity, which sequence),
    /// filled by enrichment, never by the raw producer. The raw producer's
    /// name stays in `source`; this is the fact half's version of it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fact_source: Option<FactSource>,

    #[serde(rename = "type")]
    pub occurrence_type: OccurrenceType,
    pub severity: Severity,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outcome: Option<Outcome>,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub correlation_keys: Vec<String>,
    /// The occurrence that directly caused this one (mechanical causation, a single
    /// parent pointer). Distinct from `correlation_keys`, which group a whole
    /// flow without order.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub causation_id: Option<String>,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<OccurrenceError>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<OccurrenceReasoning>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub history: Option<OccurrenceHistory>,

    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub entity_ids: Vec<String>,

    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub cluster: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
    #[serde(skip_serializing_if = "HashMap::is_empty", default)]
    pub labels: HashMap<String, String>,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub trace_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub span_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_span_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_us: Option<u64>,

    #[serde(default)]
    pub enrichment_state: EnrichmentState,

    /// Domain-specific payload, as JSON. The typed structs in `payloads` are
    /// reference shapes for the infra domain; any domain's data rides here, so
    /// the envelope stays closed and the payload stays open.
    #[serde(
        default,
        deserialize_with = "present_data",
        skip_serializing_if = "Option::is_none"
    )]
    pub data: Option<serde_json::Value>,
    /// The schema this payload satisfies, so a consumer can validate `data`
    /// without sharing the producer's domain logic.
    pub schema_id: String,
    pub schema_version: String,
}

// Only an absent field means None. JSON null is a payload in its own right.
fn present_data<'de, D: serde::Deserializer<'de>>(
    decoder: D,
) -> Result<Option<serde_json::Value>, D::Error> {
    serde_json::Value::deserialize(decoder).map(Some)
}

impl<'de> Deserialize<'de> for Occurrence {
    fn deserialize<D: serde::Deserializer<'de>>(decoder: D) -> Result<Self, D::Error> {
        WireOccurrence::deserialize(decoder)?
            .build()
            .map_err(serde::de::Error::custom)
    }
}

// === Builder ===

impl Occurrence {
    /// Create an Occurrence. The producer must then supply the id and the
    /// timestamp; severity defaults to Info.
    pub fn new(source: impl Into<String>, occurrence_type: impl Into<String>) -> Self {
        Self {
            id: String::new(),
            timestamp: String::new(),
            received_at: None,
            source: source.into(),
            fact_source: None,
            occurrence_type: OccurrenceType::new(occurrence_type),
            severity: Severity::Info,
            outcome: None,
            correlation_keys: Vec::new(),
            causation_id: None,
            error: None,
            reasoning: None,
            history: None,
            entity_ids: Vec::new(),
            cluster: String::new(),
            namespace: None,
            labels: HashMap::new(),
            trace_id: None,
            span_id: None,
            parent_span_id: None,
            duration_us: None,
            enrichment_state: EnrichmentState::Raw,
            data: None,
            schema_id: String::new(),
            schema_version: String::new(),
        }
    }

    /// Name the occurrence (the producer's own unique id).
    pub fn with_id(mut self, id: impl Into<String>) -> Self {
        self.id = id.into();
        self
    }

    /// Set the event time, RFC 3339.
    pub fn with_timestamp(mut self, timestamp: impl Into<String>) -> Self {
        self.timestamp = timestamp.into();
        self
    }

    pub fn severity(mut self, s: Severity) -> Self {
        self.severity = s;
        self
    }
    pub fn outcome(mut self, o: Outcome) -> Self {
        self.outcome = Some(o);
        self
    }
    pub fn in_cluster(mut self, c: impl Into<String>) -> Self {
        self.cluster = c.into();
        self
    }
    pub fn in_namespace(mut self, ns: impl Into<String>) -> Self {
        self.namespace = Some(ns.into());
        self
    }
    pub fn with_entities(mut self, ids: Vec<String>) -> Self {
        self.entity_ids = ids;
        self
    }
    /// Mark this occurrence as observed at `received_at`.
    pub fn with_received_at(mut self, received_at: impl Into<String>) -> Self {
        self.received_at = Some(received_at.into());
        self
    }
    pub fn with_error(mut self, e: OccurrenceError) -> Self {
        self.error = Some(e);
        self
    }
    pub fn with_reasoning(mut self, r: OccurrenceReasoning) -> Self {
        self.reasoning = Some(r);
        self
    }
    pub fn with_history(mut self, h: OccurrenceHistory) -> Self {
        self.history = Some(h);
        self
    }
    pub fn with_tracing(mut self, trace: String, span: String, parent: Option<String>) -> Self {
        self.trace_id = Some(trace);
        self.span_id = Some(span);
        self.parent_span_id = parent;
        self
    }

    /// Name the parent occurrence that directly caused this one.
    pub fn with_causation(mut self, causation_id: impl Into<String>) -> Self {
        self.causation_id = Some(causation_id.into());
        self
    }

    /// Add a correlation key, naming the stack this occurrence belongs to.
    /// By convention the operation id rides here, so every occurrence in one
    /// loop shares the same key and the stack can be rebuilt.
    pub fn with_correlation_key(mut self, key: impl Into<String>) -> Self {
        self.correlation_keys.push(key.into());
        self
    }

    /// Bind the payload to its schema, so a consumer can validate `data`.
    pub fn with_schema(
        mut self,
        schema_id: impl Into<String>,
        schema_version: impl Into<String>,
    ) -> Self {
        self.schema_id = schema_id.into();
        self.schema_version = schema_version.into();
        self
    }

    /// Attach the domain-specific payload.
    pub fn with_data(mut self, data: serde_json::Value) -> Self {
        self.data = Some(data);
        self
    }

    /// Bind the typed provenance, as enrichment resolves it.
    pub fn with_fact_source(mut self, fact_source: FactSource) -> Self {
        self.fact_source = Some(fact_source);
        self
    }

    /// Validate all invariants and return the Occurrence.
    pub fn build(self) -> Result<Self, ProtocolError> {
        self.validate()?;
        Ok(self)
    }
}

// === Validation ===

impl Occurrence {
    pub fn validate(&self) -> Result<(), ProtocolError> {
        if self.id.trim().is_empty() {
            return Err(ProtocolError::InvalidOccurrence("id is required".into()));
        }
        if super::time::rfc3339(&self.timestamp).is_none() {
            return Err(ProtocolError::InvalidOccurrence(
                "timestamp must be an RFC 3339 date-time".into(),
            ));
        }
        if self
            .received_at
            .as_deref()
            .is_some_and(|time| super::time::rfc3339(time).is_none())
        {
            return Err(ProtocolError::InvalidOccurrence(
                "received_at must be an RFC 3339 date-time".into(),
            ));
        }
        if self.source.trim().is_empty() {
            return Err(ProtocolError::InvalidOccurrence(
                "source is required".into(),
            ));
        }
        if self.occurrence_type.as_str().trim().is_empty() {
            return Err(ProtocolError::InvalidOccurrence("type is required".into()));
        }
        if !self.occurrence_type.is_valid() {
            return Err(ProtocolError::InvalidOccurrence(
                "type must have the form domain.action".into(),
            ));
        }
        if self.schema_id.trim().is_empty() {
            return Err(ProtocolError::InvalidOccurrence(
                "schema_id is required".into(),
            ));
        }
        if self.schema_version.trim().is_empty() {
            return Err(ProtocolError::InvalidOccurrence(
                "schema_version is required".into(),
            ));
        }
        if let Some(source) = &self.fact_source {
            if self.enrichment_state == EnrichmentState::Raw {
                return Err(ProtocolError::InvalidOccurrence(
                    "fact_source requires entity resolution".into(),
                ));
            }
            source
                .validate()
                .map_err(|error| ProtocolError::InvalidOccurrence(error.to_string()))?;
        }
        let error_analysis = self.error.as_ref().is_some_and(|error| {
            error.why_it_matters.is_some()
                || !error.possible_causes.is_empty()
                || error.suggested_fix.is_some()
        });
        if (self.reasoning.is_some() || error_analysis)
            && self.enrichment_state < EnrichmentState::CausalityScored
        {
            return Err(ProtocolError::InvalidOccurrence(
                "reasoning and error analysis require causality_scored or later".into(),
            ));
        }

        // Max length guards — prevent oversized fields from consuming
        // unbounded memory in stores and indexes.
        const MAX_SHORT: usize = 256;
        const MAX_LABEL: usize = 1000;
        const MAX_LABELS: usize = 100;
        const MAX_ENTITY_IDS: usize = 100;

        if self.source.len() > MAX_SHORT {
            return Err(ProtocolError::InvalidOccurrence(format!(
                "source exceeds {MAX_SHORT} bytes"
            )));
        }
        if self.occurrence_type.as_str().len() > MAX_SHORT {
            return Err(ProtocolError::InvalidOccurrence(format!(
                "occurrence_type exceeds {MAX_SHORT} bytes"
            )));
        }
        if self.cluster.len() > MAX_SHORT {
            return Err(ProtocolError::InvalidOccurrence(format!(
                "cluster exceeds {MAX_SHORT} bytes"
            )));
        }
        if let Some(ref ns) = self.namespace {
            if ns.len() > MAX_SHORT {
                return Err(ProtocolError::InvalidOccurrence(format!(
                    "namespace exceeds {MAX_SHORT} bytes"
                )));
            }
        }
        if self.labels.len() > MAX_LABELS {
            return Err(ProtocolError::InvalidOccurrence(format!(
                "labels count {} exceeds {MAX_LABELS}",
                self.labels.len()
            )));
        }
        for (k, v) in &self.labels {
            if k.len() > MAX_LABEL {
                return Err(ProtocolError::InvalidOccurrence(format!(
                    "label key exceeds {MAX_LABEL} bytes"
                )));
            }
            if v.len() > MAX_LABEL {
                return Err(ProtocolError::InvalidOccurrence(format!(
                    "label value exceeds {MAX_LABEL} bytes"
                )));
            }
        }
        if self.entity_ids.len() > MAX_ENTITY_IDS {
            return Err(ProtocolError::InvalidOccurrence(format!(
                "entity_ids count {} exceeds {MAX_ENTITY_IDS}",
                self.entity_ids.len()
            )));
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::semantic::Product;

    const TEST_ID: &str = "01ARZ3NDEKTSV4RRFFQ69G5FAV";
    const TEST_TIME: &str = "2024-01-01T00:00:00Z";

    // --- OccurrenceType ---

    #[test]
    fn occurrence_type_domain_and_action() {
        let t = OccurrenceType::new("kernel.oom_kill");
        assert_eq!(t.domain(), "kernel");
        assert_eq!(t.action(), "oom_kill");
        assert_eq!(t.as_str(), "kernel.oom_kill");
    }

    #[test]
    fn occurrence_type_no_dot() {
        let t = OccurrenceType::new("nodot");
        assert_eq!(t.domain(), "nodot");
        assert_eq!(t.action(), "");
    }

    #[test]
    fn occurrence_type_nested_dots() {
        let t = OccurrenceType::new("network.latency.spike.detected");
        assert_eq!(t.domain(), "network");
        assert_eq!(t.action(), "latency.spike.detected");
    }

    #[test]
    fn occurrence_type_well_known_constants() {
        assert_eq!(OccurrenceType::KERNEL_OOM_KILL, "kernel.oom_kill");
        assert_eq!(OccurrenceType::CONTAINER_TERMINATED, "container.terminated");
        assert_eq!(OccurrenceType::POD_RESTART, "pod.restart");
        assert_eq!(OccurrenceType::SERVICE_DISRUPTION, "service.disruption");
        assert_eq!(OccurrenceType::SCHEDULING_FAILED, "scheduling.failed");
    }

    #[test]
    fn occurrence_type_serde_transparent() {
        let t = OccurrenceType::new("kernel.oom_kill");
        let json = serde_json::to_string(&t).unwrap();
        assert_eq!(json, "\"kernel.oom_kill\"");
        let back: OccurrenceType = serde_json::from_str(&json).unwrap();
        assert_eq!(back, t);
    }

    // --- OccurrenceCategory prefix matching ---

    #[test]
    fn category_resource_exhaustion() {
        assert_eq!(
            OccurrenceType::new("kernel.oom_kill").category(),
            Some(OccurrenceCategory::ResourceExhaustion)
        );
        assert_eq!(
            OccurrenceType::new("container.oom_killed").category(),
            Some(OccurrenceCategory::ResourceExhaustion)
        );
        assert_eq!(
            OccurrenceType::new("node.memory_pressure").category(),
            Some(OccurrenceCategory::ResourceExhaustion)
        );
        assert_eq!(
            OccurrenceType::new("node.disk_pressure").category(),
            Some(OccurrenceCategory::ResourceExhaustion)
        );
    }

    #[test]
    fn category_lifecycle() {
        assert_eq!(
            OccurrenceType::new("pod.restart").category(),
            Some(OccurrenceCategory::Lifecycle)
        );
        assert_eq!(
            OccurrenceType::new("container.terminated").category(),
            Some(OccurrenceCategory::Lifecycle)
        );
        assert_eq!(
            OccurrenceType::new("container.started").category(),
            Some(OccurrenceCategory::Lifecycle)
        );
    }

    #[test]
    fn category_network() {
        assert_eq!(
            OccurrenceType::new("network.timeout").category(),
            Some(OccurrenceCategory::Network)
        );
        assert_eq!(
            OccurrenceType::new("network.latency_spike").category(),
            Some(OccurrenceCategory::Network)
        );
    }

    #[test]
    fn category_config_change() {
        assert_eq!(
            OccurrenceType::new("deployment.update").category(),
            Some(OccurrenceCategory::ConfigChange)
        );
        assert_eq!(
            OccurrenceType::new("config.changed").category(),
            Some(OccurrenceCategory::ConfigChange)
        );
    }

    #[test]
    fn category_service_degradation() {
        assert_eq!(
            OccurrenceType::new("service.disruption").category(),
            Some(OccurrenceCategory::ServiceDegradation)
        );
        assert_eq!(
            OccurrenceType::new("service.error").category(),
            Some(OccurrenceCategory::ServiceDegradation)
        );
    }

    #[test]
    fn category_scaling() {
        assert_eq!(
            OccurrenceType::new("scheduling.failed").category(),
            Some(OccurrenceCategory::Scaling)
        );
        assert_eq!(
            OccurrenceType::new("node.not_ready").category(),
            Some(OccurrenceCategory::Scaling)
        );
        assert_eq!(
            OccurrenceType::new("hpa.scale_up").category(),
            Some(OccurrenceCategory::Scaling)
        );
    }

    #[test]
    fn category_security() {
        assert_eq!(
            OccurrenceType::new("security.policy_violation").category(),
            Some(OccurrenceCategory::Security)
        );
        assert_eq!(
            OccurrenceType::new("policy.denied").category(),
            Some(OccurrenceCategory::Security)
        );
    }

    #[test]
    fn category_unknown_returns_none() {
        assert_eq!(OccurrenceType::new("database.deadlock").category(), None);
        assert_eq!(OccurrenceType::new("custom.event").category(), None);
        assert_eq!(OccurrenceType::new("nodot").category(), None);
    }

    #[test]
    fn category_prefix_specificity() {
        assert_eq!(
            OccurrenceType::new("node.memory_pressure").category(),
            Some(OccurrenceCategory::ResourceExhaustion)
        );
    }

    // --- Occurrence Builder ---

    #[test]
    fn builder_happy_path() {
        let occ = Occurrence::new("producer", OccurrenceType::KERNEL_OOM_KILL)
            .severity(Severity::Critical)
            .in_cluster("prod-us-east")
            .in_namespace("default")
            .with_id(TEST_ID)
            .with_timestamp(TEST_TIME)
            .with_schema("test", "1")
            .build();
        assert!(occ.is_ok());
        let occ = occ.unwrap();
        assert_eq!(occ.source, "producer");
        assert_eq!(occ.occurrence_type.as_str(), "kernel.oom_kill");
        assert_eq!(occ.severity, Severity::Critical);
        assert_eq!(occ.cluster, "prod-us-east");
        assert_eq!(occ.namespace, Some("default".to_string()));
        assert_eq!(occ.enrichment_state, EnrichmentState::Raw);
        assert_eq!(occ.received_at, None);
    }

    #[test]
    fn with_received_at_sets_ingest_time() {
        let received_at = "2024-01-02T00:00:00Z";
        let occ = Occurrence::new("producer", OccurrenceType::KERNEL_OOM_KILL)
            .in_cluster("prod")
            .with_received_at(received_at);
        assert_eq!(occ.received_at, Some(received_at.to_string()));
    }

    #[test]
    fn wire_allows_missing_cluster_and_received_at() {
        let json = r#"{
            "id": "01ARZ3NDEKTSV4RRFFQ69G5FAV",
            "timestamp": "2024-01-01T00:00:00Z",
            "source": "producer",
            "type": "kernel.oom_kill",
            "severity": "critical",
            "schema_id": "test",
            "schema_version": "1"
        }"#;
        let occ: Occurrence = serde_json::from_str(json).unwrap();
        assert_eq!(occ.received_at, None);
        assert!(occ.cluster.is_empty());
    }

    fn raw_event() -> Occurrence {
        Occurrence::new("producer", "work.started")
            .with_id(TEST_ID)
            .with_timestamp(TEST_TIME)
            .with_schema("test", "1")
    }

    #[test]
    fn wire_rejects_misspelled_evidence_but_preserves_custom_data() {
        let payload = serde_json::json!({"causation_Id":"custom", "fact_sorce":1});
        let wire = serde_json::to_value(raw_event().with_data(payload.clone())).unwrap();
        let decoded: Occurrence = serde_json::from_value(wire.clone()).unwrap();
        assert_eq!(decoded.data, Some(payload));
        for field in ["causation_Id", "fact_sorce"] {
            let mut bad = wire.clone();
            bad[field] = "parent".into();
            assert!(
                serde_json::from_value::<Occurrence>(bad).is_err(),
                "{field}"
            );
        }
    }

    #[test]
    fn nested_evidence_cannot_be_silently_discarded() {
        let mut wire = serde_json::to_value(raw_event()).unwrap();
        wire["history"] = serde_json::json!({"steps":[{"description":"started","timestmp":"x"}]});
        assert!(serde_json::from_value::<Occurrence>(wire).is_err());
    }

    #[test]
    fn event_times_require_a_calendar_date_time_and_offset() {
        for valid in [
            "2024-02-29T23:59:59.0001+01:30",
            "2000-02-29t00:00:00z",
            "1990-12-31T15:59:60-08:00",
        ] {
            raw_event().with_timestamp(valid).build().unwrap();
        }
        for invalid in [
            "yesterday",
            "2024-01-01",
            "1900-02-29T12:00:00Z",
            "2024-04-31T10:00:00Z",
            "2024-01-01T24:00:00Z",
            "2024-01-01T00:00:00",
            "2024-01-01T00:00:00.Z",
            "2024-01-01T00:00:00+00:60",
            "2024-01-01T00:00:60Z",
            "2024-01-01T00:00:00Zextra",
        ] {
            let event = raw_event().with_timestamp(invalid);
            let bytes = serde_json::to_vec(&event).unwrap();
            assert!(event.build().is_err(), "{invalid}");
            assert!(serde_json::from_slice::<Occurrence>(&bytes).is_err());
            assert!(raw_event().with_received_at(invalid).build().is_err());
        }
    }

    #[test]
    fn event_type_requires_domain_and_action() {
        for name in [
            "work",
            ".start",
            "work.",
            "work..start",
            "Work.start",
            "w.bad name",
        ] {
            let mut event = raw_event();
            event.occurrence_type = OccurrenceType::new(name);
            assert!(event.build().is_err(), "{name}");
        }
        let mut event = raw_event();
        event.occurrence_type = OccurrenceType::new("other2.run.step_1");
        event.build().unwrap();
    }

    #[test]
    fn data_null_is_not_absence_and_digest_survives_transport() {
        for event in [raw_event().with_data(serde_json::Value::Null), raw_event()] {
            let event = event.build().unwrap();
            let json = serde_json::to_vec(&event).unwrap();
            let back: Occurrence = serde_json::from_slice(&json).unwrap();
            assert_eq!(
                crate::digest::jcs::sha256_from_slice(&json).unwrap(),
                crate::digest::jcs::sha256_from_slice(&serde_json::to_vec(&back).unwrap()).unwrap()
            );
            assert_eq!(event.data, back.data);
        }
    }

    #[test]
    fn direct_deserialize_also_checks_the_event() {
        let json = serde_json::to_value(raw_event().with_schema(" ", "1")).unwrap();
        assert!(Occurrence::deserialize(json).is_err());
    }

    #[test]
    fn wire_requires_valid_schema_fields() {
        for key in ["schema_id", "schema_version"] {
            let mut json = serde_json::to_value(raw_event()).unwrap();
            json.as_object_mut().unwrap().remove(key);
            assert!(serde_json::from_value::<Occurrence>(json.clone()).is_err());
            json[key] = " ".into();
            assert!(serde_json::from_value::<Occurrence>(json).is_err());
        }
    }

    #[test]
    fn raw_events_reject_analysis_in_error_blocks() {
        for error in [
            OccurrenceError {
                possible_causes: vec!["timeout".into()],
                ..Default::default()
            },
            OccurrenceError {
                why_it_matters: Some("impact".into()),
                ..Default::default()
            },
            OccurrenceError {
                suggested_fix: Some("retry".into()),
                ..Default::default()
            },
        ] {
            let event = raw_event().with_error(error);
            let json = serde_json::to_vec(&event).unwrap();
            assert!(event.build().is_err());
            assert!(serde_json::from_slice::<Occurrence>(&json).is_err());
        }
    }

    #[test]
    fn builder_empty_source_fails() {
        let result = Occurrence::new("", OccurrenceType::POD_RESTART)
            .in_cluster("prod")
            .with_id(TEST_ID)
            .with_timestamp(TEST_TIME)
            .with_schema("test", "1")
            .build();
        assert!(result.is_err());
        assert!(result
            .unwrap_err()
            .to_string()
            .contains("source is required"));
    }

    #[test]
    fn builder_whitespace_source_fails() {
        let result = Occurrence::new("  ", OccurrenceType::POD_RESTART)
            .in_cluster("prod")
            .with_id(TEST_ID)
            .with_timestamp(TEST_TIME)
            .with_schema("test", "1")
            .build();
        assert!(result.is_err());
    }

    #[test]
    fn builder_empty_type_fails() {
        let result = Occurrence::new("producer", "")
            .in_cluster("prod")
            .with_id(TEST_ID)
            .with_timestamp(TEST_TIME)
            .with_schema("test", "1")
            .build();
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("type is required"));
    }

    #[test]
    fn builder_without_cluster_succeeds() {
        // cluster is now optional: a work occurrence on a laptop has no cluster.
        let occ = Occurrence::new("producer", OccurrenceType::POD_RESTART)
            .with_id(TEST_ID)
            .with_timestamp(TEST_TIME)
            .with_schema("test", "1")
            .build()
            .unwrap();
        assert_eq!(occ.cluster, "");
    }

    #[test]
    fn builder_empty_schema_fails() {
        let result = Occurrence::new("producer", OccurrenceType::POD_RESTART)
            .in_cluster("prod")
            .with_id(TEST_ID)
            .with_timestamp(TEST_TIME)
            .build();
        assert!(result.is_err());
        assert!(result
            .unwrap_err()
            .to_string()
            .contains("schema_id is required"));
    }

    #[test]
    fn builder_with_outcome() {
        let occ = Occurrence::new("producer", OccurrenceType::POD_RESTART)
            .in_cluster("prod")
            .outcome(Outcome::Failure)
            .with_id(TEST_ID)
            .with_timestamp(TEST_TIME)
            .with_schema("test", "1")
            .build()
            .unwrap();
        assert_eq!(occ.outcome, Some(Outcome::Failure));
    }

    #[test]
    fn builder_with_entities() {
        let occ = Occurrence::new("producer", OccurrenceType::POD_RESTART)
            .in_cluster("prod")
            .with_entities(vec!["pod-1".into(), "node-1".into()])
            .with_id(TEST_ID)
            .with_timestamp(TEST_TIME)
            .with_schema("test", "1")
            .build()
            .unwrap();
        assert_eq!(occ.entity_ids.len(), 2);
    }

    #[test]
    fn builder_with_tracing() {
        let occ = Occurrence::new("otel", "service.error")
            .in_cluster("prod")
            .with_tracing(
                "trace-123".into(),
                "span-456".into(),
                Some("span-000".into()),
            )
            .with_id(TEST_ID)
            .with_timestamp(TEST_TIME)
            .with_schema("test", "1")
            .build()
            .unwrap();
        assert_eq!(occ.trace_id, Some("trace-123".to_string()));
        assert_eq!(occ.span_id, Some("span-456".to_string()));
        assert_eq!(occ.parent_span_id, Some("span-000".to_string()));
    }

    // --- FALSE Protocol Blocks ---

    #[test]
    fn occurrence_with_error_block() {
        let mut occ = Occurrence::new("producer", OccurrenceType::KERNEL_OOM_KILL)
            .in_cluster("prod")
            .with_error(OccurrenceError {
                code: "OOM_KILL".into(),
                what_failed: "Container memory allocation".into(),
                why_it_matters: Some("Pod will restart, potential cascade".into()),
                possible_causes: vec!["Memory leak".into(), "Undersized limits".into()],
                ..Default::default()
            })
            .with_id(TEST_ID)
            .with_timestamp(TEST_TIME)
            .with_schema("test", "1");
        occ.enrichment_state = EnrichmentState::CausalityScored;
        let occ = occ.build().unwrap();
        let err = occ.error.unwrap();
        assert_eq!(err.code, "OOM_KILL");
        assert_eq!(err.possible_causes.len(), 2);
    }

    #[test]
    fn occurrence_with_reasoning_block() {
        let mut occ = Occurrence::new("producer", "service.disruption")
            .in_cluster("prod")
            .with_id(TEST_ID)
            .with_timestamp(TEST_TIME)
            .with_reasoning(OccurrenceReasoning {
                summary: "OOM kill caused pod restart".into(),
                explanation: Some("Memory pressure triggered kernel OOM killer".into()),
                confidence_bps: 8700.try_into().unwrap(),
                steps: vec!["Detected OOM".into(), "Linked to pod restart".into()],
                root_cause: Some(CauseRef {
                    occurrence_id: "01ARZ3NDEKTSV4RRFFQ69G5FAV".into(),
                    cause_type: "kernel.oom_kill".into(),
                    summary: Some("OOM kill on node-1".into()),
                    confidence_bps: Some(9200.try_into().unwrap()),
                }),
                causal_chain: Vec::new(),
                patterns_matched: vec![PatternMatch {
                    pattern_id: "p-oom-restart".into(),
                    name: "OOM Kill → Pod Restart".into(),
                    confidence_bps: 9400.try_into().unwrap(),
                }],
                alternative_explanations: Vec::new(),
            })
            .with_schema("test", "1");
        occ.enrichment_state = EnrichmentState::FullyEnriched;
        let occ = occ.build().unwrap();
        let r = occ.reasoning.unwrap();
        assert_eq!(u16::from(r.confidence_bps), 8700);
        assert!(r.root_cause.is_some());
        assert_eq!(r.patterns_matched.len(), 1);
    }

    #[test]
    fn reasoning_requires_enrichment_past_causality() {
        // The facts-only law: a Raw occurrence may carry facts, never reasoning.
        let occ = Occurrence::new("producer", "service.disruption")
            .in_cluster("prod")
            .with_id(TEST_ID)
            .with_timestamp(TEST_TIME)
            .with_schema("test", "1")
            .with_reasoning(OccurrenceReasoning {
                summary: "OOM kill caused pod restart".into(),
                explanation: None,
                confidence_bps: 8700.try_into().unwrap(),
                steps: Vec::new(),
                root_cause: None,
                causal_chain: Vec::new(),
                patterns_matched: Vec::new(),
                alternative_explanations: Vec::new(),
            });
        assert!(occ.clone().build().is_err());
        // Once enriched past causality, reasoning is downstream's to write.
        let mut enriched = occ;
        enriched.enrichment_state = EnrichmentState::FullyEnriched;
        assert!(enriched.build().is_ok());
    }

    #[test]
    fn entity_resolution_rechecks_the_provenance_reference() {
        let mut entity = crate::EntityRef::new("example", "record", "01").unwrap();
        entity.namespace.clear();
        let mut event = raw_event().with_fact_source(FactSource {
            product: Product::new("example").unwrap(),
            source_entity: Some(entity),
            event_sequence: None,
        });
        event.enrichment_state = EnrichmentState::EntityResolved;
        assert!(event.build().is_err());
    }

    #[test]
    fn occurrence_with_fact_source_roundtrip() {
        let mut occ = Occurrence::new("producer", OccurrenceType::POD_RESTART)
            .with_id(TEST_ID)
            .with_timestamp(TEST_TIME)
            .with_schema("dev.example.event", "1")
            .with_fact_source(FactSource {
                product: Product::new("example").unwrap(),
                source_entity: None,
                event_sequence: Some(7),
            });
        assert!(occ.clone().build().is_err());
        assert!(serde_json::from_value::<Occurrence>(serde_json::to_value(&occ).unwrap()).is_err());
        occ.enrichment_state = EnrichmentState::EntityResolved;
        let occ = occ.build().unwrap();
        let json = serde_json::to_string(&occ).unwrap();
        let back: Occurrence = serde_json::from_str(&json).unwrap();
        let fs = back.fact_source.unwrap();
        assert_eq!(fs.product.as_str(), "example");
        assert_eq!(fs.event_sequence, Some(7));
    }

    #[test]
    fn occurrence_with_history_block() {
        let occ = Occurrence::new("producer", "deployment.update")
            .in_cluster("prod")
            .with_history(OccurrenceHistory {
                steps: vec![
                    HistoryStep {
                        description: "Image pulled".into(),
                        timestamp: Some("2024-01-01T00:00:00Z".into()),
                        duration_ms: Some(1200),
                        status: Some("success".into()),
                    },
                    HistoryStep {
                        description: "Container started".into(),
                        timestamp: None,
                        duration_ms: None,
                        status: Some("success".into()),
                    },
                ],
                duration_ms: Some(3400),
            })
            .with_id(TEST_ID)
            .with_timestamp(TEST_TIME)
            .with_schema("test", "1")
            .build()
            .unwrap();
        let h = occ.history.unwrap();
        assert_eq!(h.steps.len(), 2);
        assert_eq!(h.duration_ms, Some(3400));
    }

    // --- Serde ---

    #[test]
    fn occurrence_serde_skips_none_fields() {
        let occ = Occurrence::new("producer", OccurrenceType::POD_RESTART)
            .in_cluster("prod")
            .with_id(TEST_ID)
            .with_timestamp(TEST_TIME)
            .with_schema("test", "1")
            .build()
            .unwrap();
        let json = serde_json::to_string(&occ).unwrap();
        assert!(!json.contains("\"outcome\""));
        assert!(!json.contains("\"error\""));
        assert!(!json.contains("\"reasoning\""));
        assert!(!json.contains("\"history\""));
        assert!(!json.contains("\"namespace\""));
        assert!(!json.contains("\"trace_id\""));
        assert!(!json.contains("\"data\""));
        assert!(!json.contains("\"causation_id\""));
    }

    #[test]
    fn occurrence_serde_roundtrip() {
        let occ = Occurrence::new("producer", OccurrenceType::KERNEL_OOM_KILL)
            .severity(Severity::Critical)
            .in_cluster("prod")
            .in_namespace("kube-system")
            .outcome(Outcome::Failure)
            .with_entities(vec!["pod-1".into()])
            .with_id(TEST_ID)
            .with_timestamp(TEST_TIME)
            .with_schema("test", "1")
            .build()
            .unwrap();
        let json = serde_json::to_string(&occ).unwrap();
        let back: Occurrence = serde_json::from_str(&json).unwrap();
        assert_eq!(back.source, occ.source);
        assert_eq!(back.occurrence_type, occ.occurrence_type);
        assert_eq!(back.severity, occ.severity);
        assert_eq!(back.cluster, occ.cluster);
        assert_eq!(back.namespace, occ.namespace);
        assert_eq!(back.outcome, occ.outcome);
        assert_eq!(back.entity_ids, occ.entity_ids);
    }

    #[test]
    fn occurrence_type_field_renamed() {
        let occ = Occurrence::new("producer", "pod.restart")
            .in_cluster("prod")
            .with_id(TEST_ID)
            .with_timestamp(TEST_TIME)
            .with_schema("test", "1")
            .build()
            .unwrap();
        let json = serde_json::to_string(&occ).unwrap();
        assert!(json.contains("\"type\":\"pod.restart\""));
    }

    // --- Generic payload ---

    #[test]
    fn occurrence_with_generic_data_roundtrip() {
        let occ = Occurrence::new("producer", OccurrenceType::KERNEL_OOM_KILL)
            .severity(Severity::Critical)
            .in_cluster("prod")
            .with_id(TEST_ID)
            .with_timestamp(TEST_TIME)
            .with_schema("dev.falsesystems.kernel_oom", "1")
            .with_data(serde_json::json!({
                "event_type": "oom_kill",
                "command": "java",
                "oom_victim_comm": "java"
            }))
            .build()
            .unwrap();

        let json = serde_json::to_string(&occ).unwrap();
        let back: Occurrence = serde_json::from_str(&json).unwrap();

        assert_eq!(back.source, "producer");
        assert_eq!(
            back.occurrence_type.as_str(),
            OccurrenceType::KERNEL_OOM_KILL
        );
        assert_eq!(back.schema_id, "dev.falsesystems.kernel_oom");
        assert_eq!(back.schema_version, "1");
        let data = back.data.unwrap();
        assert_eq!(data["event_type"], "oom_kill");
        assert_eq!(data["command"], "java");
        assert_eq!(data["oom_victim_comm"], "java");
    }
}
