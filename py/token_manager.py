import os
import json
import time
import urllib.request
import urllib.parse
import urllib.error
import fcntl

from pathlib import Path

BASE_DIR = Path.home() / ".config" / "tossinvest"
TOKEN_FILE = BASE_DIR / "access_token"
META_FILE = BASE_DIR / "token_meta.json"
LOCK_FILE = BASE_DIR / "token.lock"

TOKEN_URL = "https://openapi.tossinvest.com/oauth2/token"
REFRESH_BEFORE = 300


def issue_token():
    client_id = os.environ.get("TOSS_CLIENT_ID")
    client_secret = os.environ.get("TOSS_CLIENT_SECRET")

    if not client_id or not client_secret:
        raise RuntimeError("TOSS_CLIENT_ID/SECRET 환경변수를 확인하세요.")

    data = urllib.parse.urlencode({
        "grant_type": "client_credentials",
        "client_id": client_id,
        "client_secret": client_secret,
    }).encode()

    request = urllib.request.Request(
        TOKEN_URL,
        data=data,
        headers={
            "Content-Type": "application/x-www-form-urlencoded"
        },
        method="POST",
    )

    try:
        with urllib.request.urlopen(request, timeout=15) as response:
            result = json.loads(response.read().decode())

    except urllib.error.HTTPError as e:
        # 서버가 요청 값을 그대로 돌려줘도 비밀값이 화면에 나오지 않게 가린다
        detail = e.read().decode(errors="replace")
        for secret in (client_id, client_secret):
            detail = detail.replace(secret, "***")
        raise RuntimeError(
            f"토큰 발급 실패 HTTP {e.code}: {detail}"
        ) from None

    token = result["access_token"]
    expires_in = int(result["expires_in"])
    expires_at = time.time() + expires_in

    BASE_DIR.mkdir(parents=True, exist_ok=True)
    BASE_DIR.chmod(0o700)

    def atomic_write(path, content):
        temp = path.with_name(path.name + ".tmp")
        temp.unlink(missing_ok=True)
        # 처음부터 0600으로 만든다 (쓴 뒤 chmod하면 그 사이 다른 사용자가 읽을 수 있음)
        fd = os.open(temp, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
        with os.fdopen(fd, "w") as f:
            f.write(content)
        os.replace(temp, path)

    atomic_write(TOKEN_FILE, token)
    atomic_write(
        META_FILE,
        json.dumps({
            "expires_at": expires_at,
            "expires_in": expires_in,
        })
    )

    print("새 Access Token 발급 완료")
    print(f"유효 기간: {expires_in}초")

    return token


def get_access_token(force=False):
    BASE_DIR.mkdir(parents=True, exist_ok=True)
    BASE_DIR.chmod(0o700)

    with LOCK_FILE.open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)

        try:
            if not force and TOKEN_FILE.exists() and META_FILE.exists():
                try:
                    metadata = json.loads(META_FILE.read_text())
                    remaining = metadata["expires_at"] - time.time()

                    if remaining > REFRESH_BEFORE:
                        return TOKEN_FILE.read_text().strip()

                except (ValueError, KeyError, OSError):
                    pass

            return issue_token()

        finally:
            fcntl.flock(lock, fcntl.LOCK_UN)


def get_remaining_seconds():
    try:
        metadata = json.loads(META_FILE.read_text())
        return max(0, metadata["expires_at"] - time.time())
    except (OSError, ValueError, KeyError):
        return 0


if __name__ == "__main__":
    import sys

    if "--watch" in sys.argv:
        print("자동 토큰 갱신 시작")

        try:
            while True:
                get_access_token()

                remaining = get_remaining_seconds()
                wait = max(10, remaining - REFRESH_BEFORE)

                print(f"다음 갱신까지 약 {int(wait)}초")
                time.sleep(wait)

        except KeyboardInterrupt:
            print("\n자동 갱신 종료")

    else:
        get_access_token()
