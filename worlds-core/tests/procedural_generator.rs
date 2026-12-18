//! Comprehensive integration tests for the deterministic `.kkrieger`-inspired
//! procedural generator in `worlds_core::procedural`.

use worlds_core::procedural::{
    ProceduralBudgets, ProceduralEngine, ProceduralError, ProceduralLimits, ProceduralOperator,
    ProceduralOperatorKind, ProceduralOutputs, ProceduralParam, ProceduralSpec,
};

/// Exact Section 11 JSON recipe example from `docs/WORLD-FORMAT.md` (PR #83).
const SECTION_11_RECIPE_JSON: &str = r#"{
  "version": 1,
  "seed": "4294967297",
  "budgets": {
    "maxVertices": 250000,
    "maxTextureResolution": 1024,
    "maxInstances": 4096,
    "maxOperators": 128
  },
  "operators": [
    {
      "id": "base_noise",
      "kind": "terrain",
      "op": "fbm_heightfield",
      "inputs": [],
      "params": {
        "octaves": 5,
        "frequency": 0.015,
        "amplitude": 32.0,
        "lacunarity": 2.0,
        "persistence": 0.5
      }
    },
    {
      "id": "eroded_height",
      "kind": "terrain",
      "op": "hydraulic_erosion",
      "inputs": ["base_noise"],
      "params": {
        "iterations": 2000,
        "talusAngle": 0.75
      }
    },
    {
      "id": "stone_albedo",
      "kind": "material",
      "op": "cellular_stone",
      "inputs": [],
      "params": {
        "scale": 8.0,
        "roughness": 0.85,
        "palette": "coastal_granite"
      }
    },
    {
      "id": "harbor_keep",
      "kind": "architecture",
      "op": "modular_bastion",
      "inputs": ["eroded_height", "stone_albedo"],
      "params": {
        "floors": 3,
        "footprint": [24.0, 24.0],
        "origin": [128.0, 128.0, 20.0],
        "crenellations": true
      }
    }
  ],
  "outputs": {
    "terrainHeightmap": "eroded_height",
    "architectureMeshes": ["harbor_keep"],
    "materials": {
      "slot_stone": "stone_albedo"
    }
  }
}"#;

#[test]
fn section_11_recipe_parses_and_synthesizes_full_world() {
    let world = ProceduralEngine::generate_from_json(SECTION_11_RECIPE_JSON)
        .expect("Section 11 recipe should parse and generate cleanly");

    // Terrain output.
    let terrain = world
        .terrain_heightmap
        .as_ref()
        .expect("terrain heightmap output");
    assert_eq!(terrain.width, 64);
    assert_eq!(terrain.height, 64);
    assert_eq!(terrain.heights.len(), 64 * 64);
    let (lo, hi) = terrain.min_max();
    assert!(
        hi > lo,
        "terrain should have non-flat elevation relief ({lo}..{hi})"
    );

    // Material output.
    let stone = world
        .materials
        .get("slot_stone")
        .expect("slot_stone material output");
    assert_eq!(stone.width, 128);
    assert_eq!(stone.height, 128);
    assert_eq!(stone.albedo_rgba8.len(), 128 * 128 * 4);
    assert_eq!(stone.roughness_r8.len(), 128 * 128);
    assert_eq!(stone.normal_rgb8.len(), 128 * 128 * 3);

    // Architecture mesh output.
    assert_eq!(world.architecture_meshes.len(), 1);
    let (mesh_id, keep) = &world.architecture_meshes[0];
    assert_eq!(mesh_id, "harbor_keep");
    assert_eq!(keep.material_slot.as_deref(), Some("slot_stone"));
    assert!(keep.vertex_count() > 0);
    assert_eq!(keep.positions.len(), keep.normals.len());
    assert_eq!(keep.positions.len(), keep.uvs.len());
    assert_eq!(keep.indices.len() % 3, 0);
    assert!(keep
        .indices
        .iter()
        .all(|&idx| (idx as usize) < keep.positions.len()));
    assert!(world.total_vertices <= 250_000);
    assert!(world.total_instances <= 4_096);
}

#[test]
fn bit_for_bit_determinism_across_repeated_runs() {
    let run_a = ProceduralEngine::generate_from_json(SECTION_11_RECIPE_JSON).expect("run a");
    let run_b = ProceduralEngine::generate_from_json(SECTION_11_RECIPE_JSON).expect("run b");

    assert_eq!(run_a.content_hash(), run_b.content_hash());
    assert_eq!(run_a.content_hash_hex(), run_b.content_hash_hex());
    assert_eq!(run_a.node_hashes, run_b.node_hashes);
    assert_eq!(run_a.terrain_heightmap, run_b.terrain_heightmap);
    assert_eq!(run_a.architecture_meshes, run_b.architecture_meshes);
    assert_eq!(run_a.materials, run_b.materials);
}

