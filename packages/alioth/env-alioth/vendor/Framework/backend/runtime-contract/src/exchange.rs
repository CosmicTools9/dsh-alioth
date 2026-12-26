//! Provider-neutral exchange packages and their deterministic data contracts.
//!
//! Single source for the `exchange-ontology` capability: three package kinds
//! (`ModelSnapshot`, `ExternalPackage`, `BoundPackage`), one lifecycle aggregate
//! (`ExchangeAct`), shared vocabulary, closed record profiles, validation
//! invariants and deterministic JSON encoding.
//!
//! Pure data only: no DB, HTTP, LLM, provider or namespace access. The crate
//! never writes business facts and MUST NOT be used as a code-generation input;
//! `ModuleSpec` remains the only generator model.
//!
//! [`GraphProjection`] is a read-only, request-scoped wire contract: it composes
//! existing facts, owns none, is never persisted and never feeds a generator.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Current exchange structure version.
///
/// `1.1.0` adds `ExchangeAct`; the three package shapes are unchanged from `1.0.0`.
pub const CONTRACT_VERSION: &str = "1.1.0";

/// Contract versions this crate can validate.
///
/// Packages remain readable at `1.0.0`; `ExchangeAct` requires [`CONTRACT_VERSION`]
/// because `1.0.0` did not define it.
pub const SUPPORTED_CONTRACT_VERSIONS: &[&str] = &["1.0.0", "1.1.0"];

/// Lowercase hex SHA-256 of the given bytes.
///
/// Exchange producers use this for `content_hash` (knowledge body) and
/// `RawRef::sha256` (inline payload / original asset).
pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// Identifies the implementation that produced an exchange package.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Producer {
    /// Stable producer name.
    pub name: String,
    /// Producer implementation version, independent of contract and model versions.
    pub version: String,
}

/// Direction of an external provider representation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ExternalPhase {
    /// An inbound observation decoded by an adapter or extractor.
    Observed,
    /// An outbound provider representation projected from a bound package.
    Projected,
}

/// Stable validation error codes shared by Rust and TypeScript consumers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ValidationCode {
    /// A required version, identity, or producer field is empty.
    MissingField,
    /// The package contract version is not supported.
    InvalidContractVersion,
    /// A version field is empty or otherwise unusable.
    InvalidVersion,
    /// The package phase contradicts its records or model version.
    InvalidPhase,
    /// Two records share a stable external record key.
    DuplicateRecordKey,
    /// Two records share a stable idempotency key.
    DuplicateIdempotencyKey,
    /// Two definitions (concept, field, relation, semantic, dimension) collide.
    DuplicateDefinition,
    /// A hash is not a lowercase hex SHA-256 value.
    InvalidHash,
    /// A declared hash does not match the inline content it covers.
    HashMismatch,
    /// A typed value is not valid for its declared tag.
    InvalidValue,
    /// A coordinate axis is present but empty.
    InvalidCoordinates,
    /// A confidence value is outside `[0, 1]` or not finite.
    InvalidConfidence,
    /// A revision anchor is not an external `RevisionRef` for this code.
    InvalidRevisionAnchor,
    /// A complete binding is missing model evidence.
    MissingEvidence,
    /// A complete binding carries blocking gaps.
    BlockingGap,
    /// A binding status contradicts its gaps or evidence.
    BindingStatusMismatch,
    /// An inheritance parent does not name a concept in the snapshot.
    UnknownParent,
    /// A concept inheritance chain is cyclic.
    CyclicInheritance,
}

/// Severity of one validation issue.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ValidationSeverity {
    /// The issue prevents acceptance of the package.
    Error,
    /// The issue describes partial success without invalidating other records.
    Warning,
}

/// One stable, human-readable validation finding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ValidationIssue {
    /// Stable machine-readable code.
    pub code: ValidationCode,
    /// Error or warning severity.
    pub severity: ValidationSeverity,
    /// Related external record key, when the issue is record-scoped.
    pub record_key: Option<String>,
    /// Related JSON field path, when available.
    pub field_path: Option<String>,
    /// Human-readable explanation.
    pub message: String,
}

/// Validation result suitable for record- and batch-level reporting.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ValidationReport {
    /// Individual findings in deterministic insertion order.
    pub issues: Vec<ValidationIssue>,
}

impl ValidationReport {
    /// True when no finding exists.
    pub fn is_empty(&self) -> bool {
        self.issues.is_empty()
    }

    /// True when at least one finding has error severity.
    pub fn has_errors(&self) -> bool {
        self.issues
            .iter()
            .any(|issue| issue.severity == ValidationSeverity::Error)
    }
}

/// Failure to validate or deterministically encode an exchange package.
#[derive(Debug)]
pub enum ExchangeError {
    /// The package violates a contract invariant.
    Validation(ValidationReport),
    /// JSON serialization failed.
    Serialization(String),
}

impl fmt::Display for ExchangeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Validation(report) => write!(formatter, "exchange validation failed: {report:?}"),
            Self::Serialization(message) => formatter.write_str(message),
        }
    }
}

impl std::error::Error for ExchangeError {}

// ---------------------------------------------------------------------------
// Shared vocabulary
// ---------------------------------------------------------------------------

/// A model collection, optionally narrowed to one field.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ModelRef {
    /// Model collection (table) name.
    pub collection: String,
    /// Model field name when the reference targets a field.
    pub field: Option<String>,
}

/// The three Alioth business coordinates. Unresolved axes stay `None`.
///
/// `scene` / `factor` values MUST be verified by the resolver under the trusted
/// consumer namespace and the target `model_version`; this contract never
/// treats them as global codes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Coordinates {
    /// Scene coordinate, when resolved.
    pub scene: Option<String>,
    /// Factor coordinate, when resolved.
    pub factor: Option<String>,
    /// Function coordinate, when resolved.
    pub function: Option<String>,
}

/// The three coordinate axes. Snapshots retain only the definitions.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum CoordinateAxis {
    /// Scene axis.
    Scene,
    /// Factor axis.
    Factor,
    /// Function axis.
    Function,
}

/// Stable external identity of a source object.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SourceRef {
    /// External system identifier.
    pub system: String,
    /// External object type.
    pub object_type: String,
    /// External stable object identity (always a string).
    pub external_id: String,
    /// Optional URI of the external object.
    pub uri: Option<String>,
}

/// Precise location inside a document or raw payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DocumentLocator {
    /// Document URI or asset path.
    pub uri: String,
    /// 1-based page number, when the source is paginated.
    pub page: Option<u32>,
    /// Section or chapter label.
    pub section: Option<String>,
    /// Inclusive character offset start, when known.
    pub char_start: Option<u32>,
    /// Exclusive character offset end, when known.
    pub char_end: Option<u32>,
}

/// Reference to a raw source asset. Large originals stay in the owning asset
/// store; only a small payload may be inlined for integrity checking.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RawRef {
    /// Media type of the referenced asset.
    pub media_type: String,
    /// Lowercase hex SHA-256 of the asset bytes (or of the inline payload).
    pub sha256: String,
    /// Precise location of the asset or the excerpt.
    pub locator: DocumentLocator,
    /// Optional small inline payload; its SHA-256 MUST equal `sha256`.
    pub inline_payload: Option<String>,
}

/// External stable revision anchor. Never carries internal DB identifiers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RevisionRef {
    /// Knowledge code whose version chain this anchor belongs to.
    pub code: String,
    /// Lowercase hex SHA-256 of the referenced version content.
    pub content_hash: String,
}

/// Server-assigned provenance grade of an evidence source.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SourceGrade {
    /// Authoritative source designated by the owning namespace.
    Authoritative,
    /// External system of record.
    External,
    /// Deterministic extractor output.
    Extracted,
    /// LLM-derived candidate.
    Llm,
    /// Manual entry.
    Manual,
}

/// Provenance for one observed or bound fact.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Evidence {
    /// External source identity.
    pub source: SourceRef,
    /// Raw asset reference, when the evidence points at a source asset.
    pub raw_ref: Option<RawRef>,
    /// Extractor or mapper implementation identity.
    pub extractor: Option<Producer>,
    /// Lowercase hex SHA-256 of the evidence content, when known.
    pub content_hash: Option<String>,
    /// Source grade assigned by the processing channel.
    pub source_grade: SourceGrade,
    /// Optional confidence in `[0, 1]`; never replaces model evidence.
    pub confidence: Option<f32>,
}

/// Why a field, relation, target or coordinate could not be bound.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MappingGapReason {
    /// The target collection/field does not exist in the model.
    MissingModelTarget,
    /// A required relation has no model mechanism.
    MissingRelation,
    /// The coordinate code was not verified under the consumer namespace.
    CoordinateUnverified,
    /// The coordinate code version does not match the target model version.
    CoordinateVersionMismatch,
    /// The target is managed by the seed authority chain.
    SeedManagedTarget,
    /// The external value has no representable model type.
    UnsupportedValue,
    /// Multiple candidates remain after evidence evaluation.
    AmbiguousCandidate,
}

/// One explicit, non-silent mapping gap.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MappingGap {
    /// External record key the gap belongs to.
    pub record_key: String,
    /// JSON field path or relation name inside the record.
    pub field_path: String,
    /// Stable gap reason.
    pub reason: MappingGapReason,
    /// Candidate targets considered, when any.
    pub candidates: Vec<String>,
}

/// Binding outcome for one record or sub-graph.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BindingStatus {
    /// Every required target, field and relation has model evidence.
    Bound,
    /// Only non-required parts remain unresolved.
    Partial,
    /// The record could not be resolved.
    Unresolved,
    /// The record is explicitly rejected.
    Rejected,
}

/// One typed model field value.
///
/// Numeric and identifier payloads are carried as strings to avoid JSON number
/// precision loss and unit ambiguity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum TypedValue {
    /// Free text.
    String(String),
    /// Signed integer carried as a decimal string.
    Integer(String),
    /// Exact decimal carried as a string.
    Decimal(String),
    /// Boolean.
    Boolean(bool),
    /// ISO-8601 calendar date (`YYYY-MM-DD`).
    Date(String),
    /// RFC 3339 timestamp.
    Timestamp(String),
    /// Identifier carried as a string.
    Id(String),
    /// Text list.
    StringList(Vec<String>),
    /// Exact decimal list.
    DecimalList(Vec<String>),
    /// Explicit null.
    Null,
}

/// Relation mechanism between bound model targets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RelationMechanism {
    /// Foreign-key column.
    Fk,
    /// Direct reference.
    R,
    /// Reverse reference.
    Rr,
}

/// One bound model field.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FieldBinding {
    /// Target collection and field.
    pub field: ModelRef,
    /// Typed write value.
    pub value: TypedValue,
    /// Model evidence supporting this field binding.
    pub evidence: Vec<Evidence>,
}

/// One bound model relation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RelationBinding {
    /// Relation name.
    pub relation: String,
    /// Bound relation targets.
    pub targets: Vec<ModelRef>,
    /// Model relation mechanism.
    pub mechanism: RelationMechanism,
    /// Model evidence supporting this relation binding.
    pub evidence: Vec<Evidence>,
}

/// Explicit binding status, coordinates, evidence and gaps.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SemanticBinding {
    /// Binding outcome.
    pub status: BindingStatus,
    /// Bound model targets; empty only for unresolved/rejected records.
    pub targets: Vec<ModelRef>,
    /// Resolved business coordinates; unresolved axes stay `None`.
    pub coordinates: Coordinates,
    /// Model evidence for the targets.
    pub evidence: Vec<Evidence>,
    /// Explicit gaps; complete bindings MUST have none.
    pub gaps: Vec<MappingGap>,
}

// ---------------------------------------------------------------------------
// External profiles (closed)
// ---------------------------------------------------------------------------

/// One closed external field value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum ExternalValue {
    /// Free text.
    String(String),
    /// Signed integer carried as a decimal string.
    Integer(String),
    /// Exact decimal carried as a string.
    Decimal(String),
    /// Boolean.
    Boolean(bool),
    /// Identifier carried as a string.
    Id(String),
    /// Text list.
    StringList(Vec<String>),
    /// Explicit null.
    Null,
}

