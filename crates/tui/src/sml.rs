//! 증권시장선(Security Market Line, CAPM) 옵션·계산·그래프 (`toss-ticker sml`과 `kiwoom-ticker sml` 공용)
//!
//! 종목마다 일봉으로 시장 대비 베타(β)를 구하고, 무위험수익률 rf와 시장수익률 Rm으로
//! SML  E(R) = rf + β·(Rm − rf)  을 그은 뒤, 같은 기간 종목의 실현수익률을 점으로 찍는다.
//! 선보다 위면 위험(β) 대비 초과 성과(젠센 알파 > 0), 아래면 미달.
//!
//! 시장 지수: 토스·키움 모두 KOSPI·S&P 500 지수와 종목을 같은 방식으로 주지 않아서, 지수를 따라가는
//! ETF 일봉을 시장 대용(proxy)으로 쓴다. 국내 KODEX 200(069500, KOSPI200 추종), 해외 SPY(S&P 500 추종).
//! 국내·해외 종목은 시장·무위험수익률·통화가 달라 SML을 따로 그린다.
//!
//! 실시간: 웹소켓 체결(trade)로 종목·시장 ETF의 오늘 가격을 마지막 종가에 반영해
//! 실현수익률·시장수익률·알파를 다시 그린다. β는 일봉 기준.

use std::{collections::HashMap, io::Write};

use anyhow::{anyhow, bail, Result};
use tossinvest_core::candle::Candle;
use tossinvest_core::symbol::is_kr;
use tossinvest_core::watchlist as watch;

use crate::quotes;
use crate::text::fit_screen;

pub mod keys;
pub mod render;
#[cfg(test)]
#[path = "../../../tests/support/sml_data.rs"]
mod testdata;

pub use keys::{apply_key, parse_keys, Key, TtyKeys};
use render::render_parts;
pub use tossinvest_analytics::sml::{
    align, annualize, apply_live, beta, build, build_at, point, returns, Group, Point, Sml, Spec, Window,
    MIN_ANNUALIZE_DAYS,
};

/// 분석 기간 한도 (거래일)
pub const MAX_DAYS: usize = 1000;
pub const MIN_DAYS: usize = 30;
pub const FRAME_MS: u64 = 250; // 체결이 몰려도 화면은 초당 4번까지만
const DEFAULT_EVERY_SECS: u64 = 300;
const MIN_EVERY_SECS: u64 = 30;

pub const DEFAULT_DAYS: usize = 250; // 약 1년
pub const DEFAULT_TRAIL: usize = 4; // 궤적 점 개수 (과거 위치)
pub const DEFAULT_TRAIL_STEP: usize = 20; // 궤적 간격(거래일, 약 한 달)
const MAX_TRAIL: usize = 12;
pub const DEFAULT_RF_KR: f64 = 3.6; // 국고채 3년 (2026-12-10 3.63%, 한국은행 ECOS)
pub const DEFAULT_RF_US: f64 = 4.3; // 미 국채 3개월 (2026-11-30 4.32%)
pub const DEFAULT_MARKET_KR: &str = "069500"; // KODEX 200
pub const DEFAULT_MARKET_US: &str = "SPY"; // SPDR S&P 500 ETF

/// 프로그램마다 다른 도움말 문구
pub struct Notes {
    /// `us` 설명 뒤에 붙일 줄 (줄바꿈으로 끝남, 없으면 "")
    pub us_note: &'static str,
    /// 일봉·시장·시세 상자의 출처
    pub source: &'static str,
}

