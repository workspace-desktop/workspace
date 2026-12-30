# Where NixOS has what other systems keep in /usr. paths.py writes this into the sources
# before the build and then fails when shipped code still names a path outside the store.
#
# A program that Workspace needs gets the store path of that program. One that is only used
# when the user installed it gets its place in the system profile. setuid programs are in
# /run/wrappers. Only root can change any of the three.
{
  lib,
  adwaita-fonts,
  at-spi2-core,
  bash,
  bubblewrap,
  closureInfo,
  coreutils,
  dbus,
  fontconfig,
  getent,
  gitMinimal,
  gjs,
  glib,
  gsettings-desktop-schemas,
  gtk4,
  gtk4-layer-shell,
  libsecret,
  openssl,
  procps,
  python3,
  systemd,
  tzdata,
  util-linux,
  wireplumber,
  xdg-desktop-portal,
  xdg-desktop-portal-wlr,
  xdg-utils,
  xwayland-satellite,
  # The two starters of package.nix that know where typelibs and settings schemas are, and
  # the folder with every GStreamer plugin.
  startGjs,
  startGsettings,
  gstPlugins,
  # The folders with the three programs that compare their own path with a fixed one.
  resolverCtl ? "@out@/bin/workspace-resolver-ctl",
  tmpCtl ? "@out@/bin/workspace-tmp",
}:

let
  system = "/run/current-system/sw";
  wrappers = "/run/wrappers/bin";
  # The package itself, for files in the home folder that have to outlive an update.
  own = "${system}/lib/workspace";
  screencast = "${xdg-desktop-portal-wlr}/libexec/.xdg-desktop-portal-wlr-wrapped";
  x11Bridge = "${xwayland-satellite}/bin/.xwayland-satellite-wrapped";
  # `/usr/lib` has folders for each processor on some systems.
  optional = path: why: { inherit path why; };

  # A file with the store paths that these packages need, one in each line.
  needs = packages: "${closureInfo { rootPaths = packages; }}/store-paths";

  # After an update the units and the .desktop files name the new version, but the Core of a
  # session that goes on only accepts callers of its own. Both of these give the start over
  # to the version of that Core. They come after the first `set` of a script.
  root = "@out@/lib/workspace";
  # An app inherits the folder of the session it was opened in.
  sameVersion =
    script: set:
    let
      running = "$WORKSPACE_ROOT/${script}";
    in
    [
      "\n${set}\n"
      ''

        ${set}
        if [ "''${WORKSPACE_ROOT:-${root}}" != ${root} ] && [ -x "${running}" ]; then
            exec "${running}" "$@"
        fi
      ''
    ];
  # systemd gives a part of the shell that restarts the new folder, so the Core is asked.
  sameVersionAsCore = [
    "\nset -u\n"
    ''

      set -u
      core="$(${lib.getExe' systemd "systemctl"} --user show -P MainPID workspace-compositor.service 2>/dev/null)"
      core="$(readlink "/proc/''${core:-0}/exe" 2>/dev/null)"
      core="''${core%/workspace-core}"
      part="''${1#${root}}"
      if [ "$core" != ${root} ] && [ -x "$core/run-gjs.sh" ] && [ -e "$core$part" ]; then
          export WORKSPACE_ROOT="$core"
          exec "$core/run-gjs.sh" "$core$part" "''${@:2}"
      fi
    ''
  ];
