#!/usr/bin/env bash
# 표준 입력(첫 줄 제목, 나머지 본문)을 본인 Gmail에서 본인에게 보낸다. macOS용.
# 주소와 앱 비밀번호는 키체인 항목 toss-ticker-mail에서 읽는다. 넣는 법: docs/toss-ticker.md
set -euo pipefail
item=toss-ticker-mail
addr=$(security find-generic-password -s "$item" 2>/dev/null | sed -n 's/^ *"acct"<blob>="\(.*\)"$/\1/p') || true
pass=$(security find-generic-password -s "$item" -w 2>/dev/null | tr -d ' ') || true
if [ -z "$addr" ] || [ -z "$pass" ]; then
  echo "키체인에 $item 항목이 없습니다 (docs/toss-ticker.md 참고)" >&2
  exit 1
fi
IFS= read -r subject
msg=$(mktemp)
trap 'rm -f "$msg"' EXIT
{
  printf 'From: %s\r\nTo: %s\r\n' "$addr" "$addr"
  printf 'Subject: =?UTF-8?B?%s?=\r\n' "$(printf %s "$subject" | base64 | tr -d '\n')"
  printf 'MIME-Version: 1.0\r\nContent-Type: text/plain; charset=UTF-8\r\nContent-Transfer-Encoding: base64\r\n\r\n'
  base64 | fold -w 76 | sed $'s/$/\r/'
  printf '\r\n'
} >"$msg"
# 비밀번호가 프로세스 목록에 보이지 않게 설정을 표준 입력으로 넘긴다
printf 'user = "%s:%s"\n' "$addr" "$pass" |
  curl --silent --show-error --fail --max-time 60 --config - --url smtps://smtp.gmail.com:465 \
    --mail-from "$addr" --mail-rcpt "$addr" --upload-file "$msg"
