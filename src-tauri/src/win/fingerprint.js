// Fingerprinting protection (fingerprint.rs), in every frame of a page before
// its own scripts: what a page reads back from its drawings and sounds is
// slightly off, differently in every tab and on every site, and the PC looks
// like many others. What is drawn and heard stays as it is.
//
// The page can change every built-in after this has run: what is needed
// later is taken now.
(function (s0, s1, s2, s3) {
  "use strict";
  if (location.origin === "http://tauri.localhost") return;
  const { apply, defineProperty, getOwnPropertyDescriptor } = Reflect;
  // Is this in place already (fingerprint.rs)? Only who knows the tab's secret
  // gets an answer to that.
  const secret = `${s0} ${s1} ${s2} ${s3}`;
  const { toString } = Function.prototype;
  if (apply(toString, toString, [secret]) === true) return;
  const { imul, trunc, abs } = Math;
  const { includes } = String.prototype;
  const { then } = Promise.prototype;
  const { createElement } = Document.prototype;
  const { isView } = ArrayBuffer;
  const [Bytes, Words, Pixels, Offscreen] = [Uint8ClampedArray, Uint32Array, ImageData, OffscreenCanvas];

  // ---- the noise: a function of the tab, the site in the address bar, the
  // place and what is there, so reading twice or averaging tells nothing

  const mix = (h, v) => {
    h = imul(h ^ v, 0x9e3779b1);
    h = imul(h ^ (h >>> 15), 0x85ebca6b);
    return h ^ (h >>> 13);
  };
  const above = location.ancestorOrigins;
  const site = above.length ? above[above.length - 1] : location.origin;
  let key = s0;
  for (let i = 0; i < site.length; i++) key = mix(key, site.charCodeAt(i));
  for (const s of [s1, s2, s3]) key = mix(key, s);

  // One in four pixels on an edge (where text and curves differ from PC to
  // PC) has the lowest bit of a colour changed. The first `pad` rows and
  // columns are there to compare with only.
  const stir = (px, w, h, x0, y0, pad) => {
    for (let y = h - 1; y >= pad; y--)
      for (let x = w - 1, i = y * w + x; x >= pad; x--, i--) {
        const p = px[i];
        if (!(p >>> 24) || ((!x || p === px[i - 1]) && (!y || p === px[i - w]))) continue;
        const n = mix(mix(mix(key, x0 + x), y0 + y), p);
        if (!(n & 3)) px[i] = p ^ (1 << (8 * ((n >>> 2) % 3)));
      }
  };

  // ---- functions that look like the browser's own

  const own = (kept) => {
    for (const f of ["get", "set", "has"]) defineProperty(kept, f, { value: kept[f] });
    return kept;
  };
  const real = own(new WeakMap());
  const wrap = (where, name, does, part = "value") => {
    const p = where && getOwnPropertyDescriptor(where, name);
    const f = p && p[part];
    if (!f) return;
    p[part] = new Proxy(f, { __proto__: null, apply: does });
    real.set(p[part], f);
    defineProperty(where, name, p);
  };
  const getter = (where, name) => {
    const { get } = getOwnPropertyDescriptor(where, name);
    return (of) => apply(get, of, []);
  };
  wrap(Function.prototype, "toString", (f, of, args) => args[0] === secret || apply(f, real.get(of) || of, args));

  // ---- drawings: those with text, curves or 3D in them. Pictures come back
  // as they were put in.

  const drawn = own(new WeakMap()); // canvas → its context
  const flat = [CanvasRenderingContext2D, OffscreenCanvasRenderingContext2D];
  for (const { prototype: ctx } of flat) {
    const canvasOf = getter(ctx, "canvas");
    const { getImageData } = ctx;
    const mark = (c) => {
      const canvas = canvasOf(c);
      if (!drawn.has(canvas)) drawn.set(canvas, c);
    };
    for (const name of ["fillText", "strokeText", "fill", "stroke"])
      wrap(ctx, name, (f, c, args) => {
        const r = apply(f, c, args);
        mark(c);
        return r;
      });
    wrap(ctx, "drawImage", (f, c, args) => {
      const r = apply(f, c, args);
      if (drawn.has(args[0])) mark(c);
      return r;
    });
    wrap(ctx, "getImageData", (f, c, args) => {
      let ours = false;
      try {
        ours = args.length > 3 && drawn.has(canvasOf(c));
      } catch {}
      if (!ours) return apply(f, c, args);
      const as = [args[0], args[1], args[2], args[3], args[4]];
      for (let i = 0; i < 4; i++) as[i] = trunc(+as[i]);
      try {
        let [x, y, w, h] = as;
        if (w < 0) x += w;
        if (h < 0) y += h;
        w = abs(w);
        h = abs(h);
        if (w && h) return read(getImageData, c, x, y, w, h, as[4]);
      } catch {}
      // (With the browser's own complaint.)
      return apply(f, c, as);
    });
  }

  // The part of a drawing at (x, y), with noise in it.
  const read = (f, c, x, y, w, h, how) => {
    const all = apply(f, c, [x - 1, y - 1, w + 1, h + 1, how]);
    const like = { __proto__: null, colorSpace: all.colorSpace, pixelFormat: all.pixelFormat };
    const part = new Pixels(w, h, like);
    const [from, to] = [all.data, part.data];
    if (!(from instanceof Bytes)) {
      // (Colours as fractions: a new kind few pages ask for.)
      for (let j = 0, i = 4 * (w + 2); j < to.length; j++, i++) {
        if (j && j % (4 * w) === 0) i += 4;
        to[j] = from[i] && from[i] !== from[i - 4] ? from[i] + (mix(mix(key, j), 1) & 1) / 512 : from[i];
      }
      return part;
    }
    const [px, out] = [new Words(from.buffer), new Words(to.buffer)];
    stir(px, w + 1, h + 1, x - 1, y - 1, 1);
    for (let j = 0, i = w + 2; j < out.length; j++, i++) {
      if (j && j % w === 0) i++;
      out[j] = px[i];
    }
    return part;
  };

  // A picture file of a drawing is made from a copy with noise in it.
  const files = (canvas, ctx, names, make) => {
    const [width, height] = [getter(canvas, "width"), getter(canvas, "height")];
    const [draw, get] = [real.get(ctx.drawImage), real.get(ctx.getImageData)];
    const { putImageData: put } = ctx;
    const { getContext } = canvas;
    const copy = (from) => {
      const c = drawn.get(from);
      const [w, h] = [width(from), height(from)];
      const is = c.getContextAttributes();
      const to = make();
      [to.width, to.height] = [w, h];
      const colorSpace = c.drawingBufferColorSpace || is.colorSpace;
      const how = { __proto__: null, alpha: is.alpha, colorSpace, willReadFrequently: true };
      const pen = apply(getContext, to, ["2d", how]);
      apply(draw, pen, [from, 0, 0]);
      apply(put, pen, [read(get, pen, 0, 0, w, h), 0, 0]);
      return to;
    };
    for (const name of names)
      wrap(canvas, name, (f, from, args) => {
        let of = from;
        try {
          if (drawn.has(from)) of = copy(from);
        } catch {}
        return apply(f, of, args);
      });
    const { WebGLRenderingContext: Gl, WebGL2RenderingContext: Gl2 } = self;
    wrap(canvas, "getContext", (f, of, args) => {
      const c = apply(f, of, args);
      if (c && ((Gl && c instanceof Gl) || (Gl2 && c instanceof Gl2))) drawn.set(of, c);
      return c;
    });
  };
  const page = () => apply(createElement, document, ["canvas"]);
  files(HTMLCanvasElement.prototype, flat[0].prototype, ["toDataURL", "toBlob"], page);
  files(Offscreen.prototype, flat[1].prototype, ["convertToBlob"], () => new Offscreen(1, 1));

  // ---- 3D

  // A common card of the same maker: pages choose their quality by it.
  const CARDS = [
    ["NVIDIA", "NVIDIA", "NVIDIA GeForce GTX 1060 6GB (0x00001C03)"],
    ["Intel", "Intel", "Intel(R) UHD Graphics 620 (0x00005917)"],
    ["AMD", "AMD", "AMD Radeon(TM) Graphics (0x00001638)"],
    ["Adreno", "Qualcomm", "Qualcomm(R) Adreno(TM) 690 GPU (0x36333630)"],
  ];
  const card = (name) => {
    for (const [has, maker, model] of CARDS)
      if (apply(includes, name, [has])) return `ANGLE (${maker}, ${model} Direct3D11 vs_5_0 ps_5_0, D3D11)`;
    return name;
  };
  for (const kind of [self.WebGLRenderingContext, self.WebGL2RenderingContext]) {
    const gl = kind && kind.prototype;
    if (!gl) continue;
    const { getParameter } = gl;
    // UNMASKED_RENDERER_WEBGL
    wrap(gl, "getParameter", (f, c, args) => {
      const r = apply(f, c, args);
      return args[0] === 37446 && typeof r === "string" ? card(r) : r;
    });
    // The picture on the page, RGBA in bytes. (Not a few pixels, nor what is
    // drawn out of sight: that is how pages find what was clicked.)
    wrap(gl, "readPixels", (f, c, args) => {
      const r = apply(f, c, args);
      try {
        const [x, y, w, h, format, type, to, skip = 0] = args;
        if (w * h < 4096 || format !== 6408 || type !== 5121 || !isView(to)) return r;
        if (apply(getParameter, c, [36006])) return r;
        stir(new Words(to.buffer, to.byteOffset + skip, w * h), w, h, x, y, 0);
      } catch {}
      return r;
    });
  }

  // ---- sounds: those computed out of hearing, and what an analyser says

  const waver = (data, n) => {
    for (let i = 0; i < data.length; i++) data[i] *= 1 + ((mix(mix(key, i), n) & 255) - 128) * 1e-6;
  };
  if (self.OfflineAudioContext) {
    const { getChannelData } = AudioBuffer.prototype;
    const done = own(new WeakMap());
    const stirred = (sound) => {
      if (sound && !done.has(sound)) {
        done.set(sound, true);
        for (let n = 0; n < sound.numberOfChannels; n++) waver(apply(getChannelData, sound, [n]), n);
      }
      return sound;
    };
    wrap(OfflineAudioContext.prototype, "startRendering", (f, c, args) => apply(then, apply(f, c, args), [stirred]));
    wrap(OfflineAudioCompletionEvent.prototype, "renderedBuffer", (f, e, args) => stirred(apply(f, e, args)), "get");
    for (const name of ["getFloatFrequencyData", "getFloatTimeDomainData"])
      wrap(AnalyserNode.prototype, name, (f, c, args) => {
        apply(f, c, args);
        waver(args[0], 0);
      });
  }

  // ---- the PC: a screen as large as the window, and a common processor

  const outer = { width: getter(self, "outerWidth"), height: getter(self, "outerHeight") };
  for (const [name, side, usual] of [
    ["width", "width", 1920],
    ["height", "height", 1080],
    ["availWidth", "width", 1920],
    ["availHeight", "height", 1080],
  ])
    wrap(Screen.prototype, name, (f, of, args) => (apply(f, of, args), outer[side](self) || usual), "get");
  for (const name of ["availLeft", "availTop"]) wrap(Screen.prototype, name, (f, of, args) => (apply(f, of, args), 0), "get");
  const atMost8 = (f, of, args) => {
    const n = apply(f, of, args);
    return n >= 8 ? 8 : n >= 4 ? 4 : n;
  };
  wrap(Navigator.prototype, "hardwareConcurrency", atMost8, "get");
  wrap(Navigator.prototype, "deviceMemory", atMost8, "get");
})