impl<'de> Deserialize<'de> for TypedValue {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        use serde::de::Error;
        let (kind, payload) =
            tagged_value_fields(serde_json::Value::deserialize(deserializer)?, "TypedValue")?;
        match kind.as_str() {
            "string" => Ok(Self::String(required_string(payload, "string")?)),
            "integer" => Ok(Self::Integer(required_string(payload, "integer")?)),
            "decimal" => Ok(Self::Decimal(required_string(payload, "decimal")?)),
            "boolean" => Ok(Self::Boolean(required_bool(payload, "boolean")?)),
            "date" => Ok(Self::Date(required_string(payload, "date")?)),
            "timestamp" => Ok(Self::Timestamp(required_string(payload, "timestamp")?)),
            "id" => Ok(Self::Id(required_string(payload, "id")?)),
            "string_list" => Ok(Self::StringList(required_string_list(
                payload,
                "string_list",
            )?)),
            "decimal_list" => Ok(Self::DecimalList(required_string_list(
                payload,
                "decimal_list",
            )?)),
            "null" => {
                if payload.is_some() {
                    return Err(D::Error::custom(
                        "TypedValue null variant must not carry a value",
                    ));
                }
                Ok(Self::Null)
            }
            other => Err(D::Error::custom(format!("unknown TypedValue kind {other}"))),
        }
    }
}

impl<'de> Deserialize<'de> for ExternalValue {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        use serde::de::Error;
        let (kind, payload) = tagged_value_fields(
            serde_json::Value::deserialize(deserializer)?,
            "ExternalValue",
        )?;
        match kind.as_str() {
            "string" => Ok(Self::String(required_string(payload, "string")?)),
            "integer" => Ok(Self::Integer(required_string(payload, "integer")?)),
            "decimal" => Ok(Self::Decimal(required_string(payload, "decimal")?)),
            "boolean" => Ok(Self::Boolean(required_bool(payload, "boolean")?)),
            "id" => Ok(Self::Id(required_string(payload, "id")?)),
            "string_list" => Ok(Self::StringList(required_string_list(
                payload,
                "string_list",
            )?)),
            "null" => {
                if payload.is_some() {
                    return Err(D::Error::custom(
                        "ExternalValue null variant must not carry a value",
                    ));
                }
                Ok(Self::Null)
            }
            other => Err(D::Error::custom(format!(
                "unknown ExternalValue kind {other}"
            ))),
        }
    }
}

fn tagged_value_fields<E: serde::de::Error>(
    value: serde_json::Value,
    expected: &str,
) -> Result<(String, Option<serde_json::Value>), E> {
    let serde_json::Value::Object(mut map) = value else {
        return Err(E::custom(format!("{expected} must be a tagged object")));
    };
    let kind = match map.remove("kind") {
        Some(serde_json::Value::String(kind)) => kind,
        _ => {
            return Err(E::custom(format!(
                "{expected} requires a string kind field"
            )))
        }
    };
    if map.keys().any(|key| key != "value") {
        return Err(E::custom(format!("{expected} has an unknown field")));
    }
    Ok((kind, map.remove("value")))
}

fn required_string<E: serde::de::Error>(
    payload: Option<serde_json::Value>,
    variant: &str,
) -> Result<String, E> {
    match payload {
        Some(serde_json::Value::String(value)) => Ok(value),
        _ => Err(E::custom(format!(
            "{variant} variant requires a string value"
        ))),
    }
}

fn required_bool<E: serde::de::Error>(
    payload: Option<serde_json::Value>,
    variant: &str,
) -> Result<bool, E> {
    match payload {
        Some(serde_json::Value::Bool(value)) => Ok(value),
        _ => Err(E::custom(format!(
            "{variant} variant requires a boolean value"
        ))),
    }
}

fn required_string_list<E: serde::de::Error>(
    payload: Option<serde_json::Value>,
    variant: &str,
) -> Result<Vec<String>, E> {
    let Some(serde_json::Value::Array(items)) = payload else {
        return Err(E::custom(format!(
            "{variant} variant requires an array value"
        )));
    };
    items
        .into_iter()
        .map(|item| match item {
            serde_json::Value::String(value) => Ok(value),
            _ => Err(E::custom(format!(
                "{variant} variant requires string array items"
            ))),
        })
        .collect()
}

/// Closed profile discriminator for provider records.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ProviderRecordProfile {
    /// Provider record profile.
    ProviderRecord,
}

/// Inbound/outbound provider record shape (no model semantics).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProviderRecord {
    /// Fixed profile discriminator.
    pub profile: ProviderRecordProfile,
    /// Stable external record identity.
    pub record_key: String,
    /// Stable replay/idempotency identity.
    pub idempotency_key: String,
    /// External source identity.
    pub source: SourceRef,
    /// Closed external field values, keyed by external field name.
    pub fields: BTreeMap<String, ExternalValue>,
    /// External stable revision anchor, when the provider exposes one.
    pub revision: Option<RevisionRef>,
    /// Raw payload reference, when the provider delivers an asset.
    pub raw_ref: Option<RawRef>,
    /// Lowercase hex SHA-256 of the canonical `fields` encoding.
    ///
    /// Required when `raw_ref` is absent; always verified when present.
    pub content_hash: Option<String>,
    /// Observed timestamp in RFC 3339 form.
    pub observed_at: Option<String>,
}

/// Closed profile discriminator for extracted documents.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DocumentProfile {
    /// Document profile.
    Document,
}

/// Extracted document shape (no model semantics).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Document {
    /// Fixed profile discriminator.
    pub profile: DocumentProfile,
    /// Stable external record identity.
    pub record_key: String,
    /// Stable replay/idempotency identity.
    pub idempotency_key: String,
    /// External source identity.
    pub source: SourceRef,
    /// Raw document asset reference.
    pub raw_ref: RawRef,
    /// Document title, when known.
    pub title: Option<String>,
    /// Lowercase hex SHA-256 of the extracted text.
    pub content_hash: String,
    /// Extractor implementation identity.
    pub extractor: Producer,
}

/// Closed profile discriminator for knowledge candidates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum KnowledgeCandidateProfile {
    /// Knowledge candidate profile.
    KnowledgeCandidate,
}

/// A document citation carried by a knowledge candidate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Citation {
    /// Cited external source.
    pub source: SourceRef,
    /// Precise citation location.
    pub locator: DocumentLocator,
    /// Optional quoted text.
    pub quote: Option<String>,
}

/// Extracted knowledge candidate (no model bindings).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct KnowledgeCandidate {
    /// Fixed profile discriminator.
    pub profile: KnowledgeCandidateProfile,
    /// Stable external record identity.
    pub record_key: String,
    /// Stable replay/idempotency identity.
    pub idempotency_key: String,
    /// External source identity.
    pub source: SourceRef,
    /// Knowledge code (external version-chain key).
    pub code: String,
    /// Knowledge title.
    pub title: String,
    /// Knowledge body; its lowercase hex SHA-256 MUST equal `content_hash`.
    pub body: String,
    /// Lowercase hex SHA-256 of `body`.
    pub content_hash: String,
    /// Parent knowledge code, when the candidate has a hierarchy parent.
    pub parent_code: Option<String>,
    /// External revision anchor of the current version this candidate revises.
    pub previous_key: Option<RevisionRef>,
    /// Document citations.
    pub citations: Vec<Citation>,
    /// Extraction evidence.
    pub evidence: Vec<Evidence>,
    /// Knowledge level label, when the source declares one.
    pub level: Option<String>,
    /// Jurisdiction label, when the source declares one.
    pub jurisdiction: Option<String>,
    /// Raw asset reference for the candidate source.
    pub raw_ref: Option<RawRef>,
}

/// Closed external record profiles.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum ExternalRecord {
    /// Provider business record.
    ProviderRecord(ProviderRecord),
    /// Extracted document.
    Document(Document),
    /// Extracted knowledge candidate.
    KnowledgeCandidate(KnowledgeCandidate),
}

impl ExternalRecord {
    /// Stable external record key.
    pub fn record_key(&self) -> &str {
        match self {
            Self::ProviderRecord(record) => &record.record_key,
            Self::Document(record) => &record.record_key,
            Self::KnowledgeCandidate(record) => &record.record_key,
        }
    }

    /// Stable idempotency key.
    pub fn idempotency_key(&self) -> &str {
        match self {
            Self::ProviderRecord(record) => &record.idempotency_key,
            Self::Document(record) => &record.idempotency_key,
            Self::KnowledgeCandidate(record) => &record.idempotency_key,
        }
    }

    /// Closed profile name.
    pub fn profile_name(&self) -> &'static str {
        match self {
            Self::ProviderRecord(_) => "provider_record",
            Self::Document(_) => "document",
            Self::KnowledgeCandidate(_) => "knowledge_candidate",
        }
    }

    fn collect_issues(&self, index: usize, issues: &mut Vec<ValidationIssue>) {
        let path = format!("records[{index}]");
        let record_key = self.record_key();
        if record_key.is_empty() {
            push_issue(
                issues,
                ValidationCode::MissingField,
                None,
                format!("{path}.record_key"),
                "record_key must not be empty",
            );
        }
        if self.idempotency_key().is_empty() {
            push_issue(
                issues,
                ValidationCode::MissingField,
                Some(record_key),
                format!("{path}.idempotency_key"),
                "idempotency_key must not be empty",
            );
        }
        match self {
            Self::ProviderRecord(record) => record.collect_issues(index, issues),
            Self::Document(record) => record.collect_issues(index, issues),
            Self::KnowledgeCandidate(record) => record.collect_issues(index, issues),
        }
    }
}

impl ProviderRecord {
    /// Canonical SHA-256 over the deterministic `fields` encoding.
    ///
    /// `fields` is a `BTreeMap`, so key order is stable and the hash is replay-safe.
    pub fn canonical_content_hash(&self) -> String {
        let encoded =
            serde_json::to_vec(&self.fields).expect("external record fields always serialize");
        sha256_hex(&encoded)
    }

    fn collect_issues(&self, index: usize, issues: &mut Vec<ValidationIssue>) {
        let path = format!("records[{index}]");
        self.source
            .collect_issues(&format!("{path}.source"), Some(&self.record_key), issues);
        for (name, value) in &self.fields {
            if name.is_empty() {
                push_issue(
                    issues,
                    ValidationCode::MissingField,
                    Some(&self.record_key),
                    format!("{path}.fields"),
                    "external field names must not be empty",
                );
            }
            value.collect_issues(
                &format!("{path}.fields.{name}"),
                Some(&self.record_key),
                issues,
            );
        }
        if let Some(revision) = &self.revision {
            revision.collect_issues(&format!("{path}.revision"), Some(&self.record_key), issues);
        }
        if let Some(raw_ref) = &self.raw_ref {
            raw_ref.collect_issues(&format!("{path}.raw_ref"), Some(&self.record_key), issues);
        }
        match (&self.raw_ref, &self.content_hash) {
            (None, None) => push_issue(
                issues,
                ValidationCode::MissingField,
                Some(&self.record_key),
                format!("{path}.content_hash"),
                "provider records require raw_ref or content_hash",
            ),
            (_, Some(content_hash)) => {
                check_hash(
                    content_hash,
                    &format!("{path}.content_hash"),
                    Some(&self.record_key),
                    issues,
                );
                if is_sha256_hex(content_hash) && content_hash != &self.canonical_content_hash() {
                    push_issue(
                        issues,
                        ValidationCode::HashMismatch,
                        Some(&self.record_key),
                        format!("{path}.content_hash"),
                        "content_hash must match the canonical fields encoding",
                    );
                }
            }
            (Some(_), None) => {}
        }
        if let Some(observed_at) = &self.observed_at {
            if observed_at.is_empty() {
                push_issue(
                    issues,
                    ValidationCode::MissingField,
                    Some(&self.record_key),
                    format!("{path}.observed_at"),
                    "observed_at must not be empty when present",
                );
            } else if chrono::DateTime::parse_from_rfc3339(observed_at).is_err() {
                push_issue(
                    issues,
                    ValidationCode::InvalidValue,
                    Some(&self.record_key),
                    format!("{path}.observed_at"),
                    "observed_at must be an RFC 3339 timestamp",
                );
            }
        }
    }
}

