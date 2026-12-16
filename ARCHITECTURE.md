# VEXEL DE — Architekturkonzept

> **Ein leichtgewichtiges, modernes Desktop Environment für Linux im klassischen Windows-Stil — entwickelt für Power User.**

---

## 1. Vision & Design-Prinzipien

VEXEL schließt die Lücke zwischen ressourcenhungrigen Desktop Environments (GNOME, KDE Plasma) und minimalistischen Tiling-Window-Manager-Eigenbauten (Sway, Hyprland):

1. **Windows-Stil statt Tiling-Zwang:** Klassisches Floating/Stacking-Fenstermanagement mit kompakter Taskleiste auf **allen Monitoren** (jeweils mit den Fenstern des jeweiligen Monitors), echten beschrifteten Task-Buttons, Startmenü unten links, zentriertem **Quick Launcher** (Ulauncher-Stil), System-Tray unten rechts und **Aero-Snap** (50/50, Quadranten, Maximieren per Maus & Tastatur).
2. **Kompaktes Power-User-UI (skalierbar für große Monitore):** Hohe Informationsdichte, klare 1 px visuelle Hierarchie, schnelle Tastaturbedienung (`Super`-Tap Startmenü, `Super+Space` Quick Launcher, `Alt+Tab` Switcher, `Super+←/→/↑/↓` Snap), Live-Systemtelemetrie und erstklassige Skalierung (`ui_scale` + Typografie-Tokens) für große 1440p/4K-Monitore.
3. **Radikal Low Resource:** Ziel-Fußabdruck des gesamten DE im Idle **~38–55 MiB PSS** (Ziel **< 50 MiB PSS** bei 1080p/1440p), Frame-Budget **< 1,2 ms** bei 120–240 Hz VRR, keine Electron-/JS-Runtimes und keine schweren GPU-UI-Toolkits pro Shell-Prozess.
4. **Multi-Theme per Design-Tokens:** Ein einziger UI-Code bedient mehrere vollwertige Stilrichtungen (*Slate Carbon*, *Frosted Fluent*, *Crisp Daylight* + eigene User-Themes) über eine zentrale `theme.toml`.
5. **Nahtlose Kompatibilität:** Bestehende Linux-Software (GTK3/GTK4/libadwaita, Qt5/Qt6, Firefox, Chromium/Electron, Steam/XWayland) läuft nativ, inklusive Hybrid-SSD/CSD-Unterstützung und automatischer Theme-Bridge.

---

## 2. System- & Prozess-Architektur

VEXEL folgt einem pragmatischen Multi-Prozess-Design: Der Compositor bleibt minimal und absturzsicher, während die permanente Shell-UI in einem gemeinsamen schlanken CPU/`wl_shm`-Prozess (`vexel-shell`) gebündelt ist (ein einziger Font-/Icon-Cache statt mehrfacher Duplizierung) und seltene Tools **on-demand** gestartet werden.

```mermaid
flowchart TD
    subgraph Session["vexel-session (Systemd User Target)"]
        WM["vexel-wm<br/>Wayland Compositor + Stacking/Snap<br/>(Rust + smithay)"]
        SH["vexel-shell<br/>Taskbar (per-monitor), Startmenü, Quick Launcher,<br/>SNI-Tray, Quick Settings, Notifications & OSD"]
        PK["vexel-polkit<br/>Minimaler D-Bus-Listener (~2-3 MiB)<br/>Auth-Dialog on-demand"]
        TS["vexel-theme-sync<br/>GTK / Qt / Portal Token-Bridge<br/>(on-change, 0 MiB Idle)"]
        OD["On-Demand Tools<br/>vexel-lock · xwayland-satellite<br/>(0 MiB im Idle)"]
        CTL["vexel-ctl<br/>CLI / Scripting Client"]
    end

    subgraph System["Linux / System-Services (D-Bus & Kernel)"]
        DRM["DRM/KMS + libinput + GPU"]
        PW["PipeWire (Audio & Screenshare)"]
        NM["NetworkManager / iwd + BlueZ + UPower"]
        PORTAL["xdg-desktop-portal-vexel<br/>(FileChooser → vexel-files, D-Bus-aktiviert)"]
    end

    subgraph Apps["Nutzer-Anwendungen"]
        GTK["GTK3 / GTK4 / libadwaita"]
        QT["Qt5 / Qt6"]
        WEB["Firefox / Chromium / Electron"]
        XW["X11 Apps (via xwayland-satellite)"]
    end

    WM <--> DRM
    SH -- "wlr-layer-shell + foreign-toplevel + IPC" --> WM
    OD -- "ext-session-lock / Wayland" --> WM
    CTL -- "Unix Socket (JSON-RPC)" --> WM
    SH <--> PW
    SH <--> NM
    PK <--> System
    TS --> GTK
    TS --> QT
    TS --> PORTAL
    Apps -- "Wayland / xdg-shell / xdg-decoration" --> WM
    XW --> OD
```

