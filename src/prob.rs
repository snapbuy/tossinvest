//! `toss-ticker prob`·`kiwoom-ticker prob` 공용: 지금 현재가에 사면 짧은 기간(기본 1거래일) 안에 비용을 빼고 +N% 수익이 날 확률과
//! -N% 손절가에 닿을 확률
//!
//! 일봉(수정주가)의 시가·고가·종가로 목표 수익률마다 과거 비율을 센다.
//! - 다음 거래일 안에 닿음: 어느 날 종가에 샀다면 이후 h거래일 동안 고가가 목표 매도가 이상이었던 비율
//!   (지정가 매도를 걸어 두면 체결됐을 비율. 갭 상승으로 시가가 넘어도 체결로 셈)
//! - 종가 기준: h거래일 뒤 종가가 목표 매도가 이상이었던 비율 (마감까지 들고 갔을 때)
//! - 당일: 그날 시가에 샀다면 그날 장중 고가가 목표에 닿은 비율 (밤사이 갭 없이 장중만)
//! - 정규모형: 로그가격이 추세 0인 브라운 운동이라고 볼 때 h일 안에 목표에 닿을 확률 (반사 원리: 2·(1-Φ(b/σ√h)))
//!
//! 손절은 같은 방식으로 저가가 손절가 이하로 내려간 비율을 센다.
//!
//! 목표 매도가 = 매수가 × (1 + 왕복 비용) × (1 + 목표 수익률), 손절가 = 매수가 × (1 + 왕복 비용) × (1 - 손절 폭). 과거 분포가 이어진다는 가정의 참고치이지 예측이 아니다.

use anyhow::{anyhow, bail, Result};

use crate::{candles::Candle, with_commas};

const DEFAULT_DAYS: usize = 750;
const MAX_DAYS: usize = 2000;
const DEFAULT_TARGETS: [f64; 8] = [0.5, 1.0, 1.5, 2.0, 2.5, 3.0, 4.0, 5.0];
/// 막대 그래프 칸 수 (100%일 때)
const BAR_W: usize = 30;
/// 변동성이 요즘과 예전이 다를 수 있어 최근 구간 비율도 따로 보임
const RECENT: usize = 60;
/// 과거 구간이 이보다 적으면 계산하지 않음
const MIN_WINDOWS: usize = 20;
/// 왕복 매매비용 기본값(%). 국내: 증권거래세 0.20% + 매수·매도 수수료 0.015%×2,
/// 해외: 매수·매도 수수료 0.1%×2 (환전 비용은 넣지 않음)
const FEE_KR: f64 = 0.23;
const FEE_US: f64 = 0.2;

/// 국내(원화)·해외 기본 왕복 비용(%)
pub fn default_fee(krw: bool) -> f64 {
    if krw {
        FEE_KR
    } else {
        FEE_US
    }
}

