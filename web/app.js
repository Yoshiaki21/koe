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
  if (name === "compare") loadModels();
  if (name === "file") loadModels();
}
for (const b of $$("#tabs button")) b.addEventListener("click", () => selectTab(b.dataset.tab));

// ------------------------------------------------------------------
// 音声入力
// ------------------------------------------------------------------

// 録音は音声入力タブと比較タブで共通。同時に録音できるのは1つだけ
const UIS = {
  input: { tab: "input", toggle: "#rec-toggle", ptt: "#ptt", meter: "#meter-bar", state: "#rec-state", mode: "#mode", compare: false },
  compare: { tab: "compare", toggle: "#cmp-toggle", ptt: "#cmp-ptt", meter: "#cmp-meter-bar", state: "#cmp-state", mode: "#cmp-mode", compare: true },
};
const rec = {
  ws: null,
  ctx: null,
  stream: null,
  node: null,
  running: false,
  pressed: false,
  mode: "vad",
  ui: UIS.input,
};
let config = null;
const textArea = $("#text");
// テキストエリアのカーソル位置（フォーカスが外れても覚えておく）
let caret = { start: 0, end: 0 };
const saveCaret = () => { caret = { start: textArea.selectionStart, end: textArea.selectionEnd }; };
for (const ev of ["keyup", "click", "select", "input", "blur"]) textArea.addEventListener(ev, saveCaret);

$("#auto-copy").checked = localStorage.getItem("koe.autoCopy") === "1";
// 入力元（音声入力タブだけ）：ブラウザのマイク、またはサーバ側の録音（/capture）
$("#source").value = localStorage.getItem("koe.source") || "browser";
$("#source").addEventListener("change", async (e) => {
  localStorage.setItem("koe.source", e.target.value);
  if (rec.running && rec.ui === UIS.input) { await stopRec(); await startRec(UIS.input); }
});
$("#auto-copy").addEventListener("change", (e) => localStorage.setItem("koe.autoCopy", e.target.checked ? "1" : "0"));
for (const ui of Object.values(UIS)) {
  const key = "koe.mode." + ui.tab;
  $(ui.mode).value = localStorage.getItem(key) || "vad";
  $(ui.mode).addEventListener("change", async (e) => {
    localStorage.setItem(key, e.target.value);
    if (rec.running && rec.ui === ui) { await stopRec(); await startRec(ui); }
    updatePttButtons();
  });
  $(ui.toggle).addEventListener("click", async () => {
    if (rec.running && rec.ui === ui) return stopRec();
    if (rec.running) await stopRec();
    startRec(ui);
  });
  $(ui.ptt).addEventListener("pointerdown", (e) => { e.preventDefault(); pttDown(); });
  $(ui.ptt).addEventListener("pointerup", pttUp);
  $(ui.ptt).addEventListener("pointerleave", pttUp);
}

function setState(kind) {
  const labels = { idle: "停止中", waiting: "待機", speaking: "発話中", recognizing: "認識中" };
  const s = $(rec.ui.state);
  s.textContent = labels[kind];
  s.className = "state " + kind;
}

function updatePttButtons() {
  for (const ui of Object.values(UIS)) {
    $(ui.ptt).disabled = !(rec.running && rec.ui === ui && rec.mode === "ptt");
  }
}

