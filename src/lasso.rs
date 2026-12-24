//! `toss-ticker lasso <종목> [후보...]`: 라쏘 회귀로 한 종목의 하루 등락을 함께 설명하는 종목 몇 개를 골라 표로 출력
//!
//! 같은 날의 일간 수익률(`cov`·`frontier`와 같은 공통 거래일)로 대상 종목을 후보 종목들에 회귀한다.
//! 라쏘는 계수 크기의 합에 벌점을 주므로 서로 겹치는 후보의 계수가 정확히 0이 되고 필요한 종목만 남는다.
//! 시장 ETF에는 대상 종목 자신이 들어 있어, 후보에 넣으면 ETF와 그것을 되돌리는 음수 계수들만 남는다. 그래서 직접 적었을 때만
//! 후보로 쓰고 평소에는 설명력을 견주는 데만 쓴다.
//! 벌점 크기는 기간을 다섯 토막으로 나눈 교차검증으로 정한다. 오차가 가장 작은 벌점은 후보를 거의 다 남기기도 해서, 그 오차와
//! 표준오차 안에서 비슷한 벌점 중 가장 큰 것(1-SE 규칙)을 쓴다. 하루 급등락 때문에 표준오차가 커져 아무 종목도 남지 않으면
//! 토막마다의 오차 '차이'로 잰 표준오차로 다시 고른다. 라쏘 계수는 0 쪽으로 줄어 있으므로 고른 종목만으로 일반
//! 회귀(최소제곱)를 다시 해서 계수를 구한다.

use std::{collections::HashMap, io::IsTerminal, time::Duration};

use anyhow::{anyhow, bail, Context, Result};
use toss_ticker::candles::{fetch_daily_many, Candle};
use toss_ticker::sml::render::{padl, padr};
use toss_ticker::sml::{beta, DEFAULT_MARKET_KR, DEFAULT_MARKET_US};
use toss_ticker::watchlist::Market;
use toss_ticker::{is_kr, normalize_code, TokenCache};

use crate::covcorl::{as_days, clip, common_returns, drop_short, Returns, Stock, FETCH_CONCURRENCY};
use crate::{frontier, marketcap, watch};

const DEFAULT_DAYS: usize = 250;
const MIN_DAYS: usize = 60;
const MAX_DAYS: usize = 1000;
const DEFAULT_TOP: usize = 30;
const TRADING_DAYS: f64 = 252.0;

pub const USAGE: &str = "\
사용법: toss-ticker lasso [기간] <종목>                     같은 시장 시가총액 상위 30종목 중에서 고르기
        toss-ticker lasso [기간] <종목> <후보1> [후보2...]   적은 후보 중에서 고르기
        toss-ticker lasso [--kr|--us] [기간] <종목> --top N  시가총액 상위 N종목 중에서 고르기

  라쏘 회귀로 그 종목의 하루 등락을 가장 잘 설명하는 종목 몇 개를 골라냅니다. 맨 앞에 적은 종목이 분석 대상입니다.
  보통 3~5종목이 남습니다. corl은 서로 겹치는 관계까지 모두 보여 주지만, lasso는 겹치는 종목을
  빼 줍니다.
  시장 ETF(국내 KODEX 200, 해외 SPY)는 대상 종목이 그 안에 들어 있어 후보에서 빼고 설명력 비교에만 씁니다.
  ETF 코드를 직접 적으면 후보에 넣습니다 (예: lasso 005930 069500 --top 30).

  옵션:
    기간, -n N   최근 N거래일 (60~1000, 기본 250)
    --top N      시가총액 상위 N종목 (2~100, 네이버 증권 순위). --kr 국내, --us 미국 (기본: 대상 종목의 시장)
                 종목을 함께 적으면 그 종목도 후보에 더합니다

  표:
    계수      다른 종목이 그대로일 때, 이 종목이 1% 오른 날 대상 종목이 평균 몇 % 움직였는지
    ±오차     계수의 표준오차. 종목을 고르는 과정의 불확실성은 빠져 있어 실제 오차는 이보다 큽니다
    영향력    종목마다 다른 변동성을 맞춘 계수 (계수 × 이 종목의 σ ÷ 대상 종목의 σ). 큰 순서로 보여 줍니다
    상관계수  corl과 같은 값 (다른 종목의 영향을 빼지 않은 단순 관계)
    설명력    앞 75% 기간만으로 종목 고르기부터 다시 한 식으로 나머지 최근 25%의 등락을 맞혀 본 R².
              1이면 완벽, 0 이하면 쓸모없음. 위의 계수는 전체 기간으로 계산하므로 고른 종목이 다를 수 있습니다

  같은 날의 움직임을 설명하는 값이며 다음 날 등락을 예측하지 않습니다. 원인을 뜻하지도 않습니다.
  비슷한 종목이 여럿이면 그중 하나만 남을 수 있고, 기간을 바꾸면 고른 종목이 달라질 수 있습니다.

  예: toss-ticker lasso 005930
      toss-ticker lasso 120 NVDA
      toss-ticker lasso NVDA AMD AVGO MU MSFT
      toss-ticker lasso 000660 --top 50";

// ───────────────────────── 옵션 ─────────────────────────

/// 첫 인자가 lasso 명령인지
pub fn is_cmd(cmd: &str) -> bool {
    matches!(cmd, "lasso" | "--lasso")
}

#[derive(Debug, PartialEq)]
pub struct Opts {
    pub target: String,
    /// 직접 적은 후보
    pub symbols: Vec<String>,
    /// 후보에 더할 시가총액 상위 종목
    pub top: Option<(Market, usize)>,
    pub days: usize,
}

