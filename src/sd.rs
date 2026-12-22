//! σ·익절 목표 표의 옵션 해석과 출력 (`toss-ticker sd`·`kiwoom-ticker sd` 공용, 네트워크 없음)
//!
//!   익절 수익률 = (1 + 왕복 비용) × (1 + k×σ) - 1,  목표가 ≈ 현재가 × (1 + 익절 수익률)

use anyhow::{anyhow, bail, Result};

use crate::book_box::{clip, fmt_num, pad, rpad, vis_w};
use crate::candles::Candle;
use crate::prob;
use crate::sigma::{daily_sigma, DailySigma, MIN_RETURNS, SIGMA_DAYS, SIGMA_DAYS_RANGE};

#[derive(Debug, PartialEq)]
pub struct Opts {
    pub days: usize,
    pub k: f64,
    /// None이면 종목 시장별 기본값
    pub fee: Option<f64>,
    /// 비어 있으면 프로그램 기본 종목
    pub symbols: Vec<String>,
}

pub fn is_cmd(cmd: &str) -> bool {
    matches!(cmd, "sd" | "--sd" | "sigma")
}

/// 기간 인자: 4자리 이하 숫자 (국내 종목코드는 6자리)
fn as_days(a: &str) -> Option<usize> {
    (!a.is_empty() && a.len() <= 4 && a.bytes().all(|b| b.is_ascii_digit())).then(|| a.parse().ok()).flatten()
}

/// 프로그램마다 다른 부분
pub struct Cmd {
    /// 도움말 전체
    pub usage: String,
    /// 종목 인자 → 정규화한 코드. 쓸 수 없는 형식이면 None
    pub symbol: fn(&str) -> Option<String>,
}

/// `cmd`(예: `toss-ticker sd`)의 도움말. `symbols`는 종목 설명, `order`는 주문까지 하는 명령
pub fn usage(cmd: &str, symbols: &str, order: &str) -> String {
    format!(
        "\
사용법: {cmd} [기간] <종목...> [옵션]

  최근 N거래일(기본 250) 전일 대비 종가 수익률의 표준편차 σ와, 비용(수수료·세금)을 빼고
  σ만큼 남는 익절 수익률·목표가(현재가 기준)를 종목마다 한 줄로 보여 줍니다. 주문은 내지 않습니다.
  끝난 봉만 씁니다 (장중의 오늘 봉은 뺌).

  기간      명령 바로 뒤 숫자(10~1000거래일). 예: sd 30 005930  (-n 30과 같음)
  종목      {symbols}

  옵션:
    -n, --days N     σ 산출기간 (거래일, 기본 250)
    -k, --mult K     σ 배수 (기본 1, 예: 1.5). 익절 = (1+비용)(1+K×σ) - 1
    -f, --fee PCT    왕복 비용 % (기본 국내 0.23, 미국 0.2)

  주문까지 하려면: {order}

  예: {cmd} 005930
      {cmd} 60 AAPL NVDA
      {cmd} 005930 -k 1.5"
    )
}

