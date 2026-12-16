-- Answer ticket_contains(haystack, pattern, locale) without its quadratic
-- whole-text scan (CL-570). Every result stays exactly the ICU LIKE result.
-- Per-row functions qualify every name and set no search_path, so PostgreSQL
-- can inline them or keep their plans for the whole statement.
SET LOCAL search_path TO checklist, pg_catalog;

-- ticket_contains without the call overhead: LIKE under the locale's level-2
-- collation. Keep the two functions identical.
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
-- gains one primary per step, so the loop ends. Each step compares with the
-- whole needle, so use it only for characters and short pieces.
CREATE FUNCTION ticket_search_ascii_parse(needle text, locale text)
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

-- ticket_search_ascii_parse for any needle in linear time. The combining
-- grapheme joiner U+034F is ignorable and blocks contractions and reordering.
-- When the needle equals its characters joined by U+034F, its collation
-- elements are those of each character alone, so it has an ASCII equivalent
-- exactly when every character has one, and their concatenation is that text.
-- The NFC form is tried second (I+U+0307 is İ, which equals i in Turkish).
-- Otherwise cut the needle where a joiner changes nothing, every 64 or more
-- characters, and parse the pieces.
CREATE FUNCTION ticket_search_ascii(needle text, locale text)
RETURNS text LANGUAGE plpgsql IMMUTABLE STRICT PARALLEL SAFE
SET search_path = checklist, pg_catalog AS $$
DECLARE
    form text;
    letters text[];
    result text := '';
    complete boolean;
    rest text := needle;
    cut integer;
BEGIN
    IF needle COLLATE "C" !~ E'[^ -~\t\r\n]' THEN
        RETURN ticket_search_fold(needle, locale);
    END IF;
    FOREACH form IN ARRAY ARRAY[needle, normalize(needle, NFC)] LOOP
        letters := regexp_split_to_array(form, '');
        CONTINUE WHEN ticket_search_order(array_to_string(letters, U&'\034F'), needle, locale) <> 0;
        SELECT string_agg(unit.ascii, '' ORDER BY letter.ord), count(unit.ascii) = count(*)
        INTO result, complete
        FROM unnest(letters) WITH ORDINALITY AS letter(ch, ord)
        JOIN (SELECT ch, ticket_search_ascii_parse(ch, locale) AS ascii
              FROM (SELECT DISTINCT ch COLLATE "C" AS ch FROM unnest(letters) ch) distinct_letters
        ) unit ON unit.ch = letter.ch COLLATE "C";
        IF NOT complete THEN
            RETURN NULL;
        ELSIF ticket_search_order(result, needle, locale) = 0 THEN
            RETURN ticket_search_fold(result, locale);
        END IF;
    END LOOP;
    result := '';
    WHILE length(rest) > 64 LOOP
        cut := 64;
        WHILE cut < length(rest) AND ticket_search_order(
            left(rest, cut) || U&'\034F' || substr(rest, cut + 1), rest, locale) <> 0 LOOP
            cut := cut + 64;
        END LOOP;
        EXIT WHEN cut >= length(rest);
        result := result || ticket_search_ascii_parse(left(rest, cut), locale);
        IF result IS NULL THEN
            RETURN NULL;
        END IF;
        rest := substr(rest, cut + 1);
    END LOOP;
    RETURN ticket_search_fold(result || ticket_search_ascii_parse(rest, locale), locale);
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

-- True when haystack holds a character other than printable ASCII, tab or a
-- line break. With ascii_only (the needle has an ASCII equivalent, so every
-- collation element of a match is an ASCII one) skip the listed punctuation:
-- each yields a non-ASCII element alone and in its only contractions (l·, L·
-- and U+FDD1 “), so it can never be part of a match.
CREATE FUNCTION ticket_search_wide(haystack text, ascii_only boolean)
RETURNS boolean LANGUAGE sql IMMUTABLE PARALLEL SAFE AS $$
    SELECT haystack COLLATE "C" ~ CASE WHEN ascii_only
        THEN U&'[^ -~\0009\000A\000D\2013\2014\2018\2019\201C\201D\00D7\2192\00B7\00A7\2212\2713\2022\00B0\2190\2264\2265\2260]'
        ELSE U&'[^ -~\0009\000A\000D]' END
$$;

