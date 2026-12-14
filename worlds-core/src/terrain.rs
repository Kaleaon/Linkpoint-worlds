//! Deterministic seeded terrain. This is a line-for-line port of the B0
//! Kotlin `heightAt`/`valueNoise` (seeded 3D value-noise fBm, 4 octaves),
//! including i64 wrapping arithmetic, so a seed yields identical heights in
//! the viewer spike and in worlds-core. `gen_version` is pinned per world;
//! changing the noise means bumping it, never reshaping an existing home.

use crate::manifold::Vec3d;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlanetParams {
    pub seed: u64,
    pub gen_version: u32,
    pub radius: f64,
}

impl Default for PlanetParams {
    fn default() -> Self {
        Self {
            seed: 42,
            gen_version: 1,
            radius: 64.0,
        }
    }
}

impl PlanetParams {
    /// Terrain height above `radius` along a unit direction; the collision
    /// surface. Pure function of (seed, gen_version, direction).
    pub fn height_at(&self, direction: Vec3d) -> f64 {
        let d = direction.normalized(Vec3d::Y);
        let mut amp = 3.2f64;
        let mut freq = 2.0f64;
        let mut sum = 0.0f64;
        let mut norm = 0.0f64;
        for octave in 0..4i64 {
            // Kotlin: seed + octave * 0x9E3779B97F4A7C15 + genVersion (i64 wrap).
            let s = (self.seed as i64)
                .wrapping_add(octave.wrapping_mul(0x9E3779B97F4A7C15u64 as i64))
                .wrapping_add(self.gen_version as i64);
            sum += amp * value_noise(d * freq, s);
            norm += amp;
            amp *= 0.5;
            freq *= 2.1;
        }
        sum / norm * 3.2 + 0.8
    }
}

/// Deterministic hash-lattice value noise in 3D, output in -1..1.
/// Port of the Kotlin original; all hash math is wrapping i64.
pub fn value_noise(p: Vec3d, seed: i64) -> f64 {
    let xi = p.x.floor() as i64;
    let yi = p.y.floor() as i64;
    let zi = p.z.floor() as i64;
    let xf = p.x - xi as f64;
    let yf = p.y - yi as f64;
    let zf = p.z - zi as f64;
    fn fade(t: f64) -> f64 {
        t * t * (3.0 - 2.0 * t)
    }
    let (u, v, w) = (fade(xf), fade(yf), fade(zf));
    fn lattice(seed: i64, x: i64, y: i64, z: i64) -> f64 {
        let mut h = seed;
        h ^= x.wrapping_mul(0xBF58476D1CE4E5B9u64 as i64);
        h ^= y.wrapping_mul(0x94D049BB133111EBu64 as i64);
        h ^= z.wrapping_mul(0x2545F4914F6CDD1Du64 as i64);
        h ^= (h as u64 >> 30) as i64;
        h = h.wrapping_mul(0xBF58476D1CE4E5B9u64 as i64);
        h ^= (h as u64 >> 27) as i64;
        h = h.wrapping_mul(0x94D049BB133111EBu64 as i64);
        h ^= (h as u64 >> 31) as i64;
        // Top 53 bits -> 0..1 -> -1..1 (Kotlin: (h ushr 11) / 2^53 * 2 - 1)
        (((h as u64 >> 11) as f64) / ((1i64 << 53) as f64)) * 2.0 - 1.0
    }
    fn lerp(a: f64, b: f64, t: f64) -> f64 {
        a + (b - a) * t
    }
    lerp(
        lerp(
            lerp(lattice(seed, xi, yi, zi), lattice(seed, xi + 1, yi, zi), u),
            lerp(
                lattice(seed, xi, yi + 1, zi),
                lattice(seed, xi + 1, yi + 1, zi),
                u,
            ),
            v,
        ),
        lerp(
            lerp(
                lattice(seed, xi, yi, zi + 1),
                lattice(seed, xi + 1, yi, zi + 1),
                u,
            ),
            lerp(
                lattice(seed, xi, yi + 1, zi + 1),
                lattice(seed, xi + 1, yi + 1, zi + 1),
                u,
            ),
            v,
        ),
        w,
    )
}

