//! 호가 상자 화면 (kiwoom-ticker·toss-ticker 공용)
//!
//! ```text
//! 삼성전자(005930)              180,800↑ ▲6,800 +3.91%
//! 거래량 17,556,721                          12 09:31:02
//! 시 180,700  고 181,000  저 176,200          기준 174,000
//! ──────────────────┼──────────────────┼──────────────────
//!      +3     4,536 │  181,800  +4.48 │
//!                   │  180,800  +3.91 │     3,506
//! ──────────────────┼──────────────────┼──────────────────
//!      총   161,682 │       20:00:00  │    55,975     26%
//! ```
//!
//! 위가 매도(파랑 잔량, 비싼 호가부터), 아래가 매수(빨강 잔량). 가격 색은 기준가(전일 종가) 대비,
//! 현재가와 같은 호가는 반전. 가격은 f64로 받고 소수 자릿수(decimals)로 표시해 원화·외화를 같이 그린다.

use std::io::Write;

use crate::with_commas;

pub const RED: &str = "\x1b[31m"; // 한국식: 상승·매수 빨강
pub const BLUE: &str = "\x1b[34m"; // 하락·매도 파랑
pub const DIM: &str = "\x1b[2m";
pub const BOLD: &str = "\x1b[1m";
pub const REV: &str = "\x1b[7m";
pub const RST: &str = "\x1b[0m";

/// 호가 한 단계. price 0 이하는 빈 칸
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct Level {
    pub price: f64,
    pub qty: f64,
    /// 잔량 직전대비
    pub delta: f64,
}

/// 상자 하나에 그릴 값
#[derive(Debug, Default, Clone)]
pub struct BoxView {
    /// 종목명(종목코드)
    pub title: String,
    /// 가격 소수 자릿수 (원화 0, 달러 2 이상)
    pub decimals: usize,
    /// 기준가 (전일 종가). 상승·하락 색과 호가별 등락률 기준
    pub base: Option<f64>,
    pub cur: Option<f64>,
    /// 기준가 대비 (없으면 cur - base)
    pub change: Option<f64>,
    /// 등락률 % (없으면 기준가로 계산)
    pub rate: Option<f64>,
    /// 직전 체결 대비 (1 오름, -1 내림)
    pub tick: i8,
    pub volume: Option<f64>,
    /// 마지막 체결량 (+ 매수체결 빨강, - 매도체결 파랑, 방향 모르면 neutral_qty)
    pub last_qty: Option<f64>,
    /// 체결 방향을 모를 때 true: 마지막 체결량을 기본색으로
    pub neutral_qty: bool,
    pub trade_time: String,
    pub strength: Option<f64>,
    /// 예상체결가 (동시호가 때)
    pub expected: Option<f64>,
    pub open: Option<f64>,
    pub high: Option<f64>,
    pub low: Option<f64>,
    /// 매도 1호가부터
    pub asks: Vec<Level>,
    /// 매수 1호가부터
    pub bids: Vec<Level>,
    pub ask_total: Option<f64>,
    pub bid_total: Option<f64>,
    pub book_time: String,
}

impl BoxView {
    /// 가격 색: 기준가보다 높으면 빨강, 낮으면 파랑
    fn color(&self, price: f64) -> &'static str {
        match self.base {
            Some(b) if price > b => RED,
            Some(b) if price < b && price > 0.0 => BLUE,
            _ => "",
        }
    }

    fn rate_of(&self, price: f64) -> Option<f64> {
        self.base.filter(|b| *b > 0.0 && price > 0.0).map(|b| (price - b) / b * 100.0)
    }

    fn price(&self, p: f64) -> String {
        fmt_num(p, self.decimals)
    }

    fn same_price(&self, a: f64, b: f64) -> bool {
        (a - b).abs() < 0.5 * 10f64.powi(-(self.decimals as i32))
    }
}

/// 천 단위 쉼표 + 소수 자릿수 고정
pub fn fmt_num(v: f64, decimals: usize) -> String {
    let s = format!("{v:.decimals$}");
    with_commas(&s).unwrap_or(s)
}

/// 수량: 정수면 쉼표, 소수(해외 소수점 주식)면 끝의 0을 뺀 소수
pub fn fmt_qty(v: f64) -> String {
    if v.fract() == 0.0 {
        fmt_num(v, 0)
    } else {
        let s = format!("{v:.6}");
        let s = s.trim_end_matches('0').trim_end_matches('.');
        with_commas(s).unwrap_or_else(|| s.to_string())
    }
}

