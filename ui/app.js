"use strict";

const byId = (id) => document.getElementById(id);
const decisions = { keep: "保留", reject: "淘汰", pending: "待定" };
const number = new Intl.NumberFormat("zh-CN");
const pageSize = 72;
const view = {
  catalog: null,
  photos: new Map(),
  decisions: new Map(),
  originals: new Set(),
  visibleGroups: [],
  scene: null,
  reference: null,
  candidate: null,
  active: null,
  scope: "multi",
  listLimit: pageSize,
  exactSize: false,
  useOriginal: false,
  pan: { x: 0, y: 0 },
  saving: false,
};

const panes = ["reference", "candidate"].map((role) => {
  const figure = byId(role);
  return { role, figure, stage: figure.querySelector(".stage"), image: figure.querySelector("img"), id: null };
});

const basename = (path) => path.split("/").at(-1);
const decisionFor = (id) => view.decisions.get(id) ?? "pending";
const media = (id, mode) => `media/${id}/${mode}`;

function create(tag, name, content) {
  const element = document.createElement(tag);
  if (name) element.className = name;
  if (content !== undefined) element.textContent = content;
  return element;
}

function thumbnail(id) {
  const image = create("img");
  image.alt = "";
  image.loading = "lazy";
  image.decoding = "async";
  image.src = media(id, "thumb");
  return image;
}

function captureDate(photo) {
  const time = photo.metadata.captured_at;
  if (!time) return "拍摄时间未知";
  const source = { exif: "", filename: " · 文件名时间", modified: " · 文件修改时间" };
  return time.value.replace("T", " ").replace(/Z$/, " UTC") + source[time.source];
}

function photoDetails(photo) {
  const meta = photo.metadata;
  const result = [`${number.format(photo.width)} × ${number.format(photo.height)}`];
  if (meta.camera) result.push(meta.camera);
  if (meta.focal_length_mm) result.push(`${Number(meta.focal_length_mm.toFixed(1))} mm`);
  if (meta.aperture) result.push(`ƒ/${Number(meta.aperture.toFixed(1))}`);
  if (meta.exposure_seconds) {
    const time = meta.exposure_seconds;
    result.push(time < 0.5 ? `1/${Math.round(1 / time)} s` : `${Number(time.toFixed(2))} s`);
  }
  if (meta.iso) result.push(`ISO ${meta.iso}`);
  return result.join(" · ");
}

function updateProgress() {
  const total = view.catalog.photos.length;
  const decided = view.decisions.size;
  byId("progress").max = total || 1;
  byId("progress").value = decided;
  byId("progress-label").textContent = `已筛选 ${number.format(decided)} / ${number.format(total)}`;
}

function updateFilter(resetList = false) {
  if (resetList) view.listLimit = pageSize;
  const query = byId("search").value.trim().toLocaleLowerCase();
  const status = byId("filter").value;
  view.visibleGroups = view.catalog.groups.filter((group) => {
    return (view.scope === "all" || group.members.length > 1) && group.members.some(({ photo_id: id }) => {
      return (status === "all" || decisionFor(id) === status)
        && (!query || view.photos.get(id).path.toLocaleLowerCase().includes(query));
    });
  });
  byId("scope-multi").setAttribute("aria-pressed", String(view.scope === "multi"));
  byId("scope-all").setAttribute("aria-pressed", String(view.scope === "all"));
  if (!view.visibleGroups.some((group) => group === view.scene)) {
    const next = view.visibleGroups.find((group) => group.members.some(({ photo_id }) => decisionFor(photo_id) === "pending"));
    selectScene(next ?? view.visibleGroups[0] ?? null);
  } else {
    renderScenes();
  }
}

function renderScenes(reveal = false) {
  const list = byId("scenes");
  const top = list.scrollTop;
  const left = list.scrollLeft;
  const focused = list.contains(document.activeElement) ? document.activeElement.dataset.scene : null;
  const selectedIndex = view.visibleGroups.indexOf(view.scene);
  if (reveal && selectedIndex >= view.listLimit) view.listLimit = selectedIndex + pageSize;
  const scenes = document.createDocumentFragment();
  for (const group of view.visibleGroups.slice(0, view.listLimit)) {
    const photo = view.photos.get(group.recommended_id);
    const pending = group.members.filter(({ photo_id }) => decisionFor(photo_id) === "pending").length;
    const item = create("button", "scene-item");
    item.type = "button";
    item.dataset.scene = group.id;
    item.setAttribute("aria-current", String(view.scene === group));
    const copy = create("span");
    copy.append(create("strong", "", basename(photo.path)), create("small", "", `${group.members.length} 张 · ${pending} 张待定`));
    item.append(thumbnail(photo.id), copy);
    item.addEventListener("click", () => selectScene(group));
    scenes.append(item);
  }
  if (view.visibleGroups.length > view.listLimit) {
    const more = create("button", "more", "显示更多场景");
    more.type = "button";
    more.addEventListener("click", () => {
      view.listLimit += pageSize;
      renderScenes();
    });
    scenes.append(more);
  }
  list.replaceChildren(scenes);
  byId("scene-count").textContent = `${number.format(view.visibleGroups.length)} 组`;
  list.scrollTop = top;
  list.scrollLeft = left;
  if (focused) list.querySelector(`[data-scene="${focused}"]`)?.focus({ preventScroll: true });
  if (reveal) list.querySelector('[aria-current="true"]')?.scrollIntoView({ block: "nearest", inline: "nearest" });
}

