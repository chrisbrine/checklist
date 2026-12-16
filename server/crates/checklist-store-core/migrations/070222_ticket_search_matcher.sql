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
-- The 16 single spaces (U+00A0, U+1680, U+2000-U+200A, U+202F, U+205F, U+3000)
-- each equal U+0020 and become it. Other characters are unchanged.
CREATE FUNCTION ticket_search_fold(haystack text, locale text)
RETURNS text LANGUAGE sql IMMUTABLE PARALLEL SAFE AS $$
    SELECT CASE WHEN split_part(replace(lower(locale),'_','-'),'-',1) IN ('tr','az')
        THEN translate(spaced, 'ABCDEFGHJKLMNOPQRSTUVWXYZ', 'abcdefghjklmnopqrstuvwxyz')
        ELSE lower(spaced COLLATE "C") END
    FROM (SELECT CASE WHEN haystack COLLATE "C" ~ U&'[\00A0\1680\2000-\200A\202F\205F\3000]'
        THEN regexp_replace(haystack, U&'[\00A0\1680\2000-\200A\202F\205F\3000]', ' ', 'g')
        ELSE haystack END AS spaced) spaces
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

-- ticket_search_ascii_parse for any needle at bounded cost. The combining
-- grapheme joiner U+034F is ignorable and blocks contractions and reordering.
-- When the needle equals its characters joined by U+034F, its collation
-- elements are those of each character alone, so it has an ASCII equivalent
-- exactly when every distinct character has one (stop at the first that has
-- none), and their concatenation is that text. The NFC form is tried second
-- (I+U+0307 is İ, which equals i in Turkish). Otherwise cut the needle at the
-- first boundary at least 64 characters on where a joiner changes nothing,
-- testing each boundary once, and solve each piece (strictly shorter than the
-- needle) the same way: at most one comparison per character. Only a needle
-- with no safe cut goes to the quadratic parse, which stops at its first
-- non-ASCII element.
CREATE FUNCTION ticket_search_ascii(needle text, locale text)
RETURNS text LANGUAGE plpgsql IMMUTABLE STRICT PARALLEL SAFE
SET search_path = checklist, pg_catalog AS $$
DECLARE
    form text;
    letters text[];
    letter text;
    units text[];
    found text[];
    result text;
    rest text := needle;
    cut integer;
BEGIN
    IF needle COLLATE "C" !~ E'[^ -~\t\r\n]' THEN
        RETURN ticket_search_fold(needle, locale);
    END IF;
    FOREACH form IN ARRAY ARRAY[needle, normalize(needle, NFC)] LOOP
        letters := regexp_split_to_array(form, '');
        CONTINUE WHEN ticket_search_order(array_to_string(letters, U&'\034F'), needle, locale) <> 0;
        units := '{}';
        found := '{}';
        FOR letter IN SELECT DISTINCT ch COLLATE "C" FROM unnest(letters) ch ORDER BY 1 DESC LOOP
            result := ticket_search_ascii_parse(letter, locale);
            IF result IS NULL THEN
                RETURN NULL;
            END IF;
            units := units || letter;
            found := found || result;
        END LOOP;
        SELECT string_agg(jsonb_object(units, found) ->> ch, '' ORDER BY ord) INTO result
        FROM unnest(letters) WITH ORDINALITY AS piece(ch, ord);
        IF ticket_search_order(result, needle, locale) = 0 THEN
            RETURN ticket_search_fold(result, locale);
        END IF;
    END LOOP;
    result := '';
    WHILE length(rest) > 64 LOOP
        cut := 64;
        WHILE cut < length(rest) AND ticket_search_order(
            left(rest, cut) || U&'\034F' || substr(rest, cut + 1), rest, locale) <> 0 LOOP
            cut := cut + 1;
        END LOOP;
        EXIT WHEN cut >= length(rest);
        result := result || ticket_search_ascii(left(rest, cut), locale);
        IF result IS NULL THEN
            RETURN NULL;
        END IF;
        rest := substr(rest, cut + 1);
    END LOOP;
    result := result || CASE WHEN rest = needle THEN ticket_search_ascii_parse(rest, locale)
        ELSE ticket_search_ascii(rest, locale) END;
    IF result IS NULL OR ticket_search_order(result, needle, locale) = 0 THEN
        RETURN result;
    END IF;
    RETURN ticket_search_ascii_parse(needle, locale);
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
-- (U+0020, no-break and other single spaces), never part of a longer element list
-- and never in a contraction. U+FDD1 U+00A0 is the only contraction of a single
-- space.
CREATE FUNCTION ticket_search_plain_spaces(haystack text)
RETURNS boolean LANGUAGE sql IMMUTABLE PARALLEL SAFE AS $$
    SELECT strpos(haystack, U&'\FDD1\00A0') = 0
        AND checklist.ticket_search_gaps(haystack)
            = regexp_count(haystack, U&'[ \00A0\1680\2000-\200A\202F\205F\3000]')
$$;

