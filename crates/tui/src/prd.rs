//! `toss-ticker prd`: 주가 예측의 옵션과 화면 (앞으로의 가격 범위 그림, 마지막 날의 분포, 날짜별 가격 표)

use anyhow::{anyhow, bail, Result};
use tossinvest_analytics::prd::{Forecast, CLOSES, MIN_CLOSES, QUANTILES, TRAIN};
use tossinvest_core::symbol::{fmt_price, is_kr, normalize_code};
use tossinvest_core::watchlist;

use crate::braille;
use crate::text::{pad, rpad};

const DEFAULT_DAYS: usize = 60;
const MAX_DAYS: usize = 120;
const MAX_WIDTH: usize = 120;
/// 분포 막대의 가장 긴 길이
const BAR: usize = 16;
/// 그림에 보일 지난 종가 수 (앞으로의 거래일의 2배까지)
const PAST: usize = 120;

pub const USAGE: &str = "\
사용법: toss-ticker prd <종목...> [거래일] [--once]

  앞으로의 주가를 두 모형의 평균으로 예측해, 가격 범위와 마지막 날의 분포를 그립니다.
    BSTS     최근 250거래일의 종가에서 지금 수준과 오르내리는 기울기를 추정하고, 그 추정이 틀릴 수 있는 정도까지 넣음
    GARCH    최근 750거래일의 등락에서 요즘 얼마나 크게 흔들리는지를 추정 (일봉이 500개쯤보다 적으면 빼고 BSTS만 씀)
  일봉은 야후 파이낸스의 수정 종가라 토스 키 없이 됩니다.

  실시간: 터미널에서 실행하면 현재가가 바뀔 때마다 예측도 다시 계산해 그립니다.
          현재가는 토스 키가 있으면 토스(1초마다), 없으면 네이버 증권(10초마다)에서 받습니다.
          화면에서 30을 치고 Enter를 누르면 앞으로 30거래일로 바뀝니다.
          파이프로 출력하거나 --once면 야후 시세(장중 15~20분 늦음)로 한 번만 출력합니다.

  종목      국내 6자리 코드(005930) 또는 해외 티커(NVDA). 여러 개면 Tab 키로 다음 종목 (--once는 차례로 출력)

  옵션:
    거래일          앞으로 몇 거래일 (1~120, 기본 60 ≈ 석 달). -d 30, --days 30으로 적어도 같음
    --once          한 번만 출력하고 끝냄

  그림: 왼쪽 선은 지난 종가, ● 는 현재가, ━ 는 가운데 값,
        ▓ 는 50%, ▒ 까지는 80%, ░ 까지는 90%가 들어가는 범위
        오른쪽 막대는 마지막 날 가격의 분포. 길수록 그 가격 근처일 가능성이 큽니다
        (현재가 위는 빨강, 아래는 파랑. NO_COLOR 환경변수나 파이프 출력이면 색 없음)

  범위를 보는 화면이지 매매 신호가 아닙니다. 16종목의 과거 320번으로 시험했을 때 60거래일 뒤 가격의 92%가 90% 범위에
  들어갔지만, 방향은 늘 오른다고 찍는 것보다 못 맞혔습니다.
  실적 발표 같은 예정된 일정은 반영하지 않습니다.

  예: toss-ticker prd 005930
      toss-ticker prd NVDA AAPL 20";

#[derive(Debug, PartialEq)]
pub struct Opts {
    pub symbols: Vec<String>,
    /// 앞으로의 거래일 수
    pub days: usize,
    pub once: bool,
}

fn days(s: &str) -> Result<usize> {
    let n = s.parse().ok().filter(|n| (1..=MAX_DAYS).contains(n));
    n.ok_or_else(|| anyhow!("거래일은 1~{MAX_DAYS} 사이의 정수입니다: {s}"))
}

/// 실시간 화면에서 누른 키
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Key {
    Digit(char),
    Enter,
    Back,
    Clear, // Esc
    Next,  // Tab
}

