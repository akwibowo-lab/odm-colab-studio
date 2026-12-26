use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::Result;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Plan {
    Free,
    Pro,
}

impl Plan {
    /// Colab memperlakukan akun tanpa sisa compute unit berbayar sebagai Free, apa pun langganannya.
    pub fn from_balance(balance: f64) -> Self {
        if balance > 0.0 { Plan::Pro } else { Plan::Free }
    }

    /// GPU untuk mode Lengkap.
    pub fn gpu(self) -> &'static str {
        match self {
            Plan::Free => "T4",
            Plan::Pro => "L4",
        }
    }
}

/// Cara mengirim job ke Colab.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Transport {
    /// Aplikasi menjalankan Colab sendiri lewat Colab CLI.
    #[default]
    Direct,
    /// Folder Google Drive for Desktop dan notebook di browser.
    Drive,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Settings {
    /// Hanya dipakai jalur Drive.
    pub jobs_dir: Option<PathBuf>,
    pub workspace_dir: PathBuf,
    /// Pilihan pengguna. Di jalur langsung hanya dipakai jika sisa kuota tidak bisa dibaca.
    pub plan: Plan,
    #[serde(default)]
    pub transport: Transport,
}

pub fn load(file: &Path) -> Result<Option<Settings>> {
    match fs::read(file) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|e| format!("Pengaturan tidak bisa dibaca ({}): {e}", file.display())),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("Pengaturan tidak bisa dibaca ({}): {e}", file.display())),
    }
}

pub fn save(file: &Path, drive_dir: &str, workspace_dir: &str, plan: Plan, transport: Transport) -> Result<Settings> {
    if workspace_dir.is_empty() || !Path::new(workspace_dir).is_dir() {
        return Err("Folder kerja belum dipilih atau tidak ditemukan.".into());
    }
    let has_drive = !drive_dir.is_empty() && Path::new(drive_dir).is_dir();
    if has_drive && Path::new(workspace_dir).starts_with(drive_dir) {
        return Err("Folder kerja harus di luar folder Google Drive, agar data sementara tidak ikut terunggah.".into());
    }
    if transport == Transport::Drive {
        if !has_drive {
            return Err("Folder Google Drive belum dipilih atau tidak ditemukan.".into());
        }
        fs::create_dir_all(jobs_dir(Path::new(drive_dir)))
            .map_err(|e| format!("Folder job tidak bisa dibuat di Google Drive: {e}"))?;
    }
    let settings = Settings {
        jobs_dir: has_drive.then(|| jobs_dir(Path::new(drive_dir))),
        workspace_dir: workspace_dir.into(),
        plan,
        transport,
    };
    let json = serde_json::to_vec_pretty(&settings).map_err(|e| e.to_string())?;
    fs::create_dir_all(file.parent().unwrap_or(Path::new(".")))
        .and_then(|()| fs::write(file, json))
        .map_err(|e| format!("Pengaturan tidak bisa disimpan: {e}"))?;
    Ok(settings)
}

/// Folder data aplikasi bisa dihapus uninstaller, jadi hasil peta tidak boleh disimpan di sana.
pub fn refuse_app_dir(workspace: &Path, app_dirs: &[PathBuf]) -> Result<()> {
    // Bentuk kanonis menyamakan huruf besar kecil dan tautan folder. Folder yang belum ada tidak mungkin berisi apa pun.
    let Ok(workspace) = workspace.canonicalize() else { return Ok(()) };
    if app_dirs.iter().filter_map(|d| d.canonicalize().ok()).any(|d| workspace.starts_with(d)) {
        return Err("Folder kerja tidak boleh di dalam folder data aplikasi, karena bisa ikut terhapus saat uninstall. Pilih folder lain.".into());
    }
    Ok(())
}

/// Worker selalu mencari `ODM_Colab_Studio/jobs` di akar My Drive. Terima juga jika
/// pengguna memilih salah satu dari kedua folder itu.
fn jobs_dir(picked: &Path) -> PathBuf {
    if picked.ends_with("ODM_Colab_Studio/jobs") {
        picked.into()
    } else if picked.ends_with("ODM_Colab_Studio") {
        picked.join("jobs")
    } else {
        picked.join("ODM_Colab_Studio").join("jobs")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saves_and_loads() {
        let tmp = tempfile::tempdir().unwrap();
        let (drive, work) = (tmp.path().join("My Drive"), tmp.path().join("kerja"));
        fs::create_dir_all(&drive).unwrap();
        fs::create_dir_all(&work).unwrap();
        let file = tmp.path().join("config/settings.json");
        assert_eq!(load(&file).unwrap(), None);

        let save = |dir: &Path| save(&file, dir.to_str().unwrap(), work.to_str().unwrap(), Plan::Pro, Transport::Drive);
        let saved = save(&drive).unwrap();
        let jobs = saved.jobs_dir.clone().unwrap();
        assert_eq!(jobs, drive.join("ODM_Colab_Studio/jobs"));
        assert!(jobs.is_dir());
        assert_eq!(load(&file).unwrap(), Some(saved.clone()));
        // Menyimpan ulang dari layar Pengaturan mengirim jobs_dir, bukan akar Drive.
        assert_eq!(save(&jobs).unwrap(), saved);
    }

    #[test]
    fn drive_folder_is_optional_for_direct() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("settings.json");
        let dir = tmp.path().to_str().unwrap();
        assert!(save(&file, "", "", Plan::Free, Transport::Direct).is_err());
        assert!(save(&file, "", dir, Plan::Free, Transport::Drive).is_err());
        assert!(save(&file, dir, dir, Plan::Free, Transport::Drive).is_err());
        assert!(!file.exists());
        assert_eq!(save(&file, "", dir, Plan::Free, Transport::Direct).unwrap().jobs_dir, None);
    }

    #[test]
    fn plan_follows_paid_balance() {
        assert_eq!(Plan::from_balance(795.8), Plan::Pro);
        assert_eq!(Plan::from_balance(0.0), Plan::Free);
    }

    #[test]
    fn refuses_workspace_inside_app_data() {
        let tmp = tempfile::tempdir().unwrap();
        let app = tmp.path().join("com.odm");
        let (inside, beside) = (app.join("peta"), tmp.path().join("com.odm-peta"));
        fs::create_dir_all(&inside).unwrap();
        fs::create_dir_all(&beside).unwrap();
        let dirs = [tmp.path().join("belum-ada"), app.clone()];
        assert!(refuse_app_dir(&app, &dirs).is_err());
        assert!(refuse_app_dir(&inside.join("../peta"), &dirs).is_err());
        assert!(refuse_app_dir(&beside, &dirs).is_ok());
        assert!(refuse_app_dir(tmp.path(), &dirs).is_ok());
    }

    #[test]
    fn reads_settings_from_first_version() {
        let old = r#"{"jobs_dir": "K:/jobs", "workspace_dir": "D:/kerja", "plan": "pro"}"#;
        assert_eq!(serde_json::from_str::<Settings>(old).unwrap().transport, Transport::Direct);
    }
}
