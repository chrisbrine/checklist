//! CL-570: the bounded matcher must return exactly the original ICU LIKE result.
use crate::fixtures::{create_disposable_database, disposable_endpoint};
use sqlx::{PgPool, postgres::PgPoolOptions};

/// A disposable database migrated through the latest migration.
async fn open_db() -> PgPool {
    let endpoint = disposable_endpoint();
    let database = create_disposable_database(&endpoint).await;
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect_with(endpoint.database(&database))
        .await
        .expect("connect disposable ticket-search database");
    checklist_store_core::migrate(&pool).await.expect("migrate through latest");
    pool
}

// Texts and queries that stress every matcher branch: ASCII folding, ligatures,
// full-width forms, combining accents, Turkish and Azeri I, ignorable characters,
// controls, single and compatibility spaces, U+FDFA, emoji, CJK and LIKE escapes.
// Needles also get an ignorable first or last word (CL-570 review B1).
const DIFFERENTIAL: &str = r#"
WITH tokens(t) AS (VALUES ('tower'),('Recovery'),('é'),(U&'E\0301'),('İstanbul'),('ISTANBUL'),('ıi'),
    ('straße'),('ss'),(U&'\FB01le'),(U&'\FF26\FF55\FF4C\FF4C'),(U&'re\00ADcovery'),(U&'to\200Bwer'),
    (U&'x\0001y'),(U&'tab\0009here'),(U&'\2013'),(U&'don\2019t'),(U&'\00B7'),(U&'\00A0'),(U&'a\00A0b'),
    (U&'\3000'),(U&'\1680'),(U&'\00A8'),(U&'\FDFA'),(U&'\2764\FE0F'),(U&'\4E2D\6587'),('30%_'),('\'),(''),('HX-26'),
    (U&'\00B4'),(U&'l\00B7l'),(U&'\FE0F')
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
    CROSS JOIN LATERAL (VALUES (s), (upper(s)), (normalize(s, NFD)), (replace(s, ' ', U&'\00A0')),
        (U&'\200B ' || s), (s || U&' \00AD')) v(n)
    UNION ALL SELECT 0, unnest(ARRAY['fi', 'FULL', 'É', 'e', 'I', 'İ', 'ı', 'SS', 'ß', ' ', U&'\200B', '%_',
        U&'\2013', 'don''t', U&'\00A8', U&'\0627\0644', 'a b', U&'a\3000b', 'tower tower tower', U&'\2764'])
), props AS (
    SELECT source, n, locale, plan.folded, plan.gaps, plan.wide, plan.pieces,
        '%' || replace(replace(replace(n, '\', '\\'), '%', '\%'), '_', '\_') || '%' AS pattern,
        row_number() OVER (ORDER BY n COLLATE "C", locale, source) AS r
    FROM needles CROSS JOIN (VALUES ('en-US'), ('tr-TR'), ('az')) l(locale)
    CROSS JOIN LATERAL checklist.ticket_search_plan(n, locale) plan
), pairs AS (
    SELECT props.*, corpus.body FROM props CROSS JOIN generate_series(0, 11) k
    JOIN corpus ON corpus.i = CASE k WHEN 0 THEN props.source ELSE 1 + abs(hashint8(props.r * 1009 + k)) % 120 END
), results AS (
    SELECT gaps, checklist.ticket_contains(body, pattern, locale) AS expected,
        checklist.ticket_matches(body, folded, pattern, gaps, locale, wide, pieces) AS actual
    FROM pairs
)
SELECT count(*) AS pairs, count(*) FILTER (WHERE expected) AS matches,
    count(*) FILTER (WHERE actual IS DISTINCT FROM expected) AS mismatches,
    count(*) FILTER (WHERE expected AND gaps >= 2) AS phrases
FROM results"#;

// First or last word equal to empty text: ticket_contains starts or ends the
// match at the space (CL-570 review B1). U+FDD1 U+00A0 is a contraction, so that
// no-break space is no word boundary in an island over 128 characters (recheck 2 B4).
const EDGES: &str = r#"
WITH pad AS (SELECT repeat('w', 45) AS w), cases(h, q) AS (
    VALUES ('foo bär baz qux', U&'\200B bär baz q'), ('foo bär baz qux', U&'\00AD bär baz q'),
        ('foo bär baz qux', U&'\0001 bär baz q'), ('foo bär baz qux', U&'\FE0F bär baz q'),
        ('xx  bär baz', U&'\200B bär baz'), ('xx ä b ', U&'ä b \200B'), ('xx ä b  c', U&'ä b \200B')
    UNION ALL SELECT w || '1 ' || w || '2 ' || w || U&'3 b \FDD1 c d ' || w || '4 ' || w, U&'b \FDD1\00A0c d' FROM pad
    UNION ALL SELECT w || '1 ' || w || '2 ' || w || U&'3 b \FDD1\00A0c d ' || w || '4 ' || w, U&'b \FDD1 c d' FROM pad
    UNION ALL SELECT w || '1 ' || w || '2 ' || w || U&'3 b \FDD1\00A0c d ' || w || '4 ' || w, U&'b \FDD1\00A0c d' FROM pad
)
SELECT count(*) FILTER (WHERE checklist.ticket_contains(h, p, 'en-US')) AS expected,
    count(*) FILTER (WHERE checklist.ticket_matches(h, plan.folded, p, plan.gaps, 'en-US', plan.wide,
        plan.pieces)) AS actual
FROM cases
CROSS JOIN LATERAL (SELECT '%' || q || '%' AS p) pattern
CROSS JOIN LATERAL checklist.ticket_search_plan(q, 'en-US') plan"#;

#[tokio::test]
async fn ticket_matches_equals_ticket_contains_on_crafted_texts() {
    let pool = open_db().await;
    let (pairs, matches, mismatches, phrases): (i64, i64, i64, i64) =
        sqlx::query_as(DIFFERENTIAL).fetch_one(&pool).await.unwrap();
    assert!(
        pairs > 15_000 && matches > 1_000 && phrases > 100,
        "{pairs} {matches} {phrases}"
    );
    assert_eq!(mismatches, 0);
    let (expected, actual): (i64, i64) = sqlx::query_as(EDGES).fetch_one(&pool).await.unwrap();
    assert_eq!((expected, actual), (8, 8));
}

// A 4,000-byte query once took 13 s (default) and 25 s (Turkish) here (CL-570
// review B2), and 6 s when every 64th boundary split a contraction (l·, I+U+0307;
// recheck B3). Each needle is head + unit x times + tail; every case must stay
// fast and give the exact ASCII equivalent (expected head + the repeated unit).
type LongQuery = (
    &'static str,
    &'static str,
    &'static str,
    usize,
    &'static str,
    Option<&'static str>,
);
const LORE: &str = "lorem ipsum dolor ";
const LONG_QUERIES: [LongQuery; 15] = [
    ("en-US", "Wait\u{2026} ", LORE, 222, "", Some("wait... ")),
    ("tr", "Wait\u{2026} ", LORE, 222, "", Some("wait... ")),
    ("en-US", "\u{fb01} ", LORE, 222, "", Some("fi ")),
    ("tr", "\u{fb01} ", LORE, 222, "", Some("fi ")),
    (
        "en-US",
        "\u{ff26}\u{ff35}\u{ff2c}\u{ff2c}\u{a0}",
        LORE,
        222,
        "",
        Some("full "),
    ),
    (
        "tr",
        "\u{ff26}\u{ff35}\u{ff2c}\u{ff2c}\u{a0}",
        LORE,
        222,
        "",
        Some("full "),
    ),
    ("en-US", "I\u{307} ", LORE, 222, "", None),
    ("tr", "I\u{307} ", LORE, 222, "", Some("i ")),
    ("en-US", "x\u{e40}\u{e01} ", LORE, 222, "", None),
    ("tr", "x\u{e40}\u{e01} ", LORE, 222, "", None),
    ("en-US", "x", "l\u{b7}", 1330, "", None),
    ("tr", "x", "l\u{b7}", 1330, "", None),
    ("az", "x", "l\u{b7}", 1330, "", None),
    ("tr", "x", "I\u{307}", 1330, "\u{e40}\u{e01}", None),
    ("az", "x", "I\u{307}", 1330, "\u{e40}\u{e01}", None),
];

#[tokio::test]
async fn ascii_equivalent_of_long_queries_is_fast_and_exact() {
    let pool = open_db().await;
    for (locale, head, unit, times, tail, folded) in LONG_QUERIES {
        let body = unit.repeat(times);
        let start = std::time::Instant::now();
        let ascii: Option<String> =
            sqlx::query_scalar("SELECT checklist.ticket_search_ascii($1, $2)")
                .bind(format!("{head}{body}{tail}"))
                .bind(locale)
                .fetch_one(&pool)
                .await
                .unwrap();
        let elapsed = start.elapsed();
        assert!(elapsed.as_secs() < 2, "{locale} {head}{unit}: {elapsed:?}");
        let expected = folded.map(|head| format!("{head}{body}"));
        assert_eq!(ascii, expected, "{locale} {head}{unit}");
    }
}
