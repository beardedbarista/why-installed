.PHONY: check plants build test-install

# Format, lint rules, dependency rules, Clippy and tests, with no network.
check:
	docker compose run --rm --build check

# Plants one bug at a time in a copy and requires the matching check to catch it.
plants:
	docker compose run --rm --build plants

# Writes dist/hook and dist/why-installed.
build:
	docker compose run --rm --build build

# Real apt installs with the hook, in throwaway containers. Never on this machine.
test-install: build
	scripts/test-install.sh