impl Document {
    fn collect_issues(&self, index: usize, issues: &mut Vec<ValidationIssue>) {
        let path = format!("records[{index}]");
        self.source
            .collect_issues(&format!("{path}.source"), Some(&self.record_key), issues);
        self.raw_ref
            .collect_issues(&format!("{path}.raw_ref"), Some(&self.record_key), issues);
        check_hash(
            &self.content_hash,
            &format!("{path}.content_hash"),
            Some(&self.record_key),
            issues,
        );
        if self.extractor.name.is_empty() || self.extractor.version.is_empty() {
            push_issue(
                issues,
                ValidationCode::MissingField,
                Some(&self.record_key),
                format!("{path}.extractor"),
                "extractor name and version must not be empty",
            );
        }
    }
}

impl KnowledgeCandidate {
    fn collect_issues(&self, index: usize, issues: &mut Vec<ValidationIssue>) {
        let path = format!("records[{index}]");
        self.source
            .collect_issues(&format!("{path}.source"), Some(&self.record_key), issues);
        for (field, value) in [
            ("code", &self.code),
            ("title", &self.title),
            ("body", &self.body),
        ] {
            if value.is_empty() {
                push_issue(
                    issues,
                    ValidationCode::MissingField,
                    Some(&self.record_key),
                    format!("{path}.{field}"),
                    format!("{field} must not be empty"),
                );
            }
        }
        check_hash(
            &self.content_hash,
            &format!("{path}.content_hash"),
            Some(&self.record_key),
            issues,
        );
        if !self.body.is_empty()
            && is_sha256_hex(&self.content_hash)
            && self.content_hash != sha256_hex(self.body.as_bytes())
        {
            push_issue(
                issues,
                ValidationCode::HashMismatch,
                Some(&self.record_key),
                format!("{path}.content_hash"),
                "content_hash must be the SHA-256 of body",
            );
        }
        if let Some(previous_key) = &self.previous_key {
            previous_key.collect_issues(
                &format!("{path}.previous_key"),
                Some(&self.record_key),
                issues,
            );
            if previous_key.code != self.code {
                push_issue(
                    issues,
                    ValidationCode::InvalidRevisionAnchor,
                    Some(&self.record_key),
                    format!("{path}.previous_key.code"),
                    "previous_key.code must equal the candidate code",
                );
            }
        }
        for (citation_index, citation) in self.citations.iter().enumerate() {
            citation.collect_issues(
                &format!("{path}.citations[{citation_index}]"),
                Some(&self.record_key),
                issues,
            );
        }
        for (evidence_index, evidence) in self.evidence.iter().enumerate() {
            evidence.collect_issues(
                &format!("{path}.evidence[{evidence_index}]"),
                Some(&self.record_key),
                issues,
            );
        }
        if let Some(raw_ref) = &self.raw_ref {
            raw_ref.collect_issues(&format!("{path}.raw_ref"), Some(&self.record_key), issues);
        }
    }
}

// ---------------------------------------------------------------------------
// Bound profiles (closed)
// ---------------------------------------------------------------------------

/// Closed profile discriminator for bound business records.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BusinessRecordProfile {
    /// Business record profile.
    BusinessRecord,
}

/// One bound business record.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BusinessRecord {
    /// Fixed profile discriminator.
    pub profile: BusinessRecordProfile,
    /// Stable external record identity.
    pub record_key: String,
    /// External package this binding derives from (lineage).
    pub observed_package_id: String,
    /// External record key inside the observed package.
    pub external_record_key: String,
    /// Explicit binding status, coordinates, evidence and gaps.
    pub binding: SemanticBinding,
    /// Typed field write set.
    pub fields: Vec<FieldBinding>,
    /// Bound model relations.
    pub relations: Vec<RelationBinding>,
}

/// Closed profile discriminator for bound knowledge units.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum KnowledgeUnitProfile {
    /// Knowledge unit profile.
    KnowledgeUnit,
}

/// One resolved knowledge unit bound to a registered knowledge target.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct KnowledgeUnit {
    /// Fixed profile discriminator.
    pub profile: KnowledgeUnitProfile,
    /// Stable external record identity.
    pub record_key: String,
    /// External package this binding derives from (lineage).
    pub observed_package_id: String,
    /// External record key inside the observed package.
    pub external_record_key: String,
    /// Explicit binding status, coordinates, evidence and gaps.
    pub binding: SemanticBinding,
    /// Knowledge code (external version-chain key).
    pub code: String,
    /// Knowledge title.
    pub title: String,
    /// Knowledge body; its lowercase hex SHA-256 MUST equal `content_hash`.
    pub body: String,
    /// Lowercase hex SHA-256 of `body`.
    pub content_hash: String,
    /// Parent knowledge code, when the unit has a hierarchy parent.
    pub parent_code: Option<String>,
    /// External revision anchor of the current version this unit revises.
    pub previous_key: Option<RevisionRef>,
    /// Document citations.
    pub citations: Vec<Citation>,
    /// Typed field write set for the target knowledge table.
    pub fields: Vec<FieldBinding>,
}

/// Closed bound record profiles.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum BoundRecord {
    /// Bound business record.
    BusinessRecord(BusinessRecord),
    /// Bound knowledge unit.
    KnowledgeUnit(KnowledgeUnit),
}

impl BoundRecord {
    /// Stable external record key.
    pub fn record_key(&self) -> &str {
        match self {
            Self::BusinessRecord(record) => &record.record_key,
            Self::KnowledgeUnit(record) => &record.record_key,
        }
    }

    /// Closed profile name.
    pub fn profile_name(&self) -> &'static str {
        match self {
            Self::BusinessRecord(_) => "business_record",
            Self::KnowledgeUnit(_) => "knowledge_unit",
        }
    }

    fn collect_issues(&self, index: usize, issues: &mut Vec<ValidationIssue>) {
        match self {
            Self::BusinessRecord(record) => record.collect_issues(index, issues),
            Self::KnowledgeUnit(record) => record.collect_issues(index, issues),
        }
    }
}

impl BusinessRecord {
    fn collect_issues(&self, index: usize, issues: &mut Vec<ValidationIssue>) {
        let path = format!("records[{index}]");
        collect_bound_lineage(
            &path,
            &self.record_key,
            &self.observed_package_id,
            &self.external_record_key,
            issues,
        );
        self.binding
            .collect_issues(&format!("{path}.binding"), &self.record_key, issues);
        collect_field_bindings(
            &format!("{path}.fields"),
            &self.record_key,
            &self.binding.status,
            &self.fields,
            issues,
        );
        let mut relation_names = BTreeSet::new();
        for (relation_index, relation) in self.relations.iter().enumerate() {
            relation.collect_issues(
                &format!("{path}.relations[{relation_index}]"),
                &self.record_key,
                &self.binding.status,
                issues,
            );
            if !relation_names.insert(relation.relation.clone()) {
                push_issue(
                    issues,
                    ValidationCode::DuplicateDefinition,
                    Some(&self.record_key),
                    format!("{path}.relations[{relation_index}].relation"),
                    "relation names must be unique within a record",
                );
            }
        }
    }
}

impl KnowledgeUnit {
    fn collect_issues(&self, index: usize, issues: &mut Vec<ValidationIssue>) {
        let path = format!("records[{index}]");
        collect_bound_lineage(
            &path,
            &self.record_key,
            &self.observed_package_id,
            &self.external_record_key,
            issues,
        );
        self.binding
            .collect_issues(&format!("{path}.binding"), &self.record_key, issues);
        for (field, value) in [
            ("code", &self.code),
            ("title", &self.title),
            ("body", &self.body),
        ] {
            if value.is_empty() {
                push_issue(
                    issues,
                    ValidationCode::MissingField,
                    Some(&self.record_key),
                    format!("{path}.{field}"),
                    format!("{field} must not be empty"),
                );
            }
        }
        check_hash(
            &self.content_hash,
            &format!("{path}.content_hash"),
            Some(&self.record_key),
            issues,
        );
        if !self.body.is_empty()
            && is_sha256_hex(&self.content_hash)
            && self.content_hash != sha256_hex(self.body.as_bytes())
        {
            push_issue(
                issues,
                ValidationCode::HashMismatch,
                Some(&self.record_key),
                format!("{path}.content_hash"),
                "content_hash must be the SHA-256 of body",
            );
        }
        if let Some(previous_key) = &self.previous_key {
            previous_key.collect_issues(
                &format!("{path}.previous_key"),
                Some(&self.record_key),
                issues,
            );
            if previous_key.code != self.code {
                push_issue(
                    issues,
                    ValidationCode::InvalidRevisionAnchor,
                    Some(&self.record_key),
                    format!("{path}.previous_key.code"),
                    "previous_key.code must equal the knowledge code",
                );
            }
        }
        for (citation_index, citation) in self.citations.iter().enumerate() {
            citation.collect_issues(
                &format!("{path}.citations[{citation_index}]"),
                Some(&self.record_key),
                issues,
            );
        }
        collect_field_bindings(
            &format!("{path}.fields"),
            &self.record_key,
            &self.binding.status,
            &self.fields,
            issues,
        );
    }
}

fn collect_bound_lineage(
    path: &str,
    record_key: &str,
    observed_package_id: &str,
    external_record_key: &str,
    issues: &mut Vec<ValidationIssue>,
) {
    for (field, value) in [
        ("record_key", record_key),
        ("observed_package_id", observed_package_id),
        ("external_record_key", external_record_key),
    ] {
        if value.is_empty() {
            push_issue(
                issues,
                ValidationCode::MissingField,
                Some(record_key),
                format!("{path}.{field}"),
                format!("{field} must not be empty"),
            );
        }
    }
}

