(() => {
  const form = document.getElementById('gallery-search');
  const filterButton = document.getElementById('filters');
  const panel = document.getElementById('filter-panel');
  function showFilters(open) {
    panel.hidden = !open;
    filterButton.setAttribute('aria-expanded', String(open));
  }
  filterButton.onclick = () => showFilters(panel.hidden);
  form.elements.sort.onchange = () => form.requestSubmit();
  form.onsubmit = event => {
    event.preventDefault();
    const set = (key, value) => {
      document.cookie = key + '=' + value + '; Path=/; Max-Age=31536000; SameSite=Lax';
    };
    set('fa-limit', document.getElementById('limit').value);
    set('fa-blur', document.getElementById('blur').checked ? '1' : '0');
    const params = new URLSearchParams();
    for (const [key, value] of new FormData(form)) {
      if (value.trim()) params.set(key, value.trim());
    }
    if (params.get('sort') === 'random') {
      params.set('seed', crypto.getRandomValues(new Uint32Array(1))[0]);
    }
    location.assign('/' + (params.size ? '?' + params : ''));
  };

  const gallery = document.getElementById('masonry-gallery');
  const leftColumn = document.getElementById('masonry-column-left');
  const rightColumn = document.getElementById('masonry-column-right');
  const stream = document.getElementById('card-stream');
  const count = document.getElementById('gallery-count');
  const sentinel = document.getElementById('gallery-sentinel');
  const retry = document.getElementById('retry');
  const { perPage, suffix } = document.body.dataset;
  let nextPage = 2;
  let loading = false;
  let hasMore = document.body.dataset.hasMore === 'True';


  // Column heights in "column widths": each card adds its image's aspect
  // ratio (height / width, from the <img> width/height attributes) plus a
  // little for the gap. Known up front, so no layout reads per card.
  const CARD_GAP = 0.04;
  const columnHeights = [0, 0];
  let cardCount = 0;

  function cardRatio(card) {
    const img = card.querySelector('img');
    const w = Number(img && img.getAttribute('width'));
    const h = Number(img && img.getAttribute('height'));
    return w > 0 && h > 0 ? h / w : 1;
  }

  function distribute(cards, heights, gap = CARD_GAP) {
    const fragments = [document.createDocumentFragment(), document.createDocumentFragment()];
    for (const card of cards) {
      const column = heights[0] <= heights[1] ? 0 : 1;
      heights[column] += cardRatio(card) + gap;
      fragments[column].appendChild(card);
    }
    return fragments;
  }

  function appendCards(container) {
    const cards = Array.from(container.children);
    for (const card of cards) card.querySelector('a').setAttribute('aria-haspopup', 'dialog');
    const fragments = distribute(cards, columnHeights);
    cardCount += cards.length;
    leftColumn.appendChild(fragments[0]);
    rightColumn.appendChild(fragments[1]);
    count.textContent = String(cardCount);
  }

  appendCards(stream);

  const popup = document.getElementById('carousel');
  const slides = document.getElementById('slides');
  const position = document.getElementById('position');
  const details = document.getElementById('details');
  const earlier = document.getElementById('earlier');
  const later = document.getElementById('later');
  slides.addEventListener('error', event => {
    const img = event.target;
    if (img.dataset.fallback) {
      img.src = img.dataset.fallback;
      delete img.dataset.fallback;
    }
  }, true);
  let index = 0;
  let request;
  let drag;
  let moved = false;

  function select(next) {
    const total = slides.childElementCount;
    if (!total) return;
    slides.children[index]?.setAttribute('inert', '');
    index = Math.max(0, Math.min(next, total - 1));
    const current = slides.children[index];
    current.removeAttribute('inert');
    slides.style.transform = 'translateX(' + (-100 * index) + '%)';
    position.textContent = (index + 1) + ' / ' + total;
    earlier.hidden = later.hidden = total === 1;
    earlier.disabled = index === 0;
    later.disabled = index === total - 1;
    details.href = current.querySelector('a').href;
  }

  gallery.addEventListener('click', async event => {
    const card = event.target.closest('.masonry-card');
    if (!card || event.ctrlKey || event.metaKey || event.shiftKey) return;
    event.preventDefault();
    const controller = new AbortController();
    request = controller;
    index = 0;
    slides.style.transform = '';
    position.textContent = 'Loading…';
    earlier.hidden = later.hidden = true;
    details.href = card.querySelector('a').href;
    popup.showModal();
    // A single search result can still belong to a larger post.
    if (!card.dataset.postId) {
      const slide = card.cloneNode(true);
      slide.querySelector('a').removeAttribute('aria-haspopup');
      slides.append(slide);
      select(0);
      return;
    }
    try {
      const response = await fetch('/api/posts/' + card.dataset.postId + '/cards' + suffix,
        { signal: controller.signal });
      if (!response.ok) throw new Error();
      const html = await response.text();
      if (controller.signal.aborted) return;
      slides.innerHTML = html;
      if (!slides.childElementCount) throw new Error();
      for (const slide of slides.children) slide.inert = true;
      select(0);
    } catch {
      if (!controller.signal.aborted) position.textContent = 'Previews unavailable';
    }
  });

  popup.onclose = () => {
    request.abort();
    slides.replaceChildren();
    drag = null;
    moved = false;
  };
  document.getElementById('dismiss').onclick = () => popup.close();
  earlier.onclick = () => select(index - 1);
  later.onclick = () => select(index + 1);
  popup.onkeydown = event => {
    if (event.key === 'ArrowLeft') select(index - 1);
    else if (event.key === 'ArrowRight') select(index + 1);
    else if (event.key === 'ArrowUp') details.click();
    else if (event.key === 'ArrowDown') popup.close();
    else return;
    event.preventDefault();
  };

  // Capture on the pressed element so a tap still activates its link or button.
  popup.ondragstart = event => event.preventDefault();
  popup.onpointerdown = event => {
    if (!event.isPrimary || event.button !== 0) return;
    moved = false;
    drag = event;
    event.target.setPointerCapture(event.pointerId);
  };
  popup.onpointermove = event => {
    if (drag?.pointerId !== event.pointerId) return;
    const dx = event.clientX - drag.clientX;
    const dy = event.clientY - drag.clientY;
    if (Math.max(Math.abs(dx), Math.abs(dy)) < 8 && !moved) return;
    moved = true;
    slides.style.transition = 'none';
    slides.style.translate = Math.abs(dx) > Math.abs(dy) ? dx + 'px' : '0 ' + dy + 'px';
  };
  popup.onpointercancel = popup.onpointerup = event => {
    if (drag?.pointerId !== event.pointerId) return;
    const dx = event.clientX - drag.clientX;
    const dy = event.clientY - drag.clientY;
    drag = null;
    slides.style.transition = slides.style.translate = '';
    if (event.type === 'pointercancel' || Math.max(Math.abs(dx), Math.abs(dy)) < 42) return;
    moved = true;
    if (Math.abs(dx) > Math.abs(dy)) select(index + (dx < 0 ? 1 : -1));
    else if (dy > 0) popup.close();
    else details.click();
  };
  popup.addEventListener('click', event => {
    if (moved && event.detail) {
      event.preventDefault();
      event.stopPropagation();
    }
  }, true);

  const observer = new IntersectionObserver((entries) => {
    if (entries.some((entry) => entry.isIntersecting)) {
      loadMore();
    }
  }, { rootMargin: '800px' });

  function reportFailure(action) {
    retry.hidden = false;
    retry.onclick = () => {
      retry.hidden = true;
      action();
    };
  }

  async function loadMore() {
    if (loading || !hasMore) return false;
    loading = true;
    try {
      const params = new URLSearchParams(suffix);
      params.set('page', nextPage);
      params.set('per_page', perPage);
      const response = await fetch('/api/index/cards?' + params);
      if (!response.ok) throw new Error('Unable to load images');
      const container = document.createElement('div');
      container.innerHTML = await response.text();
      appendCards(container);
      nextPage++;
      hasMore = response.headers.get('x-has-more') === 'true';
      if (!hasMore) observer.disconnect();
      return true;
    } catch {
      reportFailure(loadMore);
      return false;
    } finally {
      loading = false;
    }
  }

  // Keep positions and IDs, never signed URLs. Browser Back uses the history
  // entry. The explicit return link uses the same snapshot in this tab.
  const storageKey = 'gallery:' + suffix;
  history.scrollRestoration = 'manual';
  function remember() {
    const snapshot = {
      nextPage, top: scrollY, panel: !panel.hidden
    };
    history.replaceState(snapshot, '');
    try { sessionStorage.setItem(storageKey, JSON.stringify(snapshot)); } catch {}
  }
  window.addEventListener('pagehide', remember);
  window.addEventListener('pageshow', event => {
    // A cached gallery can contain items just deleted, restored, or filtered out.
    if (event.persisted) {
      location.reload();
    }
  });

  async function restore() {
    let saved = history.state;
    if (location.hash === '#resume') {
      try { saved = JSON.parse(sessionStorage.getItem(storageKey)); } catch {}
      history.replaceState(saved, '', location.pathname + location.search);
    }
    const navigation = performance.getEntriesByType('navigation')[0];
    if (navigation?.type === 'reload' && !saved) {
      try { saved = JSON.parse(sessionStorage.getItem(storageKey)); } catch {}
    }
    if (saved) {
      showFilters(saved.panel);
      while (nextPage < saved.nextPage && hasMore) {
        if (!await loadMore()) break;
      }
      window.scrollTo(0, saved.top);
    }
    if (hasMore) observer.observe(sentinel);
  }
  restore();
})();

