//! `toss-ticker sd [기간] <종목...>`: 최근 N거래일 일간 수익률 표준편차(σ)와 σ 익절 목표를 종목마다 한 줄씩 출력
//!
//! 주문은 내지 않는다 (예전 `toss-order sd <종목>`의 조회 기능). σ로 실제 주문을 내는 것은
//! `toss-order sd <종목> <수량>`·`sdma`이고, σ는 같은 정의([`toss_ticker::sigma`])·같은 일봉(끝난 봉만)으로 계산한다.
//!
//!   익절 수익률 = (1 + 왕복 비용) × (1 + k×σ) - 1,  감시가 ≈ 현재가 × (1 + 익절 수익률)

use std::{io::IsTerminal, time::Duration};

use anyhow::{anyhow, bail, Result};
use serde_json::Value;
use toss_ticker::sigma::{daily_sigma, DailySigma, MIN_RETURNS, SIGMA_DAYS, SIGMA_DAYS_RANGE};
use toss_ticker::{api_get, is_kr, normalize_code, prob, strategy::completed, TokenCache};

use crate::chart::fmt_price;
use crate::watch::{self, left, right};

const FETCH_CONCURRENCY: usize = 8;

pub const USAGE: &str = "\
사용법: toss-ticker sd [기간] <종목...> [옵션]

  최근 N거래일(기본 250) 전일 대비 종가 수익률의 표준편차 σ와, 비용(수수료·세금)을 빼고
  σ만큼 남는 익절 수익률·감시가(현재가 기준)를 종목마다 한 줄로 보여 줍니다. 주문은 내지 않습니다.
  끝난 봉만 씁니다 (장중의 오늘 봉은 뺌). toss-order sd·sdma가 주문할 때 쓰는 σ와 같습니다.

  기간      명령 바로 뒤 숫자(10~1000거래일). 예: sd 30 005930  (-n 30과 같음)
  종목      국내 6자리 코드(005930) 또는 해외 티커(AAPL). 쉼표나 공백으로 여러 개.
            생략하면 관심종목(toss-ticker watch 목록).

  옵션:
    -n, --days N     σ 산출기간 (거래일, 기본 250)
    -k, --mult K     σ 배수 (기본 1, 예: 1.5). 익절 = (1+비용)(1+K×σ) - 1
    -f, --fee PCT    왕복 비용 % (기본 국내 0.23, 미국 0.2)

  주문까지 하려면: toss-order sd <종목> <수량> [-p 가격]  /  toss-order sdma <종목> [수량|all]

  예: toss-ticker sd 005930
      toss-ticker sd 60 AAPL NVDA
      toss-ticker sd 005930 -k 1.5";

#[derive(Debug, PartialEq)]
pub struct Opts {
    pub days: usize,
    pub k: f64,
    /// None이면 종목 시장별 기본값
    pub fee: Option<f64>,
    /// 비어 있으면 관심종목
    pub symbols: Vec<String>,
}

pub fn is_cmd(cmd: &str) -> bool {
    matches!(cmd, "sd" | "--sd" | "sigma")
}

/// 기간 인자: 4자리 이하 숫자 (국내 종목코드는 6자리)
fn as_days(a: &str) -> Option<usize> {
    (!a.is_empty() && a.len() <= 4 && a.bytes().all(|b| b.is_ascii_digit())).then(|| a.parse().ok()).flatten()
}

/// args[0]은 "sd". 도움말이면 Ok(None)
pub fn parse_args(args: &[String]) -> Result<Option<Opts>> {
    let mut days: Option<usize> = None;
    let mut k = 1.0;
    let mut fee = None;
    let mut symbols: Vec<String> = Vec::new();
    let mut it = args.iter().skip(1).peekable();
    // 명령 바로 뒤 숫자는 기간
    if let Some(d) = it.peek().and_then(|a| as_days(a)) {
        days = Some(d);
        it.next();
    }
    while let Some(a) = it.next() {
        let mut value = |name: &str| it.next().cloned().ok_or_else(|| anyhow!("{name} 값이 필요합니다\n\n{USAGE}"));
        match a.as_str() {
            "-h" | "--help" => return Ok(None),
            "-n" | "--days" => {
                if days.is_some() {
                    bail!("σ 산출기간을 두 번 지정했습니다\n\n{USAGE}");
                }
                let v = value(a)?;
                days = Some(v.parse().map_err(|_| anyhow!("--days는 숫자(거래일): {v}"))?);
            }
            "-k" | "--mult" => {
                let v = value(a)?;
                k = v.trim_end_matches(['x', '*']).parse().map_err(|_| anyhow!("--mult는 숫자 (예: 1.5): {v}"))?;
                if !(k > 0.0 && k <= 10.0) {
                    bail!("σ 배수는 0보다 크고 10 이하여야 합니다: {v}");
                }
            }
            "-f" | "--fee" => {
                let v = value(a)?;
                let f: f64 = v.trim_end_matches('%').parse().map_err(|_| anyhow!("--fee는 % 숫자 (예: 0.23): {v}"))?;
                if !(0.0..=5.0).contains(&f) {
                    bail!("--fee는 0~5% 사이로 지정하세요: {v}");
                }
                fee = Some(f);
            }
            _ => {
                for c in a.split(|c: char| c == ',' || c.is_whitespace()).filter(|c| !c.is_empty()) {
                    let c = normalize_code(c);
                    if c.starts_with('-') || !watch::valid_code(&c) {
                        bail!("알 수 없는 종목코드·옵션: {c}\n\n{USAGE}");
                    }
                    if as_days(&c).is_some() {
                        bail!("기간({c})은 종목보다 앞에 적어 주세요 (예: sd 30 005930)\n\n{USAGE}");
                    }
                    if !symbols.contains(&c) {
                        symbols.push(c);
                    }
                }
            }
        }
    }
    let days = days.unwrap_or(SIGMA_DAYS);
    if !SIGMA_DAYS_RANGE.contains(&days) {
        bail!("σ 산출기간은 {}~{}거래일로 지정하세요: {days}", SIGMA_DAYS_RANGE.start(), SIGMA_DAYS_RANGE.end());
    }
    Ok(Some(Opts { days, k, fee, symbols }))
}

