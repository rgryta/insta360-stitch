import { init, Insta360File, Recording, viewDirections } from './pkg/index.js';
import { decode } from './photo.js';
import { Player } from './player.js';
import { Screen } from './screen.js';

const $ = (id) => document.getElementById(id);
const canvas = $('view');
const modes = [...document.querySelectorAll('[name=mode]')];
const examples = [...document.querySelectorAll('[data-example]')];
const RADIANS = Math.PI / 180;
const phone = matchMedia('(pointer: coarse)').matches;

const view = { yaw: 0, pitch: 0, fov: 90 };
let screen;
/** The open photo or video: its live view, the `player` of a video, and the panorama of a photo with its rows. */
let media = null;
let workers = [];
/** The number of the last open operation: an older one that comes later must not change the page. */
let opened = 0;
/** For the examples: the first view, and the place on the seam that is near the camera, thus difficult. */
const PLACES = {
  mist: { start: { yaw: -20, pitch: -22, fov: 100 }, seam: { yaw: -62, pitch: 10, fov: 30 } },
  terrace: { start: { yaw: 150, pitch: -8, fov: 100 }, seam: { yaw: -78, pitch: -7, fov: 30 } },
};
let looked = false;
/** A photo turns for some seconds after it opens, to show that there is more to see. */
const TURN = matchMedia('(prefers-reduced-motion: reduce)').matches ? 0 : 5000;
let turnEnd = 0;

// ---- Open a photo

async function open(blob, name, example, secondLens) {
  const number = ++opened;
  stop();
  for (const button of examples) button.setAttribute('aria-pressed', button.dataset.example === example);
  $('message').hidden = true;
  $('name').textContent = name;
  $('facts').textContent = '';
  $('progress').hidden = true;
  const isVideo = /\.(insv|lrv|mp4)$/i.test(name);
  $('player').hidden = !isVideo;
  $('save').hidden = $('corrected').hidden = isVideo;
  $('programs').hidden = true;
  $('save').disabled = true;
  $('status').textContent = 'Opening the file';
  modes.find((input) => input.value === 'live').checked = true;
  start();
  $('opening').hidden = false;
  try {
    blob = await blob;
    await ready;
    const file = await Insta360File.open(blob);
    if (file.unsupportedReason) throw new Error(file.unsupportedReason);
    Object.assign(view, PLACES[example]?.start ?? { yaw: 0, pitch: 0, fov: 90 });
    if (isVideo) return await openVideo(number, file, await Recording.open(blob, secondLens));
    const picture = await decode(blob);
    const size = picture.height;
    if (picture.width !== 2 * size) throw new Error('The photo does not have two lens pictures side by side.');
    // shortcut: a phone gets a smaller panorama, because its browser has less memory. Give the user a choice of the
    // size when someone needs the full photo from a phone.
    const lens = Math.min(size, Math.floor(screen.limit / 2), phone ? 2880 : size);
    const pictures = await Promise.all([0, 1].map((n) => decode(picture, [n * size, 0, size, size], [lens, lens])));
    picture.close();
    if (number !== opened) return pictures.forEach((lensPicture) => lensPicture.close());
    screen.setLenses(pictures);
    pictures.forEach((lensPicture) => lensPicture.close());
    show({ blob, name, live: file.liveView(size), width: 2 * lens, height: lens, smaller: lens < size, bands: null, seam: PLACES[example]?.seam });
    $('facts').textContent = [file.camera, `${2 * size}\u00a0×\u00a0${size}`].filter(Boolean).join(', ');
    $('status').textContent = 'The two lens pictures meet at the seam. Select "Seam corrected" to improve it.';
    $('save').disabled = false;
    draw();
  } catch (error) {
    if (number === opened) fail(error);
  }
}

async function openVideo(number, file, recording) {
  if (number !== opened) return;
  const { fps, frameCount, lensSize, lensHeight } = recording;
  screen.setVideos(recording.lensVideos.length);
  const player = await Player.open(recording, screen, () => {
    if (number !== opened) return;
    $('time').value = player.frames[0];
    const times = [player.frames[0], frameCount].map((frame) => clock(frame / fps));
    $('clock').textContent = times.join(' / ');
    $('time').setAttribute('aria-valuetext', times.join(' of '));
    draw();
  }, () => $('play').setAttribute('aria-label', player.playing ? 'Pause' : 'Play'));
  if (number !== opened) return player.close();
  show({ player, live: recording.liveView() });
  $('time').max = frameCount - 1;
  $('facts').textContent = [file.camera, `${lensSize} × ${lensHeight} for each lens`, `${Math.round(fps)} fps`].filter(Boolean).join(', ');
  $('status').textContent = '';
  $('programs').hidden = false;
  await player.seek(0);
}

