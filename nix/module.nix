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

    enableXWayland = lib.mkOption {
      type = lib.types.bool;
      default = true;
      description = "Install xwayland-satellite for seamless X11 app & game compatibility.";
    };

    enablePortals = lib.mkOption {
      type = lib.types.bool;
      default = true;
      description = "Enable xdg-desktop-portal (GTK + WLR) for file dialogs, dark-mode sync, and screensharing.";
    };

    enablePolkit = lib.mkOption {
      type = lib.types.bool;
      default = true;
      description = "Enable PolicyKit & PAM integration for vexel-polkit and vexel-lock.";
    };

    enableNetworkShares = lib.mkOption {
      type = lib.types.bool;
      default = true;
      description = "Install SMB/CIFS and NFS client utilities (cifs-utils, nfs-utils, gvfs) for vexel-files network share mounting.";
    };
  };

  config = lib.mkIf cfg.enable {
    environment.systemPackages = [
      cfg.package
      pkgs.wl-clipboard
    ] ++ lib.optionals cfg.enableXWayland [
      pkgs.xwayland-satellite
    ] ++ lib.optionals cfg.enableNetworkShares [
      pkgs.cifs-utils
      pkgs.nfs-utils
      pkgs.samba
    ];

    services.gvfs.enable = lib.mkIf cfg.enableNetworkShares true;

    services.displayManager.sessionPackages = [
      cfg.package
    ];

    hardware.graphics.enable = true;

    security.polkit.enable = lib.mkIf cfg.enablePolkit true;
    security.pam.services.vexel-lock = lib.mkIf cfg.enablePolkit { };

    fonts.packages = with pkgs; [
      inter
      jetbrains-mono
    ];

    xdg.portal = lib.mkIf cfg.enablePortals {
      enable = true;
      extraPortals = with pkgs; [
        xdg-desktop-portal-gtk
        xdg-desktop-portal-wlr
      ];
      config = {
        common.default = [ "gtk" ];
        vexel = {
          default = [ "gtk" ];
          "org.freedesktop.impl.portal.Screenshot" = [ "wlr" ];
          "org.freedesktop.impl.portal.ScreenCast" = [ "wlr" ];
        };
      };
    };

    environment.sessionVariables = {
      XDG_CURRENT_DESKTOP = "VEXEL";
      XDG_SESSION_TYPE = "wayland";
      NIXOS_OZONE_WL = "1";
    };
  };
}
