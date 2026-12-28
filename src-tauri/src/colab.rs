//! Memanggil Colab CLI resmi Google. Aplikasi memasangnya sendiri (versi terkunci) lewat uv.

use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::Result;
use crate::quota::Format;

/// Naikkan versi dan tanggal hanya setelah diuji di Windows: Google belum mendukung CLI ini di sana.
const CLI_VERSION: &str = "0.8.1";
const DEPENDENCIES_UNTIL: &str = "2026-12-20T00:00:00Z";
const LOGIN_URL: &str = "https://accounts.google.com/";

const USAGE_LIMIT: Duration = Duration::from_secs(30);
/// Batas waktu setiap perintah. CLI sendiri bisa menunggu jawaban Colab selamanya jika jawabannya hilang.
pub const QUICK: Duration = Duration::from_secs(2 * 60);
pub const SLOW: Duration = Duration::from_secs(10 * 60);
const NEW_LIMIT: Duration = Duration::from_secs(15 * 60);
/// Satu bagian 16 MB, juga pada internet yang lambat.
const TRANSFER_LIMIT: Duration = Duration::from_secs(30 * 60);
pub const TOO_SLOW: &str = "Colab terlalu lama menjawab.";

pub const CANCELLED: &str = "Dibatalkan.";

#[derive(Clone)]
pub struct Cli {
    exe: PathBuf,
    /// Terpisah dari sesi CLI yang mungkin dipakai pengguna sendiri.
    sessions_file: PathBuf,
}

/// `data_dir` adalah folder data aplikasi; semua yang dipasang ada di `data_dir/colab`.
pub fn installed(data_dir: &Path) -> Option<Cli> {
    let dir = data_dir.join("colab");
    let exe = dir.join("bin").join(if cfg!(windows) { "colab.exe" } else { "colab" });
    let version = std::fs::read_to_string(dir.join("versi")).unwrap_or_default();
    (exe.is_file() && version == CLI_VERSION).then(|| Cli { exe, sessions_file: dir.join("sessions.json") })
}

pub fn install(uv: &Path, data_dir: &Path) -> Result<Cli> {
    let dir = data_dir.join("colab");
    let mut command = quiet_command(uv);
    command
        .args(["tool", "install", "--force", "--no-config", "--managed-python", "--python", "3.13"])
        .args(["--exclude-newer", DEPENDENCIES_UNTIL, &format!("google-colab-cli=={CLI_VERSION}")])
        .env("UV_TOOL_DIR", dir.join("tools"))
        .env("UV_TOOL_BIN_DIR", dir.join("bin"))
        .env("UV_PYTHON_INSTALL_DIR", dir.join("python"))
        .env("UV_CACHE_DIR", dir.join("cache"));
    output(command, None, &AtomicBool::new(false), None).map_err(|e| format!("Alat Colab tidak bisa dipasang: {e}"))?;
    std::fs::remove_dir_all(dir.join("cache")).ok(); // hanya dipakai saat memasang
    std::fs::write(dir.join("versi"), CLI_VERSION).map_err(|e| e.to_string())?;
    installed(data_dir).ok_or_else(|| "Alat Colab terpasang, tetapi tidak ditemukan.".into())
}

impl Cli {
    #[cfg(test)]
    pub fn for_test(exe: PathBuf, sessions_file: PathBuf) -> Self {
        Self { exe, sessions_file }
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = quiet_command(&self.exe);
        command.arg("--config").arg(&self.sessions_file).args(args);
        command.env("PYTHONUTF8", "1").env("PYTHONUNBUFFERED", "1");
        command
    }

    pub fn run(&self, args: &[&str], cancel: &AtomicBool) -> Result<String> {
        let limit = match args.first() {
            Some(&"new") => NEW_LIMIT,
            Some(&("upload" | "download")) => TRANSFER_LIMIT,
            _ => QUICK,
        };
        output(self.command(args), None, cancel, Some(limit))
    }

    /// Jalankan kode Python singkat di runtime. `--timeout` milik CLI tidak mencakup persiapannya, jadi `limit` wajib.
    pub fn exec(&self, session: &str, code: &str, cancel: &AtomicBool, limit: Duration) -> Result<String> {
        output(self.command(&["exec", "-s", session, "--timeout", "600"]), Some(code), cancel, Some(limit))
    }

