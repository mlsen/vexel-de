{ self }:
{ config, lib, pkgs, ... }:

let
  cfg = config.programs.vexel;

  # Pre-generate Starship's full Fish init script at Nix build time so opening a new
  # terminal tab never spawns `starship init fish` twice + `psub` temp FIFOs at runtime!
  starshipInitFish = pkgs.runCommand "vexel-starship-init.fish" { } ''
    ${pkgs.starship}/bin/starship init fish --print-full-init > $out
  '';

  # Ship only the 2 Bibata cursor variants offered in vexel-settings (~53 MiB instead of all 12 / 322 MiB)
  bibataModernCursors = pkgs.runCommand "bibata-modern-cursors" { } ''
    mkdir -p $out/share/icons
    cp -r ${pkgs.bibata-cursors}/share/icons/Bibata-Modern-Classic $out/share/icons/
    cp -r ${pkgs.bibata-cursors}/share/icons/Bibata-Modern-Ice $out/share/icons/
  '';

  # Opens the folder of a drive from udiskie's notification. In its own scope: a restart of the
  # udiskie service would close the window otherwise.
  openMountedDrive = pkgs.writeShellScript "vexel-open-mounted-drive" ''
    exec ${pkgs.systemd}/bin/systemd-run --user --scope --collect --quiet --slice=app.slice \
      -- ${pkgs.xdg-utils}/bin/xdg-open "$1"
  '';

  # PDF previews for vexel-files: first page via pdftoppm, as a freedesktop
  # .thumbnailer (poppler itself ships none; evince's would pull in GTK).
  pdfThumbnailerBin = pkgs.writeShellScript "vexel-pdf-thumbnailer" ''
    # vexel-pdf-thumbnailer SIZE INPUT OUTPUT
    set -eu
    tmp=$(mktemp -d)
    trap 'rm -rf "$tmp"' EXIT
    ${pkgs.poppler-utils}/bin/pdftoppm -cropbox -png -singlefile -f 1 -l 1 -scale-to "$1" -- "$2" "$tmp/page"
    mv "$tmp/page.png" "$3"
  '';
  pdfThumbnailer = pkgs.writeTextDir "share/thumbnailers/vexel-pdf.thumbnailer" ''
    [Thumbnailer Entry]
    TryExec=${pdfThumbnailerBin}
    Exec=${pdfThumbnailerBin} %s %i %o
    MimeType=application/pdf;application/x-pdf;
  '';

  # Lightweight Wayland-native SSH passphrase prompt used when sshAgent = "openssh"
  zenityAskPass = pkgs.writeShellScript "vexel-ssh-askpass" ''
    exec ${pkgs.zenity}/bin/zenity --password --title="VEXEL SSH" --text="''${1:-Enter SSH passphrase:}"
  '';

  # Fallback Starship Agnoster Powerline theme (Catppuccin Frappé palette) used before
  # vexel-wm writes ~/.config/vexel/generated/starship.toml for the active theme.
  agnosterStarshipToml = ''
    # VEXEL DE — Agnoster Powerline Prompt (Catppuccin Frappé fallback)
    # Override anytime by creating ~/.config/starship.toml or setting STARSHIP_CONFIG.
    add_newline = false
    scan_timeout = 10
    command_timeout = 500

    format = """\
    $status\
    $username\
    $hostname\
    $directory\
    $git_branch\
    $git_status\
    $nix_shell\
    $cmd_duration\
    [](fg:prev_bg) \
    """

    [status]
    disabled = false
    symbol = "✘"
    format = "[ $symbol](bold fg:#e78284 bg:#414559)"

    [username]
    show_always = true
    style_user = "fg:#c6d0f5 bg:#414559"
    style_root = "bold fg:#e5c890 bg:#414559"
    format = "[ $user]($style)"

    [hostname]
    ssh_only = false
    style = "fg:#a5adce bg:#414559"
    format = "[@$hostname ]($style)"

    [directory]
    style = "bold fg:#232634 bg:#8caaee"
    read_only = "  "
    read_only_style = "fg:#e5c890 bg:#8caaee"
    truncation_length = 3
    truncation_symbol = "…/"
    format = "[](fg:prev_bg bg:#8caaee)[ $path ]($style)[$read_only]($read_only_style)"

    [git_branch]
    symbol = " "
    style = "fg:#232634 bg:#a6d189"
    format = "[](fg:prev_bg bg:#a6d189)[ $symbol$branch ]($style)"

    [git_status]
    style = "bold fg:#232634 bg:#a6d189"
    format = "([$all_status$ahead_behind ]($style))"

    [nix_shell]
    symbol = "❄ "
    style = "fg:#232634 bg:#85c1dc"
    format = "[](fg:prev_bg bg:#85c1dc)[ $symbol$state ]($style)"

    [cmd_duration]
    min_time = 2000
    style = "fg:#232634 bg:#e5c890"
    format = "[](fg:prev_bg bg:#e5c890)[ ⏱ $duration ]($style)"
  '';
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
      description = "Enable xdg-desktop-portal (VEXEL file chooser, GTK + WLR) for file dialogs, dark-mode sync, and screensharing.";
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

    enableBacklight = lib.mkOption {
      type = lib.types.bool;
      default = true;
      description = "Install brightnessctl and backlight udev rules for laptop display brightness keys and Quick Settings slider.";
    };

    enableAutoMount = lib.mkOption {
      type = lib.types.bool;
      default = true;
      description = "Enable udiskie user service to automatically mount removable USB drives with desktop notification toasts.";
    };

    enableUpdateChecks = lib.mkOption {
      type = lib.types.bool;
      default = true;
      description = "Enable periodic lightweight background update checks (systemd user timer calling vexel-store --check-updates --notify).";
    };

    enableBackup = lib.mkOption {
      type = lib.types.bool;
      default = true;
      description = ''
        Install restic and the user timer that backs the home folder up. Nothing is backed
        up before a target is set up on the Backup page of VEXEL Settings.
      '';
    };

    enableVpn = lib.mkOption {
      type = lib.types.bool;
      default = true;
      description = ''
        Install NetworkManager's OpenVPN plugin, which VEXEL Settings needs to import and
        connect .ovpn profiles. WireGuard works without it.
      '';
    };

    enableFileTools = lib.mkOption {
      type = lib.types.bool;
      default = true;
      description = ''
        Install the helpers vexel-files uses when present: ripgrep (content search),
        7-Zip, libarchive and unzip (archives), pigz/xz/zstd (compression), and
        thumbnailers for videos (ffmpegthumbnailer) and PDFs (poppler). Without them
        vexel-files falls back to grep, its built-in zip support and no video/PDF previews.
      '';
    };

    enableOcr = lib.mkOption {
      type = lib.types.bool;
      default = false;
      description = "Install tesseract for local text extraction (OCR) inside vexel-shot.";
    };

    enableScreenRecording = lib.mkOption {
      type = lib.types.bool;
      default = false;
      description = "Install wf-recorder for hardware-accelerated Wayland region screen recording inside vexel-shot.";
    };

    enableThemeSyncTools = lib.mkOption {
      type = lib.types.bool;
      default = true;
      description = "Enable dconf, gsettings (glib), xdg-utils, zenity, and Freedesktop icon themes for full desktop integration.";
    };

    extraFonts = lib.mkOption {
      type = lib.types.bool;
      default = true;
      description = ''
        Install the optional UI/coding font selection offered in VEXEL Settings (Roboto,
        Cantarell, Liberation, Fira Code, Hack, Source Code Pro). The core fonts (Inter,
        JetBrains Mono, Noto, Noto Color Emoji) are always installed. Disable to shrink the
        system closure and the font database every app has to index.
      '';
    };

    cjkFonts = lib.mkOption {
      type = lib.types.bool;
      default = true;
      description = ''
        Install Noto Sans CJK so Chinese/Japanese/Korean text renders instead of tofu boxes.
        Without any CJK font, VEXEL's text engine has to probe every installed font face when
        such text appears (e.g. a browser tab title), which costs ~65 MiB per process.
      '';
    };

    enableFishShell = lib.mkOption {
      type = lib.types.bool;
      default = true;
      description = "Enable Fish as the default user shell with a fast Starship Agnoster Powerline prompt.";
    };

    sshAgent = lib.mkOption {
      type = lib.types.enum [ "gnome-keyring" "openssh" "none" ];
      default = "gnome-keyring";
      description = ''
        SSH agent and desktop keyring backend for VEXEL DE:
        - "gnome-keyring": GNOME Keyring (Freedesktop Secret Service for VS Code, browsers, etc.)
          plus GCR SSH agent (wraps OpenSSH ssh-agent with PAM auto-unlock and GUI prompts).
        - "openssh": Lightweight OpenSSH ssh-agent user service with AddKeysToAgent and a
          Wayland-native Zenity askpass prompt (no GNOME dependencies).
        - "none": Do not configure an SSH agent or keyring (for 1Password, KeePassXC, gpg-agent, etc.).
      '';
    };
  };

  config = lib.mkIf cfg.enable {
    environment.systemPackages = [
      cfg.package
      pkgs.wl-clipboard
      pkgs.libnotify
      pkgs.playerctl
      pkgs.xdg-user-dirs
      # `pactl` client only (the PulseAudio daemon stays disabled; PipeWire's pulse server
      # answers). VEXEL uses it for device/stream control in Settings & Quick Settings and
      # `pactl subscribe` for event-driven volume updates; NixOS' PipeWire module doesn't
      # install it.
      pkgs.pulseaudio
    ] ++ lib.optionals cfg.enableXWayland [
      pkgs.xwayland-satellite
    ] ++ lib.optionals cfg.enableNetworkShares [
      pkgs.cifs-utils
      pkgs.nfs-utils
      pkgs.samba
    ] ++ lib.optionals cfg.enableBacklight [
      pkgs.brightnessctl
    ] ++ lib.optionals cfg.enableAutoMount [
      pkgs.udiskie
    ] ++ lib.optionals cfg.enableBackup [
      pkgs.restic
    ] ++ lib.optionals cfg.enableFileTools [
      pkgs.ripgrep
      pkgs._7zz
      pkgs.libarchive
      pkgs.unzip
      pkgs.pigz
      pkgs.xz
      pkgs.zstd
      pkgs.ffmpegthumbnailer
      pdfThumbnailer
    ] ++ lib.optionals cfg.enableOcr [
      # Only the two languages vexel-shot uses (deu+eng) instead of all ~120 traineddata.
      (pkgs.tesseract.override { enableLanguages = [ "eng" "deu" ]; })
    ] ++ lib.optionals cfg.enableScreenRecording [
      pkgs.wf-recorder
    ] ++ lib.optionals cfg.enableThemeSyncTools [
      pkgs.glib
      pkgs.dconf
      pkgs.gsettings-desktop-schemas
      pkgs.xdg-utils
      pkgs.zenity
      pkgs.colloid-icon-theme
      (pkgs.colloid-icon-theme.override {
        schemeVariants = [ "catppuccin" ];
        colorVariants = [ "purple" ];
      })
      bibataModernCursors
      pkgs.catppuccin-cursors.mochaDark
      pkgs.catppuccin-cursors.mochaMauve
      pkgs.catppuccin-cursors.latteDark
      pkgs.adwaita-icon-theme
      pkgs.hicolor-icon-theme
      pkgs.qt6.qtwayland
      pkgs.qt6Packages.qt6ct
    ] ++ lib.optionals cfg.enableFishShell [
      pkgs.starship
    ];

    programs.fish = lib.mkIf cfg.enableFishShell {
      enable = true;
      loginShellInit = lib.mkIf (cfg.sshAgent == "gnome-keyring") (lib.mkAfter ''
        if test -z "$SSH_AUTH_SOCK"; and test -n "$XDG_RUNTIME_DIR"
          set -gx SSH_AUTH_SOCK "$XDG_RUNTIME_DIR/gcr/ssh"
        end
      '');
      interactiveShellInit = ''
        set -g fish_greeting

        # Resolve XDG_CONFIG_HOME without any command-substitution subshell overhead
        set -l __vexel_cfg_home "$HOME/.config"
        if set -q XDG_CONFIG_HOME; and test -n "$XDG_CONFIG_HOME"
          set __vexel_cfg_home "$XDG_CONFIG_HOME"
        end
        if not set -q STARSHIP_CONFIG; and not test -f "$__vexel_cfg_home/starship.toml"
          set -g __vexel_managed_starship 1
        end

        function __vexel_sync_shell_theme --on-event fish_prompt
          set -l cfg_home "$HOME/.config"
          if set -q XDG_CONFIG_HOME; and test -n "$XDG_CONFIG_HOME"
            set cfg_home "$XDG_CONFIG_HOME"
          end
          set -l gen_starship "$cfg_home/vexel/generated/starship.toml"
          set -l gen_fish "$cfg_home/vexel/generated/theme.fish"

          if set -q __vexel_managed_starship; and not test -f "$cfg_home/starship.toml"
            if not set -q STARSHIP_CONFIG; or test "$STARSHIP_CONFIG" = /etc/vexel/starship.toml; or test "$STARSHIP_CONFIG" = "$gen_starship"
              if test -f "$gen_starship"
                set -gx STARSHIP_CONFIG "$gen_starship"
              else
                set -gx STARSHIP_CONFIG /etc/vexel/starship.toml
              end
            end
          end

          if test -f "$gen_fish"
            set -l mtime (path mtime "$gen_fish" 2>/dev/null)
            if test "$mtime" != "$__vexel_fish_theme_mtime"
              set -g __vexel_fish_theme_mtime "$mtime"
              source "$gen_fish"
            end
          end
        end

        # Source pre-generated Starship Fish init directly from the Nix store (0 forks, 0 psub!)
        source ${starshipInitFish}
      '';
    };

    environment.etc."vexel/starship.toml" = lib.mkIf cfg.enableFishShell {
      text = agnosterStarshipToml;
    };

    # Priority 900 overrides nixpkgs bash.nix's mkDefault (1000) while still letting
    # user configs override users.defaultUserShell normally (priority 100) without mkForce.
    users.defaultUserShell = lib.mkIf cfg.enableFishShell (lib.mkOverride 900 pkgs.fish);

    services.gvfs.enable = lib.mkIf cfg.enableNetworkShares true;
    services.udisks2.enable = lib.mkDefault true;
    # Users page in VEXEL Settings creates/changes accounts through AccountsService.
    services.accounts-daemon.enable = lib.mkDefault true;

    # Started by vexel-wm once the session environment is exported (and stopped when it
    # exits). It pulls in graphical-session.target, which xdg-desktop-portal requires
    # (Requisite=): without it every portal call (file dialogs, screenshots, screen
    # sharing, colour scheme) failed with "Dependency failed".
    systemd.user.targets.vexel-session = {
      description = "VEXEL DE graphical session";
      documentation = [ "man:systemd.special(7)" ];
      bindsTo = [ "graphical-session.target" ];
      wants = [ "graphical-session-pre.target" ];
      after = [ "graphical-session-pre.target" ];
    };

    # Ensure standard XDG user directories (~/Downloads, ~/Documents, ~/Pictures, ...) exist on first login
    systemd.user.services.vexel-xdg-user-dirs = {
      description = "Update XDG user directories for VEXEL DE";
      wantedBy = [ "default.target" ];
      unitConfig.ConditionUser = "!@system";
      serviceConfig = {
        Type = "oneshot";
        ExecStart = "${pkgs.xdg-user-dirs}/bin/xdg-user-dirs-update";
      };
    };

    # Headless removable-media auto-mounter with native VEXEL D-Bus notification toasts
    systemd.user.services.vexel-udiskie = lib.mkIf cfg.enableAutoMount {
      description = "VEXEL DE removable media auto-mounter (udiskie)";
      # The session's environment (WAYLAND_DISPLAY, XDG_DATA_DIRS) is there once vexel-wm has
      # started graphical-session.target; a click on a notification opens the file manager.
      partOf = [ "graphical-session.target" ];
      after = [
        "dbus.service"
        "graphical-session.target"
      ];
      wantedBy = [ "graphical-session.target" ];
      unitConfig.ConditionUser = "!@system";
      # What the file manager is started with: a user unit only gets a minimal PATH otherwise.
      path = [
        "/run/wrappers"
        "/etc/profiles/per-user/%u"
        "/run/current-system/sw"
      ];
      serviceConfig = {
        ExecStart = "${pkgs.udiskie}/bin/udiskie --no-tray --notify --automount --file-manager ${openMountedDrive}";
        Restart = "on-failure";
        RestartSec = 5;
      };
    };

    # Periodic lightweight update checker (0 MiB idle RAM; respects updates {} in vexel.kdl)
    systemd.user.services.vexel-update-check = lib.mkIf cfg.enableUpdateChecks {
      description = "VEXEL DE background update notification check";
      after = [ "dbus.service" ];
      unitConfig = {
        ConditionUser = "!@system";
        ConditionPathExists = "/etc/nixos/flake.nix";
      };
      serviceConfig = {
        Type = "oneshot";
        ExecStart = "${cfg.package}/bin/vexel-store --check-updates --notify";
      };
    };

    systemd.user.timers.vexel-update-check = lib.mkIf cfg.enableUpdateChecks {
      description = "Periodic VEXEL DE update notification check";
      wantedBy = [ "timers.target" ];
      unitConfig.ConditionUser = "!@system";
      timerConfig = {
        OnStartupSec = "3m";
        OnUnitActiveSec = "1h";
        Persistent = true;
      };
    };

    networking.networkmanager.plugins =
      lib.mkIf (cfg.enableVpn && config.networking.networkmanager.enable)
        [ pkgs.networkmanager-openvpn ];

    # Backup of the home folder, set up in VEXEL Settings. The timer only looks whether one is
    # due, so a backup that was missed (switched off, drive not there) is made soon after.
    programs.fuse.enable = lib.mkIf cfg.enableBackup (lib.mkDefault true);
    systemd.user.services.vexel-backup = lib.mkIf cfg.enableBackup {
      description = "VEXEL DE backup of the home folder";
      unitConfig = {
        ConditionUser = "!@system";
        ConditionPathExists = "%E/vexel/backup.toml";
      };
      # ssh, restic, notify-send, systemd-inhibit
      path = [
        "/run/wrappers"
        "/etc/profiles/per-user/%u"
        "/run/current-system/sw"
      ];
      serviceConfig = {
        Type = "oneshot";
        ExecStart = "${cfg.package}/bin/vexel-backup run --if-due";
        Nice = 19;
        IOSchedulingClass = "idle";
      };
    };

    systemd.user.timers.vexel-backup = lib.mkIf cfg.enableBackup {
      description = "Look whether a backup of the home folder is due";
      wantedBy = [ "timers.target" ];
      unitConfig.ConditionUser = "!@system";
      timerConfig = {
        OnCalendar = "*:0/15";
        RandomizedDelaySec = "2m";
      };
    };

    # Sensible default MIME associations for VEXEL first-party apps (overridable by user configs)
    xdg.mime = {
      enable = true;
      defaultApplications = lib.mapAttrs (_: lib.mkDefault) {
        "inode/directory" = "vexel-files.desktop";
        "image/png" = "vexel-view.desktop";
        "image/jpeg" = "vexel-view.desktop";
        "image/webp" = "vexel-view.desktop";
        "image/gif" = "vexel-view.desktop";
        "image/bmp" = "vexel-view.desktop";
        "image/svg+xml" = "vexel-view.desktop";
        "application/pdf" = "vexel-view.desktop";
        "text/plain" = "vexel-edit.desktop";
        "text/markdown" = "vexel-edit.desktop";
        "application/json" = "vexel-edit.desktop";
      };
    };

    # Bare-metal friendly lid/power defaults (avoid accidental instant poweroff or docked lid-suspend)
    services.logind.settings.Login = {
      HandlePowerKey = lib.mkDefault "suspend";
      HandleLidSwitchDocked = lib.mkDefault "ignore";
    };

    # Allow members of the `video` group direct sysfs backlight fallback alongside logind/brightnessctl
    services.udev.extraRules = lib.mkIf cfg.enableBacklight ''
      ACTION=="add", SUBSYSTEM=="backlight", RUN+="${pkgs.coreutils}/bin/chgrp video /sys/class/backlight/%k/brightness", RUN+="${pkgs.coreutils}/bin/chmod g+w /sys/class/backlight/%k/brightness"
    '';

    programs.dconf.enable = lib.mkIf cfg.enableThemeSyncTools true;

    services.displayManager.sessionPackages = [
      cfg.package
    ];

    hardware.graphics.enable = true;

    security.polkit.enable = lib.mkIf cfg.enablePolkit true;
    # NixOS 26.11 (polkit-128) no longer installs the setuid pkexec wrapper by default. The polkit
    # module sets security.wrappers.pkexec.enable from this option at normal priority, so the
    # wrapper has to be requested here (an override on the wrapper itself always loses).
    security.polkit.enablePkexecWrapper = lib.mkIf cfg.enablePolkit (lib.mkDefault true);
    # The lock screen authenticates through this service (pam.rs in vexel-lock).
    security.pam.services.vexel-lock = {
      # vexel-lock runs its own fprintd verifier next to the password field. pam_fprintd in
      # this stack would fight it for the reader and hold up every password check.
      fprintAuth = false;
      # Wrong attempts are throttled by the lock screen itself, typos answered at once.
      nodelay = true;
    } // lib.optionalAttrs (cfg.sshAgent == "gnome-keyring") {
      enableGnomeKeyring = true;
    };

    services.gnome.gnome-keyring.enable = lib.mkIf (cfg.sshAgent == "gnome-keyring") true;
    services.gnome.gcr-ssh-agent.enable = lib.mkIf (cfg.sshAgent == "gnome-keyring") true;

    # Export GCR SSH agent socket in both POSIX and Fish login shells without clobbering
    # forwarded SSH_AUTH_SOCK connections (e.g. `ssh -A`).
    environment.extraInit = lib.mkIf (cfg.sshAgent == "gnome-keyring") ''
      if [ -z "$SSH_AUTH_SOCK" ] && [ -n "$XDG_RUNTIME_DIR" ]; then
        export SSH_AUTH_SOCK="$XDG_RUNTIME_DIR/gcr/ssh"
      fi
    '';

    programs.ssh = lib.mkIf (cfg.sshAgent == "openssh") {
      startAgent = lib.mkDefault true;
      extraConfig = lib.mkAfter "AddKeysToAgent yes\n";
      enableAskPassword = lib.mkDefault true;
      askPassword = lib.mkDefault "${zenityAskPass}";
    };

    fonts = {
      fontconfig.enable = lib.mkDefault true;
      packages = with pkgs; [
        inter
        jetbrains-mono
        nerd-fonts.jetbrains-mono
        noto-fonts
        noto-fonts-color-emoji
      ] ++ lib.optionals cfg.cjkFonts [
        noto-fonts-cjk-sans
      ] ++ lib.optionals cfg.extraFonts [
        roboto
        cantarell-fonts
        liberation_ttf
        fira-code
        hack-font
        source-code-pro
      ];
      fontconfig.defaultFonts = {
        sansSerif = [ "Inter" "Noto Sans" ];
        monospace = [ "JetBrainsMono Nerd Font" "JetBrains Mono" ];
        emoji = [ "Noto Color Emoji" ];
      };
    };

    xdg.portal = lib.mkIf cfg.enablePortals {
      enable = true;
      extraPortals = [
        # xdg-desktop-portal-vexel: .portal file, D-Bus service + systemd user unit.
        cfg.package
      ] ++ (with pkgs; [
        xdg-desktop-portal-gtk
      ]);
      # Screen sharing: VEXEL's own dialog asks which monitor or window to show.
      wlr = {
        enable = true;
        settings.screencast = {
          chooser_type = lib.mkDefault "simple";
          chooser_cmd = lib.mkDefault "${cfg.package}/bin/vexel-shot --pick-source";
        };
      };
      config = {
        common.default = [ "gtk" ];
        vexel = {
          default = [ "gtk" ];
          # vexel-files as picker; GTK only where no vexel.portal is installed.
          "org.freedesktop.impl.portal.FileChooser" = [ "vexel" "gtk" ];
          "org.freedesktop.impl.portal.Screenshot" = [ "wlr" ];
          "org.freedesktop.impl.portal.ScreenCast" = [ "wlr" ];
        } // lib.optionalAttrs (cfg.sshAgent == "gnome-keyring") {
          "org.freedesktop.impl.portal.Secret" = [ "gnome-keyring" ];
        };
      };
    };

    environment.sessionVariables = {
      XDG_CURRENT_DESKTOP = "VEXEL";
      XDG_SESSION_TYPE = "wayland";
      NIXOS_OZONE_WL = "1";
      MOZ_ENABLE_WAYLAND = "1";
      QT_QPA_PLATFORM = "wayland;xcb";
      XCURSOR_THEME = lib.mkDefault "catppuccin-mocha-mauve-cursors";
      XCURSOR_SIZE = lib.mkDefault "24";
    } // lib.optionalAttrs cfg.enableThemeSyncTools {
      QT_QPA_PLATFORMTHEME = lib.mkDefault "qt6ct";
      XDG_DATA_DIRS = [
        "${pkgs.gsettings-desktop-schemas}/share/gsettings-schemas/${pkgs.gsettings-desktop-schemas.name}"
        "${pkgs.gtk3}/share/gsettings-schemas/${pkgs.gtk3.name}"
      ];
    };
  };
}