---

## 3. Technologie-Stack & Protokolle

### 3.1 Kern-Stack

| Komponente | Gewählter Stack | Begründung |
|---|---|---|
| **Display-Protokoll** | **Wayland-only** + **`xwayland-satellite`** (on-demand) | Sauberes Damage-Tracking, VRR, Fractional Scaling; `xwayland-satellite` hält X11-Komplexität aus `vexel-wm` heraus. |
| **Compositor (`vexel-wm`)** | **Rust + `smithay`** | Memory-safe, hervorragende Wayland-Protokollabdeckung, flexibler GPU-Renderer (GLES/Vulkan), bewährt in COSMIC & Niri. |
| **Shell UI (`vexel-shell`)** | **Rust + `tiny-skia` + `cosmic-text` + `smithay-client-toolkit` (`wl_shm`)** | Kein 40–80 MiB `wgpu`/GPU-Kontext-Overhead pro UI-Prozess, winzige Binaries, deterministisches CPU-Rendering mit Damage-Rects. |
| **D-Bus & System-Services** | **`zbus` (Pure Rust)** | Async-first, keine GLib-Abhängigkeit, direkte Anbindung an PipeWire, NetworkManager/`iwd`, BlueZ, UPower, Polkit, logind. |
| **Konfiguration** | **KDL (`vexel.kdl`) + TOML (`theme.toml`)** | Menschenlesbar, Git-/Dotfiles-freundlich, atomares Hot-Reload, ideal für deklarative Systeme (z. B. NixOS). |
| **IPC** | **Unix Domain Socket + JSON-RPC 2.0** | Leicht debuggbar, skriptbar über `vexel-ctl`, stabile Schnittstelle für Drittanbieter-Widgets/Skripte. |

### 3.2 Verbindliche Wayland- & Desktop-Protokolle

| Bereich | Protokoll / Standard | Zweck |
|---|---|---|
| **Fenster & Dekoration** | `xdg-shell`, `xdg-decoration-unstable-v1` | Fensterverwaltung + Hybrid SSD/CSD |
| **Shell-Layer & Taskliste** | `wlr-layer-shell-unstable-v1`, `zwlr-foreign-toplevel-management-v1` / `ext-foreign-toplevel-list-v1` | Andocken von Taskbar/Overlays & entkoppelte Fensterliste |
| **HiDPI & Große Monitore** | `wp-fractional-scale-v1`, `wp-viewporter` | Scharfe Skalierung auf 1440p/4K/Ultrawide & Mixed-DPI-Setups |
| **System-Tray** | `org.kde.StatusNotifierWatcher` / `StatusNotifierItem` + `com.canonical.dbusmenu` | Echte Linux-Tray-Icons (Steam, Discord, Nextcloud, VPN etc.) |
| **Idle & Sperrbildschirm** | `ext-session-lock-v1`, `ext-idle-notify-v1`, `zwp-idle-inhibit-manager-v1` | Sicheres Locking, Auto-Suspend, Sperr-Inhibit bei Video/Meetings |
| **Screenshare & Clipboard** | `ext-image-copy-capture-v1` (bzw. `wlr-screencopy`), `ext-data-control-v1` | Screenshots, PipeWire-Screenshare & Clipboard-Persistenz nach App-Ende |

---

## 4. Fenstermanagement (Windows-Stil)

`vexel-wm` implementiert ein klassisches **Stacking/Floating-WM** mit modernen Power-User-Funktionen:

