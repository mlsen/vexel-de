{ config, pkgs, modulesPath, ... }:

{
  imports = [ "${modulesPath}/virtualisation/qemu-vm.nix" ];

  networking.hostName = "vexel-vm";

  # QEMU/KVM VM settings (hardware-accelerated on AMD KVM host)
  virtualisation = {
    memorySize = 4096;
    cores = 4;
    graphics = true;
    diskSize = 8192;
  };

  hardware.graphics.enable = true;

  # Passwordless dev login on TTY1
  services.getty.autologinUser = "ml";
  users.users.ml = {
    isNormalUser = true;
    extraGroups = [ "wheel" "video" "input" "audio" ];
    password = "vexel";
  };
  security.sudo.wheelNeedsPassword = false;

  # Audio & D-Bus services used by VEXEL DE
  security.rtkit.enable = true;
  services.pipewire = {
    enable = true;
    alsa.enable = true;
    pulse.enable = true;
  };
  security.polkit.enable = true;

  # Fonts & lightweight Wayland test apps
  fonts.packages = with pkgs; [
    inter
    jetbrains-mono
  ];

  environment.systemPackages = with pkgs; [
    foot
    wayland-utils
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