// Tag autocomplete for the search box: suggests completions for the tag
// under the cursor (a leading "-" is kept for excludes).
(() => {
  const input = document.getElementById('search-input');
  const list = document.getElementById('search-suggestions');
  let items = [];
  let active = -1;
  let timer = null;
  let requestSeq = 0;

  function currentToken() {
    const caret = input.selectionStart ?? input.value.length;
    const start = input.value.lastIndexOf(' ', caret - 1) + 1;
    let end = input.value.indexOf(' ', caret);
    if (end === -1) end = input.value.length;
    return { start, end, text: input.value.slice(start, end) };
  }

  function hide() {
    list.hidden = true;
    input.setAttribute('aria-expanded', 'false');
    items = [];
    active = -1;
  }

  function render() {
    list.replaceChildren(...items.map((tag, i) => {
      const li = document.createElement('li');
      li.role = 'option';
      li.className = i === active ? 'active' : '';
      li.setAttribute('aria-selected', String(i === active));
      const name = document.createElement('span');
      name.textContent = tag.name;
      const count = document.createElement('span');
      count.className = 'count';
      count.textContent = tag.image_count;
      li.append(name, count);
      li.addEventListener('pointerdown', (event) => {
        event.preventDefault(); // keep focus in the input
        accept(i);
      });
      return li;
    }));
    list.hidden = items.length === 0;
    input.setAttribute('aria-expanded', String(!list.hidden));
  }

  function accept(i) {
    const { start, end, text } = currentToken();
    const prefix = text.startsWith('-') ? '-' : '';
    const before = input.value.slice(0, start);
    const after = input.value.slice(end).replace(/^\s*/, '');
    const insert = `${prefix}${items[i].name} `;
    input.value = before + insert + after;
    const caret = (before + insert).length;
    input.setSelectionRange(caret, caret);
    hide();
    input.focus();
  }

  async function suggest() {
    const word = currentToken().text.replace(/^-/, '');
    if (!word) return hide();
    const seq = ++requestSeq;
    try {
      const response = await fetch(`/api/tags/suggest?q=${encodeURIComponent(word)}&limit=8`);
      if (!response.ok || seq !== requestSeq) return;
      items = await response.json();
      active = -1;
      render();
    } catch (_) {
      hide();
    }
  }

  input.addEventListener('input', () => {
    clearTimeout(timer);
    timer = setTimeout(suggest, 120);
  });
  input.addEventListener('keydown', (event) => {
    if (list.hidden || items.length === 0) return;
    if (event.key === 'ArrowDown' || event.key === 'ArrowUp') {
      event.preventDefault();
      const step = event.key === 'ArrowDown' ? 1 : -1;
      active = (active + step + items.length) % items.length;
      render();
    } else if ((event.key === 'Enter' || event.key === 'Tab') && active >= 0) {
      event.preventDefault(); // complete the tag instead of submitting
      accept(active);
    } else if (event.key === 'Escape') {
      hide();
    }
  });
  input.addEventListener('blur', () => setTimeout(hide, 100));
})();

