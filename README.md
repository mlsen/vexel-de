# VEXEL DE (`vexel-de`)

Ein leichtgewichtiges, modernes Desktop Environment für Linux im klassischen Windows-Stil — kompakt gestaltet für Power User.

## Ziele

- **Windows-Stil:** Klassisches Floating/Stacking-Fenstermanagement mit kompakter Taskleiste unten, beschrifteten Task-Buttons, Fuzzy-Startmenü, System-Tray und Aero-Snap.
- **Low Resource:** Ziel-Fußabdruck **< 50 MiB RAM (PSS)** für das gesamte DE, Wayland-nativ, CPU/`wl_shm`-Shell ohne Electron-/JS- oder `wgpu`-UI-Overhead.
- **Multi-Theme:** Token-basierte Theme-Engine (*Slate Carbon*, *Frosted Fluent*, *Crisp Daylight*) inkl. automatischer GTK/Qt/Portal-Synchronisation.

## Inhalte im Repository

- [**ARCHITECTURE.md**](ARCHITECTURE.md) — Vollständiges Architekturkonzept (Stack, Prozessmodell, Fenstermanagement, Theme-Engine, GTK/Qt-Bridge, Roadmap).
- [**mockups/index.html**](mockups/index.html) — Interaktiver HTML/CSS-Designprototyp (ohne Build-Schritt direkt im Browser öffnen).

### Designprototyp ausprobieren

```bash
open mockups/index.html   # macOS
# bzw. xdg-open mockups/index.html unter Linux
```

Features im Prototyp:
- 3 umschaltbare Themes (*Slate Carbon*, *Frosted Fluent*, *Crisp Daylight*)
- Live-UI-Skalierung (`100%` / `115%` / `125%` / `140%` / `160%`) für große Monitore
- Frei verschiebbare, überlappende Fenster (Drag an Titelleiste, Doppelklick zum Maximieren, `– □ ×`)
- Interaktives Aero-Snap mit Live-Preview-Overlay (Rand-Drag für 50/50, Quadranten & Maximieren, plus `Alt + ←/→/↑`)
- Zentrierter Quick Launcher im Ulauncher-Stil (`Ctrl+K` / `Alt+Space`) mit Fuzzy-Suche, Live-Rechner, `>` Commands & `@` Fenster-Sprung
- Alt+Tab Window Switcher, Notification-Toasts (respektieren Do Not Disturb), Rechtsklick-Desktop-Menü, Startmenü & Quick Settings
