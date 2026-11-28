# Tutorial 2: Your first tenant in Python

You will register a new capability, write a tenant that serves it, and
ask it for a value. The whole program is
`examples/tutorials/first_tenant.py`; this page goes through it.

## Before you start

The demo must be running (see [Tutorial 1](first-request.md)). You need
Python 3.9 or later and nothing else: the client is one file,
`clients/python/finales_client.py`, without dependencies.

```
python3 examples/tutorials/first_tenant.py http://127.0.0.1:13371 <demo password>
```

## 1. Describe the capability

A capability is a quantity, a method, and two JSON Schemas: one for the
parameters of a request, one for the data of a result. Only an
administrator can register one.

```python
from finales_client import Client, FinalesError, Tenant

admin = Client(url, "admin", password)

capability = {
    "quantity": "viscosity",
    "method": "rolling_ball",
    "json_schema_specifications": {
        "type": "object",
        "properties": {
            "sample": {"type": "string", "description": "The label on the vial."},
            "temperature": {"type": "number", "unit": "kelvin", "minimum": 273.15, "maximum": 373.15},
        },
        "required": ["sample", "temperature"],
    },
    "json_schema_result_output": {
        "type": "object",
        "properties": {
            "viscosity": {"type": "number", "unit": "millipascal second"},
            "temperature": {"type": "number", "unit": "kelvin"},
        },
        "required": ["viscosity"],
    },
}
admin.post("/api/v1/capabilities", capability)
```

The server checks every request against the first schema and every result
against the second.

## 2. Give the instrument an account and a tenant

```python
admin.post("/api/v1/users", {"username": "viscometer", "password": "a-long-password", "usergroups": ["lab"]})

tenant = Tenant("Viscometer", Client(url, "viscometer", "a-long-password"), wake=True)
```

`wake=True` lets the server tell the tenant when a request arrives. Without
it the tenant asks once a second, as FINALES2 tenants do.

## 3. Write the method

A method is a function from a request to the result data.

```python
def measure(request):
    parameters = request["parameters"]
    kelvin = parameters["temperature"]
    # A real tenant would drive the instrument here.
    return {"viscosity": round(1.0 * 2.0 ** ((298.15 - kelvin) / 20), 3), "temperature": kelvin}

tenant.method("viscosity", "rolling_ball", measure,
              limitations=[{"temperature": [{"min": 283.15, "max": 333.15}]}])
```

The limitations say what this instrument can do within what the
capability allows: here, a narrower temperature range. They are published
with the tenant, and the form generated for it only takes values inside
them (see [People and labs](../people-and-labs.md)).

If `measure` raises an exception, the request goes back to `pending` with
the error as its message.

## 4. Register and run

```python
if not tenant.find_registration():
    tenant.register_with(admin)

tenant.run()
```

`register_with` creates the tenant and makes the instrument's account its
only member, so that nobody else can post results in its name. `run()`
serves requests until `tenant.stop()` is called.

Open **Tenants** in the interface: *Viscometer* is there, with its
capability. Its page lists the forms that follow from its spec.

## 5. Ask it

From another script, or as in the example from another thread:

```python
ada = Client(url, "ada", password)
research = next(t for t in ada.get("/api/v1/tenants") if t["name"] == "Research group")
asker = Tenant("Research group", ada, tenant_uuid=research["uuid"], wake=True)

data = asker.request_and_wait("viscosity", ["rolling_ball"],
                              {"sample": "EL-17", "temperature": 308.15}, timeout=30)
print(data)        # {'viscosity': 0.707, 'temperature': 308.15}
```

The request and its result are under **Requests** in the interface, like
the one you posted by hand.

## What you have seen

* Registering a capability and a tenant over HTTP.
* The tenant loop: wait, reserve, run the method, post the result.
* Asking and waiting for a result from a program.

The same in Rust is in `crates/finales-tenant`; see
[Tenants and bridges](../tenants.md). For requests that must be answered
within milliseconds, add `qos="critical_latency"`; see
[Fast and large data](../transport.md).
