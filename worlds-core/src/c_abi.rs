//! C ABI surface embedded directly in `worlds-core` (`feature = "c-abi"`).
//!
//! Provides opaque `WorldsSession*` handles, fixed-size POD structs for
//! zero-allocation 60–120 Hz Filament render loops (`WorldsVec3d`,
//! `WorldsMoveInput`, `WorldsAvatarRenderPose`, `WorldsAvatarPacket48`,
//! `WorldsSpatialAudio`), `int32_t` error codes (`0` = OK, negative = error),
//! thread-local `worlds_last_error()`, and explicit free functions matching
//! `worlds-core/include/worlds_core.h` (`docs/SUBSYSTEM-SPECS.md` §1.2).

#![allow(clippy::missing_safety_doc)]

use std::cell::RefCell;
use std::ffi::{CStr, CString};
use std::os::raw::c_char;
use std::ptr;

use crate::compat::SCHEMA_VERSION;
use crate::manifold::{Manifold, Quatd, Vec3d};
use crate::packet::{AvatarPacket, AVATAR_PACKET_LEN};
use crate::session_core::{
    HostWorldConfig, IdentityBackup, JoinWorldConfig, OfflineWorldConfig, PlaceObjectRequest,
    SessionCore,
};
use crate::terrain::MoveInput;

pub const WORLDS_OK: i32 = 0;
pub const WORLDS_ERR_NULL_PTR: i32 = -1;
pub const WORLDS_ERR_INVALID_ARG: i32 = -2;
pub const WORLDS_ERR_SESSION: i32 = -3;
pub const WORLDS_ERR_BUFFER_TOO_SMALL: i32 = -4;

thread_local! {
    static LAST_ERROR: RefCell<CString> = RefCell::new(CString::new("").expect("empty cstr"));
}

fn set_last_error(msg: impl AsRef<str>) {
    let clean = msg.as_ref().replace('\0', " ");
    let cstr = CString::new(clean).unwrap_or_else(|_| CString::new("error").expect("cstr"));
    LAST_ERROR.with(|slot| {
        *slot.borrow_mut() = cstr;
    });
}

fn clear_last_error() {
    set_last_error("");
}

unsafe fn cstr_to_str<'a>(ptr: *const c_char) -> Result<&'a str, i32> {
    if ptr.is_null() {
        set_last_error("null C string pointer");
        return Err(WORLDS_ERR_NULL_PTR);
    }
    CStr::from_ptr(ptr).to_str().map_err(|_| {
        set_last_error("invalid UTF-8 string");
        WORLDS_ERR_INVALID_ARG
    })
}

fn into_c_string(s: String) -> *mut c_char {
    let clean = s.replace('\0', " ");
    CString::new(clean)
        .map(CString::into_raw)
        .unwrap_or(ptr::null_mut())
}

fn parse_manifold_u32(kind: u32) -> Result<Manifold, i32> {
    match kind {
        0 => Ok(Manifold::Sphere),
        1 => Ok(Manifold::Ring),
        2 => Ok(Manifold::Flat),
        _ => {
            set_last_error(format!("invalid manifold kind: {kind}"));
            Err(WORLDS_ERR_INVALID_ARG)
        }
    }
}

/// Opaque session handle for C/C++ Filament shells.
pub struct WorldsSession {
    core: SessionCore,
}

/// Plain-old-data f64 3D vector for C ABI hot paths.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct WorldsVec3d {
    pub x: f64,
    pub y: f64,
    pub z: f64,
}

/// Plain-old-data f64 quaternion (`x, y, z, w`) for C ABI hot paths.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct WorldsQuatd {
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub w: f64,
}

/// Plain-old-data movement input matching `worlds_core::terrain::MoveInput`.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct WorldsMoveInput {
    pub strafe: f64,
    pub forward: f64,
    pub yaw_delta: f64,
    pub pitch_delta: f64,
    pub jump: u8,
    pub fly: u8,
}

/// Plain-old-data render pose returned without heap allocation on 60–120 Hz frames.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct WorldsAvatarRenderPose {
    pub world_pos: [f64; 3],
    pub rel_pos: [f32; 3],
    pub rot: [f32; 4],
    pub vel: [f32; 3],
    pub cam_pitch: f64,
    pub tick: u32,
    pub flags: u32,
    pub grounded: u8,
}

