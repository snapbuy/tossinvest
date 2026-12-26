//! 입력이 같으면 결과가 같은 계산. 네트워크와 화면은 넣지 않는다
//!
//! - [`bollinger`]: 볼린저 밴드
//! - [`cluster`]: 상관계수가 높은 종목끼리 묶기
//! - [`frontier`]: 효율적 투자선
//! - [`histo`]: 일간 수익률 분포
//! - [`lasso`]: 라쏘 회귀로 함께 움직이는 종목 고르기
//! - [`prob`]: 목표·손절 가격에 닿을 확률
//! - [`returns`]: 공통 거래일 수익률, 공분산, 상관계수
//! - [`sigma`]: 일간 수익률 표준편차(σ)와 σ 익절 (sd 표, toss-order·kiwoom-order σ 익절 공용)
//! - [`sml`]: 증권시장선(베타, 알파)
//! - [`strategy`]: 매매 신호와 백테스트
//! - [`tech`]: RSI와 이동평균 (현재가를 오늘 종가로 봄)

pub mod bollinger;
pub mod cluster;
pub mod frontier;
pub mod histo;
pub mod lasso;
pub mod prob;
pub mod returns;
pub mod sigma;
pub mod sml;
pub mod strategy;
pub mod tech;
