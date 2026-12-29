# programs.workspace-desktop for NixOS. What the package cannot do itself: users have no
# say in /etc, setuid programs or system services, so the configuration switches them on.
build:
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
  };

  config = lib.mkIf cfg.enable {
    services.displayManager = {
      sessionPackages = [ cfg.package ];
      # Below mkDefault, so another desktop on the same system can set its own.
      defaultSession = lib.mkOverride 1400 "workspace";
    };

    environment.systemPackages = [
      cfg.package
    ]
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
      pulseaudio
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

    systemd.packages = [ cfg.package ];
    systemd.user.services = lib.genAttrs (unitNames ".service") (_: {
      # A new system must not end the session that installs it. The next login uses it.
      restartIfChanged = false;
      enableDefaultPath = false;
    });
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
      configPackages = [ cfg.package ];
    };
    environment.etc."xdg/xdg-desktop-portal-wlr/Workspace".source =
      "${cfg.package}/etc/xdg/xdg-desktop-portal-wlr/Workspace";

    programs = {
      dconf.enable = true;
      xwayland.enable = lib.mkDefault true;
    };
    hardware = {
      graphics.enable = lib.mkDefault true;
      bluetooth.enable = lib.mkDefault true;
    };
    networking.networkmanager.enable = lib.mkDefault true;
    services = {
      graphical-desktop.enable = true;
      accounts-daemon.enable = lib.mkDefault true;
      gnome.gnome-keyring.enable = lib.mkDefault true;
      gvfs.enable = lib.mkDefault true;
      pipewire = {
        enable = lib.mkDefault true;
        alsa.enable = lib.mkDefault true;
        pulse.enable = lib.mkDefault true;
      };
      udisks2.enable = lib.mkDefault true;
      upower.enable = lib.mkDefault true;
    };
  };
}