/// Plain-old-data representation of the canonical 48-byte `AvatarPacket`.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct WorldsAvatarPacket48 {
    pub pos: [f32; 3],
    pub rot: [f32; 4],
    pub vel: [f32; 3],
    pub tick: u32,
    pub flags: u32,
}

/// Plain-old-data spatial audio output from tangent-plane 3D audio math.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct WorldsSpatialAudio {
    pub distance: f32,
    pub gain: f32,
    pub pan: f32,
    pub local_dir: [f32; 3],
}

/// Returns the thread-local last error message (never null; empty string if OK).
#[no_mangle]
pub extern "C" fn worlds_last_error() -> *const c_char {
    LAST_ERROR.with(|slot| slot.borrow().as_ptr())
}

/// Returns the compatibility contract schema version (`1`).
#[no_mangle]
pub extern "C" fn worlds_compatibility_schema_version() -> u32 {
    SCHEMA_VERSION
}

/// Frees a C string previously returned by a `worlds_*` function.
#[no_mangle]
pub unsafe extern "C" fn worlds_string_free(ptr: *mut c_char) {
    if !ptr.is_null() {
        drop(CString::from_raw(ptr));
    }
}

/// Frees a byte buffer previously allocated by a `worlds_*` function.
#[no_mangle]
pub unsafe extern "C" fn worlds_bytes_free(ptr: *mut u8, len: usize) {
    if !ptr.is_null() && len > 0 {
        let _ = Vec::from_raw_parts(ptr, len, len);
    }
}

/// Allocates a new `WorldsSession`. Must be released with `worlds_session_free`.
#[no_mangle]
pub extern "C" fn worlds_session_new() -> *mut WorldsSession {
    clear_last_error();
    Box::into_raw(Box::new(WorldsSession {
        core: SessionCore::new(),
    }))
}

/// Closes and frees a `WorldsSession`.
#[no_mangle]
pub unsafe extern "C" fn worlds_session_free(session: *mut WorldsSession) {
    if !session.is_null() {
        let boxed = Box::from_raw(session);
        boxed.core.leave();
    }
}

/// Opens a solo offline world and writes `SessionInfo` JSON to `*out_info_json` (if non-null).
#[no_mangle]
pub unsafe extern "C" fn worlds_session_open_offline(
    session: *mut WorldsSession,
    state_dir: *const c_char,
    display_name: *const c_char,
    world_name: *const c_char,
    manifold_kind: u32,
    seed: u64,
    gen_version: u32,
    radius: f64,
    out_info_json: *mut *mut c_char,
) -> i32 {
    clear_last_error();
    if session.is_null() {
        set_last_error("null session pointer");
        return WORLDS_ERR_NULL_PTR;
    }
    let state_dir = match cstr_to_str(state_dir) {
        Ok(s) => s.to_string(),
        Err(e) => return e,
    };
    let display_name = match cstr_to_str(display_name) {
        Ok(s) => s.to_string(),
        Err(e) => return e,
    };
    let world_name = match cstr_to_str(world_name) {
        Ok(s) => s.to_string(),
        Err(e) => return e,
    };
    let manifold = match parse_manifold_u32(manifold_kind) {
        Ok(m) => m,
        Err(e) => return e,
    };

    match (*session).core.open_offline_world(OfflineWorldConfig {
        state_dir,
        display_name,
        world_name,
        manifold,
        seed,
        gen_version,
        radius,
    }) {
        Ok(info) => {
            if !out_info_json.is_null() {
                let json = serde_json::to_string(&info).unwrap_or_default();
                *out_info_json = into_c_string(json);
            }
            WORLDS_OK
        }
        Err(e) => {
            set_last_error(e.to_string());
            WORLDS_ERR_SESSION
        }
    }
}

