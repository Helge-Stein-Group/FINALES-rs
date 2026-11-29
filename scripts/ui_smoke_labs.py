"""Plays the people's parts of the demo in the web UI and reports what broke.

    python3 scripts/ui_smoke_labs.py http://127.0.0.1:13371 <demo password> [chrome path]

Run it against a fresh `finales demo`. Needs Playwright for Python and a
Chrome or Chromium binary. It answers a request with a human tenant's
form, makes and accepts an offer, books and measures in a lab's internal
workflow, sees the campaign through to its end, replays it, and checks
the tenant sheet, the capture screen (also without the network),
branding, the modeler's new fields and what a browser needs to install
the interface. Exit status 0 means every step passed and the browser
console stayed free of errors.
"""
import pathlib
import sys
import tempfile
import time

from playwright.sync_api import sync_playwright

base, password = sys.argv[1], sys.argv[2]
chrome = sys.argv[3] if len(sys.argv) > 3 else "/usr/bin/google-chrome"
shots = pathlib.Path(sys.argv[4]) if len(sys.argv) > 4 else None
failures, console = [], []


def step(name, ok, detail=""):
    print(("ok   " if ok else "FAIL ") + name + (f": {detail}" if detail and not ok else ""))
    if not ok:
        failures.append(name)


def shot(page, name):
    if shots:
        page.wait_for_timeout(250)
        # Without the passing notices in the corner.
        hide = "(v) => { const t = document.getElementById('toasts'); if (t) t.style.visibility = v; }"
        page.evaluate(hide, "hidden")
        page.screenshot(path=str(shots / f"{name}.png"))
        page.evaluate(hide, "")


def watch(page, user):
    # Chrome logs every refused request. Two kinds are the point of a step:
    # those made while the network is switched off, and the form that is
    # sent incomplete to see the server refuse it (422).
    expected = lambda text: "ERR_INTERNET_DISCONNECTED" in text or "status of 422" in text
    page.on("console", lambda m: console.append(f"{user}: {m.text}") if m.type == "error" and not expected(m.text) else None)
    page.on("pageerror", lambda e: console.append(f"{user}: {e}"))


def sign_in(browser, user, **context_options):
    # A fixed locale, so that dates read the same wherever this runs.
    context = browser.new_context(**{"viewport": {"width": 1440, "height": 900}, "locale": "en-US", **context_options})
    page = context.new_page()
    watch(page, user)
    page.goto(base + "/", wait_until="networkidle")
    page.fill("input[name=username]", user)
    page.fill("input[name=password]", password)
    page.click("button[type=submit]")
    page.wait_for_selector(".topbar")
    return page


def go(page, route, wait=".pagehead, .modeler-page"):
    page.evaluate(f"location.hash = {route!r}")
    page.wait_for_selector(wait)
    page.wait_for_timeout(500)


def toast(page, text, seconds=10):
    page.wait_for_selector(f".toast >> text={text}", timeout=seconds * 1000)


def pick(page, title, seconds=40):
    """Opens the entry of the task list whose title starts with `title`."""
    deadline = time.time() + seconds
    while time.time() < deadline:
        entry = page.locator(".picklist a", has=page.locator(".pick-title", has_text=title)).first
        if entry.count():
            entry.click()
            page.wait_for_timeout(500)
            return True
        page.wait_for_timeout(500)
    return False


def field(page, label):
    """The control of the form field labelled `label` in the detail pane."""
    return page.locator(".master-detail .field", has=page.locator("label, .label", has_text=label)).first.locator("input, select, textarea").first


