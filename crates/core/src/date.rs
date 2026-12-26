//! 날짜와 장 시간 계산 (모든 모듈 공용). 날짜는 유닉스 일수(1970-01-01부터 지난 날 수)로 다룬다

/// (년, 월, 일) → 유닉스 일수 (그레고리력, Howard Hinnant의 days_from_civil)
pub fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let (m, d) = (i64::from(m), i64::from(d));
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * ((m + 9) % 12) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// 유닉스 일수 → (년, 월, 일) (그레고리력, Howard Hinnant의 civil_from_days)
pub fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + (m <= 2) as i64, m, d)
}

/// 한국 시간 기준 오늘에서 back일 전 날짜 "YYYYMMDD"
pub fn kst_ymd(back: i64) -> String {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
    let (y, m, d) = civil((secs + 9 * 3600).div_euclid(86_400) - back);
    format!("{y:04}{m:02}{d:02}")
}

/// 유닉스 초 → YYYY-MM-DD (UTC 기준 날짜)
pub fn ymd(secs: i64) -> String {
    let (y, m, d) = civil(secs.div_euclid(86_400));
    format!("{y:04}-{m:02}-{d:02}")
}

/// 그 달 n번째 일요일의 유닉스 일수 (1970-01-01은 목요일)
fn nth_sunday(y: i64, m: u32, n: i64) -> i64 {
    let first = days_from_civil(y, m, 1);
    let dow = (first + 4).rem_euclid(7); // 0 = 일요일
    first + (7 - dow) % 7 + 7 * (n - 1)
}

/// 미 동부 UTC 오프셋(초): 3월 둘째 일요일 02:00 EST ~ 11월 첫째 일요일 02:00 EDT는 서머타임(-4h)
fn us_eastern_offset(now: i64) -> i64 {
    let y = civil(now.div_euclid(86_400)).0;
    let start = nth_sunday(y, 3, 2) * 86_400 + 7 * 3600; // 02:00 EST = 07:00 UTC
    let end = nth_sunday(y, 11, 1) * 86_400 + 6 * 3600; // 02:00 EDT = 06:00 UTC
    if (start..end).contains(&now) {
        -4 * 3600
    } else {
        -5 * 3600
    }
}

/// 그 시장 현지 시각의 UTC 오프셋(초): 국내 KST, 미국 동부시간 (서머타임 반영)
pub fn market_offset(kr: bool, now: i64) -> i64 {
    if kr {
        9 * 3600
    } else {
        us_eastern_offset(now)
    }
}

/// 그 시장 현지 시각 "HH:MM:SS" (국내 KST, 미국 동부시간 서머타임 반영)
pub fn market_hms(kr: bool, now: i64) -> String {
    let t = (now + market_offset(kr, now)).rem_euclid(86_400);
    format!("{:02}:{:02}:{:02}", t / 3600, t / 60 % 60, t % 60)
}

/// 정규장 남은 비율 (0, 1]. 장 밖·주말이면 None (휴장일은 모름: 체결이 오는지로 따로 판단)
/// 국내 09:00~15:30 KST, 미국 09:30~16:00 동부시간
pub fn session_left(kr: bool, now: i64) -> Option<f64> {
    let (off, open, close) =
        if kr { (9 * 3600, 9 * 3600, 15 * 3600 + 1800) } else { (us_eastern_offset(now), 9 * 3600 + 1800, 16 * 3600) };
    let local = now + off;
    let dow = (local.div_euclid(86_400) + 4).rem_euclid(7);
    if dow == 0 || dow == 6 {
        return None;
    }
    let t = local.rem_euclid(86_400);
    (open..close).contains(&t).then(|| (close - t) as f64 / (close - open) as f64)
}

/// 두 기간 끝 날짜 사이의 개월 수 ("2026-06-30", "2026-09-30" → 3)
pub fn months_apart(from: &str, to: &str) -> Option<i32> {
    let months = |date: &str| {
        let mut it = date.split('-').map(|x| x.parse::<i32>().ok());
        Some(it.next()?? * 12 + it.next()??)
    };
    Some(months(to)? - months(from)?)
}

/// "2026-09-30" → "2026-09"
pub fn month(date: &str) -> &str {
    date.get(..7).unwrap_or(date)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn civil_dates() {
        assert_eq!(civil(0), (1970, 1, 1));
        assert_eq!(civil(20_804), (2026, 12, 17));
        assert_eq!(civil(11_016), (2000, 2, 29));
    }

    #[test]
    fn civil_round_trips() {
        for days in (-200_000..200_000).step_by(17) {
            let (y, m, d) = civil(days);
            assert_eq!(days_from_civil(y, m, d), days);
        }
    }

    #[test]
    fn ymd_known_dates() {
        assert_eq!(ymd(0), "1970-01-01");
        assert_eq!(ymd(951_782_400), "2000-02-29");
        assert_eq!(ymd(1_797_292_800), "2026-12-15");
    }

    #[test]
    fn session_clock() {
        // 2026-12-17(목) 01:00 UTC = 10:00 KST: 국내 장중, 남은 330/390분
        let t = days_from_civil(2026, 12, 17) * 86_400 + 3600;
        assert!((session_left(true, t).unwrap() - 330.0 / 390.0).abs() < 1e-9);
        // 같은 날 07:00 UTC = 16:00 KST: 국내 장 끝
        assert_eq!(session_left(true, t + 6 * 3600), None);
        // 12월은 EST(-5h): 15:00 UTC = 10:00 ET, 미국 장중 남은 360/390분
        let us = days_from_civil(2026, 12, 17) * 86_400 + 15 * 3600;
        assert!((session_left(false, us).unwrap() - 360.0 / 390.0).abs() < 1e-9);
        // 7월은 EDT(-4h): 14:00 UTC = 10:00 ET
        let summer = days_from_civil(2026, 7, 15) * 86_400 + 14 * 3600;
        assert!((session_left(false, summer).unwrap() - 360.0 / 390.0).abs() < 1e-9);
        // 2026년 서머타임: 3월 8일 ~ 11월 1일
        assert_eq!(nth_sunday(2026, 3, 2), days_from_civil(2026, 3, 8));
        assert_eq!(nth_sunday(2026, 11, 1), days_from_civil(2026, 11, 1));
        // 토요일은 장 없음 (2026-12-19)
        assert_eq!(session_left(true, days_from_civil(2026, 12, 19) * 86_400 + 3600), None);
        // 13:36:00 UTC = 22:36:00 KST = 08:36:00 EST
        let t = days_from_civil(2026, 12, 17) * 86_400 + 13 * 3600 + 36 * 60;
        assert_eq!(market_hms(true, t), "22:36:00");
        assert_eq!(market_hms(false, t), "08:36:00");
    }
}
