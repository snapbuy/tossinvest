# toss-ticker 명령 상세

[← README](../README.md)

토스증권 시세 화면과 분석 명령입니다. 각 모드의 옵션은 `--help`로 볼 수 있습니다.
연결이 끊기거나 허브 안내가 뜨면 [웹소켓 허브와 장애 대응](websocket.md)을 보세요.

## 명령

```bash
toss-ticker 005930 AAPL                # 실시간 호가 상자, kiwoom-ticker와 같은 양식 (생략하면 관심종목)
toss-ticker watch add 005930 TSLA      # 관심종목 추가 / watch rm, list, clear
toss-ticker watch                      # 관심종목 실시간 표 (EPS·PER 네이버 증권 기준, MA(5)·MA(30)·RSI(14)·RSI(30)·현재가·등락률 열, RSI는 200일선 위 빨강·아래 파랑)
toss-ticker watch kr                   # 위와 같음 (기본 국내 시가총액 상위 30, watch kr add/rm으로 수정, reset으로 되돌림)
toss-ticker watch us                   # 미국 시가총액 상위 30종목 (watch us add/rm으로 수정, reset으로 되돌림)
toss-ticker watch pick                 # 국내외 증권사 추천 종목으로 관심종목 자동 편집 (--dry-run 미리 보기, 아래 설명)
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
toss-ticker rev 005930                 # 기업 매출 성장: 연간·분기 매출과 성장률·영업이익률, 막대, 연평균 성장률 요약 (야후 파이낸스 기준, 토스 키 없이 됨)
toss-ticker inc 005930                 # 손익계산서 추이: 매출·원가·판관비·영업이익·세전이익·순이익과 이익률, 연간·분기 (야후 파이낸스 기준, 토스 키 없이 됨)
toss-ticker bal 005930                 # 대차대조표 요약: 자산·부채·자본 연간·분기, 부채비율·유동비율·순현금 (야후 파이낸스 기준, 토스 키 없이 됨)
toss-ticker fds 005930                 # 재무 요약: 위 재무 명령(cash·cpx·np·rev·inc·bal)의 핵심과 PER·PBR·PSR·FCF 수익률을 한 화면에 (야후 파이낸스 기준, 토스 키 없이 됨)
toss-ticker sml 005930 AAPL            # 증권시장선(베타 vs 수익률)
toss-ticker alpha                      # 젠센 알파 표, 알파 큰 순 (sml과 같은 계산, alpha kr|us, alpha 100 NVDA = 100거래일)
toss-ticker cov 005930, 000660         # 종목 간 일간 수익률 공분산 표 (단위 %², 대각선은 분산, 기본 250거래일)
toss-ticker corl 005930, 000660, NVDA  # 종목 간 상관계수 표 (corl 20 …이면 20거래일, corl 10 20 60 …이면 기간마다 표 하나씩, 함께 거래한 날짜만 사용, 3종목 이상이면 같이 움직이는 종목끼리 묶어 정렬하고 묶음 목록을 표시)
toss-ticker corl --kr --top 20         # 국내 시가총액 상위 20종목 상관계수 (--us --top 30이면 미국 상위 30, 최대 100, 네이버 증권 순위, cov도 같음)
toss-ticker frontier --us --top 20     # 효율적 투자선 그래프와 최대샤프·최소위험 비중 (종목 나열·기간·--kr/--us --top은 corl과 같음, --rf 무위험수익률)
toss-ticker lasso 005930                # 라쏘 회귀로 삼성전자의 하루 등락을 설명하는 종목 고르기 (후보: 시가총액 상위 30, lasso NVDA AMD MU …이면 적은 후보, --top 50, lasso 120 …이면 120거래일)
toss-ticker --rank KR gainers          # 시장 순위
```

## 증권사 추천 종목 자동 반영

`toss-ticker watch pick`은 네이버 증권에서 증권사 의견을 받아 관심종목을 고칩니다.
터미널에서는 표를 띄워 둔 채 현재가와 여력을 토스 실시간 체결로 갱신합니다(Ctrl-C로 끝냄). 순위와 목표가는 실행할 때 받은 값입니다.
`--once`이거나 파이프·예약 실행이거나 토스 키가 없으면 한 번만 출력하고 끝냅니다. 이때 현재가는 네이버 증권 기준입니다.
`watch kr pick`, `watch us pick`이면 그 목록만, 생략하면 둘 다 고칩니다.

| 목록 | 추천 기준 | 순서 |
|---|---|---|
| 국내 | 최근 30일 종목분석 리포트에서 증권사 2곳 이상이 매수 의견 (증권사마다 의견이 있는 최근 리포트 하나만) | 매수 의견 증권사가 많은 순 |
| 미국 | 시가총액 상위 100종목 중 월가 애널리스트 평균 의견 4.0점(5점 만점, 4가 매수) 이상 | 평균 의견이 높은 순 |

