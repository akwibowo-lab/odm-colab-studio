//! Riwayat kuota: setiap saldo yang dibaca dan setiap job yang selesai, tersimpan di komputer ini saja.

use std::collections::BTreeMap;
use std::fs;
use std::io::{ErrorKind, Write};
use std::path::Path;

use chrono::{Local, TimeZone};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::Result;
use crate::projects::Project;
use crate::run::{Phase, Run};

const HOUR: f64 = 3_600_000.0;
/// Batas wajar pemakaian job, dalam unit per jam. Sedikit di atas perkiraan tertinggi untuk L4.
const MAX_RATE: f64 = 6.0;
/// Saldo dari Google bisa baru berkurang beberapa saat setelah Colab dimatikan.
const LATE: i64 = 15 * 60_000;
/// Satu sesi Colab umumnya paling lama 12 jam.
const LONGEST: i64 = 12 * 3_600_000;
const TOLERANCE: f64 = 0.5;

/// Satu baris di file riwayat. File hanya ditambah, tidak pernah ditulis ulang.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Entry {
    Reading(Reading),
    Job(Job),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Reading {
    pub at: i64,
    pub balance: f64,
    /// Dari `account_code`. `None` jika akunnya tidak diketahui.
    pub account: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Job {
    pub job_id: String,
    pub name: String,
    pub gpu: Option<String>,
    pub phase: Phase,
    pub started_at: i64,
    /// `None` selama job masih berjalan.
    pub ended_at: Option<i64>,
    pub balance_before: Option<f64>,
    pub balance_after: Option<f64>,
    pub runtime_left_on: bool,
    pub account: Option<String>,
}

impl Job {
    pub fn new(run: &Run, name: String, account: Option<String>) -> Self {
        Job {
            job_id: run.job_id.clone(),
            name,
            gpu: run.gpu.clone(),
            phase: run.phase,
            started_at: run.started_at,
            ended_at: step(run, "done"),
            balance_before: run.balance_before,
            balance_after: run.balance_after,
            runtime_left_on: run.runtime_left_on,
            account,
        }
    }

    /// Untuk akun Free, Google selalu melaporkan 0, jadi pemakaiannya tidak diketahui.
    fn used(&self) -> Option<f64> {
        Some(self.balance_before.filter(|b| *b > 0.0)? - self.balance_after?).filter(|used| *used >= 0.0)
    }

    /// Lama job ini bisa memakai kuota di antara dua waktu, dalam jam.
    fn hours_between(&self, from: i64, to: i64) -> f64 {
        let longest = self.started_at + LONGEST;
        let end = match self.ended_at {
            Some(end) if !self.runtime_left_on => longest.min(end) + LATE,
            _ => longest,
        };
        (end.min(to) - self.started_at.max(from)).max(0) as f64 / HOUR
    }
}

fn step(run: &Run, name: &str) -> Option<i64> {
    run.steps.iter().find(|(s, _)| s == name).map(|(_, at)| *at)
}

/// Pembeda akun tanpa menyimpan emailnya.
pub fn account_code(email: &str) -> String {
    let hash = Sha256::digest(email.trim().to_lowercase().as_bytes());
    hash.iter().take(4).map(|b| format!("{b:02x}")).collect()
}

pub fn append(file: &Path, entry: &Entry) -> Result<()> {
    let line = serde_json::to_string(entry).map_err(|e| e.to_string())? + "\n";
    fs::create_dir_all(file.parent().unwrap_or(Path::new(".")))
        .and_then(|()| fs::File::options().create(true).append(true).open(file))
        .and_then(|mut f| f.write_all(line.as_bytes()))
        .map_err(|e| format!("Riwayat kuota tidak bisa disimpan: {e}"))
}

/// Baris yang rusak, misalnya karena PC mati saat menulis, dilewati.
pub fn load(file: &Path) -> Result<Vec<Entry>> {
    match fs::read(file) {
        Ok(bytes) => Ok(String::from_utf8_lossy(&bytes).lines().filter_map(|l| serde_json::from_str(l).ok()).collect()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(format!("Riwayat kuota tidak bisa dibaca: {e}")),
    }
}

#[derive(Debug, Serialize)]
pub struct History {
    /// Terbaru lebih dulu.
    pub readings: Vec<ReadingRow>,
    pub jobs: Vec<JobRow>,
    pub accounts: usize,
}

#[derive(Debug, Serialize)]
pub struct ReadingRow {
    pub at: i64,
    pub balance: f64,
    /// Nomor urut akun, mulai dari 1.
    pub account: Option<usize>,
    /// Selisih dari pembacaan sebelumnya di akun yang sama.
    pub change: Option<f64>,
    pub previous_at: Option<i64>,
    /// Berkurang lebih banyak daripada yang bisa dijelaskan job aplikasi ini.
    pub odd: bool,
    /// Job yang berjalan sejak pembacaan sebelumnya.
    pub job: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct JobRow {
    #[serde(flatten)]
    pub job: Job,
    pub account_number: Option<usize>,
    pub used: Option<f64>,
}

/// Isi awal riwayat dari `run.json` proyek. Disalin sekali, karena Coba lagi menimpa `run.json`.
pub fn import(projects: &[Project]) -> Vec<Entry> {
    let mut entries = Vec::new();
    for project in projects {
        let Some(run) = &project.run else { continue };
        for (balance, at) in [(run.balance_before, step(run, "runtime")), (run.balance_after, step(run, "done"))] {
            if let (Some(balance), Some(at)) = (balance, at) {
                entries.push(Entry::Reading(Reading { at, balance, account: None }));
            }
        }
        if step(run, "done").is_some() {
            entries.push(Entry::Job(Job::new(run, project.name.clone(), None)));
        }
    }
    entries
}

/// Gabungkan catatan dengan `run.json` proyek, yang memuat job yang masih berjalan.
pub fn history(entries: Vec<Entry>, projects: &[Project]) -> History {
    let (mut readings, mut jobs) = (Vec::new(), Vec::new());
    for entry in entries {
        match entry {
            Entry::Reading(r) => readings.push(r),
            Entry::Job(j) => jobs.push(j),
        }
    }
    for project in projects {
        let Some(run) = &project.run else { continue };
        if !jobs.iter().any(|j| j.job_id == run.job_id && j.started_at == run.started_at) {
            jobs.push(Job::new(run, project.name.clone(), None));
        }
    }
    readings.sort_by_key(|r| r.at);
    jobs.sort_by_key(|j| std::cmp::Reverse(j.started_at));

    let mut numbers: BTreeMap<String, usize> = BTreeMap::new();
    let mut last: BTreeMap<String, (i64, f64)> = BTreeMap::new();
    let mut rows = Vec::new();
    for Reading { at, balance, account } in readings {
        let mut row = ReadingRow { at, balance, account: None, change: None, previous_at: None, odd: false, job: None };
        // Saldo dari akun yang tidak diketahui tidak dibandingkan: bisa jadi akunnya berbeda.
        if let Some(code) = account {
            let next = numbers.len() + 1;
            row.account = Some(*numbers.entry(code.clone()).or_insert(next));
            if let Some((from, before)) = last.insert(code.clone(), (at, balance)) {
                let running = jobs.iter().filter(|j| j.account.as_ref().is_none_or(|a| *a == code));
                let hours = running.map(|j| (j.hours_between(from, at), j)).filter(|(h, _)| *h > 0.0).collect::<Vec<_>>();
                let allowed = hours.iter().map(|(h, _)| h * MAX_RATE).sum::<f64>() + TOLERANCE;
                row.change = Some(balance - before);
                row.previous_at = Some(from);
                row.odd = before - balance > allowed;
                row.job = hours.into_iter().max_by(|a, b| a.0.total_cmp(&b.0)).map(|(_, j)| j.name.clone());
            }
        }
        rows.push(row);
    }
    rows.reverse();
    let jobs = jobs
        .into_iter()
        .map(|job| JobRow { account_number: job.account.as_ref().and_then(|a| numbers.get(a).copied()), used: job.used(), job })
        .collect();
    History { readings: rows, jobs, accounts: numbers.len() }
}

/// Pemisah kolom dan tanda desimal mengikuti Windows, agar Excel langsung membacanya dengan benar.
pub struct Format {
    pub list: char,
    pub decimal: char,
}

pub fn csv(history: &History, format: &Format) -> String {
    let number = |n: Option<f64>| n.map(|n| format!("{n:.2}").replace('.', &format.decimal.to_string())).unwrap_or_default();
    let time = |ms: Option<i64>| ms.and_then(|ms| Local.timestamp_millis_opt(ms).single());
    let clock = |ms: Option<i64>| time(ms).map(|t| t.format("%Y-%m-%d %H:%M:%S").to_string()).unwrap_or_default();
    let zone = |ms: i64| time(Some(ms)).map(|t| t.format("UTC%:z").to_string()).unwrap_or_default();
    let account = |n: Option<usize>| n.map(|n| format!("Akun {n}")).unwrap_or_else(|| "tidak tercatat".into());
    let mut rows: Vec<(i64, [String; 13])> = Vec::new();
    for r in &history.readings {
        let note = match (r.odd, &r.job) {
            (true, None) => "berkurang di luar job aplikasi ini",
            (true, Some(_)) => "berkurang lebih banyak dari perkiraan pemakaian job",
            _ => "",
        };
        let job = r.job.clone().unwrap_or_default();
        let empty = String::new;
        let cells = [clock(Some(r.at)), zone(r.at), "saldo".into(), account(r.account), number(Some(r.balance)), number(r.change),
            note.into(), job, empty(), empty(), empty(), empty(), empty()];
        rows.push((r.at, cells));
    }
    for JobRow { job, account_number, used } in &history.jobs {
        let at = job.ended_at.unwrap_or(job.started_at);
        let minutes = job.ended_at.map(|end| (end - job.started_at) as f64 / 60_000.0);
        let phase = match job.phase {
            Phase::Completed => "selesai",
            Phase::Failed => "gagal",
            Phase::Cancelled => "dibatalkan",
            _ => "berjalan",
        };
        let cells = [clock(Some(at)), zone(at), "job".into(), account(*account_number), number(job.balance_after), String::new(),
            phase.into(), job.name.clone(), job.gpu.clone().unwrap_or_else(|| "tanpa GPU".into()), clock(Some(job.started_at)),
            clock(job.ended_at), number(minutes), number(*used)];
        rows.push((at, cells));
    }
    rows.sort_by_key(|(at, _)| *at);
    let header = ["waktu", "zona_waktu", "jenis", "akun", "saldo", "perubahan", "keterangan", "job", "gpu", "mulai", "selesai",
        "durasi_menit", "unit_terpakai"];
    let quote = |cell: &str| {
        let special = cell.contains([format.list, '"', '\n', '\r']);
        if special { format!("\"{}\"", cell.replace('"', "\"\"")) } else { cell.to_string() }
    };
    let line = |cells: &[String]| cells.iter().map(|c| quote(c)).collect::<Vec<_>>().join(&format.list.to_string()) + "\r\n";
    let mut out = String::from("\u{feff}"); // Excel mengenali UTF-8 dari sini
    out += &line(&header.map(String::from));
    rows.iter().for_each(|(_, cells)| out += &line(cells));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const MINUTE: i64 = 60_000;

    fn reading(minute: i64, balance: f64, account: Option<&str>) -> Entry {
        Entry::Reading(Reading { at: minute * MINUTE, balance, account: account.map(Into::into) })
    }

    fn job(from: i64, to: i64, account: Option<&str>) -> Job {
        Job {
            job_id: "j".into(),
            name: "Kebun; \"A\"".into(),
            gpu: Some("T4".into()),
            phase: Phase::Completed,
            started_at: from * MINUTE,
            ended_at: Some(to * MINUTE),
            balance_before: Some(100.0),
            balance_after: Some(98.5),
            runtime_left_on: false,
            account: account.map(Into::into),
        }
    }

    /// Pembacaan yang ditandai: (saldo, nama job).
    fn odd(entries: Vec<Entry>) -> Vec<(f64, bool)> {
        history(entries, &[]).readings.iter().filter(|r| r.odd).map(|r| (r.balance, r.job.is_some())).collect()
    }

    #[test]
    fn flags_only_unexplained_drops() {
        let a = Some("a");
        assert_eq!(odd(vec![reading(0, 795.8, a), reading(60, 200.0, a)]), [(200.0, false)]);
        assert_eq!(odd(vec![reading(0, 200.0, a), reading(60, 400.0, a), reading(70, 399.8, a)]), []);
        // Dijelaskan oleh job, juga jika saldonya baru berkurang setelah job berakhir.
        assert_eq!(odd(vec![reading(0, 100.0, a), reading(60, 98.5, a), Entry::Job(job(0, 60, a))]), []);
        assert_eq!(odd(vec![reading(0, 100.0, a), reading(60, 100.0, a), reading(70, 98.9, a), Entry::Job(job(0, 60, a))]), []);
        // Job sependek itu tidak mungkin menghabiskan sebanyak ini.
        assert_eq!(odd(vec![reading(0, 795.8, a), reading(60, 200.0, a), Entry::Job(job(0, 60, a))]), [(200.0, true)]);
        // Job di akun lain, atau yang sudah lama selesai, bukan penjelasan.
        assert_eq!(odd(vec![reading(0, 100.0, a), reading(60, 98.0, a), Entry::Job(job(0, 60, Some("b")))]), [(98.0, false)]);
        assert_eq!(odd(vec![reading(200, 100.0, a), reading(260, 98.0, a), Entry::Job(job(0, 60, a))]), [(98.0, false)]);
    }

    #[test]
    fn job_left_running_or_unfinished_explains_later_drops() {
        let a = Some("a");
        let readings = [reading(100, 100.0, a), reading(400, 90.0, a)];
        for change in [|j: &mut Job| j.runtime_left_on = true, |j: &mut Job| j.ended_at = None] {
            let mut job = job(0, 60, a);
            change(&mut job);
            assert_eq!(odd([&readings[..], &[Entry::Job(job)]].concat()), []);
        }
    }

    #[test]
    fn free_account_has_no_usage() {
        let free = Job { balance_before: Some(0.0), balance_after: Some(0.0), ..job(0, 60, Some("a")) };
        let h = history(vec![reading(0, 0.0, Some("a")), reading(60, 0.0, Some("a")), Entry::Job(free)], &[]);
        assert!(h.jobs[0].used.is_none() && h.readings.iter().all(|r| !r.odd));
    }

    #[test]
    fn never_compares_different_accounts() {
        let entries = vec![reading(0, 795.0, Some("a")), reading(1, 200.0, Some("b")), reading(2, 50.0, None), reading(3, 795.0, Some("a"))];
        let h = history(entries, &[]);
        assert!(h.readings.iter().all(|r| !r.odd));
        assert_eq!(h.accounts, 2);
        assert_eq!(h.readings.iter().map(|r| r.account).collect::<Vec<_>>(), [Some(1), None, Some(2), Some(1)]);
    }

    #[test]
    fn imports_jobs_from_before_the_log() {
        let run = r#"{"job_id":"lama","session":"s","gpu":"T4","phase":"completed","started_at":1000,"error":null,
            "steps":[["runtime",1000],["done",61000]],"balance_before":796.5,"balance_after":795.8}"#;
        let project = Project {
            job_id: "lama".into(),
            name: "Proyek lama".into(),
            created_at: String::new(),
            photos: 74,
            mode: crate::job::Mode::Lengkap,
            target_crs: None,
            input_bytes: None,
            run: Some(serde_json::from_str(run).unwrap()),
            drive: false,
        };
        let mut entries = import(std::slice::from_ref(&project));
        entries.push(reading(60, 200.0, Some("a")));
        // Setelah tercatat, run.json-nya tidak dihitung dua kali.
        let h = history(entries.clone(), std::slice::from_ref(&project));
        assert_eq!(h.jobs.len(), 1);
        assert_eq!(h.readings.iter().map(|r| r.balance).collect::<Vec<_>>(), [200.0, 795.8, 796.5]);
        assert!((h.jobs[0].used.unwrap() - 0.7).abs() < 1e-9 && h.jobs[0].job.name == "Proyek lama");
        // Tetap ada setelah Coba lagi menimpa run.json.
        let retried = project.run.clone().unwrap().restart(crate::settings::Plan::Pro, 9_000_000);
        let h = history(entries, &[Project { run: Some(retried), ..project }]);
        assert_eq!((h.readings.len(), h.jobs.len()), (3, 2));
    }

    #[test]
    fn log_survives_broken_lines_and_never_holds_email() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("data/riwayat-kuota.jsonl");
        assert_eq!(load(&file).unwrap(), []);
        let code = account_code("Nama@contoh.id ");
        assert_eq!((code.len(), &code), (8, &account_code("nama@contoh.id")));
        let entries = [reading(1, 98.5, Some(&code)), Entry::Job(job(0, 1, Some(&code)))];
        append(&file, &entries[0]).unwrap();
        fs::File::options().append(true).open(&file).unwrap().write_all(b"{\"kind\":\"rea\n").unwrap();
        append(&file, &entries[1]).unwrap();
        assert_eq!(load(&file).unwrap(), entries);
        assert!(!fs::read_to_string(&file).unwrap().contains('@'));
    }

    #[test]
    fn csv_follows_regional_format() {
        let a = Some("a");
        let h = history(vec![reading(0, 795.8, a), reading(600, 200.0, a), Entry::Job(job(700, 760, a))], &[]);
        let text = csv(&h, &Format { list: ';', decimal: ',' });
        let lines: Vec<_> = text.lines().collect();
        assert!(lines[0].starts_with("\u{feff}waktu;zona_waktu;"));
        assert!(lines[2].contains(";saldo;Akun 1;200,00;-595,80;berkurang di luar job aplikasi ini;"), "{}", lines[2]);
        assert!(lines[3].contains(";job;Akun 1;98,50;;selesai;\"Kebun; \"\"A\"\"\";T4;") && lines[3].ends_with(";60,00;1,50"), "{}", lines[3]);
        assert!(csv(&h, &Format { list: ',', decimal: '.' }).contains(",795.80,"));
    }
}
