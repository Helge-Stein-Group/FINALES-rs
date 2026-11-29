# finales-rs

A rewrite of [FINALES2](https://github.com/BIG-MAP/FINALES2) in Rust, with a
BPMN process engine, web forms and a web interface on top, so that research
processes and business processes are modelled and run in one place.

FINALES is the broker of the BIG-MAP materials acceleration platform:
*tenants* (instruments, simulations, optimisers, people) ask each other for
*quantities* by posting *requests*, and answer with *results*. What can be
asked for is a *capability*: a quantity, a method, a JSON Schema for the
request parameters and one for the result data.

finales-rs keeps that contract and makes it the backbone of a process engine:

* A step of a process can **request a capability**. It posts an ordinary
  FINALES request; whichever tenant offers the method answers it.
* A process can **provide a capability**. A request for it starts an
  instance, and what the instance posts at its end is the result.
* A step can be a **task for a person**, with a form. What the form collects
  is checked on the server like any other schema-bound data.

So an approval, a formulation robot and a degradation model can sit in the
same diagram, and a tenant cannot tell whether a result came from an
instrument or from a process with a person in it.

On top of that:

* **Labs with people in them.** A tenant can be served by its members: with
  a form of its own, or with a process of its own that a request starts (its
  internal workflow). The serving tenant says what it booked and when to
  expect the result. `docs/people-and-labs.md`
* **Forms from a tenant's spec.** What a tenant offers, and within which
  limits, is enough to make its forms: one to ask for each capability, one
  for the result. `docs/people-and-labs.md`
* **Fast and large data.** A request can ask for a quality of service:
  `critical_latency` reaches a waiting tenant within milliseconds,
  `large_files` moves the bulk as files that are uploaded in parts and
  read in slices (HDF5 included). `docs/transport.md`
* **Priority and price.** A request can carry a priority and a budget and be
  given to the best offer instead of the first taker.
* **Records, replay, archive.** Every run can be downloaded as one record,
  replayed from it, and exported as an upload for NOMAD (FAIRmat).
  `docs/records-and-replay.md`, `docs/nomad-export.md`
* **Notes, photos, voice memos** on tasks, runs and requests, from a phone if
  need be, also without reception.
* **An app.** The interface installs from the browser on Windows, macOS,
  Linux, Android and iOS, and carries your name, mark and colour.
  `docs/clients.md`
* **Bridges.** A Python client without dependencies, a bridge tenant for
  PerQueue and one that books instrument time in eLabFTW.
  `examples/tenants/README.md`

## A look

A campaign that spans several labs, waiting for a booked microscope slot:

![A running campaign on its diagram, with the booked slot](docs/images/2-campaign-with-booked-slot.png)

| | |
|---|---|
| ![A task of a lab's own process](docs/images/1-lab-workflow-task.png) A lab's own process asks its staff to book the instrument. | ![Answering a request with the lab's form](docs/images/3-answer-with-the-labs-form.png) A request answered by a person, with the lab's form. |
| ![Offers on a request](docs/images/4-offers.png) Labs quote a price and a time; the requester accepts one. | ![The modeler](docs/images/6-modeler-lab-workflow.png) The modeler, with a lab's workflow. |

On a phone, a photo, voice memo or note is captured in one step, also
without reception:

<img src="docs/images/5-capture-on-a-phone.png" alt="Capture on a phone" width="260">

## Try it

```
cargo run --release -p finales-cli -- demo
```

This starts a server on http://127.0.0.1:13371 with four people, the thirteen
capabilities of FINALES2_schemas and nine of its own, eleven simulated
tenants, three labs whose requests people answer, the example forms and
processes, and some work in progress. The accounts and their password are
printed. Everything is kept in memory unless `--data-dir` is given.

Things to look at:

* The instance of *Catalyst optimisation campaign*. Theory ranked
  compositions, two sputter labs made offers and the cheaper one within the
  budget got the job. Now it waits for an EDX map, which the *Analytics lab*
  serves with its own process: sign in as `lena`, book the microscope, see
  the slot appear on the campaign, measure, upload. The droplet-cell step
  after it books its instrument through a calendar tenant.
* `lena`'s task list: process tasks and requests for her labs in one list;
  one request is answered with a form, one asks for an offer first.
* The instance of *Cell degradation workflow*: a FINALES request answered by
  a process that calls six capabilities and a process per cell.
* The modeler, where a capability request is wired against the capability's
  schema.
* *Replay* and *Export for NOMAD* on any instance, *Capture* on a phone.

The simulated tenants answer with numbers from simple closed-form models.
They are plausible in magnitude and trend, and they are not measurements.

## Use it

As a container (Docker or Podman; see `docs/clients.md`):

```
docker run -d -p 127.0.0.1:13371:13371 -v finales-data:/data \
    -e FINALES_ADMIN_PASSWORD=<at least 10 characters> \
    ghcr.io/helge-stein-group/finales-rs:0.2
```

Or with the binary:

```
finales db init
finales db add user <name> --usergroup admin
finales db add builtin-capabilities          # or: db add capability --input-filepath <file>
finales db add tenant --input-filepath <file>
finales server start [--ip 127.0.0.1] [--port 13371]
finales export nomad --all --out upload.zip  # with the server stopped
```

The `db`, `server` and `devtest` commands and their options are those of
FINALES2. The store lives in `--data-dir`, `$FINALES_DATA_DIR` or
`./finales-data`. The server listens on this computer only and speaks plain
HTTP; to serve others, put a reverse proxy in front for TLS
(`docs/clients.md` has examples). `finales --help` lists everything, and
`/docs` on a running server the HTTP API.

Existing FINALES2 tenants connect unchanged: the routes, bodies and answers
are the same (`docs/finales2-parity.md` lists the deliberate differences).
New tenants can be written in Rust against `crates/finales-tenant`, a port of
the reference tenant, or in Python with `clients/python/finales_client.py`.

## Documentation

Tutorials, guides and reference are under `docs/`. They can be read in
three ways:

* in the interface, under **Help** (tutorials and guides, searchable);
* as a Sphinx site:

  ```
  pip install -r docs/requirements.txt
  make -C docs html          # open docs/_build/html/index.html
  ```

* as the Markdown files themselves.

The tutorials' programs are in `examples/tutorials/`.

## What is in here

| Path | What it is |
|---|---|
| `crates/finales-core` | JSON, JSON Schema validation, FEEL, XML, time, hashing and tokens, ZIP |
| `crates/finales-schemas` | The capability schemas of FINALES2_schemas as Rust types that generate the identical JSON Schemas |
| `crates/finales-bpmn` | BPMN 2.0 parsing and a token engine |
| `crates/finales-server` | Broker, offers and schedules, process service, forms, records, NOMAD export, store, HTTP API, embedded web UI |
| `crates/finales-tenant` | Tenant SDK: client, the tenant loop, limitation checks, simulated tenants |
| `crates/finales-cli` | The `finales` command |
| `ui/` | The web interface: plain ES modules and CSS, compiled into the binary |
| `clients/python/` | A FINALES client and tenant loop for Python, standard library only |
| `examples/` | Example processes and forms; `examples/tenants/` the PerQueue and eLabFTW bridges |
| `packaging/` | Service definitions for running the server |
| `docs/` | Tutorials, guides, reference, and the Sphinx configuration |

## Security

What the server protects, and what it leaves to you:

* **Sign-in.** Reading or changing data needs a token (the interface's
  own files, its branding and the health check do not). Passwords are stored as salted PBKDF2 hashes, failed
  sign-ins are throttled, and a password change or *Sign out* withdraws
  the tokens issued before.
* **Not the connection.** The server speaks plain HTTP: passwords, tokens
  and data are readable on the network unless a reverse proxy with TLS is
  in front. That is why it listens on `127.0.0.1` unless told otherwise.
  `docs/clients.md` shows the proxy.
* **Not colleagues from each other.** Every account can read all requests
  and results, as in FINALES2. Give accounts to people and instruments
  you would show that data to.
* **The data directory is the server.** It holds the password hashes and
  the key that signs tokens; so does every backup of it.
* **Hand-written network code.** The HTTP server and the parsers are
  built on the standard library alone (see below) and have had far less
  scrutiny than the usual crates. Do not expose the server to the
  internet directly.

To report a vulnerability, see [SECURITY.md](SECURITY.md).

## What it does not do

Read this before relying on it.

* **No third-party crates.** It was written where packages could not be
  downloaded, so everything is built on the standard library: the HTTP
  server, the JSON Schema validator, the FEEL interpreter, password hashing
  (PBKDF2-HMAC-SHA256), tokens (JWT, HS256), the store. Each is tested, the
  cryptographic primitives against published vectors, but none has had the
  scrutiny of the crates one would normally use (hyper, serde, jsonschema,
  argon2, rusqlite). The store is a journal with snapshots in one process,
  not SQLite.
* **No TLS**, in the server or in the Rust tenant client. Installing the
  interface as an app, recording voice memos in the page and the Android
  wrapper all need HTTPS, so they need the reverse proxy.
* **Built and run on Linux only.** Nothing in the code is tied to it, and a
  workflow builds for Windows and macOS (`.github/workflows`), but those
  builds have not been made or run. On Windows the server's secrets are
  seeded through the standard library rather than read from the system's
  generator; see `docs/clients.md`.
* **The outside systems were not at hand.** The NOMAD export has not been
  uploaded to a NOMAD installation. The PerQueue bridge and the eLabFTW
  booking tenant were written from the documentation of those systems and
  tested against stand-ins for the few calls they make
  (`tests/python/stand_ins`). Expect to adjust details on first contact;
  each document says which.
* **Not Camunda.** The engine reads BPMN with Zeebe extension elements and
  forms in the form-js format, so files can be exchanged with Camunda
  Modeler, but that exchange has not been tested against Camunda's tools,
  and the modeler and form renderer here are written from scratch, not
  bpmn-js and form-js. Supported BPMN: start, end, timer and message events,
  timer boundary events, user, service, send, receive and script tasks, call
  activities, exclusive and parallel gateways, multi-instance. Not
  supported: embedded sub-processes, inclusive and event-based gateways,
  error, signal, escalation and compensation events, DMN. FEEL is a subset
  (no date arithmetic beyond durations on timers, no user-defined
  functions).
* **Offers are a simple sealed bid**, not a market: one round, a price and
  an expected time per tenant, the cheapest or the earliest wins or a person
  chooses. There is no billing; the agreed price is recorded and exported.
* **Result data is validated by default**, which FINALES2 does not do. Five
  of the nine example results published in FINALES2_schemas do not match
  their own schemas and would be refused; start the server with
  `--result-validation warn` or `off` to accept such data.
* **One server process.** There is no clustering and no job workers other
  than tenants.
* The modeler routes lines automatically and has no free waypoints, lanes
  or annotations. Elements it does not know are shown, kept by type, and
  lose their details when the file is saved.

## Checking it

```
cargo test --workspace            # about 160 tests, several over real HTTP
cargo clippy --workspace --all-targets
node scripts/make_examples.mjs    # regenerates examples/ from the modeler's own writer
python3 tests/python/test_bridges.py   # the Python client and the bridges, against a server it starts
# against a fresh `finales demo`; both need Playwright for Python and Chrome:
python3 scripts/ui_smoke.py http://127.0.0.1:13371 <demo password>
python3 scripts/ui_smoke_labs.py http://127.0.0.1:13371 <demo password>
```

The generated schemas are compared with the files published upstream, key
for key; the example processes are deployed and run end to end against the
simulated tenants, including the campaign through both labs, its replay and
its export. The second browser script plays the people's parts, captures on
a phone-sized screen with the network switched off, and asks Chrome whether
anything stands in the way of installing the interface.

## Licence

MIT, Copyright (c) 2026 Prof. Dr.-Ing. Helge Sören Stein; see `LICENSE`. `AUTHORS.md`
names the contributors to the original FINALES 1 and FINALES 2, and `NOTICE.md` says what
is owed to FINALES2 and FINALES2_schemas.
