(() => {
  const root = document.documentElement;
  const canvas = document.getElementById("workspace-canvas");
  const taskList = document.getElementById("task-list");
  const windows = Array.from(document.querySelectorAll(".window"));
  const snapPreview = document.getElementById("snap-preview");
  const snapPreviewLabel = document.getElementById("snap-preview-label");

  const SNAP_CLASSES = ["maximized", "snap-left", "snap-right", "snap-tl", "snap-tr", "snap-bl", "snap-br"];
  const THEMES = ["carbon", "fluent", "crisp"];
  const THEME_NAMES = {
    carbon: "Slate Carbon",
    fluent: "Frosted Fluent",
    crisp: "Crisp Daylight",
  };

  let zCounter = 40;
  let focusedWin = document.getElementById("win-files");
  let uiScale = 1.15;
  let isDnd = false;

  // ---------------------------------------------------------------------------
  // 1. Theme & Scale Switcher
  // ---------------------------------------------------------------------------
  const themeBtns = document.querySelectorAll("[data-set-theme]");
  const scaleBtns = document.querySelectorAll("[data-set-scale]");

  function setTheme(theme, { persist = true, notify = false } = {}) {
    root.setAttribute("data-theme", theme);
    themeBtns.forEach((b) => b.classList.toggle("active", b.dataset.setTheme === theme));
    if (persist) {
      try { localStorage.setItem("vexel-theme", theme); } catch (_) {}
    }
    if (notify) {
      showToast({
        badge: "TS",
        app: "vexel-theme-sync",
        body: `Theme „${THEME_NAMES[theme] || theme}“ aktiv · GTK4, Qt6 & Portal synchronisiert.`,
        level: "ok",
      });
    }
  }
  themeBtns.forEach((b) => b.addEventListener("click", () => setTheme(b.dataset.setTheme, { notify: true })));

  function clampWindowToCanvas(win) {
    if (SNAP_CLASSES.some((c) => win.classList.contains(c))) return;
    const cw = canvas.clientWidth;
    const ch = canvas.clientHeight;
    if (!cw || !ch) return;
    const w = Math.min(win.offsetWidth || parseFloat(win.style.width) || 600, cw - 24);
    const h = Math.min(win.offsetHeight || parseFloat(win.style.height) || 400, ch - 24);
    const left = Math.min(Math.max(12, parseFloat(win.style.left) || 12), Math.max(12, cw - w - 12));
    const top = Math.min(Math.max(12, parseFloat(win.style.top) || 12), Math.max(12, ch - h - 12));
    win.style.width = `${Math.round(w)}px`;
    win.style.height = `${Math.round(h)}px`;
    win.style.left = `${Math.round(left)}px`;
    win.style.top = `${Math.round(top)}px`;
  }

  function setScale(scale, { rescaleWindows = true, persist = true } = {}) {
    const next = Number(scale);
    if (!Number.isFinite(next) || next <= 0) return;
    const ratio = next / uiScale;
    uiScale = next;
    root.setAttribute("data-scale", String(next));
    root.style.setProperty("--ui-scale", String(next));
    scaleBtns.forEach((b) => b.classList.toggle("active", Number(b.dataset.setScale) === next));
    if (persist) {
      try { localStorage.setItem("vexel-scale", String(next)); } catch (_) {}
    }

    if (rescaleWindows && ratio !== 1) {
      windows.forEach((win) => {
        if (SNAP_CLASSES.some((c) => win.classList.contains(c))) return;
        const w = parseFloat(win.style.width);
        const h = parseFloat(win.style.height);
        if (w) win.style.width = `${Math.round(w * ratio)}px`;
        if (h) win.style.height = `${Math.round(h * ratio)}px`;
        clampWindowToCanvas(win);
      });
    }
  }
  scaleBtns.forEach((b) => b.addEventListener("click", () => setScale(b.dataset.setScale)));

  // ---------------------------------------------------------------------------
  // 2. Notification Toast System (respects Do Not Disturb)
  // ---------------------------------------------------------------------------
  const toastStack = document.getElementById("toast-stack");
  let demoToastIdx = 0;
  const DEMO_TOASTS = [
    {
      badge: ">_",
      app: "cargo build --release",
      body: "vexel-wm kompiliert in 1.8s · Binary 4.2 MiB · 0 Warnungen.",
      level: "ok",
      actions: [{ label: "Terminal öffnen", run: () => openOrFocusWindow("win-term") }],
    },
    {
      badge: "PW",
      app: "PipeWire Audio",
      body: "Ausgabegerät gewechselt: Studio DAC · 48 kHz · 24-bit.",
      level: "info",
    },
    {
      badge: "NX",
      app: "nix flake check",
      body: "QEMU NixOS-VM-Test bestanden: vexel-wm + vexel-shell @ 44.2 MiB PSS.",
      level: "ok",
      actions: [{ label: "Task Manager", run: () => openOrFocusWindow("win-tm") }],
    },
    {
      badge: "FS",
      app: "udisks2 · Mount",
      body: "nas-share (smb://10.0.0.4/work) erfolgreich eingebunden.",
      level: "warn",
      actions: [{ label: "In Files öffnen", run: () => openOrFocusWindow("win-files") }],
    },
  ];

  function showToast({ badge = "VX", app = "VEXEL", body = "", level = "info", actions = [], force = false }) {
    if (isDnd && !force) return;

    while (toastStack.children.length >= 4) {
      toastStack.firstElementChild.remove();
    }

    const card = document.createElement("div");
    card.className = `toast-card ${level}`;
    card.innerHTML = `
      <div class="toast-head">
        <span class="toast-app"><span class="win-app-badge">${escapeHtml(badge)}</span>${escapeHtml(app)}</span>
        <button class="toast-close" title="Schließen">×</button>
      </div>
      <div class="toast-body">${escapeHtml(body)}</div>
    `;

    if (actions.length > 0) {
      const actRow = document.createElement("div");
      actRow.className = "toast-actions";
      actions.forEach((act) => {
        const btn = document.createElement("button");
        btn.className = "toast-act-btn";
        btn.textContent = act.label;
        btn.addEventListener("click", () => {
          act.run();
          card.remove();
        });
        actRow.appendChild(btn);
      });
      card.appendChild(actRow);
    }

    let timer = setTimeout(() => card.remove(), 5200);
    card.addEventListener("mouseenter", () => clearTimeout(timer));
    card.addEventListener("mouseleave", () => {
      timer = setTimeout(() => card.remove(), 2200);
    });
    card.querySelector(".toast-close").addEventListener("click", () => {
      clearTimeout(timer);
      card.remove();
    });

    toastStack.appendChild(card);
  }

  function triggerDemoToast() {
    if (isDnd) {
      showToast({
        badge: "DND",
        app: "Do Not Disturb aktiv",
        body: "Normale Benachrichtigungen sind aktuell stummgeschaltet (Quick Settings).",
        level: "warn",
        force: true,
      });
      return;
    }
    const item = DEMO_TOASTS[demoToastIdx % DEMO_TOASTS.length];
    demoToastIdx += 1;
    showToast(item);
  }

  document.getElementById("btn-test-toast").addEventListener("click", triggerDemoToast);

  function escapeHtml(str) {
    return String(str)
      .replace(/&/g, "&amp;")
      .replace(/</g, "&lt;")
      .replace(/>/g, "&gt;")
      .replace(/"/g, "&quot;");
  }

  // ---------------------------------------------------------------------------
  // 3. Window Management (Focus, Drag, Live Aero-Snap Preview, Min/Max/Close)
  // ---------------------------------------------------------------------------
  function clearSnapClasses(win) {
    win.classList.remove(...SNAP_CLASSES);
  }

  function focusWindow(win) {
    if (!win || win.dataset.closed === "true") return;
    win.classList.remove("minimized");
    windows.forEach((w) => w.classList.remove("focused"));
    zCounter += 1;
    win.style.zIndex = String(zCounter);
    win.classList.add("focused");
    focusedWin = win;
    renderTaskbar();
  }

  function openOrFocusWindow(id) {
    const win = document.getElementById(id);
    if (!win) return;
    win.dataset.closed = "false";
    win.style.display = "";
    focusWindow(win);
  }

  function minimizeWindow(win) {
    win.classList.add("minimized");
    win.classList.remove("focused");
    if (focusedWin === win) {
      const next = windows
        .filter((w) => w !== win && w.dataset.closed !== "true" && !w.classList.contains("minimized"))
        .sort((a, b) => Number(b.style.zIndex || 0) - Number(a.style.zIndex || 0))[0];
      focusedWin = next || null;
      if (focusedWin) focusedWin.classList.add("focused");
    }
    renderTaskbar();
  }

  function toggleMaximize(win) {
    const wasMax = win.classList.contains("maximized");
    clearSnapClasses(win);
    if (!wasMax) win.classList.add("maximized");
    focusWindow(win);
  }

  function snapWindow(win, zone) {
    clearSnapClasses(win);
    const map = {
      left: "snap-left",
      right: "snap-right",
      max: "maximized",
      tl: "snap-tl",
      tr: "snap-tr",
      bl: "snap-bl",
      br: "snap-br",
    };
    if (map[zone]) win.classList.add(map[zone]);
    focusWindow(win);
  }

  function closeWindow(win) {
    win.dataset.closed = "true";
    win.style.display = "none";
    clearSnapClasses(win);
    win.classList.remove("focused", "minimized");
    if (focusedWin === win) focusedWin = null;
    renderTaskbar();
  }

  // Live Aero-Snap zone detection while dragging
  function detectSnapZone(clientX, clientY) {
    const rect = canvas.getBoundingClientRect();
    const x = clientX - rect.left;
    const y = clientY - rect.top;
    const cw = rect.width;
    const ch = rect.height;
    const edge = 20;
    const corner = 84;

    if ((x <= edge && y <= corner) || (y <= edge && x <= corner)) return "tl";
    if ((x >= cw - edge && y <= corner) || (y <= edge && x >= cw - corner)) return "tr";
    if (x <= edge && y >= ch - corner) return "bl";
    if (x >= cw - edge && y >= ch - corner) return "br";
    if (y <= edge) return "max";
    if (x <= edge) return "left";
    if (x >= cw - edge) return "right";
    return null;
  }

  function updateSnapPreview(zone) {
    if (!zone) {
      snapPreview.classList.remove("visible");
      return;
    }
    const pad = 8;
    const zones = {
      left:  { top: `${pad}px`, left: `${pad}px`, width: `calc(50% - ${pad * 1.5}px)`, height: `calc(100% - ${pad * 2}px)`, label: "50% Links" },
      right: { top: `${pad}px`, left: `calc(50% + ${pad * 0.5}px)`, width: `calc(50% - ${pad * 1.5}px)`, height: `calc(100% - ${pad * 2}px)`, label: "50% Rechts" },
      max:   { top: `${pad}px`, left: `${pad}px`, width: `calc(100% - ${pad * 2}px)`, height: `calc(100% - ${pad * 2}px)`, label: "Maximieren" },
      tl:    { top: `${pad}px`, left: `${pad}px`, width: `calc(50% - ${pad * 1.5}px)`, height: `calc(50% - ${pad * 1.5}px)`, label: "Quadrant Oben-Links" },
      tr:    { top: `${pad}px`, left: `calc(50% + ${pad * 0.5}px)`, width: `calc(50% - ${pad * 1.5}px)`, height: `calc(50% - ${pad * 1.5}px)`, label: "Quadrant Oben-Rechts" },
      bl:    { top: `calc(50% + ${pad * 0.5}px)`, left: `${pad}px`, width: `calc(50% - ${pad * 1.5}px)`, height: `calc(50% - ${pad * 1.5}px)`, label: "Quadrant Unten-Links" },
      br:    { top: `calc(50% + ${pad * 0.5}px)`, left: `calc(50% + ${pad * 0.5}px)`, width: `calc(50% - ${pad * 1.5}px)`, height: `calc(50% - ${pad * 1.5}px)`, label: "Quadrant Unten-Rechts" },
    };
    const z = zones[zone];
    snapPreview.style.top = z.top;
    snapPreview.style.left = z.left;
    snapPreview.style.width = z.width;
    snapPreview.style.height = z.height;
    snapPreviewLabel.textContent = z.label;
    snapPreview.classList.add("visible");
  }

  // Bind window interactions & dragging
  windows.forEach((win) => {
    win.addEventListener("mousedown", () => focusWindow(win));

    const titlebar = win.querySelector("[data-drag-handle]");
    titlebar.addEventListener("dblclick", (e) => {
      if (e.target.closest(".win-controls")) return;
      toggleMaximize(win);
    });

    titlebar.addEventListener("mousedown", (e) => {
      if (e.button !== 0 || e.target.closest(".win-controls")) return;
      focusWindow(win);

      // Unsnap/unmaximize when starting to drag
      if (SNAP_CLASSES.some((c) => win.classList.contains(c))) {
        const w = Math.round(640 * uiScale);
        clearSnapClasses(win);
        win.style.left = `${Math.max(12, e.clientX - w / 2)}px`;
        win.style.top = `${Math.max(8, e.clientY - Math.round(titlebar.offsetHeight / 2))}px`;
      }

      const startX = e.clientX;
      const startY = e.clientY;
      const origLeft = win.offsetLeft;
      const origTop = win.offsetTop;
      const maxTop = canvas.clientHeight - Math.max(32, titlebar.offsetHeight);
      let activeSnapZone = null;

      function onMove(ev) {
        const dx = ev.clientX - startX;
        const dy = ev.clientY - startY;
        const nextLeft = Math.min(Math.max(-win.offsetWidth + 120, origLeft + dx), canvas.clientWidth - 120);
        const nextTop = Math.min(Math.max(0, origTop + dy), maxTop);
        win.style.left = `${nextLeft}px`;
        win.style.top = `${nextTop}px`;

        activeSnapZone = detectSnapZone(ev.clientX, ev.clientY);
        updateSnapPreview(activeSnapZone);
      }

      function onUp() {
        window.removeEventListener("mousemove", onMove);
        window.removeEventListener("mouseup", onUp);
        updateSnapPreview(null);
        if (activeSnapZone) snapWindow(win, activeSnapZone);
      }

      window.addEventListener("mousemove", onMove);
      window.addEventListener("mouseup", onUp);
    });

    win.querySelectorAll("[data-action]").forEach((btn) => {
      btn.addEventListener("click", (e) => {
        e.stopPropagation();
        const act = btn.dataset.action;
        if (act === "min") minimizeWindow(win);
        else if (act === "max") toggleMaximize(win);
        else if (act === "close") closeWindow(win);
        else if (act === "snap-left") snapWindow(win, "left");
        else if (act === "snap-right") snapWindow(win, "right");
      });
    });
  });

  // ---------------------------------------------------------------------------
  // 4. Taskbar Rendering (Windows-style labeled task buttons)
  // ---------------------------------------------------------------------------
  function renderTaskbar() {
    taskList.innerHTML = "";
    windows.forEach((win) => {
      if (win.dataset.closed === "true") return;
      const btn = document.createElement("button");
      const isMin = win.classList.contains("minimized");
      const isAct = win.classList.contains("focused") && !isMin;

      btn.className = "task-item" + (isAct ? " active" : "") + (isMin ? " minimized" : "");
      btn.innerHTML = `
        <span class="win-app-badge">${win.dataset.badge || "W"}</span>
        <span class="task-item-label">${win.dataset.short || win.dataset.title}</span>
      `;
      btn.title = win.dataset.title || "";
      btn.addEventListener("click", () => {
        if (isAct) minimizeWindow(win);
        else focusWindow(win);
      });
      taskList.appendChild(btn);
    });
  }
  renderTaskbar();

  // Desktop icons & Tray Task Manager trigger
  document.querySelectorAll("[data-open-win]").forEach((el) => {
    el.addEventListener("click", () => openOrFocusWindow(el.dataset.openWin));
  });
  document.getElementById("btn-tray-tm").addEventListener("click", () => openOrFocusWindow("win-tm"));

  // Cascade & 50/50 Snap helpers (scale- & viewport-aware)
  function cascadeWindows() {
    const s = uiScale;
    const cw = canvas.clientWidth || window.innerWidth;
    const ch = canvas.clientHeight || (window.innerHeight - 48);
    const baseOffsetX = Math.max(Math.round(104 * s), Math.round((cw - 1180 * s) / 2));
    const baseOffsetY = Math.max(Math.round(58 * s), Math.round((ch - 680 * s) / 2));

    const pos = [
      { id: "win-files", top: baseOffsetY, left: baseOffsetX, w: Math.round(690 * s), h: Math.round(455 * s) },
      { id: "win-term", top: baseOffsetY + Math.round(64 * s), left: baseOffsetX + Math.round(440 * s), w: Math.round(575 * s), h: Math.round(355 * s) },
      { id: "win-tm", top: baseOffsetY + Math.round(285 * s), left: baseOffsetX + Math.round(170 * s), w: Math.round(515 * s), h: Math.round(295 * s) },
    ];
    pos.forEach((p) => {
      const w = document.getElementById(p.id);
      if (!w) return;
      w.dataset.closed = "false";
      w.style.display = "";
      clearSnapClasses(w);
      w.classList.remove("minimized");
      const width = Math.min(p.w, cw - 24);
      const height = Math.min(p.h, ch - 24);
      w.style.width = `${width}px`;
      w.style.height = `${height}px`;
      w.style.left = `${Math.min(Math.max(12, p.left), Math.max(12, cw - width - 12))}px`;
      w.style.top = `${Math.min(Math.max(12, p.top), Math.max(12, ch - height - 12))}px`;
    });
    focusWindow(document.getElementById("win-files"));
  }

  function snapSplitDemo() {
    const f = document.getElementById("win-files");
    const t = document.getElementById("win-term");
    const tm = document.getElementById("win-tm");
    openOrFocusWindow("win-files");
    openOrFocusWindow("win-term");
    minimizeWindow(tm);
    snapWindow(f, "left");
    snapWindow(t, "right");
  }

  document.getElementById("btn-cascade").addEventListener("click", cascadeWindows);
  document.getElementById("btn-snap-demo").addEventListener("click", snapSplitDemo);

  // Show Desktop Sliver
  let desktopShown = false;
  document.getElementById("btn-show-desktop").addEventListener("click", () => {
    const openWins = windows.filter((w) => w.dataset.closed !== "true");
    if (!desktopShown) {
      openWins.forEach((w) => w.classList.add("minimized"));
      openWins.forEach((w) => w.classList.remove("focused"));
      desktopShown = true;
    } else {
      openWins.forEach((w) => w.classList.remove("minimized"));
      if (openWins[0]) focusWindow(openWins[0]);
      desktopShown = false;
    }
    renderTaskbar();
  });

  // Virtual Desktops
  const vdeskBtns = document.querySelectorAll(".vdesk-btn");
  vdeskBtns.forEach((btn) => {
    btn.addEventListener("click", () => {
      vdeskBtns.forEach((b) => b.classList.remove("active"));
      btn.classList.add("active");
    });
  });

  // ---------------------------------------------------------------------------
  // 5. Ulauncher-Style Quick Launcher (Apps, Live Calc, Commands, Windows, Paths)
  // ---------------------------------------------------------------------------
  const launcherOverlay = document.getElementById("launcher-overlay");
  const lnInput = document.getElementById("ln-input");
  const lnResults = document.getElementById("ln-results");
  const lnModePill = document.getElementById("ln-mode-pill");
  const lnCount = document.getElementById("ln-count");

  let lnItems = [];
  let lnIndex = 0;

  // Safe arithmetic evaluator (no eval / Function)
  function evaluateMath(raw) {
    const expr = raw.replace(/^=\s*/, "").replace(/,/g, ".").trim();
    if (!expr || !/^[0-9+\-*/().%\s]+$/.test(expr)) return null;
    if (!/[+\-*/%]/.test(expr)) return null;

    let pos = 0;
    const skipWs = () => { while (pos < expr.length && /\s/.test(expr[pos])) pos += 1; };

    function parseExpr() {
      let val = parseTerm();
      while (true) {
        skipWs();
        const ch = expr[pos];
        if (ch === "+" || ch === "-") {
          pos += 1;
          const rhs = parseTerm();
          val = ch === "+" ? val + rhs : val - rhs;
        } else break;
      }
      return val;
    }

    function parseTerm() {
      let val = parseFactor();
      while (true) {
        skipWs();
        const ch = expr[pos];
        if (ch === "*" || ch === "/" || ch === "%") {
          pos += 1;
          const rhs = parseFactor();
          if (ch === "*") val *= rhs;
          else if (ch === "/") val = rhs === 0 ? NaN : val / rhs;
          else val = rhs === 0 ? NaN : val % rhs;
        } else break;
      }
      return val;
    }

    function parseFactor() {
      skipWs();
      if (expr[pos] === "+") { pos += 1; return parseFactor(); }
      if (expr[pos] === "-") { pos += 1; return -parseFactor(); }
      if (expr[pos] === "(") {
        pos += 1;
        const val = parseExpr();
        skipWs();
        if (expr[pos] !== ")") throw new Error("Unclosed paren");
        pos += 1;
        return val;
      }
      const start = pos;
      let hasDot = false;
      while (pos < expr.length && (/[0-9]/.test(expr[pos]) || (!hasDot && expr[pos] === "."))) {
        if (expr[pos] === ".") hasDot = true;
        pos += 1;
      }
      if (start === pos) throw new Error("Expected number");
      return Number(expr.slice(start, pos));
    }

    try {
      const result = parseExpr();
      skipWs();
      if (pos !== expr.length || !Number.isFinite(result)) return null;
      const formatted = Number.isInteger(result) ? String(result) : Number(result.toFixed(6)).toString();
      return { expr, formatted };
    } catch (_) {
      return null;
    }
  }

  function getStaticLauncherCatalog() {
    return [
      { icon: "FS", title: "Files (vexel-files)", sub: "High-Performance Dateimanager · ~/code/vexel-de", tag: "APP", run: () => openOrFocusWindow("win-files") },
      { icon: ">_", title: "Terminal (vexel-term)", sub: "Wayland Rust Terminal · zsh", tag: "APP", run: () => openOrFocusWindow("win-term") },
      { icon: "TM", title: "Task Manager (vexel-taskmgr)", sub: "Leistung, Prozesse (PSS) & Systemd-Services", tag: "APP", run: () => openOrFocusWindow("win-tm") },
      { icon: "FX", title: "Firefox", sub: "Web Browser · Wayland Native (Portal Theme)", tag: "APP", run: () => showToast({ badge: "FX", app: "Firefox", body: "Startbefehl simuliert (firefox --wayland)." }) },
      { icon: "NV", title: "Neovim", sub: "Terminal Editor in vexel-term", tag: "APP", run: () => openOrFocusWindow("win-term") },
      { icon: "T1", title: "> Theme: Slate Carbon", sub: "Dark Precision UI · 0% Blur-Overhead", tag: "CMD", run: () => setTheme("carbon", { notify: true }) },
      { icon: "T2", title: "> Theme: Frosted Fluent", sub: "Modern Acrylic / Dual-Kawase Blur", tag: "CMD", run: () => setTheme("fluent", { notify: true }) },
      { icon: "T3", title: "> Theme: Crisp Daylight", sub: "High-Contrast Light Mode", tag: "CMD", run: () => setTheme("crisp", { notify: true }) },
      { icon: "SC", title: "> Scale: 100% (Kompakt)", sub: "vexel-ctl ui scale 1.0", tag: "CMD", run: () => setScale(1) },
      { icon: "SC", title: "> Scale: 115% (Standard Großmonitor)", sub: "vexel-ctl ui scale 1.15", tag: "CMD", run: () => setScale(1.15) },
      { icon: "SC", title: "> Scale: 125% (Komfort)", sub: "vexel-ctl ui scale 1.25", tag: "CMD", run: () => setScale(1.25) },
      { icon: "SC", title: "> Scale: 140% (4K / Groß)", sub: "vexel-ctl ui scale 1.4", tag: "CMD", run: () => setScale(1.4) },
      { icon: "WM", title: "> 50/50 Split-Snap", sub: "Files links · Terminal rechts andocken", tag: "CMD", run: snapSplitDemo },
      { icon: "WM", title: "> Fenster kaskadieren", sub: "Alle Fenster neu anordnen", tag: "CMD", run: cascadeWindows },
      { icon: "NT", title: "> Test-Benachrichtigung senden", sub: "D-Bus Notification Toast testen", tag: "CMD", run: triggerDemoToast },
      { icon: "LK", title: "> Session sperren (vexel-lock)", sub: "ext-session-lock-v1 · On-Demand", tag: "CMD", run: () => showToast({ badge: "LK", app: "vexel-lock", body: "Lockscreen würde via ext-session-lock-v1 starten.", level: "info" }) },
      { icon: "~/", title: "~/code/vexel-de", sub: "Projektverzeichnis in vexel-files öffnen", tag: "PATH", run: () => openOrFocusWindow("win-files") },
      { icon: "~/", title: "~/.config/vexel/vexel.kdl", sub: "Deklarative VEXEL-Konfiguration", tag: "PATH", run: () => openOrFocusWindow("win-files") },
      { icon: "/e", title: "/etc/nixos/flake.nix", sub: "NixOS System-Flake · programs.vexel.enable", tag: "PATH", run: () => openOrFocusWindow("win-files") },
    ];
  }

  function getOpenWindowItems() {
    return windows
      .filter((w) => w.dataset.closed !== "true")
      .map((w) => ({
        icon: w.dataset.badge || "W",
        title: `@ ${w.dataset.title || w.dataset.short}`,
        sub: w.classList.contains("minimized") ? "Minimiert · Monitor 1 (DP-1)" : "Offen · Monitor 1 (DP-1)",
        tag: "WIN",
        run: () => focusWindow(w),
      }));
  }

  function buildLauncherResults(rawQuery) {
    const q = rawQuery.trim();
    const results = [];
    let mode = "ALL";

    const calc = evaluateMath(q);
    if (calc) {
      mode = "CALC";
      results.push({
        icon: "=",
        title: `${calc.expr} = ${calc.formatted}`,
        sub: "Enter zum Kopieren in die Zwischenablage",
        tag: "CALC",
        isCalc: true,
        run: () => {
          if (navigator.clipboard) navigator.clipboard.writeText(calc.formatted).catch(() => {});
          showToast({ badge: "=", app: "Rechner", body: `Ergebnis „${calc.formatted}“ kopiert.`, level: "ok" });
        },
      });
    }

    const catalog = getStaticLauncherCatalog();
    const winItems = getOpenWindowItems();

    if (q.startsWith(">")) {
      mode = "CMD";
      const subq = q.slice(1).trim().toLowerCase();
      catalog.filter((i) => i.tag === "CMD" && `${i.title} ${i.sub}`.toLowerCase().includes(subq)).forEach((i) => results.push(i));
    } else if (q.startsWith("@")) {
      mode = "WIN";
      const subq = q.slice(1).trim().toLowerCase();
      winItems.filter((i) => `${i.title} ${i.sub}`.toLowerCase().includes(subq)).forEach((i) => results.push(i));
    } else if (q.startsWith("/") || q.startsWith("~")) {
      mode = "PATH";
      const subq = q.toLowerCase();
      catalog.filter((i) => i.tag === "PATH" && `${i.title} ${i.sub}`.toLowerCase().includes(subq)).forEach((i) => results.push(i));
    } else if (q.toLowerCase().startsWith("w ") && q.length > 2) {
      mode = "WEB";
      const term = q.slice(2).trim();
      results.push({
        icon: "W",
        title: `Web-Suche: „${term}“`,
        sub: "Im Standard-Browser öffnen (DuckDuckGo / Startpage)",
        tag: "WEB",
        run: () => showToast({ badge: "W", app: "Web-Suche", body: `Suche nach „${term}“ im Browser gestartet.` }),
      });
    } else if (q.startsWith("=")) {
      mode = "CALC";
    } else {
      const lq = q.toLowerCase();
      const pool = q ? [...catalog, ...winItems] : catalog.slice(0, 9);
      pool
        .filter((i) => !lq || `${i.title} ${i.sub} ${i.tag}`.toLowerCase().includes(lq))
        .slice(0, 9)
        .forEach((i) => results.push(i));
    }

    lnModePill.textContent = mode;
    lnItems = results;
    lnIndex = 0;
    renderLauncherResults();
  }

  function renderLauncherResults() {
    lnResults.innerHTML = "";
    lnCount.textContent = `${lnItems.length} ${lnItems.length === 1 ? "Treffer" : "Treffer"}`;

    if (lnItems.length === 0) {
      lnResults.innerHTML = `<div class="ln-empty">Keine Treffer — versuche <code>&gt; theme</code>, <code>@files</code> oder <code>2560 / 1.15</code></div>`;
      return;
    }

    lnItems.forEach((item, idx) => {
      const btn = document.createElement("button");
      btn.className = "ln-item" + (idx === lnIndex ? " selected" : "") + (item.isCalc ? " calc" : "");
      btn.setAttribute("role", "option");
      btn.innerHTML = `
        <div class="ln-item-left">
          <span class="ln-icon">${escapeHtml(item.icon)}</span>
          <div class="ln-item-text">
            <div class="ln-item-title">${escapeHtml(item.title)}</div>
            <div class="ln-item-sub">${escapeHtml(item.sub)}</div>
          </div>
        </div>
        <div class="ln-item-right">
          <span class="ln-tag">${escapeHtml(item.tag)}</span>
          ${idx === lnIndex ? "<kbd>↵</kbd>" : ""}
        </div>
      `;
      btn.addEventListener("mouseenter", () => {
        if (lnIndex !== idx) {
          lnIndex = idx;
          renderLauncherResults();
        }
      });
      btn.addEventListener("click", () => executeLauncherItem(idx));
      lnResults.appendChild(btn);
    });

    const activeEl = lnResults.children[lnIndex];
    if (activeEl) activeEl.scrollIntoView({ block: "nearest" });
  }

  function executeLauncherItem(idx) {
    const item = lnItems[idx];
    if (!item) return;
    toggleLauncher(false);
    item.run();
  }

  function toggleLauncher(force, initialText = "") {
    const next = typeof force === "boolean" ? force : !launcherOverlay.classList.contains("open");
    if (next) {
      toggleStart(false);
      toggleQS(false);
      toggleAltTab(false);
      closeContextMenu();
    }
    launcherOverlay.classList.toggle("open", next);
    launcherOverlay.setAttribute("aria-hidden", String(!next));
    if (next) {
      lnInput.value = initialText;
      buildLauncherResults(initialText);
      lnInput.focus();
    }
  }

  lnInput.addEventListener("input", () => buildLauncherResults(lnInput.value));
  lnInput.addEventListener("keydown", (e) => {
    if (e.key === "ArrowDown") {
      e.preventDefault();
      if (lnItems.length) {
        lnIndex = (lnIndex + 1) % lnItems.length;
        renderLauncherResults();
      }
    } else if (e.key === "ArrowUp") {
      e.preventDefault();
      if (lnItems.length) {
        lnIndex = (lnIndex - 1 + lnItems.length) % lnItems.length;
        renderLauncherResults();
      }
    } else if (e.key === "Enter") {
      e.preventDefault();
      executeLauncherItem(lnIndex);
    }
  });

  launcherOverlay.addEventListener("click", (e) => {
    if (e.target === launcherOverlay) toggleLauncher(false);
  });
  document.getElementById("btn-open-launcher").addEventListener("click", () => toggleLauncher(true));

  // ---------------------------------------------------------------------------
  // 6. Alt+Tab Window Switcher
  // ---------------------------------------------------------------------------
  const alttabOverlay = document.getElementById("alttab-overlay");
  const alttabGrid = document.getElementById("alttab-grid");
  let alttabWins = [];
  let alttabIndex = 0;
  let alttabOpenedByKey = false;

  function renderAltTab() {
    alttabGrid.innerHTML = "";
    alttabWins.forEach((win, idx) => {
      const card = document.createElement("button");
      card.className = "alttab-card" + (idx === alttabIndex ? " selected" : "");
      const stateText = win.classList.contains("minimized")
        ? "Minimiert"
        : win.classList.contains("maximized")
        ? "Maximiert"
        : win.classList.contains("snap-left")
        ? "Snap 50% L"
        : win.classList.contains("snap-right")
        ? "Snap 50% R"
        : "Aktiv";

      card.innerHTML = `
        <div class="alttab-thumb">
          <div class="alttab-thumb-bar"><span></span><span></span><span></span></div>
          <div class="alttab-thumb-body">
            <div class="alttab-line accent"></div>
            <div class="alttab-line" style="width: 88%;"></div>
            <div class="alttab-line" style="width: 72%;"></div>
            <div class="alttab-line" style="width: 60%;"></div>
          </div>
        </div>
        <div class="alttab-card-foot">
          <span class="win-app-badge">${escapeHtml(win.dataset.badge || "W")}</span>
          <div style="min-width:0;">
            <div class="alttab-card-name">${escapeHtml(win.dataset.short || win.dataset.title)}</div>
            <div class="alttab-card-state">${stateText}</div>
          </div>
        </div>
      `;
      card.addEventListener("mouseenter", () => {
        alttabIndex = idx;
        renderAltTab();
      });
      card.addEventListener("click", () => confirmAltTab());
      alttabGrid.appendChild(card);
    });
  }

  function toggleAltTab(force, { byKey = false } = {}) {
    const next = typeof force === "boolean" ? force : !alttabOverlay.classList.contains("open");
    if (next) {
      alttabWins = windows
        .filter((w) => w.dataset.closed !== "true")
        .sort((a, b) => Number(b.style.zIndex || 0) - Number(a.style.zIndex || 0));
      if (alttabWins.length === 0) return;

      toggleStart(false);
      toggleQS(false);
      toggleLauncher(false);
      closeContextMenu();
      alttabIndex = alttabWins.length > 1 ? 1 : 0;
      alttabOpenedByKey = byKey;
      renderAltTab();
    } else {
      alttabOpenedByKey = false;
    }
    alttabOverlay.classList.toggle("open", next);
    alttabOverlay.setAttribute("aria-hidden", String(!next));
  }

  function confirmAltTab() {
    const target = alttabWins[alttabIndex];
    toggleAltTab(false);
    if (target) focusWindow(target);
  }

  alttabOverlay.addEventListener("click", (e) => {
    if (e.target === alttabOverlay) toggleAltTab(false);
  });
  document.getElementById("btn-open-alttab").addEventListener("click", () => toggleAltTab(true, { byKey: false }));

  // ---------------------------------------------------------------------------
  // 7. Start Menu (Bottom-Left) + Live Search
  // ---------------------------------------------------------------------------
  const startMenu = document.getElementById("start-menu");
  const btnStart = document.getElementById("btn-start");
  const btnTbSearch = document.getElementById("btn-tb-search");
  const smSearch = document.getElementById("sm-search");
  const smApps = Array.from(document.querySelectorAll("#sm-app-list .sm-app"));

  function toggleStart(force) {
    const next = typeof force === "boolean" ? force : !startMenu.classList.contains("open");
    if (next) {
      toggleQS(false);
      toggleLauncher(false);
      toggleAltTab(false);
      closeContextMenu();
    }
    startMenu.classList.toggle("open", next);
    btnStart.classList.toggle("open", next);
    if (next) {
      smSearch.value = "";
      filterStartApps("");
      smSearch.focus();
    }
  }

  function filterStartApps(query) {
    const q = query.trim().toLowerCase();
    smApps.forEach((item) => {
      const txt = item.textContent.toLowerCase();
      item.style.display = txt.includes(q) ? "flex" : "none";
    });
  }

  btnStart.addEventListener("click", (e) => {
    e.stopPropagation();
    toggleStart();
  });
  btnTbSearch.addEventListener("click", (e) => {
    e.stopPropagation();
    toggleLauncher(true);
  });

  smSearch.addEventListener("input", () => filterStartApps(smSearch.value));

  document.querySelectorAll("[data-launch]").forEach((el) => {
    el.addEventListener("click", () => {
      openOrFocusWindow(el.dataset.launch);
      toggleStart(false);
    });
  });

  document.querySelectorAll("[data-theme-cmd]").forEach((el) => {
    el.addEventListener("click", () => {
      setTheme(el.dataset.themeCmd, { notify: true });
      toggleStart(false);
    });
  });

  document.getElementById("sm-cascade").addEventListener("click", () => {
    cascadeWindows();
    toggleStart(false);
  });
  document.getElementById("sm-snap").addEventListener("click", () => {
    snapSplitDemo();
    toggleStart(false);
  });

  // ---------------------------------------------------------------------------
  // 8. Quick Settings (Bottom-Right)
  // ---------------------------------------------------------------------------
  const qsEl = document.getElementById("quick-settings");
  const btnQs = document.getElementById("btn-qs");
  const volRange = document.getElementById("vol-range");
  const volVal = document.getElementById("vol-val");
  const trayVol = document.getElementById("tray-vol");
  const briRange = document.getElementById("bri-range");
  const briVal = document.getElementById("bri-val");
  const qsDndSub = document.getElementById("qs-dnd-sub");

  function toggleQS(force) {
    const next = typeof force === "boolean" ? force : !qsEl.classList.contains("open");
    if (next) {
      toggleStart(false);
      toggleLauncher(false);
      toggleAltTab(false);
      closeContextMenu();
    }
    qsEl.classList.toggle("open", next);
    btnQs.classList.toggle("open", next);
  }

  btnQs.addEventListener("click", (e) => {
    e.stopPropagation();
    toggleQS();
  });

  qsEl.querySelectorAll("[data-toggle-tile]").forEach((tile) => {
    tile.addEventListener("click", () => {
      const on = tile.classList.toggle("on");
      if (tile.hasAttribute("data-qs-dnd")) {
        isDnd = on;
        if (qsDndSub) qsDndSub.textContent = on ? "Ein · Stumm" : "Aus";
      }
    });
  });

  qsEl.querySelectorAll(".power-opt").forEach((opt) => {
    opt.addEventListener("click", () => {
      qsEl.querySelectorAll(".power-opt").forEach((o) => o.classList.remove("active"));
      opt.classList.add("active");
    });
  });

  volRange.addEventListener("input", () => {
    volVal.textContent = `${volRange.value}%`;
    trayVol.textContent = `VOL ${volRange.value}%`;
  });

  briRange.addEventListener("input", () => {
    briVal.textContent = `${briRange.value}%`;
  });

  // ---------------------------------------------------------------------------
  // 9. Desktop Right-Click Context Menu
  // ---------------------------------------------------------------------------
  const ctxMenu = document.getElementById("context-menu");

  function closeContextMenu() {
    ctxMenu.classList.remove("open");
  }

  canvas.addEventListener("contextmenu", (e) => {
    if (e.target.closest(".window")) return;
    e.preventDefault();
    toggleStart(false);
    toggleQS(false);
    ctxMenu.classList.add("open");
    const mw = ctxMenu.offsetWidth || 240;
    const mh = ctxMenu.offsetHeight || 260;
    const x = Math.min(e.clientX, window.innerWidth - mw - 10);
    const y = Math.min(e.clientY, canvas.clientHeight - mh - 10);
    ctxMenu.style.left = `${Math.max(8, x)}px`;
    ctxMenu.style.top = `${Math.max(8, y)}px`;
  });

  ctxMenu.querySelectorAll("[data-ctx]").forEach((btn) => {
    btn.addEventListener("click", () => {
      const act = btn.dataset.ctx;
      closeContextMenu();
      if (act === "launcher") toggleLauncher(true);
      else if (act === "term") openOrFocusWindow("win-term");
      else if (act === "files") openOrFocusWindow("win-files");
      else if (act === "tm") openOrFocusWindow("win-tm");
      else if (act === "snap") snapSplitDemo();
      else if (act === "cascade") cascadeWindows();
      else if (act === "toast") triggerDemoToast();
      else if (act === "cycle-theme") {
        const cur = root.getAttribute("data-theme") || "carbon";
        const next = THEMES[(THEMES.indexOf(cur) + 1) % THEMES.length];
        setTheme(next, { notify: true });
      }
    });
  });

  // Click outside closes flyouts & context menu
  document.addEventListener("click", (e) => {
    if (startMenu.classList.contains("open") && !startMenu.contains(e.target) && !btnStart.contains(e.target)) {
      toggleStart(false);
    }
    if (qsEl.classList.contains("open") && !qsEl.contains(e.target) && !btnQs.contains(e.target)) {
      toggleQS(false);
    }
    if (ctxMenu.classList.contains("open") && !ctxMenu.contains(e.target)) {
      closeContextMenu();
    }
  });

  // ---------------------------------------------------------------------------
  // 10. Global Keyboard Shortcuts
  // ---------------------------------------------------------------------------
  window.addEventListener("keydown", (e) => {
    const isAltTabOpen = alttabOverlay.classList.contains("open");
    const isLauncherOpen = launcherOverlay.classList.contains("open");

    if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "k") {
      e.preventDefault();
      toggleLauncher();
    } else if (e.altKey && e.code === "Space") {
      e.preventDefault();
      toggleLauncher();
    } else if (e.altKey && e.key === "Tab") {
      e.preventDefault();
      if (!isAltTabOpen) {
        toggleAltTab(true, { byKey: true });
      } else if (alttabWins.length) {
        const dir = e.shiftKey ? -1 : 1;
        alttabIndex = (alttabIndex + dir + alttabWins.length) % alttabWins.length;
        renderAltTab();
      }
    } else if (isAltTabOpen) {
      if (e.key === "ArrowRight" || e.key === "Tab") {
        e.preventDefault();
        alttabIndex = (alttabIndex + 1) % alttabWins.length;
        renderAltTab();
      } else if (e.key === "ArrowLeft") {
        e.preventDefault();
        alttabIndex = (alttabIndex - 1 + alttabWins.length) % alttabWins.length;
        renderAltTab();
      } else if (e.key === "Enter") {
        e.preventDefault();
        confirmAltTab();
      } else if (e.key === "Escape") {
        e.preventDefault();
        toggleAltTab(false);
      }
    } else if (e.key === "Escape") {
      toggleStart(false);
      toggleQS(false);
      toggleLauncher(false);
      toggleAltTab(false);
      closeContextMenu();
    } else if (!isLauncherOpen && e.altKey && e.key === "ArrowLeft" && focusedWin) {
      e.preventDefault();
      snapWindow(focusedWin, "left");
    } else if (!isLauncherOpen && e.altKey && e.key === "ArrowRight" && focusedWin) {
      e.preventDefault();
      snapWindow(focusedWin, "right");
    } else if (!isLauncherOpen && e.altKey && e.key === "ArrowUp" && focusedWin) {
      e.preventDefault();
      toggleMaximize(focusedWin);
    }
  });

  window.addEventListener("keyup", (e) => {
    if (e.key === "Alt" && alttabOpenedByKey && alttabOverlay.classList.contains("open")) {
      confirmAltTab();
    }
  });

  // ---------------------------------------------------------------------------
  // 11. Sparkline, Live Clock & Initial Layout
  // ---------------------------------------------------------------------------
  const spark = document.getElementById("spark-bars");
  [18, 22, 16, 20, 32, 26, 19, 17, 25, 29, 21, 18, 36, 24, 20, 22, 19, 15, 21, 28, 24, 19, 17, 22].forEach((h) => {
    const bar = document.createElement("span");
    bar.style.height = `${h}%`;
    spark.appendChild(bar);
  });

  function updateClock() {
    const now = new Date();
    const hh = String(now.getHours()).padStart(2, "0");
    const mm = String(now.getMinutes()).padStart(2, "0");
    document.getElementById("tray-time").textContent = `${hh}:${mm}`;
  }
  updateClock();
  setInterval(updateClock, 15000);

  // Restore saved preferences & lay out windows cleanly for current viewport
  try {
    const savedTheme = localStorage.getItem("vexel-theme");
    if (savedTheme) setTheme(savedTheme, { persist: false });
    const savedScale = localStorage.getItem("vexel-scale");
    if (savedScale) setScale(savedScale, { rescaleWindows: false, persist: false });
    else setScale(1.15, { rescaleWindows: false, persist: false });
  } catch (_) {
    setScale(1.15, { rescaleWindows: false, persist: false });
  }
  cascadeWindows();
})();