fn collect_field_bindings(
    path: &str,
    record_key: &str,
    status: &BindingStatus,
    fields: &[FieldBinding],
    issues: &mut Vec<ValidationIssue>,
) {
    let mut seen = BTreeSet::new();
    for (index, field) in fields.iter().enumerate() {
        field.collect_issues(&format!("{path}[{index}]"), record_key, status, issues);
        let key = model_ref_key(&field.field);
        if !seen.insert(key) {
            push_issue(
                issues,
                ValidationCode::DuplicateDefinition,
                Some(record_key),
                format!("{path}[{index}].field"),
                "field bindings must be unique within a record",
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Package types
// ---------------------------------------------------------------------------

/// Provider-neutral external package. It carries no model references,
/// coordinates, internal database identities or write instructions.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ExternalPackage {
    /// Exchange structure version; never inferred from the model or producer version.
    pub contract_version: String,
    /// Target model version for projected packages; observed packages MUST NOT carry it.
    pub model_version: Option<String>,
    /// Bound package this projection derives from; required on projected packages.
    pub bound_package_id: Option<String>,
    /// Stable external package identity.
    pub package_id: String,
    /// Observed or projected direction.
    pub phase: ExternalPhase,
    /// Adapter, extractor, or mapper implementation identity.
    pub producer: Producer,
    /// Closed external record profiles.
    pub records: Vec<ExternalRecord>,
}

impl ExternalPackage {
    /// Validates package identity, phase isolation, closed records and replay keys.
    pub fn validate(&self) -> Result<(), ValidationReport> {
        let mut issues = Vec::new();
        validate_package_identity(
            &self.contract_version,
            &self.package_id,
            &self.producer,
            &mut issues,
        );
        match self.phase {
            ExternalPhase::Observed => {
                if self.model_version.is_some() {
                    push_issue(
                        &mut issues,
                        ValidationCode::InvalidPhase,
                        None,
                        "model_version",
                        "observed packages must not carry model_version",
                    );
                }
                if self.bound_package_id.is_some() {
                    push_issue(
                        &mut issues,
                        ValidationCode::InvalidPhase,
                        None,
                        "bound_package_id",
                        "observed packages must not carry bound_package_id",
                    );
                }
            }
            ExternalPhase::Projected => {
                match &self.model_version {
                    Some(model_version) if !model_version.is_empty() => {}
                    Some(_) => push_issue(
                        &mut issues,
                        ValidationCode::InvalidVersion,
                        None,
                        "model_version",
                        "projected packages must not carry an empty model_version",
                    ),
                    None => push_issue(
                        &mut issues,
                        ValidationCode::InvalidVersion,
                        None,
                        "model_version",
                        "projected packages require model_version",
                    ),
                }
                match &self.bound_package_id {
                    Some(bound_package_id) if !bound_package_id.is_empty() => {}
                    Some(_) => push_issue(
                        &mut issues,
                        ValidationCode::MissingField,
                        None,
                        "bound_package_id",
                        "projected packages must not carry an empty bound_package_id",
                    ),
                    None => push_issue(
                        &mut issues,
                        ValidationCode::MissingField,
                        None,
                        "bound_package_id",
                        "projected packages require bound_package_id lineage",
                    ),
                }
                if self
                    .records
                    .iter()
                    .any(|record| !matches!(record, ExternalRecord::ProviderRecord(_)))
                {
                    push_issue(
                        &mut issues,
                        ValidationCode::InvalidPhase,
                        None,
                        "records",
                        "projected packages may only contain provider records",
                    );
                }
            }
        }
        let mut record_keys = BTreeSet::new();
        let mut idempotency_keys = BTreeSet::new();
        for (index, record) in self.records.iter().enumerate() {
            record.collect_issues(index, &mut issues);
            if !record_keys.insert(record.record_key().to_owned()) {
                push_issue(
                    &mut issues,
                    ValidationCode::DuplicateRecordKey,
                    Some(record.record_key()),
                    format!("records[{index}].record_key"),
                    "record keys must be unique within a package",
                );
            }
            if !idempotency_keys.insert(record.idempotency_key().to_owned()) {
                push_issue(
                    &mut issues,
                    ValidationCode::DuplicateIdempotencyKey,
                    Some(record.record_key()),
                    format!("records[{index}].idempotency_key"),
                    "idempotency keys must be unique within a package",
                );
            }
        }
        report(issues)
    }

    /// Encodes the validated package deterministically without timestamps or whitespace.
    pub fn to_deterministic_json(&self) -> Result<String, ExchangeError> {
        self.validate().map_err(ExchangeError::Validation)?;
        deterministic_json(self)
    }
}

/// L-MAP / Resolver output: explicit bindings, typed values, evidence and gaps.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BoundPackage {
    /// Exchange structure version; never inferred from the model or producer version.
    pub contract_version: String,
    /// Model version the bindings target. Required on the bound side.
    pub model_version: String,
    /// Stable bound package identity.
    pub package_id: String,
    /// L-MAP or Knowledge Resolver implementation identity.
    pub producer: Producer,
    /// External package these bindings derive from (lineage).
    pub observed_package_id: String,
    /// Closed bound record profiles.
    pub records: Vec<BoundRecord>,
}

impl BoundPackage {
    /// Validates versions, lineage, closed records, evidence and gap invariants.
    pub fn validate(&self) -> Result<(), ValidationReport> {
        let mut issues = Vec::new();
        validate_package_identity(
            &self.contract_version,
            &self.package_id,
            &self.producer,
            &mut issues,
        );
        if self.model_version.is_empty() {
            push_issue(
                &mut issues,
                ValidationCode::InvalidVersion,
                None,
                "model_version",
                "bound packages require a non-empty model_version",
            );
        }
        if self.observed_package_id.is_empty() {
            push_issue(
                &mut issues,
                ValidationCode::MissingField,
                None,
                "observed_package_id",
                "bound packages require observed_package_id lineage",
            );
        }
        let mut record_keys = BTreeSet::new();
        for (index, record) in self.records.iter().enumerate() {
            record.collect_issues(index, &mut issues);
            if !record_keys.insert(record.record_key().to_owned()) {
                push_issue(
                    &mut issues,
                    ValidationCode::DuplicateRecordKey,
                    Some(record.record_key()),
                    format!("records[{index}].record_key"),
                    "record keys must be unique within a package",
                );
            }
        }
        report(issues)
    }

    /// Encodes the validated package deterministically without timestamps or whitespace.
    pub fn to_deterministic_json(&self) -> Result<String, ExchangeError> {
        self.validate().map_err(ExchangeError::Validation)?;
        deterministic_json(self)
    }
}

/// One published concept in a model snapshot (no namespace scope).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SnapshotConcept {
    /// Concept name.
    pub name: String,
    /// `isahl` table backing the concept.
    pub table: String,
    /// Inheritance parents (concept names inside this snapshot).
    pub parents: Vec<String>,
    /// Concept fields.
    pub fields: Vec<SnapshotField>,
}

/// One field of a snapshot concept.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SnapshotField {
    /// Field name.
    pub name: String,
    /// Model data type label.
    pub data_type: String,
    /// Whether the field accepts null.
    pub nullable: bool,
}

/// One declared model relation in a snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SnapshotRelation {
    /// Relation name.
    pub name: String,
    /// Source model reference.
    pub from: ModelRef,
    /// Target model reference.
    pub to: ModelRef,
    /// Relation mechanism.
    pub mechanism: RelationMechanism,
}

/// One approved+effective semantic term in a snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SnapshotSemantic {
    /// Target model field.
    pub target: ModelRef,
    /// Approved semantic term.
    pub term: String,
}

/// Read-only projection of the published model. It is not an authoring store,
/// not a generator input, and carries only coordinate axis definitions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ModelSnapshot {
    /// Exchange structure version; never inferred from the model or producer version.
    pub contract_version: String,
    /// Published model version shared by all snapshot facts.
    pub model_version: String,
    /// Stable snapshot package identity.
    pub package_id: String,
    /// Snapshot generator implementation identity.
    pub producer: Producer,
    /// Concepts with fields and inheritance.
    pub concepts: Vec<SnapshotConcept>,
    /// Declared relations.
    pub relations: Vec<SnapshotRelation>,
    /// Approved+effective semantics.
    pub semantics: Vec<SnapshotSemantic>,
    /// Coordinate axis definitions only; never a cross-namespace code table.
    pub dimensions: Vec<CoordinateAxis>,
}

impl ModelSnapshot {
    /// Validates versions, uniqueness and closed inheritance.
    pub fn validate(&self) -> Result<(), ValidationReport> {
        let mut issues = Vec::new();
        validate_package_identity(
            &self.contract_version,
            &self.package_id,
            &self.producer,
            &mut issues,
        );
        if self.model_version.is_empty() {
            push_issue(
                &mut issues,
                ValidationCode::InvalidVersion,
                None,
                "model_version",
                "model snapshots require a non-empty model_version",
            );
        }

        let mut concept_names = BTreeSet::new();
        for (concept_index, concept) in self.concepts.iter().enumerate() {
            let path = format!("concepts[{concept_index}]");
            if concept.name.is_empty() {
                push_issue(
                    &mut issues,
                    ValidationCode::MissingField,
                    None,
                    format!("{path}.name"),
                    "concept name must not be empty",
                );
            } else if !concept_names.insert(concept.name.clone()) {
                push_issue(
                    &mut issues,
                    ValidationCode::DuplicateDefinition,
                    None,
                    format!("{path}.name"),
                    "concept names must be unique",
                );
            }
            if concept.table.is_empty() {
                push_issue(
                    &mut issues,
                    ValidationCode::MissingField,
                    None,
                    format!("{path}.table"),
                    "concept table must not be empty",
                );
            }
            for parent in &concept.parents {
                if parent.is_empty() {
                    push_issue(
                        &mut issues,
                        ValidationCode::MissingField,
                        None,
                        format!("{path}.parents"),
                        "inheritance parents must not be empty",
                    );
                } else if parent == &concept.name {
                    push_issue(
                        &mut issues,
                        ValidationCode::CyclicInheritance,
                        None,
                        format!("{path}.parents"),
                        "a concept must not inherit from itself",
                    );
                }
            }
            let mut field_names = BTreeSet::new();
            for (field_index, field) in concept.fields.iter().enumerate() {
                let field_path = format!("{path}.fields[{field_index}]");
                if field.name.is_empty() {
                    push_issue(
                        &mut issues,
                        ValidationCode::MissingField,
                        None,
                        format!("{field_path}.name"),
                        "field name must not be empty",
                    );
                } else if !field_names.insert(field.name.clone()) {
                    push_issue(
                        &mut issues,
                        ValidationCode::DuplicateDefinition,
                        None,
                        format!("{field_path}.name"),
                        "field names must be unique within a concept",
                    );
                }
                if field.data_type.is_empty() {
                    push_issue(
                        &mut issues,
                        ValidationCode::MissingField,
                        None,
                        format!("{field_path}.data_type"),
                        "field data_type must not be empty",
                    );
                }
            }
        }

        for (concept_index, concept) in self.concepts.iter().enumerate() {
            for parent in &concept.parents {
                if !parent.is_empty() && !concept_names.contains(parent) {
                    push_issue(
                        &mut issues,
                        ValidationCode::UnknownParent,
                        None,
                        format!("concepts[{concept_index}].parents"),
                        format!("unknown inheritance parent: {parent}"),
                    );
                }
            }
        }
        if let Some(cycle) = inheritance_cycle(&self.concepts) {
            push_issue(
                &mut issues,
                ValidationCode::CyclicInheritance,
                None,
                "concepts",
                format!("cyclic inheritance chain: {cycle}"),
            );
        }

        let mut relation_names = BTreeSet::new();
        for (relation_index, relation) in self.relations.iter().enumerate() {
            let path = format!("relations[{relation_index}]");
            if relation.name.is_empty() {
                push_issue(
                    &mut issues,
                    ValidationCode::MissingField,
                    None,
                    format!("{path}.name"),
                    "relation name must not be empty",
                );
            } else if !relation_names.insert(relation.name.clone()) {
                push_issue(
                    &mut issues,
                    ValidationCode::DuplicateDefinition,
                    None,
                    format!("{path}.name"),
                    "relation names must be unique",
                );
            }
            relation
                .from
                .collect_issues(&format!("{path}.from"), None, &mut issues);
            relation
                .to
                .collect_issues(&format!("{path}.to"), None, &mut issues);
        }

        let mut semantic_keys = BTreeSet::new();
        for (semantic_index, semantic) in self.semantics.iter().enumerate() {
            let path = format!("semantics[{semantic_index}]");
            semantic
                .target
                .collect_issues(&format!("{path}.target"), None, &mut issues);
            if semantic.target.field.is_none() {
                push_issue(
                    &mut issues,
                    ValidationCode::MissingField,
                    None,
                    format!("{path}.target.field"),
                    "semantics must target a model field",
                );
            }
            if semantic.term.is_empty() {
                push_issue(
                    &mut issues,
                    ValidationCode::MissingField,
                    None,
                    format!("{path}.term"),
                    "semantic term must not be empty",
                );
            }
            let key = format!("{}::{}", model_ref_key(&semantic.target), semantic.term);
            if !semantic_keys.insert(key) {
                push_issue(
                    &mut issues,
                    ValidationCode::DuplicateDefinition,
                    None,
                    path,
                    "semantic target/term pairs must be unique",
                );
            }
        }

        let mut axes = BTreeSet::new();
        for axis in &self.dimensions {
            if !axes.insert(*axis) {
                push_issue(
                    &mut issues,
                    ValidationCode::DuplicateDefinition,
                    None,
                    "dimensions",
                    "coordinate axes must be unique",
                );
            }
        }

        report(issues)
    }

    /// Encodes the validated snapshot deterministically without timestamps or whitespace.
    pub fn to_deterministic_json(&self) -> Result<String, ExchangeError> {
        self.validate().map_err(ExchangeError::Validation)?;
        deterministic_json(self)
    }
}

// ---------------------------------------------------------------------------
// Exchange act (lifecycle aggregate)
// ---------------------------------------------------------------------------

/// Direction of one exchange act.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ExchangeDirection {
    /// External observation to model binding.
    Inbound,
    /// Model binding to external projection.
    Outbound,
}

/// Lifecycle stage of one exchange act.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ExchangeActState {
    /// External package observed; no model binding yet.
    Observed,
    /// Bound package produced.
    Bound,
    /// Outbound external package projected from a bound package.
    Projected,
    /// Binding accepted for application.
    Committed,
    /// Exchange explicitly rejected.
    Rejected,
}

