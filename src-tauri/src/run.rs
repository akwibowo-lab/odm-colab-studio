//! Satu job dari awal sampai akhir di Colab: runtime, unggah, proses, unduh, hentikan runtime.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::Result;
use crate::colab::{self, CANCELLED, Cli, QUICK, SLOW, TOO_SLOW, Usage};
use crate::job;
use crate::settings::Plan;

const PART_BYTES: u64 = 16 << 20;
const PARALLEL: usize = 4;
const RETRIES: usize = 4;
/// Pembacaan status yang gagal berturut-turut sebelum runtime dianggap hilang (sekitar 15 menit).
/// Dihitung per percobaan, bukan per waktu, agar PC yang baru bangun dari sleep bisa menyambung lagi.
const MAX_MISSED: u32 = 90;
/// Pembacaan yang habis waktu berlangsung sekitar 2 menit, jadi dihitung sebanyak ini.
const MISSED_SLOW: u32 = 12;
const NOTEBOOK: &str = include_str!("../../worker/odm_colab_worker.ipynb");
/// Baris jawaban dari kode di runtime, supaya pesan CLI lain di stdout tidak ikut terbaca.
const ANSWER: &str = "ODM-JAWABAN:";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Phase {
    /// Runtime dinyalakan dan foto diunggah. Jika terputus di sini, diulang dari awal.
    Upload,
    /// Worker sudah berjalan di Colab. Bisa disambung lagi.
    Process,
    Download,
    Completed,
    Failed,
    Cancelled,
}

/// Tersimpan di `run.json` pada folder proyek.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Run {
    pub job_id: String,
    pub session: String,
    pub gpu: Option<String>,
    pub phase: Phase,
    pub started_at: i64,
    pub error: Option<String>,
    /// Runtime mungkin masih menyala dan memakai compute unit.
    #[serde(default)]
    pub runtime_left_on: bool,
    /// Waktu mulai tiap langkah (ms), berurutan. Langkah terakhir selalu "done".
    #[serde(default)]
    pub steps: Vec<(String, i64)>,
    /// GPU yang diminta. Berbeda dari `gpu` jika Google tidak memberikannya.
    #[serde(default)]
    pub gpu_requested: Option<String>,
    /// Saldo compute unit sebelum dan sesudah job, jika bisa dibaca.
    #[serde(default)]
    pub balance_before: Option<f64>,
    #[serde(default)]
    pub balance_after: Option<f64>,
}

impl Run {
    pub fn new(job_id: String, session: String, gpu: Option<String>, started_at: i64) -> Self {
        Run {
            job_id,
            session,
            gpu_requested: gpu.clone(),
            gpu,
            phase: Phase::Upload,
            started_at,
            error: None,
            runtime_left_on: false,
            steps: Vec::new(),
            balance_before: None,
            balance_after: None,
        }
    }

    /// Ulangi dari awal, dengan GPU untuk paket saat ini: kuota bisa berubah sejak percobaan sebelumnya.
    pub fn restart(self, plan: Plan, started_at: i64) -> Self {
        let gpu = self.gpu_requested.or(self.gpu).map(|_| plan.gpu().into());
        Run::new(self.job_id, self.session, gpu, started_at)
    }

    pub fn got_other_gpu(&self) -> bool {
        self.gpu_requested.is_some() && self.gpu != self.gpu_requested
    }

    /// Catat awal langkah. Langkah yang disambung lagi tidak dicatat dua kali.
    fn mark(&mut self, step: &str) {
        if !self.steps.iter().any(|(s, _)| s == step) {
            self.steps.push((step.into(), chrono::Local::now().timestamp_millis()));
        }
    }
}

