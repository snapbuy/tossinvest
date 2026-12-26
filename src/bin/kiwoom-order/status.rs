//! `kiwoom-order status`: 예수금·보유종목·평가손익·당일 실현손익·미체결 (국내 + 미국)
//! `kiwoom-order balance`: 그중 예수금·보유종목·평가손익만
//!
//! 쓰는 TR:
//!   - 국내 `/api/dostk/acnt`: `ka00001` 계좌번호, `kt00001` 예수금, `kt00018` 평가잔고, `ka10075` 미체결,
//!     `ka10074` 당일 실현손익 합계, `ka10072` 종목별
//!   - 미국 `/api/us/acnt`: `ust21110` 외화예수금, `ust21070` 잔고, `ust21050` 미체결, `ust21630` 당일 실현손익
//!
//! 한 조회가 실패해도 나머지는 보여 준다. 실패한 칸은 0이나 '없음'이 아니라 실패 이유를 적는다.

use std::io::IsTerminal;

use anyhow::{bail, Result};
use serde_json::{json, Value};
use tossinvest_brokers::kiwoom::TokenManager;
use tossinvest_tui::book_box::{fmt_qty, now_hms, BOLD, DIM, RST};
use tossinvest_tui::text::{clip, pad, rpad};

use crate::api::{
    kr_cash, kr_code, kr_holdings, kr_open, kr_realized, kr_realized_rows, money, num, query, text, us_cash,
    us_holdings, us_open, us_realized, KR_ACNT,
};

/// 조회 결과. 실패한 것은 이유를 그대로 둔다
struct Account {
    number: Result<Value>,
    kr_cash: Result<Value>,
    kr_holdings: Result<Value>,
    us_cash: Result<Value>,
    us_holdings: Result<Value>,
    /// `balance`는 조회하지 않음
    today: Option<Today>,
}

/// 당일 실현손익과 미체결
struct Today {
    kr_open: Result<Value>,
    kr_realized: Result<Value>,
    kr_realized_rows: Result<Value>,
    us_open: Result<Value>,
    us_realized: Result<Value>,
}

async fn fetch(t: &TokenManager, with_today: bool) -> Account {
    Account {
        number: query(t, "ka00001", KR_ACNT, json!({}), "").await,
        kr_cash: kr_cash(t).await,
        kr_holdings: kr_holdings(t).await,
        us_cash: us_cash(t).await,
        us_holdings: us_holdings(t).await,
        today: if with_today { Some(fetch_today(t).await) } else { None },
    }
}

async fn fetch_today(t: &TokenManager) -> Today {
    Today {
        kr_open: kr_open(t).await,
        kr_realized: kr_realized(t).await,
        kr_realized_rows: kr_realized_rows(t).await,
        us_open: us_open(t).await,
        us_realized: us_realized(t).await,
    }
}

// ───────────────────────── 화면 ─────────────────────────

/// 계좌번호 가운데를 가림: "1234567890" → "1234****90"
fn mask(acct: &str) -> String {
    let c: Vec<char> = acct.trim().chars().collect();
    if c.len() < 8 {
        return "****".into();
    }
    let (head, tail): (String, String) = (c[..4].iter().collect(), c[c.len() - 2..].iter().collect());
    format!("{head}{}{tail}", "*".repeat(c.len() - 6))
}

