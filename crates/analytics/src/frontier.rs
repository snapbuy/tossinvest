//! 효율적 투자선: 공매도 없이(비중 0 이상, 합 100%) 같은 위험에서 수익률이 가장 높은 조합들
//!
//! 임계선 알고리즘(critical line algorithm)으로 꺾이는 점을 모두 구하므로 무작위 표본이나 격자 탐색과 달리 선이 정확하다.

fn dot(a: &[f64], b: &[f64]) -> f64 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

/// 비중과 그 조합의 연 수익률·변동성(%)
#[derive(Clone, Debug)]
pub struct Port {
    pub w: Vec<f64>,
    pub ret: f64,
    pub vol: f64,
}

impl Port {
    pub fn new(w: Vec<f64>, mu: &[f64], cov: &[Vec<f64>]) -> Port {
        let var: f64 = w.iter().zip(cov).map(|(x, row)| x * dot(row, &w)).sum();
        Port { ret: dot(&w, mu), vol: var.max(0.0).sqrt(), w }
    }

    pub fn sharpe(&self, rf: f64) -> f64 {
        sharpe(self.ret, self.vol, rf)
    }
}

pub fn sharpe(ret: f64, vol: f64, rf: f64) -> f64 {
    if vol > 0.0 {
        (ret - rf) / vol
    } else {
        0.0
    }
}

/// 연립방정식 a·x = b를 여러 우변에 대해 푼다 (부분 피벗 가우스 소거). 특이행렬이면 None
pub fn solve(mut a: Vec<Vec<f64>>, mut b: Vec<[f64; 2]>) -> Option<Vec<[f64; 2]>> {
    let n = a.len();
    for k in 0..n {
        let p = (k..n).max_by(|&i, &j| a[i][k].abs().total_cmp(&a[j][k].abs()))?;
        if a[p][k].abs() < 1e-12 {
            return None;
        }
        a.swap(k, p);
        b.swap(k, p);
        let (top, rest) = a.split_at_mut(k + 1);
        let (pivot, bk) = (&top[k], b[k]);
        for (i, row) in rest.iter_mut().enumerate() {
            let f = row[k] / pivot[k];
            if f != 0.0 {
                row[k..].iter_mut().zip(&pivot[k..]).for_each(|(x, y)| *x -= f * y);
                let bi = &mut b[k + 1 + i];
                *bi = [bi[0] - f * bk[0], bi[1] - f * bk[1]];
            }
        }
    }
    for k in (0..n).rev() {
        let mut x = b[k];
        for j in k + 1..n {
            x = [x[0] - a[k][j] * b[j][0], x[1] - a[k][j] * b[j][1]];
        }
        b[k] = x.map(|v| v / a[k][k]);
    }
    Some(b)
}

