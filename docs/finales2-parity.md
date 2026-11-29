# Parity with FINALES2

finales-rs serves the routes of FINALES2 at the same paths, with the same
request and response bodies, status names and, where a tenant might match on
them, the same error messages. The reference tenant, F2Opt-style polling
clients and `curl` sessions written for FINALES2 work against it. The
command line has the same groups, commands and options.

Reference: FINALES2 commit a100bb6 (2024-05-08) and FINALES2_schemas of the
same date.

## What is the same

| Area | Notes |
|---|---|
| Sign-in | `POST /user_management/authenticate` with the OAuth2 password form; bearer JWT (HS256), valid 24 hours |
| Requests | `POST /requests/`, `GET /requests/{id}`, `/pending_requests/`, `/all_requests/`, `POST /requests/{id}/update_status/` with the arguments in the query |
| Results | `POST /results/`, `/results/post_unsolicited_result/`, `GET /results/{id}`, `/results_requested/`, `/results_requested/{id}`, `POST /results/{id}/update_status/` |
| Registry | `GET /capabilities/`, `/capabilities/templates/`, `/limitations/`, `/tenants/` |
| Statuses | requests: pending, reserved, resolved, retracted, unsolicited; results: original, deleted, amended; both with a status log |
| Limitations | The schema that limitations must satisfy is derived from the parameter schema as in `limitations_schema_translation`; upstream's test cases are ported |
| Templates | `parse_schema_for_template` is ported, including the Python-style type hints in the output; upstream's test cases are ported |
| Schemas | The thirteen capabilities of FINALES2_schemas are generated from Rust types and are identical to the published JSON files |
| Dump | `GET /database_dump/{key}`, opened by `KEY_DATABASE_DUMP_ENDPOINT_ACCESS` |
| CLI | `db init`, `db add user / capability / tenant`, `db alter-state deactivate-capability / tenant`, `db get tenant-uuid`, `server start --ip --port`, `devtest populate-db` |

Trailing slashes are optional, `currently_available=True` is read as true,
and `GET /docs` answers, because existing clients rely on each of these.

## What differs, on purpose

1. **Result data is checked against the output schema.** FINALES2 validates
   the parameters of a result but not its data. Here the default is
   `strict`: data that does not match is refused with a message that says
   where. `--result-validation warn` stores it and records the violations
   with the result; `off` behaves like FINALES2. Five of the nine example
   results in FINALES2_schemas fail their own schemas (the test suite pins
   which), so a deployment that receives such data needs `warn` or `off`.
2. **Invalid parameters are a 400, not a 500.** FINALES2 lets the
   validation error escape as an internal server error.
3. **A result must belong to its request.** It is refused if its quantity
   or method is not what the request asked for, or if the request was
   retracted. FINALES2 checks neither.
4. **Only a pending request can be reserved.** In FINALES2 a second tenant
   can overwrite a reservation, after which both work on the same request.
5. **"Currently available" matches quantity and method.** FINALES2 compares
   method names only, so a tenant offering `density / molecular_dynamics`
   makes `conductivity / molecular_dynamics` look available.
6. **Deactivating a capability can name the quantity** (`--input-quantity`),
   for methods that exist under several quantities. Without it the command
   behaves as before, and refuses when the name is ambiguous.
7. **Tenants can name members.** A tenant registered with `members` can only
   be acted for by those users and administrators. Without members any
   signed-in user can, as in FINALES2.
8. **Administration needs the group `admin`.** Registering capabilities and
   tenants and managing users through the API is limited to it. FINALES2
   has no such API; its command line does these, and so does this one.
9. **`GET /test` omits the password hash** that FINALES2 returns with the
   user.
10. **Sign-in is rate limited.** After five wrong passwords for an account
    from one address, further attempts from that address are refused for a
    growing interval (HTTP 429); many failures from many addresses hold up
    new clients of that account for a minute.
11. **Ids of requests and results are UUID version 7** (time-ordered).
    Tenants and capabilities keep version 4. All are valid UUIDs.
