# astro-api SPEC

## 배포와 경로

`astro-api` Pod는 `astro-router` 네임스페이스에 배치합니다. 사용자 요청은 HTTPS 인그레스를 거쳐 도달하고, 업스트림은 등록된 `server_id`별 내부 Service로 결정합니다.

| 외부 요청 | 내부 대상 | 권한 |
| --- | --- | --- |
| `GET /api/{server}/status` · `/players` · `/saves` | 해당 `astro-checker`의 읽기 API | 서버 조회 |
| `POST /api/{server}/start` · `/stop` | `astro-router control`의 서버 수명주기 API | 서버 조작 |
| `POST /api/{server}/actions` | 해당 `astro-checker`의 게임 명령 API | 서버 조작 |
| `GET /api/{server}/operations/{id}` | 요청 소유 서비스의 작업 조회 | 서버 조회 및 작업 범위 확인 |

체커 작업과 수명주기 작업의 ID를 전달할 때 소유 서비스를 함께 식별할 수 있도록 공개 작업 참조 형식을 정의합니다. `Idempotency-Key`를 처리하거나 전달할 때 사용자, 서버, 요청 종류의 범위를 보존합니다. 요청 헤더의 임의 사용자·역할 주장으로 권한을 결정하지 않습니다. 브라우저 쿠키 인증을 사용하는 변경 요청에는 CSRF 검증을 적용합니다.

미인증 `401`, 접근 거부 `403`, 등록되지 않은 서버나 작업 `404`, 업스트림 장애 `503`을 구분합니다. 대상 서버 ID, 허용 HTTP 메서드, 경로를 검증합니다. 업스트림 URL이나 Compose 경로를 요청 인자로 받지 않습니다. 내부 체커 호출의 신원과 권한도 검증하도록 구현합니다.

## 소스 경계와 검증

계획된 `domain`은 서버별 권한과 요청 대상을 정의하고, `application`이 인증 결과에서 업스트림 작업을 선택합니다. `adapters`의 Axum, 인증 연동과 내부 HTTP가 이를 연결합니다. 현재 크레이트는 CLI 진입점만 제공합니다. 통합 테스트에서는 모의 체커와 라우터로 서버 간 격리, 인증 실패, 경로 전달, 업스트림 시간 초과를 확인합니다.
