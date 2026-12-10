use super::*;
use checklist_domain::authority::BatchClaimScope;

impl Mcp {
    pub(super) async fn tool<D, V>(
        &mut self,
        (id, params): (&Value, &mut Value),
        deadline: Option<Instant>,
        dispatch: D,
        check: &mut channel::LiveBinding<'_, V>,
    ) -> Result<Value, Error>
    where
        D: AsyncFnOnce(Option<Uuid>) -> Result<(), Error>,
        V: AsyncFnMut(bool) -> std::io::Result<Option<Value>>,
    {
        if attachment_metadata_call(params) {
            dispatch(None).await?;
            return self.http(id, "tools/call", params, deadline, check).await;
        }
        let intent = ToolIntent::parse(params)?;
        let Some(tool) = self
            .write_spec(&intent.name, intent.prior_id, deadline, check)
            .await?
        else {
            // Forward reads and absent names for the server's scoped decision.
            dispatch(None).await?;
            return self.http(id, "tools/call", params, deadline, check).await;
        };

        if let Some(command) = intent.prior_id
            && !self.pending.contains_key(&command)
        {
            place_id(params, tool.id_in_arguments, intent.arg_field, command);
            return self
                .replay_retained((id, params, deadline), command, (dispatch, check))
                .await;
        }
        self.admit_tool((id, params, deadline), tool, intent, dispatch, check)
            .await
    }

    async fn admit_tool<V>(
        &mut self,
        (id, params, deadline): (&Value, &mut Value, Option<Instant>),
        tool: Tool,
        intent: ToolIntent,
        dispatch: impl AsyncFnOnce(Option<Uuid>) -> Result<(), Error>,
        check: &mut channel::LiveBinding<'_, V>,
    ) -> Result<Value, Error>
    where
        V: AsyncFnMut(bool) -> std::io::Result<Option<Value>>,
    {
        let ToolIntent {
            name,
            logical_args,
            arg_field,
            prior_id,
        } = intent;

        let verify_files = prior_id.is_none() && check.source.is_some();
        let batch = batch_scope(&name, &logical_args, verify_files)?;
        let requests = if prior_id.is_none() {
            match file_scopes::requested(&name, &logical_args) {
                Ok(requests) => requests,
                Err(code) => return Ok(tool_error(id.clone(), code, "Invalid file scopes", None)),
            }
        } else {
            Vec::new()
        };
        let intent = intent_digest(&name, &logical_args)?;
        let scope = (tool, !requests.is_empty(), batch.as_ref());
        let (command, mut new_pending) =
            self.admission(prior_id, name, intent, scope, check).await?;
        let proof_failure =
            |code| tool_error(id.clone(), code, "File scope verification failed", None);
        if let Some(pending) = &mut new_pending {
            pending.file_scope_proof = match file_scopes::prepare(
                (&pending.name, logical_args),
                &mut pending.admission,
                check.source,
                requests,
                deadline.unwrap_or_else(|| Instant::now() + REQUEST_TIME),
            )
            .await
            {
                Ok(proof) => proof,
                Err(code) => return Ok(proof_failure(code)),
            };
        }

        place_id(params, tool.id_in_arguments, arg_field, command);
        self.dispatch_admitted(
            (id, params, deadline),
            command,
            new_pending,
            (dispatch, check),
        )
        .await
    }

    async fn dispatch_admitted<V>(
        &mut self,
        (id, params, deadline): (&Value, &mut Value, Option<Instant>),
        command: Uuid,
        new_pending: Option<Pending>,
        (dispatch, check): (
            impl AsyncFnOnce(Option<Uuid>) -> Result<(), Error>,
            &mut channel::LiveBinding<'_, V>,
        ),
    ) -> Result<Value, Error>
    where
        V: AsyncFnMut(bool) -> std::io::Result<Option<Value>>,
    {
        let replay = new_pending.is_none();
        let prior = replay.then_some(command);
        let dispatch_error = |error| prior.map_or(error, Error::Unknown);
        let pending = new_pending
            .as_ref()
            .unwrap_or_else(|| &self.pending[&command]);
        if !file_scopes::add_metadata(
            id,
            params,
            &pending.admission,
            pending.file_scope_proof.as_ref(),
        )? {
            return Ok(tool_error(
                id.clone(),
                "PAYLOAD_TOO_LARGE",
                "Scoped command exceeds the MCP body limit",
                None,
            ));
        }
        // The shim receives the ID before an upstream attempt can commit.
        dispatch(Some(command)).await.map_err(dispatch_error)?;
        check.verify().await.map_err(dispatch_error)?;
        if let Some(pending) = new_pending {
            self.pending.insert(command, pending);
        }

        self.finish_write(id, params, command, (deadline, replay), check)
            .await
    }

