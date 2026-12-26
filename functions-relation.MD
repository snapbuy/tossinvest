# 함수 호출 관계

이 문서는 Rust 소스의 실행 진입점과 주요 함수 호출 흐름을 모듈 단위로 정리한다. 화살표 `A --> B`는 A가 B를 호출하거나 B의 결과를 받아 다음 처리를 수행함을 뜻한다. 반복 루프와 오류 처리의 세부 분기는 핵심 흐름만 표시했다.

## 프로그램 진입점

```mermaid
flowchart TD
    subgraph Ticker[ toss-ticker · src/main.rs ]
        M[main] --> D{run_command: 명령 선택}
        D -->|기본 실시간 시세| SQ[seed_quotes]
        SQ --> HC[hub::connect]
        HC --> RS[run_session]
        RS --> AM[apply_message]
        AM --> BV[box_view]
        BV --> R[render / screen]
        D -->|--rank| RR[rank::parse_args → rank::run]
        D -->|chart| CR[chart::parse_args → chart::run]
        D -->|histo| HR[histo::parse_args → histo_toss::run]
        D -->|prob| PR[prob_toss::parse_args → prob_toss::run]
        D -->|sml| SR[sml_toss::parse_args → sml_toss::run]
        D -->|frontier| FR[covcorl::parse_args → covcorl_toss::run → frontier::render]
        D -->|lasso| LS[lasso::parse_args → lasso_toss::run → lasso::report]
        D -->|bol| BOL[bol_toss::parse_args → bol_toss::run]
        D -->|sd| SDV[sd_toss::parse_args → sd_toss::run]
        D -->|watch| WR[watch::split_market → parse_args]
        WR --> WL[watch::run_local]
        WL -->|원격 조회 필요| W[watch::run]
        WR -->|pick| WP[watch::picks::run]
    end
    subgraph Order[ toss-order · src/bin/toss-order/main.rs ]
        OM[main] --> CP[cli::parse]
        CP --> V[명령·옵션 검증 및 요청 본문 생성]
        V --> API[Api::new]
        API --> OD{명령 디스패치}
        OD -->|buy / sell| OP[order::place]
        OD -->|take-profit| TP[cond::take_profit]
        OD -->|buy with TP| OTO[cond::build_oto → cond::place_oto]
        OD -->|sd / sdma| SIG[sigma::sd / sigma::sdma]
        SIG -.->|σ 계산 공유| LSIG[analytics sigma::daily_sigma]
        SDV -.-> LSIG
        OD -->|signal / strategy / backtest| STR[strategy 모듈 함수]
        OD -->|list / cancel| OL[order::list / order::cancel]
        OD -->|조건 주문 list / cancel| CL[cond::list_cond / cond::cancel_cond]
    end
    subgraph Mcp[ toss-mcp · src/bin/toss-mcp/main.rs ]
        MM[main: stdin JSON-RPC 읽기] --> SP[요청별 tokio::spawn]
        SP --> H[handle_request]
        H -->|tools/call| G{도구 이름}
        G --> Q[get_quotes]
        G --> P[get_prices]
        G --> C[get_candles]
        G --> RK[get_rankings]
        G --> B[get_balance]
        Q --> RESP[ok / err 응답]
        P --> RESP
        C --> RESP
        RK --> RESP
        B --> RESP
        RESP --> OUT[stdout writer]
    end
    subgraph Kiwoom[ kiwoom-ticker · src/bin/kiwoom-ticker/main.rs ]
        KM[main] --> KD{명령}
        KD -->|호가 시세| KR[run]
        KD -->|prob| KP[parse_prob_args → run_prob]
        KD -->|sd| KSD[parse_sd_args → run_sd]
        KD -->|ma| KMA[parse_ma_args → run_ma]
        KD -->|sml| KSM[sml::parse_args → sml::run: load → tossinvest_tui::sml::screen, 0B·FE·0J 실시간]
    end
    subgraph KiwoomOrder[ kiwoom-order · src/bin/kiwoom-order/ ]
        KOM[main] --> KOP[parse] --> KOL[login: 실전 서버 토큰] --> KOD{명령}
        KOD -->|status / balance| KOS[status::status / balance: fetch → render]
        KOD -->|buy / sell| KOO[order::order: quote → 확인 y → send]
        KOD -->|sdma| KOM2[sdma::sdma: σ 계산 → 확인 y → 매수 send → 체결 대기 → 매도 send]
        KOD -->|cancel| KOC[order::cancel: 미체결 찾기 → 확인 y → send]
    end
```

## 공통 인증·통신 호출

대부분의 토스 REST 기능은 `TokenCache`와 `toss`·`http` 모듈을 공유한다. 시간 제한(`http::client`), 오류 분류(`http::kind`), 조회 재시도(`http::with_retry`)는 네이버·야후·키움도 같은 것을 쓴다. 주문·취소 요청에는 `with_retry`를 쓰지 않는다. 웹소켓 기능은 `hub::connect`를 거쳐 가능하면 프로세스 간 로컬 허브를 재사용한다.

