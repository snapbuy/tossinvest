//! 상관계수가 높은 종목끼리 묶기 (`toss-ticker corl`의 표 순서와 묶음 목록)
//!
//! 평균 연결 계층적 군집화(average linkage): 한 종목씩 따로 시작해, 서로 다른 묶음의 종목끼리 잰 상관계수 평균이
//! 가장 높은 두 묶음을 [`MIN_CORR`] 밑으로 내려갈 때까지 합친다. 난수를 쓰지 않아 같은 입력이면 결과가 늘 같다.

/// 두 묶음을 합치는 평균 상관계수의 하한
pub const MIN_CORR: f64 = 0.5;

/// 상관계수 행렬 → 묶음(행 번호들). 2종목 이상인 묶음이 먼저, 그 안팎의 순서는 입력 순서를 따른다.
/// 상관계수가 없는 칸(변동이 없는 종목)은 0으로 본다
pub fn groups(corr: &[Vec<Option<f64>>]) -> Vec<Vec<usize>> {
    let mut groups: Vec<Vec<usize>> = (0..corr.len()).map(|i| vec![i]).collect();
    // 묶음 사이 상관계수의 합. 묶음을 합치면 행과 열을 더하면 된다
    let mut sum: Vec<Vec<f64>> = corr.iter().map(|r| r.iter().map(|v| v.unwrap_or(0.0)).collect()).collect();
    loop {
        let mut best: Option<(f64, usize, usize)> = None;
        for i in 0..groups.len() {
            for j in i + 1..groups.len() {
                let mean = sum[i][j] / (groups[i].len() * groups[j].len()) as f64;
                if mean >= MIN_CORR && best.is_none_or(|(b, ..)| mean > b) {
                    best = Some((mean, i, j));
                }
            }
        }
        let Some((_, i, j)) = best else { break };
        let merged = groups.remove(j);
        groups[i].extend(merged);
        let row = sum.remove(j);
        sum[i].iter_mut().zip(row).for_each(|(a, b)| *a += b);
        for r in &mut sum {
            let v = r.remove(j);
            r[i] += v;
        }
    }
    groups.iter_mut().for_each(|g| g.sort_unstable());
    groups.sort_by_key(|g| (g.len() == 1, g[0]));
    groups
}

/// 묶음 안 종목끼리의 상관계수 평균
pub fn mean_corr(g: &[usize], corr: &[Vec<Option<f64>>]) -> f64 {
    let pairs = g.iter().enumerate().flat_map(|(k, &i)| g[k + 1..].iter().map(move |&j| (i, j)));
    let v: Vec<f64> = pairs.map(|(i, j)| corr[i][j].unwrap_or(0.0)).collect();
    v.iter().sum::<f64>() / v.len() as f64
}

#[cfg(test)]
mod tests {
    use super::*;

    fn corr(rows: &[&[f64]]) -> Vec<Vec<Option<f64>>> {
        rows.iter().map(|r| r.iter().map(|&v| Some(v)).collect()).collect()
    }

    #[test]
    fn groups_by_average_correlation() {
        // 0·2, 1·4가 짝이고 3은 어디에도 안 붙는다. 음의 상관은 묶지 않는다
        let c = corr(&[
            &[1.0, 0.1, 0.8, 0.2, 0.1],
            &[0.1, 1.0, 0.2, -0.9, 0.7],
            &[0.8, 0.2, 1.0, 0.3, 0.0],
            &[0.2, -0.9, 0.3, 1.0, 0.1],
            &[0.1, 0.7, 0.0, 0.1, 1.0],
        ]);
        assert_eq!(groups(&c), [vec![0, 2], vec![1, 4], vec![3]]);
        // 묶이지 않은 종목은 입력에서 앞에 있어도 뒤로 간다
        let c = corr(&[&[1.0, 0.0, 0.0], &[0.0, 1.0, 0.5], &[0.0, 0.5, 1.0]]);
        assert_eq!(groups(&c), [vec![1, 2], vec![0]]);
    }

    #[test]
    fn joins_on_the_mean_not_on_a_single_pair() {
        // 1은 0·2와 모두 가깝지만 0과 2는 무관: 먼저 0·1이 묶이면 2와의 평균은 (0+0.8)/2 = 0.4라 합치지 않는다
        let c = corr(&[&[1.0, 0.9, 0.0], &[0.9, 1.0, 0.8], &[0.0, 0.8, 1.0]]);
        assert_eq!(groups(&c), [vec![0, 1], vec![2]]);
        // 평균이 (0.3+0.8)/2 = 0.55면 합친다
        let c = corr(&[&[1.0, 0.9, 0.3], &[0.9, 1.0, 0.8], &[0.3, 0.8, 1.0]]);
        assert_eq!(groups(&c), [vec![0, 1, 2]]);
        assert!((mean_corr(&[0, 1, 2], &c) - 2.0 / 3.0).abs() < 1e-12);
    }

    #[test]
    fn undefined_correlation_stays_alone() {
        let c = vec![vec![None, None, None], vec![None, Some(1.0), Some(0.9)], vec![None, Some(0.9), Some(1.0)]];
        assert_eq!(groups(&c), [vec![1, 2], vec![0]]);
        assert!(groups(&[]).is_empty());
    }
}
