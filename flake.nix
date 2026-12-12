{
  description = "VEXEL DE — Lightweight Windows-Style Wayland Desktop Environment in Rust";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
  };

  outputs = { self, nixpkgs }:
    let
      systems = [ "x86_64-linux" "aarch64-linux" ];
      forAllSystems = f: nixpkgs.lib.genAttrs systems (system: f nixpkgs.legacyPackages.${system});

      mkRuntimeLibs = pkgs: with pkgs; [
        wayland
        libxkbcommon
        libinput
        seatd
        udev
        libgbm
        mesa
        libGL
        libglvnd
        pixman
        pipewire
        dbus
        fontconfig
        freetype
        libx11
        libxcursor
        libxi
        libxrandr
      ];

      mkFontsConf = pkgs: pkgs.writeText "vexel-fonts.conf" ''
        <?xml version="1.0"?>
        <!DOCTYPE fontconfig SYSTEM "urn:fontconfig:fonts.dtd">
        <fontconfig>
          <cachedir prefix="xdg">vexel-fontconfig</cachedir>
          <dir>${pkgs.jetbrains-mono}/share/fonts</dir>
          <dir>${pkgs.inter}/share/fonts</dir>
          <alias>
            <family>monospace</family>
            <prefer><family>JetBrains Mono</family></prefer>
          </alias>
          <alias>
            <family>sans-serif</family>
            <prefer><family>Inter</family></prefer>
          </alias>
        </fontconfig>
      '';

      mkVexelPackage = pkgs:
        let
          runtimeLibs = mkRuntimeLibs pkgs;
          fontsConf = mkFontsConf pkgs;
        in
        pkgs.rustPlatform.buildRustPackage {
          pname = "vexel-de";
          version = "0.1.0";
          src = self;

          cargoLock = {
            lockFile = ./Cargo.lock;
          };

          FONTCONFIG_FILE = "${fontsConf}";
          XDG_CACHE_HOME = "/tmp/vexel-build-cache";

          nativeBuildInputs = with pkgs; [
            pkg-config
            clang
            wayland-scanner
            makeWrapper
          ];

          buildInputs = runtimeLibs ++ (with pkgs; [
            wayland-protocols
          ]);

          preCheck = ''
            export LD_LIBRARY_PATH="${pkgs.lib.makeLibraryPath runtimeLibs}"
            export XKB_CONFIG_ROOT="${pkgs.xkeyboard_config}/share/X11/xkb"
          '';

          # Runtime library search path for dlopen'd Wayland/EGL/GLES/XKB libs
          postFixup = ''
            mkdir -p $out/share/vexel/themes $out/share/wayland-sessions
            cp -r themes/*.toml $out/share/vexel/themes/
            cp config/vexel.kdl $out/share/vexel/vexel.kdl

            cat > $out/share/wayland-sessions/vexel.desktop <<EOF
            [Desktop Entry]
            Name=VEXEL DE
            Comment=Lightweight Windows-Style Wayland Desktop Environment
            Exec=$out/bin/vexel-wm
            Type=Application
            DesktopNames=VEXEL
            EOF

            for bin in vexel-wm vexel-shell vexel-term vexel-files vexel-view vexel-taskmgr vexel-settings vexel-lock vexel-polkit vexel-shot vexel-clip vexel-edit; do
              wrapProgram $out/bin/$bin \
                --prefix LD_LIBRARY_PATH : "${pkgs.lib.makeLibraryPath runtimeLibs}" \
                --set-default VEXEL_THEMES_DIR "$out/share/vexel/themes"
            done
          '';

          passthru.providedSessions = [ "vexel" ];

          meta = with pkgs.lib; {
            description = "Lightweight Windows-style Wayland Desktop Environment in Rust";
            license = licenses.mit;
            platforms = platforms.linux;
            mainProgram = "vexel-wm";
          };
        };
    in
    {
      packages = forAllSystems (pkgs: {
        default = mkVexelPackage pkgs;
        vexel-de = mkVexelPackage pkgs;
      });

      devShells = forAllSystems (pkgs:
        let
          fontsConf = mkFontsConf pkgs;
          runtimeLibs = mkRuntimeLibs pkgs;
        in
        {
          default = pkgs.mkShell {
            name = "vexel-de-dev";

            nativeBuildInputs = with pkgs; [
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
            ];

            buildInputs = runtimeLibs ++ (with pkgs; [
              wayland-protocols
            ]);

            LD_LIBRARY_PATH = pkgs.lib.makeLibraryPath runtimeLibs;
            FONTCONFIG_FILE = "${fontsConf}";
            RUST_BACKTRACE = "1";

            shellHook = ''
              echo ""
              echo "  VEXEL DE Dev-Shell aktiv (Rust $(rustc --version | cut -d' ' -f2))"
              echo "  Befehle:"
              echo "    cargo test                       # Workspace-Tests"
              echo "    cargo run -p vexel-wm            # Nested VEXEL WM"
              echo "    cargo run -p vexel-wm -- --outputs 2  # Dual-Monitor-Simulation"
              echo "    nix run .#vm                     # NixOS QEMU-VM direkt in VEXEL DE!"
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

      apps.x86_64-linux.vm =
        let
          pkgs = nixpkgs.legacyPackages.x86_64-linux;
          vmRunner = pkgs.writeShellScript "vexel-vm" ''
            # Prevent HiDPI host GTK (e.g. Xft.dpi=192) from double-scaling the QEMU framebuffer!
            export GDK_SCALE=1
            export GDK_DPI_SCALE=1
            exec ${self.nixosConfigurations.vexel-vm.config.system.build.vm}/bin/run-vexel-vm-vm "$@"
          '';
        in
        {
          type = "app";
          program = "${vmRunner}";
        };
    };
}
