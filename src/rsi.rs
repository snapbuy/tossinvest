//! `toss-ticker rsi <N> <종목...>`: 종목별 RSI(N)을 한 줄씩 출력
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
/// 기간을 생략했을 때
const DEFAULT_PERIOD: usize = 14;

pub const USAGE: &str = "\
사용법: toss-ticker rsi [N] <종목...>

  N일 RSI(Wilder)를 종목마다 한 줄로 출력합니다. 예: rsi 14, rsi 2
  오늘 종가 자리에 현재가를 넣어 계산합니다 (장중이면 지금 가격 기준).
  현재가가 200일 이동평균보다 위면 빨간색, 아래면 파란색 (일봉이 200개 미만이면 색 없음).
  N은 1~100, 생략하면 14 (rsi14처럼 붙여 써도 됩니다).

  종목: 국내 6자리 코드(005930) 또는 해외 티커(AAPL). 쉼표나 공백으로 여러 개.

  예: toss-ticker rsi 14 005930 NVDA
      toss-ticker rsi 2 AAPL,TSLA";

#[derive(Debug, PartialEq)]
pub struct Opts {
    pub period: usize,
    pub symbols: Vec<String>,
}

/// 첫 인자가 rsi 명령인지: "rsi", "--rsi", "rsi14"
pub fn is_cmd(cmd: &str) -> bool {
    let Some(rest) = cmd.strip_prefix("--").unwrap_or(cmd).strip_prefix("rsi") else { return false };
    rest.bytes().all(|b| b.is_ascii_digit())
}

/// 기간 인자: 5자리 이하 숫자 (6자리 숫자는 국내 종목코드)
fn as_period(a: &str) -> Option<usize> {
    (!a.is_empty() && a.len() < 6 && a.bytes().all(|b| b.is_ascii_digit())).then(|| a.parse().ok()).flatten()
}

/// args[0]은 "rsi" 또는 "rsiN". 도움말이면 Ok(None)
pub fn parse_args(args: &[String]) -> Result<Option<Opts>> {
    let head = args.first().map(String::as_str).unwrap_or("");
    let attached = head.strip_prefix("--").unwrap_or(head).strip_prefix("rsi").unwrap_or("");
    let mut period = as_period(attached);
    if period.is_none() && !attached.is_empty() {
        bail!("RSI 기간은 1~{MAX_PERIOD}일이어야 합니다 (받은 값: {attached})\n\n{USAGE}");
    }
    let mut symbols = Vec::new();
    for a in args.iter().skip(1) {
        if a == "-h" || a == "--help" {
            return Ok(None);
        }
        for c in watch::split_codes(a) {
            if let Some(n) = as_period(&c) {
                if !symbols.is_empty() {
                    bail!("기간({c})은 종목보다 앞에 적어 주세요 (예: rsi 14 NVDA)\n\n{USAGE}");
                }
                if period.is_some() {
                    bail!("RSI 기간은 하나만 적어 주세요 (예: rsi 14 NVDA)\n\n{USAGE}");
                }
                period = Some(n);
                continue;
            }
            if c.starts_with('-') || !watch::valid_code(&c) {
                bail!("알 수 없는 종목코드·옵션: {c}\n\n{USAGE}");
            }
            if !symbols.contains(&c) {
                symbols.push(c);
            }
        }
    }
    let period = period.unwrap_or(DEFAULT_PERIOD);
    if !(1..=MAX_PERIOD).contains(&period) {
        bail!("RSI 기간은 1~{MAX_PERIOD}일이어야 합니다 (받은 값: {period})\n\n{USAGE}");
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
    fn command_name() {
        assert!(is_cmd("rsi") && is_cmd("--rsi") && is_cmd("rsi14"));
        assert!(!is_cmd("rsix") && !is_cmd("watch") && !is_cmd("ma30"));
    }

    #[test]
    fn args_parse_period_and_symbols() {
        let ok = |v: &[&str]| parse_args(&a(v)).unwrap().unwrap();
        assert_eq!(ok(&["rsi", "14", "nvda"]), Opts { period: 14, symbols: a(&["NVDA"]) });
        assert_eq!(ok(&["rsi", "2", "005930,nvda", "NVDA"]), Opts { period: 2, symbols: a(&["005930", "NVDA"]) });
        // 6자리 숫자는 기간이 아니라 종목코드, 기간을 생략하면 14
        assert_eq!(ok(&["rsi", "005930"]), Opts { period: 14, symbols: a(&["005930"]) });
        // 붙여 쓰기
        assert_eq!(ok(&["rsi2", "AAPL"]), Opts { period: 2, symbols: a(&["AAPL"]) });
        assert!(parse_args(&a(&["rsi"])).unwrap().is_none());
        assert!(parse_args(&a(&["rsi", "14"])).unwrap().is_none());
        assert!(parse_args(&a(&["rsi", "14", "--help"])).unwrap().is_none());
    }

    #[test]
    fn args_reject_bad_input() {
        for v in [
            &["rsi", "0", "AAPL"][..],
            &["rsi", "101", "AAPL"],
            &["rsi0", "AAPL"],
            &["rsi1234567", "AAPL"],
            &["rsi", "AAPL", "14"],
            &["rsi", "2", "14", "AAPL"],
            &["rsi14", "2", "AAPL"],
            &["rsi", "14", "-x"],
        ] {
            assert!(parse_args(&a(v)).is_err(), "{v:?}");
        }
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
