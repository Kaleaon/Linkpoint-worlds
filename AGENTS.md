# AGENTS.md

Instructions and verification commands for human contributors and coding agents working in `Kaleaon/Linkpoint-worlds`.

## Guardrail policy

- Every local check runs in strict mode and must exit with code `0` before committing or opening a pull request.
- Bypassing hooks (for example, `git commit --no-verify` or `SKIP=...`), masking non-zero exit codes, or disabling lint rules to make checks pass is **strictly forbidden**.
- Keep all external hook revisions in `.pre-commit-config.yaml` pinned to immutable release tags or commit SHAs.

## One-time local setup

Install `pre-commit` (if not already installed) and enable the Git hook:

```sh
pip install pre-commit
pre-commit install
```

Validate the hook configuration:

```sh
pre-commit validate-config
```

## Required verification before every commit or PR

Run all `pre-commit` hooks across the entire repository:

```sh
pre-commit run --all-files
```

This runs:

- Whitespace, final newline, LF line ending, merge-conflict marker, large-file, YAML, TOML, and JSON checks (`pre-commit-hooks`, including `check-json`)
- Secret scanning (`gitleaks`)
- Markdown style linting (`markdownlint-cli2` using `.markdownlint.json`)
- Shell script linting (`shellcheck` via `shellcheck-py` across all `*.sh` files)
- Kotlin formatting checks (`pretty-format-kotlin` in check-only mode via `ktlint`, honoring `.editorconfig` across all `*.kt` and `*.kts` files)
- Node.js syntax checks (`node --check` across all tracked `*.mjs` and `*.js` files, including `marketplace-hub/` and `web/invite-client/`)
- Rust formatting (`cargo fmt --all -- --check` using `rustfmt.toml`) when any `Cargo.toml` exists
- Rust linting (`cargo clippy --workspace --all-targets -- -D warnings` using `clippy.toml`) when any `Cargo.toml` exists

## Rust workspace verification

Once a `Cargo.toml` workspace or crate is present, verify formatting, strict lints, compilation, and tests directly with:

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo check --workspace --all-targets
cargo test --workspace
cargo build -p linkpoint-gdext
```

For `worlds-core` gossip integration tests (`worlds-core/tests/integration_mesh.rs`), the default gossip topic join timeout is `20` seconds and can be overridden on slow CI runners with `WORLDS_CORE_GOSSIP_JOIN_TIMEOUT_SECS` (positive integer seconds, for example `WORLDS_CORE_GOSSIP_JOIN_TIMEOUT_SECS=30 cargo test -p worlds-core --test integration_mesh`).

## Module verification harnesses

Run the verification script for every touched module before committing or opening a pull request:

```sh
# Track A Kotlin modules (resolve java and kotlinc from PATH, or honor explicit JAVA_HOME / KOTLINC overrides)
bash world-format/verify.sh
bash world-host/verify.sh
bash world-directory/verify.sh
bash explorer/verify.sh

# Track B Rust crates (worlds-core/verify.sh resolves cargo from PATH, running cargo fmt -- --check and cargo test --locked)
bash worlds-core/verify.sh
bash worlds-identity/verify.sh