- **Z-Order, Fokus & Resize:** Click-to-focus (optional Focus-follows-mouse konfigurierbar), sauberes Modal-/Transient-Parent-Handling für Dialoge, präzise Kanten-/Ecken-Resize-Handles.
- **Hybrid SSD / CSD:** Über `xdg-decoration-unstable-v1` signalisiert `vexel-wm` standardmäßig `server_side`, sodass kompatible Apps einheitliche, skalierbare Titelleisten (`Icon | Titel | Snap | – | □ | ×`) erhalten. Apps, die CSD erzwingen (z. B. GTK4/`libadwaita`), werden sauber erkannt — keine doppelten Titelleisten, aber konsistenter Fokus-Rahmen und Schatten.
- **Snap-Engine (Aero-Snap):**
  - Drag an linken/rechten Rand → **50/50 Split** (inkl. leichtgewichtigem Snap-Preview-Overlay)
  - Drag an oberen Rand → **Maximieren**
  - Drag in Ecken → **Quadranten (25 %)**
  - Tastatur: **`Super + ←/→/↑/↓`** (vermeidet Konflikte mit `Alt+←/→` Browser-/IDE-Navigation)
  - **Snap-Groups:** Zwei nebeneinander gesnappte Fenster lassen sich über einen gemeinsamen Divider stufenlos skalieren.
- **`Super`-Tap & Quick Launcher (Ulauncher-Stil):**
  - Dedizierte Tap-on-Release-State-Machine in `vexel-wm` — kurzes Tippen auf `Super` öffnet das klassische Startmenü, Chords wie `Super+←` lösen es nicht aus.
  - **`Super+Space` (bzw. `Alt+Space`)** öffnet den zentrierten **VEXEL Quick Launcher** (direkt in `vexel-shell`, 0 ms Cold-Start): Fuzzy-App-Suche, Live-Taschenrechner, `>` VEXEL-Commands, `@` offene Fenster anspringen, `/` Dateipfade & Web-Shortcuts.
- **Multi-Monitor & Virtuelle Desktops:**
  - Taskbar erscheint auf **allen angeschlossenen Monitoren**, wobei jeder Monitor standardmäßig **nur die Fenster dieses Monitors** in seiner Taskleiste zeigt (`task-scope "per-monitor"`).
  - Virtuelle Desktops (`1`–`9`), direkt in der Taskleiste schaltbar (konfigurierbar `per-monitor` oder `global`), inkl. Sticky-Fenster („Auf allen Desktops“).
- **Alt-Tab-Switcher:** Kompakter, latenzfreier Overlay-Switcher mit Fenster-Vorschau (Live-Texture aus dem Compositor) oder dichter Listenansicht.

---

## 5. Token-basierte Theme-Engine & GTK/Qt-Integration

### 5.1 Zentrale Design-Tokens (`theme.toml`)

Alle Themes nutzen denselben Satz aus semantischen Tokens inklusive **Typografie & Skalierung** für kleine Laptops bis hin zu großen 4K-Monitoren:

```toml
[meta]
name = "Slate Carbon"
appearance = "dark"        # "dark" | "light"

[typography]
ui_font = "Inter"
mono_font = "JetBrains Mono"
base_size = 13.0           # logische pt/px-Basis (skaliert mit ui_scale)
mono_size = 12.5
ui_scale = 1.15            # frei skalierbar (z. B. 0.90..2.00 in 0.05-Schritten)
density = "comfortable"    # "compact" | "comfortable" | "spacious"

[geometry]
taskbar_height = 38        # Basiswerte, werden mit ui_scale multipliziert
titlebar_height = 31
window_radius = 5          # 0..10 px
popover_radius = 6
border_width = 1           # bleibt unabhängig von ui_scale scharf

[effects]
blur_radius = 0            # 0 = deaktiviert (0% GPU-Kosten), >0 = Dual-Kawase-Blur
shadow_strength = 0.45
animation_ms = 140         # 0 = instant für Minimalisten

[colors]
bg = "#14171f"
surface = "#1a1e28"
titlebar = "#181b24"
taskbar = "#111319"
border = "#282d3b"
border_active = "#4c8bf5"
accent = "#4c8bf5"
text_primary = "#e8ecf4"
text_secondary = "#9aa3b5"
text_muted = "#60697d"
ok = "#3fcf8e"
warn = "#e5a043"
err = "#e55b69"
```

**Mitgelieferte Standard-Themes:**
1. **Slate Carbon** (`blur_radius = 0`, dunkles Graphit, scharfe 1 px Borders, maximal effizient)
2. **Frosted Fluent** (`blur_radius = 18`, dezentes Acrylic/Mica, 9 px Radien)
3. **Crisp Daylight** (`blur_radius = 0`, hochkontrastiger Light-Mode für Tageslicht)

