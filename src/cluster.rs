//! 상관계수가 높은 종목끼리 묶기 (`toss-ticker corl`의 표 순서와 묶음 목록)
//!
//! 평균 연결 계층적 군집화(average linkage): 한 종목씩 따로 시작해, 서로 다른 묶음의 종목끼리 잰 상관계수 평균이
//! 가장 높은 두 묶음을 [`MIN_CORR`] 밑으로 내려갈 때까지 합친다. 난수를 쓰지 않아 같은 입력이면 결과가 늘 같다.

use std::collections::HashMap;

use toss_ticker::sml::render::padr;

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
fn mean_corr(g: &[usize], corr: &[Vec<Option<f64>>]) -> f64 {
    let pairs = g.iter().enumerate().flat_map(|(k, &i)| g[k + 1..].iter().map(move |&j| (i, j)));
    let v: Vec<f64> = pairs.map(|(i, j)| corr[i][j].unwrap_or(0.0)).collect();
    v.iter().sum::<f64>() / v.len() as f64
}

/// 표 아래에 붙일 묶음 목록. 종목 이름이 길게 이어지면 `width`에 맞춰 줄을 바꾼다
pub fn render(
    groups: &[Vec<usize>],
    corr: &[Vec<Option<f64>>],
    codes: &[&str],
    names: &HashMap<String, String>,
    width: usize,
    color: bool,
) -> String {
    let col = |c: &'static str| if color { c } else { "" };
    let (b, d, r) = (col("\x1b[1m"), col("\x1b[2m"), col("\x1b[0m"));
    let label = |i: usize| names.get(codes[i]).map(|s| s.trim()).filter(|s| !s.is_empty()).unwrap_or(codes[i]);
    let (many, single): (Vec<&Vec<usize>>, Vec<&Vec<usize>>) = groups.iter().partition(|g| g.len() > 1);
    let mut out = format!("\n{b}같이 움직이는 묶음{r}  {d}평균 상관계수 {MIN_CORR} 이상끼리, 괄호는 묶음 안 평균{r}\n");
    if many.is_empty() {
        return out + "  없음\n";
    }
    for (k, g) in many.iter().enumerate() {
        let labels: Vec<&str> = g.iter().map(|&i| label(i)).collect();
        out += &wrap(&format!("{:>3}. ({:.2}) ", k + 1, mean_corr(g, corr)), &labels, width);
    }
    if !single.is_empty() {
        let labels: Vec<&str> = single.iter().map(|g| label(g[0])).collect();
        out += &wrap("  묶이지 않음: ", &labels, width);
    }
    out
}

/// 터미널에서 차지하는 칸 수 (한글은 2칸)
fn cells(s: &str) -> usize {
    // padr는 모자란 만큼만 공백을 붙이므로, 넉넉한 폭에서 붙은 공백 수를 빼면 표시 폭이 된다
    let full = s.len() + 1;
    full - (padr(s, full).len() - s.len())
}

/// 머리말 뒤에 이름들을 쉼표로 잇고, 폭을 넘으면 머리말 너비만큼 들여 다음 줄로 넘긴다
fn wrap(head: &str, labels: &[&str], width: usize) -> String {
    let indent = cells(head);
    let (mut out, mut used) = (head.to_string(), indent);
    for (k, l) in labels.iter().enumerate() {
        let item = if k + 1 < labels.len() { format!("{l}, ") } else { l.to_string() };
        let w = cells(item.trim_end());
        if k > 0 && used + w > width {
            out = out.trim_end().to_string() + "\n" + &" ".repeat(indent);
            used = indent;
        }
        used += cells(&item);
        out += &item;
    }
    out + "\n"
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

    #[test]
    fn list_wraps_and_falls_back_to_codes() {
        let c = corr(&[&[1.0, 0.9, 0.0], &[0.9, 1.0, 0.0], &[0.0, 0.0, 1.0]]);
        let names = HashMap::from([("005930".to_string(), "삼성전자".to_string())]);
        let codes = ["005930", "NVDA", "KO"];
        let t = render(&groups(&c), &c, &codes, &names, usize::MAX, false);
        assert!(t.contains("  1. (0.90) 삼성전자, NVDA\n") && t.contains("묶이지 않음: KO\n"), "{t}");
        // 머리말 12칸 + 삼성전자 8칸 + 쉼표 1칸 = 21칸에 딱 맞고, NVDA는 다음 줄
        assert_eq!(wrap("  1. (0.90) ", &["삼성전자", "NVDA"], 21), "  1. (0.90) 삼성전자,\n            NVDA\n");
        let alone = corr(&[&[1.0, 0.1], &[0.1, 1.0]]);
        assert!(render(&groups(&alone), &alone, &codes[..2], &names, 80, false).ends_with("  없음\n"));
    }
}
