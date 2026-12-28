import { getVersion } from "@tauri-apps/api/app";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { open, save } from "@tauri-apps/plugin-dialog";
import { openUrl } from "@tauri-apps/plugin-opener";

type Plan = "free" | "pro";
type Mode = "cepat" | "lengkap";
type Transport = "direct" | "drive";
type ColabState = "missing" | "signed_out" | "ready";
type Step = "runtime" | "upload" | "install" | "process" | "download" | "stop" | "done";
interface Settings { jobs_dir: string | null; workspace_dir: string; plan: Plan; transport: Transport }
interface Scan { photos: number; without_gps: string[]; ignored_files: number; total_bytes: number; utm_epsg: number | null }
/** Isi `run.json`. */
interface Run {
  job_id: string;
  phase: "upload" | "process" | "download" | "completed" | "failed" | "cancelled";
  started_at: number;
  error: string | null;
  runtime_left_on: boolean;
  gpu: string | null;
  gpu_requested: string | null;
  steps: [Step, number][];
  balance_before: number | null;
  balance_after: number | null;
}
interface Update extends Run {
  step: Step;
  done: number;
  total: number;
  stage: string | null;
  live: { ram: [number, number]; log: string } | null;
}
interface Project {
  job_id: string; name: string; created_at: string; photos: number; mode: Mode;
  target_crs: string | null; input_bytes: number | null; run: Run | null; drive: boolean;
}
/** Riwayat kuota, terbaru lebih dulu. */
interface History {
  readings: { at: number; balance: number; account: number | null; change: number | null; previous_at: number | null; odd: boolean; job: string | null }[];
  jobs: {
    job_id: string; name: string; gpu: string | null; phase: Run["phase"]; started_at: number; ended_at: number | null;
    balance_before: number | null; used: number | null; account_number: number | null;
  }[];
  accounts: number;
}
interface Progress { step: "photos" | "checksum" | "copy"; done: number; total: number }

const NOTEBOOK_URL: string = import.meta.env.VITE_NOTEBOOK_URL || "https://colab.research.google.com/";
const COLAB_URL = "https://colab.research.google.com/";
const FREE_PHOTO_WARNING = 200;

const $ = <T extends HTMLElement = HTMLInputElement>(id: string) => document.getElementById(id) as T;
const radio = (name: string) => document.querySelector<HTMLInputElement>(`input[name="${name}"]:checked`)?.value;
const setRadio = (name: string, value: string) => {
  document.querySelector<HTMLInputElement>(`input[name="${name}"][value="${value}"]`)!.checked = true;
};
/** Isi selalu masuk sebagai teks, bukan HTML. */
function el(tag: string, className = "", ...children: (Node | string)[]) {
  const node = document.createElement(tag);
  node.className = className;
  node.append(...children);
  return node;
}
function icon(name: string) {
  const svg = document.createElementNS("http://www.w3.org/2000/svg", "svg");
  const use = document.createElementNS("http://www.w3.org/2000/svg", "use");
  use.setAttribute("href", `#i-${name}`);
  svg.setAttribute("aria-hidden", "true");
  svg.append(use);
  return svg;
}
const warning = (text: string) => el("p", "note", icon("warn"), text);
const fact = (label: string, value: string, className = "") => el("div", "", el("dt", "", label), el("dd", className, value));

let settings: Settings | null = null;
let scan: Scan | null = null;
let projects: Project[] = [];
let busy = false;

const VIEWS = { projects: "projects", new: "projects", run: "run", drive: "run", quota: "quota", settings: "settings", about: "about", pro: "pro", credits: "credits" };
type View = keyof typeof VIEWS;
function show(view: View) {
  for (const id of Object.keys(VIEWS)) $(id).hidden = id !== view;
  for (const id of new Set(Object.values(VIEWS))) $(`nav-${id}`).removeAttribute("aria-current");
  $(`nav-${VIEWS[view]}`).setAttribute("aria-current", "page");
  document.querySelector("main")!.scrollTop = 0;
  showError(null);
}

function showError(e: unknown) {
  $("error").hidden = e === null;
  $("error").textContent = e === null ? "" : String(e);
  if (e !== null) $("error").scrollIntoView({ block: "nearest" });
}

/** Jalankan aksi tombol: satu per satu, dan tampilkan error-nya. */
async function run(action: () => Promise<unknown>) {
  if (busy) return;
  busy = true;
  showError(null);
  try {
    await action();
  } catch (e) {
    showError(e);
  } finally {
    busy = false;
    updateCreate();
  }
}

// ---------- Format ----------

const number = new Intl.NumberFormat("id-ID", { maximumFractionDigits: 1 });
const megabytes = (bytes: number) => number.format(bytes / 1e6);
const date = new Intl.DateTimeFormat("id-ID", { day: "numeric", month: "short", year: "numeric" });
const units = new Intl.NumberFormat("id-ID", { minimumFractionDigits: 2, maximumFractionDigits: 2 });
const moment = new Intl.DateTimeFormat("id-ID", { day: "numeric", month: "short", year: "numeric", hour: "2-digit", minute: "2-digit" });
function duration(ms: number) {
  const seconds = Math.max(0, Math.round(ms / 1000));
  const [h, m, s] = [Math.floor(seconds / 3600), Math.floor(seconds / 60) % 60, seconds % 60];
  return h ? `${h} jam ${m} mnt` : m ? `${m} mnt${s ? ` ${s} dtk` : ""}` : `${s} dtk`;
}
const baseName = (path: string) => path.split(/[\\/]/).filter(Boolean).pop() ?? "";

// ---------- Tema ----------

