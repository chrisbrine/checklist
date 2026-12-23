use super::fence::fence_deletion_writer;
use super::*;

impl DecisionContext<'_> {
    pub async fn prepare_deletion(
        &self,
        caller: Caller<'_>,
        scope: Scope<'_>,
        run: &OperationRun,
    ) -> Result<PreparedDeletion, Error> {
        let project = scope.project().ok_or(Error::InvalidInput)?;
        let (args, command_id, proof) = operation_intent(run, Method::RoundDelete)?;
        let auth = self.binding(caller, scope, proof)?;
        let mut receipts = self.scans.of(run.id());
        let started = std::time::Instant::now();
        let (mut db, _) = self.primary.begin(Lane::Snapshot).await?;
        let plan = async {
            if live_scope(&mut db, caller, project).await? != scope {
                return Err(Fault::rule("FORBIDDEN"));
            }
            authorize(&mut db, &auth, Method::RoundDelete, project, command_id).await?;
            let own = (auth.principal.as_str(), command_id);
            engine::prepare_deletion(&mut db, project, args, own, &mut receipts).await
        }
        .await;
        db.commit().await?;
        let receipts = Arc::new(receipts);
        self.scans.keep(run.id(), &receipts);
        Ok(PreparedDeletion {
            command_id: command_id.to_owned(),
            proof,
            binding: auth.binding,
            intent: checklist_store_admission::CommandDigest::from_normalized(
                Method::RoundDelete.name(),
                Some(project),
                args,
            )?,
            plan: Some(plan),
            receipts,
            elapsed: started.elapsed().as_secs_f64(),
        })
    }

    /// One deletion pass, including the writer's fresh lease and grant fence.
    pub async fn advance_deletion<P: Authorize>(
        &self,
        request: DeletionRun<'_, P>,
        prepared: &mut PreparedDeletion,
    ) -> Result<DeletionProgress, Error> {
        let project = request.scope.project().ok_or(Error::InvalidInput)?;
        let (args, command, proof) = operation_intent(request.run, Method::RoundDelete)?;
        let auth = self.binding(request.caller, request.scope, proof)?;
        let intent = checklist_store_admission::CommandDigest::from_normalized(
            Method::RoundDelete.name(),
            Some(project),
            args,
        )?;
        if prepared.command_id != command
            || prepared.proof != proof
            || prepared.binding != auth.binding
            || prepared.intent != intent
        {
            return Err(Error::Conflict);
        }
        let operation = request
            .lease
            .target_id
            .parse()
            .map_err(|_| Error::LeaseLost)?;
        let receipts = prepared.receipts.clone();
        let context = DeletionContext {
            project,
            args,
            auth: &auth,
            command,
            operation,
            elapsed: prepared.elapsed,
            receipts: &receipts,
        };
        let progress = self.advance_context(request, &context, prepared).await?;
        if progress == DeletionProgress::Finished {
            self.scans.forget(operation);
        }
        Ok(progress)
    }

    async fn advance_context<P: Authorize>(
        &self,
        request: DeletionRun<'_, P>,
        context: &DeletionContext<'_>,
        prepared: &mut PreparedDeletion,
    ) -> Result<DeletionProgress, Error> {
        let DeletionRun {
            caller,
            scope,
            run,
            lease,
            policy,
        } = request;
        let plan = match prepared.plan.as_ref().ok_or(Error::Conflict)? {
            Ok(PreparedDeletionPlan::Scanning) => {
                *prepared = self.prepare_deletion(caller, scope, run).await?;
                return Ok(DeletionProgress::Committed);
            }
            Ok(plan) => plan,
            Err(_) => return self.finish_failed_plan(request, context, prepared).await,
        };
        let terminal_result = match self.deletion_step(&request, context, plan).await? {
            StepCompletion::Progress(progress) => return Ok(progress),
            StepCompletion::Refresh => {
                *prepared = self.prepare_deletion(caller, scope, run).await?;
                return Ok(DeletionProgress::Committed);
            }
            StepCompletion::Expired => {
                self.admission
                    .finish_operation((caller, scope), run, lease, policy, async |_| {
                        Err(Error::ResultExpired)
                    })
                    .await?;
                return Ok(DeletionProgress::Finished);
            }
            StepCompletion::Terminal(result) => result,
        };
        self.finish_deletion_context(request, context, plan, terminal_result)
            .await?;
        prepared.plan = None;
        Ok(DeletionProgress::Finished)
    }

    async fn finish_deletion_context<P: Authorize>(
        &self,
        request: DeletionRun<'_, P>,
        context: &DeletionContext<'_>,
        plan: &PreparedDeletionPlan,
        terminal_result: Result<Option<String>, Fault>,
    ) -> Result<(), Error> {
        let DeletionRun {
            caller,
            scope,
            run,
            lease,
            policy,
        } = request;
        self.admission
            .finish_operation((caller, scope), run, lease, policy, async |db| {
                let result = async {
                    let journal = terminal_result?;
                    engine::lock_deletion_graph(db, context.project).await?;
                    authorize(
                        db,
                        context.auth,
                        Method::RoundDelete,
                        context.project,
                        context.command,
                    )
                    .await?;
                    engine::finalize_deletion(db, context, plan, journal).await
                }
                .await;
                terminal(
                    db,
                    Method::RoundDelete,
                    context.project,
                    context.args,
                    context.auth,
                    result,
                )
                .await
            })
            .await?;
        Ok(())
    }

    async fn finish_failed_plan<P: Authorize>(
        &self,
        request: DeletionRun<'_, P>,
        context: &DeletionContext<'_>,
        prepared: &mut PreparedDeletion,
    ) -> Result<DeletionProgress, Error> {
        let DeletionRun {
            caller,
            scope,
            run,
            lease,
            policy,
        } = request;
        let failed = prepared.plan.take().ok_or(Error::Conflict)?;
        self.admission
            .finish_operation((caller, scope), run, lease, policy, async |db| {
                terminal(
                    db,
                    Method::RoundDelete,
                    context.project,
                    context.args,
                    context.auth,
                    failed.map(|_| Value::Null),
                )
                .await
            })
            .await?;
        Ok(DeletionProgress::Finished)
    }

    async fn deletion_step<P: Authorize>(
        &self,
        request: &DeletionRun<'_, P>,
        context: &DeletionContext<'_>,
        plan: &PreparedDeletionPlan,
    ) -> Result<StepCompletion, Error> {
        let (mut db, installation) = self.primary.begin(Lane::Write).await?;
        let admission = fence_deletion_writer(
            &mut db,
            context,
            (request.caller, request.scope),
            request.lease,
            request.policy,
            (installation.authority_epoch, self.primary.identity()),
        )
        .await;
        if matches!(admission, Err(Error::ResultExpired)) {
            db.rollback().await?;
            return Ok(StepCompletion::Expired);
        }
        admission?;
        let step = async {
            authorize(
                &mut db,
                context.auth,
                Method::RoundDelete,
                context.project,
                context.command,
            )
            .await?;
            engine::step_deletion(&mut db, context, plan).await
        }
        .await;
        finish_step(db, request.lease, step).await
    }

    /// Publish the successor of the exact admitted source observation.
    pub async fn finish_successor<P: Authorize>(
        &self,
        request: DeletionRun<'_, P>,
    ) -> Result<(), Error> {
        let DeletionRun {
            caller,
            scope,
            run,
            lease,
            policy,
        } = request;
        let method = Method::RoundSuccessor;
        let project = scope.project().ok_or(Error::InvalidInput)?;
        let (args, command, proof) = operation_intent(run, method)?;
        let auth = self.binding(caller, scope, proof)?;
        self.admission.finish_operation((caller, scope), run, lease, policy, async |db| {
            let result = async {
                sqlx::query(
                    "SELECT singleton FROM checklist.epic_reference_fence WHERE singleton FOR SHARE",
                ).fetch_one(&mut *db).await?;
                checklist_store_core::lock_project_work(db, project).await?;
                authorize(db, &auth, method, project, command).await?;
                engine::apply_successor(db, project, args, &auth).await
            }.await;
            terminal(db, method, project, args, &auth, result).await
        }).await
    }
}

