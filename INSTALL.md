# Install Workspace

The package adds an entry to the login screen, and Workspace Settings, Workspace Monitor and
Hardware check to the app menu. It starts nothing by itself. After installing, log out and
choose Workspace. The [README](README.md#install) says which settings it shares with GNOME.
The settings that protect the desktop from a full memory start with the next restart of the
computer.

Run the commands for your system once. They add the package repository of Workspace, so
new versions come with the updates of your system. The
[install page](https://workspacedesktop.org/install) has the same commands with a button to
copy them, and [install.sh](https://workspacedesktop.org/install.sh) finds your system, shows
its commands and asks before it runs them.

Fedora 44:

```sh
sudo dnf config-manager addrepo --overwrite --from-repofile=https://workspacedesktop.org/packages/workspace-fedora.repo
sudo dnf install --refresh workspace-desktop filespace
```

openSUSE Tumbleweed, or Leap 16.1 with `workspace-leap.repo` in the first line:

```sh
sudo zypper addrepo https://workspacedesktop.org/packages/workspace-tumbleweed.repo
sudo zypper install workspace-desktop filespace
```

Ubuntu 26.04 and Linux Mint 27:

```sh
sudo wget -O /etc/apt/sources.list.d/workspace-desktop.sources https://workspacedesktop.org/packages/workspace-ubuntu.sources
sudo apt update
sudo apt install workspace-desktop filespace
```

Debian 13. If your account may not use `sudo`, become root with `su -` first and leave out
every `sudo`:

```sh
sudo wget -O /etc/apt/sources.list.d/workspace-desktop.sources https://workspacedesktop.org/packages/workspace-debian.sources
sudo apt update
sudo apt install workspace-desktop filespace
```

Arch and CachyOS:

```sh
curl -fsS https://workspacedesktop.org/packages/workspace.asc | sudo pacman-key --add -
sudo pacman-key --lsign-key 640851E3AA19FBF54DA4DFDF39A4B71B221B4E0B
grep -qxF "[workspace-desktop]" /etc/pacman.conf || printf "\n[workspace-desktop]\nServer = https://workspacedesktop.org/packages/arch\n" | sudo tee -a /etc/pacman.conf
sudo pacman -Syu workspace-desktop workspace-wallpapers filespace
```

`filespace` is [our file manager](https://workspacedesktop.org/filespace). It is a package of its
own, so leave it out if you do not want it. `workspace-wallpapers` has the photos. dnf, zypper and
apt install it with Workspace by default, and you can remove it.

The installer from the website leaves the file manager out with `--no-apps`:

```sh
curl -fsSL https://workspacedesktop.org/install.sh | sh -s -- --no-apps
```

dnf and zypper show the key that signs the packages and ask if you trust it. It is
`6408 51E3 AA19 FBF5 4DA4 DFDF 39A4 B71B 221B 4E0B`. The
[openSUSE Build Service](https://build.opensuse.org) compiles the packages from the source
code and signs them. Each is tried in a virtual machine before a release. Arch is also in
daily use.

Ubuntu and Debian have no `xwayland-satellite`, which X11 apps need, and Leap has no
`gtk4-layer-shell`, so their repositories have these too.

Linux Mint 27 uses the package for Ubuntu 26.04. The Debian Edition 7 of Mint is based on
Debian 13 and should be able to use its package, but we have not tried it. Ubuntu 24.04,
Mint 22 and Debian 12 are too old for Workspace.

The BSDs have no systemd and no logind, which start and watch the session.

## NixOS

You need NixOS 26.11 or newer and a configuration with a `flake.nix`. Add Workspace to it,
with the name of your computer for `mycomputer`:

```nix
{
  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-26.11";
  inputs.workspace.url = "github:workspace-desktop/workspace/main";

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

Then run `sudo nixos-rebuild switch`. It looks for the flake in `/etc/nixos`. For another
folder, add `--flake /path/to/folder#mycomputer`. Restart the computer once, because GDM
shows a new desktop only after that, and choose Workspace on the login screen.

The module adds no login screen, so keep the one you have. It switches on what the table
under "Extras" lists, except `ddcutil` and NetworkManager. The network pages in Settings
need `networking.networkmanager.enable = true;`, which most configurations already have.
There is no binary cache yet, so your computer builds Workspace itself.

The photos come with the module. `programs.workspace-desktop.wallpapers = false;` leaves them out.

Our file manager has a flake of its own. `nix run github:workspace-desktop/filespace` starts it.

To update, run `nix flake update` in the folder of your configuration and
`sudo nixos-rebuild switch` again. The update is complete after your next login. Until then
the session you are in stays on the old version. After you change to a new release of NixOS,
restart the computer right away, because the lock screen of the old session may not know your
password any more.

Before you take the module out again, turn off the DNS server of Workspace in Settings.
Otherwise your network keeps asking a server that is gone.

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
| Arch, CachyOS | `sudo pacman -Rs workspace-desktop` |
| Fedora | `sudo dnf remove workspace-desktop` |
| openSUSE | `sudo zypper remove workspace-desktop` |
| Debian, Ubuntu, Linux Mint | `sudo apt remove workspace-desktop` |
| NixOS | take the module out of your configuration, run `sudo nixos-rebuild switch`, then restart |

Restart the computer afterwards on every system. Until then the settings that protect the
desktop from a full memory stay active.

Until then GDM, the login screen of GNOME, still lists Workspace on NixOS. Choosing it
leads back to the login screen.

The photos and the file manager are packages of their own. The same command with
`workspace-wallpapers` or `filespace` removes them.

On Arch, a package you made with `packaging/arch/git` is called `workspace-desktop-git`, and
one from the archive of a release `workspace-desktop-bin`. On Debian, Ubuntu and
Mint, `sudo apt remove xwayland-satellite` removes the bridge for X11 apps too. On Leap, the
two extra packages are `libgtk4-layer-shell0` and `typelib-1_0-Gtk4LayerShell-1_0`.

To take out the repository, delete `/etc/yum.repos.d/workspace-fedora.repo` on Fedora,
`/etc/apt/sources.list.d/workspace-desktop.sources` on Debian, Ubuntu and Mint, or the lines
of `[workspace-desktop]` in `/etc/pacman.conf` on Arch. On openSUSE, run
`sudo zypper removerepo workspace-desktop`. On Arch, also take the key out again with
`sudo pacman-key --delete 640851E3AA19FBF54DA4DFDF39A4B71B221B4E0B`.

Your settings stay in `~/.config/workspace`, logs and snapshots in
`~/.local/state/workspace`, extensions and other downloads in `~/.local/share/workspace`,
and a cache in `~/.cache/workspace` and `~/.cache/workspace-storage-*.json`.
