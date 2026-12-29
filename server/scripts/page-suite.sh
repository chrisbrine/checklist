#!/bin/sh
# Runs /suite against a PostgreSQL of its own, inside the image build (server/Dockerfile, CL-1028). The answers that it reads go to
# /tmp/answers.jsonl.
# A failed test ends the build, so it leaves no answers.
set -eu
# The mounted memory belongs to root, and PostgreSQL never runs as root.
if [ "$(id -u)" = 0 ]; then
    chown postgres /pg
    exec su postgres -s /bin/sh -c "exec sh /page-suite.sh"
fi
initdb -D /pg/data -A trust -U postgres --no-sync > /pg/initdb.log
pg_ctl -D /pg/data -l /pg/postgres.log -w start -o "-c listen_addresses=127.0.0.1 -c unix_socket_directories=/pg -c dynamic_shared_memory_type=mmap \
 -c fsync=off -c synchronous_commit=off -c full_page_writes=off -c shared_buffers=128MB -c max_connections=200" > /dev/null
createdb -h 127.0.0.1 -U postgres checklist_2b
cd /tmp
CHECKLIST_PAGE_ANSWERS=/tmp/answers.jsonl CHECKLIST_TEST_DATABASE_URL='postgresql://postgres@127.0.0.1:5432/checklist_2b?sslmode=disable' \
    timeout 300 /suite --test-threads 4
pg_ctl -D /pg/data -m immediate stop > /dev/null
test -s /tmp/answers.jsonl