/// 국내(원)와 미국(달러) 응답의 필드 이름 차이
struct Market {
    usd: bool,
    rows: &'static str,
    /// 합계: 매입, 평가, 손익, 수익률
    totals: [&'static str; 4],
    name: &'static str,
    /// 종목: 수량, 매입가, 현재가, 평가금액, 손익, 수익률
    cols: [&'static str; 6],
}

const KR: Market = Market {
    usd: false,
    rows: "acnt_evlt_remn_indv_tot",
    totals: ["tot_pur_amt", "tot_evlt_amt", "tot_evlt_pl", "tot_prft_rt"],
    name: "stk_nm",
    cols: ["rmnd_qty", "pur_pric", "cur_prc", "evlt_amt", "evltv_prft", "prft_rt"],
};

const US: Market = Market {
    usd: true,
    rows: "result_list",
    totals: ["tot_prch_amt", "tot_evlt_amt", "tot_pl_amt", "tot_pl_rt"],
    name: "frgn_stk_nm",
    cols: ["poss_qty", "frgn_stk_book_uv", "now_pric", "evlt_amt", "pl_amt", "pl_rt"],
};

/// 당일 실현손익 한 종목 (같은 종목의 매도 체결을 합친 것)
#[derive(Debug, PartialEq)]
struct Realized {
    code: String,
    name: String,
    qty: f64,
    pl: f64,
    /// 판 수량의 매입금액 (매입가를 모르면 None)
    cost: Option<f64>,
}

/// 매입금액 대비 손익률 %
fn rate(pl: f64, cost: Option<f64>) -> Option<f64> {
    cost.filter(|c| *c > 0.0).map(|c| pl / c * 100.0)
}

/// 매도 체결별 줄을 종목별로 합친다. 손익을 읽을 수 없는 줄이 있으면 틀린 합계 대신 None
fn by_symbol(rows: &Value, qty_key: &str, pl_key: &str) -> Option<Vec<Realized>> {
    let mut out: Vec<Realized> = Vec::new();
    for r in rows.as_array().into_iter().flatten() {
        let (qty, pl) = (num(&r[qty_key])?.abs(), num(&r[pl_key])?);
        let cost = num(&r["buy_uv"]).or_else(|| num(&r["avg_buy_uv"])).map(|p| p.abs() * qty);
        let code = kr_code(text(r, "stk_cd"));
        match out.iter_mut().find(|x| x.code == code) {
            Some(x) => {
                x.qty += qty;
                x.pl += pl;
                x.cost = x.cost.zip(cost).map(|(a, b)| a + b);
            }
            None => {
                let name = text(r, "stk_nm").to_string();
                out.push(Realized { code: code.to_string(), name, qty, pl, cost });
            }
        }
    }
    Some(out)
}

struct Screen {
    out: String,
    color: bool,
}

impl Screen {
    fn style(&self, s: &str, code: &str) -> String {
        if self.color {
            format!("{code}{s}{RST}")
        } else {
            s.to_string()
        }
    }

    fn line(&mut self, s: &str) {
        self.out.push_str(s);
        self.out.push('\n');
    }

    fn head(&mut self, title: &str, note: &str) {
        let (t, n) = (self.style(title, BOLD), self.style(note, DIM));
        self.line(&format!("\n{t}  {n}"));
    }

    fn failed(&mut self, what: &str, e: &anyhow::Error) {
        self.line(&format!("  {what} 조회 실패: {e:#}"));
    }

    fn amount(&mut self, label: &str, v: Option<f64>, usd: bool) {
        self.line(&format!("  {}{}", pad(label, 16), rpad(&money(v, usd), 20)));
    }

    /// 손익과 수익률 (이익 빨강, 손실 파랑)
    fn profit(&self, amt: Option<f64>, rate: Option<f64>, usd: bool, w: usize) -> String {
        let Some(a) = amt else { return rpad("-", w) };
        let sign = if a > 0.0 { "+" } else { "" };
        let rate = rate.map(|r| format!(" ({r:+.2}%)")).unwrap_or_default();
        let s = rpad(&format!("{sign}{}{rate}", money(amt, usd)), w);
        match a {
            a if a > 0.0 => self.style(&s, "\x1b[31m"),
            a if a < 0.0 => self.style(&s, "\x1b[34m"),
            _ => s,
        }
    }

    fn holdings(&mut self, r: &Result<Value>, m: &Market) {
        let v = match r {
            Ok(v) => v,
            Err(e) => return self.failed("보유종목", e),
        };
        let [buy, eval, pl, rate] = m.totals.map(|k| num(&v[k]));
        self.amount("매입금액", buy, m.usd);
        self.amount("평가금액", eval, m.usd);
        let p = self.profit(pl, rate, m.usd, 20);
        self.line(&format!("  {}{p}", pad("평가손익", 16)));

        // 당일 전량 매도한 종목은 수량 0으로 남아 있을 수 있음
        let rows: Vec<&Value> =
            v[m.rows].as_array().into_iter().flatten().filter(|r| num(&r[m.cols[0]]) != Some(0.0)).collect();
        self.line(&format!("\n  보유종목 {}", rows.len()));
        if rows.is_empty() {
            return;
        }
        let header = format!(
            "  {} {} {} {} {} {} {}",
            pad("종목", 8),
            pad("이름", 18),
            rpad("수량", 10),
            rpad("매입가", 12),
            rpad("현재가", 12),
            rpad("평가금액", 16),
            rpad("평가손익", 26)
        );
        let header = self.style(&header, DIM);
        self.line(&header);
        for r in rows {
            let [qty, avg, cur, eval, pl, rate] = m.cols.map(|k| num(&r[k]));
            let p = self.profit(pl, rate, m.usd, 26);
            self.line(&format!(
                "  {} {} {} {} {} {} {p}",
                pad(kr_code(text(r, "stk_cd")), 8),
                pad(&clip(text(r, m.name), 18), 18),
                rpad(&qty.map_or("-".into(), fmt_qty), 10),
                rpad(&money(avg.map(f64::abs), m.usd), 12),
                rpad(&money(cur.map(f64::abs), m.usd), 12),
                rpad(&money(eval, m.usd), 16),
            ));
        }
    }

    /// 당일 실현손익 합계 한 줄. 합계 응답에는 손익률이 없어 종목별 매입금액(`rows`)으로 계산하고,
    /// 종목별을 못 받았으면 금액만 보인다. `note`는 합계 옆 설명
    fn realized_total(
        &mut self,
        r: &Result<Value>,
        key: &str,
        rows: Option<&[Realized]>,
        usd: bool,
        note: impl Fn(&Value) -> String,
    ) {
        match r {
            // 내역이 없다는 응답에는 합계가 없다
            Ok(v) if v[key].is_null() && v["result_list"].as_array().is_some_and(|x| x.is_empty()) => {
                self.line(&format!("\n  {}{}", pad("당일 실현손익", 16), rpad("없음", 20)));
            }
            Ok(v) => {
                let total = num(&v[key]);
                let cost = rows.and_then(|x| x.iter().map(|x| x.cost).sum::<Option<f64>>());
                let p = self.profit(total, total.and_then(|t| rate(t, cost)), usd, 20);
                let note = note(v);
                let note = if note.is_empty() { note } else { format!("  {}", self.style(&note, DIM)) };
                self.line(&format!("\n  {}{p}{note}", pad("당일 실현손익", 16)));
            }
            Err(e) => {
                self.line("");
                self.failed("당일 실현손익", e);
            }
        }
    }

    fn realized_rows(&mut self, rows: Option<&[Realized]>, usd: bool) {
        let Some(rows) = rows else {
            return self.line("  종목별 실현손익: 응답을 해석하지 못했습니다");
        };
        for x in rows {
            let p = self.profit(Some(x.pl), rate(x.pl, x.cost), usd, 26);
            self.line(&format!(
                "  {} {} {} {p}",
                pad(&x.code, 8),
                pad(&clip(&x.name, 18), 18),
                rpad(&format!("{}주 매도", fmt_qty(x.qty)), 15)
            ));
        }
    }

    fn open_orders(&mut self, r: &Result<Value>, usd: bool) {
        let v = match r {
            Ok(v) => v,
            Err(e) => return self.failed("미체결", e),
        };
        let (list, left) = if usd { ("result_list", "ord_remnq") } else { ("oso", "oso_qty") };
        let rows: Vec<&Value> =
            v[list].as_array().into_iter().flatten().filter(|r| num(&r[left]) != Some(0.0)).collect();
        self.line(&format!("\n  미체결 주문 {}{}", rows.len(), if usd { " (오늘 주문일자)" } else { "" }));
        for r in rows {
            let (time, side, kind, name, price) = if usd {
                (text(r, "ord_time").to_string(), "slby_tp_nm", "frgn_trde_nm", "frgn_stk_nm", num(&r["ord_uv"]))
            } else {
                (hms(text(r, "tm")), "io_tp_nm", "trde_tp", "stk_nm", num(&r["ord_pric"]))
            };
            let side = text(r, side).trim_start_matches(['+', '-']);
            let side = pad(side, 8);
            let side = match side.as_str() {
                s if s.contains("매수") => self.style(s, "\x1b[31m"),
                s if s.contains("매도") => self.style(s, "\x1b[34m"),
                s => s.to_string(),
            };
            // 시장가 주문은 가격이 0으로 온다
            let price = price.map(f64::abs).filter(|p| *p > 0.0).map(|p| format!(" {}", money(Some(p), usd)));
            let qty = |k: &str| num(&r[k]).map_or("-".into(), fmt_qty);
            self.line(&format!(
                "  {time}  {side} {} {} 남은 {}/{}주  {}{}  {}  주문번호 {}",
                pad(kr_code(text(r, "stk_cd")), 8),
                pad(&clip(text(r, name), 18), 18),
                qty(left),
                qty("ord_qty"),
                text(r, kind),
                price.unwrap_or_default(),
                text(r, if usd { "ord_stat" } else { "ord_stt" }),
                text(r, "ord_no"),
            ));
        }
    }

    fn kr_today(&mut self, d: &Today) {
        let rows = d
            .kr_realized_rows
            .as_ref()
            .ok()
            .and_then(|v| by_symbol(&v["dt_stk_div_rlzt_pl"], "cntr_qty", "tdy_sel_pl"));
        self.realized_total(&d.kr_realized, "rlzt_pl", rows.as_deref(), false, |v| {
            let cost = num(&v["trde_cmsn"]).zip(num(&v["trde_tax"])).map(|(c, t)| c + t);
            format!("매도 {} · 수수료·세금 {}", money(num(&v["tot_sell_amt"]), false), money(cost, false))
        });
        match &d.kr_realized_rows {
            Ok(_) => self.realized_rows(rows.as_deref(), false),
            Err(e) => self.failed("종목별 실현손익", e),
        }
        self.open_orders(&d.kr_open, false);
    }

    fn us_today(&mut self, d: &Today) {
        let rows = d.us_realized.as_ref().ok().and_then(|v| by_symbol(&v["result_list"], "cntr_sellq", "tdy_pl_amt"));
        self.realized_total(&d.us_realized, "tot_tdy_pl_amt", rows.as_deref(), true, |_| String::new());
        if d.us_realized.is_ok() {
            self.realized_rows(rows.as_deref(), true);
        }
        self.open_orders(&d.us_open, true);
    }
}

/// "154113" → "15:41:13"
fn hms(s: &str) -> String {
    if s.len() == 6 && s.bytes().all(|b| b.is_ascii_digit()) {
        format!("{}:{}:{}", &s[..2], &s[2..4], &s[4..])
    } else {
        s.to_string()
    }
}

fn render(a: &Account, now: &str, color: bool) -> String {
    let mut s = Screen { out: String::new(), color };
    let acct = match &a.number {
        Ok(v) => mask(text(v, "acctNo")),
        Err(e) => format!("번호 조회 실패: {e:#}"),
    };
    let title = s.style("키움 실계좌", BOLD);
    s.line(&format!("{title} {acct} · {now} KST"));

    s.head("국내", "(원, 손익은 수수료·세금 뺀 값)");
    match &a.kr_cash {
        Ok(v) => {
            for (label, key) in [
                ("예수금", "entr"),
                ("D+2 추정예수금", "d2_entra"),
                ("주문가능", "ord_alow_amt"),
                ("출금가능", "pymn_alow_amt"),
            ] {
                s.amount(label, num(&v[key]), false);
            }
        }
        Err(e) => s.failed("예수금", e),
    }
    s.holdings(&a.kr_holdings, &KR);
    if let Some(d) = &a.today {
        s.kr_today(d);
    }

    s.head("미국", "(달러)");
    match &a.us_cash {
        Ok(v) => {
            let usd = v["result_list"].as_array().into_iter().flatten().find(|r| text(r, "crnc_code") == "USD");
            match usd {
                Some(r) => {
                    for (label, key) in
                        [("외화예수금", "fc_entra"), ("주문가능", "fc_ord_alowa"), ("출금가능", "fc_pymn_alowa")]
                    {
                        s.amount(label, num(&r[key]), true);
                    }
                }
                None => s.line("  달러 예수금 내역 없음"),
            }
        }
        Err(e) => s.failed("외화예수금", e),
    }
    s.holdings(&a.us_holdings, &US);
    if let Some(d) = &a.today {
        s.us_today(d);
    }
    s.out
}

pub async fn status(tokens: &TokenManager) -> Result<()> {
    show(fetch(tokens, true).await)
}

pub async fn balance(tokens: &TokenManager) -> Result<()> {
    show(fetch(tokens, false).await)
}

fn show(a: Account) -> Result<()> {
    let color = std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none();
    print!("{}", render(&a, &now_hms(), color));
    let today_failed =
        a.today.as_ref().is_some_and(|d| [&d.kr_open, &d.kr_realized, &d.kr_realized_rows].iter().any(|r| r.is_err()));
    if a.kr_cash.is_err() || a.kr_holdings.is_err() || today_failed {
        bail!("국내 계좌 조회 일부가 실패했습니다 (위 내용 참고)");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::anyhow;

    /// 키움 REST API 문서의 응답 예시 값
    fn sample() -> Account {
        Account {
            number: Ok(json!({"acctNo": "1234567890"})),
            kr_cash: Ok(json!({"entr": "000000000017534", "d2_entra": "-00000000012550",
                "ord_alow_amt": "000000000085341", "pymn_alow_amt": "000000000085341"})),
            kr_holdings: Ok(json!({
                "tot_pur_amt": "000000017598258", "tot_evlt_amt": "000000025789890",
                "tot_evlt_pl": "000000008138825", "tot_prft_rt": "46.25",
                "acnt_evlt_remn_indv_tot": [
                    {"stk_cd": "A005930", "stk_nm": "삼성전자", "evltv_prft": "-00000000196888", "prft_rt": "-52.71",
                     "pur_pric": "000000000124500", "rmnd_qty": "000000000000003", "cur_prc": "000000059000",
                     "evlt_amt": "000000000177000"},
                    {"stk_cd": "A000660", "stk_nm": "다판종목", "rmnd_qty": "000000000000000"}
                ]
            })),
            us_cash: Ok(json!({"result_list": [
                {"crnc_code": "GBP", "fc_entra": "1.00"},
                {"crnc_code": "USD", "fc_entra": "18039493.57", "fc_pymn_alowa": "18039493.57",
                 "fc_ord_alowa": "18613792.11"}
            ]})),
            us_holdings: Ok(json!({
                "tot_evlt_amt": "156464.6701", "tot_prch_amt": "157279.9717", "tot_pl_amt": "-1599.6616",
                "tot_pl_rt": "-1.01",
                "result_list": [{"stk_cd": "AAPL", "frgn_stk_nm": "애플", "poss_qty": "000000000395",
                    "frgn_stk_book_uv": "282.1603", "now_pric": "275.2400", "evlt_amt": "108719.8000",
                    "pl_amt": "-3283.9512", "pl_rt": "-2.94"}]
            })),
            today: Some(Today {
                kr_open: Ok(json!({"oso": [{"ord_no": "0000069", "stk_cd": "005930", "ord_stt": "접수",
                    "stk_nm": "삼성전자", "ord_qty": "5", "ord_pric": "0", "oso_qty": "2", "io_tp_nm": "+매수",
                    "trde_tp": "시장가", "tm": "154113"}]})),
                kr_realized: Ok(
                    json!({"tot_sell_amt": "474600", "rlzt_pl": "179419", "trde_cmsn": "940", "trde_tax": "852"}),
                ),
                kr_realized_rows: Ok(json!({"dt_stk_div_rlzt_pl": [
                    {"stk_nm": "삼성전자", "cntr_qty": "1", "buy_uv": "97602.96", "tdy_sel_pl": "59813.04", "stk_cd": "A005930"},
                    {"stk_nm": "SK하이닉스", "cntr_qty": "2", "buy_uv": "1000", "tdy_sel_pl": "-100", "stk_cd": "A000660"},
                    {"stk_nm": "삼성전자", "cntr_qty": "1", "buy_uv": "97602.96", "tdy_sel_pl": "59813.04", "stk_cd": "A005930"}
                ]})),
                us_open: Ok(
                    json!({"result_list": [{"ord_no": "000000282", "stk_cd": "NVDA", "frgn_stk_nm": "엔비디아",
                    "frgn_trde_nm": "지정가", "slby_tp_nm": "매수", "ord_qty": "000000000005", "ord_uv": "200.0000",
                    "ord_remnq": "000000000005", "ord_time": "21:46:06", "ord_stat": "접수"}]}),
                ),
                us_realized: Ok(
                    json!({"tot_tdy_pl_amt": "-9.4902", "result_list": [{"stk_cd": "TSLA", "stk_nm": "테슬라",
                    "cntr_sellq": "00000000000000000001", "avg_buy_uv": "210.0000", "tdy_pl_amt": "-9.4902"}]}),
                ),
            }),
        }
    }

    #[test]
    fn renders_kr_and_us_account() {
        let s = render(&sample(), "15:00:00", false);
        for want in [
            "키움 실계좌 1234****90 · 15:00:00 KST",
            "₩17,534",
            "-₩12,550",
            "₩85,341",
            "+₩8,138,825 (+46.25%)",
            "005930",
            "-₩196,888 (-52.71%)",
            "15:41:13  매수",
            "남은 2/5주  시장가  접수  주문번호 0000069",
            "+₩179,419 (+90.98%)  매도 ₩474,600 · 수수료·세금 ₩1,792",
            "+₩119,626 (+61.28%)",
            "-₩100 (-5.00%)",
            "당일 실현손익        -$9.49 (-4.52%)",
            "$18,039,493.57",
            "-$9.49 (-4.52%)",
            "$18,613,792.11",
            "-$1,599.66 (-1.01%)",
            "$282.16",
            "남은 5/5주  지정가 $200.00  접수  주문번호 000000282",
        ] {
            assert!(s.contains(want), "{want:?} 없음\n{s}");
        }
        assert!(!s.contains("A005930") && !s.contains("1234567890") && !s.contains('\x1b'), "{s}");
        assert!(!s.contains("다판종목") && s.contains("보유종목 1"), "수량 0은 빼고 보임\n{s}");
    }

    #[test]
    fn balance_shows_only_cash_and_holdings() {
        let s = render(&Account { today: None, ..sample() }, "t", false);
        for want in ["₩17,534", "+₩8,138,825 (+46.25%)", "삼성전자", "$18,613,792.11", "애플"] {
            assert!(s.contains(want), "{want:?} 없음\n{s}");
        }
        assert!(!s.contains("실현손익") && !s.contains("미체결"), "{s}");
    }

    #[test]
    fn no_us_history_is_shown_as_none() {
        let mut a = sample();
        let d = a.today.as_mut().unwrap();
        d.us_open = Ok(json!({"result_list": []}));
        d.us_realized = Ok(json!({"result_list": []}));
        let s = render(&a, "t", false);
        let us = &s[s.find("(달러)").unwrap()..];
        assert!(us.contains(&format!("당일 실현손익   {}\n", rpad("없음", 20))), "{us}");
        assert!(us.contains("미체결 주문 0 (오늘 주문일자)") && !us.contains("실패"), "{us}");
        // 목록조차 없는 응답은 '없음'이라고 하지 않는다
        a.today.as_mut().unwrap().us_realized = Ok(json!({}));
        assert!(!render(&a, "t", false).contains("없음"));
    }

    #[test]
    fn failure_is_not_shown_as_zero_or_empty() {
        let mut a = sample();
        a.us_holdings = Err(anyhow!("키움 ust21070 실패 (20): 해외주식 미신청"));
        a.today.as_mut().unwrap().kr_open = Err(anyhow!("시간 초과"));
        a.today.as_mut().unwrap().kr_realized = Err(anyhow!("한도 초과"));
        a.today.as_mut().unwrap().us_realized = Ok(json!({"tot_tdy_pl_amt": "0.0000", "result_list": []}));
        let s = render(&a, "t", false);
        assert!(s.contains("당일 실현손익 조회 실패: 한도 초과"), "{s}");
        assert!(s.contains("+₩119,626"), "합계가 실패해도 종목별은 보임\n{s}");
        assert_eq!(
            by_symbol(&json!([{"stk_cd": "A005930", "cntr_qty": "1", "tdy_sel_pl": ""}]), "cntr_qty", "tdy_sel_pl"),
            None
        );
        assert!(s.contains("$0.00\n") && !s.contains("NaN"), "매도가 없으면 손익률은 빼고 보임\n{s}");
        assert!(s.contains("보유종목 조회 실패: 키움 ust21070 실패 (20): 해외주식 미신청"), "{s}");
        assert!(s.contains("미체결 조회 실패: 시간 초과"), "{s}");
        assert!(!s.contains("보유종목 0") && !s.contains("미체결 주문 0"), "{s}");
        // 종목별 조회만 실패하면 합계는 금액만
        let mut a = sample();
        a.today.as_mut().unwrap().kr_realized_rows = Err(anyhow!("종목코드 필요"));
        let s = render(&a, "t", false);
        assert!(s.contains("+₩179,419  매도") && s.contains("종목별 실현손익 조회 실패: 종목코드 필요"), "{s}");
        // 빈 필드는 0이 아니라 -
        assert_eq!(money(num(&json!("")), false), "-");
        assert_eq!(money(Some(-0.001), true), "$0.00");
    }
}
