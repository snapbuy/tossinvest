//! 토스증권 실시간 시세 MCP 서버 (stdio 전송)
//!
//! Claude 같은 MCP 클라이언트가 이 바이너리를 자식 프로세스로 실행하고,
//! stdin/stdout으로 줄 단위 JSON-RPC 2.0 메시지를 주고받는다.
//! ⚠ stdout은 프로토콜 전용 채널이므로 로그는 반드시 stderr로만 출력할 것.
//!
//! 제공 도구:
//!   get_prices { codes: [...] }  (최대 200)
//!     → REST GET /api/v1/prices. 즉시 응답, 장 마감 후엔 마지막 가격.
//!   get_candles { code, interval?: 1d|1m, count?: 1~200, before?, adjusted? }
//!     → REST GET /api/v1/candles. OHLCV (종가·추이), 최신 봉이 첫 요소.
//!   get_rankings { market: KR|US, type?, duration?, count?: 1~100, exclude_caution? }
//!     → REST GET /api/v1/rankings. 거래량·거래대금·급등락 순위.
//!   get_balance { account_seq?, symbol? }
//!     → REST /api/v1/accounts + /holdings + /buying-power(KRW·USD). 읽기 전용, 주문 기능 없음.
//!   get_quotes { codes: ["005930", "AAPL", ...], wait_secs?: 1~30 }
//!     → 웹소켓으로 잠깐 구독해서 종목별 최신 체결/호가를 받아 돌려준다.
//!       대기 시간 안에 안 온 종목은 REST(/prices, /orderbook)로 보충.
//!
//! 자격증명: TOSS_CLIENT_ID / TOSS_CLIENT_SECRET 환경변수, 없으면 ~/.config/toss/credentials
//! (또는 $TOSS_CREDENTIALS_FILE) 파일에서 읽음. Claude 데스크톱 앱처럼 셸 환경을 물려주지 않는
//! 클라이언트에서도 동작하도록.

use std::{collections::BTreeMap, sync::Arc, time::Duration};

use anyhow::{anyhow, bail, Result};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    sync::{mpsc, Mutex},
    time::{timeout_at, Instant},
};
use tokio_tungstenite::tungstenite::Message;
use toss_ticker::{
    declaration, load_credentials, normalize_code, with_commas, TokenCache, API_BASE, MAX_SUBS_PER_CONN,
};

const SERVER_NAME: &str = "toss-invest";
const SUPPORTED_VERSIONS: &[&str] = &["2025-06-18", "2025-03-26", "2024-11-05"];
const DEFAULT_WAIT_SECS: u64 = 5;
const MAX_WAIT_SECS: u64 = 30;
const MAX_PRICE_SYMBOLS: usize = 200; // GET /api/v1/prices 다건 조회 한도
const DEFAULT_CANDLES: u64 = 30;
const DEFAULT_RANKINGS: u64 = 20;
const RANKING_TYPES: &[&str] = &[
    "MARKET_TRADING_VOLUME",
    "MARKET_TRADING_AMOUNT",
    "TOP_GAINERS",
    "TOP_LOSERS",
    "TOSS_SECURITIES_TRADING_VOLUME",
    "TOSS_SECURITIES_TRADING_AMOUNT",
];
const RANKING_DURATIONS: &[&str] = &["realtime", "1d", "1w", "1mo", "3mo", "6mo", "1y"];

/// 토큰 캐시는 도구 호출 사이에 공유 (환경변수가 없으면 None → 호출 시 에러 안내)
type SharedAuth = Arc<Mutex<Option<TokenCache>>>;

// ───────────────────────── 인증 / REST ─────────────────────────

/// 캐시된 토큰 반환. 시작 시 자격증명이 없었더라도 그 사이 파일이 생겼을 수 있으니 매번 재시도.
async fn token(auth: &SharedAuth) -> Result<String> {
    let mut guard = auth.lock().await;
    if guard.is_none() {
        let (id, secret) = load_credentials()?;
        *guard = Some(TokenCache::new(id, secret));
    }
    guard.as_mut().expect("방금 채움").get().await
}

/// `failed` 토큰이 401을 받았을 때. 동시에 도는 다른 요청이 이미 새 토큰을 받아 뒀으면 그건 그대로 둔다
async fn invalidate(auth: &SharedAuth, failed: &str) {
    if let Some(c) = auth.lock().await.as_mut() {
        c.invalidate_token(failed);
    }
}

/// 공유 캐시를 복제한 캐시 (오래 걸리는 웹소켓 연결 동안 공유 잠금을 쥐지 않으려고)
async fn fork_auth(auth: &SharedAuth) -> Result<TokenCache> {
    token(auth).await?; // 자격증명 로드 + 유효 토큰 채움
    Ok(auth.lock().await.as_ref().expect("token()이 채움").fork())
}

fn http() -> &'static reqwest::Client {
    static CLIENT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder().timeout(Duration::from_secs(10)).build().expect("reqwest 클라이언트 생성")
    })
}

/// REST GET → 성공 envelope의 `result`. 401이면 토큰을 버리고 한 번만 재시도.
async fn api_get(auth: &SharedAuth, path: &str, query: &[(&str, &str)]) -> Result<Value> {
    api_get_as(auth, path, query, None).await
}

