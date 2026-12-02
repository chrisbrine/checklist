use crate::{Error, projects::Fault};
use checklist_domain::{
    project_transfer::{Bundle, Entry, status_signature, string, strings},
    projects::status_category,
    tickets::{closing, relation_kind},
};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

type Created = BTreeMap<&'static str, Vec<String>>;

pub struct Mapper<'a> {
    project: &'a str,
    namespace: &'a str,
    receipt: &'a str,
    rows: BTreeMap<&'a str, BTreeMap<&'a str, String>>,
    created: Created,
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
                        .status(db, self.project, &mapped, label(entry), category, raw)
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
            self.task(db, entry, &mut taxonomy, &mut keys, epic, actor)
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

    async fn task(
        &mut self,
        db: &mut PgConnection,
        entry: &Entry,
        taxonomy: &mut Taxonomy,
        keys: &mut Keys,
        epic: Option<&str>,
        actor: &str,
    ) -> Result<(), Fault> {
        let raw = &entry.payload;
        let task = self.rows["task"][entry.id.as_str()].clone();
        let source_epic = raw["epic_id"]
            .as_str()
            .and_then(|source| self.lookup("group", source));
        let group = source_epic
            .or(epic)
            .ok_or_else(|| Fault::code("EPIC_REQUIRED"))?
            .to_owned();
        let mut made = Vec::new();
        let status = if let Some(status) = self.mapped("status", &raw["status_id"]) {
            status.to_owned()
        } else {
            let signature = status_signature(raw);
            if let Some(status) = taxonomy.fallback_status.get(&signature) {
                status.clone()
            } else {
                let category = match raw["state"].as_str() {
                    Some("done") => "done",
                    Some("canceled" | "cancelled" | "split") => "canceled",
                    Some("parked" | "later" | "blocked" | "you") => "parked",
                    _ => "queued",
                };
                let status = id();
                taxonomy
                    .status(
                        db,
                        self.project,
                        &status,
                        &format!("Imported {signature}"),
                        category,
                        &json!({"sort_order":999}),
                    )
                    .await?;
                taxonomy.fallback_status.insert(signature, status.clone());
                made.push(("statuses", status.clone()));
                status
            }
        };

        let mut tags: BTreeSet<String> = strings(&raw["tag_ids"])
            .filter_map(|tag| self.lookup("tag", tag).map(str::to_owned))
            .collect();
        for name in strings(&raw["tags"]) {
            if let Some(tag) = taxonomy.fallback_tag.get(name) {
                tags.insert(tag.clone());
            } else {
                let tag = id();
                taxonomy
                    .tag(db, self.project, &tag, name, &Value::Null)
                    .await?;
                taxonomy.fallback_tag.insert(name.into(), tag.clone());
                tags.insert(tag.clone());
                made.push(("tags", tag));
            }
        }
        for (table, id) in made {
            self.record(table, id);
        }
        let title = string(&raw["title"], 400).unwrap_or(&entry.id);
        let brief = string(&raw["brief"], 65_536).or_else(|| string(&raw["detail"], 65_536));
        let kind = raw["kind"]
            .as_str()
            .filter(|kind| matches!(*kind, "work" | "bug" | "asset" | "playtest" | "question"))
            .unwrap_or("work");
        let key = keys.next(db, self.project, "tickets").await?;
        let category = taxonomy.category.get(&status).ok_or(Error::Conflict)?;
        let mut details = self.origin();
        let acceptance = raw["acceptance"]
            .as_array()
            .filter(|entries| {
                entries.len() <= 100 && entries.iter().all(|entry| string(entry, 4_000).is_some())
            })
            .filter(|entries| {
                serde_json::to_vec(entries).is_ok_and(|bytes| bytes.len() < 64 * 1024)
            });
        details["acceptance"] = json!(acceptance.map(Vec::as_slice).unwrap_or_default());
        details["acceptance_revision"] = json!(1);
        details["created_by"] = json!(actor);
        details["source_id"] = json!(entry.id);
        details["tag_ids"] = json!(tags);
        details["historical_unverified"] = json!(true);
        copy_text(&mut details, raw, &["note", "state"], 16_384);
        sqlx::query(
            "INSERT INTO checklist.tickets
             (project_id,id,key,revision,epic_id,status_id,title,brief,kind,readiness,priority,created_at,updated_at,
              archived,closed_at,close_activity_at,details)
             VALUES($1,$2,$3,1,$4,$5,$6,$7,$8,'draft','normal',statement_timestamp(),statement_timestamp(),
              $9,CASE WHEN $10 THEN statement_timestamp() END,CASE WHEN $10 THEN statement_timestamp() END,$11)"
        )
        .bind(self.project).bind(&task).bind(key).bind(group).bind(status).bind(title).bind(brief)
        .bind(kind).bind(raw["archived"] == true).bind(closing(category)).bind(details).execute(&mut *db).await?;
        let tags: Vec<_> = tags.into_iter().collect();
        sqlx::query("INSERT INTO checklist.ticket_tags(project_id,ticket_id,tag_id) SELECT $1,$2,unnest($3::text[])")
            .bind(self.project).bind(&task).bind(tags).execute(&mut *db).await?;
        let aliases: BTreeSet<_> = std::iter::once(string(&raw["key"], 4_000).unwrap_or(&entry.id))
            .chain(strings(&raw["aliases"]))
            .collect();
        for alias in aliases {
            self.alias(db, &task, alias, "active").await?;
        }
        self.record("tickets", task);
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
            let raw = &entry.payload;
            match entry.family.as_str() {
                "group" if raw["kind"] != "epic" && raw["archived"] != true => {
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
                }
                "task" => {
                    let source = self.rows["task"][entry.id.as_str()].clone();
                    for reference in strings(&raw["depends_on"]) {
                        self.relation(
                            db,
                            &source,
                            Some(reference),
                            reference,
                            "depends_on",
                            true,
                            "active",
                        )
                        .await?;
                    }
                }
                "relation" => {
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
                            &source,
                            explicit_target,
                            legacy_reference,
                            kind,
                            raw["required"] == true,
                            state,
                        )
                        .await?;
                    }
                }
                "task_alias" => {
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
                }
                "attachment" => self.attachment(db, entry, bundle).await?,
                _ => {}
            }
        }
        Ok(())
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "Each argument is an independent reviewed relation field."
    )]
    async fn relation(
        &mut self,
        db: &mut PgConnection,
        source: &str,
        explicit_target: Option<&str>,
        legacy_reference: &str,
        kind: &str,
        required: bool,
        state: &str,
    ) -> Result<(), Fault> {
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

    async fn attachment(
        &mut self,
        db: &mut PgConnection,
        entry: &Entry,
        bundle: &Bundle,
    ) -> Result<(), Fault> {
        let raw = &entry.payload;
        let Some(task) = self.mapped("task", &raw["task_id"]) else {
            return Ok(());
        };
        let attachment = self.rows["attachment"][entry.id.as_str()].clone();
        let verified = bundle
            .files
            .iter()
            .find(|file| raw["path"] == file.path && file.sha256.is_some());
        if let Some(file) = verified
            && (raw["sha256"].as_str() != file.sha256.as_deref()
                || raw["size"]
                    .as_u64()
                    .zip(file.size)
                    .is_some_and(|(left, right)| left != right as u64))
        {
            return Err(Fault::code("IMPORT_CHECKSUM_MISMATCH"));
        }
        let availability = raw["availability"]
            .as_str()
            .filter(|state| matches!(*state, "original_cleaned" | "original_missing" | "damaged"))
            .unwrap_or("unavailable");
        let mut details = self.origin();
        details["source_reference_unavailable"] = json!(true);
        copy_text(
            &mut details,
            raw,
            &["description", "content_type", "media_type"],
            4_000,
        );
        let hash = raw["sha256"]
            .as_str()
            .filter(|hash| checklist_domain::project_transfer::is_digest(hash));
        let size = raw["size"].as_i64().filter(|size| *size >= 0);
        if let Some(loss) = raw.get("original_loss") {
            let date = loss["found_at"].as_str().is_some_and(|date| {
                time::OffsetDateTime::parse(date, &time::format_description::well_known::Rfc3339)
                    .is_ok()
            });
            if availability != "original_missing"
                || raw["mode"] != "managed"
                || loss.as_object().is_none_or(|fields| fields.len() != 3)
                || hash.is_none()
                || loss["last_known_sha256"].as_str() != hash
                || size.is_none()
                || loss["last_known_size"].as_i64() != size
                || !date
            {
                return Err(Fault::code("IMPORT_SHAPE_INVALID"));
            }
            details["original_loss"] = loss.clone();
        }
        sqlx::query(
            "INSERT INTO checklist.attachments
             (project_id,id,task_id,revision,name,mode,availability,sha256,size,created_at,details)
             VALUES($1,$2,$3,1,$4,'managed',$5,decode($6,'hex'),$7,statement_timestamp(),$8)",
        )
        .bind(self.project)
        .bind(&attachment)
        .bind(task)
        .bind(string(&raw["name"], 512).unwrap_or("Imported file"))
        .bind(availability)
        .bind(hash)
        .bind(size)
        .bind(details)
        .execute(db)
        .await?;
        self.record("attachments", attachment);
        Ok(())
    }

    fn origin(&self) -> Value {
        json!({"origin":"import","import_receipt_id":self.receipt})
    }
}

