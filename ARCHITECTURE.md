# VEXEL DE — Architekturkonzept

> **Ein leichtgewichtiges, modernes Desktop Environment für Linux im klassischen Windows-Stil — entwickelt für Power User.**

---

## 1. Vision & Design-Prinzipien

VEXEL schließt die Lücke zwischen ressourcenhungrigen Desktop Environments (GNOME, KDE Plasma) und minimalistischen Tiling-Window-Manager-Eigenbauten (Sway, Hyprland):

1. **Windows-Stil statt Tiling-Zwang:** Klassisches Floating/Stacking-Fenstermanagement mit kompakter Taskleiste unten, echten beschrifteten Task-Buttons, Startmenü unten links, System-Tray unten rechts und optionalem **Aero-Snap** (50/50, Quadranten, Maximieren per Maus & Tastatur).
2. **Kompaktes Power-User-UI:** Hohe Informationsdichte, klare 1 px visuelle Hierarchie, schnelle Tastaturbedienung (`Super`/`⌘K` Fuzzy-Startmenü, `Alt+Tab`, `Alt+←/→` Snap), Live-Systemtelemetrie ohne visuellen Ballast.
3. **Radikal Low Resource:** Ziel-Fußabdruck des gesamten DE im Idle **< 50 MiB RSS**, Frame-Budget **< 1,2 ms** bei 120–240 Hz VRR, keine Electron-/JavaScript-Runtimes.
4. **Multi-Theme per Design-Tokens:** Ein einziger UI-Code bedient mehrere vollwertige Stilrichtungen (*Slate Carbon*, *Frosted Fluent*, *Crisp Daylight* + eigene User-Themes) über eine zentrale `theme.toml`.
5. **Nahtlose Kompatibilität:** Bestehende Linux-Software (GTK3/GTK4, Qt5/Qt6, Firefox, Chromium/Electron, Steam/XWayland) läuft nativ und wird optisch über eine leichtgewichtige Theme-Bridge integriert.

---

## 2. System- & Prozess-Architektur

VEXEL folgt einem modularen Multi-Prozess-Design: Der Compositor bleibt minimal und absturzsicher, während UI-Komponenten über Standard-Wayland-Protokolle (`wlr-layer-shell`) angedockt und seltene Overlays **on-demand** gestartet werden.

```mermaid
flowchart TD
    subgraph Session["vexel-session (Systemd User Target)"]
        WM["vexel-wm<br/>Wayland Compositor + Stacking/Snap<br/>(Rust + smithay)"]
        TB["vexel-taskbar<br/>Taskbar, Startmenü, Tray, Quick Settings<br/>(wlr-layer-shell)"]
        ND["vexel-notifyd<br/>D-Bus Notifications<br/>(zbus + layer-shell)"]
        TS["vexel-theme-sync<br/>GTK / Qt / Portal Token-Bridge<br/>(on-change)"]
        OD["On-Demand Tools<br/>vexel-lock · vexel-osd · vexel-polkit<br/>(0 MiB im Idle)"]
        CTL["vexel-ctl<br/>CLI / Scripting Client"]
    end

    subgraph System["Linux / System-Services (D-Bus & Kernel)"]
        DRM["DRM/KMS + libinput + GPU"]
        PW["PipeWire (Audio)"]
        NM["NetworkManager / iwd + BlueZ + UPower"]
        PORTAL["xdg-desktop-portal-vexel<br/>(Color-Scheme, Screenshare, Filepicker)"]
    end

    subgraph Apps["Nutzer-Anwendungen"]
        GTK["GTK3 / GTK4 / libadwaita"]
        QT["Qt5 / Qt6"]
        WEB["Firefox / Chromium / Electron"]
        XW["X11 Apps (XWayland on-demand)"]
    end

    WM <--> DRM
    TB -- "wlr-layer-shell + IPC" --> WM
    ND -- "wlr-layer-shell" --> WM
    OD -- "ext-session-lock / layer-shell" --> WM
    CTL -- "Unix Socket (JSON-RPC)" --> WM
    TB <--> PW
    TB <--> NM
    TS --> GTK
    TS --> QT
    TS --> PORTAL
    Apps -- "Wayland / xdg-shell / xdg-decoration" --> WM
```

---

## 3. Technologie-Stack

