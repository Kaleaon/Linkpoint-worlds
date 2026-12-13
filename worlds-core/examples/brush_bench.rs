use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use loro::LoroMap;
use worlds_core::crdt::{VoxelEdit, WorldCrdt};
use worlds_core::sync::{CoalescerConfig, OutboundDiffCoalescer};

struct CountingAlloc;

static ALLOC_COUNT: AtomicUsize = AtomicUsize::new(0);
static ALLOC_BYTES: AtomicUsize = AtomicUsize::new(0);

unsafe impl GlobalAlloc for CountingAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
        ALLOC_BYTES.fetch_add(layout.size(), Ordering::Relaxed);
        System.alloc(layout)
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        System.dealloc(ptr, layout)
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
        ALLOC_BYTES.fetch_add(new_size, Ordering::Relaxed);
        System.realloc(ptr, layout, new_size)
    }
}

#[global_allocator]
static GLOBAL: CountingAlloc = CountingAlloc;

fn reset_alloc_counters() {
    ALLOC_COUNT.store(0, Ordering::SeqCst);
    ALLOC_BYTES.store(0, Ordering::SeqCst);
}

fn read_alloc_counters() -> (usize, usize) {
    (
        ALLOC_COUNT.load(Ordering::SeqCst),
        ALLOC_BYTES.load(Ordering::SeqCst),
    )
}

fn spherical_brush_edits(center: [i32; 3], radius: i32) -> Vec<VoxelEdit> {
    let r2 = radius * radius;
    let mut edits = Vec::new();
    for dx in -radius..=radius {
        for dy in -radius..=radius {
            for dz in -radius..=radius {
                if dx * dx + dy * dy + dz * dz <= r2 {
                    let wx = center[0] + dx;
                    let wy = center[1] + dy;
                    let wz = center[2] + dz;
                    edits.push(VoxelEdit::new(
                        [wx.div_euclid(16), wy.div_euclid(16), wz.div_euclid(16)],
                        [
                            wx.rem_euclid(16) as u8,
                            wy.rem_euclid(16) as u8,
                            wz.rem_euclid(16) as u8,
                        ],
                        3,
                        1024,
                    ));
                }
            }
        }
    }
    edits
}

/// Reproduces the original pre-optimization per-voxel commit and heap string formatting path.
#[allow(deprecated)]
fn legacy_set_voxel(world: &WorldCrdt, edit: VoxelEdit) {
    let terrain = world.doc.get_map("terrain");
    let chunk_key = format!("{},{},{}", edit.chunk[0], edit.chunk[1], edit.chunk[2]);
    let chunk_map = terrain
        .get_or_create_container(&chunk_key, LoroMap::new())
        .unwrap();
    let voxel_idx =
        ((edit.local[0] as u16) | ((edit.local[1] as u16) << 4) | ((edit.local[2] as u16) << 8))
            .to_string();
    let packed_val = (((edit.material as u32) << 16) | (edit.density as u32)) as i64;
    chunk_map.insert(&voxel_idx, packed_val).unwrap();
    world.doc.commit();
}

fn main() {
    println!(
        "{:<8} {:<8} | {:>12} {:>12} {:>12} {:>10} | {:>12} {:>12} {:>12} {:>10} | {:>8}",
        "Radius",
        "Voxels",
        "Base Commits",
        "Base Frames",
        "Base Allocs",
        "Base (ms)",
        "Opt Commits",
        "Opt Frames",
        "Opt Allocs",
        "Opt (ms)",
        "Speedup"
    );
    println!("{}", "-".repeat(134));

    for radius in [2, 4, 8] {
        let edits = spherical_brush_edits([15, 15, 15], radius);

        // --- Baseline: legacy per-voxel commit + unbounded per-commit frame emission ---
        let base_world = WorldCrdt::new(42, 64.0);
        let base_commits = Arc::new(AtomicUsize::new(0));
        let base_frames = Arc::new(AtomicUsize::new(0));
        let bc = Arc::clone(&base_commits);
        let bf = Arc::clone(&base_frames);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
        let _base_sub = base_world
            .doc
            .subscribe_local_update(Box::new(move |bytes| {
                bc.fetch_add(1, Ordering::Relaxed);
                let _ = tx.send(bytes.to_vec());
                true
            }));

        reset_alloc_counters();
        let t0 = Instant::now();
        for &edit in &edits {
            legacy_set_voxel(&base_world, edit);
        }
        while rx.try_recv().is_ok() {
            bf.fetch_add(1, Ordering::Relaxed);
        }
        let base_elapsed = t0.elapsed();
        let (base_allocs, _base_bytes) = read_alloc_counters();

        // --- Optimized: set_voxels_batch + cached keys + bounded coalescer ---
        let opt_world = WorldCrdt::new(42, 64.0);
        let opt_commits = Arc::new(AtomicUsize::new(0));
        let oc = Arc::clone(&opt_commits);
        let _opt_sub = opt_world.doc.subscribe_local_update(Box::new(move |_| {
            oc.fetch_add(1, Ordering::Relaxed);
            true
        }));
        let opt_doc = Arc::new(opt_world.doc);
        let mut coalescer = OutboundDiffCoalescer::attach(
            Arc::clone(&opt_doc),
            CoalescerConfig {
                channel_capacity: 64,
                flush_interval: Duration::ZERO,
                max_payload_bytes: None,
            },
        );
        // Re-wrap for benchmark call using the same underlying doc via WorldCrdt::set_voxels_batch
        let opt_wrapper = WorldCrdt {
            doc: (*opt_doc).clone(),
        };

        reset_alloc_counters();
        let t1 = Instant::now();
        opt_wrapper.set_voxels_batch(&edits);
        let frames = coalescer.flush_now().unwrap();
        let opt_elapsed = t1.elapsed();
        let (opt_allocs, _opt_bytes) = read_alloc_counters();

        let speedup = base_elapsed.as_secs_f64() / opt_elapsed.as_secs_f64().max(1e-9);
        println!(
            "{:<8} {:<8} | {:>12} {:>12} {:>12} {:>10.3} | {:>12} {:>12} {:>12} {:>10.3} | {:>7.1}x",
            radius,
            edits.len(),
            base_commits.load(Ordering::Relaxed),
            base_frames.load(Ordering::Relaxed),
            base_allocs,
            base_elapsed.as_secs_f64() * 1000.0,
            opt_commits.load(Ordering::Relaxed),
            frames.len(),
            opt_allocs,
            opt_elapsed.as_secs_f64() * 1000.0,
            speedup
        );
    }
}
