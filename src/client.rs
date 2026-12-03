//! HTTP client for the SpareBank 1 personal banking API.
//!
//! One request per call, no aggressive retries (terms §6). HTTP 429 is surfaced
//! as [`Sb1Error::RateLimited`] with any `Retry-After`; we never loop to bypass
//! a limit. An honest `User-Agent` is sent so the bank can attribute traffic
//! (terms §5.1).

use reqwest::blocking::{Client, ClientBuilder, RequestBuilder, Response};
use reqwest::header::{ACCEPT, RETRY_AFTER, USER_AGENT};
use serde::Serialize;

use crate::error::{Result, Sb1Error};
use crate::models::*;

const BASE: &str = "https://api.sparebank1.no/personal/banking";
const HELLOWORLD: &str = "https://api.sparebank1.no/common/helloworld";
fn api_url(path: &str) -> String {
    #[cfg(debug_assertions)]
    if let Ok(base) = std::env::var("SB1_TEST_API_BASE_URL") {
        return format!("{}/personal/banking/{path}", base.trim_end_matches('/'));
    }
    format!("{BASE}/{path}")
}

fn hello_url() -> String {
    #[cfg(debug_assertions)]
    if let Ok(base) = std::env::var("SB1_TEST_API_BASE_URL") {
        return format!("{}/common/helloworld", base.trim_end_matches('/'));
    }
    HELLOWORLD.to_owned()
}
const ACCEPT_V1: &str = "application/vnd.sparebank1.v1+json; charset=utf-8";
const UA: &str = concat!(
    "sparebank1-cli/",
    env!("CARGO_PKG_VERSION"),
    " (+https://github.com/magnusrodseth/sparebank1-cli)"
);

/// Build a bare blocking HTTP client with our identifying User-Agent.
pub fn http_agent() -> Result<Client> {
    Ok(http_agent_builder()?.build()?)
}

/// Trusts only the bundled Mozilla roots, not the OS store (ADR 0008).
fn http_agent_builder() -> Result<ClientBuilder> {
    let roots = webpki_root_certs::TLS_SERVER_ROOT_CERTS
        .iter()
        .map(|der| reqwest::Certificate::from_der(der))
        .collect::<reqwest::Result<Vec<_>>>()?;
    Ok(Client::builder()
        .user_agent(UA)
        .timeout(std::time::Duration::from_secs(60))
        .tls_certs_only(roots))
}

/// Authenticated API client.
pub struct ApiClient {
    http: Client,
    token: String,
}

impl ApiClient {
    pub fn new(access_token: String) -> Result<Self> {
        Ok(Self {
            http: http_agent()?,
            token: access_token,
        })
    }

    fn get(&self, url: &str) -> RequestBuilder {
        self.http
            .get(url)
            .header(ACCEPT, ACCEPT_V1)
            .bearer_auth(&self.token)
            .header(USER_AGENT, UA)
    }

    fn post_json<T: Serialize>(&self, url: &str, body: &T) -> RequestBuilder {
        self.http
            .post(url)
            .header(ACCEPT, ACCEPT_V1)
            .header(reqwest::header::CONTENT_TYPE, ACCEPT_V1)
            .bearer_auth(&self.token)
            .header(USER_AGENT, UA)
            .json(body)
    }

    // ---- common ---------------------------------------------------------

    /// `GET /common/helloworld`, verifies authentication end to end.
    pub fn hello(&self) -> Result<String> {
        let resp = self.get(&hello_url()).send()?;
        let resp = check(resp)?;
        let v: serde_json::Value = resp.json()?;
        Ok(v.get("message")
            .and_then(|m| m.as_str())
            .unwrap_or("(no message)")
            .to_string())
    }

    // ---- accounts -------------------------------------------------------

    /// `GET /accounts`, with optional include-type toggles.
    pub fn accounts(&self, opts: &AccountListOpts) -> Result<Vec<Account>> {
        let mut req = self.get(&api_url("accounts"));
        let mut q: Vec<(&str, &str)> = Vec::new();
        if opts.include_credit_cards {
            q.push(("includeCreditCardAccounts", "true"));
        }
        if opts.include_bsu {
            q.push(("includeBsuAccounts", "true"));
        }
        if opts.include_ask {
            q.push(("includeAskAccounts", "true"));
        }
        if opts.include_pension {
            q.push(("includePensionAccounts", "true"));
        }
        if opts.include_currency {
            q.push(("includeCurrencyAccounts", "true"));
        }
        if !q.is_empty() {
            req = req.query(&q);
        }
        let resp = check(req.send()?)?;
        let body: AccountsResponse = resp.json()?;
        Ok(body.accounts)
    }

