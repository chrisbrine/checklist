use super::*;

const DETAIL:&str=concat!("SELECT jsonb_build_object('summary',",
    include_str!("summary.sql"),
    ",'form',r.form,'state',r.state,'snoozed',r.owner_snoozed,'title',CASE WHEN scope.tickets THEN t.title END,
    'protected',(SELECT ",include_str!("../../checklist-store-core/src/protected_request.sql"),
    " FROM checklist.human_requests WHERE project_id=$1 AND id=$2),
    'target',CASE WHEN r.target_digest IS NOT NULL AND
      (r.target_attachment_id IS NOT NULL OR r.target_manifest_id IS NOT NULL)
      AND (r.target_attachment_id IS NULL OR EXISTS (WITH target AS
      (SELECT r.project_id,r.task_id,r.target_attachment_id,r.target_digest) ",
    include_str!("../../checklist-store-owner/src/attachment.sql"),
    ")) AND (r.target_manifest_id IS NULL OR EXISTS(SELECT FROM checklist.manifests m WHERE
       (m.project_id,m.task_id,m.id,m.digest)=(r.project_id,r.task_id,r.target_manifest_id,r.target_digest)))
       THEN jsonb_build_object('manifest_id',r.target_manifest_id,'attachment_id',r.target_attachment_id,
             'sha256',encode(r.target_digest,'hex')) END) ",
    include_str!("joins.sql"),
    " CROSS JOIN (SELECT $3::bool AS owner,$4::bool AS tickets,$5::bool AS agents,$6::bool AS more) scope
     WHERE r.project_id=$1 AND r.id=$2 AND (scope.more OR r.state NOT IN ('canceled','cancelled')) AND ",
    include_str!("../../checklist-store-core/src/readable_request.sql"));

impl Request<'_> {
    pub async fn detail(&self, db: &mut PgConnection, more: bool) -> Result<Value, Error> {
        let row: Value = sqlx::query_scalar(DETAIL)
            .bind(self.project)
            .bind(self.id)
            .bind(self.owner)
            .bind(self.tickets)
            .bind(self.agents)
            .bind(more)
            .fetch_optional(&mut *db)
            .await?
            .ok_or(Error::NotFound)?;
        if !more && row["protected"] == true && row["target"].is_null() {
            return Err(Error::NotFound);
        }
        let form = &row["form"];
        let mut item = json!({"summary":row["summary"],"description":form["explanation"].as_str().unwrap_or_default(),
            "fields":forms::fields(form,more),"target":row["target"]});
        if more {
            self.extend(db, &row, &mut item).await?;
        } else {
            item["answers"] = json!(forms::answers(db, self.project, self.id).await?);
        }
        let item: RequestDetail = serde_json::from_value(item).map_err(|_| Error::Conflict)?;
        Ok(json!({"schema_version":1,"item":item}))
    }

    async fn extend(
        &self,
        db: &mut PgConnection,
        row: &Value,
        item: &mut Value,
    ) -> Result<(), Error> {
        let history = self.history(db, 0, 50, true).await?;
        item["form_identity"] = json!(Digest::canonical(&row["form"])?);
        item["command"] = forms::command(&row["form"]);
        item["task_title"] = row["title"].clone();
        item["protected"] = row["protected"].clone();
        item["actions"] = if !self.owner
            && (row["protected"] == true
                || row["form"]["file_requests"]
                    .as_array()
                    .is_some_and(|v| !v.is_empty()))
        {
            json!([])
        } else {
            checklist_store_owner::request_detail::actions(
                row["state"].as_str(),
                row["summary"]["task_id"].as_str(),
                row["snoozed"] == true,
            )
        };
        item["answers"] = json!(history.rows);
        item["forms"] = history.meta["forms"].clone();
        item["answer_total"] = history.meta["answer_total"].clone();
        let mut withheld = row["summary"]["withheld"].clone();
        let w = withheld.as_array_mut().ok_or(Error::Conflict)?;
        if !self.agents {
            w.push(json!("recipients"))
        }
        if self.files {
            self.file_summary(db, item).await?;
        } else {
            w.push(json!("files"))
        }
        item["withheld"] = withheld;
        Ok(())
    }
}
