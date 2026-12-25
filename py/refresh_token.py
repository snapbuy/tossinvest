#!/usr/bin/env python3
"""Toss Securities Open API access-token issuer and auto-renewer.

Required environment variables:
    TOSS_CLIENT_ID
    TOSS_CLIENT_SECRET

Usage:
    python3 refresh_token.py          # issue once, or reuse a still-valid token
    python3 refresh_token.py --force  # force a new token (invalidates the old one)
    python3 refresh_token.py --watch  # keep running and renew before expiry
"""

from __future__ import annotations

import argparse
import json
import os
import sys
import tempfile
import time
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path
from typing import Any

TOKEN_URL = "https://openapi.tossinvest.com/oauth2/token"
CONFIG_DIR = Path.home() / ".config" / "tossinvest"
TOKEN_FILE = CONFIG_DIR / "access_token"       # plain token for existing scripts
META_FILE = CONFIG_DIR / "token_meta.json"     # expiry metadata
RENEW_BEFORE_SECONDS = 300
REQUEST_TIMEOUT_SECONDS = 20


class TokenError(RuntimeError):
    pass


def _atomic_write(path: Path, content: str, mode: int = 0o600) -> None:
    """Write a file atomically and restrict its permissions."""
    path.parent.mkdir(parents=True, exist_ok=True, mode=0o700)
    os.chmod(path.parent, 0o700)
    fd, temp_name = tempfile.mkstemp(prefix=f".{path.name}.", dir=str(path.parent))
    try:
        os.fchmod(fd, mode)
        with os.fdopen(fd, "w", encoding="utf-8") as f:
            f.write(content)
            f.flush()
            os.fsync(f.fileno())
        os.replace(temp_name, path)
        os.chmod(path, mode)
    except Exception:
        try:
            os.unlink(temp_name)
        except FileNotFoundError:
            pass
        raise


def _read_cached_token() -> dict[str, Any] | None:
    try:
        metadata = json.loads(META_FILE.read_text(encoding="utf-8"))
        token = TOKEN_FILE.read_text(encoding="utf-8").strip()
        expires_at = float(metadata["expires_at"])
        if token and expires_at > time.time() + RENEW_BEFORE_SECONDS:
            return {"access_token": token, "expires_at": expires_at}
    except (OSError, ValueError, KeyError, TypeError, json.JSONDecodeError):
        return None
    return None


