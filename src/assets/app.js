// The text a search looks in: what is shown, and the full address of links.
function searchText(el) {
  const links = [...el.querySelectorAll('.ext[title]')].map(a => a.title);
  return [el.textContent, ...links].join(' ').toLowerCase();
}

function initColumns(root) {
root.querySelectorAll('.col').forEach(col => {
  const filter = col.querySelector('input.filter');
  if (filter) filter.addEventListener('input', () => {
    const q = filter.value.trim().toLowerCase();
    const items = [...col.querySelectorAll('li.item')];
    items.forEach(li => { li.hidden = q !== '' && !searchText(li).includes(q); });
    filteredCount(col.querySelector('.col-head .pill'), q, items);
  });
});
}

// Filter boxes open from their search icon, and close when left empty or on Escape.
function initSearch(root) {
  root.querySelectorAll('button.search-btn').forEach(btn => {
    const box = btn.closest('.tcard, .col');
    const input = box && box.querySelector('input.tfilter, input.filter');
    if (!input) return;
    const show = on => {
      input.hidden = !on;
      btn.setAttribute('aria-expanded', String(on));
    };
    const sync = () => btn.classList.toggle('active', input.value.trim() !== '');
    btn.addEventListener('click', () => {
      if (input.hidden) { show(true); input.focus(); }
      else if (input.value === '') show(false);
      else input.focus();
    });
    input.addEventListener('input', sync);
    input.addEventListener('blur', () => { if (input.value.trim() === '') show(false); });
    input.addEventListener('keydown', e => {
      if (e.key !== 'Escape') return;
      e.preventDefault();
      e.stopPropagation(); // do not close a modal around it
      input.value = '';
      input.dispatchEvent(new Event('input'));
      show(false);
      btn.focus();
    });
  });
}

// Boards: drag a card to another column to change its value. The card moves
// at once; on failure the page reloads to show the real state.
function initBoards(root) {
  root.querySelectorAll('.board[data-set]').forEach(board => {
    let dragged = null;
    // Card counts and totals of every column, after a move.
    const counts = () => board.querySelectorAll('.board-col').forEach(col => {
      const cards = [...col.querySelectorAll('li.board-card')];
      col.querySelector('.board-head .pill').textContent = cards.length;
      col.querySelectorAll('.board-totals [data-k]').forEach(t => {
        const cells = cards.map(li => li.querySelector(`.tv[data-k="${t.dataset.k}"]`)).filter(Boolean)
          .map(e => ({ raw: e.dataset.raw, html: e.innerHTML }));
        computeTotal(t.querySelector('.total'), cells);
      });
    });
    board.addEventListener('dragstart', e => {
      const card = e.target.closest && e.target.closest('li.board-card[draggable=true]');
      if (!card) return;
      dragged = card;
      e.dataTransfer.effectAllowed = 'move';
      e.dataTransfer.setData('text/plain', card.dataset.id);
      card.classList.add('dragging');
    });
    board.addEventListener('dragend', () => {
      if (dragged) dragged.classList.remove('dragging');
      dragged = null;
      board.querySelectorAll('.board-col.drop').forEach(c => c.classList.remove('drop'));
    });
    board.querySelectorAll('.board-col').forEach(col => {
      col.addEventListener('dragover', e => {
        if (!dragged) return;
        e.preventDefault();
        e.dataTransfer.dropEffect = 'move';
        col.classList.add('drop');
      });
      col.addEventListener('dragleave', e => { if (!col.contains(e.relatedTarget)) col.classList.remove('drop'); });
      col.addEventListener('drop', async e => {
        e.preventDefault();
        col.classList.remove('drop');
        const card = dragged;
        if (!card || card.closest('.board-col') === col) return;
        col.querySelector('.board-cards').prepend(card);
        counts();
        const body = new URLSearchParams({ _field: board.dataset.field, _value: col.dataset.value });
        try {
          const res = await fetch(board.dataset.set.replace('{id}', card.dataset.id), { method: 'POST', body });
          if (!res.ok) throw new Error(await res.text());
        } catch (err) {
          alert(err.message || 'Could not move the card.');
          location.reload();
        }
      });
    });
  });
}

