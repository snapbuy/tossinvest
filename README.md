## Rust 설치

macOS 기준이며, Rust 1.89 이상이 필요합니다.(윈도우도 가능합니다)

```bash
xcode-select --install                                            # 링커 등 빌드 도구 (이미 있으면 생략)
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh    # Rust 설치 (물어보면 Enter)
source "$HOME/.cargo/env"                                         # 현재 터미널에 바로 적용
cargo --version                                                   # 1.89 이상이면 완료
```

이미 rustup으로 설치했다면 `rustup update stable`로 최신 버전으로 올리면 됩니다.

TOSS 증권 API를 사용해서 시장 모니터링 및 전략매매를 Rust로 구현합니다.

~/.zshrc 에 아래의 내용을 넣어주고 "source ~/.zshrc" 하면 설정은 끝입니다.
예) 
export TOSS_CLIENT_ID="발급 받은 클라이언트 키"
export TOSS_CLIENT_SECRET='발급 받은 클라이언트 비밀 키'


cargo build --release로 컴파일 한 이후 생성된 실행파일의 위치를 ~/.zshrc 등의 환경 변수에 삽입하면 단축키를 사용할 수 있습니다.
예)
alias to='프로젝트 루트 폴더 기준 ./target/release/toss-order'
alias ttw='프로젝트 루트 폴더 기준 ./target/release/toss-ticker watch'

내용
바이너리 다섯 개로 이루어져 있습니다.

| 바이너리 | 하는 일 |
|---|---|
| `toss-ticker` | 터미널 시세 화면: 실시간 시세·호가, `watch`(관심종목), `chart`, `histo`(수익률 분포), `prob`(목표 수익 확률), `sml`(증권시장선), `alpha`(젠센 알파), `cov`·`corl`(종목 간 공분산·상관계수), `frontier`(효율적 투자선), `lasso`(종목의 등락을 설명하는 종목 고르기), `cash`(기업 현금흐름), `cpx`(기업 설비투자), `np`(기업 순이익), `--rank`(순위) |
| `toss-order` | 주문 CLI: 매수·매도, 익절 조건주문, 미체결 조회·취소, 이동평균 교차·볼린저 하단 매수 전략과 백테스트 |
| `kiwoom-ticker` | 키움 실시간 호가·수익 확률·σ 익절 목표·이동평균·`sml`(증권시장선) |
| `kiwoom-order` | 키움 **실계좌** 조회·주문 CLI: `status`, `balance`, 매수·매도, `sdma`(시장가 매수 + σ 익절), 취소 |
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
이어받습니다. 허브의 토스 연결이 끊기면 다른 프로그램 화면에도 "허브의 토스 연결 끊김"이 표시되고, 150초 동안 아무 응답이
없는 연결(네트워크 전환 등으로 반쯤 죽은 연결)은 끊고 다시 연결합니다. 모든 프로그램의 구독 합계는 연결당 한도(100건) 안이어야 합니다. `TOSS_WS_HUB=off`면 각자 직접
연결합니다. Docker는 컨테이너마다 허브가 따로 생기므로 컨테이너는 2개까지만 띄우세요.

## 빌드

```bash
cargo build --release          # target/release/{toss-ticker,toss-order,kiwoom-ticker,kiwoom-order,toss-mcp}
cargo test                     # 네트워크 없이 도는 단위 테스트
```

저장소 루트의 `package.json`은 Rust 애플리케이션 런타임과 무관한 로컬 개발 도구(Claude Code CLI)용입니다.
필요한 경우 npm으로 설치합니다:

```bash
npm ci
```

## toss-ticker

