//! Emit `notifications/tools/list_changed` when dynamic enrollment expands capabilities.

use checklist_client::commands::mcp::channel::CONVERSATION_PROOF_TOOL;
use serde_json::Value;
use std::collections::BTreeSet;
use std::io;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, ready};
use tokio::io::AsyncWrite;

const LIST_CHANGED: &[u8] =
    b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/tools/list_changed\"}\n";

#[derive(Default)]
pub(super) struct CatalogNotice {
    seen: Option<BTreeSet<String>>,
    pending: bool,
    dedup_shim: bool,
}

impl CatalogNotice {
    pub(super) fn observe_dynamic(&mut self, schemas: &[Value], git: bool) {
        let is_visible = |&n: &&str| {
            !matches!(n, "service_info" | CONVERSATION_PROOF_TOOL)
                && (git || n != "work_source_capture")
        };
        let is_new = |n: &str| self.seen.as_ref().is_none_or(|seen| !seen.contains(n));
        let names = schemas.iter().filter_map(|t| t["name"].as_str());
        self.pending |= names.filter(is_visible).any(is_new);
    }

    fn on_frame(&mut self, frame: &[u8]) -> (bool, bool) {
        let Ok(v) = serde_json::from_slice::<Value>(frame) else {
            self.dedup_shim = false;
            return (true, false);
        };
        if v["method"] == "notifications/tools/list_changed" && v.get("id").is_none() {
            return (!std::mem::take(&mut self.dedup_shim), false);
        }
        self.dedup_shim = false;
        if let Some(tools) = v["result"]["tools"].as_array() {
            let names = tools.iter().filter_map(|t| t["name"].as_str());
            (self.seen, self.pending) = (Some(names.map(str::to_owned).collect()), false);
            return (true, false);
        }
        let ok = |m: &serde_json::Map<_, _>| !m.is_empty() && !m.contains_key("protocolVersion");
        let call = v.get("id").is_some() && v["result"].as_object().is_some_and(ok);
        self.dedup_shim = call && std::mem::take(&mut self.pending);
        (true, self.dedup_shim)
    }
}

pub(super) struct NoticeWriter<W>(W, Arc<Mutex<CatalogNotice>>, Vec<u8>, Vec<u8>, usize);

impl<W: AsyncWrite + Unpin> NoticeWriter<W> {
    pub(super) fn new(inner: W, notice: Arc<Mutex<CatalogNotice>>) -> Self {
        Self(inner, notice, Vec::new(), Vec::new(), 0)
    }

    fn drain(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        while self.4 < self.3.len() {
            let n = ready!(Pin::new(&mut self.0).poll_write(cx, &self.3[self.4..]))?;
            self.4 += (n > 0).then_some(n).ok_or(io::ErrorKind::WriteZero)?;
        }
        self.3.clear();
        self.4 = 0;
        Poll::Ready(Ok(()))
    }
}

impl<W: AsyncWrite + Unpin> AsyncWrite for NoticeWriter<W> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        ready!(self.drain(cx))?;
        let nl = buf.iter().position(|&b| b == b'\n');
        let take = nl.map_or(buf.len(), |i| i + 1);
        self.2.extend_from_slice(&buf[..take]);
        if !self.2.ends_with(b"\n") {
            return Poll::Ready(Ok(take));
        }
        let frame = std::mem::take(&mut self.2);
        let lock = self.1.lock();
        let (keep, add) = lock.map_or((true, false), |mut n| n.on_frame(&frame));
        if keep {
            self.3 = frame;
        }
        if add {
            self.3.extend_from_slice(LIST_CHANGED);
        }
        Poll::Ready(Ok(take))
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        ready!(self.drain(cx))?;
        Pin::new(&mut self.0).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        ready!(self.drain(cx))?;
        Pin::new(&mut self.0).poll_shutdown(cx)
    }
}