/// Avatar simulation on a spherical planet: port of B0 `LocalWorldSession`
/// tick (parallel transport, tangent movement, radial gravity/jump/fly,
/// ground = height function). The seam B2's viewer session will call.
#[derive(Debug, Clone, Copy)]
pub struct AvatarState {
    pub position: Vec3d,
    pub orientation: crate::manifold::Quatd,
    pub cam_pitch: f64,
    pub radial_velocity: f64,
    pub grounded: bool,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct MoveInput {
    pub strafe: f64,
    pub forward: f64,
    pub yaw_delta: f64,
    pub pitch_delta: f64,
    pub jump: bool,
    pub fly: bool,
}

pub const WALK_SPEED: f64 = 6.0;
pub const FLY_SPEED: f64 = 14.0;
pub const JUMP_SPEED: f64 = 4.5;
pub const GRAVITY: f64 = 9.81;

#[derive(Debug, Clone)]
pub struct LocalPlanet {
    pub params: PlanetParams,
    pub state: AvatarState,
}

impl LocalPlanet {
    pub fn new(params: PlanetParams) -> Self {
        let dir = Vec3d::Y;
        let pos = dir * (params.radius + params.height_at(dir));
        Self {
            params,
            state: AvatarState {
                position: pos,
                orientation: crate::manifold::Quatd::IDENTITY,
                cam_pitch: 0.0,
                radial_velocity: 0.0,
                grounded: true,
            },
        }
    }

    pub fn tick(&mut self, input: MoveInput, dt_seconds: f64) -> AvatarState {
        use crate::manifold::{transport_and_yaw, Manifold};
        let dt = dt_seconds.clamp(0.0, 0.1);
        if dt == 0.0 {
            return self.state;
        }
        let s = self.state;
        let target_up = Manifold::Sphere.up_at(s.position);
        let orientation = transport_and_yaw(s.orientation, target_up, input.yaw_delta);
        let pitch = (s.cam_pitch + input.pitch_delta).clamp(-1.4, 1.4);

        let forward = orientation.rotate(Vec3d::NEG_Z);
        let right = orientation.rotate(Vec3d::X);
        let wish = right * input.strafe + forward * input.forward;
        let wish_dir = if wish.length() > 1e-9 {
            wish.normalized(Vec3d::ZERO)
        } else {
            Vec3d::ZERO
        };
        let speed = if input.fly { FLY_SPEED } else { WALK_SPEED };
        let mut pos = s.position + wish_dir * (speed * dt);

        let mut radial_vel = s.radial_velocity;
        let ground_r = self.params.radius + self.params.height_at(pos.normalized(Vec3d::Y));
        let altitude = pos.length() - ground_r;
        let mut grounded = altitude <= 0.001 && radial_vel <= 0.0;
        if input.jump && grounded {
            radial_vel = JUMP_SPEED;
            grounded = false;
        }
        if input.fly {
            radial_vel = if input.jump { FLY_SPEED * 0.6 } else { 0.0 };
            grounded = false;
        } else if !grounded {
            radial_vel -= GRAVITY * dt;
        }
        let up_now = pos.normalized(Vec3d::Y);
        pos = pos + up_now * (radial_vel * dt);
        let new_ground_r = self.params.radius + self.params.height_at(pos.normalized(Vec3d::Y));
        if pos.length() <= new_ground_r {
            pos = pos.normalized(Vec3d::Y) * new_ground_r;
            radial_vel = 0.0;
            grounded = true;
        }
        self.state = AvatarState {
            position: pos,
            orientation,
            cam_pitch: pitch,
            radial_velocity: radial_vel,
            grounded,
        };
        self.state
    }
}