/// 한 번에 읽은 바이트 → 키들. 화살표 같은 이스케이프 열은 무시
pub fn parse_keys(buf: &[u8]) -> Vec<Key> {
    match buf {
        [0x1b] => vec![Key::Clear],
        [0x1b, ..] => vec![],
        _ => buf
            .iter()
            .filter_map(|b| match b {
                b'0'..=b'9' => Some(Key::Digit(*b as char)),
                b'\r' | b'\n' => Some(Key::Enter),
                0x7f | 0x08 => Some(Key::Back),
                b'\t' => Some(Key::Next),
                _ => None,
            })
            .collect(),
    }
}

/// 화면에서 거래일을 입력하는 칸
#[derive(Default)]
pub struct DaysInput {
    typed: String,
    error: bool,
}

impl DaysInput {
    /// 숫자·Enter·지우기·Esc를 반영한다. Enter로 올바른 거래일이 정해지면 그 값
    pub fn key(&mut self, k: Key) -> Option<usize> {
        self.error = false;
        match k {
            // 세 자리면 충분하다 (최대 120)
            Key::Digit(c) if self.typed.len() < 3 => self.typed.push(c),
            Key::Back => drop(self.typed.pop()),
            Key::Clear => self.typed.clear(),
            Key::Enter if !self.typed.is_empty() => {
                let got = days(&std::mem::take(&mut self.typed)).ok();
                self.error = got.is_none();
                return got;
            }
            _ => {}
        }
        None
    }

    fn text(&self) -> String {
        match (self.typed.as_str(), self.error) {
            ("", false) => "숫자+Enter 거래일 변경".into(),
            ("", true) => format!("거래일은 1~{MAX_DAYS}"),
            (t, _) => format!("거래일 {t}_ (Enter 적용, Esc 취소)"),
        }
    }
}

/// `prd` 뒤의 인자들. 도움말이면 Ok(None)
pub fn parse_args(args: &[String]) -> Result<Option<Opts>> {
    let mut o = Opts { symbols: Vec::new(), days: DEFAULT_DAYS, once: false };
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "-h" | "--help" => return Ok(None),
            "--once" => o.once = true,
            "-d" | "--days" => {
                o.days = days(it.next().ok_or_else(|| anyhow!("{a} 값이 필요합니다\n\n{USAGE}"))?)?;
            }
            s if s.starts_with('-') => bail!("알 수 없는 옵션: {s}\n\n{USAGE}"),
            s => {
                for c in watchlist::split_codes(s) {
                    if c.len() < 6 && c.bytes().all(|b| b.is_ascii_digit()) {
                        o.days = days(&c)?;
                        continue;
                    }
                    let c = normalize_code(&c);
                    if !watchlist::valid_code(&c) {
                        bail!("알 수 없는 종목코드: {c}\n\n{USAGE}");
                    }
                    if !o.symbols.contains(&c) {
                        o.symbols.push(c);
                    }
                }
            }
        }
    }
    if o.symbols.is_empty() {
        bail!("종목이 필요합니다\n\n{USAGE}");
    }
    Ok(Some(o))
}

pub struct View {
    pub width: usize,
    /// 그림 줄 수
    pub height: usize,
    pub color: bool,
}

pub struct Stock<'a> {
    pub name: &'a str,
    pub code: &'a str,
    /// 오래된 것이 먼저, 마지막이 현재가
    pub closes: &'a [f64],
    /// 현재가가 언제 어디서 온 값인지
    pub when: &'a str,
}

/// 야후 일봉의 마지막 값이 언제 값인지. `running`은 그날 장이 아직 열려 있는지
pub fn bar_time(date: &str, running: bool) -> String {
    if running {
        format!("{date} 장중, 지연 시세")
    } else {
        format!("{date} 종가")
    }
}

const RED: &str = "\x1b[31m";
const BLUE: &str = "\x1b[34m";

struct Style {
    dim: &'static str,
    bold: &'static str,
    rst: &'static str,
    up: &'static str,
    down: &'static str,
}

