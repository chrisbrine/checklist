"""One-shot role separation and the matched migration grant contract."""
import secrets

from provision import BIN, ROOT, UID, run, save

ROLES = ("migration", "api_login", "recovery", "dump", "edge")


def as_role(role):
    uid = UID[role]
    return dict(user=uid, group=uid, extra_groups=[])


def sql(body):
    args = ["psql", "-h", "/state/postgres", "-XqAt", "-d", "postgres",
            "-v", "ON_ERROR_STOP=1"]
    for role in (*ROLES, "api"):
        args.extend(["-v", f"{role}={role}"])
    return run(args, body.encode(), **as_role("postgres")).strip()


def provision_db():
    queries = ["BEGIN", "CREATE ROLE api NOLOGIN"]
    for user in ROLES:
        password = secrets.token_hex(32)
        queries.append(f"CREATE ROLE {user} LOGIN PASSWORD '{password}'")
        if user == "dump":
            service = ("[checklist-backup]\nhost=127.0.0.1\nport=5432\n"
                       f"dbname=postgres\nuser=dump\npassword={password}\nsslmode=disable\n")
            save(ROOT / "recovery/service", service, UID["recovery"])
        else:
            role = "api" if user == "api_login" else user
            url = f"postgresql://{user}:{password}@127.0.0.1:5432/postgres"
            save(ROOT / role / "database", url, UID[role])
    queries.extend(["GRANT api TO api_login", "GRANT CREATE ON DATABASE postgres TO migration",
                    "GRANT CREATE ON SCHEMA public TO migration", "COMMIT"])
    sql(";\n".join(queries) + ";")


def grants():
    sql((BIN / "grants.sql").read_text())
    sql("ALTER ROLE migration NOLOGIN;")
    checks = """SELECT NOT has_schema_privilege('api','checklist','CREATE')
      AND NOT has_table_privilege('edge','checklist.events','INSERT')
      AND NOT has_table_privilege('dump','checklist.events','INSERT')
      AND NOT has_function_privilege('api','checklist.guard_recovery_object_writes()','EXECUTE')
      AND has_function_privilege('recovery','checklist.guard_recovery_object_writes()','EXECUTE')
      AND NOT (SELECT rolcanlogin FROM pg_roles WHERE rolname='migration');"""
    if sql(checks) != b"t":
        raise RuntimeError("unexpected database privileges")
