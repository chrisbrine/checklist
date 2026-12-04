"""Audit definitions from the destination catalogs before reading derived data."""

from datetime import date
from pathlib import Path
import re

from evidence import canonical, decode, exact, require, sha


CATALOG_SQL = """
SELECT jsonb_build_array('view', c.relname,
    jsonb_build_array(c.relkind, c.reloptions, pg_catalog.pg_get_viewdef(c.oid, false),
      (SELECT jsonb_agg(jsonb_build_array(attname,pg_catalog.format_type(atttypid,atttypmod),
                                        CASE WHEN attcollation<>0 THEN attcollation::regcollation::text END)
                        ORDER BY attnum)
       FROM pg_catalog.pg_attribute WHERE attrelid=c.oid AND attnum>0 AND NOT attisdropped)))
FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid=c.relnamespace
WHERE n.nspname='checklist' AND c.relkind IN ('v','m')
UNION ALL
SELECT jsonb_build_array('routine', p.proname || '(' || pg_catalog.pg_get_function_identity_arguments(p.oid) || ')',
    CASE WHEN p.prokind='a' THEN jsonb_build_array(p.prokind, a.aggkind, a.aggnumdirectargs,
        a.aggtransfn::regprocedure::text, a.aggfinalfn::regprocedure::text, a.aggcombinefn::regprocedure::text,
        a.aggserialfn::regprocedure::text, a.aggdeserialfn::regprocedure::text, a.aggmtransfn::regprocedure::text,
        a.aggminvtransfn::regprocedure::text, a.aggmfinalfn::regprocedure::text,
        a.aggfinalextra, a.aggmfinalextra, a.aggfinalmodify, a.aggmfinalmodify,
        a.aggsortop::regoperator::text, a.aggtranstype::regtype::text, a.aggtransspace,
        a.aggmtranstype::regtype::text, a.aggmtransspace, a.agginitval, a.aggminitval, p.proparallel)
    ELSE jsonb_build_array(p.prokind, pg_catalog.pg_get_functiondef(p.oid)) END)
FROM pg_catalog.pg_proc p JOIN pg_catalog.pg_namespace n ON n.oid=p.pronamespace
LEFT JOIN pg_catalog.pg_aggregate a ON a.aggfnoid=p.oid
WHERE n.nspname='checklist'
UNION ALL
SELECT jsonb_build_array('table', c.relname,
    jsonb_build_object('kind',c.relkind,'persistence',c.relpersistence,'options',c.reloptions,
      'rls',c.relrowsecurity,'force_rls',c.relforcerowsecurity,'replica_identity',c.relreplident,
      'access_method',(SELECT amname FROM pg_am WHERE oid=c.relam),
      'partition',(SELECT inhparent::regclass::text FROM pg_inherits WHERE inhrelid=c.oid LIMIT 1),
      'bound',pg_get_expr(c.relpartbound,c.oid),'key',CASE WHEN c.relkind='p' THEN pg_get_partkeydef(c.oid) END,
      'columns',(SELECT jsonb_agg(jsonb_build_array(attname,format_type(atttypid,atttypmod),
                    CASE WHEN attcollation<>0 THEN attcollation::regcollation::text END,
                    attnotnull,attgenerated,attidentity) ORDER BY attnum)
                 FROM pg_attribute WHERE attrelid=c.oid AND attnum>0 AND NOT attisdropped)))
FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace
WHERE n.nspname='checklist' AND c.relkind IN ('r','p')
UNION ALL
SELECT jsonb_build_array('trigger', c.relname || '.' || stable.name,
    jsonb_build_array(replace(pg_get_triggerdef(t.oid,false),quote_ident(t.tgname),quote_ident(stable.name)),
        t.tgenabled,t.tgisinternal,t.tgparentid<>0))
FROM pg_trigger t JOIN pg_class c ON c.oid=t.tgrelid JOIN pg_namespace n ON n.oid=c.relnamespace
LEFT JOIN pg_constraint k ON k.oid=t.tgconstraint
CROSS JOIN LATERAL (SELECT CASE WHEN t.tgisinternal AND t.tgname ~ '^RI_ConstraintTrigger_[ac]_[0-9]+$'
    THEN k.conrelid::regclass::text || '.' || k.conname || '.' || t.tgfoid::regproc::text
    ELSE t.tgname::text END AS name) stable
WHERE n.nspname='checklist'
UNION ALL
SELECT jsonb_build_array('constraint', COALESCE(c.relname,t.typname) || '.' || k.conname,
    jsonb_build_array(k.contype,pg_get_constraintdef(k.oid,false),
        k.condeferrable,k.condeferred,k.convalidated,k.connoinherit,k.conparentid<>0,
        COALESCE(to_jsonb(k)->'conenforced','true'::jsonb)))
FROM pg_constraint k JOIN pg_namespace n ON n.oid=k.connamespace
LEFT JOIN pg_class c ON c.oid=k.conrelid LEFT JOIN pg_type t ON t.oid=k.contypid
WHERE n.nspname='checklist' AND k.contype<>'n'
UNION ALL
SELECT jsonb_build_array('index', owner.relname || '.' || c.relname,
    jsonb_build_array(pg_get_indexdef(c.oid,0,false),c.reloptions,
        x.indisvalid,x.indisready,x.indislive,x.indisreplident,x.indisclustered,
        (SELECT inhparent::regclass::text FROM pg_inherits WHERE inhrelid=c.oid)))
FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace
JOIN pg_index x ON x.indexrelid=c.oid JOIN pg_class owner ON owner.oid=x.indrelid
WHERE n.nspname='checklist'
UNION ALL
SELECT jsonb_build_array('sequence', c.relname,
    jsonb_build_array(s.seqtypid::regtype::text,s.seqstart,s.seqincrement,s.seqmax,s.seqmin,s.seqcache,s.seqcycle,
       (SELECT jsonb_agg(jsonb_build_array(d.refobjid::regclass::text,a.attname,d.deptype)
                        ORDER BY d.refobjid::regclass::text,a.attname)
        FROM pg_depend d JOIN pg_attribute a ON a.attrelid=d.refobjid AND a.attnum=d.refobjsubid
        WHERE d.classid='pg_class'::regclass AND d.refclassid='pg_class'::regclass AND d.objid=c.oid)))
FROM pg_sequence s JOIN pg_class c ON c.oid=s.seqrelid JOIN pg_namespace n ON n.oid=c.relnamespace
WHERE n.nspname='checklist'
UNION ALL
SELECT jsonb_build_array('default', c.relname || '.' || a.attname, pg_get_expr(d.adbin,d.adrelid))
FROM pg_attrdef d JOIN pg_attribute a ON a.attrelid=d.adrelid AND a.attnum=d.adnum
JOIN pg_class c ON c.oid=d.adrelid JOIN pg_namespace n ON n.oid=c.relnamespace
WHERE n.nspname='checklist'
UNION ALL
SELECT jsonb_build_array('policy', c.relname || '.' || p.polname,
    jsonb_build_array(p.polcmd,p.polpermissive,
       (SELECT jsonb_agg(CASE WHEN id.oid=0 THEN 'PUBLIC' ELSE r.rolname::text END ORDER BY r.rolname)
        FROM unnest(p.polroles) id(oid) LEFT JOIN pg_roles r ON r.oid=id.oid),
       pg_get_expr(p.polqual,c.oid),pg_get_expr(p.polwithcheck,c.oid)))
FROM pg_policy p JOIN pg_class c ON c.oid=p.polrelid JOIN pg_namespace n ON n.oid=c.relnamespace
WHERE n.nspname='checklist'
UNION ALL
SELECT jsonb_build_array('domain', t.typname,
    jsonb_build_array(format_type(t.typbasetype,t.typtypmod),t.typnotnull,t.typdefault,
                      CASE WHEN t.typcollation<>0 THEN t.typcollation::regcollation::text END))
FROM pg_type t JOIN pg_namespace n ON n.oid=t.typnamespace
WHERE n.nspname='checklist' AND t.typtype='d'
UNION ALL
SELECT jsonb_build_array('collation', c.collname,
    jsonb_build_array(c.collprovider,c.collisdeterministic,c.collencoding,c.collcollate,c.collctype,
       COALESCE(to_jsonb(c)->>'colllocale',to_jsonb(c)->>'colliculocale'),c.collicurules))
FROM pg_collation c JOIN pg_namespace n ON n.oid=c.collnamespace WHERE n.nspname='checklist'
UNION ALL
SELECT jsonb_build_array('rule', c.relname || '.' || r.rulename,
    jsonb_build_array(pg_get_ruledef(r.oid,false),r.ev_enabled))
FROM pg_rewrite r JOIN pg_class c ON c.oid=r.ev_class JOIN pg_namespace n ON n.oid=c.relnamespace
WHERE n.nspname='checklist'
UNION ALL
SELECT jsonb_build_array('unsupported', x.catalog, pg_describe_object(x.catalog,x.object,0))
FROM (
    SELECT 'pg_class'::regclass AS catalog,c.oid AS object FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace
        WHERE n.nspname='checklist' AND c.relkind NOT IN ('r','p','v','m','i','I','S')
    UNION ALL SELECT 'pg_type'::regclass,t.oid FROM pg_type t JOIN pg_namespace n ON n.oid=t.typnamespace
        WHERE n.nspname='checklist' AND t.typisdefined AND t.typtype<>'d' AND t.typrelid=0
          AND NOT EXISTS (SELECT FROM pg_type e WHERE e.oid=t.typelem AND e.typarray=t.oid)
    UNION ALL SELECT 'pg_operator'::regclass,o.oid FROM pg_operator o JOIN pg_namespace n ON n.oid=o.oprnamespace WHERE n.nspname='checklist'
    UNION ALL SELECT 'pg_opclass'::regclass,o.oid FROM pg_opclass o JOIN pg_namespace n ON n.oid=o.opcnamespace WHERE n.nspname='checklist'
    UNION ALL SELECT 'pg_opfamily'::regclass,o.oid FROM pg_opfamily o JOIN pg_namespace n ON n.oid=o.opfnamespace WHERE n.nspname='checklist'
    UNION ALL SELECT 'pg_conversion'::regclass,o.oid FROM pg_conversion o JOIN pg_namespace n ON n.oid=o.connamespace WHERE n.nspname='checklist'
    UNION ALL SELECT 'pg_ts_config'::regclass,o.oid FROM pg_ts_config o JOIN pg_namespace n ON n.oid=o.cfgnamespace WHERE n.nspname='checklist'
    UNION ALL SELECT 'pg_ts_dict'::regclass,o.oid FROM pg_ts_dict o JOIN pg_namespace n ON n.oid=o.dictnamespace WHERE n.nspname='checklist'
    UNION ALL SELECT 'pg_ts_parser'::regclass,o.oid FROM pg_ts_parser o JOIN pg_namespace n ON n.oid=o.prsnamespace WHERE n.nspname='checklist'
    UNION ALL SELECT 'pg_ts_template'::regclass,o.oid FROM pg_ts_template o JOIN pg_namespace n ON n.oid=o.tmplnamespace WHERE n.nspname='checklist'
    UNION ALL SELECT 'pg_extension'::regclass,o.oid FROM pg_extension o JOIN pg_namespace n ON n.oid=o.extnamespace WHERE n.nspname='checklist'
    UNION ALL SELECT 'pg_statistic_ext'::regclass,o.oid FROM pg_statistic_ext o JOIN pg_namespace n ON n.oid=o.stxnamespace WHERE n.nspname='checklist'
    UNION ALL SELECT 'pg_cast'::regclass,c.oid FROM pg_cast c JOIN pg_type t ON t.oid IN (c.castsource,c.casttarget)
        JOIN pg_namespace n ON n.oid=t.typnamespace WHERE n.nspname='checklist'
    UNION ALL SELECT 'pg_class'::regclass,i.inhrelid FROM pg_inherits i
        JOIN pg_class child ON child.oid=i.inhrelid JOIN pg_namespace child_ns ON child_ns.oid=child.relnamespace
        JOIN pg_class parent ON parent.oid=i.inhparent JOIN pg_namespace parent_ns ON parent_ns.oid=parent.relnamespace
        WHERE (child_ns.oid<>parent_ns.oid OR i.inhdetachpending)
          AND 'checklist' IN (child_ns.nspname,parent_ns.nspname)
    UNION ALL SELECT 'pg_event_trigger'::regclass,e.oid FROM pg_event_trigger e
    UNION ALL SELECT 'pg_foreign_server'::regclass,f.oid FROM pg_foreign_server f
) x

"""


