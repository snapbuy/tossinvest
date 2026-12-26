"""토스 액세스 토큰 발급과 공유 파일 관리. 직접 실행하려면 refresh_token.py를 쓴다.

새 토큰을 발급하면 이전 토큰이 끊기므로, Rust 프로그램(crates/brokers/src/auth.rs의 TokenStore)과 같은 파일·잠금을 쓴다.
"""

import fcntl
import json
import os
import tempfile
import time
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path

BASE_DIR = Path.home() / ".config" / "tossinvest"
TOKEN_FILE = BASE_DIR / "access_token"
META_FILE = BASE_DIR / "token_meta.json"
LOCK_FILE = BASE_DIR / "token.lock"

TOKEN_URL = "https://openapi.tossinvest.com/oauth2/token"
REFRESH_BEFORE = 300
REQUEST_TIMEOUT = 20

HINTS = {
    400: "grant_type, client_id, client_secret 요청 파라미터를 확인하세요.",
    401: "WTS의 Open API 설정에서 Client ID/Secret을 확인하세요. Secret을 재발급했다면 환경변수도 새 값으로 바꾸세요.",
    403: "WTS 설정 > Open API > 허용 IP 관리에 현재 공인 IP가 등록되어 있는지 확인하세요.",
}


class TokenError(RuntimeError):
    pass


def _ensure_dir():
    BASE_DIR.mkdir(parents=True, exist_ok=True)
    BASE_DIR.chmod(0o700)


def _atomic_write(path, content):
    # mkstemp는 처음부터 0600으로 만든다 (쓴 뒤 chmod하면 그 사이 다른 사용자가 읽을 수 있음)
    fd, temp = tempfile.mkstemp(prefix=f".{path.name}.", dir=path.parent)
    try:
        with os.fdopen(fd, "w") as f:
            f.write(content)
            f.flush()
            os.fsync(f.fileno())
        os.replace(temp, path)
    except BaseException:
        Path(temp).unlink(missing_ok=True)
        raise


def _http_error(e, secrets):
    # 서버가 요청 값을 그대로 돌려줘도 비밀값이 화면에 나오지 않게 가린다
    detail = e.read().decode(errors="replace")
    for secret in secrets:
        detail = detail.replace(secret, "***")
    message = f"토큰 발급 HTTP {e.code}: {detail[:1000]}"
    request_id = e.headers.get("X-Request-Id")
    if request_id:
        message += f"\nRequest ID: {request_id}"
    if e.code in HINTS:
        message += f"\n확인: {HINTS[e.code]}"
    return TokenError(message)


def issue_token():
    """새 토큰을 발급해 저장한다. 잠금은 get_access_token이 잡으므로 직접 부르지 말 것"""
    client_id = os.environ.get("TOSS_CLIENT_ID", "").strip()
    client_secret = os.environ.get("TOSS_CLIENT_SECRET", "").strip()
    if not client_id or not client_secret:
        raise TokenError("TOSS_CLIENT_ID/TOSS_CLIENT_SECRET 환경변수를 확인하세요.")

    request = urllib.request.Request(
        TOKEN_URL,
        data=urllib.parse.urlencode({
            "grant_type": "client_credentials",
            "client_id": client_id,
            "client_secret": client_secret,
        }).encode(),
        headers={"Content-Type": "application/x-www-form-urlencoded", "Accept": "application/json"},
        method="POST",
    )
    try:
        with urllib.request.urlopen(request, timeout=REQUEST_TIMEOUT) as response:
            payload = json.loads(response.read().decode())
    except urllib.error.HTTPError as e:
        raise _http_error(e, (client_id, client_secret)) from None
    except OSError as e:  # URLError와 시간 초과 포함
        raise TokenError(f"토큰 서버 연결 실패: {getattr(e, 'reason', e)}") from None
    except ValueError:
        raise TokenError("토큰 서버 응답이 JSON 형식이 아닙니다.") from None

    if not isinstance(payload, dict):
        raise TokenError("토큰 서버 응답 형식이 올바르지 않습니다.")
    token = payload.get("access_token")
    if not isinstance(token, str) or not token:
        # 값은 비밀일 수 있으므로 항목 이름만 보여 준다
        raise TokenError("응답에 access_token이 없습니다. 받은 항목: " + ", ".join(sorted(payload)))
    try:
        expires_in = int(payload.get("expires_in"))
    except (TypeError, ValueError):
        expires_in = 0
    if expires_in <= 0:
        raise TokenError("응답의 expires_in 값이 없거나 올바르지 않습니다.")

    now = int(time.time())
    _ensure_dir()
    _atomic_write(TOKEN_FILE, token + "\n")
    _atomic_write(META_FILE, json.dumps({
        "token_type": "Bearer",
        "expires_in": expires_in,
        "issued_at": now,
        "expires_at": now + expires_in,
        "client_id": client_id,
    }, indent=2) + "\n")
    return token


def get_access_token(force=False):
    """유효한 공유 토큰을 재사용하고, 없거나 곧 만료되면(force면 항상) 잠금을 잡고 새로 발급한다"""
    _ensure_dir()
    with LOCK_FILE.open("a") as lock:  # 닫으면 잠금도 풀린다
        fcntl.flock(lock, fcntl.LOCK_EX)
        if not force and get_remaining_seconds() > REFRESH_BEFORE:
            try:
                token = TOKEN_FILE.read_text().strip()
            except OSError:
                token = ""
            if token:
                return token
        return issue_token()


def get_remaining_seconds():
    try:
        return max(0, float(json.loads(META_FILE.read_text())["expires_at"]) - time.time())
    except (OSError, ValueError, KeyError, TypeError):
        return 0
