pub mod colab;
pub mod job;
pub mod photos;
pub mod projects;
pub mod quota;
pub mod run;
pub mod settings;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_notification::NotificationExt;
use tauri_plugin_opener::OpenerExt;

use colab::{Cli, Login, Usage};
use job::{JobRequest, Mode};
use photos::Scan;
use projects::{Project, ResultFile};
use quota::{Entry, History, Reading};
use run::{Phase, Run, Runner, Update};
use settings::{Plan, Settings, Transport};

/// Pesan error yang langsung ditampilkan ke pengguna.
pub type Result<T> = std::result::Result<T, String>;

const POLL: Duration = Duration::from_secs(10);
const WATCH: Duration = Duration::from_secs(20);
const PATIENCE: Duration = Duration::from_secs(100);

#[derive(Default)]
struct Session {
    active: Mutex<Option<Active>>,
    login: Mutex<Option<Login>>,
    account: Mutex<Account>,
    /// Satu penulis riwayat kuota dalam satu waktu.
    history: Mutex<()>,
}

/// Akun yang sedang terhubung, agar saldo dari akun berbeda tidak dibandingkan.
#[derive(Default)]
struct Account {
    /// Naik setiap kali login atau keluar.
    login: u64,
    code: Option<String>,
}

struct Active {
    cancel: Arc<AtomicBool>,
    last: Update,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum ColabState {
    Missing,
    SignedOut,
    Ready,
}

fn settings_file(app: &AppHandle) -> Result<PathBuf> {
    let dir = app.path().app_config_dir().map_err(|e| e.to_string())?;
    Ok(dir.join("settings.json"))
}

fn settings(app: &AppHandle) -> Result<Settings> {
    settings::load(&settings_file(app)?)?.ok_or_else(|| "Isi Pengaturan terlebih dahulu.".into())
}

fn data_dir(app: &AppHandle) -> Result<PathBuf> {
    app.path().app_local_data_dir().map_err(|e| e.to_string())
}

fn cli(app: &AppHandle) -> Result<Cli> {
    colab::installed(&data_dir(app)?).ok_or_else(|| "Hubungkan akun Colab di Pengaturan terlebih dahulu.".into())
}

fn project_dir(app: &AppHandle, job_id: &str) -> Result<PathBuf> {
    if job_id.is_empty() || !job_id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
        return Err("Nama job tidak valid.".into());
    }
    Ok(settings(app)?.workspace_dir.join(job_id))
}

#[tauri::command]
fn load_settings(app: AppHandle) -> Result<Option<Settings>> {
    settings::load(&settings_file(&app)?)
}

#[tauri::command(async)]
fn save_settings(
    app: AppHandle,
    drive_dir: String,
    workspace_dir: String,
    plan: Plan,
    transport: Transport,
) -> Result<Settings> {
    settings::refuse_app_dir(Path::new(&workspace_dir), &[data_dir(&app)?, app.path().app_config_dir().map_err(|e| e.to_string())?])?;
    settings::save(&settings_file(&app)?, &drive_dir, &workspace_dir, plan, transport)
}

#[tauri::command(async)]
fn scan_photos(dir: String) -> Result<Scan> {
    photos::scan(Path::new(&dir))
}

#[tauri::command(async)]
fn colab_state(app: AppHandle) -> Result<ColabState> {
    Ok(match colab::installed(&data_dir(&app)?) {
        None => ColabState::Missing,
        Some(cli) if cli.logged_in() => ColabState::Ready,
        Some(_) => ColabState::SignedOut,
    })
}

#[tauri::command(async)]
fn colab_account(app: AppHandle) -> Result<Option<String>> {
    let (cli, login) = (cli(&app)?, login_number(&app));
    Ok(read_account(&app, &cli, login))
}

fn login_number(app: &AppHandle) -> u64 {
    app.state::<Session>().account.lock().unwrap().login
}

fn account_changed(app: &AppHandle) {
    let session = app.state::<Session>();
    let mut account = session.account.lock().unwrap();
    *account = Account { login: account.login + 1, code: None };
}

