(() => {
  for (const img of document.querySelectorAll('img[data-fallback]')) {
    const fallback = () => {
      img.onerror = null;
      img.src = img.dataset.fallback;
    };
    img.onerror = fallback;
    if (img.complete && !img.naturalWidth) fallback();
  }
  const byId = id => document.getElementById(id);
  const player = byId('video-player');
  if (player) {
    const reveal = byId('open-viewer');
    if (reveal) reveal.onclick = () => {
      reveal.remove();
      player.hidden = false;
      player.focus();
    };
    return;
  }

  const original = byId('original');
  const viewer = byId('viewer');
  const canvas = byId('canvas');
  const image = byId('zoom-image');
  const open = byId('open-viewer');
  let scale = 1;

  function resize(next) {
    if (!image.naturalWidth) return;
    const x = (canvas.scrollLeft + canvas.clientWidth / 2) / canvas.scrollWidth;
    const y = (canvas.scrollTop + canvas.clientHeight / 2) / canvas.scrollHeight;
    const fit = Math.min(canvas.clientWidth / image.naturalWidth, canvas.clientHeight / image.naturalHeight, 1);
    scale = Math.max(1, Math.min(next, Math.max(8, 1 / fit)));
    image.style.width = Math.floor(image.naturalWidth * fit * scale) + 'px';
    canvas.scrollLeft = x * canvas.scrollWidth - canvas.clientWidth / 2;
    canvas.scrollTop = y * canvas.scrollHeight - canvas.clientHeight / 2;
    canvas.classList.toggle('zoomed', scale > 1);
    byId('zoom-out').disabled = scale === 1;
    byId('fit').textContent = 'Fit · ' + Math.round(fit * scale * 100) + '%';
  }
  const zoom = factor => resize(scale * factor);
  image.onload = () => resize(1);
  byId('zoom-out').onclick = () => zoom(1 / 1.4);
  byId('zoom-in').onclick = () => zoom(1.4);
  byId('fit').onclick = () => resize(1);
  byId('actual').onclick = () => resize(scale * image.naturalWidth / image.clientWidth);
  image.ondblclick = () => resize(scale > 1 ? 1 : 2);
  canvas.addEventListener('wheel', event => {
    event.preventDefault();
    zoom(event.deltaY < 0 ? 1.12 : 1 / 1.12);
  }, { passive: false });
  window.addEventListener('resize', () => { if (viewer.open) resize(scale); });

  function showViewer(native) {
    if (original.classList.contains('blurred')) {
      original.classList.remove('blurred');
      open.querySelector('span').textContent = 'Full screen';
      open.setAttribute('aria-label', 'Open full-screen viewer');
      return;
    }
    viewer.showModal();
    image.src = original.dataset.original;
    resize(1);
    if (native && document.fullscreenEnabled) {
      document.documentElement.requestFullscreen().catch(() => {});
    }
  }
  open.onclick = () => showViewer(true);
  byId('close').onclick = () => viewer.close();
  viewer.onclose = () => {
    if (document.fullscreenElement) document.exitFullscreen();
    history.replaceState(null, '', location.pathname + location.search);
  };
  if (location.hash === '#viewer' && !original.classList.contains('blurred')) showViewer(false);

  function navigate(direction) {
    const root = viewer.open ? viewer : byId('back').parentElement;
    root.querySelector('[data-direction="' + direction + '"]')?.click();
  }
  window.addEventListener('keydown', event => {
    if (event.target.matches('input, textarea, select') || event.altKey || event.ctrlKey || event.metaKey) return;
    if (event.key === 'ArrowLeft') navigate('previous');
    else if (event.key === 'ArrowRight') navigate('next');
    else if (event.key === 'f') viewer.open ? viewer.close() : showViewer(true);
    else if (viewer.open && ['+', '='].includes(event.key)) zoom(1.4);
    else if (viewer.open && event.key === '-') zoom(1 / 1.4);
    else if (viewer.open && event.key === '0') resize(1);
    else return;
    event.preventDefault();
  });

  // At fit, swipe to browse. When zoomed, leave touch panning to the browser.
  for (const surface of [canvas, byId('frame')]) {
    let start;
    surface.addEventListener('touchstart', e => {
      start = e.touches.length === 1 ? e.touches[0] : null;
    });
    surface.addEventListener('touchend', e => {
      if (!start || (viewer.open && scale > 1)) return;
      const dx = e.changedTouches[0].clientX - start.clientX;
      const dy = e.changedTouches[0].clientY - start.clientY;
      if (Math.abs(dx) > Math.max(55, 2 * Math.abs(dy))) {
        e.preventDefault();
        navigate(dx > 0 ? 'previous' : 'next');
      }
      start = null;
    });
  }
  let drag;
  canvas.onpointerdown = event => {
    if (event.pointerType !== 'mouse' || scale === 1) return;
    canvas.setPointerCapture(event.pointerId);
    drag = { x: event.clientX + canvas.scrollLeft, y: event.clientY + canvas.scrollTop };
  };
  canvas.onpointermove = event => {
    if (!drag) return;
    canvas.scrollLeft = drag.x - event.clientX;
    canvas.scrollTop = drag.y - event.clientY;
  };
  canvas.onlostpointercapture = () => { drag = null; };

})();

// Manual tags and trash actions are shared by images and videos.
(() => {
  const byId = id => document.getElementById(id);
  const endpoint = '/api/images/' + document.body.dataset.imageId;
  async function change(path, method, body, done) {
    try {
      const response = await fetch(endpoint + path, {
        method, headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body)
      });
      if (!response.ok) throw new Error();
      done();
    } catch {
      const feedback = byId('feedback');
      feedback.textContent = 'Could not save your change. Please try again.';
      feedback.hidden = false;
      feedback.scrollIntoView({block: 'nearest'});
    }
  }
  byId('move-image').onclick = event => {
    const restoring = event.currentTarget.classList.contains('restore');
    if (!restoring && !confirm('Move this item to Trash? You can restore it later.')) return;
    change(restoring ? '/restore' : '', restoring ? 'POST' : 'DELETE', null,
      () => location.replace(byId('back').href));
  };
  const input = byId('newtag');
  if (!input) return;
  let timer;
  input.oninput = () => {
    clearTimeout(timer);
    const value = input.value.trim();
    if (!value) return;
    timer = setTimeout(async () => {
      const response = await fetch('/api/tags/suggest?q=' + encodeURIComponent(value));
      if (!response.ok || input.value.trim() !== value) return;
      const tags = await response.json();
      byId('taglist').replaceChildren(...tags.map(tag => new Option(tag.name, tag.name)));
    }, 150);
  };
  byId('add-tag').onsubmit = event => {
    event.preventDefault();
    const tag = input.value.trim();
    if (tag) change('/tags', 'POST', {tag}, () => location.reload());
  };
  document.querySelectorAll('.remove-tag').forEach(button => {
    button.onclick = () => change('/tags/' + button.dataset.tagId, 'DELETE', null, () => location.reload());
  });
})();
