# AGENTS.md

Instructions for automated coding agents and contributors working in `Linkpoint-worlds`.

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

Matches the conditional `rust-ci` job in `.github/workflows/ci.yml`:

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo check --workspace --all-targets
cargo test --workspace
```

## CI Guardrails

- **Required check**: `CI Gate` (`ci-gate`) is the single stable required status check for branch protection. It passes when `repo-checks` succeeds and `rust-ci` succeeds or skips (when `Cargo.toml` is absent).
- **No top-level `paths` filters**: Do not add top-level `paths` or `paths-ignore` filters to `.github/workflows/ci.yml`; skipped workflows stall required branch protection checks.
- **Strict lint enforcement**: Do not ignore non-zero exit codes or weaken `-D warnings` in `cargo clippy`.
- **Least privilege**: Keep top-level workflow `permissions` restricted to `contents: read`.
