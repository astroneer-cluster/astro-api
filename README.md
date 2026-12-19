# astro-api

A Rust API for managing Astroneer dedicated servers from one place. It is designed to authenticate administrative requests, check per-server permissions, and forward game status and commands to `astro-checker` and server start and stop requests to `astro-router`.

The current version provides a buildable CLI scaffold that prints help. The [SPEC](docs/SPEC.md) describes the planned HTTP server and authentication scope.

## Swagger API reference

The [OpenAPI 3.1 document](docs/openapi.yaml) describes the planned public routes and marks details that remain open. To render it locally, start Swagger Editor 5.

```sh
docker run --rm -p 127.0.0.1:8080:80 docker.swagger.io/swaggerapi/swagger-editor:next-v5
```

Open `http://127.0.0.1:8080/` and import `docs/openapi.yaml` or paste its contents into the editor. This preview uses an example HTTPS address. See the [Swagger Editor Docker guide](https://swagger.io/docs/open-source-tools/swagger-editor/#docker).

## Local checks

```sh
cargo run --locked -- --help
cargo test --locked
```

Use the Docker image to check the same entry point in a container.

```sh
docker build -t astro-api:local .
docker run --rm astro-api:local --help
```

## Planned request flow

| Example request | Internal destination |
| --- | --- |
| `GET /api/{server}/status` | The selected server's `astro-checker` |
| `POST /api/{server}/actions` | The selected server's `astro-checker` game command API |
| `POST /api/{server}/start` · `POST /api/{server}/stop` | The `astro-router` server control API |

## Development documentation

- [PRD](docs/PRD.md)
- [SPEC](docs/SPEC.md)
- [Development guidelines](AGENTS.md)
