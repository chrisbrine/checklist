use super::*;

pub(super) fn decode_detail<T: DeserializeOwned + Serialize>(
    body: &str,
    selected: &str,
    validate: impl FnOnce(&T, &Scope) -> bool,
) -> Decoded {
    decode::<Detail<T>>(body, selected, PAGE_BYTES, |detail, scope| {
        detail.schema_version == 1 && scope.project_id.is_some() && validate(&detail.item, scope)
    })
}

pub(super) fn project(body: &str, selected: &str) -> Decoded {
    decode_detail::<Project>(body, selected, |row, scope| {
        scope.includes(&row.id)
            && revision(&row.revision)
            && checklist_domain::browser_selector::decode(&row.selector).as_ref() == Some(&row.id)
            && bounded_unique(row.pinned_decisions.iter().map(|d| d.id.as_str()), 1000)
            && row.icon.as_ref().is_none_or(|icon| {
                revision(&icon.version) && digest(&icon.sha256) && optional_id(&icon.object_id)
            })
            && row.default_view.as_ref().is_none_or(|v| {
                matches!(v.group_by.as_str(), "status" | "epic" | "none")
                    && matches!(v.order_by.as_str(), "manual" | "priority" | "updated_desc")
            })
    })
}

pub(super) fn policy(body: &str, selected: &str) -> Decoded {
    decode_detail::<Policy>(body, selected, |row, scope| {
        scope.includes(&row.project_id)
            && revision(&row.revision)
            && id_valid(&row.routing_preset)
            && id_valid(&row.review_batch_policy)
            && bounded_unique(row.rules.iter().map(String::as_str), 1000)
            && bounded_unique(row.allowed_providers.iter().map(String::as_str), 32)
            && bounded_unique(row.roles.iter().map(|role| role.role.as_str()), 3)
            && row.roles.iter().all(valid_role)
    })
}

fn valid_role(role: &PolicyRole) -> bool {
    matches!(
        role.role.as_str(),
        "coordinator" | "implementer" | "reviewer"
    ) && bounded_unique(role.providers.iter().map(String::as_str), 32)
        && role
            .preferred_provider
            .as_ref()
            .is_none_or(|provider| role.providers.contains(provider))
}

pub(super) fn taxonomy(body: &str, selected: &str) -> Decoded {
    decode_detail::<Taxonomy>(body, selected, |row, scope| {
        scope.includes(&row.project_id)
            && revision(&row.revision)
            && tickets::collection(&row.statuses, scope)
            && tickets::collection(&row.tags, scope)
            && row.statuses.iter().all(|item| item.category.is_some())
            && row.tags.iter().all(|item| item.category.is_none())
    })
}

pub(super) fn ticket(body: &str, selected: &str) -> Decoded {
    decode_detail::<TicketDetail>(body, selected, |row, scope| {
        row.summary.valid(scope)
            && scope.parent(&row.summary.id)
            && bounded_unique(row.acceptance.iter().map(|i| i.id.as_str()), 1000)
            && row.evidence.as_ref().is_none_or(|e| {
                id_valid(&e.manifest_id) && digest(&e.sha256) && revision(&e.acceptance_revision)
            })
            && ticket_detail_extras_valid(row)
            && row
                .external_refs
                .as_deref()
                .is_none_or(integrations::external_refs_valid)
            && row
                .providers
                .as_deref()
                .is_none_or(integrations::detail_providers_valid)
    })
}

fn ticket_detail_extras_valid(row: &TicketDetail) -> bool {
    row.step
        .as_ref()
        .is_none_or(|s| ticket_records::step_valid(s, &row.summary.project_id))
        && row
            .status_reason
            .as_ref()
            .is_none_or(ticket_records::reason_valid)
        && row.acceptance_revision.as_deref().is_none_or(revision)
        && row
            .earlier_keys
            .as_deref()
            .is_none_or(ticket_records::earlier_keys_valid)
        && row.pending_rules.as_deref().is_none_or(revision)
        && row
            .requirements
            .as_ref()
            .is_none_or(ticket_records::requirements_valid)
}

pub(super) fn request(body: &str, selected: &str) -> Decoded {
    decode_detail::<RequestDetail>(body, selected, |row, scope| {
        row.summary.valid(scope)
            && scope.parent(&row.summary.id)
            && matches!(row.summary.kind, RequestKind::Request)
            && bounded_unique(row.fields.iter().map(|i| i.id.as_str()), 60)
            && row.fields.iter().all(valid_field)
            && bounded_unique(row.answers.iter().map(|i| i.id.as_str()), 10000)
            && row.answers.iter().all(valid_answer)
            && requests::extended(row)
            && row.target.as_ref().is_none_or(valid_target)
    })
}

fn valid_target(target: &RequestTarget) -> bool {
    digest(&target.sha256)
        && (target.manifest_id.is_some() || target.attachment_id.is_some())
        && optional_id(&target.manifest_id)
        && optional_id(&target.attachment_id)
}

pub(super) fn valid_field(field: &RequestField) -> bool {
    matches!(
        field.kind.as_str(),
        "text" | "choice" | "approval" | "check" | "file" | "directory" | "either"
    ) && (field.explains_file != Some(true)
        || matches!(field.kind.as_str(), "file" | "directory" | "either"))
        && bounded_unique(field.options.iter().map(|option| option.id.as_str()), 100)
}

pub(super) fn valid_answer(answer: &Answer) -> bool {
    matches!(answer.origin.as_str(), "owner_verified" | "legacy_human")
        && revision(&answer.form_revision)
        && bounded_unique(
            answer.values.iter().map(|value| value.field_id.as_str()),
            60,
        )
        && answer.values.iter().all(valid_answer_value)
}

fn valid_answer_value(value: &AnswerValue) -> bool {
    value.custom_text.as_ref().is_none_or(|s| s.len() <= 16000)
        && bounded_unique(value.choice_ids.iter().map(String::as_str), 100)
        && bounded_unique(value.files.iter().map(|file| file.id.as_str()), 100)
        && value.files.iter().all(|file| {
            file.sha256.as_deref().is_none_or(digest) && file.size.as_deref().is_none_or(decimal)
        })
}

pub(super) fn needs_you(body: &str, selected: &str) -> Decoded {
    decode::<NeedsYou>(body, selected, PAGE_BYTES, |page, scope| {
        page.schema_version == 1
            && page.project_id == scope.project_id
            && pagination(page.rows.len(), page.has_more, &page.next_cursor)
            && [
                page.open_count.as_str(),
                &page.snoozed_count,
                &page.answered_count,
            ]
            .into_iter()
            .chain(page.review_count.as_deref())
            .chain(page.review_type_count.as_deref())
            .all(decimal)
            && unique(page.rows.iter().map(Row::key), MAX_ROWS)
            && page
                .rows
                .iter()
                .all(|row| row.valid(scope) && !matches!(row.status, RequestStatus::Canceled))
    })
}
