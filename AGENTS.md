# AGENTS.md

Instructions for human contributors and coding agents working in `Linkpoint-worlds`.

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

When modifying `world-format/`, run its verification harness:

```sh
bash world-format/verify.sh
```