/// args[0]은 "sd". 도움말이면 Ok(None)
pub fn parse_args(args: &[String], cmd: &Cmd) -> Result<Option<Opts>> {
    let usage = &cmd.usage;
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
        let mut value = |name: &str| it.next().cloned().ok_or_else(|| anyhow!("{name} 값이 필요합니다\n\n{usage}"));
        match a.as_str() {
            "-h" | "--help" => return Ok(None),
            "-n" | "--days" => {
                if days.is_some() {
                    bail!("σ 산출기간을 두 번 지정했습니다\n\n{usage}");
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
                    if as_days(c).is_some() {
                        bail!("기간({c})은 종목보다 앞에 적어 주세요 (예: sd 30 005930)\n\n{usage}");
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
    /// 원화 종목인가 (아니면 달러)
    pub krw: bool,
    pub price: Option<f64>,
    pub sigma: Option<DailySigma>,
    pub fee: f64,
    pub err: Option<String>,
}

impl Line {
    /// 일봉(끝난 봉만)으로 σ를 채운다. 현재가를 모르면 마지막 종가를 쓴다
    pub fn fill(&mut self, cs: &[Candle], days: usize) {
        self.price = self.price.or(cs.last().map(|c| c.c));
        self.sigma = daily_sigma(cs, days);
        if self.sigma.is_none() {
            let min = MIN_RETURNS.min(days);
            self.err = Some(format!("일봉 {}개로는 표준편차 계산 불가 (수익률 {min}개 이상 필요)", cs.len()));
        }
    }
}

/// 폭을 넘는 이름은 줄임표로 자름
pub(crate) fn short(s: &str, w: usize) -> String {
    if vis_w(s) <= w {
        s.to_string()
    } else {
        clip(s, w - 1) + "…"
    }
}

fn date(ts: &str) -> &str {
    ts.get(..10).unwrap_or(ts)
}

pub fn render(lines: &[Line], days: usize, k: f64, color: bool) -> String {
    let (bold, rst) = if color { ("\x1b[1m", "\x1b[0m") } else { ("", "") };
    let kk = if k == 1.0 { String::new() } else { format!("{k}×") };
    let mut out = format!(
        "{} {} {} {} {} {} {}  기간\n",
        pad("종목", 8),
        pad("종목명", 20),
        rpad("현재가", 12),
        rpad(&format!("{days}일 σ"), 8),
        rpad("비용", 6),
        rpad(&format!("{kk}σ 익절"), 9),
        rpad("목표가", 12),
    );
    out += &"-".repeat(106);
    out += "\n";
    for l in lines {
        let money = |p: f64| match (l.krw, p < 1.0) {
            (true, _) => fmt_num(p, 0),
            (false, true) => format!("${}", fmt_num(p, 4)),
            (false, false) => format!("${}", fmt_num(p, 2)),
        };
        let price = l.price.map(money).unwrap_or_else(|| "-".into());
        out += &format!("{} {} {}", pad(&l.code, 8), pad(&short(&l.name, 20), 20), rpad(&price, 12));
        match &l.sigma {
            Some(s) => {
                let rate = tp_rate(s.std, k, l.fee);
                let target = l.price.map(|p| money(p * (1.0 + rate / 100.0))).unwrap_or_else(|| "-".into());
                out += &format!(
                    " {bold}{}{rst} {} {} {}  {} ~ {}{}",
                    rpad(&format!("{:.2}%", s.std), 8),
                    rpad(&format!("{}%", l.fee), 6),
                    rpad(&format!("+{rate:.2}%"), 9),
                    rpad(&target, 12),
                    date(&s.from),
                    date(&s.to),
                    if s.n < days { format!(" (수익률 {}개)", s.n) } else { String::new() },
                );
            }
            None => out += &format!(" {} {} {} {}", rpad("-", 8), rpad("-", 6), rpad("-", 9), rpad("-", 12)),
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

    fn a(v: &str) -> Vec<String> {
        v.split_whitespace().map(String::from).collect()
    }

    fn parse(args: &[String]) -> Result<Option<Opts>> {
        let symbol = |s: &str| s.bytes().all(|b| b.is_ascii_alphanumeric()).then(|| s.to_uppercase());
        parse_args(args, &Cmd { usage: usage("toss-ticker sd", "", ""), symbol })
    }

    #[test]
    fn command_detection() {
        assert!(is_cmd("sd") && is_cmd("--sd") && is_cmd("sigma"));
        assert!(!is_cmd("sdma") && !is_cmd("ma"));
    }

    #[test]
    fn args_parse() {
        let o = parse(&a("sd 005930")).unwrap().unwrap();
        assert_eq!(o, Opts { days: 250, k: 1.0, fee: None, symbols: vec!["005930".into()] });
        let o = parse(&a("sd 30 aapl,NVDA AAPL")).unwrap().unwrap();
        assert_eq!(o.days, 30);
        assert_eq!(o.symbols, vec!["AAPL".to_string(), "NVDA".to_string()]);
        let o = parse(&a("sd 005930 -n 60 -k 1.5 -f 0.1%")).unwrap().unwrap();
        assert_eq!((o.days, o.k, o.fee), (60, 1.5, Some(0.1)));
        assert!(parse(&a("sd")).unwrap().unwrap().symbols.is_empty()); // 관심종목
        assert!(parse(&a("sd 60")).unwrap().unwrap().days == 60);
        assert!(parse(&a("sd 005930 -h")).unwrap().is_none());
        assert!(parse(&a("sd 5 005930")).is_err()); // 10거래일 미만
        assert!(parse(&a("sd 30 005930 -n 60")).is_err()); // 두 번 지정
        assert!(parse(&a("sd 005930 30")).is_err()); // 기간은 앞에
        assert!(parse(&a("sd 005930 -k 0")).is_err());
        assert!(parse(&a("sd 005930 -f 9")).is_err());
        assert!(parse(&a("sd 005930 -x")).is_err());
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
            krw: true,
            price: Some(70000.0),
            sigma: Some(s),
            fee: 0.23,
            err: None,
        };
        let bad = Line {
            code: "ZZZ".into(),
            name: String::new(),
            krw: false,
            price: None,
            sigma: None,
            fee: 0.2,
            err: Some("x".into()),
        };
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