(() => {
  const empty = document.getElementById('empty-trash');
  const retry = document.getElementById('retry-cleanup');
  const feedback = document.getElementById('trash-feedback');
  async function remove(button, ids) {
    const label = button.textContent;
    if (empty) empty.disabled = true;
    if (retry) retry.disabled = true;
    feedback.hidden = true;
    button.textContent = 'Deleting files…';
    try {
      const response = await fetch('/api/trash', {
        method: 'DELETE', headers: { 'Content-Type': 'application/json' }, body: ids
      });
      if (response.status === 409) {
        feedback.textContent = 'Trash has changed. Reload the page to review it before deleting.';
      } else if (response.ok || response.status === 502) {
        // The refreshed page shows any durable cleanup work still pending.
        location.replace('/?trash=1');
        return;
      } else {
        throw new Error();
      }
    } catch {
      feedback.textContent = 'Could not confirm deletion. Reload the page to check Trash and retry any pending cleanup.';
    }
    feedback.hidden = false;
    button.textContent = label;
    if (empty) empty.disabled = false;
    if (retry) retry.disabled = false;
  }
  if (empty) empty.onclick = () => {
    const ids = empty.dataset.ids;
    const count = JSON.parse(ids).length;
    const items = count === 1 ? '1 item' : 'all ' + count + ' items';
    if (confirm('Permanently delete ' + items + ' in Trash, including anything hidden by filters? This cannot be undone.')) {
      remove(empty, ids);
    }
  };
  if (retry) retry.onclick = () => remove(retry, '[]');
})();