/// Baca email akun, dan ingat kodenya selama login belum berganti.
fn read_account(app: &AppHandle, cli: &Cli, login: u64) -> Option<String> {
    let email = cli.account()?;
    let session = app.state::<Session>();
    let mut account = session.account.lock().unwrap();
    if account.login == login {
        account.code = Some(quota::account_code(&email));
    }
    Some(email)
}

/// Kode akun saat `login` dimulai. `None` jika tidak terbaca atau akunnya sudah berganti.
fn account_code(app: &AppHandle, cli: &Cli, login: u64) -> Option<String> {
    let known = || {
        let session = app.state::<Session>();
        let account = session.account.lock().unwrap();
        (account.login == login).then(|| account.code.clone())
    };
    if let Some(code) = known()? {
        return Some(code);
    }
    read_account(app, cli, login);
    known()?
}

fn history_file(app: &AppHandle) -> Result<PathBuf> {
    Ok(data_dir(app)?.join("riwayat-kuota.jsonl"))
}

/// Riwayat hanya informasi: jika tidak bisa ditulis, job tetap berjalan.
fn record(app: &AppHandle, entry: &Entry) {
    {
        let session = app.state::<Session>();
        let _one = session.history.lock().unwrap();
        let _ = history_file(app).and_then(|file| {
            if !file.exists() {
                for old in quota::import(&all_projects(app)) {
                    quota::append(&file, &old)?;
                }
            }
            quota::append(&file, entry)
        });
    }
    let _ = app.emit("quota-history", ());
}

/// Dicatat di belakang layar, karena membaca akun bisa butuh beberapa detik.
fn record_usage(app: &AppHandle, cli: &Cli, login: u64, usage: Usage) {
    let (app, cli, at) = (app.clone(), cli.clone(), chrono::Local::now().timestamp_millis());
    std::thread::spawn(move || {
        let account = account_code(&app, &cli, login);
        record(&app, &Entry::Reading(Reading { at, balance: usage.balance, account }));
    });
}

fn read_usage(app: &AppHandle, cli: &Cli) -> Result<Usage> {
    let login = login_number(app);
    let usage = cli.usage()?;
    record_usage(app, cli, login, usage);
    Ok(usage)
}

fn all_projects(app: &AppHandle) -> Vec<Project> {
    settings(app).and_then(|s| projects::list(&s.workspace_dir)).unwrap_or_default()
}

fn load_history(app: &AppHandle) -> Result<History> {
    Ok(quota::history(quota::load(&history_file(app)?)?, &all_projects(app)))
}

#[tauri::command(async)]
fn quota_history(app: AppHandle) -> Result<History> {
    load_history(&app)
}

#[tauri::command(async)]
fn export_quota(app: AppHandle, file: String) -> Result<()> {
    let text = quota::csv(&load_history(&app)?, &colab::csv_format());
    std::fs::write(file, text).map_err(|e| format!("CSV tidak bisa disimpan. Jika filenya sedang terbuka di Excel, tutup dulu. ({e})"))
}

#[tauri::command(async)]
fn install_colab(app: AppHandle) -> Result<()> {
    // Installer Windows membawa uv.exe; saat pengembangan di sistem lain, pakai uv dari PATH.
    let bundled = app.path().resource_dir().map_err(|e| e.to_string())?.join("uv.exe");
    let uv = if bundled.is_file() { bundled } else { "uv".into() };
    colab::install(&uv, &data_dir(&app)?).map(drop)
}

#[tauri::command(async)]
fn start_login(app: AppHandle, session: State<Session>) -> Result<()> {
    let (url, login) = cli(&app)?.start_login()?;
    *session.login.lock().unwrap() = Some(login); // login lama, jika ada, otomatis dihentikan
    app.opener().open_url(url, None::<&str>).map_err(|e| format!("Browser tidak bisa dibuka: {e}"))
}

