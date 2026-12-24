//! Offline fixture catalog snapshot for unit and negative-fixture tests without PG 19.

use super::catalog::{CatalogSnapshot, ToolSpec, insert_broker_tools};
use checklist_client_transport::mcp::instructions;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

pub(crate) fn build_offline_fixture() -> CatalogSnapshot {
    let mut tools = BTreeMap::new();
    insert_broker_tools(&mut tools);
    for (name, read_only, props) in OFFLINE_CORE_TOOLS {
        let set = checklist_domain::catalog_rules::tool_set(name)
            .map(|s| s.label())
            .unwrap_or("Work");
        let properties = props
            .split(',')
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();
        tools.insert(
            (*name).to_owned(),
            ToolSpec {
                name: (*name).to_owned(),
                description: format!("{set}: Fixture description for {name}."),
                read_only: *read_only,
                properties,
                required: BTreeSet::new(),
                input_schema: offline_nested_schema(name),
            },
        );
    }
    let worker = csv_set(WORKER_TOOLS);
    let reviewer = csv_set(REVIEWER_TOOLS);
    let mut coordinator = worker.clone();
    coordinator.extend(csv_set(COORD_EXTRA_TOOLS));

    let mut role_tools = BTreeMap::new();
    role_tools.insert("worker".into(), worker);
    role_tools.insert("reviewer".into(), reviewer);
    role_tools.insert("coordinator".into(), coordinator);
    CatalogSnapshot {
        instructions: instructions::session_instructions(false),
        tools,
        role_tools,
    }
}

fn csv_set(csv: &str) -> BTreeSet<String> {
    csv.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

fn offline_nested_schema(tool: &str) -> Option<Value> {
    (tool == "work_submit").then(|| {
        json!({
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "project_id": {"type": "string"},
                "attempt_id": {"type": "string"},
                "claim_token": {"type": "string"},
                "expected_revision": {"type": "integer"},
                "acceptance_evidence": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "additionalProperties": false,
                        "properties": {
                            "item": {"type": "integer"},
                            "limitation": {"type": "string"},
                            "observation": {"type": "string"},
                            "evidence_refs": {
                                "type": "array",
                                "items": {
                                    "oneOf": [
                                        {
                                            "type": "object",
                                            "additionalProperties": false,
                                            "properties": {
                                                "kind": {"const": "attachment"},
                                                "attachment_id": {"type": "string"},
                                                "sha256": {"type": "string"}
                                            }
                                        },
                                        {
                                            "type": "object",
                                            "additionalProperties": false,
                                            "properties": {
                                                "kind": {"const": "check"},
                                                "name": {"type": "string"}
                                            }
                                        }
                                    ]
                                }
                            }
                        }
                    }
                }
            }
        })
    })
}

const WORKER_TOOLS: &str = "project_resolve,project_list,project_create,project_workspace_bind,\
service_info,my_work,task_list,task_get,task_context,triage_list,triage_overview,\
triage_parallel_suggest,triage_outcome,changes_list,history_list,work_resume,work_claim,\
work_checkpoint,work_scope_adjust,work_takeover,work_health_get,work_source_capture,\
work_submit,work_submit_prepare,work_validate,work_handoff_prepare,work_handoff_offer,\
work_handoff_accept,session_list,session_attach_task,session_inbox,message_mentions_prepare,\
message_send,message_ack,message_delivery_list,human_request_get,attachment_add,\
attachment_list,attachment_read,attachment_read_release,\
command_status,operation_get,operation_wait";

const REVIEWER_TOOLS: &str = "service_info,task_list,task_get,task_context,triage_list,\
triage_overview,changes_list,history_list,work_resume,work_claim,work_takeover,work_health_get,\
review_prepare,review_context,review_evidence_add,review_prepare_assessment,review_draft_save,\
review_record,review_batch_inputs,batch_prepare,batch_claim,batch_review_record,\
attachment_list,attachment_read,attachment_read_release,\
message_delivery_list,human_request_get,command_status,operation_get,operation_wait";

