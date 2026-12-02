use super::{Result, refusal, sqlite::Database};
use serde::de::{Deserialize, Deserializer, Error, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Number, Value};
use std::fmt;

const MAX_EXACT: u64 = 9_007_199_254_740_991;
const EPIC_LIMIT: usize = 2_000_000;

/// Read the source JSON without the default last-value-wins behavior for
/// duplicate keys. A move must never silently choose between two identities.
pub(super) fn parse(raw: &str) -> Result<Value> {
    let mut input = serde_json::Deserializer::from_str(raw);
    let value = Unique::deserialize(&mut input)?.0;
    input.end()?;
    Ok(value)
}

struct Unique(Value);

impl<'de> Deserialize<'de> for Unique {
    fn deserialize<D: Deserializer<'de>>(input: D) -> std::result::Result<Self, D::Error> {
        input.deserialize_any(UniqueVisitor)
    }
}

struct UniqueVisitor;

impl<'de> Visitor<'de> for UniqueVisitor {
    type Value = Unique;

    fn expecting(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str("a JSON value")
    }

    fn visit_bool<E: Error>(self, value: bool) -> std::result::Result<Unique, E> {
        Ok(Unique(value.into()))
    }
    fn visit_i64<E: Error>(self, value: i64) -> std::result::Result<Unique, E> {
        Ok(Unique(value.into()))
    }
    fn visit_u64<E: Error>(self, value: u64) -> std::result::Result<Unique, E> {
        Ok(Unique(value.into()))
    }
    fn visit_f64<E: Error>(self, value: f64) -> std::result::Result<Unique, E> {
        Number::from_f64(value)
            .map(|n| Unique(Value::Number(n)))
            .ok_or_else(|| E::custom("out of range JSON number"))
    }
    fn visit_str<E: Error>(self, value: &str) -> std::result::Result<Unique, E> {
        Ok(Unique(value.into()))
    }
    fn visit_unit<E: Error>(self) -> std::result::Result<Unique, E> {
        Ok(Unique(Value::Null))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut access: A) -> std::result::Result<Unique, A::Error> {
        let mut values = Vec::new();
        while let Some(Unique(value)) = access.next_element()? {
            values.push(value);
        }
        Ok(Unique(Value::Array(values)))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut access: A) -> std::result::Result<Unique, A::Error> {
        let mut values = Map::new();
        while let Some((key, Unique(value))) = access.next_entry::<String, Unique>()? {
            if values.insert(key, value).is_some() {
                return Err(A::Error::custom("duplicate JSON object key"));
            }
        }
        Ok(Unique(Value::Object(values)))
    }
}

pub(super) fn epic_status(raw: &str) -> &'static str {
    if raw.len() > EPIC_LIMIT {
        "payload_too_large"
    } else {
        "valid"
    }
}

/// Swift envelopes are consulted for lineage before their portable
/// projection. Only the original captured, verified rows reach this function.
pub(super) fn envelope(
    raw: &str,
    id: &str,
    project: Option<&str>,
    family: &str,
    revision: i64,
) -> Result<Value> {
    let value = parse(raw)?;
    let Some(object) = value.as_object() else {
        return Err(refusal("record data must be a JSON object"));
    };
    if id.is_empty()
        || value["id"].as_str() != Some(id)
        || revision <= 0
        || value["revision"].as_i64() != Some(revision)
        || match project {
            Some(id) => id.is_empty() || value["project_id"].as_str() != Some(id),
            None => object.contains_key("project_id"),
        }
        || match family {
            "profile" => project.is_some(),
            "project" => project != Some(id),
            "storage_hold" => match value["kind"].as_str() {
                Some("reader") => project.is_none(),
                Some("media_reference") => {
                    project.is_none()
                        || value["owner_id"].as_str().is_none_or(str::is_empty)
                        || value["attachment_id"].as_str().is_none_or(str::is_empty)
                        || !matches!(
                            value["owner_kind"].as_str(),
                            Some("media_intake" | "media_draft_item" | "media_target")
                        )
                        || object.contains_key("expires_at")
                }
                Some("backup") => project.is_some(),
                _ => true,
            },
            _ => project.is_none(),
        }
    {
        return Err(refusal(
            "record envelope identity, scope or revision differs from SQLite",
        ));
    }
    if family == "session"
        && let Some(grants) = object.get("project_ids")
        && !grants.as_array().is_some_and(|items| {
            items
                .iter()
                .all(|item| item.as_str().is_some_and(|id| !id.is_empty()))
        })
    {
        return Err(refusal("invalid historical session project list"));
    }
    Ok(value)
}

