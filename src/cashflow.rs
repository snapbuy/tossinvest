//! `toss-ticker cash <종목...>`: 기업의 현금흐름표를 표·막대·요약으로 출력
//!
//! 토스 Open API와 네이버 증권에는 현금흐름표가 없어서 야후 파이낸스에서 받는다.
//!   GET https://query1.finance.yahoo.com/ws/fundamentals-timeseries/v1/finance/timeseries/{심볼}
//!   type=annualX,quarterlyX,trailingX → 연간 4년, 최근 5분기, 최근 4분기 합
//!   국내 심볼은 코스피 .KS, 코스닥 .KQ (네이버 basic의 거래소로 정하고, 자료가 없으면 다른 쪽도 시도)
//! 종목명·시가총액·업종은 네이버 증권에서 받는다. 토스 자격증명은 필요 없다.
//! 잉여현금흐름(FCF) = 영업현금흐름 − 설비투자 (야후 계산값)

use std::{collections::BTreeMap, io::IsTerminal};

use anyhow::{anyhow, bail, Result};
use futures_util::{stream, StreamExt};
use serde_json::Value;
use toss_ticker::http::{get_public, Provider, Retry};
use toss_ticker::text::{pad, rpad};
use toss_ticker::{is_kr, with_commas};

use crate::fundamentals::{find_info_str, get_json, us_candidates};
use crate::watch;

pub const USAGE: &str = "\
사용법: toss-ticker cash <종목...> [-q]

  기업의 현금흐름표를 종목마다 출력합니다.
    표      연간 최근 4년 + 최근 4분기 합, 그리고 최근 5분기
    막대    영업·투자·재무·FCF의 크기와 방향 (+ 빨강, - 파랑)
    요약    현금흐름 유형, 순이익 대비 영업현금, FCF 수익률, 배당·자사주

  -q, --quarter   막대를 연간 대신 분기로 그림

  영업  장사로 번 현금            투자  설비·주식·채권 등에 쓴(-) 현금
  재무  빌리거나(+) 갚은(-) 돈, 배당·자사주
  FCF   잉여현금흐름 = 영업 − 설비투자. 빚 상환·배당·자사주에 쓸 수 있는 돈

  은행·보험·증권사는 예금·대출·운용자산이 영업현금에 섞여서 일반 기업처럼 읽으면 안 됩니다.
  자료: 야후 파이낸스(현금흐름표), 네이버 증권(종목명·시가총액). 토스 자격증명 없이 됩니다.

  종목: 국내 6자리 코드(005930) 또는 해외 티커(AAPL). 쉼표나 공백으로 여러 개. ETF는 없음.

  예: toss-ticker cash 005930
      toss-ticker cash NVDA AAPL -q";

const CONCURRENCY: usize = 4;
/// 막대 한쪽(+ 또는 -)의 최대 칸 수
const BAR: usize = 24;
pub const RED: &str = "\x1b[31m";
pub const BLUE: &str = "\x1b[34m";
pub const BOLD: &str = "\x1b[1m";
pub const DIM: &str = "\x1b[2m";
pub const RST: &str = "\x1b[0m";

/// 소문자만 명령. 대문자는 종목 티커로 본다
pub fn is_cmd(a: &str) -> bool {
    matches!(a, "cash" | "--cash")
}

#[derive(Debug, PartialEq)]
pub struct Opts {
    pub symbols: Vec<String>,
    /// 막대를 분기로
    pub quarter: bool,
}

/// 종목 인자만 골라 중복 없이. 도움말이거나 종목이 없으면 Ok(None)
pub fn parse_symbols(args: &[String], usage: &str) -> Result<Option<Vec<String>>> {
    let mut symbols = Vec::new();
    for a in args {
        if a == "-h" || a == "--help" {
            return Ok(None);
        }
        for c in watch::split_codes(a) {
            if c.starts_with('-') || !watch::valid_code(&c) {
                bail!("알 수 없는 종목코드·옵션: {c}\n\n{usage}");
            }
            if !symbols.contains(&c) {
                symbols.push(c);
            }
        }
    }
    Ok((!symbols.is_empty()).then_some(symbols))
}