#[test]
fn different_seeds_produce_different_outputs_and_u64_max_is_supported() {
    let base = ProceduralEngine::generate_from_json(SECTION_11_RECIPE_JSON).expect("base");

    let mut alt_spec = ProceduralSpec::from_json_str(SECTION_11_RECIPE_JSON).expect("parse");
    alt_spec.seed = "18446744073709551615".to_string(); // u64::MAX
    let alt = ProceduralEngine::generate(&alt_spec).expect("u64::MAX seed should succeed");

    assert_ne!(base.content_hash(), alt.content_hash());
    assert_ne!(base.terrain_heightmap, alt.terrain_heightmap);
    assert_ne!(base.materials, alt.materials);

    // Numeric JSON seed matches canonical decimal string seed bit-for-bit.
    let numeric_json = SECTION_11_RECIPE_JSON.replace(r#""4294967297""#, "4294967297");
    let numeric_world = ProceduralEngine::generate_from_json(&numeric_json).expect("numeric seed");
    assert_eq!(base.content_hash(), numeric_world.content_hash());
}

#[test]
fn parameter_changes_affect_only_target_and_downstream_nodes() {
    let base = ProceduralEngine::generate_from_json(SECTION_11_RECIPE_JSON).expect("base");

    // Modify stone_albedo roughness: base_noise and eroded_height must remain bit-for-bit identical.
    let mut mat_spec = ProceduralSpec::from_json_str(SECTION_11_RECIPE_JSON).expect("parse");
    let stone_op = mat_spec
        .operators
        .iter_mut()
        .find(|o| o.id == "stone_albedo")
        .expect("stone_albedo");
    stone_op
        .params
        .insert("roughness".to_string(), ProceduralParam::Num(0.35));
    let mat_changed = ProceduralEngine::generate(&mat_spec).expect("generate");

    assert_eq!(
        base.node_hashes["base_noise"],
        mat_changed.node_hashes["base_noise"]
    );
    assert_eq!(
        base.node_hashes["eroded_height"],
        mat_changed.node_hashes["eroded_height"]
    );
    assert_ne!(
        base.node_hashes["stone_albedo"],
        mat_changed.node_hashes["stone_albedo"]
    );
    assert_eq!(base.terrain_heightmap, mat_changed.terrain_heightmap);

    // Modify eroded_height iterations: base_noise and stone_albedo stay identical;
    // eroded_height changes (and harbor_keep depends on eroded_height).
    let mut erode_spec = ProceduralSpec::from_json_str(SECTION_11_RECIPE_JSON).expect("parse");
    let erode_op = erode_spec
        .operators
        .iter_mut()
        .find(|o| o.id == "eroded_height")
        .expect("eroded_height");
    erode_op
        .params
        .insert("iterations".to_string(), ProceduralParam::Num(500.0));
    let erode_changed = ProceduralEngine::generate(&erode_spec).expect("generate");

    assert_eq!(
        base.node_hashes["base_noise"],
        erode_changed.node_hashes["base_noise"]
    );
    assert_eq!(
        base.node_hashes["stone_albedo"],
        erode_changed.node_hashes["stone_albedo"]
    );
    assert_ne!(
        base.node_hashes["eroded_height"],
        erode_changed.node_hashes["eroded_height"]
    );
}

#[test]
fn hard_budget_enforcement() {
    // 1. maxVertices exceeded.
    let mut spec = ProceduralSpec::from_json_str(SECTION_11_RECIPE_JSON).expect("parse");
    spec.budgets.as_mut().unwrap().max_vertices = Some(48);
    let err = ProceduralEngine::generate(&spec).expect_err("should exceed vertex budget");
    assert!(matches!(err, ProceduralError::VertexBudgetExceeded { .. }));

    // 2. maxInstances exceeded.
    let mut spec = ProceduralSpec::from_json_str(SECTION_11_RECIPE_JSON).expect("parse");
    spec.budgets.as_mut().unwrap().max_instances = Some(2);
    let err = ProceduralEngine::generate(&spec).expect_err("should exceed instance budget");
    assert!(matches!(
        err,
        ProceduralError::InstanceBudgetExceeded { .. }
    ));

    // 3. maxTextureResolution exceeded.
    let mut spec = ProceduralSpec::from_json_str(SECTION_11_RECIPE_JSON).expect("parse");
    spec.budgets.as_mut().unwrap().max_texture_resolution = Some(64);
    spec.operators
        .iter_mut()
        .find(|o| o.id == "stone_albedo")
        .unwrap()
        .params
        .insert("resolution".to_string(), ProceduralParam::Num(128.0));
    let err = ProceduralEngine::generate(&spec).expect_err("should exceed texture budget");
    assert!(matches!(
        err,
        ProceduralError::TextureResolutionBudgetExceeded {
            requested: 128,
            limit: 64,
            ..
        }
    ));

    // 4. maxOperators exceeded.
    let mut spec = ProceduralSpec::from_json_str(SECTION_11_RECIPE_JSON).expect("parse");
    spec.budgets.as_mut().unwrap().max_operators = Some(2);
    let err = ProceduralEngine::generate(&spec).expect_err("should exceed operator budget");
    assert!(matches!(
        err,
        ProceduralError::InvalidBudget {
            field: "maxOperators",
            ..
        }
    ));
}

#[test]
fn rejects_cycles_self_references_and_invalid_inputs_or_outputs() {
    // Self-reference.
    let self_cycle = ProceduralSpec {
        version: ProceduralLimits::CURRENT_VERSION,
        seed: "1".to_string(),
        budgets: None,
        operators: vec![ProceduralOperator {
            id: "loop_self".to_string(),
            kind: ProceduralOperatorKind::Terrain,
            op: "hydraulic_erosion".to_string(),
            inputs: vec!["loop_self".to_string()],
            params: Default::default(),
        }],
        outputs: ProceduralOutputs::default(),
    };
    assert!(matches!(
        ProceduralEngine::generate(&self_cycle),
        Err(ProceduralError::SelfReference(_))
    ));

    // 2-node cycle.
    let two_cycle = ProceduralSpec {
        version: ProceduralLimits::CURRENT_VERSION,
        seed: "1".to_string(),
        budgets: None,
        operators: vec![
            ProceduralOperator {
                id: "a".to_string(),
                kind: ProceduralOperatorKind::Terrain,
                op: "hydraulic_erosion".to_string(),
                inputs: vec!["b".to_string()],
                params: Default::default(),
            },
            ProceduralOperator {
                id: "b".to_string(),
                kind: ProceduralOperatorKind::Terrain,
                op: "terrace_clamp".to_string(),
                inputs: vec!["a".to_string()],
                params: Default::default(),
            },
        ],
        outputs: ProceduralOutputs::default(),
    };
    assert!(matches!(
        ProceduralEngine::generate(&two_cycle),
        Err(ProceduralError::CycleDetected(_))
    ));

    // Unknown input reference.
    let unknown_in = ProceduralSpec {
        version: ProceduralLimits::CURRENT_VERSION,
        seed: "1".to_string(),
        budgets: None,
        operators: vec![ProceduralOperator {
            id: "erode".to_string(),
            kind: ProceduralOperatorKind::Terrain,
            op: "hydraulic_erosion".to_string(),
            inputs: vec!["does_not_exist".to_string()],
            params: Default::default(),
        }],
        outputs: ProceduralOutputs::default(),
    };
    assert!(matches!(
        ProceduralEngine::generate(&unknown_in),
        Err(ProceduralError::UnknownInput { .. })
    ));

    // Output kind mismatch (terrainHeightmap bound to material node).
    let kind_mismatch = ProceduralSpec {
        version: ProceduralLimits::CURRENT_VERSION,
        seed: "1".to_string(),
        budgets: None,
        operators: vec![ProceduralOperator {
            id: "mat_only".to_string(),
            kind: ProceduralOperatorKind::Material,
            op: "cellular_stone".to_string(),
            inputs: vec![],
            params: Default::default(),
        }],
        outputs: ProceduralOutputs {
            terrain_heightmap: Some("mat_only".to_string()),
            architecture_meshes: vec![],
            materials: Default::default(),
        },
    };
    assert!(matches!(
        ProceduralEngine::generate(&kind_mismatch),
        Err(ProceduralError::OutputKindMismatch { .. })
    ));

    // Non-finite parameter rejected.
    let mut bad_param = ProceduralSpec::from_json_str(SECTION_11_RECIPE_JSON).expect("parse");
    bad_param.operators[0]
        .params
        .insert("amplitude".to_string(), ProceduralParam::Num(f64::NAN));
    assert!(matches!(
        ProceduralEngine::generate(&bad_param),
        Err(ProceduralError::InvalidParamValue { .. })
    ));

    // Unsupported version rejected.
    let mut bad_ver = ProceduralSpec::from_json_str(SECTION_11_RECIPE_JSON).expect("parse");
    bad_ver.version = 2;
    assert!(matches!(
        ProceduralEngine::generate(&bad_ver),
        Err(ProceduralError::UnsupportedVersion(2))
    ));
}

#[test]
fn additional_operators_ridged_terrace_timber_metal_and_column_arcade() {
    let recipe = r#"{
      "version": 1,
      "seed": "987654321012345",
      "budgets": {
        "maxVertices": 100000,
        "maxTextureResolution": 128,
        "maxInstances": 512,
        "maxOperators": 32
      },
      "operators": [
        {
          "id": "ridges",
          "kind": "terrain",
          "op": "ridged_multifractal",
          "inputs": [],
          "params": { "resolution": 32, "octaves": 4, "amplitude": 20.0 }
        },
        {
          "id": "terraced",
          "kind": "terrain",
          "op": "terrace_clamp",
          "inputs": ["ridges"],
          "params": { "steps": 5, "sharpness": 0.7, "minHeight": 0.0, "maxHeight": 18.0 }
        },
        {
          "id": "timber",
          "kind": "material",
          "op": "weathered_timber",
          "inputs": [],
          "params": { "resolution": 64, "planks": 8, "roughness": 0.75 }
        },
        {
          "id": "steel",
          "kind": "material",
          "op": "brushed_metal",
          "inputs": [],
          "params": { "resolution": 64, "streakScale": 32.0, "roughness": 0.25 }
        },
        {
          "id": "colonnade",
          "kind": "architecture",
          "op": "column_arcade",
          "inputs": ["terraced", "timber"],
          "params": { "columns": 8, "spacing": 4.5, "height": 6.0, "radius": 0.5, "origin": [12.0, 16.0, 0.0] }
        }
      ],
      "outputs": {
        "terrainHeightmap": "terraced",
        "architectureMeshes": ["colonnade"],
        "materials": {
          "slot_timber": "timber",
          "slot_steel": "steel"
        }
      }
    }"#;

    let world = ProceduralEngine::generate_from_json(recipe).expect("extended recipe");
    let terrain = world.terrain_heightmap.as_ref().expect("terraced terrain");
    let (lo, hi) = terrain.min_max();
    assert!(lo >= -1e-4 && hi <= 18.0 + 1e-4);

    assert!(world.materials.contains_key("slot_timber"));
    assert!(world.materials.contains_key("slot_steel"));
    assert_eq!(world.architecture_meshes.len(), 1);
    assert_eq!(
        world.architecture_meshes[0].1.material_slot.as_deref(),
        Some("slot_timber")
    );
    assert!(world.architecture_meshes[0].1.triangle_count() > 100);
}