# Node.js marketplace hub (zero external dependencies)
bash marketplace-hub/verify.sh
```

Or run the root Gradle build and verification tasks (`verifyFormat`, `verifyHost`, `verifyDirectory`, `verifyExplorer`) with JDK 21:

```sh
./gradlew check
./gradlew :world-format:check
./gradlew :world-host:check
./gradlew :world-directory:check
./gradlew :explorer:check
```

For `marketplace-hub/`, you can also run the Node.js test suite directly:

```sh
(cd marketplace-hub && npm test)
(cd marketplace-hub && node --test test/*.test.mjs)
```

## UniFFI Kotlin and Android ARM64 verification

Matches the `uniffi-kotlin-and-android` job in `.github/workflows/ci.yml`.

### 1. Generate and compile UniFFI Kotlin bindings

Requires `kotlinc` on `PATH` and a JNA JAR (`net.java.dev.jna:jna`, version `5.12.0` or newer; CI pins `5.16.0`):

```bash
set -euo pipefail

cargo build -p worlds-core --features "bindgen-cli c-abi"
cc -std=c11 -Wall -Wextra -Werror -fsyntax-only -x c worlds-core/include/worlds_core.h
cargo run -p worlds-core --features bindgen-cli --bin uniffi-bindgen -- \
  generate --library target/debug/libworlds_core.so \
  --language kotlin --out-dir target/uniffi-kotlin

JNA_VERSION="5.16.0"
JNA_JAR="${HOME}/.cache/linkpoint-uniffi-kotlin/jna-${JNA_VERSION}.jar"
mkdir -p "$(dirname "${JNA_JAR}")"
if [[ ! -f "${JNA_JAR}" ]]; then
  curl -fsSL \
    "https://repo1.maven.org/maven2/net/java/dev/jna/jna/${JNA_VERSION}/jna-${JNA_VERSION}.jar" \
    -o "${JNA_JAR}"
fi

kotlinc \
  -cp "${JNA_JAR}" \
  -d target/uniffi-kotlin/worlds_core.jar \
  target/uniffi-kotlin/uniffi/worlds_core/worlds_core.kt
test -s target/uniffi-kotlin/worlds_core.jar
```

### 2. Cross-compile Android ARM64 shared library

Requires the `aarch64-linux-android` Rust target (`rustup target add aarch64-linux-android`) and Android NDK (`ANDROID_NDK_LATEST_HOME` or `ANDROID_NDK_HOME`):

```bash
set -euo pipefail

NDK_HOME="${ANDROID_NDK_LATEST_HOME:-${ANDROID_NDK_HOME:-}}"
test -d "${NDK_HOME}"
NDK_TOOLCHAIN="${NDK_HOME}/toolchains/llvm/prebuilt/linux-x86_64/bin"
test -x "${NDK_TOOLCHAIN}/aarch64-linux-android24-clang"
test -x "${NDK_TOOLCHAIN}/llvm-ar"

export CC_aarch64_linux_android="${NDK_TOOLCHAIN}/aarch64-linux-android24-clang"
export AR_aarch64_linux_android="${NDK_TOOLCHAIN}/llvm-ar"
export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="${NDK_TOOLCHAIN}/aarch64-linux-android24-clang"

cargo build -p worlds-core --features uniffi --target aarch64-linux-android
test -s target/aarch64-linux-android/debug/libworlds_core.so
```

## CI Parity Checks

The repository CI workflow lives in `.github/workflows/ci.yml` and runs on every pull request targeting `main` and every push to `main`. Before pushing changes, run the matching local checks below.

### 1. Workflow YAML Validation (always run when editing `.github/workflows/`)

Matches the `repo-checks` job in `.github/workflows/ci.yml` (requires Python 3 with `PyYAML`):

```bash
python3 - <<'PY'
import glob
import sys
import yaml

files = sorted(
    glob.glob(".github/workflows/*.yml")
    + glob.glob(".github/workflows/*.yaml")
)
if not files:
    sys.exit("No workflow files found under .github/workflows/")

for path in files:
    with open(path, "r", encoding="utf-8") as fh:
        doc = yaml.safe_load(fh)
    if not isinstance(doc, dict):
        sys.exit(f"{path}: expected a YAML mapping at document root")
    if True not in doc and "on" not in doc:
        sys.exit(f"{path}: missing required top-level 'on' trigger")
    jobs = doc.get("jobs")
    if not isinstance(jobs, dict) or not jobs:
        sys.exit(f"{path}: missing or empty top-level 'jobs' mapping")
    print(f"OK: {path}")
PY
```

### 2. Rust Cargo Checks (run whenever `Cargo.toml` exists at the repository root)

Matches the conditional `rust-ci` and `test-cross-platform` jobs in `.github/workflows/ci.yml`:

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo check --workspace --all-targets
cargo test --workspace
cargo build -p linkpoint-gdext
```

## CI Guardrails

- **Required check**: `CI Gate` (`ci-gate`) is the single stable required status check for branch protection. It passes when `repo-checks` succeeds and the conditional Cargo jobs (`rust-ci`, `test-cross-platform`, and `uniffi-kotlin-and-android`) succeed or skip (when `Cargo.toml` is absent).
- **No top-level `paths` filters**: Do not add top-level `paths` or `paths-ignore` filters to `.github/workflows/ci.yml`; skipped workflows stall required branch protection checks.
- **Strict lint enforcement**: Do not ignore non-zero exit codes or weaken `-D warnings` in `cargo clippy`.
- **Least privilege**: Keep top-level workflow `permissions` restricted to `contents: read`.

## Release Workflow & Security Guardrails

Releases are managed by `.github/workflows/release.yml` via three isolated per-package build jobs on `ubuntu-latest`:

- **`worlds-core-linux-x86_64`** (`build-worlds-core`): runs `cargo test --locked` and `cargo build --release --locked` in `worlds-core/`, packaging `bin/worlds-host`, `README.md`, and `release-manifest.json` into `linkpoint-worlds-worlds-core-linux-x86_64-<version>.tar.gz`.
- **`world-format-jvm`** (`build-world-format`): runs `world-format/verify.sh` on JDK 21 + pinned `kotlinc`, compiles `commonMain` and `jvmMain` into a reproducible `lib/world-format-<version>.jar` (excluding `jvmTest`), and packages `lib/world-format-<version>.jar`, `README.md`, and `release-manifest.json` into `linkpoint-worlds-world-format-jvm-<version>.tar.gz`.
- **`crate`** (`build-linkpoint-worlds-crate`): runs `cargo test --locked -p worlds-core --lib` and `cargo package --locked -p worlds-core` at the repository root, packaging `crate/worlds-core-<crate-version>.crate`, `README.md`, and `release-manifest.json` into `linkpoint-worlds-crate-<version>.tar.gz`.

Security and reliability guardrails:

- **Triggers**: Pushed semantic version tags (`v*`) publish a GitHub Release; manual `workflow_dispatch` runs perform dry-run build, test, archive, payload, and checksum verification without publishing.
- **Tag-to-manifest version parity**: The `verify-release-tag` job runs `scripts/verify-release-tag.sh` before any build job starts, validating `RELEASE_TAG` syntax on every run and asserting on `push` tag events that `${RELEASE_TAG#v}` matches `Cargo.toml` (`package.version`, `workspace.package.version`, and all workspace member versions). `build-linkpoint-worlds-crate` also asserts on `push` events that the packaged `.crate` filename matches `linkpoint-worlds-${RELEASE_TAG#v}.crate`. `workflow_dispatch` dry-runs validate tag syntax and skip Cargo version parity.
- **Least-privilege permissions**: Top-level `permissions` and every build job keep `contents: read`. Write scopes (`contents: write`, `id-token: write`, `attestations: write`) are isolated to the `publish` job.
- **Action pinning**: Pin every GitHub Action in `.github/workflows/` to a full 40-character commit SHA with a version comment (for example, `# v4.4.0`).
- **Injection safety**: Never interpolate `${{ github.ref_name }}`, `${{ github.event.* }}`, or `${{ inputs.* }}` directly inside `run:` shell scripts. Pass dynamic values through step `env:` variables and double-quote them.
- **Unique job artifacts**: Each build job uploads a unique artifact name (`linkpoint-worlds-worlds-core-linux-x86_64`, `linkpoint-worlds-world-format-jvm`, `linkpoint-worlds-crate`) so parallel uploads never collide.
- **Fail-closed payload verification**: Each build job and the `publish` job extract every archive and verify that `release-manifest.json` lists non-empty `artifacts` entries whose files exist, are non-empty, and match their recorded SHA-256 digests.

### Local Build & Packaging Verification

Verify tag-to-manifest version parity and each release target locally before tagging:

```sh
# 0. Verify release tag syntax and Cargo manifest version parity
bash scripts/verify-release-tag.sh v<version>

# 1. worlds-core Linux x86_64 binary
(cd worlds-core && cargo test --locked && cargo build --release --locked)
./target/release/worlds-host

# 2. world-format JVM library (set JAVA_HOME to JDK 21 and KOTLINC to kotlinc 2.4.21)
JAVA_HOME="$JAVA_HOME" KOTLINC="$KOTLINC" bash world-format/verify.sh
"$KOTLINC" $(find world-format/src/commonMain world-format/src/jvmMain -name '*.kt' | LC_ALL=C sort) -d /tmp/world-format-classes
jar --create --file /tmp/world-format.jar --date "$(date -u -d "@$(git log -1 --format=%ct)" +%Y-%m-%dT%H:%M:%SZ)" -C /tmp/world-format-classes .
jar tf /tmp/world-format.jar | grep '^app/linkpoint/worlds/format/.*\.class$'

# 3. worlds-core Rust crate
cargo test --locked -p worlds-core --lib
cargo package --locked -p worlds-core --list
cargo package --locked -p worlds-core
```

## Verifying Published Releases Locally

After downloading one or more release archives (`linkpoint-worlds-worlds-core-linux-x86_64-<version>.tar.gz`, `linkpoint-worlds-world-format-jvm-<version>.tar.gz`, or `linkpoint-worlds-crate-<version>.tar.gz`) and `SHA256SUMS.txt` into the same directory:

### 1. Verify SHA-256 Checksums

On Linux:

```sh
sha256sum -c SHA256SUMS.txt
```

To check only the archive(s) you downloaded:

```sh
sha256sum --ignore-missing -c SHA256SUMS.txt
```

On macOS:

```sh
shasum -a 256 -c SHA256SUMS.txt
```

### 2. Verify SLSA Build Provenance

Confirm that each archive was built by this repository's GitHub Actions workflow using the GitHub CLI (`gh`):

```sh
gh attestation verify linkpoint-worlds-<target>-<version>.tar.gz --repo Kaleaon/Linkpoint-worlds
```