### 5.2 Optische Integration bestehender Software (`vexel-theme-sync`)

Bei jedem Theme-Wechsel synchronisiert `vexel-theme-sync` (läuft on-change, beendet sich danach → **0 MiB Idle**) automatisch die Ökosysteme. Über `theme-sync-mode` (`"full"` | `"portal-only"` | `"disabled"`) bleibt die Bridge auch auf deklarativen Systemen (z. B. NixOS / Home Manager / Stylix) konfliktfrei: Read-Only-Symlinks in `/nix/store` werden nie überschrieben (optionales `@import` aus `~/.cache/vexel/gtk.css`).

| Ziel-Ökosystem | Mechanismus | Effekt |
|---|---|---|
| **GTK3 & GTK4 / libadwaita** | Generierte `~/.config/gtk-{3,4}.0/gtk.css` (`@define-color` + kompakte Headerbar/Padding-Overrides) + `gsettings` | Einheitliche Farben, Radien, kompaktere Dichte, Icons & Fonts |
| **Qt5 & Qt6** | Eigenes leichtgewichtiges `vexel-qt-platformtheme` *(Phase 1: `qt6ct` Farbpalette + QSS)* | Konsistente Farben, Fonts, native SSD-Titelleisten & Portal-Filepicker |
| **Browser / Electron / Flatpaks** | `xdg-desktop-portal` (`org.freedesktop.appearance.color-scheme` & `accent-color`) | Sofortiger Dark/Light-Wechsel in Firefox, Chrome, VS Code & Flatpaks |
| **X11 / XWayland** | `Xft` / `XSETTINGS` via XWayland-Bridge | Korrekte Skalierung (DPI), Cursor-Theme & Schriftglättung |

### 5.3 Datei-Dialoge (`vexel-portal` → `xdg-desktop-portal-vexel`)

Das Crate `crates/vexel-portal` liefert das Binary `xdg-desktop-portal-vexel`, ein Backend für `xdg-desktop-portal`. Es implementiert bisher nur `org.freedesktop.impl.portal.FileChooser` (`OpenFile`, `SaveFile`, `SaveFiles`) unter dem Bus-Namen `org.freedesktop.impl.portal.desktop.vexel` auf `/org/freedesktop/portal/desktop`; alle übrigen Portale (Settings/Color-Scheme, Screenshot, ScreenCast …) kommen weiter von GTK bzw. WLR.

- **Kein eigenes UI:** Jeder Aufruf startet `vexel-files --choose open|save` mit den übersetzten Optionen (`--multiple`, `--directory`, `--title`, `--accept-label`, `--current-name`, `--current-folder`, `--current-file`, `--filter 'LABEL|glob:…;mime:…'`, `--current-filter`, `--choice 'ID|LABEL|DEFAULT|opt=label;…'`, `--parent-window`). Binary: `$VEXEL_FILES_BIN`, sonst `vexel-files` neben dem Portal-Binary, sonst aus `PATH`.
- **Antwort über stdout:** eine `file://`-URI pro Zeile, optional `filter N` und `choice ID VALUE`. Exit-Code 0 → Response 0 (`uris`, `current_filter`, `choices`, bei OpenFile `writable`), 1 → Abbruch (Response 1), alles andere → Response 2. Nicht beantwortete Choices bekommen ihren Default.
- **Elternfenster:** `--parent-window wayland:HANDLE` importiert vexel-files per xdg-foreign v2 (`zxdg_importer_v2.set_parent_of`) vor dem ersten Commit; vexel-wm bietet Exporter und Importer an (smithay `XdgForeignState`), zentriert den Picker über dem App-Fenster und hebt beim Fokussieren eines Fensters dessen Kindfenster mit an. `x11:XID` wird ignoriert.
- **SaveFiles:** Der Nutzer wählt nur einen Ordner (`--choose open --directory`); das Portal hängt die vorgeschlagenen Namen (nur der letzte Pfadteil) an und macht aus vorhandenen Dateien `name (2).ext` statt sie zu überschreiben.
- **Request-Objekt:** Für die Dauer jedes Aufrufs liegt `org.freedesktop.impl.portal.Request` am Handle-Pfad; `Close` tötet die Prozessgruppe des Pickers und beantwortet den Aufruf mit Response 2. Mehrere Dialoge laufen parallel.
- **Lebenszyklus:** D-Bus-aktiviert (systemd-User-Unit `xdg-desktop-portal-vexel.service`, `Type=dbus`), reines Rust-`zbus` ohne Toolkit; nach 60 s ohne laufende Anfrage gibt es den Namen ab und beendet sich.
- **NixOS:** `enablePortals` nimmt das VEXEL-Paket in `xdg.portal.extraPortals` auf und setzt `org.freedesktop.impl.portal.FileChooser = [ "vexel" "gtk" ]` in `vexel-portals.conf`.