#[test]
fn compression_ratio_sanity_check_under_2kib_recipe_expands_dramatically() {
    let recipe_bytes = SECTION_11_RECIPE_JSON.len();
    assert!(
        recipe_bytes < 2048,
        "Section 11 recipe should be under 2 KiB, was {recipe_bytes} bytes"
    );

    let world = ProceduralEngine::generate_from_json(SECTION_11_RECIPE_JSON).expect("generate");
    let output_bytes = world.total_output_bytes();
    let expansion_ratio = output_bytes / recipe_bytes;

    // 64x64 f32 heightmap (~16 KiB) + 128x128 RGBA8/R8/RGB8 material (~128 KiB) + bastion mesh (~40+ KiB)
    assert!(
        output_bytes > 100_000,
        "synthesized scene should exceed 100 KiB of raw geometry/textures/heightmap, got {output_bytes} bytes"
    );
    assert!(
        expansion_ratio >= 50,
        "expected >= 50x procedural expansion ratio, got {expansion_ratio}x ({recipe_bytes} B -> {output_bytes} B)"
    );
}

#[test]
fn optional_budgets_and_outputs_default_cleanly() {
    let minimal = ProceduralSpec {
        version: 1,
        seed: "0".to_string(),
        budgets: Some(ProceduralBudgets::default()),
        operators: vec![],
        outputs: ProceduralOutputs::default(),
    };
    let world = ProceduralEngine::generate(&minimal).expect("empty procedural spec is valid");
    assert!(world.terrain_heightmap.is_none());
    assert!(world.architecture_meshes.is_empty());
    assert!(world.materials.is_empty());
    assert_eq!(world.total_vertices, 0);
}

