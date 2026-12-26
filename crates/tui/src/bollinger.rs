//! 볼린저 밴드 계산과 표 출력 (`toss-ticker bol`, 네트워크 없음)
//!
//!   중심 = N일 종가 단순 이동평균,  상단·하단 = 중심 ± K × (N일 종가의 모표준편차)
//!
//! 볼린저의 원래 정의대로 표준편차는 N으로 나눈다 (차트 프로그램들과 같은 값).
//! 마지막(오늘) 봉 종가 자리에는 현재가를 넣는다 ([`crate::ma`]와 같은 규칙).

use anyhow::{anyhow, bail, Result};

pub mod render;

pub use render::{render, Line, Row};
pub use tossinvest_analytics::bollinger::{band, series, Band};

pub const PERIOD: usize = 20;
pub const MAX_PERIOD: usize = 500;
pub const MULT: f64 = 2.0;
pub const MAX_DAYS: usize = 500;

// ───────────────────────── 옵션 ─────────────────────────

#[derive(Debug, PartialEq)]
pub struct Opts {
    pub period: usize,
    pub k: f64,
    /// 날짜별로 보일 거래일 수. None이면 종목마다 한 줄
    pub days: Option<usize>,
    /// 비어 있으면 관심종목
    pub symbols: Vec<String>,
}

impl Opts {
    /// 계산에 필요한 일봉 수
    pub fn candles(&self) -> usize {
        self.period + self.days.unwrap_or(1) - 1
    }
}

pub fn usage() -> String {
    format!(
        "\
사용법: toss-ticker bol [N] [종목...] [옵션]

  N일 볼린저 밴드의 상단·중심·하단을 종목마다 한 줄로 출력합니다 (N 생략 시 {PERIOD}).
  중심 = N일 종가 이동평균, 상단·하단 = 중심 ± K×표준편차. 오늘 종가 자리에는 현재가를 넣습니다.
  %B는 밴드 안 위치(하단 0%, 상단 100%), 밴드폭은 (상단 - 하단) / 중심.
  가격이 상단보다 위면 빨간색, 하단보다 아래면 파란색.

  종목: 국내 6자리 코드(005930) 또는 해외 티커(AAPL). 쉼표나 공백으로 여러 개.
        생략하면 관심종목(toss-ticker watch 목록).

  옵션:
    -k, --mult K     표준편차 배수 (기본 {MULT})
    -d, --days D     최근 D거래일의 밴드를 날짜별로 출력 (1~{MAX_DAYS})

  예: toss-ticker bol 005930 NVDA
      toss-ticker bol 60 AAPL -k 2.5
      toss-ticker bol 005930 -d 30"
    )
}

/// 첫 인자가 볼린저 밴드 명령인지: "bol", "--bol", "bol20", "bollinger"
pub fn is_cmd(cmd: &str) -> bool {
    let cmd = cmd.strip_prefix("--").unwrap_or(cmd);
    cmd == "bollinger" || cmd.strip_prefix("bol").is_some_and(|r| r.bytes().all(|b| b.is_ascii_digit()))
}

/// 기간 인자: 5자리 이하 숫자 (6자리 숫자는 국내 종목코드)
pub fn as_period(a: &str) -> Option<usize> {
    (!a.is_empty() && a.len() < 6 && a.bytes().all(|b| b.is_ascii_digit())).then(|| a.parse().ok()).flatten()
}

/// args[0]은 명령. `symbol`은 종목 인자를 정규화하고, 쓸 수 없는 형식이면 None. 도움말이면 Ok(None)
pub fn parse_args(args: &[String], symbol: fn(&str) -> Option<String>) -> Result<Option<Opts>> {
    let usage = usage();
    let head = args.first().map(String::as_str).unwrap_or("");
    let mut period = head.strip_prefix("--").unwrap_or(head).strip_prefix("bol").and_then(as_period);
    let (mut k, mut days) = (MULT, None);
    let mut symbols: Vec<String> = Vec::new();
    let mut it = args.iter().skip(1);
    while let Some(a) = it.next() {
        let mut value = || it.next().ok_or_else(|| anyhow!("{a} 값이 필요합니다\n\n{usage}"));
        match a.as_str() {
            "-h" | "--help" => return Ok(None),
            "-k" | "--mult" => {
                let v = value()?;
                k = v.parse().map_err(|_| anyhow!("--mult는 숫자 (예: 2.5): {v}"))?;
                if !(k > 0.0 && k <= 10.0) {
                    bail!("표준편차 배수는 0보다 크고 10 이하여야 합니다: {v}");
                }
            }
            "-d" | "--days" => {
                let v = value()?;
                let d = v.parse().map_err(|_| anyhow!("--days는 숫자(거래일): {v}"))?;
                if !(1..=MAX_DAYS).contains(&d) {
                    bail!("--days는 1~{MAX_DAYS}거래일로 지정하세요: {v}");
                }
                days = Some(d);
            }
            _ => {
                for c in a.split(|c: char| c == ',' || c.is_whitespace()).filter(|c| !c.is_empty()) {
                    if let Some(n) = as_period(c) {
                        if !symbols.is_empty() {
                            bail!("기간({c})은 종목보다 앞에 적어 주세요 (예: bol 20 005930)\n\n{usage}");
                        }
                        if period.is_some() {
                            bail!("기간을 두 번 지정했습니다: {c}\n\n{usage}");
                        }
                        period = Some(n);
                        continue;
                    }
                    let c = Some(c)
                        .filter(|c| !c.starts_with('-'))
                        .and_then(symbol)
                        .ok_or_else(|| anyhow!("알 수 없는 종목코드·옵션: {c}\n\n{usage}"))?;
                    if !symbols.contains(&c) {
                        symbols.push(c);
                    }
                }
            }
        }
    }
    let period = period.unwrap_or(PERIOD);
    if !(2..=MAX_PERIOD).contains(&period) {
        bail!("볼린저 밴드 기간은 2~{MAX_PERIOD}일이어야 합니다 (받은 값: {period})\n\n{usage}");
    }
    Ok(Some(Opts { period, k, days, symbols }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(s: &str) -> Result<Option<Opts>> {
        let args: Vec<String> = s.split_whitespace().map(String::from).collect();
        parse_args(&args, |s| Some(tossinvest_core::symbol::normalize_code(s)))
    }

    #[test]
    fn command_detection() {
        assert!(is_cmd("bol") && is_cmd("--bol") && is_cmd("bol20") && is_cmd("bollinger"));
        assert!(!is_cmd("BOL") && !is_cmd("bolt") && !is_cmd("ma"));
    }

    #[test]
    fn args_parse() {
        let o = parse("bol").unwrap().unwrap();
        assert_eq!(o, Opts { period: 20, k: 2.0, days: None, symbols: vec![] });
        let o = parse("bol 60 005930,nvda NVDA -k 2.5 -d 30").unwrap().unwrap();
        assert_eq!(o, Opts { period: 60, k: 2.5, days: Some(30), symbols: vec!["005930".into(), "NVDA".into()] });
        assert_eq!(o.candles(), 89);
        assert_eq!(parse("bol10 AAPL").unwrap().unwrap().period, 10);
        assert!(parse("bol 20 -h").unwrap().is_none());
        for bad in ["bol 1", "bol 501", "bol 20 60", "bol AAPL 20", "bol -k 0", "bol -k", "bol -d 0", "bol -x"] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }
}
