"""Clicks through the web UI of a running `finales demo` and reports what broke.

    python3 scripts/ui_smoke.py http://127.0.0.1:13371 <demo password> [chrome path]

Needs Playwright for Python and a Chrome or Chromium binary. It signs in as
the demo users, draws and deploys a small process in the modeler, starts it
through its start form, completes the task, posts a request through the
schema form, and checks that every example diagram survives a save/load
round trip. Exit status 0 means every step passed and the browser console
stayed free of errors.
"""
import sys
import time

from playwright.sync_api import sync_playwright

base, password = sys.argv[1], sys.argv[2]
chrome = sys.argv[3] if len(sys.argv) > 3 else "/usr/bin/google-chrome"
failures, console = [], []
# Names made by this run, so that it can be repeated against one server.
tag = format(int(time.time()) % 0xFFFFF, "x")
form_id = f"smoke-check-{tag}"
process_id = f"smoke-test-{tag}"


def step(name, ok, detail=""):
    print(("ok   " if ok else "FAIL ") + name + (f": {detail}" if detail and not ok else ""))
    if not ok:
        failures.append(name)


def sign_in(browser, user):
    page = browser.new_page(viewport={"width": 1440, "height": 900})
    page.on("console", lambda m: console.append(f"{user}: {m.text}") if m.type == "error" else None)
    page.on("pageerror", lambda e: console.append(f"{user}: {e}"))
    page.goto(base + "/", wait_until="networkidle")
    page.fill("input[name=username]", user)
    page.fill("input[name=password]", password)
    page.click("button[type=submit]")
    page.wait_for_selector(".topbar")
    return page


def wait_hash(page, prefix, seconds=10):
    # The page's content security policy forbids eval, which Playwright's
    # wait_for_function relies on; poll instead.
    for _ in range(seconds * 10):
        if page.evaluate("location.hash").startswith(prefix):
            return
        page.wait_for_timeout(100)
    raise TimeoutError(f"the page did not navigate to {prefix}")


def go(page, route, wait=".pagehead, .modeler-page"):
    page.evaluate(f"location.hash = {route!r}")
    page.wait_for_selector(wait)
    page.wait_for_timeout(400)