function selectScene(scene) {
  view.scene = scene;
  view.reference = scene?.recommended_id ?? null;
  const alternatives = scene?.members.filter(({ photo_id }) => photo_id !== view.reference) ?? [];
  view.candidate = (alternatives.find(({ photo_id }) => decisionFor(photo_id) === "pending") ?? alternatives[0])?.photo_id ?? null;
  view.active = view.candidate ?? view.reference;
  view.pan = { x: 0, y: 0 };
  byId("no-scene").hidden = !!scene;
  byId("review-content").hidden = !scene;
  renderScenes(true);
  if (!scene) return;
  byId("scene-title").textContent = scene.members.length === 1 ? "单张照片" : `同场景 · ${number.format(scene.members.length)} 张`;
  byId("scene-date").textContent = captureDate(view.photos.get(scene.reference_id));
  renderPanes();
  renderFilmstrip();
}

function renderPanes() {
  for (const pane of panes) {
    pane.id = view[pane.role];
    pane.figure.hidden = !pane.id;
    if (!pane.id) {
      pane.image.removeAttribute("src");
      continue;
    }
    const photo = view.photos.get(pane.id);
    const filename = pane.figure.querySelector(".filename");
    const metadata = pane.figure.querySelector(".metadata");
    filename.textContent = basename(photo.path);
    filename.title = photo.path;
    metadata.textContent = photoDetails(photo);
    metadata.title = `${metadata.textContent} · ${captureDate(photo)}`;
    pane.stage.setAttribute("aria-label", `选中${pane.role === "reference" ? "左" : "右"}侧照片 ${filename.textContent}`);
    const original = (view.useOriginal || view.exactSize) && view.originals.has(pane.id);
    const url = media(pane.id, original ? "original" : "preview");
    if (pane.image.getAttribute("src") !== url) {
      pane.figure.querySelector(".unavailable").hidden = true;
      pane.image.hidden = false;
      pane.image.src = url;
    }
  }
  byId("comparison").classList.toggle("single", !view.candidate);
  byId("fit").setAttribute("aria-pressed", String(!view.exactSize));
  byId("actual").setAttribute("aria-pressed", String(view.exactSize));
  byId("original").setAttribute("aria-pressed", String(view.useOriginal || view.exactSize));
  byId("original").disabled = !panes.some(({ id }) => view.originals.has(id)) || view.exactSize;
  positionImages();
  renderSelection();
}

function renderFilmstrip() {
  const strip = byId("filmstrip");
  const scroll = strip.scrollLeft;
  const focused = strip.contains(document.activeElement) ? document.activeElement.dataset.photo : null;
  const thumbnails = document.createDocumentFragment();
  for (const member of view.scene.members) {
    const id = member.photo_id;
    const photo = view.photos.get(id);
    const tile = create("button", "film-item");
    tile.type = "button";
    tile.dataset.photo = id;
    tile.setAttribute("aria-label", photo.path);
    const similarity = Math.round(100 * member.similarity_to_reference);
    tile.title = `${photo.path}\n${photoDetails(photo)}\n与分组参考相似度 ${similarity}%`;
    tile.append(thumbnail(id), create("span", "film-status"));
    tile.addEventListener("click", () => selectPhoto(id));
    thumbnails.append(tile);
  }
  strip.replaceChildren(thumbnails);
  strip.scrollLeft = scroll;
  if (focused) strip.querySelector(`[data-photo="${focused}"]`)?.focus({ preventScroll: true });
  renderSelection();
}

