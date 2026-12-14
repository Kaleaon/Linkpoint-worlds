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

- Whitespace, final newline, LF line ending, merge-conflict marker, large-file, YAML, and TOML checks (`pre-commit-hooks`)
- Secret scanning (`gitleaks`)
- Markdown style linting (`markdownlint-cli2` using `.markdownlint.json`)
- Rust formatting (`cargo fmt --all -- --check` using `rustfmt.toml`) when any `Cargo.toml` exists
- Rust linting (`cargo clippy --workspace --all-targets -- -D warnings` using `clippy.toml`) when any `Cargo.toml` exists

## Rust workspace verification

Once a `Cargo.toml` workspace or crate is present, verify formatting, strict lints, and tests directly with:

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

## Kotlin `world-format` verification

Run the `world-format` verification harness before committing changes to `world-format/`:

```sh
bash world-format/verify.sh
```

## Release Workflow & Security Guardrails

Releases are managed by `.github/workflows/release.yml` via three isolated per-package build jobs on `ubuntu-latest`:

- **`worlds-core-linux-x86_64`** (`build-worlds-core`): runs `cargo test --locked` and `cargo build --release --locked` in `worlds-core/`, packaging `bin/worlds-host`, `README.md`, and `release-manifest.json` into `linkpoint-worlds-worlds-core-linux-x86_64-<version>.tar.gz`.
- **`world-format-jvm`** (`build-world-format`): runs `world-format/verify.sh` on JDK 21 + pinned `kotlinc`, compiles `commonMain` and `jvmMain` into a reproducible `lib/world-format-<version>.jar` (excluding `jvmTest`), and packages `lib/world-format-<version>.jar`, `README.md`, and `release-manifest.json` into `linkpoint-worlds-world-format-jvm-<version>.tar.gz`.
- **`crate`** (`build-linkpoint-worlds-crate`): runs `cargo test --locked -p linkpoint-worlds` and `cargo package --locked -p linkpoint-worlds` at the repository root, packaging `crate/linkpoint-worlds-<crate-version>.crate`, `README.md`, and `release-manifest.json` into `linkpoint-worlds-crate-<version>.tar.gz`.

Security and reliability guardrails:

- **Triggers**: Pushed semantic version tags (`v*`) publish a GitHub Release; manual `workflow_dispatch` runs perform dry-run build, test, archive, payload, and checksum verification without publishing.
- **Least-privilege permissions**: Top-level `permissions` and every build job keep `contents: read`. Write scopes (`contents: write`, `id-token: write`, `attestations: write`) are isolated to the `publish` job.
- **Action pinning**: Pin every GitHub Action in `.github/workflows/` to a full 40-character commit SHA with a version comment (for example, `# v4.4.0`).
- **Injection safety**: Never interpolate `${{ github.ref_name }}`, `${{ github.event.* }}`, or `${{ inputs.* }}` directly inside `run:` shell scripts. Pass dynamic values through step `env:` variables and double-quote them.
- **Unique job artifacts**: Each build job uploads a unique artifact name (`linkpoint-worlds-worlds-core-linux-x86_64`, `linkpoint-worlds-world-format-jvm`, `linkpoint-worlds-crate`) so parallel uploads never collide.
- **Fail-closed payload verification**: Each build job and the `publish` job extract every archive and verify that `release-manifest.json` lists non-empty `artifacts` entries whose files exist, are non-empty, and match their recorded SHA-256 digests.

### Local Build & Packaging Verification

Verify each release target locally before tagging:

```sh
# 1. worlds-core Linux x86_64 binary
(cd worlds-core && cargo test --locked && cargo build --release --locked)
./target/release/worlds-host

# 2. world-format JVM library (set JAVA_HOME to JDK 21 and KOTLINC to kotlinc 2.4.21)
JAVA_HOME="$JAVA_HOME" KOTLINC="$KOTLINC" bash world-format/verify.sh
"$KOTLINC" $(find world-format/src/commonMain world-format/src/jvmMain -name '*.kt' | LC_ALL=C sort) -d /tmp/world-format-classes
jar --create --file /tmp/world-format.jar --date "$(date -u -d "@$(git log -1 --format=%ct)" +%Y-%m-%dT%H:%M:%SZ)" -C /tmp/world-format-classes .
jar tf /tmp/world-format.jar | grep '^app/linkpoint/worlds/format/.*\.class$'

# 3. linkpoint-worlds Rust crate
cargo test --locked -p linkpoint-worlds
cargo package --locked -p linkpoint-worlds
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
