.PHONY: check plants build test-install update

# Only from the command line: a VERSION left in the environment is not meant here.
CRATE :=
VERSION :=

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

# Changes Cargo.lock, with a network:
#   make update                              bring it in line with the manifests
#   make update CRATE=name                   update one crate
#   make update CRATE=name VERSION=x.y.z     set one crate to one version
update:
	$(if $(VERSION),$(if $(CRATE),,$(error VERSION needs CRATE=name)))
	docker compose run --rm --build update cargo update \
		$(if $(CRATE),'$(CRATE)' $(if $(VERSION),--precise '$(VERSION)'),--workspace)
