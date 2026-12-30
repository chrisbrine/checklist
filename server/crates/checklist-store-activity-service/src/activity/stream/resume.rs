use super::{Coverage, Cursor, Error, PageScan, PgConnection, Window, scan_events};

pub(super) async fn scan_resume(
    db: &mut PgConnection,
    coverage: &Coverage,
    cursor: &Cursor<'_>,
    window: &Window,
    resume: &str,
    replaying: bool,
) -> Result<PageScan, Error> {
    let after = cursor.open(resume)?;
    if !(window.floor..=window.head).contains(&after) {
        return Err(Error::CursorReset);
    }
    if let Some(browser) = coverage.browser_coverage() {
        super::super::browser::scan(db, browser, cursor, after, window.head, replaying).await
    } else {
        scan_events(db, coverage, cursor, after, window.head, replaying).await
    }
}