/// 익절 수익률(%) = (1+비용)(1+kσ) - 1
pub fn tp_rate(std: f64, k: f64, fee: f64) -> f64 {
    (prob::multiple(k * std, fee) - 1.0) * 100.0
}

pub struct Line {
    pub code: String,
    pub name: String,
    pub price: Option<f64>,
    pub sigma: Option<DailySigma>,
    pub fee: f64,
    pub err: Option<String>,
}

fn date(ts: &str) -> &str {
    ts.get(..10).unwrap_or(ts)
}

pub fn render(lines: &[Line], days: usize, k: f64, color: bool) -> String {
    let (bold, rst) = if color { ("\x1b[1m", "\x1b[0m") } else { ("", "") };
    let kk = if k == 1.0 { String::new() } else { format!("{k}×") };
    let mut out = format!(
        "{} {} {} {} {} {} {}  기간\n",
        left("종목", 8),
        left("종목명", 20),
        right("현재가", 12),
        right(&format!("{days}일 σ"), 8),
        right("비용", 6),
        right(&format!("{kk}σ 익절"), 9),
        right("감시가", 12),
    );
    out += &"-".repeat(106);
    out += "\n";
    for l in lines {
        let krw = is_kr(&l.code);
        let money = |p: f64| if krw { fmt_price(p, true) } else { format!("${}", fmt_price(p, false)) };
        let price = l.price.map(money).unwrap_or_else(|| "-".into());
        out += &format!("{} {} {}", left(&l.code, 8), left(&watch::clip(&l.name, 20), 20), right(&price, 12));
        match &l.sigma {
            Some(s) => {
                let rate = tp_rate(s.std, k, l.fee);
                let target = l.price.map(|p| money(p * (1.0 + rate / 100.0))).unwrap_or_else(|| "-".into());
                out += &format!(
                    " {bold}{}{rst} {} {} {}  {} ~ {}{}",
                    right(&format!("{:.2}%", s.std), 8),
                    right(&format!("{}%", l.fee), 6),
                    right(&format!("+{rate:.2}%"), 9),
                    right(&target, 12),
                    date(&s.from),
                    date(&s.to),
                    if s.n < days { format!(" (수익률 {}개)", s.n) } else { String::new() },
                );
            }
            None => out += &format!(" {} {} {} {}", right("-", 8), right("-", 6), right("-", 9), right("-", 12)),
        }
        if let Some(e) = &l.err {
            out += &format!("  ({e})");
        }
        out += "\n";
    }
    out
}

fn num(v: &Value) -> Option<f64> {
    v.as_str().and_then(|s| s.replace(',', "").parse().ok()).or_else(|| v.as_f64())
}

fn now_secs() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