const systemDark = matchMedia("(prefers-color-scheme: dark)");
/** Sebelum pengguna memilih, ikuti Windows. */
function applyTheme() {
  const stored = localStorage.getItem("theme") ?? "";
  const theme = ["dark", "light"].includes(stored) ? stored : systemDark.matches ? "dark" : "light";
  document.documentElement.dataset.theme = theme;
  $("theme-toggle").setAttribute("aria-checked", String(theme === "dark"));
  $("theme-icon").setAttribute("href", theme === "dark" ? "#i-dark" : "#i-light");
}
function saveTheme(theme: string) {
  localStorage.setItem("theme", theme);
  applyTheme();
}
systemDark.onchange = applyTheme;
$("theme-toggle").onclick = () => saveTheme(document.documentElement.dataset.theme === "dark" ? "light" : "dark");
applyTheme();

// ---------- Sidebar ----------

function applySidebar() {
  const rail = localStorage.getItem("sidebar") === "rail";
  document.body.classList.toggle("rail", rail);
  const label = rail ? "Klik untuk tampilkan sidebar" : "Klik untuk sembunyikan sidebar";
  $("logo-toggle").title = label;
  $("logo-toggle").setAttribute("aria-label", label);
  $("logo-toggle").setAttribute("aria-expanded", String(!rail));
  // Nama menu tidak terlihat saat menciut, jadi tampilkan sebagai tooltip.
  document.querySelectorAll<HTMLElement>("nav button, #theme-toggle").forEach((button) => {
    const name = button.querySelector(".text")!.textContent!;
    button.setAttribute("aria-label", name);
    button.title = rail ? name : "";
  });
}
$("logo-toggle").onclick = () => {
  localStorage.setItem("sidebar", document.body.classList.contains("rail") ? "open" : "rail");
  applySidebar();
  renderColab();
};
applySidebar();

// ---------- Status dan sisa kuota Colab ----------

let quota: number | "loading" | null = null;
let quotaRequest = 0;

/** Di jalur langsung, paket mengikuti sisa kuota. Pilihan pengguna hanya cadangan. */
function planFor(transport: string | undefined): Plan | undefined {
  return transport === "direct" && typeof quota === "number" ? (quota > 0 ? "pro" : "free") : settings?.plan;
}
const plan = () => planFor(settings?.transport);

/** Di luar `run()`, supaya jawaban yang lambat tidak menahan tombol lain. */
async function loadQuota() {
  if (settings?.transport !== "direct" && colab !== "ready") return renderColab();
  const request = ++quotaRequest;
  if (typeof quota !== "number") quota = "loading";
  renderColab();
  const usage = await invoke<{ balance: number }>("colab_usage").catch(() => null);
  if (request !== quotaRequest) return;
  setQuota(usage?.balance ?? null);
}

function setQuota(value: number | null) {
  quotaRequest++; // abaikan pembacaan yang masih berjalan
  quota = value;
  renderColab();
  renderPlan();
  renderScan();
}

/** Compute unit per jam. Batas atas laporan pengguna Colab; Google tidak menerbitkan tarifnya. */
const RATES: Record<string, number> = { L4: 5, T4: 2 };
/** Pakai pemakaian pengguna sendiri jika sudah ada job yang cukup panjang untuk mengukurnya. */
function rateFor(gpu: string) {
  let [used, hours] = [0, 0];
  for (const { run } of projects) {
    if (run?.gpu !== gpu || run.balance_before === null || run.balance_after === null) continue;
    const at = (name: Step) => run.steps.find(([step]) => step === name)?.[1];
    const [start, end] = [at("runtime"), at("done")];
    if (!start || !end || end - start < 10 * 60_000 || run.balance_before <= run.balance_after) continue;
    used += run.balance_before - run.balance_after;
    hours += (end - start) / 3_600_000;
  }
  return hours ? used / hours : RATES[gpu];
}
function hoursLeft(units: number, gpu: string) {
  const hours = units / rateFor(gpu);
  return hours < 1 ? "kurang dari 1 jam" : `${number.format(Number(hours.toPrecision(2)))} jam`;
}

/** Teks sisa kuota dan perkiraan jamnya, sama di semua layar. */
function quotaText(): [string, string] {
  if (quota === "loading") return ["Memeriksa sisa kuota…", ""];
  if (quota === null) return ["Sisa kuota tidak bisa dibaca", ""];
  if (quota <= 0) return ["Sisa kuota tidak tersedia untuk Colab Free", ""];
  return [`Sisa kuota: ${number.format(quota)} compute unit`, `kira-kira ${hoursLeft(quota, "L4")} di L4 atau ${hoursLeft(quota, "T4")} di T4`];
}

function renderColab() {
  const direct = settings?.transport === "direct";
  const active = current && current.step !== "done";
  const left = current?.step === "done" && current.runtime_left_on;
  const machine = current?.gpu ?? "CPU";
  $("colab-card").className = `colab ${active ? "on" : left ? "bad" : ""}`;
  $("colab-card").hidden = !settings;
  $("colab-power").textContent = active ? (current!.step === "runtime" ? "Menyalakan Colab" : current!.step === "stop" ? "Mematikan Colab" : "Colab menyala")
    : left ? "Colab mungkin menyala" : direct ? "Colab mati" : "Lewat Google Drive";
  $("colab-detail").textContent = active ? current!.gpu ?? "Tanpa GPU"
    : left ? "Perlu Anda matikan" : direct ? "Tidak ada job berjalan" : "Status dan kuota ada di Colab";
  $("colab-short").textContent = active ? machine : left ? "Cek" : direct ? "Mati" : "Drive";
  const [text, hint] = quotaText();
  document.querySelectorAll<HTMLElement>(".quota").forEach((node) => {
    node.hidden = !direct;
    node.textContent = text;
  });
  document.querySelectorAll<HTMLElement>(".quota-hint").forEach((node) => {
    node.hidden = !direct || !hint;
    node.textContent = hint;
  });
  $("colab-card").title = document.body.classList.contains("rail")
    ? [$("colab-power").textContent, direct ? text : ""].filter(Boolean).join(". ") : "";
  renderPlanChoice();
}

// ---------- Riwayat kuota ----------

