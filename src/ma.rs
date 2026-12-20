//! `toss-ticker ma <N...> [종목...]`: 종목별 N일 종가 이동평균을 한 줄씩 출력
//!
//! 일봉 종가로 단순 이동평균을 구하고, 오늘 봉 종가 자리에 현재가(GET /api/v1/prices)를 넣는다
//! (rsiN·watch의 200일선과 같은 규칙). 현재가가 이동평균보다 위면 빨간색, 아래면 파란색.
//! 종목을 생략하면 관심종목(toss-ticker watch kr 목록)을 쓴다.

use std::{io::IsTerminal, time::Duration};

use anyhow::{bail, Result};
use serde_json::Value;
use toss_ticker::{api_get, is_kr, normalize_code, TokenCache};

use crate::chart::fmt_price;
use crate::watch::{self, left, right};

/// 일봉을 동시에 받는 종목 수
const FETCH_CONCURRENCY: usize = 8;

pub const MAX_PERIOD: usize = 500;

pub const USAGE: &str = "\
사용법: toss-ticker ma <N...> [종목...]

  N일 종가 단순 이동평균을 종목마다 한 줄로 출력합니다. 예: ma 30, ma 60, ma 5 20 60
  오늘 종가 자리에 현재가를 넣어 계산합니다 (장중이면 지금 가격 기준).
  괴리는 (현재가 - 이동평균) / 이동평균. 현재가가 이동평균보다 위면 빨간색, 아래면 파란색.
  N은 1~500, 여러 개면 열이 하나씩 늘어납니다 (ma30, ma60처럼 붙여 써도 됩니다).

  종목: 국내 6자리 코드(005930) 또는 해외 티커(AAPL). 쉼표나 공백으로 여러 개.
        생략하면 관심종목(toss-ticker watch 목록).

  예: toss-ticker ma 30 005930 NVDA
      toss-ticker ma 60 AAPL,TSLA
      toss-ticker ma 30 60";

#[derive(Debug, PartialEq)]
pub struct Opts {
    pub periods: Vec<usize>,
    /// 비어 있으면 관심종목
    pub symbols: Vec<String>,
}

/// 첫 인자가 ma 명령인지: "ma", "--ma", "ma30"
pub fn is_cmd(cmd: &str) -> bool {
    let Some(rest) = cmd.strip_prefix("--").unwrap_or(cmd).strip_prefix("ma") else { return false };
    rest.is_empty() || rest.bytes().all(|b| b.is_ascii_digit())
}

/// 기간 인자: 5자리 이하 숫자 (6자리 숫자는 국내 종목코드)
fn as_period(a: &str) -> Option<usize> {
    (!a.is_empty() && a.len() < 6 && a.bytes().all(|b| b.is_ascii_digit())).then(|| a.parse().ok()).flatten()
}

/// args[0]은 "ma" 또는 "maN". 도움말이면 Ok(None)
pub fn parse_args(args: &[String]) -> Result<Option<Opts>> {
    let mut periods = Vec::new();
    let head = args.first().map(String::as_str).unwrap_or("");
    let head = head.strip_prefix("--").unwrap_or(head);
    if let Some(n) = head.strip_prefix("ma").and_then(as_period) {
        periods.push(n);
    }
    let mut symbols = Vec::new();
    for a in args.iter().skip(1) {
        if a == "-h" || a == "--help" {
            return Ok(None);
        }
        for c in a.split(|c: char| c == ',' || c.is_whitespace()).filter(|c| !c.is_empty()) {
            if let Some(n) = as_period(c) {
                if !symbols.is_empty() {
                    bail!("기간({c})은 종목보다 앞에 적어 주세요 (예: ma 30 005930)\n\n{USAGE}");
                }
                if !periods.contains(&n) {
                    periods.push(n);
                }
                continue;
            }
            let c = normalize_code(c);
            if c.starts_with('-') || !watch::valid_code(&c) {
                bail!("알 수 없는 종목코드·옵션: {c}\n\n{USAGE}");
            }
            if !symbols.contains(&c) {
                symbols.push(c);
            }
        }
    }
    if periods.is_empty() {
        return Ok(None);
    }
    if let Some(n) = periods.iter().find(|n| !(1..=MAX_PERIOD).contains(*n)) {
        bail!("이동평균 기간은 1~{MAX_PERIOD}일이어야 합니다 (받은 값: {n})\n\n{USAGE}");
    }
    Ok(Some(Opts { periods, symbols }))
}

