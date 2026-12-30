'use strict';
const $ = (s) => document.querySelector(s);
const all = (s) => [...document.querySelectorAll(s)];

/* Latest release: the page turns into a real download as soon as one with an .exe exists. */
const REPO = 'VelinPoznakov/FasterFileExplorer';
fetch(`https://api.github.com/repos/${REPO}/releases?per_page=10`)
  .then((r) => (r.ok ? r.json() : null))
  .then((releases) => {
    const release = releases?.find((r) => !r.draft && !r.prerelease);
    const home = `https://github.com/${REPO}/releases/download/`;
    const asset = (name) => release?.assets?.find((a) => name.test(a.name) && a.browser_download_url.startsWith(home));
    const windows = asset(/\.exe$/i), mac = asset(/-macos\.zip$/i);
    if (!windows) return;
    const size = (file) => `${(file.size / 1048576).toFixed(1)} MB`;
    const onMac = mac && /^Mac/.test(navigator.platform) && navigator.maxTouchPoints < 2;
    all('[data-get]').forEach((a) => { a.textContent = `Download for ${onMac ? 'Mac' : 'Windows'}`; a.href = (onMac ? mac : windows).browser_download_url; });
    all('[data-get-file]').forEach((a) => { a.textContent = 'Download for Windows'; a.href = windows.browser_download_url; });
    all('[data-get-mac]').forEach((a) => { if (mac) { a.textContent = 'Download for Mac'; a.href = mac.browser_download_url; } else a.remove(); });
    all('[data-release]').forEach((p) => {
      p.textContent = `Version ${release.tag_name.replace(/^v/, '')}. Free and open source, for Windows 11 (64-bit, ${size(windows)})`
        + (mac ? ` and macOS 14 or newer (${size(mac)}).` : '.');
    });
    $('[data-status]').remove();
  })
  .catch(() => { /* Offline or rate limited: the links to GitHub still work. */ });

/* Section highlight. */
const links = new Map(all('nav.top a[href^="#"]').map((a) => [a.hash.slice(1), a]));
const watcher = new IntersectionObserver((entries) => {
  for (const e of entries) {
    if (!e.isIntersecting || !links.has(e.target.id)) continue;
    links.forEach((a) => a.removeAttribute('aria-current'));
    links.get(e.target.id).setAttribute('aria-current', 'true');
  }
}, { rootMargin: '-30% 0px -65% 0px' });
all('main section[id]').forEach((s) => watcher.observe(s));

/* Filter demo on generated names. */
const KINDS = { jpg: 'image', png: 'image', webp: 'image', mp4: 'video', mp3: 'audio', pdf: 'document', docx: 'document', xlsx: 'document', txt: 'document', rs: 'code', js: 'code', py: 'code', zip: 'archive' };
const COLORS = { image: '#4cc2a0', video: '#ff8f70', audio: '#d58cff', document: '#8ecbff', code: '#ffd166', archive: '#c9b28c' };
const words = ['report', 'invoice', 'holiday', 'budget', 'draft', 'photo', 'meeting', 'design', 'backup', 'song', 'recipe', 'thesis', 'notes', 'garden', 'router', 'parser'];
const tails = ['final', 'copy', 'spring', 'autumn', 'client', 'old', 'v2', 'summary', 'plan', 'index'];
const exts = Object.keys(KINDS);
let seed = 7;
const rnd = (n) => { seed = (seed * 48271) % 2147483647; return seed % n; };
const files = Array.from({ length: 20000 }, (_, i) => {
  const ext = exts[rnd(exts.length)];
  const big = KINDS[ext] === 'video' ? 900e6 : KINDS[ext] === 'archive' ? 300e6 : 9e6;
  const name = `${words[rnd(words.length)]} ${tails[rnd(tails.length)]} ${i + 1}.${ext}`;
  return { name, ext, size: 1000 + rnd(1e6) / 1e6 * big };
});
files.sort((a, b) => a.name.localeCompare(b.name, 'en', { numeric: true }));

const human = (n) => (n >= 1e9 ? `${(n / 1e9).toFixed(1)} GB` : n >= 1e6 ? `${(n / 1e6).toFixed(1)} MB` : `${Math.ceil(n / 1e3)} KB`);
const UNIT = { '': 1, kb: 1e3, mb: 1e6, gb: 1e9 };
function parse(text) {
  const tests = [], plain = [];
  for (const t of text.toLowerCase().split(/\s+/).filter(Boolean)) {
    const m = /^(kind|ext|size):(.+)$/.exec(t);
    const s = m && m[1] === 'size' && /^([<>])(\d+(?:\.\d+)?)(kb|mb|gb)?$/.exec(m[2]);
    if (m && m[1] === 'kind') tests.push((f) => KINDS[f.ext].startsWith(m[2]));
    else if (m && m[1] === 'ext') { const list = m[2].split(','); tests.push((f) => list.includes(f.ext)); }
    else if (s) { const n = s[2] * UNIT[s[3] || '']; tests.push(s[1] === '>' ? (f) => f.size > n : (f) => f.size < n); }
    else { plain.push(t); tests.push((f) => f.name.includes(t)); }
  }
  return { tests, plain };
}
function label(name, needle) {
  const span = document.createElement('span');
  const at = needle ? name.indexOf(needle) : -1;
  if (at < 0) { span.textContent = name; return span; }
  const mark = document.createElement('mark');
  mark.textContent = needle;
  span.append(name.slice(0, at), mark, name.slice(at + needle.length));
  return span;
}
function show() {
  const start = performance.now();
  const { tests, plain } = parse($('#q').value);
  const hits = files.filter((f) => tests.every((t) => t(f)));
  const ms = performance.now() - start;
  $('#rows').replaceChildren(...hits.slice(0, 8).map((f) => {
    const li = document.createElement('li'), icon = document.createElement('i'), box = document.createElement('span'), size = document.createElement('span');
    icon.style.setProperty('--c', COLORS[KINDS[f.ext]]);
    box.append(icon);
    size.textContent = human(f.size);
    li.append(box, label(f.name, plain[0]), size);
    return li;
  }));
  const n = hits.length.toLocaleString('en');
  $('#state').textContent = hits.length ? `${n} of 20,000 sample files, filtered in ${ms < 1 ? 'under 1' : Math.round(ms)} ms in your browser` : 'No sample file matches. Remove a word to see more.';
}
$('#q').addEventListener('input', show);
all('.chips button').forEach((b) => b.addEventListener('click', () => { $('#q').value = b.textContent; show(); $('#q').focus(); }));
show();