/// args[0]은 "cash". 도움말이거나 종목이 없으면 Ok(None)
pub fn parse_args(args: &[String]) -> Result<Option<Opts>> {
    let (flags, rest): (Vec<String>, Vec<String>) =
        args.iter().skip(1).cloned().partition(|a| a == "-q" || a == "--quarter");
    Ok(parse_symbols(&rest, USAGE)?.map(|symbols| Opts { symbols, quarter: !flags.is_empty() }))
}

// ───────────────────────── 자료 ─────────────────────────

/// 한 기간의 현금흐름 (원 통화 그대로). 야후에 없는 칸은 None
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Flow {
    pub operating: Option<f64>,
    pub investing: Option<f64>,
    pub financing: Option<f64>,
    /// 설비투자 (나간 돈이라 음수)
    pub capex: Option<f64>,
    pub free: Option<f64>,
    pub net_income: Option<f64>,
    pub dividends: Option<f64>,
    pub buyback: Option<f64>,
    pub revenue: Option<f64>,
    pub depreciation: Option<f64>,
    pub operating_income: Option<f64>,
}

type Slot = fn(&mut Flow) -> &mut Option<f64>;

const FIELDS: [(&str, Slot); 11] = [
    ("OperatingCashFlow", |f| &mut f.operating),
    ("InvestingCashFlow", |f| &mut f.investing),
    ("FinancingCashFlow", |f| &mut f.financing),
    ("CapitalExpenditure", |f| &mut f.capex),
    ("FreeCashFlow", |f| &mut f.free),
    ("NetIncome", |f| &mut f.net_income),
    ("CashDividendsPaid", |f| &mut f.dividends),
    ("RepurchaseOfCapitalStock", |f| &mut f.buyback),
    // TotalRevenue는 이 주소에서 값이 오지 않는다
    ("OperatingRevenue", |f| &mut f.revenue),
    ("ReconciledDepreciation", |f| &mut f.depreciation),
    ("OperatingIncome", |f| &mut f.operating_income),
];

