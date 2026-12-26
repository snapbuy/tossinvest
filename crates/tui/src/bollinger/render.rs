//! 볼린저 밴드 표

use tossinvest_core::candle::Candle;

use super::{series, Band, Opts};
use crate::book_box::fmt_num;
use crate::text::{pad, rpad, short};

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