#[test]
fn omitted_budgets_enforces_default_max_operators_128() {
    let ops_129: Vec<ProceduralOperator> = (0..129)
        .map(|i| ProceduralOperator {
            id: format!("n{i}"),
            kind: ProceduralOperatorKind::Terrain,
            op: "fbm_heightfield".to_string(),
            inputs: vec![],
            params: Default::default(),
        })
        .collect();

    let spec = ProceduralSpec {
        version: ProceduralLimits::CURRENT_VERSION,
        seed: "1".to_string(),
        budgets: None,
        operators: ops_129.clone(),
        outputs: ProceduralOutputs::default(),
    };

    let err = ProceduralEngine::generate(&spec)
        .expect_err("129 operators with omitted budgets must be rejected");
    assert!(
        matches!(
            err,
            ProceduralError::InvalidBudget {
                field: "maxOperators",
                ..
            }
        ),
        "expected InvalidBudget(maxOperators), got {err:?}"
    );

    let report = spec.validate_report();
    assert!(!report.is_ok());
    assert!(
        report.issues.iter().any(|i| i.code == "procedural-budget"
            && i.message.contains("128")
            && !i.remediation.trim().is_empty()),
        "expected procedural-budget issue mentioning 128 with remediation, got:\n{}",
        report.render()
    );

    // Explicit budgets.maxOperators >= 129 allows 129 operators (within hard cap 256).
    let explicit_spec = ProceduralSpec {
        budgets: Some(ProceduralBudgets {
            max_operators: Some(150),
            ..ProceduralBudgets::default()
        }),
        ..spec
    };
    assert!(explicit_spec.validate_report().is_ok());
}

