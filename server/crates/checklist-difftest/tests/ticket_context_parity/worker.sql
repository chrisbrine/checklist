UPDATE checklist.projects SET context_revision=3,details=details||'{
  "brief":"Current project brief","brief_revision":2,"decisions_revision":2,
  "previous_context_revision_id":"prior-context",
  "pinned_decisions":[
    {"id":"bug-pin","body":"Use the bug workflow","task_kinds":["bug"],"tag_ids":[]},
    {"id":"asset-pin","body":"Asset-only guidance","task_kinds":["asset"],"tag_ids":[]}
  ]
}' WHERE id='project-identity';

INSERT INTO checklist.project_revisions(project_id,id,family,revision,version,details)
VALUES
 ('project-identity','prior-context','project_context_revision',1,1,
  '{"brief":"Retained project brief","brief_revision":1,"decisions_revision":1,
    "pinned_decisions":[{"id":"earlier-pin","body":"Retained pin"}]}'),
 ('other-project','foreign-context','project_context_revision',1,1,'{"brief":"PRIVATE-FIXTURE"}'),
 ('project-identity','wrong-family','policy_revision',1,99,'{"brief":"PRIVATE-FIXTURE"}');

UPDATE checklist.tickets SET kind='bug',current_manifest_id='target'
WHERE project_id='project-identity' AND id='context-ticket';
UPDATE checklist.manifests SET details=details||'{
  "inspection_snapshots":[{"path":"PRIVATE-FIXTURE"}],"evidence":{"path":"PRIVATE-FIXTURE"}
}' WHERE project_id='project-identity' AND id='target';

INSERT INTO checklist.conversations(project_id,id,revision,owner_participant,created_at)
VALUES ('project-identity','conversation-only',1,true,'2026-12-06 02:00:00+00');
INSERT INTO checklist.messages(project_id,id,revision,task_id,conversation_id,author,author_kind,
                               origin,kind,effective_audience,body,created_at)
VALUES
 ('project-identity','visible-note',1,'context-ticket',NULL,'fixture','historical','legacy_agent','note','all',
  repeat('a',1300),'2026-12-06 02:01:00+00'),
 ('project-identity','private-note',1,'context-ticket','conversation-only','fixture','historical',
  'legacy_agent','note','all','PRIVATE-FIXTURE','2026-12-06 02:02:00+00');
INSERT INTO checklist.attachments(project_id,id,revision,task_id,name,mode,availability,created_at,details)
VALUES ('project-identity','attachment',1,'context-ticket','Fixture artifact','reference','available',
        '2026-12-06 02:00:00+00','{"path":"PRIVATE-FIXTURE"}');
