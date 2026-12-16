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

Matches the conditional Rust CI jobs (`lint`, `test-cross-platform`, and `uniffi-kotlin-and-android`) in `.github/workflows/ci.yml`:

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo check --workspace --all-targets
cargo test --workspace
```

## CI Guardrails

- **Required check**: `CI Gate` (`ci-gate`) is the single stable required status check for branch protection. It passes when `repo-checks` succeeds and the conditional Rust jobs (`lint`, `test-cross-platform`, and `uniffi-kotlin-and-android`) succeed or skip (when `Cargo.toml` is absent).
- **No top-level `paths` filters**: Do not add top-level `paths` or `paths-ignore` filters to `.github/workflows/ci.yml`; skipped workflows stall required branch protection checks.
- **Strict lint enforcement**: Do not ignore non-zero exit codes or weaken `-D warnings` in `cargo clippy`.
- **Least privilege**: Keep top-level workflow `permissions` restricted to `contents: read`.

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