/// 효율적 투자선의 꺾이는 점들 (수익률이 가장 높은 조합 → 최소위험 조합). 점 사이의 비중은 직선으로 변한다.
///
/// ½wᵀΣw − λμᵀw 를 합 1, w ≥ 0에서 최소화하는 해를 λ = ∞ → 0으로 따라간다. 비중이 있는 종목(free)이 정해지면
/// w와 나머지 종목의 기울기가 λ의 일차식이라, 비중이 0이 되거나 기울기가 0이 되는 다음 λ를 바로 구할 수 있다.
pub fn corners(mu: &[f64], cov: &[Vec<f64>]) -> Vec<Port> {
    let n = mu.len();
    // 종목이 기간보다 많거나 똑같이 움직이는 종목이 있어도 풀리도록 대각선을 아주 조금 키운다
    let ridge = 1e-7 * (0..n).map(|i| cov[i][i]).sum::<f64>() / n as f64 + 1e-9;
    let sig = |i: usize, j: usize| cov[i][j] + if i == j { ridge } else { 0.0 };
    let Some(first) = (0..n).max_by(|&i, &j| mu[i].total_cmp(&mu[j]).then(cov[j][j].total_cmp(&cov[i][i]))) else {
        return Vec::new();
    };
    let mut free = vec![first];
    let mut lambda = f64::INFINITY;
    let unit = (0..n).map(|i| if i == first { 1.0 } else { 0.0 }).collect();
    let mut out = vec![Port::new(unit, mu, cov)];
    // 정상이면 몇십 번 안에 끝난다. 반올림 오차로 같은 자리를 맴돌 때를 위한 한도
    for _ in 0..20 * n + 20 {
        // Σ_F w − ν = λ μ_F, Σw = 1  →  w = a + λb, ν = νa + λνb
        let m = free.len();
        let mut a: Vec<Vec<f64>> =
            free.iter().map(|&i| free.iter().map(|&j| sig(i, j)).chain(std::iter::once(-1.0)).collect()).collect();
        a.push((0..=m).map(|k| if k < m { 1.0 } else { 0.0 }).collect());
        let rhs = free.iter().map(|&i| [0.0, mu[i]]).chain(std::iter::once([1.0, 0.0])).collect();
        let Some(x) = solve(a, rhs) else { break };
        let nu = x[m];
        // 다음 사건: λ를 줄일 때 값이 줄어드는 것(λ 계수 > 0)만 0에 닿는다
        let mut next: Option<(f64, usize)> = None;
        let mut event = |c: [f64; 2], i: usize| {
            if c[1] > 1e-12 {
                let at = (-c[0] / c[1]).min(lambda);
                if at > 0.0 && next.is_none_or(|(l, _)| at > l) {
                    next = Some((at, i));
                }
            }
        };
        for (i, &mu_i) in mu.iter().enumerate() {
            if let Some(k) = free.iter().position(|&f| f == i) {
                if m > 1 {
                    event(x[k], i);
                }
            } else {
                let g = |c: usize| free.iter().zip(&x).map(|(&j, w)| sig(i, j) * w[c]).sum::<f64>() - nu[c];
                event([g(0), g(1) - mu_i], i);
            }
        }
        let at = next.map_or(0.0, |(l, _)| l);
        let mut w = vec![0.0; n];
        for (&i, c) in free.iter().zip(&x) {
            w[i] = (c[0] + at * c[1]).max(0.0);
        }
        let sum: f64 = w.iter().sum();
        w.iter_mut().for_each(|v| *v /= sum);
        out.push(Port::new(w, mu, cov));
        let Some((l, i)) = next else { break };
        lambda = l;
        match free.iter().position(|&f| f == i) {
            Some(k) => {
                free.remove(k);
            }
            None => free.push(i),
        }
    }
    out
}

/// 꺾이는 점 p, q 사이를 t만큼 (0 = p, 1 = q)
pub fn between(p: &Port, q: &Port, t: f64, mu: &[f64], cov: &[Vec<f64>]) -> Port {
    Port::new(p.w.iter().zip(&q.w).map(|(a, b)| a + t * (b - a)).collect(), mu, cov)
}

