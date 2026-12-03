use std::{net::SocketAddrV4, path::PathBuf};

#[derive(Debug)]
pub struct Comparison {
    pub suite: String,
    pub case: Option<String>,
    pub rust_listener: SocketAddrV4,
    pub evidence: PathBuf,
}

impl Comparison {
    pub fn parse(args: impl IntoIterator<Item = String>) -> Result<Self, &'static str> {
        let mut args = args.into_iter();
        if args.next().as_deref() != Some("compare") {
            return Err("expected compare");
        }
        let (mut suite, mut case, mut rust_url, mut evidence) = (None, None, None, None);
        while let Some(flag) = args.next() {
            let destination = match flag.as_str() {
                "--suite" => &mut suite,
                "--case" => &mut case,
                "--rust-url" => &mut rust_url,
                "--evidence" => &mut evidence,
                _ => return Err("unknown comparison argument"),
            };
            if destination.is_some() {
                return Err("duplicate comparison argument");
            }
            let value = args.next().ok_or("missing comparison value")?;
            if value.is_empty() || value.starts_with("--") {
                return Err("missing comparison value");
            }
            *destination = Some(value);
        }
        let suite = suite.ok_or("missing --suite")?;
        if !valid_name(&suite) || case.as_deref().is_some_and(|name| !valid_name(name)) {
            return Err("invalid suite or case name");
        }
        let rust_listener: SocketAddrV4 = rust_url
            .as_deref()
            .and_then(|url| url.strip_prefix("http://"))
            .and_then(|authority| authority.parse().ok())
            .filter(|address: &SocketAddrV4| address.ip().octets() == [127, 0, 0, 1])
            .ok_or("expected a disposable Rust listener at http://127.0.0.1:PORT")?;
        Ok(Self {
            suite,
            case,
            rust_listener,
            evidence: PathBuf::from(evidence.ok_or("missing --evidence")?),
        })
    }
}

pub fn valid_name(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 80
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

/// Assembled tests whose common domain observations are compared with Swift.
/// Transport-specific assertions in these cases also run on the Rust service.
const PAIRED_TESTS: &[&str] = &[
    "role_catalog_and_scope_reload",
    "stdio::rust_stdio_compares_disconnected_and_enrolled_catalogs",
    "parity::projects::owner_switch_current_proof_etag_and_exact_receipt",
    "parity::projects::ready_queue_and_required_prerequisites",
    "parity::projects::status_remap_reconciles_ticket_and_taxonomy",
    "parity::projects::bulk_undo_respects_edited_member_and_replays",
    "parity::projects::full_bulk_undo_replays_the_offloaded_receipt",
    "parity::projects::large_status_remap_matches_every_ticket_revision_and_publishes_ordered_audit",
    "parity::projects::real_overview_search_and_ordered_request_projection",
    "parity::projects::localized_ticket_counts_remain_distinct",
    "parity::projects::active_ticket_facets_match_the_selected_surface",
    "parity::projects::epic_delete_refuses_retained_and_foreign_references",
    "parity::projects::epic_delete_refuses_oversized_history_proof",
    "parity::projects::epic_delete_rechecks_an_incoming_reference_after_the_writer_commits",
    "parity::work::stale_group_transition_cannot_apply_after_a_same_caller_move",
    "parity::work::concurrent_claims_owner_assignment_and_live_token_rotation",
    "parity::work::review_returns_keep_the_original_implementation_triage_and_exact_holder_notice",
    "parity::work::helper_claim_keeps_orchestrator_triage_and_blocks_atomic_group_transition",
    "parity::work::weighted_child_lane_fences_a_sibling_until_the_first_child_releases",
    "parity::work::accepted_child_progress_keeps_parent_authority_and_owner_answer_reconciles_known_wait",
    "parity::work::compatible_broker_reenrollment_requires_resume_and_changed_roles_fence_authority",
    "parity::work::fenced_claim_cannot_checkpoint_or_recover_without_current_evidence",
    "parity::work::frozen_review_batch_claims_only_the_original_members",
    "parity::communication::exact_owner_reply_is_single_use_and_same_admission_replays",
    "parity::communication::prepared_mentions_bind_exact_body_selection_and_recipient_generation",
    "parity::communication::ticket_history_hydrates_corrections_and_retractions_from_real_messages",
    "parity::communication::worker_message_with_and_without_ticket_replays_the_original_admission",
    "parity::communication::desktop_effect_receipts_stay_distinct_from_acknowledgment",
    "parity::communication::worker_rich_chart_preserves_exact_large_integer_bytes",
    "parity::communication::signed_designation_preserves_the_separate_home_and_answer_scopes",
    "parity::media::authoring_draft_scope_etag_and_exact_immutable_candidate",
    "parity::media::linked_media_results_follow_each_ticket_and_send_only_changes",
    "parity::media::frozen_intake_refuses_unconfirmed_selection_then_publishes_exact_owner_choice",
    "parity::media::selected_media_intake_reads_the_existing_garage_bytes",
    "parity::terminal_media::cancellation_routes_the_warning_before_the_ticket_leaves_triage",
    "parity::terminal_media::supersession_marks_the_media_round_without_closing_it",
    "parity::terminal_media::terminal_status_remap_recovers_an_unreported_cancellation",
    "parity::terminal_media::last_done_preserves_only_the_still_authorized_former_orchestrator",
    "parity::storage::changed_ticket_invalidates_purge_preview_without_removing_ticket",
    "parity::storage::archive_cleanup_undo_keeps_the_exact_garage_original",
    "parity::storage::published_object_serves_the_exact_paired_range_then_releases_hold",
    "parity::storage::staged_project_bytes_import_and_replay_with_inert_history",
    "parity::storage::import_later_work_blocks_rollback_and_purge_retires_history",
];

pub const PAIRED_TARGETS: &[&str] = &[
    "catalog",
    "parity_workflow",
    "parity_communication",
    "parity_media",
    "parity_storage",
];

pub fn paired_target(test: &str) -> Option<&'static str> {
    if matches!(
        test,
        "parity::projects::full_bulk_undo_replays_the_offloaded_receipt"
            | "parity::projects::large_status_remap_matches_every_ticket_revision_and_publishes_ordered_audit"
    ) {
        return Some("parity_storage");
    }
    let module = test
        .strip_prefix("parity::")
        .and_then(|name| name.split("::").next());
    match module {
        None => Some("catalog"),
        Some("projects" | "work") => Some("parity_workflow"),
        Some("communication" | "streams") => Some("parity_communication"),
        Some("media" | "terminal_media") => Some("parity_media"),
        Some("storage" | "protected_copy") => Some("parity_storage"),
        Some(_) => None,
    }
}

pub fn paired_tests(case: Option<&str>) -> impl Iterator<Item = &'static str> {
    PAIRED_TESTS
        .iter()
        .copied()
        .filter(move |test| case.is_none_or(|case| test.rsplit("::").next() == Some(case)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn assembled_registration_is_exact_and_unambiguous() {
        let mut short = BTreeSet::new();
        for test in paired_tests(None) {
            let name = test.rsplit("::").next().unwrap();
            assert!(PAIRED_TARGETS.contains(&paired_target(test).unwrap()));
            assert!(short.insert(name));
            assert_eq!(paired_tests(Some(name)).collect::<Vec<_>>(), [test]);
        }
        assert_eq!(paired_tests(Some("projects")).count(), 0);
    }
}
