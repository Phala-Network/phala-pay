# Python SDK tasks. Every target runs the tools pinned in uv.lock.
UV ?= uv
OPENAPI := ../../crates/topup/openapi.json
GENERATED := src/phala_pay/_generated

.PHONY: sync generate check-generated lint test test-min-python check-wheel check

sync:
	$(UV) sync --locked --all-groups

generate:
	$(UV) run --locked --group codegen openapi-python-client generate \
		--path $(OPENAPI) \
		--config codegen/config.yaml \
		--custom-template-path codegen/templates \
		--meta none \
		--output-path $(GENERATED) \
		--overwrite \
		--fail-on-warning

# Regeneration must be a no-op: the committed models always match the committed OpenAPI spec.
check-generated: generate
	git diff --exit-code -- $(GENERATED)
	test -z "$$(git status --porcelain --untracked-files=all -- $(GENERATED))"

lint:
	$(UV) run --locked ruff check . ../examples ../../deploy/product ../../deploy/sandbox/scenarios ../../deploy/sandbox/smoke.py ../../deploy/local/tls_proxy.py
	$(UV) run --locked ruff format --check . ../examples ../../deploy/product ../../deploy/sandbox/scenarios ../../deploy/sandbox/smoke.py ../../deploy/local/tls_proxy.py
	$(UV) run --locked mypy src/phala_pay tests ../examples ../../deploy/product ../../deploy/sandbox/scenarios ../../deploy/sandbox/smoke.py ../../deploy/local/tls_proxy.py

test:
	$(UV) run --locked pytest

# The development interpreter is the newest (.python-version); this exercises the
# requires-python floor in a throwaway environment so the project .venv is left alone.
test-min-python:
	$(UV) run --locked --isolated --python 3.12 pytest -q

# The published wheel, built from the sdist as Release builds it, holds the verifier setup runs.
check-wheel:
	dist=$$(mktemp -d) && trap 'rm -rf "$$dist"' EXIT && $(UV) build --quiet --out-dir "$$dist" && \
		python3 -m zipfile -e "$$dist"/*.whl "$$dist/wheel" && \
		cmp "$$dist/wheel/phala_pay/dstack-verifier.sh" ../../deploy/dstack-verifier.sh

check: lint test test-min-python check-generated check-wheel