#[tauri::command(async)]
fn finish_login(app: AppHandle, session: State<Session>, code: String) -> Result<()> {
    let login = session.login.lock().unwrap().take();
    let result = login.ok_or("Login sudah kedaluwarsa. Mulai lagi.")?.finish(&code);
    account_changed(&app);
    result
}

#[tauri::command(async)]
fn logout(app: AppHandle) -> Result<()> {
    let result = cli(&app)?.logout();
    account_changed(&app);
    result
}

#[tauri::command(async)]
fn colab_usage(app: AppHandle) -> Result<Usage> {
    read_usage(&app, &cli(&app)?)
}

/// Paket menurut sisa kuota saat ini. Jika tidak bisa dibaca, pakai pilihan pengguna.
fn current_plan(app: &AppHandle, cli: &Cli, chosen: Plan) -> Plan {
    read_usage(app, cli).map_or(chosen, |usage| Plan::from_balance(usage.balance))
}

/// Buat job. Di jalur langsung, prosesnya langsung dimulai dan dilaporkan lewat event `run`.
#[tauri::command(async)]
fn create_job(app: AppHandle, request: JobRequest) -> Result<String> {
    let mut settings = settings(&app)?;
    let direct = settings.transport == Transport::Direct;
    if direct {
        let cli = cli(&app)?;
        refuse_if_busy(&app)?;
        settings.plan = current_plan(&app, &cli, settings.plan);
    }
    let now = chrono::Local::now();
    let job_id = job::create(&settings, &request, now.naive_local(), &|progress| {
        // Progres hanya informasi; kegagalan mengirimnya tidak boleh menggagalkan job.
        let _ = app.emit("job-progress", progress);
    })?;
    if direct {
        let gpu = (request.mode == Mode::Lengkap).then(|| settings.plan.gpu().into());
        let session = format!("odm-{}", now.format("%Y%m%d-%H%M%S"));
        let run = Run::new(job_id.clone(), session, gpu, now.timestamp_millis());
        spawn(&app, run, false)?;
    }
    Ok(job_id)
}

/// Proses yang sedang tampil. Saat aplikasi baru dibuka, sambung job yang masih berjalan di Colab.
#[tauri::command(async)]
fn current_run(app: AppHandle, session: State<Session>) -> Result<Option<Update>> {
    if let Some(active) = &*session.active.lock().unwrap() {
        return Ok(Some(active.last.clone()));
    }
    let Some(settings) = settings::load(&settings_file(&app)?)? else { return Ok(None) };
    let Some(run) = run::unfinished(&settings.workspace_dir) else { return Ok(None) };
    let abandon = run.phase == Phase::Upload;
    spawn(&app, run, abandon).map(Some)
}

#[tauri::command(async)]
fn retry_run(app: AppHandle, job_id: String) -> Result<()> {
    let run = run::load(&project_dir(&app, &job_id)?).ok_or("Job tidak ditemukan.")?;
    refuse_if_busy(&app)?;
    let plan = current_plan(&app, &cli(&app)?, settings(&app)?.plan);
    spawn(&app, run.restart(plan, chrono::Local::now().timestamp_millis()), false).map(drop)
}

#[tauri::command]
fn cancel_run(session: State<Session>) {
    if let Some(active) = &*session.active.lock().unwrap() {
        active.cancel.store(true, Ordering::Relaxed);
    }
}

#[tauri::command(async)]
fn open_result(app: AppHandle, job_id: String) -> Result<()> {
    let dir = run::result_dir(&project_dir(&app, &job_id)?);
    app.opener().open_path(dir.to_string_lossy(), None::<&str>).map_err(|e| format!("Folder tidak bisa dibuka: {e}"))
}

#[tauri::command(async)]
fn list_projects(app: AppHandle) -> Result<Vec<Project>> {
    projects::list(&settings(&app)?.workspace_dir)
}

#[tauri::command(async)]
fn result_files(app: AppHandle, job_id: String) -> Result<Vec<ResultFile>> {
    Ok(projects::result_files(&project_dir(&app, &job_id)?))
}

