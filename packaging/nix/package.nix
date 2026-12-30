# Workspace for NixOS. ../stage.sh decides which files the package has, as for every other
# distribution. paths.nix gives the programs and folders the code names their place here.
{
  lib,
  stdenvNoCC,
  callPackage,
  makeBinaryWrapper,
  pkg-config,
  python3,
  runCommand,
  rustPlatform,
  symlinkJoin,
  writeText,
  adwaita-icon-theme-legacy,
  aws-lc,
  bash,
  dconf,
  gdk-pixbuf,
  gjs,
  glib,
  glib-networking,
  gobject-introspection,
  graphene,
  gsettings-desktop-schemas,
  gst_all_1,
  gtk4,
  gtk4-layer-shell,
  harfbuzz,
  libdrm,
  libgbm,
  libglvnd,
  libinput,
  librsvg,
  libsecret,
  libsoup_3,
  libxkbcommon,
  pam,
  pango,
  pipewire,
  pixman,
  polkit,
  seatd,
  sqlite,
  stdenv,
  systemdLibs,
  wayland,
  # What Settings shows as the build, and when it was made.
  revision ? "",
  date ? "",
}:

let
  root = ../..;
  desktop = root + "/desktop";
  version =
    let
      spec = builtins.readFile (root + "/packaging/fedora/workspace-desktop.spec");
    in
    builtins.head (builtins.match ".*%global upstream ([^\n]+)\n.*" spec);

  gstPlugins = symlinkJoin {
    name = "workspace-gstreamer-plugins";
    paths = map (plugins: "${lib.getLib plugins}/lib/gstreamer-1.0") (
      [ pipewire ]
      ++ (with gst_all_1; [
        gstreamer.out
        gst-plugins-base
        gst-plugins-good
        gst-plugins-bad
        gst-plugins-ugly
        gst-libav
      ])
    );
  };

  schemas = lib.concatMapStringsSep ":" (p: "${p}/share/gsettings-schemas/${p.name}") [
    gsettings-desktop-schemas
    gtk4
  ];
  gioModules = lib.concatMapStringsSep ":" (p: "${lib.getLib p}/lib/gio/modules") [
    dconf
    glib-networking
  ];
  typelibs = lib.makeSearchPathOutput "out" "lib/girepository-1.0" (
    [
      gdk-pixbuf
      glib
      gobject-introspection
      graphene
      gtk4
      gtk4-layer-shell
      harfbuzz
      librsvg
      libsecret
      libsoup_3
      pango
      polkit
    ]
    ++ (with gst_all_1; [
      gstreamer
      gst-plugins-base
    ])
  );

  # The gjs that starts every part of the shell. It turns into the real gjs, so the Core
  # sees that one.
  starters =
    runCommand "workspace-gjs"
      {
        nativeBuildInputs = [ makeBinaryWrapper ];
      }
      ''
        makeWrapper ${gjs}/bin/gjs $out/bin/gjs \
          --prefix GI_TYPELIB_PATH : ${typelibs} \
          --prefix XDG_DATA_DIRS : ${schemas} \
          --prefix GIO_EXTRA_MODULES : ${gioModules} \
          --set-default GST_PLUGIN_SYSTEM_PATH_1_0 ${gstPlugins} \
          --set-default GDK_PIXBUF_MODULE_FILE ${librsvg}/${gdk-pixbuf.moduleDir}.cache
        makeWrapper ${lib.getExe' glib "gsettings"} $out/bin/gsettings \
          --prefix XDG_DATA_DIRS : ${schemas} \
          --prefix GIO_EXTRA_MODULES : ${gioModules}
      '';

  table =
    own:
    builtins.intersectAttrs
      {
        paths = 0;
        files = 0;
        words = 0;
        allow = 0;
      }
      (
        callPackage ./paths.nix (
          {
            startGjs = "${starters}/bin/gjs";
            startGsettings = "${starters}/bin/gsettings";
            inherit gstPlugins;
          }
          // own
        )
      );
  # The programs of one folder only need what the table says about that folder, so a change
  # for another one does not build them again.
  tableFor =
    name:
    let
      all = table { };
    in
    writeText "paths-${name}.json" (
      builtins.toJSON {
        inherit (all) words paths;
        files = lib.filterAttrs (file: _: lib.hasPrefix "desktop/${name}/" file) all.files;
      }
    );

  build =
    name:
    {
      # More of desktop/ than the crate itself: crates it uses, and files it embeds.
      with' ? [ ],
      libraries ? [ ],
      # Libraries the program names by their file, which the linker does not write down.
      opens ? [ ],
      ...
    }@args:
    rustPlatform.buildRustPackage (
      {
        pname = name;
        inherit version;
        src = lib.fileset.toSource {
          inherit root;
          fileset = lib.fileset.unions (
            [
              (desktop + "/${name}/Cargo.toml")
              (desktop + "/${name}/Cargo.lock")
              (desktop + "/${name}/src")
            ]
            ++ map (file: desktop + "/${file}") with'
          );
        };
        cargoRoot = "desktop/${name}";
        buildAndTestSubdir = "desktop/${name}";
        cargoLock.lockFile = desktop + "/${name}/Cargo.lock";
        nativeBuildInputs = [
          pkg-config
          python3
          rustPlatform.bindgenHook
        ];
        buildInputs = libraries;
        postPatch = ''
          substitute ${tableFor name} "$TMPDIR/paths.json" --subst-var out
          python3 ${./paths.py} replace "$TMPDIR/paths.json" . --partial
        '';
        # The tests need the tools and folders of a usual system. Our CI runs them there.
        doCheck = false;
        postFixup = lib.optionalString (opens != [ ]) ''
          for program in $out/bin/*; do
            patchelf --add-rpath ${lib.makeLibraryPath opens} "$program"
          done
        '';
      }
      // removeAttrs args [
        "with'"
        "libraries"
        "opens"
      ]
    );

  programs = {
    workspace-core = build "workspace-core" {
      with' = [
        "voice-protocol"
        "workspace-core/resources"
        "workspace-search/data"
        "workspace-settings/lib/shortcuts.json"
        "workspace-settings/lib/voice-limits.json"
        "workspace-settings/search-index.json"
        "workspace-theme/search-field.json"
      ];
      libraries = [
        libdrm
        libgbm
        libglvnd
        libinput
        libxkbcommon
        pam
        pixman
        seatd
        systemdLibs
        wayland
      ];
      opens = [
        libglvnd
        libxkbcommon
        pam
        wayland
      ];
    };
    workspace-voice = build "workspace-voice" {
      with' = [
        "config/voice-packs.json"
        "live-reflex"
        "live-tree"
        "voice-protocol"
        "workspace-chatgpt"
      ];
      libraries = [
        aws-lc
        pipewire
      ];
      # The speech engine that Settings downloads needs the C++ library.
      opens = [ stdenv.cc.cc ];
    };
    workspace-picker = build "workspace-picker" {
      libraries = [ wayland ];
      opens = [
        libglvnd
        libxkbcommon
        wayland
      ];
    };
    workspace-scratch = build "workspace-scratch" { };
    workspace-storage = build "workspace-storage" { };
    workspace-usage = build "workspace-usage" { libraries = [ sqlite ]; };
    workspace-resolver = build "workspace-resolver" {
      # module.nix has the other half: nothing can be enabled in /etc/systemd/system.
      env.WORKSPACE_RESOLVER_SWITCH = "resolver.on";
    };
  };
in
stdenvNoCC.mkDerivation {
  pname = "workspace-desktop";
  inherit version;

  src = lib.fileset.toSource {
    inherit root;
    fileset = lib.fileset.unions [
      desktop
      (root + "/packaging/arch")
      (root + "/packaging/pam")
      (root + "/packaging/resolver-off.sh")
      (root + "/packaging/stage.sh")
      (root + "/packaging/workspace.desktop")
      (root + "/LICENSE")
      (root + "/LICENSES.md")
    ];
  };

  nativeBuildInputs = [ python3 ];
  # patchShebangs looks for the interpreters of the scripts in these.
  buildInputs = [
    bash
    python3
    starters
  ];

  table = writeText "paths.json" (
    builtins.toJSON (table {
      resolverCtl = "${programs.workspace-resolver}/bin/workspace-resolver-ctl";
      tmpCtl = "${programs.workspace-storage}/bin/workspace-tmp";
    })
  );

  postPatch = ''
    patchShebangs packaging/stage.sh
    substitute "$table" "$TMPDIR/paths.json" --subst-var out
    python3 ${./paths.py} replace "$TMPDIR/paths.json" .
    python3 ${./paths.py} check "$TMPDIR/paths.json" .
    printf 'version=%s\ncommit=%s\nbuilt=%s\n' ${lib.escapeShellArg version} \
      ${lib.escapeShellArg revision} ${lib.escapeShellArg date} > desktop/BUILD-INFO
  '';

  dontConfigure = true;
  dontBuild = true;
  # The programs are done. Both steps would undo what `opens` did.
  dontPatchELF = true;
  dontStrip = true;

  installPhase = ''
    runHook preInstall
    packaging/stage.sh "$TMPDIR/stage" --prefix "$out" --pam none ${
      lib.concatMapStringsSep " " (p: "--bin ${p}/bin") (lib.attrValues programs)
    }
    mkdir -p "$(dirname "$out")"
    mv "$TMPDIR/stage$out" "$out"
    mv "$TMPDIR/stage/etc" "$out/etc"

    # Icons our apps use by name. Adwaita in nixpkgs does not look into the older theme that
    # has them. Every theme falls back to hicolor.
    mkdir -p "$out/share/icons/hicolor/48x48/apps"
    for icon in preferences-desktop preferences-system utilities-system-monitor; do
      grep -qx "Icon=$icon" "$out"/share/applications/*.desktop
      [ -f ${adwaita-icon-theme-legacy}/share/icons/AdwaitaLegacy/48x48/legacy/$icon.png ]
      ln -s ${adwaita-icon-theme-legacy}/share/icons/AdwaitaLegacy/48x48/legacy/$icon.png \
        "$out/share/icons/hicolor/48x48/apps/"
    done

    # These two only work for root from the path they were built with.
    ln -sf ${programs.workspace-resolver}/bin/workspace-resolver-ctl "$out/lib/workspace/"
    ln -sf ${programs.workspace-storage}/bin/workspace-tmp "$out/lib/workspace/"
    # For units in the home folder, which name these through the system profile.
    mkdir "$out/lib/workspace/nix"
    ln -s ${starters}/bin/gjs "$out/lib/workspace/nix/gjs"
    ln -s ${lib.getExe python3} "$out/lib/workspace/nix/python3"
    [ -x "$out/lib/workspace/nix/gjs" ] && [ -x "$out/lib/workspace/nix/python3" ]
    runHook postInstall
  '';

  passthru = {
    inherit programs;
    providedSessions = [ "workspace" ];
  };

  meta = {
    description = "A Wayland desktop for Linux";
    homepage = "https://github.com/workspace-desktop/workspace";
    license = lib.licenses.gpl3Only;
    platforms = [
      "x86_64-linux"
      "aarch64-linux"
    ];
    mainProgram = "workspace-session";
  };
}
