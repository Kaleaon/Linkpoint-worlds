//! Deterministic `.kkrieger`-inspired procedural generator for `.lpworld` recipes.
//!
//! Consumes the exact language-neutral `procedural` JSON schema specified in
//! `docs/WORLD-FORMAT.md` Section 11 (`world-format/.../Procedural.kt`), validates
//! safety budgets and DAG acyclicity, and synthesizes terrain heightfields,
//! procedural PBR surface materials, and modular architectural triangle meshes
//! deterministically from compact recipes.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BinaryHeap, HashMap, HashSet};
use std::fmt;

use serde::de::{self, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use thiserror::Error;

/// Hard safety and determinism limits matching `ProceduralLimits` in `world-format`.
pub struct ProceduralLimits;

impl ProceduralLimits {
    pub const CURRENT_VERSION: u32 = 1;
    pub const MAX_OPERATORS: usize = 256;
    pub const MAX_INPUTS_PER_OPERATOR: usize = 16;
    pub const MAX_PARAMS_PER_OPERATOR: usize = 64;
    pub const MAX_VEC_LENGTH: usize = 16;
    pub const MAX_STRING_PARAM_LENGTH: usize = 256;
    pub const MAX_ID_LENGTH: usize = 64;
    pub const MAX_VERTICES: usize = 2_000_000;
    pub const MAX_TEXTURE_RESOLUTION: usize = 2048;
    pub const MAX_INSTANCES: usize = 65_536;
    pub const MAX_OUTPUT_MESHES: usize = 256;
    pub const MAX_OUTPUT_MATERIALS: usize = 256;

    pub const DEFAULT_MAX_VERTICES: usize = 250_000;
    pub const DEFAULT_MAX_TEXTURE_RESOLUTION: usize = 256;
    pub const DEFAULT_MAX_INSTANCES: usize = 4_096;
    pub const DEFAULT_MAX_OPERATORS: usize = 128;

    pub const MIN_TERRAIN_RESOLUTION: u32 = 2;
    pub const MAX_EROSION_ITERATIONS: usize = 100_000;
    pub const MAX_TERRAIN_RESOLUTION: u32 = 512;
}

/// Canonical specification for one implemented procedural operator
/// (mirrored in `docs/procedural-operator-registry.json` and `world-format/.../Procedural.kt`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProceduralOperatorSpec {
    pub op: &'static str,
    pub kind: ProceduralOperatorKind,
    pub required_input_kinds: &'static [ProceduralOperatorKind],
    pub optional_input_kinds: &'static [ProceduralOperatorKind],
}

/// Canonical registry of all 9 procedural operators implemented in `worlds-core`.
pub const OPERATOR_REGISTRY: &[ProceduralOperatorSpec] = &[
    ProceduralOperatorSpec {
        op: "fbm_heightfield",
        kind: ProceduralOperatorKind::Terrain,
        required_input_kinds: &[],
        optional_input_kinds: &[],
    },
    ProceduralOperatorSpec {
        op: "ridged_multifractal",
        kind: ProceduralOperatorKind::Terrain,
        required_input_kinds: &[],
        optional_input_kinds: &[ProceduralOperatorKind::Terrain],
    },
    ProceduralOperatorSpec {
        op: "hydraulic_erosion",
        kind: ProceduralOperatorKind::Terrain,
        required_input_kinds: &[ProceduralOperatorKind::Terrain],
        optional_input_kinds: &[ProceduralOperatorKind::Terrain],
    },
    ProceduralOperatorSpec {
        op: "terrace_clamp",
        kind: ProceduralOperatorKind::Terrain,
        required_input_kinds: &[ProceduralOperatorKind::Terrain],
        optional_input_kinds: &[ProceduralOperatorKind::Terrain],
    },
    ProceduralOperatorSpec {
        op: "cellular_stone",
        kind: ProceduralOperatorKind::Material,
        required_input_kinds: &[],
        optional_input_kinds: &[],
    },
    ProceduralOperatorSpec {
        op: "weathered_timber",
        kind: ProceduralOperatorKind::Material,
        required_input_kinds: &[],
        optional_input_kinds: &[],
    },
    ProceduralOperatorSpec {
        op: "brushed_metal",
        kind: ProceduralOperatorKind::Material,
        required_input_kinds: &[],
        optional_input_kinds: &[],
    },
    ProceduralOperatorSpec {
        op: "modular_bastion",
        kind: ProceduralOperatorKind::Architecture,
        required_input_kinds: &[],
        optional_input_kinds: &[
            ProceduralOperatorKind::Terrain,
            ProceduralOperatorKind::Material,
        ],
    },
    ProceduralOperatorSpec {
        op: "column_arcade",
        kind: ProceduralOperatorKind::Architecture,
        required_input_kinds: &[],
        optional_input_kinds: &[
            ProceduralOperatorKind::Terrain,
            ProceduralOperatorKind::Material,
        ],
    },
];

/// Looks up an operator by `(kind, op)` in [`OPERATOR_REGISTRY`].
pub fn lookup_operator(
    kind: ProceduralOperatorKind,
    op: &str,
) -> Option<&'static ProceduralOperatorSpec> {
    OPERATOR_REGISTRY
        .iter()
        .find(|spec| spec.kind == kind && spec.op == op)
}

/// Looks up an operator by `op` name regardless of `kind`.
pub fn lookup_operator_by_name(op: &str) -> Option<&'static ProceduralOperatorSpec> {
    OPERATOR_REGISTRY.iter().find(|spec| spec.op == op)
}

fn supported_ops_csv(kind: ProceduralOperatorKind) -> String {
    OPERATOR_REGISTRY
        .iter()
        .filter(|s| s.kind == kind)
        .map(|s| format!("'{}'", s.op))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Category of a procedural generator operator node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProceduralOperatorKind {
    Terrain,
    Architecture,
    Material,
}

impl ProceduralOperatorKind {
    /// Canonical lowercase JSON name (`"terrain"`, `"architecture"`, `"material"`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Terrain => "terrain",
            Self::Architecture => "architecture",
            Self::Material => "material",
        }
    }
}

impl fmt::Display for ProceduralOperatorKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Language-neutral untagged parameter value matching `ProceduralParam` in `world-format`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ProceduralParam {
    Bool(bool),
    Num(f64),
    Str(String),
    Vec(Vec<f64>),
}

/// Optional explicit resource limits declared by a world's procedural recipe.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProceduralBudgets {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_vertices: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_texture_resolution: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_instances: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_operators: Option<usize>,
}

impl ProceduralBudgets {
    fn is_empty(&self) -> bool {
        self.max_vertices.is_none()
            && self.max_texture_resolution.is_none()
            && self.max_instances.is_none()
            && self.max_operators.is_none()
    }
}

/// Effective resolved resource budgets after applying engine defaults.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EffectiveBudgets {
    pub max_vertices: usize,
    pub max_texture_resolution: usize,
    pub max_instances: usize,
    pub max_operators: usize,
}

impl EffectiveBudgets {
    fn from_optional(budgets: Option<&ProceduralBudgets>) -> Self {
        Self {
            max_vertices: budgets
                .and_then(|b| b.max_vertices)
                .unwrap_or(ProceduralLimits::DEFAULT_MAX_VERTICES),
            max_texture_resolution: budgets
                .and_then(|b| b.max_texture_resolution)
                .unwrap_or(ProceduralLimits::DEFAULT_MAX_TEXTURE_RESOLUTION),
            max_instances: budgets
                .and_then(|b| b.max_instances)
                .unwrap_or(ProceduralLimits::DEFAULT_MAX_INSTANCES),
            max_operators: budgets
                .and_then(|b| b.max_operators)
                .unwrap_or(ProceduralLimits::DEFAULT_MAX_OPERATORS),
        }
    }
}

/// One typed node in a deterministic procedural generation DAG.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProceduralOperator {
    pub id: String,
    pub kind: ProceduralOperatorKind,
    pub op: String,
    #[serde(default)]
    pub inputs: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub params: BTreeMap<String, ProceduralParam>,
}

/// Output slot bindings mapping DAG node IDs to terrain, meshes, and materials.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProceduralOutputs {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terrain_heightmap: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub architecture_meshes: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub materials: BTreeMap<String, String>,
}

impl ProceduralOutputs {
    /// Returns `true` if at least one terrain, architecture, or material output is bound.
    pub fn has_any(&self) -> bool {
        self.terrain_heightmap.is_some()
            || !self.architecture_meshes.is_empty()
            || !self.materials.is_empty()
    }
}

fn default_version() -> u32 {
    ProceduralLimits::CURRENT_VERSION
}

fn default_seed() -> String {
    "0".to_string()
}

fn deserialize_seed<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    struct SeedVisitor;

    impl<'de> Visitor<'de> for SeedVisitor {
        type Value = String;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("a u64 decimal string or non-negative integer")
        }

        fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
            Ok(v.to_owned())
        }

        fn visit_string<E: de::Error>(self, v: String) -> Result<Self::Value, E> {
            Ok(v)
        }

        fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> {
            Ok(v.to_string())
        }

        fn visit_i64<E: de::Error>(self, v: i64) -> Result<Self::Value, E> {
            if v < 0 {
                return Err(E::custom(format!(
                    "procedural.seed must be non-negative, got {v}"
                )));
            }
            Ok((v as u64).to_string())
        }

        fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
            Ok(default_seed())
        }

        fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
            Ok(default_seed())
        }
    }

    deserializer.deserialize_any(SeedVisitor)
}

fn skip_empty_budgets(budgets: &Option<ProceduralBudgets>) -> bool {
    budgets.as_ref().is_none_or(ProceduralBudgets::is_empty)
}

fn skip_empty_outputs(outputs: &ProceduralOutputs) -> bool {
    !outputs.has_any()
}

/// Optional deterministic procedural generation recipe attached to `world.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProceduralSpec {
    #[serde(default = "default_version")]
    pub version: u32,
    #[serde(default = "default_seed", deserialize_with = "deserialize_seed")]
    pub seed: String,
    #[serde(default, skip_serializing_if = "skip_empty_budgets")]
    pub budgets: Option<ProceduralBudgets>,
    #[serde(default)]
    pub operators: Vec<ProceduralOperator>,
    #[serde(default, skip_serializing_if = "skip_empty_outputs")]
    pub outputs: ProceduralOutputs,
}

impl Default for ProceduralSpec {
    fn default() -> Self {
        Self {
            version: ProceduralLimits::CURRENT_VERSION,
            seed: default_seed(),
            budgets: None,
            operators: Vec::new(),
            outputs: ProceduralOutputs::default(),
        }
    }
}

impl ProceduralSpec {
    /// Parses a `ProceduralSpec` directly from a JSON string.
    pub fn from_json_str(json: &str) -> Result<Self, ProceduralError> {
        serde_json::from_str(json).map_err(|e| ProceduralError::JsonParse(e.to_string()))
    }

    /// Serializes this `ProceduralSpec` into canonical JSON (sorted map keys).
    pub fn to_json_string(&self) -> Result<String, ProceduralError> {
        serde_json::to_string(self).map_err(|e| ProceduralError::JsonParse(e.to_string()))
    }

    /// Parses and validates `seed` as a canonical unsigned 64-bit decimal integer.
    pub fn seed_u64(&self) -> Result<u64, ProceduralError> {
        parse_u64_seed(&self.seed)
    }

    /// Validates this specification against `ProceduralLimits` and DAG invariants.
    pub fn validate(&self) -> Result<Vec<usize>, ProceduralError> {
        validate_and_sort(self)
    }

    /// Collects all schema, operator registry, input-kind, budget, parameter-cap,
    /// DAG, and output-binding issues in one diagnostic report with plain-language
    /// remediation guidance instead of stopping on the first error.
    pub fn validate_report(&self) -> ProceduralValidationReport {
        collect_validation_report(self)
    }
}

/// One diagnostic issue produced by [`ProceduralSpec::validate_report`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProceduralValidationIssue {
    pub code: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_id: Option<String>,
    pub message: String,
    pub remediation: String,
}

/// Multi-issue validation report collecting all procedural recipe violations
/// with plain-language remediation steps.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProceduralValidationReport {
    pub issues: Vec<ProceduralValidationIssue>,
}

impl ProceduralValidationReport {
    /// Returns `true` when zero validation issues were found.
    pub fn is_ok(&self) -> bool {
        self.issues.is_empty()
    }

