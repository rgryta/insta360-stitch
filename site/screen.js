// Draws a photo or a video with WebGL 2: the two pictures of the lenses, and over them the stitched rows of a photo.

const LENSES = [`#version 300 es
layout(location = 0) in vec2 place;
layout(location = 1) in vec4 at;
layout(location = 2) in float weight;
out vec4 v_at;
out float v_weight;
void main() {
  gl_Position = vec4(place, 0, 1);
  v_at = at;
  v_weight = weight;
}`, `#version 300 es
precision highp float;
uniform sampler2D lens0, lens1;
in vec4 v_at;
in float v_weight;
out vec4 colour;
void main() {
  // A Bullet Time clip has no picture above y = 0.
  vec3 a = texture(lens0, v_at.xy).rgb * step(0.0, v_at.y), b = texture(lens1, v_at.zw).rgb * step(0.0, v_at.w);
  colour = vec4(mix(b, a, clamp(v_weight, 0.0, 1.0)), 1);
}`];

const PANORAMA = [`#version 300 es
out vec2 v_place;
void main() {
  v_place = vec2(gl_VertexID & 1, gl_VertexID >> 1) * 4.0 - 1.0;
  gl_Position = vec4(v_place, 0, 1);
}`, `#version 300 es
precision highp float;
uniform sampler2D panorama;
uniform vec2 angles, size;
in vec2 v_place;
out vec4 colour;
const float PI = 3.14159265358979;
void main() {
  vec3 d = normalize(vec3(v_place * size, 1));
  float up = d.y * cos(angles.y) + d.z * sin(angles.y);
  float front = d.z * cos(angles.y) - d.y * sin(angles.y);
  vec2 at = vec2(0.5 + (atan(d.x, front) + angles.x) / (2.0 * PI), 0.5 - asin(clamp(up, -1.0, 1.0)) / PI);
  // The angle jumps from the right edge to the left edge: without this, the small copies of the picture show a line.
  vec2 dx = dFdx(at), dy = dFdy(at);
  dx.x -= round(dx.x);
  dy.x -= round(dy.x);
  colour = textureGrad(panorama, at, dx, dy);
  // This row is not stitched yet.
  if (colour.a < 0.99) discard;
}`];

export class Screen {
  constructor(canvas) {
    const gl = canvas.getContext('webgl2', { alpha: false, antialias: false });
    if (!gl) throw new Error('This browser has no WebGL 2, and the page needs it to show the photo.');
    this.gl = gl;
    this.limit = gl.getParameter(gl.MAX_TEXTURE_SIZE);
    this.lenses = program(gl, LENSES);
    this.panorama = program(gl, PANORAMA);
    gl.useProgram(this.lenses);
    gl.uniform1i(gl.getUniformLocation(this.lenses, 'lens0'), 0);
    this.lens1 = gl.getUniformLocation(this.lenses, 'lens1');
    gl.useProgram(this.panorama);
    gl.uniform1i(gl.getUniformLocation(this.panorama, 'panorama'), 2);
    this.angles = gl.getUniformLocation(this.panorama, 'angles');
    this.size = gl.getUniformLocation(this.panorama, 'size');
    this.mesh = gl.createVertexArray();
    this.empty = gl.createVertexArray();
    gl.bindVertexArray(this.mesh);
    this.corners = gl.createBuffer();
    this.cells = gl.createBuffer();
    gl.bindBuffer(gl.ARRAY_BUFFER, this.corners);
    gl.bindBuffer(gl.ELEMENT_ARRAY_BUFFER, this.cells);
    for (const [index, count, offset] of [[0, 2, 0], [1, 4, 2], [2, 1, 6]]) {
      gl.enableVertexAttribArray(index);
      gl.vertexAttribPointer(index, count, gl.FLOAT, false, 28, offset * 4);
    }
    this.textures = [null, null, null];
    /** For a video: the next pictures, until `swap` shows them. */
    this.next = [];
  }

