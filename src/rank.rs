//! `toss-ticker --rank`: 시장 랭킹을 주기적으로 다시 조회해서 터미널에 표시
//!
//! 랭킹은 웹소켓으로 오지 않으므로 REST(GET /api/v1/rankings)를 폴링한다.
//! 종목명은 GET /api/v1/stocks로 한 번만 조회해 캐시.

use std::{
    collections::HashMap,
    time::Duration,
};

use anyhow::{anyhow, bail, Result};
use serde_json::Value;
use tokio::time::sleep;
use toss_ticker::{TokenCache, API_BASE};

const RANKING_DURATIONS: &[&str] = &["realtime", "1d", "1w", "1mo", "3mo", "6mo", "1y"];
const MIN_EVERY_SECS: u64 = 3;

pub const USAGE: &str = "\
사용법: toss-ticker --rank [KR|US] [종류] [옵션]

  종류 (기본 volume):
    volume   시장 거래량        amount   시장 거래대금
    gainers  급상승             losers   급하락
    toss-volume / toss-amount   토스증권 체결 기준
    (MARKET_TRADING_VOLUME 같은 API 원래 이름도 가능)

  옵션:
    -d, --duration D   realtime|1d|1w|1mo|3mo|6mo|1y (기본 realtime, 급등락은 1d)
    -n, --count N      1~100 (기본 20)
    -e, --every S      갱신 주기(초), 최소 3 (기본 10)
    -x, --exclude-caution  투자 유의 종목 제외

  예: toss-ticker --rank US gainers -n 15
      toss-ticker --rank KR amount -e 5";

pub struct Opts {
    market: String,
    kind: &'static str,
    duration: String,
    count: u64,
    every: u64,
    exclude_caution: bool,
}

fn parse_kind(s: &str) -> Option<&'static str> {
    Some(match s.to_lowercase().replace('_', "-").as_str() {
        "volume" | "vol" | "market-trading-volume" => "MARKET_TRADING_VOLUME",
        "amount" | "amt" | "value" | "market-trading-amount" => "MARKET_TRADING_AMOUNT",
        "gainers" | "gain" | "up" | "top-gainers" => "TOP_GAINERS",
        "losers" | "lose" | "down" | "top-losers" => "TOP_LOSERS",
        "toss-volume" | "toss-securities-trading-volume" => "TOSS_SECURITIES_TRADING_VOLUME",
        "toss-amount" | "toss-securities-trading-amount" => "TOSS_SECURITIES_TRADING_AMOUNT",
        _ => return None,
    })
}

/// `--rank` 뒤의 인자들을 해석
pub fn parse_args(args: &[String]) -> Result<Opts> {
    let mut market = "US".to_string();
    let mut kind = "MARKET_TRADING_VOLUME";
    let mut duration: Option<String> = None;
    let mut count = 20;
    let mut every = 10;
    let mut exclude_caution = false;

    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut value = |name: &str| {
            it.next()
                .cloned()
                .ok_or_else(|| anyhow!("{name} 값이 필요합니다\n\n{USAGE}"))
        };
        match a.as_str() {
            "-h" | "--help" => {
                println!("{USAGE}");
                std::process::exit(0);
            }
            "-d" | "--duration" => duration = Some(value(a)?),
            "-n" | "--count" => count = value(a)?.parse().map_err(|_| anyhow!("--count는 숫자"))?,
            "-e" | "--every" => every = value(a)?.parse().map_err(|_| anyhow!("--every는 숫자"))?,
            "-x" | "--exclude-caution" => exclude_caution = true,
            s if s.eq_ignore_ascii_case("kr") || s.eq_ignore_ascii_case("us") => {
                market = s.to_uppercase()
            }
            s => match parse_kind(s) {
                Some(k) => kind = k,
                None => bail!("알 수 없는 인자: {s}\n\n{USAGE}"),
            },
        }
    }

    let movers = matches!(kind, "TOP_GAINERS" | "TOP_LOSERS");
    let duration = duration.unwrap_or_else(|| if movers { "1d" } else { "realtime" }.into());
    if !RANKING_DURATIONS.contains(&duration.as_str()) {
        bail!("--duration은 {} 중 하나", RANKING_DURATIONS.join(", "));
    }
    if movers && duration == "realtime" {
        bail!("급등락 랭킹은 realtime을 지원하지 않습니다 (1d 이상, 1d도 현재가 기준으로 계속 갱신됨)");
    }
    Ok(Opts {
        market,
        kind,
        duration,
        count: count.clamp(1, 100),
        every: every.max(MIN_EVERY_SECS),
        exclude_caution,
    })
}

// ───────────────────────── REST ─────────────────────────

