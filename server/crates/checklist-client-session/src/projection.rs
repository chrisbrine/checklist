use super::{Error, Session, validate_name};
use checklist_client_transport::projection::ProjectionCache;
use reqwest::Method;
use serde_json::Value;

impl Session {
    /// Keep one representation and its validator within the original session and query.
    pub fn projection<'a>(
        &'a self,
        name: &'a str,
        query: &'a [(String, String)],
    ) -> Result<Projection<'a>, Error> {
        validate_name(name)?;
        Ok(Projection {
            session: self,
            name,
            query,
            cache: ProjectionCache::default(),
        })
    }
}

pub struct Projection<'a> {
    session: &'a Session,
    name: &'a str,
    query: &'a [(String, String)],
    cache: ProjectionCache,
}

impl Projection<'_> {
    pub fn invalidate(&mut self) {
        self.cache.invalidate();
    }

    pub async fn refresh(&mut self) -> Result<Value, Error> {
        let request =
            self.session
                .request_with_query(Method::GET, &["v1", "queries", self.name], self.query);
        self.cache.refresh(request).await
    }
}