/// 도움말. `cmd`는 "toss-ticker sml" 같은 명령 이름
pub fn usage(cmd: &str, notes: &Notes) -> String {
    let Notes { us_note, source } = notes;
    format!(
        "\
사용법: {cmd} [kr|us] [종목...] [옵션]

  증권시장선(SML, CAPM)을 그립니다.
    선:  E(R) = rf + β × (Rm − rf)
    점:  각 종목의 (베타, 같은 기간 실현수익률). 선보다 위면 알파 +, 아래면 알파 −
  종목을 생략하면 관심종목(toss-ticker watch)을 씁니다. 국내·해외가 섞이면 시장별로 따로 그립니다.
    kr   국내 SML만 (관심종목의 국내 종목). 종목 표 옆에 코스피·코스피200 지수·
         코스피200 선물·코스닥 지수 시세 상자를 붙입니다
    us   해외 SML만 (toss-ticker watch us 목록, 기본 미국 시가총액 상위 30). 종목 표 옆에 나스닥100 선물·
         나스닥 종합·S&P 500 지수 시세 상자를 붙입니다
{us_note}
  옵션:
    -n, --days N       분석 기간(거래일, 기본 250 ≈ 1년, 30~1000)
    --rf PCT           무위험수익률(연 %, 국내·해외 공통으로 지정)
    --rf-kr PCT        국내 무위험수익률 (기본 3.6 — 국고채 3년)
    --rf-us PCT        해외 무위험수익률 (기본 4.3 — 미 국채 3개월)
    --rm PCT           시장수익률(연 %)을 직접 지정 (기본: 같은 기간 시장 ETF 실현수익률)
    --market-kr CODE   국내 시장 대용 종목 (기본 069500 KODEX 200)
    --market-us CODE   해외 시장 대용 종목 (기본 SPY)
    -H, --height N     그래프 높이(줄) (기본: 터미널 높이에 맞춤)
    -t, --trail N      종목마다 과거 위치 N개를 흐린 화살표 궤적으로 표시 (기본 4, 0이면 끔, 최대 12)
    --trail-step D     궤적 간격(거래일, 기본 20 ≈ 한 달)
    --no-trail         궤적 끄기
    --once             한 번만 그리고 끝냄 (기본은 실시간 갱신)
    -e, --every S      실시간 모드에서 일봉 전체를 다시 받는 주기(초, 기본 300, 최소 30)

  실시간: 터미널에서 실행하면 웹소켓 체결을 받아 오늘 가격으로 각 종목과 시장의 마지막 종가를 고치고
          실현수익률·시장수익률(→ SML 기울기)·알파를 바로 다시 그립니다. β는 일봉 기준이라
          체결마다 크게 변하지 않습니다. 장이 닫혀 있으면 체결이 없어 마지막 종가 기준으로 보입니다.
          파이프로 출력하거나 --once면 한 번만 그림.

  궤적: 같은 길이(-n)의 분석 기간을 D거래일씩 과거로 옮겨 가며 β와 알파를 다시 계산하고,
        그 위치들을 흐린 점선으로 이어 지금 위치를 가리키는 화살표로 그립니다.
        점의 높이는 '지금 SML + 그때의 알파'라서, 선에서 멀어지는지 다가오는지(알파 변화)와
        좌우 이동(β 변화)이 보입니다. 실시간 모드에선 화살표 끝(지금 위치)이 체결마다 움직입니다.

  강조: 실시간 화면에서 종목 앞 기호(1~9, A~Z — 소문자로 눌러도 됨)를 누르면 그 종목의 궤적을 굵은 노란 실선으로,
        기호 둘레에 둥근 테두리(원)를 그립니다 (기호 글자 크기는 그대로). 같은 키를 다시 누르거나 Esc를 누르면 해제.
        국내·해외를 함께 그리면 두 시장에서 같은 기호의 종목이 함께 강조됩니다.

  계산:
    β = Cov(종목 일간수익률, 시장 일간수익률) / Var(시장 일간수익률)  (같은 날짜끼리 맞춤)
    수익률은 기간 수익률을 연율화: (끝/처음)^(252/거래일수) − 1  (수정주가, 배당 미포함)
    단, 60거래일 미만(상장 직후 등)은 연율화하지 않고 그 기간의 수익률·알파를 그대로 표시
{source}

  예: {cmd}
      {cmd} kr
      {cmd} us
      {cmd} 005930 000660 035420 -n 500
      {cmd} NVDA AAPL TSLA --rf-us 4.0"
    )
}

/// 옵션 해석에 필요한 프로그램별 값
pub struct Cmd {
    pub usage: String,
    /// 종목 인자 → 종목코드. 형식이 틀리면 None
    pub symbol: fn(&str) -> Option<String>,
}