#[test]
fn multi_issue_validation_report_collects_all_violations_with_remediation() {
    let invalid = ProceduralSpec {
        version: 99,
        seed: "not-a-seed".to_string(),
        budgets: None,
        operators: vec![
            ProceduralOperator {
                id: "bad_stair".to_string(),
                kind: ProceduralOperatorKind::Architecture,
                op: "stair_flight".to_string(),
                inputs: vec![],
                params: Default::default(),
            },
            ProceduralOperator {
                id: "bad_facade".to_string(),
                kind: ProceduralOperatorKind::Architecture,
                op: "facade_grammar".to_string(),
                inputs: vec![],
                params: Default::default(),
            },
            ProceduralOperator {
                id: "bad_pbr".to_string(),
                kind: ProceduralOperatorKind::Material,
                op: "pbr_compose".to_string(),
                inputs: vec![],
                params: Default::default(),
            },
            ProceduralOperator {
                id: "huge_terrain".to_string(),
                kind: ProceduralOperatorKind::Terrain,
                op: "fbm_heightfield".to_string(),
                inputs: vec![],
                params: [("resolution".to_string(), ProceduralParam::Num(1024.0))]
                    .into_iter()
                    .collect(),
            },
            ProceduralOperator {
                id: "bad_erode".to_string(),
                kind: ProceduralOperatorKind::Terrain,
                op: "hydraulic_erosion".to_string(),
                inputs: vec![], // missing required terrain input
                params: [("iterations".to_string(), ProceduralParam::Num(200_000.0))]
                    .into_iter()
                    .collect(),
            },
            ProceduralOperator {
                id: "bad_terrace".to_string(),
                kind: ProceduralOperatorKind::Terrain,
                op: "terrace_clamp".to_string(),
                inputs: vec![], // missing required terrain input
                params: Default::default(),
            },
            ProceduralOperator {
                id: "huge_mat".to_string(),
                kind: ProceduralOperatorKind::Material,
                op: "cellular_stone".to_string(),
                inputs: vec![],
                params: [(
                    "resolution".to_string(),
                    ProceduralParam::Num(512.0), // exceeds default 256
                )]
                .into_iter()
                .collect(),
            },
        ],
        outputs: ProceduralOutputs::default(),
    };

    let report = invalid.validate_report();
    assert!(!report.is_ok());
    assert!(
        report.issues.len() >= 9,
        "expected all issues collected in one report, got {}:\n{}",
        report.issues.len(),
        report.render()
    );
    let codes: std::collections::HashSet<&str> =
        report.issues.iter().map(|i| i.code.as_str()).collect();
    for expected in [
        "procedural-version",
        "procedural-seed",
        "procedural-op",
        "procedural-input",
        "procedural-param",
    ] {
        assert!(
            codes.contains(expected),
            "missing expected error code '{expected}' in:\n{}",
            report.render()
        );
    }
    for issue in &report.issues {
        assert!(
            !issue.message.trim().is_empty() && !issue.remediation.trim().is_empty(),
            "every validation issue must include plain-language message and remediation: {issue:?}"
        );
    }
}