-- Per query: the folded ASCII equivalent, the space bound, the class of
-- characters a match outside the folded strpos must contain, and the words of
-- a phrase for ticket_search_sequence. The single spaces and U+2026 (equal to
-- "...") carry only ASCII elements and are in no contraction except U+FDD1
-- U+00A0, whose U+FDD1 is wide, so they never make a match need a window: skip
-- them, except U+2026 when the equivalent contains "...". OFFSET 0 keeps the
-- planner from evaluating the ASCII parse once per reference. With an ASCII
-- equivalent, the listed punctuation never matches: each
-- yields a non-ASCII element alone and in its only contractions (l·, L· and
-- U+FDD1 “).
CREATE FUNCTION ticket_search_plan(needle text, locale text,
    OUT folded text, OUT gaps integer, OUT wide text, OUT pieces text[])
LANGUAGE sql IMMUTABLE PARALLEL SAFE AS $$
    SELECT equivalent.folded, bound.gaps,
        CASE WHEN equivalent.folded IS NULL
            THEN U&'[^ -~\0009\000A\000D\00A0\1680\2000-\200A\202F\205F\3000\2026]'
            WHEN strpos(equivalent.folded, '...') > 0
            THEN U&'[^ -~\0009\000A\000D\00A0\1680\2000-\200A\202F\205F\3000\2013\2014\2018\2019\201C\201D\00D7\2192\00B7\00A7\2212\2713\2022\00B0\2190\2264\2265\2260]'
            ELSE U&'[^ -~\0009\000A\000D\00A0\1680\2000-\200A\202F\205F\3000\2013\2014\2018\2019\201C\201D\00D7\2192\00B7\00A7\2212\2713\2022\00B0\2190\2264\2265\2260\2026]'
        END,
        CASE WHEN bound.gaps >= 2 AND checklist.ticket_search_plain_spaces(needle)
            THEN string_to_array(translate(needle, U&'\00A0\1680\2000\2001\2002\2003\2004\2005\2006\2007\2008\2009\200A\202F\205F\3000', '                '), ' ') END
    FROM (SELECT checklist.ticket_search_ascii(needle, locale) AS folded OFFSET 0) equivalent,
        (SELECT checklist.ticket_search_gaps(needle) AS gaps) bound
$$;

-- A match holding a wide character has at most gaps ASCII spaces, so it lies
-- within gaps parts on either side of that character's part. Parts are split
-- at single ASCII spaces, so the text from the first character of part n-gaps
-- to the last character of part n+gaps is a substring of haystack. Comparing a
-- text costs about the square of its length (every start and end), so compare
-- the cheapest exact cover: each window, each group of overlapping windows
-- merged, or the whole haystack.
CREATE FUNCTION ticket_search_windows(haystack text, pattern text, gaps integer, locale text,
    wide text)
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
            WHERE part COLLATE "C" ~ wide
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
            WHERE part COLLATE "C" ~ wide
              AND checklist.ticket_search_like(part, pattern, locale))
        WHEN (SELECT sum((high - low)::bigint * (high - low)) FROM pieces)
            > length(haystack)::bigint * length(haystack)
        THEN checklist.ticket_search_like(haystack, pattern, locale)
        ELSE EXISTS (SELECT FROM pieces
            WHERE checklist.ticket_search_like(substr(haystack, low, high - low), pattern, locale)) END
$$;