impl Flow {
    /// 현금흐름 항목이 하나라도 있는지 (순이익만 있는 기간은 현금흐름 표에 넣지 않음)
    fn has_cash(&self) -> bool {
        self.operating.or(self.investing).or(self.financing).or(self.free).is_some()
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Statement {
    pub currency: String,
    /// (기간 끝 날짜, 값) 오래된 순
    pub annual: Vec<(String, Flow)>,
    pub quarterly: Vec<(String, Flow)>,
    /// 최근 4분기 합
    pub trailing: Option<(String, Flow)>,
}

impl Statement {
    /// 최근 4분기 합. 막 결산한 회사는 마지막 연도와 같아서 None
    pub fn newer_trailing(&self) -> Option<&(String, Flow)> {
        self.trailing.as_ref().filter(|(d, _)| self.annual.last().is_none_or(|(last, _)| d > last))
    }
}

/// 야후 fundamentals-timeseries 응답 → Statement. 재무제표 자료가 없으면(ETF·없는 종목) None
pub fn parse_statement(v: &Value) -> Option<Statement> {
    let mut by_period: [BTreeMap<String, Flow>; 3] = Default::default();
    let mut currency = String::new();
    for series in v["timeseries"]["result"].as_array()? {
        let Some(kind) = series["meta"]["type"][0].as_str() else { continue };
        let Some((i, field)) = ["annual", "quarterly", "trailing"]
            .iter()
            .enumerate()
            .find_map(|(i, p)| kind.strip_prefix(p).map(|field| (i, field)))
        else {
            continue;
        };
        let Some((_, slot)) = FIELDS.iter().find(|(name, _)| *name == field) else { continue };
        // 값이 없는 해는 배열에 null로 들어온다
        for p in series[kind].as_array().into_iter().flatten() {
            let (Some(date), Some(raw)) = (p["asOfDate"].as_str(), p["reportedValue"]["raw"].as_f64()) else {
                continue;
            };
            if let (true, Some(c)) = (currency.is_empty(), p["currencyCode"].as_str()) {
                currency = c.to_string();
            }
            *slot(by_period[i].entry(date.to_string()).or_default()) = Some(raw);
        }
    }
    let [annual, quarterly, trailing] =
        by_period.map(|m| m.into_iter().filter(|(_, f)| f.has_cash() || f.net_income.is_some()).collect());
    let annual: Vec<(String, Flow)> = annual;
    let quarterly: Vec<(String, Flow)> = quarterly;
    // 예전 기준일의 합이 섞여 오기도 해서 가장 최근 것만 쓴다
    let trailing = Vec::pop(&mut { trailing });
    if annual.is_empty() && quarterly.is_empty() {
        return None;
    }
    Some(Statement { currency, annual, quarterly, trailing })
}

/// 네이버에서 받는 종목 정보
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Info {
    pub name: String,
    /// (시가총액, 통화)
    pub cap: Option<(f64, String)>,
    /// 은행·보험·증권
    pub financial: bool,
    pub kosdaq: bool,
}

/// "1,075조 1,306억", "3조 4,039억 USD" → 숫자
pub fn parse_korean_amount(s: &str) -> Option<f64> {
    let (mut total, mut digits) = (0.0, String::new());
    for c in s.chars() {
        let unit = match c {
            '0'..='9' | '.' => {
                digits.push(c);
                continue;
            }
            '조' => 1e12,
            '억' => 1e8,
            '만' => 1e4,
            _ => continue,
        };
        total += digits.parse::<f64>().ok()? * unit;
        digits.clear();
    }
    (total > 0.0).then_some(total)
}

/// 네이버 국내 업종 코드 중 은행·증권·손해보험·생명보험·카드
const KR_FINANCIAL: [&str; 5] = ["301", "321", "315", "330", "337"];

/// 국내는 integration + basic, 해외는 basic을 둘 다 넘긴다
pub fn parse_info(info: &Value, basic: &Value) -> Info {
    let kr = info["totalInfos"].is_array();
    let list = if kr { &info["totalInfos"] } else { &info["stockItemTotalInfos"] };
    let currency = if kr { Some("KRW") } else { info["currencyType"]["code"].as_str() };
    let cap = find_info_str(list, "marketValue").and_then(parse_korean_amount);
    let financial = match info["industryCode"].as_str() {
        Some(c) => KR_FINANCIAL.contains(&c),
        None => info["industryCodeType"]["industryGroupKor"]
            .as_str()
            .is_some_and(|g| ["은행", "보험", "증권", "투자", "대출"].iter().any(|k| g.contains(k))),
    };
    Info {
        name: info["stockName"].as_str().or(basic["stockName"].as_str()).unwrap_or_default().to_string(),
        cap: cap.zip(currency.map(String::from)),
        financial,
        kosdaq: basic["stockExchangeType"]["code"].as_str() == Some("KQ"),
    }
}

async fn fetch_info(http: &reqwest::Client, code: &str) -> Info {
    if is_kr(code) {
        let base = format!("https://m.stock.naver.com/api/stock/{code}");
        let (info_url, basic_url) = (format!("{base}/integration"), format!("{base}/basic"));
        let (info, basic) = tokio::join!(get_json(http, &info_url), get_json(http, &basic_url));
        return parse_info(&info.unwrap_or(Value::Null), &basic.unwrap_or(Value::Null));
    }
    for c in us_candidates(code) {
        if let Ok(v) = get_json(http, &format!("https://api.stock.naver.com/stock/{c}/basic")).await {
            if v["reutersCode"].is_string() {
                return parse_info(&v, &v);
            }
        }
    }
    Info::default()
}

/// 야후에서 차례로 시도할 심볼
pub fn yahoo_symbols(code: &str, kosdaq: bool) -> Vec<String> {
    if !is_kr(code) {
        return vec![code.replace('.', "-")]; // BRK.B → BRK-B
    }
    let (first, second) = if kosdaq { ("KQ", "KS") } else { ("KS", "KQ") };
    vec![format!("{code}.{first}"), format!("{code}.{second}")]
}

/// `cash`·`cpx`·`np`·`rev`가 쓰는 야후 항목 이름 (쉼표로 이음)
fn flow_types() -> String {
    series_types(&["annual", "quarterly", "trailing"], FIELDS.iter().map(|(name, _)| *name))
}

/// 기간 종류 × 항목 이름 → 야후 `type` 인자
pub fn series_types<'a>(periods: &[&str], names: impl Iterator<Item = &'a str> + Clone) -> String {
    let all: Vec<String> = periods.iter().flat_map(|p| names.clone().map(move |n| format!("{p}{n}"))).collect();
    all.join(",")
}

async fn fetch_series<T>(
    http: &reqwest::Client,
    code: &str,
    kosdaq: bool,
    types: &str,
    parse: impl Fn(&Value) -> Option<T>,
) -> Result<T> {
    // 끝 시각이 너무 먼 미래(2100년 등)면 야후가 오류 없이 빈 자료를 준다 → 내일까지
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let until = (now + 86_400).to_string();
    for sym in yahoo_symbols(code, kosdaq) {
        let url = format!("https://query1.finance.yahoo.com/ws/fundamentals-timeseries/v1/finance/timeseries/{sym}");
        let query = [("symbol", sym.as_str()), ("type", types), ("period1", "1262304000"), ("period2", until.as_str())];
        let v = get_public(http, Provider::Yahoo, &url, &query, Retry::READ).await?;
        if let Some(s) = parse(&v) {
            return Ok(s);
        }
    }
    Err(anyhow!("야후에 재무제표가 없음 (ETF이거나 없는 종목코드)"))
}

// ───────────────────────── 표시 ─────────────────────────

/// 표에 쓸 단위. 가장 큰 값에 맞춰 종목마다 하나로 통일
#[derive(Debug, Clone, PartialEq)]
pub struct Unit {
    div: f64,
    decimals: usize,
    pub label: String,
}

impl Unit {
    pub fn of(currency: &str, max: f64) -> Unit {
        let cur = match currency {
            "KRW" => "원".to_string(),
            "USD" => " 달러".to_string(),
            c => format!(" {c}"),
        };
        let (div, decimals, name) = match max {
            m if currency == "KRW" && m >= 1e13 => (1e12, 1, "조"),
            m if currency == "KRW" && m >= 1e10 => (1e8, 0, "억"),
            m if m >= 1e11 => (1e8, 0, "억"),
            m if m >= 1e9 => (1e8, 1, "억"),
            _ => (1e6, 1, "백만"),
        };
        Unit { div, decimals, label: format!("{name}{cur}") }
    }

