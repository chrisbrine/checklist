use super::{Error, OffsetDateTime, Result, Target, Value, read_metadata};
use crate::importer::bundle::integer;
use time::Duration;

#[derive(Default)]
pub(in crate::importer::project) struct Marks(Vec<(i64, OffsetDateTime)>);

impl Marks {
    pub(in crate::importer::project) async fn read(db: &mut Target<'_>) -> Result<Self> {
        let Some(value) =
            read_metadata(db, "command_retention_marks", "command_retention_marks").await?
        else {
            return Ok(Self(Vec::new()));
        };
        Self::parse(&value)
    }

    pub(super) fn parse(value: &Value) -> Result<Self> {
        let invalid = || Error::Unproved("command retention marks");
        let marks = value.as_array().ok_or_else(invalid)?;
        let mut result = Vec::with_capacity(marks.len());
        let mut previous = None;
        for value in marks {
            let mark = value
                .as_array()
                .filter(|row| row.len() == 2)
                .ok_or_else(invalid)?;
            let seconds = mark[0]
                .as_f64()
                .filter(|time| time.is_finite())
                .ok_or_else(invalid)?;
            let ordinal = integer(&mark[1])?;
            let nanos = ((seconds * 1_000_000.0).round() as i128).saturating_mul(1000);
            let until = OffsetDateTime::from_unix_timestamp_nanos(nanos)
                .ok()
                .and_then(|at| at.checked_add(Duration::days(30)))
                .ok_or_else(invalid)?;
            if ordinal < 0 || previous.is_some_and(|(last, at)| ordinal < last || until < at) {
                return Err(invalid());
            }
            previous = Some((ordinal, until));
            if ordinal > 0 {
                result.push((ordinal, until));
            }
        }
        Ok(Self(result))
    }

    pub(super) fn deadline(&self, ordinal: Option<i64>) -> Result<Option<OffsetDateTime>> {
        if self.0.is_empty() {
            return Ok(None);
        }
        let ordinal = ordinal
            .filter(|&id| id > 0)
            .ok_or(Error::Unproved("command retention row order"))?;
        let index = self.0.partition_point(|&(last, _)| last < ordinal);
        Ok(self.0.get(index).map(|&(_, at)| at))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn marks_cover_only_the_exact_saved_row_range() {
        let marks = Marks::parse(&json!([[1796155200.125, 2], [1796158800, 8]])).unwrap();
        assert_eq!(
            marks.deadline(Some(2)).unwrap(),
            Some(crate::importer::bundle::timestamp("2026-12-31T20:00:00.125Z").unwrap())
        );
        assert_eq!(
            marks.deadline(Some(3)).unwrap(),
            Some(crate::importer::bundle::timestamp("2026-12-31T21:00:00Z").unwrap())
        );
        assert_eq!(marks.deadline(Some(9)).unwrap(), None);
        assert!(marks.deadline(None).is_err());
        assert!(Marks::parse(&json!([[1000, 7], [1001, 2]])).is_err());
        assert!(Marks::parse(&json!([[1001, 7], [1000, 8]])).is_err());
        assert!(Marks::parse(&json!([[1001, 0], [1000, 0], [1002, 2]])).is_err());
    }
}