pub async fn blockers(
    db: &mut PgConnection,
    project: &str,
    bundle: &Bundle,
    epic: Option<&str>,
) -> Result<Vec<String>, Error> {
    let mut blockers = bundle.blockers.clone();
    let tasks: Vec<_> = bundle
        .entries
        .iter()
        .filter(|entry| entry.family == "task")
        .collect();
    let groups: BTreeSet<_> = bundle
        .entries
        .iter()
        .filter(|entry| {
            entry.family == "group"
                && entry.payload["kind"] == "epic"
                && entry.payload["archived"] != true
        })
        .map(|entry| entry.id.as_str())
        .collect();
    let valid_epic = match epic {
        Some(id) if !tasks.is_empty() => sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM checklist.epics WHERE project_id=$1 AND id=$2 AND NOT archived)",
        ).bind(project).bind(id).fetch_one(db).await?,
        _ => false,
    };
    if epic.is_some() && !tasks.is_empty() && !valid_epic {
        blockers.push("destination_epic_unavailable".into());
    }
    for entry in tasks {
        match entry.payload["epic_id"].as_str() {
            Some(id)
                if groups.contains(id)
                    || valid_epic
                        && !bundle
                            .entries
                            .iter()
                            .any(|row| row.family == "group" && row.id == id) => {}
            None if valid_epic => {}
            _ => blockers.push(format!("epic_required:{}", entry.id)),
        }
    }
    for entry in bundle
        .entries
        .iter()
        .filter(|entry| entry.family == "status")
    {
        if !entry.payload["category"]
            .as_str()
            .is_some_and(status_category)
        {
            blockers.push(format!("unsupported_status_category:{}", entry.id));
        }
    }
    Ok(blockers)
}