    /// 단위 하나의 크기 (조원이면 1e12)
    pub fn scale(&self) -> f64 {
        self.div
    }

    pub fn num(&self, v: f64) -> String {
        let s = format!("{:.*}", self.decimals, (v / self.div).abs());
        let s = with_commas(&s).unwrap_or(s);
        let zero = !s.chars().any(|c| ('1'..='9').contains(&c));
        if v < 0.0 && !zero {
            format!("-{s}")
        } else {
            s
        }
    }

    pub fn with_label(&self, v: f64) -> String {
        format!("{}{}", self.num(v), self.label)
    }
}

/// 영업·투자·재무 현금흐름의 부호로 본 유형
pub fn pattern(f: &Flow) -> Option<&'static str> {
    let (o, i, n) = (f.operating? > 0.0, f.investing? > 0.0, f.financing? > 0.0);
    Some(match (o, i, n) {
        (true, false, false) => "번 돈으로 투자하고 빚 상환·주주환원까지 함 (성숙·우량형)",
        (true, false, true) => "번 돈에 외부 자금을 더해 투자를 늘림 (성장형)",
        (true, true, false) => "번 돈과 자산 매각·회수로 빚 상환·주주환원 (정리·환원형)",
        (true, true, true) => "영업·투자·재무 모두 유입, 현금을 쌓는 중 (현금 축적형)",
        (false, false, true) => "장사로는 현금이 나가고 외부 자금으로 투자 (초기 성장·자금 의존형)",
        (false, true, true) => "자산 매각과 외부 자금으로 영업 유출을 메움 (주의)",
        (false, true, false) => "자산을 팔아 영업 유출을 메우고 빚을 갚음 (주의)",
        (false, false, false) => "세 곳 모두 유출, 쌓아 둔 현금을 쓰는 중 (주의)",
    })
}

fn paint(s: &str, v: Option<f64>, color: bool) -> String {
    match v {
        Some(x) if color && x > 0.0 => format!("{RED}{s}{RST}"),
        Some(x) if color && x < 0.0 => format!("{BLUE}{s}{RST}"),
        _ => s.to_string(),
    }
}

/// 두 기간 끝 날짜 사이의 개월 수 ("2026-06-30", "2026-09-30" → 3)
pub fn months_apart(from: &str, to: &str) -> Option<i32> {
    let months = |date: &str| {
        let mut it = date.split('-').map(|x| x.parse::<i32>().ok());
        Some(it.next()?? * 12 + it.next()??)
    };
    Some(months(to)? - months(from)?)
}

