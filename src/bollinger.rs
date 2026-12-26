//! 볼린저 밴드 계산과 표 출력 (`toss-ticker bol`, 네트워크 없음)
//!
//!   중심 = N일 종가 단순 이동평균,  상단·하단 = 중심 ± K × (N일 종가의 모표준편차)
//!
//! 볼린저의 원래 정의대로 표준편차는 N으로 나눈다 (차트 프로그램들과 같은 값).
//! 마지막(오늘) 봉 종가 자리에는 현재가를 넣는다 ([`crate::ma`]와 같은 규칙).

use anyhow::{anyhow, bail, Result};

use crate::book_box::fmt_num;
use crate::candles::Candle;
use crate::text::{pad, rpad, short};

pub const PERIOD: usize = 20;
pub const MAX_PERIOD: usize = 500;
pub const MULT: f64 = 2.0;
pub const MAX_DAYS: usize = 500;

// ───────────────────────── 계산 ─────────────────────────

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Band {
    pub upper: f64,
    pub mid: f64,
    pub lower: f64,
}

impl Band {
    /// %B: 가격의 밴드 안 위치 (하단 0, 상단 100). 밴드 폭이 0이면 None
    pub fn percent_b(&self, price: f64) -> Option<f64> {
        let w = self.upper - self.lower;
        (w > 0.0).then_some((price - self.lower) / w * 100.0)
    }

    /// 밴드폭(%): (상단 - 하단) / 중심
    pub fn width_pct(&self) -> Option<f64> {
        (self.mid > 0.0).then_some((self.upper - self.lower) / self.mid * 100.0)
    }
}

/// `closes` 전체를 한 구간으로 본 밴드. 비어 있으면 None
pub fn band(closes: &[f64], k: f64) -> Option<Band> {
    if closes.is_empty() {
        return None;
    }
    let n = closes.len() as f64;
    let mid = closes.iter().sum::<f64>() / n;
    let std = (closes.iter().map(|c| (c - mid).powi(2)).sum::<f64>() / n).sqrt();
    Some(Band { upper: mid + k * std, mid, lower: mid - k * std })
}

/// 종가(오래된 것이 먼저)마다 그날까지 최근 n개로 구한 밴드. 앞쪽 n-1개는 None
pub fn series(closes: &[f64], n: usize, k: f64) -> Vec<Option<Band>> {
    (1..=closes.len()).map(|end| end.checked_sub(n).and_then(|start| band(&closes[start..end], k))).collect()
}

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

// ───────────────────────── 출력 ─────────────────────────

/// 하루치 종가와 밴드
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub date: String,
    pub close: f64,
    pub band: Option<Band>,
}

pub struct Line {
    pub code: String,
    pub name: String,
    /// 원화 종목인가 (아니면 달러)
    pub krw: bool,
    pub price: Option<f64>,
    /// 최근 거래일들 (오래된 날이 먼저, 마지막이 오늘)
    pub rows: Vec<Row>,
    pub err: Option<String>,
}

impl Line {
    /// 일봉(오래된 것이 먼저)으로 밴드를 채운다. 현재가를 모르면(휴장·조회 실패) 최근 종가 그대로
    pub fn fill(&mut self, cs: &[Candle], o: &Opts) {
        let mut closes: Vec<f64> = cs.iter().map(|c| c.c).collect();
        if let (Some(last), Some(p)) = (closes.last_mut(), self.price) {
            *last = p;
        }
        self.price = self.price.or(closes.last().copied());
        let skip = cs.len().saturating_sub(o.days.unwrap_or(1));
        self.rows = cs
            .iter()
            .zip(&closes)
            .zip(series(&closes, o.period, o.k))
            .skip(skip)
            .map(|((c, &close), band)| Row { date: c.ts.get(..10).unwrap_or(&c.ts).to_string(), close, band })
            .collect();
        if cs.len() < o.period {
            self.err = Some(format!("일봉 {}개로는 {}일 볼린저 밴드 계산 불가", cs.len(), o.period));
        }
    }

    fn money(&self, p: f64) -> String {
        match (self.krw, p.abs() < 1.0) {
            (true, _) => fmt_num(p.round(), 0),
            (false, true) => format!("${}", fmt_num(p, 4)),
            (false, false) => format!("${}", fmt_num(p, 2)),
        }
    }

    /// 가격부터 밴드폭까지의 칸
    fn cells(&self, price: Option<f64>, band: Option<Band>, color: bool) -> String {
        let (c, r) = match (price, band) {
            (Some(p), Some(b)) if color && p > b.upper => ("\x1b[31m", "\x1b[0m"),
            (Some(p), Some(b)) if color && p < b.lower => ("\x1b[34m", "\x1b[0m"),
            _ => ("", ""),
        };
        let money = |p: Option<f64>| rpad(&p.map_or_else(|| "-".into(), |p| self.money(p)), 12);
        let pct = |p: Option<f64>| rpad(&p.map_or_else(|| "-".into(), |p| format!("{p:.1}%")), 8);
        format!(
            "{c}{} {} {} {} {} {}{r}",
            money(price),
            money(band.map(|b| b.lower)),
            money(band.map(|b| b.mid)),
            money(band.map(|b| b.upper)),
            pct(band.zip(price).and_then(|(b, p)| b.percent_b(p))),
            pct(band.and_then(|b| b.width_pct())),
        )
    }
}

