//! CL-715 representative board: 1,000 tickets in `PROJECT` with long briefs (every tenth
//! about 8 KB), acceptance, wide and small custom fields, column-named and null detail
//! keys, prerequisites, tags and Triages, plus 60 same-ID tickets in `OTHER_PROJECT`.
//! Wide values carry markers so a wire trace can prove which ones SQL returned.
use super::{OTHER_PROJECT, PROJECT};
use sqlx::{AssertSqlSafe, PgPool};

pub(crate) const BOARD: i64 = 1000;
pub(crate) const OTHER: i64 = 60;
pub(crate) const BRIEF_MARK: &str = "BRIEFMARK";
pub(crate) const ACCEPT_MARK: &str = "ACCEPTMARK";
pub(crate) const RISK_MARK: &str = "RISKMARK";
pub(crate) const OTHER_MARK: &str = "OTHERMARK";

pub(crate) async fn seed_board(pool: &PgPool) {
    let sql = format!(
        "{taxonomy};{tickets};{other};{relations};{groups}",
        taxonomy = taxonomy(),
        tickets = tickets(),
        other = other_tickets(),
        relations = relations(),
        groups = groups(),
    );
    sqlx::raw_sql(AssertSqlSafe(sql))
        .execute(pool)
        .await
        .unwrap();
}

fn taxonomy() -> String {
    format!(
        "INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
         SELECT p,'cr-'||s.name,1,initcap(s.name),s.name,s.pos
         FROM unnest(ARRAY['{PROJECT}','{OTHER_PROJECT}']) p
         CROSS JOIN unnest(ARRAY['queued','active','review','done']) WITH ORDINALITY s(name,pos);
         INSERT INTO checklist.epics(project_id,id,key,revision,name)
         SELECT p,'cr-epic','CR-E1',1,'Compact reads'
         FROM unnest(ARRAY['{PROJECT}','{OTHER_PROJECT}']) p;
         INSERT INTO checklist.tags(project_id,id,revision,name,color,sort_order)
         SELECT '{PROJECT}','cr-tag-'||k,1,'Tag '||k,'#2'||k||'4',k FROM generate_series(1,3) k"
    )
}

fn tickets() -> String {
    format!(
        "INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,brief,
            readiness,kind,priority,sort_order,archived,trashed,created_at,updated_at,details)
         SELECT '{PROJECT}','cr-'||i,'CR-'||i,1+i%4,'cr-epic',
            'cr-'||(ARRAY['queued','active','review','done'])[1+(i%11)%4],
            'Compact read ticket '||i,
            CASE WHEN i%19<>0 THEN '{BRIEF_MARK} '||repeat('Brief text that explains the work and its limits. ',
                CASE WHEN i%10=0 THEN 160 ELSE 12 END) END,
            CASE WHEN i%9=0 THEN 'draft' ELSE 'ready' END,'work',(ARRAY['low','normal','high'])[1+i%3],
            i,i%23=0,i%29=0,timestamptz '2026-01-01 00:00:00+00'+i*interval '1 minute',
            timestamptz '2026-01-02 00:00:00+00'+i*interval '1 minute',
            {details}
         FROM generate_series(1,{BOARD}) i",
        details = details(),
    )
}

