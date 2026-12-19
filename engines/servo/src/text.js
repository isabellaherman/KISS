// Runs in the page before a frame is sent, in text mode: finds the text that
// is visible in the viewport and where it sits on the cell grid. The page is
// laid out with the KISS Cell font, so every character is exactly one cell
// wide (CW x CH CSS pixels) and is not painted at all.
//
// Returns a flat array: [scrollY, state, milliseconds, then col, row, rgb,
// bold, text for each run]. `state` is 1, or 0 when the cell font is not in
// effect, or -1 when nothing changed since the last call (no runs follow).
(() => {
  const CW = __CW__, CH = __CH__, FORCE = __FORCE__;
  const W = innerWidth, H = innerHeight;
  const started = performance.now();
  const out = [window.scrollY, 1, 0];
  if (!document.body) return out;

  // Text can change without a single pixel changing (it is not painted), so
  // the page itself has to say when it did.
  const key = Symbol.for('kiss.text');
  let state = window[key];
  if (!state) {
    state = { dirty: true, scroll: -1, cell: '' };
    Object.defineProperty(window, key, { value: state });
    const mark = () => { state.dirty = true; };
    state.observer = new MutationObserver(mark);
    state.observer.observe(document, { subtree: true, childList: true, characterData: true, attributes: true });
    for (const type of ['input', 'change', 'focusin', 'focusout', 'load', 'transitionend', 'animationend']) {
      document.addEventListener(type, mark, true);
    }
  }
  const cell = CW + 'x' + CH + 'x' + W + 'x' + H;
  if (!FORCE && !state.dirty && state.scroll === window.scrollY && state.cell === cell) {
    out[1] = -1;
    return out;
  }
  state.dirty = false;
  state.scroll = window.scrollY;
  state.cell = cell;

  const styles = new Map();
  const styleOf = (el) => {
    let s = styles.get(el);
    if (!s) {
      const cs = getComputedStyle(el);
      let rgb = 0, alpha = 1;
      const m = /^rgba?\(([^)]+)\)/.exec(cs.color);
      if (m) {
        const p = m[1].split(/[\s,\/]+/).map(parseFloat);
        rgb = (Math.round(p[0]) << 16) | (Math.round(p[1]) << 8) | Math.round(p[2]);
        if (p.length > 3 && !isNaN(p[3])) alpha = p[3];
      }
      s = {
        hidden: cs.visibility !== 'visible' || alpha < 0.05 || cs.opacity === '0',
        rgb,
        bold: (parseInt(cs.fontWeight, 10) || 400) >= 600 ? 1 : 0,
        transform: cs.textTransform,
      };
      styles.set(el, s);
    }
    return s;
  };

  // The element a hit test finds at a point must be related to the one that
  // owns the text, or the text is covered or clipped away.
  const shows = (el, x, y) => {
    if (x < 0 || y < 0 || x >= W || y >= H) return false;
    const hit = document.elementFromPoint(x, y);
    return !!hit && (hit === el || el.contains(hit) || hit.contains(el));
  };
  // Text at `left`,`top` (CSS pixels) that is `cells` cells long.
  const put = (el, s, text, cells, left, top, height) => {
    const y = top + height / 2;
    if (!text.trim() || y < 0 || y >= H || left >= W || left + cells * CW <= 0) return;
    if (!shows(el, left + CW / 2, y) && !shows(el, left + (cells - 0.5) * CW, y) && !shows(el, left + cells * CW / 2, y)) return;
    out.push(Math.round(left / CW), Math.floor(y / CH), s.rgb, s.bold, text);
  };

  // Cells a character takes in the KISS Cell font (see tools/make_cell_font.py).
  const ZERO = /[\p{Mn}\p{Me}\p{Cf}]/u;
  const WIDE = /[\u1100-\u115F\u2E80-\u303E\u3041-\u33FF\u3400-\u4DBF\u4E00-\u9FFF\uA000-\uA4CF\uAC00-\uD7A3\uF900-\uFAFF\uFE30-\uFE4F\uFF00-\uFF60\uFFE0-\uFFE6\u{1F300}-\u{1F64F}\u{1F900}-\u{1F9FF}\u{20000}-\u{3FFFD}]/u;
  const PLAIN = /^[\x20-\x7e]*$/;
  const width = (ch) => (ch === '\t' ? 8 : ZERO.test(ch) ? 0 : WIDE.test(ch) ? 2 : 1);

  // Servo reports one box per line of a text node, not where each word is.
  // Every character is a whole number of cells, so the text can be dealt out
  // to the lines by counting. Returns the pieces and how badly they fit:
  // the characters left over plus the cells left empty.
  const deal = (chars, boxes, pre, skipFirst) => {
    const pieces = [];
    let at = skipFirst ? 1 : 0, misfit = 0;
    for (let i = 0; i < boxes.length; i++) {
      // White space at a line break is not drawn (a line feed in preformatted text).
      if (i > 0 && at < chars.length && (pre ? chars[at] === '\n' : chars[at] === ' ')) at++;
      let room = Math.round(boxes[i].width / CW), text = '';
      while (at < chars.length && room > 0) {
        const ch = chars[at];
        if (ch === '\n') break;
        const w = width(ch);
        if (w > room) break;
        text += ch === '\t' ? ' '.repeat(w) : ch;
        room -= w;
        at++;
      }
      // Marks and joiners that follow belong to the character before them.
      while (at < chars.length && width(chars[at]) === 0) text += chars[at++];
      pieces.push(text);
      misfit += room;
    }
    return { pieces, misfit: misfit + chars.length - at };
  };

  // Servo 0.9 has no way to ask where a piece of text is: ranges and text
  // nodes have no geometry. An inline element does, one box per line. So,
  // within this one task, each text node on screen is wrapped in an inline
  // element, measured, and put back; the page never runs while they are in.
  const walker = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT);
  const skip = { SCRIPT: 1, STYLE: 1, NOSCRIPT: 1, TEMPLATE: 1, TEXTAREA: 1, OPTION: 1, SELECT: 1, TITLE: 1 };
  const areas = new Map();
  const items = [];
  for (let node = walker.nextNode(); node; node = walker.nextNode()) {
    const el = node.parentElement;
    if (!el || skip[el.tagName] || !/\S/.test(node.data)) continue;
    let area = areas.get(el);
    if (!area) {
      area = el.getBoundingClientRect();
      areas.set(el, area);
    }
    const empty = area.width === 0 && area.height === 0;
    if (!empty && (area.bottom <= 0 || area.top >= H || area.right <= 0 || area.left >= W)) continue;
    items.push({ node, el });
  }

  const selection = window.getSelection();
  const kept = selection && selection.rangeCount
    ? [selection.anchorNode, selection.anchorOffset, selection.focusNode, selection.focusOffset]
    : null;
  // Two wrappers: where the text was a flex or grid item the outer one takes
  // that place and becomes a block, and the inner one is still an inline box.
  const neutral = 'all:unset!important;display:inline!important';
  for (const item of items) {
    const outer = document.createElement('kiss-t'), inner = document.createElement('kiss-t');
    outer.style.cssText = inner.style.cssText = neutral;
    outer.appendChild(inner);
    item.node.parentNode.insertBefore(outer, item.node);
    inner.appendChild(item.node);
    item.outer = outer;
    item.inner = inner;
  }
  for (const item of items) {
    item.boxes = Array.from(item.inner.getClientRects()).filter((b) => b.width > 0);
  }
  for (const item of items) {
    item.outer.parentNode.insertBefore(item.node, item.outer);
    item.outer.remove();
  }
  if (kept && kept[0] && kept[2] && (selection.anchorNode !== kept[0] || selection.anchorOffset !== kept[1])) {
    try { selection.setBaseAndExtent(kept[0], kept[1], kept[2], kept[3]); } catch (e) {}
  }
  // None of that is news.
  state.observer.takeRecords();

  const pres = new Map();
  let checked = 0;
  for (const { node, el, boxes } of items) {
    if (!boxes.length) continue;
    let data = node.data;
    let pre = pres.get(el);
    if (pre === undefined) {
      pre = /^(pre|pre-wrap|break-spaces)$/.test(getComputedStyle(el).whiteSpace || '');
      pres.set(el, pre);
    }
    if (!pre) data = data.replace(/[ \t\n\r\f]+/g, ' ');
    data = data.replace(/\u00a0/g, ' ');
    // Is the cell font in effect? Plain text in one box must measure exactly
    // its length. (A page's Content-Security-Policy can refuse the font.)
    if (checked < 3 && out[1] && boxes.length === 1 && PLAIN.test(data) && data.trim().length >= 4) {
      const cells = boxes[0].width / CW;
      if (Math.abs(cells - Math.round(cells)) > 0.1 || Math.round(cells) < data.trim().length || Math.round(cells) > data.length) out[1] = 0;
      checked++;
    }
    if (!boxes.some((b) => b.bottom > 0 && b.top < H && b.right > 0 && b.left < W)) continue;
    const s = styleOf(el);
    if (s.hidden) continue;
    if (s.transform === 'uppercase') data = data.toUpperCase();
    else if (s.transform === 'lowercase') data = data.toLowerCase();
    const chars = Array.from(data);
    // A leading space is drawn or not depending on what came before this
    // node (nothing, at the start of a line): take the reading that fits.
    let dealt = deal(chars, boxes, pre, false);
    if (dealt.misfit > 0 && chars[0] === ' ') {
      const other = deal(chars, boxes, pre, true);
      if (other.misfit < dealt.misfit) dealt = other;
    }
    boxes.forEach((b, i) => put(el, s, dealt.pieces[i], Math.round(b.width / CW), b.left, b.top, b.height));
  }

  // Form fields keep their text outside the document's text nodes.
  for (const el of document.querySelectorAll('input, textarea, select')) {
    const type = (el.type || '').toLowerCase();
    if (['hidden', 'checkbox', 'radio', 'file', 'range', 'color', 'image'].includes(type)) continue;
    const r = el.getBoundingClientRect();
    if (r.bottom <= 0 || r.top >= H || r.right <= 0 || r.left >= W || r.width < CW) continue;
    const s = styleOf(el);
    if (s.hidden) continue;
    let value = el.tagName === 'SELECT' ? ((el.options[el.selectedIndex] || {}).text || '') : (el.value || '');
    let rgb = s.rgb;
    if (type === 'password') value = '•'.repeat(value.length);
    if (!value && el.placeholder) {
      value = el.placeholder;
      rgb = 0x888888;
    }
    if (!value) continue;
    const cs = getComputedStyle(el);
    const padLeft = (parseFloat(cs.paddingLeft) || 0) + (parseFloat(cs.borderLeftWidth) || 0);
    const padRight = (parseFloat(cs.paddingRight) || 0) + (parseFloat(cs.borderRightWidth) || 0);
    const padTop = (parseFloat(cs.paddingTop) || 0) + (parseFloat(cs.borderTopWidth) || 0);
    const room = Math.max(1, Math.floor((r.width - padLeft - padRight) / CW));
    const button = ['submit', 'button', 'reset'].includes(type);
    const lines = el.tagName === 'TEXTAREA' ? value.split('\n') : [value.replace(/\s+/g, ' ')];
    lines.forEach((line, i) => {
      // While typing, the end of a long value is what matters.
      const shown = line.length > room ? (document.activeElement === el ? line.slice(-room) : line.slice(0, room)) : line;
      if (!shown.trim()) return;
      const left = button ? r.left + (r.width - shown.length * CW) / 2 : r.left + padLeft;
      const top = el.tagName === 'TEXTAREA' ? r.top + padTop + i * CH : r.top + (r.height - CH) / 2;
      if (top + CH > r.bottom + 1) return;
      put(el, { rgb, bold: s.bold }, shown, shown.length, left, top, CH);
    });
  }

  // List markers are generated content, not text nodes.
  for (const el of document.querySelectorAll('li')) {
    const r = el.getBoundingClientRect();
    if (r.bottom <= 0 || r.top >= H || r.height === 0) continue;
    const cs = getComputedStyle(el);
    if (cs.display !== 'list-item' || cs.listStyleType === 'none' || cs.visibility !== 'visible') continue;
    let marker = '•';
    if (!['disc', 'circle', 'square'].includes(cs.listStyleType)) {
      const list = el.parentElement;
      let n = (list && parseInt(list.getAttribute('start'), 10)) || 1;
      for (let prev = el.previousElementSibling; prev; prev = prev.previousElementSibling) if (prev.tagName === 'LI') n++;
      marker = n + '.';
    }
    const padTop = (parseFloat(cs.paddingTop) || 0) + (parseFloat(cs.borderTopWidth) || 0);
    const left = r.left + (parseFloat(cs.paddingLeft) || 0) - (marker.length + 1) * CW;
    const s = styleOf(el);
    const y = r.top + padTop + CH / 2;
    if (s.hidden || left < 0 || y < 0 || y >= H) continue;
    out.push(Math.round(left / CW), Math.floor(y / CH), s.rgb, s.bold, marker);
  }
  out[2] = performance.now() - started;
  return out;
})()