    /// `GET /accounts/{accountKey}`.
    pub fn account(&self, key: &str) -> Result<Account> {
        let resp = check(self.get(&api_url(&format!("accounts/{key}"))).send()?)?;
        Ok(resp.json()?)
    }

    /// `GET /accounts/{accountKey}/details`, raw JSON (loose schema).
    pub fn account_details(&self, key: &str) -> Result<serde_json::Value> {
        let resp = check(
            self.get(&api_url(&format!("accounts/{key}/details")))
                .send()?,
        )?;
        Ok(resp.json()?)
    }

    /// `GET /accounts/{accountKey}/roles`.
    pub fn account_roles(&self, key: &str) -> Result<Roles> {
        let resp = check(
            self.get(&api_url(&format!("accounts/{key}/roles")))
                .send()?,
        )?;
        Ok(resp.json()?)
    }

    /// `POST /accounts/balance`, balance by account number.
    pub fn balance(&self, account_number: &str) -> Result<Balance> {
        let body = serde_json::json!({ "accountNumber": account_number });
        let resp = check(self.post_json(&api_url("accounts/balance"), &body).send()?)?;
        Ok(resp.json()?)
    }

    // ---- transactions ---------------------------------------------------

    /// `GET /transactions`, or `/transactions/classified` when `opts.classified`
    /// is set. The classified endpoint returns a different envelope (each row is
    /// wrapped with the bank's category/recurring/subscription); we flatten it
    /// back into [`TransactionsResponse`] with those fields populated.
    pub fn transactions(&self, opts: &TxnQuery) -> Result<TransactionsResponse> {
        let path = if opts.classified {
            "transactions/classified"
        } else {
            "transactions"
        };
        let mut req = self.get(&api_url(path));
        let mut q: Vec<(&str, String)> = Vec::new();
        for key in &opts.account_keys {
            q.push(("accountKey", key.clone()));
        }
        if let Some(f) = &opts.from_date {
            q.push(("fromDate", f.clone()));
        }
        if let Some(t) = &opts.to_date {
            q.push(("toDate", t.clone()));
        }
        if let Some(l) = opts.row_limit {
            q.push(("rowLimit", l.to_string()));
        }
        if let Some(s) = &opts.source {
            q.push(("Transaction source", s.clone()));
        }
        req = req.query(&q);
        let resp = check(req.send()?)?;

        if opts.classified {
            let body: ClassifiedResponse = resp.json()?;
            Ok(TransactionsResponse {
                transactions: body
                    .transactions
                    .into_iter()
                    .map(ClassifiedItem::into_transaction)
                    .collect(),
                errors: body.errors,
            })
        } else {
            Ok(resp.json()?)
        }
    }

    /// `GET /transactions/{id}/details` (or `.../details/classified`).
    pub fn transaction_details(&self, id: &str, classified: bool) -> Result<serde_json::Value> {
        let path = if classified {
            api_url(&format!("transactions/{id}/details/classified"))
        } else {
            api_url(&format!("transactions/{id}/details"))
        };
        let resp = check(self.get(&path).send()?)?;
        Ok(resp.json()?)
    }

    /// `GET /transactions/export`, server-rendered CSV of booked transactions.
    pub fn transactions_export(
        &self,
        account_key: &str,
        from_date: &str,
        to_date: &str,
        fields: Option<&str>,
    ) -> Result<String> {
        let mut q: Vec<(&str, &str)> = vec![
            ("accountKey", account_key),
            ("fromDate", from_date),
            ("toDate", to_date),
        ];
        if let Some(f) = fields {
            q.push(("fields", f));
        }
        // The export endpoint emits CSV, not the versioned JSON media type, so we
        // override Accept here (the default JSON Accept yields HTTP 406).
        let req = self
            .http
            .get(api_url("transactions/export"))
            .header(ACCEPT, "application/csv;charset=UTF-8")
            .bearer_auth(&self.token)
            .header(USER_AGENT, UA)
            .query(&q);
        let resp = check(req.send()?)?;
        Ok(resp.text()?)
    }

    // ---- transfers ------------------------------------------------------

    /// `POST /transfer/debit`, domestic/own-account payment.
    pub fn transfer_debit(&self, req: &DebitTransferRequest) -> Result<TransferResponse> {
        let resp = check(self.post_json(&api_url("transfer/debit"), req).send()?)?;
        Ok(resp.json()?)
    }

    /// `POST /transfer/creditcard/transferTo`.
    pub fn transfer_creditcard(&self, req: &CreditCardTransferRequest) -> Result<TransferResponse> {
        let resp = check(
            self.post_json(&api_url("transfer/creditcard/transferTo"), req)
                .send()?,
        )?;
        Ok(resp.json()?)
    }