    /// Sisa compute unit berbayar. Untuk akun Free nilainya bukan sisa kuota gratis.
    pub fn usage(&self) -> Result<Usage> {
        let text = output(self.command(&["usage"]), None, &AtomicBool::new(false), Some(USAGE_LIMIT))?;
        parse_usage(&text).ok_or_else(|| "Sisa kuota tidak bisa dibaca.".into())
    }

    /// Tanpa login, CLI meminta kode dan langsung gagal karena stdin kosong.
    pub fn logged_in(&self) -> bool {
        self.run(&["sessions"], &AtomicBool::new(false)).is_ok()
    }

    /// Email akun yang login, hanya untuk ditampilkan.
    pub fn account(&self) -> Option<String> {
        parse_account(&output(self.command(&["whoami"]), None, &AtomicBool::new(false), Some(USAGE_LIMIT)).ok()?)
    }

    pub fn logout(&self) -> Result<()> {
        self.run(&["logout"], &AtomicBool::new(false)).map(drop)
    }

    /// Mulai login. Mengembalikan alamat persetujuan Google, dan proses yang menunggu kodenya.
    pub fn start_login(&self) -> Result<(String, Login)> {
        let mut child = self
            .command(&["sessions"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("Alat Colab tidak bisa dijalankan: {e}"))?;
        let mut stderr = BufReader::new(child.stderr.take().expect("stderr di-pipe"));
        let mut line = String::new();
        while stderr.read_line(&mut line).map_err(|e| e.to_string())? > 0 {
            if line.trim().starts_with(LOGIN_URL) {
                let url = line.trim().to_string();
                let rest = thread::spawn(move || {
                    let mut text = String::new();
                    stderr.read_to_string(&mut text).ok();
                    text
                });
                return Ok((url, Login { child, rest: Some(rest) }));
            }
            line.clear();
        }
        kill(&mut child);
        Err("Google tidak memberikan alamat login. Periksa koneksi internet, lalu coba lagi.".into())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct Usage {
    pub balance: f64,
    /// Compute unit per jam yang sedang dipakai seluruh akun.
    pub rate: f64,
}

fn parse_usage(text: &str) -> Option<Usage> {
    let value = |label: &str| {
        let rest = text.lines().find_map(|l| l.trim().strip_prefix(label))?;
        rest.trim().split([' ', '/']).next()?.parse::<f64>().ok().filter(|n| n.is_finite())
    };
    Some(Usage { balance: value("Current balance:")?, rate: value("Usage rate:")? })
}

pub struct Login {
    child: Child,
    rest: Option<thread::JoinHandle<String>>,
}

impl Login {
    /// Kode hanya diteruskan ke CLI; aplikasi tidak menyimpan atau mencatatnya.
    pub fn finish(mut self, code: &str) -> Result<()> {
        let mut stdin = self.child.stdin.take().expect("stdin di-pipe");
        writeln!(stdin, "{}", code.trim()).map_err(|e| e.to_string())?;
        drop(stdin);
        let status = self.child.wait().map_err(|e| e.to_string())?;
        let message = self.rest.take().and_then(|t| t.join().ok()).unwrap_or_default();
        if !status.success() {
            return Err("Kode ditolak Google. Mulai login lagi dan salin kodenya sampai lengkap.".into());
        }
        if message.contains("Could not save the OAuth token") {
            return Err("Login berhasil, tetapi Windows tidak bisa menyimpannya.".into());
        }
        Ok(())
    }
}

impl Drop for Login {
    fn drop(&mut self) {
        kill(&mut self.child);
    }
}

/// Pemisah daftar dan tanda desimal di pengaturan Region Windows.
pub fn csv_format() -> Format {
    let read = |name: &str| {
        let key = r"HKCU\Control Panel\International";
        let out = quiet_command(Path::new("reg")).args(["query", key, "/v", name]).output().ok()?;
        parse_registry(&String::from_utf8_lossy(&out.stdout))
    };
    let (list, decimal) = if cfg!(windows) { (read("sList"), read("sDecimal")) } else { (None, None) };
    match (list, decimal) {
        (Some(list), Some(decimal)) if list != decimal => Format { list, decimal },
        _ => Format { list: ',', decimal: '.' },
    }
}

fn parse_registry(text: &str) -> Option<char> {
    let value = text.lines().find_map(|l| l.split_once("REG_SZ"))?.1;
    value.trim().chars().next()
}

fn quiet_command(exe: &Path) -> Command {
    #[allow(unused_mut)]
    let mut command = Command::new(exe);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    command
}

/// Di Windows, colab.exe hanya peluncur: proses Python di bawahnya juga harus dihentikan.
pub fn kill(child: &mut Child) {
    if matches!(child.try_wait(), Ok(Some(_))) {
        return;
    }
    #[cfg(windows)]
    quiet_command(Path::new("taskkill")).args(["/T", "/F", "/PID", &child.id().to_string()]).output().ok();
    child.kill().ok();
    child.wait().ok();
}

fn output(mut command: Command, input: Option<&str>, cancel: &AtomicBool, limit: Option<Duration>) -> Result<String> {
    let started = Instant::now();
    let mut child = command
        .stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("Alat Colab tidak bisa dijalankan: {e}"))?;
    fn read(pipe: impl Read + Send + 'static) -> thread::JoinHandle<String> {
        thread::spawn(move || {
            let mut bytes = Vec::new();
            BufReader::new(pipe).read_to_end(&mut bytes).ok();
            String::from_utf8_lossy(&bytes).into_owned()
        })
    }
    let stdout = read(child.stdout.take().expect("stdout di-pipe"));
    let stderr = read(child.stderr.take().expect("stderr di-pipe"));
    if let (Some(input), Some(mut stdin)) = (input, child.stdin.take()) {
        stdin.write_all(input.as_bytes()).ok(); // jika gagal, kode keluarnya yang menjelaskan
    }
    let status = loop {
        if cancel.load(Ordering::Relaxed) {
            kill(&mut child);
            return Err(CANCELLED.into());
        }
        if limit.is_some_and(|l| started.elapsed() > l) {
            kill(&mut child);
            return Err(TOO_SLOW.into());
        }
        match child.try_wait().map_err(|e| e.to_string())? {
            Some(status) => break status,
            None => thread::sleep(Duration::from_millis(100)),
        }
    };
    let (stdout, stderr) = (stdout.join().unwrap_or_default(), stderr.join().unwrap_or_default());
    if status.success() { Ok(stdout) } else { Err(last_lines(&format!("{stdout}\n{stderr}"), 6)) }
}

pub fn last_lines(text: &str, count: usize) -> String {
    let lines: Vec<_> = text.lines().map(str::trim_end).filter(|l| !l.trim().is_empty()).collect();
    lines[lines.len().saturating_sub(count)..].join("\n")
}

/// Tanpa izin email, CLI menulis keterangan di tempat alamatnya.
fn parse_account(text: &str) -> Option<String> {
    let email = text.lines().find_map(|l| l.strip_prefix("Email:"))?.trim();
    (email.contains('@') && !email.contains(char::is_whitespace)).then(|| email.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_usage() {
        let text = "[colab] A new version is available\nCurrent balance: 87.31 compute units\nUsage rate: 1.76/hr\nActive assignments: 1\n";
        assert_eq!(parse_usage(text), Some(Usage { balance: 87.31, rate: 1.76 }));
        assert_eq!(parse_usage("Current balance: nan compute units\nUsage rate: 0.00/hr"), None);
        assert_eq!(parse_usage(""), None);
    }

    #[test]
    fn reads_regional_format() {
        let text = "\r\nHKEY_CURRENT_USER\\Control Panel\\International\r\n    sList    REG_SZ    ;\r\n\r\n";
        assert_eq!(parse_registry(text), Some(';'));
        assert_eq!(parse_registry("ERROR: The system was unable to find"), None);
    }

    #[test]
    fn reads_account() {
        let text = "Auth provider: oauth2\nEmail:         nama@contoh.id\nAudience:      x\n";
        assert_eq!(parse_account(text).as_deref(), Some("nama@contoh.id"));
        assert_eq!(parse_account("Email:         <unavailable: token has no userinfo.email scope>"), None);
        assert_eq!(parse_account(""), None);
    }
}
