# programs.workspace-desktop for NixOS. What the package cannot do itself: users have no
# say in /etc, setuid programs or system services, so the configuration switches them on.
{ build, wallpapers }:
{
  config,
  lib,
  pkgs,
  ...
}:

let
  cfg = config.programs.workspace-desktop;
  unitNames =
    kind:
    map (lib.removeSuffix kind) (
      builtins.filter (lib.hasSuffix kind) (
        builtins.attrNames (builtins.readDir ../../desktop/session/systemd)
      )
    );

  # The portal looks for its configuration in the folder of its own package, so the unit has
  # to name ours. Our screen chooser needs our Core, so other desktops keep what they had.
  wlr = config.xdg.portal.wlr;
  startPortal = pkgs.writeShellScript "xdg-desktop-portal-wlr" ''
    case ":''${XDG_CURRENT_DESKTOP-}:" in
      *:Workspace:*) set -- --config=${cfg.package}/etc/xdg/xdg-desktop-portal-wlr/Workspace ;;
      ${lib.optionalString wlr.enable "*) set -- --config=${
        (pkgs.formats.ini { }).generate "xdg-desktop-portal-wlr.ini" wlr.settings
      } ;;"}
    esac
    exec ${pkgs.xdg-desktop-portal-wlr}/libexec/xdg-desktop-portal-wlr "$@"
  '';
in
{
  options.programs.workspace-desktop = {
    enable = lib.mkEnableOption "Workspace, a Wayland desktop";

    package = lib.mkOption {
      type = lib.types.package;
      default = pkgs.callPackage ./package.nix build;
      defaultText = lib.literalMD "this flake's package, built with the nixpkgs of the system";
      description = "The Workspace package to use.";
    };

    wallpapers = lib.mkOption {
      type = lib.types.bool;
      default = true;
      description = ''
        Whether to install the photos of Workspace. Without them the desktop shows a gradient
        in the accent color until the user picks a picture.
      '';
    };
  };

  config = lib.mkIf cfg.enable {
    services.displayManager = {
      sessionPackages = [ cfg.package ];
      # Without a default, GDM starts gnome-session for a user who never chose, and that fails
      # on a system without GNOME. Next to another desktop the user decides.
      defaultSession = lib.mkIf (config.services.displayManager.sessionPackages == [ cfg.package ]) (
        lib.mkOverride 1400 "workspace"
      );
    };

    environment.systemPackages = [
      cfg.package
    ]
    ++ lib.optional cfg.wallpapers (
      pkgs.runCommand "workspace-wallpapers" { meta.license = lib.licenses.cc-by-40; } ''
        bash ${wallpapers}/packaging/stage.sh $out ""
      ''
    )
    ++ (with pkgs; [
      # Programs the shell starts by their name.
      bubblewrap
      curl
      gawk
      glib
      gst_all_1.gstreamer
      libarchive
      mesa-demos
      openssl
      pipewire
      procps
      # Only these two. The whole package has a D-Bus file for a user that does not exist here.
      (runCommand "workspace-pulseaudio-tools" { } ''
        mkdir -p $out/bin
        ln -s ${lib.getExe' pulseaudio "pactl"} ${lib.getExe' pulseaudio "parec"} $out/bin/
      '')
      unzip
      util-linux
      wireplumber
      xdg-user-dirs
      xdg-utils
      xwayland-satellite
      # Icons and sounds.
      adwaita-icon-theme
      hicolor-icon-theme
      sound-theme-freedesktop
    ]);
    environment.pathsToLink = [
      "/lib/workspace"
      "/share/backgrounds"
      "/share/icons"
      "/share/pixmaps"
      "/share/sounds"
      "/share/themes"
      "/share/workspace"
    ];
    fonts.packages = with pkgs; [
      adwaita-fonts
      inter
    ];

    # Also brings the files that keep the desktop in memory when it is full: drop-ins for
    # user@.service and three slices. NixOS never restarts user@.service on a switch.
    systemd.packages = [ cfg.package ];
    systemd.user.services = lib.mkMerge [
      (lib.genAttrs (unitNames ".service" ++ [ "xdg-desktop-portal-wlr" ]) (_: {
        # A new system must not end the session that installs it. The next login uses it.
        restartIfChanged = false;
        enableDefaultPath = false;
      }))
      {
        xdg-desktop-portal-wlr.serviceConfig.ExecStart = lib.mkForce [
          ""
          startPortal
        ];
      }
    ];
    # Settings switches the resolver on with a file, since /etc/systemd/system is read-only.
    systemd.services.workspace-resolver = {
      wantedBy = [ "multi-user.target" ];
      unitConfig.ConditionPathExists = "/etc/workspace/resolver.on";
      enableDefaultPath = false;
    };

    # The lock screen.
    security.pam.services.workspace-lock = { };
    # Settings asks for an administrator before it changes the system.
    security.polkit = {
      enable = true;
      enablePkexecWrapper = lib.mkDefault true;
    };
    security.rtkit.enable = lib.mkDefault true;

    xdg.portal = {
      enable = true;
      extraPortals = [
        cfg.package
        pkgs.xdg-desktop-portal-gtk
        pkgs.xdg-desktop-portal-wlr
      ];
      # GNOME and Plasma set theirs with mkDefault, and anything stronger would replace it.
      configPackages = lib.mkDefault [ cfg.package ];
    };

    programs = {
      dconf.enable = true;
      xwayland.enable = lib.mkDefault true;
    };
    hardware = {
      graphics.enable = lib.mkDefault true;
      bluetooth.enable = lib.mkDefault true;
    };
    # NetworkManager is not here: switched on, it takes the network away from dhcpcd,
    # wpa_supplicant, iwd or networkd, whichever the system uses. Plasma leaves it out too.
    services = {
      graphical-desktop.enable = true;
      accounts-daemon.enable = lib.mkDefault true;
      # Plasma has a wallet of its own. With both, apps would find the wrong passwords.
      gnome.gnome-keyring.enable = lib.mkIf (!config.services.desktopManager.plasma6.enable) (
        lib.mkDefault true
      );
      gvfs.enable = lib.mkDefault true;
      # graphical-desktop makes PipeWire the sound server. Next to PulseAudio it only shares
      # the screen.
      pipewire = lib.mkIf config.services.pulseaudio.enable {
        alsa.enable = lib.mkOverride 900 false;
        pulse.enable = lib.mkOverride 900 false;
      };
      udisks2.enable = lib.mkDefault true;
      upower.enable = lib.mkDefault true;
    };
  };
}