    /// `POST /transfer/pension`.
    pub fn transfer_pension(&self, req: &PensionTransferRequest) -> Result<TransferResponse> {
        let resp = check(self.post_json(&api_url("transfer/pension"), req).send()?)?;
        Ok(resp.json()?)
    }
}

/// Options for `GET /accounts`.
#[derive(Debug, Default, Clone)]
pub struct AccountListOpts {
    pub include_credit_cards: bool,
    pub include_bsu: bool,
    pub include_ask: bool,
    pub include_pension: bool,
    pub include_currency: bool,
}

/// Options for `GET /transactions`.
#[derive(Debug, Default, Clone)]
pub struct TxnQuery {
    pub account_keys: Vec<String>,
    pub from_date: Option<String>,
    pub to_date: Option<String>,
    pub row_limit: Option<i64>,
    pub source: Option<String>,
    pub classified: bool,
}

/// Inspect a response: map 429/4xx/5xx to typed errors, pass success through.
fn check(resp: Response) -> Result<Response> {
    let status = resp.status();
    if status.is_success() {
        return Ok(resp);
    }
    if status.as_u16() == 401 {
        // Token rejected. The caller (auth layer) decides whether to refresh.
        return Err(Sb1Error::NotAuthenticated);
    }
    if status.as_u16() == 429 {
        let retry_after = resp
            .headers()
            .get(RETRY_AFTER)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.parse::<u64>().ok());
        return Err(Sb1Error::RateLimited { retry_after });
    }
    // Try to parse the structured error envelope; fall back to raw text.
    let text = resp.text().unwrap_or_default();
    let message = serde_json::from_str::<ApiErrorBody>(&text)
        .map(|b| b.human())
        .unwrap_or_else(|_| {
            if text.is_empty() {
                status.canonical_reason().unwrap_or("error").to_string()
            } else {
                text
            }
        });
    Err(Sb1Error::Api {
        status: status.as_u16(),
        message,
    })
}

#[cfg(test)]
mod tests {
    use super::http_agent_builder;
    use std::io::Read;
    use std::net::TcpListener;
    use std::thread;
    use std::time::{Duration, Instant};

    const X25519MLKEM768: u16 = 0x11ec;

    fn u16_at(bytes: &[u8], at: usize) -> u16 {
        u16::from_be_bytes([bytes[at], bytes[at + 1]])
    }

    /// Returns (supported_groups, key_share groups) from a TLS ClientHello record.
    fn client_hello_groups(record: &[u8]) -> (Vec<u16>, Vec<u16>) {
        assert_eq!(record[0], 0x16, "not a handshake record");
        let hello = &record[5..];
        assert_eq!(hello[0], 0x01, "not a ClientHello");
        let mut at = 4 + 2 + 32;
        at += 1 + hello[at] as usize;
        at += 2 + u16_at(hello, at) as usize;
        at += 1 + hello[at] as usize;
        let end = at + 2 + u16_at(hello, at) as usize;
        at += 2;
        let (mut groups, mut shares) = (Vec::new(), Vec::new());
        while at < end {
            let (kind, len) = (u16_at(hello, at), u16_at(hello, at + 2) as usize);
            let body = &hello[at + 4..at + 4 + len];
            match kind {
                0x000a => groups = body[2..].chunks(2).map(|g| u16_at(g, 0)).collect(),
                0x0033 => {
                    let mut i = 2;
                    while i < body.len() {
                        shares.push(u16_at(body, i));
                        i += 4 + u16_at(body, i + 2) as usize;
                    }
                }
                _ => {}
            }
            at += 4 + len;
        }
        (groups, shares)
    }

    #[test]
    fn client_offers_hybrid_post_quantum_key_exchange_first() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!(
            "https://127.0.0.1:{}/",
            listener.local_addr().unwrap().port()
        );
        listener.set_nonblocking(true).unwrap();
        let server = thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(10);
            let mut stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(_) if Instant::now() < deadline => thread::sleep(Duration::from_millis(10)),
                    Err(e) => panic!("no TLS connection reached the listener: {e}"),
                }
            };
            stream.set_nonblocking(false).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(10)))
                .unwrap();
            let mut record = vec![0u8; 5];
            stream.read_exact(&mut record).unwrap();
            let len = u16_at(&record, 3) as usize;
            record.resize(5 + len, 0);
            stream.read_exact(&mut record[5..]).unwrap();
            record
        });
        // The listener closes without answering, so the request itself fails.
        let client = http_agent_builder().unwrap().no_proxy().build().unwrap();
        let _ = client.get(url).send();
        let (groups, shares) = client_hello_groups(&server.join().unwrap());
        assert_eq!(groups.first(), Some(&X25519MLKEM768), "groups: {groups:x?}");
        assert_eq!(shares.first(), Some(&X25519MLKEM768), "shares: {shares:x?}");
    }
}
