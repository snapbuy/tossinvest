//! `toss-ticker prob`: 지금 현재가에 사면 짧은 기간(기본 1거래일) 안에 비용을 빼고 +N% 수익이 날 확률
//!
//! 일봉(수정주가)의 시가·고가·종가로 목표 수익률마다 과거 비율을 센다.
//! - 다음 거래일 안에 닿음: 어느 날 종가에 샀다면 이후 h거래일 동안 고가가 목표 매도가 이상이었던 비율
//!   (지정가 매도를 걸어 두면 체결됐을 비율. 갭 상승으로 시가가 넘어도 체결로 셈)
//! - 종가 기준: h거래일 뒤 종가가 목표 매도가 이상이었던 비율 (마감까지 들고 갔을 때)
//! - 당일: 그날 시가에 샀다면 그날 장중 고가가 목표에 닿은 비율 (밤사이 갭 없이 장중만)
//! - 정규모형: 로그가격이 추세 0인 브라운 운동이라고 볼 때 h일 안에 목표에 닿을 확률 (반사 원리: 2·(1-Φ(b/σ√h)))
//!
//! 목표 매도가 = 매수가 × (1 + 왕복 비용) × (1 + 목표 수익률). 과거 분포가 이어진다는 가정의 참고치이지 예측이 아니다.

use std::{io::IsTerminal, time::Duration};

use anyhow::{anyhow, bail, Result};
use toss_ticker::{candles::Candle, is_kr, normalize_code, with_commas, TokenCache};

use crate::{histo::norm_cdf, watch};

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

pub const USAGE: &str = "\
사용법: toss-ticker prob <종목...> [옵션]

  종목      국내 6자리 코드(005930) 또는 해외 티커(NVDA). 여러 개면 차례로 계산

  옵션:
    -t, --target LIST  비용을 뺀 목표 수익률(%), 쉼표로 여러 개 (기본 0.5,1,1.5,2,2.5,3,4,5)
    -d, --hold N       몇 거래일 안에 (기본 1 = 다음 거래일 장 마감까지)
    -n, --days N       과거 몇 거래일의 일봉으로 계산할지 (기본 750 ≈ 3년, 최대 2000)
    -f, --fee PCT      왕복 매매비용(%) (기본 국내 0.23 = 거래세 0.20 + 수수료, 해외 0.2). 0이면 비용 없이

  지금 현재가에 사서 목표 매도가(현재가 × (1+비용) × (1+목표))에 지정가 매도를 걸었을 때:
    닿음       과거 어느 날 종가에 샀다면 이후 N거래일 안에 고가가 목표 매도가에 닿은 비율
               (전체 기간 / 최근 60거래일)
    종가       N거래일 뒤 종가가 목표 매도가 이상이었던 비율 (마감까지 들고 갔을 때)
    당일       그날 시가에 샀다면 그날 장중에 닿은 비율 (밤사이 갭 없이 장중만)
    정규모형   추세 0, 일간 변동성 σ의 랜덤워크가 N일 안에 닿을 확률
  표 오른쪽 막대는 '닿음 전체' 확률(█, 한 칸 = 100/30%)이고 │ 는 정규모형 확률 위치입니다.
  고가에 '닿음'은 그 가격에 체결될 수 있었다는 뜻이고, 정확히 고가에 건 지정가는 안 채워질 수도 있습니다.
  과거 분포가 앞으로도 같다는 가정의 참고치입니다.

  예: toss-ticker prob 005930
      toss-ticker prob NVDA -t 1,2,3 -d 5
      toss-ticker prob 005930 000660 --fee 0";

// ───────────────────────── 옵션 ─────────────────────────

#[derive(Debug, PartialEq)]
pub struct Opts {
    pub symbols: Vec<String>,
    pub days: usize,
    pub hold: usize,
    pub targets: Vec<f64>,
    pub fee: Option<f64>,
}

fn pct_arg(s: &str, name: &str) -> Result<f64> {
    let x: f64 = s.trim().trim_end_matches('%').parse().map_err(|_| anyhow!("{name}는 숫자(%): {s}"))?;
    if !(x.is_finite() && (0.0..50.0).contains(&x)) {
        bail!("{name}는 0 이상 50 미만(%): {s}");
    }
    Ok(x)
}

