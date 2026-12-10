# VEXEL DE (`linux-desktop`)

Ein leichtgewichtiges, modernes Desktop Environment für Linux im klassischen Windows-Stil — kompakt gestaltet für Power User.

## Ziele

- **Windows-Stil:** Klassisches Floating/Stacking-Fenstermanagement mit kompakter Taskleiste unten, beschrifteten Task-Buttons, Fuzzy-Startmenü, System-Tray und Aero-Snap.
- **Low Resource:** Ziel-Fußabdruck **< 50 MiB RAM (RSS)** für das gesamte DE, Wayland-nativ, keine Electron-/JS-Runtimes.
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
- Frei verschiebbare, überlappende Fenster (Drag an Titelleiste, Doppelklick zum Maximieren, `– □ ×`)
- Aero-Snap (`Alt + ←` / `Alt + →`, oder Buttons oben)
- Kompaktes Startmenü mit Live-Suche (`⌘K` / `Ctrl+K`), Quick Settings & „Desktop anzeigen“-Streifen
