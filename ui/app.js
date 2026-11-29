"use strict";

const byId = (id) => document.getElementById(id);
const decisions = { keep: "保留", reject: "淘汰", pending: "待定" };
const decisionSymbols = { keep: "✓ ", reject: "× ", pending: "" };
const number = new Intl.NumberFormat("zh-CN");
const pageSize = 72;
const view = {
  catalog: null,
  photos: new Map(),
  decisions: new Map(),
  originals: new Set(),
  visibleGroups: [],
  scene: null,
  mode: "queue",
  layout: 2,
  slots: [],
  active: null,
  inspect: null,
  ranking: null,
  rankingLoad: 0,
  rankingError: false,
  scope: "multi",
  listLimit: pageSize,
  exactSize: false,
  useOriginal: false,
  pan: { x: 0, y: 0 },
  lensEnabled: false,
  lensPower: 3,
  lensPointer: null,
  saving: false,
};

const panes = Array.from({ length: 6 }, (_, index) => {
  const figure = byId("pane-template").content.firstElementChild.cloneNode(true);
  figure.hidden = true;
  figure.querySelector(".slot").textContent = index + 1;
  byId("comparison").append(figure);
  const canvas = figure.querySelector("canvas");
  return {
    figure, stage: figure.querySelector(".stage"), image: figure.querySelector("img"),
    loupe: figure.querySelector(".loupe"), canvas, context: canvas.getContext("2d"), id: null,
  };
});

const basename = (path) => path.split("/").at(-1);
const decisionFor = (id) => view.decisions.get(id) ?? "pending";
const decisionText = (decision) => decisionSymbols[decision] + decisions[decision];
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
  byId("no-scene").hidden = !!scene;
  byId("review-content").hidden = !scene;
  renderScenes(true);
  if (!scene) {
    byId("filmstrip").replaceChildren();
    resetComparison();
    renderPanes();
    return;
  }
  byId("scene-title").textContent = scene.members.length === 1 ? "单张照片" : `同场景 · ${number.format(scene.members.length)} 张`;
  byId("scene-date").textContent = captureDate(view.photos.get(scene.reference_id));
  setMode(view.mode);
}

function resetComparison() {
  view.slots = [];
  view.active = null;
  view.inspect = null;
  view.ranking = null;
  view.rankingError = false;
  view.rankingLoad++;
  view.pan = { x: 0, y: 0 };
  view.lensPointer = null;
}

function setMode(mode) {
  view.mode = mode;
  resetComparison();
  setStatus("");
  if (mode === "rank") {
    loadRanking();
  } else {
    fillSlots();
    view.active = view.slots[0] ?? null;
    renderPanes();
    renderFilmstrip();
  }
}

function pendingInOrder() {
  const pending = view.scene?.members.map(({ photo_id }) => photo_id)
    .filter((id) => decisionFor(id) === "pending") ?? [];
  return view.mode === "stack" ? pending.reverse() : pending;
}

function availableAfter(id) {
  const timeline = view.scene.members.map(({ photo_id }) => photo_id);
  if (view.mode === "stack") timeline.reverse();
  const start = timeline.indexOf(id) + 1;
  return timeline.slice(start).concat(timeline.slice(0, start))
    .filter((candidate) => decisionFor(candidate) === "pending" && !view.slots.includes(candidate));
}

function fillSlots(after = null) {
  view.slots.push(...availableAfter(after).slice(0, view.layout - view.slots.length));
}

function advanceAfterDecision(id) {
  const position = view.slots.indexOf(id);
  const returning = view.inspect === id;
  if (returning) view.inspect = null;
  if (position >= 0 && decisionFor(id) !== "pending") {
    const replacement = availableAfter(id)[0];
    if (replacement) view.slots[position] = replacement;
    else view.slots.splice(position, 1);
  }
  fillSlots(id);
  const shown = displayedIds();
  if (!shown.includes(view.active)) {
    view.active = shown[Math.min(Math.max(position, 0), shown.length - 1)] ?? null;
  }
  view.lensPointer = null;
  if (returning && decisionFor(id) === "pending") selectPhoto(id, true);
  else renderPanes();
}

