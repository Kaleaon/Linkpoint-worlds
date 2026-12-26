/*
 * worlds_core.h — Canonical C ABI header for Linkpoint Worlds (`worlds-core`)
 *
 * Matches `worlds-core/src/c_abi.rs` and `docs/SUBSYSTEM-SPECS.md` §1.2.
 * All hot-path structs use fixed-size POD layouts for zero-allocation 60-120 Hz
 * Filament render loops. Error codes: 0 = OK, negative = error (inspect via
 * `worlds_last_error()`).
 */

#ifndef WORLDS_CORE_H
#define WORLDS_CORE_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

#define WORLDS_OK 0
#define WORLDS_ERR_NULL_PTR (-1)
#define WORLDS_ERR_INVALID_ARG (-2)
#define WORLDS_ERR_SESSION (-3)
#define WORLDS_ERR_BUFFER_TOO_SMALL (-4)

#define WORLDS_MANIFOLD_SPHERE 0u
#define WORLDS_MANIFOLD_RING 1u
#define WORLDS_MANIFOLD_FLAT 2u

#define WORLDS_AVATAR_PACKET_LEN 48u

typedef struct WorldsSession WorldsSession;

typedef struct WorldsVec3d {
    double x;
    double y;
    double z;
} WorldsVec3d;

typedef struct WorldsQuatd {
    double x;
    double y;
    double z;
    double w;
} WorldsQuatd;

typedef struct WorldsMoveInput {
    double strafe;
    double forward;
    double yaw_delta;
    double pitch_delta;
    uint8_t jump;
    uint8_t fly;
} WorldsMoveInput;

typedef struct WorldsAvatarRenderPose {
    double world_pos[3];
    float rel_pos[3];
    float rot[4];
    float vel[3];
    double cam_pitch;
    uint32_t tick;
    uint32_t flags;
    uint8_t grounded;
} WorldsAvatarRenderPose;

typedef struct WorldsAvatarPacket48 {
    float pos[3];
    float rot[4];
    float vel[3];
    uint32_t tick;
    uint32_t flags;
} WorldsAvatarPacket48;

typedef struct WorldsSpatialAudio {
    float distance;
    float gain;
    float pan;
    float local_dir[3];
} WorldsSpatialAudio;

/* Error & memory management */
const char *worlds_last_error(void);
uint32_t worlds_compatibility_schema_version(void);
void worlds_string_free(char *ptr);
void worlds_bytes_free(uint8_t *ptr, size_t len);

/* Session lifecycle */
WorldsSession *worlds_session_new(void);
void worlds_session_free(WorldsSession *session);

int32_t worlds_session_open_offline(
    WorldsSession *session,
    const char *state_dir,
    const char *display_name,
    const char *world_name,
    uint32_t manifold_kind,
    uint64_t seed,
    uint32_t gen_version,
    double radius,
    char **out_info_json
);

int32_t worlds_session_host(
    WorldsSession *session,
    const char *state_dir,
    const char *display_name,
    const char *world_name,
    uint32_t manifold_kind,
    uint64_t seed,
    uint32_t gen_version,
    double radius,
    uint32_t max_peers,
    uint8_t local_only,
    char **out_info_json
);

int32_t worlds_session_join(
    WorldsSession *session,
    const char *state_dir,
    const char *display_name,
    const char *ticket,
    uint8_t local_only,
    char **out_info_json
);

int32_t worlds_session_leave(WorldsSession *session);

/* Non-blocking hot-path locomotion, terrain, state & events */
int32_t worlds_session_send_move(
    WorldsSession *session,
    WorldsMoveInput input,
    double dt_seconds,
    WorldsAvatarRenderPose *out_pose
);

int32_t worlds_session_sample_terrain_height(
    const WorldsSession *session,
    double dir_x,
    double dir_y,
    double dir_z,
    double *out_height
);

int32_t worlds_session_poll_local_pose(
    const WorldsSession *session,
    WorldsVec3d camera_origin,
    WorldsAvatarRenderPose *out_pose
);

int32_t worlds_session_poll_state_json(
    const WorldsSession *session,
    WorldsVec3d camera_origin,
    char **out_json
);

int32_t worlds_session_drain_events_json(
    WorldsSession *session,
    uint32_t max_events,
    char **out_json
);

/* 48-byte canonical AvatarPacket codec */
int32_t worlds_packet_encode_48(
    WorldsAvatarPacket48 packet,
    uint8_t *out_buf,
    size_t out_len
);

int32_t worlds_packet_decode_48(
    const uint8_t *in_buf,
    size_t in_len,
    WorldsAvatarPacket48 *out_packet
);

/* CRDT scene edits, ACLs & chat */
int32_t worlds_session_place_object(
    WorldsSession *session,
    const char *asset_hash,
    WorldsVec3d pos,
    float rot[4],
    float scale[3],
    char **out_result_json
);

int32_t worlds_session_remove_object(
    WorldsSession *session,
    const char *node_id,
    char **out_result_json
);

int32_t worlds_session_grant_editor(
    WorldsSession *session,
    const char *peer_id
);

int32_t worlds_session_revoke_editor(
    WorldsSession *session,
    const char *peer_id
);

int32_t worlds_session_issue_capability_token(
    const WorldsSession *session,
    const char *grantee_peer_id,
    uint64_t ttl_seconds,
    char **out_token_json
);

int32_t worlds_session_verify_capability_token(
    const WorldsSession *session,
    const char *token_json,
    uint64_t now_unix_secs,
    uint8_t *out_valid
);

int32_t worlds_session_send_chat(
    WorldsSession *session,
    const char *body,
    char **out_result_json
);

/* Voice & spatial audio */
int32_t worlds_session_set_voice_muted(
    WorldsSession *session,
    uint8_t muted
);

int32_t worlds_session_compute_spatial_audio(
    const WorldsSession *session,
    WorldsVec3d listener_pos,
    WorldsQuatd listener_orientation,
    WorldsVec3d listener_up,
    WorldsVec3d speaker_pos,
    WorldsSpatialAudio *out_audio
);

/* Safety shield & abuse reporting */
int32_t worlds_session_block_peer(
    WorldsSession *session,
    const char *peer_id
);

int32_t worlds_session_unblock_peer(
    WorldsSession *session,
    const char *peer_id
);

int32_t worlds_session_set_safe_mode(
    WorldsSession *session,
    uint8_t enabled
);

int32_t worlds_session_create_abuse_report(
    const WorldsSession *session,
    const char *target_type,
    const char *target_id,
    const char *category,
    const char *notes,
    uint64_t timestamp_ms,
    char **out_report_json
);

/* TPV-isolated identity backup & restore */
int32_t worlds_session_export_identity_backup(
    const WorldsSession *session,
    const char *passphrase,
    char **out_backup_json
);

int32_t worlds_session_import_identity_backup(
    const WorldsSession *session,
    const char *state_dir,
    const char *backup_json,
    const char *passphrase,
    uint8_t overwrite,
    char **out_identity_json
);

/* Deterministic procedural generation */
int32_t worlds_generate_procedural_world_json(
    const char *recipe_json,
    char **out_summary_json
);

#ifdef __cplusplus
}
#endif

#endif /* WORLDS_CORE_H */