SCHEMA_KINDS = frozenset("view routine table trigger constraint index sequence default policy domain collation rule".split())
MONTH_NAME = re.compile(r"^events_([0-9]{4})_([0-9]{2})(?:[.]|$)")
TEMPLATE = "events_2030_01"

ACL_SQL = """
WITH RECURSIVE event_parent AS (
    SELECT p.oid,p.relowner,p.relnamespace FROM pg_class p
    JOIN pg_namespace n ON n.oid=p.relnamespace
    WHERE n.nspname='checklist' AND p.relname='events' AND p.relkind='p'
), event_partitions AS (
    SELECT c.oid,c.relname,c.relowner,c.relacl FROM event_parent p
    JOIN pg_inherits i ON i.inhparent=p.oid
    JOIN pg_class c ON c.oid=i.inhrelid AND c.relnamespace=p.relnamespace
    WHERE c.relname ~ '^events_[0-9]{4}_[0-9]{2}$'
), partition_defaults AS (
    SELECT d.defaclnamespace,d.defaclrole,d.defaclacl
    FROM pg_default_acl d JOIN event_parent p ON d.defaclrole=p.relowner
    WHERE d.defaclobjtype='r' AND d.defaclnamespace IN (0,p.relnamespace)
), partition_template AS (
    SELECT p.relowner, ARRAY(
        SELECT jsonb_build_array(grantor,grantee,privilege_type,bool_or(is_grantable))
        FROM (
            SELECT * FROM aclexplode(coalesce(
                (SELECT defaclacl FROM partition_defaults WHERE defaclnamespace=0),
                acldefault('r',p.relowner)))
            UNION ALL
            SELECT a.* FROM partition_defaults d CROSS JOIN LATERAL aclexplode(d.defaclacl) a
            WHERE d.defaclnamespace=p.relnamespace
        ) effective
        GROUP BY grantor,grantee,privilege_type ORDER BY 1
    ) AS acl
    FROM event_parent p
), grants(kind,name,owner,acl) AS (
SELECT 'database','current',d.datdba,coalesce(d.datacl,acldefault('d',d.datdba))
FROM pg_database d WHERE d.datname=current_database()
UNION ALL
SELECT 'schema',n.nspname,n.nspowner,coalesce(n.nspacl,acldefault('n',n.nspowner))
FROM pg_namespace n WHERE n.nspname='checklist'
UNION ALL
SELECT 'relation',c.relname,c.relowner,coalesce(c.relacl,
       acldefault((CASE WHEN c.relkind='S' THEN 's' ELSE 'r' END)::"char",c.relowner))
FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace
WHERE n.nspname='checklist' AND c.relkind IN ('r','p','v','m','S')
  AND NOT EXISTS (SELECT FROM event_partitions p WHERE p.oid=c.oid)
UNION ALL
SELECT 'event table defaults',CASE WHEN defaclnamespace=0 THEN 'global' ELSE 'checklist' END,
       defaclrole,defaclacl FROM partition_defaults
UNION ALL
SELECT 'column',quote_ident(c.relname)||'.'||quote_ident(a.attname),c.relowner,a.attacl
FROM pg_attribute a JOIN pg_class c ON c.oid=a.attrelid
JOIN pg_namespace n ON n.oid=c.relnamespace
WHERE n.nspname='checklist' AND a.attnum>0 AND NOT a.attisdropped AND cardinality(a.attacl)>0
UNION ALL
SELECT 'routine',p.oid::regprocedure::text,p.proowner,coalesce(p.proacl,acldefault('f',p.proowner))
FROM pg_proc p JOIN pg_namespace n ON n.oid=p.pronamespace
WHERE n.nspname='checklist'
UNION ALL
SELECT 'domain',t.typname,t.typowner,coalesce(t.typacl,acldefault('T',t.typowner))
FROM pg_type t JOIN pg_namespace n ON n.oid=t.typnamespace
WHERE n.nspname='checklist' AND t.typtype='d'
), object_grants AS (
    SELECT kind,a.* FROM grants CROSS JOIN LATERAL aclexplode(acl) a
), role_seeds(oid) AS (
    SELECT owner FROM grants
    UNION SELECT grantee FROM object_grants WHERE grantee<>0
    UNION SELECT grantor FROM object_grants
    UNION SELECT oid FROM pg_roles
        WHERE rolsuper OR rolname IN ('pg_read_all_data','pg_write_all_data','pg_maintain','pg_database_owner')
        OR EXISTS (SELECT FROM object_grants WHERE kind='schema' AND grantee=0)
), reachable(oid) AS (
    SELECT oid FROM role_seeds
    UNION SELECT m.member FROM pg_auth_members m JOIN reachable r ON m.roleid=r.oid
), role_scope(oid) AS (
    SELECT oid FROM reachable
    UNION SELECT m.roleid FROM pg_auth_members m JOIN role_scope r ON m.member=r.oid
), effective AS (
    SELECT r.oid AS member,s.oid AS role,
           pg_has_role(r.oid,s.oid,'USAGE') AS inherits,pg_has_role(r.oid,s.oid,'SET') AS can_set
    FROM reachable r CROSS JOIN role_scope s WHERE r.oid<>s.oid
)
SELECT jsonb_build_array(kind,name,owner::regrole::text,
       ARRAY(SELECT a::text FROM unnest(acl) a ORDER BY a::text COLLATE "C"))
FROM grants
UNION ALL
SELECT jsonb_build_array('role',rolname,rolcanlogin,rolinherit,rolsuper,rolcreaterole,
                         rolcreatedb,rolreplication,rolbypassrls)
FROM pg_roles JOIN role_scope ON role_scope.oid=pg_roles.oid
UNION ALL
SELECT jsonb_build_array('role membership',roleid::regrole::text,member::regrole::text,
                        grantor::regrole::text,admin_option,inherit_option,set_option)
FROM pg_auth_members JOIN role_scope ON role_scope.oid=member
UNION ALL
SELECT jsonb_build_array('effective role',member::regrole::text,role::regrole::text,inherits,can_set)
FROM effective WHERE inherits OR can_set
UNION ALL
SELECT jsonb_build_array('partition drift',c.relname)
FROM event_partitions c CROSS JOIN partition_template p
WHERE c.relowner<>p.relowner OR p.acl<>ARRAY(
    SELECT jsonb_build_array(grantor,grantee,privilege_type,is_grantable)
    FROM aclexplode(coalesce(c.relacl,acldefault('r',c.relowner))) ORDER BY 1
) OR EXISTS (SELECT FROM pg_attribute a WHERE a.attrelid=c.oid
             AND a.attnum>0 AND NOT a.attisdropped AND cardinality(a.attacl)>0)
"""


