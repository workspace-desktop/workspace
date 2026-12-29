# `nix flake check` starts a NixOS machine, logs in from the login screen and uses the
# desktop. It has no graphics card, so Mesa draws with the processor (llvmpipe).
{ pkgs, module }:

let
  user = "alice";
  password = "correct horse";

  portalScreenshot =
    pkgs.writers.writePython3Bin "portal-screenshot"
      {
        libraries = p: [
          p.dbus-python
          p.pygobject3
        ];
      }
      ''
        import dbus
        from dbus.mainloop.glib import DBusGMainLoop
        from gi.repository import GLib

        DBusGMainLoop(set_as_default=True)
        bus = dbus.SessionBus()
        loop = GLib.MainLoop()


        def done(code, results):
            print(results.get("uri", f"refused with {code}"))
            loop.quit()


        bus.add_signal_receiver(done, "Response", "org.freedesktop.portal.Request")
        desktop = bus.get_object("org.freedesktop.portal.Desktop",
                                 "/org/freedesktop/portal/desktop")
        desktop.Screenshot("", {"interactive": False},
                           dbus_interface="org.freedesktop.portal.Screenshot")
        GLib.timeout_add_seconds(60, loop.quit)
        loop.run()
      '';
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
          portalScreenshot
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
  disabled =
    (pkgs.nixos {
      imports = [ module ];
      programs.workspace-desktop.enable = false;
      boot.loader.grub.enable = false;
      fileSystems."/".device = "/dev/disk/by-label/nixos";
      fileSystems."/".fsType = "ext4";
      system.stateVersion = pkgs.lib.trivial.release;
    }).config.system.build.toplevel;
}
