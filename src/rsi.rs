//! `toss-ticker rsi14 <종목...>` / `rsi2 ...`: 종목별 RSI(N)을 한 줄씩 출력
//!
//! 일봉 종가로 Wilder RSI를 계산하고, 오늘 봉 종가 자리에 현재가(GET /api/v1/prices)를 넣는다.
//! 현재가가 200일 이동평균보다 위면 빨간색, 아래면 파란색 (watch 표와 같은 규칙).

use std::{io::IsTerminal, time::Duration};

use anyhow::{bail, Result};
use serde_json::Value;
use toss_ticker::{api_get, is_kr, normalize_code, TokenCache};

/// 일봉을 동시에 받는 종목 수
const FETCH_CONCURRENCY: usize = 8;

use crate::chart::fmt_price;
use crate::watch::{self, left, right, Tech, MA_PERIOD};

pub const MAX_PERIOD: usize = 100;

pub const USAGE: &str = "\
사용법: toss-ticker rsiN <종목...>

  N일 RSI(Wilder)를 종목마다 한 줄로 출력합니다. 예: rsi14, rsi2
  오늘 종가 자리에 현재가를 넣어 계산합니다 (장중이면 지금 가격 기준).
  현재가가 200일 이동평균보다 위면 빨간색, 아래면 파란색 (일봉이 200개 미만이면 색 없음).

  종목: 국내 6자리 코드(005930) 또는 해외 티커(AAPL). 쉼표나 공백으로 여러 개.

  예: toss-ticker rsi14 005930 NVDA
      toss-ticker rsi2 AAPL,TSLA";

#[derive(Debug, PartialEq)]
pub struct Opts {
    pub period: usize,
    pub symbols: Vec<String>,
}

/// "rsi14" → Some(14). rsi로 시작하지 않으면 None
pub fn period_of(cmd: &str) -> Option<usize> {
    let rest = cmd.strip_prefix("--").unwrap_or(cmd).strip_prefix("rsi")?;
    if rest.is_empty() {
        return Some(14);
    }
    rest.parse().ok()
}

/// args[0]은 "rsiN". 도움말이면 Ok(None)
pub fn parse_args(args: &[String]) -> Result<Option<Opts>> {
    let period = args.first().and_then(|a| period_of(a)).unwrap_or(0);
    if !(1..=MAX_PERIOD).contains(&period) {
        bail!("RSI 기간은 1~{MAX_PERIOD}일이어야 합니다 (예: rsi14, rsi2)\n\n{USAGE}");
    }
    let mut symbols = Vec::new();
    for a in &args[1..] {
        if a == "-h" || a == "--help" {
            return Ok(None);
        }
        for c in watch::split_codes(a) {
            if c.starts_with('-') || !watch::valid_code(&c) {
                bail!("알 수 없는 종목코드·옵션: {c}\n\n{USAGE}");
            }
            if !symbols.contains(&c) {
                symbols.push(c);
            }
        }
    }
    if symbols.is_empty() {
        return Ok(None);
    }
    Ok(Some(Opts { period, symbols }))
}

/// 일봉 개수: 200일선과 RSI 평활이 자리 잡을 만큼
fn candle_count(period: usize) -> usize {
    MA_PERIOD.max(period * 10 + 1)
}

pub struct Line {
    pub code: String,
    pub name: String,
    pub price: Option<f64>,
    pub tech: Option<Tech>,
    pub err: Option<String>,
}

impl Line {
    fn rsi(&self) -> Option<f64> {
        self.tech?.rsi(self.price?)
    }
    fn ma(&self) -> Option<f64> {
        self.tech?.ma(self.price?)
    }
}