pub async fn remove(db: &mut PgConnection, project: &str, created: &Value) -> Result<(), Error> {
    for table in [
        "triage_memberships",
        "relations",
        "attachments",
        "workflow_records",
        "tickets",
        "epics",
        "triages",
        "statuses",
        "tags",
    ] {
        let Some(ids) = created.get(table) else {
            continue;
        };
        let ids: Vec<String> = serde_json::from_value(ids.clone()).map_err(|_| Error::Conflict)?;
        let sql = sqlx::AssertSqlSafe(format!(
            "DELETE FROM checklist.{table} WHERE project_id=$1 AND id=ANY($2)"
        ));
        sqlx::query(sql)
            .bind(project)
            .bind(ids)
            .execute(&mut *db)
            .await?;
    }
    Ok(())
}

#[derive(Default)]
struct Taxonomy {
    category: BTreeMap<String, String>,
    fallback_status: BTreeMap<String, String>,
    fallback_tag: BTreeMap<String, String>,
}

impl Taxonomy {
    async fn status(
        &mut self,
        db: &mut PgConnection,
        project: &str,
        id: &str,
        name: &str,
        category: &str,
        raw: &Value,
    ) -> Result<(), Fault> {
        sqlx::query(
            "INSERT INTO checklist.statuses(project_id,id,revision,name,category,color,sort_order,updated_at)
             VALUES($1,$2,1,$3,$4,$5,$6,statement_timestamp())",
        ).bind(project).bind(id).bind(name).bind(category).bind(string(&raw["color"],100))
            .bind(raw["sort_order"].as_i64().unwrap_or_default()).execute(db).await?;
        self.category.insert(id.into(), category.into());
        Ok(())
    }