function setLayout(layout) {
  view.layout = layout;
  if (view.slots.length > layout) {
    const keepActive = view.slots.includes(view.active);
    view.slots.length = layout;
    if (keepActive && !view.slots.includes(view.active)) view.slots[layout - 1] = view.active;
  }
  fillSlots();
  view.lensPointer = null;
  renderPanes();
}

function displayedIds() {
  if (view.mode !== "rank") return view.inspect ? [view.inspect] : view.slots;
  const ranking = view.ranking;
  if (!ranking) return [];
  if (ranking.pair) return [ranking.pair.left, ranking.pair.right];
  const index = ranking.order.indexOf(view.active);
  return index > 1 ? [ranking.order[0], view.active] : ranking.order.slice(0, 2);
}

function renderWorkflow(shown) {
  const isRanking = view.mode === "rank";
  const ranking = view.ranking;
  const pending = pendingInOrder().length;
  let status;
  let empty;
  if (isRanking) {
    status = ranking?.pair ? `已定位 ${ranking.order.length} / ${ranking.total} 张 · 选择更好的照片`
      : ranking?.total ? `排位完成 · 第 1 至 ${ranking.total} 名` : "";
    empty = view.rankingError ? "无法读取场景排位。"
      : ranking?.total === 0 ? "本场景没有可排位的照片。" : "正在读取排位…";
  } else {
    const direction = view.mode === "stack" ? "后拍的先筛" : "先拍的先筛";
    status = view.inspect ? "复查已筛照片" : `${pending} 张待筛 · ${direction}`;
    empty = "本场景待筛已完成。点击下方缩略图可复查。";
  }
  byId("workflow-status").textContent = status;
  byId("comparison").hidden = !shown.length;
  byId("empty-comparison").hidden = !!shown.length;
  byId("empty-comparison").textContent = empty;
  byId("layout").hidden = isRanking;
  byId("decision-actions").hidden = isRanking;
  byId("rank-actions").hidden = !isRanking;
  byId("pin").hidden = isRanking || !!view.inspect;
  byId("review-back").hidden = !view.inspect;
  byId("rank-retry").hidden = !isRanking || !view.rankingError;
  byId("horizontal-shortcut").hidden = isRanking && !!ranking?.pair;
  byId("rank-shortcut").hidden = !isRanking || !ranking?.pair;
  for (const button of byId("review-mode").children) {
    button.setAttribute("aria-pressed", String(button.dataset.mode === view.mode));
  }
}

function renderPanes() {
  const shown = displayedIds();
  renderWorkflow(shown);
  for (const [index, pane] of panes.entries()) {
    pane.id = shown[index] ?? null;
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
    pane.stage.setAttribute("aria-label", `选中位置 ${index + 1} 的照片 ${filename.textContent}`);
    const original = (view.useOriginal || view.exactSize) && view.originals.has(pane.id);
    const url = media(pane.id, original ? "original" : "preview");
    if (pane.image.getAttribute("src") !== url) {
      pane.figure.querySelector(".unavailable").hidden = true;
      pane.image.hidden = false;
      pane.image.src = url;
    }
  }
  byId("comparison").dataset.count = shown.length;
  for (const button of byId("layout").children) {
    button.setAttribute("aria-pressed", String(Number(button.dataset.layout) === view.layout));
  }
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
  let members = view.scene.members;
  if (view.mode === "rank" && view.ranking && !view.ranking.pair) {
    const memberById = new Map(members.map((member) => [member.photo_id, member]));
    const ranked = new Set(view.ranking.order);
    members = view.ranking.order.map((id) => memberById.get(id))
      .concat(members.filter(({ photo_id }) => !ranked.has(photo_id)));
  }
  for (const member of members) {
    const id = member.photo_id;
    const photo = view.photos.get(id);
    const tile = create("button", "film-item");
    tile.type = "button";
    tile.dataset.photo = id;
    tile.setAttribute("aria-label", photo.path);
    const similarity = Math.round(100 * member.similarity_to_reference);
    tile.title = `${photo.path}\n${photoDetails(photo)}\n与分组参考相似度 ${similarity}%`;
    const preview = create("span", "film-preview");
    preview.append(thumbnail(id), create("span", "slot"));
    tile.append(preview, create("span", "decision-tag"), create("span", "rank-tag"));
    tile.addEventListener("click", () => selectPhoto(id));
    thumbnails.append(tile);
  }
  strip.replaceChildren(thumbnails);
  strip.scrollLeft = scroll;
  if (focused) strip.querySelector(`[data-photo="${focused}"]`)?.focus({ preventScroll: true });
  renderSelection();
}

