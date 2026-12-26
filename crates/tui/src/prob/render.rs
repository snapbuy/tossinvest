//! 확률 표와 막대 그리기

use tossinvest_analytics::prob::{after_close, daily_sigma, model_touch, multiple, same_day, MIN_WINDOWS};
use tossinvest_core::candle::Candle;
use tossinvest_core::symbol::with_commas;

use crate::text::{pad, rpad, vis_w};

/// 막대 그래프 칸 수 (100%일 때)
const BAR_W: usize = 30;
/// 변동성이 요즘과 예전이 다를 수 있어 최근 구간 비율도 따로 보임
const RECENT: usize = 60;
fn price_text(x: f64, krw: bool) -> String {
    if krw {
        let r = format!("{x:.0}");
        with_commas(&r).unwrap_or(r)
    } else {
        let r = format!("{x:.2}");
        with_commas(&r).map_or(r, |c| format!("${c}"))
    }
}

fn pct_text(p: Option<f64>) -> String {
    p.map_or("-".into(), |p| format!("{p:.1}%"))
}

/// 확률 막대: p%를 BAR_W칸에 1/8칸 단위로, 정규모형 위치에 │
pub fn bar(p: f64, model: f64, color: bool, up: bool) -> String {
    const BLOCKS: [char; 9] = [' ', '▏', '▎', '▍', '▌', '▋', '▊', '▉', '█'];
    let (red, dim, rst) = match (color, up) {
        (false, _) => ("", "", ""),
        (true, true) => ("\x1b[31m", "\x1b[2m", "\x1b[0m"),
        (true, false) => ("\x1b[34m", "\x1b[2m", "\x1b[0m"),
    };
    let eighths = (p.clamp(0.0, 100.0) / 100.0 * (BAR_W * 8) as f64).round() as usize;
    let mark = ((model.clamp(0.0, 100.0) / 100.0 * BAR_W as f64).round() as usize).min(BAR_W - 1);
    let mut out = String::new();
    for i in 0..BAR_W {
        let fill = eighths.saturating_sub(i * 8).min(8);
        if fill == 0 && i == mark {
            out += &format!("{dim}│{rst}");
        } else if fill == 0 {
            out += &format!("{dim}·{rst}");
        } else {
            out += &format!("{red}{}{rst}", BLOCKS[fill]);
        }
    }
    format!("{out}{dim}┆{rst}")
}

pub struct View {
    pub krw: bool,
    pub color: bool,
    /// 실시간 장중이면 정규장 남은 비율 → '장마감까지' 열을 보임
    pub session_left: Option<f64>,
}