// ───────────────────────── 폭 계산 ─────────────────────────

/// 한글 등 넓은 글자는 2칸 (색 코드는 0칸)
pub fn vis_w(s: &str) -> usize {
    let mut w = 0;
    let mut esc = false;
    for ch in s.chars() {
        if esc {
            esc = !ch.is_ascii_alphabetic();
            continue;
        }
        if ch == '\x1b' {
            esc = true;
            continue;
        }
        let c = ch as u32;
        let wide = (0x1100..=0x115F).contains(&c)
            || (0x2E80..=0xA4CF).contains(&c)
            || (0xAC00..=0xD7A3).contains(&c)
            || (0xF900..=0xFAFF).contains(&c)
            || (0xFF00..=0xFF60).contains(&c);
        w += if wide { 2 } else { 1 };
    }
    w
}

/// 표시 폭 w로 오른쪽 채움 (넘치면 그대로)
pub fn pad(s: &str, w: usize) -> String {
    format!("{s}{}", " ".repeat(w.saturating_sub(vis_w(s))))
}

/// 표시 폭 w로 왼쪽 채움 (오른쪽 맞춤)
pub fn rpad(s: &str, w: usize) -> String {
    format!("{}{s}", " ".repeat(w.saturating_sub(vis_w(s))))
}

/// 색 없는 문자열을 표시 폭 w까지 자르기
pub fn clip(s: &str, w: usize) -> String {
    let mut out = String::new();
    for ch in s.chars() {
        let mut buf = [0u8; 4];
        if vis_w(&out) + vis_w(ch.encode_utf8(&mut buf)) > w {
            break;
        }
        out.push(ch);
    }
    out
}

// ───────────────────────── 상자 ─────────────────────────

// 호가 줄: 대비 7 │ 매도잔량 10 │ 호가 9 + 등락률 7 │ 매수잔량 10 │ 대비 7
const W_DELTA: usize = 7;
const W_QTY: usize = 10;
const W_PRICE: usize = 9;
const W_RATE: usize = 7;
/// 상자 폭
pub const BOX_W: usize = W_DELTA + 1 + W_QTY + 3 + W_PRICE + W_RATE + 3 + W_QTY + 1 + W_DELTA;
const SEP: &str = " │ ";

fn delta_cell(d: f64) -> String {
    if d == 0.0 {
        " ".repeat(W_DELTA)
    } else {
        let s = if d > 0.0 { format!("+{}", fmt_qty(d)) } else { format!("-{}", fmt_qty(-d)) };
        format!("{DIM}{}{RST}", rpad(&s, W_DELTA))
    }
}

/// 호가 칸 (가격 + 등락률). 현재가와 같은 호가는 반전
fn price_cell(v: &BoxView, price: f64) -> String {
    if price <= 0.0 {
        return " ".repeat(W_PRICE + W_RATE);
    }
    let c = v.color(price);
    let hl = if v.cur.is_some_and(|p| v.same_price(p, price)) { REV } else { "" };
    let rate = v.rate_of(price).map(|r| format!("{r:+.2}")).unwrap_or_default();
    format!("{c}{hl}{BOLD}{}{RST}{c}{}{RST}", rpad(&v.price(price), W_PRICE), rpad(&rate, W_RATE))
}

fn qty_cell(q: f64, color: &str) -> String {
    if q <= 0.0 {
        " ".repeat(W_QTY)
    } else {
        format!("{color}{}{RST}", rpad(&fmt_qty(q), W_QTY))
    }
}