function renderSelection() {
  const shown = displayedIds();
  const ranking = view.mode === "rank" ? view.ranking : null;
  const ranks = new Map(ranking && !ranking.pair ? ranking.order.map((id, index) => [id, index + 1]) : []);
  for (const pane of panes) {
    if (!pane.id) continue;
    pane.figure.classList.toggle("is-active", pane.id === view.active);
    pane.figure.dataset.decision = decisionFor(pane.id);
    pane.stage.setAttribute("aria-pressed", String(pane.id === view.active));
    pane.figure.querySelector(".decision-tag").textContent = decisionText(decisionFor(pane.id));
  }
  for (const tile of byId("filmstrip").children) {
    const id = tile.dataset.photo;
    const decision = decisionFor(id);
    const index = shown.indexOf(id);
    const rank = ranks.get(id);
    tile.classList.toggle("is-active", id === view.active);
    tile.classList.toggle("in-comparison", index >= 0);
    tile.dataset.decision = decision;
    tile.setAttribute("aria-current", String(id === view.active));
    tile.setAttribute("aria-disabled", String(view.mode === "rank" && index < 0 && !rank));
    tile.setAttribute("aria-label", `${view.photos.get(id).path} · ${decisions[decision]}${index < 0 ? "" : ` · 对比位置 ${index + 1}`}${rank ? ` · 第 ${rank} 名` : ""}`);
    const slot = tile.querySelector(".slot");
    slot.hidden = index < 0;
    slot.textContent = index + 1;
    tile.querySelector(".decision-tag").textContent = decisionText(decision);
    const label = tile.querySelector(".rank-tag");
    label.hidden = !rank;
    label.textContent = rank ? `第 ${rank} 名` : "";
  }
  for (const status of Object.keys(decisions)) {
    const button = byId(status);
    button.disabled = !view.active || view.saving || decisionFor(view.active) === status;
  }
  byId("pin").disabled = !view.active || view.active === view.slots[0];
  byId("rank-left").disabled = view.saving || !ranking?.pair;
  byId("rank-right").disabled = view.saving || !ranking?.pair;
  byId("rank-undo").disabled = view.saving || !ranking?.can_undo;
}

