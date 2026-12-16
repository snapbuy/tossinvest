//! `toss-ticker --rank`: 시장 랭킹을 주기적으로 다시 조회해서 터미널에 표시
//!
//! 랭킹은 웹소켓으로 오지 않으므로 REST(GET /api/v1/rankings)를 폴링한다.
//! 종목명은 GET /api/v1/stocks로 한 번만 조회해 캐시.

use std::{
    collections::HashMap,
    io::{IsTerminal, Write},
    time::Duration,
};

use anyhow::{anyhow, bail, Result};
use serde_json::Value;
use tokio::time::sleep;
use toss_ticker::{api_get, normalize_code, TokenCache};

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
    -e, --every S      갱신 주기(초), 최소 3 (기본 3)
    -x, --exclude-caution  투자 유의 종목 제외
    --once             한 번만 표시하고 끝냄 (파이프 출력이면 자동으로 한 번만)

  색: 상승 빨강, 하락 파랑 (NO_COLOR 환경변수나 파이프 출력이면 색 없음)

  예: toss-ticker --rank US gainers -n 15
      toss-ticker --rank KR amount -e 5";

pub struct Opts {
    market: String,
    kind: &'static str,
    duration: String,
    count: u64,
    every: u64,
    exclude_caution: bool,
    once: bool,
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

/// `--rank` 뒤의 인자들을 해석. `-h`/`--help`면 `None` (사용법 출력은 호출한 쪽에서)
pub fn parse_args(args: &[String]) -> Result<Option<Opts>> {
    let mut market = "US".to_string();
    let mut kind = "MARKET_TRADING_VOLUME";
    let mut duration: Option<String> = None;
    let mut count = 20;
    let mut every = MIN_EVERY_SECS;
    let mut exclude_caution = false;
    let mut once = false;

    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut value = |name: &str| it.next().cloned().ok_or_else(|| anyhow!("{name} 값이 필요합니다\n\n{USAGE}"));
        match a.as_str() {
            "-h" | "--help" => return Ok(None),
            "-d" | "--duration" => duration = Some(value(a)?),
            "-n" | "--count" => count = value(a)?.parse().map_err(|_| anyhow!("--count는 숫자"))?,
            "-e" | "--every" => every = value(a)?.parse().map_err(|_| anyhow!("--every는 숫자"))?,
            "-x" | "--exclude-caution" => exclude_caution = true,
            "--once" => once = true,
            s if s.eq_ignore_ascii_case("kr") || s.eq_ignore_ascii_case("us") => market = s.to_uppercase(),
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
    Ok(Some(Opts {
        market,
        kind,
        duration,
        count: count.clamp(1, 100),
        every: every.max(MIN_EVERY_SECS),
        exclude_caution,
        once,
    }))
}

// ───────────────────────── REST ─────────────────────────

/// 캐시에 없는 종목명만 조회 (실패해도 랭킹 표시는 계속)
///
/// 응답을 받았을 때만 응답에 없는 종목을 빈 이름으로 기록해 다시 묻지 않는다.
/// 네트워크 오류·429·5xx 같은 일시적 실패면 아무것도 기록하지 않아 다음 갱신 때 다시 조회.
async fn fill_names(
    http: &reqwest::Client,
    auth: &mut TokenCache,
    names: &mut HashMap<String, String>,
    symbols: &[String],
) {
    let missing: Vec<String> = symbols.iter().map(|s| normalize_code(s)).filter(|s| !names.contains_key(s)).collect();
    if missing.is_empty() {
        return;
    }
    let joined = missing.join(",");
    if let Ok(list) = api_get(http, auth, "/api/v1/stocks", &[("symbols", &joined)]).await {
        store_names(names, &missing, &list);
    }
}

/// `/api/v1/stocks` 응답을 캐시에 넣고, 응답에 없는 종목은 빈 이름으로 기록
fn store_names(names: &mut HashMap<String, String>, missing: &[String], list: &Value) {
    for s in list.as_array().into_iter().flatten() {
        if let (Some(sym), Some(name)) = (s["symbol"].as_str(), s["name"].as_str()) {
            names.insert(normalize_code(sym), name.to_string());
        }
    }
    for m in missing {
        names.entry(m.clone()).or_default(); // 없는 종목도 다시 묻지 않도록
    }
}

// ───────────────────────── 화면 ─────────────────────────

fn num(v: &Value) -> Option<f64> {
    v.as_str().and_then(|s| s.parse().ok()).or_else(|| v.as_f64()).filter(|n| n.is_finite())
}

/// 천 단위 쉼표 (반올림한 정수, 음수면 앞에 -). NaN·무한대는 "-"
fn commas(n: f64) -> String {
    if !n.is_finite() {
        return "-".into();
    }
    let r = n.round();
    let s = format!("{:.0}", r.abs());
    let mut out = String::from(if r < 0.0 { "-" } else { "" });
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// 원화 거래대금을 원/만/억/조 단위로. 반올림하면 다음 단위가 되는 경계(9,999.5억 등)는 다음 단위로 올림.
/// 음수·NaN은 "-"
fn krw_amount(v: f64) -> String {
    if !v.is_finite() || v < 0.0 {
        return "-".into();
    }
    if v.round() < 1e4 {
        format!("{}원", commas(v))
    } else if (v / 1e4).round() < 1e4 {
        format!("{}만", commas(v / 1e4))
    } else if (v / 1e8).round() < 1e4 {
        format!("{}억", commas(v / 1e8))
    } else {
        format!("{:.2}조", v / 1e12)
    }
}

fn price_str(v: &Value, usd: bool) -> String {
    match num(v) {
        Some(p) if usd && p.abs() < 1.0 => format!("${p:.4}"),
        Some(p) if usd => format!("${p:.2}"),
        Some(p) => commas(p),
        None => "-".into(),
    }
}

/// 등락률 칸: +2.00% / -1.00% / 0.00% (소수 둘째 자리에서 0이 되면 부호 없음). 모르면 "-"
fn rate_text(rate: Option<f64>) -> (String, i8) {
    match rate.map(|r| (r * 10000.0).round() / 100.0) {
        Some(p) if p > 0.0 => (format!("+{p:.2}%"), 1),
        Some(p) if p < 0.0 => (format!("{p:.2}%"), -1),
        Some(_) => ("0.00%".into(), 0),
        None => ("-".into(), 0),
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

/// 터미널 표시 폭: 한글 등 ASCII가 아닌 문자는 2칸 (▲▼는 1칸)
fn width(s: &str) -> usize {
    s.chars().map(|c| if c.is_ascii() || matches!(c, '▲' | '▼') { 1 } else { 2 }).sum()
}

fn right(s: &str, n: usize) -> String {
    format!("{}{s}", " ".repeat(n.saturating_sub(width(s))))
}

fn left(s: &str, n: usize) -> String {
    format!("{s}{}", " ".repeat(n.saturating_sub(width(s))))
}

/// 응답의 순위표: 종목 → 순위
fn ranks(result: &Value) -> HashMap<String, u64> {
    result["rankings"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| Some((normalize_code(r["symbol"].as_str()?), r["rank"].as_u64()?)))
        .collect()
}

/// 같은 집계인지. 집계 시각이 없으면 매번 새 집계로 본다
fn same_snapshot(a: &Value, b: &Value) -> bool {
    matches!((a["rankedAt"].as_str(), b["rankedAt"].as_str()), (Some(x), Some(y)) if x == y)
}

/// 화면 전체를 문자열로. `prev_rank`가 비어 있으면 순위 변동 칸은 공백
fn render(
    o: &Opts,
    result: &Value,
    names: &HashMap<String, String>,
    prev_rank: &HashMap<String, u64>,
    status: &str,
    color: bool,
) -> String {
    let (red, blue, dim, bold, rst) = if color {
        ("\x1b[31m", "\x1b[34m", "\x1b[2m", "\x1b[1m", "\x1b[0m") // 상승 빨강 (한국식)
    } else {
        ("", "", "", "", "")
    };
    let paint = |c: &str, s: String| if c.is_empty() { s } else { format!("{c}{s}{rst}") };

    let ranked_at = result["rankedAt"].as_str().unwrap_or("-");
    let ranked_at = ranked_at.get(11..19).unwrap_or(ranked_at);
    let mut out = format!(
        "{bold}토스증권 {} {} 랭킹{rst} {dim}({}){rst}   집계 {ranked_at}",
        o.market,
        label(o.kind),
        o.duration,
    );
    if !status.is_empty() {
        out += &format!("   {dim}{status}{rst}");
    }
    out += "\n\n";
    // 한글은 터미널에서 2칸이라 format! 폭 지정이 어긋남 → 모든 칸을 표시 폭 기준으로 직접 채움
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
        let rank = r["rank"].as_u64();
        let sym = r["symbol"].as_str().map(normalize_code).unwrap_or_else(|| "-".into());
        let (rate, sign) = rate_text(num(&r["price"]["changeRate"]));
        let rate_color = match sign {
            1 => red,
            -1 => blue,
            _ => "",
        };
        let moved = match (rank, prev_rank.get(&sym)) {
            _ if prev_rank.is_empty() => String::new(),
            (_, None) => paint(bold, left("NEW", 4)),
            (Some(n), Some(&p)) if p > n => paint(red, left(&format!("▲{}", p - n), 4)),
            (Some(n), Some(&p)) if p < n => paint(blue, left(&format!("▼{}", n - p), 4)),
            _ => "  - ".into(),
        };
        let moved = if moved.is_empty() { " ".repeat(4) } else { moved };
        let vol = num(&r["tradingVolume"]).map(commas).unwrap_or_else(|| "-".into());
        let amt = num(&r["tradingAmount"]).map(krw_amount).unwrap_or_else(|| "-".into());
        let name = names.get(&sym).map(String::as_str).unwrap_or("");
        out += &format!(
            "{}  {moved}  {} {} {} {} {}  {name}\n",
            right(&rank.map_or("-".into(), |n| n.to_string()), 4),
            left(&sym, 8),
            right(&price_str(&r["price"]["lastPrice"], usd), 12),
            paint(rate_color, right(&rate, 9)),
            right(&vol, 14),
            right(&amt, 10),
        );
    }
    out
}

// ───────────────────────── 루프 ─────────────────────────

pub async fn run(o: Opts, mut auth: TokenCache) -> Result<()> {
    let http = reqwest::Client::builder().timeout(Duration::from_secs(10)).build()?;
    let count = o.count.to_string();
    let exclude = o.exclude_caution.to_string();
    let tty = std::io::stdout().is_terminal();
    let color = tty && std::env::var_os("NO_COLOR").is_none();
    let once = o.once || !tty;
    let query = [
        ("type", o.kind),
        ("marketCountry", o.market.as_str()),
        ("duration", o.duration.as_str()),
        ("count", count.as_str()),
        ("excludeInvestmentCaution", exclude.as_str()),
    ];
    let symbols = |result: &Value| -> Vec<String> {
        result["rankings"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|r| r["symbol"].as_str().map(String::from))
            .collect()
    };
    let mut names: HashMap<String, String> = HashMap::new();

    if once {
        let result = api_get(&http, &mut auth, "/api/v1/rankings", &query).await?;
        fill_names(&http, &mut auth, &mut names, &symbols(&result)).await;
        print!("{}", render(&o, &result, &names, &HashMap::new(), "", color));
        std::io::stdout().flush()?;
        return Ok(());
    }

    // 순위 변동 기준: 지금 화면(last)보다 앞선, 다른 집계 시각의 순위.
    // 성공했을 때만 바뀌므로 갱신에 실패해 last를 다시 그려도 변동 표시가 그대로 남는다.
    let mut base: HashMap<String, u64> = HashMap::new();
    let mut last: Option<Value> = None;
    let every = o.every;
    print!("\x1b[?25l\x1b[2J"); // 커서 숨김 (종료 시 main에서 복구)

    loop {
        let screen = match api_get(&http, &mut auth, "/api/v1/rankings", &query).await {
            Ok(result) => {
                fill_names(&http, &mut auth, &mut names, &symbols(&result)).await;
                if let Some(l) = last.as_ref().filter(|l| !same_snapshot(l, &result)) {
                    base = ranks(l);
                }
                let s = render(&o, &result, &names, &base, &format!("{every}초마다 갱신 · 정상 · Ctrl+C 종료"), color);
                last = Some(result);
                s
            }
            Err(e) => match &last {
                None => return Err(e), // 첫 조회부터 실패면 설정 문제일 가능성이 큼
                Some(l) => {
                    render(&o, l, &names, &base, &format!("{every}초마다 갱신 · 갱신 실패: {e:#} · Ctrl+C 종료"), color)
                }
            },
        };
        // 지우고 다시 그리면 깜빡이므로 덮어쓰고 줄 끝만 지운다
        let body = screen.replace('\n', "\x1b[K\n");
        let mut out = std::io::stdout().lock();
        let _ = write!(out, "\x1b[H{body}\x1b[K\x1b[J");
        let _ = out.flush();
        drop(out);
        sleep(Duration::from_secs(every)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn args(s: &str) -> Result<Option<Opts>> {
        parse_args(&s.split_whitespace().map(String::from).collect::<Vec<_>>())
    }

    fn opts(s: &str) -> Opts {
        args(s).unwrap().unwrap()
    }

    #[test]
    fn parse_defaults_and_options() {
        let o = opts("");
        assert_eq!((o.market.as_str(), o.kind, o.duration.as_str()), ("US", "MARKET_TRADING_VOLUME", "realtime"));
        assert_eq!((o.count, o.every, o.exclude_caution, o.once), (20, 3, false, false));

        let o = opts("kr amount -n 500 -e 1 -x --once");
        assert_eq!((o.market.as_str(), o.kind), ("KR", "MARKET_TRADING_AMOUNT"));
        assert_eq!((o.count, o.every, o.exclude_caution, o.once), (100, MIN_EVERY_SECS, true, true));

        let o = opts("US gainers");
        assert_eq!((o.kind, o.duration.as_str()), ("TOP_GAINERS", "1d"));
        assert_eq!(opts("MARKET_TRADING_VOLUME -d 1w").duration, "1w");
    }

    #[test]
    fn parse_errors_and_help() {
        assert!(args("-h").unwrap().is_none());
        assert!(args("kr --help").unwrap().is_none());
        assert!(args("bogus").is_err());
        assert!(args("-n").is_err());
        assert!(args("-n x").is_err());
        assert!(args("-d 2d").is_err());
        assert!(args("losers -d realtime").is_err());
    }

    #[test]
    fn krw_amount_units_and_boundaries() {
        assert_eq!(krw_amount(0.0), "0원");
        assert_eq!(krw_amount(5_000.0), "5,000원");
        assert_eq!(krw_amount(9_999.6), "1만");
        assert_eq!(krw_amount(12_345_678.0), "1,235만");
        assert_eq!(krw_amount(99_999_999.0), "1억");
        assert_eq!(krw_amount(123_400_000_000.0), "1,234억");
        assert_eq!(krw_amount(999_990_000_000.0), "1.00조");
        assert_eq!(krw_amount(12_340_000_000_000.0), "12.34조");
        assert_eq!(krw_amount(-1.0), "-");
        assert_eq!(krw_amount(f64::NAN), "-");
        assert_eq!(krw_amount(f64::INFINITY), "-");
    }

    #[test]
    fn price_and_commas() {
        assert_eq!(price_str(&json!("71500"), false), "71,500");
        assert_eq!(price_str(&json!(1234567.6), false), "1,234,568");
        assert_eq!(price_str(&json!("-1500"), false), "-1,500");
        assert_eq!(price_str(&json!("NaN"), false), "-");
        assert_eq!(price_str(&Value::Null, false), "-");
        assert_eq!(price_str(&json!("0.1234"), true), "$0.1234");
        assert_eq!(price_str(&json!("187.5"), true), "$187.50");
        assert_eq!(commas(999.0), "999");
        assert_eq!(commas(1000.0), "1,000");
        assert_eq!(commas(f64::NAN), "-");
    }

    #[test]
    fn rate_text_signs() {
        assert_eq!(rate_text(Some(0.0123)), ("+1.23%".to_string(), 1));
        assert_eq!(rate_text(Some(-0.05)), ("-5.00%".to_string(), -1));
        assert_eq!(rate_text(Some(0.0)), ("0.00%".to_string(), 0));
        assert_eq!(rate_text(Some(0.000001)), ("0.00%".to_string(), 0));
        assert_eq!(rate_text(Some(-0.000001)), ("0.00%".to_string(), 0));
        assert_eq!(rate_text(None), ("-".to_string(), 0));
    }

    #[test]
    fn store_names_only_records_missing_after_response() {
        let mut names = HashMap::new();
        let missing = vec!["AAPL".to_string(), "ZZZZ".to_string()];
        store_names(&mut names, &missing, &json!([{ "symbol": "aapl", "name": "애플" }]));
        assert_eq!(names.get("AAPL").map(String::as_str), Some("애플"));
        assert_eq!(names.get("ZZZZ").map(String::as_str), Some(""));
    }

    #[test]
    fn same_snapshot_needs_ranked_at() {
        let a = json!({ "rankedAt": "2026-12-16T10:00:00+09:00" });
        assert!(same_snapshot(&a, &a.clone()));
        assert!(!same_snapshot(&a, &json!({ "rankedAt": "2026-12-16T10:00:10+09:00" })));
        assert!(!same_snapshot(&json!({}), &json!({})));
    }

    fn sample() -> Value {
        json!({
            "rankedAt": "2026-12-16T10:00:00+09:00",
            "rankings": [
                { "rank": 1, "symbol": "005930", "tradingVolume": "1234567", "tradingAmount": "123400000000",
                  "price": { "lastPrice": "71500", "changeRate": "0.0123" } },
                { "rank": 2, "symbol": "000660", "tradingVolume": "100", "tradingAmount": "12340000000000",
                  "price": { "lastPrice": "180000", "changeRate": "-0.02" } },
                { "rank": 3, "symbol": "035420", "tradingVolume": "5",
                  "price": { "lastPrice": "200000", "changeRate": "0" } },
            ]
        })
    }

    #[test]
    fn render_columns_line_up() {
        let o = opts("kr amount");
        let names: HashMap<String, String> =
            [("005930", "삼성전자"), ("000660", "SK하이닉스")].map(|(a, b)| (a.into(), b.into())).into();
        let out = render(&o, &sample(), &names, &HashMap::new(), "", false);
        let lines: Vec<&str> = out.lines().collect();
        let header = lines[2];
        let rows = &lines[4..];
        assert_eq!(rows.len(), 3);
        // 종목명은 모든 줄에서 같은 칸에서 시작
        let name_col = width(&header[..header.find("종목명").unwrap()]);
        for (row, name) in rows.iter().zip(["삼성전자", "SK하이닉스"]) {
            assert_eq!(width(&row[..row.find(name).unwrap()]), name_col, "{row}");
        }
        assert_eq!(width(rows[2].trim_end()), name_col - 2, "{}", rows[2]);
        assert!(rows[0].contains("1,234억") && rows[1].contains("12.34조") && rows[2].contains(" -  "));
        assert!(rows[0].contains("+1.23%") && rows[1].contains("-2.00%"));
        assert!(rows[2].contains(" 0.00%") && !rows[2].contains("+0.00%"));
        assert!(!out.contains('\x1b'), "NO_COLOR면 이스케이프 없음");
    }

    #[test]
    fn render_rank_moves() {
        let o = opts("kr");
        let prev: HashMap<String, u64> = [("005930", 3), ("000660", 1)].map(|(a, b)| (a.into(), b)).into();
        let out = render(&o, &sample(), &HashMap::new(), &prev, "", false);
        let rows: Vec<&str> = out.lines().skip(4).collect();
        assert!(rows[0].contains("▲2 "), "{}", rows[0]);
        assert!(rows[1].contains("▼1 "), "{}", rows[1]);
        assert!(rows[2].contains("NEW "), "{}", rows[2]);
        let same: HashMap<String, u64> = ranks(&sample());
        let out = render(&o, &sample(), &HashMap::new(), &same, "", false);
        assert!(out.lines().skip(4).all(|r| r.contains("  - ")));
        // 색을 켜도 칸 폭은 같다
        let colored = render(&o, &sample(), &HashMap::new(), &prev, "", true);
        let strip = |s: &str| {
            let mut out = String::new();
            let mut it = s.chars();
            while let Some(c) = it.next() {
                if c == '\x1b' {
                    it.by_ref().find(|&c| c == 'm');
                } else {
                    out.push(c);
                }
            }
            out
        };
        assert_eq!(strip(&colored), render(&o, &sample(), &HashMap::new(), &prev, "", false));
    }
}