/// 계좌 컨텍스트 API용: `X-Tossinvest-Account: <accountSeq>` 헤더를 붙인다.
async fn api_get_as(auth: &SharedAuth, path: &str, query: &[(&str, &str)], account: Option<i64>) -> Result<Value> {
    for attempt in 0..2 {
        let tok = token(auth).await?;
        let mut req = http().get(format!("{API_BASE}{path}")).query(query).bearer_auth(&tok);
        if let Some(seq) = account {
            req = req.header("X-Tossinvest-Account", seq.to_string());
        }
        let resp = req.send().await.map_err(|e| anyhow!("{path} 요청 실패: {e}"))?;
        let status = resp.status();
        if status.as_u16() == 401 && attempt == 0 {
            invalidate(auth, &tok).await;
            continue;
        }
        let body = toss_ticker::read_body(resp).await;
        if !status.is_success() {
            match status.as_u16() {
                403 => bail!("403: 허용 IP 미등록 (WTS > Open API > 허용 IP 관리 확인)"),
                429 => bail!("429: 요청 한도 초과, 잠시 후 다시 시도하세요"),
                _ => bail!("{path} 실패: HTTP {status} {body}"),
            }
        }
        let v: Value = serde_json::from_str(&body).map_err(|e| anyhow!("{path} 응답 파싱 실패: {e}"))?;
        return Ok(v["result"].clone());
    }
    bail!("인증 실패 (401)")
}

/// 종목별 현재가(장 마감 후엔 마지막 가격) — GET /api/v1/prices, 최대 200종목 1회 호출
async fn fetch_prices(auth: &SharedAuth, codes: &[String]) -> Result<BTreeMap<String, Value>> {
    let mut out = BTreeMap::new();
    for chunk in codes.chunks(MAX_PRICE_SYMBOLS) {
        let symbols = chunk.join(",");
        let result = api_get(auth, "/api/v1/prices", &[("symbols", &symbols)]).await?;
        for item in result.as_array().into_iter().flatten() {
            if let Some(sym) = item["symbol"].as_str() {
                out.insert(normalize_code(sym), item.clone());
            }
        }
    }
    Ok(out)
}

async fn fetch_orderbook(auth: &SharedAuth, code: &str) -> Result<Value> {
    api_get(auth, "/api/v1/orderbook", &[("symbol", code)]).await
}

fn parse_codes(args: &Value) -> Result<Vec<String>> {
    let mut codes: Vec<String> = args["codes"]
        .as_array()
        .ok_or_else(|| anyhow!("`codes`(문자열 배열)가 필요합니다"))?
        .iter()
        .filter_map(|c| c.as_str())
        .map(normalize_code)
        .filter(|c| !c.is_empty())
        .collect();
    codes.sort();
    codes.dedup();
    if codes.is_empty() {
        bail!("`codes`가 비어 있습니다");
    }
    Ok(codes)
}

// ───────────────────────── 도구 ─────────────────────────