function selectPhoto(id, reveal = false) {
  if (view.mode === "rank") {
    if (!(view.ranking?.pair ? displayedIds() : view.ranking?.order)?.includes(id)) return;
  } else {
    view.inspect = decisionFor(id) === "pending" ? null : id;
    if (!view.inspect && !view.slots.includes(id)) {
      const index = Math.max(0, view.slots.indexOf(view.active));
      view.slots[index] = id;
    }
    view.lensPointer = null;
  }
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

function photoRect(pane) {
  if (!pane.id || pane.image.hidden || !pane.image.complete || !pane.image.naturalWidth
    || !pane.stage.clientWidth || !pane.stage.clientHeight) return null;
  const z = nativeZoom(pane);
  if (view.exactSize) {
    return {
      width: z.width, height: z.height,
      left: (z.frameWidth - z.width) / 2 + view.pan.x * z.x,
      top: (z.frameHeight - z.height) / 2 + view.pan.y * z.y,
    };
  }
  const scale = Math.min(z.frameWidth / z.width, z.frameHeight / z.height);
  const width = z.width * scale;
  const height = z.height * scale;
  return { width, height, left: (z.frameWidth - width) / 2, top: (z.frameHeight - height) / 2 };
}

function positionImages() {
  for (const pane of panes) {
    const rect = view.exactSize ? photoRect(pane) : null;
    pane.stage.classList.toggle("is-zoomed", !!rect);
    for (const property of ["width", "height", "left", "top"]) {
      if (rect) pane.image.style[property] = `${rect[property]}px`;
      else pane.image.style.removeProperty(property);
    }
  }
  scheduleLoupe();
}

const clamp = (value, low, high) => Math.max(low, Math.min(high, value));
let lensFrame = null;

function scheduleLoupe() {
  if (lensFrame !== null) return;
  lensFrame = requestAnimationFrame(() => {
    lensFrame = null;
    updateLoupe();
  });
}

function updateLoupe() {
  const pointer = view.lensEnabled && view.lensPointer;
  let point = null;
  if (pointer) {
    const source = photoRect(pointer.pane);
    const stage = pointer.pane.stage.getBoundingClientRect();
    if (source && pointer.x >= stage.left && pointer.x < stage.right && pointer.y >= stage.top && pointer.y < stage.bottom) {
      const x = (pointer.x - stage.left - source.left) / source.width;
      const y = (pointer.y - stage.top - source.top) / source.height;
      if (x >= 0 && x <= 1 && y >= 0 && y <= 1) point = { x, y };
    }
  }
  for (const pane of panes) {
    const rect = point && photoRect(pane);
    if (!rect || !pane.context) {
      pane.loupe.hidden = true;
      continue;
    }
    const width = pane.stage.clientWidth;
    const height = pane.stage.clientHeight;
    const size = Math.min(188, Math.floor(Math.min(width, height) * 0.68));
    const half = size / 2;
    const x = rect.left + point.x * rect.width;
    const y = rect.top + point.y * rect.height;
    const pixels = Math.ceil(size * Math.min(window.devicePixelRatio || 1, 2));
    if (pane.canvas.width !== pixels || pane.canvas.height !== pixels) {
      pane.canvas.width = pixels;
      pane.canvas.height = pixels;
    }
    const scale = pixels / size;
    const zoom = view.lensPower;
    pane.context.setTransform(scale, 0, 0, scale, 0, 0);
    pane.context.clearRect(0, 0, size, size);
    pane.context.drawImage(pane.image, half - point.x * rect.width * zoom, half - point.y * rect.height * zoom,
      rect.width * zoom, rect.height * zoom);
    pane.loupe.style.width = `${size}px`;
    pane.loupe.style.height = `${size}px`;
    pane.loupe.style.left = `${clamp(x - half, 0, width - size)}px`;
    pane.loupe.style.top = `${clamp(y - half, 0, height - size)}px`;
    pane.loupe.hidden = false;
  }
}

function setLens(enabled) {
  view.lensEnabled = enabled;
  if (!enabled) view.lensPointer = null;
  byId("lens").setAttribute("aria-pressed", String(enabled));
  byId("lens-power").hidden = !enabled;
  byId("comparison").classList.toggle("has-lens", enabled);
  scheduleLoupe();
}

function wireStage(pane, observer) {
  let drag = null;
  let dragged = false;
  const track = (event) => {
    if (!view.lensEnabled || event.pointerType === "touch") return;
    view.lensPointer = { pane, x: event.clientX, y: event.clientY };
    scheduleLoupe();
  };
  pane.stage.addEventListener("pointerenter", track);
  pane.stage.addEventListener("pointerleave", () => {
    if (view.lensPointer?.pane !== pane) return;
    view.lensPointer = null;
    scheduleLoupe();
  });
  pane.stage.addEventListener("pointerdown", (event) => {
    dragged = false;
    if (!view.exactSize || !photoRect(pane) || event.button !== 0) return;
    const z = nativeZoom(pane);
    drag = { pointer: event.pointerId, x: event.clientX, y: event.clientY, pan: { ...view.pan }, z };
    pane.stage.setPointerCapture(event.pointerId);
  });
  pane.stage.addEventListener("pointermove", (event) => {
    track(event);
    if (!drag || drag.pointer !== event.pointerId) return;
    const dx = event.clientX - drag.x;
    const dy = event.clientY - drag.y;
    if (Math.abs(dx) + Math.abs(dy) > 3) dragged = true;
    if (!dragged) return;
    view.pan.x = drag.z.x ? clamp(drag.pan.x + dx / drag.z.x, -1, 1) : view.pan.x;
    view.pan.y = drag.z.y ? clamp(drag.pan.y + dy / drag.z.y, -1, 1) : view.pan.y;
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
    positionImages();
  });
  observer.observe(pane.stage);
}

async function save(decision) {
  const id = view.active;
  if (view.mode === "rank" || !id || view.saving || decisionFor(id) === decision) return;
  const scene = view.scene;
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
    if (view.scene === scene) {
      if (view.mode === "rank") loadRanking();
      else advanceAfterDecision(id);
      setStatus("已保存");
    }
  } catch (error) {
    setStatus(error.message, true);
  } finally {
    view.saving = false;
    renderSelection();
  }
}

