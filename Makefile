TASKS := run test test-pi shots \
	mac-setup mac-teardown mac-status mac-run \
	airplay-build pi-setup pi-share pi-status pi-tailscale \
	build deploy logs music-sync

.DEFAULT_GOAL := help
.PHONY: help bootstrap $(TASKS)

help:
	@mise tasks

# Needs mise (https://mise.jdx.dev)
bootstrap:
	mise install

# Each command is a task of the same name in mise.toml
$(TASKS):
	@mise run $@
