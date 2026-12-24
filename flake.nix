{
  description = "VEXEL DE — Lightweight Windows-Style Wayland Desktop Environment in Rust";

  nixConfig = {
    extra-substituters = [ "https://vexel-os.cachix.org" ];
    extra-trusted-public-keys = [
      "vexel-os.cachix.org-1:Et6TY9vEobjXzOBvtvHmf5Xa8fxtjCssyjZy+Khfmts="
    ];
  };

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-26.11";
    # Splits the build into a dependency-only derivation (~400 crates, reused as long as
    # Cargo.lock is unchanged) and the VEXEL crates themselves.
    crane.url = "github:ipetkov/crane";
  };

  outputs = { self, nixpkgs, crane }:
    let
      systems = [ "x86_64-linux" "aarch64-linux" ];
      forAllSystems = f: nixpkgs.lib.genAttrs systems (system: f nixpkgs.legacyPackages.${system});

      # Libraries needed (linked or dlopen'ed) by the shm-based shell/app binaries.
      mkClientRuntimeLibs = pkgs: with pkgs; [
        wayland
        libxkbcommon
        dbus
        fontconfig
        freetype
      ];

      # Full set for vexel-wm (DRM/GBM/EGL/libinput/seat + winit nested backend on X11).
      mkRuntimeLibs = pkgs: (mkClientRuntimeLibs pkgs) ++ (with pkgs; [
        libinput
        seatd
        udev
        libgbm
        mesa
        libGL
        libglvnd
        pixman
        libx11
        libxcursor
        libxi
        libxrandr
      ]);

      mkFontsConf = pkgs: pkgs.writeText "vexel-fonts.conf" ''
        <?xml version="1.0"?>
        <!DOCTYPE fontconfig SYSTEM "urn:fontconfig:fonts.dtd">
        <fontconfig>
          <cachedir prefix="xdg">vexel-fontconfig</cachedir>
          <dir>${pkgs.jetbrains-mono}/share/fonts</dir>
          <dir>${pkgs.nerd-fonts.jetbrains-mono}/share/fonts</dir>
          <dir>${pkgs.inter}/share/fonts</dir>
          <dir>${pkgs.roboto}/share/fonts</dir>
          <dir>${pkgs.cantarell-fonts}/share/fonts</dir>
          <dir>${pkgs.liberation_ttf}/share/fonts</dir>
          <dir>${pkgs.fira-code}/share/fonts</dir>
          <dir>${pkgs.hack-font}/share/fonts</dir>
          <dir>${pkgs.source-code-pro}/share/fonts</dir>
          <dir>${pkgs.noto-fonts}/share/fonts</dir>
          <dir>${pkgs.noto-fonts-color-emoji}/share/fonts</dir>
          <alias>
            <family>monospace</family>
            <prefer>
              <family>JetBrainsMono Nerd Font</family>
              <family>JetBrains Mono</family>
              <family>Noto Color Emoji</family>
            </prefer>
          </alias>
          <alias>
            <family>sans-serif</family>
            <prefer>
              <family>Inter</family>
              <family>Noto Sans</family>
              <family>Noto Color Emoji</family>
            </prefer>
          </alias>
          <alias>
            <family>emoji</family>
            <prefer><family>Noto Color Emoji</family></prefer>
          </alias>
        </fontconfig>
      '';

      mkDevReloadScript = pkgs: pkgs.writeShellScript "vexel-dev-reload" ''
        set -euo pipefail

        PROFILE="debug"
        CARGO_FLAGS=()
        TARGETS=()
        RESET=0
        RESTART_WM=0

        while [ "$#" -gt 0 ]; do
          case "$1" in
            --release|-r)
              PROFILE="release"
              CARGO_FLAGS+=(--release)
              ;;
            --reset)
              RESET=1
              ;;
            --restart-wm)
              RESTART_WM=1
              ;;
            -h|--help)
              cat <<'HELP'
Usage: vexel-dev-reload [OPTIONS] [TARGET...]

