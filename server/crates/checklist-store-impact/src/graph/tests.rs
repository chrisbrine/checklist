use super::*;

fn edge(id: &str) -> Value {
    json!({"task_id":id, "key":id, "relation_id":id, "state":"active",
        "required":true, "resolved":true, "satisfied":false})
}

fn ids(input: &[&str]) -> Ids {
    input.iter().map(|s| (*s).to_owned()).collect()
}

#[test]
fn only_direct_changes_and_remaining_reasons() {
    let mut req = Requirements::new();
    req.insert("C".into(), vec![edge("A"), edge("B")]);
    req.insert("D".into(), vec![edge("C")]);
    let a = possible(&ids(&["A"]), &req);
    assert_eq!(remaining(&req, "C", &a)[0]["key"], "B");
    let ab = possible(&ids(&["A", "B"]), &req);
    assert!(remaining(&req, "C", &ab).is_empty());
    assert!(affected(&req, "C", &ab));
    assert!(!affected(&req, "D", &ab));
    assert!(!affected(&req, "already_clear", &ab));
}

#[test]
fn ordering_and_closed_edges_do_not_count_but_unresolved_edges_do() {
    let mut req = Requirements::new();
    let mut preference = edge("B");
    preference["required"] = json!(false);
    let mut done = edge("C");
    done["satisfied"] = json!(true);
    req.insert("A".into(), vec![preference, done]);
    assert_eq!(possible(&ids(&["A"]), &req), ids(&["A"]));
    for (field, value) in [
        ("resolved", json!(false)),
        ("state", json!("unresolved")),
        ("trashed", json!(true)),
        ("disposition", json!("superseded")),
    ] {
        let mut broken = edge("B");
        broken[field] = value;
        req.insert("A".into(), vec![broken]);
        assert_eq!(possible(&ids(&["A", "B"]), &req), ids(&["B"]));
    }
}

#[test]
fn exhaustive_three_node_graphs_match_valid_completion_orders() {
    let nodes = ["A", "B", "C"];
    for graph in 0..512 {
        let mut req = Requirements::new();
        for (i, id) in nodes.iter().enumerate() {
            let edges = nodes
                .iter()
                .enumerate()
                .filter(|(j, _)| graph & (1 << (3 * i + j)) != 0)
                .map(|(_, other)| edge(other))
                .collect();
            req.insert((*id).to_owned(), edges);
        }
        for selection in 1..8 {
            let valid = simulate(graph, selection);
            let names = |mask| names_for(&nodes, mask);
            assert_eq!(possible(&names(selection), &req), names(valid));
        }
    }
}

#[test]
fn edge_order_cannot_change_the_proof() {
    let mut edges: Vec<_> = (0..37).map(|i| edge(&format!("id-{i}"))).collect();
    let assumed = ids(&["id-5"]);
    let mut map = Requirements::from([("candidate".into(), edges.clone())]);
    let expected = remaining(&map, "candidate", &assumed);
    for i in 0..100 {
        edges.rotate_left(i % 37);
        edges.swap((i * 3) % 37, (i * 13) % 37);
        map.insert("candidate".into(), edges.clone());
        assert_eq!(remaining(&map, "candidate", &assumed), expected);
    }
}

fn simulate(graph: i32, selection: i32) -> i32 {
    let mut valid = 0;
    for order in [
        [0, 1, 2],
        [0, 2, 1],
        [1, 0, 2],
        [1, 2, 0],
        [2, 0, 1],
        [2, 1, 0],
    ] {
        valid |= simulate_order(graph, selection, order);
    }
    valid
}

fn simulate_order(graph: i32, selection: i32, order: [i32; 3]) -> i32 {
    let mut done = 0;
    for i in order {
        let needed = (graph >> (3 * i)) & 7;
        if selection & (1 << i) != 0 && needed & !done == 0 {
            done |= 1 << i;
        }
    }
    done
}

fn names_for(nodes: &[&str], mask: i32) -> Ids {
    nodes
        .iter()
        .enumerate()
        .filter(|(i, _)| mask & (1 << i) != 0)
        .map(|(_, name)| (*name).to_owned())
        .collect()
}
