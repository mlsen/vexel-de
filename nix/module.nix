{ self }:
{ config, lib, pkgs, ... }:

let
  cfg = config.programs.vexel;
in
{
  options.programs.vexel = {
    enable = lib.mkEnableOption "VEXEL DE — Lightweight Windows-Style Wayland Desktop Environment";

    package = lib.mkOption {
      type = lib.types.package;
      default = self.packages.${pkgs.stdenv.hostPlatform.system}.default;
      description = "The VEXEL DE package to install.";
    };
  };

  config = lib.mkIf cfg.enable {
    environment.systemPackages = [
      cfg.package
    ];

    services.displayManager.sessionPackages = [
      cfg.package
    ];

    hardware.graphics.enable = true;
    security.polkit.enable = true;

    fonts.packages = with pkgs; [
      inter
      jetbrains-mono
    ];

    xdg.portal = {
      enable = true;
      extraPortals = [ pkgs.xdg-desktop-portal-gtk ];
      config.common.default = "*";
    };
  };
}
