//! Shared fixture helpers for Claude compaction lineage integration tests (CL-839).

use checklist_cli_container_relay::{
    ConversationTarget, Refusal,
    claude_transcripts::{Seen, TranscriptAccess, session},
};
use serde_json::{Value, json};
use std::{
    ffi::OsStr,
    fs::{self, File},
    io,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};
use uuid::Uuid;

pub(crate) const BG_COMPACT_TITLE: &str = "T3 Code (background compaction)";

pub(crate) struct LocalAccess;

impl TranscriptAccess for LocalAccess {
    type Directory = PathBuf;

    fn subagents(&self, project: &Path, name: &OsStr) -> io::Result<Option<Self::Directory>> {
        let dir = project.join(name).join("subagents");
        if dir.is_dir() {
            Ok(Some(dir))
        } else {
            Ok(None)
        }
    }

    fn open(&self, path: &Path) -> Option<File> {
        fs::OpenOptions::new().read(true).open(path).ok()
    }
}

pub(crate) struct DirFixture {
    pub(crate) dir: PathBuf,
    pub(crate) now: SystemTime,
}

impl DirFixture {
    pub(crate) fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("cl839-{tag}-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        Self {
            dir,
            now: SystemTime::now(),
        }
    }

    pub(crate) fn write(&self, name: &str, lines: &[Value], age_secs: u64) -> PathBuf {
        let path = self.dir.join(name);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        let mut body = String::new();
        for line in lines {
            body.push_str(&line.to_string());
            body.push('\n');
        }
        fs::write(&path, body).unwrap();
        let mtime = self.now - Duration::from_secs(age_secs);
        fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(mtime)
            .unwrap();
        path
    }
}

impl Drop for DirFixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

pub(crate) fn root_lines(
    id: Uuid,
    first_u: &str,
    last_u: &str,
    call_id: Option<&str>,
    title: &str,
) -> Vec<Value> {
    let mut lines = vec![
        json!({"type":"custom-title","customTitle":title,"sessionId":id.to_string()}),
        json!({"type":"user","uuid":first_u,"timestamp":"2026-12-23T01:00:00.000Z","cwd":"/workspaces/checklist","entrypoint":"t3-code","isSidechain":false,"sessionId":id.to_string(),"message":{"role":"user","content":"start"}}),
    ];
    if let Some(tool_id) = call_id {
        lines.push(tool_call_line(
            id,
            "asst-root",
            tool_id,
            "2026-12-23T01:05:00.000Z",
            None,
        ));
    }
    lines.push(json!({"type":"system","subtype":"stop_hook_summary","uuid":last_u,"timestamp":"2026-12-23T01:10:00.000Z","cwd":"/workspaces/checklist","entrypoint":"t3-code","isSidechain":false,"sessionId":id.to_string()}));
    lines
}

pub(crate) fn tool_call_line(
    sid: Uuid,
    uuid: &str,
    tool_id: &str,
    ts: &str,
    forked_from: Option<(Uuid, &str)>,
) -> Value {
    let mut obj = json!({
        "type": "assistant",
        "uuid": uuid,
        "timestamp": ts,
        "cwd": "/workspaces/checklist",
        "entrypoint": "t3-code",
        "isSidechain": false,
        "sessionId": sid.to_string(),
        "message": {"role": "assistant", "content": [{"type": "tool_use", "id": tool_id, "name": "mcp__checklist__work_checkpoint"}]}
    });
    if let Some((parent, msg_uuid)) = forked_from {
        obj["forkedFrom"] = json!({"sessionId": parent.to_string(), "messageUuid": msg_uuid});
    }
    obj
}

pub(crate) fn sidechain_call_line(sid: Uuid, uuid: &str, tool_id: &str, ts: &str) -> Value {
    let mut line = tool_call_line(sid, uuid, tool_id, ts, None);
    line["isSidechain"] = json!(true);
    line
}

pub(crate) struct CompactSpec<'a> {
    pub(crate) child: Uuid,
    pub(crate) parent: Uuid,
    pub(crate) parent_first: &'a str,
    pub(crate) parent_last: &'a str,
    pub(crate) restored_title: Option<&'a str>,
    pub(crate) splice_last_after_compact: bool,
    pub(crate) new_tool_id: Option<&'a str>,
}

