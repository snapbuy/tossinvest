//! 토스 주문 API 호출: 인증 헤더·계좌 헤더, 401 재시도, 에러 응답을 사람이 읽을 메시지로 바꾸기.
//! 조회(GET)가 429(요청 한도 초과)로 거절되면 잠깐 쉬고 다시 시도한다.
//! 주문·취소처럼 서버 상태를 바꾸는 요청은 응답을 못 받거나 429여도 자동으로 다시 보내지 않는다.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, bail, Context, Result};
use serde_json::Value;
use toss_ticker::{
    http::{retry_after, MAX_429_RETRIES},
    read_body, redact, TokenCache, API_BASE,
};

pub const COND_PATH: &str = "/api/v1/conditional-orders";

pub struct Api {
    base: String,
    pub http: reqwest::Client,
    pub auth: TokenCache,
    /// 계좌 목록. `/api/v1/accounts` 한도가 초당 1회뿐이라 한 번 받은 것을 실행이 끝날 때까지 다시 쓴다
    accounts: Option<Vec<i64>>,
}

impl Api {
    pub fn new(client_id: String, client_secret: String) -> Result<Self> {
        Self::with_base(API_BASE, TokenCache::new(client_id, client_secret), Duration::from_secs(15))
    }

    /// REST 주소와 시간 제한을 직접 정한다 (테스트용 모의 서버)
    pub fn with_base(base: &str, auth: TokenCache, timeout: Duration) -> Result<Self> {
        Ok(Self {
            base: base.to_string(),
            http: reqwest::Client::builder().timeout(timeout).build()?,
            auth,
            accounts: None,
        })
    }

    pub async fn call(
        &mut self,
        method: reqwest::Method,
        path: &str,
        query: &[(&str, &str)],
        account: Option<i64>,
        body: Option<&Value>,
    ) -> Result<Value> {
        let (mut retried_401, mut waits_429) = (false, 0);
        loop {
            let tok = self.auth.get().await?;
            let mut req =
                self.http.request(method.clone(), format!("{}{path}", self.base)).query(query).bearer_auth(&tok);
            if let Some(seq) = account {
                req = req.header("X-Tossinvest-Account", seq.to_string());
            }
            if let Some(b) = body {
                req = req.json(b);
            }
            let resp = match req.send().await {
                Ok(r) => r,
                // 조회(GET)는 그냥 실패. 주문·취소는 서버에 도달했을 수 있으므로 다시 보내기 전에 확인하게 한다
                Err(e) if method != reqwest::Method::GET => bail!("{}", unsent_hint(path, body, &e)),
                Err(e) => return Err(e).with_context(|| format!("{path} 요청 실패")),
            };
            let status = resp.status();
            // 401은 요청이 처리되기 전 인증 단계 실패 → 재시도해도 주문이 중복되지 않음 (clientOrderId도 동일)
            if status.as_u16() == 401 && !retried_401 {
                retried_401 = true;
                self.auth.invalidate();
                continue;
            }
            if status.as_u16() == 429 && method == reqwest::Method::GET && waits_429 < MAX_429_RETRIES {
                tokio::time::sleep(retry_after(&resp, waits_429)).await;
                waits_429 += 1;
                continue;
            }
            let text = redact(&read_body(resp).await, &[&tok]);
            let v: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
            // 성공인데 본문을 해석하지 못하면 결과(주문ID 등)를 모르므로 조용히 넘어가지 않는다
            if status.is_success() && v.is_null() && !text.trim().is_empty() {
                bail!("HTTP {status} 응답을 해석하지 못했습니다: {text}\n  요청은 처리됐을 수 있으니 `toss-order list` / `list --cond`로 확인하세요.");
            }
            if !status.is_success() {
                let e = &v["error"];
                let code = e["code"].as_str().unwrap_or("");
                let msg = e["message"].as_str().unwrap_or("");
                let mut out = format!("HTTP {status}");
                if !code.is_empty() {
                    out += &format!(" [{code}]");
                }
                if !msg.is_empty() {
                    out += &format!(" {msg}");
                }
                if code.is_empty() && msg.is_empty() {
                    out += &format!(" {text}");
                }
                if let Some(d) = e.get("data").filter(|d| !d.is_null()) {
                    out += &format!("\n  상세: {d}");
                }
                if let Some(r) = e["requestId"].as_str() {
                    out += &format!("\n  requestId: {r}");
                }
                match status.as_u16() {
                    403 if code.is_empty() => {
                        bail!("{out}\n  허용 IP 미등록일 수 있음 (WTS > Open API > 허용 IP 관리)")
                    }
                    _ if code == "confirm-high-value-required" => {
                        bail!("{out}\n  1억원 이상 주문입니다. 금액을 확인했다면 --high-value를 붙여 다시 실행하세요.")
                    }
                    _ => bail!("{out}"),
                }
            }
            return Ok(v["result"].clone());
        }
    }

