import init, {
  convert_docx_to_pdf,
  init_engine,
  register_font,
  version,
} from "./pkg/oxdocx_wasm.js";

let ready = false;
let engineVersion = "2.0.0";

async function boot() {
  const t0 = performance.now();
  self.postMessage({ type: "status", stage: "wasm", message: "Loading WebAssembly runtime..." });
  await init();
  engineVersion = version();

  self.postMessage({ type: "status", stage: "fonts", message: "Fetching 21 open-source font faces..." });
  const manifestRes = await fetch("./fonts/manifest.json");
  if (!manifestRes.ok) {
    throw new Error(`Failed to fetch font manifest (${manifestRes.status})`);
  }
  const fontFiles = await manifestRes.json();

  let loadedCount = 0;
  const buffers = await Promise.all(
    fontFiles.map(async (name) => {
      const res = await fetch(`./fonts/${name}`);
      if (!res.ok) {
        throw new Error(`Failed to load font ${name} (${res.status})`);
      }
      const buf = new Uint8Array(await res.arrayBuffer());
      loadedCount += 1;
      self.postMessage({
        type: "progress",
        loaded: loadedCount,
        total: fontFiles.length,
        message: `Loading open-source fonts (${loadedCount}/${fontFiles.length})...`,
      });
      return [name, buf];
    })
  );

  for (const [name, bytes] of buffers) {
    register_font(name, bytes);
  }
  const faceCount = init_engine();
  ready = true;
  const initMs = Math.round(performance.now() - t0);
  self.postMessage({
    type: "ready",
    version: engineVersion,
    faceCount,
    initMs,
  });
}

const bootPromise = boot().catch((err) => {
  self.postMessage({
    type: "error",
    message: `Engine initialization failed: ${err?.message || String(err)}`,
  });
});

self.onmessage = async (event) => {
  const msg = event.data;
  if (!msg || msg.type !== "convert") {
    return;
  }
  if (!ready) {
    await bootPromise;
    if (!ready) {
      return;
    }
  }
  const { id, filename, bytes, revisions, comments, pdfA, evalFields } = msg;
  const t0 = performance.now();
  try {
    const input = bytes instanceof Uint8Array ? bytes : new Uint8Array(bytes);
    const result = convert_docx_to_pdf(
      input,
      revisions || "accept",
      comments || "hide",
      Boolean(pdfA),
      Boolean(evalFields)
    );
    const pdfBytes = result[0];
    const pages = result[1];
    const elapsedMs = Math.round(performance.now() - t0);
    self.postMessage(
      {
        type: "result",
        id,
        filename,
        pdfBytes,
        pages,
        elapsedMs,
        inputBytes: input.byteLength,
        outputBytes: pdfBytes.byteLength,
      },
      [pdfBytes.buffer]
    );
  } catch (err) {
    self.postMessage({
      type: "convert-error",
      id,
      filename,
      message: err?.message || String(err),
    });
  }
};
