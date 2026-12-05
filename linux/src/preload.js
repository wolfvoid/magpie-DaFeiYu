// Injected at document start by the native host (see bridge.rs).
//
// It provides the same `window.pet` surface that `src/preload.cjs` exposes
// inside Electron, so `src/pet.mjs`, `src/panel.js` and the shared CSS run
// unchanged. Everything Linux specific lives here:
//   * screenX/screenY, which a layer-shell surface does not report usefully
//   * drag deltas and their timestamps (layer-shell moves by margins)
//   * the click-through input region, computed from what is actually drawn
//   * a DOM menu, because a layer surface with KeyboardMode::None cannot pop up
//     a native GTK menu
(() => {
  'use strict';

  const handler = window.webkit && window.webkit.messageHandlers && window.webkit.messageHandlers.pet;
  const post = message => {
    if (!handler) return;
    try { handler.postMessage(message); } catch (error) { /* page is going away */ }
  };

  const listeners = new Map();
  const queue = [];
  const snapshotWaiters = [];
  const quotaWaiters = [];
  let snapshot = null;
  let lastQuota = null;
  let origin = { x: 0, y: 0 };
  let dragging = false;
  let dragPointer = null;
  let lastRects = '';
  let menuElement = null;

  const emit = (channel, payload) => {
    if (channel === 'menu') {
      if (payload) openMenu(payload);
      else closeMenu();
      return;
    }
    if (channel === 'origin' && payload) {
      origin = { x: Number(payload.x) || 0, y: Number(payload.y) || 0 };
      return;
    }
    if (channel === 'snapshot' && payload) {
      snapshot = payload;
      while (snapshotWaiters.length) snapshotWaiters.shift()(payload);
    }
    if (channel === 'quota' && payload) {
      lastQuota = payload;
      while (quotaWaiters.length) quotaWaiters.shift()(payload);
    }
    const callbacks = listeners.get(channel);
    if (!callbacks || callbacks.length === 0) {
      queue.push([channel, payload]);
      return;
    }
    for (const callback of callbacks.slice()) {
      try { callback(payload); } catch (error) { console.error(error); }
    }
  };

  window.__petBridge = { emit };

  const on = (channel, callback) => {
    if (!['snapshot', 'activity', 'quota', 'play', 'cursor', 'settings'].includes(channel)) return;
    if (!listeners.has(channel)) listeners.set(channel, []);
    listeners.get(channel).push(callback);
    // Replay anything that arrived before this listener existed.
    for (let index = queue.length - 1; index >= 0; index--) {
      if (queue[index][0] !== channel) continue;
      const [, payload] = queue.splice(index, 1)[0];
      try { callback(payload); } catch (error) { console.error(error); }
    }
  };

  const waitFor = (waiters, current) => new Promise(resolve => {
    if (current) { resolve(current); return; }
    waiters.push(resolve);
  });

  const api = {
    getSnapshot: () => waitFor(snapshotWaiters, snapshot),
    play: name => post({ t: 'play', name }),
    menu: () => post({ t: 'menu' }),
    panel: () => post({ t: 'panel' }),
    refreshQuota: () => {
      post({ t: 'quota-refresh' });
      return waitFor(quotaWaiters, null);
    },
    setting: (key, value) => post({ t: 'setting', key, value }),
    // The shim already tracks the gesture; `pet.mjs` only announces its own
    // state change, so keep this idempotent.
    drag: phase => {
      if (phase === 'start' && dragPointer) beginDrag({ x: dragPointer.startX, y: dragPointer.startY });
      if (phase !== 'start' && dragging) {
        dragging = false;
        post({ t: 'drag-end', t: performance.now() });
      }
    },
    // The input region already decided where the pointer can land, so there is
    // nothing to toggle per hover the way Electron has to.
    interactive: () => {},
    openMagpie: () => post({ t: 'open-magpie' }),
    openRepository: () => post({ t: 'open-repository' }),
    resize: height => post({ t: 'resize', height: Number(height) || 0 }),
    on,
  };
  window.pet = api;

  // A layer-shell surface reports no meaningful screen position for pointer
  // events. `src/pet.mjs` uses screenX/screenY for drag deltas, so make them the
  // viewport position shifted by the window origin.
  for (const prototype of [window.MouseEvent && MouseEvent.prototype, window.PointerEvent && PointerEvent.prototype]) {
    if (!prototype) continue;
    try {
      Object.defineProperty(prototype, 'screenX', {
        configurable: true,
        get() { return (this.clientX || 0) + origin.x; },
      });
      Object.defineProperty(prototype, 'screenY', {
        configurable: true,
        get() { return (this.clientY || 0) + origin.y; },
      });
    } catch (error) { /* the shim below still tracks drags */ }
  }

  const DRAG_THRESHOLD = 5;

  const beginDrag = start => {
    if (dragging) return;
    dragging = true;
    post({ t: 'drag-start', x: start.x, y: start.y });
  };

  window.addEventListener('pointerdown', event => {
    if (event.button !== 0) return;
    dragPointer = { startX: event.clientX, startY: event.clientY, x: event.clientX, y: event.clientY };
    dragging = false;
  }, true);

  window.addEventListener('pointermove', event => {
    if (!dragPointer) return;
    if (!dragging) {
      if (Math.hypot(event.clientX - dragPointer.startX, event.clientY - dragPointer.startY) <= DRAG_THRESHOLD) return;
      beginDrag({ x: dragPointer.startX, y: dragPointer.startY });
    }
    const dx = event.clientX - dragPointer.x;
    const dy = event.clientY - dragPointer.y;
    if (!dx && !dy) return;
    dragPointer.x = event.clientX;
    dragPointer.y = event.clientY;
    post({ t: 'drag-move', dx, dy, t: performance.now() });
  }, true);

  window.addEventListener('pointerup', () => {
    dragPointer = null;
    if (!dragging) return;
    dragging = false;
    post({ t: 'drag-end', t: performance.now() });
  }, true);

  // ---- click-through input region -------------------------------------------

  const hitCanvas = document.createElement('canvas');
  hitCanvas.width = 96;
  hitCanvas.height = 54;
  const hitContext = hitCanvas.getContext('2d', { willReadFrequently: true });

  const visibleVideo = () => [...document.querySelectorAll('video')].find(video => video.style.opacity === '1');

  function silhouetteRects() {
    const stage = document.querySelector('#stage');
    const video = visibleVideo();
    if (!stage || !video || video.readyState < 2) return [];
    const bounds = stage.getBoundingClientRect();
    if (!bounds.width || !bounds.height) return [];
    let pixels;
    try {
      hitContext.clearRect(0, 0, hitCanvas.width, hitCanvas.height);
      hitContext.drawImage(video, 0, 0, hitCanvas.width, hitCanvas.height);
      pixels = hitContext.getImageData(0, 0, hitCanvas.width, hitCanvas.height).data;
    } catch (error) {
      return [[bounds.left, bounds.top, bounds.width, bounds.height]];
    }
    const bands = 18;
    const rowsPerBand = Math.max(1, Math.floor(hitCanvas.height / bands));
    const rects = [];
    for (let band = 0; band < bands; band++) {
      const startRow = band * rowsPerBand;
      const endRow = band === bands - 1 ? hitCanvas.height : startRow + rowsPerBand;
      let minX = hitCanvas.width;
      let maxX = -1;
      for (let row = startRow; row < endRow; row++) {
        for (let column = 0; column < hitCanvas.width; column++) {
          if (pixels[(row * hitCanvas.width + column) * 4 + 3] < 24) continue;
          if (column < minX) minX = column;
          if (column > maxX) maxX = column;
        }
      }
      if (maxX < 0) continue;
      const scaleX = bounds.width / hitCanvas.width;
      const scaleY = bounds.height / hitCanvas.height;
      rects.push([
        bounds.left + minX * scaleX,
        bounds.top + startRow * scaleY,
        (maxX - minX + 1) * scaleX,
        (endRow - startRow) * scaleY,
      ]);
    }
    return rects;
  }

  function inputRects() {
    const rects = [];
    // `.interactive` marks everything `pet.mjs` treats as clickable.
    for (const element of document.querySelectorAll('.interactive')) {
      const bounds = element.getBoundingClientRect();
      if (bounds.width > 1 && bounds.height > 1) rects.push([bounds.left, bounds.top, bounds.width, bounds.height]);
    }
    rects.push(...silhouetteRects());
    if (menuElement) {
      const bounds = menuElement.getBoundingClientRect();
      rects.push([bounds.left, bounds.top, bounds.width, bounds.height]);
    }
    return rects;
  }

  function publishRects() {
    const rects = inputRects();
    const serialized = JSON.stringify(rects.map(rect => rect.map(value => Math.round(value * 10) / 10)));
    if (serialized === lastRects) return;
    lastRects = serialized;
    post({ t: 'rects', rects });
  }

  // ---- DOM menu --------------------------------------------------------------

  const MENU_STYLE = `
  #pet-menu { position: fixed; inset: 0; z-index: 2147483000; }
  #pet-menu-list { position: absolute; right: 8px; bottom: 8px; min-width: 208px; max-height: 70vh;
    overflow-y: auto; padding: 6px; border-radius: 16px; background: rgba(248, 251, 255, .98);
    border: 1px solid #d5e1f3; box-shadow: 0 10px 30px #243f6530; font: 13px/1.35 -apple-system,
    BlinkMacSystemFont, 'PingFang SC', sans-serif; color: #345881; }
  #pet-menu-list .pet-menu-item { display: flex; align-items: center; justify-content: space-between;
    gap: 10px; padding: 6px 10px; border-radius: 10px; cursor: pointer; }
  #pet-menu-list .pet-menu-item:hover { background: #e6efff; }
  #pet-menu-list .pet-menu-item[data-kind="header"] { color: #7186a3; font-size: 11px; cursor: default; }
  #pet-menu-list .pet-menu-item[data-kind="header"]:hover { background: transparent; }
  #pet-menu-list .pet-menu-item[data-kind="separator"] { height: 1px; margin: 4px 6px; padding: 0;
    background: #e2ead6; cursor: default; }
  #pet-menu-list .pet-menu-check { width: 14px; text-align: center; color: #2469ba; }
  `;

  function closeMenu() {
    if (!menuElement) return;
    menuElement.remove();
    menuElement = null;
    publishRects();
  }

  // `pet.html` ships `style-src 'self'`, so an inline <style> element is
  // rejected by its CSP. A constructed stylesheet goes through CSSOM instead
  // and is not affected.
  function installMenuStyle() {
    if (window.__petMenuStyleInstalled) return;
    window.__petMenuStyleInstalled = true;
    try {
      const sheet = new CSSStyleSheet();
      sheet.replaceSync(MENU_STYLE);
      document.adoptedStyleSheets = [...document.adoptedStyleSheets, sheet];
    } catch (error) {
      const style = document.createElement('style');
      style.textContent = MENU_STYLE;
      document.head.append(style);
    }
  }

  function openMenu(spec) {
    closeMenu();
    installMenuStyle();
    const overlay = document.createElement('div');
    overlay.id = 'pet-menu';
    const list = document.createElement('div');
    list.id = 'pet-menu-list';
    for (const item of spec.items || []) {
      const row = document.createElement('div');
      row.className = 'pet-menu-item';
      row.dataset.kind = item.kind || 'action';
      if (item.kind === 'separator') {
        list.append(row);
        continue;
      }
      const label = document.createElement('span');
      label.textContent = item.label || '';
      row.append(label);
      if (item.kind === 'check') {
        const check = document.createElement('span');
        check.className = 'pet-menu-check';
        check.textContent = item.checked ? '✓' : '';
        row.append(check);
      }
      if (item.id && item.kind !== 'header') {
        row.addEventListener('click', event => {
          event.stopPropagation();
          closeMenu();
          post({ t: 'menu-action', id: item.id });
        });
      }
      list.append(row);
    }
    overlay.append(list);
    overlay.addEventListener('pointerdown', event => {
      if (event.target === overlay) closeMenu();
    });
    document.body.append(overlay);
    menuElement = overlay;
    publishRects();
  }

  window.addEventListener('keydown', event => {
    if (event.key !== 'Escape') return;
    if (menuElement) { closeMenu(); return; }
    // The panel has no window decoration, so Escape is how it closes.
    if (document.querySelector('#quota')) post({ t: 'panel-close' });
  }, true);

  window.__petBridge.menu = openMenu;
  window.__petBridge.closeMenu = closeMenu;

  window.__petBridge.origin = value => {
    if (!value) return;
    origin = { x: Number(value.x) || 0, y: Number(value.y) || 0 };
  };

  setInterval(publishRects, 400);
  document.addEventListener('DOMContentLoaded', () => {
    publishRects();
    post({ t: 'ready' });
  });
  // The page may already be parsed when this runs late; tell the host anyway.
  if (document.readyState !== 'loading') {
    publishRects();
    post({ t: 'ready' });
  }
})();