def request_new_token() -> dict[str, Any]:
    client_id = os.environ.get("TOSS_CLIENT_ID", "").strip()
    client_secret = os.environ.get("TOSS_CLIENT_SECRET", "").strip()

    missing = [name for name, value in (
        ("TOSS_CLIENT_ID", client_id),
        ("TOSS_CLIENT_SECRET", client_secret),
    ) if not value]
    if missing:
        raise TokenError(
            "필수 환경변수가 설정되지 않았습니다: " + ", ".join(missing)
            + "\n터미널에서 export 명령으로 설정한 뒤 다시 실행하세요."
        )

    # Toss Securities requires form-urlencoded Client Credentials parameters.
    body = urllib.parse.urlencode({
        "grant_type": "client_credentials",
        "client_id": client_id,
        "client_secret": client_secret,
    }).encode("utf-8")
    request = urllib.request.Request(
        TOKEN_URL,
        data=body,
        headers={
            "Content-Type": "application/x-www-form-urlencoded",
            "Accept": "application/json",
        },
        method="POST",
    )

    try:
        with urllib.request.urlopen(request, timeout=REQUEST_TIMEOUT_SECONDS) as response:
            payload = json.loads(response.read().decode("utf-8"))
    except urllib.error.HTTPError as exc:
        # 서버가 요청 값을 그대로 돌려줘도 비밀값이 화면에 나오지 않게 가린다
        raw = exc.read().decode("utf-8", errors="replace")
        for secret in (client_id, client_secret):
            raw = raw.replace(secret, "***")
        try:
            detail = json.loads(raw)
        except json.JSONDecodeError:
            detail = {"response": raw[:1000]}
        request_id = exc.headers.get("x-request-id") or exc.headers.get("X-Request-Id")
        message = (
            f"토큰 발급 HTTP {exc.code}\n"
            f"응답: {json.dumps(detail, ensure_ascii=False)}"
        )
        if request_id:
            message += f"\nRequest ID: {request_id}"
        if exc.code == 401:
            message += (
                "\n확인: 공식 문서상 401은 client_id/client_secret이 틀렸거나 "
                "클라이언트가 비활성 상태일 때 발생합니다. WTS의 Open API 설정에서 "
                "현재 발급된 Client ID/Secret인지 확인하고, Secret을 재발급했다면 "
                "환경변수도 새 값으로 바꾸세요."
            )
        elif exc.code == 403:
            message += (
                "\n확인: WTS 설정 > Open API > 허용 IP 관리에 현재 공인 IP가 등록되어 있는지 확인하세요."
            )
        elif exc.code == 400:
            message += "\n확인: grant_type, client_id, client_secret 요청 파라미터를 확인하세요."
        raise TokenError(message) from None
    except urllib.error.URLError as exc:
        raise TokenError(f"토큰 서버 연결 실패: {exc.reason}") from None
    except json.JSONDecodeError:
        raise TokenError("토큰 서버 응답이 JSON 형식이 아닙니다.") from None

    token = payload.get("access_token")
    expires_in = payload.get("expires_in")
    if not isinstance(token, str) or not token:
        raise TokenError(
            "응답에 access_token이 없습니다. 받은 항목: " + ", ".join(sorted(map(str, payload)))
        )
    try:
        expires_in = int(expires_in)
    except (TypeError, ValueError):
        raise TokenError("응답의 expires_in 값이 없거나 올바르지 않습니다.") from None
    if expires_in <= 0:
        raise TokenError("서버가 유효하지 않은 expires_in 값을 반환했습니다.")

    now = time.time()
    expires_at = now + expires_in
    metadata = {
        "token_type": payload.get("token_type", "Bearer"),
        "expires_in": expires_in,
        "issued_at": int(now),
        "expires_at": int(expires_at),
    }

    # Existing programs can continue reading the plain access_token file.
    _atomic_write(TOKEN_FILE, token + "\n")
    _atomic_write(META_FILE, json.dumps(metadata, indent=2) + "\n")
    return {"access_token": token, "expires_at": expires_at, "expires_in": expires_in}


def get_access_token(force: bool = False) -> dict[str, Any]:
    if not force:
        cached = _read_cached_token()
        if cached:
            return cached
    return request_new_token()


def main() -> int:
    parser = argparse.ArgumentParser(description="토스증권 Open API Access Token 자동 발급/갱신")
    parser.add_argument("--force", action="store_true", help="기존 유효 토큰이 있어도 새 토큰 발급")
    parser.add_argument("--watch", action="store_true", help="만료 전에 자동 갱신하며 계속 실행")
    args = parser.parse_args()

    try:
        while True:
            try:
                result = get_access_token(force=args.force)
            except TokenError as exc:
                if not args.watch:
                    raise
                print(f"토큰 갱신 실패: {exc}", file=sys.stderr)
                print("60초 후 다시 시도합니다. (종료: Ctrl+C)", file=sys.stderr)
                time.sleep(60)
                args.force = True
                continue
            remaining = max(0, int(result["expires_at"] - time.time()))
            print("Access Token 준비 완료")
            print(f"저장 위치: {TOKEN_FILE}")
            print(f"남은 유효 시간: {remaining}초")
            print("토큰 값은 보안상 출력하지 않습니다.")

            if not args.watch:
                return 0

            # Renew slightly before expiry. A failed attempt is retried after 60 sec.
            wait_seconds = max(30, remaining - RENEW_BEFORE_SECONDS)
            print(f"다음 갱신까지 약 {wait_seconds}초 대기합니다. (종료: Ctrl+C)")
            try:
                time.sleep(wait_seconds)
            except KeyboardInterrupt:
                print("\n자동 갱신을 종료합니다.")
                return 0
            args.force = True
    except TokenError as exc:
        print(f"토큰 발급 실패:\n{exc}", file=sys.stderr)
        return 1
    except KeyboardInterrupt:
        print("\n종료합니다.")
        return 0


if __name__ == "__main__":
    raise SystemExit(main())
