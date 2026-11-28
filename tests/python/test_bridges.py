"""The Python client and the two bridge tenants, against a real finales-rs
server and stand-ins for PerQueue and eLabFTW.

    python3 tests/python/test_bridges.py

It starts `finales demo` on a free port. The binary is taken from
$FINALES_BIN, else from target/release or target/debug.
"""

import os
import pathlib
import socket
import subprocess
import sys
import time
import unittest
from datetime import datetime, timedelta

ROOT = pathlib.Path(__file__).resolve().parents[2]
sys.path[:0] = [str(ROOT / "clients" / "python"), str(ROOT / "examples" / "tenants"), str(pathlib.Path(__file__).parent / "stand_ins")]

import elabftw_booking  # noqa: E402
import perqueue  # noqa: E402  (the stand-in)
import perqueue_bridge  # noqa: E402
from elabftw_server import ELabStandIn  # noqa: E402
from finales_client import Client, FinalesError, Quote, Tenant, lead_time  # noqa: E402

PASSWORD = "bridge-test-password"
server = None
URL = None


def setUpModule():
    global server, URL
    built = [ROOT / "target" / profile / name for profile in ("release", "debug") for name in ("finales", "finales.exe")]
    binary = os.environ.get("FINALES_BIN") or next((str(p) for p in built if p.exists()), None)
    if not binary:
        raise unittest.SkipTest("build finales first (cargo build), or set FINALES_BIN")
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        port = probe.getsockname()[1]
    URL = f"http://127.0.0.1:{port}"
    server = subprocess.Popen([binary, "demo", "--port", str(port), "--password", PASSWORD, "--delay-ms", "50"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    admin = Client(URL, "admin", PASSWORD)
    for _ in range(300):
        try:
            # Ready once the demo has registered its last tenant.
            if any(t["name"] == "Electrochemistry lab" for t in admin.get("/tenants/")):
                return
        except FinalesError:
            pass
        time.sleep(0.2)
    raise RuntimeError("the demo server did not come up")


def tearDownModule():
    if server:
        server.terminate()
        server.wait(10)


def account(name):
    """An account for a tenant program, and a client signed in as it."""
    Client(URL, "admin", PASSWORD).post("/api/v1/users", {"username": name, "password": PASSWORD, "usergroups": ["programs"]})
    return Client(URL, name, PASSWORD)


def eventually(check, what, seconds=20):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        value = check()
        if value:
            return value
        time.sleep(0.1)
    raise AssertionError(f"timed out waiting for {what}")


def quiet(*_):
    pass


class ClientAndTenant(unittest.TestCase):
    def test_a_python_tenant_answers_and_another_asks(self):
        admin = Client(URL, "admin", PASSWORD)
        admin.post("/api/v1/capabilities", {
            "quantity": "ph", "method": "glass_electrode",
            "json_schema_specifications": {"type": "object", "properties": {"sample": {"type": "string"}}, "required": ["sample"]},
            "json_schema_result_output": {"type": "object", "properties": {"ph": {"type": "number", "minimum": 0, "maximum": 14}}, "required": ["ph"]},
        })
        meter = Tenant("pH meter", account("ph-meter"), log=quiet)
        meter.method("ph", "glass_electrode", lambda request: {"ph": 7.0 + len(request["parameters"]["sample"]) / 10},
                     quote=lambda request: Quote(price=12, lead_time=lead_time(hours=2), note="next free slot"))
        self.assertEqual(meter.registration()["limitations"], [{"quantity": "ph", "method": "glass_electrode", "limitations": []}])
        meter.register_with(admin)
        asker = Tenant("Research group", Client(URL, "ada", PASSWORD), log=quiet)
        self.assertIsNotNone(asker.find_registration())

        # First come, first served: reserve, run, post.
        first = asker.post_request("ph", ["glass_electrode"], {"sample": "buffer"}, priority="high")
        self.assertEqual(meter.pending()[0]["terms"]["priority"], "high")
        self.assertEqual(meter.run_once(), first)
        self.assertEqual(asker.result_of(first), {"ph": 7.6})
        self.assertIsNone(meter.run_once())

        # By offers: the tenant quotes, is awarded the request, serves it.
        second = asker.post_request("ph", ["glass_electrode"], {"sample": "rain"}, budget=20, award="cheapest")
        self.assertEqual(meter.pending(), [], "a request that asks for offers cannot simply be reserved")
        self.assertEqual(meter.run_once(), second)
        self.assertEqual(asker.result_of(second), {"ph": 7.4})
        request = asker.client.get(f"/api/v1/requests/{second}")
        self.assertEqual((request["awarded"]["price"], request["served_by_name"]), (12.0, "pH meter"))

        # A method that fails gives the request back and is not tried again.
        meter.method("ph", "glass_electrode", lambda request: 1 / 0)
        third = asker.post_request("ph", ["glass_electrode"], {"sample": "acid"})
        self.assertIsNone(meter.run_once())
        info = asker.client.get(f"/api/v1/requests/{third}")
        self.assertEqual(info["status"], "pending")
        self.assertIn("division by zero", info["status_log"][-1]["message"])
        self.assertEqual(meter.pending(), [])

        # Results the capability's schema does not allow are refused.
        with self.assertRaises(FinalesError) as refused:
            meter.post_result({"uuid": third, "quantity": "ph", "method": "glass_electrode", "parameters": {"sample": "acid"}}, {"ph": 15})
        self.assertEqual(refused.exception.status, 400)

    def test_wrong_passwords_and_unreachable_servers_say_so(self):
        with self.assertRaises(FinalesError) as wrong:
            Client(URL, "ada", "not-her-password").get("/tenants/")
        self.assertEqual(wrong.exception.status, 401)
        with self.assertRaises(FinalesError) as away:
            Client("http://127.0.0.1:1", "ada", PASSWORD, timeout=2).get("/tenants/")
        self.assertEqual(away.exception.status, 0)


class PerQueueBridge(unittest.TestCase):
    def setUp(self):
        perqueue.forget()

    def test_requests_become_tasks_and_task_data_becomes_results(self):
        admin = Client(URL, "admin", PASSWORD)
        admin.post("/api/v1/capabilities", perqueue_bridge.capability("formation_energy", "perqueue_workflow"))
        tenant = Tenant("PerQueue", account("perqueue"), log=quiet)
        task = ROOT / "examples" / "tenants" / "perqueue_tasks" / "relax.py"
        bridge = perqueue_bridge.Bridge(tenant, perqueue.PersistentQueue, task, "1:local:10m", "formation_energy", "perqueue_workflow")
        tenant.register_with(admin)
        asker = Tenant("Research group", Client(URL, "ada", PASSWORD), log=quiet)
        asker.find_registration()

        one = asker.post_request("formation_energy", ["perqueue_workflow"], {"composition": "Pt3Ni", "steps": 500})
        two = asker.post_request("formation_energy", ["perqueue_workflow"], {"composition": "PtRu"})
        self.assertEqual(bridge.submit_new(), 2)
        # Both are in the queue, named after their requests, and reserved.
        with perqueue.PersistentQueue() as queue:
            names = sorted(entry.name for entry in queue.get_entries())
        self.assertEqual(names, sorted(f"finales-{uuid}" for uuid in (one, two)))
        waiting = asker.client.get(f"/api/v1/requests/{one}")
        self.assertEqual((waiting["status"], waiting["schedule"]["booking_ref"]), ("reserved", f"finales-{one}"))
        self.assertEqual(waiting["schedule"]["resource"], "PerQueue (1:local:10m)")
        # Nothing has run yet, so there is nothing to collect.
        self.assertEqual(bridge.collect(), 0)
        self.assertIsNone(asker.result_of(one))

        self.assertEqual(perqueue.run_queued(), 2)
        self.assertEqual(bridge.collect(), 2)
        result = asker.result_of(one)
        self.assertEqual((result["composition"], result["converged"]), ("Pt3Ni", True))
        self.assertLess(result["formation_energy_eV_per_atom"], 0)
        self.assertEqual(asker.result_of(two)["composition"], "PtRu")
        # A second look does not post anything twice.
        self.assertEqual(bridge.collect(), 0)

        # A bridge that was restarted finds its tasks again by their names.
        three = asker.post_request("formation_energy", ["perqueue_workflow"], {"composition": "IrO2"})
        self.assertEqual(bridge.submit_new(), 1)
        restarted = perqueue_bridge.Bridge(Tenant("PerQueue", Client(URL, "perqueue", PASSWORD), tenant_uuid=tenant.tenant_uuid, log=quiet),
                                           perqueue.PersistentQueue, task, "1:local:10m", "formation_energy", "perqueue_workflow")
        perqueue.run_queued()
        self.assertEqual(restarted.collect(), 1)
        self.assertEqual(asker.result_of(three)["composition"], "IrO2")

    def test_a_task_that_does_not_succeed_gives_the_request_back(self):
        admin = Client(URL, "admin", PASSWORD)
        known = admin.get("/api/v1/capabilities")
        if not any(c["method"] == "perqueue_failing" for c in known):
            admin.post("/api/v1/capabilities", perqueue_bridge.capability("formation_energy", "perqueue_failing"))
        tenant = Tenant("PerQueue failing", account("perqueue-failing"), log=quiet)
        task = ROOT / "examples" / "tenants" / "perqueue_tasks" / "relax.py"
        bridge = perqueue_bridge.Bridge(tenant, perqueue.PersistentQueue, task, "1:local:10m", "formation_energy", "perqueue_failing")
        tenant.register_with(admin)
        asker = Tenant("Research group", Client(URL, "ada", PASSWORD), log=quiet)
        asker.find_registration()
        # The schema allows an empty composition; the task does not succeed with it.
        request = asker.post_request("formation_energy", ["perqueue_failing"], {"composition": ""})
        bridge.submit_new()
        perqueue.run_queued()
        self.assertEqual(bridge.collect(), 1)
        info = asker.client.get(f"/api/v1/requests/{request}")
        self.assertEqual(info["status"], "pending")
        self.assertIn("did not succeed", info["status_log"][-1]["message"])
        self.assertEqual(bridge.submit_new(), 0, "it is not submitted a second time")

    def test_a_perqueue_task_can_ask_finales(self):
        sys.path.insert(0, str(ROOT / "examples" / "tenants" / "perqueue_tasks"))
        import ask_finales

        os.environ.update(FINALES_URL=URL, FINALES_USERNAME="ada", FINALES_PASSWORD=PASSWORD, FINALES_TENANT="Research group")
        ok, data = ask_finales.main(quantity="booking", methods=["calendar"], parameters={"resource": "XRD 1", "duration_minutes": 30}, timeout=20, priority="high")
        self.assertTrue(ok, data)
        self.assertEqual(data["finales_result"]["resource"], "XRD 1")
        ok, data = ask_finales.main(quantity="booking", methods=["calendar"], parameters={"resource": "XRD 1"}, timeout=5)
        self.assertFalse(ok)
        self.assertIn("duration_minutes", data["error"])


class ELabFTWBooking(unittest.TestCase):
    def test_slots_respect_bookings_and_working_hours(self):
        zone = datetime.now().astimezone().tzinfo
        at = lambda day, hour, minute=0: datetime(2026, 12, day, hour, minute, tzinfo=zone)  # noqa: E731  (December 2026: the 4th is a Friday)
        hour = timedelta(hours=1)
        find = elabftw_booking.first_free
        self.assertEqual(find([], 2 * hour, at(2, 9, 7)), at(2, 9, 15), "on the quarter hour")
        self.assertEqual(find([(at(2, 9), at(2, 11))], 2 * hour, at(2, 9)), at(2, 11), "after what is booked")
        self.assertEqual(find([(at(2, 10), at(2, 11))], hour, at(2, 9)), at(2, 9), "before it, if it fits")
        self.assertEqual(find([(at(2, 10), at(2, 11))], 2 * hour, at(2, 9)), at(2, 11))
        self.assertEqual(find([], 3 * hour, at(2, 16)), at(3, 8), "not past closing time")
        self.assertEqual(find([], hour, at(4, 17, 30)), at(7, 8), "not at the weekend")
        self.assertEqual(find([], hour, at(5, 10), weekends=True), at(5, 10))
        self.assertEqual(find([], hour, at(2, 3), hours=(0, 24)), at(2, 3))
        self.assertEqual(find([], 12 * hour, at(2, 9)), at(3, 8), "longer than a working day: from the opening")
        self.assertEqual(find([(at(2, 21, 15), at(2, 23, 15))], hour, at(2, 21), hours=(0, 24)), at(2, 23, 15), "round the clock: past midnight")
        self.assertEqual(find([], hour, at(2, 17, 30)), at(3, 8), "with opening hours: not past closing")

    def test_booking_requests_are_served_from_the_scheduler(self):
        elab = ELabStandIn()
        self.addCleanup(elab.close)
        admin = Client(URL, "admin", PASSWORD)
        admin.post("/api/v1/capabilities", elabftw_booking.capability("elabftw"))
        tenant = elabftw_booking.booking_tenant(account("elabftw-booking"), elabftw_booking.ELab(elab.url, elab.api_key), method="elabftw", hours=(0, 24), weekends=True)
        tenant.log = quiet
        tenant.register_with(admin)
        asker = Tenant("Research group", Client(URL, "ada", PASSWORD), log=quiet)
        asker.find_registration()

        first = asker.post_request("booking", ["elabftw"], {"resource": "SDC 1", "duration_minutes": 120, "purpose": "Activity scan of LIB-1", "booked_for": "Electrochemistry lab"})
        second = asker.post_request("booking", ["elabftw"], {"resource": "sdc 1", "duration_minutes": 60})
        self.assertEqual(tenant.run_once(), first)
        self.assertEqual(tenant.run_once(), second)
        one, two = asker.result_of(first), asker.result_of(second)
        self.assertEqual((one["resource"], one["calendar"], one["reference"]), ("SDC 1", elab.url.split("//")[1], "elabftw:event:101"))
        start, end = datetime.fromisoformat(one["booked_from"]), datetime.fromisoformat(one["booked_until"])
        self.assertEqual(end - start, timedelta(hours=2))
        self.assertGreater(start, datetime.now().astimezone())
        self.assertEqual(datetime.fromisoformat(two["booked_from"]), end, "the second booking follows the first")
        # The scheduler holds both, under the title that says what for.
        self.assertEqual([event["title"] for event in elab.events], ["Activity scan of LIB-1 / Electrochemistry lab", f"FINALES request {second[-8:]}"])
        self.assertEqual({event["item_title"] for event in elab.events}, {"SDC 1"})

        # What cannot be booked goes back to pending, with the reason.
        third = asker.post_request("booking", ["elabftw"], {"resource": "Glovebox 2", "duration_minutes": 30})
        self.assertIsNone(tenant.run_once())
        info = asker.client.get(f"/api/v1/requests/{third}")
        self.assertEqual(info["status"], "pending")
        self.assertIn("not bookable", info["status_log"][-1]["message"])
        self.assertEqual(len(elab.events), 2)

        # A wrong API key is reported as what it is.
        with self.assertRaises(RuntimeError) as refused:
            elabftw_booking.ELab(elab.url, "wrong").resource("SDC 1")
        self.assertIn("401", str(refused.exception))


if __name__ == "__main__":
    unittest.main(verbosity=2)
