{ self, mkRuntimeLibs, mkFontsConf }:
{ config, lib, pkgs, modulesPath, ... }:

let
  runtimeLibs = mkRuntimeLibs pkgs;
  buildDevInputs = runtimeLibs ++ (with pkgs; [
    wayland-protocols
  ]);
  fontsConf = mkFontsConf pkgs;

  # Pre-wired pkg-config & linker paths baked right into the Live-ISO so
  # `cargo build` and `vexel-dev-reload` work offline with zero `nix develop` wait!
  devPkgConfigPath = lib.makeSearchPathOutput "dev" "lib/pkgconfig" buildDevInputs
    + ":" + lib.makeSearchPathOutput "dev" "share/pkgconfig" buildDevInputs
    + ":" + lib.makeSearchPath "lib/pkgconfig" buildDevInputs
    + ":" + lib.makeSearchPath "share/pkgconfig" buildDevInputs;
  devLibraryPath = lib.makeLibraryPath runtimeLibs;
  vexelPkg = config.programs.vexel.package;
  xkbConfigRoot = "${pkgs.xkeyboard_config}/share/X11/xkb";
  devRustFlags = "-C link-arg=-Wl,-rpath,/run/opengl-driver/lib:${devLibraryPath}";

  vexelDevShell = pkgs.writeShellScriptBin "vexel-dev-shell" ''
    export PKG_CONFIG_PATH="${devPkgConfigPath}''${PKG_CONFIG_PATH:+:$PKG_CONFIG_PATH}"
    export LIBRARY_PATH="${devLibraryPath}''${LIBRARY_PATH:+:$LIBRARY_PATH}"
    export CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS="${devRustFlags}"
    export FONTCONFIG_FILE="${fontsConf}"
    export XKB_CONFIG_ROOT="${xkbConfigRoot}"
    export VEXEL_THEMES_DIR="${vexelPkg}/share/vexel/themes"
    export VEXEL_LOCALES_DIR="${vexelPkg}/share/vexel/locales"
    export RUST_BACKTRACE=1
    if [ "$#" -gt 0 ]; then
      exec "$@"
    fi
    echo "VEXEL Live-Dev Shell aktiv (rustc $(rustc --version | cut -d' ' -f2))"
    echo "Schnell-Reload: vexel-dev-reload [shell|files|term|settings|edit|wm|all]"
    exec "''${SHELL:-bash}" -i
  '';

  liveDefaultKdl = pkgs.writeText "vexel-live.kdl" ''
    // VEXEL DE Live-USB Standard-Konfiguration (~/.config/vexel/vexel.kdl)
    // Super+K wechselt live zwischen US AltGr-Intl und DE!
    // Keine feste ui { scale } -> DRM EDID Auto-DPI skaliert ThinkPad & 4K-Monitore automatisch.
    theme "catppuccin-frappe"

    input {
        keyboard {
            model "pc105"
            layout "us,de"
            variant "altgr-intl,"
            options "caps:escape,terminate:ctrl_alt_bksp"
        }
    }

    pinned {
        app "vexel-term"
        app "vexel-files"
        app "vexel-edit"
        app "vexel-store"
        app "vexel-settings"
    }

    keybinds {
        bind "Super+Space" { toggle-launcher; }
        bind "Super+period" { toggle-emoji; }
        bind "Super+d" { toggle-start-menu; }
        bind "Super+Return" { spawn "vexel-term"; }
        bind "Super+e" { spawn "vexel-files"; }
        bind "Super+i" { spawn "vexel-settings"; }
        bind "Super+l" { spawn "vexel-lock"; }
        bind "Super+v" { spawn "vexel-clip"; }
        bind "Super+Shift+s" { spawn "vexel-shot"; }
        bind "Print" { spawn "vexel-shot"; }
        bind "Ctrl+Shift+Escape" { spawn "vexel-taskmgr"; }
        bind "Super+Left" { snap "left"; }
        bind "Super+Right" { snap "right"; }
        bind "Super+Up" { toggle-maximize; }
        bind "Super+Down" { minimize-or-unmaximize; }
        bind "Super+Shift+Left" { move-to-monitor-prev; }
        bind "Super+Shift+Right" { move-to-monitor-next; }
        bind "Super+Ctrl+Shift+Left" { move-to-desktop-prev; }
        bind "Super+Ctrl+Shift+Right" { move-to-desktop-next; }
        bind "Super+q" { close-focused; }
        bind "Alt+F4" { close-focused; }
        bind "Super+7" { scale 1.25; }
        bind "Super+8" { scale 1.5; }
        bind "Super+9" { scale 1.75; }
        bind "Super+0" { scale 2.0; }
        bind "Super+Ctrl+Left" { desktop-prev; }
        bind "Super+Ctrl+Right" { desktop-next; }
        bind "Super+Ctrl+1" { desktop 1; }
        bind "Super+Ctrl+2" { desktop 2; }
        bind "Super+Ctrl+3" { desktop 3; }
        bind "Super+Ctrl+4" { desktop 4; }
        bind "Super+Ctrl+Shift+1" { move-to-desktop 1; }
        bind "Super+Ctrl+Shift+2" { move-to-desktop 2; }
        bind "Super+Ctrl+Shift+3" { move-to-desktop 3; }
        bind "Super+Ctrl+Shift+4" { move-to-desktop 4; }
        bind "Super+Ctrl+s" { toggle-sticky; }
        bind "Super+k" { switch-layout; }
        bind "Super+Shift+r" { reload; }
    }
  '';
