//! Activity authorization request, subject, and scoped coverage types.

use checklist_domain::identity::{
    Audience, BROWSER_PROJECT_LIMIT, BrowserCapability, browser_capabilities_valid,
    identifier_valid,
};
use checklist_store_core::{Error, Identity};
use serde::Serialize;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::future::Future;

const MAX_PROJECTS: usize = 2048;

// Browser event coverage stays within the native coverage ceiling (CL-592).
const _: () = assert!(BROWSER_PROJECT_LIMIT <= MAX_PROJECTS);

/// 3I authenticates the presented credential and resolves current capability,
/// grant and designation coverage in the supplied primary snapshot.
pub trait AuthorizeActivity: Send + Sync {
    fn authorize(
        &self,
        db: &mut PgConnection,
        request: ActivityRequest<'_>,
    ) -> impl Future<Output = Result<Coverage, Error>> + Send;
}

#[derive(Clone, Copy)]
pub struct ActivityRequest<'a> {
    pub method: &'static str,
    pub project: Option<&'a str>,
}

type BrowserProject = (String, i64, Vec<BrowserCapability>);

/// The event scope plus every project the reader can see (`visible`, project
/// and grant generation), so a change in the visible set, even among projects
/// without `events_read`, changes the stream authority and resets the stream.
#[derive(Clone, Serialize)]
pub struct BrowserCoverage {
    projects: Vec<BrowserProject>,
    selector: Option<String>,
    visible: Vec<(String, i64)>,
}

impl BrowserCoverage {
    pub fn projects(&self) -> &[BrowserProject] {
        &self.projects
    }
}

#[derive(Clone)]
pub struct Coverage {
    subject: ActivitySubject,
    projects: Vec<(String, i64)>,
    /// Include designation identity, its grant generation and its home grant
    /// if it contributes to the effective coverage.
    designation: Option<(uuid::Uuid, i64, i64)>,
    browser: Option<BrowserCoverage>,
}

impl Coverage {
    pub fn subject(&self) -> &ActivitySubject {
        &self.subject
    }

    pub fn project_ids(&self) -> Vec<&str> {
        self.projects.iter().map(|(id, _)| id.as_str()).collect()
    }

    pub fn browser_coverage(&self) -> Option<&BrowserCoverage> {
        self.browser.as_ref()
    }

    pub fn new(
        subject: ActivitySubject,
        mut projects: Vec<(String, i64)>,
        designation: Option<(uuid::Uuid, i64, i64)>,
    ) -> Result<Self, Error> {
        if subject.audience() == Audience::Browser {
            return Err(Error::Unauthorized);
        }
        if projects.len() > MAX_PROJECTS {
            return Err(Error::Conflict);
        }
        projects.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        if projects
            .iter()
            .any(|(id, generation)| !identifier_valid(id) || *generation < 1)
            || projects.windows(2).any(|pair| pair[0].0 == pair[1].0)
            || (designation.is_some() && subject.audience() != Audience::Agent)
        {
            return Err(Error::Unauthorized);
        }
        Ok(Self {
            subject,
            projects,
            designation,
            browser: None,
        })
    }

    pub fn browser(
        subject: ActivitySubject,
        mut projects: Vec<BrowserProject>,
        selector: Option<&str>,
        mut visible: Vec<(String, i64)>,
    ) -> Result<Self, Error> {
        projects.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        visible.sort_unstable();
        if subject.audience() != Audience::Browser
            || projects.len() > BROWSER_PROJECT_LIMIT
            || visible.len() > BROWSER_PROJECT_LIMIT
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
                visible,
            }),
        })
    }

    pub fn includes(&self, project: &str) -> bool {
        self.projects
            .binary_search_by(|p| p.0.as_str().cmp(project))
            .is_ok()
    }

    pub fn owner(&self) -> bool {
        self.subject.audience() == Audience::Owner
    }

    pub fn check_subject(&self, epoch: i64) -> Result<(), Error> {
        if self.subject.authority_epoch() == epoch {
            Ok(())
        } else {
            Err(Error::Unauthorized)
        }
    }

    pub fn binding(&self, identity: Identity) -> Value {
        let mut binding = json!([
            identity.server_id,
            identity.incarnation,
            self.subject.authority_epoch(),
            self.subject.audience(),
            self.subject.issuer_id(),
            self.subject.generation(),
            self.projects,
            self.designation
        ]);
        if let Some(browser) = &self.browser {
            binding = json!([binding, browser]);
        }
        binding
    }
}

/// Data captured by the trusted credential boundary for activity evaluation.
#[derive(Clone)]
pub struct ActivitySubject {
    pub audience: Audience,
    pub id: String,
    pub principal: String,
    pub generation: i64,
    pub epoch: i64,
}

impl ActivitySubject {
    pub fn audience(&self) -> Audience {
        self.audience
    }

    pub fn issuer_id(&self) -> &str {
        &self.id
    }

    pub fn principal(&self) -> &str {
        &self.principal
    }

    pub fn generation(&self) -> i64 {
        self.generation
    }

    pub fn authority_epoch(&self) -> i64 {
        self.epoch
    }
}