def acl_digest(db):
    # Pin the creation defaults even when no monthly children exist yet.
    rows = list(db.rows(ACL_SQL))
    drift = sorted(row[1] for row in rows if row[0] == "partition drift")
    require(not drift, "target event partition grants differ: " + ", ".join(drift))
    return sha(canonical(sorted(rows)))


def event_month(name):
    match = MONTH_NAME.match(name)
    if match is None:
        return None
    year, month = map(int, match.groups())
    first = date(year, month, 1)
    after = date(year + (month == 12), month % 12 + 1, 1)
    return match.group(0).rstrip("."), first, after


def replace_month(value, month):
    if isinstance(value, dict):
        return {key: replace_month(item, month) for key, item in value.items()}
    if isinstance(value, list):
        return [replace_month(item, month) for item in value]
    if isinstance(value, str):
        parts = re.split(r"(?<![a-zA-Z0-9_])" + month + r"(?![a-zA-Z0-9])", value)
        return {"event_partition_identifier": parts} if len(parts) > 1 else value
    return value


def month_definition(kind, name, value):
    month, first, after = event_month(name)
    if kind == "table":
        lower = f"'{first} 00:00:00+00'"
        upper = f"'{after} 00:00:00+00'"
        bound = f"FOR VALUES FROM ({lower}) TO ({upper})"
        require(value["bound"] == bound and value["partition"] == "checklist.events",
                "event partition has an invalid parent or UTC bound")
        value = value | {"bound": "one exact UTC calendar month"}
    return replace_month(value, month)