---

## 6. IPC, CLI & Konfiguration

### Deklarative Konfiguration (`~/.config/vexel/vexel.kdl`)

```kdl
theme "slate-carbon"

ui {
    scale 1.15
    density "comfortable"
}

output "DP-1" {
    mode "2560x1440@144"
    scale 1.0
    vrr "on-demand"
}

taskbar {
    position "bottom"
    monitors "all"
    task-scope "per-monitor"     # "per-monitor" | "all"
    tray-monitor "primary"       # "primary" | "all"
    clock-on-all-monitors true
    show-telemetry true
    show-desktop-sliver true
    task-style "icon-and-label"
}

launcher {
    plugins "apps" "calc" "windows" "commands" "files" "web"
    max-results 8
}

window-rules {
    rule app-id="pavucontrol" floating=true center=true
    rule app-id="foot" opacity=0.96
}

keybinds {
    bind "Super" on="tap" { toggle-start-menu; }
    bind "Super+Space" { toggle-launcher; }
    bind "Super+Left" { snap "left"; }
    bind "Super+Right" { snap "right"; }
    bind "Super+Up" { toggle-maximize; }
    bind "Super+Down" { minimize-or-unmaximize; }
    bind "Alt+Tab" { window-switcher; }
    bind "Ctrl+Shift+Escape" { spawn "vexel-taskmgr"; }
}
```

**Schichten:** Die wirksame Konfiguration entsteht aus drei Lagen: eingebaute Standardwerte → Systemvorgabe (erste vorhandene von `./config/vexel.kdl`, `/etc/vexel/vexel.kdl`, `<prefix>/share/vexel/vexel.kdl`) → `~/.config/vexel/vexel.kdl`. Jede Lage nennt nur, was sie ändert; Listen (`pinned`, `autostart`, `window-rules`) ersetzen die darunterliegende Liste als Ganzes. `keybinds` werden pro Tastenkombination zusammengeführt: `bind` setzt oder ersetzt eine Kombination, `unbind "Super+d"` entfernt eine aus den unteren Lagen. `wallpaper ""` setzt ein Hintergrundbild der Systemvorgabe zurück. vexel-settings und das Anheften in der Taskleiste schreiben nur die Abweichungen von Standard + Systemvorgabe, sodass neue Standardwerte (etwa neue Tastenkürzel) auch bei bestehenden Nutzerdateien ankommen. Kürzel auf nicht installierte Themes werden beim Laden verworfen. `vexel-wm --config <datei>` lädt genau diese eine Datei über den Standardwerten.

### CLI-Steuerung (`vexel-ctl`)

```bash
vexel-ctl theme set frosted-fluent
vexel-ctl ui scale 1.4
vexel-ctl window list --json
vexel-ctl window snap focused left
vexel-ctl desktop switch 2
vexel-ctl stats --pss
vexel-ctl reload
```

---

## 7. Ressourcen- & Performance-Budgets

Da Linux-`RSS` geteilte Bibliotheken (glibc, Mesa, Fontconfig) pro Prozess mehrfach zählt, misst VEXEL primär **PSS (Proportional Set Size)** als realistischen Speicherfußabdruck:

| Prozess | Ziel-RAM (PSS Idle) | Ziel-CPU (Idle) | Anmerkung |
|---|---:|---:|---|
| `vexel-wm` | 22–36 MiB | < 0,3 % | Damage-tracked Rendering, 0 FPS bei statischem Bild (abhängig von Output-Auflösung/Mesa) |
| `vexel-shell` | 10–15 MiB | < 0,1 % | Taskbar, Startmenü, SNI-Tray, Quick Settings, Notifications & OSD in 1 `wl_shm`-Prozess |
| `vexel-polkit` | 2–3 MiB | 0,0 % | Minimaler D-Bus-Listener; Auth-Dialog-Surface nur on-demand |
| `vexel-portal` | 3–5 MiB | 0,0 % | D-Bus-aktiviert, beendet sich nach 60 s ohne Anfrage → meist **0 MiB** |
| `vexel-lock` / `theme-sync` / `xwayland-satellite` | **0 MiB** | 0,0 % | On-demand gestartet & danach beendet |
| **Gesamt-DE** | **~37–59 MiB PSS** | **< 0,5 %** | **Ziel < 50 MiB PSS @ 1080p/1440p · Frame-Budget < 1,2 ms @ 144 Hz** |

