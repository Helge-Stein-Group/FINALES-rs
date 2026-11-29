"""A FINALES tenant that books instrument time in eLabFTW.

eLabFTW (https://www.elabftw.net) has a scheduler in which bookable
resources (instruments, rooms) are reserved. This tenant serves the
capability `booking / calendar` from it: a request names a resource and a
duration, the tenant finds the next free slot in the scheduler, books it,
and answers with the slot. A process that needs instrument time asks for
it like for anything else; in a lab's internal workflow that is one
"Capability request" step followed by a "Record schedule" step (see
examples/sdc-measurement.bpmn, where a simulated calendar answers).

    export FINALES_PASSWORD=... ELABFTW_API_KEY=3-...
    python3 elabftw_booking.py --url http://127.0.0.1:13371 \
        --username elabftw-booking --elabftw https://eln.example.org

The password and the API key are read from the environment. They can be
given as --password and --api-key instead, where other users of the
machine can see them in the list of processes. eLabFTW has to be reached
over https:// (--insecure-http lifts that, for a test installation).

The resource is the title of a bookable eLabFTW resource, or its id.
Only resources for which booking is switched on are answered for.
Slots are placed within working hours (--hours, --weekends) in the time
zone of the machine this runs on.

It uses three calls of the eLabFTW API v2, as documented for version 5.3:

    GET  /api/v2/items?q=<title>     to find the resource
    GET  /api/v2/events              the booked slots of the team
    POST /api/v2/events/<item id>    {title, start, end}; 201 with a Location header

and sends the API key in the `Authorization` header. It was tested
against a stand-in for these three calls (tests/python), not against an
eLabFTW installation. Things to check on yours: that the key may write,
that the resource is bookable for the key's user, and whether your
version returns events of other teams' resources.

Another booking system is one more file like this one: keep `book()` and
replace the three calls.
"""

import argparse
import json
import os
import pathlib
import sys
import urllib.error
import urllib.parse
import urllib.request
from datetime import datetime, timedelta

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parents[2] / "clients" / "python"))

from finales_client import Client, Tenant  # noqa: E402


class _NoRedirect(urllib.request.HTTPRedirectHandler):
    """The API key must not follow a redirect to another place."""

    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None


MIN_MINUTES, MAX_MINUTES = 15, 1440


def minutes_of(value):
    """The duration of a booking in minutes, whatever the server let through."""
    if isinstance(value, bool) or not isinstance(value, (int, float)) or value != value or value in (float("inf"), float("-inf")) or value != int(value):
        raise RuntimeError("duration_minutes must be a whole number")
    if not MIN_MINUTES <= int(value) <= MAX_MINUTES:
        raise RuntimeError(f"duration_minutes must be between {MIN_MINUTES} and {MAX_MINUTES}")
    return int(value)


