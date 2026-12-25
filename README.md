# tossinvest

토스증권·키움증권 API로 시장을 모니터링하고 주문하는 Rust 터미널 프로그램 모음입니다.

| 바이너리 | 하는 일 | 상세 |
|---|---|---|
| `toss-ticker` | 실시간 시세·관심종목·차트와 분석 | [명령 상세](docs/toss-ticker.md) |
| `toss-order` | 토스 주문, 조건주문, 매매 전략과 백테스트 | [명령 상세](docs/toss-order.md) |
| `kiwoom-ticker` | 키움 실시간 호가와 분석 | [명령 상세](docs/kiwoom-ticker.md) |
| `kiwoom-order` | 키움 **실계좌** 조회·주문 | [명령 상세](docs/kiwoom-order.md) |
| `toss-mcp` | MCP 클라이언트용 **읽기 전용** 시세·잔고 서버 | [아래](#toss-mcp) |

문제가 생겼다면:

- 주문 응답이 끊겼거나 접수됐는지 모를 때: **다시 보내기 전에** [주문 확인과 복구](docs/order-recovery.md)
- 로그인·토큰·허용 IP 오류: [인증과 토큰](docs/auth.md)
- 시세가 끊기거나 "허브" 안내가 뜰 때: [웹소켓 허브와 장애 대응](docs/websocket.md)

## 빠른 시작

macOS 기준이며 Rust 1.89 이상이 필요합니다(윈도우도 가능합니다). Rust 없이 쓰려면 [Docker로 실행](docs/docker.md)하세요.

1. Rust를 설치합니다. 이미 rustup이 있으면 `rustup update stable`만 하면 됩니다.

   ```bash
   xcode-select --install                                            # 링커 등 빌드 도구 (이미 있으면 생략)
   curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh    # Rust 설치 (물어보면 Enter)
   source "$HOME/.cargo/env"                                         # 현재 터미널에 바로 적용
   cargo --version                                                   # 1.89 이상이면 완료
   ```

2. 저장소 폴더에서 빌드합니다. 실행 파일은 `target/release/`에 생깁니다.

   ```bash
   cargo build --release
   ```

3. `~/.zshrc`에 키와 단축 명령을 넣고 `source ~/.zshrc`를 실행합니다. 쓰는 증권사의 키만 있으면 됩니다.

   ```bash
   export TOSS_CLIENT_ID='발급받은 클라이언트 키'
   export TOSS_CLIENT_SECRET='발급받은 비밀 키'
   export KIWOOM_APP_KEY='시세용 앱키'                 # kiwoom-ticker (모의투자 키도 됨)
   export KIWOOM_SECRET_KEY='시세용 시크릿키'
   export KIWOOM_REAL_APP_KEY='실전투자 앱키'          # kiwoom-order
   export KIWOOM_REAL_SECRET_KEY='실전투자 시크릿키'

   TOSSINVEST="$HOME/tossinvest/target/release"        # 저장소 위치에 맞게 수정
   alias tt="$TOSSINVEST/toss-ticker" to="$TOSSINVEST/toss-order"
   alias ttw="$TOSSINVEST/toss-ticker watch"
   alias kt="$TOSSINVEST/kiwoom-ticker" ko="$TOSSINVEST/kiwoom-order"
   ```

4. 실행합니다.

   ```bash
   tt 005930 AAPL                             # 토스 실시간 호가
   to buy 005930 1 -p 70000 --dry-run         # 보낼 주문만 확인 (전송 안 함)
   ```

## 명령 레퍼런스

자주 쓰는 형태만 모았습니다. 전체 옵션은 각 프로그램의 `--help`와 명령 상세 문서에 있습니다.

### toss-ticker

| 명령 | 내용 |
|---|---|
| `toss-ticker 005930 AAPL` | 실시간 호가 (종목 생략 시 관심종목) |
| `toss-ticker watch [kr\|us]` | 관심종목 실시간 표 |
| `toss-ticker watch add 005930` | 관심종목 추가 (`rm`, `list`, `clear`) |
| `toss-ticker chart 005930` | 가격 차트 (`-m` 분봉) |
| `toss-ticker --rank KR gainers` | 시장 순위 |
| `toss-ticker rsi 14 005930`, `ma 30 005930`, `bol 005930` | RSI, 이동평균, 볼린저 밴드 |
| `toss-ticker sd 005930`, `prob 005930`, `histo 005930` | σ 익절 목표가, 목표 수익 확률, 수익률 분포 |
| `toss-ticker per 005930`, `eps 005930` | PER, EPS |
| `toss-ticker cash 005930`, `cpx 005930`, `np 005930` | 현금흐름, 설비투자, 순이익 (토스 키 불필요) |
| `toss-ticker sml 005930 AAPL`, `alpha kr` | 증권시장선, 젠센 알파 |
| `toss-ticker cov 005930 000660`, `corl --kr --top 20` | 공분산, 상관계수 |
| `toss-ticker frontier --us --top 20` | 효율적 투자선과 비중 |
| `toss-ticker lasso 005930` | 등락을 설명하는 종목 고르기 |

### toss-order

| 명령 | 내용 |
|---|---|
| `toss-order buy 005930 10 -p 70000` | 지정가 매수 (`-p` 없으면 시장가) |
| `toss-order buy AAPL --amount 100` | 미국 시장가 금액 주문 |
| `toss-order sell AAPL --amount all` | 보유수량 전부 시장가 매도 |
| `toss-order take-profit 005930 3%` | 보유분 익절 조건주문 |
| `toss-order sd 005930 10` | 지정가 매수 + 체결 후 σ 익절 |
| `toss-order sdma 005930` | 매수가능 금액 전부 시장가 매수 + σ 익절 |
| `toss-order list [--closed] [--cond]` | 주문 목록 (`--closed` 종료, `--cond` 조건주문) |
| `toss-order cancel <주문ID>` | 취소 (조건주문은 `--cond <조건주문ID>`) |
| `toss-order status` | 주문·잔고 실시간 화면 |
| `toss-order log` / `resolve <기록번호>` | 보낸 주문 기록 / 접수 여부를 확인한 주문 풀기 |
| `toss-order signal`·`backtest`·`strategy` | [매매 전략](docs/toss-order.md#매매-전략-이동평균-교차) 신호, 백테스트, 주문 |

### kiwoom-ticker

| 명령 | 내용 |
|---|---|
| `kiwoom-ticker 005930 NVDA` | 실시간 호가 (`-n 5`는 5호가까지) |
| `kiwoom-ticker sml kr` | 증권시장선 실시간 |
| `kiwoom-ticker prob 005930`, `sd 005930`, `ma 30 005930` | 목표 수익 확률, σ 익절 목표가, 이동평균 |

### kiwoom-order

| 명령 | 내용 |
|---|---|
| `kiwoom-order status` | 예수금, 보유종목, 당일 실현손익, 미체결 |
| `kiwoom-order balance` | 예수금과 보유종목만 |
| `kiwoom-order buy 005930 10 -p 70000` | 지정가 매수 (`-p` 없으면 시장가) |
| `kiwoom-order sell 005930 all` | 매도가능수량 전부 시장가 매도 |
| `kiwoom-order sdma 005930` | 살 수 있는 만큼 시장가 매수 + σ 익절 (매도는 당일만 유효) |
| `kiwoom-order cancel <주문번호>` | 미체결 잔량 취소 |
| `kiwoom-order log` / `resolve <기록번호>` | 보낸 주문 기록 / 접수 여부를 확인한 주문 풀기 |

### 주문 전에 알아둘 것

- `toss-order`와 `kiwoom-order`는 **실제 주문**을 냅니다. `--dry-run`을 붙이면 보낼 요청만 보여 줍니다.
- 주문·취소는 확인 화면을 본 뒤 터미널에서 직접 `y`를 입력해야 전송됩니다. 파이프나 스크립트에서는 거부합니다.
- 결과를 확인하지 못한 주문은 다시 보내지 않고, `resolve`로 풀 때까지 같은 종목·방향의 새 주문도 막습니다. [확인 절차](docs/order-recovery.md)를 먼저 따르세요.
- 두 주문 프로그램은 같은 [실계좌 주문 안전 규칙](docs/order-safety.md)을 따릅니다.

### toss-mcp

Claude Desktop 등 MCP 클라이언트 설정에 stdio 서버로 등록합니다. 주문 기능은 없습니다.

```json
{ "mcpServers": { "toss-invest": { "command": "/path/to/toss-mcp" } } }
```

도구: `get_prices`, `get_candles`, `get_rankings`, `get_balance`(계좌번호 마스킹), `get_quotes`.

## 개발

```bash
cargo test                     # 단위 테스트 + 로컬 모의 서버 통합 테스트 (외부 네트워크·실주문 없음)
```

- 버전 올리기, 변경 기록, 태그 배포: [릴리스](docs/release.md)
- 의존성·비밀정보 점검과 커밋 전 훅: [보안 점검](docs/security.md)
- 모듈별 호출 흐름: [함수 호출 관계](functions-relation.MD)
- 루트의 `package.json`은 Rust 프로그램과 무관한 로컬 개발 도구(Claude Code CLI)용입니다. 필요하면 `npm ci`로 설치합니다.
