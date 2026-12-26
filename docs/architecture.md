# 크레이트 경계

[← README](../README.md)

지금은 패키지 하나(`toss-ticker`) 안에 모든 모듈이 있습니다. 이 문서는 나눌 경계와 순서를 정한 **계획**이며, 코드는 아직 옮기지 않았습니다.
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
| `tossinvest-brokers` | 바깥에서 데이터를 가져오고 주문을 보내는 일: 토스, 키움, 공개 시세·재무(네이버·야후) | core | 계산, 화면 |
| `tossinvest-analytics` | 입력이 같으면 결과가 같은 계산 | core | 네트워크, 터미널 |
| `tossinvest-tui` | 표·차트·호가 상자를 문자열로 만들기, 화면 갱신, 키 입력 | core, analytics | 네트워크 |

- `brokers`와 `analytics`·`tui`는 서로를 모릅니다. 가져와서 계산하고 그리는 연결은 실행 파일이 합니다.
- 규칙은 각 크레이트의 `Cargo.toml` 의존성으로 지킵니다. 어기면 컴파일되지 않습니다.
- 네이버·야후는 증권사가 아니지만 "바깥에서 가져오기"라는 책임이 같아 `brokers::public`에 둡니다. 크레이트를 하나 더 만들 만큼 크지 않습니다.
- 이름에 `tossinvest-`를 붙이는 것은 `core`가 Rust 표준 크레이트와 겹치기 때문입니다.
- 실행 파일은 루트 패키지에 그대로 둡니다. 실행 파일 이름과 `target/release` 경로가 바뀌지 않습니다.

## 어디로 가는가

| 크레이트 | 지금 모듈 |
|---|---|
| core | `symbol`, `price`, `value`, `file`, `watchlist`, `order_safety`, `candles`의 `Candle`, `http`의 공통 부분, 흩어진 날짜 함수 |
| brokers | `auth`, `ws`, `live`, `hub`, `candles`의 조회·캐시, `http`의 토스 호출, `kiwoom`, `kiwoom_rest`, `quotes`의 조회, `fundamentals`·`cashflow`·`marketcap`의 조회 |
| analytics | `sigma`, `strategy`, `cluster`, `sml::calc`, 그리고 `prob`·`ma`·`bollinger`·`sd`·`covcorl`·`lasso`·`frontier`·`rsi`·`histo`의 계산 |
| tui | `text`, `cli`, `book_box`, `sml::render`, `sml::keys`, `chart::render`, `watch::table`, `quotes`의 상자, 위 계산 모듈과 재무 명령의 표 |
| 실행 파일 | 인자 해석, `*_toss.rs`, `watch`·`chart`의 실행 흐름, `toss-order`·`kiwoom-order`·`toss-mcp` |

## 먼저 풀 것

크레이트끼리는 서로 의존할 수 없으므로, 파일을 옮기기 전에 지금 모듈 안에서 아래를 끊습니다.

| 지금 | 끊는 방법 |
|---|---|
| `http` ↔ `auth`: 공통 계층이 토스 `TokenCache`를 앎 | 토스 호출(`api_get*`, `with_token`, `fetch_all`, `fetch_names`)을 토스 모듈로 옮김 |
| `http` ↔ `kiwoom`: `http::kind`가 `kiwoom::Rejected`를 앎 | 실패 종류를 담는 공통 오류 자료형을 core에 두고 키움이 그것으로 바꿔 돌려줌 |
| `kiwoom_rest` → `prob`, `strategy`: 조회가 분석 모듈의 날짜 함수를 씀 | `market_offset`, `ymd`를 core 날짜 모듈로 |
| `order_safety` → `kiwoom`: `civil` 날짜 함수 | 같은 날짜 모듈로 |
| `sml` → `quotes`: 그래프가 조회 모듈의 화면 함수를 씀 | `quotes`를 조회와 상자 그리기로 나눔 |
| `sd`·`ma`·`bollinger`·`prob`: 계산과 표가 한 파일 | 계산과 표를 나눔 |

`kiwoom` ↔ `kiwoom_rest`, `live` ↔ `hub`도 서로 부르지만 같은 크레이트에 들어가므로 그대로 둡니다.

## 순서

한 단계가 PR 하나입니다. 옮기는 PR에서는 동작을 바꾸지 않습니다.

1. [ ] 위 "먼저 풀 것" (파일 이동 없음, 필요하면 PR을 더 나눔)
2. [ ] 워크스페이스로 바꾸고 `core` 분리
3. [ ] `brokers` 분리
4. [ ] `analytics` 분리
5. [ ] `tui` 분리
6. [ ] 루트 `src/lib.rs`의 재내보내기 제거

2~5단계에서는 루트 `src/lib.rs`가 옮긴 모듈을 다시 내보내서 `toss_ticker::…` 경로가 그대로 동작합니다. 그래서 한 단계에서
호출하는 쪽까지 모두 고치지 않아도 됩니다.

2단계에서 함께 고칠 설정:

- `ci.yml`: `clippy`, `test`, `check`에 `--workspace`. 없으면 루트 패키지만 검사해 새 크레이트의 테스트가 조용히 빠집니다.
- `Dockerfile`과 `.dockerignore`: `crates/`를 복사하고 허용
- 의존성 버전은 `[workspace.dependencies]` 한 곳에. 버전과 `rust-version`은 `release.yml`과 `ci.yml`이 루트 `Cargo.toml`의 `[package]`에서 읽으므로 그 자리에 둡니다.
