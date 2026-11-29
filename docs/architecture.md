# How it fits together

## One contract for two kinds of work

FINALES defines work by its data: a *capability* is a quantity and a method
with a JSON Schema for the request parameters and one for the result. A
tenant that offers the method takes a pending request, does the work and
posts a result. The broker validates both ends.

A process engine defines work by its order: this, then that, unless
something else. finales-rs joins the two at three points, and at each of
them the capability schema stays the contract.

**A process asks.** A service task with the job type `finales.request`
names a quantity and the acceptable methods. Its input mappings build the
parameters (one FEEL expression per parameter; the modeler lists them from
the schema). When the token arrives, the engine posts a request on behalf
of the built-in tenant `process-engine`, exactly as a tenant would, and
waits. The request appears in `/pending_requests/`; a result posted for it
resumes the token and lands in a process variable.

**A process answers.** A message start event named
`finales:<quantity>/<method>` makes the process a provider. A pending
request for that capability is reserved and starts an instance with the
parameters in the variable `parameters`. An end event with the job type
`finales.result` posts the result (one FEEL expression per result field),
which is validated against the output schema like any other result. To the
tenant that asked, a process is just another tenant.

**A person takes part.** A user task has a form. The form is one more
schema: the server derives a JSON Schema from it, evaluates its conditions
and validates what was submitted with the same validator that checks
requests and results.

When any of these fails (parameters that do not fit, a result that does
not match, an expression that cannot be evaluated, a request that was
retracted) the token stops as an *incident*. The data can be repaired and
the step retried.

## The parts

```
   browser, installed app (ui/)       tenants: finales-tenant, finales_client.py,
               │  /api/v1             FINALES2 tenants, bridges (PerQueue, eLabFTW)
               │                         │  FINALES2 routes, /api/v1/market
               ▼                         ▼
        ┌──────────────────── finales-server ────────────────────┐
        │ http ── api ──┬── broker   capabilities, tenants,      │
        │    └ extras   │            requests, results         │
        │               ├── market   priority, offers, awards,  │
        │               │            schedules, tenant sheets   │
        │               ├── process  deployment, instances,     │
        │               │     │      tasks, incidents, timers,  │
        │               │     │      routing, replay            │
        │               │     └── finales-bpmn  model + engine  │
        │               ├── forms    form-js documents          │
        │               ├── record   the record of a run        │
        │               ├── nomad    the export for NOMAD       │
        │               ├── blobs    attached files, by hash    │
        │               └── store    journal + snapshot         │
        └───────────────────────────────────────────────────────┘
                 finales-core: json, schema, feel, xml, time, crypto, zip
```

`finales-bpmn` is a pure state machine. `Engine` moves the tokens of an
`Instance` and reaches the outside only through the `Host` trait: create a
request, post a result, record a schedule, create a user task, start a
called process, open an incident. `finales-server::process` implements
`Host` on the store and the broker.

Where a request goes is decided in one place, `process::route_request`.
A pending request is looked at once when it is posted and again whenever
it returns to pending:

1. If it asks for offers, it waits for them (`market`). A process of the
   installation that could serve it makes an offer of its own, at no
   charge. An offer is accepted by a person, at once when the request's
   rule allows, or when the time for offers is over (checked with the
   timers).
2. Otherwise, if a deployed process provides the capability, the request
   is reserved and an instance starts: in the name of the tenant that
   named the process as its workflow, else of the built-in tenant
   `process-engine`.
3. Otherwise it stays pending, for a tenant program to reserve or for the
   members of a human tenant to take.

A replay is an instance with a marker: its `Host` creates no requests and
no tasks, and after every step `replay_advance` answers whatever the
instance waits for from the record of the original.

Engine runs never nest. Whatever follows from a step (a called process to
start, a parent to resume, a request to route to a providing process) is
queued and handled one item after another, inside the same store
transaction as the action that caused it. A request that a process posts
and another process answers therefore runs through in one transaction, or
not at all.

## The store

Attached files are not in the store but next to it, in `blobs/`, each
under the SHA-256 of its content; the store holds their records.

All state is in memory, in typed tables. A transaction collects an undo
log; on commit the changed rows are appended to `journal.jsonl` as one
line and synced, on failure they are undone. When the journal
reaches 20,000 entries it is folded into a snapshot. A lock file keeps a second process out. This
is simple and fast for the sizes FINALES deals with, and it means one
server process owns the data.

## Security

Passwords: PBKDF2-HMAC-SHA256, 600,000 iterations, random salt, constant
time comparison, lock-out after repeated failures. Tokens: JWT (HS256) with
a random secret kept beside the store. The web interface is served with a
content security policy that allows nothing but same-origin scripts and
styles; it contains no inline script or style and renders form texts and
all server data as text, never as markup. Forms and BPMN files are data:
conditions and expressions are FEEL, evaluated by an interpreter with a
work budget, with no access to anything but the variables.

There is no TLS. Run it behind a reverse proxy.

## Fuzzing

`crates/finales-fuzz` feeds random and mutated inputs to everything here
that reads what a user sends: the JSON, XML and BPMN parsers, the regular
expression and FEEL engines, the JSON Schema validator, forms, the small
codecs, and the HTTP reader (as raw bytes on a socket). A second mode
starts a demo server and calls its routes as ordinary users with random
paths and bodies. It uses the standard library only.

```
cargo build --release -p finales-fuzz -p finales-cli
./target/release/finales-fuzz run --seconds 60 --seed 1
./target/release/finales-fuzz api --server ./target/release/finales --seconds 120
./target/release/finales-fuzz show feel 1 64819     # print one input again
```

A finding is a panic (also one the server catches), a process that dies
or hangs, one input that takes more than two seconds, a document that
changes when written and read again, or, for the API, an answer with
status 500 or a server that stops answering. Findings are written to
`fuzz-findings/`. Each target runs in a process of its own, because a
stack overflow cannot be caught. CI runs a few seconds of it on every
push; longer runs with other seeds are worth doing after changes to a
parser.

It is not coverage-guided: inputs come from grammars and from mutating a
few seeds, so it finds what those reach. A coverage-guided fuzzer
(cargo-fuzz) would go deeper and needs a nightly toolchain and outside
crates, which this project does not use.

## The web interface

Plain ES modules, hand-written CSS, hand-drawn SVG symbols; no framework,
no web font, no icon set, no build step. Type comes from the operating
system and the colour scheme follows it. The five accent colours carry
state and nothing else: cobalt for what is selected or yours, copper for a
request out with a tenant, violet for a person's turn, green for done,
carmine for an incident. Diagrams are drawn on a sheet with a title block,
as on an engineering drawing.

`ui/js/bpmn/model.js` reads and writes the BPMN files; its writer has no
browser dependencies, and `scripts/make_examples.mjs` uses it to generate
the example processes, so the examples are files the modeler itself would
save.

The interface is also the app. A manifest (generated, so that it carries
the configured name and colour) and a service worker make it installable.
The worker is handed the list of the interface's files by the server and
keeps them, so the app starts without the network; it never keeps data.
Captures made without the network wait in the browser's IndexedDB
(`ui/js/lib/outbox.js`) and are sent when the server answers.