/// Keadaan yang ditampilkan di layar Proses.
#[derive(Clone, Debug, Serialize)]
pub struct Update {
    #[serde(flatten)]
    pub run: Run,
    pub step: &'static str,
    pub done: u64,
    pub total: u64,
    /// Tahap ODM, saat `step` = "process".
    pub stage: Option<String>,
    /// Keadaan runtime, selama worker berjalan.
    pub live: Option<Live>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Live {
    /// RAM kosong dan total, dalam GB.
    pub ram: (f64, f64),
    /// Beberapa baris log terakhir.
    pub log: String,
}

#[derive(Deserialize)]
struct Status {
    state: String,
    #[serde(default)]
    stage: String,
    #[serde(default)]
    progress: u64,
    error: Option<String>,
    #[serde(default)]
    files: BTreeMap<String, ResultFile>,
}

/// Jawaban satu pembacaan status.
#[derive(Deserialize)]
struct Report {
    status: String,
    ended: bool,
    ram: (f64, f64),
    log: String,
}

#[derive(Deserialize)]
struct ResultFile {
    sha256: String,
}

pub fn load(project_dir: &Path) -> Option<Run> {
    serde_json::from_slice(&fs::read(project_dir.join("run.json")).ok()?).ok()
}

/// Proyek terbaru di folder kerja yang prosesnya belum selesai.
pub fn unfinished(workspace: &Path) -> Option<Run> {
    let runs = fs::read_dir(workspace).ok()?.flatten().filter_map(|e| load(&e.path()));
    runs.filter(|r| matches!(r.phase, Phase::Upload | Phase::Process | Phase::Download)).max_by_key(|r| r.started_at)
}

pub fn result_dir(project_dir: &Path) -> PathBuf {
    project_dir.join("hasil")
}

pub struct Runner<'a> {
    pub cli: &'a Cli,
    pub project_dir: &'a Path,
    pub cancel: &'a AtomicBool,
    pub on_update: &'a (dyn Fn(Update) + Sync),
    /// Setiap saldo yang terbaca, untuk riwayat kuota.
    pub on_usage: &'a (dyn Fn(Usage) + Sync),
    /// Jeda setelah pembacaan status gagal.
    pub poll: Duration,
    /// Lama satu pembacaan status menunggu perubahan di dalam runtime.
    pub watch: Duration,
    /// Tambahan waktu untuk jawabannya sampai, sebelum pembacaan diulang.
    pub patience: Duration,
}