---

## 8. NixOS-Integration & Dev-/VM-Workflow

VEXEL bleibt **distro-agnostisch** (läuft auf Arch, Fedora, Debian/Mint, NixOS usw.), liefert aber **First-Class Nix Flakes** direkt im Repository mit:

- **`flake.nix` (`devShells.default`):** Reproduzierbare Rust- + `smithay`-Entwicklungsumgebung (`wayland-protocols`, `libinput`, `libseat`, `mesa`/`libgbm`, `xkbcommon`, `pipewire`, `dbus`) — funktioniert auch direkt auf Ubuntu-LTS-/Linux-Mint-Hosts ohne Konflikte mit älteren Systempaketen.
- **`packages.default`:** Baut den gesamten Cargo-Workspace inkl. `share/wayland-sessions/vexel.desktop`, `share/xdg-desktop-portal/vexel-portals.conf`, dem Portal-Backend (`portals/vexel.portal`, D-Bus-Service + systemd-User-Unit `xdg-desktop-portal-vexel.service`) und `themes/*.toml`.
- **`nixosModules.vexel` (`programs.vexel.enable = true`):** Verdrahtet automatisch Display-Manager-Session (`greetd`/`SDDM`/`GDM`), `security.pam.services.vexel-lock`, `xdg.portal`, `security.polkit`, `systemd.user.targets.vexel-session`, optional `xwayland-satellite` und Standard-Fonts.
- **`homeManagerModules.vexel`:** Generiert deklarativ `vexel.kdl` & Theme-Auswahl und harmoniert mit Read-Only-`/nix/store`-Configs.
- **2-Stufen-Testworkflow (`apps.vm`):**
  1. **Schneller Host-Loop (Nested auf X11/Wayland):** `cargo run -p vexel-wm` über das `smithay` winit-Backend startet VEXEL in Sekunden als Fenster auf dem Host-Desktop (z. B. Linux Mint X11).
  2. **Echter Session-Loop (`nix run .#vm`):** Bootet per QEMU/KVM eine schlanke NixOS-Test-VM mit `virtio-gpu` (DRM/KMS + Multi-Monitor-Simulation + Software-Fallback `pixman`/`llvmpipe` für maximale VM-Kompatibilität), `greetd` Auto-Login und per VirtioFS/9p einbindbaren lokalen Builds.

---

## 9. First-Party High-Performance-Apps

Neben der Kompatibilität zu bestehender Linux-Software bringt VEXEL langfristig drei optionale, native Rust-Kern-Apps im einheitlichen Design mit — alle aufgebaut auf einem kleinen internen UI-Crate **`vexel-ui`** (`tiny-skia` + `cosmic-text` + `smithay-client-toolkit` + `theme.toml`-Tokens, kein Electron/GTK-Overhead):

| App | Rolle | Technischer Fokus |
|---|---|---|
| **`vexel-files`** | Kompakter Power-User-Dateimanager | Asynchrones Verzeichnis-Listing (sofortige Reaktion auch bei 50k+ Dateien), Breadcrumb-Pathbar, Quick-Access & Mounts (`udisks2`), „Terminal hier öffnen“, Tastatur-Navigation. |
| **`vexel-term`** | High-Performance Wayland-Terminal | Baut auf `alacritty_terminal` / `vte` für rocksolide VT100/ANSI/UTF-8-Kompatibilität auf, mit nativem VEXEL-Theming, Damage-Tracking und minimaler Latenz. |
| **`vexel-taskmgr`** | Task Manager & System-Monitor | Liest direkt `/proc`, `/sys` & `systemd` (`zbus`) ohne Polling-Overhead: Live-CPU/RAM/Akku-Sparklines, Prozessliste (inkl. PSS), Autostart & Systemd-User-Services. |

---

## 10. Geplante Repository-Struktur