pub(crate) fn compacted_lines(spec: CompactSpec<'_>) -> Vec<Value> {
    let (sid, pid) = (spec.child.to_string(), spec.parent.to_string());
    let pre_local = Uuid::new_v4().to_string();
    let (pre_msg, pre_ts, pre_kind) = if spec.splice_last_after_compact {
        ("mid-parent-uuid", "2026-12-23T01:05:00.000Z", "assistant")
    } else {
        (spec.parent_last, "2026-12-23T01:10:00.000Z", "system")
    };
    let (boundary_u, summary_u) = (Uuid::new_v4().to_string(), Uuid::new_v4().to_string());
    let mut lines = vec![
        json!({"type":"user","uuid":Uuid::new_v4().to_string(),"timestamp":"2026-12-23T01:00:00.000Z","cwd":"/workspaces/checklist","entrypoint":"t3-code","isSidechain":false,"sessionId":sid,"forkedFrom":{"sessionId":pid,"messageUuid":spec.parent_first},"message":{"role":"user","content":"start"}}),
        json!({"type":pre_kind,"uuid":pre_local,"timestamp":pre_ts,"cwd":"/workspaces/checklist","entrypoint":"t3-code","isSidechain":false,"sessionId":sid,"forkedFrom":{"sessionId":pid,"messageUuid":pre_msg}}),
        json!({"type":"custom-title","customTitle":BG_COMPACT_TITLE,"sessionId":sid}),
        json!({"type":"queue-operation","operation":"enqueue","content":"/compact","sessionId":sid}),
        json!({"type":"system","subtype":"compact_boundary","uuid":boundary_u,"logicalParentUuid":pre_local,"timestamp":"2026-12-23T02:00:00.000Z","cwd":"/workspaces/checklist","entrypoint":"t3-code","isSidechain":false,"sessionId":sid,"compactMetadata":{"trigger":"manual","preTokens":500000,"postTokens":18000}}),
        json!({"type":"user","uuid":summary_u,"parentUuid":boundary_u,"isCompactSummary":true,"timestamp":"2026-12-23T02:00:01.000Z","cwd":"/workspaces/checklist","entrypoint":"t3-code","isSidechain":false,"sessionId":sid,"message":{"role":"user","content":"Summary"}}),
    ];
    if spec.splice_last_after_compact {
        lines.push(json!({"type":"system","subtype":"stop_hook_summary","uuid":Uuid::new_v4().to_string(),"timestamp":"2026-12-23T01:10:00.000Z","cwd":"/workspaces/checklist","entrypoint":"t3-code","isSidechain":false,"sessionId":sid,"forkedFrom":{"sessionId":pid,"messageUuid":spec.parent_last}}));
    }
    if let Some(title) = spec.restored_title {
        lines.push(json!({"type":"custom-title","customTitle":title,"sessionId":sid}));
    }
    if let Some(tool_id) = spec.new_tool_id {
        lines.push(json!({"type":"user","uuid":Uuid::new_v4().to_string(),"timestamp":"2026-12-23T02:05:00.000Z","cwd":"/workspaces/checklist","entrypoint":"t3-code","isSidechain":false,"sessionId":sid,"message":{"role":"user","content":"continue"}}));
        lines.push(tool_call_line(
            spec.child,
            &Uuid::new_v4().to_string(),
            tool_id,
            "2026-12-23T02:05:05.000Z",
            None,
        ));
    }
    lines
}

pub(crate) fn simple_compacted(
    child: Uuid,
    parent: Uuid,
    title: &str,
    tool_id: Option<&str>,
) -> Vec<Value> {
    compacted_lines(CompactSpec {
        child,
        parent,
        parent_first: "o1",
        parent_last: "o2",
        restored_title: Some(title),
        splice_last_after_compact: false,
        new_tool_id: tool_id,
    })
}

pub(crate) fn prove(
    dir: &Path,
    tool_id: &str,
    now: SystemTime,
) -> Result<ConversationTarget, Refusal> {
    session(&LocalAccess, dir, tool_id, now, &mut Seen::default())
}
