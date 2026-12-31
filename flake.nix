{
  description = "Workspace, a Wayland desktop for Linux";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-26.11";
  # The photos that the desktop shows until the user picks one.
  inputs.wallpapers.url = "github:workspace-desktop/wallpapers";
  inputs.wallpapers.flake = false;

  outputs =
    {
      self,
      nixpkgs,
      wallpapers,
    }:
    let
      each = nixpkgs.lib.genAttrs [
        "x86_64-linux"
        "aarch64-linux"
      ];
      pkgs = each (system: nixpkgs.legacyPackages.${system});
      day = builtins.match "(....)(..)(..).*" self.lastModifiedDate;
      build = {
        revision = self.shortRev or self.dirtyShortRev or "";
        date = builtins.concatStringsSep "-" day;
      };
    in
    {
      packages = each (system: {
        default = pkgs.${system}.callPackage ./packaging/nix/package.nix build;
      });

      # The package comes from the nixpkgs of the system, so it uses the same libraries and
      # the same portals as the rest of it.
      nixosModules.default = import ./packaging/nix/module.nix { inherit build wallpapers; };

      checks.x86_64-linux = import ./packaging/nix/test.nix {
        pkgs = pkgs.x86_64-linux;
        module = self.nixosModules.default;
      };

      formatter = each (system: pkgs.${system}.nixfmt);
    };
}