    /// Renders all collected issues and their remediation steps as readable text.
    pub fn render(&self) -> String {
        if self.issues.is_empty() {
            return "ok (0 issues)".to_string();
        }
        self.issues
            .iter()
            .map(|issue| {
                let target = issue
                    .node_id
                    .as_deref()
                    .map(|id| format!(" [{id}]"))
                    .unwrap_or_default();
                format!(
                    "[{}]{}: {} Fix: {}",
                    issue.code, target, issue.message, issue.remediation
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// Errors produced when parsing, validating, or executing a procedural recipe.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum ProceduralError {
    #[error("failed to parse procedural JSON: {0}")]
    JsonParse(String),
    #[error("unsupported procedural.version {0} (expected 1)")]
    UnsupportedVersion(u32),
    #[error("invalid procedural.seed '{0}' (must be an unsigned 64-bit decimal integer)")]
    InvalidSeed(String),
    #[error("invalid procedural budget '{field}': {message}")]
    InvalidBudget {
        field: &'static str,
        message: String,
    },
    #[error("operator count {count} exceeds hard cap {cap}")]
    TooManyOperators { count: usize, cap: usize },
    #[error("invalid procedural operator id '{0}'")]
    InvalidOperatorId(String),
    #[error("duplicate procedural operator id '{0}'")]
    DuplicateOperatorId(String),
    #[error("invalid operation name '{op}' on operator '{node_id}'")]
    InvalidOperationName { node_id: String, op: String },
    #[error("operator '{node_id}' declares {count} inputs (cap is {cap})")]
    TooManyInputs {
        node_id: String,
        count: usize,
        cap: usize,
    },
    #[error("operator '{node_id}' references unknown input '{input_id}'")]
    UnknownInput { node_id: String, input_id: String },
    #[error("operator '{0}' references itself as an input")]
    SelfReference(String),
    #[error("procedural operator graph contains a cycle involving: {0}")]
    CycleDetected(String),
    #[error("operator '{node_id}' declares {count} params (cap is {cap})")]
    TooManyParams {
        node_id: String,
        count: usize,
        cap: usize,
    },
    #[error("operator '{node_id}' has invalid param key '{key}'")]
    InvalidParamKey { node_id: String, key: String },
    #[error("operator '{node_id}' param '{key}' is invalid: {reason}")]
    InvalidParamValue {
        node_id: String,
        key: String,
        reason: String,
    },
    #[error("invalid output binding '{slot}': {reason}")]
    InvalidOutputBinding { slot: String, reason: String },
    #[error("output '{slot}' references operator '{node_id}' of kind '{actual}' (expected '{expected}')")]
    OutputKindMismatch {
        slot: String,
        node_id: String,
        expected: ProceduralOperatorKind,
        actual: ProceduralOperatorKind,
    },
    #[error("duplicate architecture output mesh '{0}'")]
    DuplicateOutputMesh(String),
    #[error("unsupported operator '{op}' for kind '{kind}' on node '{node_id}'")]
    UnknownOperator {
        node_id: String,
        kind: ProceduralOperatorKind,
        op: String,
    },
    #[error("operator '{node_id}' ({op}) requires an upstream '{expected_kind}' input")]
    MissingRequiredInput {
        node_id: String,
        op: String,
        expected_kind: ProceduralOperatorKind,
    },
    #[error("operator '{node_id}' input '{input_id}' has kind '{actual}' (expected '{expected}')")]
    InputKindMismatch {
        node_id: String,
        input_id: String,
        expected: ProceduralOperatorKind,
        actual: ProceduralOperatorKind,
    },
    #[error("vertex budget exceeded ({used} > {limit}) while evaluating '{node_id}'")]
    VertexBudgetExceeded {
        node_id: String,
        used: usize,
        limit: usize,
    },
    #[error(
        "texture resolution budget exceeded ({requested} > {limit}) while evaluating '{node_id}'"
    )]
    TextureResolutionBudgetExceeded {
        node_id: String,
        requested: usize,
        limit: usize,
    },
    #[error("instance budget exceeded ({used} > {limit}) while evaluating '{node_id}'")]
    InstanceBudgetExceeded {
        node_id: String,
        used: usize,
        limit: usize,
    },
}

// ---------------------------------------------------------------------------
// Validation & deterministic topological sort
// ---------------------------------------------------------------------------

fn parse_u64_seed(raw: &str) -> Result<u64, ProceduralError> {
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return Err(ProceduralError::InvalidSeed(raw.to_owned()));
    }
    raw.parse::<u64>()
        .map_err(|_| ProceduralError::InvalidSeed(raw.to_owned()))
}

fn is_valid_id(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.is_empty() || bytes.len() > ProceduralLimits::MAX_ID_LENGTH {
        return false;
    }
    bytes[0].is_ascii_alphanumeric()
        && bytes[1..]
            .iter()
            .all(|&b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn is_valid_op_name(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.is_empty() || bytes.len() > ProceduralLimits::MAX_ID_LENGTH {
        return false;
    }
    bytes[0].is_ascii_lowercase()
        && bytes[1..].iter().all(|&b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'.' | b'-')
        })
}

fn is_valid_param_key(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.is_empty() || bytes.len() > ProceduralLimits::MAX_ID_LENGTH {
        return false;
    }
    (bytes[0].is_ascii_alphabetic() || bytes[0] == b'_')
        && bytes[1..]
            .iter()
            .all(|&b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
}

fn validate_budgets(spec: &ProceduralSpec) -> Result<(), ProceduralError> {
    if spec.operators.len() > ProceduralLimits::MAX_OPERATORS {
        return Err(ProceduralError::TooManyOperators {
            count: spec.operators.len(),
            cap: ProceduralLimits::MAX_OPERATORS,
        });
    }
    if let Some(b) = spec.budgets.as_ref() {
        check_budget_range(
            "maxVertices",
            b.max_vertices,
            ProceduralLimits::MAX_VERTICES,
        )?;
        check_budget_range(
            "maxTextureResolution",
            b.max_texture_resolution,
            ProceduralLimits::MAX_TEXTURE_RESOLUTION,
        )?;
        check_budget_range(
            "maxInstances",
            b.max_instances,
            ProceduralLimits::MAX_INSTANCES,
        )?;
        check_budget_range(
            "maxOperators",
            b.max_operators,
            ProceduralLimits::MAX_OPERATORS,
        )?;
    }
    let effective_max_ops = spec
        .budgets
        .as_ref()
        .and_then(|b| b.max_operators)
        .unwrap_or(ProceduralLimits::DEFAULT_MAX_OPERATORS);
    if spec.operators.len() > effective_max_ops {
        let source = if spec
            .budgets
            .as_ref()
            .and_then(|b| b.max_operators)
            .is_some()
        {
            "declared budgets.maxOperators"
        } else {
            "default maxOperators"
        };
        return Err(ProceduralError::InvalidBudget {
            field: "maxOperators",
            message: format!(
                "operator count {} exceeds {source} ({effective_max_ops})",
                spec.operators.len()
            ),
        });
    }
    Ok(())
}

fn check_budget_range(
    field: &'static str,
    value: Option<usize>,
    cap: usize,
) -> Result<(), ProceduralError> {
    if let Some(v) = value {
        if v == 0 || v > cap {
            return Err(ProceduralError::InvalidBudget {
                field,
                message: format!("{v} must be within 1..={cap}"),
            });
        }
    }
    Ok(())
}

fn validate_operator_params(op: &ProceduralOperator) -> Result<(), ProceduralError> {
    if op.params.len() > ProceduralLimits::MAX_PARAMS_PER_OPERATOR {
        return Err(ProceduralError::TooManyParams {
            node_id: op.id.clone(),
            count: op.params.len(),
            cap: ProceduralLimits::MAX_PARAMS_PER_OPERATOR,
        });
    }
    for (key, val) in &op.params {
        if !is_valid_param_key(key) {
            return Err(ProceduralError::InvalidParamKey {
                node_id: op.id.clone(),
                key: key.clone(),
            });
        }
        match val {
            ProceduralParam::Num(n) if !n.is_finite() => {
                return Err(ProceduralError::InvalidParamValue {
                    node_id: op.id.clone(),
                    key: key.clone(),
                    reason: format!("must be finite, got {n}"),
                });
            }
            ProceduralParam::Vec(vs) => {
                if vs.is_empty() || vs.len() > ProceduralLimits::MAX_VEC_LENGTH {
                    return Err(ProceduralError::InvalidParamValue {
                        node_id: op.id.clone(),
                        key: key.clone(),
                        reason: format!(
                            "vector length {} must be within 1..={}",
                            vs.len(),
                            ProceduralLimits::MAX_VEC_LENGTH
                        ),
                    });
                }
                if vs.iter().any(|v| !v.is_finite()) {
                    return Err(ProceduralError::InvalidParamValue {
                        node_id: op.id.clone(),
                        key: key.clone(),
                        reason: "vector contains non-finite value".to_string(),
                    });
                }
            }
            ProceduralParam::Str(s) => {
                if s.len() > ProceduralLimits::MAX_STRING_PARAM_LENGTH {
                    return Err(ProceduralError::InvalidParamValue {
                        node_id: op.id.clone(),
                        key: key.clone(),
                        reason: format!(
                            "string length {} exceeds cap {}",
                            s.len(),
                            ProceduralLimits::MAX_STRING_PARAM_LENGTH
                        ),
                    });
                }
                if s.chars().any(char::is_control) {
                    return Err(ProceduralError::InvalidParamValue {
                        node_id: op.id.clone(),
                        key: key.clone(),
                        reason: "string contains control characters".to_string(),
                    });
                }
            }
            ProceduralParam::Num(_) | ProceduralParam::Bool(_) => {}
        }
    }
    Ok(())
}

fn validate_outputs(
    spec: &ProceduralSpec,
    index_by_id: &HashMap<&str, usize>,
) -> Result<(), ProceduralError> {
    if let Some(ref terrain_id) = spec.outputs.terrain_heightmap {
        let idx = index_by_id.get(terrain_id.as_str()).ok_or_else(|| {
            ProceduralError::InvalidOutputBinding {
                slot: "terrainHeightmap".to_string(),
                reason: format!("references unknown operator '{terrain_id}'"),
            }
        })?;
        let actual = spec.operators[*idx].kind;
        if actual != ProceduralOperatorKind::Terrain {
            return Err(ProceduralError::OutputKindMismatch {
                slot: "terrainHeightmap".to_string(),
                node_id: terrain_id.clone(),
                expected: ProceduralOperatorKind::Terrain,
                actual,
            });
        }
    }
    if spec.outputs.architecture_meshes.len() > ProceduralLimits::MAX_OUTPUT_MESHES {
        return Err(ProceduralError::InvalidOutputBinding {
            slot: "architectureMeshes".to_string(),
            reason: format!(
                "exceeds cap of {} meshes",
                ProceduralLimits::MAX_OUTPUT_MESHES
            ),
        });
    }
    let mut seen_meshes = HashSet::with_capacity(spec.outputs.architecture_meshes.len());
    for mesh_id in &spec.outputs.architecture_meshes {
        if !seen_meshes.insert(mesh_id.as_str()) {
            return Err(ProceduralError::DuplicateOutputMesh(mesh_id.clone()));
        }
        let idx = index_by_id.get(mesh_id.as_str()).ok_or_else(|| {
            ProceduralError::InvalidOutputBinding {
                slot: "architectureMeshes".to_string(),
                reason: format!("references unknown operator '{mesh_id}'"),
            }
        })?;
        let actual = spec.operators[*idx].kind;
        if actual != ProceduralOperatorKind::Architecture {
            return Err(ProceduralError::OutputKindMismatch {
                slot: "architectureMeshes".to_string(),
                node_id: mesh_id.clone(),
                expected: ProceduralOperatorKind::Architecture,
                actual,
            });
        }
    }
    validate_material_outputs(spec, index_by_id)
}

fn validate_material_outputs(
    spec: &ProceduralSpec,
    index_by_id: &HashMap<&str, usize>,
) -> Result<(), ProceduralError> {
    if spec.outputs.materials.len() > ProceduralLimits::MAX_OUTPUT_MATERIALS {
        return Err(ProceduralError::InvalidOutputBinding {
            slot: "materials".to_string(),
            reason: format!(
                "exceeds cap of {} materials",
                ProceduralLimits::MAX_OUTPUT_MATERIALS
            ),
        });
    }
    for (slot, mat_id) in &spec.outputs.materials {
        if !is_valid_id(slot) {
            return Err(ProceduralError::InvalidOutputBinding {
                slot: slot.clone(),
                reason: "material slot name must be a valid ASCII identifier".to_string(),
            });
        }
        let idx = index_by_id.get(mat_id.as_str()).ok_or_else(|| {
            ProceduralError::InvalidOutputBinding {
                slot: format!("materials[{slot}]"),
                reason: format!("references unknown operator '{mat_id}'"),
            }
        })?;
        let actual = spec.operators[*idx].kind;
        if actual != ProceduralOperatorKind::Material {
            return Err(ProceduralError::OutputKindMismatch {
                slot: format!("materials[{slot}]"),
                node_id: mat_id.clone(),
                expected: ProceduralOperatorKind::Material,
                actual,
            });
        }
    }
    Ok(())
}

/// Validates `spec` and returns a deterministic topological evaluation order
/// (indices into `spec.operators`), breaking ties by declaration order.
fn validate_and_sort(spec: &ProceduralSpec) -> Result<Vec<usize>, ProceduralError> {
    if spec.version != ProceduralLimits::CURRENT_VERSION {
        return Err(ProceduralError::UnsupportedVersion(spec.version));
    }
    parse_u64_seed(&spec.seed)?;
    validate_budgets(spec)?;

    let mut index_by_id = HashMap::with_capacity(spec.operators.len());
    for (idx, op) in spec.operators.iter().enumerate() {
        if !is_valid_id(&op.id) {
            return Err(ProceduralError::InvalidOperatorId(op.id.clone()));
        }
        if index_by_id.insert(op.id.as_str(), idx).is_some() {
            return Err(ProceduralError::DuplicateOperatorId(op.id.clone()));
        }
        if !is_valid_op_name(&op.op) {
            return Err(ProceduralError::InvalidOperationName {
                node_id: op.id.clone(),
                op: op.op.clone(),
            });
        }
        if op.inputs.len() > ProceduralLimits::MAX_INPUTS_PER_OPERATOR {
            return Err(ProceduralError::TooManyInputs {
                node_id: op.id.clone(),
                count: op.inputs.len(),
                cap: ProceduralLimits::MAX_INPUTS_PER_OPERATOR,
            });
        }
        validate_operator_params(op)?;
    }

    let order = topological_sort_kahn(spec, &index_by_id)?;
    validate_outputs(spec, &index_by_id)?;
    Ok(order)
}

fn topological_sort_kahn(
    spec: &ProceduralSpec,
    index_by_id: &HashMap<&str, usize>,
) -> Result<Vec<usize>, ProceduralError> {
    let n = spec.operators.len();
    let mut in_degree = vec![0usize; n];
    let mut dependents: Vec<Vec<usize>> = vec![Vec::new(); n];

    for (idx, op) in spec.operators.iter().enumerate() {
        let mut seen_deps = HashSet::with_capacity(op.inputs.len());
        for input_id in &op.inputs {
            if input_id == &op.id {
                return Err(ProceduralError::SelfReference(op.id.clone()));
            }
            let &dep_idx = index_by_id.get(input_id.as_str()).ok_or_else(|| {
                ProceduralError::UnknownInput {
                    node_id: op.id.clone(),
                    input_id: input_id.clone(),
                }
            })?;
            if seen_deps.insert(dep_idx) {
                dependents[dep_idx].push(idx);
                in_degree[idx] += 1;
            }
        }
    }

    let mut ready: BinaryHeap<Reverse<usize>> = BinaryHeap::new();
    for (idx, &deg) in in_degree.iter().enumerate() {
        if deg == 0 {
            ready.push(Reverse(idx));
        }
    }

    let mut order = Vec::with_capacity(n);
    while let Some(Reverse(u)) = ready.pop() {
        order.push(u);
        for &v in &dependents[u] {
            in_degree[v] -= 1;
            if in_degree[v] == 0 {
                ready.push(Reverse(v));
            }
        }
    }

    if order.len() != n {
        let cyclic: Vec<&str> = in_degree
            .iter()
            .enumerate()
            .filter_map(|(i, &deg)| (deg > 0).then_some(spec.operators[i].id.as_str()))
            .collect();
        return Err(ProceduralError::CycleDetected(cyclic.join(", ")));
    }

    Ok(order)
}

fn push_issue(
    issues: &mut Vec<ProceduralValidationIssue>,
    code: &str,
    node_id: Option<String>,
    message: impl Into<String>,
    remediation: impl Into<String>,
) {
    issues.push(ProceduralValidationIssue {
        code: code.to_string(),
        node_id,
        message: message.into(),
        remediation: remediation.into(),
    });
}

fn collect_validation_report(spec: &ProceduralSpec) -> ProceduralValidationReport {
    let mut issues = Vec::new();

    if spec.version != ProceduralLimits::CURRENT_VERSION {
        push_issue(
            &mut issues,
            "procedural-version",
            None,
            format!(
                "Unsupported procedural.version {} (expected {}).",
                spec.version,
                ProceduralLimits::CURRENT_VERSION
            ),
            format!(
                "Set procedural.version to {} in world.json.",
                ProceduralLimits::CURRENT_VERSION
            ),
        );
    }

    if parse_u64_seed(&spec.seed).is_err() {
        push_issue(
            &mut issues,
            "procedural-seed",
            None,
            format!(
                "Procedural seed '{}' is not a valid unsigned 64-bit decimal integer.",
                spec.seed
            ),
            "Set procedural.seed to a decimal integer string between 0 and 18446744073709551615.",
        );
    }

    collect_budget_issues(spec, &mut issues);

    let effective_max_texture_res = spec
        .budgets
        .as_ref()
        .and_then(|b| b.max_texture_resolution)
        .unwrap_or(ProceduralLimits::DEFAULT_MAX_TEXTURE_RESOLUTION)
        .clamp(1, ProceduralLimits::MAX_TEXTURE_RESOLUTION);

    let mut index_by_id: HashMap<&str, usize> = HashMap::with_capacity(spec.operators.len());
    for (idx, op) in spec.operators.iter().enumerate() {
        let label = if op.id.is_empty() {
            format!("operators[{idx}]")
        } else {
            op.id.clone()
        };
        if !is_valid_id(&op.id) {
            push_issue(
                &mut issues,
                "procedural-id",
                Some(label.clone()),
                format!("Procedural operator at index {idx} has invalid id '{}'.", op.id),
                format!(
                    "Use a unique ASCII identifier starting with a letter or digit (letters, digits, '_', '-') up to {} characters.",
                    ProceduralLimits::MAX_ID_LENGTH
                ),
            );
        } else if index_by_id.insert(op.id.as_str(), idx).is_some() {
            push_issue(
                &mut issues,
                "procedural-id",
                Some(op.id.clone()),
                format!("Duplicate procedural operator id '{}'.", op.id),
                "Assign a unique id to every node in procedural.operators.",
            );
        }

        let supported = supported_ops_csv(op.kind);
        let registered = lookup_operator_by_name(&op.op);
        if !is_valid_op_name(&op.op) {
            push_issue(
                &mut issues,
                "procedural-op",
                Some(label.clone()),
                format!(
                    "Procedural operator '{label}' has invalid operation name '{}'.",
                    op.op
                ),
                format!(
                    "Set op to one of the supported '{}' operators: {supported}.",
                    op.kind
                ),
            );
        } else if let Some(reg) = registered {
            if reg.kind != op.kind {
                push_issue(
                    &mut issues,
                    "procedural-op",
                    Some(label.clone()),
                    format!(
                        "Procedural operator '{label}' uses '{}' (a '{}' operator) on a node declared as '{}'.",
                        op.op, reg.kind, op.kind
                    ),
                    format!(
                        "Change '{label}' kind to '{}' or choose a supported '{}' operator ({supported}).",
                        reg.kind, op.kind
                    ),
                );
            }
        } else {
            push_issue(
                &mut issues,
                "procedural-op",
                Some(label.clone()),
                format!(
                    "Procedural operator '{label}' uses unsupported op '{}' for kind '{}'.",
                    op.op, op.kind
                ),
                format!(
                    "Replace '{}' with a supported '{}' operator ({supported}).",
                    op.op, op.kind
                ),
            );
        }

        if op.inputs.len() > ProceduralLimits::MAX_INPUTS_PER_OPERATOR {
            push_issue(
                &mut issues,
                "procedural-input",
                Some(label.clone()),
                format!(
                    "Procedural operator '{label}' declares {} inputs, exceeding the limit of {}.",
                    op.inputs.len(),
                    ProceduralLimits::MAX_INPUTS_PER_OPERATOR
                ),
                format!(
                    "Reduce the number of upstream inputs on '{label}' to {} or fewer.",
                    ProceduralLimits::MAX_INPUTS_PER_OPERATOR
                ),
            );
        }

        collect_param_issues(
            op,
            &label,
            registered,
            effective_max_texture_res,
            &mut issues,
        );
    }

    collect_input_and_cycle_issues(spec, &index_by_id, &mut issues);
    collect_output_issues(spec, &index_by_id, &mut issues);

    ProceduralValidationReport { issues }
}

fn collect_budget_issues(spec: &ProceduralSpec, issues: &mut Vec<ProceduralValidationIssue>) {
    if let Some(b) = spec.budgets.as_ref() {
        for (field, val, cap) in [
            (
                "maxVertices",
                b.max_vertices,
                ProceduralLimits::MAX_VERTICES,
            ),
            (
                "maxTextureResolution",
                b.max_texture_resolution,
                ProceduralLimits::MAX_TEXTURE_RESOLUTION,
            ),
            (
                "maxInstances",
                b.max_instances,
                ProceduralLimits::MAX_INSTANCES,
            ),
            (
                "maxOperators",
                b.max_operators,
                ProceduralLimits::MAX_OPERATORS,
            ),
        ] {
            if let Some(v) = val {
                if v == 0 || v > cap {
                    push_issue(
                        issues,
                        "procedural-budget",
                        None,
                        format!(
                            "Procedural budget '{field}' ({v}) is outside the supported safety range (1..={cap})."
                        ),
                        format!("Set procedural.budgets.{field} to a positive integer at most {cap}."),
                    );
                }
            }
        }
    }

    let declared_max_ops = spec.budgets.as_ref().and_then(|b| b.max_operators);
    let effective_max_ops = declared_max_ops.unwrap_or(ProceduralLimits::DEFAULT_MAX_OPERATORS);
    if effective_max_ops > 0 && spec.operators.len() > effective_max_ops {
        if declared_max_ops.is_some() {
            push_issue(
                issues,
                "procedural-budget",
                None,
                format!(
                    "The procedural graph has {} operators, exceeding its declared budgets.maxOperators of {effective_max_ops}.",
                    spec.operators.len()
                ),
                format!(
                    "Reduce the operator count to {effective_max_ops} or fewer, or raise procedural.budgets.maxOperators (up to {}).",
                    ProceduralLimits::MAX_OPERATORS
                ),
            );
        } else {
            push_issue(
                issues,
                "procedural-budget",
                None,
                format!(
                    "The procedural graph has {} operators, exceeding the default maxOperators budget of {}.",
                    spec.operators.len(),
                    ProceduralLimits::DEFAULT_MAX_OPERATORS
                ),
                format!(
                    "Reduce the operator count to {} or fewer, or set procedural.budgets.maxOperators explicitly (up to {}).",
                    ProceduralLimits::DEFAULT_MAX_OPERATORS,
                    ProceduralLimits::MAX_OPERATORS
                ),
            );
        }
    }

    if spec.operators.len() > ProceduralLimits::MAX_OPERATORS {
        push_issue(
            issues,
            "procedural-operators",
            None,
            format!(
                "The procedural graph has {} operators, exceeding the hard cap of {}.",
                spec.operators.len(),
                ProceduralLimits::MAX_OPERATORS
            ),
            format!(
                "Simplify the procedural recipe to {} operators or fewer.",
                ProceduralLimits::MAX_OPERATORS
            ),
        );
    }
}

fn collect_param_issues(
    op: &ProceduralOperator,
    label: &str,
    registered: Option<&ProceduralOperatorSpec>,
    effective_max_texture_res: usize,
    issues: &mut Vec<ProceduralValidationIssue>,
) {
    if op.params.len() > ProceduralLimits::MAX_PARAMS_PER_OPERATOR {
        push_issue(
            issues,
            "procedural-param",
            Some(label.to_string()),
            format!(
                "Procedural operator '{label}' declares {} parameters, exceeding the cap of {}.",
                op.params.len(),
                ProceduralLimits::MAX_PARAMS_PER_OPERATOR
            ),
            format!(
                "Keep parameters per operator at or below {}.",
                ProceduralLimits::MAX_PARAMS_PER_OPERATOR
            ),
        );
    }

    for (key, val) in &op.params {
        if !is_valid_param_key(key) {
            push_issue(
                issues,
                "procedural-param",
                Some(label.to_string()),
                format!("Procedural operator '{label}' has invalid parameter name '{key}'."),
                format!(
                    "Use non-blank ASCII parameter names starting with a letter or '_' (up to {} characters).",
                    ProceduralLimits::MAX_ID_LENGTH
                ),
            );
        }
        match val {
            ProceduralParam::Num(n) if !n.is_finite() => {
                push_issue(
                    issues,
                    "procedural-param",
                    Some(label.to_string()),
                    format!("Procedural operator '{label}' parameter '{key}' is not finite ({n})."),
                    "Replace NaN or Infinity with a finite numeric value.",
                );
            }
            ProceduralParam::Vec(vs) => {
                if vs.is_empty() || vs.len() > ProceduralLimits::MAX_VEC_LENGTH {
                    push_issue(
                        issues,
                        "procedural-param",
                        Some(label.to_string()),
                        format!(
                            "Procedural operator '{label}' vector parameter '{key}' has invalid length {} (expected 1..={}).",
                            vs.len(),
                            ProceduralLimits::MAX_VEC_LENGTH
                        ),
                        format!(
                            "Provide between 1 and {} finite numbers for '{key}'.",
                            ProceduralLimits::MAX_VEC_LENGTH
                        ),
                    );
                } else if vs.iter().any(|v| !v.is_finite()) {
                    push_issue(
                        issues,
                        "procedural-param",
                        Some(label.to_string()),
                        format!(
                            "Procedural operator '{label}' vector parameter '{key}' contains NaN or Infinity."
                        ),
                        format!("Use only finite numbers in vector parameter '{key}'."),
                    );
                }
            }
            ProceduralParam::Str(s) => {
                if s.len() > ProceduralLimits::MAX_STRING_PARAM_LENGTH {
                    push_issue(
                        issues,
                        "procedural-param",
                        Some(label.to_string()),
                        format!(
                            "Procedural operator '{label}' string parameter '{key}' length {} exceeds cap {}.",
                            s.len(),
                            ProceduralLimits::MAX_STRING_PARAM_LENGTH
                        ),
                        format!(
                            "Shorten '{key}' to at most {} characters.",
                            ProceduralLimits::MAX_STRING_PARAM_LENGTH
                        ),
                    );
                } else if s.chars().any(char::is_control) {
                    push_issue(
                        issues,
                        "procedural-param",
                        Some(label.to_string()),
                        format!(
                            "Procedural operator '{label}' string parameter '{key}' contains disallowed control characters."
                        ),
                        format!("Remove control characters from '{key}'."),
                    );
                }
            }
            ProceduralParam::Num(_) | ProceduralParam::Bool(_) => {}
        }
    }

    if let Some(reg) = registered.filter(|r| r.kind == op.kind) {
        match reg.op {
            "fbm_heightfield" | "ridged_multifractal" => {
                if let Some(raw_res) = op.params.get("resolution") {
                    match raw_res {
                        ProceduralParam::Num(n) if n.is_finite() => {
                            let res = n.round();
                            if *n < 0.0
                                || res < f64::from(ProceduralLimits::MIN_TERRAIN_RESOLUTION)
                                || res > f64::from(ProceduralLimits::MAX_TERRAIN_RESOLUTION)
                            {
                                push_issue(
                                    issues,
                                    "procedural-param",
                                    Some(label.to_string()),
                                    format!(
                                        "Terrain operator '{label}' ({}) requests resolution {n}, outside {}..={}.",
                                        reg.op,
                                        ProceduralLimits::MIN_TERRAIN_RESOLUTION,
                                        ProceduralLimits::MAX_TERRAIN_RESOLUTION
                                    ),
                                    format!(
                                        "Set params.resolution on '{label}' to an integer between {} and {}.",
                                        ProceduralLimits::MIN_TERRAIN_RESOLUTION,
                                        ProceduralLimits::MAX_TERRAIN_RESOLUTION
                                    ),
                                );
                            }
                        }
                        ProceduralParam::Num(_) => {}
                        _ => push_issue(
                            issues,
                            "procedural-param",
                            Some(label.to_string()),
                            format!(
                                "Terrain operator '{label}' ({}) has a non-numeric 'resolution' parameter.",
                                reg.op
                            ),
                            format!(
                                "Set params.resolution on '{label}' to an integer between {} and {}.",
                                ProceduralLimits::MIN_TERRAIN_RESOLUTION,
                                ProceduralLimits::MAX_TERRAIN_RESOLUTION
                            ),
                        ),
                    }
                }
            }
            "hydraulic_erosion" => {
                if let Some(raw_iter) = op.params.get("iterations") {
                    match raw_iter {
                        ProceduralParam::Num(n) if n.is_finite() => {
                            if *n < 0.0 || n.round() > ProceduralLimits::MAX_EROSION_ITERATIONS as f64 {
                                push_issue(
                                    issues,
                                    "procedural-param",
                                    Some(label.to_string()),
                                    format!(
                                        "Hydraulic erosion operator '{label}' requests {n} iterations, exceeding the {} limit.",
                                        ProceduralLimits::MAX_EROSION_ITERATIONS
                                    ),
                                    format!(
                                        "Set params.iterations on '{label}' to a non-negative integer at most {}.",
                                        ProceduralLimits::MAX_EROSION_ITERATIONS
                                    ),
                                );
                            }
                        }
                        ProceduralParam::Num(_) => {}
                        _ => push_issue(
                            issues,
                            "procedural-param",
                            Some(label.to_string()),
                            format!(
                                "Hydraulic erosion operator '{label}' has a non-numeric 'iterations' parameter."
                            ),
                            format!(
                                "Set params.iterations on '{label}' to a non-negative integer at most {}.",
                                ProceduralLimits::MAX_EROSION_ITERATIONS
                            ),
                        ),
                    }
                }
            }
            "cellular_stone" | "weathered_timber" | "brushed_metal" => {
                if let Some(raw_res) = op.params.get("resolution") {
                    match raw_res {
                        ProceduralParam::Num(n) if n.is_finite() => {
                            let res = n.round();
                            if *n < 0.0 || res < 1.0 || res > effective_max_texture_res as f64 {
                                push_issue(
                                    issues,
                                    "procedural-param",
                                    Some(label.to_string()),
                                    format!(
                                        "Material operator '{label}' ({}) requests texture resolution {n}, outside the effective budget 1..={effective_max_texture_res}.",
                                        reg.op
                                    ),
                                    format!(
                                        "Set params.resolution on '{label}' to an integer between 1 and {effective_max_texture_res}, or raise procedural.budgets.maxTextureResolution (up to {}).",
                                        ProceduralLimits::MAX_TEXTURE_RESOLUTION
                                    ),
                                );
                            }
                        }
                        ProceduralParam::Num(_) => {}
                        _ => push_issue(
                            issues,
                            "procedural-param",
                            Some(label.to_string()),
                            format!(
                                "Material operator '{label}' ({}) has a non-numeric 'resolution' parameter.",
                                reg.op
                            ),
                            format!(
                                "Set params.resolution on '{label}' to an integer between 1 and {effective_max_texture_res}."
                            ),
                        ),
                    }
                }
            }
            _ => {}
        }
    }
}

fn collect_input_and_cycle_issues(
    spec: &ProceduralSpec,
    index_by_id: &HashMap<&str, usize>,
    issues: &mut Vec<ProceduralValidationIssue>,
) {
    let n = spec.operators.len();
    let mut in_degree = vec![0usize; n];
    let mut dependents: Vec<Vec<usize>> = vec![Vec::new(); n];

    for (idx, op) in spec.operators.iter().enumerate() {
        let label = if op.id.is_empty() {
            format!("operators[{idx}]")
        } else {
            op.id.clone()
        };
        let mut seen_deps = HashSet::with_capacity(op.inputs.len());
        for input_id in &op.inputs {
            if input_id.is_empty() {
                push_issue(
                    issues,
                    "procedural-input",
                    Some(label.clone()),
                    format!("Procedural operator '{label}' has an empty input reference."),
                    "Reference a declared operator id in procedural.operators.",
                );
            } else if !op.id.is_empty() && input_id == &op.id {
                push_issue(
                    issues,
                    "procedural-cycle",
                    Some(op.id.clone()),
                    format!(
                        "Procedural operator '{}' references itself as an input.",
                        op.id
                    ),
                    "Remove the self-reference so procedural.operators forms an acyclic DAG.",
                );
            } else if let Some(&dep_idx) = index_by_id.get(input_id.as_str()) {
                if seen_deps.insert(dep_idx) {
                    dependents[dep_idx].push(idx);
                    in_degree[idx] += 1;
                }
            } else {
                push_issue(
                    issues,
                    "procedural-input",
                    Some(label.clone()),
                    format!(
                        "Procedural operator '{label}' references missing input node '{input_id}'."
                    ),
                    format!(
                        "Declare operator '{input_id}' in procedural.operators or fix the input reference on '{label}'."
                    ),
                );
            }
        }

        if let Some(reg) = lookup_operator(op.kind, &op.op) {
            if let Some(&expected_kind) = reg.required_input_kinds.first() {
                match op.inputs.first() {
                    None => push_issue(
                        issues,
                        "procedural-input",
                        Some(label.clone()),
                        format!(
                            "Operator '{label}' ({}) requires an upstream '{expected_kind}' input.",
                            op.op
                        ),
                        format!(
                            "Add a declared '{expected_kind}' operator id as the first entry in inputs for '{label}'."
                        ),
                    ),
                    Some(first_id) => {
                        if let Some(&dep_idx) = index_by_id.get(first_id.as_str()) {
                            let actual_kind = spec.operators[dep_idx].kind;
                            if actual_kind != expected_kind {
                                push_issue(
                                    issues,
                                    "procedural-input",
                                    Some(label.clone()),
                                    format!(
                                        "Operator '{label}' ({}) expects a '{expected_kind}' input first, but '{first_id}' has kind '{actual_kind}'.",
                                        op.op
                                    ),
                                    format!(
                                        "Point the first input of '{label}' to a declared '{expected_kind}' operator id."
                                    ),
                                );
                            }
                        }
                    }
                }
            } else if op.op == "ridged_multifractal" {
                if let Some(first_id) = op.inputs.first() {
                    if let Some(&dep_idx) = index_by_id.get(first_id.as_str()) {
                        let actual_kind = spec.operators[dep_idx].kind;
                        if actual_kind != ProceduralOperatorKind::Terrain {
                            push_issue(
                                issues,
                                "procedural-input",
                                Some(label.clone()),
                                format!(
                                    "Operator '{label}' (ridged_multifractal) only accepts an upstream 'terrain' input, not '{actual_kind}'."
                                ),
                                format!(
                                    "Point the first input of '{label}' to a 'terrain' operator id or leave inputs empty."
                                ),
                            );
                        }
                    }
                }
            }
        }
    }

    let mut ready: BinaryHeap<Reverse<usize>> = BinaryHeap::new();
    for (idx, &deg) in in_degree.iter().enumerate() {
        if deg == 0 {
            ready.push(Reverse(idx));
        }
    }
    let mut visited = 0usize;
    while let Some(Reverse(u)) = ready.pop() {
        visited += 1;
        for &v in &dependents[u] {
            in_degree[v] -= 1;
            if in_degree[v] == 0 {
                ready.push(Reverse(v));
            }
        }
    }
    if visited != n {
        let cyclic: Vec<&str> = in_degree
            .iter()
            .enumerate()
            .filter_map(|(i, &deg)| (deg > 0).then_some(spec.operators[i].id.as_str()))
            .collect();
        push_issue(
            issues,
            "procedural-cycle",
            None,
            format!(
                "The procedural operator graph contains a circular dependency involving: {}.",
                cyclic.join(", ")
            ),
            "Break the cycle so procedural.operators forms a directed acyclic graph (DAG).",
        );
    }
}

fn collect_output_issues(
    spec: &ProceduralSpec,
    index_by_id: &HashMap<&str, usize>,
    issues: &mut Vec<ProceduralValidationIssue>,
) {
    if let Some(ref terrain_id) = spec.outputs.terrain_heightmap {
        match index_by_id.get(terrain_id.as_str()) {
            None => push_issue(
                issues,
                "procedural-output",
                Some(terrain_id.clone()),
                format!(
                    "Procedural terrainHeightmap output references missing operator '{terrain_id}'."
                ),
                "Point procedural.outputs.terrainHeightmap to a declared 'terrain' operator id.",
            ),
            Some(&idx) if spec.operators[idx].kind != ProceduralOperatorKind::Terrain => {
                let actual = spec.operators[idx].kind;
                push_issue(
                    issues,
                    "procedural-output",
                    Some(terrain_id.clone()),
                    format!(
                        "Procedural terrainHeightmap output references '{terrain_id}' of kind '{actual}' (expected 'terrain')."
                    ),
                    "Bind procedural.outputs.terrainHeightmap to a node with kind 'terrain'.",
                );
            }
            Some(_) => {}
        }
    }

    if spec.outputs.architecture_meshes.len() > ProceduralLimits::MAX_OUTPUT_MESHES {
        push_issue(
            issues,
            "procedural-output",
            None,
            format!(
                "Too many procedural architecture mesh outputs ({} > {}).",
                spec.outputs.architecture_meshes.len(),
                ProceduralLimits::MAX_OUTPUT_MESHES
            ),
            format!(
                "Reduce procedural.outputs.architectureMeshes to at most {} entries.",
                ProceduralLimits::MAX_OUTPUT_MESHES
            ),
        );
    }

    let mut seen_meshes = HashSet::with_capacity(spec.outputs.architecture_meshes.len());
    for mesh_id in &spec.outputs.architecture_meshes {
        if !seen_meshes.insert(mesh_id.as_str()) {
            push_issue(
                issues,
                "procedural-output",
                Some(mesh_id.clone()),
                format!("Procedural architecture mesh output '{mesh_id}' is listed more than once."),
                "List each architecture output node id at most once in procedural.outputs.architectureMeshes.",
            );
            continue;
        }
        match index_by_id.get(mesh_id.as_str()) {
            None => push_issue(
                issues,
                "procedural-output",
                Some(mesh_id.clone()),
                format!(
                    "Procedural architectureMeshes output references missing operator '{mesh_id}'."
                ),
                "Point each entry in procedural.outputs.architectureMeshes to a declared 'architecture' operator id.",
            ),
            Some(&idx) if spec.operators[idx].kind != ProceduralOperatorKind::Architecture => {
                let actual = spec.operators[idx].kind;
                push_issue(
                    issues,
                    "procedural-output",
                    Some(mesh_id.clone()),
                    format!(
                        "Procedural architecture output '{mesh_id}' has kind '{actual}' (expected 'architecture')."
                    ),
                    "Bind procedural.outputs.architectureMeshes entries only to 'architecture' operators.",
                );
            }
            Some(_) => {}
        }
    }

    if spec.outputs.materials.len() > ProceduralLimits::MAX_OUTPUT_MATERIALS {
        push_issue(
            issues,
            "procedural-output",
            None,
            format!(
                "Too many procedural material outputs ({} > {}).",
                spec.outputs.materials.len(),
                ProceduralLimits::MAX_OUTPUT_MATERIALS
            ),
            format!(
                "Reduce procedural.outputs.materials to at most {} entries.",
                ProceduralLimits::MAX_OUTPUT_MATERIALS
            ),
        );
    }

    for (slot, mat_id) in &spec.outputs.materials {
        if !is_valid_id(slot) {
            push_issue(
                issues,
                "procedural-output",
                Some(slot.clone()),
                format!("Procedural material output slot '{slot}' has an invalid name."),
                "Use an ASCII identifier starting with a letter or digit for material slot names.",
            );
        }
        match index_by_id.get(mat_id.as_str()) {
            None => push_issue(
                issues,
                "procedural-output",
                Some(mat_id.clone()),
                format!(
                    "Procedural material output slot '{slot}' references missing operator '{mat_id}'."
                ),
                format!(
                    "Point procedural.outputs.materials['{slot}'] to a declared 'material' operator id."
                ),
            ),
            Some(&idx) if spec.operators[idx].kind != ProceduralOperatorKind::Material => {
                let actual = spec.operators[idx].kind;
                push_issue(
                    issues,
                    "procedural-output",
                    Some(mat_id.clone()),
                    format!(
                        "Procedural material output slot '{slot}' references '{mat_id}' of kind '{actual}' (expected 'material')."
                    ),
                    "Bind procedural.outputs.materials values only to 'material' operators.",
                );
            }
            Some(_) => {}
        }
    }
}

// ---------------------------------------------------------------------------
// Deterministic BLAKE3 seed derivation & Xoshiro256** PRNG
// ---------------------------------------------------------------------------

/// Derives a 32-byte deterministic substream seed from `(version, world_seed, node_id)`.
pub fn derive_node_seed(version: u32, world_seed: u64, node_id: &str) -> [u8; 32] {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"linkpoint.procedural.node.v1");
    hasher.update(&version.to_le_bytes());
    hasher.update(&world_seed.to_le_bytes());
    hasher.update(&(node_id.len() as u64).to_le_bytes());
    hasher.update(node_id.as_bytes());
    *hasher.finalize().as_bytes()
}

/// Deterministic Xoshiro256** PRNG seeded via BLAKE3 + SplitMix64.
#[derive(Debug, Clone)]
pub struct DeterministicRng {
    state: [u64; 4],
}

impl DeterministicRng {
    /// Creates a deterministic PRNG from a 32-byte seed digest.
    pub fn from_seed_bytes(seed: [u8; 32]) -> Self {
        let mut s = [
            u64::from_le_bytes([
                seed[0], seed[1], seed[2], seed[3], seed[4], seed[5], seed[6], seed[7],
            ]),
            u64::from_le_bytes([
                seed[8], seed[9], seed[10], seed[11], seed[12], seed[13], seed[14], seed[15],
            ]),
            u64::from_le_bytes([
                seed[16], seed[17], seed[18], seed[19], seed[20], seed[21], seed[22], seed[23],
            ]),
            u64::from_le_bytes([
                seed[24], seed[25], seed[26], seed[27], seed[28], seed[29], seed[30], seed[31],
            ]),
        ];
        if s == [0, 0, 0, 0] {
            let mut sm = 0x9E37_79B9_7F4A_7C15u64;
            for slot in &mut s {
                *slot = splitmix64(&mut sm);
            }
        }
        Self { state: s }
    }

