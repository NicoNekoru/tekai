import { getDocument, PDFWorker } from "./pdfjs/build/pdf.mjs";
import { EventBus, PDFViewer, PDFLinkService, PDFFindController } from "./pdfjs/web/pdf_viewer.mjs";
import { createPdfReloader } from "./pdf-reloader.mjs";

const FINISHED = 3;
/** Show the new document even if a heavy page is still being drawn. */
const PREPARE_LIMIT_MS = 1500;

export async function start(vscode) {
const $ = (id) => document.getElementById(id);
// VS Code webview workers cannot import a vscode-resource module. Fetch the
// self-contained worker on the main thread and start it from a blob instead.
const workerResponse = await fetch(new URL("./pdfjs/build/pdf.worker.mjs", import.meta.url));
if (!workerResponse.ok) { throw new Error(`Could not load PDF worker: ${workerResponse.status}`); }
const workerUrl = URL.createObjectURL(new Blob([await workerResponse.text()], { type: "text/javascript" }));
const workerPort = new Worker(workerUrl, { type: "module" });
const worker = new PDFWorker({ port: workerPort });
window.addEventListener("unload", () => { worker.destroy(); workerPort.terminate(); URL.revokeObjectURL(workerUrl); });

/** The view on screen. Undefined only until the first document is ready. */
let shown;
let pending;
/** Where the reader is in the full document. Fragments never change it. */
let place = vscode.getState() ?? { page: 1, scale: "page-width", top: 0, left: 0 };

function currentPlace(view) {
  return { page: view.viewer.currentPageNumber, scale: view.viewer.currentScaleValue, top: view.container.scrollTop, left: view.container.scrollLeft };
}

function createView(fragment) {
  const container = document.createElement("div");
  container.className = "view preparing";
  container.tabIndex = 0;
  const pages = document.createElement("div");
  pages.className = "pdfViewer";
  container.append(pages);
  $("stage").append(container);
  const eventBus = new EventBus();
  const linkService = new PDFLinkService({ eventBus, externalLinkTarget: 2, externalLinkRel: "noopener noreferrer" });
  const findController = new PDFFindController({ eventBus, linkService });
  const viewer = new PDFViewer({ container, viewer: pages, eventBus, linkService, findController });
  linkService.setViewer(viewer);
  const view = { container, viewer, linkService, eventBus, fragment };

  eventBus.on("pagechanging", ({ pageNumber }) => { if (view === shown) { $("page").value = String(pageNumber); } });
  eventBus.on("scalechanging", () => { if (view === shown) { showZoom(); } });
  eventBus.on("pagerendered", ({ error }) => { if (!error) { vscode.postMessage({ type: "rendered" }); } });
  eventBus.on("updatefindmatchescount", ({ matchesCount }) => { if (view === shown) { $("matches").textContent = matchesCount.total ? `${matchesCount.current}/${matchesCount.total}` : ""; } });
  eventBus.on("updatefindcontrolstate", ({ state }) => { if (view === shown && state === 1) { $("matches").textContent = "None"; } });
  container.addEventListener("scroll", () => {
    if (view === shown && !fragment) { place = currentPlace(view); vscode.setState(place); }
  });
  container.addEventListener("dblclick", (event) => {
    const element = event.target.closest(".page");
    if (!element) { return; }
    const page = Number(element.dataset.pageNumber);
    const pageView = viewer.getPageView(page - 1);
    const rect = element.getBoundingClientRect();
    const [x, y] = pageView.viewport.convertToPdfPoint(event.clientX - rect.left - element.clientLeft, event.clientY - rect.top - element.clientTop);
    const box = pageView.viewport.viewBox;
    vscode.postMessage({ type: "inverse", page, x: x - box[0], y: box[3] - y });
  });
  return view;
}

function showZoom() {
  $("zoom").textContent = shown.viewer.currentScaleValue === "page-width" ? "Fit" : `${Math.round(shown.viewer.currentScale * 100)}%`;
}

function visiblePages({ container, viewer }) {
  const top = container.scrollTop;
  const bottom = top + container.clientHeight;
  const result = [];
  for (let index = 0; index < viewer.pagesCount; index++) {
    const page = viewer.getPageView(index);
    if (page.div.offsetTop > bottom) { break; }
    if (page.div.offsetTop + page.div.offsetHeight >= top) { result.push(page); }
  }
  return result;
}

/**
 * Lay the document out behind the current one, at the same place, and wait
 * until what the reader will see is drawn. Saving must never flash a blank
 * page or move the text under someone's eyes.
 */
async function prepare(view, pdf) {
  const { container, viewer, linkService, eventBus } = view;
  const initialized = new Promise((resolve) => eventBus.on("pagesinit", resolve, { once: true }));
  linkService.setDocument(pdf);
  viewer.setDocument(pdf);
  await initialized;
  const target = shown && !shown.fragment ? currentPlace(shown) : place;
  viewer.currentScaleValue = view.fragment ? "page-width" : target.scale;
  if (!view.fragment) {
    // Offsets need every page's real size when pages differ. The page number
    // is the fallback for a position the new document no longer has.
    viewer.currentPageNumber = Math.min(target.page, viewer.pagesCount);
    if (target.top || target.left) {
      container.scrollTop = target.top;
      container.scrollLeft = target.left;
    }
  }
  viewer.update();
  await new Promise((resolve) => {
    const check = () => { if (visiblePages(view).every((page) => page.renderingState === FINISHED)) { done(); } };
    const timer = setTimeout(() => done(), PREPARE_LIMIT_MS);
    const done = () => { clearTimeout(timer); eventBus.off("pagerendered", check); resolve(); };
    eventBus.on("pagerendered", check);
    check();
  });
}

function show(view) {
  const previous = shown;
  if (previous && !previous.fragment && !view.fragment) {
    // The reader may have scrolled while the replacement was being prepared.
    const now = currentPlace(previous);
    if (now.scale !== view.viewer.currentScaleValue) { view.viewer.currentScaleValue = now.scale; }
    view.container.scrollTop = now.top;
    view.container.scrollLeft = now.left;
  }
  const focused = previous?.container.contains(document.activeElement);
  shown = view;
  view.container.classList.remove("preparing");
  if (focused) { view.container.focus({ preventScroll: true }); }
  $("page").max = String(view.viewer.pagesCount);
  $("page").value = String(view.viewer.currentPageNumber);
  $("count").textContent = `/ ${view.viewer.pagesCount}`;
  showZoom();
  if (previous) { dispose(previous); }
  if ($("search").value) { search(false); }
  if (pending) { sync(pending); pending = undefined; }
  if (!document.body.dataset.state) { $("status").textContent = "Double-click text to jump to its source"; }
  vscode.postMessage({ type: "loaded" });
}

function dispose(view) {
  view.viewer.setDocument(null);
  view.linkService.setDocument(null);
  view.container.remove();
}

function sync(point) {
  // A fragment has its own page numbers. Keep the target for the full document.
  if (!shown || shown.fragment) { pending = point; return; }
  const { viewer, container } = shown;
  const page = viewer.getPageView(point.page - 1);
  if (!page?.viewport) { return; }
  // SyncTeX uses unrotated PDF points from the top left.
  const box = page.viewport.viewBox;
  const [x, y] = page.viewport.convertToViewportPoint(box[0] + point.x, box[3] - point.y);
  viewer.currentPageNumber = point.page;
  container.scrollTo({ top: page.div.offsetTop + y - container.clientHeight / 3, left: Math.max(0, page.div.offsetLeft + x - container.clientWidth / 2) });
  const marker = document.createElement("div");
  marker.className = "sync-marker";
  marker.style.left = `${x}px`;
  marker.style.top = `${y}px`;
  page.div.append(marker);
  setTimeout(() => marker.remove(), 1800);
}

$("previous").onclick = () => { if (shown && shown.viewer.currentPageNumber > 1) { shown.viewer.currentPageNumber--; } };
$("next").onclick = () => { if (shown && shown.viewer.currentPageNumber < shown.viewer.pagesCount) { shown.viewer.currentPageNumber++; } };
$("page").onchange = () => { if (shown) { shown.viewer.currentPageNumber = Math.max(1, Math.min(shown.viewer.pagesCount, Number($("page").value) || 1)); } };
$("out").onclick = () => { if (shown) { shown.viewer.currentScale = Math.max(0.25, shown.viewer.currentScale / 1.2); } };
$("in").onclick = () => { if (shown) { shown.viewer.currentScale = Math.min(5, shown.viewer.currentScale * 1.2); } };
$("fit").onclick = () => { if (shown) { shown.viewer.currentScaleValue = "page-width"; } };
$("banner").onclick = () => vscode.postMessage({ type: "goToError" });
const search = (again, backwards = false) => shown?.eventBus.dispatch("find", { source: window, type: again ? "again" : "", query: $("search").value, caseSensitive: false, entireWord: false, highlightAll: true, findPrevious: backwards });
$("search").oninput = () => { if (!$("search").value) { $("matches").textContent = ""; } search(false); };
$("search").onkeydown = (event) => {
  if (event.key === "Enter") { search(true, event.shiftKey); }
  if (event.key === "Escape") { $("search").value = ""; $("search").oninput(); shown?.container.focus({ preventScroll: true }); }
};
document.addEventListener("keydown", (event) => { if ((event.metaKey || event.ctrlKey) && event.key === "f") { event.preventDefault(); $("search").focus(); $("search").select(); } });
let resized;
new ResizeObserver(() => {
  clearTimeout(resized);
  resized = setTimeout(() => { if (shown?.viewer.currentScaleValue === "page-width") { shown.viewer.currentScaleValue = "page-width"; } }, 50);
}).observe($("stage"));

const reload = createPdfReloader({
  load: async ({ url }) => {
    // Read a complete snapshot. Lazy HTTP range requests against an output
    // file being overwritten can corrupt even the previously loaded PDF.
    const response = await fetch(url);
    if (!response.ok) { throw new Error("PDF is unavailable. Build the document and check Tekai output."); }
    const bytes = new Uint8Array(await response.arrayBuffer());
    const tail = new TextDecoder("latin1").decode(bytes.subarray(Math.max(0, bytes.length - 2048)));
    if (!tail.includes("%%EOF")) { throw new Error("PDF is incomplete. Waiting for a successful build."); }
    return getDocument({ data: bytes, worker, cMapUrl: new URL("./pdfjs/cmaps/", import.meta.url).href, cMapPacked: true,
      standardFontDataUrl: new URL("./pdfjs/standard_fonts/", import.meta.url).href,
      wasmUrl: new URL("./pdfjs/wasm/", import.meta.url).href, useWorkerFetch: false, isEvalSupported: false, enableXfa: false });
  },
  commit: async (pdf, { fragment }) => {
    const view = createView(fragment);
    try { await prepare(view, pdf); }
    catch (error) { dispose(view); throw error; }
    show(view);
  },
  onError: (error, preserved) => {
    $("status").textContent = preserved ? "Showing the previous PDF. Waiting for a successful build." : error.message;
    vscode.postMessage({ type: preserved ? "warning" : "error", message: `PDF preview: ${error.message}` });
  },
});

function showState({ state, text }) {
  if (state === "idle") { delete document.body.dataset.state; } else { document.body.dataset.state = state; }
  $("status").textContent = state === "building" ? "Updating…" : state === "error" ? "Last good PDF" : text ?? "";
  $("status").title = text ?? "";
  $("banner").hidden = state !== "error";
  if (state === "error") { $("banner").textContent = `Not updated. ${text}`; }
}

window.addEventListener("message", ({ data }) => {
  if (data.type === "sync") { sync(data); }
  if (data.type === "load") { void reload({ url: data.url, fragment: data.fragment === true }); }
  if (data.type === "state") { showState(data); }
  if (data.type === "waiting") { $("status").textContent = shown ? "Showing the previous PDF. Waiting for a successful build." : "PDF is unavailable. Build the document and check Tekai output."; }
});
vscode.postMessage({ type: "ready" });
}