-- A match holding a wide character has at most gaps ASCII spaces, so it lies
-- within gaps parts on either side of that character's part. Parts are split
-- at single ASCII spaces, so the text from the first character of part n-gaps
-- to the last character of part n+gaps is a substring of haystack. Comparing a
-- text costs about the square of its length (every start and end), so compare
-- the cheapest exact cover: each window, each group of overlapping windows
-- merged, or the whole haystack. With no gaps each window is its own part.
CREATE FUNCTION ticket_search_windows(haystack text, pattern text, gaps integer, locale text,
    ascii_only boolean)
RETURNS boolean LANGUAGE sql IMMUTABLE PARALLEL SAFE AS $$
    WITH windows AS MATERIALIZED (
        SELECT low, high, count(*) FILTER (WHERE low > prior) OVER (ORDER BY ord) AS island
        FROM (
            SELECT ord, low, high, COALESCE(lag(high) OVER (ORDER BY ord), 0) AS prior
            FROM (
                SELECT part, ord, lag(first, gaps, 1) OVER w AS low,
                    lead(first + length(part), gaps, length(haystack) + 1) OVER w AS high
                FROM (
                    SELECT part, ord, (sum(length(part) + 1) OVER (ORDER BY ord) - length(part))::integer AS first
                    FROM string_to_table(haystack, ' ') WITH ORDINALITY AS words(part, ord)
                ) words
                WINDOW w AS (ORDER BY ord)
            ) spans
            WHERE checklist.ticket_search_wide(part, ascii_only)
        ) chained
    ), islands AS MATERIALIZED (
        SELECT island, min(low) AS low, max(high) AS high,
            sum((high - low)::bigint * (high - low))
                < (max(high) - min(low))::bigint * (max(high) - min(low)) AS apart
        FROM windows GROUP BY island
    ), pieces AS MATERIALIZED (
        SELECT low, high FROM islands WHERE NOT apart
        UNION ALL
        SELECT windows.low, windows.high FROM windows JOIN islands USING (island) WHERE islands.apart
    )
    SELECT CASE WHEN gaps = 0 THEN EXISTS (
            SELECT FROM string_to_table(haystack, ' ') AS part
            WHERE checklist.ticket_search_wide(part, ascii_only)
              AND checklist.ticket_search_like(part, pattern, locale))
        WHEN (SELECT sum((high - low)::bigint * (high - low)) FROM pieces)
            > length(haystack)::bigint * length(haystack)
        THEN checklist.ticket_search_like(haystack, pattern, locale)
        ELSE EXISTS (SELECT FROM pieces
            WHERE checklist.ticket_search_like(substr(haystack, low, high - low), pattern, locale)) END
$$;

-- When both texts have plain spaces and the needle has k >= 2 of them, a match
-- has exactly k space characters, each one collation element. The needle's
-- pieces between them match a part suffix, k-1 whole parts and a part prefix.
-- A first or last piece equal to empty text matches at the part boundary.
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
        HAVING bool_and(words.part IS NOT NULL AND CASE pieces.idx
            WHEN 0 THEN checklist.ticket_search_order(pieces.piece, '', locale) = 0
                OR checklist.ticket_search_like(words.part, '%' || pieces.literal, locale)
            WHEN pieces.last THEN checklist.ticket_search_order(pieces.piece, '', locale) = 0
                OR checklist.ticket_search_like(words.part, pieces.literal || '%', locale)
            ELSE checklist.ticket_search_order(words.part, pieces.piece, locale) = 0 END))
$$;

-- Exactly ticket_contains(haystack, needle_pattern, locale) for needle, whose
-- ticket_search_ascii is folded_needle and ticket_search_gaps is gaps. A match
-- made only of ASCII characters is a literal folded substring; any other match
-- contains a wide character.
CREATE FUNCTION ticket_matches(haystack text, needle text, folded_needle text,
    needle_pattern text, gaps integer, locale text)
RETURNS boolean LANGUAGE sql IMMUTABLE PARALLEL SAFE AS $$
    SELECT (folded_needle IS NOT NULL
            AND strpos(checklist.ticket_search_fold(haystack, locale), folded_needle) > 0)
        OR (checklist.ticket_search_wide(haystack, folded_needle IS NOT NULL) AND CASE
            WHEN gaps >= 2 AND checklist.ticket_search_plain_spaces(needle)
                AND checklist.ticket_search_plain_spaces(haystack)
            THEN checklist.ticket_search_sequence(haystack, needle, locale)
            ELSE checklist.ticket_search_windows(haystack, needle_pattern, gaps, locale,
                folded_needle IS NOT NULL) END)
$$;