    /// Generates the next deterministic `u64`.
    #[inline]
    pub fn next_u64(&mut self) -> u64 {
        let result = self.state[1].wrapping_mul(5).rotate_left(7).wrapping_mul(9);
        let t = self.state[1] << 17;
        self.state[2] ^= self.state[0];
        self.state[3] ^= self.state[1];
        self.state[1] ^= self.state[2];
        self.state[0] ^= self.state[3];
        self.state[2] ^= t;
        self.state[3] = self.state[3].rotate_left(45);
        result
    }

    /// Generates a deterministic `f64` uniformly distributed in `[0.0, 1.0)`.
    #[inline]
    pub fn next_f64(&mut self) -> f64 {
        ((self.next_u64() >> 11) as f64) * (1.0 / ((1u64 << 53) as f64))
    }

    /// Generates a deterministic `f64` in `[min, max)`.
    #[inline]
    pub fn next_range_f64(&mut self, min: f64, max: f64) -> f64 {
        min + (max - min) * self.next_f64()
    }
}

#[inline]
fn splitmix64(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

// ---------------------------------------------------------------------------
// Generated world output types & content hashing
// ---------------------------------------------------------------------------

/// Synthesized 2D terrain heightfield grid.
#[derive(Debug, Clone, PartialEq)]
pub struct Heightfield {
    pub width: u32,
    pub height: u32,
    pub cell_size: f32,
    pub heights: Vec<f32>,
}

impl Heightfield {
    /// Samples the heightfield using deterministic bilinear interpolation in world meters.
    pub fn sample_bilinear(&self, world_x: f32, world_z: f32) -> f32 {
        if self.width == 0 || self.height == 0 || self.heights.is_empty() {
            return 0.0;
        }
        let max_x = (self.width - 1) as f32;
        let max_z = (self.height - 1) as f32;
        let gx = (world_x / self.cell_size.max(1e-4)).clamp(0.0, max_x);
        let gz = (world_z / self.cell_size.max(1e-4)).clamp(0.0, max_z);

        let x0 = gx.floor() as u32;
        let z0 = gz.floor() as u32;
        let x1 = (x0 + 1).min(self.width - 1);
        let z1 = (z0 + 1).min(self.height - 1);
        let fx = gx - x0 as f32;
        let fz = gz - z0 as f32;

        let h00 = self.get(x0, z0);
        let h10 = self.get(x1, z0);
        let h01 = self.get(x0, z1);
        let h11 = self.get(x1, z1);

        let top = h00 + (h10 - h00) * fx;
        let bot = h01 + (h11 - h01) * fx;
        top + (bot - top) * fz
    }

    #[inline]
    pub fn get(&self, x: u32, z: u32) -> f32 {
        self.heights[(z * self.width + x) as usize]
    }

    /// Returns `(min_height, max_height)` across the grid.
    pub fn min_max(&self) -> (f32, f32) {
        let mut lo = f32::INFINITY;
        let mut hi = f32::NEG_INFINITY;
        for &h in &self.heights {
            lo = lo.min(h);
            hi = hi.max(h);
        }
        if lo.is_infinite() {
            (0.0, 0.0)
        } else {
            (lo, hi)
        }
    }

    /// Raw byte footprint of the synthesized heightmap samples.
    pub fn byte_size(&self) -> usize {
        self.heights.len() * std::mem::size_of::<f32>()
    }

    fn update_hash(&self, hasher: &mut blake3::Hasher) {
        hasher.update(b"heightfield");
        hasher.update(&self.width.to_le_bytes());
        hasher.update(&self.height.to_le_bytes());
        hash_f32(hasher, self.cell_size);
        hash_f32_slice(hasher, &self.heights);
    }
}

/// Synthesized procedural PBR surface material (albedo RGBA8 + roughness R8 + normal RGB8).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProceduralMaterial {
    pub width: u32,
    pub height: u32,
    pub albedo_rgba8: Vec<u8>,
    pub roughness_r8: Vec<u8>,
    pub normal_rgb8: Vec<u8>,
}

impl ProceduralMaterial {
    /// Raw byte footprint of all synthesized texture channels.
    pub fn byte_size(&self) -> usize {
        self.albedo_rgba8.len() + self.roughness_r8.len() + self.normal_rgb8.len()
    }

