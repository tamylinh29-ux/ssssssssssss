"use strict";

const T = window.__TAURI__;
const invoke = (cmd, args) => T.core.invoke(cmd, args);
const $ = (id) => document.getElementById(id);

const state = {
  vms: [],
  selected: null,
  stats: null,
  host: null,
  editing: null, // null = tạo mới, hoặc đối tượng cấu hình đang sửa
  presetBase: null,
  islandOpen: false,
  logs: {},
};

const STATUS_TEXT = { stopped: "Đã tắt", running: "Đang chạy", paused: "Tạm dừng" };

/* ───────────── Tiện ích ───────────── */
function toast(title, text, kind = "ok", actions = [], ttl = 6000) {
  const el = document.createElement("div");
  el.className = "toast " + kind;
  const h = document.createElement("h4");
  h.textContent = title;
  const p = document.createElement("p");
  p.textContent = text;
  el.append(h, p);
  if (actions.length) {
    const row = document.createElement("div");
    row.className = "btn-row";
    actions.forEach((a) => {
      const b = document.createElement("button");
      b.className = "glass-btn " + (a.primary ? "primary" : "");
      b.textContent = a.label;
      b.onclick = async () => {
        b.disabled = true;
        try {
          await a.run();
        } finally {
          el.remove();
        }
      };
      row.append(b);
    });
    el.append(row);
  }
  $("toasts").append(el);
  if (ttl) setTimeout(() => el.remove(), ttl);
  return el;
}

function errMsg(e) {
  return typeof e === "string" ? e : (e && e.message) || JSON.stringify(e);
}

async function safe(fn, okMsg) {
  try {
    const r = await fn();
    if (okMsg) toast(okMsg, "", "ok", [], 2200);
    return r;
  } catch (e) {
    toast("Có lỗi", errMsg(e), "bad", [], 8000);
    return undefined;
  }
}

function osClass(f) {
  return "os-" + (f || "unknown");
}
function osShort(vm) {
  const m = { windows: "WIN", linux: "LNX", macos: "MAC", android: "AND" };
  return m[vm.os_family] || "OS";
}
function selectedVm() {
  return state.vms.find((v) => v.id === state.selected) || null;
}

/* ───────────── Vật lý lò xo (spring) ───────────── */
const springTokens = new WeakMap();
function spring(el, prop, from, to, opts = {}) {
  const k = opts.k || 240; // độ cứng
  const c = opts.c || 19; // giảm chấn
  const token = {};
  const key = el;
  const map = springTokens.get(key) || {};
  map[prop] = token;
  springTokens.set(key, map);
  let x = from;
  let v = 0;
  let last = performance.now();
  function step(now) {
    if (springTokens.get(key)[prop] !== token) return;
    const dt = Math.min(0.032, (now - last) / 1000);
    last = now;
    const a = -k * (x - to) - c * v;
    v += a * dt;
    x += v * dt;
    el.style[prop] = x + "px";
    if (Math.abs(x - to) < 0.2 && Math.abs(v) < 0.5) {
      el.style[prop] = to + "px";
      return;
    }
    requestAnimationFrame(step);
  }
  requestAnimationFrame(step);
}

/* ───────────── Dynamic Island ───────────── */
function setIsland(open) {
  state.islandOpen = open;
  const el = $("island");
  const w = parseFloat(el.style.width) || el.offsetWidth;
  const h = parseFloat(el.style.height) || el.offsetHeight;
  el.classList.toggle("expanded", open);
  el.classList.toggle("collapsed", !open);
  const tw = open ? Math.min(480, window.innerWidth - 24) : 230;
  const th = open ? 196 : 38;
  spring(el, "width", w, tw, { k: 210, c: 17 });
  spring(el, "height", h, th, { k: 260, c: 20 });
}

