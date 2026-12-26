#![allow(dead_code)]

use std::collections::BTreeMap;

use runtime_contract::exchange::{
    sha256_hex, BindingStatus, BoundPackage, BoundRecord, BusinessRecord, BusinessRecordProfile,
    Citation, Coordinates, Document, DocumentLocator, DocumentProfile, Evidence, ExchangeAct,
    ExchangeActState, ExchangeDirection, ExchangeProvenance, ExternalPackage, ExternalPhase,
    ExternalRecord, ExternalValue, FieldBinding, KnowledgeCandidate, KnowledgeCandidateProfile,
    KnowledgeUnit, KnowledgeUnitProfile, MappingGap, MappingGapReason, ModelRef, ModelSnapshot,
    Producer, ProviderRecord, ProviderRecordProfile, RawRef, RelationBinding, RelationMechanism,
    SemanticBinding, SnapshotConcept, SnapshotField, SnapshotRelation, SnapshotSemantic,
    SourceGrade, SourceRef, TypedValue, CONTRACT_VERSION,
};

pub fn producer() -> Producer {
    Producer {
        name: "fixture-mapper".to_owned(),
        version: "1.0.0".to_owned(),
    }
}

pub fn source(external_id: &str) -> SourceRef {
    SourceRef {
        system: "fixture-erp".to_owned(),
        object_type: "customer".to_owned(),
        external_id: external_id.to_owned(),
        uri: Some(format!("https://fixture.test/customers/{external_id}")),
    }
}

pub fn locator() -> DocumentLocator {
    DocumentLocator {
        uri: "https://fixture.test/docs/1".to_owned(),
        page: Some(1),
        section: Some("1.1".to_owned()),
        char_start: Some(0),
        char_end: Some(5),
    }
}

pub fn hash(text: &str) -> String {
    sha256_hex(text.as_bytes())
}

pub fn raw_ref(payload: &str) -> RawRef {
    RawRef {
        media_type: "text/plain".to_owned(),
        sha256: hash(payload),
        locator: locator(),
        inline_payload: Some(payload.to_owned()),
    }
}

pub fn evidence() -> Evidence {
    Evidence {
        source: source("c-1"),
        raw_ref: Some(raw_ref("hello")),
        extractor: Some(producer()),
        content_hash: Some(hash("hello")),
        source_grade: SourceGrade::External,
        confidence: Some(0.9),
    }
}

pub fn provider_record(key: &str) -> ProviderRecord {
    ProviderRecord {
        profile: ProviderRecordProfile::ProviderRecord,
        record_key: key.to_owned(),
        idempotency_key: format!("idem-{key}"),
        source: source(key),
        fields: BTreeMap::from([
            ("id".to_owned(), ExternalValue::Id("42".to_owned())),
            (
                "amount".to_owned(),
                ExternalValue::Decimal("12.30".to_owned()),
            ),
            ("name".to_owned(), ExternalValue::String("Acme".to_owned())),
        ]),
        revision: None,
        raw_ref: Some(raw_ref("hello")),
        content_hash: None,
        observed_at: Some("2026-01-02T03:04:05Z".to_owned()),
    }
}

pub fn document(key: &str) -> Document {
    Document {
        profile: DocumentProfile::Document,
        record_key: key.to_owned(),
        idempotency_key: format!("idem-{key}"),
        source: source(key),
        raw_ref: raw_ref("hello"),
        title: Some("Policy".to_owned()),
        content_hash: hash("hello"),
        extractor: producer(),
    }
}

pub fn citation() -> Citation {
    Citation {
        source: source("doc-1"),
        locator: locator(),
        quote: Some("hello".to_owned()),
    }
}

pub fn knowledge_candidate(key: &str) -> KnowledgeCandidate {
    KnowledgeCandidate {
        profile: KnowledgeCandidateProfile::KnowledgeCandidate,
        record_key: key.to_owned(),
        idempotency_key: format!("idem-{key}"),
        source: source(key),
        code: "fixture.law.001".to_owned(),
        title: "Fixture rule".to_owned(),
        body: "hello".to_owned(),
        content_hash: hash("hello"),
        parent_code: None,
        previous_key: None,
        citations: vec![citation()],
        evidence: vec![evidence()],
        level: Some("national".to_owned()),
        jurisdiction: Some("CN".to_owned()),
        raw_ref: Some(raw_ref("hello")),
    }
}

pub fn external_package() -> ExternalPackage {
    ExternalPackage {
        contract_version: CONTRACT_VERSION.to_owned(),
        model_version: None,
        bound_package_id: None,
        package_id: "external-pkg-1".to_owned(),
        phase: ExternalPhase::Observed,
        producer: producer(),
        records: vec![
            ExternalRecord::ProviderRecord(provider_record("r-1")),
            ExternalRecord::Document(document("doc-1")),
            ExternalRecord::KnowledgeCandidate(knowledge_candidate("k-1")),
        ],
    }
}

