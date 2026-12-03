
import os
import urllib.request
import urllib.error

TOKEN = os.getenv("TOSS_ACCESS_TOKEN")

if not TOKEN:
    raise ValueError("TOSS_ACCESS_TOKEN 환경변수가 없습니다.")

url = "https://openapi.tossinvest.com/api/v1/prices?symbols=005930"

request = urllib.request.Request(
    url,
    headers={
        "Authorization": f"Bearer {TOKEN}"
    }
)

try:
    with urllib.request.urlopen(request, timeout=10) as response:
        print("인증 성공!")
        print("HTTP 상태:", response.status)
        print("응답:", response.read().decode("utf-8"))

except urllib.error.HTTPError as e:
    print("HTTP 오류:", e.code)
    print("상세:", e.read().decode("utf-8"))

    if e.code == 401:
        print("토큰이 무효하거나 만료되었습니다.")
    elif e.code == 403:
        print("허용 IP 또는 접근 권한을 확인하세요.")

except urllib.error.URLError as e:
    print("네트워크 또는 SSL 연결 오류:", e.reason)

