HOST ?= admin@hi-pi.local
PI := sh scripts/pi.sh $(HOST)

.DEFAULT_GOAL := help
.PHONY: help run test test-pi shots build deploy logs \
	mac-setup mac-teardown mac-status mac-run \
	pi-setup pi-share pi-status pi-tailscale airplay-build music-sync

help: ## List the commands
	@awk -F ':.*## ' '/^[a-z0-9-]+:.*## / { printf "%-16s %s\n", $$1, $$2 }' $(MAKEFILE_LIST)

# Development

run: ## Run the player on this Mac with test songs
	@sh scripts/dev.sh run

test: ## Lint and test the player
	@cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test -- --include-ignored

test-pi: ## Lint and test the player with the Pi's versions of MPD and Debian
	@sh scripts/container.sh test

shots: ## Save pictures of each player screen in dev/shots
	@mkdir -p dev/shots
	@SLINT_SCALE_FACTOR=2 cargo run --example snapshot -- dev/shots

mac-setup: ## Install what the player needs on this Mac, or on another with MAC=name
mac-teardown: ## Undo mac-setup and delete the copied player
mac-status: ## Show what mac-setup added
mac-setup mac-teardown mac-status:
	@$(if $(MAC),ssh $(MAC)) sh -s -- $(@:mac-%=%) < scripts/mac-setup.sh

mac-run: ## Copy the player to another Mac and open it there, with MAC=name
	@sh scripts/dev.sh copy $(MAC)

# Raspberry Pi

airplay-build: ## Build the AirPlay receiver for the Pi, at the versions in airplay.Dockerfile
	@sh scripts/container.sh airplay

pi-setup: airplay-build ## Install what the player needs on the Pi. Asks for the Pi password
	@$(PI) setup

pi-share: ## Connect the Pi to a music folder shared by another computer. Asks for its login
	@$(PI) share

pi-status: ## Show what pi-setup changed on the Pi
	@$(PI) status

pi-tailscale: ## Connect the Pi to your Tailscale network. Prints a link to approve it
	@$(PI) tailscale

build: ## Build the player for the Pi, in a container on this Mac
	@sh scripts/container.sh build

deploy: build ## Copy the player to the Pi and restart it
	@$(PI) deploy

logs: ## Show the player's latest log lines
	@$(PI) logs

music-sync: ## Copy new songs to the USB drive in the Pi. Needs FROM=<folder>. Never deletes songs
	@sh scripts/music-sync.sh "$(HOST)" "$(FROM)"