```bash
toss-ticker 005930 AAPL                # 실시간 호가 상자, kiwoom-ticker와 같은 양식 (생략하면 관심종목)
toss-ticker watch add 005930 TSLA      # 관심종목 추가 / watch rm, list, clear
toss-ticker watch                      # 관심종목 실시간 표 (EPS·PER 네이버 증권 기준, MA(5)·MA(30)·RSI(14)·RSI(30)·현재가·등락률 열, RSI는 200일선 위 빨강·아래 파랑)
toss-ticker watch kr                   # 위와 같음 (기본 국내 시가총액 상위 30, watch kr add/rm으로 수정, reset으로 되돌림)
toss-ticker watch us                   # 미국 시가총액 상위 30종목 (watch us add/rm으로 수정, reset으로 되돌림)
toss-ticker chart 005930               # 가격 차트 (-m 분봉)
toss-ticker histo 005930               # 최근 250거래일 전일 대비 종가 수익률 분포 (histo 150 NVDA = 150거래일, -w 구간폭)
toss-ticker prob 005930               # 지금 사면 1거래일 안에 비용 빼고 +N% 수익·-N% 손절에 닿을 과거 확률 (가격 사다리 표 + 막대, -t 1,2 -s 1,2 -d 거래일)
toss-ticker rsi 14 005930 NVDA         # RSI(14) 한 줄씩 (rsi 2면 RSI(2), 숫자 생략 시 14), 200일선 위 빨강·아래 파랑
toss-ticker ma 30 005930 NVDA          # 30일 종가 이동평균·괴리 한 줄씩 (ma 60, ma 5 20 60도 가능, 종목 생략 시 관심종목)
toss-ticker bol 005930 NVDA            # 20일 볼린저 밴드 상단·중심·하단 한 줄씩 (bol 60 …이면 60일, -k 표준편차 배수, -d 30이면 최근 30거래일 날짜별, 종목 생략 시 관심종목)
toss-ticker sd 005930 NVDA             # 250일 표준편차(σ)와 비용 뺀 σ 익절 수익률·목표가 (sd 30 …이면 30거래일, 주문 없음)
toss-ticker per 005930 NVDA            # 현재가·EPS·PER·추정PER 한 줄씩 (EPS 네이버 증권 기준, PER = 현재가 ÷ EPS)
toss-ticker eps 005930 NVDA            # 현재가·EPS·추정EPS 한 줄씩 (추정치는 국내 종목만)
toss-ticker cash 005930                # 기업 현금흐름: 영업·투자·재무·FCF 연간·분기 표와 막대, 유형·FCF 수익률 요약 (-q 막대를 분기로, 야후 파이낸스 기준, 토스 키 없이 됨)
toss-ticker cpx 005930                 # 기업 설비투자 추이: 연간·분기 금액과 증감, 매출·영업현금·감가상각 대비 비율, 막대 (야후 파이낸스 기준, 토스 키 없이 됨)
toss-ticker np 005930                  # 기업 순이익 추이: 연간·분기 매출·영업이익·순이익과 증감·이익률, 막대 (야후 파이낸스 기준, 토스 키 없이 됨)
toss-ticker sml 005930 AAPL            # 증권시장선(베타 vs 수익률)
toss-ticker alpha                      # 젠센 알파 표, 알파 큰 순 (sml과 같은 계산, alpha kr|us, alpha 100 NVDA = 100거래일)
toss-ticker cov 005930, 000660         # 종목 간 일간 수익률 공분산 표 (단위 %², 대각선은 분산, 기본 250거래일)
toss-ticker corl 005930, 000660, NVDA  # 종목 간 상관계수 표 (corl 20 …이면 20거래일, corl 10 20 60 …이면 기간마다 표 하나씩, 함께 거래한 날짜만 사용)
toss-ticker corl --kr --top 20         # 국내 시가총액 상위 20종목 상관계수 (--us --top 30이면 미국 상위 30, 최대 100, 네이버 증권 순위, cov도 같음)
toss-ticker frontier --us --top 20     # 효율적 투자선 그래프와 최대샤프·최소위험 비중 (종목 나열·기간·--kr/--us --top은 corl과 같음, --rf 무위험수익률)
toss-ticker lasso 005930                # 라쏘 회귀로 삼성전자의 하루 등락을 설명하는 종목 고르기 (후보: 시가총액 상위 30, lasso NVDA AMD MU …이면 적은 후보, --top 50, lasso 120 …이면 120거래일)
toss-ticker --rank KR gainers          # 시장 순위
```

