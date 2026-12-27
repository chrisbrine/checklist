use checklist_domain::identity::identifier_valid;
use checklist_store_core::Error;

pub const ACTIVITY_SQL: &str = include_str!("activity.sql");
pub const MAX_ACTIVITY_ROWS: usize = 50;
pub const MAX_SEARCH_BYTES: usize = 4000;

pub fn validate_activity_filter<'a>(
    project_id: Option<&str>,
    text: Option<&'a str>,
    limit: Option<usize>,
) -> Result<(usize, &'a str), Error> {
    let limit = limit.unwrap_or(MAX_ACTIVITY_ROWS);
    let trimmed = text.unwrap_or_default().trim();
    if !(1..=MAX_ACTIVITY_ROWS).contains(&limit)
        || trimmed.len() > MAX_SEARCH_BYTES
        || trimmed.contains('\0')
        || project_id.is_some_and(|id| !identifier_valid(id))
    {
        return Err(Error::InvalidInput);
    }
    Ok((limit, trimmed))
}