#[derive(Clone, Copy)]
pub(super) enum Projection {
    Record,
    Event,
    Command,
    Backup,
    Metadata,
}

/// The old journal sometimes has no method name. Only recognized business
/// fields can survive its projection. Typed source records have their own
/// registry and preserve source data under those recognized envelopes.
pub(super) fn project(value: &mut Value, schema: Projection) -> bool {
    filter(value, schema, Fields::Known)
}

#[derive(Clone, Copy)]
enum Fields {
    Known,
    Dynamic,
    MediaTarget,
    MediaIntakeRow,
    Exact(&'static [&'static str]),
    Orchestration,
    MediaMetadata,
}

pub(super) fn record(value: &mut Value, family: &str) -> Result<bool> {
    let rule = match family {
        "media_item_target" => Fields::MediaTarget,
        "media_intake_row" => Fields::MediaIntakeRow,
        _ => Fields::Known,
    };
    verify_bases(value, rule)?;
    Ok(filter(value, Projection::Record, rule))
}

fn is_media_target(fields: &Map<String, Value>) -> bool {
    let string = |key: &str| fields.get(key).is_some_and(Value::is_string);
    if !string("item_id") {
        return false;
    }
    let array = |key: &str| fields.get(key).is_some_and(Value::is_array);
    let item_target = string("type_revision_id") && string("context_id") && array("candidate_ids");
    // Historical examples and worker item reads expose the same map with the
    // exact target and basis, but omit parts of the immutable envelope.
    let item_view = string("target_id")
        && string("review_basis_signature")
        && (array("candidate_ids") || array("slots"));
    item_target || item_view
}

fn media_record_shape(fields: &Map<String, Value>, rule: Fields) -> Fields {
    if matches!(rule, Fields::MediaTarget | Fields::MediaIntakeRow) {
        return rule;
    }
    // Swift keeps these fields in full rows and in the frozen plan's copies,
    // even when it drops the revision and author from a plan entry.
    let string = |key: &str| fields.get(key).is_some_and(Value::is_string);
    if string("import_command_id")
        && string("capture_state")
        && string("disposition")
        && fields.get("source_index").is_some_and(Value::is_u64)
    {
        Fields::MediaIntakeRow
    } else if is_media_target(fields) {
        Fields::MediaTarget
    } else {
        rule
    }
}

fn media_scalar_field(shape: Fields, name: &str) -> bool {
    matches!(
        (shape, name),
        (Fields::MediaTarget | Fields::MediaIntakeRow, "metadata")
            | (Fields::MediaIntakeRow, "columns")
            | (_, "material_metadata")
    )
}

