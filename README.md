# astro-api

[![Rust checks](https://github.com/astroneer-cluster/astro-api/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/astroneer-cluster/astro-api/actions/workflows/ci.yml)
[![Image build](https://github.com/astroneer-cluster/astro-api/actions/workflows/image.yml/badge.svg?branch=main)](https://github.com/astroneer-cluster/astro-api/actions/workflows/image.yml)
[![Release](https://img.shields.io/github/v/release/astroneer-cluster/astro-api)](https://github.com/astroneer-cluster/astro-api/releases)
[![Docker image](https://img.shields.io/badge/GHCR-astro--api-2496ED?logo=docker&logoColor=white)](https://github.com/astroneer-cluster/astro-api/pkgs/container/astro-api)
[![Platforms](https://img.shields.io/badge/platforms-linux%2Famd64%20%7C%20linux%2Farm64-555)](https://github.com/astroneer-cluster/astro-api/pkgs/container/astro-api)
[![GitHub issues](https://img.shields.io/github/issues/astroneer-cluster/astro-api)](https://github.com/astroneer-cluster/astro-api/issues)
[![License](https://img.shields.io/github/license/astroneer-cluster/astro-api)](https://github.com/astroneer-cluster/astro-api/blob/main/LICENSE)
[![Sponsor](https://img.shields.io/badge/Sponsor-%E2%9D%A4-ea4aaa?logo=githubsponsors)](https://github.com/sponsors/smallmiro)

A Rust API for managing Astroneer dedicated servers from one place. It authenticates administrative requests, checks per-server permissions, and forwards game status and commands to `astro-checker` and server start and stop requests to `astro-router`. It can also provision new servers when that option is enabled.

The API serves authenticated per-server status, player and save reads, game actions, and start and stop requests. Run it on a private listener behind the HTTPS ingress. Configure the registry, checker mTLS identity and token files as described in the [SPEC](docs/SPEC.md#configuration-and-status). To enable lifecycle requests, add the [router control endpoint and its dedicated credentials](docs/SPEC.md#lifecycle-gateway).

```sh
astro-api serve --config /etc/astro-api/config.json
```

Use `GET /api/me` with a single `Authorization: Bearer <token>` header over the HTTPS ingress to verify the credential and see the caller's configured grants. The call works while games are stopped. The `servers` map shows grants and can include preassigned IDs. Use the per-server routes for current registration and readiness. Operators provision and rotate the tokens using the deployment configuration. [Caller discovery contract](docs/SPEC.md#authenticated-caller-discovery)

## Swagger API reference

The [OpenAPI 3.1 document](docs/openapi.yaml) describes every management route. To render it locally, start Swagger Editor 5.

```sh
docker run --rm -p 127.0.0.1:8080:80 docker.swagger.io/swaggerapi/swagger-editor:next-v5
```

Open `http://127.0.0.1:8080/` and import `docs/openapi.yaml` or paste its contents into the editor. This preview uses an example HTTPS address. See the [Swagger Editor Docker guide](https://swagger.io/docs/open-source-tools/swagger-editor/#docker).

## Local checks

```sh
cargo run --locked -- --help
cargo fmt --check
cargo test --locked
cargo clippy --all-targets --locked -- -D warnings
```

Use the Docker image to check the same entry point in a container.

```sh
docker build -t astro-api:local .
docker run --rm astro-api:local --help
```

## Request flow

| Example request | Internal destination | Availability |
| --- | --- | --- |
| `GET /api/me` | Local `astro-api` caller configuration | Implemented |
| `GET /api/{server}/status` | The selected server's `astro-checker` | Implemented |
| `GET /api/{server}/players` · `GET /api/{server}/saves` | The selected server's `astro-checker` | Implemented |
| `POST /api/{server}/actions` | The selected server's `astro-checker` game command API | Implemented |
| `GET /api/{server}/operations/{id}` | The checker, the router or the registration, selected by the prefix of the ID | Implemented |
| `POST /api/{server}/start` · `POST /api/{server}/stop` | The `astro-router` server control API | Implemented when router control is configured |
| `GET /api/{server}/ip-acl` · `POST /api/{server}/ip-acl/entries` · `DELETE /api/{server}/ip-acl/entries/{entry_id}` · `PUT /api/{server}/ip-acl/mode` | [Static UDP source policy](docs/SPEC.md#static-udp-source-policy) in router control | Requires `operate` and compatible router control. Legacy and rewritten paths report unsupported. |
| `POST /api/servers` | `AstroneerServer` registration and the provisioning worker | Implemented. Optional and off in shipped deployments |

## Development documentation

- [PRD](docs/PRD.md)
- [SPEC](docs/SPEC.md)
- [Development guidelines](AGENTS.md)

## Contributing and license

See [Contributing](CONTRIBUTING.md) for development and review steps. This project uses the [MIT License](LICENSE).
