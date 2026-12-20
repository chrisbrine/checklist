from pathlib import Path
import subprocess
import tempfile
import unittest


REMOTE = Path(__file__).with_name("service-gates-remote.sh").read_text()

PG_TOOLS_HARNESS = r'''
set -euo pipefail
work=$1
pg=fixture-pg
has_pg_tools=true
has_s5=false
has_pg_cluster_tools=true
cargo_mounts=()
cargo_env=()
timeout() {
    while [[ $1 != docker ]]; do shift; done
    shift
    [[ $1 == exec && $2 == "$pg" ]] || return 99
    shift 2
    if [[ $1 == sh && $2 == -c && $3 == 'command -v postgres' ]]; then
        printf '/usr/local/bin/postgres\n'
    elif [[ $1 == sh && $2 == -c && $3 == 'command -v "$1"' ]]; then
        printf '/usr/local/bin/%s\n' "$5"
    elif [[ $1 == sh && $2 == -ec ]]; then
        local root="$work/fake-root"
        mkdir -p "$root/lib" "$root/usr/local/bin"
        : > "$root/lib/ld-musl-x86_64.so.1"
        shift 4
        printf '%s\n' "$@" > "$work/extracted-utilities.txt"
        local -a entries=(lib/ld-musl-x86_64.so.1)
        for u; do
            : > "$root/usr/local/bin/$u"
            entries+=("usr/local/bin/$u")
        done
        tar -C "$root" -cf - "${entries[@]}"
    elif [[ $1 == tar && $2 == -C && $3 == / && $4 == -chf && $5 == - ]]; then
        shift 5
        (( $# > 0 )) || return 99
        local root="$work/fake-share"
        mkdir -p "$root/usr/local/share/postgresql" "$root/usr/local/lib/postgresql"
        : > "$root/usr/local/share/postgresql/postgres.bki"
        : > "$root/usr/local/lib/postgresql/utf8_and_ascii.so"
        printf '%s\n' "$@" > "$work/extracted-share-paths.txt"
        tar -C "$root" -cf - "$@"
    else
        return 99
    fi
}
'''


class IncrementalBackupGateTests(unittest.TestCase):
    def test_incremental_backups_registers_db_s3_and_cluster_pg_tools(self):
        config = REMOTE.split("\nconfigure_gates() {", 1)[1].split("\nconfigure_gates", 1)[0]
        script = (
            "configure_gates() {" + config + '\nrole=single\nconfigure_gates "$@"\n'
            'printf "%s %s %s %s %s\\n" "$has_s3" "$has_db" "$has_pg_tools" '
            '"$has_pg_cluster_tools" "$has_edge"\n'
        )
        for gate, expected in (
            ("incremental_backups", "true true true true false\n"),
            ("object_retention", "true true true false false\n"),
        ):
            with self.subTest(gate=gate):
                result = subprocess.run(
                    ["bash", "-ec", script, "--", gate],
                    capture_output=True, text=True, timeout=12,
                )
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(result.stdout, expected)

    def test_cluster_pg_tools_extraction_wraps_postgres_for_pg_ctl(self):
        start = REMOTE.index("\nif $has_pg_tools; then\n")
        end = REMOTE.index("\nif $has_client; then\n", start)
        block = REMOTE[start:end]
        with tempfile.TemporaryDirectory() as folder:
            result = subprocess.run(
                ["bash", "-ec", PG_TOOLS_HARNESS + block + '\nprintf "%s\\n" "${cargo_env[*]}"\n', "--", folder],
                capture_output=True, text=True, timeout=12,
            )
            self.assertEqual(result.returncode, 0, result.stderr)
            pg19 = Path(folder) / "pg19"
            self.assertEqual(
                (Path(folder) / "extracted-utilities.txt").read_text().splitlines(),
                ["pg_dump", "pg_restore", "psql", "pg_basebackup", "pg_ctl", "postgres"],
            )
            self.assertEqual(
                (Path(folder) / "extracted-share-paths.txt").read_text().splitlines(),
                ["usr/local/share/postgresql", "usr/local/lib/postgresql"],
            )
            for tool in ("pg_dump", "pg_restore", "psql", "pg_basebackup", "pg_ctl", "postgres"):
                self.assertTrue((pg19 / "bin" / tool).is_file(), tool)
            self.assertTrue((pg19 / "usr/local/bin/postgres.real").is_file())
            self.assertIn("postgres.real", (pg19 / "usr/local/bin/postgres").read_text())
            self.assertIn("/pg19/usr/local/bin/postgres", (pg19 / "bin/postgres").read_text())
            self.assertTrue((pg19 / "usr/local/share/postgresql/postgres.bki").is_file())
            self.assertTrue((pg19 / "usr/local/lib/postgresql/utf8_and_ascii.so").is_file())
            self.assertIn("CHECKLIST_4B_PG_TOOLS=/pg19/bin", result.stdout)