    pub async fn get(&mut self, path: &str, query: &[(&str, &str)], account: Option<i64>) -> Result<Value> {
        self.call(reqwest::Method::GET, path, query, account, None).await
    }

    pub async fn post(&mut self, path: &str, account: i64, body: &Value) -> Result<Value> {
        self.call(reqwest::Method::POST, path, &[], Some(account), Some(body)).await
    }

    pub async fn account(&mut self, wanted: Option<i64>) -> Result<i64> {
        let seqs = match &self.accounts {
            Some(s) => s.clone(),
            None => {
                let list = self.get("/api/v1/accounts", &[], None).await?;
                let seqs: Vec<i64> =
                    list.as_array().into_iter().flatten().filter_map(|a| a["accountSeq"].as_i64()).collect();
                self.accounts = Some(seqs.clone());
                seqs
            }
        };
        match wanted {
            Some(w) if seqs.contains(&w) => Ok(w),
            Some(w) => bail!("accountSeq {w} 계좌가 없습니다 (있는 계좌: {seqs:?})"),
            None => seqs.first().copied().ok_or_else(|| anyhow!("주문 가능한 계좌가 없습니다")),
        }
    }
}

/// 주문·취소 요청이 응답 없이 실패했을 때 메시지. 접수 여부를 알 수 없으니 재실행 전에 확인하도록 안내한다.
/// (다시 실행하면 clientOrderId가 새로 만들어져 서버가 중복을 막아 주지 못한다)
pub fn unsent_hint(path: &str, body: Option<&Value>, e: &reqwest::Error) -> String {
    let what = if e.is_timeout() { "응답 시간 초과" } else { "응답을 받지 못함" };
    let mut out = format!(
        "{path} {what}: {e}\n  \x1b[33m서버에 접수됐을 수 있습니다. 다시 실행하기 전에 반드시 확인하세요.\x1b[0m"
    );
    let cond = path.starts_with(COND_PATH);
    out += if cond {
        "\n  확인: toss-order list --cond"
    } else {
        "\n  확인: toss-order list  /  toss-order list --closed"
    };
    if let Some(cid) = body.and_then(|b| b["clientOrderId"].as_str()) {
        out += &format!("\n  clientOrderId: {cid}");
    }
    out
}

pub fn client_order_id() -> String {
    let t = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    format!("cli-{}-{}-{}", t.as_secs(), t.subsec_nanos(), std::process::id())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn account_reuses_the_first_list() {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let mut api = Api::new("id".into(), "secret".into()).unwrap();
        // 이미 받은 목록이 있으면 네트워크(토큰 발급 포함) 없이 답한다
        api.accounts = Some(vec![7, 8]);
        assert_eq!(api.account(None).await.unwrap(), 7);
        assert_eq!(api.account(Some(8)).await.unwrap(), 8);
        assert!(api.account(Some(9)).await.is_err());
    }
}
