//! Lightweight CLI bridge around `worlds_core::ProceduralEngine`
//! so dependency-free JVM hosts (`world-host`, `explorer`) can invoke the exact
//! Rust `ProceduralEngine` without JNA jars on the classpath while preserving
//! `DECISIONS D11` single-implementation determinism.

use std::io::{self, Read};

use serde::Serialize;
use worlds_core::{GeneratedWorld, ProceduralEngine};

#[derive(Serialize)]
struct CliValidationIssue {
    code: String,
    node_id: Option<String>,
    message: String,
    remediation: String,
}

#[derive(Serialize)]
struct CliValidationReport {
    is_ok: bool,
    issues: Vec<CliValidationIssue>,
    rendered: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CliHeightfield {
    width: u32,
    height: u32,
    cell_size: f32,
    heightmap_r32_base64: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CliMaterial {
    slot: String,
    width: u32,
    height: u32,
    albedo_rgba8_base64: String,
    roughness_r8_base64: String,
    normal_rgb8_base64: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CliMesh {
    id: String,
    positions: Vec<f32>,
    normals: Vec<f32>,
    uvs: Vec<f32>,
    indices: Vec<u32>,
    material_slot: Option<String>,
    instance_count: u64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CliGeneratedWorld {
    content_hash_hex: String,
    terrain_heightmap: Option<CliHeightfield>,
    architecture_meshes: Vec<CliMesh>,
    materials: Vec<CliMaterial>,
    total_vertices: u64,
    total_instances: u64,
}

fn from_generated(world: GeneratedWorld) -> CliGeneratedWorld {
    let content_hash_hex = world.content_hash_hex();
    let terrain_heightmap = world.terrain_heightmap.map(|hf| {
        let mut heightmap_r32 = Vec::with_capacity(hf.heights.len() * 4);
        for &h in &hf.heights {
            heightmap_r32.extend_from_slice(&h.to_le_bytes());
        }
        CliHeightfield {
            width: hf.width,
            height: hf.height,
            cell_size: hf.cell_size,
            heightmap_r32_base64: encode_base64(&heightmap_r32),
        }
    });
    let architecture_meshes = world
        .architecture_meshes
        .into_iter()
        .map(|(id, m)| {
            let mut positions = Vec::with_capacity(m.positions.len() * 3);
            for p in &m.positions {
                positions.extend_from_slice(p);
            }
            let mut normals = Vec::with_capacity(m.normals.len() * 3);
            for n in &m.normals {
                normals.extend_from_slice(n);
            }
            let mut uvs = Vec::with_capacity(m.uvs.len() * 2);
            for uv in &m.uvs {
                uvs.extend_from_slice(uv);
            }
            CliMesh {
                id,
                positions,
                normals,
                uvs,
                indices: m.indices,
                material_slot: m.material_slot,
                instance_count: m.instance_count as u64,
            }
        })
        .collect();
    let materials = world
        .materials
        .into_iter()
        .map(|(slot, m)| CliMaterial {
            slot,
            width: m.width,
            height: m.height,
            albedo_rgba8_base64: encode_base64(&m.albedo_rgba8),
            roughness_r8_base64: encode_base64(&m.roughness_r8),
            normal_rgb8_base64: encode_base64(&m.normal_rgb8),
        })
        .collect();
    CliGeneratedWorld {
        content_hash_hex,
        terrain_heightmap,
        architecture_meshes,
        materials,
        total_vertices: world.total_vertices as u64,
        total_instances: world.total_instances as u64,
    }
}

fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3F) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((n >> 6) & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(n & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

fn main() {
    let validate_only = std::env::args().any(|a| a == "--validate");
    let mut input = String::new();
    if let Err(err) = io::stdin().read_to_string(&mut input) {
        eprintln!("failed to read procedural spec from stdin: {err}");
        std::process::exit(2);
    }

    let report = ProceduralEngine::validate_json(&input);
    if validate_only {
        let rendered = report.render();
        let is_ok = report.is_ok();
        let cli_report = CliValidationReport {
            is_ok,
            issues: report
                .issues
                .into_iter()
                .map(|i| CliValidationIssue {
                    code: i.code,
                    node_id: i.node_id,
                    message: i.message,
                    remediation: i.remediation,
                })
                .collect(),
            rendered,
        };
        match serde_json::to_string(&cli_report) {
            Ok(json) => {
                println!("{json}");
                if !is_ok {
                    std::process::exit(1);
                }
            }
            Err(err) => {
                eprintln!("failed to serialize validation report: {err}");
                std::process::exit(2);
            }
        }
        return;
    }

    if !report.is_ok() {
        eprintln!("{}", report.render());
        std::process::exit(1);
    }

    match ProceduralEngine::generate_from_json(&input) {
        Ok(world) => {
            let cli = from_generated(world);
            match serde_json::to_string(&cli) {
                Ok(json) => println!("{json}"),
                Err(err) => {
                    eprintln!("failed to serialize generated world: {err}");
                    std::process::exit(2);
                }
            }
        }
        Err(err) => {
            eprintln!("{err}");
            std::process::exit(1);
        }
    }
}