// Checklists: ticking a box saves the bool field at once; on failure the
// box goes back and the reason is shown.
function initChecklists(root) {
  root.querySelectorAll('.checklist[data-set]').forEach(list => {
    const count = () => {
      const all = list.querySelectorAll('li.check-item').length;
      const done = list.querySelectorAll('li.check-item input:checked').length;
      list.querySelector('.check-done').textContent = done;
      list.querySelector('.check-progress span').style.width = (all ? Math.floor(100 * done / all) : 0) + '%';
    };
    list.addEventListener('change', async e => {
      const box = e.target;
      if (!box.matches('li.check-item input[type=checkbox]')) return;
      const item = box.closest('li.check-item');
      const show = () => { item.classList.toggle('done', box.checked); count(); };
      show();
      const body = new URLSearchParams({ _field: list.dataset.field, _value: box.checked ? '1' : '0' });
      try {
        const res = await fetch(list.dataset.set.replace('{id}', item.dataset.id), { method: 'POST', body });
        if (!res.ok) throw new Error(await res.text());
      } catch (err) {
        box.checked = !box.checked;
        show();
        alert(err.message || 'Could not save.');
      }
    });
  });
}

function initTables(root) {
root.querySelectorAll('.tcard').forEach(card => {
  const tbody = card.querySelector('tbody');
  if (!tbody) return;
  const rows = () => [...tbody.querySelectorAll('tr[data-href]')];
  card.querySelectorAll('th[data-col]').forEach(th => th.addEventListener('click', () => {
    const idx = [...th.parentNode.children].indexOf(th);
    const dir = th.getAttribute('aria-sort') === 'ascending' ? -1 : 1;
    card.querySelectorAll('th').forEach(h => h.removeAttribute('aria-sort'));
    th.setAttribute('aria-sort', dir === 1 ? 'ascending' : 'descending');
    // The raw value when the cell has one (a display such as "2.40 €" sorts as 2.4).
    const key = tr => {
      const td = tr.children[idx];
      return td ? (td.dataset.sort ?? td.textContent).trim() : '';
    };
    rows().sort((a, b) => {
      const x = key(a), y = key(b);
      if (!x || !y) return x ? -1 : (y ? 1 : 0); // empty cells last
      const nx = Number(x), ny = Number(y);
      const c = !isNaN(nx) && !isNaN(ny) ? nx - ny : x.localeCompare(y, undefined, { numeric: true });
      return c * dir;
    }).forEach(tr => tbody.appendChild(tr));
  }));
  const filter = card.querySelector('input.tfilter');
  if (filter) filter.addEventListener('input', () => {
    const q = filter.value.trim().toLowerCase();
    rows().forEach(tr => { tr.hidden = q !== '' && !searchText(tr).includes(q); });
    filteredCount(card.querySelector('.tcard-title .pill'), q, rows());
    totals(card, rows().filter(tr => !tr.hidden));
  });
});
}

// A count pill while a filter is typed: "shown / all", back to "all" after.
function filteredCount(pill, q, items) {
  if (!pill) return;
  pill.dataset.all ??= pill.textContent;
  const shown = items.filter(i => !i.hidden).length;
  pill.textContent = q === '' ? pill.dataset.all : `${shown} / ${pill.dataset.all}`;
}

// The totals row of a list, over the rows left by its filter.
function totals(card, rows) {
  const foot = card.querySelector('tfoot tr');
  if (!foot) return;
  [...foot.children].forEach((td, idx) => td.querySelectorAll('.total').forEach(el => {
    const cells = rows.map(tr => tr.children[idx]).filter(Boolean)
      .map(c => ({ raw: (c.dataset.sort ?? c.textContent).trim(), html: c.innerHTML }));
    computeTotal(el, cells);
  }));
}