/// Hosts a multi-peer world on the dedicated Tokio runtime.
#[no_mangle]
pub unsafe extern "C" fn worlds_session_host(
    session: *mut WorldsSession,
    state_dir: *const c_char,
    display_name: *const c_char,
    world_name: *const c_char,
    manifold_kind: u32,
    seed: u64,
    gen_version: u32,
    radius: f64,
    max_peers: u32,
    local_only: u8,
    out_info_json: *mut *mut c_char,
) -> i32 {
    clear_last_error();
    if session.is_null() {
        set_last_error("null session pointer");
        return WORLDS_ERR_NULL_PTR;
    }
    let state_dir = match cstr_to_str(state_dir) {
        Ok(s) => s.to_string(),
        Err(e) => return e,
    };
    let display_name = match cstr_to_str(display_name) {
        Ok(s) => s.to_string(),
        Err(e) => return e,
    };
    let world_name = match cstr_to_str(world_name) {
        Ok(s) => s.to_string(),
        Err(e) => return e,
    };
    let manifold = match parse_manifold_u32(manifold_kind) {
        Ok(m) => m,
        Err(e) => return e,
    };

    match (*session).core.host_world(HostWorldConfig {
        state_dir,
        display_name,
        world_name,
        manifold,
        seed,
        gen_version,
        radius,
        relay_urls: Vec::new(),
        max_peers,
        local_only: local_only != 0,
    }) {
        Ok(info) => {
            if !out_info_json.is_null() {
                let json = serde_json::to_string(&info).unwrap_or_default();
                *out_info_json = into_c_string(json);
            }
            WORLDS_OK
        }
        Err(e) => {
            set_last_error(e.to_string());
            WORLDS_ERR_SESSION
        }
    }
}

/// Joins an existing hosted world via `EndpointTicket`.
#[no_mangle]
pub unsafe extern "C" fn worlds_session_join(
    session: *mut WorldsSession,
    state_dir: *const c_char,
    display_name: *const c_char,
    ticket: *const c_char,
    local_only: u8,
    out_info_json: *mut *mut c_char,
) -> i32 {
    clear_last_error();
    if session.is_null() {
        set_last_error("null session pointer");
        return WORLDS_ERR_NULL_PTR;
    }
    let state_dir = match cstr_to_str(state_dir) {
        Ok(s) => s.to_string(),
        Err(e) => return e,
    };
    let display_name = match cstr_to_str(display_name) {
        Ok(s) => s.to_string(),
        Err(e) => return e,
    };
    let ticket = match cstr_to_str(ticket) {
        Ok(s) => s.to_string(),
        Err(e) => return e,
    };

    match (*session).core.join_world(JoinWorldConfig {
        state_dir,
        display_name,
        ticket,
        relay_urls: Vec::new(),
        local_only: local_only != 0,
    }) {
        Ok(info) => {
            if !out_info_json.is_null() {
                let json = serde_json::to_string(&info).unwrap_or_default();
                *out_info_json = into_c_string(json);
            }
            WORLDS_OK
        }
        Err(e) => {
            set_last_error(e.to_string());
            WORLDS_ERR_SESSION
        }
    }
}

/// Cleanly leaves the active world session.
#[no_mangle]
pub unsafe extern "C" fn worlds_session_leave(session: *mut WorldsSession) -> i32 {
    clear_last_error();
    if session.is_null() {
        set_last_error("null session pointer");
        return WORLDS_ERR_NULL_PTR;
    }
    (*session).core.leave();
    WORLDS_OK
}

/// Non-blocking, zero-allocation f64 movement step writing the updated pose into `out_pose`.
#[no_mangle]
pub unsafe extern "C" fn worlds_session_send_move(
    session: *mut WorldsSession,
    input: WorldsMoveInput,
    dt_seconds: f64,
    out_pose: *mut WorldsAvatarRenderPose,
) -> i32 {
    if session.is_null() || out_pose.is_null() {
        set_last_error("null pointer in worlds_session_send_move");
        return WORLDS_ERR_NULL_PTR;
    }
    let snap = (*session).core.send_move(
        MoveInput {
            strafe: input.strafe,
            forward: input.forward,
            yaw_delta: input.yaw_delta,
            pitch_delta: input.pitch_delta,
            jump: input.jump != 0,
            fly: input.fly != 0,
        },
        dt_seconds,
    );
    *out_pose = WorldsAvatarRenderPose {
        world_pos: snap.world_pos,
        rel_pos: snap.rel_pos,
        rot: snap.rot,
        vel: snap.vel,
        cam_pitch: snap.cam_pitch,
        tick: snap.tick,
        flags: snap.flags,
        grounded: u8::from(snap.grounded),
    };
    WORLDS_OK
}