function updateIsland() {
  const vm = selectedVm();
  const st = state.stats;
  const status = vm ? vm.status : "stopped";
  $("islandName").textContent = vm ? vm.name : "Chưa chọn máy ảo";
  $("islandTitle").textContent = vm ? vm.name : "Chưa chọn máy ảo";
  $("islandSub").textContent = vm ? `${vm.os_label} · ${vm.arch} · ${vm.cpus} CPU · ${vm.ram_mb} MB` : "—";
  $("islandDot").className = "dot " + status;
  const chip = $("islandStatus");
  chip.textContent = STATUS_TEXT[status];
  chip.className = "chip " + status;

  const hostCpu = st ? st.cpu : 0;
  const hostRam = st && st.ram_total_mb ? (st.ram_used_mb / st.ram_total_mb) * 100 : 0;
  const vs = st && vm ? st.vms.find((x) => x.id === vm.id) : null;
  const vmCpu = vs ? vs.cpu : 0;
  const vmRamMb = vs ? vs.ram_mb : 0;
  const vmRamPct = vm && vm.ram_mb ? Math.min(100, (vmRamMb / vm.ram_mb) * 100) : 0;
  $("islandCpu").textContent = `CPU ${Math.round(vs ? vmCpu : hostCpu)}%`;
  $("mCpu").style.width = hostCpu + "%";
  $("mCpuTxt").textContent = Math.round(hostCpu) + "%";
  $("mRam").style.width = hostRam + "%";
  $("mRamTxt").textContent = Math.round(hostRam) + "%";
  $("mVmCpu").style.width = Math.min(100, vmCpu) + "%";
  $("mVmCpuTxt").textContent = Math.round(vmCpu) + "%";
  $("mVmRam").style.width = vmRamPct + "%";
  $("mVmRamTxt").textContent = vmRamMb + " MB";

  const power = $("iPower");
  power.querySelector("span").textContent = status === "stopped" ? "Bật" : "Tắt";
  const pause = $("iPause");
  pause.querySelector("span").textContent = status === "paused" ? "Tiếp tục" : "Tạm dừng";
  pause.disabled = status === "stopped";
  $("iRestart").disabled = !vm;
  $("iShot").disabled = status === "stopped";
  $("iPower").disabled = !vm;
}

/* ───────────── Hành động máy ảo ───────────── */
async function actStart(id) {
  await safe(() => invoke("start_vm", { id }));
  await refresh();
}
async function actPauseToggle(vm) {
  if (vm.status === "paused") await safe(() => invoke("resume_vm", { id: vm.id }));
  else if (vm.status === "running") await safe(() => invoke("pause_vm", { id: vm.id }));
  await refresh();
}
async function actRestart(vm) {
  await safe(() => invoke("restart_vm", { id: vm.id }), "Đang khởi động lại");
  await refresh();
}
async function actShutdown(vm, force) {
  await safe(() => invoke("stop_vm", { id: vm.id, force }), force ? "Đã tắt nóng" : "Đã gửi lệnh tắt ACPI");
  await refresh();
}
async function actFree(vm) {
  await safe(() => invoke("free_ram", { id: vm.id }), "Đã giải phóng RAM của máy ảo");
  await refresh();
}
async function actShot(vm) {
  const r = await safe(() => invoke("take_screenshot", { id: vm.id }));
  if (r) {
    $("shotImg").src = r.data_url;
    $("shotPath").textContent = "Đã lưu: " + r.path;
    $("shotModal").classList.remove("hidden");
  }
}
function actSwitch() {
  if (!state.vms.length) return;
  const i = state.vms.findIndex((v) => v.id === state.selected);
  const next = state.vms[(i + 1) % state.vms.length];
  select(next.id);
  toast("Đã chuyển sang", `${next.name} (${next.os_label})`, "ok", [], 1800);
}

/* ───────────── Hiển thị danh sách & chi tiết ───────────── */
function renderList() {
  const list = $("vmList");
  list.textContent = "";
  $("vmCount").textContent = state.vms.length;
  $("emptyState").classList.toggle("hidden", state.vms.length > 0);
  state.vms.forEach((vm) => {
    const card = document.createElement("div");
    card.className = "vm-card" + (vm.id === state.selected ? " active" : "");
    const badge = document.createElement("div");
    badge.className = "os-badge " + osClass(vm.os_family);
    badge.textContent = osShort(vm);
    const meta = document.createElement("div");
    meta.className = "meta";
    const b = document.createElement("b");
    b.textContent = vm.name;
    const s = document.createElement("span");
    s.textContent = `${vm.os_label} · ${vm.arch} · ${vm.ram_mb} MB`;
    meta.append(b, s);
    const dot = document.createElement("span");
    dot.className = "dot " + vm.status;
    card.append(badge, meta, dot);
    card.onclick = () => select(vm.id);
    list.append(card);
  });
}