/// 종목 하나의 호가 상자 (줄마다 표시 폭 BOX_W, 줄 수 depth*2 + 6)
pub fn book_box(v: &BoxView, depth: usize) -> Vec<String> {
    let mut lines = Vec::with_capacity(depth * 2 + 6);

    // 1줄: 종목명 ……… 현재가 ▲대비 등락률
    let head_r = match v.cur {
        Some(p) => {
            let c = v.color(p);
            let change = v.change.or_else(|| v.base.map(|b| p - b));
            let arrow = match change {
                Some(x) if x > 0.0 => "▲",
                Some(x) if x < 0.0 => "▼",
                _ => " ",
            };
            let chg = change.map(|x| v.price(x.abs())).unwrap_or_default();
            let rate = v.rate.or_else(|| v.rate_of(p)).map(|r| format!("{r:+.2}%")).unwrap_or_default();
            let tick = match v.tick {
                1 => format!("{RED}↑{RST}"),
                -1 => format!("{BLUE}↓{RST}"),
                _ => " ".into(),
            };
            format!("{c}{BOLD}{}{RST}{tick} {c}{arrow}{chg} {rate}{RST}", v.price(p))
        }
        None => format!("{DIM}시세 기다리는 중{RST}"),
    };
    let title = clip(&v.title, BOX_W.saturating_sub(vis_w(&head_r) + 1));
    lines.push(format!("{BOLD}{}{RST}{}", title, rpad(&head_r, BOX_W - vis_w(&title))));

    // 2줄: 거래량 · 체결강도 · 마지막 체결
    let mut info = Vec::new();
    if let Some(x) = v.volume {
        info.push(format!("거래량 {}", fmt_qty(x)));
    }
    if let Some(s) = v.strength {
        info.push(format!("체결강도 {s:.2}"));
    }
    if let Some(e) = v.expected {
        info.push(format!("예상체결 {}{}{RST}", v.color(e), v.price(e)));
    }
    let mut line2 = info.join("  ");
    if let Some(q) = v.last_qty {
        let c = if v.neutral_qty {
            ""
        } else if q > 0.0 {
            RED
        } else if q < 0.0 {
            BLUE
        } else {
            ""
        };
        let qs = if q < 0.0 { format!("-{}", fmt_qty(-q)) } else { fmt_qty(q) };
        let tail = format!("{c}{qs}{RST} {DIM}{}{RST}", v.trade_time);
        line2 = format!("{}{}", pad(&line2, BOX_W.saturating_sub(vis_w(&tail))), tail);
    }
    lines.push(pad(&line2, BOX_W));

    // 3줄: 시가·고가·저가 ……… 기준가
    let ohlc = [("시", v.open), ("고", v.high), ("저", v.low)]
        .iter()
        .filter_map(|(k, x)| x.map(|p| format!("{DIM}{k}{RST} {}{}{RST}", v.color(p), v.price(p))))
        .collect::<Vec<_>>()
        .join("  ");
    let base = v.base.map(|p| format!("{DIM}기준{RST} {}", v.price(p))).unwrap_or_default();
    lines.push(format!("{}{}", pad(&ohlc, BOX_W.saturating_sub(vis_w(&base))), base));

    let rule_l = "─".repeat(W_DELTA + 1 + W_QTY + 1);
    let rule_m = "─".repeat(W_PRICE + W_RATE + 2);
    let rule_r = "─".repeat(W_QTY + 1 + W_DELTA + 1);
    lines.push(format!("{DIM}{rule_l}┼{rule_m}┼{rule_r}{RST}"));

    let level = |side: &[Level], i: usize| side.get(i).copied().unwrap_or_default();
    // 매도 depth..1 (위가 비싼 호가)
    let blank_side = " ".repeat(W_QTY + 1 + W_DELTA);
    for i in (0..depth).rev() {
        let lv = level(&v.asks, i);
        lines.push(format!(
            "{} {}{SEP}{}{SEP}{}",
            delta_cell(lv.delta),
            qty_cell(lv.qty, BLUE),
            price_cell(v, lv.price),
            blank_side
        ));
    }
    // 매수 1..depth
    for i in 0..depth {
        let lv = level(&v.bids, i);
        lines.push(format!(
            "{}{SEP}{}{SEP}{} {}",
            " ".repeat(W_DELTA + 1 + W_QTY),
            price_cell(v, lv.price),
            qty_cell(lv.qty, RED),
            delta_cell(lv.delta)
        ));
    }
    lines.push(format!("{DIM}{rule_l}┼{rule_m}┼{rule_r}{RST}"));

    // 총잔량 + 호가 시각 + 매수비율
    let at = v.ask_total.map(|x| qty_cell(x, BLUE)).unwrap_or_else(|| " ".repeat(W_QTY));
    let bt = v.bid_total.map(|x| qty_cell(x, RED)).unwrap_or_else(|| " ".repeat(W_QTY));
    let mid = if v.book_time.is_empty() { String::new() } else { format!("{DIM}{}{RST}", v.book_time) };
    let ratio = match (v.ask_total, v.bid_total) {
        (Some(a), Some(b)) if a + b > 0.0 => format!("{DIM}{:.0}%{RST}", b / (a + b) * 100.0),
        _ => String::new(),
    };
    lines.push(format!(
        "{} {at}{SEP}{}{SEP}{bt} {}",
        rpad("총", W_DELTA),
        rpad(&mid, W_PRICE + W_RATE - 1) + " ",
        rpad(&ratio, W_DELTA)
    ));
    lines.into_iter().map(|l| pad(&l, BOX_W)).collect()
}