pub fn semantic_binding() -> SemanticBinding {
    SemanticBinding {
        status: BindingStatus::Bound,
        targets: vec![ModelRef {
            collection: "customer".to_owned(),
            field: None,
        }],
        coordinates: Coordinates {
            scene: Some("sales".to_owned()),
            factor: Some("order".to_owned()),
            function: Some("create".to_owned()),
        },
        evidence: vec![evidence()],
        gaps: Vec::new(),
    }
}

pub fn field_binding() -> FieldBinding {
    FieldBinding {
        field: ModelRef {
            collection: "customer".to_owned(),
            field: Some("name".to_owned()),
        },
        value: TypedValue::String("Acme".to_owned()),
        evidence: vec![evidence()],
    }
}

pub fn relation_binding() -> RelationBinding {
    RelationBinding {
        relation: "customer_orders".to_owned(),
        targets: vec![ModelRef {
            collection: "order".to_owned(),
            field: None,
        }],
        mechanism: RelationMechanism::Fk,
        evidence: vec![evidence()],
    }
}

pub fn business_record(key: &str) -> BusinessRecord {
    BusinessRecord {
        profile: BusinessRecordProfile::BusinessRecord,
        record_key: key.to_owned(),
        observed_package_id: "external-pkg-1".to_owned(),
        external_record_key: "r-1".to_owned(),
        binding: semantic_binding(),
        fields: vec![field_binding()],
        relations: vec![relation_binding()],
    }
}

pub fn knowledge_unit(key: &str) -> KnowledgeUnit {
    KnowledgeUnit {
        profile: KnowledgeUnitProfile::KnowledgeUnit,
        record_key: key.to_owned(),
        observed_package_id: "external-pkg-1".to_owned(),
        external_record_key: "k-1".to_owned(),
        binding: semantic_binding(),
        code: "fixture.law.001".to_owned(),
        title: "Fixture rule".to_owned(),
        body: "hello".to_owned(),
        content_hash: hash("hello"),
        parent_code: None,
        previous_key: None,
        citations: vec![citation()],
        fields: vec![field_binding()],
    }
}

pub fn bound_package() -> BoundPackage {
    BoundPackage {
        contract_version: CONTRACT_VERSION.to_owned(),
        model_version: "2026.12.1".to_owned(),
        package_id: "bound-pkg-1".to_owned(),
        producer: producer(),
        observed_package_id: "external-pkg-1".to_owned(),
        records: vec![
            BoundRecord::BusinessRecord(business_record("r-1")),
            BoundRecord::KnowledgeUnit(knowledge_unit("k-1")),
        ],
    }
}

pub fn gap(reason: MappingGapReason) -> MappingGap {
    MappingGap {
        record_key: "r-1".to_owned(),
        field_path: "fields.scene".to_owned(),
        reason,
        candidates: vec!["sales".to_owned()],
    }
}

pub fn exchange_act() -> ExchangeAct {
    ExchangeAct {
        contract_version: CONTRACT_VERSION.to_owned(),
        exchange_id: "exchange-1".to_owned(),
        idempotency_key: "idem-exchange-1".to_owned(),
        content_hash: hash("exchange"),
        namespace: "fixture-ns".to_owned(),
        direction: ExchangeDirection::Inbound,
        state: ExchangeActState::Observed,
        model_version: None,
        producer: producer(),
        consumer: None,
        observed_package_id: Some("external-pkg-1".to_owned()),
        bound_package_id: None,
        projected_package_id: None,
        binding_status: None,
        gaps: Vec::new(),
        provenance: ExchangeProvenance {
            source_refs: vec![source("r-1")],
            evidence: Vec::new(),
        },
    }
}

pub fn snapshot() -> ModelSnapshot {
    ModelSnapshot {
        contract_version: CONTRACT_VERSION.to_owned(),
        model_version: "2026.12.1".to_owned(),
        package_id: "snapshot-1".to_owned(),
        producer: producer(),
        concepts: vec![
            SnapshotConcept {
                name: "customer".to_owned(),
                table: "customer".to_owned(),
                parents: Vec::new(),
                fields: vec![SnapshotField {
                    name: "name".to_owned(),
                    data_type: "text".to_owned(),
                    nullable: false,
                }],
            },
            SnapshotConcept {
                name: "vip_customer".to_owned(),
                table: "vip_customer".to_owned(),
                parents: vec!["customer".to_owned()],
                fields: vec![SnapshotField {
                    name: "tier".to_owned(),
                    data_type: "text".to_owned(),
                    nullable: true,
                }],
            },
        ],
        relations: vec![SnapshotRelation {
            name: "customer_orders".to_owned(),
            from: ModelRef {
                collection: "customer".to_owned(),
                field: None,
            },
            to: ModelRef {
                collection: "order".to_owned(),
                field: None,
            },
            mechanism: RelationMechanism::Fk,
        }],
        semantics: vec![SnapshotSemantic {
            target: ModelRef {
                collection: "customer".to_owned(),
                field: Some("name".to_owned()),
            },
            term: "customer_name".to_owned(),
        }],
        dimensions: vec![
            runtime_contract::exchange::CoordinateAxis::Scene,
            runtime_contract::exchange::CoordinateAxis::Factor,
            runtime_contract::exchange::CoordinateAxis::Function,
        ],
    }
}
