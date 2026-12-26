# 릴리스

[← README](../README.md)

PR마다 CI가 포맷, clippy, 테스트, 최소 Rust 버전(1.89) 컴파일, Linux 빌드를 확인합니다.
macOS 빌드는 서버 배정이 오래 걸려 `main`에 머지된 뒤에만 돌리니, 태그를 올리기 전에 `main`의 CI가 통과했는지 확인하세요.
배포는 `v버전` 태그를 올리면 자동으로 됩니다.

1. `Cargo.toml`의 `version`을 올리고 `cargo check`로 `Cargo.lock`도 맞춥니다.
2. `CHANGELOG.md`의 `[Unreleased]` 내용을 `## [버전] - 날짜` 아래로 옮깁니다. 이 내용이 릴리스 노트가 됩니다.
3. PR로 `main`에 머지한 뒤 태그를 올립니다: `git tag v0.1.0 && git push origin v0.1.0`

태그와 `Cargo.toml` 버전이 다르거나, 변경 기록이 없거나, `main`에 없는 커밋이면 배포하지 않고 멈춥니다.
통과하면 Linux(x86_64)와 macOS(Apple Silicon·Intel) 압축 파일과 `SHA256SUMS`가 GitHub 릴리스에 올라갑니다.

받은 파일은 같은 폴더에서 확인합니다:

```bash
shasum -a 256 --ignore-missing -c SHA256SUMS     # Linux는 sha256sum --ignore-missing -c SHA256SUMS
```

macOS 바이너리는 Apple 공증을 받지 않았습니다. 브라우저로 받아 실행이 막히면
`xattr -d com.apple.quarantine <파일>`로 풀 수 있습니다.
