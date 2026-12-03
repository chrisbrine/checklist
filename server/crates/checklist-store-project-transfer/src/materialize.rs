mod attachment;
mod removal;
mod task;
mod taxonomy;

pub use removal::{blockers, remove};
use taxonomy::{Keys, StatusInput, Taxonomy, copy_text, id, label};

use checklist_domain::{
    project_transfer::{Bundle, Entry, string, strings},
    projects::status_category,
    tickets::relation_kind,
};
use checklist_store_projects::Fault;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::BTreeMap;

type Created = BTreeMap<&'static str, Vec<String>>;

pub struct Mapper<'a> {
    project: &'a str,
    namespace: &'a str,
    receipt: &'a str,
    rows: BTreeMap<&'a str, BTreeMap<&'a str, String>>,
    created: Created,
}

struct RelationInput<'a> {
    source: &'a str,
    explicit_target: Option<&'a str>,
    legacy_reference: &'a str,
    kind: &'a str,
    required: bool,
    state: &'a str,
}

struct TaskImport<'a> {
    epic: Option<&'a str>,
    actor: &'a str,
}

impl<'a> Mapper<'a> {
    pub fn new(project: &'a str, namespace: &'a str, receipt: &'a str, bundle: &'a Bundle) -> Self {
        let mut rows = BTreeMap::<_, BTreeMap<_, _>>::new();
        for row in &bundle.entries {
            rows.entry(row.family.as_str())
                .or_default()
                .insert(row.id.as_str(), id());
        }
        Self {
            project,
            namespace,
            receipt,
            rows,
            created: BTreeMap::new(),
        }
    }

    fn mapped(&self, family: &str, raw: &Value) -> Option<&str> {
        self.lookup(family, raw.as_str()?)
    }

    fn lookup(&self, family: &str, source: &str) -> Option<&str> {
        self.rows.get(family)?.get(source).map(String::as_str)
    }

    fn record(&mut self, table: &'static str, id: String) {
        self.created.entry(table).or_default().push(id);
    }

    pub async fn apply(
        mut self,
        db: &mut PgConnection,
        bundle: &Bundle,
        current: &Value,
        epic: Option<&str>,
        actor: &str,
    ) -> Result<Value, Fault> {
        let mut keys = Keys::read(current)?;
        let mut taxonomy = Taxonomy::default();
        for entry in &bundle.entries {
            let raw = &entry.payload;
            let mapped = self.rows[entry.family.as_str()][entry.id.as_str()].clone();
            match entry.family.as_str() {
                "status" => {
                    let category = raw["category"]
                        .as_str()
                        .filter(|c| status_category(c))
                        .ok_or_else(|| Fault::code("IMPORT_MAPPING_REQUIRED"))?;
                    taxonomy
                        .status(
                            db,
                            self.project,
                            StatusInput {
                                id: &mapped,
                                name: label(entry),
                                category,
                                raw,
                            },
                        )
                        .await?;
                    self.record("statuses", mapped);
                }
                "tag" => {
                    taxonomy
                        .tag(db, self.project, &mapped, label(entry), raw)
                        .await?;
                    self.record("tags", mapped);
                }
                "group" => self.group(db, raw, label(entry), mapped, &mut keys).await?,
                _ => {}
            }
        }
        for entry in bundle.entries.iter().filter(|row| row.family == "task") {
            self.task(
                db,
                entry,
                &mut taxonomy,
                &mut keys,
                TaskImport { epic, actor },
            )
            .await?;
        }
        self.links(db, bundle).await?;
        sqlx::query(
            "UPDATE checklist.projects SET revision=revision+1,next_ticket_number=$2,next_epic_number=$3,
                next_triage_number=$4,updated_at=statement_timestamp()
             WHERE id=$1",
        )
        .bind(self.project).bind(keys.ticket).bind(keys.epic).bind(keys.triage)
        .execute(db).await?;
        Ok(json!(self.created))
    }

