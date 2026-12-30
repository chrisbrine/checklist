//! Cross-window `MediaRoundDesk` settlement and conflict guard (`L347`).
//! Coordinates shared in-flight/pending round commands across open windows and
//! broadcasts `checklistChange` without settling from events or touching drafts.
pub use super::desk_types::{
    change_event_script, is_media_broadcast_command, is_media_decision_command,
};
use super::{
    MediaNotice,
    desk_types::{
        BulkChunkInfo, ChunkKey, CommandState, ItemTarget, ObservedChange, TrackedCommand,
        conflict_reply, extract_item_revs, is_definitive_reply,
    },
};
use crate::capabilities::valid_id;
use checklist_desktop_core::{PageProject, TransportReply};
use checklist_domain::identity::Digest;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

const MAX_BULK_CHUNKS: usize = 256;

#[derive(Default)]
pub struct RoundDesk {
    pub(super) entries: HashMap<Uuid, TrackedCommand>,
    pub(super) bulk_chunks: HashMap<ChunkKey, BulkChunkInfo>,
}

impl RoundDesk {
    pub fn retain_projects(&mut self, projects: &[PageProject]) {
        let allowed: HashSet<&str> = projects.iter().map(|p| p.id.as_str()).collect();
        self.entries
            .retain(|_, entry| allowed.contains(entry.project_id.as_str()));
        self.bulk_chunks
            .retain(|key, _| allowed.contains(key.project_id.as_str()));
    }

    pub fn acquire_command(
        &mut self,
        view: Uuid,
        project_id: Option<&str>,
        method: &str,
        command_id: Uuid,
        args: &Value,
    ) -> Result<(), TransportReply> {
        let Some(project) = project_id.filter(|p| valid_id(p)) else {
            return Ok(());
        };
        let digest = Digest::command_payload(method, Some(project), args)
            .unwrap_or_else(|_| Digest::hash(b"invalid"));
        if let Some(existing) = self.entries.get_mut(&command_id) {
            return retry_existing(existing, view, project, method, digest);
        }
        let (round_id, targets, chunk) = self.extract_scope(project, method, args);
        if self.has_conflict(&targets, chunk.as_ref()) {
            return Err(conflict_reply(command_id, project, method));
        }
        self.entries.insert(
            command_id,
            TrackedCommand {
                command_id,
                view,
                project_id: project.to_owned(),
                round_id,
                method: method.to_owned(),
                args_digest: digest,
                targets,
                chunk,
                state: CommandState::InFlight,
                expected_round_rev: args["expected_revision"].as_i64(),
                expected_context_token: args["observed_context_token"].as_str().map(str::to_owned),
                expected_item_revs: extract_item_revs(args),
                observed_change: ObservedChange::Unchanged,
            },
        );
        Ok(())
    }

    pub fn finish_command(
        &mut self,
        command_id: Uuid,
        reply: Option<&TransportReply>,
    ) -> Option<MediaNotice> {
        let Some(reply) = reply else {
            self.mark_pending(command_id);
            return None;
        };
        if reply.status == 202 || reply.status >= 500 || matches!(reply.status, 408 | 429) {
            self.mark_pending(command_id);
            return None;
        }
        let body: Option<Value> = reply
            .body
            .as_deref()
            .and_then(|raw| serde_json::from_str(raw).ok());
        if !is_definitive_reply(reply.status, body.as_ref()) {
            self.mark_pending(command_id);
            return None;
        }
        let settled = self.entries.remove(&command_id)?;
        if settled.method == "media_bulk_prepare"
            && reply.status < 300
            && let Some(result) = body.as_ref().map(|v| &v["result"])
        {
            self.learn_bulk_plan(&settled.project_id, result);
        }
        Some(MediaNotice {
            project: settled.project_id,
            round_id: settled.round_id,
            source: Some(settled.view),
        })
    }

    #[cfg(test)]
    pub(crate) fn pending_count(&self) -> usize {
        self.entries.len()
    }

    fn mark_pending(&mut self, command_id: Uuid) {
        if let Some(entry) = self.entries.get_mut(&command_id) {
            entry.state = CommandState::Pending;
        }
    }

    fn has_conflict(&self, targets: &[ItemTarget], chunk: Option<&ChunkKey>) -> bool {
        self.entries.values().any(|entry| {
            let chunk_hit = chunk.is_some() && entry.chunk.as_ref() == chunk;
            let item_hit = targets.iter().any(|t| entry.targets.contains(t));
            chunk_hit || item_hit
        })
    }

    fn extract_scope(
        &self,
        project: &str,
        method: &str,
        args: &Value,
    ) -> (String, Vec<ItemTarget>, Option<ChunkKey>) {
        if method == "media_bulk_apply" {
            return self.extract_bulk_apply_scope(project, args);
        }
        let round_id = args["round_id"].as_str().unwrap_or("*").to_owned();
        let targets = args["items"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|row| row["item_id"].as_str())
            .map(|item_id| ItemTarget {
                project_id: project.to_owned(),
                round_id: round_id.clone(),
                item_id: item_id.to_owned(),
            })
            .collect();
        (round_id, targets, None)
    }

    fn extract_bulk_apply_scope(
        &self,
        project: &str,
        args: &Value,
    ) -> (String, Vec<ItemTarget>, Option<ChunkKey>) {
        let op = args["operation_id"].as_str().unwrap_or_default().to_owned();
        let cid = args["chunk_id"].as_str().unwrap_or_default().to_owned();
        let chunk = (!op.is_empty() && !cid.is_empty()).then(|| ChunkKey {
            project_id: project.to_owned(),
            operation_id: op,
            chunk_id: cid,
        });
        if let Some(info) = chunk.as_ref().and_then(|key| self.bulk_chunks.get(key)) {
            let targets = info
                .items
                .iter()
                .map(|item_id| ItemTarget {
                    project_id: project.to_owned(),
                    round_id: info.round_id.clone(),
                    item_id: item_id.clone(),
                })
                .collect();
            return (info.round_id.clone(), targets, chunk);
        }
        ("*".into(), Vec::new(), chunk)
    }

    pub(super) fn learn_bulk_plan(&mut self, project: &str, plan: &Value) {
        let Some(op_id) = plan["id"].as_str() else {
            return;
        };
        let Some(round_id) = plan["round_id"].as_str() else {
            return;
        };
        let Some(chunks) = plan["chunk_results"].as_array() else {
            return;
        };
        if self.bulk_chunks.len() + chunks.len() > MAX_BULK_CHUNKS {
            self.bulk_chunks.clear();
        }
        for chunk in chunks {
            let Some(chunk_id) = chunk["id"].as_str() else {
                continue;
            };
            let items = chunk["items"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|row| row["item_id"].as_str().map(str::to_owned))
                .collect();
            self.bulk_chunks.insert(
                ChunkKey {
                    project_id: project.to_owned(),
                    operation_id: op_id.to_owned(),
                    chunk_id: chunk_id.to_owned(),
                },
                BulkChunkInfo {
                    round_id: round_id.to_owned(),
                    items,
                },
            );
        }
    }
}

fn retry_existing(
    existing: &mut TrackedCommand,
    view: Uuid,
    project: &str,
    method: &str,
    digest: Digest,
) -> Result<(), TransportReply> {
    let exact = existing.project_id == project
        && existing.method == method
        && existing.args_digest == digest;
    if existing.state == CommandState::Pending && exact {
        existing.state = CommandState::InFlight;
        existing.view = view;
        return Ok(());
    }
    Err(conflict_reply(existing.command_id, project, method))
}