function showRanking(ranking) {
  view.ranking = ranking;
  view.active = ranking?.pair?.right ?? ranking?.order[0] ?? null;
  view.lensPointer = null;
  renderPanes();
  renderFilmstrip();
}

async function loadRanking() {
  if (view.mode !== "rank" || !view.scene) return;
  const scene = view.scene;
  const request = ++view.rankingLoad;
  view.rankingError = false;
  showRanking(null);
  try {
    const response = await fetch(`api/ranking/${scene.id}`);
    if (!response.ok) throw new Error("无法读取场景排位。");
    const ranking = await response.json();
    if (request === view.rankingLoad) showRanking(ranking);
  } catch {
    if (request === view.rankingLoad) {
      view.rankingError = true;
      renderPanes();
    }
  }
}

async function submitRanking(side) {
  const ranking = view.ranking;
  if (view.mode !== "rank" || !ranking || view.saving) return;
  const pair = ranking.pair;
  const undo = side === "undo";
  if (undo ? !ranking.can_undo : !pair) return;
  const revision = ranking.revision;
  const change = undo ? { action: "undo", revision }
    : { action: "compare", revision, ...pair, winner: pair[side] };
  const scene = view.scene;
  const request = view.rankingLoad;
  view.saving = true;
  setStatus("正在保存…");
  renderSelection();
  try {
    const response = await fetch(`api/ranking/${scene.id}`, {
      method: "PUT",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(change),
    });
    if (response.status === 412) {
      if (request === view.rankingLoad) {
        setStatus("此场景有更新，已重新读取排位。");
        await loadRanking();
      }
      return;
    }
    if (response.status === 409) throw new Error("照片已变更或无法访问，请重新扫描。");
    if (!response.ok) throw new Error("保存排位失败，请检查记录目录。");
    const updated = await response.json();
    if (request === view.rankingLoad) {
      showRanking(updated);
      setStatus(undo ? "已撤销上一步" : "已保存本轮");
    } else if (view.mode === "rank" && view.scene === scene) {
      await loadRanking();
    }
  } catch (error) {
    if (request === view.rankingLoad) setStatus(error.message, true);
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
  const observer = new ResizeObserver(positionImages);
  for (const pane of panes) wireStage(pane, observer);
  document.addEventListener("scroll", scheduleLoupe, { capture: true, passive: true });
  for (const button of byId("layout").children) {
    button.addEventListener("click", () => setLayout(Number(button.dataset.layout)));
  }
  for (const button of byId("review-mode").children) {
    button.addEventListener("click", () => {
      if (button.dataset.mode !== view.mode) setMode(button.dataset.mode);
    });
  }
  for (const action of ["left", "right", "undo"]) {
    byId(`rank-${action}`).addEventListener("click", () => submitRanking(action));
  }
  byId("rank-retry").addEventListener("click", loadRanking);
  byId("review-back").addEventListener("click", () => {
    view.inspect = null;
    view.active = view.slots[0] ?? null;
    view.lensPointer = null;
    renderPanes();
  });
  byId("lens").addEventListener("click", () => setLens(!view.lensEnabled));
  byId("lens-power").addEventListener("change", (event) => {
    view.lensPower = Number(event.target.value);
    scheduleLoupe();
  });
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
    const index = view.slots.indexOf(view.active);
    [view.slots[0], view.slots[index]] = [view.slots[index], view.slots[0]];
    view.lensPointer = null;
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
      if (!event.repeat) {
        if (view.mode !== "rank") save(marking[key]);
        else if (key === "0") submitRanking("undo");
      }
    } else if (key.toLowerCase() === "m") {
      if (!event.repeat) setLens(!view.lensEnabled);
    } else if (key === "ArrowLeft" || key === "ArrowRight") {
      event.preventDefault();
      const right = key === "ArrowRight";
      if (view.mode === "rank" && view.ranking?.pair) {
        if (!event.repeat) submitRanking(right ? "right" : "left");
      } else {
        const photos = view.mode === "rank" ? (view.ranking?.order ?? []) : pendingInOrder();
        const active = photos.indexOf(view.active);
        const next = active < 0 ? photos[0] : photos[active + (right ? 1 : -1)];
        if (next) selectPhoto(next, true);
      }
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
