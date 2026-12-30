//! Real owner-web, browser and stream reads against disposable PostgreSQL 19.
pub(crate) use checklist_difftest_support::browser::caching_fixture as caching_fixture;
#[path = "browser_requests/finished.rs"]
mod finished;
pub use checklist_difftest_support::identity as fixtures;
#[path = "browser_requests/live.rs"]
mod live;
#[path = "browser_requests/measure.rs"]
mod measure;
pub use checklist_difftest_support::browser::net as net;
pub use checklist_difftest_support::browser::reader as reader;
#[path = "review/setup.rs"]
mod setup;
#[path = "browser_support/shared_pages.rs"]
mod shared_pages;

use fixtures as identity_fixture;

use caching_fixture::MeasuredFixture;
use checklist_domain::{browser_selector, identity::Digest};
use fixtures::{Fixture, PROJECT};
use reader::Reader;
use serde_json::{Value, json};

async fn seed(m: &MeasuredFixture, n: usize) {
    let options: Vec<_> = (0..100)
        .map(|i| json!({"id":format!("choice{i}"),"label":format!("{i:03}{}","x".repeat(997))}))
        .collect();
    let ids: Vec<_> = options.iter().map(|o| o["id"].clone()).collect();
    let mut questions = vec![
        json!({"id":"q","prompt":"Which colour?","type":"choice","multiple":true,"options":options}),
    ];
    for i in 1..30 {
        questions.push(json!({"id":format!("t{i}"),"prompt":"Which shade?","type":"text"}))
    }
    let form = json!({"title":"Choose paint","blocking":true,"questions":questions,
        "command":{"text":"inspect","expected_result":"rainbow","working_directory":"hiddenmarker"}});
    let digest = Digest::canonical(&form).unwrap().to_string();
    sqlx::query("INSERT INTO checklist.human_requests(project_id,id,revision,task_id,requester_kind,requester_label,
        form_revision,blocking,state,created_at,form,details) VALUES ($1,'r',1,$2,'system','PrincipalMarker',
        301,true,'pending',now(),$3,jsonb_build_object('form_identity',$4::text))")
        .bind(PROJECT).bind(&m.ticket_id).bind(form).bind(&digest).execute(&m.f.pool).await.unwrap();
    if n == 0 {
        return;
    }
    let payload = json!({"form_identity":digest,"action":"answered","complete":false,
        "answers":[{"question_id":"q","option_ids":ids}],"explanation":"ochre",
        "files":[{"file_request_id":"photo","object_refs":[{"object_id":"5373bda3-9137-4200-a2f6-bbfaaae44f31"}]}]});
    sqlx::query("INSERT INTO checklist.request_responses(project_id,id,request_id,revision,form_revision,origin,created_at,payload)
         SELECT $1,'a'||i,'r',1,301,'legacy_human',now()-i*interval '1 second',$2 FROM generate_series(1,$3::int) i")
        .bind(PROJECT).bind(payload).bind(n as i32).execute(&m.f.pool).await.unwrap();
    sqlx::raw_sql(include_str!("browser_requests/seed.sql"))
        .execute(&m.f.pool)
        .await
        .unwrap();
}
