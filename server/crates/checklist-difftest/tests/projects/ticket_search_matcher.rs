//! CL-570: the bounded matcher must return exactly the original ICU LIKE result.
use crate::identity_fixture::{create_disposable_database, disposable_endpoint};
use sqlx::postgres::PgPoolOptions;

// Texts and queries that stress every matcher branch: ASCII folding, ligatures,
// full-width forms, combining accents, Turkish and Azeri I, ignorable characters,
// controls, single and compatibility spaces, U+FDFA, emoji, CJK and LIKE escapes.
const DIFFERENTIAL: &str = r#"
WITH tokens(t) AS (VALUES ('tower'),('Recovery'),('é'),(U&'E\0301'),('İstanbul'),('ISTANBUL'),('ıi'),
    ('straße'),('ss'),(U&'\FB01le'),(U&'\FF26\FF55\FF4C\FF4C'),(U&'re\00ADcovery'),(U&'to\200Bwer'),
    (U&'x\0001y'),(U&'tab\0009here'),(U&'\2013'),(U&'don\2019t'),(U&'\00B7'),(U&'\00A0'),(U&'a\00A0b'),
    (U&'\3000'),(U&'\1680'),(U&'\00A8'),(U&'\FDFA'),(U&'\2764\FE0F'),(U&'\4E2D\6587'),('30%_'),('\'),(''),('HX-26')
), numbered AS (
    SELECT t, row_number() OVER (ORDER BY t COLLATE "C") - 1 AS n, count(*) OVER () AS size FROM tokens
), corpus AS (
    SELECT i, string_agg(t, CASE WHEN (i + j) % 7 = 0 THEN '  ' WHEN (i * j) % 11 = 0 THEN U&'\00A0' ELSE ' ' END
        ORDER BY j) AS body
    FROM generate_series(1, 120) i CROSS JOIN generate_series(1, 3 + i % 17) j
    JOIN numbered ON numbered.n = abs(hashint8(i * 7919 + j)) % numbered.size
    GROUP BY i
), needles AS (
    SELECT i AS source, n FROM corpus
    CROSS JOIN LATERAL (SELECT substr(body, 1 + abs(hashint8(i)) % length(body), 1 + i % 30) AS s) part
    CROSS JOIN LATERAL (VALUES (s), (upper(s)), (normalize(s, NFD)), (replace(s, ' ', U&'\00A0'))) v(n)
    UNION ALL SELECT 0, unnest(ARRAY['fi', 'FULL', 'É', 'e', 'I', 'İ', 'ı', 'SS', 'ß', ' ', U&'\200B', '%_',
        U&'\2013', 'don''t', U&'\00A8', U&'\0627\0644', 'a b', U&'a\3000b', 'tower tower tower', U&'\2764'])
), props AS (
    SELECT source, n, locale, checklist.ticket_search_ascii(n, locale) AS folded,
        checklist.ticket_search_gaps(n) AS gaps,
        '%' || replace(replace(replace(n, '\', '\\'), '%', '\%'), '_', '\_') || '%' AS pattern,
        row_number() OVER (ORDER BY n COLLATE "C", locale, source) AS r
    FROM needles CROSS JOIN (VALUES ('en-US'), ('tr-TR'), ('az')) l(locale)
), pairs AS (
    SELECT props.*, corpus.body FROM props CROSS JOIN generate_series(0, 11) k
    JOIN corpus ON corpus.i = CASE k WHEN 0 THEN props.source ELSE 1 + abs(hashint8(props.r * 1009 + k)) % 120 END
), results AS (
    SELECT gaps, checklist.ticket_contains(body, pattern, locale) AS expected,
        checklist.ticket_matches(body, n, folded, pattern, gaps, locale) AS actual
    FROM pairs
)
SELECT count(*) AS pairs, count(*) FILTER (WHERE expected) AS matches,
    count(*) FILTER (WHERE actual IS DISTINCT FROM expected) AS mismatches,
    count(*) FILTER (WHERE expected AND gaps >= 2) AS phrases
FROM results"#;

#[tokio::test]
async fn ticket_matches_equals_ticket_contains_on_crafted_texts() {
    let endpoint = disposable_endpoint();
    let database = create_disposable_database(&endpoint).await;
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect_with(endpoint.database(&database))
        .await
        .expect("connect disposable matcher database");
    checklist_store_core::migrate(&pool)
        .await
        .expect("migrate through latest");
    let (pairs, matches, mismatches, phrases): (i64, i64, i64, i64) =
        sqlx::query_as(DIFFERENTIAL).fetch_one(&pool).await.unwrap();
    assert!(
        pairs > 15_000 && matches > 1_000 && phrases > 100,
        "{pairs} {matches} {phrases}"
    );
    assert_eq!(mismatches, 0);
}
