{
  description = "VEXEL DE — Lightweight Windows-Style Wayland Desktop Environment in Rust";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
  };

  outputs = { self, nixpkgs }:
    let
      systems = [ "x86_64-linux" "aarch64-linux" ];
      forAllSystems = f: nixpkgs.lib.genAttrs systems (system: f nixpkgs.legacyPackages.${system});
    in
    {
      devShells = forAllSystems (pkgs:
        let
          fontsConf = pkgs.writeText "vexel-fonts.conf" ''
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
          runtimeLibs = with pkgs; [
            wayland
            libxkbcommon
            libinput
            seatd
            udev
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
              echo "    cargo test               # Workspace-Tests (Theme & IPC)"
              echo "    cargo run -p vexel-wm    # VEXEL WM starten"
              echo "    cargo run -p vexel-ctl -- ping"
              echo "    nix run .#vm             # NixOS QEMU-Test-VM booten"
              echo ""
            '';
          };
        });

      # Minimal NixOS QEMU/KVM Test-VM for Wayland / DRM / Session testing
      nixosConfigurations.vexel-vm = nixpkgs.lib.nixosSystem {
        system = "x86_64-linux";
        modules = [ ./nix/vm.nix ];
      };

      apps.x86_64-linux.vm = {
        type = "app";
        program = "${self.nixosConfigurations.vexel-vm.config.system.build.vm}/bin/run-vexel-vm-vm";
      };
    };
}
