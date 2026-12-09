"""Generate definition hashes from a disposable database with reviewed migrations."""

from pathlib import Path
import subprocess

from derived import VIEW_READS
from evidence import canonical, decode, require
from schema_audit import CATALOG_SQL, catalog_definitions


def generate(image):
    migrations = Path(__file__).resolve().parents[3] / "checklist-store-core/migrations"
    sql = "\n".join(f"BEGIN;\n{path.read_text()}\nCOMMIT;" for path in sorted(migrations.glob("*.sql")))
    sql += "\nCREATE TABLE checklist.events_2030_01 PARTITION OF checklist.events " \
           "FOR VALUES FROM ('2030-01-01 00:00:00+00') TO ('2030-02-01 00:00:00+00');"
    inside = """
        initdb -D /tmp/schema -E UTF8 --no-locale --auth=trust >/dev/null
        pg_ctl -D /tmp/schema -l /tmp/schema/log -o "-h '' -k /tmp" -w start >/dev/null
        psql -h /tmp -XqAt -v ON_ERROR_STOP=1
    """
    probes = "\n".join(f"SELECT count(*) FROM ({query}) expected;" for query in VIEW_READS.values())
    result = subprocess.run(
        ["docker", "run", "--rm", "--label", "org.checklist.test=1", "--pull=never", "--network", "none", "--user", "postgres",
         "--entrypoint", "sh", "-i", image, "-eu", "-c", inside],
        input=sql + "\nSET search_path=pg_catalog;\n" + probes + "\n" + CATALOG_SQL + ";\n",
        stdout=subprocess.PIPE, text=True, check=True, timeout=100,
    )
    definitions = catalog_definitions(decode(line) for line in result.stdout.splitlines() if line.startswith("["))
    require(definitions, "reference database did not return definitions")
    entries = ("  " + canonical(name).decode() + ": " + canonical(value).decode()
               for name, value in sorted(definitions.items()))
    return "{\n" + ",\n".join(entries) + "\n}"


if __name__ == "__main__":
    import sys

    print(generate(sys.argv[1]))