    async fn group(
        &mut self,
        db: &mut PgConnection,
        raw: &Value,
        name: &str,
        id: String,
        keys: &mut Keys,
    ) -> Result<(), Fault> {
        let (table, key) = if raw["kind"] == "epic" {
            ("epics", keys.next(db, self.project, "epics").await?)
        } else {
            ("triages", keys.next(db, self.project, "triages").await?)
        };
        let sql = sqlx::AssertSqlSafe(format!(
            "INSERT INTO checklist.{table}(project_id,id,key,revision,name,archived,created_at,updated_at,details)
             VALUES($1,$2,$3,1,$4,$5,statement_timestamp(),statement_timestamp(),$6)"
        ));
        let mut details = self.origin();
        copy_text(
            &mut details,
            raw,
            &["brief", "purpose", "description"],
            16_384,
        );
        sqlx::query(sql)
            .bind(self.project)
            .bind(&id)
            .bind(key)
            .bind(name)
            .bind(raw["archived"] == true)
            .bind(details)
            .execute(db)
            .await?;
        self.record(table, id);
        Ok(())
    }

    async fn alias(
        &mut self,
        db: &mut PgConnection,
        task: &str,
        alias: &str,
        state: &str,
    ) -> Result<(), Fault> {
        let id = id();
        let mut details = self.origin();
        details["namespace"] = json!(self.namespace);
        details["alias"] = json!(alias);
        let inserted = sqlx::query(
            "INSERT INTO checklist.workflow_records(id,project_id,task_id,family,revision,state,created_at,details)
             SELECT $1,$2,$3,'task_alias',1,$4,statement_timestamp(),$5 WHERE NOT EXISTS(
               SELECT 1 FROM checklist.workflow_records WHERE project_id=$2 AND task_id=$3 AND family='task_alias'
                 AND details->>'namespace'=$6 AND details->>'alias'=$7 AND state=$4)"
        )
        .bind(&id).bind(self.project).bind(task).bind(state).bind(details).bind(self.namespace).bind(alias)
        .execute(db).await?;
        if inserted.rows_affected() != 0 {
            self.record("workflow_records", id);
        }
        Ok(())
    }

    async fn links(&mut self, db: &mut PgConnection, bundle: &Bundle) -> Result<(), Fault> {
        for entry in &bundle.entries {
            self.link_entry(db, entry, bundle).await?;
        }
        Ok(())
    }

    async fn link_entry(
        &mut self,
        db: &mut PgConnection,
        entry: &Entry,
        bundle: &Bundle,
    ) -> Result<(), Fault> {
        let raw = &entry.payload;
        match entry.family.as_str() {
            "group" if raw["kind"] == "triage" => self.link_triage(db, entry).await?,
            "task" => self.link_prerequisites(db, entry).await?,
            "relation" => self.link_legacy_relation(db, raw).await?,
            "task_alias" => self.link_alias(db, raw).await?,
            "attachment" => self.attachment(db, entry, bundle).await?,
            _ => {}
        }
        Ok(())
    }

    async fn link_prerequisites(
        &mut self,
        db: &mut PgConnection,
        entry: &Entry,
    ) -> Result<(), Fault> {
        let raw = &entry.payload;
        let source = self.rows["task"][entry.id.as_str()].clone();
        for reference in strings(&raw["depends_on"]) {
            self.relation(
                db,
                RelationInput {
                    source: &source,
                    explicit_target: Some(reference),
                    legacy_reference: reference,
                    kind: "depends_on",
                    required: true,
                    state: "active",
                },
            )
            .await?;
        }
        Ok(())
    }

    async fn link_alias(&mut self, db: &mut PgConnection, raw: &Value) -> Result<(), Fault> {
        if let (Some(task), Some(alias)) = (
            self.mapped("task", &raw["task_id"]).map(str::to_owned),
            string(&raw["alias"], 4_000),
        ) {
            let state = if raw["state"] == "retired" {
                "retired"
            } else {
                "active"
            };
            self.alias(db, &task, alias, state).await?;
        }
        Ok(())
    }

    async fn link_triage(&mut self, db: &mut PgConnection, entry: &Entry) -> Result<(), Fault> {
        let raw = &entry.payload;
        let triage = self.rows["group"][entry.id.as_str()].clone();
        for reference in strings(&raw["task_ids"]) {
            let Some(task) = self.lookup("task", reference) else {
                continue;
            };
            let id = id();
            let inserted = sqlx::query(
                            "INSERT INTO checklist.triage_memberships
                             (project_id,id,revision,triage_id,task_id,joined_at,details)
                             SELECT $1,$2,1,$3,t.id,statement_timestamp(),$5
                             FROM checklist.tickets t JOIN checklist.statuses s ON (s.project_id,s.id)=(t.project_id,t.status_id)
                             WHERE t.project_id=$1 AND t.id=$4 AND s.category NOT IN ('done','canceled')
                             ON CONFLICT DO NOTHING"
                        ).bind(self.project).bind(&id).bind(&triage).bind(task).bind(self.origin()).execute(&mut *db).await?;
            if inserted.rows_affected() != 0 {
                self.record("triage_memberships", id);
            }
        }
        Ok(())
    }

