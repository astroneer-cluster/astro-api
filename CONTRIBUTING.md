# Contributing to astro-api

This repository owns authentication, per-server authorization, and management request routing. Read the [product requirements](docs/PRD.md), [service specification](docs/SPEC.md), and [OpenAPI reference](docs/openapi.yaml) before changing the API.

## Plan your change

1. Record the scope and acceptance criteria in the relevant specification, then open or update an issue in the [astro-api issue tracker](https://github.com/astroneer-cluster/astro-api/issues). Include the affected route, expected and observed behavior, and sanitized reproduction steps for bug reports.
2. Link the specification and verification plan in the issue. For changes that affect the checker, router, or CLI, coordinate with the [orchestrator](https://github.com/astroneer-cluster/orchestrator/issues) and update the [integrated specification](https://github.com/astroneer-cluster/astroneeer-cluster/blob/main/docs/SPEC.md) and affected service contracts before implementation.
3. Branch from the current `main`. Keep each change focused and separate structural cleanup from behavior changes. Follow the [delivery and project workflow](AGENTS.md#delivery-workflow).

## Verify locally

Run these commands from the repository root with the Rust toolchain and its rustfmt and Clippy components installed.

```sh
cargo fmt --check
cargo test --locked
cargo clippy --all-targets --locked -- -D warnings
```

For authentication, permission, or routing changes, start with a failing test. Cover missing credentials, denied permissions, cross-server access, authorized forwarding, and upstream failures as applicable. Test with synthetic tokens and local upstream fixtures. Keep credentials, private keys, and game saves out of commits, issue reports, and logs. Update the OpenAPI document when the HTTP contract changes.

## Open a pull request

Target `main` and link the issue and specification. Include the affected routes or permissions, verification commands and results, and any dependent changes. Request review from someone other than the author. Resolve blocking feedback and confirm the required checks before merging.

Contributions to this repository are licensed under the [MIT License](LICENSE).