`sml`·`alpha`·`prob`·`histo`·`sd`·`rsi`·`ma`·`bol`·`cov`·`corl`·`frontier`·`lasso`와 `toss-order` 신호·백테스트는 받은 일봉을 `~/.cache/tossinvest/daily`에 두고, 다음 실행부터는 종목마다 최근 10개 봉만 받아 붙입니다
(수정주가가 바뀌어 겹치는 봉 종가가 다르면 전부 다시 받음). 다른 폴더는 `TOSS_CANDLE_CACHE=경로`, 끄려면 `TOSS_CANDLE_CACHE=off`.
일봉 요청은 토스 한도(초당 20회) 아래인 초당 18회로 간격을 맞춰 보내 429 대기가 생기지 않게 합니다.

각 모드의 옵션은 `--help`로 볼 수 있습니다.

## kiwoom-ticker (키움 실시간 호가)

키움증권 REST API 웹소켓으로 국내·미국 주식의 10호가 잔량·직전대비, 총잔량, 현재가·체결량·체결강도를 실시간으로 봅니다.

```bash
export KIWOOM_APP_KEY=... KIWOOM_SECRET_KEY=...
export KIWOOM_MOCK=1                     # 모의투자 (0이면 실전, 없으면 키에 맞는 서버를 자동으로 찾음)
cargo run --release --bin kiwoom-ticker -- 005930 000660    # 생략하면 005930
kiwoom-ticker 005930 -n 5                # 5호가까지만
kiwoom-ticker 005930_NX                  # 넥스트레이드 (_AL은 통합)
kiwoom-ticker NVDA NY:IBM                # 미국주식 (거래소 자동, ND:/NY:/NA:로 지정 가능)
kiwoom-ticker prob 005930 NVDA -t 1,2     # 키움 일봉으로 1거래일 안에 +1%·+2% 수익 낼 확률 (toss-ticker prob와 같은 표)
kiwoom-ticker sd 005930 NVDA             # 250일 표준편차(σ)와 비용 뺀 σ 익절 수익률·목표가 (sd 30 …이면 30거래일, toss-ticker sd와 같은 표, 키움 일봉)
kiwoom-ticker ma 30 005930 NVDA          # 30일 종가 이동평균·괴리 (ma 5 20 60도 가능, 종목 생략 시 005930, toss-ticker ma와 같은 표, 키움 일봉)
kiwoom-ticker sml kr                     # 증권시장선 실시간 (toss-ticker sml과 같은 그래프·옵션, 키움 일봉·체결. sml us, sml 005930 NVDA도 가능)
```

`kiwoom-ticker sml`은 관심종목 목록을 `toss-ticker watch`와 같이 쓰고, 종목 이름과 미국 거래소는
`~/.cache/tossinvest/kiwoom-symbols.json`에 저장해 둡니다. 키움은 초당 조회 수가 적어 일봉을 종목마다 차례로 받으므로
30종목이면 처음에 30초쯤 걸립니다. 원/달러 환율 상자는 토스 API 값이라 `toss-ticker sml us`에만 있습니다.

연결이 끊기면 알아서 다시 접속하고 등록을 복구합니다. 종료(Ctrl-C) 때 토큰을 폐기합니다.
키움은 같은 앱키로 웹소켓을 하나만 유지합니다. 다른 창에서 같은 키로 접속하면 먼저 띄운 쪽이 끊기는데,
서로 밀어내지 않도록 그쪽은 다시 접속하지 않고 멈춥니다(Enter를 누르면 다시 접속해서 상대를 끊습니다).