/// 종가(오래된 것이 먼저)의 마지막 값을 현재가로 바꿔 본 N일 단순 이동평균. 종가가 N개 미만이면 None
pub fn sma(closes: &[f64], price: f64, n: usize) -> Option<f64> {
    if n == 0 || closes.len() < n {
        return None;
    }
    let hist = &closes[closes.len() - n..closes.len() - 1];
    Some((hist.iter().sum::<f64>() + price) / n as f64)
}

pub struct Line {
    pub code: String,
    pub name: String,
    pub price: Option<f64>,
    /// periods 순서대로
    pub mas: Vec<Option<f64>>,
    pub err: Option<String>,
}

pub fn render(lines: &[Line], periods: &[usize], color: bool) -> String {
    let (red, blue, rst) = if color { ("\x1b[31m", "\x1b[34m", "\x1b[0m") } else { ("", "", "") };
    let mut out = format!("{} {} {}", left("종목", 8), left("종목명", 20), right("현재가", 12));
    for n in periods {
        out += &format!(" {} {}", right(&format!("{n}일선"), 12), right("괴리", 8));
    }
    let width = 42 + periods.len() * 22;
    out += "\n";
    out += &"-".repeat(width);
    out += "\n";
    for l in lines {
        let krw = is_kr(&l.code);
        let money = |p: f64| if krw { fmt_price(p, true) } else { format!("${}", fmt_price(p, false)) };
        let price = l.price.map(money).unwrap_or_else(|| "-".into());
        out += &format!("{} {} {}", left(&l.code, 8), left(&watch::clip(&l.name, 20), 20), right(&price, 12));
        for ma in &l.mas {
            let (c, r) = match (l.price, *ma) {
                (Some(p), Some(m)) if p > m => (red, rst),
                (Some(p), Some(m)) if p < m => (blue, rst),
                _ => ("", ""),
            };
            let gap = match (l.price, *ma) {
                (Some(p), Some(m)) if m != 0.0 => format!("{:+.2}%", (p - m) / m * 100.0),
                _ => "-".into(),
            };
            let ma = ma.map(money).unwrap_or_else(|| "-".into());
            out += &format!(" {c}{} {}{r}", right(&ma, 12), right(&gap, 8));
        }
        if let Some(e) = &l.err {
            out += &format!("  ({e})");
        }
        out += "\n";
    }
    out
}