/// 도움말 (cmd: "toss-ticker prob" 등)
pub fn usage(cmd: &str) -> String {
    format!(
        "\
사용법: {cmd} <종목...> [옵션]

  종목      국내 6자리 코드(005930) 또는 해외 티커(NVDA). 여러 개면 차례로 계산

  옵션:
    -t, --target LIST  비용을 뺀 목표 수익률(%), 쉼표로 여러 개 (기본 0.5,1,1.5,2,2.5,3,4,5)
    -s, --stop LIST    비용 포함 손절 폭(%), 쉼표로 여러 개 (기본 목표와 같음). --no-stop이면 손절 안 보임
    -d, --hold N       몇 거래일 안에 (기본 1 = 다음 거래일 장 마감까지)
    -n, --days N       과거 몇 거래일의 일봉으로 계산할지 (기본 750 ≈ 3년, 최대 2000)
    -f, --fee PCT      왕복 매매비용(%) (기본 국내 0.23 = 거래세 0.20 + 수수료, 해외 0.2). 0이면 비용 없이
    --once             한 번만 그리고 끝냄 (toss-ticker는 기본으로 실시간 체결가로 계속 다시 계산)

  지금 현재가에 사서 목표 매도가(현재가 × (1+비용) × (1+목표))나 손절가(현재가 × (1+비용) × (1-손절))를
  걸었을 때. 표는 가격 사다리처럼 위에 목표(+), 가운데 현재가, 아래에 손절(-)을 놓습니다:
    닿음       과거 어느 날 종가에 샀다면 이후 N거래일 안에 고가(손절은 저가)가 그 가격에 닿은 비율
               (전체 기간 / 최근 60거래일)
    종가       N거래일 뒤 종가가 목표 이상(손절은 손절가 이하)이었던 비율 (마감까지 들고 갔을 때)
    당일       그날 시가에 샀다면 그날 장중에 닿은 비율 (밤사이 갭 없이 장중만)
    정규모형   추세 0, 일간 변동성 σ의 랜덤워크가 N일 안에 닿을 확률
  표 오른쪽 막대는 '닿음 전체' 확률(목표 빨강, 손절 파랑, 한 칸 = 100/30%)이고 │ 는 정규모형 확률 위치입니다.
  맨 아래 '손실 확률'은 N거래일 뒤 종가로 팔면 비용 포함 손실(마이너스 수익률)일 확률입니다.
    장마감까지 정규장 중에 실시간 체결을 받고 있으면, 남은 장 시간 동안 랜덤워크가 닿을 확률 (toss-ticker)
  고가에 '닿음'은 그 가격에 체결될 수 있었다는 뜻이고, 정확히 고가에 건 지정가는 안 채워질 수도 있습니다.
  과거 분포가 앞으로도 같다는 가정의 참고치입니다.

  예: {cmd} 005930
      {cmd} NVDA -t 1,2,3 -s 1,2 -d 5
      {cmd} 005930 000660 --fee 0"
    )
}

// ───────────────────────── 옵션 ─────────────────────────

#[derive(Debug, PartialEq)]
pub struct Opts {
    pub symbols: Vec<String>,
    pub days: usize,
    pub hold: usize,
    pub targets: Vec<f64>,
    /// 손절 폭(%, 양수). 비어 있으면 손절 줄을 안 그림
    pub stops: Vec<f64>,
    pub fee: Option<f64>,
    /// 한 번만 그리고 끝냄 (toss-ticker는 기본이 실시간 갱신)
    pub once: bool,
}

fn pct_arg(s: &str, name: &str) -> Result<f64> {
    let x: f64 = s.trim().trim_end_matches('%').parse().map_err(|_| anyhow!("{name}는 숫자(%): {s}"))?;
    if !(x.is_finite() && (0.0..50.0).contains(&x)) {
        bail!("{name}는 0 이상 50 미만(%): {s}");
    }
    Ok(x)
}

/// "1,2%,0.5" → [0.5, 1, 2] (0보다 큰 %만, 중복 제거, 오름차순)
fn pct_list(s: &str, name: &str) -> Result<Vec<f64>> {
    let mut v = Vec::new();
    for p in s.split(',').filter(|p| !p.trim().is_empty()) {
        let x = pct_arg(p, name)?;
        if x <= 0.0 {
            bail!("{name}는 0보다 커야 합니다: {s}");
        }
        if !v.contains(&x) {
            v.push(x);
        }
    }
    if v.is_empty() {
        bail!("{name} 값이 비었습니다");
    }
    v.sort_by(f64::total_cmp);
    Ok(v)
}

