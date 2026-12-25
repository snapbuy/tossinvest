# 보안 점검

[← README](../README.md)

CI의 `Security` 워크플로가 PR과 main 푸시, 매주 월요일 09:00에 두 가지를 검사합니다.

| 검사 | 도구와 설정 | 실패하면 |
|---|---|---|
| Cargo 취약점·회수된 버전·라이선스·출처 | cargo-deny, `deny.toml` | `cargo update -p <패키지>`로 올립니다. 새 라이선스는 확인한 뒤 `allow`에 추가합니다 |
| npm 취약점·라이선스·출처 | `npm audit`, `scripts/check-npm-lock.mjs` | 위와 같습니다 |
| Git에 들어간 자격증명·토큰·캐시 파일 | `scripts/check-secret-files.sh` | 아래 "키를 푸시했다면"을 따릅니다 |
| 커밋 내용의 키·토큰 (지난 커밋 포함) | gitleaks, `.gitleaks.toml` | 오탐이면 그 줄에 `gitleaks:allow` 주석을 답니다 |

자격증명 파일 권한 경고와 오류 메시지의 비밀값 가림은 `cargo test`와 `py/test_secrets.py`가 확인합니다.

## 커밋 전에 막기

CI는 푸시한 뒤에 돕니다. 커밋 전에 막으려면 복제한 저장소마다 한 번 훅을 켜세요.

```bash
git config core.hooksPath .githooks
brew install gitleaks              # 선택: 파일 이름뿐 아니라 내용까지 검사
```

## 키를 푸시했다면

이 저장소는 공개되어 있으므로 커밋을 지워도 이미 복사됐을 수 있습니다. **먼저 키를 재발급**하고, 그다음 기록에서 지우세요.