| Komponente | Gewählter Stack | Begründung |
|---|---|---|
| **Display-Protokoll** | **Wayland-only** (+ XWayland on-demand) | Sauberes Damage-Tracking, VRR, HDR-Perspektive, Fractional Scaling, kein X11-Security-/Legacy-Ballast. |
| **Compositor (`vexel-wm`)** | **Rust + `smithay`** | Memory-safe, hervorragende Wayland-Protokollabdeckung, flexibler GPU-Renderer (GLES/Vulkan), bewährt in COSMIC & Niri. |
| **Shell UI (`vexel-taskbar`, OSD, Startmenü)** | **Rust + `iced`** *(oder `tiny-skia` + `cosmic-text` + `smithay-client-toolkit`)* | Nativ GPU-/CPU-beschleunigt, winzige Binaries, reaktive Architektur ohne Browser-/JS-Engine. |
| **D-Bus & System-Services** | **`zbus` (Pure Rust)** | Async-first, keine GLib-Abhängigkeit, direkte Anbindung an PipeWire, NetworkManager/`iwd`, BlueZ, UPower, logind. |
| **Konfiguration** | **KDL (`vexel.kdl`) + TOML (`theme.toml`)** | Menschenlesbar, Git-/Dotfiles-freundlich, atomares Hot-Reload ohne binäre Registry. |
| **IPC** | **Unix Domain Socket + JSON-RPC 2.0** | Leicht debuggbar, skriptbar über `vexel-ctl`, stabile Schnittstelle für Drittanbieter-Widgets/Skripte. |

---

## 4. Fenstermanagement (Windows-Stil)

`vexel-wm` implementiert ein klassisches **Stacking/Floating-WM** mit modernen Power-User-Funktionen:

- **Z-Order & Fokus:** Click-to-focus (optional Focus-follows-mouse konfigurierbar), sauberes Modal-/Transient-Parent-Handling für Dialoge.
- **Server-Side Decorations (SSD):** Über `xdg-decoration-unstable-v1` signalisiert `vexel-wm` standardmäßig `server_side`. Dadurch erhalten kompatible Apps einheitliche, kompakte **29 px Titelleisten** (`Icon | Titel | Snap | – | □ | ×`) passend zum aktiven Theme.
- **Snap-Engine (Aero-Snap):**
  - Drag an linken/rechten Rand → **50/50 Split**
  - Drag an oberen Rand → **Maximieren**
  - Drag in Ecken → **Quadranten (25 %)**
  - Tastatur: `Alt + ←/→/↑/↓` bzw. `Super + Pfeiltasten`
  - **Snap-Groups:** Zwei nebeneinander gesnappte Fenster lassen sich über einen gemeinsamen Divider stufenlos skalieren.
- **Virtuelle Desktops:** Leichtgewichtige Desktop-Gruppen (`1`–`9`), direkt in der Taskleiste schaltbar, inkl. Sticky-Fenster („Auf allen Desktops“).
- **Alt-Tab-Switcher:** Kompakter, latenzfreier Overlay-Switcher mit Fenster-Vorschau (Live-Texture aus dem Compositor) oder dichter Listenansicht.

---

## 5. Token-basierte Theme-Engine & GTK/Qt-Integration

### 5.1 Zentrale Design-Tokens (`theme.toml`)

Alle Themes nutzen denselben Satz aus ~30 semantischen Tokens:

```toml
[meta]
name = "Slate Carbon"
appearance = "dark"        # "dark" | "light"

[geometry]
taskbar_height = 36
titlebar_height = 29
window_radius = 5          # 0..10 px
popover_radius = 6
border_width = 1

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

Bei jedem Theme-Wechsel synchronisiert `vexel-theme-sync` (läuft on-change, beendet sich danach → **0 MiB Idle**) automatisch die Ökosysteme:

| Ziel-Ökosystem | Mechanismus | Effekt |
|---|---|---|
| **GTK3 & GTK4 / libadwaita** | Generierte `~/.config/gtk-{3,4}.0/gtk.css` (`@define-color` + kompakte Headerbar/Padding-Overrides) + `gsettings` | Einheitliche Farben, Radien, kompaktere Dichte, Icons & Fonts |
| **Qt5 & Qt6** | Eigenes leichtgewichtiges `vexel-qt-platformtheme` *(Phase 1: `qt6ct` Farbpalette + QSS)* | Konsistente Farben, Fonts, native SSD-Titelleisten & Portal-Filepicker |
| **Browser / Electron / Flatpaks** | `xdg-desktop-portal` (`org.freedesktop.appearance.color-scheme` & `accent-color`) | Sofortiger Dark/Light-Wechsel in Firefox, Chrome, VS Code & Flatpaks |
| **X11 / XWayland** | `Xft` / `XSETTINGS` via XWayland-Bridge | Korrekte Skalierung (DPI), Cursor-Theme & Schriftglättung |

---

## 6. IPC, CLI & Konfiguration

### Deklarative Konfiguration (`~/.config/vexel/vexel.kdl`)

```kdl
theme "slate-carbon"