function spec(label, value) {
  const d = document.createElement("div");
  d.className = "spec";
  const s = document.createElement("span");
  s.textContent = label;
  const b = document.createElement("b");
  b.textContent = value;
  d.append(s, b);
  return d;
}

function renderDetail() {
  const vm = selectedVm();
  $("detailEmpty").classList.toggle("hidden", !!vm);
  $("detail").classList.toggle("hidden", !vm);
  if (!vm) return;
  const badge = $("dBadge");
  badge.className = "os-badge " + osClass(vm.os_family);
  badge.textContent = osShort(vm);
  $("dName").textContent = vm.name;
  $("dMeta").textContent = `${vm.os_label} · ${vm.image_kind === "iso" ? "ISO" : "Ổ đĩa " + vm.image_format} · ${vm.image}`;
  const chip = $("dStatus");
  chip.textContent = STATUS_TEXT[vm.status];
  chip.className = "chip " + vm.status;
  const running = vm.status !== "stopped";
  $("dStart").disabled = running;
  $("dPause").disabled = vm.status !== "running";
  $("dResume").disabled = vm.status !== "paused";
  $("dRestart").disabled = !running;
  $("dShutdown").disabled = !running;
  $("dKill").disabled = !running;
  $("dFree").disabled = !running;
  $("dShot").disabled = !running;
  $("dEdit").disabled = running;
  const g = $("specGrid");
  g.textContent = "";
  g.append(
    spec("Kiến trúc", vm.arch),
    spec("CPU", `${vm.cpus} nhân · ${vm.cpu}`),
    spec("RAM", vm.ram_mb + " MB"),
    spec("Kiểu máy", vm.machine),
    spec("Khởi động", vm.firmware.toUpperCase()),
    spec("Đồ hoạ", vm.vga),
    spec("Mạng", vm.net),
    spec("Ổ đĩa", vm.disk_if),
    spec("Tăng tốc", vm.accel),
    spec("PID", vm.pid ? String(vm.pid) : "—")
  );
}

function select(id) {
  state.selected = id;
  renderList();
  renderDetail();
  updateIsland();
  loadLogs();
}

async function loadLogs() {
  const vm = selectedVm();
  const box = $("console");
  box.textContent = "";
  if (!vm) return;
  const lines = (await safe(() => invoke("get_logs", { id: vm.id }))) || [];
  lines.forEach((l) => appendLog(l, false));
  box.scrollTop = box.scrollHeight;
}

function appendLog(line, scroll = true) {
  const box = $("console");
  const span = document.createElement("div");
  span.textContent = line;
  if (line.startsWith("[stderr]")) span.className = "err";
  else if (line.startsWith("[hệ thống]") || line.startsWith("[auto-fix]") || line.startsWith("[cảnh báo]")) span.className = "sys";
  box.append(span);
  while (box.childNodes.length > 1500) box.removeChild(box.firstChild);
  if (scroll) box.scrollTop = box.scrollHeight;
}

async function refresh() {
  const vms = await safe(() => invoke("list_vms"));
  if (!vms) return;
  state.vms = vms;
  if (state.selected && !vms.find((v) => v.id === state.selected)) state.selected = null;
  if (!state.selected && vms.length) state.selected = vms[0].id;
  renderList();
  renderDetail();
  updateIsland();
}

async function pollStats() {
  try {
    state.stats = await invoke("get_stats");
    updateIsland();
  } catch (_) {
    /* bỏ qua */
  }
}

/* ───────────── Hộp thoại tạo / sửa ───────────── */
const F = {
  image: "fImage", name: "fName", os_label: "fOs", arch: "fArch", firmware: "fFw",
  cpus: "fCpus", ram_mb: "fRam", cpu: "fCpu", machine: "fMachine", vga: "fVga",
  net: "fNet", disk_if: "fDisk", accel: "fAccel", disk_size_gb: "fDiskGb",
};

function fillForm(cfg) {
  Object.entries(F).forEach(([k, id]) => {
    $(id).value = cfg[k] === undefined || cfg[k] === null ? "" : cfg[k];
  });
  $("fExtra").value = (cfg.extra_args || []).join("\n");
}