/// Act-level provenance roll-up.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ExchangeProvenance {
    /// External sources covered by this act.
    pub source_refs: Vec<SourceRef>,
    /// Evidence collected for the act.
    pub evidence: Vec<Evidence>,
}

/// One exchange act: stable identity, lifecycle, package lineage, outcome and provenance.
///
/// The act references packages by ID; it never embeds package records or write
/// instructions. A `Committed` act is a decision record, not a persistence command.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ExchangeAct {
    /// Exchange structure version; an act requires the current version.
    pub contract_version: String,
    /// Stable identity shared by every stage of this exchange.
    pub exchange_id: String,
    /// Stable replay/idempotency identity for the act.
    pub idempotency_key: String,
    /// Lowercase hex SHA-256 of the canonical package bytes being exchanged.
    pub content_hash: String,
    /// Consumer namespace the act is scoped to (trusted caller context).
    pub namespace: String,
    /// Exchange direction.
    pub direction: ExchangeDirection,
    /// Current lifecycle stage.
    pub state: ExchangeActState,
    /// Target model version; absent before binding.
    pub model_version: Option<String>,
    /// Producer of the act (adapter, mapper, resolver).
    pub producer: Producer,
    /// Consumer of the act (accepting/rejecting service).
    pub consumer: Option<Producer>,
    /// Observed external package lineage.
    pub observed_package_id: Option<String>,
    /// Bound package lineage.
    pub bound_package_id: Option<String>,
    /// Projected external package lineage.
    pub projected_package_id: Option<String>,
    /// Roll-up binding outcome.
    pub binding_status: Option<BindingStatus>,
    /// Roll-up mapping gaps.
    pub gaps: Vec<MappingGap>,
    /// Act-level provenance.
    pub provenance: ExchangeProvenance,
}

impl ExchangeAct {
    /// Validates identity, lifecycle lineage, outcome and provenance invariants.
    pub fn validate(&self) -> Result<(), ValidationReport> {
        let mut issues = Vec::new();
        if self.contract_version != CONTRACT_VERSION {
            push_issue(
                &mut issues,
                ValidationCode::InvalidContractVersion,
                None,
                "contract_version",
                "exchange acts require the current exchange contract version",
            );
        }
        for (field, value) in [
            ("exchange_id", &self.exchange_id),
            ("idempotency_key", &self.idempotency_key),
            ("namespace", &self.namespace),
        ] {
            if value.is_empty() {
                push_issue(
                    &mut issues,
                    ValidationCode::MissingField,
                    None,
                    field,
                    format!("{field} must not be empty"),
                );
            }
        }
        check_hash(&self.content_hash, "content_hash", None, &mut issues);
        validate_party(&self.producer, "producer", &mut issues);
        if let Some(consumer) = &self.consumer {
            validate_party(consumer, "consumer", &mut issues);
        }
        match &self.observed_package_id {
            Some(id) if !id.is_empty() => {}
            _ => push_issue(
                &mut issues,
                ValidationCode::MissingField,
                None,
                "observed_package_id",
                "exchange acts require a non-empty observed_package_id",
            ),
        }
        for (field, value) in [
            ("bound_package_id", &self.bound_package_id),
            ("projected_package_id", &self.projected_package_id),
        ] {
            if let Some(value) = value {
                if value.is_empty() {
                    push_issue(
                        &mut issues,
                        ValidationCode::MissingField,
                        None,
                        field,
                        format!("{field} must not be empty when present"),
                    );
                }
            }
        }
        if let Some(version) = &self.model_version {
            if version.is_empty() {
                push_issue(
                    &mut issues,
                    ValidationCode::MissingField,
                    None,
                    "model_version",
                    "model_version must not be empty when present",
                );
            }
        }
        if self.provenance.source_refs.is_empty() {
            push_issue(
                &mut issues,
                ValidationCode::MissingField,
                None,
                "provenance.source_refs",
                "exchange acts require at least one source reference",
            );
        }
        for (index, source_ref) in self.provenance.source_refs.iter().enumerate() {
            source_ref.collect_issues(
                &format!("provenance.source_refs[{index}]"),
                None,
                &mut issues,
            );
        }
        for (index, evidence) in self.provenance.evidence.iter().enumerate() {
            evidence.collect_issues(&format!("provenance.evidence[{index}]"), None, &mut issues);
        }
        for (index, gap) in self.gaps.iter().enumerate() {
            gap.collect_issues(&format!("gaps[{index}]"), None, &mut issues);
        }
        match self.binding_status {
            Some(BindingStatus::Bound) => {
                if !self.gaps.is_empty() {
                    push_issue(
                        &mut issues,
                        ValidationCode::BlockingGap,
                        None,
                        "gaps",
                        "a bound outcome must not carry mapping gaps",
                    );
                }
            }
            Some(BindingStatus::Partial | BindingStatus::Unresolved | BindingStatus::Rejected) => {
                if self.gaps.is_empty() {
                    push_issue(
                        &mut issues,
                        ValidationCode::BindingStatusMismatch,
                        None,
                        "gaps",
                        "a non-bound outcome must disclose mapping gaps",
                    );
                }
            }
            None => {
                if !self.gaps.is_empty() {
                    push_issue(
                        &mut issues,
                        ValidationCode::BindingStatusMismatch,
                        None,
                        "gaps",
                        "mapping gaps require a binding status",
                    );
                }
            }
        }
        self.collect_state_issues(&mut issues);
        report(issues)
    }

    /// Encodes the validated act deterministically without timestamps or whitespace.
    pub fn to_deterministic_json(&self) -> Result<String, ExchangeError> {
        self.validate().map_err(ExchangeError::Validation)?;
        deterministic_json(self)
    }

    fn collect_state_issues(&self, issues: &mut Vec<ValidationIssue>) {
        let outbound = self.direction == ExchangeDirection::Outbound;
        match self.state {
            ExchangeActState::Observed => {
                if outbound {
                    push_issue(
                        issues,
                        ValidationCode::InvalidPhase,
                        None,
                        "direction",
                        "outbound acts cannot be observed",
                    );
                }
                for (field, present) in [
                    ("model_version", self.model_version.is_some()),
                    ("bound_package_id", self.bound_package_id.is_some()),
                    ("projected_package_id", self.projected_package_id.is_some()),
                    ("binding_status", self.binding_status.is_some()),
                ] {
                    if present {
                        push_issue(
                            issues,
                            ValidationCode::InvalidPhase,
                            None,
                            field,
                            "observed acts must not carry binding lineage or outcome",
                        );
                    }
                }
            }
            ExchangeActState::Bound => {
                self.require_model_version(issues);
                self.require_bound_lineage(issues);
                self.require_consumer(issues);
                self.require_evidence(issues);
                if self.projected_package_id.is_some() {
                    push_issue(
                        issues,
                        ValidationCode::InvalidPhase,
                        None,
                        "projected_package_id",
                        "bound acts must not carry a projected package",
                    );
                }
                if self.binding_status == Some(BindingStatus::Rejected) {
                    push_issue(
                        issues,
                        ValidationCode::BindingStatusMismatch,
                        None,
                        "binding_status",
                        "a rejected outcome requires state=rejected",
                    );
                }
            }
            ExchangeActState::Projected => {
                if !outbound {
                    push_issue(
                        issues,
                        ValidationCode::InvalidPhase,
                        None,
                        "direction",
                        "projected acts must be outbound",
                    );
                }
                self.require_model_version(issues);
                self.require_bound_lineage(issues);
                self.require_projected_lineage(issues);
                self.require_consumer(issues);
                self.require_evidence(issues);
                if self.binding_status == Some(BindingStatus::Rejected) {
                    push_issue(
                        issues,
                        ValidationCode::BindingStatusMismatch,
                        None,
                        "binding_status",
                        "a rejected outcome requires state=rejected",
                    );
                }
            }
            ExchangeActState::Committed => {
                self.require_model_version(issues);
                self.require_bound_lineage(issues);
                self.require_consumer(issues);
                self.require_evidence(issues);
                if self.binding_status != Some(BindingStatus::Bound) {
                    push_issue(
                        issues,
                        ValidationCode::BindingStatusMismatch,
                        None,
                        "binding_status",
                        "committed acts require a bound outcome",
                    );
                }
                if outbound {
                    self.require_projected_lineage(issues);
                } else if self.projected_package_id.is_some() {
                    push_issue(
                        issues,
                        ValidationCode::InvalidPhase,
                        None,
                        "projected_package_id",
                        "inbound committed acts must not carry a projected package",
                    );
                }
            }
            ExchangeActState::Rejected => {
                self.require_consumer(issues);
                let pre_binding = self.binding_status.is_none()
                    && self.model_version.is_none()
                    && self.bound_package_id.is_none();
                if pre_binding {
                    if outbound {
                        push_issue(
                            issues,
                            ValidationCode::InvalidPhase,
                            None,
                            "direction",
                            "outbound acts cannot be rejected before binding",
                        );
                    }
                    if self.projected_package_id.is_some() {
                        push_issue(
                            issues,
                            ValidationCode::InvalidPhase,
                            None,
                            "projected_package_id",
                            "pre-binding rejection must not carry a projected package",
                        );
                    }
                } else {
                    let post_binding = self.binding_status.is_some()
                        && self.model_version.is_some()
                        && self.bound_package_id.is_some();
                    if !post_binding {
                        push_issue(
                            issues,
                            ValidationCode::BindingStatusMismatch,
                            None,
                            "state",
                            "rejected acts must be pre-binding (no lineage) or post-binding (status + model_version + bound lineage)",
                        );
                    }
                    if self.binding_status == Some(BindingStatus::Bound) {
                        push_issue(
                            issues,
                            ValidationCode::BindingStatusMismatch,
                            None,
                            "binding_status",
                            "rejected acts cannot carry a bound outcome",
                        );
                    }
                    if self.projected_package_id.is_some() && !outbound {
                        push_issue(
                            issues,
                            ValidationCode::InvalidPhase,
                            None,
                            "projected_package_id",
                            "inbound rejected acts must not carry a projected package",
                        );
                    }
                }
            }
        }
    }

    fn require_model_version(&self, issues: &mut Vec<ValidationIssue>) {
        if self.model_version.is_none() {
            push_issue(
                issues,
                ValidationCode::MissingField,
                None,
                "model_version",
                "this state requires model_version",
            );
        }
    }

    fn require_bound_lineage(&self, issues: &mut Vec<ValidationIssue>) {
        if self.bound_package_id.is_none() {
            push_issue(
                issues,
                ValidationCode::MissingField,
                None,
                "bound_package_id",
                "this state requires bound_package_id",
            );
        }
    }

    fn require_projected_lineage(&self, issues: &mut Vec<ValidationIssue>) {
        if self.projected_package_id.is_none() {
            push_issue(
                issues,
                ValidationCode::MissingField,
                None,
                "projected_package_id",
                "this state requires projected_package_id",
            );
        }
    }

    fn require_consumer(&self, issues: &mut Vec<ValidationIssue>) {
        if self.consumer.is_none() {
            push_issue(
                issues,
                ValidationCode::MissingField,
                None,
                "consumer",
                "this state requires a consumer",
            );
        }
    }

