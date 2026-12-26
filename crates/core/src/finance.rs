//! 재무 자료형: 현금흐름표, 종목 정보, EPS. 받아 오기는 `tossinvest-brokers`의 `public`에서 한다

use std::collections::BTreeMap;

/// 한 기간의 현금흐름 (원 통화 그대로). 야후에 없는 칸은 None
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Flow {
    pub operating: Option<f64>,
    pub investing: Option<f64>,
    pub financing: Option<f64>,
    /// 설비투자 (나간 돈이라 음수)
    pub capex: Option<f64>,
    pub free: Option<f64>,
    pub net_income: Option<f64>,
    pub dividends: Option<f64>,
    pub buyback: Option<f64>,
    pub revenue: Option<f64>,
    pub depreciation: Option<f64>,
    pub operating_income: Option<f64>,
}

impl Flow {
    /// 현금흐름 항목이 하나라도 있는지 (순이익만 있는 기간은 현금흐름 표에 넣지 않음)
    pub fn has_cash(&self) -> bool {
        self.operating.or(self.investing).or(self.financing).or(self.free).is_some()
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Statement {
    pub currency: String,
    /// (기간 끝 날짜, 값) 오래된 순
    pub annual: Vec<(String, Flow)>,
    pub quarterly: Vec<(String, Flow)>,
    /// 최근 4분기 합
    pub trailing: Option<(String, Flow)>,
}

impl Statement {
    /// 최근 4분기 합. 막 결산한 회사는 마지막 연도와 같아서 None
    pub fn newer_trailing(&self) -> Option<&(String, Flow)> {
        self.trailing.as_ref().filter(|(d, _)| self.annual.last().is_none_or(|(last, _)| d > last))
    }
}

/// 네이버에서 받는 종목 정보
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Info {
    pub name: String,
    /// (시가총액, 통화)
    pub cap: Option<(f64, String)>,
    /// 은행·보험·증권
    pub financial: bool,
    pub kosdaq: bool,
}

/// `per`·`eps` 명령에 쓰는 한 종목의 네이버 지표
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    pub name: String,
    /// 네이버 현재가 (토스 현재가를 못 받을 때 씀)
    pub price: Option<f64>,
    pub eps: Option<f64>,
    /// 추정 EPS (국내 컨센서스, 해외는 없음)
    pub cns_eps: Option<f64>,
}

/// 한 기간의 항목들 (야후 항목 이름 → 원 통화 금액)
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Period {
    pub date: String,
    /// "2025-12" 또는 "최근4분기"
    pub label: String,
    pub values: BTreeMap<String, f64>,
}

impl Period {
    pub fn get(&self, name: &str) -> Option<f64> {
        self.values.get(name).copied()
    }

    /// `names` 항목을 다른 기간의 값으로 채운다
    pub fn fill_from(&mut self, other: &Period, names: &[&str]) {
        for n in names {
            if let Some(v) = other.get(n) {
                self.values.insert(n.to_string(), v);
            }
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Items {
    pub currency: String,
    /// 오래된 순, 최근 4년
    pub annual: Vec<Period>,
    /// 오래된 순, 최근 5분기
    pub quarterly: Vec<Period>,
    /// 최근 4분기 합. 마지막 연도보다 새로울 때만
    pub trailing: Option<Period>,
}

/// PER = 현재가 ÷ EPS. EPS가 0 이하(적자)면 의미가 없어 None
pub fn per(price: Option<f64>, eps: Option<f64>) -> Option<f64> {
    let (p, e) = (price?, eps?);
    (e > 0.0).then_some(p / e)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn per_from_price_and_eps() {
        assert!((per(Some(174800.0), Some(31809.0)).unwrap() - 5.495).abs() < 0.01);
        assert_eq!(per(Some(100.0), Some(-3.0)), None);
        assert_eq!(per(None, Some(3.0)), None);
    }
}
