#!/usr/bin/env bash
# 빌드한 바이너리가 자격증명 없이 실행되는지 확인한다: smoke.sh <바이너리 폴더>
set -euo pipefail
dir=$1
run() {
  "$dir/$1" "${@:2}" > /dev/null
  echo "ok $*"
}
# 도움말만 출력하고 끝나는 호출들 (toss-order는 인자가 없으면 사용법을 보여준다)
run toss-ticker ma --help
run toss-order
run kiwoom-ticker --help
run kiwoom-order --help
# toss-mcp는 --help가 없는 stdio 서버라 initialize 응답을 본다
reply=$(echo '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}' | "$dir/toss-mcp")
[[ $reply == *'"serverInfo"'* ]] || { echo "toss-mcp 응답이 이상합니다: $reply" >&2; exit 1; }
echo "ok toss-mcp"