/// args[0]은 "lasso". 도움말이면 Ok(None)
pub fn parse_args(args: &[String]) -> Result<Option<Opts>> {
    let mut symbols: Vec<String> = Vec::new();
    let mut days: Option<usize> = None;
    let mut top: Option<usize> = None;
    let mut market: Option<Market> = None;
    let mut set_days = |s: &str| -> Result<()> {
        let n = as_days(s).filter(|n| (MIN_DAYS..=MAX_DAYS).contains(n));
        let n = n.ok_or_else(|| anyhow!("기간은 {MIN_DAYS}~{MAX_DAYS}거래일입니다: {s}\n\n{USAGE}"))?;
        if days.replace(n).is_some_and(|old| old != n) {
            bail!("기간은 하나만 적어 주세요: {s}\n\n{USAGE}");
        }
        Ok(())
    };
    let mut it = args.iter().skip(1);
    while let Some(a) = it.next() {
        match a.as_str() {
            "-h" | "--help" => return Ok(None),
            "-n" | "--days" => set_days(it.next().ok_or_else(|| anyhow!("{a} 값이 필요합니다\n\n{USAGE}"))?)?,
            "--top" => {
                let v = it.next().ok_or_else(|| anyhow!("--top 값이 필요합니다\n\n{USAGE}"))?;
                let n = v.trim_end_matches('개').parse().ok().filter(|n| (2..=marketcap::MAX_TOP).contains(n));
                top = Some(n.ok_or_else(|| anyhow!("--top은 2~{}종목입니다: {v}\n\n{USAGE}", marketcap::MAX_TOP))?);
            }
            "--kr" | "--us" => {
                let m = if a == "--us" { Market::Us } else { Market::Kr };
                if market.replace(m).is_some_and(|old| old != m) {
                    bail!("--kr과 --us 중 하나만 고를 수 있습니다\n\n{USAGE}");
                }
            }
            s if s.starts_with('-') => bail!("알 수 없는 옵션: {s}\n\n{USAGE}"),
            s => {
                for c in watch::split_codes(s) {
                    if as_days(&c).is_some() {
                        set_days(&c)?;
                        continue;
                    }
                    let c = normalize_code(&c);
                    if !watch::valid_code(&c) {
                        bail!("알 수 없는 종목코드: {c}\n\n{USAGE}");
                    }
                    if !symbols.contains(&c) {
                        symbols.push(c);
                    }
                }
            }
        }
    }
    if symbols.is_empty() {
        bail!("분석할 종목이 필요합니다\n\n{USAGE}");
    }
    let target = symbols.remove(0);
    // 후보를 직접 적지 않았거나 --top·--kr·--us를 적었으면 시가총액 상위 종목을 후보로 쓴다
    let use_top = symbols.is_empty() || top.is_some() || market.is_some();
    let home = if is_kr(&target) { Market::Kr } else { Market::Us };
    let top = use_top.then(|| (market.unwrap_or(home), top.unwrap_or(DEFAULT_TOP)));
    Ok(Some(Opts { target, symbols, top, days: days.unwrap_or(DEFAULT_DAYS) }))
}

// ───────────────────────── 계산 ─────────────────────────

const FOLDS: usize = 5;
/// 벌점 후보 수와 가장 큰 벌점 대비 가장 작은 벌점의 비율
const ALPHAS: usize = 100;
const ALPHA_MIN: f64 = 1e-3;
/// 벌점 하나에 쓰는 좌표 하강 반복 한도와, 다 풀렸다고 보는 계수 변화 (변동성을 맞춘 계수, %p)
const SWEEPS: usize = 20_000;
const TOL: f64 = 1e-6;
/// 고른 종목끼리 이보다 비슷하게 움직이면(상관계수) 계수가 불안정하다고 알린다
const ALIKE: f64 = 0.8;
/// 다른 고른 종목들로 거의 설명되는 종목의 기준 (분산팽창계수 VIF)
const MAX_VIF: f64 = 5.0;

fn mean(v: &[f64]) -> f64 {
    v.iter().sum::<f64>() / v.len() as f64
}

fn dot(a: &[f64], b: &[f64]) -> f64 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

/// 표준편차 (n으로 나눔)
fn std(v: &[f64]) -> f64 {
    let m = mean(v);
    (v.iter().map(|x| (x - m).powi(2)).sum::<f64>() / v.len() as f64).sqrt()
}

/// 회귀식 y = a + Σ bᵢ·xᵢ
#[derive(Clone, Debug)]
struct Model {
    a: f64,
    b: Vec<f64>,
}

impl Model {
    fn predict(&self, xs: &[Vec<f64>], t: usize) -> f64 {
        self.a + self.b.iter().zip(xs).filter(|(b, _)| **b != 0.0).map(|(b, x)| b * x[t]).sum::<f64>()
    }
}

/// 평균을 뺀 자료의 (XᵀX/n, Xᵀy/n)과 평균들. `rows`에 있는 날만 쓴다
struct Moments {
    gram: Vec<Vec<f64>>,
    xy: Vec<f64>,
    mx: Vec<f64>,
    my: f64,
}

impl Moments {
    fn new(xs: &[Vec<f64>], y: &[f64], rows: &[usize]) -> Moments {
        let center = |v: &[f64]| {
            let v: Vec<f64> = rows.iter().map(|&t| v[t]).collect();
            let m = mean(&v);
            (v.into_iter().map(|x| x - m).collect::<Vec<f64>>(), m)
        };
        let n = rows.len() as f64;
        let (cx, mx): (Vec<_>, Vec<_>) = xs.iter().map(|x| center(x)).unzip();
        let (cy, my) = center(y);
        let gram = cx.iter().map(|a| cx.iter().map(|b| dot(a, b) / n).collect()).collect();
        Moments { gram, xy: cx.iter().map(|a| dot(a, &cy) / n).collect(), mx, my }
    }

    /// 계수가 모두 0이 되는 가장 작은 벌점
    fn alpha_max(&self) -> f64 {
        self.xy.iter().fold(0.0, |m, v| m.max(v.abs()))
    }