/// cs: 오래된 봉이 먼저인 일봉. 마지막 봉의 종가를 현재가로 본다.
/// 위에 목표(큰 것부터), 가운데 현재가, 아래에 손절(작은 것부터) — 가격 사다리 모양
pub fn render(title: &str, cs: &[Candle], targets: &[f64], stops: &[f64], hold: usize, fee: f64, v: &View) -> String {
    let (red, blue, dim, bold, rst) =
        if v.color { ("\x1b[31m", "\x1b[34m", "\x1b[2m", "\x1b[1m", "\x1b[0m") } else { ("", "", "", "", "") };
    let mut out = format!("{bold}{title}{rst}\n");
    let Some(sigma) = daily_sigma(cs).filter(|_| cs.len() > hold + MIN_WINDOWS) else {
        out += "확률을 계산할 일봉이 부족합니다 (상장 직후이거나 거래가 없음)\n";
        return out;
    };
    let day = |c: &Candle| c.ts.get(..10).unwrap_or(&c.ts).to_string();
    let last = cs.last().expect("위에서 길이 확인");
    let price = last.c;
    out += &format!(
        "현재가 {}  왕복 비용 {fee}%  ·  {} ~ {} 일봉 {}개, 일간 변동성 {:.2}%\n\n",
        price_text(price, v.krw),
        day(&cs[0]),
        day(last),
        cs.len(),
        sigma * 100.0
    );

    let recent_from = cs.len().saturating_sub(RECENT + hold);
    let recent_head = format!("최근{RECENT}일");
    let heads = [
        ("수익률", 12),
        ("지정가", 13),
        ("닿음 전체", 11),
        (recent_head.as_str(), 10),
        ("종가", 9),
        ("당일", 9),
        ("정규모형", 10),
        ("장마감까지", if v.session_left.is_some() { 12 } else { 0 }),
        ("", 2),
    ];
    let mut head = String::new();
    for (i, (name, w)) in heads.iter().enumerate() {
        if *w > 0 {
            head += &if i == 0 { pad(name, *w) } else { rpad(name, *w) };
        }
    }
    out += &format!("{dim}{}{rst}\n", head.trim_end());
    let row = |t: f64| {
        let up = t > 0.0;
        let col = if up { red } else { blue };
        let m = multiple(t, fee);
        let (touch, close) = after_close(cs, hold, m, up, 0);
        let (touch_recent, _) = after_close(cs, hold, m, up, recent_from);
        let mut line = format!("{col}{}{rst}", pad(&format!("{t:+}%"), heads[0].1));
        line += &rpad(&price_text(price * m, v.krw), heads[1].1);
        line += &format!("{bold}{}{rst}", rpad(&pct_text(touch.pct()), heads[2].1));
        line += &format!("{bold}{}{rst}", rpad(&pct_text(touch_recent.pct()), heads[3].1));
        line += &rpad(&pct_text(close.pct()), heads[4].1);
        line += &rpad(&pct_text(if hold == 1 { same_day(cs, m, up).pct() } else { None }), heads[5].1);
        let model = model_touch(sigma, hold, m);
        line += &format!("{dim}{}{rst}", rpad(&format!("{model:.1}%"), heads[6].1));
        if let Some(left) = v.session_left {
            let p = model_touch(sigma * left.sqrt(), 1, m);
            line += &format!("{bold}{}{rst}", rpad(&format!("{p:.1}%"), heads[7].1));
        }
        line += "  ";
        line += &bar(touch.pct().unwrap_or(0.0), model, v.color, up);
        line + "\n"
    };
    for &t in targets.iter().rev() {
        out += &row(t);
    }
    if !stops.is_empty() {
        let mid = format!(
            " 현재가 {} · 손익분기 {} ",
            price_text(price, v.krw),
            price_text(price * multiple(0.0, fee), v.krw)
        );
        let total: usize = heads.iter().map(|h| h.1).sum::<usize>() + BAR_W + 1;
        let side = total.saturating_sub(vis_w(&mid)) / 2;
        // 가운데 현재가·손익분기는 빨간 볼드, 양옆 선은 흐리게
        let line = "─".repeat(side);
        out += &format!("{dim}{line}{rst}{bold}{red}{mid}{rst}{dim}{line}{rst}\n");
        for &t in stops {
            out += &row(-t);
        }
    }
    // h거래일 뒤 종가로 팔면 비용 포함 손실일 비율 = 1 - (종가 ≥ 손익분기)
    let be = multiple(0.0, fee);
    let loss = |from: usize| {
        let (_, k) = after_close(cs, hold, be, true, from);
        (k.n >= MIN_WINDOWS).then(|| (k.n - k.hit) as f64 / k.n as f64 * 100.0)
    };
    out += &format!(
        "\n{blue}손실{rst} 확률: {bold}{}{rst} (최근 {RECENT}거래일 {})\n",
        pct_text(loss(0)),
        pct_text(loss(recent_from))
    );
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(o: f64, h: f64, cl: f64) -> Candle {
        Candle { ts: "2026-12-17T00:00:00+09:00".into(), o, h, l: o.min(cl), c: cl, v: 0.0 }
    }

    #[test]
    fn bars() {
        let b = bar(50.0, 80.0, false, true);
        assert_eq!(b.chars().filter(|&c| c == '█').count(), 15);
        assert_eq!(b.chars().position(|c| c == '│'), Some(24));
        assert!(b.ends_with('┆'));
        assert_eq!(bar(100.0, 100.0, false, true).chars().filter(|&c| c == '█').count(), BAR_W);
        assert_eq!(bar(0.0, 0.0, false, false).chars().next(), Some('│'));
    }

    #[test]
    fn render_plain() {
        let cs: Vec<Candle> = (0..300)
            .map(|i| {
                let base = 1000.0 + ((i * 37 % 23) as f64 - 11.0) * 5.0 + i as f64;
                c(base, base * 1.015, base)
            })
            .collect();
        let out =
            render("테스트", &cs, &[1.0, 2.0], &[1.0], 1, 0.23, &View { krw: true, color: false, session_left: None });
        assert!(!out.contains('\x1b'));
        assert!(out.contains("현재가 1,244"), "{out}");
        assert!(out.contains("+1%") && out.contains("+2%"), "{out}");
        // 매도 지정가 = 1244 × 1.0023 × 1.01 ≈ 1,259
        assert!(out.contains("1,259"), "{out}");
        assert!(out.contains("│") && out.contains("┆"), "{out}");
        // 사다리: +2% 줄이 +1% 위, 그 아래 현재가 구분선, 그 아래 -1%
        let at = |s: &str| out.find(s).unwrap_or_else(|| panic!("{s} 없음: {out}"));
        assert!(at("+2%") < at("+1%") && at("+1%") < at("손익분기") && at("손익분기") < at("-1%"), "{out}");
        // 손절가 = 1244 × 1.0023 × 0.99 ≈ 1,234
        assert!(out.contains("1,234"), "{out}");
        assert!(out.contains("\n손실 확률: "), "{out}");
        assert!(out.contains("수익률") && !out.contains("목표·손절") && !out.contains("닿음:"), "{out}");
        assert!(!out.contains("장마감까지"), "장중이 아니면 열 숨김: {out}");
        let live =
            render("t", &cs, &[1.0], &[1.0], 1, 0.23, &View { krw: true, color: false, session_left: Some(0.5) });
        assert!(live.contains("장마감까지"), "{live}");
        let no_stop = render("t", &cs, &[1.0], &[], 1, 0.23, &View { krw: true, color: false, session_left: None });
        assert!(!no_stop.contains("손익분기") && !no_stop.contains("-1%"), "{no_stop}");
        assert!(render("x", &cs[..5], &[1.0], &[1.0], 1, 0.0, &View { krw: false, color: false, session_left: None })
            .contains("부족"));
    }
}