pub(super) fn verify_ready_media_fields(
    db: &Database<'_>,
    target: &Value,
    project: Option<&str>,
) -> Result<()> {
    // Swift can deliberately retain older, incompatible metadata in a target
    // that is not publication-ready. Project its safe scalars as history.
    if target["publication_ready"] != true {
        return Ok(());
    }
    let mut revision = db.query(
        "SELECT data FROM records
        WHERE id=?1 AND type='media_review_type_revision' AND project_id=?2",
    )?;
    revision.bind_optional(1, target["type_revision_id"].as_str())?;
    revision.bind_optional(2, project)?;
    let row = revision
        .next()?
        .ok_or_else(|| refusal("media target lacks its scoped type revision"))?;
    let type_revision = parse(row.text(0)?)?;
    let schema = &type_revision["schema"];
    let values = target["metadata"]
        .as_object()
        .ok_or_else(|| refusal("invalid item-target metadata map"))?;
    let fields = schema["fields"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    if schema["schema_version"] != 1
        || !values.iter().all(|(id, value)| {
            fields
                .iter()
                .find(|field| field["id"].as_str() == Some(id))
                .is_some_and(|field| match field["kind"].as_str() {
                    Some("short_text" | "long_text") => value.as_str().is_some_and(|text| {
                        let max = if field["kind"] == "short_text" {
                            1024
                        } else {
                            65_536
                        };
                        text.len() <= max && (field["required"] != true || !text.trim().is_empty())
                    }),
                    Some("number") => value.as_f64().is_some_and(|number| {
                        let frame_rate =
                            schema["layout"]["frame_rate_field_id"].as_str() == Some(id);
                        number.abs() <= 1e12 && (!frame_rate || (1.0..=240.0).contains(&number))
                    }),
                    Some("boolean") => value.is_boolean(),
                    Some("choice") => {
                        value.is_string()
                            && field["choices"]
                                .as_array()
                                .is_some_and(|choices| choices.contains(value))
                    }
                    _ => false,
                })
        })
    {
        return Err(refusal(
            "item-target metadata disagrees with its Swift type revision",
        ));
    }
    Ok(())
}

const ORCHESTRATION_FIELDS: &str = "
    id session_id principal session_authorization_generation execution_domain provider actor_display
    state started_at revision previous_orchestration_id resumed_from_orchestration_id
    missed_note_orchestration_ids missed_note_windows missed_note_delivery_pending native_closure_ref
    resume_reason progress takeover_from_orchestration_id takeover_reason takeover_context takeover_notice
    owner_finish_reason recovery_finish_reason finished_by_principal finished_by_authorization_generation
    last_checkpoint finished_at health_progress_at health_progress_id health_progress_digest updated_at
    resumed_by_orchestration_id resumed_by_principal resumed_by_authorization_generation
    taken_over_by_orchestration_id taken_over_by_session_id
";

pub(super) fn event(kind: &str, value: &mut Value) -> Result<bool> {
    use std::{collections::BTreeSet, sync::OnceLock};
    static LITERALS: OnceLock<BTreeSet<&str>> = OnceLock::new();
    let rules = event_action(kind).or_else(|| {
        LITERALS
            .get_or_init(|| {
                include_str!("event-kinds.txt")
                    .split_ascii_whitespace()
                    .collect()
            })
            .contains(kind)
            .then_some(Fields::Known)
    });
    if let Some(rules) = rules
        && value.is_object()
    {
        verify_immutable_bases(value)?;
        return Ok(filter(value, Projection::Event, rules));
    }
    *value = serde_json::json!({"result_redacted":true,"reason":"unrecognized_event_variant"});
    Ok(true)
}

fn event_action(kind: &str) -> Option<Fields> {
    // These are the emitted strings from Swift's validated actions or verdicts.
    // A shared prefix alone says nothing about the variant's body.
    const REVIEW: &[&str] = &[
        "review_id",
        "review_request_id",
        "manifest_id",
        "reviewer",
        "submitted_draft",
    ];
    let fields: &'static [&'static str] = match kind {
        "media_bulk_prepare" | "media_bulk_apply" => &[],
        "human_approval_pass" | "human_approval_reject" => {
            &["review_id", "manifest_id", "attachment_id"]
        }
        "finding_resolved" | "finding_rejected" => &["finding_id", "resolution_id", "review_id"],
        "message_acknowledged" | "message_addressed" | "message_reaction" => &["reaction"],
        "epic_member_add" | "epic_member_remove" | "epic_member_move" => {
            &["task_id", "from_epic_id"]
        }
        "task_archive" | "task_unarchive" | "task_trash" | "task_restore" => &["origin", "reason"],
        "triage_orchestration_start"
        | "triage_orchestration_checkpoint"
        | "triage_orchestration_finish"
        | "triage_orchestration_takeover"
        | "triage_orchestration_resume" => &[
            "orchestration",
            "member_claims_unchanged",
            "memberships_unchanged",
            "plan",
        ],
        "triage_orchestration_rebound" | "triage_orchestration_taken_over" => &[
            "orchestration",
            "member_claims_unchanged",
            "memberships_unchanged",
        ],
        "review_pass" | "review_reject" => REVIEW,
        "review_blocked" => &[
            "review_id",
            "review_request_id",
            "manifest_id",
            "reviewer",
            "submitted_draft",
            "blocked_on",
            "reason",
        ],
        "review_evidence_missing" => &[
            "review_id",
            "review_request_id",
            "manifest_id",
            "reviewer",
            "submitted_draft",
            "reason",
        ],
        "review_not_run" => &[
            "review_id",
            "review_request_id",
            "manifest_id",
            "reviewer",
            "submitted_draft",
            "reason",
            "check",
        ],
        _ => return None,
    };
    Some(Fields::Exact(fields))
}