    fn update_hash(&self, hasher: &mut blake3::Hasher) {
        hasher.update(b"material");
        hasher.update(&self.width.to_le_bytes());
        hasher.update(&self.height.to_le_bytes());
        hasher.update(&self.albedo_rgba8);
        hasher.update(&self.roughness_r8);
        hasher.update(&self.normal_rgb8);
    }
}

/// Synthesized indexed 3D triangle mesh for modular architecture.
#[derive(Debug, Clone, PartialEq)]
pub struct ProceduralMesh {
    pub positions: Vec<[f32; 3]>,
    pub normals: Vec<[f32; 3]>,
    pub uvs: Vec<[f32; 2]>,
    pub indices: Vec<u32>,
    pub material_slot: Option<String>,
    pub instance_count: usize,
}

impl ProceduralMesh {
    /// Number of vertices in this mesh.
    pub fn vertex_count(&self) -> usize {
        self.positions.len()
    }

    /// Number of triangles in this mesh.
    pub fn triangle_count(&self) -> usize {
        self.indices.len() / 3
    }

    /// Raw byte footprint of vertex and index buffers.
    pub fn byte_size(&self) -> usize {
        self.positions.len() * 12
            + self.normals.len() * 12
            + self.uvs.len() * 8
            + self.indices.len() * 4
    }

