//! Client operations for the Checklist server.

pub mod health {
    use reqwest::{Client, Url, redirect::Policy};
    use std::time::Duration;

    pub async fn check(base_url: &str) -> Result<(), String> {
        let client = Client::builder()
            .timeout(Duration::from_secs(5))
            .redirect(Policy::none())
            .build()
            .map_err(|error| error.without_url().to_string())?;
        let response = client
            .get(endpoint(base_url)?)
            .send()
            .await
            .map_err(|error| error.without_url().to_string())?;

        if response.status().is_success() {
            Ok(())
        } else {
            Err(format!("server returned HTTP {}", response.status()))
        }
    }

    pub(crate) fn endpoint(base_url: &str) -> Result<Url, String> {
        let mut url = Url::parse(base_url).map_err(|_| "invalid server URL")?;
        if !matches!(url.scheme(), "http" | "https")
            || url.host().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err(
                "expected an HTTP(S) server URL without credentials, query, or fragment".into(),
            );
        }
        url.path_segments_mut()
            .map_err(|()| "invalid server URL path")?
            .pop_if_empty()
            .push("healthz");
        Ok(url)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn appends_health_path_to_base_url() {
        let url = super::health::endpoint("https://example.test/checklist/").unwrap();
        assert_eq!(url.as_str(), "https://example.test/checklist/healthz");
    }
}