fn filter(value: &mut Value, schema: Projection, rule: Fields) -> bool {
    match value {
        Value::Array(items) => items
            .iter_mut()
            .fold(false, |changed, item| filter(item, schema, rule) | changed),
        Value::Object(fields) => {
            let mut changed = false;
            let media_shape = media_record_shape(fields, rule);
            fields.retain(|name, value| {
                let normalized = normalize_key(name);
                let allowed = match rule {
                    Fields::Exact(names) => names.contains(&name.as_str()),
                    Fields::Orchestration => ORCHESTRATION_FIELDS
                        .split_ascii_whitespace()
                        .any(|key| key == name),
                    Fields::Dynamic => true,
                    Fields::Known | Fields::MediaTarget | Fields::MediaIntakeRow => {
                        allowed(name, schema)
                    }
                    Fields::MediaMetadata => unreachable!("handled before generic recursion"),
                };
                if capability(&normalized)
                    || contains_swift_capability(name)
                    || !allowed
                    || (matches!(name.as_str(), "data" | "bytes")
                        && (value.is_string() || value.is_array())
                        && matches!(schema, Projection::Command | Projection::Backup))
                    || value.as_str().is_some_and(contains_swift_capability)
                    || value
                        .as_str()
                        .is_some_and(|text| unsafe_locator(name, schema, text))
                {
                    changed = true;
                    return false;
                }
                let child = match (rule, name.as_str()) {
                    (Fields::Exact(_), "orchestration") => Fields::Orchestration,
                    (Fields::Orchestration, "missed_note_windows") => {
                        Fields::Exact(&["native_closure_ref", "cutover_ref"])
                    }
                    (Fields::Orchestration, "takeover_notice") => Fields::Exact(&[
                        "message_id",
                        "recipient_session_id",
                        "deliveries",
                        "delivery_status",
                        "native_push",
                    ]),
                    (_, name) if media_scalar_field(media_shape, name) => Fields::MediaMetadata,
                    _ if is_data_map(name) => Fields::Dynamic,
                    _ => Fields::Known,
                };
                changed |= match child {
                    Fields::MediaMetadata => media_scalar_map(value, name == "columns"),
                    _ => filter(value, schema, child),
                };
                true
            });
            changed
        }
        Value::String(text) if contains_swift_capability(text) => {
            *value = Value::Null;
            true
        }
        other => {
            convert_wide_integer(other);
            false
        }
    }
}