    /// 벌점(큰 순서)마다 ½·평균제곱오차 + α·Σ|b| 를 최소로 하는 식을 좌표 하강법으로 구한다.
    /// 반복 한도 안에 다 풀지 못한 벌점의 수를 함께 돌려준다
    ///
    /// 거의 똑같이 움직이는 후보(같은 지수를 따르는 ETF 등)가 있으면 수천 번 되풀이해야 하므로, 계수가 0이 아닌 후보만
    /// 먼저 풀고 나머지는 다 풀린 뒤에 한 번씩 확인한다.
    fn path(&self, alphas: &[f64]) -> (Vec<Model>, usize) {
        let p = self.xy.len();
        let mut b = vec![0.0; p];
        // 기울기 Xᵀ(y − Xb)/n. 계수가 바뀔 때마다 함께 고친다
        let mut g = self.xy.clone();
        let mut out = Vec::with_capacity(alphas.len());
        let mut unsolved = 0;
        for &alpha in alphas {
            let mut active_only = false;
            let mut solved = false;
            for _ in 0..SWEEPS {
                let mut moved = 0.0_f64;
                for j in 0..p {
                    let q = self.gram[j][j];
                    // 이 기간에 가격이 변하지 않은 종목은 뺀다
                    if q <= 1e-12 || (active_only && b[j] == 0.0) {
                        continue;
                    }
                    let z = g[j] + q * b[j];
                    let new = z.signum() * (z.abs() - alpha).max(0.0) / q;
                    let step = new - b[j];
                    if step != 0.0 {
                        b[j] = new;
                        g.iter_mut().zip(&self.gram[j]).for_each(|(g, c)| *g -= step * c);
                        moved = moved.max(step.abs());
                    }
                }
                if moved < TOL {
                    if !active_only {
                        solved = true;
                        break;
                    }
                    active_only = false;
                } else {
                    active_only = true;
                }
            }
            unsolved += usize::from(!solved);
            out.push(Model { a: self.my - dot(&b, &self.mx), b: b.clone() });
        }
        (out, unsolved)
    }
}

/// 후보를 고르고 다시 계산한 결과
#[derive(Clone, Debug)]
struct Fit {
    model: Model,
    /// 계수의 표준오차 (고르지 않은 후보는 0)
    se: Vec<f64>,
    /// 분산팽창계수: 다른 고른 종목들과 겹쳐서 계수의 분산이 몇 배로 커졌는지
    vif: Vec<f64>,
    /// 반복 한도 안에 풀지 못한 벌점 수
    unsolved: usize,
}

/// 교차검증한 라쏘로 후보를 고르고(1-SE 규칙) 고른 후보만으로 최소제곱 회귀한 식. 계수는 원래 수익률 단위
fn fit(xs: &[Vec<f64>], y: &[f64]) -> Fit {
    let n = y.len();
    // 변동성이 큰 종목이 유리하지 않게 모두 표준편차 1로 맞춰 벌점을 준다
    let sds: Vec<f64> = xs.iter().map(|x| std(x)).map(|s| if s > 1e-9 { s } else { 1.0 }).collect();
    let xs: Vec<Vec<f64>> = xs.iter().zip(&sds).map(|(x, s)| x.iter().map(|v| v / s).collect()).collect();
    let all: Vec<usize> = (0..n).collect();
    let full = Moments::new(&xs, y, &all);
    let max = full.alpha_max();
    if max <= 0.0 {
        let zero = vec![0.0; xs.len()];
        return Fit { model: Model { a: mean(y), b: zero.clone() }, se: zero.clone(), vif: zero, unsolved: 0 };
    }
    let alphas: Vec<f64> = (0..ALPHAS).map(|k| max * ALPHA_MIN.powf(k as f64 / (ALPHAS - 1) as f64)).collect();
    let mut err = vec![[0.0; FOLDS]; ALPHAS];
    let mut unsolved = 0;
    for k in 0..FOLDS {
        // 날짜 순서대로 이어진 토막을 하나씩 빼고 앞뒤 나머지로 계산한 식을 뺀 토막에서 채점.
        // 과거로만 계산하는 전진 검증도 국내·미국 상위 30종목으로 견줘 봤는데(2022-06~2026-12, 다음 60거래일로 채점)
        // 설명력이 국내 0.464 → 0.455, 미국 0.352 → 0.347로 나아지지 않았다. 계산에 쓰는 날이 줄어드는 손해가 더 크다.
        // 화면의 설명력은 여기서 쓰지 않은 최근 기간으로 따로 채점하므로(check) 미래 정보가 섞이지 않는다.
        let (from, to) = (k * n / FOLDS, (k + 1) * n / FOLDS);
        let rows: Vec<usize> = (0..from).chain(to..n).collect();
        let (models, bad) = Moments::new(&xs, y, &rows).path(&alphas);
        unsolved += bad;
        for (e, m) in err.iter_mut().zip(models) {
            e[k] = (from..to).map(|t| (y[t] - m.predict(&xs, t)).powi(2)).sum::<f64>() / (to - from) as f64;
        }
    }
    let avg: Vec<f64> = err.iter().map(|e| mean(e)).collect();
    let low = (0..ALPHAS).min_by(|&i, &j| avg[i].total_cmp(&avg[j])).unwrap_or(0);
    // 표준오차 = 표본 표준편차 ÷ √토막 수 = std ÷ √(토막 수 − 1)
    let se = |v: &[f64]| std(v) / (FOLDS as f64 - 1.0).sqrt();
    let (models, bad) = full.path(&alphas[..=low]);
    unsolved += bad;
    // 조건에 맞는 가장 큰 벌점에서 남는 후보
    let keep_at = |ok: &dyn Fn(usize) -> bool| -> Vec<usize> {
        let k = (0..low).find(|&k| ok(k)).unwrap_or(low);
        (0..xs.len()).filter(|&i| models[k].b[i] != 0.0).collect()
    };
    let limit = avg[low] + se(&err[low]);
    let mut keep = keep_at(&|k| avg[k] <= limit);
    if keep.is_empty() {
        keep = keep_at(&|k| {
            let diff: Vec<f64> = err[k].iter().zip(&err[low]).map(|(a, b)| a - b).collect();
            mean(&diff) <= se(&diff)
        });
    }
    let ols = least_squares(&full, &mut keep);
    let mut out = Fit {
        model: Model { a: full.my, b: vec![0.0; xs.len()] },
        se: vec![0.0; xs.len()],
        vif: vec![0.0; xs.len()],
        unsolved,
    };
    for (&i, (b, _)) in keep.iter().zip(&ols) {
        out.model.a -= b * full.mx[i];
        out.model.b[i] = *b;
    }
    let rss: f64 = (0..n).map(|t| (y[t] - out.model.predict(&xs, t)).powi(2)).sum();
    let var = rss / n.saturating_sub(keep.len() + 1).max(1) as f64;
    for (&i, (_, inv)) in keep.iter().zip(&ols) {
        out.se[i] = (var * inv / n as f64).sqrt() / sds[i];
        out.vif[i] = inv * full.gram[i][i];
        out.model.b[i] /= sds[i];
    }
    out
}

