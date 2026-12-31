(() => {
  const select = document.getElementById('tag-model');
  const container = document.getElementById('tags');
  if (!select || !container) return;
  const original = container.innerHTML;
  const predictions = [...document.querySelectorAll('#model-predictions > span')];
  select.value = localStorage.getItem('fulgorart-tag-model') || 'all';
  if (!['all', 'wd14', 'pixai'].includes(select.value)) select.value = 'all';

  function render() {
    container.innerHTML = original;
    if (select.value === 'all') return;
    // Keep manually accepted tags and ratings, which currently come from WD.
    for (const tag of container.querySelectorAll('[data-tag-source]')) {
      if (['wd14', 'pixai'].includes(tag.dataset.tagSource)) tag.remove();
    }
    for (const p of predictions) {
      if (p.dataset.source !== select.value && p.dataset.category !== 'rating') continue;
      if (container.querySelector('[data-tag-id="' + CSS.escape(p.dataset.id) + '"]')) continue;
      const span = document.createElement('span');
      span.className = 'tag';
      span.dataset.tagId = p.dataset.id;
      const link = document.createElement('a');
      link.href = '/?tag=' + encodeURIComponent(p.dataset.name);
      link.textContent = p.dataset.name;
      const details = document.createElement('small');
      details.textContent = p.dataset.source.toUpperCase() +
        (p.dataset.score ? ' ' + (100 * Number(p.dataset.score)).toFixed(1) + '%' : '');
      span.append(link, details);
      if (document.getElementById('model-predictions').dataset.editable === 'true') {
        const button = document.createElement('button');
        button.type = 'button';
        button.className = 'remove-tag';
        button.dataset.tagId = p.dataset.id;
        button.setAttribute('aria-label', 'Remove ' + p.dataset.name);
        button.textContent = '×';
        span.append(button);
      }
      container.append(span);
    }
    for (const heading of container.querySelectorAll('.tag-category')) heading.remove();
  }
  select.addEventListener('change', () => {
    localStorage.setItem('fulgorart-tag-model', select.value);
    render();
  });
  // Existing remove buttons have listeners attached during page load.
  // Reapply those listeners after replacing the original markup.
  container.addEventListener('click', async event => {
    const button = event.target.closest('.remove-tag');
    if (!button) return;
    const response = await fetch('/api/images/' + document.body.dataset.imageId + '/tags/' + button.dataset.tagId, {method:'DELETE'});
    if (response.ok) location.reload();
  });
  render();
})();