fn tool_list() -> Value {
    json!({
        "tools": [{
            "name": "get_prices",
            "title": "토스증권 현재가 조회 (REST)",
            "description": "토스증권 Open API REST로 종목의 현재가(lastPrice, timestamp, currency)를 즉시 조회합니다. \
                            장 마감 후·휴장일에도 마지막 가격(종가)을 돌려줍니다. 호가가 필요 없고 가격만 \
                            빨리 알고 싶을 때 사용. 국내는 6자리 코드, 해외는 티커. 최대 200종목.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "codes": {
                        "type": "array",
                        "items": { "type": "string" },
                        "minItems": 1,
                        "maxItems": MAX_PRICE_SYMBOLS,
                        "description": "종목코드 목록. 국내 6자리 숫자 또는 해외 티커"
                    }
                },
                "required": ["codes"]
            },
            "annotations": { "readOnlyHint": true, "openWorldHint": true }
        }, {
            "name": "get_candles",
            "title": "토스증권 캔들(OHLCV) 조회",
            "description": "토스증권 Open API REST로 종목의 캔들(시가·고가·저가·종가·거래량)을 조회합니다. \
                            종가, 전일 대비 등락, 최근 N일 추이를 볼 때 사용. 최신 봉이 배열 첫 요소. \
                            더 과거는 응답의 nextBefore를 before로 넘겨 이어서 조회.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "code": {
                        "type": "string",
                        "description": "종목코드 1개. 국내 6자리 숫자 또는 해외 티커"
                    },
                    "interval": {
                        "type": "string",
                        "enum": ["1d", "1m"],
                        "description": "봉 단위: 1d(일봉, 기본) 또는 1m(분봉)"
                    },
                    "count": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": 200,
                        "description": format!("봉 개수. 기본 {DEFAULT_CANDLES}")
                    },
                    "before": {
                        "type": "string",
                        "description": "이 시각 이전(포함) 봉만. ISO 8601 (예: 2026-12-01T00:00:00+09:00)"
                    },
                    "adjusted": {
                        "type": "boolean",
                        "description": "수정주가 적용 여부. 기본 true"
                    }
                },
                "required": ["code"]
            },
            "annotations": { "readOnlyHint": true, "openWorldHint": true }
        }, {
            "name": "get_rankings",
            "title": "토스증권 주식 랭킹 조회",
            "description": "토스증권 Open API REST로 시장별 주식 랭킹(최대 100위)을 조회합니다. \
                            거래량·거래대금 상위, 급상승·급하락 종목을 볼 때 사용. \
                            미국 프리마켓/애프터마켓 중에도 realtime으로 조회 가능. \
                            changeRate는 소수비율(0.0125 = 1.25%). TOP_GAINERS/TOP_LOSERS는 realtime 미지원. \
                            tradingAmount(거래대금)는 미국 종목도 원화 환산값으로 내려옴.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "type": {
                        "type": "string",
                        "enum": RANKING_TYPES,
                        "description": "MARKET_TRADING_VOLUME(시장 거래량, 기본) / MARKET_TRADING_AMOUNT(시장 거래대금) / \
                                        TOP_GAINERS(급상승) / TOP_LOSERS(급하락) / \
                                        TOSS_SECURITIES_TRADING_VOLUME·AMOUNT(토스증권 체결 기준)"
                    },
                    "market": {
                        "type": "string",
                        "enum": ["KR", "US"],
                        "description": "KR(국내) 또는 US(미국)"
                    },
                    "duration": {
                        "type": "string",
                        "enum": RANKING_DURATIONS,
                        "description": "집계 기간. 기본 realtime (TOP_GAINERS/LOSERS면 기본 1d)"
                    },
                    "count": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": 100,
                        "description": format!("조회 수. 기본 {DEFAULT_RANKINGS}")
                    },
                    "exclude_caution": {
                        "type": "boolean",
                        "description": "투자 유의 종목 제외. 기본 false"
                    }
                },
                "required": ["market"]
            },
            "annotations": { "readOnlyHint": true, "openWorldHint": true }
        }, {
            "name": "get_balance",
            "title": "토스증권 계좌 잔고 조회",
            "description": "내 종합매매 계좌의 잔고를 조회합니다(읽기 전용). 계좌별로 \
                            현금 매수가능금액(KRW·USD, 미수 미발생 기준)과 보유 주식 요약\
                            (투자원금·평가금액·손익·일간손익, 통화별 합산)과 종목별 내역을 돌려줍니다. \
                            금액은 문자열 decimal(원화 금액은 천 단위 콤마 포함), rate는 소수비율(0.15 = 15%). 계좌번호는 끝 4자리만 표시. \
                            요약 profitLoss의 rateByCurrency는 통화별 손익/투자원금으로 직접 계산한 수익률. \
                            한 통화만 보유하면 rate·rateAfterCost도 그 값이며, 토스가 준 원래 값\
                            (원화 환산 기준으로 보임, 환율 변동 포함)은 tossRate·tossRateAfterCost에 있음. \
                            여러 통화를 보유하면 rate는 토스 원래 값 그대로.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "account_seq": {
                        "type": "integer",
                        "description": "특정 계좌만 조회(accountSeq). 생략하면 전체 계좌"
                    },
                    "symbol": {
                        "type": "string",
                        "description": "특정 종목만 보유내역 조회 (국내 6자리 코드 또는 해외 티커)"
                    }
                }
            },
            "annotations": { "readOnlyHint": true, "openWorldHint": true }
        }, {
            "name": "get_quotes",
            "title": "토스증권 실시간 시세 조회",
            "description": "토스증권 Open API 웹소켓으로 종목의 최신 체결가(price, volume, timestamp, currency)와 \
                            호가(asks/bids)를 조회합니다. 국내 종목은 6자리 코드(예: 005930 삼성전자), \
                            해외 종목은 티커(예: AAPL)를 사용합니다. 국내·해외 혼합 가능. \
                            대기 시간 안에 실시간 데이터가 오지 않은 종목(장 마감 등)은 REST로 마지막 가격과 \
                            호가 스냅샷을 대신 채웁니다(source: \"rest\").",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "codes": {
                        "type": "array",
                        "items": { "type": "string" },
                        "minItems": 1,
                        "maxItems": MAX_SUBS_PER_CONN / 2,
                        "description": "종목코드 목록. 국내 6자리 숫자 또는 해외 티커"
                    },
                    "wait_secs": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": MAX_WAIT_SECS,
                        "description": format!("데이터를 기다릴 최대 시간(초). 기본 {DEFAULT_WAIT_SECS}")
                    }
                },
                "required": ["codes"]
            },
            "annotations": { "readOnlyHint": true, "openWorldHint": true }
        }]
    })
}

#[derive(Default)]
struct Snapshot {
    trade: Option<Value>,
    orderbook: Option<Value>,
    /// 서버가 거부한 구독 (기다리지 않고 REST로 보충)
    trade_rejected: bool,
    orderbook_rejected: bool,
}

impl Snapshot {
    /// 웹소켓으로 더 기다릴 데이터가 남았는지
    fn waiting(&self) -> bool {
        (self.trade.is_none() && !self.trade_rejected) || (self.orderbook.is_none() && !self.orderbook_rejected)
    }
}

/// 거부된 구독 하나를 반영한다. target 예: "trade:kr:005930" → 그 종목의 체결만 거부로 표시.
/// 종류를 알 수 없으면 체결·호가 둘 다 거부로 본다. 종목은 응답에서 빼지 않는다 (REST로 보충).
fn apply_rejection(snaps: &mut BTreeMap<String, Snapshot>, target: &str) {
    let parts: Vec<&str> = target.split(':').collect();
    let (kind, code) = match parts.as_slice() {
        [kind, _, code] => (Some(*kind), *code),
        [.., code] => (None, *code),
        [] => return,
    };
    let Some(s) = snaps.get_mut(&normalize_code(code)) else { return };
    match kind {
        Some("trade") => s.trade_rejected = true,
        Some("orderbook") => s.orderbook_rejected = true,
        _ => {
            s.trade_rejected = true;
            s.orderbook_rejected = true;
        }
    }
}