impl Runner<'_> {
    /// Kerjakan atau sambung job, lalu selalu hentikan runtime. Hasil akhirnya ada di `Run::phase`.
    pub fn run(&self, mut run: Run) -> Run {
        let result = self.steps(&mut run);
        (run.phase, run.error) = match result {
            Ok(()) => (Phase::Completed, None),
            Err(e) if e == CANCELLED => (Phase::Cancelled, None),
            Err(e) => (Phase::Failed, Some(e)),
        };
        run.mark("stop");
        self.update(&run, "stop", 0, 0, None);
        run.runtime_left_on = !self.stop_runtime(&run.session);
        run.balance_after = run.balance_before.and_then(|_| self.balance());
        run.mark("done");
        if let Err(e) = self.save(&run) {
            run.error.get_or_insert(e);
        }
        if run.phase == Phase::Completed {
            fs::remove_file(self.project_dir.join("input.zip")).ok(); // bisa dibuat ulang dari foto asli
        }
        fs::remove_dir_all(self.parts_dir()).ok();
        self.update(&run, "done", 0, 0, None);
        run
    }

    /// Unggahan yang terputus karena aplikasi ditutup: matikan runtime, lalu tawarkan ulang.
    pub fn abandon(&self, mut run: Run) -> Run {
        run.phase = Phase::Failed;
        run.error = Some("Unggahan terputus karena aplikasi ditutup.".into());
        run.runtime_left_on = !self.stop_runtime(&run.session);
        run.mark("done");
        self.save(&run).ok();
        self.update(&run, "done", 0, 0, None);
        run
    }

    fn steps(&self, run: &mut Run) -> Result<()> {
        if run.phase == Phase::Upload {
            run.mark("runtime");
            self.save(run)?;
            // Sisa percobaan sebelumnya, jika ada.
            self.cli.run(&["stop", "-s", &run.session], self.cancel).ok();
            run.balance_before = self.balance();
            self.start_runtime(run)?;
            run.mark("upload");
            self.upload(run)?;
            run.mark("install");
            self.start_worker(run)?;
            run.phase = Phase::Process;
            self.save(run)?;
        }
        if run.phase == Phase::Process {
            self.wait_for_worker(run)?;
            run.phase = Phase::Download;
            run.mark("download");
            self.save(run)?;
        }
        self.download(run)
    }

    /// Hanya informasi: jika tidak bisa dibaca, job tetap berjalan.
    fn balance(&self) -> Option<f64> {
        let usage = self.cli.usage().ok()?;
        (self.on_usage)(usage);
        Some(usage.balance)
    }

    fn start_runtime(&self, run: &mut Run) -> Result<()> {
        self.update(run, "runtime", 0, 0, None);
        let mut started = self.new_runtime(run);
        // L4 sering habis di Google; T4 lebih lambat, tetapi hampir selalu ada.
        if run.gpu.as_deref() == Some("L4") && started.as_ref().is_err_and(|e| gpu_unavailable(e)) {
            run.gpu = Some("T4".into());
            self.save(run)?;
            started = self.new_runtime(run);
        }
        started.map_err(|e| describe("Runtime Colab tidak bisa dinyalakan", e))?;
        let code = "import os\nfor d in ('masuk', 'keluar', 'jobs'):\n    os.makedirs('/content/' + d, exist_ok=True)\n";
        self.retry(|| self.cli.exec(&run.session, code, self.cancel, QUICK)).map(drop)
    }

    fn new_runtime(&self, run: &Run) -> Result<String> {
        let mut args = vec!["new", "-s", &run.session];
        if let Some(gpu) = &run.gpu {
            args.extend(["--gpu", gpu]);
        }
        self.cli.run(&args, self.cancel)
    }

    fn upload(&self, run: &Run) -> Result<()> {
        let package = self.project_dir.join("input.zip");
        let size = fs::metadata(&package).map_err(|e| format!("Paket foto tidak ditemukan: {e}"))?.len();
        let parts: Vec<u64> = (0..size.div_ceil(PART_BYTES)).map(|i| PART_BYTES.min(size - i * PART_BYTES)).collect();
        self.transfer(run, "upload", &parts, |i, local| {
            let mut file = File::open(&package)?;
            file.seek(SeekFrom::Start(i as u64 * PART_BYTES))?;
            io::copy(&mut file.take(PART_BYTES), &mut File::create(local)?)?;
            let remote = format!("content/masuk/{i:05}");
            self.cli
                .run(&["upload", "-s", &run.session, &local.to_string_lossy(), &remote], self.cancel)
                .map(drop)
                .map_err(io::Error::other)
        })?;

        let job = fs::read_to_string(self.project_dir.join("job.json")).map_err(|e| e.to_string())?;
        let code = format!(
            r#"
import glob, os, shutil
d = "/content/jobs/{id}"
os.makedirs(d, exist_ok=True)
parts = sorted(glob.glob("/content/masuk/*"))
target = d + "/input.zip"
if not os.path.exists(target) or os.path.getsize(target) != {size}:  # aman diulang jika jawaban tidak sampai
    with open(target, "wb") as out:
        for p in parts:
            with open(p, "rb") as f:
                shutil.copyfileobj(f, out)
with open(d + "/job.json", "w") as f:
    f.write({job})
if os.path.getsize(target) == {size}:
    for p in parts:
        os.remove(p)
print("{ANSWER}", os.path.getsize(target))
"#,
            id = run.job_id,
            // JSON string juga literal Python yang sah.
            job = serde_json::to_string(&job).map_err(|e| e.to_string())?,
        );
        let received = self.retry(|| self.ask(run, &code, SLOW))?;
        if received != size.to_string() {
            return Err("Foto yang diterima Colab tidak lengkap. Coba lagi.".into());
        }
        Ok(())
    }

    /// Worker berjalan sebagai proses terpisah di runtime, sehingga koneksi ke kernel bebas dipakai memantau.
    fn start_worker(&self, run: &Run) -> Result<()> {
        let script = self.project_dir.join("worker.py");
        fs::write(&script, worker_script()?).map_err(|e| e.to_string())?;
        let upload = ["upload", "-s", &run.session, &script.to_string_lossy(), "content/worker.py"];
        self.retry(|| self.cli.run(&upload, self.cancel))?;
        // Aman diulang: worker kedua tidak dijalankan jika jawaban pertama hilang di jalan.
        let code = r#"
import os, subprocess, sys
if not os.path.exists("/content/worker.log"):
    log = open("/content/worker.log", "w")
    subprocess.Popen(
        ["bash", "-c", '"$0" /content/worker.py; echo $? > /content/worker.exit', sys.executable],
        env={**os.environ, "ODM_JOBS_DIR": "/content/jobs", "PYTHONUNBUFFERED": "1"},
        stdin=subprocess.DEVNULL, stdout=log, stderr=log, start_new_session=True)
"#;
        self.retry(|| self.cli.exec(&run.session, code, self.cancel, QUICK)).map(drop)
    }

    /// Runtime yang tidak menjalankan kode bisa dihentikan Colab walau worker masih bekerja. Karena itu
    /// setiap pembacaan menunggu perubahan di dalam runtime, dan pembacaan berikutnya langsung menyusul.
    fn wait_for_worker(&self, run: &mut Run) -> Result<()> {
        // Job yang disambung lagi bisa sudah melewati pemasangan.
        let installed = run.steps.iter().any(|(s, _)| s == "process");
        self.update(run, if installed { "process" } else { "install" }, 0, 0, None);
        let mut watch = File::options()
            .create(true)
            .append(true)
            .open(self.project_dir.join("pantauan.log"))
            .map_err(|e| e.to_string())?;
        let (mut missed, mut last) = (0, String::new());
        loop {
            let code = format!(
                r#"
import json, os, time
def read(path):
    try:
        with open(path) as f:
            return f.read()
    except OSError:
        return ""
end = time.time() + {wait}
while True:
    status, ended = read("/content/jobs/{id}/status.json"), read("/content/worker.exit")
    try:
        now = json.loads(status)
        key, busy = f"{{now.get('stage')}} {{now.get('progress')}}", now["state"] == "running"
    except (ValueError, KeyError):  # belum ada, atau sedang ditulis worker
        key, status, busy = "", "", True
    if key != {last:?} or not busy or ended or time.time() > end:
        break
    time.sleep(1)
memory = dict(line.split(":") for line in read("/proc/meminfo").splitlines())
ram = [round(int(memory[k].split()[0]) / 1e6, 1) for k in ("MemAvailable", "MemTotal")]
print("{ANSWER}", json.dumps(dict(status=status, ended=bool(ended), ram=ram, log=read("/content/worker.log")[-2000:])))
"#,
                wait = self.watch.as_secs(),
                id = run.job_id,
            );
            let answer = self.ask(run, &code, self.watch + self.patience);
            if self.cancel.load(Ordering::Relaxed) {
                return Err(CANCELLED.into());
            }
            let report: Report = match answer.and_then(|a| serde_json::from_str(&a).map_err(|e| e.to_string())) {
                Ok(report) => report,
                Err(e) if missed >= MAX_MISSED || e.contains("[colab] Session '") => {
                    return Err("Runtime Colab sudah tidak ada. Mungkin dihentikan oleh Google.".into());
                }
                // Internet bisa putus sebentar.
                Err(e) => {
                    missed += if e == TOO_SLOW { MISSED_SLOW } else { 1 };
                    self.pause(self.poll)?;
                    continue;
                }
            };
            missed = 0;
            fs::write(self.project_dir.join("colab.log"), &report.log).ok();
            let status = serde_json::from_str::<Status>(&report.status).ok();
            if let Some(status) = &status {
                last = format!("{} {}", status.stage, status.progress);
            }
            let time = chrono::Local::now().format("%H:%M:%S");
            writeln!(watch, "{time} {last} | RAM kosong {} dari {} GB", report.ram.0, report.ram.1).ok();
            let live = Live { ram: report.ram, log: plain(&colab::last_lines(&report.log, 4)) };
            match status {
                Some(status) if status.state == "completed" => {
                    return fs::write(self.project_dir.join("status.json"), &report.status).map_err(|e| e.to_string());
                }
                Some(status) if status.state == "failed" => {
                    return Err(format!("ODM gagal: {}", status.error.unwrap_or_default()));
                }
                status if report.ended => {
                    let what = if status.is_some() { "Proses di Colab berhenti" } else { "ODM tidak bisa dipasang di Colab" };
                    return Err(format!("{what}:\n{}", colab::last_lines(&report.log, 6)));
                }
                Some(status) => {
                    if !run.steps.iter().any(|(s, _)| s == "process") {
                        run.mark("process");
                        self.save(run)?;
                    }
                    let (done, stage, live) = (status.progress, Some(status.stage), Some(live));
                    (self.on_update)(Update { run: run.clone(), step: "process", done, total: 100, stage, live });
                }
                None => {
                    let live = Some(live);
                    (self.on_update)(Update { run: run.clone(), step: "install", done: 0, total: 0, stage: None, live });
                }
            }
        }
    }

    fn download(&self, run: &Run) -> Result<()> {
        self.update(run, "download", 0, 0, None);
        let code = format!(
            r#"
import glob, json, os
for p in glob.glob("/content/keluar/*"):
    os.remove(p)
parts = []
d = "/content/jobs/{id}"
paths = [os.path.join(d, "result", n) for n in sorted(os.listdir(d + "/result"))] + [d + "/log.txt"]
for path in paths:
    with open(path, "rb") as f:
        while chunk := f.read({PART_BYTES}):
            with open(f"/content/keluar/{{len(parts):05d}}", "wb") as out:
                out.write(chunk)
            parts.append([os.path.basename(path), len(chunk)])
print("{ANSWER}", json.dumps(parts))
"#,
            id = run.job_id
        );
        let answer = self.retry(|| self.ask(run, &code, SLOW))?;
        let parts: Vec<(String, u64)> = serde_json::from_str(&answer).map_err(|e| format!("Daftar hasil rusak: {e}"))?;
        let sizes: Vec<u64> = parts.iter().map(|p| p.1).collect();
        self.transfer(run, "download", &sizes, |i, local| {
            let remote = format!("content/keluar/{i:05}");
            self.cli
                .run(&["download", "-s", &run.session, &remote, &local.to_string_lossy()], self.cancel)
                .map_err(io::Error::other)?;
            if fs::metadata(local)?.len() != sizes[i] {
                return Err(io::Error::other("bagian hasil tidak utuh"));
            }
            fs::rename(local, local.with_extension("ok"))
        })?;

        let dir = result_dir(self.project_dir);
        self.join_parts(&parts, &dir).map_err(|e| format!("Hasil tidak bisa disimpan: {e}"))?;
        for (name, file) in read_status(&self.project_dir.join("status.json"))?.files {
            if job::sha256(&dir.join(&name)).map_err(|e| e.to_string())? != file.sha256 {
                return Err(format!("{name} rusak saat diunduh. Coba lagi."));
            }
        }
        Ok(())
    }

    fn join_parts(&self, parts: &[(String, u64)], dir: &Path) -> io::Result<()> {
        fs::create_dir_all(dir)?;
        let mut files: BTreeMap<&str, BufWriter<File>> = BTreeMap::new();
        for (i, (name, _)) in parts.iter().enumerate() {
            // Nama berasal dari runtime; jangan biarkan menulis di luar folder hasil.
            if !name.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)) || name.starts_with('.') {
                return Err(io::Error::other(format!("nama file tidak dikenal: {name}")));
            }
            if !files.contains_key(name.as_str()) {
                files.insert(name, BufWriter::new(File::create(dir.join(name))?));
            }
            let file = files.get_mut(name.as_str()).expect("baru dibuat");
            io::copy(&mut File::open(self.parts_dir().join(format!("{i:05}.ok")))?, file)?;
        }
        files.into_values().try_for_each(|mut f| f.flush())
    }

    /// Kirim atau ambil semua bagian secara paralel; tiap bagian diulang jika koneksi terganggu.
    fn transfer(
        &self,
        run: &Run,
        step: &'static str,
        sizes: &[u64],
        one: impl Fn(usize, &Path) -> io::Result<()> + Sync,
    ) -> Result<()> {
        let dir = self.parts_dir();
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).map_err(|e| format!("Folder kerja tidak bisa ditulis: {e}"))?;
        let total = sizes.iter().sum();
        let (next, done, failure) = (AtomicUsize::new(0), Mutex::new(0), Mutex::new(None));
        self.update(run, step, 0, total, None);
        thread::scope(|scope| {
            for _ in 0..PARALLEL.min(sizes.len()) {
                scope.spawn(|| {
                    while failure.lock().unwrap().is_none() {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        let Some(size) = sizes.get(i) else { break };
                        let local = dir.join(format!("{i:05}"));
                        if let Err(e) = self.retry(|| one(i, &local).map_err(|e| e.to_string())) {
                            failure.lock().unwrap().get_or_insert(e);
                            break;
                        }
                        fs::remove_file(&local).ok();
                        let mut done = done.lock().unwrap();
                        *done += size;
                        self.update(run, step, *done, total, None);
                    }
                });
            }
        });
        let label = if step == "upload" { "Unggahan terputus" } else { "Unduhan terputus" };
        failure.into_inner().unwrap().map_or(Ok(()), |e| Err(describe(label, e)))
    }

    /// `true` jika runtime dipastikan mati.
    fn stop_runtime(&self, session: &str) -> bool {
        let never = AtomicBool::new(false); // pembatalan pun harus sampai menghentikan runtime
        for attempt in 0..RETRIES {
            match self.cli.run(&["stop", "-s", session], &never) {
                Ok(_) => return true,
                Err(e) if e.contains("not found") => return true,
                Err(_) => thread::sleep(self.poll * attempt as u32 / 4),
            }
        }
        false
    }

    fn ask(&self, run: &Run, code: &str, limit: Duration) -> Result<String> {
        let output = self.cli.exec(&run.session, code, self.cancel, limit)?;
        let answer = output.lines().rev().find_map(|l| l.trim().strip_prefix(ANSWER));
        answer.map(|a| a.trim().to_string()).ok_or_else(|| "Colab tidak menjawab dengan benar.".into())
    }

    fn retry<T>(&self, action: impl Fn() -> Result<T>) -> Result<T> {
        let mut attempt = 1;
        loop {
            match action() {
                Err(e) if e != CANCELLED && attempt < RETRIES => {
                    self.pause(self.poll * attempt as u32 / 4)?;
                    attempt += 1;
                }
                result => return result,
            }
        }
    }

    fn pause(&self, duration: Duration) -> Result<()> {
        let until = Instant::now() + duration;
        while Instant::now() < until {
            if self.cancel.load(Ordering::Relaxed) {
                return Err(CANCELLED.into());
            }
            thread::sleep(Duration::from_millis(100).min(duration));
        }
        Ok(())
    }

    fn parts_dir(&self) -> PathBuf {
        self.project_dir.join(".bagian")
    }

    fn save(&self, run: &Run) -> Result<()> {
        let json = serde_json::to_vec_pretty(run).map_err(|e| e.to_string())?;
        let path = self.project_dir.join("run.json");
        let temp = path.with_extension("baru");
        fs::write(&temp, json).and_then(|()| fs::rename(temp, path)).map_err(|e| format!("Folder kerja tidak bisa ditulis: {e}"))
    }

    fn update(&self, run: &Run, step: &'static str, done: u64, total: u64, stage: Option<String>) {
        (self.on_update)(Update { run: run.clone(), step, done, total, stage, live: None });
    }
}

