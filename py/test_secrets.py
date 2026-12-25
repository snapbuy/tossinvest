"""토큰 스크립트가 비밀값을 화면에 내보내지 않고, 토큰 파일을 소유자만 읽게 만드는지 확인한다.

실행: python3 -m unittest discover -s py -p 'test_*.py'   (네트워크·추가 패키지 없음)
"""

import contextlib
import io
import os
import stat
import tempfile
import traceback
import unittest
import urllib.error
from pathlib import Path
from unittest import mock

import refresh_token
import token_manager

ENV = {"TOSS_CLIENT_ID": "test-client-id", "TOSS_CLIENT_SECRET": "test-client-secret"}
ECHO = b'{"error": "bad test-client-id / test-client-secret"}'


class SecretsTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.dir = Path(tmp.name) / "tossinvest"
        old_umask = os.umask(0o022)
        self.addCleanup(os.umask, old_umask)
        for p in (
            mock.patch.dict(os.environ, ENV),
            mock.patch.multiple(
                token_manager,
                BASE_DIR=self.dir,
                TOKEN_FILE=self.dir / "access_token",
                META_FILE=self.dir / "token_meta.json",
                LOCK_FILE=self.dir / "token.lock",
            ),
            mock.patch.multiple(
                refresh_token, TOKEN_FILE=self.dir / "access_token", META_FILE=self.dir / "token_meta.json"
            ),
        ):
            p.start()
            self.addCleanup(p.stop)

    def issue(self, func, **urlopen):
        """func를 가짜 서버 응답으로 실행하고 (화면에 나온 글 + 오류 추적) 전체를 돌려준다"""
        out = io.StringIO()
        with mock.patch("urllib.request.urlopen", **urlopen):
            with contextlib.redirect_stdout(out), contextlib.redirect_stderr(out):
                try:
                    func()
                except Exception:
                    out.write(traceback.format_exc())
        return out.getvalue()

    def test_error_body_is_redacted(self):
        for func in (token_manager.issue_token, refresh_token.request_new_token):
            err = urllib.error.HTTPError("https://example.invalid", 401, "no", {}, io.BytesIO(ECHO))
            text = self.issue(func, side_effect=err)
            self.assertIn("401", text)
            for secret in ENV.values():
                self.assertNotIn(secret, text)

    def test_unexpected_payload_is_not_dumped(self):
        text = self.issue(
            refresh_token.request_new_token,
            return_value=io.BytesIO(b'{"accessToken": "issued-token", "expires_in": 60}'),
        )
        self.assertIn("accessToken", text)
        self.assertNotIn("issued-token", text)

    def test_token_files_are_private_from_the_start(self):
        for func in (token_manager.issue_token, refresh_token.request_new_token):
            modes = []
            replace = os.replace

            def spy(src, dst):
                modes.append(stat.S_IMODE(os.stat(src).st_mode))
                replace(src, dst)

            reply = io.BytesIO(b'{"access_token": "issued-token", "expires_in": 60}')
            with mock.patch("os.replace", spy), mock.patch.object(Path, "chmod"):
                text = self.issue(func, return_value=reply)
            self.assertNotIn("issued-token", text)
            self.assertEqual(modes, [0o600, 0o600])
            self.assertEqual((self.dir / "access_token").read_text().strip(), "issued-token")


if __name__ == "__main__":
    unittest.main()