`toss-ticker sml kr`의 코스피·코스피200·코스닥 지수 상자는 키움 키가 있으면 키움 실시간 업종지수(`0J`)로 받습니다
(선물·미국 지수는 키움 API에 없어서 네이버·야후 그대로, `TOSS_KIWOOM_INDEX=off`면 지수도 네이버만).
같은 키 연결이 하나뿐이라 kiwoom-ticker가 우선입니다. kiwoom-ticker가 떠 있으면(`~/.config/kiwoom/ws.lock`)
sml은 키움에 접속하지 않고 네이버를 쓰고, sml이 붙어 있는 중에 kiwoom-ticker를 띄우면 sml 쪽이 물러나
네이버로 돌아갔다가 kiwoom-ticker가 끝나면 1분 안에 다시 붙습니다. 키움 지수는 sml 창 하나만 받습니다.

## kiwoom-order (키움 실계좌 조회·주문)

```bash
export KIWOOM_REAL_APP_KEY=... KIWOOM_REAL_SECRET_KEY=...   # 실전투자용 키
kiwoom-order status                        # 예수금·주문가능금액, 보유종목·평가손익, 당일 실현손익, 미체결 주문 (국내 + 미국)
kiwoom-order balance                       # 예수금·주문가능금액, 보유종목·평가손익만 짧게
kiwoom-order buy 005930 10 -p 70000 --dry-run   # 확인 화면과 보낼 요청만 (전송 안 함)
kiwoom-order buy 005930 10 -p 70000        # 지정가 매수 (-p 없으면 시장가)
kiwoom-order buy NVDA 1 -p 180.5           # 미국주식 (거래소 자동, NY:IBM처럼 지정 가능)
kiwoom-order sell 005930 all               # 매도가능수량 전부 시장가 매도
kiwoom-order sdma 005930                   # 현금으로 살 수 있는 만큼 시장가 매수 → 체결되면 보유 전량 σ 익절 지정가 매도
kiwoom-order sdma 30 NVDA 5                # 5주만, σ는 최근 30거래일로 (--take-profit 1.5sigma, --fee 0.5도 가능)
kiwoom-order cancel 0000138                # 미체결 잔량 전부 취소 (번호는 status에 나옴)
```

- 항상 실전 서버(`api.kiwoom.com`)만 씁니다. `KIWOOM_MOCK`은 무시하고, 모의투자 키면 오류로 끝납니다.
- `KIWOOM_REAL_*`이 둘 다 없으면 `KIWOOM_APP_KEY`·`KIWOOM_SECRET_KEY`를 씁니다. 시세용으로 모의투자 키를 쓰고 있다면
  그대로 두고 실전 키만 `KIWOOM_REAL_*`로 추가하면 됩니다.
- 주문·취소는 확인 화면을 보여 준 뒤 **터미널에서 직접 `y`를 입력해야** 전송됩니다. 파이프나 스크립트에서는 거부합니다.
- 지정가가 현재가와 10% 넘게 다르거나, 주문가능금액·매도가능수량을 넘으면 확인 화면에 경고가 뜹니다.
- 키움 주문에는 중복 방지 키가 없습니다. 응답 없이 끊긴 주문은 자동으로 다시 보내지 않으니, 다시 주문하기 전에
  `kiwoom-order status`와 키움 앱에서 접수 여부를 먼저 확인하세요.