function readForm() {
  const base = Object.assign({}, state.editing || state.presetBase || {});
  Object.entries(F).forEach(([k, id]) => {
    let v = $(id).value;
    if (["cpus", "ram_mb", "disk_size_gb"].includes(k)) v = parseInt(v, 10) || 1;
    base[k] = v;
  });
  base.extra_args = $("fExtra").value.split("\n").map((s) => s.trim()).filter(Boolean);
  return base;
}

async function applyPreset(path) {
  const cfg = await safe(() => invoke("detect_preset", { path }));
  if (!cfg) return;
  state.presetBase = cfg;
  fillForm(cfg);
  $("presetNote").textContent = `Auto-Preset: ${cfg.os_label} · ${cfg.arch} · ${cfg.cpus} CPU · ${cfg.ram_mb} MB · ${cfg.firmware.toUpperCase()} · VGA ${cfg.vga} · mạng ${cfg.net} · ổ ${cfg.disk_if}`;
}

function openModal(cfg) {
  state.editing = cfg || null;
  state.presetBase = null;
  $("modalTitle").textContent = cfg ? "Chỉnh thông số máy ảo" : "Máy ảo mới";
  $("browseBtn").disabled = !!cfg;
  $("fImage").disabled = !!cfg;
  if (cfg) {
    fillForm(cfg);
    $("presetNote").textContent = "Chỉnh thông số rồi bấm Lưu.";
  } else {
    fillForm({ cpus: 2, ram_mb: 2048, disk_size_gb: 40, arch: "x86_64", firmware: "bios", vga: "std", net: "e1000", disk_if: "sata" });
    $("presetNote").textContent = "Chọn file để tự động nhận diện (Auto-Preset).";
  }
  $("vmModal").classList.remove("hidden");
}

async function browse() {
  const path = await T.dialog.open({
    multiple: false,
    filters: [{ name: "Ảnh hệ điều hành", extensions: ["iso", "img", "qcow2", "qcow", "vmdk", "vdi", "vhd", "vhdx", "raw", "bin"] }],
  });
  if (path) {
    $("fImage").value = path;
    await applyPreset(path);
  }
}

async function saveModal() {
  const cfg = readForm();
  if (!cfg.image) return toast("Thiếu file", "Hãy chọn file ảnh hệ điều hành.", "bad");
  const view = await safe(() => invoke(state.editing ? "update_vm" : "create_vm", { config: cfg }), "Đã lưu máy ảo");
  if (view) {
    $("vmModal").classList.add("hidden");
    await refresh();
    select(view.id);
  }
}

/* ───────────── Giao diện Sáng / Tối ───────────── */
const THEMES = ["auto", "light", "dark"];
const THEME_LABEL = { auto: "Tự động", light: "Sáng", dark: "Tối" };
function applyTheme(t) {
  document.documentElement.setAttribute("data-theme", t);
  $("themeLabel").textContent = THEME_LABEL[t];
  try {
    localStorage.setItem("allos-theme", t);
  } catch (_) {
    /* bỏ qua */
  }
}
function initTheme() {
  let t = "auto";
  try {
    t = localStorage.getItem("allos-theme") || "auto";
  } catch (_) {
    /* bỏ qua */
  }
  applyTheme(THEMES.includes(t) ? t : "auto");
  $("themeBtn").onclick = () => {
    const cur = document.documentElement.getAttribute("data-theme");
    applyTheme(THEMES[(THEMES.indexOf(cur) + 1) % THEMES.length]);
  };
}

/* ───────────── Thông tin máy chủ & QEMU ───────────── */
async function loadHost() {
  const h = await safe(() => invoke("host_info"));
  if (!h) return;
  state.host = h;
  $("hostLine").textContent = `${h.os} · ${h.arch} · ${h.cores} nhân · ${Math.round(h.ram_total_mb / 1024)} GB RAM · tăng tốc: ${h.accel}`;
  const box = $("qemuBox");
  box.textContent = "";
  h.qemu.forEach((q) => {
    const row = document.createElement("div");
    const a = document.createElement("span");
    a.textContent = "qemu-system-" + q.arch;
    const s = document.createElement("b");
    s.className = q.found ? "ok" : "no";
    s.textContent = q.found ? "Sẵn sàng" : "Chưa cài";
    row.title = q.found ? q.version : "Cài QEMU để chạy kiến trúc này";
    row.append(a, s);
    box.append(row);
  });
}