/** Baris terbaru yang ditampilkan; sisanya ada di CSV. */
const HISTORY_ROWS = 50;
const NOTES = 3;
let quotaHistory: History | null = null;

async function loadHistory() {
  quotaHistory = await invoke<History>("quota_history");
  renderHistory();
}

const oddReadings = () => quotaHistory?.readings.filter((r) => r.odd) ?? [];

/** Titik di menu sampai pengguna membuka halamannya. */
function renderOddMark() {
  const latest = oddReadings()[0]?.at ?? 0;
  if (!$("quota").hidden && latest) localStorage.setItem("odd-seen", String(latest));
  const unseen = latest > Number(localStorage.getItem("odd-seen") ?? 0);
  $("quota-mark").hidden = !unseen;
  if (unseen) $("nav-quota").setAttribute("aria-describedby", "quota-mark");
  else $("nav-quota").removeAttribute("aria-describedby");
}

function renderHistory() {
  if (!quotaHistory) return;
  const { readings, jobs, accounts } = quotaHistory;
  const account = (n: number | null) => (n === null ? "Akun tidak tercatat" : accounts > 1 ? `Akun ${n}` : "");
  const row = (title: string, small: string, ...cells: (Node | string)[]) => {
    const name = el("th", "", el("b", "", title), ...(small ? [el("small", "", small)] : []));
    (name as HTMLTableCellElement).scope = "row";
    return el("tr", "", name, ...cells.map((cell) => el("td", "", cell)));
  };

  const odd = oddReadings();
  $("quota-notes").hidden = !odd.length;
  $("quota-notes").replaceChildren(...odd.slice(0, NOTES).map((r) => {
    const amount = `${units.format(-r.change!)} unit`;
    const title = r.job ? `Berkurang ${amount}, lebih banyak dari perkiraan untuk job ${r.job}` : `Berkurang ${amount} di luar job aplikasi ini`;
    const when = `Antara ${moment.format(r.previous_at!)} dan ${moment.format(r.at)}${account(r.account) && `, ${account(r.account)}`}.`;
    return el("div", "note", icon("warn"), el("div", "", el("b", "", title), document.createElement("br"), when));
  }));
  if (odd.length) {
    const more = odd.length > NOTES ? `${odd.length - NOTES} kejadian lain ada di Catatan saldo. ` : "";
    $("quota-notes").append(el("p", "", `${more}Penyebabnya bisa notebook Colab lain, job lewat Google Drive, unit yang kedaluwarsa, atau perubahan dari Google. Aplikasi tidak bisa mengetahui yang mana.`));
  }

  $("quota-free").hidden = !readings.length || readings[0].balance > 0;
  $("quota-empty").hidden = readings.length + jobs.length > 0;
  $("quota-job-card").hidden = !jobs.length;
  $("quota-job-rows").replaceChildren(...jobs.slice(0, HISTORY_ROWS).map((job) => {
    const ended = ["completed", "failed", "cancelled"].includes(job.phase);
    const label = STATUS[ended ? job.phase : "running"][0];
    const small = [moment.format(job.started_at), job.phase === "completed" ? "" : label, accounts > 1 ? account(job.account_number) : ""];
    return row(job.name, small.filter(Boolean).join(", "), job.gpu ?? "Tanpa GPU",
      job.ended_at ? duration(job.ended_at - job.started_at) : "-", !ended ? "-" : job.balance_before === 0 ? "Tidak tersedia (Free Account)" : job.used === null ? "Tidak terbaca" : `${units.format(job.used)} unit`);
  }));

  // Saldo yang tidak berubah cukup ditulis di awal dan akhir rentangnya.
  const same = (a: number, b: number) => readings[a]?.balance === readings[b]?.balance && readings[a]?.account === readings[b]?.account;
  const rows = readings.filter((_, i) => !(same(i, i - 1) && same(i, i + 1)));
  $("quota-reading-card").hidden = readings.every((r) => r.balance <= 0); // akun Free: selalu 0
  $("quota-reading-rows").replaceChildren(...rows.slice(0, HISTORY_ROWS).map((r) => {
    const change = !r.change ? "" : `${r.change > 0 ? "+" : "−"}${units.format(Math.abs(r.change))}`;
    const why = r.odd ? el("span", "pill bad", "Janggal") : r.balance <= 0 ? "Colab Free atau kuota habis" : !r.change ? "" : r.change > 0 ? "Kuota bertambah" : r.job ? `Job ${r.job}` : "";
    return row(moment.format(r.at), account(r.account), units.format(r.balance), change, why);
  }));
  $("quota-more").hidden = rows.length <= HISTORY_ROWS && jobs.length <= HISTORY_ROWS;
  ($("quota-export") as unknown as HTMLButtonElement).disabled = !readings.length && !jobs.length;
  renderOddMark();
}

void listen("quota-history", () => void loadHistory().catch(() => {}));
$("nav-quota").onclick = () => run(async () => {
  $("quota-status").textContent = "";
  await loadHistory();
  show("quota");
  renderOddMark();
});
$("quota-export").onclick = () => run(async () => {
  $("quota-status").textContent = "";
  const today = new Date();
  const day = [today.getFullYear(), today.getMonth() + 1, today.getDate()].map((n) => String(n).padStart(2, "0")).join("-");
  const file = await save({ title: "Simpan riwayat kuota", defaultPath: `riwayat-kuota-colab-${day}.csv`, filters: [{ name: "CSV", extensions: ["csv"] }] });
  if (!file) return;
  await invoke("export_quota", { file });
  $("quota-status").textContent = `Tersimpan di ${file}`;
});

// ---------- Daftar proyek ----------

const STATUS: Record<string, [string, string, string]> = {
  running: ["Sedang berjalan", "running", "Lihat proses"],
  completed: ["Selesai", "ok", "Lihat hasil"],
  failed: ["Gagal", "bad", "Lihat masalah"],
  cancelled: ["Dibatalkan", "", "Lihat proses"],
  drive: ["Menunggu di Drive", "", "Lihat langkah"],
  none: ["Belum dimulai", "", ""],
};