/// Pesan dari Colab CLI saat jenis GPU habis atau tidak diizinkan untuk akun ini.
fn gpu_unavailable(error: &str) -> bool {
    error.contains("temporarily unavailable") || error.contains("Backend rejected accelerator")
}

fn describe(label: &str, error: String) -> String {
    if error == CANCELLED { error } else { format!("{label}:\n{error}") }
}

/// Buang kode warna terminal (ANSI) dari log.
fn plain(text: &str) -> String {
    let mut parts = text.split('\u{1b}');
    let mut out = parts.next().unwrap_or_default().to_string();
    for part in parts {
        out += part.split_once('m').filter(|(code, _)| code.starts_with('[')).map_or(part, |(_, rest)| rest);
    }
    out
}

fn read_status(path: &Path) -> Result<Status> {
    serde_json::from_slice(&fs::read(path).map_err(|e| e.to_string())?).map_err(|e| e.to_string())
}

/// Semua sel kode notebook digabung menjadi satu eksekusi: jika dikirim per sel, sel berikutnya
/// tidak pernah berjalan bila koneksi putus di tengah.
fn worker_script() -> Result<String> {
    let notebook: Value = serde_json::from_str(NOTEBOOK).map_err(|e| e.to_string())?;
    let cells = notebook["cells"].as_array().into_iter().flatten().filter(|c| c["cell_type"] == "code");
    let sources = cells.map(|c| match &c["source"] {
        Value::Array(lines) => lines.iter().filter_map(Value::as_str).collect(),
        source => source.as_str().unwrap_or_default().to_string(),
    });
    Ok(sources.collect::<Vec<_>>().join("\n\n"))
}