with tempfile.TemporaryDirectory() as scratch, sync_playwright() as p:
    photo = pathlib.Path(scratch) / "glove.png"
    # The smallest PNG there is: one transparent pixel.
    photo.write_bytes(bytes.fromhex("89504e470d0a1a0a0000000d49484452000000010000000108060000001f15c4890000000d49444154789c6360000002000001e221bc330000000049454e44ae426082"))
    data_file = pathlib.Path(scratch) / "LIB map.csv"
    data_file.write_text("area,Pt,Pd,Ru\n1,42,31,27\n")

    # In English where the browser takes its language from an argument
    # (on macOS it follows the system's).
    browser = p.chromium.launch(executable_path=chrome, args=["--no-sandbox", "--lang=en-US"])
    lena = sign_in(browser, "lena")
    ada = sign_in(browser, "ada")

    # ---- one list for what waits for a person
    go(lena, "#/tasks?view=open")
    lena.wait_for_selector(".picklist a")
    titles = lena.locator(".pick-title").all_inner_texts()
    step("requests for a human tenant and process tasks share one list",
         any(t.startswith("inspection / visual") for t in titles) and any(t.startswith("Carry the sample") for t in titles), str(titles))

    # ---- a human tenant answers with its own form
    lena.locator(".picklist a", has_text="open,").filter(has_text="inspection / visual").first.click()
    lena.wait_for_selector(".master-detail .form")
    text = lena.inner_text(".master-detail .form-text")
    step("the tenant's form shows what is asked", "batch B-17" in text and "Leaks" in text, text)
    lena.click("text=Post result")
    lena.wait_for_selector(".master-detail .notice.bad:not([hidden]), .master-detail .field .error:not([hidden])")
    step("the form's required fields are checked on the server", True)
    field(lena, "What you saw").fill("One casing is dented at the rim.")
    field(lena, "Inspected by").fill("Lena")
    lena.set_input_files(".master-detail .form input[type=file]", str(photo))
    lena.wait_for_selector(".master-detail .form .picked li")
    shot(lena, "answer-with-form")
    lena.click("text=Post result")
    toast(lena, "Result posted.")
    step("the answer is posted as the tenant's result", True)

    # ---- offers: the lab says what it costs and when, whoever asked accepts
    go(lena, "#/tasks?view=open")
    lena.locator(".picklist a", has_text="asks for offers").first.click()
    lena.wait_for_selector(".offerform")
    lena.fill(".offerform input[type=number]", "30")
    lena.fill(".offerform input[type=datetime-local]", "2026-12-03T15:00")
    lena.fill(".offerform input[type=text]", "Thursday afternoon")
    shot(lena, "make-an-offer")
    lena.click("text=Make offer")
    toast(lena, "Offer made.")
    lena.wait_for_selector("text=You offered")
    step("a member of the lab makes an offer", "30" in lena.inner_text(".master-detail"))

    go(ada, "#/requests?status=pending")
    ada.locator(".tablewrap tr", has_text="1 offer so far").first.click()
    ada.wait_for_selector("text=Offers")
    row = ada.locator(".tablewrap tr", has_text="Lab hands")
    step("whoever asked sees the offer with price and time", "30" in row.inner_text() and "Thursday afternoon" in row.inner_text(), row.inner_text())
    shot(ada, "offers")
    row.locator("text=Accept").click()
    toast(ada, "Offer accepted.")
    ada.wait_for_selector("text=Reserved")
    facts = ada.inner_text("aside")
    step("accepting gives the request to that tenant", "Lab hands" in facts and "30" in facts, facts)

    go(lena, "#/tasks?view=open")
    lena.locator(".picklist a", has_text="inspection / visual").first.click()
    lena.wait_for_selector(".master-detail .form")
    if lena.locator("summary", has_text="Add booking").count():
        lena.click("text=Add booking")
    lena.fill(".scheduleform input[type=text] >> nth=0", "Glovebox 2")
    lena.fill(".scheduleform input[type=datetime-local] >> nth=0", "2026-12-03T13:00")
    lena.fill(".scheduleform input[type=datetime-local] >> nth=1", "2026-12-03T14:00")
    lena.fill(".scheduleform input[type=datetime-local] >> nth=2", "2026-12-03T15:00")
    lena.click(".scheduleform button[type=submit]")
    toast(lena, "Saved.")
    ada.wait_for_selector("text=Glovebox 2", timeout=10000)
    step("whoever asked sees what was booked and when to expect the result", "Glovebox 2" in ada.inner_text("aside"))
    shot(ada, "request-with-schedule")
    lena.wait_for_selector(".master-detail .form")
    lena.locator(".master-detail .form input[type=checkbox]").first.check()
    field(lena, "Inspected by").fill("Lena")
    lena.click("text=Post result")
    toast(lena, "Result posted.")

    # ---- the lab's internal workflow: book by hand, tell, measure, answer
    go(lena, "#/tasks?view=open")
    step("the EDX request reached the lab as a task of its own process", pick(lena, "Book the microscope"))
    lena.wait_for_selector(".master-detail .form")
    context_line = lena.inner_text(".master-detail .detail-head")
    step("the task says whose request it serves", "Analytics lab" in context_line and "Catalyst optimisation campaign" in context_line, context_line)
    field(lena, "Microscope").select_option("SEM-EDX 2")
    field(lena, "Booked from").fill("2026-12-02T09:00")
    field(lena, "Booked until").fill("2026-12-02T12:00")
    shot(lena, "book-the-microscope")
    lena.click("text=Complete task")
    toast(lena, "Completed: Book the microscope")

    go(ada, "#/processes/catalyst-optimisation")
    ada.locator("a", has_text="Campaign PtPdRu").first.click()
    ada.wait_for_selector(".sheet .shape")
    ada.wait_for_selector("text=SEM-EDX 2", timeout=10000)
    waiting = ada.inner_text("main")
    step("the campaign shows who has the request and the booked slot", "with Analytics lab" in waiting and "booked SEM-EDX 2" in waiting, waiting[:400])
    campaign_url = ada.evaluate("location.hash")
    shot(ada, "campaign-waiting")

    step("the next task of the lab's process follows", pick(lena, "Measure and upload"))
    lena.wait_for_selector(".master-detail .form")
    field(lena, "Areas measured").fill("342")
    field(lena, "Measured by").fill("Lena")
    lena.set_input_files(".master-detail .form input[type=file]", str(data_file))
    lena.wait_for_selector(".master-detail .form .picked li")
    lena.click("text=Complete task")
    toast(lena, "Completed: Measure and upload")

    # ---- the second lab books through the booking tenant
    step("the droplet cell task arrives once the booking tenant has answered", pick(lena, "Run the scan and upload"))
    lena.wait_for_selector(".master-detail .form")
    text = lena.inner_text(".master-detail .form-text")
    step("its form shows the slot the booking tenant handed out", "SDC 1" in text and "CAL-" in text, text)
    field(lena, "Most active area").fill("117")
    field(lena, "Its composition").fill("Pt42Pd31Ru27")
    field(lena, "Its overpotential").fill("268")
    field(lena, "Measured by").fill("Lena")
    lena.click("text=Complete task")
    toast(lena, "Completed: Run the scan and upload")

    # ---- the campaign goes on to its decision and its end
    go(ada, "#/tasks?view=open")
    step("the scale-up decision reaches the researcher", pick(ada, "Decide on the scale-up"))
    ada.wait_for_selector(".master-detail .form")
    text = ada.inner_text(".master-detail .form-text")
    step("the decision form sums up the measurements", "Pt42Pd31Ru27" in text and "268" in text, text)
    ada.locator(".master-detail label.choice", has_text="Scale it up").locator("input").check()
    ada.click("text=Complete task")
    toast(ada, "Completed: Decide on the scale-up")
    ada.evaluate(f"location.hash = {campaign_url!r}")
    ada.wait_for_selector(".sheet .shape")
    for _ in range(60):
        if "completed" in ada.inner_text(".pagehead"):
            break
        ada.wait_for_timeout(500)
    step("the campaign completes", "completed" in ada.inner_text(".pagehead"), ada.inner_text(".pagehead"))
    listing = ada.inner_text("main")
    step("its requests show price and provider", "280" in listing and "Sputter lab A simulator" in listing and "by Analytics lab" in listing, listing[-900:])
    shot(ada, "campaign-done")

    # ---- replay from the record
    ada.click("text=Replay")
    ada.wait_for_selector(".notice", timeout=20000)
    for _ in range(40):
        if "same path" in ada.inner_text("main"):
            break
        ada.wait_for_timeout(500)
    step("the campaign replays from its record along the same path", "same path" in ada.inner_text("main"), ada.inner_text("main")[:500])

    # ---- the sheet of the lab
    go(ada, "#/tenants")
    ada.click("text=Analytics lab")
    ada.wait_for_selector(".pagehead h1 >> text=Analytics lab")
    sheet = ada.inner_text("main")
    step("the sheet of the lab lists what it did", "composition / edx" in sheet and "Done" in sheet, sheet)
    shot(ada, "tenant-sheet")

    # ---- administration: how a tenant answers, and branding
    admin = sign_in(browser, "admin")
    go(admin, "#/tenants")
    admin.locator("tr", has_text="Analytics lab").locator("text=Answering").click()
    admin.wait_for_selector("dialog[open]")
    dialog = admin.locator("dialog[open]")
    chosen = dialog.locator("fieldset select").first.input_value()
    step("a tenant's own process is set per capability", chosen == "edx-measurement", chosen)
    shot(admin, "how-it-answers")
    dialog.locator("button[type=submit]").click()
    toast(admin, "Saved.")

    go(admin, "#/admin")
    branding = admin.locator("section", has=admin.locator("h2", has_text="Branding"))
    branding.locator("input[type=text]").first.fill("Lab 7")
    branding.locator("input[type=checkbox]").check()
    branding.locator("input[type=color]").fill("#0b6e4f")
    admin.click("text=Save branding")
    toast(admin, "Branding saved.")
    step("branding changes the name in the top bar", admin.inner_text(".wordmark").strip() == "Lab 7", admin.inner_text(".wordmark"))
    manifest = admin.evaluate("fetch('/manifest.webmanifest').then((r) => r.json())")
    step("the manifest carries the name and colour", manifest["name"] == "Lab 7" and manifest["theme_color"] == "#0b6e4f", str(manifest)[:200])
    shot(admin, "branded")
    admin.click("text=Reset to defaults")
    toast(admin, "Branding reset.")
    step("and it can be set back", admin.inner_text(".wordmark").strip() == "finales", admin.inner_text(".wordmark"))

    # ---- the modeler knows the new steps
    go(admin, "#/processes/catalyst-optimisation")
    admin.click("text=Edit model")
    admin.wait_for_selector(".modeler-page .shape")
    admin.locator(".shape", has_text="Sputter").first.click()
    admin.wait_for_selector(".props")
    terms = admin.locator(".props details.props-section")
    budget = terms.locator("label.field", has_text="Budget").locator("input").input_value()
    given = terms.locator("label.field", has_text="Allocation").locator("select").input_value()
    step("a capability request carries budget and allocation in the modeler", budget == "= sputter_budget" and given == "cheapest", f"{budget} / {given}")
    shot(admin, "modeler-terms")
    go(admin, "#/processes/edx-measurement")
    admin.click("text=Edit model")
    admin.wait_for_selector(".modeler-page .shape")
    admin.locator(".shape", has_text="Record").first.click()
    admin.wait_for_selector(".props")
    resource = admin.locator(".props label.field", has_text="Resource").locator("input").input_value()
    step("the schedule step is edited in the modeler", resource == "= instrument", resource)
    step("the palette offers it", admin.locator(".palette >> text=Record schedule").count() == 1)
    shot(admin, "modeler-schedule")

    # ---- capture on a phone, also without the network
    phone = sign_in(browser, "lena", viewport={"width": 390, "height": 844}, has_touch=True, is_mobile=True)
    go(phone, "#/capture")
    phone.fill(".composer textarea", "Glove 3 on box 2 has a pinhole at the thumb.")
    phone.set_input_files(".composer input[type=file][multiple]", str(photo))
    phone.wait_for_selector(".composer .picked li")
    shot(phone, "capture-phone")
    phone.click(".composer button[type=submit]")
    toast(phone, "Saved.")
    phone.wait_for_selector(".note-text")
    step("a note with a photo is captured on a phone", "pinhole" in phone.inner_text(".capture"))
    # Wait for the worker that keeps the interface, then lose the network.
    ready = phone.evaluate("navigator.serviceWorker.ready.then((r) => Boolean(r.active))")
    step("the service worker is active", ready)
    phone.wait_for_timeout(1500)
    phone.context.set_offline(True)
    phone.fill(".composer textarea", "Written in the basement, no reception.")
    phone.click(".composer button[type=submit]")
    toast(phone, "The server cannot be reached.")
    phone.wait_for_selector(".capture .notice.warn")
    step("without the network a capture is kept on the device", "1 capture is waiting" in phone.inner_text(".capture"), phone.inner_text(".capture")[:300])
    phone.reload(wait_until="domcontentloaded")
    phone.wait_for_selector(".topbar", timeout=15000)
    phone.wait_for_selector("#offline:not([hidden])", timeout=15000)
    step("the interface opens without the network, still signed in", "Sign out" in phone.inner_text(".topbar"), phone.inner_text(".topbar"))
    shot(phone, "offline-phone")
    phone.context.set_offline(False)
    for _ in range(40):
        mine = phone.evaluate("fetch('/api/v1/journal?mine=true', {headers: {authorization: 'Bearer ' + (sessionStorage.getItem('finales.token') || localStorage.getItem('finales.token'))}}).then((r) => r.json())")
        if any("basement" in n["text"] for n in mine["notes"]):
            break
        phone.wait_for_timeout(500)
    step("it is sent once the server answers again", any("basement" in n["text"] for n in mine["notes"]), str(mine["notes"])[:200])

    browser.close()

    # ---- what a browser needs to offer installing it. Asked of a browser
    # with a profile of its own: a private window never offers to install.
    profile = pathlib.Path(scratch) / "profile"
    own = p.chromium.launch_persistent_context(str(profile), executable_path=chrome, args=["--no-sandbox"], headless=True)
    page = own.new_page()
    watch(page, "installing")
    page.goto(base + "/", wait_until="networkidle")
    page.evaluate("navigator.serviceWorker.ready.then((r) => Boolean(r.active))")
    page.wait_for_timeout(1000)
    session = own.new_cdp_session(page)
    errors = session.send("Page.getInstallabilityErrors").get("installabilityErrors", [])
    step("Chrome finds nothing in the way of installing it", errors == [], str(errors))
    app_manifest = session.send("Page.getAppManifest")
    step("Chrome reads the manifest without complaints", not app_manifest.get("errors"), str(app_manifest.get("errors")))
    cached = page.evaluate("caches.keys().then((names) => Promise.all(names.map((n) => caches.open(n).then((c) => c.keys()))).then((lists) => lists.flat().length))")
    step("the worker keeps the files of the interface", cached >= 30, str(cached))
    own.close()

for line in console:
    print("console error:", line)
if console:
    failures.append("console errors")
print("passed" if not failures else f"failed: {', '.join(failures)}")
sys.exit(1 if failures else 0)
