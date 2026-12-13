use super::{Error, Value, View, json};
use sqlx::PgConnection;

impl View {
    pub fn missing_revision(&self, revision: Option<i64>) -> Option<Value> {
        let current = self.data.settings_revision;
        revision
            .filter(|requested| *requested != current)
            .map(|_| json!({"settings_revision":current}))
    }

    pub fn projection_at(
        &self,
        revision: Option<i64>,
    ) -> Result<Value, checklist_store_projects::ReadError> {
        if let Some(details) = self.missing_revision(revision) {
            return Err(checklist_store_projects::ReadError::Rule(
                "NOT_FOUND",
                details,
            ));
        }
        Ok(self.projection())
    }

    pub fn projection(&self) -> Value {
        let mut data = json!(self.data);
        if let (Some(data), Some(extended)) = (data.as_object_mut(), self.extended.as_object()) {
            data.extend(extended.clone());
        }
        data
    }
}

pub(super) async fn extend_project(
    db: &mut PgConnection,
    project: &str,
    extended: &mut Value,
) -> Result<(), Error> {
    let record = checklist_store_projects::project(db, project).await?;
    for field in [
        "project_id",
        "name",
        "key_prefix",
        "icon",
        "accent",
        "default_view",
        "alert_override",
        "capture_defaults",
        "taxonomy_revision",
    ] {
        if let Some(value) = record.get(field) {
            extended[field] = value.clone();
        }
    }
    if let Some(icon) = record["icon_asset"].as_object() {
        let allowed = [
            "id",
            "object_id",
            "object_version",
            "sha256",
            "width",
            "height",
            "availability",
            "fallback_symbol",
            "label",
        ];
        extended["icon_asset"] = Value::Object(
            icon.iter()
                .filter(|(field, _)| allowed.contains(&field.as_str()))
                .map(|(field, value)| (field.clone(), value.clone()))
                .collect(),
        );
    }
    Ok(())
}
