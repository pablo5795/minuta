"use strict";

// En la app, Tauri inyecta window.__TAURI__. Para probar la interfaz en un
// navegador se puede definir window.__MINUTA_MOCK__ con las mismas funciones.
const tauri = window.__TAURI__;
const invoke = tauri ? tauri.core.invoke : (cmd, args) => window.__MINUTA_MOCK__.invoke(cmd, args);
const fileSrc = tauri ? (p) => tauri.core.convertFileSrc(p) : (p) => p;

const S = {
  info: null,
  meetings: [],
  query: "",
  selected: null,
  detail: null,
  tab: "acta",
  processing: {},
  recording: null, // { id }
  view: "meetings",
  transcriptQuery: "",
  editing: null, // "acta" | "resumen" mientras se edita a mano
  templates: [],
  tplSelected: null,
  tplDraft: null,
  recTemplateTouched: false,
  settings: null, // { settings, devices, meetings_dir, default_meetings_dir }
  capturing: false, // capturando un atajo de teclado en Ajustes
};

// ------------------------------------------------------------------ utilidades

const $ = (id) => document.getElementById(id);

function el(tag, attrs = {}, ...children) {
  const node = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs)) {
    if (v == null || v === false) continue;
    if (k === "class") node.className = v;
    else if (k === "style") node.setAttribute("style", v);
    else if (k.startsWith("on")) node.addEventListener(k.slice(2), v);
    else if (k === "html") node.innerHTML = v; // solo con SVG fijos de este fichero
    else if (k === "value") node.value = v;
    else if (v === true) node.setAttribute(k, "");
    else node.setAttribute(k, v);
  }
  for (const c of children.flat()) {
    if (c == null || c === false) continue;
    node.append(c instanceof Node ? c : document.createTextNode(String(c)));
  }
  return node;
}

const ICON = {
  mic: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><rect x="9" y="3" width="6" height="11" rx="3"/><path d="M5 11a7 7 0 0 0 14 0M12 18v3"/></svg>',
  folder: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linejoin="round" aria-hidden="true"><path d="M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z"/></svg>',
  redo: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" aria-hidden="true"><path d="M20 11a8 8 0 1 0-2.3 5.7M20 4v7h-7"/></svg>',
  trash: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" aria-hidden="true"><path d="M4 7h16M10 11v6M14 11v6M6 7l1 13h10l1-13M9 7V4h6v3"/></svg>',
  play: '<svg viewBox="0 0 24 24" fill="currentColor" aria-hidden="true"><path d="M7 4v16l13-8z"/></svg>',
  pause: '<svg viewBox="0 0 24 24" fill="currentColor" aria-hidden="true"><path d="M6 4h4v16H6zM14 4h4v16h-4z"/></svg>',
  search: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" aria-hidden="true"><circle cx="11" cy="11" r="7"/><path d="m20 20-3.5-3.5"/></svg>',
  pencil: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M4 20h4L19 9l-4-4L4 16z"/></svg>',
  check: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="3" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="m5 12 5 5 9-10"/></svg>',
  up: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="m6 15 6-6 6 6"/></svg>',
  down: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="m6 9 6 6 6-6"/></svg>',
  x: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" aria-hidden="true"><path d="M6 6l12 12M18 6 6 18"/></svg>',
  export: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" aria-hidden="true"><path d="M12 3v12m0 0-4-4m4 4 4-4M4 21h16"/></svg>',
  spark: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M12 3v4M12 17v4M3 12h4M17 12h4M6 6l2.5 2.5M15.5 15.5 18 18M6 18l2.5-2.5M15.5 8.5 18 6"/></svg>',
};

const pad = (n) => String(n).padStart(2, "0");

function fmtClock(s) {
  s = Math.max(0, Math.floor(s));
  return `${pad(Math.floor(s / 3600))}:${pad(Math.floor((s % 3600) / 60))}:${pad(s % 60)}`;
}

function fmtDuration(s) {
  if (!s) return "";
  if (s < 60) return `${Math.round(s)} s`;
  const m = Math.round(s / 60);
  if (m < 60) return `${m} min`;
  return `${Math.floor(m / 60)} h ${pad(m % 60)} min`;
}

const fmtHour = (d) => d.toLocaleTimeString("es-ES", { hour: "2-digit", minute: "2-digit" });
const fmtSize = (mb) => (mb >= 1000 ? `${(mb / 1024).toFixed(1).replace(".", ",")} GB` : `${mb} MB`);

function dayLabel(d) {
  const today = new Date();
  const start = (x) => new Date(x.getFullYear(), x.getMonth(), x.getDate()).getTime();
  const diff = Math.round((start(today) - start(d)) / 86400000);
  if (diff === 0) return "Hoy";
  if (diff === 1) return "Ayer";
  const txt = d.toLocaleDateString("es-ES", { weekday: "long", day: "numeric", month: "long" });
  return txt.charAt(0).toUpperCase() + txt.slice(1);
}

function normalize(s) {
  return s.toLowerCase().normalize("NFD").replace(/[̀-ͯ]/g, "");
}

let toastTimer;
function toast(msg) {
  const t = $("toast");
  t.textContent = msg;
  t.classList.remove("hidden");
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => t.classList.add("hidden"), 4500);
}

async function call(cmd, args) {
  try {
    return await invoke(cmd, args);
  } catch (e) {
    toast(typeof e === "string" ? e : e?.message || "Algo ha fallado");
    throw e;
  }
}

// ------------------------------------------------------------------ modales

function modal(build) {
  return new Promise((resolve) => {
    const root = $("modal-root");
    const close = (value) => {
      root.replaceChildren();
      document.removeEventListener("keydown", onKey);
      resolve(value);
    };
    const onKey = (e) => { if (e.key === "Escape") close(null); };
    document.addEventListener("keydown", onKey);
    const box = el("div", { class: "card modal", role: "dialog", "aria-modal": "true" });
    build(box, close);
    const back = el("div", { class: "modal-back", onclick: (e) => { if (e.target === back) close(null); } }, box);
    root.replaceChildren(back);
    (box.querySelector("input") || box.querySelector(".btn.primary, .btn.danger"))?.focus();
  });
}

function confirmModal({ title, text, ok = "Aceptar", danger = false }) {
  return modal((box, close) => {
    box.append(
      el("h2", {}, title),
      text ? el("p", {}, text) : null,
      el("div", { class: "modal-actions" },
        el("button", { class: "btn", onclick: () => close(false) }, "Cancelar"),
        el("button", { class: `btn ${danger ? "danger" : "primary"}`, onclick: () => close(true) }, ok)),
    );
  });
}

function promptModal({ title, label, value = "", ok = "Guardar" }) {
  return modal((box, close) => {
    const input = el("input", { class: "input", type: "text", value });
    const submit = () => close(input.value.trim() || null);
    input.addEventListener("keydown", (e) => { if (e.key === "Enter") submit(); });
    box.append(
      el("h2", {}, title),
      el("label", { class: "field" }, label, input),
      el("div", { class: "modal-actions" },
        el("button", { class: "btn", onclick: () => close(null) }, "Cancelar"),
        el("button", { class: "btn primary", onclick: submit }, ok)),
    );
    setTimeout(() => input.select(), 0);
  });
}

// ------------------------------------------------------------------ descargas de modelos

/** Modelo de IA en uso o, si aún no hay ninguno, el recomendado para este equipo. */
const llmModel = () => S.info.models.find((m) => m.id === (S.info.active_llm || S.info.recommended_llm));
async function refreshInfo() {
  S.info = await invoke("app_info");
}
const TIERS = { low: "básico", medium: "medio", high: "alto" };
const CPU_KO = "Este procesador no es compatible con el motor de transcripción (le faltan las instrucciones AVX2, que tienen los Intel desde 2013 y los AMD desde 2015). Minuta puede grabar, pero no transcribir en este equipo.";

/** Descarga un modelo mostrando el progreso con `onProgress(pct, texto)`. */
async function downloadWithProgress(modelId, onProgress) {
  const poll = setInterval(async () => {
    const st = await invoke("download_status");
    const pct = st.total ? Math.min(100, (st.downloaded / st.total) * 100) : 0;
    onProgress(pct, `${(st.downloaded / 1048576).toFixed(0)} de ${(st.total / 1048576).toFixed(0)} MB`);
  }, 400);
  try {
    await invoke("download_model", { model: modelId });
  } finally {
    clearInterval(poll);
  }
  S.info = await invoke("app_info");
}

// ------------------------------------------------------------------ primer arranque

let setupChoice = null;

function showSetup() {
  $("app").classList.add("hidden");
  $("setup").classList.remove("hidden");
  const info = S.info;
  const rec = info.models.find((m) => m.id === info.recommended_whisper);
  const hw = info.hardware;
  $("setup-hw").textContent = !hw.cpu_ok ? CPU_KO :
    `Tu equipo tiene ${hw.cores} núcleos y ${Math.round(hw.ram_gb)} GB de RAM` +
    (hw.gpu ? `, y una GPU compatible (${hw.gpu}) que se usará para ir más rápido` : "") +
    `. Te recomendamos ${rec.name} para transcribir. Podrás cambiarlo en Ajustes.`;
  setupChoice = setupChoice || info.recommended_whisper;
  renderSetupChoices();
  const llm = llmModel();
  $("setup-llm").classList.toggle("hidden", !info.llm_runtime || info.llm_installed);
  $("setup-llm-text").textContent =
    `Descargar también el modelo de IA para actas y resúmenes (${llm.name}, ${fmtSize(llm.approx_mb)}).`;
  $("setup-start").onclick = startSetupDownload;
  $("setup-cancel").onclick = () => invoke("cancel_download");
}