with sync_playwright() as p:
    browser = p.chromium.launch(executable_path=chrome, args=["--no-sandbox"])
    admin = sign_in(browser, "admin")

    # ---- every example survives export and import unchanged
    go(admin, "#/processes")
    same = admin.evaluate("""async () => {
        const { fromXml, toXml } = await import('/assets/js/bpmn/model.js');
        const token = sessionStorage.getItem('finales.token');
        const call = (path) => fetch(path, { headers: { authorization: 'Bearer ' + token } }).then((r) => r.json());
        const out = {};
        for (const draft of await call('/api/v1/models')) {
            const xml = (await call('/api/v1/models/' + draft.id)).xml;
            out[draft.process_id] = toXml(fromXml(xml)) === xml;
        }
        return out;
    }""")
    step("examples round-trip through the modeler's reader and writer", bool(same) and all(same.values()), str(same))

    # ---- draw a process: start, user task with a form, end
    go(admin, "#/forms")
    admin.click("text=New form")
    admin.fill("dialog input[type=text] >> nth=0", f"Smoke check {tag}")
    admin.click("dialog button[type=submit]")
    admin.wait_for_selector(".formbuilder")
    admin.click(".fb-palette >> text=Number")
    admin.fill(".fb-props input >> nth=0", "Reading")
    admin.fill(".fb-props input >> nth=1", "reading")
    admin.click("text=Save form")
    admin.wait_for_selector(".toast")
    step("a form is built and saved", form_id in admin.url)

    go(admin, "#/processes")
    admin.click("text=New process")
    admin.fill("dialog input[name=name]", f"Smoke test {tag}")
    admin.click("dialog button[type=submit]")
    admin.wait_for_selector(".modeler-page")
    admin.wait_for_timeout(500)
    box = admin.locator("svg.canvas").bounding_box()
    start = admin.locator(".shape").first
    start.click()
    admin.wait_for_selector(".pad-btn.userTask")
    admin.locator(".pad-btn.userTask").click()
    admin.wait_for_timeout(200)
    admin.fill(".props input[type=text] >> nth=0", "Take a reading")
    admin.locator(".props select").nth(1).select_option(form_id)
    admin.locator(".pad-btn.end").click()
    admin.wait_for_timeout(200)
    shapes = admin.locator(".shape").count()
    flows = admin.locator(".flow").count()
    step("the context pad appends connected elements", shapes == 3 and flows == 2, f"{shapes} shapes, {flows} flows")

    # place a decision from the palette onto the canvas, then undo it
    admin.click(".palette >> text=Decision")
    admin.mouse.click(box["x"] + box["width"] - 120, box["y"] + 120)
    admin.wait_for_timeout(200)
    placed = admin.locator(".shape").count()
    admin.locator("svg.canvas").focus()
    admin.keyboard.press("Control+z")
    admin.wait_for_timeout(200)
    step("placing from the palette and undoing it", placed == 4 and admin.locator(".shape").count() == 3, f"{placed} then {admin.locator('.shape').count()}")

    admin.click("text=Deploy")
    admin.wait_for_selector(".toast >> text=Deployed")
    status = admin.inner_text(".modeler-bar [role=status]")
    step("the drawn process deploys", "deployed as version 1" in status, status)
    admin.wait_for_timeout(1200)  # the problem check runs shortly after the last change
    step("no problems are reported for it", "No problems found" in admin.inner_text(".modeler-problems summary"), admin.inner_text(".modeler-problems"))

    # ---- start it through its start page, complete its task through the form
    go(admin, f"#/processes/{process_id}")
    admin.click("section form button[type=submit]")
    wait_hash(admin, "#/instances/")
    admin.wait_for_selector(".sheet .shape.on.person")
    step("the instance waits at the user task, shown on the diagram", True)
    admin.click("text=Open task")
    admin.wait_for_selector(".master-detail form input[type=number]")
    admin.click("text=Complete task")
    admin.wait_for_timeout(500)
    step("an empty optional form completes the task", admin.locator(".toast").count() >= 1)

    # ---- a researcher posts a request through the schema form
    ada = sign_in(browser, "ada")
    go(ada, "#/requests/new?quantity=density&method=vibrating_tube_densimetry")
    ada.wait_for_selector(".schemaform")
    ada.click("text=Add formulation component")
    ada.wait_for_selector(".sf-item input")
    inputs = ada.locator(".sf-item input[type=text]")
    inputs.nth(0).fill("CCOC(=O)OC")
    inputs.nth(1).fill("JBTWLSYIZRCDFO-UHFFFAOYSA-N")
    ada.locator(".sf-item input[type=number]").first.fill("1")
    inputs.nth(2).fill("molPerMol")
    ada.locator(".schemaform > .sf-object > label input[type=number]").fill("298.15")
    ada.click("text=Post request")
    wait_hash(ada, "#/requests/0")
    ada.wait_for_selector("article.result", timeout=15000)
    step("a request posted through the schema form is answered by a simulated tenant", True)

    # ---- the people's tasks of the demo
    go(ada, "#/tasks")
    ada.wait_for_timeout(600)
    step("the task list shows the open review", ada.locator(".picklist a").count() >= 1)
    lena = sign_in(browser, "lena")
    go(lena, "#/tasks")
    lena.wait_for_selector(".picklist a")
    lena.locator(".picklist a", has_text="Carry the sample").first.click()
    lena.wait_for_selector(".master-detail form")
    text = lena.inner_text(".form-text")
    step("the transport form shows where to carry the sample", "from" in text and "to" in text, text)
    lena.fill(".master-detail input[type=text]", "Lena")
    lena.click("text=Complete task")
    lena.wait_for_selector(".toast >> text=Completed")
    step("lab staff complete a transport", True)

    browser.close()

for line in console:
    print("console error:", line)
if console:
    failures.append("console errors")
print("passed" if not failures else f"failed: {', '.join(failures)}")
sys.exit(1 if failures else 0)