def catalog_definitions(rows):
    definitions = {}
    for kind, name, declaration in rows:
        require(kind in SCHEMA_KINDS, "target catalog object kind requires a rule")
        identity = kind + ":" + name
        require(identity not in definitions, "duplicate schema identity")
        if event_month(name):
            declaration = month_definition(kind, name, declaration)
        definitions[identity] = sha(canonical(declaration))
    return definitions


def split_definitions(values):
    static, months = {}, {}
    for identity, digest in values.items():
        kind, name = identity.split(":", 1)
        month = event_month(name)
        if month:
            prefix = month[0]
            months.setdefault(prefix, {})[kind + ":" + TEMPLATE + name[len(prefix):].replace(prefix, TEMPLATE)] = digest
        else:
            static[identity] = digest
    return static, months


def check_definitions(actual, expected, view_rules):
    views = {name.removeprefix("view:") for name in actual if name.startswith("view:")}
    missing_rules = views.symmetric_difference(view_rules)
    require(not missing_rules, "target view requires a result rule: " + ", ".join(sorted(missing_rules)))
    actual, partitions = split_definitions(actual)
    expected, templates = split_definitions(expected)
    drift = {name for name in actual.keys() | expected.keys() if not exact(actual.get(name), expected.get(name))}
    drift.update(month for month, entries in partitions.items() if not exact(entries, templates.get(TEMPLATE)))
    require(not drift, "target schema definition differs: " + ", ".join(sorted(drift)))


def verify_definitions(db, view_rules, expected_acl=None):
    expected = decode(Path(__file__).with_name("schema_definitions.json").read_bytes())
    actual = catalog_definitions(db.rows(CATALOG_SQL))
    check_definitions(actual, expected, view_rules)
    grants = acl_digest(db)
    require(expected_acl is None or exact(grants, expected_acl), "target schema or relation grants differ")
    return sha(canonical([actual, grants]))