- 국내 주문은 KRX로 나갑니다. `--exchange NXT`(넥스트레이드)나 `--exchange SOR`(자동 선택)로 바꿀 수 있습니다.
- 수량은 정수만 됩니다. 정정, 신용, 소수점, 조건 주문은 지원하지 않습니다.
- `sdma`(시장가 + σ 익절): `toss-order sdma`와 같은 식으로, 시장가로 사고 체결을 최대 60초 기다린 뒤 매도가능수량 전부를
  **평균단가** × (1+왕복비용) × (1+σ) 지정가로 매도합니다. 확인 `y`는 매수 전에 한 번 받습니다. toss-order와 다른 점:
  - 키움 REST API에는 조건주문이 없어 일반 지정가 매도를 냅니다. **당일만 유효**하므로 안 팔리면 다음 거래일에
    끝에 안내되는 `kiwoom-order sell <종목> all -p <매도가>`로 다시 내야 합니다.
  - 수량을 생략하거나 `all`이면 미수 없이 살 수 있는 수량(키움 '미수불가' 수량)에서 여유 1%와 비용을 남깁니다. 미국도 정수 주식만 삽니다.
  - 전액 매수가 증거금 부족으로 거절되면 상한가 기준으로 줄인 수량을 보여 주고 `y`를 한 번 더 받습니다(국내).
  - 체결을 확인하지 못하면 매도를 내지 않고 취소·매도 명령을 안내합니다. 기다리는 동안 끄면 매도가 나가지 않습니다.
- 평가손익과 당일 실현손익은 키움 계산값으로 수수료·세금을 뺀 금액입니다. 당일 실현손익은 합계와 매도한 종목별로 금액과 손익률(매입금액 대비)이 나오고,
  국내는 한국 날짜, 미국은 키움이 정한 '당일' 기준입니다. 미국 미체결은 키움이 정한 '오늘' 주문일자 것만 나옵니다.
- `status`·`balance`에서 일부 조회가 실패하면 그 칸에 실패 이유를 보여 줍니다(0원이나 '없음'으로 표시하지 않음).

## toss-order (실제 주문)

```bash
toss-order buy 005930 10 -p 70000 --dry-run    # 보낼 요청만 확인 (전송 안 함)
toss-order buy AAPL --amount 100               # 미국 시장가 금액 주문
toss-order sell AAPL --amount all              # 보유수량 전부 시장가 매도
toss-order take-profit 005930 3%               # 보유분을 평균단가 +3%에 매도 (조건주문)
toss-order sd 005930 10                        # 현재가 지정가 매수 + 체결 후 비용 빼고 +σ 수익에 자동 매도 (OTO)
toss-order sdma 005930                          # 매수가능 금액 전부 시장가 매수 → 체결되면 보유 전량 σ 익절 매도 조건주문 자동 등록
toss-order sdma 30 005930                       # 같은데 σ를 최근 30거래일로 계산 (sd도 동일, --days 30과 같음)
toss-order list  /  toss-order list --closed  /  toss-order list --cond
toss-order cancel <주문ID>
toss-order status                               # 주문 상태 실시간 모니터 + 계좌 잔고·보유종목 (화면에서 취소)
toss-order status AAPL --once                   # AAPL 주문만, 한 번 출력하고 끝
```

- 주문·취소는 확인 화면을 보여 준 뒤 **터미널에서 직접 `y`를 입력해야** 전송됩니다. 파이프나 스크립트에서는 거부합니다.
- 지정가가 현재가와 10% 넘게 다르거나 예상금액이 매수가능 금액을 넘으면 확인 화면에 경고가 뜹니다.
- 응답 없이 끊긴 주문은 자동으로 다시 보내지 않습니다. 안내된 `clientOrderId`로 `toss-order list`에서 접수 여부를 먼저 확인하세요.
- `sd`(변동성 익절): 최근 250거래일 일간 종가 수익률의 표준편차 σ만큼 **비용(수수료·세금)을 빼고** 남는 가격에
  매도 감시를 겁니다. 감시가 = 매수가 × (1+왕복비용) × (1+σ), 호가 단위로 올림. 왕복비용 기본값은 국내 0.23%,
  미국 0.2%(`--fee`로 변경). `-p`로 매수가 지정, `--take-profit 1.5sigma`로 배수 변경. 같은 σ 익절을
  `buy ... -p 가격 --take-profit sigma`, `take-profit <종목> sigma`(보유분), `strategy ... --take-profit sigma`에도 쓸 수 있습니다.
  σ는 등록할 때 한 번 계산해 고정됩니다(토스 조건주문은 절대 가격만 받음).
