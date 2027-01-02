//! 주가 예측: 베이지안 구조적 시계열(BSTS)의 반국소 선형 추세 모형으로 앞으로의 가격 분포를 구한다
//!
//! 로그 종가 = 수준 + 잡음, 다음 수준 = 수준 + 기울기 + 충격, 다음 기울기 = D + φ(기울기 − D) + 충격.
//! 기울기가 장기 평균 D로 되돌아가므로 먼 앞날의 범위가 터무니없이 넓어지지 않는다.
//! 모르는 값(수준, 기울기, 세 잡음의 크기, D, φ)을 하나로 정하지 않고 깁스 표본추출로 여러 벌 뽑아, 벌마다 앞날을 한 번씩
//! 이어 본다. 사전분포는 R 패키지 `bsts`의 `AddSemilocalLinearTrend` 기본값과 같다.
//!
//! 이 분포를 추세 없는 GARCH 시뮬레이션의 분포와 반씩 섞는다. BSTS는 최근 250일의 흔들림을 고르게 보고, GARCH는 요즘 얼마나
//! 흔들리는지를 본다. 섞는 방법은 순위가 같은 표본끼리 로그 가격을 평균하는 것이라, 모든 백분위가 두 예측의 한가운데가 된다.
//!
//! 장중에는 현재가만 계속 바뀐다. 그때마다 깁스 표본추출을 다시 돌리면 1초쯤 걸리고 난수 때문에 범위가 1~2%씩 떨린다.
//! 그래서 마지막 가격 전까지의 종가로 [`Model`]을 한 번 만들고, 마지막 가격은 [`Model::at`]에서 반영한다. 모르는 값 한 벌마다
//! 마지막 가격이 나올 법한 정도로 무게를 주고(중요도 표본추출) 수준과 기울기를 칼만 필터로 한 걸음 고친다. 난수는 늘 같은 것을
//! 쓰므로 가격이 조금 움직이면 범위도 조금만 움직인다.

use crate::garch::{self, Garch};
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
/// 마지막 가격으로 무게를 준 뒤에도 실제로 쓰여야 하는 표본의 비율
const MIN_EFFECTIVE: f64 = 0.1;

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
#[derive(Clone, Copy)]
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

/// 표본추출 한 줄기. 모르는 값 한 벌과, 그 값으로 본 `y` 다음 날의 (수준, 기울기)
fn chain(y: &[f64], draws: usize, mut rng: Rng) -> Vec<(Params, State)> {
    let guess = GUESS * GUESS;
    let mut p = Params { noise: 1.0, level: guess, slope: guess, mean: 0.0, phi: 0.0 };
    let mut filtered = Vec::with_capacity(y.len());
    let mut x = vec![[0.0; 2]; y.len()];
    let mut out = Vec::with_capacity((draws - BURN) / THIN);
    for i in 0..draws {
        p.states(y, &mut filtered, &mut x, &mut rng);
        if i >= BURN && i % THIN == 0 {
            out.push((p, p.next(&filtered[y.len() - 1])));
        }
        p.update(y, &x, &mut rng);
    }
    out
}

