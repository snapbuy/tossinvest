#!/usr/bin/env bash
# 태그가 Cargo.toml 버전과 같은지 확인하고 CHANGELOG.md에서 그 버전의 내용을 출력한다: release-notes.sh <태그>
set -euo pipefail
tag=$1
version=$(sed -n 's/^version = "\([^"]*\)".*/\1/p' Cargo.toml | head -1)
if [[ $tag != "v$version" ]]; then
  echo "태그($tag)가 Cargo.toml 버전(v$version)과 다릅니다" >&2
  exit 1
fi
notes=$(awk -v head="## [$version]" '
  /^## / { on = (index($0, head) == 1); next }
  on { print }
' CHANGELOG.md)
if [[ -z ${notes//[[:space:]]/} ]]; then
  echo "CHANGELOG.md에 [$version] 내용이 없습니다" >&2
  exit 1
fi
echo "$notes"
