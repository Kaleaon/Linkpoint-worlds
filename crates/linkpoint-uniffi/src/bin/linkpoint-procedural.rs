//! Lightweight CLI bridge around `linkpoint_uniffi::generate_procedural_world_json`
//! and `validate_procedural_spec_json` so dependency-free JVM hosts (`world-host`,
//! `explorer`) can invoke the exact Rust `ProceduralEngine` without JNA jars on the
//! classpath while preserving `DECISIONS D11` single-implementation determinism.

use std::io::{self, Read};

use linkpoint_uniffi::{
    generate_procedural_world_json, validate_procedural_spec_json, FfiGeneratedWorld,
};
use serde::Serialize;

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

fn from_ffi(w: FfiGeneratedWorld) -> CliGeneratedWorld {
    CliGeneratedWorld {
        content_hash_hex: w.content_hash_hex,
        terrain_heightmap: w.terrain_heightmap.map(|hf| CliHeightfield {
            width: hf.width,
            height: hf.height,
            cell_size: hf.cell_size,
            heightmap_r32_base64: encode_base64(&hf.heightmap_r32),
        }),
        architecture_meshes: w
            .architecture_meshes
            .into_iter()
            .map(|m| CliMesh {
                id: m.id,
                positions: m.positions,
                normals: m.normals,
                uvs: m.uvs,
                indices: m.indices,
                material_slot: m.material_slot,
                instance_count: m.instance_count,
            })
            .collect(),
        materials: w
            .materials
            .into_iter()
            .map(|m| CliMaterial {
                slot: m.slot,
                width: m.width,
                height: m.height,
                albedo_rgba8_base64: encode_base64(&m.albedo_rgba8),
                roughness_r8_base64: encode_base64(&m.roughness_r8),
                normal_rgb8_base64: encode_base64(&m.normal_rgb8),
            })
            .collect(),
        total_vertices: w.total_vertices,
        total_instances: w.total_instances,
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

    if validate_only {
        let report = validate_procedural_spec_json(input);
        match serde_json::to_string(&report) {
            Ok(json) => {
                println!("{json}");
                if !report.is_ok {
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

    match generate_procedural_world_json(input) {
        Ok(world) => {
            let cli = from_ffi(world);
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
