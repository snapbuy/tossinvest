# 크레이트 경계

[← README](../README.md)

크레이트를 하나씩 나누는 중입니다. 지금은 `crates/`에 `core`, `brokers`, `analytics`, `tui`가 있고, 루트 패키지 `toss-ticker`에는 실행 파일과 임시 재내보내기만 남아 있습니다.
단계를 마칠 때마다 아래 [순서](#순서)를 갱신합니다.

## 경계

```
실행 파일 (toss-ticker, toss-order, kiwoom-ticker, kiwoom-order, toss-mcp)
   ├── tui ──────── analytics ──┐
   └── brokers ─────────────────┴── core
```

| 크레이트 | 맡는 일 | 쓸 수 있는 것 | 넣지 않는 것 |
|---|---|---|---|
| `tossinvest-core` | 공통 자료형과 규칙: 일봉, 종목코드, 호가 단위, 날짜, HTTP 공통 계층, 주문 안전 규칙, 관심종목 | 없음 | 특정 증권사 주소·응답 형식 |
| `tossinvest-brokers` | 바깥에서 데이터를 가져오고 주문을 보내는 일: 토스, 키움, 공개 시세·재무(네이버·야후) | core | `symbol`, `price`, `value`, `file`, `date`, `http`, `watchlist`, `order_safety`, `order_lookup`, `candle`, `finance`(재무 자료형), `quotes`(상태만) |
| `tossinvest-analytics` | 입력이 같으면 결과가 같은 계산 | core | `symbol`, `price`, `value`, `file`, `date`, `http`, `watchlist`, `order_safety`, `order_lookup`, `candle`, `finance`(재무 자료형), `quotes`(상태만) |
| `tossinvest-tui` | 표·차트·호가 상자를 문자열로 만들기, 화면 갱신, 키 입력 | core, analytics | 네트워크 |

- `brokers`와 `analytics`·`tui`는 서로를 모릅니다. 가져와서 계산하고 그리는 연결은 실행 파일이 합니다.
- 규칙은 각 크레이트의 `Cargo.toml` 의존성으로 지킵니다. 어기면 컴파일되지 않습니다.
- 예외로 `tui`의 테스트만 `brokers`를 씁니다(`dev-dependencies`). 실제 응답 모양을 해석해 그린 표를 확인하기 위해서이고, 배포되는 코드에는 들어가지 않습니다.
- 네이버·야후는 증권사가 아니지만 "바깥에서 가져오기"라는 책임이 같아 `brokers::public`에 둡니다. 크레이트를 하나 더 만들 만큼 크지 않습니다.
- 이름에 `tossinvest-`를 붙이는 것은 `core`가 Rust 표준 크레이트와 겹치기 때문입니다.
- 실행 파일은 루트 패키지에 그대로 둡니다. 실행 파일 이름과 `target/release` 경로가 바뀌지 않습니다.

## 어디로 가는가

| 크레이트 | 모듈 |
|---|---|
| core | `symbol`, `price`, `value`, `file`, `date`, `http`, `watchlist`, `order_safety`, `order_lookup`, `candle`, `finance`(재무 자료형), `quotes`(상태만) |
| brokers | `auth`, `ws`, `live`, `hub`, `toss`, `candles`, `kiwoom`, `kiwoom_rest`, `public::{naver, yahoo, marketcap, quotes}` |
| analytics | `sigma`, `strategy`, `bollinger`, `prob`, `sml`, `returns`(공통 거래일 수익률·상관), `cluster`, `lasso`, `frontier`, `histo`, `tech`(RSI·이동평균) |
| tui | `text`, `cli`, `book_box`, `quotes`(그리기), `sml`, `chart`(그리기), `watch`(표), `finance`(재무 명령), 그리고 `prob`·`ma`·`bollinger`·`sd`·`covcorl`·`frontier`·`cluster`·`lasso`·`histo`·`rsi`·`alpha`·`valuation`의 옵션과 표 |
| 실행 파일 | 가져와서 계산하고 출력하는 실행 흐름: `*_toss.rs`, `finance.rs`, `alpha`, `chart`, `watch`, `rank`, 그리고 `toss-order`·`kiwoom-order`·`toss-mcp`·`kiwoom-ticker` |

## 먼저 푼 것

크레이트끼리는 서로 의존할 수 없으므로, 파일을 옮기기 전에 지금 모듈 안에서 물린 곳을 끊었습니다.

- 네트워크: `http`는 토스·키움을 모릅니다. 토스 조회는 `toss`, 날짜와 장 시간은 `date`로 나눴습니다.
- 시세 상자: `quotes`는 상태, `public::quotes`(`brokers`)는 조회, `quotes::render`는 그리기입니다. 조회와 그리기는 서로를 모릅니다.
- 계산과 표: `prob`과 `bollinger`의 계산과 그리기를 나눴고, `ma`와 `sd`에는 옵션과 표만 남기고 계산을 `strategy`와 `sigma`로 옮겼습니다.

`kiwoom` ↔ `kiwoom_rest`, `live` ↔ `hub`, `auth`·`toss`는 서로 부르지만 같은 크레이트에 들어가므로 그대로 둡니다.
`toss-ticker`만 쓰는 `covcorl`·`lasso`·`frontier`·`rsi`·`histo`·`alpha`는 공용 모듈이 이들에 기대지 않으므로 4단계에서 계산을, 5단계에서 표를 옮깁니다.

## 순서

한 단계가 PR 하나입니다. 옮기는 PR에서는 동작을 바꾸지 않습니다.

1. [x] 서로 물린 모듈 끊기 (파일 이동 없음)
2. [x] 워크스페이스로 바꾸고 `core` 분리
3. [x] `brokers` 분리
4. [x] `analytics` 분리
5. [x] `tui` 분리
6. [ ] 루트 `src/lib.rs`의 재내보내기 제거

2~5단계에서는 루트 `src/lib.rs`가 옮긴 모듈을 다시 내보내서 `toss_ticker::…` 경로가 그대로 동작합니다. 그래서 한 단계에서
호출하는 쪽까지 모두 고치지 않아도 됩니다.

크레이트를 추가할 때는 루트 `Cargo.toml`의 `[workspace.dependencies]`와 `default-members`에도 넣습니다. `default-members`에 있어야
옵션 없는 `cargo test`가 그 크레이트까지 검사합니다. 배포 버전은 루트 `[package]`에만 둡니다(`release.yml`이 거기서 읽음).