pub fn month(date: &str) -> &str {
    date.get(..7).unwrap_or(date)
}

fn table(rows: &[(String, Flow)], first: &str, u: &Unit, color: bool) -> String {
    let mut out = pad(first, 11);
    for h in ["영업", "투자", "재무", "설비투자", "FCF", "순이익"] {
        out += &rpad(h, 11);
    }
    out += "\n";
    out += &"-".repeat(77);
    out += "\n";
    for (label, f) in rows {
        out += &pad(label, 11);
        for (k, v) in [f.operating, f.investing, f.financing, f.capex, f.free, f.net_income].into_iter().enumerate() {
            let cell = rpad(&v.map_or("-".into(), |x| u.num(x)), 11);
            // 설비투자는 늘 음수라 색을 빼서 영업·투자·재무·FCF가 눈에 띄게
            out += &if k == 3 { cell } else { paint(&cell, v, color) };
        }
        out += "\n";
    }
    out
}

/// 가운데 0을 두고 -는 왼쪽, +는 오른쪽으로 뻗는 막대
fn bars(rows: &[(String, Flow)], u: &Unit, color: bool) -> String {
    let items = |f: &Flow| [("영업", f.operating), ("투자", f.investing), ("재무", f.financing), ("FCF", f.free)];
    let max = rows.iter().flat_map(|(_, f)| items(f)).filter_map(|(_, v)| v).fold(0.0, |m: f64, v| m.max(v.abs()));
    let mut out = String::new();
    for (label, f) in rows {
        for (k, (name, v)) in items(f).into_iter().enumerate() {
            out += &pad(if k == 0 { label } else { "" }, 11);
            out += &pad(name, 5);
            let Some(x) = v else {
                out += &format!("{}│ -\n", " ".repeat(BAR));
                continue;
            };
            let n = if max > 0.0 { (x.abs() / max * BAR as f64).round() as usize } else { 0 };
            // 0이 아닌데 반올림으로 사라지는 값은 반 칸으로
            let bar = match n {
                0 if x < 0.0 => "▐".to_string(),
                0 if x > 0.0 => "▌".to_string(),
                _ => "█".repeat(n),
            };
            let (neg, pos) = if x < 0.0 { (bar.as_str(), "") } else { ("", bar.as_str()) };
            let pad = " ".repeat(BAR - neg.chars().count());
            let gap = if pos.is_empty() { "" } else { " " };
            out += &format!("{pad}{}│{}{gap}{}\n", paint(neg, v, color), paint(pos, v, color), u.num(x));
        }
        out += "\n";
    }
    out
}

/// 요약 문장들. `f`는 최근 4분기 합(없으면 마지막 연도)
fn summary(period: &str, f: &Flow, info: &Info, currency: &str, u: &Unit) -> Vec<String> {
    let mut out = Vec::new();
    if info.financial {
        out.push(
            "금융회사: 예금·대출·운용자산이 영업현금에 섞여 있어 영업·FCF를 일반 기업처럼 읽으면 안 됩니다".to_string(),
        );
    } else {
        if let Some(p) = pattern(f) {
            out.push(format!("유형: {p}"));
        }
        if let (Some(o), Some(n)) = (f.operating, f.net_income) {
            // 순이익이 0 이하면 비율에 뜻이 없다
            if n > 0.0 {
                let r = o / n;
                let note =
                    if r >= 1.0 { "이익이 현금으로 들어옴" } else { "이익보다 현금이 덜 들어옴" };
                out.push(format!("영업현금 ÷ 순이익: {r:.2}배 ({note})"));
            } else {
                out.push(format!("영업현금 {} / 순이익 {} (적자)", u.with_label(o), u.with_label(n)));
            }
        }
        match (f.free, &info.cap) {
            // 재무제표 통화와 시가총액 통화가 다르면(TSM 등 ADR) 비교할 수 없다
            (Some(v), Some((cap, c))) if c == currency => {
                out.push(format!("FCF 수익률: {:.2}% (FCF ÷ 시가총액)", v / cap * 100.0))
            }
            (Some(_), Some((_, c))) => out.push(format!("FCF 수익률: 계산 안 함 (재무제표 {currency}, 시가총액 {c})")),
            _ => {}
        }
    }
    // 돌려준 돈은 야후에 음수로 들어온다
    let paid = |v: Option<f64>| v.map_or(0.0, |x| -x);
    let (d, b) = (paid(f.dividends), paid(f.buyback));
    if d + b > 0.0 {
        let share = match f.free {
            Some(v) if v > 0.0 && !info.financial => format!(" = FCF의 {:.0}%", (d + b) / v * 100.0),
            _ => String::new(),
        };
        out.push(format!("주주환원: 배당 {} + 자사주 {}{share}", u.with_label(d), u.with_label(b)));
    }
    if !out.is_empty() {
        out.insert(0, format!("요약 ({period})"));
    }
    out
}

