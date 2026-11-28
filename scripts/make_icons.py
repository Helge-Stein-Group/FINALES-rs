"""Renders the app icons (ui/icons/*.png) from the mark, with headless Chrome.

    python3 scripts/make_icons.py [chrome path]

Needs Playwright for Python. The icons are committed; run this only when
the mark changes. A branded installation replaces the three files.
"""
import pathlib
import sys

from playwright.sync_api import sync_playwright

chrome = sys.argv[1] if len(sys.argv) > 1 else "/usr/bin/google-chrome"
out = pathlib.Path(__file__).resolve().parent.parent / "ui" / "icons"
out.mkdir(exist_ok=True)

MARK = """<path d="M12.5 6h7M13.8 6v7.2L7.6 23.4a1.6 1.6 0 0 0 1.4 2.4h14a1.6 1.6 0 0 0 1.4-2.4L18.2 13.2V6"
 fill="none" stroke="#fff" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"/>
 <circle cx="16" cy="20.5" r="2.2" fill="#fff"/>"""


def page_for(size, radius, scale):
    # `scale` shrinks the mark towards the centre: a maskable icon must
    # keep everything that matters inside the middle 80 %.
    offset = 16 * (1 - scale)
    return f"""<html><body style="margin:0;background:transparent">
<svg xmlns="http://www.w3.org/2000/svg" width="{size}" height="{size}" viewBox="0 0 32 32">
<rect width="32" height="32" rx="{radius}" fill="#1f4fb5"/>
<g transform="translate({offset} {offset}) scale({scale})">{MARK}</g></svg></body></html>"""


with sync_playwright() as p:
    browser = p.chromium.launch(executable_path=chrome, args=["--no-sandbox"])
    for name, size, radius, scale in [("icon-192.png", 192, 6, 1.0), ("icon-512.png", 512, 6, 1.0), ("icon-maskable-512.png", 512, 0, 0.68)]:
        page = browser.new_page(viewport={"width": size, "height": size})
        page.set_content(page_for(size, radius, scale))
        page.screenshot(path=str(out / name), omit_background=True)
        page.close()
        print("wrote", out / name)
    browser.close()