const COORD_EXTRA_TOOLS: &str = "triage_orchestrate,group_membership,task_bulk_edit,\
task_bulk_undo,batch_prepare,batch_claim,batch_discard,batch_release,batch_submit";

const OFFLINE_CORE_TOOLS: &[(&str, bool, &str)] = &[
    ("service_info", true, ""),
    (
        "project_resolve",
        true,
        "project_id,detail_level,context_versions",
    ),
    ("project_list", true, "cursor,include_archived,limit"),
    (
        "project_create",
        false,
        "command_id,name,key_prefix,icon,accent",
    ),
    (
        "my_work",
        true,
        "project_id,include_suggestions,limit,cursor",
    ),
    (
        "task_list",
        true,
        "project_id,triage_id,epic_id,status_ids,keys,text,archived,fields,detail_level,cursor,limit",
    ),
    ("task_get", true, "project_id,task_id,key"),
    (
        "task_context",
        true,
        "project_id,task_id,detail_level,history_cursor,context_revision_id,context_versions",
    ),
    (
        "triage_list",
        true,
        "project_id,triage_id,key,fields,detail_level,include_archived",
    ),
    (
        "triage_overview",
        true,
        "project_id,triage_id,since_cursor,changed_only,cursor,limit",
    ),
    (
        "triage_parallel_suggest",
        true,
        "project_id,triage_id,max_parallel,proposed_scopes,candidate_reviewers,expected_policy_revision,expected_triage_revision,expected_task_revisions",
    ),
    (
        "triage_outcome",
        true,
        "project_id,triage_id,since_cursor,changed_only",
    ),
    (
        "changes_list",
        true,
        "project_id,task_id,triage_id,scope,cursor,start_from,limit",
    ),
    (
        "history_list",
        true,
        "project_id,task_id,triage_id,epic_id,conversation_id,entity,cursor,limit",
    ),
    (
        "work_resume",
        true,
        "project_id,task_id,triage_id,attempt_id,expected_revision,expected_policy_revision,context_versions",
    ),
    (
        "work_takeover",
        false,
        "command_id,project_id,task_id,expected_revision,reason,file_scopes,lane_scopes,policy_revision,direction_cursor",
    ),
    ("work_health_get", true, "project_id,task_id"),
    (
        "work_claim",
        false,
        "command_id,project_id,task_id,expected_revision,direction_cursor,file_scopes,lane_scopes,phase,policy_revision,review_request_id,target_manifest_id,gate",
    ),
    (
        "work_checkpoint",
        false,
        "command_id,project_id,attempt_id,claim_token,progress,direction_cursor,expected_revision,waiting_for_resource",
    ),
    (
        "work_scope_adjust",
        false,
        "command_id,project_id,attempt_id,claim_token,file_scopes,lane_scopes",
    ),
    (
        "work_submit",
        false,
        "command_id,project_id,attempt_id,claim_token,expected_revision,acceptance_revision,direction_cursor,evidence_manifest,acceptance_evidence,final_report",
    ),
    ("work_submit_prepare", true, "project_id,task_id,attempt_id"),
    ("work_validate", true, "project_id,operation,payload"),
    (
        "work_handoff_prepare",
        true,
        "project_id,task_id,triage_id,target_session_id,summary_overrides",
    ),
    (
        "work_handoff_offer",
        false,
        "command_id,project_id,attempt_id,claim_token,expected_revision,expected_attempt_revision,expected_target_generation,target_session_id,summary,handoff_details",
    ),
    (
        "work_handoff_accept",
        false,
        "command_id,project_id,offer_id,expected_revision",
    ),
    ("session_list", true, "project_id,task_id,cursor,limit"),
    (
        "session_attach_task",
        false,
        "command_id,project_id,task_id",
    ),
    (
        "session_inbox",
        true,
        "project_id,attempt_id,cursor,limit,view,task_id,triage_id,action_types,since_cursor,delivery_id,message_id,notification_ref",
    ),
    (
        "message_mentions_prepare",
        false,
        "command_id,project_id,task_id,body,reply_to,selections",
    ),
    (
        "message_send",
        false,
        "command_id,project_id,task_id,body,recipient,mention_target,reply_to,purpose,expects_reply,expected_reply_from",
    ),
    (
        "message_ack",
        false,
        "command_id,project_id,delivery_id,message_id",
    ),
    (
        "message_delivery_list",
        true,
        "project_id,message_id,task_id,triage_id",
    ),
    ("human_request_get", true, "project_id,request_id"),
    (
        "human_request_snooze",
        false,
        "command_id,project_id,request_id,expected_revision,form_revision,snoozed",
    ),
    (
        "human_request_cancel",
        false,
        "command_id,project_id,request_id,expected_revision,form_revision,reason",
    ),
    (
        "attachment_add",
        false,
        "command_id,project_id,task_id,mode,name,description,expected_sha256,source,path,staged_upload,expected_revision",
    ),
    ("attachment_list", true, "project_id,task_id,cursor,limit"),
    (
        "attachment_read",
        true,
        "project_id,attachment_id,expected_revision,representation,object_version,offset,length",
    ),
    (
        "attachment_read_release",
        false,
        "command_id,project_id,read_hold_id",
    ),
    (
        "triage_orchestrate",
        false,
        "command_id,project_id,triage_id,action,expected_revision,name,progress,reason",
    ),
    (
        "group_membership",
        false,
        "command_id,project_id,group_id,task_id,action,expected_revision,expected_task_revision",
    ),
    (
        "task_bulk_edit",
        false,
        "command_id,project_id,preview,tasks,changes",
    ),
    (
        "task_bulk_undo",
        false,
        "command_id,project_id,original_command_id,tasks,preview",
    ),
    (
        "batch_prepare",
        false,
        "command_id,project_id,phase,triage_id,expected_revision,tasks",
    ),
    (
        "batch_claim",
        false,
        "command_id,project_id,batch_id,policy_revision",
    ),
    (
        "batch_discard",
        false,
        "command_id,project_id,batch_id,expected_revision,reason",
    ),
    (
        "batch_release",
        false,
        "command_id,project_id,batch_id,expected_revision,reason",
    ),
    (
        "batch_submit",
        false,
        "command_id,project_id,batch_id,expected_revision,members",
    ),
    (
        "review_prepare",
        true,
        "project_id,task_id,review_request_id,target_manifest_id,gate,provider,expected_revision",
    ),
    (
        "review_context",
        true,
        "project_id,task_id,review_request_id,target_manifest_id,gate",
    ),
    (
        "review_evidence_add",
        false,
        "command_id,project_id,attempt_id,claim_token,title,body",
    ),
    (
        "review_prepare_assessment",
        true,
        "project_id,task_id,attempt_id,review_request_id,target_manifest_id,gate",
    ),
    (
        "review_draft_save",
        false,
        "command_id,project_id,attempt_id,claim_token,review_request_id,target_manifest_id,gate,direction_cursor,verdict,review_assessment,findings,checks,final_report,reason",
    ),
    (
        "review_draft_submit",
        false,
        "command_id,project_id,task_id,attempt_id,direction_cursor",
    ),
    (
        "review_record",
        false,
        "command_id,project_id,attempt_id,claim_token,review_request_id,target_manifest_id,gate,direction_cursor,verdict,review_assessment,findings,checks,final_report,reason",
    ),
    ("review_batch_inputs", true, "project_id,triage_id"),
    (
        "batch_review_record",
        false,
        "command_id,project_id,batch_id,expected_revision,members",
    ),
    ("backup_create", false, "command_id,project_id"),
    ("command_status", true, "project_id,command_id"),
    ("operation_get", true, "project_id,operation_id"),
    (
        "operation_wait",
        true,
        "project_id,operation_id,timeout_ms,timeout_seconds",
    ),
];