function renderSetupChoices() {
  const box = $("setup-choices");
  box.replaceChildren(
    ...S.info.models.filter((m) => m.kind === "whisper").map((m) =>
      el("label", { class: `choice ${m.id === setupChoice ? "on" : ""}` },
        el("input", {
          type: "radio", name: "model", value: m.id, checked: m.id === setupChoice,
          onchange: () => { setupChoice = m.id; renderSetupChoices(); },
        }),
        el("div", { style: "display: flex; flex-direction: column; gap: 4px" },
          el("span", { class: "name" }, m.name,
            m.id === S.info.recommended_whisper ? el("span", { class: "badge" }, "Recomendado") : null),
          el("span", { class: "muted", style: "font-size: 13px" },
            `${m.description} Unos ${fmtSize(m.approx_mb)}${m.installed ? " · ya descargado" : ""}.`)),
      )),
  );
}

async function startSetupDownload() {
  const busy = (on) => {
    $("setup-start").disabled = on;
    $("setup-cancel").classList.toggle("hidden", !on);
    $("setup-progress").classList.toggle("hidden", !on);
    document.querySelectorAll("#setup input").forEach((i) => (i.disabled = on));
  };
  const show = (label) => (pct, text) => {
    $("setup-bar").style.width = `${pct}%`;
    $("setup-progress-pct").textContent = `${Math.floor(pct)} %`;
    $("setup-progress-label").textContent = `${label}… ${text}`;
  };
  const withLlm = !$("setup-llm").classList.contains("hidden") && $("setup-llm-check").checked;
  $("setup-error").classList.add("hidden");
  busy(true);
  try {
    await downloadWithProgress(setupChoice, show(withLlm ? "1/2 · Modelo de transcripción" : "Descargando"));
    if (withLlm) await downloadWithProgress(llmModel().id, show("2/2 · Modelo de IA"));
    await showApp();
  } catch (e) {
    busy(false);
    $("setup-error").textContent = typeof e === "string" ? e : "No se pudo descargar el modelo.";
    $("setup-error").classList.remove("hidden");
    $("setup-start").textContent = "Reintentar";
    if (S.info.whisper_ready) {
      // La transcripción ya está; el modelo de IA se puede bajar luego desde el acta.
      $("setup-start").textContent = "Continuar sin el modelo de IA";
      $("setup-start").onclick = showApp;
    }
  }
}

// ------------------------------------------------------------------ lista

// `preferIndex`: posición que se quiere seleccionar si la actual ya no existe
// (por ejemplo, la reunión que estaba debajo de la que se acaba de borrar).
async function loadList(preferIndex = null) {
  S.meetings = await call("list_meetings", { query: S.query || null });
  if (S.selected && !S.meetings.some((m) => m.id === S.selected)) {
    S.selected = null;
  }
  renderList();
  if (!S.selected && S.meetings.length && (!S.query || preferIndex !== null)) {
    const i = Math.min(preferIndex ?? 0, S.meetings.length - 1);
    await select(S.meetings[i].id);
  } else if (!S.selected) {
    S.detail = null;
    renderDetail();
  }
}

function subtitle(m) {
  const p = S.processing[m.id];
  if (p) {
    const pct = p.stage === "Transcribiendo" ? ` ${Math.round(p.progress * 100)} %` : "";
    return el("span", { class: "s busy" }, `${p.stage}…${pct}`);
  }
  if (m.status === "processing") return el("span", { class: "s busy" }, "En cola…");
  if (m.status === "error") return el("span", { class: "s bad" }, "No se pudo transcribir");
  if (m.status === "recording") return el("span", { class: "s bad" }, "Grabando");
  const d = new Date(m.created_at);
  return el("span", { class: "s" }, [fmtHour(d), fmtDuration(m.duration_s)].filter(Boolean).join(" · "));
}

function renderList() {
  const list = $("list");
  if (!S.meetings.length) {
    list.replaceChildren(el("div", { class: "empty-list" },
      S.query ? "No hay reuniones que coincidan con la búsqueda." : "Todavía no hay ninguna."));
    return;
  }
  const nodes = [];
  let last = null;
  for (const m of S.meetings) {
    const label = dayLabel(new Date(m.created_at));
    if (label !== last) {
      nodes.push(el("div", { class: "group-label" }, label));
      last = label;
    }
    nodes.push(el("button", {
      class: `item ${m.id === S.selected ? "selected" : ""}`,
      "aria-current": m.id === S.selected ? "true" : null,
      onclick: () => select(m.id),
    }, el("span", { class: "t" }, m.title), subtitle(m)));
  }
  list.replaceChildren(...nodes);
}

async function select(id) {
  const changed = S.selected !== id;
  S.selected = id;
  S.transcriptQuery = "";
  S.editing = null;
  showView("meetings");
  renderList();
  await loadDetail(changed);
}

async function loadDetail(resetTab = false) {
  if (!S.selected) {
    S.detail = null;
    return renderDetail();
  }
  try {
    S.detail = await invoke("get_meeting", { id: S.selected });
  } catch {
    S.detail = null;
  }
  if (resetTab && S.detail) {
    const generating = S.processing[S.selected]?.kind === "docs";
    S.tab = S.detail.acta || generating ? "acta" : "transcript";
  }
  renderDetail();
}

// ------------------------------------------------------------------ detalle

let audio = null;

function renderDetail() {
  const box = $("detail");
  if (audio) { audio.pause(); audio = null; }
  if (!S.detail) {
    box.replaceChildren(emptyDetail());
    return;
  }
  const { meta } = S.detail;
  const d = new Date(meta.created_at);
  const proc = S.processing[meta.id];
  const transcribing = meta.status === "processing" || proc?.kind === "transcribe";

  const title = el("input", {
    class: "title", value: meta.title, "aria-label": "Título de la reunión",
    onkeydown: (e) => { if (e.key === "Enter") e.target.blur(); },
    onchange: async (e) => {
      const v = e.target.value.trim();
      if (!v) { e.target.value = meta.title; return; }
      S.detail.meta = await call("rename_meeting", { id: meta.id, title: v });
      const item = S.meetings.find((m) => m.id === meta.id);
      if (item) item.title = v;
      renderList();
    },
  });

  const actions = el("div", { class: "actions" },
    el("button", { class: "btn icon-btn", style: "width: 36px; height: 36px", "aria-label": "Abrir carpeta", title: "Abrir carpeta", onclick: () => call("open_meeting_folder", { id: meta.id }), html: ICON.folder }),
    !proc && meta.status === "ready" && S.detail.has_audio ? el("button", { class: "btn", onclick: retranscribe, html: ICON.redo + "Volver a transcribir" }) : null,
    !transcribing ? el("button", { class: "btn dark", onclick: exportModal, html: ICON.export + "Exportar" }) : null,
    !proc ? el("button", { class: "btn ghost icon-btn", "aria-label": "Borrar reunión", title: "Borrar reunión", onclick: removeMeeting, html: ICON.trash }) : null,
  );

  const head = el("div", { class: "detail-head" },
    el("div", { class: "title-wrap" }, title,
      el("div", { class: "meta" },
        [`${dayLabel(d)}, ${fmtHour(d)}`, fmtDuration(meta.duration_s), `Plantilla: ${S.detail.template.name}`].filter(Boolean).join(" · "))),
    actions);

  const inner = el("div", { class: "detail-inner" }, head);

  if (transcribing) {
    inner.append(processingCard(meta.id));
  } else {
    if (meta.status === "error") {
      inner.append(el("div", { class: "banner bad" },
        el("span", {}, meta.error || "No se pudo transcribir la reunión."),
        el("button", { class: "btn", onclick: retranscribe }, "Reintentar")));
    }
    inner.append(...tabsAndBody());
  }
  box.replaceChildren(inner);
}

function emptyDetail() {
  let title, text, action = null;
  if (S.meetings.length) {
    title = "Ninguna reunión seleccionada";
    text = "Elige una reunión de la lista para ver su acta, el resumen y la transcripción.";
  } else if (S.query) {
    title = "Sin resultados";
    text = "Ninguna reunión coincide con la búsqueda.";
  } else {
    title = "No tienes reuniones";
    text = "Cuando empiece una reunión en Teams, Zoom o el navegador, pulsa «Nueva grabación». Al terminar, el acta y la transcripción aparecerán aquí.";
    action = el("button", { class: "btn primary lg", onclick: startRecording, html: ICON.mic + "Nueva grabación" });
  }
  return el("div", { class: "center" },
    el("div", { style: "max-width: 380px; margin-top: 120px; display: flex; flex-direction: column; align-items: center; gap: 10px; text-align: center" },
      el("h2", { style: "font-size: 17px; font-weight: 600" }, title),
      el("p", { class: "muted", style: "line-height: 1.5" }, text),
      action ? el("div", { style: "margin-top: 8px" }, action) : null));
}