```mermaid
flowchart LR
    Caller[각 명령의 run / 도구 함수] -->|REST 단건| AG[toss::api_get]
    AG --> WT[toss::with_token]
    WT --> TC[TokenCache::get]
    WT -->|401| INV[TokenCache::invalidate]
    INV --> TC
    WT --> AT[toss::api_get_token]
    AT --> WR[http::with_retry]
    Caller -->|네이버·야후| GP[http::get_public]
    GP --> WR
    Caller -->|키움 조회| KR[kiwoom_rest::read]
    KR --> WR
    KR --> RP[TokenManager::request_page]
    Order[키움 주문] -->|재시도 없음| RP
    Caller -->|REST 병렬 조회| FA[toss::fetch_all]
    FA --> TC
    FA --> AT
    FA -->|401 난 항목 재조회| TC
    Caller -->|실시간 구독| HC[hub::connect]
    HC --> LC[connect_local]
    HC -->|허브 없음 / 접속 실패| HUB[try_become_hub]
    HUB --> CU[connect_url: 토스 웹소켓]
    HC -->|최종 대체 경로| CD[connect_direct]
```

## toss-ticker 기능별 주요 흐름

| 기능 | 호출 흐름 | 결과 처리 |
| --- | --- | --- |
| 기본 실시간 시세 | `main → seed_quotes → api_get / candles::fetch_daily → hub::connect → run_session` | 웹소켓 메시지를 `apply_message`로 반영하고 `box_view → book_box::book_box → screen / render → book_box::draw`로 터미널에 표시한다. 연결이 끊기면 토큰 갱신 여부를 판단하고 재연결한다. |
| 랭킹 | `main → rank::parse_args → rank::run → api_get` | 이름 보충은 `fill_names → fetch_all`, 출력은 `render`가 맡는다. 반복 모드에서는 이전 스냅샷과 `same_snapshot`을 비교한다. |
| 차트 | `main → chart::parse_args → chart::run → fetch / fetch_name` | 초기 일봉·분봉을 불러오고, 실시간 모드에서는 웹소켓 체결을 `apply_trade`로 봉에 반영한다. REST 재동기화와 `render`로 화면을 갱신한다. |
| 수익률 히스토그램 | `main → histo::parse_args → histo_toss::run → candles::fetch_daily` | `daily_returns → render`가 수익률 표본을 요약해 표시한다. |
| 목표 수익 확률 | `main → prob_toss::parse_args → prob_toss::run → candles::fetch_daily` | `prob` 모듈의 통계·표시 함수로 계산한다. 실시간 모드에서는 `connect_ws → apply_trade → screen`을 사용한다. |
| 증권시장선 | `main → sml_toss::parse_args → sml_toss::run` | `pick_symbols → fetch_names → load_all → load_group → fetch_all`로 종목·시장 자료를 준비하고 `build / build_at → render`한다. 실시간 체결은 `parse_trade`와 `apply_live`를 거쳐 화면을 갱신한다. |
| 관심종목 | `main → split_market → parse_args → run_local` | 목록 편집·조회는 로컬 경로에서 완료할 수 있다. 화면 조회는 `watch::run → Fetcher::rows`로 자료를 모으고 `build_row → sort_rows → render_table`한다. 실시간 체결은 `apply_trade`, REST 보충은 `merge_rest`가 반영한다. `pick`은 `picks::run → analyst::fetch → core picks::merge → save`로 증권사 추천 종목을 목록에 반영한다. |

### 화면 모듈의 파일 구성

큰 화면 모듈은 책임별 하위 파일로 나눈다. 계산·그리기 파일은 통신이나 터미널 상태를 쓰지 않으므로 단위 테스트로 바로 검증할 수 있다. 바깥에서는 이전처럼 `sml::build`, `watch::Tech`, `chart::render`로 쓴다.

| 모듈 | 본체에 남는 것 | 하위 파일 |
| --- | --- | --- |
| `crates/tui/src/sml.rs` | 옵션, 조회 결과 모으기, 화면 조립 | `render` 그래프·표, `keys` 키 입력. β·알파·궤적 계산은 `crates/analytics/src/sml.rs` |
| `src/watch.rs` | 목록 파일, 옵션, 시세 조회(`Fetcher`), 실행 루프 | `row` 응답 → 행·체결 반영, `picks` 증권사 추천 반영, `pick_live` 추천 표 실시간 갱신, `pick_notify` 새 추천 알림, `crates/tui/src/watch.rs` 표 그리기. RSI·이동평균 계산은 `crates/analytics/src/tech.rs` |
| `src/chart.rs` | 옵션, 봉 조회, 체결 반영, 실행 루프 | `crates/tui/src/chart.rs` 캔들·선·거래량·시간 축 그리기 |
| `crates/tui/src/quotes.rs` | 없음 (상태 `Board`는 `crates/core/src/quotes.rs`) | `render` 상자 그리기. 네이버·야후 조회와 응답 해석은 `crates/brokers/src/public/quotes.rs` |
| `crates/tui/src/`의 `prob.rs`, `bollinger.rs` | 옵션 | `render` 표 그리기. 계산은 `crates/analytics/src/`의 `prob.rs`, `bollinger.rs` |

