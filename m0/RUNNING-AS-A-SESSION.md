# Running the Workspace shell

There are two ways to run the shell:

1. **Nested**, as a window inside an existing desktop session (what the dev box and the
   VM can do today; the supported path).
2. **As a real login session**, selectable in GDM/SDDM, drawing straight to the screen
   on a bare TTY via the-core's `--tty` (DRM/libseat) backend. **Experimental and not
   yet boot-validated end-to-end.** The session plumbing is wired (backend pick,
   deterministic socket, env propagation) but a real GDM/SDDM login has NOT been tested,
   and the TTY render path still lacks a mouse cursor, linux-dmabuf, and the shell
   chrome (overview/tab strips), so it is NOT daily-usable yet. See
   [§3](#3-booting-into-it-what-is-missing).

---

## 0. Getting the code onto the VM + one-shot setup

The repo is private, so a plain `git clone` on the VM needs auth. Easiest is a **shared
folder**. Mount this host repo into the VM (QEMU/virt-manager **virtio-fs**, or a
VirtualBox/VMware shared folder) so edits appear live with no re-sync. Then, in the VM,
run the setup script **once**:

```sh
cd /path/to/the/mounted/repo
./m0/vm-bootstrap.sh          # installs deps + rustup + builds the-core
```

`vm-bootstrap.sh` builds into a **VM-local** target dir (`~/.cache/workspace-target`),
NOT the repo's `target/`, which matters for a shared folder so the VM's Ubuntu build
doesn't clobber the host's Arch build. It prints the binary path; `dev-supervisor.sh`
honors the same `CARGO_TARGET_DIR`. After a code change on the host, just re-run
`cargo build` (or `vm-bootstrap.sh`) in the VM. No re-sync is needed.

(No shared folder? `rsync -a --exclude target ./ user@vm:/workspace/` from the host
re-syncs over SSH with no GitHub auth; or `gh auth login` on the VM then `gh repo clone`.)

The deps below are also needed for the **TTY/DRM backend** build: `libdrm-dev libgbm-dev
libinput-dev libseat-dev libudev-dev` (the bootstrap installs them). The manual steps:

## 1. Run it nested (works today, including in the VM)

the-core's only backend that draws today is `--winit`. It opens a window inside whatever
compositor is already running (your Ubuntu VM's default GNOME/KDE session). So in the VM:

```sh
# 1. Rust toolchain via rustup — NOT apt's `cargo`. the-core needs rustc 1.88+
#    (Cargo.toml `rust-version = "1.88"`); Ubuntu's apt rustc is far older (24.04 = 1.75)
#    and the build hard-refuses. rustup gives current stable.
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y   # then: source "$HOME/.cargo/env"

# 2. system deps. Note the package names are Debian/Ubuntu, NOT Arch:
#    - build-essential pkg-config : C toolchain + pkg-config (xkbcommon/-sys build scripts need them)
#    - gjs                        : runs the bar + launcher
#    - gir1.2-gtk-4.0             : GTK4 GObject-introspection TYPELIB (GJS `gi://Gtk` import; pulls libgtk-4-1)
#    - libgtk4-layer-shell0       : the layer-shell lib the supervisor LD_PRELOADs
#    - gir1.2-gtk4layershell-1.0  : its typelib (GJS `gi://Gtk4LayerShell` import)
#    - libwayland-dev libxkbcommon-dev : headers the Rust core builds against
#    - libpixman-1-dev                 : the software renderer (smithay renderer_pixman) links it
#    - libdrm/gbm/input/seat/udev-dev  : the TTY/DRM backend links these (always built in)
sudo apt install build-essential pkg-config gjs \
    gir1.2-gtk-4.0 libgtk4-layer-shell0 gir1.2-gtk4layershell-1.0 \
    libwayland-dev libxkbcommon-dev libpixman-1-dev \
    libdrm-dev libgbm-dev libinput-dev libseat-dev libudev-dev
# (On Ubuntu 24.04 LTS the two layer-shell packages may not be in the archive yet — if
#  apt can't find them, build gtk4-layer-shell from source: https://github.com/wmww/gtk4-layer-shell)

# 3. build
cd m0/the-core && cargo build && cd ..

# 4. boot the VM to its NORMAL desktop, open a terminal, and run the supervisor.
#    It builds, launches the Core (a nested window), then the bar + launcher inside it,
#    and keeps them alive.
./dev-supervisor.sh   # binds theshell-0 nested / wayland-0 on TTY; THESHELL_WAYLAND_DISPLAY overrides
```

A window opens running the shell. Everything works there: tiling, the bar, `Super+Space`
launcher, hot-reloaded extensions. This is the only supported way to run it right now,
and it's enough to develop and demo on the VM. It is *not* "booting into it". You're
running it on top of the VM's existing desktop.

---

## 2. How a Wayland session is registered (the GDM/SDDM mechanics)

Both **GDM** and **SDDM** (and most others) discover Wayland sessions the same way. They
read `*.desktop` files from **`/usr/share/wayland-sessions/`**. Each describes one entry
in the login screen's session picker. KDE's SDDM uses the exact same directory and
format, so there is nothing KDE-specific to do.

A session entry looks like [`session/theshell.desktop`](session/theshell.desktop):

```ini
[Desktop Entry]
Name=Workspace Shell
Comment=From-scratch Wayland desktop shell
Exec=/usr/local/bin/theshell-session
Type=Application
DesktopNames=Workspace
```

`Exec=` points at a launcher script ([`session/theshell-session.sh`](session/theshell-session.sh))
that sets up the session environment and then execs the compositor. Install both with
[`session/install-session.sh`](session/install-session.sh):

```sh
./session/install-session.sh   # installs a THESHELL_HOME-baked wrapper + the .desktop
# log out → the login screen's session menu (gear icon) now lists "Workspace Shell"
```

(The wrapper is needed because `Exec=` can't carry environment. It exports
`THESHELL_HOME` pointing at this checkout so the session script finds the supervisor
and components. Re-run the installer after moving the repo.)

That's the whole registration. The catch is what `theshell-session` execs, covered in §3.

---

## 3. Booting into it: what is missing

When GDM hands control to the session script, **there is no compositor running**. The
script *is* the compositor, and it must drive the GPU and inputs directly. The plumbing
for this now exists:

- `theshell-session.sh` auto-picks the backend: no host display → `THESHELL_BACKEND=tty`.
- `dev-supervisor.sh` runs `the-core --tty`, tells it which socket to bind
  (`THESHELL_BIND_SOCKET`, so clients and the Core always agree on the name), and, once
  the Core is up, publishes `WAYLAND_DISPLAY` & friends to D-Bus-activated services and
  the systemd user manager (`dbus-update-activation-environment --systemd`).

The udev/DRM backend itself (libseat, udev, GBM/DrmCompositor, libinput, VT-switch) is
staged in and renders real frames per VM logs. What still blocks daily use:

| Gap | Impact |
|---|---|
| **No cursor rendered** on the DRM path | pointer is invisible |
| **No `zwp_linux_dmabuf_v1`** | browsers / GL apps can't use GPU buffers |
| **Shell chrome is winit-only** | overview, tab strips, drop pill don't draw on TTY |
| **Screenshot/screencopy hooks winit-only** | no capture on TTY |
| Pointer clamped to output 0; no connector hotplug | multi-monitor broken |
| No lock screen / idle / XWayland | long tail |

Once those land, the `.desktop` above boots straight into the shell.

---

## TL;DR

- **VM today:** boot to the normal desktop and run `./dev-supervisor.sh`; the shell runs nested.
- **Boot into it (GDM/SDDM):** register `session/theshell.desktop` (mechanics above) and
  the session starts on `--tty`, but it's experimental until the TTY render gaps in §3
  close (cursor, dmabuf, chrome).
- **Update an installed session:** `workspace-update` (installed by
  `session/install-systemd-session.sh`) rebuilds the recorded checkout, reinstalls,
  restarts the GJS components that changed, and asks for sudo only when a root-owned
  file differs. It tells you when the compositor changed; logging out is yours to do.
