# Getting started

finales-rs is a broker for laboratory work. *Tenants* (instruments,
simulations, optimisers, labs with people) ask each other for *quantities*
by posting *requests* and answer with *results*. What can be asked for is
a *capability*: a quantity, a method, and a JSON Schema each for the
request parameters and the result. On top of that sits a process engine:
a BPMN process can request capabilities, give tasks to people, and itself
answer requests.

## Try it

```
cargo run --release -p finales-cli -- demo
```

This serves http://127.0.0.1:13371 with four accounts, 22 capabilities,
simulated tenants, three labs whose requests people answer, and example
processes with work in progress. The accounts and their password are
printed. Nothing is kept unless you pass `--data-dir`.

Sign in as `lena` (lab staff) and open **Tasks**, or as `admin` and open
**Processes**, *Catalyst optimisation campaign*.

## The screens

| Screen | What it is for |
|---|---|
| Overview | What needs attention and what happened recently |
| Tasks | Process tasks, and requests for the tenants you belong to |
| Capture | A photo, voice memo or note from a phone, also offline |
| Processes | Deployed processes, the modeler, running instances |
| Requests | Every request and its result; post a new one |
| Capabilities | What can be asked for, with the schemas |
| Tenants | Who takes part; each tenant's open work, bookings and forms |
| Forms | The form builder; generate a tenant's forms from its spec |
| Admin | Users, branding, exports, server facts |

## Where to read on

| If you want to | Read |
|---|---|
| Learn by doing, step by step | The tutorials, starting with [Tutorial 1](tutorials/first-request.md) |
| Let people in a lab answer requests, with forms or their own process | [People and labs](people-and-labs.md) |
| Move large files, or get answers within milliseconds | [Fast and large data](transport.md) |
| Download a run, replay it, look back in time | [Records and replay](records-and-replay.md) |
| Archive in NOMAD | [Export for NOMAD](nomad-export.md) |
| Install the interface as an app, run the server behind HTTPS | [The interface as an app](clients.md) |
| Write a tenant in Rust or Python, bridge PerQueue or eLabFTW | [Tenants and bridges](tenants.md) |
| Understand how it is built | [How it fits together](architecture.md) |
| Connect existing FINALES2 tenants | [Parity with FINALES2](finales2-parity.md) |

The HTTP API is listed at `/docs` on a running server.

## Running it for real

```
finales db init
finales db add user <name> --usergroup admin
finales db add builtin-capabilities
finales server start --port 13371
```

`db add user` asks for the password: at least 8 characters, 10 for an
administrator, not the username and not one of the usual first guesses.

The server listens on `127.0.0.1`, that is, for this computer only, and
speaks plain HTTP. To serve other computers, put a reverse proxy in
front that holds a certificate and forwards to it. With
[Caddy](https://caddyserver.com) that is:

```
finales.example.org {
    header Strict-Transport-Security "max-age=31536000"
    reverse_proxy 127.0.0.1:13371
}
```

and `finales server start --trusted-proxy`, so that failed sign-ins are
counted per client rather than per proxy.
[The interface as an app](clients.md) has more on this, on what
`--ip 0.0.0.0` without a proxy means, and on running the server as a
container or a service.

The store lives in `--data-dir`, `$FINALES_DATA_DIR` or `./finales-data`.
It holds the password hashes and the key that signs sign-in tokens; keep
it, and backups of it, readable by the server's account only.
`finales --help` lists every command.

## What to know before relying on it

* It uses no third-party crates. The HTTP server, JSON Schema validator,
  password hashing, tokens and store are its own, tested but not audited.
* There is no TLS in the server; use a reverse proxy.
* Every account can read all requests and results. Accounts are for
  colleagues, not for the public; see `SECURITY.md` in the repository.
* It is not Camunda. It reads and writes BPMN 2.0 with Zeebe extension
  elements and form-js forms, with its own engine, modeler and form
  renderer. Unsupported BPMN elements are listed in the README.
* The NOMAD export and the PerQueue and eLabFTW bridges were written
  against documentation and stand-ins, not the live systems.