#[test]
fn canonical_operator_registry_parity_across_rust_kotlin_and_docs() {
    use std::collections::BTreeSet;
    use std::path::Path;
    use worlds_core::procedural::OPERATOR_REGISTRY;

    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("repo root");
    let registry_json =
        std::fs::read_to_string(repo_root.join("docs/procedural-operator-registry.json"))
            .expect("read docs/procedural-operator-registry.json");
    let registry: serde_json::Value =
        serde_json::from_str(&registry_json).expect("parse operator registry JSON");

    // 1. Verify exact 9 operators in JSON registry match Rust OPERATOR_REGISTRY.
    let json_ops = registry["operators"].as_array().expect("operators array");
    assert_eq!(
        json_ops.len(),
        9,
        "canonical registry must have 9 operators"
    );
    assert_eq!(
        OPERATOR_REGISTRY.len(),
        json_ops.len(),
        "Rust OPERATOR_REGISTRY length mismatch"
    );

    let mut canonical_pairs: BTreeSet<(String, String)> = BTreeSet::new();
    for entry in json_ops {
        let op = entry["op"].as_str().expect("op").to_string();
        let kind = entry["kind"].as_str().expect("kind").to_string();
        canonical_pairs.insert((kind, op));
    }

    let rust_pairs: BTreeSet<(String, String)> = OPERATOR_REGISTRY
        .iter()
        .map(|s| (s.kind.as_str().to_string(), s.op.to_string()))
        .collect();
    assert_eq!(
        rust_pairs, canonical_pairs,
        "Rust OPERATOR_REGISTRY does not match docs/procedural-operator-registry.json"
    );

    // 2. Verify limit constants match JSON registry in Rust ProceduralLimits.
    let limits = &registry["limits"];
    assert_eq!(
        limits["DEFAULT_MAX_OPERATORS"].as_u64(),
        Some(ProceduralLimits::DEFAULT_MAX_OPERATORS as u64)
    );
    assert_eq!(
        limits["MAX_OPERATORS"].as_u64(),
        Some(ProceduralLimits::MAX_OPERATORS as u64)
    );
    assert_eq!(
        limits["MAX_TERRAIN_RESOLUTION"].as_u64(),
        Some(u64::from(ProceduralLimits::MAX_TERRAIN_RESOLUTION))
    );
    assert_eq!(
        limits["MAX_EROSION_ITERATIONS"].as_u64(),
        Some(ProceduralLimits::MAX_EROSION_ITERATIONS as u64)
    );
    assert_eq!(
        limits["MAX_VERTICES"].as_u64(),
        Some(ProceduralLimits::MAX_VERTICES as u64)
    );
    assert_eq!(
        limits["DEFAULT_MAX_VERTICES"].as_u64(),
        Some(ProceduralLimits::DEFAULT_MAX_VERTICES as u64)
    );
    assert_eq!(
        limits["MAX_TEXTURE_RESOLUTION"].as_u64(),
        Some(ProceduralLimits::MAX_TEXTURE_RESOLUTION as u64)
    );
    assert_eq!(
        limits["DEFAULT_MAX_TEXTURE_RESOLUTION"].as_u64(),
        Some(ProceduralLimits::DEFAULT_MAX_TEXTURE_RESOLUTION as u64)
    );
    assert_eq!(
        limits["MAX_INSTANCES"].as_u64(),
        Some(ProceduralLimits::MAX_INSTANCES as u64)
    );
    assert_eq!(
        limits["DEFAULT_MAX_INSTANCES"].as_u64(),
        Some(ProceduralLimits::DEFAULT_MAX_INSTANCES as u64)
    );

    // 3. Verify Kotlin Procedural.kt and Validator.kt match the exact 9 operators and limit constants.
    let kotlin_procedural = std::fs::read_to_string(
        repo_root
            .join("world-format/src/commonMain/kotlin/app/linkpoint/worlds/format/Procedural.kt"),
    )
    .expect("read Procedural.kt");
    let kotlin_validator = std::fs::read_to_string(
        repo_root
            .join("world-format/src/commonMain/kotlin/app/linkpoint/worlds/format/Validator.kt"),
    )
    .expect("read Validator.kt");

    for (_, op) in &canonical_pairs {
        assert!(
            kotlin_procedural.contains(&format!("op = \"{op}\"")),
            "Procedural.kt missing canonical operator '{op}'"
        );
    }
    for planned in registry["plannedOperators"]
        .as_array()
        .expect("plannedOperators")
    {
        let p = planned.as_str().expect("planned op");
        assert!(
            !kotlin_procedural.contains(&format!("op = \"{p}\"")),
            "Procedural.kt must not register unimplemented planned operator '{p}'"
        );
    }
    for required_const in [
        "const val DEFAULT_MAX_OPERATORS: Int = 128",
        "const val MAX_TERRAIN_RESOLUTION: Int = 512",
        "const val MAX_EROSION_ITERATIONS: Int = 100_000",
        "const val DEFAULT_MAX_TEXTURE_RESOLUTION: Int = 256",
    ] {
        assert!(
            kotlin_procedural.contains(required_const),
            "Procedural.kt missing limit constant: {required_const}"
        );
    }
    for validator_ref in [
        "ProceduralOperatorRegistry",
        "DEFAULT_MAX_OPERATORS",
        "MAX_TERRAIN_RESOLUTION",
        "MAX_EROSION_ITERATIONS",
    ] {
        assert!(
            kotlin_validator.contains(validator_ref),
            "Validator.kt missing canonical registry/limit reference: {validator_ref}"
        );
    }

    // 4. Verify docs/WORLD-FORMAT.md Section 11.2 lists only the 9 implemented operators
    //    in its table and moves planned operators into a clearly labeled note.
    let world_format_md = std::fs::read_to_string(repo_root.join("docs/WORLD-FORMAT.md"))
        .expect("read docs/WORLD-FORMAT.md");
    let sec_11_2_start = world_format_md
        .find("### 11.2 Operator Categories")
        .expect("Section 11.2 header");
    let sec_11_3_start = world_format_md[sec_11_2_start..]
        .find("### 11.3")
        .map(|o| sec_11_2_start + o)
        .expect("Section 11.3 header");
    let sec_11_2 = &world_format_md[sec_11_2_start..sec_11_3_start];

    let table_lines: String = sec_11_2
        .lines()
        .filter(|l| l.trim_start().starts_with('|'))
        .collect::<Vec<_>>()
        .join("\n");
    for (_, op) in &canonical_pairs {
        assert!(
            table_lines.contains(&format!("`{op}`")),
            "Section 11.2 table missing implemented operator `{op}`"
        );
    }
    for planned in registry["plannedOperators"]
        .as_array()
        .expect("plannedOperators")
    {
        let p = planned.as_str().expect("planned op");
        assert!(
            !table_lines.contains(&format!("`{p}`")),
            "Section 11.2 implemented table must not advertise planned operator `{p}`"
        );
        assert!(
            sec_11_2.contains(&format!("`{p}`")) && sec_11_2.to_lowercase().contains("planned"),
            "Section 11.2 must mention `{p}` in a clearly labeled planned-operators note"
        );
    }
}

