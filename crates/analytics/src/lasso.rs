//! 라쏘 회귀: 한 종목의 하루 등락을 함께 설명하는 후보 몇 개 고르기. 방법 설명은 `toss-ticker lasso`(crates/tui/src/lasso.rs) 머리말

use crate::frontier;
use crate::sml::beta;

const FOLDS: usize = 5;
/// 벌점 후보 수와 가장 큰 벌점 대비 가장 작은 벌점의 비율
const ALPHAS: usize = 100;
const ALPHA_MIN: f64 = 1e-3;
/// 벌점 하나에 쓰는 좌표 하강 반복 한도와, 다 풀렸다고 보는 계수 변화 (변동성을 맞춘 계수, %p)
const SWEEPS: usize = 20_000;
const TOL: f64 = 1e-6;
/// 고른 종목끼리 이보다 비슷하게 움직이면(상관계수) 계수가 불안정하다고 알린다
pub const ALIKE: f64 = 0.8;
/// 다른 고른 종목들로 거의 설명되는 종목의 기준 (분산팽창계수 VIF)
pub const MAX_VIF: f64 = 5.0;

fn mean(v: &[f64]) -> f64 {
    v.iter().sum::<f64>() / v.len() as f64
}

fn dot(a: &[f64], b: &[f64]) -> f64 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

/// 표준편차 (n으로 나눔)
pub fn std_dev(v: &[f64]) -> f64 {
    let m = mean(v);
    (v.iter().map(|x| (x - m).powi(2)).sum::<f64>() / v.len() as f64).sqrt()
}

/// 회귀식 y = a + Σ bᵢ·xᵢ
#[derive(Clone, Debug)]
pub struct Model {
    pub a: f64,
    pub b: Vec<f64>,
}

impl Model {
    pub fn predict(&self, xs: &[Vec<f64>], t: usize) -> f64 {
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
pub struct Fit {
    pub model: Model,
    /// 계수의 표준오차 (고르지 않은 후보는 0)
    pub se: Vec<f64>,
    /// 분산팽창계수: 다른 고른 종목들과 겹쳐서 계수의 분산이 몇 배로 커졌는지
    pub vif: Vec<f64>,
    /// 반복 한도 안에 풀지 못한 벌점 수
    pub unsolved: usize,
}

/// 교차검증한 라쏘로 후보를 고르고(1-SE 규칙) 고른 후보만으로 최소제곱 회귀한 식. 계수는 원래 수익률 단위
pub fn fit(xs: &[Vec<f64>], y: &[f64]) -> Fit {
    let n = y.len();
    // 변동성이 큰 종목이 유리하지 않게 모두 표준편차 1로 맞춰 벌점을 준다
    let sds: Vec<f64> = xs.iter().map(|x| std_dev(x)).map(|s| if s > 1e-9 { s } else { 1.0 }).collect();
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
    let se = |v: &[f64]| std_dev(v) / (FOLDS as f64 - 1.0).sqrt();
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
pub struct Check {
    pub lasso: f64,
    /// 시장 ETF 하나로만 설명했을 때
    pub market: Option<f64>,
    pub days: usize,
    /// 채점한 식이 고른 후보
    pub picked: Vec<usize>,
    pub unsolved: usize,
}

/// 앞 75%로 후보를 고르고 계산해 최근 25%에서 채점. 최근 구간에 변동이 없으면 None
pub fn check(xs: &[Vec<f64>], y: &[f64], market: Option<&[f64]>) -> Option<Check> {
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

/// 상관계수. 변동이 없으면 0
pub fn corr(a: &[f64], b: &[f64]) -> f64 {
    let (ma, mb, d) = (mean(a), mean(b), std_dev(a) * std_dev(b));
    if d <= 0.0 {
        return 0.0;
    }
    a.iter().zip(b).map(|(x, y)| (x - ma) * (y - mb)).sum::<f64>() / a.len() as f64 / d
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn twins_are_solved() {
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
        // 둘 다 고르면 분산팽창계수가 크다
        let mut keep = vec![0, 1, 3];
        let ls = least_squares(&m, &mut keep);
        assert!(ls[0].1 * m.gram[0][0] > MAX_VIF && ls[2].1 * m.gram[3][3] < 1.1);
    }
}