fn num(v: &Value) -> Option<f64> {
    v.as_str().and_then(|s| s.parse().ok()).or_else(|| v.as_f64())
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
    let count = o.periods.iter().copied().max().unwrap_or(1);
    // 이름·현재가·일봉은 서로 기다리지 않게 동시에 받는다 (토큰을 먼저 받아 두면 갈래마다 다시 발급하지 않음)
    let _ = auth.get().await;
    let (mut auth_names, mut auth_prices) = (auth.fork(), auth.fork());
    let (names, price_list, daily) = tokio::join!(
        toss_ticker::fetch_names(&http, &mut auth_names, &o.symbols),
        api_get(&http, &mut auth_prices, "/api/v1/prices", &price_q),
        toss_ticker::candles::fetch_daily_many(&http, &mut auth, &o.symbols, count, FETCH_CONCURRENCY),
    );
    let mut prices = std::collections::HashMap::new();
    if let Ok(list) = price_list {
        for p in list.as_array().into_iter().flatten() {
            if let (Some(sym), Some(v)) = (p["symbol"].as_str(), num(&p["lastPrice"])) {
                prices.insert(normalize_code(sym), v);
            }
        }
    }
    let mut lines = Vec::new();
    for (sym, result) in daily {
        let mut line = Line {
            name: names.get(&sym).cloned().unwrap_or_default(),
            code: sym,
            price: None,
            mas: vec![None; o.periods.len()],
            err: None,
        };
        match result {
            Ok(cs) => {
                let closes: Vec<f64> = cs.iter().map(|c| c.c).collect();
                // 현재가가 없으면(휴장·조회 실패) 최근 종가 그대로
                line.price = prices.get(&line.code).copied().or(closes.last().copied());
                if let Some(p) = line.price {
                    line.mas = o.periods.iter().map(|&n| sma(&closes, p, n)).collect();
                }
                if let Some(n) = o.periods.iter().zip(&line.mas).find(|(_, m)| m.is_none()).map(|(n, _)| n) {
                    line.err = Some(format!("일봉 {}개로는 {n}일선 계산 불가", closes.len()));
                }
            }
            Err(e) => line.err = Some(format!("일봉 조회 실패: {e:#}")),
        }
        lines.push(line);
    }
    let color = std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none();
    print!("{}", render(&lines, &o.periods, color));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn a(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn command_detection() {
        assert!(is_cmd("ma") && is_cmd("ma30") && is_cmd("--ma"));
        assert!(!is_cmd("max") && !is_cmd("watch") && !is_cmd("rsi14"));
    }

    #[test]
    fn args_parse_periods_and_symbols() {
        let o = parse_args(&a(&["ma", "30", "005930,nvda", "NVDA"])).unwrap().unwrap();
        assert_eq!(o, Opts { periods: vec![30], symbols: a(&["005930", "NVDA"]) });
        let o = parse_args(&a(&["ma", "30", "60"])).unwrap().unwrap();
        assert_eq!(o, Opts { periods: vec![30, 60], symbols: vec![] });
        let o = parse_args(&a(&["ma60", "AAPL"])).unwrap().unwrap();
        assert_eq!(o, Opts { periods: vec![60], symbols: a(&["AAPL"]) });
        assert!(parse_args(&a(&["ma"])).unwrap().is_none());
        assert!(parse_args(&a(&["ma", "30", "-h"])).unwrap().is_none());
        assert!(parse_args(&a(&["ma", "0", "AAPL"])).is_err());
        assert!(parse_args(&a(&["ma", "501", "AAPL"])).is_err());
        assert!(parse_args(&a(&["ma", "30", "AAPL", "60"])).is_err());
        assert!(parse_args(&a(&["ma", "30", "-x"])).is_err());
    }

    #[test]
    fn sma_replaces_last_close_with_price() {
        let closes = [1.0, 2.0, 3.0, 4.0, 5.0];
        assert_eq!(sma(&closes, 5.0, 5), Some(3.0));
        assert_eq!(sma(&closes, 5.0, 2), Some(4.5));
        assert_eq!(sma(&closes, 7.0, 3), Some((3.0 + 4.0 + 7.0) / 3.0));
        assert_eq!(sma(&closes, 5.0, 6), None);
        assert_eq!(sma(&closes, 5.0, 0), None);
    }

    #[test]
    fn render_colors_by_ma() {
        let up =
            Line { code: "AAPL".into(), name: "애플".into(), price: Some(130.0), mas: vec![Some(120.0)], err: None };
        let dn =
            Line { code: "005930".into(), name: String::new(), price: Some(70.0), mas: vec![Some(80.0)], err: None };
        let na = Line { code: "ZZZ".into(), name: String::new(), price: None, mas: vec![None], err: Some("x".into()) };
        let t = render(&[up, dn, na], &[30], true);
        assert!(t.contains("30일선"), "{t}");
        let line = |c: &str| t.lines().find(|l| l.starts_with(c)).unwrap().to_string();
        assert!(line("AAPL").contains("\x1b[31m") && line("AAPL").contains("$120.00"), "{t}");
        assert!(line("AAPL").contains("+8.33%"), "{t}");
        assert!(line("005930").contains("\x1b[34m") && line("005930").contains("-12.50%"), "{t}");
        assert!(!line("ZZZ").contains('\x1b') && line("ZZZ").contains("(x)"), "{t}");
        assert!(!render(&[], &[30, 60], false).contains('\x1b'));
    }
}
