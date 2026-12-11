# AGENTS.md

Instructions and verification commands for contributors and coding agents working in `Kaleaon/Linkpoint-worlds`.

## Repository Checks

Run the `world-format` verification harness before committing changes to `world-format/`:

```sh
bash world-format/verify.sh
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