function statusOf(project: Project) {
  if (current?.job_id === project.job_id && current.step !== "done") return "running";
  if (!project.run) return project.drive ? "drive" : "none";
  return ["completed", "cancelled"].includes(project.run.phase) ? project.run.phase : "failed";
}

async function loadProjects() {
  projects = await invoke<Project[]>("list_projects");
  renderColab(); // perkiraan jam memakai riwayat proyek
}

async function openProjects() {
  await loadProjects();
  $("workspace-label").textContent = `Folder kerja ${settings!.workspace_dir}`;
  $("project-table").hidden = !projects.length;
  $("no-projects").hidden = projects.length > 0;
  renderProjects();
  show("projects");
}

function renderProjects() {
  $("project-rows").replaceChildren(...projects.map((project) => {
    const [label, color, action] = STATUS[statusOf(project)];
    const name = el("th", "", el("b", "", project.name), el("small", "", date.format(new Date(project.created_at))));
    (name as HTMLTableCellElement).scope = "row";
    const last = el("td");
    if (action) {
      const button = el("button", "row-action", action) as HTMLButtonElement;
      button.type = "button";
      button.setAttribute("aria-label", `${action}: ${project.name}`);
      button.onclick = () => run(() => openProject(project));
      last.append(button);
    }
    return el("tr", "", name, el("td", "", number.format(project.photos)), el("td", "", MODES[project.mode]),
      el("td", "", el("span", `pill ${color}`, label)), last);
  }));
}

async function openProject(project: Project) {
  if (project.drive) {
    showDrive(project);
  } else if (current?.job_id === project.job_id) {
    await showRun(current);
  } else if (project.run) {
    const { phase } = project.run;
    const ended = ["completed", "failed", "cancelled"].includes(phase);
    const rest = ended ? {} : { phase: "failed" as const, error: "Prosesnya terputus." };
    await showRun({ ...project.run, ...rest, step: "done", done: 0, total: 0, stage: null, live: null });
  }
}

const MODES: Record<Mode, string> = { cepat: "Cepat", lengkap: "Lengkap" };
function projectFacts(project: Project | undefined) {
  if (!project) return [];
  const { photos, input_bytes: bytes, target_crs: crs } = project;
  const option = [...$<HTMLSelectElement>("crs").options].find((o) => o.value === crs);
  return [
    fact("Mode", MODES[project.mode]),
    fact("Foto", `${number.format(photos)} foto${bytes ? `, ${megabytes(bytes)} MB` : ""}`),
    fact("Koordinat", crs ? option?.text ?? crs : "Otomatis (UTM)"),
  ];
}

$("nav-projects").onclick = () => { settings ? void run(openProjects) : openSettings(); };
$("nav-settings").onclick = () => { if (!busy) openSettings(); };
$("nav-about").onclick = () => { if (!busy) show("about"); };
$("nav-pro").onclick = () => { if (!busy) show("pro"); };
$("nav-credits").onclick = () => { if (!busy) show("credits"); };
$("nav-run").onclick = () => { if (current) void run(() => showRun(current!)); };
$("new-project").onclick = () => openNew();
document.querySelectorAll<HTMLButtonElement>(".new-job").forEach((button) => { button.onclick = () => openNew(); });

// ---------- Proyek baru ----------

function openNew() {
  if (busy) return;
  renderPlan();
  show("new");
  void loadQuota();
}

function updateCreate() {
  $("create").textContent = settings?.transport === "drive" ? "Buat job" : "Mulai proses";
  ($("create") as unknown as HTMLButtonElement).disabled = busy || !scan || scan.photos < 3;
}

function renderPlan() {
  const [full, pro] = [radio("mode") === "lengkap", plan() === "pro"];
  const size = full && pro ? "dengan resolusi asli" : "setelah diperkecil ke 3000 px";
  const machine = !full ? "tanpa GPU" : pro ? "dengan GPU L4, atau T4 jika L4 tidak tersedia" : "dengan GPU T4";
  $("plan-text").textContent = settings?.transport === "drive"
    ? `Foto disalin ke folder Google Drive ${size}. Setelah itu Anda menjalankannya di Colab.`
    : `Foto diunggah ${size} dan diproses ${machine}. Colab dimatikan otomatis setelah selesai.`;
  $("new-free").hidden = settings?.transport !== "direct" || plan() !== "free";
  updateCreate();
}
document.querySelectorAll<HTMLInputElement>('input[name="mode"]').forEach((input) => { input.onchange = renderPlan; });

function fillCrs() {
  const select = $<HTMLSelectElement>("crs");
  const group = (label: string, options: [string, string][]) => {
    const g = document.createElement("optgroup");
    g.label = label;
    g.append(...options.map(([value, text]) => new Option(text, value)));
    select.append(g);
  };
  select.append(new Option("Otomatis (UTM sesuai lokasi foto)", ""));
  const zones = Array.from({ length: 9 }, (_, i) => 46 + i);
  group("WGS 84 / UTM", zones.flatMap((z): [string, string][] => [
    [`EPSG:${32600 + z}`, `UTM ${z}N`],
    [`EPSG:${32700 + z}`, `UTM ${z}S`],
  ]));
  // DGN95 / Indonesia TM-3: 46.2 = 23830, lalu berurutan sampai 54.1 = 23845.
  group("DGN95 / Indonesia TM-3", Array.from({ length: 16 }, (_, i): [string, string] => {
    const half = i + 1;
    return [`EPSG:${23830 + i}`, `TM-3 zona ${46 + Math.floor(half / 2)}.${(half % 2) + 1}`];
  }));
  select.append(new Option("Kode EPSG lain…", "manual"));
}