function show(opening) {
  media = opening;
  turnEnd = looked ? 0 : performance.now() + TURN;
  $('modes').disabled = false;
  $('opening').hidden = true;
}

/** Shows the viewer. "Back" in the browser then goes to the start. */
function start() {
  const { classList } = document.querySelector('main');
  if (!classList.contains('started')) history.pushState(null, '');
  classList.add('started');
}
addEventListener('popstate', () => {
  opened++;
  stop();
  document.querySelector('main').classList.remove('started');
});

const clock = (seconds) => `${Math.floor(seconds / 60)}:${String(Math.floor(seconds % 60)).padStart(2, '0')}`;

function fail(error) {
  stop();
  let text = error.message.replace(/^((unsupported|i\/o error|invalid argument|the recording): )+/, '');
  if (error instanceof DOMException) text = 'The browser cannot read this file. It is possibly damaged.';
  if (text.startsWith('no Insta360 trailer')) text = 'This is not an original file from an Insta360 camera, or its copy did not finish. Open the .insp or .insv file from the camera.';
  if (text.includes('only one lens')) text = 'This camera has a file for each lens. Select the two files together: the names have _00_ and _10_ in the middle.';
  $('message').textContent = text[0].toUpperCase() + text.slice(1);
  $('message').hidden = false;
  $('player').hidden = true;
  $('status').textContent = 'The file is not open';
  console.error(error);
}

function stop() {
  for (const worker of workers) worker.terminate();
  workers = [];
  media?.player?.close();
  media = null;
  $('modes').disabled = true;
  $('opening').hidden = true;
  draw();
}

// ---- Stitch the photo in workers, each with its part of the rows

/** Starts when the user wants the corrected photo, then `saving` also saves it. */
function stitch(saving = false) {
  const number = opened;
  const { blob, width, height } = media;
  const bands = (media.bands = []);
  const start = performance.now();
  // Each worker has its own copy of the photo.
  const count = phone ? 2 : Math.min(4, Math.max(1, Math.floor(navigator.hardwareConcurrency / 2)));
  const edge = (n) => Math.round((n * height) / count);
  let rows = 0;
  screen.texture(2, width, height);
  $('progress').value = 0;
  $('progress').hidden = false;
  $('save').disabled = true;
  $('status').textContent = saving ? 'Correcting the seam, then saving' : 'Correcting the seam';
  workers = Array.from({ length: count }, (_, n) => {
    return job({ job: 'stitch', blob, width, height, firstRow: edge(n), endRow: edge(n + 1) }, ({ row, data }) => {
      if (number !== opened) return;
      const got = data.length / width / 4;
      screen.setRows(width, row, got, data);
      bands.push({ row, data });
      rows += got;
      $('progress').value = rows / height;
      if (rows === height) {
        workers.forEach((each) => each.terminate());
        workers = [];
        screen.finish(2);
        $('progress').hidden = true;
        $('save').disabled = false;
        $('status').textContent = `Seam corrected in ${((performance.now() - start) / 1000).toFixed(1)} seconds`;
        if (saving) save();
      }
      draw();
    });
  });
}

function job(message, done, failed = fail) {
  const worker = new Worker('worker.js', { type: 'module' });
  worker.onmessage = ({ data }) => (data.error ? failed(new Error(data.error)) : done(data));
  worker.onerror = () => fail(new Error('A part of the page did not load. Load the page again.'));
  worker.postMessage(message);
  return worker;
}

$('save').onclick = () => {
  if (media.bands) return save();
  modes.find((input) => input.value === 'corrected').checked = true;
  stitch(true);
};
function save() {
  const { blob, name, width, height, smaller, bands } = media;
  const number = opened;
  $('save').disabled = true;
  $('status').textContent = 'Making the JPEG file';
  const worker = job({ job: 'save', blob, width, height, bands }, ({ jpeg }) => {
    const link = document.createElement('a');
    link.href = URL.createObjectURL(jpeg);
    link.download = `${name.replace(/\.\w+$/, '')}-360.jpg`;
    link.click();
    setTimeout(() => URL.revokeObjectURL(link.href), 60_000);
    worker.terminate();
    if (number !== opened) return;
    $('save').disabled = false;
    $('status').textContent = `Panorama saved, ${width}\u00a0×\u00a0${height}${smaller ? ', smaller for this device' : ''}`;
  }, (error) => {
    worker.terminate();
    $('save').disabled = false;
    $('status').textContent = `The panorama is not saved: ${error.message}`;
  });
  workers.push(worker);
}

