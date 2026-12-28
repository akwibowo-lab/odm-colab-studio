# ODM Colab Studio

![ODM Colab Studio: foto drone menjadi peta di Google Colab](docs/banner.webp)

[![Release](https://img.shields.io/github/v/release/akwibowo-lab/odm-colab-studio)](https://github.com/akwibowo-lab/odm-colab-studio/releases)
[![License: GPL v3](https://img.shields.io/badge/License-GPLv3-blue.svg)](LICENSE)
![Platform](https://img.shields.io/badge/platform-Windows%2010%2F11-lightgrey)
[![Google Colab](https://img.shields.io/badge/Google-Colab-F9AB00?logo=googlecolab&logoColor=white)](https://colab.research.google.com/)
![Tauri](https://img.shields.io/badge/Tauri-2-24C8DB?logo=tauri&logoColor=white)

> *Dikembangkan oleh [Akut Wibowo](https://akutwibowo.com)*

Aplikasi Windows untuk mengolah foto drone menjadi orthophoto, DSM, dan DTM dengan [OpenDroneMap](https://www.opendronemap.org/) di Google Colab. PC Anda tidak perlu GPU, dan semua proses memakai akun Google Anda sendiri.

*A Windows app that turns drone photos into orthophotos, DSMs and DTMs by running OpenDroneMap on your own Google Colab account. The interface is in Indonesian.*

## Yang bisa dilakukan

- Memeriksa foto dan GPS-nya, lalu mengunggah, memproses, dan mengunduh hasil dengan progres yang terlihat.
- **Mode Cepat:** orthophoto saja, tanpa GPU.
- **Mode Lengkap:** orthophoto, DSM, dan DTM, memakai GPU Colab.
- Hasil dalam UTM WGS 84, DGN95 / TM-3, atau kode EPSG lain.
- Menampilkan sisa compute unit, dan mematikan Colab setelah selesai, gagal, atau dibatalkan.
- **Riwayat kuota:** saldo compute unit, pemakaian per job, dan peringatan jika saldo berkurang di luar job aplikasi ini. Bisa diekspor ke CSV.

## Tampilan

![Layar Proses: langkah dan kemajuan job yang sedang berjalan](docs/layar-proses.webp)

| Proyek baru | Hasil |
| --- | --- |
| ![Layar Proyek baru: pilih foto, mode, dan sistem koordinat](docs/layar-proyek-baru.webp) | ![Layar hasil: daftar file dan lama tiap langkah](docs/layar-hasil.webp) |

*Data di gambar hanya contoh.*

## Memasang

1. Unduh installer `.exe` dari halaman [Releases](https://github.com/akwibowo-lab/odm-colab-studio/releases).
2. Jalankan. Windows meminta izin admin karena aplikasi dipasang di Program Files.
3. Installer belum ditandatangani, jadi Windows SmartScreen bisa memperingatkan Anda. Cocokkan dulu SHA-256 file dengan yang tertulis di halaman rilis, lalu pilih **More info > Run anyway**.

Perlu Windows 10 atau 11 (64-bit), koneksi internet, dan akun Google.

## Memakai

Ada dua cara, dipilih di **Pengaturan**:

| | Langsung dari aplikasi | Lewat Google Drive |
|---|---|---|
| Cocok untuk | Akun Colab berbayar (punya compute unit) | Akun Colab Free |
| Yang Anda lakukan | Login sekali, lalu klik Mulai proses | Klik Run all di notebook Colab |
| Yang diperlukan | Colab CLI, dipasang otomatis oleh aplikasi | Google Drive for Desktop dengan akun yang sama |

[FAQ Colab](https://research.google.com/colaboratory/faq.html) melarang akun Free tanpa compute unit melewati tampilan notebook, dan Google bisa menghentikan mesinnya kapan saja. Karena itu akun Free disarankan memakai Google Drive.

## Batasan yang diketahui

- Cara Langsung memakai [Colab CLI](https://pypi.org/project/google-colab-cli/) dari Google, yang belum resmi mendukung Windows. Versinya dikunci ke 0.8.1.
- Pada cara Langsung, biarkan aplikasi terbuka dan PC menyala selama proses. Colab bisa mematikan mesin yang dianggap menganggur.
- Riwayat kuota hanya mencatat job yang dijalankan langsung dari aplikasi. Google tidak memberitahukan sisa kuota akun Free, jadi pemakaiannya ditulis "Tidak tersedia (Free Account)".
- Dataset terbesar yang sudah diuji adalah 74 foto. Dataset di atas 200 foto bisa kehabisan memori di Colab Free.
- Elevasi DSM dan DTM tidak diubah ke geoid.
- Titik kontrol tanah (`gcp_list.txt`) bisa disertakan, tetapi belum diuji dengan ODM.

## Privasi

Aplikasi ini tidak punya server dan tidak melacak pemakaian. Foto Anda, termasuk lokasi GPS di dalamnya, hanya dikirim ke Colab atau Google Drive di akun Anda sendiri. Riwayat kuota hanya tersimpan di PC Anda. Email akun tidak disimpan; untuk membedakan akun, aplikasi menyimpan kode 8 karakter yang dihitung dari email itu. Penjelasan lengkap ada di aplikasi, menu **Tentang Colab**.

## Membangun dari kode

Perlu Windows, Node.js 22, Rust stable, dan [prasyarat Tauri](https://v2.tauri.app/start/prerequisites/).

```powershell
npm ci
npm run uv              # mengambil uv.exe, versi dan hash dikunci
npx tauri build         # installer ada di src-tauri\target\release\bundle\nsis
```

Tes: `cargo test --lib` di folder `src-tauri`. Tes alur Colab memakai tiruan CLI dan hanya berjalan di Linux atau macOS.

| Folder | Isi |
|---|---|
| `src/`, `index.html` | Tampilan (TypeScript, tanpa framework) |
| `src-tauri/` | Bagian Rust: pemeriksa foto, pembuat job, penghubung Colab |
| `worker/` | Notebook yang menjalankan ODM di Colab |

Jika Anda memakai fork, ganti alamat notebook di `.env.production`.

## Lisensi dan kredit

ODM Colab Studio berlisensi [GPL-3.0](LICENSE). Dibuat oleh Akut Wibowo, diterbitkan oleh AW Digital.

Pemrosesan dilakukan [OpenDroneMap](https://github.com/OpenDroneMap/ODM) (AGPL-3.0), dijalankan terpisah di Colab dari image resminya. Aplikasi juga memakai Google Colab CLI (Apache-2.0), [uv](https://github.com/astral-sh/uv) (MIT atau Apache-2.0), [udocker](https://github.com/indigo-dc/udocker) (Apache-2.0), dan [Tauri](https://tauri.app/) (MIT atau Apache-2.0).

Proyek independen, tidak berafiliasi dengan Google atau OpenDroneMap.