output "DP-1" {
    mode "2560x1440@144"
    scale 1.0
    vrr "on-demand"
}

taskbar {
    position "bottom"
    height 36
    show-telemetry true
    show-desktop-sliver true
    task-style "icon-and-label"
}

window-rules {
    rule app-id="pavucontrol" floating=true center=true
    rule app-id="foot" opacity=0.96
}

keybinds {
    bind "Super" { toggle-start-menu; }
    bind "Alt+Left" { snap "left"; }
    bind "Alt+Right" { snap "right"; }
    bind "Alt+Up" { toggle-maximize; }
    bind "Ctrl+Shift+Escape" { spawn "vexel-taskmgr"; }
}
```

### CLI-Steuerung (`vexel-ctl`)

```bash
vexel-ctl theme set frosted-fluent
vexel-ctl window list --json
vexel-ctl window snap focused left
vexel-ctl desktop switch 2
vexel-ctl stats --rss
vexel-ctl reload
```

---

## 7. Ressourcen- & Performance-Budgets

| Prozess | Ziel-RAM (RSS Idle) | Ziel-CPU (Idle) | Anmerkung |
|---|---:|---:|---|
| `vexel-wm` | 18–24 MiB | < 0,3 % | Damage-tracked Rendering, 0 FPS bei statischem Bild |
| `vexel-taskbar` | 10–14 MiB | < 0,1 % | Startmenü & Quick Settings lazily gerendert |
| `vexel-notifyd` | 3–4 MiB | 0,0 % | Reiner D-Bus-Listener, Surface nur bei aktiver Meldung |
| `vexel-portal` | 3–5 MiB | 0,0 % | D-Bus-aktiviert |
| `vexel-osd` / `polkit` / `lock` | **0 MiB** | 0,0 % | On-demand gestartet & danach beendet |
| **Gesamt-DE** | **~35–48 MiB** | **< 0,5 %** | **Frame-Budget < 1,2 ms @ 144 Hz** |

---

## 8. Geplante Repository-Struktur

```text
linux-desktop/
├── ARCHITECTURE.md            # Dieses Architekturkonzept
├── README.md                  # Einstieg & Überblick
├── mockups/                   # Interaktive HTML/CSS-Designprototypen
│   ├── index.html
│   ├── styles.css
│   └── app.js
├── crates/                    # (Ab Meilenstein M1: Rust Cargo Workspace)
│   ├── vexel-protocol/        # IPC-Typen (JSON-RPC) & gemeinsame Config/Theme-Schemas
│   ├── vexel-wm/              # Wayland Stacking/Snap Compositor (smithay)
│   ├── vexel-taskbar/         # Taskleiste, Startmenü, System-Tray, Quick Settings
│   ├── vexel-notifyd/         # Leichtgewichtiger Notification-Daemon
│   ├── vexel-theme-sync/      # Token-Bridge für GTK3/4, Qt5/6 & Portal
│   ├── vexel-portal/          # xdg-desktop-portal Backend
│   └── vexel-ctl/             # CLI-Client für Power User & Skripting
└── themes/                    # Standard-Theme-Definitionen (*.toml)
    ├── slate-carbon.toml
    ├── frosted-fluent.toml
    └── crisp-daylight.toml
```

---

## 9. Entwicklungs-Roadmap

| Meilenstein | Ziel | Ergebnis |
|---|---|---|
| **M0 — Design & Architektur** *(aktuell)* | UI-Design, Token-System & Architektur festzurren | Interaktiver HTML/CSS-Prototyp + `ARCHITECTURE.md` |
| **M1 — Minimaler Stacking-Compositor** | `vexel-wm` auf Basis von `smithay` (Nested unter Wayland/X11 zum Entwickeln) | Fenster öffnen, verschieben, skalieren, Z-Order, SSD-Titelleisten, 50/50-Snap |
| **M2 — Taskbar & Startmenü** | `vexel-taskbar` via `wlr-layer-shell` + IPC zu `vexel-wm` | Task-Buttons mit Live-Status, Fuzzy-Startmenü, System-Tray, Uhr, Show-Desktop |
| **M3 — System-Integration & Themes** | `vexel-theme-sync`, `vexel-notifyd`, Quick Settings (`zbus`) | Hot-Reload der 3 Themes inkl. GTK/Qt/Portal-Sync, PipeWire/Wi-Fi/Akku |
| **M4 — Daily-Driver-Session** | `vexel-lock`, `xdg-desktop-portal`, Multi-Monitor, XWayland on-demand | Vollständige Login-Session (TTY / greetd / SDDM) unter < 50 MiB RSS |