enum StepCompletion {
    Progress(DeletionProgress),
    Refresh,
    Expired,
    Terminal(Result<Option<String>, Fault>),
}

async fn finish_step(
    mut db: sqlx::Transaction<'static, sqlx::Postgres>,
    lease: &Lease,
    step: Result<DeletionStep, Fault>,
) -> Result<StepCompletion, Error> {
    match step {
        Ok(DeletionStep::Committed) => {
            require_live_lease(&mut db, lease).await?;
            checklist_store_core::mark_semantic(&mut db).await?;
            db.commit().await?;
            Ok(StepCompletion::Progress(DeletionProgress::Committed))
        }
        Ok(DeletionStep::Refresh) => {
            db.rollback().await?;
            Ok(StepCompletion::Refresh)
        }
        Ok(DeletionStep::Waiting(reason)) => {
            db.rollback().await?;
            Ok(StepCompletion::Progress(DeletionProgress::Waiting(reason)))
        }
        Ok(DeletionStep::Ready(receipt)) => {
            require_live_lease(&mut db, lease).await?;
            db.commit().await?;
            Ok(StepCompletion::Terminal(Ok(receipt)))
        }
        Err(error) => {
            db.rollback().await?;
            Ok(StepCompletion::Terminal(Err(error)))
        }
    }
}