/// Deterministic f64 terrain height query along direction `(dir_x, dir_y, dir_z)`.
#[no_mangle]
pub unsafe extern "C" fn worlds_session_sample_terrain_height(
    session: *const WorldsSession,
    dir_x: f64,
    dir_y: f64,
    dir_z: f64,
    out_height: *mut f64,
) -> i32 {
    if session.is_null() || out_height.is_null() {
        set_last_error("null pointer in worlds_session_sample_terrain_height");
        return WORLDS_ERR_NULL_PTR;
    }
    *out_height = (*session).core.sample_terrain_height(dir_x, dir_y, dir_z);
    WORLDS_OK
}

/// Non-blocking, zero-allocation camera-relative local avatar pose poll.
#[no_mangle]
pub unsafe extern "C" fn worlds_session_poll_local_pose(
    session: *const WorldsSession,
    camera_origin: WorldsVec3d,
    out_pose: *mut WorldsAvatarRenderPose,
) -> i32 {
    if session.is_null() || out_pose.is_null() {
        set_last_error("null pointer in worlds_session_poll_local_pose");
        return WORLDS_ERR_NULL_PTR;
    }
    let state = (*session).core.poll_state(Vec3d::new(
        camera_origin.x,
        camera_origin.y,
        camera_origin.z,
    ));
    let s = state.local_avatar;
    *out_pose = WorldsAvatarRenderPose {
        world_pos: s.world_pos,
        rel_pos: s.rel_pos,
        rot: s.rot,
        vel: s.vel,
        cam_pitch: s.cam_pitch,
        tick: s.tick,
        flags: s.flags,
        grounded: u8::from(s.grounded),
    };
    WORLDS_OK
}

/// Non-blocking full world state poll serialized as JSON (free with `worlds_string_free`).
#[no_mangle]
pub unsafe extern "C" fn worlds_session_poll_state_json(
    session: *const WorldsSession,
    camera_origin: WorldsVec3d,
    out_json: *mut *mut c_char,
) -> i32 {
    if session.is_null() || out_json.is_null() {
        set_last_error("null pointer in worlds_session_poll_state_json");
        return WORLDS_ERR_NULL_PTR;
    }
    let state = (*session).core.poll_state(Vec3d::new(
        camera_origin.x,
        camera_origin.y,
        camera_origin.z,
    ));
    match serde_json::to_string(&state) {
        Ok(json) => {
            *out_json = into_c_string(json);
            WORLDS_OK
        }
        Err(e) => {
            set_last_error(e.to_string());
            WORLDS_ERR_SESSION
        }
    }
}

/// Non-blocking bounded event queue drain serialized as a JSON array (free with `worlds_string_free`).
#[no_mangle]
pub unsafe extern "C" fn worlds_session_drain_events_json(
    session: *mut WorldsSession,
    max_events: u32,
    out_json: *mut *mut c_char,
) -> i32 {
    if session.is_null() || out_json.is_null() {
        set_last_error("null pointer in worlds_session_drain_events_json");
        return WORLDS_ERR_NULL_PTR;
    }
    let events = (*session).core.drain_events(max_events);
    match serde_json::to_string(&events) {
        Ok(json) => {
            *out_json = into_c_string(json);
            WORLDS_OK
        }
        Err(e) => {
            set_last_error(e.to_string());
            WORLDS_ERR_SESSION
        }
    }
}

/// Encodes a canonical 48-byte `AvatarPacket` into caller-provided `out_buf` (`out_len >= 48`).
#[no_mangle]
pub unsafe extern "C" fn worlds_packet_encode_48(
    packet: WorldsAvatarPacket48,
    out_buf: *mut u8,
    out_len: usize,
) -> i32 {
    if out_buf.is_null() {
        set_last_error("null out_buf");
        return WORLDS_ERR_NULL_PTR;
    }
    if out_len < AVATAR_PACKET_LEN {
        set_last_error("output buffer smaller than 48 bytes");
        return WORLDS_ERR_BUFFER_TOO_SMALL;
    }
    let pkt = AvatarPacket {
        pos: packet.pos,
        rot: packet.rot,
        vel: packet.vel,
        tick: packet.tick,
        flags: packet.flags,
    };
    let bytes = pkt.encode();
    ptr::copy_nonoverlapping(bytes.as_ptr(), out_buf, AVATAR_PACKET_LEN);
    WORLDS_OK
}

