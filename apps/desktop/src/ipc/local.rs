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
        if let Some(rest) = place.strip_prefix("native:")
            && let Some((op, _)) = rest.split_once(':')
            && crate::media::is_native_operation(op)
            && !crate::media::allows_request(&self.capabilities, op)
        {
            return Some(Err(anyhow::anyhow!("capability unavailable")));
        }
        if let Some(raw) = place.strip_prefix("native:media_still:") {
            return Some(self.media_still(raw, direct, reply));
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

    fn media_still(&mut self, raw: &str, direct: bool, reply: &mut BridgeReply) -> Result<bool> {
        anyhow::ensure!(
            direct && crate::media::allows_request(&self.capabilities, "media_still"),
            "capability unavailable"
        );
        let proposal = crate::media::dwell::StillProposal::parse(raw, self.bridge.scope())?;
        let view = self.bridge.view();
        match self.media.propose_still(view, proposal) {
            crate::media::dwell::ProposalOutcome::Away { credited } => {
                set_reply_json(reply, json!({"accepted": true, "credited": credited}));
                Ok(false)
            }
            crate::media::dwell::ProposalOutcome::WaitingForVisibility { credited } => {
                set_reply_json(
                    reply,
                    json!({"accepted": true, "verified": true, "credited": credited}),
                );
                Ok(false)
            }
            crate::media::dwell::ProposalOutcome::DwellActive { deadline, credited } => {
                let proxy = self.proxy.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(deadline).await;
                    let _ = proxy.send_event(Signal::DwellTick);
                });
                set_reply_json(
                    reply,
                    json!({"accepted": true, "verified": true, "credited": credited}),
                );
                Ok(false)
            }
            crate::media::dwell::ProposalOutcome::NeedsVerification { key, cached_motion } => {
                let job = crate::media::verify::VerifyStillJob {
                    view,
                    key,
                    cached_motion,
                    media: self.media.clone(),
                    proxy: self.proxy.clone(),
                };
                self.worker
                    .try_send((
                        reply.number.parse().expect("bridge sequence"),
                        crate::runtime::Job::Capability(Box::new(capabilities::Work::VerifyStill(
                            job,
                        ))),
                    ))
                    .map(|()| true)
                    .map_err(|_| anyhow::anyhow!("workspace busy"))
            }
        }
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

fn set_reply_json(reply: &mut BridgeReply, value: serde_json::Value) {
    reply.data = value.as_object().cloned().unwrap_or_default();
}
