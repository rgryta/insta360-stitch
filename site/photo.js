/** Decodes the photo, or the part `[x, y, width, height]` of it, with its own colours. `size`: the output size. */
export function decode(source, part, size) {
  const options = { colorSpaceConversion: 'none', premultiplyAlpha: 'none' };
  if (size) Object.assign(options, { resizeWidth: size[0], resizeHeight: size[1], resizeQuality: 'high' });
  return part ? createImageBitmap(source, ...part, options) : createImageBitmap(source, options);
}
