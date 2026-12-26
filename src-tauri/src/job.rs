use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};

use chrono::NaiveDateTime;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

use crate::Result;
use crate::photos;
use crate::settings::{Plan, Settings, Transport};

const REDUCED_MAX_SIDE: u32 = 3000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Cepat,
    Lengkap,
}

impl Mode {
    fn odm_options(self) -> Value {
        match self {
            // Foto sudah diperkecil, jadi feature-quality tetap high.
            Mode::Cepat => json!({"fast-orthophoto": true, "feature-quality": "high", "orthophoto-resolution": 5}),
            Mode::Lengkap => json!({"dsm": true, "dtm": true, "pc-quality": "high", "orthophoto-resolution": 2}),
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct JobRequest {
    pub name: String,
    pub photos_dir: PathBuf,
    pub mode: Mode,
    pub target_crs: Option<String>,
    pub gcp_file: Option<PathBuf>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Step {
    Photos,
    Checksum,
    Copy,
}

#[derive(Clone, Copy, Debug, Serialize)]
pub struct Progress {
    pub step: Step,
    pub done: usize,
    pub total: usize,
}

/// Buat folder proyek, dan paket job di folder Drive atau di folder proyek itu sendiri (jalur
/// langsung). Mengembalikan `job_id`.
pub fn create(
    settings: &Settings,
    request: &JobRequest,
    now: NaiveDateTime,
    on_progress: &dyn Fn(Progress),
) -> Result<String> {
    let name = request.name.trim();
    if name.is_empty() {
        return Err("Isi nama proyek.".into());
    }
    if let Some(crs) = &request.target_crs {
        check_crs(crs)?;
    }
    let jobs_dir = match settings.transport {
        Transport::Direct => None,
        Transport::Drive => {
            let dir = settings.jobs_dir.as_deref().ok_or("Pilih folder Google Drive di Pengaturan.")?;
            if !dir.is_dir() {
                return Err(format!(
                    "Folder job tidak ditemukan: {}. Pastikan Google Drive for Desktop berjalan.",
                    dir.display()
                ));
            }
            Some(dir)
        }
    };
    let (photos, _) = photos::list(&request.photos_dir)?;
    if photos.len() < 3 {
        return Err("Folder foto harus berisi sedikitnya 3 foto JPG.".into());
    }
    let gcp = request.gcp_file.as_deref().map(Gcp::read).transpose()?;
    if let Some(gcp) = &gcp {
        gcp.check_photos(&photos)?;
    }

    let slug = slug(name);
    let job_id = format!("{}-{slug}", now.format("%Y%m%d-%H%M%S"));
    let project_dir = settings.workspace_dir.join(&job_id);

    // Paket disusun di folder kerja agar Drive hanya mengunggah file yang sudah utuh.
    let temp = tempfile::Builder::new()
        .prefix(".odm-")
        .tempdir_in(&settings.workspace_dir)
        .map_err(|e| format!("Folder kerja tidak bisa ditulis: {e}"))?;
    let package = temp.path().join("input.zip");
    let max_side = (request.mode == Mode::Cepat || settings.plan == Plan::Free).then_some(REDUCED_MAX_SIDE);
    write_package(&package, &photos, max_side, gcp.as_ref(), on_progress)?;
    on_progress(Progress { step: Step::Checksum, done: 0, total: 0 });
    let sha256 = sha256(&package).map_err(|e| format!("Paket foto tidak bisa dibaca ulang: {e}"))?;
    let input_bytes = fs::metadata(&package).map_err(|e| e.to_string())?.len();
    on_progress(Progress { step: Step::Copy, done: 0, total: 0 });

    let job = json!({
        "schema": 1,
        "job_id": job_id,
        "input_sha256": sha256,
        "target_crs": request.target_crs,
        "odm_options": request.mode.odm_options(),
    });
    let project = json!({
        "schema": 1,
        "name": name,
        "job_id": job_id,
        "created_at": now.format("%Y-%m-%dT%H:%M:%S").to_string(),
        "photos_dir": request.photos_dir,
        "photos": photos.len(),
        "input_bytes": input_bytes,
        "mode": request.mode,
        "target_crs": request.target_crs,
    });

    fs::create_dir(&project_dir).map_err(|e| format!("Folder proyek tidak bisa dibuat: {e}"))?;
    let mut created = vec![project_dir.clone()];
    let result = write_json(&project_dir.join("project.json"), &project).and_then(|()| match jobs_dir {
        None => {
            fs::rename(&package, project_dir.join("input.zip"))?;
            write_json(&project_dir.join("job.json"), &job)
        }
        Some(jobs_dir) => {
            let job_dir = jobs_dir.join(&job_id);
            fs::create_dir(&job_dir)?;
            created.push(job_dir.clone());
            publish(&package, &job_dir, &job)
        }
    });
    if let Err(e) = result {
        for dir in created {
            let _ = fs::remove_dir_all(dir); // baru dibuat di atas, jadi aman dihapus
        }
        return Err(format!("Job tidak bisa disimpan: {e}"));
    }
    Ok(job_id)
}

/// `input.zip` baru muncul dengan nama itu setelah utuh, dan `job.json` ditulis paling akhir.
fn publish(package: &Path, job_dir: &Path, job: &Value) -> io::Result<()> {
    let partial = job_dir.join("input.zip.part");
    fs::copy(package, &partial)?;
    fs::rename(&partial, job_dir.join("input.zip"))?;
    write_json(&job_dir.join("job.json"), job)
}

fn write_json(path: &Path, value: &Value) -> io::Result<()> {
    fs::write(path, serde_json::to_vec_pretty(value)?)
}

fn write_package(
    path: &Path,
    photos: &[PathBuf],
    max_side: Option<u32>,
    gcp: Option<&Gcp>,
    on_progress: &dyn Fn(Progress),
) -> Result<()> {
    let fail = |e: &dyn std::fmt::Display| format!("Paket foto tidak bisa ditulis: {e}");
    let mut zip = ZipWriter::new(BufWriter::new(File::create(path).map_err(|e| fail(&e))?));
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    let mut scales = HashMap::new();
    let mut done = 0;
    let progress = |done| on_progress(Progress { step: Step::Photos, done, total: photos.len() });
    progress(0);
    // Per kelompok, supaya foto diproses paralel tanpa menahan semuanya di memori.
    for chunk in photos.chunks(rayon::current_num_threads().min(8)) {
        let prepared: Vec<_> = chunk.par_iter().map(|p| photos::prepare(p, max_side)).collect::<Result<_>>()?;
        for (photo, prepared) in chunk.iter().zip(prepared) {
            let name = photos::file_name(photo);
            zip.start_file(format!("images/{name}"), options).map_err(|e| fail(&e))?;
            zip.write_all(&prepared.jpeg).map_err(|e| fail(&e))?;
            scales.insert(name, prepared.scale);
        }
        done += chunk.len();
        progress(done);
    }
    if let Some(gcp) = gcp {
        zip.start_file("gcp_list.txt", options).map_err(|e| fail(&e))?;
        zip.write_all(gcp.scaled(&scales).as_bytes()).map_err(|e| fail(&e))?;
    }
    zip.finish().and_then(|mut file| Ok(file.flush()?)).map_err(|e| fail(&e))
}

pub fn sha256(path: &Path) -> io::Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0; 1 << 20];
    loop {
        match io::Read::read(&mut file, &mut buffer)? {
            0 => break,
            n => hasher.update(&buffer[..n]),
        }
    }
    Ok(hasher.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

fn check_crs(crs: &str) -> Result<()> {
    let code = crs.strip_prefix("EPSG:").unwrap_or_default();
    if (4..=6).contains(&code.len()) && code.bytes().all(|b| b.is_ascii_digit()) {
        Ok(())
    } else {
        Err("Kode koordinat harus seperti EPSG:23834.".into())
    }
}

/// Huruf kecil, angka, dan `-` saja, agar `job_id` diterima worker.
fn slug(name: &str) -> String {
    let words: Vec<_> = name.split(|c: char| !c.is_ascii_alphanumeric()).filter(|w| !w.is_empty()).collect();
    let slug: String = words.join("-").to_lowercase().chars().take(40).collect();
    if slug.is_empty() { "proyek".into() } else { slug.trim_end_matches('-').into() }
}

/// Isi `gcp_list.txt`: baris pertama sistem koordinat, lalu `x y z piksel_x piksel_y nama_foto [...]`.
struct Gcp {
    header: String,
    points: Vec<(f64, f64, Vec<String>)>,
}

impl Gcp {
    fn read(path: &Path) -> Result<Self> {
        let text = fs::read_to_string(path).map_err(|e| format!("File titik kontrol tidak bisa dibaca: {e}"))?;
        Self::parse(&text)
    }

    fn parse(text: &str) -> Result<Self> {
        let mut lines = text.trim_start_matches('\u{feff}').lines().map(str::trim);
        let header = lines.next().unwrap_or_default().to_string();
        let upper = header.to_uppercase();
        if !["EPSG:", "+PROJ", "WGS84"].iter().any(|p| upper.starts_with(p)) {
            return Err("Baris pertama gcp_list.txt harus berisi sistem koordinat, misalnya EPSG:32648.".into());
        }
        let mut points = Vec::new();
        for (index, line) in lines.enumerate().filter(|(_, l)| !l.is_empty() && !l.starts_with('#')) {
            let columns: Vec<String> = line.split_whitespace().map(String::from).collect();
            let number = |i: usize| columns.get(i).and_then(|c| c.parse::<f64>().ok());
            match (number(0), number(1), number(2), number(3), number(4), columns.get(5)) {
                (Some(_), Some(_), Some(_), Some(x), Some(y), Some(_)) => points.push((x, y, columns)),
                _ => return Err(format!("Baris {} di gcp_list.txt tidak sesuai format.", index + 2)),
            }
        }
        if points.is_empty() {
            return Err("gcp_list.txt tidak berisi titik kontrol.".into());
        }
        Ok(Self { header, points })
    }

    fn check_photos(&self, photos: &[PathBuf]) -> Result<()> {
        let names: Vec<_> = photos.iter().map(|p| photos::file_name(p)).collect();
        match self.points.iter().find(|(_, _, columns)| !names.contains(&columns[5])) {
            Some((_, _, columns)) => {
                Err(format!("Foto {} disebut di gcp_list.txt, tetapi tidak ada di folder foto.", columns[5]))
            }
            None => Ok(()),
        }
    }

    /// Posisi piksel ikut diperkecil bersama fotonya; ODM tidak melakukannya sendiri.
    fn scaled(&self, scales: &HashMap<String, f64>) -> String {
        let mut text = format!("{}\n", self.header);
        for (x, y, columns) in &self.points {
            let scale = scales[&columns[5]];
            let mut columns = columns.clone();
            columns[3] = format!("{:.2}", x * scale);
            columns[4] = format!("{:.2}", y * scale);
            text += &(columns.join(" ") + "\n");
        }
        text
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::io::Read;

    use super::*;
    use crate::photos::tests::write_photo;

    struct Fixture {
        _tmp: tempfile::TempDir,
        settings: Settings,
        request: JobRequest,
    }

    fn fixture(plan: Plan, mode: Mode) -> Fixture {
        let tmp = tempfile::tempdir().unwrap();
        let dir = |name: &str| {
            let path = tmp.path().join(name);
            fs::create_dir(&path).unwrap();
            path
        };
        let photos_dir = dir("foto");
        for i in 0..3 {
            write_photo(&photos_dir.join(format!("DJI_{i}.JPG")), (3200, 40), Some(((6, b'S'), (106, b'E'))));
        }
        let settings = Settings {
            jobs_dir: Some(dir("jobs")),
            workspace_dir: dir("kerja"),
            plan,
            transport: Transport::Drive,
        };
        let request =
            JobRequest { name: "Kebun Sawit #1".into(), photos_dir, mode, target_crs: Some("EPSG:23834".into()), gcp_file: None };
        Fixture { _tmp: tmp, settings, request }
    }

    impl Fixture {
        fn jobs(&self) -> PathBuf {
            self.settings.jobs_dir.clone().unwrap()
        }
    }

    fn now() -> NaiveDateTime {
        "2026-12-24T15:30:12".parse().unwrap()
    }

    fn create_job(f: &Fixture) -> Result<String> {
        create(&f.settings, &f.request, now(), &|_| {})
    }

    fn entries(dir: &Path) -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(dir).unwrap().map(|e| photos::file_name(&e.unwrap().path())).collect();
        names.sort();
        names
    }

    fn read_json(path: &Path) -> Value {
        serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
    }

    #[test]
    fn writes_job_for_worker() {
        let f = fixture(Plan::Free, Mode::Cepat);
        let steps = RefCell::new(Vec::new());
        let id = create(&f.settings, &f.request, now(), &|p| steps.borrow_mut().push((p.step, p.done))).unwrap();
        assert_eq!(id, "20261224-153012-kebun-sawit-1");
        assert_eq!(steps.borrow().first(), Some(&(Step::Photos, 0)));
        assert!(steps.borrow().contains(&(Step::Photos, 3)));

        let job_dir = f.jobs().join(&id);
        assert_eq!(entries(&job_dir), ["input.zip", "job.json"]);
        assert_eq!(
            read_json(&job_dir.join("job.json")),
            json!({
                "schema": 1,
                "job_id": id,
                "input_sha256": sha256(&job_dir.join("input.zip")).unwrap(),
                "target_crs": "EPSG:23834",
                "odm_options": {"fast-orthophoto": true, "feature-quality": "high", "orthophoto-resolution": 5},
            })
        );
        let zip = zip::ZipArchive::new(File::open(job_dir.join("input.zip")).unwrap()).unwrap();
        let mut names: Vec<_> = zip.file_names().map(|n| n.unwrap().into_owned()).collect();
        names.sort();
        assert_eq!(names, ["images/DJI_0.JPG", "images/DJI_1.JPG", "images/DJI_2.JPG"]);
        // Folder sementara sudah hilang; tinggal folder proyek.
        assert_eq!(entries(&f.settings.workspace_dir), std::slice::from_ref(&id));
        assert_eq!(read_json(&f.settings.workspace_dir.join(&id).join("project.json"))["name"], "Kebun Sawit #1");
    }

    #[test]
    fn only_pro_full_mode_keeps_original_photos() {
        for (plan, mode, width) in [
            (Plan::Free, Mode::Cepat, 3000),
            (Plan::Free, Mode::Lengkap, 3000),
            (Plan::Pro, Mode::Cepat, 3000),
            (Plan::Pro, Mode::Lengkap, 3200),
        ] {
            let f = fixture(plan, mode);
            let id = create_job(&f).unwrap();
            let file = File::open(f.jobs().join(id).join("input.zip")).unwrap();
            let mut photo = Vec::new();
            zip::ZipArchive::new(file).unwrap().by_name("images/DJI_0.JPG").unwrap().read_to_end(&mut photo).unwrap();
            assert_eq!(image::load_from_memory(&photo).unwrap().width(), width, "{plan:?} {mode:?}");
        }
    }

    #[test]
    fn scales_gcp_with_photos() {
        let mut f = fixture(Plan::Free, Mode::Lengkap);
        let gcp = f.settings.workspace_dir.join("titik.txt");
        fs::write(&gcp, "\u{feff}EPSG:32748\r\n# komentar\r\n700000.5 9280000 12 1600 20 DJI_1.JPG gcp1\r\n").unwrap();
        f.request.gcp_file = Some(gcp.clone());
        let id = create_job(&f).unwrap();
        let file = File::open(f.jobs().join(id).join("input.zip")).unwrap();
        let mut text = String::new();
        zip::ZipArchive::new(file).unwrap().by_name("gcp_list.txt").unwrap().read_to_string(&mut text).unwrap();
        assert_eq!(text, "EPSG:32748\n700000.5 9280000 12 1500.00 18.75 DJI_1.JPG gcp1\n");

        for bad in ["", "1 2 3 4 5 DJI_1.JPG", "EPSG:32748\n1 2 3 DJI_1.JPG", "EPSG:32748\n1 2 3 4 5 LAIN.JPG", "EPSG:32748\n"] {
            fs::write(&gcp, bad).unwrap();
            assert!(create(&f.settings, &f.request, now() + chrono::TimeDelta::seconds(5), &|_| {}).is_err(), "{bad:?}");
        }
        assert_eq!(entries(&f.jobs()).len(), 1);
    }

    #[test]
    fn refuses_bad_input_without_leftovers() {
        let mut f = fixture(Plan::Free, Mode::Cepat);
        for crs in ["23834", "EPSG:", "EPSG:12a4", "EPSG:1234567", "epsg:23834"] {
            f.request.target_crs = Some(crs.into());
            assert!(create_job(&f).is_err(), "{crs}");
        }
        f.request.target_crs = None;
        fs::write(f.request.photos_dir.join("DJI_9.JPG"), "rusak").unwrap();
        assert!(create_job(&f).unwrap_err().contains("DJI_9.JPG"));
        assert!(entries(&f.jobs()).is_empty() && entries(&f.settings.workspace_dir).is_empty());
    }

    #[test]
    fn never_overwrites_existing_job() {
        let f = fixture(Plan::Free, Mode::Cepat);
        let id = create_job(&f).unwrap();
        let before = fs::read(f.jobs().join(&id).join("job.json")).unwrap();
        assert!(create_job(&f).is_err());
        assert_eq!(fs::read(f.jobs().join(&id).join("job.json")).unwrap(), before);
        assert!(f.settings.workspace_dir.join(&id).join("project.json").exists());
    }

    #[test]
    fn direct_job_stays_in_project_folder() {
        let mut f = fixture(Plan::Pro, Mode::Lengkap);
        f.settings.transport = Transport::Direct;
        f.settings.jobs_dir = None;
        let id = create_job(&f).unwrap();
        let project = f.settings.workspace_dir.join(&id);
        assert_eq!(entries(&project), ["input.zip", "job.json", "project.json"]);
        assert_eq!(read_json(&project.join("job.json"))["input_sha256"], sha256(&project.join("input.zip")).unwrap());
    }

    #[test]
    fn slugs_are_safe() {
        assert_eq!(slug("Kebun  Ñandú_2"), "kebun-and-2");
        assert_eq!(slug("日本"), "proyek");
        assert_eq!(slug(&"a ".repeat(50)).len(), 39);
    }
}