    fn require_evidence(&self, issues: &mut Vec<ValidationIssue>) {
        if self.provenance.evidence.is_empty() {
            push_issue(
                issues,
                ValidationCode::MissingEvidence,
                None,
                "provenance.evidence",
                "this state requires model evidence",
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Shared validation helpers
// ---------------------------------------------------------------------------

fn deterministic_json<T: Serialize>(value: &T) -> Result<String, ExchangeError> {
    serde_json::to_string(value).map_err(|error| ExchangeError::Serialization(error.to_string()))
}

fn report(issues: Vec<ValidationIssue>) -> Result<(), ValidationReport> {
    let report = ValidationReport { issues };
    if report.has_errors() {
        Err(report)
    } else {
        Ok(())
    }
}

fn push_issue(
    issues: &mut Vec<ValidationIssue>,
    code: ValidationCode,
    record_key: Option<&str>,
    field_path: impl Into<String>,
    message: impl Into<String>,
) {
    issues.push(ValidationIssue {
        code,
        severity: ValidationSeverity::Error,
        record_key: record_key.map(str::to_owned),
        field_path: Some(field_path.into()),
        message: message.into(),
    });
}

fn validate_package_identity(
    contract_version: &str,
    package_id: &str,
    producer: &Producer,
    issues: &mut Vec<ValidationIssue>,
) {
    if !SUPPORTED_CONTRACT_VERSIONS.contains(&contract_version) {
        push_issue(
            issues,
            ValidationCode::InvalidContractVersion,
            None,
            "contract_version",
            "unsupported exchange contract version",
        );
    }
    if package_id.is_empty() {
        push_issue(
            issues,
            ValidationCode::MissingField,
            None,
            "package_id",
            "package_id must not be empty",
        );
    }
    validate_party(producer, "producer", issues);
}

fn validate_party(party: &Producer, path: &str, issues: &mut Vec<ValidationIssue>) {
    if party.name.is_empty() {
        push_issue(
            issues,
            ValidationCode::MissingField,
            None,
            format!("{path}.name"),
            format!("{path} name must not be empty"),
        );
    }
    if party.version.is_empty() {
        push_issue(
            issues,
            ValidationCode::MissingField,
            None,
            format!("{path}.version"),
            format!("{path} version must not be empty"),
        );
    }
}

fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
}

fn check_hash(
    value: &str,
    field_path: &str,
    record_key: Option<&str>,
    issues: &mut Vec<ValidationIssue>,
) {
    if !is_sha256_hex(value) {
        push_issue(
            issues,
            ValidationCode::InvalidHash,
            record_key,
            field_path,
            "hash must be 64 lowercase hexadecimal characters",
        );
    }
}

fn model_ref_key(model_ref: &ModelRef) -> String {
    match &model_ref.field {
        Some(field) => format!("{}.{field}", model_ref.collection),
        None => model_ref.collection.clone(),
    }
}

impl SourceRef {
    fn collect_issues(
        &self,
        path: &str,
        record_key: Option<&str>,
        issues: &mut Vec<ValidationIssue>,
    ) {
        for (field, value) in [
            ("system", &self.system),
            ("object_type", &self.object_type),
            ("external_id", &self.external_id),
        ] {
            if value.is_empty() {
                push_issue(
                    issues,
                    ValidationCode::MissingField,
                    record_key,
                    format!("{path}.{field}"),
                    format!("{field} must not be empty"),
                );
            }
        }
        if let Some(uri) = &self.uri {
            if uri.is_empty() {
                push_issue(
                    issues,
                    ValidationCode::MissingField,
                    record_key,
                    format!("{path}.uri"),
                    "uri must not be empty when present",
                );
            }
        }
    }
}

impl DocumentLocator {
    fn collect_issues(
        &self,
        path: &str,
        record_key: Option<&str>,
        issues: &mut Vec<ValidationIssue>,
    ) {
        if self.uri.is_empty() {
            push_issue(
                issues,
                ValidationCode::MissingField,
                record_key,
                format!("{path}.uri"),
                "document uri must not be empty",
            );
        }
        if self.page == Some(0) {
            push_issue(
                issues,
                ValidationCode::InvalidValue,
                record_key,
                format!("{path}.page"),
                "page numbers are 1-based",
            );
        }
        if let Some(section) = &self.section {
            if section.is_empty() {
                push_issue(
                    issues,
                    ValidationCode::MissingField,
                    record_key,
                    format!("{path}.section"),
                    "section must not be empty when present",
                );
            }
        }
        if let (Some(start), Some(end)) = (self.char_start, self.char_end) {
            if end < start {
                push_issue(
                    issues,
                    ValidationCode::InvalidValue,
                    record_key,
                    format!("{path}.char_end"),
                    "char_end must not precede char_start",
                );
            }
        }
    }
}

impl RawRef {
    fn collect_issues(
        &self,
        path: &str,
        record_key: Option<&str>,
        issues: &mut Vec<ValidationIssue>,
    ) {
        if self.media_type.is_empty() {
            push_issue(
                issues,
                ValidationCode::MissingField,
                record_key,
                format!("{path}.media_type"),
                "media_type must not be empty",
            );
        }
        check_hash(&self.sha256, &format!("{path}.sha256"), record_key, issues);
        self.locator
            .collect_issues(&format!("{path}.locator"), record_key, issues);
        if let Some(payload) = &self.inline_payload {
            if is_sha256_hex(&self.sha256) && self.sha256 != sha256_hex(payload.as_bytes()) {
                push_issue(
                    issues,
                    ValidationCode::HashMismatch,
                    record_key,
                    format!("{path}.sha256"),
                    "sha256 must match the inline payload",
                );
            }
        }
    }
}

impl RevisionRef {
    fn collect_issues(
        &self,
        path: &str,
        record_key: Option<&str>,
        issues: &mut Vec<ValidationIssue>,
    ) {
        if self.code.is_empty() {
            push_issue(
                issues,
                ValidationCode::MissingField,
                record_key,
                format!("{path}.code"),
                "revision code must not be empty",
            );
        }
        check_hash(
            &self.content_hash,
            &format!("{path}.content_hash"),
            record_key,
            issues,
        );
    }
}

impl Citation {
    fn collect_issues(
        &self,
        path: &str,
        record_key: Option<&str>,
        issues: &mut Vec<ValidationIssue>,
    ) {
        self.source
            .collect_issues(&format!("{path}.source"), record_key, issues);
        self.locator
            .collect_issues(&format!("{path}.locator"), record_key, issues);
        if let Some(quote) = &self.quote {
            if quote.is_empty() {
                push_issue(
                    issues,
                    ValidationCode::MissingField,
                    record_key,
                    format!("{path}.quote"),
                    "quote must not be empty when present",
                );
            }
        }
    }
}

impl Evidence {
    fn collect_issues(
        &self,
        path: &str,
        record_key: Option<&str>,
        issues: &mut Vec<ValidationIssue>,
    ) {
        self.source
            .collect_issues(&format!("{path}.source"), record_key, issues);
        if let Some(raw_ref) = &self.raw_ref {
            raw_ref.collect_issues(&format!("{path}.raw_ref"), record_key, issues);
        }
        if let Some(extractor) = &self.extractor {
            if extractor.name.is_empty() || extractor.version.is_empty() {
                push_issue(
                    issues,
                    ValidationCode::MissingField,
                    record_key,
                    format!("{path}.extractor"),
                    "extractor name and version must not be empty",
                );
            }
        }
        if let Some(content_hash) = &self.content_hash {
            check_hash(
                content_hash,
                &format!("{path}.content_hash"),
                record_key,
                issues,
            );
        }
        if let Some(confidence) = self.confidence {
            if !confidence.is_finite() || !(0.0..=1.0).contains(&confidence) {
                push_issue(
                    issues,
                    ValidationCode::InvalidConfidence,
                    record_key,
                    format!("{path}.confidence"),
                    "confidence must be finite and within [0, 1]",
                );
            }
        }
    }
}

impl ModelRef {
    fn collect_issues(
        &self,
        path: &str,
        record_key: Option<&str>,
        issues: &mut Vec<ValidationIssue>,
    ) {
        if self.collection.is_empty() {
            push_issue(
                issues,
                ValidationCode::MissingField,
                record_key,
                format!("{path}.collection"),
                "model collection must not be empty",
            );
        }
        if let Some(field) = &self.field {
            if field.is_empty() {
                push_issue(
                    issues,
                    ValidationCode::MissingField,
                    record_key,
                    format!("{path}.field"),
                    "model field must not be empty when present",
                );
            }
        }
    }
}

impl Coordinates {
    fn collect_issues(
        &self,
        path: &str,
        record_key: Option<&str>,
        issues: &mut Vec<ValidationIssue>,
    ) {
        for (axis, value) in [
            ("scene", &self.scene),
            ("factor", &self.factor),
            ("function", &self.function),
        ] {
            if let Some(value) = value {
                if value.is_empty() {
                    push_issue(
                        issues,
                        ValidationCode::InvalidCoordinates,
                        record_key,
                        format!("{path}.{axis}"),
                        "coordinate axes must not be empty when present",
                    );
                }
            }
        }
    }
}

impl MappingGap {
    fn collect_issues(
        &self,
        path: &str,
        record_key: Option<&str>,
        issues: &mut Vec<ValidationIssue>,
    ) {
        if self.record_key.is_empty() {
            push_issue(
                issues,
                ValidationCode::MissingField,
                record_key,
                format!("{path}.record_key"),
                "gap record_key must not be empty",
            );
        }
        if self.field_path.is_empty() {
            push_issue(
                issues,
                ValidationCode::MissingField,
                record_key,
                format!("{path}.field_path"),
                "gap field_path must not be empty",
            );
        }
        for (index, candidate) in self.candidates.iter().enumerate() {
            if candidate.is_empty() {
                push_issue(
                    issues,
                    ValidationCode::MissingField,
                    record_key,
                    format!("{path}.candidates[{index}]"),
                    "gap candidates must not be empty",
                );
            }
        }
    }
}

impl SemanticBinding {
    fn collect_issues(&self, path: &str, record_key: &str, issues: &mut Vec<ValidationIssue>) {
        for (index, target) in self.targets.iter().enumerate() {
            target.collect_issues(
                &format!("{path}.targets[{index}]"),
                Some(record_key),
                issues,
            );
        }
        self.coordinates
            .collect_issues(&format!("{path}.coordinates"), Some(record_key), issues);
        for (index, evidence) in self.evidence.iter().enumerate() {
            evidence.collect_issues(
                &format!("{path}.evidence[{index}]"),
                Some(record_key),
                issues,
            );
        }
        for (index, gap) in self.gaps.iter().enumerate() {
            gap.collect_issues(&format!("{path}.gaps[{index}]"), Some(record_key), issues);
        }

        match self.status {
            BindingStatus::Bound => {
                if self.targets.is_empty() {
                    push_issue(
                        issues,
                        ValidationCode::MissingField,
                        Some(record_key),
                        format!("{path}.targets"),
                        "bound records require at least one model target",
                    );
                }
                if self.evidence.is_empty() {
                    push_issue(
                        issues,
                        ValidationCode::MissingEvidence,
                        Some(record_key),
                        format!("{path}.evidence"),
                        "bound records require model evidence",
                    );
                }
                if !self.gaps.is_empty() {
                    push_issue(
                        issues,
                        ValidationCode::BlockingGap,
                        Some(record_key),
                        format!("{path}.gaps"),
                        "bound records must not carry mapping gaps",
                    );
                }
            }
            BindingStatus::Partial | BindingStatus::Unresolved | BindingStatus::Rejected => {
                if self.gaps.is_empty() {
                    push_issue(
                        issues,
                        ValidationCode::BindingStatusMismatch,
                        Some(record_key),
                        format!("{path}.gaps"),
                        "non-bound records must disclose mapping gaps",
                    );
                }
            }
        }
    }
}

impl FieldBinding {
    fn collect_issues(
        &self,
        path: &str,
        record_key: &str,
        status: &BindingStatus,
        issues: &mut Vec<ValidationIssue>,
    ) {
        self.field
            .collect_issues(&format!("{path}.field"), Some(record_key), issues);
        if self.field.field.is_none() {
            push_issue(
                issues,
                ValidationCode::MissingField,
                Some(record_key),
                format!("{path}.field.field"),
                "field bindings must name a model field",
            );
        }
        self.value
            .collect_issues(&format!("{path}.value"), Some(record_key), issues);
        for (index, evidence) in self.evidence.iter().enumerate() {
            evidence.collect_issues(
                &format!("{path}.evidence[{index}]"),
                Some(record_key),
                issues,
            );
        }
        if *status == BindingStatus::Bound && self.evidence.is_empty() {
            push_issue(
                issues,
                ValidationCode::MissingEvidence,
                Some(record_key),
                format!("{path}.evidence"),
                "bound field bindings require model evidence",
            );
        }
    }
}

impl RelationBinding {
    fn collect_issues(
        &self,
        path: &str,
        record_key: &str,
        status: &BindingStatus,
        issues: &mut Vec<ValidationIssue>,
    ) {
        if self.relation.is_empty() {
            push_issue(
                issues,
                ValidationCode::MissingField,
                Some(record_key),
                format!("{path}.relation"),
                "relation name must not be empty",
            );
        }
        if self.targets.is_empty() {
            push_issue(
                issues,
                ValidationCode::MissingField,
                Some(record_key),
                format!("{path}.targets"),
                "relation targets must not be empty",
            );
        }
        for (index, target) in self.targets.iter().enumerate() {
            target.collect_issues(
                &format!("{path}.targets[{index}]"),
                Some(record_key),
                issues,
            );
        }
        for (index, evidence) in self.evidence.iter().enumerate() {
            evidence.collect_issues(
                &format!("{path}.evidence[{index}]"),
                Some(record_key),
                issues,
            );
        }
        if *status == BindingStatus::Bound && self.evidence.is_empty() {
            push_issue(
                issues,
                ValidationCode::MissingEvidence,
                Some(record_key),
                format!("{path}.evidence"),
                "bound relation bindings require model evidence",
            );
        }
    }
}

impl TypedValue {
    fn collect_issues(
        &self,
        path: &str,
        record_key: Option<&str>,
        issues: &mut Vec<ValidationIssue>,
    ) {
        let invalid = |issues: &mut Vec<ValidationIssue>, message: &str| {
            push_issue(
                issues,
                ValidationCode::InvalidValue,
                record_key,
                path,
                message,
            );
        };
        match self {
            Self::String(_) | Self::Boolean(_) | Self::Null => {}
            Self::Integer(value) => {
                if value.is_empty() || value.parse::<i128>().is_err() {
                    invalid(issues, "integer values must be a signed decimal string");
                }
            }
            Self::Decimal(value) => {
                if !is_decimal(value) {
                    invalid(issues, "decimal values must be a plain decimal string");
                }
            }
            Self::Date(value) => {
                if chrono::NaiveDate::parse_from_str(value, "%Y-%m-%d").is_err() {
                    invalid(issues, "date values must use YYYY-MM-DD");
                }
            }
            Self::Timestamp(value) => {
                if chrono::DateTime::parse_from_rfc3339(value).is_err() {
                    invalid(issues, "timestamp values must be RFC 3339");
                }
            }
            Self::Id(value) => {
                if value.is_empty() {
                    invalid(issues, "identifier values must not be empty");
                }
            }
            Self::StringList(values) => {
                if values.iter().any(|value| value.is_empty()) {
                    invalid(issues, "string list values must not be empty");
                }
            }
            Self::DecimalList(values) => {
                if values.iter().any(|value| !is_decimal(value)) {
                    invalid(issues, "decimal list values must be plain decimal strings");
                }
            }
        }
    }
}

impl ExternalValue {
    fn collect_issues(
        &self,
        path: &str,
        record_key: Option<&str>,
        issues: &mut Vec<ValidationIssue>,
    ) {
        let invalid = |issues: &mut Vec<ValidationIssue>, message: &str| {
            push_issue(
                issues,
                ValidationCode::InvalidValue,
                record_key,
                path,
                message,
            );
        };
        match self {
            Self::String(_) | Self::Boolean(_) | Self::Null => {}
            Self::Integer(value) => {
                if value.is_empty() || value.parse::<i128>().is_err() {
                    invalid(issues, "integer values must be a signed decimal string");
                }
            }
            Self::Decimal(value) => {
                if !is_decimal(value) {
                    invalid(issues, "decimal values must be a plain decimal string");
                }
            }
            Self::Id(value) => {
                if value.is_empty() {
                    invalid(issues, "identifier values must not be empty");
                }
            }
            Self::StringList(values) => {
                if values.iter().any(|value| value.is_empty()) {
                    invalid(issues, "string list values must not be empty");
                }
            }
        }
    }
}

fn is_decimal(value: &str) -> bool {
    let value = value.strip_prefix('-').unwrap_or(value);
    if value.is_empty() {
        return false;
    }
    let mut parts = value.split('.');
    let Some(integer) = parts.next() else {
        return false;
    };
    let fraction = parts.next();
    if parts.next().is_some() {
        return false;
    }
    if integer.is_empty() || !integer.bytes().all(|byte| byte.is_ascii_digit()) {
        return false;
    }
    match fraction {
        Some(fraction) => {
            !fraction.is_empty() && fraction.bytes().all(|byte| byte.is_ascii_digit())
        }
        None => true,
    }
}

fn inheritance_cycle(concepts: &[SnapshotConcept]) -> Option<String> {
    let mut parents: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for concept in concepts {
        parents.insert(concept.name.clone(), concept.parents.clone());
    }
    let mut state: BTreeMap<String, u8> = BTreeMap::new();
    for name in parents.keys() {
        if let Some(cycle) = visit_concept(name, &parents, &mut state) {
            return Some(cycle);
        }
    }
    None
}

fn visit_concept(
    name: &str,
    parents: &BTreeMap<String, Vec<String>>,
    state: &mut BTreeMap<String, u8>,
) -> Option<String> {
    match state.get(name).copied() {
        Some(1) => return Some(name.to_owned()),
        Some(2) => return None,
        _ => {}
    }
    state.insert(name.to_owned(), 1);
    if let Some(parent_names) = parents.get(name) {
        for parent in parent_names {
            if let Some(cycle) = visit_concept(parent, parents, state) {
                return Some(format!("{name} -> {cycle}"));
            }
        }
    }
    state.insert(name.to_owned(), 2);
    None
}

// ---------------------------------------------------------------------------
// Read-only ontology graph projection
// ---------------------------------------------------------------------------

/// Graph lens rendered by the ontology graph workbench.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum GraphLens {
    /// Approved semantic concepts and terms only.
    Semantic,
    /// Live declaration structure (object space and inheritance); the default lens.
    #[default]
    Metadata,
    /// Cross-layer mapping between live declarations and published artefacts.
    Mapping,
}

/// Requested graph extent.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum GraphMode {
    /// Budgeted overview of the whole lens; the default mode.
    #[default]
    Overview,
    /// Bounded neighbourhood around one seed node.
    Neighborhood,
}

/// Plane a graph fact was read from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum GraphSourcePlane {
    /// Live declaration face (`isahl_meta`).
    Live,
    /// Published snapshot, relation-index or semantic-index artefacts.
    Published,
    /// Approved ontology semantics.
    Approved,
    /// Ontology contract (coordinates, derivation contracts).
    Contract,
}

