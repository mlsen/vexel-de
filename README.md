# VEXEL DE (`vexel-de`)

Ein leichtgewichtiges, modernes Wayland Desktop Environment für Linux im klassischen Windows-Stil — entwickelt in Rust für Power User.

## Highlights & Implementierte Features

- **Wayland Stacking/Snap Compositor (`vexel-wm`):**
  - DRM/KMS + `libinput` + `libseat` (Bare-Metal & QEMU/VirGL) sowie Nested-`winit`-Backend (inkl. `--outputs N` Multi-Monitor-Simulation).
  - **Aero-Snap & Snap-Groups:** 50/50 Split, Quadranten, Maximieren per Maus-Drag & Tastatur (`Super+←/→/↑`) plus ziehbarer Mittel-Divider zwischen gesnappten Fenstern.
  - **Virtuelle Desktops (1–9):** `Super+Ctrl+←/→`, `Super+Ctrl+1..4`, `Super+Ctrl+Shift+1..4`, Sticky-Fenster (`Super+Ctrl+S`), Taskbar-Desktop-Switcher & `vexel-ctl desktop`.
  - **Dynamische Cursor & Protokolle:** `wp-cursor-shape-v1`, Client-Cursor-Surfaces (`wl_pointer.set_cursor`), Resize-/Move-/Hover-Cursor-Atlas, `ext-session-lock-v1`, `zwp-idle-inhibit-manager-v1`, `wp-fractional-scale-v1`, `xdg-decoration-unstable-v1`.
  - **Power-User-Steuerung:** `Super`-Tap öffnet das Startmenü, `Super+Space` Quick Launcher, `Alt+Tab` / `Super+Tab` MRU-Switcher, `window-rules` & `focus-follows-mouse` in `vexel.kdl`, Frosted-Fluent-Glass-Blur & optionale Micro-Animationen.
  - **Performance & Damage-Tracking:** Persistente `SolidColorBuffer`-Caches, opakes `Xbgr8888`-Wallpaper, `Xrgb8888`-Occlusion-Culling für alle nativen Apps, `udev`-Hotplug statt Connector-Polling, VBlank-gekoppeltes Frame-Pacing.

- **Shell & System-Services (`vexel-shell`, `vexel-lock`, `vexel-polkit`, `vexel-clip`, `vexel-shot`, `vexel-ctl`):**
  - Multi-Monitor-Taskleiste mit Desktop-Switcher, Pinned Apps, SNI-System-Tray + DBusMenu, Hover-Tooltips, Rechtsklick-Kontextmenüs & Live-PSS-Telemetrie.
  - Startmenü, Quick Launcher (Apps, Live-Rechner, `@` Fenster, `>` Commands), Quick Settings, D-Bus-Notification-Toasts & Hardware-OSD-Pille für Lautstärke/Helligkeit (`XF86Audio*` / `XF86MonBrightness*`).
  - Native `ext-session-lock-v1`-Bildschirmsperre (`vexel-lock`), Polkit-Agent (`vexel-polkit`), Clipboard-History (`vexel-clip`, `Super+V`), Snipping-Tool (`vexel-shot`, `Super+Shift+S`).

- **7 Mitgelieferte Themes (`themes/*.toml`):**
  - *Slate Carbon*, *Frosted Fluent* (mit echtem Backdrop-Blur), *Crisp Daylight*, *Catppuccin Latte*, *Frappé*, *Macchiato*, *Mocha* — inkl. automatischer GTK/Qt/Portal-Synchronisation.

- **Native First-Party Core-Apps (`vexel-ui`):**
  - **`vexel-files`:** Tabs, Dual-Pane (`F3`), Listen- & Icon-Ansicht mit asynchronen Thumbnails, SMB/NFS-Netzwerkfreigaben, Freedesktop-Papierkorb, rekursive Suche (`Ctrl+Shift+F`), Archiv-Entpacken/`.tar.gz`-Packen (`Ctrl+E`) & Maus-Drag-and-Drop.
  - **`vexel-term`:** Tabs, rekursive Split-Panes (`Ctrl+Shift+E` nebeneinander / `Ctrl+Shift+O` untereinander, Fokus via `Ctrl+Shift+←/→/↑/↓` & ziehbare Divider), 24-Bit TrueColor, Scrollback-Suche (`Ctrl+Shift+F`), klickbare URLs (`Ctrl+Click`), Live-Font-Zoom (`Ctrl++/-/0`) & Wayland-Clipboard.
  - **`vexel-edit`:** Vim-Modal-Editor mit Syntax-Highlighting, Tabs, Smart-Auto-Indent, Bracket-Matching (`%`), Live-Git-Diff-Gutter, klappbarer Projekt-Explorer-Sidebar (`Ctrl+B`) & Projektsuche (`Ctrl+Shift+F`).
  - **`vexel-taskmgr`**, **`vexel-view`**, **`vexel-settings`**: System-Monitor, schneller Bildbetrachter & native Einstellungs-App mit KDL-Writer.

## Schnellstart (Nix Flake)

```bash
# Entwicklungs-Shell mit Rust, Smithay & allen Wayland-Bibliotheken
nix develop

# Alle Tests & strikten Clippy-Check ausführen
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings

# Nested-Compositor auf dem Host testen (1 oder 2 simulierte Monitore)
cargo run -p vexel-wm
cargo run -p vexel-wm -- --outputs 2

# NixOS QEMU/KVM Test-VM mit VirGL-3D-Beschleunigung direkt in VEXEL DE booten
nix run .#vm

# Bootfähiges Bare-Metal Live-USB Dev-ISO bauen (inkl. Rust-Toolchain & Hot-Reload)
nix build .#iso

# Im laufenden VEXEL-System (Bare-Metal oder Live-USB) UI/Shell live neu laden
vexel-dev-reload              # baut vexel-shell und tauscht Taskbar/Shell ohne Fensterverlust aus
vexel-dev-reload files edit   # baut Core-Apps und registriert target/debug im laufenden vexel-wm
```

Weitere Details zur Architektur und dem NixOS-/Home-Manager-Modul stehen in [**ARCHITECTURE.md**](ARCHITECTURE.md).