Fast live UI & app reload inside a running VEXEL DE session (Bare-Metal or Live-USB).

Targets (default: shell):
  shell       Build vexel-shell and hot-swap taskbar/overlays without closing windows
  wm          Build vexel-wm (use --restart-wm to trigger Live-ISO supervisor restart)
  files|term|edit|view|settings|taskmgr|store|disk|shot|clip|lock|ctl|mcp
              Build crate(s) and point running vexel-wm at target/<profile>
  all         Build the entire workspace and hot-swap vexel-shell

Options:
  -r, --release   Build with --release instead of fast debug profile
  --restart-wm    Stage freshly built vexel-wm to /tmp/vexel-dev-wm and restart WM
  --reset         Clear dev-bin override and restore system vexel-shell
HELP
              exit 0
              ;;
            *)
              TARGETS+=("$1")
              ;;
          esac
          shift
        done

        RUNTIME_DIR="''${XDG_RUNTIME_DIR:-/tmp}"
        DEV_WM_LINK="$RUNTIME_DIR/vexel-dev-wm"
        RESTART_FLAG="$RUNTIME_DIR/vexel-restart-wm"
        SUPERVISOR_PID_FILE="$RUNTIME_DIR/vexel-supervisor.pid"

        if [ "$RESET" -eq 1 ]; then
          rm -f "$DEV_WM_LINK" "$RESTART_FLAG" /tmp/vexel-dev-wm /tmp/vexel-restart-wm
          vexel-ctl dev-bin --clear >/dev/null
          vexel-ctl shell restart >/dev/null
          echo "Reset VEXEL session back to system binaries."
          exit 0
        fi

        if [ ! -f Cargo.toml ]; then
          echo "Error: run vexel-dev-reload from the vexel-de repository root (Cargo.toml not found)." >&2
          exit 1
        fi

        if [ "''${#TARGETS[@]}" -eq 0 ]; then
          TARGETS=("shell")
        fi

        REPO_ROOT="$(pwd)"
        BIN_DIR="$REPO_ROOT/target/$PROFILE"
        WANT_SHELL=0
        WANT_WM=0

        for t in "''${TARGETS[@]}"; do
          case "$t" in
            all)
              cargo build "''${CARGO_FLAGS[@]}" --workspace
              WANT_SHELL=1
              WANT_WM=1
              ;;
            shell|vexel-shell)
              cargo build "''${CARGO_FLAGS[@]}" -p vexel-shell
              WANT_SHELL=1
              ;;
            wm|vexel-wm)
              cargo build "''${CARGO_FLAGS[@]}" -p vexel-wm
              WANT_WM=1
              ;;
            vexel-*)
              cargo build "''${CARGO_FLAGS[@]}" -p "$t"
              ;;
            *)
              cargo build "''${CARGO_FLAGS[@]}" -p "vexel-$t"
              ;;
          esac
        done

        # Tell running vexel-wm to prefer newly built binaries from target/<profile>
        if [ -d "$BIN_DIR" ]; then
          vexel-ctl dev-bin "$BIN_DIR" >/dev/null 2>&1 || true
        fi

        if [ "$WANT_SHELL" -eq 1 ] && [ -x "$BIN_DIR/vexel-shell" ]; then
          vexel-ctl shell restart --bin "$BIN_DIR/vexel-shell" >/dev/null
          echo "Hot-reloaded vexel-shell from $BIN_DIR/vexel-shell"
        fi

        if [ "$WANT_WM" -eq 1 ] && [ -x "$BIN_DIR/vexel-wm" ]; then
          if [ "$RESTART_WM" -eq 1 ]; then
            if [ ! -f "$SUPERVISOR_PID_FILE" ]; then
              echo "Error: no VEXEL TTY supervisor detected ($SUPERVISOR_PID_FILE missing)." >&2
              echo "Refusing to terminate vexel-wm to avoid closing your display-manager session." >&2
              exit 1
            fi
            ln -sf "$BIN_DIR/vexel-wm" "$DEV_WM_LINK"
            touch "$RESTART_FLAG"
            echo "Staged $BIN_DIR/vexel-wm -> restarting vexel-wm..."
            ${pkgs.procps}/bin/pkill -TERM -x vexel-wm || ${pkgs.procps}/bin/pkill -TERM -x .vexel-wm-wrapped || true
          else
            echo "Built $BIN_DIR/vexel-wm (re-run with --restart-wm on Live-USB to swap live WM)."
          fi
        fi
      '';

      mkVexelPackage = pkgs:
        let
          runtimeLibs = mkRuntimeLibs pkgs;
          clientRuntimeLibs = mkClientRuntimeLibs pkgs;
          fontsConf = mkFontsConf pkgs;
          devReload = mkDevReloadScript pkgs;
          # restic asks for `fusermount`, NixOS only has `fusermount3`.
          fusermount = pkgs.runCommandLocal "fusermount" { } ''
            mkdir -p $out/bin
            ln -s /run/wrappers/bin/fusermount3 $out/bin/fusermount
          '';
          archiveTools = with pkgs; [
            libarchive
            _7zz
            gnutar
            gzip
            bzip2
            xz
            zstd
            unzip
          ];
          craneLib = crane.mkLib pkgs;
          commonArgs = {
            pname = "vexel-de";
            version = "0.1.0";
            # Only what the build needs: edits to README/ARCHITECTURE/mockups/nix modules no
            # longer change the source hash and trigger a full workspace rebuild.
            src = pkgs.lib.fileset.toSource {
              root = ./.;
              fileset = pkgs.lib.fileset.unions [
                ./Cargo.toml
                ./Cargo.lock
                ./crates
                ./themes
                ./config
              ];
            };

            FONTCONFIG_FILE = "${fontsConf}";
            XDG_CACHE_HOME = "/tmp/vexel-build-cache";

            nativeBuildInputs = with pkgs; [
              pkg-config
              clang
              wayland-scanner
              makeWrapper
              addDriverRunpath
            ];

            buildInputs = runtimeLibs ++ (with pkgs; [
              wayland-protocols
              pam # vexel-lock links libpam
            ]);
          };
          # Compiled once per Cargo.lock; VEXEL-only changes reuse it (locally and via Cachix).
          cargoArtifacts = craneLib.buildDepsOnly commonArgs;
        in
        craneLib.buildPackage (commonArgs // {
          inherit cargoArtifacts;

          preCheck = ''
            export LD_LIBRARY_PATH="${pkgs.lib.makeLibraryPath runtimeLibs}"
            export XKB_CONFIG_ROOT="${pkgs.xkeyboard_config}/share/X11/xkb"
            export PATH="${pkgs.lib.makeBinPath archiveTools}:$PATH"
          '';

          # Patch ELF RUNPATH (instead of leaking LD_LIBRARY_PATH to child apps!)
          # and prepend /run/opengl-driver/lib via addDriverRunpath for AMD/Intel/NVIDIA bare-metal drivers.
          postFixup = ''
            mkdir -p $out/share/vexel/themes $out/share/vexel/locales $out/share/wayland-sessions $out/share/applications
            cp -r themes/*.toml $out/share/vexel/themes/
            cp -r crates/vexel-i18n/locales/*.toml $out/share/vexel/locales/
            cp config/vexel.kdl $out/share/vexel/vexel.kdl
            install -m 0755 ${devReload} $out/bin/vexel-dev-reload

            cat > $out/share/wayland-sessions/vexel.desktop <<EOF
            [Desktop Entry]
            Name=VEXEL DE
            Comment=Lightweight Windows-Style Wayland Desktop Environment
            Exec=$out/bin/vexel-wm
            Type=Application
            DesktopNames=VEXEL
            EOF

            # xdg-desktop-portal backend (FileChooser via vexel-files): D-Bus activated through
            # a systemd user unit like xdg-desktop-portal-gtk. NixOS picks up all three once the
            # package is in xdg.portal.extraPortals (nix/module.nix).
            mkdir -p $out/share/xdg-desktop-portal/portals $out/share/dbus-1/services $out/lib/systemd/user
            cat > $out/share/xdg-desktop-portal/portals/vexel.portal <<EOF
            [portal]
            DBusName=org.freedesktop.impl.portal.desktop.vexel
            Interfaces=org.freedesktop.impl.portal.FileChooser;
            UseIn=vexel
            EOF

            cat > $out/share/dbus-1/services/org.freedesktop.impl.portal.desktop.vexel.service <<EOF
            [D-BUS Service]
            Name=org.freedesktop.impl.portal.desktop.vexel
            Exec=$out/bin/xdg-desktop-portal-vexel
            SystemdService=xdg-desktop-portal-vexel.service
            EOF

            cat > $out/lib/systemd/user/xdg-desktop-portal-vexel.service <<EOF
            [Unit]
            Description=Portal service (VEXEL implementation)
            PartOf=graphical-session.target
            After=graphical-session.target

            [Service]
            Type=dbus
            BusName=org.freedesktop.impl.portal.desktop.vexel
            ExecStart=$out/bin/xdg-desktop-portal-vexel
            EOF

            # Same choice as xdg.portal.config.vexel in nix/module.nix, for setups without it.
            cat > $out/share/xdg-desktop-portal/vexel-portals.conf <<EOF
            [preferred]
            default=gtk
            org.freedesktop.impl.portal.FileChooser=vexel;gtk
            org.freedesktop.impl.portal.Screenshot=wlr
            org.freedesktop.impl.portal.ScreenCast=wlr
            EOF

            cat > $out/share/applications/vexel-term.desktop <<EOF
            [Desktop Entry]
            Name=VEXEL Terminal
            Comment=Native GPU-accelerated Wayland terminal emulator
            Exec=$out/bin/vexel-term
            Icon=utilities-terminal
            Type=Application
            Categories=System;TerminalEmulator;
            EOF

            cat > $out/share/applications/vexel-files.desktop <<EOF
            [Desktop Entry]
            Name=VEXEL Files
            Comment=Native dual-pane Wayland file manager
            Exec=$out/bin/vexel-files %U
            Icon=system-file-manager
            Type=Application
            MimeType=inode/directory;
            Categories=System;FileManager;
            EOF

            cat > $out/share/applications/vexel-edit.desktop <<EOF
            [Desktop Entry]
            Name=VEXEL Edit
            Comment=Modal code & text editor with syntax highlighting
            Exec=$out/bin/vexel-edit %F
            Icon=accessories-text-editor
            Type=Application
            MimeType=text/plain;text/markdown;application/json;
            Categories=Utility;TextEditor;Development;
            EOF

            cat > $out/share/applications/vexel-view.desktop <<EOF
            [Desktop Entry]
            Name=VEXEL View
            Comment=Fast native image and PDF viewer
            Exec=$out/bin/vexel-view %F
            Icon=image-x-generic
            Type=Application
            MimeType=image/png;image/jpeg;image/webp;image/gif;image/bmp;image/svg+xml;application/pdf;
            Categories=Graphics;Viewer;
            EOF

            cat > $out/share/applications/vexel-taskmgr.desktop <<EOF
            [Desktop Entry]
            Name=VEXEL Task Manager
            Comment=System performance, process & user service monitor
            Exec=$out/bin/vexel-taskmgr
            Icon=utilities-system-monitor
            Type=Application
            Categories=System;Monitor;
            EOF

            cat > $out/share/applications/vexel-settings.desktop <<EOF
            [Desktop Entry]
            Name=VEXEL Settings
            Comment=Configure display, themes, keyboard, pointer & locale
            Exec=$out/bin/vexel-settings
            Icon=preferences-system
            Type=Application
            Categories=Settings;DesktopSettings;
            EOF

            cat > $out/share/applications/vexel-shot.desktop <<EOF
            [Desktop Entry]
            Name=VEXEL Screenshot
            Comment=Region, window & full-screen capture with annotations
            Exec=$out/bin/vexel-shot
            Icon=applets-screenshooter
            Type=Application
            Categories=Graphics;Utility;
            EOF

            cat > $out/share/applications/vexel-store.desktop <<EOF
            [Desktop Entry]
            Name=VEXEL Store
            Comment=Native NixOS & nixpkgs software manager
            Exec=$out/bin/vexel-store
            Icon=system-software-install
            Type=Application
            Categories=System;PackageManager;
            EOF

            cat > $out/share/applications/vexel-disk.desktop <<EOF
            [Desktop Entry]
            Name=VEXEL Disk
            Comment=Disk space analyzer (Treemap & Sunburst) & system cleanup
            Exec=$out/bin/vexel-disk
            Icon=drive-harddisk
            Type=Application
            Categories=System;Utility;
            EOF

            cat > $out/share/applications/vexel-clip.desktop <<EOF
            [Desktop Entry]
            Name=VEXEL Clipboard
            Comment=Wayland clipboard history manager
            Exec=$out/bin/vexel-clip
            Icon=edit-paste
            Type=Application
            Categories=Utility;
            EOF

            wm_rpath="${pkgs.lib.makeLibraryPath runtimeLibs}"
            client_rpath="${pkgs.lib.makeLibraryPath clientRuntimeLibs}"
            for bin in vexel-wm vexel-shell vexel-ctl vexel-mcp vexel-term vexel-files vexel-view vexel-taskmgr vexel-settings vexel-lock vexel-polkit vexel-shot vexel-clip vexel-edit vexel-store vexel-disk vexel-backup; do
              # Only the compositor needs GPU/input/X11 libraries (and the driver runpath);
              # a short RUNPATH keeps ld.so's library search cheap for every app launch.
              if [ "$bin" = "vexel-wm" ]; then
                patchelf --add-rpath "$wm_rpath" "$out/bin/$bin"
                addDriverRunpath "$out/bin/$bin"
              else
                patchelf --add-rpath "$client_rpath" "$out/bin/$bin"
              fi

              extra_args=()
              if [ "$bin" = "vexel-files" ]; then
                extra_args+=(--suffix PATH : "${pkgs.lib.makeBinPath archiveTools}")
              fi
              if [ "$bin" = "vexel-view" ]; then
                # PDF mode: pdfinfo / pdftoppm / pdftotext.
                extra_args+=(--suffix PATH : "${pkgs.lib.makeBinPath [ pkgs.poppler-utils ]}")
              fi
              if [ "$bin" = "vexel-backup" ]; then
                extra_args+=(--suffix PATH : "${fusermount}/bin")
              fi
              if [ "$bin" = "vexel-wm" ]; then
                extra_args+=(--set-default XKB_CONFIG_ROOT "${pkgs.xkeyboard_config}/share/X11/xkb")
              fi
              wrapProgram "$out/bin/$bin" \
                --set-default VEXEL_THEMES_DIR "$out/share/vexel/themes" \
                --set-default VEXEL_LOCALES_DIR "$out/share/vexel/locales" \
                "''${extra_args[@]}"
            done
          '';

          passthru.providedSessions = [ "vexel" ];
          # `cargo clippy -D warnings` on the prebuilt dependencies (checks.clippy).
          passthru.clippy = craneLib.cargoClippy (commonArgs // {
            inherit cargoArtifacts;
            cargoClippyExtraArgs = "--workspace --all-targets -- -D warnings";
          });

          meta = with pkgs.lib; {
            description = "Lightweight Windows-style Wayland Desktop Environment in Rust";
            license = licenses.mit;
            platforms = platforms.linux;
            mainProgram = "vexel-wm";
          };
        });
    in
    {
      overlays = {
        default = final: _prev: {
          vexel-de = mkVexelPackage final;
        };
        vexel = final: _prev: {
          vexel-de = mkVexelPackage final;
        };
      };

      packages = forAllSystems (pkgs:
        let
          base = {
            default = mkVexelPackage pkgs;
            vexel-de = mkVexelPackage pkgs;
          };
        in
        base // pkgs.lib.optionalAttrs (pkgs.stdenv.hostPlatform.system == "x86_64-linux") {
          iso = self.nixosConfigurations.vexel-iso.config.system.build.isoImage;
        });

      # `nix flake check`: builds the workspace (crane runs `cargo test` in its check phase).
      checks = forAllSystems (pkgs: {
        vexel-de = self.packages.${pkgs.stdenv.hostPlatform.system}.vexel-de;

        # Only the workspace crates are checked; dependencies come from the cached
        # `cargoArtifacts`: `nix build .#checks.x86_64-linux.clippy`.
        clippy = self.packages.${pkgs.stdenv.hostPlatform.system}.vexel-de.clippy;

        # `cargo fmt --check` with the dev shell's rustfmt (both from nixpkgs). Needs only the
        # sources, no dependencies: `nix build .#checks.x86_64-linux.fmt`.
        fmt = pkgs.runCommand "vexel-de-fmt-check"
          {
            nativeBuildInputs = [ pkgs.cargo pkgs.rustfmt ];
            src = pkgs.lib.fileset.toSource {
              root = ./.;
              fileset = pkgs.lib.fileset.unions [ ./Cargo.toml ./Cargo.lock ./crates ];
            };
          }
          ''
            export CARGO_HOME="$TMPDIR/cargo" CARGO_NET_OFFLINE=true
            cd "$src"
            cargo fmt --all --check || {
              echo "Not rustfmt-formatted: run 'cargo fmt --all' in the dev shell." >&2
              exit 1
            }
            touch "$out"
          '';
      });

      devShells = forAllSystems (pkgs:
        let
          fontsConf = mkFontsConf pkgs;
          runtimeLibs = mkRuntimeLibs pkgs;
          devReloadBin = pkgs.runCommand "vexel-dev-reload-bin" {} ''
            mkdir -p $out/bin
            install -m 0755 ${mkDevReloadScript pkgs} $out/bin/vexel-dev-reload
          '';
        in
        {
          default = pkgs.mkShell {
            name = "vexel-de-dev";

            nativeBuildInputs = [ devReloadBin ] ++ (with pkgs; [
              rustc
              cargo
              rustfmt
              clippy
              rust-analyzer
              pkg-config
              clang
              wayland-scanner
              foot
              wl-clipboard
              libarchive
              _7zz
            ]);

            buildInputs = runtimeLibs ++ (with pkgs; [
              wayland-protocols
              pam # vexel-lock links libpam
            ]);

            LD_LIBRARY_PATH = pkgs.lib.makeLibraryPath runtimeLibs;
            FONTCONFIG_FILE = "${fontsConf}";
            RUST_BACKTRACE = "1";

            shellHook = ''
              if [ ! -d /run/opengl-driver/lib/gbm ]; then
                export GBM_BACKENDS_PATH="''${GBM_BACKENDS_PATH:-${pkgs.mesa}/lib/gbm}"
                export LIBGL_DRIVERS_PATH="''${LIBGL_DRIVERS_PATH:-${pkgs.mesa}/lib/dri}"
                export __EGL_VENDOR_LIBRARY_DIRS="''${__EGL_VENDOR_LIBRARY_DIRS:-${pkgs.mesa}/share/glvnd/egl_vendor.d}"
              fi
              echo ""
              echo "  VEXEL DE Dev-Shell aktiv (Rust $(rustc --version | cut -d' ' -f2))"
              echo "  Befehle:"
              echo "    cargo test                       # Workspace-Tests"
              echo "    cargo run -p vexel-wm            # Nested VEXEL WM"
              echo "    cargo run -p vexel-wm -- --outputs 2  # Dual-Monitor-Simulation"
              echo "    nix run .#vm                     # NixOS QEMU-VM direkt in VEXEL DE!"
              echo "    nix build .#iso                  # Bootfähiges Bare-Metal Live-USB Dev-ISO!"
              echo ""
            '';
          };
        });

      nixosModules = {
        default = import ./nix/module.nix { inherit self; };
        vexel = import ./nix/module.nix { inherit self; };
      };

      homeManagerModules = {
        default = import ./nix/home-manager.nix { inherit self; };
        vexel = import ./nix/home-manager.nix { inherit self; };
      };

      # NixOS QEMU/KVM Test-VM booting directly into --release VEXEL DE!
      nixosConfigurations.vexel-vm = nixpkgs.lib.nixosSystem {
        system = "x86_64-linux";
        modules = [
          self.nixosModules.vexel
          ./nix/vm.nix
        ];
      };

      # Bootable Bare-Metal Live-USB ISO with VEXEL DE + Full Rust Dev & Hot-Reload Toolchain!
      nixosConfigurations.vexel-iso = nixpkgs.lib.nixosSystem {
        system = "x86_64-linux";
        modules = [
          self.nixosModules.vexel
          (import ./nix/iso.nix { inherit self mkRuntimeLibs mkFontsConf; })
        ];
      };

      apps.x86_64-linux.vm =
        let
          pkgs = nixpkgs.legacyPackages.x86_64-linux;
          vmRunner = pkgs.writeShellScript "vexel-vm" ''
            # Prevent HiDPI host GTK (e.g. Xft.dpi=192) from double-scaling the QEMU framebuffer!
            export GDK_SCALE=1
            export GDK_DPI_SCALE=1
            # On non-NixOS hosts (e.g. Mint/Ubuntu/Fedora), /run/opengl-driver does not exist,
            # causing Nix-built libgbm/libglvnd/virglrenderer to miss dri_gbm.so & Mesa drivers.
            if [ ! -d /run/opengl-driver/lib/gbm ]; then
              export GBM_BACKENDS_PATH="''${GBM_BACKENDS_PATH:-${pkgs.mesa}/lib/gbm}"
              export LIBGL_DRIVERS_PATH="''${LIBGL_DRIVERS_PATH:-${pkgs.mesa}/lib/dri}"
              export __EGL_VENDOR_LIBRARY_DIRS="''${__EGL_VENDOR_LIBRARY_DIRS:-${pkgs.mesa}/share/glvnd/egl_vendor.d}"
              export LD_LIBRARY_PATH="${pkgs.mesa}/lib''${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
            fi
            # Expose a QMP Unix socket + serial log for automated debugging (vexel-ctl vm / vexel-mcp)
            VM_STATE_DIR="''${VEXEL_VM_DIR:-''${XDG_CACHE_HOME:-$HOME/.cache}/vexel-de/vm}"
            mkdir -p "$VM_STATE_DIR"
            QMP_SOCK="''${VEXEL_VM_QMP_SOCKET:-$VM_STATE_DIR/qmp.sock}"
            SERIAL_LOG="$VM_STATE_DIR/serial.log"
            rm -f "$QMP_SOCK"
            # Per-state-dir SSH key for `vexel-ctl vm ssh`; the guest reads the public half from fw_cfg
            SSH_KEY="$VM_STATE_DIR/ssh_key"
            if [ ! -f "$SSH_KEY" ]; then
              ${pkgs.openssh}/bin/ssh-keygen -q -t ed25519 -N "" -C vexel-vm -f "$SSH_KEY"
            fi
            echo 2222 > "$VM_STATE_DIR/ssh-port"
            echo "Debug bridge: QMP=$QMP_SOCK  Serial=$SERIAL_LOG  SSH=vexel-ctl vm ssh (127.0.0.1:2222)"
            exec ${self.nixosConfigurations.vexel-vm.config.system.build.vm}/bin/run-vexel-vm-vm \
              -qmp "unix:$QMP_SOCK,server=on,wait=off" \
              -serial "file:$SERIAL_LOG" \
              -fw_cfg "name=opt/vexel/ssh_pubkey,file=$SSH_KEY.pub" \
              "$@"
          '';
        in
        {
          type = "app";
          program = "${vmRunner}";
        };
    };
}