/// Decodes and validates a canonical 48-byte `AvatarPacket` from `in_buf`.
#[no_mangle]
pub unsafe extern "C" fn worlds_packet_decode_48(
    in_buf: *const u8,
    in_len: usize,
    out_packet: *mut WorldsAvatarPacket48,
) -> i32 {
    if in_buf.is_null() || out_packet.is_null() {
        set_last_error("null pointer in worlds_packet_decode_48");
        return WORLDS_ERR_NULL_PTR;
    }
    let slice = std::slice::from_raw_parts(in_buf, in_len);
    let Some(pkt) = AvatarPacket::decode(slice) else {
        set_last_error("invalid 48-byte avatar packet");
        return WORLDS_ERR_INVALID_ARG;
    };
    *out_packet = WorldsAvatarPacket48 {
        pos: pkt.pos,
        rot: pkt.rot,
        vel: pkt.vel,
        tick: pkt.tick,
        flags: pkt.flags,
    };
    WORLDS_OK
}

/// Places a persistent CRDT scene object through `WorldDoc` admission.
///
/// `rot` must point to 4 floats (`[x, y, z, w]`) and `scale` must point to 3 floats (`[x, y, z]`).
#[no_mangle]
pub unsafe extern "C" fn worlds_session_place_object(
    session: *mut WorldsSession,
    asset_hash: *const c_char,
    pos: WorldsVec3d,
    rot: *const f32,
    scale: *const f32,
    out_result_json: *mut *mut c_char,
) -> i32 {
    clear_last_error();
    if session.is_null() || rot.is_null() || scale.is_null() {
        set_last_error("null pointer argument");
        return WORLDS_ERR_NULL_PTR;
    }
    let asset_hash = match cstr_to_str(asset_hash) {
        Ok(s) => s.to_string(),
        Err(e) => return e,
    };
    let rot_slice = std::slice::from_raw_parts(rot, 4);
    let scale_slice = std::slice::from_raw_parts(scale, 3);
    match (*session).core.place_object(PlaceObjectRequest {
        parent_id: None,
        asset_hash,
        pos: [pos.x, pos.y, pos.z],
        rot: [rot_slice[0], rot_slice[1], rot_slice[2], rot_slice[3]],
        scale: [scale_slice[0], scale_slice[1], scale_slice[2]],
    }) {
        Ok(res) => {
            if !out_result_json.is_null() {
                let json = serde_json::to_string(&res).unwrap_or_default();
                *out_result_json = into_c_string(json);
            }
            WORLDS_OK
        }
        Err(e) => {
            set_last_error(e.to_string());
            WORLDS_ERR_SESSION
        }
    }
}

/// Removes a persistent CRDT scene object by node ID string.
#[no_mangle]
pub unsafe extern "C" fn worlds_session_remove_object(
    session: *mut WorldsSession,
    node_id: *const c_char,
    out_result_json: *mut *mut c_char,
) -> i32 {
    clear_last_error();
    if session.is_null() {
        set_last_error("null session pointer");
        return WORLDS_ERR_NULL_PTR;
    }
    let node_id = match cstr_to_str(node_id) {
        Ok(s) => s,
        Err(e) => return e,
    };
    match (*session).core.remove_object(node_id) {
        Ok(res) => {
            if !out_result_json.is_null() {
                let json = serde_json::to_string(&res).unwrap_or_default();
                *out_result_json = into_c_string(json);
            }
            WORLDS_OK
        }
        Err(e) => {
            set_last_error(e.to_string());
            WORLDS_ERR_SESSION
        }
    }
}