/// 종목은 대문자로만 바꿔 모은다 (정규화·검증은 부르는 쪽에서)
pub fn parse_args(args: &[String], cmd: &str) -> Result<Opts> {
    let mut o = Opts {
        symbols: Vec::new(),
        days: DEFAULT_DAYS,
        hold: 1,
        targets: DEFAULT_TARGETS.to_vec(),
        stops: Vec::new(),
        fee: None,
        once: false,
    };
    let mut stops: Option<Vec<f64>> = None;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut value =
            |name: &str| it.next().cloned().ok_or_else(|| anyhow!("{name} 값이 필요합니다\n\n{}", usage(cmd)));
        match a.as_str() {
            "-h" | "--help" => {
                println!("{}", usage(cmd));
                std::process::exit(0);
            }
            "-n" | "--days" => {
                let n: usize = value(a)?.parse().map_err(|_| anyhow!("--days는 숫자"))?;
                if n < 30 {
                    bail!("--days는 30 이상");
                }
                o.days = n.min(MAX_DAYS);
            }
            "-d" | "--hold" => {
                let h: usize = value(a)?.parse().map_err(|_| anyhow!("--hold는 거래일 수"))?;
                if !(1..=250).contains(&h) {
                    bail!("--hold는 1~250 거래일");
                }
                o.hold = h;
            }
            "-t" | "--target" => o.targets = pct_list(&value(a)?, "--target")?,
            "-s" | "--stop" => stops = Some(pct_list(&value(a)?, "--stop")?),
            "--no-stop" => stops = Some(Vec::new()),
            "--once" => o.once = true,
            "-f" | "--fee" => o.fee = Some(pct_arg(&value(a)?, "--fee")?),
            s if s.starts_with('-') => bail!("알 수 없는 옵션: {s}\n\n{}", usage(cmd)),
            s => {
                for c in s.split(|c: char| c == ',' || c.is_whitespace()).filter(|c| !c.is_empty()) {
                    let c = c.trim().to_uppercase();
                    if !o.symbols.contains(&c) {
                        o.symbols.push(c);
                    }
                }
            }
        }
    }
    o.stops = stops.unwrap_or_else(|| o.targets.clone());
    if o.symbols.is_empty() {
        bail!("종목이 필요합니다\n\n{}", usage(cmd));
    }
    Ok(o)
}

// ───────────────────────── 계산 ─────────────────────────

/// 일간 로그수익률(종가 대비)의 표본표준편차
pub fn daily_sigma(cs: &[Candle]) -> Option<f64> {
    let l: Vec<f64> = cs.windows(2).filter(|w| w[0].c > 0.0 && w[1].c > 0.0).map(|w| (w[1].c / w[0].c).ln()).collect();
    if l.len() < 2 {
        return None;
    }
    let n = l.len() as f64;
    let mu = l.iter().sum::<f64>() / n;
    Some((l.iter().map(|x| (x - mu).powi(2)).sum::<f64>() / (n - 1.0)).sqrt())
}

/// 목표 매도가(손절가) 배수: (1+비용)(1+목표). 손절은 목표에 음수(-2 = -2%)
pub fn multiple(target_pct: f64, fee_pct: f64) -> f64 {
    (1.0 + fee_pct / 100.0) * (1.0 + target_pct / 100.0)
}

/// 성공 횟수와 전체 횟수
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Count {
    pub hit: usize,
    pub n: usize,
}

impl Count {
    pub fn pct(&self) -> Option<f64> {
        (self.n >= MIN_WINDOWS).then_some(self.hit as f64 / self.n as f64 * 100.0)
    }
}

/// 종가에 사서 h거래일 안에 m배에 닿은 횟수(목표 up: 고가 ≥, 손절: 저가 ≤)와
/// h거래일 뒤 종가가 m배 이상(손절: 이하)인 횟수. 매수일이 `from` 이후인 것만 (최근 구간용)
pub fn after_close(cs: &[Candle], h: usize, m: f64, up: bool, from: usize) -> (Count, Count) {
    let (mut touch, mut close) = (Count::default(), Count::default());
    for i in from..cs.len().saturating_sub(h) {
        let base = cs[i].c;
        if base <= 0.0 {
            continue;
        }
        let goal = base * m;
        let path = &cs[i + 1..=i + h];
        let touched = if up {
            path.iter().map(|c| c.h).fold(f64::MIN, f64::max) >= goal
        } else {
            path.iter().map(|c| c.l).fold(f64::MAX, f64::min) <= goal
        };
        let end = cs[i + h].c;
        touch.n += 1;
        close.n += 1;
        touch.hit += touched as usize;
        close.hit += (if up { end >= goal } else { end <= goal }) as usize;
    }
    (touch, close)
}

/// 시가에 사서 그날 장중 m배에 닿은 횟수 (up: 고가 ≥, 손절: 저가 ≤)
pub fn same_day(cs: &[Candle], m: f64, up: bool) -> Count {
    let mut k = Count::default();
    for c in cs.iter().filter(|c| c.o > 0.0) {
        k.n += 1;
        k.hit += (if up { c.h >= c.o * m } else { c.l <= c.o * m }) as usize;
    }
    k
}