둘 다 평균 목표가가 현재가보다 15% 이상 높은 종목만, 목록마다 상위 10종목(`--top N`, 최대 30)을 씁니다. 순서가 같으면 목표가 여력이 큰 순입니다.
여력이 150%를 넘으면 주식 분할 등으로 목표가 기준이 어긋난 것으로 보고 뺍니다. 네이버에는 미국 종목의 증권사별 리포트가 없어 평균만 씁니다.
평균 의견이 정확히 만점(5.0)인 미국 종목은 의견을 낸 곳이 아주 적은 값으로 보고 뺍니다.

- 직접 `add`한 종목은 지우지 않습니다. `pick`이 넣은 종목만 추천에서 빠지면 지웁니다.
- `rm`으로 뺀 종목은 다시 추천돼도 넣지 않습니다. 다시 `add`하면 풀립니다.
- 조회에 실패하거나 추천이 하나도 없으면 관심종목을 그대로 둡니다.
- 자동으로 넣은 종목은 관심종목 파일 옆 `watchlist-picks`, `watchlist-us-picks`에 기록합니다. `clear`와 `reset`은 이 기록도 지웁니다.

### 새 추천 종목을 메일로 받기

`--on-new 프로그램`을 붙이면 새로 추천된 종목이 있을 때만 종목과 출처(국내는 증권사·리포트 제목·링크, 미국은 네이버 증권의 평균 의견 페이지)를
그 프로그램의 표준 입력으로 넘깁니다. 첫 줄이 제목입니다. `--dry-run`과 함께 쓰면 넘길 내용만 출력합니다.

- 전에 추천된 적이 없거나 추천에서 빠진 지 14일이 넘은 종목을 새 추천으로 봅니다. 처음 실행하면 전체가 새 추천입니다.
- 이미 관심종목에 있거나 `rm`으로 뺀 종목도 새로 추천되면 알립니다.
- 프로그램이 실패하면 기록하지 않고 다음 실행에서 다시 알립니다. 기록은 관심종목 파일 옆 `watchlist-notified`, `watchlist-us-notified`에 둡니다.

macOS에서는 `scripts/mail-self.sh`가 본인 Gmail에서 본인에게 메일을 보냅니다. [앱 비밀번호](https://myaccount.google.com/apppasswords)를 만들어
키체인에 한 번 넣습니다(실행하면 비밀번호를 묻습니다). 주소와 비밀번호는 키체인에만 두고 파일에 적지 않습니다.

```bash
security add-generic-password -U -s toss-ticker-mail -a 본인주소@gmail.com -w
printf '시험 메일\n\n본문\n' | scripts/mail-self.sh        # 발송 시험
toss-ticker watch pick --on-new /절대경로/scripts/mail-self.sh
```

### 매일 자동 실행

매일 자동으로 돌리려면 `crontab -e`에 넣습니다 (평일 아침 8시, 경로는 실제 위치로):

```
0 8 * * 1-5 /경로/toss-ticker watch pick >> $HOME/.config/toss/pick.log 2>&1
```

실시간 표는 추천 종목마다 구독 1건을 쓰며, `watch`에 있는 종목과 겹치면 따로 세지 않습니다.
관심종목은 국내와 미국을 합쳐 최대 90개입니다. 웹소켓 [구독 한도](websocket.md#토스-연결과-허브)(합계 100건)에 여유를 둔 값입니다.
`add`는 90개를 넘으면 거절하고, `pick`은 국내부터 90개가 찰 때까지만 넣습니다. 파일을 직접 고쳐 90개를 넘겼다면 아무것도 지우지 않고 추천만 더 넣지 않습니다.
호가 화면(`toss-ticker`)까지 함께 켜면 종목당 구독이 더 들어 90개 안이어도 한도를 넘을 수 있습니다.

## 일봉 캐시

`sml`·`alpha`·`prob`·`histo`·`sd`·`rsi`·`ma`·`bol`·`cov`·`corl`·`frontier`·`lasso`와 `toss-order` 신호·백테스트는 받은 일봉을 `~/.cache/tossinvest/daily`에 두고, 다음 실행부터는 종목마다 최근 10개 봉만 받아 붙입니다
(수정주가가 바뀌어 겹치는 봉 종가가 다르면 전부 다시 받음). 다른 폴더는 `TOSS_CANDLE_CACHE=경로`, 끄려면 `TOSS_CANDLE_CACHE=off`.
일봉 요청은 토스 한도(초당 20회) 아래인 초당 18회로 간격을 맞춰 보내 429 대기가 생기지 않게 합니다.
