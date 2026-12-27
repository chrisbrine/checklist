//! Route matching for closed browser and owner-web read paths.
use super::*;

fn lookup<T: Copy>(table: &[(&str, T)], key: &str) -> Option<T> {
    table.iter().find_map(|&(k, v)| (k == key).then_some(v))
}

impl<'a> ReadPath<'a> {
    pub fn recognize(path: &'a str) -> Option<Self> {
        let parts: Vec<_> = path.strip_prefix("/v1/")?.split('/').collect();
        let (kind, project, object, item) = match parts.as_slice() {
            ["agents", s, "received"] if segment(s) => (ReadKind::Received, None, Some(*s), None),
            ["projects", p, rest @ ..] if browser_selector::valid(p) => {
                let (k, o, i) = Self::project_route(rest)?;
                (k, Some(*p), o, i)
            }
            parts => (Self::global(parts)?, None, None, None),
        };
        Some(Self {
            kind,
            project,
            object,
            item,
        })
    }

    fn global(parts: &[&str]) -> Option<ReadKind> {
        use ReadKind::*;
        match parts {
            ["workspace", "bootstrap"] => Some(Bootstrap),
            ["workspace", "activity"] => Some(WorkspaceActivity),
            ["workspace", "overview"] => Some(WorkspaceOverview),
            ["workspace", "overview", "summary"] => Some(WorkspaceOverviewSummary),
            ["agents", "roster"] => Some(Roster),
            [one] => lookup(
                &[
                    ("projects", Projects),
                    ("events", Events),
                    ("integrations", Integrations),
                    ("tickets", Tickets),
                    ("workspace", NeedsYou),
                    ("agents", Agents),
                ],
                one,
            ),
            _ => None,
        }
    }

    fn project_route(parts: &[&'a str]) -> Option<(ReadKind, Option<&'a str>, Option<&'a str>)> {
        let [head, rest @ ..] = parts else {
            return Some((ReadKind::Project, None, None));
        };
        if *head == "media" {
            return Self::media_route(rest);
        }
        if rest.is_empty() {
            return Self::project_surface(head).map(|k| (k, None, None));
        }
        let [id, tail @ ..] = rest else { return None };
        segment(id).then(|| Self::project_object_route(head, id, tail))?
    }

    fn project_object_route(
        head: &str,
        id: &'a str,
        tail: &[&'a str],
    ) -> Option<(ReadKind, Option<&'a str>, Option<&'a str>)> {
        use ReadKind::*;
        match head {
            "requests" => Some((Self::request_section(tail)?, Some(id), None)),
            "tickets" => Self::ticket_route(id, tail),
            "triages" => Self::one(
                tail,
                &[("stays", TriageStays), ("batches", TriageBatches)],
                id,
            ),
            "batches" if tail.is_empty() => Some((BatchDetail, Some(id), None)),
            "messages" => Self::opt_one(tail, Note, "deliveries", NoteDeliveries, id),
            _ => None,
        }
    }

    fn one(
        tail: &[&str],
        table: &[(&str, ReadKind)],
        id: &'a str,
    ) -> Option<(ReadKind, Option<&'a str>, Option<&'a str>)> {
        let [s] = tail else { return None };
        Some((lookup(table, s)?, Some(id), None))
    }

    fn opt_one(
        tail: &[&str],
        base: ReadKind,
        sub: &str,
        sub_kind: ReadKind,
        id: &'a str,
    ) -> Option<(ReadKind, Option<&'a str>, Option<&'a str>)> {
        match tail {
            [] => Some((base, Some(id), None)),
            [s] if *s == sub => Some((sub_kind, Some(id), None)),
            _ => None,
        }
    }

    fn request_section(parts: &[&str]) -> Option<ReadKind> {
        use ReadKind::*;
        let [s] = parts else {
            return parts.is_empty().then_some(Request);
        };
        lookup(
            &[
                ("answers", RequestAnswers),
                ("files", RequestFiles),
                ("recipients", RequestRecipients),
            ],
            s,
        )
    }

    fn media_route(parts: &[&'a str]) -> Option<(ReadKind, Option<&'a str>, Option<&'a str>)> {
        use ReadKind::*;
        match parts {
            ["types"] => Some((MediaTypes, None, None)),
            ["rounds"] => Some((MediaRounds, None, None)),
            ["rounds", r, rest @ ..] if segment(r) => Self::media_round_route(r, rest),
            _ => None,
        }
    }

    fn media_round_route(
        r: &'a str,
        rest: &[&'a str],
    ) -> Option<(ReadKind, Option<&'a str>, Option<&'a str>)> {
        use ReadKind::*;
        Some(match rest {
            [] => (MediaRoundHeader, Some(r), None),
            ["items"] => (MediaItems, Some(r), None),
            ["counts"] => (MediaItemCounts, Some(r), None),
            ["items", i] if segment(i) => (MediaItemRead, Some(r), Some(i)),
            ["items", i, "examples"] if segment(i) => (MediaExamples, Some(r), Some(i)),
            _ => return None,
        })
    }

    fn project_surface(head: &str) -> Option<ReadKind> {
        use ReadKind::*;
        lookup(
            &[
                ("tickets", Tickets),
                ("triages", Triages),
                ("epics", Epics),
                ("policy", Policy),
                ("taxonomy", Taxonomy),
                ("history", History),
            ],
            head,
        )
    }

    fn ticket_route(
        task: &'a str,
        parts: &[&'a str],
    ) -> Option<(ReadKind, Option<&'a str>, Option<&'a str>)> {
        use ReadKind::*;
        if let ["submissions", sub] = parts {
            return segment(sub).then_some((SubmissionDetail, Some(task), Some(sub)));
        }
        let [s] = parts else {
            return parts.is_empty().then_some((Ticket, Some(task), None));
        };
        let kind = lookup(
            &[
                ("attempts", Attempts),
                ("review", Review),
                ("relations", Relations),
                ("attachments", Attachments),
                ("requests", TicketRequests),
                ("health", TicketHealth),
                ("earlier-files", EarlierFiles),
                ("sources", TicketSources),
                ("submissions", Submissions),
            ],
            s,
        )?;
        Some((kind, Some(task), None))
    }
}
