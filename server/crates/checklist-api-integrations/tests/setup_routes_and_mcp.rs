//! Integration and contract tests for `checklist-api-integrations` (`CL-751`).

#[path = "setup_routes_and_mcp/authority_matrix.rs"]
mod authority_matrix;
#[path = "setup_routes_and_mcp/client_alignment.rs"]
mod client_alignment;
#[path = "setup_routes_and_mcp/fixture.rs"]
mod fixture;
#[path = "setup_routes_and_mcp/fixture_edge.rs"]
mod fixture_edge;
#[path = "setup_routes_and_mcp/fixture_seed.rs"]
mod fixture_seed;
#[path = "setup_routes_and_mcp/gitea_webhook.rs"]
mod gitea_webhook;
#[path = "setup_routes_and_mcp/global_check_poll.rs"]
mod global_check_poll;
#[path = "setup_routes_and_mcp/handle_precheck.rs"]
mod handle_precheck;
#[path = "setup_routes_and_mcp/mcp_helper.rs"]
mod mcp_helper;
#[path = "setup_routes_and_mcp/oauth_saved_clients.rs"]
mod oauth_saved_clients;
#[path = "setup_routes_and_mcp/review_regressions.rs"]
mod review_regressions;
#[path = "setup_routes_and_mcp/setup_connections.rs"]
mod setup_connections;
#[path = "setup_routes_and_mcp/setup_links.rs"]
mod setup_links;
#[path = "setup_routes_and_mcp/suggestions_and_catalog.rs"]
mod suggestions_and_catalog;
#[path = "setup_routes_and_mcp/token_isolation.rs"]
mod token_isolation;
#[path = "setup_routes_and_mcp/writeback.rs"]
mod writeback;