    fn update_hash(&self, hasher: &mut blake3::Hasher) {
        hasher.update(b"mesh");
        hasher.update(&(self.positions.len() as u64).to_le_bytes());
        hash_f32_slice(hasher, self.positions.as_flattened());
        hash_f32_slice(hasher, self.normals.as_flattened());
        hash_f32_slice(hasher, self.uvs.as_flattened());
        hasher.update(&(self.indices.len() as u64).to_le_bytes());
        hash_u32_slice(hasher, &self.indices);
        if let Some(ref slot) = self.material_slot {
            hasher.update(&[1u8]);
            hasher.update(&(slot.len() as u64).to_le_bytes());
            hasher.update(slot.as_bytes());
        } else {
            hasher.update(&[0u8]);
        }
        hasher.update(&(self.instance_count as u64).to_le_bytes());
    }
}

/// Complete deterministic synthesis result produced by [`ProceduralEngine::generate`].
#[derive(Debug, Clone, PartialEq)]
pub struct GeneratedWorld {
    pub terrain_heightmap: Option<Heightfield>,
    pub architecture_meshes: Vec<(String, ProceduralMesh)>,
    pub materials: BTreeMap<String, ProceduralMaterial>,
    pub node_hashes: BTreeMap<String, [u8; 32]>,
    pub total_vertices: usize,
    pub total_instances: usize,
}

impl GeneratedWorld {
    /// Computes a deterministic 32-byte BLAKE3 hash over all generated outputs.
    pub fn content_hash(&self) -> [u8; 32] {
        let mut hasher = blake3::Hasher::new();
        hasher.update(b"linkpoint.procedural.world.v1");
        if let Some(ref terrain) = self.terrain_heightmap {
            hasher.update(&[1u8]);
            terrain.update_hash(&mut hasher);
        } else {
            hasher.update(&[0u8]);
        }
        hasher.update(&(self.architecture_meshes.len() as u64).to_le_bytes());
        for (id, mesh) in &self.architecture_meshes {
            hasher.update(&(id.len() as u64).to_le_bytes());
            hasher.update(id.as_bytes());
            mesh.update_hash(&mut hasher);
        }
        hasher.update(&(self.materials.len() as u64).to_le_bytes());
        for (slot, mat) in &self.materials {
            hasher.update(&(slot.len() as u64).to_le_bytes());
            hasher.update(slot.as_bytes());
            mat.update_hash(&mut hasher);
        }
        *hasher.finalize().as_bytes()
    }

    /// Hex-encoded BLAKE3 content hash of all generated outputs.
    pub fn content_hash_hex(&self) -> String {
        hex::encode(self.content_hash())
    }

    /// Total uncompressed byte footprint of all synthesized terrain, mesh, and material buffers.
    pub fn total_output_bytes(&self) -> usize {
        let terrain_bytes = self
            .terrain_heightmap
            .as_ref()
            .map_or(0, Heightfield::byte_size);
        let mesh_bytes: usize = self
            .architecture_meshes
            .iter()
            .map(|(_, m)| m.byte_size())
            .sum();
        let mat_bytes: usize = self
            .materials
            .values()
            .map(ProceduralMaterial::byte_size)
            .sum();
        terrain_bytes + mesh_bytes + mat_bytes
    }
}

const HASH_BATCH_BYTES: usize = 4096;

#[inline]
fn canonical_f32_le_bytes(v: f32) -> [u8; 4] {
    let canonical = if v == 0.0 { 0.0f32 } else { v };
    canonical.to_bits().to_le_bytes()
}

#[inline]
fn hash_f32(hasher: &mut blake3::Hasher, v: f32) {
    hasher.update(&canonical_f32_le_bytes(v));
}

fn hash_f32_slice(hasher: &mut blake3::Hasher, values: &[f32]) {
    let mut buf = [[0u8; 4]; HASH_BATCH_BYTES / 4];
    for chunk in values.chunks(buf.len()) {
        for (dst, &v) in buf.iter_mut().zip(chunk.iter()) {
            *dst = canonical_f32_le_bytes(v);
        }
        hasher.update(buf[..chunk.len()].as_flattened());
    }
}

fn hash_u32_slice(hasher: &mut blake3::Hasher, values: &[u32]) {
    let mut buf = [[0u8; 4]; HASH_BATCH_BYTES / 4];
    for chunk in values.chunks(buf.len()) {
        for (dst, &v) in buf.iter_mut().zip(chunk.iter()) {
            *dst = v.to_le_bytes();
        }
        hasher.update(buf[..chunk.len()].as_flattened());
    }
}

// ---------------------------------------------------------------------------
// Internal node value & execution engine
// ---------------------------------------------------------------------------

enum NodeValue {
    Terrain(Heightfield),
    Material(ProceduralMaterial),
    Architecture(ProceduralMesh),
}

impl NodeValue {
    fn kind(&self) -> ProceduralOperatorKind {
        match self {
            Self::Terrain(_) => ProceduralOperatorKind::Terrain,
            Self::Material(_) => ProceduralOperatorKind::Material,
            Self::Architecture(_) => ProceduralOperatorKind::Architecture,
        }
    }

    fn hash(&self) -> [u8; 32] {
        let mut hasher = blake3::Hasher::new();
        match self {
            Self::Terrain(h) => h.update_hash(&mut hasher),
            Self::Material(m) => m.update_hash(&mut hasher),
            Self::Architecture(a) => a.update_hash(&mut hasher),
        }
        *hasher.finalize().as_bytes()
    }
}

/// Top-level deterministic procedural world generator engine.
pub struct ProceduralEngine;

impl ProceduralEngine {
    /// Parses a JSON procedural recipe and returns a multi-issue validation report
    /// with plain-language remediation steps.
    pub fn validate_json(json: &str) -> ProceduralValidationReport {
        match ProceduralSpec::from_json_str(json) {
            Ok(spec) => spec.validate_report(),
            Err(err) => ProceduralValidationReport {
                issues: vec![ProceduralValidationIssue {
                    code: "procedural-json".to_string(),
                    node_id: None,
                    message: format!("Failed to parse procedural JSON: {err}"),
                    remediation: "Fix the JSON syntax and ensure procedural fields match docs/WORLD-FORMAT.md Section 11.".to_string(),
                }],
            },
        }
    }

    /// Parses, validates, and evaluates a JSON procedural recipe string.
    pub fn generate_from_json(json: &str) -> Result<GeneratedWorld, ProceduralError> {
        let spec = ProceduralSpec::from_json_str(json)?;
        Self::generate(&spec)
    }

    /// Validates and evaluates a [`ProceduralSpec`] DAG deterministically.
    pub fn generate(spec: &ProceduralSpec) -> Result<GeneratedWorld, ProceduralError> {
        let order = validate_and_sort(spec)?;
        let world_seed = spec.seed_u64()?;
        let budgets = EffectiveBudgets::from_optional(spec.budgets.as_ref());

        let (index_by_id, reachable, mut remaining_uses) = analyze_reachability_and_uses(spec);

        let mut material_slot_by_node: HashMap<&str, &str> = HashMap::new();
        for (slot, node_id) in &spec.outputs.materials {
            material_slot_by_node
                .entry(node_id.as_str())
                .or_insert(slot.as_str());
        }

        let reachable_count = reachable.iter().filter(|&&r| r).count();
        let mut values: HashMap<String, NodeValue> = HashMap::with_capacity(reachable_count);
        let mut node_hashes: BTreeMap<String, [u8; 32]> = BTreeMap::new();
        let mut used_vertices = 0usize;
        let mut used_instances = 0usize;

        for idx in order {
            if !reachable[idx] {
                continue;
            }
            let op = &spec.operators[idx];
            let node_seed = derive_node_seed(spec.version, world_seed, &op.id);
            let mut rng = DeterministicRng::from_seed_bytes(node_seed);

            let value = eval_operator(
                op,
                &values,
                &material_slot_by_node,
                budgets,
                &mut used_vertices,
                &mut used_instances,
                &mut rng,
            )?;

            node_hashes.insert(op.id.clone(), value.hash());

            // Release upstream intermediate buffers as soon as their last consumer finishes.
            for input_id in &op.inputs {
                if let Some(&dep_idx) = index_by_id.get(input_id.as_str()) {
                    remaining_uses[dep_idx] = remaining_uses[dep_idx].saturating_sub(1);
                    if remaining_uses[dep_idx] == 0 {
                        values.remove(input_id.as_str());
                    }
                }
            }

            if remaining_uses[idx] > 0 {
                values.insert(op.id.clone(), value);
            }
        }

        assemble_world(
            spec,
            &mut values,
            node_hashes,
            used_vertices,
            used_instances,
        )
    }
}

/// Computes backward reachability from `spec.outputs` and the total remaining
/// downstream consumer + output use count for each reachable operator.
fn analyze_reachability_and_uses(
    spec: &ProceduralSpec,
) -> (HashMap<&str, usize>, Vec<bool>, Vec<usize>) {
    let n = spec.operators.len();
    let mut index_by_id = HashMap::with_capacity(n);
    for (idx, op) in spec.operators.iter().enumerate() {
        index_by_id.insert(op.id.as_str(), idx);
    }

    let mut reachable = vec![false; n];
    let mut remaining_uses = vec![0usize; n];
    let mut stack = Vec::with_capacity(n);

    let mut mark_output = |id: &str| {
        if let Some(&idx) = index_by_id.get(id) {
            remaining_uses[idx] += 1;
            if !reachable[idx] {
                reachable[idx] = true;
                stack.push(idx);
            }
        }
    };

    if let Some(ref terrain_id) = spec.outputs.terrain_heightmap {
        mark_output(terrain_id);
    }
    for mesh_id in &spec.outputs.architecture_meshes {
        mark_output(mesh_id);
    }
    for mat_id in spec.outputs.materials.values() {
        mark_output(mat_id);
    }

    while let Some(idx) = stack.pop() {
        for input_id in &spec.operators[idx].inputs {
            if let Some(&dep_idx) = index_by_id.get(input_id.as_str()) {
                remaining_uses[dep_idx] += 1;
                if !reachable[dep_idx] {
                    reachable[dep_idx] = true;
                    stack.push(dep_idx);
                }
            }
        }
    }

    (index_by_id, reachable, remaining_uses)
}

fn eval_operator(
    op: &ProceduralOperator,
    values: &HashMap<String, NodeValue>,
    material_slot_by_node: &HashMap<&str, &str>,
    budgets: EffectiveBudgets,
    used_vertices: &mut usize,
    used_instances: &mut usize,
    rng: &mut DeterministicRng,
) -> Result<NodeValue, ProceduralError> {
    match op.kind {
        ProceduralOperatorKind::Terrain => eval_terrain_op(op, values, rng).map(NodeValue::Terrain),
        ProceduralOperatorKind::Material => {
            eval_material_op(op, budgets, rng).map(NodeValue::Material)
        }
        ProceduralOperatorKind::Architecture => eval_architecture_op(
            op,
            values,
            material_slot_by_node,
            budgets,
            used_vertices,
            used_instances,
            rng,
        )
        .map(NodeValue::Architecture),
    }
}

fn assemble_world(
    spec: &ProceduralSpec,
    values: &mut HashMap<String, NodeValue>,
    node_hashes: BTreeMap<String, [u8; 32]>,
    total_vertices: usize,
    total_instances: usize,
) -> Result<GeneratedWorld, ProceduralError> {
    let terrain_heightmap =
        spec.outputs
            .terrain_heightmap
            .as_ref()
            .and_then(|id| match values.remove(id) {
                Some(NodeValue::Terrain(h)) => Some(h),
                _ => None,
            });

    let mut architecture_meshes = Vec::with_capacity(spec.outputs.architecture_meshes.len());
    for id in &spec.outputs.architecture_meshes {
        if let Some(NodeValue::Architecture(mesh)) = values.remove(id) {
            architecture_meshes.push((id.clone(), mesh));
        }
    }

    let mut mat_output_uses: HashMap<&str, usize> =
        HashMap::with_capacity(spec.outputs.materials.len());
    for node_id in spec.outputs.materials.values() {
        *mat_output_uses.entry(node_id.as_str()).or_insert(0) += 1;
    }

    let mut materials = BTreeMap::new();
    for (slot, node_id) in &spec.outputs.materials {
        let remaining = mat_output_uses
            .get_mut(node_id.as_str())
            .expect("material output node counted");
        *remaining -= 1;
        if *remaining == 0 {
            if let Some(NodeValue::Material(mat)) = values.remove(node_id) {
                materials.insert(slot.clone(), mat);
            }
        } else if let Some(NodeValue::Material(mat)) = values.get(node_id) {
            materials.insert(slot.clone(), mat.clone());
        }
    }

    Ok(GeneratedWorld {
        terrain_heightmap,
        architecture_meshes,
        materials,
        node_hashes,
        total_vertices,
        total_instances,
    })
}

// ---------------------------------------------------------------------------
// Parameter extraction helpers
// ---------------------------------------------------------------------------

fn param_f64(op: &ProceduralOperator, key: &str, default: f64) -> Result<f64, ProceduralError> {
    match op.params.get(key) {
        None => Ok(default),
        Some(ProceduralParam::Num(n)) => Ok(*n),
        Some(_) => Err(ProceduralError::InvalidParamValue {
            node_id: op.id.clone(),
            key: key.to_string(),
            reason: "expected a numeric parameter".to_string(),
        }),
    }
}

fn param_usize(
    op: &ProceduralOperator,
    key: &str,
    default: usize,
) -> Result<usize, ProceduralError> {
    match op.params.get(key) {
        None => Ok(default),
        Some(ProceduralParam::Num(n)) if *n >= 0.0 && *n <= (usize::MAX as f64) => {
            Ok(n.round() as usize)
        }
        Some(_) => Err(ProceduralError::InvalidParamValue {
            node_id: op.id.clone(),
            key: key.to_string(),
            reason: "expected a non-negative integer parameter".to_string(),
        }),
    }
}

fn param_bool(op: &ProceduralOperator, key: &str, default: bool) -> Result<bool, ProceduralError> {
    match op.params.get(key) {
        None => Ok(default),
        Some(ProceduralParam::Bool(b)) => Ok(*b),
        Some(_) => Err(ProceduralError::InvalidParamValue {
            node_id: op.id.clone(),
            key: key.to_string(),
            reason: "expected a boolean parameter".to_string(),
        }),
    }
}

fn param_str<'a>(
    op: &'a ProceduralOperator,
    key: &str,
    default: &'a str,
) -> Result<&'a str, ProceduralError> {
    match op.params.get(key) {
        None => Ok(default),
        Some(ProceduralParam::Str(s)) => Ok(s.as_str()),
        Some(_) => Err(ProceduralError::InvalidParamValue {
            node_id: op.id.clone(),
            key: key.to_string(),
            reason: "expected a string parameter".to_string(),
        }),
    }
}

fn param_vec2(
    op: &ProceduralOperator,
    key: &str,
    default: [f64; 2],
) -> Result<[f64; 2], ProceduralError> {
    match op.params.get(key) {
        None => Ok(default),
        Some(ProceduralParam::Vec(v)) if v.len() == 2 => Ok([v[0], v[1]]),
        Some(_) => Err(ProceduralError::InvalidParamValue {
            node_id: op.id.clone(),
            key: key.to_string(),
            reason: "expected a 2-element numeric array".to_string(),
        }),
    }
}

