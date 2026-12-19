-- CL-712 oracle only: deterministic random JSON documents over a small, hostile
-- vocabulary, so keys equal values, IDs repeat across projects and families,
-- and boundary lengths and Unicode normal forms collide.
CREATE FUNCTION refproto.random_token() RETURNS text LANGUAGE sql VOLATILE AS $$
    SELECT (ARRAY['id', 'project_id', 'details', 'e-1', 'same-id', 't-1', 'proj-a', 'proj-b', 'PA-1',
                  'PB-E1', 'shared-id', 'retired-free', e'é', e'é', '', ' ', '42',
                  '00000000-0000-4000-8000-0000000000aa', 'projects/proj-a/objects/o-1',
                  repeat('k', 512), repeat('k', 513), 'Key "quoted"', 'back\slash'])
           [1 + floor(random() * 23)::int]
$$;

CREATE FUNCTION refproto.random_doc(depth integer) RETURNS jsonb LANGUAGE plpgsql VOLATILE AS $$
DECLARE
    doc jsonb := '{}';
    pick double precision;
    item jsonb;
BEGIN
    FOR i IN 1..floor(random() * 6)::int LOOP
        pick := random();
        item := CASE
            WHEN pick < 0.45 THEN to_jsonb(refproto.random_token())
            WHEN pick < 0.55 THEN to_jsonb(floor(random() * 100))
            WHEN pick < 0.60 THEN 'null'::jsonb
            WHEN pick < 0.75 THEN jsonb_build_array(refproto.random_token(), refproto.random_token(), 1, true)
            WHEN depth > 0 THEN refproto.random_doc(depth - 1)
            ELSE to_jsonb(refproto.random_token() || '-' || i) END;
        doc := doc || jsonb_build_object(refproto.random_token(), item);
    END LOOP;
    RETURN doc;
END
$$;