/// How an edge or node relates to declared facts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum GraphDerivation {
    /// A single declared fact.
    None,
    /// A visual roll-up that carries counts, not one declaration.
    Aggregate,
    /// A fact read in the reverse of its storage direction.
    Inverse,
    /// A layout-only edge with no factual authority.
    Layout,
}

/// Freshness of the composed graph sources.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum GraphFreshness {
    /// Every required source was read and is current.
    Fresh,
    /// A source is older than its known revision.
    Stale,
    /// Availability or version could not be established.
    Unknown,
}

/// Storage direction of one reference declaration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum GraphStorage {
    /// Key column on the declaring (source) collection.
    LocalKey,
    /// Array column on the declaring (source) collection.
    LocalArray,
    /// Key column on the target collection (reverse storage).
    TargetKey,
    /// Junction collection carrying both key ends.
    Junction,
}

/// Cross-layer presence of a node/edge in the composed projection.
///
/// Only `not-in-*` values assert the fact is absent from the other side; when
/// that side was not loaded (or is unavailable) the value is `unknown`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum GraphPresence {
    /// The fact exists on every loaded side.
    #[default]
    Present,
    /// The fact exists in published artefacts but not in live declarations.
    NotInLive,
    /// The fact exists in live declarations but not in the published snapshot.
    NotInPublished,
    /// Presence on the other side could not be established.
    Unknown,
}

/// Seed kind that was confirmed absent on one side of a composed graph.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum GraphSeedKind {
    /// Collection seed absent: the whole seed scope is empty on that side.
    Collection,
    /// Field seed absent: only that field is absent; unrelated facts are unknown.
    Field,
    /// Relation seed absent: only that relation is absent.
    Relation,
}

/// One approved semantic binding carried by a projection.
///
/// A complete side channel: it is independent of graph kind filters and page budgets,
/// so semantic-lens filtering never derives bindings from a filtered edge page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GraphSemanticBinding {
    /// Fully qualified collection carrying the approved binding.
    pub collection: String,
    /// Bound field name, when the binding is field-scoped.
    pub field: Option<String>,
    /// Approved term name, when present.
    pub term: Option<String>,
    /// Fully qualified ancestor collections (inheritance closure).
    pub ancestors: Vec<String>,
    /// Provenance entries.
    pub sources: Vec<GraphSourceRef>,
}

/// One provenance entry of a node or edge.
///
/// A single-fact element carries exactly one entry; a cross-layer composed node
/// carries one entry per contributing plane. No entry may overwrite another.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GraphSourceRef {
    /// Plane this fact came from.
    pub plane: GraphSourcePlane,
    /// Fully qualified collection the fact belongs to, when the fact is table-scoped.
    pub table: Option<String>,
    /// Logical field name, when the fact is field-scoped.
    pub field: Option<String>,
    /// Declaration or contract path that carries the fact.
    pub config_path: Option<String>,
    /// Observation timestamp of the live face; display only, never a cursor identity.
    pub observed_at: Option<String>,
    /// Model version of the published snapshot the fact came from.
    pub model_version: Option<String>,
    /// Package id of the published artefact the fact came from.
    pub package_id: Option<String>,
}

/// Versions and freshness of every source composed into one projection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GraphSourceVersions {
    /// Content revision fingerprint of the live declaration face.
    ///
    /// Cursor identity uses this value, never [`Self::live_observed_at`].
    pub live_revision: Option<String>,
    /// Live observation timestamp; display only and excluded from cursor identity.
    pub live_observed_at: Option<String>,
    /// Model version of the published snapshot.
    pub snapshot_model_version: Option<String>,
    /// Package id of the published snapshot.
    pub snapshot_package_id: Option<String>,
    /// Published relation-index version.
    pub relation_index_version: Option<String>,
    /// Published semantic-index version.
    pub semantic_index_version: Option<String>,
    /// Roll-up freshness of the composed sources.
    pub freshness: GraphFreshness,
}

/// One declaration-driven node of the projection.
///
/// Node identity is always a string; the `kind` tag is the JSON discriminator.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum GraphNode {
    /// Layout/filter grouping derived from declaration category.
    Category(GraphCategoryNode),
    /// Object-space collection (live declaration or published concept).
    Collection(GraphCollectionNode),
    /// Declared field, owned by its declaring collection.
    Field(GraphFieldNode),
    /// Published relation or explicit reference declaration.
    Relation(GraphRelationNode),
    /// Scene/factor/function coordinate capability.
    CoordinateAxis(GraphCoordinateAxisNode),
    /// Approved semantic term.
    SemanticTerm(GraphSemanticTermNode),
    /// Explicit enumeration value of a field or semantic binding.
    EnumValue(GraphEnumValueNode),
    /// A real target that is missing from the declaration face.
    ///
    /// Never used for unloaded or budget-truncated nodes.
    Unresolved(GraphUnresolvedNode),
}

/// Category node: `category:{name}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GraphCategoryNode {
    /// Stable node id (`category:{name}`).
    pub id: String,
    /// Declared category name.
    pub name: String,
    /// Provenance entries.
    pub sources: Vec<GraphSourceRef>,
    /// Cross-layer presence; `None` on single-plane projections that predate composition.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub presence: Option<GraphPresence>,
}

/// Collection node: `collection:isahl.<table>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GraphCollectionNode {
    /// Stable node id (`collection:isahl.<table>`).
    pub id: String,
    /// Fully qualified collection name (`schema.table`).
    pub table: String,
    /// Display title, when the declaration carries one.
    pub title: Option<String>,
    /// Declared category, when one is assigned.
    pub category: Option<String>,
    /// Whether the collection is a leaf (folded as `+N leaves` in overview).
    pub is_leaf: bool,
    /// Number of leaf descendants folded under a non-leaf overview node.
    ///
    /// `Some` only in overview for non-leaf collections; `None` in neighbourhood.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub leaf_count: Option<usize>,
    /// Provenance entries.
    pub sources: Vec<GraphSourceRef>,
    /// Cross-layer presence; `None` on single-plane projections that predate composition.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub presence: Option<GraphPresence>,
}

