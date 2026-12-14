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

Run the `world-format` verification harness before committing changes to `world-format/` (resolves `java` and `kotlinc` from `PATH`, or honors explicit `JAVA_HOME` / `KOTLINC` overrides):

```sh
bash world-format/verify.sh
```

Or run the self-contained Gradle build and `verifyFormat` task (JDK 21):

```sh
(cd world-format && ./gradlew check)
```

## Release Workflow & Security Guardrails

Releases are managed by `.github/workflows/release.yml`:

- **Triggers**: Pushed semantic version tags (`v*`) publish a GitHub Release; manual `workflow_dispatch` runs perform dry-run archive and checksum verification without publishing.
- **Least-privilege permissions**: Top-level `permissions` is `contents: read`. Write scopes (`contents: write`, `id-token: write`, `attestations: write`) are isolated to the `publish` job.
- **Action pinning**: Pin every GitHub Action in `.github/workflows/` to a full 40-character commit SHA with a version comment (for example, `# v4.4.0`).
- **Injection safety**: Never interpolate `${{ github.ref_name }}`, `${{ github.event.* }}`, or `${{ inputs.* }}` directly inside `run:` shell scripts. Pass dynamic values through step `env:` variables and double-quote them.
- **Unique matrix artifacts**: When adding a new build target to `jobs.build.strategy.matrix.include`, assign a unique `target` identifier so uploaded artifacts (`linkpoint-worlds-${{ matrix.target }}`) never collide across parallel jobs.

## Verifying Published Releases Locally

After downloading one or more release archives (`linkpoint-worlds-<target>-<version>.tar.gz`) and `SHA256SUMS.txt` into the same directory:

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