#[test]
fn section_11_recipe_hashes_match_baseline_bit_for_bit() {
    let world = ProceduralEngine::generate_from_json(SECTION_11_RECIPE_JSON)
        .expect("Section 11 recipe should generate");
    assert_eq!(
        world.content_hash_hex(),
        "72f4a46ae3dd95093b9da5a70dfe93eb46207fc30194682db5d37bd9350670a4"
    );
    assert_eq!(world.node_hashes.len(), 4);
    assert_eq!(
        hex::encode(world.node_hashes["base_noise"]),
        "758b1f6485ab293cc293213dd17c098449d367e581f337637590713d80733c57"
    );
    assert_eq!(
        hex::encode(world.node_hashes["eroded_height"]),
        "bab7cec6bf0d520121e09d2ed0b8f9ee86e7c5162a8bc30ee32507988dcef641"
    );
    assert_eq!(
        hex::encode(world.node_hashes["harbor_keep"]),
        "85b34a6b52ee28dca3a6ac3562db19702b9d94aca502aac57a78e24a5dade731"
    );
    assert_eq!(
        hex::encode(world.node_hashes["stone_albedo"]),
        "a284476a33d6a3f458782dbd98f6daa9a3271caa0557aa22022bd93d055bcf1e"
    );
}

#[test]
fn unreachable_heavy_operators_are_pruned_while_structural_validation_remains_full_graph() {
    let base = ProceduralEngine::generate_from_json(SECTION_11_RECIPE_JSON).expect("base");

    // Add unreachable heavy operators, including a 2048x2048 material exceeding the 1024 budget
    // and an unknown-op/heavy architecture branch that would fail if evaluated.
    let mut with_dead = ProceduralSpec::from_json_str(SECTION_11_RECIPE_JSON).expect("parse");
    with_dead.operators.push(ProceduralOperator {
        id: "dead_2k_stone".to_string(),
        kind: ProceduralOperatorKind::Material,
        op: "cellular_stone".to_string(),
        inputs: vec![],
        params: [
            ("resolution".to_string(), ProceduralParam::Num(2048.0)),
            ("scale".to_string(), ProceduralParam::Num(16.0)),
        ]
        .into_iter()
        .collect(),
    });
    with_dead.operators.push(ProceduralOperator {
        id: "dead_terrain".to_string(),
        kind: ProceduralOperatorKind::Terrain,
        op: "fbm_heightfield".to_string(),
        inputs: vec![],
        params: [("resolution".to_string(), ProceduralParam::Num(512.0))]
            .into_iter()
            .collect(),
    });
    with_dead.operators.push(ProceduralOperator {
        id: "dead_keep".to_string(),
        kind: ProceduralOperatorKind::Architecture,
        op: "modular_bastion".to_string(),
        inputs: vec!["dead_terrain".to_string(), "dead_2k_stone".to_string()],
        params: [("floors".to_string(), ProceduralParam::Num(12.0))]
            .into_iter()
            .collect(),
    });

    // Generation succeeds (proving dead_2k_stone was never evaluated against maxTextureResolution=1024),
    // produces bit-for-bit identical output and reachable node hashes, and omits dead IDs.
    let pruned = ProceduralEngine::generate(&with_dead)
        .expect("unreachable heavy operators should be skipped");
    assert_eq!(base.content_hash(), pruned.content_hash());
    assert_eq!(base.node_hashes, pruned.node_hashes);
    assert_eq!(base.total_vertices, pruned.total_vertices);
    assert_eq!(base.total_instances, pruned.total_instances);
    assert!(!pruned.node_hashes.contains_key("dead_2k_stone"));
    assert!(!pruned.node_hashes.contains_key("dead_terrain"));
    assert!(!pruned.node_hashes.contains_key("dead_keep"));

    // Structural errors in unreachable nodes MUST still be rejected.
    let mut bad_dead_param = with_dead.clone();
    bad_dead_param
        .operators
        .iter_mut()
        .find(|op| op.id == "dead_terrain")
        .unwrap()
        .params
        .insert("amplitude".to_string(), ProceduralParam::Num(f64::INFINITY));
    assert!(matches!(
        ProceduralEngine::generate(&bad_dead_param),
        Err(ProceduralError::InvalidParamValue { .. })
    ));

    let mut bad_dead_input = with_dead.clone();
    bad_dead_input
        .operators
        .iter_mut()
        .find(|op| op.id == "dead_keep")
        .unwrap()
        .inputs
        .push("nonexistent_node".to_string());
    assert!(matches!(
        ProceduralEngine::generate(&bad_dead_input),
        Err(ProceduralError::UnknownInput { .. })
    ));

    let mut bad_dead_budget = with_dead;
    bad_dead_budget.budgets.as_mut().unwrap().max_operators = Some(4);
    assert!(matches!(
        ProceduralEngine::generate(&bad_dead_budget),
        Err(ProceduralError::InvalidBudget {
            field: "maxOperators",
            ..
        })
    ));
}

#[test]
fn multiple_material_output_slots_bound_to_same_operator_succeed_without_data_loss() {
    let mut spec = ProceduralSpec::from_json_str(SECTION_11_RECIPE_JSON).expect("parse");
    spec.outputs
        .materials
        .insert("slot_stone_trim".to_string(), "stone_albedo".to_string());
    spec.outputs
        .materials
        .insert("slot_stone_wall".to_string(), "stone_albedo".to_string());

    let world = ProceduralEngine::generate(&spec)
        .expect("multiple material slots bound to one operator should succeed");
    assert_eq!(world.materials.len(), 3);
    let primary = world.materials.get("slot_stone").expect("slot_stone");
    let trim = world
        .materials
        .get("slot_stone_trim")
        .expect("slot_stone_trim");
    let wall = world
        .materials
        .get("slot_stone_wall")
        .expect("slot_stone_wall");

    assert_eq!(primary, trim);
    assert_eq!(primary, wall);
    assert_eq!(primary.albedo_rgba8.len(), 128 * 128 * 4);
    assert_eq!(primary.roughness_r8.len(), 128 * 128);
    assert_eq!(primary.normal_rgb8.len(), 128 * 128 * 3);
}