/// Grants editor permissions to `peer_id` (host-only).
#[no_mangle]
pub unsafe extern "C" fn worlds_session_grant_editor(
    session: *mut WorldsSession,
    peer_id: *const c_char,
) -> i32 {
    clear_last_error();
    if session.is_null() {
        set_last_error("null session pointer");
        return WORLDS_ERR_NULL_PTR;
    }
    let peer_id = match cstr_to_str(peer_id) {
        Ok(s) => s,
        Err(e) => return e,
    };
    match (*session).core.grant_editor(peer_id) {
        Ok(()) => WORLDS_OK,
        Err(e) => {
            set_last_error(e.to_string());
            WORLDS_ERR_SESSION
        }
    }
}

/// Revokes editor permissions from `peer_id` and bumps ACL epoch (host-only).
#[no_mangle]
pub unsafe extern "C" fn worlds_session_revoke_editor(
    session: *mut WorldsSession,
    peer_id: *const c_char,
) -> i32 {
    clear_last_error();
    if session.is_null() {
        set_last_error("null session pointer");
        return WORLDS_ERR_NULL_PTR;
    }
    let peer_id = match cstr_to_str(peer_id) {
        Ok(s) => s,
        Err(e) => return e,
    };
    match (*session).core.revoke_editor(peer_id) {
        Ok(()) => WORLDS_OK,
        Err(e) => {
            set_last_error(e.to_string());
            WORLDS_ERR_SESSION
        }
    }
}

/// Issues a host-signed `CapabilityToken` JSON string (free with `worlds_string_free`).
#[no_mangle]
pub unsafe extern "C" fn worlds_session_issue_capability_token(
    session: *const WorldsSession,
    grantee_peer_id: *const c_char,
    ttl_seconds: u64,
    out_token_json: *mut *mut c_char,
) -> i32 {
    clear_last_error();
    if session.is_null() || out_token_json.is_null() {
        set_last_error("null pointer");
        return WORLDS_ERR_NULL_PTR;
    }
    let grantee = match cstr_to_str(grantee_peer_id) {
        Ok(s) => s,
        Err(e) => return e,
    };
    match (*session).core.issue_capability_token(grantee, ttl_seconds) {
        Ok(json) => {
            *out_token_json = into_c_string(json);
            WORLDS_OK
        }
        Err(e) => {
            set_last_error(e.to_string());
            WORLDS_ERR_SESSION
        }
    }
}

/// Verifies a host-signed `CapabilityToken` JSON (`*out_valid` set to `1` or `0`).
#[no_mangle]
pub unsafe extern "C" fn worlds_session_verify_capability_token(
    session: *const WorldsSession,
    token_json: *const c_char,
    now_unix_secs: u64,
    out_valid: *mut u8,
) -> i32 {
    clear_last_error();
    if session.is_null() || out_valid.is_null() {
        set_last_error("null pointer");
        return WORLDS_ERR_NULL_PTR;
    }
    let json = match cstr_to_str(token_json) {
        Ok(s) => s,
        Err(e) => return e,
    };
    match (*session).core.verify_capability_token(json, now_unix_secs) {
        Ok(valid) => {
            *out_valid = u8::from(valid);
            WORLDS_OK
        }
        Err(e) => {
            set_last_error(e.to_string());
            WORLDS_ERR_INVALID_ARG
        }
    }
}

/// Sends an ephemeral chat message (`TAG_CHAT = 0x08`).
#[no_mangle]
pub unsafe extern "C" fn worlds_session_send_chat(
    session: *mut WorldsSession,
    body: *const c_char,
    out_result_json: *mut *mut c_char,
) -> i32 {
    clear_last_error();
    if session.is_null() {
        set_last_error("null session pointer");
        return WORLDS_ERR_NULL_PTR;
    }
    let body = match cstr_to_str(body) {
        Ok(s) => s,
        Err(e) => return e,
    };
    match (*session).core.send_chat(body) {
        Ok(res) => {
            if !out_result_json.is_null() {
                let json = serde_json::to_string(&res).unwrap_or_default();
                *out_result_json = into_c_string(json);
            }
            WORLDS_OK
        }
        Err(e) => {
            set_last_error(e.to_string());
            WORLDS_ERR_SESSION
        }
    }
}