/// 상태 줄 + 상자들을 터미널 폭에 맞춰 여러 열로 배치
pub fn screen(boxes: &[Vec<String>], status: &str, cols: usize) -> String {
    let gap = 3;
    let per_row = ((cols.saturating_sub(1) + gap) / (BOX_W + gap)).max(1);
    let mut out = String::new();
    out.push_str(status);
    out.push('\n');
    for chunk in boxes.chunks(per_row) {
        out.push('\n');
        let h = chunk.iter().map(Vec::len).max().unwrap_or(0);
        for i in 0..h {
            let row: Vec<String> =
                chunk.iter().map(|bx| bx.get(i).cloned().unwrap_or_else(|| " ".repeat(BOX_W))).collect();
            out.push_str(row.join(&" ".repeat(gap)).trim_end());
            out.push('\n');
        }
    }
    out
}

/// 터미널 크기 (cols, rows). COLUMNS·LINES 환경변수가 있으면 그 값, 터미널이 아니면 120×40
pub fn term_size() -> (usize, usize) {
    term_size_or((120, 40))
}

/// [`term_size`]인데 터미널 크기를 모를 때 쓸 값을 지정.
///
/// 크기는 `stty`를 띄워 읽으므로, 실시간 화면이 1초마다 물어도 매번 띄우지 않게 캐시해 두고 창 크기가 바뀌었다는
/// 신호(SIGWINCH)를 받았을 때만 다시 읽는다. 신호를 받을 수 없으면(tokio 런타임 밖 등) 예전처럼 매번 읽는다.
pub fn term_size_or(fallback: (usize, usize)) -> (usize, usize) {
    let env = |k: &str| std::env::var(k).ok().and_then(|s| s.parse::<usize>().ok());
    if let (Some(c), Some(r)) = (env("COLUMNS"), env("LINES")) {
        return (c, r);
    }
    let (c, r) = resize::cached(stty_size).unwrap_or(fallback);
    (env("COLUMNS").unwrap_or(c), env("LINES").unwrap_or(r))
}

/// `stty size`로 읽은 (cols, rows). 터미널이 아니면 None
fn stty_size() -> Option<(usize, usize)> {
    let tty = std::fs::File::open("/dev/tty").ok()?;
    let out = std::process::Command::new("stty").arg("size").stdin(tty).output().ok()?;
    let s = String::from_utf8(out.stdout).ok()?;
    let mut it = s.split_whitespace().map(|x| x.parse::<usize>().ok());
    let (rows, cols) = (it.next()??, it.next()??);
    (rows > 0 && cols > 0).then_some((cols, rows))
}

