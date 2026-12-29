async function updateImage(path, data) {
  const response = await fetch('/api/images/' + path, {
    method: data ? 'POST' : 'DELETE',
    headers: {'Content-Type': 'application/json'},
    body: JSON.stringify(data)
  });
  if (!response.ok) throw new Error('Could not save. Check the name or refresh and try again.');
  location.reload();
}

document.addEventListener('click', (event) => {
  const button = event.target.closest('[data-choice]');
  if (!button) return;
  const image = button.closest('[data-image]').dataset.image;
  const tag = button.closest('[data-tag]').dataset.tag;
  button.disabled = true;
  updateImage(image + '/suggestions/' + tag, {accept: button.dataset.choice === 'accept'})
    .catch(error => { button.disabled = false; alert(error.message); });
});

document.getElementById('reference-form')?.addEventListener('submit', event => {
  event.preventDefault();
  const name = event.target.elements.character.value.trim().replace(/\s+/g, '_');
  updateImage(document.body.dataset.imageId + '/reference', {name}).catch(error => alert(error.message));
});

document.getElementById('withdraw')?.addEventListener('click', () => {
  updateImage(document.body.dataset.imageId + '/reference').catch(error => alert(error.message));
});

// Reuse names already in the gallery even when this image has no predictions.
const characterInput = document.querySelector('#reference-form input');
if (characterInput) {
  const options = document.getElementById('character-names');
  const current = [...options.options].map(option => option.value);
  let timer;
  characterInput.addEventListener('input', () => {
    clearTimeout(timer);
    const value = characterInput.value;
    timer = setTimeout(async () => {
      const q = value.trim().replace(/\s+/g, '_');
      const names = new Set(current);
      if (q) {
        try {
          const response = await fetch('/api/tags/suggest?limit=24&q=' + encodeURIComponent(q));
          if (!response.ok) return;
          for (const tag of await response.json()) {
            if (tag.category === 'character') names.add(tag.name);
          }
        } catch {
          return; // Manual entry still works offline.
        }
      }
      if (characterInput.value === value) {
        options.replaceChildren(...Array.from(names, name => new Option(name, name)));
      }
    }, 200);
  });
}