fn param_vec3(
    op: &ProceduralOperator,
    key: &str,
    default: [f64; 3],
) -> Result<[f64; 3], ProceduralError> {
    match op.params.get(key) {
        None => Ok(default),
        Some(ProceduralParam::Vec(v)) if v.len() == 3 => Ok([v[0], v[1], v[2]]),
        Some(_) => Err(ProceduralError::InvalidParamValue {
            node_id: op.id.clone(),
            key: key.to_string(),
            reason: "expected a 3-element numeric array".to_string(),
        }),
    }
}

fn find_required_terrain<'a>(
    op: &ProceduralOperator,
    values: &'a HashMap<String, NodeValue>,
) -> Result<&'a Heightfield, ProceduralError> {
    let first_id = op
        .inputs
        .first()
        .ok_or_else(|| ProceduralError::MissingRequiredInput {
            node_id: op.id.clone(),
            op: op.op.clone(),
            expected_kind: ProceduralOperatorKind::Terrain,
        })?;
    let val = values
        .get(first_id)
        .ok_or_else(|| ProceduralError::UnknownInput {
            node_id: op.id.clone(),
            input_id: first_id.clone(),
        })?;
    match val {
        NodeValue::Terrain(hf) => Ok(hf),
        other => Err(ProceduralError::InputKindMismatch {
            node_id: op.id.clone(),
            input_id: first_id.clone(),
            expected: ProceduralOperatorKind::Terrain,
            actual: other.kind(),
        }),
    }
}

// ---------------------------------------------------------------------------
// Deterministic 2D value noise & terrain operators
// ---------------------------------------------------------------------------

#[inline]
fn lattice_hash_2d(seed: u64, x: i64, y: i64) -> f64 {
    let mut h = seed;
    h ^= (x as u64).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    h ^= (y as u64).wrapping_mul(0x94D0_49BB_1331_11EB);
    h ^= h >> 30;
    h = h.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    h ^= h >> 27;
    h = h.wrapping_mul(0x94D0_49BB_1331_11EB);
    h ^= h >> 31;
    ((h >> 11) as f64) / ((1u64 << 53) as f64) * 2.0 - 1.0
}

fn value_noise_2d(x: f64, y: f64, seed: u64) -> f64 {
    let xi = x.floor() as i64;
    let yi = y.floor() as i64;
    let xf = x - xi as f64;
    let yf = y - yi as f64;
    let u = xf * xf * (3.0 - 2.0 * xf);
    let v = yf * yf * (3.0 - 2.0 * yf);

    let n00 = lattice_hash_2d(seed, xi, yi);
    let n10 = lattice_hash_2d(seed, xi + 1, yi);
    let n01 = lattice_hash_2d(seed, xi, yi + 1);
    let n11 = lattice_hash_2d(seed, xi + 1, yi + 1);

    let nx0 = n00 + (n10 - n00) * u;
    let nx1 = n01 + (n11 - n01) * u;
    nx0 + (nx1 - nx0) * v
}

fn eval_terrain_op(
    op: &ProceduralOperator,
    values: &HashMap<String, NodeValue>,
    rng: &mut DeterministicRng,
) -> Result<Heightfield, ProceduralError> {
    match op.op.as_str() {
        "fbm_heightfield" => op_fbm_heightfield(op, rng),
        "ridged_multifractal" => op_ridged_multifractal(op, values, rng),
        "hydraulic_erosion" => op_hydraulic_erosion(op, values, rng),
        "terrace_clamp" => op_terrace_clamp(op, values),
        _ => Err(ProceduralError::UnknownOperator {
            node_id: op.id.clone(),
            kind: op.kind,
            op: op.op.clone(),
        }),
    }
}

fn terrain_resolution(op: &ProceduralOperator) -> Result<u32, ProceduralError> {
    let res = param_usize(op, "resolution", 64)?;
    if res < 2 || res > ProceduralLimits::MAX_TERRAIN_RESOLUTION as usize {
        return Err(ProceduralError::InvalidParamValue {
            node_id: op.id.clone(),
            key: "resolution".to_string(),
            reason: format!(
                "must be within 2..={}",
                ProceduralLimits::MAX_TERRAIN_RESOLUTION
            ),
        });
    }
    Ok(res as u32)
}

fn op_fbm_heightfield(
    op: &ProceduralOperator,
    rng: &mut DeterministicRng,
) -> Result<Heightfield, ProceduralError> {
    let res = terrain_resolution(op)?;
    let octaves = param_usize(op, "octaves", 5)?.clamp(1, 12);
    let frequency = param_f64(op, "frequency", 0.015)?.max(1e-6);
    let amplitude = param_f64(op, "amplitude", 32.0)?;
    let lacunarity = param_f64(op, "lacunarity", 2.0)?.max(1.0);
    let persistence = param_f64(op, "persistence", 0.5)?.clamp(0.01, 1.0);
    let cell_size = param_f64(op, "cellSize", 4.0)?.max(0.1) as f32;

    let base_seed = rng.next_u64();
    let mut heights = vec![0.0f32; (res * res) as usize];

    for z in 0..res {
        for x in 0..res {
            let wx = x as f64 * cell_size as f64;
            let wz = z as f64 * cell_size as f64;
            let mut sum = 0.0;
            let mut norm = 0.0;
            let mut amp = 1.0;
            let mut freq = frequency;
            for oct in 0..octaves {
                let oct_seed =
                    base_seed.wrapping_add((oct as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15));
                sum += amp * value_noise_2d(wx * freq, wz * freq, oct_seed);
                norm += amp;
                amp *= persistence;
                freq *= lacunarity;
            }
            let h = ((sum / norm) * 0.5 + 0.5) * amplitude;
            heights[(z * res + x) as usize] = h as f32;
        }
    }

    Ok(Heightfield {
        width: res,
        height: res,
        cell_size,
        heights,
    })
}

fn op_ridged_multifractal(
    op: &ProceduralOperator,
    values: &HashMap<String, NodeValue>,
    rng: &mut DeterministicRng,
) -> Result<Heightfield, ProceduralError> {
    let upstream = if let Some(first_id) = op.inputs.first() {
        match values.get(first_id) {
            Some(NodeValue::Terrain(hf)) => Some(hf),
            Some(other) => {
                return Err(ProceduralError::InputKindMismatch {
                    node_id: op.id.clone(),
                    input_id: first_id.clone(),
                    expected: ProceduralOperatorKind::Terrain,
                    actual: other.kind(),
                });
            }
            None => None,
        }
    } else {
        None
    };

    let res = upstream.map_or_else(|| terrain_resolution(op), |hf| Ok(hf.width))?;
    let cell_size = upstream.map_or_else(
        || param_f64(op, "cellSize", 4.0).map(|v| v.max(0.1) as f32),
        |hf| Ok(hf.cell_size),
    )?;
    let octaves = param_usize(op, "octaves", 5)?.clamp(1, 12);
    let frequency = param_f64(op, "frequency", 0.02)?.max(1e-6);
    let amplitude = param_f64(op, "amplitude", 24.0)?;
    let lacunarity = param_f64(op, "lacunarity", 2.0)?.max(1.0);
    let gain = param_f64(op, "gain", 0.5)?.clamp(0.05, 1.0);

    let base_seed = rng.next_u64();
    let mut heights = upstream.map_or_else(
        || vec![0.0f32; (res * res) as usize],
        |hf| hf.heights.clone(),
    );

    for z in 0..res {
        for x in 0..res {
            let wx = x as f64 * cell_size as f64;
            let wz = z as f64 * cell_size as f64;
            let mut sum = 0.0;
            let mut weight = 1.0;
            let mut amp = 1.0;
            let mut freq = frequency;
            let mut norm = 0.0;
            for oct in 0..octaves {
                let oct_seed =
                    base_seed.wrapping_add((oct as u64).wrapping_mul(0xBF58_476D_1CE4_E5B9));
                let n = 1.0 - value_noise_2d(wx * freq, wz * freq, oct_seed).abs();
                let signal = n * n * weight;
                weight = (signal * 2.0).clamp(0.0, 1.0);
                sum += signal * amp;
                norm += amp;
                amp *= gain;
                freq *= lacunarity;
            }
            let idx = (z * res + x) as usize;
            heights[idx] += ((sum / norm) * amplitude) as f32;
        }
    }

    Ok(Heightfield {
        width: res,
        height: res,
        cell_size,
        heights,
    })
}

fn op_hydraulic_erosion(
    op: &ProceduralOperator,
    values: &HashMap<String, NodeValue>,
    rng: &mut DeterministicRng,
) -> Result<Heightfield, ProceduralError> {
    let base = find_required_terrain(op, values)?;
    let iterations = param_usize(op, "iterations", 2000)?;
    if iterations > ProceduralLimits::MAX_EROSION_ITERATIONS {
        return Err(ProceduralError::InvalidParamValue {
            node_id: op.id.clone(),
            key: "iterations".to_string(),
            reason: format!("must be <= {}", ProceduralLimits::MAX_EROSION_ITERATIONS),
        });
    }
    let talus_angle = param_f64(op, "talusAngle", 0.75)?.clamp(0.05, 4.0) as f32;
    let erosion_rate = param_f64(op, "erosionRate", 0.25)?.clamp(0.01, 1.0) as f32;
    let deposition_rate = param_f64(op, "depositionRate", 0.25)?.clamp(0.01, 1.0) as f32;

    let mut hf = base.clone();
    let w = hf.width as usize;
    let h = hf.height as usize;

    for _ in 0..iterations {
        let mut px = rng.next_range_f64(1.0, (w - 2).max(1) as f64) as f32;
        let mut pz = rng.next_range_f64(1.0, (h - 2).max(1) as f64) as f32;
        let mut sediment = 0.0f32;
        let mut water = 1.0f32;

        for _step in 0..24 {
            let ix = (px as usize).clamp(1, w.saturating_sub(2));
            let iz = (pz as usize).clamp(1, h.saturating_sub(2));
            let idx = iz * w + ix;
            let gx = (hf.heights[idx + 1] - hf.heights[idx - 1]) * 0.5;
            let gz = (hf.heights[idx + w] - hf.heights[idx - w]) * 0.5;
            let grad_len = (gx * gx + gz * gz).sqrt();
            if grad_len < 1e-4 {
                hf.heights[idx] += sediment * deposition_rate;
                break;
            }
            let nx = px - gx / grad_len;
            let nz = pz - gz / grad_len;
            if nx < 1.0 || nz < 1.0 || nx >= (w - 1) as f32 || nz >= (h - 1) as f32 {
                break;
            }
            let nidx = (nz as usize) * w + (nx as usize);
            let delta_h = hf.heights[nidx] - hf.heights[idx];
            if delta_h >= 0.0 {
                let deposit = sediment.min(delta_h);
                hf.heights[idx] += deposit;
                break;
            }
            let capacity = (-delta_h * water * 4.0).max(0.01);
            if sediment > capacity {
                let deposit = (sediment - capacity) * deposition_rate;
                hf.heights[idx] += deposit;
                sediment -= deposit;
            } else {
                let erode = ((capacity - sediment) * erosion_rate).min(-delta_h);
                hf.heights[idx] -= erode;
                sediment += erode;
            }
            px = nx;
            pz = nz;
            water *= 0.94;
        }
    }

    let max_talus = talus_angle * hf.cell_size;
    apply_thermal_talus_pass(&mut hf, max_talus);
    Ok(hf)
}

fn apply_thermal_talus_pass(hf: &mut Heightfield, max_talus: f32) {
    let w = hf.width as usize;
    let h = hf.height as usize;
    let src = hf.heights.clone();
    for z in 1..h.saturating_sub(1) {
        for x in 1..w.saturating_sub(1) {
            let idx = z * w + x;
            let center = src[idx];
            let neighbors = [idx - 1, idx + 1, idx - w, idx + w];
            let mut max_diff = 0.0f32;
            let mut lowest = idx;
            for n in neighbors {
                let diff = center - src[n];
                if diff > max_diff {
                    max_diff = diff;
                    lowest = n;
                }
            }
            if max_diff > max_talus {
                let transfer = (max_diff - max_talus) * 0.25;
                hf.heights[idx] -= transfer;
                hf.heights[lowest] += transfer;
            }
        }
    }
}

fn op_terrace_clamp(
    op: &ProceduralOperator,
    values: &HashMap<String, NodeValue>,
) -> Result<Heightfield, ProceduralError> {
    let base = find_required_terrain(op, values)?;
    let steps = param_usize(op, "steps", 6)?.clamp(1, 64) as f32;
    let sharpness = param_f64(op, "sharpness", 0.65)?.clamp(0.0, 1.0) as f32;
    let (lo, hi) = base.min_max();
    let min_h = param_f64(op, "minHeight", f64::from(lo))? as f32;
    let max_h = param_f64(op, "maxHeight", f64::from(hi))? as f32;
    let span = (max_h - min_h).max(1e-4);

    let mut hf = base.clone();
    for h in &mut hf.heights {
        let clamped = h.clamp(min_h, max_h);
        let t = (clamped - min_h) / span;
        let scaled = t * steps;
        let stepped = scaled.floor() / steps;
        let blended = t * (1.0 - sharpness) + stepped * sharpness;
        *h = min_h + blended * span;
    }
    Ok(hf)
}

// ---------------------------------------------------------------------------
// Procedural PBR material operators
// ---------------------------------------------------------------------------

fn eval_material_op(
    op: &ProceduralOperator,
    budgets: EffectiveBudgets,
    rng: &mut DeterministicRng,
) -> Result<ProceduralMaterial, ProceduralError> {
    let default_res = 128usize.min(budgets.max_texture_resolution);
    let requested = param_usize(op, "resolution", default_res)?;
    if requested == 0 {
        return Err(ProceduralError::InvalidParamValue {
            node_id: op.id.clone(),
            key: "resolution".to_string(),
            reason: "resolution must be at least 1".to_string(),
        });
    }
    if requested > budgets.max_texture_resolution {
        return Err(ProceduralError::TextureResolutionBudgetExceeded {
            node_id: op.id.clone(),
            requested,
            limit: budgets.max_texture_resolution,
        });
    }

    match op.op.as_str() {
        "cellular_stone" => op_cellular_stone(op, requested as u32, rng),
        "weathered_timber" => op_weathered_timber(op, requested as u32, rng),
        "brushed_metal" => op_brushed_metal(op, requested as u32, rng),
        _ => Err(ProceduralError::UnknownOperator {
            node_id: op.id.clone(),
            kind: op.kind,
            op: op.op.clone(),
        }),
    }
}

fn stone_palette_rgb(name: &str) -> ([f32; 3], [f32; 3]) {
    match name {
        "coastal_granite" => ([0.44, 0.46, 0.48], [0.22, 0.23, 0.25]),
        "warm_sandstone" => ([0.72, 0.61, 0.45], [0.40, 0.33, 0.24]),
        "basalt" => ([0.24, 0.25, 0.27], [0.11, 0.12, 0.13]),
        _ => ([0.52, 0.51, 0.49], [0.26, 0.25, 0.24]),
    }
}