impl Style {
    fn new(color: bool) -> Self {
        let c = |s| if color { s } else { "" };
        Style { dim: c("\x1b[2m"), bold: c("\x1b[1m"), rst: c("\x1b[0m"), up: c(RED), down: c(BLUE) }
    }
}

/// 날짜 사이는 직선으로 이은 백분위
fn band_at(bands: &[[f64; 7]], day: f64) -> [f64; 7] {
    let i = (day.floor() as usize).min(bands.len() - 1);
    let j = (i + 1).min(bands.len() - 1);
    std::array::from_fn(|k| bands[i][k] + (bands[j][k] - bands[i][k]) * day.fract())
}

/// 길이 `x`칸의 가로 막대. 마지막 칸은 1/8 단위
fn bar(x: f64) -> String {
    let n = (x * 8.0).round() as usize;
    let part = ["", "▏", "▎", "▍", "▌", "▋", "▊", "▉"][n % 8];
    "█".repeat(n / 8) + part
}

/// 지난 종가, 앞으로의 범위, 마지막 날의 분포를 한 그림에. 세로 눈금은 셋이 같다
fn chart(closes: &[f64], f: &Forecast, krw: bool, v: &View, st: &Style) -> String {
    let now = closes[closes.len() - 1];
    let days = f.bands.len() - 1;
    let end = f.bands[days];
    let label_w = end.iter().map(|b| fmt_price(b * now, krw).len()).max().unwrap_or(6);
    // 왼쪽 여백 2, 막대 앞 간격 2, 막대 뒤 " ◀ 가격 현재가"와 줄 끝 1칸
    let pw = v.width.min(MAX_WIDTH).saturating_sub(label_w + BAR + 15).max(24);
    let shown = closes.len().min(PAST.min(days * 2) + 1);
    let recent: Vec<f64> = closes[closes.len() - shown..].iter().map(|c| c / now).collect();
    let past_w = pw * 2 / 5;
    let future_w = (pw - past_w).min(days * 6);

    let all = || recent.iter().copied().chain(f.bands.iter().flat_map(|b| [b[0], b[6]]));
    let (up, down) = (all().fold(1.0, f64::max) - 1.0, 1.0 - all().fold(1.0, f64::min));
    // 현재가를 줄 한가운데에 맞춘다. 줄 경계에 걸리면 가운데 값이 두 줄을 오가며 끊겨 보인다
    let h = v.height.max(6);
    let rows = (h - 1) as f64;
    let base = (up / (up + down + 1e-9) * rows).round().clamp(1.0, rows - 1.0);
    let unit = (up / base).max(down / (rows - base)).max(1e-9);
    let top = 1.0 + (base + 0.5) * unit;
    let row = |m: f64| (((top - m) / unit).floor().max(0.0) as usize).min(h - 1);
    let now_row = row(1.0);

    // 점자 한 칸은 세로 4점이라 맨 위와 맨 아래 점이 줄의 끝에서 1/8씩 안쪽에 있다. 점이 값보다 적으면 솎아 그린다
    let dots = past_w * 2;
    let pick = |i: usize| recent[i * (shown - 1) / (dots - 1).max(1)];
    let line: Vec<f64> = if shown > dots { (0..dots).map(pick).collect() } else { recent.clone() };
    let past = braille::line(&line, top - (h as f64 - 0.125) * unit, top - 0.125 * unit, past_w, h).0;

    let mut counts = vec![0usize; h];
    for m in &f.finals {
        let at = (top - m) / unit;
        if (0.0..h as f64).contains(&at) {
            counts[at as usize] += 1;
        }
    }
    let most = counts.iter().copied().max().unwrap_or(1).max(1) as f64;
    let labels = [(6, "상위 5%"), (3, "가운데"), (0, "하위 5%")];
    let per_day = future_w as f64 / days as f64;
    let (dim, bold, rst) = (st.dim, st.bold, st.rst);
    let mut out = String::new();
    for r in 0..h {
        let future: String = (1..=future_w)
            .map(|c| {
                let b = band_at(&f.bands, c as f64 / per_day).map(row);
                let within = |k: usize| (b[6 - k]..=b[k]).contains(&r);
                match () {
                    _ if r == b[3] => '━',
                    _ if within(2) => '▓',
                    _ if within(1) => '▒',
                    _ if within(0) => '░',
                    _ => ' ',
                }
            })
            .collect();
        let dot = if r == now_row { format!("{bold}●{rst}") } else { " ".into() };
        let past: String = past[r].iter().collect();
        let side = match r.cmp(&now_row) {
            std::cmp::Ordering::Less => st.up,
            std::cmp::Ordering::Equal => dim,
            std::cmp::Ordering::Greater => st.down,
        };
        let hist = pad(&bar(counts[r] as f64 / most * BAR as f64), BAR);
        let label = if r == now_row {
            format!("{bold}◀ {} 현재가{rst}", fmt_price(now, krw))
        } else {
            let at = labels.iter().find(|(k, _)| row(end[*k]) == r);
            at.map(|(k, name)| format!("{} {dim}{name}{rst}", fmt_price(end[*k] * now, krw))).unwrap_or_default()
        };
        out += &format!("  {past}{dot}{side}{future}  {hist}{rst} {label}");
        out.push('\n');
    }
    let end = format!("{days}거래일 뒤");
    let ago = format!("{}거래일 전", shown - 1);
    out += &format!(
        "  {dim}{}{rst}{bold}▲ 현재{rst}{dim}{}  {days}일 뒤 분포{rst}\n",
        pad(&ago, past_w),
        rpad(&end, (future_w + 1).saturating_sub(6)),
    );
    out
}

