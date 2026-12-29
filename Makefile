.PHONY: build-linux build-windows windows-task install-tray release-image release-windows release-linux

LINUX_TARGET ?= x86_64-unknown-linux-gnu
WINDOWS_TARGET ?= x86_64-pc-windows-gnu
CONFIG ?= config.toml
TASK_NAME ?= DLNA Proxy

# The Windows target is cross-built in WSL, then optionally registered by Windows PowerShell.
WINDOWS_POWERSHELL ?= $(shell command -v powershell.exe 2>/dev/null || printf '%s' /mnt/c/Windows/System32/WindowsPowerShell/v1.0/powershell.exe)
WINDOWS_INSTALLER ?= $(shell wslpath -w "$(CURDIR)/dlnaproxy.wintask.ps1")
WINDOWS_EXECUTABLE ?= $(shell wslpath -w "$(CURDIR)/target/$(WINDOWS_TARGET)/release/dlna-proxy.exe")
WINDOWS_CONFIG ?= $(shell wslpath -w "$(abspath $(CONFIG))")

# The release packages are built in a container, so that they need nothing but Podman or Docker.
CONTAINER ?= $(shell command -v podman || command -v docker)
RELEASE_IMAGE ?= dlna-proxy-release
RELEASE_BUILD = $(CONTAINER) run --rm --security-opt label=disable \
	-v "$(CURDIR):/src:ro" -v "$(CURDIR)/dist:/dist" -v dlna-proxy-release:/build -w /src \
	$(RELEASE_IMAGE) bash packaging/build.sh

build-linux:
	cargo build --locked --release --target $(LINUX_TARGET)

build-windows:
	cargo build --locked --release --features tray --target $(WINDOWS_TARGET)

windows-task:
	"$(WINDOWS_POWERSHELL)" -NoProfile -ExecutionPolicy Bypass -File "$(WINDOWS_INSTALLER)" -ExecutablePath "$(WINDOWS_EXECUTABLE)" -ConfigPath "$(WINDOWS_CONFIG)" -TaskName "$(TASK_NAME)" -Force

install-tray:
	cargo build --locked --release --features tray --bin dlna-proxy-tray
	install -Dm755 "$${CARGO_TARGET_DIR:-target}/release/dlna-proxy-tray" "$(HOME)/.local/bin/dlna-proxy-tray"
	install -Dm644 assets/dlna-proxy.svg "$(HOME)/.local/share/icons/hicolor/scalable/apps/dlna-proxy.svg"
	mkdir -p "$(HOME)/.local/share/applications"
	sed 's|^Exec=.*|Exec="$(HOME)/.local/bin/dlna-proxy-tray"|' assets/dlna-proxy-tray.desktop > "$(HOME)/.local/share/applications/dlna-proxy-tray.desktop"

# The Windows installer and the Linux AppImage of the desktop app, into dist/
release-image:
	$(CONTAINER) build -t $(RELEASE_IMAGE) -f packaging/Containerfile packaging
	mkdir -p dist

release-windows: release-image
	$(RELEASE_BUILD) windows

release-linux: release-image
	$(RELEASE_BUILD) linux