in
{
  paths = {
    # The package.
    "/usr/lib/workspace" = "@out@/lib/workspace";
    "/usr/lib/workspace/workspace-resolver-ctl" = resolverCtl;
    "/usr/lib/workspace/workspace-tmp" = tmpCtl;
    "/usr/bin/workspace-session" = "@out@/bin/workspace-session";
    "/usr/share/doc/workspace" = "@out@/share/doc/workspace";

    # Programs.
    "/usr/bin/bash" = lib.getExe bash;
    "/usr/bin/bwrap" = lib.getExe bubblewrap;
    "/usr/bin/chcon" = "${coreutils}/bin/chcon";
    "/usr/bin/getent" = lib.getExe' getent "getent";
    "/usr/bin/gio" = lib.getExe' glib "gio";
    "/usr/bin/git" = lib.getExe gitMinimal;
    # The kernel shows gjs-console for a running gjs, and authorization compares the file.
    "/usr/bin/gjs" = "${gjs}/bin/gjs";
    "/usr/bin/gjs-console" = "${gjs}/bin/gjs-console";
    "/usr/bin/gsettings" = startGsettings;
    "/usr/bin/kill" = lib.getExe' util-linux "kill";
    "/usr/bin/openssl" = lib.getExe openssl;
    "/usr/bin/ps" = lib.getExe' procps "ps";
    "/usr/bin/python3" = lib.getExe python3;
    "/usr/bin/setpriv" = lib.getExe' util-linux "setpriv";
    "/usr/bin/setsid" = lib.getExe' util-linux "setsid";
    "/usr/bin/systemctl" = lib.getExe' systemd "systemctl";
    "/usr/bin/systemd-run" = lib.getExe' systemd "systemd-run";
    "/usr/bin/timeout" = "${coreutils}/bin/timeout";
    "/usr/bin/wpctl" = lib.getExe' wireplumber "wpctl";
    "/usr/bin/xdg-open" = lib.getExe' xdg-utils "xdg-open";
    "/bin/kill" = lib.getExe' util-linux "kill";
    "/bin/mkdir" = "${coreutils}/bin/mkdir";
    "/bin/true" = "${coreutils}/bin/true";

    # setuid programs.
    "/usr/bin/crontab" = "${wrappers}/crontab";
    "/usr/bin/passwd" = "${wrappers}/passwd";
    "/usr/bin/pkexec" = "${wrappers}/pkexec";

    # Programs that are used when they are installed.
    "/usr/bin/btrbk" = "${system}/bin/btrbk";
    "/usr/bin/firefox" = "${system}/bin/firefox";
    "/usr/bin/gedit" = "${system}/bin/gedit";
    "/usr/bin/gnome-calculator" = "${system}/bin/gnome-calculator";
    "/usr/bin/ollama" = "${system}/bin/ollama";
    "/usr/bin/snapper" = "${system}/bin/snapper";
    "/usr/bin/tesseract" = "${system}/bin/tesseract";
    "/usr/sbin/clamonacc" = "${system}/bin/clamonacc";
    "/usr/bin:/bin" = "${system}/bin";

    # Services that authorization or a sandbox knows by their file. nixpkgs has the real
    # programs behind small starters.
    "/usr/lib/xdg-desktop-portal-wlr" = screencast;
    "/usr/bin/xwayland-satellite" = x11Bridge;
    "/usr/lib/xdg-desktop-portal" = "${xdg-desktop-portal}/libexec/.xdg-desktop-portal-wrapped";
    "/usr/libexec/at-spi-bus-launcher" = "${at-spi2-core}/libexec/at-spi-bus-launcher";
    "/usr/share/dbus-1/accessibility-services" = "${at-spi2-core}/share/dbus-1/accessibility-services";
    "/usr/share/defaults/at-spi2/accessibility.conf" =
      "${at-spi2-core}/share/defaults/at-spi2/accessibility.conf";

    # Data.
    "/usr/share/fonts/Adwaita/AdwaitaSans-Regular.ttf" =
      "${adwaita-fonts}/share/fonts/Adwaita/AdwaitaSans-Regular.ttf";
    "/usr/share/glib-2.0/schemas/org.gnome.desktop.a11y.applications.gschema.xml" =
      "${gsettings-desktop-schemas}/share/gsettings-schemas/${gsettings-desktop-schemas.name}/glib-2.0/schemas/org.gnome.desktop.a11y.applications.gschema.xml";
    "/usr/share/systemd/kbd-model-map" = "${systemd}/share/systemd/kbd-model-map";
    "/usr/share/zoneinfo" = "${tzdata}/share/zoneinfo";
    "/usr/lib/gstreamer-1.0" = gstPlugins;
    # module.nix links these folders into the system profile.
    "/usr/local/share:/usr/share" = "${system}/share";
    "/usr/share/applications" = "${system}/share/applications";
    "/usr/share/backgrounds" = "${system}/share/backgrounds";
    "/usr/share/pixmaps" = "${system}/share/pixmaps";
    "/usr/share/sounds" = "${system}/share/sounds";
    "/usr/share/themes" = "${system}/share/themes";
    "/usr/share/workspace/extensions" = "${system}/share/workspace/extensions";
    "/usr/share/workspace/wallpapers" = "${system}/share/workspace/wallpapers";
  };

  # What one file says differently. Every text on the left has to be there.
  files = {
    # Only our gjs counts as the shell's, and no other in $PATH.
    "desktop/workspace-core/src/authz.rs" = [
      [
        ''
          std::env::var_os("PATH")
                      .map(|p| std::env::split_paths(&p).collect())
                      .unwrap_or_default();''
        "Vec::new();"
      ]
      [
        ''["/usr/bin", "/usr/local/bin", "/bin"]''
        ''["${gjs}/bin"]''
      ]
      [
        ''const PORTAL_NAME: &str = "xdg-desktop-portal-wlr";''
        ''const PORTAL_NAME: &str = "${baseNameOf screencast}";''
      ]
      [
        ''const BRIDGE_NAME: &str = "xwayland-satellite";''
        ''const BRIDGE_NAME: &str = "${baseNameOf x11Bridge}";''
      ]
    ];
    # Icons are links from the system profile to other folders of the store. The Core only
    # follows links to folders it holds open.
    "desktop/workspace-core/src/icons.rs" = [
      [
        "let mut pinned_roots: Vec<PinnedRoot> = Vec::new();"
        ''let mut pinned_roots: Vec<PinnedRoot> = Vec::from_iter(pin_root_fd(Path::new("${builtins.storeDir}"), false));''
      ]
    ];
    "desktop/workspace-notifications/authz.js" = [
      [
        "['/usr/bin/gjs', '/usr/local/bin/gjs', '/bin/gjs']"
        "['/usr/bin/gjs', '/usr/bin/gjs-console']"
      ]
      [
        "GLib.find_program_in_path('gjs')"
        "null"
      ]
    ];

    # Two sandboxes show only the parts of the store that their programs need, in the place
    # of /usr. The store also has the configuration of the system, which is not for widgets.
    "desktop/workspace-core/src/agent/access.rs" = [
      [
        ''
          "--ro-bind",
                      "/usr",
                      "/usr",
                      "--symlink",
                      "usr/bin",''
        ''
          ])
                  .args(
                      include_str!("${
                        needs [
                          at-spi2-core
                          dbus
                        ]
                      }")
                      .lines()
                      .flat_map(|path| ["--ro-bind", path, path]),
                  )
                  .args([
                      "--symlink",
                      "usr/bin",''
      ]
      [
        ''"/usr/bin",''
        ''"${dbus}/bin",''
      ]
    ];
    # This one keeps the whole store. It runs Firefox and other apps of the user, and what
    # those need is not known here.
    "desktop/workspace-core/src/live/launch.rs" = [
      [
        ''"/usr",''
        ''"${builtins.storeDir}",''
      ]
      # /etc/ssl/certs and /etc/fonts have links into the first two. The apps are in the third.
      [
        ''"/etc/ca-certificates",''
        ''"/etc/static/ssl", "/etc/static/fonts", "${system}",''
      ]
    ];
    # Its font, and where it looks if fontconfig does not answer.
    "desktop/workspace-picker/src/look.rs" = [
      [
        ''"fc-match"''
        ''"${lib.getExe' fontconfig "fc-match"}"''
      ]
      [
        ''"/usr/share/fonts"''
        ''"${adwaita-fonts}/share/fonts"''
      ]
    ];
    "desktop/workspace-widgets/lib/sandbox.js" = [
      [
        "'--ro-bind', '/usr', '/usr', ...usr"
        "...usr"
      ]
      [
        "['lib', 'lib64', 'lib32', 'bin', 'sbin'].flatMap((d) => {\n        const path = `/\${d}`;"
        "new TextDecoder().decode(GLib.file_get_contents('${
          needs [
            startGjs
            util-linux
          ]
        }')[1]).trim().split('\\n').flatMap((path) => {"
      ]
      # The sandbox does not show the folders of $PATH.
      [
        "[['bwrap', 'bubblewrap'], ['prlimit', 'util-linux'], ['choom', 'util-linux'], ['gjs', 'gjs']]"
        "[]"
      ]
      [
        "const found = {};"
        "const found = { bwrap: '${lib.getExe bubblewrap}', prlimit: '${lib.getExe' util-linux "prlimit"}', choom: '${lib.getExe' util-linux "choom"}', gjs: '${startGjs}' };"
      ]
    ];

    # Units in the home folder name the system profile. A store path would be gone after an
    # update and a clean-up of the store.
    "desktop/workspace-scratch/src/settings.rs" = [
      [
        "if exe == packaged =>"
        ''if exe.starts_with("${builtins.storeDir}") && packaged.exists() =>''
      ]
      [
        "/usr/lib/workspace/workspace-scratch"
        "${own}/workspace-scratch"
      ]
    ];
    "desktop/workspace-settings/lib/security/scan-service.js" = [
      [
        "GLib.find_program_in_path('gjs') || '/usr/bin/gjs'"
        "'${own}/nix/gjs'"
      ]
      [
        "GLib.canonicalize_filename(GLib.build_filenamev([HERE, '..', '..', 'tools', 'virus-scan.js']), null)"
        "GLib.build_filenamev(['${own}', GLib.path_get_basename(GLib.path_get_dirname(GLib.path_get_dirname(HERE))), 'tools', 'virus-scan.js'])"
      ]
    ];
    "desktop/workspace-settings/tools/github_runners.py" = [
      [
        "str(Path(__file__).resolve())"
        ''"${own}/workspace-settings/tools/github_runners.py"''
      ]
      [
        "/usr/bin/python3"
        "${own}/nix/python3"
      ]
    ];

    "desktop/session/lib/run-gjs.sh" = [ sameVersionAsCore ];
    "desktop/workspace-settings/run-settings.sh" = [
      (sameVersion "workspace-settings/run-settings.sh" "set -euo pipefail")
    ];
    "desktop/workspace-setup/run-setup.sh" = [ (sameVersion "workspace-setup/run-setup.sh" "set -u") ];
    "desktop/workspace-tour/run-tour.sh" = [
      (sameVersion "workspace-tour/run-tour.sh" "set -euo pipefail")
    ];
    "desktop/tools/workspace-check/run-check.sh" = [
      (sameVersion "tools/workspace-check/run-check.sh" "set -euo pipefail")
    ];

    "desktop/session/lib/cursor-env.sh" = [
      [
        "gsettings "
        "${startGsettings} "
      ]
    ];
    # A copy of a file in the store would be read-only too.
    "desktop/session/workspace-systemd-session.sh" = [
      [
        "cp \"$_defaults"
        "cp --no-preserve=mode \"$_defaults"
      ]
    ];
    "desktop/tools/workspace-check/lib/checks.js" = [
      [
        "['/usr/lib', '/usr/lib64',"
        "['/run/opengl-driver/lib',"
      ]
      [
        "startsWith('/usr/')"
        "startsWith('${builtins.storeDir}/')"
      ]
      # NixOS has no list of packages that changes with an update.
      [
        ", lists('/usr/lib/sysimage/rpm', /^(rpmdb\\.sqlite|Packages\\.db)$/)"
        ""
      ]
    ];
    "desktop/workspace-bar/pins.js" = [
      [
        "'/usr/local/bin'"
        "'${system}/bin'"
      ]
    ];
    # This one loads no typelib but those of gjs.
    "desktop/workspace-settings/lib/image.js" = [
      [
        "'/usr/bin/gjs'"
        "'${startGjs}'"
      ]
    ];
    "desktop/workspace-settings/pages/storage.js" = [
      [
        "startsWith('/usr/')"
        "startsWith('/nix/')"
      ]
    ];
    "desktop/workspace-scratch/src/worktree.rs" = [
      [
        ''.env("PATH", "/usr/bin")''
        ''.env("PATH", "${gitMinimal}/bin:${coreutils}/bin")''
      ]
    ];
    "desktop/workspace-shot/run-recorder.sh" = [
      [
        "set -u\n"
        "set -u\nexport GST_PLUGIN_SYSTEM_PATH_1_0=${gstPlugins}\n"
      ]
    ];
    "desktop/workspace-storage/src/scan.rs" = [
      [
        ''("apps", "/usr", 1)''
        ''("apps", "/nix", 1)''
      ]
    ];
    "desktop/workspace-theme/app-styles-io.js" = [
      [
        "`/usr/\${d}/qt6/plugins`"
        "`${system}/\${d}/qt-6/plugins`"
      ]
    ];
  };

  # Everywhere: the gjs that starts knows its typelibs, and the libraries are not in a
  # place the loader looks at by itself.
  words = [
    [
      "exec gjs -m"
      "exec ${startGjs} -m"
    ]
    [
      "ExecStart=gjs -m"
      "ExecStart=${startGjs} -m"
    ]
    [
      "GJS_DISABLE_JIT=1 gjs -m"
      "GJS_DISABLE_JIT=1 ${startGjs} -m"
    ]
    [
      "timeout 5 gjs -m"
      "timeout 5 ${startGjs} -m"
    ]
    [
      "command -v gjs "
      "command -v ${startGjs} "
    ]
    [
      "'gjs', '-m'"
      "'${startGjs}', '-m'"
    ]
    [
      "find_program_in_path('gjs')"
      "find_program_in_path('${startGjs}')"
    ]
    [
      "find_program_in_path('gtk4-broadwayd')"
      "find_program_in_path('${gtk4}/bin/gtk4-broadwayd')"
    ]
    [
      ''Command::new("gjs")''
      ''Command::new("${startGjs}")''
    ]
    [
      "=\"libgtk4-layer-shell.so.0"
      "=\"${gtk4-layer-shell}/lib/libgtk4-layer-shell.so.0"
    ]
    [
      ''"libsecret-1.so.0"''
      ''"${lib.getLib libsecret}/lib/libsecret-1.so.0"''
    ]
  ];

  # What may stay. `path` and `file` are regular expressions.
  allow = [
    (optional "gjs" "Looked for in the one folder the table gives." // { file = "/authz\\.rs$"; })
    (optional "/bin/sh|/usr/bin/env" "NixOS has these two.")
    (optional "/bin/false" "The shell of an account in a sandbox. Nothing starts it.")
    (
      optional "/bin|/usr/bin" "Names of folders, in a list with others or for the #! line of a script."
      // {
        file = "/pins\\.js$|/registry\\.js$";
      }
    )
    (
      optional "/bin|/lib|/lib64" "A sandbox shows them if they are there."
      // {
        file = "/access\\.rs$|/launch\\.rs$";
      }
    )
    (optional "/usr/local/.*|/usr/local" "For what an administrator puts there. NixOS has no such folder.")
    (optional "/usr" "Folders that /tmp must not move to." // { file = "/workspace-tmp\\.rs$"; })
    (optional "/usr/" "Only decides which text an app gets." // { file = "/assistants\\.js$"; })
    (
      optional "/usr/share" "The last place for icons after $XDG_DATA_DIRS." // { file = "/icons\\.rs$"; }
    )
    (optional "/usr/share/(fonts|cursors)/.*" "Tried after the one the table gives.")
    (optional "/usr/share/ollama/.*" "A data folder of other systems. The one of NixOS is in the same list.")
    (optional "/opt" "A folder on the Storage page." // { file = "/scan\\.rs$"; })
    (optional "/usr/libexec/(at-spi2/at-spi-bus-launcher|xdg-desktop-portal(-wlr)?)|/usr/lib/at-spi-bus-launcher|/usr/bin/xdg-desktop-portal" "Places on other systems. The table has the one for NixOS.")
    (optional "/usr/lib(64)?/((x86_64|aarch64)-linux-gnu(/gstreamer-1\\.0)?|gstreamer-1\\.0)" "Same.")
    (optional "/usr/(lib|etc)/pam\\.d" "The module writes /etc/pam.d/workspace-lock.")
    (optional "/usr/share/libalpm/.*|/usr/lib/zypp/.*|/usr/lib/snapper/.*|/usr/bin/(yabsnap|limine-snapper-sync)" "Snapshots by pacman and zypper.")
    (optional "/lib/ld-linux-riscv64-lp64d\\.so\\.1" "Tells one kind of processor.")
    (
      optional "/lib|/lib/node_modules/|/lib/workspace/" "Parts of a longer path."
      // {
        file = "/ai-tools\\.js$|/procs\\.js$";
      }
    )
  ];
}