fn op_cellular_stone(
    op: &ProceduralOperator,
    res: u32,
    rng: &mut DeterministicRng,
) -> Result<ProceduralMaterial, ProceduralError> {
    let scale = param_f64(op, "scale", 8.0)?.clamp(1.0, 64.0);
    let base_roughness = param_f64(op, "roughness", 0.85)?.clamp(0.05, 1.0) as f32;
    let palette = param_str(op, "palette", "coastal_granite")?;
    let (stone_rgb, mortar_rgb) = stone_palette_rgb(palette);

    let seed = rng.next_u64();
    let count = (res * res) as usize;
    let mut albedo = vec![0u8; count * 4];
    let mut roughness = vec![0u8; count];
    let mut height_buf = vec![0.0f32; count];

    for y in 0..res {
        for x in 0..res {
            let u = (x as f64 / res as f64) * scale;
            let v = (y as f64 / res as f64) * scale;
            let (f1, f2, cell_tone) = worley_2d(u, v, scale.round() as i64, seed);
            let edge = ((f2 - f1) * 5.0).clamp(0.0, 1.0) as f32;
            let grain = (value_noise_2d(u * 4.0, v * 4.0, seed ^ 0xA5A5_5A5A) * 0.08) as f32;
            let tone = (0.85 + cell_tone as f32 * 0.3 + grain).clamp(0.4, 1.2);

            let idx = (y * res + x) as usize;
            height_buf[idx] = edge * 0.8 + grain * 0.2;
            let r = (mortar_rgb[0] + (stone_rgb[0] * tone - mortar_rgb[0]) * edge).clamp(0.0, 1.0);
            let g = (mortar_rgb[1] + (stone_rgb[1] * tone - mortar_rgb[1]) * edge).clamp(0.0, 1.0);
            let b = (mortar_rgb[2] + (stone_rgb[2] * tone - mortar_rgb[2]) * edge).clamp(0.0, 1.0);
            albedo[idx * 4] = to_u8(r);
            albedo[idx * 4 + 1] = to_u8(g);
            albedo[idx * 4 + 2] = to_u8(b);
            albedo[idx * 4 + 3] = 255;

            let rough = (base_roughness + (1.0 - edge) * 0.12 - grain * 0.3).clamp(0.05, 1.0);
            roughness[idx] = to_u8(rough);
        }
    }

    let normal_rgb8 = derive_normal_map(&height_buf, res, 2.0);
    Ok(ProceduralMaterial {
        width: res,
        height: res,
        albedo_rgba8: albedo,
        roughness_r8: roughness,
        normal_rgb8,
    })
}

fn worley_2d(x: f64, y: f64, period: i64, seed: u64) -> (f64, f64, f64) {
    let cx = x.floor() as i64;
    let cy = y.floor() as i64;
    let p = period.max(1);
    let mut f1_sq = f64::INFINITY;
    let mut f2_sq = f64::INFINITY;
    let mut best_tone = 0.0;

    for dy in -1..=1 {
        for dx in -1..=1 {
            let gx = cx + dx;
            let gy = cy + dy;
            let wx = gx.rem_euclid(p);
            let wy = gy.rem_euclid(p);
            let jx = lattice_hash_2d(seed, wx, wy) * 0.4 + 0.5;
            let jy = lattice_hash_2d(seed ^ 0x517C_C1B7_2722_0A95, wx, wy) * 0.4 + 0.5;
            let ox = gx as f64 + jx - x;
            let oy = gy as f64 + jy - y;
            let dist_sq = ox * ox + oy * oy;
            if dist_sq < f1_sq {
                f2_sq = f1_sq;
                f1_sq = dist_sq;
                best_tone = lattice_hash_2d(seed ^ 0x9E37_79B9_7F4A_7C15, wx, wy) * 0.5 + 0.5;
            } else if dist_sq < f2_sq {
                f2_sq = dist_sq;
            }
        }
    }
    (f1_sq.sqrt(), f2_sq.sqrt(), best_tone)
}

fn op_weathered_timber(
    op: &ProceduralOperator,
    res: u32,
    rng: &mut DeterministicRng,
) -> Result<ProceduralMaterial, ProceduralError> {
    let planks = param_usize(op, "planks", 6)?.clamp(1, 32) as f64;
    let base_roughness = param_f64(op, "roughness", 0.78)?.clamp(0.05, 1.0) as f32;
    let seed = rng.next_u64();

    let count = (res * res) as usize;
    let mut albedo = vec![0u8; count * 4];
    let mut roughness = vec![0u8; count];
    let mut height_buf = vec![0.0f32; count];

    for y in 0..res {
        for x in 0..res {
            let u = x as f64 / res as f64;
            let v = y as f64 / res as f64;
            let plank_pos = v * planks;
            let plank_id = plank_pos.floor() as i64;
            let plank_frac = plank_pos.fract();
            let seam = if !(0.03..=0.97).contains(&plank_frac) {
                0.25f32
            } else {
                1.0f32
            };
            let grain = value_noise_2d(u * 4.0, (v + plank_id as f64 * 0.37) * 32.0, seed);
            let ring = ((grain * 6.0).sin() * 0.5 + 0.5) as f32;
            let shade = (0.65 + ring * 0.35) * seam;

            let idx = (y * res + x) as usize;
            height_buf[idx] = shade * 0.7;
            albedo[idx * 4] = to_u8((0.46 * shade).clamp(0.0, 1.0));
            albedo[idx * 4 + 1] = to_u8((0.33 * shade).clamp(0.0, 1.0));
            albedo[idx * 4 + 2] = to_u8((0.22 * shade).clamp(0.0, 1.0));
            albedo[idx * 4 + 3] = 255;
            roughness[idx] = to_u8((base_roughness + (1.0 - seam) * 0.15).clamp(0.05, 1.0));
        }
    }

    let normal_rgb8 = derive_normal_map(&height_buf, res, 1.5);
    Ok(ProceduralMaterial {
        width: res,
        height: res,
        albedo_rgba8: albedo,
        roughness_r8: roughness,
        normal_rgb8,
    })
}

fn op_brushed_metal(
    op: &ProceduralOperator,
    res: u32,
    rng: &mut DeterministicRng,
) -> Result<ProceduralMaterial, ProceduralError> {
    let streak_scale = param_f64(op, "streakScale", 24.0)?.clamp(2.0, 128.0);
    let base_roughness = param_f64(op, "roughness", 0.32)?.clamp(0.05, 1.0) as f32;
    let seed = rng.next_u64();

    let count = (res * res) as usize;
    let mut albedo = vec![0u8; count * 4];
    let mut roughness = vec![0u8; count];
    let mut height_buf = vec![0.0f32; count];

    for y in 0..res {
        for x in 0..res {
            let u = x as f64 / res as f64;
            let v = y as f64 / res as f64;
            let streak = value_noise_2d(u * 2.0, v * streak_scale, seed) as f32;
            let tone = (0.68 + streak * 0.12).clamp(0.3, 0.95);
            let idx = (y * res + x) as usize;
            height_buf[idx] = 0.5 + streak * 0.15;
            albedo[idx * 4] = to_u8(tone);
            albedo[idx * 4 + 1] = to_u8((tone * 1.01).min(1.0));
            albedo[idx * 4 + 2] = to_u8((tone * 1.04).min(1.0));
            albedo[idx * 4 + 3] = 255;
            roughness[idx] = to_u8((base_roughness + streak * 0.08).clamp(0.05, 1.0));
        }
    }

    let normal_rgb8 = derive_normal_map(&height_buf, res, 1.0);
    Ok(ProceduralMaterial {
        width: res,
        height: res,
        albedo_rgba8: albedo,
        roughness_r8: roughness,
        normal_rgb8,
    })
}

fn derive_normal_map(height_buf: &[f32], res: u32, strength: f32) -> Vec<u8> {
    let mut normals = vec![0u8; (res * res * 3) as usize];
    let r = res as i32;
    let sample = |x: i32, y: i32| -> f32 {
        let wx = x.rem_euclid(r) as u32;
        let wy = y.rem_euclid(r) as u32;
        height_buf[(wy * res + wx) as usize]
    };

    for y in 0..r {
        for x in 0..r {
            let dx = (sample(x + 1, y) - sample(x - 1, y)) * strength;
            let dy = (sample(x, y + 1) - sample(x, y - 1)) * strength;
            let len = (dx * dx + dy * dy + 1.0).sqrt();
            let nx = -dx / len;
            let ny = -dy / len;
            let nz = 1.0 / len;
            let idx = ((y as u32 * res + x as u32) * 3) as usize;
            normals[idx] = to_u8(nx * 0.5 + 0.5);
            normals[idx + 1] = to_u8(ny * 0.5 + 0.5);
            normals[idx + 2] = to_u8(nz * 0.5 + 0.5);
        }
    }
    normals
}

#[inline]
fn to_u8(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0).round() as u8
}

// ---------------------------------------------------------------------------
// Modular architecture mesh operators
// ---------------------------------------------------------------------------

struct MeshBuilder<'a> {
    node_id: &'a str,
    budgets: EffectiveBudgets,
    used_vertices: &'a mut usize,
    used_instances: &'a mut usize,
    positions: Vec<[f32; 3]>,
    normals: Vec<[f32; 3]>,
    uvs: Vec<[f32; 2]>,
    indices: Vec<u32>,
    local_instances: usize,
}

impl<'a> MeshBuilder<'a> {
    fn new(
        node_id: &'a str,
        budgets: EffectiveBudgets,
        used_vertices: &'a mut usize,
        used_instances: &'a mut usize,
    ) -> Self {
        Self {
            node_id,
            budgets,
            used_vertices,
            used_instances,
            positions: Vec::new(),
            normals: Vec::new(),
            uvs: Vec::new(),
            indices: Vec::new(),
            local_instances: 0,
        }
    }

    fn reserve(&mut self, verts: usize, instances: usize) -> Result<(), ProceduralError> {
        let next_verts = self.used_vertices.saturating_add(verts);
        if next_verts > self.budgets.max_vertices {
            return Err(ProceduralError::VertexBudgetExceeded {
                node_id: self.node_id.to_string(),
                used: next_verts,
                limit: self.budgets.max_vertices,
            });
        }
        let next_inst = self.used_instances.saturating_add(instances);
        if next_inst > self.budgets.max_instances {
            return Err(ProceduralError::InstanceBudgetExceeded {
                node_id: self.node_id.to_string(),
                used: next_inst,
                limit: self.budgets.max_instances,
            });
        }
        *self.used_vertices = next_verts;
        *self.used_instances = next_inst;
        self.local_instances += instances;
        Ok(())
    }

    fn push_box(&mut self, center: [f32; 3], size: [f32; 3]) -> Result<(), ProceduralError> {
        self.reserve(24, 1)?;
        let hx = size[0] * 0.5;
        let hy = size[1] * 0.5;
        let hz = size[2] * 0.5;
        let [cx, cy, cz] = center;

        let faces: [([f32; 3], [[f32; 3]; 4]); 6] = [
            (
                [0.0, 0.0, 1.0],
                [
                    [cx - hx, cy - hy, cz + hz],
                    [cx + hx, cy - hy, cz + hz],
                    [cx + hx, cy + hy, cz + hz],
                    [cx - hx, cy + hy, cz + hz],
                ],
            ),
            (
                [0.0, 0.0, -1.0],
                [
                    [cx + hx, cy - hy, cz - hz],
                    [cx - hx, cy - hy, cz - hz],
                    [cx - hx, cy + hy, cz - hz],
                    [cx + hx, cy + hy, cz - hz],
                ],
            ),
            (
                [1.0, 0.0, 0.0],
                [
                    [cx + hx, cy - hy, cz + hz],
                    [cx + hx, cy - hy, cz - hz],
                    [cx + hx, cy + hy, cz - hz],
                    [cx + hx, cy + hy, cz + hz],
                ],
            ),
            (
                [-1.0, 0.0, 0.0],
                [
                    [cx - hx, cy - hy, cz - hz],
                    [cx - hx, cy - hy, cz + hz],
                    [cx - hx, cy + hy, cz + hz],
                    [cx - hx, cy + hy, cz - hz],
                ],
            ),
            (
                [0.0, 1.0, 0.0],
                [
                    [cx - hx, cy + hy, cz + hz],
                    [cx + hx, cy + hy, cz + hz],
                    [cx + hx, cy + hy, cz - hz],
                    [cx - hx, cy + hy, cz - hz],
                ],
            ),
            (
                [0.0, -1.0, 0.0],
                [
                    [cx - hx, cy - hy, cz - hz],
                    [cx + hx, cy - hy, cz - hz],
                    [cx + hx, cy - hy, cz + hz],
                    [cx - hx, cy - hy, cz + hz],
                ],
            ),
        ];

        for (normal, corners) in faces {
            let base = self.positions.len() as u32;
            self.positions.extend_from_slice(&corners);
            self.normals.extend_from_slice(&[normal; 4]);
            self.uvs
                .extend_from_slice(&[[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]]);
            self.indices
                .extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
        }
        Ok(())
    }

    fn push_cylinder(
        &mut self,
        base_center: [f32; 3],
        radius: f32,
        height: f32,
        sides: usize,
    ) -> Result<(), ProceduralError> {
        let s = sides.max(4);
        self.reserve(s * 4, 1)?;
        let [cx, cy, cz] = base_center;

        for i in 0..s {
            let a0 = (i as f32 / s as f32) * std::f32::consts::TAU;
            let a1 = ((i + 1) as f32 / s as f32) * std::f32::consts::TAU;
            let (s0, c0) = a0.sin_cos();
            let (s1, c1) = a1.sin_cos();
            let n0 = [c0, 0.0, s0];
            let n1 = [c1, 0.0, s1];

            let base = self.positions.len() as u32;
            self.positions
                .push([cx + c0 * radius, cy, cz + s0 * radius]);
            self.positions
                .push([cx + c1 * radius, cy, cz + s1 * radius]);
            self.positions
                .push([cx + c1 * radius, cy + height, cz + s1 * radius]);
            self.positions
                .push([cx + c0 * radius, cy + height, cz + s0 * radius]);
            self.normals.extend_from_slice(&[n0, n1, n1, n0]);
            let u0 = i as f32 / s as f32;
            let u1 = (i + 1) as f32 / s as f32;
            self.uvs
                .extend_from_slice(&[[u0, 0.0], [u1, 0.0], [u1, 1.0], [u0, 1.0]]);
            self.indices
                .extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
        }
        Ok(())
    }

    fn finish(self, material_slot: Option<String>) -> ProceduralMesh {
        ProceduralMesh {
            positions: self.positions,
            normals: self.normals,
            uvs: self.uvs,
            indices: self.indices,
            material_slot,
            instance_count: self.local_instances,
        }
    }
}

fn resolve_arch_inputs<'a>(
    op: &ProceduralOperator,
    values: &'a HashMap<String, NodeValue>,
    material_slot_by_node: &'a HashMap<&str, &str>,
) -> (Option<&'a Heightfield>, Option<String>) {
    let mut terrain = None;
    let mut material_slot = None;
    for input_id in &op.inputs {
        if let Some(val) = values.get(input_id) {
            match val {
                NodeValue::Terrain(hf) if terrain.is_none() => terrain = Some(hf),
                NodeValue::Material(_) if material_slot.is_none() => {
                    let slot = material_slot_by_node
                        .get(input_id.as_str())
                        .copied()
                        .unwrap_or(input_id.as_str());
                    material_slot = Some(slot.to_string());
                }
                _ => {}
            }
        }
    }
    (terrain, material_slot)
}