12. **Timestamps carry `+00:00`** and microseconds; FINALES2 writes naive
    local time.
13. **The store is not SQLite.** It is a journal with snapshots, held by one
    process: the `db` commands refuse to run while the server has the store
    open. Use the web interface or the API for changes at run time.
14. **Passwords are hashed with PBKDF2-HMAC-SHA256** (600,000 iterations),
    not bcrypt. There is no import of a FINALES2 database; users, tenants
    and capabilities are registered afresh.

15. **Requests can carry more than FINALES2 knows.** `priority`, `budget`,
    `needed_by`, `allocation`, `award` and `offers_for` are optional keys of
    a request; a request without them is stored and returned key for key as
    in FINALES2. Where they are set, or the serving tenant has recorded a
    schedule, the answer to `GET /requests/{id}` and the entries of
    `/pending_requests/` carry `terms`, `schedule` and `awarded` *next to*
    `request`, where FINALES2 clients do not look.
16. **Pending requests are listed by priority**, then by age. With all
    requests at the default priority that is FINALES2's order.
17. **Requests that ask for offers are not in `/pending_requests/`** and
    cannot be reserved through `update_status`; they are reserved by
    accepting an offer, and only the tenant whose offer was accepted can
    post the result. A FINALES2 tenant never sees such a request, so it
    cannot stumble over one. See [People and labs](people-and-labs.md).
18. **Tenants have a kind.** Besides tenants that are programs there are
    tenants whose requests people answer in the web interface, with a form
    or with a process of the tenant's own. To other tenants they are
    tenants like any other.
19. **The server listens on `127.0.0.1` unless told otherwise.** FINALES2
    listens on every interface (`--ip 0.0.0.0` is its default). Over plain
    HTTP that shows passwords and tokens to the network, so here it has to
    be asked for, and is answered with a warning.
20. **Tokens can be withdrawn.** A password change, a reset or the
    disabling of an account by an administrator, and
    `POST /api/v1/me/logout` end the tokens issued before. A tenant that
    signs in before every call, as the reference tenant does, notices
    nothing.
21. **Passwords have rules.** At least 8 characters (10 for
    administrators), not the username, not one of the usual first guesses.
    FINALES2 accepts any password.
22. **Requests and results are posted as a registered tenant.** FINALES2
    accepts any `tenant_uuid`. Here it must be a registered, active tenant
    that the user acts for (400 if there is none, 403 if it is not theirs),
    and a request that is with a tenant takes that tenant's result only.
23. **Status changes are for the tenants concerned.** FINALES2 lets any
    user change any status. Here the tenant that asked retracts, a tenant
    that offers what is asked reserves, and a result's status is changed by
    the tenant that posted it. See
    [Who may do what](people-and-labs.md#who-may-do-what).
24. **`/database_dump/{key}` needs an administrator** as well as the key.
25. **Requests are read strictly and within limits.** A request that two
    HTTP implementations could frame differently (`Content-Length` with
    `Transfer-Encoding`, bare line feeds, folded headers, `%2F` in the path)
    is refused with 400; slow requests end with 408, and one address gets
    at most 64 connections. FINALES2 leaves all of this to uvicorn.

## The reference tenant

`finales-tenant` ports `tenants/referenceTenant.py`. It differs in three
ways: it signs in once and renews the token when it is refused, instead of
signing in before every call; it checks a request against the tenant's
limitations before taking it (upstream leaves this as a to-do); and when a
method fails it sets the request back to pending, as upstream does, but
keeps running and leaves that request alone for the rest of the session.
The client speaks plain HTTP only.

On a finales-rs server a method may carry a quote (`Tenant::quote`): the
tenant then makes offers for requests that ask for them and serves what it
is awarded. Against a FINALES2 server that part stays silent.

`clients/python/finales_client.py` is the same loop for Python, on the
standard library alone (so it speaks HTTPS). It does not check limitations,
like upstream.