// Tiruan CLI adalah skrip Python yang dijalankan langsung, jadi tes ini hanya untuk Linux dan macOS.
#[cfg(all(test, unix))]
mod tests {
    use super::*;

    struct Fixture {
        tmp: tempfile::TempDir,
        cli: Cli,
        project: PathBuf,
        cancel: AtomicBool,
        updates: Mutex<Vec<Update>>,
        balances: Mutex<Vec<f64>>,
    }

    fn fixture(mode: &str) -> Fixture {
        let tmp = tempfile::tempdir().unwrap();
        let project = tmp.path().join("job-1");
        fs::create_dir(&project).unwrap();
        fs::write(tmp.path().join("mode"), mode).unwrap();
        fs::write(project.join("input.zip"), vec![7; (PART_BYTES * 5 / 2) as usize]).unwrap();
        fs::write(project.join("job.json"), r#"{"job_id": "job-1", "target_crs": null, "teks": "\"é\""}"#).unwrap();
        let exe = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/colab_tiruan.py");
        let cli = Cli::for_test(exe, tmp.path().join("sessions.json"));
        Fixture { tmp, cli, project, cancel: AtomicBool::new(false), updates: Mutex::default(), balances: Mutex::default() }
    }

    impl Fixture {
        fn first(&self) -> Run {
            Run::new("job-1".into(), "odm-1".into(), Some("L4".into()), 1)
        }

        fn run(&self, run: Run, on_update: &(dyn Fn(&Update) + Sync)) -> Run {
            let on_update = |u: Update| {
                on_update(&u);
                self.updates.lock().unwrap().push(u);
            };
            let (poll, watch, patience) = (Duration::from_millis(50), Duration::from_secs(1), Duration::from_secs(4));
            let on_usage = |u: Usage| self.balances.lock().unwrap().push(u.balance);
            Runner { cli: &self.cli, project_dir: &self.project, cancel: &self.cancel, on_update: &on_update, on_usage: &on_usage, poll, watch, patience }
                .run(run)
        }

        fn runtime_on(&self) -> bool {
            self.tmp.path().join("vm").exists()
        }

        fn assert_results(&self) {
            let names: Vec<_> = fs::read_dir(result_dir(&self.project)).unwrap().flatten().map(|e| e.file_name()).collect();
            assert_eq!(names.len(), 3, "{names:?}");
            assert_eq!(fs::metadata(result_dir(&self.project).join("orthophoto.tif")).unwrap().len(), 20 << 20);
            assert!(!self.project.join("input.zip").exists() && !self.parts_left());
            assert!(!self.runtime_on());
        }

        fn parts_left(&self) -> bool {
            self.project.join(".bagian").exists()
        }
    }

    #[test]
    fn completes_despite_network_trouble() {
        let f = fixture("unggah-putus jawaban-hilang");
        let run = f.run(f.first(), &|_| {});
        assert_eq!((run.phase, run.error, run.runtime_left_on), (Phase::Completed, None, false));
        f.assert_results();
        assert_eq!((run.balance_before, run.balance_after), (Some(98.5), Some(96.25)));
        assert_eq!(*f.balances.lock().unwrap(), [98.5, 96.25]);
        let updates = f.updates.lock().unwrap();
        for step in ["upload", "download"] {
            let done: Vec<_> = updates.iter().filter(|u| u.step == step && u.total > 0).map(|u| (u.done, u.total)).collect();
            assert!(done.len() >= 3 && done.is_sorted(), "{done:?}");
            assert_eq!((done[0].0, done.last().unwrap().0), (0, done[0].1));
        }
        assert!(updates.iter().any(|u| u.step == "process" && u.done == 15 && u.stage.as_deref() == Some("opensfm")));
        assert!(updates.iter().any(|u| u.live.as_ref().is_some_and(|l| l.ram.1 > 0.0)));
        assert!(unfinished(f.tmp.path()).is_none());
        let steps: Vec<_> = load(&f.project).unwrap().steps;
        let names: Vec<_> = steps.iter().map(|(s, _)| s.as_str()).collect();
        assert_eq!(names, ["runtime", "upload", "install", "process", "download", "stop", "done"]);
        assert!(steps.is_sorted_by_key(|(_, at)| *at));
    }

    #[test]
    fn asks_again_when_answer_never_comes() {
        let f = fixture("macet");
        let started = Instant::now();
        let run = f.run(f.first(), &|_| {});
        assert_eq!((run.phase, run.error), (Phase::Completed, None));
        assert!(f.tmp.path().join("sudah-macet").exists() && started.elapsed() < Duration::from_secs(40));
        f.assert_results();
    }

    #[test]
    fn gives_up_when_colab_never_answers() {
        let f = fixture("macet-terus");
        let run = f.run(f.first(), &|_| {});
        assert_eq!(run.phase, Phase::Failed);
        assert!(!f.runtime_on() && !run.runtime_left_on);
    }

    #[test]
    fn resumes_running_job() {
        let f = fixture("");
        // Tiru aplikasi yang ditutup saat worker berjalan.
        fs::create_dir_all(f.tmp.path().join("vm/content/jobs/job-1")).unwrap();
        fs::create_dir_all(f.tmp.path().join("vm/content/keluar")).unwrap();
        let update = |_| {};
        Runner {
            cli: &f.cli,
            project_dir: &f.project,
            cancel: &f.cancel,
            on_update: &update,
            on_usage: &|_| {},
            poll: Duration::ZERO,
            watch: Duration::ZERO,
            patience: Duration::ZERO,
        }
        .start_worker(&f.first())
        .unwrap();
        let run = Run { phase: Phase::Process, ..f.first() };
        fs::write(f.project.join("run.json"), serde_json::to_vec(&run).unwrap()).unwrap();
        let found = unfinished(f.tmp.path()).unwrap();
        assert_eq!(f.run(found, &|_| {}).phase, Phase::Completed);
        f.assert_results();
    }

    #[test]
    fn failures_stop_runtime_and_explain() {
        for (mode, message) in [
            ("odm-gagal", "ODM gagal: foto kurang"),
            ("pasang-gagal", "udocker: pull gagal"),
            ("mati", "Proses di Colab berhenti:\nKilled"),
            ("tanpa-gpu", "Backend rejected accelerator 'T4'"),
        ] {
            let f = fixture(mode);
            let run = f.run(f.first(), &|_| {});
            assert_eq!(run.phase, Phase::Failed, "{mode}");
            assert!(run.error.unwrap().contains(message), "{mode}");
            assert!(!f.runtime_on() && !run.runtime_left_on);
            assert!(f.project.join("input.zip").exists(), "foto harus tetap ada agar bisa dicoba lagi");
        }
    }

    #[test]
    fn falls_back_to_t4() {
        let f = fixture("l4-habis");
        let run = f.run(f.first(), &|_| {});
        assert_eq!((run.phase, run.gpu.as_deref()), (Phase::Completed, Some("T4")));
        assert!(run.got_other_gpu());
        let again = run.clone().restart(Plan::Pro, 2);
        assert_eq!(again.gpu.as_deref(), Some("L4"));
        assert!(!again.got_other_gpu());
        assert_eq!(run.restart(Plan::Free, 2).gpu.as_deref(), Some("T4"));
    }

    #[test]
    fn cancel_and_lost_runtime() {
        let f = fixture("lama");
        let run = f.run(f.first(), &|u| {
            if u.step == "process" {
                f.cancel.store(true, Ordering::Relaxed);
            }
        });
        assert_eq!(run.phase, Phase::Cancelled);
        assert!(!f.runtime_on());

        let f = fixture("lama");
        let run = f.run(f.first(), &|u| {
            if u.step == "process" {
                fs::remove_dir_all(f.tmp.path().join("vm")).ok();
            }
        });
        assert!(run.error.unwrap().contains("sudah tidak ada"));
    }

    #[test]
    fn restart_forgets_old_attempt() {
        let mut run = fixture("").first();
        (run.phase, run.error, run.runtime_left_on) = (Phase::Failed, Some("x".into()), true);
        run.mark("runtime");
        run.mark("runtime");
        assert_eq!(run.steps.len(), 1);
        let run = run.restart(Plan::Pro, 9);
        assert_eq!((run.phase, run.error, run.started_at, run.steps.len()), (Phase::Upload, None, 9, 0));
    }

    #[test]
    fn log_has_no_color_codes() {
        assert_eq!(plain("\u{1b}[39m[INFO]\u{1b}[0m siap"), "[INFO] siap");
    }

    #[test]
    fn old_run_files_still_load() {
        let old = r#"{"job_id":"a","session":"s","gpu":null,"phase":"completed","started_at":1,"error":null}"#;
        assert!(serde_json::from_str::<Run>(old).unwrap().steps.is_empty());
    }

    #[test]
    fn login_passes_code() {
        let f = fixture("");
        assert!(!f.cli.logged_in());
        let (url, login) = f.cli.start_login().unwrap();
        assert_eq!(url, "https://accounts.google.com/o/oauth2/auth?x=1");
        assert!(login.finish("salah").is_err());
        f.cli.start_login().unwrap().1.finish(" 4/kode\n").unwrap();
        assert!(f.cli.logged_in());
        assert_eq!(f.cli.account().as_deref(), Some("nama@contoh.id"));
    }
}
