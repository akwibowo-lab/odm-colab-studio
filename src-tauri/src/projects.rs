//! Daftar proyek dan file hasil di folder kerja, untuk ditampilkan saja.

use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::Result;
use crate::job::Mode;
use crate::run::{self, Run};

/// Isi `project.json`, ditambah keadaan prosesnya.
#[derive(Debug, Serialize, Deserialize)]
pub struct Project {
    pub job_id: String,
    pub name: String,
    pub created_at: String,
    pub photos: usize,
    pub mode: Mode,
    pub target_crs: Option<String>,
    /// Belum dicatat oleh versi 0.1.0.
    pub input_bytes: Option<u64>,
    /// `None`: job dibuat untuk Google Drive, atau belum sempat dimulai.
    #[serde(skip_deserializing)]
    pub run: Option<Run>,
    /// Job dikirim lewat Google Drive.
    #[serde(skip_deserializing)]
    pub drive: bool,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct ResultFile {
    pub name: String,
    pub bytes: u64,
}

/// Semua proyek, yang terbaru lebih dulu. Folder lain di folder kerja dilewati.
pub fn list(workspace: &Path) -> Result<Vec<Project>> {
    let entries = fs::read_dir(workspace).map_err(|e| format!("Folder kerja tidak bisa dibaca: {e}"))?;
    let mut projects: Vec<Project> = entries.flatten().filter_map(|e| load(&e.path())).collect();
    projects.sort_by(|a, b| b.created_at.cmp(&a.created_at));
    Ok(projects)
}

pub fn load(dir: &Path) -> Option<Project> {
    let mut project: Project = serde_json::from_slice(&fs::read(dir.join("project.json")).ok()?).ok()?;
    // Folder yang diganti nama tidak bisa dibuka lewat job_id-nya.
    if dir.file_name()?.to_str()? != project.job_id {
        return None;
    }
    project.run = run::load(dir);
    // Di jalur langsung, job.json disimpan di folder proyek.
    project.drive = !dir.join("job.json").exists();
    Some(project)
}

pub fn result_files(project_dir: &Path) -> Vec<ResultFile> {
    let entries = fs::read_dir(run::result_dir(project_dir)).into_iter().flatten().flatten();
    let mut files: Vec<_> = entries
        .filter_map(|e| {
            let meta = e.metadata().ok().filter(|m| m.is_file())?;
            Some(ResultFile { name: e.file_name().into_string().ok()?, bytes: meta.len() })
        })
        .collect();
    files.sort_by(|a, b| a.name.cmp(&b.name));
    files
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project(workspace: &Path, folder: &str, job_id: &str, created_at: &str) {
        let dir = workspace.join(folder);
        fs::create_dir(&dir).unwrap();
        // Seperti yang ditulis versi 0.1.0: tanpa input_bytes.
        let json = format!(
            r#"{{"schema":1,"name":"Kebun","job_id":"{job_id}","created_at":"{created_at}","photos_dir":"x","photos":4,"mode":"cepat","target_crs":null}}"#
        );
        fs::write(dir.join("project.json"), json).unwrap();
    }

    #[test]
    fn lists_newest_first_and_skips_other_folders() {
        let tmp = tempfile::tempdir().unwrap();
        project(tmp.path(), "a", "a", "2026-12-01T00:00:00");
        project(tmp.path(), "b", "b", "2026-12-02T00:00:00");
        project(tmp.path(), "c", "nama-lama", "2026-12-03T00:00:00");
        fs::create_dir(tmp.path().join("foto lain")).unwrap();
        fs::write(tmp.path().join("b/job.json"), "{}").unwrap();
        fs::write(tmp.path().join("b/run.json"), r#"{"job_id":"b","session":"s","gpu":null,"phase":"failed","started_at":1,"error":"x"}"#)
            .unwrap();

        let found = list(tmp.path()).unwrap();
        assert_eq!(found.iter().map(|p| p.job_id.as_str()).collect::<Vec<_>>(), ["b", "a"]);
        assert!(!found[0].drive && found[0].run.as_ref().unwrap().error.as_deref() == Some("x"));
        assert!(found[1].drive && found[1].run.is_none());
    }

    #[test]
    fn lists_result_files() {
        let tmp = tempfile::tempdir().unwrap();
        assert_eq!(result_files(tmp.path()), []);
        fs::create_dir_all(tmp.path().join("hasil/sub")).unwrap();
        fs::write(tmp.path().join("hasil/dsm.tif"), "abc").unwrap();
        assert_eq!(result_files(tmp.path()), [ResultFile { name: "dsm.tif".into(), bytes: 3 }]);
    }
}
