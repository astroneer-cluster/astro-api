---
name: astro-api-release
description: Prepare English release notes or publish and resume astro-api releases with the Linux Docker image in GitHub Packages and the matching GitHub Release.
---

# Release astro-api

Use `astroneer-cluster/astro-api` for GitHub commands and `ghcr.io/astroneer-cluster/astro-api` for the container. Follow the branch and issue workflow in [AGENTS.md](../../../AGENTS.md) and the [image publication contract](../../../docs/SPEC.md#image-publication).

- For notes or a dry run, inspect the release state and prepare English notes or a plan without changing GitHub or GHCR.
- For an authorized image-only publication, dispatch [image.yml](../../../.github/workflows/image.yml) on `main`. Verify the resulting `sha-<full commit>` image and report its digest.
- For an authorized release, publish the versioned image and then the matching GitHub Release. Deployment requires a separate request.

## Select the release

Check the working tree and origin, preserve local changes, and fetch main and tags. Select the reviewed `origin/main` commit and verify the Rust and native image checks for that SHA. For a resumed release, verify the previously selected commit is in main history and use its matching tag, even if main has advanced.

Honor an explicit version. Otherwise check for a release or partial release of the selected commit. For a new version, start with the `v`-prefixed version in [Cargo.toml](../../../Cargo.toml) if it exceeds existing releases. The first release uses `v0.1.0`. If main has advanced beyond a release of that version, choose the next SemVer using the operator-facing changes and existing repository versioning.

Check the remote tag, GitHub Release and package state. Compare the peeled commit of an annotated tag, the source revision of both platform images and any published release. Preserve any existing artifact. A permission or network error leaves its existence unresolved. Use the workflow's authenticated GHCR check when anonymous inspection cannot determine package state.

## Build and verify

For a new version, create an annotated tag at the reviewed commit and push only that ref. Identify the [image workflow](../../../.github/workflows/image.yml) push run by the tag and commit. Use `gh run list -R astroneer-cluster/astro-api --workflow image.yml --event push --commit "$sha"`, then watch the matching run with `gh run watch RUN_ID -R astroneer-cluster/astro-api --exit-status`.

When the tag already points to the intended commit, inspect the existing run first. Wait for an active run. For a failed run, check registry state, resolve the failure, and retry the failed jobs when safe. A matching image can proceed directly to publication of missing notes after verification. Stop on a conflicting artifact or unresolved publication outcome.

Confirm successful Rust checks and both native image smoke tests. The image must print `Usage: astro-api [--help]` when run with `--help`. Verify the published image digest and Linux `amd64` and `arm64` manifests with Docker Buildx or the registry API. Compare each platform's `org.opencontainers.image.revision` to the source commit and match the workflow digest. Check anonymous pull access with a clean Docker configuration or the workflow's anonymous pull check, and report the result separately.

## Publish English notes

Inspect the source and merged PRs since the previous release. Write Markdown for an operator audience. Describe relevant bearer authentication, caller grants, checker management, or router lifecycle changes. Explain configuration and upgrade considerations, including private ingress and separate mTLS credentials when applicable. Identify opt-in provisioning and distinguish cluster or mock verification from a live game connection.

Include the version tag, platform list, tagged and digest-pinned pull commands, source commit and workflow links, verified checks, and known limitations. Keep credentials and deployment secrets out of the notes. Create the GitHub Release with `gh release create "$tag" -R astroneer-cluster/astro-api --verify-tag --title "astro-api $tag" --notes-file "$notes"`. Use `--prerelease` for a prerelease. Preserve existing authored notes on resume. Verify the release URL and published body, then record the link, image digest, workflow and any remaining checks in the tracking issue.