// ───────────────────────── 옵션 ─────────────────────────

#[derive(Debug)]
pub struct Opts {
    pub list: Option<watch::Market>, // sml kr / sml us
    pub symbols: Vec<String>,
    pub days: usize,
    pub rf_kr: f64,
    pub rf_us: f64,
    pub rm: Option<f64>,
    pub market_kr: String,
    pub market_us: String,
    pub height: Option<usize>,
    pub once: bool,
    pub every: u64,
    pub trail: usize,
    pub trail_step: usize,
}

impl Opts {
    pub fn window(&self) -> Window {
        Window { days: self.days, trail: self.trail, trail_step: self.trail_step }
    }
}

fn pct(name: &str, s: &str) -> Result<f64> {
    let v: f64 = s.trim_end_matches('%').parse().map_err(|_| anyhow!("{name}는 연 % 숫자입니다 (예: 3.5): {s}"))?;
    if !v.is_finite() || v.abs() > 100.0 {
        bail!("{name} 값이 이상합니다: {s}");
    }
    Ok(v)
}

/// `sml` 뒤의 인자 해석. 도움말이면 Ok(None)
pub fn parse_args(args: &[String], cmd: &Cmd) -> Result<Option<Opts>> {
    let usage = &cmd.usage;
    let symbol = |s: &str| (cmd.symbol)(s).ok_or_else(|| anyhow!("종목코드 형식이 아닙니다: {s}\n\n{usage}"));
    let mut o = Opts {
        list: None,
        symbols: Vec::new(),
        days: DEFAULT_DAYS,
        rf_kr: DEFAULT_RF_KR,
        rf_us: DEFAULT_RF_US,
        rm: None,
        market_kr: DEFAULT_MARKET_KR.into(),
        market_us: DEFAULT_MARKET_US.into(),
        height: None,
        once: false,
        every: DEFAULT_EVERY_SECS,
        trail: DEFAULT_TRAIL,
        trail_step: DEFAULT_TRAIL_STEP,
    };
    let args = match args.first().map(|a| a.to_lowercase()).as_deref() {
        Some("kr") => {
            o.list = Some(watch::Market::Kr);
            &args[1..]
        }
        Some("us") => {
            o.list = Some(watch::Market::Us);
            &args[1..]
        }
        _ => args,
    };
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut value = |name: &str| it.next().cloned().ok_or_else(|| anyhow!("{name} 값이 필요합니다\n\n{usage}"));
        match a.as_str() {
            "-h" | "--help" => return Ok(None),
            "-n" | "--days" => {
                let n: usize = value(a)?.parse().map_err(|_| anyhow!("--days는 숫자"))?;
                o.days = n.clamp(MIN_DAYS, MAX_DAYS);
            }
            "--rf" => {
                let v = pct(a, &value(a)?)?;
                o.rf_kr = v;
                o.rf_us = v;
            }
            "--rf-kr" => o.rf_kr = pct(a, &value(a)?)?,
            "--rf-us" => o.rf_us = pct(a, &value(a)?)?,
            "--rm" => o.rm = Some(pct(a, &value(a)?)?),
            "--market-kr" => o.market_kr = symbol(&value(a)?)?,
            "--market-us" => o.market_us = symbol(&value(a)?)?,
            "-H" | "--height" => {
                let h: usize = value(a)?.parse().map_err(|_| anyhow!("--height는 숫자"))?;
                o.height = Some(h.clamp(8, 80));
            }
            "--once" => o.once = true,
            "--no-trail" => o.trail = 0,
            "-t" | "--trail" => {
                let n: usize = value(a)?.parse().map_err(|_| anyhow!("--trail은 숫자"))?;
                o.trail = n.min(MAX_TRAIL);
            }
            "--trail-step" => {
                let n: usize = value(a)?.parse().map_err(|_| anyhow!("--trail-step은 숫자(거래일)"))?;
                o.trail_step = n.clamp(1, 120);
            }
            "-e" | "--every" => {
                let v: u64 = value(a)?.parse().map_err(|_| anyhow!("--every는 숫자(초)"))?;
                o.every = v.max(MIN_EVERY_SECS);
            }
            s if s.starts_with('-') => bail!("알 수 없는 옵션: {s}\n\n{usage}"),
            s => {
                for c in watch::split_codes(s) {
                    let c = symbol(&c)?;
                    if !o.symbols.contains(&c) {
                        o.symbols.push(c);
                    }
                }
            }
        }
    }
    if !is_kr(&o.market_kr) {
        bail!("--market-kr는 국내 종목코드여야 합니다: {}", o.market_kr);
    }
    if is_kr(&o.market_us) {
        bail!("--market-us는 해외 티커여야 합니다: {}", o.market_us);
    }
    Ok(Some(o))
}

