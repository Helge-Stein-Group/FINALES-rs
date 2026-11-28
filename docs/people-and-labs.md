# People and labs

FINALES2 assumes that a tenant is a program. Much of a lab is not: someone
books the microscope, measures, uploads the files. This is how finales-rs
lets such a lab take part without pretending to be a program, and how a
request can set off the lab's own way of working.

Everything below is optional. A request that uses none of it is a FINALES2
request, and a tenant that is a program keeps working as before.

## A tenant that people answer

Register a tenant with `kind: "human"` (Tenants, *Register tenant*, or
*Answering* on an existing one) and give it members. Requests for what
it offers then appear in its members' task lists, next to the tasks of
processes. To whoever does the work the two are alike.

For each capability the tenant offers, *Answering* sets:

* **Instructions**: shown with every request.
* **Result form**: a form from the form builder (the Camunda
  form-js format). Its field keys are the properties of the capability's
  result. What is entered is checked against the form and then against the
  capability's result schema, and posted as the tenant's result. In the
  form, `parameters` holds what was asked for, `request` who asked, with
  which priority and budget, and `tenant` the tenant itself, so a text
  field can say `Look at: {{parameters.items}}`. A file field uploads to
  the request and puts the ids of the files into the result.
  Without a form of its own, the tenant answers with the form its spec
  gives (see below).
* **Process**: see the next section.

A member can *Claim* a request (colleagues see who has it) and *Release*
it.

API: `GET /api/v1/work`, `GET /api/v1/work/{request}`,
`POST /api/v1/work/{request}/take | release | answer`.

## Forms from a tenant's spec

A tenant's spec says what it offers and within which limits: the list of
`{quantity, method, limitations}` it is registered with. Together with the
capabilities' schemas that is enough to make its forms, two for each
capability:

* **to ask for it**: the request parameters, narrowed to what the tenant's
  limitations permit. A range becomes the bounds of a number, a list of
  allowed values a choice, a single allowed value a choice of one that is
  already made.
* **for the result**: what the tenant's people enter to answer.

*Forms*, *Generate from tenant* shows them for a registered tenant, or for a
spec you paste before registering it, and saves the one you pick as an
ordinary form: change it in the form builder, link it from a user task,
or name it as the form a human tenant answers with. A tenant's page
(*Tenants*, click the tenant) lists the forms of that tenant. A human
tenant without a form of its own answers with the generated result form
directly; nothing has to be saved for that.

API: `POST /api/v1/forms/generate` with `{tenant_uuid}` or with the spec
itself, `GET /api/v1/tenants/{uuid}/forms`. Nothing is stored until you
`PUT /api/v1/forms/{id}`.

How a schema becomes a form:

| In the schema | In the form |
|---|---|
| text, number, yes/no, a value from a list | text field, number (with its unit), checkbox, dropdown |
| an object with named properties | a group |
| a list of objects | repeating rows |
| a list of numbers or texts; a tuple such as (value, uncertainty) | a list of values (`valuelist`) |
| a list of ids of attached files | a file field |
| numbers or texts by name (`{"Pt": 0.4, "Ni": 0.6}`) | a row per name |
| anything else: other maps, unions, mixed tuples | a field for JSON that carries its schema (`json`) |

Every capability schema gets a form this way; the last row is what makes
that true, and the dialog says which fields ended up there. `valuelist`
and `json` are not part of form-js, so Camunda's tools show such fields as
unknown.

What to know:

* The capability's schema stays the authority. What a form collects has
  the structure of the schema and is checked against it again when the
  request or the result is posted.
* Limitations that one control cannot express (several ranges, a range
  that depends on which chemical was chosen) make the form wider than the
  limitations: it takes the widest bounds and says in the help text what
  is accepted. The tenant's own check still applies.
* Required fields inside something optional are not marked required,
  because that would make the optional part required.
* A saved form is a copy. When the tenant's limitations or the capability
  change, make it again; that replaces what was changed by hand.
* New requests in the interface are still entered with the editor made
  from the capability's schema alone, not with a tenant's request form.

## A request that starts the lab's own workflow

Name a process as the way a tenant serves a capability
(`workflows: {"composition/edx": "edx-measurement"}`). The process must
start with a *Capability requested* event for exactly that capability.
From then on a request for it

1. is reserved for the tenant,
2. starts an instance of the process, with the variables `parameters`
   (what was asked), `request` (`uuid`, `asked_by`, `priority`, `budget`,
   `needed_by`, `price`) and `tenant`,
3. sends the process's user tasks to the tenant's members (unless a task
   names someone else),
4. and gets the process's *Post result* as the tenant's result.

The process is the lab's business: whoever asked sees a request that is
reserved, with a schedule, and then resolved. To a campaign that spans
several labs each of them is one step.

The example in `examples/` is the one this was built for:

```
catalyst-optimisation      theory > sputtering > EDX > droplet cell > powder > XRD > decision > scale-up
  edx-measurement            (Analytics lab)      book the microscope > record the slot > measure and upload > post
  sdc-measurement            (Electrochemistry lab)  book through the booking tenant > record the slot > scan and upload > post
```

`finales demo` runs the campaign up to the EDX step and leaves the rest to
`lena`.

