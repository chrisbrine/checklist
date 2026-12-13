use super::Case;
use checklist_store_identity::Credentials;
use reqwest::StatusCode;
use serde_json::{Value, json};

pub(super) struct Note {
    project: String,
    pub(super) message: Value,
    delivery: Value,
    recipient: String,
}

pub(super) async fn send_project(case: &Case, project: &str) -> Vec<Note> {
    let service = case.fixture.service.access_handle();
    let access = &case.machine.access_token;
    let (scope, before) = service.delivery_hint_page(access, None).await.unwrap();
    let mut notes = Vec::new();
    for (sender, recipient) in [(&case.root, &case.child), (&case.child, &case.root)] {
        for task in [Some("root-work"), None] {
            notes.push(send(case, project, sender, recipient, task).await);
        }
    }
    let mut checkpoint = before.checkpoint;
    let mut actual = Vec::new();
    loop {
        let (_, page) = service
            .delivery_hint_page(access, Some((&scope, checkpoint)))
            .await
            .unwrap();
        actual.extend(
            page.hints
                .iter()
                .map(|(_, hint)| hint.payload()["wake"]["delivery_id"].to_owned()),
        );
        if !page.more {
            break;
        }
        assert!(page.checkpoint > checkpoint);
        checkpoint = page.checkpoint;
    }
    let expected: Vec<_> = notes
        .iter()
        .filter(|note| note.recipient == case.root.issuer_id)
        .map(|note| note.delivery.to_owned())
        .collect();
    assert_eq!(actual, expected, "{project}");
    let direct = notes.last().unwrap();
    service
        .inactive_delivery_hint(
            access,
            case.root.issuer_id.parse().unwrap(),
            direct.message.as_str().unwrap().parse().unwrap(),
        )
        .await
        .unwrap();
    notes
}

pub(super) async fn send(
    case: &Case,
    project: &str,
    sender: &Credentials,
    recipient: &Credentials,
    task: Option<&str>,
) -> Note {
    let mut args = json!({"project_id":project,"body":"Cross-project fixture note",
        "recipient":{"kind":"session","session_id":recipient.issuer_id}});
    if let Some(task) = task {
        args["task_id"] = json!(task);
    }
    let result = case
        .http
        .call(&case.fixture, sender, "message_send", args)
        .await;
    let delivery = result["deliveries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|delivery| delivery["recipient_session_id"] == recipient.issuer_id)
        .unwrap();
    assert_eq!(delivery["state"], "queued");
    Note {
        project: project.into(),
        message: result["id"].to_owned(),
        delivery: delivery["id"].to_owned(),
        recipient: recipient.issuer_id.clone(),
    }
}

pub(super) async fn assert_inboxes(case: &Case, notes: &[Note], carried: bool) {
    assert_recipient_inbox(case, &case.root, notes, carried).await;
    assert_recipient_inbox(case, &case.child, notes, carried).await;
}

async fn assert_recipient_inbox(case: &Case, agent: &Credentials, notes: &[Note], carried: bool) {
    let all = inbox(case, agent, "/v1/queries/session_inbox").await;
    for note in notes
        .iter()
        .filter(|note| note.recipient == agent.issuer_id)
    {
        let project = &note.project;
        let path = format!("/v1/projects/{project}/inbox");
        let explicit = inbox(case, agent, &path).await;
        let delivery = find_delivery(&all, note);
        assert_pickup_notice(&all, notes, agent, project);
        assert_pending_note(case, agent, note).await;
        assert_eq!(find_delivery(&explicit, note), delivery, "{project}");
        assert_eq!(delivery["id"] != note.delivery, carried, "{project}");
        if carried {
            ack(case, agent, project, delivery).await;
        }
    }
}

fn assert_pickup_notice(inbox: &Value, notes: &[Note], agent: &Credentials, project: &str) {
    let sent = notes
        .iter()
        .find(|note| note.project == project && note.recipient != agent.issuer_id)
        .expect("outgoing fixture message");
    assert!(
        inbox["messages"].as_array().unwrap().iter().any(|message| {
            message["delivery_notice"]["message_id"] == sent.message
                && message["delivery_notice"]["recipient_session_id"] == sent.recipient
        }),
        "{project}: pickup notice missing"
    );
}

async fn assert_pending_note(case: &Case, agent: &Credentials, note: &Note) {
    let decorated = case
        .fixture
        .service
        .with_pending_notes(
            &agent.access_token,
            &json!({"project_id":note.project}),
            json!({"isError":false,"structuredContent":{}}),
            true,
        )
        .await;
    let items = &decorated["structuredContent"]["_checklist"]["pending_notes"]["items"];
    assert!(
        items
            .as_array()
            .is_some_and(|items| items.iter().any(|item| item["message_id"] == note.message)),
        "{}: pending note missing",
        note.project
    );
}

pub(super) async fn inbox(case: &Case, agent: &Credentials, path: &str) -> Value {
    let (status, reply) = case.http.get(agent, path).await;
    assert_eq!(status, StatusCode::OK, "{path}: {reply}");
    reply["data"].to_owned()
}

fn find_delivery<'a>(inbox: &'a Value, note: &Note) -> &'a Value {
    inbox["deliveries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|delivery| delivery["message_id"] == note.message)
        .unwrap_or_else(|| {
            panic!(
                "Missing message {} in project {}",
                note.message, note.project
            )
        })
}

async fn ack(case: &Case, agent: &Credentials, project: &str, delivery: &Value) {
    let result = case
        .http
        .call(
            &case.fixture,
            agent,
            "message_ack",
            json!({"project_id":project,"delivery_id":delivery["id"]}),
        )
        .await;
    assert_eq!(result["state"], "acknowledged", "{result}");
}
