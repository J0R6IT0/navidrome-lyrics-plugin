use crate::providers::{ProviderError, ProviderResult};
use nd_pdk::host::http::{self, HTTPRequest};
use serde::de::DeserializeOwned;
use std::{borrow::Cow, collections::HashMap};

const USER_AGENT: &str = concat!(
    "navidrome-lyrics-plugin/",
    env!("CARGO_PKG_VERSION"),
    " (https://github.com/J0R6IT0/navidrome-lyrics-plugin)"
);

const BROWSER_USER_AGENT: &str =
    "Mozilla/5.0 (Macintosh; Intel Mac OS X 15.7; rv:150.0) Gecko/20100101 Firefox/150.0";

const TIMEOUT_MS: i32 = 15_000;

pub struct Http {
    method: &'static str,
    url: String,
    params: Vec<(&'static str, String)>,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

impl Http {
    pub fn get(url: impl Into<String>) -> Self {
        Self::new("GET", url)
    }

    pub fn post(url: impl Into<String>) -> Self {
        Self::new("POST", url)
    }

    fn new(method: &'static str, url: impl Into<String>) -> Self {
        Self {
            method,
            url: url.into(),
            params: Vec::new(),
            headers: HashMap::from([("User-Agent".to_string(), USER_AGENT.to_string())]),
            body: Vec::new(),
        }
    }

    /// Hides the plugin behind a regular browser User-Agent.
    pub fn browser(self) -> Self {
        self.header("User-Agent", BROWSER_USER_AGENT)
    }

    pub fn param(mut self, name: &'static str, value: impl Into<String>) -> Self {
        self.params.push((name, value.into()));
        self
    }

    pub fn header(mut self, name: &str, value: impl Into<String>) -> Self {
        self.headers.insert(name.to_string(), value.into());
        self
    }

    pub fn headers(mut self, headers: HashMap<String, String>) -> Self {
        self.headers.extend(headers);
        self
    }

    pub fn body(mut self, body: Vec<u8>) -> Self {
        self.body = body;
        self
    }

    pub fn url(&self) -> String {
        if self.params.is_empty() {
            return self.url.clone();
        }

        let query = form_urlencoded::Serializer::new(String::new())
            .extend_pairs(&self.params)
            .finish();
        format!("{}?{query}", self.url)
    }

    pub fn send(self) -> ProviderResult<Response> {
        let response = http::send(HTTPRequest {
            method: self.method.to_string(),
            url: self.url(),
            headers: self.headers,
            no_follow_redirects: false,
            body: self.body,
            timeout_ms: TIMEOUT_MS,
        })
        .map_err(|e| ProviderError::other(format!("HTTP request failed: {e}")))?
        .ok_or_else(|| ProviderError::other("received an empty HTTP response"))?;

        Ok(Response {
            status: response.status_code,
            headers: response.headers,
            body: response.body,
        })
    }
}

pub struct Response {
    pub status: i32,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

impl Response {
    pub fn text(&self) -> Cow<'_, str> {
        String::from_utf8_lossy(&self.body)
    }

    pub fn json<T: DeserializeOwned>(&self, what: &str) -> ProviderResult<T> {
        serde_json::from_slice(&self.body)
            .map_err(|e| ProviderError::other(format!("failed to parse the {what} response: {e}")))
    }

    pub fn error(&self, what: &str) -> ProviderError {
        match self.status {
            429 => self.rate_limited(),
            status => ProviderError::other(format!("{what} returned status {status}")),
        }
    }

    pub fn rate_limited(&self) -> ProviderError {
        // TODO: also support the HTTP-date format
        let retry_after = self
            .headers
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("Retry-After"))
            .and_then(|(_, value)| value.trim().parse().ok());
        ProviderError::rate_limited(retry_after)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[track_caller]
    fn check_error(status: i32, retry_after: Option<&str>, expected: &str) {
        let response = Response {
            status,
            headers: retry_after
                .map(|value| ("retry-after".to_string(), value.to_string()))
                .into_iter()
                .collect(),
            body: Vec::new(),
        };

        assert_eq!(response.error("the search").to_string(), expected);
    }

    #[test]
    fn status_errors() {
        check_error(500, None, "the search returned status 500");
        check_error(429, None, "rate limited, retry in 60s");
        check_error(429, Some(" 120 "), "rate limited, retry in 120s");
        check_error(429, Some("0"), "rate limited, retry in 1s");
        check_error(429, Some("999999"), "rate limited, retry in 86400s");
        check_error(
            429,
            Some("Wed, 21 Oct 2026 07:28:00 GMT"),
            "rate limited, retry in 60s",
        );
    }
}
