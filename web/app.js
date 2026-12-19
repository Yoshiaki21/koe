// koe WebUI（素の JS。ビルド工程なし）
"use strict";

const API = "/api/v1";
const $ = (s) => document.querySelector(s);
const $$ = (s) => Array.from(document.querySelectorAll(s));

function el(tag, attrs = {}, ...children) {
  const e = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs)) {
    if (k === "class") e.className = v;
    else if (k.startsWith("on")) e.addEventListener(k.slice(2), v);
    else if (v !== undefined && v !== null) e.setAttribute(k, v);
  }
  for (const c of children) {
    if (c === null || c === undefined) continue;
    e.append(c instanceof Node ? c : document.createTextNode(String(c)));
  }
  return e;
}

class ApiError extends Error {
  constructor(status, code, message) {
    super(message);
    this.status = status;
    this.code = code;
  }
}

async function api(method, path, body) {
  const opt = { method, headers: {}, credentials: "same-origin" };
  if (body !== undefined) {
    opt.headers["Content-Type"] = "application/json";
    opt.body = JSON.stringify(body);
  }
  const res = await fetch(API + path, opt);
  let data = null;
  try { data = await res.json(); } catch (_) { /* 本文なし */ }
  if (!res.ok) {
    const err = (data && data.error) || {};
    if (res.status === 401 && (err.code === "login_required" || err.code === "unauthorized")) showLogin();
    throw new ApiError(res.status, err.code || "http_" + res.status, err.message || res.statusText);
  }
  return data;
}

const fmtBytes = (n) => {
  if (!n) return "—";
  const u = ["B", "KB", "MB", "GB"];
  let i = 0;
  while (n >= 1024 && i < u.length - 1) { n /= 1024; i++; }
  return n.toFixed(i ? 1 : 0) + " " + u[i];
};
const fmtTime = (s) => (s ? new Date(s).toLocaleString("ja-JP") : "—");

function banner(msg) {
  const b = $("#banner");
  b.textContent = msg || "";
  b.classList.toggle("hidden", !msg);
}

// ------------------------------------------------------------------
// ログインとタブ
// ------------------------------------------------------------------

let session = null;

async function checkSession() {
  session = await api("GET", "/admin/session");
  const who = $("#whoami");
  who.replaceChildren();
  if (session.localhost_bypass) who.append("localhost（認証省略）");
  else if (session.logged_in) who.append("管理者", el("button", { onclick: logout }, "ログアウト"));
  if (session.admin) {
    $("#login").classList.add("hidden");
    $("#app").classList.remove("hidden");
    return true;
  }
  showLogin();
  return false;
}

function showLogin() {
  $("#app").classList.add("hidden");
  $("#login").classList.remove("hidden");
  const msg = $("#login-msg");
  if (session && !session.password_set) {
    msg.textContent = "管理用パスワードが未設定です。サーバと同じ PC（localhost）から開いて、設定タブでパスワードを設定してください。";
    $("#login-form").classList.add("hidden");
  } else {
    msg.textContent = "管理用パスワードでログインしてください。";
    $("#login-form").classList.remove("hidden");
  }
}

$("#login-form").addEventListener("submit", async (e) => {
  e.preventDefault();
  try {
    await api("POST", "/admin/login", { password: $("#login-password").value });
    $("#login-password").value = "";
    if (await checkSession()) start();
  } catch (err) {
    $("#login-msg").textContent = err.message;
  }
});

async function logout() {
  await api("POST", "/admin/logout");
  location.reload();
}

let currentTab = "input";
function selectTab(name) {
  currentTab = name;
  for (const b of $$("#tabs button")) b.classList.toggle("active", b.dataset.tab === name);
  for (const p of $$(".panel")) p.classList.toggle("hidden", p.dataset.panel !== name);
  if (name === "models") loadModels();
  if (name === "tokens") loadTokens();
  if (name === "settings") loadConfig();
  if (name === "status") loadStatus();
}
for (const b of $$("#tabs button")) b.addEventListener("click", () => selectTab(b.dataset.tab));

// ------------------------------------------------------------------
// 音声入力
// ------------------------------------------------------------------

const rec = {
  ws: null,
  ctx: null,
  stream: null,
  node: null,
  running: false,
  pressed: false,
  mode: "vad",
};
let config = null;
const textArea = $("#text");
// テキストエリアのカーソル位置（フォーカスが外れても覚えておく）
let caret = { start: 0, end: 0 };
const saveCaret = () => { caret = { start: textArea.selectionStart, end: textArea.selectionEnd }; };
for (const ev of ["keyup", "click", "select", "input", "blur"]) textArea.addEventListener(ev, saveCaret);