- `sdma`(시장가 + σ 익절): 토스 OTO는 지정가 매수만 받으므로, 시장가로 사고 체결을 최대 60초 기다린 뒤
  보유수량 전부를 **평균단가** × (1+왕복비용) × (1+σ) 지정가 매도 조건주문으로 등록합니다. 수량을 생략하거나 `all`이면
  매수가능 금액에서 여유 1%와 비용을 남기고 살 수 있는 만큼 삽니다. 확인 `y`는 매수 전에 한 번 받습니다.
  미국 종목은 소수점으로 삽니다: 수량을 생략하면 매수가능 달러 전부(매수 비용만 남김), `sdma AAPL 2.5`나
  `sdma AAPL --amount 500`도 됩니다(정규장 중에만). 체결 뒤 정수 주식은 감시가 지정가 매도, 소수점 부분은 감시가 도달 시
  시장가 매도 조건주문으로 겁니다. 토스가 소수점 조건주문을 거절하면 감시가와 직접 팔 명령을 안내합니다.
  60초 안에 체결되지 않으면(장 시작 전 등) 매도 조건주문은 걸지 않고, 체결 뒤 `take-profit <종목> sigma all`로 직접 등록하라고 안내합니다.
- `status`: 웹소켓 `personal:order` 채널로 접수·체결·취소·정정 이벤트를 실시간으로 받아 미체결 목록을 갱신하고,
  체결되면 알림음과 함께 1.5초 뒤 잔고를 다시 받습니다. 매수가능 금액(원·달러), 평가금액·투자원금·평가손익(통화별 수익률),
  보유 종목을 같이 보여 줍니다. 끊긴 동안의 이벤트는 다시 오지 않으므로 재연결할 때와 `--interval`초(기본 30)마다 REST로 맞춥니다.
  화면에서 미체결 번호를 입력하고 Enter(여러 개는 `1 3`, 전부는 `a`) → 확인 목록에서 `y`를 눌러야 취소 요청을 보냅니다.
  `r` 새로고침, `q`나 Ctrl-C 종료. 다른 toss 프로그램과 웹소켓 허브를 같이 씁니다. 터미널이 아니면 한 번만 출력합니다.
- 전체 옵션은 `toss-order --help`.

### 매매 전략: 이동평균 교차

단기 이동평균(기본 20일)이 장기 이동평균(기본 60일)을 위로 뚫으면(골든크로스) 매수, 아래로 뚫으면(데드크로스)
매도하는 전략입니다. 일봉 기준이라 하루 한 번(장 마감 후나 다음 날 장 시작 전) 직접 실행하는 용도입니다.

```bash
toss-order signal 005930                         # 20일선·60일선과 매수/매도/관망 신호 (주문 없음)
toss-order backtest 005930 --days 750            # 과거 일봉 성과를 그냥 보유했을 때와 비교 (주문 없음)
toss-order strategy 005930 10 --dry-run          # 신호대로 낼 주문만 확인
toss-order strategy 005930 10                    # 매수 신호 + 미보유 → 10주 시장가 매수
toss-order strategy AAPL --amount 200            # 미국: 매수 신호면 $200어치
toss-order strategy AAPL 3 -p 190 --take-profit 5%   # 매수 신호면 지정가 매수 + 체결 후 +5% 익절 조건주문
toss-order signal NVDA --fast 5 --slow 20        # 기간 바꾸기
```

