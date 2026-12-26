//! 상관계수가 높은 종목끼리 묶은 목록 그리기 (`toss-ticker corl`). 묶는 계산은 `tossinvest-analytics`의 `cluster`

use std::collections::HashMap;

use toss_ticker::text::vis_w;
pub use tossinvest_analytics::cluster::groups;
use tossinvest_analytics::cluster::{mean_corr, MIN_CORR};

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

/// 머리말 뒤에 이름들을 쉼표로 잇고, 폭을 넘으면 머리말 너비만큼 들여 다음 줄로 넘긴다
fn wrap(head: &str, labels: &[&str], width: usize) -> String {
    let indent = vis_w(head);
    let (mut out, mut used) = (head.to_string(), indent);
    for (k, l) in labels.iter().enumerate() {
        let item = if k + 1 < labels.len() { format!("{l}, ") } else { l.to_string() };
        let w = vis_w(item.trim_end());
        if k > 0 && used + w > width {
            out = out.trim_end().to_string() + "\n" + &" ".repeat(indent);
            used = indent;
        }
        used += vis_w(&item);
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
