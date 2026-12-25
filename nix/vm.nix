{ config, pkgs, modulesPath, ... }:

{
  imports = [ "${modulesPath}/virtualisation/qemu-vm.nix" ];

  networking.hostName = "vexel-vm";

  # Same network stack as VEXEL OS: Settings and the shell drive the network through nmcli.
  networking.networkmanager.enable = true;

  # Enable VEXEL DE via our first-class NixOS module!
  programs.vexel.enable = true;

  # Match Mint host XKB keyboard layout (US AltGr-Intl + Caps Lock -> Escape)
  services.xserver.xkb = {
    model = "pc105";
    layout = "us";
    variant = "altgr-intl";
    options = "caps:escape,terminate:ctrl_alt_bksp";
  };
  console.useXkbConfig = true;

  # QEMU/KVM VM settings (hardware-accelerated on AMD KVM host)
  virtualisation = {
    memorySize = 4096;
    cores = 4;
    graphics = true;
    diskSize = 16384;
    # Persist /nix/.rw-store on vexel-vm.qcow2 instead of ephemeral tmpfs so
    # nix-profile installs and fetched flake-registry files stay in sync with
    # /nix/var/nix/db and ~/.cache/nix across VM reboots.
    writableStoreUseTmpfs = false;
    resolution = { x = 2560; y = 1440; };
    # Use VirtIO-VGA-GL (VirGL host-GPU 3D acceleration!) at crisp 2560x1440 with SDL
    # + host CPU passthrough (AVX2/FMA/SSE4.2) for fast software rasterizers
    # + VirtIO-PCI tablet for lower pointer latency & higher polling rate than usb-tablet.
    qemu.options = [
      "-cpu host"
      "-vga none"
      "-device virtio-vga-gl,xres=2560,yres=1440"
      "-display sdl,gl=on,show-cursor=off"
      "-device virtio-tablet-pci"
    ];
  };

  # Passwordless dev login on TTY1 -> auto-launch VEXEL DE on DRM/KMS!
  services.getty.autologinUser = "ml";
  users.users.ml = {
    isNormalUser = true;
    extraGroups = [ "wheel" "video" "input" "audio" "networkmanager" ];
    password = "vexel";
  };
  security.sudo.wheelNeedsPassword = false;

  programs.bash.loginShellInit = ''
    if [ -z "$WAYLAND_DISPLAY" ] && [ "$(tty)" = "/dev/tty1" ]; then
      echo "Starting VEXEL DE (DRM/KMS)..."
      VEXEL_DRM_MODE=2560x1440 vexel-wm --scale 1.75 >/tmp/vexel-wm.log 2>&1
    fi
  '';

  programs.fish.loginShellInit = ''
    if test -z "$WAYLAND_DISPLAY"; and test (tty 2>/dev/null; or echo none) = "/dev/tty1"
      echo "Starting VEXEL DE (DRM/KMS)..."
      env VEXEL_DRM_MODE=2560x1440 vexel-wm --scale 1.75 >/tmp/vexel-wm.log 2>&1
    end
  '';

  # Enable Flakes & Nix command out of the box for vexel-store and CLI workflows
  nix.settings = {
    experimental-features = [ "nix-command" "flakes" ];
    trusted-users = [ "root" "ml" ];
  };

  # Compressed in-RAM swap protects the 4 GiB dev VM against OOM kills during heavy Nix evals
  zramSwap.enable = true;

  # Self-heal /nix/var/nix/db against the VM overlayfs on boot so dangling `.drv`
  # entries from older tmpfs boots or host-side GC never break `vexel-store` evals.
  systemd.services.vexel-vm-nix-store-repair = {
    description = "Verify and repair Nix store DB against VM overlayfs";
    # No default dependencies: those order it after basic.target, i.e. after
    # sockets.target, which contains nix-daemon.socket -> ordering cycle, and
    # systemd drops nix-daemon.socket at boot (no nix-daemon in the VM).
    unitConfig.DefaultDependencies = false;
    after = [ "local-fs.target" ];
    before = [ "nix-daemon.service" "nix-daemon.socket" "shutdown.target" ];
    conflicts = [ "shutdown.target" ];
    wantedBy = [ "nix-daemon.socket" "multi-user.target" ];
    serviceConfig = {
      Type = "oneshot";
      RemainAfterExit = true;
    };
    script = ''
      for _ in 1 2 3; do
        if ${config.nix.package}/bin/nix-store --verify --repair; then
          break
        fi
      done || true
    '';
  };

  # SSH for automated testing (`vexel-ctl vm ssh`): key-only, forwarded to 127.0.0.1:2222.
  # The `vm` runner generates a key per VM state dir and hands its public half to
  # the guest via QEMU fw_cfg (opt/vexel/ssh_pubkey); nothing lands in the store.
  services.openssh = {
    enable = true;
    openFirewall = true;
    authorizedKeysFiles = [ "/run/vexel-vm-ssh/%u" ];
    settings = {
      PasswordAuthentication = false;
      KbdInteractiveAuthentication = false;
      PermitRootLogin = "no";
    };
  };
  virtualisation.forwardPorts = [
    { from = "host"; host.address = "127.0.0.1"; host.port = 2222; guest.port = 22; }
  ];
  boot.kernelModules = [ "qemu_fw_cfg" ];
  systemd.services.vexel-vm-ssh-key = {
    description = "Install the host's VM test SSH key from QEMU fw_cfg";
    wantedBy = [ "multi-user.target" ];
    before = [ "sshd.service" ];
    serviceConfig = {
      Type = "oneshot";
      RemainAfterExit = true;
    };
    script = ''
      src=/sys/firmware/qemu_fw_cfg/by_name/opt/vexel/ssh_pubkey/raw
      for _ in $(seq 1 20); do [ -r "$src" ] && break; sleep 0.2; done
      if [ ! -r "$src" ]; then
        echo "no opt/vexel/ssh_pubkey in fw_cfg, SSH login stays disabled"
        exit 0
      fi
      install -d -m 0755 /run/vexel-vm-ssh
      install -m 0600 -o ml -g users "$src" /run/vexel-vm-ssh/ml
    '';
  };

  # Audio & D-Bus services used by VEXEL DE
  security.rtkit.enable = true;
  services.pipewire = {
    enable = true;
    alsa.enable = true;
    pulse.enable = true;
  };

  environment.systemPackages = with pkgs; [
    foot
    wayland-utils
    libnotify
    wireplumber
    htop
    git
    file
  ];

  environment.sessionVariables = {
    XDG_SESSION_TYPE = "wayland";
    WLR_NO_HARDWARE_CURSORS = "1";
  };

  system.stateVersion = "26.11";
}