/* ───────────── Sự kiện từ Rust (AI Auto-Debugger) ───────────── */
async function bindEvents() {
  await T.event.listen("vm-state", () => refresh());
  await T.event.listen("vm-log", (e) => {
    const p = e.payload;
    if (p.id === state.selected) appendLog(`[${p.tag}] ${p.line}`);
  });
  await T.event.listen("vm-diagnosis", (e) => {
    const d = e.payload;
    const vm = state.vms.find((v) => v.id === d.id);
    const actions = [];
    if (d.fix && d.fix !== "none") {
      actions.push({
        label: d.fix_label || "Sửa lỗi 1 chạm",
        primary: true,
        run: async () => {
          const msg = await safe(() => invoke("apply_fix", { id: d.id, fix: d.fix }));
          if (msg) toast("Đã sửa lỗi", msg + " — máy ảo đang khởi động lại.", "ok", [], 4500);
          await refresh();
        },
      });
    }
    actions.push({ label: "Bỏ qua", run: async () => {} });
    toast(`${d.title}${vm ? " · " + vm.name : ""}`, d.detail, "diag", actions, 0);
  });
}

/* ───────────── Khởi tạo ───────────── */
function bindUi() {
  $("island").addEventListener("click", (e) => {
    if (!state.islandOpen) setIsland(true);
    e.stopPropagation();
  });
  document.addEventListener("click", (e) => {
    if (state.islandOpen && !$("island").contains(e.target)) setIsland(false);
  });
  document.addEventListener("keydown", (e) => {
    if (e.key === "Escape") {
      setIsland(false);
      $("vmModal").classList.add("hidden");
      $("shotModal").classList.add("hidden");
    }
  });

  $("iPower").onclick = () => {
    const vm = selectedVm();
    if (!vm) return;
    if (vm.status === "stopped") actStart(vm.id);
    else actShutdown(vm, false);
  };
  $("iPause").onclick = () => { const vm = selectedVm(); if (vm) actPauseToggle(vm); };
  $("iRestart").onclick = () => { const vm = selectedVm(); if (vm) actRestart(vm); };
  $("iShot").onclick = () => { const vm = selectedVm(); if (vm) actShot(vm); };
  $("iSwitch").onclick = actSwitch;

  $("dStart").onclick = () => { const vm = selectedVm(); if (vm) actStart(vm.id); };
  $("dPause").onclick = () => { const vm = selectedVm(); if (vm) actPauseToggle(vm); };
  $("dResume").onclick = () => { const vm = selectedVm(); if (vm) actPauseToggle(vm); };
  $("dRestart").onclick = () => { const vm = selectedVm(); if (vm) actRestart(vm); };
  $("dShutdown").onclick = () => { const vm = selectedVm(); if (vm) actShutdown(vm, false); };
  $("dKill").onclick = () => { const vm = selectedVm(); if (vm) actShutdown(vm, true); };
  $("dFree").onclick = () => { const vm = selectedVm(); if (vm) actFree(vm); };
  $("dShot").onclick = () => { const vm = selectedVm(); if (vm) actShot(vm); };
  $("dEdit").onclick = () => { const vm = selectedVm(); if (vm) openModal(vm); };
  $("dDelete").onclick = async () => {
    const vm = selectedVm();
    if (!vm) return;
    if (!window.confirm(`Xoá máy ảo “${vm.name}”? (File ảnh gốc được giữ nguyên)`)) return;
    await safe(() => invoke("delete_vm", { id: vm.id }), "Đã xoá máy ảo");
    state.selected = null;
    await refresh();
  };
  $("clearLog").onclick = () => { $("console").textContent = ""; };

  $("newVmBtn").onclick = () => openModal(null);
  $("browseBtn").onclick = browse;
  $("fImage").addEventListener("change", () => {
    if (!state.editing && $("fImage").value.trim()) applyPreset($("fImage").value.trim());
  });
  $("modalCancel").onclick = () => $("vmModal").classList.add("hidden");
  $("modalSave").onclick = saveModal;
  $("shotClose").onclick = () => $("shotModal").classList.add("hidden");
}

async function init() {
  initTheme();
  bindUi();
  setIsland(false);
  await bindEvents();
  await loadHost();
  await refresh();
  if (state.selected) loadLogs();
  setInterval(pollStats, 1000);
  setInterval(refresh, 5000);
}

window.addEventListener("DOMContentLoaded", init);
