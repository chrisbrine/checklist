use super::{Caller, Failure, ObjectCommands, Routes, audience, command};
use axum::{
    Router,
    extract::{Query, Request, State},
    http::StatusCode,
    response::Response,
    routing::{get, post},
};
use checklist_domain::identity::identifier_valid;
use checklist_object_operations::versions::missing::{self, Census, Family};
use checklist_object_operations::versions::{Authority, Error as ObjectsError, Issuer, Objects};
use checklist_store_core::{AuthError, Error, Identity, Lane, check_identity};
use checklist_store_runtime::identity::IdentityService;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{PgConnection, Postgres, Transaction};
mod catalog_settlement;
mod inventory;
mod report;
mod settlement;
use report::{Lists, report};

pub const ATTACHMENT_MISSING_LIST_PATH: &str = "/v1/queries/attachment_missing_list";
pub const ATTACHMENT_MISSING_SETTLE_PATH: &str = "/v1/commands/attachment_missing_settle";
pub const STORAGE_MISSING_LIST_PATH: &str = "/v1/queries/storage_missing_list";
pub const STORAGE_MISSING_SETTLE_PATH: &str = "/v1/commands/storage_missing_settle";

pub(super) fn router() -> Router<Routes> {
    Router::new()
        .route(
            ATTACHMENT_MISSING_LIST_PATH,
            get(|State(routes), request| census(routes, request, true)),
        )
        .route(
            STORAGE_MISSING_LIST_PATH,
            get(|State(routes), request| census(routes, request, false)),
        )
        .route(
            ATTACHMENT_MISSING_SETTLE_PATH,
            post(|State(routes), request| {
                command::handle(routes, command::Action::SettleOriginal, request)
            }),
        )
        .route(
            STORAGE_MISSING_SETTLE_PATH,
            post(|State(routes), request| {
                command::handle(routes, command::Action::SettleStorage, request)
            }),
        )
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct CensusQuery {
    project_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    limit: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    after: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    after_attachment_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    include_global: Option<bool>,
}

async fn census(routes: Routes, request: Request, original: bool) -> Response {
    let (parts, _) = request.into_parts();
    let result = async {
        let access = Caller::bearer(&parts.headers)?;
        let Query(query) =
            Query::<CensusQuery>::try_from_uri(&parts.uri).map_err(|_| Failure::invalid())?;
        let mut args = serde_json::to_value(&query).map_err(|_| Failure::invalid())?;
        args.as_object_mut()
            .expect("serialized census object")
            .remove("project_id");
        let key = (!original).then_some(&routes.cursor_key);
        let data = routes
            .commands
            .missing_census(access, &query.project_id, args, key)
            .await?;
        Ok(json!({"data":data}))
    }
    .await;
    routes.respond(&parts.extensions, result)
}

impl ObjectCommands {
    pub async fn missing_originals(
        &self,
        access: &str,
        project: &str,
        args: Value,
    ) -> Result<Value, Failure> {
        self.missing_census(access, project, args, None).await
    }

    pub async fn missing_storage(
        &self,
        access: &str,
        project: &str,
        args: Value,
        key: &[u8; 32],
    ) -> Result<Value, Failure> {
        self.missing_census(access, project, args, Some(key)).await
    }

    async fn missing_census(
        &self,
        access: &str,
        project: &str,
        args: Value,
        key: Option<&[u8; 32]>,
    ) -> Result<Value, Failure> {
        let list = Lists::parse(args, key.is_none())?;
        missing::run_census(self.inspect_census(access, project, list, key)).await
    }

    async fn inspect_census(
        &self,
        access: &str,
        project: &str,
        list: Lists,
        key: Option<&[u8; 32]>,
    ) -> Result<Value, Failure> {
        let method = if key.is_some() {
            "storage_missing_list"
        } else {
            "attachment_missing_list"
        };
        let scope = self.census_scope(access, project, method).await?;
        let issuer = Issuer {
            id: &scope.issuer_id,
            owner: scope.owner,
            capability: method,
            write: false,
        };
        let census = Census::new(project, (&scope.authority, &issuer), list.criteria(), key)?;
        let inventory = missing::census_within(2, async {
            let mut db = self.census_snapshot(&scope).await?;
            let inventory = inventory::read(
                &mut db,
                project,
                key.is_none(),
                list.include_global,
                census.start(),
            )
            .await?;
            db.commit().await.map_err(Error::from)?;
            Ok::<_, Failure>(inventory)
        })
        .await?;
        let page = census.inspect(inventory, &self.objects).await;
        let current = self.census_scope(access, project, method).await?;
        if scope != current {
            return Err(Error::Unauthorized.into());
        }
        Ok(report(project, key.is_none(), list.include_global, page?))
    }

    async fn census_scope(
        &self,
        access: &str,
        project: &str,
        method: &'static str,
    ) -> Result<CensusScope, Failure> {
        let (mut db, subject) = self
            .identity
            .authenticate_transaction(access, audience(access))
            .await
            .map_err(census_lane)?;
        if !identifier_valid(project) {
            return Err(Failure::invalid());
        }
        let caller = Caller { access, subject };
        let issuer = caller.issuer(method, false);
        let authority = issuer.lock(&mut db, project).await?;
        let server_id =
            sqlx::query_scalar("SELECT server_id FROM checklist.installation WHERE singleton")
                .fetch_one(&mut *db)
                .await
                .map_err(Error::from)?;
        let store = Identity {
            server_id,
            incarnation: authority.incarnation,
        };
        db.commit().await.map_err(Error::from)?;
        Ok(CensusScope {
            store,
            authority,
            issuer_id: issuer.id.to_owned(),
            owner: issuer.owner,
        })
    }

    async fn census_snapshot(
        &self,
        scope: &CensusScope,
    ) -> Result<Transaction<'static, Postgres>, Failure> {
        // Keep inventory on the verified store view without locking the
        // bearer, issuer, workspace or project grants during object HEADs.
        let mut db = self.transaction().await?;
        sqlx::raw_sql("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY; SET LOCAL statement_timeout='1500ms'")
            .execute(&mut *db)
            .await
            .map_err(Error::from)?;
        let installation = check_identity(&mut db, scope.store, Some(Lane::Snapshot))
            .await
            .map_err(|error| census_lane(error.into()))?;
        if installation.authority_epoch != scope.authority.epoch {
            return Err(Error::Unauthorized.into());
        }
        Ok(db)
    }
}

