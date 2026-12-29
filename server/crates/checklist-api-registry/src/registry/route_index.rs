use super::routes::{Access, Route, deployment_routes};
use axum::http::Method;
use checklist_api::base::target::path_matches;
use checklist_api_identity::browser;
use std::collections::{HashMap, HashSet};

pub(super) struct ClientRouteIndex {
    exact_get: HashSet<String>,
    exact_post: HashSet<String>,
    param_get: HashMap<usize, Vec<String>>,
    param_post: HashMap<usize, Vec<String>>,
    other: Vec<Route>,
}

impl ClientRouteIndex {
    pub(super) fn build() -> Self {
        let mut idx = Self {
            exact_get: HashSet::new(),
            exact_post: HashSet::new(),
            param_get: HashMap::new(),
            param_post: HashMap::new(),
            other: Vec::new(),
        };
        for route in deployment_routes().unwrap_or_default() {
            insert_route(&mut idx, route);
        }
        idx
    }

    pub(super) fn allows(&self, method: &Method, raw_path: &str) -> bool {
        if self.allows_exact(method, raw_path) || browser::owner_web_route_allowed(method, raw_path)
        {
            return true;
        }
        self.allows_param(method, raw_path)
    }

    fn allows_exact(&self, method: &Method, raw_path: &str) -> bool {
        match *method {
            Method::GET => self.exact_get.contains(raw_path),
            Method::POST => self.exact_post.contains(raw_path),
            _ => self.other.iter().any(|r| {
                r.method == method.as_str() && !r.path.contains('{') && r.path == raw_path
            }),
        }
    }

    fn allows_param(&self, method: &Method, raw_path: &str) -> bool {
        let segs = raw_path.bytes().filter(|&b| b == b'/').count();
        match *method {
            Method::GET => matches_bucket(&self.param_get, segs, raw_path),
            Method::POST => matches_bucket(&self.param_post, segs, raw_path),
            _ => self.other.iter().any(|r| {
                r.method == method.as_str()
                    && r.path.contains('{')
                    && path_matches(&r.path, raw_path)
            }),
        }
    }
}

fn insert_route(idx: &mut ClientRouteIndex, route: Route) {
    if route.access != Access::Client {
        return;
    }
    let parameterized = route.path.contains('{');
    let segs = route.path.bytes().filter(|&b| b == b'/').count();
    match (route.method, parameterized) {
        ("GET", false) => drop(idx.exact_get.insert(route.path)),
        ("POST", false) => drop(idx.exact_post.insert(route.path)),
        ("GET", true) => idx.param_get.entry(segs).or_default().push(route.path),
        ("POST", true) => idx.param_post.entry(segs).or_default().push(route.path),
        _ => idx.other.push(route),
    }
}

fn matches_bucket(map: &HashMap<usize, Vec<String>>, segs: usize, raw_path: &str) -> bool {
    map.get(&segs)
        .is_some_and(|list| list.iter().any(|tpl| path_matches(tpl, raw_path)))
}