$("#auto-copy").checked = localStorage.getItem("koe.autoCopy") === "1";
$("#auto-copy").addEventListener("change", (e) => localStorage.setItem("koe.autoCopy", e.target.checked ? "1" : "0"));
$("#mode").value = localStorage.getItem("koe.mode") || "vad";
$("#mode").addEventListener("change", async (e) => {
  localStorage.setItem("koe.mode", e.target.value);
  if (rec.running) { await stopRec(); await startRec(); }
  updatePttButton();
});

function setState(kind) {
  const labels = { idle: "停止中", waiting: "待機", speaking: "発話中", recognizing: "認識中" };
  const s = $("#rec-state");
  s.textContent = labels[kind];
  s.className = "state " + kind;
}

function updatePttButton() {
  $("#ptt").disabled = !(rec.running && rec.mode === "ptt");
}

function insertText(t) {
  if (!t) return;
  const v = textArea.value;
  const start = Math.min(caret.start, v.length);
  const end = Math.min(caret.end, v.length);
  textArea.setRangeText(t, start, end, "end");
  caret = { start: start + t.length, end: start + t.length };
  if (document.activeElement === textArea) textArea.setSelectionRange(caret.start, caret.end);
}

async function copyText(t, note) {
  try {
    await navigator.clipboard.writeText(t);
    $("#copy-msg").textContent = note;
  } catch (_) {
    $("#copy-msg").textContent = "コピーできませんでした（http の LAN アクセスではブラウザがクリップボードを許可しません）";
  }
  setTimeout(() => ($("#copy-msg").textContent = ""), 2500);
}

function addUtterance(ev) {
  const li = el("li", {},
    el("span", { class: "meta" }, `#${ev.utt_id} ${(ev.audio_ms / 1000).toFixed(1)}秒 / ${ev.decode_ms}ms`),
    el("span", {}, ev.text || "（認識結果なし）"));
  if (ev.raw_text !== ev.text) li.title = "置換前：" + ev.raw_text;
  $("#utt-list").prepend(li);
}

function onServerMessage(msg) {
  switch (msg.type) {
    case "ready": banner(""); setState("waiting"); break;
    case "speech_start": if (rec.running) setState("speaking"); break;
    case "speech_end": if (rec.running) setState("recognizing"); break;
    case "final":
      // 停止後に届いた結果（停止時に残っていた音声の分）は、状態表示を変えずに挿入だけする
      if (rec.running) setState(rec.mode === "ptt" && rec.pressed ? "speaking" : "waiting");
      insertText(msg.text);
      addUtterance(msg);
      if ($("#auto-copy").checked && msg.text) copyText(msg.text, "コピーしました");
      break;
    case "model_changed": banner(""); break;
    case "model_not_loaded": banner("モデルがロードされていません。モデルタブでロードしてください。"); break;
    case "error": banner(`エラー：${msg.message}`); break;
  }
}

async function startRec() {
  if (rec.running) return;
  rec.mode = $("#mode").value;
  const ba = (config && config.browser_audio) || {};
  try {
    rec.stream = await navigator.mediaDevices.getUserMedia({
      audio: {
        channelCount: 1,
        echoCancellation: !!ba.echo_cancellation,
        noiseSuppression: ba.noise_suppression !== false,
        autoGainControl: ba.auto_gain_control !== false,
      },
    });
  } catch (err) {
    banner("マイクを使えません：" + err.message + "（LAN から http で開いた場合、ブラウザがマイクを許可しないことがあります）");
    return;
  }
  rec.ctx = new AudioContext();
  await rec.ctx.audioWorklet.addModule("/worklet.js");
  const src = rec.ctx.createMediaStreamSource(rec.stream);
  rec.node = new AudioWorkletNode(rec.ctx, "koe-capture");
  src.connect(rec.node);

  const proto = location.protocol === "https:" ? "wss:" : "ws:";
  rec.ws = new WebSocket(`${proto}//${location.host}${API}/stream`);
  rec.ws.binaryType = "arraybuffer";
  rec.ws.onopen = () => rec.ws.send(JSON.stringify({ type: "start", sample_rate: 16000, format: "s16le", mode: rec.mode }));
  rec.ws.onmessage = (e) => { try { onServerMessage(JSON.parse(e.data)); } catch (_) { /* 無視 */ } };
  rec.ws.onclose = () => { if (rec.running) { banner("サーバとの接続が切れました"); cleanupRec(); } };

  rec.node.port.onmessage = (e) => {
    const { pcm, rms } = e.data;
    $("#meter-bar").style.width = Math.min(100, Math.sqrt(rms) * 220) + "%";
    const sending = rec.mode === "vad" || rec.pressed;
    if (sending && rec.ws && rec.ws.readyState === WebSocket.OPEN) rec.ws.send(pcm);
  };

  rec.running = true;
  $("#rec-toggle").textContent = "停止";
  $("#rec-toggle").classList.add("recording");
  setState("waiting");
  updatePttButton();
}

