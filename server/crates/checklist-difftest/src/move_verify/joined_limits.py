"""Check the logical payload cap for source documents assembled from several rows."""

from collections import defaultdict

from destination_limits import payload_size
from operation_projection import RETENTION_INPUTS, retention_data
from source_preflight import RecordCheck
from storage_projection import deletion_details, graph_deletion_reply


class JoinedPayloadLimits:
    def __init__(self):
        self.retention_inputs = {}
        self.media_jobs = {}
        self.deletion_replies = {}
        self.initial = defaultdict(list)
        self.kept = defaultdict(list)

    def record(self, family, ident, data):
        if family != "storage_job":
            return
        if data.get("cause") == "media_round_delete" and isinstance(data.get("deletion"), dict):
            self.media_jobs[ident] = data
        if data.get("cause") == "descriptor_page" and isinstance(data.get("media_initial_files"), list):
            job = data.get("page_parent")
            if isinstance(job, str):
                self.initial[job].extend(data["media_initial_files"])

    def metadata(self, key, label, value):
        if label in RETENTION_INPUTS:
            self.retention_inputs[label] = value
        elif label == "media-round-deletion-kept:" and isinstance(value, list):
            ident, sep, _ = key.removeprefix(label).rpartition(":")
            if sep:
                self.kept[ident].extend(value)

    def command(self, row, result):
        reply = result.get("data", result)
        if isinstance(reply, dict) and any(field in reply for field in ("_media_deletion_receipt", "byte_deletion_receipt_id")):
            self.deletion_replies[row["principal"], row["command_id"]] = reply

    def finish(self, report):
        if self.retention_inputs:
            values = (self.retention_inputs.get(key) for key in RETENTION_INPUTS)
            check = RecordCheck(report, "metadata", ("backup-retention-settings",))
            payload_size(check, "workflow_records", "details", retention_data(*values), ("value", "backup_history"))
        for ident, data in self.media_jobs.items():
            source_command = data.get("parent_principal"), data.get("parent_command_id")
            reply = self.deletion_replies.get(source_command)
            check = RecordCheck(report, "storage_job", (ident,))
            audit = deletion_details(ident, data, reply)
            payload_size(check, "storage_jobs", "details", audit, ("data", "deletion"))
            if reply is not None and reply.get("_media_deletion_receipt") == ident:
                self.graph_replay(report, ident, data, reply, audit, source_command)

    def graph_replay(self, report, ident, data, reply, audit, command):
        files = self.initial.get(ident, []) if data.get("descriptor_page_generation") else reply.get("files", [])
        kept = (audit.get("kept_attachments") or []) + self.kept.get(ident, [])
        check = RecordCheck(report, "commands", command)
        payload_size(check, "commands", "result", graph_deletion_reply(audit, files, kept), ("result", "deletion"))