```text
vexel-de/
├── ARCHITECTURE.md            # Dieses Architekturkonzept
├── README.md                  # Einstieg & Überblick
├── flake.nix                  # Nix DevShell, Packages, NixOS/HM-Module & Test-VM
├── nix/                       # NixOS-Modul, Home-Manager-Modul & QEMU-VM-Config
├── mockups/                   # Interaktive HTML/CSS-Designprototypen
│   ├── index.html
│   ├── styles.css
│   └── app.js
├── crates/                    # (Ab Meilenstein M1: Rust Cargo Workspace)
│   ├── vexel-protocol/        # IPC-Typen (JSON-RPC) & gemeinsame Config/Theme-Schemas
│   ├── vexel-ui/              # Gemeinsame leichtgewichtige UI-/Theme-Basis (tiny-skia + cosmic-text)
│   ├── vexel-wm/              # Wayland Stacking/Snap Compositor (smithay)
│   ├── vexel-shell/           # Taskleiste, Startmenü, SNI-Tray, Quick Settings, Notify & OSD
│   ├── vexel-polkit/          # Schlanker Polkit-D-Bus-Listener + On-Demand Auth-UI
│   ├── vexel-lock/            # On-Demand Lockscreen (ext-session-lock-v1)
│   ├── vexel-theme-sync/      # Token-Bridge für GTK3/4, Qt5/6 & Portal
│   ├── vexel-portal/          # xdg-desktop-portal Backend
│   ├── vexel-ctl/             # CLI-Client für Power User & Skripting
│   ├── vexel-files/           # First-Party High-Performance Dateimanager (M5)
│   ├── vexel-term/            # First-Party High-Performance Terminal (M5)
│   └── vexel-taskmgr/         # First-Party Task Manager & System-Monitor (M5)
└── themes/                    # Standard-Theme-Definitionen (*.toml)
    ├── slate-carbon.toml
    ├── frosted-fluent.toml
    └── crisp-daylight.toml
```

---

## 11. Entwicklungs-Roadmap & Umsetzungsstand

| Meilenstein | Ziel | Status & Ergebnis |
|---|---|---|
| **M0 — Design & Architektur** | UI-Design, Token-/Scaling-System & Architektur festzurren | ✅ Interaktiver HTML/CSS-Prototyp + `ARCHITECTURE.md` |
| **M1a — Stacking-Compositor (Nested) + Flake** | Cargo-Workspace, `flake.nix` (`devShell`), `vexel-wm` auf `smithay` | ✅ Fenster, Kanten-Resize, Z-Order, Hybrid SSD/CSD, Aero-Snap + Preview, Snap-Group-Divider |
| **M1b — DRM/KMS, VM-Workflow & Multi-Output** | `nix run .#vm` (QEMU/KVM + `virtio-vga-gl` VirGL + `virtio-tablet-pci`) | ✅ DRM/KMS, `udev`-Hotplug, VBlank-Pacing, Partial-Damage-Caches, Multi-Monitor, Fractional Scaling |
| **M2 — `vexel-ui`, Shell, Taskbar & Launcher** | `vexel-ui` + `vexel-shell` (`wl_shm`) + IPC + Virtuelle Desktops | ✅ Multi-Monitor-Taskbar, Desktops 1–9, `Super`-Tap Startmenü, Quick Launcher, Alt+Tab, Dynamische Cursor (`wp-cursor-shape-v1`), Window-Rules |
| **M3 — System-Integration & Themes** | SNI-Tray, Notifications/OSD, Quick Settings, Theme-Sync | ✅ SNI-Tray + DBusMenu, Media-/Brightness-OSD, 7 Themes (inkl. Frosted-Fluent-Blur & Catppuccin), GTK/Qt/Portal-Sync |
| **M4 — Daily-Driver-Session & NixOS-Module** | `vexel-lock`, `vexel-polkit`, `vexel-clip`, `vexel-shot`, `nixosModules` | ✅ `ext-session-lock-v1`, `zwp-idle-inhibit-manager-v1`, PAM-Lockscreen, Polkit, XWayland, NixOS & Home-Manager Module |
| **M5 — Native High-Performance Core-Apps** | `vexel-files`, `vexel-term`, `vexel-edit`, `vexel-taskmgr`, `vexel-view`, `vexel-settings` | ✅ Komplette native App-Suite (Dual-Pane, SMB/NFS, Thumbnails, Archive, Split-Panes, Git-Diff-Gutter, Projektsuche) mit `Xrgb8888`-Occlusion-Culling |