    async fn replay_retained<D, V>(
        &self,
        (id, params, deadline): (&Value, &Value, Option<Instant>),
        command: Uuid,
        (dispatch, check): (D, &mut channel::LiveBinding<'_, V>),
    ) -> Result<Value, Error>
    where
        D: AsyncFnOnce(Option<Uuid>) -> Result<(), Error>,
        V: AsyncFnMut(bool) -> std::io::Result<Option<Value>>,
    {
        // A caller-selected ID may recover a receipt. Fresh execution requires
        // an admission minted by the server.
        dispatch(Some(command))
            .await
            .map_err(|_| Error::Unknown(command))?;
        check.verify().await.map_err(|_| Error::Unknown(command))?;
        let reply = self.pending_reply(id, params, command, deadline, check);
        proven_reply(reply.await, command, true)
    }

    async fn write_spec(
        &mut self,
        name: &str,
        prior_id: Option<Uuid>,
        deadline: Option<Instant>,
        check: &mut channel::LiveBinding<
            '_,
            impl AsyncFnMut(bool) -> std::io::Result<Option<Value>>,
        >,
    ) -> Result<Option<Tool>, Error> {
        let prior = prior_id.and_then(|command| self.pending.get(&command));
        if let Some(pending) = prior.filter(|pending| pending.name == name) {
            return Ok(Some(Tool {
                read_only: false,
                id_in_arguments: pending.id_in_arguments,
            }));
        }
        let explicit_write = prior_id.filter(|_| !channel::receipt_read(name));
        match self.tool_spec(name, deadline, check).await {
            Ok(Some(tool)) => Ok((!tool.read_only).then_some(tool)),
            Ok(None) if let Some(command) = explicit_write => Err(Error::Unknown(command)),
            Ok(None) => Ok(None),
            Err(error) => Err(explicit_write.map_or(error, Error::Unknown)),
        }
    }

    async fn admission(
        &self,
        prior_id: Option<Uuid>,
        name: String,
        intent: Digest,
        (tool, scoped, batch): (Tool, bool, Option<&BatchClaimScope>),
        check: &mut channel::LiveBinding<
            '_,
            impl AsyncFnMut(bool) -> std::io::Result<Option<Value>>,
        >,
    ) -> Result<(Uuid, Option<Pending>), Error> {
        if let Some(command) = prior_id {
            return (self.pending[&command].intent == intent)
                .then_some((command, None))
                .ok_or(Error::Invalid(
                    "retry must use the original tool and arguments",
                ));
        }
        if let Some((command, _)) = self
            .pending
            .iter()
            .find(|(_, pending)| pending.intent == intent)
        {
            return Err(Error::Unknown(*command));
        }
        if self.pending.len() == MAX_PENDING {
            return Err(Error::Invalid(
                "recover an unresolved command before submitting more",
            ));
        }
        let admission = if scoped || batch.is_some() {
            check.send(self.session.admit_file_scopes(batch)).await?
        } else {
            check.send(self.session.admit()).await?
        };
        let command = admission.command_id;
        if self.pending.contains_key(&command) {
            return Err(Error::Protocol("duplicate server command admission"));
        }
        Ok((
            command,
            Some(Pending {
                name,
                id_in_arguments: tool.id_in_arguments,
                intent,
                admission,
                file_scope_proof: None,
            }),
        ))
    }
}

fn batch_scope(
    method: &str,
    args: &Map<String, Value>,
    verify_files: bool,
) -> Result<Option<BatchClaimScope>, Error> {
    if method != "batch_claim" || !verify_files {
        return Ok(None);
    }
    let get = |field| args.get(field).and_then(Value::as_str).map(str::to_owned);
    Ok(Some(BatchClaimScope {
        project_id: get("project_id").ok_or(Error::Invalid("missing project_id"))?,
        batch_id: get("batch_id").ok_or(Error::Invalid("missing batch_id"))?,
    }))
}
