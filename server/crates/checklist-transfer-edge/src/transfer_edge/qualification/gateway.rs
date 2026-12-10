use super::{Gateway, HOST, Method, Response, SignedTransfer};

impl Gateway {
    pub(super) fn request(
        &self,
        signed: &SignedTransfer,
        method: Method,
    ) -> reqwest::RequestBuilder {
        let mut url = signed.url.clone();
        url.set_port(Some(self.address.port())).unwrap();
        self.client
            .request(method, url)
            .headers(signed.headers.clone())
            .header("host", HOST)
    }

    pub(super) async fn put(&self, grant: &SignedTransfer, body: Vec<u8>) -> Response {
        self.request(grant, Method::PUT)
            .body(body)
            .send()
            .await
            .unwrap_or_else(|_| panic!("PUT response"))
    }

    pub(super) async fn get(&self, grant: &SignedTransfer) -> Response {
        self.request(grant, Method::GET)
            .send()
            .await
            .unwrap_or_else(|_| panic!("GET response"))
    }
}
