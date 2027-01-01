/** Plays the videos of the two lenses together. `show([frame0, frame1])` runs when new pictures are on the screen. */
export class Player {
  playing = false;
  frames = [0, 0];
  #screen; #videos; #fps; #count; #show; #change;
  #waiting = null;
  #seeking = false;
  #closed = false;
  #next = [-1, -1];
  #shown = 0;

  static async open(recording, screen, show, change) {
    const player = new Player();
    player.#screen = screen;
    player.#fps = recording.fps;
    player.#count = recording.frameCount;
    player.#show = show;
    player.#change = change;
    player.#videos = recording.lensVideos.map((blob, n) => {
      const video = document.createElement('video');
      Object.assign(video, { muted: n > 0, playsInline: true, preload: 'auto', src: URL.createObjectURL(blob) });
      return video;
    });
    try {
      await Promise.all(player.#videos.map((video) => new Promise((resolve, reject) => {
        video.onloadeddata = resolve;
        video.onerror = () => reject(new Error(video.error.code === 4 || video.error.code === 3
          ? 'This browser cannot play the video. Most cameras record H.265, and not each browser has it: try Chrome, Edge or Safari. You can also open the small copy of the video (.lrv) from the same folder.'
          : 'The video did not load. Open it again.'));
      })));
    } catch (error) {
      player.close();
      throw error;
    }
    player.#videos[0].onended = () => player.pause();
    return player;
  }

  close() {
    this.#closed = true;
    this.playing = false;
    for (const video of this.#videos) {
      video.onerror = video.onended = null;
      video.pause();
      URL.revokeObjectURL(video.src);
      video.removeAttribute('src');
      video.load();
    }
  }

  /** Shows a frame. During a drag, only the newest position counts. */
  async seek(frame) {
    this.#waiting = Math.max(0, Math.min(this.#count - 1, frame));
    if (this.#seeking) return;
    this.#seeking = true;
    while (this.#waiting !== null && !this.#closed) {
      const next = this.#waiting;
      this.#waiting = null;
      await Promise.all(this.#videos.map((video) => new Promise((done) => {
        video.onseeked = done;
        // The middle of the frame: its start can also give the frame before it.
        video.currentTime = (next + 0.5) / this.#fps;
      })));
      if (this.#closed) return;
      this.#videos.forEach((video, n) => this.#screen.upload(n, video));
      this.#swap([next, next]);
    }
    this.#seeking = false;
  }

  async play() {
    if (this.playing) return;
    if (this.frames[0] >= this.#count - 2) await this.seek(0);
    this.playing = true;
    this.#next = [-1, -1];
    this.#change();
    this.#videos.forEach((video, n) => this.#listen(video, n));
    try {
      await Promise.all(this.#videos.map((video) => video.play()));
    } catch {
      this.pause();
    }
  }

  pause() {
    if (!this.playing) return;
    this.playing = false;
    for (const video of this.#videos) {
      video.pause();
      video.playbackRate = 1;
    }
    this.#change();
    // The two videos do not stop at the same frame.
    this.seek(this.frames[0]);
  }

  #listen(video, n) {
    video.requestVideoFrameCallback((now, { mediaTime }) => {
      if (!this.playing) return;
      this.#listen(video, n);
      this.#screen.upload(n, video);
      this.#next[n] = Math.max(0, Math.min(this.#count - 1, Math.round(mediaTime * this.#fps)));
      const [a, b] = this.#videos.length === 1 ? [this.#next[0], this.#next[0]] : this.#next;
      // The lenses can differ by 1/60 s, which is 0 frames at 30 frames/s. A slow device can skip different frames of the
      // two lenses: then it shows the two that it has. Each lens gets the rotation of its own frame.
      const together = Math.abs(a - b) <= Math.floor(this.#fps / 60 + 0.01);
      if (a >= 0 && b >= 0 && (together || now - this.#shown > 100)) this.#swap([a, b], now);
      if (n === 1) this.#follow(video);
    });
  }

  /** Lens 0 has the sound and keeps the time. The other video goes faster or slower to stay with it. */
  #follow(video) {
    const late = this.#videos[0].currentTime - video.currentTime;
    if (Math.abs(late) > 0.5) video.currentTime += late;
    const rate = Math.abs(late) < 0.002 ? 1 : Math.max(0.8, Math.min(1.2, 1 + 4 * late));
    if (video.playbackRate !== rate) video.playbackRate = rate;
  }

  #swap(frames, now = performance.now()) {
    this.#screen.swap();
    this.#shown = now;
    this.frames = frames;
    this.#show();
  }
}
