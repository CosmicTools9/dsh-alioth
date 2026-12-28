/**
 * Alioth skill-adapter orchestration primitives: adapter parsing, the
 * track/step state machine, gate checking, and file-backed run state. Pure
 * (no harness deps) so tests and future tool/skill wiring share one model.
 * @module @dsh-alioth/skill-alioth
 */

export {
  flowPlanToWire,
  flowPlanFromWire,
} from './flow-plan-wire.ts'

export {
  parseAdapterDocument,
  loadAdapter,
  parseRuntimeAllowedPrograms,
  validateAdapterStructure,
  type Adapter,
  type Step,
  type StepGate,
  type StepPhase,
  type StepSchema,
  type Track,
} from './adapter.ts'
export {
  initialRunState,
  currentStep,
  completeCurrentStep,
  type RunPosition,
  type RunState,
  type RunTransition,
} from './state.ts'
export {
  checkGate,
  checkStepGates,
  type GateContext,
  type GateResult,
  type GateStatus,
  type ProgramResult,
  type ProgramRunner,
} from './gates.ts'
export {
  unreachableGatePrograms,
  GATE_PROGRAM_WHITELIST,
  isAllowedGateProgram,
  type UnreachableGateProgram,
} from './gate-programs.ts'
export { loadRun, readRun, saveRun, runMetaFor, type RunMeta, type RunRecord } from './workspace.ts'
export {
  adapterTemplateVarNames,
  deriveTemplateVariables,
  describeUnresolvedVariables,
  readFlowPlanCandidates,
  scaffoldPreconditionError,
  type DeriveVariablesInput,
  type DeriveVariablesResult,
  type FlowPlanCandidates,
} from './variables.ts'
export {
  precheckStepInputs,
  resolveInputTemplate,
  stepInputExists,
  type StepInputPrecheckInput,
  type StepInputPrecheckResult,
} from './step-inputs.ts'
export {
  checkKnowledgeSourceDrift,
  getKnowledgeManifest,
  listKnowledgeCatalog,
  readKnowledgeDoc,
  IRON_RULES_TEXT,
} from './knowledge.ts'
export {
  ADAPTER_TOOL_TO_DSH,
  ADAPTER_TOOL_VOCABULARY,
  MANUAL_ADAPTER_TOOLS,
  manualToolSurface,
  missingToolSurface,
  type ManualTool,
  type MissingTool,
} from './mapping.ts'
export {
  EVIDENCE_HEAD_LIMIT,
  REGISTERED_RULE_IDS,
  RULE_PREFIX,
  formatRepairError,
  repairContractFor,
  ruleIdFromError,
  type FailureKind,
  type RepairClass,
  type RepairContract,
} from './repair.ts'
export {
  MAX_REPEAT_CALL,
  MAX_REPEAT_ERROR,
  RetryBudget,
  callSignature,
  errorSignature,
  type RetryBudgetOptions,
  type RetryDecision,
  type WallSignal,
} from './retry-budget.ts'
export {
  createProgramRunner,
  bunAvailable,
  isFrontendNpxGate,
  frontendGateDirectory,
  resolveOntologyMappingBinary,
  ONTOLOGY_MAPPING_GATE_PROGRAM,
  type ProgramRunnerOptions,
} from './bun.ts'
export {
  validateCoordinates,
  validateEntitySpec,
  validateMappedColumn,
  LOCAL_KEYS_BY_TABLE as physicalLocalKeys,
  ROOT_COLUMNS as physicalRootColumns,
  PHYSICAL_TABLE_PARENTS as physicalTableParents,
  type PhysicalColumnIndex,
  type CoordinatesSpec,
  type EntitySpec,
  type FieldSpec,
  type ReferenceSpec,
  type RegistryView,
  type ValidationIssue,
} from './entity-validate.ts'
export {
  buildE2eReport,
  writeE2eReport,
  E2E_REPORT_SCHEMA_VERSION,
  type E2eCheck,
  type E2eReport,
} from './e2e-report.ts'
export {
  buildEntityProvenanceEntry,
  buildModelRequestBundle,
  deliverModelRequestsOverHttp,
  listMissingLocalProvenance,
  provenanceLedgerPath,
  readEntityProvenanceLedger,
  reconcileLandedProvenance,
  recordEntityProvenance,
  toCreateModelRequestBody,
  writeEntityProvenanceLedger,
  bareTableName,
  type EntityProvenanceEntry,
  type EntityProvenanceLedger,
  type ModelRequestDocument,
  type ModelRequestBundleManifest,
  type CollectionCreatePayload,
  type FieldCreatePayload,
  type HttpDeliveryResult,
} from './entity-provenance.ts'
export { appPrototypeRel, prototypePreviewUrl } from './prototype-url.ts'
export {
  syncContentRootCargoMembers,
  syncContentRootFrontendSupply,
  ensureStagedFrameworkLinks,
  ensureRealNodeModulesDir,
  DEFAULT_STAGED_FRONTEND_ROOT,
  STAGED_FRONTEND_PACKAGES,
  type ContentWorkspaceOptions,
  type FrontendSupplySyncResult,
} from './content-workspace.ts'
