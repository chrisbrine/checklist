//! Serve an in-process S3 stub router on an ephemeral loopback port.

use tokio::net::TcpListener;
use tokio::task::JoinHandle;

/// Bind `127.0.0.1:0`, serve `app` in the background and return its origin and task.
pub(crate) async fn serve(app: axum::Router) -> (String, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}"), handle)
}
