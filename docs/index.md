# finales-rs

A broker for laboratory work, with a process engine on top. Instruments,
simulations and labs with people ask each other for quantities and answer
with results; processes tie requests and tasks for people together.

It is a rewrite of [FINALES2](https://github.com/BIG-MAP/FINALES2) in
Rust. Existing FINALES2 tenants connect unchanged.

New here? Read [Getting started](getting-started.md), then do
[Tutorial 1](tutorials/first-request.md).

```{toctree}
:maxdepth: 1
:caption: Start

getting-started
```

```{toctree}
:maxdepth: 1
:caption: Tutorials

tutorials/first-request
tutorials/first-tenant
tutorials/lab-with-people
tutorials/process
tutorials/large-files
```

```{toctree}
:maxdepth: 1
:caption: Guides

people-and-labs
transport
records-and-replay
nomad-export
clients
tenants
```

```{toctree}
:maxdepth: 1
:caption: Reference

reference/cli
reference/http-api
reference/python-client
finales2-parity
```

```{toctree}
:maxdepth: 1
:caption: Background

architecture
license
```