pub fn render(lines: &[Line], period: usize, color: bool) -> String {
    let (red, blue, rst) = if color { ("\x1b[31m", "\x1b[34m", "\x1b[0m") } else { ("", "", "") };
    let head = format!("RSI({period})");
    let mut out = format!(
        "{} {} {} {} {}\n",
        left("종목", 8),
        left("종목명", 20),
        right("현재가", 12),
        right(&head, 8),
        right("200일선", 12)
    );
    out += &"-".repeat(64);
    out += "\n";
    for l in lines {
        let krw = is_kr(&l.code);
        let money = |p: f64| if krw { fmt_price(p, true) } else { format!("${}", fmt_price(p, false)) };
        let price = l.price.map(money).unwrap_or_else(|| "-".into());
        let rsi = l.rsi().map(|v| format!("{v:.1}")).unwrap_or_else(|| "-".into());
        let ma = l.ma();
        let (c, r) = match (l.price, ma) {
            (Some(p), Some(m)) if p > m => (red, rst),
            (Some(p), Some(m)) if p < m => (blue, rst),
            _ => ("", ""),
        };
        let ma = ma.map(money).unwrap_or_else(|| "-".into());
        out += &format!(
            "{} {} {} {c}{}{r} {}",
            left(&l.code, 8),
            left(&watch::clip(&l.name, 20), 20),
            right(&price, 12),
            right(&rsi, 8),
            right(&ma, 12)
        );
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

pub async fn run(o: Opts, mut auth: TokenCache) -> Result<()> {
    let http = reqwest::Client::builder().timeout(Duration::from_secs(10)).build()?;
    let joined = o.symbols.join(",");
    let price_q = [("symbols", joined.as_str())];
    // 이름·현재가·일봉은 서로 기다리지 않게 동시에 받는다 (토큰을 먼저 받아 두면 갈래마다 다시 발급하지 않음)
    let _ = auth.get().await;
    let (mut auth_names, mut auth_prices) = (auth.fork(), auth.fork());
    let (names, price_list, daily) = tokio::join!(
        toss_ticker::fetch_names(&http, &mut auth_names, &o.symbols),
        api_get(&http, &mut auth_prices, "/api/v1/prices", &price_q),
        toss_ticker::candles::fetch_daily_many(&http, &mut auth, &o.symbols, candle_count(o.period), FETCH_CONCURRENCY),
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
        let mut line =
            Line { name: names.get(&sym).cloned().unwrap_or_default(), code: sym, price: None, tech: None, err: None };
        match result {
            Ok(cs) => {
                let closes: Vec<f64> = cs.iter().map(|c| c.c).collect();
                // 현재가가 없으면(휴장·조회 실패) 최근 종가 그대로
                line.price = prices.get(&line.code).copied().or(closes.last().copied());
                line.tech = Tech::with_period(&closes, o.period);
                if line.rsi().is_none() {
                    line.err = Some(format!("일봉 {}개로는 RSI({}) 계산 불가", closes.len(), o.period));
                }
            }
            Err(e) => line.err = Some(format!("일봉 조회 실패: {e:#}")),
        }
        lines.push(line);
    }
    let color = std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none();
    print!("{}", render(&lines, o.period, color));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn a(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn period_from_command() {
        assert_eq!(period_of("rsi14"), Some(14));
        assert_eq!(period_of("rsi2"), Some(2));
        assert_eq!(period_of("rsi"), Some(14));
        assert_eq!(period_of("--rsi5"), Some(5));
        assert_eq!(period_of("rsix"), None);
        assert_eq!(period_of("watch"), None);
    }

    #[test]
    fn args_parse_symbols_and_reject_bad_period() {
        let o = parse_args(&a(&["rsi2", "005930,nvda", "NVDA"])).unwrap().unwrap();
        assert_eq!(o, Opts { period: 2, symbols: a(&["005930", "NVDA"]) });
        assert!(parse_args(&a(&["rsi14"])).unwrap().is_none());
        assert!(parse_args(&a(&["rsi0", "AAPL"])).is_err());
        assert!(parse_args(&a(&["rsi101", "AAPL"])).is_err());
        assert!(parse_args(&a(&["rsi14", "-x"])).is_err());
    }

    #[test]
    fn render_colors_by_200_day_line() {
        let closes: Vec<f64> = (0..200).map(|i| 100.0 + (i as f64 * 0.7).sin() * 5.0).collect();
        let tech = Tech::with_period(&closes, 2);
        let up = Line { code: "AAPL".into(), name: "애플".into(), price: Some(130.0), tech, err: None };
        let dn = Line { code: "005930".into(), name: String::new(), price: Some(70.0), tech, err: None };
        let na = Line { code: "ZZZ".into(), name: String::new(), price: None, tech: None, err: Some("x".into()) };
        let t = render(&[up, dn, na], 2, true);
        assert!(t.contains("RSI(2)"), "{t}");
        let line = |c: &str| t.lines().find(|l| l.starts_with(c)).unwrap().to_string();
        assert!(line("AAPL").contains("\x1b[31m") && line("AAPL").contains("$130.00"), "{t}");
        assert!(line("005930").contains("\x1b[34m"), "{t}");
        assert!(!line("ZZZ").contains('\x1b') && line("ZZZ").contains("(x)"), "{t}");
        assert!(!render(&[], 14, false).contains('\x1b'));
    }

    #[test]
    fn rsi2_differs_from_rsi14() {
        let closes: Vec<f64> = (0..200).map(|i| 100.0 + (i as f64 * 0.7).sin() * 5.0 + i as f64 * 0.1).collect();
        let p = *closes.last().unwrap();
        let r2 = Tech::with_period(&closes, 2).unwrap().rsi(p).unwrap();
        let r14 = Tech::with_period(&closes, 14).unwrap().rsi(p).unwrap();
        assert!((r2 - r14).abs() > 1.0, "{r2} {r14}");
        assert_eq!(Tech::with_period(&closes, 14), Tech::from_closes(&closes));
    }
}