/// Folder job di Google Drive.
#[tauri::command(async)]
fn open_drive_job(app: AppHandle, job_id: String) -> Result<()> {
    project_dir(&app, &job_id)?; // periksa namanya
    let jobs_dir = settings(&app)?.jobs_dir.ok_or("Pilih folder Google Drive di Pengaturan.")?;
    let dir = jobs_dir.join(&job_id);
    if !dir.is_dir() {
        return Err("Folder job tidak ada lagi di Google Drive.".into());
    }
    app.opener().open_path(dir.to_string_lossy(), None::<&str>).map_err(|e| format!("Folder tidak bisa dibuka: {e}"))
}

fn is_busy(active: &Option<Active>) -> bool {
    active.as_ref().is_some_and(|a| a.last.step != "done")
}

fn refuse_if_busy(app: &AppHandle) -> Result<()> {
    if is_busy(&app.state::<Session>().active.lock().unwrap()) {
        return Err("Masih ada job yang berjalan. Tunggu sampai selesai atau batalkan dulu.".into());
    }
    Ok(())
}

fn spawn(app: &AppHandle, run: Run, abandon: bool) -> Result<Update> {
    let (cli, project_dir) = (cli(app)?, project_dir(app, &run.job_id)?);
    let cancel = Arc::new(AtomicBool::new(false));
    let first = Update { run: run.clone(), step: "runtime", done: 0, total: 0, stage: None, live: None };
    {
        let session = app.state::<Session>();
        let mut active = session.active.lock().unwrap();
        if is_busy(&active) {
            return Err("Masih ada job yang berjalan. Tunggu sampai selesai atau batalkan dulu.".into());
        }
        *active = Some(Active { cancel: cancel.clone(), last: first.clone() });
    }
    let app = app.clone();
    std::thread::spawn(move || {
        let notify = |run: &Run, body: &str| {
            let _ = app.notification().builder().title(&run.job_id).body(body).show();
        };
        let login = login_number(&app);
        let on_usage = |usage| record_usage(&app, &cli, login, usage);
        let gpu_told = AtomicBool::new(false);
        let on_update = |update: Update| {
            // Baru pasti setelah runtime menyala, yaitu saat unggahan dimulai.
            let run = &update.run;
            if update.step == "upload" && run.got_other_gpu() && !gpu_told.swap(true, Ordering::Relaxed) {
                let (got, wanted) = (run.gpu.as_deref().unwrap_or("CPU"), run.gpu_requested.as_deref().unwrap_or_default());
                notify(run, &format!("Berjalan di {got} karena {wanted} tidak tersedia. Prosesnya akan lebih lama."));
            }
            if let Some(active) = &mut *app.state::<Session>().active.lock().unwrap() {
                active.last = update.clone();
            }
            let _ = app.emit("run", update);
        };
        let runner = Runner { cli: &cli, project_dir: &project_dir, cancel: &cancel, on_update: &on_update, on_usage: &on_usage, poll: POLL, watch: WATCH, patience: PATIENCE };
        let run = if abandon { runner.abandon(run) } else { runner.run(run) };
        let name = projects::load(&project_dir).map_or_else(|| run.job_id.clone(), |p| p.name);
        record(&app, &Entry::Job(quota::Job::new(&run, name, account_code(&app, &cli, login))));
        let message = match run.phase {
            Phase::Completed => "Peta selesai dan sudah tersimpan di komputer Anda.",
            Phase::Failed => "Job gagal. Buka aplikasi untuk melihat penyebabnya.",
            _ => return,
        };
        notify(&run, message);
    });
    Ok(first)
}

pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_opener::init())
        .manage(Session::default())
        .invoke_handler(tauri::generate_handler![
            load_settings,
            save_settings,
            scan_photos,
            colab_account,
            colab_state,
            install_colab,
            start_login,
            finish_login,
            logout,
            create_job,
            current_run,
            retry_run,
            cancel_run,
            open_result,
            open_drive_job,
            list_projects,
            result_files,
            colab_usage,
            quota_history,
            export_quota,
        ])
        .run(tauri::generate_context!())
        .expect("gagal menjalankan aplikasi");
}