    async fn tag(
        &self,
        db: &mut PgConnection,
        project: &str,
        id: &str,
        name: &str,
        raw: &Value,
    ) -> Result<(), Fault> {
        sqlx::query(
            "INSERT INTO checklist.tags(project_id,id,revision,name,color,sort_order)
             VALUES($1,$2,1,$3,$4,$5)",
        )
        .bind(project)
        .bind(id)
        .bind(name)
        .bind(string(&raw["color"], 100))
        .bind(raw["sort_order"].as_i64().unwrap_or_default())
        .execute(db)
        .await?;
        Ok(())
    }
}

struct Keys {
    prefix: String,
    ticket: i64,
    epic: i64,
    triage: i64,
}

impl Keys {
    fn read(row: &Value) -> Result<Self, Error> {
        Ok(Self {
            prefix: row["key_prefix"].as_str().ok_or(Error::Conflict)?.into(),
            ticket: row["next_ticket_number"].as_i64().ok_or(Error::Conflict)?,
            epic: row["next_epic_number"].as_i64().ok_or(Error::Conflict)?,
            triage: row["next_triage_number"].as_i64().ok_or(Error::Conflict)?,
        })
    }

    async fn next(
        &mut self,
        db: &mut PgConnection,
        project: &str,
        table: &str,
    ) -> Result<String, Error> {
        let (number, marker) = match table {
            "tickets" => (&mut self.ticket, ""),
            "epics" => (&mut self.epic, "E"),
            "triages" => (&mut self.triage, "T"),
            _ => return Err(Error::InvalidInput),
        };
        let sql =
            format!("SELECT EXISTS(SELECT FROM checklist.{table} WHERE project_id=$1 AND key=$2)");
        for _ in 0..1_000 {
            let key = format!("{}-{marker}{number}", self.prefix);
            *number = number.checked_add(1).ok_or(Error::Conflict)?;
            if !sqlx::query_scalar(sqlx::AssertSqlSafe(sql.as_str()))
                .bind(project)
                .bind(&key)
                .fetch_one(&mut *db)
                .await?
            {
                return Ok(key);
            }
        }
        Err(Error::Conflict)
    }
}

fn label(entry: &Entry) -> &str {
    string(&entry.payload["name"], 400).unwrap_or("Imported")
}

fn id() -> String {
    Uuid::new_v4().to_string()
}

fn copy_text(details: &mut Value, raw: &Value, fields: &[&str], limit: usize) {
    for field in fields {
        if let Some(value) = string(&raw[*field], limit) {
            details[*field] = json!(value);
        }
    }
}
