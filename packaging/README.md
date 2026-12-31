# Packages

| system | recipe | tested on |
| --- | --- | --- |
| Arch, CachyOS | `arch/PKGBUILD` from a release archive, `arch/git/PKGBUILD` from source | Arch, December 2026 |
| Fedora | `fedora/workspace-desktop.spec` | Fedora 44 |
| openSUSE Tumbleweed | the same RPM recipe | December 2026 |
| openSUSE Leap | the same RPM recipe | Leap 16.1 |
| Ubuntu, Mint, Debian | `debian/build-deb.sh` | Ubuntu 26.04, Linux Mint 27 and 22.3, Debian 13 |
| NixOS | `../flake.nix` and `nix/` | NixOS 26.11 in a virtual machine |

The openSUSE Build Service makes a repository of the packages for all but NixOS, see
[below](#for-a-build-service). No distribution has Workspace itself yet.

All recipes call `stage.sh`, which puts the same files in the same places:

| path | content |
| --- | --- |
| `/usr/lib/workspace` | programs and shell code |
| `/usr/lib/systemd/user` | the session's units |
| `/usr/bin/workspace-session` | started by the login screen |
| `/usr/share/applications` | Settings, Workspace Monitor, the hardware check, the tour and the setup |
| `/usr/share/wayland-sessions/workspace.desktop` | the entry on the login screen |
| `/etc/pam.d/workspace-lock` | who may unlock the screen, from `pam/` |

Nothing starts by itself. Log out and choose Workspace on the login screen.

## Together with an install from the repository

`desktop/session/install-systemd-session.sh` installs into the home folder. Such an
install wins over the package for that user, so a developer can keep both. To use
the package instead, remove the home install as described in
[Removal](../desktop/RUNNING-AS-A-SESSION.md#removal). Take the `root.conf` files under
`~/.config/systemd/user/workspace-*.service.d` away too. They also apply to the units
of the package and would send it to the removed files.

Both put the resolver, two polkit policies and the portal files in the same places under
`/usr`. pacman refuses to install over them and names the files. `pacman -U --overwrite`
with these names gives them to the package. RPM and dpkg take them over without a
question. Removing the package takes them from the home install too, so run
`install-systemd-session.sh` again afterwards.

## Removal

`resolver-off.sh` runs before a package is removed. It takes the DNS resolver of
Workspace out of the network profiles and then turns it off. If a profile or a connected
device can't change while the resolver is on, the package stays installed. On Arch a
pacman hook runs it, because pacman ignores a failed `pre_remove()`.

## Build

Build the seven crates in release mode, with Rust 1.92 or newer. On Debian 13 that is in the
packages `rustc-web` and `cargo-web`, and on Ubuntu 24.04 in `rustc-1.97` and `cargo-1.97`,
whose programs are in `/usr/lib/rust-1.97/bin`:

```sh
export CARGO_TARGET_DIR=$PWD/target
for crate in workspace-core workspace-voice workspace-scratch workspace-storage workspace-usage workspace-picker workspace-resolver; do
    cargo build --release --locked --manifest-path desktop/$crate/Cargo.toml
done
```

Then make the package for your system. A version is `1`, or `1-alpha` before that.
[docs/releases.md](../docs/releases.md) has the whole order. In the package it becomes
`1alpha` for pacman and `1~alpha` for RPM and dpkg, which sort them before `1`. The RPM
recipe has it in `upstream`, the one for Arch in `_version`.

Debian or Ubuntu, with `dpkg-dev`, `binutils`, and the libraries the programs use
installed:

```sh
packaging/debian/build-deb.sh 1-alpha dist --bin target/release
```

Neither has `xwayland-satellite`, the bridge for X11 apps. `build-xwayland-satellite.sh`
makes its package and names what it needs. Add it to the same release or repository:

```sh
packaging/debian/build-xwayland-satellite.sh dist
```

Ubuntu 24.04 and Linux Mint 22 lack more. `build-noble.sh` makes three packages for them:

- `workspace-gjs`. The gjs 1.80 of Ubuntu 24.04 stops timers and loses answers while it cleans
  up memory, so the bar freezes after a while. This is the same version with that bug fixed,
  in `/usr/lib/workspace/gjs`. Only Workspace uses it. The fixes are in `gjs-1.80.patch`.
- `libgtk4-layer-shell0` and `gir1.2-gtk4layershell-1.0`, which place the bar and the dock.

```sh
packaging/debian/build-noble.sh dist
```

Fedora or openSUSE. The first command makes a source archive that holds every
crate, so the second one needs no network. COPR and the openSUSE Build Service can
use the same two files.

```sh
packaging/source.sh 1-alpha "$(rpm --eval %_sourcedir)"
rpmbuild -bb packaging/fedora/workspace-desktop.spec
```

Fedora adds its version to the file name, openSUSE adds nothing. For a release, build with
`--define 'dist .tw'` on Tumbleweed and `--define 'dist .lp161'` on Leap 16.1, so that
the files have different names.

`rpmbuild --with prebuilt` builds nothing and takes the programs from the archive. The
one from `source.sh` has none, so use the archive of a release for this. Save
`workspace-v1-alpha-x86_64.tar.zst` as `workspace-v1-alpha.tar.zst` in the same folder.

openSUSE Leap has no `gtk4-layer-shell`. The source package from Tumbleweed builds
there without changes. Add its `libgtk4-layer-shell0` and
`typelib-1_0-Gtk4LayerShell-1_0` to the same release or repository.

Arch:

```sh
cd packaging/arch/git && makepkg -si
```

`arch/PKGBUILD` takes the archive of a release. Set `_version` to that release and run
`updpkgsums`, which puts the checksum in. Until then `makepkg` refuses the download.

A package runs only on systems whose C library is at least as new as the one it was
built with. Build on the oldest system you want to support.

### NixOS

```sh
nix build            # the package
nix flake check      # and a virtual machine that logs in and uses the desktop
```

The machine needs `/dev/kvm`. GitHub runs it for every pull request that changes the recipe
(`.github/workflows/nix-machine.yml`), so you do not have to.

NixOS has nothing in `/usr`. Workspace starts some programs by their fixed path, so that no
other program of the same name can take their place, and here the build gives it other
fixed paths. `nix/paths.nix` is the table. A program that Workspace needs gets its path in
`/nix/store`. An app that somebody may have installed gets `/run/current-system/sw`, and a
setuid program gets `/run/wrappers/bin`. Only root can write to these.

`nix/paths.py` puts them in, and stops the build when the code names a path in `/usr` or
`/bin` that the table does not know. If your change did that, add the path to `paths`, or
to `allow` with the reason why it can stay.

`nix/module.nix` does what a package cannot do on NixOS: the entry on the login screen,
the PAM file, `pkexec`, the portals and the system services. `/etc/systemd/system` is
read-only there, so Settings switches the DNS resolver on with the file
`/etc/workspace/resolver.on`, and the unit looks for it. The module leaves the network, the
sound server and the passwords to whatever the system already uses. The check `neighbours`
in `nix/test.nix` evaluates it next to GNOME, Plasma, Sway and PulseAudio.

An update gives everything a new path, but the Core only accepts callers of its own version.
So the start scripts that `nix/paths.nix` changes hand over to the version of the running
session until the next login.

`nix flake update` moves `flake.lock` to a newer nixpkgs.

## For a build service

The openSUSE Build Service compiles for Arch, Fedora, openSUSE, Debian and Ubuntu and
signs a repository for each, so new versions come with the updates of the system. It has no
network while it builds. This makes source packages that hold every crate:

```sh
packaging/obs/prepare.sh 1-alpha dist/obs
```

`dist/obs` gets four folders, one for each package of the project there. The service
takes the RPM recipe for Fedora and openSUSE, the `.dsc` for Debian and Ubuntu and the
`PKGBUILD` for Arch. For the repository `xUbuntu_24.04` it takes the `.dsc` with that name.
Build `xwayland-satellite` only for Debian and Ubuntu, `workspace-noble` only for Ubuntu 24.04,
and `gtk4-layer-shell` only for Leap. Arch has two packages with cargo, so the project there needs
`Prefer: rust` for Arch in its configuration. Debian 13 has Rust 1.85, but its packages
`rustc-web` and `cargo-web` are new enough, and the service picks them by itself.

Two files of one name with different contents break updates, because a mirror can still have
the old one and `apt` then refuses the package. So the repositories for Debian, Ubuntu and
Arch need `rebuild="local"` in the project, which stops the service from building the same
version again when a library changes. When the recipe of the X11 bridge changes, raise the
number at the end of `VERSION` in `debian/build-xwayland-satellite.sh`.

`arch/source-package.sh` and `debian/source-package.sh` make the parts for one system.

## Not supported

- The BSDs have no systemd and no logind, which start and watch the session.
- Debian 12 has a GTK that is too old. Workspace needs 4.14.