// ───────────────────────── 데이터 ─────────────────────────

/// 종목별 조회 결과를 그룹에 담는다. 실패한 종목은 이전 화면(`prev`)에 일봉이 있으면 그것을 그대로
/// 써서 가끔 나는 404 등으로 점이 사라졌다 나타나지 않게 한다. 이전 값을 쓴 종목 목록을 돌려준다.
pub fn collect_results(
    g: &mut Group,
    results: Vec<(String, Result<Vec<Candle>>)>,
    prev: Option<&Group>,
) -> Vec<String> {
    let mut stale = Vec::new();
    for (code, result) in results {
        match result {
            Ok(cs) => g.stocks.push((code, cs)),
            Err(e) => match prev.and_then(|p| p.stocks.iter().find(|(c, _)| *c == code)) {
                Some((_, cs)) => {
                    g.stocks.push((code.clone(), cs.clone()));
                    stale.push(code);
                }
                None => g.errors.push((code, format!("일봉 조회 실패: {e:#}"))),
            },
        }
    }
    stale
}

/// 표와 시세 상자 사이 칸 수: 표의 열 간격(숫자 열 사이 약 4칸)의 2배
const BOX_GAP: usize = 8;

/// 전체 화면 (그룹별 그래프 + 표). `board`가 있으면 그 시장(kr/us) 표 옆에 시세 상자
#[allow(clippy::too_many_arguments)] // 화면 하나를 그리는 데 필요한 값들이라 묶어도 읽기만 어려워짐
pub fn screen(
    groups: &[Group],
    names: &HashMap<String, String>,
    o: &Opts,
    color: bool,
    board: Option<(watch::Market, &quotes::Board)>,
    size: (usize, usize),
    top: usize,
    sel: Option<usize>,
) -> String {
    let (tw, th) = size;
    let n = groups.len().max(1);
    // 그룹 사이 빈 줄과 위쪽 상태줄(top)을 빼고 그룹마다 나눠 가짐
    let avail = th.saturating_sub(top + n - 1) / n;
    let mut out = String::new();
    for (i, g) in groups.iter().enumerate() {
        let s = build(g, names, o.rm);
        // 그래프 높이 외의 줄: 그래프 머리 3 + 축·라벨·β·범례·빈 줄 5 + 표 머리 1 + 종목·제외 종목
        let reserve = 9 + s.points.len() + s.skipped.len();
        let mut h = o.height.unwrap_or_else(|| avail.saturating_sub(reserve).clamp(8, 30));
        let w = tw.min(140);
        let bx =
            board.filter(|(m, _)| (*m == watch::Market::Kr) == is_kr(&g.mcode)).map(|(_, b)| quotes::render(b, color));
        let (mut graph, mut table) = render_parts(&s, w, h, color, sel);
        if let Some(bx) = bx {
            let pair = 1 + s.points.len() + s.skipped.len();
            let mut joined = quotes::beside(&table, pair, &bx, tw, BOX_GAP);
            // 상자 때문에 늘어난 줄만큼 그래프를 줄여 한 화면에 맞춤
            let extra = joined.lines().count().saturating_sub(table.lines().count());
            if extra > 0 && o.height.is_none() && h > 8 {
                h = h.saturating_sub(extra).max(8);
                (graph, table) = render_parts(&s, w, h, color, sel);
                joined = quotes::beside(&table, pair, &bx, tw, BOX_GAP);
            }
            table = joined;
        }
        out += &graph;
        out += &table;
        if i + 1 < groups.len() {
            out.push('\n');
        }
    }
    out
}