// One total (`.total[data-total]`) over cells `{ raw, html }`, as the server
// computes it (see render::total_line): empty cells skipped; sums and means
// with the field's decimals and display; min and max show the winning cell.
function computeTotal(el, cells) {
  cells = cells.filter(c => c.raw !== undefined && c.raw !== '');
  const plain = (x, places) => {
    let s = x.toFixed(places);
    if (s.includes('.')) s = s.replace(/0+$/, '').replace(/\.$/, '');
    return s === '-0' ? '0' : s;
  };
  const kind = el.dataset.total, v = el.querySelector('.v');
  if (kind === 'count') {
    v.textContent = String(cells.length);
  } else if (kind === 'distinct') {
    v.textContent = String(new Set(cells.map(c => c.raw)).size);
  } else if (kind === 'sum' || kind === 'mean') {
    const nums = cells.map(c => Number(c.raw)).filter(n => !isNaN(n));
    const sum = nums.reduce((a, b) => a + b, 0);
    let out = '';
    if (kind === 'sum' || nums.length) {
      let s = plain(kind === 'sum' ? sum : sum / nums.length, Number(el.dataset.places));
      if (el.dataset.decimals) s = Number(s).toFixed(Number(el.dataset.decimals));
      out = (el.dataset.tpl ?? '\uE000').split('\uE000').join(s);
    }
    v.textContent = out;
  } else {
    // min / max: numbers as numbers, dates as text.
    const cmp = (a, b) => {
      const nx = Number(a.raw), ny = Number(b.raw);
      return !isNaN(nx) && !isNaN(ny) ? nx - ny : a.raw.localeCompare(b.raw);
    };
    const best = cells.reduce((a, b) => (a === null || (kind === 'min' ? cmp(b, a) < 0 : cmp(b, a) > 0) ? b : a), null);
    v.innerHTML = best ? best.html : ''; // markup rendered (and escaped) by the server
  }
}

initColumns(document);
initTables(document);
initSearch(document);
initBoards(document);
initChecklists(document);

// Record details open in a modal; the URL keeps `?open=<record>` so that a
// reload, or a form submitted from the modal, shows it again.
const RECORD = /^\/a\/[^/]+\/t\/[^/]+\/\d+$/;
const dlg = document.getElementById('record-modal');
if (dlg) {
  // Links that open the modal get the class `rec` (CSS shows a ↗ on hover),
  // also in content added later (modal body, split pane).
  const markRecordLinks = root => {
    const links = root.matches && root.matches('a[href]') ? [root] : [];
    root.querySelectorAll && links.push(...root.querySelectorAll('a[href]'));
    links.forEach(a => {
      if (a.matches('.card-item, .open, .board-link, [data-full]')) return; // items and buttons have their own icon
      const u = new URL(a.href, location.href);
      if (u.origin === location.origin && RECORD.test(u.pathname)) a.classList.add('rec');
    });
  };
  markRecordLinks(document);
  new MutationObserver(ms => ms.forEach(m => m.addedNodes.forEach(n => { if (n.nodeType === 1) markRecordLinks(n); })))
    .observe(document.body, { childList: true, subtree: true });
  const body = dlg.querySelector('.modal-body');
  const full = dlg.querySelector('.modal-full');
  const setOpen = path => {
    const u = new URL(location.href);
    u.searchParams.delete('error');
    if (path) u.searchParams.set('open', path); else u.searchParams.delete('open');
    history.replaceState(null, '', u);
  };
  const pageUrl = () => {
    const u = new URL(location.href);
    u.searchParams.delete('open');
    u.searchParams.delete('error');
    return u.pathname + u.search;
  };
  const openRecord = async (path, error) => {
    const q = new URLSearchParams({ partial: '1', back: pageUrl() });
    if (error) q.set('error', error);
    let res;
    try { res = await fetch(path + '?' + q); } catch (e) { location.href = path; return; }
    if (!res.ok || res.redirected) { location.href = path; return; }
    body.innerHTML = await res.text();
    initColumns(body);
    initTables(body);
    initSearch(body);
    full.href = path;
    if (!dlg.open) dlg.showModal();
    body.scrollTop = 0;
    setOpen(path);
  };
  dlg.addEventListener('close', () => { setOpen(null); body.innerHTML = ''; });
  dlg.addEventListener('click', e => { if (e.target === dlg) dlg.close(); });
  dlg.querySelector('.modal-close').addEventListener('click', () => dlg.close());
  document.addEventListener('click', e => {
    if (e.defaultPrevented || e.button !== 0 || e.metaKey || e.ctrlKey || e.shiftKey || e.altKey) return;
    const a = e.target.closest('a[href]');
    if (a) {
      if (a.hasAttribute('data-full')) return;
      const u = new URL(a.href, location.href);
      if (u.origin === location.origin && RECORD.test(u.pathname)) {
        e.preventDefault();
        openRecord(u.pathname);
      }
      return;
    }
    if (e.target.closest('button, input, select, label, summary, form')) return;
    const tr = e.target.closest('tr[data-href]');
    if (tr) openRecord(tr.dataset.href);
  });
  const p = new URLSearchParams(location.search);
  const o = p.get('open');
  if (o && RECORD.test(o)) openRecord(o, p.get('error'));
} else {
  document.addEventListener('click', e => {
    if (e.target.closest('a, button, input, select, label, summary, form')) return;
    const tr = e.target.closest('tr[data-href]');
    if (tr) location.href = tr.dataset.href;
  });
}