/// 로그 무게 → 합이 1인 무게. 평소와 아주 다른 가격이면 몇 벌에만 무게가 몰리므로, 실제로 쓰이는 표본 수가
/// [`MIN_EFFECTIVE`] 이상이 되게 무게 차이를 줄인다
fn weights(logs: &[f64]) -> Vec<f64> {
    let max = logs.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let at = |k: f64| {
        let w: Vec<f64> = logs.iter().map(|l| (k * (l - max)).exp()).collect();
        let sum: f64 = w.iter().sum();
        w.into_iter().map(|x| x / sum).collect::<Vec<_>>()
    };
    let enough = |w: &[f64]| 1.0 / w.iter().map(|x| x * x).sum::<f64>() >= MIN_EFFECTIVE * w.len() as f64;
    let full = at(1.0);
    if enough(&full) {
        return full;
    }
    let (mut lo, mut hi) = (0.0, 1.0);
    for _ in 0..20 {
        let mid = (lo + hi) / 2.0;
        if enough(&at(mid)) {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    at(lo)
}

/// 무게 있는 표본을 정렬해, 무게가 같은 표본 `len`개로 바꾼다 (사이는 직선으로 이음)
fn even(mut v: Vec<(f64, f64)>) -> Vec<f64> {
    v.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
    let n = v.len();
    // (누적 무게의 가운데, 값)
    let mut sum = 0.0;
    for x in &mut v {
        let w = x.1;
        x.1 = sum + w / 2.0;
        sum += w;
    }
    let mut i = 0;
    (0..n)
        .map(|k| {
            let q = (k as f64 + 0.5) / n as f64 * sum;
            while i < n && v[i].1 < q {
                i += 1;
            }
            match i {
                0 => v[0].0,
                i if i == n => v[n - 1].0,
                i => {
                    let ((a, qa), (b, qb)) = (v[i - 1], v[i]);
                    if qb > qa {
                        a + (b - a) * (q - qa) / (qb - qa)
                    } else {
                        b
                    }
                }
            }
        })
        .collect()
}

/// 첫 종가를 0으로 본 로그 종가. 야후의 수정 종가는 받을 때마다 천만분의 몇씩 달라진다. 그대로 쓰면 난수의 흐름이 바뀌어
/// 결과가 1%쯤 흔들리므로 0.01%에서 반올림한다
fn rounded_logs(closes: &[f64]) -> Vec<f64> {
    let first = closes[0].ln();
    closes.iter().map(|c| ((c.ln() - first) * 1e4).round() / 1e4).collect()
}

/// 추세 없는 GARCH. 하루 등락은 과거 등락을 그날의 변동성으로 나눠 평균 0, 표준편차 1로 맞춘 것에서 뽑는다
struct Turbulence {
    garch: Garch,
    z: Vec<f64>,
}

impl Turbulence {
    fn fit(closes: &[f64]) -> Option<Self> {
        if closes.iter().any(|c| *c <= 0.0 || !c.is_finite()) {
            return None;
        }
        let returns: Vec<f64> = rounded_logs(closes).windows(2).map(|w| w[1] - w[0]).collect();
        let garch = garch::fit(&returns)?;
        let z: Vec<f64> = returns.iter().zip(&garch.vars).map(|(r, v)| r / v.sqrt()).collect();
        let m = z.iter().sum::<f64>() / z.len() as f64;
        let sd = (z.iter().map(|x| (x - m).powi(2)).sum::<f64>() / z.len() as f64).sqrt();
        Some(Turbulence { garch, z: z.iter().map(|x| (x - m) / sd).collect() })
    }

    /// 마지막 등락이 `last`일 때 날마다의 로그 등락 표본 `n`개씩
    fn ahead(&self, last: f64, days: usize, n: usize, mut rng: Rng) -> Vec<Vec<f64>> {
        let start = self.garch.step(self.garch.next, last);
        let mut ahead = vec![Vec::with_capacity(n); days];
        for _ in 0..n {
            let (mut var, mut log) = (start, 0.0_f64);
            for day in &mut ahead {
                let e = var.sqrt() * self.z[rng.index(self.z.len())];
                log += e;
                var = self.garch.step(var, e);
                day.push(log.clamp(-50.0, 50.0));
            }
        }
        ahead
    }
}

/// 마지막 가격 전까지의 종가로 맞춰 둔 모형. 마지막 가격을 바꿔 가며 [`Model::at`]을 부른다
pub struct Model {
    draws: Vec<(Params, State)>,
    /// BSTS에 쓴 첫 종가와 마지막 종가의 로그, 로그 종가의 표준편차
    first: f64,
    last: f64,
    sd: f64,
    garch: Option<Turbulence>,
    seed: u64,
}

impl Model {
    /// `past`는 마지막 가격을 뺀 종가 (오래된 것이 먼저). BSTS는 최근 [`TRAIN`]개, GARCH는 [`CLOSES`]개까지 (마지막 가격 포함) 쓴다.
    /// 종가가 모자라거나 움직이지 않았으면 None
    pub fn fit(past: &[f64], seed: u64) -> Option<Self> {
        Self::fit_with(past, seed, DRAWS)
    }

    fn fit_with(past: &[f64], seed: u64, draws: usize) -> Option<Self> {
        let closes = &past[past.len().saturating_sub(TRAIN - 1)..];
        if closes.len() + 1 < MIN_CLOSES || closes.iter().any(|c| *c <= 0.0 || !c.is_finite()) {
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
            let run: Vec<_> =
                (0..CHAINS).map(|k| s.spawn(move || chain(y, draws, Rng(Rng(seed ^ (k << 32)).next())))).collect();
            run.into_iter().map(|h| h.join().ok()).collect::<Option<Vec<_>>>()
        })?;
        Some(Model {
            draws: chains.concat(),
            first: closes[0].ln(),
            last: logs[logs.len() - 1],
            sd,
            garch: Turbulence::fit(&past[past.len().saturating_sub(CLOSES - 1)..]),
            seed,
        })
    }

    /// 마지막 가격이 `price`일 때 앞으로 `days`거래일의 예측. 가격이 0 이하이거나 `days`가 0이면 None
    pub fn at(&self, price: f64, days: usize) -> Option<Forecast> {
        if price <= 0.0 || !price.is_finite() || days == 0 {
            return None;
        }
        // 종가와 같은 단위로 반올림한다 (rounded_logs)
        let log = ((price.ln() - self.first) * 1e4).round() / 1e4;
        let now = log / self.sd;
        let fit = |(p, s): &(Params, State)| {
            let v = s.p[0] + p.noise;
            -0.5 * (v.ln() + (now - s.m[0]).powi(2) / v)
        };
        let weights = weights(&self.draws.iter().map(fit).collect::<Vec<_>>());
        let mut rng = Rng(Rng(self.seed ^ ((CHAINS + 1) << 32)).next());
        let mut ahead = vec![Vec::with_capacity(self.draws.len()); days];
        for ((p, s), w) in self.draws.iter().zip(weights) {
            let (noise, level, slope) = (p.noise.sqrt(), p.level.sqrt(), p.slope.sqrt());
            let [mut l, mut b] = s.observe([1.0, 0.0], now, p.noise).draw(&mut rng);
            for day in &mut ahead {
                l += b + level * rng.normal();
                b = p.mean + p.phi * (b - p.mean) + slope * rng.normal();
                day.push((((l + noise * rng.normal() - now) * self.sd).clamp(-50.0, 50.0), w));
            }
        }
        let mut ahead: Vec<Vec<f64>> = ahead.into_iter().map(even).collect();
        if let Some(g) = &self.garch {
            let rng = Rng(Rng(self.seed ^ (CHAINS << 32)).next());
            for (day, mut o) in ahead.iter_mut().zip(g.ahead(log - self.last, days, self.draws.len(), rng)) {
                o.sort_unstable_by(f64::total_cmp);
                day.iter_mut().zip(o).for_each(|(a, b)| *a = (*a + b) / 2.0);
            }
        }
        let mut bands = vec![[1.0; 7]];
        for day in &mut ahead {
            day.iter_mut().for_each(|x| *x = x.exp());
            bands.push(QUANTILES.map(|q| quantile(day, q)));
        }
        Some(Forecast { bands, finals: ahead.pop()?, mixed: self.garch.is_some() })
    }
}

/// 종가(오래된 것이 먼저, 마지막이 현재가)로 앞으로 `days`거래일을 예측. 종가가 모자라거나 움직이지 않았으면 None
pub fn forecast(closes: &[f64], days: usize, seed: u64) -> Option<Forecast> {
    sample(closes, days, seed, DRAWS)
}

fn sample(closes: &[f64], days: usize, seed: u64, draws: usize) -> Option<Forecast> {
    let (price, past) = closes.split_last()?;
    Model::fit_with(past, seed, draws)?.at(*price, days)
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

    #[test]
    fn small_price_moves_change_the_range_smoothly() {
        let cs = closes();
        let (now, past) = cs.split_last().unwrap();
        let m = Model::fit_with(past, 1, BURN + 2000).unwrap();
        let at = |k: f64| m.at(now * k, 20).unwrap().bands[20];
        for (a, b) in at(1.0).iter().zip(at(1.0005)) {
            assert!((a / b - 1.0).abs() < 0.003, "{a} {b}");
        }
        assert_eq!(m.at(*now, 20), sample(&cs, 20, 1, BURN + 2000));
        assert!(m.at(0.0, 20).is_none() && m.at(f64::NAN, 20).is_none() && m.at(*now, 0).is_none());
    }

    #[test]
    fn a_jump_still_uses_many_samples_and_widens_the_range() {
        let w = weights(&(0..1000).map(|i| -(i as f64)).collect::<Vec<_>>());
        let used = 1.0 / w.iter().map(|x| x * x).sum::<f64>();
        assert!((used - 100.0).abs() < 1.0 && (w.iter().sum::<f64>() - 1.0).abs() < 1e-9, "{used}");
        // 무게가 같으면 정렬만 한다
        assert_eq!(even(vec![(3.0, 0.5), (1.0, 0.5)]), [1.0, 3.0]);
        let cs = closes();
        let (now, past) = cs.split_last().unwrap();
        let m = Model::fit_with(past, 1, BURN + 2000).unwrap();
        let width = |k: f64| m.at(now * k, 5).map(|f| f.bands[5][6] / f.bands[5][0]).unwrap();
        assert!(width(1.3) > width(1.0), "{} {}", width(1.3), width(1.0));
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

    /// GARCH만으로 본 20일 뒤의 가격 배수 (오름차순)
    fn garch_last(cs: &[f64], n: usize) -> Vec<f64> {
        let (now, past) = cs.split_last().unwrap();
        let g = Turbulence::fit(past).unwrap();
        let mut v = g.ahead((now / past[past.len() - 1]).ln(), 20, n, Rng(9)).pop().unwrap();
        v.sort_unstable_by(f64::total_cmp);
        v.iter().map(|x| x.exp()).collect()
    }

    #[test]
    fn mixes_halfway_between_bsts_and_garch() {
        let cs = wavy(0, 1.0);
        let run = |cs: &[f64]| sample(cs, 20, 1, BURN + 2000).unwrap();
        let (both, bsts) = (run(&cs), run(&cs[300..]));
        assert!(both.mixed && !bsts.mixed);
        let g = garch_last(&cs, 20_000);
        for (k, q) in QUANTILES.iter().enumerate() {
            let want = (bsts.bands[20][k] * quantile(&g, *q)).sqrt();
            assert!((both.bands[20][k] / want - 1.0).abs() < 0.01, "{q}: {} {want}", both.bands[20][k]);
        }
        assert!((quantile(&g, 0.5) - 1.0).abs() < 0.01, "추세가 없다");
        // 751개보다 오래된 종가는 쓰지 않는다
        assert_eq!(both, run(&cs[800 - CLOSES..]));
        // 받을 때마다 생기는 아주 작은 차이로 GARCH 쪽 결과가 눈에 띄게 달라지지 않는다
        let noisy: Vec<f64> = cs.iter().enumerate().map(|(i, c)| c * (1.0 + 1e-7 * (i % 3) as f64)).collect();
        let n = garch_last(&noisy, 20_000);
        assert!(QUANTILES.iter().all(|q| (quantile(&n, *q) / quantile(&g, *q) - 1.0).abs() < 0.002));
    }

    #[test]
    fn garch_widens_after_turbulence() {
        let width = |cs: &[f64]| {
            let g = garch_last(cs, 5000);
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