async fn get_prices(auth: &SharedAuth, args: &Value) -> Result<Value> {
    let codes = parse_codes(args)?;
    if codes.len() > MAX_PRICE_SYMBOLS {
        bail!("한 번에 최대 {MAX_PRICE_SYMBOLS}종목까지 조회할 수 있습니다");
    }
    let prices = fetch_prices(auth, &codes).await?;
    let missing: Vec<&String> = codes.iter().filter(|c| !prices.contains_key(*c)).collect();
    let mut out = json!({ "prices": prices });
    if !missing.is_empty() {
        out["not_found"] = json!(missing);
    }
    Ok(out)
}

async fn get_candles(auth: &SharedAuth, args: &Value) -> Result<Value> {
    let code = normalize_code(args["code"].as_str().ok_or_else(|| anyhow!("`code`(문자열)가 필요합니다"))?);
    if code.is_empty() {
        bail!("`code`가 비어 있습니다");
    }
    let interval = args["interval"].as_str().unwrap_or("1d");
    if !matches!(interval, "1d" | "1m") {
        bail!("`interval`은 1d 또는 1m만 가능합니다");
    }
    let count = args["count"].as_u64().unwrap_or(DEFAULT_CANDLES).clamp(1, 200).to_string();
    let adjusted = args["adjusted"].as_bool().unwrap_or(true).to_string();

    let mut query = vec![
        ("symbol", code.as_str()),
        ("interval", interval),
        ("count", count.as_str()),
        ("adjusted", adjusted.as_str()),
    ];
    if let Some(b) = args["before"].as_str().filter(|s| !s.is_empty()) {
        query.push(("before", b)); // reqwest가 `+`를 %2B로 인코딩
    }
    let mut out = api_get(auth, "/api/v1/candles", &query).await?;
    out["symbol"] = json!(code);
    out["interval"] = json!(interval);
    Ok(out)
}

async fn get_rankings(auth: &SharedAuth, args: &Value) -> Result<Value> {
    let market =
        args["market"].as_str().map(str::to_uppercase).ok_or_else(|| anyhow!("`market`(KR 또는 US)이 필요합니다"))?;
    if !matches!(market.as_str(), "KR" | "US") {
        bail!("`market`은 KR 또는 US만 가능합니다");
    }
    let kind = args["type"].as_str().map(str::to_uppercase).unwrap_or_else(|| "MARKET_TRADING_VOLUME".into());
    if !RANKING_TYPES.contains(&kind.as_str()) {
        bail!("`type`은 {} 중 하나여야 합니다", RANKING_TYPES.join(", "));
    }
    let movers = matches!(kind.as_str(), "TOP_GAINERS" | "TOP_LOSERS");
    let duration = args["duration"].as_str().unwrap_or(if movers { "1d" } else { "realtime" });
    if !RANKING_DURATIONS.contains(&duration) {
        bail!("`duration`은 {} 중 하나여야 합니다", RANKING_DURATIONS.join(", "));
    }
    if movers && duration == "realtime" {
        bail!("{kind}는 realtime을 지원하지 않습니다 (1d 이상 사용)");
    }
    let count = args["count"].as_u64().unwrap_or(DEFAULT_RANKINGS).clamp(1, 100).to_string();
    let exclude = args["exclude_caution"].as_bool().unwrap_or(false).to_string();

    let mut out = api_get(
        auth,
        "/api/v1/rankings",
        &[
            ("type", kind.as_str()),
            ("marketCountry", market.as_str()),
            ("duration", duration),
            ("count", count.as_str()),
            ("excludeInvestmentCaution", exclude.as_str()),
        ],
    )
    .await?;
    out["type"] = json!(kind);
    out["market"] = json!(market);
    out["duration"] = json!(duration);
    Ok(out)
}

/// 계좌번호는 끝 4자리만 남기고 가림
fn mask_account_no(no: &str) -> String {
    let n = no.chars().count();
    if n <= 4 {
        return "*".repeat(n);
    }
    let tail: String = no.chars().skip(n - 4).collect();
    format!("{}{tail}", "*".repeat(n - 4))
}

/// 부분 실패는 전체를 실패시키지 않고 `{error: ...}`로 표시
fn or_error(r: Result<Value>) -> Value {
    r.unwrap_or_else(|e| json!({ "error": e.to_string() }))
}