/// 표에 보일 날짜: 기간의 1/4, 1/2, 전체
fn checkpoints(days: usize) -> Vec<usize> {
    let mut v = vec![days.div_ceil(4), days.div_ceil(2), days];
    v.dedup();
    v
}

pub fn render(s: &Stock, f: &Forecast, v: &View) -> String {
    let st = Style::new(v.color);
    let (dim, bold, rst) = (st.dim, st.bold, st.rst);
    let krw = is_kr(s.code);
    let now = s.closes[s.closes.len() - 1];
    let days = f.bands.len() - 1;
    let name = if s.name == s.code { s.code.to_string() } else { format!("{} {}", s.name, s.code) };
    let (model, used) = if f.mixed { ("BSTS+GARCH", CLOSES) } else { ("BSTS", TRAIN) };
    let mut out = format!("{bold}{name}{rst} · 앞으로 {days}거래일 주가 예측 ({model})\n");
    out += &format!(
        "현재가 {bold}{}{rst}  {dim}{} · 최근 {}거래일로 추정{rst}\n\n",
        fmt_price(now, krw),
        s.when,
        s.closes.len().min(used)
    );
    if !f.mixed {
        out += &format!("{dim}일봉이 모자라거나 거래가 드물어 GARCH를 섞지 않았습니다{rst}\n\n");
    }
    out += &chart(s.closes, f, krw, v, &st);
    out += &format!("  {dim}● 현재가  ━ 가운데 값  ▓ 50% 범위  ▒ 80%  ░ 90%{rst}\n\n");

    let signed = |m: f64| {
        let x = (m - 1.0) * 100.0;
        let t = if x.abs() < 0.05 { "0.0%".to_string() } else { format!("{x:+.1}%") };
        let col = match x {
            x if x.abs() < 0.05 => "",
            x if x > 0.0 => st.up,
            _ => st.down,
        };
        format!("{col}{}{}", rpad(&t, 8), if col.is_empty() { "" } else { rst })
    };
    let at = checkpoints(days);
    let head: String = at.iter().map(|d| rpad(&format!("{d}거래일 뒤"), 22)).collect();
    out += &format!("{dim}{}{head}{rst}\n", pad("가격 (현재가 대비)", 20));
    for (k, q) in QUANTILES.iter().enumerate().rev() {
        let name = match *q {
            0.5 => "가운데".to_string(),
            q if q > 0.5 => format!("상위 {:.0}%", (1.0 - q) * 100.0),
            q => format!("하위 {:.0}%", q * 100.0),
        };
        out += &pad(&name, 20);
        for &d in &at {
            let m = f.bands[d][k];
            out += &rpad(&format!("{} {}", fmt_price(m * now, krw), signed(m)), 22);
        }
        out.push('\n');
    }

    out += &format!("\n{dim}{days}거래일 뒤의 확률{rst}\n");
    let chance = |name: &str, p: f64| format!("{}{bold}{:.0}%{rst}\n", pad(name, 20), p * 100.0);
    out += &chance("10% 넘게 오름", f.above(1.1));
    out += &chance("지금보다 높음", f.above(1.0));
    out += &chance("10% 넘게 내림", 1.0 - f.above(0.9));
    out.lines().map(|l| format!("{}\n", l.trim_end())).collect()
}

