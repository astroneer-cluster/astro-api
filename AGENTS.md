# astro-api 개발 지침

Git 원격은 `git@github.com:astroneer-cluster/astro-api.git`입니다. 이 크레이트의 이슈, 커밋, 푸시는 이 레포에서 관리합니다.

서비스 요구사항은 `docs/PRD.md`, 계약은 `docs/SPEC.md`에 있습니다. 상위 워크스페이스가 있으면 상위 `AGENTS.md`와 `../astroneeer-cluster/docs/SPEC.md`도 참고합니다.

루트로부터 인증·인가 또는 서버별 API 라우팅 작업을 배정받으면 이 폴더의 소스, 테스트, 문서를 수정합니다. 체커나 라우터에 필요한 새 경로와 권한 요청은 루트에 전달합니다. 회신에는 변경 파일, API 계약과 권한 영향, 검증 결과를 포함합니다.

- TDD는 인증 실패, 서버별 인가, 허용된 경로 전달, 내부 서비스 실패부터 검증합니다. 체커와 라우터 어댑터를 테스트에서 대체할 수 있는 포트를 둡니다.
- Tidy First로 경로 등록과 권한 코드의 구조 개선을 정책 변경과 분리합니다.
- DDD의 핵심 용어는 호출자, 서버 ID, 권한, 작업 요청입니다. Clean Architecture에 따라 권한 판단과 경로 선택은 Axum 처리기나 외부 인증 서버에 종속시키지 않습니다.
- Clean Code를 적용해 등록 서버와 허용된 API 경로를 코드에서 명확히 표현합니다. 사용자 제공 URL이나 임의 업스트림으로 요청을 전달하지 않습니다.
- 기존 사용자 인증 체계와 연결하고 출력·로그에 세션 또는 토큰을 남기지 않습니다. 라우터 제어와 체커 관리 접근을 서로 다른 권한으로 다룹니다.
- `cargo fmt --check`, `cargo test --locked`, `cargo clippy --all-targets --locked -- -D warnings`를 실행합니다.
