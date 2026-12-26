#!/usr/bin/env bash
# Verify release tag syntax and Cargo manifest version parity.
# Usage:
#   bash scripts/verify-release-tag.sh v<version>
#   EVENT_NAME=push REF_NAME=v<version> bash scripts/verify-release-tag.sh
#   EVENT_NAME=workflow_dispatch INPUT_RELEASE_TAG=v0.0.0-dry-run bash scripts/verify-release-tag.sh
set -euo pipefail

if [ "$#" -gt 1 ]; then
  echo "Usage: $0 [release-tag]" >&2
  exit 1
fi

EVENT_NAME="${EVENT_NAME:-}"

if [ "$#" -eq 1 ]; then
  RELEASE_TAG="$1"
elif [ "$EVENT_NAME" = "push" ]; then
  RELEASE_TAG="${REF_NAME:-}"
elif [ "$EVENT_NAME" = "workflow_dispatch" ]; then
  RELEASE_TAG="${INPUT_RELEASE_TAG:-v0.0.0-dry-run}"
elif [ -n "${RELEASE_TAG:-}" ]; then
  RELEASE_TAG="${RELEASE_TAG}"
else
  echo "Usage: $0 <release-tag>" >&2
  echo "Or set EVENT_NAME with REF_NAME / INPUT_RELEASE_TAG." >&2
  exit 1
fi

if ! [[ "$RELEASE_TAG" =~ ^v[0-9A-Za-z._-]+$ ]] || [[ "$RELEASE_TAG" == *".."* ]]; then
  echo "Invalid release tag: $RELEASE_TAG" >&2
  exit 1
fi

if [ "$EVENT_NAME" = "workflow_dispatch" ]; then
  echo "Dry-run mode (workflow_dispatch): release tag '${RELEASE_TAG}' passed syntax check; skipping Cargo version parity check."
  exit 0
fi

REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
EXPECTED_VERSION="${RELEASE_TAG#v}"

REPO_ROOT="$REPO_ROOT" EXPECTED_VERSION="$EXPECTED_VERSION" RELEASE_TAG="$RELEASE_TAG" python3 - <<'PY'
import glob
import os
import sys
import tomllib
from pathlib import Path

repo_root = Path(os.environ["REPO_ROOT"]).resolve()
expected_version = os.environ["EXPECTED_VERSION"]
release_tag = os.environ["RELEASE_TAG"]

root_manifest = repo_root / "Cargo.toml"
if not root_manifest.is_file():
    sys.exit(f"Missing root Cargo.toml at {root_manifest}")

with root_manifest.open("rb") as fh:
    root_doc = tomllib.load(fh)

errors = []
checked = []

root_package = root_doc.get("package")
if not isinstance(root_package, dict) or not isinstance(root_package.get("version"), str):
    errors.append("Cargo.toml: missing string [package].version")
else:
    actual = root_package["version"]
    checked.append(("Cargo.toml [package].version", actual))
    if actual != expected_version:
        errors.append(
            f"Cargo.toml [package].version is '{actual}', expected '{expected_version}' (from tag '{release_tag}')"
        )

workspace = root_doc.get("workspace")
if not isinstance(workspace, dict):
    errors.append("Cargo.toml: missing [workspace] table")
    workspace_version = None
    members = []
else:
    workspace_package = workspace.get("package")
    if not isinstance(workspace_package, dict) or not isinstance(workspace_package.get("version"), str):
        errors.append("Cargo.toml: missing string [workspace.package].version")
        workspace_version = None
    else:
        workspace_version = workspace_package["version"]
        checked.append(("Cargo.toml [workspace.package].version", workspace_version))
        if workspace_version != expected_version:
            errors.append(
                f"Cargo.toml [workspace.package].version is '{workspace_version}', expected '{expected_version}' (from tag '{release_tag}')"
            )
    members = workspace.get("members", [])
    if not isinstance(members, list) or not members:
        errors.append("Cargo.toml: missing or empty [workspace].members")
        members = []

seen_manifests = {root_manifest}
for member_pattern in members:
    if not isinstance(member_pattern, str) or not member_pattern:
        errors.append(f"Cargo.toml: invalid workspace member entry: {member_pattern!r}")
        continue

    matched_dirs = sorted(glob.glob(str(repo_root / member_pattern)))
    if not matched_dirs:
        errors.append(f"Cargo.toml: workspace member '{member_pattern}' matched no paths")
        continue

    for match in matched_dirs:
        member_manifest = (Path(match) / "Cargo.toml").resolve()
        if member_manifest in seen_manifests:
            continue
        seen_manifests.add(member_manifest)

        rel_manifest = member_manifest.relative_to(repo_root).as_posix()
        if not member_manifest.is_file():
            errors.append(f"{rel_manifest}: workspace member manifest not found")
            continue

        with member_manifest.open("rb") as fh:
            member_doc = tomllib.load(fh)

        pkg = member_doc.get("package")
        if not isinstance(pkg, dict) or "version" not in pkg:
            errors.append(f"{rel_manifest}: missing [package].version")
            continue

        raw_version = pkg["version"]
        if isinstance(raw_version, str):
            resolved_version = raw_version
        elif isinstance(raw_version, dict) and raw_version.get("workspace") is True:
            if workspace_version is None:
                errors.append(
                    f"{rel_manifest}: inherits version.workspace = true, but [workspace.package].version is unavailable"
                )
                continue
            resolved_version = workspace_version
        else:
            errors.append(f"{rel_manifest}: unsupported [package].version value: {raw_version!r}")
            continue

        checked.append((rel_manifest, resolved_version))
        if resolved_version != expected_version:
            errors.append(
                f"{rel_manifest}: [package].version is '{resolved_version}', expected '{expected_version}' (from tag '{release_tag}')"
            )

if errors:
    print(
        f"Release tag '{release_tag}' does not match Cargo manifest versions (expected '{expected_version}'):",
        file=sys.stderr,
    )
    for err in errors:
        print(f"  - {err}", file=sys.stderr)
    sys.exit(1)

print(
    f"Verified release tag '{release_tag}' matches version '{expected_version}' across {len(checked)} Cargo version entries."
)
PY
