"""Tutorial: your first tenant. Run it against `finales demo`:

    python3 examples/tutorials/first_tenant.py http://127.0.0.1:13371 <demo password>
"""
import sys
import threading

sys.path.insert(0, "clients/python")
from finales_client import Client, FinalesError, Tenant

url, password = sys.argv[1], sys.argv[2]
admin = Client(url, "admin", password)

# 1. A capability: what can be asked for, and what comes back.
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
try:
    admin.post("/api/v1/capabilities", capability)
except FinalesError as error:
    print("capability:", error)  # it exists already when you run this twice

# 2. An account for the instrument, and the tenant that uses it.
try:
    admin.post("/api/v1/users", {"username": "viscometer", "password": "a-long-password", "usergroups": ["lab"]})
except FinalesError as error:
    print("account:", error)

tenant = Tenant("Viscometer", Client(url, "viscometer", "a-long-password"), wake=True)


def measure(request):
    """Called for every request. Returns the result data."""
    parameters = request["parameters"]
    kelvin = parameters["temperature"]
    # A real tenant would drive the instrument here.
    return {"viscosity": round(1.0 * 2.0 ** ((298.15 - kelvin) / 20), 3), "temperature": kelvin}


tenant.method("viscosity", "rolling_ball", measure, limitations=[{"temperature": [{"min": 283.15, "max": 333.15}]}])
if not tenant.find_registration():
    tenant.register_with(admin)
print("tenant id:", tenant.tenant_uuid)

# 3. Serve requests. In a real tenant this is the last line: tenant.run()
serving = threading.Thread(target=tenant.run, daemon=True)
serving.start()

# 4. Ask for something, as the research group.
ada = Client(url, "ada", password)
research = next(t for t in ada.get("/api/v1/tenants") if t["name"] == "Research group")
asker = Tenant("Research group", ada, tenant_uuid=research["uuid"], wake=True)
data = asker.request_and_wait("viscosity", ["rolling_ball"], {"sample": "EL-17", "temperature": 308.15}, timeout=30)
print("result:", data)
tenant.stop()