- 매수 신호여도 이미 보유 중이면 사지 않고, 매도 신호면 보유수량 전부를 시장가로 매도합니다. 신호가 없으면 아무것도 하지 않습니다.
- 주문은 일반 주문과 같은 확인 화면을 거치고 **`y`를 직접 입력해야** 전송됩니다. 반복 실행·확인 생략 옵션은 없습니다.
- 신호는 끝난 봉으로만 계산합니다. 장중의 오늘 봉은 종가가 계속 바뀌므로 빼며, 포함하려면 `--include-today`.
- 백테스트는 신호 다음 날 시가에 전액 매수·전량 매도하고 매매마다 `--fee`(기본 0.1%)를 뺀다고 가정합니다.
- 전략 규칙과 기본값(기간·비용)은 [`src/strategy.rs`](src/strategy.rs)에 모여 있어 이 파일만 고치면 됩니다.
  백테스트도 같은 함수를 쓰므로 규칙을 바꾸면 `cargo test strategy`와 `toss-order backtest`로 바로 확인할 수 있습니다.

### 매매 전략: 볼린저 하단 매수·홀딩

N일(기본 30일) 볼린저 밴드의 하단 가격에 지정가로 사고, 산 뒤에는 팔지 않고 보유하는 전략입니다.

```bash
toss-order signal bol 30 005930                  # 밴드와 하단 매수가 (주문 없음)
toss-order backtest bol 30 NVDA --days 1000      # 하단에서 한 번 사서 보유 vs 처음부터 보유 (주문 없음)
toss-order strategy bol 30 005930 10 --dry-run   # 낼 주문만 확인
toss-order strategy bol 30 005930 10             # 미보유 → 하단 가격에 10주 지정가 매수
toss-order strategy bol 60 AAPL 3 -k 2.5         # 60일, 표준편차 2.5배
```

- 하단은 끝난 봉의 종가로 계산하고 호가 단위로 내립니다. 지정가는 당일만 유효하고 하단은 매일 바뀌므로, 체결될 때까지 거래일마다 한 번 실행합니다.
  장이 끝난 뒤 그날 종가까지 넣어 계산하려면 `--include-today`.
- 이미 보유 중이면 아무것도 하지 않고(홀딩), 같은 종목의 미체결 매수 주문이 있으면 새로 주문하지 않습니다.
- 현재가가 이미 하단보다 낮으면 지정가 주문이 현재가 근처에서 바로 체결됩니다. 손절이 없으므로 하락이 이어지면 손실도 그대로 보유합니다.
- 가격은 전략이 정하므로 `-p`, `--amount`, `--take-profit`은 받지 않습니다. 확인 화면과 `y` 입력은 다른 주문과 같습니다.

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

## 릴리스

PR마다 CI가 포맷, clippy, 테스트, 최소 Rust 버전(1.89) 컴파일, Linux·macOS 빌드를 확인합니다.
배포는 `v버전` 태그를 올리면 자동으로 됩니다.

1. `Cargo.toml`의 `version`을 올리고 `cargo check`로 `Cargo.lock`도 맞춥니다.
2. `CHANGELOG.md`의 `[Unreleased]` 내용을 `## [버전] - 날짜` 아래로 옮깁니다. 이 내용이 릴리스 노트가 됩니다.
3. PR로 `main`에 머지한 뒤 태그를 올립니다: `git tag v0.1.0 && git push origin v0.1.0`

태그와 `Cargo.toml` 버전이 다르거나, 변경 기록이 없거나, `main`에 없는 커밋이면 배포하지 않고 멈춥니다.
통과하면 Linux(x86_64)와 macOS(Apple Silicon·Intel) 압축 파일과 `SHA256SUMS`가 GitHub 릴리스에 올라갑니다.

받은 파일은 같은 폴더에서 확인합니다:

```bash
shasum -a 256 --ignore-missing -c SHA256SUMS     # Linux는 sha256sum --ignore-missing -c SHA256SUMS
```

macOS 바이너리는 Apple 공증을 받지 않았습니다. 브라우저로 받아 실행이 막히면
`xattr -d com.apple.quarantine <파일>`로 풀 수 있습니다.