/// `keep` 후보만으로 최소제곱 회귀: 후보마다 (계수, (XᵀX/n)⁻¹의 대각선). 똑같이 움직이는 후보가 있어 풀 수 없으면
/// 풀릴 때까지 뒤쪽 후보를 `keep`에서 뺀다
fn least_squares(m: &Moments, keep: &mut Vec<usize>) -> Vec<(f64, f64)> {
    loop {
        let gram: Vec<Vec<f64>> = keep.iter().map(|&i| keep.iter().map(|&j| m.gram[i][j]).collect()).collect();
        let one = |k: usize| {
            let rhs = keep.iter().enumerate().map(|(r, &i)| [m.xy[i], if r == k { 1.0 } else { 0.0 }]).collect();
            frontier::solve(gram.clone(), rhs).map(|x| (x[k][0], x[k][1])).filter(|x| x.1 > 0.0 && x.1 < 1e9)
        };
        if let Some(out) = (0..keep.len()).map(one).collect() {
            return out;
        }
        keep.pop();
    }
}

/// 앞 75%로 계산한 식을 최근 25%에서 채점한 R²
#[derive(Debug)]
struct Check {
    lasso: f64,
    /// 시장 ETF 하나로만 설명했을 때
    market: Option<f64>,
    days: usize,
    /// 채점한 식이 고른 후보
    picked: Vec<usize>,
    unsolved: usize,
}

fn check(xs: &[Vec<f64>], y: &[f64], market: Option<&[f64]>) -> Option<Check> {
    let n = y.len();
    let cut = n * 3 / 4;
    let head: Vec<Vec<f64>> = xs.iter().map(|x| x[..cut].to_vec()).collect();
    let base = mean(&y[..cut]);
    let total: f64 = y[cut..].iter().map(|v| (v - base).powi(2)).sum();
    if total <= 0.0 {
        return None;
    }
    let r2 = |guess: &dyn Fn(usize) -> f64| 1.0 - (cut..n).map(|t| (y[t] - guess(t)).powi(2)).sum::<f64>() / total;
    let market = market.and_then(|x| {
        let pairs: Vec<(f64, f64)> = y[..cut].iter().copied().zip(x[..cut].iter().copied()).collect();
        let (slope, _) = beta(&pairs)?;
        let a = base - slope * mean(&x[..cut]);
        Some(r2(&|t| a + slope * x[t]))
    });
    let Fit { model, unsolved, .. } = fit(&head, &y[..cut]);
    let picked = (0..xs.len()).filter(|&i| model.b[i] != 0.0).collect();
    Some(Check { lasso: r2(&|t| model.predict(xs, t)), market, days: n - cut, picked, unsolved })
}

fn corr(a: &[f64], b: &[f64]) -> f64 {
    let (ma, mb, d) = (mean(a), mean(b), std(a) * std(b));
    if d <= 0.0 {
        return 0.0;
    }
    a.iter().zip(b).map(|(x, y)| (x - ma) * (y - mb)).sum::<f64>() / a.len() as f64 / d
}

// ───────────────────────── 실행·출력 ─────────────────────────

fn market_of(code: &str) -> &'static str {
    if is_kr(code) {
        DEFAULT_MARKET_KR
    } else {
        DEFAULT_MARKET_US
    }
}

pub async fn run(o: Opts, mut auth: TokenCache) -> Result<()> {
    let http = reqwest::Client::builder().timeout(Duration::from_secs(10)).build()?;
    // 대상, 시장 ETF, 직접 적은 후보, 시가총액 상위 순서
    let etf = market_of(&o.target);
    let use_etf = o.symbols.iter().any(|c| c == etf);
    let mut codes = vec![o.target.clone(), etf.to_string()];
    codes.extend(o.symbols);
    if let Some((market, n)) = o.top {
        codes.extend(marketcap::top(&http, market, n).await?);
    }
    let mut seen = std::collections::HashSet::new();
    codes.retain(|c| seen.insert(c.clone()));
    // 휴장일이 다른 국내·해외를 섞으면 공통 거래일이 줄어드므로 여유 있게 받는다
    let mixed = codes.iter().any(|c| is_kr(c) != is_kr(&o.target));
    let count = o.days + 1 + if mixed { o.days / 10 + 10 } else { 0 };
    let _ = auth.get().await;
    let mut auth_names = auth.fork();
    let (names, daily) = tokio::join!(
        toss_ticker::fetch_names(&http, &mut auth_names, &codes),
        fetch_daily_many(&http, &mut auth, &codes, count, FETCH_CONCURRENCY),
    );
    let mut stocks: Vec<Stock> = Vec::new();
    let mut skipped: Vec<(String, String)> = Vec::new();
    for (code, r) in daily {
        match r {
            Ok(cs) => stocks.push((code, cs)),
            Err(e) if code == o.target => return Err(e).with_context(|| format!("{code} 일봉 조회 실패")),
            Err(e) => skipped.push((code, format!("일봉 조회 실패: {e:#}"))),
        }
    }
    let color = std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none();
    print!("{}", report(&stocks, use_etf, o.days, &names, &skipped, color)?);
    Ok(())
}

