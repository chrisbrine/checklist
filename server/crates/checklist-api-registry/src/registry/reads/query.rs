use axum::extract::{Query, rejection::QueryRejection};
use checklist_store_core::Error;

pub(in crate::registry) fn typed_query<T>(
    query: Result<Query<T>, QueryRejection>,
) -> Result<T, Error> {
    query
        .map(|Query(value)| value)
        .map_err(|_| Error::InvalidInput)
}

#[cfg(test)]
pub(in crate::registry) fn rejects_unknown<T: serde::de::DeserializeOwned>() {
    let uri = "/?private_raw_field=private_raw_value".parse().unwrap();
    let result = typed_query(Query::<T>::try_from_uri(&uri));
    assert!(matches!(result, Err(Error::InvalidInput)));
}