#[derive(Eq, PartialEq)]
struct CensusScope {
    store: Identity,
    authority: Authority,
    issuer_id: String,
    owner: bool,
}

fn census_lane(error: AuthError) -> Failure {
    match error {
        AuthError::Store(Error::Unauthorized) | AuthError::Unauthenticated => error.into(),
        AuthError::Store(_) => Failure::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "STORAGE_CENSUS_READ_LANE_UNAVAILABLE",
        ),
    }
}

#[derive(Clone)]
pub(super) struct Settlement(Selection);

#[derive(Clone)]
enum Selection {
    Project(settlement::Selection),
    Catalog(catalog_settlement::Selection),
}

impl Settlement {
    pub(super) fn parse(args: Value, original: bool) -> Result<Self, ObjectsError> {
        if !original && args["family"] == Family::HistoricalBackupCatalog.name() {
            return catalog_settlement::Selection::parse(args)
                .map(Selection::Catalog)
                .map(Self);
        }
        settlement::Selection::parse(args, original)
            .map(Selection::Project)
            .map(Self)
    }
}

#[derive(Clone)]
pub(super) struct Inspected(Observation);

#[derive(Clone)]
enum Observation {
    Project(Box<settlement::Observation>),
    Catalog(catalog_settlement::Observation),
}

pub(super) async fn observe(
    identity: &IdentityService,
    objects: &Objects,
    caller: &Caller<'_>,
    issuer: &Issuer<'_>,
    project: &str,
    selection: &Settlement,
) -> Result<Inspected, Failure> {
    if matches!(selection.0, Selection::Catalog(_)) && !issuer.owner {
        return Err(Error::Unauthorized.into());
    }
    let (mut db, _) = identity
        .authenticate_transaction(caller.access, caller.subject.audience())
        .await?;
    let authority = issuer.lock(&mut db, project).await?;
    let observation = match &selection.0 {
        Selection::Catalog(selection) => Observation::Catalog(
            catalog_settlement::observe(db, selection, objects, authority).await?,
        ),
        Selection::Project(selection) => {
            let target = settlement::prepare_observation(&mut db, project, selection).await?;
            db.commit().await.map_err(Error::from)?;
            Observation::Project(Box::new(target.inspect(objects, project, authority).await))
        }
    };
    Ok(Inspected(observation))
}

pub(super) async fn settle(
    db: &mut PgConnection,
    project: &str,
    issuer: &Issuer<'_>,
    selection: &Settlement,
    observation: &Inspected,
) -> Result<(Value, bool), ObjectsError> {
    match (&selection.0, &observation.0) {
        (Selection::Catalog(selection), Observation::Catalog(observation)) => {
            catalog_settlement::settle(db, project, issuer, selection, observation).await
        }
        (Selection::Project(selection), Observation::Project(observation)) => {
            settlement::settle(db, project, issuer, selection, observation).await
        }
        _ => Err(ObjectsError::Conflict),
    }
}