/// 샤프가 가장 큰 조합. 어떤 조합도 rf보다 나은 수익률을 내지 못했으면 None
pub fn max_sharpe(cs: &[Port], rf: f64, mu: &[f64], cov: &[Vec<f64>]) -> Option<Port> {
    if cs.first()?.ret <= rf {
        return None;
    }
    // 샤프는 투자선을 따라 한 번만 올랐다 내려가므로, 가장 큰 꺾이는 점의 양옆 구간만 좁혀 가면 된다
    let k = (0..cs.len()).max_by(|&i, &j| cs[i].sharpe(rf).total_cmp(&cs[j].sharpe(rf)))?;
    let mut best = cs[k].clone();
    for s in k.saturating_sub(1)..(k + 1).min(cs.len() - 1) {
        let at = |t: f64| between(&cs[s], &cs[s + 1], t, mu, cov);
        let (mut lo, mut hi) = (0.0, 1.0);
        for _ in 0..60 {
            let (a, b) = (lo + (hi - lo) / 3.0, hi - (hi - lo) / 3.0);
            if at(a).sharpe(rf) < at(b).sharpe(rf) {
                lo = a;
            } else {
                hi = b;
            }
        }
        let p = at((lo + hi) / 2.0);
        if p.sharpe(rf) > best.sharpe(rf) {
            best = p;
        }
    }
    Some(best)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::returns::covariance;

    fn close(a: f64, b: f64, tol: f64) {
        assert!((a - b).abs() < tol, "{a} != {b}");
    }

    /// 상관 없는 두 종목: 최소위험 비중은 분산에 반비례, 최대샤프 비중은 초과수익÷분산에 비례
    #[test]
    fn two_uncorrelated_assets() {
        let (mu, cov) = ([10.0, 20.0], vec![vec![100.0, 0.0], vec![0.0, 400.0]]);
        let cs = corners(&mu, &cov);
        close(cs[0].w[1], 1.0, 1e-9);
        let min = cs.last().unwrap();
        close(min.w[0], 0.8, 1e-5);
        close(min.vol, 80f64.sqrt(), 1e-5);
        // (10−2)/100 : (20−2)/400 = 0.08 : 0.045
        close(max_sharpe(&cs, 2.0, &mu, &cov).unwrap().w[0], 0.08 / 0.125, 1e-4);
        assert!(max_sharpe(&cs, 25.0, &mu, &cov).is_none());
    }

    /// 수익률이 낮고 다른 종목과 함께 크게 움직이는 종목은 비중 0에서 멈춘다 (공매도 없음)
    #[test]
    fn weights_stay_non_negative() {
        let (mu, cov) = ([5.0, 10.0], vec![vec![900.0, 270.0], vec![270.0, 100.0]]);
        let cs = corners(&mu, &cov);
        assert!(cs.iter().all(|p| p.w[0].abs() < 1e-9 && (p.w[1] - 1.0).abs() < 1e-9));
    }

    /// 재현되는 의사 난수 수익률 (선형 합동)
    fn noise(n: usize, days: usize) -> Vec<Vec<f64>> {
        let mut x = 12345u64;
        let mut next = || {
            x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (x >> 33) as f64 / (1u64 << 31) as f64 - 0.5
        };
        let market: Vec<f64> = (0..days).map(|_| next() * 2.0).collect();
        (0..n).map(|i| market.iter().map(|m| m + next() * (2.0 + i as f64 * 0.3) + i as f64 * 0.01).collect()).collect()
    }

    /// 투자선의 모든 꺾이는 점이 최적 조건(KKT)을 만족하고, 수익률·위험이 함께 줄어든다
    #[test]
    fn corners_are_optimal() {
        // 뒤의 경우는 종목이 기간보다 많아 공분산 행렬이 특이행렬
        for (n, days) in [(12, 250), (40, 30)] {
            let series = noise(n, days);
            let mu: Vec<f64> = series.iter().map(|r| r.iter().sum::<f64>() / days as f64 * 252.0).collect();
            let cov: Vec<Vec<f64>> =
                covariance(&series).iter().map(|r| r.iter().map(|v| v * 252.0).collect()).collect();
            let cs = corners(&mu, &cov);
            assert!(cs.len() > 3 && cs.len() < 20 * n, "{}", cs.len());
            for w in cs.windows(2) {
                assert!(w[1].ret <= w[0].ret + 1e-6 && w[1].vol <= w[0].vol + 1e-6);
            }
            for p in &cs {
                close(p.w.iter().sum::<f64>(), 1.0, 1e-9);
                assert!(p.w.iter().all(|&v| v >= 0.0));
            }
            // 최소위험 조합: 어느 종목으로 조금 옮겨도 분산이 줄지 않는다 (Σw)_i ≥ wᵀΣw
            let min = cs.last().unwrap();
            for row in &cov {
                assert!(dot(row, &min.w) >= min.vol * min.vol - 0.05);
            }
            // 최대샤프 조합: 초과수익 ≤ 베타 × 조합의 초과수익
            let best = max_sharpe(&cs, 1.0, &mu, &cov).unwrap();
            for (row, m) in cov.iter().zip(&mu) {
                let beta = dot(row, &best.w) / (best.vol * best.vol);
                assert!(m - 1.0 <= beta * (best.ret - 1.0) + 0.05 * best.ret.abs().max(1.0));
            }
        }
    }
}