// ---- Draw

let waiting = false;
function draw() {
  if (waiting) return;
  waiting = true;
  requestAnimationFrame((time) => {
    waiting = false;
    paint(time);
  });
}

const LOOK = canvas.getAttribute('aria-label');
let before = 0;
function paint(time) {
  const mode = modes.find((input) => input.checked).value;
  const scale = Math.min(devicePixelRatio, 2);
  const [width, height] = [canvas.clientWidth * scale, canvas.clientHeight * scale].map(Math.round);
  if (canvas.width !== width || canvas.height !== height) Object.assign(canvas, { width, height });
  screen.clear();
  $('seam').disabled = !media || mode === 'file';
  $('hint').hidden = looked || !media || mode === 'file';
  canvas.classList.toggle('still', mode === 'file');
  canvas.setAttribute('aria-label', mode === 'file' ? 'The two round pictures from the camera' : LOOK);
  if (!media || !width) return;
  if (mode === 'file') return paintFile(width, height);
  if (time < turnEnd && !media.player) {
    view.yaw += Math.min(time - before, 50) * 0.004;
    before = time;
    draw();
  }
  const size = tangents(width, height);
  // A cell is not wider than 2 degrees.
  const [columns, rows] = size.map((tan) => 1 + Math.max(1, Math.ceil(tan / RADIANS)));
  const directions = viewDirections(view.yaw, view.pitch, view.fov, width / height, columns, rows);
  const [frame0, frame1] = media.player?.frames ?? [0, 0];
  const points = media.live.points(directions, frame0);
  if (frame1 !== frame0) {
    const lens1 = media.live.points(directions, frame1);
    for (let i = 0; i < points.length; i += 5) points.set(lens1.subarray(i + 2, i + 4), i + 2);
  }
  const corners = new Float32Array(columns * rows * 7);
  for (let i = 0; i < columns * rows; i++) {
    corners[7 * i] = (2 * (i % columns)) / (columns - 1) - 1;
    corners[7 * i + 1] = 1 - (2 * Math.floor(i / columns)) / (rows - 1);
    corners.set(points.subarray(5 * i, 5 * i + 5), 7 * i + 2);
  }
  screen.drawLenses(corners, columns);
  if (mode === 'corrected') screen.drawPanorama(view.yaw * RADIANS, view.pitch * RADIANS, size);
}

/** The two round pictures, side by side. */
function paintFile(width, height) {
  const fit = Math.min(1, (2 * height) / width);
  const up = (fit * width) / (2 * height);
  for (const [lens, left] of [[0, -fit], [1, 0]]) {
    const corners = [[0, 0], [1, 0], [0, 1], [1, 1]].flatMap(([x, y]) => [left + x * fit, up - 2 * y * up, x, y, x, y, 1 - lens]);
    screen.drawLenses(new Float32Array(corners), 2);
  }
}

/** The tangent of half the field of view, in x and y. */
function tangents(width, height) {
  const tan = Math.tan((view.fov / 2) * RADIANS);
  return [width, height].map((side) => (tan * side) / Math.max(width, height));
}

// ---- Look around

/** Returns false when the picture cannot move. */
function touched() {
  turnEnd = 0;
  if (canvas.classList.contains('still')) return false;
  return (looked = true);
}

function look(yaw, pitch) {
  if (!touched()) return;
  view.yaw = (view.yaw + yaw) % 360;
  view.pitch = Math.max(-90, Math.min(90, view.pitch + pitch));
  draw();
}

function zoom(factor) {
  if (!touched()) return;
  view.fov = Math.max(20, Math.min(120, view.fov / factor));
  draw();
}

/** The degrees for one pixel of the screen, at the centre. */
const degrees = () => (2 * Math.tan((view.fov / 2) * RADIANS)) / Math.max(canvas.clientWidth, canvas.clientHeight) / RADIANS;

