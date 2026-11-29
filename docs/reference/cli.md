# Command line

One binary, `finales`, holds the server, the interface and the command
line. This is what `finales --help` prints.

```text
finales: the FINALES broker with a BPMN process engine

Usage: finales [--data-dir <dir>] <command>

Database (stop the server first; it holds the store while it runs)
  db init
  db add user <username> [--password <password>] [--usergroup <group>]...
      Without --password the password is asked for (or read from standard
      input when that is not a terminal). A password on the command line
      is visible to other local users. At least 8 characters, 10 for the
      group "admin"; not the username, not a common password.
  db add capability --input-filepath <file.json>
  db add tenant --input-filepath <file.json>
  db add builtin-capabilities
  db alter-state deactivate-capability --input-method-name <method>
                                       [--input-quantity <quantity>] [--yes]
  db alter-state tenant --input-uuid <uuid> --input-boolean <true|false>
  db get tenant-uuid [--input-name <name>]

Server
  server start [--ip 127.0.0.1] [--port 13371]
               [--result-validation strict|warn|off] [--ui-dir <dir>]
               [--no-fsync] [--access-log] [--token-minutes 1440]
               [--trusted-proxy] [--max-file-gib 16] [--user-quota-gib 50]
               [--max-connections 512] [--max-connections-per-address 64]
      --ip: the address to listen on; by default this computer only.
          The server speaks plain HTTP: to serve other computers, put a
          reverse proxy with TLS in front (docs/clients.md) rather than
          listening on 0.0.0.0.
      --max-file-gib: the largest file an upload in parts may grow to.
      --user-quota-gib: how much one user's files may take together
          (0: no limit; administrators are exempt).
      --max-connections-per-address: connections one other computer may
          hold at a time. Not counted for this computer itself.
      --token-minutes: how long a sign-in lasts.
      --trusted-proxy: a reverse proxy in front sets X-Forwarded-For;
          connections and failed sign-ins are then counted per address
          it reports. Only with a proxy that overwrites that header.

Archiving (stop the server first)
  export nomad --out <file.zip> [--instance <key>]... [--request <uuid>]...
               [--all] [--no-units]
      An upload for NOMAD (FAIRmat): schema, entries, workflows, raw files.
  export record --instance <key> [--out <file.json>]
      The complete record of one run: setup and log, enough to replay it.

Trying it out
  demo [--ip 127.0.0.1] [--port 13371] [--password <password>] [--delay-ms 1500]
       [--token-minutes 1440] [--trusted-proxy]
      A server with example processes, forms, people and simulated lab
      tenants. Keeps everything in memory unless --data-dir is given.
      All demo accounts share one password (made up and printed unless
      given; at least 10 characters): not for other computers to reach.
  tenant simulate --url <http://host:port> --username <administrator>
                  [--password <password>] [--with-courier] [--delay-ms 1500]
      Simulated lab tenants for a running finales-rs server. Without
      --password the password is asked for.
  devtest populate-db

The store lives in --data-dir, else in $FINALES_DATA_DIR, else in
./finales-data. Users in the group "admin" are administrators.
KEY_DATABASE_DUMP_ENDPOINT_ACCESS opens the database dump endpoint.
```

The store lives in `--data-dir`, `$FINALES_DATA_DIR` or `./finales-data`.
Commands under *Database* and *Archiving* open the store themselves, so
stop the server first.
