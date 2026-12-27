use super::*;

pub(super) fn decode_page(body: &str, selected: &str, local: bool) -> Decoded {
    decode::<TicketPage>(body, selected, PAGE_BYTES, |page, scope| {
        let window = &page.tickets_page;
        page.schema_version == 1
            && scope.project_id.is_some() == local
            && window.project_id == scope.project_id
            && pagination(window.units.len(), window.has_more, &window.next_cursor)
            && counts_valid(&window.counts)
            && unique(window.units.iter().map(unit_key), MAX_ROWS)
            && window.units.iter().all(|unit| unit_valid(unit, scope))
            && facets(&window.facets, scope)
    })
}

fn counts_valid(counts: &TicketCounts) -> bool {
    decimal(&counts.scoped)
        && decimal(&counts.matched)
        && counts.scoped.parse::<u64>().ok() >= counts.matched.parse::<u64>().ok()
        && unique(counts.categories.iter().map(|count| &count.category), 32)
        && counts
            .categories
            .iter()
            .all(|count| rows::category_valid(&count.category) && decimal(&count.count))
}

fn unit_key(unit: &TicketUnit) -> (&str, &str, &str) {
    match unit {
        TicketUnit::Ticket { ticket } => ticket.key(),
        TicketUnit::Triage { triage } => triage.key(),
    }
}

fn unit_valid(unit: &TicketUnit, scope: &Scope) -> bool {
    match unit {
        TicketUnit::Ticket { ticket } => ticket.valid(scope),
        TicketUnit::Triage { triage } => triage.valid(scope),
    }
}

fn facets(list: &TicketFacets, scope: &Scope) -> bool {
    collection(&list.statuses, scope)
        && collection(&list.tags, scope)
        && collection(&list.epics, scope)
        && collection(&list.triages, scope)
        && list
            .sources
            .as_deref()
            .is_none_or(integrations::source_facets_valid)
}

pub(super) fn collection<T: Row>(items: &[T], scope: &Scope) -> bool {
    unique(items.iter().map(Row::key), 10000) && items.iter().all(|item| item.valid(scope))
}

pub(super) fn triages(body: &str, selected: &str) -> Decoded {
    let scope: Scope = json_input::decode(selected.as_bytes()).map_err(|_| error())?;
    if scope.parent_id.is_none() {
        return page::<Triage>(body, selected, PAGE_BYTES);
    }
    decode::<TriageMembers>(body, selected, PAGE_BYTES, |result, scope| {
        result.triage.valid(scope)
            && scope.parent(&result.triage.id)
            && page_valid(&result.page, scope, |row| {
                row.valid(scope) && row.triage_id == scope.parent_id
            })
    })
}

impl Row for ReviewRow {
    fn key(&self) -> (&str, &str, &str) {
        match self {
            Self::Gate(g) => (&g.project_id, "gate", &g.id),
            Self::Finding(f) => (&f.project_id, "finding", &f.id),
        }
    }

    fn valid(&self, scope: &Scope) -> bool {
        let (project, _, id) = self.key();
        scope.includes(project)
            && id_valid(id)
            && match self {
                Self::Gate(g) => gate_valid(g, scope),
                Self::Finding(f) => finding_valid(f, scope),
            }
    }
}

fn gate_valid(gate: &ReviewGate, scope: &Scope) -> bool {
    scope.parent(&gate.task_id)
        && revision(&gate.revision)
        && id_valid(&gate.manifest_id)
        && digest(&gate.sha256)
        && id_valid(&gate.gate)
        && id_valid(&gate.state)
        && gate.verdict.as_deref().is_none_or(verdict)
        && gate.verdict.is_some() == gate.verdict_id.is_some()
        && optional_id(&gate.verdict_id)
        && optional_id(&gate.submission_id)
        && ticket_records::optional_timestamp(&gate.decided_at)
}

fn finding_valid(finding: &ReviewFinding, scope: &Scope) -> bool {
    scope.parent(&finding.task_id)
        && revision(&finding.revision)
        && id_valid(&finding.request_id)
        && id_valid(&finding.manifest_id)
        && digest(&finding.sha256)
        && id_valid(&finding.gate)
        && id_valid(&finding.severity)
        && id_valid(&finding.disposition)
        && parent_matches(finding)
}

fn parent_matches(finding: &ReviewFinding) -> bool {
    let parent = &finding.parent_gate;
    parent.id == finding.request_id
        && parent.project_id == finding.project_id
        && parent.task_id == finding.task_id
        && parent.manifest_id == finding.manifest_id
        && parent.sha256 == finding.sha256
        && parent.gate == finding.gate
}

fn verdict(value: &str) -> bool {
    matches!(
        value,
        "pass" | "reject" | "evidence_missing" | "not_run" | "blocked"
    )
}

pub(super) fn review(body: &str, selected: &str) -> Decoded {
    decode::<Page<ReviewRow>>(body, selected, PAGE_BYTES, |page, scope| {
        page_valid(page, scope, |row| row.valid(scope)) && matching_review_targets(&page.rows)
    })
}

fn matching_review_targets(rows: &[ReviewRow]) -> bool {
    let gates: BTreeMap<_, _> = rows
        .iter()
        .filter_map(|row| match row {
            ReviewRow::Gate(gate) => Some((gate.id.as_str(), gate)),
            _ => None,
        })
        .collect();
    rows.iter().all(|row| match row {
        ReviewRow::Finding(f) => gates.get(f.request_id.as_str()).is_none_or(|g| {
            g.manifest_id == f.manifest_id && g.sha256 == f.sha256 && g.gate == f.gate
        }),
        _ => true,
    })
}