pub async fn run(mut o: Opts, mut auth: TokenCache) -> Result<()> {
    if o.symbols.is_empty() {
        o.symbols = watch::load()?;
        if o.symbols.is_empty() {
            bail!("관심종목이 비어 있습니다. 종목을 적어 주세요\n\n{USAGE}");
        }
    }
    let http = reqwest::Client::builder().timeout(Duration::from_secs(10)).build()?;
    let joined = o.symbols.join(",");
    let price_q = [("symbols", joined.as_str())];
    // 이름·현재가·일봉은 서로 기다리지 않게 동시에 받는다 (토큰을 먼저 받아 두면 갈래마다 다시 발급하지 않음)
    let _ = auth.get().await;
    let (mut auth_names, mut auth_prices) = (auth.fork(), auth.fork());
    // 끝난 봉 days+1개가 필요하고, 오늘 봉이 섞여 있으면 하나 빠지므로 하나 더 받는다 (toss-order와 같음)
    let (names, price_list, daily) = tokio::join!(
        toss_ticker::fetch_names(&http, &mut auth_names, &o.symbols),
        api_get(&http, &mut auth_prices, "/api/v1/prices", &price_q),
        toss_ticker::candles::fetch_daily_many(&http, &mut auth, &o.symbols, o.days + 2, FETCH_CONCURRENCY),
    );
    let mut prices = std::collections::HashMap::new();
    if let Ok(list) = price_list {
        for p in list.as_array().into_iter().flatten() {
            if let (Some(sym), Some(v)) = (p["symbol"].as_str(), num(&p["lastPrice"])) {
                if v > 0.0 {
                    prices.insert(normalize_code(sym), v);
                }
            }
        }
    }
    let now = now_secs();
    let mut lines = Vec::new();
    for (sym, result) in daily {
        let fee = o.fee.unwrap_or_else(|| prob::default_fee(is_kr(&sym)));
        let mut line = Line {
            name: names.get(&sym).cloned().unwrap_or_default(),
            price: prices.get(&sym).copied(),
            code: sym,
            sigma: None,
            fee,
            err: None,
        };
        match result {
            Ok(cs) => {
                let cs = completed(cs, now);
                if line.price.is_none() {
                    line.price = cs.last().map(|c| c.c);
                }
                line.sigma = daily_sigma(&cs, o.days);
                if line.sigma.is_none() {
                    line.err = Some(format!(
                        "일봉 {}개로는 표준편차 계산 불가 (수익률 {}개 이상 필요)",
                        cs.len(),
                        MIN_RETURNS.min(o.days)
                    ));
                }
            }
            Err(e) => line.err = Some(format!("일봉 조회 실패: {e:#}")),
        }
        lines.push(line);
    }
    let color = std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none();
    print!("{}", render(&lines, o.days, o.k, color));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn a(v: &str) -> Vec<String> {
        v.split_whitespace().map(String::from).collect()
    }

    #[test]
    fn command_detection() {
        assert!(is_cmd("sd") && is_cmd("--sd") && is_cmd("sigma"));
        assert!(!is_cmd("sdma") && !is_cmd("ma"));
    }

    #[test]
    fn args_parse() {
        let o = parse_args(&a("sd 005930")).unwrap().unwrap();
        assert_eq!(o, Opts { days: 250, k: 1.0, fee: None, symbols: vec!["005930".into()] });
        let o = parse_args(&a("sd 30 aapl,NVDA AAPL")).unwrap().unwrap();
        assert_eq!(o.days, 30);
        assert_eq!(o.symbols, vec!["AAPL".to_string(), "NVDA".to_string()]);
        let o = parse_args(&a("sd 005930 -n 60 -k 1.5 -f 0.1%")).unwrap().unwrap();
        assert_eq!((o.days, o.k, o.fee), (60, 1.5, Some(0.1)));
        assert!(parse_args(&a("sd")).unwrap().unwrap().symbols.is_empty()); // 관심종목
        assert!(parse_args(&a("sd 60")).unwrap().unwrap().days == 60);
        assert!(parse_args(&a("sd 005930 -h")).unwrap().is_none());
        assert!(parse_args(&a("sd 5 005930")).is_err()); // 10거래일 미만
        assert!(parse_args(&a("sd 30 005930 -n 60")).is_err()); // 두 번 지정
        assert!(parse_args(&a("sd 005930 30")).is_err()); // 기간은 앞에
        assert!(parse_args(&a("sd 005930 -k 0")).is_err());
        assert!(parse_args(&a("sd 005930 -f 9")).is_err());
        assert!(parse_args(&a("sd 005930 -x")).is_err());
    }

    #[test]
    fn rate_matches_toss_order_formula() {
        // (1.0023)(1.02) - 1 = 2.2346%
        assert!((tp_rate(2.0, 1.0, 0.23) - 2.2346).abs() < 1e-9);
        assert!((tp_rate(2.0, 1.5, 0.0) - 3.0).abs() < 1e-9);
    }

    #[test]
    fn render_rows() {
        let s = DailySigma {
            std: 2.0,
            n: 250,
            from: "2025-12-01T00:00:00+09:00".into(),
            to: "2026-12-18T00:00:00+09:00".into(),
        };
        let ok = Line {
            code: "005930".into(),
            name: "삼성전자".into(),
            price: Some(70000.0),
            sigma: Some(s),
            fee: 0.23,
            err: None,
        };
        let bad =
            Line { code: "ZZZ".into(), name: String::new(), price: None, sigma: None, fee: 0.2, err: Some("x".into()) };
        let t = render(&[ok, bad], 250, 1.0, false);
        assert!(t.contains("250일 σ") && t.contains("σ 익절"), "{t}");
        let line = |c: &str| t.lines().find(|l| l.starts_with(c)).unwrap().to_string();
        let l = line("005930");
        assert!(l.contains("2.00%") && l.contains("+2.23%") && l.contains("71,564"), "{t}");
        assert!(l.contains("2025-12-01 ~ 2026-12-18"), "{t}");
        assert!(line("ZZZ").contains("(x)"), "{t}");
        assert!(!t.contains('\x1b'));
        assert!(render(&[], 30, 1.5, false).contains("1.5×σ 익절"));
    }
}