/// 종목을 국내·해외로 나눈다 (종목이 없는 시장은 뺌)
pub fn specs(o: &Opts, symbols: &[String]) -> Vec<Spec> {
    let pick = |kr: bool| symbols.iter().filter(|c| is_kr(c) == kr).cloned().collect::<Vec<_>>();
    [
        Spec { label: "국내", mcode: o.market_kr.clone(), rf_pct: o.rf_kr, stocks: pick(true) },
        Spec { label: "해외", mcode: o.market_us.clone(), rf_pct: o.rf_us, stocks: pick(false) },
    ]
    .into_iter()
    .filter(|s| !s.stocks.is_empty())
    .collect()
}

/// 한 프레임을 덮어써 그린다. 터미널보다 넓거나 긴 줄은 잘라 스크롤·자동 줄바꿈이 없게 한다.
/// 동기화 출력(?2026)을 지원하는 터미널은 한 프레임을 다 받은 뒤 한 번에 그림 (모르면 무시)
pub fn draw(scr: &str, size: (usize, usize)) {
    let body = fit_screen(scr, size.0, size.1);
    let mut out = std::io::stdout().lock();
    let _ = write!(out, "\x1b[?2026h\x1b[H{body}\x1b[J\x1b[?2026l");
    let _ = out.flush();
}

/// 그릴 종목: 인자로 준 종목, 없으면 목록(kr/us, 기본 관심종목). kr·us면 그 시장 종목만 남긴다
pub fn pick_symbols(o: &Opts, load: impl Fn(watch::Market) -> Vec<String>) -> Result<Vec<String>> {
    let mut symbols = o.symbols.clone();
    if symbols.is_empty() {
        symbols = load(o.list.unwrap_or_default());
    }
    match o.list {
        Some(watch::Market::Kr) => symbols.retain(|c| is_kr(c)),
        Some(watch::Market::Us) => symbols.retain(|c| !is_kr(c)),
        None => {}
    }
    if symbols.is_empty() {
        let which = match o.list {
            Some(watch::Market::Kr) => "국내 ",
            Some(watch::Market::Us) => "해외 ",
            None => "",
        };
        bail!("{which}종목이 없습니다. `sml 005930 000660`처럼 주거나 `toss-ticker watch add ...`로 관심종목을 추가하세요");
    }
    Ok(symbols)
}

// ───────────────────────── 테스트 ─────────────────────────

#[cfg(test)]
mod tests {
    use super::render::{arrow, line_cells};
    use super::testdata::{cs, levered, market_path};
    use super::*;

    fn args(s: &str) -> Result<Opts> {
        let cmd = Cmd { usage: "도움말".into(), symbol: |s| Some(tossinvest_core::symbol::normalize_code(s)) };
        let o = parse_args(&s.split_whitespace().map(String::from).collect::<Vec<_>>(), &cmd)?;
        o.ok_or_else(|| anyhow!("도움말"))
    }

    #[test]
    fn parses_options() {
        let o = args("005930 aapl,nvda --rf 3 -n 500 --rm 8%").unwrap();
        assert_eq!(o.symbols, vec!["005930", "AAPL", "NVDA"]);
        assert_eq!((o.rf_kr, o.rf_us, o.days, o.rm), (3.0, 3.0, 500, Some(8.0)));
        let o = args("--rf-us 4 -n 5 --once -e 1").unwrap();
        assert_eq!((o.rf_kr, o.rf_us, o.days, o.once, o.every), (DEFAULT_RF_KR, 4.0, MIN_DAYS, true, MIN_EVERY_SECS));
        assert!(args("--rf abc").is_err());
        assert!(args("--market-kr SPY").is_err());
        assert!(args("--market-us 069500").is_err());
        assert!(args("--bogus").is_err());
    }

