//! 주가 예측: 베이지안 구조적 시계열(BSTS)의 반국소 선형 추세 모형으로 앞으로의 가격 분포를 구한다
//!
//! 로그 종가 = 수준 + 잡음, 다음 수준 = 수준 + 기울기 + 충격, 다음 기울기 = D + φ(기울기 − D) + 충격.
//! 기울기가 장기 평균 D로 되돌아가므로 먼 앞날의 범위가 터무니없이 넓어지지 않는다.
//! 모르는 값(수준, 기울기, 세 잡음의 크기, D, φ)을 하나로 정하지 않고 깁스 표본추출로 여러 벌 뽑아, 벌마다 앞날을 한 번씩
//! 이어 본다. 사전분포는 R 패키지 `bsts`의 `AddSemilocalLinearTrend` 기본값과 같다.
//!
//! 이 분포를 추세 없는 GARCH 시뮬레이션의 분포와 반씩 섞는다. BSTS는 최근 250일의 흔들림을 고르게 보고, GARCH는 요즘 얼마나
//! 흔들리는지를 본다. 섞는 방법은 순위가 같은 표본끼리 로그 가격을 평균하는 것이라, 모든 백분위가 두 예측의 한가운데가 된다.

use crate::garch;
use crate::montecarlo::{quantile, Rng, GARCH_DAYS};

/// 모형을 맞추는 최근 거래일 수
pub const TRAIN: usize = 250;
/// GARCH까지 맞추는 데 쓰는 최근 종가 수
pub const CLOSES: usize = GARCH_DAYS + 1;
/// 종가가 이보다 적으면 예측하지 않는다
pub const MIN_CLOSES: usize = 120;
/// [`Forecast::bands`]가 담는 백분위. 차례로 90%·80%·50% 범위의 아래쪽, 가운데 값, 위쪽
pub const QUANTILES: [f64; 7] = [0.05, 0.1, 0.25, 0.5, 0.75, 0.9, 0.95];
/// 표본추출을 따로따로 이만큼 돌려 합친다. 이웃한 표본끼리 닮아서, 한 번에 5000개만 뽑으면 난수 시드에 따라
/// 60일 뒤 가운데 값이 10%씩 달라지기도 했다
const CHAINS: u64 = 8;
const DRAWS: usize = 11_000;
/// 시작값의 영향이 남아 버리는 앞쪽 표본 수
const BURN: usize = 1000;
/// 이만큼마다 하나씩 앞날을 이어 본다
const THIN: usize = 10;
/// 충격 크기 사전분포의 추측값과 그 무게(자유도). 단위는 로그 종가의 표준편차. 관측 잡음의 추측값은 1
const GUESS: f64 = 0.01;
const GUESS_DF: f64 = 0.01;
/// 관측 잡음과 충격의 상한
const MAX_NOISE: f64 = 1.2;
const MAX_SHOCK: f64 = 1.0;

/// 마지막 종가를 1로 본 배수로 나타낸 예측 분포
#[derive(Clone, Debug, PartialEq)]
pub struct Forecast {
    /// 0일(지금)부터 마지막 날까지의 백분위
    pub bands: Vec<[f64; 7]>,
    /// 마지막 날의 표본 (오름차순)
    pub finals: Vec<f64>,
    /// GARCH를 섞었는지. 종가가 [`garch::MIN_RETURNS`]개를 넘지 않거나 맞출 수 없으면 BSTS만 쓴다
    pub mixed: bool,
}

impl Forecast {
    /// 마지막 날에 `m`배보다 높을 확률 (0~1)
    pub fn above(&self, m: f64) -> f64 {
        1.0 - self.finals.partition_point(|x| *x <= m) as f64 / self.finals.len() as f64
    }
}

/// (수준, 기울기)의 정규분포: 평균과 공분산(수준 분산, 공분산, 기울기 분산)
#[derive(Clone, Copy)]
struct State {
    m: [f64; 2],
    p: [f64; 3],
}

