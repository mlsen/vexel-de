{ self }:
{ config, lib, pkgs, ... }:

let
  cfg = config.programs.vexel;

  outputsBlock =
    if cfg.outputScales == { } then
      ""
    else
      ''
        outputs {
        ${lib.concatStringsSep "\n" (
          lib.mapAttrsToList (name: scale: ''    output "${name}" { scale ${toString scale}; }'') cfg.outputScales
        )}
        }
      '';

  colorSchemeLine =
    if cfg.colorScheme == "auto" then
      ""
    else
      ''color-scheme "${cfg.colorScheme}"
'';

  localeLine =
    if cfg.locale == "auto" then
      ""
    else
      ''locale "${cfg.locale}"
'';

  generatedKdl = ''
    // Managed by VEXEL DE Home-Manager module
    theme "${cfg.theme}"
    ${colorSchemeLine}${localeLine}ui {
        scale ${toString cfg.scale}
    }

    ${outputsBlock}
    ${cfg.extraConfig}
  '';
in
{
  options.programs.vexel = {
    enable = lib.mkEnableOption "VEXEL DE user configuration";

    package = lib.mkOption {
      type = lib.types.package;
      default = self.packages.${pkgs.stdenv.hostPlatform.system}.default;
      description = "The VEXEL DE package to install in the user profile.";
    };

    theme = lib.mkOption {
      type = lib.types.enum [
        "slate-carbon"
        "frosted-fluent"
        "crisp-daylight"
        "catppuccin-latte"
        "catppuccin-frappe"
        "catppuccin-macchiato"
        "catppuccin-mocha"
      ];
      default = "slate-carbon";
      description = "Active VEXEL DE theme.";
    };

    colorScheme = lib.mkOption {
      type = lib.types.enum [ "auto" "dark" "light" ];
      default = "auto";
      description = "System/app Light or Dark mode preference for xdg-desktop-portal and GTK3/4 (\"auto\" follows the active theme).";
    };

    locale = lib.mkOption {
      type = lib.types.str;
      default = "auto";
      example = "de";
      description = "UI locale (\"auto\", \"en\", \"de\", or custom locale code).";
    };

    scale = lib.mkOption {
      type = lib.types.float;
      default = 1.25;
      description = "Global UI & fractional output scale factor.";
    };

    outputScales = lib.mkOption {
      type = lib.types.attrsOf lib.types.float;
      default = { };
      example = { "HDMIA-1" = 1.75; "DisplayPort-1" = 1.0; };
      description = "Optional per-monitor fractional scale overrides.";
    };

    extraConfig = lib.mkOption {
      type = lib.types.lines;
      default = "";
      description = "Additional raw KDL configuration (e.g. custom keybinds block).";
    };
  };

  config = lib.mkIf cfg.enable {
    home.packages = [
      cfg.package
      pkgs.wl-clipboard
    ];

    xdg.configFile."vexel/vexel.kdl".text = generatedKdl;
  };
}
