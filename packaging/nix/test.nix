# `nix flake check` starts a NixOS machine, logs in from the login screen and uses the
# desktop. It has no graphics card, so Mesa draws with the processor (llvmpipe).
{ pkgs, module }:

let
  user = "alice";
  password = "correct horse";

  # Asks the portal as an app does, for a screenshot, a screencast or a file.
  portalAsk =
    pkgs.writers.writePython3Bin "portal-ask"
      {
        libraries = p: [
          p.dbus-python
          p.pygobject3
        ];
      }
      ''
        import sys

        import dbus
        from dbus.mainloop.glib import DBusGMainLoop
        from gi.repository import GLib

        DBusGMainLoop(set_as_default=True)
        bus = dbus.SessionBus()
        loop = GLib.MainLoop()


        def answer(code, results):
            answers.append((code, results))
            loop.quit()


        def ask(interface, method, *args):
            getattr(desktop, method)(*args, dbus_interface=PORTAL + interface)
            GLib.timeout_add_seconds(60, loop.quit)
            loop.run()
            code, results = answers.pop()
            if code:
                sys.exit(f"refused with {code}")
            return results


        PORTAL = "org.freedesktop.portal."
        answers = []
        bus.add_signal_receiver(answer, "Response", PORTAL + "Request")
        desktop = bus.get_object(PORTAL + "Desktop",
                                 "/org/freedesktop/portal/desktop")
        if sys.argv[1] == "screenshot":
            options = {"interactive": False}
            print(ask("Screenshot", "Screenshot", "", options)["uri"])
        elif sys.argv[1] == "file":
            nothing = dbus.Dictionary(signature="sv")
            print(ask("FileChooser", "OpenFile", "", "Open", nothing)["uris"][0])
        else:
            options = {"session_handle_token": "test"}
            made = ask("ScreenCast", "CreateSession", options)
            session = dbus.ObjectPath(made["session_handle"])
            ask("ScreenCast", "SelectSources", session, {"types": dbus.UInt32(1)})
            nothing = dbus.Dictionary(signature="sv")
            print(ask("ScreenCast", "Start", session, "", nothing)["streams"])
      '';

  # A computer with the module and `extra`, which is only evaluated here.
  computer =
    extra:
    (pkgs.nixos {
      imports = [
        module
        extra
      ];
      boot.loader.grub.enable = false;
      fileSystems."/".device = "/dev/disk/by-label/nixos";
      fileSystems."/".fsType = "ext4";
      system.stateVersion = pkgs.lib.trivial.release;
    }).config;
in
{
  desktop = pkgs.testers.runNixOSTest {
    name = "workspace-desktop";
    globalTimeout = 20 * 60;

    nodes.machine =
      { config, lib, ... }:
      {
        imports = [ module ];
        programs.workspace-desktop.enable = true;

        users.users.${user} = {
          isNormalUser = true;
          extraGroups = [ "wheel" ];
          inherit password;
        };
        # As in the configuration that the installer of NixOS writes.
        networking.networkmanager.enable = true;
        services.displayManager = {
          sddm.enable = true;
          sddm.wayland.enable = true;
          autoLogin.enable = true;
          autoLogin.user = user;
        };
        environment.systemPackages = with pkgs; [
          file
          foot
          xterm
          portalAsk
          nixos-artwork.wallpapers.simple-blue
        ];
        environment.etc."foreign.js".text = ''
          import Gio from 'gi://Gio';
          import GLib from 'gi://GLib';
          try {
              Gio.DBus.session.call_sync('org.workspacedesktop.Core', '/org/workspacedesktop/Workspaces',
                  'org.workspacedesktop.Workspaces1', 'Activate', new GLib.Variant('(u)', [1]), null, 0, 5000, null);
              print('accepted');
          } catch (e) {
              print(e.message);
          }
        '';
        # A widget that says whether it sees the system and its configuration in the store.
        environment.etc."look.js".text = ''
          import GLib from 'gi://GLib';
          export default async function () {
              const names = [];
              const folder = GLib.Dir.open('${builtins.storeDir}', 0);
              for (let name = folder.read_name(); name; name = folder.read_name()) names.push(name);
              const system = names.filter((n) => /-source$|nixos-system|-foot-/.test(n));
              console.log(`gjs ''${names.some((n) => n.includes('-gjs-'))}, system ''${system.length}`);
              return { type: 'text', text: 'Seen' };
          }
        '';
        # What `nix flake update` and a rebuild do while somebody is logged in.
        system.switch.enable = true;
        specialisation.next.configuration.programs.workspace-desktop.package = lib.mkForce (
          config.programs.workspace-desktop.package.override { revision = "next"; }
        );
        virtualisation = {
          cores = 4;
          memorySize = 4096;
          resolution = {
            x = 1280;
            y = 800;
          };
          qemu.options = [
            "-vga none -device virtio-gpu-pci,xres=1280,yres=800"
            "-audiodev none,id=sound -device intel-hda -device hda-duplex,audiodev=sound"
          ];
        };
        system.stateVersion = config.system.nixos.release;
      };

    testScript = builtins.readFile ./test.py;
  };

  # Switched off, nothing of it may stay in the way.
  disabled = (computer { programs.workspace-desktop.enable = false; }).system.build.toplevel;

  # Switched on, it changes nothing that another desktop or service on the system uses.
  neighbours =
    let
      with' = extra: computer (extra // { programs.workspace-desktop.enable = true; });
      alone = with' { services.displayManager.gdm.enable = true; };
      gnome = with' {
        services.displayManager.gdm.enable = true;
        services.desktopManager.gnome.enable = true;
      };
      plasma = with' {
        services.desktopManager.plasma6.enable = true;
        networking.useNetworkd = true;
      };
      sway = with' {
        programs.sway.enable = true;
        xdg.portal.wlr.enable = true;
        networking.wireless.iwd.enable = true;
      };
      pulse = with' {
        services.pulseaudio.enable = true;
        networking.wireless.enable = true;
        networking.wireless.networks.home.psk = "correct horse";
      };
      holds = {
        "no computer has a failed assertion" =
          builtins.concatMap (c: builtins.filter (a: !a.assertion) c.assertions) [
            alone
            gnome
            plasma
            sway
            pulse
          ] == [ ];
        "alone, Workspace is the default session" =
          alone.services.displayManager.defaultSession == "workspace";
        "next to GNOME, the user chooses" = gnome.services.displayManager.defaultSession == null;
        "GNOME keeps its choice of portals" =
          builtins.elem pkgs.gnome-session gnome.xdg.portal.configPackages;
        "Plasma keeps its wallet" = !plasma.services.gnome.gnome-keyring.enable;
        "the network stays with who had it" =
          !builtins.any (c: c.networking.networkmanager.enable) [
            alone
            plasma
            sway
            pulse
          ];
        "PulseAudio stays the sound server" =
          pulse.services.pipewire.enable && !pulse.services.pipewire.audio.enable;
        "PipeWire is the sound server otherwise" = alone.services.pipewire.pulse.enable;
      };
      broken = builtins.filter (name: !holds.${name}) (builtins.attrNames holds);
    in
    pkgs.runCommand "workspace-neighbours" { } (
      if broken == [ ] then
        "touch $out"
      else
        throw "The module does not hold: ${builtins.concatStringsSep ", " broken}"
    );
}