Without naming a tenant, a process with a *Capability requested* start
serves requests in the name of the built-in tenant `process-engine`, as
before. Deploy the process first and name it as the lab's workflow
afterwards. Whatever the process picked up in between is handed over at
that moment: the requests it is serving become the lab's, and their open
tasks go to the lab's members.

## What was booked, and when to expect the result

Whoever serves a request can record a schedule on it: the resource, the
booked slot, when the result is expected, a booking reference, a note. The
requester sees it on the request and on the process instance that waits for
it, every change is in the request's log, and it can be corrected whenever
it moves.

* By hand: *Booking* on the request.
* From a process: the step **Record schedule** (job type
  `finales.schedule`), with one expression per field. In
  `edx-measurement` it passes on what the person entered in the booking
  form; in `sdc-measurement` what the booking tenant answered.
* From a program: `PUT /api/v1/requests/{id}/schedule`.

Each tenant has a page (*Tenants*, click the tenant): what it has taken
on, the booked slots, the expected times, the agreed prices, what is done.
`GET /api/v1/tenants/{uuid}/sheet`.

## Booking systems

Booking is a capability like any other: `booking / calendar` takes a
resource and a duration and answers with a slot and the booking system's
reference. Whatever holds the calendar is a tenant that offers it:

* `finales demo` has a simulated calendar (*Booking simulator*).
* `examples/tenants/elabftw_booking.py` serves it from the eLabFTW
  scheduler. See [Tenants and bridges](tenants.md).
* Another booking system is one more small tenant of the same shape.

A lab that books by hand needs none of them: its process asks a person and
records what they enter.

## Priority and price

A request can say more than what it wants:

| Field | Meaning |
|---|---|
| `priority` | `low`, `normal`, `high` or `urgent`. Pending requests are listed most urgent first, then oldest first. |
| `needed_by` | When the result is needed. Shown to the tenants. |
| `budget` | The most the requester pays: a number, or `{amount, currency}`. |
| `allocation` | `first` (the default): whoever reserves the request serves it, as in FINALES2. `offers`: tenants make offers and one is accepted. |
| `award` | With offers: `manual` (the requester accepts one), `cheapest` or `earliest`. |
| `offers_for` | With `cheapest` or `earliest`: how long offers are collected (`PT10M`) before the best one so far wins. Without it, the first acceptable offer wins at once. |

### How a tenant chooses

Several requests can wait for the same tenant. Each tenant advertises the
rule by which it takes the next one, so that whoever asks knows what to
expect:

| `prioritisation` | The tenant takes |
|---|---|
| `priority` | the most urgent first, then the oldest (the default) |
| `fifo` | the oldest first, whatever its priority |
| `lifo` | the newest first |
| `price` | the highest budget first |
| `deadline` | the earliest `needed_by` first |
| `random` | any of them |
| `select` | what it chooses itself, by hand or by a rule of its own |

Set it when registering a tenant (`"prioritisation": "price"` in its
spec, or *Prioritisation* in the dialog) and change it under *Answering*.
It is shown on the tenant's page, in the list of tenants and with the
providers of each capability, and it is part of `GET /api/v1/tenants`.

The rule is also applied: `GET /pending_requests/?tenant_uuid=<id>` lists
what that tenant can serve in the order its rule gives, the task list of
a lab's members is in that order, and the tenant libraries for Rust and
Python ask this way. A `critical_latency` request stays in front under
every rule. A tenant that asks without naming itself, as FINALES2
tenants do, gets the list by priority; what it then does with it is up
to its own program, so for such a tenant the rule is a statement, not a
guarantee.

An **offer** is a tenant's price and the time it expects to have the
result, with a note. A tenant has one open offer per request; a new one
replaces it. Offers are sealed: a tenant sees its own, the requester sees
all, and everyone sees which one was accepted and at what price. That
holds wherever offers show up: on the request, on a tenant's page, in the
record of a run and in an export for NOMAD made by anyone but the
requester or an administrator (`finales export nomad` on the command line
exports them all). An offer above the budget stays on the table but cannot win by rule.
When an offer is accepted the request is reserved for that tenant, the
others are declined, the expected time becomes the first entry of the
schedule, and only that tenant can post the result. If the tenant serves
the capability with a process, the process starts then. Setting the
request back to pending undoes the award; the declined offers count again.

In a process, a *Capability request* step sets these under *Priority and
price* (task headers `priority`, `budget`, `currency`, `allocation`,
`award`, `offersFor`, `neededBy`; each a text or a FEEL expression). In the
campaign, the sputtering step collects offers for a few seconds and takes
the cheapest within the budget entered at the start.

For tenant programs: requests that ask for offers are not among
`/pending_requests/` (they cannot simply be reserved). `GET
/api/v1/market?tenant_uuid=` lists those open for offers and those awarded
to the tenant. The Rust tenant library (`Tenant::quote`) and the Python
client (`quote=`) do this in their loops.

API: `POST /api/v1/requests/{id}/offers`, `GET .../offers`,
`DELETE /api/v1/offers/{id}`, `POST /api/v1/requests/{id}/award`.

What this is not: a market with rounds, counter-offers or billing. The
agreed price is recorded on the request and exported with it; nothing is
charged.