impl State {
    /// `h · 상태 + 잡음(분산 v) = z`를 보고 고친 분포
    fn observe(&self, h: [f64; 2], z: f64, v: f64) -> State {
        let ([m0, m1], [a, b, c]) = (self.m, self.p);
        let ph = [a * h[0] + b * h[1], b * h[0] + c * h[1]];
        let f = h[0] * ph[0] + h[1] * ph[1] + v;
        if f <= 0.0 {
            return *self;
        }
        let e = (z - h[0] * m0 - h[1] * m1) / f;
        State {
            m: [m0 + ph[0] * e, m1 + ph[1] * e],
            p: [(a - ph[0] * ph[0] / f).max(0.0), b - ph[0] * ph[1] / f, (c - ph[1] * ph[1] / f).max(0.0)],
        }
    }

    fn draw(&self, rng: &mut Rng) -> [f64; 2] {
        let [a, b, c] = self.p;
        let (s, z0, z1) = (a.sqrt(), rng.normal(), rng.normal());
        let k = if s > 0.0 { b / s } else { 0.0 };
        [self.m[0] + s * z0, self.m[1] + k * z0 + (c - k * k).max(0.0).sqrt() * z1]
    }
}

/// 모르는 값 한 벌. 잡음은 분산
struct Params {
    noise: f64,
    level: f64,
    slope: f64,
    /// 기울기의 장기 평균 D와 되돌아가는 정도 φ
    mean: f64,
    phi: f64,
}

impl Params {
    fn next(&self, s: &State) -> State {
        let ([m0, m1], [a, b, c], phi) = (s.m, s.p, self.phi);
        State {
            m: [m0 + m1, self.mean + phi * (m1 - self.mean)],
            p: [a + 2.0 * b + c + self.level, phi * (b + c), phi * phi * c + self.slope],
        }
    }

    /// 날마다의 (수준, 기울기) 한 벌: 칼만 필터로 앞에서부터 훑고 뒤에서부터 뽑는다
    fn states(&self, y: &[f64], filtered: &mut Vec<State>, out: &mut [[f64; 2]], rng: &mut Rng) {
        filtered.clear();
        let mut s = State { m: [y[0], 0.0], p: [1.0, 0.0, 1.0] };
        for &z in y {
            s = s.observe([1.0, 0.0], z, self.noise);
            filtered.push(s);
            s = self.next(&s);
        }
        let last = y.len() - 1;
        out[last] = filtered[last].draw(rng);
        for t in (0..last).rev() {
            let [level, slope] = out[t + 1];
            out[t] = filtered[t]
                .observe([1.0, 1.0], level, self.level)
                .observe([0.0, self.phi], slope - self.mean * (1.0 - self.phi), self.slope)
                .draw(rng);
        }
    }

    /// 뽑아 둔 상태가 주어졌을 때의 나머지 값 한 벌
    fn update(&mut self, y: &[f64], x: &[[f64; 2]], rng: &mut Rng) {
        let n = y.len() as f64;
        let ss = |it: &mut dyn Iterator<Item = f64>| it.map(|e| e * e).sum::<f64>();
        self.noise = variance(n, ss(&mut y.iter().zip(x).map(|(y, s)| y - s[0])), 1.0, MAX_NOISE, rng);
        let steps = || x.windows(2).map(|w| (w[0], w[1]));
        self.level = variance(n - 1.0, ss(&mut steps().map(|(a, b)| b[0] - a[0] - a[1])), GUESS, MAX_SHOCK, rng);

        // D: 사전분포 N(0, 1)
        let (phi, k) = (self.phi, 1.0 - self.phi);
        let info = 1.0 + (n - 1.0) * k * k / self.slope;
        let sum: f64 = steps().map(|(a, b)| b[1] - phi * a[1]).sum();
        self.mean = k * sum / self.slope / info + rng.normal() / info.sqrt();

        // φ: 사전분포 N(0, 1)을 (-1, 1)로 자른 것
        let d = self.mean;
        let (mut xx, mut xy) = (0.0, 0.0);
        for (a, b) in steps() {
            xx += (a[1] - d).powi(2);
            xy += (a[1] - d) * (b[1] - d);
        }
        let info = 1.0 + xx / self.slope;
        let (m, sd) = (xy / self.slope / info, 1.0 / info.sqrt());
        // 오래 벗어나 있으면 앞의 값을 그대로 둔다
        if let Some(v) = (0..100).map(|_| m + sd * rng.normal()).find(|v| v.abs() < 1.0) {
            self.phi = v;
        }
        let phi = self.phi;
        let e = ss(&mut steps().map(|(a, b)| b[1] - d - phi * (a[1] - d)));
        self.slope = variance(n - 1.0, e, GUESS, MAX_SHOCK, rng);
    }
}