/// 보유 요약의 profitLoss.rate는 원화 환산 기준(환율 변동 포함)으로 보여 달러 보유분의
/// 실제 수익률과 어긋난다. 통화별로 손익/투자원금을 직접 계산해 rateByCurrency에 넣고,
/// 한 통화만 보유 중이면 rate·rateAfterCost를 그 값으로 바꾼다(원래 값은 tossRate*로 보존).
fn fix_summary_rates(holdings: &mut Value) {
    let num = |v: &Value| v.as_str().and_then(|s| s.parse::<f64>().ok());
    let fmt = |x: f64| Value::String(format!("{x:.4}"));

    let mut by_currency = serde_json::Map::new();
    for c in ["krw", "usd"] {
        let Some(purchase) = num(&holdings["totalPurchaseAmount"][c]).filter(|p| *p > 0.0) else {
            continue;
        };
        let pl = &holdings["profitLoss"];
        let mut r = serde_json::Map::new();
        if let Some(a) = num(&pl["amount"][c]) {
            r.insert("rate".into(), fmt(a / purchase));
        }
        if let Some(a) = num(&pl["amountAfterCost"][c]) {
            r.insert("rateAfterCost".into(), fmt(a / purchase));
        }
        by_currency.insert(c.into(), Value::Object(r));
    }

    let Some(pl) = holdings["profitLoss"].as_object_mut() else { return };
    if by_currency.len() == 1 {
        let only = by_currency.values().next().cloned().unwrap_or_default();
        for (key, orig) in [("rate", "tossRate"), ("rateAfterCost", "tossRateAfterCost")] {
            if let Some(v) = only.get(key) {
                if let Some(old) = pl.insert(key.into(), v.clone()) {
                    pl.insert(orig.into(), old);
                }
            }
        }
    }
    if !by_currency.is_empty() {
        pl.insert("rateByCurrency".into(), Value::Object(by_currency));
    }
}

/// 문자열 금액 하나에 천 단위 콤마
fn comma_in_place(v: &mut Value) {
    if let Some(c) = v.as_str().and_then(with_commas) {
        *v = Value::String(c);
    }
}

/// 원화 금액에 천 단위 콤마를 넣는다(비율·수량은 그대로). 계산이 끝난 뒤 표시용으로만 호출.
/// - 요약: `krw` 키의 값
/// - 종목: currency가 KRW인 종목의 금액 필드
fn comma_krw(v: &mut Value) {
    fn krw_keys(v: &mut Value) {
        match v {
            Value::Object(m) => {
                for (k, x) in m.iter_mut() {
                    if k == "krw" {
                        comma_in_place(x);
                    } else {
                        krw_keys(x);
                    }
                }
            }
            Value::Array(a) => a.iter_mut().for_each(krw_keys),
            _ => {}
        }
    }
    fn amounts(v: &mut Value) {
        match v {
            Value::Object(m) => {
                for (k, x) in m.iter_mut() {
                    let skip = k.to_ascii_lowercase().contains("rate")
                        || matches!(k.as_str(), "quantity" | "symbol" | "name" | "currency" | "marketCountry");
                    if !skip {
                        amounts(x);
                    }
                }
            }
            s @ Value::String(_) => comma_in_place(s),
            _ => {}
        }
    }
    krw_keys(v);
    if let Some(items) = v["items"].as_array_mut() {
        for it in items.iter_mut().filter(|it| it["currency"] == "KRW") {
            amounts(it);
        }
    }
}

async fn get_balance(auth: &SharedAuth, args: &Value) -> Result<Value> {
    let wanted = args["account_seq"].as_i64();
    let symbol = args["symbol"].as_str().map(normalize_code).filter(|s| !s.is_empty());

    let accounts = api_get(auth, "/api/v1/accounts", &[]).await?;
    let accounts: Vec<Value> = accounts
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|a| wanted.is_none() || a["accountSeq"].as_i64() == wanted)
        .collect();
    if accounts.is_empty() {
        return Ok(match wanted {
            Some(seq) => json!({ "accounts": [], "note": format!("accountSeq {seq} 계좌가 없습니다") }),
            None => json!({ "accounts": [], "note": "조회 가능한 계좌가 없습니다" }),
        });
    }

    let mut out = Vec::new();
    for a in accounts {
        let Some(seq) = a["accountSeq"].as_i64() else { continue };
        let holdings_q: Vec<(&str, &str)> = symbol.iter().map(|s| ("symbol", s.as_str())).collect();
        let (holdings, krw, usd) = tokio::join!(
            api_get_as(auth, "/api/v1/holdings", &holdings_q, Some(seq)),
            api_get_as(auth, "/api/v1/buying-power", &[("currency", "KRW")], Some(seq)),
            api_get_as(auth, "/api/v1/buying-power", &[("currency", "USD")], Some(seq)),
        );
        let cash = |r: Result<Value>| match r {
            Ok(v) => v["cashBuyingPower"].clone(),
            Err(e) => json!({ "error": e.to_string() }),
        };
        let mut krw_cash = cash(krw);
        comma_in_place(&mut krw_cash);
        out.push(json!({
            "accountSeq": seq,
            "accountNo": mask_account_no(a["accountNo"].as_str().unwrap_or("")),
            "accountType": a["accountType"],
            "cashBuyingPower": {
                "KRW": krw_cash,
                "USD": cash(usd),
            },
            "holdings": or_error(holdings.map(|mut h| {
                fix_summary_rates(&mut h);
                comma_krw(&mut h);
                h
            })),
        }));
    }
    Ok(json!({ "accounts": out }))
}

