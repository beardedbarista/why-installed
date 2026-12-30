.PHONY: check build

# Format, lint rules, dependency rules, Clippy and tests, with no network.
check:
	docker compose run --rm --build check

# Writes dist/hook and dist/why-installed.
build:
	docker compose run --rm --build build