/// 감마분포 (마르살리아–창, `shape`는 1 이상)
fn gamma(shape: f64, rng: &mut Rng) -> f64 {
    let d = shape - 1.0 / 3.0;
    let c = 1.0 / (9.0 * d).sqrt();
    loop {
        let z = rng.normal();
        let v = (1.0 + c * z).powi(3);
        if v > 0.0 && rng.uniform().ln() < 0.5 * z * z + d - d * v + d * v.ln() {
            return d * v;
        }
    }
}

/// 잔차 `n`개의 제곱합이 `ss`, 사전분포의 추측값이 `guess`일 때의 분산 한 벌. 표준편차는 `max`를 넘지 않는다
fn variance(n: f64, ss: f64, guess: f64, max: f64, rng: &mut Rng) -> f64 {
    let (shape, rate) = ((n + GUESS_DF) / 2.0, (ss + GUESS_DF * guess * guess) / 2.0);
    let v = (0..100).map(|_| rate / gamma(shape, rng)).find(|v| *v <= max * max);
    v.unwrap_or(max * max)
}

/// 표본추출 한 줄기. 날마다의 가격 배수 표본을 돌려준다
fn chain(y: &[f64], sd: f64, days: usize, draws: usize, mut rng: Rng) -> Vec<Vec<f64>> {
    let now = y[y.len() - 1];
    let guess = GUESS * GUESS;
    let mut p = Params { noise: 1.0, level: guess, slope: guess, mean: 0.0, phi: 0.0 };
    let mut filtered = Vec::with_capacity(y.len());
    let mut x = vec![[0.0; 2]; y.len()];
    let mut ahead = vec![Vec::with_capacity((draws - BURN) / THIN); days];
    for i in 0..draws {
        p.states(y, &mut filtered, &mut x, &mut rng);
        p.update(y, &x, &mut rng);
        if i < BURN || i % THIN != 0 {
            continue;
        }
        let (noise, level, slope) = (p.noise.sqrt(), p.level.sqrt(), p.slope.sqrt());
        let [mut l, mut s] = x[y.len() - 1];
        for day in &mut ahead {
            l += s + level * rng.normal();
            s = p.mean + p.phi * (s - p.mean) + slope * rng.normal();
            let log = (l + noise * rng.normal() - now) * sd;
            day.push(log.clamp(-50.0, 50.0).exp());
        }
    }
    ahead
}

/// 첫 종가를 0으로 본 로그 종가. 야후의 수정 종가는 받을 때마다 천만분의 몇씩 달라진다. 그대로 쓰면 난수의 흐름이 바뀌어
/// 결과가 1%쯤 흔들리므로 0.01%에서 반올림한다
fn rounded_logs(closes: &[f64]) -> Vec<f64> {
    let first = closes[0].ln();
    closes.iter().map(|c| ((c.ln() - first) * 1e4).round() / 1e4).collect()
}

/// 추세 없는 GARCH로 앞날을 `n`번 이어 본 날마다의 가격 배수 표본. 하루 등락은 과거 등락을 그날의 변동성으로 나눈 것에서 뽑는다
fn garch_ahead(closes: &[f64], days: usize, n: usize, mut rng: Rng) -> Option<Vec<Vec<f64>>> {
    let closes = &closes[closes.len().saturating_sub(CLOSES)..];
    if closes.iter().any(|c| *c <= 0.0 || !c.is_finite()) {
        return None;
    }
    let returns: Vec<f64> = rounded_logs(closes).windows(2).map(|w| w[1] - w[0]).collect();
    let g = garch::fit(&returns)?;
    let z: Vec<f64> = returns.iter().zip(&g.vars).map(|(r, v)| r / v.sqrt()).collect();
    let m = z.iter().sum::<f64>() / z.len() as f64;
    let sd = (z.iter().map(|x| (x - m).powi(2)).sum::<f64>() / z.len() as f64).sqrt();
    let mut ahead = vec![Vec::with_capacity(n); days];
    for _ in 0..n {
        let (mut var, mut log) = (g.next, 0.0_f64);
        for day in &mut ahead {
            let e = var.sqrt() * (z[rng.index(z.len())] - m) / sd;
            log += e;
            var = g.step(var, e);
            day.push(log.clamp(-50.0, 50.0).exp());
        }
    }
    Some(ahead)
}

