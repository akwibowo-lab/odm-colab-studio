// Mengambil uv.exe (pemasang Colab CLI) dari PyPI untuk dibawa installer Windows.
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync, mkdtempSync, readFileSync, renameSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";

const VERSION = "0.14.0";
const URL = `https://files.pythonhosted.org/packages/bf/58/06a44d31faa6c149eb8ff52b5f8788a1a7ab49a99600d648c49c96d0f53d/uv-${VERSION}-py3-none-win_amd64.whl`;
const SHA256 = "bf2aa77b0798ddc74520593c4a89f37deca603761eec08a792587a934f42ecb3";
const folder = join(import.meta.dirname, "..", "src-tauri");
const target = join(folder, "uv.exe");
const marker = join(folder, "uv.exe.versi");

if (existsSync(target) && existsSync(marker) && readFileSync(marker, "utf8") === VERSION) process.exit();

const response = await fetch(URL);
if (!response.ok) throw new Error(`Unduhan uv gagal: HTTP ${response.status}`);
const wheel = Buffer.from(await response.arrayBuffer());
if (createHash("sha256").update(wheel).digest("hex") !== SHA256) throw new Error("Hash uv tidak cocok");

// tar bawaan Windows (bsdtar) bisa membuka zip; tar dari Git Bash tidak bisa.
const tar = process.platform === "win32" ? join(process.env.SystemRoot, "System32", "tar.exe") : "bsdtar";
const tmp = mkdtempSync(join(folder, ".uv-"));
try {
  writeFileSync(join(tmp, "uv.whl"), wheel);
  const inside = `uv-${VERSION}.data/scripts/uv.exe`;
  execFileSync(tar, ["-xf", "uv.whl", inside], { cwd: tmp });
  renameSync(join(tmp, inside), target);
  writeFileSync(marker, VERSION);
} finally {
  rmSync(tmp, { recursive: true, force: true });
}