function cleanupRec() {
  rec.running = false;
  rec.pressed = false;
  if (rec.node) rec.node.port.onmessage = null;
  if (rec.stream) rec.stream.getTracks().forEach((t) => t.stop());
  if (rec.ctx) rec.ctx.close();
  rec.stream = rec.ctx = rec.node = null;
  $("#rec-toggle").textContent = "開始";
  $("#rec-toggle").classList.remove("recording");
  $("#ptt").classList.remove("pressed");
  $("#meter-bar").style.width = "0";
  setState("idle");
  updatePttButton();
}

async function stopRec() {
  if (!rec.running) return;
  const ws = rec.ws;
  rec.ws = null;
  cleanupRec();
  // 残っている音声を認識してからサーバが閉じる
  if (ws && ws.readyState === WebSocket.OPEN) {
    ws.onclose = null;
    ws.send(JSON.stringify({ type: "stop" }));
  }
}

$("#rec-toggle").addEventListener("click", () => (rec.running ? stopRec() : startRec()));

function pttDown() {
  if (!rec.running || rec.mode !== "ptt" || rec.pressed) return;
  rec.pressed = true;
  $("#ptt").classList.add("pressed");
  setState("speaking");
}
function pttUp() {
  if (!rec.pressed) return;
  rec.pressed = false;
  $("#ptt").classList.remove("pressed");
  setState("recognizing");
  if (rec.ws && rec.ws.readyState === WebSocket.OPEN) rec.ws.send(JSON.stringify({ type: "flush" }));
  // 音声がなければ final は来ないので、少ししたら待機に戻す
  setTimeout(() => { if (!rec.pressed && $("#rec-state").textContent === "認識中") setState("waiting"); }, 3000);
}
$("#ptt").addEventListener("pointerdown", (e) => { e.preventDefault(); pttDown(); });
$("#ptt").addEventListener("pointerup", pttUp);
$("#ptt").addEventListener("pointerleave", pttUp);
// スペースキー：入力欄にフォーカスがないときだけ使う
const typing = () => ["TEXTAREA", "INPUT", "SELECT"].includes(document.activeElement?.tagName);
document.addEventListener("keydown", (e) => {
  if (e.code === "Space" && currentTab === "input" && !typing() && rec.mode === "ptt" && rec.running) {
    e.preventDefault();
    if (!e.repeat) pttDown();
  }
});
document.addEventListener("keyup", (e) => {
  if (e.code === "Space" && rec.pressed) { e.preventDefault(); pttUp(); }
});

$("#copy-all").addEventListener("click", () => copyText(textArea.value, "全文をコピーしました"));
$("#clear-text").addEventListener("click", () => { textArea.value = ""; caret = { start: 0, end: 0 }; });

// ------------------------------------------------------------------
// モデル
// ------------------------------------------------------------------

const STATE_LABEL = {
  not_downloaded: "未取得", downloading: "取得中", downloaded: "取得済み", loading: "ロード中", loaded: "ロード済み",
};
let modelsCache = [];

async function loadModels() {
  try {
    const d = await api("GET", "/admin/models");
    modelsCache = d.models;
    renderModels(d.loaded);
    banner(d.loaded ? "" : "モデルがロードされていません。モデルタブでロードしてください。");
  } catch (err) { if (err.status !== 401) banner(err.message); }
}