/// 종가(오래된 것이 먼저)로 앞으로 `days`거래일을 예측. BSTS는 최근 [`TRAIN`]개, GARCH는 [`CLOSES`]개까지 쓴다.
/// 종가가 모자라거나 움직이지 않았으면 None
pub fn forecast(closes: &[f64], days: usize, seed: u64) -> Option<Forecast> {
    sample(closes, days, seed, DRAWS)
}

fn sample(closes: &[f64], days: usize, seed: u64, draws: usize) -> Option<Forecast> {
    let all = closes;
    let closes = &all[all.len().saturating_sub(TRAIN)..];
    if closes.len() < MIN_CLOSES || days == 0 || closes.iter().any(|c| *c <= 0.0 || !c.is_finite()) {
        return None;
    }
    let logs = rounded_logs(closes);
    let n = logs.len() as f64;
    let mean = logs.iter().sum::<f64>() / n;
    let sd = (logs.iter().map(|x| (x - mean).powi(2)).sum::<f64>() / (n - 1.0)).sqrt();
    if sd < 1e-9 {
        return None;
    }
    // 첫 종가를 0, 표준편차를 1로 맞추면 종목이 달라도 사전분포가 같다
    let y: Vec<f64> = logs.iter().map(|x| x / sd).collect();
    let y = y.as_slice();
    let chains = std::thread::scope(|s| {
        let run: Vec<_> = (0..CHAINS)
            .map(|k| s.spawn(move || chain(y, sd, days, draws, Rng(Rng(seed ^ (k << 32)).next()))))
            .collect();
        run.into_iter().map(|h| h.join().ok()).collect::<Option<Vec<_>>>()
    })?;
    let mut ahead: Vec<Vec<f64>> = (0..days).map(|d| chains.iter().flat_map(|c| &c[d]).copied().collect()).collect();
    let other = garch_ahead(all, days, ahead[0].len(), Rng(Rng(seed ^ (CHAINS << 32)).next()));
    let mixed = other.is_some();
    let mut other = other.unwrap_or_default();
    let mut bands = vec![[1.0; 7]];
    for (i, day) in ahead.iter_mut().enumerate() {
        day.sort_unstable_by(f64::total_cmp);
        if let Some(o) = other.get_mut(i) {
            o.sort_unstable_by(f64::total_cmp);
            // 로그 가격의 평균
            day.iter_mut().zip(o.iter()).for_each(|(a, b)| *a = (*a * b).sqrt());
        }
        bands.push(QUANTILES.map(|q| quantile(day, q)));
    }
    Some(Forecast { bands, finals: ahead.pop()?, mixed })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 조금씩 오르며 흔들리는 로그 종가를 가진 200일
    fn closes() -> Vec<f64> {
        let mut x = 0.0;
        (0..200)
            .map(|i| {
                let j = (i * i) as f64;
                x += 0.02 * j.sin() + 0.001;
                100.0 * (x + 0.01 * (3.0 * j).cos()).exp()
            })
            .collect()
    }

    #[test]
    fn matches_r_bsts() {
        let f = forecast(&closes(), 60, 1).unwrap();
        // 같은 자료를 R bsts 0.9.11에 넣은 값 (시드 4개, 표본 40,000개)
        for (day, want) in [
            (1, [0.975, 0.98, 0.99, 1.001, 1.012, 1.022, 1.028]),
            (20, [0.907, 0.931, 0.973, 1.02, 1.072, 1.119, 1.149]),
            (60, [0.851, 0.895, 0.972, 1.064, 1.164, 1.264, 1.331]),
        ] {
            for (got, want) in f.bands[day].iter().zip(want) {
                assert!((got - want).abs() < 0.015, "{day}일: {:?}", f.bands[day]);
            }
        }
        assert_eq!((f.bands.len(), f.bands[0]), (61, [1.0; 7]));
        assert_eq!(f.finals.len(), CHAINS as usize * (DRAWS - BURN) / THIN);
        assert!((f.above(f.bands[60][5]) - 0.1).abs() < 0.01);
    }

    #[test]
    fn same_input_same_result() {
        let quick = |cs: &[f64], days, seed| sample(cs, days, seed, BURN + 200);
        let cs = closes();
        let a = quick(&cs, 5, 1).unwrap();
        assert_eq!(a, quick(&cs, 5, 1).unwrap());
        assert_ne!(a.finals, quick(&cs, 5, 2).unwrap().finals);
        // 받을 때마다 생기는 아주 작은 차이는 결과를 바꾸지 않는다
        let noisy: Vec<f64> = cs.iter().enumerate().map(|(i, c)| c * (1.0 + 1e-7 * (i % 3) as f64)).collect();
        assert_eq!(a, quick(&noisy, 5, 1).unwrap());
        // GARCH를 섞지 않는 길이면 250일보다 오래된 종가는 쓰지 않는다
        let long: Vec<f64> = (0..100).map(|i| 900.0 + i as f64).chain((0..250).map(|i| cs[i % 200])).collect();
        assert_eq!(quick(&long, 1, 1), quick(&long[100..], 1, 1));
    }

    /// 끝의 `tail`일만 하루 등락이 `k`배인 800일
    fn wavy(tail: usize, k: f64) -> Vec<f64> {
        let mut rng = Rng(3);
        let mut x = 0.0;
        (0..800)
            .map(|i| {
                x += 0.01 * rng.normal() * if i >= 800 - tail { k } else { 1.0 };
                100.0 * f64::exp(x)
            })
            .collect()
    }

    #[test]
    fn mixes_halfway_between_bsts_and_garch() {
        let cs = wavy(0, 1.0);
        let run = |cs: &[f64]| sample(cs, 20, 1, BURN + 2000).unwrap();
        let (both, bsts) = (run(&cs), run(&cs[300..]));
        assert!(both.mixed && !bsts.mixed);
        let mut g = garch_ahead(&cs, 20, 20_000, Rng(9)).unwrap().pop().unwrap();
        g.sort_unstable_by(f64::total_cmp);
        for (k, q) in QUANTILES.iter().enumerate() {
            let want = (bsts.bands[20][k] * quantile(&g, *q)).sqrt();
            assert!((both.bands[20][k] / want - 1.0).abs() < 0.01, "{q}: {} {want}", both.bands[20][k]);
        }
        assert!((quantile(&g, 0.5) - 1.0).abs() < 0.01, "추세가 없다");
        // 751개보다 오래된 종가는 쓰지 않는다
        assert_eq!(both, run(&cs[800 - CLOSES..]));
        // 받을 때마다 생기는 아주 작은 차이로 GARCH 쪽 결과가 눈에 띄게 달라지지 않는다
        let noisy: Vec<f64> = cs.iter().enumerate().map(|(i, c)| c * (1.0 + 1e-7 * (i % 3) as f64)).collect();
        let mut n = garch_ahead(&noisy, 20, 20_000, Rng(9)).unwrap().pop().unwrap();
        n.sort_unstable_by(f64::total_cmp);
        assert!(QUANTILES.iter().all(|q| (quantile(&n, *q) / quantile(&g, *q) - 1.0).abs() < 0.002));
    }

    #[test]
    fn garch_widens_after_turbulence() {
        let width = |cs: &[f64]| {
            let mut g = garch_ahead(cs, 20, 5000, Rng(9)).unwrap().pop().unwrap();
            g.sort_unstable_by(f64::total_cmp);
            (quantile(&g, 0.95) / quantile(&g, 0.05)).ln()
        };
        assert!(width(&wavy(15, 3.0)) > 1.5 * width(&wavy(0, 1.0)));
    }

    #[test]
    fn refuses_short_flat_or_broken_prices() {
        let cs = closes();
        assert!(forecast(&cs[..MIN_CLOSES - 1], 5, 1).is_none());
        assert!(forecast(&[100.0; 200], 5, 1).is_none());
        assert!(forecast(&cs, 0, 1).is_none());
        assert!(forecast(&[&cs[..], &[0.0]].concat(), 5, 1).is_none());
    }
}