function tabsAndBody() {
  const tab = (id, label) => el("button", {
    class: `tab ${S.tab === id ? "active" : ""}`, role: "tab", "aria-selected": S.tab === id ? "true" : "false",
    onclick: () => { S.tab = id; S.editing = null; renderDetail(); },
  }, label);
  const tabs = el("div", { class: "tabs", role: "tablist" },
    tab("acta", "Acta"), tab("resumen", "Resumen"), tab("transcript", "Transcripción"), tab("notes", "Mis notas"));
  let body;
  if (S.tab === "acta") body = docBody("acta");
  else if (S.tab === "resumen") body = docBody("resumen");
  else if (S.tab === "notes") body = notesBody();
  else body = transcriptBody();
  return [tabs, ...body];
}

function processingCard(id) {
  const p = S.processing[id] || { stage: "En cola", progress: 0 };
  const transcribing = p.stage === "Transcribiendo";
  const pct = Math.round((p.progress || 0) * 100);
  const llmNext = S.info.llm_ready;
  return el("div", { class: "card", style: "padding: 24px; display: flex; flex-direction: column; gap: 20px; max-width: 560px" },
    el("ol", { class: "steps" },
      el("li", { class: "step" },
        el("span", { class: "step-mark done", html: ICON.check }),
        el("div", { class: "step-body" }, el("span", { style: "font-weight: 500" }, "Audio guardado"),
          el("span", { class: "muted", style: "font-size: 13px" }, "Micrófono y audio del sistema, por separado"))),
      el("li", { class: "step" },
        el("span", { class: "step-mark now" }),
        el("div", { class: "step-body" },
          el("div", { class: "step-line" },
            el("span", { style: "font-weight: 500" }, transcribing ? "Transcribiendo" : p.stage),
            el("span", { class: "muted num", style: "font-size: 13px", id: "proc-pct" }, transcribing ? `${pct} %` : "")),
          el("div", { class: "bar", role: "progressbar", "aria-label": "Progreso", "aria-valuenow": pct },
            el("div", { id: "proc-bar", style: `width: ${transcribing ? pct : 2}%` })))),
      llmNext ? el("li", { class: "step" },
        el("span", { class: "step-mark" }),
        el("div", { class: "step-body" }, el("span", { class: "muted", style: "font-weight: 500" }, "Acta y resumen"),
          el("span", { class: "muted", style: "font-size: 13px" }, `Plantilla: ${S.detail.template.name}`))) : null,
    ),
    el("div", { class: "note-box" },
      "Todo se procesa en tu equipo, sin internet. Puedes seguir usando el ordenador o grabar otra reunión mientras tanto."));
}

// ---------- acta y resumen