fn eval_architecture_op(
    op: &ProceduralOperator,
    values: &HashMap<String, NodeValue>,
    material_slot_by_node: &HashMap<&str, &str>,
    budgets: EffectiveBudgets,
    used_vertices: &mut usize,
    used_instances: &mut usize,
    rng: &mut DeterministicRng,
) -> Result<ProceduralMesh, ProceduralError> {
    let (terrain, material_slot) = resolve_arch_inputs(op, values, material_slot_by_node);
    let mut builder = MeshBuilder::new(&op.id, budgets, used_vertices, used_instances);

    match op.op.as_str() {
        "modular_bastion" => op_modular_bastion(op, terrain, &mut builder, rng)?,
        "column_arcade" => op_column_arcade(op, terrain, &mut builder)?,
        _ => {
            return Err(ProceduralError::UnknownOperator {
                node_id: op.id.clone(),
                kind: op.kind,
                op: op.op.clone(),
            });
        }
    }

    Ok(builder.finish(material_slot))
}

fn op_modular_bastion(
    op: &ProceduralOperator,
    terrain: Option<&Heightfield>,
    builder: &mut MeshBuilder<'_>,
    rng: &mut DeterministicRng,
) -> Result<(), ProceduralError> {
    let floors = param_usize(op, "floors", 3)?.clamp(1, 32);
    let footprint = param_vec2(op, "footprint", [24.0, 24.0])?;
    let origin = param_vec3(op, "origin", [0.0, 0.0, 0.0])?;
    let floor_height = param_f64(op, "floorHeight", 4.0)?.clamp(2.0, 12.0) as f32;
    let crenellations = param_bool(op, "crenellations", true)?;

    let width = footprint[0].max(2.0) as f32;
    let depth = footprint[1].max(2.0) as f32;
    let ox = origin[0] as f32;
    let oz = origin[1] as f32;
    let base_y = terrain.map_or(origin[2] as f32, |hf| hf.sample_bilinear(ox, oz));

    // Foundation plinth slightly recessed into terrain for slope grounding.
    builder.push_box([ox, base_y - 0.5, oz], [width + 1.2, 2.0, depth + 1.2])?;

    // Stacked main keep tiers with subtle deterministic taper.
    let mut top_y = base_y + 0.5;
    for floor in 0..floors {
        let inset = floor as f32 * 0.35;
        let fw = (width - inset).max(2.0);
        let fd = (depth - inset).max(2.0);
        let jitter = (rng.next_f64() as f32 - 0.5) * 0.04;
        builder.push_box(
            [ox + jitter, top_y + floor_height * 0.5, oz - jitter],
            [fw, floor_height, fd],
        )?;
        top_y += floor_height;
    }

    // Four corner buttress towers.
    let tower_w = (width.min(depth) * 0.22).clamp(1.5, 5.0);
    let tower_h = top_y - base_y + 1.5;
    let tower_cy = base_y + tower_h * 0.5;
    for sx in [-1.0f32, 1.0f32] {
        for sz in [-1.0f32, 1.0f32] {
            builder.push_box(
                [ox + sx * width * 0.5, tower_cy, oz + sz * depth * 0.5],
                [tower_w, tower_h, tower_w],
            )?;
        }
    }

    if crenellations {
        add_bastion_crenellations(builder, [ox, top_y, oz], width, depth)?;
    }

    Ok(())
}

fn add_bastion_crenellations(
    builder: &mut MeshBuilder<'_>,
    roof_origin: [f32; 3],
    width: f32,
    depth: f32,
) -> Result<(), ProceduralError> {
    let [ox, top_y, oz] = roof_origin;
    let merlon_w = 1.4f32;
    let merlon_h = 1.2f32;
    let step = 2.8f32;
    let count_x = ((width / step).floor() as usize).clamp(2, 32);
    let count_z = ((depth / step).floor() as usize).clamp(2, 32);

    for i in 0..count_x {
        let t = (i as f32 + 0.5) / count_x as f32 - 0.5;
        let mx = ox + t * (width - merlon_w);
        builder.push_box(
            [mx, top_y + merlon_h * 0.5, oz + depth * 0.48],
            [merlon_w, merlon_h, 0.8],
        )?;
        builder.push_box(
            [mx, top_y + merlon_h * 0.5, oz - depth * 0.48],
            [merlon_w, merlon_h, 0.8],
        )?;
    }
    for i in 0..count_z {
        let t = (i as f32 + 0.5) / count_z as f32 - 0.5;
        let mz = oz + t * (depth - merlon_w);
        builder.push_box(
            [ox + width * 0.48, top_y + merlon_h * 0.5, mz],
            [0.8, merlon_h, merlon_w],
        )?;
        builder.push_box(
            [ox - width * 0.48, top_y + merlon_h * 0.5, mz],
            [0.8, merlon_h, merlon_w],
        )?;
    }
    Ok(())
}

fn op_column_arcade(
    op: &ProceduralOperator,
    terrain: Option<&Heightfield>,
    builder: &mut MeshBuilder<'_>,
) -> Result<(), ProceduralError> {
    let columns = param_usize(op, "columns", 6)?.clamp(2, 128);
    let spacing = param_f64(op, "spacing", 4.0)?.clamp(1.0, 20.0) as f32;
    let height = param_f64(op, "height", 5.0)?.clamp(1.5, 24.0) as f32;
    let radius = param_f64(op, "radius", 0.45)?.clamp(0.1, 3.0) as f32;
    let sides = param_usize(op, "sides", 8)?.clamp(4, 24);
    let origin = param_vec3(op, "origin", [0.0, 0.0, 0.0])?;

    let ox = origin[0] as f32;
    let oz = origin[1] as f32;
    let mut max_top_y = f32::NEG_INFINITY;

    for i in 0..columns {
        let cx = ox + i as f32 * spacing;
        let base_y = terrain.map_or(origin[2] as f32, |hf| hf.sample_bilinear(cx, oz));
        let plinth_w = radius * 2.8;
        builder.push_box([cx, base_y + 0.25, oz], [plinth_w, 0.5, plinth_w])?;
        builder.push_cylinder([cx, base_y + 0.5, oz], radius, height, sides)?;
        let cap_y = base_y + 0.5 + height;
        builder.push_box([cx, cap_y + 0.2, oz], [plinth_w, 0.4, plinth_w])?;
        max_top_y = max_top_y.max(cap_y + 0.4);
    }

    // Spanning entablature lintel beam across all columns.
    let total_len = (columns - 1) as f32 * spacing + radius * 3.0;
    let center_x = ox + (columns - 1) as f32 * spacing * 0.5;
    builder.push_box(
        [center_x, max_top_y + 0.45, oz],
        [total_len, 0.9, radius * 2.8],
    )?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seed_derivation_and_prng_are_deterministic() {
        let s1 = derive_node_seed(1, 4_294_967_297, "base_noise");
        let s2 = derive_node_seed(1, 4_294_967_297, "base_noise");
        let s3 = derive_node_seed(1, 4_294_967_297, "other_node");
        assert_eq!(s1, s2);
        assert_ne!(s1, s3);

        let mut rng_a = DeterministicRng::from_seed_bytes(s1);
        let mut rng_b = DeterministicRng::from_seed_bytes(s2);
        for _ in 0..32 {
            assert_eq!(rng_a.next_u64(), rng_b.next_u64());
        }
    }

    #[test]
    fn numeric_and_string_seeds_deserialize_identically() {
        let from_str = ProceduralSpec::from_json_str(r#"{"version":1,"seed":"4294967297"}"#)
            .expect("string seed");
        let from_num = ProceduralSpec::from_json_str(r#"{"version":1,"seed":4294967297}"#)
            .expect("numeric seed");
        assert_eq!(from_str.seed, "4294967297");
        assert_eq!(from_str, from_num);
        assert_eq!(from_str.seed_u64().unwrap(), 4_294_967_297);
    }

    #[test]
    fn canonical_json_sorts_param_and_material_keys() {
        let json = r#"{
            "version": 1,
            "seed": "7",
            "operators": [{
                "id": "m",
                "kind": "material",
                "op": "cellular_stone",
                "inputs": [],
                "params": {"z_param": 1.0, "a_param": 2.0}
            }],
            "outputs": {
                "materials": {"z_slot": "m", "a_slot": "m"}
            }
        }"#;
        let spec = ProceduralSpec::from_json_str(json).expect("parse");
        let serialized = spec.to_json_string().expect("serialize");
        let a_param = serialized.find("a_param").unwrap();
        let z_param = serialized.find("z_param").unwrap();
        let a_slot = serialized.find("a_slot").unwrap();
        let z_slot = serialized.find("z_slot").unwrap();
        assert!(a_param < z_param);
        assert!(a_slot < z_slot);
    }

    fn reference_worley_2d_sqrt(x: f64, y: f64, period: i64, seed: u64) -> (f64, f64, f64) {
        let cx = x.floor() as i64;
        let cy = y.floor() as i64;
        let p = period.max(1);
        let mut f1 = f64::INFINITY;
        let mut f2 = f64::INFINITY;
        let mut best_tone = 0.0;

        for dy in -1..=1 {
            for dx in -1..=1 {
                let gx = cx + dx;
                let gy = cy + dy;
                let wx = gx.rem_euclid(p);
                let wy = gy.rem_euclid(p);
                let jx = lattice_hash_2d(seed, wx, wy) * 0.4 + 0.5;
                let jy = lattice_hash_2d(seed ^ 0x517C_C1B7_2722_0A95, wx, wy) * 0.4 + 0.5;
                let dist = ((gx as f64 + jx - x).powi(2) + (gy as f64 + jy - y).powi(2)).sqrt();
                if dist < f1 {
                    f2 = f1;
                    f1 = dist;
                    best_tone = lattice_hash_2d(seed ^ 0x9E37_79B9_7F4A_7C15, wx, wy) * 0.5 + 0.5;
                } else if dist < f2 {
                    f2 = dist;
                }
            }
        }
        (f1, f2, best_tone)
    }

    #[test]
    fn worley_2d_squared_distance_matches_baseline_bit_for_bit() {
        let coords: &[(f64, f64)] = &[
            (0.0, 0.0),
            (-0.0, 0.0),
            (0.0, -0.0),
            (-0.0, -0.0),
            (0.5, 0.5),
            (1.0, 1.0),
            (-3.25, 7.75),
            (63.9999, 0.0001),
            (12.3456789, 98.7654321),
        ];
        let periods = [0, 1, 4, 8, 64];
        let seeds = [0u64, 1, 4_294_967_297, u64::MAX];

        for &seed in &seeds {
            for &period in &periods {
                for &(x, y) in coords {
                    let actual = worley_2d(x, y, period, seed);
                    let expected = reference_worley_2d_sqrt(x, y, period, seed);
                    assert_eq!(actual.0.to_bits(), expected.0.to_bits());
                    assert_eq!(actual.1.to_bits(), expected.1.to_bits());
                    assert_eq!(actual.2.to_bits(), expected.2.to_bits());
                }
            }
        }
    }

    #[test]
    fn batched_4kib_hashing_matches_scalar_baseline_bit_for_bit() {
        // Test across -0.0, 0.0, subnormals, negative values, and buffers larger than 4 KiB
        // (1024 floats = 4096 bytes; use 2500+ entries to exercise full chunks and remainders).
        let heights: Vec<f32> = (0..2507)
            .map(|i| match i % 7 {
                0 => -0.0f32,
                1 => 0.0f32,
                2 => f32::MIN_POSITIVE,
                3 => -f32::MIN_POSITIVE,
                4 => 1.0e-40f32, // subnormal
                5 => -(i as f32) * 0.125,
                _ => (i as f32) * 0.375,
            })
            .collect();
        let hf = Heightfield {
            width: 2507,
            height: 1,
            cell_size: -0.0,
            heights,
        };

        let mut batched_hf = blake3::Hasher::new();
        hf.update_hash(&mut batched_hf);

        let mut scalar_hf = blake3::Hasher::new();
        scalar_hf.update(b"heightfield");
        scalar_hf.update(&hf.width.to_le_bytes());
        scalar_hf.update(&hf.height.to_le_bytes());
        hash_f32(&mut scalar_hf, hf.cell_size);
        for &h in &hf.heights {
            hash_f32(&mut scalar_hf, h);
        }
        assert_eq!(
            batched_hf.finalize().as_bytes(),
            scalar_hf.finalize().as_bytes()
        );

        // Verify -0.0 and 0.0 produce identical heightfield hashes.
        let hf_pos_zero = Heightfield {
            width: 2,
            height: 1,
            cell_size: 0.0,
            heights: vec![0.0, 1.5],
        };
        let hf_neg_zero = Heightfield {
            width: 2,
            height: 1,
            cell_size: -0.0,
            heights: vec![-0.0, 1.5],
        };
        let mut h1 = blake3::Hasher::new();
        hf_pos_zero.update_hash(&mut h1);
        let mut h2 = blake3::Hasher::new();
        hf_neg_zero.update_hash(&mut h2);
        assert_eq!(h1.finalize().as_bytes(), h2.finalize().as_bytes());

        // Verify ProceduralMesh batched hashing across positions (3*f32), normals (3*f32),
        // uvs (2*f32), and indices (u32) with > 4 KiB per array and non-multiple remainders.
        let n_verts = 1500usize;
        let mesh = ProceduralMesh {
            positions: (0..n_verts)
                .map(|i| {
                    if i % 5 == 0 {
                        [-0.0, 0.0, -(i as f32)]
                    } else {
                        [i as f32 * 0.5, -0.0, i as f32 * 0.25]
                    }
                })
                .collect(),
            normals: (0..n_verts)
                .map(|i| [0.0, if i % 2 == 0 { 1.0 } else { -1.0 }, -0.0])
                .collect(),
            uvs: (0..n_verts)
                .map(|i| {
                    [
                        if i % 3 == 0 { -0.0 } else { 0.5 },
                        i as f32 / n_verts as f32,
                    ]
                })
                .collect(),
            indices: (0..3007u32).collect(),
            material_slot: Some("slot_stone".to_string()),
            instance_count: 7,
        };

        let mut batched_mesh = blake3::Hasher::new();
        mesh.update_hash(&mut batched_mesh);

        let mut scalar_mesh = blake3::Hasher::new();
        scalar_mesh.update(b"mesh");
        scalar_mesh.update(&(mesh.positions.len() as u64).to_le_bytes());
        for p in &mesh.positions {
            hash_f32(&mut scalar_mesh, p[0]);
            hash_f32(&mut scalar_mesh, p[1]);
            hash_f32(&mut scalar_mesh, p[2]);
        }
        for n in &mesh.normals {
            hash_f32(&mut scalar_mesh, n[0]);
            hash_f32(&mut scalar_mesh, n[1]);
            hash_f32(&mut scalar_mesh, n[2]);
        }
        for uv in &mesh.uvs {
            hash_f32(&mut scalar_mesh, uv[0]);
            hash_f32(&mut scalar_mesh, uv[1]);
        }
        scalar_mesh.update(&(mesh.indices.len() as u64).to_le_bytes());
        for &idx in &mesh.indices {
            scalar_mesh.update(&idx.to_le_bytes());
        }
        scalar_mesh.update(&[1u8]);
        scalar_mesh.update(&("slot_stone".len() as u64).to_le_bytes());
        scalar_mesh.update(b"slot_stone");
        scalar_mesh.update(&(mesh.instance_count as u64).to_le_bytes());

        assert_eq!(
            batched_mesh.finalize().as_bytes(),
            scalar_mesh.finalize().as_bytes()
        );
    }
}