// Create forms open in a <dialog> through invoker commands
// (`commandfor` / `command`); fallback for browsers without them.
if (!('command' in HTMLButtonElement.prototype)) {
  document.addEventListener('click', e => {
    const b = e.target.closest('button[commandfor]');
    if (!b) return;
    const d = document.getElementById(b.getAttribute('commandfor'));
    if (!d) return;
    const c = b.getAttribute('command');
    if (c === 'show-modal' && !d.open) d.showModal();
    else if (c === 'close') d.close();
  });
}

// Split views: selecting a row loads the right pane only, so the list keeps
// its scroll position and filter; the URL follows (back / forward work).
// After a real reload (a form submitted from the pane), the list scroll is
// restored and the selected row brought into view.
const split = document.querySelector('.split-view');
if (split) {
  const listBox = () => split.querySelector('.split-list ul.items');
  const key = 'firerow:split-scroll:' + location.pathname;
  const list = listBox();
  if (list) {
    try { const y = sessionStorage.getItem(key); if (y !== null) list.scrollTop = +y; } catch (e) {}
    const sel = list.querySelector('li.item.sel');
    if (sel) {
      const r = sel.getBoundingClientRect(), lr = list.getBoundingClientRect();
      if (r.top < lr.top || r.bottom > lr.bottom) sel.scrollIntoView({ block: 'nearest' });
    }
    window.addEventListener('pagehide', () => {
      try { sessionStorage.setItem(key, String(listBox().scrollTop)); } catch (e) {}
    });
  }
  const load = async (href, push) => {
    let doc;
    try {
      const res = await fetch(href);
      if (!res.ok || res.redirected) throw new Error('reload');
      doc = new DOMParser().parseFromString(await res.text(), 'text/html');
    } catch (e) { location.href = href; return; }
    const pane = doc.querySelector('.split-pane');
    if (!pane) { location.href = href; return; }
    const current = split.querySelector('.split-pane');
    current.replaceWith(document.adoptNode(pane));
    const id = new URL(href, location.href).searchParams.get('sel');
    split.querySelectorAll('.split-list li.item').forEach(li => li.classList.toggle('sel', li.dataset.id === id));
    initTables(pane);
    initColumns(pane);
    initSearch(pane);
    if (push) history.pushState({ split: true }, '', href);
    // On narrow screens the pane is below the list: show it.
    if (window.matchMedia('(max-width: 760px)').matches) pane.scrollIntoView({ block: 'start' });
  };
  split.querySelector('.split-list').addEventListener('click', e => {
    if (e.defaultPrevented || e.button !== 0 || e.metaKey || e.ctrlKey || e.shiftKey || e.altKey) return;
    const a = e.target.closest('a.card-item');
    if (!a) return;
    e.preventDefault();
    load(a.href, true);
  });
  window.addEventListener('popstate', () => load(location.href, false));
}
