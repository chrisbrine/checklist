-- Answer ticket_contains(haystack, pattern, locale) without its quadratic
-- whole-text scan (CL-570). Every result stays exactly the ICU LIKE result.
-- Per-row functions qualify every name and set no search_path, so PostgreSQL
-- can inline them or keep their plans for the whole statement.
SET LOCAL search_path TO checklist, pg_catalog;

-- ticket_contains without the call overhead: LIKE under the locale's level-2 collation.
CREATE FUNCTION ticket_search_like(haystack text, pattern text, locale text)
RETURNS boolean LANGUAGE sql IMMUTABLE PARALLEL SAFE AS $$
    SELECT CASE split_part(replace(lower(locale),'_','-'),'-',1)
        WHEN 'tr' THEN haystack COLLATE checklist.ticket_search_turkish LIKE pattern
        WHEN 'az' THEN haystack COLLATE checklist.ticket_search_azeri LIKE pattern
        ELSE haystack COLLATE checklist.ticket_search_default LIKE pattern END
$$;

-- Order a and b under the locale's level-2 search collation: -1, 0 or 1.
CREATE FUNCTION ticket_search_order(a text, b text, locale text)
RETURNS integer LANGUAGE sql IMMUTABLE PARALLEL SAFE AS $$
    SELECT CASE split_part(replace(lower(locale),'_','-'),'-',1)
        WHEN 'tr' THEN CASE WHEN a COLLATE checklist.ticket_search_turkish < b THEN -1
            WHEN a COLLATE checklist.ticket_search_turkish = b THEN 0 ELSE 1 END
        WHEN 'az' THEN CASE WHEN a COLLATE checklist.ticket_search_azeri < b THEN -1
            WHEN a COLLATE checklist.ticket_search_azeri = b THEN 0 ELSE 1 END
        ELSE CASE WHEN a COLLATE checklist.ticket_search_default < b THEN -1
            WHEN a COLLATE checklist.ticket_search_default = b THEN 0 ELSE 1 END
    END
$$;

-- Fold ASCII so two ASCII texts are equal exactly when the locale's search
-- collation finds them equal: case pairs, except I and i in Turkish and Azeri.
-- Other characters are unchanged.
CREATE FUNCTION ticket_search_fold(haystack text, locale text)
RETURNS text LANGUAGE sql IMMUTABLE PARALLEL SAFE AS $$
    SELECT CASE WHEN split_part(replace(lower(locale),'_','-'),'-',1) IN ('tr','az')
        THEN translate(haystack, 'ABCDEFGHJKLMNOPQRSTUVWXYZ', 'abcdefghjklmnopqrstuvwxyz')
        ELSE lower(haystack COLLATE "C") END
$$;

-- Return the folded ASCII text that the locale's search collation finds equal
-- to needle, or NULL when no ASCII text is equal. Printable ASCII, tab and line
-- breaks each have one collation element with a nonzero primary, and two of
-- them share a primary only as fold pairs, so the ASCII text is unique up to the
-- fold. Each step appends the character c for which prefix||c <= needle <
-- prefix||c||U+FFFF; U+FFFF has the largest primary, so this holds exactly
-- when the primaries of prefix||c begin the needle's primaries. The prefix
-- gains one primary per step, so the loop ends.
CREATE FUNCTION ticket_search_ascii(needle text, locale text)
RETURNS text LANGUAGE plpgsql IMMUTABLE STRICT PARALLEL SAFE
SET search_path = checklist, pg_catalog AS $$
DECLARE
    prefix text := '';
    step text;
BEGIN
    IF needle COLLATE "C" !~ E'[^ -~\t\r\n]' THEN
        RETURN ticket_search_fold(needle, locale);
    END IF;
    LOOP
        IF ticket_search_order(prefix, needle, locale) = 0 THEN
            RETURN ticket_search_fold(prefix, locale);
        END IF;
        SELECT c INTO step
        FROM (SELECT chr(code) AS c, code FROM unnest(ARRAY[9, 10, 13]) code
              UNION ALL SELECT chr(code), code FROM generate_series(32, 126) code) alphabet
        WHERE ticket_search_order(prefix || c, needle, locale) <= 0
          AND ticket_search_order(needle, prefix || c || U&'\FFFF', locale) < 0
        ORDER BY code LIMIT 1;
        IF step IS NULL THEN
            RETURN NULL;
        END IF;
        prefix := prefix || step;
    END LOOP;
END
$$;

-- Bound the space characters that a text equal to needle can contain: one per
-- character of the needle's compatibility decomposition that is a space. Only
-- these characters carry the space primary, and each carries it once.
CREATE FUNCTION ticket_search_gaps(needle text)
RETURNS integer LANGUAGE sql IMMUTABLE PARALLEL SAFE AS $$
    SELECT regexp_count(normalize(needle, NFKD), U&'[ \00A0\1680\2000-\200A\202F\205F\3000]')
$$;

