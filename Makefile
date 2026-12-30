.PHONY: check plants build

# Format, lint rules, dependency rules, Clippy and tests, with no network.
check:
	docker compose run --rm --build check

# Plants one bug at a time in a copy and requires the matching check to catch it.
plants:
	docker compose run --rm --build plants

# Writes dist/hook and dist/why-installed.
build:
	docker compose run --rm --build build