/// 추세 0 랜덤워크가 h일 안에 로그거리 |ln(m)|에 닿을 확률(%) (반사 원리, 위아래 대칭)
pub fn model_touch(sigma: f64, h: usize, m: f64) -> f64 {
    let b = m.ln().abs();
    if sigma <= 0.0 {
        return if b <= 0.0 { 100.0 } else { 0.0 };
    }
    (2.0 * (1.0 - norm_cdf(b / (sigma * (h as f64).sqrt())))).min(1.0) * 100.0
}

/// 표준정규 누적분포 (Abramowitz–Stegun 7.1.26, 오차 < 1.5e-7)
pub fn norm_cdf(z: f64) -> f64 {
    let x = z.abs() / std::f64::consts::SQRT_2;
    let t = 1.0 / (1.0 + 0.3275911 * x);
    let poly = t * (0.254829592 + t * (-0.284496736 + t * (1.421413741 + t * (-1.453152027 + t * 1.061405429))));
    let erf = 1.0 - poly * (-x * x).exp();
    if z >= 0.0 {
        0.5 * (1.0 + erf)
    } else {
        0.5 * (1.0 - erf)
    }
}

// ───────────────────────── 장 시간 ─────────────────────────

/// (년, 월, 일) → 유닉스 일수 (Howard Hinnant의 days_from_civil)
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// 유닉스 일수 → 년
fn year_of(days: i64) -> i64 {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    yoe + era * 400 + i64::from(mp >= 10)
}

/// 그 달 n번째 일요일의 유닉스 일수 (1970-01-01은 목요일)
fn nth_sunday(y: i64, m: i64, n: i64) -> i64 {
    let first = days_from_civil(y, m, 1);
    let dow = (first + 4).rem_euclid(7); // 0 = 일요일
    first + (7 - dow) % 7 + 7 * (n - 1)
}

/// 미 동부 UTC 오프셋(초): 3월 둘째 일요일 02:00 EST ~ 11월 첫째 일요일 02:00 EDT는 서머타임(-4h)
fn us_eastern_offset(now: i64) -> i64 {
    let y = year_of(now.div_euclid(86_400));
    let start = nth_sunday(y, 3, 2) * 86_400 + 7 * 3600; // 02:00 EST = 07:00 UTC
    let end = nth_sunday(y, 11, 1) * 86_400 + 6 * 3600; // 02:00 EDT = 06:00 UTC
    if (start..end).contains(&now) {
        -4 * 3600
    } else {
        -5 * 3600
    }
}

/// 그 시장 현지 시각의 UTC 오프셋(초): 국내 KST, 미국 동부시간 (서머타임 반영)
pub fn market_offset(kr: bool, now: i64) -> i64 {
    if kr {
        9 * 3600
    } else {
        us_eastern_offset(now)
    }
}

/// 그 시장 현지 시각 "HH:MM:SS" (국내 KST, 미국 동부시간 서머타임 반영)
pub fn market_hms(kr: bool, now: i64) -> String {
    let t = (now + market_offset(kr, now)).rem_euclid(86_400);
    format!("{:02}:{:02}:{:02}", t / 3600, t / 60 % 60, t % 60)
}

/// 정규장 남은 비율 (0, 1]. 장 밖·주말이면 None (휴장일은 모름: 체결이 오는지로 따로 판단)
/// 국내 09:00~15:30 KST, 미국 09:30~16:00 동부시간
pub fn session_left(kr: bool, now: i64) -> Option<f64> {
    let (off, open, close) =
        if kr { (9 * 3600, 9 * 3600, 15 * 3600 + 1800) } else { (us_eastern_offset(now), 9 * 3600 + 1800, 16 * 3600) };
    let local = now + off;
    let dow = (local.div_euclid(86_400) + 4).rem_euclid(7);
    if dow == 0 || dow == 6 {
        return None;
    }
    let t = local.rem_euclid(86_400);
    (open..close).contains(&t).then(|| (close - t) as f64 / (close - open) as f64)
}

// ───────────────────────── 화면 ─────────────────────────

/// 터미널 표시 폭 (한글 등 넓은 글자는 2칸)
fn disp_w(s: &str) -> usize {
    s.chars().map(|c| if c >= '\u{1100}' { 2 } else { 1 }).sum()
}