// Schema field IDs and source column IDs are authored data. Swift also accepts
// explicit null in source columns.
fn media_scalar_map(value: &mut Value, allow_null: bool) -> bool {
    let Some(fields) = value.as_object_mut() else {
        *value = Value::Null;
        return true;
    };
    let before = fields.len();
    fields.retain(|id, scalar| {
        let valid = !id.trim().is_empty()
            && id.len() <= 256
            && !id.chars().any(char::is_control)
            && !contains_swift_capability(id)
            && match scalar {
                Value::String(text) => !contains_swift_capability(text),
                Value::Number(_) | Value::Bool(_) => true,
                Value::Null => allow_null,
                _ => false,
            };
        convert_wide_integer(scalar);
        valid
    });
    fields.len() != before
}

fn convert_wide_integer(value: &mut Value) {
    match value {
        Value::Number(n)
            if n.as_u64().is_some_and(|n| n > MAX_EXACT)
                || n.as_i64().is_some_and(|n| n.unsigned_abs() > MAX_EXACT) =>
        {
            *value = Value::String(n.to_string());
        }
        _ => {}
    }
}

fn normalize_key(key: &str) -> String {
    key.chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|ch| ch.to_ascii_lowercase())
        .collect()
}

fn capability(key: &str) -> bool {
    key.ends_with("cursor")
        || key.ends_with("cursors")
        || key.ends_with("token")
        || key.ends_with("tokenhash")
        || key.ends_with("bookmark")
        || key.ends_with("secret")
        || key.ends_with("password")
        || key.ends_with("privatekey")
        || key.ends_with("signedurl")
        || key.ends_with("capability")
        || key.ends_with("callback")
        || key.ends_with("handle")
        || key.ends_with("authorizationheader")
        || key.ends_with("apikey")
        || key.ends_with("signingkey")
        || key.ends_with("credentials")
        || key.ends_with("credential")
        || key.ends_with("secretkey")
        || key.ends_with("bearermaterial")
        || matches!(
            key,
            "accesskey"
                | "accesskeyid"
                | "sessionkey"
                | "cursorkey"
                | "cursorsealkey"
                | "verifierkey"
                | "pairingkey"
                | "credentials"
                | "credential"
                | "environment"
                | "env"
                | "headers"
                | "bearer"
                | "auth"
                | "authorization"
                | "stagingid"
                | "stagingpath"
                | "uploadurl"
                | "downloadurl"
                | "readurl"
                | "uploadheaders"
                | "localurl"
                | "securityscopedurl"
                | "fileurl"
                | "ownerkey"
                | "newtoken"
                | "base64"
                | "bytesbase64"
                | "contentbase64"
                | "inlinebytes"
                | "filebytes"
                | "objectbytesbase64"
                | "plaintext"
                | "encodedbytes"
                | "eventcursor"
                | "accesscursor"
                | "nextcursor"
                | "cursor"
                | "contentbytes"
                | "binary"
                | "ownerproof"
                | "ownersignature"
                | "bootstrapkey"
                | "socketpath"
                | "capabilities"
                | "pairing"
                | "challenge"
                | "sessioncredential"
                | "workspacebookmark"
                | "localcapabilities"
                | "bearermaterial"
                | "accesssecret"
                | "capabilitydigest"
                | "nonce"
                | "recoverykey"
                | "enrollmentsecret"
        )
}

fn contains_swift_capability(text: &str) -> bool {
    if !text.as_bytes().contains(&b'.') {
        return false;
    }
    // SealedCursor uses a fixed 49-byte payload with a 12-byte nonce and
    // 16-byte tag. MediaQueryCursor uses ordinary base64 with variable JSON
    // of at least two bytes. The observed context/type and read version
    // tokens encode one HMAC-SHA256 with a trailing base64 pad character.
    for (prefix, width, tail) in [
        ("c1.", 103, b"-_".as_slice()),
        ("ml1.", 40, b"+/"),
        ("mc1.", 43, b"+/"),
        ("mt1.", 43, b"+/"),
        ("r2.", 43, b"+/"),
    ] {
        if text.match_indices(prefix).any(|(start, _)| {
            let payload = &text.as_bytes()[start + prefix.len()..];
            let padded = matches!(prefix, "mc1." | "mt1." | "r2.");
            (!padded || payload.get(width) == Some(&b'='))
                && payload.get(..width).is_some_and(|part| {
                    part.iter()
                        .all(|byte| byte.is_ascii_alphanumeric() || tail.contains(byte))
                })
        }) {
            return true;
        }
    }
    false
}