async fn get_quotes(auth: &SharedAuth, args: &Value) -> Result<Value> {
    let codes = parse_codes(args)?;
    if codes.len() * 2 > MAX_SUBS_PER_CONN {
        bail!("한 번에 최대 {}종목까지 조회할 수 있습니다", MAX_SUBS_PER_CONN / 2);
    }
    let wait = args["wait_secs"].as_u64().unwrap_or(DEFAULT_WAIT_SECS).clamp(1, MAX_WAIT_SECS);

    // 로컬 허브를 거쳐 다른 toss 프로그램과 연결 하나를 같이 씀 (계정당 웹소켓 2개 제한).
    // 401이면 토큰을 버리고(connect가 처리) 한 번만 재시도
    // 연결(최대 수십 초)하는 동안 공유 잠금을 쥐면 다른 도구 호출이 모두 기다리므로, 복제한 캐시로 연결한다
    let mut ws = None;
    let mut ws_token = String::new();
    for attempt in 0..2 {
        let mut cache = fork_auth(auth).await?;
        let tok = cache.get().await?;
        match toss_ticker::hub::connect(&mut cache).await {
            Ok(s) => {
                ws = Some(s);
                ws_token = tok;
                break;
            }
            Err(e) if toss_ticker::is_unauthorized(&e) => {
                invalidate(auth, &tok).await;
                if attempt == 0 {
                    continue;
                }
                return Err(e);
            }
            Err(e) => return Err(e),
        }
    }
    let mut ws = ws.ok_or_else(|| anyhow!("인증 실패 (401)"))?;
    ws.send(Message::Text(declaration(&codes).into())).await?;

    let mut snaps: BTreeMap<String, Snapshot> = codes.iter().map(|c| (c.clone(), Snapshot::default())).collect();
    let mut rejected: Vec<Value> = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(wait);

    // 모든 종목이 체결+호가를 받거나, 거부되거나, 시간이 다 될 때까지 수신
    while snaps.values().any(Snapshot::waiting) {
        let msg = match timeout_at(deadline, ws.next()).await {
            Err(_) => break, // 시간 초과 → 받은 만큼만 반환
            Ok(None) => break,
            Ok(Some(m)) => m?,
        };
        let Message::Text(txt) = msg else { continue };
        let Ok(f) = serde_json::from_str::<Value>(&txt) else { continue };
        match f["type"].as_str().unwrap_or("") {
            "message" => {
                // topic 예: "trade:kr:005930"
                let topic = f["topic"].as_str().unwrap_or("");
                let mut parts = topic.splitn(3, ':');
                let (Some(kind), Some(_), Some(code)) = (parts.next(), parts.next(), parts.next()) else {
                    continue;
                };
                if let Some(s) = snaps.get_mut(code) {
                    match kind {
                        "trade" => s.trade = Some(f["data"].clone()),
                        "orderbook" => s.orderbook = Some(f["data"].clone()),
                        _ => {}
                    }
                }
            }
            "subscriptions" => {
                if let Some(rej) = f["rejected"].as_array() {
                    for r in rej {
                        if let Some(target) = r["target"].as_str() {
                            apply_rejection(&mut snaps, target);
                        }
                        rejected.push(r.clone());
                    }
                }
            }
            "error" if toss_ticker::ws_error_is_auth(&f["error"]) => {
                // 다른 프로그램이 토큰을 새로 받아 끊김 → 다음 호출은 공유 토큰 파일을 다시 읽음
                invalidate(auth, &ws_token).await;
                bail!(
                    "토큰이 무효가 됨 (다른 프로그램이 재발급). 다시 호출하면 공유 토큰으로 연결합니다: {}",
                    f["error"]
                );
            }
            "error" => bail!("서버 에러: {}", f["error"]),
            _ => {} // pong 등
        }
    }
    let _ = ws.close(None).await;

    // ── REST 보충: 대기 시간 안에 실시간 데이터가 안 왔거나 구독이 거부된 항목만 (장 마감·거래 없음 등)
    let no_trade: Vec<String> = snaps.iter().filter(|(_, s)| s.trade.is_none()).map(|(c, _)| c.clone()).collect();
    let no_book: Vec<String> = snaps.iter().filter(|(_, s)| s.orderbook.is_none()).map(|(c, _)| c.clone()).collect();
    let mut rest_errors: Vec<String> = Vec::new();

    if !no_trade.is_empty() {
        match fetch_prices(auth, &no_trade).await {
            Ok(prices) => {
                for (code, p) in prices {
                    if let Some(s) = snaps.get_mut(&code) {
                        s.trade = Some(json!({
                            "source": "rest",
                            "price": p["lastPrice"],
                            "timestamp": p["timestamp"],
                            "currency": p["currency"],
                        }));
                    }
                }
            }
            Err(e) => rest_errors.push(format!("현재가: {e:#}")),
        }
    }
    let books = futures_util::future::join_all(
        no_book.iter().map(|c| async move { (c.clone(), fetch_orderbook(auth, c).await) }),
    )
    .await;
    for (code, r) in books {
        match r {
            Ok(mut b) => {
                b["source"] = json!("rest");
                if let Some(s) = snaps.get_mut(&code) {
                    s.orderbook = Some(b);
                }
            }
            Err(e) => rest_errors.push(format!("{code} 호가: {e:#}")),
        }
    }

    let mut incomplete = Vec::new();
    let quotes: serde_json::Map<String, Value> = snaps
        .into_iter()
        .map(|(code, s)| {
            if s.trade.is_none() || s.orderbook.is_none() {
                incomplete.push(code.clone());
            }
            (code, json!({ "trade": s.trade, "orderbook": s.orderbook }))
        })
        .collect();

    let mut out = json!({ "quotes": quotes });
    if !rejected.is_empty() {
        out["rejected"] = Value::Array(rejected);
    }
    let mut notes = Vec::new();
    if !no_trade.is_empty() || !no_book.is_empty() {
        notes.push(format!(
            "실시간 데이터가 {wait}초 안에 오지 않았거나 구독이 거부되어 REST 스냅샷(source: \"rest\")으로 대체: 체결 [{}], 호가 [{}]. \
             장 마감 후면 trade.price는 마지막 가격(종가)",
            no_trade.join(", "),
            no_book.join(", ")
        ));
    }
    if !incomplete.is_empty() {
        notes.push(format!("데이터 없음(null): {}", incomplete.join(", ")));
    }
    if !rest_errors.is_empty() {
        notes.push(format!("REST 오류: {}", rest_errors.join(" / ")));
    }
    if !notes.is_empty() {
        out["note"] = json!(notes.join(" | "));
    }
    Ok(out)
}