pub(crate) async fn api_get(
    http: &reqwest::Client,
    auth: &mut TokenCache,
    path: &str,
    query: &[(&str, &str)],
) -> Result<Value> {
    for attempt in 0..2 {
        let tok = auth.get().await?;
        let resp = http
            .get(format!("{API_BASE}{path}"))
            .query(query)
            .bearer_auth(&tok)
            .send()
            .await?;
        let status = resp.status();
        if status.as_u16() == 401 && attempt == 0 {
            auth.invalidate();
            continue;
        }
        let body = toss_ticker::read_body(resp).await;
        match status.as_u16() {
            200..=299 => {}
            403 => bail!("403: 허용 IP 미등록 (WTS > Open API > 허용 IP 관리 확인)"),
            429 => bail!("429: 요청 한도 초과 (--every를 늘려 보세요)"),
            _ => bail!("{path}: HTTP {status} {body}"),
        }
        let v: Value = serde_json::from_str(&body)?;
        return Ok(v["result"].clone());
    }
    bail!("인증 실패 (401)")
}

/// Request helper for bounded batches that share one cached bearer token.
/// Callers invalidate the cache if any parallel request reports 401.
pub(crate) async fn api_get_token(
    http: &reqwest::Client,
    token: &str,
    path: &str,
    query: &[(&str, &str)],
) -> Result<Value> {
    let resp = http.get(format!("{API_BASE}{path}")).query(query).bearer_auth(token).send().await?;
    let status = resp.status();
    let body = toss_ticker::read_body(resp).await;
    if !status.is_success() {
        match status.as_u16() {
            403 => bail!("403: 허용 IP 미등록 (WTS > Open API > 허용 IP 관리 확인)"),
            429 => bail!("429: 요청 한도 초과 (--every를 늘려 보세요)"),
            _ => bail!("{path}: HTTP {status} {body}"),
        }
    }
    let v: Value = serde_json::from_str(&body)?;
    Ok(v["result"].clone())
}

/// 캐시에 없는 종목명만 조회 (실패해도 랭킹 표시는 계속)
async fn fill_names(
    http: &reqwest::Client,
    auth: &mut TokenCache,
    names: &mut HashMap<String, String>,
    symbols: &[String],
) {
    let missing: Vec<&str> = symbols
        .iter()
        .filter(|s| !names.contains_key(*s))
        .map(String::as_str)
        .collect();
    if missing.is_empty() {
        return;
    }
    let joined = missing.join(",");
    if let Ok(list) = api_get(http, auth, "/api/v1/stocks", &[("symbols", &joined)]).await {
        for s in list.as_array().into_iter().flatten() {
            if let (Some(sym), Some(name)) = (s["symbol"].as_str(), s["name"].as_str()) {
                names.insert(sym.to_string(), name.to_string());
            }
        }
    }
    for m in missing {
        names.entry(m.to_string()).or_default(); // 없는 종목도 다시 묻지 않도록
    }
}

// ───────────────────────── 화면 ─────────────────────────

fn num(v: &Value) -> Option<f64> {
    v.as_str().and_then(|s| s.parse().ok()).or_else(|| v.as_f64())
}

/// 천 단위 쉼표
fn commas(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// 원화 거래대금을 억/조 단위로
fn krw_amount(v: f64) -> String {
    if v >= 1e12 {
        format!("{:.2}조", v / 1e12)
    } else if v >= 1e8 {
        format!("{}억", commas((v / 1e8).round() as u64))
    } else {
        format!("{}만", commas((v / 1e4).round() as u64))
    }
}

fn price_str(v: &Value, usd: bool) -> String {
    match num(v) {
        Some(p) if usd && p < 1.0 => format!("${p:.4}"),
        Some(p) if usd => format!("${p:.2}"),
        Some(p) => commas(p.round() as u64),
        None => "-".into(),
    }
}

fn label(kind: &str) -> &'static str {
    match kind {
        "MARKET_TRADING_VOLUME" => "거래량",
        "MARKET_TRADING_AMOUNT" => "거래대금",
        "TOP_GAINERS" => "급상승",
        "TOP_LOSERS" => "급하락",
        "TOSS_SECURITIES_TRADING_VOLUME" => "토스 거래량",
        "TOSS_SECURITIES_TRADING_AMOUNT" => "토스 거래대금",
        _ => "",
    }
}

