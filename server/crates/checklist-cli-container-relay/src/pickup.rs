use crate::t3::Pickup;
use serde_json::Value;
use uuid::Uuid;

pub(crate) fn from_reply(session: Uuid, generation: i64, tool: &str, reply: &Value) -> Vec<Pickup> {
    let result = &reply["result"];
    if result["isError"] != false {
        return Vec::new();
    }
    let content = &result["structuredContent"];
    let deliveries = match tool {
        "session_inbox" => content["deliveries"].as_array().map(Vec::as_slice),
        "message_ack" => content.get("data").map(std::slice::from_ref),
        _ => None,
    };
    deliveries
        .unwrap_or_default()
        .iter()
        .filter_map(|delivery| pickup(session, generation, delivery))
        .collect()
}

fn pickup(session: Uuid, generation: i64, delivery: &Value) -> Option<Pickup> {
    let recipient = delivery["recipient_session_id"]
        .as_str()?
        .parse::<Uuid>()
        .ok()?;
    let recorded = delivery["recipient_authorization_generation"]
        .as_str()?
        .parse::<i64>()
        .ok()?;
    if (recipient, recorded) != (session, generation) {
        return None;
    }
    Some(Pickup {
        session,
        generation,
        delivery: delivery["id"].as_str()?.parse().ok()?,
        message: delivery["message_id"].as_str()?.parse().ok()?,
    })
}
