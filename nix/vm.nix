{ config, pkgs, modulesPath, ... }:

{
  imports = [ "${modulesPath}/virtualisation/qemu-vm.nix" ];

  networking.hostName = "vexel-vm";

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
    diskSize = 8192;
    resolution = { x = 2560; y = 1440; };
    # Use VirtIO-VGA-GL (VirGL host-GPU 3D acceleration!) at crisp 2560x1440 with SDL
    # + VirtIO-PCI tablet for lower pointer latency & higher polling rate than usb-tablet.
    qemu.options = [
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
    extraGroups = [ "wheel" "video" "input" "audio" ];
    password = "vexel";
  };
  security.sudo.wheelNeedsPassword = false;

  programs.bash.loginShellInit = ''
    if [ -z "$WAYLAND_DISPLAY" ] && [ "$(tty)" = "/dev/tty1" ]; then
      echo "Starting VEXEL DE (DRM/KMS)..."
      VEXEL_DRM_MODE=2560x1440 vexel-wm --scale 1.75 2>&1 | tee /tmp/vexel-wm.log
    fi
  '';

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

  system.stateVersion = "25.05";
}