## toss-order 주문 흐름

```mermaid
flowchart TD
    M[main] --> P[cli::parse]
    P --> CK[주문 입력 사전 검증]
    CK --> BUILD{요청 본문 생성}
    BUILD -->|일반 매수·매도| BO[order::build_order]
    BUILD -->|매수 + 익절| BC[cond::build_oto]
    BUILD -->|전략 명령| SA[strategy_args → Strat(ma-cross / bol) / fee_rate 검증]
    CK --> AUTH[load_credentials → Api::new]
    AUTH --> DISPATCH{명령 디스패치}
    BO --> DISPATCH
    BC --> DISPATCH
    DISPATCH -->|buy / sell| PLACE[order::place]
    PLACE --> DRY[print_dry_run]
    PLACE --> SEND[확인 후 API 요청]
    DISPATCH -->|σ 익절 주문| RES[cond::resolve_oto]
    RES --> PLACEOTO[cond::place_oto]
    DISPATCH -->|익절 설정·조회·취소| COND[cond 함수]
    DISPATCH -->|sd / sdma| SIG[sigma 함수]
    DISPATCH -->|signal / strategy / backtest| STR[strategy 함수]
    STR --> CORE[strategy 공용 계산]
    DISPATCH -->|주문 조회·취소| ORD[order::list / order::cancel]
```

`order::place`와 `cond::submit_cond`는 dry-run이면 요청을 출력하고, 실제 실행이면 사용자 확인 후 API를 호출하는 경로를 둔다. 본문 생성·검증은 인증 준비 단계보다 먼저 수행된다.

## toss-mcp 요청 흐름

```mermaid
sequenceDiagram
    participant C as MCP 클라이언트
    participant M as rpc::serve
    participant H as handle_request
    participant T as 도구 함수
    participant API as 인증·REST 계층
    C->>M: stdin JSON-RPC 한 줄
    Note over C,M: notifications/cancelled를 받으면 그 요청의 태스크를 멈추고 응답하지 않는다
    M->>M: JSON 파싱 후 요청별 태스크 생성
    M->>H: method, id, params 전달
    H->>T: tools/call의 도구 이름으로 선택
    T->>API: TokenCache / REST 조회
    API-->>T: 값 또는 오류
    T-->>H: Result<Value>
    H-->>M: ok 응답(content, isError)
    M-->>C: 직렬화된 JSON 한 줄
```

## 공용 도메인 모듈 의존

```mermaid
flowchart LR
    FEAT[차트·확률·히스토그램·SML·관심종목·MCP] --> CND[candles: 일봉 조회와 캔들 파싱]
    FEAT --> Q[quotes: 네이버/Yahoo 시세·환율·보드]
    FEAT --> F[fundamentals: EPS·PER 자료]
    FEAT --> SY[symbol: 국내/해외 판별·코드 정규화]
    FEAT --> P[prob: 확률 계산·표시]
    FEAT --> TX[text: 표시 폭·채움·자르기]
    ORD --> TX
    FEAT --> VA[value: 응답 값을 숫자로]
    ORD --> VA
    CND --> FI[file: 임시 파일에 쓰고 바꿔 넣기]
    ORD[toss-order 전략] --> ST[analytics::strategy: 이동평균·볼린저 하단·백테스트]
    ORD --> CND
    TICK[src/main.rs] --> BB[book_box: 호가 상자·터미널 출력]
    TICK --> CLI[cli: Ctrl-C 종료·커서 되살리기]
    LIVE[실시간 기능] --> HUB[hub: 로컬 웹소켓 허브]
    LIVE --> WS[ws: 구독 선언·오류 분류]
    AUTH[auth: 자격증명·토큰] --> HTTP[http: REST·재시도]
    AUTH --> FI
    HUB --> FI
```

표시 폭 계산·채움·자르기는 `text`, 문자열 숫자 해석은 `value`, 파일 저장은 `file` 한 곳에만 둔다. 화면이나 제공자마다 따로 만들지 않는다.

## 범위와 읽는 법

- 화살표는 직접 호출뿐 아니라 호출 결과를 이어받아 수행하는 주요 단계를 나타낸다. Rust 트레이트 구현, 라이브러리 내부 호출, 테스트 전용 헬퍼는 생략했다.
- 파일 기준으로 주요 실행 진입점은 `src/main.rs`, `src/bin/toss-order/main.rs`, `src/bin/toss-mcp/main.rs`, `src/bin/kiwoom-ticker/main.rs`, `src/bin/kiwoom-order/main.rs`다.
- 호출 흐름은 저장소 내 정적 소스 기준이다. 런타임 조건(터미널 여부, 인증 상태, 웹소켓 연결 상태)에 따라 표시된 경로 중 일부만 실행된다.
