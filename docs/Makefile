# Builds the documentation site into docs/_build/html.
#   pip install -r requirements.txt
#   make html

SPHINXBUILD ?= sphinx-build

.PHONY: html clean linkcheck

html:
	$(SPHINXBUILD) -b html -W --keep-going . _build/html

linkcheck:
	$(SPHINXBUILD) -b linkcheck . _build/linkcheck

clean:
	rm -rf _build reference/http-api.md
