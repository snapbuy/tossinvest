#!/usr/bin/env python3
"""토스 액세스 토큰을 발급하거나 자동으로 갱신한다. 발급 코드는 token_manager.py에 있다.

환경변수 TOSS_CLIENT_ID, TOSS_CLIENT_SECRET이 필요하다.

    python3 py/refresh_token.py          # 유효한 토큰이 있으면 재사용, 없으면 발급
    python3 py/refresh_token.py --force  # 새로 발급 (이전 토큰은 끊긴다)
    python3 py/refresh_token.py --watch  # 계속 실행하며 만료 전에 갱신
"""

import argparse
import sys
import time

from token_manager import REFRESH_BEFORE, TOKEN_FILE, TokenError, get_access_token, get_remaining_seconds


def main():
    parser = argparse.ArgumentParser(description="토스증권 Open API 액세스 토큰 발급·갱신")
    parser.add_argument("--force", action="store_true", help="유효한 토큰이 있어도 새로 발급")
    parser.add_argument("--watch", action="store_true", help="계속 실행하며 만료 전에 갱신")
    args = parser.parse_args()

    force = args.force
    while True:
        try:
            get_access_token(force=force)
        except TokenError as e:
            print(f"토큰 발급 실패: {e}", file=sys.stderr)
            if not args.watch:
                return 1
            print("60초 후 다시 시도합니다. (종료: Ctrl+C)", file=sys.stderr)
            time.sleep(60)
            continue
        # 다음부터는 다른 프로그램이 받아 둔 새 토큰이 있으면 끊지 않고 그대로 쓴다
        force = False
        remaining = int(get_remaining_seconds())
        print(f"토큰 준비 완료: {TOKEN_FILE} (남은 유효 시간 {remaining}초)")
        if not args.watch:
            return 0
        wait = max(30, remaining - REFRESH_BEFORE)
        print(f"다음 갱신까지 약 {wait}초 대기합니다. (종료: Ctrl+C)")
        time.sleep(wait)


if __name__ == "__main__":
    try:
        sys.exit(main())
    except KeyboardInterrupt:
        print("\n종료합니다.")
