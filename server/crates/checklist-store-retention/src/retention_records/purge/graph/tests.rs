use super::*;
use futures_util::stream;

fn edge(project: &str, source: &str, target: &str) -> Edge {
    Edge {
        project: Some(project.into()),
        source_id: source.into(),
        target: target.into(),
    }
}

fn attachment(id: &str) -> Owned {
    Owned {
        family: "attachments".into(),
        id: id.into(),
        alias: None,
        source_id: format!("source-{id}"),
        hash: "fixture".into(),
    }
}

#[tokio::test]
async fn file_memberships_keep_the_late_foreign_link_and_transitive_attachment() {
    let mut pointers = TicketPointers::default();
    for id in 0..=EDGE_LIMIT {
        pointers.insert(format!("file-{id}"), true, false);
    }
    let membership = (0..=EDGE_LIMIT).map(|id| edge("p", &format!("file-{id}"), "ticket"));
    let late = [
        edge("other", "file-0", "first"),
        edge("p", "source-first", "second"),
        edge("p", "file-1", "third"),
    ];
    let rows = stream::iter(membership.chain(late).map(Ok));
    let mut budget = pointers.budget("p", 2);
    assert_eq!(budget.indexed_limit(), None);
    let all = read_indexed(&mut budget, rows).await.unwrap();
    assert_eq!(all.len(), EDGE_LIMIT as usize + 4);
    assert!(budget.charge_work(1).is_none());
    let owned = [
        attachment("first"),
        attachment("second"),
        attachment("third"),
    ];
    let shared = shared_sources("p", &owned, &pointers.ignored, &tokens(&owned), &all);
    assert_eq!(shared.len(), 3);
    assert!(shared.contains("source-second"));
}
