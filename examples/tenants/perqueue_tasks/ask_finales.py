"""An example PerQueue task that asks FINALES for something.

This is the other direction: a step of a PerQueue workflow needs a
measurement (or anything else a FINALES tenant offers). The task posts a
request and waits for the result. To PerQueue it is a task like any other,
so the workflow continues with the data when the lab has answered, be that
after seconds or after days.

It reads where FINALES is from the environment:

    FINALES_URL       e.g. http://127.0.0.1:13371
    FINALES_USERNAME  an account that may act for the tenant
    FINALES_PASSWORD
    FINALES_TENANT    the name of the tenant that asks

Give the task the quantity, the methods and the parameters as arguments:

    Task("ask_finales.py", {"quantity": "conductivity", "methods": ["two_electrode"],
                            "parameters": {...}, "priority": "high"}, "1:local:2d")
"""

import os
import pathlib
import sys

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parents[3] / "clients" / "python"))


def main(quantity=None, methods=None, parameters=None, timeout=None, priority=None, **kwargs):
    from finales_client import Client, FinalesError, Tenant

    client = Client(os.environ["FINALES_URL"], os.environ["FINALES_USERNAME"], os.environ["FINALES_PASSWORD"])
    tenant = Tenant(os.environ["FINALES_TENANT"], client)
    if tenant.find_registration() is None:
        return False, {"error": f"the tenant {tenant.name} is not registered"}
    try:
        data = tenant.request_and_wait(quantity, methods, parameters or {}, timeout=timeout, priority=priority)
    except (FinalesError, TimeoutError) as error:
        return False, {"error": str(error)}
    # What the task returns is what the next tasks of the workflow receive.
    return True, {"finales_result": data}
