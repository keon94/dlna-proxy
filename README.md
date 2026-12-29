# dlna-proxy

This is a fork of [Nic0w/dlnaproxy](https://github.com/Nic0w/dlnaproxy).

`dlna-proxy` enables the use of a DLNA server (e.g., MiniDLNA or [DMS](https://github.com/anacrolix/dms)) past the local network boundary.

## Use case

Let's say you're hosting a media library on a remote server. It might be because that remote server has more bandwidth, more storage, or both. It can also be your self-hosted NAS that you are trying to access from a remote location.

If you're able to connect to that server, either through a VPN or because the machine is routed directly on the Internet, `dlna-proxy` will attempt to connect to that server and if successful, it will announce it on your current LAN as if that server were there.

```
          Network boundary                 +------------------+
                ++          connect back   |                  |
     +----------++-------------------------+       you        |
     |          ||                         |                  |
     |          ||                         +---^--------------+
+----v-----+    ||   +------------+            |
| Remote   |    ||   |            +------------+
| DLNA     <----++---+ dlna-proxy |    broadcast
| Server   | fetch info           |
|          |    ++   |            |
+----------+    ||   +------------+
                ||
                ||
                ++
```

## How it works

`dlna-proxy` operates in two modes:

### Basic mode (SSDP broadcasting only)

In basic mode, `dlna-proxy` periodically fetches the device description from the remote DLNA server and broadcasts SSDP `alive` messages on the local network. This announces the remote server's presence to local DLNA clients. Clients must be able to reach the remote server directly to stream content.

### Proxy mode (with `-p` option)

When the `-p` option is specified, `dlna-proxy` also starts a local TCP proxy. This mode is essential when the remote server is not directly reachable from clients (e.g., behind a VPN that only the proxy host can access).

The TCP proxy does more than simple port forwarding - it acts as an **HTTP-aware intercepting proxy** that:

1. **Forwards client requests** to the remote DLNA server, unchanged unless HTTPS or `allow_path` is in use
2. **Intercepts HTTP responses** from the server
3. **Rewrites URLs in response bodies** on the fly, replacing the remote server's address with the local proxy address
4. **Adjusts Content-Length headers** when URL rewriting changes the response size

This URL rewriting is critical because DLNA servers embed their own URLs in XML descriptions, content directories, and other responses. Without rewriting, clients would receive URLs pointing to the unreachable remote server and fail to load content.

## Installation

### Docker (recommended)

```bash
docker run --network host ghcr.io/fenio/dlna-proxy:main \
  -u http://REMOTE_SERVER:PORT/rootDesc.xml -vv
```

### Binary

Download the latest binary from [Releases](https://github.com/fenio/dlna-proxy/releases) for your platform:

- **Linux**: x86_64, ARM64, ARMv7, MIPS, MIPSel
- **Windows**: x86, x86_64
- **macOS**: Intel (x86_64), Apple Silicon (ARM64)

Or build from source:

```bash
make build-linux
```

`make build-windows` cross-builds the 64-bit Windows GNU executables, including the [desktop app](#desktop-app). Run `make windows-task` separately to register or update the Windows scheduled task for that executable. Task registration expects a local `config.toml`; from WSL, it invokes Windows PowerShell. You can set `WINDOWS_TARGET`, `CONFIG`, or `TASK_NAME` to override the defaults.

## Desktop app

`dlna-proxy-tray` is the same proxy for Windows and Linux desktops, with a tray icon and a window for its settings. The icon is green while the server is being announced, yellow while something is missing (such as the network or the server), and gray when stopped.

- Click the icon to open the window. Its menu starts, stops and quits.
- Saved settings apply at once. That interrupts what is playing, unless only the log level changed.
- Closing the window keeps the proxy running. Starting the app again brings the window back.
- **Start when I sign in** adds it to your own startup programs, without administrator rights.

Settings are kept in a [config file](#config-file), whose comments and layout stay as they are. The log, `dlna-proxy.log`, is next to it. Pass `--config FILE` to use another file, and `--background` to start without the window.

| | Settings |
|---|---|
| Windows | `%APPDATA%\dlna-proxy\config.toml` |
| Linux | `~/.config/dlna-proxy/config.toml` |

GNOME needs an extension to show tray icons, such as AppIndicator. Without one, open the window from the app menu.

A firewall has to let your local network reach UDP port 1900 and the port you chose.

### Installing

Download it from the [releases of this fork](https://github.com/keon94/dlna-proxy/releases), for 64-bit x86 computers:

- **Windows**: the `.msi` installs it for your user, without administrator rights, and opens it. A newer `.msi` replaces it and keeps your settings. The installer is not signed, so Windows may warn about it.
- **Linux**: make the `.AppImage` executable and start it. It needs glibc 2.35 or newer (Ubuntu 22.04, Debian 12, Fedora 36), fontconfig, and a desktop with Wayland or X11.

Or build it yourself:

```bash
make build-windows   # dlna-proxy-tray.exe, from Linux or WSL
make install-tray    # builds for this Linux user: ~/.local/bin and the app menu
```

### Building the release packages

Both run in a container and need only Podman or Docker. The packages end up in `dist/`.

```bash
make release-windows   # dlna-proxy-VERSION-windows-x86_64.msi
make release-linux     # dlna-proxy-VERSION-linux-x86_64.AppImage
```

## Usage

### Command line

```bash
dlna-proxy -u http://192.168.1.100:8200/rootDesc.xml -vv
```

### With TCP proxy

If the remote DLNA server is not directly accessible from clients on your LAN, use the proxy option:

```bash
dlna-proxy -u http://REMOTE_SERVER:8200/rootDesc.xml -p LOCAL_IP:8200 -vv
```

This binds a local TCP proxy that forwards connections to the remote server. The proxy intercepts HTTP responses and **rewrites URLs on the fly**, replacing references to the remote server with the local proxy address. This ensures that DLNA clients receive URLs they can actually reach, even when the original server URLs in XML descriptions and other responses would be inaccessible from the client's network.

When `-p` names a concrete IPv4 address, SSDP joins and sends multicast on that address's interface. Without one, SSDP uses the operating system's default multicast interface. On Linux and Android, `--iface` overrides this selection by binding the sockets to a device. Windows does not support `--iface`; use a concrete IPv4 `-p` address there.

On Windows, the UDP 1900 listener enables address reuse before binding and receives multicast M-SEARCH requests. Announcements and unicast M-SEARCH responses use a separate ephemeral socket, so the proxy does not need exclusive ownership of UDP 1900. To verify coexistence on a Windows host, check that SSDP Discovery and UPnP Device Host are running, record the devices found by Windows' UPnP Device Finder, run the proxy, and repeat the search. The previously found devices should remain discoverable while the proxied server also appears. This requires live Windows and LAN testing; a successful cross build alone does not verify coexistence.

```powershell
Get-Service SSDPSRV,upnphost
$finder = New-Object -ComObject UPnP.UPnPDeviceFinder
$finder.FindByType('upnp:rootdevice', 0) | Select-Object FriendlyName,UniqueDeviceName
```

### Follow the LAN address

With `auto:PORT` instead of an IP address, `dlna-proxy` finds this machine's address on the local network by itself:

```bash
dlna-proxy -u http://REMOTE_SERVER:8200/rootDesc.xml -p auto:8200 -vv
```

It picks an Ethernet or Wi-Fi adapter that has a gateway, which leaves out VPN tunnels and the internal networks of WSL, Hyper-V and Docker. When the operating system reports that the address changed, the proxy and the announcements move to the new one. Without a network, it waits for one. If the machine is on several networks at once, name the address yourself.

### HTTPS servers

The description URL can use `https://`. Clients still talk plain HTTP to `dlna-proxy` in proxy mode, and `dlna-proxy` talks HTTPS to the server:

```bash
dlna-proxy -u https://media.example.com/dlna/description.xml -p auto:8200 --allow-path /dlna/ -vv
```

The server's certificate must be valid and issued by a public certificate authority; self-signed certificates are refused. In proxy mode, requests carry the server's own host name, and both `http://` and `https://` links to it are rewritten, so it works with a name-based reverse proxy.

Everything that host serves becomes reachable from your LAN through `dlna-proxy`. If it hosts more than the DLNA server, limit the proxy to the right path with `--allow-path`.

### Change the announced name

In proxy mode, you can change the name that clients display for the server (the `friendlyName` from its device description). This is handy when the same server is also known on another network, or you want to tell it apart:

```bash
# Append text: "wdtvlivehub" becomes "wdtvlivehub (DadHouse)"
dlna-proxy -u http://REMOTE_SERVER:8200/rootDesc.xml -p LOCAL_IP:8200 -s "(DadHouse)"

# Replace the name entirely
dlna-proxy -u http://REMOTE_SERVER:8200/rootDesc.xml -p LOCAL_IP:8200 -n "Dad's media"
```

This requires `-p`, because clients only fetch the description through dlna-proxy in proxy mode. `-n` and `-s` cannot be combined. Some clients cache device names, so the new name may take a while to show up.

### Wait for server availability

If the remote server might not be available immediately (e.g., VPN not yet connected at boot), use the wait option:

```bash
dlna-proxy -u http://REMOTE_SERVER:8200/rootDesc.xml -w -vv
```

This will retry connecting every 30 seconds until the server becomes available. You can specify a custom retry interval:

```bash
dlna-proxy -u http://REMOTE_SERVER:8200/rootDesc.xml -w 10 -vv
```

### All options

```
Options:
  -c, --config </path/to/config.conf>  TOML config file
  -u, --description-url <URL>          URL pointing to the remote DLNA server's root XML description
  -d, --interval <DURATION>            Interval at which we will check the remote server's presence
                                       and broadcast on its behalf, in seconds (default: 895)
  -p, --proxy <IP:PORT|auto:PORT>      Address where to bind proxy. "auto:PORT" uses this machine's
                                       LAN address and follows it when it changes
      --allow-path <PREFIX>            Only relay requests for paths starting with this prefix
                                       (requires --proxy)
  -i, --iface <IFACE>                  Network interface on which to broadcast (Linux/Android only; requires root or CAP_NET_RAW)
  -w, --wait [<SECONDS>]               Wait for remote server to become available at startup.
                                       Retries every SECONDS (default: 30)
      --connect-timeout <SECONDS>      HTTP connect timeout for fetching XML description (default: 2)
      --proxy-timeout <SECONDS>        TCP connect timeout for proxy connections to origin (default: 10)
      --stream-timeout <SECONDS>       TCP read/write timeout for active proxy streams (default: 300)
  -n, --name <NAME>                    Replace the server's announced name (requires --proxy)
  -s, --name-suffix <TEXT>             Append text to the server's announced name (requires --proxy)
  -v, --verbose...                     Verbosity level (-v = info, -vv = debug, -vvv = trace)
  -h, --help                           Print help
  -V, --version                        Print version
```

### Config file

Instead of command line arguments, you can use a TOML config file:

```bash
dlna-proxy -c /path/to/config.toml
```

### Windows scheduled task

This runs the command line version in the background. The [desktop app](#desktop-app) is easier to set up; don't use both at once, as they would compete for the port.

The Windows installer registers a task that starts one minute after sign-in. To build and register the task against the executable, first copy `config.toml.example` to `config.toml` and edit its values, then run `make build-windows` followed by `make windows-task` from WSL. The task command updates the existing `DLNA Proxy` task to use the executable. Windows appends logs to `dlna-proxy.log` beside the executable, under `target/x86_64-pc-windows-gnu/release/` for the default build. Set `verbose = 1` in the config to include informational status messages. Use the same config keys as on Linux. Do not set `iface` on Windows; the `proxy` address (a concrete IPv4 address or `auto:PORT`) selects the SSDP interface.

To register manually from PowerShell instead:

```powershell
Copy-Item .\config.toml.example .\config.toml
# Edit config.toml before installing the task.
.\dlnaproxy.wintask.ps1
Start-ScheduledTask -TaskName 'DLNA Proxy'
Get-ScheduledTask -TaskName 'DLNA Proxy'
Stop-ScheduledTask -TaskName 'DLNA Proxy'
```

The installer defaults to `config.toml` and `target\x86_64-pc-windows-gnu\release\dlna-proxy.exe`, both relative to the script directory. Pass `-ConfigPath` and `-ExecutablePath` only when using different locations.

The task runs as the user who installs it, even when that user is signed out, and does not store a password. Keep the executable and config on local disks at their registered paths; this passwordless task account cannot use authenticated network shares. Run the installer with a different task name if you need a second instance. To remove the task, run `Unregister-ScheduledTask -TaskName 'DLNA Proxy'`. Run the executable directly with `-c` when you need its console logs.

Example config (`config.toml.example`):

```toml
# URL pointing to the remote DLNA server's root XML description (required)
description_url = "http://192.168.1.100:8200/rootDesc.xml"

# Interval (in seconds) at which we broadcast ssdp:alive on behalf of the remote server
# Default: 895
period = 895

# Local IP:PORT where to bind the TCP proxy
# When set, dlna-proxy will proxy TCP connections to the remote DLNA server
# and rewrite the description_url to point to this proxy address
# Use "auto:PORT" to bind to this machine's LAN address and follow it when it changes
# Optional - if not set, no proxy is started
#proxy = "192.168.1.50:8200"
#proxy = "auto:8200"

# Only relay requests for paths starting with this prefix
# Recommended when the remote host serves more than the DLNA server
# Only applies when proxy is enabled
#allow_path = "/dlna/"

# Linux/Android device override for SSDP multicast (not supported on Windows)
# Requires root or CAP_NET_RAW capability
# With no override, a concrete IPv4 proxy address selects the multicast interface
#iface = "eth0"

# Wait for remote server to become available at startup
# Value is the retry interval in seconds
# Optional - if not set, dlna-proxy will exit if the server is unavailable at startup
#wait = 30

# HTTP connect timeout (in seconds) for fetching XML description from remote server
# Default: 2
#connect_timeout = 2

# TCP connect timeout (in seconds) for proxy connections to origin server
# Only applies when proxy is enabled
# Default: 10
#proxy_timeout = 10

# TCP read/write timeout (in seconds) for active proxy streams
# Only applies when proxy is enabled
# Default: 300 (5 minutes)
#stream_timeout = 300

# Replace the server's announced name (friendlyName)
# Only applies when proxy is enabled; cannot be combined with name_suffix
#name = "Dad's media"

# Append text to the server's announced name, e.g. "wdtvlivehub (DadHouse)"
# Only applies when proxy is enabled; cannot be combined with name
#name_suffix = "(DadHouse)"

# Verbosity level:
#   0 = Warn (default)
#   1 = Info
#   2 = Debug
#   3+ = Trace
verbose = 1
```

## Docker

### Pull the image

```bash
docker pull ghcr.io/fenio/dlna-proxy:main
```

### Run with command line arguments

```bash
docker run --network host ghcr.io/fenio/dlna-proxy:main \
  -u http://192.168.1.100:8200/rootDesc.xml \
  -p 192.168.1.50:8200 \
  -d 30 \
  -i eth0 \
  -vv
```

### Run with config file

```bash
docker run --network host \
  -v /path/to/config.toml:/config.toml \
  ghcr.io/fenio/dlna-proxy:main -c /config.toml
```

### Docker Compose

```yaml
services:
  dlna-proxy:
    image: ghcr.io/fenio/dlna-proxy:main
    network_mode: host
    restart: unless-stopped
    command: -u http://192.168.1.100:8200/rootDesc.xml -vv
```

### Notes

- `--network host` is required for SSDP multicast to work properly
- If using `-i` (interface binding), add `--cap-add=NET_RAW` or run privileged

## Home Assistant Add-on

`dlna-proxy` is also available as a Home Assistant add-on. Visit the [ha-addons repository](https://github.com/fenio/ha-addons) for installation instructions.

## Building

### Native build

```bash
cargo build --release
```

### Cross-compile for Linux (static binary)

```bash
# For x86_64
rustup target add x86_64-unknown-linux-musl
cargo build --release --target x86_64-unknown-linux-musl

# For ARM64
rustup target add aarch64-unknown-linux-musl
cargo build --release --target aarch64-unknown-linux-musl
```

### Cross-compile for Windows

```bash
# For 64-bit Windows
rustup target add x86_64-pc-windows-gnu
cargo build --release --target x86_64-pc-windows-gnu

# For 32-bit Windows
rustup target add i686-pc-windows-gnu
cargo build --release --target i686-pc-windows-gnu
```

### Build for macOS

```bash
# For Intel Macs
rustup target add x86_64-apple-darwin
cargo build --release --target x86_64-apple-darwin

# For Apple Silicon (M1/M2/M3)
rustup target add aarch64-apple-darwin
cargo build --release --target aarch64-apple-darwin
```

## License

See [LICENSE](LICENSE) file.