/// 실시간 화면의 맨 윗줄: 종목이 여럿이면 지금 보는 종목을 [ ]로, 그리고 쓸 수 있는 키
pub fn tabs(names: &[&str], shown: usize, input: &DaysInput, color: bool) -> String {
    let st = Style::new(color);
    let (dim, bold, rst) = (st.dim, st.bold, st.rst);
    let edit = if input.typed.is_empty() && !input.error {
        input.text()
    } else {
        format!("{rst}{bold}{}{rst}{dim}", input.text())
    };
    if names.len() < 2 {
        return format!("{dim}실시간 · {edit} · Ctrl+C 종료{rst}\n");
    }
    let one = |(i, n): (usize, &&str)| if i == shown { format!("{bold}[{n}]{rst}") } else { format!("{dim}{n}{rst}") };
    let list: Vec<String> = names.iter().enumerate().map(one).collect();
    format!("{dim}실시간 · {edit} · Tab 다음 종목 · Ctrl+C 종료{rst}  {}\n", list.join(" "))
}

/// 일봉이 모자라거나 움직이지 않아 예측하지 못한 종목
pub fn too_short(name: &str, code: &str, closes: usize) -> String {
    let why = if closes < MIN_CLOSES {
        format!("일봉이 {closes}개뿐입니다 ({MIN_CLOSES}개 이상 필요)")
    } else {
        "최근 가격이 움직이지 않았습니다".into()
    };
    format!("{name} {code}: 예측할 수 없습니다. {why}\n")
}

