# Install Workspace

The package adds an entry to the login screen, and Workspace Settings, Workspace Monitor and
Hardware check to the app menu. It starts nothing by itself. After installing, log out and
choose Workspace. The [README](README.md#install) says which settings it shares with GNOME.

Download the file for your system from the
[releases page](https://github.com/workspace-desktop/workspace/releases). `SHA256SUMS`
there has the checksums, and `sha256sum -c --ignore-missing SHA256SUMS` compares them.
There is no package repository yet, so a new version is a new download.

| system | command in the download folder |
| --- | --- |
| Arch, CachyOS | `sudo pacman -U ./workspace-desktop-*-x86_64.pkg.tar.zst` |
| Fedora 44 | `sudo dnf install ./workspace-desktop-*.fc44.x86_64.rpm` |
| openSUSE Tumbleweed | `sudo zypper install --allow-unsigned-rpm ./workspace-desktop-*.tw.x86_64.rpm` |
| openSUSE Leap 16.1 | three files, see below |
| Ubuntu 26.04 | `sudo apt install ./workspace-desktop_*_amd64.deb ./xwayland-satellite_*_amd64.deb` |

Each package is tried in a virtual machine before a release. Arch is also in daily use.

Leap has no `gtk4-layer-shell`, so its two packages are on the releases page too. Download
all three files and install them together:

```sh
sudo zypper install --allow-unsigned-rpm ./workspace-desktop-*.lp161.x86_64.rpm \
    ./libgtk4-layer-shell0-*.rpm ./typelib-1_0-Gtk4LayerShell-*.rpm
```

Ubuntu has no `xwayland-satellite`, which X11 apps need, so its package is on the releases
page too.

Debian 13 has Rust 1.85 and Workspace needs 1.89, so there is no package. With a newer
Rust from [rustup.rs](https://rustup.rs) you can build it yourself.

The BSDs have no systemd and no logind, which start and watch the session.

## NixOS

You need NixOS 26.11 or newer and a configuration with a `flake.nix`. Add Workspace to it,
with the name of your computer for `mycomputer`:

```nix
{
  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-26.11";
  inputs.workspace.url = "github:workspace-desktop/workspace";

  outputs = { nixpkgs, workspace, ... }: {
    nixosConfigurations.mycomputer = nixpkgs.lib.nixosSystem {
      modules = [
        ./configuration.nix
        workspace.nixosModules.default
        { programs.workspace-desktop.enable = true; }
      ];
    };
  };
}
```

Then run `sudo nixos-rebuild switch`, log out and choose Workspace. The module adds no login
screen, so keep the one you have. It does switch on what the table under "Extras" lists,
except `ddcutil`. There is no binary cache yet, so your computer builds Workspace itself.

To update, run `nix flake update` in the folder of your configuration and
`sudo nixos-rebuild switch` again. The session you are in stays on the old version until
you log out.

In Settings, the Storage page shows where `/tmp` is but cannot move it, because your
configuration sets that.

## Build it yourself

[packaging/README.md](packaging/README.md) lists the commands for each kind of package.
[RUNNING-AS-A-SESSION.md](desktop/RUNNING-AS-A-SESSION.md) describes an install into your
home folder instead.

## Extras

Workspace starts without these. Without one, only the part in the table is missing.

| package | for |
| --- | --- |
| `xwayland-satellite`, Xwayland | X11 apps |
| `xdg-desktop-portal-wlr`, PipeWire | screen sharing |
| PipeWire with `pipewire-pulse`, WirePlumber | sound |
| the GStreamer plugins "good" and "bad" | screen recording |
| NetworkManager, BlueZ | network and Bluetooth settings |
| `bubblewrap` | desktop widgets, and the apps Voice opens for itself |
| `bsdtar` | extensions from the internet |
| Python 3 | emptying old trash, passwords and account pictures, GitHub runners |
| `openssl` | adding a user in Settings |
| `ddcutil` | brightness of external screens |
| `eglinfo` | whether the graphics card or the processor draws, in the Hardware check |

dnf, zypper and apt install them with Workspace, except `ddcutil`. pacman does not install
them. It lists them with their Arch names after the installation. PipeWire itself comes
with the package, and every Arch system has `openssl`.

## Go back

First undo three things in Settings, if you use them. Turn off the DNS server of Workspace.
Turn off the styles under "Other apps" on the Appearance page, otherwise your apps keep
them. Stop and remove the GitHub runners, because their services need the package. Then log
out and choose your old desktop. To remove Workspace, remove its package:

| system | command |
| --- | --- |
| Arch, CachyOS | `sudo pacman -Rs workspace-desktop-bin` |
| Fedora | `sudo dnf remove workspace-desktop` |
| openSUSE | `sudo zypper remove workspace-desktop` |
| Ubuntu | `sudo apt remove workspace-desktop` |
| NixOS | take the module out of your configuration, then `sudo nixos-rebuild switch` |

A package you built from source on Arch is called `workspace-desktop-git`. On Ubuntu,
`sudo apt remove xwayland-satellite` removes the bridge for X11 apps too. On Leap, the two
extra packages are `libgtk4-layer-shell0` and `typelib-1_0-Gtk4LayerShell-1_0`.

Your settings stay in `~/.config/workspace`, logs and snapshots in
`~/.local/state/workspace`, extensions and other downloads in `~/.local/share/workspace`,
and a cache in `~/.cache/workspace` and `~/.cache/workspace-storage-*.json`.