-- When both texts have plain spaces and the needle has k >= 2 of them (pieces
-- holds its k+1 words), a match has exactly k space characters, each one
-- collation element. The needle's pieces between them match a part suffix,
-- k-1 whole parts and a part prefix; a first or last piece equal to empty text
-- matches at the part boundary. Start from the parts equal to the longest inner
-- piece and stop at the first piece that fails.
CREATE FUNCTION ticket_search_sequence(haystack text, pieces text[], locale text)
RETURNS boolean LANGUAGE sql IMMUTABLE PARALLEL SAFE AS $$
    WITH words AS MATERIALIZED (
        SELECT string_to_array(translate(haystack, U&'\00A0\1680\2000\2001\2002\2003\2004\2005\2006\2007\2008\2009\200A\202F\205F\3000', '                '), ' ') AS part
    ), needle AS MATERIALIZED (
        SELECT idx - 1 AS idx, piece, cardinality(pieces) - 1 AS last,
            checklist.ticket_search_order(piece, '', locale) = 0 AS blank,
            replace(replace(replace(piece, '\', '\\'), '%', '\%'), '_', '\_') AS literal
        FROM unnest(pieces) WITH ORDINALITY AS needle(piece, idx)
    ), anchor AS MATERIALIZED (
        SELECT piece, idx FROM needle WHERE idx BETWEEN 1 AND last - 1
        ORDER BY length(piece) DESC, idx LIMIT 1
    ), starts AS MATERIALIZED (
        SELECT DISTINCT word.ord - anchor.idx AS first
        FROM words CROSS JOIN anchor CROSS JOIN unnest(words.part) WITH ORDINALITY AS word(part, ord)
        WHERE checklist.ticket_search_order(word.part, anchor.piece, locale) = 0
    )
    SELECT EXISTS (
        SELECT FROM starts CROSS JOIN words
        WHERE starts.first >= 1 AND starts.first + cardinality(pieces) - 1 <= cardinality(words.part)
          AND NOT EXISTS (SELECT FROM needle WHERE (CASE needle.idx
            WHEN 0 THEN needle.blank OR checklist.ticket_search_like(
                words.part[starts.first], '%' || needle.literal, locale)
            WHEN needle.last THEN needle.blank OR checklist.ticket_search_like(
                words.part[starts.first + needle.idx], needle.literal || '%', locale)
            ELSE checklist.ticket_search_order(
                words.part[starts.first + needle.idx], needle.piece, locale) = 0 END) IS NOT TRUE))
$$;

-- A match holding a wide character has at most gaps ASCII spaces, so it lies
-- within gaps parts (split at single ASCII spaces) on either side of the part
-- holding that character. One regular expression split and match list give the
-- wide parts and the text between them. Wide parts at most 2*gaps parts apart
-- chain into one island: the last gaps parts before the first, the parts and
-- gaps between, and the first gaps parts after the last. Islands are disjoint
-- substrings of haystack and each holds the whole window of its wide parts.
-- A short island (at most 128 characters) costs little with one LIKE. Check a
-- longer one with ticket_search_sequence (a phrase with plain spaces), with
-- ticket_search_windows when the island costs more than its windows cut at the
-- neighbouring wide parts (a lower bound of the true windows), or else with one
-- LIKE. With no gaps a match lies in one wide part: check those parts alone.
CREATE FUNCTION ticket_search_near(haystack text, pattern text, gaps integer, locale text,
    wide text, pieces text[])
RETURNS boolean LANGUAGE sql IMMUTABLE PARALLEL SAFE AS $$
    WITH split AS MATERIALIZED (
        SELECT regexp_split_to_array(haystack, '[^ ]*' || wide || '[^ ]*') AS gaps_between,
            ARRAY(SELECT found[1] FROM regexp_matches(haystack, '[^ ]*' || wide || '[^ ]*', 'g') AS found)
                AS wide_parts
        WHERE gaps > 0
    ), units AS MATERIALIZED (
        SELECT n, lead_out, length(lead_in || part || lead_out) AS span,
            count(*) FILTER (WHERE n = 1 OR far) OVER (ORDER BY n) AS island,
            CASE WHEN n = 1 OR far THEN lead_in ELSE before END || part AS text
        FROM split CROSS JOIN LATERAL unnest(split.wide_parts,
            split.gaps_between[:cardinality(split.wide_parts)], split.gaps_between[2:])
            WITH ORDINALITY AS unit(part, before, after, n)
        -- OFFSET 0 keeps each array computed once rather than once per use.
        CROSS JOIN LATERAL (SELECT string_to_array(before, ' ') AS b, string_to_array(after, ' ') AS a
            OFFSET 0) words
        CROSS JOIN LATERAL (SELECT cardinality(words.b) - 2 > 2 * gaps AS far,
            array_to_string(words.b[greatest(1, cardinality(words.b) - gaps):], ' ') AS lead_in,
            array_to_string(words.a[:gaps + 1], ' ') AS lead_out OFFSET 0) edges
    ), islands AS MATERIALIZED (
        SELECT string_agg(text, '' ORDER BY n) || (array_agg(lead_out ORDER BY n DESC))[1] AS text,
            sum(span::bigint * span) AS spans
        FROM units GROUP BY island
    )
    SELECT CASE WHEN gaps = 0 THEN EXISTS (
            SELECT FROM regexp_matches(haystack, '[^ ]*' || wide || '[^ ]*', 'g') AS part
            WHERE checklist.ticket_search_like(part[1], pattern, locale))
        ELSE EXISTS (SELECT FROM islands WHERE CASE
            WHEN length(text) <= 128 THEN checklist.ticket_search_like(text, pattern, locale)
            WHEN pieces IS NOT NULL AND checklist.ticket_search_plain_spaces(text)
            THEN checklist.ticket_search_sequence(text, pieces, locale)
            WHEN length(text)::bigint * length(text) > spans
            THEN checklist.ticket_search_windows(text, pattern, gaps, locale, wide)
            ELSE checklist.ticket_search_like(text, pattern, locale) END) END
$$;

-- Exactly ticket_contains(haystack, needle_pattern, locale) for the needle
-- whose ticket_search_plan is (folded_needle, gaps, wide, pieces). A match made
-- only of ASCII characters and single spaces is a literal folded substring of a
-- nonempty haystack; any other match contains a wide character.
CREATE FUNCTION ticket_matches(haystack text, folded_needle text, needle_pattern text,
    gaps integer, locale text, wide text, pieces text[])
RETURNS boolean LANGUAGE sql IMMUTABLE PARALLEL SAFE AS $$
    SELECT (folded_needle IS NOT NULL AND haystack <> ''
            AND strpos(checklist.ticket_search_fold(haystack, locale), folded_needle) > 0)
        OR (haystack COLLATE "C" ~ wide
            AND checklist.ticket_search_near(haystack, needle_pattern, gaps, locale, wide, pieces))
$$;
