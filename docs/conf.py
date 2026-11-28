"""Sphinx configuration for the finales-rs documentation.

    pip install -r docs/requirements.txt
    sphinx-build -b html docs docs/_build/html      (or: make -C docs html)

The pages are Markdown (MyST). The guides and tutorials are the same
files the server shows under Help; the reference pages exist only here.
"""
import html
import os
import re
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
sys.path.insert(0, os.path.join(ROOT, "clients", "python"))

project = "finales-rs"
author = "Prof. Dr.-Ing. Helge Sören Stein"
copyright = "2026, Prof. Dr.-Ing. Helge Sören Stein"
with open(os.path.join(ROOT, "Cargo.toml"), encoding="utf-8") as cargo:
    release = version = re.search(r'^version\s*=\s*"([^"]+)"', cargo.read(), re.M).group(1)

extensions = ["myst_parser", "sphinx.ext.autodoc"]
source_suffix = {".md": "markdown"}
root_doc = "index"
language = "en"
exclude_patterns = ["_build", "requirements.txt"]

myst_heading_anchors = 3
myst_enable_extensions = ["colon_fence"]
autodoc_member_order = "bysource"

html_theme = "sphinx_rtd_theme"
html_title = f"finales-rs {release}"
html_static_path = ["_static"]
html_favicon = os.path.join(ROOT, "ui", "favicon.svg")
html_show_sourcelink = False
html_theme_options = {"navigation_depth": 3, "collapse_navigation": False}


def write_http_api(_app=None):
    """Turns the API reference the server ships (ui/docs.html) into a page,
    so that there is one source for it."""
    with open(os.path.join(ROOT, "ui", "docs.html"), encoding="utf-8") as page:
        source = page.read()

    def text(fragment):
        fragment = re.sub(r"<code>(.*?)</code>", lambda m: "`" + m.group(1).replace("|", "\\|") + "`", fragment, flags=re.S)
        fragment = re.sub(r"<a [^>]*href=\"([^\"]+)\"[^>]*>(.*?)</a>", r"\2", fragment, flags=re.S)
        fragment = re.sub(r"<[^>]+>", "", fragment)
        return html.unescape(re.sub(r"\s+", " ", fragment)).strip()

    out = ["# HTTP API", "",
           "The routes of the server. A running server shows the same list at `/docs`.", "",
           "Sign in with `POST /user_management/authenticate` (form fields `username` and `password`) and send the",
           "token as `Authorization: Bearer <token>`.", ""]
    for section in re.findall(r"<section>(.*?)</section>", source, flags=re.S):
        heading = re.search(r"<h2>(.*?)</h2>", section, flags=re.S)
        if heading:
            out += [f"## {text(heading.group(1))}", ""]
        body = re.sub(r"<div class=\"tablewrap\">.*?</div>", "\n@@TABLE@@\n", section, flags=re.S)
        tables = re.findall(r"<div class=\"tablewrap\">(.*?)</div>", section, flags=re.S)
        for part in body.split("@@TABLE@@"):
            for paragraph in re.findall(r"<p[^>]*>(.*?)</p>", part, flags=re.S):
                out += [text(paragraph), ""]
            if tables:
                table = tables.pop(0)
                rows = re.findall(r"<tr>(.*?)</tr>", table, flags=re.S)
                for index, row in enumerate(rows):
                    cells = [text(cell).replace("|", "\\|") if "`" not in text(cell) else text(cell) for cell in re.findall(r"<t[hd][^>]*>(.*?)</t[hd]>", row, flags=re.S)]
                    out.append("| " + " | ".join(cells) + " |")
                    if index == 0:
                        out.append("|" + "---|" * len(cells))
                out.append("")
    os.makedirs(os.path.join(HERE, "reference"), exist_ok=True)
    with open(os.path.join(HERE, "reference", "http-api.md"), "w", encoding="utf-8") as page:
        page.write("\n".join(out) + "\n")


write_http_api()