function renderSelection() {
  for (const pane of panes) {
    if (!pane.id) continue;
    const decision = decisionFor(pane.id);
    pane.figure.classList.toggle("is-active", pane.id === view.active);
    pane.figure.classList.toggle("is-keep", decision === "keep");
    pane.figure.classList.toggle("is-reject", decision === "reject");
    pane.stage.setAttribute("aria-pressed", String(pane.id === view.active));
    pane.figure.querySelector(".pane-state").textContent = decisions[decision];
  }
  for (const tile of byId("filmstrip").children) {
    const id = tile.dataset.photo;
    const decision = decisionFor(id);
    tile.classList.toggle("is-active", id === view.active);
    tile.classList.toggle("is-keep", decision === "keep");
    tile.classList.toggle("is-reject", decision === "reject");
    tile.setAttribute("aria-current", String(id === view.active));
    const marker = id === view.reference ? "左侧 · " : id === view.scene.recommended_id ? "推荐 · " : "";
    tile.querySelector(".film-status").textContent = marker + decisions[decision];
  }
  for (const status of Object.keys(decisions)) {
    const button = byId(status);
    button.disabled = !view.active || view.saving || decisionFor(view.active) === status;
  }
  byId("pin").disabled = !view.active || view.active === view.reference;
}

function selectPhoto(id, reveal = false) {
  if (id !== view.reference) view.candidate = id;
  view.active = id;
  renderPanes();
  if (reveal) byId("filmstrip").querySelector(`[data-photo="${id}"]`)?.scrollIntoView({ block: "nearest", inline: "nearest" });
}

function nativeZoom(pane) {
  const ratio = window.devicePixelRatio || 1;
  const width = pane.image.naturalWidth / ratio;
  const height = pane.image.naturalHeight / ratio;
  const frameWidth = pane.stage.clientWidth;
  const frameHeight = pane.stage.clientHeight;
  return { width, height, frameWidth, frameHeight, x: Math.max(0, (width - frameWidth) / 2), y: Math.max(0, (height - frameHeight) / 2) };
}

function positionImages() {
  for (const pane of panes) {
    const zoomed = view.exactSize && pane.image.complete && pane.image.naturalWidth > 0;
    pane.stage.classList.toggle("is-zoomed", zoomed);
    if (!zoomed) {
      for (const property of ["width", "height", "left", "top"]) pane.image.style.removeProperty(property);
      continue;
    }
    const z = nativeZoom(pane);
    pane.image.style.width = `${z.width}px`;
    pane.image.style.height = `${z.height}px`;
    pane.image.style.left = `${(z.frameWidth - z.width) / 2 + view.pan.x * z.x}px`;
    pane.image.style.top = `${(z.frameHeight - z.height) / 2 + view.pan.y * z.y}px`;
  }
}

function wirePan(pane) {
  let drag = null;
  let dragged = false;
  const clamp = (number) => Math.max(-1, Math.min(1, number));
  pane.stage.addEventListener("pointerdown", (event) => {
    dragged = false;
    if (!view.exactSize || event.button !== 0 || !pane.id) return;
    const z = nativeZoom(pane);
    drag = { pointer: event.pointerId, x: event.clientX, y: event.clientY, pan: { ...view.pan }, z };
    pane.stage.setPointerCapture(event.pointerId);
  });
  pane.stage.addEventListener("pointermove", (event) => {
    if (!drag || drag.pointer !== event.pointerId) return;
    const dx = event.clientX - drag.x;
    const dy = event.clientY - drag.y;
    if (Math.abs(dx) + Math.abs(dy) > 3) dragged = true;
    if (!dragged) return;
    view.pan.x = drag.z.x ? clamp(drag.pan.x + dx / drag.z.x) : 0;
    view.pan.y = drag.z.y ? clamp(drag.pan.y + dy / drag.z.y) : 0;
    positionImages();
  });
  pane.stage.addEventListener("lostpointercapture", () => { drag = null; });
  pane.stage.addEventListener("click", (event) => {
    if ((!dragged || event.detail === 0) && pane.id) selectPhoto(pane.id);
    dragged = false;
  });
  pane.image.addEventListener("load", positionImages);
  pane.image.addEventListener("error", () => {
    if (!pane.id) return;
    pane.image.hidden = true;
    pane.figure.querySelector(".unavailable").hidden = false;
  });
  new ResizeObserver(positionImages).observe(pane.stage);
}

async function save(decision) {
  const id = view.active;
  if (!id || view.saving || decisionFor(id) === decision) return;
  view.saving = true;
  setStatus("正在保存…");
  renderSelection();
  try {
    const response = await fetch(`api/decision/${id}`, {
      method: "PUT",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ decision }),
    });
    if (response.status === 409) throw new Error("照片已变更或无法访问，请重新扫描。");
    if (!response.ok) throw new Error("保存失败，请检查记录目录是否可写。");
    if (decision === "pending") view.decisions.delete(id);
    else view.decisions.set(id, decision);
    updateProgress();
    updateFilter();
    setStatus("已保存");
  } catch (error) {
    setStatus(error.message, true);
  } finally {
    view.saving = false;
    renderSelection();
  }
}