function selectedCrs(): string | null {
  const value = $<HTMLSelectElement>("crs").value;
  if (value !== "manual") return value || null;
  const code = $("crs-manual").value.trim().toUpperCase();
  return /^\d+$/.test(code) ? `EPSG:${code}` : code;
}

function renderScan() {
  const box = $("scan");
  if (!scan) return box.replaceChildren(el("p", "", "Pilih folder foto untuk memeriksanya."));
  const { photos, without_gps: noGps, utm_epsg: utm, ignored_files: ignored } = scan;
  const south = (utm ?? 0) > 32700;
  const facts = el("dl", "", fact("Foto JPG", number.format(photos)), fact("Memiliki GPS", number.format(photos - noGps.length)),
    fact("Ukuran", `${megabytes(scan.total_bytes)} MB`));
  if (utm) facts.append(fact("Lokasi", `UTM ${utm - (south ? 32700 : 32600)}${south ? "S" : "N"}`));
  box.replaceChildren(facts);
  if (ignored) box.append(el("p", "", `${ignored} file lain di folder ini tidak ikut dikirim.`));
  if (photos < 3) box.append(warning("Pilih folder yang berisi sedikitnya 3 foto JPG."));
  if (noGps.length) {
    const more = noGps.length > 3 ? ` dan ${noGps.length - 3} lainnya` : "";
    box.append(warning(`Tanpa GPS: ${noGps.slice(0, 3).join(", ")}${more}. Hasil bisa kurang akurat.`));
  }
  if (plan() === "free" && photos > FREE_PHOTO_WARNING) {
    box.append(warning(`Lebih dari ${FREE_PHOTO_WARNING} foto dapat kehabisan memori di Colab Free. Coba bagi menjadi beberapa proyek.`));
  }
}

async function pick(title: string, directory: boolean): Promise<string | null> {
  const filters = directory ? undefined : [{ name: "Titik kontrol", extensions: ["txt"] }];
  return (await open({ title, directory, filters })) as string | null;
}

function setGcp(path: string) {
  $("gcp").value = path;
  $("clear-gcp").hidden = !path;
}

$("pick-photos").onclick = () => run(async () => {
  const dir = await pick("Pilih folder foto drone", true);
  if (!dir) return;
  scan = null;
  $("photos-dir").value = dir;
  $("scan").replaceChildren(el("p", "", "Memeriksa foto…"));
  try {
    scan = await invoke<Scan>("scan_photos", { dir });
  } finally {
    renderScan();
  }
  $("name").value = baseName(dir).slice(0, 60);
});
$("pick-gcp").onclick = () => run(async () => {
  const file = await pick("Pilih gcp_list.txt", false);
  if (file) setGcp(file);
});
$("clear-gcp").onclick = () => setGcp("");
$<HTMLSelectElement>("crs").onchange = () => {
  $("crs-manual").hidden = $<HTMLSelectElement>("crs").value !== "manual";
};

const PACKING = { photos: "Menyiapkan foto", checksum: "Memeriksa paket", copy: "Menyimpan paket" };
void listen<Progress>("job-progress", ({ payload }) => {
  const bar = $<HTMLProgressElement>("progress");
  if (payload.step === "photos") {
    bar.max = payload.total;
    bar.value = payload.done;
    $("progress-text").textContent = `${PACKING.photos}: ${payload.done} dari ${payload.total}`;
  } else {
    bar.removeAttribute("value");
    $("progress-text").textContent = `${PACKING[payload.step]}…`;
  }
});

$<HTMLFormElement>("new").onsubmit = (event) => {
  event.preventDefault();
  void run(async () => {
    updateCreate();
    let jobId: string;
    $("progress").hidden = false;
    $("progress").removeAttribute("value");
    if (settings?.transport === "direct") $("progress-text").textContent = "Memeriksa sisa kuota…";
    $("progress-text").scrollIntoView({ block: "nearest" });
    try {
      jobId = await invoke<string>("create_job", {
        request: {
          name: $("name").value,
          photos_dir: $("photos-dir").value,
          mode: radio("mode"),
          target_crs: selectedCrs(),
          gcp_file: $("gcp").value || null,
        },
      });
    } finally {
      $("progress").hidden = true;
      $("progress-text").textContent = "";
    }
    resetProject();
    await loadProjects();
    const project = projects.find((p) => p.job_id === jobId);
    if (settings?.transport === "drive" && project) return showDrive(project);
    const update = current?.job_id === jobId ? current : await invoke<Update | null>("current_run");
    if (update) await showRun(update);
  });
};

function resetProject() {
  scan = null;
  $<HTMLFormElement>("new").reset();
  setGcp("");
  $("crs-manual").hidden = true;
  setRadio("mode", plan() === "pro" ? "lengkap" : "cepat");
  renderScan();
  renderPlan();
}

// ---------- Job lewat Google Drive ----------

let driveJob = "";
function showDrive(project: Project) {
  driveJob = project.job_id;
  $("drive-name").textContent = project.name;
  $("drive-id").textContent = project.job_id;
  $("runtime").textContent = project.mode === "cepat" ? "CPU" : settings?.plan === "pro" ? "L4 GPU" : "T4 GPU";
  $("drive-facts").replaceChildren(...projectFacts(project));
  show("drive");
}
$("open-colab").onclick = () => run(() => openUrl(NOTEBOOK_URL));
$("open-drive-job").onclick = () => run(() => invoke("open_drive_job", { jobId: driveJob }));
// ---------- Pengaturan ----------

let colab: ColabState | null = null;

function openSettings() {
  show("settings");
  renderTransport();
}

function renderTransport() {
  const direct = radio("transport") === "direct";
  $("drive-field").hidden = direct;
  $("colab-field").hidden = !direct;
  renderPlanChoice();
  if (direct && colab === null) void run(checkColab);
}

