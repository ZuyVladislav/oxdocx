const statusDot = document.getElementById("status-dot");
const statusText = document.getElementById("status-text");
const versionPill = document.getElementById("version-pill");
const dropzone = document.getElementById("dropzone");
const fileInput = document.getElementById("file-input");
const sampleBtn = document.getElementById("sample-btn");
const rerenderBtn = document.getElementById("rerender-btn");
const downloadBtn = document.getElementById("download-btn");
const openTabBtn = document.getElementById("open-tab-btn");
const revisionsSel = document.getElementById("revisions-select");
const commentsSel = document.getElementById("comments-select");
const pdfACheck = document.getElementById("pdfa-check");
const evalFieldsCheck = document.getElementById("eval-fields-check");
const metricTime = document.getElementById("metric-time");
const metricPages = document.getElementById("metric-pages");
const metricInSize = document.getElementById("metric-in-size");
const metricOutSize = document.getElementById("metric-out-size");
const previewTitle = document.getElementById("preview-title");
const previewEmpty = document.getElementById("preview-empty");
const previewFrame = document.getElementById("preview-frame");
const errorBanner = document.getElementById("error-banner");

let workerReady = false;
let currentFile = null; // { name: string, bytes: Uint8Array }
let currentPdfUrl = null;
let currentPdfName = "output.pdf";
let jobCounter = 0;

function formatBytes(n) {
  if (!Number.isFinite(n)) return "-";
  if (n < 1024) return `${n} B`;
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KB`;
  return `${(n / (1024 * 1024)).toFixed(2)} MB`;
}

function setStatus(state, message) {
  statusDot.className = `dot ${state}`;
  statusText.textContent = message;
}

function showError(msg) {
  if (!msg) {
    errorBanner.classList.remove("visible");
    errorBanner.textContent = "";
    return;
  }
  errorBanner.textContent = msg;
  errorBanner.classList.add("visible");
}

const worker = new Worker("./worker.js", { type: "module" });

worker.onmessage = (event) => {
  const msg = event.data;
  if (!msg) return;

  if (msg.type === "status" || msg.type === "progress") {
    setStatus("loading", msg.message);
    return;
  }

  if (msg.type === "ready") {
    workerReady = true;
    versionPill.textContent = `v${msg.version}`;
    setStatus("ready", `Ready (${msg.faceCount} open-source font faces loaded in ${msg.initMs} ms)`);
    sampleBtn.disabled = false;
    if (currentFile) {
      convertCurrentFile();
    }
    return;
  }

  if (msg.type === "error") {
    setStatus("error", msg.message);
    showError(msg.message);
    return;
  }

  if (msg.type === "convert-error") {
    setStatus("ready", "Conversion failed");
    showError(msg.message);
    rerenderBtn.disabled = !currentFile;
    return;
  }

  if (msg.type === "result") {
    showError(null);
    if (currentPdfUrl) {
      URL.revokeObjectURL(currentPdfUrl);
    }
    const blob = new Blob([msg.pdfBytes], { type: "application/pdf" });
    currentPdfUrl = URL.createObjectURL(blob);
    currentPdfName = msg.filename.replace(/\.docx$/i, "") + ".pdf";

    previewTitle.textContent = `${currentPdfName} (${msg.pages} ${msg.pages === 1 ? "page" : "pages"})`;
    previewEmpty.style.display = "none";
    previewFrame.src = currentPdfUrl;
    previewFrame.classList.add("visible");

    metricTime.textContent = `${msg.elapsedMs} ms`;
    metricPages.textContent = String(msg.pages);
    metricInSize.textContent = formatBytes(msg.inputBytes);
    metricOutSize.textContent = formatBytes(msg.outputBytes);

    downloadBtn.disabled = false;
    openTabBtn.disabled = false;
    rerenderBtn.disabled = false;
    setStatus("ready", `Rendered ${msg.pages}p in ${msg.elapsedMs} ms (0 bytes sent over network)`);
  }
};

function convertCurrentFile() {
  if (!currentFile) return;
  if (!workerReady) {
    setStatus("loading", "Waiting for WebAssembly engine to finish loading...");
    return;
  }
  showError(null);
  rerenderBtn.disabled = true;
  setStatus("loading", `Converting ${currentFile.name} locally in WebAssembly...`);
  const copy = new Uint8Array(currentFile.bytes);
  jobCounter += 1;
  worker.postMessage(
    {
      type: "convert",
      id: jobCounter,
      filename: currentFile.name,
      bytes: copy,
      revisions: revisionsSel.value,
      comments: commentsSel.value,
      pdfA: pdfACheck.checked,
      evalFields: evalFieldsCheck.checked,
    },
    [copy.buffer]
  );
}

async function handleFile(file) {
  if (!file) return;
  if (!file.name.toLowerCase().endsWith(".docx")) {
    showError("Please select a valid .docx file.");
    return;
  }
  const buf = new Uint8Array(await file.arrayBuffer());
  currentFile = { name: file.name, bytes: buf };
  rerenderBtn.disabled = false;
  convertCurrentFile();
}

dropzone.addEventListener("click", () => fileInput.click());
dropzone.addEventListener("keydown", (e) => {
  if (e.key === "Enter" || e.key === " ") {
    e.preventDefault();
    fileInput.click();
  }
});

fileInput.addEventListener("change", (e) => {
  const file = e.target.files?.[0];
  if (file) handleFile(file);
  fileInput.value = "";
});

dropzone.addEventListener("dragover", (e) => {
  e.preventDefault();
  dropzone.classList.add("dragover");
});

dropzone.addEventListener("dragleave", () => {
  dropzone.classList.remove("dragover");
});

dropzone.addEventListener("drop", (e) => {
  e.preventDefault();
  dropzone.classList.remove("dragover");
  const file = e.dataTransfer?.files?.[0];
  if (file) handleFile(file);
});

sampleBtn.addEventListener("click", async () => {
  try {
    showError(null);
    setStatus("loading", "Loading built-in sample.docx...");
    const res = await fetch("./sample.docx");
    if (!res.ok) throw new Error(`HTTP ${res.status}`);
    const bytes = new Uint8Array(await res.arrayBuffer());
    currentFile = { name: "sample.docx", bytes };
    convertCurrentFile();
  } catch (err) {
    showError(`Could not load sample.docx: ${err?.message || String(err)}`);
  }
});

rerenderBtn.addEventListener("click", () => convertCurrentFile());
revisionsSel.addEventListener("change", () => currentFile && convertCurrentFile());
commentsSel.addEventListener("change", () => currentFile && convertCurrentFile());
pdfACheck.addEventListener("change", () => currentFile && convertCurrentFile());
evalFieldsCheck.addEventListener("change", () => currentFile && convertCurrentFile());

downloadBtn.addEventListener("click", () => {
  if (!currentPdfUrl) return;
  const a = document.createElement("a");
  a.href = currentPdfUrl;
  a.download = currentPdfName;
  a.click();
});

openTabBtn.addEventListener("click", () => {
  if (!currentPdfUrl) return;
  window.open(currentPdfUrl, "_blank", "noopener,noreferrer");
});