pub fn parse_args(args: &[String]) -> Result<Opts> {
    let mut o = Opts { symbols: Vec::new(), days: DEFAULT_DAYS, hold: 1, targets: DEFAULT_TARGETS.to_vec(), fee: None };
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut value = |name: &str| it.next().cloned().ok_or_else(|| anyhow!("{name} 값이 필요합니다\n\n{USAGE}"));
        match a.as_str() {
            "-h" | "--help" => {
                println!("{USAGE}");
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
            "-t" | "--target" => {
                let s = value(a)?;
                let mut ts = Vec::new();
                for p in s.split(',').filter(|p| !p.trim().is_empty()) {
                    let t = pct_arg(p, "--target")?;
                    if t <= 0.0 {
                        bail!("--target은 0보다 커야 합니다: {s}");
                    }
                    if !ts.contains(&t) {
                        ts.push(t);
                    }
                }
                if ts.is_empty() {
                    bail!("--target 값이 비었습니다");
                }
                ts.sort_by(f64::total_cmp);
                o.targets = ts;
            }
            "-f" | "--fee" => o.fee = Some(pct_arg(&value(a)?, "--fee")?),
            s if s.starts_with('-') => bail!("알 수 없는 옵션: {s}\n\n{USAGE}"),
            s => {
                for c in watch::split_codes(s) {
                    let c = normalize_code(&c);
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

/// 목표 매도가 배수: (1+비용)(1+목표)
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
        (self.n >= MIN_WINDOWS).then(|| self.hit as f64 / self.n as f64 * 100.0)
    }
}

/// 종가에 사서 h거래일 안에 고가가 m배에 닿은 횟수, h거래일 뒤 종가가 m배 이상인 횟수.
/// 매수일이 `from` 이후인 것만 (최근 구간용)
pub fn after_close(cs: &[Candle], h: usize, m: f64, from: usize) -> (Count, Count) {
    let (mut touch, mut close) = (Count::default(), Count::default());
    for i in from..cs.len().saturating_sub(h) {
        let base = cs[i].c;
        if base <= 0.0 {
            continue;
        }
        let goal = base * m;
        let high = cs[i + 1..=i + h].iter().map(|c| c.h).fold(f64::MIN, f64::max);
        touch.n += 1;
        close.n += 1;
        touch.hit += (high >= goal) as usize;
        close.hit += (cs[i + h].c >= goal) as usize;
    }
    (touch, close)
}

/// 시가에 사서 그날 장중 고가가 m배에 닿은 횟수
pub fn same_day(cs: &[Candle], m: f64) -> Count {
    let mut k = Count::default();
    for c in cs.iter().filter(|c| c.o > 0.0) {
        k.n += 1;
        k.hit += (c.h >= c.o * m) as usize;
    }
    k
}

/// 추세 0 랜덤워크가 h일 안에 로그거리 ln(m)에 닿을 확률(%) (반사 원리)
pub fn model_touch(sigma: f64, h: usize, m: f64) -> f64 {
    let b = m.ln();
    if sigma <= 0.0 {
        return if b <= 0.0 { 100.0 } else { 0.0 };
    }
    (2.0 * (1.0 - norm_cdf(b / (sigma * (h as f64).sqrt())))).min(1.0) * 100.0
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
pub fn bar(p: f64, model: f64, color: bool) -> String {
    const BLOCKS: [char; 9] = [' ', '▏', '▎', '▍', '▌', '▋', '▊', '▉', '█'];
    let (red, dim, rst) = if color { ("\x1b[31m", "\x1b[2m", "\x1b[0m") } else { ("", "", "") };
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
}

/// cs: 오래된 봉이 먼저인 일봉. 마지막 봉의 종가를 현재가로 본다
pub fn render(title: &str, cs: &[Candle], targets: &[f64], hold: usize, fee: f64, v: &View) -> String {
    let (dim, bold, rst) = if v.color { ("\x1b[2m", "\x1b[1m", "\x1b[0m") } else { ("", "", "") };
    let mut out = format!("{bold}{title}{rst}\n");
    let Some(sigma) = daily_sigma(cs).filter(|_| cs.len() > hold + MIN_WINDOWS) else {
        out += "확률을 계산할 일봉이 부족합니다 (상장 직후이거나 거래가 없음)\n";
        return out;
    };
    let day = |c: &Candle| c.ts.get(..10).unwrap_or(&c.ts).to_string();
    let last = cs.last().expect("위에서 길이 확인");
    let price = last.c;
    let within = if hold == 1 { "다음 거래일 안에".to_string() } else { format!("{hold}거래일 안에") };
    out += &format!(
        "현재가 {}  왕복 비용 {fee}%  ·  {} ~ {} 일봉 {}개, 일간 변동성 {:.2}%\n\n",
        price_text(price, v.krw),
        day(&cs[0]),
        day(last),
        cs.len(),
        sigma * 100.0
    );

    let recent_from = cs.len().saturating_sub(RECENT + hold);
    let heads = [
        ("목표(비용 뺀)", 14),
        ("매도 지정가", 13),
        ("닿음 전체", 11),
        (&*format!("최근{RECENT}일"), 10),
        ("종가", 9),
        ("당일", 9),
        ("정규모형", 10),
        ("", 2),
    ];
    let mut head = String::new();
    for (i, (name, w)) in heads.iter().enumerate() {
        head += &if i == 0 { pad(name, *w) } else { lpad(name, *w) };
    }
    out += &format!("{dim}{}{rst}\n", head.trim_end());
    for &t in targets {
        let m = multiple(t, fee);
        let (touch, close) = after_close(cs, hold, m, 0);
        let (touch_recent, _) = after_close(cs, hold, m, recent_from);
        let mut line = pad(&format!("+{t}%"), heads[0].1);
        line += &lpad(&price_text(price * m, v.krw), heads[1].1);
        line += &format!("{bold}{}{rst}", lpad(&pct_text(touch.pct()), heads[2].1));
        line += &format!("{bold}{}{rst}", lpad(&pct_text(touch_recent.pct()), heads[3].1));
        line += &lpad(&pct_text(close.pct()), heads[4].1);
        line += &lpad(&pct_text(if hold == 1 { same_day(cs, m).pct() } else { None }), heads[5].1);
        let model = model_touch(sigma, hold, m);
        line += &format!("{dim}{}{rst}", lpad(&format!("{model:.1}%"), heads[6].1));
        line += "  ";
        line += &bar(touch.pct().unwrap_or(0.0), model, v.color);
        out += &line;
        out.push('\n');
    }
    out += &format!(
        "{dim}닿음: 과거 어느 날 종가에 샀다면 {within} 고가가 매도 지정가에 닿은 비율 (전체 / 최근 {RECENT}거래일)\n\
         종가: {within} 마감 종가가 매도 지정가 이상 · 당일: 시가에 사서 그날 장중에 닿음 (1거래일일 때만)\n\
         막대: 닿음 전체 확률 (끝 ┆ = 100%), │ = 정규모형 확률 · 정규모형: 추세 0 랜덤워크 가정 · 과거 분포가 이어진다는 가정의 참고치입니다{rst}\n"
    );
    out
}

// ───────────────────────── 실행 ─────────────────────────

async fn fetch_name(http: &reqwest::Client, auth: &mut TokenCache, symbol: &str) -> Option<String> {
    let list = toss_ticker::api_get(http, auth, "/api/v1/stocks", &[("symbols", symbol)]).await.ok()?;
    list.as_array()?
        .iter()
        .find(|s| s["symbol"].as_str() == Some(symbol))
        .and_then(|s| s["name"].as_str())
        .map(String::from)
}

pub async fn run(o: Opts, mut auth: TokenCache) -> Result<()> {
    let http = reqwest::Client::builder().timeout(Duration::from_secs(10)).build()?;
    let color = std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none();
    for (i, sym) in o.symbols.iter().enumerate() {
        let krw = is_kr(sym);
        let fee = o.fee.unwrap_or(if krw { FEE_KR } else { FEE_US });
        let name = fetch_name(&http, &mut auth, sym).await;
        let cs = toss_ticker::candles::fetch_daily(&http, &mut auth, sym, o.days)
            .await
            .map_err(|e| anyhow!("{sym} 일봉 조회 실패: {e}"))?;
        let within = if o.hold == 1 { "1거래일".to_string() } else { format!("{}거래일", o.hold) };
        let title = format!(
            "{}{sym} · 지금 사면 {within} 안에 수익 낼 확률",
            name.map(|n| format!("{n} ")).unwrap_or_default()
        );
        if i > 0 {
            println!();
        }
        print!("{}", render(&title, &cs, &o.targets, o.hold, fee, &View { krw, color }));
    }
    Ok(())
}

// ───────────────────────── 테스트 ─────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    fn args(s: &str) -> Vec<String> {
        s.split_whitespace().map(String::from).collect()
    }

    fn c(o: f64, h: f64, cl: f64) -> Candle {
        Candle { ts: "2026-12-17T00:00:00+09:00".into(), o, h, l: o.min(cl), c: cl, v: 0.0 }
    }

    #[test]
    fn parse_options() {
        let o = parse_args(&args("005930 nvda -t 2,1%,2 -d 3 -n 1500 --fee 0.3%")).unwrap();
        assert_eq!(o.symbols, vec!["005930", "NVDA"]);
        assert_eq!(o.targets, vec![1.0, 2.0]);
        assert_eq!((o.hold, o.days, o.fee), (3, 1500, Some(0.3)));
        let o = parse_args(&args("005930")).unwrap();
        assert_eq!((o.hold, o.days, o.targets.clone(), o.fee), (1, 750, DEFAULT_TARGETS.to_vec(), None));
        assert!(parse_args(&args("-t 1")).is_err(), "종목 없으면 에러");
        assert!(parse_args(&args("005930 -t 0")).is_err());
        assert!(parse_args(&args("005930 -t x")).is_err());
        assert!(parse_args(&args("005930 -d 0")).is_err());
        assert!(parse_args(&args("005930 -f -1")).is_err());
        assert!(parse_args(&args("005930 -n 10")).is_err());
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
        let (t, cl) = after_close(&cs, 1, 1.01, 0);
        assert_eq!((t.hit, t.n), (2, 3));
        assert_eq!((cl.hit, cl.n), (1, 3));
        let (t, _) = after_close(&cs, 2, 1.01, 0);
        assert_eq!((t.hit, t.n), (2, 2));
        let (t, _) = after_close(&cs, 1, 1.01, 2);
        assert_eq!((t.hit, t.n), (1, 1));
        // 당일: 시가 대비 고가 +1% 이상은 1번째(+1.5%)와 3번째(+3.03%)
        let k = same_day(&cs, 1.01);
        assert_eq!((k.hit, k.n), (2, 4));
        assert_eq!(k.pct(), None, "표본이 적으면 표시 안 함");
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
    }

    #[test]
    fn bars() {
        let b = bar(50.0, 80.0, false);
        assert_eq!(b.chars().filter(|&c| c == '█').count(), 15);
        assert_eq!(b.chars().position(|c| c == '│'), Some(24));
        assert!(b.ends_with('┆'));
        assert_eq!(bar(100.0, 100.0, false).chars().filter(|&c| c == '█').count(), BAR_W);
        assert_eq!(bar(0.0, 0.0, false).chars().next(), Some('│'));
    }

    #[test]
    fn render_plain() {
        let cs: Vec<Candle> = (0..300)
            .map(|i| {
                let base = 1000.0 + ((i * 37 % 23) as f64 - 11.0) * 5.0 + i as f64;
                c(base, base * 1.015, base)
            })
            .collect();
        let out = render("테스트", &cs, &[1.0, 2.0], 1, 0.23, &View { krw: true, color: false });
        assert!(!out.contains('\x1b'));
        assert!(out.contains("현재가 1,244"), "{out}");
        assert!(out.contains("+1%") && out.contains("+2%"), "{out}");
        // 매도 지정가 = 1244 × 1.0023 × 1.01 ≈ 1,259
        assert!(out.contains("1,259"), "{out}");
        assert!(out.contains("│") && out.contains("┆"), "{out}");
        assert!(render("x", &cs[..5], &[1.0], 1, 0.0, &View { krw: false, color: false }).contains("부족"));
    }
}