/** Pilihan paket hanya muncul jika aplikasi tidak bisa menentukannya sendiri. */
function renderPlanChoice() {
  const direct = radio("transport") === "direct";
  const known = direct && typeof quota === "number";
  if (known) setRadio("plan", planFor("direct")!);
  const waiting = direct && (quota === "loading" || colab !== "ready");
  $("plan-choices").hidden = known || waiting;
  $("plan-auto").hidden = !$("plan-choices").hidden;
  const [title, ...lines] = !direct ? ["Pilih sendiri paket Anda", "Lewat Google Drive, aplikasi tidak bisa membaca kuota Anda."]
    : known && quota === 0 ? ["Terdeteksi Free", quotaText()[0], "Akun berbayar yang kuotanya habis juga diperlakukan begini."]
    : known ? ["Terdeteksi berbayar", ...quotaText()]
    : quota === "loading" ? ["Memeriksa sisa kuota…"]
    : waiting ? ["Ditentukan otomatis setelah akun terhubung"]
    : ["Pilih sendiri paket Anda", "Sisa kuota tidak bisa dibaca."];
  $("plan-found").replaceChildren(el("b", "", title), ...lines.map((line) => el("p", "", line)));
  $("free-hint").hidden = !direct || waiting || radio("plan") !== "free";
}

async function checkColab() {
  $("colab-status").textContent = "Memeriksa akun…";
  colab = await invoke<ColabState>("colab_state");
  $("colab-status").textContent = colab === "ready" ? "Terhubung" : "Belum terhubung";
  $("colab-intro").hidden = colab === "ready";
  $("colab-code").hidden = true;
  $("colab-account").hidden = colab !== "ready";
  if (colab !== "ready") setQuota(null);
  else {
    void showAccount();
    if (typeof quota !== "number") void loadQuota();
  }
  return colab;
}

/** Email hanya ditampilkan; jika tidak terbaca, statusnya tetap "Terhubung". */
async function showAccount() {
  const email = await invoke<string | null>("colab_account").catch(() => null);
  if (email && $("colab-status").textContent === "Terhubung") $("colab-status").textContent = `Terhubung sebagai ${email}`;
}

document.querySelectorAll<HTMLInputElement>('input[name="transport"], input[name="plan"]').forEach((input) => {
  input.onchange = () => {
    renderTransport();
  };
});

$("pick-drive").onclick = () => run(async () => {
  const dir = await pick("Pilih folder My Drive", true);
  if (dir) $("drive-dir").value = dir;
});
$("pick-workspace").onclick = () => run(async () => {
  const dir = await pick("Pilih folder kerja", true);
  if (dir) $("workspace-dir").value = dir;
});

$<HTMLFormElement>("settings").onsubmit = (event) => {
  event.preventDefault();
  void run(async () => {
    if (radio("transport") === "direct" && colab !== "ready") {
      throw "Hubungkan akun Google Colab dulu, atau pilih Lewat Google Drive.";
    }
    settings = await invoke<Settings>("save_settings", {
      driveDir: $("drive-dir").value,
      workspaceDir: $("workspace-dir").value,
      plan: radio("plan"),
      transport: radio("transport"),
    });
    $("drive-dir").value = settings.jobs_dir ?? "";
    setRadio("mode", plan() === "pro" ? "lengkap" : "cepat");
    renderScan();
    void loadQuota();
    await openProjects();
  });
};

$("connect").onclick = () => run(async () => {
  try {
    if (colab === "missing") {
      $("colab-status").textContent = "Memasang alat Colab. Ini bisa beberapa menit…";
      await invoke("install_colab");
      if (await checkColab() === "ready") return; // login lama masih tersimpan di Windows
    }
    $("colab-status").textContent = "Membuka browser…";
    await invoke("start_login");
    $("colab-status").textContent = "Menunggu kode dari Google.";
    $("colab-code").hidden = false;
    $("code").focus();
  } catch (e) {
    $("colab-status").textContent = "Belum terhubung";
    throw e;
  }
});
$("send-code").onclick = () => run(async () => {
  const code = $("code").value;
  $("code").value = "";
  try {
    $("colab-status").textContent = "Menyelesaikan login…";
    await invoke("finish_login", { code });
  } finally {
    await checkColab();
  }
});
$("code").onkeydown = (event) => {
  if (event.key !== "Enter") return;
  event.preventDefault(); // jangan sampai menyimpan pengaturan
  $("send-code").click();
};
$("logout").onclick = () => run(async () => {
  await invoke("logout");
  await checkColab();
});

// ---------- Proses ----------

const RUN_STEPS: [Step, string][] = [
  ["runtime", "Menyalakan Colab"],
  ["upload", "Mengunggah foto"],
  ["install", "Memasang OpenDroneMap"],
  ["process", "Memproses foto menjadi peta"],
  ["download", "Mengunduh hasil"],
  ["stop", "Mematikan Colab"],
];
const STAGES: Record<string, string> = {
  prepare: "membuka paket foto", dataset: "membaca foto", opensfm: "mencocokkan foto dan posisi kamera",
  openmvs: "membuat titik 3D", odm_filterpoints: "menyaring titik 3D", odm_meshing: "membuat permukaan",
  mvs_texturing: "menempelkan tekstur", odm_georeferencing: "menempatkan koordinat", odm_dem: "membuat DSM dan DTM",
  odm_orthophoto: "membuat orthophoto", odm_report: "membuat laporan", export: "menyiapkan hasil",
};
const FILES: Record<string, string> = {
  "orthophoto.tif": "Peta foto dari atas", "dsm.tif": "Tinggi permukaan, termasuk pohon dan bangunan",
  "dtm.tif": "Tinggi tanah", "report.pdf": "Laporan kualitas dari ODM", "log.txt": "Catatan lengkap proses ODM",
};

/** Proses terakhir di sesi aplikasi ini, dan job yang sedang dilihat di layar Proses. */
let current: Update | null = null;
let shown: Update | null = null;

async function showRun(update: Update) {
  if (!projects.some((p) => p.job_id === update.job_id)) await loadProjects();
  await renderRun(update);
  show("run");
}