const RED: &str = "\x1b[31m";
const BLUE: &str = "\x1b[34m";
const DIM: &str = "\x1b[2m";
const BOLD: &str = "\x1b[1m";
const RST: &str = "\x1b[0m";

const NAME_W: usize = 19;
const CODE_W: usize = 8;
const NUM_W: usize = 10;
/// 영향력 막대의 최대 칸 수
const BAR_W: usize = 20;
/// 제외된 종목 중 이름을 보여 줄 개수
const DROPPED: usize = 5;

/// 고른 종목들이 서로 비슷하게 움직여 계수를 나눠 가졌을 때의 경고 (없으면 빈 목록)
fn alike(picked: &[usize], xs: &[Vec<f64>], vif: &[f64], name: &dyn Fn(usize) -> String) -> Vec<String> {
    let mut pairs: Vec<(usize, usize, f64)> = Vec::new();
    for (k, &i) in picked.iter().enumerate() {
        pairs.extend(picked[k + 1..].iter().map(|&j| (i, j, corr(&xs[i], &xs[j]))).filter(|p| p.2.abs() >= ALIKE));
    }
    pairs.sort_by(|a, b| b.2.abs().total_cmp(&a.2.abs()));
    let mut out: Vec<String> =
        pairs.iter().take(3).map(|&(i, j, c)| format!("주의: {}·{} 상관계수 {c:+.2}", name(i), name(j))).collect();
    // 두 종목씩은 비슷하지 않아도 여러 종목을 합치면 거의 같은 경우
    let paired = |i: usize| pairs.iter().any(|p| p.0 == i || p.1 == i);
    let mixed: Vec<String> = picked.iter().filter(|&&i| vif[i] >= MAX_VIF && !paired(i)).map(|&i| name(i)).collect();
    if !mixed.is_empty() {
        out.push(format!("주의: {}의 움직임은 다른 고른 종목들을 합친 것과 거의 같음", mixed.join(", ")));
    }
    if !out.is_empty() {
        out.push(
            "  → 비슷한 종목끼리 계수를 나눠 가져 하나하나의 값은 불안정합니다. 각자의 독립적인 영향으로 보지 마세요"
                .into(),
        );
    }
    out
}