pub fn render(code: &str, info: &Info, s: &Statement, quarter: bool, color: bool) -> Result<String> {
    let (bold, dim, rst) = if color { (BOLD, DIM, RST) } else { ("", "", "") };
    let mut years: Vec<_> =
        s.annual.iter().filter(|(_, f)| f.has_cash()).map(|(d, f)| (month(d).to_string(), f.clone())).collect();
    let ttm = s.newer_trailing().filter(|(_, f)| f.has_cash());
    if let Some((_, f)) = ttm {
        years.push(("최근4분기".into(), f.clone()));
    }
    let quarters: Vec<_> =
        s.quarterly.iter().filter(|(_, f)| f.has_cash()).map(|(d, f)| (month(d).to_string(), f.clone())).collect();
    if years.is_empty() && quarters.is_empty() {
        bail!("야후에 현금흐름 항목이 없음");
    }

    let max = years
        .iter()
        .chain(&quarters)
        .flat_map(|(_, f)| [f.operating, f.investing, f.financing, f.capex, f.free, f.net_income])
        .flatten()
        .fold(0.0, |m: f64, v| m.max(v.abs()));
    let u = Unit::of(&s.currency, max);

    let name = if info.name.is_empty() { String::new() } else { format!("{} ", info.name) };
    let mut out = format!("{bold}{name}({code}) 현금흐름{rst}  단위: {}", u.label);
    if let Some((d, _)) = ttm {
        out += &format!(", 최근4분기 = {}까지 1년", month(d));
    }
    out += "\n\n";
    if !years.is_empty() {
        out += &table(&years, "연간", &u, color);
        out += "\n";
    }
    if !quarters.is_empty() {
        out += &table(&quarters, "분기", &u, color);
        out += "\n";
    }
    let chart = if (quarter && !quarters.is_empty()) || years.is_empty() { &quarters } else { &years };
    out += &bars(chart, &u, color);
    if let Some((period, f)) = years.last() {
        for (i, l) in summary(period, f, info, &s.currency, &u).iter().enumerate() {
            out += &if i == 0 { format!("{bold}{l}{rst}\n") } else { format!("  {l}\n") };
        }
    }
    out += &format!("{dim}FCF = 영업 − 설비투자. 자료: 야후 파이낸스, 시가총액은 네이버 증권{rst}\n");
    Ok(out)
}

pub async fn run(o: Opts) -> Result<()> {
    show(&o.symbols, |code, info, s, color| render(code, info, s, o.quarter, color)).await
}

/// 종목마다 현금흐름·손익 자료를 받아 `render` 결과를 출력 (`cpx`·`np`·`rev`도 같이 씀)
pub async fn show(symbols: &[String], render: impl Fn(&str, &Info, &Statement, bool) -> Result<String>) -> Result<()> {
    show_with(symbols, &flow_types(), parse_statement, render).await
}