const fingers = new Map();
canvas.onpointerdown = (event) => {
  canvas.setPointerCapture(event.pointerId);
  fingers.set(event.pointerId, event);
};
canvas.onpointermove = (event) => {
  const last = fingers.get(event.pointerId);
  if (!last) return;
  fingers.set(event.pointerId, event);
  const other = [...fingers].find(([id]) => id !== event.pointerId)?.[1];
  if (other) {
    const apart = (finger) => Math.hypot(finger.clientX - other.clientX, finger.clientY - other.clientY);
    return zoom(apart(event) / Math.max(1, apart(last)));
  }
  look((last.clientX - event.clientX) * degrees(), (event.clientY - last.clientY) * degrees());
};
canvas.onpointerup = canvas.onpointercancel = (event) => fingers.delete(event.pointerId);
canvas.addEventListener('wheel', (event) => {
  event.preventDefault();
  zoom(Math.exp(-event.deltaY * 0.001));
}, { passive: false });
canvas.onkeydown = (event) => {
  const step = view.fov / 12;
  const keys = {
    ArrowLeft: () => look(-step, 0), ArrowRight: () => look(step, 0), ArrowUp: () => look(0, step), ArrowDown: () => look(0, -step),
    ' ': () => media?.player && $('play').click(), '+': () => zoom(1.2), '=': () => zoom(1.2), '-': () => zoom(1 / 1.2),
  };
  if (!keys[event.key] || event.ctrlKey || event.metaKey) return;
  event.preventDefault();
  keys[event.key]();
};

/** Turns to the next place on the horizon where the picture goes from one lens to the other. */
$('seam').onclick = () => {
  if (media.seam) {
    Object.assign(view, media.seam);
    media.seam = null;
    return look(0, 0);
  }
  const yaws = Array.from({ length: 360 }, (_, n) => view.yaw + 20 + n);
  const horizon = new Float32Array(yaws.flatMap((yaw) => [Math.sin(yaw * RADIANS), 0, Math.cos(yaw * RADIANS)]));
  const points = media.live.points(horizon, media.player?.frames[0]);
  const next = yaws.findIndex((_, n) => n && points[5 * n + 4] >= 0.5 !== points[5 * n - 1] >= 0.5);
  if (next < 0) return;
  Object.assign(view, { yaw: yaws[next], pitch: 0, fov: 50 });
  look(0, 0);
};

// ---- The video

$('play').onclick = () => (media?.player?.playing ? media.player.pause() : media?.player?.play());
let resume = false;
$('time').oninput = () => {
  if (!media?.player) return;
  resume ||= media.player.playing;
  media.player.pause();
  media.player.seek($('time').valueAsNumber);
};
$('time').onchange = () => {
  if (resume) media?.player?.play();
  resume = false;
};

// ---- The page

for (const input of modes) {
  input.onchange = () => {
    turnEnd = 0;
    if (input.value === 'corrected' && media && !media.bands) stitch();
    draw();
  };
}
// The file dialog of a phone often does not know these files, and then the user cannot select them.
if (phone) $('file').removeAttribute('accept');
$('file').onchange = ({ target }) => {
  openFiles(target.files);
  // The same file again is also a change.
  target.value = '';
};
/** One file, or the two files of a video with a file for each lens. */
function openFiles(files) {
  const second = [...files].find((file) => /_10_[^_]*\.insv$/i.test(file.name));
  const first = [...files].find((file) => file !== second) ?? second;
  if (first) open(first, first.name, undefined, first === second ? undefined : second);
}
for (const button of examples) {
  button.onclick = () => example(button.dataset.example);
}
function example(name) {
  const loaded = fetch(`examples/${name}.insp`).then((response) => {
    if (!response.ok) throw new Error('The example did not load. Try again.');
    return response.blob();
  });
  open(loaded, { mist: 'Mist', terrace: 'Terrace' }[name], name);
}

const drags = (event) => event.dataTransfer?.types.includes('Files');
addEventListener('dragover', (event) => {
  if (!drags(event)) return;
  event.preventDefault();
  document.body.classList.add('dragging');
});
addEventListener('dragleave', (event) => event.relatedTarget || document.body.classList.remove('dragging'));
addEventListener('drop', (event) => {
  if (!drags(event)) return;
  event.preventDefault();
  document.body.classList.remove('dragging');
  openFiles(event.dataTransfer.files);
});
new ResizeObserver(draw).observe(canvas);

const ready = init();
try {
  screen = new Screen(canvas);
} catch (error) {
  start();
  $('message').textContent = error.message;
  $('message').hidden = false;
}
