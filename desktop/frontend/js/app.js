(() => {
  const invoke = window.__TAURI__?.core?.invoke;
  if (!invoke) {
    document.getElementById("status-line").textContent = "Tauri bridge unavailable";
    return;
  }

  const FORMAT_DIMS = {
    polaroid_600: {
      w: 88.9,
      h: 107.95,
      innerW: 79.0,
      innerH: 79.0,
      top: 5.5,
      side: 4.95,
      bottom: 23.45,
      hasRound: true,
      short: "Polaroid 600",
    },
    polaroid_go: {
      w: 53.9,
      h: 66.6,
      innerW: 46.0,
      innerH: 47.0,
      top: 3.8,
      side: 3.95,
      bottom: 15.8,
      hasRound: false,
      short: "Polaroid Go",
    },
    instax_mini: {
      w: 54.0,
      h: 86.0,
      innerW: 46.0,
      innerH: 62.0,
      top: 6.0,
      side: 4.0,
      bottom: 18.0,
      hasRound: false,
      short: "Instax Mini",
    },
    instax_square: {
      w: 72.0,
      h: 86.0,
      innerW: 62.0,
      innerH: 62.0,
      top: 7.0,
      side: 5.0,
      bottom: 17.0,
      hasRound: false,
      short: "Instax Square",
    },
    instax_wide: {
      w: 108.0,
      h: 86.0,
      innerW: 99.0,
      innerH: 62.0,
      top: 6.5,
      side: 4.5,
      bottom: 17.5,
      hasRound: false,
      short: "Instax Wide",
    },
    custom: { w: 80.0, h: 100.0, short: "Custom" },
  };

  const CURVE_PRESETS = {
    epson_photo: { gamma: 1.22, points: [[0, 0], [1, 1]] },
    linear: { gamma: 1.0, points: [[0, 0], [1, 1]] },
    polaroid: { gamma: 1.25, points: [[0, 0], [0.2, 0.26], [0.5, 0.58], [0.8, 0.84], [1, 1]] },
    s_curve: { gamma: 1.22, points: [[0, 0], [0.25, 0.2], [0.5, 0.52], [0.75, 0.82], [1, 1]] },
    shadow_lift: { gamma: 1.2, points: [[0, 0], [0.18, 0.27], [0.45, 0.53], [0.78, 0.82], [1, 1]] },
  };

  function clonePoints(pts) {
    return pts.map(([x, y]) => [x, y]);
  }

  const state = {
    scanners: [],
    caps: null,
    prescan: null,
    frames: [],
    selectedId: null,
    rawBedOpen: false,
    showInnerGuides: true,
    activeTab: "frames",
    gallerySize: "large",
    previewUrls: new Map(),
    savedByFrameId: new Map(),
    savedHistory: [],
    previewBatchSeq: 0,
    framePreviewSeq: new Map(),
    framePreviewTimers: new Map(),
    allPreviewTimer: null,
    lightbox: { mode: null, index: 0 },
    drag: null,
    curveDragIdx: null,
    outputDir: "",
    adjustments: {
      apply_scanner_icc: true,
      auto_levels: true,
      neutralize_white_border: false,
      black_point: 0,
      white_point: 255,
      gamma: 1.22,
      curve_points: [[0, 0], [1, 1]],
      saturation: 0,
      lut_path: null,
      lut_strength: 1.0,
    },
    lutInfo: null,
    lutMissing: false,
    formatDefaultAngles: {},
    scannerBedRotations: {},
    customEsclUrls: [],
    reframe: {
      enabled: false,
      inner_inset_mm: 0.6,
      border_rgb: [248, 247, 244],
      export_inner: true,
    },
    saveSettingsTimer: null,
    settingsLoaded: false,
    autoScanEnabled: true,
    autoScanDelaySec: 10,
    autoScanRemainingSec: 0,
    autoScanDeadlineMs: 0,
    autoScanInterval: null,
    autoScanDismissed: false,
    previewsLoading: false,
    isRefitting: false,
    lastActivityResetMs: 0,
    prescanScanned: false,
    isScanning: false,
    isConnecting: false,
    connectTickTimer: null,
    activeOp: null,
    cancelling: false,
  };

  const el = {
    status: document.getElementById("status-line"),
    workspace: document.getElementById("workspace"),
    bedPane: document.getElementById("bed-pane"),
    btnExpandBedRail: document.getElementById("btn-expand-bed-rail"),
    railFrameCount: document.getElementById("rail-frame-count"),
    railBedThumb: document.getElementById("rail-bed-thumb"),
    btnCollapseBed: document.getElementById("btn-collapse-bed"),
    btnToggleRawBed: document.getElementById("btn-toggle-raw-bed"),
    tabFrames: document.getElementById("tab-frames"),
    tabFramesCount: document.getElementById("tab-frames-count"),
    tabSaved: document.getElementById("tab-saved"),
    tabSavedCount: document.getElementById("tab-saved-count"),
    btnToggleInnerGuides: document.getElementById("btn-toggle-inner-guides"),
    btnBedGuides: document.getElementById("btn-bed-guides"),
    btnFlipRawBed: document.getElementById("btn-flip-raw-bed"),
    gallerySize: document.getElementById("gallery-size"),
    btnGalleryRedetect: document.getElementById("btn-gallery-redetect"),
    galleryEmpty: document.getElementById("gallery-empty"),
    galleryEmptyTitle: document.getElementById("gallery-empty-title"),
    galleryEmptyDesc: document.getElementById("gallery-empty-desc"),
    btnEmptyOpenBed: document.getElementById("btn-empty-open-bed"),
    frameGallery: document.getElementById("frame-gallery"),
    scannerSelect: document.getElementById("scanner-select"),
    btnRefreshScanners: document.getElementById("btn-refresh-scanners"),
    btnAddNetworkScanner: document.getElementById("btn-add-network-scanner"),
    btnOpenFile: document.getElementById("btn-open-file"),
    netDialog: document.getElementById("network-scanner-dialog"),
    netForm: document.getElementById("network-scanner-form"),
    inpNetUrl: document.getElementById("inp-net-url"),
    netError: document.getElementById("net-dialog-error"),
    btnNetClose: document.getElementById("btn-net-close"),
    btnNetCancel: document.getElementById("btn-net-cancel"),
    btnNetSubmit: document.getElementById("btn-net-submit"),
    prescanDpi: document.getElementById("prescan-dpi"),
    bgMode: document.getElementById("bg-mode"),
    btnPrescan: document.getElementById("btn-prescan"),
    fineDpi: document.getElementById("fine-dpi"),
    bitDepth: document.getElementById("bit-depth"),
    exportFormat: document.getElementById("export-format"),
    btnChooseDir: document.getElementById("btn-choose-dir"),
    outputDirLabel: document.getElementById("output-dir-label"),
    btnCancel: document.getElementById("btn-cancel"),
    btnScanSave: document.getElementById("btn-scan-save"),
    scanEstimate: document.getElementById("scan-estimate"),
    progressWrap: document.getElementById("progress-bar-wrap"),
    progressLabel: document.getElementById("progress-label"),
    progressEta: document.getElementById("progress-eta"),
    progressFill: document.getElementById("progress-fill"),
    bedMeta: document.getElementById("bed-meta"),
    btnRedetect: document.getElementById("btn-redetect"),
    btnAddFrame: document.getElementById("btn-add-frame"),
    btnDeleteFrame: document.getElementById("btn-delete-frame"),
    emptyState: document.getElementById("empty-state"),
    bedStage: document.getElementById("bed-stage"),
    prescanImg: document.getElementById("prescan-img"),
    overlaySvg: document.getElementById("overlay-svg"),
    frameCount: document.getElementById("frame-count"),
    frameList: document.getElementById("frame-list"),
    inspectorBody: document.getElementById("inspector-body"),
    inspectorEmpty: document.getElementById("inspector-empty"),
    chinBadge: document.getElementById("chin-badge"),
    btnEditOnBed: document.getElementById("btn-edit-on-bed"),
    btnInspectorDelete: document.getElementById("btn-inspector-delete"),
    inpEnabled: document.getElementById("inp-enabled"),
    inpLabel: document.getElementById("inp-label"),
    inpFormat: document.getElementById("inp-format"),
    btnRotCcw: document.getElementById("btn-rot-ccw"),
    btnRotCw: document.getElementById("btn-rot-cw"),
    btnRot180: document.getElementById("btn-rot-180"),
    btnFlipBed180: document.getElementById("btn-flip-bed-180"),
    btnAutoLevel: document.getElementById("btn-auto-level"),
    outRotValue: document.getElementById("out-rot-value"),
    inpRot: document.getElementById("inp-rot"),
    rotValue: document.getElementById("rot-value"),
    filmAnglesBadge: document.getElementById("film-angles-badge"),
    formatAngleSelects: Array.from(document.querySelectorAll("[data-format-angle]")),
    reframeBadge: document.getElementById("reframe-badge"),
    inpReframeEnabled: document.getElementById("inp-reframe-enabled"),
    reframeControls: document.getElementById("reframe-controls"),
    inpReframeExportInner: document.getElementById("inp-reframe-export-inner"),
    inpReframeBorderPreset: document.getElementById("inp-reframe-border-preset"),
    inpReframeColor: document.getElementById("inp-reframe-color"),
    inpReframeInset: document.getElementById("inp-reframe-inset"),
    reframeInsetValue: document.getElementById("reframe-inset-value"),
    inpW: document.getElementById("inp-w"),
    inpH: document.getElementById("inp-h"),
    inpTrim: document.getElementById("inp-trim"),
    inpPassMode: document.getElementById("inp-pass-mode"),
    inpPrefix: document.getElementById("inp-prefix"),
    inpApplyIcc: document.getElementById("inp-apply-icc"),
    inpAutoLevels: document.getElementById("inp-auto-levels"),
    inpNeutralizeBorder: document.getElementById("inp-neutralize-border"),
    inpCurvePreset: document.getElementById("inp-curve-preset"),
    toneCurveSvg: document.getElementById("tone-curve-svg"),
    inpGamma: document.getElementById("inp-gamma"),
    gammaValue: document.getElementById("gamma-value"),
    inpBlackPoint: document.getElementById("inp-black-point"),
    blackPointValue: document.getElementById("black-point-value"),
    inpWhitePoint: document.getElementById("inp-white-point"),
    whitePointValue: document.getElementById("white-point-value"),
    inpSaturation: document.getElementById("inp-saturation"),
    saturationValue: document.getElementById("saturation-value"),
    lutBadge: document.getElementById("lut-badge"),
    btnPickLut: document.getElementById("btn-pick-lut"),
    btnClearLut: document.getElementById("btn-clear-lut"),
    lutStrengthWrap: document.getElementById("lut-strength-wrap"),
    inpLutStrength: document.getElementById("inp-lut-strength"),
    lutStrengthValue: document.getElementById("lut-strength-value"),
    btnResetColor: document.getElementById("btn-reset-color"),
    inpAutoScan: document.getElementById("inp-auto-scan"),
    inpAutoDelay: document.getElementById("inp-auto-delay"),
    gallerySummary: document.getElementById("gallery-summary"),
    savedGallery: document.getElementById("saved-gallery"),
    lightboxDialog: document.getElementById("lightbox-dialog"),
    lightboxTitle: document.getElementById("lightbox-title"),
    lightboxSubtitle: document.getElementById("lightbox-subtitle"),
    lightboxPreviewStage: document.getElementById("lightbox-preview-stage"),
    lightboxImg: document.getElementById("lightbox-img"),
    btnLbGuides: document.getElementById("btn-lb-guides"),
    btnLbRotCcw: document.getElementById("btn-lb-rot-ccw"),
    btnLbRotCw: document.getElementById("btn-lb-rot-cw"),
    btnLbRot180: document.getElementById("btn-lb-rot-180"),
    btnLbPrev: document.getElementById("btn-lb-prev"),
    btnLbNext: document.getElementById("btn-lb-next"),
    btnLbClose: document.getElementById("btn-lb-close"),
  };

  function updateCancelButton() {
    if (state.activeOp !== null) {
      el.btnCancel.hidden = false;
      el.btnCancel.classList.add("cancel-active-op");
      el.btnCancel.textContent = state.cancelling ? "Cancelling…" : "Cancel";
      el.btnCancel.disabled = state.cancelling;
    } else if (state.autoScanInterval !== null) {
      el.btnCancel.hidden = false;
      el.btnCancel.classList.remove("cancel-active-op");
      el.btnCancel.textContent = "Cancel Auto";
      el.btnCancel.disabled = false;
    } else {
      el.btnCancel.hidden = true;
      el.btnCancel.classList.remove("cancel-active-op");
      el.btnCancel.textContent = "Cancel";
      el.btnCancel.disabled = false;
    }
  }

  function setBusyControls(busy) {
    el.btnPrescan.disabled = busy || !state.caps;
    el.btnOpenFile.disabled = busy;
    el.scannerSelect.disabled = busy;
    if (el.btnRefreshScanners) {
      el.btnRefreshScanners.disabled = busy;
    }
    if (el.btnAddNetworkScanner) {
      el.btnAddNetworkScanner.disabled = busy;
    }
    if (el.btnFlipRawBed) {
      el.btnFlipRawBed.disabled = busy || !state.caps;
    }
    if (busy) {
      el.btnScanSave.disabled = true;
    } else {
      el.btnScanSave.disabled = !state.frames.some((x) => x.enabled);
    }
    updateCancelButton();
  }

  function isCancelledError(err) {
    return String(err || "").includes("CANCELLED");
  }

  function clearAutoScanTimer() {
    if (state.autoScanInterval !== null) {
      clearInterval(state.autoScanInterval);
      state.autoScanInterval = null;
    }
    state.autoScanRemainingSec = 0;
    state.autoScanDeadlineMs = 0;
    el.btnScanSave.textContent = "Fine Scan & Save";
    el.btnScanSave.classList.remove("countdown-active");
    updateCancelButton();
  }

  function isUserEditingControl() {
    const active = document.activeElement;
    if (!active) return false;
    if (active === el.inpAutoScan) return false;
    const tag = active.tagName;
    return tag === "INPUT" || tag === "SELECT" || tag === "TEXTAREA" || Boolean(active.isContentEditable);
  }

  function canArmAutoScan() {
    return (
      state.autoScanEnabled &&
      !state.autoScanDismissed &&
      !state.prescanScanned &&
      !state.isScanning &&
      !state.isConnecting &&
      !state.isRefitting &&
      !state.previewsLoading &&
      !state.drag &&
      state.curveDragIdx === null &&
      !el.lightboxDialog.open &&
      Boolean(state.prescan) &&
      state.frames.some((x) => x.enabled)
    );
  }

  function updateAutoScanCountdownUI() {
    el.btnScanSave.textContent = `Fine Scan & Save (${state.autoScanRemainingSec}s)`;
    el.btnScanSave.classList.add("countdown-active");
    updateCancelButton();
    setStatus(`Auto fine scan in ${state.autoScanRemainingSec}s (interact to reset)…`);
  }

  function resetAutoScanTimer() {
    clearAutoScanTimer();
    if (!canArmAutoScan()) return;
    const delaySec = Math.max(3, Math.min(120, Math.round(Number(state.autoScanDelaySec) || 10)));
    state.autoScanDeadlineMs = Date.now() + delaySec * 1000;
    state.autoScanRemainingSec = delaySec;
    updateAutoScanCountdownUI();
    state.autoScanInterval = setInterval(() => {
      if (!canArmAutoScan()) {
        clearAutoScanTimer();
        return;
      }
      if (isUserEditingControl()) {
        state.autoScanDeadlineMs = Date.now() + delaySec * 1000;
        if (state.autoScanRemainingSec !== delaySec) {
          state.autoScanRemainingSec = delaySec;
          updateAutoScanCountdownUI();
        }
        return;
      }
      const rem = Math.ceil((state.autoScanDeadlineMs - Date.now()) / 1000);
      if (rem <= 0) {
        clearAutoScanTimer();
        runFineScanAndSave();
      } else if (rem !== state.autoScanRemainingSec) {
        state.autoScanRemainingSec = rem;
        updateAutoScanCountdownUI();
      }
    }, 250);
  }

  function notifyUserActivity() {
    if (canArmAutoScan()) {
      resetAutoScanTimer();
    } else if (!state.frames.some((x) => x.enabled)) {
      clearAutoScanTimer();
    }
  }

  function formatSigned(val) {
    const n = Math.round(Number(val) || 0);
    return n > 0 ? `+${n}` : `${n}`;
  }

  const CURVE_W = 240;
  const CURVE_H = 156;
  const CURVE_PAD = 10;
  const CURVE_PLOT_W = CURVE_W - CURVE_PAD * 2;
  const CURVE_PLOT_H = CURVE_H - CURVE_PAD * 2;
  const CURVE_MAX_POINTS = 9;
  const CURVE_MIN_DX = 0.03;

  function evalPchipCurve(rawPts, x) {
    const pts = [...rawPts]
      .filter((p) => Number.isFinite(p[0]) && Number.isFinite(p[1]))
      .map(([px, py]) => [Math.max(0, Math.min(1, px)), Math.max(0, Math.min(1, py))])
      .sort((a, b) => a[0] - b[0]);
    if (pts.length < 2) return Math.max(0, Math.min(1, x));
    const n = pts.length;
    const xc = Math.max(0, Math.min(1, x));
    if (xc <= pts[0][0]) return pts[0][1];
    if (xc >= pts[n - 1][0]) return pts[n - 1][1];
    if (n === 2) {
      const t = (xc - pts[0][0]) / Math.max(1e-6, pts[1][0] - pts[0][0]);
      return Math.max(0, Math.min(1, pts[0][1] + (pts[1][1] - pts[0][1]) * t));
    }

    const h = [];
    const d = [];
    for (let i = 0; i < n - 1; i++) {
      const dx = Math.max(1e-6, pts[i + 1][0] - pts[i][0]);
      h.push(dx);
      d.push((pts[i + 1][1] - pts[i][1]) / dx);
    }

    const m = new Array(n).fill(0);
    for (let i = 1; i < n - 1; i++) {
      if (d[i - 1] === 0 || d[i] === 0 || Math.sign(d[i - 1]) !== Math.sign(d[i])) {
        m[i] = 0;
      } else {
        const w1 = 2 * h[i] + h[i - 1];
        const w2 = h[i] + 2 * h[i - 1];
        m[i] = (w1 + w2) / (w1 / d[i - 1] + w2 / d[i]);
      }
    }

    const endSlope = (h0, h1, d0, d1) => {
      const s = ((2 * h0 + h1) * d0 - h0 * d1) / Math.max(1e-6, h0 + h1);
      if (Math.sign(s) !== Math.sign(d0)) return 0;
      if (Math.sign(d0) !== Math.sign(d1) && Math.abs(s) > Math.abs(3 * d0)) return 3 * d0;
      return s;
    };
    m[0] = endSlope(h[0], h[1], d[0], d[1]);
    m[n - 1] = endSlope(h[n - 2], h[n - 3], d[n - 2], d[n - 3]);

    let seg = 0;
    for (let i = 0; i < n - 1; i++) {
      if (xc <= pts[i + 1][0]) {
        seg = i;
        break;
      }
    }
    const dx = h[seg];
    const t = Math.max(0, Math.min(1, (xc - pts[seg][0]) / dx));
    const t2 = t * t;
    const t3 = t2 * t;
    const h00 = 2 * t3 - 3 * t2 + 1;
    const h10 = t3 - 2 * t2 + t;
    const h01 = -2 * t3 + 3 * t2;
    const h11 = t3 - t2;
    const y = h00 * pts[seg][1] + h10 * dx * m[seg] + h01 * pts[seg + 1][1] + h11 * dx * m[seg + 1];
    return Math.max(0, Math.min(1, y));
  }

  function evalCombinedTone(x) {
    const mbp = state.adjustments.black_point / 255;
    const mwp = state.adjustments.white_point / 255;
    const span = Math.max(0.05, mwp - mbp);
    let v = Math.max(0, Math.min(1, (x - mbp) / span));
    const g = Math.max(0.4, Math.min(2.5, Number(state.adjustments.gamma) || 1.0));
    if (Math.abs(g - 1.0) > 1e-4) {
      v = Math.max(0, Math.min(1, Math.pow(v, 1.0 / g)));
    }
    return evalPchipCurve(state.adjustments.curve_points, v);
  }

  function curveToSvg(nx, ny) {
    return [
      CURVE_PAD + nx * CURVE_PLOT_W,
      CURVE_PAD + (1 - ny) * CURVE_PLOT_H,
    ];
  }

  function svgToCurve(clientX, clientY) {
    const rect = el.toneCurveSvg.getBoundingClientRect();
    const sx = ((clientX - rect.left) / rect.width) * CURVE_W;
    const sy = ((clientY - rect.top) / rect.height) * CURVE_H;
    const nx = Math.max(0, Math.min(1, (sx - CURVE_PAD) / CURVE_PLOT_W));
    const ny = Math.max(0, Math.min(1, 1 - (sy - CURVE_PAD) / CURVE_PLOT_H));
    return [nx, ny];
  }

  function renderToneCurve() {
    const svg = el.toneCurveSvg;
    if (!svg) return;
    svg.innerHTML = "";

    // 4x4 grid lines
    for (let i = 0; i <= 4; i++) {
      const t = i / 4;
      const [gx] = curveToSvg(t, 0);
      const [, gy] = curveToSvg(0, t);
      svg.appendChild(svgEl("line", {
        class: "curve-grid",
        x1: gx.toFixed(1),
        y1: CURVE_PAD,
        x2: gx.toFixed(1),
        y2: CURVE_H - CURVE_PAD,
      }));
      svg.appendChild(svgEl("line", {
        class: "curve-grid",
        x1: CURVE_PAD,
        y1: gy.toFixed(1),
        x2: CURVE_W - CURVE_PAD,
        y2: gy.toFixed(1),
      }));
    }

    // Diagonal identity reference line
    const [d0x, d0y] = curveToSvg(0, 0);
    const [d1x, d1y] = curveToSvg(1, 1);
    svg.appendChild(svgEl("line", {
      class: "curve-diag",
      x1: d0x.toFixed(1),
      y1: d0y.toFixed(1),
      x2: d1x.toFixed(1),
      y2: d1y.toFixed(1),
    }));

    // Combined transfer curve path
    const samples = 64;
    let dPath = "";
    for (let i = 0; i <= samples; i++) {
      const x = i / samples;
      const y = evalCombinedTone(x);
      const [px, py] = curveToSvg(x, y);
      dPath += `${i === 0 ? "M" : "L"}${px.toFixed(2)},${py.toFixed(2)} `;
    }
    const [endX, baseY] = curveToSvg(1, 0);
    const [startX] = curveToSvg(0, 0);
    svg.appendChild(svgEl("path", {
      class: "curve-area",
      d: `${dPath}L${endX.toFixed(2)},${baseY.toFixed(2)} L${startX.toFixed(2)},${baseY.toFixed(2)} Z`,
    }));
    svg.appendChild(svgEl("path", {
      class: "curve-path",
      d: dPath.trim(),
    }));

    // Interactive control point handles
    state.adjustments.curve_points.forEach(([nx, ny], idx) => {
      const [px, py] = curveToSvg(nx, ny);
      const dot = svgEl("circle", {
        class: `curve-point${state.curveDragIdx === idx ? " active" : ""}`,
        cx: px.toFixed(2),
        cy: py.toFixed(2),
        r: state.curveDragIdx === idx ? "5.2" : "4.2",
        "data-idx": String(idx),
      });
      dot.addEventListener("pointerdown", (e) => {
        e.stopPropagation();
        e.preventDefault();
        state.curveDragIdx = idx;
        svg.setPointerCapture(e.pointerId);
        renderToneCurve();
      });
      dot.addEventListener("dblclick", (e) => {
        e.stopPropagation();
        removeCurvePoint(idx);
      });
      dot.addEventListener("contextmenu", (e) => {
        e.preventDefault();
        e.stopPropagation();
        removeCurvePoint(idx);
      });
      svg.appendChild(dot);
    });
  }

  function setRawBedOpen(open) {
    state.rawBedOpen = Boolean(open);
    el.workspace.classList.toggle("raw-bed-open", state.rawBedOpen);
    el.bedPane.classList.toggle("collapsed", !state.rawBedOpen);
    const expanded = String(state.rawBedOpen);
    el.btnToggleRawBed.setAttribute("aria-expanded", expanded);
    el.btnExpandBedRail.setAttribute("aria-expanded", expanded);
    el.btnToggleRawBed.textContent = state.rawBedOpen ? "Hide Raw Bed" : "Show Raw Bed";
  }

  function normCardinalDeg(deg) {
    const raw = Number(deg) || 0;
    const steps = (Math.floor(((((raw % 360) + 360) % 360) + 45) / 90)) % 4;
    if (steps === 1) return 90;
    if (steps === 2) return 180;
    if (steps === 3) return -90;
    return 0;
  }

  function formatCardinalLabel(deg) {
    const d = normCardinalDeg(deg);
    if (d === 90) return "+90° CW";
    if (d === -90) return "-90° CCW";
    if (d === 180) return "180°";
    return "0°";
  }

  function syncFilmAnglesUI() {
    let customCount = 0;
    for (const sel of el.formatAngleSelects) {
      const fmt = sel.dataset.formatAngle;
      const deg = normCardinalDeg(state.formatDefaultAngles[fmt] || 0);
      sel.value = String(deg);
      if (deg !== 0) customCount += 1;
    }
    if (el.filmAnglesBadge) {
      el.filmAnglesBadge.textContent = customCount === 0 ? "All 0°" : `${customCount} custom`;
    }
  }

  const REFRAME_BORDER_PRESETS = {
    classic_white: [248, 247, 244],
    pure_white: [255, 255, 255],
    matte_black: [18, 18, 20],
  };

  function rgbToHex(rgb) {
    const c = (v) => Math.max(0, Math.min(255, Math.round(Number(v) || 0))).toString(16).padStart(2, "0");
    return `#${c(rgb[0])}${c(rgb[1])}${c(rgb[2])}`;
  }

  function hexToRgb(hex) {
    const h = String(hex || "").replace(/^#/, "");
    if (h.length !== 6) return [248, 247, 244];
    return [
      parseInt(h.slice(0, 2), 16) || 0,
      parseInt(h.slice(2, 4), 16) || 0,
      parseInt(h.slice(4, 6), 16) || 0,
    ];
  }

  function detectReframePreset(rgb) {
    const key = rgbToHex(rgb).toLowerCase();
    for (const [name, val] of Object.entries(REFRAME_BORDER_PRESETS)) {
      if (rgbToHex(val).toLowerCase() === key) return name;
    }
    return "custom";
  }

  function syncReframeUI() {
    const rf = state.reframe;
    el.inpReframeEnabled.checked = Boolean(rf.enabled);
    el.inpReframeExportInner.checked = Boolean(rf.export_inner);
    el.inpReframeExportInner.disabled = !rf.enabled;
    el.inpReframeBorderPreset.disabled = !rf.enabled;
    el.inpReframeColor.disabled = !rf.enabled;
    el.inpReframeInset.disabled = !rf.enabled;
    el.reframeControls.classList.toggle("is-disabled", !rf.enabled);
    el.inpReframeColor.value = rgbToHex(rf.border_rgb);
    el.inpReframeBorderPreset.value = detectReframePreset(rf.border_rgb);
    const inset = Number(rf.inner_inset_mm) || 0;
    el.inpReframeInset.value = inset.toFixed(1);
    el.reframeInsetValue.textContent = `${inset.toFixed(1)} mm`;
    el.reframeBadge.textContent = rf.enabled ? (rf.export_inner ? "On + Inner" : "On") : "Off";
  }

  function collectSettingsPayload() {
    const angles = {};
    for (const [k, v] of Object.entries(state.formatDefaultAngles)) {
      const d = normCardinalDeg(v);
      if (d !== 0) angles[k] = d;
    }
    return {
      prescan_dpi: Number(el.prescanDpi.value) || 100,
      background_mode: el.bgMode.value || "auto",
      fine_dpi: Number(el.fineDpi.value) || 300,
      bit_depth: Number(el.bitDepth.value) || 8,
      export_format: el.exportFormat.value || "tiff",
      output_dir: state.outputDir || null,
      pass_mode: el.inpPassMode.value || "smart",
      prefix: el.inpPrefix.value.trim() || "instant",
      curve_preset: el.inpCurvePreset.value || "epson_photo",
      adjustments: {
        ...state.adjustments,
        curve_points: clonePoints(state.adjustments.curve_points),
      },
      auto_scan_enabled: Boolean(state.autoScanEnabled),
      auto_scan_delay_sec: Math.max(3, Math.min(120, Math.round(Number(state.autoScanDelaySec) || 10))),
      gallery_size: state.gallerySize || "large",
      format_default_angles: angles,
      scanner_bed_rotations: { ...state.scannerBedRotations },
      custom_escl_urls: [...state.customEsclUrls],
      reframe: {
        enabled: Boolean(state.reframe.enabled),
        inner_inset_mm: Math.max(0, Math.min(4, Number(state.reframe.inner_inset_mm) || 0)),
        border_rgb: [...state.reframe.border_rgb],
        export_inner: Boolean(state.reframe.export_inner),
      },
    };
  }

  function scheduleSaveSettings(delayMs = 250) {
    if (!state.settingsLoaded) return;
    clearTimeout(state.saveSettingsTimer);
    state.saveSettingsTimer = setTimeout(async () => {
      state.saveSettingsTimer = null;
      try {
        await invoke("save_settings", { settings: collectSettingsPayload() });
      } catch (err) {
        console.warn("save_settings failed:", err);
      }
    }, delayMs);
  }

  function applyLoadedSettings(s) {
    if (!s) return;
    const setSelectIfValid = (sel, val) => {
      if (val == null) return;
      const str = String(val);
      if (Array.from(sel.options).some((o) => o.value === str)) {
        sel.value = str;
      }
    };
    setSelectIfValid(el.prescanDpi, s.prescan_dpi);
    setSelectIfValid(el.bgMode, s.background_mode);
    setSelectIfValid(el.fineDpi, s.fine_dpi);
    setSelectIfValid(el.bitDepth, s.bit_depth);
    setSelectIfValid(el.exportFormat, s.export_format);
    setSelectIfValid(el.inpPassMode, s.pass_mode);
    if (typeof s.prefix === "string" && s.prefix.trim()) {
      el.inpPrefix.value = s.prefix;
    }
    if (s.output_dir) {
      updateOutputDirLabel(s.output_dir);
    }
    if (s.gallery_size) {
      setSelectIfValid(el.gallerySize, s.gallery_size);
      state.gallerySize = el.gallerySize.value;
    }
    if (typeof s.auto_scan_enabled === "boolean") {
      state.autoScanEnabled = s.auto_scan_enabled;
      el.inpAutoScan.checked = s.auto_scan_enabled;
    }
    if (Number.isFinite(Number(s.auto_scan_delay_sec))) {
      state.autoScanDelaySec = Math.max(3, Math.min(120, Math.round(Number(s.auto_scan_delay_sec))));
      el.inpAutoDelay.value = String(state.autoScanDelaySec);
    }
    if (s.adjustments) {
      state.adjustments = {
        apply_scanner_icc: s.adjustments.apply_scanner_icc !== false,
        auto_levels: Boolean(s.adjustments.auto_levels),
        neutralize_white_border: Boolean(s.adjustments.neutralize_white_border),
        black_point: Number.isFinite(Number(s.adjustments.black_point)) ? Number(s.adjustments.black_point) : 0,
        white_point: Number.isFinite(Number(s.adjustments.white_point)) ? Number(s.adjustments.white_point) : 255,
        gamma: Number.isFinite(Number(s.adjustments.gamma)) ? Number(s.adjustments.gamma) : 1.22,
        curve_points: Array.isArray(s.adjustments.curve_points) && s.adjustments.curve_points.length >= 2
          ? clonePoints(s.adjustments.curve_points)
          : [[0, 0], [1, 1]],
        saturation: Number.isFinite(Number(s.adjustments.saturation)) ? Number(s.adjustments.saturation) : 0,
        lut_path: typeof s.adjustments.lut_path === "string" && s.adjustments.lut_path.trim()
          ? s.adjustments.lut_path.trim()
          : null,
        lut_strength: Number.isFinite(Number(s.adjustments.lut_strength))
          ? Math.max(0, Math.min(1, Number(s.adjustments.lut_strength)))
          : 1.0,
      };
      state.lutInfo = null;
      state.lutMissing = false;
      if (state.adjustments.lut_path) {
        const savedLutPath = state.adjustments.lut_path;
        invoke("inspect_lut_file", { path: savedLutPath })
          .then((info) => {
            if (state.adjustments.lut_path === savedLutPath) {
              state.lutInfo = info;
              state.lutMissing = false;
              syncLutControls();
            }
          })
          .catch(() => {
            if (state.adjustments.lut_path === savedLutPath) {
              state.lutInfo = null;
              state.lutMissing = true;
              syncLutControls();
            }
          });
      }
    }
    if (s.curve_preset) {
      setSelectIfValid(el.inpCurvePreset, s.curve_preset);
    }
    state.formatDefaultAngles = {};
    if (s.format_default_angles && typeof s.format_default_angles === "object") {
      for (const [k, v] of Object.entries(s.format_default_angles)) {
        const d = normCardinalDeg(v);
        if (d !== 0) state.formatDefaultAngles[k] = d;
      }
    }
    state.scannerBedRotations = {};
    if (s.scanner_bed_rotations && typeof s.scanner_bed_rotations === "object") {
      for (const [k, v] of Object.entries(s.scanner_bed_rotations)) {
        state.scannerBedRotations[k] = Math.abs(Number(v) || 0) >= 90 ? 180 : 0;
      }
    }
    state.customEsclUrls = Array.isArray(s.custom_escl_urls)
      ? s.custom_escl_urls.filter((u) => typeof u === "string" && u.trim())
      : [];
    if (s.reframe && typeof s.reframe === "object") {
      state.reframe = {
        enabled: Boolean(s.reframe.enabled),
        inner_inset_mm: Number.isFinite(Number(s.reframe.inner_inset_mm))
          ? Math.max(0, Math.min(4, Number(s.reframe.inner_inset_mm)))
          : 0.6,
        border_rgb: Array.isArray(s.reframe.border_rgb) && s.reframe.border_rgb.length === 3
          ? s.reframe.border_rgb.map((v) => Math.max(0, Math.min(255, Math.round(Number(v) || 0))))
          : [248, 247, 244],
        export_inner: s.reframe.export_inner !== false,
      };
    }
    syncColorControls();
    syncFilmAnglesUI();
    syncReframeUI();
  }

  function removeCurvePoint(idx) {
    const pts = state.adjustments.curve_points;
    if (pts.length <= 2 || idx <= 0 || idx >= pts.length - 1) return;
    pts.splice(idx, 1);
    el.inpCurvePreset.value = "custom";
    renderToneCurve();
    scheduleAllPreviews(0, true);
    scheduleSaveSettings(250);
    notifyUserActivity();
  }

  function syncLutControls() {
    if (!el.lutBadge) return;
    const path = state.adjustments.lut_path;
    const hasLut = Boolean(path);
    const pct = Math.round(Math.max(0, Math.min(1, Number(state.adjustments.lut_strength ?? 1.0))) * 100);
    el.inpLutStrength.value = String(pct);
    el.lutStrengthValue.textContent = `${pct}%`;
    el.inpLutStrength.disabled = !hasLut;
    el.lutStrengthWrap.classList.toggle("is-disabled", !hasLut);
    el.btnClearLut.hidden = !hasLut;

    el.lutBadge.classList.remove("is-loaded", "is-missing");
    if (!hasLut) {
      el.lutBadge.textContent = "None";
      el.lutBadge.title = "No color LUT loaded";
    } else if (state.lutMissing) {
      const base = path.split(/[/\\]/).pop() || path;
      el.lutBadge.textContent = `Missing: ${base}`;
      el.lutBadge.title = `LUT file not found: ${path}`;
      el.lutBadge.classList.add("is-missing");
    } else if (state.lutInfo) {
      const label = state.lutInfo.title || state.lutInfo.name;
      const dim = state.lutInfo.kind === "3D" ? `${state.lutInfo.size}³` : `${state.lutInfo.size} 1D`;
      el.lutBadge.textContent = `${label} · ${dim}`;
      el.lutBadge.title = `${state.lutInfo.path} (${state.lutInfo.kind}, ${dim})`;
      el.lutBadge.classList.add("is-loaded");
    } else {
      const base = path.split(/[/\\]/).pop() || path;
      el.lutBadge.textContent = base;
      el.lutBadge.title = path;
      el.lutBadge.classList.add("is-loaded");
    }
  }

  function syncColorControls() {
    el.inpApplyIcc.checked = Boolean(state.adjustments.apply_scanner_icc);
    el.inpAutoLevels.checked = Boolean(state.adjustments.auto_levels);
    el.inpNeutralizeBorder.checked = Boolean(state.adjustments.neutralize_white_border);
    el.inpNeutralizeBorder.disabled = !state.adjustments.auto_levels;
    el.inpGamma.value = Number(state.adjustments.gamma).toFixed(2);
    el.gammaValue.textContent = Number(state.adjustments.gamma).toFixed(2);
    el.inpBlackPoint.value = String(state.adjustments.black_point);
    el.blackPointValue.textContent = String(Math.round(Number(state.adjustments.black_point) || 0));
    el.inpWhitePoint.value = String(state.adjustments.white_point);
    el.whitePointValue.textContent = String(Math.round(Number(state.adjustments.white_point) || 255));
    el.inpSaturation.value = String(state.adjustments.saturation);
    el.saturationValue.textContent = formatSigned(state.adjustments.saturation);
    syncLutControls();
    renderToneCurve();
  }

  function setStatus(msg) {
    el.status.textContent = msg;
  }

  function normAngle(deg) {
    let a = deg;
    while (a <= -180) a += 360;
    while (a > 180) a -= 360;
    return Math.round(a * 10) / 10;
  }

  function selectedFrame() {
    return state.frames.find((f) => f.id === state.selectedId) || null;
  }

  function localToBed(frame, lx, ly) {
    const rad = (frame.rotation_deg * Math.PI) / 180;
    const s = Math.sin(rad);
    const c = Math.cos(rad);
    return [
      frame.center_x_mm + lx * c - ly * s,
      frame.center_y_mm + lx * s + ly * c,
    ];
  }

  function frameCorners(frame) {
    const hw = frame.width_mm / 2;
    const hh = frame.height_mm / 2;
    return [
      localToBed(frame, -hw, -hh),
      localToBed(frame, hw, -hh),
      localToBed(frame, hw, hh),
      localToBed(frame, -hw, hh),
    ];
  }

  function frameInnerLocalBounds(frame) {
    const spec = FORMAT_DIMS[frame.format];
    if (!spec || spec.top == null) return null;
    const hw = frame.width_mm / 2;
    const hh = frame.height_mm / 2;
    const sx = frame.width_mm / spec.w;
    const sy = frame.height_mm / spec.h;
    const inset = state.reframe.enabled ? (Number(state.reframe.inner_inset_mm) || 0) : 0;
    const x0 = -hw + spec.side * sx + inset;
    const x1 = hw - spec.side * sx - inset;
    const y0 = -hh + spec.top * sy + inset;
    const y1 = hh - spec.bottom * sy - inset;
    if (x1 - x0 < 4 || y1 - y0 < 4) return null;
    return { x0, y0, x1, y1, hasRound: Boolean(spec.hasRound) };
  }

  function computeUprightGuideGeometry(frame) {
    if (!frame) return null;
    const spec = FORMAT_DIMS[frame.format];
    if (!spec || spec.top == null) return null;

    let unrotW;
    let unrotH;
    let ix0;
    let iy0;
    let ix1;
    let iy1;
    if (state.reframe.enabled) {
      unrotW = spec.w;
      unrotH = spec.h;
      ix0 = spec.side;
      iy0 = spec.top;
      ix1 = spec.w - spec.side;
      iy1 = spec.h - spec.bottom;
    } else {
      const trim = Number(frame.trim_mm) || 0;
      unrotW = Math.max(5.0, frame.width_mm - 2.0 * trim);
      unrotH = Math.max(5.0, frame.height_mm - 2.0 * trim);
      const sx = frame.width_mm / spec.w;
      const sy = frame.height_mm / spec.h;
      ix0 = spec.side * sx - trim;
      iy0 = spec.top * sy - trim;
      ix1 = frame.width_mm - spec.side * sx - trim;
      iy1 = frame.height_mm - spec.bottom * sy - trim;
    }
    if (ix1 - ix0 < 4 || iy1 - iy0 < 4) return null;

    const outDeg = normCardinalDeg(frame.output_rotation_deg || 0);
    let viewW = unrotW;
    let viewH = unrotH;
    let x0 = ix0;
    let y0 = iy0;
    let x1 = ix1;
    let y1 = iy1;
    if (outDeg === 90) {
      viewW = unrotH;
      viewH = unrotW;
      x0 = unrotH - iy1;
      y0 = ix0;
      x1 = unrotH - iy0;
      y1 = ix1;
    } else if (outDeg === -90) {
      viewW = unrotH;
      viewH = unrotW;
      x0 = iy0;
      y0 = unrotW - ix1;
      x1 = iy1;
      y1 = unrotW - ix0;
    } else if (outDeg === 180) {
      x0 = unrotW - ix1;
      y0 = unrotH - iy1;
      x1 = unrotW - ix0;
      y1 = unrotH - iy0;
    }

    return {
      viewW,
      viewH,
      x0,
      y0,
      x1,
      y1,
      hasRound: Boolean(spec.hasRound),
    };
  }

  function buildInnerGuideSvg(frame) {
    if (!state.showInnerGuides || !frame) return null;
    const g = computeUprightGuideGeometry(frame);
    if (!g) return null;

    const w = g.x1 - g.x0;
    const h = g.y1 - g.y0;
    const cx = (g.x0 + g.x1) * 0.5;
    const cy = (g.y0 + g.y1) * 0.5;
    const svg = svgEl("svg", {
      class: "inner-guide-svg",
      viewBox: `0 0 ${g.viewW.toFixed(3)} ${g.viewH.toFixed(3)}`,
      preserveAspectRatio: "none",
      "aria-hidden": "true",
    });

    const rectAttrs = {
      x: g.x0.toFixed(3),
      y: g.y0.toFixed(3),
      width: w.toFixed(3),
      height: h.toFixed(3),
    };
    svg.appendChild(svgEl("rect", { ...rectAttrs, class: "guide-halo" }));
    svg.appendChild(svgEl("rect", { ...rectAttrs, class: "guide-inner-rect" }));

    if (g.hasRound) {
      const ellAttrs = {
        cx: cx.toFixed(3),
        cy: cy.toFixed(3),
        rx: (w * 0.5).toFixed(3),
        ry: (h * 0.5).toFixed(3),
      };
      svg.appendChild(svgEl("ellipse", { ...ellAttrs, class: "guide-halo" }));
      svg.appendChild(svgEl("ellipse", { ...ellAttrs, class: "guide-inner-circle" }));
    }

    const tick = Math.min(4.2, Math.min(w, h) * 0.08);
    const x0 = g.x0.toFixed(3);
    const y0 = g.y0.toFixed(3);
    const x1 = g.x1.toFixed(3);
    const y1 = g.y1.toFixed(3);
    const cornerPath = [
      `M${x0},${(g.y0 + tick).toFixed(3)} L${x0},${y0} L${(g.x0 + tick).toFixed(3)},${y0}`,
      `M${(g.x1 - tick).toFixed(3)},${y0} L${x1},${y0} L${x1},${(g.y0 + tick).toFixed(3)}`,
      `M${x1},${(g.y1 - tick).toFixed(3)} L${x1},${y1} L${(g.x1 - tick).toFixed(3)},${y1}`,
      `M${(g.x0 + tick).toFixed(3)},${y1} L${x0},${y1} L${x0},${(g.y1 - tick).toFixed(3)}`,
    ].join(" ");
    svg.appendChild(svgEl("path", { d: cornerPath, class: "guide-corner" }));

    const cross = 2.0;
    const crossPath = `M${(cx - cross).toFixed(3)},${cy.toFixed(3)} L${(cx + cross).toFixed(3)},${cy.toFixed(3)} M${cx.toFixed(3)},${(cy - cross).toFixed(3)} L${cx.toFixed(3)},${(cy + cross).toFixed(3)}`;
    svg.appendChild(svgEl("path", { d: crossPath, class: "guide-halo" }));
    svg.appendChild(svgEl("path", { d: crossPath, class: "guide-crosshair" }));

    return svg;
  }

  function syncGuideToggleButtons() {
    for (const btn of [el.btnToggleInnerGuides, el.btnBedGuides, el.btnLbGuides]) {
      if (!btn) continue;
      btn.classList.toggle("is-active", state.showInnerGuides);
      btn.setAttribute("aria-pressed", String(state.showInnerGuides));
    }
  }

  function setShowInnerGuides(show) {
    state.showInnerGuides = Boolean(show);
    syncGuideToggleButtons();
    renderOverlay();
    renderGallery();
    if (el.lightboxDialog.open) {
      renderLightbox();
    }
  }

  function svgEl(tag, attrs = {}) {
    const node = document.createElementNS("http://www.w3.org/2000/svg", tag);
    for (const [k, v] of Object.entries(attrs)) {
      node.setAttribute(k, String(v));
    }
    return node;
  }

  function renderOverlay() {
    const svg = el.overlaySvg;
    svg.innerHTML = "";
    if (!state.prescan) return;

    const bw = state.prescan.bed_width_mm;
    const bh = state.prescan.bed_height_mm;
    svg.setAttribute("viewBox", `0 0 ${bw} ${bh}`);

    for (const frame of state.frames) {
      const isSel = frame.id === state.selectedId;
      const g = svgEl("g", {
        class: `frame-group${isSel ? " selected" : ""}${frame.enabled ? "" : " disabled"}`,
        "data-frame-id": frame.id,
      });

      const corners = frameCorners(frame);
      const ptsStr = corners.map(([x, y]) => `${x.toFixed(2)},${y.toFixed(2)}`).join(" ");
      const poly = svgEl("polygon", { class: "frame-poly", points: ptsStr });
      poly.addEventListener("pointerdown", (e) => startDrag(e, frame.id, "move"));
      g.appendChild(poly);

      // Thick bottom-chin indicator line along BL -> BR edge.
      const chin = svgEl("line", {
        class: "chin-line",
        x1: corners[3][0].toFixed(2),
        y1: corners[3][1].toFixed(2),
        x2: corners[2][0].toFixed(2),
        y2: corners[2][1].toFixed(2),
      });
      g.appendChild(chin);

      // Inner photo window reference lines (rectangle + round-frame circle for Polaroid 600).
      if (state.showInnerGuides) {
        const inner = frameInnerLocalBounds(frame);
        if (inner) {
          const ic = [
            localToBed(frame, inner.x0, inner.y0),
            localToBed(frame, inner.x1, inner.y0),
            localToBed(frame, inner.x1, inner.y1),
            localToBed(frame, inner.x0, inner.y1),
          ];
          const iPts = ic.map(([x, y]) => `${x.toFixed(2)},${y.toFixed(2)}`).join(" ");
          g.appendChild(svgEl("polygon", { class: "bed-inner-poly", points: iPts }));

          const icx = (inner.x0 + inner.x1) * 0.5;
          const icy = (inner.y0 + inner.y1) * 0.5;
          if (inner.hasRound) {
            const [bcx, bcy] = localToBed(frame, icx, icy);
            g.appendChild(svgEl("ellipse", {
              class: "bed-inner-circle",
              cx: "0",
              cy: "0",
              rx: ((inner.x1 - inner.x0) * 0.5).toFixed(2),
              ry: ((inner.y1 - inner.y0) * 0.5).toFixed(2),
              transform: `translate(${bcx.toFixed(2)} ${bcy.toFixed(2)}) rotate(${frame.rotation_deg.toFixed(2)})`,
            }));
          }
          const cL = localToBed(frame, icx - 2.0, icy);
          const cR = localToBed(frame, icx + 2.0, icy);
          const cT = localToBed(frame, icx, icy - 2.0);
          const cB = localToBed(frame, icx, icy + 2.0);
          g.appendChild(svgEl("path", {
            class: "bed-inner-cross",
            d: `M${cL[0].toFixed(2)},${cL[1].toFixed(2)} L${cR[0].toFixed(2)},${cR[1].toFixed(2)} M${cT[0].toFixed(2)},${cT[1].toFixed(2)} L${cB[0].toFixed(2)},${cB[1].toFixed(2)}`,
          }));
        }
      }

      // Upright arrow near center pointing toward frame local -Y (top).
      const aBase = localToBed(frame, 0, 5);
      const aTip = localToBed(frame, 0, -9);
      const aLeft = localToBed(frame, -3.5, -4);
      const aRight = localToBed(frame, 3.5, -4);
      g.appendChild(svgEl("path", {
        class: "up-arrow",
        d: `M${aBase[0].toFixed(2)},${aBase[1].toFixed(2)} L${aTip[0].toFixed(2)},${aTip[1].toFixed(2)} M${aLeft[0].toFixed(2)},${aLeft[1].toFixed(2)} L${aTip[0].toFixed(2)},${aTip[1].toFixed(2)} L${aRight[0].toFixed(2)},${aRight[1].toFixed(2)}`,
      }));

      // Top-edge badge.
      const topMid = localToBed(frame, 0, -frame.height_mm / 2 - 4);
      const labelText = FORMAT_DIMS[frame.format]?.short || "Custom";
      const badgeW = Math.max(24, labelText.length * 2.15 + 6);
      g.appendChild(svgEl("rect", {
        class: "frame-label-bg",
        x: (topMid[0] - badgeW / 2).toFixed(2),
        y: (topMid[1] - 3.2).toFixed(2),
        width: badgeW.toFixed(2),
        height: "5.4",
      }));
      const txt = svgEl("text", {
        class: "frame-label-text",
        x: topMid[0].toFixed(2),
        y: (topMid[1] + 0.5).toFixed(2),
        "text-anchor": "middle",
      });
      txt.textContent = labelText;
      g.appendChild(txt);

      if (isSel) {
        const stemStart = localToBed(frame, 0, -frame.height_mm / 2);
        const handlePos = localToBed(frame, 0, -frame.height_mm / 2 - 11);
        g.appendChild(svgEl("line", {
          class: "rot-stem",
          x1: stemStart[0].toFixed(2),
          y1: stemStart[1].toFixed(2),
          x2: handlePos[0].toFixed(2),
          y2: handlePos[1].toFixed(2),
        }));
        const rotHandle = svgEl("circle", {
          class: "rot-handle",
          cx: handlePos[0].toFixed(2),
          cy: handlePos[1].toFixed(2),
          r: "2.8",
        });
        rotHandle.addEventListener("pointerdown", (e) => startDrag(e, frame.id, "rotate"));
        g.appendChild(rotHandle);

        corners.forEach(([cx, cy], cIdx) => {
          const ch = svgEl("circle", {
            class: "corner-handle",
            cx: cx.toFixed(2),
            cy: cy.toFixed(2),
            r: "2.1",
          });
          ch.addEventListener("pointerdown", (e) => startDrag(e, frame.id, "resize", cIdx));
          g.appendChild(ch);
        });
      }

      svg.appendChild(g);
    }
  }

  function clientToBedMm(clientX, clientY) {
    const rect = el.overlaySvg.getBoundingClientRect();
    const bw = state.prescan.bed_width_mm;
    const bh = state.prescan.bed_height_mm;
    return [
      ((clientX - rect.left) / rect.width) * bw,
      ((clientY - rect.top) / rect.height) * bh,
    ];
  }

  function startDrag(e, frameId, mode, cornerIdx = 0) {
    e.stopPropagation();
    e.preventDefault();
    clearAutoScanTimer();
    state.selectedId = frameId;
    const frame = selectedFrame();
    if (!frame) return;
    const [bx, by] = clientToBedMm(e.clientX, e.clientY);
    state.drag = {
      frameId,
      mode,
      cornerIdx,
      startX: bx,
      startY: by,
      origCx: frame.center_x_mm,
      origCy: frame.center_y_mm,
      origW: frame.width_mm,
      origH: frame.height_mm,
      origRot: frame.rotation_deg,
      startAngle: Math.atan2(by - frame.center_y_mm, bx - frame.center_x_mm),
    };
    el.overlaySvg.setPointerCapture(e.pointerId);
    renderUI();
  }

  el.overlaySvg.addEventListener("pointermove", (e) => {
    if (!state.drag || !state.prescan) return;
    const frame = state.frames.find((f) => f.id === state.drag.frameId);
    if (!frame) return;
    const [bx, by] = clientToBedMm(e.clientX, e.clientY);

    if (state.drag.mode === "move") {
      frame.center_x_mm = Math.max(0, Math.min(state.prescan.bed_width_mm, state.drag.origCx + (bx - state.drag.startX)));
      frame.center_y_mm = Math.max(0, Math.min(state.prescan.bed_height_mm, state.drag.origCy + (by - state.drag.startY)));
    } else if (state.drag.mode === "rotate") {
      const curAngle = Math.atan2(by - frame.center_y_mm, bx - frame.center_x_mm);
      const deltaDeg = ((curAngle - state.drag.startAngle) * 180) / Math.PI;
      frame.rotation_deg = normAngle(state.drag.origRot + deltaDeg);
    } else if (state.drag.mode === "resize") {
      const dx = bx - frame.center_x_mm;
      const dy = by - frame.center_y_mm;
      const rad = (frame.rotation_deg * Math.PI) / 180;
      const lx = dx * Math.cos(rad) + dy * Math.sin(rad);
      const ly = -dx * Math.sin(rad) + dy * Math.cos(rad);
      frame.width_mm = Math.max(20, Math.min(220, Math.abs(lx) * 2));
      frame.height_mm = Math.max(20, Math.min(300, Math.abs(ly) * 2));
      frame.format = "custom";
    }

    renderOverlay();
    syncInspectorFields(frame);
    schedulePreview(frame);
  });

  function endDrag() {
    if (state.drag) {
      state.drag = null;
      const f = selectedFrame();
      if (f) schedulePreview(f, 0);
      refreshScanEstimate();
      notifyUserActivity();
    }
  }
  el.overlaySvg.addEventListener("pointerup", endDrag);
  el.overlaySvg.addEventListener("pointercancel", endDrag);

  function renderFrameList() {
    el.frameList.innerHTML = "";
    el.frameCount.textContent = `${state.frames.length} frame${state.frames.length === 1 ? "" : "s"}`;
    for (const f of state.frames) {
      const chip = document.createElement("button");
      chip.type = "button";
      chip.className = `frame-chip${f.id === state.selectedId ? " active" : ""}`;
      chip.textContent = f.enabled ? f.label : `${f.label} (off)`;
      chip.addEventListener("click", () => {
        state.selectedId = f.id;
        renderUI();
        notifyUserActivity();
      });
      el.frameList.appendChild(chip);
    }
  }

  function syncInspectorFields(f) {
    el.inpEnabled.checked = f.enabled;
    el.inpLabel.value = f.label;
    el.inpFormat.value = f.format;
    if (el.outRotValue) {
      el.outRotValue.textContent = formatCardinalLabel(f.output_rotation_deg || 0);
    }
    el.inpRot.value = f.rotation_deg.toFixed(1);
    el.rotValue.textContent = `${f.rotation_deg.toFixed(1)}°`;
    el.inpW.value = f.width_mm.toFixed(1);
    el.inpH.value = f.height_mm.toFixed(1);
    el.inpTrim.value = f.trim_mm.toFixed(1);
    el.chinBadge.textContent = f.chin_confidence > 0.3 ? `chin ${Math.round(f.chin_confidence * 100)}%` : "";
  }

  function schedulePreview(frame, delayMs = 80, clearSaved = true) {
    if (!frame || !state.prescan) return;
    const prevTimer = state.framePreviewTimers.get(frame.id);
    if (prevTimer) clearTimeout(prevTimer);
    if (clearSaved) {
      state.savedByFrameId.delete(frame.id);
    }
    const fSeq = (state.framePreviewSeq.get(frame.id) || 0) + 1;
    state.framePreviewSeq.set(frame.id, fSeq);
    const timer = setTimeout(async () => {
      state.framePreviewTimers.delete(frame.id);
      if (!state.prescan) return;
      const current = state.frames.find((x) => x.id === frame.id);
      if (!current) return;
      try {
        const url = await invoke("preview_frame", {
          frame: current,
          adjustments: state.adjustments,
          reframe: state.reframe,
        });
        if (state.framePreviewSeq.get(current.id) !== fSeq) return;
        state.previewUrls.set(current.id, url);
        updateFrameCardImageInPlace(current.id);
        if (el.lightboxDialog.open && state.lightbox.mode === "frames") {
          const lbFrame = state.frames[state.lightbox.index];
          if (lbFrame && lbFrame.id === current.id) {
            renderLightbox();
          }
        }
      } catch (err) {
        console.warn("preview_frame failed:", err);
      }
    }, delayMs);
    state.framePreviewTimers.set(frame.id, timer);
  }

  function scheduleAllPreviews(delayMs = 90, clearSaved = false, armAutoScanAfter = false) {
    if (state.allPreviewTimer) clearTimeout(state.allPreviewTimer);
    if (!state.prescan || state.frames.length === 0) {
      state.previewsLoading = false;
      return;
    }
    if (clearSaved) {
      state.savedByFrameId.clear();
      renderGallery();
    }
    state.allPreviewTimer = setTimeout(async () => {
      state.allPreviewTimer = null;
      if (!state.prescan || state.frames.length === 0) {
        state.previewsLoading = false;
        return;
      }
      const seq = ++state.previewBatchSeq;
      const frameSeqSnapshot = new Map();
      const snapshot = state.frames.map((f) => {
        const nextFSeq = (state.framePreviewSeq.get(f.id) || 0) + 1;
        state.framePreviewSeq.set(f.id, nextFSeq);
        frameSeqSnapshot.set(f.id, nextFSeq);
        return { ...f };
      });
      const adj = {
        ...state.adjustments,
        curve_points: clonePoints(state.adjustments.curve_points),
      };
      const rf = {
        ...state.reframe,
        border_rgb: [...state.reframe.border_rgb],
      };
      try {
        await Promise.all(
          snapshot.map(async (f) => {
            try {
              const url = await invoke("preview_frame", { frame: f, adjustments: adj, reframe: rf });
              if (seq !== state.previewBatchSeq) return;
              if (state.framePreviewSeq.get(f.id) !== frameSeqSnapshot.get(f.id)) return;
              state.previewUrls.set(f.id, url);
              updateFrameCardImageInPlace(f.id);
              if (el.lightboxDialog.open && state.lightbox.mode === "frames") {
                const lbFrame = state.frames[state.lightbox.index];
                if (lbFrame && lbFrame.id === f.id) {
                  renderLightbox();
                }
              }
            } catch (err) {
              console.warn("preview_frame failed:", err);
            }
          })
        );
      } finally {
        if (seq === state.previewBatchSeq) {
          state.previewsLoading = false;
          if (armAutoScanAfter && canArmAutoScan()) {
            resetAutoScanTimer();
          }
        }
      }
    }, delayMs);
  }

  function syncStageGuideSvg(stageEl, frame) {
    if (!stageEl) return;
    const oldSvg = stageEl.querySelector(".inner-guide-svg");
    if (oldSvg) oldSvg.remove();
    const guideSvg = buildInnerGuideSvg(frame);
    if (guideSvg) {
      stageEl.appendChild(guideSvg);
    }
  }

  function updateFrameCardImageInPlace(frameId) {
    const card = el.frameGallery.querySelector(`.gallery-card[data-frame-id="${CSS.escape(frameId)}"]`);
    if (!card) return;
    const frame = state.frames.find((x) => x.id === frameId) || null;
    const saved = state.savedByFrameId.get(frameId);
    const url = saved?.thumb_data_url || state.previewUrls.get(frameId);
    if (!url) return;
    const media = card.querySelector(".gallery-media");
    if (!media) return;
    let stage = media.querySelector(".preview-stage");
    if (!stage) {
      const placeholder = media.querySelector(".gallery-placeholder");
      if (placeholder) placeholder.remove();
      stage = document.createElement("div");
      stage.className = "preview-stage";
      media.prepend(stage);
    }
    let img = stage.querySelector("img");
    if (!img) {
      img = document.createElement("img");
      img.alt = card.dataset.label || "Frame preview";
      img.draggable = false;
      stage.prepend(img);
    }
    if (img.src !== url) img.src = url;
    syncStageGuideSvg(stage, frame);
  }

  function formatDuration(sec) {
    const s = Math.max(0, Math.round(Number(sec) || 0));
    if (s < 60) return `${s}s`;
    const m = Math.floor(s / 60);
    const rem = s % 60;
    return `${m}m ${rem}s`;
  }

  function hideProgressBar() {
    el.progressWrap.hidden = true;
    el.progressFill.classList.remove("indeterminate");
    el.progressFill.style.width = "0%";
    el.progressEta.textContent = "";
  }

  function updateProgressUI(p) {
    if (!p) return;
    el.progressWrap.hidden = false;
    el.progressLabel.textContent = p.message || "Working…";
    const pct = Math.round(Math.max(0, Math.min(1, Number(p.fraction) || 0)) * 100);
    const parts = [`${pct}%`, formatDuration(p.elapsed_sec || 0)];
    if (p.eta_sec != null && p.eta_sec > 0.5 && p.phase !== "done") {
      parts.push(`~${formatDuration(p.eta_sec)} left`);
    }
    el.progressEta.textContent = parts.join(" · ");
    if (p.phase === "calibrating") {
      el.progressFill.classList.add("indeterminate");
      el.progressFill.style.width = "28%";
    } else {
      el.progressFill.classList.remove("indeterminate");
      el.progressFill.style.width = `${pct}%`;
    }
  }

  let estimateSeq = 0;
  async function refreshScanEstimate() {
    const enabled = state.frames.some((x) => x.enabled);
    if (!state.caps || !enabled) {
      el.scanEstimate.hidden = true;
      return;
    }
    const seq = ++estimateSeq;
    try {
      const est = await invoke("estimate_fine_scan_time", {
        frames: state.frames,
        fineDpi: Number(el.fineDpi.value),
        passMode: el.inpPassMode.value,
      });
      if (seq !== estimateSeq) return;
      if (est && est.passes > 0) {
        const passLabel = est.passes === 1 ? "1 pass" : `${est.passes} passes`;
        el.scanEstimate.textContent = `~${formatDuration(est.estimated_sec)} · ${passLabel}`;
        el.scanEstimate.hidden = false;
      } else {
        el.scanEstimate.hidden = true;
      }
    } catch {
      if (seq === estimateSeq) el.scanEstimate.hidden = true;
    }
  }

  function setActiveTab(tab) {
    state.activeTab = tab === "saved" ? "saved" : "frames";
    renderGallery();
  }

  function rotateFrameById(frameId, delta) {
    const f = state.frames.find((x) => x.id === frameId);
    if (!f) return;
    f.output_rotation_deg = normCardinalDeg((f.output_rotation_deg || 0) + delta);
    state.selectedId = f.id;
    state.savedByFrameId.delete(f.id);
    renderUI();
    schedulePreview(f, 0, true);
    if (el.lightboxDialog.open && state.lightbox.mode === "frames") {
      renderLightbox();
    }
    notifyUserActivity();
  }

  function openLightbox(mode, index) {
    const list = mode === "saved" ? state.savedHistory : state.frames;
    if (!list.length) return;
    clearAutoScanTimer();
    state.lightbox = {
      mode,
      index: Math.max(0, Math.min(list.length - 1, index)),
    };
    renderLightbox();
    if (!el.lightboxDialog.open) {
      el.lightboxDialog.showModal();
    }
  }

  function stepLightbox(delta) {
    const list = state.lightbox.mode === "saved" ? state.savedHistory : state.frames;
    if (!list.length) return;
    state.lightbox.index = (state.lightbox.index + delta + list.length) % list.length;
    if (state.lightbox.mode === "frames") {
      state.selectedId = state.frames[state.lightbox.index].id;
      renderFrameList();
      renderOverlay();
      const f = selectedFrame();
      if (f) syncInspectorFields(f);
      updateGallerySelectionClasses();
    }
    renderLightbox();
  }

  function renderLightbox() {
    const mode = state.lightbox.mode;
    const isFrames = mode === "frames";
    const list = isFrames ? state.frames : state.savedHistory;
    if (!list.length) {
      if (el.lightboxDialog.open) el.lightboxDialog.close();
      return;
    }
    const idx = Math.max(0, Math.min(list.length - 1, state.lightbox.index));
    state.lightbox.index = idx;

    if (el.btnLbGuides) el.btnLbGuides.hidden = !isFrames;
    el.btnLbRotCcw.hidden = !isFrames;
    el.btnLbRotCw.hidden = !isFrames;
    el.btnLbRot180.hidden = !isFrames;
    el.btnLbPrev.disabled = list.length <= 1;
    el.btnLbNext.disabled = list.length <= 1;

    if (isFrames) {
      const f = list[idx];
      const saved = state.savedByFrameId.get(f.id);
      const url = saved?.thumb_data_url || state.previewUrls.get(f.id) || "";
      el.lightboxTitle.textContent = f.label;
      el.lightboxSubtitle.textContent = saved
        ? `Saved · ${saved.width} × ${saved.height} px · ${Math.round(saved.dpi)} DPI`
        : `${FORMAT_DIMS[f.format]?.short || "Custom"} · ${f.width_mm.toFixed(1)} × ${f.height_mm.toFixed(1)} mm · bed ${f.rotation_deg.toFixed(1)}°${f.output_rotation_deg ? ` · out ${formatCardinalLabel(f.output_rotation_deg)}` : ""}`;
      if (url) el.lightboxImg.src = url;
      else el.lightboxImg.removeAttribute("src");
      syncStageGuideSvg(el.lightboxPreviewStage, url ? f : null);
    } else {
      const item = list[idx];
      el.lightboxTitle.textContent = item.label;
      el.lightboxSubtitle.textContent = `${item.width} × ${item.height} px · ${Math.round(item.dpi)} DPI · ${item.path.split(/[/\\]/).pop()}`;
      el.lightboxImg.src = item.thumb_data_url;
      syncStageGuideSvg(el.lightboxPreviewStage, null);
    }
  }

  function updateGallerySelectionClasses() {
    el.frameGallery.querySelectorAll(".gallery-card").forEach((card) => {
      card.classList.toggle("selected", card.dataset.frameId === state.selectedId);
    });
  }

  function renderGallery() {
    const frameCount = state.frames.length;
    const savedCount = state.savedHistory.length;
    el.tabFramesCount.textContent = String(frameCount);
    el.tabSavedCount.textContent = String(savedCount);
    el.railFrameCount.textContent = String(frameCount);

    el.tabFrames.classList.toggle("active", state.activeTab === "frames");
    el.tabFrames.setAttribute("aria-selected", String(state.activeTab === "frames"));
    el.tabSaved.classList.toggle("active", state.activeTab === "saved");
    el.tabSaved.setAttribute("aria-selected", String(state.activeTab === "saved"));

    const sizeClass = `size-${state.gallerySize}`;
    el.frameGallery.className = `gallery-grid ${sizeClass}`;
    el.savedGallery.className = `gallery-grid ${sizeClass}`;
    if (el.btnToggleInnerGuides) {
      el.btnToggleInnerGuides.hidden = state.activeTab !== "frames";
    }

    if (state.activeTab === "frames") {
      el.savedGallery.hidden = true;
      if (frameCount === 0) {
        el.frameGallery.hidden = true;
        el.galleryEmpty.hidden = false;
        if (!state.prescan) {
          el.galleryEmptyTitle.textContent = "Load a flatbed or press Prescan";
          el.galleryEmptyDesc.textContent = "Detected frames and scanned instant prints appear here as large upright previews. Expand Raw Bed on the left anytime to adjust crop boxes directly on the flatbed.";
          el.btnEmptyOpenBed.hidden = true;
          el.gallerySummary.textContent = "No prescan yet";
        } else {
          el.galleryEmptyTitle.textContent = "No instant frames detected";
          el.galleryEmptyDesc.textContent = "Try switching Backing mode and clicking Re-detect, or open the Raw Bed panel to add frames manually.";
          el.btnEmptyOpenBed.hidden = false;
          el.gallerySummary.textContent = "0 frames detected";
        }
        return;
      }

      el.galleryEmpty.hidden = true;
      el.frameGallery.hidden = false;
      const savedFreshCount = state.frames.filter((f) => state.savedByFrameId.has(f.id)).length;
      el.gallerySummary.textContent = savedFreshCount > 0
        ? `${frameCount} frame(s) · ${savedFreshCount} saved`
        : `${frameCount} frame(s) · live preview`;

      el.frameGallery.innerHTML = "";
      state.frames.forEach((f, idx) => {
        const saved = state.savedByFrameId.get(f.id);
        const url = saved?.thumb_data_url || state.previewUrls.get(f.id) || null;
        const card = document.createElement("article");
        card.className = `gallery-card${f.id === state.selectedId ? " selected" : ""}${f.enabled ? "" : " disabled"}`;
        card.dataset.frameId = f.id;
        card.dataset.label = f.label;

        const media = document.createElement("div");
        media.className = "gallery-media";
        if (url) {
          const stage = document.createElement("div");
          stage.className = "preview-stage";
          const img = document.createElement("img");
          img.src = url;
          img.alt = f.label;
          img.draggable = false;
          stage.appendChild(img);
          syncStageGuideSvg(stage, f);
          media.appendChild(stage);
        } else {
          const ph = document.createElement("div");
          ph.className = "gallery-placeholder";
          ph.textContent = "Rendering preview…";
          media.appendChild(ph);
        }

        const badge = document.createElement("span");
        if (saved) {
          badge.className = "gallery-badge saved";
          badge.textContent = `Saved · ${Math.round(saved.dpi)} DPI`;
        } else if (!f.enabled) {
          badge.className = "gallery-badge excluded";
          badge.textContent = "Excluded";
        } else {
          badge.className = "gallery-badge preview";
          badge.textContent = "Live Preview";
        }
        media.appendChild(badge);

        const zoomBtn = document.createElement("button");
        zoomBtn.type = "button";
        zoomBtn.className = "gallery-zoom-btn";
        zoomBtn.title = "Inspect large";
        zoomBtn.textContent = "⤢";
        zoomBtn.addEventListener("click", (e) => {
          e.stopPropagation();
          state.selectedId = f.id;
          openLightbox("frames", idx);
        });
        media.appendChild(zoomBtn);

        media.addEventListener("click", () => {
          state.selectedId = f.id;
          updateGallerySelectionClasses();
          renderOverlay();
          renderFrameList();
          el.btnDeleteFrame.disabled = false;
          el.inspectorEmpty.hidden = true;
          el.inspectorBody.hidden = false;
          syncInspectorFields(f);
          notifyUserActivity();
        });
        media.addEventListener("dblclick", () => {
          state.selectedId = f.id;
          openLightbox("frames", idx);
        });

        const footer = document.createElement("div");
        footer.className = "gallery-card-footer";

        const head = document.createElement("div");
        head.className = "gallery-card-head";
        const title = document.createElement("strong");
        title.textContent = f.label;
        const rotSpan = document.createElement("span");
        rotSpan.className = "gallery-card-meta";
        const outDeg = normCardinalDeg(f.output_rotation_deg || 0);
        rotSpan.textContent = outDeg !== 0
          ? `out ${outDeg > 0 ? "+" : ""}${outDeg}° · ${f.rotation_deg.toFixed(1)}°`
          : `${f.rotation_deg.toFixed(1)}°`;
        head.append(title, rotSpan);

        const meta = document.createElement("div");
        meta.className = "gallery-card-meta";
        if (saved) {
          meta.textContent = `${saved.width} × ${saved.height} px · ${saved.path.split(/[/\\]/).pop()}`;
          meta.title = saved.path;
        } else {
          const shortFmt = FORMAT_DIMS[f.format]?.short || "Custom";
          meta.textContent = `${shortFmt} · ${f.width_mm.toFixed(1)} × ${f.height_mm.toFixed(1)} mm`;
        }

        const actions = document.createElement("div");
        actions.className = "gallery-card-actions";

        const incLabel = document.createElement("label");
        incLabel.className = "toggle-row";
        const incChk = document.createElement("input");
        incChk.type = "checkbox";
        incChk.checked = f.enabled;
        incChk.addEventListener("click", (e) => e.stopPropagation());
        incChk.addEventListener("change", () => {
          f.enabled = incChk.checked;
          renderUI();
          notifyUserActivity();
        });
        const incText = document.createElement("span");
        incText.textContent = "Include";
        incLabel.append(incChk, incText);

        const mkBtn = (label, onClick, titleText) => {
          const b = document.createElement("button");
          b.type = "button";
          b.className = "btn btn-secondary btn-card";
          b.textContent = label;
          if (titleText) b.title = titleText;
          b.addEventListener("click", (e) => {
            e.stopPropagation();
            onClick();
          });
          return b;
        };

        actions.append(
          incLabel,
          mkBtn("⟲", () => rotateFrameById(f.id, -90), "Rotate 90° CCW"),
          mkBtn("⟳", () => rotateFrameById(f.id, 90), "Rotate 90° CW"),
          mkBtn("180°", () => rotateFrameById(f.id, 180), "Rotate 180°"),
          mkBtn("Edit Bed", () => {
            state.selectedId = f.id;
            setRawBedOpen(true);
            renderUI();
          }, "Show this frame on the raw flatbed")
        );

        footer.append(head, meta, actions);
        card.append(media, footer);
        el.frameGallery.appendChild(card);
      });
    } else {
      el.frameGallery.hidden = true;
      if (savedCount === 0) {
        el.savedGallery.hidden = true;
        el.galleryEmpty.hidden = false;
        el.galleryEmptyTitle.textContent = "No saved outputs yet";
        el.galleryEmptyDesc.textContent = "Run Fine Scan & Save to inspect full-resolution scanned prints here.";
        el.btnEmptyOpenBed.hidden = true;
        el.gallerySummary.textContent = "0 saved outputs";
        return;
      }

      el.galleryEmpty.hidden = true;
      el.savedGallery.hidden = false;
      el.gallerySummary.textContent = `${savedCount} saved output(s)`;
      el.savedGallery.innerHTML = "";
      state.savedHistory.forEach((item, idx) => {
        const card = document.createElement("article");
        card.className = "gallery-card";

        const media = document.createElement("div");
        media.className = "gallery-media";
        const img = document.createElement("img");
        img.src = item.thumb_data_url;
        img.alt = item.label;
        img.draggable = false;
        media.appendChild(img);

        const badge = document.createElement("span");
        if (item.is_inner) {
          badge.className = "gallery-badge inner";
          badge.textContent = `Borderless Inner · ${Math.round(item.dpi)} DPI`;
        } else {
          badge.className = "gallery-badge saved";
          badge.textContent = `Saved · ${Math.round(item.dpi)} DPI`;
        }
        media.appendChild(badge);

        const zoomBtn = document.createElement("button");
        zoomBtn.type = "button";
        zoomBtn.className = "gallery-zoom-btn";
        zoomBtn.title = "Inspect large";
        zoomBtn.textContent = "⤢";
        zoomBtn.addEventListener("click", (e) => {
          e.stopPropagation();
          openLightbox("saved", idx);
        });
        media.appendChild(zoomBtn);

        media.addEventListener("click", () => openLightbox("saved", idx));

        const footer = document.createElement("div");
        footer.className = "gallery-card-footer";
        const head = document.createElement("div");
        head.className = "gallery-card-head";
        const title = document.createElement("strong");
        title.textContent = item.label;
        const dims = document.createElement("span");
        dims.className = "gallery-card-meta";
        dims.textContent = `${item.width} × ${item.height} px`;
        head.append(title, dims);

        const fileMeta = document.createElement("div");
        fileMeta.className = "gallery-card-meta";
        fileMeta.textContent = item.path.split(/[/\\]/).pop();
        fileMeta.title = item.path;

        footer.append(head, fileMeta);
        card.append(media, footer);
        el.savedGallery.appendChild(card);
      });
    }
  }

  function syncBedFlipButton() {
    if (!el.btnFlipRawBed) return;
    const flipped = Boolean(state.caps?.bed_rotated_180);
    el.btnFlipRawBed.disabled = !state.caps || state.isScanning || state.isConnecting;
    el.btnFlipRawBed.classList.toggle("is-active", flipped);
    el.btnFlipRawBed.setAttribute("aria-pressed", String(flipped));
    el.btnFlipRawBed.textContent = flipped ? "Bed Flipped 180°" : "Flip Bed 180°";
  }

  function isPhysicalScanner(s) {
    return Boolean(s && s.backend && s.backend !== "virtual_flatbed");
  }

  function physicalPriority(s) {
    if (!s || !s.available) return 99;
    if (s.backend === "epson_interpreter") return 0;
    if (s.backend === "windows_wia") return 1;
    if (s.backend === "escl") return 2;
    if (s.backend === "image_capture" || s.backend === "sane") return 3;
    return 10;
  }

  function renderUI() {
    const hasPrescan = Boolean(state.prescan);
    el.btnRedetect.disabled = !hasPrescan;
    el.btnGalleryRedetect.disabled = !hasPrescan;
    el.btnAddFrame.disabled = !hasPrescan;
    syncBedFlipButton();
    const f = selectedFrame();
    el.btnDeleteFrame.disabled = !f;
    el.btnScanSave.disabled = !state.frames.some((x) => x.enabled);

    renderOverlay();
    renderFrameList();
    renderGallery();
    refreshScanEstimate();

    if (f) {
      el.inspectorEmpty.hidden = true;
      el.inspectorBody.hidden = false;
      syncInspectorFields(f);
    } else {
      el.inspectorEmpty.hidden = false;
      el.inspectorBody.hidden = true;
      el.chinBadge.textContent = "";
    }
  }

  function updateOutputDirLabel(path) {
    state.outputDir = path;
    const parts = path.split(/[/\\]/).filter(Boolean);
    el.outputDirLabel.textContent = parts.length >= 2 ? `…/${parts.slice(-2).join("/")}` : path;
    el.btnChooseDir.title = path;
  }

  async function connectToScanner(id, displayName) {
    if (state.isConnecting || state.isScanning || !id) return;
    clearAutoScanTimer();
    state.prescanScanned = false;
    state.autoScanDismissed = false;
    state.caps = null;
    state.prescan = null;
    state.frames = [];
    state.selectedId = null;
    state.previewUrls.clear();
    state.savedByFrameId.clear();
    el.bedStage.hidden = true;
    el.emptyState.hidden = false;
    el.railBedThumb.hidden = true;
    el.railBedThumb.removeAttribute("src");
    el.bedMeta.textContent = "No prescan yet";

    state.isConnecting = true;
    setBusyControls(true);
    const label = displayName || id;
    const t0 = Date.now();
    setStatus(`Connecting to ${label}…`);
    updateProgressUI({
      phase: "calibrating",
      fraction: 0.0,
      message: `Connecting to ${label} (warming up scanner)…`,
      elapsed_sec: 0,
      eta_sec: null,
    });
    if (state.connectTickTimer) clearInterval(state.connectTickTimer);
    state.connectTickTimer = setInterval(() => {
      if (!state.isConnecting) return;
      const elapsed = (Date.now() - t0) / 1000;
      updateProgressUI({
        phase: "calibrating",
        fraction: 0.0,
        message: `Connecting to ${label} (warming up scanner)…`,
        elapsed_sec: elapsed,
        eta_sec: null,
      });
    }, 1000);

    try {
      state.caps = await invoke("connect_scanner", { id });
      setStatus(`Connected: ${state.caps.name}`);
    } catch (err) {
      state.caps = null;
      setStatus(`Connect failed: ${err}`);
    } finally {
      if (state.connectTickTimer) {
        clearInterval(state.connectTickTimer);
        state.connectTickTimer = null;
      }
      state.isConnecting = false;
      hideProgressBar();
      setBusyControls(false);
      renderUI();
    }
  }

  async function refreshScanners({ autoConnect = false, preferPhysical = false, silent = false } = {}) {
    if (state.isConnecting || state.isScanning) return;
    if (!silent && el.btnRefreshScanners) el.btnRefreshScanners.disabled = true;
    try {
      const scanners = await invoke("list_scanners");
      const prevSig = state.scanners.map((s) => `${s.id}:${s.available ? 1 : 0}`).join("|");
      const nextSig = scanners.map((s) => `${s.id}:${s.available ? 1 : 0}`).join("|");
      const changed = prevSig !== nextSig;
      const physicalReady = scanners
        .filter((s) => s.available && isPhysicalScanner(s))
        .sort((a, b) => physicalPriority(a) - physicalPriority(b));
      const firstPhysical = physicalReady[0] || null;
      const firstReady = firstPhysical || scanners.find((s) => s.available);

      if (silent && !changed && !(preferPhysical && firstPhysical && state.caps?.id !== firstPhysical.id)) {
        return;
      }

      state.scanners = scanners;
      const prevSelected = el.scannerSelect.value;

      el.scannerSelect.innerHTML = "";
      for (const s of scanners) {
        const opt = document.createElement("option");
        opt.value = s.id;
        opt.textContent = s.available ? s.name : `${s.name} (offline)`;
        opt.title = s.detail || s.name;
        el.scannerSelect.appendChild(opt);
      }

      if (autoConnect && firstReady) {
        el.scannerSelect.value = firstReady.id;
        await connectToScanner(firstReady.id, firstReady.name);
        return;
      }

      if (preferPhysical && firstPhysical && state.caps?.id !== firstPhysical.id) {
        el.scannerSelect.value = firstPhysical.id;
        await connectToScanner(firstPhysical.id, firstPhysical.name);
        return;
      }

      if (prevSelected && scanners.some((s) => s.id === prevSelected)) {
        el.scannerSelect.value = prevSelected;
      } else if (firstReady) {
        el.scannerSelect.value = firstReady.id;
      }

      if (!silent && preferPhysical) {
        if (physicalReady.length === 0) {
          setStatus("No physical flatbed scanner found — check USB/network connection, power, or installed driver");
        } else {
          setStatus(`Found ${physicalReady.length} physical flatbed scanner(s)`);
        }
      }
    } catch (err) {
      if (!silent) {
        setStatus(`Scanner scan failed: ${err}`);
      }
    } finally {
      if (!silent && el.btnRefreshScanners && !state.isConnecting && !state.isScanning) {
        el.btnRefreshScanners.disabled = false;
      }
    }
  }

  let usbWatchTimer = null;
  function startUsbHotplugWatcher() {
    if (usbWatchTimer) return;
    usbWatchTimer = setInterval(() => {
      if (state.isConnecting || state.isScanning) return;
      if (state.caps && state.caps.backend !== "virtual_flatbed") return;
      refreshScanners({ preferPhysical: true, silent: true });
    }, 3000);
  }

  async function init() {
    setRawBedOpen(false);
    syncColorControls();
    syncReframeUI();
    setBusyControls(false);
    if (window.__TAURI__?.event?.listen) {
      try {
        await window.__TAURI__.event.listen("scan-progress", (evt) => {
          if ((state.isScanning || state.isConnecting) && !state.cancelling) {
            updateProgressUI(evt.payload);
          }
        });
      } catch (err) {
        console.warn("scan-progress listener unavailable:", err);
      }
    }
    try {
      const [defaultDir, savedSettings] = await Promise.all([
        invoke("get_default_output_dir"),
        invoke("load_settings").catch(() => null),
      ]);
      updateOutputDirLabel(defaultDir);
      applyLoadedSettings(savedSettings);
      state.settingsLoaded = true;
      renderGallery();
      await refreshScanners({ autoConnect: true });
      startUsbHotplugWatcher();
    } catch (err) {
      setStatus(`Init error: ${err}`);
    }
  }

  el.scannerSelect.addEventListener("change", async () => {
    const id = el.scannerSelect.value;
    const spec = state.scanners.find((s) => s.id === id);
    await connectToScanner(id, spec?.name || id);
  });

  if (el.btnRefreshScanners) {
    el.btnRefreshScanners.addEventListener("click", () => {
      refreshScanners({ preferPhysical: true });
    });
  }

  if (el.btnFlipRawBed) {
    el.btnFlipRawBed.addEventListener("click", async () => {
      if (!state.caps || state.isScanning || state.isConnecting) return;
      clearAutoScanTimer();
      const nextRotated = !Boolean(state.caps.bed_rotated_180);
      el.btnFlipRawBed.disabled = true;
      try {
        const resp = await invoke("set_scanner_bed_flip", { rotated180: nextRotated });
        state.caps.bed_rotated_180 = Boolean(resp.bed_rotated_180);
        state.scannerBedRotations[state.caps.id] = state.caps.bed_rotated_180 ? 180 : 0;
        if (resp.image_data_url && state.prescan) {
          state.prescan.image_data_url = resp.image_data_url;
          el.prescanImg.src = resp.image_data_url;
          el.railBedThumb.src = resp.image_data_url;
          state.frames = resp.frames;
          state.previewUrls.clear();
          state.savedByFrameId.clear();
          renderUI();
          scheduleAllPreviews(0, false);
        } else {
          syncBedFlipButton();
        }
        setStatus(
          state.caps.bed_rotated_180
            ? `Raw bed flipped 180° for ${state.caps.name} (saved)`
            : `Raw bed orientation reset to 0° for ${state.caps.name} (saved)`
        );
      } catch (err) {
        setStatus(`Flip bed failed: ${err}`);
      } finally {
        syncBedFlipButton();
        notifyUserActivity();
      }
    });
  }

  if (el.btnAddNetworkScanner && el.netDialog) {
    const closeNetDialog = () => {
      if (el.netDialog.open) el.netDialog.close();
    };
    el.btnAddNetworkScanner.addEventListener("click", () => {
      clearAutoScanTimer();
      el.netError.hidden = true;
      el.netError.textContent = "";
      el.inpNetUrl.value = "";
      el.btnNetSubmit.disabled = false;
      el.btnNetSubmit.textContent = "Verify & Add";
      el.netDialog.showModal();
      el.inpNetUrl.focus();
    });
    el.btnNetClose?.addEventListener("click", closeNetDialog);
    el.btnNetCancel?.addEventListener("click", closeNetDialog);
    el.netDialog.addEventListener("click", (e) => {
      if (e.target === el.netDialog) closeNetDialog();
    });
    el.netForm.addEventListener("submit", async (e) => {
      e.preventDefault();
      const url = el.inpNetUrl.value.trim();
      if (!url) return;
      el.netError.hidden = true;
      el.btnNetSubmit.disabled = true;
      el.btnNetSubmit.textContent = "Verifying…";
      try {
        const desc = await invoke("add_escl_scanner", { url });
        const base = desc.id.replace(/^escl:/, "");
        if (!state.customEsclUrls.includes(base)) {
          state.customEsclUrls.push(base);
        }
        closeNetDialog();
        await refreshScanners({ silent: true });
        el.scannerSelect.value = desc.id;
        await connectToScanner(desc.id, desc.name);
      } catch (err) {
        el.netError.textContent = String(err);
        el.netError.hidden = false;
      } finally {
        el.btnNetSubmit.disabled = false;
        el.btnNetSubmit.textContent = "Verify & Add";
      }
    });
  }

  el.btnOpenFile.addEventListener("click", async () => {
    try {
      const caps = await invoke("load_virtual_bed_file", { dpi: 300 });
      if (!caps) return;
      state.caps = caps;
      setStatus(`Loaded file flatbed: ${caps.name}`);
      await runPrescan();
    } catch (err) {
      setStatus(`Open file failed: ${err}`);
    }
  });

  async function runPrescan() {
    if (state.isScanning) return;
    clearAutoScanTimer();
    state.isScanning = true;
    state.activeOp = "prescan";
    state.cancelling = false;
    state.prescanScanned = false;
    state.autoScanDismissed = false;
    setBusyControls(true);
    setStatus("Prescanning and detecting frames…");
    let ok = false;
    try {
      const resp = await invoke("run_prescan", {
        dpi: Number(el.prescanDpi.value),
        backgroundMode: el.bgMode.value,
      });
      state.prescan = resp;
      state.frames = resp.frames;
      state.selectedId = resp.frames[0]?.id || null;
      state.previewUrls.clear();
      state.savedByFrameId.clear();
      state.activeTab = "frames";

      el.prescanImg.src = resp.image_data_url;
      el.railBedThumb.src = resp.image_data_url;
      el.railBedThumb.hidden = false;
      el.emptyState.hidden = true;
      el.bedStage.hidden = false;
      const bgLabel = resp.detected_background === "dark_backing" ? "dark backing" : "white lid";
      el.bedMeta.textContent = `${resp.bed_width_mm.toFixed(0)} × ${resp.bed_height_mm.toFixed(0)} mm · ${resp.dpi.toFixed(0)} DPI · ${bgLabel}`;
      setStatus(`Detected ${resp.frames.length} instant frame(s)`);
      if (resp.frames.length === 0) {
        setRawBedOpen(true);
      }
      renderUI();
      ok = true;
    } catch (err) {
      if (isCancelledError(err)) {
        // Leave existing bed image and frames untouched (never show partial prescans).
        setStatus("Prescan cancelled");
      } else {
        setStatus(`Prescan failed: ${err}`);
      }
    } finally {
      state.isScanning = false;
      state.activeOp = null;
      state.cancelling = false;
      hideProgressBar();
      setBusyControls(false);
      if (ok) {
        if (state.frames.length > 0) {
          state.previewsLoading = true;
          scheduleAllPreviews(0, false, true);
        } else {
          state.previewsLoading = false;
        }
      }
    }
  }

  el.btnPrescan.addEventListener("click", runPrescan);

  async function runRedetect() {
    try {
      const frames = await invoke("redetect_frames", { backgroundMode: el.bgMode.value });
      state.frames = frames;
      state.selectedId = frames[0]?.id || null;
      state.previewUrls.clear();
      state.savedByFrameId.clear();
      state.activeTab = "frames";
      setStatus(`Re-detected ${frames.length} frame(s)`);
      renderUI();
      scheduleAllPreviews(0, false);
      notifyUserActivity();
    } catch (err) {
      setStatus(`Re-detect failed: ${err}`);
    }
  }
  el.btnRedetect.addEventListener("click", runRedetect);
  el.btnGalleryRedetect.addEventListener("click", runRedetect);

  el.btnToggleRawBed.addEventListener("click", () => setRawBedOpen(!state.rawBedOpen));
  el.btnExpandBedRail.addEventListener("click", () => setRawBedOpen(true));
  el.btnCollapseBed.addEventListener("click", () => setRawBedOpen(false));
  el.btnEmptyOpenBed.addEventListener("click", () => setRawBedOpen(true));
  el.btnEditOnBed.addEventListener("click", () => setRawBedOpen(true));

  el.tabFrames.addEventListener("click", () => setActiveTab("frames"));
  el.tabSaved.addEventListener("click", () => setActiveTab("saved"));
  el.gallerySize.addEventListener("change", () => {
    state.gallerySize = el.gallerySize.value;
    renderGallery();
    scheduleSaveSettings(0);
  });

  el.btnLbClose.addEventListener("click", () => el.lightboxDialog.close());
  el.btnLbPrev.addEventListener("click", () => stepLightbox(-1));
  el.btnLbNext.addEventListener("click", () => stepLightbox(1));
  el.btnLbRotCcw.addEventListener("click", () => {
    const f = state.frames[state.lightbox.index];
    if (f) rotateFrameById(f.id, -90);
  });
  el.btnLbRotCw.addEventListener("click", () => {
    const f = state.frames[state.lightbox.index];
    if (f) rotateFrameById(f.id, 90);
  });
  el.btnLbRot180.addEventListener("click", () => {
    const f = state.frames[state.lightbox.index];
    if (f) rotateFrameById(f.id, 180);
  });
  el.lightboxDialog.addEventListener("click", (e) => {
    if (e.target === el.lightboxDialog) {
      el.lightboxDialog.close();
    }
  });
  el.lightboxDialog.addEventListener("close", () => {
    notifyUserActivity();
  });

  el.btnAddFrame.addEventListener("click", () => {
    if (!state.prescan) return;
    const n = state.frames.length + 1;
    const frame = {
      id: `frame_manual_${Date.now()}`,
      label: `Polaroid 600 #${n}`,
      format: "polaroid_600",
      center_x_mm: state.prescan.bed_width_mm / 2,
      center_y_mm: state.prescan.bed_height_mm / 2,
      width_mm: 88.9,
      height_mm: 107.95,
      rotation_deg: 0,
      output_rotation_deg: normCardinalDeg(state.formatDefaultAngles.polaroid_600 || 0),
      trim_mm: 0,
      enabled: true,
      confidence: 1.0,
      chin_confidence: 1.0,
    };
    state.frames.push(frame);
    state.selectedId = frame.id;
    renderUI();
    schedulePreview(frame, 0, true);
    notifyUserActivity();
  });

  function deleteSelectedFrame() {
    if (!state.selectedId) return;
    const removed = state.selectedId;
    state.previewUrls.delete(removed);
    state.savedByFrameId.delete(removed);
    state.frames = state.frames.filter((f) => f.id !== removed);
    state.selectedId = state.frames[0]?.id || null;
    renderUI();
    notifyUserActivity();
  }
  el.btnDeleteFrame.addEventListener("click", deleteSelectedFrame);
  el.btnInspectorDelete.addEventListener("click", deleteSelectedFrame);

  el.inpEnabled.addEventListener("change", () => {
    const f = selectedFrame();
    if (!f) return;
    f.enabled = el.inpEnabled.checked;
    renderUI();
    notifyUserActivity();
  });

  el.inpLabel.addEventListener("input", () => {
    const f = selectedFrame();
    if (!f) return;
    f.label = el.inpLabel.value;
    renderFrameList();
    notifyUserActivity();
  });

  el.inpFormat.addEventListener("change", async () => {
    const f = selectedFrame();
    if (!f) return;
    const oldSpec = FORMAT_DIMS[f.format];
    const newFmt = el.inpFormat.value;
    const newSpec = FORMAT_DIMS[newFmt];

    state.activeTab = "frames";
    state.previewBatchSeq += 1;
    state.previewUrls.delete(f.id);
    state.savedByFrameId.delete(f.id);

    f.format = newFmt;
    if (newSpec && newFmt !== "custom") {
      f.width_mm = newSpec.w;
      f.height_mm = newSpec.h;
      if (oldSpec && f.label.startsWith(`${oldSpec.short} #`)) {
        f.label = f.label.replace(oldSpec.short, newSpec.short);
      }
    }
    f.output_rotation_deg = normCardinalDeg(state.formatDefaultAngles[f.format] || 0);
    renderUI();
    notifyUserActivity();

    if (state.prescan && newFmt !== "custom") {
      clearAutoScanTimer();
      state.isRefitting = true;
      try {
        const refitted = await invoke("refit_frame_format", { frame: f, newFormat: newFmt });
        const cur = state.frames.find((x) => x.id === f.id);
        if (cur && cur.format === newFmt) {
          cur.center_x_mm = refitted.center_x_mm;
          cur.center_y_mm = refitted.center_y_mm;
          cur.width_mm = refitted.width_mm;
          cur.height_mm = refitted.height_mm;
          cur.rotation_deg = refitted.rotation_deg;
          cur.output_rotation_deg = refitted.output_rotation_deg;
          cur.chin_confidence = refitted.chin_confidence;
          setStatus(`Refitted ${cur.label} (${cur.rotation_deg.toFixed(1)}°)`);
          renderUI();
          schedulePreview(cur, 0, true);
          if (el.lightboxDialog.open && state.lightbox.mode === "frames") {
            renderLightbox();
          }
          return;
        }
      } catch (err) {
        console.warn("refit_frame_format failed:", err);
      } finally {
        state.isRefitting = false;
        notifyUserActivity();
      }
    }
    schedulePreview(f, 0, true);
    if (el.lightboxDialog.open && state.lightbox.mode === "frames") {
      renderLightbox();
    }
  });

  function rotateSelected(delta) {
    const f = selectedFrame();
    if (!f) return;
    rotateFrameById(f.id, delta);
  }
  el.btnRotCcw.addEventListener("click", () => rotateSelected(-90));
  el.btnRotCw.addEventListener("click", () => rotateSelected(90));
  el.btnRot180.addEventListener("click", () => rotateSelected(180));
  el.btnFlipBed180.addEventListener("click", () => {
    const f = selectedFrame();
    if (!f) return;
    f.rotation_deg = normAngle(f.rotation_deg + 180);
    state.savedByFrameId.delete(f.id);
    renderUI();
    schedulePreview(f, 0, true);
    notifyUserActivity();
  });
  el.btnAutoLevel.addEventListener("click", async () => {
    const f = selectedFrame();
    if (!f || !state.prescan) return;
    clearAutoScanTimer();
    state.isRefitting = true;
    try {
      const aligned = await invoke("auto_level_frame", { frame: f });
      f.center_x_mm = aligned.center_x_mm;
      f.center_y_mm = aligned.center_y_mm;
      f.rotation_deg = aligned.rotation_deg;
      state.savedByFrameId.delete(f.id);
      renderUI();
      schedulePreview(f, 0, true);
      setStatus(`Auto-leveled ${f.label} to ${f.rotation_deg.toFixed(2)}°`);
    } catch (err) {
      setStatus(`Auto-level failed: ${err}`);
    } finally {
      state.isRefitting = false;
      notifyUserActivity();
    }
  });

  el.inpRot.addEventListener("input", () => {
    const f = selectedFrame();
    if (!f) return;
    const prevRot = f.rotation_deg;
    f.rotation_deg = Number(el.inpRot.value);
    el.rotValue.textContent = `${f.rotation_deg.toFixed(1)}°`;
    if (f.rotation_deg !== prevRot) {
      renderOverlay();
      schedulePreview(f, 80, true);
    }
    notifyUserActivity();
  });

  for (const [input, key] of [
    [el.inpW, "width_mm"],
    [el.inpH, "height_mm"],
    [el.inpTrim, "trim_mm"],
  ]) {
    input.addEventListener("input", () => {
      const f = selectedFrame();
      if (!f) return;
      const v = Number(input.value);
      if (Number.isFinite(v)) {
        f[key] = v;
        renderOverlay();
        updateFrameCardImageInPlace(f.id);
        schedulePreview(f, 80, true);
        if (key === "height_mm" || key === "width_mm") {
          refreshScanEstimate();
        }
        notifyUserActivity();
      }
    });
  }

  el.btnChooseDir.addEventListener("click", async () => {
    clearAutoScanTimer();
    const chosen = await invoke("pick_output_dir");
    if (chosen) updateOutputDirLabel(chosen);
    notifyUserActivity();
  });

  el.inpApplyIcc.addEventListener("change", () => {
    state.adjustments.apply_scanner_icc = el.inpApplyIcc.checked;
    scheduleAllPreviews(0, true);
    scheduleSaveSettings(0);
    notifyUserActivity();
  });

  el.inpAutoLevels.addEventListener("change", () => {
    state.adjustments.auto_levels = el.inpAutoLevels.checked;
    el.inpNeutralizeBorder.disabled = !state.adjustments.auto_levels;
    scheduleAllPreviews(0, true);
    scheduleSaveSettings(0);
    notifyUserActivity();
  });

  el.inpNeutralizeBorder.addEventListener("change", () => {
    state.adjustments.neutralize_white_border = el.inpNeutralizeBorder.checked;
    scheduleAllPreviews(0, true);
    scheduleSaveSettings(0);
    notifyUserActivity();
  });

  el.inpCurvePreset.addEventListener("change", () => {
    const preset = CURVE_PRESETS[el.inpCurvePreset.value];
    if (!preset) return;
    state.adjustments.gamma = preset.gamma;
    state.adjustments.curve_points = clonePoints(preset.points);
    syncColorControls();
    scheduleAllPreviews(0, true);
    scheduleSaveSettings(0);
    notifyUserActivity();
  });

  el.toneCurveSvg.addEventListener("pointerdown", (e) => {
    if (e.button !== 0 || e.target.closest(".curve-point")) return;
    e.preventDefault();
    const pts = state.adjustments.curve_points;
    if (pts.length >= CURVE_MAX_POINTS) return;
    const [nx, ny] = svgToCurve(e.clientX, e.clientY);
    if (pts.some(([px]) => Math.abs(px - nx) < CURVE_MIN_DX)) return;
    let insertAt = pts.findIndex(([px]) => px > nx);
    if (insertAt < 0) insertAt = pts.length;
    pts.splice(insertAt, 0, [Math.round(nx * 1000) / 1000, Math.round(ny * 1000) / 1000]);
    state.curveDragIdx = insertAt;
    el.inpCurvePreset.value = "custom";
    el.toneCurveSvg.setPointerCapture(e.pointerId);
    renderToneCurve();
    scheduleAllPreviews(90, true);
    notifyUserActivity();
  });

  el.toneCurveSvg.addEventListener("pointermove", (e) => {
    if (state.curveDragIdx === null) return;
    const pts = state.adjustments.curve_points;
    const idx = state.curveDragIdx;
    const [nx, ny] = svgToCurve(e.clientX, e.clientY);
    const minX = idx === 0 ? 0 : pts[idx - 1][0] + CURVE_MIN_DX;
    const maxX = idx === pts.length - 1 ? 1 : pts[idx + 1][0] - CURVE_MIN_DX;
    pts[idx][0] = Math.round(Math.max(minX, Math.min(maxX, nx)) * 1000) / 1000;
    pts[idx][1] = Math.round(Math.max(0, Math.min(1, ny)) * 1000) / 1000;
    el.inpCurvePreset.value = "custom";
    renderToneCurve();
    scheduleAllPreviews(90, true);
  });

  function endCurveDrag() {
    if (state.curveDragIdx !== null) {
      state.curveDragIdx = null;
      renderToneCurve();
      scheduleAllPreviews(0, true);
      scheduleSaveSettings(250);
      notifyUserActivity();
    }
  }
  el.toneCurveSvg.addEventListener("pointerup", endCurveDrag);
  el.toneCurveSvg.addEventListener("pointercancel", endCurveDrag);

  el.inpGamma.addEventListener("input", () => {
    state.adjustments.gamma = Number(el.inpGamma.value);
    el.gammaValue.textContent = state.adjustments.gamma.toFixed(2);
    el.inpCurvePreset.value = "custom";
    renderToneCurve();
    scheduleAllPreviews(90, true);
    scheduleSaveSettings(250);
    notifyUserActivity();
  });

  el.inpBlackPoint.addEventListener("input", () => {
    const bp = Number(el.inpBlackPoint.value);
    state.adjustments.black_point = Math.max(0, Math.min(120, bp));
    if (state.adjustments.white_point < state.adjustments.black_point + 15) {
      state.adjustments.white_point = Math.min(255, state.adjustments.black_point + 15);
      el.inpWhitePoint.value = String(state.adjustments.white_point);
      el.whitePointValue.textContent = String(Math.round(state.adjustments.white_point));
    }
    el.blackPointValue.textContent = String(Math.round(state.adjustments.black_point));
    renderToneCurve();
    scheduleAllPreviews(90, true);
    scheduleSaveSettings(250);
    notifyUserActivity();
  });

  el.inpWhitePoint.addEventListener("input", () => {
    const wp = Number(el.inpWhitePoint.value);
    state.adjustments.white_point = Math.max(135, Math.min(255, wp));
    if (state.adjustments.black_point > state.adjustments.white_point - 15) {
      state.adjustments.black_point = Math.max(0, state.adjustments.white_point - 15);
      el.inpBlackPoint.value = String(state.adjustments.black_point);
      el.blackPointValue.textContent = String(Math.round(state.adjustments.black_point));
    }
    el.whitePointValue.textContent = String(Math.round(state.adjustments.white_point));
    renderToneCurve();
    scheduleAllPreviews(90, true);
    scheduleSaveSettings(250);
    notifyUserActivity();
  });

  el.inpSaturation.addEventListener("input", () => {
    state.adjustments.saturation = Number(el.inpSaturation.value);
    el.saturationValue.textContent = formatSigned(state.adjustments.saturation);
    scheduleAllPreviews(90, true);
    scheduleSaveSettings(250);
    notifyUserActivity();
  });

  if (el.btnPickLut) {
    el.btnPickLut.addEventListener("click", async () => {
      clearAutoScanTimer();
      try {
        const info = await invoke("pick_lut_file");
        if (!info) return;
        state.adjustments.lut_path = info.path;
        state.lutInfo = info;
        state.lutMissing = false;
        syncLutControls();
        scheduleAllPreviews(0, true);
        scheduleSaveSettings(0);
        const dim = info.kind === "3D" ? `${info.size}³` : `${info.size} 1D`;
        setStatus(`Loaded sRGB LUT: ${info.title || info.name} (${dim})`);
      } catch (err) {
        setStatus(`LUT load failed: ${err}`);
      } finally {
        notifyUserActivity();
      }
    });
  }

  if (el.btnClearLut) {
    el.btnClearLut.addEventListener("click", () => {
      state.adjustments.lut_path = null;
      state.lutInfo = null;
      state.lutMissing = false;
      syncLutControls();
      scheduleAllPreviews(0, true);
      scheduleSaveSettings(0);
      setStatus("Cleared color LUT");
      notifyUserActivity();
    });
  }

  if (el.inpLutStrength) {
    el.inpLutStrength.addEventListener("input", () => {
      const pct = Math.max(0, Math.min(100, Number(el.inpLutStrength.value) || 0));
      state.adjustments.lut_strength = pct / 100;
      el.lutStrengthValue.textContent = `${Math.round(pct)}%`;
      scheduleAllPreviews(90, true);
      scheduleSaveSettings(250);
      notifyUserActivity();
    });
  }

  el.btnResetColor.addEventListener("click", () => {
    state.adjustments.apply_scanner_icc = true;
    state.adjustments.auto_levels = true;
    state.adjustments.neutralize_white_border = false;
    state.adjustments.black_point = 0;
    state.adjustments.white_point = 255;
    state.adjustments.gamma = 1.22;
    state.adjustments.curve_points = [[0, 0], [1, 1]];
    state.adjustments.saturation = 0;
    state.adjustments.lut_path = null;
    state.adjustments.lut_strength = 1.0;
    state.lutInfo = null;
    state.lutMissing = false;
    el.inpCurvePreset.value = "epson_photo";
    syncColorControls();
    scheduleAllPreviews(0, true);
    scheduleSaveSettings(0);
    notifyUserActivity();
  });

  for (const sel of el.formatAngleSelects) {
    sel.addEventListener("change", () => {
      const fmt = sel.dataset.formatAngle;
      const deg = normCardinalDeg(sel.value);
      if (deg === 0) {
        delete state.formatDefaultAngles[fmt];
      } else {
        state.formatDefaultAngles[fmt] = deg;
      }
      syncFilmAnglesUI();
      scheduleSaveSettings(0);

      let updatedAny = false;
      for (const f of state.frames) {
        if (f.format === fmt) {
          f.output_rotation_deg = deg;
          state.savedByFrameId.delete(f.id);
          updatedAny = true;
        }
      }
      if (updatedAny) {
        renderUI();
        for (const f of state.frames) {
          if (f.format === fmt) {
            schedulePreview(f, 0, true);
          }
        }
        if (el.lightboxDialog.open && state.lightbox.mode === "frames") {
          renderLightbox();
        }
      }
      setStatus(`Default angle for ${FORMAT_DIMS[fmt]?.short || fmt}: ${formatCardinalLabel(deg)}`);
      notifyUserActivity();
    });
  }

  el.inpReframeEnabled.addEventListener("change", () => {
    state.reframe.enabled = el.inpReframeEnabled.checked;
    syncReframeUI();
    scheduleSaveSettings(0);
    scheduleAllPreviews(0, true);
    notifyUserActivity();
  });

  el.inpReframeExportInner.addEventListener("change", () => {
    state.reframe.export_inner = el.inpReframeExportInner.checked;
    syncReframeUI();
    scheduleSaveSettings(0);
    notifyUserActivity();
  });

  el.inpReframeBorderPreset.addEventListener("change", () => {
    const preset = REFRAME_BORDER_PRESETS[el.inpReframeBorderPreset.value];
    if (preset) {
      state.reframe.border_rgb = [...preset];
      syncReframeUI();
      scheduleSaveSettings(0);
      scheduleAllPreviews(0, true);
      notifyUserActivity();
    }
  });

  el.inpReframeColor.addEventListener("input", () => {
    state.reframe.border_rgb = hexToRgb(el.inpReframeColor.value);
    el.inpReframeBorderPreset.value = detectReframePreset(state.reframe.border_rgb);
    scheduleSaveSettings(250);
    scheduleAllPreviews(90, true);
    notifyUserActivity();
  });

  el.inpReframeInset.addEventListener("input", () => {
    state.reframe.inner_inset_mm = Math.max(0, Math.min(4, Number(el.inpReframeInset.value) || 0));
    el.reframeInsetValue.textContent = `${state.reframe.inner_inset_mm.toFixed(1)} mm`;
    scheduleSaveSettings(250);
    scheduleAllPreviews(90, true);
    notifyUserActivity();
  });

  for (const ctrl of [el.prescanDpi, el.bgMode, el.fineDpi, el.bitDepth, el.exportFormat, el.inpPassMode, el.inpPrefix]) {
    ctrl.addEventListener("change", () => {
      if (ctrl === el.fineDpi || ctrl === el.inpPassMode) {
        refreshScanEstimate();
      }
      scheduleSaveSettings(0);
      notifyUserActivity();
    });
  }
  el.inpPrefix.addEventListener("input", () => {
    scheduleSaveSettings(300);
    notifyUserActivity();
  });

  async function handleCancelAction() {
    if (state.activeOp !== null) {
      if (state.cancelling) return;
      state.cancelling = true;
      updateCancelButton();
      hideProgressBar();
      setStatus("Cancelling…");
      try {
        await invoke("cancel_operation");
      } catch (err) {
        console.warn("cancel_operation failed:", err);
      }
    } else if (state.autoScanInterval !== null) {
      state.autoScanDismissed = true;
      clearAutoScanTimer();
      setStatus("Auto fine scan cancelled for this prescan");
    }
  }

  for (const btn of [el.btnToggleInnerGuides, el.btnBedGuides, el.btnLbGuides]) {
    if (btn) {
      btn.addEventListener("click", () => setShowInnerGuides(!state.showInnerGuides));
    }
  }
  syncGuideToggleButtons();

  el.btnCancel.addEventListener("click", handleCancelAction);
  document.addEventListener("keydown", (e) => {
    if (el.lightboxDialog.open) {
      if (e.key === "ArrowLeft") {
        e.preventDefault();
        stepLightbox(-1);
      } else if (e.key === "ArrowRight") {
        e.preventDefault();
        stepLightbox(1);
      } else if ((e.key === "g" || e.key === "G") && state.lightbox.mode === "frames") {
        e.preventDefault();
        setShowInnerGuides(!state.showInnerGuides);
      }
      return;
    }
    const tag = e.target?.tagName || "";
    const inField = tag === "INPUT" || tag === "SELECT" || tag === "TEXTAREA" || e.target?.isContentEditable;
    if (!inField && (e.key === "b" || e.key === "B")) {
      e.preventDefault();
      setRawBedOpen(!state.rawBedOpen);
      return;
    }
    if (!inField && (e.key === "g" || e.key === "G")) {
      e.preventDefault();
      setShowInnerGuides(!state.showInnerGuides);
      return;
    }
    if (e.key === "Escape" && (state.activeOp !== null || state.autoScanInterval !== null)) {
      e.preventDefault();
      handleCancelAction();
    }
  });

  const handleGlobalActivity = (e) => {
    if (state.autoScanInterval === null) return;
    const target = e.target;
    if (target && typeof target.closest === "function") {
      if (target.closest("#btn-scan-save, #btn-cancel, #inp-auto-scan, label[for='inp-auto-scan']")) {
        return;
      }
    }
    const now = Date.now();
    if (now - state.lastActivityResetMs >= 350) {
      state.lastActivityResetMs = now;
      resetAutoScanTimer();
    }
  };
  document.addEventListener("pointerdown", handleGlobalActivity, { passive: true });
  document.addEventListener("keydown", handleGlobalActivity, { passive: true });
  document.addEventListener("wheel", handleGlobalActivity, { passive: true });

  el.inpAutoScan.addEventListener("change", () => {
    state.autoScanEnabled = el.inpAutoScan.checked;
    scheduleSaveSettings(0);
    if (state.autoScanEnabled) {
      state.autoScanDismissed = false;
      resetAutoScanTimer();
    } else {
      clearAutoScanTimer();
      if (!state.isScanning && !state.isConnecting) {
        setStatus("Auto fine scan disabled");
      }
    }
  });

  el.inpAutoDelay.addEventListener("input", () => {
    const raw = el.inpAutoDelay.value.trim();
    if (raw === "") return;
    const parsed = Math.round(Number(raw));
    if (Number.isFinite(parsed) && parsed >= 3 && parsed <= 120) {
      state.autoScanDelaySec = parsed;
      scheduleSaveSettings(250);
      if (state.autoScanInterval !== null) {
        resetAutoScanTimer();
      }
    }
  });

  el.inpAutoDelay.addEventListener("change", () => {
    const parsed = Math.round(Number(el.inpAutoDelay.value));
    const clamped = Number.isFinite(parsed) ? Math.max(3, Math.min(120, parsed)) : 10;
    state.autoScanDelaySec = clamped;
    el.inpAutoDelay.value = String(clamped);
    scheduleSaveSettings(0);
    if (state.autoScanInterval !== null) {
      resetAutoScanTimer();
    }
  });

  async function runFineScanAndSave() {
    if (state.isScanning || !state.frames.some((x) => x.enabled)) return;
    clearAutoScanTimer();
    state.isScanning = true;
    state.activeOp = "fine_scan";
    state.cancelling = false;
    setBusyControls(true);
    setStatus("Fine scanning, rectifying, and saving…");
    try {
      const res = await invoke("fine_scan_and_save", {
        frames: state.frames,
        fineDpi: Number(el.fineDpi.value),
        bitDepth: Number(el.bitDepth.value),
        format: el.exportFormat.value,
        outputDir: state.outputDir,
        prefix: el.inpPrefix.value.trim() || "instant",
        mergeStrips: el.inpPassMode.value !== "per_frame",
        passMode: el.inpPassMode.value,
        adjustments: state.adjustments,
        reframe: state.reframe,
      });
      state.prescanScanned = true;
      for (const item of res.saved) {
        if (!item.is_inner) {
          state.savedByFrameId.set(item.frame_id, item);
        }
      }
      state.savedHistory = [...res.saved, ...state.savedHistory];
      setStatus(`Saved ${res.saved.length} scan(s) from ${res.strips_scanned} pass(es) in ${formatDuration(res.elapsed_sec)}`);
      renderGallery();
      if (el.lightboxDialog.open) {
        renderLightbox();
      }
    } catch (err) {
      if (isCancelledError(err)) {
        // Never show partial artifacts and do not immediately re-arm auto-scan after explicit cancel.
        state.autoScanDismissed = true;
        setStatus("Fine scan cancelled — no partial files saved");
      } else {
        setStatus(`Fine scan failed: ${err}`);
      }
    } finally {
      state.isScanning = false;
      state.activeOp = null;
      state.cancelling = false;
      hideProgressBar();
      setBusyControls(false);
    }
  }

  el.btnScanSave.addEventListener("click", runFineScanAndSave);

  init();
})();
