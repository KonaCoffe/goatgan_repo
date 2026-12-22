# Goatgan Repo에 기여하기

한국어 · [English](CONTRIBUTING.en.md)

도와주셔서 고마워요! 버그 제보, 문서 수정, 새 포맷, 아이디어 모두 환영해요.
이슈와 PR은 한국어로도 영어로도 써도 괜찮아요.

## 시작하기 전에

- 작은 수정보다 큰 변경이라면 먼저 이슈를 열어 변경의 모양을 함께 정해요.
- 설계와 계획은 [docs/architecture.md](docs/architecture.md)에 있어요. 의도적으로 Goatgan의 동작을 바꾸는
  변경이라면 그 문서에도 적어 주세요.
- 코딩 에이전트는 [AGENTS.md](AGENTS.md)를 따라요. `CLAUDE.md` 같은 에이전트별 파일은 이 파일을 가리키기만 하니,
  공통 지침은 AGENTS.md에서 고쳐 주세요.
- 보안 문제는 공개 이슈가 아니라 비공개로 알려 주세요([SECURITY.md](SECURITY.md) 참고).

## 개발 환경

최신 안정판 Rust 툴체인이 필요해요.

```bash
cargo run -p goatgan-server --bin goatgan -- --config configs/goatgan.example.yaml
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
```

Windows 전용 코드는 다른 OS에서도 mingw로 확인할 수 있어요.

```bash
cargo clippy -p goatgan-server --target x86_64-pc-windows-gnu -- -D warnings
```

## 기본 규칙

- 의존 방향은 `server → formats → rules`, `server → storage`로 유지해요.
- 새 포맷은 `formats/<name>.yaml` 룰셋과 `goatgan-formats`의 `Format` 구현으로 추가해요.
- DB 변경은 `crates/goatgan-server/migrations/`(SQLite), `migrations/postgres/`, `migrations/mysql/`,
  `migrations/sqlserver/`에 각각 **새** 파일로 추가하고, 기존 파일은 고치지 않아요. `tests/databases.rs`가 네 스키마가
  같은지 확인해요. 스키마를 바꾸기 전에 `GOATGAN_TEST_DATABASES`(쉼표로 나눈 `postgres://`, `mysql://`, `mariadb://`,
  `sqlserver://` URL)를 설정해 실제 서버에서도 돌려 주세요.
- 토큰의 유효 권한은 소유자 역할과 토큰 스코프의 교집합이에요. 이 범위를 넓히지 마세요.
- OS별 코드는 `crates/goatgan-server/src/host/` 아래 `#[cfg]` 뒤에 둬요.
- 화면 문구는 소스에 한국어로 쓰고 `crates/goatgan-server/i18n/`에서 번역해요. 새 문구마다 영어 번역을 넣어 주세요
  (`tests/i18n.rs`가 확인해요).
- 브랜드 이미지는 `docs/brand/make_assets.py`로 만들어요. 만들어진 파일이 아니라 스크립트를 고쳐 주세요.

## 문서

- 공개 문서는 한국어가 기본(`README.md`, `CONTRIBUTING.md`, `SECURITY.md`, `CODE_OF_CONDUCT.md`)이고, 영어판은 같은
  이름에 `.en.md`를 붙여 둬요. 한쪽을 고치면 다른 쪽도 함께 고쳐 주세요.
- `docs/` 아래 설계 문서는 한국어로만 써요.

## 브랜치

- `main`: 안정 릴리스. 릴리스마다 `main`에 `vX.Y.Z` 태그를 붙이고, 이 태그에서만 워크플로
  (`release.yml`, 패키지를 만들어 배포)가 돌아요.
- `develop`: 진행 중인 개발. PR은 여기로 보내요.
- `feature/<name>`: 기능 하나. `develop`에서 만들고 다시 `develop`으로 병합해요.
- `release`: 릴리스 준비. `develop`을 PR로 들여와 버전과 노트를 마무리해요.

릴리스는 `develop` → `release` PR, 이어서 `release` → `main` PR로 병합한 뒤 `main` 커밋에 태그를 붙여요.
`release`에서 고친 것은 `develop`으로도 PR해요. `main`과 `release`는 PR로만 바뀌어요.

## PR

1. 포크한 뒤 `develop`에서 `feature/<name>` 브랜치를 만들고, PR은 `develop`을 대상으로 열어요.
2. 동작이 바뀌면 테스트를 추가하고, `cargo test`와 `cargo clippy`가 깨끗하게 통과하게 해 주세요.
3. 커밋 메시지에는 무엇을 왜 바꿨는지 적어요. 예: `npm: keep dist-tags when merging groups`.
4. PR을 열고 템플릿을 채워 주세요.

기여한 내용은 [MIT 라이선스](LICENSE)로 배포되는 데 동의하는 것으로 봐요.