/// 종목마다 야후 `types` 항목을 받아 `render` 결과를 입력 순서대로 출력
pub async fn show_with<T>(
    symbols: &[String],
    types: &str,
    parse: impl Fn(&Value) -> Option<T> + Copy,
    render: impl Fn(&str, &Info, &T, bool) -> Result<String>,
) -> Result<()> {
    let http = toss_ticker::http::client(toss_ticker::http::READ_TIMEOUT)?;
    let http = &http;
    let color = std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none();
    let mut results = stream::iter(symbols.iter())
        .map(|c| async move {
            let info = fetch_info(http, c).await;
            let s = fetch_series(http, c, info.kosdaq, types, parse).await;
            (c, info, s)
        })
        .buffered(CONCURRENCY);
    let (mut shown, mut failed) = (0, Vec::new());
    while let Some((code, info, s)) = results.next().await {
        match s.and_then(|s| render(code, &info, &s, color)) {
            Ok(text) => {
                if shown > 0 {
                    println!("\n{}\n", "═".repeat(77));
                }
                shown += 1;
                print!("{text}");
            }
            Err(e) => failed.push(format!("{code}: {e:#}")),
        }
    }
    if shown == 0 {
        bail!("{}", failed.join("\n"));
    }
    for f in failed {
        eprintln!("{f}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn a(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    fn series(kind: &str, cur: &str, vals: &[(&str, f64)]) -> Value {
        let mut list: Vec<Value> = vals
            .iter()
            .map(|(d, v)| json!({"asOfDate": d, "currencyCode": cur, "reportedValue": {"raw": v}}))
            .collect();
        list.insert(0, Value::Null);
        json!({"meta": {"symbol": ["X"], "type": [kind]}, kind: list})
    }

    fn samsung() -> Value {
        let (y, t) = ("2025-12-31", "2026-09-30");
        json!({"timeseries": {"error": null, "result": [
            series("annualOperatingCashFlow", "KRW", &[("2024-12-31", 72.98e12), (y, 85.32e12)]),
            series("annualInvestingCashFlow", "KRW", &[("2024-12-31", -85.38e12), (y, -68.51e12)]),
            series("annualFinancingCashFlow", "KRW", &[("2024-12-31", -7.80e12), (y, -13.48e12)]),
            // 현금흐름 없이 자사주만 있는 해
            series("annualRepurchaseOfCapitalStock", "KRW", &[("2021-12-31", -1e9), (y, -8.19e12)]),
            series("quarterlyOperatingCashFlow", "KRW", &[(t, 98.59e12)]),
            series("quarterlyFreeCashFlow", "KRW", &[("2026-06-30", 90.30e12), (t, 70.92e12)]),
            series("trailingOperatingCashFlow", "KRW", &[("2025-03-31", 1e12), (t, 272.74e12)]),
            series("trailingInvestingCashFlow", "KRW", &[(t, -190.51e12)]),
            series("trailingFinancingCashFlow", "KRW", &[(t, -41.88e12)]),
            series("trailingFreeCashFlow", "KRW", &[(t, 201.02e12)]),
            series("trailingNetIncome", "KRW", &[(t, 212.87e12)]),
            series("trailingCashDividendsPaid", "KRW", &[(t, -11.13e12)]),
            series("trailingRepurchaseOfCapitalStock", "KRW", &[(t, -25.82e12)]),
            {"meta": {"symbol": ["X"], "type": ["annualTotalRevenue"]}}
        ]}})
    }

    #[test]
    fn args_and_symbols() {
        assert!(is_cmd("cash") && is_cmd("--cash") && !is_cmd("CASH") && !is_cmd("cov"));
        let o = parse_args(&a(&["cash", "005930,nvda", "-q", "NVDA"])).unwrap().unwrap();
        assert_eq!(o, Opts { symbols: a(&["005930", "NVDA"]), quarter: true });
        assert!(parse_args(&a(&["cash"])).unwrap().is_none());
        assert!(parse_args(&a(&["cash", "NVDA", "--help"])).unwrap().is_none());
        assert!(parse_args(&a(&["cash", "NVDA", "-x"])).is_err());
        assert_eq!(yahoo_symbols("196170", true), ["196170.KQ", "196170.KS"]);
        assert_eq!(yahoo_symbols("005930", false)[0], "005930.KS");
        assert_eq!(yahoo_symbols("BRK.B", false), ["BRK-B"]);
    }

    #[test]
    fn parses_statement() {
        let s = parse_statement(&samsung()).unwrap();
        assert_eq!(s.currency, "KRW");
        assert_eq!(s.annual.iter().map(|x| x.0.as_str()).collect::<Vec<_>>(), ["2024-12-31", "2025-12-31"]);
        assert_eq!(s.annual[1].1.buyback, Some(-8.19e12));
        assert_eq!((s.quarterly[0].1.operating, s.quarterly[0].1.free), (None, Some(90.30e12)));
        let (d, t) = s.trailing.unwrap();
        assert_eq!((d.as_str(), t.operating), ("2026-09-30", Some(272.74e12)));
        // ETF·없는 종목: 항목 이름만 오고 값이 없음
        let empty =
            json!({"timeseries": {"result": [{"meta": {"symbol": ["SPY"], "type": ["annualOperatingCashFlow"]}}]}});
        assert_eq!(parse_statement(&empty), None);
    }

    #[test]
    fn parses_naver_info() {
        assert_eq!(parse_korean_amount("1,075조 1,306억"), Some(1075.1306e12));
        assert_eq!(parse_korean_amount("3조 4,039억 USD"), Some(3.4039e12));
        assert_eq!(parse_korean_amount("-"), None);
        let kr = json!({"stockName": "KB금융", "industryCode": "301",
            "totalInfos": [{"code": "marketValue", "value": "50조 9,686억"}]});
        let i = parse_info(&kr, &json!({"stockExchangeType": {"code": "KS"}}));
        assert_eq!((i.name.as_str(), i.financial, i.kosdaq), ("KB금융", true, false));
        assert_eq!(i.cap, Some((50.9686e12, "KRW".into())));
        let us = json!({"stockName": "엔비디아", "currencyType": {"code": "USD"},
            "industryCodeType": {"industryGroupKor": "반도체"},
            "stockItemTotalInfos": [{"code": "marketValue", "value": "3조 4,039억 USD"}]});
        let i = parse_info(&us, &us);
        assert_eq!((i.financial, i.cap), (false, Some((3.4039e12, "USD".into()))));
    }

    #[test]
    fn renders_tables_bars_summary() {
        let s = parse_statement(&samsung()).unwrap();
        let info = Info { name: "삼성전자".into(), cap: Some((1075.13e12, "KRW".into())), ..Default::default() };
        let t = render("005930", &info, &s, false, false).unwrap();
        assert!(!t.contains('\x1b'));
        assert!(t.contains("단위: 조원, 최근4분기 = 2026-09까지 1년"), "{t}");
        assert!(t.contains("272.7") && t.contains("-190.5"), "{t}");
        assert!(t.contains("성숙·우량형") && t.contains("1.28배"), "{t}");
        assert!(t.contains("FCF 수익률: 18.70%"), "{t}");
        assert!(t.contains("배당 11.1조원 + 자사주 25.8조원 = FCF의 18%"), "{t}");
        // 가장 큰 값이 막대를 꽉 채우고, 음수는 0 왼쪽
        assert!(t.contains(&format!("│{} 272.7", "█".repeat(BAR))), "{t}");
        assert!(t.contains("█│-190.5"), "{t}");
        let q = render("005930", &info, &s, true, true).unwrap();
        assert!(q.contains(RED) && q.contains(BLUE), "{q}");
        assert!(q.contains(&format!("{RED}{}{RST} 98.6", "█".repeat(BAR))), "{q}");
    }

    #[test]
    fn summary_exceptions() {
        let f = Flow { operating: Some(2e9), free: Some(1e9), net_income: Some(-1e9), ..Default::default() };
        let u = Unit::of("TWD", 2e9);
        let usd_cap = Info { cap: Some((1e12, "USD".into())), ..Default::default() };
        let t = summary("최근4분기", &f, &usd_cap, "TWD", &u).join("\n");
        assert!(t.contains("계산 안 함") && t.contains("(적자)") && !t.contains("유형"), "{t}");
        let bank = Info { financial: true, ..usd_cap };
        let t = summary("최근4분기", &f, &bank, "TWD", &u).join("\n");
        assert!(t.contains("금융회사") && !t.contains("FCF 수익률"), "{t}");
    }

    #[test]
    fn units_and_pattern() {
        assert_eq!(Unit::of("KRW", 3e11).with_label(-1234.5e8), "-1,234억원");
        assert_eq!(Unit::of("USD", 1.5e11).with_label(1027.18e8), "1,027억 달러");
        assert_eq!(Unit::of("USD", 5e7).with_label(12.34e6), "12.3백만 달러");
        assert_eq!(Unit::of("KRW", 3e13).num(-1e9), "0.0");
        let f = |o, i, n| Flow { operating: Some(o), investing: Some(i), financing: Some(n), ..Default::default() };
        assert!(pattern(&f(1.0, -1.0, 1.0)).unwrap().contains("성장형"));
        assert!(pattern(&f(-1.0, -1.0, -1.0)).unwrap().contains("주의"));
        assert_eq!(pattern(&Flow::default()), None);
    }
}