const isFinished = (update: Update) => update.step === "done";

type CellState = "ok" | "now" | "bad" | "off" | "todo";
function cellStates(update: Update): CellState[] {
  const finished = isFinished(update);
  const good = update.phase === "completed";
  const ended = good || update.phase === "failed" || update.phase === "cancelled";
  const reached = update.steps.map(([step]) => step).filter((step) => step !== "stop" && step !== "done");
  const last = reached[reached.length - 1] ?? (finished ? undefined : update.step);
  const at = RUN_STEPS.findIndex(([step]) => step === last);
  return RUN_STEPS.map(([step], i) => {
    if (step === "stop") return finished ? (update.runtime_left_on ? "bad" : "ok") : update.step === "stop" ? "now" : "todo";
    if (good || i < at) return "ok";
    if (i > at) return "todo";
    return !ended ? "now" : update.phase === "failed" ? "bad" : "off";
  });
}

function stepTime(update: Update, step: Step): string {
  const i = update.steps.findIndex(([name]) => name === step);
  if (i < 0) return "";
  const end = update.steps[i + 1]?.[1] ?? (isFinished(update) ? null : Date.now());
  return end === null ? "" : duration(end - update.steps[i][1]);
}

function cellBody(update: Update): Node[] {
  const { step, done, total, stage, live } = update;
  const body: Node[] = [];
  if (total > 0) {
    const percent = Math.floor((done / total) * 100);
    const name = STAGES[stage ?? ""] ?? stage ?? "";
    const detail = step === "process" ? name.charAt(0).toUpperCase() + name.slice(1) : `${megabytes(done)} dari ${megabytes(total)} MB`;
    const fill = el("div");
    fill.style.width = `${percent}%`;
    const bar = el("div", "bar", fill);
    bar.setAttribute("role", "progressbar");
    bar.setAttribute("aria-label", "Kemajuan langkah ini");
    bar.setAttribute("aria-valuenow", String(percent));
    body.push(el("div", "percent", el("b", "", `${percent}%`), detail), bar);
  }
  if (live?.log) body.push(el("pre", "", live.log));
  return body;
}

function renderSteps(update: Update) {
  const states = cellStates(update);
  $("steps").replaceChildren(...RUN_STEPS.map(([step, label], i) => {
    const state = states[i];
    const mark = { ok: () => icon("ok"), bad: () => icon("bad"), off: () => icon("bad"), now: () => el("span", "spin"), todo: () => "[ ]" }[state]();
    const time = el("span", "time", stepTime(update, step));
    time.dataset.step = state === "now" ? step : "";
    const cell = el("li", state, el("span", "mark", mark), el("span", "label", label), time);
    if (state === "now") cell.setAttribute("aria-current", "step");
    const body = state === "now" && step === update.step ? cellBody(update)
      : state === "bad" && step !== "stop" && update.error ? [el("pre", "", update.error)] : [];
    if (body.length) cell.append(el("div", "body", ...body));
    return cell;
  }));
  return states;
}

async function renderRun(update: Update) {
  shown = update;
  const project = projects.find((p) => p.job_id === update.job_id);
  const finished = isFinished(update);
  const good = finished && update.phase === "completed";
  const left = finished && update.runtime_left_on;

  $("run-name").textContent = project?.name ?? update.job_id;
  $("run-id").textContent = update.job_id;
  const [label, color] = STATUS[finished ? update.phase : "running"];
  $("run-pill").className = `pill ${color}`;
  $("run-pill").textContent = label;

  const states = renderSteps(update);
  // Versi 0.1.0 belum mencatat langkah.
  $("steps").hidden = (good && !left) || (finished && !update.steps.length);
  // Error biasanya tampil di langkah yang gagal; di sini hanya jika langkahnya tidak diketahui.
  const loose = finished && update.error && !states.slice(0, -1).includes("bad");
  $("run-error").hidden = !loose;
  $("run-error").textContent = loose ? update.error : "";
  $("run-left-on").hidden = !left;
  const other = update.gpu_requested !== null && update.gpu !== update.gpu_requested && update.step !== "runtime";
  $("run-gpu").hidden = !other;
  $("run-gpu-text").textContent = !other ? ""
    : finished ? `Memakai ${update.gpu ?? "CPU"} karena ${update.gpu_requested} tidak tersedia${good ? ", jadi prosesnya lebih lama dari biasanya" : ""}.`
    : `Berjalan di ${update.gpu ?? "CPU"} karena ${update.gpu_requested} tidak tersedia. Prosesnya akan lebih lama.`;
  $("run-hint").textContent = finished ? ""
    : ["runtime", "upload"].includes(update.step) ? "Biarkan aplikasi terbuka sampai unggahan selesai."
    : ["install", "process"].includes(update.step) ? "Biarkan aplikasi terbuka dan PC tidak sleep. Jika tertutup, buka lagi secepatnya: prosesnya disambung lagi, tetapi Colab bisa mematikannya jika terlalu lama terputus."
    : "";

  const { balance_before: before, balance_after: after } = update;
  const facts = projectFacts(project);
  if (before !== null && after !== null && before > after) facts.push(fact("Kuota terpakai", `sekitar ${number.format(before - after)} unit`));
  $("run-facts").replaceChildren(...facts);
  const machine = [fact("GPU", update.gpu ?? "Tanpa GPU")];
  if (update.live) machine.push(fact("RAM kosong", `${number.format(update.live.ram[0])} dari ${number.format(update.live.ram[1])} GB`));
  $("run-machine-facts").replaceChildren(...machine);

  const end = update.steps.find(([step]) => step === "done")?.[1];
  $("run-done").hidden = !good;
  $("run-total").textContent = end ? `Peta selesai dalam ${duration(end - update.started_at)}` : "Peta selesai";
  $("run-times").hidden = !good || !end;
  $("run-time-facts").replaceChildren(...RUN_STEPS.map(([step, name]) => fact(name, stepTime(update, step), "time")));
  $("run-next").hidden = !finished || (good && !left);
  $("retry").hidden = good;
  $("open-colab-left").hidden = !left;
  $("open-colab-left").classList.toggle("primary", left);
  $("retry").classList.toggle("primary", !left);
  $("cancel").hidden = finished || update.step === "stop";

  $("run-files").hidden = true;
  if (!good) return;
  const files = await invoke<{ name: string; bytes: number }[]>("result_files", { jobId: update.job_id }).catch(() => []);
  if (shown !== update) return;
  $("run-files").hidden = !files.length;
  $("file-rows").replaceChildren(...files.map(({ name, bytes }) => {
    const cell = el("th", "", el("b", "", name), el("small", "", FILES[name] ?? ""));
    (cell as HTMLTableCellElement).scope = "row";
    return el("tr", "", cell, el("td", "", `${megabytes(bytes)} MB`));
  }));
}