function renderModels(loaded) {
  const rows = modelsCache.map((m) => {
    let stateCell = el("span", { class: "badge " + m.state }, STATE_LABEL[m.state] || m.state);
    const cell = el("td", {}, stateCell);
    if (m.state === "downloading" && m.total) {
      const pct = (m.received / m.total) * 100;
      cell.append(" ", el("span", { class: "progress" }, el("div", { style: `width:${pct.toFixed(1)}%` })),
        ` ${pct.toFixed(1)}% (${fmtBytes(m.received)} / ${fmtBytes(m.total)})`);
    }
    if (m.error) cell.append(el("div", { class: "err" }, m.error));
    const actions = el("td", {});
    if (m.state === "downloading") {
      actions.append(el("button", { onclick: () => act("POST", `/admin/models/${m.id}/download/cancel`) }, "中断"));
    } else if (m.state !== "loaded" && m.state !== "loading") {
      actions.append(el("button", { class: "primary", onclick: () => act("POST", `/admin/models/${m.id}/load`) },
        m.state === "not_downloaded" ? "取得してロード" : "ロード"));
    }
    return el("tr", {}, el("td", {}, m.name), el("td", {}, el("code", {}, m.id)), cell,
      el("td", {}, fmtBytes(m.size_bytes)), actions);
  });
  $("#model-rows").replaceChildren(...rows);
  const lm = modelsCache.find((m) => m.id === loaded);
  $("#unload").disabled = !lm;
  $("#loaded-detail").replaceChildren(lm
    ? el("dl", { class: "kv" },
        el("dt", {}, "名前"), el("dd", {}, lm.name),
        el("dt", {}, "ID"), el("dd", {}, lm.id),
        el("dt", {}, "エンジン"), el("dd", {}, lm.engine),
        el("dt", {}, "取得元"), el("dd", {}, `${lm.repo}（${lm.revision}）`),
        el("dt", {}, "ファイル"), el("dd", {}, lm.files.join(", ")),
        el("dt", {}, "サイズ"), el("dd", {}, fmtBytes(lm.size_bytes)))
    : "なし");
}

async function act(method, path) {
  try { await api(method, path); } catch (err) { banner(err.message); }
  loadModels();
}
$("#unload").addEventListener("click", () => act("POST", "/admin/models/unload"));

// 管理イベント（SSE）：ダウンロードの進捗、モデルの状態、ログ
let es = null;
function connectEvents() {
  if (es) es.close();
  es = new EventSource(API + "/admin/events");
  es.onmessage = (e) => {
    const ev = JSON.parse(e.data);
    if (ev.type === "models") loadModels();
    else if (ev.type === "download_progress") {
      const m = modelsCache.find((x) => x.id === ev.model);
      if (m) { m.state = "downloading"; m.received = ev.received; m.total = ev.total; renderModels(null); }
    } else if (ev.type === "model_error") banner(`モデル ${ev.model}：${ev.message}`);
    else if (ev.type === "logs") { $("#log").textContent = ev.lines.join("\n"); scrollLog(); }
    else if (ev.type === "log") {
      const log = $("#log");
      log.textContent += (log.textContent ? "\n" : "") + ev.line;
      const lines = log.textContent.split("\n");
      if (lines.length > 300) log.textContent = lines.slice(-300).join("\n");
      scrollLog();
    }
  };
}
const scrollLog = () => { const l = $("#log"); l.scrollTop = l.scrollHeight; };

// ------------------------------------------------------------------
// トークン
// ------------------------------------------------------------------

async function loadTokens() {
  const d = await api("GET", "/admin/tokens");
  const rows = d.tokens.map((t) => el("tr", {},
    el("td", {}, t.name), el("td", {}, fmtTime(t.created_at)), el("td", {}, fmtTime(t.last_used_at)),
    el("td", {}, el("button", {
      class: "danger",
      onclick: async () => {
        if (!confirm(`トークン「${t.name}」を無効化します。よろしいですか？`)) return;
        await api("DELETE", `/admin/tokens/${t.id}`);
        loadTokens();
      },
    }, "無効化"))));
  $("#token-rows").replaceChildren(...(rows.length ? rows : [el("tr", {}, el("td", { colspan: 4, class: "muted" }, "まだありません"))]));
}

$("#token-form").addEventListener("submit", async (e) => {
  e.preventDefault();
  const name = $("#token-name").value.trim();
  if (!name) return;
  try {
    const d = await api("POST", "/admin/tokens", { name });
    $("#token-value").textContent = d.token;
    $("#token-new").classList.remove("hidden");
    $("#token-name").value = "";
    loadTokens();
  } catch (err) { banner(err.message); }
});
$("#token-copy").addEventListener("click", () => copyText($("#token-value").textContent, "コピーしました"));

// ------------------------------------------------------------------
// 設定
// ------------------------------------------------------------------

const getKey = (obj, key) => key.split(".").reduce((o, k) => o[k], obj);
function setKey(obj, key, v) {
  const ks = key.split(".");
  const last = ks.pop();
  ks.reduce((o, k) => o[k], obj)[last] = v;
}