pub(super) fn verify_immutable_bases(value: &Value) -> Result<()> {
    verify_bases(value, Fields::Known)
}

fn verify_bases(value: &Value, rule: Fields) -> Result<()> {
    match value {
        Value::Array(items) => items.iter().try_for_each(|item| verify_bases(item, rule)),
        Value::Object(fields) => {
            let media_shape = media_record_shape(fields, rule);
            fields.iter().try_for_each(|(key, value)| {
                if media_scalar_field(media_shape, key) {
                    // Authored field IDs are data. A field can share a name with a
                    // structural proof without giving its value that meaning.
                    return Ok(());
                }
                let prefix = match key.as_str() {
                    "content_basis_base64" | "review_basis_base64" | "canonical_basis_base64" => {
                        Some("28:checklist.media.canonical.v1")
                    }
                    "material_definition_base64" => {
                        Some("38:checklist.media.material-definition.v1")
                    }
                    _ => None,
                };
                if let Some(prefix) = prefix {
                    let bytes = value
                        .as_str()
                        .and_then(decode_base64)
                        .ok_or_else(|| refusal("invalid encoded Swift media basis"))?;
                    let text = std::str::from_utf8(&bytes)?;
                    if !text.starts_with(prefix) {
                        return Err(refusal("unsupported encoded Swift media basis"));
                    }
                    if contains_swift_capability(text) {
                        return Err(refusal(
                            "Swift media basis contains a legacy cursor or read capability",
                        ));
                    }
                }
                verify_bases(value, Fields::Known)
            })
        }
        _ => Ok(()),
    }
}