in
{
  imports = [
    "${modulesPath}/installer/cd-dvd/installation-cd-minimal.nix"
  ];

  isoImage = {
    edition = "vexel-de";
    # Fast compression & rapid live-USB boot decompression
    squashfsCompression = "zstd -Xcompression-level 6";
  };

  networking.hostName = "vexel-live";
  time.timeZone = "Europe/Berlin";

  # Console TTY2..6 keyboard layout (US AltGr-Intl + Caps Lock -> Escape)
  services.xserver.xkb = {
    model = "pc105";
    layout = "us";
    variant = "altgr-intl";
    options = "caps:escape,terminate:ctrl_alt_bksp";
  };
  console.useXkbConfig = true;

  # Enable VEXEL DE via our NixOS module
  programs.vexel = {
    enable = true;
    enableUpdateChecks = false;
  };
  fonts.fontconfig.enable = lib.mkForce true;

  # Broad Bare-Metal & Laptop (ThinkPad T590 Intel + Desktop Radeon RX 6800 amdgpu) support
  boot.zfs.forceImportRoot = false;
  hardware.enableRedistributableFirmware = true;
  hardware.cpu.intel.updateMicrocode = true;
  hardware.cpu.amd.updateMicrocode = true;
  hardware.graphics = {
    enable = true;
    enable32Bit = true;
    extraPackages = with pkgs; [
      intel-media-driver
      intel-vaapi-driver
      vpl-gpu-rt
    ];
  };
  hardware.bluetooth = {
    enable = true;
    powerOnBoot = true;
  };
  services.upower.enable = true;
  services.power-profiles-daemon.enable = true;
  services.thermald.enable = true;
  zramSwap.enable = true;

  # Allow running prebuilt Linux binaries (e.g. agy / Antigravity CLI) directly in Live-USB
  programs.nix-ld = {
    enable = true;
    libraries = with pkgs; [
      stdenv.cc.cc.lib
      zlib
      openssl
      curl
      glib
      libGL
      wayland
      libxkbcommon
      fontconfig
      freetype
      dbus
      expat
      libx11
    ];
  };

  # SSH server with authorized public key for remote debugging, log tailing & live reloads
  services.openssh = {
    enable = true;
    settings = {
      PasswordAuthentication = false;
      KbdInteractiveAuthentication = false;
      PermitRootLogin = "no";
    };
  };

  # NetworkManager (replaces minimal-ISO wpa_supplicant to avoid conflict)
  networking.wireless.enable = lib.mkForce false;
  networking.networkmanager.enable = true;

  # PipeWire + WirePlumber audio
  security.rtkit.enable = true;
  services.pipewire = {
    enable = true;
    alsa.enable = true;
    pulse.enable = true;
    wireplumber.enable = true;
  };

  # Enable Flakes & Nix command right out of the box for nixos-install --flake & hacking
  nix.settings = {
    experimental-features = [ "nix-command" "flakes" ];
    trusted-users = [ "root" "nixos" ];
  };

  # Live user permissions for DRM, libinput, backlight, audio, NetworkManager & SSH key
  # Password "vexel" enables vexel-lock & vexel-polkit out of the box (TTY1 still autologins!)
  users.users.nixos = {
    initialHashedPassword = lib.mkForce null;
    password = "vexel";
    extraGroups = [
      "wheel"
      "video"
      "render"
      "input"
      "audio"
      "networkmanager"
    ];
    openssh.authorizedKeys.keys = [
      "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAID/mqA86HcC6TkuUJUd+53IJFt9IYka6WgtI7LIuUsrU ml@mlsn.me"
    ];
  };

  # Autologin on TTY1 -> launch VEXEL DE with hot-restart supervisor loop
  services.getty.autologinUser = lib.mkForce "nixos";

  programs.bash.loginShellInit = ''
    if [ ! -f "$HOME/.config/vexel/vexel.kdl" ]; then
      mkdir -p "$HOME/.config/vexel"
      cp ${liveDefaultKdl} "$HOME/.config/vexel/vexel.kdl"
      chmod 644 "$HOME/.config/vexel/vexel.kdl"
    fi

    if [ -z "$WAYLAND_DISPLAY" ] && [ "$(tty)" = "/dev/tty1" ]; then
      RUNTIME_DIR="''${XDG_RUNTIME_DIR:-/tmp}"
      echo "$$" > "$RUNTIME_DIR/vexel-supervisor.pid"
      trap 'rm -f "$RUNTIME_DIR/vexel-supervisor.pid"' EXIT
      while true; do
        rm -f "$RUNTIME_DIR/vexel-restart-wm" /tmp/vexel-restart-wm
        WM_BIN="vexel-wm"
        if [ -x "$RUNTIME_DIR/vexel-dev-wm" ]; then
          WM_BIN="$RUNTIME_DIR/vexel-dev-wm"
        elif [ -x /tmp/vexel-dev-wm ]; then
          WM_BIN="/tmp/vexel-dev-wm"
        fi
        echo "Starting VEXEL DE ($WM_BIN) on DRM/KMS (log: /tmp/vexel-wm.log)..."
        # Direct file redirect instead of `| tee` so background children cannot hold the pipe open!
        "$WM_BIN" >/tmp/vexel-wm.log 2>&1
        if [ -f "$RUNTIME_DIR/vexel-restart-wm" ] || [ -f /tmp/vexel-restart-wm ]; then
          echo "Restarting VEXEL WM for live dev reload..."
          sleep 0.2
          continue
        fi
        break
      done
    fi
  '';

  programs.fish.loginShellInit = ''
    if not test -f "$HOME/.config/vexel/vexel.kdl"
      mkdir -p "$HOME/.config/vexel"
      cp ${liveDefaultKdl} "$HOME/.config/vexel/vexel.kdl"
      chmod 644 "$HOME/.config/vexel/vexel.kdl"
    end

    if test -z "$WAYLAND_DISPLAY"; and test (tty 2>/dev/null; or echo none) = "/dev/tty1"
      set -l RUNTIME_DIR "$XDG_RUNTIME_DIR"
      if test -z "$RUNTIME_DIR"
        set RUNTIME_DIR /tmp
      end
      echo $fish_pid > "$RUNTIME_DIR/vexel-supervisor.pid"
      function __vexel_cleanup_supervisor --on-signal TERM --on-signal HUP --on-event fish_exit
        rm -f "$RUNTIME_DIR/vexel-supervisor.pid"
      end
      while true
        rm -f "$RUNTIME_DIR/vexel-restart-wm" /tmp/vexel-restart-wm
        set -l WM_BIN vexel-wm
        if test -x "$RUNTIME_DIR/vexel-dev-wm"
          set WM_BIN "$RUNTIME_DIR/vexel-dev-wm"
        else if test -x /tmp/vexel-dev-wm
          set WM_BIN /tmp/vexel-dev-wm
        end
        echo "Starting VEXEL DE ($WM_BIN) on DRM/KMS (log: /tmp/vexel-wm.log)..."
        # Direct file redirect instead of `| tee` so background children cannot hold the pipe open!
        $WM_BIN >/tmp/vexel-wm.log 2>&1
        if test -f "$RUNTIME_DIR/vexel-restart-wm"; or test -f /tmp/vexel-restart-wm
          echo "Restarting VEXEL WM for live dev reload..."
          sleep 0.2
          continue
        end
        break
      end
      rm -f "$RUNTIME_DIR/vexel-supervisor.pid"
    end
  '';

  # Export pkg-config, RPATH RUSTFLAGS & VEXEL asset paths so `cargo build` and
  # `vexel-dev-reload` binaries run cleanly without overriding system /etc/fonts/fonts.conf
  environment.variables = {
    PKG_CONFIG_PATH = devPkgConfigPath;
    LIBRARY_PATH = devLibraryPath;
    CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS = devRustFlags;
    XKB_CONFIG_ROOT = xkbConfigRoot;
    VEXEL_THEMES_DIR = "${vexelPkg}/share/vexel/themes";
    VEXEL_LOCALES_DIR = "${vexelPkg}/share/vexel/locales";
  };

  # Desktop + Bare-Metal Installer + Full Live Rust/Go/Node Dev Toolchain
  environment.systemPackages = with pkgs; [
    # Live Rust dev & VEXEL hot-reload helpers
    vexelDevShell
    rustc
    cargo
    rustfmt
    clippy
    rust-analyzer
    pkg-config
    clang
    wayland-scanner

    # Go & Node.js dev toolchains
    go
    gopls
    delve
    golangci-lint
    nodejs
    pnpm
    python3

    # CLI, Git & Nix workflow tools
    git
    gh
    lazygit
    ripgrep
    fd
    fzf
    bat
    eza
    jq
    rsync
    tmux
    neovim
    curl
    wget
    nh
    nix-output-monitor

    # Desktop, browser, ThinkPad & Radeon RX 6800 diagnostics
    firefox
    foot
    pavucontrol
    networkmanagerapplet
    wayland-utils
    wev
    mesa-demos
    vulkan-tools
    libva-utils
    radeontop
    mpv
    libnotify
    wireplumber
    bluez
    htop
    btop
    file

    # Bare-metal NixOS installation & disk diagnostics
    parted
    gptfdisk
    btrfs-progs
    dosfstools
    e2fsprogs
    nvme-cli
    pciutils
    usbutils
  ];

  system.stateVersion = "26.11";
}
