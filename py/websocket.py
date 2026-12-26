"""토스 웹소켓으로 체결을 받아 그대로 출력하는 확인용 스크립트.

실행: uv run --with websockets py/websocket.py
"""

import asyncio
import json
import ssl
import websockets

from token_manager import (
    get_access_token,
    get_remaining_seconds,
)

WS_URL = "wss://openapi-ws.tossinvest.com/ws/v1"



SUBSCRIPTION = [
    {
        "type": "trade:kr",
        "codes": ["005930"]
    },

    
    {
        "type": "trade:us",
        "codes": [
            "NVDA",
            "AAPL",
            "ABTS"
        ]
    }
]


async def connect_websocket():

    while True:
        try:
            token = await asyncio.to_thread(get_access_token)

            headers = {
                "Authorization": f"Bearer {token}"
            }

            ssl_context = ssl.create_default_context()

            print("WebSocket 연결 시도")

            async with websockets.connect(
                WS_URL,
                additional_headers=headers,
                ssl=ssl_context,
                ping_interval=30,
                ping_timeout=20,
                close_timeout=10,
            ) as ws:

                print("WebSocket 연결 성공")

                await ws.send(json.dumps(SUBSCRIPTION))

                print("삼성전자 실시간 체결 구독 요청")

                while True:
                    remaining = get_remaining_seconds()

                    # 만료 5분 전 재연결
                    timeout = max(1, remaining - 300)

                    try:
                        message = await asyncio.wait_for(
                            ws.recv(),
                            timeout=timeout,
                        )

                    except asyncio.TimeoutError:
                        print("토큰 갱신을 위해 연결 재시작")
                        break

                    data = json.loads(message)

                    print(json.dumps(
                        data,
                        ensure_ascii=False,
                        indent=2,
                    ))

        except asyncio.CancelledError:
            raise

        except Exception as e:
            print("WebSocket 오류:", str(e))

            # HTTP 401인 경우 새 토큰 발급
            status = getattr(e, "status_code", None)

            if status is None:
                response = getattr(e, "response", None)
                status = getattr(response, "status_code", None)

            if status == 401:
                print("인증 만료 감지: 새 토큰 발급")

                await asyncio.to_thread(
                    get_access_token,
                    force=True,
                )

            print("5초 후 재연결")

        await asyncio.sleep(5)


async def main():
    await connect_websocket()


if __name__ == "__main__":
    try:
        asyncio.run(main())
    except KeyboardInterrupt:
        print("프로그램 종료")