fn render(
    o: &Opts,
    result: &Value,
    names: &HashMap<String, String>,
    prev_rank: &HashMap<String, u64>,
    status: &str,
) {
    const RED: &str = "\x1b[31m"; // 상승 빨강 (한국식)
    const BLUE: &str = "\x1b[34m";
    const DIM: &str = "\x1b[2m";
    const BOLD: &str = "\x1b[1m";
    const RST: &str = "\x1b[0m";

    let mut out = String::from("\x1b[2J\x1b[H");
    let ranked_at = result["rankedAt"].as_str().unwrap_or("-");
    let ranked_at = ranked_at.get(11..19).unwrap_or(ranked_at);
    out += &format!(
        "{BOLD}토스증권 {} {} 랭킹{RST} {DIM}({}){RST}   집계 {ranked_at}   {DIM}{}초마다 갱신 · {status} · Ctrl+C 종료{RST}\n\n",
        o.market,
        label(o.kind),
        o.duration,
        o.every
    );
    // 한글은 터미널에서 2칸이라 format! 폭 지정이 어긋남 → 직접 채움
    let w = |s: &str| s.chars().map(|c| if c.is_ascii() { 1 } else { 2 }).sum::<usize>();
    let right = |s: &str, n: usize| format!("{}{s}", " ".repeat(n.saturating_sub(w(s))));
    let left = |s: &str, n: usize| format!("{s}{}", " ".repeat(n.saturating_sub(w(s))));
    out += &format!(
        "{}  {}  {} {} {} {} {}  종목명\n",
        right("순위", 4),
        right("변동", 4),
        left("종목", 8),
        right("현재가", 12),
        right("등락률", 9),
        right("거래량", 14),
        right("거래대금", 10)
    );
    out += &"-".repeat(84);
    out += "\n";

    let usd = o.market == "US";
    for r in result["rankings"].as_array().into_iter().flatten() {
        let rank = r["rank"].as_u64().unwrap_or(0);
        let sym = r["symbol"].as_str().unwrap_or("-");
        let rate = num(&r["price"]["changeRate"]).unwrap_or(0.0);
        let color = if rate > 0.0 { RED } else if rate < 0.0 { BLUE } else { "" };
        let moved = match prev_rank.get(sym) {
            None if prev_rank.is_empty() => "".to_string(),
            None => format!("{BOLD}NEW{RST} "),
            Some(&p) if p > rank => format!("{RED}▲{:<3}{RST}", p - rank),
            Some(&p) if p < rank => format!("{BLUE}▼{:<3}{RST}", rank - p),
            Some(_) => "  - ".to_string(),
        };
        let moved_pad = if moved.is_empty() { "    ".to_string() } else { moved };
        let vol = num(&r["tradingVolume"]).map(|v| commas(v as u64)).unwrap_or("-".into());
        let amt = num(&r["tradingAmount"]).map(krw_amount).unwrap_or("-".into());
        let name = names.get(sym).map(String::as_str).unwrap_or("");
        out += &format!(
            "{rank:>4}  {moved_pad}  {sym:<8} {:>12} {color}{:>+8.2}%{RST} {vol:>14} {amt:>10}  {name}\n",
            price_str(&r["price"]["lastPrice"], usd),
            rate * 100.0,
        );
    }
    print!("{out}");
}

// ───────────────────────── 루프 ─────────────────────────

pub async fn run(o: Opts, mut auth: TokenCache) -> Result<()> {
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()?;
    let count = o.count.to_string();
    let exclude = o.exclude_caution.to_string();
    let mut names: HashMap<String, String> = HashMap::new();
    let mut prev_rank: HashMap<String, u64> = HashMap::new();
    let mut last: Option<Value> = None;
    let mut ever_ok = false;

    loop {
        let query = [
            ("type", o.kind),
            ("marketCountry", o.market.as_str()),
            ("duration", o.duration.as_str()),
            ("count", count.as_str()),
            ("excludeInvestmentCaution", exclude.as_str()),
        ];
        match api_get(&http, &mut auth, "/api/v1/rankings", &query).await {
            Ok(result) => {
                ever_ok = true;
                let symbols: Vec<String> = result["rankings"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|r| r["symbol"].as_str().map(String::from))
                    .collect();
                fill_names(&http, &mut auth, &mut names, &symbols).await;
                render(&o, &result, &names, &prev_rank, "정상");

                // 다음 화면의 순위 변동 표시용. 같은 집계 시각이면 덮어쓰지 않음.
                if last.as_ref().map(|l| &l["rankedAt"]) != Some(&result["rankedAt"]) {
                    prev_rank = result["rankings"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|r| Some((r["symbol"].as_str()?.to_string(), r["rank"].as_u64()?)))
                        .collect();
                }
                last = Some(result);
            }
            Err(e) if !ever_ok => return Err(e), // 첫 조회부터 실패면 설정 문제일 가능성이 큼
            Err(e) => {
                if let Some(l) = &last {
                    render(&o, l, &names, &prev_rank, &format!("갱신 실패: {e:#}"));
                }
            }
        }
        sleep(Duration::from_secs(o.every)).await;
    }
}
