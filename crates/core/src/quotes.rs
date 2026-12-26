//! 지수·선물·환율 시세 상자의 상태. 받아 오기와 그리기는 이 크레이트 밖에서 한다

use std::time::{Duration, Instant};

use anyhow::Result;

/// 상자 하나에 그릴 종목
#[derive(Debug)]
pub struct Item {
    pub title: &'static str,
    pub url: &'static str,
    /// 거래량 뒤에 붙일 단위 (지수는 응답에 "천주"가 붙어 옴)
    pub unit: &'static str,
    /// 응답의 delayTime이 0이어도 지연 시세임을 알릴 때
    pub note: Option<&'static str>,
    /// `url`이 빈 시세를 주면 대신 볼 네이버 종목 기본 정보(`api.stock.naver.com/.../basic`).
    /// CME 선물은 2026년 12월부터 로그인해야 실시간 시세를 주고, 비로그인에는 가격 한 개만 준다
    pub fallback: Option<&'static str>,
    /// 네이버보다 먼저 볼 야후 파이낸스 심볼 (예: "NQ=F"). 실패하면 네이버로 넘어감
    pub yahoo: Option<&'static str>,
    /// 키움 실시간 업종지수(`0J`) 업종코드 (001 코스피, 101 코스닥, 201 코스피200)
    pub kiwoom: Option<&'static str>,
}

/// 출처 표시
pub const KIWOOM_SOURCE: &str = "키움";

#[derive(Clone, Debug, PartialEq)]
pub struct Quote {
    pub price: f64,
    pub change: f64,
    pub rate: f64, // %
    pub open: f64,
    pub high: f64,
    pub low: f64,
    pub volume: String, // 누적 거래량, 천 단위 쉼표 그대로
    pub at: String,     // 체결 시각 (ISO-8601, 현지 시간대)
    pub open_now: bool, // 장중
    pub delay_min: u64, // 거래소 규정 지연(분)
    /// 가격만 있음 (등락·시고저·거래량 없음, 네이버 비로그인 선물 시세)
    pub limited: bool,
    /// 네이버가 아닌 출처 이름 (시각 줄 끝에 붙임). 네이버면 ""
    pub source: &'static str,
}

/// 상자에 그릴 상태: 마지막으로 받은 시세와 가장 최근 조회 오류
#[derive(Clone, Debug, Default)]
pub struct State {
    pub quote: Option<Quote>,
    pub error: Option<String>,
}

impl State {
    pub fn update(&mut self, r: Result<Quote>) {
        match r {
            Ok(q) => {
                self.quote = Some(q);
                self.error = None;
            }
            Err(e) => self.error = Some(format!("{e:#}")), // 이전 시세는 그대로 둠
        }
    }
}

/// 토스 원/달러 환율 (`GET /api/v1/exchange-rate`의 result)
#[derive(Clone, Debug, PartialEq)]
pub struct Fx {
    pub mid: f64,   // 매매기준율
    pub buy: f64,   // 매수 환율 (토스에서 달러 살 때)
    pub dir: i8,    // 등락 방향 1 상승, -1 하락, 0 보합·모름 (등락폭은 주지 않음)
    pub at: String, // 유효 시작 시각
}

pub const FX_TITLE: &str = "원/달러 환율";

/// 환율 상자 상태: 마지막으로 받은 환율과 가장 최근 조회 오류
#[derive(Clone, Debug, Default)]
pub struct FxState {
    pub fx: Option<Fx>,
    pub error: Option<String>,
}

/// 상자 여러 개 (위아래로 쌓아 그림). `fx`가 있으면 맨 아래에 환율 상자
#[derive(Debug)]
pub struct Board {
    pub items: &'static [Item],
    pub states: Vec<State>,
    pub fx: Option<FxState>,
    /// 상자마다 마지막 키움 실시간 수신 시각. [`KIWOOM_FRESH`] 안이면 네이버 폴링을 건너뜀
    kiwoom_at: Vec<Option<Instant>>,
}

/// 키움 실시간이 이만큼 오지 않으면(장 마감·연결 끊김) 그 상자는 다시 네이버로 받는다
pub const KIWOOM_FRESH: Duration = Duration::from_secs(60);

impl Board {
    pub fn new(items: &'static [Item]) -> Self {
        Board { items, states: vec![State::default(); items.len()], fx: None, kiwoom_at: vec![None; items.len()] }
    }

    /// 키움 실시간 업종지수로 받을 업종코드들
    pub fn kiwoom_codes(&self) -> Vec<&'static str> {
        self.items.iter().filter_map(|it| it.kiwoom).collect()
    }

    /// 키움 실시간 시세를 업종코드 `item`의 상자에 넣는다. 화면이 바뀌면 true
    pub fn set_kiwoom(&mut self, item: &str, q: Quote) -> bool {
        let Some(i) = self.items.iter().position(|it| it.kiwoom == Some(item)) else { return false };
        self.kiwoom_at[i] = Some(Instant::now());
        self.set(i, Ok(q))
    }

    /// `i`번째 상자에 조회 결과를 넣는다 (실패하면 이전 시세는 그대로). 화면이 바뀌면 true
    pub fn set(&mut self, i: usize, r: Result<Quote>) -> bool {
        let st = &mut self.states[i];
        let (before, had_err) = (st.quote.clone(), st.error.is_some());
        st.update(r);
        st.quote != before || st.error.is_some() != had_err
    }

    /// 새로 받아야 할 상자 번호들 (키움 실시간이 살아 있는 상자는 뺌)
    pub fn stale(&self) -> Vec<usize> {
        (0..self.items.len()).filter(|&i| !self.kiwoom_fresh(i)).collect()
    }

    /// 키움 연결이 끊김·밀려남: 모든 상자를 바로 네이버로 되돌림 (다음 폴링부터)
    pub fn kiwoom_off(&mut self) {
        self.kiwoom_at.iter_mut().for_each(|t| *t = None);
    }

    fn kiwoom_fresh(&self, i: usize) -> bool {
        self.kiwoom_at[i].is_some_and(|t| t.elapsed() < KIWOOM_FRESH)
    }

    /// 환율 상자도 그림
    pub fn with_fx(mut self) -> Self {
        self.fx = Some(FxState::default());
        self
    }

    /// 환율 조회 결과 반영 (실패하면 이전 환율은 그대로). 화면이 바뀌면 true
    pub fn set_fx(&mut self, r: Result<Fx>) -> bool {
        let Some(st) = self.fx.as_mut() else { return false };
        let (before, had_err) = (st.fx.clone(), st.error.is_some());
        match r {
            Ok(f) => {
                st.fx = Some(f);
                st.error = None;
            }
            Err(e) => st.error = Some(format!("{e:#}")),
        }
        st.fx != before || st.error.is_some() != had_err
    }
}