/** Kabar baru dari proses yang berjalan. */
function onRun(update: Update) {
  const same = current?.job_id === update.job_id && current.started_at === update.started_at;
  const following = !shown || shown.job_id === update.job_id;
  const wasRunning = same && !isFinished(current!);
  current = update;
  ($("nav-run") as unknown as HTMLButtonElement).disabled = false;
  if (following) void renderRun(update);
  if (isFinished(update) && wasRunning) {
    if (update.balance_after !== null) setQuota(update.balance_after);
    else void loadQuota();
    void loadProjects().then(renderProjects, () => {});
  }
  renderColab();
}

setInterval(() => {
  const time = document.querySelector<HTMLElement>('#steps .time:not([data-step=""])');
  if (shown && time) time.textContent = stepTime(shown, time.dataset.step as Step);
}, 1000);

void listen<Update>("run", ({ payload }) => onRun(payload));
$("cancel").onclick = () => run(async () => {
  $("cancel").hidden = true;
  await invoke("cancel_run");
});
$("retry").onclick = () => run(() => invoke("retry_run", { jobId: shown!.job_id }));
$("open-result").onclick = () => run(() => invoke("open_result", { jobId: shown!.job_id }));
$("open-colab-left").onclick = () => run(() => openUrl(COLAB_URL));

// ---------- Tautan dan laporan ----------

document.addEventListener("click", (event) => {
  const link = (event.target as Element).closest<HTMLAnchorElement>("a[href^='https:']");
  if (!link) return;
  event.preventDefault();
  void run(() => openUrl(link.href));
});
document.querySelectorAll<HTMLButtonElement>("button[data-url]").forEach((button) => {
  button.onclick = () => run(() => openUrl(button.dataset.url!));
});
$("read-privacy").onclick = () => {
  show("about");
  $("privacy").scrollIntoView();
};

/** Path di pesan kesalahan bisa memuat nama pengguna Windows. */
const withoutPaths = (text: string) => text.replace(/(?:[A-Za-z]:|\\)[\\/][^\n"'<>|:]*/g, "<path>");
async function reportText() {
  // Windows 11 dan 10 sama-sama menyebut diri "Windows NT 10.0"; hanya data ini yang membedakannya.
  const agent = (navigator as unknown as { userAgentData?: { getHighEntropyValues(keys: string[]): Promise<{ platform: string; platformVersion: string }> } }).userAgentData;
  const system = await agent?.getHighEntropyValues(["platformVersion"]).catch(() => undefined);
  const major = Number(system?.platformVersion?.split(".")[0]);
  const os = !system ? "tidak diketahui" : system.platform === "Windows" ? `Windows ${major >= 13 ? 11 : 10} (${system.platformVersion})` : system.platform;
  const last = current?.error ? current : projects.find((p) => p.run?.error)?.run;
  return [
    `ODM Colab Studio ${$("app-version").textContent}`,
    `Sistem: ${os}`,
    `Cara menjalankan: ${settings?.transport === "drive" ? "Google Drive" : "Langsung"}`,
    last ? `GPU: ${last.gpu ?? "tanpa GPU"}, diminta: ${last.gpu_requested ?? "tidak tercatat"}` : "",
    last ? `Langkah terakhir: ${last.steps.map(([step]) => step).filter((step) => step !== "stop" && step !== "done").pop() ?? "tidak tercatat"}` : "",
    `Kesalahan terakhir: ${last?.error ? withoutPaths(last.error) : "tidak ada"}`,
  ].filter(Boolean).join("\n");
}
$("report").onclick = () => run(async () => {
  $("report-text").value = await reportText();
  $("report-status").textContent = "";
  $<HTMLDialogElement>("report-dialog").showModal();
});
$("report-copy").onclick = async () => {
  try {
    await navigator.clipboard.writeText($("report-text").value);
    $("report-status").textContent = "Tersalin.";
  } catch {
    $("report-text").select();
    $("report-status").textContent = "Tidak bisa menyalin otomatis. Tekan Ctrl+C.";
  }
};
$("report-close").onclick = () => $<HTMLDialogElement>("report-dialog").close();

// ---------- Mulai ----------

void getVersion().then((version) => { $("app-version").textContent = version; });
fillCrs();
renderScan();
updateCreate();
void run(async () => {
  settings = await invoke<Settings | null>("load_settings");
  if (!settings) {
    setRadio("mode", "cepat");
    renderColab();
    openSettings();
    await checkColab();
    return;
  }
  $("drive-dir").value = settings.jobs_dir ?? "";
  $("workspace-dir").value = settings.workspace_dir;
  setRadio("plan", settings.plan);
  setRadio("transport", settings.transport);
  setRadio("mode", plan() === "pro" ? "lengkap" : "cepat");
  renderPlan();
  void loadHistory().catch(() => {});
  void loadQuota();
  const active = await invoke<Update | null>("current_run");
  if (active) {
    onRun(active);
    await showRun(active);
  } else {
    await openProjects();
  }
});