function setStatus(message, error = false) {
  const label = byId("save-status");
  label.textContent = message;
  label.classList.toggle("error", error);
}

function updateExportLink() {
  const format = byId("export-format").value;
  const status = byId("export-filter").value;
  byId("export-link").href = `api/export/${format}${status === "all" ? "" : `?decision=${status}`}`;
}

function wireControls() {
  for (const pane of panes) wirePan(pane);
  for (const scope of ["multi", "all"]) {
    byId(`scope-${scope}`).addEventListener("click", () => {
      view.scope = scope;
      updateFilter(true);
    });
  }
  byId("search").addEventListener("input", () => updateFilter(true));
  byId("filter").addEventListener("change", () => updateFilter(true));
  for (const decision of Object.keys(decisions)) byId(decision).addEventListener("click", () => save(decision));
  for (const id of ["fit", "actual"]) {
    byId(id).addEventListener("click", () => {
      view.exactSize = id === "actual";
      view.pan = { x: 0, y: 0 };
      renderPanes();
    });
  }
  byId("original").addEventListener("click", () => {
    view.useOriginal = !view.useOriginal;
    renderPanes();
  });
  byId("pin").addEventListener("click", () => {
    view.candidate = view.reference;
    view.reference = view.active;
    renderPanes();
  });
  byId("export-format").addEventListener("change", updateExportLink);
  byId("export-filter").addEventListener("change", updateExportLink);
  byId("export-button").addEventListener("click", () => {
    updateExportLink();
    byId("export-dialog").showModal();
  });
  byId("issues-button").addEventListener("click", () => byId("issues-dialog").showModal());
  document.addEventListener("keydown", (event) => {
    if (!view.scene || event.ctrlKey || event.altKey || event.metaKey || event.isComposing
      || event.target.closest("input, select, textarea, [contenteditable], dialog")) return;
    const key = event.key;
    const marking = { "1": "keep", "2": "reject", "0": "pending" };
    if (marking[key]) {
      event.preventDefault();
      if (!event.repeat) save(marking[key]);
    } else if (key === "ArrowLeft" || key === "ArrowRight") {
      event.preventDefault();
      const members = view.scene.members;
      const active = members.findIndex(({ photo_id }) => photo_id === view.active);
      const next = members[active + (key === "ArrowRight" ? 1 : -1)];
      if (next) selectPhoto(next.photo_id, true);
    } else if (key === "ArrowUp" || key === "ArrowDown") {
      event.preventDefault();
      const index = view.visibleGroups.indexOf(view.scene);
      const next = view.visibleGroups[index + (key === "ArrowDown" ? 1 : -1)];
      if (next) selectScene(next);
    }
  });
}

async function start() {
  wireControls();
  try {
    const response = await fetch("api/state");
    if (!response.ok) throw new Error("无法读取审阅记录，请检查终端中的错误信息。");
    const data = await response.json();
    view.catalog = data.catalog;
    view.photos = new Map(data.catalog.photos.map((photo) => [photo.id, photo]));
    view.decisions = new Map(Object.entries(data.decisions));
    view.originals = new Set(data.originals);
    document.title = `${data.catalog.plan} · Photo Manager`;
    byId("plan-name").textContent = data.catalog.plan;
    const issues = data.catalog.issues;
    if (issues.length) {
      byId("issues-button").textContent = `${number.format(issues.length)} 项扫描问题`;
      byId("issues-button").hidden = false;
      for (const issue of issues) {
        const item = create("li");
        item.append(create("strong", "", issue.path), document.createTextNode(` · ${issue.message}`));
        byId("issues-list").append(item);
      }
    }
    if (!view.photos.size) {
      byId("loading").textContent = "目录中没有可审阅的照片。支持 JPEG、PNG、WebP 和 TIFF。";
      return;
    }
    byId("loading").hidden = true;
    byId("workspace").hidden = false;
    byId("export-button").hidden = false;
    byId("review-progress").hidden = false;
    byId("shortcuts").hidden = false;
    const model = data.catalog.settings.model;
    const backends = { cpu: "CPU", directml: "DirectML", coreml: "Core ML", cuda: "CUDA", openvino: "OpenVINO GPU", "openvino-npu": "OpenVINO NPU", migraphx: "MIGraphX" };
    byId("backend").textContent = model ? `神经网络 · ${backends[model.backend] ?? model.backend}` : "视觉特征 · CPU";
    if (!data.catalog.groups.some((group) => group.members.length > 1)) view.scope = "all";
    updateProgress();
    updateFilter(true);
  } catch (error) {
    byId("loading").textContent = error.message;
  }
}

start();
