(() => {
  const invoke = window.__TAURI__?.core?.invoke;
  if (!invoke) {
    document.getElementById("status-line").textContent = "Tauri bridge unavailable";
    return;
  }

  const FORMAT_DIMS = {
    polaroid_600: { w: 88.9, h: 107.95, short: "Polaroid 600" },
    polaroid_go: { w: 53.9, h: 66.6, short: "Polaroid Go" },
    instax_mini: { w: 54.0, h: 86.0, short: "Instax Mini" },
    instax_square: { w: 72.0, h: 86.0, short: "Instax Square" },
    instax_wide: { w: 108.0, h: 86.0, short: "Instax Wide" },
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
    outputDir: "",
    drag: null,
    curveDragIdx: null,
    previewTimer: null,
    adjustments: {
      apply_scanner_icc: true,
      auto_levels: true,
      neutralize_white_border: false,
      black_point: 0,
      white_point: 255,
      gamma: 1.22,
      curve_points: [[0, 0], [1, 1]],
      saturation: 0,
    },
    autoScanEnabled: true,
    autoScanDelaySec: 10,
    autoScanRemainingSec: 0,
    autoScanInterval: null,
    autoScanDismissed: false,
    prescanScanned: false,
    isScanning: false,
    activeOp: null,
    cancelling: false,
  };

  const el = {
    status: document.getElementById("status-line"),
    scannerSelect: document.getElementById("scanner-select"),
    btnOpenFile: document.getElementById("btn-open-file"),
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
    uprightPreview: document.getElementById("upright-preview"),
    chinBadge: document.getElementById("chin-badge"),
    inpEnabled: document.getElementById("inp-enabled"),
    inpLabel: document.getElementById("inp-label"),
    inpFormat: document.getElementById("inp-format"),
    btnRotCcw: document.getElementById("btn-rot-ccw"),
    btnRotCw: document.getElementById("btn-rot-cw"),
    btnRot180: document.getElementById("btn-rot-180"),
    inpRot: document.getElementById("inp-rot"),
    rotValue: document.getElementById("rot-value"),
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
    btnResetColor: document.getElementById("btn-reset-color"),
    inpAutoScan: document.getElementById("inp-auto-scan"),
    inpAutoDelay: document.getElementById("inp-auto-delay"),
    gallerySummary: document.getElementById("gallery-summary"),
    savedGallery: document.getElementById("saved-gallery"),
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
    el.btnPrescan.disabled = busy;
    el.btnOpenFile.disabled = busy;
    el.scannerSelect.disabled = busy;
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
    el.btnScanSave.textContent = "Fine Scan & Save";
    el.btnScanSave.classList.remove("countdown-active");
    updateCancelButton();
  }

  function canArmAutoScan() {
    return (
      state.autoScanEnabled &&
      !state.autoScanDismissed &&
      !state.prescanScanned &&
      !state.isScanning &&
      !state.drag &&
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
    state.autoScanRemainingSec = Math.max(3, Math.min(120, Math.round(Number(state.autoScanDelaySec) || 10)));
    updateAutoScanCountdownUI();
    state.autoScanInterval = setInterval(() => {
      if (!canArmAutoScan()) {
        clearAutoScanTimer();
        return;
      }
      state.autoScanRemainingSec -= 1;
      if (state.autoScanRemainingSec <= 0) {
        clearAutoScanTimer();
        runFineScanAndSave();
      } else {
        updateAutoScanCountdownUI();
      }
    }, 1000);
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

  function removeCurvePoint(idx) {
    const pts = state.adjustments.curve_points;
    if (pts.length <= 2 || idx <= 0 || idx >= pts.length - 1) return;
    pts.splice(idx, 1);
    el.inpCurvePreset.value = "custom";
    renderToneCurve();
    schedulePreview(selectedFrame(), 0);
    notifyUserActivity();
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
    el.inpRot.value = f.rotation_deg.toFixed(1);
    el.rotValue.textContent = `${f.rotation_deg.toFixed(1)}°`;
    el.inpW.value = f.width_mm.toFixed(1);
    el.inpH.value = f.height_mm.toFixed(1);
    el.inpTrim.value = f.trim_mm.toFixed(1);
    el.chinBadge.textContent = f.chin_confidence > 0.3 ? `chin ${Math.round(f.chin_confidence * 100)}%` : "";
  }

  function schedulePreview(frame, delayMs = 90) {
    clearTimeout(state.previewTimer);
    if (!frame || !state.prescan) return;
    state.previewTimer = setTimeout(async () => {
      try {
        const url = await invoke("preview_frame", {
          frame,
          adjustments: state.adjustments,
        });
        if (state.selectedId === frame.id) {
          el.uprightPreview.src = url;
        }
      } catch (err) {
        console.warn("preview_frame failed:", err);
      }
    }, delayMs);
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

  function renderUI() {
    const hasPrescan = Boolean(state.prescan);
    el.btnRedetect.disabled = !hasPrescan;
    el.btnAddFrame.disabled = !hasPrescan;
    const f = selectedFrame();
    el.btnDeleteFrame.disabled = !f;
    el.btnScanSave.disabled = !state.frames.some((x) => x.enabled);

    renderOverlay();
    renderFrameList();
    refreshScanEstimate();

    if (f) {
      el.inspectorEmpty.hidden = true;
      el.inspectorBody.hidden = false;
      syncInspectorFields(f);
      schedulePreview(f, 0);
    } else {
      el.inspectorEmpty.hidden = false;
      el.inspectorBody.hidden = true;
      el.uprightPreview.removeAttribute("src");
    }
  }

  function updateOutputDirLabel(path) {
    state.outputDir = path;
    const parts = path.split(/[/\\]/).filter(Boolean);
    el.outputDirLabel.textContent = parts.length >= 2 ? `…/${parts.slice(-2).join("/")}` : path;
    el.btnChooseDir.title = path;
  }

  async function init() {
    syncColorControls();
    if (window.__TAURI__?.event?.listen) {
      try {
        await window.__TAURI__.event.listen("scan-progress", (evt) => {
          if (state.isScanning && !state.cancelling) {
            updateProgressUI(evt.payload);
          }
        });
      } catch (err) {
        console.warn("scan-progress listener unavailable:", err);
      }
    }
    try {
      const [scanners, defaultDir] = await Promise.all([
        invoke("list_scanners"),
        invoke("get_default_output_dir"),
      ]);
      state.scanners = scanners;
      updateOutputDirLabel(defaultDir);

      el.scannerSelect.innerHTML = "";
      for (const s of scanners) {
        const opt = document.createElement("option");
        opt.value = s.id;
        opt.textContent = s.available ? s.name : `${s.name} (offline)`;
        el.scannerSelect.appendChild(opt);
      }

      const firstReady = scanners.find((s) => s.available);
      if (firstReady) {
        el.scannerSelect.value = firstReady.id;
        state.caps = await invoke("connect_scanner", { id: firstReady.id });
        setStatus(`Connected: ${state.caps.name}`);
      }
    } catch (err) {
      setStatus(`Init error: ${err}`);
    }
  }

  el.scannerSelect.addEventListener("change", async () => {
    const id = el.scannerSelect.value;
    clearAutoScanTimer();
    state.prescanScanned = false;
    state.autoScanDismissed = false;
    setStatus(`Connecting to ${id}…`);
    try {
      state.caps = await invoke("connect_scanner", { id });
      state.prescan = null;
      state.frames = [];
      state.selectedId = null;
      el.bedStage.hidden = true;
      el.emptyState.hidden = false;
      el.bedMeta.textContent = "No prescan yet";
      setStatus(`Connected: ${state.caps.name}`);
      renderUI();
    } catch (err) {
      setStatus(`Connect failed: ${err}`);
    }
  });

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

      el.prescanImg.src = resp.image_data_url;
      el.emptyState.hidden = true;
      el.bedStage.hidden = false;
      const bgLabel = resp.detected_background === "dark_backing" ? "dark backing" : "white lid";
      el.bedMeta.textContent = `${resp.bed_width_mm.toFixed(0)} × ${resp.bed_height_mm.toFixed(0)} mm · ${resp.dpi.toFixed(0)} DPI · ${bgLabel}`;
      setStatus(`Detected ${resp.frames.length} instant frame(s)`);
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
        resetAutoScanTimer();
      }
    }
  }

  el.btnPrescan.addEventListener("click", runPrescan);

  el.btnRedetect.addEventListener("click", async () => {
    try {
      const frames = await invoke("redetect_frames", { backgroundMode: el.bgMode.value });
      state.frames = frames;
      state.selectedId = frames[0]?.id || null;
      setStatus(`Re-detected ${frames.length} frame(s)`);
      renderUI();
      notifyUserActivity();
    } catch (err) {
      setStatus(`Re-detect failed: ${err}`);
    }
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
      trim_mm: 0,
      enabled: true,
      confidence: 1.0,
      chin_confidence: 1.0,
    };
    state.frames.push(frame);
    state.selectedId = frame.id;
    renderUI();
    notifyUserActivity();
  });

  el.btnDeleteFrame.addEventListener("click", () => {
    if (!state.selectedId) return;
    state.frames = state.frames.filter((f) => f.id !== state.selectedId);
    state.selectedId = state.frames[0]?.id || null;
    renderUI();
    notifyUserActivity();
  });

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

  el.inpFormat.addEventListener("change", () => {
    const f = selectedFrame();
    if (!f) return;
    f.format = el.inpFormat.value;
    const spec = FORMAT_DIMS[f.format];
    if (spec && f.format !== "custom") {
      f.width_mm = spec.w;
      f.height_mm = spec.h;
    }
    renderUI();
    notifyUserActivity();
  });

  function rotateSelected(delta) {
    const f = selectedFrame();
    if (!f) return;
    f.rotation_deg = normAngle(f.rotation_deg + delta);
    renderUI();
    notifyUserActivity();
  }
  el.btnRotCcw.addEventListener("click", () => rotateSelected(-90));
  el.btnRotCw.addEventListener("click", () => rotateSelected(90));
  el.btnRot180.addEventListener("click", () => rotateSelected(180));

  el.inpRot.addEventListener("input", () => {
    const f = selectedFrame();
    if (!f) return;
    f.rotation_deg = Number(el.inpRot.value);
    el.rotValue.textContent = `${f.rotation_deg.toFixed(1)}°`;
    renderOverlay();
    schedulePreview(f);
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
        schedulePreview(f);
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
    schedulePreview(selectedFrame(), 0);
    notifyUserActivity();
  });

  el.inpAutoLevels.addEventListener("change", () => {
    state.adjustments.auto_levels = el.inpAutoLevels.checked;
    el.inpNeutralizeBorder.disabled = !state.adjustments.auto_levels;
    schedulePreview(selectedFrame(), 0);
    notifyUserActivity();
  });

  el.inpNeutralizeBorder.addEventListener("change", () => {
    state.adjustments.neutralize_white_border = el.inpNeutralizeBorder.checked;
    schedulePreview(selectedFrame(), 0);
    notifyUserActivity();
  });

  el.inpCurvePreset.addEventListener("change", () => {
    const preset = CURVE_PRESETS[el.inpCurvePreset.value];
    if (!preset) return;
    state.adjustments.gamma = preset.gamma;
    state.adjustments.curve_points = clonePoints(preset.points);
    syncColorControls();
    schedulePreview(selectedFrame(), 0);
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
    schedulePreview(selectedFrame());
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
    schedulePreview(selectedFrame());
  });

  function endCurveDrag() {
    if (state.curveDragIdx !== null) {
      state.curveDragIdx = null;
      renderToneCurve();
      schedulePreview(selectedFrame(), 0);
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
    schedulePreview(selectedFrame());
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
    schedulePreview(selectedFrame());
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
    schedulePreview(selectedFrame());
    notifyUserActivity();
  });

  el.inpSaturation.addEventListener("input", () => {
    state.adjustments.saturation = Number(el.inpSaturation.value);
    el.saturationValue.textContent = formatSigned(state.adjustments.saturation);
    schedulePreview(selectedFrame());
    notifyUserActivity();
  });

  el.btnResetColor.addEventListener("click", () => {
    state.adjustments.apply_scanner_icc = true;
    state.adjustments.auto_levels = true;
    state.adjustments.neutralize_white_border = false;
    state.adjustments.black_point = 0;
    state.adjustments.white_point = 255;
    state.adjustments.gamma = 1.22;
    state.adjustments.curve_points = [[0, 0], [1, 1]];
    state.adjustments.saturation = 0;
    el.inpCurvePreset.value = "epson_photo";
    syncColorControls();
    schedulePreview(selectedFrame(), 0);
    notifyUserActivity();
  });

  for (const ctrl of [el.fineDpi, el.bitDepth, el.exportFormat, el.inpPassMode, el.inpPrefix]) {
    ctrl.addEventListener("change", () => {
      if (ctrl === el.fineDpi || ctrl === el.inpPassMode) {
        refreshScanEstimate();
      }
      notifyUserActivity();
    });
  }
  el.inpPrefix.addEventListener("input", notifyUserActivity);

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

  el.btnCancel.addEventListener("click", handleCancelAction);
  document.addEventListener("keydown", (e) => {
    if (e.key === "Escape" && (state.activeOp !== null || state.autoScanInterval !== null)) {
      e.preventDefault();
      handleCancelAction();
    }
  });

  el.inpAutoScan.addEventListener("change", () => {
    state.autoScanEnabled = el.inpAutoScan.checked;
    if (state.autoScanEnabled) {
      state.autoScanDismissed = false;
      resetAutoScanTimer();
    } else {
      clearAutoScanTimer();
    }
  });

  for (const evt of ["input", "change"]) {
    el.inpAutoDelay.addEventListener(evt, () => {
      const parsed = Math.round(Number(el.inpAutoDelay.value));
      if (Number.isFinite(parsed)) {
        state.autoScanDelaySec = Math.max(3, Math.min(120, parsed));
        if (state.autoScanInterval !== null) {
          resetAutoScanTimer();
        }
      }
    });
  }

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
      });
      state.prescanScanned = true;
      setStatus(`Saved ${res.saved.length} scan(s) from ${res.strips_scanned} pass(es) in ${formatDuration(res.elapsed_sec)}`);
      el.gallerySummary.textContent = `${res.saved.length} saved · ${res.strips_scanned} strip pass(es)`;
      el.savedGallery.innerHTML = "";
      for (const item of res.saved) {
        const card = document.createElement("div");
        card.className = "saved-card";
        card.innerHTML = `
          <img src="${item.thumb_data_url}" alt="${item.label}" />
          <div class="saved-meta">
            <strong>${item.label}</strong>
            <span>${item.width} × ${item.height} px · ${Math.round(item.dpi)} DPI</span>
            <span title="${item.path}">${item.path.split(/[/\\]/).pop()}</span>
          </div>
        `;
        el.savedGallery.appendChild(card);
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
