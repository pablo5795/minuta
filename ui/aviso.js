"use strict";
// Ventanita de la esquina: reunión detectada, reunión terminada o aviso breve.
const tauri = window.__TAURI__;
const invoke = tauri ? tauri.core.invoke : (cmd, args) => window.__MINUTA_MOCK__.invoke(cmd, args);
const $ = (id) => document.getElementById(id);
let autoClose;

const darkQuery = window.matchMedia("(prefers-color-scheme: dark)");
async function applyTheme() {
  let theme = "system";
  try { theme = (await invoke("get_settings")).settings.theme; } catch { /* por defecto */ }
  const dark = theme === "dark" || (theme === "system" && darkQuery.matches);
  document.documentElement.dataset.theme = dark ? "dark" : "light";
}

function button(label, cls, action) {
  const b = document.createElement("button");
  b.className = `btn ${cls}`;
  b.textContent = label;
  b.onclick = () => invoke("notice_action", { action });
  return b;
}

async function render() {
  const n = await invoke("notice_info");
  if (!n) return;
  $("aviso-title").textContent = n.title;
  $("aviso-text").textContent = n.text;
  const actions = $("aviso-actions");
  clearTimeout(autoClose);
  if (n.kind === "start") {
    const rec = button("Grabar", "primary", "record");
    rec.prepend(Object.assign(document.createElement("span"), { className: "dot", style: "background: #fff" }));
    actions.replaceChildren(rec, button("Ahora no", "", "dismiss"));
  } else if (n.kind === "end") {
    actions.replaceChildren(button("Detener y generar acta", "danger", "stop"), button("Seguir grabando", "", "dismiss"));
  } else {
    actions.replaceChildren();
    autoClose = setTimeout(() => invoke("notice_action", { action: "dismiss" }), 4000);
  }
}

$("aviso-close").onclick = () => invoke("notice_action", { action: "dismiss" });
document.addEventListener("keydown", (e) => { if (e.key === "Escape") invoke("notice_action", { action: "dismiss" }); });
if (tauri?.event) tauri.event.listen("aviso-update", render);
applyTheme().then(render);
