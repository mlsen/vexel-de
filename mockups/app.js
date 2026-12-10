(() => {
  const root = document.documentElement;
  const canvas = document.getElementById("workspace-canvas");
  const taskList = document.getElementById("task-list");
  const windows = Array.from(document.querySelectorAll(".window"));

  let zCounter = 40;
  let focusedWin = document.getElementById("win-files");

  // ---------------------------------------------------------------------------
  // 1. Theme Switcher
  // ---------------------------------------------------------------------------
  const themeBtns = document.querySelectorAll("[data-set-theme]");
  function setTheme(theme) {
    root.setAttribute("data-theme", theme);
    themeBtns.forEach((b) => b.classList.toggle("active", b.dataset.setTheme === theme));
  }
  themeBtns.forEach((b) => b.addEventListener("click", () => setTheme(b.dataset.setTheme)));

  // ---------------------------------------------------------------------------
  // 2. Window Management (Focus, Drag, Minimize, Maximize, Snap, Close)
  // ---------------------------------------------------------------------------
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
    win.classList.remove("snap-left", "snap-right");
    win.classList.toggle("maximized");
    focusWindow(win);
  }

  function snapWindow(win, side) {
    win.classList.remove("maximized", "snap-left", "snap-right");
    if (side === "left") win.classList.add("snap-left");
    if (side === "right") win.classList.add("snap-right");
    focusWindow(win);
  }

  function closeWindow(win) {
    win.dataset.closed = "true";
    win.style.display = "none";
    win.classList.remove("focused", "minimized", "maximized", "snap-left", "snap-right");
    if (focusedWin === win) focusedWin = null;
    renderTaskbar();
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
      if (
        win.classList.contains("maximized") ||
        win.classList.contains("snap-left") ||
        win.classList.contains("snap-right")
      ) {
        const w = 560;
        win.classList.remove("maximized", "snap-left", "snap-right");
        win.style.left = `${Math.max(12, e.clientX - w / 2)}px`;
        win.style.top = `${Math.max(8, e.clientY - 14)}px`;
      }

      const startX = e.clientX;
      const startY = e.clientY;
      const origLeft = win.offsetLeft;
      const origTop = win.offsetTop;
      const maxTop = canvas.clientHeight - 36;

      function onMove(ev) {
        const dx = ev.clientX - startX;
        const dy = ev.clientY - startY;
        const nextLeft = Math.min(Math.max(-win.offsetWidth + 120, origLeft + dx), canvas.clientWidth - 120);
        const nextTop = Math.min(Math.max(0, origTop + dy), maxTop);
        win.style.left = `${nextLeft}px`;
        win.style.top = `${nextTop}px`;
      }

      function onUp() {
        window.removeEventListener("mousemove", onMove);
        window.removeEventListener("mouseup", onUp);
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
  // 3. Taskbar Rendering (Windows-style labeled task buttons)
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

  // Cascade & 50/50 Snap helpers
  function cascadeWindows() {
    const pos = [
      { id: "win-files", top: 58, left: 108, w: 650, h: 430 },
      { id: "win-term", top: 112, left: 520, w: 540, h: 325 },
      { id: "win-tm", top: 335, left: 260, w: 470, h: 265 },
    ];
    pos.forEach((p) => {
      const w = document.getElementById(p.id);
      if (!w) return;
      w.dataset.closed = "false";
      w.style.display = "";
      w.classList.remove("minimized", "maximized", "snap-left", "snap-right");
      w.style.top = `${p.top}px`;
      w.style.left = `${p.left}px`;
      w.style.width = `${p.w}px`;
      w.style.height = `${p.h}px`;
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

  // Show Desktop Sliver (Toggle minimize all / restore all)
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
  // 4. Start Menu (Bottom-Left) + Live Search
  // ---------------------------------------------------------------------------
  const startMenu = document.getElementById("start-menu");
  const btnStart = document.getElementById("btn-start");
  const btnTbSearch = document.getElementById("btn-tb-search");
  const smSearch = document.getElementById("sm-search");
  const smApps = Array.from(document.querySelectorAll("#sm-app-list .sm-app"));

  function toggleStart(force) {
    const next = typeof force === "boolean" ? force : !startMenu.classList.contains("open");
    if (next) toggleQS(false);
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
    toggleStart(true);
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
      setTheme(el.dataset.themeCmd);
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
  // 5. Quick Settings (Bottom-Right)
  // ---------------------------------------------------------------------------
  const qsEl = document.getElementById("quick-settings");
  const btnQs = document.getElementById("btn-qs");
  const volRange = document.getElementById("vol-range");
  const volVal = document.getElementById("vol-val");
  const trayVol = document.getElementById("tray-vol");
  const briRange = document.getElementById("bri-range");
  const briVal = document.getElementById("bri-val");

  function toggleQS(force) {
    const next = typeof force === "boolean" ? force : !qsEl.classList.contains("open");
    if (next) toggleStart(false);
    qsEl.classList.toggle("open", next);
    btnQs.classList.toggle("open", next);
  }

  btnQs.addEventListener("click", (e) => {
    e.stopPropagation();
    toggleQS();
  });

  qsEl.querySelectorAll("[data-toggle-tile]").forEach((tile) => {
    tile.addEventListener("click", () => tile.classList.toggle("on"));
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

  // Click outside closes flyouts
  document.addEventListener("click", (e) => {
    if (startMenu.classList.contains("open") && !startMenu.contains(e.target) && !btnStart.contains(e.target) && !btnTbSearch.contains(e.target)) {
      toggleStart(false);
    }
    if (qsEl.classList.contains("open") && !qsEl.contains(e.target) && !btnQs.contains(e.target)) {
      toggleQS(false);
    }
  });

  // Global keyboard shortcuts (Start/Search, Snap Left/Right, Esc)
  window.addEventListener("keydown", (e) => {
    if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "k") {
      e.preventDefault();
      toggleStart();
    } else if (e.key === "Escape") {
      toggleStart(false);
      toggleQS(false);
    } else if (e.altKey && e.key === "ArrowLeft" && focusedWin) {
      e.preventDefault();
      snapWindow(focusedWin, "left");
    } else if (e.altKey && e.key === "ArrowRight" && focusedWin) {
      e.preventDefault();
      snapWindow(focusedWin, "right");
    } else if (e.altKey && e.key === "ArrowUp" && focusedWin) {
      e.preventDefault();
      toggleMaximize(focusedWin);
    }
  });

  // ---------------------------------------------------------------------------
  // 6. Sparkline & Live Clock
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
})();
