use super::*;
impl Page {
    pub(super) fn local_request(
        &mut self,
        req: &BridgeRequest,
        direct: bool,
        reply: &mut BridgeReply,
    ) -> Result<bool> {
        if req.operation == BridgeOperation::Place
            && let Some(result) = self.capability(req.field("place"), direct, reply)
        {
            return result;
        }
        self.local(req, reply)?;
        Ok(false)
    }

    fn capability(
        &mut self,
        place: &str,
        direct: bool,
        reply: &mut BridgeReply,
    ) -> Option<Result<bool>> {
        if !self.ready {
            return (direct || place.starts_with("capture_"))
                .then(|| Err(anyhow::anyhow!("page is not ready")));
        }
        let action =
            match capabilities::prepare(place, self.bridge.scope(), &mut self.clipboard, direct) {
                Ok(request) => request?,
                Err(error) => return Some(Err(error)),
            };
        Some(match action {
            capabilities::Request::Response(value) => {
                reply.data = value.as_object().cloned().unwrap_or_default();
                Ok(false)
            }
            capabilities::Request::Work(work) => self
                .worker
                .try_send((
                    reply.number.parse().expect("bridge sequence"),
                    crate::runtime::Job::Capability(work),
                ))
                .map(|()| true)
                .map_err(|_| anyhow::anyhow!("workspace busy")),
        })
    }

    pub(super) fn folder_request<'a>(&self, req: &'a BridgeRequest, ok: bool) -> Option<&'a str> {
        if !ok || !self.ready || req.operation != BridgeOperation::Place {
            return None;
        }
        req.field("place").strip_prefix("verify-folder:")
    }

    pub(super) fn verify_folder(
        &self,
        web: &WebView,
        project: &str,
        mut reply: BridgeReply,
        number: u64,
    ) -> Result<()> {
        if self.bridge.scope().allows_project(Some(project)) {
            match crate::workspace::Selection::pick(project) {
                Ok(None) => {
                    reply.data.insert("cancelled".into(), json!(true));
                    return deliver(web, "reply", &reply);
                }
                Ok(Some(selection)) => {
                    if self
                        .worker
                        .try_send((number, crate::runtime::Job::Verify(selection)))
                        .is_ok()
                    {
                        return Ok(());
                    }
                }
                Err(_) => {}
            }
        }
        deliver(
            web,
            "reply",
            &BridgeReply::failure(
                self.bridge.view(),
                number,
                &DesktopError::HostHook("workspace unavailable"),
            ),
        )
    }
}
