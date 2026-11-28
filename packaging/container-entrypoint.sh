#!/bin/sh
# Entry point of the container image.
#
# On the first start with an empty data directory, and if
# FINALES_ADMIN_PASSWORD is set, it creates the administrator
# (FINALES_ADMIN_USER, default "admin") and registers the capabilities of
# FINALES2_schemas. After that it runs `finales` with the arguments given
# (by default: server start --ip 0.0.0.0 --port 13371).
set -eu

data="${FINALES_DATA_DIR:-/data}"

if [ ! -e "$data/journal.jsonl" ] && [ ! -e "$data/snapshot.json" ]; then
    if [ -n "${FINALES_ADMIN_PASSWORD:-}" ]; then
        finales db init > /dev/null
        finales db add user "${FINALES_ADMIN_USER:-admin}" --password "$FINALES_ADMIN_PASSWORD" --usergroup admin
        finales db add builtin-capabilities
    else
        echo "finales: the data directory is empty and FINALES_ADMIN_PASSWORD is not set." >&2
        echo "finales: starting without accounts. Set it, or run: finales db add user <name> --usergroup admin" >&2
    fi
fi

exec finales "$@"