// ───────────────────────── JSON-RPC / MCP ─────────────────────────

fn ok(id: &Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

fn err(id: &Value, code: i64, message: impl Into<String>) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message.into() } })
}

async fn handle_request(auth: SharedAuth, id: Value, method: &str, params: Value) -> Value {
    match method {
        "initialize" => {
            let requested = params["protocolVersion"].as_str().unwrap_or("");
            let version = if SUPPORTED_VERSIONS.contains(&requested) { requested } else { SUPPORTED_VERSIONS[0] };
            ok(
                &id,
                json!({
                    "protocolVersion": version,
                    "capabilities": { "tools": {} },
                    "serverInfo": { "name": SERVER_NAME, "version": env!("CARGO_PKG_VERSION") },
                    "instructions": "토스증권 시세 조회 서버. 가격만 필요하면 get_prices(REST, 즉시·장 마감 후에도 종가), 실시간 체결·호가가 필요하면 get_quotes(웹소켓, 안 오면 REST로 보충), 종가·일봉/분봉 추이는 get_candles, 거래량·거래대금·급등락 순위는 get_rankings, 내 계좌 잔고·보유종목·매수가능금액은 get_balance(읽기 전용). 국내는 6자리 코드, 해외는 티커."
                }),
            )
        }
        "ping" => ok(&id, json!({})),
        "tools/list" => ok(&id, tool_list()),
        "tools/call" => {
            let name = params["name"].as_str().unwrap_or("");
            let args = &params["arguments"];
            let result = match name {
                "get_quotes" => get_quotes(&auth, args).await,
                "get_prices" => get_prices(&auth, args).await,
                "get_candles" => get_candles(&auth, args).await,
                "get_rankings" => get_rankings(&auth, args).await,
                "get_balance" => get_balance(&auth, args).await,
                _ => return err(&id, -32602, format!("알 수 없는 도구: {name}")),
            };
            // 도구 실행 실패는 프로토콜 에러가 아니라 isError 결과로 돌려줘야 모델이 읽을 수 있음
            let (text, is_error) = match result {
                Ok(v) => (serde_json::to_string_pretty(&v).unwrap_or_default(), false),
                Err(e) => (format!("{e:#}"), true),
            };
            ok(&id, json!({ "content": [{ "type": "text", "text": text }], "isError": is_error }))
        }
        _ => err(&id, -32601, format!("Method not found: {method}")),
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let _ = rustls::crypto::ring::default_provider().install_default();

    let auth: SharedAuth = Arc::new(Mutex::new(match load_credentials() {
        Ok((id, secret)) => Some(TokenCache::new(id, secret)),
        Err(e) => {
            eprintln!("[{SERVER_NAME}] 경고: {e:#} — 도구 호출 시 다시 시도합니다");
            None
        }
    }));

    // stdout 쓰기는 한 태스크로 직렬화 (동시에 끝난 응답이 섞이지 않도록)
    let (tx, mut rx) = mpsc::unbounded_channel::<Value>();
    let writer = tokio::spawn(async move {
        let mut stdout = tokio::io::stdout();
        while let Some(v) = rx.recv().await {
            let mut line = v.to_string();
            line.push('\n');
            if stdout.write_all(line.as_bytes()).await.is_err() || stdout.flush().await.is_err() {
                break;
            }
        }
    });

    eprintln!("[{SERVER_NAME}] stdio MCP 서버 시작");
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    while let Some(line) = lines.next_line().await? {
        if line.trim().is_empty() {
            continue;
        }
        let msg: Value = match serde_json::from_str(&line) {
            Ok(v) => v,
            Err(e) => {
                let _ = tx.send(err(&Value::Null, -32700, format!("Parse error: {e}")));
                continue;
            }
        };
        let Some(method) = msg["method"].as_str().map(str::to_owned) else {
            continue; // 클라이언트가 보낸 응답 — 이 서버는 요청을 보내지 않으므로 무시
        };
        let Some(id) = msg.get("id").cloned() else {
            continue; // 알림(notifications/initialized, notifications/cancelled 등) — 응답 없음
        };
        let params = msg.get("params").cloned().unwrap_or(Value::Null);
        let (auth, tx) = (auth.clone(), tx.clone());
        // 도구 호출은 수 초 걸리므로 요청마다 별도 태스크로 처리
        tokio::spawn(async move {
            let resp = handle_request(auth, id, &method, params).await;
            let _ = tx.send(resp);
        });
    }

    // stdin이 닫히면(클라이언트 종료) 남은 응답을 내보내고 종료
    drop(tx);
    let _ = tokio::time::timeout(Duration::from_secs(MAX_WAIT_SECS + 5), writer).await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summary_rate_recomputed_for_single_currency() {
        let mut h = json!({
            "totalPurchaseAmount": { "krw": "0", "usd": "15.699988" },
            "profitLoss": {
                "amount": { "krw": "0", "usd": "0.201346" },
                "amountAfterCost": { "krw": "0", "usd": "0.181346" },
                "rate": "0.0084",
                "rateAfterCost": "0.0068"
            }
        });
        fix_summary_rates(&mut h);
        let pl = &h["profitLoss"];
        assert_eq!(pl["rate"], "0.0128");
        assert_eq!(pl["rateAfterCost"], "0.0116");
        assert_eq!(pl["tossRate"], "0.0084");
        assert_eq!(pl["tossRateAfterCost"], "0.0068");
        assert_eq!(pl["rateByCurrency"]["usd"]["rate"], "0.0128");
        assert!(pl["rateByCurrency"].get("krw").is_none());
    }

    #[test]
    fn summary_rate_kept_for_mixed_currencies() {
        let mut h = json!({
            "totalPurchaseAmount": { "krw": "100000", "usd": "100" },
            "profitLoss": {
                "amount": { "krw": "5000", "usd": "-2" },
                "amountAfterCost": { "krw": "4900", "usd": "-2.1" },
                "rate": "0.0123",
                "rateAfterCost": "0.0111"
            }
        });
        fix_summary_rates(&mut h);
        let pl = &h["profitLoss"];
        assert_eq!(pl["rate"], "0.0123");
        assert!(pl.get("tossRate").is_none());
        assert_eq!(pl["rateByCurrency"]["krw"]["rate"], "0.0500");
        assert_eq!(pl["rateByCurrency"]["usd"]["rate"], "-0.0200");
    }

    #[test]
    fn commas_inserted() {
        assert_eq!(with_commas("0").as_deref(), Some("0"));
        assert_eq!(with_commas("999").as_deref(), Some("999"));
        assert_eq!(with_commas("1000").as_deref(), Some("1,000"));
        assert_eq!(with_commas("1234567.89").as_deref(), Some("1,234,567.89"));
        assert_eq!(with_commas("-123456").as_deref(), Some("-123,456"));
        assert_eq!(with_commas("abc"), None);
    }

    #[test]
    fn krw_amounts_get_commas_usd_and_rates_do_not() {
        let mut h = json!({
            "totalPurchaseAmount": { "krw": "1500000", "usd": "1234.5" },
            "profitLoss": { "amount": { "krw": "-25000", "usd": "1000.1" }, "rate": "0.0123" },
            "items": [
                { "currency": "KRW", "lastPrice": "71200", "quantity": "1500",
                  "marketValue": { "amount": "106800000" },
                  "profitLoss": { "amount": "1200000", "rate": "1234.5" } },
                { "currency": "USD", "lastPrice": "1320.5", "quantity": "2" }
            ]
        });
        comma_krw(&mut h);
        assert_eq!(h["totalPurchaseAmount"]["krw"], "1,500,000");
        assert_eq!(h["totalPurchaseAmount"]["usd"], "1234.5");
        assert_eq!(h["profitLoss"]["amount"]["krw"], "-25,000");
        assert_eq!(h["profitLoss"]["rate"], "0.0123");
        let k = &h["items"][0];
        assert_eq!(k["lastPrice"], "71,200");
        assert_eq!(k["quantity"], "1500");
        assert_eq!(k["marketValue"]["amount"], "106,800,000");
        assert_eq!(k["profitLoss"]["amount"], "1,200,000");
        assert_eq!(k["profitLoss"]["rate"], "1234.5");
        assert_eq!(h["items"][1]["lastPrice"], "1320.5");
    }

    fn snaps(codes: &[&str]) -> BTreeMap<String, Snapshot> {
        codes.iter().map(|c| (c.to_string(), Snapshot::default())).collect()
    }

    #[test]
    fn rejection_marks_only_that_kind_and_keeps_the_symbol() {
        let mut m = snaps(&["005930", "AAPL"]);
        apply_rejection(&mut m, "orderbook:us:AAPL");
        let a = &m["AAPL"];
        assert!(a.orderbook_rejected && !a.trade_rejected);
        assert!(a.waiting(), "체결은 아직 기다려야 함");
        // 체결이 오면 호가는 거부됐으니 더 기다리지 않음
        m.get_mut("AAPL").unwrap().trade = Some(json!({"price": "1"}));
        assert!(!m["AAPL"].waiting());
        // 다른 종목은 그대로
        assert!(!m["005930"].trade_rejected && !m["005930"].orderbook_rejected);
        assert_eq!(m.len(), 2);
    }

    #[test]
    fn rejection_without_kind_marks_both_and_unknown_codes_are_ignored() {
        let mut m = snaps(&["005930", "TSLA"]);
        apply_rejection(&mut m, "005930");
        assert!(m["005930"].trade_rejected && m["005930"].orderbook_rejected);
        assert!(!m["005930"].waiting());
        apply_rejection(&mut m, "trade:us:tsla"); // 소문자도 정규화
        assert!(m["TSLA"].trade_rejected);
        apply_rejection(&mut m, "trade:us:NVDA"); // 요청하지 않은 종목
        apply_rejection(&mut m, "");
        assert_eq!(m.len(), 2);
    }
}