async function loadConfig() {
  config = await api("GET", "/admin/config");
  for (const input of $$("#config-form [data-key]")) {
    const v = getKey(config, input.dataset.key);
    if (input.type === "checkbox") input.checked = !!v;
    else input.value = v;
  }
  $("#rule-rows").replaceChildren(...config.postprocess.replacements.map(ruleRow));
  $("#pw-current-label").classList.toggle("hidden", !(session && session.password_set));
}

function ruleRow(r = { from: "", to: "", regex: false }) {
  const tr = el("tr", {},
    el("td", {}, el("input", { type: "text", class: "r-from", value: r.from })),
    el("td", {}, el("input", { type: "text", class: "r-to", value: r.to })),
    el("td", {}, el("input", { type: "checkbox", class: "r-regex" })),
    el("td", {}, el("button", { type: "button", class: "danger", onclick: () => tr.remove() }, "削除")));
  tr.querySelector(".r-regex").checked = !!r.regex;
  return tr;
}
$("#rule-add").addEventListener("click", () => $("#rule-rows").append(ruleRow()));

$("#config-form").addEventListener("submit", async (e) => {
  e.preventDefault();
  const next = structuredClone(config);
  for (const input of $$("#config-form [data-key]")) {
    let v;
    if (input.type === "checkbox") v = input.checked;
    else if (input.type === "number") v = Number(input.value);
    else v = input.value.trim();
    setKey(next, input.dataset.key, v);
  }
  next.postprocess.replacements = $$("#rule-rows tr")
    .map((tr) => ({ from: tr.querySelector(".r-from").value, to: tr.querySelector(".r-to").value, regex: tr.querySelector(".r-regex").checked }))
    .filter((r) => r.from !== "");
  const msg = $("#config-msg");
  try {
    const d = await api("PUT", "/admin/config", next);
    config = next;
    msg.textContent = d.restart_required ? "保存しました。待ち受けアドレスとポートは再起動後に有効になります。" : "保存しました。";
  } catch (err) {
    msg.textContent = err.message;
  }
});

$("#password-form").addEventListener("submit", async (e) => {
  e.preventDefault();
  const msg = $("#pw-msg");
  if ($("#pw-new").value !== $("#pw-new2").value) { msg.textContent = "確認用のパスワードが一致しません"; return; }
  try {
    await api("PUT", "/admin/password", { current: $("#pw-current").value || null, new: $("#pw-new").value });
    for (const id of ["#pw-current", "#pw-new", "#pw-new2"]) $(id).value = "";
    msg.textContent = "設定しました。";
    await checkSession();
    loadConfig();
  } catch (err) { msg.textContent = err.message; }
});

// ------------------------------------------------------------------
// 状態
// ------------------------------------------------------------------

async function loadStatus() {
  const s = await api("GET", "/status");
  const up = s.uptime_sec;
  const kv = [
    ["バージョン", s.version],
    ["ロード中のモデル", s.model || "なし"],
    ["キューの長さ", s.queue_len],
    ["起動してから", `${Math.floor(up / 3600)}時間${Math.floor((up % 3600) / 60)}分`],
    ["直近の平均処理時間", s.recent.count ? `${s.recent.avg_decode_ms.toFixed(0)} ms（${s.recent.count}件）` : "—"],
    ["直近の平均 RTF", s.recent.count ? s.recent.avg_rtf.toFixed(4) : "—"],
  ];
  $("#status-kv").replaceChildren(...kv.flatMap(([k, v]) => [el("dt", {}, k), el("dd", {}, v)]));
  $("#recent-rows").replaceChildren(...s.recent.items.map((r) => el("tr", {},
    el("td", {}, "#" + r.utt_id), el("td", {}, r.model), el("td", {}, `${(r.audio_ms / 1000).toFixed(1)}秒`),
    el("td", {}, `${r.decode_ms} ms`), el("td", {}, r.rtf.toFixed(4)))));
}
setInterval(() => { if (currentTab === "status" && !$("#app").classList.contains("hidden")) loadStatus().catch(() => {}); }, 3000);

// ------------------------------------------------------------------
// 起動
// ------------------------------------------------------------------

async function start() {
  connectEvents();
  await Promise.all([loadModels(), loadConfig().catch(() => {})]);
  selectTab(currentTab);
}

checkSession().then((ok) => ok && start()).catch((err) => banner("サーバに接続できません：" + err.message));