fn decode_base64(text: &str) -> Option<Vec<u8>> {
    if text.is_empty() || !text.len().is_multiple_of(4) {
        return None;
    }
    let bits = |byte: u8| match byte {
        b'A'..=b'Z' => Some(byte - b'A'),
        b'a'..=b'z' => Some(byte - b'a' + 26),
        b'0'..=b'9' => Some(byte - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    };
    let mut bytes = Vec::with_capacity(text.len() / 4 * 3);
    let mut chunks = text.as_bytes().chunks_exact(4).peekable();
    while let Some(chunk) = chunks.next() {
        let (a, b) = (bits(chunk[0])?, bits(chunk[1])?);
        bytes.push((a << 2) | (b >> 4));
        if chunk[2] == b'=' && chunk[3] == b'=' && chunks.peek().is_none() && b & 15 == 0 {
            break;
        }
        let c = bits(chunk[2])?;
        bytes.push((b << 4) | (c >> 2));
        if chunk[3] == b'=' && chunks.peek().is_none() && c & 3 == 0 {
            break;
        }
        bytes.push((c << 6) | bits(chunk[3])?);
    }
    Some(bytes)
}

fn live_locator(s: &str) -> bool {
    let text = s.trim_start();
    let lower = text.to_ascii_lowercase();
    lower.starts_with("file://")
        || lower.starts_with("data:")
        || lower.starts_with("bearer ")
        || lower.contains("?x-amz-")
        || lower.contains("&x-amz-")
        || lower.contains("?x-goog-")
        || lower.contains("&x-goog-")
        || lower.contains("?signature=")
        || lower.contains("&signature=")
        || lower.contains("?access_token=")
        || lower.contains("&access_token=")
}

fn unsafe_locator(name: &str, schema: Projection, text: &str) -> bool {
    if name == "stored_path" {
        // This Swift deletion field is historical provenance. A safe relative
        // spelling can stay; absolute or traversal spellings confer no authority.
        return text.is_empty() || super::paths::parts(text).is_err() || live_locator(text);
    }
    let locator = matches!(
        name,
        "path"
            | "relative_path"
            | "relativePath"
            | "source_locator"
            | "locator"
            | "file_path"
            | "local_path"
            | "root_path"
            | "output_path"
            | "source_root"
            | "snapshot_path"
            | "icon_path"
            | "preview_path"
            | "url"
            | "href"
    );
    locator
        && (live_locator(text)
            || (text.trim_start().starts_with('/')
                && (matches!(schema, Projection::Command | Projection::Backup)
                    || matches!(
                        name,
                        "relative_path"
                            | "relativePath"
                            | "local_path"
                            | "root_path"
                            | "source_root"
                    ))))
}

fn is_data_map(name: &str) -> bool {
    matches!(
        name,
        "counts"
            | "counts_by_state"
            | "retained_reasons"
            | "retained_counts"
            | "tags_by_id"
            | "project_mapping"
            | "task_mapping"
            | "record_mapping"
            | "participant_generations"
            | "authorization_generations"
            | "field_values"
            | "values_by_field"
            | "schema_properties"
            | "explicit_metadata"
            | "properties"
            | "answers"
            | "source_revisions"
    )
}

fn allowed(name: &str, schema: Projection) -> bool {
    // Keep only scoped proof for old backup command results. The import can
    // reauthorize a reference but can never reuse a legacy local path.
    if matches!(schema, Projection::Backup) {
        return matches!(
            name,
            "data"
                | "command_id"
                | "error"
                | "code"
                | "details"
                | "reason"
                | "message"
                | "command_outcome"
                | "format"
                | "manifest_sha256"
                | "operation_id"
                | "status"
                | "restore_supported"
                | "writer_lease_seconds"
                | "receipt_id"
                | "incarnation"
                | "source_incarnation"
                | "source_store_id"
                | "project_id"
                | "retention_days"
        );
    }
    common_fields().contains(name)
}

fn common_fields() -> &'static std::collections::BTreeSet<&'static str> {
    use std::sync::OnceLock;
    static FIELDS: OnceLock<std::collections::BTreeSet<&str>> = OnceLock::new();
    FIELDS.get_or_init(|| {
        include_str!("fields.txt")
            .split_ascii_whitespace()
            .collect()
    })
}

pub(super) fn is_pruned(value: &Value) -> bool {
    value["pruned"] == true && value.get("data").is_none()
}

pub(super) fn command_shape(value: &Value) -> Result<(&'static str, Projection)> {
    if !value.is_object() {
        return Err(refusal("command result is not a JSON envelope"));
    }
    if is_pruned(value) || value["attachment_read_expired"] == true {
        return Ok(("tombstoned", Projection::Command));
    }
    let body = value.get("data").unwrap_or(value);
    if body["format"] == "checklist-store-snapshot" && body["status"] == "complete" {
        return Ok(("retained", Projection::Backup));
    }
    if body.get("base64").is_some()
        || body.get("content_base64").is_some()
        || body.get("attachment_read").is_some()
        || value.get("_attachment_read").is_some()
        || body.get("read_handle").is_some()
    {
        return Ok(("redacted", Projection::Command));
    }
    Ok(("retained", Projection::Command))
}

pub(super) fn command_body(
    value: Value,
    projection: Projection,
    disposition: &str,
) -> Result<(Value, bool)> {
    if disposition == "tombstoned" {
        let mut body = if value["attachment_read_expired"] == true {
            serde_json::json!({"attachment_read_expired":true})
        } else {
            serde_json::json!({"pruned":true})
        };
        if let Some(days) = value["retention_days"].as_u64() {
            body["retention_days"] = days.into();
        }
        return Ok((body, false));
    }
    let mut result = value;
    verify_immutable_bases(&result)?;
    let changed = project(&mut result, projection);
    Ok((result, changed))
}
