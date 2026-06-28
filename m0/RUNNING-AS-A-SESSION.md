# Running the Workspace shell

There are two ways to run the shell, and right now only the first one works:

1. **Nested** — as a window inside an existing desktop session (what the dev box and the
   VM can do today).
2. **As a real login session** — selectable in GDM/SDDM, drawing straight to the screen
   on a bare TTY. **This does not work yet** — it needs a DRM/KMS backend the-core does
   not have. See [§3](#3-booting-into-it-what-is-missing).

---

## 0. Getting the code onto the VM + one-shot setup

The repo is private, so a plain `git clone` on the VM needs auth. Easiest is a **shared
folder**: mount this host repo into the VM (QEMU/virt-manager **virtio-fs**, or a
VirtualBox/VMware shared folder) so edits appear live with no re-sync. Then, in the VM,
run the setup script **once**:

```sh
cd /path/to/the/mounted/repo
./m0/vm-bootstrap.sh          # installs deps + rustup + builds the-core
```

`vm-bootstrap.sh` builds into a **VM-local** target dir (`~/.cache/workspace-target`),
NOT the repo's `target/` — important for a shared folder, so the VM's Ubuntu build
doesn't clobber the host's Arch build. It prints the binary path; `dev-supervisor.sh`
honors the same `CARGO_TARGET_DIR`. After a code change on the host, just re-run
`cargo build` (or `vm-bootstrap.sh`) in the VM — no re-sync.

(No shared folder? `rsync -a --exclude target ./ user@vm:/workspace/` from the host
re-syncs over SSH with no GitHub auth; or `gh auth login` on the VM then `gh repo clone`.)

The deps below are also needed for the **TTY/DRM backend** build: `libdrm-dev libgbm-dev
libinput-dev libseat-dev libudev-dev` (the bootstrap installs them). The manual steps:

## 1. Run it nested (works today, including in the VM)

the-core's only backend that draws today is `--winit`: it opens a window inside whatever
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
THESHELL_WAYLAND_DISPLAY=wayland-1 ./dev-supervisor.sh
```

A window opens running the shell. Everything works there: tiling, the bar, `Super+Space`
launcher, hot-reloaded extensions. This is the only supported way to run it right now,
and it's enough to develop and demo on the VM. It is *not* "booting into it" — you're
running it on top of the VM's existing desktop.

---

## 2. How a Wayland session is registered (the GDM/SDDM mechanics)

Both **GDM** and **SDDM** (and most others) discover Wayland sessions the same way: they
read `*.desktop` files from **`/usr/share/wayland-sessions/`**. Each describes one entry
in the login screen's session picker. KDE's SDDM uses the exact same directory and
format — there is nothing KDE-specific to do.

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
that sets up the session environment and then execs the compositor. Install both:

```sh
sudo install -Dm755 session/theshell-session.sh /usr/local/bin/theshell-session
sudo install -Dm644 session/theshell.desktop    /usr/share/wayland-sessions/theshell.desktop
# log out → the login screen's session menu (gear icon) now lists "Workspace Shell"
```

That's the whole registration. The catch is what `theshell-session` execs — see §3.

---

## 3. Booting into it: what is missing

When GDM hands control to the session script, **there is no compositor running** — the
script *is* the compositor, and it must drive the GPU and inputs directly. the-core
can't do that yet:

- `the-core --winit` needs a host compositor to open a window in. At the login handoff
  there isn't one, so winit has nothing to nest in and fails.
- Driving the display directly needs a **DRM/KMS backend**, which the-core does not have
  (`select_backend` in `the-core/src/lib.rs` accepts only `--winit`, or no argument, which
  defaults to winit — every other backend arg is rejected).

A real-session backend (smithay calls this the **udev/tty backend**, see its `anvil`
example) needs:

| Piece | Does what |
|---|---|
| **libseat** (or logind) | Get a seat + permission to open DRM/input devices without root |
| **udev** | Discover the GPU(s) and input devices, handle hotplug |
| **DRM/GBM/EGL** | Allocate scanout buffers and present frames to the monitor |
| **libinput** | Read keyboard/mouse/touch from the seat's devices |
| **VT handling** | Switch away/back (Ctrl+Alt+F-keys) without losing the GPU |

The good news: the per-frame render path (`render_output` + `OutputDamageTracker`) and
all the window/layout/input-routing logic are backend-agnostic and already done — a udev
backend reuses them unchanged. The new code is the device/seat/VT plumbing **plus** the
DRM presentation side (a GBM swapchain / `DrmCompositor`, atomic commits, vblank-driven
frame scheduling, hotplug) — real work, but none of it touches the shell's behaviour.

Once that backend exists, `the-core` gains a `--tty` flag (in progress), `theshell-session`
execs the supervisor with it, and the `.desktop` above boots straight into the shell.

**This is the next milestone for "boot into it."** It's sizeable and needs real
hardware/VM testing (seat + DRM behaviour differs between machines), so it's scoped as
its own effort rather than folded into a smaller change.

---

## TL;DR

- **VM today:** boot to the normal desktop, run `./dev-supervisor.sh` — shell runs nested.
- **Boot into it (GDM/SDDM):** register `session/theshell.desktop` (mechanics above), but
  it won't actually start until the-core gets a **DRM/udev backend** — the gating work.
