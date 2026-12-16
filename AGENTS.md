# Repository Guidelines (VEXEL DE)

## Git Workflow
- **Commit frequently:** Make small, focused commits after each completed feature, fix, or self-contained refactoring once relevant tests/checks pass — avoid accumulating large multi-feature uncommitted diffs.
- **Conventional Commits:** Follow the repository's commit style (`feat:`, `fix:`, `refactor:`, `docs:`, `chore:`, with optional scope like `feat(settings): ...`).
- **Push only when requested** by the user, unless explicitly agreed otherwise.

## Verification & Dev Loop
- **Format, Tests & Clippy (run inside Nix dev shell):**
  ```bash
  nix develop --command cargo fmt --all
  nix develop --command cargo test --workspace
  nix develop --command cargo clippy --workspace --all-targets -- -D warnings
  ```
  CI (`.github/workflows/checks.yml`) fails on unformatted code or clippy warnings: `nix build .#checks.x86_64-linux.fmt` / `.clippy`.
- **Nested compositor testing:**
  ```bash
  nix develop --command cargo run -p vexel-wm
  nix develop --command cargo run -p vexel-wm -- --outputs 2
  ```
- **Live session hot-reload (no window loss):**
  - `vexel-dev-reload` (rebuilds `vexel-shell` and hot-restarts it)
  - `vexel-dev-reload files edit` (rebuilds core apps and registers `target/debug` via `vexel-ctl dev-bin`)

## Agent Debugging & Visual Verification (`vexel-ctl` & `vexel-mcp`)
- **Inspect live compositor state:** `vexel-ctl debug dump` (outputs, windows, layer surfaces, focus/MRU, desktops, theme/scale/locale, PSS stats, `dev_bin_dir`, shell PID).
- **Visual verification:** `vexel-ctl screenshot /tmp/vexel-check.png` (captures compositor framebuffer via `CaptureScreen` IPC and encodes PNG).
- **Control live session:** `vexel-ctl outputs`, `vexel-ctl spawn <cmd>`, `vexel-ctl window list|focus|snap|close`, `vexel-ctl shell restart`.
- **QEMU VM QMP bridge (`nix run .#vm`):** Exposes `${XDG_CACHE_HOME:-$HOME/.cache}/vexel-de/vm/qmp.sock` and `serial.log`:
  - `vexel-ctl vm status`
  - `vexel-ctl vm screenshot /tmp/vm.png`
  - `vexel-ctl vm key ret` / `vexel-ctl vm key ctrl-alt-f2`
  - `vexel-ctl vm click 1280 720` (`--button right`, `--count 2`), `vexel-ctl vm move X Y`, `vexel-ctl vm drag X1 Y1 X2 Y2`, `vexel-ctl vm scroll -3 --at 1280,720` — pixel coordinates as in `vm screenshot` (each screenshot records the display size for later pointer commands)
  - `vexel-ctl vm key-down alt` / `vexel-ctl vm key tab` / `vexel-ctl vm key-up alt` (hold modifiers across presses, e.g. the Alt+Tab switcher; `vm key` presses and releases a whole chord)
  - `vexel-ctl vm type "Hallo Welt\n"` (US/altgr-intl layout incl. äöüß; `\n` = Enter)
  - `vexel-ctl vm ssh vexel-ctl debug dump` (key-only SSH as `ml` on 127.0.0.1:2222; key generated per VM state dir and handed in via QEMU fw_cfg)
  - `vexel-ctl vm serial --lines 100`
- **MCP server (`vexel-mcp`):** On-demand stdio MCP server (0 MiB idle) exposing `vexel_debug_dump`, `vexel_screenshot`, `vexel_window_action`, `vexel_spawn`, `vexel_hot_reload`, `vexel_logs`, and `vexel_vm_*` (status, screenshot, send_key, click incl. drag/hover, scroll, type, serial). Example `~/.gemini/config/mcp_config.json` entry:
  ```json
  {
    "mcpServers": {
      "vexel": {
        "command": "/home/ml/Code/vexel/vexel-de/target/debug/vexel-mcp"
      }
    }
  }
  ```
