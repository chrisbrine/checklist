//! Current roles for open questions already visible to one authenticated session.
//! The original delivery stays immutable even if the recipient acquires another duty.
use super::*;
use checklist_domain::communication::expected_response::session_owes_reply;

#[derive(Default)]
pub struct ReplyRoles(BTreeMap<(String, String), &'static str>);

impl ReplyRoles {
    /// Resolve a bounded page together. Skip the query for normal messages,
    /// exact-session questions and pending answers from the original recipient.
    pub async fn load<'a>(
        db: &mut PgConnection,
        session: &str,
        generation: i64,
        items: impl Iterator<Item = (&'a str, &'a str, &'a Value)>,
    ) -> Result<Self, Error> {
        let open: BTreeMap<_, _> = items
            .filter(|(_, _, exp)| {
                !session_owes_reply(exp, session, &[])
                    && session_owes_reply(exp, session, &["handler", "triage_orchestrator"])
            })
            .map(|(p, m, exp)| ((p.to_owned(), m.to_owned()), exp))
            .collect();
        if open.is_empty() {
            return Ok(Self::default());
        }
        let (projects, messages): (Vec<_>, Vec<_>) = open.keys().cloned().unzip();
        let rows = sqlx::query_as::<_, (String, String, bool, bool)>(
            "SELECT m.project_id::text, m.id::text, a.id IS NOT NULL, o.id IS NOT NULL
             FROM unnest($1::text[], $2::text[]) AS page(project_id,message_id)
             JOIN checklist.messages m ON m.project_id=page.project_id AND m.id=page.message_id
             LEFT JOIN checklist.tickets t ON t.project_id=m.project_id AND t.id=m.task_id
             LEFT JOIN checklist.attempts a ON a.project_id=t.project_id AND a.task_id=t.id
               AND a.id=t.active_attempt_id AND a.state='active'
               AND a.session_id=$3 AND a.authorization_generation=$4
             LEFT JOIN checklist.triage_memberships tm ON tm.project_id=m.project_id
               AND tm.task_id=m.task_id AND tm.exited_at IS NULL
             LEFT JOIN checklist.triage_orchestrations o ON o.project_id=m.project_id
               AND o.triage_id=CASE WHEN m.task_id IS NULL THEN m.triage_id ELSE tm.triage_id END
               AND o.ended_at IS NULL AND o.state='active'
               AND o.session_id=$3 AND o.authorization_generation=$4",
        )
        .bind(projects)
        .bind(messages)
        .bind(session)
        .bind(generation)
        .fetch_all(db)
        .await?;
        let verified = rows.into_iter().filter_map(|(p, m, holder, orchestrator)| {
            let key = (p, m);
            let exp = open.get(&key)?;
            let roles = [(holder, "handler"), (orchestrator, "triage_orchestrator")];
            let (_, role) = roles.into_iter()
                .find(|(active, r)| *active && session_owes_reply(exp, session, &[r]))?;
            Some((key, role))
        });
        Ok(Self(verified.collect()))
    }

    pub fn get(&self, project: &str, message: &str) -> Option<&'static str> {
        if self.0.is_empty() {
            return None;
        }
        self.0
            .get(&(project.to_owned(), message.to_owned()))
            .copied()
    }
}
