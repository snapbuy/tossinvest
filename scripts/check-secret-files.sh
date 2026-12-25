#!/usr/bin/env bash
# 자격증명·토큰·캐시 파일이 Git에 들어갔는지 파일 이름으로 검사한다. (파일 내용은 gitleaks가 검사: .gitleaks.toml)
#
#   scripts/check-secret-files.sh            지금 추적 중인 파일 + 지나간 커밋 전체 (CI)
#   scripts/check-secret-files.sh --staged   커밋하려는 파일만 (.githooks/pre-commit)
set -euo pipefail
cd "$(git rev-parse --show-toplevel)"

# 이름 목록은 .gitignore와 맞춘다. .gitignore는 `git add -f`나 이미 추적 중인 파일을 막지 못해서 따로 검사한다
forbidden='(^|/)(\.env(\..+)?|credentials(\..+)?|access_token|\.access_token\..*|token_meta\.json|\.token_meta\.json\..*|ws_hub\.json|\.ws_hub\.json\..*|(token|ws|index)\.lock|kiwoom-symbols\.json|watchlist|\.netrc|\.npmrc|\.pypirc|id_(rsa|dsa|ecdsa|ed25519)|[^/]+\.(pem|key|p12|pfx))$|(^|/)(\.cache|\.venv|__pycache__|node_modules|target)/|(^|/)\.claude/settings\.local\.json$'
allowed='(^|/)\.env\.example$'

list() {
  if [ "${1:-}" = "--staged" ]; then
    git -c core.quotePath=false diff --cached --name-only --diff-filter=ACMR
  else
    if [ "$(git rev-parse --is-shallow-repository)" = "true" ]; then
      echo "오류: 얕은 복제라 지난 커밋을 검사할 수 없습니다 (git fetch --unshallow)" >&2
      return 1
    fi
    git -c core.quotePath=false ls-files
    # 추가했다가 지운 파일도 기록에는 남아 있다
    git -c core.quotePath=false log HEAD --format= --name-only --diff-filter=ACMR
  fi
}

files=$(list "${1:-}")
bad=$(printf '%s\n' "$files" | sort -u | grep -E "$forbidden" | grep -vE "$allowed" || true)
if [ -n "$bad" ]; then
  echo "Git에 넣으면 안 되는 파일이 있습니다:" >&2
  printf '%s\n' "$bad" | sed 's/^/  /' >&2
  echo "이미 푸시했다면 파일을 지우는 것만으로는 부족합니다. 먼저 키를 재발급하세요." >&2
  exit 1
fi
echo "자격증명·토큰·캐시 파일 없음"
