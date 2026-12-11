//! `worlds-core`: engine-agnostic manifold locomotion and camera math for
//! Linkpoint Worlds.

pub mod controller;
pub mod math;

pub use controller::{
    CameraMode, CameraPose, CastHit, ControllerConfig, ControllerInput, LocomotionMode, ManifoldUp,
    MoveStance, NoPhysics, PhysicsQuery, SphericalController,
};
pub use math::{Quat, Vec2, Vec3};
