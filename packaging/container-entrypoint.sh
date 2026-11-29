#!/bin/sh
# Entry point of the container image.
#
# On the first start with an empty data directory it creates the
# administrator (FINALES_ADMIN_USER, default "admin") and registers the
# capabilities of FINALES2_schemas. The administrator's password is taken
# from the first line of the file named by FINALES_ADMIN_PASSWORD_FILE (a
# Docker or Compose secret), else from FINALES_ADMIN_PASSWORD. It needs at
# least 10 characters. After that it runs `finales` with the arguments
# given (by default: server start --ip 0.0.0.0 --port 13371).
#
# The password is handed to `finales` on standard input, never as an
# argument, and both variables are removed before the server starts, so
# that neither the process list nor the server's environment holds it.
set -eu

data="${FINALES_DATA_DIR:-/data}"

# Empty: no snapshot and nothing in the journal yet.
if [ ! -s "$data/journal.jsonl" ] && [ ! -e "$data/snapshot.json" ]; then
    password=""
    if [ -n "${FINALES_ADMIN_PASSWORD_FILE:-}" ]; then
        if [ ! -r "$FINALES_ADMIN_PASSWORD_FILE" ]; then
            echo "finales: cannot read FINALES_ADMIN_PASSWORD_FILE ($FINALES_ADMIN_PASSWORD_FILE)." >&2
            exit 1
        fi
        # The first line; a missing newline at the end is fine.
        IFS= read -r password < "$FINALES_ADMIN_PASSWORD_FILE" || true
    elif [ -n "${FINALES_ADMIN_PASSWORD:-}" ]; then
        password="$FINALES_ADMIN_PASSWORD"
    fi
    if [ -n "$password" ]; then
        # The account comes first: if the password is refused, the store
        # stays empty and the next start tries again.
        if ! printf '%s\n' "$password" | finales db add user "${FINALES_ADMIN_USER:-admin}" --usergroup admin; then
            echo "finales: the administrator was not created; the server is not started." >&2
            exit 1
        fi
        finales db add builtin-capabilities
    else
        echo "finales: the data directory is empty and neither FINALES_ADMIN_PASSWORD_FILE nor FINALES_ADMIN_PASSWORD is set." >&2
        echo "finales: starting without accounts. Set one of them, or run: finales db add user <name> --usergroup admin" >&2
    fi
    unset password
fi

unset FINALES_ADMIN_PASSWORD FINALES_ADMIN_PASSWORD_FILE

exec finales "$@"
