# astro-api

A Rust API for managing Astroneer dedicated servers from one place. It is designed to authenticate administrative requests, check per-server permissions, and forward game status and commands to `astro-checker` and server start and stop requests to `astro-router`.

The first release serves authenticated per-server status. Start the API on a private listener behind the HTTPS ingress and supply the registry, checker mTLS identity and operator token files described in the [SPEC](docs/SPEC.md#initial-status-service).

```sh
astro-api serve --config /etc/astro-api/config.json
```

## Swagger API reference

The [OpenAPI 3.1 document](docs/openapi.yaml) describes the status route and marks details that remain open on planned management routes. To render it locally, start Swagger Editor 5.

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
| `GET /api/{server}/status` | The selected server's `astro-checker` | Implemented |
| `POST /api/{server}/actions` | The selected server's `astro-checker` game command API | Planned |
| `POST /api/{server}/start` · `POST /api/{server}/stop` | The `astro-router` server control API | Planned |

## Development documentation

- [PRD](docs/PRD.md)
- [SPEC](docs/SPEC.md)
- [Development guidelines](AGENTS.md)