class ELab:
    """The few calls of the eLabFTW API v2 that booking needs."""

    def __init__(self, url, api_key, timeout=30.0, insecure_http=False):
        parts = urllib.parse.urlparse(str(url).strip())
        if parts.scheme not in ("https", "http") or not parts.hostname:
            raise RuntimeError("the eLabFTW URL must begin with https://")
        if parts.scheme != "https" and not insecure_http:
            raise RuntimeError("the eLabFTW URL must begin with https://, or the API key travels unencrypted (--insecure-http allows it)")
        if not api_key:
            raise RuntimeError("no eLabFTW API key: set ELABFTW_API_KEY")
        self._opener = urllib.request.build_opener(_NoRedirect)
        self.base = str(url).strip().rstrip("/") + "/api/v2"
        self.host = parts.netloc
        self.api_key = api_key
        self.timeout = timeout

    def call(self, method, path, body=None, query=None):
        url = self.base + path + ("?" + urllib.parse.urlencode(query) if query else "")
        data = None if body is None else json.dumps(body).encode()
        headers = {"Authorization": self.api_key, "Accept": "application/json"}
        if data is not None:
            headers["Content-Type"] = "application/json"
        request = urllib.request.Request(url, data=data, headers=headers, method=method)
        try:
            with self._opener.open(request, timeout=self.timeout) as response:
                payload = response.read()
                return (json.loads(payload) if payload else None), dict(response.headers.items())
        except urllib.error.HTTPError as error:
            with error:
                if 300 <= error.code < 400:
                    raise RuntimeError(f"eLabFTW answered {method} {path} with a redirect, which is not followed") from None
                raise RuntimeError(f"eLabFTW answered {error.code} to {method} {path}: {error.read().decode('utf-8', 'replace')[:300]}") from None
        except (urllib.error.URLError, OSError) as error:
            raise RuntimeError(f"eLabFTW cannot be reached: {getattr(error, 'reason', error)}") from None

    def resource(self, wanted):
        """The bookable item named (or numbered) `wanted`: (id, title)."""
        wanted = str(wanted).strip()
        if wanted.lstrip("#").isdigit():
            number = int(wanted.lstrip("#"))
            try:
                item, _ = self.call("GET", f"/items/{number}")
            except RuntimeError as error:
                if "answered 404" in str(error) or "answered 403" in str(error):
                    item = None
                else:
                    raise
            # Nothing about an item is passed on unless it can be booked.
            if not isinstance(item, dict) or not int(item.get("is_bookable") or 0):
                raise RuntimeError(f"the eLabFTW resource #{number} is not bookable")
            return int(item["id"]), item.get("title", wanted)
        items, _ = self.call("GET", "/items", query={"q": wanted, "limit": 50})
        named = [item for item in items or [] if str(item.get("title", "")).strip().lower() == wanted.lower()]
        bookable = [item for item in named if int(item.get("is_bookable") or 0)]
        if not named:
            raise RuntimeError(f"eLabFTW has no resource titled {wanted!r}")
        if not bookable:
            raise RuntimeError(f"the eLabFTW resource {wanted!r} is not bookable; switch on booking for it")
        return int(bookable[0]["id"]), bookable[0]["title"]

    def booked(self, item_id, title):
        """The booked slots of a resource as (start, end) pairs."""
        events, _ = self.call("GET", "/events")
        slots = []
        for event in events or []:
            # Versions differ in how an event names its resource.
            same = event.get("items_id") == item_id or event.get("item") == item_id or event.get("item_title") == title
            if same and event.get("start") and event.get("end"):
                slots.append((parse(event["start"]), parse(event["end"])))
        return sorted(slots)

    def book(self, item_id, title, start, end):
        """Creates the event and returns its id."""
        _, headers = self.call("POST", f"/events/{item_id}", {"title": title, "start": start.isoformat(), "end": end.isoformat()})
        location = next((value for key, value in headers.items() if key.lower() == "location"), "")
        return location.rstrip("/").rsplit("/", 1)[-1] or "?"


def parse(text):
    """An ISO 8601 time as an aware datetime in the local zone."""
    moment = datetime.fromisoformat(str(text).replace("Z", "+00:00"))
    return moment.astimezone() if moment.tzinfo else moment.replace(tzinfo=datetime.now().astimezone().tzinfo)


