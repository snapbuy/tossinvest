//! 이동평균 표의 옵션 해석과 출력 (`toss-ticker ma`·`kiwoom-ticker ma` 공용, 네트워크 없음)
//!
//! 일봉 종가로 단순 이동평균을 구하고, 마지막(오늘) 봉 종가 자리에 현재가를 넣는다
//! (rsi·watch의 200일선과 같은 규칙). 현재가가 이동평균보다 위면 빨간색, 아래면 파란색.

use anyhow::{anyhow, bail, Result};

use crate::book_box::fmt_num;
use crate::text::{pad, rpad, short};

pub const MAX_PERIOD: usize = 500;

#[derive(Debug, PartialEq)]
pub struct Opts {
    pub periods: Vec<usize>,
    /// 비어 있으면 프로그램 기본 종목
    pub symbols: Vec<String>,
}

/// 프로그램마다 다른 부분
pub struct Cmd {
    /// 도움말 전체
    pub usage: String,
    /// 종목 인자 → 정규화한 코드. 쓸 수 없는 형식이면 None
    pub symbol: fn(&str) -> Option<String>,
}

/// `cmd`(예: `toss-ticker ma`)의 도움말. `symbols`는 종목 설명
pub fn usage(cmd: &str, symbols: &str) -> String {
    format!(
        "\
사용법: {cmd} <N...> [종목...]

  N일 종가 단순 이동평균을 종목마다 한 줄로 출력합니다. 예: ma 30, ma 60, ma 5 20 60
  오늘 종가 자리에 현재가를 넣어 계산합니다 (장중이면 지금 가격 기준).
  괴리는 (현재가 - 이동평균) / 이동평균. 현재가가 이동평균보다 위면 빨간색, 아래면 파란색.
  N은 1~{MAX_PERIOD}, 여러 개면 열이 하나씩 늘어납니다 (ma30, ma60처럼 붙여 써도 됩니다).

  종목: {symbols}

  예: {cmd} 30 005930 NVDA
      {cmd} 60 AAPL,TSLA
      {cmd} 30 60"
    )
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
pub fn parse_args(args: &[String], cmd: &Cmd) -> Result<Option<Opts>> {
    let usage = &cmd.usage;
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
                    bail!("기간({c})은 종목보다 앞에 적어 주세요 (예: ma 30 005930)\n\n{usage}");
                }
                if !periods.contains(&n) {
                    periods.push(n);
                }
                continue;
            }
            let c = Some(c)
                .filter(|c| !c.starts_with('-'))
                .and_then(cmd.symbol)
                .ok_or_else(|| anyhow!("알 수 없는 종목코드·옵션: {c}\n\n{usage}"))?;
            if !symbols.contains(&c) {
                symbols.push(c);
            }
        }
    }
    if periods.is_empty() {
        return Ok(None);
    }
    if let Some(n) = periods.iter().find(|n| !(1..=MAX_PERIOD).contains(*n)) {
        bail!("이동평균 기간은 1~{MAX_PERIOD}일이어야 합니다 (받은 값: {n})\n\n{usage}");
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
    /// 원화 종목인가 (아니면 달러)
    pub krw: bool,
    pub price: Option<f64>,
    /// periods 순서대로
    pub mas: Vec<Option<f64>>,
    pub err: Option<String>,
}

impl Line {
    /// 일봉 종가(오래된 것이 먼저)로 이동평균을 채운다. 현재가를 모르면(휴장·조회 실패) 최근 종가 그대로
    pub fn fill(&mut self, closes: &[f64], periods: &[usize]) {
        self.price = self.price.or(closes.last().copied());
        if let Some(p) = self.price {
            self.mas = periods.iter().map(|&n| sma(closes, p, n)).collect();
        }
        if let Some((n, _)) = periods.iter().zip(&self.mas).find(|(_, m)| m.is_none()) {
            self.err = Some(format!("일봉 {}개로는 {n}일선 계산 불가", closes.len()));
        }
    }
}

pub fn render(lines: &[Line], periods: &[usize], color: bool) -> String {
    let (red, blue, rst) = if color { ("\x1b[31m", "\x1b[34m", "\x1b[0m") } else { ("", "", "") };
    let mut out = format!("{} {} {}", pad("종목", 8), pad("종목명", 20), rpad("현재가", 12));
    for n in periods {
        out += &format!(" {} {}", rpad(&format!("{n}일선"), 12), rpad("괴리", 8));
    }
    let width = 42 + periods.len() * 22;
    out += "\n";
    out += &"-".repeat(width);
    out += "\n";
    for l in lines {
        let money = |p: f64| match (l.krw, p < 1.0) {
            (true, _) => fmt_num(p.round(), 0),
            (false, true) => format!("${}", fmt_num(p, 4)),
            (false, false) => format!("${}", fmt_num(p, 2)),
        };
        let price = l.price.map(money).unwrap_or_else(|| "-".into());
        out += &format!("{} {} {}", pad(&l.code, 8), pad(&short(&l.name, 20), 20), rpad(&price, 12));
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
            out += &format!(" {c}{} {}{r}", rpad(&ma, 12), rpad(&gap, 8));
        }
        if let Some(e) = &l.err {
            out += &format!("  ({e})");
        }
        out += "\n";
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn a(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    fn parse_args(args: &[String]) -> Result<Option<Opts>> {
        let symbol = |s: &str| Some(crate::normalize_code(s));
        super::parse_args(args, &Cmd { usage: usage("toss-ticker ma", ""), symbol })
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
        let up = Line {
            krw: false,
            code: "AAPL".into(),
            name: "애플".into(),
            price: Some(130.0),
            mas: vec![Some(120.0)],
            err: None,
        };
        let dn = Line {
            krw: true,
            code: "005930".into(),
            name: String::new(),
            price: Some(70.0),
            mas: vec![Some(80.0)],
            err: None,
        };
        let na = Line {
            krw: false,
            code: "ZZZ".into(),
            name: String::new(),
            price: None,
            mas: vec![None],
            err: Some("x".into()),
        };
        let t = render(&[up, dn, na], &[30], true);
        assert!(t.contains("30일선"), "{t}");
        let line = |c: &str| t.lines().find(|l| l.starts_with(c)).unwrap().to_string();
        assert!(line("AAPL").contains("\x1b[31m") && line("AAPL").contains("$120.00"), "{t}");
        assert!(line("AAPL").contains("+8.33%"), "{t}");
        assert!(line("005930").contains("\x1b[34m") && line("005930").contains("-12.50%"), "{t}");
        assert!(!line("ZZZ").contains('\x1b') && line("ZZZ").contains("(x)"), "{t}");
        assert!(!render(&[], &[30, 60], false).contains('\x1b'));
    }

    #[test]
    fn fill_uses_price_then_last_close() {
        let line = |price| Line { code: "A".into(), name: String::new(), krw: false, price, mas: vec![], err: None };
        let mut l = line(Some(6.0));
        l.fill(&[1.0, 2.0, 3.0], &[2, 5]);
        assert_eq!(l.mas, [Some(4.0), None]);
        assert!(l.err.unwrap().contains("5일선"));
        let mut l = line(None);
        l.fill(&[1.0, 2.0, 3.0], &[3]);
        assert_eq!((l.price, l.mas, l.err), (Some(3.0), vec![Some(2.0)], None));
    }
}
