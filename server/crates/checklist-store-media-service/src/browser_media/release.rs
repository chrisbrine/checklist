use checklist_domain::identity::decode_secret;
use checklist_object_operations::{reads::close_reader, versions::Error};
use ring::hmac;
use sqlx::PgConnection;
use uuid::Uuid;

pub(super) struct Binding<'a> {
    pub issuer: &'a str,
    pub project: &'a str,
    pub hold: &'a str,
    pub server_id: Uuid,
    pub incarnation: Uuid,
}

impl Binding<'_> {
    pub(super) fn message(&self) -> Vec<u8> {
        serde_json::to_vec(&(
            "checklist.browser_read_release.v1",
            self.server_id,
            self.incarnation,
            self.issuer,
            self.project,
            self.hold,
        ))
        .expect("serializable release binding")
    }
}

pub(super) fn key(secret: &[u8]) -> hmac::Key {
    hmac::Key::new(hmac::HMAC_SHA256, secret)
}

pub(super) struct BrowserRelease<'a> {
    pub issuer: &'a str,
    pub project: &'a str,
    pub hold: &'a str,
    pub deployment: (Uuid, Uuid),
    pub authority: ReleaseAuthority<'a>,
}

pub(super) enum ReleaseAuthority<'a> {
    Reader,
    Secret(&'a str),
}

pub(super) async fn release(
    db: &mut PgConnection,
    request: BrowserRelease<'_>,
) -> Result<bool, Error> {
    let (object, verifier): (Uuid, Vec<u8>) = sqlx::query_as(
        "SELECT object_id,release_verifier::bytea FROM checklist.identity_browser_read_holds
         WHERE hold_id=$1 AND issuer_id=$2 AND project_id=$3",
    )
    .bind(request.hold)
    .bind(request.issuer)
    .bind(request.project)
    .fetch_optional(&mut *db)
    .await?
    .ok_or(Error::Forbidden)?;
    verify(&request, &verifier)?;
    sqlx::query("SELECT singleton FROM checklist.epic_reference_fence WHERE singleton FOR SHARE")
        .execute(&mut *db)
        .await?;
    sqlx::query("SELECT 1 FROM checklist.objects WHERE id=$1 FOR UPDATE")
        .bind(object)
        .execute(&mut *db)
        .await?;
    sqlx::query("SELECT 1 FROM checklist.storage_holds WHERE id=$1 FOR UPDATE")
        .bind(request.hold)
        .execute(&mut *db)
        .await?;
    let closed = sqlx::query(
        "UPDATE checklist.identity_browser_read_holds
         SET admissions_closed_at=COALESCE(admissions_closed_at,clock_timestamp())
         WHERE hold_id=$1 AND issuer_id=$2 AND project_id=$3",
    )
    .bind(request.hold)
    .bind(request.issuer)
    .bind(request.project)
    .execute(&mut *db)
    .await?;
    if closed.rows_affected() != 1 {
        return Err(Error::Forbidden);
    }
    Ok(close_reader(db, request.hold, Some(object)).await? == "active")
}

fn verify(request: &BrowserRelease<'_>, verifier: &[u8]) -> Result<(), Error> {
    let ReleaseAuthority::Secret(wire) = request.authority else {
        return Ok(());
    };
    let input = Binding {
        issuer: request.issuer,
        project: request.project,
        hold: request.hold,
        server_id: request.deployment.0,
        incarnation: request.deployment.1,
    };
    let secret = decode_secret::<32>(wire).map_err(|_| Error::Forbidden)?;
    hmac::verify(&key(&secret), &input.message(), verifier).map_err(|_| Error::Forbidden)
}