  /** Makes the texture `unit` and removes the old one first: a photo needs hundreds of MB. */
  texture(unit, width, height) {
    const { gl } = this;
    gl.activeTexture(gl.TEXTURE0 + unit);
    gl.deleteTexture(this.textures[unit]);
    this.textures[unit] = null;
    if (!width) return;
    this.textures[unit] = gl.createTexture();
    gl.bindTexture(gl.TEXTURE_2D, this.textures[unit]);
    const levels = 1 + Math.floor(Math.log2(Math.max(width, height)));
    gl.texStorage2D(gl.TEXTURE_2D, levels, gl.RGBA8, width, height);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.LINEAR);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, unit === 2 ? gl.REPEAT : gl.CLAMP_TO_EDGE);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE);
  }

  /** The texture is complete: a view with less detail gets smaller copies of it, and it does not flicker. */
  finish(unit) {
    const { gl } = this;
    gl.activeTexture(gl.TEXTURE0 + unit);
    gl.generateMipmap(gl.TEXTURE_2D);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.LINEAR_MIPMAP_LINEAR);
  }

  setLenses(pictures) {
    const { gl } = this;
    this.clearVideo();
    this.texture(2);
    pictures.forEach((picture, unit) => {
      this.texture(unit, picture.width, picture.height);
      gl.texSubImage2D(gl.TEXTURE_2D, 0, 0, 0, gl.RGBA, gl.UNSIGNED_BYTE, picture);
      this.finish(unit);
    });
  }

  clearVideo() {
    this.next.forEach((texture) => this.gl.deleteTexture(texture));
    this.next = [];
    this.sideBySide = false;
  }

  /** Makes the textures for `count` videos: one video has the two lenses side by side. */
  setVideos(count) {
    const { gl } = this;
    this.clearVideo();
    this.sideBySide = count === 1;
    for (const unit of [0, 1, 2]) this.texture(unit);
    const make = () => {
      const texture = gl.createTexture();
      gl.bindTexture(gl.TEXTURE_2D, texture);
      gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.LINEAR);
      for (const wrap of [gl.TEXTURE_WRAP_S, gl.TEXTURE_WRAP_T]) gl.texParameteri(gl.TEXTURE_2D, wrap, gl.CLAMP_TO_EDGE);
      return texture;
    };
    for (let unit = 0; unit < count; unit++) {
      this.textures[unit] = make();
      this.next[unit] = make();
    }
  }

  /** Puts the picture that `video` shows now in the next texture. */
  upload(unit, video) {
    const { gl } = this;
    gl.activeTexture(gl.TEXTURE0 + unit);
    gl.bindTexture(gl.TEXTURE_2D, this.next[unit]);
    gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, gl.RGBA, gl.UNSIGNED_BYTE, video);
    gl.bindTexture(gl.TEXTURE_2D, this.textures[unit]);
  }

  swap() {
    const { gl } = this;
    this.next.forEach((texture, unit) => {
      this.next[unit] = this.textures[unit];
      this.textures[unit] = texture;
      gl.activeTexture(gl.TEXTURE0 + unit);
      gl.bindTexture(gl.TEXTURE_2D, texture);
    });
  }

  setRows(width, firstRow, rows, data) {
    const { gl } = this;
    gl.activeTexture(gl.TEXTURE2);
    gl.texSubImage2D(gl.TEXTURE_2D, 0, 0, firstRow, width, rows, gl.RGBA, gl.UNSIGNED_BYTE, data);
  }

  /** `corners`: 7 values each (the place on the screen, the 5 values of `LiveView.points`), `columns` in each row. */
  drawLenses(corners, columns) {
    const { gl } = this;
    const rows = corners.length / 7 / columns;
    if (this.sideBySide) {
      for (let i = 0; i < corners.length; i += 7) {
        corners[i + 2] /= 2;
        corners[i + 4] = 0.5 + corners[i + 4] / 2;
      }
    }
    const cells = [];
    for (let row = 0; row < rows - 1; row++) {
      for (let column = 0; column < columns - 1; column++) {
        const at = row * columns + column;
        cells.push(at, at + 1, at + columns, at + 1, at + columns, at + columns + 1);
      }
    }
    gl.useProgram(this.lenses);
    gl.uniform1i(this.lens1, this.sideBySide ? 0 : 1);
    gl.bindVertexArray(this.mesh);
    gl.bufferData(gl.ARRAY_BUFFER, corners, gl.STREAM_DRAW);
    gl.bufferData(gl.ELEMENT_ARRAY_BUFFER, new Uint32Array(cells), gl.STREAM_DRAW);
    gl.drawElements(gl.TRIANGLES, cells.length, gl.UNSIGNED_INT, 0);
  }

  /** `yaw` and `pitch` in radians, `size`: the tangent of half the field of view, in x and y. */
  drawPanorama(yaw, pitch, size) {
    const { gl } = this;
    gl.useProgram(this.panorama);
    gl.bindVertexArray(this.empty);
    gl.uniform2f(this.angles, yaw, pitch);
    gl.uniform2f(this.size, ...size);
    gl.drawArrays(gl.TRIANGLES, 0, 3);
  }

  clear() {
    const { gl } = this;
    gl.viewport(0, 0, gl.drawingBufferWidth, gl.drawingBufferHeight);
    gl.clearColor(0, 0, 0, 1);
    gl.clear(gl.COLOR_BUFFER_BIT);
  }
}

function program(gl, sources) {
  const made = gl.createProgram();
  for (const [i, source] of sources.entries()) {
    const shader = gl.createShader([gl.VERTEX_SHADER, gl.FRAGMENT_SHADER][i]);
    gl.shaderSource(shader, source);
    gl.compileShader(shader);
    gl.attachShader(made, shader);
  }
  gl.linkProgram(made);
  if (!gl.getProgramParameter(made, gl.LINK_STATUS)) throw new Error(`WebGL: ${gl.getProgramInfoLog(made)}`);
  return made;
}