/// 받은 일봉(맨 앞이 대상 종목) → 화면에 보일 표. `use_etf`가 false면 시장 ETF는 설명력 비교에만 쓴다
fn report(
    stocks: &[Stock],
    use_etf: bool,
    days: usize,
    names: &HashMap<String, String>,
    skipped: &[(String, String)],
    color: bool,
) -> Result<String> {
    let (target, candles) = stocks.first().ok_or_else(|| anyhow!("분석할 종목의 일봉이 없습니다"))?;
    // 대상이 최근 상장했으면 그 종목의 기간에 맞추고, 그 기간을 못 채우는 후보는 뺀다
    let span = days.min(candles.len().saturating_sub(1));
    if span < MIN_DAYS {
        bail!("{target}의 일봉이 {}개뿐입니다 ({MIN_DAYS}거래일 이상 필요)", candles.len());
    }
    let (stocks, short) = drop_short(stocks, span);
    let skipped = [skipped, &short].concat();
    let why: String = skipped.iter().map(|(c, w)| format!("  {c} 제외: {w}\n")).collect();
    let etf = market_of(target);
    if !stocks[1..].iter().any(|(c, _)| use_etf || c != etf) {
        bail!("계산할 수 있는 후보 종목이 없습니다\n{why}");
    }
    let all: Vec<&[Candle]> = stocks.iter().map(|(_, cs)| cs.as_slice()).collect();
    let Returns { mut series, from, to } = common_returns(&all, span)
        .filter(|r| r.series[0].len() >= MIN_DAYS)
        .ok_or_else(|| anyhow!("모든 종목이 함께 거래한 날이 {MIN_DAYS}거래일보다 적습니다\n{why}"))?;
    let y = series.remove(0);
    let mut xs = series;
    let mut codes: Vec<&str> = stocks[1..].iter().map(|(c, _)| c.as_str()).collect();
    let market = codes.iter().position(|c| *c == etf).map(|k| {
        if use_etf {
            return xs[k].clone();
        }
        codes.remove(k);
        xs.remove(k)
    });
    let n = y.len();
    let sy = std(&y);
    if sy <= 0.0 {
        bail!("{target}의 가격이 이 기간에 변하지 않아 계산할 수 없습니다");
    }
    let Fit { model, se: errs, vif, mut unsolved } = fit(&xs, &y);

    let col = |c: &'static str| if color { c } else { "" };
    let (b, d, r) = (col(BOLD), col(DIM), col(RST));
    let sign = |v: f64| col(if v < 0.0 { BLUE } else { RED });
    let signed = |text: String, v: f64| format!("{}{}{r}", sign(v), padl(&text, NUM_W));
    let name = |c: &str| names.get(c).map_or(c, |s| s.trim()).to_string();
    let title = if name(target) == *target { target.clone() } else { format!("{} {target}", name(target)) };
    let mut out = format!("{b}{title}의 등락을 설명하는 종목 (라쏘 회귀){r}  {d}{from} ~ {to} ({n}거래일){r}\n");

    let effect = |i: usize| model.b[i] * std(&xs[i]) / sy;
    let (mut picked, mut dropped): (Vec<usize>, Vec<usize>) = (0..codes.len()).partition(|&i| model.b[i] != 0.0);
    picked.sort_by(|&i, &j| effect(j).abs().total_cmp(&effect(i).abs()));
    if picked.is_empty() {
        out += "후보 중에 등락을 설명하는 종목을 찾지 못했습니다\n";
    } else {
        let head: String = ["계수", "±오차", "영향력", "상관계수"].iter().map(|h| padl(h, NUM_W)).collect();
        out += &format!("{b}{}{}{head}{r}\n", padr("종목", NAME_W), padr("코드", CODE_W));
        let max = effect(picked[0]).abs();
        for &i in &picked {
            let (e, c) = (effect(i), corr(&xs[i], &y));
            let bar = "█".repeat(((e.abs() / max * BAR_W as f64).round() as usize).max(1));
            out += &format!(
                "{}{}{}{}{}{}  {}{bar}{r}\n",
                padr(&clip(&name(codes[i]), NAME_W - 1), NAME_W),
                padr(codes[i], CODE_W),
                signed(format!("{:+.3}", model.b[i]), e),
                padl(&format!("{:.3}", errs[i]), NUM_W),
                signed(format!("{e:+.3}"), e),
                signed(format!("{c:+.3}"), c),
                sign(e),
            );
        }
        out += &format!("{d}계수·영향력·오차는 전체 {n}거래일로 계산한 값입니다{r}\n");
        out += &alike(&picked, &xs, &vif, &|i| name(codes[i])).iter().map(|l| format!("{l}\n")).collect::<String>();
    }
    out.push('\n');
    if let Some(c) = check(&xs, &y, market.as_deref()) {
        out += &format!("설명력 {b}{:.2}{r}", c.lasso);
        if let Some(m) = c.market {
            out += &format!("  {d}{} 하나만 쓰면 {m:.2}{r}", name(etf));
        }
        out += &format!(
            "  {d}(앞 {}거래일만으로 따로 계산한 식을 최근 {}거래일로 채점, 1이 완벽){r}\n",
            n - c.days,
            c.days
        );
        let list: Vec<String> = c.picked.iter().map(|&i| name(codes[i])).collect();
        let same = c.picked.iter().filter(|i| picked.contains(i)).count();
        out += &match list.is_empty() {
            true => format!("{d}채점한 식은 아무 종목도 고르지 않았습니다{r}\n"),
            false => format!(
                "{d}채점한 식이 고른 종목 {}개 중 {same}개가 위 표와 같음: {}{r}\n",
                list.len(),
                list.join(", ")
            ),
        };
        unsolved += c.unsolved;
        if c.lasso <= 0.0 {
            out += &format!("{d}고른 종목들이 최근 등락을 설명하지 못했으니 표를 믿기 어렵습니다{r}\n");
        } else if c.market.is_some_and(|m| m > c.lasso) {
            out += &format!(
                "{d}{}에는 {} 자신이 들어 있어, 시가총액이 큰 종목은 ETF 쪽 설명력이 높게 나올 수 있습니다{r}\n",
                name(etf),
                name(target)
            );
        }
    }
    // 고른 종목들로 설명되지 않고 남은 평균 수익률
    let resid: Vec<f64> = (0..n).map(|t| y[t] - model.predict(&xs, t)).collect();
    let (alpha, se) = (model.a * TRADING_DAYS, std(&resid) / (n as f64).sqrt() * TRADING_DAYS);
    out += &format!("설명되지 않은 수익률 {}연 {alpha:+.1}%{r}  {d}(표준오차 ±{se:.1}%p){r}\n", sign(alpha));
    if !dropped.is_empty() {
        dropped.sort_by(|&i, &j| corr(&xs[j], &y).abs().total_cmp(&corr(&xs[i], &y).abs()));
        let list: Vec<String> =
            dropped.iter().take(DROPPED).map(|&i| format!("{} {:+.2}", name(codes[i]), corr(&xs[i], &y))).collect();
        let more = if dropped.len() > DROPPED { " …" } else { "" };
        out += &format!("{d}뺀 종목 {}개 (상관계수 큰 순): {}{more}{r}\n", dropped.len(), list.join(", "));
    }
    if unsolved > 0 {
        out += &format!(
            "거의 똑같이 움직이는 후보가 있어 벌점 {unsolved}곳의 계산을 끝까지 맞추지 못했습니다. 비슷한 후보(같은 지수의 ETF 등)를 빼고 다시 해 보세요\n"
        );
    }
    if n < days {
        out += &format!("{d}함께 거래한 날이 {n}거래일뿐이라 요청한 {days}거래일보다 짧습니다{r}\n");
    }
    if codes.iter().any(|c| is_kr(c) != is_kr(target)) {
        out += &format!(
            "{d}국내·해외는 장 시간이 달라 같은 날짜로 비교한 값이 실제 관계보다 약하게 나올 수 있습니다{r}\n"
        );
    }
    out += &skipped.iter().map(|(c, w)| format!("{d}{c} 제외: {w}{r}\n")).collect::<String>();
    out += &format!("{d}같은 날의 움직임을 설명한 값이며 다음 날 등락을 예측하지 않습니다{r}\n");
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn a(s: &str) -> Vec<String> {
        s.split_whitespace().map(String::from).collect()
    }

    fn close(a: f64, b: f64, tol: f64) {
        assert!((a - b).abs() < tol, "{a} != {b}");
    }

    /// 재현되는 의사 난수 (선형 합동, -1~1)
    fn noise(series: usize, days: usize) -> Vec<Vec<f64>> {
        let mut x = 12345u64;
        let mut next = || {
            x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (x >> 33) as f64 / (1u64 << 30) as f64 - 1.0
        };
        (0..series).map(|_| (0..days).map(|_| next()).collect()).collect()
    }

    /// 수익률(%) → 일봉. 날짜는 순서만 맞으면 된다
    fn candles(rets: &[f64]) -> Vec<Candle> {
        let mut p = 100.0;
        let mut out = Vec::new();
        for (i, r) in std::iter::once(&0.0).chain(rets).enumerate() {
            p *= 1.0 + r / 100.0;
            let ts = format!("{:04}-{:02}-{:02}", 2024 + i / 336, 1 + i % 336 / 28, 1 + i % 28);
            out.push(Candle { ts, o: p, h: p, l: p, c: p, v: 0.0 });
        }
        out
    }

    #[test]
    fn parses() {
        let p = |s: &str| parse_args(&a(s)).unwrap().unwrap();
        let o = p("lasso 005930");
        assert_eq!(
            o,
            Opts { target: "005930".into(), symbols: vec![], top: Some((Market::Kr, DEFAULT_TOP)), days: 250 }
        );
        assert_eq!(p("lasso 120 nvda").top, Some((Market::Us, DEFAULT_TOP)));
        let o = p("lasso NVDA, AMD, MU nvda -n 120");
        assert_eq!((o.target.as_str(), o.symbols, o.top, o.days), ("NVDA", a("AMD MU"), None, 120));
        let o = p("lasso 60일 005930 069500 --top 50");
        assert_eq!((o.symbols, o.top, o.days), (a("069500"), Some((Market::Kr, 50)), 60));
        assert_eq!(p("lasso 005930 --us").top, Some((Market::Us, DEFAULT_TOP)));
        assert!(parse_args(&a("lasso --help")).unwrap().is_none());
        for bad in [
            "lasso",
            "lasso 59 NVDA",
            "lasso 60 120 NVDA",
            "lasso NVDA -n",
            "lasso NVDA --top 1",
            "lasso NVDA --kr --us",
            "lasso NVDA -x",
        ] {
            assert!(parse_args(&a(bad)).is_err(), "{bad}");
        }
    }

    /// 서로 무관한 두 변수: 라쏘 해는 단순 회귀 계수를 벌점만큼 0 쪽으로 당긴 값 (연필로 풀 수 있는 경우)
    #[test]
    fn soft_thresholds_orthogonal_columns() {
        let xs = [vec![1.0, 1.0, -1.0, -1.0], vec![1.0, -1.0, 1.0, -1.0]];
        let y: Vec<f64> = (0..4).map(|t| 5.0 + 3.0 * xs[0][t] - 0.5 * xs[1][t]).collect();
        let m = Moments::new(&xs, &y, &[0, 1, 2, 3]);
        close(m.alpha_max(), 3.0, 1e-12);
        let (path, unsolved) = m.path(&[3.0, 1.0, 0.2]);
        assert_eq!(unsolved, 0);
        assert_eq!(path[0].b, [0.0, 0.0]);
        close(path[1].b[0], 2.0, 1e-9);
        assert_eq!(path[1].b[1], 0.0);
        close(path[2].b[0], 2.8, 1e-9);
        close(path[2].b[1], -0.3, 1e-9);
        close(path[2].a, 5.0, 1e-9);
    }

    /// 겹치는 후보가 많고 날짜보다 후보가 많아도 최적 조건(KKT)을 만족한다
    #[test]
    fn path_is_optimal() {
        for (p, days) in [(10, 120), (80, 60)] {
            let mut z = noise(p + 1, days);
            let common = z.pop().unwrap();
            let xs: Vec<Vec<f64>> = z.iter().map(|x| x.iter().zip(&common).map(|(e, c)| c + e).collect()).collect();
            let y: Vec<f64> = (0..days).map(|t| xs[0][t] - 0.5 * xs[3][t] + common[t]).collect();
            let m = Moments::new(&xs, &y, &(0..days).collect::<Vec<_>>());
            for alpha in [0.3, 0.05, 0.01].map(|k| k * m.alpha_max()) {
                let b = m.path(&[alpha]).0.pop().unwrap().b;
                for j in 0..p {
                    let g = m.xy[j] - dot(&m.gram[j], &b);
                    if b[j] == 0.0 {
                        assert!(g.abs() <= alpha + 1e-5);
                    } else {
                        close(g, alpha * b[j].signum(), 1e-5);
                    }
                }
            }
        }
    }

    #[test]
    fn finds_the_real_drivers() {
        let z = noise(12, 300);
        let y: Vec<f64> = (0..300).map(|t| 1.2 * z[2][t] - 0.8 * z[7][t] + 0.2 * z[11][t]).collect();
        let xs = &z[..11];
        let f = fit(xs, &y);
        let m = &f.model;
        assert!(f.unsolved == 0 && (f.vif[2] - 1.0).abs() < 0.1, "{f:?}");
        close(m.b[2], 1.2, 0.05);
        close(m.b[7], -0.8, 0.05);
        assert!((0..11).filter(|i| ![2, 7].contains(i)).all(|i| m.b[i].abs() < 0.05), "{:?}", m.b);
        let c = check(xs, &y, Some(&z[0])).unwrap();
        assert!(c.lasso > 0.9 && c.market.unwrap() < 0.1 && c.days == 75, "{c:?}");
        assert!(c.picked.contains(&2) && c.picked.contains(&7), "{c:?}");
        // 급등락 하루가 섞여 토막 사이 오차가 들쭉날쭉해도 빈손으로 끝나지 않는다
        let mut wild: Vec<f64> = (0..300).map(|t| 0.6 * z[2][t] + z[11][t]).collect();
        wild[150] = 9.0;
        assert!(fit(xs, &wild).model.b[2] > 0.3);
        // 변하지 않는 후보와 아무 관계 없는 자료에서도 멈추지 않는다
        assert_eq!(fit(&[vec![0.0; 300]], &y).model.b, [0.0]);
        assert!(fit(xs, &z[11]).model.b.iter().all(|b| b.is_finite()));
    }

    /// 최소제곱 계수와 표준오차: y = 2x + 잔차(±1), x = ±1이면 표준오차 = √(RSS/(n−2)/n)
    #[test]
    fn least_squares_matches_hand_calculation() {
        let x: Vec<f64> = (0..80).map(|t| if t % 2 == 0 { 1.0 } else { -1.0 }).collect();
        let y: Vec<f64> = (0..80).map(|t| 2.0 * x[t] + if t % 4 < 2 { 0.5 } else { -0.5 }).collect();
        let f = fit(&[x], &y);
        close(f.model.b[0], 2.0, 1e-9);
        close(f.se[0], (80.0 * 0.25 / 78.0 / 80.0_f64).sqrt(), 1e-9);
        close(f.vif[0], 1.0, 1e-9);
    }

    #[test]
    fn twins_are_solved_and_flagged() {
        let z = noise(4, 250);
        // 0과 1은 거의 같은 종목(같은 지수를 따르는 ETF처럼), 2는 0과 완전히 같은 종목
        let twin: Vec<f64> = (0..250).map(|t| z[0][t] + 0.02 * z[1][t]).collect();
        let xs = [z[0].clone(), twin, z[0].clone(), z[2].clone()];
        let y: Vec<f64> = (0..250).map(|t| z[0][t] + 0.5 * z[2][t] + 0.3 * z[3][t]).collect();
        let f = fit(&xs, &y);
        assert_eq!(f.unsolved, 0);
        assert!(f.model.b.iter().chain(&f.se).all(|v| v.is_finite()), "{f:?}");
        close(f.model.b[..3].iter().sum::<f64>(), 1.0, 0.1);
        // 완전히 같은 후보는 하나만 남긴다
        let m = Moments::new(&xs, &y, &(0..250).collect::<Vec<_>>());
        let mut keep = vec![0, 2];
        assert_eq!((least_squares(&m, &mut keep).len(), keep), (1, vec![0]));
        // 둘 다 고르면 계수가 불안정하다고 알린다
        let mut keep = vec![0, 1, 3];
        let ls = least_squares(&m, &mut keep);
        assert!(ls[0].1 * m.gram[0][0] > MAX_VIF && ls[2].1 * m.gram[3][3] < 1.1);
        let w = alike(&keep, &xs, &[99.0, 99.0, 0.0, 1.0], &|i| format!("종목{i}"));
        assert!(w.len() == 2 && w[0].contains("종목0·종목1") && w[1].contains("불안정"), "{w:?}");
        assert!(alike(&[0, 3], &xs, &[1.0; 4], &|i| i.to_string()).is_empty());
        // 두 종목의 합과 같은 종목: 둘씩의 상관은 0.8보다 낮다
        let sum: Vec<f64> = (0..250).map(|t| z[1][t] + z[2][t] + 0.05 * z[3][t]).collect();
        let w = alike(&[0, 1, 2], &[z[1].clone(), z[2].clone(), sum], &[9.0; 3], &|i| i.to_string());
        assert!(w.len() == 2 && w[0].contains("0, 1, 2"), "{w:?}");
    }

    #[test]
    fn report_shows_picks_and_notes() {
        let z = noise(5, 100);
        let y: Vec<f64> = (0..100).map(|t| z[1][t] - 0.6 * z[2][t] + 0.2 * z[4][t]).collect();
        let stock = |c: &str, r: &[f64]| (c.to_string(), candles(r));
        let stocks = vec![
            stock("005930", &y),
            stock("069500", &z[0]),
            stock("000660", &z[1]),
            stock("NVDA", &z[2]),
            stock("NEW", &z[3][..70]),
        ];
        let names = HashMap::from([("005930", "삼성전자"), ("000660", "SK하이닉스"), ("069500", "KODEX 200")])
            .into_iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        let s = report(&stocks, false, 250, &names, &[("ZZZ".into(), "없음".into())], false).unwrap();
        let at = |w: &str| s.find(w).unwrap_or_else(|| panic!("{w}\n{s}"));
        assert!(at("삼성전자 005930의 등락") < at("SK하이닉스") && at("SK하이닉스") < at("NVDA"), "{s}");
        for want in [
            "(100거래일)",
            "KODEX 200 하나만",
            "250거래일보다 짧",
            "전체 100거래일로 계산",
            "앞 75거래일만으로",
            "채점한 식이 고른 종목",
            "국내·해외",
            "ZZZ 제외",
            "NEW 제외: 일봉이 71개",
        ] {
            at(want);
        }
        assert!(!s.contains('\x1b'));
        let s = report(&stocks, false, 100, &names, &[], true).unwrap();
        let row = s.lines().find(|l| l.starts_with("NVDA")).unwrap();
        assert!(row.contains(BLUE) && !row.contains(RED), "{row}");
        // 시장 ETF는 직접 적었을 때만 후보 (뺀 종목 목록이나 표에 나옴)
        let rows = |s: &str| s.matches("KODEX 200").count();
        let with = report(&stocks, true, 100, &names, &[], false).unwrap();
        assert!(rows(&with) > rows(&report(&stocks, false, 100, &names, &[], false).unwrap()), "{with}");
        // 상장한 지 얼마 안 된 대상, 후보가 없는 경우
        assert!(report(&[stock("NEW", &z[3][..30])], false, 250, &names, &[], false).is_err());
        assert!(report(&stocks[..2], false, 100, &names, &[], false).is_err());
    }
}
