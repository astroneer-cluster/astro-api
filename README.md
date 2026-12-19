# astro-api

아스트로니어 전용 서버를 한 곳에서 관리하기 위한 Rust API입니다. 운영 요청을 인증하고 서버별 권한을 확인한 뒤, 게임 상태와 명령은 `astro-checker`로, 서버의 시작과 정지는 `astro-router`로 전달하는 것이 목표입니다.

현재 버전은 빌드 가능한 CLI 초기 구조입니다. 실행하면 도움말을 출력합니다. HTTP 서버와 인증 기능의 구현 범위는 [SPEC](docs/SPEC.md)에 정리되어 있습니다.

## 로컬 확인

```sh
cargo run --locked -- --help
cargo test --locked
```

Docker 환경에서는 이미지로 같은 진입점을 확인할 수 있습니다.

```sh
docker build -t astro-api:local .
docker run --rm astro-api:local --help
```

## 예정된 요청 흐름

| 요청 예시 | 내부 대상 |
| --- | --- |
| `GET /api/{server}/status` | 해당 서버의 `astro-checker` |
| `POST /api/{server}/actions` | 해당 서버의 `astro-checker` 게임 명령 API |
| `POST /api/{server}/start` · `POST /api/{server}/stop` | `astro-router` 서버 제어 API |

## 개발 문서

- [PRD](docs/PRD.md)
- [SPEC](docs/SPEC.md)
- [개발 지침](AGENTS.md)
