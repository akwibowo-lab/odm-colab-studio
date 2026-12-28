# Catatan perubahan

## 0.3.6

- Menu baru **Riwayat kuota**: catatan saldo compute unit dan pemakaian per job.
- Peringatan jika saldo berkurang di luar job aplikasi, atau lebih banyak dari perkiraan pemakaian job.
- Ekspor riwayat ke CSV, dengan pemisah dan tanda desimal mengikuti pengaturan Region Windows.
- Akun Free: pemakaian ditulis "Tidak tersedia (Free Account)", karena Google tidak memberitahukan kuotanya.
- Email akun tetap tidak disimpan. Akun dibedakan dengan kode 8 karakter yang dihitung dari email.
- Sidebar dirapatkan di jendela pendek agar semua menu terlihat.

Versi 0.3.5 tidak diterbitkan; isinya termasuk di sini.

## 0.3.4

Versi publik pertama.

- Mengolah foto drone di Google Colab, langsung dari aplikasi atau lewat Google Drive.
- Mode Cepat (orthophoto) dan Lengkap (orthophoto, DSM, DTM).
- Paket Free atau berbayar dikenali dari sisa kuota Colab.
- Pindah otomatis ke T4 jika L4 tidak tersedia.