def first_free(booked, duration, earliest, hours=(8, 18), weekends=False, step=timedelta(minutes=15)):
    """The first start at or after `earliest`, on the quarter hour, at
    which `duration` fits between the booked slots and within working
    hours. A slot longer than a working day starts at the day's opening
    and runs over."""
    opening, closing = hours
    start = earliest.replace(second=0, microsecond=0)
    if start < earliest or start.minute % 15:
        start += timedelta(minutes=15 - start.minute % 15)
    for _ in range(4 * 24 * 366):  # at most a year ahead
        day_open = start.replace(hour=opening, minute=0)
        day_close = start.replace(hour=closing % 24, minute=0) + (timedelta(days=1) if closing == 24 else timedelta())
        # Longer than a working day: only from the opening, running over.
        # Open round the clock, a slot may run past midnight.
        if (opening, closing) == (0, 24):
            fits_day = True
        else:
            fits_day = start <= day_open if duration > day_close - day_open else start + duration <= day_close
        if (not weekends and start.weekday() >= 5) or start >= day_close or not fits_day:
            start = (start + timedelta(days=1)).replace(hour=opening, minute=0)
            continue
        if start < day_open:
            start = day_open
            continue
        clash = next((end for begin, end in booked if begin < start + duration and start < end), None)
        if clash is None:
            return start
        start = clash if clash.minute % 15 == 0 and clash.second == 0 else (clash + step).replace(minute=(clash.minute // 15) * 15, second=0, microsecond=0)
    raise RuntimeError("no free slot within a year")


def booking_tenant(client, elab, name="eLabFTW booking", method="calendar", hours=(8, 18), weekends=False):
    def book(request):
        parameters = request["parameters"]
        minutes = minutes_of(parameters.get("duration_minutes"))
        item_id, title = elab.resource(parameters["resource"])
        earliest = datetime.now().astimezone() + timedelta(minutes=5)
        if parameters.get("earliest"):
            earliest = max(earliest, parse(parameters["earliest"]))
        start = first_free(elab.booked(item_id, title), timedelta(minutes=minutes), earliest, hours, weekends)
        end = start + timedelta(minutes=minutes)
        label = " / ".join(part for part in (parameters.get("purpose"), parameters.get("booked_for")) if part) or f"FINALES request {request['uuid'][-8:]}"
        event = elab.book(item_id, label, start, end)
        return {"resource": title, "booked_from": start.isoformat(), "booked_until": end.isoformat(), "reference": f"elabftw:event:{event}", "calendar": elab.host}

    return Tenant(name, client).method("booking", method, book)


def capability(method):
    """`booking / <method>`, as the simulated calendar of the demo defines
    it, for `--register` on a server that does not have it yet."""
    time = {"type": "string", "format": "date-time"}
    return {
        "quantity": "booking", "method": method,
        "json_schema_specifications": {
            "title": "BookingInput", "type": "object", "description": "Time to reserve on an instrument, a room or anything else that is booked.",
            "properties": {
                "resource": {"type": "string", "description": "What to book, by the name the booking system knows."},
                "duration_minutes": {"type": "integer", "minimum": 15, "maximum": 1440, "unit": "min", "description": "How long it is needed."},
                "earliest": dict(time, description="Not before this time."),
                "purpose": {"type": "string", "description": "What it is booked for; shown in the calendar."},
                "booked_for": {"type": "string", "description": "Whose booking it is."},
            },
            "required": ["resource", "duration_minutes"],
        },
        "json_schema_result_output": {
            "title": "BookingOutput", "type": "object", "description": "The slot that was reserved.",
            "properties": {
                "resource": {"type": "string"}, "booked_from": time, "booked_until": time,
                "reference": {"type": "string", "description": "The booking system's id of the reservation."},
                "calendar": {"type": "string", "description": "The booking system that holds it."},
            },
            "required": ["resource", "booked_from", "booked_until", "reference"],
        },
    }


def main(argv=None):
    parser = argparse.ArgumentParser(description="Serve the FINALES capability booking/calendar from the eLabFTW scheduler.")
    parser.add_argument("--url", required=True, help="the FINALES server")
    parser.add_argument("--username", required=True, help="the account of this tenant")
    parser.add_argument("--password", help="its password; better set FINALES_PASSWORD: an option is visible to other local users")
    parser.add_argument("--elabftw", required=True, help="the eLabFTW installation, e.g. https://eln.example.org")
    parser.add_argument("--api-key", help="an eLabFTW API key that may write; better set ELABFTW_API_KEY: an option is visible to other local users")
    parser.add_argument("--insecure-http", action="store_true", help="allow an http:// eLabFTW URL (the API key then travels unencrypted)")
    parser.add_argument("--name", default="eLabFTW booking", help="the name of the tenant")
    parser.add_argument("--method", default="calendar", help="the method of the booking capability this tenant offers")
    parser.add_argument("--hours", default="8-18", help="working hours in which slots are placed, e.g. 8-18; 0-24 for any time")
    parser.add_argument("--weekends", action="store_true", help="also book on Saturdays and Sundays")
    parser.add_argument("--register", nargs="+", metavar="ADMIN", help="register the capability and this tenant first (finales-rs), as this administrator; the password comes from FINALES_ADMIN_PASSWORD, or follows the name (visible to other local users)")
    parser.add_argument("--rounds", type=int, help="stop after this many looks (for trying it out)")
    args = parser.parse_args(argv)
    opening, closing = (int(part) for part in args.hours.split("-"))
    password = args.password or os.environ.get("FINALES_PASSWORD")
    api_key = args.api_key or os.environ.get("ELABFTW_API_KEY")
    if not password:
        parser.error("no password: set FINALES_PASSWORD")
    if not api_key:
        parser.error("no eLabFTW API key: set ELABFTW_API_KEY")
    admin_password = None
    if args.register:
        if len(args.register) > 2:
            parser.error("--register takes the administrator's name, and at most the password")
        admin_password = args.register[1] if len(args.register) == 2 else os.environ.get("FINALES_ADMIN_PASSWORD")
        if not admin_password:
            parser.error("no administrator password: set FINALES_ADMIN_PASSWORD")
    try:
        elab = ELab(args.elabftw, api_key, insecure_http=args.insecure_http)
    except RuntimeError as error:
        parser.error(str(error))

    tenant = booking_tenant(Client(args.url, args.username, password), elab, args.name, args.method, (opening, closing), args.weekends)
    if args.register:
        administrator = Client(args.url, args.register[0], admin_password)
        if not any(c["quantity"] == "booking" and c["method"] == args.method for c in administrator.get("/api/v1/capabilities")):
            administrator.post("/api/v1/capabilities", capability(args.method))
        if tenant.find_registration() is None:
            tenant.register_with(administrator)
    elif tenant.find_registration() is None:
        sys.exit(f"The tenant {args.name!r} is not registered on {args.url}. Register it, or pass --register.")
    print(f"[{tenant.name}] booking through {args.elabftw}")
    if args.rounds is None:
        tenant.run()
    else:
        for _ in range(args.rounds):
            tenant.run_once()


if __name__ == "__main__":
    main()
