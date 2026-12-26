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

pub mod render;

pub use render::{bar, render, View};
pub use tossinvest_analytics::prob::{
    after_close, daily_sigma, default_fee, model_touch, multiple, norm_cdf, same_day, Count,
};

const DEFAULT_DAYS: usize = 750;
const MAX_DAYS: usize = 2000;
const DEFAULT_TARGETS: [f64; 8] = [0.5, 1.0, 1.5, 2.0, 2.5, 3.0, 4.0, 5.0];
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
}