/// Ticket details: acceptance on every row, a wide custom note on every fourth, and the
/// keys that feed derived fields or collide with column names on a few.
fn details() -> String {
    format!(
        "jsonb_strip_nulls(jsonb_build_object(
            'acceptance_revision',1,'origin','agent','created_by','seed',
            'acceptance',jsonb_build_array('{ACCEPT_MARK} '||repeat('An acceptance item names a measurable result. ',
                CASE WHEN i%10=0 THEN 40 ELSE 4 END),'Second item '||i),
            'risk_notes',CASE WHEN i%4=0 THEN '{RISK_MARK} '||repeat('Custom wide risk note. ',60) END,
            'estimate',CASE WHEN i%3=0 THEN i%8 END,
            'planned_assignee',CASE WHEN i%5=0 THEN jsonb_build_object('kind','agent','label','Worker '||i%3) END,
            'assignee',CASE WHEN i%31=0 THEN to_jsonb('legacy assignee'::text) END,
            'disposition',CASE WHEN i%50=0 THEN 'superseded' END,
            'duplicate_of_task_id',CASE WHEN i%97=0 THEN 'cr-1' END,
            'active_verification_request_id',CASE WHEN i%61=0 THEN 'vr-'||i END,
            'work_health',CASE WHEN i%13=0 THEN jsonb_build_object('wait',jsonb_build_object('label','x'),
                'wait_overdue',true) END,
            'status_reason',CASE WHEN i%17=0 THEN jsonb_build_object('text','Waiting on CR-'||(i-1)) END,
            'tag_ids',CASE WHEN i%11=0 THEN jsonb_build_array('cr-tag-1') END,
            'brief',CASE WHEN i%38=0 THEN to_jsonb('{BRIEF_MARK} kept in details'::text) END,
            'title',CASE WHEN i%43=0 THEN to_jsonb('shadowed title'::text) END))
         || CASE WHEN i%37=0 THEN '{{\"null_custom\":null}}'::jsonb ELSE '{{}}'::jsonb END"
    )
}

fn other_tickets() -> String {
    format!(
        "INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,brief,
            readiness,kind,priority,sort_order,created_at,updated_at,details)
         SELECT '{OTHER_PROJECT}','cr-'||i,'CR-'||i,7,'cr-epic','cr-queued','{OTHER_MARK} ticket '||i,
            '{OTHER_MARK} brief','ready','work','high',i,timestamptz '2026-02-01 00:00:00+00',
            timestamptz '2026-02-01 00:00:00+00',jsonb_build_object('estimate','{OTHER_MARK}')
         FROM generate_series(1,{OTHER}) i"
    )
}

/// Required chains, optional edges, unresolved legacy targets and one ticket with eight
/// open blockers.
fn relations() -> String {
    format!(
        "INSERT INTO checklist.relations(project_id,id,revision,source_task_id,target_task_id,
            relation,required,state,created_at,details)
         SELECT '{PROJECT}','cr-rel-'||s||'-'||t,1,'cr-'||s,t,'depends_on',r,st,
            timestamptz '2026-01-03 00:00:00+00'+n*interval '1 second',d
         FROM (SELECT i AS s,'cr-'||(i-1) AS t,true AS r,'active' AS st,'{{}}'::jsonb AS d,i AS n
                 FROM generate_series(7,{BOARD},7) i
               UNION ALL SELECT i,'cr-'||(i-2),false,'active','{{}}'::jsonb,i FROM generate_series(10,{BOARD},7) i
               UNION ALL SELECT i,'legacy-'||i,true,'unresolved',
                 jsonb_build_object('target_legacy_ref','OLD-'||i),i FROM generate_series(41,{BOARD},41) i
               UNION ALL SELECT 600,'cr-'||t,true,'active','{{}}'::jsonb,t FROM generate_series(601,608) t) e;
         INSERT INTO checklist.ticket_tags(project_id,ticket_id,tag_id)
         SELECT '{PROJECT}','cr-'||i,'cr-tag-'||(1+i%3) FROM generate_series(6,{BOARD},6) i
         UNION ALL SELECT '{PROJECT}','cr-'||i,'cr-tag-3' FROM generate_series(8,{BOARD},8) i WHERE i%6<>0"
    )
}

fn groups() -> String {
    format!(
        "INSERT INTO checklist.triages(project_id,id,key,revision,name,archived,created_at,updated_at,details)
         SELECT '{PROJECT}','cr-g'||k,'CR-T'||k,1,'Compact reads pass '||k,false,
            timestamptz '2026-01-01 00:00:00+00',timestamptz '2026-01-01 00:00:00+00','{{}}'::jsonb
         FROM generate_series(1,2) k;
         INSERT INTO checklist.triage_memberships(project_id,id,revision,triage_id,task_id,joined_at)
         SELECT '{PROJECT}','cr-m'||i,1,CASE WHEN i%3=0 THEN 'cr-g1' ELSE 'cr-g2' END,'cr-'||i,
            timestamptz '2026-01-04 00:00:00+00'
         FROM generate_series(1,{BOARD}) i WHERE i%3=0 OR i<200"
    )
}