/// 창 크기 캐시: SIGWINCH를 받으면 다음 조회 때 다시 읽는다
mod resize {
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Mutex, Once,
    };

    static DIRTY: AtomicBool = AtomicBool::new(true);
    /// 신호 감시가 동작 중인지. 아니면 캐시를 믿지 않고 매번 읽는다
    static WATCHING: AtomicBool = AtomicBool::new(false);
    static START: Once = Once::new();
    static SIZE: Mutex<Option<(usize, usize)>> = Mutex::new(None);

    fn start_watch() {
        #[cfg(unix)]
        if let Ok(rt) = tokio::runtime::Handle::try_current() {
            START.call_once(|| {
                rt.spawn(async {
                    use tokio::signal::unix::{signal, SignalKind};
                    let Ok(mut s) = signal(SignalKind::window_change()) else { return };
                    WATCHING.store(true, Ordering::SeqCst);
                    while s.recv().await.is_some() {
                        DIRTY.store(true, Ordering::SeqCst);
                    }
                    WATCHING.store(false, Ordering::SeqCst);
                });
            });
        }
    }

    pub(super) fn cached(read: impl FnOnce() -> Option<(usize, usize)>) -> Option<(usize, usize)> {
        start_watch();
        let mut g = SIZE.lock().unwrap_or_else(|e| e.into_inner());
        // 먼저 깨끗하다고 표시한 뒤 읽는다: 읽는 사이에 온 신호는 다음 조회에서 반영
        if DIRTY.swap(false, Ordering::SeqCst) || !WATCHING.load(Ordering::SeqCst) {
            *g = read();
        }
        *g
    }

    #[cfg(all(test, unix))]
    mod tests {
        use super::*;

        #[tokio::test]
        async fn size_is_reread_only_after_sigwinch() {
            let reads = std::sync::atomic::AtomicUsize::new(0);
            let read = || {
                reads.fetch_add(1, Ordering::SeqCst);
                Some((80, 24))
            };
            assert_eq!(cached(read), Some((80, 24)));
            // 감시 태스크가 신호 등록을 마칠 때까지
            for _ in 0..100 {
                if WATCHING.load(Ordering::SeqCst) {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            assert!(WATCHING.load(Ordering::SeqCst));
            cached(read); // 등록 전에 읽은 값일 수 있어 한 번 더 맞춤
            let before = reads.load(Ordering::SeqCst);
            for _ in 0..5 {
                assert_eq!(cached(read), Some((80, 24)));
            }
            assert_eq!(reads.load(Ordering::SeqCst), before, "신호가 없으면 다시 읽지 않음");
            send_sigwinch_to_self();
            for _ in 0..100 {
                if DIRTY.load(Ordering::SeqCst) {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            cached(read);
            assert_eq!(reads.load(Ordering::SeqCst), before + 1, "창 크기가 바뀌면 다시 읽음");
        }

        fn send_sigwinch_to_self() {
            std::process::Command::new("kill").args(["-WINCH", &std::process::id().to_string()]).status().unwrap();
        }
    }
}

/// 한 프레임을 터미널 크기에 맞춰 그림: 넘치는 줄은 잘라 자동 줄바꿈·스크롤로 깜박이지 않게
pub fn draw(body: &str, (cols, rows): (usize, usize)) {
    let max_w = cols.saturating_sub(1).max(1);
    let mut s = String::new();
    for (i, line) in body.trim_end_matches('\n').split('\n').take(rows.max(1)).enumerate() {
        if i > 0 {
            s.push('\n');
        }
        let mut w = 0;
        let mut esc = false;
        for ch in line.chars() {
            if esc {
                esc = !ch.is_ascii_alphabetic();
                s.push(ch);
                continue;
            }
            if ch == '\x1b' {
                esc = true;
                s.push(ch);
                continue;
            }
            let mut buf = [0u8; 4];
            let cw = vis_w(ch.encode_utf8(&mut buf));
            if w + cw > max_w {
                s.push_str(RST);
                break;
            }
            w += cw;
            s.push(ch);
        }
        s.push_str("\x1b[K");
    }
    let mut out = std::io::stdout().lock();
    let _ = write!(out, "\x1b[?2026h\x1b[H{s}\x1b[J\x1b[?2026l");
    let _ = out.flush();
}

/// 지금 시각 KST (UTC+9) 시:분:초
pub fn now_hms() -> String {
    let s =
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0) + 9 * 3600;
    format!("{:02}:{:02}:{:02}", s / 3600 % 24, s / 60 % 60, s % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain(s: &str) -> String {
        let mut out = String::new();
        let mut esc = false;
        for ch in s.chars() {
            if esc {
                esc = !ch.is_ascii_alphabetic();
            } else if ch == '\x1b' {
                esc = true;
            } else {
                out.push(ch);
            }
        }
        out
    }

    #[test]
    fn formats_numbers() {
        assert_eq!(fmt_num(180800.0, 0), "180,800");
        assert_eq!(fmt_num(1234.5, 2), "1,234.50");
        assert_eq!(fmt_qty(5878.0), "5,878");
        assert_eq!(fmt_qty(0.25), "0.25");
    }

    #[test]
    fn usd_box_has_fixed_width_and_decimals() {
        let v = BoxView {
            title: "애플(AAPL)".into(),
            decimals: 2,
            base: Some(200.0),
            cur: Some(201.5),
            tick: 1,
            volume: Some(1000.0),
            last_qty: Some(3.0),
            neutral_qty: true,
            trade_time: "23:31:02".into(),
            asks: vec![Level { price: 201.51, qty: 10.0, delta: 2.0 }],
            bids: vec![Level { price: 201.5, qty: 0.5, delta: 0.0 }],
            ask_total: Some(10.0),
            bid_total: Some(0.5),
            ..Default::default()
        };
        let lines = book_box(&v, 3);
        assert_eq!(lines.len(), 3 * 2 + 6);
        for l in &lines {
            assert_eq!(vis_w(l), BOX_W, "{:?}", plain(l));
        }
        let all = lines.iter().map(|l| plain(l)).collect::<Vec<_>>().join("\n");
        assert!(all.contains("201.50↑ ▲1.50 +0.75%"), "{all}");
        assert!(all.contains("+2"), "{all}");
        assert!(all.contains("0.5"), "{all}");
        assert!(lines.iter().any(|l| l.contains(&format!("{REV}{BOLD}"))));
    }
}
