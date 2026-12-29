# mywork

## Ruang

Satu aplikasi Windows berisi terminal, file explorer, editor, dan browser, dengan
pengelola agen AI di atasnya. Ditulis dalam Rust dengan GPUI Kit. Kodenya ada di
`ruang/`.

### Memasang

1. Buka [Releases](https://github.com/AchmadAF/mywork/releases) dan unduh
   `Ruang-windows-x64.zip`. Hasil build setiap pull request juga ada di halaman
   Actions, dengan nama artifact yang sama.
2. Ekstrak ke folder mana saja, lalu jalankan `ruang.exe`. Semua file di folder itu
   harus tetap bersama, karena `ruangd` di dalamnya dipasang ke host lain.

Aplikasinya belum ditandatangani, jadi Windows SmartScreen bisa memberi peringatan
saat pertama kali dibuka.

### Cara kerja

- **Host** adalah tempat pekerjaan berjalan: Windows ini, distribusi WSL, atau
  komputer lain lewat SSH. Tambahkan dengan "Tambah host" di kiri atas.
- Di setiap host berjalan `ruangd`, yang memegang terminal dan agen. Jendela boleh
  ditutup; pekerjaan tetap jalan dan muncul lagi saat dibuka.
- **Proyek** adalah folder di sebuah host. Klik kanan untuk memulai agen, membuka
  terminal, atau melihat perubahan.
- **Agen** (Claude Code, Codex, OpenCode, dan program terminal lain) mulai di branch
  dan worktree sendiri, dan meminta izin dulu. Izin bisa dilonggarkan per sesi.
- Pilih beberapa agen untuk satu tugas, lalu **Bandingkan** hasilnya dan pakai satu.
- Alamat `localhost` dari host lain diteruskan otomatis ke browser di dalam aplikasi.

Host SSH harus bisa dimasuki dengan kunci, tanpa kata sandi, dan sudah pernah
dihubungi sekali dengan `ssh` dari terminal Windows. Di menu host ada "Pasang sebagai
layanan" supaya `ruangd` ikut menyala dengan komputernya.

### Pintasan

| Tombol | Fungsi |
| --- | --- |
| `Ctrl+Shift+N` | Agen baru |
| `Ctrl+Shift+T` | Terminal baru |
| `` Ctrl+` `` | Buka atau tutup terminal |
| `Ctrl+Shift+B` | Buka atau tutup browser |
| `Ctrl+Shift+L` | Ke kolom alamat browser |
| `Ctrl+Shift+S` | Buka atau tutup panel kiri |
| `Ctrl+Shift+E` | Ke daftar file |
| `Ctrl+Tab`, `Ctrl+Shift+Tab` | Tab berikutnya, sebelumnya |
| `Ctrl+Shift+W` | Tutup tab |
| `Ctrl+S` | Simpan file |
| `Ctrl+=`, `Ctrl+-` | Perbesar, perkecil teks |

### Bagian kode

- `ruang-app`: jendelanya (`ruang.exe`).
- `ruangd`: daemon di setiap host.
- `ruang-client`: sambungan ke daemon, lokal, WSL, dan SSH.
- `ruang-proto`, `ruang-ipc`: pesan dan saluran di antara keduanya.
- `ruang-term`: emulator terminal.

## Alur kerja

- `main` selalu dalam keadaan lolos CI. Perubahan masuk lewat branch dan pull request.
- Nama branch: `feat/...`, `fix/...`, `ci/...`, `docs/...`.
- Pesan commit mengikuti [Conventional Commits](https://www.conventionalcommits.org/).
- Kompilasi dan tes hanya berjalan di GitHub Actions, tidak di laptop.
- Tag `v*` membuat rilis dengan zip aplikasinya.