-- True when every character that carries the space primary is a lone space
-- (U+0020, no-break and other single spaces), never part of a longer element list.
CREATE FUNCTION ticket_search_plain_spaces(haystack text)
RETURNS boolean LANGUAGE sql IMMUTABLE PARALLEL SAFE AS $$
    SELECT checklist.ticket_search_gaps(haystack)
        = regexp_count(haystack, U&'[ \00A0\1680\2000-\200A\202F\205F\3000]')
$$;

-- A match containing a non-ASCII character has at most gaps ASCII spaces, so
-- it lies within gaps parts on either side of that character's part. Parts are
-- split at single ASCII spaces, so the text from the first character of part
-- n-gaps to the last character of part n+gaps is a substring of haystack.
CREATE FUNCTION ticket_search_windows(haystack text, pattern text, gaps integer, locale text)
RETURNS boolean LANGUAGE sql IMMUTABLE PARALLEL SAFE AS $$
    SELECT EXISTS (
        SELECT FROM (
            SELECT part, lag(first, gaps, 1) OVER w AS low,
                lead(first + length(part), gaps, length(haystack) + 1) OVER w AS high
            FROM (
                SELECT part, ord, (sum(length(part) + 1) OVER (ORDER BY ord) - length(part))::integer AS first
                FROM string_to_table(haystack, ' ') WITH ORDINALITY AS words(part, ord)
            ) words
            WINDOW w AS (ORDER BY ord)
        ) windows
        WHERE part COLLATE "C" ~ E'[^ -~\t\r\n]'
          AND checklist.ticket_search_like(substr(haystack, low, high - low), pattern, locale))
$$;

-- When both texts have plain spaces and the needle has k >= 2 of them, a match
-- has exactly k space characters, each one collation element. The needle's
-- pieces between them match a part suffix, k-1 whole parts and a part prefix.
-- Start from the parts equal to the longest inner piece, then check the rest.
CREATE FUNCTION ticket_search_sequence(haystack text, needle text, locale text)
RETURNS boolean LANGUAGE sql IMMUTABLE PARALLEL SAFE AS $$
    WITH words AS MATERIALIZED (
        SELECT part, ord FROM string_to_table(translate(haystack,
            U&'\00A0\1680\2000\2001\2002\2003\2004\2005\2006\2007\2008\2009\200A\202F\205F\3000',
            '                '), ' ') WITH ORDINALITY AS words(part, ord)
    ), pieces AS MATERIALIZED (
        SELECT piece, ord - 1 AS idx, count(*) OVER () - 1 AS last,
            replace(replace(replace(piece, '\', '\\'), '%', '\%'), '_', '\_') AS literal
        FROM string_to_table(translate(needle,
            U&'\00A0\1680\2000\2001\2002\2003\2004\2005\2006\2007\2008\2009\200A\202F\205F\3000',
            '                '), ' ') WITH ORDINALITY AS pieces(piece, ord)
    ), anchor AS MATERIALIZED (
        SELECT piece, idx FROM pieces WHERE idx BETWEEN 1 AND last - 1
        ORDER BY length(piece) DESC, idx LIMIT 1
    ), starts AS MATERIALIZED (
        SELECT DISTINCT words.ord - anchor.idx AS first FROM words CROSS JOIN anchor
        WHERE checklist.ticket_search_order(words.part, anchor.piece, locale) = 0
    )
    SELECT EXISTS (
        SELECT FROM starts CROSS JOIN pieces
        LEFT JOIN words ON words.ord = starts.first + pieces.idx
        GROUP BY starts.first
        HAVING bool_and(COALESCE(CASE pieces.idx
            WHEN 0 THEN checklist.ticket_search_like(words.part, '%' || pieces.literal, locale)
            WHEN pieces.last THEN checklist.ticket_search_like(words.part, pieces.literal || '%', locale)
            ELSE checklist.ticket_search_order(words.part, pieces.piece, locale) = 0 END, false)))
$$;

-- Exactly ticket_contains(haystack, needle_pattern, locale) for needle, whose
-- ticket_search_ascii is folded_needle and ticket_search_gaps is gaps. A match
-- made only of ASCII characters is a literal folded substring; any other match
-- contains a non-ASCII character.
CREATE FUNCTION ticket_matches(haystack text, needle text, folded_needle text,
    needle_pattern text, gaps integer, locale text)
RETURNS boolean LANGUAGE sql IMMUTABLE PARALLEL SAFE AS $$
    SELECT (folded_needle IS NOT NULL
            AND strpos(checklist.ticket_search_fold(haystack, locale), folded_needle) > 0)
        OR (haystack COLLATE "C" ~ E'[^ -~\t\r\n]' AND CASE
            WHEN gaps >= 2 AND checklist.ticket_search_plain_spaces(needle)
                AND checklist.ticket_search_plain_spaces(haystack)
            THEN checklist.ticket_search_sequence(haystack, needle, locale)
            ELSE checklist.ticket_search_windows(haystack, needle_pattern, gaps, locale) END)
$$;
