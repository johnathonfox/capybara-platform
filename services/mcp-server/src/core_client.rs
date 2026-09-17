//! Thin authenticated HTTP client to core-api. Attaches the service bearer to
//! every request; carries zero trading logic. The request builder is pure and
//! unit-tested (no network).

use reqwest::{Client, Method, RequestBuilder};

#[derive(Clone)]
pub struct CoreApiClient {
    client: Client,
    base_url: String,
    bot_service_token: String,
}

impl CoreApiClient {
    pub fn new(base_url: String, bot_service_token: String) -> Self {
        Self {
            client: Client::new(),
            base_url,
            bot_service_token,
        }
    }

    /// Build an authenticated request to `base_url + path`. Pure — no send.
    pub fn authed(&self, method: Method, path: &str) -> RequestBuilder {
        let url = format!("{}{}", self.base_url.trim_end_matches('/'), path);
        self.client
            .request(method, url)
            .bearer_auth(&self.bot_service_token)
            // A label for core-api's admin audit rows, never a credential: every
            // holder of the service token otherwise audits as `bot-runtime`.
            .header("x-capybara-caller", "mcp-server")
    }

    pub async fn get(&self, path: &str) -> reqwest::Result<reqwest::Response> {
        self.authed(Method::GET, path).send().await
    }

    pub async fn get_with_query(
        &self,
        path: &str,
        query: &[(&str, String)],
    ) -> reqwest::Result<reqwest::Response> {
        self.authed(Method::GET, path).query(query).send().await
    }

    pub async fn post_json(
        &self,
        path: &str,
        body: &serde_json::Value,
    ) -> reqwest::Result<reqwest::Response> {
        self.authed(Method::POST, path).json(body).send().await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn authed_sets_url_and_bearer() {
        let c = CoreApiClient::new("http://core:8080/".into(), "sekret".into());
        let req = c.authed(Method::GET, "/positions").build().unwrap();
        assert_eq!(req.url().as_str(), "http://core:8080/positions");
        let auth = req.headers().get(reqwest::header::AUTHORIZATION).unwrap();
        assert_eq!(auth, "Bearer sekret");
        assert_eq!(
            req.headers().get("x-capybara-caller").unwrap(),
            "mcp-server"
        );
    }
}