/// Field node: `field:<declaring-table>:<logical-name>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GraphFieldNode {
    /// Stable node id (`field:<declaring-table>:<logical-name>`).
    pub id: String,
    /// Declaring collection the field belongs to (the inheritance ancestor, not a copy).
    pub table: String,
    /// Logical field name.
    pub name: String,
    /// Declared data type, when present.
    pub data_type: Option<String>,
    /// Whether the field is required.
    pub is_required: bool,
    /// Ancestor that declares this field, when the node is reached by inheritance.
    pub inherited_from: Option<String>,
    /// Provenance entries.
    pub sources: Vec<GraphSourceRef>,
    /// Cross-layer presence; `None` on single-plane projections that predate composition.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub presence: Option<GraphPresence>,
}

/// Relation node: relation name or normalised junction/endpoint key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GraphRelationNode {
    /// Stable node id.
    pub id: String,
    /// Relation name as declared.
    pub name: String,
    /// Relation mechanism (`qk`/`sk`/`fk`/`ck`/`tk`/`lk`/`lv`/`dk`/`r`/`rr`).
    pub mechanism: String,
    /// Declared cardinality name; it does not prove function-uniqueness.
    pub card: Option<String>,
    /// Junction collection carrying a bridge relation, when the relation is bridged.
    pub junction_table: Option<String>,
    /// Physical key of the left/source end on the declaring collection.
    pub left_key: String,
    /// Physical key of the right/target end.
    pub right_key: String,
    /// Physical left-end column inside the junction collection.
    pub junction_left_key: Option<String>,
    /// Physical right-end column inside the junction collection.
    pub junction_right_key: Option<String>,
    /// Local key on the declaring collection, when the storage is array- or target-key based.
    pub local_key: Option<String>,
    /// Physical key on the target collection, when the storage is reverse.
    pub target_key: Option<String>,
    /// Declared dual relation names kept alongside this visual relation.
    pub dual_names: Vec<String>,
    /// Provenance entries.
    pub sources: Vec<GraphSourceRef>,
    /// Cross-layer presence; `None` on single-plane projections that predate composition.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub presence: Option<GraphPresence>,
}

/// Coordinate-axis node: `axis:scene|factor|function`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GraphCoordinateAxisNode {
    /// Stable node id (`axis:{axis}`).
    pub id: String,
    /// The coordinate axis this node represents.
    pub axis: CoordinateAxis,
    /// Provenance entries.
    pub sources: Vec<GraphSourceRef>,
    /// Cross-layer presence; `None` on single-plane projections that predate composition.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub presence: Option<GraphPresence>,
}

/// Semantic-term node: stable term id, or the binding scope key when no id exists.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GraphSemanticTermNode {
    /// Stable node id.
    pub id: String,
    /// Preferred term label.
    pub term: String,
    /// Term definition, when approved.
    pub definition: Option<String>,
    /// Approved synonyms.
    pub synonyms: Vec<String>,
    /// All approved business-term names and their synonyms attached to this binding.
    ///
    /// Search-only aliases: the node identity remains the binding scope, and these
    /// names MUST NOT be treated as independent semantic bindings.
    #[serde(default)]
    pub aliases: Vec<String>,
    /// Provenance entries.
    pub sources: Vec<GraphSourceRef>,
    /// Cross-layer presence; `None` on single-plane projections that predate composition.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub presence: Option<GraphPresence>,
}

/// Enumeration-value node: field or semantic binding scope key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GraphEnumValueNode {
    /// Stable node id.
    pub id: String,
    /// Wire value carried as a string.
    pub value: String,
    /// Display label, when the declaration carries one.
    pub label: Option<String>,
    /// Provenance entries.
    pub sources: Vec<GraphSourceRef>,
    /// Cross-layer presence; `None` on single-plane projections that predate composition.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub presence: Option<GraphPresence>,
}

/// Unresolved node: a genuinely missing target, never a truncated or unloaded node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GraphUnresolvedNode {
    /// Stable node id (the missing key).
    pub id: String,
    /// Machine-readable reason code for the missing declaration.
    pub reason: String,
    /// Provenance entries of the declaration that points at the missing target.
    pub sources: Vec<GraphSourceRef>,
    /// Cross-layer presence; `None` on single-plane projections that predate composition.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub presence: Option<GraphPresence>,
}

/// Edge kind; the closed vocabulary of graph relations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum GraphEdgeKind {
    /// Category → collection (layout derivation).
    Contains,
    /// Child → parent; every parent of a multi-inheriting collection is kept.
    IsA,
    /// Collection → field.
    Declares,
    /// Declaring source → real target (`target_table` decides the target).
    Reference,
    /// Source side of a relation through its relation node.
    RelationLeft,
    /// Target side of a relation through its relation node.
    RelationRight,
    /// Relation → junction collection.
    StoredAs,
    /// Lifecycle collection → coordinate axis (capability only).
    HasAxis,
    /// Derived `_f_/_t_` field → `dk_function`.
    DerivedFrom,
    /// Field or collection → approved semantic term.
    DefinedBy,
    /// Field → explicit enumeration value.
    HasValue,
}

impl GraphEdgeKind {
    /// Retention priority of budgeted edge pages for `lens`; lower values are kept first.
    ///
    /// Each lens keeps its primary evidence first: metadata keeps the `is-a`
    /// skeleton, semantic keeps approved `defined-by` semantics, and mapping
    /// keeps reference/relation mechanism. The stable edge id breaks ties.
    pub const fn budget_priority(self, lens: GraphLens) -> u8 {
        match lens {
            GraphLens::Metadata => match self {
                Self::IsA => 0,
                Self::Contains => 1,
                Self::HasAxis => 2,
                Self::Declares => 3,
                Self::DefinedBy => 4,
                Self::Reference => 5,
                Self::RelationLeft | Self::RelationRight => 6,
                Self::StoredAs => 7,
                Self::DerivedFrom => 8,
                Self::HasValue => 9,
            },
            GraphLens::Semantic => match self {
                Self::DefinedBy => 0,
                Self::IsA => 1,
                Self::HasAxis => 2,
                Self::Contains => 3,
                Self::HasValue => 4,
                Self::Declares => 5,
                Self::DerivedFrom => 6,
                Self::Reference => 7,
                Self::RelationLeft | Self::RelationRight => 8,
                Self::StoredAs => 9,
            },
            GraphLens::Mapping => match self {
                Self::Reference => 0,
                Self::RelationLeft | Self::RelationRight => 1,
                Self::DefinedBy => 2,
                Self::IsA => 3,
                Self::Contains => 4,
                Self::HasAxis => 5,
                Self::Declares => 6,
                Self::StoredAs => 7,
                Self::HasValue => 8,
                Self::DerivedFrom => 9,
            },
        }
    }
}

/// One reference declaration carried by a `reference` edge.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GraphReference {
    /// Declared reference kind (`qk`/`sk`/`fk`/`ck`/`tk`/`lk`/`lv`/`dk`); a type, never the target.
    pub reference_kind: String,
    /// Where the physical key lives. `junction` points at a relation node, never at keys.
    pub storage: GraphStorage,
    /// Physical key column or array carrying the reference.
    pub physical_key: String,
    /// Fully qualified real target collection.
    pub target_table: String,
    /// Ancestor that declares this reference, when reached by inheritance.
    pub inherited_from: Option<String>,
}

/// One edge of the projection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GraphEdge {
    /// Stable edge id; carries the declaring field or relation name, never `(source,target,kind)` alone.
    pub id: String,
    /// Edge kind.
    pub kind: GraphEdgeKind,
    /// Source node id.
    pub source: String,
    /// Target node id.
    pub target: String,
    /// Display label for relation and reference edges.
    pub label: Option<String>,
    /// How this edge relates to declared facts.
    pub derivation: GraphDerivation,
    /// Reference payload, present on `reference` edges.
    ///
    /// Relation mechanism, cardinality and keys are carried by the relation node
    /// ([`GraphRelationNode`]), never duplicated on the edge.
    pub reference: Option<GraphReference>,
    /// Ancestor that declares this edge, when reached by inheritance.
    pub inherited_from: Option<String>,
    /// Provenance entries.
    pub sources: Vec<GraphSourceRef>,
    /// Cross-layer presence; `None` on single-plane projections that predate composition.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub presence: Option<GraphPresence>,
}

/// Deterministic ordering of budgeted edge pages for one lens.
///
/// [`GraphEdgeKind::budget_priority`] decides which edges survive truncation;
/// the stable edge id keeps the sequence reproducible and cursor-safe.
pub fn edge_budget_order(
    lens: GraphLens,
    left: &GraphEdge,
    right: &GraphEdge,
) -> std::cmp::Ordering {
    left.kind
        .budget_priority(lens)
        .cmp(&right.kind.budget_priority(lens))
        .then_with(|| left.id.cmp(&right.id))
}

/// Budget and continuation state of one projection page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GraphPage {
    /// Total node count; present only when the count is reliable.
    pub total_nodes: Option<usize>,
    /// Nodes returned in this page.
    pub returned_nodes: usize,
    /// Total edge count; present only when the count is reliable.
    pub total_edges: Option<usize>,
    /// Edges returned in this page.
    pub returned_edges: usize,
    /// Whether a server-side budget cut the page.
    pub truncated: bool,
    /// Opaque cursor for the next page; bound to query and source versions.
    pub next_cursor: Option<String>,
}

/// Read-only graph projection: a request-scoped composition of existing facts.
///
/// The projection owns no facts, is never persisted and is never a generator
/// input. Its [`Self::contract_version`] describes the DTO wire shape only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GraphProjection {
    /// DTO shape version; independent of any model or package version.
    pub contract_version: String,
    /// Lens this projection was produced for.
    pub lens: GraphLens,
    /// Extent this projection was produced for.
    pub mode: GraphMode,
    /// Seed node id, when the query was seeded.
    pub seed: Option<String>,
    /// Versions and freshness of every composed source.
    pub source_versions: GraphSourceVersions,
    /// Approved semantic bindings, independent of graph kind filters and page budgets.
    #[serde(default)]
    pub semantic_bindings: Vec<GraphSemanticBinding>,
    /// Total declared field declarations behind this projection, independent of
    /// semantic bindings and page/kind/category filters.
    ///
    /// This is the semantic-coverage denominator: it must never be derived from
    /// the projected field nodes or the binding count. `None` means the source
    /// did not provide a declared total; consumers must treat coverage as unknown
    /// rather than 0% or 100%.
    #[serde(default)]
    pub declared_fields: Option<u64>,
    /// Projected nodes.
    pub nodes: Vec<GraphNode>,
    /// Projected edges.
    pub edges: Vec<GraphEdge>,
    /// Budget and continuation state.
    pub page: GraphPage,
}

/// Bounded graph query.
///
/// Every field is optional on the wire; the defaults are the metadata lens in
/// overview mode with no limit.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct GraphQuery {
    /// Requested lens; defaults to [`GraphLens::Metadata`].
    pub lens: GraphLens,
    /// Requested extent; defaults to [`GraphMode::Overview`].
    pub mode: GraphMode,
    /// Seed node id, required by [`GraphMode::Neighborhood`].
    pub seed: Option<String>,
    /// Neighbourhood depth (1..=3), when the mode uses one.
    pub hops: Option<u8>,
    /// Comma-separated node/edge kind tag filter; absent keeps every kind.
    ///
    /// Carried as one string because the HTTP extractor is serde_urlencoded,
    /// which cannot fill a `Vec` from repeated keys; the provider splits and
    /// validates the values.
    pub kinds: Option<String>,
    /// Category filter; layout only.
    pub category: Option<String>,
    /// Opaque continuation cursor issued by a previous page.
    pub cursor: Option<String>,
    /// Node budget; absent means the server default (capped at 100).
    pub limit: Option<usize>,
}