pub fn footer(color: bool) -> String {
    let st = Style::new(color);
    format!(
        "\n{}범위를 보는 화면이지 매매 신호가 아닙니다. 과거 320번 시험에서 90% 범위는 약 90% 맞았지만,\n\
         가운데 값과 오를 확률은 방향을 늘 오른다고 찍는 것보다 못 맞혔습니다.{}\n",
        st.dim, st.rst
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::text::vis_w;

    fn parse(s: &str) -> Result<Option<Opts>> {
        parse_args(&s.split_whitespace().map(String::from).collect::<Vec<_>>())
    }

    #[test]
    fn options() {
        let o = parse("005930,nvda NVDA -d 20").unwrap().unwrap();
        assert_eq!(o, Opts { symbols: vec!["005930".into(), "NVDA".into()], days: 20, once: false });
        assert_eq!(parse("nvda").unwrap().unwrap().days, 60);
        assert!(parse("nvda --once").unwrap().unwrap().once);
        assert_eq!(parse("nvda --help").unwrap(), None);
        for s in ["", "NVDA -d 0", "NVDA -d 121", "NVDA -d", "NVDA --foo", "NVDA a/b"] {
            assert!(parse(s).is_err(), "{s}");
        }
        let o = parse("005930 30").unwrap().unwrap();
        assert_eq!((o.symbols, o.days), (vec!["005930".to_string()], 30));
        assert!(parse("NVDA 121").unwrap_err().to_string().contains("1~120"));
        assert!(parse("30").is_err());
    }

    fn screen(days: usize, width: usize, color: bool, code: &str) -> String {
        screen_of(days, width, color, code, true)
    }

    fn screen_of(days: usize, width: usize, color: bool, code: &str, mixed: bool) -> String {
        let closes: Vec<f64> = (0..200).map(|i| 70_000.0 * (1.0 + 0.1 * (i as f64 / 9.0).sin())).collect();
        // 날이 갈수록 넓어지는 범위
        let z = [-1.64, -1.28, -0.67, 0.0, 0.67, 1.28, 1.64];
        let at = |d: usize, z: f64| (0.001 * d as f64 + 0.02 * z * (d as f64).sqrt()).exp();
        let bands = (0..=days).map(|d| z.map(|z| at(d, z))).collect();
        let finals = (0..1000).map(|i| at(days, (i as f64 - 499.5) / 250.0)).collect();
        let f = Forecast { bands, finals, mixed };
        let s = Stock { name: "삼성전자", code, closes: &closes, when: &bar_time("2026-12-30", false) };
        render(&s, &f, &View { width, height: 14, color })
    }

    #[test]
    fn shows_range_distribution_and_table() {
        let s = screen(60, 100, false, "005930");
        assert!(!s.contains('\x1b'));
        for t in [
            "주가 예측 (BSTS+GARCH)",
            "●",
            "━",
            "▓",
            "▒",
            "░",
            "█",
            "현재가",
            "상위 5%",
            "15거래일 뒤",
            "지금보다 높음",
        ] {
            assert!(s.contains(t), "{t}\n{s}");
        }
        assert!(s.contains("최근 200거래일") && s.contains("2026-12-30 종가"), "{s}");
        assert_eq!(s.matches('●').count(), 2, "그림과 범례에 한 번씩\n{s}");
    }

    #[test]
    fn tells_when_garch_is_left_out() {
        let note = "GARCH를 섞지 않았습니다";
        assert!(!screen(60, 100, false, "NVDA").contains(note));
        let s = screen_of(60, 100, false, "NVDA", false);
        assert!(s.contains("주가 예측 (BSTS)") && s.contains(note), "{s}");
    }

    #[test]
    fn fits_width_for_any_horizon() {
        for days in [1, 2, 20, 120] {
            for width in [80, 100, 200] {
                for l in screen(days, width, true, "NVDA").lines() {
                    assert!(vis_w(l) <= MAX_WIDTH.min(width.max(86)), "{days} {width}: {l}");
                }
            }
        }
    }

    #[test]
    fn types_trading_days() {
        let mut i = DaysInput::default();
        let mut press = |b: &[u8]| (parse_keys(b).into_iter().filter_map(|k| i.key(k)).last(), i.text());
        assert_eq!(press(b"3"), (None, "거래일 3_ (Enter 적용, Esc 취소)".into()));
        assert_eq!(press(b"0\r").0, Some(30));
        assert_eq!(press(b"999\r"), (None, "거래일은 1~120".into()));
        assert_eq!(press(b"12\x7f0\n").0, Some(10));
        assert_eq!(press(b"12").0, None);
        press(b"\x1b");
        assert_eq!(press(b"\r"), (None, "숫자+Enter 거래일 변경".into()));
        assert_eq!(parse_keys(b"\x1b[A"), []);
        assert_eq!(parse_keys(b"\t"), [Key::Next]);
    }

    #[test]
    fn tabs_mark_the_shown_symbol() {
        let none = DaysInput::default();
        let s = tabs(&["005930", "NVDA"], 1, &none, false);
        assert!(s.contains("005930 [NVDA]") && s.contains("Tab"), "{s}");
        assert!(!tabs(&["NVDA"], 0, &none, false).contains("Tab"));
    }

    #[test]
    fn says_why_there_is_no_forecast() {
        assert!(too_short("새 회사", "000001", 30).contains("30개뿐"));
        assert!(too_short("멈춘 회사", "000001", 300).contains("움직이지"));
    }

    #[test]
    fn bar_lengths() {
        assert_eq!((bar(0.0), bar(2.0), bar(1.5)), (String::new(), "██".into(), "█▌".into()));
    }
}