/// Sets local voice microphone mute state.
#[no_mangle]
pub unsafe extern "C" fn worlds_session_set_voice_muted(
    session: *mut WorldsSession,
    muted: u8,
) -> i32 {
    if session.is_null() {
        set_last_error("null session pointer");
        return WORLDS_ERR_NULL_PTR;
    }
    (*session).core.set_voice_muted(muted != 0);
    WORLDS_OK
}

/// Computes tangent-plane 3D spatial audio parameters without heap allocation.
#[no_mangle]
pub unsafe extern "C" fn worlds_session_compute_spatial_audio(
    session: *const WorldsSession,
    listener_pos: WorldsVec3d,
    listener_orientation: WorldsQuatd,
    listener_up: WorldsVec3d,
    speaker_pos: WorldsVec3d,
    out_audio: *mut WorldsSpatialAudio,
) -> i32 {
    if session.is_null() || out_audio.is_null() {
        set_last_error("null pointer");
        return WORLDS_ERR_NULL_PTR;
    }
    let params = (*session).core.compute_spatial_audio(
        Vec3d::new(listener_pos.x, listener_pos.y, listener_pos.z),
        Quatd::new(
            listener_orientation.x,
            listener_orientation.y,
            listener_orientation.z,
            listener_orientation.w,
        ),
        Vec3d::new(listener_up.x, listener_up.y, listener_up.z),
        Vec3d::new(speaker_pos.x, speaker_pos.y, speaker_pos.z),
    );
    *out_audio = WorldsSpatialAudio {
        distance: params.distance,
        gain: params.gain,
        pan: params.pan,
        local_dir: params.local_dir,
    };
    WORLDS_OK
}

/// Blocks a peer locally in the Avatar Safety Shield.
#[no_mangle]
pub unsafe extern "C" fn worlds_session_block_peer(
    session: *mut WorldsSession,
    peer_id: *const c_char,
) -> i32 {
    clear_last_error();
    if session.is_null() {
        set_last_error("null session pointer");
        return WORLDS_ERR_NULL_PTR;
    }
    let peer_id = match cstr_to_str(peer_id) {
        Ok(s) => s,
        Err(e) => return e,
    };
    match (*session).core.block_peer(peer_id) {
        Ok(()) => WORLDS_OK,
        Err(e) => {
            set_last_error(e.to_string());
            WORLDS_ERR_INVALID_ARG
        }
    }
}

/// Unblocks a peer locally in the Avatar Safety Shield.
#[no_mangle]
pub unsafe extern "C" fn worlds_session_unblock_peer(
    session: *mut WorldsSession,
    peer_id: *const c_char,
) -> i32 {
    clear_last_error();
    if session.is_null() {
        set_last_error("null session pointer");
        return WORLDS_ERR_NULL_PTR;
    }
    let peer_id = match cstr_to_str(peer_id) {
        Ok(s) => s,
        Err(e) => return e,
    };
    match (*session).core.unblock_peer(peer_id) {
        Ok(()) => WORLDS_OK,
        Err(e) => {
            set_last_error(e.to_string());
            WORLDS_ERR_INVALID_ARG
        }
    }
}

/// Enables or disables Avatar Safety Shield Safe Mode.
#[no_mangle]
pub unsafe extern "C" fn worlds_session_set_safe_mode(
    session: *mut WorldsSession,
    enabled: u8,
) -> i32 {
    if session.is_null() {
        set_last_error("null session pointer");
        return WORLDS_ERR_NULL_PTR;
    }
    (*session).core.set_safe_mode(enabled != 0);
    WORLDS_OK
}

/// Signs an abuse report JSON payload using the local federated key (free with `worlds_string_free`).
#[no_mangle]
pub unsafe extern "C" fn worlds_session_create_abuse_report(
    session: *const WorldsSession,
    target_type: *const c_char,
    target_id: *const c_char,
    category: *const c_char,
    notes: *const c_char,
    timestamp_ms: u64,
    out_report_json: *mut *mut c_char,
) -> i32 {
    clear_last_error();
    if session.is_null() || out_report_json.is_null() {
        set_last_error("null pointer");
        return WORLDS_ERR_NULL_PTR;
    }
    let target_type = match cstr_to_str(target_type) {
        Ok(s) => s,
        Err(e) => return e,
    };
    let target_id = match cstr_to_str(target_id) {
        Ok(s) => s,
        Err(e) => return e,
    };
    let category = match cstr_to_str(category) {
        Ok(s) => s,
        Err(e) => return e,
    };
    let notes = match cstr_to_str(notes) {
        Ok(s) => s,
        Err(e) => return e,
    };
    match (*session).core.create_signed_abuse_report(
        target_type,
        target_id,
        category,
        notes,
        timestamp_ms,
    ) {
        Ok(json) => {
            *out_report_json = into_c_string(json);
            WORLDS_OK
        }
        Err(e) => {
            set_last_error(e.to_string());
            WORLDS_ERR_SESSION
        }
    }
}

