use super::{ActivitySubject, Coverage, Cursor, PAGE_ROWS, stream::PageScan};
use checklist_domain::identity::{
    Audience, BrowserCapability, browser_capabilities_valid, identifier_valid,
};
use checklist_store_core::Error;
use futures_util::TryStreamExt;
use serde::Serialize;
use sqlx::PgConnection;

type Project = (String, i64, Vec<BrowserCapability>);

#[derive(Clone, Serialize)]
pub(super) struct BrowserCoverage {
    projects: Vec<Project>,
    selector: Option<String>,
}

impl Coverage {
    pub fn browser(
        subject: ActivitySubject,
        mut projects: Vec<Project>,
        selector: Option<&str>,
    ) -> Result<Self, Error> {
        projects.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        if subject.audience() != Audience::Browser
            || projects.len() > 32
            || projects.windows(2).any(|pair| pair[0].0 == pair[1].0)
            || projects.iter().any(|(id, generation, capabilities)| {
                !identifier_valid(id)
                    || *generation < 1
                    || !browser_capabilities_valid(capabilities)
                    || !capabilities.contains(&BrowserCapability::EventsRead)
                    || selector.is_some_and(|selector| selector != id)
            })
        {
            return Err(Error::Unauthorized);
        }
        Ok(Self {
            subject,
            projects: projects
                .iter()
                .map(|(id, generation, _)| (id.clone(), *generation))
                .collect(),
            designation: None,
            browser: Some(BrowserCoverage {
                projects,
                selector: selector.map(str::to_owned),
            }),
        })
    }
}

pub(super) async fn scan(
    db: &mut PgConnection,
    scope: &BrowserCoverage,
    cursor: &Cursor<'_>,
    after: i64,
    head: i64,
    replaying: bool,
) -> Result<PageScan, Error> {
    let projects: Vec<_> = scope
        .projects
        .iter()
        .map(|(id, _, _)| id.as_str())
        .collect();
    let tickets: Vec<_> = scope
        .projects
        .iter()
        .filter(|(_, _, caps)| caps.contains(&BrowserCapability::TicketsRead))
        .map(|(id, _, _)| id.as_str())
        .collect();
    let mut rows = sqlx::query_as::<_, (i64, String, String)>(include_str!("browser_events.sql"))
        .bind(after)
        .bind(head)
        .bind(PAGE_ROWS)
        .bind(projects)
        .bind(tickets)
        .fetch(db);
    let mut result = PageScan::new(after, true);
    let reserve = if replaying { 8192 } else { 0 };
    while let Some((sequence, project, projection)) = rows.try_next().await? {
        if !result.browser_change(sequence, cursor, &project, &projection, reserve)? {
            break;
        }
    }
    Ok(result)
}
