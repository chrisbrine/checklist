//! Process-wide single-flight OAuth token rotation and 1-retry execution guard (`CL-1031`).
use std::collections::HashMap;
use std::sync::{Arc, Mutex as StdMutex, OnceLock, Weak};

use checklist_integration_core::DownloadedAttachment;
use tokio::sync::Mutex as AsyncMutex;

use crate::client::IntegrationEdgeClient;
use crate::error::EdgeClientError;
use crate::protocol::{
    EdgeExecuteRequest, EdgeExecuteResponse, RotatedCiphertextUpdate, StoredCiphertext,
    build_refresh_request, expired_oauth_refusal, is_oauth_refresh_required,
    oauth_ciphertext_fields, rejected_oauth_refusal, with_updated_ciphertext,
};

fn connection_refresh_lock(connection_id: &str) -> Arc<AsyncMutex<()>> {
    static LOCKS: OnceLock<StdMutex<HashMap<String, Weak<AsyncMutex<()>>>>> = OnceLock::new();
    let mut guard = LOCKS
        .get_or_init(|| StdMutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    guard.retain(|_, w| w.strong_count() > 0);
    if let Some(existing) = guard.get(connection_id).and_then(Weak::upgrade) {
        return existing;
    }
    let lock = Arc::new(AsyncMutex::new(()));
    guard.insert(connection_id.to_owned(), Arc::downgrade(&lock));
    lock
}

impl IntegrationEdgeClient {
    pub(super) async fn execute_with_refresh(
        &self,
        req: &EdgeExecuteRequest,
    ) -> Result<EdgeExecuteResponse, EdgeClientError> {
        match self.execute_once(req).await {
            Err(err) if is_oauth_refresh_required(&err) => {
                let retry_req = self.prepare_rotated_request(req).await?;
                self.execute_once(&retry_req).await.map_err(no_second_retry)
            }
            other => other,
        }
    }

    pub(super) async fn download_with_refresh(
        &self,
        req: &EdgeExecuteRequest,
        max_bytes: u64,
    ) -> Result<(DownloadedAttachment, Vec<u8>), EdgeClientError> {
        match self.download_attachment_once(req, max_bytes).await {
            Err(err) if is_oauth_refresh_required(&err) => {
                let retry_req = self.prepare_rotated_request(req).await?;
                self.download_attachment_once(&retry_req, max_bytes)
                    .await
                    .map_err(no_second_retry)
            }
            other => other,
        }
    }

    async fn prepare_rotated_request(
        &self,
        req: &EdgeExecuteRequest,
    ) -> Result<EdgeExecuteRequest, EdgeClientError> {
        let (Some((conn_id, sent_ct, host)), Some(store)) =
            (oauth_ciphertext_fields(req), self.rotation_store.as_deref())
        else {
            return Err(expired_oauth_refusal());
        };
        let lock = connection_refresh_lock(conn_id);
        let _guard = lock.lock().await;
        let Some(loaded) = store.load_ciphertext(conn_id).await? else {
            return Err(expired_oauth_refusal());
        };
        if loaded.ciphertext_b64 != sent_ct {
            return Ok(with_updated_ciphertext(req, loaded));
        }
        let refreshed = self
            .refresh_oauth(&build_refresh_request(req, conn_id, host, &loaded))
            .await?;
        let update = RotatedCiphertextUpdate::from_refresh(
            &req.provider_id,
            conn_id,
            loaded.ciphertext_b64,
            &refreshed,
        );
        if store.persist_rotated(update).await? {
            return Ok(with_updated_ciphertext(
                req,
                StoredCiphertext::from_refresh(refreshed),
            ));
        }
        match store.load_ciphertext(conn_id).await? {
            Some(fresh) if fresh.ciphertext_b64 != sent_ct => {
                Ok(with_updated_ciphertext(req, fresh))
            }
            _ => Err(rejected_oauth_refusal()),
        }
    }
}

fn no_second_retry(err: EdgeClientError) -> EdgeClientError {
    if is_oauth_refresh_required(&err) {
        expired_oauth_refusal()
    } else {
        err
    }
}