/// Exports an encrypted TPV-isolated identity backup as JSON (free with `worlds_string_free`).
#[no_mangle]
pub unsafe extern "C" fn worlds_session_export_identity_backup(
    session: *const WorldsSession,
    passphrase: *const c_char,
    out_backup_json: *mut *mut c_char,
) -> i32 {
    clear_last_error();
    if session.is_null() || out_backup_json.is_null() {
        set_last_error("null pointer");
        return WORLDS_ERR_NULL_PTR;
    }
    let passphrase = match cstr_to_str(passphrase) {
        Ok(s) => s,
        Err(e) => return e,
    };
    match (*session).core.export_identity_backup(passphrase) {
        Ok(backup) => {
            let json = serde_json::to_string(&backup).unwrap_or_default();
            *out_backup_json = into_c_string(json);
            WORLDS_OK
        }
        Err(e) => {
            set_last_error(e.to_string());
            WORLDS_ERR_SESSION
        }
    }
}

/// Restores an encrypted identity backup JSON into a TPV-isolated `state_dir`.
#[no_mangle]
pub unsafe extern "C" fn worlds_session_import_identity_backup(
    session: *const WorldsSession,
    state_dir: *const c_char,
    backup_json: *const c_char,
    passphrase: *const c_char,
    overwrite: u8,
    out_identity_json: *mut *mut c_char,
) -> i32 {
    clear_last_error();
    if session.is_null() {
        set_last_error("null session pointer");
        return WORLDS_ERR_NULL_PTR;
    }
    let state_dir = match cstr_to_str(state_dir) {
        Ok(s) => s,
        Err(e) => return e,
    };
    let backup_json = match cstr_to_str(backup_json) {
        Ok(s) => s,
        Err(e) => return e,
    };
    let passphrase = match cstr_to_str(passphrase) {
        Ok(s) => s,
        Err(e) => return e,
    };
    let backup: IdentityBackup = match serde_json::from_str(backup_json) {
        Ok(b) => b,
        Err(e) => {
            set_last_error(e.to_string());
            return WORLDS_ERR_INVALID_ARG;
        }
    };
    match (*session)
        .core
        .import_identity_backup(state_dir, &backup, passphrase, overwrite != 0)
    {
        Ok(info) => {
            if !out_identity_json.is_null() {
                let json = serde_json::to_string(&info).unwrap_or_default();
                *out_identity_json = into_c_string(json);
            }
            WORLDS_OK
        }
        Err(e) => {
            set_last_error(e.to_string());
            WORLDS_ERR_SESSION
        }
    }
}

/// Executes a deterministic `.lpworld` procedural recipe JSON and writes summary JSON.
#[no_mangle]
pub unsafe extern "C" fn worlds_generate_procedural_world_json(
    recipe_json: *const c_char,
    out_summary_json: *mut *mut c_char,
) -> i32 {
    clear_last_error();
    if out_summary_json.is_null() {
        set_last_error("null out_summary_json");
        return WORLDS_ERR_NULL_PTR;
    }
    let recipe_json = match cstr_to_str(recipe_json) {
        Ok(s) => s,
        Err(e) => return e,
    };
    match SessionCore::generate_procedural_world(recipe_json) {
        Ok(summary) => {
            let json = serde_json::to_string(&summary).unwrap_or_default();
            *out_summary_json = into_c_string(json);
            WORLDS_OK
        }
        Err(e) => {
            set_last_error(e.to_string());
            WORLDS_ERR_INVALID_ARG
        }
    }
}
