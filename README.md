TOSS 증권 API를 사용해서 시장 모니터링 및 전략매매를 Rust로 구현

바이너리 세 개로 이루어져 있습니다.

| 바이너리 | 하는 일 |
|---|---|
| `toss-ticker` | 터미널 시세 화면: 실시간 시세·호가, `watch`(관심종목), `chart`, `sml`(증권시장선), `--rank`(순위) |
| `toss-order` | 주문 CLI: 매수·매도, 익절 조건주문, 미체결 조회·취소 |
| `toss-mcp` | Claude 같은 MCP 클라이언트용 **읽기 전용** 시세·잔고 서버 (주문 기능 없음) |

자격증명은 `TOSS_CLIENT_ID` / `TOSS_CLIENT_SECRET` 환경변수, 없으면 `~/.config/toss/credentials`
(또는 `$TOSS_CREDENTIALS_FILE`)에서 `KEY=VALUE` 형식으로 읽습니다. 파일은 `chmod 600` 권장.

토큰은 새로 발급하면 이전 토큰이 끊기므로, 모든 프로그램(여러 `toss-ticker` 창, `toss-order`, `toss-mcp`,
`py/` 스크립트)이 `~/.config/tossinvest/access_token`을 함께 씁니다. 유효한 토큰은 재사용하고 만료됐을 때만
한 프로그램이 잠금을 잡고 재발급합니다. 위치는 `TOSS_TOKEN_DIR`로 바꿀 수 있고(Docker는 `/data/token`),
`TOSS_TOKEN_DIR=off`면 공유하지 않습니다.

웹소켓도 같이 씁니다. 토스는 **계정당 웹소켓 연결을 2개**까지만 허용하고, 3번째가 들어오면 가장 오래된 연결을
끊습니다. 그래서 먼저 실행된 프로그램이 로컬 허브(`127.0.0.1`, 접속 정보는 `ws_hub.json`)가 되어 토스 연결
하나만 유지하고, 나머지 프로그램은 허브를 통해 시세를 받습니다. 허브 프로그램을 끄면 남은 프로그램 중 하나가
이어받습니다. 모든 프로그램의 구독 합계는 연결당 한도(100건) 안이어야 합니다. `TOSS_WS_HUB=off`면 각자 직접
연결합니다. Docker는 컨테이너마다 허브가 따로 생기므로 컨테이너는 2개까지만 띄우세요.

## 빌드

```bash
cargo build --release          # target/release/{toss-ticker,toss-order,toss-mcp}
cargo test                     # 네트워크 없이 도는 단위 테스트
```

저장소 루트의 `package.json`은 Rust 애플리케이션 런타임과 무관한 로컬 개발 도구(Claude Code CLI)용입니다.
필요한 경우 npm으로 설치합니다:

```bash
npm ci
```

## toss-ticker

```bash
toss-ticker 005930 AAPL                # 실시간 시세·호가 (생략하면 관심종목)
toss-ticker watch add 005930 TSLA      # 관심종목 추가 / watch rm, list, clear
toss-ticker watch                      # 관심종목 실시간 표
toss-ticker watch kr                   # 위와 같음 (저장해 둔 관심종목)
toss-ticker watch us                   # 미국 시가총액 상위 20종목 (watch us add/rm으로 수정)
toss-ticker chart 005930               # 가격 차트 (-m 분봉)
toss-ticker sml 005930 AAPL            # 증권시장선(베타 vs 수익률)
toss-ticker --rank KR gainers          # 시장 순위
```

각 모드의 옵션은 `--help`로 볼 수 있습니다.

## toss-order (실제 주문)

```bash
toss-order buy 005930 10 -p 70000 --dry-run    # 보낼 요청만 확인 (전송 안 함)
toss-order buy AAPL --amount 100               # 미국 시장가 금액 주문
toss-order sell AAPL --amount all              # 보유수량 전부 시장가 매도
toss-order take-profit 005930 3%               # 보유분을 평균단가 +3%에 매도 (조건주문)
toss-order list  /  toss-order list --closed  /  toss-order list --cond
toss-order cancel <주문ID>
```

- 주문·취소는 확인 화면을 보여 준 뒤 **터미널에서 직접 `y`를 입력해야** 전송됩니다. 파이프나 스크립트에서는 거부합니다.
- 지정가가 현재가와 10% 넘게 다르거나 예상금액이 매수가능 금액을 넘으면 확인 화면에 경고가 뜹니다.
- 응답 없이 끊긴 주문은 자동으로 다시 보내지 않습니다. 안내된 `clientOrderId`로 `toss-order list`에서 접수 여부를 먼저 확인하세요.
- 전체 옵션은 `toss-order --help`.

## toss-mcp (읽기 전용)

Claude Desktop 등 MCP 클라이언트 설정에 stdio 서버로 등록합니다.

```json
{ "mcpServers": { "toss-invest": { "command": "/path/to/toss-mcp" } } }
```

도구: `get_prices`, `get_candles`, `get_rankings`, `get_balance`(계좌번호 마스킹), `get_quotes`.

## Docker로 실행

```bash
cp .env.example .env            # TOSS_CLIENT_ID / TOSS_CLIENT_SECRET 입력 (git·이미지에 안 들어감)
docker compose build
docker compose run --rm toss 005930 AAPL         # 실시간 시세
docker compose run --rm toss watch add 005930    # 관심종목은 toss-data 볼륨(/data/watchlist)에 저장
docker compose run --rm toss watch               # 관심종목 실시간
docker compose run --rm toss sml 005930 AAPL     # 증권시장선
docker compose run --rm --entrypoint toss-order toss list
```

compose 없이:

```bash
docker build -t toss-ticker .
docker run --rm -it --env-file .env -v toss-data:/data toss-ticker watch
```

- 자격증명은 이미지에 굽지 말고 `--env-file`(또는 `-e`)로 넘깁니다. 파일로 넘기려면
  `-v ~/.config/toss/credentials:/run/secrets/toss:ro -e TOSS_CREDENTIALS_FILE=/run/secrets/toss`
  (Linux 호스트에선 컨테이너 사용자(uid 10001)가 읽을 수 있어야 합니다).
- 화면을 갱신하는 모드(시세, `watch`, `sml`, `chart`)와 `toss-order`의 `y` 확인은 TTY가 필요하므로 `-it`를 붙이세요.
- Apple Silicon Mac에서도 그대로 빌드됩니다(arm64 이미지). x86 서버용은 `docker buildx build --platform linux/amd64 -t toss-ticker .`