// 発話ごとに行を分ける（カーソルが行の途中なら、前に改行を入れる）。API の結果には改行を入れない
function insertText(t) {
  if (!t) return;
  const v = textArea.value;
  const start = Math.min(caret.start, v.length);
  const end = Math.min(caret.end, v.length);
  if (start > 0 && v[start - 1] !== "\n") t = "\n" + t;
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

function onServerMessage(msg, ui) {
  // 停止後に届いた結果（停止時に残っていた音声の分）は、状態表示を変えずに反映だけする
  const live = rec.running && rec.ui === ui;
  switch (msg.type) {
    case "ready": banner(""); if (live) setState("waiting"); break;
    case "speech_start": if (live) setState("speaking"); break;
    case "speech_end": if (live) setState("recognizing"); break;
    case "final":
      if (live) setState(rec.mode === "ptt" && rec.pressed ? "speaking" : "waiting");
      insertText(msg.text);
      addUtterance(msg);
      if ($("#auto-copy").checked && msg.text) copyText(msg.text, "コピーしました");
      break;
    case "compare":
      if (live) setState(rec.mode === "ptt" && rec.pressed ? "speaking" : "waiting");
      addCompareResult(msg);
      break;
    case "level":
      if (live) $(ui.meter).style.width = Math.min(100, Math.sqrt(msg.rms) * 220) + "%";
      break;
    case "capture_stopped": banner("管理者がサーバでの録音を止めました"); break;
    case "model_changed": banner(""); if (ui.compare) loadModels(); break;
    case "model_not_loaded": banner("モデルがロードされていません。モデルタブでロードしてください。"); break;
    case "error": banner(`エラー：${msg.message}`); break;
  }
}

async function startRec(ui) {
  if (rec.running) return;
  rec.ui = ui;
  rec.mode = $(ui.mode).value;
  // フェーズ2：サーバ側の録音は /capture を使う（マイクを取得しない）
  rec.source = ui.compare ? "browser" : $("#source").value;
  if (rec.source !== "browser") return startServerCapture(ui);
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
  // WebUI を /admin/ などに置いたときも読めるよう、相対パスにする
  await rec.ctx.audioWorklet.addModule("worklet.js");
  const src = rec.ctx.createMediaStreamSource(rec.stream);
  rec.node = new AudioWorkletNode(rec.ctx, "koe-capture");
  src.connect(rec.node);

  const proto = location.protocol === "https:" ? "wss:" : "ws:";
  const ws = new WebSocket(`${proto}//${location.host}${API}/stream`);
  rec.ws = ws;
  ws.binaryType = "arraybuffer";
  ws.onopen = () => ws.send(JSON.stringify({ type: "start", sample_rate: 16000, format: "s16le", mode: rec.mode, compare: ui.compare }));
  ws.onmessage = (e) => { try { onServerMessage(JSON.parse(e.data), ui); } catch (err) { console.error(err); } };
  ws.onclose = () => { if (rec.running && rec.ws === ws) { banner("サーバとの接続が切れました"); cleanupRec(); } };

  rec.node.port.onmessage = (e) => {
    const { pcm, rms } = e.data;
    $(ui.meter).style.width = Math.min(100, Math.sqrt(rms) * 220) + "%";
    const sending = rec.mode === "vad" || rec.pressed;
    if (sending && rec.ws && rec.ws.readyState === WebSocket.OPEN) rec.ws.send(pcm);
  };

  rec.running = true;
  $(ui.toggle).textContent = "停止";
  $(ui.toggle).classList.add("recording");
  setState("waiting");
  updatePttButtons();
}

function startServerCapture(ui) {
  const proto = location.protocol === "https:" ? "wss:" : "ws:";
  const ws = new WebSocket(`${proto}//${location.host}${API}/capture`);
  rec.ws = ws;
  ws.onopen = () => ws.send(JSON.stringify({ type: "start", source: rec.source, mode: rec.mode, levels: true }));
  ws.onmessage = (e) => { try { onServerMessage(JSON.parse(e.data), ui); } catch (err) { console.error(err); } };
  // 録音できなかった（使用中など）ときはサーバが接続を閉じる。理由は error イベントで表示済み
  ws.onclose = () => { if (rec.running && rec.ws === ws) cleanupRec(); };
  rec.running = true;
  $(ui.toggle).textContent = "停止";
  $(ui.toggle).classList.add("recording");
  setState("waiting");
  updatePttButtons();
}

function cleanupRec() {
  const ui = rec.ui;
  rec.running = false;
  rec.pressed = false;
  if (rec.node) rec.node.port.onmessage = null;
  if (rec.stream) rec.stream.getTracks().forEach((t) => t.stop());
  if (rec.ctx) rec.ctx.close();
  rec.stream = rec.ctx = rec.node = null;
  $(ui.toggle).textContent = "開始";
  $(ui.toggle).classList.remove("recording");
  $(ui.ptt).classList.remove("pressed");
  $(ui.meter).style.width = "0";
  setState("idle");
  updatePttButtons();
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

function pttDown() {
  if (!rec.running || rec.mode !== "ptt" || rec.pressed) return;
  rec.pressed = true;
  $(rec.ui.ptt).classList.add("pressed");
  setState("speaking");
  // サーバ側の録音は音声が流れ続けるので、押し始めを伝える
  if (rec.source !== "browser" && rec.ws && rec.ws.readyState === WebSocket.OPEN) rec.ws.send(JSON.stringify({ type: "begin" }));
}
function pttUp() {
  if (!rec.pressed) return;
  rec.pressed = false;
  $(rec.ui.ptt).classList.remove("pressed");
  setState("recognizing");
  if (rec.ws && rec.ws.readyState === WebSocket.OPEN) rec.ws.send(JSON.stringify({ type: "flush" }));
  // 音声がなければ結果は来ないので、少ししたら待機に戻す
  const ui = rec.ui;
  setTimeout(() => { if (rec.running && rec.ui === ui && !rec.pressed && $(ui.state).textContent === "認識中") setState("waiting"); }, 3000);
}
// スペースキー：録音中のタブを開いていて、入力欄にフォーカスがないときだけ使う
const typing = () => ["TEXTAREA", "INPUT", "SELECT"].includes(document.activeElement?.tagName);
document.addEventListener("keydown", (e) => {
  if (e.code === "Space" && rec.running && currentTab === rec.ui.tab && !typing() && rec.mode === "ptt") {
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
// 比較
// ------------------------------------------------------------------

// CER（サーバの koe-core/src/cer.rs と同じ正規化）
const normStrict = (s) => Array.from(s.replace(/\s/gu, ""));
const normFlex = (s) => Array.from(s.normalize("NFKC").replace(/[\p{P}\p{S}\s]/gu, ""));
function editDistance(a, b) {
  let prev = Array.from({ length: b.length + 1 }, (_, i) => i);
  for (let i = 0; i < a.length; i++) {
    const cur = [i + 1];
    for (let j = 0; j < b.length; j++) {
      cur[j + 1] = Math.min(prev[j] + (a[i] === b[j] ? 0 : 1), prev[j + 1] + 1, cur[j] + 1);
    }
    prev = cur;
  }
  return prev[b.length];
}
function cer(ref, hyp, norm) {
  const r = norm(ref);
  if (!r.length) return null;
  return (editDistance(r, norm(hyp)) / r.length) * 100;
}
const fmtCer = (v) => (v === null ? "—" : v.toFixed(1) + "%");

function renderCompareTable(card) {
  const ev = card._ev;
  const ref = card.querySelector(".cmp-ref").value.trim();
  const rows = ev.results.map((r) => el("tr", {},
    el("td", {}, el("code", {}, r.model)),
    el("td", { class: "cmp-text", title: r.raw_text && r.raw_text !== r.text ? "置換前：" + r.raw_text : null },
      r.error ? el("span", { class: "err" }, r.error) : r.text || "（なし）"),
    el("td", {}, r.error ? "—" : `${r.decode_ms} ms`),
    el("td", {}, r.error ? "—" : (r.decode_ms / Math.max(1, ev.audio_ms)).toFixed(4)),
    el("td", {}, r.error || !ref ? "—" : fmtCer(cer(ref, r.text, normStrict))),
    el("td", {}, r.error || !ref ? "—" : fmtCer(cer(ref, r.text, normFlex)))));
  card.querySelector("tbody").replaceChildren(...rows);
}

function addCompareResult(ev) {
  const ref = $("#cmp-reference").value.trim();
  const msg = el("span", { class: "muted" });
  const card = el("div", { class: "card" },
    el("h3", {}, `#${ev.utt_id}（${(ev.audio_ms / 1000).toFixed(1)}秒）`),
    el("table", { class: "list" },
      el("thead", {}, el("tr", {}, ...["モデル", "結果", "処理", "RTF", "CER strict", "CER flex"].map((h) => el("th", {}, h)))),
      el("tbody", {})),
    el("div", { class: "row" },
      el("input", { class: "cmp-ref", placeholder: "正解テキスト（CER の計算と保存に使う）", value: ref }),
      el("button", {
        onclick: async () => {
          const reference = card.querySelector(".cmp-ref").value.trim();
          if (!reference) { msg.textContent = "正解テキストを入力してください"; return; }
          try {
            const d = await api("POST", `/admin/compare/${ev.utt_id}/save`, { reference });
            msg.textContent = `testdata/${d.name}.wav に保存しました`;
          } catch (err) { msg.textContent = err.message; }
        },
      }, "testdata に保存"),
      msg));
  card._ev = ev;
  card.querySelector(".cmp-ref").addEventListener("input", () => renderCompareTable(card));
  renderCompareTable(card);
  $("#cmp-results").prepend(card);
}

function renderCompareModels() {
  const loaded = modelsCache.filter((m) => m.state === "loaded");
  loaded.sort((a, b) => (b.primary ? 1 : 0) - (a.primary ? 1 : 0));
  $("#cmp-models").replaceChildren(loaded.length
    ? `比較するモデル（${loaded.length}）：` + loaded.map((m) => m.name + (m.primary ? "［メイン］" : "")).join("、")
    : "ロード済みのモデルがありません");
}

// ------------------------------------------------------------------
// ファイルの文字起こし
// ------------------------------------------------------------------

const fileJob = { file: null, xhr: null, segments: [], running: false };

function fmtClock(ms, sep = ".") {
  const t = Math.floor(ms / 1000);
  const h = Math.floor(t / 3600), m = Math.floor((t % 3600) / 60), s = t % 60;
  const pad = (n, w = 2) => String(n).padStart(w, "0");
  return `${h ? h + ":" : ""}${pad(m)}:${pad(s)}${sep === "," ? "," + pad(ms % 1000, 3) : ""}`;
}
const srtTime = (ms) => {
  const pad = (n, w = 2) => String(n).padStart(w, "0");
  return `${pad(Math.floor(ms / 3600000))}:${pad(Math.floor(ms / 60000) % 60)}:${pad(Math.floor(ms / 1000) % 60)},${pad(ms % 1000, 3)}`;
};

function renderFileModels() {
  const sel = $("#file-model");
  const prev = sel.value;
  const loaded = modelsCache.filter((m) => m.state === "loaded").sort((a, b) => (b.primary ? 1 : 0) - (a.primary ? 1 : 0));
  sel.replaceChildren(...loaded.map((m) => el("option", { value: m.id }, m.name + (m.primary ? "（メイン）" : ""))));
  if (loaded.some((m) => m.id === prev)) sel.value = prev;
  updateFileButtons();
}

function updateFileButtons() {
  $("#file-start").disabled = !fileJob.file || fileJob.running || !$("#file-model").value;
  $("#file-cancel").classList.toggle("hidden", !fileJob.running);
  const has = fileJob.segments.length > 0;
  for (const id of ["#file-copy", "#file-save-txt", "#file-save-srt"]) $(id).disabled = !has;
}

function setFile(f) {
  if (!f || fileJob.running) return;
  fileJob.file = f;
  $("#file-name").textContent = `${f.name}（${fmtBytes(f.size)}）`;
  updateFileButtons();
}
$("#file-input").addEventListener("change", (e) => setFile(e.target.files[0]));
const drop = $("#file-drop");
drop.addEventListener("dragover", (e) => { e.preventDefault(); drop.classList.add("over"); });
drop.addEventListener("dragleave", () => drop.classList.remove("over"));
drop.addEventListener("drop", (e) => { e.preventDefault(); drop.classList.remove("over"); setFile(e.dataTransfer.files[0]); });
$("#file-show-time").addEventListener("change", (e) => $("#file-rows").classList.toggle("no-time", !e.target.checked));

function fileProgress(text, ratio) {
  $("#file-progress-box").classList.remove("hidden");
  $("#file-progress").textContent = text;
  $("#file-progress-bar").style.width = ratio == null ? "0" : Math.min(100, ratio * 100).toFixed(1) + "%";
}

function addSegment(ev) {
  fileJob.segments.push(ev);
  const li = el("li", {},
    el("span", { class: "ts" }, `${fmtClock(ev.start_ms)} – ${fmtClock(ev.end_ms)}`),
    el("span", {}, ev.text));
  if (ev.raw_text !== ev.text) li.title = "置換前：" + ev.raw_text;
  $("#file-rows").append(li);
}

function startFileJob() {
  const f = fileJob.file;
  const model = $("#file-model").value;
  if (!f || !model) return;
  fileJob.segments = [];
  $("#file-rows").replaceChildren();
  $("#file-msg").textContent = "";
  fileJob.running = true;
  updateFileButtons();
  let duration = null, seen = 0, lastPos = 0;
  const xhr = new XMLHttpRequest();
  fileJob.xhr = xhr;
  xhr.open("POST", `${API}/transcribe/file?name=${encodeURIComponent(f.name)}&model=${encodeURIComponent(model)}`);
  xhr.upload.onprogress = (e) => {
    if (e.lengthComputable) fileProgress(`送信中 ${fmtBytes(e.loaded)} / ${fmtBytes(e.total)}`, e.loaded / e.total);
  };
  xhr.upload.onload = () => fileProgress("読み込んでいます…", 0);
  // 結果は1行に1つの JSON で、届いたところから表示する
  const consume = () => {
    if (xhr.status !== 200) return;
    const text = xhr.responseText;
    let nl;
    while ((nl = text.indexOf("\n", seen)) >= 0) {
      const lineText = text.slice(seen, nl);
      seen = nl + 1;
      if (!lineText.trim()) continue;
      let ev;
      try { ev = JSON.parse(lineText); } catch (_) { continue; }
      if (ev.type === "start") duration = ev.duration_ms;
      else if (ev.type === "progress") lastPos = ev.position_ms;
      else if (ev.type === "segment") { lastPos = Math.max(lastPos, ev.end_ms); addSegment(ev); }
      else if (ev.type === "done") {
        const skipped = ev.skipped ? `、認識できなかった発話 ${ev.skipped}` : "";
        fileProgress(`完了：${fmtClock(ev.duration_ms)} の音声を ${(ev.elapsed_ms / 1000).toFixed(1)} 秒で処理（${ev.segments} 発話${skipped}）`, 1);
        continue;
      } else if (ev.type === "error") { fileProgress(`エラー：${ev.message}`, null); continue; }
      if (ev.type !== "start") {
        fileProgress(`認識中 ${fmtClock(lastPos)}${duration ? " / " + fmtClock(duration) : ""}`, duration ? lastPos / duration : null);
      }
      updateFileButtons();
    }
  };
  xhr.onprogress = consume;
  xhr.onload = () => {
    if (xhr.status !== 200) {
      let msg = xhr.statusText;
      try { msg = JSON.parse(xhr.responseText).error.message; } catch (_) { /* そのまま */ }
      fileProgress(`エラー：${msg}`, null);
    } else consume();
    finishFileJob();
  };
  xhr.onerror = () => { fileProgress("サーバとの接続が切れました", null); finishFileJob(); };
  xhr.onabort = () => { fileProgress(`中止しました（${fileJob.segments.length} 発話まで）`, null); finishFileJob(); };
  fileProgress("送信中…", 0);
  xhr.send(f);
}

function finishFileJob() {
  fileJob.running = false;
  fileJob.xhr = null;
  updateFileButtons();
}

$("#file-start").addEventListener("click", startFileJob);
$("#file-cancel").addEventListener("click", () => fileJob.xhr && fileJob.xhr.abort());

const fileText = () => fileJob.segments.map((s) => s.text).join("\n");
function downloadText(name, text) {
  const a = el("a", { href: URL.createObjectURL(new Blob([text], { type: "text/plain;charset=utf-8" })), download: name });
  document.body.append(a);
  a.click();
  setTimeout(() => { URL.revokeObjectURL(a.href); a.remove(); }, 1000);
}
const baseName = () => (fileJob.file ? fileJob.file.name.replace(/\.[^.]+$/, "") : "koe");
$("#file-copy").addEventListener("click", async () => {
  try { await navigator.clipboard.writeText(fileText()); $("#file-msg").textContent = "コピーしました"; }
  catch (_) { $("#file-msg").textContent = "コピーできませんでした（http の LAN アクセスではブラウザがクリップボードを許可しません）"; }
  setTimeout(() => ($("#file-msg").textContent = ""), 2500);
});
$("#file-save-txt").addEventListener("click", () => downloadText(baseName() + ".txt", fileText() + "\n"));
$("#file-save-srt").addEventListener("click", () => downloadText(baseName() + ".srt",
  fileJob.segments.map((s, i) => `${i + 1}\n${srtTime(s.start_ms)} --> ${srtTime(s.end_ms)}\n${s.text}\n`).join("\n")));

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
    renderModels();
    banner(d.primary ? "" : "モデルがロードされていません。モデルタブでロードしてください。");
  } catch (err) { if (err.status !== 401) banner(err.message); }
}

function renderModels() {
  const rows = modelsCache.map((m) => {
    const cell = el("td", {}, el("span", { class: "badge " + m.state }, STATE_LABEL[m.state] || m.state));
    if (m.primary) cell.append(" ", el("span", { class: "badge primary" }, "メイン"));
    if (m.state === "downloading" && m.total) {
      const pct = (m.received / m.total) * 100;
      cell.append(" ", el("span", { class: "progress" }, el("div", { style: `width:${pct.toFixed(1)}%` })),
        ` ${pct.toFixed(1)}% (${fmtBytes(m.received)} / ${fmtBytes(m.total)})`);
    }
    if (m.error) cell.append(el("div", { class: "err" }, m.error));
    const actions = el("td", { class: "actions" });
    const btn = (label, path, body, cls) =>
      el("button", { class: cls || "", onclick: () => act("POST", path, body) }, label);
    if (m.state === "downloading") {
      actions.append(btn("中断", `/admin/models/${m.id}/download/cancel`));
    } else if (m.state === "loaded") {
      if (!m.primary) actions.append(btn("メインにする", `/admin/models/${m.id}/load`, { as: "primary" }, "primary"));
      actions.append(btn("アンロード", `/admin/models/${m.id}/unload`));
    } else if (m.state !== "loading") {
      const fetchNote = m.state === "not_downloaded" ? "取得して" : "";
      actions.append(
        btn(`${fetchNote}メインとしてロード`, `/admin/models/${m.id}/load`, { as: "primary" }, "primary"),
        btn(`${fetchNote}追加でロード`, `/admin/models/${m.id}/load`, { as: "additional" }));
    }
    return el("tr", {}, el("td", {}, m.name), el("td", {}, el("code", {}, m.id)), cell,
      el("td", {}, fmtBytes(m.size_bytes)), actions);
  });
  $("#model-rows").replaceChildren(...rows);
  const loaded = modelsCache.filter((m) => m.state === "loaded").sort((a, b) => (b.primary ? 1 : 0) - (a.primary ? 1 : 0));
  $("#unload").disabled = !loaded.length;
  $("#loaded-detail").replaceChildren(...(loaded.length
    ? loaded.map((lm) => el("dl", { class: "kv detail" },
        el("dt", {}, "名前"), el("dd", {}, lm.name + (lm.primary ? "（メイン）" : "")),
        el("dt", {}, "ID"), el("dd", {}, lm.id),
        el("dt", {}, "取得元"), el("dd", {}, `${lm.repo}（${lm.revision}）`),
        el("dt", {}, "ファイル"), el("dd", {}, lm.files.join(", ")),
        el("dt", {}, "サイズ"), el("dd", {}, fmtBytes(lm.size_bytes))))
    : ["なし"]));
  renderCompareModels();
  renderFileModels();
}

async function act(method, path, body) {
  try { await api(method, path, body); } catch (err) { banner(err.message); }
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
      if (m) { m.state = "downloading"; m.received = ev.received; m.total = ev.total; renderModels(); }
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

// サーバで録音するデバイスの選択肢（設定の値が一覧にない場合も残す）
async function loadCaptureDevices() {
  let d;
  try { d = await api("GET", "/admin/capture/devices"); }
  catch (err) { $("#dev-note").textContent = "デバイスの一覧を取得できません：" + err.message; d = { mic: [], loopback: [], backend: "?" }; }
  const fill = (sel, list, current) => {
    const def = list.find((x) => x.default);
    // PipeWire の既定は default_input などの別名なので、名前は出さない
    const defName = def && !def.name.startsWith("default_") ? `（${def.name}）` : "";
    const opts = [el("option", { value: "" }, "既定のデバイス" + defName)];
    for (const x of list) if (!x.default) opts.push(el("option", { value: x.id }, x.name));
    if (current && !list.some((x) => x.id === current)) opts.push(el("option", { value: current }, `見つかりません：${current}`));
    sel.replaceChildren(...opts);
    sel.value = current || "";
  };
  fill($("#dev-mic"), d.mic, config.capture.mic_device);
  fill($("#dev-loopback"), d.loopback, config.capture.loopback_device);
  if (d.backend !== "?") $("#dev-note").textContent = `音声のバックエンド：${d.backend}`;
}

async function loadConfig() {
  config = await api("GET", "/admin/config");
  await loadCaptureDevices();
  for (const input of $$("#config-form [data-key]")) {
    const v = getKey(config, input.dataset.key);
    if (input.type === "checkbox") input.checked = !!v;
    else input.value = v;
  }
  $("#rule-rows").replaceChildren(...config.postprocess.replacements.map(ruleRow));
  $("#pw-current-label").classList.toggle("hidden", !(session && session.password_set));
  // パスワードが環境変数で決まっているときは、変更のフォームを出さない
  const fixed = !!(session && session.password_fixed);
  $("#pw-fixed").classList.toggle("hidden", !fixed);
  $("#password-form").classList.toggle("hidden", fixed);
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
  const c = s.capture;
  $("#capture-info").textContent = c
    ? `${c.source === "mic" ? "マイク" : "再生中の音声"}（${c.device || "開いています"}）を ${fmtTime(c.since)} から録音中`
    : "録音していません";
  $("#capture-stop").classList.toggle("hidden", !c);
  $("#recent-rows").replaceChildren(...s.recent.items.map((r) => el("tr", {},
    el("td", {}, "#" + r.utt_id), el("td", {}, r.model), el("td", {}, `${(r.audio_ms / 1000).toFixed(1)}秒`),
    el("td", {}, `${r.decode_ms} ms`), el("td", {}, r.rtf.toFixed(4)))));
}
$("#capture-stop").addEventListener("click", async () => {
  try { await api("POST", "/admin/capture/stop"); } catch (err) { banner(err.message); }
  setTimeout(() => loadStatus().catch(() => {}), 300);
});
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