/** Pinta Markdown sencillo (encabezados, listas, casillas, párrafos, negrita) sin usar innerHTML. */
function renderMarkdown(md, onToggle) {
  const root = el("div", { class: "doc" });
  const lines = md.split("\n");
  let para = [];
  let list = null;
  const flushPara = () => {
    if (para.length) root.append(el("p", {}, ...inline(para.join(" "))));
    para = [];
  };
  const flushList = () => { list = null; };
  lines.forEach((raw, i) => {
    const line = raw.trimEnd();
    const t = line.trim();
    if (!t) { flushPara(); flushList(); return; }
    let m;
    if ((m = t.match(/^(#{1,4})\s+(.*)$/))) {
      flushPara(); flushList();
      root.append(el(m[1].length <= 2 ? "h3" : "h4", {}, ...inline(m[2])));
    } else if ((m = t.match(/^[-*]\s+\[( |x|X)\]\s+(.*)$/))) {
      flushPara();
      if (!list || list.dataset.kind !== "tasks") {
        list = el("div", { class: "tasks" }); list.dataset.kind = "tasks"; root.append(list);
      }
      const done = m[1] !== " ";
      list.append(el("label", { class: `task ${done ? "done" : ""}` },
        el("input", { type: "checkbox", checked: done, onchange: () => onToggle && onToggle(i) }),
        el("span", {}, ...inline(m[2]))));
    } else if ((m = t.match(/^[-*]\s+(.*)$/))) {
      flushPara();
      if (!list || list.dataset.kind !== "ul") {
        list = el("ul"); list.dataset.kind = "ul"; root.append(list);
      }
      list.append(el("li", {}, ...inline(m[1])));
    } else {
      flushList();
      para.push(t);
    }
  });
  flushPara();
  return root;
}

function inline(text) {
  return text.split(/(\*\*[^*]+\*\*)/g).filter(Boolean).map((part) =>
    part.startsWith("**") && part.endsWith("**") ? el("strong", {}, part.slice(2, -2)) : part);
}

function toggleTaskLine(md, index) {
  const lines = md.split("\n");
  lines[index] = lines[index].replace(/\[( |x|X)\]/, (_, c) => (c === " " ? "[x]" : "[ ]"));
  return lines.join("\n");
}

async function saveDoc(kind, text) {
  await call("save_doc", { id: S.detail.meta.id, kind, text });
  S.detail[kind] = text;
}

async function regenerate(kind) {
  const { meta } = S.detail;
  const what = kind === "acta" ? "el acta" : kind === "resumen" ? "el resumen" : "el acta y el resumen";
  const exists = kind === "both" ? S.detail.acta || S.detail.resumen : S.detail[kind];
  if (exists) {
    const ok = await confirmModal({
      title: `¿Regenerar ${what}?`,
      text: "Se sustituirá el texto actual, incluidos los cambios que hayas hecho a mano.",
      ok: "Regenerar",
    });
    if (!ok) return;
  }
  await call("generate_docs", { id: meta.id, acta: kind !== "resumen", resumen: kind !== "acta" });
  S.editing = null;
  await refreshProcessing();
  renderDetail();
}

function llmMissingCard() {
  const info = S.info;
  if (!info.llm_runtime) {
    return el("div", { class: "card empty-transcript" },
      "Falta el motor de IA. Comprueba que la carpeta «llama» está junto a Minuta.exe.");
  }
  const m = llmModel();
  const bar = el("div", { style: "width: 0%" });
  const label = el("span", { class: "muted num", style: "font-size: 13px" }, "");
  const progress = el("div", { class: "hidden", style: "display: flex; flex-direction: column; gap: 8px; width: 100%; max-width: 420px" },
    label, el("div", { class: "bar" }, bar));
  const btn = el("button", { class: "btn primary lg" }, `Descargar el modelo (${fmtSize(m.approx_mb)})`);
  btn.onclick = async () => {
    btn.disabled = true;
    progress.classList.remove("hidden");
    try {
      await downloadWithProgress(m.id, (pct, text) => {
        bar.style.width = `${pct}%`;
        label.textContent = `Descargando… ${text}`;
      });
      renderFooter();
      renderDetail();
    } catch (e) {
      toast(typeof e === "string" ? e : "No se pudo descargar el modelo");
      btn.disabled = false;
    }
  };
  return el("div", { class: "card", style: "padding: 32px; display: flex; flex-direction: column; align-items: center; gap: 12px; text-align: center" },
    el("h3", { style: "font-size: 16px; font-weight: 600" }, "Descarga el modelo de IA para generar actas y resúmenes"),
    el("p", { class: "muted", style: "max-width: 460px; line-height: 1.5" },
      `Se descarga una sola vez (${m.name}) y funciona sin internet. Mientras tanto, la transcripción ya está disponible.`),
    btn, progress);
}

function docBody(kind) {
  const d = S.detail;
  const { meta } = d;
  const proc = S.processing[meta.id];
  const text = d[kind];
  const out = [];

  if (meta.docs_stale && text) {
    out.push(el("div", { class: "banner info" },
      el("span", {}, "Has editado la transcripción después de generar el acta y el resumen."),
      el("button", { class: "btn primary", onclick: () => regenerate("both") }, "Regenerar los dos")));
  }
  if (meta.docs_error && !proc) {
    out.push(el("div", { class: "banner bad" },
      el("span", {}, `No se pudo generar: ${meta.docs_error}`),
      el("button", { class: "btn", onclick: () => regenerate(kind) }, "Reintentar")));
  }

  // Barra de herramientas
  const tools = el("div", { class: "toolbar" });
  if (kind === "acta") {
    const select = el("select", {
      class: "input", style: "width: auto; height: 36px; min-width: 200px", "aria-label": "Plantilla del acta",
      onchange: async (e) => {
        S.detail.meta = await call("set_meeting_template", { id: meta.id, templateId: e.target.value });
        S.detail.template = S.templates.find((t) => t.id === e.target.value) || S.detail.template;
        renderDetail();
        if (S.detail.acta) toast("Plantilla cambiada. Pulsa «Regenerar acta» para aplicarla.");
      },
    }, ...S.templates.map((t) => el("option", { value: t.id, selected: t.id === d.template.id }, t.name)));
    tools.append(el("label", { class: "muted", style: "font-size: 13px; display: flex; align-items: center; gap: 8px" }, "Plantilla", select));
  } else {
    const lengths = [["breve", "Breve"], ["completo", "Completo"], ["detallado", "Detallado"]];
    tools.append(el("span", { class: "muted", style: "font-size: 13px" }, "Extensión"),
      el("div", { class: "segmented", role: "radiogroup", "aria-label": "Extensión del resumen" },
        ...lengths.map(([v, label]) => el("button", {
          role: "radio", "aria-checked": meta.summary_length === v ? "true" : "false",
          class: meta.summary_length === v ? "on" : "",
          disabled: !!proc,
          onclick: async () => {
            if (meta.summary_length === v) return;
            S.detail.meta = await call("set_summary_length", { id: meta.id, length: v });
            if (S.info.llm_ready && S.detail.transcript.length) await regenerate("resumen");
            else renderDetail();
          },
        }, label))));
  }
  tools.append(el("span", { style: "flex: 1" }));
  if (text && S.editing !== kind) {
    tools.append(el("button", { class: "btn", disabled: !!proc, onclick: () => { S.editing = kind; renderDetail(); }, html: ICON.pencil + "Editar" }));
  }
  if (S.info.llm_ready && S.editing !== kind) {
    tools.append(el("button", {
      class: "btn", disabled: !!proc || !d.transcript.length, onclick: () => regenerate(kind),
      html: ICON.redo + (kind === "acta" ? "Regenerar acta" : "Regenerar resumen"),
    }));
  }
  out.push(tools);

  // Contenido
  if (proc) {
    const stage = proc.kind === "docs" ? proc.stage : "Esperando a la transcripción";
    out.push(el("div", { class: "card generating" },
      el("span", { class: "spinner", "aria-hidden": "true" }),
      el("div", { style: "display: flex; flex-direction: column; gap: 4px" },
        el("span", { style: "font-weight: 500" }, `${stage}…`),
        el("span", { class: "muted", style: "font-size: 13px" }, "Se hace en tu equipo. Puede tardar unos minutos en reuniones largas."))));
  } else if (S.editing === kind) {
    const area = el("textarea", { class: "textarea doc-editor", "aria-label": kind === "acta" ? "Editar acta" : "Editar resumen" });
    area.value = text;
    out.push(area,
      el("div", { style: "display: flex; justify-content: space-between; align-items: center; gap: 10px" },
        el("span", { class: "muted", style: "font-size: 12px" }, "Formato: «## Sección», «- elemento», «- [ ] tarea»."),
        el("div", { style: "display: flex; gap: 8px" },
          el("button", { class: "btn", onclick: () => { S.editing = null; renderDetail(); } }, "Cancelar"),
          el("button", { class: "btn dark", onclick: async () => { await saveDoc(kind, area.value.trim()); S.editing = null; renderDetail(); } }, "Guardar"))));
    setTimeout(() => area.focus(), 0);
  } else if (text) {
    out.push(el("article", { class: "card doc-card" },
      renderMarkdown(text, async (line) => {
        const next = toggleTaskLine(S.detail[kind], line);
        await saveDoc(kind, next);
        renderDetail();
      })));
  } else if (!S.info.llm_ready) {
    out.push(llmMissingCard());
  } else if (!d.transcript.length) {
    out.push(el("div", { class: "card empty-transcript" }, "No hay transcripción de la que sacar el acta."));
  } else {
    out.push(el("div", { class: "card", style: "padding: 32px; display: flex; flex-direction: column; align-items: center; gap: 12px" },
      el("p", { class: "muted" }, kind === "acta" ? "Esta reunión aún no tiene acta." : "Esta reunión aún no tiene resumen."),
      el("button", { class: "btn primary", onclick: () => regenerate(kind), html: ICON.spark + (kind === "acta" ? "Generar acta" : "Generar resumen") })));
  }
  return out;
}

// ---------- transcripción

function speakerName(key) {
  return S.detail.meta.speakers[key === "yo" ? "yo" : "otros"];
}

async function saveTranscript() {
  S.detail.meta = await call("save_transcript", { id: S.detail.meta.id, segments: S.detail.transcript });
}

function transcriptBody() {
  const { meta, transcript } = S.detail;
  const out = [];

  const search = el("input", {
    type: "search", placeholder: "Buscar en esta transcripción", value: S.transcriptQuery,
    "aria-label": "Buscar en la transcripción",
    oninput: (e) => { S.transcriptQuery = e.target.value; applyTranscriptFilter(); },
  });
  const chip = (key) => el("button", {
    class: "chip", title: "Cambiar nombre",
    onclick: async () => {
      const name = await promptModal({ title: "Cambiar nombre", label: "Nombre para este hablante", value: speakerName(key) });
      if (!name) return;
      S.detail.meta = await call("rename_speaker", { id: meta.id, speaker: key, name });
      renderDetail();
    },
  }, speakerName(key), el("span", { html: ICON.pencil, style: "display: inline-flex" }));

  const searchBox = el("label", { class: "search", html: ICON.search });
  searchBox.append(search);
  out.push(el("div", { class: "toolbar" },
    searchBox,
    el("span", { class: "muted", style: "font-size: 13px" }, "Hablantes:"),
    chip("yo"), chip("otros")));

  if (!transcript.length) {
    out.push(el("div", { class: "card empty-transcript" },
      meta.status === "ready" ? "No se ha detectado voz en la grabación." : "Todavía no hay transcripción."));
    return out;
  }

  const rows = transcript.map((seg, i) => {
    const text = el("div", {
      class: "text", contenteditable: "true", spellcheck: "true", "aria-label": "Texto del segmento",
      onkeydown: (e) => { if (e.key === "Enter" && !e.shiftKey) { e.preventDefault(); e.target.blur(); } },
      onblur: async (e) => {
        const value = e.target.innerText.replace(/\s+\n/g, "\n").trim();
        if (value === seg.text) return;
        if (!value) {
          const ok = await confirmModal({ title: "¿Borrar este fragmento?", text: "Has dejado el texto vacío.", ok: "Borrar", danger: true });
          if (!ok) { e.target.innerText = seg.text; return; }
          S.detail.transcript.splice(i, 1);
          await saveTranscript();
          renderDetail();
          return;
        }
        seg.text = value;
        await saveTranscript();
      },
    }, seg.text);
    return el("div", { class: "row", "data-i": i },
      el("button", { class: "time", title: "Escuchar desde aquí", onclick: () => playFrom(seg.start) }, fmtClock(seg.start)),
      el("span", { class: `who ${seg.speaker === "yo" ? "yo" : "otros"}`, title: speakerName(seg.speaker) }, speakerName(seg.speaker)),
      text);
  });
  out.push(el("div", { class: "card transcript", id: "transcript" }, ...rows));

  if (S.detail.audio_path) out.push(playerBar());
  setTimeout(applyTranscriptFilter, 0);
  return out;
}

function applyTranscriptFilter() {
  const q = normalize(S.transcriptQuery.trim());
  document.querySelectorAll("#transcript .row").forEach((row) => {
    const seg = S.detail.transcript[+row.dataset.i];
    row.classList.toggle("dim", !!q && !normalize(seg.text).includes(q));
  });
}

function playerBar() {
  audio = new Audio(fileSrc(S.detail.audio_path));
  audio.preload = "metadata";
  const playBtn = el("button", { class: "play", "aria-label": "Reproducir", html: ICON.play });
  const cur = el("span", { class: "muted num", style: "font-size: 12px" }, "00:00:00");
  const total = el("span", { class: "muted num", style: "font-size: 12px" }, fmtClock(S.detail.meta.duration_s));
  const seek = el("input", { class: "seek", type: "range", min: 0, max: 1000, value: 0, "aria-label": "Posición" });
  const speeds = [1, 1.25, 1.5, 2];
  const speed = el("button", { class: "btn speed", "aria-label": "Velocidad" }, "1×");
  let lastRow = -1;

  let failed = false;
  const tryPlay = () => audio.play().catch(() => toast("No se pudo reproducir el audio de la reunión."));
  playBtn.onclick = () => {
    if (failed) return toast("No se pudo cargar el audio de la reunión.");
    audio.paused ? tryPlay() : audio.pause();
  };
  speed.onclick = () => {
    const next = speeds[(speeds.indexOf(audio.playbackRate) + 1) % speeds.length];
    audio.playbackRate = next;
    speed.textContent = `${String(next).replace(".", ",")}×`;
  };
  seek.oninput = () => { if (audio.duration) audio.currentTime = (seek.value / 1000) * audio.duration; };
  audio.onplay = () => { playBtn.innerHTML = ICON.pause; playBtn.setAttribute("aria-label", "Pausar"); };
  audio.onpause = () => { playBtn.innerHTML = ICON.play; playBtn.setAttribute("aria-label", "Reproducir"); };
  audio.onloadedmetadata = () => { total.textContent = fmtClock(audio.duration); };
  audio.ontimeupdate = () => {
    const t = audio.currentTime;
    cur.textContent = fmtClock(t);
    if (audio.duration) seek.value = Math.round((t / audio.duration) * 1000);
    const idx = S.detail.transcript.findIndex((s) => t >= s.start && t < s.end + 0.3);
    if (idx !== lastRow) {
      document.querySelector(`#transcript .row[data-i="${lastRow}"]`)?.classList.remove("playing");
      document.querySelector(`#transcript .row[data-i="${idx}"]`)?.classList.add("playing");
      lastRow = idx;
    }
  };
  audio.onerror = () => { failed = true; };
  return el("div", { class: "card player", "aria-label": "Reproductor" }, playBtn, cur, seek, total, speed);
}

function playFrom(t) {
  if (!audio) return;
  audio.currentTime = Math.max(0, t - 0.2);
  audio.play().catch(() => toast("No se pudo reproducir el audio de la reunión."));
}

// ---------- notas

let notesTimer;
function notesBody() {
  const area = el("textarea", {
    class: "textarea notes", placeholder: "Escribe aquí tus notas de la reunión…", "aria-label": "Mis notas",
    oninput: (e) => {
      S.detail.notes = e.target.value;
      clearTimeout(notesTimer);
      const id = S.detail.meta.id;
      const value = e.target.value;
      notesTimer = setTimeout(() => call("save_notes", { id, notes: value }), 600);
    },
  });
  area.value = S.detail.notes;
  return [area, el("div", { class: "muted", style: "font-size: 12px" }, "Se guardan solas y se tienen en cuenta al generar el acta y el resumen.")];
}

// ---------- acciones

async function retranscribe() {
  const { meta } = S.detail;
  const hasDocs = S.detail.acta || S.detail.resumen;
  const ok = await confirmModal({
    title: "¿Volver a transcribir?",
    text: meta.edited || hasDocs
      ? "Se generará de nuevo la transcripción a partir del audio" + (S.info.llm_ready ? ", y después el acta y el resumen" : "") + ". Perderás los cambios que hayas hecho a mano."
      : "Se generará de nuevo la transcripción a partir del audio.",
    ok: "Volver a transcribir",
    danger: meta.edited || !!hasDocs,
  });
  if (!ok) return;
  await call("retranscribe", { id: meta.id });
  await refreshProcessing();
  await loadList();
  await loadDetail();
}

async function removeMeeting() {
  const { meta } = S.detail;
  const ok = await confirmModal({
    title: "¿Borrar la reunión?",
    text: `Se borrarán el audio, la transcripción, el acta, el resumen y las notas de «${meta.title}». No se puede deshacer.`,
    ok: "Borrar",
    danger: true,
  });
  if (!ok) return;
  const index = S.meetings.findIndex((m) => m.id === meta.id);
  await call("delete_meeting", { id: meta.id });
  S.selected = null;
  S.detail = null;
  await loadList(Math.max(index, 0));
}

// ------------------------------------------------------------------ plantillas

async function showTemplates() {
  showView("templates");
  S.templates = await call("list_templates");
  if (!S.tplSelected || !S.templates.some((t) => t.id === S.tplSelected)) {
    S.tplSelected = S.templates[0]?.id || null;
  }
  S.tplDraft = structuredClone(S.templates.find((t) => t.id === S.tplSelected) || null);
  renderTemplates();
}

function renderTemplates() {
  const list = $("tpl-list");
  list.replaceChildren(...S.templates.map((t) => el("button", {
    class: `item ${t.id === S.tplSelected ? "selected" : ""}`,
    onclick: async () => {
      if (!(await leaveTemplate())) return;
      S.tplSelected = t.id;
      S.tplDraft = structuredClone(t);
      renderTemplates();
    },
  }, el("span", { class: "t" }, t.name),
    el("span", { class: "s" }, [t.is_default ? "Predeterminada" : null, t.sections.length === 1 ? "1 sección" : `${t.sections.length} secciones`].filter(Boolean).join(" · ")))));
  renderTemplateEditor();
}

function templateDirty() {
  if (!S.tplDraft) return false;
  const saved = S.templates.find((t) => t.id === S.tplDraft.id);
  return !saved || JSON.stringify(saved) !== JSON.stringify(S.tplDraft);
}

async function leaveTemplate() {
  if (!templateDirty()) return true;
  return confirmModal({ title: "¿Descartar los cambios?", text: "Hay cambios sin guardar en esta plantilla.", ok: "Descartar", danger: true });
}

function renderTemplateEditor() {
  const box = $("tpl-editor");
  const t = S.tplDraft;
  if (!t) { box.replaceChildren(); return; }
  const mark = () => { $("tpl-save").disabled = !templateDirty(); };

  const kinds = [["text", "Texto"], ["list", "Lista"], ["tasks", "Tareas"]];
  const rows = t.sections.map((s, i) => el("div", { class: "sec-row" },
    el("div", { class: "sec-move" },
      el("button", { class: "btn ghost icon-btn", "aria-label": "Subir", disabled: i === 0, html: ICON.up,
        onclick: () => { [t.sections[i - 1], t.sections[i]] = [t.sections[i], t.sections[i - 1]]; renderTemplateEditor(); } }),
      el("button", { class: "btn ghost icon-btn", "aria-label": "Bajar", disabled: i === t.sections.length - 1, html: ICON.down,
        onclick: () => { [t.sections[i + 1], t.sections[i]] = [t.sections[i], t.sections[i + 1]]; renderTemplateEditor(); } })),
    el("input", { class: "input", value: s.name, placeholder: "Nombre de la sección", "aria-label": "Nombre de la sección",
      oninput: (e) => { s.name = e.target.value; mark(); } }),
    el("input", { class: "input", value: s.description, placeholder: "Qué debe incluir (opcional)", "aria-label": "Descripción de la sección",
      oninput: (e) => { s.description = e.target.value; mark(); } }),
    el("select", { class: "input", "aria-label": "Tipo de sección", onchange: (e) => { s.kind = e.target.value; mark(); } },
      ...kinds.map(([v, l]) => el("option", { value: v, selected: s.kind === v }, l))),
    el("button", { class: "btn ghost icon-btn", "aria-label": "Quitar sección", disabled: t.sections.length === 1, html: ICON.x,
      onclick: () => { t.sections.splice(i, 1); renderTemplateEditor(); } })));

  box.replaceChildren(
    el("div", { class: "detail-head" },
      el("h2", { style: "font-size: 22px; font-weight: 600" }, t.name || "Nueva plantilla"),
      el("div", { class: "actions" },
        el("button", { class: "btn", onclick: duplicateTemplate }, "Duplicar"),
        el("button", { class: "btn ghost icon-btn", "aria-label": "Borrar plantilla", title: "Borrar plantilla",
          disabled: S.templates.length <= 1, onclick: deleteTemplate, html: ICON.trash }),
        el("button", { class: "btn dark", id: "tpl-save", onclick: saveTemplate }, "Guardar"))),
    el("div", { class: "grid-2" },
      el("label", { class: "field" }, "Nombre",
        el("input", { class: "input", value: t.name, oninput: (e) => { t.name = e.target.value; mark(); } })),
      el("label", { class: "field" }, "Elegir sola si el título contiene",
        el("input", { class: "input", value: t.keywords.join(", "), placeholder: "Ej.: cliente, presupuesto",
          oninput: (e) => { t.keywords = e.target.value.split(",").map((k) => k.trim()).filter(Boolean); mark(); } }))),
    el("div", { style: "display: flex; flex-direction: column; gap: 8px" },
      el("div", { style: "font-size: 13px; font-weight: 500" }, "Secciones del acta"),
      el("div", { class: "card sec-list" }, ...rows),
      el("button", { class: "btn dashed", style: "align-self: flex-start",
        onclick: () => { t.sections.push({ name: "", description: "", kind: "list" }); renderTemplateEditor(); } }, "+ Añadir sección")),
    el("label", { class: "field" }, "Indicaciones para la IA",
      el("textarea", { class: "textarea", rows: 3, placeholder: "Ej.: tono formal; copia los importes tal cual.",
        oninput: (e) => { t.instructions = e.target.value; mark(); } }, t.instructions)),
    el("label", { style: "display: flex; align-items: center; gap: 10px" },
      el("input", { type: "checkbox", checked: t.is_default, style: "width: 16px; height: 16px",
        onchange: (e) => { t.is_default = e.target.checked; mark(); } }),
      "Usar como plantilla predeterminada"),
    el("p", { class: "muted", style: "font-size: 12px; line-height: 1.5" },
      "Los cambios se aplican a las actas que generes a partir de ahora. Para actualizar un acta ya hecha, ábrela y pulsa «Regenerar acta»."),
  );
  mark();
}

async function saveTemplate() {
  const saved = await call("save_template", { template: S.tplDraft });
  S.templates = await call("list_templates");
  S.tplSelected = saved.id;
  S.tplDraft = structuredClone(S.templates.find((t) => t.id === saved.id));
  renderTemplates();
  toast("Plantilla guardada");
}

async function newTemplate() {
  if (!(await leaveTemplate())) return;
  S.tplSelected = null;
  S.tplDraft = { id: "", name: "", keywords: [], instructions: "", is_default: false,
    sections: [{ name: "Resumen", description: "3-5 frases", kind: "text" }, { name: "Tareas", description: "", kind: "tasks" }] };
  renderTemplates();
}

async function duplicateTemplate() {
  if (!(await leaveTemplate())) return;
  const copy = structuredClone(S.templates.find((t) => t.id === S.tplSelected) || S.tplDraft);
  copy.id = "";
  copy.name = `${copy.name} (copia)`;
  copy.is_default = false;
  S.tplSelected = null;
  S.tplDraft = copy;
  renderTemplates();
}

async function deleteTemplate() {
  const t = S.tplDraft;
  if (!t.id) { S.tplDraft = null; return showTemplates(); }
  const ok = await confirmModal({
    title: "¿Borrar la plantilla?",
    text: `Las reuniones que usaban «${t.name}» pasarán a usar la plantilla predeterminada al regenerar el acta.`,
    ok: "Borrar", danger: true,
  });
  if (!ok) return;
  await call("delete_template", { id: t.id });
  S.tplSelected = null;
  await showTemplates();
}

// ------------------------------------------------------------------ tema

const darkQuery = window.matchMedia("(prefers-color-scheme: dark)");
let themeSetting = "system";
function applyTheme(setting) {
  themeSetting = setting || "system";
  const dark = themeSetting === "dark" || (themeSetting === "system" && darkQuery.matches);
  document.documentElement.dataset.theme = dark ? "dark" : "light";
}
darkQuery.addEventListener("change", () => applyTheme(themeSetting));

// ------------------------------------------------------------------ ajustes

const APPS = [["teams", "Microsoft Teams"], ["zoom", "Zoom"], ["browser", "Reuniones en el navegador (Meet, Zoom web, Teams web)"], ["webex", "Webex"], ["slack", "Slack"]];
const RETENTION = [[0, "Nunca"], [7, "7 días"], [30, "30 días"], [90, "90 días"]];

async function showSettings() {
  showView("settings");
  S.settings = await call("get_settings");
  S.info = await invoke("app_info");
  renderSettings();
}

async function saveSettings(patch) {
  const next = { ...S.settings.settings, ...patch };
  try {
    S.settings.settings = await invoke("save_settings", { settings: next });
  } catch (e) {
    toast(typeof e === "string" ? e : "No se pudo guardar el ajuste");
  }
  renderSettings();
}

function shortcutFromEvent(e) {
  const mods = [];
  if (e.ctrlKey) mods.push("Ctrl");
  if (e.altKey) mods.push("Alt");
  if (e.shiftKey) mods.push("Shift");
  if (e.metaKey) mods.push("Super");
  let key = null;
  if (/^Key[A-Z]$/.test(e.code)) key = e.code.slice(3);
  else if (/^Digit[0-9]$/.test(e.code)) key = e.code.slice(5);
  else if (/^F([1-9]|1[0-2])$/.test(e.code)) key = e.code;
  else if (e.code === "Space") key = "Space";
  if (!key || !mods.length) return null;
  return [...mods, key].join("+");
}

function renderSettings() {
  const box = $("settings");
  const { settings: c, devices } = S.settings;
  const card = (title, ...children) => el("section", { class: "card set-card" }, el("h2", {}, title), ...children);
  const select = (label, value, options, onchange) =>
    el("label", { class: "field" }, label,
      el("select", { class: "input", onchange: (e) => onchange(e.target.value) },
        ...options.map(([v, t]) => el("option", { value: v, selected: String(v) === String(value ?? "") }, t))));
  const check = (label, checked, onchange) => el("label", { class: "check" },
    el("input", { type: "checkbox", checked, onchange: (e) => onchange(e.target.checked) }), label);
  const withMissing = (list, current) => (current && !list.includes(current) ? [...list, current] : list);

  // Grabación
  const shortcutBtn = el("button", {
    class: `btn kbd ${S.capturing ? "capturing" : ""}`,
    onclick: () => { S.capturing = !S.capturing; renderSettings(); },
  }, S.capturing ? "Pulsa la combinación…" : (c.shortcut || "Desactivado").replaceAll("+", " + "));
  const recording = card("Grabación",
    el("div", { class: "grid-2" },
      select("Micrófono (Yo)", c.mic_device || "",
        [["", "Predeterminado de Windows"], ...withMissing(devices.inputs, c.mic_device).map((d) => [d, d])],
        (v) => saveSettings({ mic_device: v || null })),
      select("Salida de audio a capturar (Otros)", c.output_device || "",
        [["", "Predeterminada de Windows"], ...withMissing(devices.outputs, c.output_device).map((d) => [d, d])],
        (v) => saveSettings({ output_device: v || null }))),
    el("div", { class: "set-row" },
      el("div", { style: "display: flex; flex-direction: column; gap: 2px" },
        el("span", {}, "Transcribir durante la reunión"),
        el("span", { class: "muted" }, "Así el acta sale casi al colgar. Usa parte del procesador durante la llamada.")),
      el("select", {
        class: "input", style: "width: auto; height: 36px", "aria-label": "Transcribir durante la reunión",
        onchange: (e) => saveSettings({ live_transcription: e.target.value }),
      },
        ...[["auto", `Automático (en este equipo: ${S.info.live_auto ? "sí" : "no"})`], ["on", "Siempre"], ["off", "Nunca, solo al terminar"]]
          .map(([v, t]) => el("option", { value: v, selected: c.live_transcription === v }, t)))),
    check("Detectar reuniones y preguntar si quiero grabar", c.detect, (v) => saveSettings({ detect: v })),
    el("div", { class: `apps ${c.detect ? "" : "off"}` },
      ...APPS.map(([id, label]) => el("label", { class: "check" },
        el("input", {
          type: "checkbox", checked: c.detect_apps.includes(id),
          onchange: (e) => saveSettings({ detect_apps: e.target.checked ? [...c.detect_apps, id] : c.detect_apps.filter((a) => a !== id) }),
        }), label))),
    detectionCheckRow(),
    el("div", { class: "set-row" },
      el("div", { style: "display: flex; flex-direction: column; gap: 2px" },
        el("span", {}, "Atajo global para empezar o parar"),
        el("span", { class: "muted" }, "Funciona aunque Minuta esté en segundo plano.")),
      el("div", { style: "display: flex; gap: 8px" },
        shortcutBtn,
        c.shortcut ? el("button", { class: "btn ghost", onclick: () => saveSettings({ shortcut: null }) }, "Quitar") : null)));
  if (S.capturing) setTimeout(() => shortcutBtn.focus(), 0);

  // Modelos
  const whisperModels = S.info.models.filter((m) => m.kind === "whisper");
  const dlLabel = el("span", { class: "muted num", style: "font-size: 12px" });
  const useModel = async (id) => {
    const m = S.info.models.find((x) => x.id === id);
    if (!m.installed) {
      const ok = await confirmModal({ title: `¿Descargar ${m.name}?`, text: `Ocupa unos ${fmtSize(m.approx_mb)}. Se usará a partir de la próxima reunión.`, ok: "Descargar" });
      if (!ok) return renderSettings();
    }
    try {
      await downloadWithProgress(id, (pct, text) => { dlLabel.textContent = `Descargando… ${Math.floor(pct)} % (${text})`; });
      toast(`${m.name} listo`);
    } catch (e) {
      toast(typeof e === "string" ? e : "No se pudo descargar el modelo");
    }
    renderFooter();
    renderSettings();
  };
  const hw = S.info.hardware;
  const llmModels = S.info.models.filter((m) => m.kind === "llm");
  const recW = S.info.models.find((m) => m.id === S.info.recommended_whisper);
  const recL = S.info.models.find((m) => m.id === S.info.recommended_llm);
  const pending = [recW, ...(S.info.llm_runtime ? [recL] : [])]
    .filter((m) => m.id !== (m.kind === "llm" ? S.info.active_llm : S.info.active_whisper));
  const useRecommended = async () => {
    const mb = pending.filter((m) => !m.installed).reduce((a, m) => a + m.approx_mb, 0);
    if (mb && !(await confirmModal({ title: "¿Descargar los modelos recomendados?", text: `Ocupan unos ${fmtSize(mb)}. Se usarán a partir de la próxima reunión.`, ok: "Descargar" }))) return;
    try {
      for (const m of pending) {
        await downloadWithProgress(m.id, (pct, text) => { dlLabel.textContent = `${m.name}: ${Math.floor(pct)} % (${text})`; });
      }
      toast("Modelos actualizados");
    } catch (e) {
      toast(typeof e === "string" ? e : "No se pudo descargar el modelo");
    }
    renderFooter();
    renderSettings();
  };
  const PERF = [["auto", "Automático"], ["quality", "Máxima calidad"], ["fast", "Más rápido"]];
  const PERF_HELP = {
    auto: "Elige los modelos según la potencia del equipo.",
    quality: "Los modelos más precisos aunque el equipo vaya justo: tardará más.",
    fast: "Modelos más ligeros: termina antes, con algo menos de precisión.",
  };
  const modelSelect = (label, list, active) => el("select", {
    class: "input", style: "height: 36px", "aria-label": label, onchange: (e) => useModel(e.target.value),
  }, ...(active ? [] : [el("option", { value: "", selected: true, disabled: true }, "Sin descargar")]),
    ...list.map((m) => el("option", { value: m.id, selected: m.id === active },
      `${m.name}${m.id === (m.kind === "llm" ? S.info.recommended_llm : S.info.recommended_whisper) ? " (recomendado)" : ""}${m.installed ? "" : ` · descargar ${fmtSize(m.approx_mb)}`}`)));
  const models = card("Modelos de IA",
    el("div", { class: "muted", style: "font-size: 13px" },
      hw.cpu_ok
        ? `${hw.cores} núcleos · ${Math.round(hw.ram_gb)} GB de RAM · ${hw.gpu ? `GPU: ${hw.gpu}` : "sin GPU compatible (se usa la CPU)"} · equipo de nivel ${TIERS[hw.tier]}`
        : CPU_KO),
    el("div", { class: "set-row" },
      el("div", { style: "display: flex; flex-direction: column; gap: 2px" },
        el("span", {}, "Rendimiento"),
        el("span", { class: "muted" }, PERF_HELP[c.performance] || PERF_HELP.auto)),
      el("div", { class: "segmented", role: "radiogroup", "aria-label": "Rendimiento" },
        ...PERF.map(([v, t]) => el("button", {
          role: "radio", "aria-checked": c.performance === v ? "true" : "false", class: c.performance === v ? "on" : "",
          onclick: async () => { await saveSettings({ performance: v }); await refreshInfo(); renderSettings(); },
        }, t)))),
    el("div", { class: "model-grid" },
      el("span", { class: "muted" }, "Transcripción"),
      modelSelect("Modelo de transcripción", whisperModels, S.info.active_whisper),
      el("span"),
      el("span", { class: "muted" }, "Acta y resumen"),
      modelSelect("Modelo de IA", llmModels, S.info.active_llm),
      el("span")),
    pending.length ? el("div", { class: "set-row recommend" },
      el("span", {}, `Para este equipo y modo se recomienda ${pending.map((m) => m.name).join(" y ")}.`),
      el("button", { class: "btn", onclick: useRecommended },
        pending.some((m) => !m.installed) ? "Descargar y usar" : "Usar")) : null,
    dlLabel);

  // Almacenamiento
  const storage = card("Almacenamiento",
    el("div", { class: "set-row" },
      el("span", { class: "path", title: S.settings.meetings_dir }, S.settings.meetings_dir),
      el("button", {
        class: "btn",
        onclick: async () => {
          const dir = await call("choose_meetings_dir");
          if (dir) {
            toast("Reuniones movidas a la carpeta nueva");
            S.settings = await invoke("get_settings");
            S.selected = null;
            renderSettings();
          }
        },
      }, "Cambiar carpeta")),
    el("div", { class: "set-row" },
      el("span", {}, "Borrar el audio de las reuniones al cabo de"),
      el("select", { class: "input", style: "width: auto; height: 36px", "aria-label": "Borrar el audio",
        onchange: (e) => saveSettings({ audio_retention_days: Number(e.target.value) }) },
        ...RETENTION.map(([v, t]) => el("option", { value: v, selected: c.audio_retention_days === v }, t)))),
    el("div", { class: "muted", style: "font-size: 12px" }, "La transcripción, el acta, el resumen y tus notas se conservan siempre."));

  // General
  const themes = [["system", "Sistema"], ["light", "Claro"], ["dark", "Oscuro"]];
  const general = card("General",
    el("div", { class: "set-row" },
      el("span", {}, "Tema"),
      el("div", { class: "segmented", role: "radiogroup", "aria-label": "Tema" },
        ...themes.map(([v, t]) => el("button", {
          role: "radio", "aria-checked": c.theme === v ? "true" : "false", class: c.theme === v ? "on" : "",
          onclick: () => { applyTheme(v); saveSettings({ theme: v }); },
        }, t)))),
    check("Iniciar Minuta con Windows (en segundo plano)", c.autostart, (v) => saveSettings({ autostart: v })),
    check("Al cerrar la ventana, seguir en segundo plano para detectar reuniones", c.background, (v) => saveSettings({ background: v })));

  box.replaceChildren(el("h1", {}, "Ajustes"), recording, models, storage, general);
}

document.addEventListener("keydown", (e) => {
  if (!S.capturing) return;
  e.preventDefault();
  if (e.key === "Escape") { S.capturing = false; return renderSettings(); }
  const combo = shortcutFromEvent(e);
  if (combo) {
    S.capturing = false;
    saveSettings({ shortcut: combo });
  }
}, true);

// ------------------------------------------------------------------ exportar

function exportModal() {
  const d = S.detail;
  const formats = [["pdf", "PDF", "Para enviar o archivar"], ["docx", "Word", ".docx editable"], ["md", "Markdown", ".md para Notion, Jira…"]];
  const parts = [
    ["acta", "Acta", !!d.acta.trim()],
    ["resumen", "Resumen", !!d.resumen.trim()],
    ["transcript", "Transcripción completa", d.transcript.length > 0],
    ["notes", "Mis notas", !!d.notes.trim()],
  ];
  let format = localStorage.getItem?.("minuta.export.format") || "pdf";
  return modal((box, close) => {
    box.classList.add("wide");
    const fmtBox = el("div", { class: "fmt-grid", role: "radiogroup", "aria-label": "Formato" });
    const drawFormats = () => fmtBox.replaceChildren(...formats.map(([v, name, hint]) =>
      el("label", { class: `fmt ${format === v ? "on" : ""}` },
        el("span", { class: "name" }, el("input", { type: "radio", name: "fmt", checked: format === v, onchange: () => { format = v; drawFormats(); } }), name),
        el("span", { class: "hint" }, hint))));
    drawFormats();
    const checks = parts.map(([key, label, available]) => {
      const input = el("input", { type: "checkbox", checked: available && (key === "acta" || key === "resumen" || (!d.acta.trim() && key === "transcript")), disabled: !available });
      return [key, input, el("label", { class: "check", style: available ? null : "opacity: .45" }, input, label, available ? null : el("span", { class: "muted", style: "font-size: 12px" }, " · vacío"))];
    });
    const openAfter = el("input", { type: "checkbox", checked: true });
    const go = el("button", { class: "btn primary" }, "Exportar…");
    go.onclick = async () => {
      const inc = Object.fromEntries(checks.map(([k, input]) => [k, input.checked]));
      if (!Object.values(inc).some(Boolean)) return toast("Elige al menos una parte para exportar");
      try { localStorage.setItem("minuta.export.format", format); } catch { /* sin almacenamiento */ }
      go.disabled = true;
      try {
        const path = await call("export_meeting", { id: d.meta.id, format, ...inc, open: openAfter.checked });
        if (path) { close(true); toast(`Exportado: ${path}`); } else { go.disabled = false; }
      } catch {
        go.disabled = false;
      }
    };
    box.append(
      el("div", { style: "display: flex; flex-direction: column; gap: 4px" },
        el("h2", {}, "Exportar"), el("span", { class: "muted", style: "font-size: 13px" }, d.meta.title)),
      el("div", { class: "field" }, "Formato", fmtBox),
      el("div", { class: "field" }, "Incluir", ...checks.map((c) => c[2])),
      el("label", { class: "check" }, openAfter, "Abrir el archivo al terminar"),
      el("div", { class: "modal-actions" }, el("button", { class: "btn", onclick: () => close(false) }, "Cancelar"), go));
  });
}

// ------------------------------------------------------------------ grabación

let recPoll = null;

function buildMeter(node) {
  node.replaceChildren(...Array.from({ length: 24 }, () => el("i")));
}

function setMeter(node, level) {
  const on = Math.round(level * 24);
  node.setAttribute("aria-valuenow", Math.round(level * 100));
  [...node.children].forEach((b, i) => b.classList.toggle("on", i < on));
}

function showView(name) {
  S.view = name;
  $("view-meetings").classList.toggle("hidden", name !== "meetings");
  $("view-recording").classList.toggle("hidden", name !== "recording");
  $("view-templates").classList.toggle("hidden", name !== "templates");
  $("view-settings").classList.toggle("hidden", name !== "settings");
  $("nav-meetings").classList.toggle("active", name === "meetings");
  $("nav-templates").classList.toggle("active", name === "templates");
  $("nav-settings").classList.toggle("active", name === "settings");
}

function renderRecordButton(levels) {
  const b = $("record-btn");
  if (S.recording) {
    b.className = "record-btn live num";
    b.replaceChildren(el("span", { class: "dot rec" }), `Grabando · ${fmtClock(levels ? levels.elapsed_s : 0)}`);
    b.setAttribute("aria-label", "Ir a la grabación en curso");
  } else {
    b.className = "record-btn";
    b.innerHTML = ICON.mic;
    b.append("Nueva grabación");
    b.removeAttribute("aria-label");
  }
}

async function fillRecTemplates(selectedId) {
  S.templates = await invoke("list_templates");
  const sel = $("rec-template");
  sel.replaceChildren(...S.templates.map((t) => el("option", { value: t.id, selected: t.id === selectedId }, t.name)));
}

async function startRecording(title) {
  if (S.recording) return showRecording();
  title = typeof title === "string" ? title : "";
  const id = await call("start_recording", { title: title || null });
  S.recording = { id };
  $("rec-title").value = title;
  $("rec-notes").value = "";
  S.recTemplateTouched = false;
  const def = await invoke("template_for_title", { title });
  await fillRecTemplates(def.id);
  showRecording();
  loadList();
}

/** Fila de Ajustes que enseña qué ve Minuta ahora mismo, para entender por qué salta o no el aviso. */
function detectionCheckRow() {
  const out = el("div", { class: "detect-out", hidden: true });
  const exe = (key) => key.split(/[\\/#]/).pop();
  const run = async () => {
    btn.disabled = true;
    try {
      const r = await invoke("detection_check");
      const { users, players, windows, source, error } = r.snapshot;
      const lines = [];
      const item = (u) => {
        const name = exe(u.key);
        const titles = windows.filter((w) => w.exe === name.toLowerCase()).map((w) => w.title);
        return el("div", { class: "detect-item" }, el("strong", {}, name),
          titles.length ? el("span", { class: "muted" }, ` · ${titles.join(" · ")}`) : null);
      };
      if (users.length) lines.push(el("div", {}, "Están usando el micrófono:"), ...users.map(item));
      else lines.push(el("div", {}, "Ningún programa está usando el micrófono ahora mismo."));
      if (players.length) lines.push(el("div", {}, "Apps de reuniones o navegadores reproduciendo sonido:"), ...players.map(item));
      if (r.found) {
        const how = r.found.by_sound ? " por el sonido (si suena unos segundos seguidos, preguntará)" : "";
        lines.push(el("div", { class: "detect-ok" },
          `Minuta lo reconoce como una reunión de ${r.found.label}${how}${r.enabled ? "." : ", pero la detección está desactivada."}`));
      } else if (users.length || players.length) {
        lines.push(el("div", { class: "detect-warn" }, "Nada de esto parece una reunión de las apps activadas arriba, así que no se preguntará."));
      } else {
        lines.push(el("div", { class: "muted" }, "Entra en la reunión y vuelve a comprobar. Sin micrófono, Minuta la reconoce por el sonido de la llamada."));
      }
      if (error) lines.push(el("div", { class: "muted" }, `Consulta de audio no disponible (${error}); se ha usado el registro de Windows.`));
      else lines.push(el("div", { class: "muted" }, source === "audio" ? "Fuente: sesiones de audio de Windows." : "Fuente: registro de Windows."));
      out.replaceChildren(...lines);
      out.hidden = false;
    } catch (e) {
      out.replaceChildren(el("div", { class: "detect-warn" }, String(e)));
      out.hidden = false;
    } finally {
      btn.disabled = false;
    }
  };
  const btn = el("button", { class: "btn", onclick: run }, "Comprobar ahora");
  return el("div", { style: "display: flex; flex-direction: column; gap: 10px" },
    el("div", { class: "set-row" },
      el("div", { style: "display: flex; flex-direction: column; gap: 2px" },
        el("span", {}, "Comprobar la detección"),
        el("span", { class: "muted" }, "Muestra qué programas usan el micrófono y si Minuta preguntaría por ellos.")),
      btn),
    out);
}

/** Atajo global o menú de la bandeja: empieza o para sin tener que abrir la ventana. */
async function toggleRecording() {
  const hidden = document.visibilityState === "hidden";
  const shortcut = S.settings?.settings.shortcut;
  if (S.recording) {
    await stopRecording();
    if (hidden) invoke("notify_info", { title: "Grabación detenida", text: "Minuta está generando la transcripción y el acta." });
  } else {
    await startRecording();
    if (hidden) invoke("notify_info", { title: "Grabando", text: shortcut ? `Pulsa ${shortcut} para detener.` : "Abre Minuta para detener." });
  }
}

function showRecording() {
  showView("recording");
  buildMeter($("meter-mic"));
  buildMeter($("meter-sys"));
  if (!$("rec-template").options.length) fillRecTemplates(null);
  clearInterval(recPoll);
  recPoll = setInterval(updateRecording, 150);
  updateRecording();
}

async function updateRecording() {
  const st = await invoke("recording_status");
  if (!st) {
    clearInterval(recPoll);
    S.recording = null;
    renderRecordButton();
    return;
  }
  S.recording = { id: st.id };
  const lv = st.levels;
  renderRecordButton(lv);
  if (S.view !== "recording") return;
  if (!$("rec-title").value && document.activeElement !== $("rec-title")) $("rec-title").placeholder = st.title;
  $("rec-clock").textContent = fmtClock(lv.elapsed_s);
  const state = $("rec-state");
  state.classList.toggle("paused", lv.paused);
  state.replaceChildren(el("span", { class: lv.paused ? "dot" : "dot rec", style: lv.paused ? "background: var(--muted)" : null }),
    el("span", {}, lv.paused ? "En pausa" : "Grabando"));
  $("rec-pause").textContent = lv.paused ? "Reanudar" : "Pausar";
  setMeter($("meter-mic"), lv.paused ? 0 : lv.mic);
  setMeter($("meter-sys"), lv.paused ? 0 : lv.system);
  $("rec-mic-name").textContent = st.devices.mic || "No disponible";
  $("rec-sys-name").textContent = st.devices.system || "No disponible";

  const warn = $("rec-warning");
  let msg = st.devices.warning;
  if (!msg && st.devices.system && !lv.system_receiving && lv.elapsed_s > 8) {
    msg = "Todavía no llega sonido del sistema. Es normal si aún no ha hablado nadie en la reunión.";
  }
  warn.textContent = msg || "";
  warn.classList.toggle("hidden", !msg);
}

let titleTimer;
function onRecTitleInput() {
  if (S.recTemplateTouched) return;
  clearTimeout(titleTimer);
  titleTimer = setTimeout(async () => {
    const t = await invoke("template_for_title", { title: $("rec-title").value });
    $("rec-template").value = t.id;
  }, 300);
}

async function stopRecording() {
  $("rec-stop").disabled = true;
  try {
    const id = await call("stop_recording", {
      title: $("rec-title").value,
      notes: $("rec-notes").value,
      templateId: $("rec-template").value || null,
    });
    clearInterval(recPoll);
    S.recording = null;
    renderRecordButton();
    await refreshProcessing();
    S.query = "";
    $("search").value = "";
    $("rec-template").replaceChildren();
    await loadList();
    await select(id);
  } finally {
    $("rec-stop").disabled = false;
  }
}

async function discardRecording() {
  const ok = await confirmModal({
    title: "¿Descartar la grabación?", text: "Se borrará el audio grabado hasta ahora.", ok: "Descartar", danger: true,
  });
  if (!ok) return;
  await call("discard_recording");
  clearInterval(recPoll);
  S.recording = null;
  $("rec-template").replaceChildren();
  renderRecordButton();
  showView("meetings");
  await loadList();
}

async function togglePause() {
  const paused = $("rec-pause").textContent === "Pausar";
  await call("pause_recording", { paused });
  updateRecording();
}

// ------------------------------------------------------------------ sondeo del procesado

async function refreshProcessing() {
  const prev = S.processing;
  S.processing = await invoke("processing_status");
  const ids = new Set([...Object.keys(prev), ...Object.keys(S.processing)]);
  // Cambio de fase (cola → transcribir → generar acta → terminado).
  const phaseChanged = [...ids].some((id) => (prev[id]?.kind || null) !== (S.processing[id]?.kind || null)
    || (prev[id]?.stage || null) !== (S.processing[id]?.stage || null) && S.processing[id]?.stage !== "Transcribiendo");

  if (phaseChanged) {
    await loadList();
    const typing = document.activeElement?.closest?.("#detail") && document.activeElement.matches("textarea, [contenteditable], input");
    if (S.selected && ids.has(S.selected) && S.view === "meetings" && !S.editing && !typing) await loadDetail();
  } else if (Object.keys(S.processing).length) {
    renderList();
    const p = S.processing[S.selected];
    if (p && p.stage === "Transcribiendo" && $("proc-bar")) {
      const pct = Math.round(p.progress * 100);
      $("proc-bar").style.width = `${pct}%`;
      $("proc-pct").textContent = `${pct} %`;
    }
  }
  renderFooter();
}

function renderFooter() {
  const n = Object.keys(S.processing).length;
  $("foot-status").replaceChildren(
    el("span", { class: n ? "dot busy" : "dot ok" }),
    n ? `Procesando ${n === 1 ? "1 reunión" : `${n} reuniones`}` : "Listo · 100 % local");
  const w = S.info.models.find((x) => x.id === S.info.active_whisper);
  const l = S.info.llm_ready ? llmModel() : null;
  $("foot-model").textContent = [w?.name, l?.name].filter(Boolean).join(" · ");
  $("foot-gpu").textContent = !S.info.hardware.cpu_ok ? "Procesador no compatible con la transcripción"
    : S.info.gpu ? `GPU: ${S.info.gpu}` : "Sin GPU compatible: se usa la CPU";
}

// ------------------------------------------------------------------ arranque

async function showApp() {
  $("setup").classList.add("hidden");
  $("app").classList.remove("hidden");
  renderRecordButton();
  S.templates = await invoke("list_templates");
  S.processing = await invoke("processing_status");
  renderFooter();
  await loadList();
  setInterval(refreshProcessing, 1000);
  invoke("recording_status").then(async (st) => {
    if (st) {
      S.recording = { id: st.id };
      await fillRecTemplates(st.template_id);
      showRecording();
    }
  });
}

let searchTimer;
function wire() {
  // Si se sale de Plantillas con cambios sin guardar, se pregunta antes.
  const guard = (fn) => async () => { if (S.view !== "templates" || (await leaveTemplate())) fn(); };
  $("record-btn").onclick = guard(startRecording);
  $("nav-meetings").onclick = guard(() => { showView("meetings"); loadList(); });
  $("nav-templates").onclick = async () => { if (S.view === "templates" || (await leaveTemplate())) showTemplates(); };
  $("nav-settings").onclick = guard(showSettings);
  $("tpl-new").onclick = newTemplate;
  $("rec-stop").onclick = stopRecording;
  $("rec-discard").onclick = discardRecording;
  $("rec-pause").onclick = togglePause;
  $("rec-title").oninput = onRecTitleInput;
  $("rec-template").onchange = () => { S.recTemplateTouched = true; };
  $("search").oninput = (e) => {
    clearTimeout(searchTimer);
    searchTimer = setTimeout(() => { S.query = e.target.value.trim(); S.selected = null; loadList(); }, 250);
  };
}

function listenBackground() {
  if (!tauri?.event) return;
  // Avisos de reunión, atajo global y menú de la bandeja (ver background.rs).
  tauri.event.listen("ui-start-recording", (e) => { if (!S.recording) startRecording(e.payload || ""); });
  tauri.event.listen("ui-stop-recording", () => { if (S.recording) stopRecording(); });
  tauri.event.listen("ui-toggle-recording", () => toggleRecording());
}

async function boot() {
  wire();
  listenBackground();
  try {
    S.settings = await invoke("get_settings");
    applyTheme(S.settings.settings.theme);
  } catch {
    applyTheme("system");
  }
  S.info = await invoke("app_info");
  if (S.info.whisper_ready) await showApp();
  else showSetup();
}

boot().catch((e) => toast(String(e)));