    #[test]
    fn live_screen_fits_terminal_height() {
        // 그래프 높이를 줄여 상태줄 + 두 시장 화면이 터미널 높이 안에 들어가야 함 (넘치면 매 프레임 스크롤 → 깜박임)
        let m = market_path(60);
        let g = |label, mcode: &str, n: usize| Group {
            label,
            mcode: mcode.into(),
            rf: 0.04,
            market: cs(&m, 0),
            stocks: (0..n).map(|i| (format!("S{i}"), cs(&levered(&m, 0.5 + i as f64 * 0.2), 0))).collect(),
            errors: vec![],
            window: Window { days: 59, trail: 0, trail_step: 20 },
        };
        let groups = vec![g("국내", "KOSPI", 4), g("해외", "SPY", 3)];
        let o = args("").unwrap();
        for (rows, top) in [(50, 1), (60, 2), (51, 2)] {
            let out = screen(&groups, &HashMap::new(), &o, false, None, (120, rows), top, None);
            assert!(out.lines().count() + top <= rows, "{} + {top} > {rows}", out.lines().count());
            assert!(out.lines().count() + top + 2 >= rows, "남는 줄이 너무 많음: {}", out.lines().count());
        }
    }

    #[test]
    fn failed_symbol_keeps_previous_candles_in_order() {
        let m = market_path(30);
        let empty = |stocks| Group {
            label: "해외",
            mcode: "SPY".into(),
            rf: 0.04,
            market: cs(&m, 0),
            stocks,
            errors: vec![],
            window: Window { days: 29, trail: 0, trail_step: 20 },
        };
        let prev = empty(vec![("AAPL".into(), cs(&m, 0)), ("ANT".into(), cs(&m[20..], 20))]);
        let not_found =
            || -> anyhow::Error { tossinvest_core::http::ApiError::toss(404, "/api/v1/candles", "{}").into() };
        let results = vec![
            ("AAPL".to_string(), Ok(cs(&m, 0))),
            ("ANT".to_string(), Err(not_found())),
            ("NVDA".to_string(), Err(not_found())),
        ];
        let mut g = empty(vec![]);
        let stale = collect_results(&mut g, results, Some(&prev));
        assert_eq!(stale, vec!["ANT"]);
        let codes: Vec<&str> = g.stocks.iter().map(|(c, _)| c.as_str()).collect();
        assert_eq!(codes, vec!["AAPL", "ANT"]);
        assert_eq!(g.stocks[1].1, prev.stocks[1].1);
        // 이전 값도 없으면 그 종목만 실패로 표시
        assert_eq!(g.errors.len(), 1);
        assert_eq!(g.errors[0].0, "NVDA");
        assert!(g.errors[0].1.contains("404"));
    }

    #[test]
    fn kr_us_list_argument() {
        let lists = |m: watch::Market| match m {
            watch::Market::Kr => vec!["005930".to_string(), "AAPL".into(), "000660".into()],
            watch::Market::Us => vec!["NVDA".to_string(), "AAPL".into()],
        };
        let o = args("kr --once").unwrap();
        assert_eq!(o.list, Some(watch::Market::Kr));
        assert_eq!(pick_symbols(&o, lists).unwrap(), vec!["005930", "000660"]);
        let o = args("US").unwrap();
        assert_eq!(pick_symbols(&o, lists).unwrap(), vec!["NVDA", "AAPL"]);
        // 목록 이름 없이: 관심종목 그대로 (국내·해외 섞임)
        let o = args("").unwrap();
        assert_eq!((o.list, pick_symbols(&o, lists).unwrap().len()), (None, 3));
        // kr + 종목 지정: 국내만
        let o = args("kr 035420 NVDA").unwrap();
        assert_eq!(pick_symbols(&o, lists).unwrap(), vec!["035420"]);
        assert!(pick_symbols(&args("kr NVDA").unwrap(), lists).is_err());
    }

    #[test]
    fn trail_options() {
        let o = args("NVDA -t 6 --trail-step 10").unwrap();
        assert_eq!(o.window(), Window { days: DEFAULT_DAYS, trail: 6, trail_step: 10 });
        let o = args("NVDA --no-trail").unwrap();
        assert_eq!(o.window().trail, 0);
        assert_eq!(args("NVDA -t 99").unwrap().trail, MAX_TRAIL);
        assert_eq!(line_cells((0, 0), (3, 2)).last(), Some(&(3, 2)));
        assert_eq!(arrow(1, -1), '↗');
    }
}