fn pad(s: &str, w: usize) -> String {
    format!("{s}{}", " ".repeat(w.saturating_sub(disp_w(s))))
}

fn lpad(s: &str, w: usize) -> String {
    format!("{}{s}", " ".repeat(w.saturating_sub(disp_w(s))))
}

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
            head += &if i == 0 { pad(name, *w) } else { lpad(name, *w) };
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
        line += &lpad(&price_text(price * m, v.krw), heads[1].1);
        line += &format!("{bold}{}{rst}", lpad(&pct_text(touch.pct()), heads[2].1));
        line += &format!("{bold}{}{rst}", lpad(&pct_text(touch_recent.pct()), heads[3].1));
        line += &lpad(&pct_text(close.pct()), heads[4].1);
        line += &lpad(&pct_text(if hold == 1 { same_day(cs, m, up).pct() } else { None }), heads[5].1);
        let model = model_touch(sigma, hold, m);
        line += &format!("{dim}{}{rst}", lpad(&format!("{model:.1}%"), heads[6].1));
        if let Some(left) = v.session_left {
            let p = model_touch(sigma * left.sqrt(), 1, m);
            line += &format!("{bold}{}{rst}", lpad(&format!("{p:.1}%"), heads[7].1));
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
        let side = total.saturating_sub(disp_w(&mid)) / 2;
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

// ───────────────────────── 테스트 ─────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_args_t(a: &[String]) -> Result<Opts> {
        parse_args(a, "test prob")
    }

    fn args(s: &str) -> Vec<String> {
        s.split_whitespace().map(String::from).collect()
    }

    fn c(o: f64, h: f64, cl: f64) -> Candle {
        Candle { ts: "2026-12-17T00:00:00+09:00".into(), o, h, l: o.min(cl), c: cl, v: 0.0 }
    }

    #[test]
    fn parse_options() {
        let o = parse_args_t(&args("005930 nvda -t 2,1%,2 -d 3 -n 1500 --fee 0.3%")).unwrap();
        assert_eq!(o.symbols, vec!["005930", "NVDA"]);
        assert!(usage("kiwoom-ticker prob").contains("kiwoom-ticker prob 005930"));
        assert_eq!(o.targets, vec![1.0, 2.0]);
        assert_eq!(o.stops, vec![1.0, 2.0], "손절 기본은 목표와 같음");
        assert_eq!((o.hold, o.days, o.fee), (3, 1500, Some(0.3)));
        let o = parse_args_t(&args("005930 -s 3,1 -t 2")).unwrap();
        assert_eq!((o.targets.clone(), o.stops.clone()), (vec![2.0], vec![1.0, 3.0]));
        assert!(parse_args_t(&args("005930 --no-stop")).unwrap().stops.is_empty());
        assert!(parse_args_t(&args("005930 -s 0")).is_err());
        let o = parse_args_t(&args("005930")).unwrap();
        assert_eq!((o.hold, o.days, o.targets.clone(), o.fee), (1, 750, DEFAULT_TARGETS.to_vec(), None));
        assert!(parse_args_t(&args("-t 1")).is_err(), "종목 없으면 에러");
        assert!(parse_args_t(&args("005930 -t 0")).is_err());
        assert!(parse_args_t(&args("005930 -t x")).is_err());
        assert!(parse_args_t(&args("005930 -d 0")).is_err());
        assert!(parse_args_t(&args("005930 -f -1")).is_err());
        assert!(parse_args_t(&args("005930 -n 10")).is_err());
    }

    #[test]
    fn target_multiple_includes_fee() {
        assert!((multiple(1.0, 0.23) - 1.0023 * 1.01).abs() < 1e-12);
        assert_eq!(multiple(2.0, 0.0), 1.02);
    }

    #[test]
    fn touch_and_close_counts() {
        // 종가 100에 사면 다음날 고가 101.5 (닿음 +1%), 종가 100.5 (종가로는 실패)
        // 종가 100.5에 사면 다음날 고가 101 (+0.5%만), 종가 99
        // 종가 99에 사면 다음날 고가 102 (+3%), 종가 101.5
        let cs = vec![c(100.0, 100.0, 100.0), c(100.0, 101.5, 100.5), c(100.5, 101.0, 99.0), c(99.0, 102.0, 101.5)];
        let (t, cl) = after_close(&cs, 1, 1.01, true, 0);
        assert_eq!((t.hit, t.n), (2, 3));
        assert_eq!((cl.hit, cl.n), (1, 3));
        let (t, _) = after_close(&cs, 2, 1.01, true, 0);
        assert_eq!((t.hit, t.n), (2, 2));
        let (t, _) = after_close(&cs, 1, 1.01, true, 2);
        assert_eq!((t.hit, t.n), (1, 1));
        // 당일: 시가 대비 고가 +1% 이상은 1번째(+1.5%)와 3번째(+3.03%)
        let k = same_day(&cs, 1.01, true);
        assert_eq!((k.hit, k.n), (2, 4));
        assert_eq!(k.pct(), None, "표본이 적으면 표시 안 함");
        // 손절 -1%: 저가는 min(시가, 종가) → 100.5에 산 다음날 저가 99 (99.5 이하) 한 번,
        // 종가 기준도 그 한 번
        let (t, cl) = after_close(&cs, 1, 0.99, false, 0);
        assert_eq!((t.hit, cl.hit, t.n), (1, 1, 3));
        // 당일 시가 대비 -1%: 시가 100.5 → 저가 99 한 번
        assert_eq!(same_day(&cs, 0.99, false).hit, 1);
    }

    #[test]
    fn model_touch_values() {
        // 목표가 1σ 거리면 2·(1-Φ(1)) ≈ 31.7%
        let p = model_touch(0.02, 1, (0.02f64).exp());
        assert!((p - 31.73).abs() < 0.05, "{p}");
        // 목표가 멀수록, 기간이 짧을수록 낮음
        assert!(model_touch(0.02, 1, 1.02) < model_touch(0.02, 1, 1.01));
        assert!(model_touch(0.02, 1, 1.02) < model_touch(0.02, 5, 1.02));
        assert_eq!(model_touch(0.0, 1, 1.01), 0.0);
        // 위아래 대칭
        assert!((model_touch(0.02, 1, 1.0 / 1.02) - model_touch(0.02, 1, 1.02)).abs() < 1e-9);
    }

    #[test]
    fn session_clock() {
        // 2026-12-17(목) 01:00 UTC = 10:00 KST: 국내 장중, 남은 330/390분
        let t = days_from_civil(2026, 12, 17) * 86_400 + 3600;
        assert!((session_left(true, t).unwrap() - 330.0 / 390.0).abs() < 1e-9);
        // 같은 날 07:00 UTC = 16:00 KST: 국내 장 끝
        assert_eq!(session_left(true, t + 6 * 3600), None);
        // 12월은 EST(-5h): 15:00 UTC = 10:00 ET, 미국 장중 남은 360/390분
        let us = days_from_civil(2026, 12, 17) * 86_400 + 15 * 3600;
        assert!((session_left(false, us).unwrap() - 360.0 / 390.0).abs() < 1e-9);
        // 7월은 EDT(-4h): 14:00 UTC = 10:00 ET
        let summer = days_from_civil(2026, 7, 15) * 86_400 + 14 * 3600;
        assert!((session_left(false, summer).unwrap() - 360.0 / 390.0).abs() < 1e-9);
        // 2026년 서머타임: 3월 8일 ~ 11월 1일
        assert_eq!(nth_sunday(2026, 3, 2), days_from_civil(2026, 3, 8));
        assert_eq!(nth_sunday(2026, 11, 1), days_from_civil(2026, 11, 1));
        // 토요일은 장 없음 (2026-12-19)
        assert_eq!(session_left(true, days_from_civil(2026, 12, 19) * 86_400 + 3600), None);
        // 13:36:00 UTC = 22:36:00 KST = 08:36:00 EST
        let t = days_from_civil(2026, 12, 17) * 86_400 + 13 * 3600 + 36 * 60;
        assert_eq!(market_hms(true, t), "22:36:00");
        assert_eq!(market_hms(false, t), "08:36:00");
        assert_eq!(year_of(days_from_civil(2026, 12, 31)), 2026);
        assert_eq!(year_of(days_from_civil(2027, 1, 1)), 2027);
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