fn header(price: &str) -> String {
    let cols = [(price, 12), ("하단", 12), ("중심", 12), ("상단", 12), ("%B", 8), ("밴드폭", 8)];
    cols.map(|(s, w)| rpad(s, w)).join(" ")
}

pub fn render(lines: &[Line], o: &Opts, color: bool) -> String {
    let mut out = format!("볼린저 밴드 ({}일, ±{}σ)\n", o.period, o.k);
    if o.days.is_some() {
        for l in lines {
            out += &format!("\n{} {}", l.code, l.name);
            if let Some(e) = &l.err {
                out += &format!("  ({e})");
            }
            out += &format!("\n{} {}\n{}\n", pad("날짜", 10), header("종가"), "-".repeat(80));
            for r in &l.rows {
                out += &format!("{} {}\n", pad(&r.date, 10), l.cells(Some(r.close), r.band, color));
            }
        }
        return out;
    }
    out += &format!("{} {} {}\n{}\n", pad("종목", 8), pad("종목명", 20), header("현재가"), "-".repeat(99));
    for l in lines {
        let band = l.rows.last().and_then(|r| r.band);
        out += &format!("{} {} {}", pad(&l.code, 8), pad(&short(&l.name, 20), 20), l.cells(l.price, band, color));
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

    fn parse(s: &str) -> Result<Option<Opts>> {
        let args: Vec<String> = s.split_whitespace().map(String::from).collect();
        parse_args(&args, |s| Some(crate::normalize_code(s)))
    }

    fn candles(closes: &[f64]) -> Vec<Candle> {
        let day = |(i, &c): (usize, &f64)| Candle {
            ts: format!("2026-12-{:02}T00:00:00+09:00", i + 1),
            o: c,
            h: c,
            l: c,
            c,
            v: 0.0,
        };
        closes.iter().enumerate().map(day).collect()
    }

    fn line(price: Option<f64>) -> Line {
        Line { code: "AAPL".into(), name: "애플".into(), krw: false, price, rows: vec![], err: None }
    }

    #[test]
    fn band_uses_population_std() {
        // 평균 5, 모표준편차 2
        let b = band(&[2.0, 4.0, 4.0, 4.0, 5.0, 5.0, 7.0, 9.0], 2.0).unwrap();
        assert_eq!(b, Band { upper: 9.0, mid: 5.0, lower: 1.0 });
        assert_eq!((b.percent_b(9.0), b.percent_b(1.0), b.percent_b(3.0)), (Some(100.0), Some(0.0), Some(25.0)));
        assert_eq!(b.width_pct(), Some(160.0));
        assert_eq!(band(&[], 2.0), None);
        let flat = band(&[3.0, 3.0], 2.0).unwrap();
        assert_eq!((flat.upper, flat.lower, flat.percent_b(3.0)), (3.0, 3.0, None));
    }

    #[test]
    fn series_slides_window() {
        let s = series(&[1.0, 3.0, 7.0], 2, 1.0);
        assert_eq!(s[0], None);
        assert_eq!(s[1], Some(Band { upper: 3.0, mid: 2.0, lower: 1.0 }));
        assert_eq!(s[2], Some(Band { upper: 7.0, mid: 5.0, lower: 3.0 }));
        assert_eq!(series(&[1.0], 2, 1.0), [None]);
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

    #[test]
    fn fill_replaces_last_close_with_price() {
        let o = Opts { period: 2, k: 1.0, days: Some(2), symbols: vec![] };
        let mut l = line(Some(7.0));
        l.fill(&candles(&[1.0, 3.0, 4.0]), &o);
        assert_eq!(l.rows.len(), 2);
        assert_eq!((l.rows[0].date.as_str(), l.rows[0].close), ("2026-12-02", 3.0));
        assert_eq!(l.rows[1].band, Some(Band { upper: 7.0, mid: 5.0, lower: 3.0 }));
        let mut l = line(None);
        l.fill(&candles(&[1.0, 3.0]), &Opts { days: None, ..o });
        assert_eq!((l.price, l.rows.len(), &l.err), (Some(3.0), 1, &None));
        l.fill(&candles(&[1.0]), &Opts { period: 20, k: 2.0, days: None, symbols: vec![] });
        assert!(l.rows[0].band.is_none() && l.err.unwrap().contains("20일"));
    }

    #[test]
    fn render_colors_outside_band() {
        let mut o = Opts { period: 20, k: 2.0, days: None, symbols: vec![] };
        let at = |price: f64| {
            let mut l = line(Some(price));
            let band = Some(Band { upper: 110.0, mid: 100.0, lower: 90.0 });
            l.rows = vec![Row { date: "2026-12-23".into(), close: price, band }];
            l
        };
        let t = render(&[at(120.0)], &o, true);
        assert!(t.contains("20일, ±2σ") && t.contains("\x1b[31m") && t.contains("150.0%"), "{t}");
        assert!(t.contains("$90.00") && t.contains("$100.00") && t.contains("$110.00") && t.contains("20.0%"), "{t}");
        assert!(render(&[at(80.0)], &o, true).contains("\x1b[34m"));
        assert!(!render(&[at(100.0)], &o, true).contains('\x1b'));
        o.days = Some(1);
        let t = render(&[at(120.0)], &o, false);
        assert!(t.contains("2026-12-23") && !t.contains('\x1b'), "{t}");
        let mut bad = line(None);
        bad.err = Some("x".into());
        assert!(render(&[bad], &Opts { days: None, ..o }, true).contains("(x)"));
    }
}