    async fn link_legacy_relation(
        &mut self,
        db: &mut PgConnection,
        raw: &Value,
    ) -> Result<(), Fault> {
        if let Some(source) = self
            .mapped("task", &raw["source_task_id"])
            .map(str::to_owned)
        {
            let explicit_target = raw["target_task_id"].as_str();
            let legacy_reference = raw["target_legacy_ref"]
                .as_str()
                .or(explicit_target)
                .unwrap_or("missing");
            let kind = raw["relation"].as_str().unwrap_or("related_to");
            let state = raw["state"]
                .as_str()
                .filter(|state| matches!(*state, "removed" | "unresolved"))
                .unwrap_or("active");
            self.relation(
                db,
                RelationInput {
                    source: &source,
                    explicit_target,
                    legacy_reference,
                    kind,
                    required: raw["required"] == true,
                    state,
                },
            )
            .await?;
        }
        Ok(())
    }

    async fn relation(
        &mut self,
        db: &mut PgConnection,
        input: RelationInput<'_>,
    ) -> Result<(), Fault> {
        let RelationInput {
            source,
            explicit_target,
            legacy_reference,
            kind,
            required,
            state,
        } = input;
        if !relation_kind(kind) {
            return Err(Fault::code("IMPORT_MAPPING_REQUIRED"));
        }
        let target = explicit_target.and_then(|id| self.lookup("task", id));
        let state = if state != "removed" && target.is_none() {
            "unresolved"
        } else {
            state
        };
        let mut details = self.origin();
        let placeholder;
        let target = match target {
            Some(target) => target,
            None => {
                details["target_legacy_ref"] = json!(legacy_reference);
                placeholder = format!(
                    "unresolved:{}",
                    checklist_domain::project_transfer::sha256(legacy_reference.as_bytes())
                );
                &placeholder
            }
        };
        if state == "active" {
            self.check_active_relation(db, source, target, kind).await?;
        }
        if source == target {
            return Err(Fault::code("RELATION_CYCLE"));
        }
        let id = id();
        let inserted = sqlx::query(
            "INSERT INTO checklist.relations
             (project_id,id,revision,source_task_id,target_task_id,relation,required,state,created_at,details)
             VALUES($1,$2,1,$3,$4,$5,$6,$7,statement_timestamp(),$8) ON CONFLICT DO NOTHING",
        ).bind(self.project).bind(&id).bind(source).bind(target).bind(kind).bind(required).bind(state)
            .bind(details).execute(db).await?;
        if inserted.rows_affected() != 0 {
            self.record("relations", id);
        }
        Ok(())
    }

    async fn check_active_relation(
        &self,
        db: &mut PgConnection,
        source: &str,
        target: &str,
        kind: &str,
    ) -> Result<(), Fault> {
        // No imported edge can reach an existing task. The new graph must
        // still satisfy the ordinary relation type and cycle invariants.
        let cycle: bool = sqlx::query_scalar(
            "WITH RECURSIVE reaches(id) AS (
                    SELECT $3::text COLLATE \"C\" UNION SELECT r.target_task_id::text FROM reaches w
                    JOIN checklist.relations r ON r.project_id=$1 AND r.source_task_id=w.id
                       AND r.relation=$4 AND r.state='active'
                 ) SELECT EXISTS(SELECT FROM reaches WHERE id=$2)
                      AND $4 IN ('parent_child','depends_on','duplicate_of')",
        )
        .bind(self.project)
        .bind(source)
        .bind(target)
        .bind(kind)
        .fetch_one(&mut *db)
        .await?;
        if cycle || source == target {
            return Err(Fault::code("RELATION_CYCLE"));
        }
        let conflicting: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT FROM checklist.relations WHERE project_id=$1 AND state='active'
                    AND relation=$4 AND (($4='duplicate_of' AND source_task_id=$2 AND target_task_id<>$3)
                    OR ($4='related_to' AND source_task_id=$3 AND target_task_id=$2)))",
            ).bind(self.project).bind(source).bind(target).bind(kind).fetch_one(&mut *db).await?;
        if conflicting {
            return Err(Fault::code("RELATION_EXISTS"));
        }
        Ok(())
    }

    fn origin(&self) -> Value {
        json!({"origin":"import","import_receipt_id":self.receipt})
    }
}
