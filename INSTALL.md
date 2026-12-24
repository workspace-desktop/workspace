# Install Workspace

The package adds an entry to the login screen. It starts nothing by itself and changes
nothing in your current desktop. After installing, log out and choose Workspace.

Download the file for your system from the
[releases page](https://github.com/workspace-desktop/workspace/releases). `SHA256SUMS`
there has the checksums, and `sha256sum -c --ignore-missing SHA256SUMS` compares them.
There is no package repository yet, so a new version is a new download.

| system | command in the download folder |
| --- | --- |
| Arch, CachyOS | `sudo pacman -U ./workspace-desktop-*-x86_64.pkg.tar.zst` |
| Fedora 44 | `sudo dnf install ./workspace-desktop-*.fc44.x86_64.rpm` |
| openSUSE Tumbleweed | `sudo zypper install --allow-unsigned-rpm ./workspace-desktop-*.tw.x86_64.rpm` |
| openSUSE Leap 16.1 | `sudo zypper install --allow-unsigned-rpm ./*.lp161.x86_64.rpm`, with both files: Leap has no `gtk4-layer-shell` |
| Ubuntu 26.04 | `sudo apt install ./workspace-desktop_*_amd64.deb` |

Each was tested in a virtual machine. Arch is also in daily use.

Debian 13 has Rust 1.85 and Workspace needs 1.89, so there is no package. With a newer
Rust from [rustup.rs](https://rustup.rs) you can build it yourself.

NixOS keeps programs outside `/usr`. Workspace starts some of its programs by their fixed
path, so that no other program of the same name can take their place, and does not run
there yet. The BSDs have no systemd and no logind, which start and watch the session.

## Build it yourself

[packaging/README.md](packaging/README.md) lists the commands for each kind of package.
[RUNNING-AS-A-SESSION.md](desktop/RUNNING-AS-A-SESSION.md) describes an install into your
home folder instead.

## Extras

The package manager offers these. Without one, only the part in the table is missing.

| package | for |
| --- | --- |
| `xwayland-satellite`, Xwayland | X11 apps |
| `xdg-desktop-portal-wlr`, PipeWire, WirePlumber | screen sharing, sound |
| NetworkManager, BlueZ | network and Bluetooth settings |
| `bubblewrap` | desktop widgets |
| `ddcutil` | brightness of external screens |

## Go back

Log out and choose your old desktop. To remove Workspace, turn its DNS server off in
Settings first if you use it. Then remove the package `workspace-desktop`, for example
with `sudo pacman -Rs workspace-desktop`. Your settings stay in `~/.config/workspace`.
